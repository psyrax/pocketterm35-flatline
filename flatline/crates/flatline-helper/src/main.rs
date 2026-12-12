//! flatline-helper daemon. Runs as root from flatline-helper.service.
//! protocol and operations in lib.rs.

use std::ffi::CString;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};

use flatline_helper::{replace_fan_block, serve, Roots, Runner, SOCKET_PATH};

const CONSOLE_SETUP: &str = "/etc/default/console-setup";
const BOOT_CONFIG: &str = "/boot/firmware/config.txt";
const THERMAL_ZONE: &str = "/sys/class/thermal/thermal_zone0";

struct System;

impl Runner for System {
    fn run(&mut self, program: &str, args: &[&str], stdin: Option<&[u8]>) -> Result<String, String> {
        let mut child = Command::new(program)
            .args(args)
            .env_clear()
            .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
            .env("LANG", "C.UTF-8")
            .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot run {program}: {e}"))?;
        if let (Some(data), Some(mut pipe)) = (stdin, child.stdin.take()) {
            pipe.write_all(data).map_err(|e| format!("{program}: {e}"))?;
        }
        let out = child.wait_with_output().map_err(|e| format!("{program}: {e}"))?;
        let trim = |b: &[u8]| String::from_utf8_lossy(b).trim().chars().take(500).collect::<String>();
        if out.status.success() {
            Ok(trim(&out.stdout))
        } else {
            Err(format!("{program} exited with {}: {}", out.status.code().unwrap_or(-1), trim(&out.stderr)))
        }
    }

    fn set_console_font_line(&mut self, file: &str) -> Result<(), String> {
        let text = fs::read_to_string(CONSOLE_SETUP).map_err(|e| format!("{CONSOLE_SETUP}: {e}"))?;
        let mut found = false;
        let mut out: Vec<String> = text
            .lines()
            .map(|l| {
                if l.starts_with("FONT=") {
                    found = true;
                    format!("FONT=\"{file}\"")
                } else {
                    l.to_owned()
                }
            })
            .collect();
        if !found {
            out.push(format!("FONT=\"{file}\""));
        }
        let tmp = format!("{CONSOLE_SETUP}.flatline-tmp");
        fs::write(&tmp, out.join("\n") + "\n").map_err(|e| format!("{tmp}: {e}"))?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644)).map_err(|e| e.to_string())?;
        fs::rename(&tmp, CONSOLE_SETUP).map_err(|e| format!("{CONSOLE_SETUP}: {e}"))
    }

    fn run_status(&mut self, program: &str, args: &[&str]) -> Result<(i32, String, String), String> {
        // fsck on a badly damaged disk can print millions of lines: keep at most CAP of each
        // stream while reading, and drain the rest so the child never blocks on a full pipe.
        const CAP: u64 = 512 * 1024;
        fn capped(pipe: impl std::io::Read + Send + 'static) -> std::thread::JoinHandle<Vec<u8>> {
            std::thread::spawn(move || {
                let mut pipe = pipe;
                let mut kept = Vec::new();
                let _ = std::io::Read::read_to_end(&mut std::io::Read::take(&mut pipe, CAP), &mut kept);
                let _ = std::io::copy(&mut pipe, &mut std::io::sink());
                kept
            })
        }
        let mut child = Command::new(program)
            .args(args)
            .env_clear()
            .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
            .env("LANG", "C.UTF-8")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot run {program}: {e}"))?;
        let out = capped(child.stdout.take().ok_or("no stdout")?);
        let err = capped(child.stderr.take().ok_or("no stderr")?);
        let status = child.wait().map_err(|e| format!("{program}: {e}"))?;
        let text = |h: std::thread::JoinHandle<Vec<u8>>| String::from_utf8_lossy(&h.join().unwrap_or_default()).into_owned();
        Ok((status.code().unwrap_or(-1), text(out), text(err)))
    }

    fn write_private(&mut self, path: &str, content: &str) -> Result<(), String> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let tmp = format!("{path}.new");
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp).map_err(|e| format!("{tmp}: {e}"))?;
        f.write_all(content.as_bytes()).map_err(|e| format!("{tmp}: {e}"))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("{path}: {e}"))
    }

    fn set_fan_curve(&mut self, trips: &[u32; 4]) -> Result<(), String> {
        // The fan stages are the "active" trip points, in order (trip 0 is "critical").
        let mut active = Vec::new();
        for i in 0..16 {
            let kind = match fs::read_to_string(format!("{THERMAL_ZONE}/trip_point_{i}_type")) {
                Ok(k) => k,
                Err(_) => break,
            };
            if kind.trim() == "active" {
                active.push(i);
            }
        }
        if active.len() != trips.len() {
            return Err(format!("no fan trip points: {THERMAL_ZONE} has {} active trips, expected {}", active.len(), trips.len()));
        }
        // config.txt first: if the live write fails, the next boot is still right.
        let text = fs::read_to_string(BOOT_CONFIG).map_err(|e| format!("{BOOT_CONFIG}: {e}"))?;
        let new = replace_fan_block(&text, trips);
        if new != text {
            let tmp = format!("{BOOT_CONFIG}.flatline-tmp");
            fs::write(&tmp, &new).map_err(|e| format!("{tmp}: {e}"))?;
            fs::File::open(&tmp).and_then(|f| f.sync_all()).map_err(|e| format!("{tmp}: {e}"))?;
            fs::rename(&tmp, BOOT_CONFIG).map_err(|e| format!("{BOOT_CONFIG}: {e}"))?;
        }
        // Raising the curve: write the top stage first, lowering: the bottom one, so the stages
        // never cross while they change.
        let current: Vec<u32> = active
            .iter()
            .map(|i| fs::read_to_string(format!("{THERMAL_ZONE}/trip_point_{i}_temp")).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0))
            .collect();
        let mut order: Vec<usize> = (0..trips.len()).collect();
        if trips[0] > current[0] {
            order.reverse();
        }
        for k in order {
            let path = format!("{THERMAL_ZONE}/trip_point_{}_temp", active[k]);
            fs::write(&path, trips[k].to_string()).map_err(|e| format!("{path}: {e}"))?;
            let back: u32 = fs::read_to_string(&path).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0);
            if back != trips[k] {
                return Err(format!("{path}: wrote {}, reads {back}", trips[k]));
            }
        }
        Ok(())
    }
}

/// Name, uid and gid of a user given by name or by numeric uid ("1000": the first account on
/// Raspberry Pi OS, so the shipped unit works whatever the account is called).
fn lookup_user(user: &str) -> Option<(String, u32, u32)> {
    let pw = match user.parse::<u32>() {
        // SAFETY: getpwuid returns null or a pointer to a static passwd record we read at once.
        Ok(uid) => unsafe { libc::getpwuid(uid) },
        Err(_) => {
            let c = CString::new(user).ok()?;
            // SAFETY: as above, for getpwnam.
            unsafe { libc::getpwnam(c.as_ptr()) }
        }
    };
    if pw.is_null() {
        return None;
    }
    // SAFETY: pw is non-null and pw_name a NUL-terminated string.
    unsafe {
        let name = std::ffi::CStr::from_ptr((*pw).pw_name).to_string_lossy().into_owned();
        Some((name, (*pw).pw_uid, (*pw).pw_gid))
    }
}

fn main() -> ExitCode {
    if std::env::args().any(|a| a == "--version") {
        println!("flatline-helper {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    let wanted = std::env::var("FLATLINE_ALLOWED_USER").unwrap_or_default();
    let Some((user, uid, gid)) = (!wanted.is_empty()).then(|| lookup_user(&wanted)).flatten() else {
        eprintln!("flatline-helper: set FLATLINE_ALLOWED_USER to an existing user name or uid (the unit sets it)");
        return ExitCode::from(2);
    };
    // SAFETY: geteuid never fails.
    if unsafe { libc::geteuid() } != 0 {
        eprintln!("flatline-helper: must run as root (it is started by flatline-helper.service)");
        return ExitCode::from(2);
    }

    let path = Path::new(SOCKET_PATH);
    if let Some(dir) = path.parent() {
        // RuntimeDirectory= creates it; this covers running by hand.
        let _ = fs::create_dir_all(dir);
    }
    // A socket left by a crash would make bind fail.
    let _ = fs::remove_file(path);
    let listener = match UnixListener::bind(path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("flatline-helper: cannot listen on {SOCKET_PATH}: {e}");
            return ExitCode::from(1);
        }
    };
    // root:<user's group> 0660, so only that user (and root) can even connect.
    let c = CString::new(SOCKET_PATH).unwrap();
    // SAFETY: valid C string path.
    if unsafe { libc::chown(c.as_ptr(), 0, gid) } != 0 || fs::set_permissions(path, fs::Permissions::from_mode(0o660)).is_err() {
        eprintln!("flatline-helper: cannot set owner/mode of {SOCKET_PATH}");
        return ExitCode::from(1);
    }
    eprintln!("flatline-helper {}: listening on {SOCKET_PATH} for {user} (uid {uid})", env!("CARGO_PKG_VERSION"));

    let roots = Roots::default();
    let mut system = System;
    // One connection at a time: operations are short and must not overlap.
    for conn in listener.incoming() {
        match conn {
            Ok(stream) => eprintln!("flatline-helper: {}", serve(stream, uid, &user, &roots, &mut system)),
            Err(e) => eprintln!("flatline-helper: accept: {e}"),
        }
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_status_caps_output_while_reading() {
        // 5 MB on stdout and 1 MB on stderr: both cut to 512 KiB, the exit code survives
        let (code, out, err) = System.run_status("/bin/sh", &["-c", "head -c 5000000 /dev/zero | tr '\\0' x; head -c 1000000 /dev/zero | tr '\\0' y >&2; exit 3"]).unwrap();
        assert_eq!(code, 3);
        assert_eq!(out.len(), 512 * 1024);
        assert_eq!(err.len(), 512 * 1024);
        assert!(System.run_status("/nonexistent", &[]).is_err());
    }
}

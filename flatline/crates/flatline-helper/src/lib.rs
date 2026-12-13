//! flatline-helper: the few root operations the UI needs, as a closed list.
//!
//! One JSON request per connection on a Unix
//! socket; the peer's uid (SO_PEERCRED) must be the configured user or root. Every operation runs
//! a fixed program with validated arguments and no shell. Nothing the client sends becomes a path
//! or a program name.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const SOCKET_PATH: &str = "/run/flatline/helper.sock";
pub const MAX_REQUEST: usize = 4096;
pub const READ_TIMEOUT: Duration = Duration::from_secs(5);

/// The closed list. Each variant carries only validated values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    Ping,
    /// Read-only: vcgencmd get_throttled and the core voltage (/dev/vcio is root-only).
    HwInfo,
    SetHostname(String),
    SetSsh(bool),
    SetTimezone(String),
    SetNtp(bool),
    SetKeyboard { layout: String, variant: String },
    /// Console font file name under /usr/share/consolefonts, e.g. Lat15-TerminusBold16.psf.gz
    SetConsoleFont(String),
    SetInterface { name: String, enabled: bool },
    /// true = start flatline at boot, false = console
    SetBootHome(bool),
    SetPassword(String),
    /// One of FAN_PRESETS, by id: applied to the thermal zone now and saved in config.txt.
    SetFanCurve(&'static str),
    /// Read-only disk diagnostics, on a validated kernel block name ("sda", "nvme0n1"...).
    DiskHealth(String),
    DiskReadTest(String),
    /// Read-only filesystem check of an unmounted partition (or unpartitioned disk).
    FsCheck(String),
    /// apt-get update.
    AptRefresh,
    /// Start the package upgrade as the transient unit APT_UNIT (it outlives the UI).
    AptUpgrade,
    /// systemctl start/stop/restart/enable/disable of a validated, unprotected service.
    Service { name: String, action: &'static str },
    /// Read-only: the bootloader EEPROM config (`rpi-eeprom-config`; vcgencmd needs root).
    EepromGet,
    /// One of Waveshare's two EEPROM fixes on or off (EEPROM_KEYS); staged for the next boot.
    EepromSet { key: &'static str, on: bool },
}

/// Waveshare's FAQ fixes, the only EEPROM settings flatline changes:
/// - "psu-5a": PSU_MAX_CURRENT=5000, when the Pi warns the supply cannot give 5 A (USB power);
/// - "no-netinstall": NET_INSTALL_AT_POWER_ON=0, when the boot screen shows garbage.
pub const EEPROM_KEYS: [(&str, &str, &str); 2] = [("psu-5a", "PSU_MAX_CURRENT", "5000"), ("no-netinstall", "NET_INSTALL_AT_POWER_ON", "0")];
/// Where the new config is written for `rpi-eeprom-config --apply` (the helper's RuntimeDirectory).
pub const EEPROM_CONF: &str = "/run/flatline/eeprom.conf";
pub const EEPROM_SECS: u64 = 120;
/// The update `rpi-eeprom-config --apply` stages; the bootloader flashes it at the next boot.
pub const EEPROM_PENDING: &str = "/boot/firmware/pieeprom.upd";
/// Marks `eeprom-get` output read from a staged update rather than the running EEPROM.
pub const EEPROM_PENDING_NOTE: &str = "# pending: restart to apply";

/// (running config, staged config if an update is pending). Edits go on top of the staged one:
/// comparing against the running EEPROM made "off" after an unapplied "on" a no-op (2026-12-13).
fn eeprom_configs(runner: &mut dyn Runner) -> Result<(String, Option<String>), String> {
    let live = runner.run("/usr/bin/rpi-eeprom-config", &[], None)?;
    let (code, _, _) = runner.run_status("/usr/bin/test", &["-f", EEPROM_PENDING])?;
    let pending = if code == 0 { Some(runner.run("/usr/bin/rpi-eeprom-config", &[EEPROM_PENDING], None)?) } else { None };
    Ok((live, pending))
}

/// (psu-5a, no-netinstall) as set in an EEPROM config.
pub fn eeprom_flags(conf: &str) -> (bool, bool) {
    let has = |k: &str, v: &str| conf.lines().any(|l| l.trim() == format!("{k}={v}"));
    (has(EEPROM_KEYS[0].1, EEPROM_KEYS[0].2), has(EEPROM_KEYS[1].1, EEPROM_KEYS[1].2))
}

/// The config with `key` (an EEPROM_KEYS id) set or taken out. On replaces any line for that
/// property; off removes only the fix's own line (back to the bootloader's default) and leaves a
/// value someone else chose. A set line goes right after "[all]" (or on top without sections).
pub fn eeprom_edit(conf: &str, key: &str, on: bool) -> Result<String, String> {
    let (_, prop, value) = EEPROM_KEYS.iter().find(|(id, _, _)| *id == key).ok_or("unknown EEPROM setting")?;
    let ours = format!("{prop}={value}");
    let drop = |l: &str| if on { l.trim_start().starts_with(&format!("{prop}=")) } else { l.trim() == ours };
    let mut lines: Vec<String> = conf.lines().filter(|l| !drop(l)).map(str::to_owned).collect();
    if on {
        let at = lines.iter().position(|l| l.trim() == "[all]").map(|i| i + 1).unwrap_or(0);
        lines.insert(at, format!("{prop}={value}"));
    }
    Ok(lines.join("\n") + "\n")
}

/// The transient unit that runs an upgrade; the UI follows it with systemctl show and journalctl.
pub const APT_UNIT: &str = "flatline-apt-upgrade.service";
pub const APT_REFRESH_SECS: u64 = 300;
pub const SERVICE_SECS: u64 = 100;
pub const SERVICE_ACTIONS: [&str; 5] = ["start", "stop", "restart", "enable", "disable"];

/// Services flatline must not touch, refused by the helper whatever the client says:
/// - what flatline runs on: the UI, its helper and keys, the bus, systemd's own units, the network;
/// - anything that hands out a shell or ends the system: debug-shell (a root shell on tty9),
///   rescue, emergency, the gettys, halt/poweroff/reboot/kexec;
/// - every template instance ("x@y.service": gettys, user@, serial consoles...).
///
/// Running units also need an enabled/disabled unit file (checked in execute), so static,
/// generated and masked units are out too.
pub fn protected_service(name: &str) -> bool {
    const EXACT: [&str; 14] = [
        "flatline.service",
        "flatline-helper.service",
        "pocketterm-keys.service",
        "NetworkManager.service",
        APT_UNIT,
        "debug-shell.service",
        "rescue.service",
        "emergency.service",
        "console-getty.service",
        "halt.service",
        "poweroff.service",
        "reboot.service",
        "kexec.service",
        "polkit.service",
    ];
    name.contains('@') || EXACT.contains(&name) || ["dbus", "systemd-", "getty", "autovt"].iter().any(|p| name.starts_with(p))
}

/// A unit name of the shape systemd uses for services; existence is checked when running.
pub fn valid_service_name(name: &str) -> bool {
    name.len() <= 128
        && name.len() > ".service".len()
        && name.ends_with(".service")
        && !name.starts_with('-')
        && !name.starts_with('.')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"@._:-".contains(&b))
}

/// Fan curve presets: id and the four fan stages in millidegrees C. Speeds stay FAN_SPEEDS.
pub const FAN_PRESETS: [(&str, [u32; 4]); 4] = [
    ("quiet", [50000, 60000, 67000, 75000]),
    ("balanced", [45000, 55000, 62000, 70000]),
    ("cool", [42000, 50000, 58000, 66000]),
    ("max", [35000, 45000, 52000, 60000]),
];
/// PWM speed (0-255) of each stage; fixed by the device tree at boot.
pub const FAN_SPEEDS: [u32; 4] = [90, 140, 190, 255];
pub const FAN_HYST: u32 = 4000;
pub const FAN_BEGIN: &str = "# BEGIN pocketterm fan curve (post-boot.sh)";
pub const FAN_END: &str = "# END pocketterm fan curve";

/// The preset whose stages these are, if any.
pub fn fan_preset_of(trips: &[u32]) -> Option<&'static str> {
    FAN_PRESETS.iter().find(|(_, t)| t.as_slice() == trips).map(|(id, _)| *id)
}

/// The marked config.txt block for these stages (the same text post-boot.sh writes).
pub fn fan_block(trips: &[u32; 4]) -> String {
    let mut out = format!("{FAN_BEGIN}\n[all]\n");
    for (i, (t, speed)) in trips.iter().zip(FAN_SPEEDS).enumerate() {
        out += &format!("dtparam=fan_temp{i}={t}\ndtparam=fan_temp{i}_hyst={FAN_HYST}\ndtparam=fan_temp{i}_speed={speed}\n");
    }
    out + FAN_END + "\n"
}

/// `config` with its marked fan block replaced (or appended if there is none). Nothing else changes.
pub fn replace_fan_block(config: &str, trips: &[u32; 4]) -> String {
    let block = fan_block(trips);
    let lines: Vec<&str> = config.lines().collect();
    let begin = lines.iter().position(|l| l.trim_end() == FAN_BEGIN);
    let end = begin.and_then(|b| lines[b..].iter().position(|l| l.trim_end() == FAN_END).map(|e| b + e));
    match (begin, end) {
        (Some(b), Some(e)) => {
            let mut out = lines[..b].join("\n");
            if b > 0 {
                out.push('\n');
            }
            out += &block;
            let rest = lines[e + 1..].join("\n");
            if !rest.is_empty() {
                out += &rest;
                out.push('\n');
            }
            out
        }
        _ => {
            let mut out = config.to_owned();
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out + "\n" + &block
        }
    }
}

impl Op {
    /// Name for logs. Never includes arguments (a password is an argument).
    pub fn name(&self) -> &'static str {
        match self {
            Op::Ping => "ping",
            Op::HwInfo => "hw-info",
            Op::SetHostname(_) => "set-hostname",
            Op::SetSsh(_) => "set-ssh",
            Op::SetTimezone(_) => "set-timezone",
            Op::SetNtp(_) => "set-ntp",
            Op::SetKeyboard { .. } => "set-keyboard",
            Op::SetConsoleFont(_) => "set-console-font",
            Op::SetInterface { .. } => "set-interface",
            Op::SetBootHome(_) => "set-boot-mode",
            Op::SetPassword(_) => "set-password",
            Op::SetFanCurve(_) => "set-fan-curve",
            Op::DiskHealth(_) => "disk-health",
            Op::DiskReadTest(_) => "disk-read-test",
            Op::FsCheck(_) => "fs-check",
            Op::AptRefresh => "apt-refresh",
            Op::AptUpgrade => "apt-upgrade",
            Op::Service { .. } => "service",
            Op::EepromGet => "eeprom-get",
            Op::EepromSet { .. } => "eeprom-set",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    op: String,
    #[serde(default)]
    args: Map<String, Value>,
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct Response {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub output: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

impl Response {
    pub fn ok(output: impl Into<String>) -> Self {
        Self { ok: true, output: output.into(), error: String::new() }
    }
    pub fn err(error: impl Into<String>) -> Self {
        Self { ok: false, output: String::new(), error: error.into() }
    }
}

/// Where the filesystem checks look. Tests point it at a temporary tree.
pub struct Roots<'a> {
    pub zoneinfo: &'a Path,
    pub xkb_symbols: &'a Path,
    pub consolefonts: &'a Path,
    /// /sys/class/block: a disk name must exist here.
    pub sys_block: &'a Path,
}

impl Default for Roots<'static> {
    fn default() -> Self {
        Self {
            zoneinfo: Path::new("/usr/share/zoneinfo"),
            xkb_symbols: Path::new("/usr/share/X11/xkb/symbols"),
            consolefonts: Path::new("/usr/share/consolefonts"),
            sys_block: Path::new("/sys/class/block"),
        }
    }
}

/// Exactly these argument names, nothing more, nothing less.
fn expect_keys(args: &Map<String, Value>, required: &[&str], optional: &[&str]) -> Result<(), String> {
    for k in args.keys() {
        if !required.contains(&k.as_str()) && !optional.contains(&k.as_str()) {
            return Err(format!("unexpected argument {k:?}"));
        }
    }
    for k in required {
        if !args.contains_key(*k) {
            return Err(format!("missing argument {k:?}"));
        }
    }
    Ok(())
}

fn string_arg<'a>(args: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    args.get(key).and_then(Value::as_str).ok_or_else(|| format!("{key} must be a string"))
}

fn bool_arg(args: &Map<String, Value>, key: &str) -> Result<bool, String> {
    args.get(key).and_then(Value::as_bool).ok_or_else(|| format!("{key} must be true or false"))
}

pub fn valid_hostname(name: &str) -> bool {
    (1..=63).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-')
}

pub fn valid_timezone(zone: &str, root: &Path) -> bool {
    !zone.is_empty()
        && zone.len() <= 64
        && zone.bytes().all(|b| b.is_ascii_alphanumeric() || b"_+/-".contains(&b))
        && !zone.starts_with('/')
        && !zone.split('/').any(|part| part.is_empty() || part == "." || part == "..")
        && root.join(zone).is_file()
}

pub fn valid_layout(layout: &str, root: &Path) -> bool {
    (2..=8).contains(&layout.len()) && layout.bytes().all(|b| b.is_ascii_lowercase()) && root.join(layout).is_file()
}

pub fn valid_variant(variant: &str) -> bool {
    variant.len() <= 32 && variant.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Console font file for "WxH", named like post-boot.sh does (Terminus 8-wide fonts carry only
/// the height). Returns None if the size is malformed or the font is not installed.
pub fn console_font_file(size: &str, root: &Path) -> Option<String> {
    let (w, h) = size.split_once('x')?;
    let num = |s: &str| (1..=2).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    if !num(w) || !num(h) {
        return None;
    }
    let file = if w == "8" { format!("Lat15-TerminusBold{h}.psf.gz") } else { format!("Lat15-TerminusBold{h}x{w}.psf.gz") };
    root.join(&file).is_file().then_some(file)
}

/// A kernel block device name of the kinds the Disks app shows, present under `root`.
/// `whole`: a disk (no "partition" file), otherwise a partition or a whole disk.
pub fn valid_block(name: &str, whole: bool, root: &Path) -> bool {
    let shape = |prefix: &str| {
        name.strip_prefix(prefix).is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()))
    };
    let ok = name.len() <= 16 && (shape("sd") || shape("nvme") || shape("mmcblk") || shape("vd"));
    let dir = root.join(name);
    ok && dir.is_dir() && (!whole || !dir.join("partition").exists())
}

/// The read-only checker for a filesystem type: program and arguments (device last).
pub fn fs_check_command(fstype: &str, dev: &str) -> Option<(&'static str, Vec<String>)> {
    let d = dev.to_owned();
    let (prog, args): (&str, Vec<&str>) = match fstype {
        "ext2" | "ext3" | "ext4" => ("/usr/sbin/e2fsck", vec!["-f", "-n"]),
        "vfat" | "msdos" => ("/usr/sbin/fsck.fat", vec!["-n"]),
        "exfat" => ("/usr/sbin/fsck.exfat", vec!["-n"]),
        "ntfs" => ("/usr/bin/ntfsfix", vec!["-n"]),
        "btrfs" => ("/usr/bin/btrfs", vec!["check", "--readonly"]),
        "xfs" => ("/usr/sbin/xfs_repair", vec!["-n"]),
        "f2fs" => ("/usr/sbin/fsck.f2fs", vec!["--dry-run"]),
        "hfsplus" => ("/usr/sbin/fsck.hfsplus", vec!["-n"]),
        _ => return None,
    };
    let mut v: Vec<String> = args.into_iter().map(str::to_owned).collect();
    v.push(d);
    Some((prog, v))
}

/// How long the client waits for an operation (the helper bounds each one with timeout(1)).
pub fn client_timeout(op: &str) -> Duration {
    match op {
        "fs-check" => Duration::from_secs(FS_CHECK_SECS + 60),
        "disk-health" | "disk-read-test" => Duration::from_secs(DISK_SECS + 30),
        "apt-refresh" => Duration::from_secs(APT_REFRESH_SECS + 40),
        "service" => Duration::from_secs(SERVICE_SECS + 20),
        "eeprom-set" => Duration::from_secs(EEPROM_SECS + 30),
        _ => Duration::from_secs(60),
    }
}
pub const DISK_SECS: u64 = 120;
pub const FS_CHECK_SECS: u64 = 900;

pub fn valid_password(pw: &str) -> bool {
    (1..=256).contains(&pw.len()) && !pw.contains(['\n', '\r', '\0'])
}

/// Parse and validate one request line into an operation.
pub fn parse(line: &str, roots: &Roots) -> Result<Op, String> {
    let req: Request = serde_json::from_str(line).map_err(|e| format!("bad request: {e}"))?;
    let a = &req.args;
    let op = match req.op.as_str() {
        "ping" => {
            expect_keys(a, &[], &[])?;
            Op::Ping
        }
        "hw-info" => {
            expect_keys(a, &[], &[])?;
            Op::HwInfo
        }
        "set-hostname" => {
            expect_keys(a, &["name"], &[])?;
            let name = string_arg(a, "name")?;
            if !valid_hostname(name) {
                return Err("name: letters a-z, digits and '-', 1 to 63, not starting or ending with '-'".into());
            }
            Op::SetHostname(name.to_owned())
        }
        "set-ssh" => {
            expect_keys(a, &["enabled"], &[])?;
            Op::SetSsh(bool_arg(a, "enabled")?)
        }
        "set-timezone" => {
            expect_keys(a, &["zone"], &[])?;
            let zone = string_arg(a, "zone")?;
            if !valid_timezone(zone, roots.zoneinfo) {
                return Err(format!("unknown time zone {zone:?}"));
            }
            Op::SetTimezone(zone.to_owned())
        }
        "set-ntp" => {
            expect_keys(a, &["enabled"], &[])?;
            Op::SetNtp(bool_arg(a, "enabled")?)
        }
        "set-keyboard" => {
            expect_keys(a, &["layout"], &["variant"])?;
            let layout = string_arg(a, "layout")?;
            let variant = if a.contains_key("variant") { string_arg(a, "variant")? } else { "" };
            if !valid_layout(layout, roots.xkb_symbols) {
                return Err(format!("unknown keyboard layout {layout:?}"));
            }
            if !valid_variant(variant) {
                return Err(format!("bad keyboard variant {variant:?}"));
            }
            Op::SetKeyboard { layout: layout.to_owned(), variant: variant.to_owned() }
        }
        "set-console-font" => {
            expect_keys(a, &["size"], &[])?;
            let size = string_arg(a, "size")?;
            let file = console_font_file(size, roots.consolefonts).ok_or_else(|| format!("no console font for size {size:?}"))?;
            Op::SetConsoleFont(file)
        }
        "set-interface" => {
            expect_keys(a, &["name", "enabled"], &[])?;
            let name = string_arg(a, "name")?;
            if !["i2c", "spi", "serial_hw"].contains(&name) {
                return Err(format!("unknown interface {name:?} (i2c, spi, serial_hw)"));
            }
            Op::SetInterface { name: name.to_owned(), enabled: bool_arg(a, "enabled")? }
        }
        "set-boot-mode" => {
            expect_keys(a, &["mode"], &[])?;
            match string_arg(a, "mode")? {
                "home" => Op::SetBootHome(true),
                "console" => Op::SetBootHome(false),
                other => return Err(format!("unknown boot mode {other:?} (home, console)")),
            }
        }
        name @ ("disk-health" | "disk-read-test" | "fs-check") => {
            expect_keys(a, &["device"], &[])?;
            let dev = string_arg(a, "device")?;
            if !valid_block(dev, name != "fs-check", roots.sys_block) {
                return Err(format!("device: {dev:?} is not a connected {} this helper works on", if name == "fs-check" { "disk or partition" } else { "whole disk" }));
            }
            match name {
                "disk-health" => Op::DiskHealth(dev.to_owned()),
                "disk-read-test" => Op::DiskReadTest(dev.to_owned()),
                _ => Op::FsCheck(dev.to_owned()),
            }
        }
        "apt-refresh" => {
            expect_keys(a, &[], &[])?;
            Op::AptRefresh
        }
        "apt-upgrade" => {
            expect_keys(a, &[], &[])?;
            Op::AptUpgrade
        }
        "eeprom-get" => {
            expect_keys(a, &[], &[])?;
            Op::EepromGet
        }
        "eeprom-set" => {
            expect_keys(a, &["key", "on"], &[])?;
            let want = string_arg(a, "key")?;
            let key = EEPROM_KEYS.iter().map(|(id, _, _)| *id).find(|id| *id == want).ok_or("key: psu-5a or no-netinstall")?;
            Op::EepromSet { key, on: bool_arg(a, "on")? }
        }
        "service" => {
            expect_keys(a, &["name", "action"], &[])?;
            let name = string_arg(a, "name")?;
            let want = string_arg(a, "action")?;
            let action = SERVICE_ACTIONS.iter().copied().find(|x| *x == want).ok_or("action: start, stop, restart, enable or disable")?;
            if !valid_service_name(name) {
                return Err(format!("name: {name:?} is not a service unit name"));
            }
            if protected_service(name) {
                return Err(format!("{name} is protected: flatline cannot {action} it"));
            }
            Op::Service { name: name.to_owned(), action }
        }
        "set-fan-curve" => {
            expect_keys(a, &["preset"], &[])?;
            let want = string_arg(a, "preset")?;
            let id = FAN_PRESETS.iter().map(|(id, _)| *id).find(|id| *id == want).ok_or("preset: quiet, balanced, cool or max")?;
            Op::SetFanCurve(id)
        }
        "set-password" => {
            expect_keys(a, &["password"], &[])?;
            let pw = string_arg(a, "password")?;
            if !valid_password(pw) {
                return Err("password: 1 to 256 bytes, no line breaks".into());
            }
            Op::SetPassword(pw.to_owned())
        }
        other => return Err(format!("unknown operation {other:?}")),
    };
    Ok(op)
}

/// The uid allowed to talk to the helper: the configured user, and root.
pub fn authorize(peer_uid: u32, allowed_uid: u32) -> bool {
    peer_uid == allowed_uid || peer_uid == 0
}

/// Runs programs. The real one execs; tests record.
pub trait Runner {
    /// Run `program` (absolute path) with `args`, optional stdin. Ok(stdout) on exit 0.
    fn run(&mut self, program: &str, args: &[&str], stdin: Option<&[u8]>) -> Result<String, String>;
    /// Replace the FONT= line of /etc/default/console-setup.
    fn set_console_font_line(&mut self, file: &str) -> Result<(), String>;
    /// Save the fan block in config.txt, then set the live thermal trip points.
    fn set_fan_curve(&mut self, trips: &[u32; 4]) -> Result<(), String>;
    /// Run and return (exit code, stdout, stderr) whatever the code; Err only if it cannot start.
    fn run_status(&mut self, program: &str, args: &[&str]) -> Result<(i32, String, String), String>;
    /// Write a root-only file (mode 0600), replacing it.
    fn write_private(&mut self, path: &str, content: &str) -> Result<(), String>;
}

fn tail(text: &str, lines: usize) -> String {
    let all: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

/// What each operation does. The only place commands are built.
pub fn execute(op: &Op, user: &str, runner: &mut dyn Runner) -> Result<String, String> {
    let onoff = |b: bool| if b { "true" } else { "false" };
    match op {
        Op::Ping => Ok(format!("flatline-helper {}", env!("CARGO_PKG_VERSION"))),
        Op::HwInfo => {
            let throttled = runner.run("/usr/bin/vcgencmd", &["get_throttled"], None)?;
            let volt = runner.run("/usr/bin/vcgencmd", &["measure_volts", "core"], None)?;
            Ok(format!("{throttled}\n{}", volt.trim()))
        }
        Op::SetHostname(name) => runner.run("/usr/bin/hostnamectl", &["set-hostname", name], None),
        Op::SetSsh(on) => runner.run("/usr/bin/systemctl", &[if *on { "enable" } else { "disable" }, "--now", "ssh"], None),
        Op::SetTimezone(zone) => runner.run("/usr/bin/timedatectl", &["set-timezone", zone], None),
        Op::SetNtp(on) => runner.run("/usr/bin/timedatectl", &["set-ntp", onoff(*on)], None),
        Op::SetKeyboard { layout, variant } => {
            let mut args = vec!["set-x11-keymap", layout.as_str(), "pc105"];
            if !variant.is_empty() {
                args.push(variant);
            }
            runner.run("/usr/bin/localectl", &args, None)
        }
        Op::SetConsoleFont(file) => {
            runner.set_console_font_line(file)?;
            runner.run("/usr/bin/setupcon", &["--force", "--save"], None)
        }
        Op::SetInterface { name, enabled } => {
            // raspi-config: 0 = enable, 1 = disable
            let cmd = format!("do_{name}");
            runner.run("/usr/bin/raspi-config", &["nonint", &cmd, if *enabled { "0" } else { "1" }], None)
        }
        Op::SetBootHome(home) => runner.run("/usr/bin/systemctl", &[if *home { "enable" } else { "disable" }, "flatline.service"], None),
        Op::SetFanCurve(id) => {
            let trips = FAN_PRESETS.iter().find(|(p, _)| p == id).map(|(_, t)| t).ok_or("unknown preset")?;
            runner.set_fan_curve(trips)?;
            Ok(format!("fan curve {id}"))
        }
        Op::DiskHealth(dev) => {
            let path = format!("/dev/{dev}");
            let secs = DISK_SECS.to_string();
            let (code, out, _) = runner.run_status("/usr/bin/timeout", &[&secs, "/usr/sbin/smartctl", "-j", "-a", &path])?;
            if code == 124 {
                return Err(format!("{dev} did not answer in {DISK_SECS} s"));
            }
            // Many USB-SATA bridges need to be told to pass ATA commands through.
            if out.contains("Unknown USB bridge") || out.contains("specify device type with the -d option") {
                let (code, sat, _) = runner.run_status("/usr/bin/timeout", &[&secs, "/usr/sbin/smartctl", "-j", "-a", "-d", "sat", &path])?;
                if code != 124 && sat.contains("smart_status") {
                    return Ok(sat);
                }
            }
            Ok(out)
        }
        Op::DiskReadTest(dev) => {
            let (code, _, err) = runner.run_status(
                "/usr/bin/timeout",
                &[&DISK_SECS.to_string(), "/usr/bin/dd", &format!("if=/dev/{dev}"), "of=/dev/null", "bs=4M", "count=64", "iflag=direct"],
            )?;
            match code {
                0 => Ok(tail(&err, 1)),
                124 => Err(format!("{dev} did not finish reading 256 MiB in {DISK_SECS} s")),
                _ => Err(tail(&err, 2)),
            }
        }
        Op::FsCheck(dev) => {
            let path = format!("/dev/{dev}");
            let (_, info, _) = runner.run_status("/usr/bin/lsblk", &["-J", "-o", "FSTYPE,MOUNTPOINTS", &path])?;
            let v: Value = serde_json::from_str(&info).map_err(|e| format!("lsblk: {e}"))?;
            let d = v.pointer("/blockdevices/0").ok_or("lsblk does not know this device")?;
            let fstype = d.get("fstype").and_then(Value::as_str).unwrap_or("");
            let mounts: Vec<&str> = d.get("mountpoints").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
            // a bind mount (/var/tmp) can come first: name the shortest, usually the real one
            if let Some(m) = mounts.iter().min_by_key(|m| m.len()) {
                return Err(format!("{dev} is mounted at {m}: eject it in Files first"));
            }
            let (prog, args) = fs_check_command(fstype, &path).ok_or_else(|| format!("no checker for {}", if fstype.is_empty() { "this device (no filesystem)" } else { fstype }))?;
            let mut full = vec![FS_CHECK_SECS.to_string(), prog.to_owned()];
            full.extend(args.iter().cloned());
            let refs: Vec<&str> = full.iter().map(String::as_str).collect();
            let (code, out, err) = runner.run_status("/usr/bin/timeout", &refs)?;
            if code == 124 {
                return Err(format!("the check took more than {FS_CHECK_SECS} s and was stopped"));
            }
            let tool = format!("{} {}", prog.rsplit('/').next().unwrap_or(prog), args[..args.len() - 1].join(" "));
            Ok(serde_json::json!({ "clean": code == 0, "exit": code, "tool": tool.trim(), "output": tail(&format!("{out}\n{err}"), 30) }).to_string())
        }
        Op::AptRefresh => {
            // The helper has no network (PrivateNetwork=yes): apt runs as its own transient unit,
            // started by systemd, with its output piped back here.
            let (secs, max) = ((APT_REFRESH_SECS + 20).to_string(), format!("--property=RuntimeMaxSec={APT_REFRESH_SECS}"));
            let (code, out, err) = runner.run_status(
                "/usr/bin/timeout",
                &[&secs, "/usr/bin/systemd-run", "--unit=flatline-apt-refresh", "--wait", "--pipe", "--quiet", "--collect", &max, "/usr/bin/apt-get", "-q", "-o", "DPkg::Lock::Timeout=120", "update"],
            )?;
            // apt-get update can exit 0 with indexes it could not fetch: those lines say so.
            let failed = err.lines().find(|l| l.starts_with("E:") || (l.starts_with("W:") && l.contains("Failed to fetch")));
            match (code, failed) {
                (124, _) => Err(format!("apt-get update took more than {APT_REFRESH_SECS} s and was stopped")),
                (0, None) => Ok(tail(&out, 1)),
                (_, Some(line)) => Err(line.to_owned()),
                _ if err.trim().is_empty() => Err(format!("apt-get update failed (exit {code})")),
                _ => Err(tail(&err, 2)),
            }
        }
        Op::AptUpgrade => {
            let (_, state, _) = runner.run_status("/usr/bin/systemctl", &["show", APT_UNIT, "-p", "ActiveState", "-p", "SubState"])?;
            let prop = |k: &str| state.lines().find_map(|l| l.strip_prefix(k).and_then(|v| v.strip_prefix('='))).unwrap_or("").to_owned();
            let (active, sub) = (prop("ActiveState"), prop("SubState"));
            if ["activating", "deactivating", "reloading"].contains(&active.as_str()) || (active == "active" && sub != "exited") {
                return Err("an upgrade is already running".into());
            }
            if active != "inactive" {
                // the result of an earlier run (remain-after-exit, or failed): clear it
                let _ = runner.run_status("/usr/bin/systemctl", &["stop", APT_UNIT]);
                let _ = runner.run_status("/usr/bin/systemctl", &["reset-failed", APT_UNIT]);
            }
            runner.run(
                "/usr/bin/systemd-run",
                &[
                    &format!("--unit={APT_UNIT}"),
                    "--remain-after-exit",
                    "--property=RuntimeMaxSec=3600",
                    "--setenv=DEBIAN_FRONTEND=noninteractive",
                    "--description=flatline package upgrade",
                    "/usr/bin/apt-get",
                    "-y",
                    "-o",
                    "DPkg::Lock::Timeout=120",
                    "-o",
                    "Dpkg::Options::=--force-confdef",
                    "-o",
                    "Dpkg::Options::=--force-confold",
                    "--with-new-pkgs",
                    "upgrade",
                ],
                None,
            )
        }
        Op::EepromGet => Ok(match eeprom_configs(runner)? {
            (_, Some(staged)) => format!("{}\n{EEPROM_PENDING_NOTE}\n", staged.trim_end()),
            (live, None) => live,
        }),
        Op::EepromSet { key, on } => {
            let (live, pending) = eeprom_configs(runner)?;
            let current = pending.clone().unwrap_or_else(|| live.clone());
            let new = eeprom_edit(&current, key, *on)?;
            if new.trim() == current.trim() {
                return Ok("unchanged".into());
            }
            // Outside the helper's sandbox, like apt: rpi-eeprom-update stages the image and its
            // config in /boot/firmware; the bootloader flashes it at the next boot.
            let secs = EEPROM_SECS.to_string();
            let unit = ["/usr/bin/systemd-run", "--unit=flatline-eeprom", "--wait", "--pipe", "--quiet", "--collect"];
            // Back to what is running: drop the staged update instead of staging the same config
            // again (--apply also stages the newest bootloader image).
            let back = pending.is_some() && new.trim() == live.trim();
            let (code, out, err) = if back {
                runner.run_status("/usr/bin/timeout", &[&[secs.as_str()][..], &unit, &["/usr/bin/rpi-eeprom-update", "-r"]].concat())?
            } else {
                runner.write_private(EEPROM_CONF, &new)?;
                runner.run_status("/usr/bin/timeout", &[&[secs.as_str()][..], &unit, &["/usr/bin/rpi-eeprom-config", "--apply", EEPROM_CONF]].concat())?
            };
            match code {
                0 if back => Ok("EEPROM change cancelled: nothing pending".into()),
                0 => Ok(format!("{}\nEEPROM change staged: restart to apply", tail(&out, 4))),
                124 => Err(format!("rpi-eeprom-config did not finish in {EEPROM_SECS} s")),
                _ => Err(format!("rpi-eeprom-config failed ({code}): {}", tail(&err, 3))),
            }
        }
        Op::Service { name, action } => {
            let (_, show, _) = runner.run_status("/usr/bin/systemctl", &["show", "-p", "LoadState", "-p", "UnitFileState", name])?;
            let prop = |k: &str| show.lines().find_map(|l| l.strip_prefix(k).and_then(|v| v.strip_prefix('='))).unwrap_or("").trim().to_owned();
            if prop("LoadState") != "loaded" {
                return Err(format!("{name} is not a loaded service ({})", prop("LoadState")));
            }
            // only units an administrator installs to be switched on and off
            let file = prop("UnitFileState");
            if file != "enabled" && file != "disabled" {
                return Err(format!("{name} is {}: flatline only manages enabled or disabled services", if file.is_empty() { "without a unit file" } else { &file }));
            }
            let secs = SERVICE_SECS.to_string();
            let (code, out, err) = runner.run_status("/usr/bin/timeout", &[&secs, "/usr/bin/systemctl", action, name])?;
            match code {
                0 => Ok(tail(&format!("{out}\n{err}"), 2)),
                124 => Err(format!("{name} did not {action} in {SERVICE_SECS} s")),
                _ => Err(tail(&err, 2)),
            }
        }
        Op::SetPassword(pw) => {
            // Only the first password: while the account is locked (L) or has none (NP). Changing an
            // existing password must prove the current one, which `passwd` in a terminal does;
            // otherwise any process of the user could take over the account through this socket.
            let status = runner.run("/usr/bin/passwd", &["-S", user], None)?;
            let state = status.split_whitespace().nth(1).unwrap_or("");
            if state != "L" && state != "NP" {
                return Err("the account already has a password: change it with `passwd` in the terminal".into());
            }
            let line = format!("{user}:{pw}\n");
            runner
                .run("/usr/sbin/chpasswd", &[], Some(line.as_bytes()))
                // chpasswd's stderr could echo input; keep only that it failed.
                .map_err(|e| e.split(':').next().unwrap_or("chpasswd failed").to_owned())
        }
    }
}

/// uid of the process at the other end of a Unix socket.
pub fn peer_uid(stream: &UnixStream) -> std::io::Result<u32> {
    use std::os::fd::AsRawFd;
    let fd = stream.as_raw_fd();
    #[cfg(target_os = "linux")]
    {
        let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: valid fd, and cred/len point to a properly sized ucred.
        let rc = unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut cred as *mut libc::ucred).cast(), &mut len) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(cred.uid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let (mut uid, mut gid) = (0, 0);
        // SAFETY: valid fd and out-pointers.
        if unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(uid)
    }
}

/// Serve one connection: check the peer, read one line, run, answer. Returns a log line.
pub fn serve(stream: UnixStream, allowed_uid: u32, user: &str, roots: &Roots, runner: &mut dyn Runner) -> String {
    let mut stream = stream;
    let uid = match peer_uid(&stream) {
        Ok(uid) => uid,
        Err(e) => return format!("cannot read peer credentials: {e}"),
    };
    let reply = |s: &mut UnixStream, r: &Response| {
        let mut line = serde_json::to_string(r).unwrap_or_else(|_| r#"{"ok":false,"error":"internal"}"#.into());
        line.push('\n');
        let _ = s.write_all(line.as_bytes());
    };
    if !authorize(uid, allowed_uid) {
        reply(&mut stream, &Response::err("not allowed"));
        return format!("refused uid {uid}");
    }
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    let mut line = String::new();
    let read = BufReader::new((&stream).take(MAX_REQUEST as u64 + 1)).read_line(&mut line);
    match read {
        Err(e) => {
            reply(&mut stream, &Response::err(format!("cannot read the request: {e}")));
            return format!("uid {uid}: read error: {e}");
        }
        Ok(_) if line.len() > MAX_REQUEST || !line.ends_with('\n') => {
            reply(&mut stream, &Response::err("request too long or not one line"));
            return format!("uid {uid}: oversized or unterminated request");
        }
        Ok(_) => {}
    }
    let op = match parse(line.trim_end(), roots) {
        Ok(op) => op,
        Err(e) => {
            reply(&mut stream, &Response::err(&e));
            return format!("uid {uid}: rejected: {e}");
        }
    };
    let result = execute(&op, user, runner);
    let log = format!("uid {uid}: {} -> {}", op.name(), if result.is_ok() { "ok" } else { "failed" });
    reply(
        &mut stream,
        &match result {
            Ok(out) => Response::ok(out),
            Err(e) => Response::err(e),
        },
    );
    log
}

/// Client side: send one request and read the answer.
pub fn call(socket: &Path, op: &str, args: Value) -> Result<String, String> {
    let mut s = UnixStream::connect(socket).map_err(|e| format!("helper not running ({}): {e}", socket.display()))?;
    s.set_read_timeout(Some(client_timeout(op))).ok();
    let mut req = serde_json::to_string(&serde_json::json!({ "op": op, "args": args })).map_err(|e| e.to_string())?;
    req.push('\n');
    s.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let mut line = String::new();
    BufReader::new(&s).read_line(&mut line).map_err(|e| e.to_string())?;
    let r: Response = serde_json::from_str(&line).map_err(|e| format!("bad answer from the helper: {e}"))?;
    if r.ok {
        Ok(r.output)
    } else {
        Err(r.error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Tree(std::path::PathBuf);
    impl Tree {
        fn new() -> Self {
            let d = std::env::temp_dir().join(format!("flatline-helper-test-{}-{:?}", std::process::id(), std::thread::current().id()));
            let _ = std::fs::remove_dir_all(&d);
            for f in ["zoneinfo/America/Mexico_City", "zoneinfo/UTC", "xkb/us", "xkb/latam", "fonts/Lat15-TerminusBold16.psf.gz", "fonts/Lat15-TerminusBold20x10.psf.gz"] {
                let p = d.join(f);
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                std::fs::write(p, b"x").unwrap();
            }
            Tree(d)
        }
        fn roots(&self) -> Roots<'_> {
            // Leak-free: paths live as long as the tree.
            Roots { zoneinfo: Box::leak(self.0.join("zoneinfo").into_boxed_path()), xkb_symbols: Box::leak(self.0.join("xkb").into_boxed_path()), consolefonts: Box::leak(self.0.join("fonts").into_boxed_path()), sys_block: Box::leak(self.0.join("block").into_boxed_path()) }
        }
    }
    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn p(tree: &Tree, v: Value) -> Result<Op, String> {
        parse(&v.to_string(), &tree.roots())
    }

    #[derive(Default)]
    struct Record(Vec<String>, &'static str);
    impl Runner for Record {
        fn run(&mut self, program: &str, args: &[&str], stdin: Option<&[u8]>) -> Result<String, String> {
            self.0.push(format!("{program} {}{}", args.join(" "), if stdin.is_some() { " <stdin>" } else { "" }));
            if program == "/usr/bin/rpi-eeprom-config" && args == [EEPROM_PENDING] {
                return Ok("[all]\nPSU_MAX_CURRENT=5000\nBOOT_UART=1\nPOWER_OFF_ON_HALT=0\nBOOT_ORDER=0xf461\nNET_INSTALL_AT_POWER_ON=1\n".into());
            }
            if program == "/usr/bin/rpi-eeprom-config" {
                return Ok("[all]\nBOOT_UART=1\nPOWER_OFF_ON_HALT=0\nBOOT_ORDER=0xf461\nNET_INSTALL_AT_POWER_ON=1\n".into());
            }
            if program == "/usr/bin/passwd" {
                // passwd -S: "pi L 2026-12-09 0 99999 7 -1"
                return Ok(format!("pi {} 2026-12-09 0 99999 7 -1", if self.1.is_empty() { "L" } else { self.1 }));
            }
            Ok(String::new())
        }
        fn set_console_font_line(&mut self, file: &str) -> Result<(), String> {
            self.0.push(format!("FONT={file}"));
            Ok(())
        }
        fn set_fan_curve(&mut self, trips: &[u32; 4]) -> Result<(), String> {
            self.0.push(format!("FAN={trips:?}"));
            Ok(())
        }
        fn write_private(&mut self, path: &str, content: &str) -> Result<(), String> {
            self.0.push(format!("WRITE {path}: {}", content.trim_end().replace('\n', " | ")));
            Ok(())
        }
        fn run_status(&mut self, program: &str, args: &[&str]) -> Result<(i32, String, String), String> {
            self.0.push(format!("{program} {}", args.join(" ")));
            let cmd = args.join(" ");
            if program == "/usr/bin/systemctl" && cmd.contains("LoadState") {
                let show = match self.1 {
                    "missing" => "LoadState=not-found\nUnitFileState=\n",
                    "static" => "LoadState=loaded\nUnitFileState=static\n",
                    _ => "LoadState=loaded\nUnitFileState=enabled\n",
                };
                return Ok((0, show.into(), String::new()));
            }
            if program == "/usr/bin/systemctl" && args[0] == "show" {
                let st = match self.1 {
                    "running" => "ActiveState=active\nSubState=running\n",
                    "done" => "ActiveState=active\nSubState=exited\n",
                    "failed" => "ActiveState=failed\nSubState=failed\n",
                    _ => "ActiveState=inactive\nSubState=dead\n",
                };
                return Ok((0, st.into(), String::new()));
            }
            if program == "/usr/bin/systemctl" || cmd.contains("/usr/bin/systemctl") {
                return Ok((0, String::new(), String::new()));
            }
            if program == "/usr/bin/test" {
                return Ok((if self.1 == "pending" { 0 } else { 1 }, String::new(), String::new()));
            }
            if cmd.contains("rpi-eeprom-update -r") {
                return Ok((0, "Removing temporary files from previous EEPROM update".into(), String::new()));
            }
            if cmd.contains("rpi-eeprom-config --apply") {
                return Ok((0, "Updating bootloader EEPROM\n image: /lib/firmware/raspberrypi/bootloader-2712/default/pieeprom.bin\nEEPROM update pending. Please reboot to apply the update.".into(), String::new()));
            }
            if cmd.contains("apt-get") {
                return Ok(if self.1 == "offline" {
                    (0, "Reading package lists...".into(), "W: Failed to fetch http://deb.debian.org/debian/dists/trixie/InRelease  Temporary failure resolving 'deb.debian.org'\nW: Some index files failed to download.".into())
                } else {
                    (0, "Hit:1 http://deb.debian.org trixie InRelease\nReading package lists...".into(), String::new())
                });
            }
            Ok(if program == "/usr/bin/lsblk" {
                let mounted = if self.1 == "mounted" { r#"["/media/x"]"# } else { "[null]" };
                (0, format!(r#"{{"blockdevices":[{{"fstype":"ext4","mountpoints":{mounted}}}]}}"#), String::new())
            } else if cmd.contains("smartctl") && !cmd.contains("-d sat") && self.1 == "bridge" {
                (1, r#"{"smartctl":{"messages":[{"string":"/dev/sdb: Unknown USB bridge [0x152d:0x0578]"}]}}"#.into(), String::new())
            } else if cmd.contains("smartctl") {
                (0, r#"{"smart_status":{"passed":true}}"#.into(), String::new())
            } else if cmd.contains("dd ") {
                (0, String::new(), "64+0 records in\n64+0 records out\n268435456 bytes (268 MB, 256 MiB) copied, 2.9 s, 92.5 MB/s\n".into())
            } else {
                (4, "Pass 1: Checking inodes\nFree blocks count wrong".into(), String::new())
            })
        }
    }

    #[test]
    fn disk_ops_validate_the_device() {
        let t = Tree::new();
        for d in ["sda", "sda1", "nvme0n1", "mmcblk0"] {
            std::fs::create_dir_all(t.0.join("block").join(d)).unwrap();
        }
        std::fs::write(t.0.join("block/sda1/partition"), "1").unwrap();
        let req = |op: &str, dev: &str| p(&t, json!({"op": op, "args": {"device": dev}}));
        assert_eq!(req("disk-health", "sda"), Ok(Op::DiskHealth("sda".into())));
        assert_eq!(req("disk-read-test", "nvme0n1"), Ok(Op::DiskReadTest("nvme0n1".into())));
        assert_eq!(req("fs-check", "sda1"), Ok(Op::FsCheck("sda1".into())));
        assert!(req("disk-health", "sda1").is_err(), "health takes whole disks");
        for bad in ["sdz", "../sda", "/dev/sda", "sda;reboot", "loop0", "SDA", ""] {
            assert!(req("disk-health", bad).is_err(), "{bad}");
            assert!(req("fs-check", bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn disk_ops_run_read_only_commands() {
        let mut r = Record::default();
        assert_eq!(execute(&Op::DiskHealth("sda".into()), "pi", &mut r).unwrap(), r#"{"smart_status":{"passed":true}}"#);
        assert_eq!(r.0, ["/usr/bin/timeout 120 /usr/sbin/smartctl -j -a /dev/sda"]);
        let mut r = Record(vec![], "bridge");
        execute(&Op::DiskHealth("sdb".into()), "pi", &mut r).unwrap();
        assert_eq!(r.0[1], "/usr/bin/timeout 120 /usr/sbin/smartctl -j -a -d sat /dev/sdb", "retries through the SAT bridge");
        let mut r = Record::default();
        assert_eq!(execute(&Op::DiskReadTest("sda".into()), "pi", &mut r).unwrap(), "268435456 bytes (268 MB, 256 MiB) copied, 2.9 s, 92.5 MB/s");
        assert!(r.0[0].ends_with("dd if=/dev/sda of=/dev/null bs=4M count=64 iflag=direct"), "{:?}", r.0);
        let mut r = Record::default();
        let out = execute(&Op::FsCheck("sda1".into()), "pi", &mut r).unwrap();
        assert!(out.contains(r#""clean":false"#) && out.contains(r#""exit":4"#) && out.contains("e2fsck -f -n"), "{out}");
        assert_eq!(r.0[1], "/usr/bin/timeout 900 /usr/sbin/e2fsck -f -n /dev/sda1");
        let mut r = Record(vec![], "mounted");
        assert!(execute(&Op::FsCheck("sda1".into()), "pi", &mut r).unwrap_err().contains("mounted at /media/x"));
        assert_eq!(r.0.len(), 1, "nothing runs on a mounted filesystem");
        // every checker is read-only
        for t in ["ext4", "vfat", "exfat", "ntfs", "btrfs", "xfs", "f2fs", "hfsplus"] {
            let (_, args) = fs_check_command(t, "/dev/x").unwrap();
            assert!(args.iter().any(|a| a == "-n" || a == "--readonly" || a == "--dry-run"), "{t}: {args:?}");
        }
        assert!(fs_check_command("apfs", "/dev/x").is_none());
    }

    #[test]
    fn apt_refresh_reports_fetch_failures() {
        let mut r = Record::default();
        assert_eq!(execute(&Op::AptRefresh, "pi", &mut r).unwrap(), "Reading package lists...");
        assert_eq!(r.0, ["/usr/bin/timeout 320 /usr/bin/systemd-run --unit=flatline-apt-refresh --wait --pipe --quiet --collect --property=RuntimeMaxSec=300 /usr/bin/apt-get -q -o DPkg::Lock::Timeout=120 update"]);
        let mut r = Record(vec![], "offline");
        let e = execute(&Op::AptRefresh, "pi", &mut r).unwrap_err();
        assert!(e.contains("Temporary failure resolving"), "{e}");
    }

    #[test]
    fn apt_upgrade_runs_as_one_transient_unit() {
        let mut r = Record::default();
        execute(&Op::AptUpgrade, "pi", &mut r).unwrap();
        assert_eq!(r.0.len(), 2, "nothing to clear: {:?}", r.0);
        let run = &r.0[1];
        assert!(run.starts_with("/usr/bin/systemd-run --unit=flatline-apt-upgrade.service --remain-after-exit"), "{run}");
        assert!(run.ends_with("--with-new-pkgs upgrade") && !run.contains("full-upgrade") && !run.contains("remove"), "{run}");
        let mut r = Record(vec![], "running");
        assert_eq!(execute(&Op::AptUpgrade, "pi", &mut r).unwrap_err(), "an upgrade is already running");
        assert_eq!(r.0.len(), 1, "nothing starts while one runs");
        for earlier in ["done", "failed"] {
            let mut r = Record(vec![], earlier);
            execute(&Op::AptUpgrade, "pi", &mut r).unwrap();
            assert_eq!(r.0[1..3], ["/usr/bin/systemctl stop flatline-apt-upgrade.service".to_owned(), "/usr/bin/systemctl reset-failed flatline-apt-upgrade.service".to_owned()], "{earlier}");
            assert!(r.0[3].starts_with("/usr/bin/systemd-run"));
        }
    }

    #[test]
    fn eeprom_edits_only_the_two_fixes() {
        let conf = "[all]\nBOOT_UART=1\nNET_INSTALL_AT_POWER_ON=1\n";
        assert_eq!(eeprom_flags(conf), (false, false));
        let a = eeprom_edit(conf, "psu-5a", true).unwrap();
        assert_eq!(a, "[all]\nPSU_MAX_CURRENT=5000\nBOOT_UART=1\nNET_INSTALL_AT_POWER_ON=1\n");
        let b = eeprom_edit(&a, "no-netinstall", true).unwrap();
        assert_eq!(eeprom_flags(&b), (true, true));
        assert!(!b.contains("NET_INSTALL_AT_POWER_ON=1"), "the old value goes, not duplicated");
        // off removes the fix's line: back to the bootloader default
        assert_eq!(eeprom_flags(&eeprom_edit(&b, "psu-5a", false).unwrap()), (false, true));
        // ...but leaves a value it did not set
        assert_eq!(eeprom_edit("PSU_MAX_CURRENT=3000\n", "psu-5a", false).unwrap(), "PSU_MAX_CURRENT=3000\n");
        assert_eq!(eeprom_edit("BOOT_UART=1\n", "psu-5a", true).unwrap(), "PSU_MAX_CURRENT=5000\nBOOT_UART=1\n");
        assert!(eeprom_edit(conf, "BOOT_ORDER", true).is_err());

        let roots = Roots::default();
        assert!(parse(r#"{"op":"eeprom-set","args":{"key":"BOOT_ORDER","on":true}}"#, &roots).is_err());
        assert!(parse(r#"{"op":"eeprom-set","args":{"key":"psu-5a"}}"#, &roots).is_err());
        let op = parse(r#"{"op":"eeprom-set","args":{"key":"psu-5a","on":true}}"#, &roots).unwrap();
        let mut r = Record::default();
        let out = execute(&op, "pi", &mut r).unwrap();
        assert!(out.contains("restart"));
        assert!(r.0.iter().any(|c| c.starts_with("WRITE /run/flatline/eeprom.conf: [all] | PSU_MAX_CURRENT=5000")), "{:?}", r.0);
        assert!(r.0.iter().any(|c| c.contains("systemd-run --unit=flatline-eeprom --wait --pipe --quiet --collect /usr/bin/rpi-eeprom-config --apply /run/flatline/eeprom.conf")), "{:?}", r.0);
        // already as wanted: nothing written, nothing applied
        let op = parse(r#"{"op":"eeprom-set","args":{"key":"no-netinstall","on":false}}"#, &roots).unwrap();
        let mut r = Record::default();
        assert_eq!(execute(&op, "pi", &mut r).unwrap(), "unchanged");
        assert!(!r.0.iter().any(|c| c.starts_with("WRITE") || c.contains("--apply")));
        // 5 A staged, not yet applied: get reports the staged config and says so
        let mut r = Record(Vec::new(), "pending");
        let got = execute(&Op::EepromGet, "pi", &mut r).unwrap();
        assert_eq!(eeprom_flags(&got), (true, false));
        assert!(got.contains(EEPROM_PENDING_NOTE));
        // turning it off again cancels the staged update instead of saying "unchanged"
        let op = parse(r#"{"op":"eeprom-set","args":{"key":"psu-5a","on":false}}"#, &roots).unwrap();
        let mut r = Record(Vec::new(), "pending");
        assert_eq!(execute(&op, "pi", &mut r).unwrap(), "EEPROM change cancelled: nothing pending");
        assert!(r.0.iter().any(|c| c.contains("--collect /usr/bin/rpi-eeprom-update -r")), "{:?}", r.0);
        assert!(!r.0.iter().any(|c| c.starts_with("WRITE") || c.contains("--apply")));
        // a second fix on top of the staged one keeps the first
        let op = parse(r#"{"op":"eeprom-set","args":{"key":"no-netinstall","on":true}}"#, &roots).unwrap();
        let mut r = Record(Vec::new(), "pending");
        execute(&op, "pi", &mut r).unwrap();
        assert!(r.0.iter().any(|c| c.starts_with("WRITE") && c.contains("PSU_MAX_CURRENT=5000") && c.contains("NET_INSTALL_AT_POWER_ON=0")), "{:?}", r.0);
    }

    #[test]
    fn service_validates_name_action_and_protection() {
        let t = Tree::new();
        let req = |name: &str, action: &str| p(&t, json!({"op":"service","args":{"name":name,"action":action}}));
        assert_eq!(req("cron.service", "restart"), Ok(Op::Service { name: "cron.service".into(), action: "restart" }));
        assert_eq!(req("avahi-daemon.service", "stop"), Ok(Op::Service { name: "avahi-daemon.service".into(), action: "stop" }));
        for (name, action) in [("cron.service", "mask"), ("cron.service", "kill"), ("cron", "start"), ("cron.timer", "start"), ("-x.service", "start"), ("../x.service", "start"), ("a b.service", "start"), (".service", "start")] {
            assert!(req(name, action).is_err(), "{name} {action}");
        }
        // what flatline runs on, and whatever gives a shell or ends the system (debug-shell is a
        // root shell on tty9; a getty instance is a login prompt)
        for name in [
            "flatline.service", "flatline-helper.service", "pocketterm-keys.service", "dbus.service", "systemd-logind.service", "user@1000.service",
            "getty@tty1.service", "getty@tty2.service", "serial-getty@ttyAMA10.service", "autovt@tty3.service", "console-getty.service",
            "NetworkManager.service", "flatline-apt-upgrade.service", "debug-shell.service", "rescue.service", "emergency.service",
            "reboot.service", "poweroff.service", "halt.service", "kexec.service", "any@thing.service",
        ] {
            let e = req(name, "stop").unwrap_err();
            assert!(e.contains("protected"), "{name}: {e}");
        }
        assert!(p(&t, json!({"op":"service","args":{"name":"cron.service","action":"stop","now":true}})).is_err());
        let mut r = Record::default();
        execute(&Op::Service { name: "cron.service".into(), action: "restart" }, "pi", &mut r).unwrap();
        assert_eq!(r.0, ["/usr/bin/systemctl show -p LoadState -p UnitFileState cron.service", "/usr/bin/timeout 100 /usr/bin/systemctl restart cron.service"]);
        let mut r = Record(vec![], "static");
        assert!(execute(&Op::Service { name: "alsa-restore.service".into(), action: "start" }, "pi", &mut r).unwrap_err().contains("static"));
        assert_eq!(r.0.len(), 1, "a static unit is never run");
        let mut r = Record(vec![], "missing");
        assert!(execute(&Op::Service { name: "nope.service".into(), action: "start" }, "pi", &mut r).unwrap_err().contains("not a loaded service"));
        assert_eq!(r.0.len(), 1);
    }

    #[test]
    fn fan_curve_presets_only() {
        let t = Tree::new();
        assert_eq!(p(&t, json!({"op":"set-fan-curve","args":{"preset":"max"}})), Ok(Op::SetFanCurve("max")));
        assert!(p(&t, json!({"op":"set-fan-curve","args":{"preset":"turbo"}})).is_err());
        assert!(p(&t, json!({"op":"set-fan-curve","args":{"preset":"max","temp":1}})).is_err());
        let mut r = Record::default();
        execute(&Op::SetFanCurve("quiet"), "pi", &mut r).unwrap();
        assert_eq!(r.0, ["FAN=[50000, 60000, 67000, 75000]"]);
        assert_eq!(fan_preset_of(&[42000, 50000, 58000, 66000]), Some("cool"));
        assert_eq!(fan_preset_of(&[41000, 50000, 58000, 66000]), None);
    }

    #[test]
    fn fan_block_replaces_only_its_lines() {
        let cool = FAN_PRESETS[2].1;
        let block = fan_block(&cool);
        assert!(block.starts_with(FAN_BEGIN) && block.ends_with(&format!("{FAN_END}\n")));
        assert!(block.contains("dtparam=fan_temp0=42000\ndtparam=fan_temp0_hyst=4000\ndtparam=fan_temp0_speed=90\n"));
        assert!(block.contains("dtparam=fan_temp3=66000"));
        // appended when missing, with a blank line, and the rest kept
        let base = "dtparam=audio=on\n[pi5]\nfoo=1";
        let added = replace_fan_block(base, &cool);
        assert_eq!(added, format!("dtparam=audio=on\n[pi5]\nfoo=1\n\n{block}"));
        // replaced in place, before and after untouched
        let with = format!("a=1\n\n{block}b=2\n");
        let max = FAN_PRESETS[3].1;
        let out = replace_fan_block(&with, &max);
        assert_eq!(out, format!("a=1\n\n{}b=2\n", fan_block(&max)));
        // idempotent
        assert_eq!(replace_fan_block(&out, &max), out);
        // a block at the very end
        let tail = format!("a=1\n{block}");
        assert_eq!(replace_fan_block(&tail, &max), format!("a=1\n{}", fan_block(&max)));
    }

    #[test]
    fn accepts_every_listed_operation() {
        let t = Tree::new();
        let cases = [
            (json!({"op":"ping"}), Op::Ping),
            (json!({"op":"hw-info"}), Op::HwInfo),
            (json!({"op":"set-hostname","args":{"name":"pocketterm"}}), Op::SetHostname("pocketterm".into())),
            (json!({"op":"set-ssh","args":{"enabled":false}}), Op::SetSsh(false)),
            (json!({"op":"set-timezone","args":{"zone":"America/Mexico_City"}}), Op::SetTimezone("America/Mexico_City".into())),
            (json!({"op":"set-ntp","args":{"enabled":true}}), Op::SetNtp(true)),
            (json!({"op":"set-keyboard","args":{"layout":"latam"}}), Op::SetKeyboard { layout: "latam".into(), variant: "".into() }),
            (json!({"op":"set-keyboard","args":{"layout":"us","variant":"intl"}}), Op::SetKeyboard { layout: "us".into(), variant: "intl".into() }),
            (json!({"op":"set-console-font","args":{"size":"8x16"}}), Op::SetConsoleFont("Lat15-TerminusBold16.psf.gz".into())),
            (json!({"op":"set-console-font","args":{"size":"10x20"}}), Op::SetConsoleFont("Lat15-TerminusBold20x10.psf.gz".into())),
            (json!({"op":"set-interface","args":{"name":"i2c","enabled":true}}), Op::SetInterface { name: "i2c".into(), enabled: true }),
            (json!({"op":"set-boot-mode","args":{"mode":"console"}}), Op::SetBootHome(false)),
            (json!({"op":"set-password","args":{"password":"correct horse"}}), Op::SetPassword("correct horse".into())),
        ];
        for (req, want) in cases {
            assert_eq!(p(&t, req.clone()), Ok(want), "{req}");
        }
    }

    #[test]
    fn rejects_anything_off_the_list() {
        let t = Tree::new();
        let bad = [
            json!({"op":"run","args":{"cmd":"rm -rf /"}}),
            json!({"op":"set-hostname","args":{"name":"Bad_Name"}}),
            json!({"op":"set-hostname","args":{"name":"-x"}}),
            json!({"op":"set-hostname","args":{"name":"pocketterm; reboot"}}),
            json!({"op":"set-hostname","args":{"name":"a","extra":1}}),
            json!({"op":"set-hostname"}),
            json!({"op":"set-ssh","args":{"enabled":"yes"}}),
            json!({"op":"set-timezone","args":{"zone":"../../etc/passwd"}}),
            json!({"op":"set-timezone","args":{"zone":"/etc/passwd"}}),
            json!({"op":"set-timezone","args":{"zone":"Mars/Olympus"}}),
            json!({"op":"set-keyboard","args":{"layout":"../us"}}),
            json!({"op":"set-keyboard","args":{"layout":"us","variant":"a b"}}),
            json!({"op":"set-console-font","args":{"size":"99x99"}}),
            json!({"op":"set-console-font","args":{"size":"8x16/../../x"}}),
            json!({"op":"set-interface","args":{"name":"camera","enabled":true}}),
            json!({"op":"set-boot-mode","args":{"mode":"desktop"}}),
            json!({"op":"set-password","args":{"password":"a\nroot:x"}}),
            json!({"op":"set-password","args":{"password":""}}),
            json!({"op":"ping","extra":true}),
        ];
        for req in bad {
            assert!(p(&t, req.clone()).is_err(), "accepted {req}");
        }
        assert!(parse("not json", &t.roots()).is_err());
    }

    #[test]
    fn authorizes_only_the_user_and_root() {
        assert!(authorize(1000, 1000));
        assert!(authorize(0, 1000));
        assert!(!authorize(1001, 1000));
        assert!(!authorize(65534, 1000));
    }

    #[test]
    fn commands_are_fixed_programs_and_passwords_go_by_stdin() {
        let mut r = Record::default();
        execute(&Op::SetSsh(true), "pi", &mut r).unwrap();
        execute(&Op::SetInterface { name: "spi".into(), enabled: false }, "pi", &mut r).unwrap();
        execute(&Op::SetConsoleFont("Lat15-TerminusBold16.psf.gz".into()), "pi", &mut r).unwrap();
        execute(&Op::SetPassword("s3cret".into()), "pi", &mut r).unwrap();
        assert_eq!(
            r.0,
            [
                "/usr/bin/systemctl enable --now ssh",
                "/usr/bin/raspi-config nonint do_spi 1",
                "FONT=Lat15-TerminusBold16.psf.gz",
                "/usr/bin/setupcon --force --save",
                "/usr/bin/passwd -S pi",
                "/usr/sbin/chpasswd  <stdin>",
            ]
        );
        assert!(!r.0.iter().any(|c| c.contains("s3cret")));
    }

    #[test]
    fn set_password_only_sets_the_first_password() {
        for (state, allowed) in [("L", true), ("NP", true), ("P", false)] {
            let mut r = Record(vec![], state);
            let res = execute(&Op::SetPassword("s3cret".into()), "pi", &mut r);
            assert_eq!(res.is_ok(), allowed, "state {state}: {res:?}");
            assert_eq!(r.0.iter().any(|c| c.contains("chpasswd")), allowed, "state {state}");
        }
    }

    /// A real socket: the allowed uid gets an answer and the command runs; any other configured uid
    /// is refused and nothing runs.
    #[test]
    fn socket_end_to_end() {
        let t = Tree::new();
        let dir = std::env::temp_dir().join(format!("flh-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let sock = dir.join("h.sock");
        let _ = std::fs::remove_file(&sock);
        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        // SAFETY: getuid never fails.
        let me = unsafe { libc::getuid() };
        let roots = t.roots();

        for (allowed, expect_ok) in [(me, true), (me.wrapping_add(4242), false)] {
            let sock2 = sock.clone();
            let client = std::thread::spawn(move || call(&sock2, "set-hostname", json!({"name": "pocketterm"})));
            let (stream, _) = listener.accept().unwrap();
            let mut rec = Record::default();
            let log = serve(stream, allowed, "pi", &roots, &mut rec);
            let answer = client.join().unwrap();
            if expect_ok || me == 0 {
                assert!(answer.is_ok(), "{answer:?} / {log}");
                assert_eq!(rec.0, ["/usr/bin/hostnamectl set-hostname pocketterm"]);
            } else {
                assert_eq!(answer, Err("not allowed".into()), "{log}");
                assert!(rec.0.is_empty());
                assert!(log.starts_with("refused uid"));
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

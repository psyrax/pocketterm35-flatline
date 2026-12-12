//! External apps: programs that need the whole display, so flatline-session runs them with home
//! closed (Slint's KMS backend cannot share the screen). Home writes only an id to the launch file;
//! the session looks it up in this closed list and never executes anything taken from the file.

use std::path::{Path, PathBuf};

pub struct ExternalApp {
    pub id: &'static str,
    pub program: &'static str,
    pub args: &'static [&'static str],
    /// Extra environment, on top of the session's.
    pub env: &'static [(&'static str, &'static str)],
    /// Run against Debian's Mesa from DEBIAN_MESA_LIB instead of the system one, when it is there.
    pub debian_mesa: bool,
}

/// Debian's Mesa, unpacked by pocketterm35's post-boot.sh (section 9). Raspberry Pi's Mesa 26.2.8
/// segfaults in glTexSubImage while Kine plays software-decoded video; Debian's 25.0.7 does not
pub const DEBIAN_MESA_LIB: &str = "/opt/pocketterm/mesa-debian/lib";

impl ExternalApp {
    /// The environment to launch with: `env`, plus the Debian Mesa variables when the app asks for
    /// them and the folder is complete. The second value says why they were left out, for the log.
    pub fn launch_env(&self) -> (Vec<(String, String)>, Option<String>) {
        self.launch_env_from(Path::new(DEBIAN_MESA_LIB), std::env::var("LD_LIBRARY_PATH").ok())
    }

    fn launch_env_from(&self, mesa: &Path, ld_path: Option<String>) -> (Vec<(String, String)>, Option<String>) {
        let mut env: Vec<(String, String)> = self.env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        if !self.debian_mesa {
            return (env, None);
        }
        // GBM_BACKENDS_PATH has no fallback: pointed at a missing folder, libgbm finds no backend
        // and the app cannot open the display. So check before setting anything.
        let backend = mesa.join("gbm").join("dri_gbm.so");
        if !backend.is_file() {
            return (env, Some(format!("{} missing; {} uses the system Mesa", backend.display(), self.id)));
        }
        let lib = mesa.display().to_string();
        let ld = match ld_path.filter(|p| !p.is_empty()) {
            Some(rest) => format!("{lib}:{rest}"),
            None => lib.clone(),
        };
        env.push(("LD_LIBRARY_PATH".into(), ld));
        env.push(("GBM_BACKENDS_PATH".into(), format!("{lib}/gbm")));
        env.push(("LIBGL_DRIVERS_PATH".into(), format!("{lib}/dri")));
        (env, None)
    }
}

/// Qt apps draw straight to KMS, like home. Kept in one place so Sono and Kine match.
const QT_KMS: &[(&str, &str)] = &[
    ("QT_QPA_PLATFORM", "eglfs"),
    ("QT_QPA_EGLFS_KMS_ATOMIC", "1"),
    // card0 on the Pi 5 is v3d (render only): the config names the vc4 display card.
    ("QT_QPA_EGLFS_KMS_CONFIG", "/usr/share/flatline/eglfs-kms.json"),
    ("QT_QPA_EGLFS_HIDECURSOR", "1"),
    ("QT_QPA_EVDEV_KEYBOARD_PARAMETERS", "grab=0"),
    ("QT_QUICK_CONTROLS_STYLE", "Basic"),
    // Their UI is designed at 1280x720; at 640x480 it would scale to 0.5. 1.3x on top reads well and
    // still fits (checked with offscreen captures at 1.0 / 1.3 / 1.5 on 2026-12-10; 1.5 overflows).
    ("ALLY_ESCALA", "1.3"),
    // maps the face buttons, Start and Select
    ("ALLY_POCKETTERM", "1"),
];

pub const EXTERNAL: &[ExternalApp] = &[
    ExternalApp { id: "sono", program: "/opt/ally-media/bin/sono", args: &[], env: QT_KMS, debian_mesa: false },
    ExternalApp { id: "kine", program: "/opt/ally-media/bin/ally-player", args: &[], env: QT_KMS, debian_mesa: true },
];

pub fn find(id: &str) -> Option<&'static ExternalApp> {
    EXTERNAL.iter().find(|a| a.id == id)
}

/// Where home leaves the id of the app to run: $XDG_RUNTIME_DIR/flatline/launch (per-user tmpfs).
pub fn launch_file() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("flatline").join("launch")
}

/// Home side: record the id (only ids from the list are accepted).
pub fn request(id: &str) -> Result<(), String> {
    find(id).ok_or_else(|| format!("unknown app {id}"))?;
    let path = launch_file();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    std::fs::write(&path, id).map_err(|e| format!("{}: {e}", path.display()))
}

/// Session side: take the request (the file is removed), and resolve it.
pub fn take_request() -> Result<&'static ExternalApp, String> {
    let path = launch_file();
    let id = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let _ = std::fs::remove_file(&path);
    find(id.trim()).ok_or_else(|| format!("unknown app {:?}", id.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_listed_ids_resolve() {
        assert!(find("sono").is_some());
        assert!(find("kine").is_some());
        assert!(find("/bin/sh").is_none());
        assert!(find("sono; rm -rf /").is_none());
        assert!(request("../../etc/passwd").is_err());
    }

    fn value<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
        env.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    #[test]
    fn debian_mesa_only_when_the_folder_is_complete() {
        let dir = std::env::temp_dir().join(format!("flatline-mesa-test-{}", std::process::id()));
        let kine = find("kine").unwrap();
        let sono = find("sono").unwrap();

        // missing folder: system Mesa, and a reason for the log
        let (env, why) = kine.launch_env_from(&dir, None);
        assert!(value(&env, "GBM_BACKENDS_PATH").is_none());
        assert!(why.unwrap().contains("system Mesa"));

        std::fs::create_dir_all(dir.join("gbm")).unwrap();
        std::fs::write(dir.join("gbm/dri_gbm.so"), b"").unwrap();
        let lib = dir.display().to_string();

        let (env, why) = kine.launch_env_from(&dir, None);
        assert!(why.is_none());
        assert_eq!(value(&env, "LD_LIBRARY_PATH"), Some(lib.as_str()));
        assert_eq!(value(&env, "GBM_BACKENDS_PATH"), Some(format!("{lib}/gbm").as_str()));
        assert_eq!(value(&env, "LIBGL_DRIVERS_PATH"), Some(format!("{lib}/dri").as_str()));
        assert_eq!(value(&env, "QT_QPA_PLATFORM"), Some("eglfs"), "the Qt variables stay");

        // an existing LD_LIBRARY_PATH is kept, after ours
        let (env, _) = kine.launch_env_from(&dir, Some("/x".into()));
        assert_eq!(value(&env, "LD_LIBRARY_PATH"), Some(format!("{lib}:/x").as_str()));

        // Sono never gets it
        let (env, why) = sono.launch_env_from(&dir, None);
        assert!(why.is_none() && value(&env, "GBM_BACKENDS_PATH").is_none());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn request_round_trip() {
        let dir = std::env::temp_dir().join(format!("flatline-apps-test-{}", std::process::id()));
        // SAFETY: tests in this module run single-threaded with respect to this variable.
        unsafe { std::env::set_var("XDG_RUNTIME_DIR", &dir) };
        request("kine").unwrap();
        assert_eq!(take_request().unwrap().id, "kine");
        assert!(take_request().is_err(), "the request is consumed");
        std::fs::write(launch_file(), "nope").unwrap();
        assert!(take_request().is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}

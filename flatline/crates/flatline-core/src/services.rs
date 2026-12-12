//! The Services app: which systemd services to show, in what order, and their details.
//! Spec: vault Flatline/SPEC-actualizaciones-servicios.md.

use serde_json::Value;

pub const UNITS_ARGS: &[&str] = &["list-units", "--type=service", "--all", "--output=json", "--no-pager"];
pub const FILES_ARGS: &[&str] = &["list-unit-files", "--type=service", "--output=json", "--no-pager"];
pub const SHOW_PROPS: &[&str] = &["Description", "ActiveState", "SubState", "UnitFileState", "ActiveEnterTimestamp", "MemoryCurrent", "MainPID", "Result"];

pub use flatline_helper::protected_service as protected;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Service {
    pub name: String,
    pub description: String,
    /// "active", "inactive", "failed"...
    pub active: String,
    /// "running", "exited", "dead"...
    pub sub: String,
    /// "enabled", "disabled", "static"... empty for an instance without its own file.
    pub file_state: String,
}

impl Service {
    pub fn running(&self) -> bool {
        self.active == "active" && self.sub == "running"
    }
    pub fn failed(&self) -> bool {
        self.active == "failed"
    }
    pub fn enabled(&self) -> bool {
        self.file_state.starts_with("enabled")
    }
}

fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

/// Join `systemctl list-units` and `list-unit-files` (both --output=json) into the services worth
/// managing: those with an enabled or disabled file, plus whatever runs or failed. systemd's own
/// units only when they failed; templates never.
pub fn merge(units: &str, files: &str) -> Result<Vec<Service>, String> {
    let units: Vec<Value> = serde_json::from_str(units).map_err(|e| format!("systemctl list-units: {e}"))?;
    let files: Vec<Value> = serde_json::from_str(files).map_err(|e| format!("systemctl list-unit-files: {e}"))?;
    let state_of = |name: &str| files.iter().find(|f| str_of(f, "unit_file") == name).map(|f| str_of(f, "state").to_owned()).unwrap_or_default();
    let mut out: Vec<Service> = Vec::new();
    for u in &units {
        let name = str_of(u, "unit");
        let s = Service { name: name.into(), description: str_of(u, "description").into(), active: str_of(u, "active").into(), sub: str_of(u, "sub").into(), file_state: state_of(name) };
        out.push(s);
    }
    // enabled/disabled files that are not loaded (a disabled service nobody started)
    for f in &files {
        let name = str_of(f, "unit_file");
        if !out.iter().any(|s| s.name == name) {
            out.push(Service { name: name.into(), description: String::new(), active: "inactive".into(), sub: "dead".into(), file_state: str_of(f, "state").into() });
        }
    }
    out.retain(|s| {
        let managed = s.enabled() || s.file_state == "disabled";
        let live = s.failed() || s.running();
        // template instances (getty@tty2...) are never managed: the helper refuses them
        !s.name.contains('@') && (s.failed() || ((managed || live) && !s.name.starts_with("systemd-")))
    });
    out.sort_by(|a, b| (!a.failed(), !a.running(), &a.name).cmp(&(!b.failed(), !b.running(), &b.name)));
    Ok(out)
}

/// `systemctl show -p ...` as (key, value) pairs, in the order given.
pub fn parse_show(text: &str) -> Vec<(String, String)> {
    text.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_owned(), v.to_owned())).collect()
}

pub const MOCK_UNITS: &str = r#"[
{"unit":"avahi-daemon.service","load":"loaded","active":"active","sub":"running","description":"Avahi mDNS/DNS-SD Stack"},
{"unit":"cron.service","load":"loaded","active":"active","sub":"running","description":"Regular background program processing daemon"},
{"unit":"flatline-helper.service","load":"loaded","active":"active","sub":"running","description":"Flatline root helper (closed list of system operations)"},
{"unit":"getty@tty2.service","load":"loaded","active":"active","sub":"running","description":"Getty on tty2"},
{"unit":"keyboard-setup.service","load":"loaded","active":"active","sub":"exited","description":"Set the console keyboard layout"},
{"unit":"smartmontools.service","load":"loaded","active":"failed","sub":"failed","description":"Self Monitoring and Reporting Technology (SMART) Daemon"},
{"unit":"ssh.service","load":"loaded","active":"active","sub":"running","description":"OpenBSD Secure Shell server"},
{"unit":"systemd-journald.service","load":"loaded","active":"active","sub":"running","description":"Journal Service"},
{"unit":"alsa-restore.service","load":"loaded","active":"active","sub":"exited","description":"Save/Restore Sound Card State"}
]"#;

pub const MOCK_FILES: &str = r#"[
{"unit_file":"alsa-restore.service","state":"static","preset":null},
{"unit_file":"avahi-daemon.service","state":"enabled","preset":"enabled"},
{"unit_file":"bluetooth.service","state":"disabled","preset":"enabled"},
{"unit_file":"cron.service","state":"enabled","preset":"enabled"},
{"unit_file":"flatline-helper.service","state":"enabled","preset":"enabled"},
{"unit_file":"getty@.service","state":"enabled","preset":"enabled"},
{"unit_file":"keyboard-setup.service","state":"enabled","preset":"enabled"},
{"unit_file":"smartmontools.service","state":"disabled","preset":"enabled"},
{"unit_file":"ssh.service","state":"enabled","preset":"enabled"},
{"unit_file":"systemd-journald.service","state":"static","preset":null}
]"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_what_can_be_managed_failed_first() {
        let s = merge(MOCK_UNITS, MOCK_FILES).unwrap();
        let names: Vec<&str> = s.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            ["smartmontools.service", "avahi-daemon.service", "cron.service", "flatline-helper.service", "ssh.service", "bluetooth.service", "keyboard-setup.service"],
            "failed, running, then the rest; no static, no systemd-*, no template or instance"
        );
        let bt = s.iter().find(|s| s.name == "bluetooth.service").unwrap();
        assert_eq!((bt.active.as_str(), bt.file_state.as_str()), ("inactive", "disabled"), "a disabled unit that is not loaded still shows");
        assert!(s[0].failed() && !s[0].enabled() && s[2].running() && s[2].enabled());
        assert!(merge("nope", MOCK_FILES).is_err());
    }

    #[test]
    fn reads_show_output() {
        let p = parse_show("Description=OpenBSD Secure Shell server\nActiveState=active\nMemoryCurrent=[not set]\n");
        assert_eq!(p[0], ("Description".into(), "OpenBSD Secure Shell server".into()));
        assert_eq!(p[2].1, "[not set]");
    }
}

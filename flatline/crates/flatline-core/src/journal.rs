//! The System log app's reading of the systemd journal: which `journalctl` arguments each view
//! uses, and the parse of its `-o json` output (one object per line). Read-only, as the user: the
//! account is in the adm group. Spec: vault Flatline/SPEC-registro.md.

use serde_json::Value;

/// Entries per view, newest first.
pub const LIMIT: &str = "300";

/// One view of the journal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Filter {
    All,
    Warnings,
    Errors,
    Kernel,
    PreviousBoot,
    PreviousErrors,
    /// One systemd unit, this boot.
    Unit(String),
    /// One syslog identifier (for entries outside a service), this boot.
    Ident(String),
}

impl Filter {
    /// The ids the menu uses for the fixed views, in menu order.
    pub const FIXED: [&'static str; 6] = ["all", "warnings", "errors", "kernel", "previous", "previous-errors"];

    pub fn from_id(id: &str) -> Option<Filter> {
        Some(match id {
            "all" => Filter::All,
            "warnings" => Filter::Warnings,
            "errors" => Filter::Errors,
            "kernel" => Filter::Kernel,
            "previous" => Filter::PreviousBoot,
            "previous-errors" => Filter::PreviousErrors,
            _ => return None,
        })
    }

    pub fn id(&self) -> &'static str {
        match self {
            Filter::All => "all",
            Filter::Warnings => "warnings",
            Filter::Errors => "errors",
            Filter::Kernel => "kernel",
            Filter::PreviousBoot => "previous",
            Filter::PreviousErrors => "previous-errors",
            Filter::Unit(_) | Filter::Ident(_) => "source",
        }
    }

    /// The full `journalctl` argument list for this view.
    pub fn args(&self) -> Vec<String> {
        let mut a: Vec<String> = ["--no-pager", "-q", "-r", "-o", "json", "-n", LIMIT].map(String::from).to_vec();
        let boot = match self {
            Filter::PreviousBoot | Filter::PreviousErrors => "-1",
            _ => "0",
        };
        a.extend(["-b".into(), boot.into()]);
        match self {
            Filter::Warnings => a.extend(["-p".into(), "warning".into()]),
            Filter::Errors | Filter::PreviousErrors => a.extend(["-p".into(), "err".into()]),
            Filter::Kernel => a.push("-k".into()),
            Filter::Unit(u) => a.extend(["-u".into(), u.clone()]),
            Filter::Ident(t) => a.extend(["-t".into(), t.clone()]),
            Filter::All | Filter::PreviousBoot => {}
        }
        a
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Microseconds since the epoch.
    pub time_us: i64,
    /// 0 (emerg) to 7 (debug); 6 when the entry has none.
    pub priority: u8,
    /// SYSLOG_IDENTIFIER, else _COMM, else "?".
    pub ident: String,
    /// _SYSTEMD_UNIT, or UNIT for systemd's own messages about a unit; may be empty.
    pub unit: String,
    pub pid: String,
    pub boot: String,
    pub message: String,
}

impl Entry {
    pub fn is_error(&self) -> bool {
        self.priority <= 3
    }

    pub fn is_warning(&self) -> bool {
        self.priority == 4
    }

    /// The filter "only this source": the unit when the entry is from a service, else its identifier.
    pub fn source_filter(&self) -> Filter {
        if self.unit.is_empty() {
            Filter::Ident(self.ident.clone())
        } else {
            Filter::Unit(self.unit.clone())
        }
    }
}

pub fn priority_name(p: u8) -> &'static str {
    match p {
        0 => "emerg",
        1 => "alert",
        2 => "crit",
        3 => "err",
        4 => "warning",
        5 => "notice",
        6 => "info",
        _ => "debug",
    }
}

/// A journal field: a string, or an array of bytes when the value is not valid text.
fn field(o: &Value, key: &str) -> Option<String> {
    match o.get(key)? {
        Value::String(s) => Some(s.clone()),
        Value::Array(bytes) => {
            let b: Vec<u8> = bytes.iter().filter_map(|v| v.as_u64()).map(|n| n as u8).collect();
            Some(String::from_utf8_lossy(&b).into_owned())
        }
        // a field repeated in one entry comes as an array of strings; it is not bytes
        _ => None,
    }
}

/// Parse `journalctl -o json` output. A line that is not an object is skipped, so one bad entry
/// does not empty the view.
pub fn parse(text: &str) -> Vec<Entry> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|o| o.is_object())
        .map(|o| {
            let ident = field(&o, "SYSLOG_IDENTIFIER").or_else(|| field(&o, "_COMM")).unwrap_or_else(|| "?".into());
            let unit = field(&o, "_SYSTEMD_UNIT").filter(|u| u != "init.scope").or_else(|| field(&o, "UNIT")).unwrap_or_default();
            Entry {
                time_us: field(&o, "__REALTIME_TIMESTAMP").and_then(|t| t.parse().ok()).unwrap_or(0),
                priority: field(&o, "PRIORITY").and_then(|p| p.parse().ok()).filter(|p: &u8| *p <= 7).unwrap_or(6),
                ident,
                unit,
                pid: field(&o, "_PID").unwrap_or_default(),
                boot: field(&o, "_BOOT_ID").unwrap_or_default(),
                message: field(&o, "MESSAGE").unwrap_or_default().trim_end().to_owned(),
            }
        })
        .collect()
}

/// For `--mock`: newest first, as `journalctl -r` gives them.
pub const MOCK: &str = r#"{"__REALTIME_TIMESTAMP":"1797104570781045","PRIORITY":"6","SYSLOG_IDENTIFIER":"systemd-logind","_SYSTEMD_UNIT":"systemd-logind.service","_PID":"756","_BOOT_ID":"0595d45c","MESSAGE":"New session 8 of user user."}
{"__REALTIME_TIMESTAMP":"1797104510000000","PRIORITY":"3","SYSLOG_IDENTIFIER":"smartd","_SYSTEMD_UNIT":"smartmontools.service","_PID":"1201","_BOOT_ID":"0595d45c","MESSAGE":"Unable to monitor any SMART enabled devices. Try debug (-d) option. Exiting..."}
{"__REALTIME_TIMESTAMP":"1797104450000000","PRIORITY":"4","SYSLOG_IDENTIFIER":"kernel","_BOOT_ID":"0595d45c","MESSAGE":"hwmon hwmon3: Undervoltage detected!"}
{"__REALTIME_TIMESTAMP":"1797104390000000","PRIORITY":"6","SYSLOG_IDENTIFIER":"NetworkManager","_SYSTEMD_UNIT":"NetworkManager.service","_PID":"702","_BOOT_ID":"0595d45c","MESSAGE":"<info>  [1797104390.0123] device (wlan0): state change: config -> ip-config (reason 'none', managed-type: 'full')"}
{"__REALTIME_TIMESTAMP":"1797104330000000","PRIORITY":"5","SYSLOG_IDENTIFIER":"systemd","_SYSTEMD_UNIT":"init.scope","UNIT":"cron.service","_PID":"1","_BOOT_ID":"0595d45c","MESSAGE":"Started cron.service - Regular background program processing daemon."}
{"__REALTIME_TIMESTAMP":"1797104270000000","PRIORITY":"6","SYSLOG_IDENTIFIER":"kernel","_BOOT_ID":"0595d45c","MESSAGE":[98,114,99,109,102,109,97,99,58,32,102,105,114,109,119,97,114,101,32,108,111,97,100,101,100]}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mock_with_fallbacks() {
        let e = parse(MOCK);
        assert_eq!(e.len(), 6);
        assert_eq!(e[0].ident, "systemd-logind");
        assert_eq!(e[0].time_us, 1797104570781045);
        assert!(e[1].is_error() && !e[1].is_warning());
        assert!(e[2].is_warning());
        assert_eq!(e[2].unit, "");
        assert_eq!(e[2].source_filter(), Filter::Ident("kernel".into()));
        // systemd's own messages point at the unit they are about, not init.scope
        assert_eq!(e[4].unit, "cron.service");
        assert_eq!(e[4].source_filter(), Filter::Unit("cron.service".into()));
        // a MESSAGE that came as bytes
        assert_eq!(e[5].message, "brcmfmac: firmware loaded");
    }

    #[test]
    fn skips_junk_and_defaults() {
        let e = parse("not json\n\n{\"MESSAGE\":\"x\",\"PRIORITY\":\"9\"}\n[1,2]\n");
        assert_eq!(e.len(), 1);
        assert_eq!((e[0].priority, e[0].ident.as_str(), e[0].time_us), (6, "?", 0));
    }

    #[test]
    fn args_per_view() {
        let j = |f: Filter| f.args().join(" ");
        assert!(j(Filter::All).ends_with("-n 300 -b 0"));
        assert!(j(Filter::Warnings).ends_with("-b 0 -p warning"));
        assert!(j(Filter::PreviousErrors).ends_with("-b -1 -p err"));
        assert!(j(Filter::Kernel).ends_with("-b 0 -k"));
        assert!(j(Filter::Unit("cron.service".into())).ends_with("-u cron.service"));
        assert!(j(Filter::Ident("kernel".into())).ends_with("-t kernel"));
        for id in Filter::FIXED {
            assert_eq!(Filter::from_id(id).unwrap().id(), id);
        }
        assert_eq!(Filter::from_id("source"), None);
    }
}

//! System information and settings for the System and Display screens.
//!
//! Reading needs no root (sysfs, /proc, `passwd -S`, `raspi-config nonint get_*`, timedated and
//! localed over their CLIs). Changing goes through flatline-helper (see `SystemBackend::helper`),
//! except switching the VT, which logind allows the user of the active local session.

use std::process::Command;

use crate::Details;

/// Current values of the settings the System screen can change.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub timezone: String,
    pub ntp: bool,
    /// "us", or "us intl" (layout and variant)
    pub keyboard: String,
    /// "L" locked, "NP" none, "P" set (from `passwd -S`)
    pub password_state: String,
    /// flatline.service enabled at boot
    pub boot_home: bool,
    pub i2c: bool,
    pub spi: bool,
    pub serial: bool,
    pub ssh: bool,
    /// e.g. "8x16"
    pub console_font: String,
    /// Fan curve preset id (flatline_helper::FAN_PRESETS), "custom", or "" without a fan zone.
    pub fan: String,
    /// Waveshare's EEPROM fixes (psu-5a, no-netinstall) as the bootloader config has them; None
    /// when it could not be read (no helper, or not a Pi 5).
    pub eeprom: Option<(bool, bool)>,
}

/// Fan curve presets (id, stages in millidegrees), shared with flatline-helper.
pub use flatline_helper::FAN_PRESETS;

/// The fan curve now in force, from the thermal zone's active trip points (readable without root).
pub fn fan_curve(zone: &std::path::Path) -> String {
    let mut trips = Vec::new();
    for i in 0..16 {
        let Ok(kind) = std::fs::read_to_string(zone.join(format!("trip_point_{i}_type"))) else { break };
        if kind.trim() == "active" {
            match std::fs::read_to_string(zone.join(format!("trip_point_{i}_temp"))).ok().and_then(|v| v.trim().parse::<u32>().ok()) {
                Some(t) => trips.push(t),
                None => return String::new(),
            }
        }
    }
    if trips.is_empty() {
        return String::new();
    }
    flatline_helper::fan_preset_of(&trips).unwrap_or("custom").to_owned()
}

/// Time zones offered in the picker: Mexico first, then a few common ones.
pub const TIMEZONES: &[&str] = &[
    "America/Mexico_City",
    "America/Cancun",
    "America/Merida",
    "America/Monterrey",
    "America/Chihuahua",
    "America/Hermosillo",
    "America/Mazatlan",
    "America/Tijuana",
    "UTC",
    "America/New_York",
    "America/Los_Angeles",
    "Europe/Madrid",
];

/// Keyboard layouts offered: (id sent to the helper as "layout[ variant]", label).
pub const KEYBOARDS: &[(&str, &str)] = &[
    ("us", "English (US)"),
    ("us intl", "English (US, international)"),
    ("latam", "Spanish (Latin American)"),
    ("es", "Spanish (Spain)"),
    ("gb", "English (UK)"),
];

/// Console fonts offered (WxH) with the console size they give on 640x480.
pub const CONSOLE_FONTS: &[(&str, &str)] = &[
    ("8x14", "80x34"),
    ("8x16", "80x30"),
    ("10x20", "64x24"),
    ("12x24", "53x20"),
    ("16x32", "40x15"),
];

fn output(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// "PSU" style readings from `vcgencmd get_throttled`: decode the bits that matter.
pub fn throttled_text(hex: &str) -> String {
    let v = u32::from_str_radix(hex.trim().trim_start_matches("throttled=").trim_start_matches("0x"), 16);
    let Ok(v) = v else { return hex.to_owned() };
    if v == 0 {
        return "ok, never".into();
    }
    let mut parts = Vec::new();
    for (bit, what) in [(0, "under-voltage now"), (2, "throttled now"), (3, "temperature limit now"), (16, "under-voltage happened"), (18, "throttling happened"), (19, "temperature limit happened")] {
        if v & (1 << bit) != 0 {
            parts.push(what);
        }
    }
    format!("0x{v:x}: {}", parts.join(", "))
}

pub fn uptime_text(seconds: u64) -> String {
    let (d, h, m) = (seconds / 86400, seconds / 3600 % 24, seconds / 60 % 60);
    match (d, h) {
        (0, 0) => format!("{m} min"),
        (0, _) => format!("{h} h {m} min"),
        _ => format!("{d} d {h} h"),
    }
}

/// Font file name -> "WxH" (Lat15-TerminusBold16.psf.gz -> 8x16, ...20x10 -> 10x20).
pub fn font_size_from_file(file: &str) -> Option<String> {
    let rest = file.strip_prefix("Lat15-TerminusBold")?.strip_suffix(".psf.gz")?;
    Some(match rest.split_once('x') {
        Some((h, w)) => format!("{w}x{h}"),
        None => format!("8x{rest}"),
    })
}

/// About lines. `hw` is flatline-helper's hw-info answer when available.
pub fn about(hw: Option<&str>) -> Details {
    let read = |p: &str| std::fs::read_to_string(p).unwrap_or_default().trim_matches(['\0', '\n', ' ']).to_owned();
    let mut d: Details = Vec::new();
    d.push(("Model".into(), read("/proc/device-tree/model")));
    let os = read("/etc/os-release")
        .lines()
        .find_map(|l| l.strip_prefix("PRETTY_NAME=").map(|v| v.trim_matches('"').to_owned()))
        .unwrap_or_default();
    d.push(("System".into(), os));
    d.push(("Kernel".into(), read("/proc/sys/kernel/osrelease")));
    let mem = read("/proc/meminfo");
    let kb = |key: &str| mem.lines().find_map(|l| l.strip_prefix(key)?.split_whitespace().next()?.parse::<u64>().ok()).unwrap_or(0);
    d.push(("Memory".into(), format!("{} MB free of {} MB", kb("MemAvailable:") / 1024, kb("MemTotal:") / 1024)));
    if let Some(df) = output("/usr/bin/df", &["-h", "--output=avail,size", "/"]) {
        if let Some(line) = df.lines().nth(1) {
            let v: Vec<&str> = line.split_whitespace().collect();
            if v.len() == 2 {
                d.push(("Storage".into(), format!("{} free of {}", v[0], v[1])));
            }
        }
    }
    if let Ok(t) = read("/sys/class/thermal/thermal_zone0/temp").parse::<f32>() {
        d.push(("Temperature".into(), format!("{:.1} °C", t / 1000.0)));
    }
    if let Some(hw) = hw {
        for line in hw.lines() {
            if let Some(v) = line.strip_prefix("throttled=") {
                d.push(("Power".into(), throttled_text(v)));
            } else if let Some(v) = line.strip_prefix("volt=") {
                d.push(("Core voltage".into(), v.to_owned()));
            }
        }
    }
    let bl = std::fs::read("/proc/device-tree/chosen/bootloader/build-timestamp").ok();
    if let Some(b) = bl.filter(|b| b.len() == 4) {
        let ts = u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as i64;
        if let Some(dt) = chrono::DateTime::from_timestamp(ts, 0) {
            d.push(("Bootloader".into(), dt.format("%Y-%m-%d").to_string()));
        }
    }
    if let Some(up) = read("/proc/uptime").split_whitespace().next().and_then(|s| s.parse::<f64>().ok()) {
        d.push(("Uptime".into(), uptime_text(up as u64)));
    }
    d.push(("flatline".into(), env!("CARGO_PKG_VERSION").into()));
    d
}

/// Read the current settings (no root needed).
pub fn read_settings() -> Settings {
    let kv = |out: Option<String>, key: &str| {
        out.unwrap_or_default().lines().find_map(|l| l.strip_prefix(key).map(str::to_owned)).unwrap_or_default()
    };
    let td = output("/usr/bin/timedatectl", &["show", "-p", "Timezone", "-p", "NTP"]);
    let x11 = output("/usr/bin/localectl", &["status"]);
    let field = |name: &str| {
        x11.as_deref()
            .unwrap_or_default()
            .lines()
            .find_map(|l| l.trim().strip_prefix(name).map(|v| v.trim().to_owned()))
            .unwrap_or_default()
    };
    let (layout, variant) = (field("X11 Layout:"), field("X11 Variant:"));
    // raspi-config nonint get_*: 0 means enabled.
    let rc = |what: &str| output("/usr/bin/raspi-config", &["nonint", &format!("get_{what}")]).is_some_and(|v| v == "0");
    let font = std::fs::read_to_string("/etc/default/console-setup")
        .unwrap_or_default()
        .lines()
        .find_map(|l| l.strip_prefix("FONT=").map(|v| v.trim_matches('"').to_owned()))
        .and_then(|f| font_size_from_file(&f))
        .unwrap_or_default();
    Settings {
        timezone: kv(td.clone(), "Timezone="),
        ntp: kv(td, "NTP=") == "yes",
        keyboard: if variant.is_empty() { layout } else { format!("{layout} {variant}") },
        password_state: output("/usr/bin/passwd", &["-S"]).and_then(|s| s.split_whitespace().nth(1).map(str::to_owned)).unwrap_or_default(),
        boot_home: output("/usr/bin/systemctl", &["is-enabled", "flatline.service"]).is_some_and(|v| v == "enabled"),
        i2c: rc("i2c"),
        spi: rc("spi"),
        serial: rc("serial_hw"),
        ssh: output("/usr/bin/systemctl", &["is-active", "ssh.service"]).is_some_and(|v| v == "active"),
        console_font: font,
        fan: fan_curve(std::path::Path::new("/sys/class/thermal/thermal_zone0")),
        // filled by LinuxBackend::settings through the helper
        eeprom: None,
    }
}

/// One sample for the Monitor app.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Monitor {
    /// Busy fraction per core since the previous sample.
    pub cores: Vec<f32>,
    pub freq_mhz: u32,
    pub cap_mhz: u32,
    pub governor: String,
    pub temp_c: f32,
    pub mem_used_mb: u64,
    pub mem_total_mb: u64,
    pub disk_used_gb: f32,
    pub disk_total_gb: f32,
    pub load: String,
    pub uptime_s: u64,
}

/// (busy, total) jiffies per core from /proc/stat text.
pub fn cpu_times(stat: &str) -> Vec<(u64, u64)> {
    stat.lines()
        .filter(|l| l.starts_with("cpu") && l.as_bytes().get(3).is_some_and(u8::is_ascii_digit))
        .map(|l| {
            let v: Vec<u64> = l.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
            let total: u64 = v.iter().take(8).sum();
            let idle = v.get(3).copied().unwrap_or(0) + v.get(4).copied().unwrap_or(0);
            (total - idle, total)
        })
        .collect()
}

/// Busy fraction per core between two /proc/stat readings.
pub fn busy_between(before: &[(u64, u64)], after: &[(u64, u64)]) -> Vec<f32> {
    after
        .iter()
        .zip(before)
        .map(|((b1, t1), (b0, t0))| {
            let dt = t1.saturating_sub(*t0);
            if dt == 0 { 0.0 } else { b1.saturating_sub(*b0) as f32 / dt as f32 }
        })
        .collect()
}

static LAST_CPU: std::sync::Mutex<Vec<(u64, u64)>> = std::sync::Mutex::new(Vec::new());

pub fn monitor_sample() -> Monitor {
    let read = |p: &str| std::fs::read_to_string(p).unwrap_or_default();
    let num = |p: &str| read(p).trim().parse::<u64>().unwrap_or(0);
    let now = cpu_times(&read("/proc/stat"));
    let cores = {
        let mut last = LAST_CPU.lock().unwrap();
        let busy = if last.len() == now.len() { busy_between(&last, &now) } else { vec![0.0; now.len()] };
        *last = now;
        busy
    };
    let mem = read("/proc/meminfo");
    let kb = |key: &str| mem.lines().find_map(|l| l.strip_prefix(key)?.split_whitespace().next()?.parse::<u64>().ok()).unwrap_or(0);
    let (disk_used_gb, disk_total_gb) = output("/usr/bin/df", &["-B1", "--output=used,size", "/"])
        .and_then(|o| {
            let v: Vec<f32> = o.lines().nth(1)?.split_whitespace().filter_map(|x| x.parse().ok()).collect();
            (v.len() == 2).then(|| (v[0] / 1e9, v[1] / 1e9))
        })
        .unwrap_or_default();
    let cpufreq = "/sys/devices/system/cpu/cpufreq/policy0";
    Monitor {
        cores,
        freq_mhz: (num(&format!("{cpufreq}/scaling_cur_freq")) / 1000) as u32,
        cap_mhz: (num(&format!("{cpufreq}/scaling_max_freq")) / 1000) as u32,
        governor: read(&format!("{cpufreq}/scaling_governor")).trim().to_owned(),
        temp_c: num("/sys/class/thermal/thermal_zone0/temp") as f32 / 1000.0,
        mem_used_mb: (kb("MemTotal:") - kb("MemAvailable:")) / 1024,
        mem_total_mb: kb("MemTotal:") / 1024,
        disk_used_gb,
        disk_total_gb,
        load: read("/proc/loadavg").split_whitespace().take(3).collect::<Vec<_>>().join(" "),
        uptime_s: read("/proc/uptime").split_whitespace().next().and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0) as u64,
    }
}

/// The active virtual terminal ("tty1"), or None where there are no VTs (a Mac, a container).
pub fn active_vt() -> Option<String> {
    std::fs::read_to_string("/sys/class/tty/tty0/active").ok().map(|s| s.trim().to_owned())
}

/// Switch the console to virtual terminal `vt` through logind (no root for the active session).
/// Only flatline-session calls this, with home closed: Slint's KMS backend exits when it loses
/// the display (EINVAL on the next page flip, measured 2026-12-10), so home never switches itself.
pub fn switch_vt(vt: u32) -> Result<(), String> {
    let bus = zbus::blocking::Connection::system().map_err(|e| format!("cannot reach the system D-Bus: {e}"))?;
    bus.call_method(Some("org.freedesktop.login1"), "/org/freedesktop/login1/seat/seat0", Some("org.freedesktop.login1.Seat"), "SwitchTo", &(vt,))
        .map(|_| ())
        .map_err(|e| format!("logind refused to switch to tty{vt}: {e}"))
}

/// A one-second sine on the default ALSA output. The panel's HDMI has no mixer, so no volume.
pub fn test_tone() -> Result<(), String> {
    Command::new("/usr/bin/speaker-test")
        .args(["-t", "sine", "-f", "660", "-l", "1", "-p", "1", "-c", "2", "-s", "1"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|e| format!("speaker-test: {e}"))
        .and_then(|s| if s.success() { Ok(()) } else { Err(format!("speaker-test exited with {s}")) })
}

#[cfg(test)]
mod tests {
    #[test]
    fn fan_curve_reads_the_active_trips() {
        let d = std::env::temp_dir().join(format!("flatline-fan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(super::fan_curve(&d), "", "no zone, no fan");
        let w = |n: &str, v: &str| std::fs::write(d.join(n), v).unwrap();
        w("trip_point_0_type", "critical\n");
        w("trip_point_0_temp", "110000\n");
        for (i, t) in [42000, 50000, 58000, 66000].iter().enumerate() {
            w(&format!("trip_point_{}_type", i + 1), "active\n");
            w(&format!("trip_point_{}_temp", i + 1), &format!("{t}\n"));
        }
        assert_eq!(super::fan_curve(&d), "cool");
        w("trip_point_1_temp", "43000\n");
        assert_eq!(super::fan_curve(&d), "custom");
        std::fs::remove_dir_all(&d).unwrap();
    }

    use super::*;

    #[test]
    fn decodes_throttled() {
        assert_eq!(throttled_text("0x0"), "ok, never");
        assert_eq!(throttled_text("throttled=0x50000"), "0x50000: under-voltage happened, throttling happened");
        assert_eq!(throttled_text("0x1"), "0x1: under-voltage now");
        assert_eq!(throttled_text("garbage"), "garbage");
    }

    #[test]
    fn cpu_use_from_proc_stat() {
        let a = "cpu  10 0 10 80 0 0 0 0 0 0\ncpu0 10 0 10 80 0 0 0 0 0 0\ncpu1 0 0 0 100 0 0 0 0 0 0\nintr 1";
        let b = "cpu  60 0 10 130 0 0 0 0 0 0\ncpu0 60 0 10 80 0 0 0 0 0 0\ncpu1 0 0 0 150 0 0 0 0 0 0\nintr 2";
        let (ta, tb) = (cpu_times(a), cpu_times(b));
        assert_eq!(ta.len(), 2, "the aggregate line is skipped");
        assert_eq!(busy_between(&ta, &tb), vec![1.0, 0.0]);
        assert_eq!(busy_between(&ta, &ta), vec![0.0, 0.0]);
    }

    #[test]
    fn formats_uptime() {
        assert_eq!(uptime_text(59), "0 min");
        assert_eq!(uptime_text(3 * 3600 + 5 * 60), "3 h 5 min");
        assert_eq!(uptime_text(2 * 86400 + 3600), "2 d 1 h");
    }

    #[test]
    fn font_sizes_from_file_names() {
        assert_eq!(font_size_from_file("Lat15-TerminusBold16.psf.gz").as_deref(), Some("8x16"));
        assert_eq!(font_size_from_file("Lat15-TerminusBold20x10.psf.gz").as_deref(), Some("10x20"));
        assert_eq!(font_size_from_file("Uni2-Fixed16.psf.gz"), None);
    }

    #[test]
    fn offered_fonts_round_trip_with_the_helper_naming() {
        // The helper names files like post-boot.sh: 8-wide fonts carry only the height.
        for (size, _) in CONSOLE_FONTS {
            let (w, h) = size.split_once('x').unwrap();
            let file = if w == "8" { format!("Lat15-TerminusBold{h}.psf.gz") } else { format!("Lat15-TerminusBold{h}x{w}.psf.gz") };
            assert_eq!(font_size_from_file(&file).as_deref(), Some(*size));
        }
    }
}

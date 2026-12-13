//! Shared types for flatline: focus navigation, session exit codes and the system backend trait.
//!
//! Nothing here depends on a UI toolkit, so it is unit-tested on any host.

pub mod apps;
pub mod bt;
pub mod dogma;
pub mod calc;
pub mod disks;
pub mod files;
pub mod net;
pub mod journal;
pub mod services;
pub mod system;
pub mod updates;

use std::sync::Mutex;

pub use net::{ConnectError, Details, NetStatus, WifiNetwork};

/// Panel size of the PocketTerm35. The UI is designed for exactly this.
pub const SCREEN_WIDTH: u32 = 640;
pub const SCREEN_HEIGHT: u32 = 480;

/// A step of keyboard focus in a grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

/// Move focus inside a row-major grid of `count` items and `cols` columns.
///
/// Focus stops at the edges instead of wrapping: on a 3.5" screen a jump from the last tile to
/// the first one is easy to miss. Returns `index` unchanged when the move is not possible.
pub fn move_focus(index: usize, count: usize, cols: usize, dir: Direction) -> usize {
    if count == 0 || cols == 0 || index >= count {
        return index.min(count.saturating_sub(1));
    }
    let col = index % cols;
    let target = match dir {
        Direction::Left if col > 0 => index - 1,
        Direction::Right if col + 1 < cols => index + 1,
        Direction::Up if index >= cols => index - cols,
        Direction::Down => index + cols,
        _ => return index,
    };
    if target < count {
        target
    } else {
        index
    }
}

/// How `flatline-home` asks `flatline-session` what to do next, through its exit code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HomeExit {
    /// Leave the graphical session; systemd hands tty1 back to a getty.
    ToConsole,
    /// Start the desktop compositor, then come back to home.
    StartDesktop,
    /// Switch to the text console on tty2; home comes back when tty1 is active again.
    ToTerminal,
    /// Run the external app named in `apps::launch_file()`, then come back to home.
    LaunchApp,
    /// Anything else: a crash or an error. The session ends with the same code so systemd
    /// counts the failure.
    Failed(i32),
}

impl HomeExit {
    pub const TO_CONSOLE: i32 = 0;
    pub const START_DESKTOP: i32 = 10;
    pub const TO_TERMINAL: i32 = 11;
    pub const LAUNCH_APP: i32 = 12;

    pub fn from_code(code: Option<i32>) -> Self {
        match code {
            Some(Self::TO_CONSOLE) => Self::ToConsole,
            Some(Self::START_DESKTOP) => Self::StartDesktop,
            Some(Self::TO_TERMINAL) => Self::ToTerminal,
            Some(Self::LAUNCH_APP) => Self::LaunchApp,
            Some(other) => Self::Failed(other),
            // Killed by a signal: report it as a failure.
            None => Self::Failed(1),
        }
    }
}

/// What the power menu can ask logind for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerAction {
    PowerOff,
    Reboot,
}

impl PowerAction {
    /// The ids the UI uses ("poweroff", "reboot"). Anything else is refused.
    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "poweroff" => Some(Self::PowerOff),
            "reboot" => Some(Self::Reboot),
            _ => None,
        }
    }

    /// Method of org.freedesktop.login1.Manager.
    pub fn logind_method(self) -> &'static str {
        match self {
            Self::PowerOff => "PowerOff",
            Self::Reboot => "Reboot",
        }
    }
}

/// Everything the UI needs from the machine. `LinuxBackend` is the real one; `MockBackend` gives
/// fixed data so screens can be developed and tested away from the device.
pub trait SystemBackend: Send + Sync {
    fn hostname(&self) -> String;
    /// Ask logind to power off or reboot. Allowed without a password for the user of the active
    /// local session (flatline runs as one on tty1), so this does not go through flatline-helper.
    fn power(&self, action: PowerAction) -> Result<(), String>;

    // Network (NetworkManager over D-Bus). These block: call them off the UI thread.
    fn net_status(&self) -> Result<NetStatus, String>;
    fn wifi_networks(&self) -> Result<Vec<WifiNetwork>, String>;
    fn wifi_scan(&self) -> Result<(), String>;
    fn set_wifi_enabled(&self, on: bool) -> Result<(), String>;
    fn wifi_details(&self, ssid: &str) -> Result<Details, String>;
    /// Returns how many saved connections were deleted.
    fn wifi_forget(&self, ssid: &str) -> Result<usize, String>;
    fn wifi_connect(&self, ssid: &str, password: Option<&str>, hidden: bool) -> Result<(), ConnectError>;
    /// Network › Hotspot (NetworkManager access point on wlan0).
    fn hotspot(&self) -> Result<net::Hotspot, String>;
    /// Up (created the first time) or down. Up takes wlan0 off the Wi-Fi network it was on.
    fn set_hotspot(&self, on: bool) -> Result<(), String>;
    /// Make the hotspot again with a new password; refused while it is on.
    fn new_hotspot_password(&self) -> Result<(), String>;
    /// Wired interfaces the hotspot can send its traffic out through (built-in LAN, USB).
    fn uplinks(&self) -> Result<Vec<net::Uplink>, String>;
    /// Prefer one of them (bringing it up if needed); returns the interface used, None for Auto.
    fn set_uplink(&self, choice: net::UplinkChoice) -> Result<Option<String>, String>;
    /// SSH server state, e.g. "active", "inactive".
    fn ssh_state(&self) -> String;

    /// One operation of flatline-helper's closed list (root work: hostname, SSH, time zone...).
    /// Blocks: call it off the UI thread.
    fn helper(&self, op: &str, args: serde_json::Value) -> Result<String, String>;

    // System and Display screens. These block: call them off the UI thread.
    fn about(&self) -> Details;
    fn settings(&self) -> system::Settings;
    fn test_tone(&self) -> Result<(), String>;
    /// One Monitor sample. Call it about once a second: CPU use is the difference between calls.
    fn monitor(&self) -> system::Monitor;
}

pub struct LinuxBackend;

impl SystemBackend for LinuxBackend {
    fn hostname(&self) -> String {
        std::fs::read_to_string("/etc/hostname")
            .map(|s| s.trim().to_owned())
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown".to_owned())
    }

    fn power(&self, action: PowerAction) -> Result<(), String> {
        let bus = zbus::blocking::Connection::system()
            .map_err(|e| format!("cannot reach the system D-Bus: {e}"))?;
        // interactive = false: there is no polkit agent to ask for a password.
        bus.call_method(
            Some("org.freedesktop.login1"),
            "/org/freedesktop/login1",
            Some("org.freedesktop.login1.Manager"),
            action.logind_method(),
            &(false,),
        )
        .map(|_| ())
        .map_err(|e| format!("logind refused {}: {e}", action.logind_method()))
    }

    fn net_status(&self) -> Result<NetStatus, String> {
        net::NetworkManager::connect()?.status()
    }
    fn wifi_networks(&self) -> Result<Vec<WifiNetwork>, String> {
        net::NetworkManager::connect()?.networks()
    }
    fn wifi_scan(&self) -> Result<(), String> {
        net::NetworkManager::connect()?.scan()
    }
    fn set_wifi_enabled(&self, on: bool) -> Result<(), String> {
        net::NetworkManager::connect()?.set_wifi_enabled(on)
    }
    fn wifi_details(&self, ssid: &str) -> Result<Details, String> {
        net::NetworkManager::connect()?.details(ssid)
    }
    fn wifi_forget(&self, ssid: &str) -> Result<usize, String> {
        net::NetworkManager::connect()?.forget(ssid)
    }
    fn wifi_connect(&self, ssid: &str, password: Option<&str>, hidden: bool) -> Result<(), ConnectError> {
        net::NetworkManager::connect().map_err(ConnectError::Other)?.connect_wifi(ssid, password, hidden)
    }
    fn hotspot(&self) -> Result<net::Hotspot, String> {
        net::NetworkManager::connect()?.hotspot()
    }
    fn set_hotspot(&self, on: bool) -> Result<(), String> {
        net::NetworkManager::connect()?.set_hotspot(on)
    }
    fn new_hotspot_password(&self) -> Result<(), String> {
        net::NetworkManager::connect()?.new_hotspot_password()
    }
    fn uplinks(&self) -> Result<Vec<net::Uplink>, String> {
        net::NetworkManager::connect()?.uplinks()
    }
    fn set_uplink(&self, choice: net::UplinkChoice) -> Result<Option<String>, String> {
        net::NetworkManager::connect()?.set_uplink(choice)
    }
    fn ssh_state(&self) -> String {
        systemd_unit_state("ssh.service").unwrap_or_else(|e| format!("unknown ({e})"))
    }

    fn helper(&self, op: &str, args: serde_json::Value) -> Result<String, String> {
        flatline_helper::call(std::path::Path::new(flatline_helper::SOCKET_PATH), op, args)
    }

    fn about(&self) -> Details {
        let hw = self.helper("hw-info", serde_json::json!({})).ok();
        system::about(hw.as_deref())
    }
    fn settings(&self) -> system::Settings {
        let mut s = system::read_settings();
        // vcgencmd (behind rpi-eeprom-config) needs root: ask the helper
        s.eeprom = self.helper("eeprom-get", serde_json::json!({})).ok().map(|c| flatline_helper::eeprom_flags(&c));
        s
    }
    fn monitor(&self) -> system::Monitor {
        system::monitor_sample()
    }
    fn test_tone(&self) -> Result<(), String> {
        system::test_tone()
    }
}

/// ActiveState of a systemd unit, read over D-Bus (no root needed).
fn systemd_unit_state(unit: &str) -> Result<String, String> {
    let bus = zbus::blocking::Connection::system().map_err(|e| e.to_string())?;
    let manager = zbus::blocking::Proxy::new(
        &bus,
        "org.freedesktop.systemd1",
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )
    .map_err(|e| e.to_string())?;
    let path: zbus::zvariant::OwnedObjectPath = manager.call("LoadUnit", &(unit,)).map_err(|e| e.to_string())?;
    let u = zbus::blocking::Proxy::new(&bus, "org.freedesktop.systemd1", path, "org.freedesktop.systemd1.Unit")
        .map_err(|e| e.to_string())?;
    u.get_property("ActiveState").map_err(|e| e.to_string())
}

/// Fixed data for development and tests. Keeps a little Wi-Fi state so connect and forget show up.
pub struct MockBackend {
    wifi: Mutex<(bool, Vec<WifiNetwork>)>,
    settings: Mutex<system::Settings>,
    hotspot: Mutex<net::Hotspot>,
    uplinks: Mutex<Vec<net::Uplink>>,
}

impl Default for MockBackend {
    fn default() -> Self {
        let n = |ssid: &str, strength, security: &str, saved, active| WifiNetwork {
            ssid: ssid.into(),
            strength,
            security: security.into(),
            frequency_mhz: 2447,
            saved,
            active,
            mixed_security: false,
        };
        Self {
            wifi: Mutex::new((
                true,
                vec![
                    n("HomeNet", 63, "WPA2", true, true),
                    n("HomeNet-5G", 48, "WPA2", true, false),
                    n("Neighbor-2G", 35, "WPA2", false, false),
                    n("Coffee Shop", 22, "Open", false, false),
                ],
            )),
            hotspot: Mutex::new(net::Hotspot { ssid: net::hotspot_ssid("2c:cf:67:00:00:02"), ..net::Hotspot::default() }),
            // no cable in the built-in port; a phone sharing its connection over USB
            uplinks: Mutex::new(vec![
                net::Uplink { iface: "eth0".into(), usb: false, state: "no cable".into(), ip4: None, default_route: false },
                net::Uplink { iface: "usb0".into(), usb: true, state: "connected".into(), ip4: Some("172.20.10.2/28".into()), default_route: true },
            ]),
            settings: Mutex::new(system::Settings {
                timezone: "America/Mexico_City".into(),
                ntp: true,
                keyboard: "us".into(),
                password_state: "L".into(),
                boot_home: false,
                i2c: true,
                spi: false,
                serial: false,
                ssh: true,
                console_font: "8x16".into(),
                fan: "cool".into(),
                eeprom: Some((false, false)),
            }),
        }
    }
}

impl SystemBackend for MockBackend {
    fn hostname(&self) -> String {
        "pocketterm".to_owned()
    }

    fn power(&self, action: PowerAction) -> Result<(), String> {
        println!("mock: would ask logind for {}", action.logind_method());
        Ok(())
    }

    fn net_status(&self) -> Result<NetStatus, String> {
        let w = self.wifi.lock().unwrap();
        let active = w.1.iter().find(|n| n.active);
        Ok(NetStatus {
            wifi_present: true,
            wifi_enabled: w.0,
            wifi_ssid: active.map(|n| n.ssid.clone()),
            wifi_ip4: active.map(|_| "192.168.1.42/24".into()),
            ethernet_present: true,
            ethernet_state: "no cable".into(),
            ethernet_ip4: None,
            ethernet_mac: Some("2c:cf:67:00:00:01".into()),
        })
    }
    fn wifi_networks(&self) -> Result<Vec<WifiNetwork>, String> {
        let w = self.wifi.lock().unwrap();
        Ok(if w.0 { w.1.clone() } else { vec![] })
    }
    fn wifi_scan(&self) -> Result<(), String> {
        println!("mock: wifi scan");
        Ok(())
    }
    fn set_wifi_enabled(&self, on: bool) -> Result<(), String> {
        self.wifi.lock().unwrap().0 = on;
        Ok(())
    }
    fn wifi_details(&self, ssid: &str) -> Result<Details, String> {
        Ok(vec![
            ("Network".into(), ssid.into()),
            ("Signal".into(), "63%".into()),
            ("Channel".into(), "8 (2.4 GHz)".into()),
            ("Address".into(), "192.168.1.42/24".into()),
            ("Gateway".into(), "192.168.1.1".into()),
            ("DNS".into(), "192.168.1.1".into()),
            ("MAC".into(), "2c:cf:67:00:00:00".into()),
        ])
    }
    fn wifi_forget(&self, ssid: &str) -> Result<usize, String> {
        let mut w = self.wifi.lock().unwrap();
        let mut n = 0;
        for net in w.1.iter_mut().filter(|x| x.ssid == ssid && x.saved) {
            net.saved = false;
            net.active = false;
            n += 1;
        }
        Ok(n)
    }
    fn wifi_connect(&self, ssid: &str, password: Option<&str>, _hidden: bool) -> Result<(), ConnectError> {
        let mut w = self.wifi.lock().unwrap();
        let Some(i) = w.1.iter().position(|n| n.ssid == ssid) else {
            return Err(ConnectError::Other(format!("{ssid} is not in range any more")));
        };
        let net = &w.1[i];
        if net.needs_password() && !net.saved && password.is_none_or(|p| p.len() < 8) {
            return Err(ConnectError::NeedsPassword);
        }
        for n in w.1.iter_mut() {
            n.active = false;
        }
        w.1[i].active = true;
        w.1[i].saved = true;
        Ok(())
    }
    fn hotspot(&self) -> Result<net::Hotspot, String> {
        Ok(self.hotspot.lock().unwrap().clone())
    }
    fn set_hotspot(&self, on: bool) -> Result<(), String> {
        let mut h = self.hotspot.lock().unwrap();
        if on && !h.exists {
            h.exists = true;
            h.password = Some("mock-pass-1".into());
        }
        h.active = on;
        h.clients = on.then_some(1);
        h.address = on.then(|| "10.42.0.1/24".to_owned());
        // one radio: the access point takes wlan0 off the network it was on, and back after
        let mut w = self.wifi.lock().unwrap();
        for n in w.1.iter_mut() {
            n.active = !on && n.ssid == "HomeNet";
        }
        Ok(())
    }
    fn new_hotspot_password(&self) -> Result<(), String> {
        let mut h = self.hotspot.lock().unwrap();
        if h.active {
            return Err("turn the hotspot off first".into());
        }
        h.exists = true;
        h.password = Some(if h.password.as_deref() == Some("mock-pass-1") { "mock-pass-2" } else { "mock-pass-1" }.into());
        Ok(())
    }
    fn uplinks(&self) -> Result<Vec<net::Uplink>, String> {
        Ok(self.uplinks.lock().unwrap().clone())
    }
    fn set_uplink(&self, choice: net::UplinkChoice) -> Result<Option<String>, String> {
        let mut all = self.uplinks.lock().unwrap();
        if choice == net::UplinkChoice::Auto {
            return Ok(None);
        }
        let Some(i) = all.iter().position(|u| choice.matches(u)) else { return Err("no such device".into()) };
        if all[i].state == "no cable" {
            return Err(format!("{} has no cable plugged in", all[i].iface));
        }
        for (j, u) in all.iter_mut().enumerate() {
            u.default_route = j == i;
        }
        Ok(Some(all[i].iface.clone()))
    }
    fn ssh_state(&self) -> String {
        "active".into()
    }

    fn helper(&self, op: &str, args: serde_json::Value) -> Result<String, String> {
        println!("mock: helper {op} {args}");
        let dev = args.get("device").and_then(|v| v.as_str()).unwrap_or("");
        match op {
            "disk-health" if dev == "sda" => return Ok(disks::MOCK_SMART.into()),
            "disk-health" => return Ok(r#"{"smartctl":{"messages":[{"string":"Unable to detect device type"}]}}"#.into()),
            "disk-read-test" => return Ok("268435456 bytes (268 MB, 256 MiB) copied, 0.71 s, 378 MB/s".into()),
            "fs-check" if dev.starts_with("mmcblk") => return Err(format!("{dev} is mounted at /: eject it in Files first")),
            "apt-refresh" => return Ok("Reading package lists...".into()),
            "apt-upgrade" => return Ok(format!("Running as unit: {}", updates::UNIT)),
            "service" => {
                let name = args.get("name").and_then(|v| v.as_str()).unwrap_or("");
                return if services::protected(name) { Err(format!("{name} is protected: flatline cannot change it")) } else { Ok(String::new()) };
            }
            "fs-check" => return Ok(r#"{"clean":true,"exit":0,"tool":"fsck.exfat -n","output":"exfatprogs version : 1.2.9\n/dev/sda1: clean. directories 14, files 233"}"#.into()),
            _ => {}
        }
        let mut s = self.settings.lock().unwrap();
        let b = |k: &str| args.get(k).and_then(|v| v.as_bool()).unwrap_or(false);
        let t = |k: &str| args.get(k).and_then(|v| v.as_str()).unwrap_or("").to_owned();
        match op {
            "set-timezone" => s.timezone = t("zone"),
            "set-ntp" => s.ntp = b("enabled"),
            "set-keyboard" => s.keyboard = [t("layout"), t("variant")].join(" ").trim().to_owned(),
            "set-password" => s.password_state = "P".into(),
            "set-boot-mode" => s.boot_home = t("mode") == "home",
            "set-ssh" => s.ssh = b("enabled"),
            "set-console-font" => s.console_font = t("size"),
            "set-fan-curve" => s.fan = t("preset"),
            "eeprom-set" => {
                let (psu, net) = s.eeprom.unwrap_or_default();
                s.eeprom = Some(if t("key") == "psu-5a" { (b("on"), net) } else { (psu, b("on")) });
                return Ok("EEPROM change staged: restart to apply".into());
            }
            "set-interface" => match t("name").as_str() {
                "i2c" => s.i2c = b("enabled"),
                "spi" => s.spi = b("enabled"),
                _ => s.serial = b("enabled"),
            },
            _ => {}
        }
        Ok(String::new())
    }

    fn about(&self) -> Details {
        vec![
            ("Model".into(), "Raspberry Pi 5 Model B Rev 1.1".into()),
            ("System".into(), "Debian GNU/Linux 13 (trixie)".into()),
            ("Kernel".into(), "6.18.65+rpt-rpi-2712".into()),
            ("Memory".into(), "7767 MB free of 8061 MB".into()),
            ("Storage".into(), "24G free of 29G".into()),
            ("Temperature".into(), "51.2 °C".into()),
            ("Power".into(), "ok, never".into()),
            ("Bootloader".into(), "2026-01-21".into()),
            ("Uptime".into(), "1 h 12 min".into()),
            ("flatline".into(), env!("CARGO_PKG_VERSION").into()),
        ]
    }
    fn settings(&self) -> system::Settings {
        self.settings.lock().unwrap().clone()
    }
    fn monitor(&self) -> system::Monitor {
        system::Monitor {
            cores: vec![0.12, 0.48, 0.05, 0.91],
            freq_mhz: 1800,
            cap_mhz: 1800,
            governor: "conservative".into(),
            temp_c: 58.4,
            mem_used_mb: 612,
            mem_total_mb: 8061,
            disk_used_gb: 4.4,
            disk_total_gb: 29.0,
            load: "0.42 0.31 0.20".into(),
            uptime_s: 4320,
        }
    }
    fn test_tone(&self) -> Result<(), String> {
        println!("mock: test tone");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Direction::*;

    #[test]
    fn moves_inside_a_3x2_grid() {
        assert_eq!(move_focus(0, 6, 3, Right), 1);
        assert_eq!(move_focus(1, 6, 3, Left), 0);
        assert_eq!(move_focus(1, 6, 3, Down), 4);
        assert_eq!(move_focus(4, 6, 3, Up), 1);
    }

    #[test]
    fn stops_at_edges() {
        assert_eq!(move_focus(0, 6, 3, Left), 0);
        assert_eq!(move_focus(2, 6, 3, Right), 2);
        assert_eq!(move_focus(0, 6, 3, Up), 0);
        assert_eq!(move_focus(5, 6, 3, Down), 5);
        // Row boundaries are edges too: no jump from the end of row 0 to the start of row 1.
        assert_eq!(move_focus(3, 6, 3, Left), 3);
    }

    #[test]
    fn handles_a_ragged_last_row() {
        // 5 items in 3 columns: index 2 has nothing below it.
        assert_eq!(move_focus(2, 5, 3, Down), 2);
        assert_eq!(move_focus(1, 5, 3, Down), 4);
    }

    #[test]
    fn tolerates_degenerate_input() {
        assert_eq!(move_focus(0, 0, 3, Right), 0);
        assert_eq!(move_focus(9, 6, 3, Right), 5);
        assert_eq!(move_focus(1, 6, 0, Right), 1);
    }

    #[test]
    fn maps_exit_codes() {
        assert_eq!(HomeExit::from_code(Some(0)), HomeExit::ToConsole);
        assert_eq!(HomeExit::from_code(Some(10)), HomeExit::StartDesktop);
        assert_eq!(HomeExit::from_code(Some(11)), HomeExit::ToTerminal);
        assert_eq!(HomeExit::from_code(Some(12)), HomeExit::LaunchApp);
        assert_eq!(HomeExit::from_code(Some(101)), HomeExit::Failed(101));
        assert_eq!(HomeExit::from_code(None), HomeExit::Failed(1));
    }

    #[test]
    fn power_ids_are_a_closed_list() {
        assert_eq!(PowerAction::from_id("poweroff"), Some(PowerAction::PowerOff));
        assert_eq!(PowerAction::from_id("reboot"), Some(PowerAction::Reboot));
        assert_eq!(PowerAction::from_id("halt"), None);
        assert_eq!(PowerAction::from_id(""), None);
        assert_eq!(PowerAction::Reboot.logind_method(), "Reboot");
    }

    #[test]
    fn mock_backend_is_stable() {
        assert_eq!(MockBackend::default().hostname(), "pocketterm");
    }
}

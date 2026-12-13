//! Network types and the NetworkManager D-Bus client.
//!
//! The UI runs as the user of the active local session, who is in `netdev`: NetworkManager's polkit
//! rules let that user scan, connect, toggle Wi-Fi and add or delete system connections without a
//! password. Nothing here needs root, so it does not go through flatline-helper.
//!
//! Passwords are only ever passed to NetworkManager. They are never logged or stored here.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// One Wi-Fi network as the list shows it (access points with the same SSID are merged).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WifiNetwork {
    pub ssid: String,
    /// 0-100
    pub strength: u8,
    /// "Open", "WEP", "WPA", "WPA2", "WPA3", "802.1X"
    pub security: String,
    pub frequency_mhz: u32,
    /// NetworkManager has a saved connection for it.
    pub saved: bool,
    /// We are connected to it now.
    pub active: bool,
    /// Access points with this SSID advertise different security (possible evil twin).
    /// flatline refuses to create a new connection to such a network.
    pub mixed_security: bool,
}

impl WifiNetwork {
    pub fn needs_password(&self) -> bool {
        !matches!(self.security.as_str(), "Open")
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetStatus {
    pub wifi_present: bool,
    pub wifi_enabled: bool,
    pub wifi_ssid: Option<String>,
    pub wifi_ip4: Option<String>,
    pub ethernet_present: bool,
    /// "connected", "no cable", "disconnected", "connecting", ...
    pub ethernet_state: String,
    pub ethernet_ip4: Option<String>,
    pub ethernet_mac: Option<String>,
}

/// Label / value pairs for a details view. Labels are English source strings; the UI translates.
pub type Details = Vec<(String, String)>;

/// Why a connect attempt did not end connected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectError {
    /// The network needs a password we do not have, or the one given was refused.
    NeedsPassword,
    Other(String),
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NeedsPassword => f.write_str("wrong or missing password"),
            Self::Other(s) => f.write_str(s),
        }
    }
}

/// Wi-Fi channel from a frequency in MHz (0 when unknown).
pub fn channel(frequency_mhz: u32) -> u32 {
    match frequency_mhz {
        2484 => 14,
        2412..=2472 => (frequency_mhz - 2407) / 5,
        5955..=7115 => (frequency_mhz - 5950) / 5,
        5000..=5900 => (frequency_mhz - 5000) / 5,
        _ => 0,
    }
}

// NM80211ApSecurityFlags
const SEC_PAIR_WEP40: u32 = 0x1;
const SEC_KEY_MGMT_PSK: u32 = 0x100;
const SEC_KEY_MGMT_8021X: u32 = 0x200;
const SEC_KEY_MGMT_SAE: u32 = 0x400;
const SEC_KEY_MGMT_OWE: u32 = 0x800;
const AP_FLAGS_PRIVACY: u32 = 0x1;

/// Human label for an access point's security, from NetworkManager's flags.
pub fn security_label(flags: u32, wpa_flags: u32, rsn_flags: u32) -> &'static str {
    if (rsn_flags | wpa_flags) & SEC_KEY_MGMT_8021X != 0 {
        "802.1X"
    } else if rsn_flags & SEC_KEY_MGMT_SAE != 0 && rsn_flags & SEC_KEY_MGMT_PSK == 0 {
        "WPA3"
    } else if rsn_flags & SEC_KEY_MGMT_PSK != 0 {
        "WPA2"
    } else if wpa_flags & SEC_KEY_MGMT_PSK != 0 {
        "WPA"
    } else if rsn_flags & SEC_KEY_MGMT_OWE != 0 {
        "OWE"
    } else if flags & AP_FLAGS_PRIVACY != 0 || (wpa_flags | rsn_flags) & SEC_PAIR_WEP40 != 0 {
        "WEP"
    } else {
        "Open"
    }
}

/// Rank of a security label: higher is stronger. Used so that one open access point (an evil
/// twin, or a misconfigured repeater) cannot make a protected SSID look open.
pub fn security_rank(label: &str) -> u8 {
    match label {
        "Open" => 0,
        "OWE" => 1,
        "WEP" => 2,
        "WPA" => 3,
        "WPA2" => 4,
        "WPA3" => 5,
        "802.1X" => 6,
        _ => 7, // unknown: treat as protected
    }
}

/// Merge access points into networks: one row per SSID, strongest signal first, hidden SSIDs
/// dropped. A row we are connected to shows the security of the access point in use; any other
/// row shows the strongest security its access points advertise, so one open access point (an
/// evil twin, or a misconfigured repeater) cannot make a protected SSID look open. Disagreement
/// between access points is flagged in `mixed_security`.
pub fn merge_networks(mut aps: Vec<WifiNetwork>) -> Vec<WifiNetwork> {
    aps.retain(|ap| !ap.ssid.trim().is_empty());
    // Active first, then by strength.
    aps.sort_by(|a, b| b.active.cmp(&a.active).then(b.strength.cmp(&a.strength)));
    let mut out: Vec<WifiNetwork> = Vec::new();
    for ap in aps {
        if let Some(seen) = out.iter_mut().find(|n| n.ssid == ap.ssid) {
            seen.saved |= ap.saved;
            seen.mixed_security |= ap.security != seen.security;
            // `out` holds the active access point first when there is one: its security stays.
            if !seen.active && security_rank(&ap.security) > security_rank(&seen.security) {
                seen.security = ap.security;
            }
            seen.active |= ap.active;
        } else {
            out.push(ap);
        }
    }
    out
}

pub fn device_state_label(state: u32) -> &'static str {
    match state {
        10 => "unmanaged",
        20 => "no cable",
        30 => "disconnected",
        40..=90 => "connecting",
        100 => "connected",
        110 => "disconnecting",
        120 => "failed",
        _ => "unknown",
    }
}

/// NetworkManager's id for the access point flatline creates (Network › Hotspot).
pub const HOTSPOT_ID: &str = "flatline-hotspot";
pub const HOTSPOT_PASSWORD_LEN: usize = 12;
/// dnsmasq's leases for the shared connection on wlan0 (NetworkManager writes it).
pub const HOTSPOT_LEASES: &str = "/var/lib/NetworkManager/dnsmasq-wlan0.leases";

/// What Network › Hotspot shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hotspot {
    /// The connection exists (it is created the first time it is turned on).
    pub exists: bool,
    pub active: bool,
    pub ssid: String,
    /// None when it does not exist yet or NetworkManager would not give the secret.
    pub password: Option<String>,
    /// Devices with a DHCP lease, when the leases file can be read.
    pub clients: Option<usize>,
    /// The device's address on the hotspot network while it is on.
    pub address: Option<String>,
}

/// "PocketTerm-" and the last 4 hex digits of the Wi-Fi MAC: stable, and tells two devices apart.
pub fn hotspot_ssid(mac: &str) -> String {
    let hex: String = mac.chars().filter(char::is_ascii_hexdigit).collect();
    let tail = &hex[hex.len().saturating_sub(4)..];
    format!("PocketTerm-{}", tail.to_uppercase())
}

/// Letters and digits that cannot be misread for each other (no 0/O, 1/l/I).
const PASSWORD_ALPHABET: &[u8] = b"abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// A password from random bytes, without modulo bias (bytes past the last whole multiple of the
/// alphabet are skipped). Shorter than wanted only if `random` runs out; give it plenty.
pub fn hotspot_password(random: &[u8]) -> String {
    let n = PASSWORD_ALPHABET.len();
    let limit = 256 - 256 % n;
    random
        .iter()
        .filter(|&&b| (b as usize) < limit)
        .take(HOTSPOT_PASSWORD_LEN)
        .map(|&b| PASSWORD_ALPHABET[b as usize % n] as char)
        .collect()
}

/// Leases that have not expired (dnsmasq: "<expiry> <mac> <ip> <name> <client-id>", 0 = never).
pub fn count_leases(text: &str, now_secs: u64) -> usize {
    text.lines()
        .filter_map(|l| l.split_whitespace().next()?.parse::<u64>().ok())
        .filter(|&expiry| expiry == 0 || expiry > now_secs)
        .count()
}

/// The text phone cameras read to join a Wi-Fi network: `WIFI:T:WPA;S:<ssid>;P:<password>;;`.
pub fn wifi_qr_text(ssid: &str, password: &str) -> String {
    let esc = |s: &str| s.chars().fold(String::new(), |mut out, c| {
        if matches!(c, '\\' | ';' | ',' | ':' | '"') {
            out.push('\\');
        }
        out.push(c);
        out
    });
    format!("WIFI:T:WPA;S:{};P:{};;", esc(ssid), esc(password))
}

/// `text` as a QR code: the side in modules and the modules row by row (true = dark), without the
/// quiet zone. Error correction M. None only if the text does not fit in a QR code.
pub fn qr_modules(text: &str) -> Option<(usize, Vec<bool>)> {
    let qr = qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Medium).ok()?;
    let n = qr.size() as usize;
    Some((n, (0..n * n).map(|i| qr.get_module((i % n) as i32, (i / n) as i32)).collect()))
}

/// Where the hotspot's devices get internet from (Network › Hotspot › X). The Wi-Fi radio is the
/// access point, so it is always a wired interface: the built-in port or one on USB.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UplinkChoice {
    /// Whatever holds the default route.
    #[default]
    Auto,
    Lan,
    Usb,
}

impl UplinkChoice {
    pub const ALL: [UplinkChoice; 3] = [UplinkChoice::Auto, UplinkChoice::Lan, UplinkChoice::Usb];

    pub fn id(self) -> &'static str {
        match self {
            UplinkChoice::Auto => "auto",
            UplinkChoice::Lan => "lan",
            UplinkChoice::Usb => "usb",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.id() == id.trim())
    }

    pub fn matches(self, u: &Uplink) -> bool {
        match self {
            UplinkChoice::Auto => true,
            UplinkChoice::Lan => !u.usb,
            UplinkChoice::Usb => u.usb,
        }
    }
}

/// A wired interface that can carry the hotspot's traffic out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Uplink {
    pub iface: String,
    /// On a USB bus: an Ethernet adapter, or a phone sharing its connection (USB tethering).
    pub usb: bool,
    /// device_state_label
    pub state: String,
    pub ip4: Option<String>,
    /// Holds the default route now: the hotspot's traffic leaves through it.
    pub default_route: bool,
}

/// The route metric given to the chosen uplink, at run time only (NetworkManager's wired default is 100).
pub const UPLINK_METRIC: i64 = 50;

/// A device's sysfs path (NetworkManager's Udi) is on a USB bus. The Pi 5's own port hangs off the
/// RP1 (".../1f00100000.ethernet/net/eth0"); USB ones pass through ".../usb1/1-1/...".
pub fn udi_is_usb(udi: &str) -> bool {
    udi.split('/').any(|part| part.len() > 3 && part.starts_with("usb") && part[3..].bytes().all(|b| b.is_ascii_digit()))
}

fn random_bytes(n: usize) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut buf = vec![0u8; n];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut buf)).map_err(|e| format!("/dev/urandom: {e}"))?;
    Ok(buf)
}

pub use linux::NetworkManager;

// Builds everywhere (zbus is pure Rust); only works where there is a system bus with NetworkManager.
mod linux {
    use super::*;
    use zbus::blocking::{Connection, Proxy};
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

    const NM: &str = "org.freedesktop.NetworkManager";
    const NM_PATH: &str = "/org/freedesktop/NetworkManager";
    const DEVICE: &str = "org.freedesktop.NetworkManager.Device";
    const WIRELESS: &str = "org.freedesktop.NetworkManager.Device.Wireless";
    const AP: &str = "org.freedesktop.NetworkManager.AccessPoint";
    const SETTINGS: &str = "org.freedesktop.NetworkManager.Settings";
    const SETTINGS_PATH: &str = "/org/freedesktop/NetworkManager/Settings";
    const CONNECTION: &str = "org.freedesktop.NetworkManager.Settings.Connection";
    const ACTIVE: &str = "org.freedesktop.NetworkManager.Connection.Active";
    const IP4: &str = "org.freedesktop.NetworkManager.IP4Config";

    const TYPE_ETHERNET: u32 = 1;
    const TYPE_WIFI: u32 = 2;

    type Settings = HashMap<String, HashMap<String, OwnedValue>>;

    fn err(e: impl std::fmt::Display) -> String {
        e.to_string()
    }

    pub struct NetworkManager {
        bus: Connection,
    }

    struct SavedWifi {
        path: OwnedObjectPath,
        ssid: String,
    }

    impl NetworkManager {
        pub fn connect() -> Result<Self, String> {
            let bus = Connection::system().map_err(|e| format!("cannot reach the system D-Bus: {e}"))?;
            Ok(Self { bus })
        }

        fn proxy(&self, path: &str, iface: &'static str) -> Result<Proxy<'_>, String> {
            Proxy::new(&self.bus, NM, path.to_owned(), iface).map_err(err)
        }

        fn device(&self, kind: u32) -> Result<Option<OwnedObjectPath>, String> {
            let nm = self.proxy(NM_PATH, NM)?;
            let devices: Vec<OwnedObjectPath> = nm.call("GetDevices", &()).map_err(err)?;
            for dev in devices {
                let t: u32 = self.proxy(dev.as_str(), DEVICE)?.get_property("DeviceType").map_err(err)?;
                if t == kind {
                    return Ok(Some(dev));
                }
            }
            Ok(None)
        }

        fn wifi_device(&self) -> Result<OwnedObjectPath, String> {
            self.device(TYPE_WIFI)?.ok_or_else(|| "this device has no Wi-Fi adapter".to_owned())
        }

        fn ip4(&self, device: &str) -> Result<(Vec<String>, String, Vec<String>), String> {
            let path: OwnedObjectPath = self.proxy(device, DEVICE)?.get_property("Ip4Config").map_err(err)?;
            if path.as_str() == "/" {
                return Ok((vec![], String::new(), vec![]));
            }
            let ip = self.proxy(path.as_str(), IP4)?;
            let data: Vec<HashMap<String, OwnedValue>> = ip.get_property("AddressData").map_err(err)?;
            let addrs = data
                .iter()
                .filter_map(|m| {
                    let a: String = m.get("address")?.try_clone().ok()?.try_into().ok()?;
                    let p: u32 = m.get("prefix")?.try_clone().ok()?.try_into().ok()?;
                    Some(format!("{a}/{p}"))
                })
                .collect();
            let gateway: String = ip.get_property("Gateway").unwrap_or_default();
            let dns: Vec<HashMap<String, OwnedValue>> = ip.get_property("NameserverData").unwrap_or_default();
            let dns = dns
                .iter()
                .filter_map(|m| m.get("address")?.try_clone().ok()?.try_into().ok())
                .collect();
            Ok((addrs, gateway, dns))
        }

        fn saved_wifi(&self) -> Result<Vec<SavedWifi>, String> {
            let settings = self.proxy(SETTINGS_PATH, SETTINGS)?;
            let paths: Vec<OwnedObjectPath> = settings.call("ListConnections", &()).map_err(err)?;
            let mut out = Vec::new();
            for path in paths {
                let s: Settings = self.proxy(path.as_str(), CONNECTION)?.call("GetSettings", &()).map_err(err)?;
                let Some(wifi) = s.get("802-11-wireless") else { continue };
                let Some(ssid) = wifi.get("ssid") else { continue };
                let bytes: Vec<u8> = ssid.try_clone().map_err(err)?.try_into().map_err(err)?;
                out.push(SavedWifi { path, ssid: String::from_utf8_lossy(&bytes).into_owned() });
            }
            Ok(out)
        }

        fn active_ssid(&self, dev: &str) -> Result<Option<String>, String> {
            let ap: OwnedObjectPath = self.proxy(dev, WIRELESS)?.get_property("ActiveAccessPoint").map_err(err)?;
            if ap.as_str() == "/" {
                return Ok(None);
            }
            let ssid: Vec<u8> = self.proxy(ap.as_str(), AP)?.get_property("Ssid").map_err(err)?;
            Ok(Some(String::from_utf8_lossy(&ssid).into_owned()))
        }

        pub fn status(&self) -> Result<NetStatus, String> {
            let nm = self.proxy(NM_PATH, NM)?;
            let mut st = NetStatus { wifi_enabled: nm.get_property("WirelessEnabled").map_err(err)?, ..Default::default() };
            if let Some(dev) = self.device(TYPE_WIFI)? {
                st.wifi_present = true;
                st.wifi_ssid = self.active_ssid(dev.as_str())?;
                st.wifi_ip4 = self.ip4(dev.as_str())?.0.into_iter().next();
            }
            if let Some(dev) = self.device(TYPE_ETHERNET)? {
                st.ethernet_present = true;
                let d = self.proxy(dev.as_str(), DEVICE)?;
                let state: u32 = d.get_property("State").map_err(err)?;
                st.ethernet_state = device_state_label(state).to_owned();
                st.ethernet_ip4 = self.ip4(dev.as_str())?.0.into_iter().next();
                st.ethernet_mac = d.get_property::<String>("HwAddress").ok();
            }
            Ok(st)
        }

        pub fn set_wifi_enabled(&self, on: bool) -> Result<(), String> {
            self.proxy(NM_PATH, NM)?.set_property("WirelessEnabled", on).map_err(err)
        }

        pub fn scan(&self) -> Result<(), String> {
            let dev = self.wifi_device()?;
            let opts: HashMap<&str, Value> = HashMap::new();
            self.proxy(dev.as_str(), WIRELESS)?.call::<_, _, ()>("RequestScan", &(opts,)).map_err(err)
        }

        pub fn networks(&self) -> Result<Vec<WifiNetwork>, String> {
            let dev = self.wifi_device()?;
            let wireless = self.proxy(dev.as_str(), WIRELESS)?;
            let aps: Vec<OwnedObjectPath> = wireless.call("GetAllAccessPoints", &()).map_err(err)?;
            let active: OwnedObjectPath = wireless.get_property("ActiveAccessPoint").map_err(err)?;
            let saved: Vec<String> = self.saved_wifi()?.into_iter().map(|s| s.ssid).collect();
            let mut out = Vec::new();
            for path in aps {
                let ap = self.proxy(path.as_str(), AP)?;
                let ssid: Vec<u8> = ap.get_property("Ssid").map_err(err)?;
                let ssid = String::from_utf8_lossy(&ssid).into_owned();
                let flags: u32 = ap.get_property("Flags").unwrap_or(0);
                let wpa: u32 = ap.get_property("WpaFlags").unwrap_or(0);
                let rsn: u32 = ap.get_property("RsnFlags").unwrap_or(0);
                out.push(WifiNetwork {
                    saved: saved.contains(&ssid),
                    active: path == active,
                    strength: ap.get_property("Strength").unwrap_or(0),
                    frequency_mhz: ap.get_property("Frequency").unwrap_or(0),
                    security: security_label(flags, wpa, rsn).to_owned(),
                    ssid,
                    mixed_security: false,
                });
            }
            Ok(merge_networks(out))
        }

        pub fn details(&self, ssid: &str) -> Result<Details, String> {
            let dev = self.wifi_device()?;
            let nets = self.networks()?;
            let net = nets.iter().find(|n| n.ssid == ssid);
            let mut d: Details = vec![("Network".into(), ssid.to_owned())];
            if let Some(n) = net {
                d.push(("Signal".into(), format!("{}%", n.strength)));
                d.push(("Security".into(), n.security.clone()));
                if n.mixed_security {
                    d.push(("Warning".into(), "mixed security".into()));
                }
                if n.frequency_mhz > 0 {
                    d.push((
                        "Channel".into(),
                        format!("{} ({:.1} GHz)", channel(n.frequency_mhz), n.frequency_mhz as f32 / 1000.0),
                    ));
                }
                d.push(("Saved".into(), if n.saved { "yes" } else { "no" }.into()));
                if n.active {
                    let (addrs, gw, dns) = self.ip4(dev.as_str())?;
                    d.push(("Address".into(), addrs.join(", ")));
                    d.push(("Gateway".into(), gw));
                    d.push(("DNS".into(), dns.join(", ")));
                }
            }
            let mac: String = self.proxy(dev.as_str(), DEVICE)?.get_property("HwAddress").unwrap_or_default();
            d.push(("MAC".into(), mac));
            Ok(d)
        }

        pub fn forget(&self, ssid: &str) -> Result<usize, String> {
            let mut n = 0;
            for s in self.saved_wifi()?.into_iter().filter(|s| s.ssid == ssid) {
                self.proxy(s.path.as_str(), CONNECTION)?.call::<_, _, ()>("Delete", &()).map_err(err)?;
                n += 1;
            }
            Ok(n)
        }

        /// Connect to `ssid`. A saved network is activated as it is unless a new password is given;
        /// otherwise a new connection is added. A new connection that fails is deleted again, so a
        /// mistyped password leaves nothing behind.
        pub fn connect_wifi(&self, ssid: &str, password: Option<&str>, hidden: bool) -> Result<(), ConnectError> {
            let other = |e: String| ConnectError::Other(e);
            let dev = self.wifi_device().map_err(other)?;
            let nm = self.proxy(NM_PATH, NM).map_err(other)?;
            let saved = self.saved_wifi().map_err(other)?;
            let existing = saved.iter().find(|s| s.ssid == ssid);

            let (active, created): (OwnedObjectPath, Option<OwnedObjectPath>) = match (existing, password) {
                (Some(conn), None) => {
                    let root = OwnedObjectPath::try_from("/").unwrap();
                    let a = nm
                        .call("ActivateConnection", &(&conn.path, &dev, &root))
                        .map_err(|e| other(e.to_string()))?;
                    (a, None)
                }
                (_, password) => {
                    // A new password for a saved network adds a new connection; the old one is
                    // only deleted after the new one activates (below), so a failure keeps it.
                    let net = if hidden { None } else { self.networks().map_err(other)?.into_iter().find(|n| n.ssid == ssid) };
                    if !hidden && net.is_none() {
                        return Err(other(format!("{ssid} is not in range any more")));
                    }
                    let needs_pw = hidden || net.as_ref().is_some_and(|n| n.needs_password());
                    if needs_pw && password.is_none_or(str::is_empty) {
                        return Err(ConnectError::NeedsPassword);
                    }
                    // Beacons are unauthenticated: when access points with this name disagree, one of
                    // them may be fake and could downgrade us (e.g. WPA3 to WPA2-PSK, giving it a
                    // handshake to crack). A single WPA2/WPA3 transition AP is labelled WPA2 by
                    // its own flags, so this does not block legitimate mixed-mode networks.
                    if net.as_ref().is_some_and(|n| n.mixed_security) {
                        return Err(other(format!(
                            "access points named {ssid} disagree on security (possible fake access point); not connecting"
                        )));
                    }
                    let key_mgmt = match net.as_ref() {
                        Some(n) if n.security == "WPA3" => "sae",
                        _ => "wpa-psk",
                    };
                    let mut conn: HashMap<&str, HashMap<&str, Value>> = HashMap::new();
                    conn.insert(
                        "connection",
                        HashMap::from([("id", Value::from(ssid)), ("type", Value::from("802-11-wireless"))]),
                    );
                    let mut wifi = HashMap::from([("ssid", Value::from(ssid.as_bytes().to_vec())), ("mode", Value::from("infrastructure"))]);
                    if hidden {
                        wifi.insert("hidden", Value::from(true));
                    }
                    conn.insert("802-11-wireless", wifi);
                    if let Some(pw) = password.filter(|p| !p.is_empty()) {
                        conn.insert(
                            "802-11-wireless-security",
                            HashMap::from([("key-mgmt", Value::from(key_mgmt)), ("psk", Value::from(pw))]),
                        );
                    }
                    let root = OwnedObjectPath::try_from("/").unwrap();
                    let (path, active): (OwnedObjectPath, OwnedObjectPath) = nm
                        .call("AddAndActivateConnection", &(conn, &dev, &root))
                        .map_err(|e| other(e.to_string()))?;
                    (active, Some(path))
                }
            };

            let result = self.wait_activated(active.as_str(), dev.as_str());
            let delete = |path: &OwnedObjectPath| {
                let _ = self.proxy(path.as_str(), CONNECTION).and_then(|p| p.call::<_, _, ()>("Delete", &()).map_err(err));
            };
            match (&result, &created) {
                // Failed: drop only what this attempt created; any saved profile stays as it was.
                (Err(_), Some(new)) => delete(new),
                // Worked with a new profile: older profiles for the same SSID are now stale.
                (Ok(()), Some(new)) => saved.iter().filter(|s| s.ssid == ssid && s.path != *new).for_each(|s| delete(&s.path)),
                _ => {}
            }
            result
        }

        /// The hotspot's saved connection, found by its id.
        fn hotspot_conn(&self) -> Result<Option<OwnedObjectPath>, String> {
            let settings = self.proxy(SETTINGS_PATH, SETTINGS)?;
            let paths: Vec<OwnedObjectPath> = settings.call("ListConnections", &()).map_err(err)?;
            for path in paths {
                let s: Settings = self.proxy(path.as_str(), CONNECTION)?.call("GetSettings", &()).map_err(err)?;
                let id: Option<String> = s.get("connection").and_then(|c| c.get("id")).and_then(|v| v.try_clone().ok()?.try_into().ok());
                if id.as_deref() == Some(HOTSPOT_ID) {
                    return Ok(Some(path));
                }
            }
            Ok(None)
        }

        /// The active-connection object of `conn`, if it is up (or coming up).
        fn active_of(&self, conn: &OwnedObjectPath) -> Result<Option<OwnedObjectPath>, String> {
            let actives: Vec<OwnedObjectPath> = self.proxy(NM_PATH, NM)?.get_property("ActiveConnections").map_err(err)?;
            for a in actives {
                let c: Result<OwnedObjectPath, _> = self.proxy(a.as_str(), ACTIVE).and_then(|p| p.get_property("Connection").map_err(err));
                if c.as_ref() == Ok(conn) {
                    return Ok(Some(a));
                }
            }
            Ok(None)
        }

        fn wifi_mac(&self) -> Result<String, String> {
            let dev = self.wifi_device()?;
            self.proxy(dev.as_str(), DEVICE)?.get_property("HwAddress").map_err(err)
        }

        fn create_hotspot(&self) -> Result<OwnedObjectPath, String> {
            let ssid = hotspot_ssid(&self.wifi_mac()?);
            let password = hotspot_password(&random_bytes(128)?);
            if password.len() != HOTSPOT_PASSWORD_LEN {
                return Err("could not make a hotspot password".into());
            }
            let mut conn: HashMap<&str, HashMap<&str, Value>> = HashMap::new();
            conn.insert(
                "connection",
                HashMap::from([("id", Value::from(HOTSPOT_ID)), ("type", Value::from("802-11-wireless")), ("autoconnect", Value::from(false))]),
            );
            conn.insert(
                "802-11-wireless",
                HashMap::from([("ssid", Value::from(ssid.as_bytes().to_vec())), ("mode", Value::from("ap")), ("band", Value::from("bg"))]),
            );
            conn.insert(
                "802-11-wireless-security",
                HashMap::from([
                    ("key-mgmt", Value::from("wpa-psk")),
                    ("psk", Value::from(password.as_str())),
                    ("proto", Value::from(vec!["rsn"])),
                    ("pairwise", Value::from(vec!["ccmp"])),
                    ("group", Value::from(vec!["ccmp"])),
                ]),
            );
            conn.insert("ipv4", HashMap::from([("method", Value::from("shared"))]));
            conn.insert("ipv6", HashMap::from([("method", Value::from("ignore"))]));
            self.proxy(SETTINGS_PATH, SETTINGS)?.call("AddConnection", &(conn,)).map_err(err)
        }

        pub fn hotspot(&self) -> Result<Hotspot, String> {
            let Some(conn) = self.hotspot_conn()? else {
                return Ok(Hotspot { ssid: hotspot_ssid(&self.wifi_mac()?), ..Hotspot::default() });
            };
            let c = self.proxy(conn.as_str(), CONNECTION)?;
            let s: Settings = c.call("GetSettings", &()).map_err(err)?;
            let ssid: Vec<u8> = s.get("802-11-wireless").and_then(|w| w.get("ssid")).and_then(|v| v.try_clone().ok()?.try_into().ok()).unwrap_or_default();
            // Secrets need the session's modify permission; without it the password is just not shown.
            let secrets: Result<Settings, _> = c.call("GetSecrets", &("802-11-wireless-security",));
            let password = secrets.ok().and_then(|s| s.get("802-11-wireless-security")?.get("psk")?.try_clone().ok()?.try_into().ok());
            let active = match self.active_of(&conn)? {
                Some(a) => self.proxy(a.as_str(), ACTIVE)?.get_property::<u32>("State").map_err(err)? == 2,
                None => false,
            };
            let (clients, address) = if active {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                let leases = std::fs::read_to_string(HOTSPOT_LEASES).ok().map(|t| count_leases(&t, now));
                let dev = self.wifi_device()?;
                (leases, self.ip4(dev.as_str()).ok().and_then(|(a, _, _)| a.into_iter().next()))
            } else {
                (None, None)
            };
            Ok(Hotspot { exists: true, active, ssid: String::from_utf8_lossy(&ssid).into_owned(), password, clients, address })
        }

        /// Up (creating it the first time) or down. Up takes wlan0 off any Wi-Fi network.
        pub fn set_hotspot(&self, on: bool) -> Result<(), String> {
            let conn = self.hotspot_conn()?;
            if !on {
                let Some(conn) = conn else { return Ok(()) };
                if let Some(a) = self.active_of(&conn)? {
                    self.proxy(NM_PATH, NM)?.call::<_, _, ()>("DeactivateConnection", &(&a,)).map_err(err)?;
                }
                return Ok(());
            }
            let conn = match conn {
                Some(c) => c,
                None => self.create_hotspot()?,
            };
            let dev = self.wifi_device()?;
            let root = OwnedObjectPath::try_from("/").unwrap();
            let active: OwnedObjectPath = self.proxy(NM_PATH, NM)?.call("ActivateConnection", &(&conn, &dev, &root)).map_err(err)?;
            self.wait_activated(active.as_str(), dev.as_str()).map_err(|e| match e {
                ConnectError::NeedsPassword => "the access point would not start (secrets)".to_owned(),
                ConnectError::Other(e) => e,
            })
        }

        /// Wired devices (built-in port and USB), with their object paths.
        fn wired(&self) -> Result<Vec<(OwnedObjectPath, Uplink)>, String> {
            let devices: Vec<OwnedObjectPath> = self.proxy(NM_PATH, NM)?.call("GetDevices", &()).map_err(err)?;
            let mut out = Vec::new();
            for dev in devices {
                let d = self.proxy(dev.as_str(), DEVICE)?;
                if d.get_property::<u32>("DeviceType").map_err(err)? != TYPE_ETHERNET {
                    continue;
                }
                let state: u32 = d.get_property("State").map_err(err)?;
                let active: OwnedObjectPath = d.get_property("ActiveConnection").map_err(err)?;
                let default_route = active.as_str() != "/" && self.proxy(active.as_str(), ACTIVE)?.get_property::<bool>("Default").unwrap_or(false);
                let u = Uplink {
                    iface: d.get_property("Interface").map_err(err)?,
                    usb: udi_is_usb(&d.get_property::<String>("Udi").unwrap_or_default()),
                    state: device_state_label(state).to_owned(),
                    ip4: self.ip4(dev.as_str())?.0.into_iter().next(),
                    default_route,
                };
                out.push((dev, u));
            }
            out.sort_by(|a, b| (a.1.usb, &a.1.iface).cmp(&(b.1.usb, &b.1.iface)));
            Ok(out)
        }

        pub fn uplinks(&self) -> Result<Vec<Uplink>, String> {
            Ok(self.wired()?.into_iter().map(|(_, u)| u).collect())
        }

        /// The connected device's ipv4.route-metric, changed in place with Reapply: nothing saved
        /// changes, and it goes back to the profile's value when the device reconnects.
        /// `only_from`: change it only if it is that now (to undo our own change and nothing else).
        fn set_metric(&self, dev: &str, metric: i64, only_from: Option<i64>) -> Result<(), String> {
            let d = self.proxy(dev, DEVICE)?;
            let (mut applied, version): (Settings, u64) = d.call("GetAppliedConnection", &(0u32,)).map_err(err)?;
            let now: i64 = applied.get("ipv4").and_then(|m| m.get("route-metric")).and_then(|v| v.try_clone().ok()?.try_into().ok()).unwrap_or(-1);
            if now == metric || only_from.is_some_and(|f| f != now) {
                return Ok(());
            }
            let value = OwnedValue::try_from(Value::from(metric)).map_err(err)?;
            applied.entry("ipv4".to_owned()).or_default().insert("route-metric".to_owned(), value);
            d.call::<_, _, ()>("Reapply", &(applied, version, 0u32)).map_err(err)
        }

        /// Send the hotspot's traffic out through `choice`: bring that device up if it is down and
        /// give it the lowest metric; Auto takes our metric off again. Returns the interface used.
        pub fn set_uplink(&self, choice: UplinkChoice) -> Result<Option<String>, String> {
            let wired = self.wired()?;
            let pick = match choice {
                UplinkChoice::Auto => None,
                _ => {
                    let mut fits: Vec<_> = wired.iter().filter(|(_, u)| choice.matches(u)).collect();
                    // a connected one first, then one with a cable in
                    fits.sort_by_key(|(_, u)| match u.state.as_str() {
                        "connected" => 0,
                        "no cable" | "unmanaged" => 2,
                        _ => 1,
                    });
                    match fits.first() {
                        Some(f) if f.1.state != "no cable" && f.1.state != "unmanaged" => Some(*f),
                        Some(f) => return Err(format!("{} has no cable plugged in", f.1.iface)),
                        None if choice == UplinkChoice::Usb => {
                            return Err("no USB network device: plug in a USB Ethernet adapter, or a phone with USB tethering on".into())
                        }
                        None => return Err("this device has no built-in Ethernet port".into()),
                    }
                }
            };
            for (path, u) in &wired {
                if pick.is_none_or(|p| p.0 != *path) && u.state == "connected" {
                    self.set_metric(path.as_str(), -1, Some(UPLINK_METRIC))?;
                }
            }
            let Some((path, u)) = pick else { return Ok(None) };
            if u.state != "connected" {
                let root = OwnedObjectPath::try_from("/").unwrap();
                self.proxy(NM_PATH, NM)?.call::<_, _, OwnedObjectPath>("ActivateConnection", &(&root, path, &root)).map_err(err)?;
                let d = self.proxy(path.as_str(), DEVICE)?;
                let deadline = Instant::now() + Duration::from_secs(30);
                while d.get_property::<u32>("State").map_err(err)? != 100 {
                    if Instant::now() > deadline {
                        return Err(format!("{} did not connect in 30 s (no DHCP on that cable?)", u.iface));
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
            self.set_metric(path.as_str(), UPLINK_METRIC, None)?;
            Ok(Some(u.iface.clone()))
        }

        /// A new password: the connection is made again (only while it is off).
        pub fn new_hotspot_password(&self) -> Result<(), String> {
            if let Some(conn) = self.hotspot_conn()? {
                if self.active_of(&conn)?.is_some() {
                    return Err("turn the hotspot off first".into());
                }
                self.proxy(conn.as_str(), CONNECTION)?.call::<_, _, ()>("Delete", &()).map_err(err)?;
            }
            self.create_hotspot().map(|_| ())
        }

        fn wait_activated(&self, active: &str, dev: &str) -> Result<(), ConnectError> {
            let deadline = Instant::now() + Duration::from_secs(40);
            let device = self.proxy(dev, DEVICE).map_err(ConnectError::Other)?;
            while Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(500));
                // The active connection object disappears when activation fails.
                let state: Result<u32, _> = self.proxy(active, ACTIVE).and_then(|p| p.get_property("State").map_err(err));
                match state {
                    Ok(2) => return Ok(()),
                    Ok(3) | Ok(4) | Err(_) => break,
                    _ => {}
                }
            }
            // NMDeviceStateReason: 7 no secrets, 8-11 supplicant failures (usually a wrong password).
            let (_, reason): (u32, u32) = device.get_property("StateReason").unwrap_or((0, 0));
            match reason {
                7..=11 => Err(ConnectError::NeedsPassword),
                0 if Instant::now() >= deadline => Err(ConnectError::Other("timed out".into())),
                r => Err(ConnectError::Other(format!("NetworkManager gave up (reason {r})"))),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn net(ssid: &str, strength: u8, active: bool, saved: bool) -> WifiNetwork {
        WifiNetwork {
            ssid: ssid.into(),
            strength,
            security: "WPA2".into(),
            frequency_mhz: 2447,
            saved,
            active,
            mixed_security: false,
        }
    }

    #[test]
    fn hotspot_names_and_passwords() {
        assert_eq!(hotspot_ssid("2c:cf:67:00:ab:cd"), "PocketTerm-ABCD");
        assert_eq!(hotspot_ssid(""), "PocketTerm-");
        let all: Vec<u8> = (0..=255).cycle().take(1024).map(|b: u16| b as u8).collect();
        let p = hotspot_password(&all);
        assert_eq!(p.len(), HOTSPOT_PASSWORD_LEN);
        assert!(p.bytes().all(|c| PASSWORD_ALPHABET.contains(&c)));
        assert!(!p.contains(['0', 'O', '1', 'l', 'I']));
        // bytes past the last whole multiple of the alphabet are skipped, not folded in
        let n = PASSWORD_ALPHABET.len() as u8;
        let limit = 256 - 256 % PASSWORD_ALPHABET.len();
        assert_eq!(hotspot_password(&[limit as u8, 255, 0]), "a");
        assert!(limit > n as usize);
    }

    #[test]
    fn wifi_qr() {
        assert_eq!(wifi_qr_text("PocketTerm-0A1B", "abcDEF234xyz"), "WIFI:T:WPA;S:PocketTerm-0A1B;P:abcDEF234xyz;;");
        assert_eq!(wifi_qr_text(r#"a;b,c:d"e\f"#, "p;w"), r#"WIFI:T:WPA;S:a\;b\,c\:d\"e\\f;P:p\;w;;"#);
        let (n, m) = qr_modules(&wifi_qr_text("PocketTerm-ABCD", "abcdefghijkm")).unwrap();
        assert_eq!(m.len(), n * n);
        assert!((21..=41).contains(&n), "{n}");
        // the three finder patterns: a dark 7x7 ring with a light ring inside it
        let at = |x: usize, y: usize| m[y * n + x];
        for (ox, oy) in [(0, 0), (n - 7, 0), (0, n - 7)] {
            assert!((0..7).all(|i| at(ox + i, oy) && at(ox + i, oy + 6) && at(ox, oy + i) && at(ox + 6, oy + i)));
            assert!((1..6).all(|i| !at(ox + i, oy + 1) && !at(ox + 1, oy + i)));
            assert!(at(ox + 3, oy + 3));
        }
    }

    #[test]
    fn uplinks() {
        assert!(!udi_is_usb("/sys/devices/platform/axi/1000120000.pcie/1f00100000.ethernet/net/eth0"));
        assert!(udi_is_usb("/sys/devices/platform/axi/1000120000.pcie/1f00200000.usb/xhci-hcd.0/usb1/1-1/1-1:1.0/net/enx00e04c680001"));
        assert!(!udi_is_usb(""));
        let lan = Uplink { iface: "eth0".into(), ..Uplink::default() };
        let usb = Uplink { iface: "usb0".into(), usb: true, ..Uplink::default() };
        assert!(UplinkChoice::Lan.matches(&lan) && !UplinkChoice::Lan.matches(&usb));
        assert!(UplinkChoice::Usb.matches(&usb) && !UplinkChoice::Usb.matches(&lan));
        assert!(UplinkChoice::Auto.matches(&lan) && UplinkChoice::Auto.matches(&usb));
        for c in UplinkChoice::ALL {
            assert_eq!(UplinkChoice::from_id(&format!("{}\n", c.id())), Some(c));
        }
        assert_eq!(UplinkChoice::from_id("wifi"), None);
    }

    #[test]
    fn leases_that_count() {
        let t = "1797110000 aa:bb:cc:dd:ee:01 10.42.0.23 phone *\n1797000000 aa:bb:cc:dd:ee:02 10.42.0.24 old *\n0 aa:bb:cc:dd:ee:03 10.42.0.25 * *\n";
        assert_eq!(count_leases(t, 1797100000), 2);
        assert_eq!(count_leases("", 0), 0);
    }

    #[test]
    fn channels() {
        assert_eq!(channel(2412), 1);
        assert_eq!(channel(2447), 8);
        assert_eq!(channel(2484), 14);
        assert_eq!(channel(5180), 36);
        assert_eq!(channel(5955), 1);
        assert_eq!(channel(0), 0);
    }

    #[test]
    fn security_labels() {
        assert_eq!(security_label(0, 0, 0), "Open");
        assert_eq!(security_label(1, 0, 0), "WEP");
        assert_eq!(security_label(1, 0, 0x188), "WPA2");
        assert_eq!(security_label(1, 0, 0x588), "WPA2"); // WPA2/WPA3 transition: PSK works
        assert_eq!(security_label(1, 0, 0x488), "WPA3");
        assert_eq!(security_label(1, 0, 0x288), "802.1X");
        assert_eq!(security_label(1, 0x108, 0), "WPA");
    }

    #[test]
    fn merges_by_ssid_and_drops_hidden() {
        let merged = merge_networks(vec![
            net("casa", 40, false, true),
            net("", 90, false, false),
            net("casa", 70, false, false),
            net("vecino", 80, false, false),
            net("tel", 20, true, true),
        ]);
        let names: Vec<_> = merged.iter().map(|n| (n.ssid.as_str(), n.strength, n.saved)).collect();
        assert_eq!(names, vec![("tel", 20, true), ("vecino", 80, false), ("casa", 70, true)]);
    }

    #[test]
    fn an_open_twin_cannot_downgrade_a_protected_ssid() {
        let mut twin = net("casa", 90, false, false);
        twin.security = "Open".into();
        let merged = merge_networks(vec![twin, net("casa", 30, false, true)]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].security, "WPA2");
        assert!(merged[0].needs_password());
        assert!(merged[0].mixed_security);
        assert_eq!(merged[0].strength, 90);
    }

    #[test]
    fn the_active_row_shows_the_security_in_use() {
        let mut twin = net("casa", 90, true, false);
        twin.security = "Open".into();
        let merged = merge_networks(vec![net("casa", 30, false, true), twin]);
        assert_eq!(merged[0].security, "Open");
        assert!(merged[0].active && merged[0].mixed_security);
    }

    #[test]
    fn a_wpa2_twin_of_a_wpa3_network_is_flagged_not_trusted() {
        let mut wpa3 = net("casa", 30, false, false);
        wpa3.security = "WPA3".into();
        let merged = merge_networks(vec![net("casa", 90, false, false), wpa3]);
        assert_eq!(merged[0].security, "WPA3");
        assert!(merged[0].mixed_security);
    }

    #[test]
    fn open_networks_need_no_password() {
        let mut n = net("x", 1, false, false);
        assert!(n.needs_password());
        n.security = "Open".into();
        assert!(!n.needs_password());
    }
}

//! Bluetooth through BlueZ over D-Bus, as the user: Debian's bus policy lets any local user talk to
//! org.bluez, so this needs no root and no helper operation. flatline registers its own pairing
//! agent (org.bluez.Agent1, DisplayYesNo) on its connection; the UI shows the agent's prompts and
//! answers them. Spec: vault Flatline/SPEC-bluetooth.md.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long the user has to answer a pairing prompt before the agent says no.
pub const PROMPT_SECS: u64 = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Keyboard,
    Mouse,
    Gamepad,
    Audio,
    Phone,
    Computer,
    Other,
}

/// BlueZ's Icon property (freedesktop icon names) to a kind.
pub fn kind_from_icon(icon: &str) -> Kind {
    match icon {
        "input-keyboard" => Kind::Keyboard,
        "input-mouse" | "input-tablet" => Kind::Mouse,
        "input-gaming" => Kind::Gamepad,
        "phone" => Kind::Phone,
        "computer" => Kind::Computer,
        i if i.starts_with("audio-") => Kind::Audio,
        _ => Kind::Other,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Adapter {
    pub powered: bool,
    pub discovering: bool,
    pub pairable: bool,
    pub name: String,
    pub address: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// D-Bus object path, e.g. /org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF
    pub path: String,
    pub address: String,
    /// Alias (BlueZ falls back to the address with dashes when the device has no name).
    pub name: String,
    pub kind: Kind,
    pub paired: bool,
    pub trusted: bool,
    pub connected: bool,
    /// Only while the device is being seen by a discovery.
    pub rssi: Option<i16>,
    pub battery: Option<u8>,
}

impl Device {
    /// BlueZ names an unnamed device after its address.
    pub fn has_name(&self) -> bool {
        !self.name.is_empty() && self.name.replace('-', ":") != self.address
    }
}

/// What the list shows: paired devices (connected first, then by name), then the ones a discovery
/// is seeing now (named first, strongest first). Cached unpaired devices that are out of range
/// (no RSSI) are left out.
pub fn arrange(mut devices: Vec<Device>) -> Vec<Device> {
    devices.retain(|d| d.paired || d.rssi.is_some());
    devices.sort_by(|a, b| {
        b.paired
            .cmp(&a.paired)
            .then(b.connected.cmp(&a.connected))
            .then(b.has_name().cmp(&a.has_name()))
            .then(if a.paired { std::cmp::Ordering::Equal } else { b.rssi.cmp(&a.rssi) })
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    devices
}

/// What the agent asks the user to see or decide.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Prompt {
    /// Numeric comparison: does the device show this number? Needs a yes or no.
    Confirm { device: String, passkey: String },
    /// Type this on the device (a keyboard), then Enter. Nothing to answer.
    Display { device: String, code: String },
}

/// The agent's side of a prompt, shared with the UI: the agent sets a prompt and, for Confirm,
/// waits for `answer`; BlueZ's Cancel or the deadline end it.
#[derive(Default)]
pub struct AgentState {
    inner: Mutex<AgentInner>,
}

#[derive(Default)]
struct AgentInner {
    prompt: Option<Prompt>,
    answer: Option<bool>,
    /// Bumped by every new prompt, so an answer meant for an old one is not taken.
    serial: u64,
}

impl AgentState {
    pub fn prompt(&self) -> Option<Prompt> {
        self.inner.lock().unwrap().prompt.clone()
    }

    pub fn set_prompt(&self, p: Prompt) -> u64 {
        let mut i = self.inner.lock().unwrap();
        i.serial += 1;
        i.prompt = Some(p);
        i.answer = None;
        i.serial
    }

    /// The user's yes or no to the prompt on screen. The first answer stands: closing the
    /// question right after choosing Yes must not turn it into a no.
    pub fn answer(&self, yes: bool) {
        let mut i = self.inner.lock().unwrap();
        if i.answer.is_none() {
            i.answer = Some(yes);
        }
    }

    /// The prompt is over (paired, failed or cancelled).
    pub fn clear(&self) {
        let mut i = self.inner.lock().unwrap();
        i.prompt = None;
        i.answer = Some(false);
    }

    /// The answer to prompt `serial`, if there is one yet. A newer prompt means no.
    pub fn poll(&self, serial: u64) -> Option<bool> {
        let i = self.inner.lock().unwrap();
        if i.serial != serial {
            return Some(false);
        }
        i.answer
    }

    /// Blocking wait for a Confirm answer; false on timeout. For the mock and tests: the real
    /// agent waits asynchronously so the bus keeps running.
    pub fn wait(&self, serial: u64, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        while Instant::now() < end {
            if let Some(a) = self.poll(serial) {
                return a;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }
}

/// What the Bluetooth app needs. Every call blocks: call them off the UI thread.
pub trait Bluetooth: Send + Sync {
    fn adapter(&self) -> Result<Adapter, String>;
    fn devices(&self) -> Result<Vec<Device>, String>;
    fn set_powered(&self, on: bool) -> Result<(), String>;
    /// Start or stop a discovery; the adapter is pairable only while one runs.
    fn discover(&self, on: bool) -> Result<(), String>;
    /// Pair (answering the agent's prompts through `agent()`), then trust the device so it
    /// reconnects on its own. Blocks until BlueZ is done.
    fn pair(&self, path: &str) -> Result<(), String>;
    fn connect(&self, path: &str) -> Result<(), String>;
    fn disconnect(&self, path: &str) -> Result<(), String>;
    /// Remove the pairing and the cached device.
    fn forget(&self, path: &str) -> Result<(), String>;
    fn agent(&self) -> Arc<AgentState>;
}

/// "org.bluez.Error.Failed: br-connection-page-timeout" -> "br-connection-page-timeout"
pub fn short_error(e: &str) -> String {
    let e = e.trim();
    let tail = e.rsplit_once("org.bluez.Error.").map(|(_, t)| t).unwrap_or(e);
    match tail.split_once(": ") {
        Some((_, msg)) if !msg.trim().is_empty() => msg.trim().to_owned(),
        Some((name, _)) => name.to_owned(),
        None => tail.trim_end_matches(':').to_owned(),
    }
}

pub mod bluez {
    //! The real one: BlueZ on the system bus.
    use super::*;
    use zbus::blocking::Connection;
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

    const BLUEZ: &str = "org.bluez";
    const ADAPTER: &str = "org.bluez.Adapter1";
    const DEVICE: &str = "org.bluez.Device1";
    const BATTERY: &str = "org.bluez.Battery1";
    const AGENT_PATH: &str = "/org/flatline/bluetooth/agent";

    type Props = HashMap<String, OwnedValue>;
    type Managed = HashMap<OwnedObjectPath, HashMap<String, Props>>;

    fn get<T: TryFrom<OwnedValue>>(p: &Props, key: &str) -> Option<T> {
        p.get(key)?.try_clone().ok()?.try_into().ok()
    }

    #[derive(Debug, zbus::DBusError)]
    #[zbus(prefix = "org.bluez.Error")]
    enum AgentError {
        #[zbus(error)]
        ZBus(zbus::Error),
        Rejected(String),
        Canceled(String),
    }

    struct Agent {
        state: Arc<AgentState>,
    }

    /// The device's alias, for a prompt; the address part of the path if BlueZ does not answer.
    async fn alias(conn: &zbus::Connection, device: &OwnedObjectPath) -> String {
        let fallback = device.as_str().rsplit('/').next().unwrap_or("").trim_start_matches("dev_").replace('_', ":");
        let Ok(p) = zbus::Proxy::new(conn, BLUEZ, device.as_str(), DEVICE).await else { return fallback };
        p.get_property::<String>("Alias").await.unwrap_or(fallback)
    }

    #[zbus::interface(name = "org.bluez.Agent1")]
    impl Agent {
        fn release(&self) {
            self.state.clear();
        }

        // No PIN pad in this version: modern devices use the passkey methods below.
        fn request_pin_code(&self, _device: OwnedObjectPath) -> Result<String, AgentError> {
            Err(AgentError::Rejected("flatline cannot enter a PIN".into()))
        }

        fn request_passkey(&self, _device: OwnedObjectPath) -> Result<u32, AgentError> {
            Err(AgentError::Rejected("flatline cannot enter a passkey".into()))
        }

        async fn display_pin_code(&self, #[zbus(connection)] conn: &zbus::Connection, device: OwnedObjectPath, pincode: String) -> Result<(), AgentError> {
            let name = alias(conn, &device).await;
            self.state.set_prompt(Prompt::Display { device: name, code: pincode });
            Ok(())
        }

        // Called again as the user types (entered = digits so far): the code stays the same.
        async fn display_passkey(&self, #[zbus(connection)] conn: &zbus::Connection, device: OwnedObjectPath, passkey: u32, _entered: u16) {
            let code = format!("{passkey:06}");
            if matches!(self.state.prompt(), Some(Prompt::Display { code: ref c, .. }) if *c == code) {
                return;
            }
            let name = alias(conn, &device).await;
            self.state.set_prompt(Prompt::Display { device: name, code });
        }

        async fn request_confirmation(&self, #[zbus(connection)] conn: &zbus::Connection, device: OwnedObjectPath, passkey: u32) -> Result<(), AgentError> {
            let name = alias(conn, &device).await;
            let serial = self.state.set_prompt(Prompt::Confirm { device: name, passkey: format!("{passkey:06}") });
            let end = Instant::now() + Duration::from_secs(PROMPT_SECS);
            // poll instead of blocking: the bus (and the Pair call waiting on it) keeps running
            while Instant::now() < end {
                match self.state.poll(serial) {
                    Some(true) => return Ok(()),
                    Some(false) => return Err(AgentError::Rejected("the user said no".into())),
                    None => {
                        async_io::Timer::after(Duration::from_millis(100)).await;
                    }
                }
            }
            self.state.clear();
            Err(AgentError::Rejected("no answer in time".into()))
        }

        // Incoming "just works" pairing: flatline does not accept pairings it did not start.
        fn request_authorization(&self, _device: OwnedObjectPath) -> Result<(), AgentError> {
            Err(AgentError::Rejected("flatline only pairs from its Bluetooth app".into()))
        }

        // A paired device reconnecting (keyboard, gamepad): yes; anything else: no.
        async fn authorize_service(&self, #[zbus(connection)] conn: &zbus::Connection, device: OwnedObjectPath, _uuid: String) -> Result<(), AgentError> {
            let p = zbus::Proxy::new(conn, BLUEZ, device.as_str(), DEVICE).await?;
            if p.get_property::<bool>("Paired").await.unwrap_or(false) {
                Ok(())
            } else {
                Err(AgentError::Rejected("not paired".into()))
            }
        }

        fn cancel(&self) {
            self.state.clear();
        }
    }

    pub struct BlueZ {
        bus: Connection,
        agent: Arc<AgentState>,
        /// A search from the app is running: the only time the adapter may be pairable.
        searching: std::sync::atomic::AtomicBool,
    }

    fn err(e: impl std::fmt::Display) -> String {
        short_error(&e.to_string())
    }

    impl BlueZ {
        /// Connect to the system bus, serve the agent and make it BlueZ's default.
        pub fn connect() -> Result<Self, String> {
            let agent = Arc::new(AgentState::default());
            let bus = zbus::blocking::connection::Builder::system()
                .and_then(|b| b.serve_at(AGENT_PATH, Agent { state: agent.clone() }))
                .and_then(|b| b.build())
                .map_err(|e| format!("cannot reach the system D-Bus: {e}"))?;
            let me = Self { bus, agent, searching: std::sync::atomic::AtomicBool::new(false) };
            me.register_agent()?;
            Ok(me)
        }

        /// Again after bluetoothd restarts (it forgets agents); "already exists" is fine.
        /// BlueZ (AlwaysPairable = false) makes the adapter pairable whenever a default agent is
        /// registered: put it back unless a search is running (measured on the device, 2026-12-12).
        pub fn register_agent(&self) -> Result<(), String> {
            self.register()?;
            if !self.searching.load(std::sync::atomic::Ordering::SeqCst) {
                let a = self.adapter_path()?;
                self.set(&a, ADAPTER, "Pairable", Value::from(false))?;
            }
            Ok(())
        }

        fn register(&self) -> Result<(), String> {
            let path = zbus::zvariant::ObjectPath::try_from(AGENT_PATH).map_err(err)?;
            match self.call("/org/bluez", "org.bluez.AgentManager1", "RegisterAgent", &(&path, "DisplayYesNo")) {
                Ok(()) => {}
                Err(e) if e.contains("Already") => {}
                Err(e) => return Err(format!("BlueZ refused flatline's pairing agent: {e}")),
            }
            self.call("/org/bluez", "org.bluez.AgentManager1", "RequestDefaultAgent", &(&path,))
        }

        fn call<B>(&self, path: &str, iface: &str, method: &str, body: &B) -> Result<(), String>
        where
            B: serde::ser::Serialize + zbus::zvariant::DynamicType,
        {
            self.bus.call_method(Some(BLUEZ), path, Some(iface), method, body).map(|_| ()).map_err(err)
        }

        fn managed(&self) -> Result<Managed, String> {
            let reply = self
                .bus
                .call_method(Some(BLUEZ), "/", Some("org.freedesktop.DBus.ObjectManager"), "GetManagedObjects", &())
                .map_err(|e| format!("bluetoothd does not answer: {}", err(e)))?;
            reply.body().deserialize::<Managed>().map_err(err)
        }

        fn adapter_path(&self) -> Result<String, String> {
            let m = self.managed()?;
            let mut paths: Vec<&str> = m.iter().filter(|(_, ifs)| ifs.contains_key(ADAPTER)).map(|(p, _)| p.as_str()).collect();
            paths.sort();
            paths.first().map(|p| (*p).to_owned()).ok_or_else(|| "no Bluetooth adapter (is bluetooth.service running?)".to_owned())
        }

        fn set(&self, path: &str, iface: &str, prop: &str, value: Value<'_>) -> Result<(), String> {
            self.call(path, "org.freedesktop.DBus.Properties", "Set", &(iface, prop, value))
        }
    }

    impl Bluetooth for BlueZ {
        fn adapter(&self) -> Result<Adapter, String> {
            let m = self.managed()?;
            let path = self.adapter_path()?;
            let p = m.iter().find(|(k, _)| k.as_str() == path).and_then(|(_, ifs)| ifs.get(ADAPTER)).ok_or("no adapter")?;
            Ok(Adapter {
                powered: get(p, "Powered").unwrap_or(false),
                discovering: get(p, "Discovering").unwrap_or(false),
                pairable: get(p, "Pairable").unwrap_or(false),
                name: get(p, "Alias").unwrap_or_default(),
                address: get(p, "Address").unwrap_or_default(),
            })
        }

        fn devices(&self) -> Result<Vec<Device>, String> {
            let m = self.managed()?;
            let out = m
                .iter()
                .filter_map(|(path, ifs)| {
                    let p = ifs.get(DEVICE)?;
                    Some(Device {
                        path: path.as_str().to_owned(),
                        address: get(p, "Address").unwrap_or_default(),
                        name: get(p, "Alias").unwrap_or_default(),
                        kind: kind_from_icon(&get::<String>(p, "Icon").unwrap_or_default()),
                        paired: get(p, "Paired").unwrap_or(false),
                        trusted: get(p, "Trusted").unwrap_or(false),
                        connected: get(p, "Connected").unwrap_or(false),
                        rssi: get(p, "RSSI"),
                        battery: ifs.get(BATTERY).and_then(|b| get(b, "Percentage")),
                    })
                })
                .collect();
            Ok(arrange(out))
        }

        fn set_powered(&self, on: bool) -> Result<(), String> {
            let a = self.adapter_path()?;
            self.set(&a, ADAPTER, "Powered", Value::from(on))
        }

        fn discover(&self, on: bool) -> Result<(), String> {
            let a = self.adapter_path()?;
            self.searching.store(on, std::sync::atomic::Ordering::SeqCst);
            if on {
                self.register_agent()?;
                self.set(&a, ADAPTER, "Pairable", Value::from(true))?;
                self.call(&a, ADAPTER, "StartDiscovery", &())
            } else {
                let stop = self.call(&a, ADAPTER, "StopDiscovery", &());
                self.set(&a, ADAPTER, "Pairable", Value::from(false))?;
                // "Not discovering" is not a failure when stopping
                match stop {
                    Err(e) if !e.contains("No discovery started") && !e.contains("Not Ready") => Err(e),
                    _ => Ok(()),
                }
            }
        }

        fn pair(&self, path: &str) -> Result<(), String> {
            self.register_agent()?;
            let r = self.call(path, DEVICE, "Pair", &());
            self.agent.clear();
            r?;
            self.set(path, DEVICE, "Trusted", Value::from(true))
        }

        fn connect(&self, path: &str) -> Result<(), String> {
            self.call(path, DEVICE, "Connect", &())
        }

        fn disconnect(&self, path: &str) -> Result<(), String> {
            self.call(path, DEVICE, "Disconnect", &())
        }

        fn forget(&self, path: &str) -> Result<(), String> {
            let a = self.adapter_path()?;
            let dev = zbus::zvariant::ObjectPath::try_from(path).map_err(err)?;
            self.call(&a, ADAPTER, "RemoveDevice", &(&dev,))
        }

        fn agent(&self) -> Arc<AgentState> {
            self.agent.clone()
        }
    }
}

/// For `--mock` and tests: four devices, one paired and connected; pairing the phone asks for a
/// numeric comparison, the keyboard shows a passkey.
pub struct Mock {
    state: Mutex<(Adapter, Vec<Device>)>,
    agent: Arc<AgentState>,
}

impl Default for Mock {
    fn default() -> Self {
        let d = |n: &str, a: &str, kind, paired, connected, rssi, battery| Device {
            path: format!("/org/bluez/hci0/dev_{}", a.replace(':', "_")),
            address: a.into(),
            name: n.into(),
            kind,
            paired,
            trusted: paired,
            connected,
            rssi,
            battery,
        };
        Self {
            state: Mutex::new((
                Adapter { powered: true, discovering: false, pairable: false, name: "pocketterm".into(), address: "2C:CF:67:00:00:02".into() },
                vec![
                    d("Pro Controller", "98:B6:E9:00:00:01", Kind::Gamepad, true, true, None, Some(80)),
                    d("Travel Mouse", "C8:3F:26:00:00:02", Kind::Mouse, true, false, None, None),
                    d("Phone", "5C:F9:38:00:00:03", Kind::Phone, false, false, Some(-58), None),
                    d("BT Keyboard", "DC:2C:26:00:00:04", Kind::Keyboard, false, false, Some(-71), None),
                    d("E4-11-5B-00-00-05", "E4:11:5B:00:00:05", Kind::Other, false, false, Some(-90), None),
                ],
            )),
            agent: Arc::new(AgentState::default()),
        }
    }
}

impl Mock {
    fn with<R>(&self, path: &str, f: impl FnOnce(&mut Device) -> R) -> Result<R, String> {
        let mut s = self.state.lock().unwrap();
        s.1.iter_mut().find(|d| d.path == path).map(f).ok_or_else(|| "Does Not Exist".to_owned())
    }
}

impl Bluetooth for Mock {
    fn adapter(&self) -> Result<Adapter, String> {
        Ok(self.state.lock().unwrap().0.clone())
    }

    fn devices(&self) -> Result<Vec<Device>, String> {
        let s = self.state.lock().unwrap();
        if !s.0.powered {
            return Ok(arrange(s.1.iter().filter(|d| d.paired).cloned().map(|d| Device { connected: false, ..d }).collect()));
        }
        // undiscovered devices are cached without RSSI, as BlueZ keeps them
        let seen = s.0.discovering;
        Ok(arrange(s.1.iter().cloned().map(|d| if d.paired || seen { d } else { Device { rssi: None, ..d } }).collect()))
    }

    fn set_powered(&self, on: bool) -> Result<(), String> {
        let mut s = self.state.lock().unwrap();
        s.0.powered = on;
        if !on {
            s.0.discovering = false;
            s.0.pairable = false;
        }
        Ok(())
    }

    fn discover(&self, on: bool) -> Result<(), String> {
        let mut s = self.state.lock().unwrap();
        if on && !s.0.powered {
            return Err("Not Ready".into());
        }
        s.0.discovering = on;
        s.0.pairable = on;
        Ok(())
    }

    fn pair(&self, path: &str) -> Result<(), String> {
        let (name, kind) = self.with(path, |d| (d.name.clone(), d.kind))?;
        let ok = match kind {
            Kind::Keyboard => {
                self.agent.set_prompt(Prompt::Display { device: name, code: "042817".into() });
                std::thread::sleep(Duration::from_millis(1500));
                true
            }
            _ => {
                let serial = self.agent.set_prompt(Prompt::Confirm { device: name, passkey: "318574".into() });
                self.agent.wait(serial, Duration::from_secs(PROMPT_SECS))
            }
        };
        self.agent.clear();
        if !ok {
            return Err("Authentication Rejected".into());
        }
        self.with(path, |d| {
            d.paired = true;
            d.trusted = true;
            d.connected = true;
        })
    }

    fn connect(&self, path: &str) -> Result<(), String> {
        self.with(path, |d| d.connected = true)
    }

    fn disconnect(&self, path: &str) -> Result<(), String> {
        self.with(path, |d| d.connected = false)
    }

    fn forget(&self, path: &str) -> Result<(), String> {
        let mut s = self.state.lock().unwrap();
        let before = s.1.len();
        s.1.retain(|d| d.path != path);
        if s.1.len() == before {
            return Err("Does Not Exist".into());
        }
        Ok(())
    }

    fn agent(&self) -> Arc<AgentState> {
        self.agent.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_from_icons() {
        assert_eq!(kind_from_icon("input-gaming"), Kind::Gamepad);
        assert_eq!(kind_from_icon("audio-headphones"), Kind::Audio);
        assert_eq!(kind_from_icon("audio-card"), Kind::Audio);
        assert_eq!(kind_from_icon(""), Kind::Other);
    }

    #[test]
    fn arrange_paired_then_seen() {
        let m = Mock::default();
        m.discover(true).unwrap();
        let names: Vec<String> = m.devices().unwrap().into_iter().map(|d| d.name).collect();
        assert_eq!(names, ["Pro Controller", "Travel Mouse", "Phone", "BT Keyboard", "E4-11-5B-00-00-05"]);
        // out of range and unpaired: hidden once the discovery stops
        m.discover(false).unwrap();
        assert_eq!(m.devices().unwrap().len(), 2);
    }

    #[test]
    fn unnamed_devices_are_recognised() {
        let m = Mock::default();
        m.discover(true).unwrap();
        let d = m.devices().unwrap();
        assert!(d[0].has_name());
        assert!(!d[4].has_name());
    }

    #[test]
    fn confirm_yes_no_and_timeout() {
        let a = AgentState::default();
        let s = a.set_prompt(Prompt::Confirm { device: "x".into(), passkey: "1".into() });
        assert_eq!(a.poll(s), None);
        a.answer(true);
        a.answer(false);
        assert_eq!(a.poll(s), Some(true), "the first answer stands");
        let s2 = a.set_prompt(Prompt::Confirm { device: "x".into(), passkey: "2".into() });
        // the old prompt's serial now reads as no; the new one is still open
        assert_eq!(a.poll(s), Some(false));
        assert_eq!(a.poll(s2), None);
        assert!(!a.wait(s2, Duration::from_millis(120)));
        a.clear();
        assert_eq!(a.prompt(), None);
        assert_eq!(a.poll(s2), Some(false));
    }

    #[test]
    fn mock_pairing_waits_for_the_user() {
        let m = Arc::new(Mock::default());
        m.discover(true).unwrap();
        let phone = m.devices().unwrap().into_iter().find(|d| d.name == "Phone").unwrap();
        let (m2, p2) = (m.clone(), phone.path.clone());
        let t = std::thread::spawn(move || m2.pair(&p2));
        let end = Instant::now() + Duration::from_secs(2);
        while m.agent().prompt().is_none() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(matches!(m.agent().prompt(), Some(Prompt::Confirm { ref passkey, .. }) if passkey == "318574"));
        m.agent().answer(true);
        t.join().unwrap().unwrap();
        let phone = m.devices().unwrap().into_iter().find(|d| d.name == "Phone").unwrap();
        assert!(phone.paired && phone.trusted && phone.connected);
        assert_eq!(m.agent().prompt(), None);
    }

    #[test]
    fn bluez_errors_are_shortened() {
        assert_eq!(short_error("org.bluez.Error.Failed: br-connection-page-timeout"), "br-connection-page-timeout");
        assert_eq!(short_error("org.bluez.Error.AuthenticationRejected: "), "AuthenticationRejected");
        assert_eq!(short_error("org.bluez.Error.AlreadyExists"), "AlreadyExists");
        assert_eq!(short_error("Not Ready"), "Not Ready");
    }
}

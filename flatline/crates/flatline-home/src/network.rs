//! Glue between the Network screen and the system backend.
//!
//! Every NetworkManager call runs on one worker thread, in order, so a scan and a connect never
//! overlap; results come back to the UI thread with `upgrade_in_event_loop`. The screen refreshes
//! every few seconds only while it is open; on Home the status bar address refreshes slowly.

use std::rc::Rc;
use std::sync::mpsc;
use std::sync::Arc;

use std::time::Duration;

use flatline_core::net::{Hotspot, Uplink, UplinkChoice};
use flatline_core::{ConnectError, Details, NetStatus, SystemBackend, WifiNetwork};
use slint::{ComponentHandle, Image, ModelRc, Rgb8Pixel, SharedPixelBuffer, SharedString, Timer, TimerMode, VecModel, Weak};

use crate::{DetailLine, HomeWindow, MenuItem, WifiRow};

type Job = Box<dyn FnOnce(&dyn SystemBackend) + Send>;

#[derive(Clone)]
pub struct Worker {
    tx: mpsc::Sender<Job>,
}

impl Worker {
    pub fn start(backend: Arc<dyn SystemBackend>) -> Self {
        let (tx, rx) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("flatline-net".into())
            .spawn(move || {
                for job in rx {
                    job(backend.as_ref());
                }
            })
            .expect("cannot start the network worker thread");
        Self { tx }
    }

    pub fn run(&self, job: impl FnOnce(&dyn SystemBackend) + Send + 'static) {
        let _ = self.tx.send(Box::new(job));
    }
}

fn row(n: &WifiNetwork) -> WifiRow {
    WifiRow {
        ssid: n.ssid.as_str().into(),
        strength: n.strength as i32,
        security: n.security.as_str().into(),
        saved: n.saved,
        active: n.active,
        mixed: n.mixed_security,
    }
}

/// Labels and values come from Rust in English; `say` in home.slint translates the known ones.
fn lines(window: &HomeWindow, d: &Details) -> ModelRc<DetailLine> {
    let v: Vec<DetailLine> = d
        .iter()
        .map(|(l, v)| DetailLine { label: window.invoke_say(l.into(), "".into()), value: window.invoke_say(v.into(), "".into()) })
        .collect();
    ModelRc::new(VecModel::from(v))
}

fn status_address(st: &NetStatus) -> String {
    match (&st.wifi_ssid, &st.wifi_ip4, &st.ethernet_ip4) {
        (_, _, Some(eth)) => format!("ETH {}", strip_prefix_len(eth)),
        (Some(ssid), Some(ip), _) => format!("{ssid} {}", strip_prefix_len(ip)),
        (Some(ssid), None, _) => ssid.clone(),
        _ => String::new(),
    }
}

fn strip_prefix_len(cidr: &str) -> &str {
    cidr.split('/').next().unwrap_or(cidr)
}

fn ethernet_details(st: &NetStatus) -> Details {
    if !st.ethernet_present {
        return vec![("Ethernet".into(), "not present".into())];
    }
    vec![
        ("State".into(), st.ethernet_state.clone()),
        ("Address".into(), st.ethernet_ip4.clone().unwrap_or_else(|| "-".into())),
        ("MAC".into(), st.ethernet_mac.clone().unwrap_or_else(|| "-".into())),
    ]
}

fn device_details(hostname: &str, st: &NetStatus, ssh: &str) -> Details {
    vec![
        ("Name".into(), hostname.into()),
        ("Wi-Fi".into(), st.wifi_ssid.clone().unwrap_or_else(|| "-".into())),
        ("Address".into(), st.wifi_ip4.clone().or_else(|| st.ethernet_ip4.clone()).unwrap_or_else(|| "-".into())),
        ("SSH".into(), ssh.into()),
        ("Connect with".into(), format!("ssh {}@{hostname}.local", crate::account_name())),
    ]
}

/// Network › Hotspot. Values go through `say` too: the fixed ones are translation keys.
fn hotspot_details(h: &Hotspot, uplinks: &[Uplink], choice: UplinkChoice) -> Details {
    let mut d = vec![
        ("State".into(), if h.active { "hotspot-state-on" } else { "hotspot-state-off" }.into()),
        ("Name".into(), h.ssid.clone()),
        ("Password".into(), h.password.clone().unwrap_or_else(|| if h.exists { "hotspot-pw-hidden" } else { "hotspot-pw-later" }.into())),
        ("Band".into(), "2.4 GHz".into()),
    ];
    if h.active {
        d.push(("Address".into(), h.address.clone().unwrap_or_else(|| "-".into())));
        d.push(("Devices".into(), h.clients.map(|n| n.to_string()).unwrap_or_else(|| "-".into())));
    }
    d.push(("Internet from".into(), uplink_label(choice).into()));
    d.push(("Internet for devices".into(), uplinks.iter().find(|u| u.default_route).map(uplink_text).unwrap_or_else(|| "hotspot-no-uplink".into())));
    d
}

fn uplink_label(c: UplinkChoice) -> &'static str {
    match c {
        UplinkChoice::Auto => "Automatic",
        UplinkChoice::Lan => "Built-in LAN",
        UplinkChoice::Usb => "USB",
    }
}

/// "USB (usb0) · 172.20.10.2/28", "LAN (eth0) · no cable"
fn uplink_text(u: &Uplink) -> String {
    let kind = if u.usb { "USB" } else { "LAN" };
    format!("{kind} ({}) · {}", u.iface, u.ip4.clone().unwrap_or_else(|| u.state.clone()))
}

/// The saved choice; Automatic when there is none.
pub fn load_uplink() -> UplinkChoice {
    std::fs::read_to_string(crate::config_path("hotspot-uplink")).ok().and_then(|s| UplinkChoice::from_id(&s)).unwrap_or_default()
}

fn save_uplink(c: UplinkChoice) {
    let path = crate::config_path("hotspot-uplink");
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = std::fs::write(&path, format!("{}\n", c.id())) {
        eprintln!("flatline-home: cannot save {}: {e}", path.display());
    }
}

/// Side of the QR image, at most (whole pixels per module, so it stays sharp).
const QR_PX: usize = 184;

/// The hotspot's join code: black on white with a 4-module quiet zone, as readers expect.
/// Built in memory only; the password never goes to a file or a log.
fn qr_image(ssid: &str, password: &str) -> Option<Image> {
    let (n, dark) = flatline_core::net::qr_modules(&flatline_core::net::wifi_qr_text(ssid, password))?;
    let total = n + 8;
    let scale = (QR_PX / total).max(1);
    let px = total * scale;
    let mut buf = SharedPixelBuffer::<Rgb8Pixel>::new(px as u32, px as u32);
    for (i, p) in buf.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = ((i % px) / scale, (i / px) / scale);
        let on = (4..4 + n).contains(&x) && (4..4 + n).contains(&y) && dark[(y - 4) * n + (x - 4)];
        let v = if on { 0 } else { 255 };
        *p = Rgb8Pixel { r: v, g: v, b: v };
    }
    Some(Image::from_rgb8(buf))
}

/// Read everything the screen shows and put it on the window.
pub fn refresh(worker: &Worker, weak: &Weak<HomeWindow>, full: bool) {
    let weak = weak.clone();
    worker.run(move |b| {
        let hostname = b.hostname();
        let status = b.net_status();
        let networks = if full { Some(b.wifi_networks()) } else { None };
        let ssh = if full { b.ssh_state() } else { String::new() };
        let hotspot = if full { Some(b.hotspot()) } else { None };
        let uplinks = if full { b.uplinks().unwrap_or_else(|e| {
            eprintln!("flatline-home: uplinks: {e}");
            Vec::new()
        }) } else { Vec::new() };
        let _ = weak.upgrade_in_event_loop(move |w| {
            match &status {
                Ok(st) => {
                    w.set_address(status_address(st).into());
                    w.set_wifi_enabled(st.wifi_enabled);
                    if full {
                        w.set_ethernet_lines(lines(&w, &ethernet_details(st)));
                        w.set_device_lines(lines(&w, &device_details(&hostname, st, &ssh)));
                    }
                    match &hotspot {
                        Some(Ok(h)) => {
                            w.set_hotspot_on(h.active);
                            w.set_hotspot_lines(lines(&w, &hotspot_details(h, &uplinks, load_uplink())));
                            match h.password.as_deref().and_then(|pw| qr_image(&h.ssid, pw)) {
                                Some(img) => {
                                    w.set_hotspot_qr(img);
                                    w.set_hotspot_qr_shown(true);
                                }
                                None => w.set_hotspot_qr_shown(false),
                            }
                        }
                        Some(Err(e)) => eprintln!("flatline-home: hotspot: {e}"),
                        None => {}
                    }
                }
                Err(e) => {
                    eprintln!("flatline-home: network status: {e}");
                    w.set_address("".into());
                }
            }
            match networks {
                Some(Ok(nets)) => {
                    let rows: Vec<WifiRow> = nets.iter().map(row).collect();
                    w.set_networks(ModelRc::new(VecModel::from(rows)));
                }
                Some(Err(e)) => {
                    eprintln!("flatline-home: wifi list: {e}");
                    w.set_net_error(w.invoke_say("failed".into(), e.into()));
                }
                None => {}
            }
        });
    });
}

/// The Wi-Fi network wlan0 is on now, for the hotspot warning ("-" when none).
fn status_ssid(w: &HomeWindow) -> String {
    let nets = w.get_networks();
    (0..slint::Model::row_count(&nets))
        .filter_map(|i| slint::Model::row_data(&nets, i))
        .find(|n| n.active)
        .map(|n| n.ssid.to_string())
        .unwrap_or_else(|| "-".into())
}

fn busy(weak: &Weak<HomeWindow>, key: &'static str, arg: String) {
    let _ = weak.upgrade_in_event_loop(move |w| {
        w.set_net_error("".into());
        w.set_net_busy(if key.is_empty() { SharedString::new() } else { w.invoke_say(key.into(), arg.into()) });
    });
}

fn fail(weak: &Weak<HomeWindow>, e: String) {
    eprintln!("flatline-home: network: {e}");
    let _ = weak.upgrade_in_event_loop(move |w| {
        w.set_net_busy("".into());
        w.set_net_error(w.invoke_say("failed".into(), e.into()));
    });
}

/// Wire the Network screen's callbacks. Returns the timer that keeps it fresh (keep it alive).
pub fn wire(window: &HomeWindow, worker: &Worker) -> Rc<Timer> {
    let worker = worker.clone();
    let weak = window.as_weak();

    // Status bar address at start, then slowly; faster with the Network screen open.
    refresh(&worker, &weak, false);
    let timer = Rc::new(Timer::default());
    {
        let (worker, weak) = (worker.clone(), weak.clone());
        timer.start(TimerMode::Repeated, Duration::from_secs(5), move || {
            if let Some(w) = weak.upgrade() {
                let on_network = w.get_screen() == "network";
                // On Home only every 30 s: tick counts 5 s steps.
                thread_local!(static TICK: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });
                let tick = TICK.with(|t| {
                    t.set(t.get().wrapping_add(1));
                    t.get()
                });
                // While a connect runs, a refresh would only queue up behind it.
                if w.get_net_busy().is_empty() && (on_network || tick.is_multiple_of(6)) {
                    refresh(&worker, &weak, on_network);
                }
            }
        });
    }

    {
        let (worker, weak) = (worker.clone(), weak.clone());
        crate::on_screen(move |name| {
            if name == "network" {
                if let Some(w) = weak.upgrade() {
                    w.set_net_error("".into());
                }
                let weak2 = weak.clone();
                // Fresh scan on entry; the list fills in as results arrive.
                worker.run(move |b| {
                    busy(&weak2, "scanning", String::new());
                    let _ = b.wifi_scan();
                });
                refresh(&worker, &weak, true);
                let weak3 = weak.clone();
                worker.run(move |_| {
                    std::thread::sleep(Duration::from_secs(3));
                    busy(&weak3, "", String::new());
                });
                refresh(&worker, &weak, true);
            }
        });
    }

    window.on_net_tab_changed(|_| {});
    // Hotspot: turning it on takes wlan0 off the Wi-Fi network, so it asks first (Cancel focused).
    {
        let (worker, weak) = (worker.clone(), weak.clone());
        window.on_net_hotspot_toggle(move || {
            let Some(w) = weak.upgrade() else { return };
            if w.get_hotspot_on() {
                let weak2 = weak.clone();
                worker.run(move |b| {
                    busy(&weak2, "hotspot-stopping", String::new());
                    match b.set_hotspot(false) {
                        // NetworkManager goes back to the saved network on its own
                        Ok(()) => busy(&weak2, "", String::new()),
                        Err(e) => fail(&weak2, e),
                    }
                });
                refresh(&worker, &weak, true);
                return;
            }
            let network = status_ssid(&w);
            let items = vec![
                MenuItem { id: "hotspot-on".into(), label: w.invoke_say("Turn on".into(), "".into()), danger: true },
                MenuItem { id: "cancel".into(), label: w.invoke_say("Cancel".into(), "".into()), danger: false },
            ];
            w.set_choice_heading(w.invoke_say("hotspot-confirm".into(), "".into()));
            w.set_choice_detail(w.invoke_say("hotspot-confirm-detail".into(), network.into()));
            w.set_choice_items(ModelRc::new(VecModel::from(items)));
            w.set_choice_current(1);
            crate::choice_owner("network");
            w.invoke_open_overlay("choice".into());
        });
    }
    {
        let (worker, weak) = (worker.clone(), weak.clone());
        crate::on_choice("network", move |choice| {
            if choice != "hotspot-on" {
                return;
            }
            let weak2 = weak.clone();
            eprintln!("flatline-home: hotspot on");
            worker.run(move |b| {
                busy(&weak2, "hotspot-starting", String::new());
                match b.set_hotspot(true) {
                    Ok(()) => match load_uplink() {
                        UplinkChoice::Auto => busy(&weak2, "", String::new()),
                        // the access point is up either way; a missing cable is only said
                        c => match b.set_uplink(c) {
                            Ok(_) => busy(&weak2, "", String::new()),
                            Err(e) => fail(&weak2, e),
                        },
                    },
                    Err(e) => fail(&weak2, e),
                }
            });
            refresh(&worker, &weak, true);
        });
    }
    // X on the Hotspot tab: where the devices' internet comes from (the Wi-Fi radio is the AP).
    {
        let (worker, weak) = (worker.clone(), weak.clone());
        window.on_net_hotspot_uplink(move || {
            let weak2 = weak.clone();
            worker.run(move |b| {
                let uplinks = b.uplinks().unwrap_or_default();
                let _ = weak2.upgrade_in_event_loop(move |w| {
                    let say = |k: &str, a: String| w.invoke_say(k.into(), a.into());
                    let saved = load_uplink();
                    let items: Vec<MenuItem> = UplinkChoice::ALL
                        .iter()
                        .map(|&c| {
                            let found: Vec<String> = uplinks.iter().filter(|u| c != UplinkChoice::Auto && c.matches(u)).map(|u| format!("{} {}", u.iface, say(&u.state, String::new()))).collect();
                            let mut label = say(uplink_label(c), String::new()).to_string();
                            if c != UplinkChoice::Auto {
                                label = format!("{label} · {}", if found.is_empty() { say("not plugged in", String::new()).to_string() } else { found.join(", ") });
                            }
                            if c == saved {
                                label = format!("{label}  ✓");
                            }
                            MenuItem { id: c.id().into(), label: label.into(), danger: false }
                        })
                        .collect();
                    w.set_choice_heading(say("hotspot-uplink-heading", String::new()));
                    w.set_choice_detail(say("hotspot-uplink-detail", String::new()));
                    w.set_choice_items(ModelRc::new(VecModel::from(items)));
                    w.set_choice_current(UplinkChoice::ALL.iter().position(|&c| c == saved).unwrap_or(0) as i32);
                    crate::choice_owner("hotspot-uplink");
                    w.invoke_open_overlay("choice".into());
                });
            });
        });
    }
    {
        let (worker, weak) = (worker.clone(), weak.clone());
        crate::on_choice("hotspot-uplink", move |choice| {
            let Some(c) = UplinkChoice::from_id(choice) else { return };
            let weak2 = weak.clone();
            eprintln!("flatline-home: hotspot internet from {}", c.id());
            worker.run(move |b| {
                busy(&weak2, "hotspot-uplink-busy", String::new());
                // saved only once it worked, so the hotspot does not keep asking for a missing cable
                match b.set_uplink(c) {
                    Ok(_) => {
                        save_uplink(c);
                        busy(&weak2, "", String::new());
                    }
                    Err(e) => fail(&weak2, e),
                }
            });
            refresh(&worker, &weak, true);
        });
    }
    {
        let (worker, weak) = (worker.clone(), weak.clone());
        window.on_net_hotspot_new_password(move || {
            let weak2 = weak.clone();
            worker.run(move |b| {
                busy(&weak2, "hotspot-new-pw", String::new());
                match b.new_hotspot_password() {
                    Ok(()) => busy(&weak2, "", String::new()),
                    Err(e) => fail(&weak2, e),
                }
            });
            refresh(&worker, &weak, true);
        });
    }

    {
        let (worker, weak) = (worker.clone(), weak.clone());
        window.on_net_scan(move || {
            let weak2 = weak.clone();
            worker.run(move |b| {
                busy(&weak2, "scanning", String::new());
                if let Err(e) = b.wifi_scan() {
                    // NM refuses scans that come too close together; the list is still fine.
                    eprintln!("flatline-home: scan: {e}");
                }
                std::thread::sleep(Duration::from_secs(3));
                busy(&weak2, "", String::new());
            });
            refresh(&worker, &weak, true);
        });
    }

    {
        let (worker, weak) = (worker.clone(), weak.clone());
        window.on_net_toggle_wifi(move || {
            let Some(w) = weak.upgrade() else { return };
            let on = !w.get_wifi_enabled();
            let weak2 = weak.clone();
            worker.run(move |b| {
                busy(&weak2, if on { "turning-on" } else { "turning-off" }, String::new());
                match b.set_wifi_enabled(on) {
                    Ok(()) => {
                        if on {
                            // The radio needs a moment before it can scan.
                            std::thread::sleep(Duration::from_secs(3));
                            let _ = b.wifi_scan();
                            std::thread::sleep(Duration::from_secs(2));
                        }
                        busy(&weak2, "", String::new());
                    }
                    Err(e) => fail(&weak2, e),
                }
            });
            refresh(&worker, &weak, true);
        });
    }

    {
        let (worker, weak) = (worker.clone(), weak.clone());
        window.on_net_details(move |net| {
            let ssid = net.ssid.to_string();
            let weak2 = weak.clone();
            worker.run(move |b| match b.wifi_details(&ssid) {
                Ok(d) => {
                    let _ = weak2.upgrade_in_event_loop(move |w| {
                        w.set_details_heading(ssid.into());
                        w.set_details_lines(lines(&w, &d));
                        w.invoke_open_overlay("details".into());
                    });
                }
                Err(e) => fail(&weak2, e),
            });
        });
    }

    {
        let (worker, weak) = (worker.clone(), weak.clone());
        window.on_net_forget(move |ssid| {
            let ssid = ssid.to_string();
            let weak2 = weak.clone();
            eprintln!("flatline-home: forget {ssid:?}");
            worker.run(move |b| match b.wifi_forget(&ssid) {
                Ok(n) => {
                    eprintln!("flatline-home: forgot {n} saved connection(s) for {ssid:?}");
                    busy(&weak2, "", String::new());
                }
                Err(e) => fail(&weak2, e),
            });
            refresh(&worker, &weak, true);
        });
    }

    // Connect: a saved or open network goes straight away; otherwise ask for the password first.
    let connect = {
        let (worker, weak) = (worker.clone(), weak.clone());
        move |ssid: String, password: Option<String>, hidden: bool| {
            let weak2 = weak.clone();
            eprintln!("flatline-home: connect {ssid:?} (password given: {}, hidden: {hidden})", password.is_some());
            worker.run(move |b| {
                busy(&weak2, "connecting-to", ssid.clone());
                let result = b.wifi_connect(&ssid, password.as_deref(), hidden);
                busy(&weak2, "", String::new());
                match result {
                    Ok(()) => eprintln!("flatline-home: connected to {ssid:?}"),
                    Err(ConnectError::NeedsPassword) => {
                        let wrong = password.is_some();
                        let _ = weak2.upgrade_in_event_loop(move |w| {
                            w.set_password_error(if wrong { w.invoke_say("wrong-password".into(), "".into()) } else { "".into() });
                            w.invoke_ask_password(ssid.into(), hidden);
                        });
                    }
                    Err(ConnectError::Other(e)) => fail(&weak2, e),
                }
            });
            refresh(&worker, &weak, true);
        }
    };

    {
        let connect = connect.clone();
        let weak = weak.clone();
        window.on_net_connect(move |net| {
            if net.active {
                return;
            }
            let needs_pw = net.security != "Open" && !net.saved;
            if needs_pw {
                if let Some(w) = weak.upgrade() {
                    w.set_password_error("".into());
                    w.invoke_ask_password(net.ssid, false);
                }
            } else {
                connect(net.ssid.to_string(), None, false);
            }
        });
    }

    window.on_net_submit(move |ssid, password, hidden| {
        let pw = if password.is_empty() { None } else { Some(password.to_string()) };
        connect(ssid.to_string(), pw, hidden);
    });

    timer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_address_prefers_ethernet_then_wifi() {
        let mut st = NetStatus { wifi_ssid: Some("casa".into()), wifi_ip4: Some("192.168.1.42/24".into()), ..Default::default() };
        assert_eq!(status_address(&st), "casa 192.168.1.42");
        st.ethernet_ip4 = Some("10.0.0.5/8".into());
        assert_eq!(status_address(&st), "ETH 10.0.0.5");
        assert_eq!(status_address(&NetStatus::default()), "");
    }
}

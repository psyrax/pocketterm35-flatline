//! The Bluetooth app (ui/tool.slint, app "bluetooth"): BlueZ over D-Bus as the user, through
//! flatline_core::bt. Y searches for 30 s (the adapter is pairable only then), X turns the adapter
//! on or off, A acts on a device. Pairing prompts from flatline's agent show up as a yes/no menu
//! (numeric comparison) or a report with the code to type (keyboards). Spec: vault
//! Flatline/SPEC-bluetooth.md.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use flatline_core::bt::{self, Adapter, Bluetooth, Device, Kind, Prompt};
use slint::{ComponentHandle, SharedString, Timer, TimerMode};

use crate::tool::{self, row, say, say_arg, status, Tool};
use crate::{HomeWindow, ReportLine};

const SCAN_SECS: u64 = 30;

struct Bt {
    mock: bool,
    backend: RefCell<Option<Arc<dyn Bluetooth>>>,
    adapter: RefCell<Adapter>,
    list: RefCell<Vec<Device>>,
    /// A pair, connect, forget... in flight.
    busy: Arc<AtomicBool>,
    refreshing: Arc<AtomicBool>,
    connecting: Arc<AtomicBool>,
    scan_until: Cell<Option<Instant>>,
    /// The agent prompt on screen now, to notice when it changes or ends.
    shown: RefCell<Option<Prompt>>,
    timer: RefCell<Option<Timer>>,
    ticks: Cell<u32>,
}

thread_local! {
    static THIS: RefCell<Option<Rc<Bt>>> = const { RefCell::new(None) };
}

fn with_me(f: impl FnOnce(&Rc<Bt>)) {
    if let Some(s) = THIS.with(|t| t.borrow().clone()) {
        f(&s);
    }
}

fn kind_key(k: Kind) -> &'static str {
    match k {
        Kind::Keyboard => "bt-keyboard",
        Kind::Mouse => "bt-mouse",
        Kind::Gamepad => "bt-gamepad",
        Kind::Audio => "bt-audio",
        Kind::Phone => "bt-phone",
        Kind::Computer => "bt-computer",
        Kind::Other => "bt-device",
    }
}

fn title(d: &Device) -> String {
    if d.has_name() {
        d.name.clone()
    } else {
        d.address.clone()
    }
}

/// "318574" -> "318 574": easier to compare at a glance.
fn spaced(code: &str) -> String {
    if code.len() == 6 {
        format!("{} {}", &code[..3], &code[3..])
    } else {
        code.to_owned()
    }
}

pub fn wire(window: &HomeWindow, mock: bool) {
    let s = Rc::new(Bt {
        mock,
        backend: RefCell::new(None),
        adapter: RefCell::new(Adapter::default()),
        list: RefCell::new(Vec::new()),
        busy: Arc::new(AtomicBool::new(false)),
        refreshing: Arc::new(AtomicBool::new(false)),
        connecting: Arc::new(AtomicBool::new(false)),
        scan_until: Cell::new(None),
        shown: RefCell::new(None),
        timer: RefCell::new(None),
        ticks: Cell::new(0),
    });
    THIS.with(|t| *t.borrow_mut() = Some(s.clone()));
    tool::register("bluetooth", s.clone());
    let weak = window.as_weak();
    crate::on_screen(move |name| {
        let Some(w) = weak.upgrade() else { return };
        if name != "bluetooth" {
            // leaving: no timer, and no discovery (nor pairable adapter) left behind
            if s.timer.borrow_mut().take().is_some() {
                s.stop_scan();
            }
            return;
        }
        tool::enter(&w, say(&w, "pair keyboards, mice, gamepads"));
        s.shown.borrow_mut().take();
        s.start(&w);
    });
}

impl Bt {
    fn start(self: &Rc<Self>, w: &HomeWindow) {
        if self.backend.borrow().is_none() {
            if self.mock {
                *self.backend.borrow_mut() = Some(Arc::new(bt::Mock::default()));
            } else if !self.connecting.swap(true, Ordering::SeqCst) {
                // registering the agent talks to the bus: off the UI thread
                status(w, say(w, "bt-starting"), false);
                let (weak, connecting) = (w.as_weak(), self.connecting.clone());
                std::thread::spawn(move || {
                    let r = bt::bluez::BlueZ::connect().map(|b| Arc::new(b) as Arc<dyn Bluetooth>);
                    let _ = weak.upgrade_in_event_loop(move |w| {
                        connecting.store(false, Ordering::SeqCst);
                        with_me(|s| match r {
                            Ok(b) => {
                                *s.backend.borrow_mut() = Some(b);
                                status(&w, "", false);
                                s.refresh(&w, None);
                            }
                            Err(e) => {
                                if w.get_screen() == "bluetooth" {
                                    status(&w, e, true);
                                }
                            }
                        });
                    });
                });
            }
        }
        self.refresh(w, None);
        let weak = w.as_weak();
        let timer = Timer::default();
        timer.start(TimerMode::Repeated, Duration::from_millis(250), move || {
            if let Some(w) = weak.upgrade() {
                with_me(|s| s.tick(&w));
            }
        });
        *self.timer.borrow_mut() = Some(timer);
    }

    fn backend(&self) -> Option<Arc<dyn Bluetooth>> {
        self.backend.borrow().clone()
    }

    fn tick(self: &Rc<Self>, w: &HomeWindow) {
        if w.get_screen() != "bluetooth" {
            return;
        }
        self.check_prompt(w);
        if let Some(until) = self.scan_until.get() {
            if Instant::now() >= until {
                self.stop_scan();
                status(w, say(w, "bt-scan-done"), false);
            }
        }
        let n = self.ticks.get().wrapping_add(1);
        self.ticks.set(n);
        if n.is_multiple_of(4) {
            self.refresh(w, None);
        }
    }

    fn refresh(&self, w: &HomeWindow, done: Option<(SharedString, bool)>) {
        let Some(b) = self.backend() else { return };
        if self.refreshing.swap(true, Ordering::SeqCst) {
            return;
        }
        let (weak, refreshing) = (w.as_weak(), self.refreshing.clone());
        std::thread::spawn(move || {
            let r = b.adapter().and_then(|a| b.devices().map(|d| (a, d)));
            let _ = weak.upgrade_in_event_loop(move |w| {
                refreshing.store(false, Ordering::SeqCst);
                if w.get_screen() == "bluetooth" {
                    with_me(|s| s.show(&w, r, done));
                }
            });
        });
    }

    fn show(&self, w: &HomeWindow, r: Result<(Adapter, Vec<Device>), String>, done: Option<(SharedString, bool)>) {
        let (adapter, list) = match r {
            Ok(x) => x,
            Err(e) => {
                status(w, e, true);
                return;
            }
        };
        let rows = list
            .iter()
            .map(|d| {
                let mut detail = vec![say(w, kind_key(d.kind)).to_string()];
                if d.connected {
                    detail.push(say(w, "bt-connected").into());
                } else if d.paired {
                    detail.push(say(w, "bt-paired").into());
                } else if let Some(rssi) = d.rssi {
                    detail.push(format!("{rssi} dBm"));
                }
                if let Some(b) = d.battery {
                    detail.push(format!("{b}%"));
                }
                let tone = if d.connected { "ok" } else { "" };
                row(title(d), detail.join(" · "), "item", tone)
            })
            .collect();
        let subtitle = if !adapter.powered {
            say(w, "bt-off")
        } else if let Some(until) = self.scan_until.get() {
            say_arg(w, "bt-searching", until.saturating_duration_since(Instant::now()).as_secs().to_string())
        } else {
            say_arg(w, "bt-on", &adapter.name)
        };
        w.set_tool_subtitle(subtitle);
        tool::set_rows(w, rows);
        *self.adapter.borrow_mut() = adapter;
        *self.list.borrow_mut() = list;
        if let Some((text, error)) = done {
            status(w, text, error);
        }
    }

    /// Show a new agent prompt, or take down one that ended.
    fn check_prompt(&self, w: &HomeWindow) {
        let Some(b) = self.backend() else { return };
        let agent = b.agent();
        let now = agent.prompt();
        let shown = self.shown.borrow().clone();
        if now == shown {
            // the user closed the question with B: that is a no
            if matches!(now, Some(Prompt::Confirm { .. })) && w.get_tool_mode() == "list" {
                agent.answer(false);
            }
            return;
        }
        *self.shown.borrow_mut() = now.clone();
        match now {
            Some(Prompt::Confirm { device, passkey }) => {
                tool::menu(w, say_arg(w, "bt-confirm", format!("{device}: {}", spaced(&passkey))), &[("bt-no", say(w, "bt-no")), ("bt-yes", say(w, "bt-yes"))]);
            }
            Some(Prompt::Display { device, code }) => {
                tool::report(w, say_arg(w, "bt-type", &device), "ok", spaced(&code), Vec::new(), say(w, "bt-type-help"), true);
            }
            None => {
                if shown.is_some() && w.get_tool_mode() != "list" {
                    w.set_tool_mode("list".into());
                }
            }
        }
    }

    fn stop_scan(&self) {
        if self.scan_until.take().is_none() {
            return;
        }
        if let Some(b) = self.backend() {
            std::thread::spawn(move || {
                if let Err(e) = b.discover(false) {
                    eprintln!("flatline-home: bluetooth: stopping the search: {e}");
                }
            });
        }
    }

    /// Run a blocking BlueZ call off the UI thread, then refresh with its outcome.
    fn run(&self, w: &HomeWindow, doing: SharedString, done: SharedString, f: impl FnOnce(&dyn Bluetooth) -> Result<(), String> + Send + 'static) {
        let Some(b) = self.backend() else { return };
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        w.set_tool_busy(true);
        status(w, doing, false);
        let (weak, busy) = (w.as_weak(), self.busy.clone());
        std::thread::spawn(move || {
            let r = f(b.as_ref());
            let _ = weak.upgrade_in_event_loop(move |w| {
                busy.store(false, Ordering::SeqCst);
                w.set_tool_busy(false);
                if w.get_screen() != "bluetooth" {
                    return;
                }
                let outcome = match r {
                    Ok(()) => (done, false),
                    Err(e) => (bt::short_error(&e).into(), true),
                };
                with_me(|s| s.refresh(&w, Some(outcome)));
            });
        });
    }

    fn details(&self, w: &HomeWindow, d: &Device) {
        let line = |k: &str, v: String| ReportLine { key: say(w, k), value: v.into(), bad: false };
        let yes_no = |b: bool| say(w, if b { "yes" } else { "no" }).to_string();
        let mut lines = vec![line("Address", d.address.clone()), line("Type", say(w, kind_key(d.kind)).into()), line("bt-paired-q", yes_no(d.paired)), line("bt-trusted-q", yes_no(d.trusted))];
        if let Some(r) = d.rssi {
            lines.push(line("Signal", format!("{r} dBm")));
        }
        if let Some(b) = d.battery {
            lines.push(line("Battery", format!("{b}%")));
        }
        let (kind, verdict) = if d.connected { ("ok", say(w, "bt-connected")) } else { ("none", say(w, if d.paired { "bt-paired" } else { "bt-not-paired" })) };
        let note = if d.kind == Kind::Audio { say(w, "bt-no-audio") } else { SharedString::new() };
        tool::report(w, title(d), kind, verdict, lines, note, true);
    }
}

impl Tool for Bt {
    fn open_menu(&self, w: &HomeWindow, i: usize) {
        let Some(d) = self.list.borrow().get(i).cloned() else { return };
        let mut items: Vec<(&str, SharedString)> = Vec::new();
        if d.paired {
            if d.connected {
                items.push(("disconnect", say(w, "Disconnect")));
            } else {
                items.push(("connect", say(w, "Connect")));
            }
            items.push(("forget", say(w, "Forget")));
        } else {
            items.push(("pair", say(w, "Pair")));
        }
        items.push(("details", say(w, "Details")));
        items.push(("cancel", say(w, "Cancel")));
        tool::menu(w, title(&d), &items);
    }

    fn action(&self, w: &HomeWindow, id: &str, i: usize) {
        match id {
            "bt-yes" | "bt-no" => {
                if let Some(b) = self.backend() {
                    b.agent().answer(id == "bt-yes");
                }
                return;
            }
            "power-off!" => {
                self.stop_scan();
                self.run(w, say(w, "bt-turning-off"), say(w, "bt-off"), |b| b.set_powered(false));
                return;
            }
            _ => {}
        }
        let Some(d) = self.list.borrow().get(i).cloned() else { return };
        let name = title(&d);
        let path = d.path.clone();
        match id {
            "details" => self.details(w, &d),
            "pair" => self.run(w, say_arg(w, "bt-pairing", &name), say_arg(w, "bt-paired-ok", &name), move |b| b.pair(&path)),
            "connect" => self.run(w, say_arg(w, "bt-connecting", &name), say_arg(w, "bt-connected-ok", &name), move |b| b.connect(&path)),
            "disconnect" => self.run(w, say_arg(w, "bt-disconnecting", &name), say_arg(w, "bt-disconnected-ok", &name), move |b| b.disconnect(&path)),
            "forget" => tool::menu(w, say_arg(w, "bt-confirm-forget", &name), &[("cancel", say(w, "Cancel")), ("forget!", say(w, "Forget"))]),
            "forget!" => self.run(w, say_arg(w, "bt-forgetting", &name), say_arg(w, "bt-forgot", &name), move |b| b.forget(&path)),
            _ => {}
        }
    }

    fn extra_key(&self, w: &HomeWindow, key: &str, _row: usize) {
        if self.busy.load(Ordering::SeqCst) {
            return;
        }
        let Some(b) = self.backend() else { return };
        let powered = self.adapter.borrow().powered;
        match key {
            "y" if self.scan_until.get().is_some() => {
                self.stop_scan();
                status(w, say(w, "bt-scan-done"), false);
            }
            "y" if !powered => status(w, say(w, "bt-off-first"), true),
            "y" => {
                self.scan_until.set(Some(Instant::now() + Duration::from_secs(SCAN_SECS)));
                status(w, say(w, "bt-scan-started"), false);
                let weak = w.as_weak();
                std::thread::spawn(move || {
                    if let Err(e) = b.discover(true) {
                        let _ = weak.upgrade_in_event_loop(move |w| {
                            with_me(|s| s.scan_until.set(None));
                            status(&w, bt::short_error(&e), true);
                        });
                    }
                });
            }
            // X: power. Turning it off drops connected controllers: ask first then.
            _ if powered => {
                if self.list.borrow().iter().any(|d| d.connected) {
                    tool::menu(w, say(w, "bt-confirm-off"), &[("cancel", say(w, "Cancel")), ("power-off!", say(w, "bt-turn-off"))]);
                } else {
                    self.action(w, "power-off!", 0);
                }
            }
            _ => self.run(w, say(w, "bt-turning-on"), say(w, "bt-on-ok"), |b| b.set_powered(true)),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn codes_are_split_for_reading() {
        assert_eq!(super::spaced("318574"), "318 574");
        assert_eq!(super::spaced("0000"), "0000");
    }
}

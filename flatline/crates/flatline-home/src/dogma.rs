//! The Mini-Dogma app: a client of a Dogma radio scanner, over the LAN or the tailnet, or of this
//! device's own radio (an optional RTL-SDR; see dogma_radio.rs).
//! Specs: vault Flatline/SPEC-dogma.md and SPEC-mini-dogma.md (agreed with the deck's owner).
//! Receive-only.
//!
//! The deck caps live streams at 2 and listeners at 2 for everyone, so this app holds a stream
//! only on the Status and Dial tabs and a listener only while the user listens; both are let go
//! when the screen is left.

use std::cell::{Cell, RefCell};
use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use flatline_core::dogma::{self, ApiError, Deck, Plan, Route, RouteKind, Source, StepBatch};
use serde_json::{Value, json};
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};

use crate::dogma_radio::LocalRadio;
use crate::{DetailLine, DogmaRow, HomeWindow, MenuItem};

/// --mock: is the fake SDR plugged in? (The self-test unplugs it.)
pub static MOCK_SDR: AtomicBool = AtomicBool::new(true);

const TABS: [&str; 4] = ["Status", "Dial", "Contacts", "Bulletins"];
/// Rows that fit the list area at once (30 px each, fewer when they are two-line).
const VISIBLE: i32 = 11;

/// While listening: the stop flag of the copy thread and the aplay it feeds.
type Listening = (Arc<AtomicBool>, Arc<Mutex<Option<Child>>>);

struct Dogma {
    mock: bool,
    /// FLATLINE_DOGMA_SYNTHETIC=1: the own radio runs on synthetic signals, no SDR needed.
    synthetic: bool,
    deck: Arc<dyn Deck>,
    source: Cell<Source>,
    /// The own radio while the app is open in local mode.
    radio: Arc<Mutex<Option<LocalRadio>>>,
    route: RefCell<Option<Route>>,
    token: RefCell<Option<String>>,
    tab: Cell<usize>,
    current: Cell<i32>,
    /// First shown row of the Status tab, which has no cursor (up/down scroll it).
    scroll: Cell<i32>,
    scanner: RefCell<Value>,
    equipment: RefCell<String>,
    /// Contacts or bulletins of the open list tab: (id, raw row).
    list: RefCell<Vec<(i64, Value)>>,
    /// Bumped to make every running stream thread stop.
    generation: Arc<AtomicU64>,
    audio: RefCell<Option<Listening>>,
    batch: RefCell<StepBatch>,
    typed: RefCell<Option<String>>,
    timer: RefCell<Option<Timer>>,
    shown: Cell<bool>,
}

thread_local! {
    static THIS: RefCell<Option<Rc<Dogma>>> = const { RefCell::new(None) };
}

fn with_me(f: impl FnOnce(&Rc<Dogma>)) {
    if let Some(d) = THIS.with(|t| t.borrow().clone()) {
        f(&d);
    }
}

fn tr(w: &HomeWindow, key: &str) -> SharedString {
    w.invoke_say(key.into(), "".into())
}

fn row(label: impl Into<SharedString>, value: impl Into<SharedString>, kind: &str, tone: &str) -> DogmaRow {
    DogmaRow { label: label.into(), value: value.into(), kind: kind.into(), tone: tone.into() }
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

/// Run `f` on the UI thread with the app, if the window still exists.
fn ui(weak: &Weak<HomeWindow>, f: impl FnOnce(&HomeWindow, &Rc<Dogma>) + Send + 'static) {
    let _ = weak.upgrade_in_event_loop(move |w| with_me(|d| f(&w, d)));
}

impl Dogma {
    fn message(&self, w: &HomeWindow, text: impl Into<SharedString>, error: bool) {
        w.set_dogma_message(text.into());
        w.set_dogma_message_error(error);
    }

    fn route_label(&self, w: &HomeWindow) {
        let label = match &*self.route.borrow() {
            Some(r) if r.kind == RouteKind::Local => tr(w, "OWN RADIO").to_string(),
            Some(r) => r.kind.label().to_owned(),
            None => tr(w, "OUT OF NETWORK").to_string(),
        };
        w.set_dogma_route(label.into());
    }

    fn open(self: &Rc<Self>, w: &HomeWindow) {
        self.shown.set(true);
        self.source.set(dogma::load_source());
        // also under --mock: the self-test goes through "connect control" (its config is a temp dir)
        *self.token.borrow_mut() = dogma::load_token();
        w.set_dogma_tabs(model(TABS.iter().map(|t| tr(w, t)).collect()));
        w.set_dogma_tab(self.tab.get() as i32);
        w.set_dogma_route(tr(w, "CONNECTING"));
        w.set_dogma_live("".into());
        self.message(w, "", false);
        self.render(w);
        self.elect(w);
        let weak = w.as_weak();
        let timer = Timer::default();
        timer.start(TimerMode::Repeated, Duration::from_millis(100), move || {
            if let Some(w) = weak.upgrade() {
                with_me(|d| d.tick(&w));
            }
        });
        *self.timer.borrow_mut() = Some(timer);
    }

    /// Leaving the screen: no stream, no listener, no timer.
    fn close(&self) {
        if !self.shown.replace(false) {
            return;
        }
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.stop_audio();
        self.timer.borrow_mut().take();
        self.typed.borrow_mut().take();
        self.stop_radio();
    }

    /// Let the own radio go, in a thread: the scanner may take seconds to close the SDR.
    fn stop_radio(&self) {
        if let Some(radio) = self.radio.lock().unwrap().take() {
            std::thread::spawn(move || radio.stop());
        }
    }

    fn sdr(&self) -> bool {
        if self.mock {
            MOCK_SDR.load(Ordering::SeqCst)
        } else {
            self.synthetic || dogma::sdr_present(std::path::Path::new("/sys/bus/usb/devices"))
        }
    }

    fn installed(&self) -> bool {
        self.mock || dogma::radio_installed(std::path::Path::new(dogma::RADIO_BIN_DIR))
    }

    /// The route was chosen: the token goes with it (the own radio's never mixes with the deck's).
    fn set_route(&self, w: &HomeWindow, route: Option<Route>) {
        let local = route.as_ref().is_some_and(|r| r.kind == RouteKind::Local);
        *self.token.borrow_mut() = match (local, self.mock) {
            (true, true) => Some(dogma::MOCK_TOKEN.to_owned()),
            (true, false) => dogma::load_local_token(),
            (false, _) => dogma::load_token(),
        };
        *self.route.borrow_mut() = route.clone();
        self.route_label(w);
        match route {
            Some(r) => {
                eprintln!("flatline-home: dogma: route {} {}", r.kind.label(), r.base);
                self.message(w, "", false);
                self.tab_started(w);
            }
            None => self.message(w, tr(w, "dogma-out-of-network"), true),
        }
        self.render(w);
    }

    fn is_local(&self) -> bool {
        self.route.borrow().as_ref().is_some_and(|r| r.kind == RouteKind::Local)
    }

    /// Pick the source: the own radio (started here, up to 20 s), or LAN or tailnet (in a
    /// thread: up to 2.5 s); then start what the tab needs.
    fn elect(&self, w: &HomeWindow) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        w.set_dogma_route(tr(w, "CONNECTING"));
        w.set_dogma_live("".into());
        self.route.borrow_mut().take();
        let weak = w.as_weak();
        match dogma::plan(self.source.get(), self.sdr(), self.installed()) {
            Plan::NoRadio | Plan::NoProgram => {
                self.stop_radio();
                let no_radio = dogma::plan(self.source.get(), self.sdr(), self.installed()) == Plan::NoRadio;
                w.set_dogma_route(tr(w, if no_radio { "NO RADIO" } else { "NO PROGRAM" }));
                self.message(w, tr(w, if no_radio { "dogma-no-radio" } else { "dogma-no-program" }), true);
                self.render(w);
            }
            Plan::Local => {
                w.set_dogma_route(tr(w, "STARTING THE RADIO"));
                let route = Route { kind: RouteKind::Local, base: dogma::LOCAL_BASE.into() };
                if self.mock {
                    return self.set_route(w, Some(Route { kind: RouteKind::Local, base: "http://mock-radio:8737".into() }));
                }
                let (radio, synthetic) = (self.radio.clone(), self.synthetic);
                std::thread::spawn(move || {
                    let result = {
                        let mut held = radio.lock().unwrap();
                        if held.as_mut().is_some_and(|r| !r.alive()) {
                            if let Some(dead) = held.take() {
                                dead.stop();
                            }
                        }
                        if held.is_none() {
                            LocalRadio::start(synthetic).map(|r| *held = Some(r))
                        } else {
                            Ok(())
                        }
                    };
                    ui(&weak, move |w, d| {
                        if !d.shown.get() {
                            // the app was left while the radio started
                            d.stop_radio();
                            return;
                        }
                        match result {
                            Ok(()) => d.set_route(w, Some(route)),
                            Err(e) => {
                                eprintln!("flatline-home: dogma radio: {e}");
                                w.set_dogma_route(tr(w, "NO RADIO"));
                                d.message(w, e, true);
                            }
                        }
                    });
                });
            }
            Plan::Network => {
                self.stop_radio();
                let deck = self.deck.clone();
                std::thread::spawn(move || {
                    let route = deck.elect();
                    ui(&weak, move |w, d| d.set_route(w, route));
                });
            }
        }
    }

    /// X on Status: where Mini-Dogma listens from.
    fn source_menu(&self, w: &HomeWindow) {
        let now = self.source.get();
        let items: Vec<MenuItem> = Source::ALL
            .iter()
            .map(|s| MenuItem { id: s.id().into(), label: format!("{}{}", if *s == now { "● " } else { "" }, tr(w, s.label())).into(), danger: false })
            .chain([MenuItem { id: "cancel".into(), label: tr(w, "Cancel"), danger: false }])
            .collect();
        w.set_choice_heading(tr(w, "Listen from"));
        w.set_choice_detail(tr(w, "dogma-source-detail"));
        w.set_choice_items(model(items));
        w.set_choice_current(Source::ALL.iter().position(|s| *s == now).unwrap_or(0) as i32);
        crate::choice_owner("dogma-source");
        w.invoke_open_overlay("choice".into());
    }

    fn source_picked(&self, w: &HomeWindow, id: &str) {
        let Some(source) = Source::from_id(id) else { return };
        if let Err(e) = dogma::save_source(source) {
            self.message(w, e, true);
        }
        if source != self.source.replace(source) {
            self.stop_audio();
            self.elect(w);
        }
    }

    /// What a tab needs when it is shown: the live stream (Status, Dial) or its list.
    fn tab_started(&self, w: &HomeWindow) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        w.set_dogma_live("".into());
        if self.route.borrow().is_none() {
            return;
        }
        match self.tab.get() {
            0 | 1 => {
                self.fetch_equipment(w);
                self.start_stream(w);
            }
            tab => self.fetch_list(w, tab),
        }
    }

    fn start_stream(&self, w: &HomeWindow) {
        let Some(route) = self.route.borrow().clone() else { return };
        let gen = self.generation.load(Ordering::SeqCst);
        let (deck, token, weak, generation) = (self.deck.clone(), self.token.borrow().clone(), w.as_weak(), self.generation.clone());
        w.set_dogma_live(tr(w, "CONNECTING"));
        std::thread::spawn(move || {
            let alive = || generation.load(Ordering::SeqCst) == gen;
            let mut wait = 2;
            while alive() {
                let mut first = true;
                let result = deck.stream(&route, token.as_deref(), &mut |v| {
                    if !alive() {
                        return false;
                    }
                    let fresh = std::mem::take(&mut first);
                    ui(&weak, move |w, d| {
                        if fresh {
                            w.set_dogma_live(tr(w, "LIVE"));
                        }
                        d.on_scanner(w, v);
                    });
                    true
                });
                if !alive() {
                    return;
                }
                match result {
                    Ok(()) => return,
                    // 2 streams in use (the iOS app?): read now and then instead, never in a loop
                    Err(ApiError::Busy(m)) => {
                        eprintln!("flatline-home: dogma: stream busy ({m}); polling");
                        ui(&weak, |w, d| {
                            w.set_dogma_live(tr(w, "POLLING"));
                            d.message(w, tr(w, "dogma-stream-busy"), false);
                        });
                        while alive() {
                            match deck.get(&route, "estado", token.as_deref()) {
                                Ok(estado) => ui(&weak, move |w, d| {
                                    *d.equipment.borrow_mut() = dogma::equipment_text(&estado);
                                    d.on_scanner(w, estado["escaner"].clone());
                                }),
                                Err(e) => {
                                    let text = e.text();
                                    ui(&weak, move |w, d| d.message(w, text, true));
                                }
                            }
                            std::thread::sleep(Duration::from_secs(dogma::POLL_SECS));
                        }
                        return;
                    }
                    Err(e @ (ApiError::NeedToken | ApiError::WrongToken | ApiError::Refused(_))) => {
                        ui(&weak, move |w, d| {
                            w.set_dogma_live(tr(w, "STOPPED"));
                            d.api_error(w, &e);
                        });
                        return;
                    }
                    Err(e) => {
                        let text = e.text();
                        eprintln!("flatline-home: dogma: stream: {text}; again in {wait} s");
                        ui(&weak, move |w, d| {
                            w.set_dogma_live(tr(w, "CUT"));
                            d.message(w, text, true);
                        });
                        for _ in 0..wait * 10 {
                            if !alive() {
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(100));
                        }
                        wait = (wait * 2).min(30);
                    }
                }
            }
        });
    }

    fn fetch_equipment(&self, w: &HomeWindow) {
        let Some(route) = self.route.borrow().clone() else { return };
        let (deck, token, weak) = (self.deck.clone(), self.token.borrow().clone(), w.as_weak());
        std::thread::spawn(move || {
            if let Ok(estado) = deck.get(&route, "estado", token.as_deref()) {
                ui(&weak, move |w, d| {
                    *d.equipment.borrow_mut() = dogma::equipment_text(&estado);
                    if d.scanner.borrow().is_null() {
                        d.on_scanner(w, estado["escaner"].clone());
                    } else {
                        d.render(w);
                    }
                });
            }
        });
    }

    fn fetch_list(&self, w: &HomeWindow, tab: usize) {
        let Some(route) = self.route.borrow().clone() else { return };
        self.list.borrow_mut().clear();
        self.render(w);
        self.message(w, tr(w, "loading"), false);
        let (deck, token, weak, gen, generation) = (self.deck.clone(), self.token.borrow().clone(), w.as_weak(), self.generation.load(Ordering::SeqCst), self.generation.clone());
        std::thread::spawn(move || {
            let path = if tab == 2 { "contactos?orden=ultima_vez&dir=desc&limite=50" } else { "boletines?limite=30" };
            let result = deck.get(&route, path, token.as_deref());
            if generation.load(Ordering::SeqCst) != gen {
                return;
            }
            ui(&weak, move |w, d| match result {
                Ok(page) => {
                    let rows: Vec<(i64, Value)> =
                        page["filas"].as_array().map(|a| a.iter().map(|r| (r["id"].as_i64().unwrap_or(0), r.clone())).collect()).unwrap_or_default();
                    let n = rows.len();
                    *d.list.borrow_mut() = rows;
                    d.message(w, if n == 0 { tr(w, "nothing yet").to_string() } else { String::new() }, false);
                    d.render(w);
                }
                Err(e) => d.api_error(w, &e),
            });
        });
    }

    fn on_scanner(&self, w: &HomeWindow, v: Value) {
        *self.scanner.borrow_mut() = v;
        self.render(w);
    }

    /// One place for the deck's errors (Case's rules: only a 401 to a request that carried the
    /// token means the token is wrong; a 403 is the address, never the token).
    fn api_error(&self, w: &HomeWindow, e: &ApiError) {
        eprintln!("flatline-home: dogma: {}", e.text());
        match e {
            // the own radio's token is born here: never forget it, and never the deck's for it
            ApiError::WrongToken if self.is_local() => self.message(w, e.text(), true),
            ApiError::WrongToken => {
                dogma::forget_token();
                self.token.borrow_mut().take();
                self.message(w, tr(w, "dogma-wrong-token"), true);
            }
            ApiError::NeedToken => self.message(w, tr(w, "dogma-need-token"), true),
            ApiError::Unreachable(_) => {
                self.message(w, e.text(), true);
                // maybe the network changed: pick the route again
                self.elect(w);
            }
            _ => self.message(w, e.text(), true),
        }
        self.render(w);
    }

    fn rows(&self, w: &HomeWindow) -> Vec<DogmaRow> {
        match self.tab.get() {
            0 => {
                let sc = self.scanner.borrow();
                if sc.is_null() {
                    return vec![];
                }
                let mut rows: Vec<DogmaRow> = dogma::status_rows(&sc)
                    .into_iter()
                    .map(|(k, v)| {
                        let tone = if k == "Radio" && !v.starts_with("bien") { "bad" } else { "" };
                        row(tr(w, &k), v, "kv", tone)
                    })
                    .collect();
                rows.push(row(tr(w, "Deck"), self.equipment.borrow().clone(), "kv", ""));
                let recent = dogma::recent_contacts(&sc);
                if !recent.is_empty() {
                    rows.push(row(tr(w, "Latest contacts"), "", "head", ""));
                    rows.extend(recent.into_iter().map(|(t, sub)| row(t.clone(), sub, "two", if t.ends_with("NEW") { "warn" } else { "" })));
                }
                rows
            }
            2 => {
                let page = json!({"filas": self.list.borrow().iter().map(|(_, r)| r.clone()).collect::<Vec<_>>()});
                dogma::contact_rows(&page).into_iter().map(|(_, t, sub)| row(t, sub, "two", "")).collect()
            }
            3 => {
                let page = json!({"filas": self.list.borrow().iter().map(|(_, r)| r.clone()).collect::<Vec<_>>()});
                dogma::bulletin_rows(&page).into_iter().map(|(_, t, sub)| row(t, sub, "two", "")).collect()
            }
            _ => vec![],
        }
    }

    fn render(&self, w: &HomeWindow) {
        let tab = self.tab.get();
        w.set_dogma_tab(tab as i32);
        let rows = self.rows(w);
        // the cursor only stops on what can be opened: list rows (Status has nothing to open)
        let n = rows.len() as i32;
        let cur = if tab == 0 { -1 } else { self.current.get().clamp(0, (n - 1).max(0)) };
        self.current.set(cur.max(0));
        let first = if cur < 0 { 0 } else { (cur - VISIBLE / 2 + 2).clamp(0, (n - VISIBLE / 2).max(0)) };
        w.set_dogma_rows(model(rows));
        w.set_dogma_current(cur);
        let scroll = self.scroll.get().clamp(0, (n - 6).max(0));
        self.scroll.set(scroll);
        w.set_dogma_first(if tab == 0 { scroll } else { first });

        // Dial
        let sc = self.scanner.borrow();
        let tuner = dogma::tuner(&sc);
        let listening = self.audio.borrow().is_some();
        w.set_dogma_listening(listening);
        let typed = self.typed.borrow().clone();
        w.set_dogma_typing(typed.is_some());
        w.set_dogma_freq(match (&typed, &tuner) {
            (Some(t), _) => format!("{t}_").into(),
            (None, Some(t)) => format!("{:.3}", t.mhz).into(),
            (None, None) => sc.get("frecuencia_mhz").and_then(Value::as_f64).map(|m| format!("{m:.3}")).unwrap_or_else(|| "—".into()).into(),
        });
        let mut lines = vec![];
        if let Some(t) = &tuner {
            lines.push(row(tr(w, "Mode"), t.mode.clone(), "kv", ""));
            lines.push(row(tr(w, "Step"), t.step_khz.map(|s| format!("{s} kHz")).unwrap_or_else(|| "—".into()), "kv", ""));
            lines.push(row(tr(w, "Squelch"), dogma::squelch_text(t.squelch_db), "kv", ""));
            if t.searching {
                lines.push(row(tr(w, "Search"), tr(w, "searching…"), "kv", "warn"));
            }
            if !t.notice.is_empty() {
                lines.push(row(tr(w, "Deck says"), t.notice.clone(), "kv", "warn"));
            }
        } else {
            lines.push(row(tr(w, "Tuner"), tr(w, "closed (the scanner is sweeping)"), "kv", ""));
        }
        lines.push(row(tr(w, "Here"), if listening { tr(w, "listening") } else { tr(w, "silent") }, "kv", if listening { "ok" } else { "" }));
        lines.push(row(tr(w, "Listeners"), dogma::listeners_text(&sc), "kv", ""));
        w.set_dogma_dial_lines(model(lines));
        let has_token = self.token.borrow().is_some();
        w.set_dogma_dial_hint(if typed.is_some() {
            tr(w, "dogma-typing-hint")
        } else if !has_token {
            tr(w, "dogma-connect-hint")
        } else if tuner.is_none() {
            tr(w, "dogma-open-tuner-hint")
        } else {
            tr(w, "dogma-dial-hint")
        });
        w.set_dogma_keys(match tab {
            0 => tr(w, "dogma-keys-status"),
            1 if tuner.is_some() && has_token => tr(w, "dogma-keys-dial"),
            1 => tr(w, "dogma-keys-dial-closed"),
            _ => tr(w, "dogma-keys-list"),
        });
    }

    fn set_tab(&self, w: &HomeWindow, tab: usize) {
        if tab == self.tab.get() {
            return;
        }
        let was_stream = self.tab.get() <= 1;
        self.tab.set(tab);
        self.current.set(0);
        self.typed.borrow_mut().take();
        self.message(w, "", false);
        self.render(w);
        // Status and Dial share one stream: moving between them keeps it
        if !(was_stream && tab <= 1) {
            self.tab_started(w);
        }
    }

    fn key(self: &Rc<Self>, w: &HomeWindow, key: &str) {
        // typing a frequency on the Dial
        if self.tab.get() == 1 && self.typed.borrow().is_some() {
            return self.typing_key(w, key);
        }
        match key {
            "l" => self.set_tab(w, (self.tab.get() + TABS.len() - 1) % TABS.len()),
            "r" => self.set_tab(w, (self.tab.get() + 1) % TABS.len()),
            "b" | "backspace" => w.invoke_open_screen("apps".into()),
            "y" if self.tab.get() == 0 => self.elect(w),
            "x" if self.tab.get() == 0 => self.source_menu(w),
            "y" if self.tab.get() >= 2 => self.fetch_list(w, self.tab.get()),
            _ if self.tab.get() == 1 => self.dial_key(w, key),
            "up" | "down" if self.tab.get() == 0 => {
                self.scroll.set(self.scroll.get() + if key == "up" { -3 } else { 3 });
                self.render(w);
            }
            "left" if self.tab.get() == 0 => self.set_tab(w, 3),
            "right" if self.tab.get() == 0 => self.set_tab(w, 1),
            "up" | "down" if self.tab.get() >= 2 => {
                self.current.set((self.current.get() + if key == "up" { -1 } else { 1 }).max(0));
                self.render(w);
            }
            "a" if self.tab.get() >= 2 => self.open_detail(w),
            _ => {}
        }
    }

    fn need_token(&self, w: &HomeWindow) -> Option<String> {
        let t = self.token.borrow().clone();
        if t.is_none() {
            w.set_password_error("".into());
            w.set_password_ssid(tr(w, "Dogma control token"));
            w.set_password_hidden(false);
            w.set_password_purpose("dogma".into());
            w.invoke_open_overlay("password".into());
        }
        t
    }

    fn dial_key(self: &Rc<Self>, w: &HomeWindow, key: &str) {
        let open = dogma::tuner(&self.scanner.borrow()).is_some();
        match key {
            d if d.len() == 1 && (d.as_bytes()[0].is_ascii_digit() || d == ".") => {
                *self.typed.borrow_mut() = Some(d.to_owned());
                self.render(w);
            }
            "a" => {
                if self.need_token(w).is_none() {
                    return;
                }
                if open { self.toggle_audio(w) } else { self.order(w, "sintonizar", json!({})) }
            }
            "x" => {
                if self.need_token(w).is_some() {
                    self.menu(w, open);
                }
            }
            "y" if !open => {
                if self.need_token(w).is_some() {
                    self.order(w, "sintonizar", json!({}));
                }
            }
            "left" | "right" | "up" | "down" if open => {
                if self.token.borrow().is_none() {
                    self.need_token(w);
                    return;
                }
                let steps = match key {
                    "left" => -1,
                    "right" => 1,
                    "up" => 10,
                    _ => -10,
                };
                self.batch.borrow_mut().add(steps, Instant::now());
            }
            "left" if !open => self.set_tab(w, 0),
            "right" if !open => self.set_tab(w, 2),
            _ => {}
        }
    }

    fn typing_key(&self, w: &HomeWindow, key: &str) {
        let mut typed = self.typed.borrow_mut();
        let Some(t) = typed.as_mut() else { return };
        match key {
            d if d.len() == 1 && (d.as_bytes()[0].is_ascii_digit() || (d == "." && !t.contains('.'))) => {
                if t.len() < 10 {
                    t.push_str(d);
                }
            }
            "backspace" => {
                t.pop();
                if t.is_empty() {
                    typed.take();
                }
            }
            "b" => {
                typed.take();
            }
            // A tunes there (the tuner), Y fixes the receiver there
            "a" | "y" => {
                let mhz = t.parse::<f64>().ok().filter(|m| (0.5..=6000.0).contains(m));
                typed.take();
                drop(typed);
                match mhz {
                    Some(mhz) if self.need_token(w).is_some() => self.order(w, if key == "a" { "sintonizar" } else { "fijar" }, json!({"mhz": mhz})),
                    Some(_) => {}
                    None => self.message(w, tr(w, "dogma-bad-frequency"), true),
                }
                return self.render(w);
            }
            _ => {}
        }
        drop(typed);
        self.render(w);
    }

    fn menu(&self, w: &HomeWindow, open: bool) {
        let mut items: Vec<(&str, &str)> = vec![];
        if open {
            items.extend([
                ("paso mas", "Step +"),
                ("paso menos", "Step −"),
                ("modo auto", "Mode: auto"),
                ("modo am", "Mode: AM"),
                ("modo nfm", "Mode: narrow FM"),
                ("modo wfm", "Mode: wide FM"),
                ("silenciador mas", "Squelch +"),
                ("silenciador menos", "Squelch −"),
                ("silenciador abierto", "Squelch open"),
                ("buscar arriba", "Search up"),
                ("buscar abajo", "Search down"),
                ("memoria anterior", "Previous memory"),
                ("memoria siguiente", "Next memory"),
                ("memoria guardar", "Save this frequency"),
            ]);
        } else {
            items.push(("sintonizar", "Open the tuner"));
        }
        items.push(("barrer", "Back to scanning"));
        if !self.is_local() {
            items.push(("forget", "Forget the control token"));
        }
        let mut menu: Vec<MenuItem> = items.iter().map(|(id, label)| MenuItem { id: (*id).into(), label: tr(w, label), danger: *id == "forget" }).collect();
        menu.push(MenuItem { id: "cancel".into(), label: tr(w, "Cancel"), danger: false });
        w.set_choice_heading(tr(w, "Dial"));
        w.set_choice_detail("".into());
        w.set_choice_items(model(menu));
        w.set_choice_current(0);
        crate::choice_owner("dogma");
        w.invoke_open_overlay("choice".into());
    }

    fn picked(&self, w: &HomeWindow, choice: &str) {
        match choice.split_once(' ') {
            Some(("memoria", a)) => self.order(w, "memoria", json!({"accion": a})),
            Some((action, value)) => self.order(w, "dial", json!({"accion": action, "valor": value})),
            None => match choice {
                "sintonizar" => self.order(w, "sintonizar", json!({})),
                "barrer" => {
                    self.stop_audio();
                    self.order(w, "barrer", json!({}));
                }
                "forget" => {
                    self.stop_audio();
                    dogma::forget_token();
                    self.token.borrow_mut().take();
                    self.message(w, tr(w, "dogma-token-forgotten"), false);
                    self.render(w);
                }
                _ => {}
            },
        }
    }

    /// A control order (POST). Receive-only: these move the receiver, never a transmitter.
    fn order(&self, w: &HomeWindow, path: &'static str, body: Value) {
        let (Some(route), Some(token)) = (self.route.borrow().clone(), self.token.borrow().clone()) else {
            if self.route.borrow().is_none() {
                self.message(w, tr(w, "dogma-out-of-network"), true);
            }
            return;
        };
        let (deck, weak) = (self.deck.clone(), w.as_weak());
        eprintln!("flatline-home: dogma: {path} {body}");
        std::thread::spawn(move || {
            let result = deck.post(&route, path, body, &token);
            ui(&weak, move |w, d| match result {
                Ok(_) => d.message(w, "", false),
                Err(e) => d.api_error(w, &e),
            });
        });
    }

    fn tick(&self, w: &HomeWindow) {
        let due = self.batch.borrow_mut().due(Instant::now());
        if let Some(n) = due {
            self.order(w, "dial", json!({"accion": "mover", "valor": n}));
        }
    }

    fn open_detail(&self, w: &HomeWindow) {
        let list = self.list.borrow();
        let Some((id, raw)) = list.get(self.current.get() as usize).cloned() else { return };
        drop(list);
        let to_lines = |w: &HomeWindow, rows: Vec<(String, String)>| model(rows.into_iter().map(|(l, v)| DetailLine { label: tr(w, &l), value: v.into() }).collect());
        if self.tab.get() == 3 {
            w.set_details_heading(raw["nombre"].as_str().unwrap_or("").into());
            w.set_details_lines(to_lines(w, dogma::bulletin_detail(&raw)));
            w.invoke_open_overlay("details".into());
            return;
        }
        let Some(route) = self.route.borrow().clone() else { return };
        let (deck, token, weak) = (self.deck.clone(), self.token.borrow().clone(), w.as_weak());
        std::thread::spawn(move || {
            let result = deck.get(&route, &format!("contacto/{id}"), token.as_deref());
            ui(&weak, move |w, d| match result {
                Ok(c) => {
                    let rows = dogma::contact_detail(&c);
                    w.set_details_heading(rows.first().map(|r| r.1.clone()).unwrap_or_default().into());
                    w.set_details_lines(to_lines(w, rows));
                    w.invoke_open_overlay("details".into());
                }
                Err(e) => d.api_error(w, &e),
            });
        });
    }

    // ---- listening here ----

    fn toggle_audio(&self, w: &HomeWindow) {
        if self.audio.borrow().is_some() {
            self.stop_audio();
            self.message(w, tr(w, "dogma-audio-off"), false);
            return self.render(w);
        }
        let (Some(route), Some(token)) = (self.route.borrow().clone(), self.token.borrow().clone()) else { return };
        let stop = Arc::new(AtomicBool::new(false));
        let player: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
        *self.audio.borrow_mut() = Some((stop.clone(), player.clone()));
        self.message(w, tr(w, "dogma-audio-connecting"), false);
        self.render(w);
        let (deck, weak, mock) = (self.deck.clone(), w.as_weak(), self.mock);
        std::thread::spawn(move || {
            let weak2 = weak.clone();
            let started = move || ui(&weak2, |w, d| d.message(w, tr(w, "dogma-audio-on"), false));
            let result = play(deck.as_ref(), &route, &token, &stop, &player, mock, started);
            let stopped_by_user = stop.load(Ordering::SeqCst);
            ui(&weak, move |w, d| {
                // the listener is let go in any case
                let mine = d.audio.borrow().as_ref().is_some_and(|(s, _)| Arc::ptr_eq(s, &stop));
                if mine {
                    d.audio.borrow_mut().take();
                }
                match result {
                    Ok(()) if stopped_by_user => {}
                    Ok(()) => d.message(w, tr(w, "dogma-audio-ended"), false),
                    Err(Err2::Api(ApiError::Busy(_))) => d.message(w, tr(w, "dogma-listeners-busy"), true),
                    Err(Err2::Api(e)) => d.api_error(w, &e),
                    Err(Err2::Player(e)) => d.message(w, e, true),
                }
                d.render(w);
            });
        });
    }

    fn stop_audio(&self) {
        if let Some((stop, player)) = self.audio.borrow_mut().take() {
            stop.store(true, Ordering::SeqCst);
            if let Some(mut child) = player.lock().unwrap().take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

enum Err2 {
    Api(ApiError),
    Player(String),
}

/// Copy the deck's PCM to aplay until stopped. Dropping the reader on the way out closes the
/// HTTP connection, which is what frees the listener on the deck.
fn play(deck: &dyn Deck, route: &Route, token: &str, stop: &AtomicBool, player: &Mutex<Option<Child>>, mock: bool, started: impl FnOnce()) -> Result<(), Err2> {
    let mut started = Some(started);
    let mut reader = deck.audio(route, token).map_err(Err2::Api)?;
    let mut sink: Box<dyn Write> = if mock {
        Box::new(std::io::sink())
    } else {
        let mut child = Command::new("aplay")
            .args(["-q", "-t", "raw", "-f", "S16_LE", "-r", &dogma::AUDIO_RATE.to_string(), "-c", "1"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| Err2::Player(format!("aplay: {e}")))?;
        let stdin = child.stdin.take().ok_or_else(|| Err2::Player("aplay: no stdin".into()))?;
        *player.lock().unwrap() = Some(child);
        Box::new(stdin)
    };
    let mut buf = [0u8; 4096];
    while !stop.load(Ordering::SeqCst) {
        let n = reader.read(&mut buf).map_err(|e| Err2::Api(ApiError::Unreachable(e.to_string())))?;
        if n == 0 {
            break;
        }
        if let Some(f) = started.take() {
            f();
        }
        if sink.write_all(&buf[..n]).is_err() {
            break;
        }
    }
    drop(reader);
    drop(sink);
    if let Some(mut child) = player.lock().unwrap().take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    Ok(())
}

/// --dogma-radio: start the own radio, read it like --dogma-dump, tune and step its dial, stop
/// it, and check that no dogma process is left behind. Evidence for the device, no UI.
pub fn radio_check(synthetic: bool) -> std::process::ExitCode {
    use std::process::ExitCode;
    let fail = |e: String| {
        eprintln!("flatline-home: dogma radio: {e}");
        ExitCode::from(1)
    };
    if !synthetic && !dogma::sdr_present(std::path::Path::new("/sys/bus/usb/devices")) {
        return fail("no RTL-SDR plugged in (0bda:2838/2832); try: --dogma-radio synthetic".into());
    }
    let t0 = Instant::now();
    let radio = match LocalRadio::start(synthetic) {
        Ok(r) => r,
        Err(e) => return fail(e),
    };
    println!("radio: up in {} ms{}", t0.elapsed().as_millis(), if synthetic { " (synthetic signals)" } else { "" });
    let deck = dogma::Http::new(dogma::Targets { lan: dogma::LOCAL_BASE.into(), tailnet: None });
    let route = Route { kind: RouteKind::Local, base: dogma::LOCAL_BASE.into() };
    let token = dogma::load_local_token();
    println!("control token: {}", token.as_ref().map(|t| format!("{} chars", t.len())).unwrap_or_else(|| "missing".into()));
    let mut ok = true;
    match dogma::dump_on(&deck, &route, token.as_deref(), 3) {
        Ok(text) => print!("{text}"),
        Err(e) => {
            ok = false;
            println!("dump: {e}");
        }
    }
    if let Some(t) = token.as_deref() {
        for (path, body) in [("sintonizar", json!({"mhz": 146.52})), ("dial", json!({"accion": "mover", "valor": 3}))] {
            match deck.post(&route, path, body.clone(), t) {
                Ok(_) => println!("order {path} {body}: ok"),
                Err(e) => {
                    ok = false;
                    println!("order {path} {body}: {}", e.text());
                }
            }
        }
        std::thread::sleep(Duration::from_millis(1500));
        match deck.get(&route, "estado", Some(t)) {
            Ok(v) => println!("tuner: {}", dogma::tuner(&v["escaner"]).map(|t| dogma::mhz_text(t.mhz)).unwrap_or_else(|| "closed".into())),
            Err(e) => println!("estado: {}", e.text()),
        }
        let _ = deck.post(&route, "barrer", json!({}), t);
    }
    radio.stop();
    let left = Command::new("pgrep").args(["-u", &std::env::var("USER").unwrap_or_default(), "-f", dogma::RADIO_BIN_DIR]).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned()).unwrap_or_default();
    println!("left running after stop: {}", if left.is_empty() { "none".to_owned() } else { left.replace('\n', ",") });
    if ok && left.is_empty() { ExitCode::SUCCESS } else { ExitCode::from(1) }
}

pub fn wire(window: &HomeWindow, mock: bool) {
    let deck: Arc<dyn Deck> = if mock { Arc::new(dogma::Mock::default()) } else { Arc::new(dogma::Http::new(dogma::load_targets())) };
    let d = Rc::new(Dogma {
        mock,
        synthetic: std::env::var("FLATLINE_DOGMA_SYNTHETIC").is_ok_and(|v| v == "1"),
        deck,
        source: Cell::new(Source::Auto),
        radio: Arc::new(Mutex::new(None)),
        route: RefCell::new(None),
        token: RefCell::new(None),
        tab: Cell::new(0),
        current: Cell::new(0),
        scroll: Cell::new(0),
        scanner: RefCell::new(Value::Null),
        equipment: RefCell::new(String::new()),
        list: RefCell::new(Vec::new()),
        generation: Arc::new(AtomicU64::new(0)),
        audio: RefCell::new(None),
        batch: RefCell::new(StepBatch::default()),
        typed: RefCell::new(None),
        timer: RefCell::new(None),
        shown: Cell::new(false),
    });
    THIS.with(|t| *t.borrow_mut() = Some(d.clone()));
    let weak = window.as_weak();
    crate::on_screen(move |name| {
        let Some(w) = weak.upgrade() else { return };
        with_me(|d| if name == "dogma" { d.open(&w) } else { d.close() });
    });
    let weak = window.as_weak();
    window.on_dogma_key(move |k| {
        if let Some(w) = weak.upgrade() {
            with_me(|d| d.key(&w, &k));
        }
    });
    let weak = window.as_weak();
    window.on_dogma_token(move |t| {
        let Some(w) = weak.upgrade() else { return };
        with_me(|d| match dogma::save_token(&t) {
            Ok(()) => {
                *d.token.borrow_mut() = dogma::load_token();
                d.message(&w, tr(&w, "dogma-token-saved"), false);
                // the stream may have stopped for want of it
                d.tab_started(&w);
            }
            Err(e) => d.message(&w, e, true),
        });
    });
    let weak = window.as_weak();
    crate::on_choice("dogma", move |choice| {
        if let Some(w) = weak.upgrade() {
            with_me(|d| d.picked(&w, choice));
        }
    });
    let weak = window.as_weak();
    crate::on_choice("dogma-source", move |choice| {
        if let Some(w) = weak.upgrade() {
            with_me(|d| d.source_picked(&w, choice));
        }
    });
}

//! The Updates app (ui/tool.slint, app "updates"). The list is `apt-get -s` of exactly the upgrade the
//! helper runs; Y asks the helper for `apt-get update`; X (confirmed) starts the upgrade as the
//! transient unit flatline-apt-upgrade, which this screen follows with systemctl show and
//! journalctl. The upgrade outlives the UI. Spec: vault Flatline/SPEC-actualizaciones-servicios.md.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use flatline_core::updates::{self, Package, Run};
use flatline_core::SystemBackend;
use slint::{ComponentHandle, SharedString, Timer, TimerMode};

use crate::tool::{self, row, say, say_arg, status, Tool};
use crate::HomeWindow;

/// What the list needs, read off the UI thread.
struct Snapshot {
    packages: Result<Vec<Package>, String>,
    checked: Option<SystemTime>,
    kernel: Option<String>,
}

/// Where the upgrade unit is, and its log.
struct Progress {
    run: Run,
    log: String,
}

struct Updates {
    backend: Arc<dyn SystemBackend>,
    mock: bool,
    packages: RefCell<Vec<Package>>,
    /// A check (apt-get update) or a list read is under way.
    busy: Arc<AtomicBool>,
    /// A poll of the unit is under way.
    polling: Arc<AtomicBool>,
    timer: RefCell<Option<Timer>>,
    /// The last state seen: a change from Running reloads the list.
    last: RefCell<Run>,
    /// The report on screen is the upgrade log.
    log_open: Cell<bool>,
    /// Mock only: seconds since the pretend upgrade started (0 = none).
    mock_ticks: Arc<AtomicU32>,
}

thread_local! {
    /// The one Updates, for worker results coming back to the UI thread.
    static THIS: RefCell<Option<Rc<Updates>>> = const { RefCell::new(None) };
}

/// Run `f` with the Updates instance, on the UI thread.
fn with_me(f: impl FnOnce(&Rc<Updates>)) {
    if let Some(u) = THIS.with(|t| t.borrow().clone()) {
        f(&u);
    }
}

fn snapshot(mock: bool, mock_done: bool) -> Snapshot {
    if mock {
        let sim = if mock_done { "0 upgraded, 0 newly installed, 0 to remove and 0 not upgraded." } else { updates::MOCK_SIMULATION };
        return Snapshot {
            packages: Ok(updates::parse_simulation(sim)),
            checked: SystemTime::now().checked_sub(Duration::from_secs(3 * 3600)),
            kernel: mock_done.then(|| "6.18.70+rpt-rpi-2712".to_owned()),
        };
    }
    let packages = tool::run("/usr/bin/apt-get", updates::SIMULATE_ARGS).map(|s| updates::parse_simulation(&s));
    // lists/partial changes on every apt-get update; lists itself only when an index changed
    let checked = ["/var/lib/apt/lists/partial", "/var/lib/apt/lists"].iter().find_map(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok());
    let running = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    let installed: Vec<String> = std::fs::read_dir("/lib/modules").map(|d| d.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
    Snapshot { packages, checked, kernel: updates::newer_kernel(running.trim(), &installed) }
}

fn progress(mock: bool, ticks: u32) -> Progress {
    if mock {
        const LOG: [&str; 5] = ["Reading package lists...", "Unpacking libc6:arm64 (2.41-12+rpt2+deb13u6) over (2.41-12+rpt1+deb13u5) ...", "Setting up libc6:arm64 (2.41-12+rpt2+deb13u6) ...", "Setting up openssl (3.5.10-1~deb13u1+rpt1) ...", "Processing triggers for libc-bin (2.41-12+rpt2+deb13u6) ..."];
        let run = match ticks {
            0 => Run::None,
            1..=3 => Run::Running,
            _ => Run::Finished(0),
        };
        return Progress { run, log: LOG[..(ticks as usize + 1).min(LOG.len())].join("\n") };
    }
    let show = tool::run("/usr/bin/systemctl", &["show", updates::UNIT, "-p", "ActiveState", "-p", "SubState", "-p", "ExecMainStatus", "-p", "InvocationID"]).unwrap_or_default();
    let run = updates::parse_run(&show);
    let id = show.lines().find_map(|l| l.strip_prefix("InvocationID=")).unwrap_or("").trim().to_owned();
    let log = if run == Run::None || id.is_empty() {
        String::new()
    } else {
        // this run only: earlier runs of the same unit name are in the journal too
        tool::run("/usr/bin/journalctl", &[&format!("_SYSTEMD_INVOCATION_ID={id}"), "-o", "cat", "-n", "60", "--no-pager"]).unwrap_or_else(|e| e)
    };
    Progress { run, log }
}

/// How long ago, as a say() key and its number.
fn ago(t: SystemTime) -> (&'static str, String) {
    let s = SystemTime::now().duration_since(t).map(|d| d.as_secs()).unwrap_or(0);
    match s {
        0..=119 => ("ago-now", String::new()),
        120..=7199 => ("ago-min", (s / 60).to_string()),
        7200..=172_799 => ("ago-h", (s / 3600).to_string()),
        _ => ("ago-days", (s / 86400).to_string()),
    }
}

pub fn wire(window: &HomeWindow, backend: Arc<dyn SystemBackend>, mock: bool) {
    let u = Rc::new(Updates {
        backend,
        mock,
        packages: RefCell::new(Vec::new()),
        busy: Arc::new(AtomicBool::new(false)),
        polling: Arc::new(AtomicBool::new(false)),
        timer: RefCell::new(None),
        last: RefCell::new(Run::None),
        log_open: Cell::new(false),
        mock_ticks: Arc::new(AtomicU32::new(0)),
    });
    THIS.with(|t| *t.borrow_mut() = Some(u.clone()));
    tool::register("updates", u.clone());
    let weak = window.as_weak();
    crate::on_screen(move |name| {
        if name != "updates" {
            // leaving: stop following the unit (the upgrade itself goes on)
            u.timer.borrow_mut().take();
            u.log_open.set(false);
            return;
        }
        let Some(w) = weak.upgrade() else { return };
        tool::enter(&w, "");
        u.log_open.set(false);
        u.load(&w, None);
        u.poll(&w);
        let (weak, u2) = (w.as_weak(), u.clone());
        let timer = Timer::default();
        timer.start(TimerMode::Repeated, Duration::from_secs(1), move || {
            if let Some(w) = weak.upgrade() {
                // only while something is worth watching
                if *u2.last.borrow() == Run::Running || u2.log_open.get() {
                    u2.poll(&w);
                }
            }
        });
        *u.timer.borrow_mut() = Some(timer);
    });
}

impl Updates {
    /// Read the list off the UI thread; `done` is said in the status line when it is in.
    fn load(self: &Rc<Self>, w: &HomeWindow, done: Option<SharedString>) {
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        w.set_tool_busy(true);
        if done.is_none() {
            status(w, say(w, "updates-reading"), false);
        }
        let (weak, busy, mock, mock_done) = (w.as_weak(), self.busy.clone(), self.mock, self.mock_ticks.load(Ordering::SeqCst) > 3);
        std::thread::spawn(move || {
            let snap = snapshot(mock, mock_done);
            let _ = weak.upgrade_in_event_loop(move |w| {
                busy.store(false, Ordering::SeqCst);
                w.set_tool_busy(false);
                if w.get_screen() == "updates" {
                    with_me(|u| u.show_list(&w, snap, done));
                }
            });
        });
    }

    fn show_list(&self, w: &HomeWindow, snap: Snapshot, done: Option<SharedString>) {
        let pkgs = match snap.packages {
            Ok(p) => p,
            Err(e) => {
                status(w, e, true);
                return;
            }
        };
        let rows = pkgs
            .iter()
            .map(|p| match &p.old {
                Some(old) => row(p.name.as_str(), format!("{old} → {}", p.new), "item", ""),
                None => row(p.name.as_str(), say_arg(w, "updates-new", &p.new), "item", "ok"),
            })
            .collect();
        tool::set_rows(w, rows);
        let count = if pkgs.is_empty() { say(w, "up to date") } else { say_arg(w, "updates-count", pkgs.len().to_string()) };
        let checked = snap.checked.map(|t| {
            let (k, n) = ago(t);
            say_arg(w, "updates-checked", say_arg(w, k, n))
        }).unwrap_or_default();
        w.set_tool_subtitle(if checked.is_empty() { count } else { format!("{count} · {checked}").into() });
        *self.packages.borrow_mut() = pkgs;
        match (snap.kernel, done) {
            (Some(k), _) => status(w, say_arg(w, "updates-restart", k), false),
            (None, Some(d)) => status(w, d, false),
            (None, None) => status(w, "", false),
        }
    }

    /// Ask where the unit is, off the UI thread, and show it.
    fn poll(self: &Rc<Self>, w: &HomeWindow) {
        if self.polling.swap(true, Ordering::SeqCst) {
            return;
        }
        let (weak, polling, mock) = (w.as_weak(), self.polling.clone(), self.mock);
        let ticks = if mock && self.mock_ticks.load(Ordering::SeqCst) > 0 { self.mock_ticks.fetch_add(1, Ordering::SeqCst) } else { 0 };
        std::thread::spawn(move || {
            let p = progress(mock, ticks);
            let _ = weak.upgrade_in_event_loop(move |w| {
                polling.store(false, Ordering::SeqCst);
                if w.get_screen() == "updates" {
                    with_me(|u| u.show_progress(&w, p));
                }
            });
        });
    }

    fn show_progress(self: &Rc<Self>, w: &HomeWindow, p: Progress) {
        let was = self.last.replace(p.run.clone());
        let (kind, verdict): (&str, SharedString) = match p.run {
            Run::None => ("none", say(w, "No upgrade has run since the last restart")),
            Run::Running => ("none", say(w, "Installing...")),
            Run::Finished(0) => ("ok", say(w, "Done")),
            Run::Finished(c) | Run::Failed(c) => ("bad", say_arg(w, "updates-failed", c.to_string())),
        };
        if p.run == Run::Running {
            w.set_tool_busy(true);
            status(w, say(w, "updates-running"), false);
        }
        if was == Run::Running && p.run != Run::Running {
            w.set_tool_busy(false);
            // the upgrade ended: what is left to install changed
            self.load(w, Some(verdict.clone()));
            if kind == "bad" {
                status(w, verdict.clone(), true);
            }
        }
        if self.log_open.get() {
            if w.get_tool_mode() != "report" {
                self.log_open.set(false);
            } else {
                tool::report(w, say(w, "Upgrade log"), kind, verdict, vec![], tool::log_tail(&p.log, 14), false);
            }
        }
    }

    fn open_log(self: &Rc<Self>, w: &HomeWindow) {
        self.log_open.set(true);
        tool::report(w, say(w, "Upgrade log"), "none", say(w, "Reading..."), vec![], "", true);
        self.poll(w);
    }
}

impl Tool for Updates {
    fn open_menu(&self, w: &HomeWindow, _row: usize) {
        with_me(|u| u.open_log(w));
    }

    fn extra_key(&self, w: &HomeWindow, key: &str, _row: usize) {
        if *self.last.borrow() == Run::Running {
            // an upgrade runs: any key shows it
            with_me(|u| u.open_log(w));
            return;
        }
        if self.busy.load(Ordering::SeqCst) {
            return;
        }
        match key {
            "y" => {
                self.busy.store(true, Ordering::SeqCst);
                w.set_tool_busy(true);
                status(w, say(w, "updates-checking"), false);
                let (weak, backend, busy) = (w.as_weak(), self.backend.clone(), self.busy.clone());
                std::thread::spawn(move || {
                    let result = backend.helper("apt-refresh", serde_json::json!({}));
                    let _ = weak.upgrade_in_event_loop(move |w| {
                        busy.store(false, Ordering::SeqCst);
                        w.set_tool_busy(false);
                        if w.get_screen() != "updates" {
                            return;
                        }
                        match result {
                            Ok(_) => with_me(|u| u.load(&w, Some(say(&w, "updates-checked-now")))),
                            Err(e) => status(&w, say_arg(&w, "updates-check-failed", e), true),
                        }
                    });
                });
            }
            _ => {
                let n = self.packages.borrow().len();
                if n == 0 {
                    status(w, say(w, "updates-nothing"), false);
                    return;
                }
                tool::menu(w, say_arg(w, "updates-confirm", n.to_string()), &[("cancel", say(w, "Cancel")), ("install", say(w, "Install"))]);
            }
        }
    }

    fn action(&self, w: &HomeWindow, id: &str, _row: usize) {
        if id != "install" || self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        status(w, say(w, "updates-starting"), false);
        let (weak, backend, busy) = (w.as_weak(), self.backend.clone(), self.busy.clone());
        std::thread::spawn(move || {
            let result = backend.helper("apt-upgrade", serde_json::json!({}));
            let _ = weak.upgrade_in_event_loop(move |w| {
                busy.store(false, Ordering::SeqCst);
                match result {
                    Ok(_) => with_me(|u| {
                        if u.mock {
                            u.mock_ticks.store(1, Ordering::SeqCst);
                        }
                        *u.last.borrow_mut() = Run::Running;
                        if w.get_screen() == "updates" {
                            u.open_log(&w);
                        }
                    }),
                    Err(e) => status(&w, e, true),
                }
            });
        });
    }
}

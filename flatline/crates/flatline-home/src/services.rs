//! The Services app (ui/tool.slint, app "services"): systemd services read with systemctl as the user;
//! start, stop, restart, enable and disable through flatline-helper, which also refuses the
//! protected ones. Stop and disable ask first. Spec: vault Flatline/SPEC-actualizaciones-servicios.md.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use flatline_core::services::{self, Service};
use flatline_core::SystemBackend;
use slint::{ComponentHandle, SharedString};

use crate::tool::{self, row, say, say_arg, status, Tool};
use crate::{HomeWindow, ReportLine};

struct Services {
    backend: Arc<dyn SystemBackend>,
    mock: bool,
    list: RefCell<Vec<Service>>,
    busy: Arc<AtomicBool>,
}

thread_local! {
    static THIS: RefCell<Option<Rc<Services>>> = const { RefCell::new(None) };
}

fn with_me(f: impl FnOnce(&Rc<Services>)) {
    if let Some(s) = THIS.with(|t| t.borrow().clone()) {
        f(&s);
    }
}

fn read_list(mock: bool) -> Result<Vec<Service>, String> {
    if mock {
        return services::merge(services::MOCK_UNITS, services::MOCK_FILES);
    }
    let units = tool::run("/usr/bin/systemctl", services::UNITS_ARGS)?;
    let files = tool::run("/usr/bin/systemctl", services::FILES_ARGS)?;
    services::merge(&units, &files)
}

/// `systemctl show` and the last journal lines of one service. The journal may be unreadable
/// (the user outside adm): then the error stands in for the log.
fn read_details(name: &str, mock: bool) -> (Vec<(String, String)>, String) {
    if mock {
        let show = format!("Description=Mock {name}\nActiveState=active\nSubState=running\nUnitFileState=enabled\nActiveEnterTimestamp=Sat 2026-12-12 02:17:16 CST\nMemoryCurrent=2441216\nMainPID=948\nResult=success\n");
        return (services::parse_show(&show), "Dec 12 02:17:16 pocketterm systemd[1]: Started the service.\nDec 12 03:31:24 pocketterm cron[948]: (CRON) INFO (Running @reboot jobs)".into());
    }
    let mut args = vec!["show", name];
    for p in services::SHOW_PROPS {
        args.push("-p");
        args.push(p);
    }
    let show = tool::run("/usr/bin/systemctl", &args).unwrap_or_else(|e| format!("Description={e}"));
    let log = tool::run("/usr/bin/journalctl", &["-u", name, "-n", "12", "-o", "short", "--no-pager", "-q"]).unwrap_or_else(|e| e);
    (services::parse_show(&show), log)
}

fn short(name: &str) -> &str {
    name.strip_suffix(".service").unwrap_or(name)
}

fn bytes(v: &str) -> String {
    v.parse::<u64>().map(flatline_core::files::human_size).unwrap_or_else(|_| "—".into())
}

pub fn wire(window: &HomeWindow, backend: Arc<dyn SystemBackend>, mock: bool) {
    let s = Rc::new(Services { backend, mock, list: RefCell::new(Vec::new()), busy: Arc::new(AtomicBool::new(false)) });
    THIS.with(|t| *t.borrow_mut() = Some(s.clone()));
    tool::register("services", s.clone());
    let weak = window.as_weak();
    crate::on_screen(move |name| {
        if name != "services" {
            return;
        }
        let Some(w) = weak.upgrade() else { return };
        tool::enter(&w, say(&w, "start, stop, enable at boot"));
        s.load(&w, None);
    });
}

impl Services {
    fn load(&self, w: &HomeWindow, done: Option<(SharedString, bool)>) {
        let (weak, mock) = (w.as_weak(), self.mock);
        std::thread::spawn(move || {
            let list = read_list(mock);
            let _ = weak.upgrade_in_event_loop(move |w| {
                if w.get_screen() == "services" {
                    with_me(|s| s.show_list(&w, list, done));
                }
            });
        });
    }

    fn show_list(&self, w: &HomeWindow, list: Result<Vec<Service>, String>, done: Option<(SharedString, bool)>) {
        let list = match list {
            Ok(l) => l,
            Err(e) => {
                status(w, e, true);
                return;
            }
        };
        let rows = list
            .iter()
            .map(|s| {
                let state = if s.failed() { say(w, "svc-failed") } else if s.running() { say(w, "svc-running") } else { say(w, "svc-stopped") };
                let boot = if s.enabled() { say(w, "at boot") } else if s.file_state == "disabled" { say(w, "manual") } else { SharedString::new() };
                let detail = if boot.is_empty() { state.to_string() } else { format!("{state} · {boot}") };
                let tone = if s.failed() { "bad" } else if s.running() { "ok" } else { "" };
                row(short(&s.name), detail, "item", tone)
            })
            .collect();
        let failed = list.iter().filter(|s| s.failed()).count();
        let running = list.iter().filter(|s| s.running()).count();
        let summary = say_arg(w, "services-running", running.to_string());
        w.set_tool_subtitle(if failed > 0 { format!("{summary} · {}", say_arg(w, "services-failed", failed.to_string())).into() } else { summary });
        tool::set_rows(w, rows);
        *self.list.borrow_mut() = list;
        match done {
            Some((text, error)) => status(w, text, error),
            None => status(w, "", false),
        }
    }

    fn details(&self, w: &HomeWindow, name: String) {
        status(w, "", false);
        let (weak, mock) = (w.as_weak(), self.mock);
        std::thread::spawn(move || {
            let (props, log) = read_details(&name, mock);
            let _ = weak.upgrade_in_event_loop(move |w| {
                if w.get_screen() != "services" {
                    return;
                }
                let get = |k: &str| props.iter().find(|(p, _)| p == k).map(|(_, v)| v.clone()).unwrap_or_default();
                let (active, sub) = (get("ActiveState"), get("SubState"));
                let kind = match active.as_str() {
                    "failed" => "bad",
                    "active" => "ok",
                    _ => "none",
                };
                let line = |k: &str, v: String, bad: bool| ReportLine { key: say(&w, k), value: v.into(), bad };
                let mut lines = vec![line("State", format!("{active} ({sub})"), active == "failed"), line("At boot", get("UnitFileState"), false)];
                let since = get("ActiveEnterTimestamp");
                if !since.is_empty() {
                    lines.push(line("Since", since, false));
                }
                let pid = get("MainPID");
                if pid != "0" && !pid.is_empty() {
                    lines.push(line("Main PID", pid, false));
                    lines.push(line("Memory", bytes(&get("MemoryCurrent")), false));
                }
                let file = get("UnitFileState");
                if services::protected(&name) || (file != "enabled" && file != "disabled") {
                    lines.push(line("Protected", say(&w, "flatline leaves it alone: no actions").into(), false));
                }
                tool::report(&w, format!("{} — {}", short(&name), get("Description")), kind, format!("{active} · {sub}"), lines, tool::log_tail(&log, 8), true);
            });
        });
    }

    fn run(&self, w: &HomeWindow, name: String, action: &'static str) {
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        w.set_tool_busy(true);
        let (doing, done_key) = match action {
            "start" => ("services-starting", "services-started"),
            "stop" => ("services-stopping", "services-stopped"),
            "restart" => ("services-restarting", "services-restarted"),
            "enable" => ("services-enabling", "services-enabled"),
            _ => ("services-disabling", "services-disabled"),
        };
        status(w, say_arg(w, doing, short(&name)), false);
        let (weak, backend, busy) = (w.as_weak(), self.backend.clone(), self.busy.clone());
        std::thread::spawn(move || {
            let result = backend.helper("service", serde_json::json!({ "name": name, "action": action }));
            let _ = weak.upgrade_in_event_loop(move |w| {
                busy.store(false, Ordering::SeqCst);
                w.set_tool_busy(false);
                if w.get_screen() != "services" {
                    return;
                }
                let done = match result {
                    Ok(_) => (say_arg(&w, done_key, short(&name)), false),
                    Err(e) => (e.into(), true),
                };
                with_me(|s| s.load(&w, Some(done)));
            });
        });
    }
}

impl Tool for Services {
    fn open_menu(&self, w: &HomeWindow, i: usize) {
        let Some(s) = self.list.borrow().get(i).cloned() else { return };
        let mut items: Vec<(&str, SharedString)> = vec![("details", say(w, "Details"))];
        // the helper only acts on unprotected units with an enabled/disabled file
        let manageable = s.enabled() || s.file_state == "disabled";
        if manageable && !services::protected(&s.name) {
            if s.running() || s.active == "active" {
                items.push(("stop", say(w, "Stop")));
                items.push(("restart", say(w, "Restart")));
            } else {
                items.push(("start", say(w, "Start")));
            }
            if s.enabled() {
                items.push(("disable", say(w, "Don't start at boot")));
            } else if s.file_state == "disabled" {
                items.push(("enable", say(w, "Start at boot")));
            }
        }
        items.push(("cancel", say(w, "Cancel")));
        tool::menu(w, short(&s.name), &items);
    }

    fn action(&self, w: &HomeWindow, id: &str, i: usize) {
        let Some(s) = self.list.borrow().get(i).cloned() else { return };
        match id {
            "details" => self.details(w, s.name),
            // stopping or disabling asks first, with Cancel on top
            "stop" | "disable" => {
                let (yes, q) = if id == "stop" { ("stop!", "services-confirm-stop") } else { ("disable!", "services-confirm-disable") };
                tool::menu(w, say_arg(w, q, short(&s.name)), &[("cancel", say(w, "Cancel")), (yes, say(w, if id == "stop" { "Stop" } else { "Don't start at boot" }))]);
            }
            "stop!" => self.run(w, s.name, "stop"),
            "disable!" => self.run(w, s.name, "disable"),
            "start" => self.run(w, s.name, "start"),
            "restart" => self.run(w, s.name, "restart"),
            "enable" => self.run(w, s.name, "enable"),
            _ => {}
        }
    }

    fn extra_key(&self, w: &HomeWindow, key: &str, row: usize) {
        match key {
            "y" => {
                status(w, say(w, "services-refreshed"), false);
                self.load(w, Some((say(w, "services-refreshed"), false)));
            }
            _ => self.open_menu(w, row),
        }
    }
}

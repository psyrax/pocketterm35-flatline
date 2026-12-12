//! The System log app (ui/tool.slint, app "log"): the systemd journal read with journalctl as the
//! user (adm group), newest first, one view at a time. Read-only: no helper call.
//! A opens an entry, X picks the view, Y reloads it, Left/Right page. Spec: vault Flatline/SPEC-registro.md.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use chrono::{DateTime, Local};
use flatline_core::journal::{self, Entry, Filter};
use slint::{ComponentHandle, SharedString};

use crate::tool::{self, row, say, say_arg, status, Tool};
use crate::{HomeWindow, ReportLine};

struct Log {
    mock: bool,
    filter: RefCell<Filter>,
    list: RefCell<Vec<Entry>>,
    loading: Arc<AtomicBool>,
}

thread_local! {
    static THIS: RefCell<Option<Rc<Log>>> = const { RefCell::new(None) };
}

fn with_me(f: impl FnOnce(&Rc<Log>)) {
    if let Some(s) = THIS.with(|t| t.borrow().clone()) {
        f(&s);
    }
}

/// The mock journal, narrowed like journalctl would for the priority and source views.
fn mock_read(filter: &Filter) -> Vec<Entry> {
    journal::parse(journal::MOCK)
        .into_iter()
        .filter(|e| match filter {
            Filter::Warnings => e.priority <= 4,
            Filter::Errors | Filter::PreviousErrors => e.priority <= 3,
            Filter::Kernel => e.ident == "kernel",
            Filter::Unit(u) => &e.unit == u,
            Filter::Ident(t) => &e.ident == t,
            Filter::All | Filter::PreviousBoot => true,
        })
        .collect()
}

fn read(filter: &Filter, mock: bool) -> Result<Vec<Entry>, String> {
    if mock {
        return Ok(mock_read(filter));
    }
    let args = filter.args();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    tool::run("/usr/bin/journalctl", &args).map(|out| journal::parse(&out))
}

/// journalctl's words for a boot offset the journal does not have. systemd 257 (trixie):
/// "No journal boot entry found for the specified boot (-1)."; older ones: "... is not available".
fn no_such_boot(err: &str) -> bool {
    err.contains("boot entry found") || err.contains("not available")
}

fn local(e: &Entry) -> Option<DateTime<Local>> {
    DateTime::from_timestamp_micros(e.time_us).map(|t| t.with_timezone(&Local))
}

/// Time of day for today's entries, day/month too for older ones (the previous boot).
fn when(e: &Entry) -> String {
    match local(e) {
        Some(t) if t.date_naive() == Local::now().date_naive() => t.format("%H:%M:%S").to_string(),
        Some(t) => t.format("%d/%m %H:%M:%S").to_string(),
        None => "--:--:--".into(),
    }
}

fn filter_label(w: &HomeWindow, f: &Filter) -> SharedString {
    match f {
        Filter::Unit(u) => say_arg(w, "log-source", u.strip_suffix(".service").unwrap_or(u)),
        Filter::Ident(t) => say_arg(w, "log-source", t),
        other => say(w, &format!("log-{}", other.id())),
    }
}

pub fn wire(window: &HomeWindow, mock: bool) {
    let s = Rc::new(Log { mock, filter: RefCell::new(Filter::All), list: RefCell::new(Vec::new()), loading: Arc::new(AtomicBool::new(false)) });
    THIS.with(|t| *t.borrow_mut() = Some(s.clone()));
    tool::register("log", s.clone());
    let weak = window.as_weak();
    crate::on_screen(move |name| {
        if name != "log" {
            return;
        }
        let Some(w) = weak.upgrade() else { return };
        // each visit starts on this boot's full log
        *s.filter.borrow_mut() = Filter::All;
        tool::enter(&w, filter_label(&w, &Filter::All));
        s.load(&w, None);
    });
}

impl Log {
    fn load(&self, w: &HomeWindow, done: Option<SharedString>) {
        if self.loading.swap(true, Ordering::SeqCst) {
            return;
        }
        w.set_tool_busy(true);
        status(w, say(w, "log-reading"), false);
        let filter = self.filter.borrow().clone();
        let (weak, mock, loading) = (w.as_weak(), self.mock, self.loading.clone());
        std::thread::spawn(move || {
            let list = read(&filter, mock);
            let _ = weak.upgrade_in_event_loop(move |w| {
                loading.store(false, Ordering::SeqCst);
                w.set_tool_busy(false);
                if w.get_screen() == "log" {
                    with_me(|s| s.show_list(&w, &filter, list, done));
                }
            });
        });
    }

    fn show_list(&self, w: &HomeWindow, filter: &Filter, list: Result<Vec<Entry>, String>, done: Option<SharedString>) {
        // a reload that finished after the view changed is stale
        if *self.filter.borrow() != *filter {
            return;
        }
        let list = match list {
            Ok(l) => l,
            Err(e) => {
                tool::set_rows(w, Vec::new());
                self.list.borrow_mut().clear();
                // journalctl -b -1 on a journal that has only this boot (a fresh image)
                let missing_boot = no_such_boot(&e);
                status(w, if missing_boot { say(w, "log-no-previous") } else { e.into() }, !missing_boot);
                return;
            }
        };
        let rows = list
            .iter()
            .map(|e| {
                let mut detail = format!("{} · {}", when(e), e.ident);
                if e.priority <= 4 {
                    detail.push_str(" · ");
                    detail.push_str(&say(w, &format!("prio-{}", journal::priority_name(e.priority))));
                }
                let tone = if e.is_error() { "bad" } else if e.is_warning() { "warn" } else { "" };
                // one line per entry; A shows the whole message
                let first = e.message.lines().next().unwrap_or("");
                row(first, detail, "line", tone)
            })
            .collect();
        let count = if list.len().to_string() == journal::LIMIT { say_arg(w, "log-latest", journal::LIMIT) } else { if list.len() == 1 { say(w, "log-one") } else { say_arg(w, "log-entries", list.len().to_string()) } };
        w.set_tool_subtitle(format!("{} · {}", filter_label(w, filter), count).into());
        w.set_tool_current(0);
        tool::set_rows(w, rows);
        *self.list.borrow_mut() = list;
        status(w, done.unwrap_or_default(), false);
    }

    fn details(&self, w: &HomeWindow, e: &Entry) {
        let line = |k: &str, v: String, bad: bool| ReportLine { key: say(w, k), value: v.into(), bad };
        let time = local(e).map(|t| t.format("%Y-%m-%d %H:%M:%S%.3f").to_string()).unwrap_or_default();
        let prio = journal::priority_name(e.priority);
        let mut lines = vec![line("Time", time, false), line("Priority", format!("{} ({})", say(w, &format!("prio-{prio}")), e.priority), e.is_error())];
        if !e.unit.is_empty() {
            lines.push(line("Unit", e.unit.clone(), false));
        }
        if !e.pid.is_empty() {
            lines.push(line("Main PID", e.pid.clone(), false));
        }
        if !e.boot.is_empty() {
            lines.push(line("Boot", e.boot.chars().take(12).collect(), false));
        }
        let kind = if e.is_error() { "bad" } else { "none" };
        // the report's text wraps; keep the message whole, only the length is capped
        let msg: String = e.message.chars().take(1200).collect();
        tool::report(w, e.ident.clone(), kind, prio, lines, msg, true);
    }

    fn set_filter(&self, w: &HomeWindow, f: Filter) {
        w.set_tool_subtitle(filter_label(w, &f));
        *self.filter.borrow_mut() = f;
        self.load(w, None);
    }
}

impl Tool for Log {
    fn open_menu(&self, w: &HomeWindow, i: usize) {
        let entry = self.list.borrow().get(i).cloned();
        if let Some(e) = entry {
            self.details(w, &e);
        }
    }

    fn action(&self, w: &HomeWindow, id: &str, i: usize) {
        if let Some(f) = Filter::from_id(id) {
            self.set_filter(w, f);
        } else if id == "source" {
            let entry = self.list.borrow().get(i).cloned();
            if let Some(e) = entry {
                self.set_filter(w, e.source_filter());
            }
        }
    }

    fn extra_key(&self, w: &HomeWindow, key: &str, row: usize) {
        match key {
            "y" => self.load(w, Some(say(w, "log-refreshed"))),
            _ => {
                let mut items: Vec<(&str, SharedString)> = Filter::FIXED.iter().map(|id| (*id, say(w, &format!("log-{id}")))).collect();
                // "only this program" for the entry under the cursor
                if let Some(e) = self.list.borrow().get(row) {
                    items.push(("source", filter_label(w, &e.source_filter())));
                }
                items.push(("cancel", say(w, "Cancel")));
                tool::menu(w, say(w, "log-show"), &items);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_boot_message_from_the_device() {
        // tool::run's error for `journalctl -b -999` on the PocketTerm (2026-12-12)
        assert!(no_such_boot("journalctl: No journal boot entry found for the specified boot (-999)."));
        assert!(!no_such_boot("journalctl: Failed to open files: Permission denied"));
    }

    #[test]
    fn mock_views_narrow_like_journalctl() {
        assert_eq!(mock_read(&Filter::All).len(), 6);
        assert_eq!(mock_read(&Filter::Errors).len(), 1);
        assert_eq!(mock_read(&Filter::Warnings).len(), 2);
        assert_eq!(mock_read(&Filter::Kernel).len(), 2);
        assert_eq!(mock_read(&Filter::Unit("cron.service".into())).len(), 1);
    }
}

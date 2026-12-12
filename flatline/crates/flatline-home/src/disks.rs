//! The Disks app (ui/tool.slint, app "disks"): lsblk for the list, the helper's read-only operations
//! for the checks (SMART health, read speed, filesystem check). Spec: vault Flatline/SPEC-discos.md.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use flatline_core::disks::{self, Disk};
use flatline_core::files::human_size;
use flatline_core::SystemBackend;
use slint::ComponentHandle;

use crate::tool::{self, row, say, status, Tool};
use crate::{HomeWindow, ReportLine};

/// One row of the list: a disk, or a partition of one.
#[derive(Clone)]
enum Item {
    Disk(Disk),
    Part { name: String, fstype: String, mounted: bool },
}

fn read_lsblk(mock: bool) -> Result<Vec<Disk>, String> {
    if mock {
        return disks::parse_lsblk(disks::MOCK_LSBLK);
    }
    let out = std::process::Command::new("/usr/bin/lsblk").args(disks::LSBLK_ARGS).output().map_err(|e| format!("lsblk: {e}"))?;
    if !out.status.success() {
        return Err(format!("lsblk: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    disks::parse_lsblk(&String::from_utf8_lossy(&out.stdout))
}

fn bus(tran: &str) -> String {
    match tran {
        "" => "?".into(),
        "mmc" => "SD".into(),
        t => t.to_uppercase(),
    }
}

/// Fill the list; returns the items behind each row.
fn load(w: &HomeWindow, mock: bool) -> Vec<Item> {
    let list = match read_lsblk(mock) {
        Ok(l) => l,
        Err(e) => {
            status(w, e, true);
            Vec::new()
        }
    };
    let mut rows = Vec::new();
    let mut items = Vec::new();
    for d in list {
        let title = match (d.model.is_empty(), d.tran.as_str()) {
            (false, _) => format!("{}  ({})", d.model, d.name),
            (true, "mmc") => format!("{}  ({})", say(w, "SD card"), d.name),
            _ => d.name.clone(),
        };
        rows.push(row(title, format!("{} · {}", bus(&d.tran), human_size(d.size)), "head", ""));
        let parts = d.parts.clone();
        items.push(Item::Disk(d));
        for p in parts {
            let fs = if p.fstype.is_empty() { "?".to_owned() } else { p.fstype.clone() };
            let usage = match (p.used, p.fssize) {
                (Some(u), Some(t)) if t > 0 => format!("{} / {}", human_size(u), human_size(t)),
                _ => human_size(p.size),
            };
            let place = p.mounts.first().map(|m| format!(" · {m}")).unwrap_or_default();
            let label = if p.label.is_empty() { p.name.clone() } else { format!("{}  ({})", p.label, p.name) };
            rows.push(row(label, format!("{fs} · {usage}{place}"), "sub", ""));
            items.push(Item::Part { name: p.name, fstype: p.fstype, mounted: !p.mounts.is_empty() });
        }
    }
    tool::set_rows(w, rows);
    items
}

fn report(w: &HomeWindow, title: String, kind: &str, verdict: slint::SharedString, lines: Vec<ReportLine>, text: String) {
    tool::report(w, title, kind, verdict, lines, text, true);
}

struct Disks {
    items: RefCell<Vec<Item>>,
    busy: Arc<AtomicBool>,
    backend: Arc<dyn SystemBackend>,
    mock: bool,
}

pub fn wire(_window: &HomeWindow, backend: Arc<dyn SystemBackend>, mock: bool) {
    let d = Rc::new(Disks { items: RefCell::new(Vec::new()), busy: Arc::new(AtomicBool::new(false)), backend, mock });
    tool::register("disks", d.clone());
    let weak = _window.as_weak();
    crate::on_screen(move |name| {
        if name != "disks" {
            return;
        }
        let Some(w) = weak.upgrade() else { return };
        tool::enter(&w, "");
        w.set_tool_busy(d.busy.load(Ordering::SeqCst));
        *d.items.borrow_mut() = load(&w, d.mock);
    });
}

impl Tool for Disks {
    fn extra_key(&self, w: &HomeWindow, key: &str, row: usize) {
        match key {
            "y" => {
                status(w, say(w, "disks-refreshed"), false);
                *self.items.borrow_mut() = load(w, self.mock);
            }
            _ if !self.busy.load(Ordering::SeqCst) => self.open_menu(w, row),
            _ => {}
        }
    }

    fn open_menu(&self, w: &HomeWindow, i: usize) {
        let Some(item) = self.items.borrow().get(i).cloned() else { return };
        let ids: &[(&str, &str)] = match item {
            Item::Disk(_) => &[("health", "Health (SMART)"), ("speed", "Read speed"), ("cancel", "Cancel")],
            Item::Part { .. } => &[("fsck", "Check filesystem"), ("cancel", "Cancel")],
        };
        let items: Vec<(&str, slint::SharedString)> = ids.iter().map(|(id, k)| (*id, say(w, k))).collect();
        tool::menu(w, "", &items);
    }

    fn action(&self, w: &HomeWindow, id: &str, i: usize) {
        let Some(item) = self.items.borrow().get(i).cloned() else { return };
        let (op, dev, title) = match (id, &item) {
            ("health", Item::Disk(d)) => ("disk-health", d.name.clone(), format!("{} — SMART", if d.model.is_empty() { &d.name } else { &d.model })),
            ("speed", Item::Disk(d)) => ("disk-read-test", d.name.clone(), d.name.clone()),
            ("fsck", Item::Part { name, fstype, mounted }) => {
                if *mounted && !self.mock {
                    // the helper refuses too; say it before waiting on it
                    status(w, w.invoke_say("disks-mounted".into(), name.into()), true);
                    return;
                }
                ("fs-check", name.clone(), format!("{name} · {}", if fstype.is_empty() { "?" } else { fstype }))
            }
            _ => return,
        };
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        w.set_tool_busy(true);
        let wait = match op {
            "disk-health" => "disks-reading-smart",
            "disk-read-test" => "disks-reading-speed",
            _ => "disks-checking",
        };
        status(w, w.invoke_say(wait.into(), dev.as_str().into()), false);
        let (weak, backend, busy) = (w.as_weak(), self.backend.clone(), self.busy.clone());
        std::thread::spawn(move || {
            let result = backend.helper(op, serde_json::json!({ "device": dev }));
            let _ = weak.upgrade_in_event_loop(move |w| {
                busy.store(false, Ordering::SeqCst);
                w.set_tool_busy(false);
                // the user may have left Disks meanwhile: the shared screen belongs to another app
                if w.get_screen() == "disks" {
                    show(&w, op, title, result);
                }
            });
        });
    }
}

fn show(w: &HomeWindow, op: &str, title: String, result: Result<String, String>) {
    let out = match result {
        Ok(o) => o,
        Err(e) => {
            status(w, e, true);
            return;
        }
    };
    status(w, "", false);
    match op {
        "disk-health" => {
            let h = disks::parse_smart(&out);
            let (kind, verdict) = match h.passed {
                Some(true) => ("ok", say(w, "SMART: PASSED")),
                Some(false) => ("bad", say(w, "SMART: FAILED — copy your data off this disk")),
                None => ("none", say(w, "SMART not available")),
            };
            let lines = h.lines.into_iter().map(|(k, v, bad)| ReportLine { key: say(w, &k), value: v.into(), bad }).collect();
            let note = if h.note.is_empty() { String::new() } else { say(w, &h.note).to_string() };
            report(w, title, kind, verdict, lines, note);
        }
        "disk-read-test" => match disks::parse_dd(&out) {
            Some(speed) => {
                let verdict = w.invoke_say("disks-speed".into(), speed.into());
                report(w, title, "ok", verdict, vec![], say(w, "256 MiB read from the start of the disk, bypassing the cache.").into());
            }
            None => status(w, out, true),
        },
        _ => match disks::parse_fs_check(&out) {
            Ok(c) => {
                let (kind, verdict) = if c.clean { ("ok", say(w, "Clean")) } else { ("bad", w.invoke_say("disks-fs-errors".into(), c.exit.to_string().into())) };
                let lines = vec![ReportLine { key: say(w, "Tool"), value: c.tool.into(), bad: false }];
                report(w, title, kind, verdict, lines, c.output);
            }
            Err(e) => status(w, e, true),
        },
    }
}

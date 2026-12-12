//! The shared ToolScreen (ui/tool.slint): Disks, Updates and Services fill the same `tool-*`
//! properties when their screen is open, and each callback goes to the module of that screen.

use std::cell::RefCell;
use std::rc::Rc;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::{FileAction, HomeWindow, ReportLine, ToolRow};

/// What a tool app answers to. Each gets the window and the row the key was pressed on.
pub trait Tool {
    fn open_menu(&self, w: &HomeWindow, row: usize);
    fn action(&self, w: &HomeWindow, id: &str, row: usize);
    /// "x" or "y" in the list.
    fn extra_key(&self, _w: &HomeWindow, _key: &str, _row: usize) {}
}

thread_local! {
    static TOOLS: RefCell<Vec<(&'static str, Rc<dyn Tool>)>> = const { RefCell::new(Vec::new()) };
}

/// The tool for a screen name. Call once per app at start-up.
pub fn register(screen: &'static str, tool: Rc<dyn Tool>) {
    TOOLS.with(|t| t.borrow_mut().push((screen, tool)));
}

fn current(w: &HomeWindow) -> Option<Rc<dyn Tool>> {
    let screen = w.get_screen();
    TOOLS.with(|t| t.borrow().iter().find(|(s, _)| *s == screen.as_str()).map(|(_, tool)| tool.clone()))
}

pub fn wire(window: &HomeWindow) {
    let weak = window.as_weak();
    window.on_tool_open_menu(move |i| {
        if let (Some(w), Ok(i)) = (weak.upgrade(), usize::try_from(i)) {
            if let Some(t) = current(&w) {
                t.open_menu(&w, i);
            }
        }
    });
    let weak = window.as_weak();
    window.on_tool_action(move |id, i| {
        if let (Some(w), Ok(i)) = (weak.upgrade(), usize::try_from(i)) {
            if let Some(t) = current(&w) {
                t.action(&w, &id, i);
            }
        }
    });
    let weak = window.as_weak();
    window.on_tool_extra_key(move |k, i| {
        if let Some(w) = weak.upgrade() {
            if let Some(t) = current(&w) {
                t.extra_key(&w, &k, usize::try_from(i).unwrap_or(0));
            }
        }
    });
}

pub fn say(w: &HomeWindow, key: &str) -> SharedString {
    w.invoke_say(key.into(), "".into())
}

pub fn say_arg(w: &HomeWindow, key: &str, arg: impl AsRef<str>) -> SharedString {
    w.invoke_say(key.into(), arg.as_ref().into())
}

pub fn status(w: &HomeWindow, text: impl Into<SharedString>, error: bool) {
    w.set_tool_status_is_error(error);
    w.set_tool_status(text.into());
}

/// Back to a clean list when a tool screen opens.
pub fn enter(w: &HomeWindow, subtitle: impl Into<SharedString>) {
    status(w, "", false);
    w.set_tool_subtitle(subtitle.into());
    w.set_tool_mode("list".into());
    w.set_tool_menu_title("".into());
    w.set_tool_busy(false);
    w.set_tool_current(0);
    w.set_tool_rows(ModelRc::new(VecModel::from(Vec::<ToolRow>::new())));
}

pub fn row(title: impl Into<SharedString>, detail: impl Into<SharedString>, kind: &str, tone: &str) -> ToolRow {
    ToolRow { title: title.into(), detail: detail.into(), kind: kind.into(), tone: tone.into() }
}

pub fn set_rows(w: &HomeWindow, rows: Vec<ToolRow>) {
    let n = rows.len() as i32;
    w.set_tool_rows(ModelRc::new(VecModel::from(rows)));
    w.set_tool_current(w.get_tool_current().clamp(0, (n - 1).max(0)));
}

/// A menu of (id, translation key). A confirmation is a menu whose first item is Cancel.
pub fn menu(w: &HomeWindow, title: impl Into<SharedString>, items: &[(&str, SharedString)]) {
    let m: Vec<FileAction> = items.iter().map(|(id, label)| FileAction { id: (*id).into(), label: label.clone() }).collect();
    w.set_tool_menu_title(title.into());
    w.set_tool_menu(ModelRc::new(VecModel::from(m)));
    w.invoke_tool_show_mode("menu".into());
}

/// Fill the report; `open` also shows it (a live log refreshes it without reopening).
pub fn report(w: &HomeWindow, title: impl Into<SharedString>, kind: &str, verdict: impl Into<SharedString>, lines: Vec<ReportLine>, text: impl Into<SharedString>, open: bool) {
    w.set_tool_report_title(title.into());
    w.set_tool_report_verdict_kind(kind.into());
    w.set_tool_report_verdict(verdict.into());
    w.set_tool_report_lines(ModelRc::new(VecModel::from(lines)));
    w.set_tool_report_text(text.into());
    if open {
        w.invoke_tool_show_mode("report".into());
    }
}

/// The last `n` non-empty lines of a log, each cut to what fits the report's width.
pub fn log_tail(text: &str, n: usize) -> String {
    const WIDTH: usize = 76;
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(n)..]
        .iter()
        .map(|l| if l.chars().count() > WIDTH { format!("{}…", l.chars().take(WIDTH - 1).collect::<String>()) } else { (*l).to_owned() })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Run a read-only program as the user; Ok(stdout) on exit 0.
pub fn run(program: &str, args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new(program).args(args).output().map_err(|e| format!("{program}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(format!("{}: {}", program.rsplit('/').next().unwrap_or(program), err.lines().last().unwrap_or("failed").trim()))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn log_tail_keeps_the_end_and_cuts_long_lines() {
        let log = format!("one\n\ntwo\nthree\n{}\n", "x".repeat(100));
        let t = super::log_tail(&log, 2);
        let lines: Vec<&str> = t.lines().collect();
        assert_eq!(lines[0], "three");
        assert_eq!(lines[1].chars().count(), 76);
        assert!(lines[1].ends_with('…'));
    }
}

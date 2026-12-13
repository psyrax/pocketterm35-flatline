//! The Apps tile: the launcher and the internal apps (calculator, clock, calendar, notes, monitor).
//! External apps (Sono, Kine) and Terminal leave home; see flatline_core::apps and flatline-session.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{Datelike, Local, NaiveDate};
use flatline_core::{calc, HomeExit};
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel};

use crate::network::Worker;
use crate::{AppEntry, CalMonth, HomeWindow, MonitorData};

/// (id, title key, subtitle key, glyph, kind). Titles go through say() for the translation.
const APPS: &[(&str, &str, &str, &str, &str)] = &[
    ("terminal", "Terminal", "bash on tty2", ">_", "external"),
    ("calc", "Calculator", "+ - * / and parentheses", "±", "internal"),
    ("clock", "Clock", "time, stopwatch, timer", "00", "internal"),
    ("calendar", "Calendar", "month view", "31", "internal"),
    ("notes", "Notes", "one text file, saved on its own", "¶", "internal"),
    ("monitor", "Monitor", "CPU, temperature, memory", "%", "internal"),
    ("disks", "Disks", "disks, SMART health, filesystems", "(o)", "internal"),
    ("updates", "Updates", "check and install system updates", "^", "internal"),
    ("services", "Services", "start, stop, enable at boot", "::", "internal"),
    ("log", "System log", "journal: errors, boots, kernel", "≡", "internal"),
    ("sono", "Sono", "music from ~/Music and USB", "))", "external"),
    ("kine", "Kine", "video from ~/Videos and USB", "[>", "external"),
    ("bluetooth", "Bluetooth", "pair keyboards, mice, gamepads", "<B>", "internal"),
    ("dogma", "Mini-Dogma", "radio scanner: own SDR, or a Dogma by LAN or Tailscale", "((·))", "internal"),
];

pub fn notes_path() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("flatline").join("notes.txt")
}

fn save_notes(text: &str) -> Result<(), String> {
    let path = notes_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    // write to a temporary file first so a full disk never truncates the old notes
    let tmp = path.with_extension("txt.new");
    std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &path)).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

/// The month `offset` months from today, Monday first.
pub fn month(offset: i32, today: NaiveDate) -> (String, i32, i32, i32) {
    let total = today.year() * 12 + today.month0() as i32 + offset;
    let (y, m0) = (total.div_euclid(12), total.rem_euclid(12) as u32);
    let first = NaiveDate::from_ymd_opt(y, m0 + 1, 1).expect("valid month");
    let next = if m0 == 11 { NaiveDate::from_ymd_opt(y + 1, 1, 1) } else { NaiveDate::from_ymd_opt(y, m0 + 2, 1) }.expect("valid month");
    let days = (next - first).num_days() as i32;
    let today_day = if offset == 0 { today.day() as i32 } else { 0 };
    (first.format("%B %Y").to_string(), first.weekday().num_days_from_monday() as i32, days, today_day)
}

fn set_month(w: &HomeWindow, offset: i32) {
    let (title, first, days, today) = month(offset, Local::now().date_naive());
    w.set_cal_month(CalMonth { title: title.to_uppercase().into(), first, days, today });
}

fn set_clock(w: &HomeWindow) {
    let now = Local::now();
    w.set_clock_time(now.format("%H:%M").to_string().into());
    w.set_clock_seconds(now.format("%S").to_string().into());
    w.set_clock_date(now.format("%A %d %B %Y").to_string().into());
    w.set_clock_zone(iana_zone().into());
}

fn monitor_data(m: &flatline_core::system::Monitor) -> MonitorData {
    let h = m.uptime_s / 3600;
    MonitorData {
        cores: ModelRc::new(VecModel::from(m.cores.clone())),
        freq: format!("{} MHz", m.freq_mhz).into(),
        cap: format!("cap {} MHz", m.cap_mhz).into(),
        governor: m.governor.clone().into(),
        temp: format!("{:.1} C", m.temp_c).into(),
        temp_ratio: m.temp_c / 85.0,
        memory: format!("{} / {} MB", m.mem_used_mb, m.mem_total_mb).into(),
        memory_ratio: if m.mem_total_mb > 0 { m.mem_used_mb as f32 / m.mem_total_mb as f32 } else { 0.0 },
        storage: format!("{:.1} / {:.1} GB", m.disk_used_gb, m.disk_total_gb).into(),
        storage_ratio: if m.disk_total_gb > 0.0 { m.disk_used_gb / m.disk_total_gb } else { 0.0 },
        load: format!("load {}", m.load).into(),
        uptime: format!("up {}h {:02}m", h, m.uptime_s / 60 % 60).into(),
    }
}

/// `exit_code` is the one main.rs returns when the event loop ends.
pub fn wire(window: &HomeWindow, worker: &Worker, exit_code: Rc<RefCell<i32>>) -> Timer {
    let say = |k: &str| window.invoke_say(k.into(), "".into());
    let entries: Vec<AppEntry> = APPS
        .iter()
        .map(|(id, t, sub, g, kind)| AppEntry { id: (*id).into(), title: say(t), subtitle: say(sub), glyph: (*g).into(), kind: (*kind).into() })
        .collect();
    window.set_apps(ModelRc::new(VecModel::from(entries)));

    window.on_calc_eval(|e| calc::evaluate(&e).into());
    window.on_calc_preview(|e| calc::preview(&e).into());
    window.on_drop_last(|e| {
        let mut s = e.to_string();
        s.pop();
        s.into()
    });

    let start = Instant::now();
    window.on_now_ms(move || start.elapsed().as_secs_f64() as f32 * 1000.0);

    {
        let worker = worker.clone();
        let weak = window.as_weak();
        window.on_timer_done(move || {
            // a finished countdown wakes the screen
            if let Some(w) = weak.upgrade() {
                w.set_blank(false);
                w.invoke_activity();
            }
            eprintln!("flatline-home: clock: timer done");
            worker.run(|b| {
                let _ = b.test_tone();
            });
        });
    }

    {
        let weak = window.as_weak();
        window.on_cal_changed(move |o| {
            if let Some(w) = weak.upgrade() {
                set_month(&w, o);
            }
        });
    }

    // Notes: load on open, save every 5 s while dirty and on leaving.
    let dirty = Rc::new(RefCell::new(false));
    {
        let dirty = dirty.clone();
        window.on_notes_edited(move |_| *dirty.borrow_mut() = true);
    }
    let save_now = {
        let weak = window.as_weak();
        let dirty = dirty.clone();
        move |text: &str| {
            let Some(w) = weak.upgrade() else { return };
            match save_notes(text) {
                Ok(()) => {
                    *dirty.borrow_mut() = false;
                    w.set_notes_status_is_error(false);
                    w.set_notes_status(format!("{} {}", w.invoke_say("saved".into(), "".into()), Local::now().format("%H:%M:%S")).into());
                }
                Err(e) => {
                    eprintln!("flatline-home: notes: {e}");
                    w.set_notes_status_is_error(true);
                    w.set_notes_status(w.invoke_say("failed".into(), e.into()));
                }
            }
        }
    };
    {
        let save_now = save_now.clone();
        let dirty = dirty.clone();
        window.on_notes_closed(move |text| {
            if *dirty.borrow() {
                save_now(&text);
            }
        });
    }

    // Launching
    {
        let weak = window.as_weak();
        let code = exit_code.clone();
        window.on_app_launch(move |app| {
            let Some(w) = weak.upgrade() else { return };
            match (app.kind.as_str(), app.id.as_str()) {
                ("internal", id) => {
                    match id {
                        "calendar" => set_month(&w, 0),
                        "clock" => set_clock(&w),
                        "notes" => {
                            let text = std::fs::read_to_string(notes_path()).unwrap_or_default();
                            w.set_notes_text(text.into());
                            w.set_notes_status_is_error(false);
                            w.set_notes_status(notes_path().display().to_string().into());
                        }
                        _ => {}
                    }
                    w.invoke_open_screen(id.into());
                }
                (_, "terminal") => {
                    *code.borrow_mut() = HomeExit::TO_TERMINAL;
                    let _ = slint::quit_event_loop();
                }
                (_, id) => match flatline_core::apps::request(id) {
                    Ok(()) => {
                        eprintln!("flatline-home: launching {id}");
                        *code.borrow_mut() = HomeExit::LAUNCH_APP;
                        let _ = slint::quit_event_loop();
                    }
                    Err(e) => {
                        eprintln!("flatline-home: launch {id}: {e}");
                        w.set_message_is_error(true);
                        w.set_message(w.invoke_say("failed".into(), e.into()));
                    }
                },
            }
        });
    }

    // One timer for the clock, notes autosave and the monitor; it only does work for the screen on
    // display, so Home stays idle.
    let sample: Arc<Mutex<Option<flatline_core::system::Monitor>>> = Arc::default();
    let timer = Timer::default();
    let weak = window.as_weak();
    let worker = worker.clone();
    let tick = Rc::new(RefCell::new(0u32));
    timer.start(TimerMode::Repeated, Duration::from_secs(1), move || {
        let Some(w) = weak.upgrade() else { return };
        let mut t = tick.borrow_mut();
        *t += 1;
        match w.get_screen().as_str() {
            "clock" => set_clock(&w),
            "notes" if t.is_multiple_of(5) && *dirty.borrow() => save_now(&w.get_notes_text()),
            "monitor" => {
                if let Some(m) = sample.lock().unwrap().take() {
                    w.set_monitor_data(monitor_data(&m));
                }
                let sample = sample.clone();
                worker.run(move |b| {
                    *sample.lock().unwrap() = Some(b.monitor());
                });
            }
            _ => {}
        }
    });
    timer
}

fn iana_zone() -> String {
    std::fs::read_link("/etc/localtime")
        .ok()
        .and_then(|p| p.to_str().and_then(|s| s.split("zoneinfo/").nth(1)).map(str::to_owned))
        .unwrap_or_else(|| Local::now().format("UTC%:z").to_string())
}

#[cfg(test)]
mod tests {
    use super::month;
    use chrono::NaiveDate;

    #[test]
    fn months() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();
        // December 2026 starts on a Tuesday
        assert_eq!(month(0, today), ("December 2026".into(), 1, 31, 10));
        assert_eq!(month(1, today), ("January 2027".into(), 4, 31, 0));
        assert_eq!(month(-10, today), ("February 2026".into(), 6, 28, 0));
        assert_eq!(month(-34, today), ("February 2024".into(), 3, 29, 0));
    }
}

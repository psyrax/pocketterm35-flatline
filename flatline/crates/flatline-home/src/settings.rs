//! Glue for the System and Display & sound screens and the diagnostics.
//!
//! Both screens use one SettingsScreen in home.slint: Rust decides the tabs and rows. Changes go
//! through flatline-helper (root, closed list) on the shared worker thread, then the rows are read
//! again so the screen always shows the real state.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use flatline_core::system::{Settings, CONSOLE_FONTS, KEYBOARDS, TIMEZONES};
use flatline_core::Details;
use serde_json::json;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel, Weak};

use crate::network::Worker;
use crate::{Dot, HomeWindow, MenuItem, SettingRow};

fn tr(w: &HomeWindow, key: &str) -> SharedString {
    w.invoke_say(key.into(), "".into())
}

fn row(w: &HomeWindow, id: &str, label: &str, value: &str, kind: &str, on: bool) -> SettingRow {
    SettingRow { id: id.into(), label: tr(w, label), value: tr(w, value), kind: kind.into(), on }
}

fn info_rows(w: &HomeWindow, d: &Details) -> Vec<SettingRow> {
    d.iter().map(|(l, v)| row(w, "", l, v, "info", false)).collect()
}

fn keyboard_label(id: &str) -> &str {
    KEYBOARDS.iter().find(|(k, _)| *k == id).map(|(_, l)| *l).unwrap_or(id)
}

/// Rows of the System > Settings tab.
fn system_rows(w: &HomeWindow, s: &Settings) -> Vec<SettingRow> {
    let password = match s.password_state.as_str() {
        "P" => row(w, "password", "Password", "set (change it with passwd)", "info", false),
        _ => row(w, "password", "Password", "not set", "action", false),
    };
    let mut rows = vec![
        row(w, "timezone", "Time zone", &s.timezone, "choice", false),
        row(w, "ntp", "Network time", "", "toggle", s.ntp),
        row(w, "keyboard", "Keyboard", keyboard_label(&s.keyboard), "choice", false),
        password,
        row(w, "boot", "At power-on", if s.boot_home { "flatline" } else { "console" }, "choice", false),
        if s.fan.is_empty() {
            row(w, "", "Fan curve", "no fan", "info", false)
        } else {
            row(w, "fan", "Fan curve", &s.fan, "choice", false)
        },
        row(w, "ssh", "SSH server", if s.ssh { "on" } else { "off" }, "choice", false),
    ];
    // Waveshare's two EEPROM fixes (Pi 5 bootloader), staged for the next boot by the helper
    match s.eeprom {
        Some((psu, no_net)) => {
            rows.push(row(w, "eeprom-psu", "USB power (after restart)", if psu { "5 A supply" } else { "standard" }, "choice", false));
            rows.push(row(w, "eeprom-net", "Net install (after restart)", if no_net { "off" } else { "standard" }, "choice", false));
        }
        None => rows.push(row(w, "", "Bootloader EEPROM", "not readable", "info", false)),
    }
    rows.extend([

        row(w, "i2c", "I2C (after restart)", "", "toggle", s.i2c),
        row(w, "spi", "SPI (after restart)", "", "toggle", s.spi),
        row(w, "serial", "Serial port (after restart)", "", "toggle", s.serial),
    ]);
    rows
}

fn diagnostics_rows(w: &HomeWindow) -> Vec<SettingRow> {
    vec![
        row(w, "touchtest", "Touch test", "draw on the screen", "action", false),
        row(w, "keytest", "Key test", "see what each key sends", "action", false),
    ]
}

fn display_rows(w: &HomeWindow, s: &Settings) -> Vec<SettingRow> {
    let font = CONSOLE_FONTS.iter().find(|(f, _)| *f == s.console_font).map(|(f, c)| format!("{f} ({c})")).unwrap_or_else(|| s.console_font.clone());
    vec![
        row(w, "font", "Console font", &font, "choice", false),
        row(w, "accent", "Accent color", crate::accent::label(&crate::accent::load()), "choice", false),
        row(w, "tone", "Test sound", "play a tone", "action", false),
        row(w, "", "Sound output", "HDMI (panel)", "info", false),
        row(w, "", "Volume", &volume_text(w), "info", false),
        row(w, "", "Brightness", &brightness_text(w), "info", false),
    ]
}

fn volume_text(w: &HomeWindow) -> String {
    match std::fs::read_to_string(crate::VOLUME_STATE).ok().as_deref().and_then(crate::parse_volume) {
        Some((level, false)) => format!("{level}%  (Fn+E / Fn+R)"),
        Some((level, true)) => format!("{} ({level}%)", tr(w, "muted")),
        None => tr(w, "Fn+E / Fn+R").to_string(),
    }
}

fn brightness_text(w: &HomeWindow) -> String {
    match std::fs::read_to_string(crate::BRIGHTNESS_STATE).ok().as_deref().and_then(crate::parse_brightness) {
        Some(level) => format!("{level}/10  (Fn+- / Fn+=)"),
        None => tr(w, "Fn+- / Fn+=").to_string(),
    }
}

fn set_rows(w: &HomeWindow, rows: Vec<SettingRow>) {
    w.set_settings_rows(ModelRc::new(VecModel::from(rows)));
}

/// Last settings read; toggles flip from it and pickers start on it.
type Last = Arc<Mutex<Settings>>;

/// Read the state for the screen and tab on display and show it.
fn refresh(worker: &Worker, weak: &Weak<HomeWindow>, last: &Last) {
    let last = last.clone();
    let Some(w) = weak.upgrade() else { return };
    let (screen, tab) = (w.get_screen().to_string(), w.get_settings_tab_index());
    let weak = weak.clone();
    worker.run(move |b| {
        // Read only what this tab needs: About calls the helper and sysfs, Settings runs a few CLIs.
        let about = (screen == "system" && tab == 0).then(|| b.about());
        let settings = b.settings();
        *last.lock().unwrap() = settings.clone();
        let settings = (screen == "display" || (screen == "system" && tab == 1)).then_some(settings);
        let _ = weak.upgrade_in_event_loop(move |w| {
            if w.get_screen() != screen.as_str() {
                return;
            }
            let rows = match (screen.as_str(), tab, about, settings) {
                ("system", 0, Some(a), _) => info_rows(&w, &a),
                ("system", 1, _, Some(s)) => system_rows(&w, &s),
                ("system", 2, _, _) => diagnostics_rows(&w),
                ("display", _, _, Some(s)) => display_rows(&w, &s),
                _ => return,
            };
            set_rows(&w, rows);
        });
    });
}

fn busy(weak: &Weak<HomeWindow>, key: &'static str) {
    let _ = weak.upgrade_in_event_loop(move |w| {
        w.set_settings_error("".into());
        w.set_settings_busy(if key.is_empty() { SharedString::new() } else { tr(&w, key) });
    });
}

/// Run a helper operation, report, then re-read the screen.
fn apply(worker: &Worker, weak: &Weak<HomeWindow>, last: &Last, op: &'static str, args: serde_json::Value) {
    let weak2 = weak.clone();
    eprintln!("flatline-home: settings: {op}");
    worker.run(move |b| {
        busy(&weak2, "applying");
        let result = b.helper(op, args);
        busy(&weak2, "");
        if let Err(e) = result {
            eprintln!("flatline-home: {op}: {e}");
            let _ = weak2.upgrade_in_event_loop(move |w| w.set_settings_error(w.invoke_say("failed".into(), e.into())));
        }
    });
    refresh(worker, weak, last);
}

fn choices(w: &HomeWindow, heading: &str, items: Vec<(String, String)>, current: &str) {
    let index = items.iter().position(|(id, _)| id == current).unwrap_or(0);
    let mut menu: Vec<MenuItem> = items.into_iter().map(|(id, label)| MenuItem { id: id.into(), label: label.into(), danger: false }).collect();
    menu.push(MenuItem { id: "cancel".into(), label: tr(w, "Cancel"), danger: false });
    w.set_choice_heading(tr(w, heading));
    w.set_choice_detail("".into());
    w.set_choice_items(ModelRc::new(VecModel::from(menu)));
    w.set_choice_current(index as i32);
    crate::choice_owner("settings");
    w.invoke_open_overlay("choice".into());
}

pub fn wire(window: &HomeWindow, worker: &Worker) {
    let weak = window.as_weak();
    // Which row the open picker belongs to.
    let picking: Rc<RefCell<String>> = Rc::default();
    // Last known settings, to know what a toggle flips from and what a picker starts on.
    let last: Last = Arc::default();

    {
        let (worker, weak, last) = (worker.clone(), weak.clone(), last.clone());
        crate::on_screen(move |name| {
            let Some(w) = weak.upgrade() else { return };
            match name {
                "system" => {
                    let tabs: Vec<SharedString> = ["About", "Settings", "Diagnostics"].iter().map(|t| tr(&w, t)).collect();
                    w.set_settings_tabs(ModelRc::new(VecModel::from(tabs)));
                }
                "display" => {
                    w.set_settings_tabs(ModelRc::new(VecModel::from(vec![tr(&w, "Display & sound")])));
                }
                _ => return,
            }
            w.set_settings_tab_index(0);
            w.set_settings_error("".into());
            set_rows(&w, vec![]);
            refresh(&worker, &weak, &last);
        });
    }

    {
        let (worker, weak, last) = (worker.clone(), weak.clone(), last.clone());
        window.on_settings_tab_changed(move |t| {
            if let Some(w) = weak.upgrade() {
                w.set_settings_tab_index(t);
                set_rows(&w, vec![]);
            }
            refresh(&worker, &weak, &last);
        });
    }

    {
        let (worker, weak, picking, last) = (worker.clone(), weak.clone(), picking.clone(), last.clone());
        window.on_settings_activated(move |r| {
            let Some(w) = weak.upgrade() else { return };
            let s = last.lock().unwrap().clone();
            let id = r.id.to_string();
            *picking.borrow_mut() = id.clone();
            let flip = |on: bool| json!({ "enabled": !on });
            match id.as_str() {
                "timezone" => choices(&w, "Time zone", TIMEZONES.iter().map(|z| (z.to_string(), z.to_string())).collect(), &s.timezone),
                "keyboard" => choices(&w, "Keyboard", KEYBOARDS.iter().map(|(k, l)| (k.to_string(), l.to_string())).collect(), &s.keyboard),
                "boot" => choices(
                    &w,
                    "At power-on",
                    vec![("home".into(), tr(&w, "start flatline").into()), ("console".into(), tr(&w, "start the console").into())],
                    if s.boot_home { "home" } else { "console" },
                ),
                "ssh" => choices(
                    &w,
                    "SSH server",
                    vec![("on".into(), tr(&w, "on").into()), ("off".into(), tr(&w, "off (no remote access)").into())],
                    if s.ssh { "on" } else { "off" },
                ),
                "fan" => choices(
                    &w,
                    "Fan curve",
                    flatline_core::system::FAN_PRESETS
                        .iter()
                        .map(|(id, t)| {
                            let c: Vec<String> = t.iter().map(|m| (m / 1000).to_string()).collect();
                            (id.to_string(), format!("{}  ({} °C)", tr(&w, id), c.join(" / ")))
                        })
                        .collect(),
                    &s.fan,
                ),
                "accent" => choices(
                    &w,
                    "Accent color",
                    crate::accent::ACCENTS.iter().map(|(id, label, _)| (id.to_string(), tr(&w, label).to_string())).collect(),
                    &crate::accent::load(),
                ),
                "eeprom-psu" => {
                    let psu = s.eeprom.is_some_and(|e| e.0);
                    choices(&w, "USB power", vec![("on".into(), tr(&w, "5 A supply: full USB power").into()), ("off".into(), tr(&w, "standard").into())], if psu { "on" } else { "off" });
                    w.set_choice_detail(tr(&w, "eeprom-psu-help"));
                }
                "eeprom-net" => {
                    let off = s.eeprom.is_some_and(|e| e.1);
                    choices(&w, "Boot network install", vec![("off".into(), tr(&w, "off").into()), ("on".into(), tr(&w, "standard").into())], if off { "off" } else { "on" });
                    w.set_choice_detail(tr(&w, "eeprom-net-help"));
                }
                "font" => choices(&w, "Console font", CONSOLE_FONTS.iter().map(|(f, c)| (f.to_string(), format!("{f}  ({c})"))).collect(), &s.console_font),
                "ntp" => apply(&worker, &weak, &last, "set-ntp", flip(r.on)),
                "i2c" | "spi" | "serial" => {
                    let name = if id == "serial" { "serial_hw" } else { id.as_str() };
                    apply(&worker, &weak, &last, "set-interface", json!({ "name": name, "enabled": !r.on }));
                }
                "password" => {
                    w.set_password_error("".into());
                    w.set_password_ssid(crate::account_name().into());
                    w.set_password_hidden(false);
                    w.set_password_purpose("account".into());
                    w.invoke_open_overlay("password".into());
                }
                "tone" => {
                    let weak2 = weak.clone();
                    worker.run(move |b| {
                        busy(&weak2, "playing");
                        let r = b.test_tone();
                        busy(&weak2, "");
                        if let Err(e) = r {
                            let _ = weak2.upgrade_in_event_loop(move |w| w.set_settings_error(w.invoke_say("failed".into(), e.into())));
                        }
                    });
                }
                "touchtest" => {
                    w.set_touch_points(ModelRc::new(VecModel::<Dot>::default()));
                    w.invoke_open_overlay("touchtest".into());
                }
                "keytest" => {
                    w.set_key_lines(ModelRc::new(VecModel::<SharedString>::default()));
                    w.invoke_open_overlay("keytest".into());
                }
                _ => {}
            }
            // A toggle flips `last` right away so a second press flips back.
            let mut l = last.lock().unwrap();
            match id.as_str() {
                "ntp" => l.ntp = !r.on,
                "i2c" => l.i2c = !r.on,
                "spi" => l.spi = !r.on,
                "serial" => l.serial = !r.on,
                _ => {}
            }
        });
    }

    {
        let (worker, weak, picking, last) = (worker.clone(), weak.clone(), picking.clone(), last.clone());
        crate::on_choice("settings", move |choice| {
            let choice = choice.to_string();
            let mut l = last.lock().unwrap();
            match picking.borrow().as_str() {
                "timezone" => {
                    l.timezone = choice.clone();
                    apply(&worker, &weak, &last, "set-timezone", json!({ "zone": choice }));
                }
                "keyboard" => {
                    l.keyboard = choice.clone();
                    let (layout, variant) = choice.split_once(' ').unwrap_or((&choice, ""));
                    let args = if variant.is_empty() { json!({ "layout": layout }) } else { json!({ "layout": layout, "variant": variant }) };
                    apply(&worker, &weak, &last, "set-keyboard", args);
                }
                "boot" => {
                    l.boot_home = choice == "home";
                    apply(&worker, &weak, &last, "set-boot-mode", json!({ "mode": choice }));
                }
                "ssh" => {
                    l.ssh = choice == "on";
                    apply(&worker, &weak, &last, "set-ssh", json!({ "enabled": choice == "on" }));
                }
                "fan" => {
                    l.fan = choice.clone();
                    apply(&worker, &weak, &last, "set-fan-curve", json!({ "preset": choice }));
                }
                "accent" => {
                    if let Some(w) = weak.upgrade() {
                        crate::accent::apply(&w, &choice);
                        if let Err(e) = crate::accent::save(&choice) {
                            eprintln!("flatline-home: accent: {e}");
                            w.set_settings_error(w.invoke_say("failed".into(), e.into()));
                        }
                    }
                    refresh(&worker, &weak, &last);
                }
                "eeprom-psu" | "eeprom-net" => {
                    let (key, on) = if picking.borrow().as_str() == "eeprom-psu" { ("psu-5a", choice == "on") } else { ("no-netinstall", choice == "off") };
                    apply(&worker, &weak, &last, "eeprom-set", json!({ "key": key, "on": on }));
                }
                "font" => {
                    l.console_font = choice.clone();
                    apply(&worker, &weak, &last, "set-console-font", json!({ "size": choice }));
                }
                _ => {}
            }
        });
    }

    {
        let (worker, weak, last) = (worker.clone(), weak.clone(), last.clone());
        window.on_account_password(move |pw| {
            // Never logged; only handed to the helper, which passes it to chpasswd on stdin.
            last.lock().unwrap().password_state = "P".into();
            apply(&worker, &weak, &last, "set-password", json!({ "password": pw.as_str() }));
        });
    }

    {
        let weak = weak.clone();
        window.on_touched(move |x, y| {
            let Some(w) = weak.upgrade() else { return };
            let model = w.get_touch_points();
            if let Some(v) = model.as_any().downcast_ref::<VecModel<Dot>>() {
                if v.row_count() < 3000 {
                    v.push(Dot { x, y });
                }
            }
        });
    }

    {
        let weak = weak.clone();
        let last_was_start = Rc::new(RefCell::new(false));
        window.on_key_tested(move |e| {
            let Some(w) = weak.upgrade() else { return };
            let is_start = e.text.as_str() == "\u{f730}";
            if is_start && *last_was_start.borrow() {
                w.invoke_open_overlay("".into());
                *last_was_start.borrow_mut() = false;
                return;
            }
            *last_was_start.borrow_mut() = is_start;
            let name = key_name(e.text.as_str());
            let codes: Vec<String> = e.text.chars().map(|c| format!("U+{:04X}", c as u32)).collect();
            let mods = [(e.modifiers.control, "Ctrl+"), (e.modifiers.alt, "Alt+"), (e.modifiers.shift, "Shift+")]
                .iter()
                .filter(|(on, _)| *on)
                .map(|(_, m)| *m)
                .collect::<String>();
            let line: SharedString = format!("{mods}{name}   {}", codes.join(" ")).into();
            let model = w.get_key_lines();
            if let Some(v) = model.as_any().downcast_ref::<VecModel<SharedString>>() {
                v.insert(0, line);
                if v.row_count() > 12 {
                    v.remove(12);
                }
            }
        });
    }
}

/// Readable name for a key event's text (Slint puts special keys in the private-use area).
pub fn key_name(text: &str) -> String {
    match text {
        "\u{f700}" => "Up".into(),
        "\u{f701}" => "Down".into(),
        "\u{f702}" => "Left".into(),
        "\u{f703}" => "Right".into(),
        "\u{f730}" => "Pause (Start)".into(),
        "\u{0}" => "unmapped (Select = SysRq)".into(),
        "\n" | "\r" => "Enter".into(),
        "\u{1b}" => "Esc".into(),
        "\t" => "Tab".into(),
        "\u{8}" | "\u{7f}" => "Backspace".into(),
        " " => "Space".into(),
        t if t.chars().all(|c| !c.is_control() && !('\u{f700}'..='\u{f8ff}').contains(&c)) => format!("'{t}'"),
        t => {
            let c = t.chars().next().unwrap_or('\0') as u32;
            if (0xf704..=0xf70f).contains(&c) {
                format!("F{}", c - 0xf704 + 1)
            } else {
                "special".into()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::key_name;

    #[test]
    fn names_device_buttons() {
        assert_eq!(key_name("\u{f730}"), "Pause (Start)");
        assert_eq!(key_name("\u{0}"), "unmapped (Select = SysRq)");
        assert_eq!(key_name("a"), "'a'");
        assert_eq!(key_name("\u{f704}"), "F1");
        assert_eq!(key_name("\u{f70d}"), "F10");
        assert_eq!(key_name("\u{f701}"), "Down");
    }
}

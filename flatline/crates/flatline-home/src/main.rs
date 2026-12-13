//! flatline-home: the screen the PocketTerm35 shows at power-on.
//!
//! Phase 0: six tiles, keyboard focus, and the two display paths (a window, or KMS on the device).
//!
//! Exit codes are a contract with flatline-session, see `flatline_core::HomeExit`.

use std::cell::RefCell;
use std::process::ExitCode;
use std::rc::Rc;
use std::time::Duration;

use flatline_core::{move_focus, Direction, HomeExit, LinuxBackend, MockBackend, PowerAction, SystemBackend};
use slint::{ComponentHandle, Model, SharedString, Timer, TimerMode};

slint::include_modules!();

mod accent;
mod apps;
mod disks;
mod dogma;
mod dogma_radio;
mod files;
mod gamepad;
mod network;
mod bluetooth;
mod log;
mod services;
mod settings;
mod tool;
mod updates;

/// Tile ids in screen order. Titles live in ui/home.slint (translatable with @tr).
const TZ_CHOICES: usize = flatline_core::system::TIMEZONES.len() + 1;
const TILES: [&str; 6] = ["apps", "network", "display", "desktop", "files", "system"];
const COLUMNS: usize = 3;

const USAGE: &str = "\
flatline-home [--mock] [--self-test] [--snapshot FILE.png] [--net-dump] [--bt-dump [SECS]] [--dogma-dump [LINES]] [--dogma-radio real|synthetic] [--hotspot show|on|off|uplink auto|lan|usb] [--version]

  --mock       use fixed data instead of reading the system
  --self-test  open the screen, run the event loop for a moment, then exit 0
  --snapshot   with --self-test: save what was rendered as a PNG before exiting
  --net-dump   print what the Network screen would show (read-only) and exit;
               put --mock first to use the fixed data
  --bt-dump    print the Bluetooth adapter and devices; with SECS, search that long first
  --dogma-dump read the Dogma deck (route, contract, status; LINES of the live stream), read-only
  --dogma-radio start the own radio (dogma + dogma-web on loopback; synthetic: no SDR needed),
             dump it, move its dial, stop it and check nothing is left running
               (as the Bluetooth app does: pairable only while searching)
  --hotspot    show, turn on or turn off Network › Hotspot (as the screen does), or choose
               where its internet comes from; the password is never printed, only its length
  --version    print the version and the display backends built in

The display backend is chosen with SLINT_BACKEND (winit, linuxkms, linuxkms-software, ...).
Without it, a Linux session with no WAYLAND_DISPLAY or DISPLAY uses linuxkms.";

/// On the device there is no compositor: draw straight to KMS unless the user chose otherwise.
fn select_backend() -> Result<(), slint::PlatformError> {
    #[cfg(target_os = "linux")]
    {
        let has = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
        if !has("SLINT_BACKEND") && !has("WAYLAND_DISPLAY") && !has("DISPLAY") {
            return slint::BackendSelector::new()
                .backend_name("linuxkms".into())
                .select();
        }
    }
    Ok(())
}

/// English by default (the user's choice, 2026-12-10). FLATLINE_LANG=es selects the bundled
/// Spanish translation. The System screen will make this a setting.
fn select_language() {
    let lang = std::env::var("FLATLINE_LANG").unwrap_or_else(|_| "en".into());
    let lang = if lang.starts_with("en") { "" } else { lang.split(['_', '.']).next().unwrap_or("es") };
    if let Err(err) = slint::select_bundled_translation(lang) {
        eprintln!("flatline-home: language {lang:?} not available ({err}); showing English");
    }
}

type ScreenHook = Box<dyn Fn(&str)>;

thread_local! {
    static SCREEN_HOOKS: RefCell<Vec<ScreenHook>> = RefCell::new(Vec::new());
}

type ChoiceHook = Box<dyn Fn(&str)>;

thread_local! {
    static CHOICE_HOOKS: RefCell<Vec<(&'static str, ChoiceHook)>> = RefCell::new(Vec::new());
    static CHOICE_OWNER: std::cell::Cell<&'static str> = const { std::cell::Cell::new("") };
}

/// A per-user settings file: $XDG_CONFIG_HOME/flatline/<name> (~/.config when unset).
pub fn config_path(name: &str) -> std::path::PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))
        .unwrap_or_else(std::env::temp_dir)
        .join("flatline")
        .join(name)
}

/// The "choice" overlay is shared (Settings pickers, the hotspot confirmation): each opener says
/// it owns the next pick, and only that owner's hook gets it.
pub fn on_choice(owner: &'static str, f: impl Fn(&str) + 'static) {
    CHOICE_HOOKS.with(|h| h.borrow_mut().push((owner, Box::new(f))));
}

pub fn choice_owner(owner: &'static str) {
    CHOICE_OWNER.with(|o| o.set(owner));
}

fn wire_choices(window: &HomeWindow) {
    window.on_choice_picked(|choice| {
        let owner = CHOICE_OWNER.with(|o| o.replace(""));
        CHOICE_HOOKS.with(|h| {
            if let Some((_, f)) = h.borrow().iter().find(|(o, _)| *o == owner) {
                f(&choice);
            }
        });
    });
}

/// Run `f` whenever the shown screen changes. Slint keeps one handler per callback, so modules
/// register here instead of calling on_screen_changed (which would replace each other's).
pub fn on_screen(f: impl Fn(&str) + 'static) {
    SCREEN_HOOKS.with(|h| h.borrow_mut().push(Box::new(f)));
}

/// The account home runs as (systemd sets USER from User=), for texts like "ssh <user>@host".
pub fn account_name() -> String {
    std::env::var("USER").ok().filter(|u| !u.is_empty()).unwrap_or_else(|| "pi".into())
}

/// Where pocketterm-keys (pocketterm35 post-boot) writes the volume: "35" or "muted 35".
pub const VOLUME_STATE: &str = "/run/pocketterm-keys/volume";

/// Parse VOLUME_STATE: (level, muted).
pub fn parse_volume(text: &str) -> Option<(i32, bool)> {
    let mut words = text.split_whitespace();
    let first = words.next()?;
    if first == "muted" {
        Some((words.next()?.parse().ok()?, true))
    } else {
        Some((first.parse().ok()?, false))
    }
}

/// Where pocketterm-keys writes the backlight level the keyboard reports: "1".."10".
pub const BRIGHTNESS_STATE: &str = "/run/pocketterm-keys/brightness";

/// Parse BRIGHTNESS_STATE: 1..=10.
pub fn parse_brightness(text: &str) -> Option<i32> {
    text.trim().parse().ok().filter(|n| (1..=10).contains(n))
}

/// FIFO read by pocketterm-keys: "off" / "on" turn the panel backlight off and on through the keyboard.
pub const SCREEN_FIFO: &str = "/run/pocketterm-keys/screen";

/// Ask the keyboard to switch the backlight. Nothing happens when pocketterm-keys is not there
/// (no reader on the FIFO): the black screen alone is the fallback.
fn request_screen(on: bool) {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        const O_NONBLOCK: i32 = 0o4000; // Linux, arm64 and x86-64
        let file = std::fs::OpenOptions::new().write(true).custom_flags(O_NONBLOCK).open(SCREEN_FIFO);
        match file.and_then(|mut f| f.write_all(if on { b"on\n" } else { b"off\n" })) {
            Ok(()) => eprintln!("flatline-home: backlight {}", if on { "on" } else { "off" }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => eprintln!("flatline-home: {SCREEN_FIFO}: {e}"),
        }
    }
    #[cfg(not(unix))]
    let _ = on;
}

/// Backlight off while the screen is black, on again when it wakes.
fn screen_link(window: &HomeWindow) -> Timer {
    let timer = Timer::default();
    let weak = window.as_weak();
    let was_blank = std::cell::Cell::new(false);
    timer.start(TimerMode::Repeated, Duration::from_millis(100), move || {
        let Some(w) = weak.upgrade() else { return };
        let blank = w.get_blank();
        if blank != was_blank.get() {
            was_blank.set(blank);
            request_screen(!blank);
        }
    });
    timer
}

/// Show the brightness for 1.5 s whenever BRIGHTNESS_STATE changes (Fn+- / Fn+= on the keyboard).
fn brightness_overlay(window: &HomeWindow) -> Timer {
    let timer = Timer::default();
    let weak = window.as_weak();
    let seen = std::fs::metadata(BRIGHTNESS_STATE).and_then(|m| m.modified()).ok();
    let state = std::cell::RefCell::new((seen, None::<std::time::Instant>));
    timer.start(TimerMode::Repeated, Duration::from_millis(200), move || {
        let Some(w) = weak.upgrade() else { return };
        let mut st = state.borrow_mut();
        let modified = std::fs::metadata(BRIGHTNESS_STATE).and_then(|m| m.modified()).ok();
        if modified.is_some() && modified != st.0 {
            st.0 = modified;
            if let Some(level) = std::fs::read_to_string(BRIGHTNESS_STATE).ok().as_deref().and_then(parse_brightness) {
                w.set_brightness_level(level);
                w.set_blank(false);
                w.invoke_activity();
                st.1 = Some(std::time::Instant::now());
            }
        }
        if st.1.is_some_and(|t| t.elapsed() > Duration::from_millis(1500)) {
            st.1 = None;
            w.set_brightness_level(-1);
        }
    });
    timer
}

/// Show the volume for 1.5 s whenever VOLUME_STATE changes.
fn volume_overlay(window: &HomeWindow) -> Timer {
    let timer = Timer::default();
    let weak = window.as_weak();
    let seen = std::fs::metadata(VOLUME_STATE).and_then(|m| m.modified()).ok();
    let state = std::cell::RefCell::new((seen, None::<std::time::Instant>));
    timer.start(TimerMode::Repeated, Duration::from_millis(200), move || {
        let Some(w) = weak.upgrade() else { return };
        let mut st = state.borrow_mut();
        let modified = std::fs::metadata(VOLUME_STATE).and_then(|m| m.modified()).ok();
        if modified.is_some() && modified != st.0 {
            st.0 = modified;
            if let Some((level, muted)) = std::fs::read_to_string(VOLUME_STATE).ok().as_deref().and_then(parse_volume) {
                w.set_volume_level(level.clamp(0, 100));
                w.set_volume_muted(muted);
                w.set_blank(false);
                w.invoke_activity();
                st.1 = Some(std::time::Instant::now());
            }
        }
        if st.1.is_some_and(|t| t.elapsed() > Duration::from_millis(1500)) {
            st.1 = None;
            w.set_volume_level(-1);
        }
    });
    timer
}

/// Black screen after FLATLINE_BLANK_MINUTES (default 5, 0 = never) without keys or touches.
fn idle(window: &HomeWindow) -> Timer {
    let minutes: u64 = std::env::var("FLATLINE_BLANK_MINUTES").ok().and_then(|v| v.parse().ok()).unwrap_or(5);
    let last = Rc::new(std::cell::Cell::new(std::time::Instant::now()));
    {
        let last = last.clone();
        window.on_activity(move || last.set(std::time::Instant::now()));
    }
    let timer = Timer::default();
    if minutes > 0 {
        let weak = window.as_weak();
        timer.start(TimerMode::Repeated, Duration::from_secs(10), move || {
            let Some(w) = weak.upgrade() else { return };
            if !w.get_blank() && last.get().elapsed() >= Duration::from_secs(minutes * 60) {
                eprintln!("flatline-home: idle for {minutes} min; screen black");
                w.set_blank(true);
            }
        });
    }
    timer
}

fn clock_text() -> SharedString {
    chrono::Local::now().format("%H:%M").to_string().into()
}

fn save_snapshot(window: &HomeWindow, path: &str) -> Result<(), Box<dyn std::error::Error>> {
    let buffer = window.window().take_snapshot()?;
    let file = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut encoder = png::Encoder::new(file, buffer.width(), buffer.height());
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header()?.write_image_data(buffer.as_bytes())?;
    Ok(())
}

fn press(window: &HomeWindow, text: impl Into<SharedString>) {
    let text: SharedString = text.into();
    let w = window.window();
    w.dispatch_event(slint::platform::WindowEvent::KeyPressed { text: text.clone() });
    w.dispatch_event(slint::platform::WindowEvent::KeyReleased { text });
}

/// Drive the real key handling and check where it lands. Never confirms a power action.
/// With a snapshot path X.png, also saves X-power.png, X-confirm.png and X-help.png.
fn self_test_steps(window: &HomeWindow, snapshot: Option<&str>) -> Result<(), (i32, String)> {
    use slint::platform::Key;
    let shot = |suffix: &str| -> Result<(), (i32, String)> {
        let Some(path) = snapshot else { return Ok(()) };
        let path = if suffix.is_empty() {
            path.to_owned()
        } else {
            path.replace(".png", &format!("-{suffix}.png"))
        };
        save_snapshot(window, &path).map_err(|e| (3, format!("snapshot {path}: {e}")))?;
        println!("flatline-home: snapshot saved to {path}");
        Ok(())
    };
    let check = |ok: bool, code: i32, what: String| if ok { println!("flatline-home: {what} ok"); Ok(()) } else { Err((code, what)) };

    // Right then Down must land on tile 5 (index 4).
    press(window, Key::RightArrow);
    press(window, Key::DownArrow);
    check(window.get_focused_index() == 4, 4, format!("focus Right, Down -> tile 5 (got index {})", window.get_focused_index()))?;
    shot("")?;

    // Button A on tile 5 opens Files; B at the top of home goes back.
    press(window, "a");
    check(window.get_screen() == "files", 5, format!("button A on Files -> {:?}", window.get_screen()))?;
    press(window, "b");
    check(window.get_screen() == "home" && window.get_focused_index() == 4, 5, "B at the top of Files goes back to Home".into())?;

    // Start opens the power menu; Down + A on "Restart" asks to confirm, with Cancel focused.
    press(window, Key::Pause);
    check(window.get_overlay() == "power", 6, format!("Start -> power menu (overlay {:?})", window.get_overlay()))?;
    shot("power")?;
    press(window, Key::DownArrow);
    press(window, "a");
    check(window.get_overlay() == "confirm-reboot", 6, format!("Restart -> confirmation (overlay {:?})", window.get_overlay()))?;
    shot("confirm")?;
    // B goes back to the menu, B again closes it. Nothing is confirmed.
    press(window, "b");
    check(window.get_overlay() == "power", 6, "B in the confirmation -> back to the menu".into())?;
    press(window, Key::Escape);
    check(window.get_overlay().is_empty(), 6, "Esc closes the power menu".into())?;

    // Keys must reach the tiles again after an overlay closes.
    press(window, Key::LeftArrow);
    check(window.get_focused_index() == 3, 6, format!("focus back on the tiles (got index {})", window.get_focused_index()))?;

    // Select opens the help, any key closes it.
    press(window, Key::SysReq);
    check(window.get_overlay() == "help", 7, "Select -> help".into())?;
    shot("help")?;
    press(window, "x");
    check(window.get_overlay().is_empty(), 7, "any key closes the help".into())?;
    // Volume keys arrive as U+0000 (unmapped in Slint): they must not open the help.
    press(window, "\u{0}");
    check(window.get_overlay().is_empty(), 7, "an unmapped key (volume) does not open the help".into())?;
    // Select, as src/gamepad.rs replays it.
    press(window, Key::SysReq);
    check(window.get_overlay() == "help", 7, "Select (SysReq) -> help".into())?;
    press(window, "b");
    press(window, Key::F10);
    check(window.get_overlay() == "power", 7, "F10 -> power menu".into())?;
    press(window, Key::F10);
    check(window.get_overlay().is_empty(), 7, "F10 again closes it".into())?;
    Ok(())
}

/// Names in the Files list, in order.
fn file_names(w: &HomeWindow) -> Vec<String> {
    (0..w.get_files_rows().row_count()).filter_map(|i| w.get_files_rows().row_data(i)).map(|r| r.name.to_string()).collect()
}

/// The mock home folder that src/files.rs makes for --mock.
fn mock_home() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("flatline-files-mock-{}", std::process::id())).join("home")
}

fn shot(window: &HomeWindow, snapshot: Option<&str>, suffix: &str) -> Result<(), (i32, String)> {
    let Some(path) = snapshot else { return Ok(()) };
    let path = path.replace(".png", &format!("-{suffix}.png"));
    save_snapshot(window, &path).map_err(|e| (3, format!("snapshot {path}: {e}")))?;
    println!("flatline-home: snapshot saved to {path}");
    Ok(())
}

fn type_text(window: &HomeWindow, text: &str) {
    for c in text.chars() {
        press(window, c.to_string());
    }
}

/// The Network screen against the mock backend, in stages: worker results arrive asynchronously.
fn network_self_test(weak: slint::Weak<HomeWindow>, snapshot: Option<String>, failed: Rc<RefCell<i32>>) {
    use slint::platform::Key;
    type Step = Box<dyn FnOnce(&HomeWindow, Option<&str>) -> Result<(), (i32, String)>>;
    let ok = |cond: bool, what: String| -> Result<(), (i32, String)> {
        if cond {
            println!("flatline-home: {what} ok");
            Ok(())
        } else {
            Err((8, what))
        }
    };
    let row = |w: &HomeWindow, i: usize| w.get_networks().row_data(i);
    // (delay before the step in ms, step)
    let steps: Vec<(u64, Step)> = vec![
        (0, Box::new(move |w, _| {
            press(w, "2");
            ok(w.get_screen() == "network", "key 2 -> Network screen".into())
        })),
        (4500, Box::new(move |w, snap| {
            ok(w.get_networks().row_count() == 4, format!("Wi-Fi list has 4 networks (got {})", w.get_networks().row_count()))?;
            shot(w, snap, "network")?;
            for _ in 0..4 {
                press(w, Key::DownArrow);
            }
            press(w, "a");
            ok(w.get_overlay() == "password" && w.get_password_ssid() == "Neighbor-2G", format!("A on a new WPA2 network asks for the password (overlay {:?})", w.get_overlay()))?;
            shot(w, snap, "password")?;
            // Letters type in the field, they are not buttons here.
            type_text(w, "abc");
            press(w, Key::Return);
            Ok(())
        })),
        (1500, Box::new(move |w, snap| {
            ok(w.get_overlay() == "password" && !w.get_password_error().is_empty(), "a refused password asks again with an error".into())?;
            shot(w, snap, "password-wrong")?;
            type_text(w, "longenough");
            press(w, Key::Return);
            Ok(())
        })),
        (1500, Box::new(move |w, _| {
            ok(row(w, 2).is_some_and(|r| r.active && r.saved), "connected to Neighbor-2G, and it is saved now".into())?;
            press(w, Key::UpArrow);
            press(w, "y");
            ok(w.get_overlay() == "forget" && w.get_forget_target().ssid == "HomeNet-5G", "Y on a saved network asks to forget it".into())
        })),
        (300, Box::new(move |w, snap| {
            shot(w, snap, "forget")?;
            press(w, Key::DownArrow);
            press(w, "a");
            Ok(())
        })),
        (1500, Box::new(move |w, _| {
            ok(row(w, 1).is_some_and(|r| !r.saved), "HomeNet-5G forgotten".into())?;
            press(w, "x");
            Ok(())
        })),
        (1000, Box::new(move |w, snap| {
            ok(w.get_overlay() == "details", "X opens the details".into())?;
            shot(w, snap, "details")?;
            press(w, "b");
            press(w, "r");
            ok(w.get_overlay().is_empty(), "details closed".into())?;
            shot(w, snap, "ethernet")?;
            press(w, "r");
            shot(w, snap, "device")?;
            press(w, "l");
            press(w, "l");
            press(w, Key::Escape);
            ok(w.get_screen() == "home", "Esc goes back to Home".into())
        })),
        // System: About, Settings (a toggle and a picker), Diagnostics (touch and key tests)
        (300, Box::new(move |w, _| {
            press(w, "6");
            ok(w.get_screen() == "system", "key 6 -> System screen".into())
        })),
        (800, Box::new(move |w, snap| {
            ok(w.get_settings_rows().row_count() == 10, format!("About has 10 lines (got {})", w.get_settings_rows().row_count()))?;
            shot(w, snap, "system-about")?;
            press(w, "r");
            Ok(())
        })),
        (800, Box::new(move |w, snap| {
            let n = w.get_settings_rows().row_count();
            ok(n == 12 && w.get_settings_tab_index() == 1, format!("R -> Settings tab with 12 rows (got {n})"))?;
            shot(w, snap, "system-settings")?;
            press(w, Key::DownArrow);
            press(w, "a");
            Ok(())
        })),
        (800, Box::new(move |w, _| {
            ok(w.get_settings_rows().row_data(1).is_some_and(|r| r.id == "ntp" && !r.on), "A on Network time turns it off".into())?;
            press(w, Key::UpArrow);
            press(w, "a");
            ok(w.get_overlay() == "choice" && w.get_choice_items().row_count() == TZ_CHOICES, "A on Time zone opens the picker".into())
        })),
        (300, Box::new(move |w, snap| {
            shot(w, snap, "system-timezone")?;
            press(w, Key::DownArrow);
            press(w, "a");
            Ok(())
        })),
        (800, Box::new(move |w, _| {
            ok(w.get_overlay().is_empty() && w.get_settings_rows().row_data(0).is_some_and(|r| r.value == "America/Cancun"), "picked America/Cancun".into())?;
            ok(w.get_settings_rows().row_data(5).is_some_and(|r| r.id == "fan" && r.value == "cool"), "Fan curve row shows cool".into())?;
            for _ in 0..5 {
                press(w, Key::DownArrow);
            }
            press(w, "a");
            ok(w.get_overlay() == "choice" && w.get_choice_items().row_count() == 5 && w.get_choice_current() == 2, format!("A on Fan curve opens 4 presets + cancel on cool (overlay {:?}, items {}, current {}, heading {:?})", w.get_overlay(), w.get_choice_items().row_count(), w.get_choice_current(), w.get_choice_heading()))
        })),
        (300, Box::new(move |w, snap| {
            shot(w, snap, "system-fan")?;
            press(w, Key::DownArrow);
            press(w, "a");
            Ok(())
        })),
        (800, Box::new(move |w, _| {
            ok(w.get_overlay().is_empty() && w.get_settings_rows().row_data(5).is_some_and(|r| r.value == "max"), "picked the max fan preset".into())?;
            // EEPROM: Waveshare's USB power fix, explained in the picker
            press(w, Key::DownArrow);
            press(w, Key::DownArrow);
            press(w, "a");
            ok(
                w.get_overlay() == "choice" && w.get_choice_items().row_count() == 3 && w.get_choice_current() == 1 && w.get_choice_detail().contains("5 A"),
                format!("A on USB power: 5 A / standard / Cancel, on standard, with the symptom (detail {:?})", w.get_choice_detail()),
            )
        })),
        (300, Box::new(move |w, snap| {
            shot(w, snap, "system-eeprom")?;
            press(w, Key::UpArrow);
            press(w, "a");
            Ok(())
        })),
        (800, Box::new(move |w, _| {
            ok(w.get_settings_rows().row_data(7).is_some_and(|r| r.id == "eeprom-psu" && r.value == "5 A supply"), "the helper staged PSU_MAX_CURRENT=5000".into())?;
            ok(w.get_settings_rows().row_data(8).is_some_and(|r| r.id == "eeprom-net" && r.value == "standard"), "the other fix is untouched".into())?;
            press(w, "r");
            Ok(())
        })),
        (500, Box::new(move |w, snap| {
            ok(w.get_settings_rows().row_count() == 2, "Diagnostics tab".into())?;
            shot(w, snap, "system-diagnostics")?;
            press(w, Key::DownArrow);
            press(w, "a");
            ok(w.get_overlay() == "keytest", "key test open".into())?;
            press(w, "x");
            press(w, Key::Pause);
            press(w, "\u{0}");
            ok(w.get_key_lines().row_count() == 3 && w.get_overlay() == "keytest", "key test lists keys, Start once does not close".into())?;
            shot(w, snap, "keytest")?;
            press(w, Key::Pause);
            press(w, Key::Pause);
            ok(w.get_overlay().is_empty(), "Start twice closes the key test".into())?;
            press(w, Key::Escape);
            press(w, "3");
            ok(w.get_screen() == "display", "key 3 -> Display & sound".into())
        })),
        (800, Box::new(move |w, snap| {
            ok(w.get_settings_rows().row_count() == 6, "Display & sound has 6 rows (volume and brightness included)".into())?;
            shot(w, snap, "display")?;
            // Accent color: pick cyan, see it applied and saved, then back to pink
            press(w, Key::DownArrow);
            press(w, "a");
            ok(
                w.get_overlay() == "choice" && w.get_choice_items().row_count() == accent::ACCENTS.len() + 1 && w.get_choice_current() == 0,
                format!("A on Accent color opens the colors + Cancel on pink (items {})", w.get_choice_items().row_count()),
            )?;
            press(w, Key::DownArrow);
            press(w, "a");
            Ok(())
        })),
        (600, Box::new(move |w, snap| {
            let neon = w.global::<Theme>().get_neon();
            ok((neon.red(), neon.green(), neon.blue()) == (0x22, 0xd3, 0xee), format!("cyan is applied live (neon {neon:?})"))?;
            ok(accent::load() == "cyan", "and saved for the next start".into())?;
            ok(w.get_settings_rows().row_data(1).is_some_and(|r| r.id == "accent" && r.value == "Cyan"), "the row shows Cyan".into())?;
            shot(w, snap, "display-accent-cyan")?;
            press(w, "a");
            ok(w.get_choice_current() == 1, "the picker opens on cyan".into())?;
            shot(w, snap, "display-accent")?;
            press(w, Key::UpArrow);
            press(w, "a");
            Ok(())
        })),
        (600, Box::new(move |w, _| {
            let neon = w.global::<Theme>().get_neon();
            ok(accent::load() == "pink" && neon.red() == 0xff && neon.green() == 0x2f, "back to pink".into())?;
            press(w, "b");
            ok(w.get_screen() == "home", "B goes back to Home".into())
        })),
        // Files, on the mock tree (src/files.rs): folders, copy + paste, new folder, rename,
        // delete with confirmation, the USB tab. Each change is checked on disk too.
        (300, Box::new(move |w, snap| {
            press(w, "5");
            ok(w.get_screen() == "files", "key 5 -> Files".into())?;
            let names = file_names(w);
            ok(names == ["Documents", "Downloads", "Music", "Videos", "photo.jpg"], format!("home listing, hidden files hidden (got {names:?})"))?;
            ok(w.get_files_roots().row_count() == 2, "tabs: Home and the mock USB".into())?;
            shot(w, snap, "files")?;
            press(w, Key::DownArrow);
            press(w, Key::DownArrow);
            press(w, "a");
            press(w, "a");
            let names = file_names(w);
            ok(names == ["neon rain.mp3", "night drive.mp3"] && w.get_files_path() == "~/Music/Synthwave", format!("A, A -> ~/Music/Synthwave (got {names:?} in {:?})", w.get_files_path()))?;
            press(w, "x");
            ok(w.get_files_mode() == "menu", "X opens the actions".into())?;
            shot(w, snap, "files-menu")?;
            press(w, "a");
            ok(w.get_files_clipboard().contains("neon rain.mp3"), format!("Copy puts it on the clipboard ({:?})", w.get_files_clipboard()))?;
            press(w, "b");
            press(w, "b");
            ok(w.get_files_path() == "~/" && w.get_files_current() == 2, format!("B, B -> home with Music selected (current {})", w.get_files_current()))?;
            press(w, "x");
            press(w, Key::DownArrow);
            press(w, Key::DownArrow);
            press(w, "a");
            Ok(())
        })),
        (600, Box::new(move |w, _| {
            ok(file_names(w).iter().any(|n| n == "neon rain.mp3") && mock_home().join("neon rain.mp3").is_file(), format!("Paste copied the file home (status {:?})", w.get_files_status()))?;
            ok(mock_home().join("Music/Synthwave/neon rain.mp3").is_file(), "copy leaves the original".into())?;
            press(w, "x");
            for _ in 0..4 {
                press(w, Key::DownArrow);
            }
            press(w, "a");
            ok(w.get_files_mode() == "name", "New folder asks for a name".into())?;
            for c in ["A", "l", "b", "u", "m", "s"] {
                press(w, c);
            }
            press(w, Key::Return);
            ok(mock_home().join("Albums").is_dir() && w.get_files_mode() == "list", format!("typed Albums + Enter makes the folder (status {:?})", w.get_files_status()))?;
            let cur = w.get_files_rows().row_data(w.get_files_current() as usize).map(|r| r.name.to_string()).unwrap_or_default();
            ok(cur == "Albums", format!("focus on the new folder (got {cur:?})"))?;
            press(w, "x");
            for _ in 0..3 {
                press(w, Key::DownArrow);
            }
            press(w, "a");
            ok(w.get_files_mode() == "name" && w.get_files_name_text() == "Albums", "Rename starts from the old name".into())?;
            for c in ["M", "i", "x", "e", "s"] {
                press(w, c);
            }
            press(w, Key::Return);
            ok(mock_home().join("Mixes").is_dir() && !mock_home().join("Albums").exists(), format!("renamed to Mixes (status {:?})", w.get_files_status()))?;
            press(w, "x");
            for _ in 0..5 {
                press(w, Key::DownArrow);
            }
            press(w, "a");
            ok(w.get_files_mode() == "confirm", "Delete asks first".into())?;
            Ok(())
        })),
        (300, Box::new(move |w, snap| {
            shot(w, snap, "files-delete")?;
            press(w, "b");
            ok(w.get_files_mode() == "list" && mock_home().join("Mixes").is_dir(), "B keeps it".into())?;
            press(w, "x");
            for _ in 0..5 {
                press(w, Key::DownArrow);
            }
            press(w, "a");
            press(w, "a");
            Ok(())
        })),
        (600, Box::new(move |w, _| {
            ok(!mock_home().join("Mixes").exists() && !file_names(w).iter().any(|n| n == "Mixes"), format!("A deletes it (status {:?})", w.get_files_status()))?;
            press(w, "r");
            Ok(())
        })),
        (300, Box::new(move |w, _| {
            let names = file_names(w);
            ok(w.get_files_root_index() == 1 && names == ["backup", "readme.txt"], format!("R -> the USB tab (got {names:?})"))?;
            press(w, "b");
            ok(w.get_screen() == "home", "B at the top of the drive -> Home".into())
        })),
        // Apps: launcher and each internal app
        (300, Box::new(move |w, snap| {
            press(w, "1");
            ok(w.get_screen() == "apps" && w.get_apps().row_count() == 14, "key 1 -> Apps launcher with 14 apps".into())?;
            shot(w, snap, "apps")?;
            press(w, Key::RightArrow);
            press(w, "a");
            ok(w.get_screen() == "calc", "A on Calculator".into())?;
            type_text(w, "12+3*2");
            press(w, Key::Return);
            ok(w.get_calc_result() == "18", format!("12+3*2 = 18 (got {:?})", w.get_calc_result()))?;
            press(w, "*");
            type_text(w, "(1/0)");
            shot(w, snap, "calc")?;
            press(w, Key::Return);
            ok(w.get_calc_result() == "Error", "division by zero shows Error".into())?;
            press(w, "b");
            press(w, Key::RightArrow);
            press(w, "a");
            ok(w.get_screen() == "clock", "A on Clock".into())
        })),
        (300, Box::new(move |w, snap| {
            ok(!w.get_clock_time().is_empty(), "the clock shows the time at once".into())?;
            shot(w, snap, "clock")?;
            press(w, "r");
            press(w, "a");
            Ok(())
        })),
        (1300, Box::new(move |w, snap| {
            press(w, "x");
            shot(w, snap, "stopwatch")?;
            press(w, "a");
            press(w, "r");
            ok(w.get_clock_tab() == 2, "R -> Timer tab".into())?;
            shot(w, snap, "timer")?;
            press(w, "b");
            press(w, Key::RightArrow);
            press(w, "a");
            let year = chrono::Local::now().format("%Y").to_string();
            ok(w.get_screen() == "calendar" && w.get_cal_month().title.contains(&year), "Calendar opens on this month".into())?;
            press(w, Key::RightArrow);
            ok(w.get_cal_month().today == 0, "next month has no today".into())?;
            press(w, "a");
            ok(w.get_cal_month().today > 0, "A goes back to today".into())?;
            shot(w, snap, "calendar")?;
            press(w, "b");
            press(w, Key::DownArrow);
            press(w, Key::LeftArrow);
            press(w, Key::LeftArrow);
            press(w, Key::LeftArrow);
            press(w, "a");
            ok(w.get_screen() == "notes", "A on Notes".into())?;
            type_text(w, "buy coffee");
            Ok(())
        })),
        (300, Box::new(move |w, snap| {
            shot(w, snap, "notes")?;
            press(w, Key::Escape);
            let saved = std::fs::read_to_string(apps::notes_path()).unwrap_or_default();
            ok(w.get_screen() == "apps" && saved.contains("buy coffee"), format!("Esc saves the notes to {}", apps::notes_path().display()))?;
            press(w, Key::RightArrow);
            press(w, "a");
            ok(w.get_screen() == "monitor", "A on Monitor".into())
        })),
        (2300, Box::new(move |w, snap| {
            ok(w.get_monitor_data().temp == "58.4 C", format!("Monitor shows the sample (temp {:?})", w.get_monitor_data().temp))?;
            shot(w, snap, "monitor")?;
            // Disks (src/disks.rs) against MOCK_LSBLK and the mock helper
            press(w, "b");
            press(w, Key::RightArrow);
            press(w, "a");
            ok(w.get_screen() == "disks" && w.get_tool_rows().row_count() == 6, format!("Right, A -> Disks with 2 disks + 4 partitions (rows {})", w.get_tool_rows().row_count()))?;
            shot(w, snap, "disks")?;
            for _ in 0..3 {
                press(w, Key::DownArrow);
            }
            press(w, "x");
            ok(w.get_tool_mode() == "menu" && w.get_tool_menu().row_count() == 3, "X on the USB SSD: Health, Read speed, Cancel".into())?;
            shot(w, snap, "disks-menu")?;
            press(w, "a");
            Ok(())
        })),
        (400, Box::new(move |w, snap| {
            let lines: Vec<ReportLine> = (0..w.get_tool_report_lines().row_count()).filter_map(|i| w.get_tool_report_lines().row_data(i)).collect();
            let bad: Vec<String> = lines.iter().filter(|l| l.bad).map(|l| l.key.to_string()).collect();
            ok(w.get_tool_mode() == "report" && w.get_tool_report_verdict_kind() == "ok" && bad == ["Reallocated sectors"], format!("SMART report: passed, reallocated sectors in red (bad {bad:?}, status {:?})", w.get_tool_status()))?;
            shot(w, snap, "disks-smart")?;
            press(w, "b");
            press(w, Key::DownArrow);
            press(w, "x");
            press(w, "a");
            Ok(())
        })),
        (400, Box::new(move |w, snap| {
            ok(w.get_tool_mode() == "report" && w.get_tool_report_verdict_kind() == "ok" && w.get_tool_report_text().contains("clean"), format!("fs check of sda1: clean (status {:?})", w.get_tool_status()))?;
            shot(w, snap, "disks-fsck")?;
            press(w, "b");
            for _ in 0..3 {
                press(w, Key::UpArrow);
            }
            press(w, "x");
            press(w, "a");
            Ok(())
        })),
        (400, Box::new(move |w, _snap| {
            ok(w.get_tool_status_is_error() && w.get_tool_status().contains("mounted"), format!("the mounted boot partition is refused (status {:?})", w.get_tool_status()))?;
            // Updates (src/updates.rs) against MOCK_SIMULATION and a pretend upgrade unit
            press(w, "b");
            press(w, Key::RightArrow);
            press(w, "a");
            ok(w.get_screen() == "updates", "B, Right, A -> Updates".into())
        })),
        (900, Box::new(move |w, snap| {
            ok(w.get_tool_rows().row_count() == 5 && w.get_tool_subtitle().contains("5 updates"), format!("5 packages listed (rows {}, subtitle {:?})", w.get_tool_rows().row_count(), w.get_tool_subtitle()))?;
            let kernel = w.get_tool_rows().row_data(2).map(|r| (r.detail.to_string(), r.tone.to_string())).unwrap_or_default();
            ok(kernel.0.starts_with("new") && kernel.1 == "ok", format!("the new kernel package is marked new ({kernel:?})"))?;
            shot(w, snap, "updates")?;
            press(w, "x");
            ok(w.get_tool_mode() == "menu" && w.get_tool_menu().row_count() == 2 && w.get_tool_menu().row_data(0).is_some_and(|m| m.id == "cancel"), "X asks first, Cancel on top".into())?;
            shot(w, snap, "updates-confirm")?;
            press(w, "a");
            ok(w.get_tool_mode() == "list", "A on Cancel installs nothing".into())?;
            press(w, "x");
            press(w, Key::DownArrow);
            press(w, "a");
            Ok(())
        })),
        (700, Box::new(move |w, snap| {
            ok(w.get_tool_mode() == "report" && w.get_tool_busy() && w.get_tool_report_text().contains("Unpacking"), format!("the live log opens while it runs (mode {}, text {:?})", w.get_tool_mode(), w.get_tool_report_text()))?;
            shot(w, snap, "updates-running")
        })),
        (4200, Box::new(move |w, snap| {
            ok(w.get_tool_report_verdict_kind() == "ok" && w.get_tool_report_text().contains("triggers"), format!("the log ends in Done (kind {:?})", w.get_tool_report_verdict_kind()))?;
            shot(w, snap, "updates-done")?;
            press(w, "b");
            ok(w.get_tool_rows().row_count() == 0 && w.get_tool_status().contains("Restart"), format!("list reloaded empty, restart asked for the new kernel (status {:?})", w.get_tool_status()))?;
            // Services (src/services.rs) against MOCK_UNITS / MOCK_FILES
            press(w, "b");
            press(w, Key::RightArrow);
            press(w, "a");
            ok(w.get_screen() == "services", "B, Right, A -> Services".into())
        })),
        (600, Box::new(move |w, snap| {
            let first = w.get_tool_rows().row_data(0).map(|r| (r.title.to_string(), r.tone.to_string())).unwrap_or_default();
            ok(w.get_tool_rows().row_count() == 7 && first == ("smartmontools".into(), "bad".into()), format!("7 services, the failed one first in red ({first:?})"))?;
            shot(w, snap, "services")?;
            for _ in 0..3 {
                press(w, Key::DownArrow);
            }
            press(w, "a");
            ok(w.get_tool_menu().row_count() == 2, "flatline-helper is protected: Details and Cancel only".into())?;
            press(w, "b");
            press(w, Key::UpArrow);
            press(w, "a");
            ok(w.get_tool_menu().row_count() == 5, format!("cron: Details, Stop, Restart, Don't start at boot, Cancel (got {})", w.get_tool_menu().row_count()))?;
            press(w, Key::DownArrow);
            press(w, "a");
            ok(w.get_tool_mode() == "menu" && w.get_tool_menu_title().contains("cron") && w.get_tool_menu().row_data(0).is_some_and(|m| m.id == "cancel"), "Stop asks first, Cancel on top".into())?;
            shot(w, snap, "services-confirm")?;
            press(w, Key::DownArrow);
            press(w, "a");
            Ok(())
        })),
        (600, Box::new(move |w, snap| {
            ok(!w.get_tool_status_is_error() && w.get_tool_status().contains("cron stopped"), format!("cron stopped through the helper (status {:?})", w.get_tool_status()))?;
            press(w, "a");
            press(w, "a");
            let _ = snap;
            Ok(())
        })),
        (600, Box::new(move |w, snap| {
            ok(w.get_tool_mode() == "report" && w.get_tool_report_title().contains("cron") && w.get_tool_report_text().contains("Started"), format!("Details: state and journal (title {:?})", w.get_tool_report_title()))?;
            shot(w, snap, "services-details")?;
            // System log (src/log.rs) against journal::MOCK
            press(w, "b");
            press(w, "b");
            press(w, Key::RightArrow);
            press(w, "a");
            ok(w.get_screen() == "log", "B B, Right, A -> System log".into())
        })),
        (600, Box::new(move |w, snap| {
            let row = |i: usize| w.get_tool_rows().row_data(i).map(|r| (r.kind.to_string(), r.tone.to_string(), r.detail.to_string())).unwrap_or_default();
            ok(w.get_tool_rows().row_count() == 6 && row(0).0 == "line" && w.get_tool_subtitle().contains("6"), format!("6 entries, two-line rows (subtitle {:?})", w.get_tool_subtitle()))?;
            ok(row(1).1 == "bad" && row(1).2.contains("smartd") && row(2).1 == "warn", format!("error red, warning accent ({:?} / {:?})", row(1), row(2)))?;
            shot(w, snap, "log")?;
            press(w, Key::DownArrow);
            press(w, "a");
            ok(w.get_tool_mode() == "report" && w.get_tool_report_title() == "smartd" && w.get_tool_report_verdict_kind() == "bad" && w.get_tool_report_text().contains("Exiting"), format!("A opens the whole entry (title {:?})", w.get_tool_report_title()))?;
            shot(w, snap, "log-details")?;
            press(w, "b");
            press(w, "x");
            ok(w.get_tool_mode() == "menu" && w.get_tool_menu().row_count() == 8, format!("X: 6 views, only this program, Cancel (got {})", w.get_tool_menu().row_count()))?;
            shot(w, snap, "log-filter")?;
            press(w, Key::DownArrow);
            press(w, Key::DownArrow);
            press(w, "a");
            Ok(())
        })),
        (600, Box::new(move |w, snap| {
            ok(w.get_tool_rows().row_count() == 1 && w.get_tool_subtitle().contains("Errors only"), format!("Errors only: 1 entry (subtitle {:?})", w.get_tool_subtitle()))?;
            press(w, "x");
            for _ in 0..6 {
                press(w, Key::DownArrow);
            }
            press(w, "a");
            let _ = snap;
            Ok(())
        })),
        (600, Box::new(move |w, snap| {
            ok(w.get_tool_rows().row_count() == 1 && w.get_tool_subtitle().contains("Only smartmontools"), format!("only this program: smartd's unit (subtitle {:?})", w.get_tool_subtitle()))?;
            let _ = snap;
            // Bluetooth (src/bluetooth.rs) against bt::Mock: on the fourth row, before Dogma
            press(w, "b");
            press(w, Key::DownArrow);
            press(w, Key::LeftArrow);
            shot(w, snap, "apps-scrolled")?;
            press(w, "a");
            ok(w.get_screen() == "bluetooth", format!("B, Down (the grid scrolls), Left, A -> Bluetooth (got {:?})", w.get_screen()))
        })),
        (600, Box::new(move |w, snap| {
            let first = w.get_tool_rows().row_data(0).map(|r| (r.title.to_string(), r.tone.to_string())).unwrap_or_default();
            ok(w.get_tool_rows().row_count() == 2 && first == ("Pro Controller".into(), "ok".into()), format!("paired devices only before a search, the connected one green ({first:?})"))?;
            press(w, "y");
            let _ = snap;
            Ok(())
        })),
        (1300, Box::new(move |w, snap| {
            ok(w.get_tool_rows().row_count() == 5 && w.get_tool_subtitle().contains("searching"), format!("the search adds 3 nearby devices (rows {}, subtitle {:?})", w.get_tool_rows().row_count(), w.get_tool_subtitle()))?;
            shot(w, snap, "bluetooth")?;
            press(w, Key::DownArrow);
            press(w, Key::DownArrow);
            press(w, "a");
            ok(w.get_tool_menu().row_count() == 3 && w.get_tool_menu().row_data(0).is_some_and(|m| m.id == "pair"), "an unpaired device: Pair, Details, Cancel".into())?;
            press(w, "a");
            Ok(())
        })),
        (800, Box::new(move |w, snap| {
            ok(w.get_tool_mode() == "menu" && w.get_tool_menu_title().contains("318 574") && w.get_tool_menu().row_data(0).is_some_and(|m| m.id == "bt-no"), format!("the agent asks to compare the number, No on top (title {:?})", w.get_tool_menu_title()))?;
            shot(w, snap, "bluetooth-confirm")?;
            press(w, Key::DownArrow);
            press(w, "a");
            Ok(())
        })),
        (1200, Box::new(move |w, snap| {
            ok(w.get_tool_status().contains("Phone paired") && !w.get_tool_status_is_error(), format!("Yes pairs it (status {:?})", w.get_tool_status()))?;
            let phone = (0..w.get_tool_rows().row_count()).find(|&i| w.get_tool_rows().row_data(i).is_some_and(|r| r.title == "Phone"));
            ok(phone.is_some_and(|i| w.get_tool_rows().row_data(i).is_some_and(|r| r.tone == "ok")), "the phone is now connected, among the paired".into())?;
            w.set_tool_current(phone.unwrap_or(0) as i32);
            press(w, "a");
            ok(w.get_tool_menu().row_count() == 4, format!("a connected device: Disconnect, Forget, Details, Cancel (got {})", w.get_tool_menu().row_count()))?;
            press(w, Key::DownArrow);
            press(w, "a");
            ok(w.get_tool_menu().row_data(0).is_some_and(|m| m.id == "cancel") && w.get_tool_menu_title().contains("Forget"), "Forget asks first, Cancel on top".into())?;
            press(w, Key::DownArrow);
            press(w, "a");
            let _ = snap;
            Ok(())
        })),
        (1200, Box::new(move |w, snap| {
            ok(w.get_tool_status().contains("Phone forgotten"), format!("forgotten (status {:?})", w.get_tool_status()))?;
            let kb = (0..w.get_tool_rows().row_count()).find(|&i| w.get_tool_rows().row_data(i).is_some_and(|r| r.title == "BT Keyboard"));
            ok(kb.is_some(), "the keyboard is still listed while searching".into())?;
            w.set_tool_current(kb.unwrap_or(0) as i32);
            press(w, "a");
            press(w, "a");
            let _ = snap;
            Ok(())
        })),
        (600, Box::new(move |w, snap| {
            ok(w.get_tool_mode() == "report" && w.get_tool_report_verdict() == "042 817", format!("a keyboard gets the code to type (verdict {:?})", w.get_tool_report_verdict()))?;
            shot(w, snap, "bluetooth-passkey")
        })),
        (2000, Box::new(move |w, snap| {
            ok(w.get_tool_mode() == "list" && w.get_tool_status().contains("BT Keyboard paired"), format!("the code goes away once paired (mode {}, status {:?})", w.get_tool_mode(), w.get_tool_status()))?;
            press(w, "x");
            ok(w.get_tool_mode() == "menu" && w.get_tool_menu().row_data(0).is_some_and(|m| m.id == "cancel"), "X with devices connected asks before turning off".into())?;
            press(w, "a");
            let _ = snap;
            press(w, "b");
            press(w, "b");
            ok(w.get_screen() == "home", "B B back to Home".into())?;
            // Network › Hotspot against MockBackend
            press(w, "2");
            for _ in 0..3 {
                press(w, "r");
            }
            Ok(())
        })),
        (600, Box::new(move |w, snap| {
            let text = |m: slint::ModelRc<DetailLine>| (0..m.row_count()).filter_map(|i| m.row_data(i)).map(|l| format!("{}={}", l.label, l.value)).collect::<Vec<_>>().join("; ");
            let lines = text(w.get_hotspot_lines());
            ok(!w.get_hotspot_on() && lines.contains("PocketTerm-0002") && lines.contains("first turned on"), format!("Hotspot tab: off, its name, password made later ({lines})"))?;
            press(w, "a");
            ok(w.get_overlay() == "choice" && w.get_choice_current() == 1 && w.get_choice_detail().contains("Wi-Fi (Neighbor-2G)"), format!("A asks first, Cancel focused, names the Wi-Fi that drops ({:?})", w.get_choice_detail()))?;
            shot(w, snap, "network-hotspot-confirm")?;
            press(w, Key::UpArrow);
            press(w, "a");
            Ok(())
        })),
        (3800, Box::new(move |w, snap| {
            // the network worker first finishes the scan it starts on entry (3 s)
            let text = |m: slint::ModelRc<DetailLine>| (0..m.row_count()).filter_map(|i| m.row_data(i)).map(|l| format!("{}={}", l.label, l.value)).collect::<Vec<_>>().join("; ");
            let lines = text(w.get_hotspot_lines());
            ok(w.get_hotspot_on() && lines.contains("mock-pass-1") && lines.contains("10.42.0.1"), format!("on: password and address shown ({lines})"))?;
            let qr = w.get_hotspot_qr().size();
            ok(w.get_hotspot_qr_shown() && qr.width >= 100 && qr.width == qr.height, format!("on: QR to join shown ({}x{})", qr.width, qr.height))?;
            ok(lines.contains("USB (usb0)") && lines.contains("Automatic"), format!("internet for devices: the USB phone, choice Automatic ({lines})"))?;
            shot(w, snap, "network-hotspot")?;
            press(w, "x");
            Ok(())
        })),
        (900, Box::new(move |w, snap| {
            // the list of interfaces is read on the network worker first
            ok(w.get_overlay() == "choice" && w.get_choice_items().row_count() == 3, "X: where internet comes from, 3 choices".into())?;
            shot(w, snap, "network-hotspot-uplink")?;
            press(w, Key::DownArrow);
            press(w, "a");
            Ok(())
        })),
        (900, Box::new(move |w, _snap| {
            // built-in LAN has no cable in the mock: refused, said, and not saved
            ok(w.get_net_error().contains("no cable"), format!("LAN without a cable is refused ({})", w.get_net_error()))?;
            ok(crate::network::load_uplink() == flatline_core::net::UplinkChoice::Auto, "a refused choice is not saved".into())?;
            press(w, "x");
            Ok(())
        })),
        (900, Box::new(move |w, _snap| {
            ok(w.get_overlay() == "choice", "X again".into())?;
            press(w, Key::DownArrow);
            press(w, Key::DownArrow);
            press(w, "a");
            Ok(())
        })),
        (900, Box::new(move |w, _snap| {
            let text = |m: slint::ModelRc<DetailLine>| (0..m.row_count()).filter_map(|i| m.row_data(i)).map(|l| format!("{}={}", l.label, l.value)).collect::<Vec<_>>().join("; ");
            let lines = text(w.get_hotspot_lines());
            ok(crate::network::load_uplink() == flatline_core::net::UplinkChoice::Usb && lines.contains("Internet from=USB"), format!("USB chosen and saved ({lines})"))?;
            press(w, "y");
            press(w, "a");
            Ok(())
        })),
        (900, Box::new(move |w, snap| {
            ok(!w.get_hotspot_on(), "A turns it off without asking".into())?;
            press(w, "y");
            let _ = snap;
            Ok(())
        })),
        (900, Box::new(move |w, snap| {
            let text = |m: slint::ModelRc<DetailLine>| (0..m.row_count()).filter_map(|i| m.row_data(i)).map(|l| format!("{}={}", l.label, l.value)).collect::<Vec<_>>().join("; ");
            ok(text(w.get_hotspot_lines()).contains("mock-pass-2"), "Y (while off) makes a new password".into())?;
            let _ = snap;
            press(w, "b");
            ok(w.get_screen() == "home", "B back to Home".into())?;
            // Dogma (src/dogma.rs) against dogma::Mock; no SDR first, so Automatic goes to the network
            crate::dogma::MOCK_SDR.store(false, std::sync::atomic::Ordering::SeqCst);
            w.invoke_open_screen("dogma".into());
            Ok(())
        })),
        (900, Box::new(move |w, snap| {
            let rows: Vec<String> = (0..w.get_dogma_rows().row_count()).filter_map(|i| w.get_dogma_rows().row_data(i)).map(|r| format!("{}={}", r.label, r.value)).collect();
            ok(w.get_dogma_route() == "LAN" && w.get_dogma_live() == "LIVE", format!("route and live stream ({} · {})", w.get_dogma_route(), w.get_dogma_live()))?;
            ok(rows.iter().any(|r| r == "GPS=no fix · 7 in view") && rows.iter().any(|r| r == "Listeners=0/2"), format!("status rows: GPS without fix, listeners ({rows:?})"))?;
            shot(w, snap, "dogma")?;
            press(w, "r");
            ok(w.get_dogma_tab() == 1 && w.get_dogma_freq() == "96.900", format!("R -> Dial, tuner closed, scanner frequency ({:?})", w.get_dogma_freq()))?;
            press(w, "a");
            ok(w.get_overlay() == "password" && w.get_password_purpose() == "dogma", "A without a token asks for the control token".into())?;
            w.invoke_open_overlay("".into());
            w.invoke_dogma_token("bad token with spaces".into());
            ok(w.get_dogma_message_error(), "a malformed token is refused".into())?;
            w.invoke_dogma_token(flatline_core::dogma::MOCK_TOKEN.into());
            ok(flatline_core::dogma::load_token().as_deref() == Some(flatline_core::dogma::MOCK_TOKEN), "the token is saved (0600, temp config)".into())?;
            press(w, "a");
            Ok(())
        })),
        (900, Box::new(move |w, _| {
            ok(w.get_dogma_dial_lines().row_data(0).is_some_and(|r| r.label == "Mode"), "A opened the tuner on the deck".into())?;
            for _ in 0..3 {
                press(w, Key::RightArrow);
            }
            Ok(())
        })),
        (900, Box::new(move |w, snap| {
            ok(w.get_dogma_freq() == "97.200", format!("three steps right, batched into one order -> 97.200 ({:?})", w.get_dogma_freq()))?;
            press(w, "a");
            ok(w.get_dogma_listening(), "A listens here".into())?;
            shot(w, snap, "dogma-dial")?;
            press(w, "a");
            ok(!w.get_dogma_listening(), "A again stops listening (the listener is freed)".into())?;
            for k in ["1", "4", "6", ".", "5", "2"] {
                press(w, k);
            }
            ok(w.get_dogma_typing() && w.get_dogma_freq() == "146.52_", format!("digits type a frequency ({:?})", w.get_dogma_freq()))?;
            shot(w, snap, "dogma-typing")?;
            press(w, "a");
            Ok(())
        })),
        (900, Box::new(move |w, _| {
            ok(!w.get_dogma_typing() && w.get_dogma_freq() == "146.520", format!("A tunes there ({:?})", w.get_dogma_freq()))?;
            press(w, "x");
            ok(w.get_overlay() == "choice" && w.get_choice_items().row_count() == 17, format!("X opens the dial menu ({} items)", w.get_choice_items().row_count()))?;
            press(w, Key::Escape);
            w.invoke_open_overlay("".into());
            press(w, "r");
            Ok(())
        })),
        (900, Box::new(move |w, _| {
            ok(w.get_dogma_tab() == 2 && w.get_dogma_rows().row_count() == 2, "R -> Contacts (the stream is let go)".into())?;
            press(w, "a");
            Ok(())
        })),
        (600, Box::new(move |w, _| {
            ok(w.get_overlay() == "details" && w.get_details_heading() == "96.900 MHz", format!("A opens a contact ({:?})", w.get_details_heading()))?;
            w.invoke_open_overlay("".into());
            press(w, "r");
            Ok(())
        })),
        (900, Box::new(move |w, snap| {
            ok(w.get_dogma_tab() == 3 && w.get_dogma_rows().row_count() == 1, "R -> Bulletins".into())?;
            press(w, "a");
            let lines = (0..w.get_details_lines().row_count()).filter_map(|i| w.get_details_lines().row_data(i)).map(|l| format!("{}={}", l.label, l.value)).collect::<Vec<_>>();
            ok(lines.iter().any(|l| l.starts_with("Heard on air (quoted)=« ")), format!("the transcript is quoted as data ({lines:?})"))?;
            shot(w, snap, "dogma-bulletin")?;
            w.invoke_open_overlay("".into());
            // Mini-Dogma's source (SPEC-mini-dogma): X on Status
            press(w, "r");
            ok(w.get_dogma_tab() == 0, "R from Bulletins wraps to Status".into())?;
            press(w, "x");
            ok(w.get_overlay() == "choice" && w.get_choice_items().row_count() == 4 && w.get_choice_current() == 0, format!("X on Status: 3 sources + cancel, on Automatic (items {})", w.get_choice_items().row_count()))?;
            shot(w, snap, "dogma-source")?;
            crate::dogma::MOCK_SDR.store(true, std::sync::atomic::Ordering::SeqCst);
            press(w, Key::DownArrow);
            press(w, "a");
            Ok(())
        })),
        (900, Box::new(move |w, snap| {
            ok(flatline_core::dogma::load_source() == flatline_core::dogma::Source::Local, "Own radio is saved".into())?;
            ok(w.get_dogma_route() == "OWN RADIO" && w.get_dogma_live() == "LIVE", format!("with an SDR the own radio answers ({} · {})", w.get_dogma_route(), w.get_dogma_live()))?;
            shot(w, snap, "dogma-own-radio")?;
            crate::dogma::MOCK_SDR.store(false, std::sync::atomic::Ordering::SeqCst);
            press(w, "y");
            ok(w.get_dogma_route() == "NO RADIO" && w.get_dogma_message_error(), format!("own radio without an SDR: NO RADIO and what to do ({} · {})", w.get_dogma_route(), w.get_dogma_message()))?;
            press(w, "x");
            ok(w.get_choice_current() == 1, "the menu opens on the current source (Own radio)".into())?;
            press(w, Key::DownArrow);
            press(w, "a");
            Ok(())
        })),
        (900, Box::new(move |w, snap| {
            ok(flatline_core::dogma::load_source() == flatline_core::dogma::Source::Network && w.get_dogma_route() == "LAN", format!("Dogma on the network: back to the LAN ({})", w.get_dogma_route()))?;
            let _ = flatline_core::dogma::save_source(flatline_core::dogma::Source::Auto);
            press(w, "b");
            ok(w.get_screen() == "apps", "B leaves Dogma".into())?;
            flatline_core::dogma::forget_token();
            press(w, Key::Escape);
            w.invoke_open_screen("home".into());
            // volume overlay (pocketterm-keys writes the level; here it is set directly)
            w.set_volume_level(35);
            shot(w, snap, "volume")?;
            w.set_volume_level(-1);
            // idle black screen: the waking key is swallowed
            w.set_blank(true);
            press(w, "2");
            ok(!w.get_blank() && w.get_screen() == "home", "a key wakes the black screen without opening anything".into())?;
            press(w, "2");
            ok(w.get_screen() == "network", "the next key works normally".into())?;
            press(w, "b");
            Ok(())
        })),
    ];

    fn next(mut steps: std::collections::VecDeque<(u64, Step)>, weak: slint::Weak<HomeWindow>, snapshot: Option<String>, failed: Rc<RefCell<i32>>) {
        let Some((delay, step)) = steps.pop_front() else {
            let _ = slint::quit_event_loop();
            return;
        };
        Timer::single_shot(Duration::from_millis(delay), move || {
            let Some(w) = weak.upgrade() else { return };
            if let Err((code, what)) = step(&w, snapshot.as_deref()) {
                eprintln!("flatline-home: self-test FAILED: {what}");
                *failed.borrow_mut() = code;
                let _ = slint::quit_event_loop();
                return;
            }
            next(steps, weak, snapshot, failed);
        });
    }
    next(steps.into(), weak, snapshot, failed);
}

fn run(mock: bool, self_test: bool, snapshot: Option<String>) -> Result<i32, slint::PlatformError> {
    select_backend()?;

    let backend: std::sync::Arc<dyn SystemBackend> = if mock {
        std::sync::Arc::new(MockBackend::default())
    } else {
        std::sync::Arc::new(LinuxBackend)
    };

    let window = HomeWindow::new()?;
    accent::apply(&window, &accent::load());
    select_language();
    window.set_hostname(backend.hostname().into());
    window.set_clock(clock_text());

    let exit_code = Rc::new(RefCell::new(HomeExit::TO_CONSOLE));

    let weak = window.as_weak();
    window.on_move_focus(move |dx, dy| {
        let Some(window) = weak.upgrade() else { return };
        let dir = match (dx, dy) {
            (-1, 0) => Direction::Left,
            (1, 0) => Direction::Right,
            (0, -1) => Direction::Up,
            (0, 1) => Direction::Down,
            _ => return,
        };
        let current = usize::try_from(window.get_focused_index()).unwrap_or(0);
        let next = move_focus(current, TILES.len(), COLUMNS, dir);
        window.set_focused_index(next as i32);
        window.set_message("".into());
    });

    let weak = window.as_weak();
    let code = exit_code.clone();
    window.on_activate(move |index| {
        let Some(window) = weak.upgrade() else { return };
        let Some(id) = usize::try_from(index).ok().and_then(|i| TILES.get(i)) else {
            return;
        };
        if *id == "apps" || *id == "network" || *id == "system" || *id == "display" || *id == "files" {
            window.invoke_open_screen((*id).into());
            return;
        }
        if *id == "desktop" {
            *code.borrow_mut() = HomeExit::START_DESKTOP;
            let _ = slint::quit_event_loop();
            return;
        }
        let title = window.get_tiles().row_data(index as usize).map(|t| t.title).unwrap_or_default();
        window.set_message_is_error(false);
        window.set_message(window.invoke_not_ready(title));
    });

    let weak = window.as_weak();
    window.on_back(move || {
        if let Some(window) = weak.upgrade() {
            window.set_message_is_error(false);
            window.set_message("".into());
        }
    });

    let weak = window.as_weak();
    let power_backend = backend.clone();
    window.on_power(move |id| {
        let Some(action) = PowerAction::from_id(&id) else {
            eprintln!("flatline-home: unknown power action {id:?}");
            return;
        };
        eprintln!("flatline-home: power: {}", action.logind_method());
        // D-Bus off the UI thread; only a failure comes back (success ends this process).
        let backend = power_backend.clone();
        let weak = weak.clone();
        std::thread::spawn(move || {
            if let Err(err) = backend.power(action) {
                eprintln!("flatline-home: {err}");
                let _ = weak.upgrade_in_event_loop(move |window| {
                    window.set_message_is_error(true);
                    window.set_message(window.invoke_power_failed(err.into()));
                });
            }
        });
    });

    let debug_keys = std::env::var_os("FLATLINE_DEBUG_KEYS").is_some_and(|v| v == "1");
    window.on_debug_key(move |event| {
        if debug_keys {
            let codes: Vec<String> = event.text.chars().map(|c| format!("U+{:04X}", c as u32)).collect();
            eprintln!(
                "flatline-home: key {:?} [{}] ctrl={} alt={} shift={} repeat={}",
                event.text.as_str(),
                codes.join(" "),
                event.modifiers.control,
                event.modifiers.alt,
                event.modifiers.shift,
                event.repeat
            );
        }
    });

    window.on_quit(move || {
        let _ = slint::quit_event_loop();
    });

    window.on_screen_changed(|name| SCREEN_HOOKS.with(|h| h.borrow().iter().for_each(|f| f(&name))));
    let worker = network::Worker::start(backend.clone());
    wire_choices(&window);
    let _net_timer = network::wire(&window, &worker);
    settings::wire(&window, &worker);
    let _apps_timer = apps::wire(&window, &worker, exit_code.clone());
    files::wire(&window, mock);
    tool::wire(&window);
    disks::wire(&window, backend.clone(), mock);
    updates::wire(&window, backend.clone(), mock);
    services::wire(&window, backend.clone(), mock);
    log::wire(&window, mock);
    bluetooth::wire(&window, mock);
    dogma::wire(&window, mock);
    let _idle_timer = idle(&window);
    let _volume_timer = volume_overlay(&window);
    let _brightness_timer = brightness_overlay(&window);
    let _screen_timer = screen_link(&window);
    if !mock {
        gamepad::start(window.as_weak());
    }

    let clock_timer = Timer::default();
    let weak = window.as_weak();
    clock_timer.start(TimerMode::Repeated, Duration::from_secs(5), move || {
        if let Some(window) = weak.upgrade() {
            window.set_clock(clock_text());
        }
    });

    let self_test_timer = Timer::default();
    if self_test && mock {
        let dir = std::env::temp_dir().join(format!("flatline-selftest-{}", std::process::id()));
        // SAFETY: set before any other thread reads the environment for notes.
        unsafe { std::env::set_var("XDG_DATA_HOME", &dir) };
        // and the accent the self-test picks is not saved in the real config
        unsafe { std::env::set_var("XDG_CONFIG_HOME", &dir) };
    }
    if self_test {
        let weak = window.as_weak();
        let failed = exit_code.clone();
        self_test_timer.start(TimerMode::SingleShot, Duration::from_millis(1500), move || {
            let Some(window) = weak.upgrade() else { return };
            if let Err((code, what)) = self_test_steps(&window, snapshot.as_deref()) {
                eprintln!("flatline-home: self-test FAILED: {what}");
                *failed.borrow_mut() = code;
                let _ = slint::quit_event_loop();
                return;
            }
            if !mock {
                // On the device the network part would touch the real Wi-Fi: mock only.
                let _ = slint::quit_event_loop();
                return;
            }
            network_self_test(weak.clone(), snapshot.clone(), failed.clone());
        });
    }

    window.run()?;
    let code = *exit_code.borrow();
    Ok(code)
}

/// --bt-dump: the Bluetooth app's view without the display (and its agent registered meanwhile).
fn bt_dump(mock: bool, secs: u64) -> ExitCode {
    use flatline_core::bt::{self, Bluetooth};
    let b: Box<dyn Bluetooth> = if mock {
        Box::new(bt::Mock::default())
    } else {
        match bt::bluez::BlueZ::connect() {
            Ok(b) => Box::new(b),
            Err(e) => {
                eprintln!("flatline-home: bluetooth: {e}");
                return ExitCode::FAILURE;
            }
        }
    };
    println!("agent: registered");
    println!("adapter: {:?}", b.adapter());
    if secs > 0 {
        if let Err(e) = b.discover(true) {
            eprintln!("flatline-home: bluetooth: search: {e}");
            return ExitCode::FAILURE;
        }
        println!("searching {secs} s: {:?}", b.adapter());
        std::thread::sleep(std::time::Duration::from_secs(secs));
    }
    match b.devices() {
        Ok(d) => d.iter().for_each(|d| println!("device: {d:?}")),
        Err(e) => println!("devices: error: {e}"),
    }
    if secs > 0 {
        println!("stop: {:?}", b.discover(false));
        println!("adapter: {:?}", b.adapter());
    }
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let mut mock = false;
    let mut self_test = false;
    let mut snapshot = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--snapshot" => match args.next() {
                Some(path) => snapshot = Some(path),
                None => {
                    eprintln!("flatline-home: --snapshot needs a file name");
                    return ExitCode::from(2);
                }
            },
            "--mock" => mock = true,
            "--net-dump" => {
                // Read-only: what the Network screen would show, without opening the display.
                let b: Box<dyn SystemBackend> = if mock { Box::new(MockBackend::default()) } else { Box::new(LinuxBackend) };
                println!("status: {:?}", b.net_status());
                match b.wifi_networks() {
                    Ok(nets) => nets.iter().for_each(|n| println!("wifi: {n:?}")),
                    Err(e) => println!("wifi: error: {e}"),
                }
                if let Ok(nets) = b.wifi_networks() {
                    if let Some(n) = nets.iter().find(|n| n.active) {
                        println!("details: {:?}", b.wifi_details(&n.ssid));
                    }
                }
                println!("ssh: {}", b.ssh_state());
                return ExitCode::SUCCESS;
            }
            "--hotspot" => {
                let b: Box<dyn SystemBackend> = if mock { Box::new(MockBackend::default()) } else { Box::new(LinuxBackend) };
                let action = args.next().unwrap_or_else(|| "show".into());
                let done = match action.as_str() {
                    "show" => Ok(()),
                    "on" => b.set_hotspot(true),
                    "off" => b.set_hotspot(false),
                    "uplink" => match args.next().as_deref().and_then(flatline_core::net::UplinkChoice::from_id) {
                        Some(c) => b.set_uplink(c).map(|i| println!("uplink: {}", i.unwrap_or_else(|| "auto".into()))),
                        None => {
                            eprintln!("flatline-home: --hotspot uplink takes auto, lan or usb");
                            return ExitCode::from(2);
                        }
                    },
                    _ => {
                        eprintln!("flatline-home: --hotspot takes show, on, off or uplink");
                        return ExitCode::from(2);
                    }
                };
                if let Err(e) = done {
                    eprintln!("flatline-home: hotspot {action}: {e}");
                    return ExitCode::from(1);
                }
                return match b.hotspot() {
                    Ok(h) => {
                        let pw = h.password.as_ref().map_or("none".into(), |p| format!("{} characters", p.chars().count()));
                        println!("hotspot: exists {} · active {} · ssid {} · password {pw}", h.exists, h.active, h.ssid);
                        println!("clients: {:?} · address: {:?}", h.clients, h.address);
                        match b.uplinks() {
                            Ok(all) if all.is_empty() => println!("uplink: no wired interface"),
                            Ok(all) => all.iter().for_each(|u| println!("uplink: {u:?}")),
                            Err(e) => println!("uplink: error: {e}"),
                        }
                        ExitCode::SUCCESS
                    }
                    Err(e) => {
                        eprintln!("flatline-home: hotspot: {e}");
                        ExitCode::from(1)
                    }
                };
            }
            "--dogma-dump" => {
                let lines: usize = args.next().and_then(|s| s.parse().ok()).unwrap_or(2);
                let deck: Box<dyn flatline_core::dogma::Deck> =
                    if mock { Box::new(flatline_core::dogma::Mock::default()) } else { Box::new(flatline_core::dogma::Http::new(flatline_core::dogma::load_targets())) };
                let token = if mock { Some(flatline_core::dogma::MOCK_TOKEN.to_owned()) } else { flatline_core::dogma::load_token() };
                eprintln!("flatline-home: dogma: control token {}", if token.is_some() { "saved" } else { "not saved" });
                return match flatline_core::dogma::dump(deck.as_ref(), token.as_deref(), lines) {
                    Ok(text) => {
                        print!("{text}");
                        ExitCode::SUCCESS
                    }
                    Err(e) => {
                        eprintln!("flatline-home: dogma: {e}");
                        ExitCode::from(1)
                    }
                };
            }
            "--dogma-radio" => {
                let synthetic = match args.next().as_deref() {
                    Some("synthetic") => true,
                    Some("real") => false,
                    _ => {
                        eprintln!("flatline-home: --dogma-radio takes real or synthetic");
                        return ExitCode::from(2);
                    }
                };
                return dogma::radio_check(synthetic);
            }
            "--bt-dump" => {
                let secs: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(0);
                return bt_dump(mock, secs);
            }
            "--self-test" => self_test = true,
            "--version" => {
                let kms = if cfg!(target_os = "linux") { ", linuxkms" } else { "" };
                println!("flatline-home {} (backends: winit{kms})", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("flatline-home: unknown option {other}\n\n{USAGE}");
                return ExitCode::from(2);
            }
        }
    }

    match run(mock, self_test, snapshot) {
        Ok(code) => {
            if self_test && code == 0 {
                println!("flatline-home: self-test ok");
            }
            ExitCode::from(u8::try_from(code).unwrap_or(1))
        }
        Err(err) => {
            eprintln!("flatline-home: cannot open the display: {err}");
            eprintln!(
                "flatline-home: on the device this needs a logind seat on a VT (run from tty1 or \
                 the flatline.service unit); from SSH try SLINT_BACKEND=linuxkms-noseat as root, \
                 or SLINT_BACKEND=winit inside a desktop session"
            );
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod volume_tests {
    #[test]
    fn brightness_state() {
        assert_eq!(super::parse_brightness("7\n"), Some(7));
        assert_eq!(super::parse_brightness("10"), Some(10));
        assert_eq!(super::parse_brightness("0"), None);
        assert_eq!(super::parse_brightness("11"), None);
        assert_eq!(super::parse_brightness("bl 3"), None);
    }

    #[test]
    fn volume_state_parses() {
        assert_eq!(super::parse_volume("35\n"), Some((35, false)));
        assert_eq!(super::parse_volume("muted 40"), Some((40, true)));
        assert_eq!(super::parse_volume(""), None);
        assert_eq!(super::parse_volume("muted"), None);
        assert_eq!(super::parse_volume("loud"), None);
    }
}

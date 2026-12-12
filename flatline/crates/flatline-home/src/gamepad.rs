//! The PocketTerm35 keyboard's game buttons are a HID gamepad (pocketterm-keyboard firmware 1.0).
//! libinput ignores gamepads, so this reads them from evdev and replays each button as the key home
//! already understands: A -> "a", B -> "b", X -> "x", Y -> "y", L -> "l", R -> "r", Start -> Pause,
//! Select -> SysReq.

use slint::platform::{Key, WindowEvent};
use slint::SharedString;
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const EV_KEY: u16 = 1;
const BTN_SOUTH: u16 = 0x130;
const BTN_EAST: u16 = 0x131;
const BTN_NORTH: u16 = 0x133;
const BTN_WEST: u16 = 0x134;
const BTN_TL: u16 = 0x136;
const BTN_TR: u16 = 0x137;
const BTN_SELECT: u16 = 0x13a;
const BTN_START: u16 = 0x13b;

/// The key text a gamepad button stands for in home.
pub fn button_text(code: u16) -> Option<SharedString> {
    let text: SharedString = match code {
        BTN_SOUTH => "a".into(),
        BTN_EAST => "b".into(),
        BTN_NORTH => "x".into(),
        BTN_WEST => "y".into(),
        BTN_TL => "l".into(),
        BTN_TR => "r".into(),
        BTN_START => Key::Pause.into(),
        BTN_SELECT => Key::SysReq.into(),
        _ => return None,
    };
    Some(text)
}

/// Whether a sysfs `capabilities/key` bitmap (hex words, most significant first) has `code`.
pub fn has_key(bitmap: &str, code: u16) -> bool {
    let words: Vec<&str> = bitmap.split_whitespace().collect();
    let word_bits = if words.iter().any(|w| w.len() > 8) { 64 } else { 32 };
    let index = code as usize / word_bits;
    let Some(word) = words.len().checked_sub(1 + index).and_then(|i| words.get(i)) else { return false };
    u64::from_str_radix(word, 16).is_ok_and(|w| w >> (code as usize % word_bits) & 1 == 1)
}

/// One input_event from a 64-bit kernel: timeval (16), type (2), code (2), value (4).
pub fn parse_event(buf: &[u8; 24]) -> (u16, u16, i32) {
    let typ = u16::from_ne_bytes([buf[16], buf[17]]);
    let code = u16::from_ne_bytes([buf[18], buf[19]]);
    let value = i32::from_ne_bytes([buf[20], buf[21], buf[22], buf[23]]);
    (typ, code, value)
}

fn gamepads(input: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(input) else { return Vec::new() };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with("event") {
            continue;
        }
        let caps = std::fs::read_to_string(entry.path().join("device/capabilities/key")).unwrap_or_default();
        if has_key(&caps, BTN_SOUTH) {
            found.push(PathBuf::from("/dev/input").join(name));
        }
    }
    found
}

/// Watch for gamepads (rescanning every 2 s, so a re-plugged keyboard comes back) and forward their
/// buttons to the window as key events.
pub fn start(window: slint::Weak<crate::HomeWindow>) {
    let open: Arc<Mutex<HashSet<PathBuf>>> = Arc::default();
    std::thread::spawn(move || loop {
        for dev in gamepads(Path::new("/sys/class/input")) {
            if !open.lock().unwrap().insert(dev.clone()) {
                continue;
            }
            let (open, window) = (open.clone(), window.clone());
            std::thread::spawn(move || {
                eprintln!("flatline-home: gamepad {}", dev.display());
                if let Err(e) = forward(&dev, &window) {
                    eprintln!("flatline-home: gamepad {}: {e}", dev.display());
                }
                open.lock().unwrap().remove(&dev);
            });
        }
        std::thread::sleep(Duration::from_secs(2));
    });
}

fn forward(dev: &Path, window: &slint::Weak<crate::HomeWindow>) -> std::io::Result<()> {
    let mut file = std::fs::File::open(dev)?;
    let mut buf = [0u8; 24];
    loop {
        file.read_exact(&mut buf)?;
        let (typ, code, value) = parse_event(&buf);
        if typ != EV_KEY || value > 1 {
            continue;
        }
        let Some(text) = button_text(code) else { continue };
        let pressed = value == 1;
        let weak = window.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(w) = weak.upgrade() else { return };
            let event = if pressed { WindowEvent::KeyPressed { text } } else { WindowEvent::KeyReleased { text } };
            slint::ComponentHandle::window(&w).dispatch_event(event);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_map_to_home_keys() {
        assert_eq!(button_text(BTN_SOUTH).unwrap(), "a");
        assert_eq!(button_text(BTN_EAST).unwrap(), "b");
        assert_eq!(button_text(BTN_TR).unwrap(), "r");
        assert_eq!(button_text(BTN_START).unwrap(), SharedString::from(Key::Pause));
        assert_eq!(button_text(BTN_SELECT).unwrap(), SharedString::from(Key::SysReq));
        assert!(button_text(0x132).is_none(), "BTN_C is not on the keyboard");
    }

    #[test]
    fn capability_bitmap() {
        // 64-bit words, as on the Pi 5: buttons 0x130..0x13f live in word 4, bits 48..63.
        let word = |codes: &[u16]| codes.iter().fold(0u64, |w, c| w | 1 << (c % 64));
        let pad = format!("{:x} 0 0 0 0", word(&[BTN_SOUTH, BTN_EAST, BTN_START]));
        assert!(has_key(&pad, BTN_SOUTH));
        assert!(has_key(&pad, BTN_START));
        assert!(!has_key(&pad, BTN_NORTH));
        assert!(!has_key("0 0 0 0 0", BTN_SOUTH));
        // a keyboard: no word that far up
        assert!(!has_key("ffffffffffffffff", BTN_SOUTH));
        assert!(!has_key("", BTN_SOUTH));
    }

    #[test]
    fn event_layout() {
        let mut buf = [0u8; 24];
        buf[16..18].copy_from_slice(&EV_KEY.to_ne_bytes());
        buf[18..20].copy_from_slice(&BTN_EAST.to_ne_bytes());
        buf[20..24].copy_from_slice(&1i32.to_ne_bytes());
        assert_eq!(parse_event(&buf), (EV_KEY, BTN_EAST, 1));
    }
}

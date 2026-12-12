//! The accent color: one setting (Display & sound › Accent color) that recolors the chrome.
//! Kept per user in $XDG_CONFIG_HOME/flatline/accent (one id); no root, no helper.

use std::path::PathBuf;

use slint::{Color, ComponentHandle};

use crate::{HomeWindow, Theme};

/// (id, label, accent). Pink is the house look and the default. Red and green are left out on
/// purpose: they mean failure and success (Theme.danger, Theme.ok).
pub const ACCENTS: [(&str, &str, u32); 6] = [
    ("pink", "Pink", 0xff2f92),
    ("cyan", "Cyan", 0x22d3ee),
    ("blue", "Blue", 0x4d8dff),
    ("violet", "Violet", 0xa78bfa),
    ("amber", "Amber", 0xffb020),
    ("lime", "Lime", 0xc6ff3d),
];
pub const DEFAULT: &str = "pink";
const VOID: u32 = 0x0a0c18;

/// (neon, neon-dim, focus, glow). Pink keeps the hand-picked values of the house tokens; the
/// others are derived the same way: dim at about half strength, focus and glow over the void.
pub fn shades(id: &str) -> [u32; 4] {
    let accent = ACCENTS.iter().find(|(i, _, _)| *i == id).map(|a| a.2).unwrap_or(ACCENTS[0].2);
    if accent == ACCENTS[0].2 {
        return [0xff2f92, 0x7a1f52, 0x1a1433, 0x3a0d24];
    }
    [accent, mix(0, accent, 0.48), mix(VOID, accent, 0.13), mix(VOID, accent, 0.22)]
}

/// `base` moved `t` of the way towards `to`, per channel.
fn mix(base: u32, to: u32, t: f32) -> u32 {
    (0..3).fold(0, |acc, i| {
        let shift = 16 - 8 * i;
        let (a, b) = (((base >> shift) & 0xff) as f32, ((to >> shift) & 0xff) as f32);
        acc | (((a + (b - a) * t).round() as u32) << shift)
    })
}

pub fn label(id: &str) -> &'static str {
    ACCENTS.iter().find(|(i, _, _)| *i == id).map(|a| a.1).unwrap_or(ACCENTS[0].1)
}

fn path() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(std::env::temp_dir)
        .join("flatline")
        .join("accent")
}

/// The saved accent; the default when there is none or it is not one we know.
pub fn load() -> String {
    std::fs::read_to_string(path())
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| ACCENTS.iter().any(|(i, _, _)| i == s))
        .unwrap_or_else(|| DEFAULT.into())
}

pub fn save(id: &str) -> Result<(), String> {
    let path = path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("new");
    std::fs::write(&tmp, format!("{id}\n")).and_then(|_| std::fs::rename(&tmp, &path)).map_err(|e| e.to_string())
}

pub fn apply(w: &HomeWindow, id: &str) {
    let [neon, dim, focus, glow] = shades(id).map(rgb);
    let t = w.global::<Theme>();
    t.set_neon(neon);
    t.set_neon_dim(dim);
    t.set_focus(focus);
    t.set_glow(glow);
}

fn rgb(c: u32) -> Color {
    Color::from_rgb_u8((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pink_keeps_the_house_tokens_and_others_derive() {
        assert_eq!(shades("pink"), [0xff2f92, 0x7a1f52, 0x1a1433, 0x3a0d24]);
        assert_eq!(shades("nonsense"), shades("pink"));
        let [neon, dim, focus, _] = shades("cyan");
        assert_eq!(neon, 0x22d3ee);
        assert_eq!(dim, 0x106572);
        // focus stays dark: every channel under 0x40
        assert!((0..3).all(|i| (focus >> (8 * i)) & 0xff < 0x40), "{focus:06x}");
        assert_eq!(mix(0x000000, 0xffffff, 0.5), 0x808080);
    }
}

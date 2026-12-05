//! Replay shortcut text such as `Ctrl+Shift+F10`, parsed into Win32 hotkey modifiers and a virtual-key code.

use anyhow::{Result, bail, ensure};

pub const DEFAULT_SHORTCUT: &str = "Ctrl+Shift+F10";

/// Win32 `MOD_*` flags.
pub const MOD_ALT: u32 = 1;
pub const MOD_CONTROL: u32 = 2;
pub const MOD_SHIFT: u32 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hotkey {
    pub modifiers: u32,
    /// Win32 virtual-key code.
    pub key: u32,
}

const NAMED: &[(&str, u32)] = &[
    ("Space", 0x20), ("PageUp", 0x21), ("PageDown", 0x22), ("End", 0x23), ("Home", 0x24),
    ("Left", 0x25), ("Up", 0x26), ("Right", 0x27), ("Down", 0x28), ("PrintScreen", 0x2C),
    ("Insert", 0x2D), ("Delete", 0x2E), ("Pause", 0x13), ("ScrollLock", 0x91),
];

fn key_code(name: &str) -> Option<u32> {
    let upper = name.to_ascii_uppercase();
    if let [c] = upper.as_bytes() && c.is_ascii_alphanumeric() {
        return Some(u32::from(*c));
    }
    if let Some(n) = upper.strip_prefix("NUM").and_then(|n| n.parse::<u32>().ok()) && n <= 9 {
        return Some(0x60 + n);
    }
    if let Some(n) = upper.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()) && (1..=24).contains(&n) {
        return Some(0x6F + n);
    }
    NAMED.iter().find(|(named, _)| named.eq_ignore_ascii_case(name)).map(|(_, code)| *code)
}

fn key_name(code: u32) -> String {
    match code {
        0x30..=0x39 | 0x41..=0x5A => char::from(code as u8).to_string(),
        0x60..=0x69 => format!("Num{}", code - 0x60),
        0x70..=0x87 => format!("F{}", code - 0x6F),
        _ => NAMED.iter().find(|(_, named)| *named == code).map_or_else(|| format!("0x{code:02X}"), |(name, _)| name.to_string()),
    }
}

pub fn parse(text: &str) -> Result<Hotkey> {
    let mut modifiers = 0;
    let mut key = None;
    for part in text.split('+').map(str::trim) {
        let flag = match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => MOD_CONTROL,
            "alt" => MOD_ALT,
            "shift" => MOD_SHIFT,
            "win" | "meta" | "super" => bail!("Shortcuts with the Windows key are reserved by the system"),
            _ => 0,
        };
        if flag != 0 {
            ensure!(modifiers & flag == 0, "Shortcut repeats a modifier: {text}");
            modifiers |= flag;
            continue;
        }
        ensure!(key.is_none(), "A shortcut can have only one non-modifier key: {text}");
        key = Some(key_code(part).ok_or_else(|| anyhow::anyhow!("Unsupported shortcut key: {part}"))?);
    }
    let key = key.ok_or_else(|| anyhow::anyhow!("A shortcut needs a key besides modifiers"))?;
    let standalone = matches!(key, 0x70..=0x87 | 0x13 | 0x91);
    ensure!(standalone || modifiers & (MOD_CONTROL | MOD_ALT) != 0
        || (modifiers == MOD_SHIFT && !matches!(key, 0x20 | 0x30..=0x39 | 0x41..=0x5A | 0x60..=0x69)),
        "Add Ctrl or Alt so the shortcut does not take over normal typing");
    Ok(Hotkey { modifiers, key })
}

/// Canonical text: modifiers in Ctrl, Alt, Shift order, then the key.
pub fn format(hotkey: Hotkey) -> String {
    let mut parts: Vec<String> = [(MOD_CONTROL, "Ctrl"), (MOD_ALT, "Alt"), (MOD_SHIFT, "Shift")].iter()
        .filter(|(flag, _)| hotkey.modifiers & flag != 0).map(|(_, name)| name.to_string()).collect();
    parts.push(key_name(hotkey.key));
    parts.join("+")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_formats_canonically() {
        let hotkey = parse(" shift + ctrl + f10 ").unwrap();
        assert_eq!(hotkey, Hotkey { modifiers: MOD_CONTROL | MOD_SHIFT, key: 0x79 });
        assert_eq!(format(hotkey), DEFAULT_SHORTCUT);
        for text in ["Alt+S", "Ctrl+Alt+7", "F9", "Shift+F1", "Ctrl+Num5", "Alt+PageDown", "Pause", "Shift+Insert"] {
            assert_eq!(format(parse(text).unwrap()), text);
        }
    }

    #[test]
    fn rejects_shortcuts_that_block_typing_or_are_reserved() {
        for text in ["S", "Shift+S", "Shift+Space", "Ctrl+Shift", "Win+S", "Ctrl+Ctrl+S", "Ctrl+A+B", "Ctrl+Tab", ""] {
            assert!(parse(text).is_err(), "{text}");
        }
    }
}

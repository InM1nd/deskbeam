//! A system-wide shortcut as text: `Ctrl+Alt+T`. Letters, digits and F-keys, with Ctrl or Alt: a bare key would be
//! taken away from every program, and Shift alone still types.

use std::fmt;
use std::str::FromStr;

/// `RegisterHotKey`'s MOD_* bits.
pub const ALT: u32 = 1;
pub const CTRL: u32 = 2;
pub const SHIFT: u32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hotkey {
    mods: u32,
    /// Windows virtual-key code.
    vk: u32,
}

impl Hotkey {
    /// None for what cannot be a shortcut. F12 belongs to debuggers.
    pub fn new(mods: u32, vk: u32) -> Option<Hotkey> {
        let key = matches!(vk, 0x30..=0x39 | 0x41..=0x5A | 0x70..=0x7A | 0x7C..=0x87);
        (key && mods & (ALT | CTRL) != 0 && mods & !(ALT | CTRL | SHIFT) == 0).then_some(Hotkey { mods, vk })
    }

    pub fn mods(self) -> u32 {
        self.mods
    }

    pub fn vk(self) -> u32 {
        self.vk
    }
}

impl Default for Hotkey {
    fn default() -> Self {
        Hotkey { mods: CTRL | ALT, vk: b'T' as u32 }
    }
}

impl fmt::Display for Hotkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (bit, name) in [(CTRL, "Ctrl+"), (ALT, "Alt+"), (SHIFT, "Shift+")] {
            if self.mods & bit != 0 {
                f.write_str(name)?;
            }
        }
        match self.vk {
            0x70.. => write!(f, "F{}", self.vk - 0x6F),
            vk => write!(f, "{}", vk as u8 as char),
        }
    }
}

impl FromStr for Hotkey {
    type Err = ();

    fn from_str(s: &str) -> Result<Hotkey, ()> {
        let (mut mods, mut vk) = (0, 0);
        for part in s.split('+').map(|p| p.trim().to_ascii_uppercase()) {
            match part.as_str() {
                "CTRL" => mods |= CTRL,
                "ALT" => mods |= ALT,
                "SHIFT" => mods |= SHIFT,
                _ if vk != 0 => return Err(()),
                p if p.len() == 1 => vk = p.as_bytes()[0] as u32,
                p => vk = p.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()).filter(|n| (1..=24).contains(n)).ok_or(())? + 0x6F,
            }
        }
        Hotkey::new(mods, vk).ok_or(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_and_back() {
        for s in ["Ctrl+Alt+T", "Alt+F9", "Ctrl+Shift+0", "Ctrl+Alt+Shift+F24"] {
            assert_eq!(s.parse::<Hotkey>().unwrap().to_string(), s);
        }
        assert_eq!(" ctrl + alt + t".parse(), Ok(Hotkey::default()));
        for s in ["", "T", "Shift+T", "Ctrl", "Ctrl+F12", "Ctrl+F25", "Ctrl+A+B", "Ctrl+Ж", "Ctrl+;"] {
            assert!(s.parse::<Hotkey>().is_err(), "{s}");
        }
    }
}

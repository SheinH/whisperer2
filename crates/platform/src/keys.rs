//! Key names, their codes on each platform, and chords such as `Option+Z`.

use std::fmt;
use std::ops::{BitOr, BitOrAssign};
use std::str::FromStr;

struct KeyInfo {
    name: &'static str,
    mac: u16,
    windows: u16,
    /// Set for the modifier keys themselves, which can be hotkeys on their own.
    modifier: Modifiers,
}

const NONE: u16 = u16::MAX;

const fn key(name: &'static str, mac: u16, windows: u16) -> KeyInfo {
    KeyInfo { name, mac, windows, modifier: Modifiers::NONE }
}

const fn modifier(name: &'static str, mac: u16, windows: u16, modifier: Modifiers) -> KeyInfo {
    KeyInfo { name, mac, windows, modifier }
}

/// Letters and punctuation are named after their place on a US keyboard, whatever the layout.
#[rustfmt::skip]
static KEYS: &[KeyInfo] = &[
    key("A", 0, 0x41),
    key("B", 11, 0x42),
    key("C", 8, 0x43),
    key("D", 2, 0x44),
    key("E", 14, 0x45),
    key("F", 3, 0x46),
    key("G", 5, 0x47),
    key("H", 4, 0x48),
    key("I", 34, 0x49),
    key("J", 38, 0x4A),
    key("K", 40, 0x4B),
    key("L", 37, 0x4C),
    key("M", 46, 0x4D),
    key("N", 45, 0x4E),
    key("O", 31, 0x4F),
    key("P", 35, 0x50),
    key("Q", 12, 0x51),
    key("R", 15, 0x52),
    key("S", 1, 0x53),
    key("T", 17, 0x54),
    key("U", 32, 0x55),
    key("V", 9, 0x56),
    key("W", 13, 0x57),
    key("X", 7, 0x58),
    key("Y", 16, 0x59),
    key("Z", 6, 0x5A),
    key("0", 29, 0x30),
    key("1", 18, 0x31),
    key("2", 19, 0x32),
    key("3", 20, 0x33),
    key("4", 21, 0x34),
    key("5", 23, 0x35),
    key("6", 22, 0x36),
    key("7", 26, 0x37),
    key("8", 28, 0x38),
    key("9", 25, 0x39),
    key("F1", 122, 0x70),
    key("F2", 120, 0x71),
    key("F3", 99, 0x72),
    key("F4", 118, 0x73),
    key("F5", 96, 0x74),
    key("F6", 97, 0x75),
    key("F7", 98, 0x76),
    key("F8", 100, 0x77),
    key("F9", 101, 0x78),
    key("F10", 109, 0x79),
    key("F11", 103, 0x7A),
    key("F12", 111, 0x7B),
    key("F13", 105, 0x7C),
    key("F14", 107, 0x7D),
    key("F15", 113, 0x7E),
    key("F16", 106, 0x7F),
    key("F17", 64, 0x80),
    key("F18", 79, 0x81),
    key("F19", 80, 0x82),
    key("F20", 90, 0x83),
    key("=", 24, 0xBB),
    key("-", 27, 0xBD),
    key("[", 33, 0xDB),
    key("]", 30, 0xDD),
    key(";", 41, 0xBA),
    key("'", 39, 0xDE),
    key("\\", 42, 0xDC),
    key(",", 43, 0xBC),
    key(".", 47, 0xBE),
    key("/", 44, 0xBF),
    key("`", 50, 0xC0),
    key("Space", 49, 0x20),
    key("Tab", 48, 0x09),
    key("Enter", 36, 0x0D),
    key("KeypadEnter", 76, NONE),
    key("Escape", 53, 0x1B),
    key("Backspace", 51, 0x08),
    key("Delete", 117, 0x2E),
    key("Home", 115, 0x24),
    key("End", 119, 0x23),
    key("PageUp", 116, 0x21),
    key("PageDown", 121, 0x22),
    key("Left", 123, 0x25),
    key("Right", 124, 0x27),
    key("Up", 126, 0x26),
    key("Down", 125, 0x28),
    key("CapsLock", 57, 0x14),
    modifier("LeftCommand", 55, 0x5B, Modifiers::COMMAND),
    modifier("RightCommand", 54, 0x5C, Modifiers::COMMAND),
    modifier("LeftShift", 56, 0xA0, Modifiers::SHIFT),
    modifier("RightShift", 60, 0xA1, Modifiers::SHIFT),
    modifier("LeftOption", 58, 0xA4, Modifiers::OPTION),
    modifier("RightOption", 61, 0xA5, Modifiers::OPTION),
    modifier("LeftControl", 59, 0xA2, Modifiers::CONTROL),
    modifier("RightControl", 62, 0xA3, Modifiers::CONTROL),
];

/// A physical key.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Key(u8);

impl Key {
    /// Looks a key up by name, ignoring case.
    pub fn named(name: &str) -> Option<Self> {
        let name = match name.to_ascii_lowercase().as_str() {
            "return" => "Enter",
            "esc" => "Escape",
            "rightalt" => "RightOption",
            "leftalt" => "LeftOption",
            "rightctrl" => "RightControl",
            "leftctrl" => "LeftControl",
            "rightcmd" | "rightwin" => "RightCommand",
            "leftcmd" | "leftwin" => "LeftCommand",
            _ => name,
        };
        Self::find(|key| key.name.eq_ignore_ascii_case(name))
    }

    /// From a macOS virtual key code (`kVK_*`).
    pub fn from_mac(code: u16) -> Option<Self> {
        Self::find(|key| key.mac == code)
    }

    /// From a Windows virtual key code (`VK_*`).
    pub fn from_windows(code: u16) -> Option<Self> {
        Self::find(|key| key.windows == code && code != NONE)
    }

    pub fn mac_code(self) -> u16 {
        self.info().mac
    }

    pub fn windows_code(self) -> Option<u16> {
        Some(self.info().windows).filter(|code| *code != NONE)
    }

    pub fn name(self) -> &'static str {
        self.info().name
    }

    /// Which modifier this key is, or [`Modifiers::NONE`] for an ordinary key.
    pub fn as_modifier(self) -> Modifiers {
        self.info().modifier
    }

    pub fn is_enter(self) -> bool {
        matches!(self.name(), "Enter" | "KeypadEnter")
    }

    fn info(self) -> &'static KeyInfo {
        &KEYS[usize::from(self.0)]
    }

    fn find(matches: impl Fn(&KeyInfo) -> bool) -> Option<Self> {
        KEYS.iter().position(matches).and_then(|index| u8::try_from(index).ok()).map(Self)
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A set of modifier keys, without telling left from right.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Modifiers(u8);

impl Modifiers {
    pub const NONE: Self = Self(0);
    /// The Windows key on Windows.
    pub const COMMAND: Self = Self(1);
    pub const CONTROL: Self = Self(2);
    /// Alt on Windows.
    pub const OPTION: Self = Self(4);
    pub const SHIFT: Self = Self(8);

    const NAMES: [(Self, &'static str); 4] = [
        (Self::CONTROL, "Control"),
        (Self::OPTION, "Option"),
        (Self::SHIFT, "Shift"),
        (Self::COMMAND, "Command"),
    ];

    fn named(name: &str) -> Option<Self> {
        Some(match name.to_ascii_lowercase().as_str() {
            "command" | "cmd" | "win" | "super" => Self::COMMAND,
            "control" | "ctrl" => Self::CONTROL,
            "option" | "alt" => Self::OPTION,
            "shift" => Self::SHIFT,
            _ => return None,
        })
    }

    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    #[must_use]
    pub fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl BitOr for Modifiers {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl BitOrAssign for Modifiers {
    fn bitor_assign(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

/// A key together with the modifiers that must be held, written like `Option+Z`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Chord {
    pub key: Key,
    pub modifiers: Modifiers,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ChordError {
    #[error("\"{0}\" has an unknown key \"{1}\"")]
    UnknownKey(String, String),
    #[error("\"{0}\" has an unknown modifier \"{1}\" (use Command, Control, Option or Shift)")]
    UnknownModifier(String, String),
    #[error("\"{0}\": a modifier key such as RightOption can only be a hotkey on its own")]
    ModifierInChord(String),
}

impl FromStr for Chord {
    type Err = ChordError;

    fn from_str(text: &str) -> Result<Self, ChordError> {
        let mut parts: Vec<&str> = text.split('+').map(str::trim).collect();
        let key_name = parts.pop().unwrap_or_default();
        let key = Key::named(key_name)
            .ok_or_else(|| ChordError::UnknownKey(text.into(), key_name.into()))?;
        let mut modifiers = Modifiers::NONE;
        for part in parts {
            modifiers |= Modifiers::named(part)
                .ok_or_else(|| ChordError::UnknownModifier(text.into(), part.into()))?;
        }
        if !key.as_modifier().is_empty() && !modifiers.is_empty() {
            return Err(ChordError::ModifierInChord(text.into()));
        }
        Ok(Self { key, modifiers })
    }
}

impl TryFrom<String> for Chord {
    type Error = ChordError;
    fn try_from(text: String) -> Result<Self, ChordError> {
        text.parse()
    }
}

impl From<Chord> for String {
    fn from(chord: Chord) -> Self {
        chord.to_string()
    }
}

impl fmt::Display for Chord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (modifier, name) in Modifiers::NAMES {
            if self.modifiers.contains(modifier) {
                write!(f, "{name}+")?;
            }
        }
        f.write_str(self.key.name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn table_has_no_duplicates() {
        let mut names = HashSet::new();
        let mut mac = HashSet::new();
        let mut windows = HashSet::new();
        for key in KEYS {
            assert!(names.insert(key.name.to_ascii_lowercase()), "{}", key.name);
            assert!(mac.insert(key.mac), "{}", key.name);
            assert!(key.windows == NONE || windows.insert(key.windows), "{}", key.name);
        }
    }

    #[test]
    fn chords_round_trip() {
        for text in ["F13", "Option+Z", "=", "Control+Option+Shift+Command+Space", "RightOption"] {
            assert_eq!(text.parse::<Chord>().unwrap().to_string(), text);
        }
        assert_eq!("alt + z".parse::<Chord>(), "Option+Z".parse());
        assert_eq!("cmd+esc".parse::<Chord>(), "Command+Escape".parse());
    }

    #[test]
    fn bad_chords_say_what_is_wrong() {
        assert!(matches!("Option+Nope".parse::<Chord>(), Err(ChordError::UnknownKey(..))));
        assert!(matches!("Hyper+Z".parse::<Chord>(), Err(ChordError::UnknownModifier(..))));
        assert!(matches!(
            "Shift+RightOption".parse::<Chord>(),
            Err(ChordError::ModifierInChord(_))
        ));
        assert!("".parse::<Chord>().is_err());
    }
}

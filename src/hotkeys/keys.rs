//! Key combinations: parsing, display, and their Qt key codes.

use std::{fmt, str::FromStr};

/// A key plus modifiers, e.g. `ctrl+shift+print`. `key` is the lowercase
/// name GPUI reports for the key (`a`, `f5`, `print`, `pageup`, …).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Hotkey {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
    pub key: String,
}

/// A non-character key: its name, label and Qt key code.
struct Special {
    name: &'static str,
    label: &'static str,
    qt: u32,
}

const SPECIALS: &[Special] = &[
    Special {
        name: "print",
        label: "Print",
        qt: 0x0100_0009,
    },
    Special {
        name: "pause",
        label: "Pause",
        qt: 0x0100_0008,
    },
    Special {
        name: "scroll_lock",
        label: "Scroll Lock",
        qt: 0x0100_0026,
    },
    Special {
        name: "insert",
        label: "Insert",
        qt: 0x0100_0006,
    },
    Special {
        name: "delete",
        label: "Delete",
        qt: 0x0100_0007,
    },
    Special {
        name: "home",
        label: "Home",
        qt: 0x0100_0010,
    },
    Special {
        name: "end",
        label: "End",
        qt: 0x0100_0011,
    },
    Special {
        name: "pageup",
        label: "Page Up",
        qt: 0x0100_0016,
    },
    Special {
        name: "pagedown",
        label: "Page Down",
        qt: 0x0100_0017,
    },
    Special {
        name: "left",
        label: "Left",
        qt: 0x0100_0012,
    },
    Special {
        name: "up",
        label: "Up",
        qt: 0x0100_0013,
    },
    Special {
        name: "right",
        label: "Right",
        qt: 0x0100_0014,
    },
    Special {
        name: "down",
        label: "Down",
        qt: 0x0100_0015,
    },
    Special {
        name: "space",
        label: "Space",
        qt: 0x20,
    },
    Special {
        name: "tab",
        label: "Tab",
        qt: 0x0100_0001,
    },
    Special {
        name: "enter",
        label: "Enter",
        qt: 0x0100_0004,
    },
    Special {
        name: "backspace",
        label: "Backspace",
        qt: 0x0100_0003,
    },
    Special {
        name: "menu",
        label: "Menu",
        qt: 0x0100_0055,
    },
];

const QT_SHIFT: u32 = 0x0200_0000;
const QT_CTRL: u32 = 0x0400_0000;
const QT_ALT: u32 = 0x0800_0000;
const QT_META: u32 = 0x1000_0000;

/// What is known about one key.
struct KeyInfo {
    label: String,
    qt: u32,
    /// Whether the key types text, and so needs a modifier to be a shortcut.
    types_text: bool,
}

fn key_info(name: &str) -> Option<KeyInfo> {
    if let Some(special) = SPECIALS.iter().find(|special| special.name == name) {
        return Some(KeyInfo {
            label: special.label.to_owned(),
            qt: special.qt,
            types_text: matches!(
                name,
                "space"
                    | "tab"
                    | "enter"
                    | "backspace"
                    | "delete"
                    | "left"
                    | "right"
                    | "up"
                    | "down"
                    | "home"
                    | "end"
                    | "pageup"
                    | "pagedown"
                    | "insert"
            ),
        });
    }
    if let Some(number) = name.strip_prefix('f').and_then(|n| n.parse::<u32>().ok())
        && (1..=24).contains(&number)
    {
        return Some(KeyInfo {
            label: format!("F{number}"),
            qt: 0x0100_0030 + number - 1,
            types_text: false,
        });
    }
    let mut chars = name.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return None;
    };
    if c.is_ascii_lowercase() || c.is_ascii_digit() {
        return Some(KeyInfo {
            label: c.to_ascii_uppercase().to_string(),
            // Qt uses the uppercase ASCII code.
            qt: c.to_ascii_uppercase() as u32,
            types_text: true,
        });
    }
    // Punctuation: Qt key codes equal the character codes.
    if !",./;'[]\\-=`".contains(c) {
        return None;
    }
    Some(KeyInfo {
        label: c.to_string(),
        qt: c as u32,
        types_text: true,
    })
}

/// Maps the spellings people and keyboards use onto key names.
fn canonical_key(name: &str) -> String {
    match name {
        "printscreen" | "prtsc" | "prtscn" | "prtscr" | "print_screen" | "sys_req" | "sysrq" => {
            "print"
        }
        "return" => "enter",
        "prior" | "page_up" | "pgup" => "pageup",
        "next" | "page_down" | "pgdn" => "pagedown",
        "ins" => "insert",
        "del" => "delete",
        "scrolllock" => "scroll_lock",
        other => other,
    }
    .to_owned()
}

impl Hotkey {
    /// Builds a hotkey from a pressed key. Returns `None` for keys that
    /// cannot be global shortcuts (unknown keys, or a text key with no
    /// Ctrl/Alt/Meta, which would swallow ordinary typing).
    pub fn from_press(ctrl: bool, alt: bool, shift: bool, meta: bool, key: &str) -> Option<Hotkey> {
        let key = canonical_key(&key.to_lowercase());
        let info = key_info(&key)?;
        if info.types_text && !(ctrl || alt || meta) {
            return None;
        }
        Some(Hotkey {
            ctrl,
            alt,
            shift,
            meta,
            key,
        })
    }

    /// Text for a keycap, e.g. `Ctrl + Shift + Print`.
    pub fn label(&self) -> String {
        let mut parts = Vec::new();
        if self.meta {
            parts.push("Meta".to_owned());
        }
        if self.ctrl {
            parts.push("Ctrl".to_owned());
        }
        if self.alt {
            parts.push("Alt".to_owned());
        }
        if self.shift {
            parts.push("Shift".to_owned());
        }
        parts.push(
            key_info(&self.key)
                .map(|info| info.label)
                .unwrap_or_else(|| self.key.clone()),
        );
        parts.join(" + ")
    }

    /// The combined Qt key code KDE's KGlobalAccel uses.
    pub fn qt_code(&self) -> Option<i32> {
        let mut code = key_info(&self.key)?.qt;
        if self.shift {
            code |= QT_SHIFT;
        }
        if self.ctrl {
            code |= QT_CTRL;
        }
        if self.alt {
            code |= QT_ALT;
        }
        if self.meta {
            code |= QT_META;
        }
        Some(code as i32)
    }
}

impl fmt::Display for Hotkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (held, name) in [
            (self.meta, "meta"),
            (self.ctrl, "ctrl"),
            (self.alt, "alt"),
            (self.shift, "shift"),
        ] {
            if held {
                write!(f, "{name}+")?;
            }
        }
        f.write_str(&self.key)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct ParseError(pub String);

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid shortcut: {}", self.0)
    }
}

impl std::error::Error for ParseError {}

impl FromStr for Hotkey {
    type Err = ParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut hotkey = Hotkey {
            ctrl: false,
            alt: false,
            shift: false,
            meta: false,
            key: String::new(),
        };
        let lowered = text.trim().to_lowercase();
        // `+` and `-` both separate parts; a trailing separator is the key
        // itself (`ctrl+-` is Ctrl with the minus key).
        let mut parts: Vec<&str> = lowered.split(['+', '-']).map(str::trim).collect();
        if parts.len() >= 2 && parts[parts.len() - 1].is_empty() {
            parts.pop();
            parts.pop();
            let separator = &lowered[lowered.len() - 1..];
            parts.push(if separator == "+" { "=" } else { "-" });
        }
        let Some((key, modifiers)) = parts.split_last() else {
            return Err(ParseError(format!("{text:?} is empty")));
        };
        for modifier in modifiers {
            match *modifier {
                "ctrl" | "control" => hotkey.ctrl = true,
                "alt" | "option" => hotkey.alt = true,
                "shift" => hotkey.shift = true,
                "meta" | "super" | "win" | "cmd" | "logo" => hotkey.meta = true,
                other => {
                    return Err(ParseError(format!(
                        "unknown modifier {other:?} in {text:?}"
                    )));
                }
            }
        }
        hotkey.key = canonical_key(key);
        if key_info(&hotkey.key).is_none() {
            return Err(ParseError(format!("unknown key {key:?} in {text:?}")));
        }
        Ok(hotkey)
    }
}

/// Parses a configured shortcut; empty text means "none".
pub fn parse_optional(text: &str) -> Result<Option<Hotkey>, ParseError> {
    if text.trim().is_empty() {
        Ok(None)
    } else {
        text.parse().map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hotkey(text: &str) -> Hotkey {
        text.parse().unwrap()
    }

    #[test]
    fn parses_and_prints_canonically() {
        let key = hotkey("Shift + Control+PrintScreen");
        assert!(key.ctrl && key.shift && !key.alt && !key.meta);
        assert_eq!(key.key, "print");
        assert_eq!(key.to_string(), "ctrl+shift+print");
        assert_eq!(hotkey(&key.to_string()), key);
        assert_eq!(key.label(), "Ctrl + Shift + Print");
    }

    #[test]
    fn accepts_gpui_style_dashes() {
        assert_eq!(hotkey("ctrl-alt-f5").to_string(), "ctrl+alt+f5");
        assert_eq!(hotkey("ctrl+-").key, "-");
        assert_eq!(hotkey("ctrl--").key, "-");
    }

    #[test]
    fn rejects_nonsense() {
        assert!("".parse::<Hotkey>().is_err());
        assert!("ctrl+".parse::<Hotkey>().is_ok_and(|key| key.key == "="));
        assert!("hyper+a".parse::<Hotkey>().is_err());
        assert!("ctrl+notakey".parse::<Hotkey>().is_err());
        assert_eq!(parse_optional("  "), Ok(None));
    }

    #[test]
    fn qt_codes_match_qt_namespace() {
        // Qt::Key_Print is 0x01000009; Qt::CTRL 0x04000000; Qt::SHIFT 0x02000000.
        assert_eq!(hotkey("print").qt_code(), Some(0x0100_0009));
        assert_eq!(hotkey("ctrl+print").qt_code(), Some(0x0500_0009));
        assert_eq!(hotkey("ctrl+shift+print").qt_code(), Some(0x0700_0009));
        // Letters are plain ASCII; Qt::Key_F5 is 0x01000034.
        assert_eq!(hotkey("meta+g").qt_code(), Some(0x1000_0047));
        assert_eq!(hotkey("alt+f5").qt_code(), Some(0x0900_0034));
    }

    #[test]
    fn presses_that_would_swallow_typing_are_refused() {
        assert!(Hotkey::from_press(false, false, false, false, "a").is_none());
        assert!(Hotkey::from_press(false, false, true, false, "a").is_none());
        assert!(Hotkey::from_press(false, false, false, false, "space").is_none());
        assert!(Hotkey::from_press(true, false, false, false, "a").is_some());
        // Keys that type nothing may stand alone.
        assert!(Hotkey::from_press(false, false, false, false, "print").is_some());
        assert!(Hotkey::from_press(false, false, false, false, "f9").is_some());
        // Alt+Print arrives as SysRq on most layouts.
        let sysrq = Hotkey::from_press(false, true, false, false, "sys_req").unwrap();
        assert_eq!(sysrq.to_string(), "alt+print");
        assert!(Hotkey::from_press(true, false, false, false, "control").is_none());
    }
}

//! The app's keyboard shortcuts: actions, their default keys, the keys the
//! user chose instead, and turning key events into chords like
//! "Ctrl+Shift+K". Keys that only make sense in one place (arrows in lists,
//! Enter, Esc, F2 and Delete in the tree) are not shortcuts and stay fixed.

use std::collections::BTreeMap;

use slint::platform::Key;

use crate::terminal::input::Modifiers;

/// Each action can have this many keys.
pub const MAX_KEYS: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    Switcher,
    Git,
    Changes,
    Shell,
    PreviousSession,
    NextSession,
    NewSession,
    Settings,
    Find,
    Copy,
    Paste,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    PageUp,
    PageDown,
}

/// Where an action works: anywhere in a workspace window, or only in a
/// terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Window,
    Terminal,
}

pub struct ActionInfo {
    pub action: Action,
    /// Name in the configuration file and for the user interface.
    pub id: &'static str,
    pub group: Group,
    pub defaults: &'static [&'static str],
}

pub const ACTIONS: &[ActionInfo] = &[
    ActionInfo {
        action: Action::Switcher,
        id: "switcher",
        group: Group::Window,
        defaults: &["Ctrl+Shift+K"],
    },
    ActionInfo {
        action: Action::Git,
        id: "git",
        group: Group::Window,
        defaults: &["Ctrl+Shift+G"],
    },
    ActionInfo {
        action: Action::Changes,
        id: "changes",
        group: Group::Window,
        defaults: &["Ctrl+Shift+E"],
    },
    ActionInfo {
        action: Action::Shell,
        id: "shell",
        group: Group::Window,
        defaults: &["Ctrl+Shift+T", "Ctrl+`"],
    },
    ActionInfo {
        action: Action::PreviousSession,
        id: "previous-session",
        group: Group::Window,
        defaults: &["Ctrl+Shift+Up"],
    },
    ActionInfo {
        action: Action::NextSession,
        id: "next-session",
        group: Group::Window,
        defaults: &["Ctrl+Shift+Down"],
    },
    ActionInfo {
        action: Action::NewSession,
        id: "new-session",
        group: Group::Window,
        defaults: &["Ctrl+Shift+N"],
    },
    ActionInfo {
        action: Action::Settings,
        id: "settings",
        group: Group::Window,
        defaults: &["Ctrl+,"],
    },
    ActionInfo {
        action: Action::Find,
        id: "find",
        group: Group::Terminal,
        defaults: &["Ctrl+Shift+F"],
    },
    ActionInfo {
        action: Action::Copy,
        id: "copy",
        group: Group::Terminal,
        defaults: &["Ctrl+Shift+C"],
    },
    ActionInfo {
        action: Action::Paste,
        id: "paste",
        group: Group::Terminal,
        defaults: &["Ctrl+Shift+V"],
    },
    ActionInfo {
        action: Action::ZoomIn,
        id: "zoom-in",
        group: Group::Terminal,
        defaults: &["Ctrl+=", "Ctrl++"],
    },
    ActionInfo {
        action: Action::ZoomOut,
        id: "zoom-out",
        group: Group::Terminal,
        defaults: &["Ctrl+-"],
    },
    ActionInfo {
        action: Action::ZoomReset,
        id: "zoom-reset",
        group: Group::Terminal,
        defaults: &["Ctrl+0"],
    },
    ActionInfo {
        action: Action::PageUp,
        id: "page-up",
        group: Group::Terminal,
        defaults: &["Shift+PageUp"],
    },
    ActionInfo {
        action: Action::PageDown,
        id: "page-down",
        group: Group::Terminal,
        defaults: &["Shift+PageDown"],
    },
];

pub fn info(action: Action) -> &'static ActionInfo {
    ACTIONS
        .iter()
        .find(|info| info.action == action)
        .expect("every action is listed")
}

pub fn by_id(id: &str) -> Option<&'static ActionInfo> {
    ACTIONS.iter().find(|info| info.id == id)
}

/// Names of keys without a character, as Slint reports them.
const NAMED: &[(Key, &str)] = &[
    (Key::UpArrow, "Up"),
    (Key::DownArrow, "Down"),
    (Key::LeftArrow, "Left"),
    (Key::RightArrow, "Right"),
    (Key::Home, "Home"),
    (Key::End, "End"),
    (Key::PageUp, "PageUp"),
    (Key::PageDown, "PageDown"),
    (Key::Insert, "Insert"),
    (Key::Delete, "Delete"),
    (Key::Backspace, "Backspace"),
    (Key::Tab, "Tab"),
    (Key::Return, "Enter"),
    (Key::Escape, "Escape"),
    (Key::F1, "F1"),
    (Key::F2, "F2"),
    (Key::F3, "F3"),
    (Key::F4, "F4"),
    (Key::F5, "F5"),
    (Key::F6, "F6"),
    (Key::F7, "F7"),
    (Key::F8, "F8"),
    (Key::F9, "F9"),
    (Key::F10, "F10"),
    (Key::F11, "F11"),
    (Key::F12, "F12"),
];

/// Keys that are only modifiers: pressing them alone makes no chord.
const MODIFIER_KEYS: &[Key] = &[
    Key::Shift,
    Key::ShiftR,
    Key::Control,
    Key::ControlR,
    Key::Alt,
    Key::AltGr,
    Key::Meta,
    Key::MetaR,
    Key::CapsLock,
];

/// The key of an event: a name, an upper-case letter or another character.
/// Returns whether Shift is part of the character (as in "+" or "_").
fn key_name(text: &str) -> Option<(String, bool)> {
    let mut chars = text.chars();
    let first = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    if MODIFIER_KEYS.iter().any(|key| char::from(*key) == first) {
        return None;
    }
    if let Some((_, name)) = NAMED.iter().find(|(key, _)| char::from(*key) == first) {
        return Some(((*name).to_owned(), false));
    }
    // With Ctrl held, letters arrive as control characters.
    let first = match first as u32 {
        0 => ' ',
        code @ 1..=26 => char::from(b'a' + code as u8 - 1),
        0x1c => '\\',
        0x1d => ']',
        0x1e => '^',
        0x1f => '_',
        _ => first,
    };
    if first == ' ' {
        return Some(("Space".to_owned(), false));
    }
    if first.is_control() {
        return None;
    }
    if first.is_alphabetic() {
        return Some((first.to_uppercase().collect(), false));
    }
    // Other characters already say whether Shift was used.
    Some((first.to_string(), true))
}

/// A key event as a chord, e.g. "Ctrl+Shift+K"; `None` for a modifier key
/// alone.
pub fn chord(text: &str, modifiers: Modifiers) -> Option<String> {
    let (key, shift_in_key) = key_name(text)?;
    Some(join(
        Modifiers {
            shift: modifiers.shift && !shift_in_key,
            ..modifiers
        },
        &key,
    ))
}

fn join(modifiers: Modifiers, key: &str) -> String {
    let mut chord = String::new();
    for (on, name) in [
        (modifiers.control, "Ctrl+"),
        (modifiers.alt, "Alt+"),
        (modifiers.shift, "Shift+"),
        (modifiers.meta, "Super+"),
    ] {
        if on {
            chord.push_str(name);
        }
    }
    chord.push_str(key);
    chord
}

/// A chord as written in the configuration, in the form `chord` gives;
/// `None` when it is not one.
pub fn parse(text: &str) -> Option<String> {
    let text = text.trim();
    let (prefix, key) = if let Some(prefix) = text.strip_suffix("++") {
        (prefix, "+")
    } else {
        match text.rfind('+') {
            Some(at) => (&text[..at], &text[at + 1..]),
            None => ("", text),
        }
    };
    let mut modifiers = Modifiers::default();
    for part in prefix.split('+').filter(|part| !part.is_empty()) {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => modifiers.control = true,
            "alt" => modifiers.alt = true,
            "shift" => modifiers.shift = true,
            "super" | "meta" | "win" | "cmd" => modifiers.meta = true,
            _ => return None,
        }
    }
    let named = NAMED
        .iter()
        .find(|(_, name)| name.eq_ignore_ascii_case(key))
        .map(|(_, name)| (*name).to_owned());
    let key = match named {
        Some(name) => name,
        None if key.eq_ignore_ascii_case("space") => "Space".to_owned(),
        None => {
            let mut chars = key.chars();
            let (Some(first), None) = (chars.next(), chars.next()) else {
                return None;
            };
            if first.is_alphabetic() {
                first.to_uppercase().collect()
            } else if first.is_control() || first.is_whitespace() {
                return None;
            } else {
                first.to_string()
            }
        }
    };
    Some(join(modifiers, &key))
}

fn split(chord: &str) -> (Modifiers, &str) {
    let mut modifiers = Modifiers::default();
    let mut rest = chord;
    loop {
        let next = [("Ctrl+", 0), ("Alt+", 1), ("Shift+", 2), ("Super+", 3)]
            .iter()
            .find_map(|(prefix, which)| rest.strip_prefix(prefix).map(|tail| (tail, *which)));
        let Some((tail, which)) = next.filter(|(tail, _)| !tail.is_empty()) else {
            return (modifiers, rest);
        };
        match which {
            0 => modifiers.control = true,
            1 => modifiers.alt = true,
            2 => modifiers.shift = true,
            _ => modifiers.meta = true,
        }
        rest = tail;
    }
}

/// The keys of a chord as shown on key caps: `["Ctrl", "Shift", "↑"]`.
pub fn caps(chord: &str) -> Vec<String> {
    let (modifiers, key) = split(chord);
    let mut caps: Vec<String> = [
        (modifiers.control, "Ctrl"),
        (modifiers.alt, "Alt"),
        (modifiers.shift, "Shift"),
        (modifiers.meta, "Super"),
    ]
    .iter()
    .filter(|(on, _)| *on)
    .map(|(_, name)| (*name).to_owned())
    .collect();
    let key = match key {
        "Up" => "↑",
        "Down" => "↓",
        "Left" => "←",
        "Right" => "→",
        "PageUp" => "PgUp",
        "PageDown" => "PgDn",
        "Escape" => "Esc",
        "Delete" => "Del",
        "Backspace" => "⌫",
        other => other,
    };
    caps.push(key.to_owned());
    caps
}

/// A chord as text for hints, e.g. "Ctrl+Shift+↑".
pub fn pretty(chord: &str) -> String {
    caps(chord).join("+")
}

fn is_function_key(key: &str) -> bool {
    key.strip_prefix('F')
        .and_then(|number| number.parse::<u8>().ok())
        .is_some_and(|number| (1..=12).contains(&number))
}

/// Whether a chord may be a shortcut: it must not be plain typing, so a key
/// that types needs Ctrl, Alt or Super; other keys need some modifier,
/// except F1–F12.
pub fn allowed(chord: &str) -> bool {
    let (modifiers, key) = split(chord);
    let typing = key.chars().count() == 1 || key == "Space";
    if typing {
        modifiers.control || modifiers.alt || modifiers.meta
    } else {
        is_function_key(key)
            || modifiers.control
            || modifiers.alt
            || modifiers.meta
            || modifiers.shift
    }
}

/// Whether programs in a terminal (Claude Code, shells) use the chord, so
/// that taking it away from them is worth a warning: Ctrl or Alt (not
/// both) with a letter, an arrow or an editing key, without Shift.
pub fn used_by_terminals(chord: &str) -> bool {
    let (modifiers, key) = split(chord);
    // Ctrl+Alt together is rare in terminal programs.
    if modifiers.shift || modifiers.meta || modifiers.control == modifiers.alt {
        return false;
    }
    let letter = key.chars().count() == 1 && key.chars().all(char::is_alphabetic);
    letter
        || matches!(
            key,
            "Up" | "Down"
                | "Left"
                | "Right"
                | "Home"
                | "End"
                | "Backspace"
                | "Delete"
                | "_"
                | "Space"
                | "["
                | "]"
                | "\\"
        )
}

/// The keys of every action: the defaults, replaced by the user's choice
/// where there is one.
#[derive(Debug, Clone)]
pub struct Keymap {
    keys: Vec<(Action, Vec<String>)>,
}

impl Keymap {
    /// `chosen` maps action ids to keys, as the configuration stores them;
    /// an empty list leaves an action without keys.
    pub fn new(chosen: &BTreeMap<String, Vec<String>>) -> Self {
        let keys = ACTIONS
            .iter()
            .map(|info| {
                let keys: Vec<String> = match chosen.get(info.id) {
                    Some(keys) => keys
                        .iter()
                        .filter_map(|key| parse(key))
                        .filter(|key| allowed(key))
                        .take(MAX_KEYS)
                        .collect(),
                    None => info.defaults.iter().map(|key| (*key).to_owned()).collect(),
                };
                (info.action, keys)
            })
            .collect();
        Self { keys }
    }

    pub fn action(&self, chord: &str) -> Option<Action> {
        self.keys
            .iter()
            .find(|(_, keys)| keys.iter().any(|key| key == chord))
            .map(|(action, _)| *action)
    }

    pub fn keys(&self, action: Action) -> &[String] {
        self.keys
            .iter()
            .find(|(candidate, _)| *candidate == action)
            .map(|(_, keys)| keys.as_slice())
            .unwrap_or_default()
    }

    /// The action of a key event, if it is a shortcut.
    pub fn of_event(&self, text: &str, modifiers: Modifiers) -> Option<Action> {
        self.action(&chord(text, modifiers)?)
    }
}

/// Whether an action has exactly its default keys.
pub fn is_default(action: Action, keys: &[String]) -> bool {
    let defaults = info(action).defaults;
    keys.len() == defaults.len()
        && keys
            .iter()
            .zip(defaults)
            .all(|(key, default)| key == default)
}

/// What to store: only the actions whose keys differ from the defaults.
pub fn changed(keymap: &Keymap) -> BTreeMap<String, Vec<String>> {
    ACTIONS
        .iter()
        .filter(|info| !is_default(info.action, keymap.keys(info.action)))
        .map(|info| (info.id.to_owned(), keymap.keys(info.action).to_vec()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mods(control: bool, alt: bool, shift: bool) -> Modifiers {
        Modifiers {
            control,
            alt,
            shift,
            meta: false,
        }
    }

    #[test]
    fn events_become_chords() {
        let key = |key: Key| char::from(key).to_string();
        assert_eq!(
            chord("\u{b}", mods(true, false, true)).as_deref(),
            Some("Ctrl+Shift+K")
        );
        assert_eq!(
            chord("K", mods(true, false, true)).as_deref(),
            Some("Ctrl+Shift+K")
        );
        assert_eq!(
            chord("k", mods(true, false, false)).as_deref(),
            Some("Ctrl+K")
        );
        assert_eq!(
            chord("+", mods(true, false, true)).as_deref(),
            Some("Ctrl++")
        );
        assert_eq!(
            chord("\u{1f}", mods(true, false, true)).as_deref(),
            Some("Ctrl+_")
        );
        assert_eq!(
            chord(",", mods(true, false, false)).as_deref(),
            Some("Ctrl+,")
        );
        assert_eq!(
            chord(&key(Key::PageUp), mods(false, false, true)).as_deref(),
            Some("Shift+PageUp")
        );
        assert_eq!(
            chord(&key(Key::UpArrow), mods(true, false, true)).as_deref(),
            Some("Ctrl+Shift+Up")
        );
        assert_eq!(chord(&key(Key::Shift), mods(false, false, true)), None);
        assert_eq!(chord(&key(Key::Control), mods(true, false, false)), None);
    }

    #[test]
    fn parsing_normalizes() {
        assert_eq!(parse("ctrl+shift+k").as_deref(), Some("Ctrl+Shift+K"));
        assert_eq!(parse("Shift+Ctrl+K").as_deref(), Some("Ctrl+Shift+K"));
        assert_eq!(parse("Ctrl++").as_deref(), Some("Ctrl++"));
        assert_eq!(parse("Ctrl+pageup").as_deref(), Some("Ctrl+PageUp"));
        assert_eq!(parse("F5").as_deref(), Some("F5"));
        assert_eq!(parse("Hyper+K"), None);
        assert_eq!(parse("Ctrl+KK"), None);
        for info in ACTIONS {
            for key in info.defaults {
                assert_eq!(parse(key).as_deref(), Some(*key), "{}", info.id);
                assert!(allowed(key), "{key}");
            }
        }
    }

    #[test]
    fn caps_for_display() {
        assert_eq!(caps("Ctrl+Shift+Up"), ["Ctrl", "Shift", "↑"]);
        assert_eq!(caps("Ctrl++"), ["Ctrl", "+"]);
        assert_eq!(pretty("Shift+PageDown"), "Shift+PgDn");
    }

    #[test]
    fn plain_typing_is_no_shortcut() {
        assert!(!allowed("K"));
        assert!(!allowed("Shift+K"));
        assert!(!allowed("Space"));
        assert!(!allowed("Up"));
        assert!(allowed("Shift+PageUp"));
        assert!(allowed("F5"));
        assert!(allowed("Alt+K"));
        assert!(used_by_terminals("Ctrl+R"));
        assert!(used_by_terminals("Alt+B"));
        assert!(!used_by_terminals("Ctrl+Shift+R"));
        assert!(!used_by_terminals("Ctrl+,"));
        assert!(!used_by_terminals("Ctrl+Alt+K"));
    }

    #[test]
    fn chosen_keys_replace_defaults() {
        let mut chosen = BTreeMap::new();
        chosen.insert("find".to_owned(), vec!["ctrl+alt+f".to_owned()]);
        chosen.insert("switcher".to_owned(), Vec::new());
        chosen.insert("git".to_owned(), vec!["G".to_owned()]);
        let keymap = Keymap::new(&chosen);
        assert_eq!(keymap.action("Ctrl+Alt+F"), Some(Action::Find));
        assert_eq!(keymap.action("Ctrl+Shift+F"), None);
        assert_eq!(keymap.action("Ctrl+Shift+K"), None);
        // A key that would take plain typing is dropped.
        assert!(keymap.keys(Action::Git).is_empty());
        assert_eq!(keymap.action("Ctrl+`"), Some(Action::Shell));
        let stored = changed(&keymap);
        assert_eq!(stored.len(), 3);
        assert_eq!(stored["find"], ["Ctrl+Alt+F"]);
        assert!(changed(&Keymap::new(&BTreeMap::new())).is_empty());
    }
}

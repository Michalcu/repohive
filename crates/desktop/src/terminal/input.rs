//! Translating keys and mouse events into the bytes a terminal program reads.

use alacritty_terminal::term::TermMode;
use slint::platform::Key;

#[derive(Debug, Clone, Copy, Default)]
pub struct Modifiers {
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
}

impl Modifiers {
    /// The xterm modifier parameter (1 + bits), or `None` without modifiers.
    fn param(self) -> Option<u8> {
        let bits = (self.shift as u8) | ((self.alt as u8) << 1) | ((self.control as u8) << 2);
        (bits != 0).then_some(1 + bits)
    }
}

/// What a key press should do in the terminal view.
#[derive(Debug, PartialEq, Eq)]
pub enum KeyAction {
    Send(Vec<u8>),
    Copy,
    Paste,
    /// Ctrl+V: Claude Code pastes an image from the clipboard with it.
    ControlV,
    /// Not handled by the terminal (left to the app, e.g. shortcuts).
    Ignore,
}

fn special(text: &str) -> Option<Key> {
    const KEYS: &[Key] = &[
        Key::UpArrow,
        Key::DownArrow,
        Key::LeftArrow,
        Key::RightArrow,
        Key::Home,
        Key::End,
        Key::PageUp,
        Key::PageDown,
        Key::Insert,
        Key::Delete,
        Key::F1,
        Key::F2,
        Key::F3,
        Key::F4,
        Key::F5,
        Key::F6,
        Key::F7,
        Key::F8,
        Key::F9,
        Key::F10,
        Key::F11,
        Key::F12,
        Key::Backspace,
        Key::Tab,
        Key::Backtab,
        Key::Return,
        Key::Escape,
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
    let mut chars = text.chars();
    let first = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    KEYS.iter().copied().find(|key| char::from(*key) == first)
}

/// Translates a key press. `text` is what Slint reports for the event.
pub fn key_action(text: &str, modifiers: Modifiers, mode: TermMode) -> KeyAction {
    if text.is_empty() {
        return KeyAction::Ignore;
    }
    if modifiers.control && modifiers.shift {
        match text.to_ascii_lowercase().as_str() {
            "c" | "\u{3}" => return KeyAction::Copy,
            "v" | "\u{16}" => return KeyAction::Paste,
            _ => {}
        }
    }
    if modifiers.control
        && !modifiers.shift
        && !modifiers.alt
        && matches!(text.to_ascii_lowercase().as_str(), "v" | "\u{16}")
    {
        return KeyAction::ControlV;
    }
    if let Some(key) = special(text) {
        return special_key(key, modifiers, mode);
    }

    let mut bytes = Vec::new();
    let mut chars = text.chars();
    let single = match (chars.next(), chars.next()) {
        (Some(ch), None) => Some(ch),
        _ => None,
    };
    if let Some(ch) = single
        && modifiers.control
        && !modifiers.meta
    {
        if let Some(control) = control_byte(ch) {
            if modifiers.alt {
                bytes.push(0x1b);
            }
            bytes.push(control);
            return KeyAction::Send(bytes);
        }
        if (ch as u32) < 0x20 {
            // Some platforms already deliver the control character.
            if modifiers.alt {
                bytes.push(0x1b);
            }
            bytes.push(ch as u8);
            return KeyAction::Send(bytes);
        }
        return KeyAction::Ignore;
    }
    if modifiers.meta {
        return KeyAction::Ignore;
    }
    if modifiers.alt {
        bytes.push(0x1b);
    }
    bytes.extend_from_slice(text.as_bytes());
    KeyAction::Send(bytes)
}

fn control_byte(ch: char) -> Option<u8> {
    match ch {
        'a'..='z' => Some(ch as u8 - b'a' + 1),
        'A'..='Z' => Some(ch as u8 - b'A' + 1),
        '@' | ' ' | '2' => Some(0),
        '[' | '3' => Some(0x1b),
        '\\' | '4' => Some(0x1c),
        ']' | '5' => Some(0x1d),
        '^' | '6' => Some(0x1e),
        '_' | '-' | '7' => Some(0x1f),
        '8' | '?' => Some(0x7f),
        _ => None,
    }
}

fn special_key(key: Key, modifiers: Modifiers, mode: TermMode) -> KeyAction {
    let param = modifiers.param();
    let app_cursor = mode.contains(TermMode::APP_CURSOR);
    let csi_letter = |letter: char| -> Vec<u8> {
        match param {
            Some(param) => format!("\x1b[1;{param}{letter}").into_bytes(),
            None if app_cursor => format!("\x1bO{letter}").into_bytes(),
            None => format!("\x1b[{letter}").into_bytes(),
        }
    };
    let csi_tilde = |number: u8| -> Vec<u8> {
        match param {
            Some(param) => format!("\x1b[{number};{param}~").into_bytes(),
            None => format!("\x1b[{number}~").into_bytes(),
        }
    };
    let ss3 = |letter: char| -> Vec<u8> {
        match param {
            Some(param) => format!("\x1b[1;{param}{letter}").into_bytes(),
            None => format!("\x1bO{letter}").into_bytes(),
        }
    };
    let bytes = match key {
        Key::UpArrow => csi_letter('A'),
        Key::DownArrow => csi_letter('B'),
        Key::RightArrow => csi_letter('C'),
        Key::LeftArrow => csi_letter('D'),
        Key::Home => csi_letter('H'),
        Key::End => csi_letter('F'),
        Key::PageUp => csi_tilde(5),
        Key::PageDown => csi_tilde(6),
        Key::Insert => csi_tilde(2),
        Key::Delete => csi_tilde(3),
        Key::F1 => ss3('P'),
        Key::F2 => ss3('Q'),
        Key::F3 => ss3('R'),
        Key::F4 => ss3('S'),
        Key::F5 => csi_tilde(15),
        Key::F6 => csi_tilde(17),
        Key::F7 => csi_tilde(18),
        Key::F8 => csi_tilde(19),
        Key::F9 => csi_tilde(20),
        Key::F10 => csi_tilde(21),
        Key::F11 => csi_tilde(23),
        Key::F12 => csi_tilde(24),
        Key::Backspace => {
            let mut bytes = Vec::new();
            if modifiers.alt {
                bytes.push(0x1b);
            }
            bytes.push(if modifiers.control { 0x08 } else { 0x7f });
            bytes
        }
        Key::Tab if modifiers.shift => b"\x1b[Z".to_vec(),
        Key::Tab => b"\t".to_vec(),
        Key::Backtab => b"\x1b[Z".to_vec(),
        // Claude Code reads Escape + Enter as a new line in the prompt.
        Key::Return if modifiers.shift || modifiers.alt => b"\x1b\r".to_vec(),
        Key::Return => b"\r".to_vec(),
        Key::Escape => b"\x1b".to_vec(),
        _ => return KeyAction::Ignore,
    };
    KeyAction::Send(bytes)
}

/// Mouse buttons as terminal protocols number them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left = 0,
    Middle = 1,
    Right = 2,
    WheelUp = 64,
    WheelDown = 65,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseKind {
    Press,
    Release,
    Motion,
}

/// A mouse report for programs that enabled mouse tracking, or `None` when
/// the event should not be reported. `column` and `line` are zero-based.
pub fn mouse_report(
    button: MouseButton,
    kind: MouseKind,
    column: usize,
    line: usize,
    modifiers: Modifiers,
    mode: TermMode,
) -> Option<Vec<u8>> {
    if !mode.intersects(TermMode::MOUSE_MODE) {
        return None;
    }
    if kind == MouseKind::Motion && !mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION)
    {
        return None;
    }
    let mut code = button as u8;
    if kind == MouseKind::Motion {
        code += 32;
    }
    if modifiers.shift {
        code += 4;
    }
    if modifiers.alt {
        code += 8;
    }
    if modifiers.control {
        code += 16;
    }
    if mode.contains(TermMode::SGR_MOUSE) {
        let suffix = if kind == MouseKind::Release { 'm' } else { 'M' };
        return Some(format!("\x1b[<{code};{};{}{suffix}", column + 1, line + 1).into_bytes());
    }
    // Legacy X10 encoding; releases do not tell the button.
    let code = if kind == MouseKind::Release {
        3 + (code & !3)
    } else {
        code
    };
    let encode = |value: usize| (32 + 1 + value).min(255) as u8;
    Some(vec![
        0x1b,
        b'[',
        b'M',
        32 + code,
        encode(column),
        encode(line),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send(text: &str, modifiers: Modifiers) -> Vec<u8> {
        match key_action(text, modifiers, TermMode::empty()) {
            KeyAction::Send(bytes) => bytes,
            other => panic!("expected bytes, got {other:?}"),
        }
    }

    #[test]
    fn control_c_goes_to_the_terminal() {
        let control = Modifiers {
            control: true,
            ..Default::default()
        };
        assert_eq!(send("c", control), vec![3]);
        assert_eq!(send("\u{3}", control), vec![3]);
    }

    #[test]
    fn control_v_is_told_apart() {
        let control = Modifiers {
            control: true,
            ..Default::default()
        };
        let none = TermMode::empty();
        assert_eq!(key_action("v", control, none), KeyAction::ControlV);
        assert_eq!(key_action("\u{16}", control, none), KeyAction::ControlV);
        let alt = Modifiers {
            alt: true,
            ..control
        };
        assert_ne!(key_action("v", alt, none), KeyAction::ControlV);
    }

    #[test]
    fn control_shift_c_and_v_use_the_clipboard() {
        let modifiers = Modifiers {
            control: true,
            shift: true,
            ..Default::default()
        };
        assert_eq!(
            key_action("C", modifiers, TermMode::empty()),
            KeyAction::Copy
        );
        assert_eq!(
            key_action("V", modifiers, TermMode::empty()),
            KeyAction::Paste
        );
    }

    #[test]
    fn shift_enter_sends_escape_return() {
        let shift = Modifiers {
            shift: true,
            ..Default::default()
        };
        assert_eq!(send(&char::from(Key::Return).to_string(), shift), b"\x1b\r");
        assert_eq!(
            send(&char::from(Key::Return).to_string(), Modifiers::default()),
            b"\r"
        );
    }

    #[test]
    fn arrows_follow_application_cursor_mode() {
        let up = char::from(Key::UpArrow).to_string();
        assert_eq!(send(&up, Modifiers::default()), b"\x1b[A");
        let app = key_action(&up, Modifiers::default(), TermMode::APP_CURSOR);
        assert_eq!(app, KeyAction::Send(b"\x1bOA".to_vec()));
        let control = Modifiers {
            control: true,
            ..Default::default()
        };
        assert_eq!(send(&up, control), b"\x1b[1;5A");
    }

    #[test]
    fn sgr_wheel_report() {
        let mode = TermMode::MOUSE_REPORT_CLICK | TermMode::SGR_MOUSE;
        let report = mouse_report(
            MouseButton::WheelUp,
            MouseKind::Press,
            4,
            9,
            Modifiers::default(),
            mode,
        );
        assert_eq!(report.unwrap(), b"\x1b[<64;5;10M");
        assert!(
            mouse_report(
                MouseButton::Left,
                MouseKind::Press,
                0,
                0,
                Modifiers::default(),
                TermMode::empty()
            )
            .is_none()
        );
    }
}

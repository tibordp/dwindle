//! Keys as the bytes a program on an `xterm-256color` terminal reads for them.

use dwindle_ui::input::{Key, KeyEvent, KeyState};

use crate::screen::Modes;

/// The bytes `key` sends, with the modes the program has set; nothing for a release.
pub fn encode(key: &KeyEvent, modes: &Modes) -> Vec<u8> {
    if key.state != KeyState::Pressed {
        return Vec::new();
    }
    let m = key.modifiers;
    // xterm's modifier parameter: 1, plus 1 for Shift, 2 for Alt, 4 for Ctrl.
    let modifier = 1 + u8::from(m.shift) + 2 * u8::from(m.alt) + 4 * u8::from(m.ctrl);
    let cursor = |letter: char| -> Vec<u8> {
        if modifier > 1 {
            format!("\x1b[1;{modifier}{letter}").into_bytes()
        } else if modes.app_cursor {
            format!("\x1bO{letter}").into_bytes()
        } else {
            format!("\x1b[{letter}").into_bytes()
        }
    };
    let tilde = |n: u8| -> Vec<u8> {
        if modifier > 1 { format!("\x1b[{n};{modifier}~").into_bytes() } else { format!("\x1b[{n}~").into_bytes() }
    };
    let alt = |mut bytes: Vec<u8>| -> Vec<u8> {
        if m.alt {
            bytes.insert(0, 0x1b);
        }
        bytes
    };
    match key.key {
        Key::Char(c) => {
            let c = key.text.unwrap_or(c);
            if m.ctrl {
                let control = match c {
                    'a'..='z' => Some(c as u8 - b'a' + 1),
                    'A'..='Z' => Some(c as u8 - b'A' + 1),
                    '@' | ' ' | '2' => Some(0),
                    '[' | '3' => Some(0x1b),
                    '\\' | '4' => Some(0x1c),
                    ']' | '5' => Some(0x1d),
                    '^' | '6' => Some(0x1e),
                    '_' | '-' | '7' => Some(0x1f),
                    '?' | '8' => Some(0x7f),
                    _ => None,
                };
                if let Some(byte) = control {
                    return alt(vec![byte]);
                }
            }
            alt(c.to_string().into_bytes())
        }
        Key::Enter => alt(b"\r".to_vec()),
        Key::Backspace => alt(if m.ctrl { vec![0x08] } else { vec![0x7f] }),
        Key::Tab if m.shift => b"\x1b[Z".to_vec(),
        Key::Tab => alt(b"\t".to_vec()),
        Key::Escape => alt(vec![0x1b]),
        Key::Up => cursor('A'),
        Key::Down => cursor('B'),
        Key::Right => cursor('C'),
        Key::Left => cursor('D'),
        Key::Home => cursor('H'),
        Key::End => cursor('F'),
        Key::Delete => tilde(3),
        Key::PageUp => tilde(5),
        Key::PageDown => tilde(6),
        Key::F(n @ 1..=4) => {
            let letter = (b'P' + n - 1) as char;
            if modifier > 1 { format!("\x1b[1;{modifier}{letter}").into_bytes() } else { format!("\x1bO{letter}").into_bytes() }
        }
        Key::F(n @ 5..=12) => tilde([15, 17, 18, 19, 20, 21, 23, 24][usize::from(n - 5)]),
        Key::F(_) => Vec::new(),
    }
}

/// Pasted text, marked as such if the program asked (bracketed paste), so that a shell
/// doesn't run it line by line; line breaks as Enter sends them.
pub fn paste(text: &str, modes: &Modes) -> Vec<u8> {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    if modes.bracketed_paste {
        // Nothing in it may end the paste early.
        let text = text.replace("\x1b[201~", "");
        format!("\x1b[200~{text}\x1b[201~").into_bytes()
    } else {
        text.into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use dwindle_ui::input::Modifiers;

    use super::*;

    fn press(key: Key, ctrl: bool, alt: bool) -> KeyEvent {
        let text = match key {
            Key::Char(c) => Some(c),
            _ => None,
        };
        KeyEvent { key, text, modifiers: Modifiers { ctrl, alt, ..Modifiers::default() }, state: KeyState::Pressed, repeat: false }
    }

    #[test]
    fn keys_send_what_xterm_sends() {
        let plain = Modes::default();
        let app = Modes { app_cursor: true, ..Modes::default() };
        assert_eq!(encode(&press(Key::Char('c'), true, false), &plain), [3]);
        assert_eq!(encode(&press(Key::Char('b'), false, true), &plain), b"\x1bb");
        assert_eq!(encode(&press(Key::Char('é'), false, false), &plain), "é".as_bytes());
        assert_eq!(encode(&press(Key::Up, false, false), &plain), b"\x1b[A");
        assert_eq!(encode(&press(Key::Up, false, false), &app), b"\x1bOA");
        assert_eq!(encode(&press(Key::Left, true, false), &app), b"\x1b[1;5D");
        assert_eq!(encode(&press(Key::Backspace, false, false), &plain), [0x7f]);
        assert_eq!(encode(&press(Key::Enter, false, false), &plain), b"\r");
        assert_eq!(encode(&press(Key::PageDown, false, false), &plain), b"\x1b[6~");
        assert_eq!(encode(&press(Key::F(5), false, false), &plain), b"\x1b[15~");
    }

    #[test]
    fn pastes_are_bracketed_when_asked() {
        let bracketed = Modes { bracketed_paste: true, ..Modes::default() };
        assert_eq!(paste("ls\nrm -rf x", &Modes::default()), b"ls\rrm -rf x");
        assert_eq!(paste("ls\n", &bracketed), b"\x1b[200~ls\r\x1b[201~");
        assert_eq!(paste("a\x1b[201~b", &bracketed), b"\x1b[200~ab\x1b[201~");
    }
}

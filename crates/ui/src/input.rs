//! Input events, from any source: touches per finger, and key
//! events, whether from the on-screen keyboard, a USB keyboard or VNC.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::geom::Point;

static BUTTONS_ONLY: AtomicBool = AtomicBool::new(false);

/// Whether the interface is driven by buttons alone, on a Dwindle with no touchscreen: for
/// words that say how, such as "press" rather than "tap".
pub fn buttons_only() -> bool {
    BUTTONS_ONLY.load(Ordering::Relaxed)
}

/// Says whether the interface is driven by buttons alone: see [`buttons_only`].
pub fn set_buttons_only(only: bool) {
    BUTTONS_ONLY.store(only, Ordering::Relaxed);
}

/// A finger, as the touchscreen numbers them.
pub type Finger = u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TouchPhase {
    Down,
    Move,
    Up,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Touch {
    pub finger: Finger,
    pub at: Point,
    pub phase: TouchPhase,
}

/// The meaning of a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Key {
    Char(char),
    Enter,
    Backspace,
    Delete,
    Tab,
    Escape,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    F(u8),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum KeyState {
    Pressed,
    Released,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct KeyEvent {
    pub key: Key,
    /// The character it types, with shift and accents applied.
    pub text: Option<char>,
    pub modifiers: Modifiers,
    pub state: KeyState,
    pub repeat: bool,
}

impl KeyEvent {
    /// A key that types `c`, pressed.
    pub fn char(c: char) -> KeyEvent {
        KeyEvent { key: Key::Char(c), text: Some(c), modifiers: Modifiers::default(), state: KeyState::Pressed, repeat: false }
    }

    /// A key that types nothing, pressed.
    pub fn press(key: Key) -> KeyEvent {
        KeyEvent { key, text: None, modifiers: Modifiers::default(), state: KeyState::Pressed, repeat: false }
    }
}

/// The purpose of a widget taking text, for a keyboard: the on-screen keyboard
/// picks its layout from this, and never sees the text itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Purpose {
    Text,
    Number,
    Email,
    Url,
    Password,
    Pin,
    Terminal,
    /// An IPv4 address, with a prefix length or several of them: digits, dots, a slash and a
    /// comma. Last, as the encoding sent to apps numbers them.
    Address,
}

//! Buttons that drive the interface, on a Dwindle without a touchscreen: arrows, a middle
//! button and keys around the screen, read from their input devices and turned into keys for what's on top,
//! or into the system's own Home and sheet.

use std::io;
use std::time::Duration;

use dwindle_ui::input::{Key, KeyEvent, KeyState};

use super::{Msg, Sender};
use crate::log;
use crate::power;
use crate::sys::input::{Device, EV_KEY};

/// What a button is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Up,
    Down,
    Left,
    Right,
    /// The middle button, which presses what has focus.
    Select,
    PageForward,
    PageBack,
    Back,
    Home,
    /// Opens the system sheet, or closes the sheet.
    Menu,
    /// Brings up the on-screen keyboard for the focused field, or puts the keyboard away.
    Keyboard,
}

/// An input device of buttons, and what each of its key codes is for.
pub struct Buttons {
    pub device: &'static str,
    pub keys: &'static [(u16, Button)],
}

/// What a button does, pressed or let go.
#[derive(Debug, PartialEq)]
pub(super) enum Action {
    Key(KeyEvent),
    Home,
    Menu,
    Keyboard,
}

/// The action for `button` going down (`value` 1), repeating while held (2) or coming up (0).
/// Home, Menu and Keyboard act once, as they go down.
fn action(button: Button, value: i32) -> Option<Action> {
    let key = match button {
        Button::Up => Key::Up,
        Button::Down => Key::Down,
        Button::Left => Key::Left,
        Button::Right => Key::Right,
        Button::Select => Key::Enter,
        Button::PageForward => Key::PageDown,
        Button::PageBack => Key::PageUp,
        Button::Back => Key::Escape,
        Button::Home => return (value == 1).then_some(Action::Home),
        Button::Menu => return (value == 1).then_some(Action::Menu),
        Button::Keyboard => return (value == 1).then_some(Action::Keyboard),
    };
    let mut event = KeyEvent::press(key);
    match value {
        0 => event.state = KeyState::Released,
        1 => {}
        2 => event.repeat = true,
        _ => return None,
    }
    Some(Action::Key(event))
}

/// Reads each of `devices` on a thread of its own, for as long as the interface runs.
pub(super) fn spawn(devices: &'static [Buttons], tx: Sender<Msg>) {
    for buttons in devices {
        let tx = tx.clone();
        let read = move || -> io::Result<()> {
            let mut device = Device::open_waiting(buttons.device, Duration::from_secs(30))?;
            log!("ui: buttons on {}", buttons.device);
            loop {
                for e in device.read()? {
                    let Some(&(_, button)) = buttons.keys.iter().find(|(code, _)| e.kind == EV_KEY && *code == e.code) else {
                        continue;
                    };
                    let Some(action) = action(button, e.value) else { continue };
                    power::activity();
                    if tx.send(Msg::Button(action)).is_err() {
                        return Ok(());
                    }
                }
            }
        };
        std::thread::Builder::new()
            .name("buttons".into())
            .spawn(move || {
                if let Err(e) = read() {
                    log!("ui: buttons on {}: {e}", buttons.device);
                }
            })
            .expect("spawn buttons");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_arrows_and_page_buttons_are_keys_held_and_let_go() {
        assert_eq!(action(Button::Select, 1), Some(Action::Key(KeyEvent::press(Key::Enter))));
        let Some(Action::Key(up)) = action(Button::PageForward, 0) else { panic!() };
        assert_eq!((up.key, up.state), (Key::PageDown, KeyState::Released));
        let Some(Action::Key(held)) = action(Button::Down, 2) else { panic!() };
        assert!(held.repeat && held.state == KeyState::Pressed);
        assert_eq!(action(Button::Back, 1), Some(Action::Key(KeyEvent::press(Key::Escape))));
    }

    #[test]
    fn home_menu_and_keyboard_act_once_as_they_go_down() {
        assert_eq!(action(Button::Home, 1), Some(Action::Home));
        assert_eq!(action(Button::Home, 2), None);
        assert_eq!(action(Button::Home, 0), None);
        assert_eq!(action(Button::Menu, 1), Some(Action::Menu));
        assert_eq!(action(Button::Menu, 0), None);
        assert_eq!(action(Button::Keyboard, 1), Some(Action::Keyboard));
        assert_eq!(action(Button::Keyboard, 0), None);
    }
}

//! The Kindle as a trackpad for a computer, on its side with the cable to the left. The
//! port is a mouse for as long as this is open, and goes back to what it was afterwards.
//! Nothing on the screen moves as fingers do, so nothing refreshes.

use std::sync::Arc;

use dwindle_ui::component::{Component, Task, Update, component};
use dwindle_ui::theme;
use dwindle_ui::widget::Element;
use dwindle_ui::widgets::{Align, Gesture, Icon, PadButton, button, column, expand, icon, space, text, trackpad};

use super::settings::EJECT_FIRST;
use super::status::later;
use crate::ui::Request;
use crate::usb::{self, Hid};

/// Around it, so that a touch on it is never mistaken for the system sheet's swipe, which
/// starts up to 80 pixels in from what's now the right-hand edge, and fingers have
/// something to rest on.
const MARGIN: i32 = 96;
/// Mouse counts per pixel of the surface, at 300 pixels to the inch.
const SPEED: f32 = 1.5;
/// How far fingers go for a notch of a wheel.
const NOTCH: f32 = 30.0;

/// How far down the pad its words start, the same whatever they say.
const WORDS_AT: i32 = 300;
/// How big the icon that's all there is on it while it's in use.
const ICON: f32 = 200.0;
const HOW: [&str; 3] = ["Tap to click, or with two fingers to right-click", "Drag two fingers to scroll", "Tap, then drag, to hold the button down"];

struct Trackpad;

#[derive(Default)]
struct State {
    /// The port, once it's ours.
    hid: Option<Arc<Hid>>,
    problem: Option<String>,
    /// A computer may be using the drive that's there now.
    asking: bool,
    connected: bool,
}

#[derive(Clone)]
enum Msg {
    Borrow,
    Borrowed(Result<Arc<Hid>, String>),
    Look,
}

fn borrow() -> Task<Msg> {
    Task::future(async {
        let borrowed = tokio::task::spawn_blocking(usb::borrow_hid).await;
        Msg::Borrowed(match borrowed {
            Ok(result) => result.map(Arc::new).map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        })
    })
}

fn look() -> Task<Msg> {
    Task::future(async {
        later("trackpad").await;
        Msg::Look
    })
}

fn usb_button(button: PadButton) -> usb::Button {
    match button {
        PadButton::First => usb::Button::Left,
        PadButton::Second => usb::Button::Right,
        PadButton::Third => usb::Button::Middle,
    }
}

/// Tells the computer. Fingers going down is the wheel's top going down, as with a wheel
/// under them, and it's the computer's setting that says which way that scrolls.
fn gesture(hid: &Hid, gesture: Gesture) {
    match gesture {
        Gesture::Move { x, y } => hid.moved(x as f32 * SPEED, y as f32 * SPEED),
        Gesture::Scroll { x, y } => hid.scrolled(x as f32 / NOTCH, -y as f32 / NOTCH),
        Gesture::Press(b) => hid.press(usb_button(b)),
        Gesture::Release(b) => hid.release(usb_button(b)),
    }
}

impl Component for Trackpad {
    type State = State;
    type Msg = Msg;
    type Out = Request;

    fn mount(&self, s: &mut State) -> Task<Msg> {
        if usb::drive_in_use() {
            s.asking = true;
            return look();
        }
        Task::batch([borrow(), look()])
    }

    fn update(&self, s: &mut State, msg: Msg) -> Update<Msg, Request> {
        match msg {
            Msg::Borrow => {
                s.asking = false;
                return Update::task(borrow());
            }
            Msg::Borrowed(Ok(hid)) => {
                s.connected = hid.connected();
                s.hid = Some(hid);
            }
            Msg::Borrowed(Err(e)) => s.problem = Some(e),
            Msg::Look => {
                s.connected = s.hid.as_ref().is_some_and(|h| h.connected());
                return Update::task(look());
            }
        }
        Update::none()
    }

    fn view(&self, s: &State) -> Element<Msg> {
        if s.asking {
            return column([
                text("The port is a drive").style(theme::title()).into(),
                text(EJECT_FIRST).lines(3).into(),
                button("Use it as a trackpad").on_press(Msg::Borrow).into(),
            ])
            .padding(MARGIN)
            .spacing(theme::SPACE_M)
            .into();
        }
        let hid = s.hid.clone();
        let pad = trackpad(on_pad(s), move |g| {
            if let Some(hid) = &hid {
                gesture(hid, g);
            }
        });
        column([expand(pad).into()]).padding(MARGIN).into()
    }
}

/// What's on the pad: as little as can be, once it's doing its job.
fn on_pad(s: &State) -> Element<Msg> {
    if s.connected {
        let middle = [expand(space(0, 0)).into(), icon(Icon::Mouse).size(ICON).grey(theme::MID).into(), expand(space(0, 0)).into()];
        return column(middle).align(Align::Center).into();
    }
    let status = match (&s.problem, &s.hid) {
        (Some(_), _) => "Couldn't become a trackpad",
        (None, None) => "Getting ready…",
        (None, Some(_)) => "Plug into a computer",
    };
    let small = |line: String, lines| text(line).style(theme::small()).lines(lines).into();
    let below: Vec<Element<Msg>> = match &s.problem {
        Some(e) => vec![small(e.clone(), 3)],
        None => HOW.iter().map(|line| small((*line).to_owned(), 1)).collect(),
    };
    let top = [space(0, WORDS_AT).into(), text(status).style(theme::title()).lines(1).into()];
    column(top.into_iter().chain(below)).align(Align::Center).padding(theme::SPACE_M).spacing(theme::SPACE_S).into()
}

pub fn root() -> Element<Request> {
    component(Trackpad)
}

#[cfg(test)]
mod tests {
    use dwindle_ui::runtime::Ui;

    use super::*;

    /// Writes how it looks, as the device held on its side sees it, to look at:
    /// `cargo test --lib -- --ignored trackpad_screens`.
    #[test]
    #[ignore]
    fn trackpad_screens() {
        let dir = std::env::var("TRACKPAD_SCREENS").unwrap();
        let save = |name: &str, s: State| {
            let root: Element<Msg> = Trackpad.view(&s);
            let mut ui = Ui::new(root, 1448, 1072);
            ui.render();
            let frame = ui.frame();
            let mut out = format!("P5\n{} {}\n255\n", frame.width, frame.height).into_bytes();
            for y in 0..frame.height {
                out.extend((0..frame.width).map(|x| frame.get(x, y)));
            }
            std::fs::write(format!("{dir}/{name}.pgm"), out).unwrap();
        };
        save("ready", State::default());
        save("connected", State { connected: true, ..State::default() });
        save("failed", State { problem: Some("/var/local/dwindle/modules/gadgetfs-replies.ko: No such file or directory (os error 2)".into()), ..State::default() });
        save("asking", State { asking: true, ..State::default() });
    }
}

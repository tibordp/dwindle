//! The Kindle as a trackpad for a computer, on its side with the cable to the left. The
//! port is a mouse for as long as this is open, and goes back to what it was afterwards.
//! Nothing on the screen moves as fingers do, so nothing refreshes.

use std::sync::{Arc, Mutex};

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
/// Mouse counts per pixel of the surface, at 300 pixels to the inch: a slow finger gets
/// the first, for hitting small things, and a fast one the second, for crossing the screen.
const SLOW: f32 = 1.5;
const FAST: f32 = 5.0;
/// Pixels a finger goes between the touchscreen's reports: up to the first it's slow, from
/// the second it's fast, and the speed builds up in between. These are a slow drag and a
/// quick swipe, as measured.
const SLOW_BELOW: f32 = 6.0;
const FAST_ABOVE: f32 = 48.0;
/// How much of each new report's speed goes into how fast it's taken to be going: a
/// finger's speed is noisy, and the pointer shouldn't surge with it.
const SMOOTHING: f32 = 0.4;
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
    speed: Arc<Speed>,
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

/// How many counts a pixel is worth, going at this speed.
fn gain(speed: f32) -> f32 {
    let share = ((speed - SLOW_BELOW) / (FAST_ABOVE - SLOW_BELOW)).clamp(0.0, 1.0);
    SLOW + (FAST - SLOW) * share
}

/// How fast a finger's going, as far as that's been seen.
#[derive(Default)]
struct Speed(Mutex<f32>);

impl Speed {
    /// Takes in a move, and says how many counts a pixel of it is worth.
    fn gain_for(&self, x: i32, y: i32) -> f32 {
        let mut speed = self.0.lock().unwrap_or_else(|e| e.into_inner());
        *speed += (((x * x + y * y) as f32).sqrt() - *speed) * SMOOTHING;
        gain(*speed)
    }
}

/// Tells the computer. Fingers going down is the wheel's top going down, as with a wheel
/// under them, and it's the computer's setting that says which way that scrolls.
fn gesture(hid: &Hid, speed: &Speed, gesture: Gesture) {
    match gesture {
        Gesture::Move { x, y } => {
            let gain = speed.gain_for(x, y);
            hid.moved(x as f32 * gain, y as f32 * gain);
        }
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
        let (hid, speed) = (s.hid.clone(), s.speed.clone());
        let pad = trackpad(on_pad(s), move |g| {
            if let Some(hid) = &hid {
                gesture(hid, &speed, g);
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

    #[test]
    fn a_slow_finger_is_precise_and_a_fast_one_goes_far() {
        assert_eq!(gain(0.0), SLOW);
        assert_eq!(gain(SLOW_BELOW), SLOW);
        assert_eq!(gain(FAST_ABOVE), FAST);
        assert_eq!(gain(1000.0), FAST);
        let middle = gain((SLOW_BELOW + FAST_ABOVE) / 2.0);
        assert!(middle > SLOW && middle < FAST);
    }

    #[test]
    fn speed_only_ever_goes_up_with_how_fast_it_is() {
        let mut last = 0.0;
        for tenths in 0..1000 {
            let g = gain(tenths as f32 / 10.0);
            assert!(g >= last);
            last = g;
        }
    }

    #[test]
    fn the_speed_builds_up_and_dies_down_rather_than_jumping() {
        let speed = Speed::default();
        let first = speed.gain_for(60, 0);
        assert!(first < FAST, "one fast report isn't a fast finger");
        for _ in 0..20 {
            speed.gain_for(60, 0);
        }
        assert!((speed.gain_for(60, 0) - FAST).abs() < 0.01);
        let after = speed.gain_for(1, 0);
        assert!(after > SLOW, "one slow report doesn't undo it");
        for _ in 0..20 {
            speed.gain_for(1, 0);
        }
        assert!((speed.gain_for(1, 0) - SLOW).abs() < 0.01);
    }

    #[test]
    fn a_diagonal_counts_as_fast_as_it_really_is() {
        let (straight, diagonal) = (Speed::default(), Speed::default());
        for _ in 0..30 {
            straight.gain_for(30, 0);
            diagonal.gain_for(21, 21);
        }
        assert!((straight.gain_for(30, 0) - diagonal.gain_for(21, 21)).abs() < 0.1);
    }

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

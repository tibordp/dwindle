//! A surface for moving a pointer on something else: fingers on it become [`Gesture`]s,
//! handed straight to a function, as they come many times a second and nothing on screen
//! changes for them.
//!
//! One finger moves the pointer. A tap clicks: with one finger the first button, with two
//! the second, with three the third. Two fingers scroll.
//!
//! A finger left behind when others lift carries on with the pointer, so a hand can shift
//! its grip, unless they were scrolling, when it's on its way off too.
//!
//! A finger down again straight after a tap drags, holding the first button down until it
//! lifts. A computer takes a press soon after a click as a double click, and many things
//! won't start a drag on one of those, so a drag has to be all one press. So a one-finger
//! tap presses straight away, and lets go only once it's clear that no finger is coming.
//! That finger tapping instead is a double click.

use std::sync::Arc;
use std::time::Duration;

use crate::geom::{Point, Rect};
use crate::input::{Finger, Touch, TouchPhase};
use crate::surface::Painter;
use crate::theme;
use crate::widget::{Constraints, Element, Event, EventCx, LayoutCx, PaintCx, Size, Status, Tree, Widget, for_me, layout_child, paint_child};

/// How far fingers travel, in pixels, before they're moving rather than tapping: a finger
/// wobbles this much as it lands. About 2 mm.
const WOBBLE: i32 = 24;
/// How far a finger can shift, in pixels, without that counting, along either axis: one
/// held still isn't quite. Going on the other way takes up this much, twice, first.
const STILL: i32 = 2;
/// The longest a touch can be and still be a tap.
const TAP: Duration = Duration::from_millis(250);
/// How soon after a tap a finger coming down holds the button, which is also how long
/// the button stays down after a tap.
const TAP_AGAIN: Duration = Duration::from_millis(200);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PadButton {
    First,
    Second,
    Third,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gesture {
    /// The pointer goes this far, in pixels of the surface.
    Move { x: i32, y: i32 },
    /// The content under the pointer scrolls, as fingers went this far.
    Scroll { x: i32, y: i32 },
    Press(PadButton),
    Release(PadButton),
}

/// Recognises the fingers' gestures, from the first coming down until the last lifts.
#[derive(Default)]
struct Recogniser {
    /// Where each is taken to be, while it's down: it follows the finger, to within
    /// [`STILL`] of where the finger really is.
    fingers: Vec<(Finger, Point)>,
    began: Duration,
    /// The most that have been down at once.
    most: usize,
    /// How far they've gone, each as far as one report's worth of all of them.
    travelled: i32,
    /// How far they'd gone when the number of fingers last changed: a new number of
    /// them has its own wobble to get past.
    settled_at: i32,
    /// Two fingers have scrolled.
    scrolled: bool,
    /// Holding the first button down until the last lifts.
    holding: bool,
    /// A tap has the first button down, until this time.
    letting_go: Option<Duration>,
    /// Half a pixel, say, that two fingers moved by, kept for the next report.
    scroll: Point,
}

/// How far something at `from` goes to be within [`STILL`] of `to`.
fn behind(from: i32, to: i32) -> i32 {
    (to - from) - (to - from).clamp(-STILL, STILL)
}

impl Recogniser {
    fn touch(&mut self, finger: Finger, at: Point, phase: TouchPhase, now: Duration, out: &mut Vec<Gesture>) {
        match phase {
            TouchPhase::Down => self.down(finger, at, now, out),
            TouchPhase::Move => self.moved(finger, at, out),
            TouchPhase::Up => {
                self.moved(finger, at, out);
                self.lifted(finger, now, true, out);
            }
        }
    }

    fn down(&mut self, finger: Finger, at: Point, now: Duration, out: &mut Vec<Gesture>) {
        if self.fingers.is_empty() {
            self.began = now;
            self.most = 0;
            self.travelled = 0;
            self.settled_at = 0;
            self.scrolled = false;
            self.scroll = Point::default();
            if self.letting_go.is_some_and(|at| now < at) {
                self.letting_go = None;
                self.holding = true;
            } else {
                self.timer(now, out);
            }
        }
        self.fingers.retain(|(f, _)| *f != finger);
        self.fingers.push((finger, at));
        self.most = self.most.max(self.fingers.len());
        self.settled_at = self.travelled;
    }

    fn moved(&mut self, finger: Finger, at: Point, out: &mut Vec<Gesture>) {
        let Some((_, last)) = self.fingers.iter_mut().find(|(f, _)| *f == finger) else { return };
        let (x, y) = (behind(last.x, at.x), behind(last.y, at.y));
        last.x += x;
        last.y += y;
        if (x, y) == (0, 0) {
            return;
        }
        let was_moving = self.travelled - self.settled_at > WOBBLE;
        self.travelled += (x.abs().max(y.abs()) + self.fingers.len() as i32 - 1) / self.fingers.len() as i32;
        if !was_moving {
            // A move that only just got past the wobble goes from here, not from where it landed.
            return;
        }
        match self.fingers.len() {
            1 if !self.scrolled => out.push(Gesture::Move { x, y }),
            2 if self.most == 2 => {
                // Each finger reports for itself, so each is half of how far they went.
                let (sum_x, sum_y) = (self.scroll.x + x, self.scroll.y + y);
                self.scroll = Point::new(sum_x % 2, sum_y % 2);
                self.scrolled = true;
                out.push(Gesture::Scroll { x: sum_x / 2, y: sum_y / 2 });
            }
            _ => {}
        }
    }

    /// `tap` if it's a finger lifting rather than one that's been taken away.
    fn lifted(&mut self, finger: Finger, now: Duration, tap: bool, out: &mut Vec<Gesture>) {
        self.fingers.retain(|(f, _)| *f != finger);
        if !self.fingers.is_empty() {
            self.settled_at = self.travelled;
            return;
        }
        let tapped = tap && self.travelled <= WOBBLE && now.saturating_sub(self.began) <= TAP;
        if std::mem::take(&mut self.holding) {
            out.push(Gesture::Release(PadButton::First));
            if tapped && self.most == 1 {
                out.extend([Gesture::Press(PadButton::First), Gesture::Release(PadButton::First)]);
            }
        } else if tapped {
            match self.most {
                1 => {
                    out.push(Gesture::Press(PadButton::First));
                    self.letting_go = Some(now + TAP_AGAIN);
                }
                2 => out.extend([Gesture::Press(PadButton::Second), Gesture::Release(PadButton::Second)]),
                _ => out.extend([Gesture::Press(PadButton::Third), Gesture::Release(PadButton::Third)]),
            }
        }
    }

    /// Lets go of the button after a tap, if it's time.
    fn timer(&mut self, now: Duration, out: &mut Vec<Gesture>) {
        if self.letting_go.is_some_and(|at| now >= at) {
            self.letting_go = None;
            out.push(Gesture::Release(PadButton::First));
        }
    }
}

pub struct Trackpad<M> {
    child: [Element<M>; 1],
    on_gesture: Arc<dyn Fn(Gesture) + Send + Sync>,
}

/// Fills the space it gets, with `child` as big as it is to look at, which doesn't get
/// touched: everything that happens on it goes to `on_gesture`.
pub fn trackpad<M: 'static>(child: impl Into<Element<M>>, on_gesture: impl Fn(Gesture) + Send + Sync + 'static) -> Trackpad<M> {
    Trackpad { child: [child.into()], on_gesture: Arc::new(on_gesture) }
}

impl<M: 'static> Widget<M> for Trackpad<M> {
    fn state(&self) -> Box<dyn std::any::Any + Send> {
        Box::new(Recogniser::default())
    }

    fn children(&self) -> &[Element<M>] {
        &self.child
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let size = c.constrain(c.max);
        layout_child(&self.child[0], &mut tree.children[0], cx, Constraints::tight(size));
        tree.children[0].offset = Point::default();
        size
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        p.stroke_rounded(Rect::new(0, 0, tree.size.w, tree.size.h), theme::RADIUS * 3, theme::BORDER, theme::INK);
        paint_child(&self.child[0], &tree.children[0], cx, p);
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<M>, event: &Event) -> Status {
        if !for_me(cx) {
            return Status::Ignored;
        }
        let now = cx.now();
        let recogniser: &mut Recogniser = tree.state_mut();
        let mut out = Vec::new();
        match *event {
            Event::Touch(Touch { finger, at, phase }) => {
                if phase == TouchPhase::Down {
                    cx.capture(finger);
                }
                recogniser.touch(finger, at, phase, now, &mut out);
                if phase == TouchPhase::Up && recogniser.letting_go.is_some() {
                    cx.timer(TAP_AGAIN);
                }
            }
            Event::Cancel(finger) => recogniser.lifted(finger, now, false, &mut out),
            Event::Timer => recogniser.timer(now, &mut out),
            _ => return Status::Ignored,
        }
        out.into_iter().for_each(&*self.on_gesture);
        Status::Handled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const F: Finger = 1;
    const G: Finger = 2;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// The gestures these touches come to, each being (finger, x, y, phase, time).
    fn run(r: &mut Recogniser, touches: &[(Finger, i32, i32, TouchPhase, u64)]) -> Vec<Gesture> {
        let mut out = Vec::new();
        for &(finger, x, y, phase, at) in touches {
            r.touch(finger, Point::new(x, y), phase, ms(at), &mut out);
        }
        out
    }

    /// The gestures the timer comes to at this time.
    fn wait(r: &mut Recogniser, at: u64) -> Vec<Gesture> {
        let mut out = Vec::new();
        r.timer(ms(at), &mut out);
        out
    }

    use TouchPhase::{Down, Move, Up};

    fn click(button: PadButton) -> Vec<Gesture> {
        vec![Gesture::Press(button), Gesture::Release(button)]
    }

    #[test]
    fn a_tap_clicks_with_as_many_fingers_as_it_had() {
        let mut r = Recogniser::default();
        assert_eq!(run(&mut r, &[(F, 100, 100, Down, 0), (F, 103, 101, Move, 50), (F, 103, 101, Up, 100)]), [Gesture::Press(PadButton::First)]);
        assert_eq!(wait(&mut r, 299), []);
        assert_eq!(wait(&mut r, 300), [Gesture::Release(PadButton::First)]);
        assert_eq!(wait(&mut r, 400), []);
        let mut r = Recogniser::default();
        assert_eq!(run(&mut r, &[(F, 100, 100, Down, 0), (G, 300, 100, Down, 20), (F, 100, 100, Up, 100), (G, 300, 100, Up, 110)]), click(PadButton::Second));
        let mut r = Recogniser::default();
        assert_eq!(run(&mut r, &[(F, 100, 100, Down, 0), (G, 300, 100, Down, 20), (3, 500, 100, Down, 30), (F, 100, 100, Up, 100), (G, 300, 100, Up, 110), (3, 500, 100, Up, 120)]), click(PadButton::Third));
    }

    #[test]
    fn a_touch_held_still_is_nothing() {
        let mut r = Recogniser::default();
        assert_eq!(run(&mut r, &[(F, 100, 100, Down, 0), (F, 100, 100, Up, 900)]), []);
    }

    #[test]
    fn a_finger_moves_the_pointer_once_past_the_wobble() {
        let mut r = Recogniser::default();
        let out = run(&mut r, &[(F, 100, 100, Down, 0), (F, 110, 100, Move, 10), (F, 120, 100, Move, 20), (F, 130, 105, Move, 30), (F, 140, 110, Move, 40), (F, 140, 110, Up, 50)]);
        // The first two are the wobble, and so is the third that gets past it.
        assert_eq!(out, [Gesture::Move { x: 10, y: 5 }]);
    }

    #[test]
    fn a_finger_held_still_stays_put_however_long_it_shakes() {
        let mut r = Recogniser::default();
        let mut touches = vec![(F, 100, 100, Down, 0)];
        for i in 0..100 {
            touches.push((F, 100 + (i % 3) as i32 - 1, 100 - (i % 2) as i32, Move, i * 10));
        }
        assert_eq!(run(&mut r, &touches), []);
        assert_eq!(r.travelled, 0);
    }

    #[test]
    fn a_finger_stopped_after_moving_stays_put_too() {
        let mut r = Recogniser::default();
        let moved = run(&mut r, &[(F, 100, 100, Down, 0), (F, 150, 100, Move, 10), (F, 200, 100, Move, 20)]);
        assert_eq!(moved, [Gesture::Move { x: 50, y: 0 }]);
        // It's at 198 as far as anything knows, so this is all within reach of the finger.
        assert_eq!(run(&mut r, &[(F, 199, 100, Move, 30), (F, 197, 101, Move, 40), (F, 196, 99, Move, 50), (F, 200, 100, Move, 60)]), []);
        // Going back takes up the slack first, then goes as far as the finger does.
        assert_eq!(run(&mut r, &[(F, 190, 100, Move, 70), (F, 180, 100, Move, 80)]), [Gesture::Move { x: -6, y: 0 }, Gesture::Move { x: -10, y: 0 }]);
    }

    #[test]
    fn two_fingers_scroll_by_how_far_they_go_together() {
        let mut r = Recogniser::default();
        let mut touches = vec![(F, 100, 100, Down, 0), (G, 300, 100, Down, 10)];
        for step in 1..=4 {
            touches.push((F, 100, 100 + step * 40, Move, 10 + step as u64 * 10));
            touches.push((G, 300, 100 + step * 40, Move, 15 + step as u64 * 10));
        }
        touches.extend([(F, 100, 260, Up, 100), (G, 300, 260, Move, 100), (G, 300, 280, Up, 110)]);
        let out = run(&mut r, &touches);
        assert!(out.iter().all(|g| matches!(g, Gesture::Scroll { x: 0, y: 20 })), "{out:?}");
        assert!(!out.is_empty());
    }

    #[test]
    fn a_finger_left_after_scrolling_doesnt_move_the_pointer() {
        let mut r = Recogniser::default();
        let scrolled = run(&mut r, &[(F, 100, 100, Down, 0), (G, 300, 100, Down, 10), (F, 100, 180, Move, 20), (G, 300, 180, Move, 30), (F, 100, 260, Move, 40), (G, 300, 260, Move, 50), (G, 300, 260, Up, 900)]);
        assert!(scrolled.iter().any(|g| matches!(g, Gesture::Scroll { .. })), "{scrolled:?}");
        assert_eq!(run(&mut r, &[(F, 200, 500, Move, 950), (F, 200, 700, Move, 960), (F, 200, 900, Up, 1000)]), []);
    }

    #[test]
    fn a_second_finger_can_take_over_from_the_first() {
        let mut r = Recogniser::default();
        // The first moves the pointer and stays down, the second lands, the first lifts.
        let first = run(&mut r, &[(F, 100, 100, Down, 0), (F, 200, 100, Move, 10), (F, 300, 100, Move, 20), (G, 600, 500, Down, 500), (F, 300, 100, Up, 600)]);
        assert_eq!(first, [Gesture::Move { x: 100, y: 0 }]);
        // Past its own wobble, the second carries on with it.
        let second = run(&mut r, &[(G, 650, 500, Move, 700), (G, 700, 500, Move, 710), (G, 750, 500, Move, 720)]);
        assert_eq!(second, [Gesture::Move { x: 50, y: 0 }, Gesture::Move { x: 50, y: 0 }]);
        assert_eq!(run(&mut r, &[(G, 750, 500, Up, 800)]), []);
    }

    #[test]
    fn resting_a_second_finger_while_pointing_doesnt_scroll_on_a_tremble() {
        let mut r = Recogniser::default();
        run(&mut r, &[(F, 100, 100, Down, 0), (F, 300, 100, Move, 10), (F, 500, 100, Move, 20)]);
        // Everything's moved a long way by now, but these two haven't.
        let out = run(&mut r, &[(G, 800, 500, Down, 100), (G, 806, 500, Move, 110), (F, 506, 100, Move, 120), (G, 812, 500, Move, 130)]);
        assert_eq!(out, []);
    }

    #[test]
    fn the_remaining_finger_of_a_two_finger_tap_doesnt_move_anything() {
        let mut r = Recogniser::default();
        let out = run(&mut r, &[(F, 100, 100, Down, 0), (G, 300, 100, Down, 10), (F, 100, 100, Up, 60), (G, 304, 100, Move, 70), (G, 304, 100, Up, 80)]);
        assert_eq!(out, click(PadButton::Second));
    }

    #[test]
    fn a_held_button_stays_held_through_a_change_of_finger() {
        let mut r = Recogniser::default();
        assert_eq!(run(&mut r, &[(F, 100, 100, Down, 0), (F, 100, 100, Up, 100)]), [Gesture::Press(PadButton::First)]);
        let out = run(&mut r, &[(F, 100, 100, Down, 150), (G, 600, 500, Down, 400), (F, 100, 100, Up, 500), (G, 650, 500, Move, 600), (G, 700, 500, Move, 610), (G, 700, 500, Up, 700)]);
        assert_eq!(out, [Gesture::Move { x: 50, y: 0 }, Gesture::Release(PadButton::First)]);
    }

    #[test]
    fn a_tap_then_a_drag_is_all_one_press() {
        let mut r = Recogniser::default();
        assert_eq!(run(&mut r, &[(F, 100, 100, Down, 0), (F, 100, 100, Up, 100)]), [Gesture::Press(PadButton::First)]);
        let out = run(&mut r, &[(G, 100, 100, Down, 200), (G, 150, 100, Move, 210), (G, 200, 100, Move, 220), (G, 200, 100, Up, 900)]);
        assert_eq!(out, [Gesture::Move { x: 50, y: 0 }, Gesture::Release(PadButton::First)]);
        // The time for letting go of the tap's press came during the drag, which has it now.
        assert_eq!(wait(&mut r, 950), []);
    }

    #[test]
    fn a_held_press_lets_go_when_the_finger_does_however_long_that_is() {
        let mut r = Recogniser::default();
        run(&mut r, &[(F, 100, 100, Down, 0), (F, 100, 100, Up, 100), (F, 100, 100, Down, 200)]);
        assert_eq!(wait(&mut r, 5000), []);
        assert_eq!(run(&mut r, &[(F, 100, 100, Up, 6000)]), [Gesture::Release(PadButton::First)]);
    }

    #[test]
    fn two_quick_taps_are_a_double_click() {
        let mut r = Recogniser::default();
        run(&mut r, &[(F, 100, 100, Down, 0), (F, 100, 100, Up, 50)]);
        let out = run(&mut r, &[(F, 100, 100, Down, 100), (F, 100, 100, Up, 150)]);
        assert_eq!(out, [Gesture::Release(PadButton::First), Gesture::Press(PadButton::First), Gesture::Release(PadButton::First)]);
        // That was the end of it: the next is only a tap.
        assert_eq!(run(&mut r, &[(F, 100, 100, Down, 200), (F, 100, 100, Up, 250)]), [Gesture::Press(PadButton::First)]);
    }

    #[test]
    fn a_finger_down_too_late_lets_go_first_if_the_timer_hasnt_yet() {
        let mut r = Recogniser::default();
        run(&mut r, &[(F, 100, 100, Down, 0), (F, 100, 100, Up, 50)]);
        assert_eq!(run(&mut r, &[(F, 100, 100, Down, 900)]), [Gesture::Release(PadButton::First)]);
        assert_eq!(run(&mut r, &[(F, 100, 100, Up, 950)]), [Gesture::Press(PadButton::First)]);
    }

    #[test]
    fn a_taken_finger_ends_a_hold_but_isnt_a_tap() {
        let mut r = Recogniser::default();
        let mut out = run(&mut r, &[(F, 100, 100, Down, 0)]);
        r.lifted(F, ms(10), false, &mut out);
        assert_eq!(out, []);
        run(&mut r, &[(F, 100, 100, Down, 20), (F, 100, 100, Up, 30), (F, 100, 100, Down, 40)]);
        let mut out = Vec::new();
        r.lifted(F, ms(50), false, &mut out);
        assert_eq!(out, [Gesture::Release(PadButton::First)]);
    }
}

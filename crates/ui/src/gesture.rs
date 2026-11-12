//! The one gesture the compositor reserves: a swipe down from the top edge
//! opens the system sheet. A touch starting at the edge is held back from
//! the app until it's clear whether it's the swipe. A swipe is moving from the start: a
//! finger that has stayed where it came down is the app's, and the app gets
//! the touch so far and the rest as it comes, so a long press works there too.
//! If it was still moving and wasn't the swipe, the app gets all of it when the
//! finger lifts, so a tap there still works, a moment late.

use std::time::Duration;

use crate::geom::Point;
use crate::input::{Finger, Touch, TouchPhase};

/// How far from the top a swipe starts. A finger coming off the bezel is
/// first seen well inside the screen: as far as 64 px in, when measured.
pub const EDGE: i32 = 80;
/// How far down it must go.
pub const TRAVEL: i32 = 150;
/// How long a finger can stay put before it's taken not to be a swipe, and how far it may
/// wander meanwhile.
pub const STILL: Duration = Duration::from_millis(150);
pub const STILL_WITHIN: i32 = 35;

/// The decision on a touch.
#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Nothing to do with the edge: deliver it.
    Pass,
    /// Held back for now.
    Hold,
    /// The swipe, finished.
    Open,
    /// Not the swipe: deliver these, in order.
    Replay(Vec<Touch>),
}

#[derive(Default)]
pub struct TopEdge {
    held: Option<Held>,
}

struct Held {
    finger: Finger,
    start: Point,
    touches: Vec<Touch>,
    /// When it's let go to the app if it hasn't moved; none once it has.
    until: Option<Duration>,
}

impl TopEdge {
    pub fn touch(&mut self, t: Touch, now: Duration) -> Verdict {
        match (&mut self.held, t.phase) {
            (None, TouchPhase::Down) if t.at.y < EDGE => {
                self.held = Some(Held { finger: t.finger, start: t.at, touches: vec![t], until: Some(now + STILL) });
                Verdict::Hold
            }
            (Some(held), TouchPhase::Move) if held.finger == t.finger => {
                if (t.at.x - held.start.x).abs().max((t.at.y - held.start.y).abs()) > STILL_WITHIN {
                    held.until = None;
                }
                held.touches.push(t);
                Verdict::Hold
            }
            (Some(held), TouchPhase::Up) if held.finger == t.finger => {
                let travelled = t.at.y - held.start.y;
                let mut touches = self.held.take().expect("held above").touches;
                if travelled >= TRAVEL {
                    Verdict::Open
                } else {
                    touches.push(t);
                    Verdict::Replay(touches)
                }
            }
            _ => Verdict::Pass,
        }
    }

    /// When [`Self::tick`] has something to do.
    pub fn deadline(&self) -> Option<Duration> {
        self.held.as_ref().and_then(|h| h.until)
    }

    /// A finger held back that hasn't moved by now is the app's: its touches so far, to
    /// deliver. Its next touches pass.
    pub fn tick(&mut self, now: Duration) -> Verdict {
        match &self.held {
            Some(Held { until: Some(until), .. }) if now >= *until => Verdict::Replay(self.held.take().expect("held above").touches),
            _ => Verdict::Hold,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: Duration = Duration::ZERO;

    fn at(finger: Finger, x: i32, y: i32, phase: TouchPhase) -> Touch {
        Touch { finger, at: Point::new(x, y), phase }
    }

    #[test]
    fn a_swipe_down_from_the_edge_opens() {
        let mut e = TopEdge::default();
        assert_eq!(e.touch(at(0, 500, 10, TouchPhase::Down), T), Verdict::Hold);
        assert_eq!(e.touch(at(0, 505, 100, TouchPhase::Move), T), Verdict::Hold);
        assert_eq!(e.touch(at(0, 510, 200, TouchPhase::Up), T), Verdict::Open);
    }

    #[test]
    fn a_swipe_first_seen_inside_the_screen_opens_too() {
        let mut e = TopEdge::default();
        assert_eq!(e.touch(at(0, 163, 64, TouchPhase::Down), T), Verdict::Hold);
        assert_eq!(e.touch(at(0, 266, 663, TouchPhase::Up), T), Verdict::Open);
    }

    #[test]
    fn a_tap_at_the_edge_reaches_the_app_when_it_lifts() {
        let mut e = TopEdge::default();
        let (down, up) = (at(0, 500, 10, TouchPhase::Down), at(0, 500, 10, TouchPhase::Up));
        assert_eq!(e.touch(down, T), Verdict::Hold);
        assert_eq!(e.touch(up, T), Verdict::Replay(vec![down, up]));
    }

    #[test]
    fn a_short_drag_at_the_edge_is_replayed_whole() {
        let mut e = TopEdge::default();
        let (down, moved, up) = (at(0, 500, 10, TouchPhase::Down), at(0, 500, 60, TouchPhase::Move), at(0, 500, 100, TouchPhase::Up));
        e.touch(down, T);
        e.touch(moved, T);
        assert_eq!(e.touch(up, T), Verdict::Replay(vec![down, moved, up]));
    }

    #[test]
    fn touches_elsewhere_pass_even_while_one_is_held() {
        let mut e = TopEdge::default();
        assert_eq!(e.touch(at(0, 500, 400, TouchPhase::Down), T), Verdict::Pass);
        assert_eq!(e.touch(at(0, 500, 10, TouchPhase::Move), T), Verdict::Pass);
        assert_eq!(e.touch(at(0, 500, 400, TouchPhase::Up), T), Verdict::Pass);
        assert_eq!(e.touch(at(1, 500, 10, TouchPhase::Down), T), Verdict::Hold);
        assert_eq!(e.touch(at(2, 700, 400, TouchPhase::Down), T), Verdict::Pass);
        assert_eq!(e.touch(at(2, 700, 400, TouchPhase::Up), T), Verdict::Pass);
    }

    #[test]
    fn a_finger_that_stays_put_is_the_apps_from_then_on() {
        let mut e = TopEdge::default();
        let down = at(0, 500, 40, TouchPhase::Down);
        assert_eq!(e.touch(down, T), Verdict::Hold);
        assert_eq!(e.deadline(), Some(STILL));
        assert_eq!(e.touch(at(0, 510, 45, TouchPhase::Move), Duration::from_millis(50)), Verdict::Hold);
        assert_eq!(e.tick(Duration::from_millis(100)), Verdict::Hold, "not yet");
        assert_eq!(e.tick(STILL), Verdict::Replay(vec![down, at(0, 510, 45, TouchPhase::Move)]));
        assert_eq!(e.deadline(), None);
        // A long press, and even a swipe now, are the app's.
        assert_eq!(e.touch(at(0, 510, 300, TouchPhase::Move), Duration::from_millis(900)), Verdict::Pass);
        assert_eq!(e.touch(at(0, 510, 300, TouchPhase::Up), Duration::from_millis(900)), Verdict::Pass);
    }

    #[test]
    fn a_finger_on_the_move_is_held_until_it_lifts() {
        let mut e = TopEdge::default();
        e.touch(at(0, 500, 40, TouchPhase::Down), T);
        e.touch(at(0, 500, 90, TouchPhase::Move), Duration::from_millis(40));
        assert_eq!(e.deadline(), None);
        assert_eq!(e.tick(Duration::from_secs(1)), Verdict::Hold);
        assert_eq!(e.touch(at(0, 500, 250, TouchPhase::Up), Duration::from_millis(200)), Verdict::Open);
    }
}

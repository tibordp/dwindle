//! The one gesture the compositor reserves: a swipe down from the top edge
//! opens the system sheet. A touch starting at the edge is held back from
//! the app until it's clear what it is; if it wasn't the swipe, the app gets
//! all of it when the finger lifts, so a tap there still works, a moment late.

use crate::geom::Point;
use crate::input::{Finger, Touch, TouchPhase};

/// How far from the top a swipe starts. A finger coming off the bezel is
/// first seen well inside the screen: as far as 64 px in, when measured.
pub const EDGE: i32 = 80;
/// How far down it must go.
pub const TRAVEL: i32 = 150;

/// What to do with a touch.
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
    held: Option<(Finger, Point, Vec<Touch>)>,
}

impl TopEdge {
    pub fn touch(&mut self, t: Touch) -> Verdict {
        match (&mut self.held, t.phase) {
            (None, TouchPhase::Down) if t.at.y < EDGE => {
                self.held = Some((t.finger, t.at, vec![t]));
                Verdict::Hold
            }
            (Some((finger, _, touches)), TouchPhase::Move) if *finger == t.finger => {
                touches.push(t);
                Verdict::Hold
            }
            (Some((finger, start, _)), TouchPhase::Up) if *finger == t.finger => {
                let travelled = t.at.y - start.y;
                let (_, _, mut touches) = self.held.take().expect("held above");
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(finger: Finger, x: i32, y: i32, phase: TouchPhase) -> Touch {
        Touch { finger, at: Point::new(x, y), phase }
    }

    #[test]
    fn a_swipe_down_from_the_edge_opens() {
        let mut e = TopEdge::default();
        assert_eq!(e.touch(at(0, 500, 10, TouchPhase::Down)), Verdict::Hold);
        assert_eq!(e.touch(at(0, 505, 100, TouchPhase::Move)), Verdict::Hold);
        assert_eq!(e.touch(at(0, 510, 200, TouchPhase::Up)), Verdict::Open);
    }

    #[test]
    fn a_swipe_first_seen_inside_the_screen_opens_too() {
        let mut e = TopEdge::default();
        assert_eq!(e.touch(at(0, 163, 64, TouchPhase::Down)), Verdict::Hold);
        assert_eq!(e.touch(at(0, 266, 663, TouchPhase::Up)), Verdict::Open);
    }

    #[test]
    fn a_tap_at_the_edge_reaches_the_app_when_it_lifts() {
        let mut e = TopEdge::default();
        let (down, up) = (at(0, 500, 10, TouchPhase::Down), at(0, 500, 10, TouchPhase::Up));
        assert_eq!(e.touch(down), Verdict::Hold);
        assert_eq!(e.touch(up), Verdict::Replay(vec![down, up]));
    }

    #[test]
    fn a_short_drag_at_the_edge_is_replayed_whole() {
        let mut e = TopEdge::default();
        let (down, moved, up) = (at(0, 500, 10, TouchPhase::Down), at(0, 500, 60, TouchPhase::Move), at(0, 500, 100, TouchPhase::Up));
        e.touch(down);
        e.touch(moved);
        assert_eq!(e.touch(up), Verdict::Replay(vec![down, moved, up]));
    }

    #[test]
    fn touches_elsewhere_pass_even_while_one_is_held() {
        let mut e = TopEdge::default();
        assert_eq!(e.touch(at(0, 500, 400, TouchPhase::Down)), Verdict::Pass);
        assert_eq!(e.touch(at(0, 500, 10, TouchPhase::Move)), Verdict::Pass);
        assert_eq!(e.touch(at(0, 500, 400, TouchPhase::Up)), Verdict::Pass);
        assert_eq!(e.touch(at(1, 500, 10, TouchPhase::Down)), Verdict::Hold);
        assert_eq!(e.touch(at(2, 700, 400, TouchPhase::Down)), Verdict::Pass);
        assert_eq!(e.touch(at(2, 700, 400, TouchPhase::Up)), Verdict::Pass);
    }
}

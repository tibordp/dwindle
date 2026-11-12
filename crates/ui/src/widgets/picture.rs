//! A picture in the middle of the space it gets, on paper, with something over its bottom
//! edge if wanted. A gesture on it comes out as a [`PictureGesture`] once the fingers
//! have lifted, which suits a screen where the response is one refresh, not many.

use std::any::Any;
use std::sync::Arc;

use crate::geom::{Point, Rect};
use crate::input::{Finger, Touch, TouchPhase};
use crate::surface::{Painter, Surface};
use crate::widget::{Constraints, Element, Event, EventCx, LayoutCx, PaintCx, Size, Status, Tree, Widget, for_me, forward, layout_child, paint_child};

/// How far a finger goes, in pixels, before it isn't a tap. About 2 mm.
const WOBBLE: i32 = 24;
/// How much further apart or closer two fingers end up before that's a pinch.
const PINCH: f32 = 1.2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PictureGesture {
    Tap(Point),
    /// A finger went from one place to another, this far.
    Drag { x: i32, y: i32 },
    /// Two fingers went apart or together, around here.
    Pinch { apart: bool, at: Point },
}

/// A gesture on something, judged once the fingers have all lifted: a tap, a drag, or two
/// fingers going apart or together. For a widget with gestures of its own, it says too
/// whether two fingers have been down, so that it can leave them be.
#[derive(Default)]
pub struct Touches {
    /// Where each started, and where it is, while it's down.
    fingers: Vec<(Finger, Point, Point)>,
    /// How far apart two fingers were at the start and are, and where between them.
    span: Option<(f32, f32, Point)>,
    most: usize,
    /// Too much happened for it to mean anything, like a third finger.
    spoilt: bool,
}

fn apart(a: Point, b: Point) -> f32 {
    let (x, y) = ((a.x - b.x) as f32, (a.y - b.y) as f32);
    (x * x + y * y).sqrt()
}

impl Touches {
    /// Takes in a touch of `finger`, and returns the gesture once the last finger lifts.
    pub fn touch(&mut self, finger: Finger, at: Point, phase: TouchPhase) -> Option<PictureGesture> {
        match phase {
            TouchPhase::Down => {
                if self.fingers.is_empty() {
                    *self = Touches::default();
                }
                self.fingers.retain(|(f, ..)| *f != finger);
                self.fingers.push((finger, at, at));
                self.most = self.most.max(self.fingers.len());
                self.spoilt |= self.most > 2;
                self.track_span();
                None
            }
            TouchPhase::Move => {
                self.moved(finger, at);
                None
            }
            TouchPhase::Up => {
                self.moved(finger, at);
                let one = self.fingers.iter().find(|(f, ..)| *f == finger).copied();
                self.fingers.retain(|(f, ..)| *f != finger);
                if !self.fingers.is_empty() { None } else { one.and_then(|(_, start, end)| self.finished(start, end)) }
            }
        }
    }

    fn moved(&mut self, finger: Finger, at: Point) {
        if let Some((.., now)) = self.fingers.iter_mut().find(|(f, ..)| *f == finger) {
            *now = at;
        }
        self.track_span();
    }

    fn track_span(&mut self) {
        if let [(_, _, a), (_, _, b)] = self.fingers[..] {
            let middle = Point::new((a.x + b.x) / 2, (a.y + b.y) / 2);
            let start = self.span.map_or(apart(a, b), |(start, ..)| start);
            self.span = Some((start, apart(a, b), middle));
        }
    }

    fn finished(&self, start: Point, end: Point) -> Option<PictureGesture> {
        if self.spoilt {
            return None;
        }
        if self.most == 2 {
            let (from, to, at) = self.span?;
            return if to > from * PINCH {
                Some(PictureGesture::Pinch { apart: true, at })
            } else if to * PINCH < from {
                Some(PictureGesture::Pinch { apart: false, at })
            } else {
                None
            };
        }
        let (x, y) = (end.x - start.x, end.y - start.y);
        Some(if x.abs() <= WOBBLE && y.abs() <= WOBBLE { PictureGesture::Tap(end) } else { PictureGesture::Drag { x, y } })
    }

    /// The most fingers that have been down at once, since the first came down.
    pub fn most(&self) -> usize {
        self.most
    }

    pub fn cancel(&mut self, finger: Finger) {
        self.fingers.retain(|(f, ..)| *f != finger);
        self.spoilt = true;
    }
}

pub struct Picture<M> {
    surface: Arc<Surface>,
    over: Vec<Element<M>>,
    on_gesture: Option<fn(PictureGesture) -> M>,
}

pub fn picture<M>(surface: Arc<Surface>) -> Picture<M> {
    Picture { surface, over: Vec::new(), on_gesture: None }
}

impl<M> Picture<M> {
    pub fn on_gesture(mut self, on_gesture: fn(PictureGesture) -> M) -> Self {
        self.on_gesture = Some(on_gesture);
        self
    }

    /// This across the bottom edge, over the picture and taking its own touches.
    pub fn over(mut self, over: Option<Element<M>>) -> Self {
        self.over = over.into_iter().collect();
        self
    }
}

impl<M: Clone + Send + 'static> From<Picture<M>> for Element<M> {
    fn from(p: Picture<M>) -> Element<M> {
        Element::new(p)
    }
}

impl<M: Clone + Send + 'static> Widget<M> for Picture<M> {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(Touches::default())
    }

    fn children(&self) -> &[Element<M>] {
        &self.over
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let size = c.constrain(c.max);
        if let (Some(over), Some(child)) = (self.over.first(), tree.children.first_mut()) {
            let height = layout_child(over, child, cx, Constraints { min: Size::new(size.w, 0), max: size }).h;
            child.offset = Point::new(0, size.h - height);
        }
        size
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let at = Point::new((tree.size.w - self.surface.width) / 2, (tree.size.h - self.surface.height) / 2);
        p.image(&self.surface, at);
        // A picture stays as it is in dark mode.
        if cx.inverted {
            p.invert_rect(Rect::new(at.x, at.y, self.surface.width, self.surface.height));
        }
        if let (Some(over), Some(child)) = (self.over.first(), tree.children.first()) {
            paint_child(over, child, cx, p);
        }
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<M>, event: &Event) -> Status {
        if forward(&self.over, tree, cx, event) == Status::Handled {
            return Status::Handled;
        }
        if !for_me(cx) {
            return Status::Ignored;
        }
        let Some(on_gesture) = self.on_gesture else { return Status::Ignored };
        let touches: &mut Touches = tree.state_mut();
        match *event {
            Event::Touch(Touch { finger, at, phase }) => {
                if phase == TouchPhase::Down {
                    cx.capture(finger);
                }
                if let Some(gesture) = touches.touch(finger, at, phase) {
                    cx.publish(on_gesture(gesture));
                }
                Status::Handled
            }
            Event::Cancel(finger) => {
                touches.cancel(finger);
                Status::Handled
            }
            _ => Status::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use TouchPhase::{Down, Move, Up};

    use super::*;

    fn run(events: &[(Finger, i32, i32, TouchPhase)]) -> Vec<PictureGesture> {
        let mut t = Touches::default();
        events.iter().filter_map(|&(f, x, y, phase)| t.touch(f, Point::new(x, y), phase)).collect()
    }

    #[test]
    fn a_finger_that_stays_put_is_a_tap_and_one_that_goes_is_a_drag() {
        assert_eq!(run(&[(1, 100, 100, Down), (1, 110, 95, Move), (1, 110, 95, Up)]), [PictureGesture::Tap(Point::new(110, 95))]);
        assert_eq!(run(&[(1, 100, 100, Down), (1, 300, 150, Up)]), [PictureGesture::Drag { x: 200, y: 50 }]);
    }

    #[test]
    fn two_fingers_going_apart_or_together_are_a_pinch_once_both_lift() {
        let apart_ = run(&[(1, 400, 500, Down), (2, 500, 500, Down), (1, 300, 500, Move), (2, 600, 500, Move), (1, 300, 500, Up), (2, 600, 500, Up)]);
        assert_eq!(apart_, [PictureGesture::Pinch { apart: true, at: Point::new(450, 500) }]);
        let together = run(&[(1, 300, 500, Down), (2, 600, 500, Down), (1, 400, 500, Move), (2, 500, 500, Move), (2, 500, 500, Up), (1, 400, 500, Up)]);
        assert_eq!(together, [PictureGesture::Pinch { apart: false, at: Point::new(450, 500) }]);
    }

    #[test]
    fn two_fingers_that_hardly_move_are_nothing_and_so_is_a_third() {
        assert_eq!(run(&[(1, 400, 500, Down), (2, 500, 500, Down), (1, 395, 500, Up), (2, 505, 500, Up)]), []);
        let three = run(&[(1, 400, 500, Down), (2, 500, 500, Down), (3, 600, 500, Down), (1, 100, 500, Up), (2, 500, 500, Up), (3, 900, 500, Up)]);
        assert_eq!(three, []);
    }

    #[test]
    fn a_finger_left_after_a_pinch_doesnt_drag_afterwards_and_the_next_is_fresh() {
        let mut t = Touches::default();
        for (f, x, phase) in [(1, 400, Down), (2, 500, Down), (2, 900, Move), (2, 900, Up), (1, 100, Move)] {
            assert_eq!(t.touch(f, Point::new(x, 500), phase), None);
        }
        assert!(matches!(t.touch(1, Point::new(100, 500), Up), Some(PictureGesture::Pinch { .. })));
        assert_eq!(t.touch(1, Point::new(100, 500), Down), None);
        assert_eq!(t.touch(1, Point::new(100, 500), Up), Some(PictureGesture::Tap(Point::new(100, 500))));
    }

    #[test]
    fn a_finger_taken_away_means_nothing() {
        let mut t = Touches::default();
        t.touch(1, Point::new(1, 1), Down);
        t.touch(2, Point::new(9, 9), Down);
        t.cancel(1);
        assert_eq!(t.touch(2, Point::new(900, 900), Up), None);
    }
}

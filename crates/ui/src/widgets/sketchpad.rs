//! Drawing with fingers: every finger draws its own line, shown with fast
//! black-and-white (feedback) updates.
//!
//! Lines are solid, not antialiased. Consecutive segments overlap where
//! they join, and their updates overlap; the panel holds back an update
//! whose pixels a running one is still changing, so the joint's pixels
//! must not change a second time. Solid black ones don't.

use std::any::Any;

use crate::geom::{Point, Rect};
use crate::input::{Touch, TouchPhase};
use crate::surface::{Painter, Surface};
use crate::theme;
use crate::widget::{Constraints, Event, EventCx, LayoutCx, PaintCx, Size, Status, Tree, Widget, for_me};

/// Lines are this thick.
const PEN: i32 = 8;
/// The touchscreen tracks this many fingers.
const FINGERS: usize = 10;

pub struct Sketchpad;

/// Fills the space it gets with paper to draw on. What's drawn stays as
/// long as the widget does, and goes when its size changes.
pub fn sketchpad() -> Sketchpad {
    Sketchpad
}

#[derive(Default)]
struct Pad {
    drawing: Option<Surface>,
    /// Where each finger was at its last report, while it is down.
    pens: [Option<Point>; FINGERS],
}

impl<M: 'static> Widget<M> for Sketchpad {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(Pad::default())
    }

    fn layout(&self, tree: &mut Tree, _: &mut LayoutCx, c: Constraints) -> Size {
        let size = c.constrain(c.max);
        let pad: &mut Pad = tree.state_mut();
        if pad.drawing.as_ref().is_none_or(|d| d.width != size.w || d.height != size.h) {
            pad.drawing = Some(Surface::new(size.w, size.h, theme::PAPER));
        }
        size
    }

    fn paint(&self, tree: &Tree, _: &mut PaintCx, p: &mut Painter) {
        if let Some(d) = &tree.state::<Pad>().drawing {
            p.image(d, Point::default());
        }
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<M>, event: &Event) -> Status {
        if !for_me(cx) {
            return Status::Ignored;
        }
        let pad: &mut Pad = tree.state_mut();
        let Some(drawing) = pad.drawing.as_mut() else { return Status::Ignored };
        match *event {
            Event::Touch(Touch { finger, at, phase }) if (finger as usize) < FINGERS => {
                let pen = &mut pad.pens[finger as usize];
                let from = match (phase, *pen) {
                    (TouchPhase::Down, _) => {
                        cx.capture(finger);
                        at
                    }
                    (_, Some(from)) => from,
                    (_, None) => return Status::Ignored,
                };
                *pen = (phase != TouchPhase::Up).then_some(at);
                drawing.painter().solid_line(from, at, PEN, theme::INK);
                let r = PEN / 2 + 1;
                cx.feedback(Rect::from_corners(from.x.min(at.x) - r, from.y.min(at.y) - r, from.x.max(at.x) + r + 1, from.y.max(at.y) + r + 1));
                Status::Handled
            }
            Event::Cancel(finger) if (finger as usize) < FINGERS => {
                pad.pens[finger as usize] = None;
                Status::Handled
            }
            _ => Status::Ignored,
        }
    }
}

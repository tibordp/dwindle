//! Drawing with fingers: every finger draws its own line, shown with fast
//! black-and-white (feedback) updates.
//!
//! Lines are solid, not antialiased. Consecutive segments overlap where
//! they join, and their updates overlap; the panel holds back an update
//! whose pixels a running one is still changing, so the joint's pixels
//! must not change a second time. Solid black ones don't.

use std::any::Any;

use crate::geom::{Point, Rect};
use crate::input::{Finger, Touch, TouchPhase};
use crate::surface::{Grey, Painter, Surface};
use crate::theme;
use crate::widget::{Constraints, Event, EventCx, LayoutCx, PaintCx, Size, Status, Tree, Widget, for_me};


pub struct Sketchpad {
    width: i32,
    grey: Grey,
}

/// Fills the space it gets with paper to draw on. What's drawn stays as
/// long as the widget does, and goes when its size changes.
pub fn sketchpad() -> Sketchpad {
    Sketchpad { width: 8, grey: theme::INK }
}

impl Sketchpad {
    /// Lines from now on are this wide.
    pub fn pen(self, width: i32) -> Sketchpad {
        Sketchpad { width, grey: theme::INK }
    }

    /// Lines from now on take away what's drawn, this wide.
    pub fn eraser(self, width: i32) -> Sketchpad {
        Sketchpad { width, grey: theme::PAPER }
    }
}

#[derive(Default)]
struct Pad {
    drawing: Option<Surface>,
    /// Where each finger was at its last report, while it is down.
    pens: Vec<(Finger, Point)>,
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
            Event::Touch(Touch { finger, at, phase }) => {
                let pen = pad.pens.iter().position(|(f, _)| *f == finger);
                let from = match (phase, pen) {
                    (TouchPhase::Down, _) => {
                        cx.capture(finger);
                        at
                    }
                    (_, Some(i)) => pad.pens[i].1,
                    (_, None) => return Status::Ignored,
                };
                pad.pens.retain(|(f, _)| *f != finger);
                if phase != TouchPhase::Up {
                    pad.pens.push((finger, at));
                }
                drawing.painter().solid_line(from, at, self.width, self.grey);
                let r = self.width / 2 + 1;
                cx.feedback(Rect::from_corners(from.x.min(at.x) - r, from.y.min(at.y) - r, from.x.max(at.x) + r + 1, from.y.max(at.y) + r + 1));
                Status::Handled
            }
            Event::Cancel(finger) => {
                pad.pens.retain(|(f, _)| *f != finger);
                Status::Handled
            }
            _ => Status::Ignored,
        }
    }
}

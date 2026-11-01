//! Showing and setting an amount: a meter, and a slider in steps.

use crate::geom::Rect;
use crate::input::{Touch, TouchPhase};
use crate::surface::Painter;
use crate::theme;
use crate::widget::{Constraints, Event, EventCx, LayoutCx, PaintCx, Size, Status, Tree, Widget, for_me};

/// A bar filled by how much there is.
pub struct Meter {
    percent: u32,
    size: Size,
}

/// `percent` of a bar `w` by `h`.
pub fn meter(percent: u32, w: i32, h: i32) -> Meter {
    Meter { percent: percent.min(100), size: Size::new(w, h) }
}

impl<M: 'static> Widget<M> for Meter {
    fn layout(&self, _: &mut Tree, _: &mut LayoutCx, c: Constraints) -> Size {
        c.constrain(self.size)
    }

    fn paint(&self, tree: &Tree, _: &mut PaintCx, p: &mut Painter) {
        let r = Rect::new(0, 0, tree.size.w, tree.size.h);
        p.stroke_rect(r, theme::BORDER, theme::INK);
        let inner = r.inset(theme::BORDER + 2);
        p.fill_rect(Rect::new(inner.x, inner.y, inner.w * self.percent as i32 / 100, inner.h), theme::INK);
    }
}

/// A row of `steps` segments, filled up to its value, set by tapping or
/// dragging along it. The left end of the first segment is zero.
pub struct Slider<M> {
    value: u32,
    steps: u32,
    on_change: Option<fn(u32) -> M>,
}

pub fn slider<M: 'static>(value: u32, steps: u32) -> Slider<M> {
    Slider { value: value.min(steps), steps: steps.max(1), on_change: None }
}

impl<M: 'static> Slider<M> {
    pub fn on_change(mut self, f: fn(u32) -> M) -> Self {
        self.on_change = Some(f);
        self
    }
}

const GAP: i32 = theme::SPACE_XS;

impl<M: Send + 'static> Widget<M> for Slider<M> {
    fn layout(&self, _: &mut Tree, _: &mut LayoutCx, c: Constraints) -> Size {
        c.constrain(Size::new(c.bounded_width().unwrap_or(600), theme::TOUCH))
    }

    fn paint(&self, tree: &Tree, _: &mut PaintCx, p: &mut Painter) {
        let n = self.steps as i32;
        for i in 0..n {
            let (x0, x1) = (tree.size.w * i / n, tree.size.w * (i + 1) / n - GAP);
            let r = Rect::new(x0, 0, x1 - x0, tree.size.h);
            if i < self.value as i32 {
                p.fill_rect(r, theme::INK);
            } else {
                p.stroke_rect(r, theme::BORDER, theme::INK);
            }
        }
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<M>, event: &Event) -> Status {
        if !for_me(cx) {
            return Status::Ignored;
        }
        let Some(f) = self.on_change else { return Status::Ignored };
        let Event::Touch(Touch { finger, at, phase }) = *event else { return Status::Ignored };
        if phase == TouchPhase::Down {
            cx.capture(finger);
        }
        let n = self.steps as i32;
        let value = ((at.x * n + tree.size.w / 2) / tree.size.w.max(1)).clamp(0, n) as u32;
        if value != self.value {
            cx.feedback(Rect::new(0, 0, tree.size.w, tree.size.h));
            cx.publish(f(value));
        }
        Status::Handled
    }
}

//! Showing and setting an amount: a meter, a slider in steps, and a slim progress bar.

use crate::geom::Rect;
use crate::input::{Key, KeyState, Touch, TouchPhase};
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
    fn focusable(&self) -> bool {
        self.on_change.is_some()
    }

    fn layout(&self, _: &mut Tree, _: &mut LayoutCx, c: Constraints) -> Size {
        c.constrain(Size::new(c.bounded_width().unwrap_or(600), theme::TOUCH))
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {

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
        // Focus, as a control's border thickens: around all the steps, in place.
        if cx.shows_focus(tree.id) {
            p.stroke_rect(Rect::new(0, 0, tree.size.w - GAP, tree.size.h), theme::FOCUS, theme::INK);
        }
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<M>, event: &Event) -> Status {
        if !for_me(cx) {
            return Status::Ignored;
        }
        let Some(f) = self.on_change else { return Status::Ignored };
        // A step at a time from the keys, as from arrow buttons.
        if let Event::Key(k) = event
            && k.state == KeyState::Pressed
        {
            let value = match k.key {
                Key::Left => self.value.saturating_sub(1),
                Key::Right => (self.value + 1).min(self.steps),
                _ => return Status::Ignored,
            };
            if value != self.value {
                cx.feedback(Rect::new(0, 0, tree.size.w, tree.size.h));
                cx.publish(f(value));
            }
            return Status::Handled;
        }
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

/// How far through something, as a slim bar: filled in ink up to `value` of `steps`, a thin
/// line after it. The steps are only for how often it changes, so that redrawing it can be
/// rare, and it shows them as one continuous fill. Touched, it says where to, in steps, once,
/// where the finger lifts: going there can be costly, as seeking in a track is. It takes the
/// touch anywhere in a finger's height.
pub struct ProgressBar<M> {
    value: u32,
    steps: u32,
    on_seek: Option<fn(u32) -> M>,
}

pub fn progress_bar<M: 'static>(value: u32, steps: u32) -> ProgressBar<M> {
    ProgressBar { value: value.min(steps), steps: steps.max(1), on_seek: None }
}

impl<M: 'static> ProgressBar<M> {
    pub fn on_seek(mut self, f: fn(u32) -> M) -> Self {
        self.on_seek = Some(f);
        self
    }
}

/// How thick the filled part is, and the line after it.
const FILL: i32 = 12;
const LINE: i32 = 2;

impl<M: Send + 'static> Widget<M> for ProgressBar<M> {
    fn focusable(&self) -> bool {
        self.on_seek.is_some()
    }

    fn layout(&self, _: &mut Tree, _: &mut LayoutCx, c: Constraints) -> Size {
        // Only as tall as a finger needs when it can be touched.
        let h = if self.on_seek.is_some() { theme::TOUCH } else { FILL };
        c.constrain(Size::new(c.bounded_width().unwrap_or(600), h))
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let (w, mid) = (tree.size.w, tree.size.h / 2);
        let filled = (w as i64 * self.value as i64 / self.steps as i64) as i32;
        if filled < w {
            p.fill_rect(Rect::new(filled, mid - LINE / 2, w - filled, LINE), theme::INK);
        }
        if filled > 0 {
            p.fill_rounded(Rect::new(0, mid - FILL / 2, filled, FILL), FILL / 2, theme::INK);
        }
        if cx.shows_focus(tree.id) {
            p.stroke_rounded(Rect::new(0, 0, w, tree.size.h), theme::RADIUS, theme::FOCUS, theme::INK);
        }
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<M>, event: &Event) -> Status {
        if !for_me(cx) {
            return Status::Ignored;
        }
        let Some(f) = self.on_seek else { return Status::Ignored };
        // From the keys, a twentieth of the way at a time.
        if let Event::Key(k) = event
            && k.state == KeyState::Pressed
        {
            let step = (self.steps / 20).max(1);
            let value = match k.key {
                Key::Left => self.value.saturating_sub(step),
                Key::Right => (self.value + step).min(self.steps),
                _ => return Status::Ignored,
            };
            if value != self.value {
                cx.feedback(Rect::new(0, 0, tree.size.w, tree.size.h));
                cx.publish(f(value));
            }
            return Status::Handled;
        }
        let Event::Touch(Touch { finger, at, phase }) = *event else { return Status::Ignored };
        match phase {
            TouchPhase::Down => {
                cx.capture(finger);
                cx.feedback(Rect::new(0, 0, tree.size.w, tree.size.h));
            }
            TouchPhase::Up => {
                let n = self.steps as i32;
                let value = ((at.x * n + tree.size.w / 2) / tree.size.w.max(1)).clamp(0, n) as u32;
                if value != self.value {
                    cx.publish(f(value));
                }
            }
            _ => {}
        }
        Status::Handled
    }
}

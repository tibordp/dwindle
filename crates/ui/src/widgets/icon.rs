//! Icons, drawn as strokes so they need no font, and buttons showing one.

use std::any::Any;
use std::f32::consts::PI;

use crate::geom::{Point, Rect};
use crate::surface::{Grey, Painter};
use crate::theme;
use crate::widget::{Constraints, Event, EventCx, LayoutCx, PaintCx, Size, Status, Tree, Widget, for_me};
use crate::widgets::controls::{Press, colours};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Home,
    /// Radio waves, all of them if connected. Off, they're struck through.
    Wifi { on: bool, connected: bool },
    Gear,
    Power,
    Back,
    /// A pen stroke this wide.
    Pen(i32),
    Eraser,
    Trash,
}

const STROKE: i32 = 5;

/// Points along an arc around `c`, `a0` to `a1` radians clockwise from up.
fn arc(p: &mut Painter, c: Point, r: f32, a0: f32, a1: f32, ink: Grey) {
    const STEPS: i32 = 12;
    let at = |a: f32| Point::new(c.x + (r * a.sin()).round() as i32, c.y - (r * a.cos()).round() as i32);
    for i in 0..STEPS {
        let (t0, t1) = (i as f32 / STEPS as f32, (i + 1) as f32 / STEPS as f32);
        p.line(at(a0 + (a1 - a0) * t0), at(a0 + (a1 - a0) * t1), STROKE, ink);
    }
}

impl Icon {
    /// Draws it around `c`, about 56 px across.
    fn draw(self, p: &mut Painter, c: Point, ink: Grey) {
        let at = |x: i32, y: i32| Point::new(c.x + x, c.y + y);
        match self {
            Icon::Home => {
                p.line(at(-26, 0), at(0, -24), STROKE, ink);
                p.line(at(0, -24), at(26, 0), STROKE, ink);
                p.line(at(-18, -6), at(-18, 24), STROKE, ink);
                p.line(at(18, -6), at(18, 24), STROKE, ink);
                p.line(at(-18, 24), at(18, 24), STROKE, ink);
            }
            Icon::Wifi { on, connected } => {
                let base = at(0, 20);
                p.fill_rounded(Rect::new(base.x - 4, base.y - 4, 8, 8), 4, ink);
                let radii: &[f32] = if connected || !on { &[16.0, 30.0, 44.0] } else { &[16.0] };
                for &r in radii {
                    arc(p, base, r, -PI / 4.0, PI / 4.0, ink);
                }
                if !on {
                    p.line(at(-24, -24), at(24, 24), STROKE, ink);
                }
            }
            Icon::Gear => {
                arc(p, c, 10.0, 0.0, 2.0 * PI, ink);
                arc(p, c, 20.0, 0.0, 2.0 * PI, ink);
                for i in 0..8 {
                    let a = i as f32 * PI / 4.0;
                    let spoke = |r: f32| Point::new(c.x + (r * a.sin()).round() as i32, c.y - (r * a.cos()).round() as i32);
                    p.line(spoke(20.0), spoke(28.0), STROKE + 3, ink);
                }
            }
            Icon::Power => {
                arc(p, c, 24.0, PI / 5.0, 2.0 * PI - PI / 5.0, ink);
                p.line(at(0, -30), at(0, -4), STROKE, ink);
            }
            Icon::Back => {
                p.line(at(10, -22), at(-12, 0), STROKE + 1, ink);
                p.line(at(-12, 0), at(10, 22), STROKE + 1, ink);
            }
            Icon::Pen(width) => p.line(at(-18, 18), at(18, -18), width, ink),
            Icon::Eraser => {
                // A block on a slant, with its tip marked off.
                let (a, b, c2, d) = (at(-26, 4), at(-4, -24), at(26, 0), at(4, 28));
                for (from, to) in [(a, b), (b, c2), (c2, d), (d, a)] {
                    p.line(from, to, STROKE, ink);
                }
                p.line(at(-11, 16), at(11, -12), STROKE, ink);
            }
            Icon::Trash => {
                p.line(at(-24, -16), at(24, -16), STROKE, ink);
                p.line(at(-9, -16), at(-9, -25), STROKE, ink);
                p.line(at(-9, -25), at(9, -25), STROKE, ink);
                p.line(at(9, -25), at(9, -16), STROKE, ink);
                p.line(at(-17, -16), at(-13, 26), STROKE, ink);
                p.line(at(-13, 26), at(13, 26), STROKE, ink);
                p.line(at(13, 26), at(17, -16), STROKE, ink);
                p.line(at(-5, -6), at(-4, 16), STROKE - 1, ink);
                p.line(at(5, -6), at(4, 16), STROKE - 1, ink);
            }
        }
    }
}

/// A button showing an icon. Lit, it's filled: for something that's on.
pub struct IconButton<M> {
    icon: Icon,
    on_press: Option<M>,
    lit: bool,
    small: bool,
    enabled: bool,
}

pub fn icon_button<M: Clone + Send + 'static>(icon: Icon) -> IconButton<M> {
    IconButton { icon, on_press: None, lit: false, small: false, enabled: true }
}

impl<M: Clone + Send + 'static> IconButton<M> {
    pub fn on_press(mut self, msg: M) -> Self {
        self.on_press = Some(msg);
        self
    }

    pub fn lit(mut self, lit: bool) -> Self {
        self.lit = lit;
        self
    }

    /// The smallest that's still easy to hit.
    pub fn small(mut self) -> Self {
        self.small = true;
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    fn live(&self) -> bool {
        self.enabled && self.on_press.is_some()
    }
}

impl<M: Clone + Send + 'static> Widget<M> for IconButton<M> {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(Press::default())
    }

    fn focusable(&self) -> bool {
        self.live()
    }

    fn layout(&self, _: &mut Tree, _: &mut LayoutCx, c: Constraints) -> Size {
        let side = if self.small { theme::TOUCH } else { theme::ROW };
        c.constrain(Size::new(side, side))
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let press: &Press = tree.state();
        let r = Rect::new(0, 0, tree.size.w, tree.size.h);
        let (fill, ink) = colours(press.shown, self.lit && self.live());
        let (border, ink) = if self.live() { (theme::INK, ink) } else { (theme::MID, theme::MID) };
        p.fill_rounded(r, theme::RADIUS, fill);
        p.stroke_rounded(r, theme::RADIUS, if cx.shows_focus(tree.id) { theme::FOCUS } else { theme::BORDER }, border);
        self.icon.draw(p, Point::new(r.w / 2, r.h / 2), ink);
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<M>, event: &Event) -> Status {
        if !for_me(cx) {
            return Status::Ignored;
        }
        let size = tree.size;
        let (status, fired) = tree.state_mut::<Press>().event(size, self.live(), cx, event);
        if fired && let Some(msg) = &self.on_press {
            cx.publish(msg.clone());
        }
        status
    }
}

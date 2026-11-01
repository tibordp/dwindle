//! A screen drawn by hand on a layer, to see the compositor and the panel
//! at work until the toolkit exists: a button (feedback, then content), a
//! checkbox, a button that flashes the screen, and an area to draw in
//! (motion).

use std::time::Duration;

use dwindle_ui::compositor::{Compositor, Kind, LayerId, Panel, SharedSurface};
use dwindle_ui::geom::{Point, Rect};
use dwindle_ui::surface::Painter;
use dwindle_ui::text::{FontClass, Fonts, Span, TextStyle};

const MARGIN: i32 = 48;
const RADIUS: i32 = 12;
const BODY: TextStyle = TextStyle::new(FontClass::Sans, 42.0);

const BUTTON: Rect = Rect::new(MARGIN, 520, 440, 110);
const FLASH: Rect = Rect::new(1072 - MARGIN - 440, 520, 440, 110);
const CHECK: Rect = Rect::new(MARGIN, 680, 80, 80);
const COUNT: Rect = Rect::new(MARGIN, 800, 976, 60);
const SKETCH: Rect = Rect::new(MARGIN, 900, 976, 500);

#[derive(Clone, Copy, PartialEq)]
enum Target {
    Button,
    Flash,
    Check,
}

fn target(p: Point) -> Option<Target> {
    [(BUTTON, Target::Button), (FLASH, Target::Flash), (CHECK, Target::Check)].into_iter().find(|(r, _)| r.contains(p)).map(|(_, t)| t)
}

fn rect_of(t: Target) -> Rect {
    match t {
        Target::Button => BUTTON,
        Target::Flash => FLASH,
        Target::Check => CHECK,
    }
}

pub struct Demo {
    fonts: Fonts,
    layer: LayerId,
    surface: SharedSurface,
    presses: u32,
    checked: bool,
    pressed: Option<Target>,
    pen: Option<Point>,
}

pub enum Touch {
    Down(Point),
    Move(Point),
    Up(Point),
}

impl Demo {
    pub fn new<P: Panel>(c: &mut Compositor<P>, now: Duration) -> Demo {
        let (layer, surface) = c.add_layer(c.screen(), 0);
        let mut demo = Demo { fonts: Fonts::new(), layer, surface, presses: 0, checked: false, pressed: None, pen: None };
        demo.paint_all();
        c.set_visible(layer, true, Kind::Full, now);
        demo
    }

    fn label(&mut self, p: &mut Painter, spans: &[Span], area: Rect, centred: bool) {
        let text = self.fonts.layout(spans, Some(area.w as f32), Some(1));
        let x = if centred { area.x + (area.w - text.width()) / 2 } else { area.x };
        let y = area.y + (area.h - text.height()) / 2;
        self.fonts.draw(p, &text, Point::new(x, y));
    }

    fn paint_button(&mut self, p: &mut Painter, t: Target) {
        let r = rect_of(t);
        let down = self.pressed == Some(t);
        let (fill, ink) = if down { (0, 255) } else { (255, 0) };
        p.fill_rect(r, 255);
        match t {
            Target::Check => {
                p.fill_rounded(r, RADIUS, fill);
                p.stroke_rounded(r, RADIUS, 3, 0);
                if self.checked != down {
                    let i = if down { 255 } else { 0 };
                    p.line(Point::new(r.x + 18, r.y + 42), Point::new(r.x + 34, r.y + 58), 8, i);
                    p.line(Point::new(r.x + 34, r.y + 58), Point::new(r.x + 62, r.y + 22), 8, i);
                }
            }
            _ => {
                p.fill_rounded(r, RADIUS, fill);
                p.stroke_rounded(r, RADIUS, 3, 0);
                let label = if t == Target::Button { "Press me" } else { "Flash" };
                self.label(p, &[Span::new(label, TextStyle { grey: ink, ..BODY.bold() })], r, true);
            }
        }
    }

    fn paint_count(&mut self, p: &mut Painter) {
        p.fill_rect(COUNT, 255);
        let text = format!("Pressed {} times; the box is {}", self.presses, if self.checked { "ticked" } else { "clear" });
        self.label(p, &[Span::new(text, BODY)], COUNT, false);
    }

    fn paint_all(&mut self) {
        let surface = self.surface.clone();
        let mut s = surface.lock().unwrap();
        let mut p = s.painter();
        p.fill(255);
        let title = self.fonts.layout(&[Span::new("dwindle simulator", TextStyle::new(FontClass::Sans, 64.0).bold())], None, None);
        self.fonts.draw(&mut p, &title, Point::new(MARGIN, MARGIN));
        let intro = [
            Span::new("Press the button: it inverts with a ", BODY),
            Span::new("fast", BODY.bold()),
            Span::new(" black-and-white update, and is cleaned up at quality once things are quiet. ", BODY),
            Span::new("Draw below", BODY.italic()),
            Span::new(" for motion updates. Press D for the update outlines.", BODY),
        ];
        let text = self.fonts.layout(&intro, Some((1072 - 2 * MARGIN) as f32), None);
        self.fonts.draw(&mut p, &text, Point::new(MARGIN, 150));
        for t in [Target::Button, Target::Flash, Target::Check] {
            self.paint_button(&mut p, t);
        }
        self.label(&mut p, &[Span::new("A checkbox", BODY)], Rect::new(CHECK.right() + 24, CHECK.y, 600, CHECK.h), false);
        self.paint_count(&mut p);
        p.stroke_rounded(SKETCH, RADIUS, 3, 0x88);
    }

    fn with_painter(&mut self, f: impl FnOnce(&mut Demo, &mut Painter)) {
        let surface = self.surface.clone();
        let mut s = surface.lock().unwrap();
        let mut p = s.painter();
        f(self, &mut p);
    }

    pub fn touch<P: Panel>(&mut self, c: &mut Compositor<P>, touch: Touch, now: Duration) {
        match touch {
            Touch::Down(p) => {
                if let Some(t) = target(p) {
                    self.pressed = Some(t);
                    self.with_painter(|d, pa| d.paint_button(pa, t));
                    c.present(self.layer, &[rect_of(t)], Kind::Feedback, now);
                } else if SKETCH.inset(8).contains(p) {
                    self.pen = Some(p);
                }
            }
            Touch::Move(p) => {
                if let Some(from) = self.pen {
                    let to = Point::new(p.x.clamp(SKETCH.x + 8, SKETCH.right() - 9), p.y.clamp(SKETCH.y + 8, SKETCH.bottom() - 9));
                    self.with_painter(|_, pa| pa.line(from, to, 6, 0));
                    let r = Rect::from_corners(from.x.min(to.x) - 4, from.y.min(to.y) - 4, from.x.max(to.x) + 5, from.y.max(to.y) + 5);
                    c.present(self.layer, &[r], Kind::Motion, now);
                    self.pen = Some(to);
                }
                if let Some(t) = self.pressed.filter(|t| !rect_of(*t).contains(p)) {
                    // Slid off: no press after all.
                    self.pressed = None;
                    self.with_painter(|d, pa| d.paint_button(pa, t));
                    c.present(self.layer, &[rect_of(t)], Kind::Feedback, now);
                }
            }
            Touch::Up(p) => {
                self.pen = None;
                let Some(t) = self.pressed.take() else { return };
                let inside = rect_of(t).contains(p);
                if inside && t == Target::Check {
                    self.checked = !self.checked;
                }
                if inside && t == Target::Button {
                    self.presses += 1;
                }
                self.with_painter(|d, pa| {
                    d.paint_button(pa, t);
                    d.paint_count(pa);
                });
                c.present(self.layer, &[rect_of(t)], Kind::Feedback, now);
                c.present(self.layer, &[COUNT], Kind::Content, now);
                if inside && t == Target::Flash {
                    c.full_refresh(now);
                }
            }
        }
    }
}

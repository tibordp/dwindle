//! Rich text with links in it: tapping one sends its message.

use std::any::Any;
use std::ops::Range;

use super::controls::PRESS_DELAY;
use crate::geom::{Point, Rect};
use crate::input::{Touch, TouchPhase};
use crate::surface::Painter;
use crate::text::{Fonts, Span, TextLayout};
use crate::theme;
use crate::widget::{Constraints, Event, EventCx, LayoutCx, PaintCx, Size, Status, Tree, Widget, for_me};

/// How far around a link a finger still counts as on it.
const REACH: i32 = theme::SPACE_XS;

pub struct Linked<M> {
    spans: Vec<Span>,
    /// By the bytes of the text they cover.
    links: Vec<(Range<usize>, M)>,
}

/// A piece of [`linked`] text.
pub enum Piece<M> {
    Text(Span),
    /// A link, in one or more spans: underlined, and tapped to send the message.
    Link(Vec<Span>, M),
}

/// Rich text, wrapped to the width it gets, with links in it.
pub fn linked<M>(pieces: impl IntoIterator<Item = Piece<M>>) -> Linked<M> {
    let mut spans: Vec<Span> = Vec::new();
    let mut links = Vec::new();
    let mut at = 0;
    for piece in pieces {
        match piece {
            Piece::Text(span) => {
                at += span.text.len();
                spans.push(span);
            }
            Piece::Link(link, msg) => {
                let start = at;
                for mut span in link {
                    at += span.text.len();
                    span.style = span.style.underline();
                    spans.push(span);
                }
                links.push((start..at, msg));
            }
        }
    }
    Linked { spans, links }
}

#[derive(Default)]
struct State {
    cached: Option<(Vec<Span>, Option<i32>, TextLayout)>,
    /// Where each link is, a rectangle a line.
    rects: Vec<Vec<Rect>>,
    pressed: Option<Pressed>,
}

struct Pressed {
    finger: u32,
    link: usize,
    /// Inside a scroll container it shows only once it's clear it isn't a scroll.
    shown: bool,
}

impl State {
    fn link_at(&self, at: Point) -> Option<usize> {
        self.rects.iter().position(|rects| rects.iter().any(|r| Rect::new(r.x - REACH, r.y - REACH, r.w + 2 * REACH, r.h + 2 * REACH).contains(at)))
    }

    fn area(&self, link: usize) -> Rect {
        self.rects.get(link).map_or(Rect::default(), |rects| rects.iter().fold(Rect::default(), |a, r| a.union(r)))
    }
}

impl<M: Clone + Send + 'static> Widget<M> for Linked<M> {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(State::default())
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let width = c.bounded_width();
        let s: &mut State = tree.state_mut();
        if s.cached.as_ref().is_none_or(|(spans, w, _)| *spans != self.spans || *w != width) {
            let layout = cx.fonts.layout(&self.spans, width.map(|w| w as f32), None);
            s.rects = self.links.iter().map(|(range, _)| Fonts::rects(&layout, range.clone())).collect();
            s.cached = Some((self.spans.clone(), width, layout));
            s.pressed = None;
        }
        let l = &s.cached.as_ref().unwrap().2;
        c.constrain(Size::new(l.width(), l.height()))
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let s: &State = tree.state();
        let Some((_, _, l)) = &s.cached else { return };
        cx.fonts.draw(p, l, Point::default());
        // A pressed link shows inverted, as a pressed button does.
        if let Some(pressed) = s.pressed.as_ref().filter(|p| p.shown) {
            for r in &s.rects[pressed.link] {
                let mut p = p.clipped(*r);
                p.fill_rect(*r, theme::INK);
                cx.fonts.draw_in(&mut p, l, Point::default(), theme::PAPER);
            }
        }
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<M>, event: &Event) -> Status {
        if !for_me(cx) {
            return Status::Ignored;
        }
        let s: &mut State = tree.state_mut();
        match *event {
            Event::Touch(Touch { finger, at, phase: TouchPhase::Down }) => {
                let Some(link) = s.link_at(at) else { return Status::Ignored };
                cx.capture(finger);
                let shown = !cx.in_scroll();
                s.pressed = Some(Pressed { finger, link, shown });
                if shown {
                    cx.feedback(s.area(link));
                } else {
                    cx.timer(PRESS_DELAY);
                }
            }
            Event::Timer => {
                let Some(pressed) = s.pressed.as_mut().filter(|p| !p.shown) else { return Status::Ignored };
                pressed.shown = true;
                let link = pressed.link;
                cx.feedback(s.area(link));
            }
            Event::Touch(Touch { finger, at, phase: TouchPhase::Move }) => {
                let Some(pressed) = s.pressed.as_ref().filter(|p| p.finger == finger) else { return Status::Ignored };
                if s.link_at(at) != Some(pressed.link) {
                    let (link, shown) = (pressed.link, pressed.shown);
                    s.pressed = None;
                    if shown {
                        cx.feedback(s.area(link));
                    }
                }
            }
            Event::Touch(Touch { finger, at, phase: TouchPhase::Up }) => {
                let Some(pressed) = s.pressed.take_if(|p| p.finger == finger) else { return Status::Ignored };
                if pressed.shown {
                    cx.feedback(s.area(pressed.link));
                }
                if s.link_at(at) == Some(pressed.link) {
                    cx.publish(self.links[pressed.link].1.clone());
                }
            }
            Event::Cancel(finger) => {
                let Some(pressed) = s.pressed.take_if(|p| p.finger == finger) else { return Status::Ignored };
                if pressed.shown {
                    cx.feedback(s.area(pressed.link));
                }
            }
            _ => return Status::Ignored,
        }
        Status::Handled
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::TextStyle;

    #[test]
    fn a_links_spans_are_underlined_and_it_covers_them_all() {
        let body = theme::body();
        let l = linked([
            Piece::Text(Span::new("See ", body)),
            Piece::Link(vec![Span::new("th", body), Span::new("is", body.bold())], 1),
            Piece::Text(Span::new(" and ", body)),
            Piece::Link(vec![Span::new("that", body)], 2),
        ]);
        assert_eq!(l.links.iter().map(|(r, m)| (r.clone(), *m)).collect::<Vec<_>>(), [(4..8, 1), (13..17, 2)]);
        assert!(l.spans[1].style.underline && !l.spans[0].style.underline);
        assert_eq!(l.spans[2].style, TextStyle { underline: true, ..body.bold() });
    }

    #[test]
    fn tapping_a_link_in_a_scroll_sends_it_and_tapping_text_doesnt() {
        use std::time::Duration;

        use crate::runtime::Ui;
        use crate::widgets::scroll;

        let body = theme::body();
        let text = linked([Piece::Text(Span::new("Plain words, then ", body)), Piece::Link(vec![Span::new("a link", body)], 7u8)]);
        let mut ui = Ui::new(scroll(text).into(), 1000, 400);
        ui.render();
        let tap = |ui: &mut Ui<u8>, x, y, ms| {
            ui.touch(Touch { finger: 0, at: Point::new(x, y), phase: TouchPhase::Down }, Duration::from_millis(ms));
            ui.tick(Duration::from_millis(ms + 150));
            ui.touch(Touch { finger: 0, at: Point::new(x, y), phase: TouchPhase::Up }, Duration::from_millis(ms + 150));
            ui.render();
        };
        tap(&mut ui, 20, 20, 0);
        assert!(ui.output().is_empty());
        let s = theme::body();
        let mut fonts = Fonts::new();
        let before = fonts.layout(&[Span::new("Plain words, then a", s)], None, None).width();
        tap(&mut ui, before - 10, 20, 1000);
        assert_eq!(ui.output(), [7]);
    }
}

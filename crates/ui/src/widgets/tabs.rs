//! Choosing which of a few views shows: a row of labels with the current one filled.

use crate::geom::{Point, Rect};
use crate::input::{Key, KeyState, Touch, TouchPhase};
use crate::surface::Painter;
use crate::text::{Span, TextLayout, TextStyle};
use crate::theme;
use crate::widget::{Constraints, Event, EventCx, LayoutCx, PaintCx, Size, Status, Tree, Widget, for_me};

/// The chosen tab belongs to the app, which puts its content in a
/// [`page`](super::page) of its own: that makes each change one full refresh. So it acts as
/// the finger comes down and doesn't show a press first, which would only hold that up.
pub struct Tabs<M> {
    labels: Vec<String>,
    selected: usize,
    on_select: Option<fn(usize) -> M>,
}

/// Equal parts of the width it's given, with `selected` of `labels` filled.
pub fn tabs<M: 'static>(labels: impl IntoIterator<Item = impl Into<String>>, selected: usize) -> Tabs<M> {
    Tabs { labels: labels.into_iter().map(Into::into).collect(), selected, on_select: None }
}

impl<M: 'static> Tabs<M> {
    pub fn on_select(mut self, f: fn(usize) -> M) -> Self {
        self.on_select = Some(f);
        self
    }

    /// The part of `width` that's tab `i`.
    fn cell(&self, i: usize, width: i32, height: i32) -> Rect {
        let n = self.labels.len().max(1) as i32;
        let (left, right) = (width * i as i32 / n, width * (i as i32 + 1) / n);
        Rect::new(left, 0, right - left, height)
    }

    fn choose(&self, i: usize, cx: &mut EventCx<M>) {
        if i != self.selected && i < self.labels.len() && let Some(f) = self.on_select {
            cx.publish(f(i));
        }
    }
}

impl<M: Send + 'static> Widget<M> for Tabs<M> {
    fn state(&self) -> Box<dyn std::any::Any + Send> {
        Box::new(Vec::<TextLayout>::new())
    }

    fn focusable(&self) -> bool {
        self.on_select.is_some()
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let width = c.bounded_width().unwrap_or(self.labels.len() as i32 * theme::ROW * 2);
        let room = (width / self.labels.len().max(1) as i32 - 2 * theme::SPACE_XS).max(0) as f32;
        let laid: Vec<TextLayout> = self
            .labels
            .iter()
            .enumerate()
            .map(|(i, label)| {
                let style = if i == self.selected { TextStyle { grey: theme::PAPER, ..theme::body().bold() } } else { theme::body() };
                cx.fonts.layout(&[Span::new(label, style)], Some(room), Some(1))
            })
            .collect();
        *tree.state_mut() = laid;
        c.constrain(Size::new(width, theme::ROW))
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let laid: &Vec<TextLayout> = tree.state();
        let (w, h) = (tree.size.w, tree.size.h);
        for (i, label) in laid.iter().enumerate() {
            let cell = self.cell(i, w, h);
            if i == self.selected {
                p.fill_rounded(cell, theme::RADIUS, theme::INK);
            }
            cx.fonts.draw(p, label, Point::new(cell.x + (cell.w - label.width()) / 2, (h - label.height()) / 2));
        }
        if cx.shows_focus(tree.id) {
            p.stroke_rounded(Rect::new(0, 0, w, h), theme::RADIUS, theme::FOCUS, theme::INK);
        }
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<M>, event: &Event) -> Status {
        if !for_me(cx) || self.on_select.is_none() {
            return Status::Ignored;
        }
        match *event {
            Event::Touch(Touch { finger, at, phase: TouchPhase::Down }) => {
                cx.capture(finger);
                let n = self.labels.len() as i32;
                self.choose((at.x * n / tree.size.w.max(1)).clamp(0, (n - 1).max(0)) as usize, cx);
                Status::Handled
            }
            Event::Touch(_) | Event::Cancel(_) => Status::Handled,
            // Round from the last tab to the first, as focus goes round a row.
            Event::Key(k) if k.state == KeyState::Pressed && k.key == Key::Left => {
                let n = self.labels.len().max(1);
                self.choose((self.selected + n - 1) % n, cx);
                Status::Handled
            }
            Event::Key(k) if k.state == KeyState::Pressed && k.key == Key::Right => {
                self.choose((self.selected + 1) % self.labels.len().max(1), cx);
                Status::Handled
            }
            _ => Status::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::runtime::Ui;

    /// The number of updates sent to the panel for a tap at `x`, with the second of four
    /// chosen, and the tab the tap chooses.
    fn tapped(x: i32) -> (usize, Vec<u8>) {
        let bar = tabs(["A", "B", "C", "D"], 1).on_select(|i| i as u8);
        let mut ui = Ui::new(bar.into(), 400, 96);
        ui.render();
        let mut updates = 0;
        for (phase, at) in [(TouchPhase::Down, 10), (TouchPhase::Up, 20)] {
            ui.touch(Touch { finger: 1, at: Point::new(x, 5), phase }, Duration::from_millis(at));
            updates += ui.render().len();
        }
        (updates, ui.output())
    }

    #[test]
    fn a_tap_chooses_the_tab_under_it_and_shows_nothing_first() {
        assert_eq!(tapped(5), (0, vec![0]));
        assert_eq!(tapped(399), (0, vec![3]));
    }

    #[test]
    fn the_chosen_one_says_nothing() {
        assert_eq!(tapped(150), (0, vec![]));
    }
}

//! A chart over evenly spaced steps, for numbers worth seeing the shape of: a line,
//! bars behind it, labels along the bottom and values marked on the line. Nothing
//! on it moves or responds.

use std::any::Any;

use crate::geom::{Point, Rect};
use crate::surface::Painter;
use crate::text::{FontClass, Fonts, Span, TextStyle};
use crate::theme;
use crate::widget::{Constraints, LayoutCx, PaintCx, Size, Tree, Widget};

const LINE: i32 = 5;
const LABEL: TextStyle = TextStyle::new(FontClass::Sans, theme::SMALL);
const MARK: TextStyle = TextStyle::new(FontClass::Sans, theme::SMALL).bold();
const GAP: i32 = theme::SPACE_XS;

pub struct Chart {
    height: i32,
    line: Vec<Option<f32>>,
    least_range: f32,
    bars: Vec<Option<f32>>,
    bars_most: f32,
    labels: Vec<(usize, String)>,
    marks: Vec<(usize, String)>,
}

/// As wide as it's given and `height` tall.
pub fn chart(height: i32) -> Chart {
    Chart { height, line: Vec::new(), least_range: 1.0, bars: Vec::new(), bars_most: 1.0, labels: Vec::new(), marks: Vec::new() }
}

impl Chart {
    /// A value at each step, drawn as a line with gaps where there's none. Its lowest
    /// is at the bottom and its highest at the top, however little lies between them
    /// up to `least_range`, which keeps small changes looking small.
    pub fn line(mut self, values: impl IntoIterator<Item = Option<f32>>, least_range: f32) -> Self {
        self.line = values.into_iter().collect();
        self.least_range = least_range;
        self
    }

    /// A value at each step, drawn as a quiet bar up from the bottom, full height at `most`.
    pub fn bars(mut self, values: impl IntoIterator<Item = Option<f32>>, most: f32) -> Self {
        self.bars = values.into_iter().collect();
        self.bars_most = most;
        self
    }

    /// Text under step `at`.
    pub fn label(mut self, at: usize, text: impl Into<String>) -> Self {
        self.labels.push((at, text.into()));
        self
    }

    /// Text by the line at step `at`, on whichever side of it has room.
    pub fn mark(mut self, at: usize, text: impl Into<String>) -> Self {
        self.marks.push((at, text.into()));
        self
    }

    fn steps(&self) -> usize {
        self.line.len().max(self.bars.len()).max(1)
    }

    /// The range the line is drawn over, if it has values.
    fn range(&self) -> Option<(f32, f32)> {
        let values = || self.line.iter().flatten().copied().filter(|v| v.is_finite());
        let low = values().reduce(f32::min)?;
        let high = values().reduce(f32::max)?;
        let spare = (self.least_range - (high - low)).max(0.0) / 2.0;
        Some((low - spare, high + spare))
    }
}

fn set(fonts: &mut Fonts, text: &str, style: TextStyle) -> crate::text::TextLayout {
    fonts.layout(&[Span::new(text, style)], None, Some(1))
}

impl<M: 'static> Widget<M> for Chart {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(())
    }

    fn layout(&self, _: &mut Tree, _: &mut LayoutCx, c: Constraints) -> Size {
        c.constrain(Size::new(c.bounded_width().unwrap_or(0), self.height))
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let width = tree.size.w;
        let label_height = set(cx.fonts, "0", LABEL).height() + GAP;
        let mark_height = set(cx.fonts, "0", MARK).height() + GAP;
        let bottom = tree.size.h - label_height;
        let slot = width as f32 / self.steps() as f32;
        let x = |i: usize| (slot * (i as f32 + 0.5)) as i32;

        if self.bars_most > 0.0 {
            for (i, value) in self.bars.iter().enumerate() {
                let share = (value.unwrap_or(0.0) / self.bars_most).clamp(0.0, 1.0);
                let height = (share * bottom as f32) as i32;
                let (left, right) = ((slot * i as f32) as i32 + 1, (slot * (i as f32 + 1.0)) as i32 - 1);
                p.fill_rect(Rect::new(left, bottom - height, (right - left).max(0), height), theme::LIGHT);
            }
        }
        p.fill_rect(Rect::new(0, bottom, width, theme::HAIRLINE), theme::INK);

        for (at, text) in &self.labels {
            let l = set(cx.fonts, text, LABEL);
            let left = (x(*at) - l.width() / 2).clamp(0, (width - l.width()).max(0));
            cx.fonts.draw(p, &l, Point::new(left, bottom + GAP));
        }

        let Some((low, high)) = self.range() else { return };
        // Room above and below for marks, which never go off the plot.
        let (top, floor) = (mark_height, bottom - mark_height);
        let y = |v: f32| floor - ((v - low) / (high - low).max(f32::EPSILON) * (floor - top) as f32) as i32;
        let points: Vec<Option<Point>> = self.line.iter().enumerate().map(|(i, v)| v.filter(|v| v.is_finite()).map(|v| Point::new(x(i), y(v)))).collect();
        for pair in points.windows(2) {
            if let [Some(from), Some(to)] = *pair {
                p.line(from, to, LINE, theme::INK);
            }
        }
        for (at, text) in &self.marks {
            let Some(Some(point)) = points.get(*at) else { continue };
            let l = set(cx.fonts, text, MARK);
            let left = (point.x - l.width() / 2).clamp(0, (width - l.width()).max(0));
            // Away from the middle, where there's always room for it.
            let top = if point.y * 2 < top + floor { point.y - mark_height } else { point.y + GAP };
            // Over the bars, it would be hard to read without paper behind it.
            p.fill_rect(Rect::new(left, top, l.width(), l.height()), theme::PAPER);
            cx.fonts.draw(p, &l, Point::new(left, top));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flat_line_gets_its_least_range_and_a_wide_one_its_own() {
        let flat = chart(100).line([Some(5.0), Some(5.0)], 4.0);
        assert_eq!(flat.range(), Some((3.0, 7.0)));
        let wide = chart(100).line([Some(0.0), None, Some(10.0)], 4.0);
        assert_eq!(wide.range(), Some((0.0, 10.0)));
        assert_eq!(chart(100).line([None, Some(f32::NAN)], 4.0).range(), None);
    }
}

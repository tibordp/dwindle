//! A context menu: a small surface over the tree, opened by whichever widget wants
//! one. It's painted over everything, and takes the touches that land on it. It's
//! small enough, and comes and goes often enough, not to flash as a dialog does.

use crate::geom::{Point, Rect};
use crate::surface::Painter;
use crate::text::{Fonts, Span, TextLayout, TextStyle};
use crate::theme;
use crate::widget::{MenuKind, MenuRequest, NodeId};

/// Clear of the edges of the visible area, and of the anchor it's opened over.
const MARGIN: i32 = theme::SPACE_S;
const GAP: i32 = theme::SPACE_L;
/// A list is at least this wide, so that a short one is still easy to hit.
const LIST_WIDTH: i32 = 320;

pub(super) struct OpenMenu {
    pub owner: NodeId,
    pub lets_through: bool,
    pub finger: Option<u32>,
    area: Rect,
    items: Vec<(TextLayout, TextLayout, Rect)>,
    pressed: Option<usize>,
    /// Labels from the left, as in a list, rather than centred.
    left: bool,
    /// The request it was opened for, where the app was shifted to then, and the visible
    /// area then: to place it again when the keyboard comes or goes.
    request: MenuRequest,
    shift: i32,
    visible: Rect,
}

/// Where a menu this big goes: centred on `anchor`, above it if there's room, otherwise
/// below, and inside `visible` whatever happens.
fn place(anchor: Rect, width: i32, height: i32, visible: Rect) -> Point {
    let x = (anchor.x + anchor.w / 2 - width / 2).clamp(visible.x + MARGIN, (visible.right() - width - MARGIN).max(visible.x + MARGIN));
    let above = anchor.y - height - GAP;
    let y = if above >= visible.y + MARGIN { above } else { anchor.bottom() + GAP };
    Point::new(x, y.clamp(visible.y + MARGIN, (visible.bottom() - height - MARGIN).max(visible.y + MARGIN)))
}

impl OpenMenu {
    pub fn new(fonts: &mut Fonts, request: MenuRequest, visible: Rect, shift: i32) -> OpenMenu {
        let style = |grey| TextStyle { grey, ..theme::body() };
        let labels: Vec<(TextLayout, TextLayout)> = request
            .items
            .iter()
            .map(|label| {
                (
                    fonts.layout(&[Span::new(label, style(theme::INK))], None, Some(1)),
                    fonts.layout(&[Span::new(label, style(theme::PAPER))], None, Some(1)),
                )
            })
            .collect();
        let widths: Vec<i32> = labels.iter().map(|(l, _)| l.width() + 2 * theme::SPACE_M).collect();
        let across: i32 = widths.iter().sum();
        // Side by side if they fit, one under another otherwise.
        let list = request.kind == MenuKind::List;
        let row = !list && across <= visible.w - 2 * MARGIN;
        let widest = widths.iter().copied().max().unwrap_or(0).max(if list { LIST_WIDTH } else { 0 });
        let (w, h) = if row { (across, theme::ROW) } else { (widest, theme::ROW * labels.len() as i32) };
        let at = place(request.anchor, w, h, visible);
        let area = Rect::new(at.x, at.y, w, h);
        let mut x = at.x;
        let items = labels
            .into_iter()
            .enumerate()
            .map(|(i, (ink, paper))| {
                let r = if row { Rect::new(x, at.y, widths[i], theme::ROW) } else { Rect::new(at.x, at.y + i as i32 * theme::ROW, widest, theme::ROW) };
                x += widths[i];
                (ink, paper, r)
            })
            .collect();
        OpenMenu { owner: request.owner, lets_through: !list, finger: None, area, items, pressed: None, left: list, request, shift, visible }
    }

    /// The same menu, placed for the visible area now and where the app is shifted to now; whether
    /// that moved it.
    pub fn place_again(&mut self, fonts: &mut Fonts, visible: Rect, shift: i32) -> bool {
        if visible == self.visible && shift == self.shift {
            return false;
        }
        let request = MenuRequest { anchor: self.request.anchor.offset(0, self.shift - shift), ..self.request.clone() };
        let finger = self.finger;
        *self = OpenMenu::new(fonts, request, visible, shift);
        self.finger = finger;
        true
    }

    #[cfg(test)]
    pub fn item_rects(&self) -> Vec<Rect> {
        self.items.iter().map(|(_, _, r)| *r).collect()
    }

    pub fn contains(&self, at: Point) -> bool {
        self.area.contains(at)
    }

    pub fn item_at(&self, at: Point) -> Option<usize> {
        self.items.iter().position(|(_, _, r)| r.contains(at))
    }

    /// The item the keys have reached, which Enter chooses.
    pub fn pressed(&self) -> Option<usize> {
        self.pressed
    }

    /// Moves the keys' highlight by `by` items, round from the last to the first: returns the
    /// area to show again. With nothing highlighted yet, forward is the first and back the last.
    pub fn step(&mut self, by: i32) -> Option<Rect> {
        let n = self.items.len() as i32;
        if n == 0 {
            return None;
        }
        let to = match self.pressed {
            Some(i) => (i as i32 + by).rem_euclid(n),
            None if by > 0 => 0,
            None => n - 1,
        };
        self.press(Some(to as usize))
    }

    /// Shows this item pressed: returns the area to show again, if that's a change.
    pub fn press(&mut self, item: Option<usize>) -> Option<Rect> {
        (self.pressed != item).then(|| {
            self.pressed = item;
            self.area
        })
    }

    pub fn paint(&self, fonts: &mut Fonts, p: &mut Painter) {
        p.fill_rounded(self.area, theme::RADIUS, theme::PAPER);
        for (i, (ink, paper, r)) in self.items.iter().enumerate() {
            let pressed = self.pressed == Some(i);
            if pressed {
                p.fill_rect(*r, theme::INK);
            }
            let label = if pressed { paper } else { ink };
            let x = if self.left { r.x + theme::SPACE_M } else { r.x + (r.w - label.width()) / 2 };
            fonts.draw(p, label, Point::new(x, r.y + (r.h - label.height()) / 2));
            if i > 0 {
                let line = if r.y == self.area.y { Rect::new(r.x, r.y, theme::HAIRLINE, r.h) } else { Rect::new(r.x, r.y, r.w, theme::HAIRLINE) };
                p.fill_rect(line, theme::MID);
            }
        }
        p.stroke_rounded(self.area, theme::RADIUS, theme::BORDER, theme::INK);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = Rect::new(0, 0, 1000, 1000);

    #[test]
    fn it_goes_above_what_it_is_for_centred_on_it() {
        let at = place(Rect::new(400, 500, 200, 40), 300, 96, SCREEN);
        assert_eq!(at, Point::new(350, 500 - 96 - GAP));
    }

    #[test]
    fn with_no_room_above_it_goes_below() {
        let at = place(Rect::new(400, 40, 200, 40), 300, 96, SCREEN);
        assert_eq!(at.y, 80 + GAP);
    }

    #[test]
    fn it_stays_on_the_screen_and_above_the_keyboard() {
        assert_eq!(place(Rect::new(0, 500, 10, 40), 300, 96, SCREEN).x, MARGIN);
        assert_eq!(place(Rect::new(990, 500, 10, 40), 300, 96, SCREEN).x, 1000 - 300 - MARGIN);
        let above_keyboard = Rect::new(0, 0, 1000, 500);
        assert_eq!(place(Rect::new(400, 20, 200, 700), 300, 96, above_keyboard).y, 500 - 96 - MARGIN);
    }
}

//! Arranging widgets: rows and columns, grids, fixed space, and a scroll
//! container.

use std::any::Any;

use crate::geom::{Point, Rect};
use crate::input::{Key, KeyState, Touch, TouchPhase};
use crate::surface::{Grey, Painter};
use crate::theme;
use crate::widget::{
    Constraints, Element, Event, EventCx, LayoutCx, PaintCx, Size, Status, Tree, UNBOUNDED, Widget, for_me,
    forward, layout_child, paint_child,
};

/// Where children sit across a row or column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Start,
    Center,
    End,
    /// As wide (in a column) or tall (in a row) as the container.
    Stretch,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Axis {
    Vertical,
    Horizontal,
}

/// Children one after another, down (a column) or across (a row).
pub struct Flex<M> {
    axis: Axis,
    children: Vec<Element<M>>,
    spacing: i32,
    padding: i32,
    align: Align,
}

pub fn column<M: 'static>(children: impl IntoIterator<Item = Element<M>>) -> Flex<M> {
    Flex { axis: Axis::Vertical, children: children.into_iter().collect(), spacing: 0, padding: 0, align: Align::Stretch }
}

pub fn row<M: 'static>(children: impl IntoIterator<Item = Element<M>>) -> Flex<M> {
    Flex { axis: Axis::Horizontal, children: children.into_iter().collect(), spacing: 0, padding: 0, align: Align::Center }
}

impl<M: 'static> Flex<M> {
    pub fn spacing(mut self, spacing: i32) -> Self {
        self.spacing = spacing;
        self
    }

    pub fn padding(mut self, padding: i32) -> Self {
        self.padding = padding;
        self
    }

    pub fn align(mut self, align: Align) -> Self {
        self.align = align;
        self
    }
}

/// Main and cross components, so one algorithm does rows and columns.
fn split(axis: Axis, s: Size) -> (i32, i32) {
    match axis {
        Axis::Vertical => (s.h, s.w),
        Axis::Horizontal => (s.w, s.h),
    }
}

fn join(axis: Axis, main: i32, cross: i32) -> Size {
    match axis {
        Axis::Vertical => Size::new(cross, main),
        Axis::Horizontal => Size::new(main, cross),
    }
}

impl<M: 'static> Widget<M> for Flex<M> {
    fn children(&self) -> &[Element<M>] {
        &self.children
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let pad = self.padding;
        let inner = c.shrink(2 * pad, 2 * pad);
        let (max_main, max_cross) = split(self.axis, inner.max);
        let (_, min_cross) = split(self.axis, inner.min);
        let gaps = self.spacing * (self.children.len() as i32 - 1).max(0);
        let child_c = |main: Option<i32>| {
            let cross_min = if self.align == Align::Stretch { max_cross.min(UNBOUNDED - 1) } else { 0 };
            let cross_min = if cross_min >= UNBOUNDED { 0 } else { cross_min };
            match main {
                Some(m) => Constraints { min: join(self.axis, m, cross_min), max: join(self.axis, m, max_cross) },
                None => Constraints { min: join(self.axis, 0, cross_min), max: join(self.axis, UNBOUNDED, max_cross) },
            }
        };
        // Fixed children first, then the free space shared by flex.
        let mut used = gaps;
        let mut sizes = vec![Size::default(); self.children.len()];
        let total_flex: u32 = self.children.iter().map(|e| e.widget().flex()).sum();
        for (i, (e, t)) in self.children.iter().zip(tree.children.iter_mut()).enumerate() {
            if e.widget().flex() == 0 || max_main >= UNBOUNDED {
                sizes[i] = layout_child(e, t, cx, child_c(None));
                used += split(self.axis, sizes[i]).0;
            }
        }
        if total_flex > 0 && max_main < UNBOUNDED {
            let free = (max_main - used).max(0);
            let mut given = 0;
            let mut seen = 0;
            for (i, (e, t)) in self.children.iter().zip(tree.children.iter_mut()).enumerate() {
                let f = e.widget().flex();
                if f == 0 {
                    continue;
                }
                seen += f;
                // Shares that add up exactly to the free space.
                let share = (free as i64 * seen as i64 / total_flex as i64) as i32 - given;
                given += share;
                sizes[i] = layout_child(e, t, cx, child_c(Some(share)));
                used += share;
            }
        }
        let content_cross = sizes.iter().map(|s| split(self.axis, *s).1).max().unwrap_or(0).max(min_cross);
        let cross = if self.align == Align::Stretch && max_cross < UNBOUNDED { max_cross } else { content_cross };
        let mut at = pad;
        for (size, t) in sizes.iter().zip(tree.children.iter_mut()) {
            let (m, x) = split(self.axis, *size);
            let off = match self.align {
                Align::Start | Align::Stretch => 0,
                Align::Center => (cross - x) / 2,
                Align::End => cross - x,
            };
            t.offset = match self.axis {
                Axis::Vertical => Point::new(pad + off, at),
                Axis::Horizontal => Point::new(at, pad + off),
            };
            at += m + self.spacing;
        }
        c.constrain(join(self.axis, used + 2 * pad, cross + 2 * pad))
    }
}

/// Takes a share of the free space in a row or column.
pub struct Expand<M> {
    child: [Element<M>; 1],
    weight: u32,
}

pub fn expand<M: 'static>(child: impl Into<Element<M>>) -> Expand<M> {
    Expand { child: [child.into()], weight: 1 }
}

impl<M: 'static> Expand<M> {
    pub fn weight(mut self, weight: u32) -> Self {
        self.weight = weight.max(1);
        self
    }
}

impl<M: 'static> Widget<M> for Expand<M> {
    fn children(&self) -> &[Element<M>] {
        &self.child
    }

    fn flex(&self) -> u32 {
        self.weight
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let size = layout_child(&self.child[0], &mut tree.children[0], cx, c);
        tree.children[0].offset = Point::default();
        c.constrain(size)
    }
}

/// One screenful of an app with several. Going to a page with another `id` starts
/// it afresh, its scroll positions and fields too, and shows it with one full
/// refresh of the screen: everything has changed, and partial updates would
/// leave ghosts of the old page.
pub struct Page<M> {
    id: u64,
    child: [Element<M>; 1],
}

pub fn page<M: 'static>(id: u64, child: impl Into<Element<M>>) -> Element<M> {
    Element::new(Page { id, child: [child.into()] }).key(id)
}

impl<M: 'static> Widget<M> for Page<M> {
    fn children(&self) -> &[Element<M>] {
        &self.child
    }

    fn page_id(&self) -> Option<u64> {
        Some(self.id)
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        tree.children[0].offset = Point::default();
        layout_child(&self.child[0], &mut tree.children[0], cx, c)
    }
}

/// A widget filling its space, with another over its top right corner.
pub struct Corner<M> {
    /// The content, and the widget over its corner.
    children: [Element<M>; 2],
}

pub fn corner<M: 'static>(content: impl Into<Element<M>>, over: impl Into<Element<M>>) -> Corner<M> {
    Corner { children: [content.into(), over.into()] }
}

impl<M: 'static> Widget<M> for Corner<M> {
    fn children(&self) -> &[Element<M>] {
        &self.children
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let size = c.constrain(c.max);
        layout_child(&self.children[0], &mut tree.children[0], cx, Constraints::tight(size));
        let over = layout_child(&self.children[1], &mut tree.children[1], cx, Constraints::loose(size));
        tree.children[1].offset = Point::new(size.w - over.w - theme::SPACE_M, theme::SPACE_M);
        size
    }
}

/// Something on a filled background: its content has to be drawn to show up on that.
pub struct Panel<M> {
    child: [Element<M>; 1],
    fill: Grey,
}

/// On ink, unless it's told otherwise.
pub fn panel<M: 'static>(child: impl Into<Element<M>>) -> Panel<M> {
    Panel { child: [child.into()], fill: theme::INK }
}

impl<M: 'static> Panel<M> {
    pub fn fill(mut self, fill: Grey) -> Self {
        self.fill = fill;
        self
    }
}

impl<M: 'static> Widget<M> for Panel<M> {
    fn children(&self) -> &[Element<M>] {
        &self.child
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let size = layout_child(&self.child[0], &mut tree.children[0], cx, c);
        tree.children[0].offset = Point::default();
        c.constrain(size)
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        p.fill_rounded(Rect::new(0, 0, tree.size.w, tree.size.h), theme::RADIUS, self.fill);
        paint_child(&self.child[0], &tree.children[0], cx, p);
    }
}

/// Something with a line round it and room inside: one of several of a kind, set apart.
pub struct Card<M> {
    child: [Element<M>; 1],
}

pub fn card<M: 'static>(child: impl Into<Element<M>>) -> Card<M> {
    Card { child: [child.into()] }
}

/// The space between a card's edge and its content.
const CARD_PADDING: i32 = theme::BORDER + theme::SPACE_S;

impl<M: 'static> Widget<M> for Card<M> {
    fn children(&self) -> &[Element<M>] {
        &self.child
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let inner = layout_child(&self.child[0], &mut tree.children[0], cx, c.shrink(2 * CARD_PADDING, 2 * CARD_PADDING));
        tree.children[0].offset = Point::new(CARD_PADDING, CARD_PADDING);
        c.constrain(Size::new(inner.w + 2 * CARD_PADDING, inner.h + 2 * CARD_PADDING))
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        p.stroke_rounded(Rect::new(0, 0, tree.size.w, tree.size.h), theme::RADIUS, theme::BORDER, theme::INK);
        paint_child(&self.child[0], &tree.children[0], cx, p);
    }
}

/// Empty space.
pub struct Space {
    size: Size,
}

pub fn space(w: i32, h: i32) -> Space {
    Space { size: Size::new(w, h) }
}

impl<M: 'static> Widget<M> for Space {
    fn layout(&self, _: &mut Tree, _: &mut LayoutCx, c: Constraints) -> Size {
        c.constrain(self.size)
    }
}

/// A horizontal line across the space it gets.
pub struct Rule {
    thickness: i32,
    grey: crate::surface::Grey,
}

/// A quiet separator.
pub fn rule() -> Rule {
    Rule { thickness: theme::HAIRLINE, grey: theme::LIGHT }
}

impl Rule {
    /// A heavy black one.
    pub fn strong(self) -> Rule {
        Rule { thickness: theme::BORDER, grey: theme::INK }
    }
}

impl<M: 'static> Widget<M> for Rule {
    fn layout(&self, _: &mut Tree, _: &mut LayoutCx, c: Constraints) -> Size {
        c.constrain(Size::new(c.bounded_width().unwrap_or(0), self.thickness))
    }

    fn paint(&self, tree: &Tree, _: &mut PaintCx, p: &mut Painter) {
        p.fill_rect(Rect::new(0, 0, tree.size.w, self.thickness), self.grey);
    }
}

/// How wide a grid column is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Track {
    Fixed(i32),
    /// As wide as its widest cell.
    Auto,
    /// A share of the remaining space.
    Fr(u32),
}

/// Children in rows, filled left to right; rows are as tall as their
/// tallest cell.
pub struct Grid<M> {
    columns: Vec<Track>,
    children: Vec<Element<M>>,
    spacing: i32,
    centred: bool,
}

pub fn grid<M: 'static>(columns: impl IntoIterator<Item = Track>, children: impl IntoIterator<Item = Element<M>>) -> Grid<M> {
    Grid { columns: columns.into_iter().collect(), children: children.into_iter().collect(), spacing: 0, centred: false }
}

impl<M: 'static> Grid<M> {
    pub fn spacing(mut self, spacing: i32) -> Self {
        self.spacing = spacing;
        self
    }

    /// Cells in the middle of their row's height, rather than at its top.
    pub fn centred(mut self) -> Self {
        self.centred = true;
        self
    }
}

impl<M: 'static> Widget<M> for Grid<M> {
    fn children(&self) -> &[Element<M>] {
        &self.children
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let n = self.columns.len().max(1);
        let gaps = self.spacing * (n as i32 - 1);
        let mut widths: Vec<i32> = self.columns.iter().map(|t| if let Track::Fixed(w) = t { *w } else { 0 }).collect();
        for (i, (e, t)) in self.children.iter().zip(tree.children.iter_mut()).enumerate() {
            if self.columns[i % n] == Track::Auto {
                let s = layout_child(e, t, cx, Constraints::loose(Size::new(UNBOUNDED, UNBOUNDED)));
                widths[i % n] = widths[i % n].max(s.w);
            }
        }
        let fixed: i32 = widths.iter().sum::<i32>() + gaps;
        let fr: u32 = self.columns.iter().map(|t| if let Track::Fr(f) = t { *f } else { 0 }).sum();
        if let (Some(max), true) = (c.bounded_width(), fr > 0) {
            let free = (max - fixed).max(0);
            let (mut given, mut seen) = (0, 0);
            for (i, t) in self.columns.iter().enumerate() {
                if let Track::Fr(f) = t {
                    seen += f;
                    let share = (free as i64 * seen as i64 / fr as i64) as i32 - given;
                    given += share;
                    widths[i] = share;
                }
            }
        }
        let mut y = 0;
        let mut row_h = 0;
        for (i, (e, t)) in self.children.iter().zip(tree.children.iter_mut()).enumerate() {
            let col = i % n;
            if col == 0 && i > 0 {
                y += row_h + self.spacing;
                row_h = 0;
            }
            let s = layout_child(e, t, cx, Constraints { min: Size::new(widths[col], 0), max: Size::new(widths[col], UNBOUNDED) });
            let x: i32 = widths[..col].iter().sum::<i32>() + self.spacing * col as i32;
            t.offset = Point::new(x, y);
            row_h = row_h.max(s.h);
        }
        let height = if self.children.is_empty() { 0 } else { y + row_h };
        if self.centred {
            for cells in tree.children.chunks_mut(n) {
                let tallest = cells.iter().map(|t| t.size.h).max().unwrap_or(0);
                for t in cells {
                    t.offset.y += (tallest - t.size.h) / 2;
                }
            }
        }
        c.constrain(Size::new(widths.iter().sum::<i32>() + gaps, height))
    }
}

/// How far a finger moves before a touch counts as a drag: about 3 mm.
pub const SLOP: i32 = 35;

/// Content taller than its space, turned a page at a time: the content
/// stays put while the finger moves, and letting go turns to the previous
/// or next page, in one quality update. Following the finger would mean a
/// stream of fast updates over the whole view, which the panel can't keep
/// up with.
pub struct Scroll<M> {
    child: [Element<M>; 1],
    start: i32,
    reveal: Option<u64>,
    on_turn: Option<fn(i32) -> M>,
}

pub fn scroll<M: 'static>(child: impl Into<Element<M>>) -> Scroll<M> {
    Scroll { child: [child.into()], start: 0, reveal: None, on_turn: None }
}

impl<M> Scroll<M> {
    /// Scrolled this far down when it first appears: to come back to where a reader was.
    pub fn start_at(mut self, offset: i32) -> Self {
        self.start = offset;
        self
    }

    /// Scrolled so that the element keyed `key` inside is at the top, whenever this is given a
    /// key it wasn't given last time.
    pub fn reveal(mut self, key: Option<impl std::hash::Hash>) -> Self {
        self.reveal = key.map(Tree::hash_key);
        self
    }

    /// Says how far down it is each time a page is turned.
    pub fn on_turn(mut self, f: fn(i32) -> M) -> Self {
        self.on_turn = Some(f);
        self
    }
}

#[derive(Default)]
struct ScrollState {
    offset: i32,
    /// Where the page was when the current touch started.
    page: i32,
    drag: Option<Drag>,
    started: bool,
    revealed: Option<u64>,
}

struct Drag {
    finger: u32,
    start: Point,
    /// Taken over from the children: it's a scroll.
    claimed: bool,
}

impl<M: 'static> Scroll<M> {
    fn max_offset(tree: &Tree) -> i32 {
        (tree.children[0].size.h - tree.size.h).max(0)
    }

    /// How far a page turns: a screenful, less a little to read on from.
    fn step(tree: &Tree) -> i32 {
        (tree.size.h - theme::SPACE_L).max(1)
    }
}

/// Whether `tree` is a scroll container's, whose view clips what's inside.
pub fn is_scroll(tree: &Tree) -> bool {
    tree.state.is::<ScrollState>()
}

impl<M: 'static> Widget<M> for Scroll<M> {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(ScrollState::default())
    }

    fn children(&self) -> &[Element<M>] {
        &self.child
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let inner = Constraints { min: Size::new(c.min.w, 0), max: Size::new(c.max.w, UNBOUNDED) };
        let content = layout_child(&self.child[0], &mut tree.children[0], cx, inner);
        let size = c.constrain(Size::new(content.w, content.h.min(c.max.h)));
        tree.size = size;
        let max = Self::max_offset(tree);
        let wanted = self.reveal.filter(|k| tree.state::<ScrollState>().revealed != Some(*k)).and_then(|k| tree.children[0].find_keyed(k).map(|at| (k, at.y)));
        let s: &mut ScrollState = tree.state_mut();
        if !s.started {
            s.started = true;
            s.offset = self.start;
        }
        if let Some((key, y)) = wanted {
            s.revealed = Some(key);
            s.offset = y;
        }
        s.offset = s.offset.clamp(0, max);
        s.page = if s.drag.is_none() { s.offset } else { s.page };
        tree.children[0].offset = Point::new(0, -s.offset);
        size
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        paint_child(&self.child[0], &tree.children[0], cx, p);
        // Where in the content the view is: a thin bar at the right.
        let (view, content) = (tree.size.h, tree.children[0].size.h);
        if content > view {
            let s: &ScrollState = tree.state();
            let h = (view as i64 * view as i64 / content as i64) as i32;
            let y = (s.offset as i64 * (view - h) as i64 / (content - view) as i64) as i32;
            p.fill_rounded(Rect::new(tree.size.w - theme::SPACE_XS, y, theme::SPACE_XS / 2, h), 2, theme::MID);
        }
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<M>, event: &Event) -> Status {
        let ours = for_me(cx);
        match event {
            Event::Touch(Touch { finger, at, phase: TouchPhase::Down }) if cx.target.is_none() => {
                let s: &mut ScrollState = tree.state_mut();
                s.drag = Some(Drag { finger: *finger, start: *at, claimed: false });
                s.page = s.offset;
                cx.in_scroll = true;
                let status = forward(&self.child, tree, cx, event);
                cx.in_scroll = false;
                if status == Status::Ignored {
                    cx.capture(*finger);
                }
                Status::Handled
            }
            Event::Touch(t @ Touch { phase: TouchPhase::Move, .. }) => {
                let max = Self::max_offset(tree);
                let s: &mut ScrollState = tree.state_mut();
                let Some(d) = s.drag.as_mut().filter(|d| d.finger == t.finger) else {
                    return if ours { Status::Ignored } else { forward(&self.child, tree, cx, event) };
                };
                let dy = t.at.y - d.start.y;
                if !d.claimed && dy.abs() > SLOP && max > 0 {
                    d.claimed = true;
                    // The child that had the touch gets a cancel.
                    if !ours {
                        let _ = forward(&self.child, tree, cx, &Event::Cancel(t.finger));
                    }
                    cx.capture(t.finger);
                }
                let s: &mut ScrollState = tree.state_mut();
                if !s.drag.as_ref().unwrap().claimed {
                    return if ours { Status::Handled } else { forward(&self.child, tree, cx, event) };
                }
                // The page turns when the finger lets go.
                Status::Handled
            }
            Event::Touch(t @ Touch { phase: TouchPhase::Up, .. }) => {
                let (view_h, max, step) = (tree.size.h, Self::max_offset(tree), Self::step(tree));
                let s: &mut ScrollState = tree.state_mut();
                let claimed = s.drag.as_ref().filter(|d| d.finger == t.finger && d.claimed).map(|d| d.start.y - t.at.y);
                s.drag = None;
                let Some(moved) = claimed else {
                    return if ours { Status::Handled } else { forward(&self.child, tree, cx, event) };
                };
                // A deliberate drag turns the page; a nudge doesn't.
                s.offset = if moved > view_h / 6 {
                    (s.page + step).min(max)
                } else if moved < -view_h / 6 {
                    (s.page - step).max(0)
                } else {
                    s.page
                };
                let offset = s.offset;
                tree.children[0].offset = Point::new(0, -offset);
                // Settled on a page: content, not motion.
                cx.invalidate();
                if let Some(f) = self.on_turn {
                    cx.publish(f(offset));
                }
                Status::Handled
            }
            Event::Cancel(_) if ours => {
                tree.state_mut::<ScrollState>().drag = None;
                Status::Handled
            }
            // A page key nothing inside took. At either end the key is left for a container
            // around this one.
            Event::Key(k) if ours && k.state == KeyState::Pressed && matches!(k.key, Key::PageDown | Key::PageUp) => {
                let (step, max) = (Self::step(tree), Self::max_offset(tree));
                let s: &mut ScrollState = tree.state_mut();
                let to = if k.key == Key::PageDown { (s.offset + step).min(max) } else { (s.offset - step).max(0) };
                if to == s.offset || s.drag.is_some() {
                    return Status::Ignored;
                }
                s.offset = to;
                s.page = to;
                tree.children[0].offset = Point::new(0, -to);
                cx.invalidate();
                if let Some(f) = self.on_turn {
                    cx.publish(f(to));
                }
                Status::Handled
            }
            _ => forward(&self.child, tree, cx, event),
        }
    }
}

/// Scrolls the containers above `target` so that it shows within `shows`
/// (in `tree`'s coordinates: the part of the screen not covered), the
/// nearest container first. Returns where it ends up, which may still be
/// outside `shows` if scrolling couldn't bring it in.
pub fn reveal(tree: &mut Tree, target: crate::widget::NodeId, shows: Rect) -> Option<Rect> {
    /// `origin` is `tree`'s top-left corner in the coordinates of `shows`.
    fn go(tree: &mut Tree, target: crate::widget::NodeId, origin: Point, shows: Rect) -> Option<Rect> {
        let idx = tree.children.iter().position(|c| c.contains(target));
        let rect = match idx {
            None => return (tree.id == target).then(|| Rect::new(0, 0, tree.size.w, tree.size.h)),
            Some(i) => {
                let c = &mut tree.children[i];
                let off = c.offset;
                go(c, target, Point::new(origin.x + off.x, origin.y + off.y), shows)?.offset(off.x, off.y)
            }
        };
        if let Some(s) = tree.state.downcast_mut::<ScrollState>() {
            let view = tree.size.h;
            // The part of its view that shows; all of it, if none does.
            let (mut top, mut bottom) = ((shows.y - origin.y).max(0), (shows.bottom() - origin.y).min(view));
            if top >= bottom {
                (top, bottom) = (0, view);
            }
            let content = &mut tree.children[0];
            let mut offset = s.offset;
            if rect.y < top || rect.h > bottom - top {
                offset += rect.y - top;
            } else if rect.bottom() > bottom {
                offset += rect.bottom() - bottom;
            }
            offset = offset.clamp(0, (content.size.h - view).max(0));
            let delta = offset - s.offset;
            s.offset = offset;
            s.page = offset;
            content.offset = Point::new(0, -offset);
            return Some(rect.offset(0, -delta));
        }
        Some(rect)
    }
    go(tree, target, Point::default(), shows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::Fonts;

    fn lay(e: Element<()>, w: i32, h: i32) -> Tree {
        let mut tree = Tree::new(&e);
        let mut fonts = Fonts::new();
        let size = e.widget().layout(&mut tree, &mut LayoutCx { fonts: &mut fonts, covered: 0 }, Constraints::tight(Size::new(w, h)));
        tree.size = size;
        tree
    }

    fn boxes(t: &Tree) -> Vec<Rect> {
        t.children.iter().map(Tree::bounds).collect()
    }

    #[test]
    fn a_column_shares_what_is_left_among_expanding_children() {
        let t = lay(
            column([space(10, 100).into(), expand(space(0, 0)).into(), expand(space(0, 0)).weight(3).into()]).spacing(10).padding(20).into(),
            400,
            1000,
        );
        // 1000 - 40 padding - 20 gaps - 100 fixed = 840, split 1:3.
        assert_eq!(boxes(&t), vec![Rect::new(20, 20, 360, 100), Rect::new(20, 130, 360, 210), Rect::new(20, 350, 360, 630)]);
    }

    #[test]
    fn a_row_centres_children_across() {
        let t = lay(row([space(50, 20).into(), space(50, 60).into()]).spacing(5).into(), 300, 100);
        assert_eq!(boxes(&t), vec![Rect::new(0, 40, 50, 20), Rect::new(55, 20, 50, 60)]);
    }

    #[test]
    fn grid_columns_are_fixed_sized_to_content_or_shared() {
        let cells = [space(30, 10), space(0, 0), space(0, 50), space(70, 10), space(0, 0), space(0, 0)];
        let t = lay(grid([Track::Auto, Track::Fixed(100), Track::Fr(1)], cells.map(Element::from)).spacing(10).into(), 500, 400);
        // Auto is 70 (its widest cell); the rest of 500 - 170 - 20 goes to Fr.
        assert_eq!(
            boxes(&t),
            vec![
                Rect::new(0, 0, 70, 10),
                Rect::new(80, 0, 100, 0),
                Rect::new(190, 0, 310, 50),
                Rect::new(0, 60, 70, 10),
                Rect::new(80, 60, 100, 0),
                Rect::new(190, 60, 310, 0),
            ]
        );
    }

    #[test]
    fn a_scroll_container_holds_taller_content_in_its_space() {
        let t = lay(scroll(column((0..10).map(|_| space(10, 100).into()))).into(), 200, 300);
        assert_eq!(t.size, Size::new(200, 300));
        assert_eq!(t.children[0].size.h, 1000);
    }

    #[test]
    fn a_scroll_starts_where_its_told_reveals_a_key_and_says_where_its_turned_to() {
        use std::time::Duration;

        use crate::input::{Touch, TouchPhase};
        use crate::runtime::Ui;

        use crate::widget::Keyed;

        let content = || column((0..40).map(|i| Keyed::<i32>::key(space(10, 100), format!("item {i}"))));
        let turn = |ui: &mut Ui<i32>| {
            for (phase, y) in [(TouchPhase::Down, 700), (TouchPhase::Move, 300), (TouchPhase::Up, 300)] {
                ui.touch(Touch { finger: 0, at: Point::new(50, y), phase }, Duration::ZERO);
            }
            ui.render();
            ui.output()
        };
        let step = 800 - theme::SPACE_L;

        let mut ui = Ui::new(scroll(content()).start_at(1000).on_turn(|o| o).into(), 400, 800);
        ui.render();
        assert_eq!(turn(&mut ui), [1000 + step]);

        let mut ui = Ui::new(scroll(content()).reveal(Some("item 15")).on_turn(|o| o).into(), 400, 800);
        ui.render();
        assert_eq!(turn(&mut ui), [1500 + step]);
        // Given the same again, it stays where it was turned to.
        ui.set_root(scroll(content()).reveal(Some("item 15")).on_turn(|o| o).into());
        ui.render();
        assert_eq!(turn(&mut ui), [1500 + 2 * step]);
    }
}


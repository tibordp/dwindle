//! The standard widgets: text, button, checkbox, list item, text field.

use std::any::Any;
use std::sync::Arc;
use std::time::Duration;

use super::icon::{Icon, ROW_SIZE};
use super::select::{Did, Rules, Selecting, Shown, editing_keys, paint_selection};
use crate::geom::{Point, Rect};
use crate::input::{Key, KeyState, Purpose, Touch, TouchPhase};
use crate::surface::{Grey, Painter};
use crate::text::{Edit, Editor, FontClass, Span, TextLayout, TextSelection, TextStyle};
use crate::theme;
use crate::widget::{Constraints, Event, EventCx, LayoutCx, PaintCx, Size, Status, Tree, UNBOUNDED, Widget, for_me};

/// How long a press inside a scroll container waits before it shows, in
/// case the touch becomes a scroll.
pub const PRESS_DELAY: Duration = Duration::from_millis(100);
/// How long a quick tap shows pressed.
const TAP_SHOWN: Duration = Duration::from_millis(150);

/// The edit for an arrow, Home or End: moving the cursor, a word at a time with Ctrl or Alt,
/// and with Shift, taking the selection with it.
fn moving(key: Key, word: bool, shift: bool) -> Edit {
    match (key, word, shift) {
        (Key::Left, false, false) => Edit::Left,
        (Key::Left, true, false) => Edit::WordLeft,
        (Key::Left, false, true) => Edit::SelectLeft,
        (Key::Left, true, true) => Edit::SelectWordLeft,
        (Key::Right, false, false) => Edit::Right,
        (Key::Right, true, false) => Edit::WordRight,
        (Key::Right, false, true) => Edit::SelectRight,
        (Key::Right, true, true) => Edit::SelectWordRight,
        (Key::Up, _, false) => Edit::Up,
        (Key::Up, _, true) => Edit::SelectUp,
        (Key::Down, _, false) => Edit::Down,
        (Key::Down, _, true) => Edit::SelectDown,
        (Key::Home, _, false) => Edit::Home,
        (Key::Home, _, true) => Edit::SelectHome,
        (_, _, false) => Edit::End,
        (_, _, true) => Edit::SelectEnd,
    }
}

/// Rich text, wrapped to the width it gets.
pub struct Text {
    spans: Vec<Span>,
    max_lines: Option<usize>,
    /// Whether it takes the height of all `max_lines`, however few it fills.
    keep_lines: bool,
    selectable: bool,
}

pub fn text(s: impl Into<String>) -> Text {
    Text { spans: vec![Span::new(s, theme::body())], max_lines: None, keep_lines: false, selectable: false }
}

pub fn rich(spans: impl IntoIterator<Item = Span>) -> Text {
    Text { spans: spans.into_iter().collect(), max_lines: None, keep_lines: false, selectable: false }
}

impl Text {
    pub fn style(mut self, style: TextStyle) -> Self {
        for s in &mut self.spans {
            s.style = style;
        }
        self
    }

    /// At most `n` lines, the last ending in "…" if cut.
    pub fn lines(mut self, n: usize) -> Self {
        self.max_lines = Some(n);
        self
    }

    /// At most `n` lines, always as tall as `n` of them: for text that changes in place, so
    /// that the content below it stays where it is.
    pub fn keep_lines(mut self, n: usize) -> Self {
        self.max_lines = Some(n);
        self.keep_lines = true;
        self
    }

    /// A long press selects from it, to copy.
    pub fn selectable(mut self) -> Self {
        self.selectable = true;
        self
    }

    fn joined(&self) -> String {
        self.spans.iter().map(|s| s.text.as_str()).collect()
    }
}

#[derive(Default)]
struct TextState {
    cached: Option<(Vec<Span>, Option<i32>, TextLayout)>,
    selecting: Selecting,
    selection: Option<TextSelection>,
}

impl<M: 'static> Widget<M> for Text {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(TextState::default())
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let width = c.bounded_width();
        let s: &mut TextState = tree.state_mut();
        let fresh = s.cached.as_ref().is_none_or(|(spans, w, _)| *spans != self.spans || *w != width);
        if fresh {
            let layout = cx.fonts.layout(&self.spans, width.map(|w| w as f32), self.max_lines);
            s.cached = Some((self.spans.clone(), width, layout));
            s.selection = None;
        }
        let l = &s.cached.as_ref().unwrap().2;
        let height = match self.max_lines.filter(|_| self.keep_lines) {
            Some(n) => {
                // A line's height, from a line of this style if there's none to go by.
                let line = if l.lines() > 0 && l.height() > 0 {
                    l.height() as f32 / l.lines() as f32
                } else {
                    let style = self.spans.first().map_or_else(theme::body, |s| s.style);
                    cx.fonts.layout(&[Span::new("X", style)], None, Some(1)).height() as f32
                };
                (line * n as f32).ceil() as i32
            }
            None => l.height(),
        };
        c.constrain(Size::new(l.width(), height))
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let s: &TextState = tree.state();
        if let Some((_, _, l)) = &s.cached {
            cx.fonts.draw(p, l, Point::default());
            if let Some(selection) = &s.selection {
                paint_selection(p, &selection.rects(l), Point::default(), true);
            }
        }
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<M>, event: &Event) -> Status {
        if !self.selectable || !for_me(cx) {
            return Status::Ignored;
        }
        let bounds = Rect::new(0, 0, tree.size.w, tree.size.h);
        let s: &mut TextState = tree.state_mut();
        let Some((_, _, layout)) = &s.cached else { return Status::Ignored };
        let text = self.joined();
        let mut source = Shown { layout, text: &text, selection: &mut s.selection };
        match s.selecting.event(&mut source, Rules::default(), Point::default(), bounds, cx, event) {
            Did::Nothing => Status::Ignored,
            _ => Status::Handled,
        }
    }
}

/// The end of a list of lines, as many whole ones as fit in the height it
/// gets, the last at the bottom: for a log.
pub struct Tail {
    lines: Vec<String>,
    style: TextStyle,
    selectable: bool,
}

pub fn tail(lines: impl IntoIterator<Item = String>, style: TextStyle) -> Tail {
    Tail { lines: lines.into_iter().collect(), style, selectable: false }
}

impl Tail {
    /// A long press selects from it, to copy. The shown lines stay as they are while
    /// there's a selection, however many lines arrive.
    pub fn selectable(mut self) -> Self {
        self.selectable = true;
        self
    }
}

#[derive(Default)]
struct TailState {
    text: String,
    shown: Option<TextLayout>,
    selecting: Selecting,
    selection: Option<TextSelection>,
}

impl<M: 'static> Widget<M> for Tail {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(TailState::default())
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let size = c.constrain(c.max);
        let line = cx.fonts.layout(&[Span::new("Ag", self.style)], None, None).height().max(1);
        let fit = (size.h / line) as usize;
        let first = self.lines.len().saturating_sub(fit);
        let s: &mut TailState = tree.state_mut();
        if s.selection.is_none() {
            s.text = self.lines[first..].join("\n");
            s.shown = Some(cx.fonts.layout(&[Span::new(&s.text, self.style)], None, None));
        }
        size
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let s: &TailState = tree.state();
        if let Some(shown) = &s.shown {
            cx.fonts.draw(p, shown, Point::default());
            if let Some(selection) = &s.selection {
                paint_selection(p, &selection.rects(shown), Point::default(), true);
            }
        }
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<M>, event: &Event) -> Status {
        if !self.selectable || !for_me(cx) {
            return Status::Ignored;
        }
        let bounds = Rect::new(0, 0, tree.size.w, tree.size.h);
        let s: &mut TailState = tree.state_mut();
        let Some(layout) = &s.shown else { return Status::Ignored };
        let mut source = Shown { layout, text: &s.text, selection: &mut s.selection };
        match s.selecting.event(&mut source, Rules::default(), Point::default(), bounds, cx, event) {
            Did::Nothing => Status::Ignored,
            _ => Status::Handled,
        }
    }
}

/// Being pressed: shared by everything that's tapped.
#[derive(Default)]
pub(super) struct Press {
    finger: Option<u32>,
    /// Drawn pressed.
    pub(super) shown: bool,
    /// Pressed inside a scroll container, not shown yet.
    waiting: bool,
    /// A quick tap fired; showing pressed until the timer.
    releasing: bool,
}

impl Press {
    /// Handles a touch or timer; returns the status and whether it was a
    /// press, to act on.
    pub(super) fn event<M>(&mut self, size: Size, enabled: bool, cx: &mut EventCx<M>, event: &Event) -> (Status, bool) {
        let bounds = Rect::new(0, 0, size.w, size.h);
        let was = self.shown;
        let mut fired = false;
        match *event {
            Event::Touch(Touch { finger, at, phase: TouchPhase::Down }) if enabled && bounds.contains(at) => {
                cx.capture(finger);
                self.finger = Some(finger);
                if cx.in_scroll() {
                    self.waiting = true;
                    cx.timer(PRESS_DELAY);
                } else {
                    self.shown = true;
                }
            }
            Event::Touch(Touch { finger, at, phase: TouchPhase::Move }) if self.finger == Some(finger) => {
                if !bounds.contains(at) {
                    *self = Press::default();
                }
            }
            Event::Touch(Touch { finger, at, phase: TouchPhase::Up }) if self.finger == Some(finger) => {
                self.finger = None;
                if bounds.contains(at) {
                    fired = true;
                    if self.waiting {
                        self.waiting = false;
                        self.shown = true;
                        self.releasing = true;
                        cx.timer(TAP_SHOWN);
                    } else {
                        self.shown = false;
                    }
                } else {
                    *self = Press::default();
                }
            }
            Event::Cancel(finger) if self.finger == Some(finger) => *self = Press::default(),
            Event::Timer => {
                if self.waiting && self.finger.is_some() {
                    self.waiting = false;
                    self.shown = true;
                } else if self.releasing {
                    self.releasing = false;
                    self.shown = false;
                }
            }
            Event::Key(k) if k.state == KeyState::Pressed && matches!(k.key, Key::Enter | Key::Char(' ')) && enabled => {
                fired = true;
            }
            _ => return (Status::Ignored, false),
        }
        if self.shown != was {
            cx.feedback(bounds);
        }
        (Status::Handled, fired)
    }
}

/// The colours a control is drawn in: pressed ones are inverted.
pub(super) fn colours(pressed: bool, filled: bool) -> (Grey, Grey) {
    match pressed != filled {
        true => (theme::INK, theme::PAPER),
        false => (theme::PAPER, theme::INK),
    }
}

/// A ring inside a focused control's thick border, where the thick border alone doesn't show
/// focus plainly. A control filled with ink hides a border of ink altogether, and gets a ring
/// of paper just inside. A control with a border at rest (`bordered`) shows focus only as that
/// border thickening, which a small panel scales to a pixel or two of difference, so a control
/// with a border, filled with paper, gets a ring of ink a little further in. A control with no
/// border at rest needs no ring: the border appearing is plain enough. The corners of `r` are
/// `radius`.
pub(crate) fn focus_inside(p: &mut Painter, r: Rect, radius: i32, fill: Grey, bordered: bool) {
    let (inset, ring) = match (fill == theme::INK, bordered) {
        (true, _) => (theme::FOCUS, theme::PAPER),
        (false, true) => (theme::FOCUS + FOCUS_GAP, theme::INK),
        (false, false) => return,
    };
    p.stroke_rounded(r.inset(inset), (radius - inset).max(0), theme::BORDER, ring);
}

/// The paper between a focused control's border and the ring inside it.
const FOCUS_GAP: i32 = 4;

pub struct Button<M> {
    label: String,
    on_press: Option<M>,
    primary: bool,
    small: bool,
    enabled: bool,
    height: i32,
}

pub fn button<M: Clone + Send + 'static>(label: impl Into<String>) -> Button<M> {
    Button { label: label.into(), on_press: None, primary: false, small: false, enabled: true, height: theme::TOUCH }
}

impl<M: Clone + Send + 'static> Button<M> {
    pub fn on_press(mut self, msg: M) -> Self {
        self.on_press = Some(msg);
        self
    }

    /// Filled, for the main action.
    pub fn primary(mut self) -> Self {
        self.primary = true;
        self
    }

    /// Smaller text and margins, for out of the way; as easy to hit.
    pub fn small(mut self) -> Self {
        self.small = true;
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// At least this tall, for keys that make up a pad.
    pub fn tall(mut self, height: i32) -> Self {
        self.height = height;
        self
    }

    fn live(&self) -> bool {
        self.enabled && self.on_press.is_some()
    }

    fn style(&self, pressed: bool) -> TextStyle {
        let ink = if !self.live() { theme::MID } else { colours(pressed, self.primary).1 };
        let size = if self.small { theme::small() } else { theme::body() };
        TextStyle { grey: ink, ..size.bold() }
    }
}

#[derive(Default)]
struct ButtonState {
    press: Press,
    label: Option<(bool, TextLayout)>,
}

impl<M: Clone + Send + 'static> Widget<M> for Button<M> {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(ButtonState::default())
    }

    fn focusable(&self) -> bool {
        self.live()
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let s: &mut ButtonState = tree.state_mut();
        let pressed = s.press.shown;
        let label = cx.fonts.layout(&[Span::new(&self.label, self.style(pressed))], None, Some(1));
        let margin = if self.small { theme::SPACE_M } else { theme::SPACE_L };
        let size = Size::new(label.width() + 2 * margin, (label.height() + 2 * theme::SPACE_S).max(self.height));
        s.label = Some((pressed, label));
        c.constrain(size)
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let s: &ButtonState = tree.state();
        let r = Rect::new(0, 0, tree.size.w, tree.size.h);
        let (fill, _) = colours(s.press.shown, self.primary && self.live());
        p.fill_rounded(r, theme::RADIUS, fill);
        let border = if cx.shows_focus(tree.id) { theme::FOCUS } else { theme::BORDER };
        p.stroke_rounded(r, theme::RADIUS, border, if self.live() { theme::INK } else { theme::MID });
        if cx.shows_focus(tree.id) {
            focus_inside(p, r, theme::RADIUS, fill, true);
        }
        if let Some((_, label)) = &s.label {
            let at = Point::new((r.w - label.width()) / 2, (r.h - label.height()) / 2);
            cx.fonts.draw(p, label, at);
        }
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<M>, event: &Event) -> Status {
        if !for_me(cx) {
            return Status::Ignored;
        }
        let size = tree.size;
        let s: &mut ButtonState = tree.state_mut();
        let (status, fired) = s.press.event(size, self.live(), cx, event);
        if fired && let Some(msg) = &self.on_press {
            cx.publish(msg.clone());
        }
        status
    }
}

/// One line of text, as big as fits, between two sizes. Past the smallest it shows
/// its end. It's as tall as it is at the largest, so it doesn't move the widgets around it.
pub struct FitText {
    text: String,
    largest: f32,
    smallest: f32,
    bold: bool,
    selectable: bool,
}

/// How much smaller each size it tries is.
const FIT_STEP: f32 = 4.0;

pub fn fit_text(text: impl Into<String>, largest: f32, smallest: f32) -> FitText {
    FitText { text: text.into(), largest, smallest, bold: false, selectable: false }
}

impl FitText {
    pub fn bold(mut self) -> Self {
        self.bold = true;
        self
    }

    /// A long press selects all of it, to copy.
    pub fn selectable(mut self) -> Self {
        self.selectable = true;
        self
    }

    fn style(&self, size: f32) -> TextStyle {
        let style = TextStyle::new(FontClass::Sans, size);
        if self.bold { style.bold() } else { style }
    }
}

impl<M: 'static> Widget<M> for FitText {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(FitState::default())
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let width = c.bounded_width().unwrap_or(UNBOUNDED);
        let mut size = self.largest;
        let mut text = cx.fonts.layout(&[Span::new(&self.text, self.style(size))], None, Some(1));
        while text.width() > width && size > self.smallest {
            size = (size - FIT_STEP).max(self.smallest);
            text = cx.fonts.layout(&[Span::new(&self.text, self.style(size))], None, Some(1));
        }
        let height = cx.fonts.layout(&[Span::new("Ag", self.style(self.largest))], None, Some(1)).height();
        let s: &mut FitState = tree.state_mut();
        if s.of != self.text {
            s.of = self.text.clone();
            s.selection = None;
        }
        s.shown = Some(text);
        c.constrain(Size::new(width, height))
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let s: &FitState = tree.state();
        if let Some(text) = &s.shown {
            // Right aligned, and centred on the line as tall as it could have been.
            let at = Point::new(tree.size.w - text.width(), (tree.size.h - text.height()) / 2);
            cx.fonts.draw(p, text, at);
            if let Some(selection) = &s.selection {
                paint_selection(p, &selection.rects(text), at, false);
            }
        }
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<M>, event: &Event) -> Status {
        if !self.selectable || self.text.is_empty() || !for_me(cx) {
            return Status::Ignored;
        }
        let size = tree.size;
        let bounds = Rect::new(0, 0, size.w, size.h);
        let s: &mut FitState = tree.state_mut();
        let Some(layout) = &s.shown else { return Status::Ignored };
        let origin = Point::new(size.w - layout.width(), (size.h - layout.height()) / 2);
        let mut source = Shown { layout, text: &self.text, selection: &mut s.selection };
        let rules = Rules { whole: true, ..Rules::default() };
        match s.selecting.event(&mut source, rules, origin, bounds, cx, event) {
            Did::Nothing => Status::Ignored,
            _ => Status::Handled,
        }
    }
}

#[derive(Default)]
struct FitState {
    of: String,
    shown: Option<TextLayout>,
    selecting: Selecting,
    selection: Option<TextSelection>,
}

pub struct Checkbox<M> {
    label: String,
    checked: bool,
    on_toggle: Option<fn(bool) -> M>,
}

pub fn checkbox<M: 'static>(label: impl Into<String>, checked: bool) -> Checkbox<M> {
    Checkbox { label: label.into(), checked, on_toggle: None }
}

impl<M: 'static> Checkbox<M> {
    pub fn on_toggle(mut self, f: fn(bool) -> M) -> Self {
        self.on_toggle = Some(f);
        self
    }
}

const BOX: i32 = 56;

#[derive(Default)]
struct CheckState {
    press: Press,
    label: Option<TextLayout>,
}

impl<M: 'static> Widget<M> for Checkbox<M> {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(CheckState::default())
    }

    fn focusable(&self) -> bool {
        self.on_toggle.is_some()
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let ink = if self.on_toggle.is_some() { theme::INK } else { theme::MID };
        let label = cx.fonts.layout(&[Span::new(&self.label, TextStyle { grey: ink, ..theme::body() })], None, Some(1));
        let size = Size::new(BOX + theme::SPACE_M + label.width(), theme::TOUCH.max(label.height()));
        tree.state_mut::<CheckState>().label = Some(label);
        c.constrain(size)
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let s: &CheckState = tree.state();
        let r = Rect::new(0, (tree.size.h - BOX) / 2, BOX, BOX);
        let (fill, mark) = colours(s.press.shown, self.checked);
        p.fill_rounded(r, theme::RADIUS / 2, fill);
        let border = if cx.shows_focus(tree.id) { theme::FOCUS } else { theme::BORDER };
        p.stroke_rounded(r, theme::RADIUS / 2, border, if self.on_toggle.is_some() { theme::INK } else { theme::MID });
        if cx.shows_focus(tree.id) {
            focus_inside(p, r, theme::RADIUS / 2, fill, true);
        }
        if self.checked != s.press.shown {
            p.line(Point::new(r.x + 13, r.y + 29), Point::new(r.x + 24, r.y + 40), 7, mark);
            p.line(Point::new(r.x + 24, r.y + 40), Point::new(r.x + 43, r.y + 16), 7, mark);
        }
        if let Some(label) = &s.label {
            cx.fonts.draw(p, label, Point::new(BOX + theme::SPACE_M, (tree.size.h - label.height()) / 2));
        }
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<M>, event: &Event) -> Status {
        if !for_me(cx) {
            return Status::Ignored;
        }
        let size = tree.size;
        let s: &mut CheckState = tree.state_mut();
        let (status, fired) = s.press.event(size, self.on_toggle.is_some(), cx, event);
        if fired && let Some(f) = self.on_toggle {
            cx.publish(f(!self.checked));
        }
        status
    }
}

/// A full-width row in a list: a title, and optionally a detail under it.
pub struct ListItem<M> {
    title: String,
    detail: Option<String>,
    detail_lines: usize,
    icon: Option<Icon>,
    on_press: Option<M>,
    /// A rule under it, to part it from the next in a list.
    rule: bool,
}

pub fn list_item<M: Clone + Send + 'static>(title: impl Into<String>) -> ListItem<M> {
    ListItem { title: title.into(), detail: None, detail_lines: 1, icon: None, on_press: None, rule: true }
}

impl<M: Clone + Send + 'static> ListItem<M> {
    /// On its own, not in a list: no rule under it.
    pub fn alone(mut self) -> Self {
        self.rule = false;
        self
    }

    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// How many lines the detail may wrap on to, if it doesn't fit on one: for something
    /// that has to be seen whole, like a fingerprint. It takes only the lines it needs.
    pub fn detail_lines(mut self, lines: usize) -> Self {
        self.detail_lines = lines.max(1);
        self
    }

    /// Shows this at the start of the row.
    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn on_press(mut self, msg: M) -> Self {
        self.on_press = Some(msg);
        self
    }

    /// Where the text starts.
    fn text_at(&self) -> i32 {
        theme::SPACE_M + self.icon.map_or(0, |_| ROW_ICON + theme::SPACE_M)
    }
}

/// The width an icon has in a row.
const ROW_ICON: i32 = 60;

#[derive(Default)]
struct ItemState {
    press: Press,
    texts: Option<(bool, TextLayout, Option<TextLayout>)>,
}

impl<M: Clone + Send + 'static> Widget<M> for ListItem<M> {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(ItemState::default())
    }

    fn focusable(&self) -> bool {
        self.on_press.is_some()
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let s: &mut ItemState = tree.state_mut();
        let pressed = s.press.shown;
        let (_, ink) = colours(pressed, false);
        let width = c.bounded_width().map(|w| (w - self.text_at() - theme::SPACE_M) as f32);
        let title = cx.fonts.layout(&[Span::new(&self.title, TextStyle { grey: ink, ..theme::body() })], width, Some(1));
        let quiet = if pressed { theme::LIGHT } else { theme::DARK };
        let detail = self.detail.as_ref().map(|d| cx.fonts.layout(&[Span::new(d, TextStyle { grey: quiet, ..theme::small() })], width, Some(self.detail_lines)));
        let h = title.height() + detail.as_ref().map_or(0, |d| d.height()) + 2 * theme::SPACE_S;
        let w = c.bounded_width().unwrap_or(title.width() + self.text_at() + theme::SPACE_M);
        s.texts = Some((pressed, title, detail));
        c.constrain(Size::new(w, h.max(theme::ROW)))
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let s: &ItemState = tree.state();
        let r = Rect::new(0, 0, tree.size.w, tree.size.h);
        let (fill, ink) = colours(s.press.shown, false);
        p.fill_rect(r, fill);
        if self.rule {
            p.fill_rect(Rect::new(0, r.h - theme::HAIRLINE, r.w, theme::HAIRLINE), theme::LIGHT);
        }
        if let Some(icon) = self.icon {
            icon.draw(cx.fonts, p, Point::new(theme::SPACE_M + ROW_ICON / 2, r.h / 2), ROW_SIZE, ink);
        }
        if cx.shows_focus(tree.id) {
            p.stroke_rect(r, theme::FOCUS, theme::INK);
            // A list item has a rule under it at rest, not a border.
            focus_inside(p, r, 0, fill, false);
        }
        if let Some((_, title, detail)) = &s.texts {
            let total = title.height() + detail.as_ref().map_or(0, |d| d.height());
            let y = (r.h - total) / 2;
            let x = self.text_at();
            cx.fonts.draw(p, title, Point::new(x, y));
            if let Some(d) = detail {
                cx.fonts.draw(p, d, Point::new(x, y + title.height()));
            }
        }
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<M>, event: &Event) -> Status {
        if !for_me(cx) {
            return Status::Ignored;
        }
        let size = tree.size;
        let s: &mut ItemState = tree.state_mut();
        let (status, fired) = s.press.event(size, self.on_press.is_some(), cx, event);
        if fired && let Some(msg) = &self.on_press {
            cx.publish(msg.clone());
        }
        status
    }
}

/// Text of several lines to type into, which wraps and scrolls to keep the cursor in
/// view. Its value belongs to the app, as in a [`TextInput`]. It takes up the height
/// it's told: to stay in view with the keyboard up, keep it short enough.
pub struct TextArea<M> {
    value: String,
    placeholder: String,
    height: i32,
    on_change: Option<fn(String) -> M>,
}

pub fn text_area<M: Clone + Send + 'static>(value: impl Into<String>) -> TextArea<M> {
    TextArea { value: value.into(), placeholder: String::new(), height: 400, on_change: None }
}

impl<M: Clone + Send + 'static> TextArea<M> {
    pub fn placeholder(mut self, p: impl Into<String>) -> Self {
        self.placeholder = p.into();
        self
    }

    pub fn height(mut self, height: i32) -> Self {
        self.height = height;
        self
    }

    pub fn on_change(mut self, f: fn(String) -> M) -> Self {
        self.on_change = Some(f);
        self
    }
}

#[derive(Default)]
struct AreaState {
    editor: Option<Editor>,
    placeholder: Option<TextLayout>,
    /// How far the text is shifted up so the cursor shows.
    scroll_y: i32,
    selecting: Selecting,
}

impl<M: Clone + Send + 'static> Widget<M> for TextArea<M> {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(AreaState::default())
    }

    fn focusable(&self) -> bool {
        true
    }

    fn purpose(&self) -> Option<Purpose> {
        Some(Purpose::Text)
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let size = c.constrain(Size::new(c.bounded_width().unwrap_or(600), self.height));
        let s: &mut AreaState = tree.state_mut();
        let editor = s.editor.get_or_insert_with(|| Editor::new(theme::body()));
        editor.set_width(Some((size.w - 2 * theme::SPACE_M) as f32));
        if editor.text() != self.value {
            editor.set_text(cx.fonts, &self.value);
        }
        editor.refresh(cx.fonts);
        if s.placeholder.is_none() && !self.placeholder.is_empty() {
            s.placeholder = Some(cx.fonts.layout(&[Span::new(&self.placeholder, TextStyle { grey: theme::MID, ..theme::body() })], None, Some(1)));
        }
        let (_, top, height) = editor.cursor_at();
        let inner = size.h - 2 * theme::SPACE_S;
        if top + height - s.scroll_y > inner {
            s.scroll_y = top + height - inner;
        } else if top < s.scroll_y {
            s.scroll_y = top;
        }
        size
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let s: &AreaState = tree.state();
        let r = Rect::new(0, 0, tree.size.w, tree.size.h);
        let focused = cx.has_focus(tree.id);
        p.fill_rounded(r, theme::RADIUS, theme::PAPER);
        p.stroke_rounded(r, theme::RADIUS, if focused { 2 * theme::HAIRLINE } else { theme::HAIRLINE }, theme::INK);
        // Focus moved by keys or buttons shows as other controls' does; with touch, a field shows
        // only its cursor.
        if cx.shows_focus(tree.id) {
            p.stroke_rounded(r, theme::RADIUS, theme::FOCUS, theme::INK);
            focus_inside(p, r, theme::RADIUS, theme::PAPER, true);
        }
        let Some(editor) = &s.editor else { return };
        let rects = editor.selection_rects();
        let mut clip = p.child(Rect::new(theme::SPACE_M, theme::SPACE_S, r.w - 2 * theme::SPACE_M, r.h - 2 * theme::SPACE_S));
        if editor.text().is_empty() {
            if let Some(ph) = &s.placeholder {
                cx.fonts.draw(&mut clip, ph, Point::new(0, 0));
            }
        } else {
            editor.draw(cx.fonts, &mut clip, Point::new(0, -s.scroll_y));
            paint_selection(&mut clip, &rects, Point::new(0, -s.scroll_y), true);
        }
        if focused && rects.is_empty() {
            let (x, y, height) = editor.cursor_at();
            clip.fill_rect(Rect::new(x, y - s.scroll_y, theme::BORDER, height.max(theme::BODY as i32)), theme::INK);
        }
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<M>, event: &Event) -> Status {
        if !for_me(cx) {
            return Status::Ignored;
        }
        let bounds = Rect::new(0, 0, tree.size.w, tree.size.h);
        let s: &mut AreaState = tree.state_mut();
        let scroll_y = s.scroll_y;
        let Some(editor) = s.editor.as_mut() else { return Status::Ignored };
        let before = editor.text().to_owned();
        let selected = editor.selection();
        let (height_before, line_before) = (editor.size().1, editor.cursor_at());
        let origin = Point::new(theme::SPACE_M, theme::SPACE_S - scroll_y);
        let rules = Rules { editable: true, ..Rules::default() };
        match s.selecting.event(editor, rules, origin, bounds, cx, event) {
            Did::Nothing | Did::Down => {}
            Did::Handled => {
                // The selection's moving end is kept in view, which may scroll the text. A
                // finger only resting there changes nothing.
                if editor.selection() != selected {
                    cx.invalidate();
                }
                return Status::Handled;
            }
            Did::Cut => editor.edit(cx.fonts, Edit::Backspace),
            Did::Pan(_) => return Status::Handled,
            Did::Tap(at) => {
                editor.edit(cx.fonts, Edit::To(Point::new(at.x - theme::SPACE_M, at.y - theme::SPACE_S + scroll_y)));
                s.selecting.tapped(editor, rules, origin, cx);
                cx.feedback(bounds);
                return Status::Handled;
            }
        }
        match event {
            Event::Paste(text) => editor.edit(cx.fonts, Edit::Insert(text.clone())),
            Event::Menu(_) => {}
            Event::Touch(Touch { at, phase: TouchPhase::Down, .. }) if bounds.contains(*at) => {
                cx.focus();
                return Status::Handled;
            }
            Event::Touch(_) | Event::Focus(_) => return Status::Handled,
            Event::Key(k) if k.state == KeyState::Pressed => {
                let word = k.modifiers.ctrl || k.modifiers.alt;
                if k.modifiers.ctrl
                    && let Key::Char(c) = k.key
                    && let Some(edit) = editing_keys(editor, c, false, cx)
                {
                    if let Some(edit) = edit {
                        editor.edit(cx.fonts, edit);
                    }
                    cx.invalidate();
                }
                match (k.key, k.text) {
                    (Key::Char(_), _) if k.modifiers.ctrl => {}
                    (Key::Enter, _) => editor.edit(cx.fonts, Edit::Insert("\n".to_owned())),
                    (Key::Escape, _) => {
                        cx.blur();
                        return Status::Handled;
                    }
                    (Key::Tab, _) => return Status::Ignored,
                    (Key::Backspace, _) => editor.edit(cx.fonts, Edit::Backspace),
                    (Key::Delete, _) => editor.edit(cx.fonts, Edit::Delete),
                    (key @ (Key::Left | Key::Right | Key::Up | Key::Down | Key::Home | Key::End), _) => {
                        editor.edit(cx.fonts, moving(key, word, k.modifiers.shift));
                        if k.modifiers.shift {
                            cx.selecting();
                        }
                    }
                    (_, Some(c)) if !k.modifiers.ctrl && !k.modifiers.meta => editor.edit(cx.fonts, Edit::Insert(c.to_string())),
                    _ => return Status::Ignored,
                }
            }
            _ => return Status::Ignored,
        }
        // A key usually changes one line, and a fast update of only that is much less
        // to look at. It changes more if the lines moved.
        editor.refresh(cx.fonts);
        let (height_after, line_after) = (editor.size().1, editor.cursor_at());
        if height_after == height_before && line_after.1 == line_before.1 {
            let top = theme::SPACE_S + line_after.1 - scroll_y;
            cx.feedback(Rect::new(0, top, bounds.w, line_after.2.max(theme::BODY as i32)).intersect(&bounds));
        } else {
            cx.feedback(bounds);
        }
        let after = editor.text().to_owned();
        if after != before && let Some(f) = self.on_change {
            cx.publish(f(after));
        }
        Status::Handled
    }
}

/// A line of text to type into. Its value belongs to the app: changes come
/// out through `on_change`, and the field shows the value passed in.
pub struct TextInput<M> {
    value: String,
    placeholder: String,
    on_change: Option<Arc<dyn Fn(String) -> M + Send + Sync>>,
    on_submit: Option<M>,
    /// Submitting leaves the field, and the keyboard goes.
    leaves: bool,
    /// Coming into it selects all of it.
    select_on_focus: bool,
    purpose: Purpose,
    secret: bool,
}

pub fn text_input<M: Clone + Send + 'static>(value: impl Into<String>) -> TextInput<M> {
    TextInput { value: value.into(), placeholder: String::new(), on_change: None, on_submit: None, leaves: false, select_on_focus: false, purpose: Purpose::Text, secret: false }
}

impl<M: Clone + Send + 'static> TextInput<M> {
    pub fn placeholder(mut self, p: impl Into<String>) -> Self {
        self.placeholder = p.into();
        self
    }

    /// The message to send when the text changes: a closure, so one of several fields can say
    /// which it is.
    pub fn on_change(mut self, f: impl Fn(String) -> M + Send + Sync + 'static) -> Self {
        self.on_change = Some(Arc::new(f));
        self
    }

    pub fn on_submit(mut self, msg: M) -> Self {
        self.on_submit = Some(msg);
        self
    }

    /// Submitting leaves the field too, and the keyboard goes: for a field whose
    /// submission shows something that needs the room.
    pub fn leave_on_submit(mut self) -> Self {
        self.leaves = true;
        self
    }

    /// Coming into the field selects all of it, so that typing replaces it, and it goes
    /// on showing its start: for an address, whose start says the most.
    pub fn select_all_on_focus(mut self) -> Self {
        self.select_on_focus = true;
        self
    }

    pub fn purpose(mut self, purpose: Purpose) -> Self {
        self.purpose = purpose;
        self
    }

    /// Shows dots instead of the text.
    pub fn secret(mut self, secret: bool) -> Self {
        self.secret = secret;
        self
    }
}

#[derive(Default)]
struct InputState {
    editor: Option<Editor>,
    /// For secret fields: dots, as many as characters.
    dots: Option<(usize, TextLayout)>,
    placeholder: Option<TextLayout>,
    /// How far the text is shifted left so the cursor shows.
    scroll_x: i32,
    /// Whether it scrolls to keep the cursor in view: not while it isn't being typed in, or
    /// once a finger has slid the text, until the cursor moves again.
    follow: bool,
    /// Where the text was when the finger sliding it came down.
    pan_from: i32,
    /// All of it was selected on coming in: the tap that came in leaves it so.
    selected_on_focus: bool,
    selecting: Selecting,
}

const BULLET: char = '•';

impl<M: Clone + Send + 'static> TextInput<M> {
    /// The cursor's x in the text, as drawn (dots for a secret field).
    fn cursor_x(&self, s: &InputState, fonts: &mut crate::text::Fonts) -> i32 {
        let editor = s.editor.as_ref().unwrap();
        if !self.secret {
            return editor.cursor_at().0;
        }
        let n = editor.text()[..editor.cursor()].chars().count();
        fonts.layout(&[Span::new(BULLET.to_string().repeat(n), theme::body())], None, None).width()
    }
}

impl<M: Clone + Send + 'static> Widget<M> for TextInput<M> {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(InputState::default())
    }

    fn focusable(&self) -> bool {
        true
    }

    fn purpose(&self) -> Option<Purpose> {
        Some(if self.secret && self.purpose == Purpose::Text { Purpose::Password } else { self.purpose })
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let s: &mut InputState = tree.state_mut();
        let editor = s.editor.get_or_insert_with(|| Editor::new(theme::body()));
        if editor.text() != self.value {
            editor.set_text(cx.fonts, &self.value);
        }
        editor.refresh(cx.fonts);
        let line = editor.size().1.max(cx.fonts.layout(&[Span::new("Ag", theme::body())], None, None).height());
        let chars = editor.text().chars().count();
        if self.secret && s.dots.as_ref().is_none_or(|(n, _)| *n != chars) {
            s.dots = Some((chars, cx.fonts.layout(&[Span::new(BULLET.to_string().repeat(chars), theme::body())], None, None)));
        }
        if s.placeholder.is_none() && !self.placeholder.is_empty() {
            s.placeholder = Some(cx.fonts.layout(&[Span::new(&self.placeholder, TextStyle { grey: theme::MID, ..theme::body() })], None, Some(1)));
        }
        let w = c.bounded_width().unwrap_or(600);
        let size = c.constrain(Size::new(w, (line + 2 * theme::SPACE_S).max(theme::TOUCH)));
        // Keep the cursor in view.
        let inner = size.w - 2 * theme::SPACE_M;
        let s: &InputState = tree.state();
        let x = self.cursor_x(s, cx.fonts);
        let s: &mut InputState = tree.state_mut();
        if !s.follow {
        } else if x - s.scroll_x > inner - theme::BORDER {
            s.scroll_x = x - inner + theme::BORDER;
        } else if x < s.scroll_x {
            s.scroll_x = x;
        }
        // No further than the text needs: text that's replaced by shorter text shows.
        let width = s.editor.as_ref().map_or(0, |e| e.size().0);
        s.scroll_x = s.scroll_x.min((width + theme::BORDER - inner).max(0));
        size
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let s: &InputState = tree.state();
        let r = Rect::new(0, 0, tree.size.w, tree.size.h);
        let focused = cx.has_focus(tree.id);
        p.fill_rounded(r, theme::RADIUS, theme::PAPER);
        p.stroke_rounded(r, theme::RADIUS, if focused { 2 * theme::HAIRLINE } else { theme::HAIRLINE }, theme::INK);
        // Focus moved by keys or buttons shows as other controls' does; with touch, a field shows
        // only its cursor.
        if cx.shows_focus(tree.id) {
            p.stroke_rounded(r, theme::RADIUS, theme::FOCUS, theme::INK);
            focus_inside(p, r, theme::RADIUS, theme::PAPER, true);
        }
        let Some(editor) = &s.editor else { return };
        let rects = editor.selection_rects();
        let mut clip = p.child(Rect::new(theme::SPACE_M, 0, r.w - 2 * theme::SPACE_M, r.h));
        let (_, h) = editor.size();
        let line_h = if h > 0 { h } else { s.placeholder.as_ref().map_or(0, |l| l.height()) };
        let y = (r.h - line_h) / 2;
        if editor.text().is_empty() {
            if let Some(ph) = &s.placeholder {
                cx.fonts.draw(&mut clip, ph, Point::new(0, y));
            }
        } else if self.secret {
            if let Some((_, dots)) = &s.dots {
                cx.fonts.draw(&mut clip, dots, Point::new(-s.scroll_x, y));
            }
        } else {
            editor.draw(cx.fonts, &mut clip, Point::new(-s.scroll_x, y));
            paint_selection(&mut clip, &rects, Point::new(-s.scroll_x, y), true);
        }
        if focused && rects.is_empty() {
            let x = if self.secret {
                let n = editor.text()[..editor.cursor()].chars().count();
                cx.fonts.layout(&[Span::new(BULLET.to_string().repeat(n), theme::body())], None, None).width()
            } else {
                editor.cursor_at().0
            };
            clip.fill_rect(Rect::new(x - s.scroll_x, y, theme::BORDER, line_h.max(theme::BODY as i32)), theme::INK);
        }
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<M>, event: &Event) -> Status {
        if !for_me(cx) {
            return Status::Ignored;
        }
        let bounds = Rect::new(0, 0, tree.size.w, tree.size.h);
        let s: &mut InputState = tree.state_mut();
        let Some(editor) = s.editor.as_mut() else { return Status::Ignored };
        let before = editor.text().to_owned();
        let selected = editor.selection();
        let line_h = editor.size().1;
        let origin = Point::new(theme::SPACE_M - s.scroll_x, (bounds.h - line_h) / 2);
        let rules = Rules { editable: true, no_copying: self.secret, whole: false };
        match s.selecting.event(editor, rules, origin, bounds, cx, event) {
            Did::Nothing => {}
            Did::Down => s.pan_from = s.scroll_x,
            Did::Handled => {
                // A handle dragged or a word chosen: the cursor's to be seen, which may
                // slide the text. A finger only resting there changes nothing.
                if editor.selection() != selected {
                    s.follow = true;
                    cx.invalidate();
                }
                return Status::Handled;
            }
            Did::Cut => editor.edit(cx.fonts, Edit::Backspace),
            Did::Tap(_) if std::mem::take(&mut s.selected_on_focus) => return Status::Handled,
            Did::Tap(at) => {
                let x = at.x - theme::SPACE_M + s.scroll_x;
                if self.secret {
                    // Each dot is as wide as the next.
                    let n = editor.text().chars().count();
                    let one = cx.fonts.layout(&[Span::new(BULLET.to_string(), theme::body())], None, None).width().max(1);
                    let k = ((x + one / 2) / one).clamp(0, n as i32);
                    editor.edit(cx.fonts, Edit::Home);
                    for _ in 0..k {
                        editor.edit(cx.fonts, Edit::Right);
                    }
                } else {
                    editor.edit(cx.fonts, Edit::To(Point::new(x, at.y)));
                }
                s.follow = true;
                s.selecting.tapped(editor, rules, origin, cx);
                cx.feedback(bounds);
                return Status::Handled;
            }
            Did::Pan(dx) => {
                let most = (editor.size().0 + theme::BORDER - (bounds.w - 2 * theme::SPACE_M)).max(0);
                s.scroll_x = (s.pan_from - dx).clamp(0, most);
                s.follow = false;
                cx.feedback(bounds);
                return Status::Handled;
            }
        }
        match event {
            Event::Paste(text) => {
                let line: String = text.chars().filter(|c| !c.is_control()).collect();
                editor.edit(cx.fonts, Edit::Insert(line));
            }
            Event::Menu(_) => {}
            Event::Touch(Touch { at, phase: TouchPhase::Down, .. }) if bounds.contains(*at) => {
                cx.focus();
                return Status::Handled;
            }
            Event::Touch(_) => return Status::Handled,
            Event::Focus(true) => {
                // Selected all, it goes on showing its start, as before.
                if self.select_on_focus && !self.secret {
                    editor.select_all(cx.fonts);
                    cx.selecting();
                    s.follow = false;
                    s.selected_on_focus = true;
                    cx.feedback(bounds);
                }
                return Status::Handled;
            }
            Event::Focus(false) => {
                // Not being typed in, it shows its start.
                s.follow = false;
                s.selected_on_focus = false;
                s.scroll_x = 0;
                cx.feedback(bounds);
                return Status::Handled;
            }
            Event::Key(k) if k.state == KeyState::Pressed => {
                let word = k.modifiers.ctrl || k.modifiers.alt;
                if k.modifiers.ctrl
                    && let Key::Char(c) = k.key
                    && let Some(edit) = editing_keys(editor, c, self.secret, cx)
                {
                    if let Some(edit) = edit {
                        editor.edit(cx.fonts, edit);
                    }
                    cx.invalidate();
                }
                match (k.key, k.text) {
                    (Key::Char(_), _) if k.modifiers.ctrl => {}
                    (Key::Enter, _) => {
                        if let Some(msg) = &self.on_submit {
                            cx.publish(msg.clone());
                            if self.leaves {
                                cx.blur();
                            }
                        }
                        return Status::Handled;
                    }
                    (Key::Escape, _) => {
                        cx.blur();
                        return Status::Handled;
                    }
                    (Key::Tab, _) => return Status::Ignored,
                    (Key::Backspace, _) => editor.edit(cx.fonts, Edit::Backspace),
                    (Key::Delete, _) => editor.edit(cx.fonts, Edit::Delete),
                    (key @ (Key::Left | Key::Right | Key::Home | Key::End), _) => {
                        editor.edit(cx.fonts, moving(key, word, k.modifiers.shift));
                        if k.modifiers.shift {
                            cx.selecting();
                        }
                    }
                    (_, Some(c)) if !k.modifiers.ctrl && !k.modifiers.meta => editor.edit(cx.fonts, Edit::Insert(c.to_string())),
                    _ => return Status::Ignored,
                }
            }
            _ => return Status::Ignored,
        }
        // Typed or pasted, or the cursor moved by a key: it's to be seen.
        s.follow = true;
        cx.feedback(bounds);
        let after = editor.text().to_owned();
        if after != before && let Some(f) = &self.on_change {
            cx.publish(f(after));
        }
        Status::Handled
    }
}

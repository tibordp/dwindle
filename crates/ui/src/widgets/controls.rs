//! The standard widgets: text, button, checkbox, list item, text field.

use std::any::Any;
use std::time::Duration;

use super::icon::{Icon, ROW_SIZE};
use crate::geom::{Point, Rect};
use crate::input::{Key, KeyState, Purpose, Touch, TouchPhase};
use crate::surface::{Grey, Painter};
use crate::text::{Edit, Editor, Span, TextLayout, TextStyle};
use crate::theme;
use crate::widget::{Constraints, Event, EventCx, LayoutCx, PaintCx, Size, Status, Tree, Widget, for_me};

/// How long a press inside a scroll container waits before it shows, in
/// case the touch becomes a scroll.
pub const PRESS_DELAY: Duration = Duration::from_millis(100);
/// How long a quick tap shows pressed.
const TAP_SHOWN: Duration = Duration::from_millis(150);

/// Rich text, wrapped to the width it gets.
pub struct Text {
    spans: Vec<Span>,
    max_lines: Option<usize>,
}

pub fn text(s: impl Into<String>) -> Text {
    Text { spans: vec![Span::new(s, theme::body())], max_lines: None }
}

pub fn rich(spans: impl IntoIterator<Item = Span>) -> Text {
    Text { spans: spans.into_iter().collect(), max_lines: None }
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
}

#[derive(Default)]
struct TextState {
    cached: Option<(Vec<Span>, Option<i32>, TextLayout)>,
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
        }
        let l = &s.cached.as_ref().unwrap().2;
        c.constrain(Size::new(l.width(), l.height()))
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let s: &TextState = tree.state();
        if let Some((_, _, l)) = &s.cached {
            cx.fonts.draw(p, l, Point::default());
        }
    }
}

/// The end of a list of lines, as many whole ones as fit in the height it
/// gets, the last at the bottom: for a log.
pub struct Tail {
    lines: Vec<String>,
    style: TextStyle,
}

pub fn tail(lines: impl IntoIterator<Item = String>, style: TextStyle) -> Tail {
    Tail { lines: lines.into_iter().collect(), style }
}

#[derive(Default)]
struct TailState {
    shown: Vec<TextLayout>,
    line: i32,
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
        let shown = self.lines[first..].iter().map(|l| cx.fonts.layout(&[Span::new(l, self.style)], Some(size.w as f32), Some(1))).collect();
        *tree.state_mut::<TailState>() = TailState { shown, line };
        size
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let s: &TailState = tree.state();
        for (i, l) in s.shown.iter().enumerate() {
            cx.fonts.draw(p, l, Point::new(0, i as i32 * s.line));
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

pub struct Button<M> {
    label: String,
    on_press: Option<M>,
    primary: bool,
    small: bool,
    enabled: bool,
}

pub fn button<M: Clone + Send + 'static>(label: impl Into<String>) -> Button<M> {
    Button { label: label.into(), on_press: None, primary: false, small: false, enabled: true }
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
        let size = Size::new(label.width() + 2 * margin, (label.height() + 2 * theme::SPACE_S).max(theme::TOUCH));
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
    icon: Option<Icon>,
    on_press: Option<M>,
}

pub fn list_item<M: Clone + Send + 'static>(title: impl Into<String>) -> ListItem<M> {
    ListItem { title: title.into(), detail: None, icon: None, on_press: None }
}

impl<M: Clone + Send + 'static> ListItem<M> {
    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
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
        let detail = self.detail.as_ref().map(|d| cx.fonts.layout(&[Span::new(d, TextStyle { grey: quiet, ..theme::small() })], width, Some(1)));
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
        p.fill_rect(Rect::new(0, r.h - theme::HAIRLINE, r.w, theme::HAIRLINE), theme::LIGHT);
        if let Some(icon) = self.icon {
            icon.draw(cx.fonts, p, Point::new(theme::SPACE_M + ROW_ICON / 2, r.h / 2), ROW_SIZE, ink);
        }
        if cx.shows_focus(tree.id) {
            p.stroke_rect(r, theme::FOCUS, theme::INK);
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

/// A line of text to type into. Its value belongs to the app: changes come
/// out through `on_change`, and the value passed in is what shows.
pub struct TextInput<M> {
    value: String,
    placeholder: String,
    on_change: Option<fn(String) -> M>,
    on_submit: Option<M>,
    purpose: Purpose,
    secret: bool,
}

pub fn text_input<M: Clone + Send + 'static>(value: impl Into<String>) -> TextInput<M> {
    TextInput { value: value.into(), placeholder: String::new(), on_change: None, on_submit: None, purpose: Purpose::Text, secret: false }
}

impl<M: Clone + Send + 'static> TextInput<M> {
    pub fn placeholder(mut self, p: impl Into<String>) -> Self {
        self.placeholder = p.into();
        self
    }

    pub fn on_change(mut self, f: fn(String) -> M) -> Self {
        self.on_change = Some(f);
        self
    }

    pub fn on_submit(mut self, msg: M) -> Self {
        self.on_submit = Some(msg);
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
        if x - s.scroll_x > inner - theme::BORDER {
            s.scroll_x = x - inner + theme::BORDER;
        } else if x < s.scroll_x {
            s.scroll_x = x;
        }
        size
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let s: &InputState = tree.state();
        let r = Rect::new(0, 0, tree.size.w, tree.size.h);
        let focused = cx.has_focus(tree.id);
        p.fill_rounded(r, theme::RADIUS, theme::PAPER);
        p.stroke_rounded(r, theme::RADIUS, if focused { 2 * theme::HAIRLINE } else { theme::HAIRLINE }, theme::INK);
        let Some(editor) = &s.editor else { return };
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
        }
        if focused {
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
        match event {
            Event::Touch(Touch { finger, at, phase: TouchPhase::Down }) if bounds.contains(*at) => {
                cx.capture(*finger);
                cx.focus();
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
                cx.feedback(bounds);
                return Status::Handled;
            }
            Event::Touch(_) => return Status::Handled,
            Event::Focus(_) => return Status::Handled,
            Event::Key(k) if k.state == KeyState::Pressed => {
                let word = k.modifiers.ctrl || k.modifiers.alt;
                match (k.key, k.text) {
                    (Key::Enter, _) => {
                        if let Some(msg) = &self.on_submit {
                            cx.publish(msg.clone());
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
                    (Key::Left, _) => editor.edit(cx.fonts, if word { Edit::WordLeft } else { Edit::Left }),
                    (Key::Right, _) => editor.edit(cx.fonts, if word { Edit::WordRight } else { Edit::Right }),
                    (Key::Home, _) => editor.edit(cx.fonts, Edit::Home),
                    (Key::End, _) => editor.edit(cx.fonts, Edit::End),
                    (_, Some(c)) if !k.modifiers.ctrl && !k.modifiers.meta => editor.edit(cx.fonts, Edit::Insert(c.to_string())),
                    _ => return Status::Ignored,
                }
            }
            _ => return Status::Ignored,
        }
        cx.feedback(bounds);
        let after = editor.text().to_owned();
        if after != before && let Some(f) = self.on_change {
            cx.publish(f(after));
        }
        Status::Handled
    }
}

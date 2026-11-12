//! Selecting text, shared by everything that shows some: a long press selects a word
//! and offers a menu, handles adjust it, and it shows inverted, as a grey highlight
//! wouldn't survive the fast updates it's dragged with.

use std::time::Duration;

use crate::geom::{Point, Rect};
use crate::input::{Touch, TouchPhase};
use crate::surface::Painter;
use crate::text::{Edit, Editor, Fonts, TextLayout, TextSelection};
use crate::theme;
use crate::widget::{Event, EventCx, MenuKind};
use crate::widgets::layout::SLOP;

pub(super) const LONG_PRESS: Duration = Duration::from_millis(500);
/// How near a handle a finger has to come down to grab it.
const HANDLE_REACH: i32 = 56;
const HANDLE_DOT: i32 = 13;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    Cut,
    Copy,
    Paste,
    All,
}

impl Item {
    fn label(self) -> &'static str {
        match self {
            Item::Cut => "Cut",
            Item::Copy => "Copy",
            Item::Paste => "Paste",
            Item::All => "All",
        }
    }
}

/// Which end of a selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum End {
    Start,
    End,
}

/// The text a selection is in: an editor's text, or a layout that's only read.
pub(super) trait Source {
    fn word_at(&mut self, fonts: &mut Fonts, at: Point);
    fn all(&mut self, fonts: &mut Fonts);
    /// Makes `end` the one that moves.
    fn grab(&mut self, fonts: &mut Fonts, end: End);
    fn extend_to(&mut self, fonts: &mut Fonts, at: Point);
    fn clear(&mut self, fonts: &mut Fonts);
    /// A tap: the selection goes, and a cursor goes there.
    fn place(&mut self, fonts: &mut Fonts, at: Point);
    /// The caret a menu opens over when nothing's selected and `at` was touched.
    fn caret(&self, at: Point) -> Rect;
    fn rects(&self) -> Vec<Rect>;
    fn selected(&self) -> Option<String>;
}

impl Source for Editor {
    fn word_at(&mut self, fonts: &mut Fonts, at: Point) {
        self.select_word_at(fonts, at);
    }

    fn all(&mut self, fonts: &mut Fonts) {
        self.select_all(fonts);
    }

    fn grab(&mut self, fonts: &mut Fonts, end: End) {
        self.grab_end(fonts, end == End::Start);
    }

    fn extend_to(&mut self, fonts: &mut Fonts, at: Point) {
        Editor::extend_to(self, fonts, at);
    }

    fn clear(&mut self, fonts: &mut Fonts) {
        self.collapse(fonts);
    }

    fn place(&mut self, fonts: &mut Fonts, at: Point) {
        self.edit(fonts, Edit::To(at));
    }

    fn caret(&self, at: Point) -> Rect {
        let (_, y, height) = self.cursor_at();
        Rect::new(at.x, y, 0, height)
    }

    fn rects(&self) -> Vec<Rect> {
        self.selection_rects()
    }

    fn selected(&self) -> Option<String> {
        self.selected_text()
    }
}

/// A selection in text that's only shown.
pub(super) struct Shown<'a> {
    pub layout: &'a TextLayout,
    pub text: &'a str,
    pub selection: &'a mut Option<TextSelection>,
}

impl Source for Shown<'_> {
    fn word_at(&mut self, _: &mut Fonts, at: Point) {
        *self.selection = Some(TextSelection::word_at(self.layout, at));
    }

    fn all(&mut self, _: &mut Fonts) {
        *self.selection = Some(TextSelection::all(self.layout, self.text));
    }

    fn grab(&mut self, _: &mut Fonts, end: End) {
        if let Some(s) = self.selection {
            *s = s.with_focus_at_start(end == End::Start);
        }
    }

    fn extend_to(&mut self, _: &mut Fonts, at: Point) {
        if let Some(s) = self.selection {
            *s = s.extend_to(self.layout, at);
        }
    }

    fn clear(&mut self, _: &mut Fonts) {
        *self.selection = None;
    }

    fn place(&mut self, fonts: &mut Fonts, _: Point) {
        self.clear(fonts);
    }

    fn caret(&self, at: Point) -> Rect {
        Rect::new(at.x, at.y, 0, 0)
    }

    fn rects(&self) -> Vec<Rect> {
        self.selection.as_ref().map_or(Vec::new(), |s| s.rects(self.layout))
    }

    fn selected(&self) -> Option<String> {
        let range = self.selection.as_ref()?.range();
        (!range.is_empty()).then(|| self.text.get(range).unwrap_or_default().to_owned())
    }
}

/// How a widget's text can be selected.
#[derive(Clone, Copy, Default)]
pub(super) struct Rules {
    /// It can be typed into, so there's Cut and Paste, and a long press on nothing
    /// still offers a menu.
    pub editable: bool,
    /// Its text may not leave, and can't be selected: a secret field.
    pub no_copying: bool,
    /// It's one thing: a long press takes all of it, with no handles.
    pub whole: bool,
}

/// The outcome of an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Did {
    /// Nothing to do with selecting.
    Nothing,
    Handled,
    /// A finger came down, not on a handle: an editor puts its cursor there.
    Down,
    /// The selection was copied, and has to go now.
    Cut,
    /// A finger that came down off the handles has moved this far across: a field slides
    /// its text, to show the text past its edges.
    Pan(i32),
    /// A tap, where it came down, off the handles and not long: an editor puts its cursor
    /// there, then calls [`Selecting::tapped`].
    Tap(Point),
}

/// The gesture under way, and the items the menu last offered.
#[derive(Default)]
pub(super) struct Selecting {
    finger: Option<u32>,
    start: Point,
    down_at: Duration,
    armed: bool,
    /// The finger came down on a handle, and if it moves, the handle goes with it.
    on_handle: bool,
    dragging: bool,
    /// Sliding a field's text.
    panning: bool,
    /// The menu was open when the finger came down, so it follows the finger's gesture.
    reoffer: bool,
    items: Vec<Item>,
}

fn bounding(rects: &[Rect]) -> Option<Rect> {
    rects.iter().copied().reduce(|a, b| a.union(&b))
}

/// Where a handle stands, in the text's coordinates: the stem's top and height.
fn handle_at(rects: &[Rect], end: End) -> Option<Rect> {
    match end {
        End::Start => rects.first().map(|r| Rect::new(r.x, r.y, 0, r.h)),
        End::End => rects.last().map(|r| Rect::new(r.right(), r.y, 0, r.h)),
    }
}

impl Selecting {
    fn offer<M>(&mut self, source: &impl Source, rules: Rules, origin: Point, caret: Point, cx: &mut EventCx<M>) {
        let selected = source.selected().is_some();
        self.items = match (selected, rules.editable) {
            (_, true) if rules.no_copying => vec![Item::Paste],
            (true, true) => vec![Item::Cut, Item::Copy, Item::Paste, Item::All],
            (true, false) if rules.whole => vec![Item::Copy],
            (true, false) => vec![Item::Copy, Item::All],
            (false, true) => vec![Item::Paste, Item::All],
            (false, false) => {
                cx.close_menu();
                return;
            }
        };
        let rects = source.rects();
        let anchor = bounding(&rects).unwrap_or(source.caret(caret)).offset(origin.x, origin.y);
        cx.open_menu(anchor, self.items.iter().map(|i| i.label().to_owned()).collect(), MenuKind::Strip);
    }

    /// After an editor's put its cursor where [`Did::Tap`] says: the menu that was open goes
    /// there too.
    pub(super) fn tapped<M>(&mut self, source: &impl Source, rules: Rules, origin: Point, cx: &mut EventCx<M>) {
        if std::mem::take(&mut self.reoffer) {
            let at = Point::new(self.start.x - origin.x, self.start.y - origin.y);
            self.offer(source, rules, origin, at, cx);
        }
    }

    /// Handles the events to do with selecting. `origin` is where the text's top left is in
    /// the widget, and `bounds` the widget.
    pub(super) fn event<M>(&mut self, source: &mut impl Source, rules: Rules, origin: Point, bounds: Rect, cx: &mut EventCx<M>, event: &Event) -> Did {
        let local = |p: Point| Point::new(p.x - origin.x, p.y - origin.y);
        match *event {
            Event::Touch(Touch { finger, at, phase: TouchPhase::Down }) if bounds.contains(at) => {
                cx.capture(finger);
                self.finger = Some(finger);
                self.start = at;
                self.down_at = cx.now();
                self.armed = true;
                self.on_handle = false;
                self.dragging = false;
                self.reoffer = !rules.whole && cx.has_menu();
                cx.timer(LONG_PRESS);
                let rects = source.rects();
                if !rects.is_empty() && !rules.whole {
                    let near = |end| {
                        handle_at(&rects, end).is_some_and(|h| {
                            let mouth = local(at);
                            (mouth.x - h.x).abs() < HANDLE_REACH && mouth.y > h.y - HANDLE_REACH && mouth.y < h.bottom() + HANDLE_REACH
                        })
                    };
                    let end = [End::End, End::Start].into_iter().find(|&e| near(e));
                    if let Some(end) = end {
                        source.grab(cx.fonts(), end);
                        self.on_handle = true;
                        return Did::Handled;
                    }
                    source.clear(cx.fonts());
                    cx.feedback(bounds);
                }
                if rules.editable { Did::Down } else { Did::Handled }
            }
            Event::Touch(Touch { finger, at, phase: TouchPhase::Move }) if self.finger == Some(finger) => {
                if !self.dragging && (at.x - self.start.x).abs() <= SLOP && (at.y - self.start.y).abs() <= SLOP {
                    return Did::Handled;
                }
                self.armed = false;
                if self.on_handle && !self.dragging {
                    self.dragging = true;
                    self.reoffer = false;
                    cx.close_menu();
                }
                if self.dragging {
                    source.extend_to(cx.fonts(), local(at));
                    cx.feedback(bounds);
                    return Did::Handled;
                }
                if rules.editable && !self.on_handle {
                    self.panning = true;
                    return Did::Pan(at.x - self.start.x);
                }
                Did::Handled
            }
            Event::Touch(Touch { finger, at, phase: TouchPhase::Up }) if self.finger == Some(finger) => {
                self.finger = None;
                let tap = std::mem::take(&mut self.armed) && !self.on_handle;
                if std::mem::take(&mut self.panning) {
                    return Did::Pan(at.x - self.start.x);
                }
                // The cursor goes where a tap was only once it's sure to be one: a finger
                // that slides the text, even one that can't, leaves it where it is.
                if tap && rules.editable {
                    return Did::Tap(self.start);
                }
                let on_handle = std::mem::take(&mut self.on_handle);
                let dragged = std::mem::take(&mut self.dragging);
                if on_handle && !dragged {
                    source.place(cx.fonts(), local(self.start));
                    cx.feedback(bounds);
                }
                if std::mem::take(&mut self.reoffer) || dragged {
                    self.offer(source, rules, origin, local(self.start), cx);
                }
                Did::Handled
            }
            Event::Cancel(finger) if self.finger == Some(finger) => {
                self.finger = None;
                self.armed = false;
                self.on_handle = false;
                self.dragging = false;
                self.reoffer = false;
                self.panning = false;
                cx.close_menu();
                Did::Handled
            }
            Event::Timer => {
                if !self.armed || self.finger.is_none() || cx.now().saturating_sub(self.down_at) < LONG_PRESS {
                    return Did::Nothing;
                }
                self.armed = false;
                self.on_handle = false;
                self.reoffer = false;
                if !rules.no_copying {
                    if rules.whole {
                        source.all(cx.fonts());
                    } else {
                        source.word_at(cx.fonts(), local(self.start));
                    }
                    cx.selecting();
                    cx.feedback(bounds);
                }
                self.offer(source, rules, origin, local(self.start), cx);
                Did::Handled
            }
            Event::Menu(i) => {
                match self.items.get(i) {
                    Some(Item::Copy) => {
                        if let Some(text) = source.selected() {
                            cx.copy(text);
                        }
                        source.clear(cx.fonts());
                        cx.feedback(bounds);
                    }
                    Some(Item::Cut) => {
                        if let Some(text) = source.selected() {
                            cx.copy(text);
                            return Did::Cut;
                        }
                    }
                    Some(Item::Paste) => cx.paste(),
                    Some(Item::All) => {
                        source.all(cx.fonts());
                        cx.selecting();
                        cx.feedback(bounds);
                        self.offer(source, rules, origin, local(self.start), cx);
                    }
                    None => {}
                }
                Did::Handled
            }
            Event::Deselect => {
                source.clear(cx.fonts());
                cx.feedback(bounds);
                Did::Handled
            }
            _ => Did::Nothing,
        }
    }
}

/// Shows a selection over text already painted: inverted, with its handles unless
/// it's all or nothing.
pub(super) fn paint_selection(p: &mut Painter, rects: &[Rect], origin: Point, handles: bool) {
    for r in rects {
        p.invert_rect(r.offset(origin.x, origin.y));
    }
    if !handles {
        return;
    }
    for (end, above) in [(End::Start, true), (End::End, false)] {
        let Some(h) = handle_at(rects, end) else { continue };
        let h = h.offset(origin.x, origin.y);
        p.fill_rect(Rect::new(h.x - theme::BORDER / 2, h.y, theme::BORDER, h.h), theme::INK);
        let y = if above { h.y - HANDLE_DOT } else { h.bottom() - HANDLE_DOT };
        p.fill_rounded(Rect::new(h.x - HANDLE_DOT, y, 2 * HANDLE_DOT, 2 * HANDLE_DOT), HANDLE_DOT, theme::INK);
    }
}

/// Applies the keys that work on a selection: returns the edit to make, if the
/// key was one of them.
pub(super) fn editing_keys<M>(editor: &mut Editor, c: char, secret: bool, cx: &mut EventCx<M>) -> Option<Option<Edit>> {
    match c.to_ascii_lowercase() {
        'a' if !secret => {
            editor.select_all(cx.fonts());
            cx.selecting();
            Some(None)
        }
        'c' if !secret => {
            if let Some(text) = editor.selected_text() {
                cx.copy(text);
            }
            Some(None)
        }
        'x' if !secret => {
            if let Some(text) = editor.selected_text() {
                cx.copy(text);
                Some(Some(Edit::Backspace))
            } else {
                Some(None)
            }
        }
        'v' => {
            cx.paste();
            Some(None)
        }
        _ => None,
    }
}

//! Runs a component tree as an app: feeds it touches, keys and timers,
//! polls its tasks, keeps focus, and turns its frames into damage for the
//! compositor.
//!
//! Every frame is painted whole and compared with the last, tile by tile:
//! the changed pixels are the damage, so it is exactly as small as the change,
//! whatever caused it. Changes inside areas that widgets marked as
//! feedback or motion go out as such; everything else is content.
//!
//! When something covers the bottom of the screen (the on-screen
//! keyboard), the app is told how much (its insets). A focused widget that
//! would be under it is scrolled into view, or else the whole app shifts
//! up: a translation of the frame and of the touches, not a relayout.

use std::task::{Context, Waker};
use std::time::Duration;

use crate::compositor::Kind;
use crate::geom::{Point, Rect, Scale};
use crate::input::{Finger, Key, KeyEvent, KeyState, Purpose, Touch, TouchPhase};
use crate::surface::Surface;
use crate::text::Fonts;
use crate::theme;
use crate::widget::{Constraints, Element, Event, EventCx, LayoutCx, NodeId, PaintCx, PollCx, Shell, Size, Status, Tree, Phase, ClipboardOp};
use crate::widgets::reveal;

/// The squares frames are compared in.
const TILE: i32 = 16;

// An app runs as a tokio task, which may move between threads.
const _: () = {
    const fn send<T: Send>() {}
    send::<Ui>();
};

/// Runs a tree whose root publishes `O`: nothing for an app, the keys
/// typed for the keyboard. Its messages come out of [`Self::output`].
pub struct Ui<O: 'static = ()> {
    root: Element<O>,
    output: Vec<O>,
    tree: Tree,
    fonts: Fonts,
    size: Size,
    captures: Vec<(Finger, NodeId)>,
    focus: Option<NodeId>,
    focus_visible: bool,
    /// The focused field is being typed into, and wants a keyboard: the field was tapped,
    /// reached with Tab, or given Enter. A field the arrows moved focus to waits for Enter, so
    /// that passing over the field doesn't bring up the keyboard.
    typing: bool,
    /// Had focus when a dialog opened over it, and gets it back.
    behind: Option<NodeId>,
    /// Where the open dialog is on screen, as last rendered.
    dialog: Option<Rect>,
    /// Which page shows, as last rendered.
    page: Option<u64>,
    /// The context menu that's open.
    menu: Option<menu::OpenMenu>,
    /// Enter held on a widget inside a context menu: the context menu, when Enter went down,
    /// and whether Enter was held long enough for the context menu to be told.
    enter_held: Option<(NodeId, Duration, bool)>,
    /// The widget with a selection.
    selecting: Option<NodeId>,
    /// For whoever holds the clipboard.
    clipboard: Vec<ClipboardOp>,
    /// The time of the last event or tick.
    now: Duration,
    reveal: bool,
    timers: Vec<(NodeId, Duration)>,
    hints: Vec<(Rect, Kind)>,
    /// How much of the bottom of the screen is covered.
    covered: i32,
    /// How far the app is shifted up, so the focused widget shows.
    shift: i32,
    dirty: bool,
    /// Something changed beyond the marked areas: paint the whole frame.
    whole: bool,
    /// The last frame handed out.
    shown: Surface,
    /// The one before, painted over for the next.
    spare: Surface,
    /// From the size laid out at to the frames' pixels.
    scale: Scale,
    waker: Waker,
}

mod menu;
pub(crate) mod navigate;

use navigate::Direction;

impl<O: 'static> Ui<O> {
    /// `root` is usually `component(app)`.
    pub fn new(root: Element<O>, width: i32, height: i32) -> Ui<O> {
        let tree = Tree::new(&root);
        Ui {
            root,
            output: Vec::new(),
            tree,
            fonts: Fonts::new(),
            size: Size::new(width, height),
            captures: Vec::new(),
            focus: None,
            focus_visible: false,
            typing: false,
            behind: None,
            dialog: None,
            menu: None,
            enter_held: None,
            selecting: None,
            clipboard: Vec::new(),
            page: None,
            now: Duration::ZERO,
            reveal: false,
            timers: Vec::new(),
            hints: Vec::new(),
            covered: 0,
            shift: 0,
            dirty: true,
            whole: true,
            // Nothing shown yet: the first frame is all damage.
            shown: Surface::new(width, height, 0x01),
            spare: Surface::new(width, height, theme::PAPER),
            scale: Scale::ONE,
            waker: Waker::noop().clone(),
        }
    }

    /// Frames in pixels `scale` from the size laid out at, which stays as it was: for a panel
    /// that isn't 1072 pixels wide. Damage is in the frames' pixels; everything else, touch
    /// included, is as laid out.
    /// The frames are `width` by `height`, which is about the size laid out at, scaled.
    pub fn set_scale(&mut self, scale: Scale, width: i32, height: i32) {
        self.scale = scale;
        self.shown = Surface::new(width, height, 0x01);
        self.spare = Surface::new(width, height, theme::PAPER);
        self.dirty = true;
        self.whole = true;
    }

    /// The frame, in its pixels.
    fn frame_bounds(&self) -> Rect {
        self.shown.bounds()
    }

    /// A rectangle laid out, in the frame's pixels, with a pixel more each way for edges that
    /// fall between them.
    fn in_frame(&self, r: Rect) -> Rect {
        let pad = if self.scale.is_one() { 0 } else { 1 };
        let d = self.scale.rect(r);
        Rect::new(d.x - pad, d.y - pad, d.w + 2 * pad, d.h + 2 * pad)
    }

    /// A new root: its props changed. State is kept where the tree still
    /// matches, as in any render.
    pub fn set_root(&mut self, root: Element<O>) {
        self.tree.diff(&root);
        self.root = root;
        self.dirty = true;
        self.whole = true;
    }

    /// The messages the root published since the last call.
    pub fn output(&mut self) -> Vec<O> {
        std::mem::take(&mut self.output)
    }

    /// The bottom `covered` pixels of the screen are hidden: the focused
    /// widget is brought into view above them.
    pub fn set_insets(&mut self, covered: i32) {
        if covered == self.covered {
            return;
        }
        self.covered = covered;
        if covered == 0 {
            self.shift = 0;
        }
        self.reveal = true;
        self.dirty = true;
        self.whole = true;
    }

    /// Tells the tree its [`Phase`] has changed.
    pub fn phase(&mut self, phase: Phase, now: Duration) {
        self.now = now;
        if phase == Phase::Hidden {
            self.hide_focus_ring();
        }
        let mut changed = false;
        let mut task = Context::from_waker(&self.waker);
        let mut cx = PollCx { task: &mut task, out: &mut self.output, changed: &mut changed };
        self.root.widget().phase(&mut self.tree, &mut cx, phase);
        if changed {
            self.dirty = true;
            self.whole = true;
        }
        self.poll();
    }

    /// The focus ring shows from keyboard use until the screen's touched again, or the tree goes
    /// out of sight, as CSS's `:focus-visible` has it: the focused widget keeps focus.
    fn hide_focus_ring(&mut self) {
        if std::mem::take(&mut self.focus_visible) {
            self.dirty = true;
            self.whole = true;
        }
    }

    /// Drops focus, as tapping empty space does.
    pub fn blur(&mut self, now: Duration) {
        self.set_focus(None, false, now);
    }

    /// Woken when a task can make progress; then call [`Self::tick`].
    pub fn set_waker(&mut self, waker: Waker) {
        self.waker = waker;
    }

    /// The focused widget's purpose, for a keyboard, if it takes text and is being typed into.
    pub fn purpose(&self) -> Option<Purpose> {
        self.focused_purpose().filter(|_| self.typing)
    }

    /// The focused widget's purpose, if it takes text, whether or not it's being typed into.
    fn focused_purpose(&self) -> Option<Purpose> {
        self.focus.and_then(|f| self.tree.find(f)).and_then(|t| t.purpose)
    }

    /// Whether the focused widget can hold the arrows, whether or not the widget does now.
    fn focused_holds(&self) -> bool {
        self.focus.and_then(|f| self.tree.find(f)).is_some_and(|t| t.holds_arrows)
    }

    /// Whether the focused widget holds the arrows now. Holding is typing's state, for a widget
    /// that takes no text.
    fn holding(&self) -> bool {
        self.typing && self.focused_holds()
    }

    /// Whether the focused widget is to show that the widget holds the arrows: only where keys
    /// drive the widget, on a Dwindle with no touchscreen or once a key has, as a ring shows.
    fn shows_holding(&self) -> bool {
        self.holding() && (self.focus_visible || crate::input::buttons_only())
    }

    /// Starts typing into the focused field, which brings up the keyboard, or stops, which
    /// puts the keyboard away and leaves focus on the field, with the ring showing. With no
    /// field focused, starting does nothing.
    pub fn set_typing(&mut self, typing: bool, now: Duration) {
        if typing {
            if self.focused_purpose().is_some() && !self.typing {
                self.typing = true;
                self.dirty = true;
            }
        } else if self.focus.is_some() {
            self.set_focus(self.focus, true, now);
            self.typing = false;
            self.dirty = true;
        }
    }

    pub fn focused(&self) -> Option<NodeId> {
        self.focus
    }

    /// Whether something changed since the last [`Self::render`].
    pub fn dirty(&self) -> bool {
        self.dirty
    }

    fn dispatch(&mut self, target: Option<NodeId>, event: &Event, now: Duration) -> Status {
        self.now = now;
        let mut shell = Shell { now, captures: std::mem::take(&mut self.captures), menu_owner: self.menu.as_ref().map(|m| m.owner), ..Shell::default() };
        let mut out = Vec::new();
        let status = {
            let mut cx = EventCx {
                shell: &mut shell,
                fonts: &mut self.fonts,
                out: &mut out,
                // Marked areas come out on screen, where the app is shifted.
                origin: Point::new(0, -self.shift),
                target,
                node: self.tree.id,
                in_scroll: false,
            };
            self.root.widget().event(&mut self.tree, &mut cx, event)
        };
        self.output.append(&mut out);
        self.captures = shell.captures;
        self.timers.extend(shell.timers);
        // Only the areas a widget marked or invalidated are looked at again: most input
        // is a finger moving a little where it is, which changes nothing, and painting a
        // frame to find that out takes as long as painting one that does.
        self.dirty |= shell.whole || !shell.hints.is_empty();
        self.hints.extend(shell.hints);
        self.clipboard.append(&mut shell.clipboard);
        if let Some(node) = shell.selecting {
            self.selecting = Some(node);
        }
        if shell.close_menu {
            self.close_menu();
        }
        if let Some(request) = shell.menu {
            let visible = Rect::new(0, 0, self.size.w, self.size.h - self.covered);
            let mut menu = menu::OpenMenu::new(&mut self.fonts, request, visible, self.shift);
            // Opened from the keys: the first item is reached already, for Enter to choose.
            if self.focus_visible && !menu.lets_through {
                menu.step(1);
            }
            self.menu = Some(menu);
            self.dirty = true;
            self.whole = true;
        }
        self.whole |= shell.whole;
        if let Some(focus) = shell.focus {
            self.set_focus(focus, false, now);
        }
        self.poll();
        status
    }

    fn set_focus(&mut self, node: Option<NodeId>, visible: bool, now: Duration) {
        // Moved by the arrows, focus stops typing after this: see `move_focus`.
        self.typing = true;
        // The ring coming or going shows, even where focus stays: Tab with one thing to go to.
        if std::mem::replace(&mut self.focus_visible, visible) != visible {
            self.dirty = true;
            self.whole = true;
        }
        if node == self.focus {
            return;
        }
        if let Some(old) = self.focus.take() {
            self.dispatch(Some(old), &Event::Focus(false), now);
        }
        self.focus = node;
        if let Some(new) = node {
            self.reveal = true;
            self.dispatch(Some(new), &Event::Focus(true), now);
        }
        self.dirty = true;
        self.whole = true;
    }

    /// Where the open menu's items are, for tests.
    #[cfg(test)]
    fn menu_rects(&self) -> Vec<Rect> {
        self.menu.as_ref().map_or(Vec::new(), |m| m.item_rects())
    }

    /// The clipboard requests since the last call.
    pub fn clipboard_ops(&mut self) -> Vec<ClipboardOp> {
        std::mem::take(&mut self.clipboard)
    }

    /// Hands `node` the text it asked to paste.
    pub fn pasted(&mut self, node: NodeId, text: String, now: Duration) {
        if self.tree.contains(node) {
            self.dispatch(Some(node), &Event::Paste(text), now);
        }
    }

    /// The menu goes away.
    fn close_menu(&mut self) {
        if self.menu.take().is_some() {
            self.dirty = true;
            self.whole = true;
        }
    }

    /// Whether the open menu took this key. A list's items are gone through with the arrows,
    /// the next or previous one either way, and Enter chooses the one reached; Back closes the
    /// list. Any other key closes a menu and goes on as if the menu hadn't been open.
    fn menu_key(&mut self, key: KeyEvent, now: Duration) -> bool {
        let Some(menu) = self.menu.as_mut().filter(|m| !m.lets_through) else { return false };
        let by = match key.key {
            Key::Up | Key::Left => -1,
            Key::Down | Key::Right => 1,
            Key::Enter | Key::Escape => 0,
            _ => return false,
        };
        if key.state != KeyState::Pressed {
            return true;
        }
        match key.key {
            Key::Escape => self.close_menu(),
            Key::Enter => {
                let (owner, item) = (menu.owner, menu.pressed());
                self.close_menu();
                if let Some(i) = item {
                    self.dispatch(Some(owner), &Event::Menu(i), now);
                }
            }
            _ => {
                if let Some(r) = menu.step(by) {
                    self.hints.push((r, Kind::Feedback));
                    self.dirty = true;
                }
            }
        }
        true
    }

    /// Whether the open menu took this touch.
    fn menu_touch(&mut self, touch: Touch, now: Duration) -> bool {
        let Some(menu) = self.menu.as_mut() else { return false };
        let item = menu.item_at(touch.at);
        match touch.phase {
            TouchPhase::Down if menu.contains(touch.at) => {
                menu.finger = Some(touch.finger);
                if let Some(r) = menu.press(item) {
                    self.hints.push((r, Kind::Feedback));
                    self.dirty = true;
                }
                true
            }
            TouchPhase::Down if !menu.lets_through => {
                self.close_menu();
                true
            }
            TouchPhase::Move if menu.finger == Some(touch.finger) => {
                if let Some(r) = menu.press(item) {
                    self.hints.push((r, Kind::Feedback));
                    self.dirty = true;
                }
                true
            }
            TouchPhase::Up if menu.finger == Some(touch.finger) => {
                let owner = menu.owner;
                self.close_menu();
                if let Some(i) = item {
                    self.dispatch(Some(owner), &Event::Menu(i), now);
                }
                true
            }
            _ => false,
        }
    }

    pub fn touch(&mut self, touch: Touch, now: Duration) {
        if touch.phase == TouchPhase::Down {
            self.hide_focus_ring();
        }
        if self.menu_touch(touch, now) {
            return;
        }
        let touch = Touch { at: Point::new(touch.at.x, touch.at.y + self.shift), ..touch };
        match touch.phase {
            TouchPhase::Down => {
                let before = self.focus;
                self.dispatch(None, &Event::Touch(touch), now);
                // Tapping anywhere but the field being typed in leaves it.
                let held = self.captures.iter().find(|(f, _)| *f == touch.finger).map(|(_, n)| *n);
                if self.menu.as_ref().is_some_and(|m| held != Some(m.owner)) {
                    self.close_menu();
                }
                if let Some(owner) = self.selecting
                    && held != Some(owner)
                {
                    self.selecting = None;
                    if self.tree.contains(owner) {
                        self.dispatch(Some(owner), &Event::Deselect, now);
                    }
                }
                if self.focus == before && before.is_some() && self.focused_purpose().is_some() && held != before {
                    self.set_focus(None, false, now);
                }
            }
            TouchPhase::Move | TouchPhase::Up => {
                let Some(node) = self.captures.iter().find(|(f, _)| *f == touch.finger).map(|(_, n)| *n) else { return };
                if touch.phase == TouchPhase::Up {
                    self.captures.retain(|(f, _)| *f != touch.finger);
                }
                self.dispatch(Some(node), &Event::Touch(touch), now);
            }
        }
    }

    /// A key, to the focused widget and then up through the widget's ancestors. A key none of
    /// them takes moves focus (Tab, the arrows), turns a page (the page keys) or goes back
    /// (Escape). Returns whether anything took the key: an Escape nothing took is the
    /// system's, as Back.
    pub fn key(&mut self, key: KeyEvent, now: Duration) -> bool {
        if self.menu_key(key, now) {
            return true;
        }
        if let Some(taken) = self.hold_key(key, now) {
            return taken;
        }
        self.route_key(key, now)
    }

    /// Enter on a widget inside a context menu waits to see whether Enter is held: let go before a
    /// long press, Enter goes on as usual; held as long as one, the context menu is told
    /// ([`Event::Hold`], in [`Self::tick`]) and nothing else is. `None` for every other key.
    fn hold_key(&mut self, key: KeyEvent, now: Duration) -> Option<bool> {
        if key.key != Key::Enter {
            return None;
        }
        match key.state {
            KeyState::Pressed if self.enter_held.is_some() => Some(true),
            KeyState::Pressed => {
                let path = self.focus.and_then(|f| self.tree.path(f))?;
                let owner = path.into_iter().rev().find(|&n| self.tree.find(n).is_some_and(crate::widgets::is_context_menu))?;
                self.enter_held = Some((owner, now, false));
                Some(true)
            }
            KeyState::Released => {
                let (_, _, told) = self.enter_held.take()?;
                if !told {
                    self.route_key(KeyEvent { state: KeyState::Pressed, ..key }, now);
                    self.route_key(key, now);
                }
                Some(true)
            }
        }
    }

    /// A key, once the open menu and a held Enter have had their say.
    fn route_key(&mut self, key: KeyEvent, now: Duration) -> bool {
        self.close_menu();
        let pages = matches!(key.key, Key::PageUp | Key::PageDown);
        // A field focused but not typed into: Enter starts typing, and so does a character,
        // which goes on to the field. Other keys pass the field by, so that the arrows move on
        // from the field and Back goes back, rather than moving the field's cursor or leaving
        // the field.
        // A board that holds the arrows is waited at the same way, for Enter only.
        let holds = self.focused_holds();
        let waiting = !self.typing && (self.focused_purpose().is_some() || holds);
        if waiting && key.state == KeyState::Pressed && (key.key == Key::Enter || (key.text.is_some() && !holds)) {
            self.typing = true;
            self.dirty = true;
            self.whole |= holds;
            if key.key == Key::Enter {
                return true;
            }
        }
        // Back lets go of the arrows: the board hears Back, to pause a game say, and focus stays on
        // the board with the ring showing, for the arrows to move on from.
        if holds && self.typing && key.state == KeyState::Pressed && key.key == Key::Escape {
            let board = self.focus;
            self.dispatch(board, &Event::Key(key), now);
            self.typing = false;
            self.focus_visible = true;
            self.dirty = true;
            self.whole = true;
            return true;
        }
        let passed = waiting && !self.typing;
        if let Some(path) = self.focus.and_then(|f| self.tree.path(f)) {
            for node in path.into_iter().rev().skip(usize::from(passed)) {
                if self.dispatch(Some(node), &Event::Key(key), now) == Status::Handled {
                    // A board driven by keys shows its cursor from now on.
                    if self.holding() && !self.focus_visible {
                        self.focus_visible = true;
                        self.dirty = true;
                        self.whole = true;
                    }
                    if pages {
                        self.keep_focus_on_page(self.scroll_around(node), now);
                    }
                    return true;
                }
            }
        }
        if key.state != KeyState::Pressed {
            return false;
        }
        match key.key {
            Key::Tab => {
                let mut order = Vec::new();
                self.tree.focusables(&mut order);
                if order.is_empty() {
                    return false;
                }
                let at = self.focus.and_then(|f| order.iter().position(|&n| n == f));
                let next = match (at, key.modifiers.shift) {
                    (None, false) => 0,
                    (None, true) => order.len() - 1,
                    (Some(i), false) => (i + 1) % order.len(),
                    (Some(i), true) => (i + order.len() - 1) % order.len(),
                };
                self.set_focus(Some(order[next]), true, now);
                true
            }
            Key::Up => self.move_focus(Direction::Up, now),
            Key::Down => self.move_focus(Direction::Down, now),
            Key::Left => self.move_focus(Direction::Left, now),
            Key::Right => self.move_focus(Direction::Right, now),
            Key::PageUp | Key::PageDown => {
                // With nothing focused that took the key, the first scroll container or
                // `turns` on the screen that does: a scroll container at its end passes the key
                // to a `turns` around the scroll container, or to the next on the screen.
                for taker in self.page_takers() {
                    if self.dispatch(Some(taker), &Event::Key(key), now) == Status::Handled {
                        self.keep_focus_on_page(self.scroll_around(taker), now);
                        return true;
                    }
                }
                false
            }
            Key::Escape => self.go_back(now),
            _ => false,
        }
    }

    /// Where `id` is, in the tree's coordinates.
    fn rect_of(&self, id: NodeId) -> Option<Rect> {
        let at = self.tree.position(id)?;
        let size = self.tree.find(id)?.size;
        Some(Rect::new(at.x, at.y, size.w, size.h))
    }

    /// The part of the screen `id` shows in: the screen, less what scroll containers around
    /// `id` clip, less what's covered. `None` if `id` doesn't show at all.
    fn shows(&self, id: NodeId) -> Option<Rect> {
        fn go(tree: &Tree, id: NodeId, origin: Point, clip: Rect) -> Option<Rect> {
            let here = Rect::new(origin.x, origin.y, tree.size.w, tree.size.h);
            let clip = if crate::widgets::is_scroll(tree) { clip.intersect(&here) } else { clip };
            if tree.id == id {
                return Some(here.intersect(&clip));
            }
            tree.children.iter().find(|c| c.contains(id)).and_then(|c| go(c, id, Point::new(origin.x + c.offset.x, origin.y + c.offset.y), clip))
        }
        let screen = Rect::new(0, self.shift, self.size.w, self.size.h - self.covered);
        go(&self.tree, id, Point::default(), screen).filter(|r| !r.is_empty())
    }

    /// Every focusable widget not behind a dialog, and where each one is.
    fn focusable_rects(&self) -> Vec<(NodeId, Rect)> {
        let mut order = Vec::new();
        self.tree.focusables(&mut order);
        order.into_iter().filter_map(|n| Some((n, self.rect_of(n)?))).collect()
    }

    /// The scroll container `id` is in, or is, if any: the innermost.
    fn scroll_around(&self, id: NodeId) -> Option<NodeId> {
        let path = self.tree.path(id)?;
        path.into_iter().rev().find(|&n| self.tree.find(n).is_some_and(crate::widgets::is_scroll))
    }

    /// Moves focus to the nearest widget `dir` of the focused one, or with none focused, to
    /// the first on the screen. Returns whether there's anything to focus. A focused widget
    /// whose ring a touch hid only gets its ring back.
    fn move_focus(&mut self, dir: Direction, now: Duration) -> bool {
        let candidates = self.focusable_rects();
        if candidates.is_empty() {
            return false;
        }
        let focus = self.focus.filter(|f| candidates.iter().any(|(n, _)| n == f));
        // A widget scrolled out of sight counts only in the scroll container that has focus, so
        // that going down a list goes on through the list. Anywhere else, a hidden widget isn't
        // where its position says.
        let scroll = focus.and_then(|f| self.scroll_around(f));
        let candidates: Vec<(NodeId, Rect)> =
            candidates.into_iter().filter(|&(n, _)| self.shows(n).is_some() || (scroll.is_some() && self.scroll_around(n) == scroll)).collect();
        let from = focus.and_then(|f| self.rect_of(f));
        let next = match from {
            Some(_) if !self.focus_visible => self.focus,
            Some(from) => navigate::nearest(from, dir, &candidates).or_else(|| {
                // Round to the other end, of the scroll container that has focus if there's one:
                // from the last of a list to its first.
                let within: Vec<(NodeId, Rect)> = candidates.iter().copied().filter(|&(n, _)| scroll.is_none() || self.scroll_around(n) == scroll).collect();
                navigate::round(from, dir, &within)
            }),
            None => navigate::first(&candidates, Rect::new(0, self.shift, self.size.w, self.size.h - self.covered)),
        };
        let (before, typing) = (self.focus, self.typing);
        self.set_focus(next, true, now);
        // A field the arrows reach waits for Enter; one they stay on is as it was.
        self.typing = next == before && typing;
        true
    }

    /// After `scroll` turned a page: focus that's gone out of sight goes to the first widget on
    /// the new page.
    fn keep_focus_on_page(&mut self, scroll: Option<NodeId>, now: Duration) {
        let Some(f) = self.focus else { return };
        let shown = self.shows(f).zip(self.rect_of(f)).is_some_and(|(shows, at)| shows == at);
        if shown {
            return;
        }
        let inside = |n: NodeId| scroll.is_none_or(|s| self.tree.find(s).is_some_and(|t| t.contains(n)));
        let on_page: Vec<(NodeId, Rect)> = self.focusable_rects().into_iter().filter(|&(n, r)| inside(n) && self.shows(n) == Some(r)).collect();
        let next = on_page.iter().min_by_key(|(_, r)| (r.y, r.x)).map(|(n, _)| *n);
        let visible = self.focus_visible;
        self.set_focus(next, visible, now);
        // A field the page brings focus to waits for Enter, as one the arrows do.
        self.typing = false;
        // Moving focus isn't to move the page back.
        self.reveal = false;
    }

    /// The scroll containers and `turns` not behind a dialog, in the order a page key that
    /// nothing focused took is offered to them.
    fn page_takers(&self) -> Vec<NodeId> {
        fn go(tree: &Tree, out: &mut Vec<NodeId>) {
            let children = match tree.children.split_last() {
                Some((last, _)) if tree.modal => std::slice::from_ref(last),
                _ => &tree.children[..],
            };
            // Inner first, so that a scroll container turns its own pages before a `turns`
            // around the scroll container turns the screen's.
            children.iter().for_each(|c| go(c, out));
            if crate::widgets::is_scroll(tree) || crate::widgets::is_turns(tree) {
                out.push(tree.id);
            }
        }
        let mut out = Vec::new();
        go(&self.tree, &mut out);
        out
    }

    /// Escape that nothing took: presses the screen's way back, if the screen has one. An open
    /// dialog or tray is offered the key first: a tray puts itself away, and a dialog takes the
    /// key and does nothing, as the dialog's own buttons close it. Returns whether the key was
    /// taken.
    fn go_back(&mut self, now: Duration) -> bool {
        if let Some(modal) = self.tree.modal_node() {
            self.dispatch(Some(modal), &Event::Key(KeyEvent::press(Key::Escape)), now);
            return true;
        }
        if let Some(back) = self.tree.way_back() {
            self.dispatch(Some(back), &Event::Key(KeyEvent::press(Key::Enter)), now);
            return true;
        }
        false
    }

    /// Fires due timers and polls tasks. Returns when the next timer is due.
    pub fn tick(&mut self, now: Duration) -> Option<Duration> {
        self.now = now;
        let (due, later): (Vec<_>, Vec<_>) = self.timers.drain(..).partition(|(_, at)| *at <= now);
        self.timers = later;
        for (node, _) in due {
            if self.tree.contains(node) {
                self.dispatch(Some(node), &Event::Timer, now);
            }
        }
        let held_until = match self.enter_held {
            Some((owner, at, false)) if now >= at + crate::widgets::LONG_PRESS => {
                self.enter_held = Some((owner, at, true));
                if self.tree.contains(owner) {
                    self.dispatch(Some(owner), &Event::Hold, now);
                }
                None
            }
            Some((_, at, false)) => Some(at + crate::widgets::LONG_PRESS),
            _ => None,
        };
        self.poll();
        self.timers.iter().map(|(_, at)| *at).chain(held_until).min()
    }

    fn poll(&mut self) {
        // Handling a task's result can start another; poll that too.
        for _ in 0..8 {
            let mut changed = false;
            let mut task = Context::from_waker(&self.waker);
            let mut cx = PollCx { task: &mut task, out: &mut self.output, changed: &mut changed };
            self.root.widget().poll(&mut self.tree, &mut cx);
            if !changed {
                break;
            }
            self.dirty = true;
            self.whole = true;
        }
    }

    /// The frame last rendered.
    pub fn frame(&self) -> &Surface {
        &self.shown
    }

    /// Lays out and paints if anything changed, and returns the changes
    /// as damage with their kind; [`Self::frame`] has the pixels.
    pub fn render(&mut self) -> Vec<(Rect, Kind)> {
        let holding = self.shows_holding();
        if !self.dirty {
            return Vec::new();
        }
        self.settle_focus();
        if self.menu.as_ref().is_some_and(|m| !self.tree.is_live(m.owner)) {
            self.close_menu();
        }
        self.dirty = false;
        let c = Constraints::tight(self.size);
        let size = self.root.widget().layout(&mut self.tree, &mut LayoutCx { fonts: &mut self.fonts, covered: self.covered }, c);
        self.tree.size = size;
        if std::mem::take(&mut self.reveal) {
            self.bring_into_view();
        }
        // The keyboard came or went: an open menu stays with its anchor.
        let visible = Rect::new(0, 0, self.size.w, self.size.h - self.covered);
        if let Some(menu) = &mut self.menu
            && menu.place_again(&mut self.fonts, visible, self.shift)
        {
            self.whole = true;
        }
        let mut hints: Vec<(Rect, Kind)> = std::mem::take(&mut self.hints).into_iter().map(|(r, k)| (self.in_frame(r), k)).collect();
        let dialog = self.tree.dialog().map(|r| r.offset(0, -self.shift));
        let refresh = if dialog == self.dialog { None } else { dialog.into_iter().chain(self.dialog).reduce(|a, b| a.union(&b)) };
        self.dialog = dialog;
        let page = self.tree.page();
        let turned = page != self.page && self.page.is_some();
        self.page = page;
        let refresh = if turned { Some(Rect::new(0, 0, self.size.w, self.size.h)) } else { refresh };
        let refresh = refresh.map(|r| self.in_frame(r));
        if refresh.is_none() && !std::mem::take(&mut self.whole) && !hints.is_empty() {
            let damage = self.repaint(&hints);
            return damage;
        }
        // The frame before last becomes the next one.
        let mut frame = std::mem::replace(&mut self.spare, Surface::new(0, 0, 0));
        let bounds = self.frame_bounds();
        if frame.width != bounds.w || frame.height != bounds.h {
            frame = Surface::new(bounds.w, bounds.h, theme::PAPER);
        }
        {
            let mut p = frame.painter_scaled(self.scale);
            p.fill(theme::PAPER);
            {
                let mut p = p.child(Rect::new(0, -self.shift, self.size.w, self.size.h));
                let mut cx = PaintCx { fonts: &mut self.fonts, focus: self.focus, focus_visible: self.focus_visible, holding, marks: Vec::new() };
                self.root.widget().paint(&self.tree, &mut cx, &mut p);
                hints.append(&mut cx.marks);
            }
            if let Some(menu) = &self.menu {
                menu.paint(&mut self.fonts, &mut p);
            }
        }
        let mut damage = diff(&self.shown, &frame, &hints);
        self.spare = std::mem::replace(&mut self.shown, frame);
        self.whole = false;
        if let Some(area) = refresh {
            // A dialog coming or going is a full refresh of its box, and a new
            // page of the screen: that takes in everything else that changed
            // there and leaves no ghost of the old screen.
            damage.push((out_to_tiles(area).intersect(&self.shown.bounds()), Kind::Full));
        }
        damage
    }
}

impl<O: 'static> Ui<O> {
    /// Focus stays inside an open dialog: a widget it opens over loses
    /// focus, and gets it back when the dialog closes.
    fn settle_focus(&mut self) {
        let now = self.now;
        if let Some(f) = self.focus
            && !self.tree.is_live(f)
        {
            if self.tree.contains(f) {
                self.behind = Some(f);
            }
            self.set_focus(None, false, now);
        }
        if let Some(f) = self.behind {
            if !self.tree.contains(f) {
                self.behind = None;
            } else if self.tree.is_live(f) {
                self.behind = None;
                if self.focus.is_none() {
                    self.set_focus(Some(f), false, now);
                }
            }
        }
        if let Some(f) = self.tree.take_autofocus() {
            self.set_focus(Some(f), false, now);
        }
    }

    /// Scrolls the focused widget into the part of the screen that shows,
    /// and shifts the app up as far as scrolling falls short.
    fn bring_into_view(&mut self) {
        let Some(f) = self.focus else {
            if self.covered == 0 {
                self.shift = 0;
            }
            return;
        };
        // Clear of the cover by a little, when there is one.
        let room = if self.covered > 0 { theme::SPACE_M } else { 0 };
        let shows = Rect::new(0, 0, self.size.w, self.size.h - self.covered - room);
        let Some(at) = reveal(&mut self.tree, f, shows) else { return };
        self.shift = (at.bottom() - shows.bottom()).clamp(0, self.covered);
    }

    /// Paints only the marked areas again, in the last frame, and returns
    /// the changes in them: for changes that are nothing but feedback or
    /// motion, a stroke or a press, where painting and comparing the whole
    /// frame would cost far more than the change.
    fn repaint(&mut self, hints: &[(Rect, Kind)]) -> Vec<(Rect, Kind)> {
        let holding = self.shows_holding();
        let bounds = self.shown.bounds();
        let mut damage = Vec::new();
        for kind in [Kind::Motion, Kind::Feedback] {
            let areas: Vec<Rect> = hints.iter().filter(|(_, k)| *k == kind).map(|(r, _)| r.intersect(&bounds)).collect();
            for area in crate::compositor::merge(areas) {
                let mut before = Surface::new(area.w, area.h, 0);
                before.copy_rect(&self.shown, area, Point::default());
                {
                    let mut p = self.shown.painter_scaled(self.scale);
                    let mut p = p.clipped_to_surface(area);
                    p.fill(theme::PAPER);
                    {
                        let mut p = p.child(Rect::new(0, -self.shift, self.size.w, self.size.h));
                        let mut cx = PaintCx { fonts: &mut self.fonts, focus: self.focus, focus_visible: self.focus_visible, holding, marks: Vec::new() };
                        self.root.widget().paint(&self.tree, &mut cx, &mut p);
                    }
                    if let Some(menu) = &self.menu {
                        menu.paint(&mut self.fonts, &mut p);
                    }
                }
                if let Some(changed) = changed_within(&before, &self.shown, area) {
                    damage.push((changed, kind));
                }
            }
        }
        damage
    }
}

/// `r`, out to the squares frames are compared in, so it holds every change
/// [`diff`] found in it.
fn out_to_tiles(r: Rect) -> Rect {
    let down = |v: i32| v.div_euclid(TILE) * TILE;
    let up = |v: i32| (v + TILE - 1).div_euclid(TILE) * TILE;
    Rect::from_corners(down(r.x), down(r.y), up(r.right()), up(r.bottom()))
}

/// The bounds of the differences between `before` (a copy of `area`) and
/// `area` of `now`.
fn changed_within(before: &Surface, now: &Surface, area: Rect) -> Option<Rect> {
    let mut bounds: Option<Rect> = None;
    for y in 0..area.h {
        let a = &before.pixels[(y * area.w) as usize..][..area.w as usize];
        let b = &now.pixels[((area.y + y) * now.width + area.x) as usize..][..area.w as usize];
        if same(a, b) {
            continue;
        }
        let first = a.iter().zip(b).position(|(p, q)| p != q).unwrap_or(0) as i32;
        let last = a.iter().zip(b).rposition(|(p, q)| p != q).unwrap_or(0) as i32;
        let row = Rect::new(area.x + first, area.y + y, last - first + 1, 1);
        bounds = Some(bounds.map_or(row, |r| r.union(&row)));
    }
    bounds
}

/// Whether two runs of pixels are equal, compared eight bytes at a time:
/// the C library's `memcmp` (musl's, on the device) goes byte by byte.
fn same(a: &[u8], b: &[u8]) -> bool {
    let (wa, wb) = (a.chunks_exact(8), b.chunks_exact(8));
    let tails = wa.remainder() == wb.remainder();
    tails && wa.zip(wb).all(|(x, y)| u64::from_ne_bytes(x.try_into().unwrap()) == u64::from_ne_bytes(y.try_into().unwrap()))
}

/// The differences between two frames, with the kind of change it is.
///
/// Content is found in tiles, merged into rectangles. Changes in tiles that
/// an area marked as feedback or motion touches are that kind instead, as
/// exactly as they changed: those go out as many small fast updates
/// (strokes, a key pressed), and on the panel overlapping ones wait for
/// each other, so they must stay as small as they are.
fn diff(old: &Surface, new: &Surface, hints: &[(Rect, Kind)]) -> Vec<(Rect, Kind)> {
    let (w, h) = (new.width, new.height);
    let (tw, th) = ((w + TILE - 1) / TILE, (h + TILE - 1) / TILE);
    // Whole rows compare fast; only rows that differ are looked at closely.
    // Per tile: the bounds of the changes in it.
    let mut changed: Vec<Option<Rect>> = vec![None; (tw * th) as usize];
    for y in 0..h {
        let at = (y * w) as usize;
        let (a, b) = (&old.pixels[at..at + w as usize], &new.pixels[at..at + w as usize]);
        if same(a, b) {
            continue;
        }
        let row = (y / TILE * tw) as usize;
        for (tx, (ca, cb)) in a.chunks(TILE as usize).zip(b.chunks(TILE as usize)).enumerate() {
            if same(ca, cb) {
                continue;
            }
            let first = ca.iter().zip(cb).position(|(p, q)| p != q).unwrap_or(0) as i32;
            let last = ca.iter().zip(cb).rposition(|(p, q)| p != q).unwrap_or(0) as i32;
            let span = Rect::new(tx as i32 * TILE + first, y, last - first + 1, 1);
            let tile = &mut changed[row + tx];
            *tile = Some(tile.map_or(span, |r| r.union(&span)));
        }
    }
    // Changes in a tile a marked area touches are that area's kind, as
    // exactly as they changed. Anything else in the same tile goes out fast
    // too, and is cleaned up at quality with the rest.
    let mut fast: Vec<(Rect, Kind)> = Vec::new();
    for (i, tile) in changed.iter_mut().enumerate() {
        let Some(c) = *tile else { continue };
        let at = Rect::new(i as i32 % tw * TILE, i as i32 / tw * TILE, TILE, TILE);
        let kind = [Kind::Motion, Kind::Feedback].into_iter().find(|k| hints.iter().any(|(r, hk)| hk == k && r.intersects(&at)));
        if let Some(kind) = kind {
            fast.push((c, kind));
            *tile = None;
        }
    }
    let mut out: Vec<(Rect, Kind)> = Vec::new();
    // Rectangles that reach the row above, to grow down into this one.
    let mut open: Vec<usize> = Vec::new();
    for ty in 0..th {
        let mut runs: Vec<(Rect, Kind)> = Vec::new();
        for tx in 0..tw {
            if changed[(ty * tw + tx) as usize].is_none() {
                continue;
            }
            let tile = Rect::new(tx * TILE, ty * TILE, TILE, TILE).intersect(&new.bounds());
            let kind = Kind::Content;
            match runs.last_mut() {
                Some((r, k)) if *k == kind && r.right() == tile.x => *r = r.union(&tile),
                _ => runs.push((tile, kind)),
            }
        }
        let mut next = Vec::new();
        for (r, k) in runs {
            let above = open.iter().copied().find(|&i| out[i].1 == k && out[i].0.x == r.x && out[i].0.w == r.w);
            match above {
                Some(i) => {
                    out[i].0.h += r.h;
                    next.push(i);
                }
                None => {
                    next.push(out.len());
                    out.push((r, k));
                }
            }
        }
        open = next;
    }
    for kind in [Kind::Motion, Kind::Feedback] {
        let rects: Vec<Rect> = fast.iter().filter(|(_, k)| *k == kind).map(|(r, _)| *r).collect();
        out.extend(crate::compositor::merge(rects).into_iter().map(|r| (r, kind)));
    }
    out
}

#[cfg(test)]
mod tests;

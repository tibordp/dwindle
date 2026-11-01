//! Runs a component tree as an app: feeds it touches, keys and timers,
//! polls its tasks, keeps focus, and turns its frames into damage for the
//! compositor.
//!
//! Every frame is painted whole and compared with the last, tile by tile:
//! what changed is the damage, so it is exactly as small as the change,
//! whatever caused it. Changes inside areas that widgets marked as
//! feedback or motion go out as such; everything else is content.

use std::task::{Context, Waker};
use std::time::Duration;

use crate::compositor::Kind;
use crate::geom::{Point, Rect};
use crate::input::{Finger, Key, KeyEvent, KeyState, Purpose, Touch, TouchPhase};
use crate::surface::Surface;
use crate::text::Fonts;
use crate::theme;
use crate::widget::{Constraints, Element, Event, EventCx, LayoutCx, NodeId, PaintCx, PollCx, Shell, Size, Status, Tree};
use crate::widgets::reveal;

/// The squares frames are compared in.
const TILE: i32 = 16;

pub struct Ui {
    root: Element<()>,
    tree: Tree,
    fonts: Fonts,
    size: Size,
    captures: Vec<(Finger, NodeId)>,
    focus: Option<NodeId>,
    focus_visible: bool,
    reveal: bool,
    timers: Vec<(NodeId, Duration)>,
    hints: Vec<(Rect, Kind)>,
    dirty: bool,
    /// The last frame handed out.
    shown: Surface,
    waker: Waker,
}

impl Ui {
    /// `root` is usually `component(app)`.
    pub fn new(root: Element<()>, width: i32, height: i32) -> Ui {
        let tree = Tree::new(&root);
        Ui {
            root,
            tree,
            fonts: Fonts::new(),
            size: Size::new(width, height),
            captures: Vec::new(),
            focus: None,
            focus_visible: false,
            reveal: false,
            timers: Vec::new(),
            hints: Vec::new(),
            dirty: true,
            // Nothing shown yet: the first frame is all damage.
            shown: Surface::new(width, height, 0x01),
            waker: Waker::noop().clone(),
        }
    }

    /// Woken when a task can make progress; then call [`Self::tick`].
    pub fn set_waker(&mut self, waker: Waker) {
        self.waker = waker;
    }

    /// What the focused widget wants from a keyboard, if it takes text.
    pub fn purpose(&self) -> Option<Purpose> {
        self.focus.and_then(|f| self.tree.find(f)).and_then(|t| t.purpose)
    }

    pub fn focused(&self) -> Option<NodeId> {
        self.focus
    }

    /// Whether something changed since the last [`Self::render`].
    pub fn dirty(&self) -> bool {
        self.dirty
    }

    fn dispatch(&mut self, target: Option<NodeId>, event: &Event, now: Duration) -> Status {
        let mut shell = Shell { now, captures: std::mem::take(&mut self.captures), ..Shell::default() };
        let mut out = Vec::new();
        let status = {
            let mut cx = EventCx {
                shell: &mut shell,
                fonts: &mut self.fonts,
                out: &mut out,
                origin: Point::default(),
                target,
                node: self.tree.id,
                in_scroll: false,
            };
            self.root.widget().event(&mut self.tree, &mut cx, event)
        };
        self.captures = shell.captures;
        self.timers.extend(shell.timers);
        self.hints.extend(shell.hints);
        self.dirty = true;
        if let Some(focus) = shell.focus {
            self.set_focus(focus, false, now);
        }
        self.poll();
        status
    }

    fn set_focus(&mut self, node: Option<NodeId>, visible: bool, now: Duration) {
        self.focus_visible = visible;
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
    }

    pub fn touch(&mut self, touch: Touch, now: Duration) {
        match touch.phase {
            TouchPhase::Down => {
                let before = self.focus;
                self.dispatch(None, &Event::Touch(touch), now);
                // Tapping anywhere but the field being typed in leaves it.
                let held = self.captures.iter().find(|(f, _)| *f == touch.finger).map(|(_, n)| *n);
                if self.focus == before && before.is_some() && self.purpose().is_some() && held != before {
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

    pub fn key(&mut self, key: KeyEvent, now: Duration) {
        if let Some(path) = self.focus.and_then(|f| self.tree.path(f)) {
            for node in path.into_iter().rev() {
                if self.dispatch(Some(node), &Event::Key(key), now) == Status::Handled {
                    return;
                }
            }
        }
        if key.key == Key::Tab && key.state == KeyState::Pressed {
            let mut order = Vec::new();
            self.tree.focusables(&mut order);
            if order.is_empty() {
                return;
            }
            let at = self.focus.and_then(|f| order.iter().position(|&n| n == f));
            let next = match (at, key.modifiers.shift) {
                (None, false) => 0,
                (None, true) => order.len() - 1,
                (Some(i), false) => (i + 1) % order.len(),
                (Some(i), true) => (i + order.len() - 1) % order.len(),
            };
            self.set_focus(Some(order[next]), true, now);
        }
    }

    /// Fires due timers and polls tasks. Returns when the next timer is due.
    pub fn tick(&mut self, now: Duration) -> Option<Duration> {
        let (due, later): (Vec<_>, Vec<_>) = self.timers.drain(..).partition(|(_, at)| *at <= now);
        self.timers = later;
        for (node, _) in due {
            if self.tree.contains(node) {
                self.dispatch(Some(node), &Event::Timer, now);
            }
        }
        self.poll();
        self.timers.iter().map(|(_, at)| *at).min()
    }

    fn poll(&mut self) {
        // Handling a task's result can start another; poll that too.
        for _ in 0..8 {
            let mut changed = false;
            let mut task = Context::from_waker(&self.waker);
            let mut out = Vec::new();
            let mut cx = PollCx { task: &mut task, out: &mut out, changed: &mut changed };
            self.root.widget().poll(&mut self.tree, &mut cx);
            if !changed {
                break;
            }
            self.dirty = true;
        }
    }

    /// Lays out and paints if anything changed, copies what changed into
    /// `target`, and returns it as damage with its kind.
    pub fn render(&mut self, target: &mut Surface) -> Vec<(Rect, Kind)> {
        if !self.dirty {
            return Vec::new();
        }
        self.dirty = false;
        let c = Constraints::tight(self.size);
        let size = self.root.widget().layout(&mut self.tree, &mut LayoutCx { fonts: &mut self.fonts }, c);
        self.tree.size = size;
        if std::mem::take(&mut self.reveal) && let Some(f) = self.focus {
            reveal(&mut self.tree, f);
        }
        let mut frame = Surface::new(self.size.w, self.size.h, theme::PAPER);
        {
            let mut p = frame.painter();
            let mut cx = PaintCx { fonts: &mut self.fonts, focus: self.focus, focus_visible: self.focus_visible };
            self.root.widget().paint(&self.tree, &mut cx, &mut p);
        }
        let damage = diff(&self.shown, &frame, &std::mem::take(&mut self.hints));
        for (r, _) in &damage {
            target.copy_from(&frame, *r);
        }
        self.shown = frame;
        damage
    }
}

/// What differs between two frames, in tiles merged into rectangles, each
/// with the kind of change it is.
fn diff(old: &Surface, new: &Surface, hints: &[(Rect, Kind)]) -> Vec<(Rect, Kind)> {
    let (tw, th) = ((new.width + TILE - 1) / TILE, (new.height + TILE - 1) / TILE);
    let kind_of = |tile: Rect| {
        let hinted = |k: Kind| hints.iter().any(|(r, hk)| *hk == k && r.intersects(&tile));
        if hinted(Kind::Motion) {
            Kind::Motion
        } else if hinted(Kind::Feedback) {
            Kind::Feedback
        } else {
            Kind::Content
        }
    };
    // Runs of changed tiles along each row of tiles.
    let mut runs: Vec<(Rect, Kind)> = Vec::new();
    for ty in 0..th {
        let mut run: Option<(Rect, Kind)> = None;
        for tx in 0..tw {
            let tile = Rect::new(tx * TILE, ty * TILE, TILE, TILE).intersect(&new.bounds());
            let changed = (tile.y..tile.bottom()).any(|y| {
                let a = (y * new.width + tile.x) as usize;
                old.pixels[a..a + tile.w as usize] != new.pixels[a..a + tile.w as usize]
            });
            let kind = changed.then(|| kind_of(tile));
            run = match (run, kind) {
                (Some((r, k)), Some(nk)) if k == nk => Some((r.union(&tile), k)),
                (prev, next) => {
                    runs.extend(prev);
                    next.map(|k| (tile, k))
                }
            };
        }
        runs.extend(run);
    }
    // Runs over the same columns in successive rows become one rectangle.
    let mut out: Vec<(Rect, Kind)> = Vec::new();
    for (r, k) in runs {
        match out.iter_mut().find(|(o, ok)| *ok == k && o.x == r.x && o.w == r.w && o.bottom() == r.y) {
            Some((o, _)) => o.h += r.h,
            None => out.push((r, k)),
        }
    }
    out
}

#[cfg(test)]
mod tests;

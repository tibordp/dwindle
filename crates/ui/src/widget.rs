//! The widget tree. Every render builds a tree of [`Element`]s: cheap
//! descriptions of the screen's contents. The runtime reconciles it with
//! the retained [`Tree`], which holds the data kept between renders: each
//! widget's state (a cursor, a scroll offset, a pressed button, a
//! component's own state) and its layout. A node keeps its state while the
//! same kind of widget stays at the same position, or under the same key.

use std::any::{Any, TypeId};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::compositor::Kind;
use crate::geom::{Point, Rect};
use crate::input::{Finger, KeyEvent, Purpose, Touch};
use crate::surface::Painter;
use crate::text::Fonts;

/// Identifies a node of the retained tree, for as long as it lives.
pub type NodeId = u64;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Size {
    pub w: i32,
    pub h: i32,
}

impl Size {
    pub const fn new(w: i32, h: i32) -> Size {
        Size { w, h }
    }
}

/// Large enough to mean "as much as you like", small enough to add to.
pub const UNBOUNDED: i32 = i32::MAX / 4;

/// The sizes a widget may take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Constraints {
    pub min: Size,
    pub max: Size,
}

impl Constraints {
    pub const fn tight(size: Size) -> Constraints {
        Constraints { min: size, max: size }
    }

    /// Anything up to `max`.
    pub const fn loose(max: Size) -> Constraints {
        Constraints { min: Size::new(0, 0), max }
    }

    pub fn constrain(&self, s: Size) -> Size {
        Size::new(s.w.clamp(self.min.w, self.max.w.max(self.min.w)), s.h.clamp(self.min.h, self.max.h.max(self.min.h)))
    }

    /// Smaller by `w` and `h`, for padding.
    pub fn shrink(&self, w: i32, h: i32) -> Constraints {
        let sub = |v: i32, d: i32| if v >= UNBOUNDED { v } else { (v - d).max(0) };
        Constraints {
            min: Size::new(sub(self.min.w, w), sub(self.min.h, h)),
            max: Size::new(sub(self.max.w, w), sub(self.max.h, h)),
        }
    }

    pub fn loosen(&self) -> Constraints {
        Constraints::loose(self.max)
    }

    pub fn bounded_width(&self) -> Option<i32> {
        (self.max.w < UNBOUNDED).then_some(self.max.w)
    }

    pub fn bounded_height(&self) -> Option<i32> {
        (self.max.h < UNBOUNDED).then_some(self.max.h)
    }
}

/// An event for a widget. Touch positions are in its own coordinates.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Touch(Touch),
    /// The finger's touch was taken over (by a scroll container) or lost.
    Cancel(Finger),
    Key(KeyEvent),
    /// A timer the widget asked for is due.
    Timer,
    /// It gained or lost focus.
    Focus(bool),
    /// An item of the menu it opened was chosen.
    Menu(usize),
    /// A finger came down somewhere else: its selection is over.
    Deselect,
    /// The clipboard's text, which it asked to paste.
    Paste(String),
    /// Enter was held on the focused widget inside, as long as a long press: see
    /// [`crate::widgets::context_menu`].
    Hold,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ignored,
    Handled,
}

/// Where the tree stands with the system: it's told as this changes. Hidden, it
/// isn't painted, but goes on running. A tree starts out shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Phase {
    Shown,
    Hidden,
    /// The system is about to sleep, and the picture painted now stays up through it.
    Sleeping,
    /// The system is back, and the picture painted now is the one the screen wakes to.
    Waking,
    /// Something of the system's has opened over it, the sheet or the power menu.
    /// It's still painted, but nobody's looking at it or touching it.
    Covered,
    Uncovered,
}

/// The interface every widget implements.
pub trait Widget<M: 'static>: Send + 'static {
    /// Its state in the retained tree, when it first appears.
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(())
    }

    fn children(&self) -> &[Element<M>] {
        &[]
    }

    /// Brings `tree` up to date with this element. Containers keep the
    /// default; a component renders here.
    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(self.children());
    }

    /// Sizes itself within `c`, laying out and placing its children.
    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size;

    /// Paints itself; `p` is in its own coordinates and clipped to it.
    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        for (e, t) in self.children().iter().zip(&tree.children) {
            paint_child(e, t, cx, p);
        }
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<M>, event: &Event) -> Status {
        forward(self.children(), tree, cx, event)
    }

    /// Runs the asynchronous work waiting in its subtree.
    fn poll(&self, tree: &mut Tree, cx: &mut PollCx<M>) {
        for (e, t) in self.children().iter().zip(tree.children.iter_mut()) {
            e.widget().poll(t, cx);
        }
    }

    /// Passes on a new phase to the components in its subtree.
    fn phase(&self, tree: &mut Tree, cx: &mut PollCx<M>, phase: Phase) {
        for (e, t) in self.children().iter().zip(tree.children.iter_mut()) {
            e.widget().phase(t, cx, phase);
        }
    }

    /// How much of the free space along a row or column it takes.
    fn flex(&self) -> u32 {
        0
    }

    /// Whether it can take focus.
    fn focusable(&self) -> bool {
        false
    }

    /// Whether, focused, the widget can hold the arrows, as a game's board does for its moves or
    /// its cursor. Focus that the arrows bring passes such a widget by until Enter, and then the
    /// widget gets the arrows and Enter until Back, which the widget gets too, lets go. Focus that comes
    /// otherwise, with a tap or [`Element::autofocus`], holds the arrows at once. While the
    /// arrows are held, [`PaintCx::holds_arrows`] says so.
    fn holds_arrows(&self) -> bool {
        false
    }

    /// Whether the widget is the screen's way back, such as a back button in the screen's
    /// header: a Back key that nothing else takes presses the widget, as Enter would.
    fn back(&self) -> bool {
        false
    }

    /// Its purpose, for a keyboard, if it takes text.
    fn purpose(&self) -> Option<Purpose> {
        None
    }

    /// Whether only its last child can have focus: an open dialog.
    fn modal(&self) -> bool {
        false
    }

    /// Which screenful it is, if it's one: see [`crate::widgets::page`].
    fn page_id(&self) -> Option<u64> {
        None
    }
}

/// A widget, as a view built it.
pub struct Element<M> {
    widget: Box<dyn Widget<M>>,
    tag: TypeId,
    key: Option<u64>,
    autofocus: bool,
}

impl<M: 'static> Element<M> {
    pub fn new<W: Widget<M>>(widget: W) -> Element<M> {
        Element { widget: Box::new(widget), tag: TypeId::of::<W>(), key: None, autofocus: false }
    }

    /// Ties this element's state to `key` among its siblings, rather than
    /// to its position: for lists whose items move.
    pub fn key(mut self, key: impl Hash) -> Element<M> {
        self.key = Some(Tree::hash_key(key));
        self
    }

    /// Takes focus when it first appears, as if tapped, unless it's behind an open dialog: a
    /// field there is to be typed into, or a terminal. Of several at once, the first.
    pub fn autofocus(mut self) -> Element<M> {
        self.autofocus = true;
        self
    }

    pub fn widget(&self) -> &dyn Widget<M> {
        &*self.widget
    }
}

/// `.key(…)` and `.autofocus()` on anything that becomes an element.
pub trait Keyed<M: 'static>: Into<Element<M>> {
    fn key(self, key: impl Hash) -> Element<M> {
        self.into().key(key)
    }

    fn autofocus(self) -> Element<M> {
        self.into().autofocus()
    }
}

impl<M: 'static, T: Into<Element<M>>> Keyed<M> for T {}

/// A node of the retained tree.
pub struct Tree {
    pub id: NodeId,
    tag: TypeId,
    key: Option<u64>,
    pub state: Box<dyn Any + Send>,
    pub children: Vec<Tree>,
    /// Where it sits in its parent, and its size, as last laid out.
    pub offset: Point,
    pub size: Size,
    pub focusable: bool,
    /// See [`Widget::holds_arrows`].
    pub holds_arrows: bool,
    /// The node is the screen's way back: see [`Widget::back`].
    pub back: bool,
    pub purpose: Option<Purpose>,
    pub modal: bool,
    pub page_id: Option<u64>,
    /// It's new, and is to take focus.
    autofocus: bool,
}

impl Tree {
    pub fn new<M: 'static>(e: &Element<M>) -> Tree {
        let mut tree = Tree {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            tag: e.tag,
            key: e.key,
            state: e.widget.state(),
            children: Vec::new(),
            offset: Point::default(),
            size: Size::default(),
            focusable: e.widget.focusable(),
            holds_arrows: e.widget.holds_arrows(),
            back: e.widget.back(),
            purpose: e.widget.purpose(),
            modal: e.widget.modal(),
            page_id: e.widget.page_id(),
            autofocus: e.autofocus,
        };
        e.widget.diff(&mut tree);
        tree
    }

    /// Brings this node up to date with `e`: the same kind of widget keeps
    /// its state, another starts afresh.
    pub fn diff<M: 'static>(&mut self, e: &Element<M>) {
        if self.tag != e.tag || self.key != e.key {
            *self = Tree::new(e);
            return;
        }
        self.focusable = e.widget.focusable();
        self.holds_arrows = e.widget.holds_arrows();
        self.back = e.widget.back();
        self.purpose = e.widget.purpose();
        self.modal = e.widget.modal();
        self.page_id = e.widget.page_id();
        e.widget.diff(self);
    }

    /// Matches children by key where they have one, else by position.
    pub fn diff_children<M: 'static>(&mut self, elements: &[Element<M>]) {
        let mut old: Vec<Option<Tree>> = std::mem::take(&mut self.children).into_iter().map(Some).collect();
        for (i, e) in elements.iter().enumerate() {
            let found = match e.key {
                Some(k) => old.iter().position(|t| t.as_ref().is_some_and(|t| t.key == Some(k) && t.tag == e.tag)),
                None => old.get(i).and_then(Option::as_ref).is_some_and(|t| t.key.is_none() && t.tag == e.tag).then_some(i),
            };
            let tree = match found.and_then(|j| old[j].take()) {
                Some(mut t) => {
                    t.diff(e);
                    t
                }
                None => Tree::new(e),
            };
            self.children.push(tree);
        }
    }

    pub fn state<T: 'static>(&self) -> &T {
        self.state.downcast_ref().expect("widget state of another type")
    }

    pub fn state_mut<T: 'static>(&mut self) -> &mut T {
        self.state.downcast_mut().expect("widget state of another type")
    }

    /// In its parent's coordinates.
    pub fn bounds(&self) -> Rect {
        Rect::new(self.offset.x, self.offset.y, self.size.w, self.size.h)
    }

    pub fn contains(&self, id: NodeId) -> bool {
        self.id == id || self.children.iter().any(|c| c.contains(id))
    }

    /// The ids from this node down to `id`, if it's in this subtree.
    pub fn path(&self, id: NodeId) -> Option<Vec<NodeId>> {
        if self.id == id {
            return Some(vec![id]);
        }
        self.children.iter().find_map(|c| c.path(id)).map(|mut p| {
            p.insert(0, self.id);
            p
        })
    }

    /// Where `id`'s top-left corner is, in this node's coordinates.
    pub fn position(&self, id: NodeId) -> Option<Point> {
        if self.id == id {
            return Some(Point::default());
        }
        self.children.iter().find_map(|c| c.position(id).map(|p| Point::new(p.x + c.offset.x, p.y + c.offset.y)))
    }

    /// The children that can have focus.
    fn live_children(&self) -> &[Tree] {
        match self.children.split_last() {
            Some((last, _)) if self.modal => std::slice::from_ref(last),
            _ => &self.children,
        }
    }

    /// Which screenful this shows, if it says.
    pub fn page(&self) -> Option<u64> {
        self.page_id.or_else(|| self.children.iter().find_map(Tree::page))
    }

    /// Where an open dialog is, in this node's coordinates.
    /// The innermost node with an open dialog or tray, if there is one.
    pub fn modal_node(&self) -> Option<NodeId> {
        self.children.iter().find_map(Tree::modal_node).or(self.modal.then_some(self.id))
    }

    pub fn dialog(&self) -> Option<Rect> {
        if self.modal {
            return self.children.last().map(Tree::bounds);
        }
        self.children.iter().find_map(|c| c.dialog().map(|r| r.offset(c.offset.x, c.offset.y)))
    }

    /// Where the first node keyed `key` (as [`Element::key`] hashes it) is, in this node's
    /// coordinates, as last laid out.
    pub fn find_keyed(&self, key: u64) -> Option<Point> {
        if self.key == Some(key) {
            return Some(Point::default());
        }
        self.children.iter().find_map(|c| c.find_keyed(key).map(|p| Point::new(p.x + c.offset.x, p.y + c.offset.y)))
    }

    /// A key as [`Element::key`] hashes it.
    pub fn hash_key(key: impl Hash) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        key.hash(&mut h);
        h.finish()
    }

    /// Whether `id` is here and not behind an open dialog.
    pub fn is_live(&self, id: NodeId) -> bool {
        self.id == id || self.live_children().iter().any(|c| c.is_live(id))
    }

    /// The first node that's new and is to take focus, if it's focusable and not behind an
    /// open dialog; none of them is to any more.
    pub fn take_autofocus(&mut self) -> Option<NodeId> {
        fn clear(tree: &mut Tree) {
            tree.autofocus = false;
            tree.children.iter_mut().for_each(clear);
        }
        fn first(tree: &Tree) -> Option<NodeId> {
            if tree.autofocus && tree.focusable {
                return Some(tree.id);
            }
            tree.live_children().iter().find_map(first)
        }
        let found = first(self);
        clear(self);
        found
    }

    /// Every focusable node not behind an open dialog, in tree order.
    pub fn focusables(&self, out: &mut Vec<NodeId>) {
        if self.focusable {
            out.push(self.id);
        }
        for c in self.live_children() {
            c.focusables(out);
        }
    }

    /// The first way back not behind an open dialog: see [`Widget::back`].
    pub fn way_back(&self) -> Option<NodeId> {
        if self.back {
            return Some(self.id);
        }
        self.live_children().iter().find_map(Tree::way_back)
    }

    pub fn find(&self, id: NodeId) -> Option<&Tree> {
        if self.id == id {
            return Some(self);
        }
        self.children.iter().find_map(|c| c.find(id))
    }
}

pub struct LayoutCx<'a> {
    pub fonts: &'a mut Fonts,
    /// How much of the bottom of the screen something covers: the on-screen keyboard. A
    /// widget that would rather fit above it than be scrolled or shifted into view, as a
    /// terminal's grid would, can size itself by this.
    pub covered: i32,
}

/// Lays out a child and records its size; the caller places it.
pub fn layout_child<M: 'static>(e: &Element<M>, t: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
    let size = e.widget().layout(t, cx, c);
    t.size = size;
    size
}

pub struct PaintCx<'a> {
    pub fonts: &'a mut Fonts,
    pub focus: Option<NodeId>,
    /// Focus moved by keyboard, so it shows (like CSS's `:focus-visible`).
    pub focus_visible: bool,
    /// The focused widget holds the arrows, and keys drive the widget: see
    /// [`Widget::holds_arrows`].
    pub holding: bool,
    /// Areas marked while painting, in the frame's coordinates.
    pub(crate) marks: Vec<(Rect, crate::compositor::Kind)>,
}

impl PaintCx<'_> {
    /// The change in `rect`, painted with `p`, is feedback, sent fast and cleaned up later,
    /// as [`EventCx::feedback`] marks it, for a widget whose look changes with its props
    /// rather than with an event: a terminal showing a program's output. It only
    /// counts when the whole frame is painted, which a change of props makes it.
    pub fn feedback(&mut self, p: &Painter, rect: Rect) {
        self.marks.push((p.to_surface(rect), crate::compositor::Kind::Feedback));
    }

    pub fn shows_focus(&self, id: NodeId) -> bool {
        self.focus_visible && self.focus == Some(id)
    }

    pub fn has_focus(&self, id: NodeId) -> bool {
        self.focus == Some(id)
    }

    /// Whether `id` is focused and holds the arrows, where keys drive the widget: a board shows
    /// its cursor then. Before a key, on a touchscreen, the board doesn't.
    pub fn holds_arrows(&self, id: NodeId) -> bool {
        self.holding && self.focus == Some(id)
    }
}

pub fn paint_child<M: 'static>(e: &Element<M>, t: &Tree, cx: &mut PaintCx, p: &mut Painter) {
    let mut child = p.child(t.bounds());
    // Nothing of it would show: scrolled out of view, say.
    if child.clip().is_empty() {
        return;
    }
    e.widget().paint(t, cx, &mut child);
}

/// The requests event handling makes of the runtime.
#[derive(Default)]
pub struct Shell {
    pub now: Duration,
    pub captures: Vec<(Finger, NodeId)>,
    /// `Some(None)` to drop focus.
    pub focus: Option<Option<NodeId>>,
    pub timers: Vec<(NodeId, Duration)>,
    /// Screen areas whose change is feedback or motion, not content.
    pub hints: Vec<(Rect, Kind)>,
    /// Something changed that isn't in `hints`: paint everything. With neither, nothing
    /// changed, and nothing's laid out or painted.
    pub whole: bool,
    /// A menu to open, for this node: over this area of the screen, with these items.
    /// A menu that lets other touches through goes away without taking them.
    pub menu: Option<MenuRequest>,
    /// Whose menu is open, before this event.
    pub menu_owner: Option<NodeId>,
    /// The menu that's open is to go.
    pub close_menu: bool,
    /// The node with a selection, to tell when it's over.
    pub selecting: Option<NodeId>,
    pub clipboard: Vec<ClipboardOp>,
}

#[derive(Clone)]
pub struct MenuRequest {
    pub owner: NodeId,
    pub anchor: Rect,
    pub items: Vec<String>,
    pub kind: MenuKind,
}

/// The kind of menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuKind {
    /// A strip of actions over the item they act on, side by side if they fit. A touch
    /// the widget takes leaves it open; one that goes elsewhere closes it and carries on.
    Strip,
    /// A list of choices. A touch off it closes it and does nothing else.
    List,
}

/// A request a tree makes of the clipboard, which it doesn't hold: it's shared between trees.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardOp {
    Copy(String),
    /// Answered with [`Event::Paste`] to this node.
    Paste(NodeId),
}

pub struct EventCx<'a, M> {
    pub(crate) shell: &'a mut Shell,
    pub(crate) fonts: &'a mut Fonts,
    pub(crate) out: &'a mut Vec<M>,
    /// The widget's top-left corner on screen.
    pub(crate) origin: Point,
    /// The node the event is for, if not decided by position.
    pub(crate) target: Option<NodeId>,
    pub(crate) node: NodeId,
    pub(crate) in_scroll: bool,
}

impl<M> EventCx<'_, M> {
    pub fn publish(&mut self, msg: M) {
        self.out.push(msg);
    }

    pub fn now(&self) -> Duration {
        self.shell.now
    }

    pub fn fonts(&mut self) -> &mut Fonts {
        self.fonts
    }

    /// The finger's further touches come here, wherever they go.
    pub fn capture(&mut self, finger: Finger) {
        self.shell.captures.retain(|(f, _)| *f != finger);
        self.shell.captures.push((finger, self.node));
    }

    pub fn focus(&mut self) {
        self.shell.focus = Some(Some(self.node));
    }

    pub fn blur(&mut self) {
        self.shell.focus = Some(None);
    }

    /// Opens a menu over `anchor` (in this widget's coordinates), above it if there's
    /// room, in place of any that's open. The chosen item comes back as [`Event::Menu`].
    pub fn open_menu(&mut self, anchor: Rect, items: Vec<String>, kind: MenuKind) {
        self.shell.menu = Some(MenuRequest { owner: self.node, anchor: anchor.offset(self.origin.x, self.origin.y), items, kind });
    }

    /// Whether this widget's menu is open.
    pub fn has_menu(&self) -> bool {
        self.shell.menu_owner == Some(self.node)
    }

    /// Closes this widget's menu, if it's open.
    pub fn close_menu(&mut self) {
        self.shell.close_menu |= self.has_menu();
    }

    /// This widget has a selection: tell it with [`Event::Deselect`] when a finger comes
    /// down anywhere else.
    pub fn selecting(&mut self) {
        self.shell.selecting = Some(self.node);
    }

    pub fn copy(&mut self, text: String) {
        self.shell.clipboard.push(ClipboardOp::Copy(text));
    }

    /// Asks for the clipboard's text, which comes as [`Event::Paste`].
    pub fn paste(&mut self) {
        self.shell.clipboard.push(ClipboardOp::Paste(self.node));
    }

    /// An [`Event::Timer`] for this widget, `after` from now.
    pub fn timer(&mut self, after: Duration) {
        self.shell.timers.push((self.node, self.shell.now + after));
    }

    /// The change in `rect` (in this widget's coordinates) is feedback:
    /// shown fast, cleaned up later.
    pub fn feedback(&mut self, rect: Rect) {
        self.shell.hints.push((rect.offset(self.origin.x, self.origin.y), Kind::Feedback));
    }

    pub fn motion(&mut self, rect: Rect) {
        self.shell.hints.push((rect.offset(self.origin.x, self.origin.y), Kind::Motion));
    }

    /// Something visible changed that isn't marked as feedback or motion:
    /// the whole frame is painted again. A widget that changes how it
    /// looks while handling an event marks the change, or says so here;
    /// otherwise nothing is painted again, or only the other marked areas,
    /// and it doesn't show. A message published to a component says so by
    /// itself, as the component's view runs again.
    pub fn invalidate(&mut self) {
        self.shell.whole = true;
    }

    /// Whether a scroll container is above: presses wait a moment, in case
    /// the touch becomes a scroll.
    pub fn in_scroll(&self) -> bool {
        self.in_scroll
    }

    pub fn id(&self) -> NodeId {
        self.node
    }

    /// The node this event is aimed at, if any.
    pub fn target(&self) -> Option<NodeId> {
        self.target
    }

    /// For a widget that wraps others' messages (a component).
    pub fn with_out<N, R>(&mut self, out: &mut Vec<N>, f: impl FnOnce(&mut EventCx<N>) -> R) -> R {
        let mut cx = EventCx {
            shell: &mut *self.shell,
            fonts: &mut *self.fonts,
            out,
            origin: self.origin,
            target: self.target,
            node: self.node,
            in_scroll: self.in_scroll,
        };
        f(&mut cx)
    }
}

/// `event` translated into a child at `offset`.
fn shifted(event: &Event, offset: Point) -> Event {
    match event {
        Event::Touch(t) => Event::Touch(Touch { at: Point::new(t.at.x - offset.x, t.at.y - offset.y), ..*t }),
        e => e.clone(),
    }
}

/// Hands `event` to a child.
pub fn event_child<M: 'static>(e: &Element<M>, t: &mut Tree, cx: &mut EventCx<M>, event: &Event) -> Status {
    let (origin, node) = (cx.origin, cx.node);
    cx.origin = Point::new(origin.x + t.offset.x, origin.y + t.offset.y);
    cx.node = t.id;
    let status = e.widget().event(t, cx, &shifted(event, t.offset));
    cx.origin = origin;
    cx.node = node;
    status
}

/// The usual routing: an event aimed at a node goes down the branch that
/// holds it; a touch goes to the children under it, topmost first.
pub fn forward<M: 'static>(children: &[Element<M>], tree: &mut Tree, cx: &mut EventCx<M>, event: &Event) -> Status {
    if let Some(target) = cx.target {
        return match children.iter().zip(tree.children.iter_mut()).find(|(_, t)| t.contains(target)) {
            Some((e, t)) => event_child(e, t, cx, event),
            None => Status::Ignored,
        };
    }
    let Event::Touch(touch) = event else { return Status::Ignored };
    for (e, t) in children.iter().zip(tree.children.iter_mut()).rev() {
        if t.bounds().contains(touch.at) && event_child(e, t, cx, event) == Status::Handled {
            return Status::Handled;
        }
    }
    Status::Ignored
}

/// Whether `event` is aimed at this very widget (not a descendant).
pub fn for_me<M>(cx: &EventCx<M>) -> bool {
    cx.target.is_none_or(|t| t == cx.node)
}

pub struct PollCx<'a, 'w, M> {
    pub(crate) task: &'a mut std::task::Context<'w>,
    pub(crate) out: &'a mut Vec<M>,
    /// Whether anything changed, so the screen needs another look.
    pub(crate) changed: &'a mut bool,
}

impl<'w, M> PollCx<'_, 'w, M> {
    pub fn with_out<N, R>(&mut self, out: &mut Vec<N>, f: impl FnOnce(&mut PollCx<N>) -> R) -> R {
        let mut cx = PollCx { task: &mut *self.task, out, changed: &mut *self.changed };
        f(&mut cx)
    }
}

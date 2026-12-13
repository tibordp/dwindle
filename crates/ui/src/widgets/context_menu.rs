//! A long press on anything for a menu, or for a message of its own ([`on_long_press`]). The
//! widget inside goes on working as usual, and loses the touch once the long press is
//! recognised, so a button under the finger doesn't fire when it lifts. Text that can be
//! selected has a long press of its own, so selectable text doesn't go in one of these. With keys, holding
//! Enter on the focused widget inside is the long press.

use std::any::Any;
use std::time::Duration;

use crate::geom::{Point, Rect};
use crate::input::{Touch, TouchPhase};
use crate::widget::{Constraints, Element, Event, EventCx, LayoutCx, MenuKind, Size, Status, Tree, Widget, for_me, forward, layout_child};
use crate::widgets::layout::SLOP;
use crate::widgets::select::LONG_PRESS;

pub struct ContextMenu<M> {
    child: [Element<M>; 1],
    items: Vec<(String, M)>,
    /// Sent by a long press in place of a menu.
    held: Option<M>,
}

pub fn context_menu<M: 'static>(child: impl Into<Element<M>>) -> ContextMenu<M> {
    ContextMenu { child: [child.into()], items: Vec::new(), held: None }
}

/// `msg` at a long press on `child`, which a tap goes on working on as usual.
pub fn on_long_press<M: 'static>(child: impl Into<Element<M>>, msg: M) -> ContextMenu<M> {
    ContextMenu { child: [child.into()], items: Vec::new(), held: Some(msg) }
}

impl<M: 'static> ContextMenu<M> {
    pub fn item(mut self, label: impl Into<String>, msg: M) -> Self {
        self.items.push((label.into(), msg));
        self
    }
}

/// Whether `tree` is a context menu's, for Enter held inside.
pub fn is_context_menu(tree: &Tree) -> bool {
    tree.state.is::<Hold>()
}

#[derive(Default)]
struct Hold {
    finger: Option<u32>,
    start: Point,
    down_at: Duration,
    armed: bool,
}

impl<M: Clone + Send + 'static> Widget<M> for ContextMenu<M> {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(Hold::default())
    }

    fn children(&self) -> &[Element<M>] {
        &self.child
    }

    fn flex(&self) -> u32 {
        self.child[0].widget().flex()
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let size = layout_child(&self.child[0], &mut tree.children[0], cx, c);
        tree.children[0].offset = Point::default();
        c.constrain(size)
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<M>, event: &Event) -> Status {
        let ours = for_me(cx);
        let bounds = Rect::new(0, 0, tree.size.w, tree.size.h);
        match *event {
            Event::Touch(Touch { finger, at, phase: TouchPhase::Down }) if cx.target.is_none() && bounds.contains(at) && (!self.items.is_empty() || self.held.is_some()) => {
                *tree.state_mut() = Hold { finger: Some(finger), start: at, down_at: cx.now(), armed: true };
                cx.timer(LONG_PRESS);
                if forward(&self.child, tree, cx, event) == Status::Ignored {
                    cx.capture(finger);
                }
                return Status::Handled;
            }
            Event::Touch(Touch { finger, at, phase: TouchPhase::Move }) => {
                let s: &mut Hold = tree.state_mut();
                if s.finger == Some(finger) && ((at.x - s.start.x).abs() > SLOP || (at.y - s.start.y).abs() > SLOP) {
                    s.armed = false;
                }
            }
            Event::Touch(Touch { finger, phase: TouchPhase::Up, .. }) => {
                let s: &mut Hold = tree.state_mut();
                if s.finger == Some(finger) {
                    *s = Hold::default();
                }
            }
            Event::Cancel(finger) => {
                let s: &mut Hold = tree.state_mut();
                if s.finger == Some(finger) {
                    *s = Hold::default();
                    cx.close_menu();
                }
            }
            Event::Timer if ours => {
                let now = cx.now();
                let s: &mut Hold = tree.state_mut();
                let due = s.armed && now.saturating_sub(s.down_at) >= LONG_PRESS;
                if let (true, Some(finger)) = (due, s.finger) {
                    s.armed = false;
                    let start = s.start;
                    // The widget that has the finger is told it's gone, and this has it instead.
                    let held = cx.shell.captures.iter().find(|(f, _)| *f == finger).map(|(_, n)| *n);
                    if let Some(node) = held.filter(|n| *n != cx.node) {
                        let target = cx.target.replace(node);
                        forward(&self.child, tree, cx, &Event::Cancel(finger));
                        cx.target = target;
                    }
                    cx.capture(finger);
                    match &self.held {
                        Some(msg) => cx.publish(msg.clone()),
                        None => {
                            let labels = self.items.iter().map(|(label, _)| label.clone()).collect();
                            cx.open_menu(Rect::new(start.x, start.y, 0, 0), labels, MenuKind::List);
                        }
                    }
                }
                return Status::Handled;
            }
            Event::Hold if ours && (!self.items.is_empty() || self.held.is_some()) => {
                match &self.held {
                    Some(msg) => cx.publish(msg.clone()),
                    None => {
                        let labels = self.items.iter().map(|(label, _)| label.clone()).collect();
                        cx.open_menu(Rect::new(tree.size.w / 2, tree.size.h / 2, 0, 0), labels, MenuKind::List);
                    }
                }
                return Status::Handled;
            }
            Event::Menu(i) if ours => {
                if let Some((_, msg)) = self.items.get(i) {
                    cx.publish(msg.clone());
                }
                return Status::Handled;
            }
            _ => {}
        }
        let status = forward(&self.child, tree, cx, event);
        // A finger this wrapper captured is its own. Nothing else aimed at the wrapper is, such
        // as a key on its way up from the focused widget inside, which goes on to the ancestors.
        if ours && matches!(event, Event::Touch(_) | Event::Cancel(_)) { Status::Handled } else { status }
    }
}

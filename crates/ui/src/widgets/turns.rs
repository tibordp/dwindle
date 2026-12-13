//! What the page buttons turn to on a screen that has pages of its own, other than a scroll
//! container's: the month before or after, the previous or next track, a document's pages.
//! `turns` goes around the content those pages are of, and a page key that nothing inside
//! takes, such as a scroll container at its end, sends one of its two messages. With nothing
//! focused, the page keys come to the first scroll container or `turns` on the screen.

use std::any::Any;

use crate::input::{Key, KeyState};
use crate::widget::{Constraints, Element, Event, EventCx, LayoutCx, Size, Status, Tree, Widget, forward, layout_child};

/// `content`, whose page keys send `back` (Page Up, the page-back button) and `forward`
/// (Page Down, the page-forward button).
pub fn turns<M: Clone + Send + 'static>(content: impl Into<Element<M>>, back: M, forward: M) -> Turns<M> {
    Turns { child: [content.into()], back, forward }
}

pub struct Turns<M> {
    child: [Element<M>; 1],
    back: M,
    forward: M,
}

/// Marks a `turns` in the tree, for the page keys that come with nothing focused.
struct TurnsState;

/// Whether `tree` is a `turns`'.
pub fn is_turns(tree: &Tree) -> bool {
    tree.state.is::<TurnsState>()
}

impl<M: Clone + Send + 'static> Widget<M> for Turns<M> {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(TurnsState)
    }

    fn children(&self) -> &[Element<M>] {
        &self.child
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        layout_child(&self.child[0], &mut tree.children[0], cx, c)
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<M>, event: &Event) -> Status {
        match event {
            Event::Key(k) if cx.target() == Some(tree.id) && k.state == KeyState::Pressed && matches!(k.key, Key::PageUp | Key::PageDown) => {
                cx.publish(if k.key == Key::PageUp { self.back.clone() } else { self.forward.clone() });
                Status::Handled
            }
            _ => forward(&self.child, tree, cx, event),
        }
    }
}

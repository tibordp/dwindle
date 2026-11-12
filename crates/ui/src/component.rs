//! Components: widgets made of other widgets that keep their own state and
//! behaviour. The value built in a parent's view is the component's props;
//! its [`Component::State`] lives in the retained tree at its position and
//! persists across renders. Its own messages go to its own `update`, and
//! only the outputs it [`Update::emit`]s reach the parent. When it leaves the
//! tree, its state and its tasks go with it.
//!
//! The app itself is a component that emits nothing.

use std::any::Any;
use std::future::Future;
use std::pin::Pin;
use std::task::Poll;

use crate::surface::Painter;
pub use crate::widget::Phase;
use crate::widget::{Constraints, Element, Event, EventCx, LayoutCx, PaintCx, PollCx, Size, Status, Tree, Widget, event_child, layout_child, paint_child};

type Job<M> = Pin<Box<dyn Future<Output = M> + Send>>;

/// Asynchronous work whose result comes back as a message.
pub struct Task<M> {
    jobs: Vec<Job<M>>,
}

impl<M> Task<M> {
    pub fn none() -> Task<M> {
        Task { jobs: Vec::new() }
    }

    pub fn future(f: impl Future<Output = M> + Send + 'static) -> Task<M> {
        Task { jobs: vec![Box::pin(f)] }
    }

    /// Several at once.
    pub fn batch(tasks: impl IntoIterator<Item = Task<M>>) -> Task<M> {
        Task { jobs: tasks.into_iter().flat_map(|t| t.jobs).collect() }
    }
}

/// The result of handling a message: work to start, and outputs for the
/// parent.
pub struct Update<M, O> {
    task: Task<M>,
    out: Vec<O>,
}

impl<M, O> Update<M, O> {
    pub fn none() -> Update<M, O> {
        Update { task: Task::none(), out: Vec::new() }
    }

    pub fn task(task: Task<M>) -> Update<M, O> {
        Update { task, out: Vec::new() }
    }

    pub fn emit(out: O) -> Update<M, O> {
        Update { task: Task::none(), out: vec![out] }
    }
}

/// Components run in an app's tokio task, so everything about them is
/// `Send`.
pub trait Component: Send + 'static {
    type State: Default + Send + 'static;
    type Msg: Send + 'static;
    /// The messages it sends its parent: the parent's message type.
    type Out: Send + 'static;

    /// When it first appears.
    fn mount(&self, _state: &mut Self::State) -> Task<Self::Msg> {
        Task::none()
    }

    fn update(&self, state: &mut Self::State, msg: Self::Msg) -> Update<Self::Msg, Self::Out>;

    /// When the tree's [`Phase`] changes.
    fn phase(&self, _state: &mut Self::State, _phase: Phase) -> Update<Self::Msg, Self::Out> {
        Update::none()
    }

    fn view(&self, state: &Self::State) -> Element<Self::Msg>;
}

pub fn component<C: Component>(c: C) -> Element<C::Out> {
    Element::new(Wrapper(c))
}

struct Wrapper<C>(C);

struct Live<C: Component> {
    state: C::State,
    view: Option<Element<C::Msg>>,
    jobs: Vec<Job<C::Msg>>,
    mounted: bool,
}

/// A component's own state, if `tree` is that component's node.
#[cfg(test)]
pub(crate) fn state_of<C: Component>(tree: &Tree) -> Option<&C::State> {
    tree.state.downcast_ref::<Live<C>>().map(|l| &l.state)
}

fn live<C: Component>(tree: &mut Tree) -> &mut Live<C> {
    tree.state.downcast_mut().expect("component state")
}

impl<C: Component> Wrapper<C> {
    /// Handles messages from its subtree or its tasks; returns whether
    /// anything was handled, re-rendering if so.
    fn handle(&self, tree: &mut Tree, msgs: Vec<C::Msg>, out: &mut Vec<C::Out>) -> bool {
        if msgs.is_empty() {
            return false;
        }
        let l = live::<C>(tree);
        for msg in msgs {
            let u = self.0.update(&mut l.state, msg);
            l.jobs.extend(u.task.jobs);
            out.extend(u.out);
        }
        self.render(tree);
        true
    }

    fn render(&self, tree: &mut Tree) {
        let l: &mut Live<C> = tree.state.downcast_mut().expect("component state");
        let view = self.0.view(&l.state);
        match tree.children.first_mut() {
            Some(child) => child.diff(&view),
            None => tree.children.push(Tree::new(&view)),
        }
        let l: &mut Live<C> = tree.state.downcast_mut().expect("component state");
        l.view = Some(view);
    }
}

impl<C: Component> Widget<C::Out> for Wrapper<C> {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(Live::<C> { state: C::State::default(), view: None, jobs: Vec::new(), mounted: false })
    }

    fn diff(&self, tree: &mut Tree) {
        let l = live::<C>(tree);
        if !l.mounted {
            l.mounted = true;
            let task = self.0.mount(&mut l.state);
            l.jobs.extend(task.jobs);
        }
        self.render(tree);
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let Tree { state, children, .. } = tree;
        let l: &Live<C> = state.downcast_ref().expect("component state");
        match (l.view.as_ref(), children.first_mut()) {
            (Some(view), Some(child)) => layout_child(view, child, cx, c),
            _ => c.min,
        }
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let l: &Live<C> = tree.state();
        if let (Some(view), Some(child)) = (l.view.as_ref(), tree.children.first()) {
            paint_child(view, child, cx, p);
        }
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<C::Out>, event: &Event) -> Status {
        let mut msgs = Vec::new();
        let status = {
            let Tree { state, children, .. } = &mut *tree;
            let l: &Live<C> = state.downcast_ref().expect("component state");
            match (l.view.as_ref(), children.first_mut()) {
                (Some(view), Some(child)) => cx.with_out(&mut msgs, |inner| event_child(view, child, inner, event)),
                _ => Status::Ignored,
            }
        };
        if self.handle(tree, msgs, cx.out) {
            // Its view changed, anywhere.
            cx.invalidate();
        }
        status
    }

    fn phase(&self, tree: &mut Tree, cx: &mut PollCx<C::Out>, phase: Phase) {
        let l = live::<C>(tree);
        let u = self.0.phase(&mut l.state, phase);
        l.jobs.extend(u.task.jobs);
        cx.out.extend(u.out);
        self.render(tree);
        *cx.changed = true;
        let mut msgs = Vec::new();
        {
            let Tree { state, children, .. } = &mut *tree;
            let l: &Live<C> = state.downcast_ref().expect("component state");
            if let (Some(view), Some(child)) = (l.view.as_ref(), children.first_mut()) {
                cx.with_out(&mut msgs, |inner| view.widget().phase(child, inner, phase));
            }
        }
        self.handle(tree, msgs, cx.out);
    }

    fn poll(&self, tree: &mut Tree, cx: &mut PollCx<C::Out>) {
        // Its own tasks first.
        let mut msgs = Vec::new();
        live::<C>(tree).jobs.retain_mut(|job| match job.as_mut().poll(cx.task) {
            Poll::Ready(msg) => {
                msgs.push(msg);
                false
            }
            Poll::Pending => true,
        });
        // Then its subtree's, whose messages are its own too.
        {
            let Tree { state, children, .. } = &mut *tree;
            let l: &Live<C> = state.downcast_ref().expect("component state");
            if let (Some(view), Some(child)) = (l.view.as_ref(), children.first_mut()) {
                cx.with_out(&mut msgs, |inner| view.widget().poll(child, inner));
            }
        }
        if self.handle(tree, msgs, cx.out) {
            *cx.changed = true;
        }
    }
}

//! Modal dialogs: a box in the middle of the screen with an optional title,
//! some text and a set of buttons, and nothing behind it answers until it
//! closes. It belongs to the app: `modal` goes at the root of a view, and the
//! app's state says whether there's a dialog. Its buttons send messages like
//! any other, and the app closes it by handling them.

use crate::geom::{Point, Rect};
use crate::input::TouchPhase;
use crate::surface::Painter;
use crate::text::{FontClass, TextStyle};
use crate::theme;
use crate::widget::{
    Constraints, Element, Event, EventCx, LayoutCx, PaintCx, Size, Status, Tree, UNBOUNDED, Widget, event_child, forward,
    layout_child, paint_child,
};
use crate::widgets::{button, column, text};

/// As wide as a dialog gets.
const WIDTH: i32 = 860;
/// Paper around the box, to set it off from the screen behind.
const MARGIN: i32 = theme::SPACE_S;

/// A dialog's text and buttons.
pub struct Dialog<M> {
    title: Option<String>,
    body: String,
    buttons: Vec<Element<M>>,
}

pub fn dialog<M: Clone + Send + 'static>(body: impl Into<String>) -> Dialog<M> {
    Dialog { title: None, body: body.into(), buttons: Vec::new() }
}

impl<M: Clone + Send + 'static> Dialog<M> {
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn button(mut self, label: impl Into<String>, msg: M) -> Self {
        self.buttons.push(button(label).on_press(msg).into());
        self
    }

    /// Filled, for the main action.
    pub fn primary(mut self, label: impl Into<String>, msg: M) -> Self {
        self.buttons.push(button(label).primary().on_press(msg).into());
        self
    }

    fn into_element(self) -> Element<M> {
        let mut parts: Vec<Element<M>> = Vec::new();
        if let Some(title) = self.title {
            parts.push(text(title).style(TextStyle::new(FontClass::Sans, theme::LARGE).bold()).into());
        }
        parts.push(text(self.body).into());
        if !self.buttons.is_empty() {
            parts.push(Element::new(Buttons { buttons: self.buttons }));
        }
        Element::new(Panel { child: [column(parts).spacing(theme::SPACE_M).padding(theme::SPACE_L).into()] })
    }
}

/// A dialog with nothing behind it, filling the space it's given: for one in a
/// layer of its own.
impl<M: Clone + Send + 'static> From<Dialog<M>> for Element<M> {
    fn from(d: Dialog<M>) -> Element<M> {
        d.into_element()
    }
}

/// `content`, and over it `dialog` if there is one.
pub fn modal<M: Clone + Send + 'static>(content: impl Into<Element<M>>, dialog: Option<Dialog<M>>) -> Modal<M> {
    let mut children = vec![content.into()];
    children.extend(dialog.map(Dialog::into_element));
    Modal { children }
}

pub struct Modal<M> {
    /// The content, and the dialog if there is one.
    children: Vec<Element<M>>,
}

impl<M: 'static> Widget<M> for Modal<M> {
    fn children(&self) -> &[Element<M>] {
        &self.children
    }

    fn modal(&self) -> bool {
        self.children.len() > 1
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let size = c.constrain(c.max);
        layout_child(&self.children[0], &mut tree.children[0], cx, Constraints::tight(size));
        if let Some(dialog) = self.children.get(1) {
            let w = WIDTH.min(size.w - 2 * theme::SPACE_L);
            let c = Constraints { min: Size::new(w, 0), max: Size::new(w, size.h - 2 * theme::SPACE_L) };
            let box_size = layout_child(dialog, &mut tree.children[1], cx, c);
            tree.children[1].offset = Point::new((size.w - box_size.w) / 2, (size.h - box_size.h) / 2);
        }
        size
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<M>, event: &Event) -> Status {
        let Some(dialog) = self.children.get(1) else {
            return forward(&self.children, tree, cx, event);
        };
        match (cx.target(), event) {
            // A finger that went down before the dialog opened: it's over
            // for the control it was holding, which mustn't fire.
            (Some(t), Event::Touch(touch)) if tree.children[0].contains(t) => match touch.phase {
                TouchPhase::Up => forward(&self.children, tree, cx, &Event::Cancel(touch.finger)),
                _ => Status::Handled,
            },
            (Some(t), Event::Key(_)) if tree.children[0].contains(t) => Status::Ignored,
            (Some(_), _) => forward(&self.children, tree, cx, event),
            (None, Event::Touch(touch)) => {
                if tree.children[1].bounds().contains(touch.at) {
                    event_child(dialog, &mut tree.children[1], cx, event);
                }
                // Nothing behind it answers.
                Status::Handled
            }
            (None, _) => Status::Ignored,
        }
    }
}

/// The box a dialog is drawn in.
struct Panel<M> {
    child: [Element<M>; 1],
}

impl<M: 'static> Widget<M> for Panel<M> {
    fn children(&self) -> &[Element<M>] {
        &self.child
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        tree.children[0].offset = Point::new(MARGIN, MARGIN);
        let inner = layout_child(&self.child[0], &mut tree.children[0], cx, c.shrink(2 * MARGIN, 2 * MARGIN));
        c.constrain(Size::new(inner.w + 2 * MARGIN, inner.h + 2 * MARGIN))
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let r = Rect::new(0, 0, tree.size.w, tree.size.h);
        p.fill_rect(r, theme::PAPER);
        p.stroke_rounded(r.inset(MARGIN), theme::RADIUS, theme::FOCUS, theme::INK);
        paint_child(&self.child[0], &tree.children[0], cx, p);
    }
}

/// A dialog's buttons: side by side and equally wide if their labels fit,
/// one under another otherwise.
struct Buttons<M> {
    buttons: Vec<Element<M>>,
}

impl<M: 'static> Widget<M> for Buttons<M> {
    fn children(&self) -> &[Element<M>] {
        &self.buttons
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let w = c.max.w;
        let n = self.buttons.len() as i32;
        let gap = theme::SPACE_S;
        let mut widest = 0;
        for (e, t) in self.buttons.iter().zip(tree.children.iter_mut()) {
            widest = widest.max(layout_child(e, t, cx, Constraints::loose(Size::new(UNBOUNDED, UNBOUNDED))).w);
        }
        let across = widest * n + gap * (n - 1) <= w;
        let each = if across { (w - gap * (n - 1)) / n } else { w };
        let at_width = Constraints { min: Size::new(each, 0), max: Size::new(each, UNBOUNDED) };
        let (mut x, mut y, mut h) = (0, 0, 0);
        for (e, t) in self.buttons.iter().zip(tree.children.iter_mut()) {
            let s = layout_child(e, t, cx, at_width);
            t.offset = Point::new(x, y);
            h = h.max(y + s.h);
            if across {
                x += each + gap;
            } else {
                y += s.h + gap;
            }
        }
        c.constrain(Size::new(w, h))
    }
}

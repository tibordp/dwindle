//! A tray: a panel along the bottom of the screen, over the rest, as the on-screen keyboard
//! is, for something that goes with the screen's content, such as a folder's apps. A tray is
//! as tall as its content, on paper with a line along its top. While a tray is up, nothing
//! behind it answers, and a tap anywhere else sends the message [`Tray::on_dismiss`] gives, for the
//! app to put the tray away by. Like a dialog, a tray belongs to the app: `tray` goes at the
//! root of a view, and the app's state says whether there's one up.

use crate::geom::{Point, Rect};
use crate::input::{Key, KeyState, TouchPhase};
use crate::surface::Painter;
use crate::theme;
use crate::widget::{Constraints, Element, Event, EventCx, LayoutCx, PaintCx, Size, Status, Tree, Widget, event_child, forward, layout_child, paint_child};

/// `content`, and along the bottom over it `over` if there is one.
pub fn tray<M: Clone + Send + 'static>(content: impl Into<Element<M>>, over: Option<Element<M>>) -> Tray<M> {
    let mut children = vec![content.into()];
    children.extend(over.map(|over| Element::new(Frame { child: [over] })));
    Tray { children, on_dismiss: None }
}

pub struct Tray<M> {
    /// The content, and the tray's frame if there is one.
    children: Vec<Element<M>>,
    on_dismiss: Option<M>,
}

impl<M> Tray<M> {
    /// Sent when a finger goes down anywhere but on the tray.
    pub fn on_dismiss(mut self, msg: M) -> Self {
        self.on_dismiss = Some(msg);
        self
    }
}

impl<M: Clone + Send + 'static> Widget<M> for Tray<M> {
    fn children(&self) -> &[Element<M>] {
        &self.children
    }

    fn modal(&self) -> bool {
        self.children.len() > 1
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let size = c.constrain(c.max);
        layout_child(&self.children[0], &mut tree.children[0], cx, Constraints::tight(size));
        if let Some(frame) = self.children.get(1) {
            let c = Constraints { min: Size::new(size.w, 0), max: size };
            let h = layout_child(frame, &mut tree.children[1], cx, c).h;
            tree.children[1].offset = Point::new(0, size.h - h);
        }
        size
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<M>, event: &Event) -> Status {
        let Some(frame) = self.children.get(1) else {
            return forward(&self.children, tree, cx, event);
        };
        match (cx.target(), event) {
            // A finger that went down before the tray came up: it's over for the control it was
            // holding, which mustn't fire.
            (Some(t), Event::Touch(touch)) if tree.children[0].contains(t) => match touch.phase {
                TouchPhase::Up => forward(&self.children, tree, cx, &Event::Cancel(touch.finger)),
                _ => Status::Handled,
            },
            (Some(t), Event::Key(_)) if tree.children[0].contains(t) => Status::Ignored,
            // Back, with nothing in the tray taking it, puts the tray away.
            (Some(t), Event::Key(k)) if t == tree.id && k.key == Key::Escape && k.state == KeyState::Pressed && self.on_dismiss.is_some() => {
                cx.publish(self.on_dismiss.clone().unwrap());
                Status::Handled
            }
            (Some(_), _) => forward(&self.children, tree, cx, event),
            (None, Event::Touch(touch)) => {
                if tree.children[1].bounds().contains(touch.at) {
                    event_child(frame, &mut tree.children[1], cx, event);
                } else if touch.phase == TouchPhase::Down
                    && let Some(msg) = &self.on_dismiss
                {
                    cx.publish(msg.clone());
                }
                // Nothing behind it answers.
                Status::Handled
            }
            (None, _) => Status::Ignored,
        }
    }
}

/// The frame a tray's contents are drawn in: paper, with room round them and a line along the top.
struct Frame<M> {
    child: [Element<M>; 1],
}

impl<M: 'static> Widget<M> for Frame<M> {
    fn children(&self) -> &[Element<M>] {
        &self.child
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let pad = theme::SPACE_M;
        tree.children[0].offset = Point::new(pad, theme::BORDER + pad);
        let inner = layout_child(&self.child[0], &mut tree.children[0], cx, c.shrink(2 * pad, theme::BORDER + 2 * pad));
        c.constrain(Size::new(inner.w + 2 * pad, inner.h + theme::BORDER + 2 * pad))
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let r = Rect::new(0, 0, tree.size.w, tree.size.h);
        p.fill_rect(r, theme::PAPER);
        p.fill_rect(Rect::new(0, 0, r.w, theme::BORDER), theme::INK);
        paint_child(&self.child[0], &tree.children[0], cx, p);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::input::Touch;
    use crate::runtime::Ui;
    use crate::widgets::{button, column, space};

    fn tap(ui: &mut Ui<u32>, x: i32, y: i32) {
        for phase in [TouchPhase::Down, TouchPhase::Up] {
            ui.touch(Touch { finger: 0, at: Point::new(x, y), phase }, Duration::ZERO);
        }
        ui.tick(Duration::from_secs(1));
    }

    /// A button at the top and one at the bottom, and a tray with a button in it, up or not.
    fn screen(up: bool) -> Ui<u32> {
        let content = column([button("Top").on_press(1).into(), space(0, 600).into(), button("Bottom").on_press(2).into()]);
        let over = up.then(|| button("In the tray").on_press(3).into());
        let mut ui = Ui::new(tray(content, over).on_dismiss(4).into(), 600, 800);
        ui.render();
        ui
    }

    #[test]
    fn a_tray_sits_along_the_bottom_on_paper_with_a_line_along_its_top() {
        let mut ui = screen(true);
        let frame = ui.frame();
        let top = (0..800).find(|&y| (0..600).all(|x| frame.get(x, y) == theme::INK)).expect("a line across");
        // As tall as the button in it, the room round it and the line.
        assert_eq!(top, 800 - theme::TOUCH - 2 * theme::SPACE_M - theme::BORDER);
        tap(&mut ui, 60, 800 - theme::SPACE_M - theme::TOUCH / 2);
        assert_eq!(ui.output(), [3]);
    }

    #[test]
    fn a_tap_anywhere_else_says_to_put_it_away_and_reaches_nothing_behind() {
        let mut ui = screen(true);
        tap(&mut ui, 50, 30);
        assert_eq!(ui.output(), [4]);
        let mut ui = screen(false);
        tap(&mut ui, 50, 30);
        assert_eq!(ui.output(), [1]);
    }
}

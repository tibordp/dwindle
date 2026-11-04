//! A list of things and what they are, closer together than list items: labels in a column
//! as wide as the longest, values beside them, to select and copy.

use crate::geom::Point;
use crate::text::TextStyle;
use crate::theme;
use crate::widget::{Constraints, Element, LayoutCx, Size, Tree, UNBOUNDED, Widget, layout_child};
use crate::widgets::controls::text;

/// Each value keeps to one line, ending in "…" if it's cut, so what's under it stays put
/// whatever it says.
pub struct Facts<M> {
    /// A label, then its value, and so on.
    children: Vec<Element<M>>,
}

pub fn facts<M: 'static>(rows: impl IntoIterator<Item = (impl Into<String>, impl Into<String>)>) -> Facts<M> {
    let quiet = TextStyle { grey: theme::DARK, ..theme::body() };
    let children = rows.into_iter().flat_map(|(label, value)| -> [Element<M>; 2] {
        [text(label).style(quiet).lines(1).into(), text(value).lines(1).selectable().into()]
    });
    Facts { children: children.collect() }
}

impl<M: 'static> Widget<M> for Facts<M> {
    fn children(&self) -> &[Element<M>] {
        &self.children
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let tall = Size::new(c.max.w, UNBOUNDED);
        let mut labels = 0;
        for (e, t) in self.children.iter().zip(tree.children.iter_mut()).step_by(2) {
            labels = labels.max(layout_child(e, t, cx, Constraints::loose(tall)).w);
        }
        let at = labels + theme::SPACE_M;
        let rest = Constraints::loose(Size::new((c.max.w - at).max(0), UNBOUNDED));
        let mut y = 0;
        let mut widest = 0;
        for (pair, trees) in self.children.chunks(2).zip(tree.children.chunks_mut(2)) {
            let [_, value] = pair else { continue };
            let [label_tree, value_tree] = trees else { continue };
            let size = layout_child(value, value_tree, cx, rest);
            label_tree.offset = Point::new(0, y);
            value_tree.offset = Point::new(at, y);
            widest = widest.max(at + size.w);
            y += size.h.max(label_tree.size.h) + theme::SPACE_XS;
        }
        c.constrain(Size::new(if c.bounded_width().is_some() { c.max.w } else { widest }, (y - theme::SPACE_XS).max(0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::Ui;

    /// The screen for `rows`, below the first row.
    fn second_row_on(rows: [(&str, &str); 2]) -> Vec<u8> {
        let list: Facts<()> = facts(rows);
        let mut ui = Ui::new(list.into(), 800, 400);
        ui.render();
        let frame = ui.frame();
        (60..400).flat_map(|y| (0..800).map(move |x| (x, y))).map(|(x, y)| frame.get(x, y)).collect()
    }

    #[test]
    fn a_long_value_keeps_to_its_line() {
        let long = "a value far too long to fit on one line of this list, however it might be cut, and then some";
        assert_eq!(second_row_on([("A", "short"), ("B", "x")]), second_row_on([("A", long), ("B", "x")]));
    }

    #[test]
    fn it_takes_as_much_height_as_its_rows() {
        let one: Facts<()> = facts([("A", "x")]);
        let mut ui = Ui::new(one.into(), 800, 400);
        ui.render();
        assert!((0..800).any(|x| (0..60).any(|y| ui.frame().get(x, y) != theme::PAPER)), "the row is at the top");
    }
}

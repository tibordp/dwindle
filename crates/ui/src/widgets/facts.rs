//! A list of things and what they are, closer together than list items: labels in a column
//! as wide as the longest, values beside them, to select and copy. A row can be stacked
//! instead, with its value under its label at the full width, for one too long to fit
//! beside it, like an IPv6 address.

use crate::geom::Point;
use crate::text::TextStyle;
use crate::theme;
use crate::widget::{Constraints, Element, LayoutCx, Size, Tree, UNBOUNDED, Widget, layout_child};
use crate::widgets::controls::text;

/// Each value keeps to one line, ending in "…" if it's cut, so what's under it stays put
/// whatever it says. A stacked one keeps to the lines it has, one for each in it.
pub struct Facts<M> {
    /// A label, then its value, and so on.
    children: Vec<Element<M>>,
    rows: Vec<(String, String)>,
    stacked: Vec<bool>,
}

pub fn facts<M: 'static>(rows: impl IntoIterator<Item = (impl Into<String>, impl Into<String>)>) -> Facts<M> {
    let rows: Vec<(String, String)> = rows.into_iter().map(|(label, value)| (label.into(), value.into())).collect();
    let stacked = vec![false; rows.len()];
    Facts { children: children(&rows, &stacked), rows, stacked }
}

fn children<M: 'static>(rows: &[(String, String)], stacked: &[bool]) -> Vec<Element<M>> {
    let quiet = TextStyle { grey: theme::DARK, ..theme::body() };
    rows.iter()
        .zip(stacked)
        .flat_map(|((label, value), &stacked)| -> [Element<M>; 2] {
            let lines = if stacked { value.lines().count().max(1) } else { 1 };
            [text(label.clone()).style(quiet).lines(1).into(), text(value.clone()).lines(lines).selectable().into()]
        })
        .collect()
}

impl<M: 'static> Facts<M> {
    /// The rows with these labels have their values under them, a line for each line in them.
    pub fn stacked(mut self, labels: &[&str]) -> Facts<M> {
        self.stacked = self.rows.iter().map(|(label, _)| labels.contains(&label.as_str())).collect();
        self.children = children(&self.rows, &self.stacked);
        self
    }
}

impl<M: 'static> Widget<M> for Facts<M> {
    fn children(&self) -> &[Element<M>] {
        &self.children
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let tall = Size::new(c.max.w, UNBOUNDED);
        let mut labels = 0;
        for ((e, t), &stacked) in self.children.iter().zip(tree.children.iter_mut()).step_by(2).zip(&self.stacked) {
            let width = layout_child(e, t, cx, Constraints::loose(tall)).w;
            if !stacked {
                labels = labels.max(width);
            }
        }
        let at = labels + theme::SPACE_M;
        let rest = Constraints::loose(Size::new((c.max.w - at).max(0), UNBOUNDED));
        // Set in a little, so as not to read as a label.
        let indent = theme::SPACE_M;
        let whole = Constraints::loose(Size::new((c.max.w - indent).max(0), UNBOUNDED));
        let mut y = 0;
        let mut widest = 0;
        for ((pair, trees), &stacked) in self.children.chunks(2).zip(tree.children.chunks_mut(2)).zip(&self.stacked) {
            let [_, value] = pair else { continue };
            let [label_tree, value_tree] = trees else { continue };
            label_tree.offset = Point::new(0, y);
            if stacked {
                let size = layout_child(value, value_tree, cx, whole);
                value_tree.offset = Point::new(indent, y + label_tree.size.h);
                widest = widest.max(indent + size.w);
                y += label_tree.size.h + size.h + theme::SPACE_XS;
            } else {
                let size = layout_child(value, value_tree, cx, rest);
                value_tree.offset = Point::new(at, y);
                widest = widest.max(at + size.w);
                y += size.h.max(label_tree.size.h) + theme::SPACE_XS;
            }
        }
        c.constrain(Size::new(if c.bounded_width().is_some() { c.max.w } else { widest }, (y - theme::SPACE_XS).max(0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::Ui;
    use crate::widgets::column;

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
    fn a_stacked_row_takes_a_line_for_its_label_and_one_for_each_of_its_value() {
        let height = |list: Facts<()>| {
            let mut ui = Ui::new(column([list.into(), crate::widgets::space(0, 0).into()]).into(), 800, 600);
            ui.render();
            let frame = ui.frame();
            (0..600).rev().find(|&y| (0..800).any(|x| frame.get(x, y) != theme::PAPER)).unwrap_or(0)
        };
        let flat = height(facts([("A", "x"), ("B", "y")]));
        let stacked = height(facts([("A", "x"), ("B", "one\ntwo")]).stacked(&["B"]));
        assert!(stacked > flat + 40, "{stacked} isn't well below {flat}");
    }

    #[test]
    fn it_takes_as_much_height_as_its_rows() {
        let one: Facts<()> = facts([("A", "x")]);
        let mut ui = Ui::new(one.into(), 800, 400);
        ui.render();
        assert!((0..800).any(|x| (0..60).any(|y| ui.frame().get(x, y) != theme::PAPER)), "the row is at the top");
    }
}

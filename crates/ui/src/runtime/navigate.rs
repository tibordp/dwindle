//! Moving focus by direction, for arrow keys and arrow buttons: from the focused widget to the
//! nearest focusable one that way, as a finger would move across the screen, and round to the
//! other end of the row or column from its last widget.

use crate::geom::Rect;
use crate::widget::NodeId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Direction {
    Up,
    Down,
    Left,
    Right,
}

/// How far `to` is from `from`, going `dir`: `None` if `to` isn't that way at all. A widget
/// level with the focused one, whose edges overlap the focused one's across the way of travel,
/// is always nearer than one that isn't, however far: down from a button goes to the button
/// below rather than to one diagonally closer.
fn distance(from: Rect, to: Rect, dir: Direction) -> Option<(bool, i64)> {
    // Along the way of travel: from the edge `from` leaves by to the edge `to` comes in by,
    // with a little slack for widgets that overlap a little, as rows of different heights can.
    let (gap, slack) = match dir {
        Direction::Down => (to.y - from.bottom(), from.h / 2),
        Direction::Up => (from.y - to.bottom(), from.h / 2),
        Direction::Right => (to.x - from.right(), from.w / 2),
        Direction::Left => (from.x - to.right(), from.w / 2),
    };
    let centre = |r: Rect| match dir {
        Direction::Down | Direction::Up => (r.y + r.h / 2) as i64,
        Direction::Left | Direction::Right => (r.x + r.w / 2) as i64,
    };
    // The middle of `to` has to be past the middle of `from`, so that sideways neighbours that
    // overlap don't count.
    let past = match dir {
        Direction::Down | Direction::Right => centre(to) > centre(from),
        Direction::Up | Direction::Left => centre(to) < centre(from),
    };
    if gap < -slack || !past {
        return None;
    }
    // Across the way of travel: how far apart the two extents are, nothing if they overlap.
    let (a0, a1, b0, b1) = match dir {
        Direction::Down | Direction::Up => (from.x, from.right(), to.x, to.right()),
        Direction::Left | Direction::Right => (from.y, from.bottom(), to.y, to.bottom()),
    };
    let across = (b0 - a1).max(a0 - b1).max(0) as i64;
    let gap = gap.max(0) as i64;
    Some((across == 0, gap + 2 * across))
}

/// The nearest of `candidates` going `dir` from `from`, if any is that way: widgets, or
/// anything else with a place on the screen, such as the keyboard's keys.
pub(crate) fn nearest<T: Copy>(from: Rect, dir: Direction, candidates: &[(T, Rect)]) -> Option<T> {
    candidates
        .iter()
        .filter_map(|&(id, r)| distance(from, r, dir).map(|(level, d)| (!level, d, id)))
        .min_by_key(|&(not_level, d, _)| (not_level, d))
        .map(|(_, _, id)| id)
}

/// Where going `dir` from `from` comes round to when nothing is that way: the first of
/// `candidates` from the other end of `from`'s row or column, `from` itself if nothing else is
/// in line with `from`.
pub(crate) fn round<T: Copy>(from: Rect, dir: Direction, candidates: &[(T, Rect)]) -> Option<T> {
    let mut start = from;
    match dir {
        Direction::Down => start.y = candidates.iter().map(|(_, r)| r.y).min()? - from.h - 1,
        Direction::Up => start.y = candidates.iter().map(|(_, r)| r.bottom()).max()? + 1,
        Direction::Right => start.x = candidates.iter().map(|(_, r)| r.x).min()? - from.w - 1,
        Direction::Left => start.x = candidates.iter().map(|(_, r)| r.right()).max()? + 1,
    }
    // In line with `from` only: coming round never goes to another row or column.
    let in_line: Vec<(T, Rect)> = candidates.iter().copied().filter(|&(_, r)| distance(start, r, dir).is_some_and(|(level, _)| level)).collect();
    nearest(start, dir, &in_line)
}

/// The first of `candidates` in reading order, top to bottom and then left to right, of those
/// that are within `shows`; the first of all if none is.
pub(crate) fn first(candidates: &[(NodeId, Rect)], shows: Rect) -> Option<NodeId> {
    let reading = |&(_, r): &(NodeId, Rect)| (r.y, r.x);
    candidates
        .iter()
        .filter(|(_, r)| shows.covers(r))
        .min_by_key(|c| reading(c))
        .or_else(|| candidates.iter().min_by_key(|c| reading(c)))
        .map(|(id, _)| *id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A screen of three rows: two buttons side by side, one wide one, and two more, the
    /// right one further down.
    fn screen() -> Vec<(NodeId, Rect)> {
        vec![
            (1, Rect::new(0, 0, 100, 50)),
            (2, Rect::new(200, 0, 100, 50)),
            (3, Rect::new(0, 100, 300, 50)),
            (4, Rect::new(0, 200, 100, 50)),
            (5, Rect::new(200, 260, 100, 50)),
        ]
    }

    fn from(id: NodeId, dir: Direction) -> Option<NodeId> {
        let s = screen();
        let at = s.iter().find(|(n, _)| *n == id).unwrap().1;
        nearest(at, dir, &s)
    }

    #[test]
    fn across_a_row_and_down_a_column() {
        assert_eq!(from(1, Direction::Right), Some(2));
        assert_eq!(from(2, Direction::Left), Some(1));
        assert_eq!(from(1, Direction::Down), Some(3));
        assert_eq!(from(2, Direction::Down), Some(3));
        assert_eq!(from(3, Direction::Up), Some(1), "the nearer of the two above, both level with it");
    }

    #[test]
    fn level_beats_diagonal_even_when_further() {
        // From the right button of the last row, up: the wide button overlaps the right one,
        // though the left button of the last row is nearer.
        assert_eq!(from(5, Direction::Up), Some(3));
        assert_eq!(from(4, Direction::Down), Some(5), "lower and to the side, but the only thing below");
        assert_eq!(from(4, Direction::Right), Some(5), "lower, but the only thing that way");
    }

    #[test]
    fn nothing_that_way_is_none() {
        assert_eq!(from(1, Direction::Up), None);
        assert_eq!(from(1, Direction::Left), None);
        assert_eq!(from(2, Direction::Right), None);
    }

    #[test]
    fn the_last_in_a_row_or_column_comes_round_to_the_first() {
        let s = screen();
        let at = |id| s.iter().find(|(n, _)| *n == id).unwrap().1;
        assert_eq!(round(at(2), Direction::Right, &s), Some(1));
        assert_eq!(round(at(1), Direction::Left, &s), Some(2));
        assert_eq!(round(at(4), Direction::Down, &s), Some(1), "the top of the column, through the wide button");
        assert_eq!(round(at(1), Direction::Up, &s), Some(4));
        assert_eq!(round(at(3), Direction::Right, &s), Some(3), "alone in its row: nowhere else to go");
    }

    #[test]
    fn the_first_is_the_first_on_screen_in_reading_order() {
        let s = screen();
        assert_eq!(first(&s, Rect::new(0, 0, 1000, 1000)), Some(1));
        assert_eq!(first(&s, Rect::new(0, 90, 1000, 1000)), Some(3), "scrolled past the first row");
        assert_eq!(first(&s, Rect::new(0, 1000, 10, 10)), Some(1), "none on screen: the first of all");
        assert_eq!(first(&[], Rect::new(0, 0, 10, 10)), None);
    }
}

//! Whole-pixel geometry: everything on screen sits on the pixel grid.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

impl Point {
    pub const fn new(x: i32, y: i32) -> Point {
        Point { x, y }
    }
}

/// A rectangle of whole pixels; empty when either side is zero or less.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    /// From the top-left corner to the bottom-right one, exclusive.
    pub fn from_corners(x0: i32, y0: i32, x1: i32, y1: i32) -> Rect {
        Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
    }

    pub const fn right(&self) -> i32 {
        self.x + self.w
    }

    pub const fn bottom(&self) -> i32 {
        self.y + self.h
    }

    pub const fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    pub const fn area(&self) -> i64 {
        if self.is_empty() { 0 } else { self.w as i64 * self.h as i64 }
    }

    pub const fn contains(&self, p: Point) -> bool {
        p.x >= self.x && p.x < self.right() && p.y >= self.y && p.y < self.bottom()
    }

    /// Whether `other` lies entirely inside this one.
    pub fn covers(&self, other: &Rect) -> bool {
        other.is_empty() || (other.x >= self.x && other.y >= self.y && other.right() <= self.right() && other.bottom() <= self.bottom())
    }

    /// The overlap, empty if there is none.
    pub fn intersect(&self, other: &Rect) -> Rect {
        let r = Rect::from_corners(
            self.x.max(other.x),
            self.y.max(other.y),
            self.right().min(other.right()),
            self.bottom().min(other.bottom()),
        );
        if r.is_empty() { Rect::default() } else { r }
    }

    pub fn intersects(&self, other: &Rect) -> bool {
        !self.intersect(other).is_empty()
    }

    /// The smallest rectangle holding both; an empty one counts as nothing.
    pub fn union(&self, other: &Rect) -> Rect {
        match (self.is_empty(), other.is_empty()) {
            (true, _) => *other,
            (_, true) => *self,
            _ => Rect::from_corners(
                self.x.min(other.x),
                self.y.min(other.y),
                self.right().max(other.right()),
                self.bottom().max(other.bottom()),
            ),
        }
    }

    pub const fn offset(&self, dx: i32, dy: i32) -> Rect {
        Rect { x: self.x + dx, y: self.y + dy, w: self.w, h: self.h }
    }

    /// Smaller by `d` on every side (larger for a negative `d`).
    pub const fn inset(&self, d: i32) -> Rect {
        Rect { x: self.x + d, y: self.y + d, w: self.w - 2 * d, h: self.h - 2 * d }
    }

    /// What is left of this one with `hole` cut out: up to four pieces.
    pub fn subtract(&self, hole: &Rect) -> Vec<Rect> {
        let cut = self.intersect(hole);
        if cut.is_empty() {
            return if self.is_empty() { Vec::new() } else { vec![*self] };
        }
        let pieces = [
            Rect::from_corners(self.x, self.y, self.right(), cut.y),
            Rect::from_corners(self.x, cut.bottom(), self.right(), self.bottom()),
            Rect::from_corners(self.x, cut.y, cut.x, cut.bottom()),
            Rect::from_corners(cut.right(), cut.y, self.right(), cut.bottom()),
        ];
        pieces.into_iter().filter(|r| !r.is_empty()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlap_and_bounds() {
        let a = Rect::new(0, 0, 10, 10);
        let b = Rect::new(5, 5, 10, 10);
        assert_eq!(a.intersect(&b), Rect::new(5, 5, 5, 5));
        assert_eq!(a.union(&b), Rect::new(0, 0, 15, 15));
        assert!(a.intersect(&Rect::new(10, 0, 5, 5)).is_empty());
        assert_eq!(Rect::default().union(&b), b);
        assert!(a.covers(&Rect::new(2, 2, 3, 3)) && !a.covers(&b));
    }

    #[test]
    fn subtracting_leaves_what_is_outside() {
        let a = Rect::new(0, 0, 10, 10);
        let pieces = a.subtract(&Rect::new(3, 3, 4, 4));
        assert_eq!(pieces.iter().map(Rect::area).sum::<i64>(), 100 - 16);
        assert!(pieces.iter().all(|p| !p.intersects(&Rect::new(3, 3, 4, 4))));
        assert_eq!(a.subtract(&Rect::new(-5, -5, 30, 30)), vec![]);
        assert_eq!(a.subtract(&Rect::new(20, 20, 1, 1)), vec![a]);
    }
}

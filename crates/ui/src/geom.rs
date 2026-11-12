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

    /// The parts of this one outside `hole`: up to four pieces.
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

/// From the units things are laid out in to the panel's pixels: layouts and touch are in
/// pixels of a 300 ppi screen 1072 wide on every panel, and this maps them to the
/// panel's. A ratio of whole numbers, so that positions land on the same pixels every time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Scale {
    /// Panel pixels for every `den` laid out.
    num: i64,
    den: i64,
}

impl Scale {
    pub const ONE: Scale = Scale { num: 1, den: 1 };
    /// How wide every screen is laid out.
    pub const LAID_OUT_WIDTH: i32 = 1072;

    /// For a panel `width` pixels wide.
    pub fn for_width(width: i32) -> Scale {
        if width == Self::LAID_OUT_WIDTH || width <= 0 {
            return Scale::ONE;
        }
        Scale { num: i64::from(width), den: i64::from(Self::LAID_OUT_WIDTH) }
    }

    pub const fn is_one(&self) -> bool {
        self.num == self.den
    }

    /// A position laid out, on the panel: rounded to the nearest pixel edge.
    pub fn to_device(&self, v: i32) -> i32 {
        if self.is_one() {
            return v;
        }
        (i64::from(v) * self.num + self.den / 2).div_euclid(self.den) as i32
    }

    /// The same, for a fraction of a pixel.
    pub fn to_device_f(&self, v: f32) -> f32 {
        v * self.num as f32 / self.den as f32
    }

    /// A position on the panel, as laid out.
    pub fn to_logical(&self, v: i32) -> i32 {
        if self.is_one() {
            return v;
        }
        (i64::from(v) * self.den + self.num / 2).div_euclid(self.num) as i32
    }

    /// A thickness or a radius: never thinner than a pixel unless it was nothing.
    pub fn length(&self, v: i32) -> i32 {
        if self.is_one() || v <= 0 {
            return v;
        }
        self.to_device(v).max(1)
    }

    /// A rectangle laid out, on the panel, by its edges, so that rectangles that meet laid out
    /// meet on the panel, with no gap or overlap.
    pub fn rect(&self, r: Rect) -> Rect {
        Rect::from_corners(self.to_device(r.x), self.to_device(r.y), self.to_device(r.right()), self.to_device(r.bottom()))
    }

    /// A rectangle on the panel, as laid out, out to whole pixels so that it covers all of it.
    pub fn rect_to_logical(&self, r: Rect) -> Rect {
        if self.is_one() {
            return r;
        }
        let down = |v: i32| (i64::from(v) * self.den).div_euclid(self.num) as i32;
        let up = |v: i32| (i64::from(v) * self.den + self.num - 1).div_euclid(self.num) as i32;
        Rect::from_corners(down(r.x), down(r.y), up(r.right()), up(r.bottom()))
    }

    /// The size laid out for a panel this size: no larger than the panel holds.
    pub fn logical_size(&self, w: i32, h: i32) -> (i32, i32) {
        if self.is_one() {
            return (w, h);
        }
        let down = |v: i32| (i64::from(v) * self.den).div_euclid(self.num) as i32;
        (down(w), down(h))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_smaller_panel_takes_rectangles_that_meet_to_ones_that_meet() {
        let s = Scale::for_width(600);
        let (a, b) = (Rect::new(0, 0, 33, 10), Rect::new(33, 0, 41, 10));
        assert_eq!(s.rect(a).right(), s.rect(b).x);
        assert_eq!(s.logical_size(600, 800), (1072, 1429));
        assert_eq!(s.rect(Rect::new(0, 0, 1072, 1429)), Rect::new(0, 0, 600, 800));
        assert!(s.rect_to_logical(Rect::new(10, 10, 1, 1)).w >= 1);
        assert!(s.rect(s.rect_to_logical(Rect::new(10, 10, 3, 3))).covers(&Rect::new(10, 10, 3, 3)));
        assert_eq!((s.length(2), s.length(3), s.length(6), s.length(0)), (1, 2, 3, 0));
        assert_eq!(Scale::for_width(1072), Scale::ONE);
    }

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

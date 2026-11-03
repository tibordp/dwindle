//! 8-bit grey surfaces and the rasterizer that paints them. A [`Painter`]
//! draws into a surface through a clip rectangle and an origin, so a widget
//! paints in its own coordinates and can't stray outside its bounds.
//!
//! Straight edges land on the pixel grid and need no antialiasing; only
//! rounded corners, circles, diagonal lines and glyphs are antialiased.

use crate::geom::{Point, Rect};

/// A grey level: 0 is black, 255 is white.
pub type Grey = u8;

/// The panel shows 16 greys, the multiples of 0x11.
pub fn quantize(v: Grey) -> Grey {
    ((v as u32 + 8) / 17 * 17) as Grey
}

#[derive(Clone, PartialEq)]
pub struct Surface {
    pub width: i32,
    pub height: i32,
    pub pixels: Vec<Grey>,
}

impl std::fmt::Debug for Surface {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Surface({}×{})", self.width, self.height)
    }
}

impl Surface {
    pub fn new(width: i32, height: i32, fill: Grey) -> Surface {
        Surface { width, height, pixels: vec![fill; (width * height) as usize] }
    }

    pub fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.width, self.height)
    }

    pub fn get(&self, x: i32, y: i32) -> Grey {
        self.pixels[(y * self.width + x) as usize]
    }

    /// A painter over the whole surface.
    pub fn painter(&mut self) -> Painter<'_> {
        let clip = self.bounds();
        Painter { surface: self, clip, origin: Point::default() }
    }

    /// Copies `rect` of `src` to the same place here.
    pub fn copy_from(&mut self, src: &Surface, rect: Rect) {
        self.copy_rect(src, rect, Point::new(rect.x, rect.y));
    }

    /// Copies `rect` of `src` here, with its top-left corner at `to`.
    pub fn copy_rect(&mut self, src: &Surface, rect: Rect, to: Point) {
        let rect = rect.intersect(&src.bounds());
        let dst = Rect::new(to.x, to.y, rect.w, rect.h).intersect(&self.bounds());
        let (dx, dy) = (rect.x - to.x, rect.y - to.y);
        for y in dst.y..dst.bottom() {
            let s = ((y + dy) * src.width + dst.x + dx) as usize;
            let d = (y * self.width + dst.x) as usize;
            self.pixels[d..d + dst.w as usize].copy_from_slice(&src.pixels[s..s + dst.w as usize]);
        }
    }

    /// Copies `rect` here from `src`, which is this surface turned on its side: as wide
    /// as this is tall, with this one's top edge on its right.
    pub fn copy_landscape(&mut self, src: &Surface, rect: Rect) {
        let rect = rect.intersect(&self.bounds());
        for y in rect.y..rect.bottom() {
            let column = self.height - 1 - y;
            let at = (y * self.width + rect.x) as usize;
            for (x, p) in (rect.x..).zip(&mut self.pixels[at..at + rect.w as usize]) {
                *p = src.pixels[(x * src.width + column) as usize];
            }
        }
    }
}

/// Mixes `grey` into `p` by `coverage` (0 to 255).
fn mix(p: Grey, grey: Grey, coverage: u8) -> Grey {
    let (p, g, a) = (p as i32, grey as i32, coverage as i32);
    (p + ((g - p) * a + 127) / 255) as Grey
}

/// Coverage of a pixel whose centre is `d` from an edge (negative inside).
fn coverage(d: f32) -> u8 {
    ((0.5 - d).clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// Signed distance from `(px, py)` to a box centred at `(cx, cy)` with
/// half-sides `hw`, `hh` and corner radius `r`.
fn rounded_box(px: f32, py: f32, cx: f32, cy: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - (hw - r);
    let qy = (py - cy).abs() - (hh - r);
    let (ox, oy) = (qx.max(0.0), qy.max(0.0));
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

/// Draws into a surface, in coordinates relative to `origin`, never outside
/// `clip`.
pub struct Painter<'a> {
    surface: &'a mut Surface,
    /// In surface coordinates.
    clip: Rect,
    origin: Point,
}

impl Painter<'_> {
    /// A painter for a part of this one: coordinates start at `area`'s
    /// corner, and nothing outside it (or this one's clip) is touched.
    pub fn child(&mut self, area: Rect) -> Painter<'_> {
        let at = area.offset(self.origin.x, self.origin.y);
        Painter { clip: self.clip.intersect(&at), origin: Point::new(at.x, at.y), surface: self.surface }
    }

    /// This painter, drawing only inside `rect` (in its coordinates).
    pub fn clipped(&mut self, rect: Rect) -> Painter<'_> {
        let clip = self.clip.intersect(&rect.offset(self.origin.x, self.origin.y));
        Painter { clip, origin: self.origin, surface: self.surface }
    }

    /// The clip, in this painter's coordinates.
    pub fn clip(&self) -> Rect {
        self.clip.offset(-self.origin.x, -self.origin.y)
    }

    /// `rect` in surface coordinates, clipped.
    fn place(&self, rect: Rect) -> Rect {
        rect.offset(self.origin.x, self.origin.y).intersect(&self.clip)
    }

    fn blend(&mut self, x: i32, y: i32, grey: Grey, a: u8) {
        if a == 0 {
            return;
        }
        let p = &mut self.surface.pixels[(y * self.surface.width + x) as usize];
        *p = if a == 255 { grey } else { mix(*p, grey, a) };
    }

    /// Turns black to white and white to black, for a selection.
    pub fn invert_rect(&mut self, rect: Rect) {
        let r = self.place(rect);
        for y in r.y..r.bottom() {
            let row = (y * self.surface.width) as usize;
            for p in &mut self.surface.pixels[row + r.x as usize..row + r.right() as usize] {
                *p = 255 - *p;
            }
        }
    }

    pub fn fill(&mut self, grey: Grey) {
        let all = self.clip();
        self.fill_rect(all, grey);
    }

    pub fn fill_rect(&mut self, rect: Rect, grey: Grey) {
        let r = self.place(rect);
        for y in r.y..r.bottom() {
            let at = (y * self.surface.width + r.x) as usize;
            self.surface.pixels[at..at + r.w as usize].fill(grey);
        }
    }

    /// A border `width` wide just inside `rect`.
    pub fn stroke_rect(&mut self, rect: Rect, width: i32, grey: Grey) {
        let w = width.min(rect.w / 2 + 1).min(rect.h / 2 + 1);
        self.fill_rect(Rect::new(rect.x, rect.y, rect.w, w), grey);
        self.fill_rect(Rect::new(rect.x, rect.bottom() - w, rect.w, w), grey);
        self.fill_rect(Rect::new(rect.x, rect.y + w, w, rect.h - 2 * w), grey);
        self.fill_rect(Rect::new(rect.right() - w, rect.y + w, w, rect.h - 2 * w), grey);
    }

    /// A filled rectangle with corners of radius `radius`; a square with a
    /// radius of half its side is a circle.
    pub fn fill_rounded(&mut self, rect: Rect, radius: i32, grey: Grey) {
        self.rounded(rect, radius, None, grey);
    }

    /// The border of [`Self::fill_rounded`]'s shape, `width` wide, inside it.
    pub fn stroke_rounded(&mut self, rect: Rect, radius: i32, width: i32, grey: Grey) {
        self.rounded(rect, radius, Some(width), grey);
    }

    fn rounded(&mut self, rect: Rect, radius: i32, stroke: Option<i32>, grey: Grey) {
        let r = radius.clamp(0, rect.w.min(rect.h) / 2);
        if r == 0 {
            return match stroke {
                Some(w) => self.stroke_rect(rect, w, grey),
                None => self.fill_rect(rect, grey),
            };
        }
        // Away from the corners the shape is plain rectangles.
        let core = Rect::new(rect.x + r, rect.y, rect.w - 2 * r, rect.h);
        let sides = Rect::new(rect.x, rect.y + r, rect.w, rect.h - 2 * r);
        match stroke {
            None => {
                self.fill_rect(core, grey);
                self.fill_rect(sides, grey);
            }
            Some(w) => {
                self.fill_rect(Rect::new(core.x, rect.y, core.w, w), grey);
                self.fill_rect(Rect::new(core.x, rect.bottom() - w, core.w, w), grey);
                self.fill_rect(Rect::new(rect.x, sides.y, w, sides.h), grey);
                self.fill_rect(Rect::new(rect.right() - w, sides.y, w, sides.h), grey);
            }
        }
        let (cx, cy) = (rect.x as f32 + rect.w as f32 / 2.0, rect.y as f32 + rect.h as f32 / 2.0);
        let (hw, hh, rf) = (rect.w as f32 / 2.0, rect.h as f32 / 2.0, r as f32);
        let corners = [
            Rect::new(rect.x, rect.y, r, r),
            Rect::new(rect.right() - r, rect.y, r, r),
            Rect::new(rect.x, rect.bottom() - r, r, r),
            Rect::new(rect.right() - r, rect.bottom() - r, r, r),
        ];
        for corner in corners {
            let placed = self.place(corner);
            for y in placed.y..placed.bottom() {
                for x in placed.x..placed.right() {
                    let (px, py) = ((x - self.origin.x) as f32 + 0.5, (y - self.origin.y) as f32 + 0.5);
                    let outer = coverage(rounded_box(px, py, cx, cy, hw, hh, rf));
                    let a = match stroke {
                        None => outer,
                        Some(w) => {
                            let wf = w as f32;
                            let inner = coverage(rounded_box(px, py, cx, cy, hw - wf, hh - wf, (rf - wf).max(0.0)));
                            outer.saturating_sub(inner)
                        }
                    };
                    self.blend(x, y, grey, a);
                }
            }
        }
    }

    /// A line `thickness` wide with round ends, between pixel centres.
    pub fn line(&mut self, from: Point, to: Point, thickness: i32, grey: Grey) {
        self.stroke(from, to, thickness, grey, true);
    }

    /// [`Self::line`] without antialiasing: every pixel is the line's or
    /// untouched. Where lines meet, pixels already drawn don't change
    /// again, which the panel needs for fast updates that overlap.
    pub fn solid_line(&mut self, from: Point, to: Point, thickness: i32, grey: Grey) {
        self.stroke(from, to, thickness, grey, false);
    }

    fn stroke(&mut self, from: Point, to: Point, thickness: i32, grey: Grey, smooth: bool) {
        let half = thickness as f32 / 2.0;
        let pad = half.ceil() as i32 + 1;
        let bounds = Rect::from_corners(from.x.min(to.x) - pad, from.y.min(to.y) - pad, from.x.max(to.x) + pad + 1, from.y.max(to.y) + pad + 1);
        let placed = self.place(bounds);
        let (ax, ay) = (from.x as f32 + 0.5, from.y as f32 + 0.5);
        let (dx, dy) = ((to.x - from.x) as f32, (to.y - from.y) as f32);
        let len2 = dx * dx + dy * dy;
        for y in placed.y..placed.bottom() {
            for x in placed.x..placed.right() {
                let (px, py) = ((x - self.origin.x) as f32 + 0.5 - ax, (y - self.origin.y) as f32 + 0.5 - ay);
                let t = if len2 == 0.0 { 0.0 } else { ((px * dx + py * dy) / len2).clamp(0.0, 1.0) };
                let (ex, ey) = (px - t * dx, py - t * dy);
                let d = (ex * ex + ey * ey).sqrt() - half;
                let a = if smooth { coverage(d) } else if d <= 0.0 { 255 } else { 0 };
                self.blend(x, y, grey, a);
            }
        }
    }

    /// Copies `src` here with its top-left corner at `at`.
    pub fn image(&mut self, src: &Surface, at: Point) {
        let placed = self.place(Rect::new(at.x, at.y, src.width, src.height));
        let (ox, oy) = (at.x + self.origin.x, at.y + self.origin.y);
        for y in placed.y..placed.bottom() {
            let s = ((y - oy) * src.width + placed.x - ox) as usize;
            let d = (y * self.surface.width + placed.x) as usize;
            self.surface.pixels[d..d + placed.w as usize].copy_from_slice(&src.pixels[s..s + placed.w as usize]);
        }
    }

    /// A coverage mask (a glyph), `width` wide, with its top-left at `at`.
    pub fn mask(&mut self, at: Point, width: i32, coverage: &[u8], grey: Grey) {
        if width <= 0 {
            return;
        }
        let height = coverage.len() as i32 / width;
        let placed = self.place(Rect::new(at.x, at.y, width, height));
        let (ox, oy) = (at.x + self.origin.x, at.y + self.origin.y);
        for y in placed.y..placed.bottom() {
            for x in placed.x..placed.right() {
                let a = coverage[((y - oy) * width + (x - ox)) as usize];
                self.blend(x, y, grey, a);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rectangles_stay_inside_the_clip() {
        let mut s = Surface::new(10, 10, 255);
        let mut p = s.painter();
        let mut c = p.child(Rect::new(2, 2, 4, 4));
        c.fill_rect(Rect::new(-5, -5, 100, 100), 0);
        assert_eq!(s.pixels.iter().filter(|&&v| v == 0).count(), 16);
        assert_eq!((s.get(2, 2), s.get(5, 5), s.get(6, 6), s.get(1, 1)), (0, 0, 255, 255));
    }

    #[test]
    fn children_paint_in_their_own_coordinates() {
        let mut s = Surface::new(10, 10, 255);
        let mut p = s.painter();
        let mut c = p.child(Rect::new(4, 4, 6, 6));
        c.fill_rect(Rect::new(0, 0, 1, 1), 0);
        assert_eq!(c.clip(), Rect::new(0, 0, 6, 6));
        assert_eq!(s.get(4, 4), 0);
    }

    #[test]
    fn rounded_corners_are_antialiased_and_edges_are_not() {
        let mut s = Surface::new(40, 40, 255);
        s.painter().fill_rounded(Rect::new(0, 0, 40, 40), 10, 0);
        assert_eq!(s.get(0, 0), 255, "outside the corner");
        assert_eq!(s.get(20, 0), 0, "a straight edge is solid");
        assert_eq!(s.get(5, 5), 0, "inside the corner");
        let edge = s.get(1, 4);
        assert!(edge > 0 && edge < 255, "the arc is antialiased: {edge}");
        // Symmetric in every corner.
        assert_eq!(s.get(1, 4), s.get(38, 4));
        assert_eq!(s.get(1, 4), s.get(1, 35));
    }

    #[test]
    fn a_rounded_border_leaves_the_middle_alone() {
        let mut s = Surface::new(40, 40, 255);
        s.painter().stroke_rounded(Rect::new(0, 0, 40, 40), 10, 3, 0);
        assert_eq!(s.get(20, 20), 255);
        assert_eq!((s.get(20, 0), s.get(20, 2), s.get(20, 3)), (0, 0, 255));
        assert_eq!(s.get(0, 0), 255);
    }

    #[test]
    fn a_circle_is_a_fully_rounded_square() {
        let mut s = Surface::new(21, 21, 255);
        s.painter().fill_rounded(Rect::new(0, 0, 21, 21), 100, 0);
        assert_eq!((s.get(10, 10), s.get(10, 0), s.get(0, 10), s.get(1, 1)), (0, 0, 0, 255));
    }

    #[test]
    fn lines_cover_their_thickness() {
        let mut s = Surface::new(20, 20, 255);
        s.painter().line(Point::new(2, 10), Point::new(17, 10), 4, 0);
        assert_eq!((s.get(10, 10), s.get(10, 9), s.get(10, 11)), (0, 0, 0));
        assert_eq!(s.get(10, 14), 255);
        let mut d = Surface::new(20, 20, 255);
        d.painter().line(Point::new(2, 2), Point::new(17, 17), 2, 0);
        assert_eq!(d.get(10, 10), 0);
        assert_eq!(d.get(15, 5), 255);
    }

    #[test]
    fn solid_lines_are_only_the_lines_colour() {
        let mut s = Surface::new(30, 30, 255);
        s.painter().solid_line(Point::new(3, 5), Point::new(26, 21), 7, 0);
        assert!(s.pixels.iter().all(|&v| v == 0 || v == 255));
        assert!(s.pixels.contains(&0));
        // Drawn again over itself, nothing changes.
        let before = s.clone();
        s.painter().solid_line(Point::new(3, 5), Point::new(26, 21), 7, 0);
        assert_eq!(s, before);
    }

    #[test]
    fn masks_blend_by_coverage() {
        let mut s = Surface::new(4, 1, 255);
        s.painter().mask(Point::new(1, 0), 3, &[255, 128, 0], 0);
        assert_eq!(s.pixels, vec![255, 0, 128, 255]);
    }

    #[test]
    fn copying_clips_to_both_surfaces() {
        let src = Surface::new(5, 5, 0);
        let mut dst = Surface::new(10, 10, 255);
        dst.copy_rect(&src, Rect::new(0, 0, 5, 5), Point::new(8, 8));
        assert_eq!(dst.pixels.iter().filter(|&&v| v == 0).count(), 4);
        assert_eq!(quantize(0x12), 0x11);
        assert_eq!(quantize(0xf9), 0xff);
    }
}

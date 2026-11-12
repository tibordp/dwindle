//! 8-bit grey surfaces and the rasterizer that paints them. A [`Painter`]
//! draws into a surface through a clip rectangle and an origin, so a widget
//! paints in its own coordinates and can't stray outside its bounds.
//!
//! Straight edges land on the pixel grid and need no antialiasing; only
//! rounded corners, circles, diagonal lines and glyphs are antialiased.

use crate::geom::{Point, Rect, Scale};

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

    /// A painter over the whole surface, its coordinates the surface's pixels.
    pub fn painter(&mut self) -> Painter<'_> {
        self.painter_scaled(Scale::ONE)
    }

    /// A painter over the whole surface, its coordinates as laid out, taken to the surface's
    /// pixels by `scale`.
    pub fn painter_scaled(&mut self, scale: Scale) -> Painter<'_> {
        let clip = self.bounds();
        Painter { surface: self, clip, origin: Point::default(), scale }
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

    /// `rect` of this as a surface `width` by `height`. Going smaller, each pixel is the
    /// average of those it covers; going bigger, they're blended, which suits text.
    ///
    /// This takes a whole page on a CPU with no division instruction, so where things fall
    /// is worked out once for each row and column, and nothing per pixel divides.
    pub fn scaled(&self, rect: Rect, width: i32, height: i32) -> Surface {
        let rect = rect.intersect(&self.bounds());
        let mut out = Surface::new(width.max(1), height.max(1), 255);
        if rect.is_empty() {
            return out;
        }
        if rect.w == out.width && rect.h == out.height {
            out.copy_rect(self, rect, Point::default());
        } else if rect.w >= out.width && rect.h >= out.height {
            self.shrink_into(rect, &mut out);
        } else {
            self.blend_into(rect, &mut out);
        }
        out
    }

    /// The source row `y` of `rect`.
    fn row_of(&self, rect: Rect, y: i32) -> &[Grey] {
        let at = ((y + rect.y) * self.width + rect.x) as usize;
        &self.pixels[at..at + rect.w as usize]
    }

    fn shrink_into(&self, rect: Rect, out: &mut Surface) {
        let spans = |from: i32, to: i32| -> Vec<(usize, usize)> {
            let (from, to) = (i64::from(from), i64::from(to));
            (0..to)
                .map(|i| {
                    let start = i * from / to;
                    (start as usize, ((i + 1) * from / to).max(start + 1) as usize)
                })
                .collect()
        };
        let columns = spans(rect.w, out.width);
        let rows = spans(rect.h, out.height);
        let mut sums = vec![0u32; columns.len()];
        // The factor to multiply each column's sum by, in 65536ths, for each height a row can
        // have: there are only ever two of those.
        let mut scales: Vec<(usize, Vec<u32>)> = Vec::with_capacity(2);
        let width = out.width as usize;
        for (y, &(top, bottom)) in rows.iter().enumerate() {
            sums.fill(0);
            for row in top..bottom {
                let line = self.row_of(rect, row as i32);
                for (sum, &(left, right)) in sums.iter_mut().zip(&columns) {
                    *sum += line[left..right].iter().map(|p| u32::from(*p)).sum::<u32>();
                }
            }
            let high = bottom - top;
            let at = scales.iter().position(|(h, _)| *h == high).unwrap_or_else(|| {
                // Rounded up, or white comes out a shade off.
                scales.push((high, columns.iter().map(|&(left, right)| 65536u32.div_ceil(((right - left) * high) as u32)).collect()));
                scales.len() - 1
            });
            let target = &mut out.pixels[y * width..(y + 1) * width];
            for ((pixel, sum), scale) in target.iter_mut().zip(&sums).zip(&scales[at].1) {
                // A huge area could overflow, which a lower precision copes with.
                *pixel = ((u64::from(*sum) * u64::from(*scale)) >> 16).min(255) as Grey;
            }
        }
    }

    fn blend_into(&self, rect: Rect, out: &mut Surface) {
        // Where a pixel's middle falls: the source pixel before it, the one after, and how
        // far between them in 256ths.
        let places = |from: i32, to: i32| -> Vec<(usize, usize, u32)> {
            let (from, to) = (i64::from(from), i64::from(to));
            (0..to)
                .map(|i| {
                    let place = ((2 * i + 1) * from * 128 / to - 128).clamp(0, (from - 1) * 256);
                    let (before, between) = (place / 256, place % 256);
                    (before as usize, (before + 1).min(from - 1) as usize, between as u32)
                })
                .collect()
        };
        let columns = places(rect.w, out.width);
        let rows = places(rect.h, out.height);
        let width = out.width as usize;
        for (y, &(top, bottom, down)) in rows.iter().enumerate() {
            let (upper, lower) = (self.row_of(rect, top as i32), self.row_of(rect, bottom as i32));
            let target = &mut out.pixels[y * width..(y + 1) * width];
            for (pixel, &(left, right, across)) in target.iter_mut().zip(&columns) {
                let over = u32::from(upper[left]) * (256 - across) + u32::from(upper[right]) * across;
                let under = u32::from(lower[left]) * (256 - across) + u32::from(lower[right]) * across;
                *pixel = ((over * (256 - down) + under * down) >> 16) as Grey;
            }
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

/// Draws into a surface, in coordinates relative to `origin`, never outside `clip`. Coordinates
/// are as laid out, and `scale` takes them to the surface's pixels: see [`Scale`]. Thicknesses
/// and radii are scaled too, but not the spacing of [`Self::fill_dots`], which is a texture.
pub struct Painter<'a> {
    surface: &'a mut Surface,
    /// In the surface's pixels.
    clip: Rect,
    /// As laid out.
    origin: Point,
    scale: Scale,
}

impl Painter<'_> {
    pub fn scale(&self) -> Scale {
        self.scale
    }

    /// `rect`, in this painter's coordinates, in the surface's pixels.
    pub fn to_surface(&self, rect: Rect) -> Rect {
        self.scale.rect(rect.offset(self.origin.x, self.origin.y))
    }

    /// A point in this painter's coordinates, in the surface's pixels, to a fraction of one.
    pub fn to_surface_f(&self, x: f32, y: f32) -> (f32, f32) {
        (self.scale.to_device_f(self.origin.x as f32 + x), self.scale.to_device_f(self.origin.y as f32 + y))
    }

    /// A painter for a part of this one: coordinates start at `area`'s
    /// corner, and nothing outside it (or this one's clip) is touched.
    pub fn child(&mut self, area: Rect) -> Painter<'_> {
        let at = area.offset(self.origin.x, self.origin.y);
        Painter { clip: self.clip.intersect(&self.scale.rect(at)), origin: Point::new(at.x, at.y), scale: self.scale, surface: self.surface }
    }

    /// This painter, drawing only inside `rect` (in its coordinates).
    pub fn clipped(&mut self, rect: Rect) -> Painter<'_> {
        let clip = self.clip.intersect(&self.to_surface(rect));
        Painter { clip, origin: self.origin, scale: self.scale, surface: self.surface }
    }

    /// This painter, drawing only inside `rect` of the surface's pixels.
    pub fn clipped_to_surface(&mut self, rect: Rect) -> Painter<'_> {
        let clip = self.clip.intersect(&rect);
        Painter { clip, origin: self.origin, scale: self.scale, surface: self.surface }
    }

    /// The clip, in this painter's coordinates, out to whole units so that it covers it all.
    pub fn clip(&self) -> Rect {
        self.scale.rect_to_logical(self.clip).offset(-self.origin.x, -self.origin.y)
    }

    /// `rect` in the surface's pixels, clipped.
    fn place(&self, rect: Rect) -> Rect {
        self.to_surface(rect).intersect(&self.clip)
    }

    fn blend(&mut self, x: i32, y: i32, grey: Grey, a: u8) {
        if a == 0 {
            return;
        }
        let p = &mut self.surface.pixels[(y * self.surface.width + x) as usize];
        *p = if a == 255 { grey } else { mix(*p, grey, a) };
    }

    /// Fills `r`, in the surface's pixels and clipped already.
    fn fill_placed(&mut self, r: Rect, grey: Grey) {
        for y in r.y..r.bottom() {
            let at = (y * self.surface.width + r.x) as usize;
            self.surface.pixels[at..at + r.w as usize].fill(grey);
        }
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
        let all = self.clip;
        self.fill_placed(all, grey);
    }

    pub fn fill_rect(&mut self, rect: Rect, grey: Grey) {
        let r = self.place(rect);
        self.fill_placed(r, grey);
    }

    /// Black dots `every` of the surface's pixels apart each way over white, in `rect`:
    /// something that looks grey without being grey, which the fast waveforms show as it is.
    /// The dots are placed by where they are on the surface, so neighbouring rectangles line up.
    pub fn fill_dots(&mut self, rect: Rect, every: i32) {
        let r = self.place(rect);
        let every = every.max(1);
        for y in r.y..r.bottom() {
            let at = (y * self.surface.width) as usize;
            let row = &mut self.surface.pixels[at + r.x as usize..at + r.right() as usize];
            if y % every != 0 {
                row.fill(255);
                continue;
            }
            for (i, p) in row.iter_mut().enumerate() {
                *p = if (r.x + i as i32) % every == 0 { 0 } else { 255 };
            }
        }
    }

    /// Makes every pixel in `rect` black or white, whichever it's nearer: for something drawn
    /// to go out fast exactly as it is, which costs text and icons their smooth edges.
    pub fn threshold(&mut self, rect: Rect) {
        let r = self.place(rect);
        for y in r.y..r.bottom() {
            let at = (y * self.surface.width) as usize;
            for p in &mut self.surface.pixels[at + r.x as usize..at + r.right() as usize] {
                *p = if *p >= 128 { 255 } else { 0 };
            }
        }
    }

    /// A border `width` wide just inside `rect`.
    pub fn stroke_rect(&mut self, rect: Rect, width: i32, grey: Grey) {
        let r = self.to_surface(rect);
        let w = self.scale.length(width).min(r.w / 2 + 1).min(r.h / 2 + 1);
        for side in [
            Rect::new(r.x, r.y, r.w, w),
            Rect::new(r.x, r.bottom() - w, r.w, w),
            Rect::new(r.x, r.y + w, w, r.h - 2 * w),
            Rect::new(r.right() - w, r.y + w, w, r.h - 2 * w),
        ] {
            let side = side.intersect(&self.clip);
            self.fill_placed(side, grey);
        }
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

    /// Worked out in the surface's pixels, so that the edges are smooth at its size.
    fn rounded(&mut self, rect: Rect, radius: i32, stroke: Option<i32>, grey: Grey) {
        let rect = self.to_surface(rect);
        let stroke = stroke.map(|w| self.scale.length(w));
        let r = self.scale.length(radius).clamp(0, rect.w.min(rect.h) / 2);
        let fill = |p: &mut Self, area: Rect| {
            let area = area.intersect(&p.clip);
            p.fill_placed(area, grey);
        };
        if r == 0 {
            return match stroke {
                Some(w) => {
                    let w = w.min(rect.w / 2 + 1).min(rect.h / 2 + 1);
                    fill(self, Rect::new(rect.x, rect.y, rect.w, w));
                    fill(self, Rect::new(rect.x, rect.bottom() - w, rect.w, w));
                    fill(self, Rect::new(rect.x, rect.y + w, w, rect.h - 2 * w));
                    fill(self, Rect::new(rect.right() - w, rect.y + w, w, rect.h - 2 * w));
                }
                None => fill(self, rect),
            };
        }
        // Away from the corners the shape is plain rectangles.
        let core = Rect::new(rect.x + r, rect.y, rect.w - 2 * r, rect.h);
        let sides = Rect::new(rect.x, rect.y + r, rect.w, rect.h - 2 * r);
        match stroke {
            None => {
                fill(self, core);
                fill(self, sides);
            }
            Some(w) => {
                fill(self, Rect::new(core.x, rect.y, core.w, w));
                fill(self, Rect::new(core.x, rect.bottom() - w, core.w, w));
                fill(self, Rect::new(rect.x, sides.y, w, sides.h));
                fill(self, Rect::new(rect.right() - w, sides.y, w, sides.h));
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
            let placed = corner.intersect(&self.clip);
            for y in placed.y..placed.bottom() {
                for x in placed.x..placed.right() {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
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

    /// Worked out in the surface's pixels.
    fn stroke(&mut self, from: Point, to: Point, thickness: i32, grey: Grey, smooth: bool) {
        let half = if self.scale.is_one() { thickness as f32 / 2.0 } else { self.scale.to_device_f(thickness as f32).max(1.0) / 2.0 };
        let (ax, ay) = self.to_surface_f(from.x as f32 + 0.5, from.y as f32 + 0.5);
        let (bx, by) = self.to_surface_f(to.x as f32 + 0.5, to.y as f32 + 0.5);
        let pad = half.ceil() + 1.0;
        let bounds = Rect::from_corners(
            (ax.min(bx) - pad).floor() as i32,
            (ay.min(by) - pad).floor() as i32,
            (ax.max(bx) + pad).ceil() as i32 + 1,
            (ay.max(by) + pad).ceil() as i32 + 1,
        );
        let placed = bounds.intersect(&self.clip);
        let (dx, dy) = (bx - ax, by - ay);
        let len2 = dx * dx + dy * dy;
        for y in placed.y..placed.bottom() {
            for x in placed.x..placed.right() {
                let (px, py) = (x as f32 + 0.5 - ax, y as f32 + 0.5 - ay);
                let t = if len2 == 0.0 { 0.0 } else { ((px * dx + py * dy) / len2).clamp(0.0, 1.0) };
                let (ex, ey) = (px - t * dx, py - t * dy);
                let d = (ex * ex + ey * ey).sqrt() - half;
                let a = if smooth { coverage(d) } else if d <= 0.0 { 255 } else { 0 };
                self.blend(x, y, grey, a);
            }
        }
    }

    /// Copies `src` here with its top-left corner at `at`, resampled to the surface's pixels
    /// if they're not the size it was laid out at.
    pub fn image(&mut self, src: &Surface, at: Point) {
        let dest = self.to_surface(Rect::new(at.x, at.y, src.width, src.height));
        if dest.w == src.width && dest.h == src.height {
            self.copy_placed(src, dest);
        } else {
            self.resample_placed(src, dest);
        }
    }

    /// Copies `src` to `dest` in the surface's pixels, each pixel the average of the span of
    /// `src` it covers. Only the pixels inside the clip are worked out, and each from the same
    /// span however much is clipped, so that painting part of it again matches the rest.
    fn resample_placed(&mut self, src: &Surface, dest: Rect) {
        let placed = dest.intersect(&self.clip);
        if placed.is_empty() || src.width <= 0 || src.height <= 0 {
            return;
        }
        let span = |at: i32, from: i32, size: i32, whole: i32| -> (usize, usize) {
            let (rel, size, whole) = (i64::from(at - from), i64::from(size), i64::from(whole));
            let start = (rel * whole / size).min(whole - 1);
            (start as usize, ((rel + 1) * whole / size).clamp(start + 1, whole) as usize)
        };
        let columns: Vec<(usize, usize)> = (placed.x..placed.right()).map(|x| span(x, dest.x, dest.w, src.width)).collect();
        let width = src.width as usize;
        for y in placed.y..placed.bottom() {
            let (top, bottom) = span(y, dest.y, dest.h, src.height);
            let d = (y * self.surface.width + placed.x) as usize;
            for (i, &(left, right)) in columns.iter().enumerate() {
                let mut sum = 0u32;
                for row in top..bottom {
                    sum += src.pixels[row * width + left..row * width + right].iter().map(|&p| u32::from(p)).sum::<u32>();
                }
                let count = ((bottom - top) * (right - left)) as u32;
                self.surface.pixels[d + i] = ((sum + count / 2) / count) as Grey;
            }
        }
    }

    /// Copies `src`, which is `dest`'s size, to `dest` in the surface's pixels.
    fn copy_placed(&mut self, src: &Surface, dest: Rect) {
        let placed = dest.intersect(&self.clip);
        for y in placed.y..placed.bottom() {
            let s = ((y - dest.y) * src.width + placed.x - dest.x) as usize;
            let d = (y * self.surface.width + placed.x) as usize;
            self.surface.pixels[d..d + placed.w as usize].copy_from_slice(&src.pixels[s..s + placed.w as usize]);
        }
    }

    /// A coverage mask, `width` wide, with its top-left at `at`, resampled to the surface's
    /// pixels if they're not the size it was laid out at. Text draws its glyphs at the
    /// surface's size, with [`Self::mask_on_surface`].
    pub fn mask(&mut self, at: Point, width: i32, coverage: &[u8], grey: Grey) {
        if width <= 0 {
            return;
        }
        let height = coverage.len() as i32 / width;
        let dest = self.to_surface(Rect::new(at.x, at.y, width, height));
        if dest.w == width && dest.h == height {
            return self.mask_on_surface(Point::new(dest.x, dest.y), width, coverage, grey);
        }
        let source = Surface { width, height, pixels: coverage.to_vec() };
        let resampled = source.scaled(source.bounds(), dest.w.max(1), dest.h.max(1));
        self.mask_on_surface(Point::new(dest.x, dest.y), resampled.width, &resampled.pixels, grey);
    }

    /// A coverage mask (a glyph), `width` wide, with its top-left at `at` in the surface's
    /// pixels.
    pub fn mask_on_surface(&mut self, at: Point, width: i32, coverage: &[u8], grey: Grey) {
        if width <= 0 {
            return;
        }
        let height = coverage.len() as i32 / width;
        let placed = Rect::new(at.x, at.y, width, height).intersect(&self.clip);
        for y in placed.y..placed.bottom() {
            for x in placed.x..placed.right() {
                let a = coverage[((y - at.y) * width + (x - at.x)) as usize];
                self.blend(x, y, grey, a);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scaled_painter_draws_in_the_surfaces_pixels() {
        let scale = Scale::for_width(600);
        let mut s = Surface::new(600, 800, 255);
        let mut p = s.painter_scaled(scale);
        // Two boxes that meet as laid out meet on the surface, with no gap.
        p.fill_rect(Rect::new(0, 0, 100, 10), 0);
        p.fill_rect(Rect::new(100, 0, 100, 10), 0);
        assert!((0..scale.to_device(200)).all(|x| s.get(x, 2) == 0));
        assert_eq!(s.get(scale.to_device(200), 2), 255);
        // A picture laid out at 200 wide comes out at the surface's size, the same whether
        // painted whole or a part at a time.
        let mut picture = Surface::new(200, 200, 255);
        picture.painter().fill_rect(Rect::new(0, 0, 100, 200), 0);
        let mut whole = Surface::new(600, 800, 255);
        whole.painter_scaled(scale).image(&picture, Point::new(10, 10));
        let mut parts = Surface::new(600, 800, 255);
        for x in (0..600).step_by(7) {
            parts.painter_scaled(scale).clipped_to_surface(Rect::new(x, 0, 7, 800)).image(&picture, Point::new(10, 10));
        }
        assert_eq!(whole.pixels, parts.pixels);
        assert_eq!(whole.get(scale.to_device(10) + 2, 20), 0);
        assert_eq!(whole.get(scale.to_device(160), 20), 255);
    }

    #[test]
    fn dots_are_black_and_white_and_line_up_across_rectangles() {
        let mut s = Surface::new(12, 6, 128);
        let mut p = s.painter();
        p.fill_dots(Rect::new(0, 0, 5, 6), 3);
        p.fill_dots(Rect::new(5, 0, 7, 6), 3);
        assert!(s.pixels.iter().all(|&v| v == 0 || v == 255));
        let black: Vec<(i32, i32)> = (0..6).flat_map(|y| (0..12).map(move |x| (x, y))).filter(|&(x, y)| s.get(x, y) == 0).collect();
        assert_eq!(black, [(0, 0), (3, 0), (6, 0), (9, 0), (0, 3), (3, 3), (6, 3), (9, 3)]);
    }

    #[test]
    fn scaling_down_averages_what_each_pixel_covers() {
        let mut big = Surface::new(40, 20, 0);
        big.painter().fill_rect(Rect::new(20, 0, 20, 20), 200);
        let small = big.scaled(big.bounds(), 10, 5);
        assert_eq!((small.width, small.height), (10, 5));
        assert_eq!((small.get(0, 0), small.get(9, 4)), (0, 200));
        let half = big.scaled(Rect::new(18, 0, 4, 4), 2, 2);
        assert_eq!((half.get(0, 0), half.get(1, 0)), (0, 200));
    }

    #[test]
    fn scaling_to_the_same_size_is_an_exact_copy_of_that_part() {
        let mut s = Surface::new(4, 4, 9);
        s.painter().fill_rect(Rect::new(1, 1, 1, 1), 200);
        let part = s.scaled(Rect::new(1, 1, 2, 2), 2, 2);
        assert_eq!(part.pixels, [200, 9, 9, 9]);
    }

    #[test]
    fn white_stays_white_and_black_black_at_any_size() {
        for (w, h) in [(1072, 1448), (1023, 1448), (7, 3), (1, 1), (333, 77)] {
            let white = Surface::new(2480, 3508, 255).scaled(Rect::new(0, 0, 2480, 3508), w, h);
            assert!(white.pixels.iter().all(|p| *p == 255), "{w}x{h}");
            let black = Surface::new(2480, 3508, 0).scaled(Rect::new(0, 0, 2480, 3508), w, h);
            assert!(black.pixels.iter().all(|p| *p == 0), "{w}x{h}");
        }
    }

    #[test]
    fn shrinking_averages_even_when_it_isnt_a_whole_number_of_times() {
        // Three source pixels to two: 0 and 30 become 0 and 15, or thereabouts.
        let mut s = Surface::new(3, 1, 0);
        s.pixels.copy_from_slice(&[0, 0, 30]);
        let out = s.scaled(s.bounds(), 2, 1);
        assert_eq!(out.pixels[0], 0);
        assert!(out.pixels[1] >= 14 && out.pixels[1] <= 16, "{}", out.pixels[1]);
    }

    #[test]
    fn scaling_up_blends_and_stays_in_range() {
        let mut two = Surface::new(2, 1, 0);
        two.pixels[1] = 200;
        let big = two.scaled(two.bounds(), 8, 4);
        assert_eq!((big.width, big.height), (8, 4));
        assert_eq!(big.get(0, 0), 0);
        assert_eq!(big.get(7, 3), 200);
        assert!(big.get(3, 0) > 0 && big.get(3, 0) < 200);
        let flat = Surface::new(3, 3, 77).scaled(Rect::new(1, 1, 1, 1), 5, 5);
        assert_eq!(flat.get(4, 4), 77);
    }

    #[test]
    fn scaling_outside_the_surface_is_only_paper() {
        let s = Surface::new(3, 3, 0);
        assert_eq!(s.scaled(Rect::new(50, 50, 5, 5), 2, 2).get(0, 0), 255);
        assert_eq!((s.scaled(s.bounds(), 0, 0).width, s.scaled(s.bounds(), 0, 0).height), (1, 1));
    }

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

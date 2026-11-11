//! A picture from [`crate::image::decode`], at its own size, or narrower by sampling
//! where there isn't room. Sampling keeps its dithered greys as they are.

use std::any::Any;
use std::sync::Arc;

use crate::geom::{Point, Rect};
use crate::surface::{Painter, Surface};
use crate::widget::{Constraints, LayoutCx, PaintCx, Size, Tree, Widget};

pub struct ImageView {
    surface: Arc<Surface>,
}

pub fn image_view(surface: Arc<Surface>) -> ImageView {
    ImageView { surface }
}

/// The picture at the size it was last laid out at, when that's smaller than it is.
#[derive(Default)]
struct Sampled {
    from: Option<Arc<Surface>>,
    surface: Option<Surface>,
}

/// The size `natural` is shown at within `c`: itself, or smaller to fit, the same shape.
fn fitted(natural: Size, c: Constraints) -> Size {
    let (w, h) = (natural.w.max(1) as i64, natural.h.max(1) as i64);
    let mut size = (w, h);
    if let Some(most) = c.bounded_width().filter(|&m| (m as i64) < size.0) {
        size = (most as i64, (h * most as i64 + w / 2) / w);
    }
    if let Some(most) = c.bounded_height().filter(|&m| (m as i64) < size.1) {
        size = ((w * most as i64 + h / 2) / h, most as i64);
    }
    Size::new(size.0.max(0) as i32, size.1.max(0) as i32)
}

/// `src` at `width` by `height`, each pixel the one under its middle.
fn sample(src: &Surface, width: i32, height: i32) -> Surface {
    let mut out = Surface::new(width.max(1), height.max(1), 255);
    let middles = |from: i32, to: i32| -> Vec<usize> { (0..i64::from(to)).map(|i| ((2 * i + 1) * i64::from(from) / (2 * i64::from(to))) as usize).collect() };
    let (columns, rows) = (middles(src.width, out.width), middles(src.height, out.height));
    let (sw, w) = (src.width as usize, out.width as usize);
    for (target, &y) in out.pixels.chunks_exact_mut(w).zip(&rows) {
        let line = &src.pixels[y * sw..(y + 1) * sw];
        for (p, &x) in target.iter_mut().zip(&columns) {
            *p = line[x];
        }
    }
    out
}

impl<M: 'static> Widget<M> for ImageView {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(Sampled::default())
    }

    fn layout(&self, tree: &mut Tree, _: &mut LayoutCx, c: Constraints) -> Size {
        let natural = Size::new(self.surface.width, self.surface.height);
        let shown = fitted(natural, c);
        let sampled: &mut Sampled = tree.state_mut();
        if shown == natural || shown.w <= 0 || shown.h <= 0 {
            *sampled = Sampled::default();
        } else {
            let same = sampled.from.as_ref().is_some_and(|f| Arc::ptr_eq(f, &self.surface));
            if !same || sampled.surface.as_ref().is_none_or(|s| (s.width, s.height) != (shown.w, shown.h)) {
                *sampled = Sampled { from: Some(self.surface.clone()), surface: Some(sample(&self.surface, shown.w, shown.h)) };
            }
        }
        c.constrain(shown)
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let sampled: &Sampled = tree.state();
        let surface = sampled.surface.as_ref().unwrap_or(&self.surface);
        let at = Point::new((tree.size.w - surface.width).max(0) / 2, (tree.size.h - surface.height).max(0) / 2);
        p.image(surface, at);
        // A photo stays a photo in dark mode.
        if cx.inverted {
            p.invert_rect(Rect::new(at.x, at.y, surface.width, surface.height));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widget::UNBOUNDED;

    #[test]
    fn it_keeps_its_size_where_there_is_room_and_its_shape_where_there_isnt() {
        let natural = Size::new(400, 200);
        assert_eq!(fitted(natural, Constraints::loose(Size::new(1000, UNBOUNDED))), natural);
        assert_eq!(fitted(natural, Constraints::loose(Size::new(100, UNBOUNDED))), Size::new(100, 50));
        assert_eq!(fitted(natural, Constraints::loose(Size::new(1000, 20))), Size::new(40, 20));
    }

    #[test]
    fn sampling_keeps_the_greys_it_has() {
        let src = Surface { width: 4, height: 2, pixels: vec![0, 17, 34, 51, 68, 85, 102, 119] };
        let half = sample(&src, 2, 1);
        assert_eq!(half.pixels, [85, 119]);
        assert_eq!(sample(&src, 4, 2), src);
    }
}

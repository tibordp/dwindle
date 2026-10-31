//! Text rendering with `fontdue`. The built-in face is Hack Regular (MIT and
//! Bitstream Vera licences), embedded in the binary.

use std::collections::HashMap;

use crate::ui::display::Canvas;

struct Glyph {
    metrics: fontdue::Metrics,
    bitmap: Vec<u8>,
}

pub struct Font {
    font: fontdue::Font,
    glyphs: HashMap<(char, u32), Glyph>,
}

impl Font {
    pub fn from_bytes(bytes: &[u8]) -> Result<Font, &'static str> {
        let font = fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default())?;
        Ok(Font { font, glyphs: HashMap::new() })
    }

    /// Hack Regular, a monospaced face.
    pub fn mono() -> Font {
        Font::from_bytes(epaint_default_fonts::HACK_REGULAR).expect("embedded font")
    }

    fn glyph(&mut self, ch: char, px: u32) -> &Glyph {
        let font = &self.font;
        self.glyphs.entry((ch, px)).or_insert_with(|| {
            let (metrics, bitmap) = font.rasterize(ch, px as f32);
            Glyph { metrics, bitmap }
        })
    }

    /// Distance from the top of a line to its baseline, in pixels.
    pub fn ascent(&self, px: u32) -> i32 {
        self.font.horizontal_line_metrics(px as f32).map_or(px as i32, |m| m.ascent.round() as i32)
    }

    /// Distance between the baselines of consecutive lines.
    pub fn line_height(&self, px: u32) -> i32 {
        self.font.horizontal_line_metrics(px as f32).map_or(px as i32, |m| m.new_line_size.round() as i32)
    }

    /// Width of `text` in pixels.
    pub fn measure(&mut self, text: &str, px: u32) -> i32 {
        text.chars().map(|c| self.glyph(c, px).metrics.advance_width).sum::<f32>().round() as i32
    }

    /// Draws `text` with its baseline at `baseline`, starting at `x`, and
    /// returns the x where the next character would go.
    pub fn draw(&mut self, canvas: &mut Canvas, x: i32, baseline: i32, text: &str, px: u32, grey: u8) -> i32 {
        let mut pen = x as f32;
        for ch in text.chars() {
            let glyph = self.glyph(ch, px);
            let m = glyph.metrics;
            let left = pen.round() as i32 + m.xmin;
            let top = baseline - m.height as i32 - m.ymin;
            for (i, &coverage) in glyph.bitmap.iter().enumerate() {
                canvas.blend(left + (i % m.width.max(1)) as i32, top + (i / m.width.max(1)) as i32, grey, coverage);
            }
            pen += m.advance_width;
        }
        pen.round() as i32
    }

    /// The longest prefix of `text` that fits in `width` pixels.
    pub fn fit<'t>(&mut self, text: &'t str, px: u32, width: i32) -> &'t str {
        let mut used = 0.0;
        for (i, ch) in text.char_indices() {
            used += self.glyph(ch, px).metrics.advance_width;
            if used > width as f32 {
                return &text[..i];
            }
        }
        text
    }
}

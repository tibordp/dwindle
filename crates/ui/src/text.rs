//! Text: rich text laid out by parley in font classes, and glyphs drawn by
//! swash into our own cache. Nothing outside this module sees either.
//!
//! Apps never pick font files, only a [`FontClass`]; each class is one
//! embedded family. Missing weights and slopes are synthesized.

use std::collections::HashMap;
use std::sync::Arc;

use parley::fontique::{Blob, FontInfoOverride};
use parley::{
    Affinity, Selection,
    Alignment, AlignmentOptions, FontContext, FontFamily, FontStyle, FontWeight, Layout, LayoutContext, PlainEditor,
    PositionedLayoutItem, StyleProperty,
};
use swash::FontRef;
use swash::scale::{Render, ScaleContext, Source};
use swash::zeno::{Angle, Format, Transform};

use crate::geom::{Point, Rect};
use crate::surface::{Grey, Painter};

pub(crate) const ICONS: &[u8] = include_bytes!("../assets/icons.ttf");

/// The kind of face text is set in; the build decides which fonts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FontClass {
    Sans,
    Mono,
    /// Only the icons [`crate::widgets::Icon`] names: scripts/icons.sh makes the font.
    Icons,
}

impl FontClass {
    const ALL: [FontClass; 3] = [FontClass::Sans, FontClass::Mono, FontClass::Icons];

    /// The family name the class is registered under.
    fn family(self) -> &'static str {
        match self {
            FontClass::Sans => "dwindle-sans",
            FontClass::Mono => "dwindle-mono",
            FontClass::Icons => "dwindle-icons",
        }
    }

    /// Placeholders until the faces are chosen on the panel.
    fn fonts(self) -> &'static [&'static [u8]] {
        match self {
            FontClass::Sans => &[epaint_default_fonts::UBUNTU_LIGHT],
            FontClass::Mono => &[epaint_default_fonts::HACK_REGULAR],
            FontClass::Icons => &[ICONS],
        }
    }
}

/// Antialiased text looks thin and grey on e-ink; coverage is raised to
/// this power to darken it.
const CONTRAST: f32 = 0.8;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextStyle {
    pub class: FontClass,
    /// Pixels per em.
    pub size: f32,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub grey: Grey,
}

impl TextStyle {
    pub const fn new(class: FontClass, size: f32) -> TextStyle {
        TextStyle { class, size, bold: false, italic: false, underline: false, grey: 0 }
    }

    pub const fn bold(self) -> TextStyle {
        TextStyle { bold: true, ..self }
    }

    pub const fn italic(self) -> TextStyle {
        TextStyle { italic: true, ..self }
    }

    pub const fn underline(self) -> TextStyle {
        TextStyle { underline: true, ..self }
    }
}

/// A run of text in one style; rich text is a list of them.
#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    pub text: String,
    pub style: TextStyle,
}

impl Span {
    pub fn new(text: impl Into<String>, style: TextStyle) -> Span {
        Span { text: text.into(), style }
    }
}

/// Text laid out for a width, which a text widget keeps and paints from.
/// Cheap to clone: the same text at the same width is laid out once.
#[derive(Clone)]
pub struct TextLayout {
    layout: Arc<Layout<Grey>>,
}

impl TextLayout {
    pub fn width(&self) -> i32 {
        self.layout.width().ceil() as i32
    }

    pub fn height(&self) -> i32 {
        self.layout.height().ceil() as i32
    }

    pub fn lines(&self) -> usize {
        self.layout.len()
    }

    /// Where the first line's baseline is, down from the layout's top.
    pub fn baseline(&self) -> f32 {
        self.layout.lines().next().map_or(0.0, |line| line.metrics().baseline)
    }
}

struct Glyph {
    left: i32,
    top: i32,
    width: i32,
    coverage: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct GlyphKey {
    font: usize,
    index: u32,
    id: u32,
    size: u32,
    embolden: bool,
    skew: i32,
}

/// The key a layout is cached by.
#[derive(Clone, PartialEq, Eq, Hash)]
struct LayoutKey {
    spans: Vec<(String, FontClass, u32, bool, bool, bool, Grey)>,
    width: Option<u32>,
    max_lines: Option<usize>,
}

/// A cell of a monospace grid, in whole pixels: [`Fonts::cell`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub width: i32,
    pub height: i32,
    /// From the cell's top.
    pub baseline: i32,
}

fn mono_face() -> FontRef<'static> {
    FontRef::from_index(FontClass::Mono.fonts()[0], 0).expect("the monospace face")
}

/// Layouts kept for reuse; dropped all at once when there are more.
const LAYOUTS: usize = 512;

/// The fonts, and everything cached about them.
pub struct Fonts {
    layouts: HashMap<LayoutKey, TextLayout>,
    fcx: FontContext,
    lcx: LayoutContext<Grey>,
    scale: ScaleContext,
    glyphs: HashMap<GlyphKey, Glyph>,
    curve: [u8; 256],
    /// The last [`Self::cell`] asked for, and its size: a terminal asks for every cell.
    cell: Option<(u32, Cell)>,
}

impl Default for Fonts {
    fn default() -> Fonts {
        Fonts::new()
    }
}

impl Fonts {
    pub fn new() -> Fonts {
        let mut fcx = FontContext::new();
        for class in FontClass::ALL {
            for font in class.fonts() {
                let info = FontInfoOverride { family_name: Some(class.family()), ..Default::default() };
                fcx.collection.register_fonts(Blob::new(Arc::new(*font)), Some(info));
            }
        }
        let mut curve = [0u8; 256];
        for (i, c) in curve.iter_mut().enumerate() {
            *c = ((i as f32 / 255.0).powf(CONTRAST) * 255.0 + 0.5) as u8;
        }
        Fonts { layouts: HashMap::new(), fcx, lcx: LayoutContext::new(), scale: ScaleContext::new(), glyphs: HashMap::new(), curve, cell: None }
    }

    fn build(&mut self, spans: &[Span], width: Option<f32>) -> Layout<Grey> {
        let text: String = spans.iter().map(|s| s.text.as_str()).collect();
        let mut b = self.lcx.ranged_builder(&mut self.fcx, &text, 1.0, true);
        if let Some(first) = spans.first() {
            b.push_default(StyleProperty::FontSize(first.style.size));
        }
        let mut start = 0;
        for span in spans {
            let range = start..start + span.text.len();
            let s = &span.style;
            b.push(StyleProperty::FontFamily(FontFamily::named(s.class.family())), range.clone());
            b.push(StyleProperty::FontSize(s.size), range.clone());
            b.push(StyleProperty::Brush(s.grey), range.clone());
            if s.bold {
                b.push(StyleProperty::FontWeight(FontWeight::BOLD), range.clone());
            }
            if s.italic {
                b.push(StyleProperty::FontStyle(FontStyle::Italic), range.clone());
            }
            if s.underline {
                b.push(StyleProperty::Underline(true), range.clone());
            }
            start = range.end;
        }
        let mut layout = b.build(&text);
        layout.break_all_lines(width);
        layout.align(Alignment::Start, AlignmentOptions::default());
        layout
    }

    /// Lays out `spans` to fit `width` (or on one line per paragraph without
    /// one). With `max_lines`, text beyond them is cut and the last line
    /// ends in "…".
    pub fn layout(&mut self, spans: &[Span], width: Option<f32>, max_lines: Option<usize>) -> TextLayout {
        let key = LayoutKey {
            spans: spans.iter().map(|s| (s.text.clone(), s.style.class, s.style.size.to_bits(), s.style.bold, s.style.italic, s.style.underline, s.style.grey)).collect(),
            width: width.map(f32::to_bits),
            max_lines,
        };
        if let Some(l) = self.layouts.get(&key) {
            return l.clone();
        }
        let l = TextLayout { layout: Arc::new(self.lay_out(spans, width, max_lines)) };
        if self.layouts.len() >= LAYOUTS {
            self.layouts.clear();
        }
        self.layouts.insert(key, l.clone());
        l
    }

    fn lay_out(&mut self, spans: &[Span], width: Option<f32>, max_lines: Option<usize>) -> Layout<Grey> {
        let layout = self.build(spans, width);
        let Some(max) = max_lines.filter(|&m| m > 0 && layout.len() > m) else { return layout };
        let Some(line) = layout.get(max - 1) else { return layout };
        let last = line.text_range();
        // Measure where the last line has to end for "…" to fit after it.
        let style = spans.last().map(|s| s.style).unwrap_or(TextStyle::new(FontClass::Sans, 16.0));
        let dots = self.build(&[Span::new("…", style)], None).width();
        let limit = width.unwrap_or(f32::MAX) - dots;
        let (mut x, mut cut) = (0.0, last.start);
        'measure: for run in line.runs() {
            for cluster in run.visual_clusters() {
                if x + cluster.advance() > limit {
                    break 'measure;
                }
                x += cluster.advance();
                cut = cluster.text_range().end;
            }
        }
        let measured = self.build(&ellipsized(spans, cut), width);
        if measured.len() <= max {
            return measured;
        }
        // Measuring wasn't enough (it wrapped anyway): look for the cut.
        let text: String = spans.iter().map(|s| s.text.as_str()).collect();
        let cuts: Vec<usize> = (last.start..=last.end).filter(|&i| text.is_char_boundary(i)).collect();
        let fits = |fonts: &mut Fonts, cut: usize| {
            let l = fonts.build(&ellipsized(spans, cut), width);
            (l.len() <= max).then_some(l)
        };
        let (mut lo, mut hi) = (0, cuts.len());
        let mut best = None;
        while lo < hi {
            let mid = (lo + hi) / 2;
            match fits(self, cuts[mid]) {
                Some(l) => {
                    best = Some(l);
                    lo = mid + 1;
                }
                None => hi = mid,
            }
        }
        best.unwrap_or_else(|| self.build(&ellipsized(spans, last.start), width))
    }

    /// The size of a cell of a monospace grid set in [`FontClass::Mono`] at `size` pixels per
    /// em: the face's advance, and its line height, in whole pixels.
    pub fn cell(&mut self, size: f32) -> Cell {
        if let Some((at, cell)) = self.cell
            && at == size.to_bits()
        {
            return cell;
        }
        let face = mono_face();
        let metrics = face.metrics(&[]).scale(size);
        let id = face.charmap().map('M');
        let advance = face.glyph_metrics(&[]).scale(size).advance_width(id);
        let ascent = metrics.ascent.ceil() as i32;
        let height = ascent + metrics.descent.ceil() as i32 + metrics.leading.max(0.0).round() as i32;
        let cell = Cell { width: advance.round().max(1.0) as i32, height, baseline: ascent };
        self.cell = Some((size.to_bits(), cell));
        cell
    }

    /// Paints `c` in a cell of a monospace grid ([`Self::cell`]) whose top-left corner is
    /// `at`, from the glyph cache, without laying anything out: for a terminal, which draws
    /// thousands. Glyphs the monospace face lacks, the sans face draws if it has them.
    pub fn draw_cell(&mut self, painter: &mut Painter, c: char, size: f32, bold: bool, grey: Grey, at: Point) {
        if c == ' ' {
            return;
        }
        let cell = self.cell(size);
        let mut face = mono_face();
        let mut id = face.charmap().map(c);
        if id == 0 {
            let sans = FontRef::from_index(FontClass::Sans.fonts()[0], 0).expect("the sans face");
            let fallback = sans.charmap().map(c);
            if fallback != 0 {
                (face, id) = (sans, fallback);
            }
        }
        let Fonts { scale, glyphs, curve, .. } = self;
        // Drawn at the surface's size, for sharp edges there.
        let size = painter.scale().to_device_f(size);
        let key = GlyphKey { font: face.data.as_ptr() as usize, index: 0, id: u32::from(id), size: size.to_bits(), embolden: bold, skew: 0 };
        let glyph = glyphs.entry(key).or_insert_with(|| {
            let mut scaler = scale.builder(face).size(size).hint(false).build();
            let mut render = Render::new(&[Source::Outline]);
            render.format(Format::Alpha);
            if bold {
                render.embolden(size / 40.0);
            }
            match render.render(&mut scaler, id) {
                Some(image) => Glyph {
                    left: image.placement.left,
                    top: image.placement.top,
                    width: image.placement.width as i32,
                    coverage: image.data.iter().map(|&a| curve[a as usize]).collect(),
                },
                None => Glyph { left: 0, top: 0, width: 0, coverage: Vec::new() },
            }
        });
        let (x, y) = painter.to_surface_f(at.x as f32, (at.y + cell.baseline) as f32);
        painter.mask_on_surface(Point::new(x.round() as i32 + glyph.left, y.round() as i32 - glyph.top), glyph.width, &glyph.coverage, grey);
    }

    /// Paints `text` with the top-left of its box at `at`. Baselines and glyph positions are
    /// rounded to the surface's whole pixels.
    pub fn draw(&mut self, painter: &mut Painter, text: &TextLayout, at: Point) {
        let Fonts { scale, glyphs, curve, .. } = self;
        draw_layout(scale, glyphs, curve, painter, &text.layout, at, None);
    }

    /// Paints `text` as [`Self::draw`] does, all of it in `grey`: to show part of it
    /// inverted, say.
    pub fn draw_in(&mut self, painter: &mut Painter, text: &TextLayout, at: Point, grey: Grey) {
        let Fonts { scale, glyphs, curve, .. } = self;
        draw_layout(scale, glyphs, curve, painter, &text.layout, at, Some(grey));
    }

    /// Where the bytes `range` of the text `text` was laid out from are: a rectangle a line.
    pub fn rects(text: &TextLayout, range: std::ops::Range<usize>) -> Vec<Rect> {
        let start = Selection::from_byte_index(&text.layout, range.start, Affinity::Downstream);
        let end = Selection::from_byte_index(&text.layout, range.end, Affinity::Upstream);
        rects_of(start.extend(end.focus()).geometry(&text.layout))
    }
}

fn draw_layout(
    scale: &mut ScaleContext,
    glyphs: &mut HashMap<GlyphKey, Glyph>,
    curve: &[u8; 256],
    painter: &mut Painter,
    layout: &Layout<Grey>,
    at: Point,
    ink: Option<Grey>,
) {
    {
        for line in layout.lines() {
            for item in line.items() {
                let PositionedLayoutItem::GlyphRun(run) = item else { continue };
                let grey = ink.unwrap_or(run.style().brush);
                if run.style().underline.is_some() {
                    // Below the baseline by a tenth of the size, as thick as a stroke of the text.
                    let size = run.run().font_size();
                    let thickness = (size / 16.0).round().max(2.0) as i32;
                    let y = at.y + (run.baseline() + size / 10.0).round() as i32;
                    let x = at.x + run.offset().round() as i32;
                    painter.fill_rect(Rect::new(x, y, run.advance().round() as i32, thickness), grey);
                }
                let r = run.run();
                let font = r.font();
                // Laid out at its size, drawn at the surface's, for sharp edges there.
                let size = painter.scale().to_device_f(r.font_size());
                let synthesis = r.synthesis();
                let data = font.data.data();
                let Some(face) = FontRef::from_index(data, font.index as usize) else { continue };
                for g in run.positioned_glyphs() {
                    let key = GlyphKey {
                        font: data.as_ptr() as usize,
                        index: font.index,
                        id: g.id,
                        size: size.to_bits(),
                        embolden: synthesis.embolden(),
                        skew: synthesis.skew().unwrap_or(0.0) as i32,
                    };
                    let glyph = glyphs.entry(key).or_insert_with(|| {
                        let mut scaler = scale.builder(face).size(size).hint(false).build();
                        let mut render = Render::new(&[Source::Outline]);
                        render.format(Format::Alpha);
                        if synthesis.embolden() {
                            render.embolden(size / 40.0);
                        }
                        if let Some(skew) = synthesis.skew() {
                            render.transform(Some(Transform::skew(Angle::from_degrees(skew), Angle::ZERO)));
                        }
                        match render.render(&mut scaler, g.id as u16) {
                            Some(image) => Glyph {
                                left: image.placement.left,
                                top: image.placement.top,
                                width: image.placement.width as i32,
                                coverage: image.data.iter().map(|&a| curve[a as usize]).collect(),
                            },
                            None => Glyph { left: 0, top: 0, width: 0, coverage: Vec::new() },
                        }
                    });
                    let (x, y) = painter.to_surface_f(at.x as f32 + g.x, at.y as f32 + g.y);
                    let at = Point::new(x.round() as i32 + glyph.left, y.round() as i32 - glyph.top);
                    painter.mask_on_surface(at, glyph.width, &glyph.coverage, grey);
                }
            }
        }
    }
}

/// A selection in text that's only shown, by byte in the text it was laid out from.
#[derive(Clone)]
pub struct TextSelection(Selection);

fn rects_of(geometry: Vec<(parley::BoundingBox, usize)>) -> Vec<Rect> {
    geometry
        .into_iter()
        .map(|(b, _)| Rect::from_corners(b.x0.floor() as i32, b.y0.floor() as i32, b.x1.ceil() as i32, b.y1.ceil() as i32))
        .filter(|r| r.w > 0 && r.h > 0)
        .collect()
}

impl TextSelection {
    pub fn word_at(text: &TextLayout, at: Point) -> TextSelection {
        TextSelection(Selection::word_from_point(&text.layout, at.x as f32, at.y as f32))
    }

    /// All of `text`, as `layout` was laid out from.
    pub fn all(layout: &TextLayout, text: &str) -> TextSelection {
        let start = Selection::from_byte_index(&layout.layout, 0, Affinity::Downstream);
        let end = Selection::from_byte_index(&layout.layout, text.len(), Affinity::Upstream);
        TextSelection(start.extend(end.focus()))
    }

    pub fn extend_to(&self, text: &TextLayout, at: Point) -> TextSelection {
        TextSelection(self.0.extend_to_point(&text.layout, at.x as f32, at.y as f32))
    }

    /// The same selection, with the end that moves at its start or its end.
    pub fn with_focus_at_start(&self, start: bool) -> TextSelection {
        let (anchor, focus) = (self.0.anchor(), self.0.focus());
        let forward = anchor.index() <= focus.index();
        TextSelection(if forward == start { Selection::new(focus, anchor) } else { self.0 })
    }

    /// The bytes it covers.
    pub fn range(&self) -> std::ops::Range<usize> {
        self.0.text_range()
    }

    /// The rectangles to show it with, one a line.
    pub fn rects(&self, text: &TextLayout) -> Vec<Rect> {
        rects_of(self.0.geometry(&text.layout))
    }
}

/// A change to an [`Editor`]'s text or cursor.
#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    Insert(String),
    Backspace,
    Delete,
    Left,
    Right,
    WordLeft,
    WordRight,
    Home,
    End,
    Up,
    Down,
    /// To the character nearest this point, in the text's coordinates.
    To(Point),
    /// As the moves above, taking the selection's moving end with the cursor.
    SelectLeft,
    SelectRight,
    SelectWordLeft,
    SelectWordRight,
    SelectHome,
    SelectEnd,
    SelectUp,
    SelectDown,
}

/// A line of editable text, with a cursor.
pub struct Editor {
    inner: PlainEditor<Grey>,
}

impl Editor {
    pub fn new(style: TextStyle) -> Editor {
        let mut inner = PlainEditor::new(style.size);
        let styles = inner.edit_styles();
        styles.insert(StyleProperty::FontFamily(FontFamily::named(style.class.family())));
        styles.insert(StyleProperty::Brush(style.grey));
        if style.bold {
            styles.insert(StyleProperty::FontWeight(FontWeight::BOLD));
        }
        if style.italic {
            styles.insert(StyleProperty::FontStyle(FontStyle::Italic));
        }
        inner.set_width(None);
        Editor { inner }
    }

    pub fn select_word_at(&mut self, fonts: &mut Fonts, at: Point) {
        self.inner.driver(&mut fonts.fcx, &mut fonts.lcx).select_word_at_point(at.x as f32, at.y as f32);
    }

    pub fn select_all(&mut self, fonts: &mut Fonts) {
        self.inner.driver(&mut fonts.fcx, &mut fonts.lcx).select_all();
    }

    pub fn extend_to(&mut self, fonts: &mut Fonts, at: Point) {
        self.inner.driver(&mut fonts.fcx, &mut fonts.lcx).extend_selection_to_point(at.x as f32, at.y as f32);
    }

    /// Makes the start or the end of the selection the end that moves.
    pub fn grab_end(&mut self, fonts: &mut Fonts, start: bool) {
        let range = self.inner.raw_selection().text_range();
        let (anchor, focus) = if start { (range.end, range.start) } else { (range.start, range.end) };
        self.inner.driver(&mut fonts.fcx, &mut fonts.lcx).select_byte_range(anchor, focus);
    }

    pub fn collapse(&mut self, fonts: &mut Fonts) {
        self.inner.driver(&mut fonts.fcx, &mut fonts.lcx).collapse_selection();
    }

    pub fn selected_text(&self) -> Option<String> {
        self.inner.selected_text().filter(|t| !t.is_empty()).map(str::to_owned)
    }

    /// The rectangles to show the selection with, one a line.
    pub fn selection_rects(&self) -> Vec<Rect> {
        rects_of(self.inner.selection_geometry())
    }

    /// Wraps at this width, for text of several lines.
    pub fn set_width(&mut self, width: Option<f32>) {
        self.inner.set_width(width);
    }

    pub fn text(&self) -> &str {
        self.inner.raw_text()
    }

    /// Replaces the text; the cursor goes to its end.
    pub fn set_text(&mut self, fonts: &mut Fonts, text: &str) {
        self.inner.set_text(text);
        self.inner.driver(&mut fonts.fcx, &mut fonts.lcx).move_to_text_end();
    }

    /// Where the selection's ends are, as byte indexes, the one that moves last.
    pub fn selection(&self) -> (usize, usize) {
        let s = self.inner.raw_selection();
        (s.anchor().index(), s.focus().index())
    }

    /// The cursor, as a byte index into the text.
    pub fn cursor(&self) -> usize {
        self.inner.raw_selection().focus().index()
    }

    pub fn edit(&mut self, fonts: &mut Fonts, edit: Edit) {
        let mut d = self.inner.driver(&mut fonts.fcx, &mut fonts.lcx);
        match edit {
            Edit::Insert(s) => d.insert_or_replace_selection(&s),
            Edit::Backspace => d.backdelete(),
            Edit::Delete => d.delete(),
            Edit::Left => d.move_left(),
            Edit::Right => d.move_right(),
            Edit::WordLeft => d.move_word_left(),
            Edit::WordRight => d.move_word_right(),
            Edit::Home => d.move_to_text_start(),
            Edit::End => d.move_to_text_end(),
            Edit::Up => d.move_up(),
            Edit::Down => d.move_down(),
            Edit::To(p) => d.move_to_point(p.x as f32, p.y as f32),
            Edit::SelectLeft => d.select_left(),
            Edit::SelectRight => d.select_right(),
            Edit::SelectWordLeft => d.select_word_left(),
            Edit::SelectWordRight => d.select_word_right(),
            Edit::SelectHome => d.select_to_text_start(),
            Edit::SelectEnd => d.select_to_text_end(),
            Edit::SelectUp => d.select_up(),
            Edit::SelectDown => d.select_down(),
        }
    }

    /// Lays the text out again if it changed; before measuring or drawing.
    pub fn refresh(&mut self, fonts: &mut Fonts) {
        self.inner.refresh_layout(&mut fonts.fcx, &mut fonts.lcx);
    }

    /// The text's size on one line, as of the last [`Self::refresh`].
    pub fn size(&self) -> (i32, i32) {
        self.inner.try_layout().map_or((0, 0), |l| (l.width().ceil() as i32, l.height().ceil() as i32))
    }

    /// Where the cursor is drawn: its left edge, top and height.
    pub fn cursor_at(&self) -> (i32, i32, i32) {
        match self.inner.cursor_geometry(1.0) {
            Some(b) => (b.x0.round() as i32, b.y0.round() as i32, (b.y1 - b.y0).round() as i32),
            None => (0, 0, self.size().1),
        }
    }

    pub fn draw(&self, fonts: &mut Fonts, painter: &mut Painter, at: Point) {
        let Fonts { scale, glyphs, curve, .. } = fonts;
        if let Some(layout) = self.inner.try_layout() {
            draw_layout(scale, glyphs, curve, painter, layout, at, None);
        }
    }
}

/// `spans` cut at byte `cut` of their joined text, with "…" after.
fn ellipsized(spans: &[Span], cut: usize) -> Vec<Span> {
    let mut out = Vec::new();
    let mut start = 0;
    for span in spans {
        if start >= cut {
            break;
        }
        let end = (start + span.text.len()).min(cut);
        out.push(Span::new(&span.text[..end - start], span.style));
        start += span.text.len();
    }
    match out.last_mut() {
        Some(last) => {
            let kept = last.text.trim_end().len();
            last.text.truncate(kept);
            last.text.push('…');
        }
        None => out.push(Span::new("…", spans.first().map(|s| s.style).unwrap_or(TextStyle::new(FontClass::Sans, 16.0)))),
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::Rect;
    use crate::surface::Surface;

    const BODY: TextStyle = TextStyle::new(FontClass::Sans, 42.0);

    fn ink(s: &Surface, r: Rect) -> usize {
        let mut n = 0;
        for y in r.y..r.bottom() {
            for x in r.x..r.right() {
                n += (s.get(x, y) < 128) as usize;
            }
        }
        n
    }

    #[test]
    fn text_wraps_to_the_width() {
        let mut fonts = Fonts::new();
        let spans = [Span::new("The quick brown fox jumps over the lazy dog", BODY)];
        let one = fonts.layout(&spans, None, None);
        let wrapped = fonts.layout(&spans, Some(400.0), None);
        assert_eq!(one.lines(), 1);
        assert!(wrapped.lines() > 1 && wrapped.width() <= 400, "{} lines, {} wide", wrapped.lines(), wrapped.width());
        assert!(wrapped.height() > one.height());
    }

    #[test]
    fn too_many_lines_end_in_an_ellipsis() {
        let mut fonts = Fonts::new();
        let spans = [Span::new("one two three four five six seven eight nine ten eleven twelve", BODY)];
        let cut = fonts.layout(&spans, Some(300.0), Some(2));
        assert_eq!(cut.lines(), 2);
        assert!(cut.width() <= 300);
        // Cut between characters, as CSS does, with trailing space dropped.
        assert_eq!(ellipsized(&spans, 10)[0].text, "one two th…");
        assert_eq!(ellipsized(&spans, 8)[0].text, "one two…");
    }

    #[test]
    fn styled_spans_and_classes_draw() {
        let mut fonts = Fonts::new();
        let spans = [
            Span::new("plain ", BODY),
            Span::new("bold ", BODY.bold()),
            Span::new("italic ", BODY.italic()),
            Span::new("mono", TextStyle::new(FontClass::Mono, 42.0)),
        ];
        let text = fonts.layout(&spans, None, None);
        let mut s = Surface::new(text.width() + 20, text.height() + 20, 255);
        fonts.draw(&mut s.painter(), &text, Point::new(10, 10));
        assert!(ink(&s, s.bounds()) > 500, "drew something");
        assert_eq!(ink(&s, Rect::new(0, 0, 10, s.height)), 0, "nothing left of the box");
    }

    #[test]
    fn bold_is_darker_than_regular() {
        let mut fonts = Fonts::new();
        let mut draw = |style: TextStyle| {
            let text = fonts.layout(&[Span::new("mmmmmmmm", style)], None, None);
            let mut s = Surface::new(text.width() + 20, text.height() + 20, 255);
            fonts.draw(&mut s.painter(), &text, Point::new(10, 10));
            ink(&s, s.bounds())
        };
        let (regular, bold) = (draw(BODY), draw(BODY.bold()));
        assert!(bold > regular * 11 / 10, "bold {bold} vs regular {regular}");
    }
}

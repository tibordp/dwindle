//! The widget showing a [`Term`]: its cells in the monospace face, as greys or, for the
//! fastest refreshes, black and white, and what's typed on it as bytes for the program.
//!
//! It keeps a picture of the grid and draws again only the rows whose cells or cursor
//! changed, marking them as feedback, so what a program writes goes out as fast updates
//! that are cleaned up once the screen is still. It sizes itself above whatever covers the
//! bottom of the screen and resizes the terminal to match, so it goes at the bottom.
//! Dragging turns pages of the scrollback; a long press offers Paste; two fingers going
//! apart or together ask for a bigger or smaller face, once they've lifted.

use std::any::Any;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dwindle_ui::geom::{Point, Rect};
use dwindle_ui::input::{Finger, Purpose, Touch, TouchPhase};
use dwindle_ui::surface::{Grey, Surface};
use dwindle_ui::text::Cell as CellSize;
use dwindle_ui::theme;
use dwindle_ui::widget::{Constraints, Event, EventCx, LayoutCx, MenuKind, PaintCx, Size, Status, Tree, Widget, for_me};
use dwindle_ui::widgets::{PictureGesture, Touches};

use crate::keys;
use crate::screen::{Attrs, Cell, Colour, Term};

/// How long a finger stays put for Paste.
const LONG_PRESS: Duration = Duration::from_millis(500);

pub struct Grid<M> {
    term: Arc<Mutex<Term>>,
    size: f32,
    monochrome: bool,
    on_input: fn(Vec<u8>) -> M,
    on_zoom: Option<fn(bool) -> M>,
}

/// The terminal `term`, in a monospace face of `size` pixels per em. What's typed on it
/// goes out through `on_input`.
pub fn grid<M>(term: Arc<Mutex<Term>>, on_input: fn(Vec<u8>) -> M) -> Grid<M> {
    Grid { term, size: 25.0, monochrome: false, on_input, on_zoom: None }
}

impl<M> Grid<M> {
    pub fn size(self, size: f32) -> Grid<M> {
        Grid { size, ..self }
    }

    /// Two fingers going apart (`true`) or together send this, once they've lifted.
    pub fn on_zoom(self, f: fn(bool) -> M) -> Grid<M> {
        Grid { on_zoom: Some(f), ..self }
    }

    /// Black and white only: every refresh can be the fast kind.
    pub fn monochrome(self, monochrome: bool) -> Grid<M> {
        Grid { monochrome, ..self }
    }
}

impl<M: 'static> From<Grid<M>> for dwindle_ui::widget::Element<M> {
    fn from(grid: Grid<M>) -> Self {
        dwindle_ui::widget::Element::new(grid)
    }
}

/// What one row of the picture shows.
#[derive(Clone, PartialEq)]
struct Row {
    cells: Vec<Cell>,
    cursor: Option<usize>,
}

#[derive(Default)]
struct State {
    picture: Option<Surface>,
    cell: Option<CellSize>,
    /// What the picture's rows show, as drawn with `drawn_with`.
    rows: Vec<Option<Row>>,
    drawn_with: (u32, bool),
    /// Rows drawn again at the last layout, for paint to mark.
    marked: Vec<Rect>,
    /// How many lines back into the scrollback it shows.
    back: usize,
    /// The finger down, where it came down, and whether it's still a press.
    finger: Option<(Finger, Point, bool)>,
    /// Every finger, for two going apart or together.
    touches: Touches,
}

impl<M: 'static> Widget<M> for Grid<M> {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(State::default())
    }

    fn focusable(&self) -> bool {
        true
    }

    fn purpose(&self) -> Option<Purpose> {
        Some(Purpose::Terminal)
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let cell = cx.fonts.cell(self.size);
        // Above whatever covers the bottom of the screen, which it goes down to: less than it's
        // given, even if told to fill it, or it would be shifted up into view whole.
        // With no bound, as in a row of its own, it's 24 rows, as terminals are by default.
        let most = if c.max.h > 16 * 1024 { 24 * cell.height } else { c.max.h };
        // Clear of the cover by as much as a focused widget is kept clear of it, so that
        // nothing's shifted.
        let covered = if cx.covered > 0 { cx.covered + theme::SPACE_M } else { 0 };
        let size = Size::new(c.max.w.min(16 * 1024), (most - covered).max(cell.height).min(most));
        let (cols, rows) = ((size.w / cell.width).max(1) as usize, (size.h / cell.height).max(1) as usize);
        let mut term = self.term.lock().unwrap_or_else(|e| e.into_inner());
        term.resize(cols, rows);
        let screen = &mut term.screen;
        let s: &mut State = tree.state_mut();
        // Lines that went into the scrollback while looking back move it on, so what's
        // shown stays put.
        let scrolled = screen.take_scrolled();
        if s.back > 0 {
            s.back = (s.back + scrolled).min(screen.scrollback.len());
        }
        if s.back > screen.scrollback.len() || screen.alternate() {
            s.back = 0;
        }
        let drawn_with = (self.size.to_bits(), self.monochrome);
        if s.picture.as_ref().is_none_or(|p| (p.width, p.height) != (size.w, size.h)) || s.cell != Some(cell) || s.drawn_with != drawn_with {
            s.picture = Some(Surface::new(size.w, size.h, theme::PAPER));
            s.rows = Vec::new();
            s.cell = Some(cell);
            s.drawn_with = drawn_with;
        }
        s.rows.resize(rows, None);
        s.marked.clear();
        let cursor_shows = screen.modes.cursor_visible && s.back == 0;
        let Some(picture) = s.picture.as_mut() else { return size };
        for r in 0..rows {
            // The rows `back` lines up: the end of the scrollback, then the screen.
            let line: &[Cell] = if r < s.back {
                &screen.scrollback[screen.scrollback.len() - s.back + r]
            } else {
                screen.line(r - s.back)
            };
            let cursor = (cursor_shows && r == screen.row).then_some(screen.col);
            if s.rows[r].as_ref().is_some_and(|shown| shown.cells == line && shown.cursor == cursor) {
                continue;
            }
            let area = Rect::new(0, r as i32 * cell.height, size.w, cell.height);
            draw_row(cx, picture, area, cell, self.size, self.monochrome, line, cursor);
            s.marked.push(area);
            s.rows[r] = Some(Row { cells: line.to_vec(), cursor });
        }
        if s.back > 0 {
            // A bar down the right says it's looking back, and how far.
            let total = (screen.scrollback.len() + rows) as i32;
            let (top, len) = ((total - rows as i32 - s.back as i32) * size.h / total, rows as i32 * size.h / total);
            let bar = Rect::new(size.w - 6, top, 6, len.max(8));
            picture.painter().fill_rect(Rect::new(size.w - 6, 0, 6, size.h), theme::PAPER);
            picture.painter().fill_rect(bar, theme::INK);
            s.marked.push(Rect::new(size.w - 6, 0, 6, size.h));
        }
        size
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut dwindle_ui::surface::Painter) {
        let s: &State = tree.state();
        if let Some(picture) = &s.picture {
            p.image(picture, Point::default());
        }
        for &area in &s.marked {
            cx.feedback(p, area);
        }
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<M>, event: &Event) -> Status {
        if !for_me(cx) {
            return Status::Ignored;
        }
        let rows = tree.state::<State>().rows.len();
        let cell = tree.state::<State>().cell;
        let s: &mut State = tree.state_mut();
        // Two fingers are a pinch, not a press, a page turned or a paste.
        if let Event::Touch(t) = event {
            let gesture = s.touches.touch(t.finger, t.at, t.phase);
            if s.touches.most() >= 2 {
                s.finger = None;
                if t.phase == TouchPhase::Down {
                    cx.capture(t.finger);
                }
                if let (Some(PictureGesture::Pinch { apart, .. }), Some(f)) = (gesture, self.on_zoom) {
                    cx.publish(f(apart));
                }
                return Status::Handled;
            }
        }
        if let Event::Cancel(finger) = event {
            s.touches.cancel(*finger);
        }
        match event {
            Event::Touch(Touch { finger, at, phase: TouchPhase::Down }) => {
                cx.capture(*finger);
                cx.focus();
                s.finger = Some((*finger, *at, true));
                cx.timer(LONG_PRESS);
            }
            Event::Touch(Touch { finger, at, phase: TouchPhase::Move }) => {
                if let Some((f, from, still)) = &mut s.finger
                    && f == finger
                    && (at.y - from.y).abs() + (at.x - from.x).abs() > 24
                {
                    *still = false;
                }
            }
            Event::Touch(Touch { finger, at, phase: TouchPhase::Up }) => {
                if let Some((f, from, _)) = s.finger.take_if(|(f, ..)| f == finger)
                    && let Some(cell) = cell
                {
                    let _ = f;
                    // A drag of more than a couple of lines turns a page of the scrollback:
                    // down goes back, up comes forward.
                    let dy = at.y - from.y;
                    if dy.abs() > 2 * cell.height {
                        let page = rows.saturating_sub(2).max(1);
                        let most = self.term.lock().map_or(0, |t| if t.screen.alternate() { 0 } else { t.screen.scrollback.len() });
                        s.back = if dy > 0 { (s.back + page).min(most) } else { s.back.saturating_sub(page) };
                        cx.invalidate();
                    }
                }
            }
            Event::Cancel(finger) => {
                s.finger.take_if(|(f, ..)| f == finger);
            }
            Event::Timer => {
                if let Some((_, at, true)) = s.finger
                    && !cx.has_menu()
                {
                    cx.open_menu(Rect::new(at.x, at.y, 1, 1), vec!["Paste".to_owned()], MenuKind::List);
                    s.finger = None;
                }
            }
            Event::Menu(0) => cx.paste(),
            Event::Paste(text) => {
                let modes = self.term.lock().map(|t| t.screen.modes).unwrap_or_default();
                back_to_now(s, cx);
                cx.publish((self.on_input)(keys::paste(text, &modes)));
            }
            Event::Key(key) => {
                let modes = self.term.lock().map(|t| t.screen.modes).unwrap_or_default();
                let bytes = keys::encode(key, &modes);
                if !bytes.is_empty() {
                    back_to_now(s, cx);
                    cx.publish((self.on_input)(bytes));
                }
            }
            _ => return Status::Ignored,
        }
        Status::Handled
    }
}

/// Typing shows what's happening now, wherever the scrollback was.
fn back_to_now<M>(s: &mut State, cx: &mut EventCx<M>) {
    if s.back > 0 {
        s.back = 0;
        cx.invalidate();
    }
}

/// One row of cells into the picture.
#[allow(clippy::too_many_arguments)]
fn draw_row(cx: &mut LayoutCx, picture: &mut Surface, area: Rect, cell: CellSize, size: f32, monochrome: bool, line: &[Cell], cursor: Option<usize>) {
    let mut p = picture.painter();
    p.fill_rect(area, theme::PAPER);
    for (col, c) in line.iter().enumerate() {
        let x = col as i32 * cell.width;
        if x + cell.width > area.w {
            break;
        }
        let (mut fg, mut bg) = greys(&c.attrs, monochrome);
        if cursor == Some(col) {
            (fg, bg) = (bg, fg);
        }
        let box_ = Rect::new(x, area.y, cell.width, cell.height);
        if bg != theme::PAPER {
            p.fill_rect(box_, bg);
        }
        if !c.attrs.hidden {
            cx.fonts.draw_cell(&mut p, c.c, size, c.attrs.bold, fg, Point::new(x, area.y));
        }
        if c.attrs.underline {
            p.fill_rect(Rect::new(x, area.y + cell.baseline + 2, cell.width, 2), fg);
        }
        if c.attrs.strike {
            p.fill_rect(Rect::new(x, area.y + cell.baseline * 2 / 3, cell.width, 2), fg);
        }
    }
}

/// A colour's light, from black to white.
fn light(colour: Colour, default: u8) -> u8 {
    let (r, g, b) = match colour {
        Colour::Default => return default,
        Colour::Indexed(n @ 0..=15) => {
            const NAMED: [(u8, u8, u8); 16] = [
                (0, 0, 0),
                (205, 0, 0),
                (0, 205, 0),
                (205, 205, 0),
                (0, 0, 238),
                (205, 0, 205),
                (0, 205, 205),
                (229, 229, 229),
                (127, 127, 127),
                (255, 0, 0),
                (0, 255, 0),
                (255, 255, 0),
                (92, 92, 255),
                (255, 0, 255),
                (0, 255, 255),
                (255, 255, 255),
            ];
            NAMED[usize::from(n)]
        }
        Colour::Indexed(n @ 16..=231) => {
            let level = |v: u8| if v == 0 { 0 } else { 55 + 40 * v };
            let n = n - 16;
            (level(n / 36), level(n / 6 % 6), level(n % 6))
        }
        Colour::Indexed(n) => {
            let v = 8 + 10 * (n - 232);
            (v, v, v)
        }
        Colour::Rgb(r, g, b) => (r, g, b),
    };
    ((299 * u32::from(r) + 587 * u32::from(g) + 114 * u32::from(b)) / 1000) as u8
}

/// The greys a cell is drawn in, text and background. Colours keep their order of light,
/// but text stays dark on a light background and light on a dark one, whatever colour it
/// was, as e-ink shows little between. Black and white only goes all the way.
fn greys(attrs: &Attrs, monochrome: bool) -> (Grey, Grey) {
    let (mut fg, mut bg) = (light(attrs.fg, 0), light(attrs.bg, 255));
    if attrs.inverse {
        (fg, bg) = (bg, fg);
    }
    let light_on_dark = bg < fg;
    if monochrome {
        return if light_on_dark { (theme::PAPER, theme::INK) } else { (theme::INK, theme::PAPER) };
    }
    let scale = |v: u8, from: u32, span: u32| (from + u32::from(v) * span / 255) as Grey;
    if light_on_dark {
        let fg = scale(fg, 200, 55);
        (if attrs.dim { fg - 60 } else { fg }, scale(bg, 0, 64))
    } else {
        let fg = scale(fg, 0, 90);
        (if attrs.dim { fg + 60 } else { fg }, scale(bg, 191, 64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_keep_text_readable_either_way_round() {
        let plain = Attrs::default();
        assert_eq!(greys(&plain, false), (0, 255));
        // Red text on the default background: dark.
        let red = Attrs { fg: Colour::Indexed(1), ..plain };
        assert!(greys(&red, false).0 < 40);
        // Bright yellow on blue: light on dark, and far apart.
        let (fg, bg) = greys(&Attrs { fg: Colour::Indexed(11), bg: Colour::Indexed(4), ..plain }, false);
        assert!(fg.abs_diff(bg) > 150, "{fg} on {bg}");
        // White on black, as a status line: light on dark.
        let (fg, bg) = greys(&Attrs { fg: Colour::Indexed(15), bg: Colour::Indexed(0), ..plain }, false);
        assert!(fg > 200 && bg < 64);
        assert_eq!(greys(&Attrs { inverse: true, ..plain }, true), (255, 0));
    }

    #[test]
    fn two_fingers_ask_for_a_bigger_or_smaller_face_and_turn_no_page() {
        use dwindle_ui::runtime::Ui;

        #[derive(Clone, Debug, PartialEq)]
        enum Out {
            Typed,
            Zoom(bool),
        }
        let term = Arc::new(Mutex::new(Term::new(80, 24)));
        let root: dwindle_ui::widget::Element<Out> = grid(term, |_| Out::Typed).on_zoom(Out::Zoom).into();
        let mut ui = Ui::new(root, 1000, 1400);
        ui.render();
        let t = |ui: &mut Ui<Out>, finger, x, y, phase, ms| ui.touch(Touch { finger, at: Point::new(x, y), phase }, Duration::from_millis(ms));
        // Apart: one finger, then a second, both moving out, lifting one after the other.
        t(&mut ui, 0, 400, 600, TouchPhase::Down, 0);
        t(&mut ui, 1, 600, 600, TouchPhase::Down, 20);
        t(&mut ui, 0, 200, 600, TouchPhase::Move, 100);
        t(&mut ui, 1, 800, 900, TouchPhase::Move, 100);
        t(&mut ui, 0, 200, 600, TouchPhase::Up, 200);
        t(&mut ui, 1, 800, 900, TouchPhase::Up, 220);
        assert_eq!(ui.output(), [Out::Zoom(true)]);
        // Together.
        t(&mut ui, 0, 200, 600, TouchPhase::Down, 1000);
        t(&mut ui, 1, 800, 600, TouchPhase::Down, 1000);
        t(&mut ui, 0, 450, 600, TouchPhase::Move, 1100);
        t(&mut ui, 1, 550, 600, TouchPhase::Move, 1100);
        t(&mut ui, 1, 550, 600, TouchPhase::Up, 1200);
        t(&mut ui, 0, 450, 600, TouchPhase::Up, 1200);
        assert_eq!(ui.output(), [Out::Zoom(false)]);
        // Held still, two fingers ask for nothing.
        t(&mut ui, 0, 400, 600, TouchPhase::Down, 2000);
        t(&mut ui, 1, 600, 600, TouchPhase::Down, 2000);
        ui.tick(Duration::from_millis(3000));
        t(&mut ui, 0, 400, 600, TouchPhase::Up, 3000);
        t(&mut ui, 1, 600, 600, TouchPhase::Up, 3000);
        assert!(ui.output().is_empty());
    }
}


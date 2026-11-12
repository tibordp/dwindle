//! The screen a program on a terminal sees: a grid of cells, a cursor, and the modes it's set,
//! as `xterm-256color` describes them. Bytes go in through [`Term::feed`]; changed rows are
//! marked for the widget that draws them.
//!
//! This covers the features xterm-256color's terminfo promises, and the requests programs make
//! of it: scroll regions, inserting and deleting, attributes and 256 colours and truecolour,
//! the alternate screen, the DEC line-drawing set, the cursor and keypad modes, bracketed
//! paste, titles, and answers to the device attribute and cursor position requests. Every
//! character takes one cell: wide ones aren't told apart.

use std::collections::VecDeque;

/// A colour as a program gives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Colour {
    #[default]
    Default,
    /// One of the 256: the first 16 are the named ones.
    Indexed(u8),
    Rgb(u8, u8, u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Attrs {
    pub fg: Colour,
    pub bg: Colour,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
    pub hidden: bool,
    pub strike: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub c: char,
    pub attrs: Attrs,
}

impl Default for Cell {
    fn default() -> Cell {
        Cell { c: ' ', attrs: Attrs::default() }
    }
}

pub type Line = Vec<Cell>;

/// Which mouse events a program asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Mouse {
    #[default]
    Off,
    /// Presses and releases.
    Clicks,
    /// And movement with a button down.
    Drags,
    /// And all movement.
    All,
}

/// The modes a program can set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Modes {
    pub autowrap: bool,
    /// Arrows send `ESC O A` rather than `ESC [ A`.
    pub app_cursor: bool,
    pub app_keypad: bool,
    pub cursor_visible: bool,
    pub bracketed_paste: bool,
    /// The cursor's row and the scroll region go together.
    pub origin: bool,
    pub insert: bool,
    pub mouse: Mouse,
    /// Mouse reports as `ESC [ < … M`.
    pub sgr_mouse: bool,
}

impl Default for Modes {
    fn default() -> Modes {
        Modes {
            autowrap: true,
            app_cursor: false,
            app_keypad: false,
            cursor_visible: true,
            bracketed_paste: false,
            origin: false,
            insert: false,
            mouse: Mouse::Off,
            sgr_mouse: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum Charset {
    #[default]
    Ascii,
    /// DEC special graphics: line drawing.
    Lines,
}

#[derive(Clone, Copy, Debug, Default)]
struct Saved {
    col: usize,
    row: usize,
    attrs: Attrs,
    pending_wrap: bool,
    origin: bool,
    charsets: [Charset; 2],
    shifted: bool,
}

/// The state: the screen's contents and the modes the program's set.
pub struct Screen {
    pub cols: usize,
    pub rows: usize,
    lines: Vec<Line>,
    /// The main screen's lines while the alternate one is up.
    main: Option<Vec<Line>>,
    /// Lines scrolled off the top of the main screen, oldest first.
    pub scrollback: VecDeque<Line>,
    pub scrollback_most: usize,
    pub col: usize,
    pub row: usize,
    /// The last column was written: the next character goes on the next line.
    pending_wrap: bool,
    attrs: Attrs,
    saved: Saved,
    saved_alternate: Saved,
    /// The scroll region, inclusive.
    top: usize,
    bottom: usize,
    pub modes: Modes,
    charsets: [Charset; 2],
    /// G1 is in use (SO), not G0.
    shifted: bool,
    tabs: Vec<bool>,
    last: Option<char>,
    pub title: String,
    /// Rows changed since [`Self::take_changed`].
    changed: Vec<bool>,
    /// Lines went into the scrollback since [`Self::take_scrolled`].
    scrolled: usize,
    responses: Vec<u8>,
    pub bell: bool,
}

impl Screen {
    pub fn new(cols: usize, rows: usize) -> Screen {
        let (cols, rows) = (cols.max(1), rows.max(1));
        Screen {
            cols,
            rows,
            lines: vec![vec![Cell::default(); cols]; rows],
            main: None,
            scrollback: VecDeque::new(),
            scrollback_most: 2000,
            col: 0,
            row: 0,
            pending_wrap: false,
            attrs: Attrs::default(),
            saved: Saved::default(),
            saved_alternate: Saved::default(),
            top: 0,
            bottom: rows - 1,
            modes: Modes::default(),
            charsets: [Charset::Ascii; 2],
            shifted: false,
            tabs: (0..cols).map(|c| c % 8 == 0).collect(),
            last: None,
            title: String::new(),
            changed: vec![true; rows],
            scrolled: 0,
            responses: Vec::new(),
            bell: false,
        }
    }

    pub fn line(&self, row: usize) -> &[Cell] {
        &self.lines[row]
    }

    /// Whether the alternate screen is up, which has no scrollback.
    pub fn alternate(&self) -> bool {
        self.main.is_some()
    }

    /// Which rows changed since this was last asked, and forgets.
    pub fn take_changed(&mut self) -> Vec<bool> {
        std::mem::replace(&mut self.changed, vec![false; self.rows])
    }

    /// How many lines went into the scrollback since this was last asked.
    pub fn take_scrolled(&mut self) -> usize {
        std::mem::take(&mut self.scrolled)
    }

    /// Answers to the program's requests: to write back to it.
    pub fn take_responses(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.responses)
    }

    fn touch(&mut self, row: usize) {
        if let Some(c) = self.changed.get_mut(row) {
            *c = true;
        }
    }

    fn touch_all(&mut self) {
        self.changed.iter_mut().for_each(|c| *c = true);
    }

    /// A blank as erasing leaves it: in the background colour that's set, as xterm does.
    fn blank(&self) -> Cell {
        Cell { c: ' ', attrs: Attrs { bg: self.attrs.bg, ..Attrs::default() } }
    }

    /// A new size, as the window's changed: lines are cut or filled out on the right, and
    /// rows go from the bottom while they're blank below the cursor, and then into the
    /// scrollback from the top, so the cursor stays where it was among the lines around it.
    pub fn resize(&mut self, cols: usize, rows: usize) {
        let (cols, rows) = (cols.max(1), rows.max(1));
        if (cols, rows) == (self.cols, self.rows) {
            return;
        }
        for line in self.lines.iter_mut().chain(self.main.iter_mut().flatten()) {
            line.resize(cols, Cell::default());
        }
        while self.lines.len() > rows {
            if self.lines.len() - 1 > self.row && self.lines.last().is_some_and(|l| l.iter().all(|c| c.c == ' ')) {
                self.lines.pop();
            } else {
                let gone = self.lines.remove(0);
                if self.main.is_none() {
                    self.push_scrollback(gone);
                }
                self.row = self.row.saturating_sub(1);
            }
        }
        while self.lines.len() < rows {
            self.lines.push(vec![Cell::default(); cols]);
        }
        if let Some(main) = &mut self.main {
            main.truncate(rows);
            while main.len() < rows {
                main.push(vec![Cell::default(); cols]);
            }
        }
        self.cols = cols;
        self.rows = rows;
        self.col = self.col.min(cols - 1);
        self.row = self.row.min(rows - 1);
        self.pending_wrap = false;
        self.top = 0;
        self.bottom = rows - 1;
        self.tabs = (0..cols).map(|c| c % 8 == 0).collect();
        self.changed = vec![true; rows];
    }

    fn push_scrollback(&mut self, line: Line) {
        self.scrollback.push_back(line);
        self.scrolled += 1;
        while self.scrollback.len() > self.scrollback_most {
            self.scrollback.pop_front();
        }
    }

    /// Up by `n` within the scroll region: lines going off the top of the main screen's whole
    /// height go into the scrollback.
    fn scroll_up(&mut self, n: usize) {
        let n = n.min(self.bottom - self.top + 1);
        for _ in 0..n {
            let gone = self.lines.remove(self.top);
            if self.top == 0 && self.main.is_none() {
                self.push_scrollback(gone);
            }
            self.lines.insert(self.bottom, vec![self.blank(); self.cols]);
        }
        for row in self.top..=self.bottom {
            self.touch(row);
        }
    }

    fn scroll_down(&mut self, n: usize) {
        let n = n.min(self.bottom - self.top + 1);
        for _ in 0..n {
            self.lines.remove(self.bottom);
            self.lines.insert(self.top, vec![self.blank(); self.cols]);
        }
        for row in self.top..=self.bottom {
            self.touch(row);
        }
    }

    /// Down a line, scrolling at the bottom of the region.
    fn index(&mut self) {
        if self.row == self.bottom {
            self.scroll_up(1);
        } else if self.row + 1 < self.rows {
            self.row += 1;
        }
    }

    fn reverse_index(&mut self) {
        if self.row == self.top {
            self.scroll_down(1);
        } else {
            self.row = self.row.saturating_sub(1);
        }
    }

    /// The rows the cursor may go to: the region, in origin mode.
    fn limits(&self) -> (usize, usize) {
        if self.modes.origin { (self.top, self.bottom) } else { (0, self.rows - 1) }
    }

    fn go(&mut self, col: usize, row: usize) {
        let (top, bottom) = self.limits();
        self.col = col.min(self.cols - 1);
        self.row = (row + top).min(bottom);
        self.pending_wrap = false;
    }

    fn put(&mut self, c: char) {
        let c = match self.charsets[usize::from(self.shifted)] {
            Charset::Lines => lines(c),
            Charset::Ascii => c,
        };
        if self.pending_wrap && self.modes.autowrap {
            self.col = 0;
            self.index();
        }
        self.pending_wrap = false;
        let (row, col, attrs) = (self.row, self.col, self.attrs);
        let line = &mut self.lines[row];
        if self.modes.insert {
            line.insert(col, Cell::default());
            line.truncate(self.cols);
        }
        line[col] = Cell { c, attrs };
        self.touch(row);
        if col + 1 < self.cols {
            self.col += 1;
        } else {
            self.pending_wrap = true;
        }
        self.last = Some(c);
    }

    fn erase_in_line(&mut self, row: usize, from: usize, to: usize) {
        let blank = self.blank();
        let to = to.min(self.cols);
        if from < to {
            self.lines[row][from..to].fill(blank);
            self.touch(row);
        }
    }

    fn save(&mut self) {
        let saved = Saved {
            col: self.col,
            row: self.row,
            attrs: self.attrs,
            pending_wrap: self.pending_wrap,
            origin: self.modes.origin,
            charsets: self.charsets,
            shifted: self.shifted,
        };
        if self.main.is_some() { self.saved_alternate = saved } else { self.saved = saved }
    }

    fn restore(&mut self) {
        let s = if self.main.is_some() { self.saved_alternate } else { self.saved };
        self.col = s.col.min(self.cols - 1);
        self.row = s.row.min(self.rows - 1);
        self.attrs = s.attrs;
        self.pending_wrap = s.pending_wrap;
        self.modes.origin = s.origin;
        self.charsets = s.charsets;
        self.shifted = s.shifted;
    }

    /// Onto the alternate screen, or back off it.
    fn alternate_screen(&mut self, on: bool, clear: bool) {
        if on == self.main.is_some() {
            return;
        }
        if on {
            let blank = vec![vec![Cell::default(); self.cols]; self.rows];
            self.main = Some(std::mem::replace(&mut self.lines, blank));
        } else if let Some(main) = self.main.take() {
            self.lines = main;
        }
        if clear && on {
            for line in &mut self.lines {
                line.fill(Cell::default());
            }
        }
        self.top = 0;
        self.bottom = self.rows - 1;
        self.touch_all();
    }

    fn reset(&mut self) {
        let mut fresh = Screen::new(self.cols, self.rows);
        fresh.scrollback = std::mem::take(&mut self.scrollback);
        fresh.scrollback_most = self.scrollback_most;
        *self = fresh;
    }

    fn mode(&mut self, private: bool, mode: u16, on: bool) {
        match (private, mode) {
            (true, 1) => self.modes.app_cursor = on,
            (true, 6) => {
                self.modes.origin = on;
                self.go(0, 0);
            }
            (true, 7) => self.modes.autowrap = on,
            (true, 25) => {
                self.modes.cursor_visible = on;
                self.touch(self.row);
            }
            (true, 47 | 1047) => self.alternate_screen(on, mode == 1047),
            (true, 1048) => {
                if on { self.save() } else { self.restore() }
            }
            (true, 1049) => {
                if on {
                    self.save();
                    self.alternate_screen(true, true);
                } else {
                    self.alternate_screen(false, false);
                    self.restore();
                }
            }
            (true, 66) => self.modes.app_keypad = on,
            (true, 1000) => self.modes.mouse = if on { Mouse::Clicks } else { Mouse::Off },
            (true, 1002) => self.modes.mouse = if on { Mouse::Drags } else { Mouse::Off },
            (true, 1003) => self.modes.mouse = if on { Mouse::All } else { Mouse::Off },
            (true, 1006) => self.modes.sgr_mouse = on,
            (true, 2004) => self.modes.bracketed_paste = on,
            (false, 4) => self.modes.insert = on,
            _ => {}
        }
    }

    fn sgr(&mut self, params: &vte::Params) {
        let mut it = params.iter().peekable();
        if params.is_empty() {
            self.attrs = Attrs::default();
            return;
        }
        while let Some(param) = it.next() {
            let a = &mut self.attrs;
            match param[0] {
                0 => *a = Attrs::default(),
                1 => a.bold = true,
                2 => a.dim = true,
                3 => a.italic = true,
                4 => a.underline = param.get(1).is_none_or(|&style| style != 0),
                7 => a.inverse = true,
                8 => a.hidden = true,
                9 => a.strike = true,
                21 => a.underline = true,
                22 => (a.bold, a.dim) = (false, false),
                23 => a.italic = false,
                24 => a.underline = false,
                27 => a.inverse = false,
                28 => a.hidden = false,
                29 => a.strike = false,
                n @ 30..=37 => a.fg = Colour::Indexed((n - 30) as u8),
                39 => a.fg = Colour::Default,
                n @ 40..=47 => a.bg = Colour::Indexed((n - 40) as u8),
                49 => a.bg = Colour::Default,
                n @ 90..=97 => a.fg = Colour::Indexed((n - 90 + 8) as u8),
                n @ 100..=107 => a.bg = Colour::Indexed((n - 100 + 8) as u8),
                n @ (38 | 48) => {
                    // Either as subparameters (38:5:n, 38:2::r:g:b) or as the ones after.
                    let colour = if param.len() > 1 {
                        extended(&param[1..])
                    } else {
                        match it.next().map(|p| p[0]) {
                            Some(5) => it.next().map(|p| Colour::Indexed(p[0] as u8)),
                            Some(2) => {
                                let mut c = || it.next().map_or(0, |p| p[0] as u8);
                                Some(Colour::Rgb(c(), c(), c()))
                            }
                            _ => None,
                        }
                    };
                    if let Some(colour) = colour {
                        if n == 38 { a.fg = colour } else { a.bg = colour }
                    }
                }
                _ => {}
            }
        }
    }
}

/// `5:n` or `2:[colourspace]:r:g:b`, after a 38 or 48.
fn extended(sub: &[u16]) -> Option<Colour> {
    match sub {
        [5, n, ..] => Some(Colour::Indexed(*n as u8)),
        [2, _, r, g, b, ..] => Some(Colour::Rgb(*r as u8, *g as u8, *b as u8)),
        [2, r, g, b] => Some(Colour::Rgb(*r as u8, *g as u8, *b as u8)),
        _ => None,
    }
}

/// The DEC special graphics set, for the characters it changes.
fn lines(c: char) -> char {
    match c {
        '`' => '◆',
        'a' => '▒',
        'f' => '°',
        'g' => '±',
        'j' => '┘',
        'k' => '┐',
        'l' => '┌',
        'm' => '└',
        'n' => '┼',
        'o' => '⎺',
        'p' => '⎻',
        'q' => '─',
        'r' => '⎼',
        's' => '⎽',
        't' => '├',
        'u' => '┤',
        'v' => '┴',
        'w' => '┬',
        'x' => '│',
        'y' => '≤',
        'z' => '≥',
        '{' => 'π',
        '|' => '≠',
        '}' => '£',
        '~' => '·',
        c => c,
    }
}

impl vte::Perform for Screen {
    fn print(&mut self, c: char) {
        self.put(c);
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            0x07 => self.bell = true,
            0x08 => {
                self.col = self.col.saturating_sub(1);
                self.pending_wrap = false;
            }
            0x09 => {
                let next = (self.col + 1..self.cols).find(|&c| self.tabs[c]).unwrap_or(self.cols - 1);
                self.col = next;
            }
            0x0a..=0x0c => {
                self.index();
                self.pending_wrap = false;
            }
            0x0d => {
                self.col = 0;
                self.pending_wrap = false;
            }
            0x0e => self.shifted = true,
            0x0f => self.shifted = false,
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, params: &vte::Params, intermediates: &[u8], ignore: bool, action: char) {
        if ignore {
            return;
        }
        let private = intermediates.first() == Some(&b'?');
        let values: Vec<u16> = params.iter().map(|p| p[0]).collect();
        // The first parameter, defaulting to 1 for a 0 or none, as counts and positions do.
        let n = |i: usize| values.get(i).copied().filter(|&v| v != 0).unwrap_or(1) as usize;
        let raw = |i: usize| values.get(i).copied().unwrap_or(0);
        match (intermediates, action) {
            (b"", '@') => {
                let (row, col, blank) = (self.row, self.col, self.blank());
                let line = &mut self.lines[row];
                for _ in 0..n(0).min(self.cols - col) {
                    line.insert(col, blank);
                }
                line.truncate(self.cols);
                self.touch(row);
            }
            (b"", 'A') => {
                let top = if self.row >= self.top { self.top } else { 0 };
                self.row = self.row.saturating_sub(n(0)).max(top);
                self.pending_wrap = false;
            }
            (b"", 'B') => {
                let bottom = if self.row <= self.bottom { self.bottom } else { self.rows - 1 };
                self.row = (self.row + n(0)).min(bottom);
                self.pending_wrap = false;
            }
            (b"", 'C') => {
                self.col = (self.col + n(0)).min(self.cols - 1);
                self.pending_wrap = false;
            }
            (b"", 'D') => {
                self.col = self.col.saturating_sub(n(0));
                self.pending_wrap = false;
            }
            (b"", 'E') => {
                self.row = (self.row + n(0)).min(self.rows - 1);
                self.col = 0;
                self.pending_wrap = false;
            }
            (b"", 'F') => {
                self.row = self.row.saturating_sub(n(0));
                self.col = 0;
                self.pending_wrap = false;
            }
            (b"", 'G' | '`') => {
                self.col = (n(0) - 1).min(self.cols - 1);
                self.pending_wrap = false;
            }
            (b"", 'H' | 'f') => self.go(n(1) - 1, n(0) - 1),
            (b"", 'd') => {
                let col = self.col;
                self.go(col, n(0) - 1);
            }
            (b"", 'J') => {
                let (row, col) = (self.row, self.col);
                match raw(0) {
                    0 => {
                        self.erase_in_line(row, col, self.cols);
                        for r in row + 1..self.rows {
                            self.erase_in_line(r, 0, self.cols);
                        }
                    }
                    1 => {
                        for r in 0..row {
                            self.erase_in_line(r, 0, self.cols);
                        }
                        self.erase_in_line(row, 0, col + 1);
                    }
                    2 => {
                        for r in 0..self.rows {
                            self.erase_in_line(r, 0, self.cols);
                        }
                    }
                    3 => self.scrollback.clear(),
                    _ => {}
                }
            }
            (b"", 'K') => {
                let (row, col) = (self.row, self.col);
                match raw(0) {
                    0 => self.erase_in_line(row, col, self.cols),
                    1 => self.erase_in_line(row, 0, col + 1),
                    2 => self.erase_in_line(row, 0, self.cols),
                    _ => {}
                }
            }
            (b"", 'L' | 'M') if (self.top..=self.bottom).contains(&self.row) => {
                // As scrolling a region that starts at the cursor.
                let top = std::mem::replace(&mut self.top, self.row);
                if action == 'L' { self.scroll_down(n(0)) } else { self.scroll_up_within(n(0)) }
                self.top = top;
                self.col = 0;
                self.pending_wrap = false;
            }
            (b"", 'P') => {
                let (row, col, blank) = (self.row, self.col, self.blank());
                let line = &mut self.lines[row];
                for _ in 0..n(0).min(self.cols - col) {
                    line.remove(col);
                    line.push(blank);
                }
                self.touch(row);
            }
            (b"", 'S') => self.scroll_up(n(0)),
            (b"", 'T') => self.scroll_down(n(0)),
            (b"", 'X') => {
                let (row, col) = (self.row, self.col);
                self.erase_in_line(row, col, col + n(0));
            }
            (b"", 'Z') => {
                for _ in 0..n(0) {
                    self.col = (0..self.col).rev().find(|&c| self.tabs[c]).unwrap_or(0);
                }
            }
            (b"", 'b') => {
                if let Some(c) = self.last {
                    for _ in 0..n(0) {
                        self.put(c);
                    }
                }
            }
            (b"", 'c') if raw(0) == 0 => self.responses.extend_from_slice(b"\x1b[?62;22c"),
            (b">", 'c') if raw(0) == 0 => self.responses.extend_from_slice(b"\x1b[>1;10;0c"),
            (b"", 'g') => match raw(0) {
                0 => {
                    let col = self.col;
                    self.tabs[col] = false;
                }
                3 => self.tabs.fill(false),
                _ => {}
            },
            (b"" | b"?", 'h' | 'l') => {
                for &mode in &values {
                    self.mode(private, mode, action == 'h');
                }
            }
            (b"", 'm') => self.sgr(params),
            (b"", 'n') => match raw(0) {
                5 => self.responses.extend_from_slice(b"\x1b[0n"),
                6 => {
                    let (top, _) = self.limits();
                    let at = format!("\x1b[{};{}R", self.row - top + 1, self.col + 1);
                    self.responses.extend_from_slice(at.as_bytes());
                }
                _ => {}
            },
            (b"", 'r') => {
                let top = n(0) - 1;
                let bottom = values.get(1).copied().filter(|&v| v != 0).map_or(self.rows, usize::from) - 1;
                if top < bottom && bottom < self.rows {
                    (self.top, self.bottom) = (top, bottom);
                    self.go(0, 0);
                }
            }
            (b"", 's') => self.save(),
            (b"", 'u') => self.restore(),
            (b"!", 'p') => {
                self.modes = Modes::default();
                self.attrs = Attrs::default();
                self.top = 0;
                self.bottom = self.rows - 1;
                self.charsets = [Charset::Ascii; 2];
                self.shifted = false;
            }
            _ => {}
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], ignore: bool, byte: u8) {
        if ignore {
            return;
        }
        match (intermediates, byte) {
            (b"", b'7') => self.save(),
            (b"", b'8') => {
                self.restore();
                self.touch_all();
            }
            (b"", b'D') => self.index(),
            (b"", b'E') => {
                self.col = 0;
                self.index();
            }
            (b"", b'M') => self.reverse_index(),
            (b"", b'H') => {
                let col = self.col;
                self.tabs[col] = true;
            }
            (b"", b'c') => self.reset(),
            (b"", b'=') => self.modes.app_keypad = true,
            (b"", b'>') => self.modes.app_keypad = false,
            (b"(", b'0') => self.charsets[0] = Charset::Lines,
            (b"(", _) => self.charsets[0] = Charset::Ascii,
            (b")", b'0') => self.charsets[1] = Charset::Lines,
            (b")", _) => self.charsets[1] = Charset::Ascii,
            _ => {}
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], _bell_terminated: bool) {
        if let [b"0" | b"2", title, ..] = params {
            self.title = String::from_utf8_lossy(title).into_owned();
        }
    }
}

impl Screen {
    /// Up within the region, never into the scrollback: deleting lines.
    fn scroll_up_within(&mut self, n: usize) {
        let n = n.min(self.bottom - self.top + 1);
        for _ in 0..n {
            self.lines.remove(self.top);
            self.lines.insert(self.bottom, vec![self.blank(); self.cols]);
        }
        for row in self.top..=self.bottom {
            self.touch(row);
        }
    }
}

/// A terminal: the parser and the screen it changes. When its size changes, `on_resize`
/// tells the program, which a pty's master does with `TIOCSWINSZ`.
pub struct Term {
    parser: vte::Parser,
    pub screen: Screen,
    on_resize: Option<Box<dyn FnMut(usize, usize) + Send>>,
}

impl Term {
    pub fn new(cols: usize, rows: usize) -> Term {
        Term { parser: vte::Parser::new(), screen: Screen::new(cols, rows), on_resize: None }
    }

    /// Sets the function called with the new columns and rows when the size changes.
    pub fn on_resize(&mut self, f: impl FnMut(usize, usize) + Send + 'static) {
        self.on_resize = Some(Box::new(f));
    }

    /// Feeds in the program's output.
    pub fn feed(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.screen, bytes);
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        if (cols, rows) == (self.screen.cols, self.screen.rows) {
            return;
        }
        self.screen.resize(cols, rows);
        if let Some(f) = &mut self.on_resize {
            f(self.screen.cols, self.screen.rows);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(cols: usize, rows: usize) -> Term {
        Term::new(cols, rows)
    }

    fn text(t: &Term) -> Vec<String> {
        (0..t.screen.rows).map(|r| t.screen.line(r).iter().map(|c| c.c).collect::<String>().trim_end().to_owned()).collect()
    }

    #[test]
    fn text_wraps_and_scrolls_into_the_scrollback() {
        let mut t = term(5, 3);
        t.feed(b"hello world\r\nthree\r\nfour");
        assert_eq!(text(&t), ["d", "three", "four"]);
        assert_eq!(t.screen.scrollback.iter().map(|l| l.iter().map(|c| c.c).collect::<String>()).collect::<Vec<_>>(), ["hello", " worl"]);
    }

    #[test]
    fn the_cursor_goes_where_it_is_sent_and_erases_as_asked() {
        let mut t = term(10, 4);
        t.feed(b"aaaaaaaaaa\r\nbbbbbbbbbb\r\ncccccccccc\x1b[2;4H\x1b[K\x1b[3;3H\x1b[1K\x1b[1;1HX");
        assert_eq!(text(&t), ["Xaaaaaaaaa", "bbb", "   ccccccc", ""]);
        t.feed(b"\x1b[2J");
        assert_eq!(text(&t), ["", "", "", ""]);
    }

    #[test]
    fn colours_and_attributes_in_every_form() {
        let mut t = term(10, 1);
        t.feed(b"\x1b[1;31mA\x1b[38;5;200mB\x1b[38;2;1;2;3mC\x1b[48:2::4:5:6mD\x1b[0;7mE\x1b[m");
        let line = t.screen.line(0);
        assert_eq!((line[0].attrs.bold, line[0].attrs.fg), (true, Colour::Indexed(1)));
        assert_eq!(line[1].attrs.fg, Colour::Indexed(200));
        assert_eq!(line[2].attrs.fg, Colour::Rgb(1, 2, 3));
        assert_eq!(line[3].attrs.bg, Colour::Rgb(4, 5, 6));
        assert!(line[4].attrs.inverse && !line[4].attrs.bold);
    }

    #[test]
    fn a_scroll_region_keeps_what_is_outside_it() {
        let mut t = term(4, 4);
        t.feed(b"top\r\none\r\ntwo\r\nend\x1b[2;3r\x1b[3;1H\nnew");
        assert_eq!(text(&t), ["top", "two", "new", "end"]);
        assert!(t.screen.scrollback.is_empty());
        t.feed(b"\x1b[2;1H\x1b[L");
        assert_eq!(text(&t), ["top", "", "two", "end"]);
    }

    #[test]
    fn the_alternate_screen_leaves_the_main_one_as_it_was() {
        let mut t = term(6, 2);
        t.feed(b"shell$");
        t.feed(b"\x1b[?1049h\x1b[Hvim");
        assert_eq!(text(&t), ["vim", ""]);
        t.feed(b"\x1b[?1049l");
        assert_eq!(text(&t), ["shell$", ""]);
        assert_eq!((t.screen.col, t.screen.row), (5, 0));
    }

    #[test]
    fn line_drawing_and_titles_and_answers() {
        let mut t = term(5, 1);
        t.feed(b"\x1b(0lqk\x1b(Bx\x1b]2;my title\x07\x1b[6n\x1b[c");
        assert_eq!(text(&t), ["┌─┐x"]);
        assert_eq!(t.screen.title, "my title");
        assert_eq!(t.screen.take_responses(), b"\x1b[1;5R\x1b[?62;22c");
    }

    #[test]
    fn inserting_and_deleting_characters() {
        let mut t = term(6, 1);
        t.feed(b"abcdef\x1b[1;2H\x1b[2@");
        assert_eq!(text(&t), ["a  bcd"]);
        t.feed(b"\x1b[3P");
        assert_eq!(text(&t), ["acd"]);
    }

    #[test]
    fn a_smaller_window_keeps_the_cursor_and_what_was_just_above_it() {
        let mut t = term(8, 5);
        t.feed(b"one\r\ntwo\r\nthree\r\nfour");
        let told = std::sync::Arc::new(std::sync::Mutex::new(None));
        let tell = told.clone();
        t.on_resize(move |c, r| *tell.lock().unwrap() = Some((c, r)));
        t.resize(4, 3);
        assert_eq!(text(&t), ["two", "thre", "four"]);
        assert_eq!((t.screen.col, t.screen.row), (3, 2));
        assert_eq!(*told.lock().unwrap(), Some((4, 3)));
    }
}

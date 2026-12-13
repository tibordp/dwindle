//! Minesweeper. A tap opens a square, a hold flags it, and a tap on a number whose
//! flags are all placed opens the rest around it. Opened squares go out as fast
//! updates of just those squares. The game in progress is saved after every move,
//! as the app can be closed at any time, and there's no ticking clock: the time
//! taken is only shown at the end.

use std::any::Any;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use dwindle_ui::component::{Component, Phase, Update, component};
use dwindle_ui::geom::{Point, Rect};
use dwindle_ui::input::{Finger, Key, KeyState, Touch, TouchPhase};
use dwindle_ui::surface::Painter;
use dwindle_ui::text::{FontClass, Span, TextStyle};
use dwindle_ui::theme;
use dwindle_ui::widget::{Constraints, Element, Event, EventCx, LayoutCx, PaintCx, Size, Status, Tree, Widget, for_me};
use dwindle_ui::widgets::{Icon, SLOP, button, column, dialog, expand, icon, modal, row, text};

use dwindle_api::clock;
use dwindle_api::files::write_atomic;
use dwindle_api::log;
use dwindle_api::system::{self, Request};

/// As long as the toolkit's long press.
const HOLD: Duration = Duration::from_millis(500);
/// Paper between neighbouring closed squares.
const GAP: i32 = 4;
const STATUS: TextStyle = TextStyle::new(FontClass::Sans, theme::LARGE).bold();

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Level {
    Easy,
    Medium,
    Hard,
}

impl Level {
    const ALL: [Level; 3] = [Level::Easy, Level::Medium, Level::Hard];

    /// Columns, rows and mines. The hard board is as big as fits with squares of at
    /// least `theme::TOUCH`.
    fn size(self) -> (usize, usize, usize) {
        match self {
            Level::Easy => (8, 10, 10),
            Level::Medium => (10, 13, 20),
            Level::Hard => (12, 16, 40),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Level::Easy => "Easy",
            Level::Medium => "Medium",
            Level::Hard => "Hard",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Square {
    mine: bool,
    open: bool,
    flag: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Outcome {
    Playing,
    Won,
    /// The square of the mine that was opened.
    Lost(usize),
}

/// A square's appearance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Look {
    Closed,
    Flagged,
    /// Opened, with how many mines are around it.
    Open(u8),
    /// A mine shown at the end.
    Mine,
    /// The mine that was opened.
    Hit,
    /// A flag on a square without a mine, shown at the end.
    WrongFlag,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Game {
    level: Level,
    cols: usize,
    rows: usize,
    mines: usize,
    /// Row by row.
    squares: Vec<Square>,
    /// Mines are placed at the first square opened, away from it.
    placed: bool,
    outcome: Outcome,
    /// Time played up to the last move.
    played_ms: u64,
    /// Tells one game from the next, to redraw the board at quality for a new one.
    id: u64,
    random: u64,
}

impl Game {
    fn new(level: Level, seed: u64) -> Game {
        let (cols, rows, mines) = level.size();
        Game {
            level,
            cols,
            rows,
            mines,
            squares: vec![Square::default(); cols * rows],
            placed: false,
            outcome: Outcome::Playing,
            played_ms: 0,
            id: seed,
            random: seed,
        }
    }

    /// SplitMix64: good enough to place mines.
    fn next_random(&mut self) -> u64 {
        self.random = self.random.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.random;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn neighbours(&self, i: usize) -> impl Iterator<Item = usize> + use<> {
        let (cols, rows) = (self.cols as i32, self.rows as i32);
        let (x, y) = ((i % self.cols) as i32, (i / self.cols) as i32);
        (-1..=1)
            .flat_map(move |dy| (-1..=1).map(move |dx| (x + dx, y + dy)))
            .filter(move |&(nx, ny)| (nx, ny) != (x, y) && (0..cols).contains(&nx) && (0..rows).contains(&ny))
            .map(move |(nx, ny)| (ny * cols + nx) as usize)
    }

    fn mines_around(&self, i: usize) -> u8 {
        self.neighbours(i).filter(|&n| self.squares[n].mine).count() as u8
    }

    fn flags_around(&self, i: usize) -> usize {
        self.neighbours(i).filter(|&n| self.squares[n].flag).count()
    }

    /// Mines less flags: below zero when there are more flags than mines.
    fn mines_left(&self) -> i64 {
        self.mines as i64 - self.squares.iter().filter(|s| s.flag).count() as i64
    }

    /// Places the mines anywhere but on `first` and the squares around it.
    fn place(&mut self, first: usize) {
        let near: Vec<usize> = self.neighbours(first).chain([first]).collect();
        let mut free: Vec<usize> = (0..self.squares.len()).filter(|i| !near.contains(i)).collect();
        if free.len() < self.mines {
            free = (0..self.squares.len()).filter(|&i| i != first).collect();
        }
        for n in 0..self.mines.min(free.len()) {
            let pick = n + (self.next_random() % (free.len() - n) as u64) as usize;
            free.swap(n, pick);
            self.squares[free[n]].mine = true;
        }
        self.placed = true;
    }

    /// A tap on square `i`: opens it, or opens around it if it's an opened number
    /// with all its flags placed. Returns whether anything changed.
    fn tap(&mut self, i: usize) -> bool {
        if self.outcome != Outcome::Playing || i >= self.squares.len() {
            return false;
        }
        let square = self.squares[i];
        if square.flag {
            return false;
        }
        if !square.open {
            if !self.placed {
                self.place(i);
            }
            self.open(i);
        } else {
            let around = self.mines_around(i);
            if around == 0 || self.flags_around(i) != around as usize {
                return false;
            }
            let closed: Vec<usize> = self.neighbours(i).filter(|&n| !self.squares[n].open && !self.squares[n].flag).collect();
            if closed.is_empty() {
                return false;
            }
            for n in closed {
                self.open(n);
            }
        }
        self.check_won();
        true
    }

    /// Opens square `i`, and if no mines are around it, everything around it too.
    fn open(&mut self, i: usize) {
        if self.squares[i].mine {
            self.squares[i].open = true;
            if self.outcome == Outcome::Playing {
                self.outcome = Outcome::Lost(i);
            }
            return;
        }
        let mut stack = vec![i];
        while let Some(j) = stack.pop() {
            let square = &mut self.squares[j];
            if square.open || square.flag {
                continue;
            }
            square.open = true;
            if self.mines_around(j) == 0 {
                stack.extend(self.neighbours(j).filter(|&n| !self.squares[n].open));
            }
        }
    }

    fn check_won(&mut self) {
        if self.outcome == Outcome::Playing && self.squares.iter().all(|s| s.mine || s.open) {
            self.outcome = Outcome::Won;
            for square in self.squares.iter_mut().filter(|s| s.mine) {
                square.flag = true;
            }
        }
    }

    /// Puts a flag on a closed square, or takes one off. Returns whether anything changed.
    fn toggle_flag(&mut self, i: usize) -> bool {
        if self.outcome != Outcome::Playing || self.squares.get(i).is_none_or(|s| s.open) {
            return false;
        }
        self.squares[i].flag = !self.squares[i].flag;
        true
    }

    fn look(&self, i: usize) -> Look {
        let s = self.squares[i];
        match self.outcome {
            Outcome::Lost(hit) if i == hit => return Look::Hit,
            Outcome::Lost(_) if s.mine && !s.flag => return Look::Mine,
            Outcome::Lost(_) if s.flag && !s.mine => return Look::WrongFlag,
            _ => {}
        }
        match (s.open, s.flag) {
            (true, _) => Look::Open(self.mines_around(i)),
            (false, true) => Look::Flagged,
            (false, false) => Look::Closed,
        }
    }

    /// Whether the clock runs: from the first square opened to the end.
    fn counting(&self) -> bool {
        self.placed && self.outcome == Outcome::Playing
    }

    fn save(&self, path: &Path) {
        let result = serde_json::to_vec(self).map_err(std::io::Error::other).and_then(|json| write_atomic(path, &json, 0o644));
        if let Err(e) = result {
            log!("minesweeper: couldn't save the game to {}: {e}", path.display());
        }
    }

    /// The game saved at `path`, if there's one that makes sense.
    fn load(path: &Path) -> Option<Game> {
        let json = std::fs::read(path).ok()?;
        let game: Game = serde_json::from_slice(&json).ok()?;
        let len = game.cols * game.rows;
        let sound = len > 0 && game.squares.len() == len && game.mines < len && !matches!(game.outcome, Outcome::Lost(hit) if hit >= len);
        sound.then_some(game)
    }
}

fn seed() -> u64 {
    let mut bytes = [0u8; 8];
    if std::fs::File::open("/dev/urandom").and_then(|mut f| std::io::Read::read_exact(&mut f, &mut bytes)).is_ok() {
        return u64::from_le_bytes(bytes);
    }
    clock::now_precise().as_nanos() as u64
}

/// Minutes and seconds, with hours in front if it took that long.
fn duration_text(ms: u64) -> String {
    let s = ms / 1000;
    match s / 3600 {
        0 => format!("{}:{:02}", s / 60, s % 60),
        h => format!("{h}:{:02}:{:02}", s / 60 % 60, s % 60),
    }
}

/// Where the squares are, in a board of some size.
#[derive(Clone, Copy)]
struct Layout {
    at: Point,
    side: i32,
    cols: usize,
    rows: usize,
}

impl Layout {
    /// As big as fits, across the middle and from the top.
    fn new(size: Size, cols: usize, rows: usize) -> Layout {
        let side = ((size.w - 2 * theme::BORDER) / cols as i32).min((size.h - 2 * theme::BORDER) / rows as i32).max(1);
        Layout { at: Point::new((size.w - cols as i32 * side) / 2, theme::BORDER), side, cols, rows }
    }

    fn square(&self, i: usize) -> Rect {
        let (x, y) = ((i % self.cols) as i32, (i / self.cols) as i32);
        Rect::new(self.at.x + x * self.side, self.at.y + y * self.side, self.side, self.side)
    }

    /// A run of `n` squares in a row from square `i`.
    fn run(&self, i: usize, n: usize) -> Rect {
        let first = self.square(i);
        Rect::new(first.x, first.y, first.w * n as i32, first.h)
    }

    fn at(&self, p: Point) -> Option<usize> {
        let (x, y) = (p.x - self.at.x, p.y - self.at.y);
        if x < 0 || y < 0 {
            return None;
        }
        let (col, row) = ((x / self.side) as usize, (y / self.side) as usize);
        (col < self.cols && row < self.rows).then_some(row * self.cols + col)
    }

    /// The line around the squares.
    fn frame(&self) -> Rect {
        let b = theme::BORDER;
        Rect::new(self.at.x - b, self.at.y - b, self.cols as i32 * self.side + 2 * b, self.rows as i32 * self.side + 2 * b)
    }
}

/// A finger on a square, to tell a tap from a hold.
#[derive(Default)]
struct Hold {
    finger: Option<Finger>,
    start: Point,
    square: usize,
    down_at: Duration,
    /// Still a tap or a hold: it hasn't moved away or flagged yet.
    armed: bool,
}

/// The board as last drawn, and the finger on it.
#[derive(Default)]
struct Shown {
    id: u64,
    size: Size,
    looks: Vec<Look>,
    /// Runs of squares that changed since, which go out fast.
    marked: Vec<Rect>,
    hold: Hold,
    /// The square the arrows have reached, which the middle button opens, or flags when held.
    cursor: usize,
    /// When the middle button went down on the cursor's square, while that's a press or a hold.
    pressed_at: Option<Duration>,
}

/// How far apart the dots on a closed square are.
const CLOSED_DOTS: i32 = 4;

/// The squares. It sends a tap as `Msg::Open` and a hold as `Msg::Flag`, and paints
/// the squares it's given, marking the ones that changed as feedback.
struct Board {
    id: u64,
    cols: usize,
    rows: usize,
    looks: Vec<Look>,
    playing: bool,
}

impl Board {
    fn paint_square(&self, cx: &mut PaintCx, p: &mut Painter, at: Rect, look: Look) {
        let tile = at.inset(GAP);
        let middle = Point::new(at.x + at.w / 2, at.y + at.h / 2);
        let icon_size = at.w as f32 * 0.8;
        // A closed square is dotted, in a line: black and white, which the fast waveform shows
        // as it is.
        let closed = |p: &mut Painter| {
            p.fill_dots(tile.inset(theme::BORDER), CLOSED_DOTS);
            p.stroke_rounded(tile, theme::RADIUS, theme::BORDER, theme::INK);
        };
        match look {
            Look::Closed => closed(p),
            Look::Flagged | Look::WrongFlag => {
                closed(p);
                Icon::Flag.draw(cx.fonts, p, middle, icon_size, theme::INK);
                if look == Look::WrongFlag {
                    let inner = tile.inset(at.w / 6);
                    p.line(Point::new(inner.x, inner.y), Point::new(inner.right(), inner.bottom()), theme::FOCUS, theme::INK);
                    p.line(Point::new(inner.right(), inner.y), Point::new(inner.x, inner.bottom()), theme::FOCUS, theme::INK);
                }
            }
            Look::Open(0) => {}
            Look::Open(n) => {
                let style = TextStyle::new(FontClass::Sans, at.h as f32 * 0.6).bold();
                let digit = cx.fonts.layout(&[Span::new(n.to_string(), style)], None, Some(1));
                cx.fonts.draw(p, &digit, Point::new(middle.x - digit.width() / 2, middle.y - digit.height() / 2));
            }
            Look::Mine => Icon::Bomb.draw(cx.fonts, p, middle, icon_size, theme::INK),
            Look::Hit => {
                p.fill_rounded(tile, theme::RADIUS, theme::INK);
                Icon::Bomb.draw(cx.fonts, p, middle, icon_size, theme::PAPER);
            }
        }
    }
}

impl Widget<Msg> for Board {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(Shown::default())
    }

    fn focusable(&self) -> bool {
        true
    }

    /// The arrows move the cursor, round from one edge to the other; Back lets go, for the
    /// arrows to reach New game.
    fn holds_arrows(&self) -> bool {
        true
    }

    fn layout(&self, tree: &mut Tree, _: &mut LayoutCx, c: Constraints) -> Size {
        let size = c.constrain(c.max);
        let layout = Layout::new(size, self.cols, self.rows);
        let s: &mut Shown = tree.state_mut();
        s.marked.clear();
        // A new game, or a new size, is drawn at quality; moves go out fast.
        if s.id == self.id && s.size == size && s.looks.len() == self.looks.len() {
            for (y, row) in self.looks.chunks(self.cols).enumerate() {
                let was = &s.looks[y * self.cols..(y + 1) * self.cols];
                let mut x = 0;
                while x < self.cols {
                    let n = (x..self.cols).take_while(|&i| row[i] != was[i]).count();
                    if n > 0 {
                        s.marked.push(layout.run(y * self.cols + x, n));
                    }
                    x += n.max(1);
                }
            }
        }
        if s.id != self.id || s.cursor >= self.looks.len() {
            s.cursor = (self.rows / 2) * self.cols + self.cols / 2;
        }
        s.id = self.id;
        s.size = size;
        s.looks.clone_from(&self.looks);
        size
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let layout = Layout::new(tree.size, self.cols, self.rows);
        p.stroke_rect(layout.frame(), theme::BORDER, theme::INK);
        for (i, &look) in self.looks.iter().enumerate() {
            self.paint_square(cx, p, layout.square(i), look);
        }
        let s: &Shown = tree.state();
        if cx.holds_arrows(tree.id) {
            p.stroke_rect(layout.square(s.cursor), theme::FOCUS, theme::INK);
        } else if cx.shows_focus(tree.id) {
            // Focus on the board, which isn't holding the arrows: Enter takes them again.
            p.stroke_rect(layout.frame().inset(-theme::FOCUS), theme::FOCUS, theme::INK);
        }
        // Black and white only, so that changes go out fast and need no cleaning up.
        p.threshold(Rect::new(0, 0, tree.size.w, tree.size.h));
        for &run in &s.marked {
            cx.feedback(p, run);
        }
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<Msg>, event: &Event) -> Status {
        if !for_me(cx) {
            return Status::Ignored;
        }
        let layout = Layout::new(tree.size, self.cols, self.rows);
        let s: &mut Shown = tree.state_mut();
        match *event {
            Event::Touch(Touch { finger, at, phase: TouchPhase::Down }) => {
                let Some(square) = layout.at(at).filter(|_| self.playing) else { return Status::Ignored };
                cx.capture(finger);
                s.hold = Hold { finger: Some(finger), start: at, square, down_at: cx.now(), armed: true };
                cx.timer(HOLD);
            }
            Event::Touch(Touch { finger, at, phase: TouchPhase::Move }) if s.hold.finger == Some(finger) => {
                if (at.x - s.hold.start.x).abs() > SLOP || (at.y - s.hold.start.y).abs() > SLOP {
                    s.hold.armed = false;
                }
            }
            Event::Touch(Touch { finger, phase: TouchPhase::Up, .. }) if s.hold.finger == Some(finger) => {
                let hold = std::mem::take(&mut s.hold);
                if hold.armed {
                    cx.publish(Msg::Open(hold.square));
                }
            }
            Event::Cancel(finger) if s.hold.finger == Some(finger) => s.hold = Hold::default(),
            Event::Key(k) if k.state == KeyState::Pressed && matches!(k.key, Key::Up | Key::Down | Key::Left | Key::Right) => {
                let (cols, rows) = (self.cols, self.rows);
                let (r, c) = (s.cursor / cols, s.cursor % cols);
                let (r, c) = match k.key {
                    Key::Up => ((r + rows - 1) % rows, c),
                    Key::Down => ((r + 1) % rows, c),
                    Key::Left => (r, (c + cols - 1) % cols),
                    _ => (r, (c + 1) % cols),
                };
                cx.feedback(layout.square(s.cursor));
                s.cursor = r * cols + c;
                cx.feedback(layout.square(s.cursor));
            }
            Event::Key(k) if k.key == Key::Enter && self.playing => match k.state {
                KeyState::Pressed if !k.repeat => {
                    s.pressed_at = Some(cx.now());
                    cx.timer(HOLD);
                }
                KeyState::Pressed => {}
                KeyState::Released => {
                    if s.pressed_at.take().is_some() {
                        cx.publish(Msg::Open(s.cursor));
                    }
                }
            },
            Event::Timer => {
                let due = s.hold.armed && s.hold.finger.is_some() && cx.now().saturating_sub(s.hold.down_at) >= HOLD;
                if due {
                    s.hold.armed = false;
                    cx.publish(Msg::Flag(s.hold.square));
                }
                if s.pressed_at.is_some_and(|at| cx.now().saturating_sub(at) >= HOLD) {
                    s.pressed_at = None;
                    cx.publish(Msg::Flag(s.cursor));
                }
            }
            _ => return Status::Ignored,
        }
        Status::Handled
    }
}

struct Minesweeper {
    /// Where the game in progress is kept.
    file: PathBuf,
}

struct State {
    game: Game,
    choosing: bool,
    /// When the clock last started on the game in progress, since boot; none while
    /// it isn't running.
    since: Option<Duration>,
    hidden: bool,
    asleep: bool,
    covered: bool,
}

impl Default for State {
    fn default() -> State {
        State { game: Game::new(Level::Easy, seed()), choosing: false, since: None, hidden: false, asleep: false, covered: false }
    }
}

impl State {
    /// Adds the time since the clock last started to the time played.
    fn settle(&mut self) {
        if let Some(since) = self.since {
            let now = clock::since_boot();
            self.game.played_ms += now.saturating_sub(since).as_millis() as u64;
            self.since = Some(now);
        }
    }

    /// Starts or stops the clock, as the game and the screen have it.
    fn run_clock(&mut self) {
        let running = self.game.counting() && !self.hidden && !self.asleep && !self.covered;
        match (running, self.since) {
            (true, None) => self.since = Some(clock::since_boot()),
            (false, Some(_)) => {
                self.settle();
                self.since = None;
            }
            _ => {}
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Msg {
    Open(usize),
    Flag(usize),
    Choose,
    Cancel,
    Start(Level),
}

impl Component for Minesweeper {
    type State = State;
    type Msg = Msg;
    type Out = Request;

    fn mount(&self, state: &mut State) -> dwindle_ui::component::Task<Msg> {
        if let Some(game) = Game::load(&self.file) {
            state.game = game;
        }
        state.run_clock();
        dwindle_ui::component::Task::none()
    }

    fn phase(&self, state: &mut State, phase: Phase) -> Update<Msg, Request> {
        match phase {
            Phase::Shown => state.hidden = false,
            Phase::Hidden => state.hidden = true,
            Phase::Sleeping => state.asleep = true,
            Phase::Waking => state.asleep = false,
            Phase::Covered => state.covered = true,
            Phase::Uncovered => state.covered = false,
        }
        let was = state.game.played_ms;
        state.run_clock();
        if state.game.played_ms != was {
            state.game.save(&self.file);
        }
        Update::none()
    }

    fn update(&self, state: &mut State, msg: Msg) -> Update<Msg, Request> {
        let moved = match msg {
            Msg::Open(i) => {
                state.settle();
                state.game.tap(i)
            }
            Msg::Flag(i) => {
                state.settle();
                state.game.toggle_flag(i)
            }
            Msg::Choose => {
                state.choosing = true;
                false
            }
            Msg::Cancel => {
                state.choosing = false;
                false
            }
            Msg::Start(level) => {
                state.choosing = false;
                state.since = None;
                state.game = Game::new(level, seed());
                true
            }
        };
        if moved {
            state.run_clock();
            state.game.save(&self.file);
        }
        Update::none()
    }

    fn view(&self, state: &State) -> Element<Msg> {
        let game = &state.game;
        let status: Element<Msg> = match game.outcome {
            Outcome::Playing => {
                let left = game.mines_left().to_string().replace('-', "−");
                row([icon(Icon::Bomb).size(theme::TITLE).into(), text(left).style(STATUS).into()]).spacing(theme::SPACE_XS).into()
            }
            Outcome::Won => text(format!("You won in {}.", duration_text(game.played_ms))).style(STATUS).into(),
            Outcome::Lost(_) => text("You hit a mine.").style(STATUS).into(),
        };
        let new_game = button("New game").on_press(Msg::Choose);
        let new_game = if game.outcome == Outcome::Playing { new_game } else { new_game.primary() };
        let board = Board {
            id: game.id,
            cols: game.cols,
            rows: game.rows,
            looks: (0..game.squares.len()).map(|i| game.look(i)).collect(),
            playing: game.outcome == Outcome::Playing,
        };
        let content = column([row([expand(status).into(), new_game.into()]).spacing(theme::SPACE_M).into(), expand(Element::new(board).autofocus()).into()])
            .spacing(theme::SPACE_S)
            .padding(theme::SPACE_S);
        let choosing = state.choosing.then(|| {
            let sizes = Level::ALL.map(Level::size);
            let [(ec, er, em), (mc, mr, mm), (hc, hr, hm)] = sizes;
            let about =
                format!("Easy is {ec} by {er} squares with {em} mines, medium is {mc} by {mr} with {mm}, and hard is {hc} by {hr} with {hm}.");
            Level::ALL.into_iter().fold(dialog(about).title("New game").button("Cancel", Msg::Cancel), |d, level| {
                if level == game.level { d.primary(level.name(), Msg::Start(level)) } else { d.button(level.name(), Msg::Start(level)) }
            })
        });
        modal(content, choosing).into()
    }
}

pub fn root() -> Element<Request> {
    component(Minesweeper { file: system::data_dir().join("minesweeper.json") })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A game with mines where `map` has `*`, one row per line.
    fn game(map: &str) -> Game {
        let lines: Vec<&str> = map.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        let (cols, rows) = (lines[0].len(), lines.len());
        let squares: Vec<Square> = lines.iter().flat_map(|l| l.chars()).map(|c| Square { mine: c == '*', ..Square::default() }).collect();
        let mines = squares.iter().filter(|s| s.mine).count();
        Game { cols, rows, mines, squares, placed: true, ..Game::new(Level::Easy, 1) }
    }

    fn at(g: &Game, x: usize, y: usize) -> usize {
        y * g.cols + x
    }

    /// The board as text: `#` closed, `F` flagged, digits and `.` opened.
    fn shown(g: &Game) -> String {
        let looks: String = (0..g.squares.len())
            .map(|i| match g.look(i) {
                Look::Closed => '#',
                Look::Flagged => 'F',
                Look::Open(0) => '.',
                Look::Open(n) => (b'0' + n) as char,
                Look::Mine => '*',
                Look::Hit => 'X',
                Look::WrongFlag => 'W',
            })
            .collect();
        looks.as_bytes().chunks(g.cols).map(|r| String::from_utf8_lossy(r).into_owned()).collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn the_first_square_opened_is_never_a_mine_nor_next_to_one() {
        for level in Level::ALL {
            for seed in 0..300 {
                let mut g = Game::new(level, seed);
                let first = (seed as usize * 7) % g.squares.len();
                assert!(g.tap(first));
                assert_eq!(g.squares.iter().filter(|s| s.mine).count(), g.mines);
                assert!(!g.squares[first].mine);
                assert!(g.neighbours(first).all(|n| !g.squares[n].mine), "{level:?} seed {seed}");
                assert_eq!(g.look(first), Look::Open(0));
                assert_ne!(g.outcome, Outcome::Lost(first));
            }
        }
    }

    #[test]
    fn opening_an_empty_square_opens_everything_up_to_the_numbers() {
        let mut g = game(
            "
            ..*..
            ..*..
            .....",
        );
        g.tap(at(&g, 0, 0));
        assert_eq!(shown(&g), ".2###\n.2###\n.1###");
        assert_eq!(g.outcome, Outcome::Playing);
    }

    #[test]
    fn opening_skips_flags_and_a_flag_cant_be_opened() {
        let mut g = game(
            "
            ....*
            .....",
        );
        g.toggle_flag(at(&g, 1, 0));
        assert!(!g.tap(at(&g, 1, 0)));
        g.tap(at(&g, 0, 1));
        assert_eq!(shown(&g), ".F.1#\n...1#");
        assert_eq!(g.mines_left(), 0);
    }

    #[test]
    fn a_number_with_its_flags_placed_opens_the_rest_around_it() {
        let mut g = game(
            "
            ..*..
            ..*..
            .....",
        );
        g.tap(at(&g, 0, 0));
        // One flag of two: nothing happens.
        g.toggle_flag(at(&g, 2, 0));
        assert!(!g.tap(at(&g, 1, 1)));
        g.toggle_flag(at(&g, 2, 1));
        assert!(g.tap(at(&g, 1, 1)));
        assert_eq!(shown(&g), ".2F##\n.2F##\n.11##");
        // And on from there to the end.
        g.tap(at(&g, 2, 2));
        g.tap(at(&g, 3, 2));
        assert_eq!(g.outcome, Outcome::Won);
    }

    #[test]
    fn a_wrong_flag_under_a_number_loses_when_it_opens_around() {
        let mut g = game(
            "
            ..*..
            .....
            ..*..",
        );
        g.tap(at(&g, 0, 1));
        assert_eq!(shown(&g), ".1###\n.2###\n.1###");
        g.toggle_flag(at(&g, 2, 0));
        g.toggle_flag(at(&g, 2, 1));
        assert!(g.tap(at(&g, 1, 1)));
        assert_eq!(g.outcome, Outcome::Lost(at(&g, 2, 2)));
        assert_eq!(shown(&g), ".1F##\n.2W##\n.1X##");
    }

    #[test]
    fn opening_every_square_without_a_mine_wins_and_flags_the_mines() {
        let mut g = game(
            "
            *..
            ..*",
        );
        for i in [at(&g, 1, 0), at(&g, 2, 0), at(&g, 0, 1)] {
            g.tap(i);
            assert_eq!(g.outcome, Outcome::Playing);
        }
        g.tap(at(&g, 1, 1));
        assert_eq!(g.outcome, Outcome::Won);
        assert_eq!(g.mines_left(), 0);
        assert_eq!(shown(&g), "F21\n12F");
        // Nothing more happens once the game is over.
        assert!(!g.toggle_flag(at(&g, 2, 1)));
    }

    #[test]
    fn opening_a_mine_loses_and_shows_every_mine() {
        let mut g = game(
            "
            *..*
            *...",
        );
        g.toggle_flag(at(&g, 3, 0));
        g.toggle_flag(at(&g, 1, 1));
        g.tap(at(&g, 0, 0));
        assert_eq!(g.outcome, Outcome::Lost(0));
        assert_eq!(shown(&g), "X##F\n*W##");
        assert!(!g.tap(at(&g, 2, 1)));
    }

    #[test]
    fn a_game_saved_loads_as_it_was_and_a_broken_file_is_no_game() {
        let path = std::env::temp_dir().join(format!("dwindle-minesweeper-{}.json", std::process::id()));
        let mut g = Game::new(Level::Medium, 42);
        g.tap(17);
        g.toggle_flag(g.squares.iter().position(|s| !s.open).unwrap());
        g.played_ms = 83_000;
        g.save(&path);
        assert_eq!(Game::load(&path), Some(g.clone()));

        std::fs::write(&path, b"{\"cols\": 3").unwrap();
        assert_eq!(Game::load(&path), None);
        let short = Game { squares: vec![Square::default(); 3], ..g };
        std::fs::write(&path, serde_json::to_vec(&short).unwrap()).unwrap();
        assert_eq!(Game::load(&path), None);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(Game::load(&path), None);
    }

    #[test]
    fn the_time_taken_reads_as_minutes_and_seconds() {
        assert_eq!(duration_text(9_999), "0:09");
        assert_eq!(duration_text(133_000), "2:13");
        assert_eq!(duration_text(3_725_000), "1:02:05");
    }

    #[test]
    fn every_level_has_squares_big_enough_to_hit() {
        // The board's share of the screen, below the line with the mines left.
        let board = Size::new(1072 - 2 * theme::SPACE_S, 1448 - 3 * theme::SPACE_S - theme::TOUCH);
        for level in Level::ALL {
            let (cols, rows, mines) = level.size();
            assert!(Layout::new(board, cols, rows).side >= theme::TOUCH, "{level:?}");
            assert!(mines + 9 <= cols * rows, "{level:?}");
        }
    }

    mod screen {
        use super::*;
        use dwindle_ui::compositor::Kind;
        use dwindle_ui::runtime::Ui;

        fn touch(ui: &mut Ui<Request>, at: Point, phase: TouchPhase, ms: u64) {
            ui.touch(Touch { finger: 1, at, phase }, Duration::from_millis(ms));
        }

        #[test]
        fn a_tap_opens_squares_fast_and_a_hold_flags_one() {
            let path = std::env::temp_dir().join(format!("dwindle-minesweeper-screen-{}.json", std::process::id()));
            let _ = std::fs::remove_file(&path);
            let mut ui = Ui::new(component(Minesweeper { file: path.clone() }), 1072, 1448);
            ui.render();
            // Where the board is: under the line with the mines left.
            let top = 2 * theme::SPACE_S + theme::TOUCH;
            let board = Size::new(1072 - 2 * theme::SPACE_S, 1448 - top - theme::SPACE_S);
            let (cols, rows, _) = Level::Easy.size();
            let layout = Layout::new(board, cols, rows);
            let on_screen = |r: Rect| Rect::new(r.x + theme::SPACE_S, r.y + top, r.w, r.h);
            let middle = |i: usize| {
                let r = on_screen(layout.square(i));
                Point::new(r.x + r.w / 2, r.y + r.h / 2)
            };
            let frame = on_screen(layout.frame());

            let first = 3 * cols + 3;
            touch(&mut ui, middle(first), TouchPhase::Down, 0);
            touch(&mut ui, middle(first), TouchPhase::Up, 100);
            let damage = ui.render();
            assert!(!damage.is_empty());
            for (rect, kind) in &damage {
                assert_eq!(*kind, Kind::Feedback, "{rect:?}");
                assert!(frame.covers(rect), "{rect:?} is outside {frame:?}");
            }

            let g = Game::load(&path).expect("the game was saved");
            assert_eq!(g.look(first), Look::Open(0));
            let closed = (0..g.squares.len()).find(|&i| g.look(i) == Look::Closed).unwrap();
            touch(&mut ui, middle(closed), TouchPhase::Down, 1000);
            ui.tick(Duration::from_millis(1000) + HOLD);
            let damage = ui.render();
            let square = on_screen(layout.square(closed));
            assert!(damage.iter().any(|(r, k)| *k == Kind::Feedback && square.covers(r)), "{damage:?}");
            // The mines left, above the board.
            assert!(damage.iter().any(|(r, k)| *k == Kind::Content && r.bottom() <= frame.y), "{damage:?}");
            touch(&mut ui, middle(closed), TouchPhase::Up, 1700);
            ui.render();
            assert_eq!(Game::load(&path).unwrap().look(closed), Look::Flagged);
            std::fs::remove_file(&path).unwrap();
        }

        #[test]
        fn the_middle_button_opens_the_cursors_square_and_held_flags_it() {
            use dwindle_ui::input::KeyEvent;
            let path = std::env::temp_dir().join(format!("dwindle-minesweeper-keys-{}.json", std::process::id()));
            let _ = std::fs::remove_file(&path);
            let mut ui = Ui::new(component(Minesweeper { file: path.clone() }), 1072, 1448);
            ui.render();
            let ms = Duration::from_millis;
            let up = KeyEvent { state: KeyState::Released, ..KeyEvent::press(Key::Enter) };
            let (cols, rows, _) = Level::Easy.size();
            let middle = (rows / 2) * cols + cols / 2;
            ui.key(KeyEvent::press(Key::Enter), ms(0));
            ui.tick(ms(0) + HOLD);
            ui.key(up, ms(700));
            ui.render();
            assert_eq!(Game::load(&path).expect("saved").look(middle), Look::Flagged, "held: a flag");
            ui.key(KeyEvent::press(Key::Right), ms(800));
            ui.key(KeyEvent::press(Key::Enter), ms(900));
            ui.key(up, ms(950));
            ui.render();
            assert!(matches!(Game::load(&path).unwrap().look(middle + 1), Look::Open(_)), "pressed: open");
            std::fs::remove_file(&path).unwrap();
        }
    }
}

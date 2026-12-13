//! 2048: tiles on a 4×4 board slide as far as they go, and two of the same value that
//! meet make one of twice the value. A swipe on the board moves the tiles. Made for e-ink:
//! tiles jump to where they end up, only the cells that change are updated, with a fast
//! waveform, and the tiles are black and white, which that waveform shows as they are. The
//! game is saved after every move.

use std::any::Any;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use dwindle_ui::component::{Component, Task, Update, component};
use dwindle_ui::geom::{Point, Rect};
use dwindle_ui::input::{Finger, Key, KeyState, Touch, TouchPhase};
use dwindle_ui::surface::{Grey, Painter};
use dwindle_ui::text::{FontClass, Fonts, Span, TextStyle};
use dwindle_ui::theme;
use dwindle_ui::widget::{Constraints, Element, Event, EventCx, LayoutCx, PaintCx, Size, Status, Tree, Widget, for_me};
use dwindle_ui::widgets::{Icon, Track, button, column, expand, grid, icon_button, space, text};

use dwindle_api::clock;
use dwindle_api::files::write_atomic;
use dwindle_api::log;
use dwindle_api::system::{self, Request};

const SIDE: usize = 4;
const GOAL: u32 = 2048;
/// How far a finger moves on the board before it's a swipe.
const SWIPE: i32 = theme::TOUCH;
/// Between tiles.
const GAP: i32 = theme::SPACE_S;
/// Wide enough for a score of seven digits, so that nothing beside a score moves as the
/// score grows.
const TALLY_WIDTH: i32 = 240;
/// A tile's number is set at the first of these sizes that fits.
const NUMBER_SIZES: [f32; 6] = [128.0, 108.0, 88.0, 72.0, 60.0, 50.0];
/// From this value on, tiles are black with a white number.
const DARK_FROM: u32 = 128;

type Cells = [[u32; SIDE]; SIDE];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dir {
    Up,
    Down,
    Left,
    Right,
}

const DIRS: [Dir; 4] = [Dir::Up, Dir::Down, Dir::Left, Dir::Right];

impl Dir {
    /// The row and column of the `k`th cell of line `i`, counting from the edge the
    /// tiles move towards.
    fn cell(self, i: usize, k: usize) -> (usize, usize) {
        match self {
            Dir::Left => (i, k),
            Dir::Right => (i, SIDE - 1 - k),
            Dir::Up => (k, i),
            Dir::Down => (SIDE - 1 - k, i),
        }
    }

    /// The way an arrow key goes.
    fn of_key(key: Key) -> Option<Dir> {
        match key {
            Key::Up => Some(Dir::Up),
            Key::Down => Some(Dir::Down),
            Key::Left => Some(Dir::Left),
            Key::Right => Some(Dir::Right),
            _ => None,
        }
    }

    /// The way a finger went from `from` to `to`, if far enough to be a swipe.
    fn of_swipe(from: Point, to: Point) -> Option<Dir> {
        let (dx, dy) = (to.x - from.x, to.y - from.y);
        if dx.abs().max(dy.abs()) < SWIPE {
            return None;
        }
        Some(match (dx.abs() > dy.abs(), dx > 0, dy > 0) {
            (true, true, _) => Dir::Right,
            (true, false, _) => Dir::Left,
            (false, _, true) => Dir::Down,
            (false, _, false) => Dir::Up,
        })
    }
}

/// Slides a line's tiles towards its start, merging equal neighbours: a tile made by a
/// merge doesn't merge again in the same move. Returns the line and the points the merges
/// add to the score.
fn slide(line: [u32; SIDE]) -> ([u32; SIDE], u32) {
    let mut out = [0; SIDE];
    let mut placed = 0;
    let mut gained = 0;
    // Whether the last tile placed can still take one of the same value.
    let mut open = false;
    for value in line.into_iter().filter(|&v| v != 0) {
        if open && out[placed - 1] == value {
            out[placed - 1] *= 2;
            gained += out[placed - 1];
            open = false;
        } else {
            out[placed] = value;
            placed += 1;
            open = true;
        }
    }
    (out, gained)
}

/// The tiles and the score.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Position {
    cells: Cells,
    score: u32,
}

impl Position {
    /// The position after moving every tile one way, if that changes anything.
    fn moved(&self, dir: Dir) -> Option<Position> {
        let mut next = *self;
        for i in 0..SIDE {
            let line = std::array::from_fn(|k| {
                let (r, c) = dir.cell(i, k);
                self.cells[r][c]
            });
            let (slid, gained) = slide(line);
            for (k, value) in slid.into_iter().enumerate() {
                let (r, c) = dir.cell(i, k);
                next.cells[r][c] = value;
            }
            next.score += gained;
        }
        (next.cells != self.cells).then_some(next)
    }

    fn can_move(&self) -> bool {
        DIRS.iter().any(|&dir| self.moved(dir).is_some())
    }

    fn largest(&self) -> u32 {
        self.cells.iter().flatten().copied().max().unwrap_or(0)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Game {
    now: Position,
    best: u32,
    /// Where the last move or new game started from, to go back to.
    undo: Option<Position>,
    /// Not saved: a game loaded gets a new seed.
    #[serde(skip, default = "seed")]
    random: u64,
}

fn seed() -> u64 {
    clock::now_precise().as_nanos() as u64
}

impl Game {
    fn new(seed: u64) -> Game {
        let mut game = Game { now: Position::default(), best: 0, undo: None, random: seed };
        game.place();
        game.place();
        game
    }

    /// SplitMix64: plenty to place tiles with.
    fn next_random(&mut self) -> u64 {
        self.random = self.random.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.random;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Puts a 2, or one time in ten a 4, in an empty cell.
    fn place(&mut self) {
        let empty: Vec<(usize, usize)> = (0..SIDE * SIDE).map(|i| (i / SIDE, i % SIDE)).filter(|&(r, c)| self.now.cells[r][c] == 0).collect();
        if empty.is_empty() {
            return;
        }
        let (r, c) = empty[(self.next_random() % empty.len() as u64) as usize];
        self.now.cells[r][c] = if self.next_random() % 10 == 0 { 4 } else { 2 };
    }

    /// Moves every tile one way and places a new one, if the move changes the board.
    fn play(&mut self, dir: Dir) -> bool {
        let Some(next) = self.now.moved(dir) else { return false };
        self.undo = Some(self.now);
        self.now = next;
        self.place();
        self.best = self.best.max(self.now.score);
        true
    }

    /// Starts again. Undo goes back to the game before.
    fn new_game(&mut self) {
        self.undo = Some(self.now);
        self.now = Position::default();
        self.place();
        self.place();
    }

    fn undo(&mut self) -> bool {
        let Some(before) = self.undo.take() else { return false };
        self.now = before;
        true
    }

    fn over(&self) -> bool {
        !self.now.can_move()
    }

    fn won(&self) -> bool {
        self.now.largest() >= GOAL
    }

    fn read(path: &Path) -> Option<Game> {
        serde_json::from_slice(&std::fs::read(path).ok()?).ok()
    }
}

fn saved_file() -> PathBuf {
    system::data_dir().join("2048.json")
}

/// Saves are numbered as they're made, and one that's held up never replaces a newer one.
static SAVES_MADE: AtomicU64 = AtomicU64::new(0);
static SAVE_WRITTEN: Mutex<u64> = Mutex::new(0);

/// Writes save number `number`, unless a newer one is already written.
fn write_in_turn(path: &Path, json: &[u8], number: u64) -> io::Result<()> {
    let mut written = SAVE_WRITTEN.lock().unwrap_or_else(PoisonError::into_inner);
    if number <= *written {
        return Ok(());
    }
    write_atomic(path, json, 0o600)?;
    *written = number;
    Ok(())
}

/// Saves the game, off the app's thread.
fn save(game: &Game) -> Task<Msg> {
    let json = match serde_json::to_vec(game) {
        Ok(json) => json,
        Err(e) => {
            log!("2048: saving: {e}");
            return Task::none();
        }
    };
    let number = SAVES_MADE.fetch_add(1, Ordering::Relaxed) + 1;
    Task::future(async move {
        match tokio::task::spawn_blocking(move || write_in_turn(&saved_file(), &json, number)).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => log!("2048: saving: {e}"),
            Err(e) => log!("2048: saving: {e}"),
        }
        Msg::Saved
    })
}

/// The size of a tile on a board `width` wide.
fn tile_size(width: i32) -> i32 {
    (width - (SIDE as i32 - 1) * GAP) / SIDE as i32
}

fn cell_rect(tile: i32, r: usize, c: usize) -> Rect {
    Rect::new(c as i32 * (tile + GAP), r as i32 * (tile + GAP), tile, tile)
}

/// A tile's fill, the grey of its number, and how thick its line is: white with a thin line
/// for 2 and 4, a thick one up to 64, and black from 128 on, with a white line inside from
/// 2048 on.
fn look(value: u32) -> (Grey, Grey, i32) {
    match value {
        ..8 => (theme::PAPER, theme::INK, theme::BORDER),
        8..DARK_FROM => (theme::PAPER, theme::INK, 3 * theme::BORDER),
        _ => (theme::INK, theme::PAPER, theme::BORDER),
    }
}

fn paint_tile(fonts: &mut Fonts, p: &mut Painter, at: Rect, value: u32) {
    p.fill_rounded(at, theme::RADIUS, theme::PAPER);
    if value == 0 {
        p.stroke_rounded(at, theme::RADIUS, theme::HAIRLINE, theme::INK);
        return;
    }
    let (fill, ink, line) = look(value);
    p.fill_rounded(at, theme::RADIUS, fill);
    p.stroke_rounded(at, theme::RADIUS, line, theme::INK);
    if value >= GOAL {
        p.stroke_rounded(at.inset(2 * theme::BORDER), theme::RADIUS, theme::BORDER, theme::PAPER);
    }
    let room = at.w - 2 * theme::SPACE_S;
    let layout = |fonts: &mut Fonts, size: f32| {
        let style = TextStyle { grey: ink, ..TextStyle::new(FontClass::Sans, size).bold() };
        fonts.layout(&[Span::new(value.to_string(), style)], None, Some(1))
    };
    let number = NUMBER_SIZES
        .iter()
        .map(|&size| layout(fonts, size))
        .find(|number| number.width() <= room)
        .unwrap_or_else(|| layout(fonts, NUMBER_SIZES[NUMBER_SIZES.len() - 1]));
    fonts.draw(p, &number, Point::new(at.x + (at.w - number.width()) / 2, at.y + (at.h - number.height()) / 2));
}

/// The board, square, as wide as the space the board is given. A swipe on the board sends a move, and
/// so does an arrow while the board holds the arrows, as the board does when the game opens.
struct Board {
    cells: Cells,
    on_move: fn(Dir) -> Msg,
}

/// A finger on the board.
struct Swipe {
    finger: Finger,
    from: Point,
    /// The swipe has moved the tiles already, and the rest of the touch does nothing.
    done: bool,
}

#[derive(Default)]
struct BoardState {
    /// The cells the last frame showed.
    drawn: Option<Cells>,
    /// The cells that differ from the frame before, to go out fast.
    changed: Vec<(usize, usize)>,
    swipe: Option<Swipe>,
}

impl Widget<Msg> for Board {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(BoardState::default())
    }

    fn layout(&self, tree: &mut Tree, _: &mut LayoutCx, c: Constraints) -> Size {
        let width = c.max.w;
        let s: &mut BoardState = tree.state_mut();
        s.changed.clear();
        // The first frame goes out at quality with everything else.
        if let Some(drawn) = s.drawn {
            s.changed = (0..SIDE * SIDE).map(|i| (i / SIDE, i % SIDE)).filter(|&(r, c)| drawn[r][c] != self.cells[r][c]).collect();
        }
        s.drawn = Some(self.cells);
        c.constrain(Size::new(width, width))
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let s: &BoardState = tree.state();
        let tile = tile_size(tree.size.w);
        for (r, row) in self.cells.iter().enumerate() {
            for (c, &value) in row.iter().enumerate() {
                paint_tile(cx.fonts, p, cell_rect(tile, r, c), value);
            }
        }
        // Focus on the board, which isn't holding the arrows: Enter takes them again.
        if cx.shows_focus(tree.id) && !cx.holds_arrows(tree.id) {
            p.stroke_rounded(Rect::new(0, 0, tree.size.w, tree.size.h), theme::RADIUS, theme::FOCUS, theme::INK);
        }
        // Black and white only, so that changes go out fast and need no cleaning up.
        p.threshold(Rect::new(0, 0, tree.size.w, tree.size.h));
        for &(r, c) in &s.changed {
            cx.feedback(p, cell_rect(tile, r, c));
        }
    }

    fn focusable(&self) -> bool {
        true
    }

    fn holds_arrows(&self) -> bool {
        true
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<Msg>, event: &Event) -> Status {
        if !for_me(cx) {
            return Status::Ignored;
        }
        let s: &mut BoardState = tree.state_mut();
        match *event {
            // One move a press: a held arrow doesn't go on moving.
            Event::Key(k) if k.state == KeyState::Pressed && !k.repeat && let Some(dir) = Dir::of_key(k.key) => {
                cx.publish((self.on_move)(dir));
                Status::Handled
            }
            Event::Touch(Touch { finger, at, phase: TouchPhase::Down }) => {
                // A second finger is ignored while the first is down.
                if s.swipe.is_none() {
                    cx.capture(finger);
                    s.swipe = Some(Swipe { finger, from: at, done: false });
                }
                Status::Handled
            }
            Event::Touch(Touch { finger, at, phase }) => {
                let Some(swipe) = s.swipe.as_mut().filter(|swipe| swipe.finger == finger) else { return Status::Handled };
                if !swipe.done
                    && let Some(dir) = Dir::of_swipe(swipe.from, at)
                {
                    swipe.done = true;
                    cx.publish((self.on_move)(dir));
                }
                if phase == TouchPhase::Up {
                    s.swipe = None;
                }
                Status::Handled
            }
            Event::Cancel(finger) => {
                if s.swipe.as_ref().is_some_and(|swipe| swipe.finger == finger) {
                    s.swipe = None;
                }
                Status::Handled
            }
            _ => Status::Ignored,
        }
    }
}

struct Twenty48;

struct State {
    game: Game,
}

impl Default for State {
    /// The game saved, or a new one.
    fn default() -> State {
        State { game: Game::read(&saved_file()).unwrap_or_else(|| Game::new(seed())) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Msg {
    Move(Dir),
    Undo,
    NewGame,
    Saved,
}

/// A number with its label above.
fn tally(label: &str, value: u32) -> Element<Msg> {
    column([
        text(label).style(theme::small()).into(),
        text(value.to_string()).style(TextStyle::new(FontClass::Sans, theme::LARGE).bold()).into(),
    ])
    .into()
}

impl Component for Twenty48 {
    type State = State;
    type Msg = Msg;
    type Out = Request;

    fn update(&self, state: &mut State, msg: Msg) -> Update<Msg, Request> {
        let changed = match msg {
            Msg::Move(dir) => state.game.play(dir),
            Msg::Undo => state.game.undo(),
            Msg::NewGame => {
                state.game.new_game();
                true
            }
            Msg::Saved => false,
        };
        if changed { Update::task(save(&state.game)) } else { Update::none() }
    }

    fn view(&self, state: &State) -> Element<Msg> {
        let game = &state.game;
        let message = if game.over() {
            "No moves are left, so the game is over."
        } else if game.won() {
            "You reached 2048, and you can keep playing."
        } else {
            ""
        };
        column([
            grid(
                [Track::Fixed(TALLY_WIDTH), Track::Fixed(TALLY_WIDTH), Track::Fr(1), Track::Auto, Track::Auto],
                [
                    tally("Score", game.now.score),
                    tally("Best", game.best),
                    space(0, 0).into(),
                    icon_button(Icon::Undo).small().on_press(Msg::Undo).enabled(game.undo.is_some()).into(),
                    button("New game").on_press(Msg::NewGame).into(),
                ],
            )
            .spacing(theme::SPACE_M)
            .centred()
            .into(),
            text(message).keep_lines(1).into(),
            expand(space(0, 0)).into(),
            Element::new(Board { cells: game.now.cells, on_move: Msg::Move }).autofocus(),
        ])
        .spacing(theme::SPACE_M)
        .padding(theme::SPACE_M)
        .into()
    }
}

pub fn root() -> Element<Request> {
    component(Twenty48)
}

#[cfg(test)]
mod tests {
    use dwindle_ui::compositor::Kind;
    use dwindle_ui::runtime::Ui;

    use super::*;

    fn game(cells: Cells) -> Game {
        Game { now: Position { cells, score: 0 }, best: 0, undo: None, random: 42 }
    }

    #[test]
    fn a_row_slides_and_merges_as_in_2048() {
        assert_eq!(slide([2, 2, 2, 2]), ([4, 4, 0, 0], 8));
        assert_eq!(slide([4, 4, 8, 0]), ([8, 8, 0, 0], 8), "the 8 just made doesn't take the next one");
        assert_eq!(slide([2, 2, 4, 0]), ([4, 4, 0, 0], 4));
        assert_eq!(slide([8, 0, 0, 8]), ([16, 0, 0, 0], 16));
        assert_eq!(slide([0, 2, 0, 4]), ([2, 4, 0, 0], 0));
        assert_eq!(slide([4, 2, 2, 0]), ([4, 4, 0, 0], 4));
        assert_eq!(slide([2, 4, 8, 16]), ([2, 4, 8, 16], 0));
    }

    #[test]
    fn each_direction_moves_towards_its_edge() {
        let p = Position { cells: [[2, 0, 0, 2], [0, 0, 0, 0], [0, 0, 0, 0], [4, 0, 0, 0]], score: 0 };
        assert_eq!(p.moved(Dir::Right).unwrap().cells, [[0, 0, 0, 4], [0, 0, 0, 0], [0, 0, 0, 0], [0, 0, 0, 4]]);
        assert_eq!(p.moved(Dir::Down).unwrap().cells, [[0, 0, 0, 0], [0, 0, 0, 0], [2, 0, 0, 0], [4, 0, 0, 2]]);
        assert_eq!(p.moved(Dir::Up).unwrap().cells, [[2, 0, 0, 2], [4, 0, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0]]);
        assert_eq!(p.moved(Dir::Left).unwrap().score, 4);
        let stuck = Position { cells: [[2, 0, 0, 0], [4, 0, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0]], score: 0 };
        assert_eq!(stuck.moved(Dir::Left), None);
    }

    #[test]
    fn a_move_scores_places_a_tile_and_counts_for_the_best() {
        let mut g = game([[2, 2, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0]]);
        assert!(g.play(Dir::Left));
        assert_eq!((g.now.score, g.best), (4, 4));
        assert_eq!(g.now.cells[0][0], 4);
        let tiles: Vec<u32> = g.now.cells.iter().flatten().copied().filter(|&v| v != 0).collect();
        assert_eq!(tiles.len(), 2, "one new tile");
        assert!(tiles.iter().all(|&v| v == 2 || v == 4));
    }

    #[test]
    fn a_move_that_changes_nothing_isnt_one() {
        let mut g = game([[2, 4, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0]]);
        let before = g.now;
        assert!(!g.play(Dir::Left));
        assert_eq!(g.now, before);
        assert_eq!(g.undo, None);
    }

    #[test]
    fn new_tiles_are_mostly_twos() {
        let mut g = Game::new(7);
        let mut fours = 0;
        for _ in 0..1000 {
            g.now = Position::default();
            g.place();
            fours += g.now.cells.iter().flatten().filter(|&&v| v == 4).count();
        }
        assert!((50..150).contains(&fours), "{fours} fours in 1000");
    }

    #[test]
    fn a_full_board_with_no_equal_neighbours_is_over() {
        let g = game([[2, 4, 2, 4], [4, 2, 4, 2], [2, 4, 2, 4], [4, 2, 4, 2]]);
        assert!(g.over());
        let g = game([[2, 4, 2, 4], [4, 2, 4, 2], [2, 4, 2, 4], [4, 2, 4, 4]]);
        assert!(!g.over(), "two 4s side by side can merge");
        let g = game([[2, 4, 2, 4], [4, 2, 4, 2], [2, 4, 2, 4], [4, 2, 4, 0]]);
        assert!(!g.over(), "a gap leaves room to move");
    }

    #[test]
    fn reaching_2048_is_a_win_and_play_goes_on() {
        let mut g = game([[1024, 1024, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0]]);
        assert!(!g.won());
        assert!(g.play(Dir::Left));
        assert!(g.won());
        assert!(g.play(Dir::Right));
    }

    #[test]
    fn undo_goes_back_one_move() {
        let mut g = game([[2, 2, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0]]);
        let start = g.now;
        assert!(!g.undo(), "nothing to undo yet");
        g.play(Dir::Left);
        g.play(Dir::Right);
        let after_one = g.undo.unwrap();
        assert!(g.undo());
        assert_eq!(g.now, after_one);
        assert!(!g.undo(), "only one step");
        assert_ne!(g.now, start);
        assert_eq!(g.best, 4, "the best stays");
    }

    #[test]
    fn a_new_game_can_be_undone() {
        let mut g = game([[2, 2, 8, 0], [0, 0, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0]]);
        g.play(Dir::Left);
        let played = g.now;
        g.new_game();
        assert_eq!(g.now.score, 0);
        assert_eq!(g.now.cells.iter().flatten().filter(|&&v| v != 0).count(), 2);
        assert!(g.undo());
        assert_eq!(g.now, played);
    }

    #[test]
    fn a_saved_game_loads_as_it_was() {
        let dir = std::env::temp_dir().join(format!("dwindle-2048-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("2048.json");
        let mut g = game([[2, 2, 8, 0], [0, 0, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0]]);
        g.play(Dir::Left);
        g.best = 9000;
        let newest = SAVES_MADE.fetch_add(2, Ordering::Relaxed) + 2;
        write_in_turn(&path, &serde_json::to_vec(&g).unwrap(), newest).unwrap();
        let loaded = Game::read(&path).unwrap();
        assert_eq!((loaded.now, loaded.best, loaded.undo), (g.now, g.best, g.undo));
        // One made earlier but held up doesn't replace it.
        write_in_turn(&path, &serde_json::to_vec(&game([[0; 4]; 4])).unwrap(), newest - 1).unwrap();
        assert_eq!(Game::read(&path).unwrap().now, g.now);
        std::fs::write(&path, "{\"now\":").unwrap();
        assert!(Game::read(&path).is_none(), "a damaged file starts a new game");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    const SCREEN: (i32, i32) = (1072, 1448);
    /// Where the board ends up: at the bottom.
    const BOARD: Rect = {
        let width = SCREEN.0 - 2 * theme::SPACE_M;
        Rect::new(theme::SPACE_M, SCREEN.1 - theme::SPACE_M - width, width, width)
    };

    fn on_screen(r: usize, c: usize) -> Rect {
        cell_rect(tile_size(BOARD.w), r, c).offset(BOARD.x, BOARD.y)
    }

    #[test]
    fn a_move_goes_out_fast_in_the_cells_that_changed() {
        let mut g = game([[2, 2, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0], [0, 0, 0, 16]]);
        let mut ui = Ui::new(Twenty48.view(&State { game: g.clone() }), SCREEN.0, SCREEN.1);
        ui.render();
        g.play(Dir::Left);
        ui.set_root(Twenty48.view(&State { game: g.clone() }));
        let damage = ui.render();
        let fast: Vec<Rect> = damage.iter().filter(|(_, k)| *k == Kind::Feedback).map(|(r, _)| *r).collect();
        let changed = (0..SIDE * SIDE).map(|i| (i / SIDE, i % SIDE)).filter(|&(r, c)| g.undo.unwrap().cells[r][c] != g.now.cells[r][c]);
        for (r, c) in changed {
            assert!(fast.iter().any(|f| f.intersects(&on_screen(r, c))), "cell {r}, {c} changed but isn't sent fast");
        }
        for (r, kind) in &damage {
            if r.intersects(&BOARD) {
                assert_eq!(*kind, Kind::Feedback, "{r:?}");
            }
            assert!(!r.covers(&BOARD), "the whole board is sent");
        }
    }

    #[test]
    fn a_swipe_on_the_board_moves_the_way_it_went() {
        let g = game([[2, 2, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0]]);
        let mut ui = Ui::new(Twenty48.view(&State { game: g }), SCREEN.0, SCREEN.1);
        ui.render();
        let mid = Point::new(BOARD.x + BOARD.w / 2, BOARD.y + BOARD.h / 2);
        let mut now = std::time::Duration::ZERO;
        let mut touch = |dx: i32, dy: i32, phase| {
            now += std::time::Duration::from_millis(20);
            ui.touch(Touch { finger: 1, at: Point::new(mid.x + dx, mid.y + dy), phase }, now);
        };
        touch(0, 0, TouchPhase::Down);
        touch(-30, 10, TouchPhase::Move);
        touch(-200, 40, TouchPhase::Move);
        touch(-300, 60, TouchPhase::Move);
        touch(-300, 60, TouchPhase::Up);
        touch(0, 0, TouchPhase::Down);
        touch(5, 20, TouchPhase::Up);
        touch(0, 0, TouchPhase::Down);
        touch(20, -150, TouchPhase::Up);
        assert_eq!(ui.output(), vec![Msg::Move(Dir::Left), Msg::Move(Dir::Up)], "once a swipe, and a tap is none");
    }

    #[test]
    fn the_arrows_move_from_the_start_and_reach_the_buttons_after_back() {
        use dwindle_ui::input::KeyEvent;
        let g = game([[2, 2, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0]]);
        let mut ui = Ui::new(Twenty48.view(&State { game: g }), SCREEN.0, SCREEN.1);
        ui.render();
        let ms = std::time::Duration::from_millis;
        ui.key(KeyEvent::press(Key::Left), ms(0));
        ui.key(KeyEvent { repeat: true, ..KeyEvent::press(Key::Left) }, ms(10));
        ui.key(KeyEvent::press(Key::Up), ms(20));
        assert_eq!(ui.output(), vec![Msg::Move(Dir::Left), Msg::Move(Dir::Up)], "a held arrow is one move");
        ui.key(KeyEvent::press(Key::Escape), ms(30));
        // Let go: up from the board to New game, at the right end of the row above.
        ui.key(KeyEvent::press(Key::Up), ms(40));
        ui.key(KeyEvent::press(Key::Enter), ms(50));
        assert_eq!(ui.output(), vec![Msg::NewGame]);
    }

    /// Writes pictures of the game as PGM files where `TWENTY48_SCREENS` says, to look
    /// at: `cargo test --lib -- --ignored twenty48_screens`.
    #[test]
    #[ignore]
    fn twenty48_screens() {
        let dir = std::env::var("TWENTY48_SCREENS").unwrap();
        let save = |name: &str, game: Game| {
            let mut ui = Ui::new(Twenty48.view(&State { game }), SCREEN.0, SCREEN.1);
            ui.render();
            let frame = ui.frame();
            let mut out = format!("P5\n{} {}\n255\n", frame.width, frame.height).into_bytes();
            out.extend_from_slice(&frame.pixels);
            std::fs::write(format!("{dir}/{name}.pgm"), out).unwrap();
        };
        save("new", Game::new(1));
        let mut g = game([[2, 4, 8, 16], [32, 64, 128, 256], [512, 1024, 2048, 4096], [8192, 16384, 0, 0]]);
        g.now.score = 123_456;
        g.best = 234_567;
        g.undo = Some(g.now);
        save("tiles", g);
        let mut g = game([[2, 4, 2, 4], [4, 2, 4, 2], [2, 4, 2, 4], [4, 2, 4, 2]]);
        g.now.score = 2_412;
        g.best = 20_480;
        save("over", g);
    }
}

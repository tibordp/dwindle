//! Snake, made for e-ink: it moves a cell at a time, slowly enough for the panel,
//! and only the cells that change are updated, with the fast black-and-white
//! waveform. Tap to the left or right of where the snake is going to turn, or with buttons
//! press the arrow for the way to go. The snake goes off one edge and comes back on the other,
//! so all the snake can run into is itself.

use std::any::Any;
use std::collections::VecDeque;
use std::time::Duration;

use dwindle_ui::component::{Component, Phase, Update, component};
use dwindle_ui::geom::{Point, Rect};
use dwindle_ui::input::{Key, KeyState, Touch, TouchPhase, buttons_only};
use dwindle_ui::surface::Painter;
use dwindle_ui::text::Span;
use dwindle_ui::theme;
use dwindle_ui::widget::{Constraints, Element, Event, EventCx, LayoutCx, PaintCx, Size, Status, Tree, Widget, for_me};

use dwindle_api::power::{self, Hold};
use dwindle_api::clock;
use dwindle_api::system::Request;

const CELL: i32 = 64;
const HEADER: i32 = 96;
/// A step takes this long at first, and at least the other as the score rises.
const SLOWEST: u64 = 330;
const FASTEST: u64 = 180;
const FASTER_PER_POINT: u64 = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dir {
    Up,
    Down,
    Left,
    Right,
}

impl Dir {
    fn delta(self) -> (i32, i32) {
        match self {
            Dir::Up => (0, -1),
            Dir::Down => (0, 1),
            Dir::Left => (-1, 0),
            Dir::Right => (1, 0),
        }
    }

    fn vertical(self) -> bool {
        matches!(self, Dir::Up | Dir::Down)
    }
}

type Cell = (i32, i32);

/// A step's outcome.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    Moved { head: Cell, vacated: Option<Cell>, food: Option<Cell> },
    Died,
}

struct Game {
    cols: i32,
    rows: i32,
    /// The head is first.
    body: VecDeque<Cell>,
    dir: Dir,
    /// The turn asked for since the last step.
    next: Option<Dir>,
    food: Cell,
    score: u32,
    random: u64,
}

impl Game {
    fn new(cols: i32, rows: i32, seed: u64) -> Game {
        let (x, y) = (cols / 2, rows / 2);
        let body = (0..3).map(|i| (x - i, y)).collect();
        let mut game = Game { cols, rows, body, dir: Dir::Right, next: None, food: (0, 0), score: 0, random: seed | 1 };
        game.food = game.free_cell();
        game
    }

    /// Xorshift: good enough to place food.
    fn next_random(&mut self) -> u64 {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 7;
        self.random ^= self.random << 17;
        self.random
    }

    fn free_cell(&mut self) -> Cell {
        let free = (self.cols * self.rows) as usize - self.body.len();
        if free == 0 {
            return self.body[0];
        }
        let mut skip = (self.next_random() % free as u64) as usize;
        for y in 0..self.rows {
            for x in 0..self.cols {
                if !self.body.contains(&(x, y)) {
                    if skip == 0 {
                        return (x, y);
                    }
                    skip -= 1;
                }
            }
        }
        self.body[0]
    }

    /// Turns the way that's nearest a tap at this cell: it can only go sideways.
    fn turn_towards(&mut self, x: f32, y: f32) {
        let (hx, hy) = self.body[0];
        self.next = Some(if self.dir.vertical() {
            if x < hx as f32 + 0.5 { Dir::Left } else { Dir::Right }
        } else if y < hy as f32 + 0.5 {
            Dir::Up
        } else {
            Dir::Down
        });
    }

    /// Turns `dir`, an arrow's way, if that's sideways.
    fn turn(&mut self, dir: Dir) {
        if dir.vertical() != self.dir.vertical() {
            self.next = Some(dir);
        }
    }

    fn step(&mut self) -> Step {
        if let Some(next) = self.next.take() {
            self.dir = next;
        }
        let (dx, dy) = self.dir.delta();
        let (hx, hy) = self.body[0];
        let head = ((hx + dx).rem_euclid(self.cols), (hy + dy).rem_euclid(self.rows));
        let eating = head == self.food;
        // The tail's cell is free by then, unless it's about to grow.
        let tail = if eating { None } else { self.body.back().copied() };
        if self.body.contains(&head) && Some(head) != tail {
            return Step::Died;
        }
        self.body.push_front(head);
        let vacated = if eating { None } else { self.body.pop_back() };
        let food = eating.then(|| {
            self.score += 1;
            self.food = self.free_cell();
            self.food
        });
        Step::Moved { head, vacated, food }
    }

    fn tick(&self) -> Duration {
        Duration::from_millis(SLOWEST.saturating_sub(self.score as u64 * FASTER_PER_POINT).max(FASTEST))
    }
}

#[derive(Default)]
struct Play {
    game: Option<Game>,
    running: bool,
    dead: bool,
    /// A timer is on its way.
    armed: bool,
    /// The pauses seen so far, to notice a new one.
    pauses: u32,
    started: bool,
}

/// The board, which runs the game itself.
struct Board {
    /// How many times the game has been told to pause.
    pauses: u32,
    on_running: fn(bool) -> Msg,
}

impl Board {
    fn origin(size: Size, game: &Game) -> Point {
        Point::new((size.w - game.cols * CELL) / 2, HEADER)
    }

    fn cell_rect(size: Size, game: &Game, (x, y): Cell) -> Rect {
        let at = Board::origin(size, game);
        Rect::new(at.x + x * CELL, at.y + y * CELL, CELL, CELL)
    }

    fn paint_body(p: &mut Painter, cell: Rect) {
        p.fill_rect(Rect::new(cell.x + 3, cell.y + 3, cell.w - 6, cell.h - 6), theme::INK);
    }

    fn paint_food(p: &mut Painter, cell: Rect) {
        p.fill_rect(Rect::new(cell.x + 18, cell.y + 18, cell.w - 36, cell.h - 36), theme::INK);
    }

    /// Starts the game, a new one if the last is over, or goes on with a paused one.
    fn run(&self, play: &mut Play, cx: &mut EventCx<Msg>) {
        let Some(game) = play.game.as_mut() else { return };
        if play.dead {
            *game = Game::new(game.cols, game.rows, clock::since_boot().as_nanos() as u64);
            play.dead = false;
        }
        play.running = true;
        play.started = true;
        play.pauses = self.pauses;
        if !play.armed {
            play.armed = true;
            cx.timer(game.tick());
        }
        cx.publish((self.on_running)(true));
        cx.invalidate();
    }

    fn pause(&self, play: &mut Play, cx: &mut EventCx<Msg>) {
        play.running = false;
        cx.publish((self.on_running)(false));
        cx.invalidate();
    }
}

/// The way an arrow key goes.
fn arrow(key: Key) -> Option<Dir> {
    match key {
        Key::Up => Some(Dir::Up),
        Key::Down => Some(Dir::Down),
        Key::Left => Some(Dir::Left),
        Key::Right => Some(Dir::Right),
        _ => None,
    }
}

impl Widget<Msg> for Board {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(Play::default())
    }

    fn focusable(&self) -> bool {
        true
    }

    fn holds_arrows(&self) -> bool {
        true
    }

    fn layout(&self, tree: &mut Tree, _: &mut LayoutCx, c: Constraints) -> Size {
        let size = c.constrain(c.max);
        let play: &mut Play = tree.state_mut();
        if play.game.is_none() {
            let seed = clock::since_boot().as_nanos() as u64;
            play.game = Some(Game::new((size.w - 2 * theme::SPACE_S) / CELL, (size.h - HEADER - theme::SPACE_S) / CELL, seed));
        }
        size
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let play: &Play = tree.state();
        let Some(game) = &play.game else { return };
        let size = tree.size;
        p.fill(theme::PAPER);
        // Focus on the board, which isn't holding the arrows: Enter takes them again.
        if cx.shows_focus(tree.id) && !cx.holds_arrows(tree.id) {
            p.stroke_rounded(Rect::new(0, 0, size.w, size.h), theme::RADIUS, theme::FOCUS, theme::INK);
        }
        let score = cx.fonts.layout(&[Span::new(format!("{}", game.score), theme::title())], None, Some(1));
        cx.fonts.draw(p, &score, Point::new(theme::SPACE_M, (HEADER - score.height()) / 2));
        let at = Board::origin(size, game);
        p.stroke_rect(Rect::new(at.x - theme::BORDER, at.y - theme::BORDER, game.cols * CELL + 2 * theme::BORDER, game.rows * CELL + 2 * theme::BORDER), theme::BORDER, theme::INK);
        for &cell in &game.body {
            Board::paint_body(p, Board::cell_rect(size, game, cell));
        }
        Board::paint_food(p, Board::cell_rect(size, game, game.food));
        if !play.running {
            let message = match (play.dead, play.started, buttons_only()) {
                (true, _, false) => "Game over. Tap to play again.",
                (false, true, false) => "Paused. Tap to resume.",
                (false, false, false) => "Tap to start, then tap beside the snake to turn.",
                (true, _, true) => "Game over. Press the middle button to play again.",
                (false, true, true) => "Paused. Press the middle button to go on.",
                (false, false, true) => "Press the middle button to start, then the arrows to turn.",
            };
            let text = cx.fonts.layout(&[Span::new(message, theme::body())], Some((size.w - 4 * theme::SPACE_L) as f32), Some(3));
            let (w, h) = (text.width() + 2 * theme::SPACE_L, text.height() + 2 * theme::SPACE_L);
            // In the upper part, as the game starts in the middle.
            let bx = Rect::new((size.w - w) / 2, size.h / 4 - h / 2, w, h);
            p.fill_rounded(bx, theme::RADIUS, theme::PAPER);
            p.stroke_rounded(bx, theme::RADIUS, theme::BORDER, theme::INK);
            cx.fonts.draw(p, &text, Point::new(bx.x + theme::SPACE_L, bx.y + theme::SPACE_L));
        }
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<Msg>, event: &Event) -> Status {
        if !for_me(cx) {
            return Status::Ignored;
        }
        let size = tree.size;
        let play: &mut Play = tree.state_mut();
        match *event {
            Event::Touch(Touch { finger, at, phase: TouchPhase::Down }) => {
                cx.capture(finger);
                let Some(game) = play.game.as_mut() else { return Status::Ignored };
                if play.running {
                    let origin = Board::origin(size, game);
                    game.turn_towards((at.x - origin.x) as f32 / CELL as f32, (at.y - origin.y) as f32 / CELL as f32);
                } else {
                    self.run(play, cx);
                }
                Status::Handled
            }
            Event::Key(k) if k.state == KeyState::Pressed => {
                match k.key {
                    Key::Enter if play.running => self.pause(play, cx),
                    Key::Enter => self.run(play, cx),
                    // Back, letting go of the board.
                    Key::Escape if play.running => self.pause(play, cx),
                    key => match (arrow(key), play.game.as_mut()) {
                        (Some(dir), Some(game)) if play.running => game.turn(dir),
                        (Some(_), _) => {}
                        (None, _) => return Status::Ignored,
                    },
                }
                Status::Handled
            }
            Event::Touch(_) => Status::Handled,
            Event::Timer => {
                play.armed = false;
                if !play.running {
                    return Status::Handled;
                }
                if self.pauses != play.pauses {
                    play.pauses = self.pauses;
                    self.pause(play, cx);
                    return Status::Handled;
                }
                let Some(game) = play.game.as_mut() else { return Status::Ignored };
                match game.step() {
                    Step::Died => {
                        play.running = false;
                        play.dead = true;
                        cx.publish((self.on_running)(false));
                        cx.invalidate();
                    }
                    Step::Moved { head, vacated, food } => {
                        cx.motion(Board::cell_rect(size, game, head));
                        if let Some(cell) = vacated {
                            cx.motion(Board::cell_rect(size, game, cell));
                        }
                        if let Some(cell) = food {
                            cx.motion(Board::cell_rect(size, game, cell));
                            cx.motion(Rect::new(0, 0, size.w, HEADER - theme::BORDER));
                        }
                        play.armed = true;
                        cx.timer(game.tick());
                    }
                }
                Status::Handled
            }
            _ => Status::Ignored,
        }
    }
}

struct Snake;

#[derive(Default)]
struct State {
    pauses: u32,
    /// Keeps the system up and the light on while it's being played.
    awake: Option<Hold>,
}

#[derive(Clone, Copy)]
enum Msg {
    Running(bool),
}

impl Component for Snake {
    type State = State;
    type Msg = Msg;
    type Out = Request;

    fn phase(&self, state: &mut State, phase: Phase) -> Update<Msg, Request> {
        if matches!(phase, Phase::Hidden | Phase::Sleeping | Phase::Covered) {
            state.pauses += 1;
        }
        Update::none()
    }

    fn update(&self, state: &mut State, msg: Msg) -> Update<Msg, Request> {
        let Msg::Running(running) = msg;
        state.awake = running.then(|| power::hold("snake").awake().light());
        Update::none()
    }

    fn view(&self, state: &State) -> Element<Msg> {
        Element::new(Board { pauses: state.pauses, on_running: Msg::Running }).autofocus()
    }
}

pub fn root() -> Element<Request> {
    component(Snake)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game() -> Game {
        let mut game = Game::new(10, 10, 42);
        game.food = (0, 0);
        game
    }

    #[test]
    fn it_moves_a_cell_at_a_time_leaving_the_tail_behind() {
        let mut g = game();
        assert_eq!(g.step(), Step::Moved { head: (6, 5), vacated: Some((3, 5)), food: None });
        assert_eq!(g.body.len(), 3);
    }

    #[test]
    fn eating_grows_it_scores_and_puts_food_somewhere_free() {
        let mut g = game();
        g.food = (6, 5);
        let Step::Moved { vacated, food, .. } = g.step() else { panic!("it lived") };
        assert_eq!(vacated, None);
        assert_eq!((g.score, g.body.len()), (1, 4));
        assert!(!g.body.contains(&food.unwrap()));
    }

    #[test]
    fn a_tap_only_ever_turns_it_sideways() {
        let mut g = game();
        // Going right: a tap behind the head isn't a way to reverse.
        g.turn_towards(0.0, 1.0);
        assert_eq!(g.next, Some(Dir::Up));
        g.turn_towards(0.0, 8.0);
        assert_eq!(g.next, Some(Dir::Down));
        g.step();
        assert_eq!(g.dir, Dir::Down);
        g.turn_towards(1.0, 0.0);
        assert_eq!(g.next, Some(Dir::Left));
    }

    #[test]
    fn an_arrow_only_ever_turns_it_sideways() {
        let mut g = game();
        g.turn(Dir::Left);
        assert_eq!(g.next, None, "going right: left would be back into itself");
        g.turn(Dir::Down);
        g.step();
        assert_eq!(g.dir, Dir::Down);
        g.turn(Dir::Up);
        assert_eq!(g.next, None);
    }

    #[test]
    fn the_middle_starts_and_pauses_and_back_pauses_too() {
        use dwindle_ui::input::KeyEvent;
        use dwindle_ui::runtime::Ui;
        let ms = Duration::from_millis;
        let mut ui = Ui::new(Snake.view(&State::default()), 600, 800);
        ui.render();
        let running = |ui: &mut Ui<Msg>| ui.output().into_iter().map(|Msg::Running(r)| r).collect::<Vec<_>>();
        ui.key(KeyEvent::press(Key::Enter), ms(0));
        ui.key(KeyEvent::press(Key::Enter), ms(10));
        ui.key(KeyEvent::press(Key::Enter), ms(20));
        ui.key(KeyEvent::press(Key::Escape), ms(30));
        assert_eq!(running(&mut ui), [true, false, true, false]);
        assert!(!ui.key(KeyEvent::press(Key::Escape), ms(40)), "let go: Back is the system's");
    }

    #[test]
    fn it_comes_back_on_the_other_side_of_every_edge() {
        let mut g = game();
        for dir in [Dir::Right, Dir::Left, Dir::Up, Dir::Down] {
            g.body = VecDeque::from([match dir {
                Dir::Right => (9, 5),
                Dir::Left => (0, 5),
                Dir::Up => (5, 0),
                Dir::Down => (5, 9),
            }]);
            g.dir = dir;
            let expected = match dir {
                Dir::Right => (0, 5),
                Dir::Left => (9, 5),
                Dir::Up => (5, 9),
                Dir::Down => (5, 0),
            };
            let Step::Moved { head, .. } = g.step() else { panic!("{dir:?} killed it") };
            assert_eq!(head, expected);
        }
    }

    #[test]
    fn its_own_body_is_fatal_but_the_tail_moves_out_of_the_way() {
        let mut g = game();
        g.body = VecDeque::from([(5, 5), (5, 6), (6, 6), (6, 5), (6, 4)]);
        g.dir = Dir::Right;
        assert_eq!(g.step(), Step::Died, "it runs into itself");

        let mut g = game();
        g.body = VecDeque::from([(5, 5), (5, 6), (6, 6), (6, 5)]);
        g.dir = Dir::Right;
        assert!(matches!(g.step(), Step::Moved { .. }), "where the tail just left is free");
    }

    #[test]
    fn it_speeds_up_but_only_so_far() {
        let mut g = game();
        assert_eq!(g.tick(), Duration::from_millis(SLOWEST));
        g.score = 1000;
        assert_eq!(g.tick(), Duration::from_millis(FASTEST));
    }
}

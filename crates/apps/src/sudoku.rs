//! Sudoku. Puzzles are made on the device, each with exactly one solution, and rated by
//! the techniques a logical solver needs: singles for Easy, locked candidates and pairs as
//! well for Medium, and more than that for Hard. Selecting a square and entering into it
//! update only the squares that change, with the fast waveform. The game in progress is
//! saved after every change, as the app can be closed at any time.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use dwindle_api::clock;
use dwindle_api::files::write_atomic;
use dwindle_api::log;
use dwindle_api::system::{self, Request};
use dwindle_ui::component::{Component, Task, Update, component};
use dwindle_ui::geom::{Point, Rect};
use dwindle_ui::input::{Key, KeyState, Touch, TouchPhase};
use dwindle_ui::surface::Painter;
use dwindle_ui::text::{FontClass, Span, TextStyle};
use dwindle_ui::theme;
use dwindle_ui::widget::{Constraints, Element, Event, EventCx, LayoutCx, PaintCx, Size, Status, Tree, Widget, for_me};
use dwindle_ui::widgets::{Icon, Track, button, column, dialog, expand, grid, icon_button, modal, page, row, text};

/// A grid of digits, row by row; 0 is an empty square.
type Grid = [u8; 81];
/// A set of digits: 1 is bit 0, 9 is bit 8.
type Mask = u16;
const ALL: Mask = 0x1ff;

const fn bit(d: u8) -> Mask {
    1 << (d - 1)
}

/// Which box a square is in, numbered as rows are.
const fn box_of(i: usize) -> usize {
    i / 27 * 3 + i % 9 / 3
}

/// The 27 units: the rows, then the columns, then the boxes.
const UNITS: [[u8; 9]; 27] = units();

const fn units() -> [[u8; 9]; 27] {
    let mut units = [[0; 9]; 27];
    let mut k = 0;
    while k < 9 {
        let mut j = 0;
        while j < 9 {
            units[k][j] = (k * 9 + j) as u8;
            units[9 + k][j] = (j * 9 + k) as u8;
            units[18 + k][j] = ((k / 3 * 3 + j / 3) * 9 + k % 3 * 3 + j % 3) as u8;
            j += 1;
        }
        k += 1;
    }
    units
}

/// The 20 squares that share a row, column or box with each square.
const PEERS: [[u8; 20]; 81] = peers();

const fn peers() -> [[u8; 20]; 81] {
    let mut peers = [[0; 20]; 81];
    let mut i = 0;
    while i < 81 {
        let mut n = 0;
        let mut j = 0;
        while j < 81 {
            if j != i && (j / 9 == i / 9 || j % 9 == i % 9 || box_of(j) == box_of(i)) {
                peers[i][n] = j as u8;
                n += 1;
            }
            j += 1;
        }
        i += 1;
    }
    peers
}

/// Whether square `i` is in unit `u`, as [`UNITS`] numbers them.
fn in_unit(i: usize, u: usize) -> bool {
    match u {
        0..9 => i / 9 == u,
        9..18 => i % 9 == u - 9,
        _ => box_of(i) == u - 18,
    }
}

/// Splitmix64, seeded from the clock and the kernel: enough to tell puzzles apart.
struct Rng(u64);

impl Rng {
    fn seeded() -> Rng {
        let mut seed = clock::now_precise().as_nanos() as u64;
        let mut bytes = [0; 8];
        if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes)).is_ok() {
            seed ^= u64::from_le_bytes(bytes);
        }
        Rng(seed)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            items.swap(i, self.below(i + 1));
        }
    }
}

/// A grid filled in by trial and error, with the digits each row, column and box has used.
#[derive(Clone)]
struct Search {
    grid: Grid,
    used: [Mask; 27],
}

impl Search {
    /// None if two of the puzzle's digits clash.
    fn new(puzzle: &Grid) -> Option<Search> {
        let mut search = Search { grid: [0; 81], used: [0; 27] };
        for (i, &d) in puzzle.iter().enumerate() {
            if d != 0 {
                if d > 9 || search.free(i) & bit(d) == 0 {
                    return None;
                }
                search.set(i, d);
            }
        }
        Some(search)
    }

    fn units(i: usize) -> [usize; 3] {
        [i / 9, 9 + i % 9, 18 + box_of(i)]
    }

    fn free(&self, i: usize) -> Mask {
        let [r, c, b] = Search::units(i);
        ALL & !(self.used[r] | self.used[c] | self.used[b])
    }

    fn set(&mut self, i: usize, d: u8) {
        self.grid[i] = d;
        for u in Search::units(i) {
            self.used[u] |= bit(d);
        }
    }

    fn clear(&mut self, i: usize) {
        let d = self.grid[i];
        self.grid[i] = 0;
        for u in Search::units(i) {
            self.used[u] &= !bit(d);
        }
    }

    /// The empty square with the fewest digits left to try, and those digits; None once
    /// the grid is full.
    fn tightest(&self) -> Option<(usize, Mask)> {
        let mut best = None;
        let mut fewest = 10;
        for i in 0..81 {
            if self.grid[i] == 0 {
                let free = self.free(i);
                let n = free.count_ones();
                if n < fewest {
                    fewest = n;
                    best = Some((i, free));
                    if n <= 1 {
                        break;
                    }
                }
            }
        }
        best
    }

    /// Counts solutions up to `limit`, keeping the first one found.
    fn count(&mut self, limit: usize, first: &mut Option<Grid>) -> usize {
        let Some((i, mut free)) = self.tightest() else {
            first.get_or_insert(self.grid);
            return 1;
        };
        let mut found = 0;
        while free != 0 && found < limit {
            let d = free.trailing_zeros() as u8 + 1;
            free &= free - 1;
            self.set(i, d);
            found += self.count(limit - found, first);
            self.clear(i);
        }
        found
    }

    /// Fills the grid in, trying digits in a random order.
    fn fill(&mut self, rng: &mut Rng) -> bool {
        let Some((i, free)) = self.tightest() else { return true };
        let mut digits: Vec<u8> = (1..=9).filter(|&d| free & bit(d) != 0).collect();
        rng.shuffle(&mut digits);
        for d in digits {
            self.set(i, d);
            if self.fill(rng) {
                return true;
            }
            self.clear(i);
        }
        false
    }
}

/// How many solutions a puzzle has, counting no further than `limit`, and the first.
fn solutions(puzzle: &Grid, limit: usize) -> (usize, Option<Grid>) {
    let Some(mut search) = Search::new(puzzle) else { return (0, None) };
    let mut first = None;
    let n = search.count(limit, &mut first);
    (n, first)
}

fn full_grid(rng: &mut Rng) -> Grid {
    let mut search = Search::new(&[0; 81]).expect("an empty grid");
    // An empty grid can always be filled in.
    search.fill(rng);
    search.grid
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Level {
    Easy,
    Medium,
    Hard,
}

impl Level {
    const ALL: [Level; 3] = [Level::Easy, Level::Medium, Level::Hard];

    fn name(self) -> &'static str {
        match self {
            Level::Easy => "Easy",
            Level::Medium => "Medium",
            Level::Hard => "Hard",
        }
    }

    /// The fewest clues a puzzle of this level is left with, so that an easier one isn't
    /// also sparse. A hard one has as few as it takes to stay with one solution.
    fn fewest_clues(self) -> usize {
        match self {
            Level::Easy => 32,
            Level::Medium => 26,
            Level::Hard => 0,
        }
    }
}

/// A grid as someone solving it by logic sees it: the squares filled in, and the digits
/// each empty square could still take.
#[derive(Clone)]
struct Logic {
    grid: Grid,
    candidates: [Mask; 81],
}

impl Logic {
    fn new(puzzle: &Grid) -> Option<Logic> {
        let mut logic = Logic { grid: [0; 81], candidates: [ALL; 81] };
        for (i, &d) in puzzle.iter().enumerate() {
            if d != 0 && !logic.place(i, d) {
                return None;
            }
        }
        Some(logic)
    }

    /// False if `d` can't go in square `i`.
    fn place(&mut self, i: usize, d: u8) -> bool {
        if d == 0 || d > 9 || self.candidates[i] & bit(d) == 0 {
            return false;
        }
        self.grid[i] = d;
        self.candidates[i] = 0;
        for &p in &PEERS[i] {
            self.candidates[p as usize] &= !bit(d);
        }
        true
    }

    fn solved(&self) -> bool {
        self.grid.iter().all(|&d| d != 0)
    }

    /// Fills in naked singles (a square with one digit left) and hidden singles (a digit
    /// with one square left in a unit) until there are none. False on a contradiction.
    fn singles(&mut self) -> bool {
        loop {
            let mut progress = false;
            for i in 0..81 {
                if self.grid[i] == 0 {
                    match self.candidates[i].count_ones() {
                        0 => return false,
                        1 => {
                            let d = self.candidates[i].trailing_zeros() as u8 + 1;
                            self.place(i, d);
                            progress = true;
                        }
                        _ => {}
                    }
                }
            }
            for unit in &UNITS {
                for d in 1..=9 {
                    if unit.iter().any(|&i| self.grid[i as usize] == d) {
                        continue;
                    }
                    let mut places = unit.iter().map(|&i| i as usize).filter(|&i| self.candidates[i] & bit(d) != 0);
                    match (places.next(), places.next()) {
                        (None, _) => return false,
                        (Some(i), None) => {
                            self.place(i, d);
                            progress = true;
                        }
                        _ => {}
                    }
                }
            }
            if !progress {
                return true;
            }
        }
    }

    /// Takes `digits` out of the candidates of the squares of `unit` that `keep` doesn't
    /// pick. Whether that ruled anything out.
    fn rule_out(&mut self, unit: usize, digits: Mask, keep: impl Fn(usize) -> bool) -> bool {
        let mut changed = false;
        for &i in &UNITS[unit] {
            let i = i as usize;
            if !keep(i) && self.candidates[i] & digits != 0 {
                self.candidates[i] &= !digits;
                changed = true;
            }
        }
        changed
    }

    /// Locked candidates. Pointing: where a digit can only go in one row or column of a
    /// box, the digit goes nowhere else in that row or column. Claiming: where a digit can
    /// only go in one box of a row or column, the digit goes nowhere else in that box.
    /// Whether that ruled anything out.
    fn locked(&mut self) -> bool {
        let mut changed = false;
        for b in 18..27 {
            let first = UNITS[b][0] as usize;
            let lines = [first / 9, first / 9 + 1, first / 9 + 2, 9 + first % 9, 10 + first % 9, 11 + first % 9];
            for line in lines {
                for d in 1..=9 {
                    let has = |logic: &Logic, u: usize, inside: bool, other: usize| {
                        UNITS[u].iter().any(|&i| in_unit(i as usize, other) == inside && logic.candidates[i as usize] & bit(d) != 0)
                    };
                    if !has(self, b, true, line) {
                        continue;
                    }
                    let rest_of_box = has(self, b, false, line);
                    let rest_of_line = has(self, line, false, b);
                    if !rest_of_box && rest_of_line {
                        changed |= self.rule_out(line, bit(d), |i| in_unit(i, b));
                    } else if !rest_of_line && rest_of_box {
                        changed |= self.rule_out(b, bit(d), |i| in_unit(i, line));
                    }
                }
            }
        }
        changed
    }

    /// Naked pairs (two squares of a unit left with the same two digits, which then go
    /// nowhere else in it) and hidden pairs (two digits left with the same two squares of a
    /// unit, which then take nothing else). Whether that ruled anything out.
    fn pairs(&mut self) -> bool {
        let mut changed = false;
        for u in 0..27 {
            let cells = UNITS[u].map(|i| i as usize);
            for a in 0..9 {
                let m = self.candidates[cells[a]];
                if m.count_ones() != 2 {
                    continue;
                }
                for &b in &cells[a + 1..] {
                    if self.candidates[b] == m {
                        changed |= self.rule_out(u, m, |i| i == cells[a] || i == b);
                    }
                }
            }
            // Where each digit can go, as a set of the unit's positions.
            let mut places = [0u16; 9];
            for (k, &i) in cells.iter().enumerate() {
                for (d, p) in places.iter_mut().enumerate() {
                    if self.candidates[i] & (1 << d) != 0 {
                        *p |= 1 << k;
                    }
                }
            }
            for d1 in 0..9 {
                if places[d1].count_ones() != 2 {
                    continue;
                }
                for d2 in d1 + 1..9 {
                    if places[d2] == places[d1] {
                        let keep = (1 << d1) | (1 << d2);
                        for (k, &i) in cells.iter().enumerate() {
                            if places[d1] & (1 << k) != 0 && self.candidates[i] & !keep != 0 {
                                self.candidates[i] &= keep;
                                changed = true;
                            }
                        }
                    }
                }
            }
        }
        changed
    }
}

/// The level a puzzle is, by the techniques solving it by logic takes: Hard if the
/// techniques of Medium aren't enough. None if the puzzle has no solution. Puzzles with
/// several solutions come out Hard, so a Hard one has to be checked by [`solutions`].
fn rate(puzzle: &Grid) -> Option<Level> {
    let mut logic = Logic::new(puzzle)?;
    let mut level = Level::Easy;
    loop {
        if !logic.singles() {
            return None;
        }
        if logic.solved() {
            return Some(level);
        }
        if logic.locked() || logic.pairs() {
            level = Level::Medium;
        } else {
            return Some(Level::Hard);
        }
    }
}

/// Clues taken out of a full grid, in pairs opposite each other through the middle, for
/// as long as the puzzle stays solvable at `level` or easier, with one solution.
fn take_out(solution: &Grid, level: Level, rng: &mut Rng) -> Grid {
    let mut puzzle = *solution;
    let mut clues = 81;
    let mut order: Vec<usize> = (0..=40).collect();
    rng.shuffle(&mut order);
    for i in order {
        let j = 80 - i;
        let taken = if i == j { 1 } else { 2 };
        if clues - taken < level.fewest_clues() {
            continue;
        }
        puzzle[i] = 0;
        puzzle[j] = 0;
        let keeps = match (level, rate(&puzzle)) {
            (Level::Easy, rated) => rated == Some(Level::Easy),
            // Solved by logic, so there's one solution.
            (_, Some(Level::Easy | Level::Medium)) => true,
            (Level::Medium, _) => false,
            (Level::Hard, _) => solutions(&puzzle, 2).0 == 1,
        };
        if keeps {
            clues -= taken;
        } else {
            puzzle[i] = solution[i];
            puzzle[j] = solution[j];
        }
    }
    puzzle
}

/// Gives up looking for a puzzle of the level asked for after this many, and takes the
/// last one, whatever level it is.
const MOST_TRIES: usize = 500;

/// A puzzle of `level` with one solution, and the solution.
fn make(level: Level, rng: &mut Rng) -> (Grid, Grid, Level) {
    let mut last = None;
    for _ in 0..MOST_TRIES {
        let solution = full_grid(rng);
        let puzzle = take_out(&solution, level, rng);
        let rated = rate(&puzzle).unwrap_or(Level::Hard);
        if rated == level {
            return (puzzle, solution, level);
        }
        last = Some((puzzle, solution, rated));
    }
    last.expect("at least one try")
}

/// Squares as they were before a change, to put back.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Move(Vec<(u8, u8, Mask)>);

/// Undo goes back this many changes at most.
const UNDO_MOST: usize = 500;

/// The game in progress, as it's saved.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Game {
    /// Tells one puzzle from another.
    id: u64,
    level: Level,
    #[serde(with = "digits")]
    givens: Grid,
    #[serde(with = "digits")]
    solution: Grid,
    #[serde(with = "digits")]
    entries: Grid,
    #[serde(with = "marks")]
    pencil: [Mask; 81],
    #[serde(default)]
    undo: Vec<Move>,
}

impl Game {
    fn new(id: u64, level: Level, givens: Grid, solution: Grid) -> Game {
        Game { id, level, givens, solution, entries: [0; 81], pencil: [0; 81], undo: Vec::new() }
    }

    /// A new puzzle of `level`.
    fn made(level: Level, rng: &mut Rng) -> Game {
        let (givens, solution, level) = make(level, rng);
        Game::new(rng.next(), level, givens, solution)
    }

    fn digit(&self, i: usize) -> u8 {
        if self.givens[i] != 0 { self.givens[i] } else { self.entries[i] }
    }

    fn record(&mut self, was: Vec<(u8, u8, Mask)>) {
        self.undo.push(Move(was));
        if self.undo.len() > UNDO_MOST {
            self.undo.remove(0);
        }
    }

    /// Puts `d` in square `i`, and takes `d` out of the pencil marks of the squares that
    /// share a unit with square `i`. Whether anything changed.
    fn enter(&mut self, i: usize, d: u8) -> bool {
        if self.givens[i] != 0 || (self.entries[i] == d && self.pencil[i] == 0) {
            return false;
        }
        let mut was = vec![(i as u8, self.entries[i], self.pencil[i])];
        self.entries[i] = d;
        self.pencil[i] = 0;
        for &p in &PEERS[i] {
            let p = p as usize;
            if self.pencil[p] & bit(d) != 0 {
                was.push((p as u8, self.entries[p], self.pencil[p]));
                self.pencil[p] &= !bit(d);
            }
        }
        self.record(was);
        true
    }

    /// Adds or removes the pencil mark `d` in an empty square. Whether anything changed.
    fn mark(&mut self, i: usize, d: u8) -> bool {
        if self.givens[i] != 0 || self.entries[i] != 0 {
            return false;
        }
        self.record(vec![(i as u8, 0, self.pencil[i])]);
        self.pencil[i] ^= bit(d);
        true
    }

    /// Takes out the entry in square `i`, or its pencil marks if there's none.
    /// Whether anything changed.
    fn erase(&mut self, i: usize) -> bool {
        if self.givens[i] != 0 || (self.entries[i] == 0 && self.pencil[i] == 0) {
            return false;
        }
        self.record(vec![(i as u8, self.entries[i], self.pencil[i])]);
        if self.entries[i] != 0 {
            self.entries[i] = 0;
        } else {
            self.pencil[i] = 0;
        }
        true
    }

    /// Undoes the last change, and gives the square that change was made in.
    fn take_back(&mut self) -> Option<usize> {
        let Move(was) = self.undo.pop()?;
        for &(i, d, marks) in was.iter().rev() {
            self.entries[i as usize] = d;
            self.pencil[i as usize] = marks;
        }
        was.first().map(|&(i, _, _)| i as usize)
    }

    /// How many squares are wrong, once every square is filled in.
    fn wrong(&self) -> Option<usize> {
        if (0..81).any(|i| self.digit(i) == 0) {
            return None;
        }
        Some((0..81).filter(|&i| self.digit(i) != self.solution[i]).count())
    }

    fn solved(&self) -> bool {
        self.wrong() == Some(0)
    }

    /// Whether the game read is one that can go on: one solution that fits the
    /// givens, and entries only in the other squares.
    fn sound(&self) -> bool {
        let fits = (0..81).all(|i| {
            (self.givens[i] == 0 || self.givens[i] == self.solution[i])
                && (self.givens[i] == 0 || self.entries[i] == 0)
                && self.pencil[i] & !ALL == 0
        });
        let undo = self.undo.iter().flat_map(|m| &m.0).all(|&(i, d, marks)| i < 81 && d <= 9 && marks & !ALL == 0 && self.givens[i as usize] == 0);
        fits && undo && self.solution.iter().all(|&d| d != 0) && Search::new(&self.solution).is_some()
    }
}

/// A grid saved as a string of 81 digits.
mod digits {
    use serde::de::Error;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(grid: &super::Grid, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&grid.iter().map(|&d| char::from(b'0' + d)).collect::<String>())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<super::Grid, D::Error> {
        let text = String::deserialize(d)?;
        let digits: Vec<u8> = text.bytes().map(|b| b.wrapping_sub(b'0')).collect();
        if digits.iter().any(|&d| d > 9) {
            return Err(D::Error::custom("a grid has only the digits 0 to 9"));
        }
        digits.try_into().map_err(|_| D::Error::custom("a grid has 81 digits"))
    }
}

/// Pencil marks saved as a list of 81 sets of digits.
mod marks {
    use serde::de::Error;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(marks: &[super::Mask; 81], s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(marks)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[super::Mask; 81], D::Error> {
        let marks = Vec::<super::Mask>::deserialize(d)?;
        marks.try_into().map_err(|_| D::Error::custom("there are pencil marks for 81 squares"))
    }
}

fn saved_file() -> PathBuf {
    system::data_dir().join("sudoku.json")
}

/// The saved game, if there is one.
fn load(path: &Path) -> io::Result<Option<Game>> {
    let text = match std::fs::read_to_string(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        read => read?,
    };
    let game: Game = serde_json::from_str(&text).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if !game.sound() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "the saved game contradicts its own solution"));
    }
    Ok(Some(game))
}

/// Counts saves, so that one finishing late doesn't write over a later one.
static SAVES: AtomicU64 = AtomicU64::new(0);
/// The last save written.
static WRITTEN: Mutex<u64> = Mutex::new(0);

fn write(path: &Path, count: u64, text: &str) -> io::Result<()> {
    let mut written = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    if *written > count {
        return Ok(());
    }
    *written = count;
    write_atomic(path, text.as_bytes(), 0o644)
}

fn save(game: &Game) -> Task<Msg> {
    let count = SAVES.fetch_add(1, Ordering::Relaxed) + 1;
    let text = match serde_json::to_string(game) {
        Ok(text) => text,
        Err(e) => return Task::future(async move { Msg::Saved(Err(e.to_string())) }),
    };
    Task::future(async move {
        let written = tokio::task::spawn_blocking(move || write(&saved_file(), count, &text)).await;
        Msg::Saved(match written {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(e.to_string()),
            Err(e) => Err(e.to_string()),
        })
    })
}

/// How a square looks: a change of look is all that's updated, and fast.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Look {
    digit: u8,
    given: bool,
    marks: Mask,
    selected: bool,
    /// The square has the digit the selected one has.
    same: bool,
}

/// Lines between squares, and between boxes and round the board.
const THIN: i32 = 2;
const THICK: i32 = 6;
const DIGIT: TextStyle = TextStyle::new(FontClass::Sans, 76.0);
const MARK: TextStyle = TextStyle::new(FontClass::Sans, 34.0);
/// The ring round a square with the selected square's digit.
const RING: i32 = 4;
const RING_INSET: i32 = 8;

/// Where the squares are, for a board of some size.
struct Geometry {
    x: i32,
    y: i32,
    cell: i32,
    side: i32,
}

impl Geometry {
    fn of(size: Size) -> Geometry {
        let fit = size.w.min(size.h);
        let cell = (fit - 4 * THICK - 6 * THIN) / 9;
        let side = 9 * cell + 4 * THICK + 6 * THIN;
        Geometry { x: (size.w - side) / 2, y: (size.h - side) / 2, cell, side }
    }

    /// Where row or column `k` starts, from the board's edge.
    fn start(&self, k: i32) -> i32 {
        k * self.cell + (1 + k / 3) * THICK + (k - k / 3) * THIN
    }

    fn square(&self, i: usize) -> Rect {
        let (row, col) = ((i / 9) as i32, (i % 9) as i32);
        Rect::new(self.x + self.start(col), self.y + self.start(row), self.cell, self.cell)
    }

    fn at(&self, p: Point) -> Option<usize> {
        let (dx, dy) = (p.x - self.x, p.y - self.y);
        if !(0..self.side).contains(&dx) || !(0..self.side).contains(&dy) {
            return None;
        }
        let (col, row) = (dx * 9 / self.side, dy * 9 / self.side);
        Some((row * 9 + col) as usize)
    }
}

/// The board: the biggest square that fits the space given, in its middle. The squares whose
/// look changed since it last drew go out fast, however many messages came between.
struct Board {
    looks: [Look; 81],
}

#[derive(Default)]
struct Drawn {
    /// Each square as last drawn.
    looks: Option<[Look; 81]>,
    /// The squares that differ from that, to be shown fast.
    fresh: Vec<u8>,
}

impl Board {
    fn paint_square(cx: &mut PaintCx, p: &mut Painter, r: Rect, look: Look) {
        let (paper, ink) = if look.selected { (theme::INK, theme::PAPER) } else { (theme::PAPER, theme::INK) };
        p.fill_rect(r, paper);
        if look.same {
            p.stroke_rounded(r.inset(RING_INSET), theme::RADIUS, RING, theme::INK);
        }
        let mut centred = |p: &mut Painter, text: String, style: TextStyle, area: Rect| {
            let laid = cx.fonts.layout(&[Span::new(text, TextStyle { grey: ink, ..style })], None, Some(1));
            cx.fonts.draw(p, &laid, Point::new(area.x + (area.w - laid.width()) / 2, area.y + (area.h - laid.height()) / 2));
        };
        if look.digit != 0 {
            let style = if look.given { DIGIT.bold() } else { DIGIT };
            centred(p, look.digit.to_string(), style, r);
        } else {
            let third = r.w / 3;
            for d in 1..=9u8 {
                if look.marks & bit(d) != 0 {
                    let k = i32::from(d - 1);
                    let area = Rect::new(r.x + (r.w - 3 * third) / 2 + k % 3 * third, r.y + (r.h - 3 * third) / 2 + k / 3 * third, third, third);
                    centred(p, d.to_string(), MARK, area);
                }
            }
        }
    }
}

impl Widget<Msg> for Board {
    fn state(&self) -> Box<dyn std::any::Any + Send> {
        Box::new(Drawn::default())
    }

    fn layout(&self, tree: &mut Tree, _: &mut LayoutCx, c: Constraints) -> Size {
        let drawn: &mut Drawn = tree.state_mut();
        // The first frame, and a new puzzle's, goes out at quality with the page.
        drawn.fresh = match &drawn.looks {
            Some(was) => (0..81).filter(|&i| was[i] != self.looks[i]).map(|i| i as u8).collect(),
            None => Vec::new(),
        };
        drawn.looks = Some(self.looks);
        c.constrain(Size::new(c.max.w, c.max.w.min(c.max.h)))
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let g = Geometry::of(tree.size);
        p.fill_rect(Rect::new(g.x, g.y, g.side, g.side), theme::INK);
        for (i, &look) in self.looks.iter().enumerate() {
            Board::paint_square(cx, p, g.square(i), look);
        }
        let drawn: &Drawn = tree.state();
        for &i in &drawn.fresh {
            cx.feedback(p, g.square(i as usize));
        }
        // Focus on the board, which isn't holding the arrows: Enter takes them again.
        if cx.shows_focus(tree.id) && !cx.holds_arrows(tree.id) {
            p.stroke_rounded(Rect::new(g.x, g.y, g.side, g.side), theme::RADIUS, theme::FOCUS, theme::MID);
        }
    }

    fn focusable(&self) -> bool {
        true
    }

    /// The arrows move the selection, round from one edge to the other; Back lets go, for the
    /// arrows to reach the pad.
    fn holds_arrows(&self) -> bool {
        true
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<Msg>, event: &Event) -> Status {
        if !for_me(cx) {
            return Status::Ignored;
        }
        match *event {
            Event::Touch(Touch { finger, at, phase: TouchPhase::Down }) => {
                let Some(i) = Geometry::of(tree.size).at(at) else { return Status::Ignored };
                cx.capture(finger);
                cx.publish(Msg::Select(i as u8));
                Status::Handled
            }
            Event::Touch(_) => Status::Handled,
            Event::Key(k) if k.state == KeyState::Pressed => {
                let at = self.looks.iter().position(|l| l.selected);
                match (at, k.key) {
                    (_, Key::Enter) => Status::Ignored,
                    (Some(i), key) => match step(i, key) {
                        Some(to) => {
                            cx.publish(Msg::Select(to as u8));
                            Status::Handled
                        }
                        None => Status::Ignored,
                    },
                    // Nothing selected yet: an arrow selects the middle.
                    (None, Key::Up | Key::Down | Key::Left | Key::Right) => {
                        cx.publish(Msg::Select(40));
                        Status::Handled
                    }
                    (None, _) => Status::Ignored,
                }
            }
            _ => Status::Ignored,
        }
    }
}

/// The square an arrow goes to from square `i`, round from one edge to the other.
fn step(i: usize, key: Key) -> Option<usize> {
    let (r, c) = (i / 9, i % 9);
    let (r, c) = match key {
        Key::Up => ((r + 8) % 9, c),
        Key::Down => ((r + 1) % 9, c),
        Key::Left => (r, (c + 8) % 9),
        Key::Right => (r, (c + 1) % 9),
        _ => return None,
    };
    Some(r * 9 + c)
}

/// The height of a key of the pad, which fills the space the board leaves.
const KEY: i32 = 116;
const STATUS: TextStyle = TextStyle::new(FontClass::Sans, theme::LARGE);

struct Sudoku;

#[derive(Default)]
struct State {
    game: Option<Game>,
    selected: Option<usize>,
    /// The pad puts in pencil marks.
    pencil: bool,
    /// Asking how hard the next puzzle is to be.
    asking: bool,
    /// The level of the puzzle being made.
    making: Option<Level>,
    /// Counts puzzles asked for, so that only the last one asked for is taken.
    asked: u64,
}

#[derive(Clone)]
enum Msg {
    Select(u8),
    Digit(u8),
    Erase,
    Pencil,
    Undo,
    Ask,
    Cancel,
    Make(Level),
    Made(u64, Result<Box<Game>, String>),
    Saved(Result<(), String>),
}

fn looks(s: &State) -> [Look; 81] {
    let Some(game) = &s.game else { return [Look::default(); 81] };
    let chosen = s.selected.map(|i| game.digit(i)).filter(|&d| d != 0);
    std::array::from_fn(|i| {
        let digit = game.digit(i);
        Look {
            digit,
            given: game.givens[i] != 0,
            marks: if digit == 0 { game.pencil[i] } else { 0 },
            selected: s.selected == Some(i),
            same: digit != 0 && chosen == Some(digit) && s.selected != Some(i),
        }
    })
}

fn status(s: &State) -> String {
    if let Some(level) = s.making {
        let article = if level == Level::Easy { "an" } else { "a" };
        return format!("Making {article} {} puzzle…", level.name().to_lowercase());
    }
    match s.game.as_ref().map(|g| (g.level, g.wrong())) {
        None => String::new(),
        Some((level, None)) => level.name().to_owned(),
        Some((_, Some(0))) => "The puzzle is solved.".to_owned(),
        Some((_, Some(1))) => "1 square is wrong.".to_owned(),
        Some((_, Some(n))) => format!("{n} squares are wrong."),
    }
}

impl Sudoku {
    fn handle(&self, s: &mut State, msg: Msg) -> Task<Msg> {
        let playing = s.making.is_none() && s.game.as_ref().is_some_and(|g| !g.solved());
        match msg {
            Msg::Select(i) => s.selected = Some(i as usize),
            Msg::Pencil => s.pencil = !s.pencil,
            Msg::Digit(_) | Msg::Erase | Msg::Undo if !playing => {}
            Msg::Digit(d) => {
                let (Some(game), Some(i)) = (s.game.as_mut(), s.selected) else { return Task::none() };
                let changed = if s.pencil { game.mark(i, d) } else { game.enter(i, d) };
                return self.changed(s, changed);
            }
            Msg::Erase => {
                let (Some(game), Some(i)) = (s.game.as_mut(), s.selected) else { return Task::none() };
                let changed = game.erase(i);
                return self.changed(s, changed);
            }
            Msg::Undo => {
                let Some(game) = s.game.as_mut() else { return Task::none() };
                let back = game.take_back();
                if back.is_some() {
                    s.selected = back;
                }
                return self.changed(s, back.is_some());
            }
            Msg::Ask => s.asking = true,
            Msg::Cancel => s.asking = false,
            Msg::Make(level) => {
                s.asking = false;
                s.asked += 1;
                s.making = Some(level);
                let asked = s.asked;
                return Task::future(async move {
                    let made = tokio::task::spawn_blocking(move || Game::made(level, &mut Rng::seeded())).await;
                    Msg::Made(asked, made.map(Box::new).map_err(|e| e.to_string()))
                });
            }
            Msg::Made(asked, _) if asked != s.asked => {}
            Msg::Made(_, made) => {
                s.making = None;
                match made {
                    Ok(game) => {
                        s.game = Some(*game);
                        s.selected = None;
                        s.pencil = false;
                        return self.changed(s, true);
                    }
                    Err(e) => log!("sudoku: making a puzzle: {e}"),
                }
            }
            Msg::Saved(Ok(())) => {}
            Msg::Saved(Err(e)) => log!("sudoku: saving the game: {e}"),
        }
        Task::none()
    }

    /// After a change to the game: saved, and left without a selection once solved.
    fn changed(&self, s: &mut State, changed: bool) -> Task<Msg> {
        let Some(game) = s.game.as_ref().filter(|_| changed) else { return Task::none() };
        if game.solved() {
            s.selected = None;
        }
        save(game)
    }
}

impl Component for Sudoku {
    type State = State;
    type Msg = Msg;
    type Out = Request;

    fn mount(&self, s: &mut State) -> Task<Msg> {
        match load(&saved_file()) {
            Ok(game) => s.game = game,
            Err(e) => log!("sudoku: reading the saved game: {e}"),
        }
        s.asking = s.game.is_none();
        Task::none()
    }

    fn update(&self, s: &mut State, msg: Msg) -> Update<Msg, Request> {
        Update::task(self.handle(s, msg))
    }

    fn view(&self, s: &State) -> Element<Msg> {
        let header = row([expand(text(status(s)).style(STATUS).lines(1)).into(), button("New game").on_press(Msg::Ask).into()]).spacing(theme::SPACE_M);
        let board = Element::new(Board { looks: looks(s) }).autofocus();
        let digit = |d: u8| button(d.to_string()).on_press(Msg::Digit(d)).tall(KEY).into();
        let can_undo = s.making.is_none() && s.game.as_ref().is_some_and(|g| !g.undo.is_empty() && !g.solved());
        let keys: Vec<Element<Msg>> = (1..=5)
            .map(digit)
            .chain([icon_button(Icon::Pencil).lit(s.pencil).on_press(Msg::Pencil).tall(KEY).into()])
            .chain((6..=9).map(digit))
            .chain([
                icon_button(Icon::Eraser).on_press(Msg::Erase).tall(KEY).into(),
                icon_button(Icon::Undo).on_press(Msg::Undo).enabled(can_undo).tall(KEY).into(),
            ])
            .collect();
        let pad = grid([Track::Fr(1); 6], keys).spacing(theme::SPACE_S);
        // The board takes the height the header and keypad leave, so on a panel shorter for its
        // width, as the Kindle basic 10th generation's, it's smaller rather than the keypad
        // running into the bottom margin.
        let content = column([header.into(), expand(board).into(), pad.into()]).spacing(theme::SPACE_M).padding(theme::SPACE_S);
        let asking = s.asking.then(|| {
            let mut ask = dialog(match &s.game {
                Some(game) if !game.solved() => "How hard should the new puzzle be? The puzzle in progress will be lost.",
                _ => "How hard should the new puzzle be?",
            })
            .title("New game");
            for level in Level::ALL {
                ask = ask.button(level.name(), Msg::Make(level));
            }
            if s.game.is_some() {
                ask = ask.button("Cancel", Msg::Cancel);
            }
            ask
        });
        page(s.game.as_ref().map_or(0, |g| g.id), modal(content, asking))
    }
}

pub fn root() -> Element<Request> {
    component(Sudoku)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use dwindle_ui::compositor::Kind;
    use dwindle_ui::runtime::Ui;

    use super::*;

    fn grid(text: &str) -> Grid {
        let digits: Vec<u8> = text.bytes().map(|b| if b == b'.' { 0 } else { b - b'0' }).collect();
        digits.try_into().unwrap()
    }

    fn rng(seed: u64) -> Rng {
        Rng(seed)
    }

    /// Project Euler's first grid: singles are enough.
    const EASY: &str = "003020600900305001001806400008102900700000008006708200002609500800203009005010300";
    const EASY_SOLVED: &str = "483921657967345821251876493548132976729564138136798245372689514814253769695417382";
    /// Arto Inkala's, said to be among the hardest.
    const HARDEST: &str = "800000000003600000070090200050007000000045700000100030001000068008500010090000400";
    const HARDEST_SOLVED: &str = "812753649943682175675491283154237896369845721287169534521974368438526917796318452";

    fn valid_solution(puzzle: &Grid, solution: &Grid) -> bool {
        let full = solution.iter().all(|&d| (1..=9).contains(&d));
        let fits = (0..81).all(|i| puzzle[i] == 0 || puzzle[i] == solution[i]);
        let units = UNITS.iter().all(|u| u.iter().fold(0, |m, &i| m | bit(solution[i as usize])) == ALL);
        full && fits && units
    }

    #[test]
    fn the_solver_solves_known_puzzles() {
        for (puzzle, solved) in [(EASY, EASY_SOLVED), (HARDEST, HARDEST_SOLVED)] {
            let (n, first) = solutions(&grid(puzzle), 2);
            assert_eq!(n, 1, "{puzzle}");
            assert_eq!(first, Some(grid(solved)));
            assert!(valid_solution(&grid(puzzle), &grid(solved)));
        }
    }

    #[test]
    fn the_solver_counts_more_than_one_solution_and_none() {
        assert_eq!(solutions(&[0; 81], 2).0, 2);
        let mut clash = grid(EASY);
        clash[0] = 3;
        assert_eq!(solutions(&clash, 2).0, 0);
        let mut stuck = grid(EASY_SOLVED);
        stuck[0] = 0;
        stuck[1] = 0;
        stuck[2] = 4;
        assert_eq!(solutions(&stuck, 2).0, 0);
    }

    #[test]
    fn known_puzzles_are_rated_by_what_they_need() {
        assert_eq!(rate(&grid(EASY)), Some(Level::Easy));
        assert_eq!(rate(&grid(HARDEST)), Some(Level::Hard));
        let mut clash = grid(EASY);
        clash[0] = 3;
        assert_eq!(rate(&clash), None);
    }

    #[test]
    fn pointing_rules_a_digit_out_of_the_rest_of_its_row() {
        let mut logic = Logic { grid: [0; 81], candidates: [ALL; 81] };
        // In the first box, 1 can only go in its top row.
        for i in [9, 10, 11, 18, 19, 20] {
            logic.candidates[i] &= !bit(1);
        }
        assert!(logic.locked());
        assert!((3..9).all(|i| logic.candidates[i] & bit(1) == 0));
        assert!((0..3).all(|i| logic.candidates[i] & bit(1) != 0));
        assert!(logic.candidates[27] & bit(1) != 0, "the rest of the column is left alone");
    }

    #[test]
    fn a_naked_pair_rules_its_digits_out_of_the_rest_of_the_unit() {
        let mut logic = Logic { grid: [0; 81], candidates: [ALL; 81] };
        logic.candidates[0] = bit(1) | bit(2);
        logic.candidates[1] = bit(1) | bit(2);
        assert!(logic.pairs());
        assert!((2..9).all(|i| logic.candidates[i] & (bit(1) | bit(2)) == 0));
        assert_eq!(logic.candidates[0], bit(1) | bit(2));
    }

    #[test]
    fn a_hidden_pair_takes_nothing_else() {
        let mut logic = Logic { grid: [0; 81], candidates: [ALL; 81] };
        // 1 and 2 can go only in the first two squares of the first row.
        for i in 2..9 {
            logic.candidates[i] &= !(bit(1) | bit(2));
        }
        assert!(logic.pairs());
        assert_eq!(logic.candidates[0], bit(1) | bit(2));
        assert_eq!(logic.candidates[1], bit(1) | bit(2));
    }

    /// Whether singles alone solve `puzzle`, and whether the techniques up to Medium do.
    fn solved_by(puzzle: &Grid) -> (bool, bool) {
        let mut logic = Logic::new(puzzle).unwrap();
        assert!(logic.singles());
        let singles = logic.solved();
        (singles, matches!(rate(puzzle), Some(Level::Easy | Level::Medium)))
    }

    #[test]
    fn made_puzzles_have_one_solution_and_need_what_their_level_says() {
        for level in Level::ALL {
            let mut times = Vec::new();
            let mut clues = Vec::new();
            for seed in 1..=12 {
                let started = Instant::now();
                let game = Game::made(level, &mut rng(seed * 7919));
                times.push(started.elapsed());
                assert_eq!(game.level, level, "seed {seed}");
                let (n, first) = solutions(&game.givens, 2);
                assert_eq!(n, 1, "{level:?}, seed {seed}");
                assert_eq!(first, Some(game.solution));
                let count = game.givens.iter().filter(|&&d| d != 0).count();
                assert!(count >= level.fewest_clues(), "{level:?} has {count} clues");
                clues.push(count);
                match (level, solved_by(&game.givens)) {
                    (Level::Easy, (singles, _)) => assert!(singles, "an easy puzzle singles solve"),
                    (Level::Medium, (singles, medium)) => assert!(!singles && medium, "a medium puzzle needs more than singles, and no more than pairs"),
                    (Level::Hard, (_, medium)) => assert!(!medium, "a hard puzzle needs more than pairs"),
                }
            }
            let total: Duration = times.iter().sum();
            println!(
                "{level:?}: mean {:?}, slowest {:?}, clues {}..={}",
                total / times.len() as u32,
                times.iter().max().unwrap(),
                clues.iter().min().unwrap(),
                clues.iter().max().unwrap()
            );
        }
    }

    fn game() -> Game {
        let givens = grid(EASY);
        Game::new(1, Level::Easy, givens, grid(EASY_SOLVED))
    }

    #[test]
    fn entries_marks_erasing_and_undo() {
        let mut g = game();
        assert!(!g.enter(2, 1), "a given stays");
        assert!(g.mark(1, 8));
        assert!(g.mark(1, 4));
        assert!(g.mark(9 + 1, 4));
        assert_eq!(g.pencil[1], bit(8) | bit(4));
        assert!(g.enter(0, 4));
        assert_eq!(g.pencil[1], bit(8), "4 is taken out of the marks around it");
        assert_eq!(g.pencil[10], 0);
        assert!(!g.mark(0, 5), "no marks over an entry");
        assert_eq!(g.take_back(), Some(0));
        assert_eq!((g.entries[0], g.pencil[1], g.pencil[10]), (0, bit(8) | bit(4), bit(4)));
        assert!(g.erase(1));
        assert_eq!(g.pencil[1], 0);
        assert!(!g.erase(1));
        g.take_back();
        assert_eq!(g.pencil[1], bit(8) | bit(4));
    }

    #[test]
    fn the_arrows_go_round_from_one_edge_to_the_other() {
        assert_eq!(step(0, Key::Left), Some(8));
        assert_eq!(step(0, Key::Up), Some(72));
        assert_eq!(step(80, Key::Right), Some(72));
        assert_eq!(step(80, Key::Down), Some(8));
        assert_eq!(step(40, Key::Down), Some(49));
    }

    #[test]
    fn a_full_board_says_whether_it_is_right() {
        let mut g = game();
        let empty: Vec<usize> = (0..81).filter(|&i| g.givens[i] == 0).collect();
        for &i in &empty {
            assert_eq!(g.wrong(), None);
            g.enter(i, g.solution[i]);
        }
        assert!(g.solved());
        let (a, b) = (empty[0], empty[1]);
        g.entries[a] = g.solution[b];
        g.entries[b] = g.solution[a];
        assert_eq!(g.wrong(), Some(2));
    }

    #[test]
    fn a_game_saves_and_loads_as_it_was() {
        let mut g = Game::made(Level::Medium, &mut rng(5));
        let i = (0..81).find(|&i| g.givens[i] == 0).unwrap();
        let j = (0..81).rfind(|&i| g.givens[i] == 0).unwrap();
        g.enter(i, 3);
        g.mark(j, 7);
        g.mark(j, 2);
        let dir = std::env::temp_dir().join(format!("sudoku-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sudoku.json");
        write(&path, u64::MAX, &serde_json::to_string(&g).unwrap()).unwrap();
        assert_eq!(load(&path).unwrap(), Some(g.clone()));

        std::fs::write(&path, "{\"id\":1}").unwrap();
        assert!(load(&path).is_err());
        let mut bad = g.clone();
        bad.givens[i] = 1 + bad.solution[i] % 9;
        std::fs::write(&path, serde_json::to_string(&bad).unwrap()).unwrap();
        assert!(load(&path).is_err(), "givens that don't fit the solution");
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(load(&path).unwrap(), None);
    }

    fn tap(ui: &mut Ui<Request>, at: Point, now: &mut Duration) -> Vec<(Rect, Kind)> {
        let mut damage = Vec::new();
        for phase in [TouchPhase::Down, TouchPhase::Up] {
            *now += Duration::from_millis(100);
            ui.touch(Touch { finger: 1, at, phase }, *now);
            damage.extend(ui.render());
        }
        damage
    }

    fn centre(r: Rect) -> Point {
        Point::new(r.x + r.w / 2, r.y + r.h / 2)
    }

    #[test]
    fn selecting_and_entering_update_only_their_squares_and_fast() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _inside = runtime.enter();
        let dir = std::env::temp_dir().join(format!("sudoku-ui-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // SAFETY: no other test of this module reads the environment.
        unsafe { std::env::set_var("DWINDLE_DATA", &dir) };
        let g = game();
        std::fs::write(dir.join("sudoku.json"), serde_json::to_string(&g).unwrap()).unwrap();

        let mut ui = Ui::new(root(), 1072, 1448);
        ui.render();
        // The board's place on the screen: under the header, a padding in.
        let board_at = Point::new(theme::SPACE_S, theme::SPACE_S + theme::TOUCH + theme::SPACE_M);
        let geometry = Geometry::of(Size::new(1072 - 2 * theme::SPACE_S, 1072 - 2 * theme::SPACE_S));
        let square = |i: usize| geometry.square(i).offset(board_at.x, board_at.y);
        let mut now = Duration::ZERO;

        let damage = tap(&mut ui, centre(square(0)), &mut now);
        assert!(!damage.is_empty());
        assert!(damage.iter().all(|&(r, kind)| kind == Kind::Feedback && square(0).inset(-16).covers(&r)), "{damage:?}");

        // A given 3: the other 3s are ringed.
        let damage = tap(&mut ui, centre(square(2)), &mut now);
        assert!(damage.iter().all(|&(_, kind)| kind == Kind::Feedback), "{damage:?}");
        let threes: Vec<usize> = (0..81).filter(|&i| g.givens[i] == 3).collect();
        for &i in &threes {
            assert!(damage.iter().any(|(r, _)| r.intersects(&square(i))), "square {i}");
        }

        // The pad's keys: 1 to 5 and Pencil, then 6 to 9, Erase and Undo.
        let pad_y = board_at.y + 1040 + theme::SPACE_M;
        let key_w = (1040 - 5 * theme::SPACE_S) / 6;
        let key = |k: i32| Point::new(theme::SPACE_S + k % 6 * (key_w + theme::SPACE_S) + key_w / 2, pad_y + k / 6 * (KEY + theme::SPACE_S) + KEY / 2);
        let in_square = |damage: &[(Rect, Kind)], i: usize| {
            let there: Vec<Kind> = damage.iter().filter(|(r, _)| r.intersects(&square(i))).map(|&(_, kind)| kind).collect();
            !there.is_empty() && there.iter().all(|&kind| kind == Kind::Feedback)
        };

        tap(&mut ui, centre(square(0)), &mut now);
        let damage = tap(&mut ui, key(3), &mut now);
        assert!(in_square(&damage, 0), "the 4 shows, fast: {damage:?}");

        tap(&mut ui, centre(square(1)), &mut now);
        tap(&mut ui, key(5), &mut now);
        let damage = tap(&mut ui, key(0), &mut now);
        assert!(in_square(&damage, 1), "the pencil mark shows, fast: {damage:?}");
        for k in [4, 9, 8] {
            tap(&mut ui, key(k), &mut now);
        }
        tap(&mut ui, centre(square(10)), &mut now);
        for k in [1, 2, 3, 4, 6, 7, 8, 9] {
            tap(&mut ui, key(k), &mut now);
        }
        let damage = tap(&mut ui, key(11), &mut now);
        assert!(in_square(&damage, 10), "undo takes the 9 out of the marks: {damage:?}");
        std::fs::remove_dir_all(&dir).ok();
    }
}

//! The Dwindle as an opponent: an alpha-beta search a few moves deep, looking on through
//! captures until the position is quiet, over an evaluation of material and where the pieces
//! stand. How deep it looks, and for how long, is the difficulty; the easiest also picks at
//! random among moves nearly as good as its best.

use std::time::{Duration, Instant};

use super::rules::{Color, Kind, Move, Position, Square, file, rank};

/// How hard the Dwindle plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Easy,
    Medium,
    Hard,
}

impl Level {
    /// How many moves ahead it looks at most, and for how long.
    fn reach(self) -> (u32, Duration) {
        match self {
            Level::Easy => (2, Duration::from_millis(800)),
            Level::Medium => (3, Duration::from_secs(2)),
            Level::Hard => (6, Duration::from_secs(5)),
        }
    }
}

const MATE: i32 = 100_000;
const INFINITY: i32 = 1_000_000;
/// How much worse than its best a move the easiest level may still pick is.
const EASY_SLACK: i32 = 80;

fn value(kind: Kind) -> i32 {
    match kind {
        Kind::Pawn => 100,
        Kind::Knight => 320,
        Kind::Bishop => 330,
        Kind::Rook => 500,
        Kind::Queen => 900,
        Kind::King => 0,
    }
}

/// How far `s` is from the middle of the board: 1 in the middle four squares, 7 in a corner.
fn from_middle(s: Square) -> i32 {
    let (f, r) = (file(s) as i32, rank(s) as i32);
    (2 * f - 7).abs().max((2 * r - 7).abs())
}

/// The position's worth to the side to move, in hundredths of a pawn.
pub fn evaluate(p: &Position) -> i32 {
    // Past the opening and middle game when little but pawns is left.
    let heavy: i32 = p.board.iter().flatten().filter(|q| !matches!(q.kind, Kind::Pawn | Kind::King)).map(|q| value(q.kind)).sum();
    let endgame = heavy <= 1300;
    let mut white = 0;
    for (s, piece) in p.board.iter().enumerate() {
        let Some(piece) = piece else { continue };
        let s = s as Square;
        // Ranks counted from the piece's own side.
        let ahead = if piece.color == Color::White { rank(s) } else { 7 - rank(s) } as i32;
        let middle = 7 - from_middle(s);
        let place = match piece.kind {
            Kind::Pawn => {
                let centre = if (2..=5).contains(&file(s)) && ahead >= 2 { 8 } else { 0 };
                ahead * if endgame { 14 } else { 6 } + centre
            }
            Kind::Knight => middle * 5 - 15,
            Kind::Bishop => middle * 3 - 5,
            Kind::Rook => if ahead == 6 { 20 } else { 0 },
            Kind::Queen => middle,
            Kind::King if endgame => middle * 6,
            Kind::King => {
                let sheltered = if matches!(file(s), 0..=2 | 6..=7) { 15 } else { -10 };
                sheltered - ahead * 15
            }
        };
        let worth = value(piece.kind) + place;
        white += if piece.color == Color::White { worth } else { -worth };
    }
    if p.turn == Color::White { white } else { -white }
}

/// Captures first, the most valuable piece taken by the least valuable one first, then
/// promotions.
fn order(p: &Position, moves: &mut [Move], first: Option<Move>) {
    let rank_of = |m: &Move| -> i32 {
        if Some(*m) == first {
            return -INFINITY;
        }
        let taker = p.at(m.from).map_or(0, |q| value(q.kind));
        let taken = p.at(m.to).map_or(if p.captures(*m) { 100 } else { 0 }, |q| value(q.kind));
        let promotion = m.promotion.map_or(0, value);
        -(taken * 10 - taker / 10 + promotion)
    };
    moves.sort_by_cached_key(rank_of);
}

struct Search {
    deadline: Instant,
    nodes: u64,
    stopped: bool,
    /// The repetition keys of the game so far and of the line being looked at.
    seen: Vec<u64>,
}

impl Search {
    fn out_of_time(&mut self) -> bool {
        self.nodes += 1;
        if self.nodes % 1024 == 0 && Instant::now() >= self.deadline {
            self.stopped = true;
        }
        self.stopped
    }

    fn negamax(&mut self, p: &Position, depth: u32, mut alpha: i32, beta: i32, ply: i32) -> i32 {
        if self.out_of_time() {
            return 0;
        }
        // Back in a position already seen is as good as a draw.
        if ply > 0 && self.seen[..self.seen.len() - 1].contains(&p.key()) {
            return 0;
        }
        if p.halfmoves >= 100 {
            return 0;
        }
        if depth == 0 {
            return self.quiesce(p, alpha, beta);
        }
        let mut moves = Vec::with_capacity(48);
        p.pseudo_moves(&mut moves);
        order(p, &mut moves, None);
        let mut legal = false;
        let mut best = -INFINITY;
        for m in moves {
            let next = p.play(m);
            if next.in_check(p.turn) {
                continue;
            }
            legal = true;
            self.seen.push(next.key());
            let score = -self.negamax(&next, depth - 1, -beta, -alpha, ply + 1);
            self.seen.pop();
            best = best.max(score);
            alpha = alpha.max(score);
            if alpha >= beta {
                break;
            }
        }
        if !legal {
            return if p.in_check(p.turn) { -MATE + ply } else { 0 };
        }
        best
    }

    /// Captures only, until there are none worth making: a position in the middle of an
    /// exchange isn't judged as it stands.
    fn quiesce(&mut self, p: &Position, mut alpha: i32, beta: i32) -> i32 {
        if self.out_of_time() {
            return 0;
        }
        let standing = evaluate(p);
        if standing >= beta {
            return standing;
        }
        alpha = alpha.max(standing);
        let mut moves = Vec::with_capacity(16);
        p.pseudo_moves(&mut moves);
        moves.retain(|&m| p.captures(m) || m.promotion == Some(Kind::Queen));
        order(p, &mut moves, None);
        for m in moves {
            let next = p.play(m);
            if next.in_check(p.turn) {
                continue;
            }
            let score = -self.quiesce(&next, -beta, -alpha);
            if score >= beta {
                return score;
            }
            alpha = alpha.max(score);
        }
        alpha
    }
}

/// The Dwindle's move in `p`, the last of the positions whose keys are `seen`. `seed` is what
/// the easiest level picks at random with.
pub fn best_move(p: &Position, seen: &[u64], level: Level, seed: u64) -> Option<Move> {
    let roots = p.legal_moves();
    if roots.len() <= 1 {
        return roots.first().copied();
    }
    let (most, time) = level.reach();
    let mut search = Search { deadline: Instant::now() + time, nodes: 0, stopped: false, seen: seen.to_vec() };
    let mut best = roots[0];
    let mut scored: Vec<(Move, i32)> = Vec::new();
    for depth in 1..=most {
        let mut moves = roots.clone();
        order(p, &mut moves, Some(best));
        let mut this = Vec::with_capacity(moves.len());
        let mut alpha = -INFINITY;
        for m in moves {
            let next = p.play(m);
            search.seen.push(next.key());
            // The easiest level wants every move's worth, to pick among the good ones.
            let window = if level == Level::Easy { -INFINITY } else { alpha };
            let score = -search.negamax(&next, depth - 1, -INFINITY, -window, 1);
            search.seen.pop();
            if search.stopped {
                break;
            }
            alpha = alpha.max(score);
            this.push((m, score));
        }
        if search.stopped && this.is_empty() {
            break;
        }
        // A depth cut short still has its best move first among those it looked at, as the
        // last depth's best was looked at first.
        this.sort_by_key(|&(_, score)| -score);
        best = this[0].0;
        scored = this;
        if search.stopped || scored[0].1.abs() >= MATE - 100 {
            break;
        }
    }
    if level == Level::Easy && !scored.is_empty() {
        let top = scored[0].1;
        let near: Vec<Move> = scored.iter().filter(|&&(_, s)| s >= top - EASY_SLACK).map(|&(m, _)| m).collect();
        let mut x = seed | 1;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        return Some(near[(x % near.len() as u64) as usize]);
    }
    Some(best)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn moves(fen: &str, level: Level) -> Move {
        let p = Position::from_fen(fen).unwrap();
        best_move(&p, &[p.key()], level, 7).unwrap()
    }

    #[test]
    fn it_mates_when_it_can() {
        // Black mates at once with the queen on h4.
        let fen = "rnbqkbnr/pppp1ppp/8/4p3/6P1/5P2/PPPPP2P/RNBQKBNR b KQkq - 0 2";
        for level in [Level::Medium, Level::Hard] {
            assert_eq!(moves(fen, level).uci(), "d8h4", "{level:?}");
        }
        // White mates in two: rook to the back rank, then again.
        let fen = "6k1/5ppp/8/8/8/8/5PPP/RR4K1 w - - 0 1";
        let m = moves(fen, Level::Hard);
        assert!(["b1b8", "a1a8"].contains(&m.uci().as_str()), "{}", m.uci());
    }

    #[test]
    fn it_takes_a_piece_left_hanging_and_keeps_its_own() {
        // A black queen on d5 that the knight on c3 takes for nothing.
        let fen = "4k3/8/8/3q4/8/2N5/8/4K3 w - - 0 1";
        assert_eq!(moves(fen, Level::Medium).uci(), "c3d5");
        // White's queen is attacked by a pawn: it doesn't stay.
        let fen = "4k3/8/8/2p5/3Q4/8/8/4K3 w - - 0 1";
        let m = moves(fen, Level::Medium);
        assert_eq!(m.from, 27, "{}", m.uci());
        let p = Position::from_fen(fen).unwrap().play(m);
        assert!(!p.attacked(m.to, Color::Black) || m.to == 34, "{}", m.uci());
    }

    #[test]
    fn every_level_plays_a_legal_move_from_the_start() {
        let p = Position::start();
        for level in [Level::Easy, Level::Medium, Level::Hard] {
            let m = best_move(&p, &[p.key()], level, 3).unwrap();
            assert!(p.is_legal(m), "{level:?}: {}", m.uci());
        }
    }

    #[test]
    fn with_no_moves_it_has_none() {
        let mate = Position::from_fen("rnb1kbnr/pppp1ppp/8/4p3/6Pq/5P2/PPPPP2P/RNBQKBNR w KQkq - 1 3").unwrap();
        assert_eq!(best_move(&mate, &[mate.key()], Level::Hard, 1), None);
    }
}

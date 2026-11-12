//! The rules of chess: positions, the moves that are legal in them, and how a game ends.
//! Moves are written in UCI's notation (`e2e4`, `e7e8q`) for saving and sending.
//!
//! A position is small, so a move makes a new one rather than changing it in place.

/// Which side.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Color {
    White,
    Black,
}

impl Color {
    pub fn other(self) -> Color {
        match self {
            Color::White => Color::Black,
            Color::Black => Color::White,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Pawn,
    Knight,
    Bishop,
    Rook,
    Queen,
    King,
}

impl Kind {
    /// The letter SAN and FEN write for it, as White's.
    fn letter(self) -> char {
        match self {
            Kind::Pawn => 'P',
            Kind::Knight => 'N',
            Kind::Bishop => 'B',
            Kind::Rook => 'R',
            Kind::Queen => 'Q',
            Kind::King => 'K',
        }
    }

    fn from_letter(c: char) -> Option<Kind> {
        Some(match c.to_ascii_uppercase() {
            'P' => Kind::Pawn,
            'N' => Kind::Knight,
            'B' => Kind::Bishop,
            'R' => Kind::Rook,
            'Q' => Kind::Queen,
            'K' => Kind::King,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Piece {
    pub color: Color,
    pub kind: Kind,
}

/// A square, 0 to 63: a1 is 0, b1 is 1, and h8 is 63.
pub type Square = u8;

pub fn file(s: Square) -> u8 {
    s % 8
}

pub fn rank(s: Square) -> u8 {
    s / 8
}

/// `e4`, say.
pub fn square_name(s: Square) -> String {
    format!("{}{}", (b'a' + file(s)) as char, rank(s) + 1)
}

fn parse_square(name: &str) -> Option<Square> {
    let b = name.as_bytes();
    if b.len() != 2 || !(b'a'..=b'h').contains(&b[0]) || !(b'1'..=b'8').contains(&b[1]) {
        return None;
    }
    Some((b[1] - b'1') * 8 + (b[0] - b'a'))
}

/// The square `df` files and `dr` ranks from `s`, if that's on the board.
fn offset(s: Square, df: i8, dr: i8) -> Option<Square> {
    let (f, r) = (file(s) as i8 + df, rank(s) as i8 + dr);
    ((0..8).contains(&f) && (0..8).contains(&r)).then(|| (r * 8 + f) as Square)
}

const KNIGHT: [(i8, i8); 8] = [(1, 2), (2, 1), (2, -1), (1, -2), (-1, -2), (-2, -1), (-2, 1), (-1, 2)];
const KING: [(i8, i8); 8] = [(1, 0), (1, 1), (0, 1), (-1, 1), (-1, 0), (-1, -1), (0, -1), (1, -1)];
const DIAGONALS: [(i8, i8); 4] = [(1, 1), (1, -1), (-1, 1), (-1, -1)];
const LINES: [(i8, i8); 4] = [(1, 0), (-1, 0), (0, 1), (0, -1)];

/// Castling rights, as bits.
const WHITE_SHORT: u8 = 1;
const WHITE_LONG: u8 = 2;
const BLACK_SHORT: u8 = 4;
const BLACK_LONG: u8 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Move {
    pub from: Square,
    pub to: Square,
    pub promotion: Option<Kind>,
}

impl Move {
    /// In UCI's notation: `e2e4`, `e7e8q`.
    pub fn uci(&self) -> String {
        let mut s = format!("{}{}", square_name(self.from), square_name(self.to));
        if let Some(kind) = self.promotion {
            s.push(kind.letter().to_ascii_lowercase());
        }
        s
    }

    pub fn from_uci(s: &str) -> Option<Move> {
        if !(4..=5).contains(&s.len()) || !s.is_ascii() {
            return None;
        }
        let promotion = match s.chars().nth(4) {
            None => None,
            Some(c) => Some(Kind::from_letter(c).filter(|k| !matches!(k, Kind::Pawn | Kind::King))?),
        };
        Some(Move { from: parse_square(&s[0..2])?, to: parse_square(&s[2..4])?, promotion })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Position {
    pub board: [Option<Piece>; 64],
    pub turn: Color,
    castling: u8,
    /// Where a pawn that just moved two squares could be taken en passant.
    en_passant: Option<Square>,
    /// Moves by either side since a pawn moved or a piece was taken.
    pub halfmoves: u32,
    pub fullmoves: u32,
}

pub const START: &str = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1";

impl Position {
    pub fn start() -> Position {
        Position::from_fen(START).expect("the start is a position")
    }

    pub fn from_fen(fen: &str) -> Option<Position> {
        let mut parts = fen.split_whitespace();
        let mut board = [None; 64];
        let ranks: Vec<&str> = parts.next()?.split('/').collect();
        if ranks.len() != 8 {
            return None;
        }
        for (i, row) in ranks.iter().enumerate() {
            let r = 7 - i as u8;
            let mut f = 0u8;
            for c in row.chars() {
                if let Some(n) = c.to_digit(10) {
                    f += n as u8;
                } else {
                    let color = if c.is_ascii_uppercase() { Color::White } else { Color::Black };
                    if f > 7 {
                        return None;
                    }
                    board[(r * 8 + f) as usize] = Some(Piece { color, kind: Kind::from_letter(c)? });
                    f += 1;
                }
            }
            if f != 8 {
                return None;
            }
        }
        let turn = match parts.next()? {
            "w" => Color::White,
            "b" => Color::Black,
            _ => return None,
        };
        let mut castling = 0;
        for c in parts.next()?.chars() {
            castling |= match c {
                'K' => WHITE_SHORT,
                'Q' => WHITE_LONG,
                'k' => BLACK_SHORT,
                'q' => BLACK_LONG,
                '-' => 0,
                _ => return None,
            };
        }
        let en_passant = match parts.next()? {
            "-" => None,
            s => Some(parse_square(s)?),
        };
        let halfmoves = parts.next().map_or(Some(0), |s| s.parse().ok())?;
        let fullmoves = parts.next().map_or(Some(1), |s| s.parse().ok())?;
        Some(Position { board, turn, castling, en_passant, halfmoves, fullmoves })
    }

    pub fn at(&self, s: Square) -> Option<Piece> {
        self.board[s as usize]
    }

    /// Where `color`'s king is.
    pub fn king(&self, color: Color) -> Option<Square> {
        (0..64).find(|&s| self.board[s as usize] == Some(Piece { color, kind: Kind::King }))
    }

    /// Whether `by` attacks `s`.
    pub fn attacked(&self, s: Square, by: Color) -> bool {
        let is = |at: Option<Square>, kinds: &[Kind]| at.and_then(|a| self.at(a)).is_some_and(|p| p.color == by && kinds.contains(&p.kind));
        let behind = if by == Color::White { -1 } else { 1 };
        if is(offset(s, -1, behind), &[Kind::Pawn]) || is(offset(s, 1, behind), &[Kind::Pawn]) {
            return true;
        }
        if KNIGHT.iter().any(|&(df, dr)| is(offset(s, df, dr), &[Kind::Knight])) || KING.iter().any(|&(df, dr)| is(offset(s, df, dr), &[Kind::King])) {
            return true;
        }
        let slides = |dirs: &[(i8, i8)], kinds: &[Kind]| {
            dirs.iter().any(|&(df, dr)| {
                let mut at = s;
                while let Some(next) = offset(at, df, dr) {
                    match self.at(next) {
                        None => at = next,
                        Some(p) => return p.color == by && kinds.contains(&p.kind),
                    }
                }
                false
            })
        };
        slides(&DIAGONALS, &[Kind::Bishop, Kind::Queen]) || slides(&LINES, &[Kind::Rook, Kind::Queen])
    }

    pub fn in_check(&self, color: Color) -> bool {
        self.king(color).is_some_and(|k| self.attacked(k, color.other()))
    }

    /// The moves the side to move could make if leaving its king attacked were allowed.
    pub fn pseudo_moves(&self, out: &mut Vec<Move>) {
        let us = self.turn;
        for from in 0..64u8 {
            let Some(piece) = self.at(from) else { continue };
            if piece.color != us {
                continue;
            }
            let to = |to: Square| Move { from, to, promotion: None };
            match piece.kind {
                Kind::Pawn => self.pawn_moves(from, out),
                Kind::Knight | Kind::King => {
                    let steps = if piece.kind == Kind::Knight { &KNIGHT } else { &KING };
                    for &(df, dr) in steps {
                        if let Some(s) = offset(from, df, dr)
                            && self.at(s).is_none_or(|p| p.color != us)
                        {
                            out.push(to(s));
                        }
                    }
                }
                Kind::Bishop | Kind::Rook | Kind::Queen => {
                    let dirs: &[(i8, i8)] = match piece.kind {
                        Kind::Bishop => &DIAGONALS,
                        Kind::Rook => &LINES,
                        _ => &KING,
                    };
                    for &(df, dr) in dirs {
                        let mut at = from;
                        while let Some(s) = offset(at, df, dr) {
                            match self.at(s) {
                                None => out.push(to(s)),
                                Some(p) => {
                                    if p.color != us {
                                        out.push(to(s));
                                    }
                                    break;
                                }
                            }
                            at = s;
                        }
                    }
                }
            }
        }
        self.castling_moves(out);
    }

    fn pawn_moves(&self, from: Square, out: &mut Vec<Move>) {
        let us = self.turn;
        let (forward, home, last) = if us == Color::White { (1, 1, 7) } else { (-1, 6, 0) };
        let mut push = |to: Square| {
            if rank(to) == last {
                for kind in [Kind::Queen, Kind::Knight, Kind::Rook, Kind::Bishop] {
                    out.push(Move { from, to, promotion: Some(kind) });
                }
            } else {
                out.push(Move { from, to, promotion: None });
            }
        };
        if let Some(one) = offset(from, 0, forward)
            && self.at(one).is_none()
        {
            push(one);
            if rank(from) == home
                && let Some(two) = offset(one, 0, forward)
                && self.at(two).is_none()
            {
                push(two);
            }
        }
        for df in [-1, 1] {
            if let Some(to) = offset(from, df, forward)
                && (self.at(to).is_some_and(|p| p.color != us) || self.en_passant == Some(to))
            {
                push(to);
            }
        }
    }

    fn castling_moves(&self, out: &mut Vec<Move>) {
        let us = self.turn;
        let (king, short, long) = if us == Color::White { (4, WHITE_SHORT, WHITE_LONG) } else { (60, BLACK_SHORT, BLACK_LONG) };
        if self.at(king) != Some(Piece { color: us, kind: Kind::King }) || self.attacked(king, us.other()) {
            return;
        }
        let rook = |s: Square| self.at(s) == Some(Piece { color: us, kind: Kind::Rook });
        let empty = |squares: &[Square]| squares.iter().all(|&s| self.at(s).is_none());
        let safe = |squares: &[Square]| squares.iter().all(|&s| !self.attacked(s, us.other()));
        if self.castling & short != 0 && rook(king + 3) && empty(&[king + 1, king + 2]) && safe(&[king + 1, king + 2]) {
            out.push(Move { from: king, to: king + 2, promotion: None });
        }
        if self.castling & long != 0 && rook(king - 4) && empty(&[king - 1, king - 2, king - 3]) && safe(&[king - 1, king - 2]) {
            out.push(Move { from: king, to: king - 2, promotion: None });
        }
    }

    /// The position after `m`, which is taken to be one of [`Position::pseudo_moves`].
    pub fn play(&self, m: Move) -> Position {
        let mut next = self.clone();
        let Some(piece) = next.board[m.from as usize].take() else { return next };
        let taken = next.board[m.to as usize];
        let mut capture = taken.is_some();
        if piece.kind == Kind::Pawn && Some(m.to) == self.en_passant && taken.is_none() && file(m.from) != file(m.to) {
            // The pawn taken is beside the one taking it, not where it goes.
            let beside = rank(m.from) * 8 + file(m.to);
            next.board[beside as usize] = None;
            capture = true;
        }
        next.board[m.to as usize] = Some(Piece { color: piece.color, kind: m.promotion.unwrap_or(piece.kind) });
        if piece.kind == Kind::King && m.to.abs_diff(m.from) == 2 {
            let (rook_from, rook_to) = if m.to > m.from { (m.from + 3, m.from + 1) } else { (m.from - 4, m.from - 1) };
            next.board[rook_to as usize] = next.board[rook_from as usize].take();
        }
        for s in [m.from, m.to] {
            next.castling &= !match s {
                0 => WHITE_LONG,
                7 => WHITE_SHORT,
                4 => WHITE_SHORT | WHITE_LONG,
                56 => BLACK_LONG,
                63 => BLACK_SHORT,
                60 => BLACK_SHORT | BLACK_LONG,
                _ => 0,
            };
        }
        next.en_passant = (piece.kind == Kind::Pawn && m.to.abs_diff(m.from) == 16).then(|| (m.from + m.to) / 2);
        next.halfmoves = if piece.kind == Kind::Pawn || capture { 0 } else { self.halfmoves + 1 };
        if self.turn == Color::Black {
            next.fullmoves += 1;
        }
        next.turn = self.turn.other();
        next
    }

    /// Every legal move.
    pub fn legal_moves(&self) -> Vec<Move> {
        let mut moves = Vec::with_capacity(48);
        self.pseudo_moves(&mut moves);
        moves.retain(|&m| !self.play(m).in_check(self.turn));
        moves
    }

    pub fn is_legal(&self, m: Move) -> bool {
        self.legal_moves().contains(&m)
    }

    /// Whether `m` takes a piece.
    pub fn captures(&self, m: Move) -> bool {
        self.at(m.to).is_some() || (self.at(m.from).is_some_and(|p| p.kind == Kind::Pawn) && file(m.from) != file(m.to))
    }

    /// The position's key for repetition: the pieces, whose move it is, castling rights, and where
    /// en passant is possible, if a pawn is there to take.
    pub fn key(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mut mix = |b: u8| {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        };
        for p in &self.board {
            mix(match p {
                None => 0,
                Some(p) => 1 + p.kind as u8 + if p.color == Color::White { 0 } else { 8 },
            });
        }
        mix(self.turn as u8);
        mix(self.castling);
        let takes = self.en_passant.filter(|&s| {
            let behind = if self.turn == Color::White { -1 } else { 1 };
            [-1, 1].iter().any(|&df| offset(s, df, behind).and_then(|a| self.at(a)) == Some(Piece { color: self.turn, kind: Kind::Pawn }))
        });
        mix(takes.map_or(255, |s| s));
        h
    }

    /// Whether neither side has enough left to mate with: kings alone, a king and one knight or
    /// bishop against a king, or bishops all on squares of one colour.
    pub fn too_little_to_mate(&self) -> bool {
        let mut minors = Vec::new();
        for (s, p) in self.board.iter().enumerate() {
            match p.map(|p| p.kind) {
                None | Some(Kind::King) => {}
                Some(Kind::Knight) | Some(Kind::Bishop) => minors.push((s as Square, p.unwrap().kind)),
                _ => return false,
            }
        }
        match minors.as_slice() {
            [] | [_] => true,
            bishops if bishops.iter().all(|(_, k)| *k == Kind::Bishop) => {
                let shade = |s: Square| (file(s) + rank(s)) % 2;
                bishops.iter().all(|(s, _)| shade(*s) == shade(bishops[0].0))
            }
            _ => false,
        }
    }
}

/// How a game ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Checkmate { winner: Color },
    Stalemate,
    /// The same position for the third time.
    Repetition,
    /// Fifty moves each without a pawn moving or a piece taken.
    FiftyMoves,
    TooLittleToMate,
    Resigned { winner: Color },
    DrawAgreed,
}

/// A game from the start: the moves made, and the positions they made.
#[derive(Clone, Debug)]
pub struct Game {
    moves: Vec<Move>,
    positions: Vec<Position>,
    /// An ending that isn't on the board: a resignation or a draw agreed.
    agreed: Option<Outcome>,
}

impl Default for Game {
    fn default() -> Game {
        Game::new()
    }
}

impl Game {
    pub fn new() -> Game {
        Game { moves: Vec::new(), positions: vec![Position::start()], agreed: None }
    }

    /// The game these moves in UCI's notation make, from the start, as far as they're legal.
    pub fn from_uci<'a>(moves: impl IntoIterator<Item = &'a str>) -> Game {
        let mut game = Game::new();
        for m in moves {
            match Move::from_uci(m) {
                Some(m) if game.play(m).is_ok() => {}
                _ => break,
            }
        }
        game
    }

    pub fn position(&self) -> &Position {
        self.positions.last().expect("there's always the start")
    }

    pub fn moves(&self) -> &[Move] {
        &self.moves
    }

    /// The repetition keys of every position so far, the engine's to avoid or seek.
    pub fn keys(&self) -> Vec<u64> {
        self.positions.iter().map(Position::key).collect()
    }

    /// Plays `m` if it's legal and the game isn't over.
    pub fn play(&mut self, m: Move) -> Result<(), ()> {
        if self.outcome().is_some() || !self.position().is_legal(m) {
            return Err(());
        }
        let next = self.position().play(m);
        self.moves.push(m);
        self.positions.push(next);
        Ok(())
    }

    /// Takes the last move back, and any ending agreed.
    pub fn undo(&mut self) -> Option<Move> {
        self.agreed = None;
        let m = self.moves.pop()?;
        self.positions.pop();
        Some(m)
    }

    pub fn end(&mut self, outcome: Outcome) {
        self.agreed = Some(outcome);
    }

    pub fn outcome(&self) -> Option<Outcome> {
        if self.agreed.is_some() {
            return self.agreed;
        }
        let p = self.position();
        if p.legal_moves().is_empty() {
            return Some(if p.in_check(p.turn) { Outcome::Checkmate { winner: p.turn.other() } } else { Outcome::Stalemate });
        }
        if p.halfmoves >= 100 {
            return Some(Outcome::FiftyMoves);
        }
        let key = p.key();
        if self.positions.iter().filter(|q| q.key() == key).count() >= 3 {
            return Some(Outcome::Repetition);
        }
        p.too_little_to_mate().then_some(Outcome::TooLittleToMate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn perft(p: &Position, depth: u32) -> u64 {
        if depth == 0 {
            return 1;
        }
        p.legal_moves().iter().map(|&m| perft(&p.play(m), depth - 1)).sum()
    }

    /// The well-known counts of positions a few moves on, which catch nearly any mistake in
    /// generating moves: castling through check, en passant revealing a check, promotions.
    #[test]
    fn it_counts_the_positions_everyone_else_does() {
        let cases: [(&str, &[u64]); 5] = [
            (START, &[20, 400, 8902, 197_281]),
            ("r3k2r/p1ppqpb1/bn2pnp1/3PN3/1p2P3/2N2Q1p/PPPBBPPP/R3K2R w KQkq - 0 1", &[48, 2039, 97_862]),
            ("8/2p5/3p4/KP5r/1R3p1k/8/4P1P1/8 w - - 0 1", &[14, 191, 2812, 43_238]),
            ("r3k2r/Pppp1ppp/1b3nbN/nP6/BBP1P3/q4N2/Pp1P2PP/R2Q1RK1 w kq - 0 1", &[6, 264, 9467]),
            ("rnbq1k1r/pp1Pbppp/2p5/8/2B5/8/PPP1NnPP/RNBQK2R w KQ - 1 8", &[44, 1486, 62_379]),
        ];
        for (fen, counts) in cases {
            let p = Position::from_fen(fen).unwrap();
            for (depth, &count) in counts.iter().enumerate() {
                assert_eq!(perft(&p, depth as u32 + 1), count, "{fen} at depth {}", depth + 1);
            }
        }
    }

    #[test]
    fn moves_go_to_and_from_uci() {
        for s in ["e2e4", "e7e8q", "a7b8n", "h1h8"] {
            assert_eq!(Move::from_uci(s).unwrap().uci(), s);
        }
        for s in ["e2e9", "e7e8k", "e2", "e2e4qq", "i2i4"] {
            assert_eq!(Move::from_uci(s), None, "{s}");
        }
    }

    #[test]
    fn a_game_ends_in_mate_stalemate_repetition_or_with_too_little_left() {
        let game = Game::from_uci(["f2f3", "e7e5", "g2g4", "d8h4"]);
        assert_eq!(game.outcome(), Some(Outcome::Checkmate { winner: Color::Black }));

        let mut game = Game::new();
        for _ in 0..2 {
            for m in ["g1f3", "g8f6", "f3g1", "f6g8"] {
                game.play(Move::from_uci(m).unwrap()).unwrap();
            }
        }
        assert_eq!(game.outcome(), Some(Outcome::Repetition), "the start for the third time");

        let stalemate = Position::from_fen("7k/5Q2/6K1/8/8/8/8/8 b - - 0 1").unwrap();
        assert!(stalemate.legal_moves().is_empty() && !stalemate.in_check(Color::Black));

        for (fen, little) in [
            ("8/8/4k3/8/8/3K4/8/8 w - - 0 1", true),
            ("8/8/4k3/8/8/3KN3/8/8 w - - 0 1", true),
            // Bishops on c6 and d3, both light squares.
            ("8/8/2b1k3/8/8/3BK3/8/8 w - - 0 1", true),
            // On d6 and d3: one dark, one light.
            ("8/8/3bk3/8/8/3BK3/8/8 w - - 0 1", false),
            ("8/8/4k3/8/8/3KP3/8/8 w - - 0 1", false),
        ] {
            assert_eq!(Position::from_fen(fen).unwrap().too_little_to_mate(), little, "{fen}");
        }
    }

    #[test]
    fn en_passant_counts_for_repetition_only_when_a_pawn_can_take() {
        // After e2e4 with no black pawn beside e4, the position is the same one as with no
        // en passant square at all.
        let a = Position::from_fen("4k3/8/8/8/4P3/8/8/4K3 b - e3 0 1").unwrap();
        let b = Position::from_fen("4k3/8/8/8/4P3/8/8/4K3 b - - 0 1").unwrap();
        assert_eq!(a.key(), b.key());
        let c = Position::from_fen("4k3/8/8/8/3pP3/8/8/4K3 b - e3 0 1").unwrap();
        let d = Position::from_fen("4k3/8/8/8/3pP3/8/8/4K3 b - - 0 1").unwrap();
        assert_ne!(c.key(), d.key());
    }

    #[test]
    fn an_illegal_move_is_refused_and_undo_goes_back() {
        let mut game = Game::new();
        assert!(game.play(Move::from_uci("e2e5").unwrap()).is_err());
        game.play(Move::from_uci("e2e4").unwrap()).unwrap();
        assert_eq!(game.undo(), Move::from_uci("e2e4"));
        assert_eq!(*game.position(), Position::start());
    }
}

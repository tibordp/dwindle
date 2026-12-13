//! Chess: two players on one Dwindle, one against the Dwindle, or two Dwindles on the same
//! network.
//!
//! The rules are [`rules`], the Dwindle's play [`engine`], and the messages two Dwindles send
//! each other [`peer`]. Here is the screen: the board, whose move it is, the last few
//! moves, and the game's buttons. A move is a tap on a piece and a tap where it goes. A game
//! on one Dwindle is saved after every move; one between two isn't.
//!
//! The player not at the screen is told moves and sends them back in UCI's notation, so
//! another such player (Lichess, say) is one more kind of [`Mode`].

mod engine;
mod peer;
mod rules;

use std::any::Any;
use std::path::PathBuf;
use std::time::Duration;

use dwindle_api::power::{self, Hold};
use dwindle_api::services::{self, Advertised, Found};
use dwindle_api::system::{self, Request};
use dwindle_api::clock;
use dwindle_ui::component::{Component, Task, Update, component};
use dwindle_ui::geom::{Point, Rect};
use dwindle_ui::input::{Key, KeyState, Touch, TouchPhase};
use dwindle_ui::surface::{Painter, Surface};
use dwindle_ui::text::Span;
use dwindle_ui::theme;
use dwindle_ui::widget::{Constraints, Element, Event, EventCx, Keyed, LayoutCx, PaintCx, Size, Status, Tree, Widget, for_me};
use dwindle_ui::widgets::{Align, ChessPiece, Icon, button, card, column, dialog, expand, icon_button, list_item, modal, page, row, scroll, space, tabs, text};
use serde::{Deserialize, Serialize};

use self::engine::Level;
use self::peer::{Link, Listener, Message};
use self::rules::{Color, Game, Kind, Move, Outcome, Piece, Square, square_name};

/// How long each look for other Dwindles listens for answers, and how long after one the next
/// starts.
const LOOKING: Duration = Duration::from_secs(2);
/// The least time the Dwindle takes over a move.
const SLOWEST_REPLY: Duration = Duration::from_millis(1200);
const BETWEEN_LOOKS: Duration = Duration::from_secs(4);

/// Who plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// Two players taking turns at this Dwindle.
    TwoPlayers,
    /// One player against the Dwindle, at a level, playing one side.
    Engine { level: Level, you: Color },
    /// One player here against one on another Dwindle.
    Network { you: Color },
}

impl Mode {
    /// Whether `side` is played on this screen.
    fn here(&self, side: Color) -> bool {
        match *self {
            Mode::TwoPlayers => true,
            Mode::Engine { you, .. } | Mode::Network { you } => side == you,
        }
    }
}

fn color_name(side: Color) -> &'static str {
    match side {
        Color::White => "white",
        Color::Black => "black",
    }
}

fn color_named(name: &str) -> Option<Color> {
    match name {
        "white" => Some(Color::White),
        "black" => Some(Color::Black),
        _ => None,
    }
}

/// The saved game: its moves from the start, and its players.
#[derive(Serialize, Deserialize, Debug, PartialEq)]
struct Saved {
    /// `"two"`, or the Dwindle's level: `"easy"`, `"medium"`, `"hard"`.
    against: String,
    /// The side played against the Dwindle: `"white"` or `"black"`.
    you: String,
    moves: Vec<String>,
    turned: bool,
}

fn saved_path() -> PathBuf {
    system::data_dir().join("chess.json")
}

impl Saved {
    /// The saved form of a game on one Dwindle; none for a game between two.
    fn of(mode: Mode, game: &Game, turned: bool) -> Option<Saved> {
        let (against, you) = match mode {
            Mode::TwoPlayers => ("two", Color::White),
            Mode::Engine { level: Level::Easy, you } => ("easy", you),
            Mode::Engine { level: Level::Medium, you } => ("medium", you),
            Mode::Engine { level: Level::Hard, you } => ("hard", you),
            Mode::Network { .. } => return None,
        };
        Some(Saved { against: against.into(), you: color_name(you).into(), moves: game.moves().iter().map(Move::uci).collect(), turned })
    }

    fn mode(&self) -> Option<Mode> {
        let you = color_named(&self.you).unwrap_or(Color::White);
        Some(match self.against.as_str() {
            "two" => Mode::TwoPlayers,
            "easy" => Mode::Engine { level: Level::Easy, you },
            "medium" => Mode::Engine { level: Level::Medium, you },
            "hard" => Mode::Engine { level: Level::Hard, you },
            _ => return None,
        })
    }

    fn load() -> Option<Saved> {
        serde_json::from_slice(&std::fs::read(saved_path()).ok()?).ok()
    }

    /// Written whole to a file beside it, then renamed over, so that it's never half there.
    fn store(&self) {
        let path = saved_path();
        let new = path.with_extension("json.new");
        let written = serde_json::to_vec(self).map_err(std::io::Error::other).and_then(|bytes| std::fs::write(&new, bytes)).and_then(|()| std::fs::rename(&new, &path));
        if let Err(e) = written {
            eprintln!("chess: saving the game: {e}");
        }
    }

    fn forget() {
        let _ = std::fs::remove_file(saved_path());
    }
}

/// The screen on show: the menu, the lobby or the board.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Screen {
    /// Choosing whom to play.
    Menu,
    /// Looking for another Dwindle to play, and being found.
    Lobby,
    Board,
}

/// The other Dwindle, while there's one.
struct Opponent {
    link: Link,
    name: String,
    /// The other Dwindle went away before the game ended.
    gone: bool,
    /// The other player offers a draw, waiting on an answer.
    offers_draw: bool,
    /// This side offered one, waiting on theirs.
    offered_draw: bool,
    /// The same for a rematch, once the game's over.
    offers_rematch: bool,
    offered_rematch: bool,
    /// The other player said no to a rematch.
    declined_rematch: bool,
    /// Keeps the system up while the game is on, so that the connection stays.
    _awake: Hold,
}

/// Being findable and looking, on the network screen.
struct Lobby {
    listener: Listener,
    _advertised: Advertised,
    found: Vec<Found>,
    /// An invitation sent, waiting on its answer.
    asking: Option<String>,
    /// One that came in, waiting on this player's answer: the link, who, and the side here.
    invited: Option<(Link, String, Color)>,
    /// Something to say about the last try.
    note: Option<String>,
}

struct Chess;

struct State {
    screen: Screen,
    mode: Mode,
    game: Game,
    /// The board is shown with Black at the bottom.
    turned: bool,
    /// The piece tapped, to be moved.
    selected: Option<Square>,
    /// A pawn's move to the last rank, waiting on the choice of piece.
    promoting: Option<(Square, Square)>,
    /// Leaving a game under way is being asked about.
    leaving: bool,
    /// Counts the times the game or the network screen changed, so that results on their way
    /// for an older one are thrown away.
    generation: u64,
    /// The Dwindle's move asked for and not yet made, by the number it was asked under, with
    /// what keeps the system up while it thinks. A move that comes for any other is thrown
    /// away, and anything that changes the game lets go of this.
    thinking: Option<(u64, Hold)>,
    /// Counts the times the Dwindle's been asked for a move.
    asked: u64,
    lobby: Option<Lobby>,
    opponent: Option<Opponent>,
    /// This Dwindle's name, as the other one is told it.
    hostname: String,
    /// The menu's choices: the Dwindle's level, and the side played against it or another
    /// Dwindle.
    level: Level,
    you: Color,
}

impl Default for State {
    fn default() -> State {
        State {
            screen: Screen::Menu,
            mode: Mode::TwoPlayers,
            game: Game::new(),
            turned: false,
            selected: None,
            promoting: None,
            leaving: false,
            generation: 0,
            thinking: None,
            asked: 0,
            lobby: None,
            opponent: None,
            hostname: String::new(),
            level: Level::Medium,
            you: Color::White,
        }
    }
}

#[derive(Clone)]
enum Msg {
    Tap(Square),
    Promote(Option<Kind>),
    Undo,
    Turn,
    NewGame,
    Leave(bool),
    Resign(bool),
    OfferDraw,
    AnswerDraw(bool),
    OfferRematch,
    AnswerRematch(bool),
    Level(Level),
    You(Color),
    Start(Mode),
    /// The Dwindle's move, asked for under this number.
    EngineMoved(u64, Option<Move>),
    /// Into the network screen, or out of it.
    Lobby(bool),
    Opened(u64, Result<Listener, String>),
    Found(u64, Vec<Found>),
    LookAgain(u64),
    Invite(Found),
    /// The answer to an invitation sent: the link, and whether the other said yes.
    Answered(u64, Result<(Link, bool), String>),
    Invited(u64, Link, String, Color),
    AnswerInvitation(bool),
    /// A message from the other Dwindle, or none once it's gone.
    Heard(u64, Option<Message>),
}

fn later(after: Duration, msg: Msg) -> Task<Msg> {
    Task::future(async move {
        tokio::time::sleep(after).await;
        msg
    })
}

impl State {
    fn save(&self) {
        if let Some(saved) = Saved::of(self.mode, &self.game, self.turned) {
            saved.store();
        }
    }

    /// Asks the Dwindle for its move if it's the Dwindle's turn.
    fn next(&mut self) -> Task<Msg> {
        let Mode::Engine { level, .. } = self.mode else { return Task::none() };
        let side = self.game.position().turn;
        if self.mode.here(side) || self.game.outcome().is_some() {
            return Task::none();
        }
        let position = self.game.position().clone();
        let keys = self.game.keys();
        let seed = clock::now_precise().as_nanos() as u64;
        self.asked += 1;
        let asked = self.asked;
        self.thinking = Some((asked, power::hold("chess").awake()));
        Task::future(async move {
            let started = std::time::Instant::now();
            let found = tokio::task::spawn_blocking(move || engine::best_move(&position, &keys, level, seed)).await.ok().flatten();
            // A move the moment after the player's would come before the player's had shown.
            tokio::time::sleep(SLOWEST_REPLY.saturating_sub(started.elapsed())).await;
            Msg::EngineMoved(asked, found)
        })
    }

    /// Plays `m`, made here or by whoever's on the other side, and tells the other Dwindle of
    /// one made here.
    fn play(&mut self, m: Move) -> Task<Msg> {
        self.selected = None;
        let here = self.mode.here(self.game.position().turn);
        if self.game.play(m).is_err() {
            return Task::none();
        }
        self.save();
        if here && let Some(opponent) = &mut self.opponent {
            opponent.offered_draw = false;
            return send(&opponent.link, Message::Move { uci: m.uci() });
        }
        self.next()
    }

    /// A tap on square `s`: picks a piece of the side to move up, or puts the one picked up
    /// down there.
    fn tap(&mut self, s: Square) -> Task<Msg> {
        let position = self.game.position();
        if self.game.outcome().is_some() || !self.mode.here(position.turn) || self.opponent.as_ref().is_some_and(|o| o.gone) {
            return Task::none();
        }
        let own = position.at(s).is_some_and(|p| p.color == position.turn);
        match self.selected {
            Some(from) if from == s => self.selected = None,
            _ if own => self.selected = Some(s),
            Some(from) => {
                let legal = position.legal_moves();
                if legal.iter().any(|m| m.from == from && m.to == s && m.promotion.is_some()) {
                    self.promoting = Some((from, s));
                } else if let Some(&m) = legal.iter().find(|m| m.from == from && m.to == s) {
                    return self.play(m);
                } else {
                    self.selected = None;
                }
            }
            None => {}
        }
        Task::none()
    }

    /// Takes back the last move, or against the Dwindle, the Dwindle's and the player's last.
    fn undo(&mut self) -> Task<Msg> {
        self.selected = None;
        self.generation += 1;
        self.thinking = None;
        self.game.undo();
        while !self.mode.here(self.game.position().turn) && self.game.undo().is_some() {}
        self.save();
        self.next()
    }

    fn start(&mut self, mode: Mode) -> Task<Msg> {
        self.thinking = None;
        self.mode = mode;
        self.game = Game::new();
        self.turned = matches!(mode, Mode::Engine { you: Color::Black, .. } | Mode::Network { you: Color::Black });
        self.screen = Screen::Board;
        self.selected = None;
        self.save();
        self.next()
    }

    /// Plays the other Dwindle, over `link`, as `you`.
    fn start_network(&mut self, link: Link, name: String, you: Color) -> Task<Msg> {
        self.thinking = None;
        self.lobby = None;
        self.generation += 1;
        self.opponent = Some(Opponent {
            link: link.clone(),
            name,
            gone: false,
            offers_draw: false,
            offered_draw: false,
            offers_rematch: false,
            offered_rematch: false,
            declined_rematch: false,
            _awake: power::hold("chess").awake(),
        });
        let _ = self.start(Mode::Network { you });
        listen(self.generation, link)
    }

    /// Plays the other Dwindle again, on the same link, with the sides swapped.
    fn rematch(&mut self) {
        let Mode::Network { you } = self.mode else { return };
        if let Some(opponent) = &mut self.opponent {
            opponent.offers_draw = false;
            opponent.offered_draw = false;
            opponent.offers_rematch = false;
            opponent.offered_rematch = false;
            opponent.declined_rematch = false;
        }
        let _ = self.start(Mode::Network { you: you.other() });
    }

    /// Lets go of the other Dwindle and of the network screen.
    fn disconnect(&mut self) -> Task<Msg> {
        self.generation += 1;
        self.thinking = None;
        self.lobby = None;
        let link = self.opponent.take().map(|o| o.link);
        Task::future(async move {
            if let Some(link) = link {
                link.close().await;
            }
            Msg::Heard(0, None)
        })
    }

    fn open_lobby(&mut self) -> Task<Msg> {
        self.generation += 1;
        self.thinking = None;
        self.screen = Screen::Lobby;
        if self.hostname.is_empty() {
            self.hostname = system::hostname();
        }
        let generation = self.generation;
        Task::future(async move { Msg::Opened(generation, Listener::open().await.map_err(|e| e.to_string())) })
    }
}

fn send(link: &Link, message: Message) -> Task<Msg> {
    let link = link.clone();
    Task::future(async move {
        match link.send(&message).await {
            Ok(()) => Msg::Heard(0, None),
            // Not being able to send is the other side gone, which receiving finds out.
            Err(_) => {
                link.close().await;
                Msg::Heard(0, None)
            }
        }
    })
}

/// The next thing the other Dwindle says.
fn listen(generation: u64, link: Link) -> Task<Msg> {
    Task::future(async move { Msg::Heard(generation, link.receive().await.ok().flatten()) })
}

fn look(generation: u64) -> Task<Msg> {
    Task::future(async move { Msg::Found(generation, services::browse(&services::kind_of("chess"), LOOKING).await.unwrap_or_default()) })
}

fn wait_for_invitation(generation: u64, listener: Listener) -> Task<Msg> {
    Task::future(async move {
        loop {
            if let Ok((link, from, you)) = listener.invitation().await
                && let Some(you) = color_named(&you)
            {
                return Msg::Invited(generation, link, from, you);
            }
        }
    })
}

impl Component for Chess {
    type State = State;
    type Msg = Msg;
    type Out = Request;

    fn mount(&self, state: &mut State) -> Task<Msg> {
        let Some(saved) = Saved::load() else { return Task::none() };
        let Some(mode) = saved.mode() else { return Task::none() };
        state.mode = mode;
        state.game = Game::from_uci(saved.moves.iter().map(String::as_str));
        state.turned = saved.turned;
        state.screen = Screen::Board;
        state.next()
    }

    fn update(&self, state: &mut State, msg: Msg) -> Update<Msg, Request> {
        let task = match msg {
            Msg::Tap(s) => state.tap(s),
            Msg::Promote(kind) => match (state.promoting.take(), kind) {
                (Some((from, to)), Some(kind)) => state.play(Move { from, to, promotion: Some(kind) }),
                _ => {
                    state.selected = None;
                    Task::none()
                }
            },
            Msg::Undo => state.undo(),
            Msg::Turn => {
                state.turned = !state.turned;
                state.save();
                Task::none()
            }
            Msg::NewGame => {
                let gone = state.opponent.as_ref().is_some_and(|o| o.gone);
                if state.game.moves().is_empty() || state.game.outcome().is_some() || gone {
                    return self.update(state, Msg::Leave(true));
                }
                state.leaving = true;
                Task::none()
            }
            Msg::Leave(leave) => {
                state.leaving = false;
                if !leave {
                    return Update::none();
                }
                state.thinking = None;
                state.screen = Screen::Menu;
                Saved::forget();
                state.disconnect()
            }
            Msg::Resign(resign) => {
                let Mode::Network { you } = state.mode else { return Update::none() };
                if !resign {
                    return Update::none();
                }
                state.game.end(Outcome::Resigned { winner: you.other() });
                match &state.opponent {
                    Some(opponent) => send(&opponent.link, Message::Resign),
                    None => Task::none(),
                }
            }
            Msg::OfferDraw => match &mut state.opponent {
                Some(opponent) if !opponent.offered_draw => {
                    opponent.offered_draw = true;
                    send(&opponent.link, Message::OfferDraw)
                }
                _ => Task::none(),
            },
            Msg::OfferRematch => match &mut state.opponent {
                Some(opponent) if !opponent.offered_rematch && !opponent.gone && state.game.outcome().is_some() => {
                    opponent.offered_rematch = true;
                    send(&opponent.link, Message::OfferRematch)
                }
                _ => Task::none(),
            },
            Msg::AnswerRematch(yes) => match &mut state.opponent {
                Some(opponent) if opponent.offers_rematch => {
                    opponent.offers_rematch = false;
                    let link = opponent.link.clone();
                    if yes {
                        state.rematch();
                    }
                    send(&link, if yes { Message::AcceptRematch } else { Message::DeclineRematch })
                }
                _ => Task::none(),
            },
            Msg::AnswerDraw(yes) => match &mut state.opponent {
                Some(opponent) if opponent.offers_draw => {
                    opponent.offers_draw = false;
                    let link = opponent.link.clone();
                    if yes {
                        state.game.end(Outcome::DrawAgreed);
                    }
                    send(&link, if yes { Message::AcceptDraw } else { Message::DeclineDraw })
                }
                _ => Task::none(),
            },
            Msg::Level(level) => {
                state.level = level;
                Task::none()
            }
            Msg::You(you) => {
                state.you = you;
                Task::none()
            }
            Msg::Start(mode) => state.start(mode),
            Msg::EngineMoved(asked, found) => {
                if state.thinking.as_ref().map(|(id, _)| *id) != Some(asked) {
                    return Update::none();
                }
                state.thinking = None;
                match found {
                    Some(m) => state.play(m),
                    None => Task::none(),
                }
            }
            Msg::Lobby(true) => state.open_lobby(),
            Msg::Lobby(false) => {
                state.screen = Screen::Menu;
                state.disconnect()
            }
            Msg::Opened(generation, opened) => {
                if generation != state.generation {
                    return Update::none();
                }
                match opened {
                    Ok(listener) => {
                        let port = listener.port();
                        state.lobby = Some(Lobby { listener: listener.clone(), _advertised: services::advertise(port, Vec::new()), found: Vec::new(), asking: None, invited: None, note: None });
                        Task::batch([look(generation), wait_for_invitation(generation, listener)])
                    }
                    Err(e) => {
                        state.screen = Screen::Menu;
                        eprintln!("chess: waiting for invitations: {e}");
                        Task::none()
                    }
                }
            }
            Msg::Found(generation, found) => {
                let Some(lobby) = state.lobby.as_mut().filter(|_| generation == state.generation) else { return Update::none() };
                let me = state.hostname.to_ascii_lowercase();
                lobby.found = found.into_iter().filter(|f| f.instance.to_ascii_lowercase() != me).collect();
                lobby.found.sort_by(|a, b| a.instance.cmp(&b.instance));
                later(BETWEEN_LOOKS, Msg::LookAgain(generation))
            }
            Msg::LookAgain(generation) if generation == state.generation && state.lobby.is_some() => look(generation),
            Msg::LookAgain(_) => Task::none(),
            Msg::Invite(found) => {
                let Some(lobby) = state.lobby.as_mut().filter(|l| l.asking.is_none()) else { return Update::none() };
                lobby.asking = Some(found.instance.clone());
                lobby.note = None;
                let (generation, from, you) = (state.generation, state.hostname.clone(), color_name(state.you.other()));
                Task::future(async move {
                    let asked = async {
                        let link = Link::connect(found.address).await?;
                        link.send(&Message::Invite { from, you: you.into() }).await?;
                        let answer = link.receive().await?;
                        Ok::<_, std::io::Error>((link, answer == Some(Message::Accept)))
                    };
                    Msg::Answered(generation, asked.await.map_err(|e| e.to_string()))
                })
            }
            Msg::Answered(generation, answered) => {
                let Some(lobby) = state.lobby.as_mut().filter(|_| generation == state.generation) else { return Update::none() };
                let name = lobby.asking.take().unwrap_or_default();
                match answered {
                    Ok((link, true)) => {
                        let you = state.you;
                        state.start_network(link, name, you)
                    }
                    Ok((_, false)) => {
                        lobby.note = Some(format!("{name} said no."));
                        Task::none()
                    }
                    Err(e) => {
                        lobby.note = Some(format!("Couldn't reach {name}: {e}."));
                        Task::none()
                    }
                }
            }
            Msg::Invited(generation, link, from, you) => {
                let Some(lobby) = state.lobby.as_mut().filter(|_| generation == state.generation) else { return Update::none() };
                let listener = lobby.listener.clone();
                if lobby.invited.is_some() || lobby.asking.is_some() {
                    // Busy with another: this one's told no.
                    return Update::task(Task::batch([send(&link, Message::Decline), wait_for_invitation(generation, listener)]));
                }
                lobby.invited = Some((link, from, you));
                wait_for_invitation(generation, listener)
            }
            Msg::AnswerInvitation(yes) => {
                let Some((link, from, you)) = state.lobby.as_mut().and_then(|l| l.invited.take()) else { return Update::none() };
                if yes {
                    let accepted = send(&link, Message::Accept);
                    Task::batch([accepted, state.start_network(link, from, you)])
                } else {
                    send(&link, Message::Decline)
                }
            }
            Msg::Heard(generation, heard) => {
                if generation == 0 || generation != state.generation {
                    return Update::none();
                }
                let Some(opponent) = state.opponent.as_mut() else { return Update::none() };
                let link = opponent.link.clone();
                match heard {
                    None => {
                        opponent.gone = true;
                        opponent.offers_draw = false;
                        state.thinking = None;
                        return Update::none();
                    }
                    Some(Message::Move { uci }) => {
                        opponent.offers_draw = false;
                        let position = state.game.position();
                        match Move::from_uci(&uci) {
                            Some(m) if !state.mode.here(position.turn) && position.is_legal(m) => {
                                let _ = state.play(m);
                            }
                            // A move out of turn, or an illegal one, is the other Dwindle not playing
                            // this game.
                            _ => {
                                eprintln!("chess: the other Dwindle sent {uci}, which isn't a move here");
                                if let Some(o) = state.opponent.as_mut() {
                                    o.gone = true;
                                }
                                return Update::task(Task::future(async move {
                                    link.close().await;
                                    Msg::Heard(0, None)
                                }));
                            }
                        }
                    }
                    Some(Message::Resign) => {
                        if let Mode::Network { you } = state.mode {
                            state.game.end(Outcome::Resigned { winner: you });
                        }
                    }
                    // Offered while this side's own offer is on its way: the other side gets
                    // this side's offer the same way, and both take the crossing as a yes.
                    Some(Message::OfferDraw | Message::AcceptDraw) if opponent.offered_draw && state.game.outcome().is_none() => {
                        opponent.offered_draw = false;
                        state.game.end(Outcome::DrawAgreed);
                    }
                    Some(Message::OfferDraw) => opponent.offers_draw = state.game.outcome().is_none(),
                    Some(Message::DeclineDraw) | Some(Message::AcceptDraw) => opponent.offered_draw = false,
                    Some(Message::OfferRematch | Message::AcceptRematch) if opponent.offered_rematch => state.rematch(),
                    Some(Message::OfferRematch) => opponent.offers_rematch = state.game.outcome().is_some(),
                    Some(Message::DeclineRematch) => {
                        opponent.offered_rematch = false;
                        opponent.declined_rematch = true;
                    }
                    Some(Message::AcceptRematch) => {}
                    Some(Message::Invite { .. } | Message::Accept | Message::Decline) => {}
                }
                listen(generation, link)
            }
        };
        Update::task(task)
    }

    fn view(&self, state: &State) -> Element<Msg> {
        // Each screen a page of its own, so that going to another is one full refresh, which
        // clears the last screen's ghosting.
        match state.screen {
            Screen::Menu => page(1, menu(state)),
            Screen::Lobby => page(2, lobby(state)),
            Screen::Board => page(3, board_page(state)),
        }
    }
}

fn heading(label: &str) -> Element<Msg> {
    text(label).style(theme::body().bold()).into()
}

fn sides(state: &State) -> Element<Msg> {
    let chosen = if state.you == Color::White { 0 } else { 1 };
    tabs(["Play white", "Play black"], chosen).on_select(|i| Msg::You(if i == 0 { Color::White } else { Color::Black })).into()
}

/// One way to play, as the menu offers it: an icon, its name and description, its choices,
/// and the button that starts it, at the bottom right.
fn way_to_play(icon: Icon, name: &str, about: &str, choices: Vec<Element<Msg>>, start: Element<Msg>) -> Element<Msg> {
    let mut items: Vec<Element<Msg>> = vec![
        row([
            dwindle_ui::widgets::icon(icon).size(96.0).into(),
            expand(column([text(name).style(theme::body().bold()).into(), text(about).into()]).spacing(theme::SPACE_XS)).into(),
        ])
        .spacing(theme::SPACE_M)
        .align(Align::Center)
        .into(),
    ];
    items.extend(choices);
    items.push(row([expand(space(0, 0)).into(), start]).into());
    card(column(items).spacing(theme::SPACE_M).align(Align::Stretch)).into()
}

fn menu(state: &State) -> Element<Msg> {
    let level = match state.level {
        Level::Easy => 0,
        Level::Medium => 1,
        Level::Hard => 2,
    };
    column([
        row([
            dwindle_ui::widgets::icon(Icon::Chess { piece: ChessPiece::Knight, filled: true }).size(120.0).into(),
            text("Chess").style(theme::title()).into(),
        ])
        .spacing(theme::SPACE_M)
        .align(Align::Center)
        .into(),
        way_to_play(
            Icon::Users,
            "Two players",
            "Take turns on this Dwindle.",
            Vec::new(),
            button("Play").primary().on_press(Msg::Start(Mode::TwoPlayers)).into(),
        ),
        way_to_play(
            Icon::Robot,
            "Against the Dwindle",
            "Choose how hard it plays, and your side.",
            vec![
                tabs(["Easy", "Medium", "Hard"], level).on_select(|i| Msg::Level([Level::Easy, Level::Medium, Level::Hard][i])).into(),
                sides(state),
            ],
            button("Play").primary().on_press(Msg::Start(Mode::Engine { level: state.level, you: state.you })).into(),
        ),
        way_to_play(
            Icon::Network,
            "Against another Dwindle",
            "Both need to be on the same Wi-Fi network.",
            Vec::new(),
            button("Find a Dwindle").primary().on_press(Msg::Lobby(true)).into(),
        ),
    ])
    .spacing(theme::SPACE_L)
    .padding(theme::SPACE_L)
    .align(Align::Stretch)
    .into()
}

fn lobby(state: &State) -> Element<Msg> {
    let lobby = state.lobby.as_ref();
    let found = lobby.map(|l| l.found.as_slice()).unwrap_or_default();
    let mut items: Vec<Element<Msg>> = vec![
        row([icon_button(Icon::Back).on_press(Msg::Lobby(false)).into(), expand(text("Another Dwindle").style(theme::title())).into()]).spacing(theme::SPACE_M).align(Align::Center).into(),
        text(format!("This Dwindle is {}. The other player chooses Find a Dwindle too, and one of you invites the other.", state.hostname)).into(),
        sides(state),
        heading("Dwindles on this network"),
    ];
    if found.is_empty() {
        items.push(text("No other Dwindle is looking for a game yet.").into());
    }
    for f in found {
        items.push(list_item(f.instance.clone()).detail("Tap to invite").icon(Icon::Network).on_press(Msg::Invite(f.clone())).key(f.instance.clone()));
    }
    let note = match lobby {
        Some(Lobby { asking: Some(name), .. }) => format!("Waiting for {name} to answer…"),
        Some(Lobby { note: Some(note), .. }) => note.clone(),
        _ => " ".into(),
    };
    items.push(text(note).into());
    let page = expand(scroll(column(items).spacing(theme::SPACE_M).padding(theme::SPACE_M)));
    let asking = lobby.and_then(|l| l.invited.as_ref()).map(|(_, from, you)| {
        dialog(format!("{from} invites you to a game. You'd play {}.", color_name(*you)))
            .title("Chess")
            .button("No", Msg::AnswerInvitation(false))
            .primary("Play", Msg::AnswerInvitation(true))
    });
    modal(column([page.into()]), asking).into()
}

fn side_name(side: Color) -> &'static str {
    match side {
        Color::White => "White",
        Color::Black => "Black",
    }
}

/// Whose move it is, or how the game ended.
fn status(state: &State) -> String {
    let position = state.game.position();
    let side = position.turn;
    if let Some(outcome) = state.game.outcome() {
        return match outcome {
            Outcome::Checkmate { winner } => format!("Checkmate. {} wins.", side_name(winner)),
            Outcome::Resigned { winner } => format!("{} resigned. {} wins.", side_name(winner.other()), side_name(winner)),
            Outcome::Stalemate => "Stalemate. The game is drawn.".into(),
            Outcome::Repetition => "The same position came up three times. The game is drawn.".into(),
            Outcome::FiftyMoves => "Fifty moves without a capture or a pawn moving. The game is drawn.".into(),
            Outcome::TooLittleToMate => "Neither side has enough left to mate. The game is drawn.".into(),
            Outcome::DrawAgreed => "The game is drawn by agreement.".into(),
        };
    }
    if let Some(opponent) = &state.opponent {
        if opponent.gone {
            return format!("{} left the game.", opponent.name);
        }
        if opponent.offered_draw {
            return format!("You offered {} a draw.", opponent.name);
        }
    }
    let check = position.in_check(side);
    match (state.mode, &state.opponent) {
        (Mode::Network { .. }, Some(opponent)) if !state.mode.here(side) => format!("Waiting for {} to move.", opponent.name),
        (Mode::Engine { .. }, _) if !state.mode.here(side) => "The Dwindle is thinking…".into(),
        (Mode::TwoPlayers, _) if check => format!("{} to move, in check.", side_name(side)),
        (Mode::TwoPlayers, _) => format!("{} to move.", side_name(side)),
        _ if check => "Your move. You're in check.".into(),
        _ => "Your move.".into(),
    }
}

/// A piece's worth, in pawns.
fn worth(kind: Kind) -> i32 {
    match kind {
        Kind::Pawn => 1,
        Kind::Knight | Kind::Bishop => 3,
        Kind::Rook => 5,
        Kind::Queen => 9,
        Kind::King => 0,
    }
}

/// The material `side` is up by: the other side's pieces it has more of than the other has of its
/// own, most valuable first, and how many points ahead it is, if it is.
fn material(position: &rules::Position, side: Color) -> (Vec<Piece>, i32) {
    let count = |color: Color, kind: Kind| position.board.iter().flatten().filter(|p| p.color == color && p.kind == kind).count() as i32;
    let mut pieces = Vec::new();
    let mut lead = 0;
    for kind in [Kind::Queen, Kind::Rook, Kind::Bishop, Kind::Knight, Kind::Pawn] {
        let ahead = count(side, kind) - count(side.other(), kind);
        lead += ahead * worth(kind);
        for _ in 0..ahead.max(0) {
            pieces.push(Piece { color: side.other(), kind });
        }
    }
    (pieces, lead)
}

fn board_page(state: &State) -> Element<Msg> {
    let position = state.game.position();
    let selected = state.selected;
    let targets = selected.map(|from| position.legal_moves().into_iter().filter(|m| m.from == from).map(|m| m.to).collect()).unwrap_or_default();
    let last = state.game.moves().last().map(|m| (m.from, m.to));
    let check = position.in_check(position.turn).then(|| position.king(position.turn)).flatten();
    let board = Board { squares: position.board, turned: state.turned, selected, targets, last, check };
    // The bottom player's material under the board's left end, the top player's over its right
    // end, facing the top player across the table when both play at this Dwindle.
    let (bottom, top) = if state.turned { (Color::Black, Color::White) } else { (Color::White, Color::Black) };
    let strip = |side: Color, at_right: bool, upside_down: bool| -> Element<Msg> {
        let (pieces, lead) = material(position, side);
        Element::new(Material { pieces, lead, at_right, upside_down })
    };
    let over = state.game.outcome().is_some();
    let buttons: Vec<Element<Msg>> = match (&state.mode, &state.opponent) {
        (Mode::Network { .. }, Some(opponent)) if over => {
            let label = match (opponent.declined_rematch, opponent.offered_rematch) {
                (true, _) => "Rematch declined",
                (false, true) => "Rematch offered",
                (false, false) => "Rematch",
            };
            let can = !opponent.gone && !opponent.offered_rematch && !opponent.declined_rematch;
            vec![
                button(label).primary().on_press(Msg::OfferRematch).enabled(can).into(),
                expand(space(0, 0)).into(),
                button("New game").on_press(Msg::NewGame).into(),
            ]
        }
        (Mode::Network { .. }, Some(opponent)) => {
            let playing = !opponent.gone;
            vec![
                button("Offer a draw").on_press(Msg::OfferDraw).enabled(playing && !opponent.offered_draw).into(),
                button("Resign").on_press(Msg::Resign(true)).enabled(playing).into(),
                expand(space(0, 0)).into(),
                button("New game").on_press(Msg::NewGame).into(),
            ]
        }
        _ => {
            let moves = state.game.moves().len();
            let can_undo = moves > 0 && (state.mode == Mode::TwoPlayers || moves >= 2 || state.mode.here(position.turn));
            vec![
                button("Undo").on_press(Msg::Undo).enabled(can_undo).into(),
                button("Turn board").on_press(Msg::Turn).into(),
                expand(space(0, 0)).into(),
                button("New game").on_press(Msg::NewGame).into(),
            ]
        }
    };
    let page = column([
        text(status(state)).style(theme::body().bold()).into(),
        strip(top, true, state.mode == Mode::TwoPlayers),
        expand(Element::new(board).autofocus()).into(),
        strip(bottom, false, false),
        row(buttons).spacing(theme::SPACE_S).into(),
    ])
    .spacing(theme::SPACE_M)
    .padding(theme::SPACE_M)
    .align(Align::Stretch);
    let opponent = state.opponent.as_ref();
    let asking = if state.promoting.is_some() {
        Some(
            dialog("Choose the piece the pawn becomes.")
                .title("Promotion")
                .button("Knight", Msg::Promote(Some(Kind::Knight)))
                .button("Bishop", Msg::Promote(Some(Kind::Bishop)))
                .button("Rook", Msg::Promote(Some(Kind::Rook)))
                .button("Cancel", Msg::Promote(None))
                .primary("Queen", Msg::Promote(Some(Kind::Queen))),
        )
    } else if let Some(name) = opponent.filter(|o| o.offers_rematch && over && !o.gone).map(|o| &o.name) {
        let you = match state.mode {
            Mode::Network { you } => color_name(you.other()),
            _ => "",
        };
        Some(dialog(format!("{name} wants a rematch. You'd play {you} this time.")).title("Rematch").button("No", Msg::AnswerRematch(false)).primary("Play", Msg::AnswerRematch(true)))
    } else if let Some(name) = opponent.filter(|o| o.offers_draw && !over).map(|o| &o.name) {
        Some(dialog(format!("{name} offers a draw.")).title("Draw").button("Keep playing", Msg::AnswerDraw(false)).primary("Agree to a draw", Msg::AnswerDraw(true)))
    } else if state.leaving {
        let lost = match opponent {
            Some(o) => format!("The game with {} will end.", o.name),
            None => "This game will be lost.".into(),
        };
        Some(dialog(lost).title("Leave this game?").button("Keep playing", Msg::Leave(false)).primary("Leave", Msg::Leave(true)))
    } else {
        None
    };
    modal(page, asking).into()
}

/// How far apart the dots on a dark square are, and on a king's in check.
const DARK_DOTS: i32 = 3;
const CHECK_DOTS: i32 = 2;
/// How tall a strip of material is.
const MATERIAL_HEIGHT: i32 = 56;

/// The board as it stands, the right way up for `turned`, with the piece picked up, where it
/// can go, the last move, and a king in check. It's black and white, the dark squares and a
/// king's in check dotted, so the squares that change go out fast as they are.
struct Board {
    squares: [Option<Piece>; 64],
    turned: bool,
    selected: Option<Square>,
    targets: Vec<Square>,
    last: Option<(Square, Square)>,
    check: Option<Square>,
}

/// A square's contents, to tell which squares changed.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Look {
    piece: Option<Piece>,
    selected: bool,
    target: bool,
    last: bool,
    check: bool,
}

#[derive(Default)]
struct Shown {
    /// The square under a finger, as it went down.
    touched: Option<Square>,
    /// The square the arrows have reached, which the middle button taps.
    cursor: Option<Square>,
    /// Each square's last contents, the way up, and the size.
    looks: Option<([Look; 64], bool, Size)>,
    /// The squares that differ from the frame before, to go out fast.
    changed: Vec<Square>,
}

impl Board {
    /// A square's side: as big as fits, with the line round the board.
    fn side(size: Size) -> i32 {
        (size.w.min(size.h) - 2 * theme::BORDER) / 8
    }

    fn origin(size: Size) -> Point {
        let side = Board::side(size);
        Point::new((size.w - 8 * side) / 2, (size.h - 8 * side) / 2)
    }

    /// Where square `s` is drawn.
    fn rect(&self, size: Size, s: Square) -> Rect {
        let side = Board::side(size);
        let at = Board::origin(size);
        let (f, r) = (rules::file(s) as i32, rules::rank(s) as i32);
        let (col, row) = if self.turned { (7 - f, r) } else { (f, 7 - r) };
        Rect::new(at.x + col * side, at.y + row * side, side, side)
    }

    fn square_at(&self, size: Size, p: Point) -> Option<Square> {
        (0..64).find(|&s| self.rect(size, s).contains(p))
    }

    /// The square an arrow goes to from `s`, as the board is drawn, round from one edge to the
    /// other.
    fn step(&self, s: Square, key: Key) -> Option<Square> {
        let (f, r) = (rules::file(s), rules::rank(s));
        let (col, row) = if self.turned { (7 - f, r) } else { (f, 7 - r) };
        let (col, row) = match key {
            Key::Up => (col, (row + 7) % 8),
            Key::Down => (col, (row + 1) % 8),
            Key::Left => ((col + 7) % 8, row),
            Key::Right => ((col + 1) % 8, row),
            _ => return None,
        };
        let (f, r) = if self.turned { (7 - col, row) } else { (col, 7 - row) };
        Some(r * 8 + f)
    }

    /// Where the cursor is: where the arrows left the cursor, or on the piece picked up, or in front of
    /// the king of the player at the bottom.
    fn cursor(&self, shown: &Shown) -> Square {
        shown.cursor.or(self.selected).unwrap_or(if self.turned { 52 } else { 12 })
    }

    fn look(&self, s: Square) -> Look {
        Look {
            piece: self.squares[s as usize],
            selected: self.selected == Some(s),
            target: self.targets.contains(&s),
            last: self.last.is_some_and(|(a, b)| a == s || b == s),
            check: self.check == Some(s),
        }
    }
}

fn icon_of(kind: Kind, filled: bool) -> Icon {
    let piece = match kind {
        Kind::King => ChessPiece::King,
        Kind::Queen => ChessPiece::Queen,
        Kind::Rook => ChessPiece::Rook,
        Kind::Bishop => ChessPiece::Bishop,
        Kind::Knight => ChessPiece::Knight,
        Kind::Pawn => ChessPiece::Pawn,
    };
    Icon::Chess { piece, filled }
}

/// A piece around `c`: a black one filled in, a white one an outline filled with paper, so
/// that the square under it doesn't show through.
fn paint_piece(fonts: &mut dwindle_ui::text::Fonts, p: &mut Painter, piece: Piece, c: Point, size: f32) {
    if piece.color == Color::White {
        icon_of(piece.kind, true).draw(fonts, p, c, size, theme::PAPER);
    }
    icon_of(piece.kind, piece.color == Color::Black).draw(fonts, p, c, size, theme::INK);
}

impl Widget<Msg> for Board {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(Shown::default())
    }

    fn layout(&self, tree: &mut Tree, _: &mut LayoutCx, c: Constraints) -> Size {
        let size = c.constrain(c.max);
        let looks: [Look; 64] = std::array::from_fn(|s| self.look(s as Square));
        let shown: &mut Shown = tree.state_mut();
        shown.changed.clear();
        // The first frame, a turned board or a new size goes out at quality.
        if let Some((was, turned, was_size)) = &shown.looks
            && *turned == self.turned
            && *was_size == size
        {
            shown.changed = (0..64u8).filter(|&s| was[s as usize] != looks[s as usize]).collect();
        }
        shown.looks = Some((looks, self.turned, size));
        size
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let size = tree.size;
        let side = Board::side(size);
        let at = Board::origin(size);
        p.stroke_rect(Rect::new(at.x - theme::BORDER, at.y - theme::BORDER, 8 * side + 2 * theme::BORDER, 8 * side + 2 * theme::BORDER), theme::BORDER, theme::INK);
        let label = theme::small();
        for s in 0..64u8 {
            let r = self.rect(size, s);
            let look = self.look(s);
            let dark = (rules::file(s) + rules::rank(s)) % 2 == 0;
            p.fill_rect(r, theme::PAPER);
            if look.check {
                p.fill_dots(r, CHECK_DOTS);
            } else if dark {
                p.fill_dots(r, DARK_DOTS);
            }
            if look.last {
                p.stroke_rect(r.inset(2), theme::HAIRLINE, theme::INK);
            }
            if look.selected {
                p.stroke_rect(r.inset(2), theme::FOCUS, theme::INK);
            }
            if let Some(piece) = look.piece {
                paint_piece(cx.fonts, p, piece, Point::new(r.x + r.w / 2, r.y + r.h / 2), side as f32 * 0.85);
            }
            if look.target {
                if look.piece.is_some() {
                    // A piece that can be taken: a ring round it.
                    p.stroke_rounded(r.inset(side / 20), side / 2, theme::FOCUS, theme::INK);
                } else {
                    let dot = side / 5;
                    p.fill_rounded(Rect::new(r.x + (r.w - dot) / 2, r.y + (r.h - dot) / 2, dot, dot), dot / 2, theme::INK);
                }
            }
            // The files along the bottom edge and the ranks along the left, as the board is
            // turned.
            let (bottom, left) = if self.turned { (rules::rank(s) == 7, rules::file(s) == 7) } else { (rules::rank(s) == 0, rules::file(s) == 0) };
            let name = square_name(s);
            if bottom {
                let t = cx.fonts.layout(&[Span::new(&name[0..1], label)], None, Some(1));
                cx.fonts.draw(p, &t, Point::new(r.right() - t.width() - 6, r.bottom() - t.height() - 2));
            }
            if left {
                let t = cx.fonts.layout(&[Span::new(&name[1..2], label)], None, Some(1));
                cx.fonts.draw(p, &t, Point::new(r.x + 6, r.y + 2));
            }
        }
        let shown: &Shown = tree.state();
        if cx.holds_arrows(tree.id) {
            // Black and white, to show on either colour of square.
            let r = self.rect(size, self.cursor(shown));
            p.stroke_rect(r, theme::FOCUS, theme::INK);
            p.stroke_rect(r.inset(theme::FOCUS), theme::BORDER, theme::PAPER);
        } else if cx.shows_focus(tree.id) {
            // Focus on the board, which isn't holding the arrows: Enter takes them again.
            let (side, at) = (Board::side(size), Board::origin(size));
            p.stroke_rect(Rect::new(at.x, at.y, 8 * side, 8 * side).inset(-theme::FOCUS), theme::FOCUS, theme::INK);
        }
        // Black and white only, so that changes go out fast and need no cleaning up.
        p.threshold(Rect::new(0, 0, size.w, size.h));
        for &s in &shown.changed {
            cx.feedback(p, self.rect(size, s));
        }
    }

    fn focusable(&self) -> bool {
        true
    }

    /// The arrows move the cursor, round from one edge to the other, and the middle button
    /// taps its square; Back lets go, for the arrows to reach the buttons.
    fn holds_arrows(&self) -> bool {
        true
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<Msg>, event: &Event) -> Status {
        if !for_me(cx) {
            return Status::Ignored;
        }
        let size = tree.size;
        match *event {
            Event::Touch(Touch { finger, at, phase: TouchPhase::Down }) => {
                cx.capture(finger);
                tree.state_mut::<Shown>().touched = self.square_at(size, at);
                Status::Handled
            }
            Event::Touch(Touch { at, phase: TouchPhase::Up, .. }) => {
                let down = tree.state_mut::<Shown>().touched.take();
                if let Some(s) = down.filter(|&s| self.square_at(size, at) == Some(s)) {
                    cx.publish(Msg::Tap(s));
                }
                Status::Handled
            }
            Event::Touch(_) => Status::Handled,
            Event::Key(k) if k.state == KeyState::Pressed => {
                let shown: &Shown = tree.state();
                let at = self.cursor(shown);
                if k.key == Key::Enter {
                    cx.publish(Msg::Tap(at));
                    return Status::Handled;
                }
                let Some(to) = self.step(at, k.key) else { return Status::Ignored };
                tree.state_mut::<Shown>().cursor = Some(to);
                cx.feedback(self.rect(size, at));
                cx.feedback(self.rect(size, to));
                Status::Handled
            }
            _ => Status::Ignored,
        }
    }
}

/// The pieces one side is up by, small, and by how many points: along the bottom-left
/// corner of the board for the player at the bottom, the top-right for the one at the top,
/// and upside down for a player across the table.
struct Material {
    pieces: Vec<Piece>,
    lead: i32,
    at_right: bool,
    upside_down: bool,
}

impl Widget<Msg> for Material {
    fn layout(&self, _: &mut Tree, _: &mut LayoutCx, c: Constraints) -> Size {
        c.constrain(Size::new(c.max.w, MATERIAL_HEIGHT))
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let size = tree.size;
        let piece = size.h as f32 * 0.9;
        // Pieces of a kind overlap; kinds have a gap between.
        let (step, gap) = (size.h * 3 / 5, size.h / 4);
        let lead = (self.lead > 0).then(|| cx.fonts.layout(&[Span::new(format!("+{}", self.lead), theme::body().bold())], None, Some(1)));
        let mut width = 0;
        for (i, one) in self.pieces.iter().enumerate() {
            width += match i {
                0 => size.h,
                _ if self.pieces[i - 1].kind != one.kind => gap + step,
                _ => step,
            };
        }
        width += lead.as_ref().map_or(0, |t| theme::SPACE_S + t.width());
        // Drawn on a strip of its own, which is turned over whole for a player across the
        // table.
        let mut strip = Surface::new(size.w, size.h, theme::PAPER);
        {
            let mut q = strip.painter();
            let mut x = if self.at_right && !self.upside_down { size.w - width } else { 0 };
            for (i, &one) in self.pieces.iter().enumerate() {
                if i > 0 {
                    x += if self.pieces[i - 1].kind != one.kind { gap + step } else { step };
                }
                paint_piece(cx.fonts, &mut q, one, Point::new(x + size.h / 2, size.h / 2), piece);
            }
            if let Some(t) = &lead {
                let after = if self.pieces.is_empty() { x } else { x + size.h + theme::SPACE_S };
                cx.fonts.draw(&mut q, t, Point::new(after, (size.h - t.height()) / 2));
            }
        }
        if self.upside_down {
            strip.pixels.reverse();
        }
        p.image(&strip, Point::new(0, 0));
    }
}

pub fn root() -> Element<Request> {
    component(Chess)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_arrows_go_the_way_the_board_is_drawn_and_round() {
        let board = |turned| Board { squares: [None; 64], turned, selected: None, targets: Vec::new(), last: None, check: None };
        let (white, black) = (board(false), board(true));
        assert_eq!(white.step(12, Key::Up), Some(20), "e2 to e3");
        assert_eq!(black.step(52, Key::Up), Some(44), "turned: e7 to e6");
        assert_eq!(white.step(0, Key::Left), Some(7), "a1 round to h1");
        assert_eq!(white.step(60, Key::Up), Some(4), "e8 round to e1");
        assert_eq!(black.step(0, Key::Left), Some(1), "turned, the a-file is on the right");
    }

    #[test]
    fn a_saved_game_comes_back_as_it_was() {
        let game = Game::from_uci(["e2e4", "e7e5", "g1f3"]);
        let mode = Mode::Engine { level: Level::Hard, you: Color::Black };
        let saved = Saved::of(mode, &game, true).unwrap();
        assert_eq!(Saved::of(Mode::Network { you: Color::White }, &game, false), None, "a game between two Dwindles isn't saved");
        let back: Saved = serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap();
        assert_eq!(back, saved);
        assert_eq!(back.mode(), Some(mode));
        assert_eq!(Game::from_uci(back.moves.iter().map(String::as_str)).moves(), game.moves());
    }

    #[test]
    fn material_says_what_a_side_is_up_by() {
        // White has taken a knight and two pawns, and lost a pawn.
        let p = rules::Position::from_fen("r1bqkb1r/ppp2ppp/5n2/8/8/8/PPPP1PPP/RNBQKBNR w KQkq - 0 1").unwrap();
        let (pieces, lead) = material(&p, Color::White);
        assert_eq!(pieces.iter().map(|p| (p.color, p.kind)).collect::<Vec<_>>(), [(Color::Black, Kind::Knight), (Color::Black, Kind::Pawn)]);
        assert_eq!(lead, 4);
        assert_eq!(material(&p, Color::Black), (Vec::new(), -4));
    }

    #[test]
    fn a_tap_on_a_piece_and_one_where_it_goes_moves_it() {
        let mut state = State { screen: Screen::Board, ..State::default() };
        let (e2, e4) = (12, 28);
        let _ = state.tap(e2);
        assert_eq!(state.selected, Some(e2));
        let _ = state.tap(e4);
        assert_eq!(state.game.moves().len(), 1);
        assert_eq!(state.selected, None);
    }

    #[tokio::test]
    async fn the_dwindles_move_for_a_game_since_left_is_thrown_away_and_lets_go() {
        dwindle_api::testing::install();
        let mut state = State::default();
        let engine = Mode::Engine { level: Level::Easy, you: Color::Black };
        let _ = state.start(engine);
        let asked = state.thinking.as_ref().map(|(id, _)| *id).expect("the Dwindle plays white, and thinks");
        // A new game, the player white this time: nothing to think about, and nothing held.
        let _ = state.start(Mode::Engine { level: Level::Easy, you: Color::White });
        assert!(state.thinking.is_none());
        let e4 = state.game.position().legal_moves().into_iter().find(|m| m.uci() == "e2e4").unwrap();
        let _ = Chess.update(&mut state, Msg::EngineMoved(asked, Some(e4)));
        assert!(state.game.moves().is_empty(), "the old game's move isn't played in the new one");
        // Into the lobby while it thinks: the move that comes is thrown away, and nothing's held.
        let _ = state.start(engine);
        let asked = state.thinking.as_ref().map(|(id, _)| *id).unwrap();
        let _ = state.open_lobby();
        assert!(state.thinking.is_none());
        let _ = Chess.update(&mut state, Msg::EngineMoved(asked, Some(e4)));
        assert!(state.game.moves().is_empty());
        // Asked and answered: played, and let go.
        let _ = state.start(engine);
        let asked = state.thinking.as_ref().map(|(id, _)| *id).unwrap();
        let _ = Chess.update(&mut state, Msg::EngineMoved(asked, Some(e4)));
        assert_eq!(state.game.moves().len(), 1);
        assert!(state.thinking.is_none());
    }

    /// One side of a game between two Dwindles, the other side's end of the link left with it.
    async fn playing(you: Color) -> (State, Link) {
        dwindle_api::testing::install();
        let listener = Listener::open().await.unwrap();
        let near = Link::connect(([127, 0, 0, 1], listener.port()).into()).await.unwrap();
        let far = Link::connect(([127, 0, 0, 1], listener.port()).into()).await.unwrap();
        let mut state = State::default();
        let _ = state.start_network(near, "dwindle-black".into(), you);
        (state, far)
    }

    #[tokio::test]
    async fn offers_that_cross_are_taken_as_yes() {
        let (mut state, _far) = playing(Color::White).await;
        let generation = state.generation;
        let _ = Chess.update(&mut state, Msg::OfferDraw);
        let _ = Chess.update(&mut state, Msg::Heard(generation, Some(Message::OfferDraw)));
        assert_eq!(state.game.outcome(), Some(Outcome::DrawAgreed));

        // The game's over: a rematch offered both ways starts one, with the sides swapped.
        let _ = Chess.update(&mut state, Msg::OfferRematch);
        let _ = Chess.update(&mut state, Msg::Heard(generation, Some(Message::OfferRematch)));
        assert_eq!(state.mode, Mode::Network { you: Color::Black });
        assert!(state.game.moves().is_empty() && state.game.outcome().is_none());
        assert!(state.turned, "Black at the bottom");
    }

    #[tokio::test]
    async fn a_rematch_offered_is_asked_about_and_a_no_is_said() {
        let (mut state, _far) = playing(Color::Black).await;
        let generation = state.generation;
        let _ = Chess.update(&mut state, Msg::Heard(generation, Some(Message::Resign)));
        assert_eq!(state.game.outcome(), Some(Outcome::Resigned { winner: Color::Black }));
        let _ = Chess.update(&mut state, Msg::Heard(generation, Some(Message::OfferRematch)));
        assert!(state.opponent.as_ref().unwrap().offers_rematch);
        let _ = Chess.update(&mut state, Msg::AnswerRematch(true));
        assert_eq!(state.mode, Mode::Network { you: Color::White });
        // Declined, the button says so and can't be pressed again.
        let _ = Chess.update(&mut state, Msg::Heard(generation, Some(Message::Resign)));
        let _ = Chess.update(&mut state, Msg::OfferRematch);
        let _ = Chess.update(&mut state, Msg::Heard(generation, Some(Message::DeclineRematch)));
        let opponent = state.opponent.as_ref().unwrap();
        assert!(opponent.declined_rematch && !opponent.offered_rematch);
    }
}

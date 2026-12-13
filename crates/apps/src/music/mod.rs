//! Music: the tracks in `Music/` on the user store, by artist, album and song, played to the
//! sound output, which is paired headphones or a speaker. The library is read from the tags,
//! kept in a database of the app's own and brought up to date in the background
//! ([`library`]). What plays is a queue, in order or shuffled, which can repeat; a track
//! decodes in a thread of the app's own ([`player`]), into the output's ring, and the next one
//! follows when it ends, on the same output if it's at the same rate.
//!
//! The progress bar moves in steps, a 40th of the track each, and the page is drawn again only
//! when it does: a running clock would refresh the panel every second.

mod cover;
mod library;
mod player;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dwindle_api::changes::Change;
use dwindle_api::power::{self, Hold};
use dwindle_api::sound::{self, Output, Status};
use dwindle_api::system::{self, Request};
use dwindle_api::store;
use dwindle_ui::component::{Component, Phase, Task, Update, component};
use dwindle_ui::surface::Surface;
use dwindle_ui::text::TextStyle;
use dwindle_ui::theme;
use dwindle_ui::widget::Keyed;
use dwindle_ui::widgets::{Align, Dialog, Icon, Track as GridTrack, button, column, context_menu, dialog, expand, grid, icon_button, image_view, list_item, modal, panel, progress_bar, row, scroll, space, tabs, text, text_input, turns};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::oneshot;

use self::library::{FOLDER, Index, Playlist, Track};
use self::player::Ending;

/// Steps of the progress bar.
const STEPS: u32 = 40;
/// How big the cover is on the page of what's playing.
const COVER: i32 = 520;
/// Into a track by more than this, going back starts it again rather than going to the one
/// before.
const RESTART_AFTER: f64 = 3.0;

#[derive(Clone, Copy, PartialEq)]
enum Repeat {
    Off,
    All,
    One,
}

/// A page of the app; the library is under them all.
#[derive(Clone, PartialEq)]
enum View {
    Library,
    /// Places in [`Index::artists`] and [`Index::albums`].
    Artist(usize),
    Album(usize),
    Playing,
    Queue,
    /// A playlist, by its id.
    Playlist(i64),
    /// Naming a playlist: [`State::naming`] says which.
    Name,
    /// Choosing a playlist to add [`State::adding`] to.
    AddTo,
}

/// What a name's being given to.
#[derive(Clone, PartialEq)]
enum Naming {
    /// A new playlist, with this track in it to start with if there's one.
    New(Option<String>),
    Rename(i64),
}

/// A track playing: the output it plays to, at its rate, how to stop its decoding, and where
/// in the output it starts.
struct Playing {
    output: Arc<Output>,
    rate: u32,
    stop: Arc<AtomicBool>,
    /// The decoding has stopped, and writes nothing more.
    finished: Arc<AtomicBool>,
    /// Frames written to the output before this track's first.
    base: u64,
    /// Where in the track it started, in seconds.
    from: u32,
}

impl Playing {
    /// How far into the track the output has played, in seconds.
    fn position(&self) -> f64 {
        let played = self.output.played().saturating_sub(self.base);
        f64::from(self.from) + played as f64 / f64::from(self.rate.max(1))
    }
}

struct State {
    index: Option<Arc<Index>>,
    /// The store's there to read from; it isn't while a computer has it.
    store: bool,
    stack: Vec<View>,
    tab: usize,
    /// What's playing and what's to come, and where in it we are.
    queue: Vec<Track>,
    at: Option<usize>,
    /// The queue as it was before shuffling, to go back to.
    unshuffled: Option<Vec<Track>>,
    repeat: Repeat,
    playing: Option<Playing>,
    paused: bool,
    /// A track's being opened to play, for this turn: from [`Music::start`] until it's
    /// [`Msg::Started`].
    starting: bool,
    /// While a track plays and isn't paused, from the moment it's asked for, through the
    /// opening of each next one: the system runs on through the power button, which locks the
    /// screen instead of sleeping.
    running: Option<Hold>,
    /// Something to say under the title: why playing stopped.
    note: Option<String>,
    /// Counts tracks started, so that word of an old one's end can be told apart.
    turn: u64,
    /// Why there's no sound output, if there isn't one.
    unavailable: Option<String>,
    /// The cover of the album playing, by [`album_key`], once it's been looked for.
    cover: Option<(String, Option<Arc<Surface>>)>,
    playlists: Arc<Vec<Playlist>>,
    /// A track to add to a playlist, while choosing which: its place in [`Index::tracks`].
    adding: Option<usize>,
    /// A playlist being named, and the name so far.
    naming: Option<(Naming, String)>,
    /// A playlist to delete, while asking.
    deleting: Option<i64>,
}

impl Default for State {
    fn default() -> State {
        State {
            index: None,
            store: true,
            stack: vec![View::Library],
            tab: 0,
            queue: Vec::new(),
            at: None,
            unshuffled: None,
            repeat: Repeat::Off,
            playing: None,
            paused: false,
            starting: false,
            running: None,
            note: None,
            turn: 0,
            unavailable: None,
            cover: None,
            playlists: Arc::default(),
            adding: None,
            naming: None,
            deleting: None,
        }
    }
}

impl State {
    fn current(&self) -> Option<&Track> {
        self.at.and_then(|i| self.queue.get(i))
    }

    /// How far through the current track, in steps of the progress bar.
    fn steps(&self) -> u32 {
        let (Some(track), Some(playing)) = (self.current(), &self.playing) else { return 0 };
        if track.seconds == 0 {
            return 0;
        }
        ((playing.position() / f64::from(track.seconds) * f64::from(STEPS)) as u32).min(STEPS)
    }

    fn tracks(&self, places: &[usize]) -> Vec<Track> {
        self.index.as_ref().map(|i| places.iter().filter_map(|&p| i.tracks.get(p).cloned()).collect()).unwrap_or_default()
    }
}

type Done = Arc<Mutex<Option<oneshot::Receiver<Ending>>>>;

#[derive(Clone)]
enum Msg {
    /// The library as the database has it, and then as a scan of the store left it.
    Loaded(Result<Arc<Index>, String>),
    Scanned(Result<Arc<Index>, String>),
    Changed(Change),
    Tab(usize),
    Open(View),
    Back,
    /// These tracks, from this one: places in [`Index::tracks`].
    Play(Vec<usize>, usize),
    Shuffle(Vec<usize>),
    PlayNext(usize),
    AddToQueue(usize),
    /// A track's output is ready and its decoding under way, or why not.
    Started(u64, Result<(Arc<Output>, u32, Arc<AtomicBool>, Arc<AtomicBool>, u64, u32, Done), String>),
    Ended(u64, Ending),
    Toggle,
    Next,
    Previous,
    /// Somewhere else in the track, in steps of the progress bar.
    Seek(u32),
    ToggleShuffle,
    CycleRepeat,
    /// The last track has played out.
    Stopped(u64),
    /// Time for the progress bar to move on, if the track's the same one.
    Tick(u64),
    /// An album's cover, looked for: by [`album_key`].
    Cover(String, Option<Arc<Surface>>),
    /// The playlists as the database has them now, or why not.
    Playlists(Result<Arc<Vec<Playlist>>, String>),
    AddToPlaylist(usize),
    ToPlaylist(i64),
    NewPlaylist,
    RenamePlaylist(i64),
    Name(String),
    SaveName,
    DeletePlaylist(i64),
    Deleted(i64),
    /// Out of the playlist: the track at that place in it.
    RemoveEntry(i64, i64),
    Dismiss,
    Failed(String),
}

struct Music;

/// Does `change` to the playlists, and reads them back.
fn playlists_after(change: impl FnOnce(&mut rusqlite::Connection) -> rusqlite::Result<()> + Send + 'static) -> Task<Msg> {
    Task::future(async move {
        let done = tokio::task::spawn_blocking(move || {
            let mut db = library::open(&system::data_dir())?;
            change(&mut db)?;
            library::playlists(&db)
        });
        Msg::Playlists(match done.await {
            Ok(Ok(lists)) => Ok(Arc::new(lists)),
            Ok(Err(e)) => Err(e.to_string()),
            Err(e) => Err(e.to_string()),
        })
    })
}

/// The library as the database has it, without looking at the store.
fn load() -> Task<Msg> {
    Task::future(async {
        let loaded = tokio::task::spawn_blocking(|| {
            let db = library::open(&system::data_dir()).map_err(|e| e.to_string())?;
            Ok(Arc::new(Index::new(library::tracks(&db).map_err(|e| e.to_string())?)))
        });
        Msg::Loaded(loaded.await.unwrap_or_else(|e| Err(e.to_string())))
    })
}

/// The library brought up to date with the store.
fn scan() -> Task<Msg> {
    Task::future(async {
        let scanned = tokio::task::spawn_blocking(|| {
            let Some(store) = store::path() else { return Err("no store".to_owned()) };
            let mut db = library::open(&system::data_dir()).map_err(|e| e.to_string())?;
            let root = store.join(FOLDER);
            if root.is_dir() {
                let scanned = library::scan(&mut db, &root).map_err(|e| e.to_string())?;
                if scanned != library::Scanned::default() {
                    eprintln!("library: {} tracks added, {} changed, {} gone", scanned.added, scanned.changed, scanned.removed);
                }
            }
            Ok(Arc::new(Index::new(library::tracks(&db).map_err(|e| e.to_string())?)))
        });
        Msg::Scanned(scanned.await.unwrap_or_else(|e| Err(e.to_string())))
    })
}

/// The next change to the sound output or the store.
fn changes() -> Task<Msg> {
    let mut changes = dwindle_api::changes::subscribe();
    Task::future(async move {
        loop {
            match changes.recv().await {
                Ok(change @ (Change::Sound | Change::Store)) => return Msg::Changed(change),
                Ok(_) => {}
                // Some went by unseen: either may have been one.
                Err(RecvError::Lagged(_)) => return Msg::Changed(Change::Store),
                Err(RecvError::Closed) => std::future::pending::<()>().await,
            }
        }
    })
}

/// Which album a track's on, for its cover.
fn album_key(track: &Track) -> String {
    format!("{}\n{}", track.album_artist, track.album)
}

/// The cover for `track`'s album, unless it's the one there is.
fn look_for_cover(state: &mut State) -> Task<Msg> {
    let Some(track) = state.current().cloned() else { return Task::none() };
    let key = album_key(&track);
    if state.cover.as_ref().is_some_and(|(k, _)| *k == key) {
        return Task::none();
    }
    state.cover = Some((key.clone(), None));
    let Some(store) = store::path() else { return Task::none() };
    let file = track.file(&store);
    Task::future(async move { Msg::Cover(key, tokio::task::spawn_blocking(move || cover::cover(&file, COVER)).await.ok().flatten()) })
}

/// A shuffled copy of `tracks`.
fn shuffled<T>(mut tracks: Vec<T>) -> Vec<T> {
    let mut seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64) | 1;
    for i in (1..tracks.len()).rev() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        tracks.swap(i, (seed % (i as u64 + 1)) as usize);
    }
    tracks
}

impl Music {
    /// Starts track `at` of the queue `from` seconds in, on the output that's playing if it's
    /// at the same rate and still there. `drain` lets the rest of the previous track play out
    /// first, where the output can't be kept.
    fn start(state: &mut State, at: usize, from: u32, drain: bool) -> Task<Msg> {
        let Some(track) = state.queue.get(at).cloned() else { return Task::none() };
        let Some(store) = store::path() else {
            state.note = Some("A computer has the user store.".into());
            return Task::none();
        };
        state.turn += 1;
        state.at = Some(at);
        state.starting = true;
        let was_paused = std::mem::take(&mut state.paused);
        state.note = None;
        let previous = state.playing.take();
        if let Some(previous) = &previous {
            previous.stop.store(true, Ordering::SeqCst);
        }
        let turn = state.turn;
        let file = track.file(&store);
        Task::future(async move {
            let opened = match tokio::task::spawn_blocking(move || player::open(&file)).await {
                Ok(Ok(opened)) => opened,
                Ok(Err(e)) => return Msg::Started(turn, Err(format!("{}: {e}", track.title))),
                Err(e) => return Msg::Started(turn, Err(e.to_string())),
            };
            let rate = opened.rate;
            let output = match previous {
                Some(p) if p.rate == rate && p.output.status() != Status::Ended => {
                    // Skipped to: the rest of the last track goes, once its decoding has
                    // written its last, rather than play first. One that ended runs on into
                    // this one.
                    if !drain {
                        for _ in 0..100 {
                            if p.finished.load(Ordering::SeqCst) {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                        if let Err(e) = p.output.flush().await {
                            return Msg::Started(turn, Err(e.to_string()));
                        }
                    }
                    if was_paused && let Err(e) = p.output.resume().await {
                        return Msg::Started(turn, Err(e.to_string()));
                    }
                    p.output
                }
                previous => {
                    if let Some(p) = previous {
                        if drain && p.output.status() != Status::Ended {
                            let _ = p.output.drain().await;
                        }
                        drop(p);
                    }
                    match sound::open(rate).await {
                        Ok(output) => Arc::new(output),
                        Err(e) => return Msg::Started(turn, Err(e.to_string())),
                    }
                }
            };
            let base = output.written();
            let (stop, finished) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
            let (done, ended) = oneshot::channel();
            let (thread_output, thread_stop, thread_finished) = (output.clone(), stop.clone(), finished.clone());
            std::thread::spawn(move || {
                let ending = player::decode(opened, from, &thread_output, &thread_stop);
                thread_finished.store(true, Ordering::SeqCst);
                let _ = done.send(ending);
            });
            Msg::Started(turn, Ok((output, rate, stop, finished, base, from, Arc::new(Mutex::new(Some(ended))))))
        })
    }

    /// The track after the current one, as repeating has it.
    fn next(state: &State) -> Option<usize> {
        let at = state.at?;
        if at + 1 < state.queue.len() {
            Some(at + 1)
        } else {
            (state.repeat == Repeat::All && !state.queue.is_empty()).then_some(0)
        }
    }

    /// When the progress bar is next to move: a tick then.
    fn tick(state: &State) -> Task<Msg> {
        let (Some(track), Some(playing)) = (state.current(), &state.playing) else { return Task::none() };
        if state.paused || track.seconds == 0 {
            return Task::none();
        }
        let step = f64::from(track.seconds) / f64::from(STEPS);
        let position = playing.position();
        let wait = ((position / step).floor() + 1.0) * step - position;
        let turn = state.turn;
        Task::future(async move {
            tokio::time::sleep(Duration::from_secs_f64(wait.max(0.5))).await;
            Msg::Tick(turn)
        })
    }

    fn play(state: &mut State, queue: Vec<Track>, at: usize) -> Task<Msg> {
        state.queue = queue;
        state.unshuffled = None;
        Music::start(state, at, 0, false)
    }
}

impl Component for Music {
    type State = State;
    type Msg = Msg;
    type Out = Request;

    fn mount(&self, state: &mut State) -> Task<Msg> {
        state.unavailable = sound::unavailable();
        Task::batch([load(), changes(), playlists_after(|_| Ok(()))])
    }

    fn phase(&self, _: &mut State, phase: Phase) -> Update<Msg, Request> {
        // Music may have been put on the store meanwhile.
        if phase == Phase::Shown {
            return Update::task(scan());
        }
        Update::none()
    }

    fn update(&self, state: &mut State, msg: Msg) -> Update<Msg, Request> {
        let update = self.handle(state, msg);
        let playing = (state.playing.is_some() || state.starting) && !state.paused;
        if playing != state.running.is_some() {
            state.running = playing.then(|| power::hold("music").keep_running());
        }
        update
    }

    fn view(&self, state: &State) -> Element {
        self.screen(state)
    }
}

impl Music {
    fn handle(&self, state: &mut State, msg: Msg) -> Update<Msg, Request> {
        match msg {
            Msg::Loaded(result) => {
                match result {
                    Ok(index) => state.index = Some(index),
                    Err(e) => state.note = Some(format!("The library: {e}")),
                }
                return Update::task(scan());
            }
            Msg::Scanned(result) => match result {
                Ok(index) => {
                    state.store = true;
                    state.index = Some(index);
                }
                Err(e) if e == "no store" => state.store = false,
                Err(e) => state.note = Some(format!("Looking for music: {e}")),
            },
            Msg::Changed(change) => {
                let next = changes();
                return Update::task(match change {
                    Change::Store => Task::batch([scan(), next]),
                    _ => {
                        state.unavailable = sound::unavailable();
                        next
                    }
                });
            }
            Msg::Tab(tab) => state.tab = tab,
            Msg::Open(view) => state.stack.push(view),
            Msg::Back => {
                if state.stack.len() > 1 {
                    match state.stack.pop() {
                        Some(View::Name) => state.naming = None,
                        Some(View::AddTo) => state.adding = None,
                        _ => {}
                    }
                }
            }
            Msg::Play(places, at) => {
                let queue = state.tracks(&places);
                return Update::task(Music::play(state, queue, at));
            }
            Msg::Shuffle(places) => {
                let ordered = state.tracks(&places);
                state.queue = shuffled(ordered.clone());
                state.unshuffled = Some(ordered);
                return Update::task(Music::start(state, 0, 0, false));
            }
            Msg::PlayNext(place) => {
                let track = state.tracks(&[place]);
                match state.at {
                    Some(at) => {
                        state.queue.splice(at + 1..at + 1, track);
                    }
                    None => return Update::task(Music::play(state, track, 0)),
                }
            }
            Msg::AddToQueue(place) => {
                let track = state.tracks(&[place]);
                if state.at.is_none() {
                    return Update::task(Music::play(state, track, 0));
                }
                state.queue.extend(track);
            }
            Msg::Started(turn, result) if turn == state.turn => {
                state.starting = false;
                match result {
                    Ok((output, rate, stop, finished, base, from, done)) => {
                        state.playing = Some(Playing { output, rate, stop, finished, base, from });
                        let ended = Task::future(async move {
                            let ended = done.lock().unwrap_or_else(|e| e.into_inner()).take();
                            let ending = match ended {
                                Some(ended) => ended.await.unwrap_or(Ending::Stopped),
                                None => Ending::Stopped,
                            };
                            Msg::Ended(turn, ending)
                        });
                        return Update::task(Task::batch([ended, Music::tick(state), look_for_cover(state)]));
                    }
                    Err(e) => {
                        state.at = None;
                        state.note = Some(e);
                    }
                }
            }
            Msg::Started(..) => {}
            Msg::Ended(turn, ending) if turn == state.turn => match ending {
                Ending::Done => {
                    let at = state.at.unwrap_or(0);
                    if state.repeat == Repeat::One {
                        return Update::task(Music::start(state, at, 0, true));
                    }
                    match Music::next(state) {
                        Some(next) => return Update::task(Music::start(state, next, 0, true)),
                        None => {
                            let output = state.playing.as_ref().map(|p| p.output.clone());
                            return Update::task(Task::future(async move {
                                if let Some(output) = output {
                                    let _ = output.drain().await;
                                }
                                Msg::Stopped(turn)
                            }));
                        }
                    }
                }
                Ending::Stopped => {}
                Ending::OutputGone => {
                    state.playing = None;
                    state.paused = false;
                    state.note = Some("The headphones went away.".into());
                }
                Ending::Failed(e) => {
                    // Nothing plays on: left set, the player would keep Music's hold, and the
                    // system running, for good.
                    state.playing = None;
                    state.paused = false;
                    let title = state.current().map(|t| t.title.clone());
                    state.note = Some(match title {
                        Some(title) => format!("{title}: {e}"),
                        None => e,
                    });
                }
            },
            Msg::Ended(..) => {}
            Msg::Stopped(turn) if turn == state.turn => {
                state.playing = None;
                state.at = None;
            }
            Msg::Stopped(_) => {}
            Msg::Tick(turn) if turn == state.turn => return Update::task(Music::tick(state)),
            Msg::Tick(_) => {}
            Msg::Playlists(Ok(lists)) => state.playlists = lists,
            Msg::Playlists(Err(e)) => state.note = Some(format!("Playlists: {e}")),
            Msg::AddToPlaylist(place) => {
                state.adding = Some(place);
                state.stack.push(View::AddTo);
            }
            Msg::ToPlaylist(id) => {
                state.stack.retain(|v| *v != View::AddTo);
                let Some(path) = state.adding.take().and_then(|p| state.index.as_ref()?.tracks.get(p).map(|t| t.path.clone())) else { return Update::none() };
                return Update::task(playlists_after(move |db| library::add(db, id, &path)));
            }
            Msg::NewPlaylist => {
                // From choosing one to add to: naming takes its place, and Back goes to where the
                // track was.
                state.stack.retain(|v| *v != View::AddTo);
                let path = state.adding.take().and_then(|p| state.index.as_ref()?.tracks.get(p).map(|t| t.path.clone()));
                state.naming = Some((Naming::New(path), String::new()));
                state.stack.push(View::Name);
            }
            Msg::RenamePlaylist(id) => {
                let name = state.playlists.iter().find(|l| l.id == id).map(|l| l.name.clone()).unwrap_or_default();
                state.naming = Some((Naming::Rename(id), name));
                state.stack.push(View::Name);
            }
            Msg::Name(name) => {
                if let Some((_, text)) = &mut state.naming {
                    *text = name;
                }
            }
            Msg::SaveName => {
                let Some((naming, name)) = state.naming.take() else { return Update::none() };
                let name = name.trim().to_owned();
                if state.stack.last() == Some(&View::Name) {
                    state.stack.pop();
                }
                if name.is_empty() {
                    return Update::none();
                }
                return Update::task(match naming {
                    Naming::New(path) => playlists_after(move |db| library::create(db, &name, &path.into_iter().collect::<Vec<_>>()).map(drop)),
                    Naming::Rename(id) => playlists_after(move |db| library::rename(db, id, &name)),
                });
            }
            Msg::DeletePlaylist(id) => state.deleting = Some(id),
            Msg::Deleted(id) => {
                state.deleting = None;
                state.stack.retain(|v| *v != View::Playlist(id));
                return Update::task(playlists_after(move |db| library::delete(db, id)));
            }
            Msg::RemoveEntry(id, position) => return Update::task(playlists_after(move |db| library::remove(db, id, position))),
            Msg::Dismiss => state.deleting = None,
            Msg::Cover(key, surface) => {
                if state.cover.as_ref().is_some_and(|(k, _)| *k == key) {
                    state.cover = Some((key, surface));
                }
            }
            Msg::Toggle => match (&state.playing, state.at) {
                (Some(playing), _) => {
                    let (output, pause) = (playing.output.clone(), !state.paused);
                    state.paused = pause;
                    let tick = if pause { Task::none() } else { Music::tick(state) };
                    let toggled = Task::future(async move {
                        let result = if pause { output.pause().await } else { output.resume().await };
                        match result {
                            Ok(()) => Msg::Failed(String::new()),
                            Err(e) => Msg::Failed(e.to_string()),
                        }
                    });
                    return Update::task(Task::batch([toggled, tick]));
                }
                (None, Some(at)) => return Update::task(Music::start(state, at, 0, false)),
                (None, None) => {
                    let all = state.index.as_ref().map(|i| i.songs.clone()).unwrap_or_default();
                    let queue = state.tracks(&all);
                    return Update::task(Music::play(state, queue, 0));
                }
            },
            Msg::Next => {
                if let Some(next) = Music::next(state) {
                    return Update::task(Music::start(state, next, 0, false));
                }
            }
            Msg::Previous => {
                let into = state.playing.as_ref().map_or(0.0, Playing::position);
                if let Some(at) = state.at {
                    let to = if into > RESTART_AFTER || at == 0 && state.repeat != Repeat::All {
                        at
                    } else {
                        at.checked_sub(1).unwrap_or(state.queue.len().saturating_sub(1))
                    };
                    return Update::task(Music::start(state, to, 0, false));
                }
            }
            Msg::Seek(step) => {
                if let (Some(at), Some(seconds)) = (state.at, state.current().map(|t| t.seconds)) {
                    let from = seconds * step.min(STEPS - 1) / STEPS;
                    return Update::task(Music::start(state, at, from, false));
                }
            }
            Msg::ToggleShuffle => match state.unshuffled.take() {
                // Back to the order it was in, at the same track.
                Some(ordered) => {
                    let path = state.current().map(|t| t.path.clone());
                    state.at = path.and_then(|p| ordered.iter().position(|t| t.path == p)).or(state.at.map(|_| 0));
                    state.queue = ordered;
                }
                None => {
                    state.unshuffled = Some(state.queue.clone());
                    match state.at {
                        // The one playing first, the rest after it in any order.
                        Some(at) => {
                            let current = state.queue.remove(at);
                            let rest = shuffled(std::mem::take(&mut state.queue));
                            state.queue = std::iter::once(current).chain(rest).collect();
                            state.at = Some(0);
                        }
                        None => state.queue = shuffled(std::mem::take(&mut state.queue)),
                    }
                }
            },
            Msg::CycleRepeat => {
                state.repeat = match state.repeat {
                    Repeat::Off => Repeat::All,
                    Repeat::All => Repeat::One,
                    Repeat::One => Repeat::Off,
                }
            }
            Msg::Failed(e) => {
                if !e.is_empty() {
                    state.note = Some(e);
                }
            }
        }
        Update::none()
    }

    fn screen(&self, state: &State) -> Element {
        let view = state.stack.last().cloned().unwrap_or(View::Library);
        let Some(index) = state.index.clone().filter(|_| state.store) else {
            let words = if state.store { "Looking for music…".to_owned() } else { "A computer is using the user store over USB. Eject the drive on the computer to play music.".to_owned() };
            return with_bar(state, column([text("Music").style(theme::title()).into(), text(words).into()]).spacing(theme::SPACE_M).into());
        };
        let page = match view {
            View::Playing => playing(state),
            View::Library => with_bar(state, library_page(state, &index)),
            View::Artist(i) if i < index.artists.len() => with_bar(state, artist_page(state, &index, i)),
            View::Album(i) if i < index.albums.len() => with_bar(state, album_page(state, &index, i)),
            View::Queue => with_bar(state, queue_page(state)),
            View::Playlist(id) if state.playlists.iter().any(|l| l.id == id) => with_bar(state, playlist_page(state, &index, id)),
            View::Name => name_page(state),
            View::AddTo if state.adding.is_some() => with_bar(state, add_to_page(state, &index)),
            // The library changed under it: the page is no more.
            _ => with_bar(state, library_page(state, &index)),
        };
        modal(page, asking(state)).into()
    }
}

type Element = dwindle_ui::widget::Element<Msg>;

fn minutes(seconds: u32) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn songs(n: usize) -> String {
    if n == 1 { "1 song".to_owned() } else { format!("{n} songs") }
}

/// A page's title, with a way back.
fn header(title: impl Into<String>) -> Element {
    row([icon_button(Icon::Back).on_press(Msg::Back).into(), expand(text(title).style(theme::title()).lines(1)).into()]).spacing(theme::SPACE_M).align(Align::Center).into()
}

/// Play and Shuffle for a list of tracks.
fn play_buttons(places: Vec<usize>) -> Element {
    row([button("Play").primary().on_press(Msg::Play(places.clone(), 0)).into(), button("Shuffle").on_press(Msg::Shuffle(places)).into()]).spacing(theme::SPACE_M).into()
}

/// A track's row in a list of them: what it's called, the detail asked for, and how long it
/// is. Tapping it plays the list from there; holding it offers the rest.
fn track_row(state: &State, index: &Index, list: &[usize], i: usize, numbered: bool, detail: &str) -> Element {
    track_row_in(state, index, list, i, numbered, detail, None)
}

/// [`track_row`], in a playlist: holding it offers to take it out, by its place in the list.
fn track_row_in(state: &State, index: &Index, list: &[usize], i: usize, numbered: bool, detail: &str, entry: Option<(i64, i64)>) -> Element {
    let place = list[i];
    let track = &index.tracks[place];
    let title = if numbered && track.number > 0 { format!("{}. {}", track.number, track.title) } else { track.title.clone() };
    let icon = if state.current().is_some_and(|c| c.path == track.path) { Icon::Volume } else { Icon::Music };
    let length = if track.seconds > 0 { minutes(track.seconds) } else { String::new() };
    let detail = match (detail.is_empty(), length.is_empty()) {
        (true, _) => length,
        (false, true) => detail.to_owned(),
        (false, false) => format!("{detail} · {length}"),
    };
    let item = list_item(title).icon(icon).detail(detail).on_press(Msg::Play(list.to_vec(), i));
    let album = index.albums.iter().position(|a| a.tracks.contains(&place));
    let artist = index.artists.iter().position(|a| a.name == track.album_artist);
    let mut menu = context_menu(item).item("Play next", Msg::PlayNext(place)).item("Add to the queue", Msg::AddToQueue(place)).item("Add to a playlist…", Msg::AddToPlaylist(place));
    if let Some((id, position)) = entry {
        menu = menu.item("Remove from this playlist", Msg::RemoveEntry(id, position));
    }
    if let Some(album) = album {
        menu = menu.item(format!("Go to {}", track.album), Msg::Open(View::Album(album)));
    }
    if let Some(artist) = artist {
        menu = menu.item(format!("Go to {}", track.album_artist), Msg::Open(View::Artist(artist)));
    }
    menu.key(format!("{i}-{}", track.path))
}

fn library_page(state: &State, index: &Index) -> Element {
    let list: Vec<Element> = match state.tab {
        0 => index
            .artists
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let albums = if a.albums.len() == 1 { "1 album".to_owned() } else { format!("{} albums", a.albums.len()) };
                list_item(a.name.clone()).icon(Icon::Microphone).detail(format!("{albums}, {}", songs(a.songs))).on_press(Msg::Open(View::Artist(i))).key(a.name.clone())
            })
            .collect(),
        1 => index
            .albums
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let detail = if a.year > 0 { format!("{} · {}", a.artist, a.year) } else { a.artist.clone() };
                list_item(a.title.clone()).icon(Icon::Disc).detail(detail).on_press(Msg::Open(View::Album(i))).key(format!("{}/{}", a.artist, a.title))
            })
            .collect(),
        2 => (0..index.songs.len()).map(|i| track_row(state, index, &index.songs, i, false, &index.tracks[index.songs[i]].artist)).collect(),
        _ => {
            let mut rows: Vec<Element> = vec![list_item("New playlist").icon(Icon::PlaylistAdd).on_press(Msg::NewPlaylist).key("new")];
            rows.extend(state.playlists.iter().map(|l| {
                let present = l.entries.iter().filter(|(_, p)| index.by_path.contains_key(p)).count();
                let item = list_item(l.name.clone()).icon(Icon::Playlist).detail(songs(present)).on_press(Msg::Open(View::Playlist(l.id)));
                context_menu(item).item("Rename…", Msg::RenamePlaylist(l.id)).item("Delete", Msg::DeletePlaylist(l.id)).key(format!("list-{}", l.id))
            }));
            rows
        }
    };
    let body: Element = if index.tracks.is_empty() && state.tab < 3 {
        text(format!("There's no music in {FOLDER} on the user store yet: MP3, FLAC, Ogg Vorbis, AAC or WAV, in a folder for each album.")).into()
    } else {
        expand(scroll(column(list))).into()
    };
    column([
        row([text("Music").style(theme::title()).into(), expand(space(0, 0)).into(), icon_button(Icon::Shuffle).enabled(!index.songs.is_empty()).on_press(Msg::Shuffle(index.songs.clone())).into()]).align(Align::Center).into(),
        tabs(["Artists", "Albums", "Songs", "Playlists"], state.tab).on_select(Msg::Tab).into(),
        body,
    ])
    .spacing(theme::SPACE_M)
    .align(Align::Stretch)
    .into()
}

fn artist_page(_: &State, index: &Index, i: usize) -> Element {
    let artist = &index.artists[i];
    let mut items: Vec<Element> = vec![play_buttons(index.artist_tracks(artist))];
    items.extend(artist.albums.iter().map(|&a| {
        let album = &index.albums[a];
        let detail = if album.year > 0 { format!("{} · {}", album.year, songs(album.tracks.len())) } else { songs(album.tracks.len()) };
        list_item(album.title.clone()).icon(Icon::Disc).detail(detail).on_press(Msg::Open(View::Album(a))).key(album.title.clone())
    }));
    column([header(artist.name.clone()), expand(scroll(column(items).spacing(theme::SPACE_S))).into()]).spacing(theme::SPACE_M).align(Align::Stretch).into()
}

fn album_page(state: &State, index: &Index, i: usize) -> Element {
    let album = &index.albums[i];
    let mut about = vec![album.artist.clone()];
    if album.year > 0 {
        about.push(album.year.to_string());
    }
    let seconds = album.seconds(index);
    about.push(if seconds > 0 { format!("{}, {} min", songs(album.tracks.len()), seconds / 60) } else { songs(album.tracks.len()) });
    let mut items: Vec<Element> = vec![text(about.join(" · ")).into(), play_buttons(album.tracks.clone())];
    items.extend((0..album.tracks.len()).map(|t| track_row(state, index, &album.tracks, t, true, "")));
    column([header(album.title.clone()), expand(scroll(column(items).spacing(theme::SPACE_S))).into()]).spacing(theme::SPACE_M).align(Align::Stretch).into()
}

fn playlist_page(state: &State, index: &Index, id: i64) -> Element {
    let Some(list) = state.playlists.iter().find(|l| l.id == id) else { return column([]).into() };
    // Tracks that are gone from the store stay in the playlist, not shown, in case they come back.
    let entries: Vec<(i64, usize)> = list.entries.iter().filter_map(|(position, path)| Some((*position, *index.by_path.get(path)?))).collect();
    let places: Vec<usize> = entries.iter().map(|(_, p)| *p).collect();
    let mut items: Vec<Element> = vec![if places.is_empty() {
        text("Nothing in it yet. Hold a song anywhere in the library to add it.").into()
    } else {
        play_buttons(places.clone())
    }];
    items.extend((0..places.len()).map(|t| {
        let artist = index.tracks[places[t]].artist.clone();
        track_row_in(state, index, &places, t, false, &artist, Some((id, entries[t].0)))
    }));
    column([header(list.name.clone()), expand(scroll(column(items).spacing(theme::SPACE_S))).into()]).spacing(theme::SPACE_M).align(Align::Stretch).into()
}

/// Naming a playlist, new or not, with the keyboard up under it.
fn name_page(state: &State) -> Element {
    let (naming, name) = state.naming.clone().unwrap_or((Naming::New(None), String::new()));
    let (title, save) = match naming {
        Naming::New(_) => ("New playlist", "Create"),
        Naming::Rename(_) => ("Rename the playlist", "Save"),
    };
    column([
        header(title),
        text_input(&name).placeholder("Name").on_change(Msg::Name).on_submit(Msg::SaveName).into(),
        row([button(save).primary().enabled(!name.trim().is_empty()).on_press(Msg::SaveName).into(), button("Cancel").on_press(Msg::Back).into()]).spacing(theme::SPACE_M).into(),
    ])
    .spacing(theme::SPACE_M)
    .padding(theme::SPACE_M)
    .align(Align::Stretch)
    .into()
}

/// Choosing a playlist to add a track to, as many as there are, or a new one for it.
fn add_to_page(state: &State, index: &Index) -> Element {
    let title = state.adding.and_then(|p| index.tracks.get(p)).map_or(String::new(), |t| t.title.clone());
    let mut rows: Vec<Element> = vec![list_item("New playlist…").icon(Icon::PlaylistAdd).on_press(Msg::NewPlaylist).key("new")];
    rows.extend(state.playlists.iter().map(|l| list_item(l.name.clone()).icon(Icon::Playlist).detail(songs(l.entries.len())).on_press(Msg::ToPlaylist(l.id)).key(format!("list-{}", l.id))));
    column([header("Add to a playlist"), text(format!("Which playlist to add {title} to:")).lines(1).into(), expand(scroll(column(rows))).into()])
        .spacing(theme::SPACE_M)
        .align(Align::Stretch)
        .into()
}

/// A question over the page: whether to delete a playlist.
fn asking(state: &State) -> Option<Dialog<Msg>> {
    let id = state.deleting?;
    let name = state.playlists.iter().find(|l| l.id == id).map_or(String::new(), |l| l.name.clone());
    Some(dialog(format!("Delete the playlist {name}? The songs in it stay in the library.")).title("Delete").button("Keep", Msg::Dismiss).primary("Delete", Msg::Deleted(id)))
}

fn queue_page(state: &State) -> Element {
    let from = state.at.unwrap_or(0);
    let items: Vec<Element> = state
        .queue
        .iter()
        .enumerate()
        .skip(from)
        .map(|(i, t)| {
            let icon = if Some(i) == state.at { Icon::Volume } else { Icon::Music };
            list_item(t.title.clone()).icon(icon).detail(t.artist.clone()).key(format!("{i}-{}", t.path))
        })
        .collect();
    column([header("Up next"), expand(scroll(column(items))).into()]).spacing(theme::SPACE_M).align(Align::Stretch).into()
}

/// The progress bar on the page of what's playing, touched to go somewhere else in the track.
fn progress(state: &State) -> Element {
    progress_bar(state.steps(), STEPS).on_seek(Msg::Seek).into()
}

/// The times either side of the bar, which change only as the bar does.
fn times(state: &State) -> Element {
    let seconds = state.current().map_or(0, |t| t.seconds);
    let shown = seconds * state.steps() / STEPS;
    let small = TextStyle { grey: theme::DARK, ..theme::small() };
    let length = if seconds > 0 { minutes(seconds) } else { String::new() };
    row([text(minutes(shown)).style(small).into(), expand(space(0, 0)).into(), text(length).style(small).into()]).into()
}

/// The page under the bar, and the bar: what's playing, the buttons for it, and how far in.
/// It's always there, the same height, so that nothing moves when playing starts.
fn with_bar(state: &State, page: Element) -> Element {
    let (title, detail) = match (state.current(), &state.note, &state.unavailable) {
        (current, Some(note), _) => (current.map_or("Can't play".to_owned(), |t| t.title.clone()), note.clone()),
        (Some(t), None, _) => (t.title.clone(), format!("{} · {}", t.artist, t.album)),
        (None, None, Some(why)) => ("No sound output".to_owned(), why.clone()),
        (None, None, None) => ("Nothing playing".to_owned(), "Tap a song to play it".to_owned()),
    };
    let playing = state.playing.is_some() && !state.paused;
    let words = list_item(title).detail(detail).alone().on_press(Msg::Open(View::Playing));
    let bar = column([
        row([
            expand(words).into(),
            icon_button(Icon::SkipBack).enabled(state.at.is_some()).on_press(Msg::Previous).into(),
            icon_button(if playing { Icon::Pause } else { Icon::Play }).on_press(Msg::Toggle).into(),
            icon_button(Icon::SkipForward).enabled(Music::next(state).is_some()).on_press(Msg::Next).into(),
        ])
        .spacing(theme::SPACE_S)
        .align(Align::Center)
        .into(),
        // Only to look at here: going somewhere in the track is on the page of what's playing.
        progress_bar(state.steps(), STEPS).into(),
    ])
    .spacing(theme::SPACE_S)
    .align(Align::Stretch);
    column([expand(page).into(), bar.into()]).spacing(theme::SPACE_M).padding(theme::SPACE_M).align(Align::Stretch).into()
}

/// What's playing, on a page of its own.
fn playing(state: &State) -> Element {
    let Some(track) = state.current() else {
        return column([header("Playing"), text("Nothing's playing. Pick something in the library.").into()]).spacing(theme::SPACE_M).padding(theme::SPACE_M).into();
    };
    let playing = state.playing.is_some() && !state.paused;
    let repeat_icon = if state.repeat == Repeat::One { Icon::RepeatOne } else { Icon::Repeat };
    let next = Music::next(state).and_then(|n| state.queue.get(n));
    let up_next = match next {
        Some(n) => list_item(format!("Up next: {}", n.title)).icon(Icon::Queue).detail(n.artist.clone()).alone().on_press(Msg::Open(View::Queue)),
        None => list_item("Nothing after this").icon(Icon::Queue).alone().on_press(Msg::Open(View::Queue)),
    };
    let mut about = format!("{} · {}", track.artist, track.album);
    if track.year > 0 {
        about.push_str(&format!(" ({})", track.year));
    }
    let detail = state.note.clone().unwrap_or(about);
    // The page buttons go to the track before and the next, as the skip buttons do.
    let page = column([
        header("Playing"),
        row([expand(space(0, 0)).into(), cover(state, track), expand(space(0, 0)).into()]).into(),
        text(track.title.clone()).style(theme::title()).lines(1).into(),
        text(detail).lines(1).into(),
        progress(state),
        times(state),
        grid(
            [GridTrack::Fr(1); 5],
            [
                icon_button(Icon::Shuffle).lit(state.unshuffled.is_some()).on_press(Msg::ToggleShuffle).into(),
                icon_button(Icon::SkipBack).on_press(Msg::Previous).into(),
                icon_button(if playing { Icon::Pause } else { Icon::Play }).lit(true).on_press(Msg::Toggle).into(),
                icon_button(Icon::SkipForward).enabled(Music::next(state).is_some()).on_press(Msg::Next).into(),
                icon_button(repeat_icon).lit(state.repeat != Repeat::Off).on_press(Msg::CycleRepeat).into(),
            ],
        )
        .spacing(theme::SPACE_M)
        .into(),
        expand(space(0, 0)).into(),
        up_next.into(),
    ])
    .spacing(theme::SPACE_M)
    .padding(theme::SPACE_M)
    .align(Align::Stretch);
    turns(page, Msg::Previous, Msg::Next).into()
}

/// The album's cover, in a square `COVER` each way whatever its shape, so that nothing under
/// it moves from one album to the next: the picture, or the album's initials where there's none.
fn cover(state: &State, track: &Track) -> Element {
    let shown = state.cover.as_ref().filter(|(k, _)| *k == album_key(track)).and_then(|(_, s)| s.clone());
    if let Some(surface) = shown {
        let (w, h) = (surface.width, surface.height);
        return column([space(COVER, (COVER - h) / 2).into(), row([space((COVER - w) / 2, 0).into(), image_view(surface).into()]).into(), space(COVER, COVER - h - (COVER - h) / 2).into()]).into();
    }
    let initials: String = track.album.split_whitespace().filter_map(|w| w.chars().next()).filter(|c| c.is_alphanumeric()).take(3).collect();
    let style = TextStyle { size: 140.0, grey: theme::PAPER, ..theme::title() };
    // 158 is the line the initials take.
    panel(column([space(COVER, (COVER - 158) / 2).into(), text(initials.to_uppercase()).style(style).into(), space(COVER, (COVER - 158) / 2).into()]).align(Align::Center)).into()
}

pub fn root() -> dwindle_ui::widget::Element<Request> {
    component(Music)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shuffling_keeps_every_track() {
        let mut out = shuffled((0..50).collect::<Vec<_>>());
        out.sort();
        assert_eq!(out, (0..50).collect::<Vec<_>>());
    }

    fn track(n: u32) -> Track {
        Track { path: format!("{n}.mp3"), title: n.to_string(), artist: "A".into(), album_artist: "A".into(), album: "B".into(), disc: 1, number: n, year: 0, seconds: 100 }
    }

    #[test]
    fn the_next_track_wraps_round_only_when_repeating_all() {
        let mut state = State { queue: vec![track(1), track(2)], at: Some(1), ..State::default() };
        assert_eq!(Music::next(&state), None);
        state.repeat = Repeat::All;
        assert_eq!(Music::next(&state), Some(0));
        state.at = Some(0);
        assert_eq!(Music::next(&state), Some(1));
    }
}

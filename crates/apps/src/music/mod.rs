//! Music: the tracks in `Music/` on the user store, played to the sound output, which is
//! paired headphones or a speaker. A track decodes in a thread of the app's own, into the
//! output's ring; the next one follows when it ends, on the same output if it's at the same
//! rate. The page doesn't change while a track plays, as a running clock would refresh the
//! panel every second: the bar at the bottom changes only when the track does.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dwindle_api::sound::{self, Output, Status};
use dwindle_api::store;
use dwindle_api::system::Request;
use dwindle_ui::component::{Component, Phase, Task, Update, component};
use dwindle_ui::text::{FontClass, TextStyle};
use dwindle_ui::theme;
use dwindle_ui::widgets::{Icon, column, expand, icon_button, list_item, row, scroll, text};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{CODEC_TYPE_NULL, DecoderOptions};
use symphonia::core::errors::Error as DecodeError;
use symphonia::core::formats::{FormatOptions, FormatReader};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use tokio::sync::oneshot;

/// The folder on the store the tracks are in.
const FOLDER: &str = "Music";
const EXTENSIONS: &[&str] = &["mp3", "flac", "ogg", "oga", "m4a", "aac", "wav"];
/// How deep into `Music/` tracks are looked for: an artist's folder, then an album's.
const DEPTH: usize = 4;
/// Frames written to the output at a time, between looks at whether to stop.
const CHUNK: usize = 2048;

#[derive(Clone, Debug, PartialEq)]
struct Track {
    path: PathBuf,
    title: String,
    /// The folders it's in, under `Music/`.
    folder: String,
}

#[derive(Clone, Debug, PartialEq)]
enum Library {
    Loading,
    /// A computer has the store.
    NoStore,
    NoFolder,
    Ready(Arc<Vec<Track>>),
}

impl Default for Library {
    fn default() -> Library {
        Library::Loading
    }
}

/// How a track's decoding ended.
#[derive(Clone, Debug, PartialEq)]
enum Ending {
    /// Every frame is in the output.
    Done,
    /// Told to stop, for another track or none.
    Stopped,
    /// The output's gone: the headphones went away.
    OutputGone,
    Failed(String),
}

/// A track playing: the output it plays to, at its rate, and how to stop its decoding.
struct Playing {
    output: Arc<Output>,
    rate: u32,
    stop: Arc<AtomicBool>,
    /// The decoding has stopped, and writes nothing more.
    finished: Arc<AtomicBool>,
}

#[derive(Default)]
struct State {
    library: Library,
    current: Option<usize>,
    playing: Option<Playing>,
    paused: bool,
    /// Something to say under the title: why playing stopped.
    note: Option<String>,
    /// Counts tracks started, so that word of an old one's end can be told apart.
    turn: u64,
    /// Why there's no sound output, if there isn't one.
    unavailable: Option<String>,
}

type Done = Arc<Mutex<Option<oneshot::Receiver<Ending>>>>;

#[derive(Clone)]
enum Msg {
    Loaded(Library),
    Play(usize),
    /// A track's output is ready and its decoding under way, or why not.
    Started(u64, Result<(Arc<Output>, u32, Arc<AtomicBool>, Arc<AtomicBool>, Done), String>),
    Ended(u64, Ending),
    Toggle,
    Next,
    Previous,
    /// The last track has played out.
    Stopped(u64),
    /// The sound output came or went.
    Output(Option<String>),
    Failed(String),
}

struct Music;

/// The tracks under `Music/` on the store, in order of their folders and names.
fn library() -> Library {
    let Some(store) = store::path() else { return Library::NoStore };
    let root = store.join(FOLDER);
    if !root.is_dir() {
        return Library::NoFolder;
    }
    let mut tracks = Vec::new();
    collect(&root, &root, DEPTH, &mut tracks);
    tracks.sort_by(|a: &Track, b: &Track| (a.folder.to_lowercase(), a.path.to_string_lossy().to_lowercase()).cmp(&(b.folder.to_lowercase(), b.path.to_string_lossy().to_lowercase())));
    Library::Ready(Arc::new(tracks))
}

fn collect(root: &Path, dir: &Path, depth: usize, out: &mut Vec<Track>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        if path.is_dir() {
            if depth > 1 {
                collect(root, &path, depth - 1, out);
            }
            continue;
        }
        let extension = path.extension().and_then(|e| e.to_str()).map(str::to_lowercase).unwrap_or_default();
        if EXTENSIONS.contains(&extension.as_str()) {
            let title = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or(name);
            let folder = dir.strip_prefix(root).map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
            out.push(Track { path, title, folder });
        }
    }
}

/// The track at `path`, opened for decoding, with its sample rate.
fn open_track(path: &Path) -> Result<(Box<dyn FormatReader>, u32, Box<dyn symphonia::core::codecs::Decoder>, u32), String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let source = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(extension) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(extension);
    }
    let probed = symphonia::default::get_probe().format(&hint, source, &FormatOptions::default(), &MetadataOptions::default()).map_err(|e| format!("can't read it: {e}"))?;
    let format = probed.format;
    let track = format.tracks().iter().find(|t| t.codec_params.codec != CODEC_TYPE_NULL).ok_or("it has no sound in it")?;
    let rate = track.codec_params.sample_rate.ok_or("it doesn't say its sample rate")?;
    let decoder = symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default()).map_err(|e| format!("can't decode it: {e}"))?;
    let id = track.id;
    Ok((format, id, decoder, rate))
}

/// Decodes the track at `path` into `output`, until it's all there or `stop` says.
fn decode(path: &Path, output: &Output, stop: &AtomicBool) -> Ending {
    let (mut format, id, mut decoder, _) = match open_track(path) {
        Ok(opened) => opened,
        Err(e) => return Ending::Failed(e),
    };
    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(DecodeError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ending::Done,
            Err(DecodeError::ResetRequired) => return Ending::Done,
            Err(e) => return Ending::Failed(e.to_string()),
        };
        if packet.track_id() != id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(decoded) => decoded,
            // A damaged packet: on to the next.
            Err(DecodeError::DecodeError(_)) => continue,
            Err(e) => return Ending::Failed(e.to_string()),
        };
        let spec = *decoded.spec();
        let channels = spec.channels.count().max(1);
        let mut samples = SampleBuffer::<i16>::new(decoded.capacity() as u64, spec);
        samples.copy_interleaved_ref(decoded);
        let frames: Vec<[i16; 2]> = samples.samples().chunks_exact(channels).map(|f| if channels == 1 { [f[0], f[0]] } else { [f[0], f[1]] }).collect();
        for chunk in frames.chunks(CHUNK) {
            let mut rest = chunk;
            while !rest.is_empty() {
                if stop.load(Ordering::SeqCst) {
                    return Ending::Stopped;
                }
                if output.status() == Status::Ended {
                    return Ending::OutputGone;
                }
                let wrote = output.write(rest);
                rest = &rest[wrote..];
                if !rest.is_empty() {
                    output.wait(Duration::from_millis(100));
                }
            }
        }
    }
}

impl Music {
    /// Starts track `index` of `tracks`, on `previous`'s output if it's at the same rate and
    /// still there. `drain` lets the rest of the previous track play out first, where the
    /// output can't be kept.
    fn start(state: &mut State, index: usize, drain: bool) -> Task<Msg> {
        let Library::Ready(tracks) = &state.library else { return Task::none() };
        let Some(track) = tracks.get(index).cloned() else { return Task::none() };
        state.turn += 1;
        state.current = Some(index);
        let was_paused = std::mem::take(&mut state.paused);
        state.note = None;
        let previous = state.playing.take();
        if let Some(previous) = &previous {
            previous.stop.store(true, Ordering::SeqCst);
        }
        let turn = state.turn;
        Task::future(async move {
            let path = track.path.clone();
            let rate = match tokio::task::spawn_blocking(move || open_track(&path).map(|(_, _, _, rate)| rate)).await {
                Ok(Ok(rate)) => rate,
                Ok(Err(e)) => return Msg::Started(turn, Err(format!("{}: {e}", track.title))),
                Err(e) => return Msg::Started(turn, Err(e.to_string())),
            };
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
            let (stop, finished) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
            let (done, ended) = oneshot::channel();
            let (thread_output, thread_stop, thread_finished, path) = (output.clone(), stop.clone(), finished.clone(), track.path.clone());
            std::thread::spawn(move || {
                let ending = decode(&path, &thread_output, &thread_stop);
                thread_finished.store(true, Ordering::SeqCst);
                let _ = done.send(ending);
            });
            Msg::Started(turn, Ok((output, rate, stop, finished, Arc::new(Mutex::new(Some(ended))))))
        })
    }
}

impl Component for Music {
    type State = State;
    type Msg = Msg;
    type Out = Request;

    fn mount(&self, state: &mut State) -> Task<Msg> {
        state.unavailable = sound::unavailable();
        let loaded = Task::future(async { Msg::Loaded(tokio::task::spawn_blocking(library).await.unwrap_or(Library::NoStore)) });
        Task::batch([loaded, output_changes()])
    }

    fn phase(&self, state: &mut State, phase: Phase) -> Update<Msg, Request> {
        // The store may have come back, or had music put on it.
        if phase == Phase::Shown && state.playing.is_none() {
            state.library = library();
        }
        Update::none()
    }

    fn update(&self, state: &mut State, msg: Msg) -> Update<Msg, Request> {
        match msg {
            Msg::Loaded(library) => state.library = library,
            Msg::Play(index) => return Update::task(Music::start(state, index, false)),
            Msg::Started(turn, result) if turn == state.turn => match result {
                Ok((output, rate, stop, finished, done)) => {
                    state.playing = Some(Playing { output, rate, stop, finished });
                    return Update::task(Task::future(async move {
                        let ended = done.lock().unwrap_or_else(|e| e.into_inner()).take();
                        let ending = match ended {
                            Some(ended) => ended.await.unwrap_or(Ending::Stopped),
                            None => Ending::Stopped,
                        };
                        Msg::Ended(turn, ending)
                    }));
                }
                Err(e) => {
                    state.current = None;
                    state.note = Some(e);
                }
            },
            Msg::Started(..) => {}
            Msg::Ended(turn, ending) if turn == state.turn => match ending {
                Ending::Done => {
                    let next = state.current.map(|i| i + 1);
                    let tracks = match &state.library {
                        Library::Ready(tracks) => tracks.len(),
                        _ => 0,
                    };
                    match next.filter(|&n| n < tracks) {
                        Some(next) => return Update::task(Music::start(state, next, true)),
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
                    let title = state.current.and_then(|i| match &state.library {
                        Library::Ready(tracks) => tracks.get(i).map(|t| t.title.clone()),
                        _ => None,
                    });
                    state.note = Some(match title {
                        Some(title) => format!("{title}: {e}"),
                        None => e,
                    });
                }
            },
            Msg::Ended(..) => {}
            Msg::Stopped(turn) if turn == state.turn => {
                state.playing = None;
                state.current = None;
            }
            Msg::Stopped(_) => {}
            Msg::Output(unavailable) => {
                state.unavailable = unavailable;
                return Update::task(output_changes());
            }
            Msg::Toggle => match (&state.playing, state.current) {
                (Some(playing), _) => {
                    let (output, pause) = (playing.output.clone(), !state.paused);
                    state.paused = pause;
                    return Update::task(Task::future(async move {
                        let result = if pause { output.pause().await } else { output.resume().await };
                        match result {
                            Ok(()) => Msg::Failed(String::new()),
                            Err(e) => Msg::Failed(e.to_string()),
                        }
                    }));
                }
                (None, Some(current)) => return Update::task(Music::start(state, current, false)),
                (None, None) => return Update::task(Music::start(state, 0, false)),
            },
            Msg::Next => {
                if let Some(next) = state.current.map(|i| i + 1) {
                    return Update::task(Music::start(state, next, false));
                }
            }
            Msg::Previous => {
                if let Some(previous) = state.current.and_then(|i| i.checked_sub(1)) {
                    return Update::task(Music::start(state, previous, false));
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

    fn view(&self, state: &State) -> Element {
        let title = text("Music").style(theme::title());
        let body: dwindle_ui::widget::Element<Msg> = match &state.library {
            Library::Loading => text("Looking for music…").into(),
            Library::NoStore => text("A computer is using the user store over USB. Eject the drive on the computer to play music.").into(),
            Library::NoFolder => text(format!("Put music in a folder called {FOLDER} on the user store: MP3, FLAC, Ogg Vorbis, AAC or WAV.")).into(),
            Library::Ready(tracks) if tracks.is_empty() => text(format!("There's no music in {FOLDER} on the user store yet: MP3, FLAC, Ogg Vorbis, AAC or WAV.")).into(),
            Library::Ready(tracks) => {
                let items: Vec<dwindle_ui::widget::Element<Msg>> = tracks
                    .iter()
                    .enumerate()
                    .map(|(i, track)| {
                        let icon = if state.current == Some(i) { Icon::Volume } else { Icon::Music };
                        let mut item = list_item(track.title.clone()).icon(icon).on_press(Msg::Play(i));
                        if !track.folder.is_empty() {
                            item = item.detail(track.folder.clone());
                        }
                        item.into()
                    })
                    .collect();
                expand(scroll(column(items))).into()
            }
        };
        column([title.into(), expand(body).into(), bar(state)]).spacing(theme::SPACE_M).padding(theme::SPACE_L).into()
    }
}

type Element = dwindle_ui::widget::Element<Msg>;

/// Whether there's a sound output, the next time that changes.
fn output_changes() -> Task<Msg> {
    let mut changes = dwindle_api::changes::subscribe();
    Task::future(async move {
        loop {
            match changes.recv().await {
                Ok(dwindle_api::changes::Change::Sound) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => break,
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => std::future::pending::<()>().await,
            }
        }
        Msg::Output(sound::unavailable())
    })
}

/// The bar at the bottom: the track playing, or why nothing is, and the buttons. It's always
/// there, the same height, so that nothing moves when playing starts.
fn bar(state: &State) -> Element {
    let track = state.current.and_then(|i| match &state.library {
        Library::Ready(tracks) => tracks.get(i).cloned(),
        _ => None,
    });
    let (line, detail) = match (&track, &state.note) {
        (_, Some(note)) => (note.clone(), String::new()),
        (Some(track), None) => (track.title.clone(), state.playing.as_ref().map_or("Starting…".into(), |_| if state.paused { "Paused".into() } else { "Playing".into() })),
        (None, None) => match &state.unavailable {
            Some(why) => ("No sound output".into(), why.clone()),
            None => ("Nothing playing".into(), String::new()),
        },
    };
    let playing = state.playing.is_some() && !state.paused;
    let words = column([
        text(line).style(TextStyle::new(FontClass::Sans, theme::BODY).bold()).lines(1).into(),
        text(detail).style(theme::small()).lines(1).into(),
    ]);
    row([
        icon_button(Icon::SkipBack).enabled(state.current.is_some_and(|i| i > 0)).on_press(Msg::Previous).into(),
        icon_button(if playing { Icon::Pause } else { Icon::Play }).on_press(Msg::Toggle).into(),
        icon_button(Icon::SkipForward).enabled(state.current.is_some()).on_press(Msg::Next).into(),
        expand(words).into(),
    ])
    .spacing(theme::SPACE_M)
    .into()
}

pub fn root() -> dwindle_ui::widget::Element<Request> {
    component(Music)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_come_in_order_of_their_folders() {
        let root = std::env::temp_dir().join(format!("dwindle-music-{}", std::process::id()));
        for path in ["B/2 Two.flac", "A/1 One.mp3", "A/cover.jpg", "Loose.wav", "A/.hidden.mp3"] {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"").unwrap();
        }
        let mut tracks = Vec::new();
        collect(&root, &root, DEPTH, &mut tracks);
        tracks.sort_by(|a, b| (a.folder.to_lowercase(), a.path.to_string_lossy().to_lowercase()).cmp(&(b.folder.to_lowercase(), b.path.to_string_lossy().to_lowercase())));
        let titles: Vec<(&str, &str)> = tracks.iter().map(|t| (t.folder.as_str(), t.title.as_str())).collect();
        assert_eq!(titles, [("", "Loose"), ("A", "1 One"), ("B", "2 Two")]);
        let _ = std::fs::remove_dir_all(&root);
    }
}

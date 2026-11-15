//! A mock-up of the Music app, to try its pages in the simulator before it's built: the library
//! by artist, album, song and playlist, an album's and an artist's pages, what's playing, and
//! the queue, over made-up tracks. Nothing plays; a clock of its own moves the track on, so
//! that how often the progress bar redraws can be seen (Ctrl-D outlines each update).
//!
//! `DWINDLE_SIM_APP=music cargo run -p dwindle-sim`

use std::time::Duration;

use dwindle_ui::component::{Component, Task, Update, component};
use dwindle_ui::text::TextStyle;
use dwindle_ui::theme;
use dwindle_ui::widget::{Element, Keyed};
use dwindle_ui::widgets::{Align, Icon, Track, button, column, context_menu, dialog, expand, grid, icon_button, list_item, modal, panel, progress_bar, row, rule, scroll, space, tabs, text};

use crate::demo::Sleep;

/// Steps of the progress bar: it redraws only when the track moves on a step.
const SEGMENTS: u32 = 40;
/// How big the cover is on the page of what's playing.
const COVER: i32 = 520;

struct Album {
    title: &'static str,
    artist: &'static str,
    year: u32,
    tracks: &'static [(&'static str, u32)],
}

/// Made-up music: a few artists, an album or two each.
const ALBUMS: &[Album] = &[
    Album { title: "Lanterns Over Water", artist: "The Quiet Harbour", year: 2019, tracks: &[("Low Tide", 214), ("Paper Boats", 187), ("Lanterns", 251), ("North Light", 199), ("The Long Pier", 302), ("Saltwater Hymn", 176), ("Fog Bell", 233), ("Homeward", 265)] },
    Album { title: "Harbour Lights (Live)", artist: "The Quiet Harbour", year: 2022, tracks: &[("Intro", 64), ("Low Tide", 241), ("Fog Bell", 258), ("Homeward", 312)] },
    Album { title: "Kilometre Zero", artist: "Ana Vidmar", year: 2021, tracks: &[("Departure Board", 222), ("Kilometre Zero", 245), ("Night Train to Split", 297), ("Postcards", 181), ("Sleeper Car", 268), ("Arrivals", 203), ("Platform 9", 190)] },
    Album { title: "Small Hours", artist: "Ana Vidmar", year: 2017, tracks: &[("3 a.m.", 231), ("Kettle", 162), ("Streetlight", 248), ("Small Hours", 284), ("Dawn Chorus", 219)] },
    Album { title: "Copper and Glass", artist: "Mereth", year: 2020, tracks: &[("Filament", 205), ("Copper", 239), ("Glass", 226), ("Annealing", 341), ("Patina", 198), ("Kiln", 254)] },
    Album { title: "Field Recordings Vol. 2", artist: "Northwind Ensemble", year: 2016, tracks: &[("Birches", 410), ("Ice on the Lake", 377), ("Snowmelt", 452), ("First Thaw", 399)] },
];

/// The artists, in order, from the albums.
fn artists() -> Vec<&'static str> {
    let mut artists: Vec<&str> = ALBUMS.iter().map(|a| a.artist).collect();
    artists.sort();
    artists.dedup();
    artists
}

/// A track, as the album it's on and where on it.
type At = (usize, usize);

fn track(at: At) -> (&'static str, u32) {
    ALBUMS[at.0].tracks[at.1]
}

fn all_tracks() -> Vec<At> {
    ALBUMS.iter().enumerate().flat_map(|(a, album)| (0..album.tracks.len()).map(move |t| (a, t))).collect()
}

fn minutes(seconds: u32) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

#[derive(Clone, Copy, PartialEq)]
enum Repeat {
    Off,
    All,
    One,
}

#[derive(Clone, PartialEq)]
enum View {
    Library,
    Artist(&'static str),
    Album(usize),
    Playlist(usize),
    Playing,
    Queue,
}

struct Playlist {
    name: String,
    tracks: Vec<At>,
}

struct State {
    /// Where we've come from; the last is the page showing, the library under them all.
    stack: Vec<View>,
    tab: usize,
    playlists: Vec<Playlist>,
    /// What's playing and what's to come, and where in it we are.
    queue: Vec<At>,
    at: Option<usize>,
    /// How far into the track, in seconds.
    position: u32,
    paused: bool,
    shuffle: bool,
    repeat: Repeat,
    /// A track to add to a playlist, while choosing which.
    adding: Option<At>,
}

impl Default for State {
    fn default() -> State {
        State {
            stack: vec![View::Library],
            tab: 0,
            playlists: vec![
                Playlist { name: "Morning".into(), tracks: vec![(2, 0), (3, 4), (0, 1), (4, 0)] },
                Playlist { name: "Long walks".into(), tracks: vec![(5, 0), (5, 2), (0, 4), (2, 2)] },
            ],
            queue: vec![(0, 0), (0, 1), (0, 2), (0, 3), (0, 4), (0, 5), (0, 6), (0, 7)],
            at: Some(2),
            position: 74,
            paused: false,
            shuffle: false,
            repeat: Repeat::Off,
            adding: None,
        }
    }
}

impl State {
    fn current(&self) -> Option<At> {
        self.at.and_then(|i| self.queue.get(i).copied())
    }

    fn play(&mut self, tracks: Vec<At>, from: usize) {
        self.queue = tracks;
        self.at = Some(from);
        self.position = 0;
        self.paused = false;
    }

    fn shuffled(&mut self, mut tracks: Vec<At>) {
        // A fixed shuffle, so that the mock-up looks the same each time.
        let mut seed = 0x2545_f491_u32;
        for i in (1..tracks.len()).rev() {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            tracks.swap(i, seed as usize % (i + 1));
        }
        self.shuffle = true;
        self.play(tracks, 0);
    }

    fn skip(&mut self, by: isize) {
        let Some(at) = self.at else { return };
        let next = at as isize + by;
        if next < 0 || self.position > 3 && by < 0 {
            self.position = 0;
            return;
        }
        let next = next as usize;
        if next < self.queue.len() {
            self.at = Some(next);
        } else if self.repeat == Repeat::All {
            self.at = Some(0);
        } else {
            self.at = None;
        }
        self.position = 0;
    }
}

#[derive(Clone)]
enum Msg {
    Tab(usize),
    Open(View),
    Back,
    /// These tracks, from this one.
    Play(Vec<At>, usize),
    Shuffle(Vec<At>),
    PlayNext(At),
    AddToQueue(At),
    AddToPlaylist(At),
    ToPlaylist(usize),
    NewPlaylist,
    CancelAdding,
    Pause(bool),
    Skip(isize),
    Seek(u32),
    ToggleShuffle,
    CycleRepeat,
    /// A second of the made-up clock.
    Second,
}

struct Music;

fn second() -> Task<Msg> {
    Task::future(async {
        Sleep::new(Duration::from_secs(1)).await;
        Msg::Second
    })
}

impl Component for Music {
    type State = State;
    type Msg = Msg;
    type Out = ();

    fn mount(&self, _: &mut State) -> Task<Msg> {
        second()
    }

    fn update(&self, s: &mut State, msg: Msg) -> Update<Msg, ()> {
        match msg {
            Msg::Tab(tab) => s.tab = tab,
            Msg::Open(view) => s.stack.push(view),
            Msg::Back => {
                if s.stack.len() > 1 {
                    s.stack.pop();
                }
            }
            Msg::Play(tracks, from) => {
                s.shuffle = false;
                s.play(tracks, from);
            }
            Msg::Shuffle(tracks) => s.shuffled(tracks),
            Msg::PlayNext(at) => match s.at {
                Some(i) => s.queue.insert(i + 1, at),
                None => s.play(vec![at], 0),
            },
            Msg::AddToQueue(at) => s.queue.push(at),
            Msg::AddToPlaylist(at) => s.adding = Some(at),
            Msg::ToPlaylist(i) => {
                if let (Some(at), Some(list)) = (s.adding.take(), s.playlists.get_mut(i)) {
                    list.tracks.push(at);
                }
            }
            Msg::NewPlaylist => {
                if let Some(at) = s.adding.take() {
                    let name = format!("Playlist {}", s.playlists.len() + 1);
                    s.playlists.push(Playlist { name, tracks: vec![at] });
                }
            }
            Msg::CancelAdding => s.adding = None,
            Msg::Pause(paused) => s.paused = paused,
            Msg::Skip(by) => s.skip(by),
            Msg::Seek(segment) => {
                if let Some(at) = s.current() {
                    s.position = track(at).1 * segment / SEGMENTS;
                }
            }
            Msg::ToggleShuffle => s.shuffle = !s.shuffle,
            Msg::CycleRepeat => {
                s.repeat = match s.repeat {
                    Repeat::Off => Repeat::All,
                    Repeat::All => Repeat::One,
                    Repeat::One => Repeat::Off,
                }
            }
            Msg::Second => {
                if let (Some(at), false) = (s.current(), s.paused) {
                    s.position += 1;
                    if s.position >= track(at).1 {
                        if s.repeat == Repeat::One {
                            s.position = 0;
                        } else {
                            s.skip(1);
                        }
                    }
                }
                return Update::task(second());
            }
        }
        Update::none()
    }

    fn view(&self, s: &State) -> Element<Msg> {
        let view = s.stack.last().cloned().unwrap_or(View::Library);
        let content: Element<Msg> = match view {
            View::Library => with_bar(s, library(s)),
            View::Artist(name) => with_bar(s, artist(s, name)),
            View::Album(i) => with_bar(s, album(s, i)),
            View::Playlist(i) => with_bar(s, playlist(s, i)),
            View::Playing => playing(s),
            View::Queue => with_bar(s, queue(s)),
        };
        let asking = s.adding.map(|at| {
            let mut d = dialog(format!("Add {} to a playlist.", track(at).0)).title("Add to a playlist");
            for (i, list) in s.playlists.iter().enumerate() {
                d = d.button(list.name.clone(), Msg::ToPlaylist(i));
            }
            d.button("New playlist", Msg::NewPlaylist).primary("Cancel", Msg::CancelAdding)
        });
        modal(content, asking).into()
    }
}

/// A page's title, with a way back.
fn header(title: impl Into<String>) -> Element<Msg> {
    row([icon_button(Icon::Back).on_press(Msg::Back).into(), expand(text(title).style(theme::title()).lines(1)).into()]).spacing(theme::SPACE_M).align(Align::Center).into()
}

/// Play and Shuffle for a list of tracks.
fn play_buttons(tracks: Vec<At>) -> Element<Msg> {
    row([
        button("Play").primary().on_press(Msg::Play(tracks.clone(), 0)).into(),
        button("Shuffle").on_press(Msg::Shuffle(tracks)).into(),
    ])
    .spacing(theme::SPACE_M)
    .into()
}

/// A track's row: its title, what it's on, and how long it is; holding it offers the rest.
fn track_row(s: &State, list: &[At], i: usize, title_number: bool, detail: String) -> Element<Msg> {
    let at = list[i];
    let (title, length) = track(at);
    let title = if title_number { format!("{}. {title}", at.1 + 1) } else { title.to_owned() };
    let icon = if s.current() == Some(at) { Icon::Volume } else { Icon::Music };
    let detail = if detail.is_empty() { minutes(length) } else { format!("{detail} · {}", minutes(length)) };
    let item = list_item(title).icon(icon).detail(detail).on_press(Msg::Play(list.to_vec(), i));
    context_menu(item)
        .item("Play next", Msg::PlayNext(at))
        .item("Add to the queue", Msg::AddToQueue(at))
        .item("Add to a playlist…", Msg::AddToPlaylist(at))
        .item(format!("Go to {}", ALBUMS[at.0].title), Msg::Open(View::Album(at.0)))
        .item(format!("Go to {}", ALBUMS[at.0].artist), Msg::Open(View::Artist(ALBUMS[at.0].artist)))
        .key(format!("{}-{}-{i}", at.0, at.1))
}

fn library(s: &State) -> Element<Msg> {
    let list: Vec<Element<Msg>> = match s.tab {
        0 => artists()
            .into_iter()
            .map(|name| {
                let albums = ALBUMS.iter().filter(|a| a.artist == name).count();
                let tracks: usize = ALBUMS.iter().filter(|a| a.artist == name).map(|a| a.tracks.len()).sum();
                list_item(name).icon(Icon::Microphone).detail(format!("{albums} album{}, {tracks} songs", if albums == 1 { "" } else { "s" })).on_press(Msg::Open(View::Artist(name))).key(name)
            })
            .collect(),
        1 => ALBUMS
            .iter()
            .enumerate()
            .map(|(i, a)| list_item(a.title).icon(Icon::Disc).detail(format!("{} · {}", a.artist, a.year)).on_press(Msg::Open(View::Album(i))).key(a.title))
            .collect(),
        2 => {
            let mut all = all_tracks();
            all.sort_by_key(|at| track(*at).0);
            (0..all.len()).map(|i| track_row(s, &all, i, false, ALBUMS[all[i].0].artist.to_owned())).collect()
        }
        _ => s
            .playlists
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let length: u32 = p.tracks.iter().map(|at| track(*at).1).sum();
                list_item(p.name.clone()).icon(Icon::Playlist).detail(format!("{} songs, {} min", p.tracks.len(), length / 60)).on_press(Msg::Open(View::Playlist(i))).key(p.name.clone())
            })
            .collect(),
    };
    column([
        row([text("Music").style(theme::title()).into(), expand(space(0, 0)).into(), icon_button(Icon::Shuffle).on_press(Msg::Shuffle(all_tracks())).into()]).align(Align::Center).into(),
        tabs(["Artists", "Albums", "Songs", "Playlists"], s.tab).on_select(Msg::Tab).into(),
        expand(scroll(column(list))).into(),
    ])
    .spacing(theme::SPACE_M)
    .align(Align::Stretch)
    .into()
}

fn artist(s: &State, name: &'static str) -> Element<Msg> {
    let albums: Vec<(usize, &Album)> = ALBUMS.iter().enumerate().filter(|(_, a)| a.artist == name).collect();
    let tracks: Vec<At> = albums.iter().flat_map(|(i, a)| (0..a.tracks.len()).map(move |t| (*i, t))).collect();
    let mut items: Vec<Element<Msg>> = albums
        .iter()
        .map(|(i, a)| list_item(a.title).icon(Icon::Disc).detail(format!("{} · {} songs", a.year, a.tracks.len())).on_press(Msg::Open(View::Album(*i))).key(a.title))
        .collect();
    items.insert(0, play_buttons(tracks));
    let _ = s;
    column([header(name), expand(scroll(column(items).spacing(theme::SPACE_S))).into()]).spacing(theme::SPACE_M).align(Align::Stretch).into()
}

fn album(s: &State, i: usize) -> Element<Msg> {
    let a = &ALBUMS[i];
    let tracks: Vec<At> = (0..a.tracks.len()).map(|t| (i, t)).collect();
    let length: u32 = a.tracks.iter().map(|t| t.1).sum();
    let mut items: Vec<Element<Msg>> = vec![
        text(format!("{} · {} · {} songs, {} min", a.artist, a.year, a.tracks.len(), length / 60)).into(),
        play_buttons(tracks.clone()),
    ];
    items.extend((0..tracks.len()).map(|t| track_row(s, &tracks, t, true, String::new())));
    column([header(a.title), expand(scroll(column(items).spacing(theme::SPACE_S))).into()]).spacing(theme::SPACE_M).align(Align::Stretch).into()
}

fn playlist(s: &State, i: usize) -> Element<Msg> {
    let p = &s.playlists[i];
    let mut items: Vec<Element<Msg>> = vec![play_buttons(p.tracks.clone())];
    items.extend((0..p.tracks.len()).map(|t| track_row(s, &p.tracks, t, false, ALBUMS[p.tracks[t].0].artist.to_owned())));
    column([header(p.name.clone()), expand(scroll(column(items).spacing(theme::SPACE_S))).into()]).spacing(theme::SPACE_M).align(Align::Stretch).into()
}

fn queue(s: &State) -> Element<Msg> {
    let from = s.at.unwrap_or(0);
    let items: Vec<Element<Msg>> = (from..s.queue.len()).map(|i| track_row(s, &s.queue, i, false, ALBUMS[s.queue[i].0].artist.to_owned())).collect();
    column([header("Up next"), expand(scroll(column(items))).into()]).spacing(theme::SPACE_M).align(Align::Stretch).into()
}

/// How far into the track, in steps.
fn filled(s: &State) -> u32 {
    s.current().map_or(0, |at| s.position * SEGMENTS / track(at).1.max(1))
}

/// The progress bar on the page of what's playing, touched to go somewhere else in the track.
fn progress(s: &State) -> Element<Msg> {
    progress_bar(filled(s), SEGMENTS).on_seek(Msg::Seek).into()
}

/// The times either side of the bar, which change only as the bar does.
fn times(s: &State) -> Element<Msg> {
    let (shown, length) = match s.current() {
        Some(at) => {
            let length = track(at).1;
            let filled = s.position * SEGMENTS / length.max(1);
            (length * filled / SEGMENTS, length)
        }
        None => (0, 0),
    };
    let small = TextStyle { grey: theme::DARK, ..theme::small() };
    row([text(minutes(shown)).style(small).into(), expand(space(0, 0)).into(), text(minutes(length)).style(small).into()]).into()
}

/// The page under the bar, and the bar: what's playing, the buttons for it, and how far in.
fn with_bar(s: &State, page: Element<Msg>) -> Element<Msg> {
    let (title, detail) = match s.current() {
        Some(at) => (track(at).0.to_owned(), format!("{} · {}", ALBUMS[at.0].artist, ALBUMS[at.0].title)),
        // A line under it all the same, so that the bar is as tall whatever's playing.
        None => ("Nothing playing".to_owned(), "Tap a song to play it".to_owned()),
    };
    let playing = s.current().is_some() && !s.paused;
    let words = list_item(title).detail(detail).alone().on_press(Msg::Open(View::Playing));
    let bar = column([
        rule().into(),
        row([
            expand(words).into(),
            icon_button(Icon::SkipBack).on_press(Msg::Skip(-1)).into(),
            icon_button(if playing { Icon::Pause } else { Icon::Play }).on_press(Msg::Pause(playing)).into(),
            icon_button(Icon::SkipForward).on_press(Msg::Skip(1)).into(),
        ])
        .spacing(theme::SPACE_S)
        .align(Align::Center)
        .into(),
        // Only to look at here: going somewhere in the track is on the page of what's playing.
        progress_bar(filled(s), SEGMENTS).into(),
    ])
    .spacing(theme::SPACE_S)
    .align(Align::Stretch);
    column([expand(page).into(), bar.into()]).spacing(theme::SPACE_M).padding(theme::SPACE_M).align(Align::Stretch).into()
}

/// What's playing, on a page of its own.
fn playing(s: &State) -> Element<Msg> {
    let Some(at) = s.current() else {
        return column([header("Playing"), text("Nothing's playing. Pick something in the library.").into()]).spacing(theme::SPACE_M).padding(theme::SPACE_M).into();
    };
    let a = &ALBUMS[at.0];
    let playing = !s.paused;
    let repeat_icon = if s.repeat == Repeat::One { Icon::RepeatOne } else { Icon::Repeat };
    let next = s.at.and_then(|i| s.queue.get(i + 1).copied());
    let up_next = match next {
        Some(n) => list_item(format!("Up next: {}", track(n).0)).icon(Icon::Queue).detail(ALBUMS[n.0].artist).alone().on_press(Msg::Open(View::Queue)),
        None => list_item("Nothing after this").icon(Icon::Queue).alone().on_press(Msg::Open(View::Queue)),
    };
    column([
        header("Playing"),
        row([expand(space(0, 0)).into(), cover(a), expand(space(0, 0)).into()]).into(),
        text(track(at).0).style(theme::title()).lines(1).into(),
        text(format!("{} · {} ({})", a.artist, a.title, a.year)).lines(1).into(),
        progress(s),
        times(s),
        grid(
            [Track::Fr(1); 5],
            [
                icon_button(Icon::Shuffle).lit(s.shuffle).on_press(Msg::ToggleShuffle).into(),
                icon_button(Icon::SkipBack).on_press(Msg::Skip(-1)).into(),
                icon_button(if playing { Icon::Pause } else { Icon::Play }).lit(true).on_press(Msg::Pause(playing)).into(),
                icon_button(Icon::SkipForward).on_press(Msg::Skip(1)).into(),
                icon_button(repeat_icon).lit(s.repeat != Repeat::Off).on_press(Msg::CycleRepeat).into(),
            ],
        )
        .spacing(theme::SPACE_M)
        .into(),
        expand(space(0, 0)).into(),
        up_next.into(),
    ])
    .spacing(theme::SPACE_M)
    .padding(theme::SPACE_M)
    .align(Align::Stretch)
    .into()
}

/// The album's cover. The real one is the picture in the tags; this stands in for it.
fn cover(a: &Album) -> Element<Msg> {
    let initials: String = a.title.split_whitespace().filter_map(|w| w.chars().next()).take(3).collect();
    let style = TextStyle { size: 140.0, grey: theme::PAPER, ..theme::title() };
    panel(column([space(COVER, COVER / 3).into(), text(initials).style(style).into(), space(COVER, COVER / 3).into()]).align(Align::Center)).into()
}

pub fn app() -> Element<()> {
    component(Music)
}

#[cfg(test)]
mod tests {
    use dwindle_ui::runtime::Ui;

    use super::*;

    /// Writes each page as a PGM file where `MUSIC_SCREENS` says, to look at:
    /// `MUSIC_SCREENS=dir cargo test -p dwindle-sim -- --ignored music_screens`.
    #[test]
    #[ignore]
    fn music_screens() {
        let dir = std::env::var("MUSIC_SCREENS").unwrap();
        let save = |name: &str, s: &State| {
            let mut ui: Ui<Msg> = Ui::new(Music.view(s), 1072, 1448);
            ui.render();
            let frame = ui.frame();
            let mut out = format!("P5\n{} {}\n255\n", frame.width, frame.height).into_bytes();
            for y in 0..frame.height {
                out.extend((0..frame.width).map(|x| frame.get(x, y)));
            }
            std::fs::write(format!("{dir}/{name}.pgm"), out).unwrap();
        };
        let mut s = State::default();
        for (tab, name) in [(0, "artists"), (1, "albums"), (2, "songs"), (3, "playlists")] {
            s.tab = tab;
            save(name, &s);
        }
        for (view, name) in [(View::Artist("Ana Vidmar"), "artist"), (View::Album(0), "album"), (View::Playing, "playing"), (View::Queue, "queue")] {
            s.stack = vec![View::Library, view];
            save(name, &s);
        }
        s.stack = vec![View::Library, View::Album(0)];
        s.adding = Some((0, 3));
        save("adding", &s);
    }
}

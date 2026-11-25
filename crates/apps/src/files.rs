//! Files: the user store's contents, and nothing else. Hold a file or folder to rename, copy,
//! move or delete it. A file goes to whichever app takes its kind, and failing that, text can
//! be read here. Whenever a computer has the store, there's nothing here but saying so.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use dwindle_ui::component::{Component, Task, Update, component};
use dwindle_ui::text::{FontClass, TextStyle};
use dwindle_ui::theme;
use dwindle_ui::widget::{Element, Keyed};
use dwindle_ui::widgets::{Icon, button, column, context_menu, dialog, expand, icon_button, list_item, modal, page, row, scroll, text, text_input};

use dwindle_api::files::size_text;
use dwindle_api::system::SETTINGS_APP as SETTINGS;
use crate::later;
use dwindle_api::clock;
use dwindle_api::system::Request;
use dwindle_api::{open, power, store};

/// As much of a text file as is shown.
const TEXT_LIMIT: u64 = 256 << 10;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    name: String,
    folder: bool,
    size: u64,
    /// Unix seconds.
    modified: Option<i64>,
}

/// The entries in `dir`: folders first, then by name whatever its case. Names starting with
/// a dot are files computers leave behind, and only shown if asked for.
fn list(dir: &Path, hidden: bool) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else { continue };
        if name.starts_with('.') && !hidden {
            continue;
        }
        let meta = entry.metadata()?;
        let modified = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64);
        entries.push(Entry { name, folder: meta.is_dir(), size: meta.len(), modified });
    }
    entries.sort_by_cached_key(|e| (!e.folder, e.name.to_lowercase()));
    Ok(entries)
}

/// Why this can't be a file's name, if it can't. This check keeps everything inside the
/// store, as names are the only parts ever added to a path.
fn name_problem(name: &str) -> Option<&'static str> {
    if name.trim().is_empty() {
        Some("Enter a name.")
    } else if name.contains('/') || name.contains('\0') {
        Some("Names can't contain /.")
    } else if matches!(name, "." | "..") {
        Some("That name is reserved.")
    } else {
        None
    }
}

/// `name` if there's nothing called that in `dir`, or else a copy's name that's free.
fn free_name(dir: &Path, name: &str) -> String {
    if !dir.join(name).exists() {
        return name.to_owned();
    }
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem, format!(".{extension}")),
        _ => (name, String::new()),
    };
    let mut candidate = format!("{stem} copy{extension}");
    let mut n = 2;
    while dir.join(&candidate).exists() {
        candidate = format!("{stem} copy {n}{extension}");
        n += 1;
    }
    candidate
}

fn copy_all(from: &Path, to: &Path) -> io::Result<()> {
    if from.is_dir() {
        std::fs::create_dir(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy_all(&entry.path(), &to.join(entry.file_name()))?;
        }
    } else {
        std::fs::copy(from, to)?;
    }
    Ok(())
}

/// Puts the file or folder at `from` in the folder `dir`, under its own name unless that's
/// taken: nothing is ever written over. Either all of it gets there, or none.
fn paste(from: &Path, dir: &Path, moving: bool) -> io::Result<()> {
    let name = from.file_name().and_then(|n| n.to_str()).ok_or_else(|| io::Error::other(format!("{} has no name", from.display())))?;
    if dir.starts_with(from) {
        return Err(io::Error::other("can't put a folder inside itself"));
    }
    if moving && from.parent() == Some(dir) {
        return Ok(());
    }
    let to = dir.join(free_name(dir, name));
    if moving {
        return std::fs::rename(from, to);
    }
    copy_all(from, &to).inspect_err(|_| {
        let _ = remove(&to);
    })
}

fn remove(path: &Path) -> io::Result<()> {
    if path.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) }
}

/// Renames the entry at `from`, unless that would write over something else. A file system
/// that ignores case says the name's taken when only its case changes.
fn rename(from: &Path, name: &str) -> io::Result<()> {
    let to = from.with_file_name(name);
    let same = from.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case(name));
    if to.exists() && !same {
        return Err(io::Error::other(format!("{name} already exists")));
    }
    std::fs::rename(from, to)
}

/// The start of a file if it's text, and whether that's all of it.
fn read_text(path: &Path) -> io::Result<Option<(String, bool)>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?.take(TEXT_LIMIT + 1).read_to_end(&mut bytes)?;
    let whole = bytes.len() as u64 <= TEXT_LIMIT;
    bytes.truncate(TEXT_LIMIT as usize);
    if bytes.contains(&0) {
        return Ok(None);
    }
    Ok(Some((String::from_utf8_lossy(&bytes).replace("\r\n", "\n"), whole)))
}

fn date_text(seconds: i64) -> String {
    let c = clock::local(seconds).civil;
    format!("{}-{:02}-{:02} {:02}:{:02}", c.year, c.month, c.day, c.hour, c.minute)
}

struct Files;

/// Something picked up, to put down in another folder.
#[derive(Clone)]
struct Held {
    /// Under the store.
    path: PathBuf,
    moving: bool,
}

#[derive(Clone)]
struct Reading {
    name: String,
    text: Arc<String>,
    whole: bool,
}

#[derive(Clone)]
enum Naming {
    NewFolder,
    Rename(String),
}

#[derive(Clone)]
enum Asking {
    Delete(Entry),
    Problem(String),
}

#[derive(Default)]
struct State {
    /// The store, as last looked at.
    there: bool,
    /// The folder being looked at, under the store.
    dir: PathBuf,
    entries: Vec<Entry>,
    free: Option<u64>,
    hidden: bool,
    reading: Option<Reading>,
    /// Asked for this file to be opened, and no app takes it.
    tried_opening: Option<String>,
    naming: Option<Naming>,
    input: String,
    held: Option<Held>,
    asking: Option<Asking>,
    /// The operation under way, which waits for nothing else.
    busy: Option<&'static str>,
    /// Counts each time the screen shows another page altogether.
    turned: u64,
    /// Which listing is the one wanted.
    listing: u64,
}

#[derive(Clone)]
enum Msg {
    Open(Entry),
    HandedOver(Entry, Result<(), open::Error>),
    Up,
    CloseReading,
    Listed(u64, Result<(Vec<Entry>, Option<u64>), String>),
    Opened(String, Result<Option<(String, bool)>, String>),
    ToggleHidden,
    NewFolder,
    AskRename(String),
    Input(String),
    Submit,
    CancelNaming,
    Pick(String, bool),
    PutDown,
    LetGo,
    AskDelete(Entry),
    Delete(Entry),
    Dismiss,
    Done(Result<(), String>),
    Look,
    OpenSettings,
}

/// Does this away from the screen, keeping the system running through it, and says how it
/// went.
fn job<T: Send + 'static>(work: impl FnOnce() -> io::Result<T> + Send + 'static, done: impl FnOnce(Result<T, String>) -> Msg + Send + 'static) -> Task<Msg> {
    Task::future(async move {
        let result = tokio::task::spawn_blocking(move || {
            let _running = power::hold("files").keep_running();
            work()
        })
        .await;
        done(match result {
            Ok(result) => result.map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        })
    })
}

/// A change to the store, which should get written out in case the power goes.
fn change(work: impl FnOnce() -> io::Result<()> + Send + 'static) -> Task<Msg> {
    job(
        move || {
            let result = work();
            unsafe { libc::sync() };
            result
        },
        Msg::Done,
    )
}

fn look() -> Task<Msg> {
    later("files", Msg::Look)
}

impl State {
    fn turn(&mut self) {
        self.turned += 1;
    }

    /// Reads the folder again, or the nearest folder above it if the folder's gone.
    fn read(&mut self) -> Task<Msg> {
        let Some(root) = store::path() else { return Task::none() };
        self.listing += 1;
        let (turn, dir, hidden) = (self.listing, root.join(&self.dir), self.hidden);
        job(
            move || {
                let free = dwindle_api::files::space(&dir).map(|s| s.free);
                list(&dir, hidden).map(|entries| (entries, free))
            },
            move |result| Msg::Listed(turn, result),
        )
    }

    fn start(&mut self) -> Task<Msg> {
        self.there = store::path().is_some();
        if !self.there {
            self.dir = PathBuf::new();
            self.entries.clear();
            self.reading = None;
            self.naming = None;
            return Task::none();
        }
        self.read()
    }

    fn problem(&mut self, what: &str, why: &str) {
        self.asking = Some(Asking::Problem(format!("{what}: {why}")));
    }
}

impl Component for Files {
    type State = State;
    type Msg = Msg;
    type Out = Request;

    fn mount(&self, s: &mut State) -> Task<Msg> {
        let next = look();
        Task::batch([s.start(), next])
    }

    fn update(&self, s: &mut State, msg: Msg) -> Update<Msg, Request> {
        let root = store::path();
        match msg {
            Msg::Open(entry) if entry.folder => {
                s.dir.push(&entry.name);
                s.turn();
                return Update::task(s.read());
            }
            Msg::Open(entry) if !s.tried_opening.as_ref().is_some_and(|name| *name == entry.name) => {
                let Some(root) = store::path() else { return Update::none() };
                let path = root.join(&s.dir).join(&entry.name);
                s.busy = Some("Opening…");
                return Update::task(Task::future(async move {
                    let name = entry.name.clone();
                    let opened = match std::fs::File::open(&path) {
                        Ok(file) => open::file(file, &name).await,
                        Err(e) => Err(open::Error::Failed(e.to_string())),
                    };
                    Msg::HandedOver(entry, opened)
                }));
            }
            Msg::HandedOver(entry, opened) => {
                s.busy = None;
                match opened {
                    Ok(()) | Err(open::Error::Cancelled) => {}
                    // No app for it: as much as can be shown here.
                    Err(open::Error::NoProvider) => {
                        s.tried_opening = Some(entry.name.clone());
                        return self.update(s, Msg::Open(entry));
                    }
                    Err(e) => s.problem("Couldn't open", &e.to_string()),
                }
            }
            Msg::Open(entry) => {
                s.tried_opening = None;
                let Some(root) = root else { return Update::none() };
                let (path, name) = (root.join(&s.dir).join(&entry.name), entry.name);
                s.busy = Some("Opening…");
                return Update::task(job(move || read_text(&path), move |result| Msg::Opened(name, result)));
            }
            Msg::Up => {
                s.dir.pop();
                s.turn();
                return Update::task(s.read());
            }
            Msg::CloseReading => {
                s.reading = None;
                s.turn();
            }
            Msg::Listed(turn, _) if turn != s.listing => {}
            Msg::Listed(_, Ok((entries, free))) => {
                s.entries = entries;
                s.free = free;
            }
            Msg::Listed(_, Err(e)) => {
                // Someone took it away: as far back as there's still something to show.
                if !s.dir.as_os_str().is_empty() && root.is_some_and(|r| !r.join(&s.dir).is_dir()) {
                    s.dir.pop();
                    s.turn();
                    return Update::task(s.read());
                }
                s.entries.clear();
                s.problem("Couldn't read this folder", &e);
            }
            Msg::Opened(name, result) => {
                s.busy = None;
                match result {
                    Ok(Some((text, whole))) => {
                        s.reading = Some(Reading { name, text: Arc::new(text), whole });
                        s.turn();
                    }
                    Ok(None) => s.asking = Some(Asking::Problem(format!("Can't open {name}. Only text files can be opened."))),
                    Err(e) => s.problem("Couldn't open", &e),
                }
            }
            Msg::ToggleHidden => {
                s.hidden = !s.hidden;
                return Update::task(s.read());
            }
            Msg::NewFolder => {
                s.naming = Some(Naming::NewFolder);
                s.input = String::new();
                s.turn();
            }
            Msg::AskRename(name) => {
                s.input.clone_from(&name);
                s.naming = Some(Naming::Rename(name));
                s.turn();
            }
            Msg::Input(input) => s.input = input,
            Msg::CancelNaming => {
                s.naming = None;
                s.turn();
            }
            Msg::Submit => {
                let (Some(root), Some(naming)) = (root, s.naming.clone()) else { return Update::none() };
                if name_problem(&s.input).is_some() {
                    return Update::none();
                }
                let (dir, name) = (root.join(&s.dir), s.input.trim().to_owned());
                s.naming = None;
                s.turn();
                s.busy = Some("Working…");
                return Update::task(change(move || match naming {
                    Naming::NewFolder => std::fs::create_dir(dir.join(name)),
                    Naming::Rename(old) => rename(&dir.join(old), &name),
                }));
            }
            Msg::Pick(name, moving) => s.held = Some(Held { path: s.dir.join(name), moving }),
            Msg::LetGo => s.held = None,
            Msg::PutDown => {
                let (Some(root), Some(held)) = (root, s.held.take()) else { return Update::none() };
                let (from, dir) = (root.join(&held.path), root.join(&s.dir));
                s.busy = Some(if held.moving { "Moving…" } else { "Copying…" });
                return Update::task(change(move || paste(&from, &dir, held.moving)));
            }
            Msg::AskDelete(entry) => s.asking = Some(Asking::Delete(entry)),
            Msg::Delete(entry) => {
                s.asking = None;
                let Some(root) = root else { return Update::none() };
                let path = root.join(&s.dir).join(&entry.name);
                // The held file or folder shouldn't be the deleted one.
                if s.held.as_ref().is_some_and(|h| h.path.starts_with(s.dir.join(&entry.name))) {
                    s.held = None;
                }
                s.busy = Some("Deleting…");
                return Update::task(change(move || remove(&path)));
            }
            Msg::Dismiss => s.asking = None,
            Msg::Done(result) => {
                s.busy = None;
                if let Err(e) = result {
                    s.problem("That didn't work", &e);
                }
                return Update::task(s.read());
            }
            Msg::Look => {
                let again = look();
                if store::path().is_some() != s.there {
                    s.turn();
                    return Update::task(Task::batch([s.start(), again]));
                }
                return Update::task(again);
            }
            Msg::OpenSettings => return Update::emit(Request::Open(SETTINGS)),
        }
        Update::none()
    }

    fn view(&self, s: &State) -> Element<Msg> {
        let content: Element<Msg> = if !s.there {
            away()
        } else if let Some(reading) = &s.reading {
            reading_page(reading)
        } else if let Some(naming) = &s.naming {
            naming_page(s, naming)
        } else {
            folder_page(s)
        };
        let asking = s.asking.as_ref().map(|a| match a {
            Asking::Delete(entry) => {
                let what = if entry.folder { format!("Everything in {} will be deleted too. This can't be undone.", entry.name) } else { "This can't be undone.".to_owned() };
                dialog(what).title(format!("Delete {}?", entry.name)).button("Keep", Msg::Dismiss).primary("Delete", Msg::Delete(entry.clone()))
            }
            Asking::Problem(why) => dialog(why.clone()).primary("OK", Msg::Dismiss),
        });
        let asking = asking.or_else(|| s.busy.map(dialog));
        modal(page(s.turned, content), asking).into()
    }
}

fn heading(title: String, back: Option<Msg>) -> Element<Msg> {
    let style = TextStyle::new(FontClass::Sans, theme::LARGE).bold();
    let back = match back {
        Some(msg) => icon_button(Icon::Back).small().on_press(msg),
        None => icon_button(Icon::Back).small().enabled(false),
    };
    row([back.into(), expand(text(title).style(style).lines(1)).into()]).spacing(theme::SPACE_M).into()
}

/// The message shown when a computer has the store.
fn away() -> Element<Msg> {
    column([
        text("Files").style(theme::title()).into(),
        text("A computer is using the user store over USB. Eject the drive on the computer, or change USB in Settings.").into(),
        button("Open Settings").on_press(Msg::OpenSettings).into(),
    ])
    .spacing(theme::SPACE_M)
    .padding(theme::SPACE_L)
    .into()
}

fn folder_page(s: &State) -> Element<Msg> {
    let title = s.dir.file_name().and_then(|n| n.to_str()).unwrap_or("Files").to_owned();
    let up = (!s.dir.as_os_str().is_empty()).then_some(Msg::Up);
    let held = s.held.as_ref();
    let actions = row([
        icon_button(Icon::Eye).small().lit(s.hidden).on_press(Msg::ToggleHidden).into(),
        icon_button(Icon::FolderPlus).small().on_press(Msg::NewFolder).into(),
        icon_button(Icon::Clipboard).small().enabled(held.is_some()).on_press(Msg::PutDown).into(),
        icon_button(Icon::Times).small().enabled(held.is_some()).on_press(Msg::LetGo).into(),
    ])
    .spacing(theme::SPACE_S);
    let top = row([expand(heading(title, up)).into(), actions.into()]).spacing(theme::SPACE_M);
    let line = match held {
        Some(held) => {
            let name = held.path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            format!("{} {name}: open a folder and paste", if held.moving { "Moving" } else { "Copying" })
        }
        None => {
            let place = if s.dir.as_os_str().is_empty() { "/".to_owned() } else { format!("/{}", s.dir.display()) };
            s.free.map_or(place.clone(), |free| format!("{place} · {} free", size_text(free)))
        }
    };
    let items: Vec<Element<Msg>> = s.entries.iter().map(entry_row).collect();
    let body: Element<Msg> = if items.is_empty() { text("Nothing here.").into() } else { expand(scroll(column(items))).into() };
    column([top.into(), text(line).style(theme::small()).lines(1).into(), body]).spacing(theme::SPACE_M).padding(theme::SPACE_L).into()
}

fn entry_row(entry: &Entry) -> Element<Msg> {
    let when = entry.modified.map(date_text).unwrap_or_default();
    let detail = if entry.folder { when } else { format!("{} · {when}", size_text(entry.size)) };
    let item = list_item(entry.name.clone()).icon(if entry.folder { Icon::Folder } else { Icon::File }).detail(detail).on_press(Msg::Open(entry.clone()));
    context_menu(item)
        .item("Rename", Msg::AskRename(entry.name.clone()))
        .item("Copy", Msg::Pick(entry.name.clone(), false))
        .item("Move", Msg::Pick(entry.name.clone(), true))
        .item("Delete", Msg::AskDelete(entry.clone()))
        .key(entry.name.as_str())
}

fn reading_page(reading: &Reading) -> Element<Msg> {
    let mut parts = vec![heading(reading.name.clone(), Some(Msg::CloseReading))];
    if !reading.whole {
        parts.push(text(format!("Only the first {} is shown.", size_text(TEXT_LIMIT))).style(theme::small()).into());
    }
    parts.push(expand(scroll(column([text(reading.text.as_str()).selectable().into()]))).into());
    column(parts).spacing(theme::SPACE_M).padding(theme::SPACE_L).into()
}

fn naming_page(s: &State, naming: &Naming) -> Element<Msg> {
    let (title, action) = match naming {
        Naming::NewFolder => ("New folder".to_owned(), "Create"),
        Naming::Rename(name) => (format!("Rename {name}"), "Rename"),
    };
    let problem = name_problem(&s.input);
    column([
        heading(title, Some(Msg::CancelNaming)),
        text_input(&s.input).placeholder("Name").on_change(Msg::Input).on_submit(Msg::Submit).into(),
        text(if s.input.is_empty() { "" } else { problem.unwrap_or("") }).style(theme::small()).lines(1).into(),
        button(action).primary().enabled(problem.is_none()).on_press(Msg::Submit).into(),
    ])
    .spacing(theme::SPACE_M)
    .padding(theme::SPACE_L)
    .into()
}

pub fn root() -> Element<Request> {
    component(Files)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    /// A folder of its own, gone at the end.
    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Temp {
            let dir = std::env::temp_dir().join(format!("dwindle-files-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Temp(dir)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn names(dir: &Path, hidden: bool) -> Vec<String> {
        list(dir, hidden).unwrap().into_iter().map(|e| e.name).collect()
    }

    #[test]
    fn folders_come_first_then_names_whatever_their_case() {
        let t = Temp::new("list");
        for file in ["b.txt", "A.txt", "c.txt", ".hidden"] {
            fs::write(t.0.join(file), "x").unwrap();
        }
        fs::create_dir(t.0.join("Z")).unwrap();
        assert_eq!(names(&t.0, false), ["Z", "A.txt", "b.txt", "c.txt"]);
        assert_eq!(names(&t.0, true), ["Z", ".hidden", "A.txt", "b.txt", "c.txt"]);
    }

    #[test]
    fn names_can_only_ever_stay_inside_the_folder() {
        for bad in ["", "  ", "a/b", "/etc", "..", ".", "../up", "a\0b"] {
            assert!(name_problem(bad).is_some(), "{bad:?}");
        }
        for good in ["a", "a.txt", "..a", "Škofja Loka"] {
            assert_eq!(name_problem(good), None, "{good:?}");
        }
    }

    #[test]
    fn pasting_never_writes_over_anything() {
        let t = Temp::new("paste");
        let (from, to) = (t.0.join("from"), t.0.join("to"));
        fs::create_dir_all(&from).unwrap();
        fs::create_dir_all(&to).unwrap();
        fs::write(from.join("a.txt"), "new").unwrap();
        fs::write(to.join("a.txt"), "old").unwrap();
        paste(&from.join("a.txt"), &to, false).unwrap();
        paste(&from.join("a.txt"), &to, false).unwrap();
        assert_eq!(fs::read_to_string(to.join("a.txt")).unwrap(), "old");
        assert_eq!(fs::read_to_string(to.join("a copy.txt")).unwrap(), "new");
        assert_eq!(fs::read_to_string(to.join("a copy 2.txt")).unwrap(), "new");
        assert!(from.join("a.txt").exists());

        paste(&from.join("a.txt"), &to, true).unwrap();
        assert!(!from.join("a.txt").exists());
        assert_eq!(fs::read_to_string(to.join("a copy 3.txt")).unwrap(), "new");
    }

    #[test]
    fn folders_copy_with_all_thats_in_them() {
        let t = Temp::new("copy");
        fs::create_dir_all(t.0.join("a/b")).unwrap();
        fs::create_dir_all(t.0.join("to")).unwrap();
        fs::write(t.0.join("a/b/c.txt"), "deep").unwrap();
        paste(&t.0.join("a"), &t.0.join("to"), false).unwrap();
        assert_eq!(fs::read_to_string(t.0.join("to/a/b/c.txt")).unwrap(), "deep");
        assert!(t.0.join("a/b/c.txt").exists());
    }

    #[test]
    fn a_folder_cant_go_inside_itself_and_going_nowhere_is_nothing() {
        let t = Temp::new("self");
        fs::create_dir_all(t.0.join("a/b")).unwrap();
        for moving in [false, true] {
            assert!(paste(&t.0.join("a"), &t.0.join("a"), moving).is_err());
            assert!(paste(&t.0.join("a"), &t.0.join("a/b"), moving).is_err());
        }
        paste(&t.0.join("a"), &t.0, true).unwrap();
        assert_eq!(names(&t.0, true), ["a"]);
        // A copy to where it already is makes another.
        paste(&t.0.join("a"), &t.0, false).unwrap();
        assert_eq!(names(&t.0, true), ["a", "a copy"]);
    }

    #[test]
    fn renaming_wont_write_over_anything_but_can_change_case() {
        let t = Temp::new("rename");
        fs::write(t.0.join("a.txt"), "a").unwrap();
        fs::write(t.0.join("b.txt"), "b").unwrap();
        assert!(rename(&t.0.join("a.txt"), "b.txt").is_err());
        assert_eq!(fs::read_to_string(t.0.join("b.txt")).unwrap(), "b");
        rename(&t.0.join("a.txt"), "A.TXT").unwrap();
        assert!(t.0.join("A.TXT").exists());
    }

    #[test]
    fn only_text_opens_and_only_the_start_of_a_long_one() {
        let t = Temp::new("text");
        fs::write(t.0.join("short"), "one\r\ntwo").unwrap();
        fs::write(t.0.join("binary"), b"PK\0\x03").unwrap();
        fs::write(t.0.join("long"), vec![b'x'; TEXT_LIMIT as usize + 1]).unwrap();
        assert_eq!(read_text(&t.0.join("short")).unwrap(), Some(("one\ntwo".to_owned(), true)));
        assert_eq!(read_text(&t.0.join("binary")).unwrap(), None);
        let (long, whole) = read_text(&t.0.join("long")).unwrap().unwrap();
        assert_eq!((long.len() as u64, whole), (TEXT_LIMIT, false));
    }

    #[test]
    fn sizes_read_in_the_units_that_suit_them() {
        assert_eq!(size_text(999), "999 B");
        assert_eq!(size_text(1_500), "2 KB");
        assert_eq!(size_text(2_500_000), "2.5 MB");
        assert_eq!(size_text(3_000_000_000), "3.00 GB");
    }

    /// Writes how it looks as PGM files where `FILES_SCREENS` says, to look at:
    /// `cargo test --lib -- --ignored files_screens`.
    #[test]
    #[ignore]
    fn files_screens() {
        dwindle_api::testing::install();
        use dwindle_ui::runtime::Ui;
        let dir = std::env::var("FILES_SCREENS").unwrap();
        let save = |name: &str, root: Element<Msg>| {
            let mut ui = Ui::new(root, 1072, 1448);
            ui.render();
            let frame = ui.frame();
            let mut out = format!("P5\n{} {}\n255\n", frame.width, frame.height).into_bytes();
            for y in 0..frame.height {
                out.extend((0..frame.width).map(|x| frame.get(x, y)));
            }
            fs::write(format!("{dir}/{name}.pgm"), out).unwrap();
        };
        let entries = vec![
            Entry { name: "documents".into(), folder: true, size: 0, modified: Some(1_793_750_000) },
            Entry { name: "Pride and Prejudice.epub".into(), folder: false, size: 734_123, modified: Some(1_793_000_000) },
            Entry { name: "notes.txt".into(), folder: false, size: 4_120, modified: Some(1_793_700_000) },
        ];
        let shown = || State { there: true, entries: entries.clone(), free: Some(2_100_000_000), ..State::default() };
        save("folder", folder_page(&shown()));
        save("holding", folder_page(&State { held: Some(Held { path: "notes.txt".into(), moving: true }), dir: "documents".into(), ..shown() }));
        save("away", away());
        save("naming", naming_page(&State { input: "a/b".into(), ..shown() }, &Naming::NewFolder));
        save("reading", reading_page(&Reading { name: "notes.txt".into(), text: Arc::new("Some notes.\n\nOn two lines.".into()), whole: false }));
    }
}

//! Terminal: shells in the chroots, and dwindle's own prompt, each in a tab of its own. The
//! home screen has the tabs open, and a card for each chroot: its system, size, and
//! shells, as its user or as root. From there chroots are made (from Alpine, or an archive
//! on the store), stopped, exported, set up and removed. A session is a grid over the
//! keyboard, with a bar above it to go between them.
//!
//! The system starts a session on a pty and hands this its master; the session lives as
//! long as that's open here, so closing a tab, or this app ending, hangs it up. Making and
//! exporting a chroot go on in the system, whether or not this is still there.

use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, RawFd};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dwindle_api::changes::{self, Change};
use dwindle_api::chroot::{self, Chroot, Doing, Job, Listing, New, Room, Session as Target, Setting, Source};
use dwindle_api::settings;
use dwindle_api::system::Request;
use dwindle_term::{Term, grid};
use dwindle_ui::component::{Component, Task, Update, component};
use dwindle_ui::text::{FontClass, TextStyle};
use dwindle_ui::theme;
use dwindle_ui::widget::{Element, Keyed};
use dwindle_ui::widgets::{
    Align, Icon, Track, app_tile, button, card, checkbox, column, dialog, expand, grid as layout_grid, icon_button, list_item, meter, modal, page, row, scroll, space, text, text_input,
};
use tokio::io::unix::AsyncFd;
use tokio::sync::Notify;
use tokio::sync::broadcast::error::RecvError;

/// How long a program's output is gathered before it's shown, so that a burst of it is one
/// update of the panel rather than many.
const GATHER: Duration = Duration::from_millis(40);
/// The most gathered at once.
const GATHER_MOST: usize = 64 << 10;
const TERM: &str = "xterm-256color";
const MIB: u64 = 1 << 20;
/// The sizes offered for a new chroot's image; any other can be typed.
const SIZES: [u64; 3] = [512 * MIB, 1024 * MIB, 2048 * MIB];

/// The mounts from dwindle a chroot can have, and where they go.
const MOUNTS: [(&str, &str, fn(bool) -> Msg); 8] = [
    ("proc", "/proc", |on| Msg::Mount("proc", on)),
    ("sys", "/sys", |on| Msg::Mount("sys", on)),
    ("dev", "/dev", |on| Msg::Mount("dev", on)),
    ("tmp", "/tmp and /run", |on| Msg::Mount("tmp", on)),
    ("resolv", "/etc/resolv.conf", |on| Msg::Mount("resolv", on)),
    ("hostname", "/etc/hostname", |on| Msg::Mount("hostname", on)),
    ("localtime", "/etc/localtime", |on| Msg::Mount("localtime", on)),
    ("store", "User store, at /mnt/store", |on| Msg::Mount("store", on)),
];

struct Terminal;

/// A session: the terminal it's shown in and the pty's master.
#[derive(Clone)]
struct Session {
    id: u64,
    label: String,
    term: Arc<Mutex<Term>>,
    master: Arc<AsyncFd<File>>,
    /// Told when the tab's closed, so its reader lets go of the master.
    closed: Arc<Notify>,
}

impl Session {
    fn title(&self) -> String {
        let title = self.term.lock().map(|t| t.screen.title.clone()).unwrap_or_default();
        if title.is_empty() { self.label.clone() } else { title }
    }

    /// Bytes for the program; a pty takes a few KB before it waits, which typing doesn't
    /// come near.
    fn write(&self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let n = unsafe { libc::write(self.master.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) };
            if n <= 0 {
                return;
            }
            bytes = &bytes[n as usize..];
        }
    }
}

/// Which screen's shown, when no session is.
#[derive(Clone, Default, PartialEq)]
enum Screen {
    #[default]
    Home,
    Settings(String),
    New,
}

/// The source a new chroot's made from.
#[derive(Clone, Copy, Default, PartialEq)]
enum From {
    #[default]
    Alpine,
    Edge,
    Archive,
}

impl From {
    fn name(self) -> &'static str {
        match self {
            From::Alpine => "alpine",
            From::Edge => "edge",
            From::Archive => "",
        }
    }
}

/// The new chroot's page, as it's filled in.
struct Form {
    from: From,
    archive: Option<String>,
    name: String,
    size: u64,
    /// Custom is chosen, and the size typed for it.
    other_chosen: bool,
    other: String,
    user: String,
    /// Only the blocks ext3 reads are written to the image.
    quick: bool,
    error: Option<String>,
    making: bool,
}

impl Default for Form {
    fn default() -> Form {
        Form { from: From::Alpine, archive: None, name: From::Alpine.name().to_owned(), size: SIZES[1], other: String::new(), other_chosen: false, user: String::new(), quick: true, error: None, making: false }
    }
}

#[derive(Default)]
struct State {
    listing: Listing,
    room: Option<Room>,
    /// An error, or the outcome of an action asked for.
    note: Option<String>,
    sessions: Vec<Session>,
    /// The session shown, over the screen under it.
    shown: Option<u64>,
    next: u64,
    screen: Screen,
    /// The user and kernel release typed on a chroot's settings.
    user: String,
    release: String,
    /// Whether the chroot's settings have the kernel release, decided as they open and kept
    /// until they close, so the page doesn't move when one is cleared.
    release_field: bool,
    /// The chroot asked about removing.
    removing: Option<String>,
    form: Form,
    /// How big the terminals' face is, in pixels per em; none until it's read.
    face: Option<f32>,
}

impl State {
    fn face(&self) -> f32 {
        self.face.unwrap_or(FACES[DEFAULT_FACE])
    }

    fn chroot(&self, name: &str) -> Option<&Chroot> {
        self.listing.chroots.iter().find(|c| c.name == name)
    }

    fn job(&self, name: &str) -> Option<&Job> {
        self.listing.jobs.iter().find(|j| j.chroot == name)
    }
}

#[derive(Clone)]
enum Msg {
    /// Two fingers on a terminal went apart (bigger) or together.
    Zoom(bool),
    Listed(Listing),
    Roomed(Room),
    Failed(String),
    /// Something about the chroots has changed.
    Changed,
    /// A shell in this chroot, as root or not, or with none, dwindle's own prompt.
    Open(Option<String>, bool),
    Opened(String, Arc<Mutex<Option<File>>>),
    Output(u64, Arc<Vec<u8>>),
    Ended(u64),
    Input(Vec<u8>),
    Show(Option<u64>),
    Close(u64),
    /// An action's outcome: the error to show if it failed.
    Done(Option<String>),
    Stop(String),
    Export(String),
    Exported(String),
    Dismiss(String),
    AskRemove(String),
    /// Remove the chroot asked about, with its image or not.
    Remove(bool),
    Cancel,
    Home,
    Settings(String),
    Writable(bool),
    User(String),
    SaveUser,
    Release(String),
    SaveRelease,
    Mount(&'static str, bool),
    New,
    NewFrom(From),
    NewArchive(String),
    NewName(String),
    NewSize(u64),
    NewCustomSize,
    NewOtherSize(String),
    NewUser(String),
    NewQuick(bool),
    Create,
    Created(Result<(), String>),
}

fn resize(fd: RawFd, cols: usize, rows: usize) {
    let size = libc::winsize { ws_row: rows as u16, ws_col: cols as u16, ws_xpixel: 0, ws_ypixel: 0 };
    unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, &size) };
}

/// The program's next output, gathered for a moment; `Ended` once it's gone.
fn read(session: &Session) -> Task<Msg> {
    let (id, master, closed) = (session.id, session.master.clone(), session.closed.clone());
    Task::future(async move {
        let mut out = Vec::new();
        let mut buf = vec![0u8; 16 << 10];
        let read_some = |buf: &mut [u8]| {
            let n = unsafe { libc::read(master.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
        };
        loop {
            let ready = tokio::select! {
                ready = master.readable() => ready,
                () = closed.notified() => return Msg::Ended(id),
            };
            let Ok(mut guard) = ready else { return Msg::Ended(id) };
            match guard.try_io(|_| read_some(&mut buf)) {
                // EIO: nothing has the other end open any more.
                Ok(Ok(0) | Err(_)) => return if out.is_empty() { Msg::Ended(id) } else { Msg::Output(id, Arc::new(out)) },
                Ok(Ok(n)) => out.extend_from_slice(&buf[..n]),
                Err(_would_block) => continue,
            }
            // Then any more output within a moment.
            let deadline = tokio::time::Instant::now() + GATHER;
            while out.len() < GATHER_MOST {
                let Ok(Ok(mut guard)) = tokio::time::timeout_at(deadline, master.readable()).await else { break };
                match guard.try_io(|_| read_some(&mut buf)) {
                    Ok(Ok(n)) if n > 0 => out.extend_from_slice(&buf[..n]),
                    Ok(_) => break,
                    Err(_would_block) => {}
                }
            }
            return Msg::Output(id, Arc::new(out));
        }
    })
}

/// A call that answers at once, off this task, as it waits for the system.
fn now<T: Send + 'static>(call: impl FnOnce() -> Result<T, chroot::Error> + Send + 'static, then: fn(T) -> Msg) -> Task<Msg> {
    Task::future(async move {
        match tokio::task::spawn_blocking(call).await {
            Ok(Ok(value)) => then(value),
            Ok(Err(e)) => Msg::Failed(e.to_string()),
            Err(e) => Msg::Failed(e.to_string()),
        }
    })
}

fn list() -> Task<Msg> {
    now(chroot::list, Msg::Listed)
}

fn room() -> Task<Msg> {
    now(chroot::room, Msg::Roomed)
}

/// The message for a call that answers later, once it has.
fn done<T>(result: Result<T, chroot::Error>) -> Msg {
    Msg::Done(result.err().map(|e| e.to_string()))
}

/// The next change to the chroots, or to anything they show.
fn watch() -> Task<Msg> {
    let mut changes = changes::subscribe();
    Task::future(async move {
        loop {
            match changes.recv().await {
                Ok(Change::Chroots | Change::Settings | Change::Store) | Err(RecvError::Lagged(_)) => return Msg::Changed,
                Ok(_) => {}
                Err(RecvError::Closed) => std::future::pending::<()>().await,
            }
        }
    })
}

impl Component for Terminal {
    type State = State;
    type Msg = Msg;
    type Out = Request;

    fn mount(&self, state: &mut State) -> Task<Msg> {
        state.face = Some(settings::get(FACE).and_then(|f| f.trim().parse().ok()).filter(|f| FACES.contains(f)).unwrap_or(FACES[DEFAULT_FACE]));
        Task::batch([watch(), list()])
    }

    fn update(&self, state: &mut State, msg: Msg) -> Update<Msg, Request> {
        match msg {
            Msg::Zoom(bigger) => {
                let face = zoomed(state.face(), bigger);
                if Some(face) != state.face {
                    state.face = Some(face);
                    if let Err(e) = settings::set(FACE, &face.to_string()) {
                        state.note = Some(format!("Couldn't keep the text size: {e}"));
                    }
                }
            }
            Msg::Listed(listing) => {
                if let Screen::Settings(name) = &state.screen {
                    if let Some(c) = listing.chroots.iter().find(|c| c.name == *name) {
                        if state.chroot(name).is_none_or(|old| old.user != c.user) {
                            state.user = c.user.clone();
                        }
                        if state.chroot(name).is_none_or(|old| old.release != c.release) {
                            state.release = c.release.clone();
                        }
                    } else {
                        state.screen = Screen::Home;
                    }
                }
                state.listing = listing;
            }
            Msg::Roomed(room) => state.room = Some(room),
            Msg::Failed(e) => state.note = Some(e),
            Msg::Changed => {
                let mut tasks = vec![watch(), list()];
                if state.screen == Screen::New {
                    tasks.push(room());
                }
                return Update::task(Task::batch(tasks));
            }
            Msg::Open(name, root) => {
                state.note = None;
                let (target, label) = match name {
                    Some(name) => {
                        let label = if root { format!("root@{name}") } else { name.clone() };
                        (Target::Chroot { name, root }, label)
                    }
                    None => (Target::Prompt, "dwindle".to_owned()),
                };
                return Update::task(Task::future(async move {
                    match chroot::spawn(target, TERM, 80, 24).await {
                        Ok(master) => Msg::Opened(label, Arc::new(Mutex::new(Some(master)))),
                        Err(e) => Msg::Failed(e.to_string()),
                    }
                }));
            }
            Msg::Opened(label, master) => {
                let Some(master) = master.lock().unwrap_or_else(|e| e.into_inner()).take() else { return Update::none() };
                let fd = master.as_raw_fd();
                let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
                unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) };
                // A File, open until the AsyncFd's dropped, as `register` asks.
                let master = match unsafe { AsyncFd::register(master) } {
                    Ok(master) => Arc::new(master),
                    Err(e) => {
                        state.note = Some(e.into_parts().1.to_string());
                        return Update::none();
                    }
                };
                let mut term = Term::new(80, 24);
                term.on_resize(move |cols, rows| resize(fd, cols, rows));
                state.next += 1;
                let session = Session { id: state.next, label, term: Arc::new(Mutex::new(term)), master, closed: Arc::new(Notify::new()) };
                let reading = read(&session);
                state.shown = Some(session.id);
                state.sessions.push(session);
                return Update::task(Task::batch([reading, list()]));
            }
            Msg::Output(id, bytes) => {
                let Some(session) = state.sessions.iter().find(|s| s.id == id).cloned() else { return Update::none() };
                let answers = {
                    let mut term = session.term.lock().unwrap_or_else(|e| e.into_inner());
                    term.feed(&bytes);
                    term.screen.take_responses()
                };
                session.write(&answers);
                return Update::task(read(&session));
            }
            Msg::Ended(id) => {
                state.sessions.retain(|s| s.id != id);
                if state.shown == Some(id) {
                    state.shown = state.sessions.last().map(|s| s.id);
                }
                return Update::task(list());
            }
            Msg::Input(bytes) => {
                if let Some(session) = state.sessions.iter().find(|s| Some(s.id) == state.shown) {
                    session.write(&bytes);
                }
            }
            Msg::Show(id) => {
                state.shown = id;
                if id.is_none() {
                    return Update::task(list());
                }
            }
            Msg::Close(id) => {
                // Its reader lets go of the master, which hangs the session up.
                if let Some(session) = state.sessions.iter().find(|s| s.id == id) {
                    session.closed.notify_one();
                }
            }
            Msg::Done(failed) => state.note = failed,
            Msg::Stop(name) => {
                state.note = None;
                return Update::task(Task::future(async move { done(chroot::stop(&name).await) }));
            }
            Msg::Export(name) => {
                state.note = None;
                return Update::task(Task::future(async move {
                    match chroot::export(&name).await {
                        Ok(path) => Msg::Exported(path),
                        Err(e) => Msg::Failed(e.to_string()),
                    }
                }));
            }
            Msg::Exported(path) => state.note = Some(format!("Exporting to {}", shown_path(&path))),
            Msg::Dismiss(name) => return Update::task(now(move || chroot::dismiss(&name), |()| Msg::Done(None))),
            Msg::AskRemove(name) => state.removing = Some(name),
            Msg::Cancel => state.removing = None,
            Msg::Remove(image) => {
                let Some(name) = state.removing.take() else { return Update::none() };
                state.note = None;
                if state.screen == Screen::Settings(name.clone()) {
                    state.screen = Screen::Home;
                }
                return Update::task(Task::future(async move { done(chroot::remove(&name, image).await) }));
            }
            Msg::Home => {
                state.screen = Screen::Home;
                return Update::task(list());
            }
            Msg::Settings(name) => {
                state.user = state.chroot(&name).map(|c| c.user.clone()).unwrap_or_default();
                state.release = state.chroot(&name).map(|c| c.release.clone()).unwrap_or_default();
                state.release_field = state.chroot(&name).is_some_and(|c| c.release_settable || !c.release.is_empty());
                state.screen = Screen::Settings(name);
            }
            Msg::Writable(on) => return configure(state, Setting::Writable(on)),
            Msg::User(user) => state.user = user,
            Msg::SaveUser => return configure(state, Setting::User(state.user.trim().to_owned())),
            Msg::Release(release) => state.release = release,
            Msg::SaveRelease => return configure(state, Setting::Release(state.release.trim().to_owned())),
            Msg::Mount(source, on) => return configure(state, Setting::Mount(source.to_owned(), on)),
            Msg::New => {
                state.form = Form::default();
                state.screen = Screen::New;
                return Update::task(room());
            }
            Msg::NewFrom(from) => {
                let form = &mut state.form;
                // A name that was only the last choice's suggestion goes with it.
                let suggested = [From::Alpine.name(), From::Edge.name()].contains(&form.name.as_str()) || form.archive.as_deref().is_some_and(|a| archive_name(a) == form.name);
                if suggested {
                    form.name = from.name().to_owned();
                    if from == From::Archive
                        && let Some(archive) = &form.archive
                    {
                        form.name = archive_name(archive);
                    }
                }
                form.from = from;
            }
            Msg::NewArchive(path) => {
                let form = &mut state.form;
                if form.name.is_empty() || form.archive.as_deref().is_some_and(|a| archive_name(a) == form.name) {
                    form.name = archive_name(&path);
                }
                form.archive = Some(path);
            }
            Msg::NewName(name) => state.form.name = name,
            Msg::NewSize(size) => {
                state.form.size = size;
                state.form.other_chosen = false;
            }
            Msg::NewCustomSize => state.form.other_chosen = true,
            Msg::NewOtherSize(text) => state.form.other = text,
            Msg::NewUser(user) => state.form.user = user,
            Msg::NewQuick(quick) => state.form.quick = quick,
            Msg::Create => {
                let form = &mut state.form;
                let from = match form.from {
                    From::Alpine => Source::Alpine { edge: false },
                    From::Edge => Source::Alpine { edge: true },
                    From::Archive => match &form.archive {
                        Some(path) => Source::Archive(path.clone()),
                        None => {
                            form.error = Some("Choose an archive".to_owned());
                            return Update::none();
                        }
                    },
                };
                let size = if form.other_chosen { parse_size(&form.other) } else { Some(form.size) };
                let Some(size) = size else {
                    form.error = Some("Enter a size like 700M or 3G.".to_owned());
                    return Update::none();
                };
                form.error = None;
                form.making = true;
                let new = New { name: form.name.trim().to_owned(), from, size, user: form.user.trim().to_owned(), quick: form.quick };
                return Update::task(Task::future(async move { Msg::Created(chroot::create(new).await.map_err(|e| e.to_string())) }));
            }
            Msg::Created(result) => {
                state.form.making = false;
                match result {
                    Ok(()) => {
                        state.screen = Screen::Home;
                        return Update::task(list());
                    }
                    Err(e) => state.form.error = Some(e),
                }
            }
        }
        Update::none()
    }

    fn view(&self, state: &State) -> Element<Msg> {
        if let Some(session) = state.sessions.iter().find(|s| Some(s.id) == state.shown) {
            return page(1, session_view(state, session));
        }
        let screen = match &state.screen {
            Screen::Home => page(0, home(state)),
            Screen::Settings(name) => match state.chroot(name) {
                Some(chroot) => page(2, settings(state, chroot)),
                None => page(0, home(state)),
            },
            Screen::New => page(3, new_page(state)),
        };
        let asking = state.removing.as_ref().map(|name| {
            let chroot = state.chroot(name);
            let image = chroot.map(|c| shown_path(&c.image)).unwrap_or_default();
            let running = if chroot.is_some_and(|c| c.processes > 0) { format!("Everything running in {name} will be stopped first. ") } else { String::new() };
            dialog(format!("{running}The image of {name} is a file on the user store, {image}. Do you want to delete the image as well?"))
                .title(format!("Remove {name}?"))
                .primary("Keep image", Msg::Remove(false))
                .button("Delete image", Msg::Remove(true))
                .button("Cancel", Msg::Cancel)
        });
        modal(screen, asking).into()
    }
}

/// Changes a setting of the chroot whose settings are shown.
fn configure(state: &mut State, setting: Setting) -> Update<Msg, Request> {
    let Screen::Settings(name) = &state.screen else { return Update::none() };
    let name = name.clone();
    Update::task(now(move || chroot::configure(&name, setting), |()| Msg::Done(None)))
}

/// The release of the kernel this runs on, as `uname -r` says it.
fn kernel_release() -> String {
    let mut name: libc::utsname = unsafe { std::mem::zeroed() };
    if unsafe { libc::uname(&mut name) } != 0 {
        return String::new();
    }
    unsafe { std::ffi::CStr::from_ptr(name.release.as_ptr()) }.to_string_lossy().into_owned()
}

/// A path on the store as someone looking at the store sees it.
fn shown_path(path: &str) -> String {
    path.strip_prefix("/var/run/store/").unwrap_or(path).to_owned()
}

/// A name for a chroot made from the archive at `path`: the file's name, up to the first dot.
fn archive_name(path: &str) -> String {
    let file = path.rsplit('/').next().unwrap_or(path);
    let stem = file.split('.').next().unwrap_or(file);
    stem.chars().filter(|c| c.is_ascii_alphanumeric() || "-_".contains(*c)).take(32).collect()
}

/// A size as typed: a number of megabytes or gigabytes, such as `700M`, `1.5G` or `3GB`; a
/// number alone is megabytes.
fn parse_size(text: &str) -> Option<u64> {
    let text = text.trim().to_ascii_lowercase();
    let split = text.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let number: f64 = number.parse().ok().filter(|n: &f64| *n > 0.0)?;
    let unit = match unit.trim() {
        "" | "m" | "mb" | "mib" => MIB,
        "g" | "gb" | "gib" => 1024 * MIB,
        _ => return None,
    };
    Some((number * unit as f64) as u64 / MIB * MIB).filter(|size| *size > 0)
}

/// `n` bytes, as people say them: a whole number of gigabytes without a point.
fn bytes(n: u64) -> String {
    let mib = n as f64 / MIB as f64;
    if mib < 1000.0 {
        return format!("{mib:.0} MB");
    }
    let gb = format!("{:.1}", mib / 1024.0);
    format!("{} GB", gb.strip_suffix(".0").unwrap_or(&gb))
}

fn small(s: impl Into<String>) -> Element<Msg> {
    text(s).style(TextStyle { grey: theme::DARK, ..theme::small() }).into()
}

fn heading(s: &str) -> Element<Msg> {
    text(s).style(theme::small()).into()
}

/// A part of the home screen.
fn section(s: &str) -> Element<Msg> {
    text(s).style(TextStyle::new(FontClass::Sans, theme::LARGE).bold()).into()
}

/// The tabs open, the chroots, and dwindle's own prompt.
fn home(state: &State) -> Element<Msg> {
    let mut content = vec![row([text("Terminal").style(theme::title()).into(), expand(space(0, 0)).into(), button("New").on_press(Msg::New).into()]).align(Align::Center).into()];
    if !state.sessions.is_empty() {
        content.push(section("Open"));
        // Its name, and the title the program sets, if it sets one.
        let tiles = state.sessions.iter().map(|s| {
            let title = s.term.lock().map(|t| t.screen.title.clone()).unwrap_or_default();
            let doing = if title == s.label { String::new() } else { title };
            app_tile(Icon::Terminal, s.label.clone()).boxed().detail(doing).on_press(Msg::Show(Some(s.id))).key(format!("tab {}", s.id))
        });
        content.push(layout_grid([Track::Fr(1); 4], tiles).spacing(theme::SPACE_S).into());
    }
    content.push(section("Chroots"));
    let mut cards: Vec<Element<Msg>> = Vec::new();
    for c in &state.listing.chroots {
        cards.push(chroot_card(c, state.job(&c.name)).key(format!("chroot {}", c.name)));
    }
    // Being made, before there's a chroot to show.
    for job in state.listing.jobs.iter().filter(|j| state.chroot(&j.chroot).is_none()) {
        cards.push(job_card(job).key(format!("making {}", job.chroot)));
    }
    cards.push(
        card(column([
            text("dwindle").style(theme::body().bold()).into(),
            row([button("Shell").primary().on_press(Msg::Open(None, false)).into()]).into(),
        ])
        .spacing(theme::SPACE_S))
        .key("dwindle"),
    );
    content.push(expand(scroll(column(cards).spacing(theme::SPACE_M))).into());
    // Under the cards, so that it coming and going moves none of them.
    if let Some(note) = &state.note {
        content.push(text(note.clone()).into());
    }
    column(content).spacing(theme::SPACE_M).padding(theme::SPACE_M).into()
}

/// The sizes a terminal's face goes through as fingers pinch, in pixels per em, and the one
/// it starts at: about 70 columns across the screen. Kept in settings at `FACE`.
const FACES: [f32; 8] = [16.0, 19.0, 22.0, 25.0, 29.0, 34.0, 40.0, 48.0];
const DEFAULT_FACE: usize = 3;
const FACE: &str = "/terminal/face";

/// The next size up or down from `face`, as far as there is one.
fn zoomed(face: f32, bigger: bool) -> f32 {
    let at = FACES.iter().position(|f| *f >= face).unwrap_or(FACES.len() - 1);
    let next = if bigger { (at + 1).min(FACES.len() - 1) } else { at.saturating_sub(1) };
    FACES[next]
}

/// How many tabs the bar over a session shows, and how much of each one's name.
const TABS_SHOWN: usize = 3;
const TAB_CHARS: usize = 12;

/// A session's title, or as much of it as `most` characters.
fn tab_label(session: &Session, most: usize) -> String {
    let mut label = session.title();
    if label.chars().count() > most {
        label = label.chars().take(most - 1).collect::<String>() + "…";
    }
    label
}

/// A chroot's system, its size, and the user its shells run as.
fn about(c: &Chroot) -> String {
    let mut parts = Vec::new();
    if !c.system.is_empty() {
        parts.push(c.system.clone());
    }
    parts.push(match c.used {
        Some(used) => format!("{} of {}", bytes(used), bytes(c.size)),
        None => bytes(c.size),
    });
    parts.push(if c.user.is_empty() { "root".to_owned() } else { c.user.clone() });
    parts.join(" · ")
}

fn running(c: &Chroot) -> String {
    match c.processes {
        0 => "stopped".to_owned(),
        1 => "running · 1 process".to_owned(),
        n => format!("running · {n} processes"),
    }
}

fn chroot_card(c: &Chroot, job: Option<&Job>) -> Element<Msg> {
    let state = match job {
        Some(j) if j.failed.is_some() => "failed".to_owned(),
        Some(j) if j.doing == Doing::Exporting => "exporting".to_owned(),
        Some(_) => "creating".to_owned(),
        None => running(c),
    };
    let mut lines = vec![
        row([text(c.name.clone()).style(theme::body().bold()).into(), expand(space(0, 0)).into(), small(state)]).align(Align::Center).into(),
        small(about(c)),
    ];
    match job {
        Some(job) => lines.extend(progress(job)),
        None => {
            let mut buttons = vec![
                button("Shell").primary().on_press(Msg::Open(Some(c.name.clone()), false)).into(),
                button("Root shell").on_press(Msg::Open(Some(c.name.clone()), true)).into(),
            ];
            if c.processes > 0 {
                buttons.push(button("Stop").on_press(Msg::Stop(c.name.clone())).into());
            }
            buttons.push(expand(space(0, 0)).into());
            let more = [("Settings", Msg::Settings(c.name.clone())), ("Export", Msg::Export(c.name.clone())), ("Remove", Msg::AskRemove(c.name.clone()))];
            buttons.push(icon_button(Icon::More).small().menu(more).into());
            lines.push(row(buttons).spacing(theme::SPACE_S).align(Align::Center).into());
        }
    }
    card(column(lines).spacing(theme::SPACE_S)).into()
}

/// A chroot that's being made, before it's a chroot.
fn job_card(job: &Job) -> Element<Msg> {
    let state = if job.failed.is_some() { "failed" } else { "creating" };
    let mut lines = vec![row([text(job.chroot.clone()).style(theme::body().bold()).into(), expand(space(0, 0)).into(), small(state)]).align(Align::Center).into()];
    lines.extend(progress(job));
    card(column(lines).spacing(theme::SPACE_S)).into()
}

/// How far a job's got, or why it failed.
fn progress(job: &Job) -> Vec<Element<Msg>> {
    if let Some(why) = &job.failed {
        let what = if job.doing == Doing::Exporting { "Couldn't export" } else { "Couldn't create" };
        return vec![text(format!("{what}: {why}")).into(), row([button("OK").on_press(Msg::Dismiss(job.chroot.clone())).into()]).into()];
    }
    let of = |done: u64| match job.total {
        Some(total) => format!("{} of {}", bytes(done), bytes(total)),
        None => bytes(done),
    };
    let line = match job.doing {
        Doing::Writing => format!("Writing image · {}", of(job.done)),
        Doing::Downloading => format!("Downloading · {}", of(job.done)),
        Doing::Unpacking => format!("Unpacking · {}", of(job.done)),
        Doing::AddingUser => "Adding user".to_owned(),
        Doing::Exporting => format!("Exporting · {}", bytes(job.done)),
    };
    let mut out = vec![small(line)];
    if let Some(total) = job.total.filter(|t| *t > 0) {
        out.push(meter((job.done.saturating_mul(100) / total) as u32, 16 * 1024, 24).into());
    }
    out
}

/// A chroot's settings: whether it's writable, the user its shells run as, and its mounts
/// from dwindle.
fn settings(state: &State, c: &Chroot) -> Element<Msg> {
    let mut items: Vec<Element<Msg>> = vec![
        row([icon_button(Icon::Back).on_press(Msg::Home).into(), expand(text(c.name.clone()).style(theme::title())).into()]).spacing(theme::SPACE_M).align(Align::Center).into(),
        small(format!("{} · {}", shown_path(&c.image), about(c))),
        heading("User"),
        row([
            expand(text_input(&state.user).placeholder("root").on_change(Msg::User).on_submit(Msg::SaveUser)).into(),
            button("Save").enabled(state.user.trim() != c.user).on_press(Msg::SaveUser).into(),
        ])
        .spacing(theme::SPACE_S)
        .align(Align::Center)
        .into(),
        heading("Mounts"),
        checkbox("Writable", c.writable).on_toggle(Msg::Writable).into(),
    ];
    for (source, label, toggle) in MOUNTS {
        items.push(checkbox(label, c.mounts.iter().any(|m| m == source)).on_toggle(toggle).into());
    }
    for path in c.mounts.iter().filter(|m| m.starts_with('/')) {
        items.push(small(path.clone()));
    }
    // Where the kernel can't give a chroot a release of its own, the field shows only to clear
    // one set where it could, as a chroot with one wouldn't start.
    let release = state.release_field;
    if release {
        items.push(heading("Kernel release"));
        items.push(
            row([
                expand(text_input(&state.release).placeholder(kernel_release()).on_change(Msg::Release).on_submit(Msg::SaveRelease)).into(),
                button("Save").enabled(state.release.trim() != c.release).on_press(Msg::SaveRelease).into(),
            ])
            .spacing(theme::SPACE_S)
            .align(Align::Center)
            .into(),
        );
    }
    if c.release_settable {
        items.push(small(format!("The kernel release uname reports in {}, for software that won't run on a kernel as old as this one. With the field empty, uname reports the real kernel release.", c.name)));
    } else if release {
        items.push(small(format!("This kernel can't give {} a kernel release of its own, and {} won't start with one set: empty the field and save.", c.name, c.name)));
    }
    let changes = if release { "Changes to mounts and the kernel release" } else { "Changes to mounts" };
    items.push(small(format!("{changes} take effect the next time {} starts.", c.name)));
    if let Some(note) = &state.note {
        items.push(text(note.clone()).into());
    }
    expand(scroll(column(items).spacing(theme::SPACE_M).padding(theme::SPACE_M))).into()
}

/// Making a chroot: its source, name, size and user.
fn new_page(state: &State) -> Element<Msg> {
    let form = &state.form;
    let choice = |label: &str, chosen: bool, msg: Msg| -> Element<Msg> {
        let b = button(label).on_press(msg);
        if chosen { b.primary() } else { b }.into()
    };
    let mut items: Vec<Element<Msg>> = vec![
        row([icon_button(Icon::Back).on_press(Msg::Home).into(), expand(text("New chroot").style(theme::title())).into()]).spacing(theme::SPACE_M).align(Align::Center).into(),
        heading("From"),
        row([
            choice("Alpine", form.from == From::Alpine, Msg::NewFrom(From::Alpine)),
            choice("Alpine edge", form.from == From::Edge, Msg::NewFrom(From::Edge)),
            choice("Archive", form.from == From::Archive, Msg::NewFrom(From::Archive)),
        ])
        .spacing(theme::SPACE_S)
        .into(),
    ];
    match form.from {
        From::Alpine | From::Edge => {}
        From::Archive => {
            let archives = state.room.as_ref().map(|r| r.archives.as_slice()).unwrap_or_default();
            if archives.is_empty() {
                items.push(small("There are no .tar or .tar.gz files on the user store."));
            }
            for path in archives {
                let chosen = form.archive.as_deref() == Some(path.as_str());
                let item = list_item(shown_path(path)).on_press(Msg::NewArchive(path.clone()));
                items.push(if chosen { item.icon(Icon::Check) } else { item.icon(Icon::File) }.key(format!("archive {path}")));
            }
        }
    }
    items.push(heading("Name"));
    items.push(text_input(&form.name).on_change(Msg::NewName).into());
    items.push(heading("Size"));
    let mut sizes: Vec<Element<Msg>> = SIZES.iter().map(|&size| choice(&bytes(size), !form.other_chosen && form.size == size, Msg::NewSize(size))).collect();
    sizes.push(choice("Custom", form.other_chosen, Msg::NewCustomSize));
    let free = match state.room.as_ref().map(|r| r.free) {
        Some(Some(free)) => format!("{} free", bytes(free)),
        Some(None) => "the store isn't here".to_owned(),
        None => String::new(),
    };
    items.push(row(sizes).spacing(theme::SPACE_S).into());
    if form.other_chosen {
        items.push(small("In MB or GB, like 700M or 3G"));
        items.push(text_input(&form.other).on_change(Msg::NewOtherSize).autofocus());
    }
    items.push(small(free));
    items.push(checkbox("Quick format", form.quick).on_toggle(Msg::NewQuick).into());
    items.push(small("Writes only the blocks the filesystem needs, and leaves the old data on the store under the rest of the image, deleted files included. Without quick format, all of the image is written over, which takes much longer."));
    items.push(heading("User"));
    items.push(text_input(&form.user).placeholder("root").on_change(Msg::NewUser).into());
    items.push(row([button(if form.making { "Creating…" } else { "Create" }).primary().enabled(!form.making).on_press(Msg::Create).into()]).into());
    if let Some(error) = &form.error {
        items.push(text(error.clone()).into());
    }
    expand(scroll(column(items).spacing(theme::SPACE_M).padding(theme::SPACE_M))).into()
}

/// A bar to go between sessions, over the terminal.
fn session_view(state: &State, session: &Session) -> Element<Msg> {
    let mut bar: Vec<Element<Msg>> = vec![icon_button(Icon::Back).on_press(Msg::Show(None)).into()];
    // As many as fit side by side; past that, this one, and the rest in a menu.
    let tab = |s: &Session| {
        let tab = button(tab_label(s, TAB_CHARS)).on_press(Msg::Show(Some(s.id)));
        if s.id == session.id { tab.primary() } else { tab }.into()
    };
    if state.sessions.len() <= TABS_SHOWN {
        bar.extend(state.sessions.iter().map(tab));
    } else {
        bar.push(tab(session));
        let others = state.sessions.iter().filter(|s| s.id != session.id).map(|s| (tab_label(s, TAB_CHARS * 2), Msg::Show(Some(s.id))));
        bar.push(icon_button(Icon::More).menu(others).into());
    }
    bar.push(expand(space(0, 0)).into());
    bar.push(icon_button(Icon::Times).on_press(Msg::Close(session.id)).into());
    column([
        row(bar).spacing(theme::SPACE_S).padding(theme::SPACE_S).into(),
        // At the top: it's shorter than its room while the keyboard's up.
        expand(row([space(theme::SPACE_S, 0).into(), expand(grid(session.term.clone(), Msg::Input).size(state.face()).on_zoom(Msg::Zoom).autofocus()).into(), space(theme::SPACE_S, 0).into()]).align(Align::Start))
            .key(format!("grid {}", session.id)),
    ])
    .into()
}

pub fn root() -> Element<Request> {
    component(Terminal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinching_steps_through_the_sizes_and_stops_at_the_ends() {
        assert_eq!(zoomed(25.0, true), 29.0);
        assert_eq!(zoomed(25.0, false), 22.0);
        assert_eq!(zoomed(48.0, true), 48.0);
        assert_eq!(zoomed(16.0, false), 16.0);
        assert_eq!(zoomed(26.0, false), 25.0, "between two, down is the one below");
    }

    #[test]
    fn an_archive_suggests_a_name() {
        assert_eq!(archive_name("/var/run/store/Chroots/alpine-20261108-1640.tar.gz"), "alpine-20261108-1640");
        assert_eq!(archive_name("/var/run/store/debian 13.tar"), "debian13");
    }

    #[test]
    fn a_size_is_typed_in_megabytes_or_gigabytes() {
        assert_eq!(parse_size("700M"), Some(700 * MIB));
        assert_eq!(parse_size(" 1.5g "), Some(1536 * MIB));
        assert_eq!(parse_size("3 GB"), Some(3072 * MIB));
        assert_eq!(parse_size("800"), Some(800 * MIB));
        for bad in ["", "G", "0", "-1G", "3T", "1.2.3G"] {
            assert_eq!(parse_size(bad), None, "{bad}");
        }
    }

    #[test]
    fn sizes_are_said_as_people_say_them() {
        assert_eq!(bytes(512 * MIB), "512 MB");
        assert_eq!(bytes(2048 * MIB), "2 GB");
        assert_eq!(bytes(1536 * MIB), "1.5 GB");
        assert_eq!(bytes((4 << 30) - 4096), "4 GB");
    }
}

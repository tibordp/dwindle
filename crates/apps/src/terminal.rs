//! Terminal: shells in the chroots, and dwindle's own prompt, each in a tab of its own. The
//! home screen lists the chroots and the sessions running; a session is a grid over the
//! keyboard, with a bar above it to go between them.
//!
//! The system starts a session on a pty and hands this its master; the session lives as
//! long as that's open here, so closing a tab, or this app ending, hangs it up.

use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, RawFd};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dwindle_api::chroot::{self, Chroot, Session as Target};
use dwindle_api::system::Request;
use dwindle_term::{Term, grid};
use dwindle_ui::component::{Component, Task, Update, component};
use dwindle_ui::theme;
use dwindle_ui::widget::{Element, Keyed};
use dwindle_ui::widgets::{Align, Icon, button, column, expand, icon_button, list_item, page, row, scroll, space, text};
use tokio::io::unix::AsyncFd;
use tokio::sync::Notify;

/// What a program's output is gathered for before it's shown, so that a burst of it is one
/// update of the panel rather than many.
const GATHER: Duration = Duration::from_millis(40);
/// The most gathered at once.
const GATHER_MOST: usize = 64 << 10;
const TERM: &str = "xterm-256color";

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

#[derive(Default)]
struct State {
    chroots: Vec<Chroot>,
    error: Option<String>,
    sessions: Vec<Session>,
    /// The session shown; none is the home screen.
    shown: Option<u64>,
    next: u64,
}

#[derive(Clone)]
enum Msg {
    Listed(Vec<Chroot>),
    Open(Target, String),
    Opened(String, Arc<Mutex<Option<File>>>),
    Failed(String),
    Output(u64, Arc<Vec<u8>>),
    Ended(u64),
    Input(Vec<u8>),
    Show(Option<u64>),
    Close(u64),
}

fn resize(fd: RawFd, cols: usize, rows: usize) {
    let size = libc::winsize { ws_row: rows as u16, ws_col: cols as u16, ws_xpixel: 0, ws_ypixel: 0 };
    unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, &size) };
}

/// What the program writes next, gathered for a moment; `Ended` once it's gone.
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
            // Then whatever else comes within a moment.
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

fn list() -> Task<Msg> {
    Task::future(async {
        match tokio::task::spawn_blocking(chroot::list).await {
            Ok(Ok(chroots)) => Msg::Listed(chroots),
            Ok(Err(e)) => Msg::Failed(e.to_string()),
            Err(e) => Msg::Failed(e.to_string()),
        }
    })
}

impl Component for Terminal {
    type State = State;
    type Msg = Msg;
    type Out = Request;

    fn mount(&self, _state: &mut State) -> Task<Msg> {
        list()
    }

    fn update(&self, state: &mut State, msg: Msg) -> Update<Msg, Request> {
        match msg {
            Msg::Listed(chroots) => state.chroots = chroots,
            Msg::Failed(e) => state.error = Some(e),
            Msg::Open(target, label) => {
                state.error = None;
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
                        state.error = Some(e.into_parts().1.to_string());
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
        }
        Update::none()
    }

    fn view(&self, state: &State) -> Element<Msg> {
        match state.sessions.iter().find(|s| Some(s.id) == state.shown) {
            Some(session) => page(1, session_view(state, session)).into(),
            None => page(0, home(state)).into(),
        }
    }
}

/// The chroots, dwindle's own prompt, and the sessions there are.
fn home(state: &State) -> Element<Msg> {
    let mut items: Vec<Element<Msg>> = Vec::new();
    for session in &state.sessions {
        items.push(list_item(session.title()).icon(Icon::Play).detail("Open").on_press(Msg::Show(Some(session.id))).key(format!("session {}", session.id)));
    }
    for c in &state.chroots {
        let detail = match c.processes {
            0 => "Stopped".to_owned(),
            1 => "1 process".to_owned(),
            n => format!("{n} processes"),
        };
        items.push(list_item(c.name.clone()).icon(Icon::Server).detail(detail).on_press(Msg::Open(Target::Chroot(c.name.clone()), c.name.clone())).key(format!("chroot {}", c.name)));
    }
    items.push(list_item("dwindle").icon(Icon::Tablet).detail("dwindle's own shell").on_press(Msg::Open(Target::Prompt, "dwindle".to_owned())).key("prompt"));
    let mut content = vec![row([text("Terminal").style(theme::title()).into()]).into()];
    if let Some(e) = &state.error {
        content.push(text(e.clone()).into());
    }
    content.push(expand(scroll(column(items))).into());
    column(content).spacing(theme::SPACE_M).padding(theme::SPACE_M).into()
}

/// A bar to go between sessions, over the terminal.
fn session_view(state: &State, session: &Session) -> Element<Msg> {
    let mut bar: Vec<Element<Msg>> = vec![icon_button(Icon::Back).on_press(Msg::Show(None)).into()];
    for s in &state.sessions {
        let mut label = s.title();
        if label.chars().count() > 18 {
            label = label.chars().take(17).collect::<String>() + "…";
        }
        let tab = button(label).on_press(Msg::Show(Some(s.id)));
        let tab = if s.id == session.id { tab.primary() } else { tab };
        bar.push(tab.into());
    }
    bar.push(expand(space(0, 0)).into());
    bar.push(icon_button(Icon::Times).on_press(Msg::Close(session.id)).into());
    column([
        row(bar).spacing(theme::SPACE_S).padding(theme::SPACE_S).into(),
        // At the top: it's shorter than its room while the keyboard's up.
        expand(row([space(theme::SPACE_S, 0).into(), expand(grid(session.term.clone(), Msg::Input)).into(), space(theme::SPACE_S, 0).into()]).align(Align::Start))
            .key(format!("grid {}", session.id)),
    ])
    .into()
}

pub fn root() -> Element<Request> {
    component(Terminal)
}

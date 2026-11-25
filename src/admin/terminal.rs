//! A session's terminal, or a stand-in for one: an SSH channel ([`Ssh`]) or the USB serial
//! tty (in [`super::console`]). The shell's prompt runs over one ([`super::repl::serve`]), and so
//! does a command run as SSH's: either way, a command that needs the terminal for as long as it
//! runs takes it over ([`take_over`]) and gives it back when it's done. That's a program in a
//! chroot, on a pty of its own or three pipes, and the log as it's written.

use std::io;

use russh::server::Msg;
use russh::{Channel, ChannelMsg, ChannelReadHalf, ChannelWriteHalf, Sig};

#[cfg(feature = "chroots")]
use crate::chroots::Who;

/// Input from the other end.
pub enum Input {
    Data(Vec<u8>),
    /// The window is this big now.
    Resize { cols: u32, rows: u32 },
    /// A signal, by number, for the running program.
    Signal(i32),
    /// Nothing more will be typed, though the other end is still there.
    Eof,
    /// The other end is gone.
    HungUp,
}

#[allow(async_fn_in_trait)]
pub trait Terminal {
    /// The next input from the other end.
    async fn input(&mut self) -> Input;
    async fn output(&self, bytes: &[u8]) -> io::Result<()>;
    /// A program's stderr, where that's kept apart, as SSH's extended data is.
    async fn error(&self, bytes: &[u8]) -> io::Result<()> {
        self.output(bytes).await
    }
    /// Whether it's a terminal, not a pipe: lines end in CRLF, and keys are keys.
    fn is_terminal(&self) -> bool;
    /// Its type, for `TERM`, and its size, as columns and rows.
    fn kind(&self) -> &str;
    fn size(&self) -> (u32, u32);
}

/// The terminal type and size `pty-req` asked for.
#[derive(Clone, Debug)]
pub struct Pty {
    pub term: String,
    pub cols: u32,
    pub rows: u32,
}

/// An SSH channel, with the terminal its client asked for, if it did.
pub struct Ssh {
    incoming: ChannelReadHalf,
    outgoing: ChannelWriteHalf<Msg>,
    pty: Option<Pty>,
}

impl Ssh {
    pub fn new(channel: Channel<Msg>, pty: Option<Pty>) -> Ssh {
        let (incoming, outgoing) = channel.split();
        Ssh { incoming, outgoing, pty }
    }

    /// Ends the channel with an exit status.
    pub async fn finish(self, status: u32) {
        let _ = self.outgoing.exit_status(status).await;
        let _ = self.outgoing.eof().await;
        let _ = self.outgoing.close().await;
    }
}

impl Terminal for Ssh {
    async fn input(&mut self) -> Input {
        loop {
            return match self.incoming.wait().await {
                Some(ChannelMsg::Data { data }) => Input::Data(data.to_vec()),
                Some(ChannelMsg::WindowChange { col_width, row_height, .. }) => {
                    if let Some(pty) = &mut self.pty {
                        (pty.cols, pty.rows) = (col_width, row_height);
                    }
                    Input::Resize { cols: col_width, rows: row_height }
                }
                Some(ChannelMsg::Signal { signal }) => match number(&signal) {
                    Some(n) => Input::Signal(n),
                    None => continue,
                },
                Some(ChannelMsg::Eof) => Input::Eof,
                Some(ChannelMsg::Close) | None => Input::HungUp,
                _ => continue,
            };
        }
    }

    async fn output(&self, bytes: &[u8]) -> io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        self.outgoing.data_bytes(bytes.to_vec()).await.map_err(|e| io::Error::other(e.to_string()))
    }

    async fn error(&self, bytes: &[u8]) -> io::Result<()> {
        if self.pty.is_some() {
            return self.output(bytes).await;
        }
        self.outgoing.extended_data_bytes(1, bytes.to_vec()).await.map_err(|e| io::Error::other(e.to_string()))
    }

    fn is_terminal(&self) -> bool {
        self.pty.is_some()
    }

    fn kind(&self) -> &str {
        self.pty.as_ref().map_or("", |p| &p.term)
    }

    fn size(&self) -> (u32, u32) {
        self.pty.as_ref().map_or((80, 24), |p| (p.cols, p.rows))
    }
}

fn number(signal: &Sig) -> Option<i32> {
    Some(match signal {
        Sig::ABRT => libc::SIGABRT,
        Sig::ALRM => libc::SIGALRM,
        Sig::FPE => libc::SIGFPE,
        Sig::HUP => libc::SIGHUP,
        Sig::ILL => libc::SIGILL,
        Sig::INT => libc::SIGINT,
        Sig::KILL => libc::SIGKILL,
        Sig::PIPE => libc::SIGPIPE,
        Sig::QUIT => libc::SIGQUIT,
        Sig::SEGV => libc::SIGSEGV,
        Sig::TERM => libc::SIGTERM,
        Sig::USR1 => libc::SIGUSR1,
        Sig::Custom(name) if name == "USR2" => libc::SIGUSR2,
        Sig::Custom(_) => return None,
    })
}

/// A command that takes the terminal over.
pub enum Takeover {
    /// `log -f`: the log as it's written, until ^C on a terminal, or the other end going.
    Follow,
    /// A command that reads stdin, given it from the keyboard: a line not shown as it's typed, or
    /// lines until ^D.
    Typed(Typed),
    /// `chroot run`.
    #[cfg(feature = "chroots")]
    Chroot { name: String, who: Who, command: Vec<String> },
    /// `chroot create`: an image of so many bytes, where given or on the store.
    #[cfg(feature = "chroots")]
    ChrootCreate { name: String, bytes: u64, image: Option<String>, quick: bool },
    /// `chroot import`: a tar archive from a file, an `https://` URL, or `-`, stdin.
    #[cfg(feature = "chroots")]
    ChrootImport { name: String, from: String },
    /// `chroot export`: a gzipped tar archive, to a file, or without one, to stdout.
    #[cfg(feature = "chroots")]
    ChrootExport { name: String, to: Option<String> },
}

/// The input to prompt for, for a command that reads stdin.
pub struct Typed {
    pub line: String,
    pub prompt: &'static str,
    /// One line, not shown; else lines, shown, until ^D.
    pub secret: bool,
    /// Asked for twice, and the two have to agree.
    pub twice: bool,
}

/// How a takeover ended.
pub enum Ended {
    Status(u32),
    /// The other end went: nothing more is to be said to it.
    HungUp,
}

/// Runs `what` with the terminal, until it's done. `typed` is the input after its line, which
/// is the program's if it has a terminal. `stdin` says whether a program without one gets the
/// input, as SSH's command does, or nothing, as from the prompt reading a pipe, where the
/// input is the prompt's.
#[cfg_attr(not(feature = "chroots"), allow(unused_variables))]
pub async fn take_over(term: &mut impl Terminal, what: Takeover, typed: Vec<u8>, stdin: bool) -> Ended {
    match what {
        Takeover::Follow => follow(term).await,
        Takeover::Typed(typed_in) => run_typed(term, typed_in, typed).await,
        #[cfg(feature = "chroots")]
        chroot => {
            let ended = match chroot {
                Takeover::Chroot { name, who, command } if term.is_terminal() => program::on_pty(term, name, who, command, typed).await,
                Takeover::Chroot { name, who, command } => {
                    let feed = if stdin { program::Feed::Client } else { program::Feed::Nothing };
                    program::on_pipes(term, name, who, program::Job::Run(command), feed, program::Out::Client).await
                }
                Takeover::ChrootCreate { name, bytes, image, quick } => program::create(term, name, bytes, image, quick).await,
                Takeover::ChrootImport { name, from } => program::import(term, name, from, stdin).await,
                Takeover::ChrootExport { name, to } => program::export(term, name, to).await,
                Takeover::Follow | Takeover::Typed(_) => unreachable!(),
            };
            match ended {
                Ok(ended) => ended,
                Err(e) => {
                    let eol = if term.is_terminal() { "\r\n" } else { "\n" };
                    match term.error(format!("chroot: {e}{eol}").as_bytes()).await {
                        Ok(()) => Ended::Status(1),
                        Err(_) => Ended::HungUp,
                    }
                }
            }
        }
    }
}

/// Prompts for the input `typed_in` reads, and runs it with that, passing on its output.
async fn run_typed(term: &mut impl Terminal, what: Typed, typed: Vec<u8>) -> Ended {
    let mut keys = typed;
    let input = match ask(term, what.prompt, what.secret, &mut keys).await {
        Asked::Got(input) => input,
        Asked::Cancelled => return Ended::Status(130),
        Asked::HungUp => return Ended::HungUp,
    };
    if what.twice {
        match ask(term, "again: ", what.secret, &mut keys).await {
            Asked::Got(again) if again == input => {}
            Asked::Got(_) => {
                return if term.output(b"they don't match\r\n").await.is_ok() { Ended::Status(1) } else { Ended::HungUp };
            }
            Asked::Cancelled => return Ended::Status(130),
            Asked::HungUp => return Ended::HungUp,
        }
    }
    let out = super::shell::run(&what.line, &input).await;
    if term.output(&lines_for(term, &String::from_utf8_lossy(&out.bytes))).await.is_err() {
        return Ended::HungUp;
    }
    super::ssh::after(out.after);
    Ended::Status(out.status)
}

enum Asked {
    Got(Vec<u8>),
    /// ^C, or ^D with nothing typed.
    Cancelled,
    HungUp,
}

/// The text typed after `prompt`: a line, not shown, if `secret`, else lines until ^D. Arrows
/// and the like are left out; Backspace works within a line. `keys` holds the keys typed
/// already, and keeps the keys typed after.
async fn ask(term: &mut impl Terminal, prompt: &str, secret: bool, keys: &mut Vec<u8>) -> Asked {
    let (mut text, mut line_start, mut escape) = (Vec::new(), 0usize, false);
    if term.output(prompt.as_bytes()).await.is_err() {
        return Asked::HungUp;
    }
    loop {
        if keys.is_empty() {
            match term.input().await {
                Input::Data(data) => *keys = data,
                Input::HungUp => return Asked::HungUp,
                _ => continue,
            }
        }
        let mut echo = Vec::new();
        let mut done = None;
        let mut used = 0;
        for &b in keys.iter() {
            used += 1;
            if escape {
                // To the end of an escape sequence: a letter or ~.
                escape = !(b.is_ascii_alphabetic() || b == b'~');
                continue;
            }
            match b {
                0x1b => escape = true,
                0x03 => {
                    echo.extend_from_slice(b"^C\r\n");
                    done = Some(Asked::Cancelled);
                }
                0x04 if secret || text.len() == line_start => {
                    echo.extend_from_slice(b"\r\n");
                    done = Some(if text.is_empty() { Asked::Cancelled } else { Asked::Got(std::mem::take(&mut text)) });
                }
                b'\r' | b'\n' if secret => {
                    echo.extend_from_slice(b"\r\n");
                    done = Some(Asked::Got(std::mem::take(&mut text)));
                }
                b'\r' => {
                    text.push(b'\n');
                    line_start = text.len();
                    echo.extend_from_slice(b"\r\n");
                }
                // The LF after a CR, or alone.
                b'\n' => {}
                0x7f | 0x08 => {
                    if text.len() > line_start {
                        // A whole character, however many bytes.
                        while let Some(last) = text.pop() {
                            if last & 0xc0 != 0x80 {
                                break;
                            }
                        }
                        if !secret {
                            echo.extend_from_slice(b"\x08 \x08");
                        }
                    }
                }
                b if b < 0x20 => {}
                b => {
                    text.push(b);
                    if !secret {
                        echo.push(b);
                    }
                }
            }
            if done.is_some() {
                break;
            }
        }
        keys.drain(..used);
        if term.output(&echo).await.is_err() {
            return Asked::HungUp;
        }
        if let Some(done) = done {
            return done;
        }
    }
}

/// On a terminal, lines end in CRLF.
fn lines_for(term: &impl Terminal, text: &str) -> Vec<u8> {
    if term.is_terminal() { text.replace('\n', "\r\n").into_bytes() } else { text.as_bytes().to_vec() }
}

/// The recent log, then every new line, until ^C on a terminal or the other end going. EOF only
/// means there's nothing to type (`ssh -n`, or stdin from `/dev/null`).
async fn follow(term: &mut impl Terminal) -> Ended {
    let mut lines = crate::sys::log::subscribe();
    let mut backlog = crate::sys::log::recent(20).join("\n");
    backlog.push('\n');
    if term.output(&lines_for(term, &backlog)).await.is_err() {
        return Ended::HungUp;
    }
    loop {
        tokio::select! {
            line = lines.recv() => {
                let text = match line {
                    Ok(line) => line.to_string(),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => format!("[{n} lines dropped]\n"),
                    Err(_) => return Ended::Status(0),
                };
                if term.output(&lines_for(term, &text)).await.is_err() {
                    return Ended::HungUp;
                }
            }
            input = term.input() => match input {
                Input::Data(data) if term.is_terminal() && data.contains(&0x03) => {
                    return if term.output(b"^C\r\n").await.is_ok() { Ended::Status(0) } else { Ended::HungUp };
                }
                Input::HungUp => return Ended::HungUp,
                _ => {}
            },
        }
    }
}

/// A session for an app's terminal, by `dwindle:chroot`: `session` on a new pty of `cols`
/// by `rows` for a terminal of type `term`, and the pty's master, which is all there is of
/// it here afterwards. A chroot's shell is spawned on the slave as `chroot run` would; dwindle's
/// own prompt runs here, over the slave, until the master's closed.
#[cfg(feature = "chroots")]
pub async fn session(session: dwindle_api::chroot::Session, term: String, cols: u16, rows: u16) -> io::Result<std::os::fd::OwnedFd> {
    use dwindle_api::chroot::Session;
    let (master, slave) = crate::sys::pty::open(cols, rows)?;
    match session {
        Session::Chroot { name, root } => {
            let streams = (slave.try_clone()?, slave.try_clone()?, slave);
            let who = if root { Who::Root } else { Who::Default };
            tokio::task::spawn_blocking(move || crate::chroots::spawn(&name, &who, crate::chroots::What::Run(&[]), Some(&term), streams.0.into(), streams.1.into(), streams.2.into()))
                .await
                .unwrap_or_else(|e| Err(io::Error::other(e)))?;
        }
        Session::Prompt => {
            crate::sys::pty::make_raw(&slave)?;
            let flags = unsafe { libc::fcntl(std::os::fd::AsRawFd::as_raw_fd(&slave), libc::F_GETFL) };
            unsafe { libc::fcntl(std::os::fd::AsRawFd::as_raw_fd(&slave), libc::F_SETFL, flags | libc::O_NONBLOCK) };
            // A File, open until the AsyncFd's dropped, as `register` asks.
            let tty = unsafe { tokio::io::unix::AsyncFd::register(slave) }.map_err(|e| e.into_parts().1)?;
            tokio::spawn(async move {
                let mut slave = Slave { tty, kind: term };
                super::repl::serve(&mut slave).await;
            });
        }
    }
    Ok(master)
}

/// A pty's slave end as a session's terminal: dwindle's prompt in the terminal app. The
/// window's size is the one the master last set; changes to it aren't told.
#[cfg(feature = "chroots")]
struct Slave {
    tty: tokio::io::unix::AsyncFd<std::fs::File>,
    kind: String,
}

#[cfg(feature = "chroots")]
impl Terminal for Slave {
    async fn input(&mut self) -> Input {
        use std::io::Read as _;
        let mut buf = [0u8; 1024];
        loop {
            let Ok(mut ready) = self.tty.readable().await else { return Input::HungUp };
            match ready.try_io(|tty| tty.get_ref().read(&mut buf)) {
                Ok(Ok(n)) if n > 0 => return Input::Data(buf[..n].to_vec()),
                // EIO: the master's closed.
                Ok(_) => return Input::HungUp,
                Err(_would_block) => {}
            }
        }
    }

    async fn output(&self, mut bytes: &[u8]) -> io::Result<()> {
        use std::io::Write as _;
        while !bytes.is_empty() {
            let mut ready = self.tty.writable().await?;
            if let Ok(written) = ready.try_io(|tty| tty.get_ref().write(bytes)) {
                bytes = &bytes[written?..];
            }
        }
        Ok(())
    }

    fn is_terminal(&self) -> bool {
        true
    }

    fn kind(&self) -> &str {
        &self.kind
    }

    fn size(&self) -> (u32, u32) {
        let (cols, rows) = crate::sys::pty::size(self.tty.get_ref());
        (u32::from(cols.max(1)), u32::from(rows.max(1)))
    }
}

/// A program in a chroot, with the terminal.
#[cfg(feature = "chroots")]
mod program {
    use std::fs::File;
    use std::io;
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::process::Stdio;

    use tokio::io::unix::AsyncFd;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::unix::pipe;

    use super::{Ended, Input, Terminal};
    use crate::chroots::{self, Who};
    use crate::sys::process;

    /// As a shell has it: the exit code, or 128 and the signal that ended it.
    fn exit_code(status: process::Status) -> u32 {
        let raw = status.0;
        if libc::WIFEXITED(raw) { libc::WEXITSTATUS(raw) as u32 } else { 128 + libc::WTERMSIG(raw) as u32 }
    }

    /// The helper's job, as [`chroots::What`] but its own.
    pub(super) enum Job {
        Run(Vec<String>),
        Unpack,
        Pack,
    }

    /// The stdin of a program without a terminal.
    pub(super) enum Feed {
        /// The client's input, until its EOF.
        Client,
        Nothing,
        File(File),
        /// The body of an `https://` URL, as it comes.
        Download(String),
    }

    /// Where its stdout goes. Its stderr goes to the client either way.
    pub(super) enum Out {
        Client,
        File(File),
    }

    async fn spawn(name: String, who: Who, job: Job, terminal: Option<String>, streams: [Stdio; 3]) -> io::Result<process::Running> {
        tokio::task::spawn_blocking(move || {
            let [stdin, stdout, stderr] = streams;
            let what = match &job {
                Job::Run(command) => chroots::What::Run(command),
                Job::Unpack => chroots::What::Unpack,
                Job::Pack => chroots::What::Pack,
            };
            chroots::spawn(&name, &who, what, terminal.as_deref(), stdin, stdout, stderr)
        })
        .await
        .unwrap_or_else(|e| Err(io::Error::other(e)))
    }

    /// A program's output, for the terminal: on one, lines end in CRLF.
    fn shown(term: &impl Terminal, bytes: &[u8]) -> Vec<u8> {
        if !term.is_terminal() {
            return bytes.to_vec();
        }
        let mut out = Vec::with_capacity(bytes.len());
        for &b in bytes {
            if b == b'\n' {
                out.push(b'\r');
            }
            out.push(b);
        }
        out
    }

    /// Three pipes, or stand-ins for them: stdin fed as it comes, and closed at EOF;
    /// stdout and stderr sent until both have ended, and the program has, as OpenSSH does. With
    /// nothing from the client for stdin, nothing that comes in is read, so the other end going is
    /// only seen once it's done.
    pub(super) async fn on_pipes(term: &mut impl Terminal, name: String, who: Who, job: Job, feed: Feed, out_to: Out) -> io::Result<Ended> {
        let (stdin_read, stdin_write) = io::pipe()?;
        let (out_read, out_write) = io::pipe()?;
        let (err_read, err_write) = io::pipe()?;
        let from_client = matches!(feed, Feed::Client);
        let (program_stdin, download): (Stdio, _) = match feed {
            Feed::Client => (stdin_read.into(), None),
            Feed::Nothing => (Stdio::null(), None),
            Feed::File(file) => (file.into(), None),
            Feed::Download(url) => (stdin_read.into(), Some(url)),
        };
        let is_download = download.is_some();
        let (program_stdout, mut out_open): (Stdio, _) = match out_to {
            Out::Client => (out_write.into(), true),
            Out::File(file) => (file.into(), false),
        };
        let running = spawn(name, who, job, None, [program_stdin, program_stdout, err_write.into()]).await?;
        let mut feeding = pipe::Sender::from_owned_fd(OwnedFd::from(stdin_write))?;
        let mut out = pipe::Receiver::from_owned_fd(OwnedFd::from(out_read))?;
        let mut err = pipe::Receiver::from_owned_fd(OwnedFd::from(err_read))?;
        let pid = running.pid as i32;
        let mut ended = running.ended;
        // Its own task, so that a program not reading doesn't hold the rest up.
        let (feed, mut fed) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        let mut feed = from_client.then_some(feed);
        let downloading = tokio::spawn(async move {
            match download {
                Some(url) => dwindle_api::http::download(&url, &mut feeding).await.map(Some),
                None => {
                    while let Some(bytes) = fed.recv().await {
                        if feeding.write_all(&bytes).await.is_err() {
                            break;
                        }
                    }
                    Ok(None)
                }
            }
        });
        let (mut err_open, mut status) = (true, None);
        let (mut out_buf, mut err_buf) = (vec![0u8; 4096], vec![0u8; 4096]);
        while out_open || err_open || status.is_none() {
            tokio::select! {
                read = out.read(&mut out_buf), if out_open => match read {
                    Ok(n) if n > 0 => if term.output(&shown(term, &out_buf[..n])).await.is_err() { return Ok(hang_up(pid, status)) },
                    _ => out_open = false,
                },
                read = err.read(&mut err_buf), if err_open => match read {
                    Ok(n) if n > 0 => if term.error(&shown(term, &err_buf[..n])).await.is_err() { return Ok(hang_up(pid, status)) },
                    _ => err_open = false,
                },
                reaped = &mut ended, if status.is_none() => status = Some(reaped.map_or(1, exit_code)),
                // Without stdin, the input is the prompt's, and stays where it is for it.
                input = term.input(), if from_client => match input {
                    Input::Data(data) => {
                        if let Some(feed) = &feed {
                            let _ = feed.send(data);
                        }
                    }
                    Input::Eof => feed = None,
                    Input::Signal(n) => {
                        unsafe { libc::kill(pid, n) };
                    }
                    Input::HungUp => return Ok(hang_up(pid, status)),
                    Input::Resize { .. } => {}
                },
            }
        }
        // Feeding from the client ends with the program, whether the client's said EOF or not.
        drop(feed);
        if !downloading.is_finished() && !is_download {
            downloading.abort();
        }
        // A failed download is the error to report, however the program took the data it got.
        if is_download && let Ok(Err(e)) = downloading.await {
            let eol = if term.is_terminal() { "\r\n" } else { "\n" };
            return match term.error(format!("downloading: {e}{eol}").as_bytes()).await {
                Ok(()) => Ok(Ended::Status(1)),
                Err(_) => Ok(Ended::HungUp),
            };
        }
        Ok(Ended::Status(status.unwrap_or(1)))
    }

    /// `chroot create`: the image written with its progress shown as it goes, on a terminal as a
    /// line that changes, else every quarter.
    pub(super) async fn create(term: &mut impl Terminal, name: String, bytes: u64, image: Option<String>, quick: bool) -> io::Result<Ended> {
        let _awake = crate::power::hold("chroot create").keep_running();
        let (said, mut hear) = tokio::sync::mpsc::unbounded_channel::<(u64, u64)>();
        let mut making = tokio::task::spawn_blocking(move || chroots::create(&name, bytes, image.as_deref(), quick, |done, total| { let _ = said.send((done, total)); }));
        let mut last = 0;
        let made = loop {
            tokio::select! {
                made = &mut making => break made.unwrap_or_else(|e| Err(io::Error::other(e))),
                Some((done, total)) = hear.recv() => {
                    let (done_mib, total_mib) = (done >> 20, total >> 20);
                    let line = if term.is_terminal() {
                        Some(format!("\rwriting the image: {done_mib} of {total_mib} MiB"))
                    } else {
                        let quarter = done * 4 / total.max(1);
                        (quarter > last).then(|| { last = quarter; format!("writing the image: {done_mib} of {total_mib} MiB\n") })
                    };
                    if let Some(line) = line && term.output(line.as_bytes()).await.is_err() {
                        // It carries on: a half-made image is worse than an unwatched one.
                        let _ = making.await;
                        return Ok(Ended::HungUp);
                    }
                }
            }
        };
        let eol = if term.is_terminal() { "\r\n" } else { "\n" };
        let path = made?;
        let start = if term.is_terminal() { eol } else { "" };
        let said = format!("{start}created {path}{eol}");
        Ok(if term.output(said.as_bytes()).await.is_ok() { Ended::Status(0) } else { Ended::HungUp })
    }

    /// `chroot import`: the archive unpacked by the helper, from a file, a download, or the
    /// client's input, which it can only send as SSH's command.
    pub(super) async fn import(term: &mut impl Terminal, name: String, from: String, stdin: bool) -> io::Result<Ended> {
        let _awake = crate::power::hold("chroot import").keep_running();
        let feed = if from == "-" {
            if term.is_terminal() || !stdin {
                return Err(io::Error::other(format!("with -, stdin must be a pipe: ssh kindle chroot import {name} - < root.tar.gz")));
            }
            Feed::Client
        } else if from.starts_with("https://") {
            Feed::Download(from)
        } else if from.starts_with('/') {
            Feed::File(File::open(&from).map_err(|e| io::Error::new(e.kind(), format!("{from}: {e}")))?)
        } else {
            return Err(io::Error::other("give an absolute path, an https:// URL, or - for stdin"));
        };
        on_pipes(term, name, Who::Root, Job::Unpack, feed, Out::Client).await
    }

    /// `chroot export`: the image packed by the helper, into a new file or to the client, which
    /// can only take it in a file or a pipe.
    pub(super) async fn export(term: &mut impl Terminal, name: String, to: Option<String>) -> io::Result<Ended> {
        let _awake = crate::power::hold("chroot export").keep_running();
        let out = match to {
            Some(path) if path.starts_with('/') => Out::File(File::create_new(&path).map_err(|e| io::Error::new(e.kind(), format!("{path}: {e}")))?),
            Some(_) => return Err(io::Error::other("PATH must be absolute")),
            None if term.is_terminal() => {
                return Err(io::Error::other(format!("won't write an archive to a terminal: chroot export {name} PATH, or ssh kindle chroot export {name} > root.tar.gz")));
            }
            None => Out::Client,
        };
        on_pipes(term, name, Who::Root, Job::Pack, Feed::Nothing, out).await
    }

    fn hang_up(pid: i32, status: Option<u32>) -> Ended {
        if status.is_none() {
            unsafe { libc::kill(pid, libc::SIGHUP) };
        }
        Ended::HungUp
    }

    /// On a pty whose master stays here: everything goes through it, keys included, so ^C is the
    /// program's. It's over when the program has ended and its output has been sent; dropping the
    /// master then hangs up any processes it left behind. Hanging up does the same sooner.
    pub(super) async fn on_pty(term: &mut impl Terminal, name: String, who: Who, command: Vec<String>, typed: Vec<u8>) -> io::Result<Ended> {
        let (cols, rows) = term.size();
        let (master, slave) = crate::sys::pty::open(cols as u16, rows as u16)?;
        let streams = [slave.try_clone()?.into(), slave.try_clone()?.into(), slave.into()];
        let running = spawn(name, who, Job::Run(command), Some(term.kind().to_owned()), streams).await?;
        let flags = unsafe { libc::fcntl(master.as_raw_fd(), libc::F_GETFL) };
        unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) };
        // An OwnedFd, open until the AsyncFd's dropped, as `register` asks.
        let master = unsafe { AsyncFd::register(master) }.map_err(|e| e.into_parts().1)?;
        let mut ended = running.ended;
        let mut pending = typed;
        let mut buf = vec![0u8; 4096];
        // Once nothing has the slave open, reading says so at once, forever.
        let mut closed = false;
        let read = |buf: &mut [u8]| {
            let n = unsafe { libc::read(master.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
        };
        let status = loop {
            tokio::select! {
                ready = master.readable(), if !closed => {
                    let mut guard = ready?;
                    match guard.try_io(|_| read(&mut buf)) {
                        Ok(Ok(n)) if n > 0 => if term.output(&buf[..n]).await.is_err() { return Ok(Ended::HungUp) },
                        // EIO: nothing has the slave open any more.
                        Ok(_) => closed = true,
                        Err(_would_block) => {}
                    }
                }
                ready = master.writable(), if !pending.is_empty() => {
                    let mut guard = ready?;
                    if let Ok(Ok(n)) = guard.try_io(|m| {
                        let n = unsafe { libc::write(m.as_raw_fd(), pending.as_ptr().cast(), pending.len()) };
                        if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
                    }) {
                        pending.drain(..n);
                    }
                }
                reaped = &mut ended => break reaped.map_or(1, exit_code),
                input = term.input() => match input {
                    Input::Data(data) => pending.extend_from_slice(&data),
                    Input::Resize { cols, rows } => crate::sys::pty::resize(master.get_ref(), cols as u16, rows as u16),
                    Input::Signal(n) => {
                        // To the foreground process group on the terminal, as a key would.
                        let mut front: libc::pid_t = 0;
                        if unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCGPGRP, &mut front) } == 0 {
                            unsafe { libc::kill(-front, n) };
                        }
                    }
                    Input::Eof => {}
                    // Dropping the master hangs the session up.
                    Input::HungUp => return Ok(Ended::HungUp),
                },
            }
        };
        // Output it wrote before it ended, which is still in the master.
        while let Ok(n) = read(&mut buf) {
            if n == 0 || term.output(&buf[..n]).await.is_err() {
                break;
            }
        }
        Ok(Ended::Status(status))
    }
}

#[cfg(test)]
pub mod testing {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use super::*;

    /// A terminal that's typed at as a test says, and keeps the text it's shown.
    pub struct Scripted {
        typed: VecDeque<Vec<u8>>,
        shown: Mutex<Vec<u8>>,
    }

    impl Scripted {
        pub fn new(typed: Vec<&[u8]>) -> Scripted {
            Scripted { typed: typed.into_iter().map(<[u8]>::to_vec).collect(), shown: Mutex::default() }
        }

        pub fn shown(&self) -> String {
            String::from_utf8_lossy(&self.shown.lock().unwrap()).into_owned()
        }
    }

    impl Terminal for Scripted {
        async fn input(&mut self) -> Input {
            // Let the running command get going first, as someone typing would.
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            self.typed.pop_front().map_or(Input::HungUp, Input::Data)
        }

        async fn output(&self, bytes: &[u8]) -> io::Result<()> {
            self.shown.lock().unwrap().extend_from_slice(bytes);
            Ok(())
        }

        fn is_terminal(&self) -> bool {
            true
        }

        fn kind(&self) -> &str {
            "xterm"
        }

        fn size(&self) -> (u32, u32) {
            (80, 24)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::Scripted;
    use super::*;

    async fn asked(typed: Vec<&[u8]>, secret: bool) -> (Option<String>, String) {
        let mut term = Scripted::new(typed);
        let mut keys = Vec::new();
        let got = match ask(&mut term, "> ", secret, &mut keys).await {
            Asked::Got(text) => Some(String::from_utf8(text).unwrap()),
            Asked::Cancelled => None,
            Asked::HungUp => panic!("hung up"),
        };
        (got, term.shown())
    }

    #[tokio::test]
    async fn a_secret_is_one_line_and_not_shown() {
        let (got, shown) = asked(vec![b"hunter", b"2\x7f3\r\nrest"], true).await;
        assert_eq!(got.as_deref(), Some("hunter3"));
        assert_eq!(shown, "> \r\n");
    }

    #[tokio::test]
    async fn lines_go_on_until_ctrl_d_and_are_shown() {
        let (got, shown) = asked(vec![b"ssh-ed25519 AAAA k\x1b[D\r", b"caf\xc3\xa9\x7fe\r\x04"], false).await;
        assert_eq!(got.as_deref(), Some("ssh-ed25519 AAAA k\ncafe\n"));
        assert_eq!(shown, "> ssh-ed25519 AAAA k\r\ncaf\u{e9}\x08 \x08e\r\n\r\n");
    }

    #[tokio::test]
    async fn ctrl_c_or_nothing_is_nothing() {
        assert_eq!(asked(vec![b"half\x03"], false).await.0, None);
        assert_eq!(asked(vec![b"\x04"], true).await.0, None);
    }
}

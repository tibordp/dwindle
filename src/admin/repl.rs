//! Interactive sessions in front of [`shell::run`]. On a terminal (the
//! client asked for a pty) it is a line editor: echo, cursor movement,
//! history shared by every session until reboot, and tab completion. From
//! a pipe (`ssh kindle < script`) it runs the lines it reads and answers
//! with their output alone, no prompt or echo, ending at EOF with the
//! last command's status.

use std::collections::VecDeque;
use std::sync::Mutex;

use super::shell::{self, After, Output};
use crate::sys::control;

const PROMPT: &str = "dwindle> ";
const MAX_LINE: usize = 1024;
const HISTORY_LEN: usize = 200;

/// Oldest first.
static HISTORY: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

fn history() -> std::sync::MutexGuard<'static, VecDeque<String>> {
    HISTORY.lock().unwrap_or_else(|e| e.into_inner())
}

/// Lines starting with a space stay out of it, as in bash.
fn remember(line: &str) {
    let mut history = history();
    if line.trim().is_empty() || line.starts_with(' ') || history.back().is_some_and(|l| l == line) {
        return;
    }
    if history.len() == HISTORY_LEN {
        history.pop_front();
    }
    history.push_back(line.to_owned());
}

fn crlf(text: &str) -> Vec<u8> {
    text.replace('\n', "\r\n").into_bytes()
}

/// What feeding input to a [`Session`] produced.
#[derive(Default)]
pub struct Reply {
    /// To send back.
    pub output: Vec<u8>,
    /// For the transport to carry out once `output` is on its way.
    pub after: Vec<After>,
    /// The session is over: the user logged out, or the input ended.
    pub done: bool,
    /// The last command's exit status.
    pub status: u32,
}

#[derive(Default)]
enum Escape {
    #[default]
    None,
    Esc,
    /// Inside `ESC [`, with the parameters so far.
    Csi(Vec<u8>),
    /// After `ESC O`.
    Ss3,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Key {
    Char(char),
    Enter,
    Backspace,
    Delete,
    Left,
    Right,
    Home,
    End,
    Up,
    Down,
    Tab,
    Interrupt,
    Eof,
    KillBefore,
    KillAfter,
    WordBack,
    Clear,
}

/// The line being typed on a terminal.
#[derive(Default)]
struct Editor {
    line: Vec<char>,
    cursor: usize,
    escape: Escape,
    /// A character's first bytes, until the rest arrive.
    utf8: Vec<u8>,
    /// The last byte was a CR: a LF right after it is the same Enter.
    cr: bool,
    /// How far back Up has gone, and the line that was being typed.
    browsing: Option<(usize, Vec<char>)>,
}

impl Editor {
    /// The key `b` completes, if any.
    fn decode(&mut self, b: u8) -> Option<Key> {
        use Key::*;
        let cr = std::mem::replace(&mut self.cr, b == b'\r');
        match std::mem::take(&mut self.escape) {
            Escape::None => {}
            Escape::Esc => {
                match b {
                    b'[' => self.escape = Escape::Csi(Vec::new()),
                    b'O' => self.escape = Escape::Ss3,
                    _ => {}
                }
                return None;
            }
            Escape::Ss3 => {
                return match b {
                    b'A' => Some(Up),
                    b'B' => Some(Down),
                    b'C' => Some(Right),
                    b'D' => Some(Left),
                    b'H' => Some(Home),
                    b'F' => Some(End),
                    _ => None,
                };
            }
            Escape::Csi(mut params) => {
                if !(0x40..=0x7e).contains(&b) {
                    params.push(b);
                    if params.len() < 16 {
                        self.escape = Escape::Csi(params);
                    }
                    return None;
                }
                return match (b, params.as_slice()) {
                    (b'A', _) => Some(Up),
                    (b'B', _) => Some(Down),
                    (b'C', _) => Some(Right),
                    (b'D', _) => Some(Left),
                    (b'H', _) | (b'~', b"1" | b"7") => Some(Home),
                    (b'F', _) | (b'~', b"4" | b"8") => Some(End),
                    (b'~', b"3") => Some(Delete),
                    _ => None,
                };
            }
        }
        match b {
            0x1b => {
                self.escape = Escape::Esc;
                None
            }
            b'\n' if cr => None,
            b'\r' | b'\n' => Some(Enter),
            0x7f | 0x08 => Some(Backspace),
            0x01 => Some(Home),
            0x02 => Some(Left),
            0x03 => Some(Interrupt),
            0x04 => Some(Eof),
            0x05 => Some(End),
            0x06 => Some(Right),
            0x09 => Some(Tab),
            0x0b => Some(KillAfter),
            0x0c => Some(Clear),
            0x0e => Some(Down),
            0x10 => Some(Up),
            0x15 => Some(KillBefore),
            0x17 => Some(WordBack),
            0x20..=0x7e => Some(Char(b as char)),
            0x80.. => {
                self.utf8.push(b);
                match std::str::from_utf8(&self.utf8) {
                    Ok(s) => {
                        let c = s.chars().next();
                        self.utf8.clear();
                        c.map(Char)
                    }
                    Err(e) => {
                        if e.error_len().is_some() || self.utf8.len() >= 4 {
                            self.utf8.clear();
                        }
                        None
                    }
                }
            }
            _ => None,
        }
    }

    fn text(&self) -> String {
        self.line.iter().collect()
    }

    fn set(&mut self, line: Vec<char>) {
        self.cursor = line.len();
        self.line = line;
    }

    fn clear(&mut self) {
        self.set(Vec::new());
        self.browsing = None;
    }

    /// Applies an editing key; returns whether the line or cursor moved.
    fn edit(&mut self, key: Key) -> bool {
        let (len, at) = (self.line.len(), self.cursor);
        match key {
            Key::Char(c) if len < MAX_LINE => {
                self.line.insert(at, c);
                self.cursor += 1;
            }
            Key::Backspace if at > 0 => {
                self.line.remove(at - 1);
                self.cursor -= 1;
            }
            Key::Delete | Key::Eof if at < len => {
                self.line.remove(at);
            }
            Key::Left if at > 0 => self.cursor -= 1,
            Key::Right if at < len => self.cursor += 1,
            Key::Home => self.cursor = 0,
            Key::End => self.cursor = len,
            Key::KillBefore => {
                self.line.drain(..at);
                self.cursor = 0;
            }
            Key::KillAfter => self.line.truncate(at),
            Key::WordBack => {
                let mut from = at;
                while from > 0 && self.line[from - 1] == ' ' {
                    from -= 1;
                }
                while from > 0 && self.line[from - 1] != ' ' {
                    from -= 1;
                }
                self.line.drain(from..at);
                self.cursor = from;
            }
            Key::Up => {
                let history = history();
                let back = match &self.browsing {
                    None if !history.is_empty() => history.len() - 1,
                    Some((i, _)) if *i > 0 => i - 1,
                    _ => return false,
                };
                let draft = self.browsing.take().map_or_else(|| self.line.clone(), |(_, d)| d);
                self.browsing = Some((back, draft));
                let line = history[back].chars().collect();
                drop(history);
                self.set(line);
            }
            Key::Down => {
                let Some((i, draft)) = self.browsing.take() else { return false };
                let next = history().get(i + 1).map(|l| l.chars().collect());
                match next {
                    Some(line) => {
                        self.browsing = Some((i + 1, draft));
                        self.set(line);
                    }
                    None => self.set(draft),
                }
            }
            _ => return false,
        }
        true
    }

    /// Redraws the line and puts the cursor where it is.
    fn render(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(format!("\r{PROMPT}{}\x1b[K", self.text()).as_bytes());
        let back = self.line.len() - self.cursor;
        if back > 0 {
            out.extend_from_slice(format!("\x1b[{back}D").as_bytes());
        }
    }

    /// Completes the word before the cursor as far as it is the same for
    /// every candidate, or lists them if that's no further.
    fn complete(&mut self, out: &mut Vec<u8>) {
        let before: String = self.line[..self.cursor].iter().collect();
        let lexed = shell::lex(&before);
        let (done, partial) = match lexed.start {
            Some(_) => (&lexed.words[..lexed.words.len() - 1], lexed.words.last().map_or("", String::as_str)),
            None => (&lexed.words[..], ""),
        };
        let candidates = shell::complete(done, partial);
        let Some(first) = candidates.first() else {
            out.push(0x07);
            return;
        };
        let common = candidates.iter().fold(first.as_str(), |common, c| {
            let n = common.chars().zip(c.chars()).take_while(|(a, b)| a == b).map(|(a, _)| a.len_utf8()).sum();
            &common[..n]
        });
        let start = lexed.start.unwrap_or(self.cursor);
        let tail: Vec<char> = self.line[self.cursor..].to_vec();
        let replacement = if candidates.len() == 1 {
            let space = !first.ends_with('/') && tail.first() != Some(&' ');
            shell::quote(first) + if space { " " } else { "" }
        } else if common.len() > partial.len() {
            // Left open: the word goes on.
            let quoted = shell::quote(common);
            if quoted.ends_with('\'') && quoted != common { quoted[..quoted.len() - 1].to_owned() } else { quoted }
        } else {
            out.extend_from_slice(b"\r\n");
            out.extend(crlf(&format!("{}\n", candidates.join("  "))));
            self.render(out);
            return;
        };
        self.line.truncate(start);
        self.line.extend(replacement.chars());
        self.cursor = self.line.len();
        self.line.extend(tail);
        self.render(out);
    }
}

/// One interactive session.
pub struct Session {
    pty: bool,
    editor: Editor,
    /// From a pipe: the line read so far.
    pending: Vec<u8>,
    status: u32,
}

impl Session {
    pub fn new(pty: bool) -> Session {
        Session { pty, editor: Editor::default(), pending: Vec::new(), status: 0 }
    }

    /// The banner and the first prompt, on a terminal.
    pub fn greeting(&self) -> Vec<u8> {
        if !self.pty {
            return Vec::new();
        }
        let deadman = match control::deadman_remaining() {
            Some(d) => format!("dead-man timer: reboot in {}s; `stay` to keep running\n", d.as_secs()),
            None => String::new(),
        };
        crlf(&format!("dwindle {}: no shell here, type `help`\n{deadman}{PROMPT}", env!("CARGO_PKG_VERSION")))
    }

    pub async fn feed(&mut self, data: &[u8]) -> Reply {
        let mut reply = Reply::default();
        if self.pty {
            self.feed_terminal(data, &mut reply).await;
        } else {
            self.feed_pipe(data, &mut reply).await;
        }
        reply.status = self.status;
        reply
    }

    /// The input ended: from a pipe, the last line runs even without a
    /// newline.
    pub async fn eof(&mut self) -> Reply {
        let mut reply = Reply::default();
        if !self.pty && !self.pending.is_empty() {
            let line = String::from_utf8_lossy(&std::mem::take(&mut self.pending)).into_owned();
            self.execute(&line, &mut reply).await;
        }
        reply.done = true;
        reply.status = self.status;
        reply
    }

    async fn execute(&mut self, line: &str, reply: &mut Reply) {
        let line = line.trim();
        if line == "exit" || line == "logout" {
            reply.done = true;
            return;
        }
        if line.is_empty() {
            return;
        }
        let out = if shell::wants_stdin(line) || shell::wants_follow(line) || shell::wants_raw_stdout(line) {
            Output::with_status(format!("run this one as `ssh kindle {line}`\n"), 1)
        } else {
            shell::run(line, &[]).await
        };
        self.status = out.status;
        reply.output.extend(if self.pty { crlf(&String::from_utf8_lossy(&out.bytes)) } else { out.bytes });
        reply.after.push(out.after);
    }

    async fn feed_pipe(&mut self, data: &[u8], reply: &mut Reply) {
        for &b in data {
            if b != b'\n' {
                self.pending.push(b);
                continue;
            }
            let line = String::from_utf8_lossy(&std::mem::take(&mut self.pending)).into_owned();
            self.execute(line.trim_end_matches('\r'), reply).await;
            if reply.done {
                return;
            }
        }
    }

    async fn feed_terminal(&mut self, data: &[u8], reply: &mut Reply) {
        for &b in data {
            let Some(key) = self.editor.decode(b) else { continue };
            match key {
                Key::Enter => {
                    let line = self.editor.text();
                    self.editor.clear();
                    reply.output.extend_from_slice(b"\r\n");
                    remember(&line);
                    self.execute(&line, reply).await;
                    if reply.done {
                        return;
                    }
                    reply.output.extend_from_slice(PROMPT.as_bytes());
                }
                Key::Interrupt => {
                    self.editor.clear();
                    reply.output.extend_from_slice(format!("^C\r\n{PROMPT}").as_bytes());
                }
                Key::Eof if self.editor.line.is_empty() => {
                    reply.output.extend_from_slice(b"\r\n");
                    reply.done = true;
                    return;
                }
                Key::Clear => {
                    reply.output.extend_from_slice(b"\x1b[H\x1b[2J");
                    self.editor.render(&mut reply.output);
                }
                Key::Tab => self.editor.complete(&mut reply.output),
                key => {
                    // At the end of the line, typing and rubbing out need
                    // only the character itself, not the line again.
                    let at_end = self.editor.cursor == self.editor.line.len();
                    if !self.editor.edit(key) {
                        continue;
                    }
                    match key {
                        Key::Char(c) if at_end => reply.output.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
                        Key::Backspace if at_end => reply.output.extend_from_slice(b"\x08 \x08"),
                        _ => self.editor.render(&mut reply.output),
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(editor: &mut Editor, input: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for &b in input {
            match editor.decode(b) {
                Some(Key::Tab) => editor.complete(&mut out),
                Some(k) => {
                    editor.edit(k);
                }
                None => {}
            }
        }
        out
    }

    #[test]
    fn keys_from_escape_sequences() {
        let mut e = Editor::default();
        let keys: Vec<Key> = b"\x1b[A\x1bOB\x1b[3~\x1b[1;5C\x1b[H\r\na\xc3\xa9".iter().filter_map(|&b| e.decode(b)).collect();
        assert_eq!(keys, [Key::Up, Key::Down, Key::Delete, Key::Right, Key::Home, Key::Enter, Key::Char('a'), Key::Char('é')]);
    }

    #[test]
    fn editing_moves_and_cuts() {
        let mut e = Editor::default();
        typed(&mut e, b"wifi scna\x1b[D\x7f\x1b[Cn\x01\x1b[F");
        assert_eq!((e.text(), e.cursor), ("wifi scan".into(), 9));
        typed(&mut e, b"\x17");
        assert_eq!(e.text(), "wifi ");
        typed(&mut e, b"forget\x01\x0b");
        assert_eq!(e.text(), "");
    }

    #[test]
    fn history_goes_back_and_returns_to_the_draft() {
        for line in ["first", "second", "second", " secret"] {
            remember(line);
        }
        let mut e = Editor::default();
        typed(&mut e, b"dra");
        typed(&mut e, b"\x1b[A");
        assert_eq!(e.text(), "second");
        typed(&mut e, b"\x1b[A");
        assert_eq!(e.text(), "first");
        typed(&mut e, b"\x1b[B\x1b[B");
        assert_eq!(e.text(), "dra");
    }

    #[test]
    fn tab_completes_commands_and_lists_when_ambiguous() {
        let mut e = Editor::default();
        typed(&mut e, b"wi\t");
        assert_eq!(e.text(), "wifi ");
        typed(&mut e, b"f\t");
        assert_eq!(e.text(), "wifi forget ");
        let mut e = Editor::default();
        let out = typed(&mut e, b"s\t");
        assert_eq!(e.text(), "s");
        let listed = String::from_utf8(out).unwrap();
        assert!(listed.contains("screen") && listed.contains("settings") && listed.contains("status"), "{listed}");
        let mut e = Editor::default();
        typed(&mut e, b"pow dim\x01\x1b[C\x1b[C\x1b[C\t");
        assert_eq!((e.text(), e.cursor), ("power dim".into(), 5));
    }

    #[tokio::test]
    async fn a_pipe_runs_lines_without_echo() {
        let mut s = Session::new(false);
        assert!(s.greeting().is_empty());
        let reply = s.feed(b"help\nnosuch").await;
        assert!(String::from_utf8_lossy(&reply.output).starts_with("commands:\n"));
        assert!(!reply.done);
        let reply = s.eof().await;
        assert!(reply.done && reply.status == 127, "{}", String::from_utf8_lossy(&reply.output));
    }
}

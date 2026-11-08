//! `dwindle:chroot`: the chroots, and a terminal session in one, or at dwindle's own prompt.
//! Running anything in a chroot is as good as root, so only the terminal imports this.

use std::fs::File;

use serde::{Deserialize, Serialize};

use crate::client::client;
pub use crate::wire::Error;

pub const NAME: &str = "dwindle:chroot@0.1";
/// `() -> Vec<Chroot>`, at once.
pub const LIST: u16 = 0;
/// `(Session, String, u16, u16) -> ()`, with a pty's master alongside, once it's running.
pub const SPAWN: u16 = 1;

/// A chroot, as listed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chroot {
    pub name: String,
    pub image: String,
    /// How many processes are running in it: none is stopped.
    pub processes: u32,
}

/// What a session runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Session {
    /// The chroot's user's shell.
    Chroot(String),
    /// dwindle's own prompt.
    Prompt,
}

pub fn list() -> Result<Vec<Chroot>, Error> {
    client().call_now(NAME, LIST, &())
}

/// Starts `session` on a new pty of `cols` by `rows`, for a terminal of type `term`, and
/// returns the pty's master: what it writes is the session's input, what it reads is its
/// output. Closing it hangs the session up.
pub async fn spawn(session: Session, term: &str, cols: u16, rows: u16) -> Result<File, Error> {
    let ((), mut fds): ((), _) = client().call_taking_fds(NAME, SPAWN, &(session, term, cols, rows)).await?;
    fds.pop().map(File::from).ok_or_else(|| Error::Failed("no terminal came back".to_owned()))
}

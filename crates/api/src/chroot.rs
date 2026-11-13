//! `dwindle:chroot`: the chroots, a terminal session in one or at dwindle's own prompt, and
//! looking after them: making, stopping, exporting, removing and setting them up. Running
//! anything in a chroot is as good as root, so only the terminal imports this.
//!
//! Work that takes a while (making one, exporting one) goes on in the system as a [`Job`], whether
//! or not whoever started it is still there, and a [`Change::Chroots`](crate::changes::Change)
//! notice says when it moves on, as when a chroot is added, removed, started or stopped.

use std::fs::File;

use serde::{Deserialize, Serialize};

use crate::client::client;
pub use crate::wire::Error;

pub const NAME: &str = "dwindle:chroot@0.1";
/// `() -> Listing`, at once.
pub const LIST: u16 = 0;
/// `(Session, String, u16, u16) -> ()`, with a pty's master alongside, once it's running.
pub const SPAWN: u16 = 1;
/// `String -> u32`, once everything in it has been stopped: how many there were.
pub const STOP: u16 = 2;
/// `(String, bool) -> ()`: stops it, and removes it, with its image if `true`.
pub const REMOVE: u16 = 3;
/// `(String, Setting) -> ()`, at once.
pub const CONFIGURE: u16 = 4;
/// `New -> ()`, once it's begun: it goes on as a job.
pub const CREATE: u16 = 5;
/// `String -> String`, once it's begun, with where the archive goes: it goes on as a job.
pub const EXPORT: u16 = 6;
/// `String -> ()`, at once: forgets a job that failed.
pub const DISMISS: u16 = 7;
/// `() -> Room`, at once.
pub const ROOM: u16 = 8;

/// The chroots, and the jobs on them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Listing {
    pub chroots: Vec<Chroot>,
    pub jobs: Vec<Job>,
}

/// A chroot, as listed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Chroot {
    pub name: String,
    pub image: String,
    /// How many processes are running in it: none is stopped.
    pub processes: u32,
    /// Its distribution, as its `/etc/os-release` names it, as of when it last ran; empty if
    /// it hasn't.
    pub system: String,
    /// How big its image is, and while it's running, how much of that's in use.
    pub size: u64,
    pub used: Option<u64>,
    pub writable: bool,
    /// Whom a shell in it is, when nobody says: empty for root.
    pub user: String,
    /// The release `uname -r` gives in it: empty for the kernel's own.
    pub release: String,
    /// Whether this kernel lets a chroot have a release of its own: ours on the Paperwhite 3
    /// does, others don't.
    #[serde(default)]
    pub release_settable: bool,
    /// dwindle's mounts in it, by source: `proc`, `store` and the rest, or a path.
    pub mounts: Vec<String>,
}

/// Something being done to a chroot, or that failed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub chroot: String,
    pub doing: Doing,
    pub done: u64,
    /// The total `done` counts towards, if it's known.
    pub total: Option<u64>,
    pub failed: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Doing {
    /// Making its image, in bytes.
    Writing,
    /// Fetching its root filesystem, in bytes.
    Downloading,
    /// Unpacking an archive into it, in the archive's bytes.
    Unpacking,
    /// Making its user.
    AddingUser,
    /// Writing an archive of it, in bytes so far.
    Exporting,
}

/// The program a session runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Session {
    /// A shell in the chroot, as its user, or as root.
    Chroot { name: String, root: bool },
    /// dwindle's own prompt.
    Prompt,
}

/// One of a chroot's settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Setting {
    Writable(bool),
    /// Empty for root.
    User(String),
    /// Whether it has this of dwindle's, by source.
    Mount(String, bool),
    /// The release `uname -r` gives in it, from when it next starts: empty for the kernel's own.
    Release(String),
}

/// A chroot to make.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct New {
    pub name: String,
    pub from: Source,
    /// How big its image is.
    pub size: u64,
    /// A user to make in it, and whom its shells are: empty for none, and root.
    pub user: String,
    /// Only the blocks ext3 reads are written to the image, leaving the store's old data under
    /// the rest. Otherwise every block of the image is written, which takes minutes for gigabytes.
    pub quick: bool,
}

/// The files a new chroot starts with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Source {
    /// Alpine's minimal root filesystem, of its latest release, or edge's.
    Alpine { edge: bool },
    /// An archive, `.tar` or `.tar.gz`, by its path here.
    Archive(String),
}

/// Room on the user store, where new chroots go.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Room {
    /// Bytes free on the store, if it's here: a computer may have it.
    pub free: Option<u64>,
    /// The largest image the store can hold.
    pub most: u64,
    /// Archives on the store a chroot can be made from, by path.
    pub archives: Vec<String>,
}

pub fn list() -> Result<Listing, Error> {
    client().call_now(NAME, LIST, &())
}

/// Starts `session` on a new pty of `cols` by `rows`, for a terminal of type `term`, and
/// returns the pty's master: bytes written to it are the session's input, bytes read from it
/// are its output. Closing it hangs the session up.
pub async fn spawn(session: Session, term: &str, cols: u16, rows: u16) -> Result<File, Error> {
    let ((), mut fds): ((), _) = client().call_taking_fds(NAME, SPAWN, &(session, term, cols, rows)).await?;
    fds.pop().map(File::from).ok_or_else(|| Error::Failed("no terminal was returned".to_owned()))
}

pub async fn stop(name: &str) -> Result<u32, Error> {
    client().call(NAME, STOP, &name).await
}

pub async fn remove(name: &str, image: bool) -> Result<(), Error> {
    client().call(NAME, REMOVE, &(name, image)).await
}

pub fn configure(name: &str, setting: Setting) -> Result<(), Error> {
    client().call_now(NAME, CONFIGURE, &(name, setting))
}

pub async fn create(new: New) -> Result<(), Error> {
    client().call(NAME, CREATE, &new).await
}

pub async fn export(name: &str) -> Result<String, Error> {
    client().call(NAME, EXPORT, &name).await
}

pub fn dismiss(name: &str) -> Result<(), Error> {
    client().call_now(NAME, DISMISS, &name)
}

pub fn room() -> Result<Room, Error> {
    client().call_now(NAME, ROOM, &())
}

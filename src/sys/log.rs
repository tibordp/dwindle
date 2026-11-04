//! Logging to stderr, the kernel ring buffer and (once /var/local is mounted)
//! a file that is fsynced after every line, so it survives a hard reset.
//! The most recent lines are also kept in memory, and every line is
//! broadcast to followers (`log -f`).

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use tokio::sync::broadcast;

const RECENT: usize = 200;

struct Sinks {
    file: Option<File>,
    kmsg: Option<File>,
    /// Lines logged before the file sink was attached.
    backlog: Vec<String>,
    recent: VecDeque<String>,
}

static SINKS: Mutex<Sinks> = Mutex::new(Sinks {
    file: None,
    kmsg: None,
    backlog: Vec::new(),
    recent: VecDeque::new(),
});

static FOLLOW: LazyLock<broadcast::Sender<Arc<str>>> = LazyLock::new(|| broadcast::channel(256).0);

/// Seconds since boot.
pub fn uptime() -> f64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9
}

/// In a process that isn't PID 1: lines go to stderr as they are, for PID 1 to log.
static STDERR_ONLY: AtomicBool = AtomicBool::new(false);

/// From now on, lines only go to stderr, as they are.
pub fn to_stderr_only() {
    STDERR_ONLY.store(true, Ordering::SeqCst);
}

pub fn write(msg: &str) {
    if STDERR_ONLY.load(Ordering::SeqCst) {
        let _ = writeln!(io::stderr(), "{msg}");
        return;
    }
    let line = format!("[{:9.3}] {}\n", uptime(), msg);
    let mut sinks = SINKS.lock().unwrap_or_else(|e| e.into_inner());
    let _ = io::stderr().write_all(line.as_bytes());
    if let Some(kmsg) = sinks.kmsg.as_mut() {
        let _ = kmsg.write_all(format!("<6>dwindle: {msg}\n").as_bytes());
    }
    match sinks.file.as_mut() {
        Some(file) => {
            let _ = file.write_all(line.as_bytes());
            // A full fsync, not fdatasync: this kernel's ext3 fdatasync skips
            // the journal commit when an append only grows i_size, so the
            // line is on flash but the file's size isn't (fixed upstream in
            // 2012, "ext3: Fix fdatasync() for files with only i_size changes").
            let _ = file.sync_all();
        }
        None => sinks.backlog.push(line.clone()),
    }
    if sinks.recent.len() == RECENT {
        sinks.recent.pop_front();
    }
    sinks.recent.push_back(line.trim_end().to_owned());
    // Fails only when nobody is following.
    let _ = FOLLOW.send(line.into());
}

/// The last `n` lines logged in this run (at most 200), oldest first.
pub fn recent(n: usize) -> Vec<String> {
    let sinks = SINKS.lock().unwrap_or_else(|e| e.into_inner());
    sinks.recent.iter().skip(sinks.recent.len().saturating_sub(n)).cloned().collect()
}

/// Every line logged from now on, newline included.
pub fn subscribe() -> broadcast::Receiver<Arc<str>> {
    FOLLOW.subscribe()
}

pub fn attach_kmsg() {
    if let Ok(kmsg) = OpenOptions::new().write(true).open("/dev/kmsg") {
        SINKS.lock().unwrap_or_else(|e| e.into_inner()).kmsg = Some(kmsg);
    }
}

/// Starts logging to `path`, after flushing everything logged so far.
pub fn attach_file(path: &Path) -> io::Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    let mut sinks = SINKS.lock().unwrap_or_else(|e| e.into_inner());
    for line in sinks.backlog.drain(..) {
        file.write_all(line.as_bytes())?;
    }
    file.sync_all()?;
    sinks.file = Some(file);
    Ok(())
}

#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { $crate::sys::log::write(&format!($($arg)*)) };
}

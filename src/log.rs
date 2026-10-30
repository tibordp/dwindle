//! Logging to stderr, the kernel ring buffer and (once /var/local is mounted)
//! a file that is fsynced after every line, so it survives a hard reset.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::Mutex;

struct Sinks {
    file: Option<File>,
    kmsg: Option<File>,
    /// Lines logged before the file sink was attached.
    backlog: Vec<String>,
}

static SINKS: Mutex<Sinks> = Mutex::new(Sinks {
    file: None,
    kmsg: None,
    backlog: Vec::new(),
});

/// Seconds since boot.
pub fn uptime() -> f64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9
}

pub fn write(msg: &str) {
    let line = format!("[{:9.3}] {}\n", uptime(), msg);
    let mut sinks = SINKS.lock().unwrap_or_else(|e| e.into_inner());
    let _ = io::stderr().write_all(line.as_bytes());
    if let Some(kmsg) = sinks.kmsg.as_mut() {
        let _ = kmsg.write_all(format!("<6>dwindle: {msg}\n").as_bytes());
    }
    match sinks.file.as_mut() {
        Some(file) => {
            let _ = file.write_all(line.as_bytes());
            let _ = file.sync_data();
        }
        None => sinks.backlog.push(line),
    }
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
    file.sync_data()?;
    sinks.file = Some(file);
    Ok(())
}

#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { $crate::log::write(&format!($($arg)*)) };
}

//! Logging to stderr, the kernel ring buffer and (once /var/local is mounted)
//! a file that is fsynced after every line, so it survives a hard reset.
//! The most recent lines are also kept in memory, and every line is
//! broadcast to followers (`log -f`). On main, the kernel's own log is kept in
//! a file of its own as it's logged, for the same reason.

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

/// The kernel's log as `/dev/kmsg` gives it, written to a file as it's logged: every record
/// since the kernel started, then each as it comes, fsynced, so that a hang which ends in the
/// watchdog's reset leaves the kernel's last lines on the disk.
#[cfg(feature = "persistence")]
struct KernelLog {
    /// None on a kernel whose /dev/kmsg can't be read, before 3.5, as the Kindle 4's 2.6.31:
    /// there the log is read with `klogctl`, as /proc/kmsg reads it.
    kmsg: Option<File>,
    file: File,
    written: u64,
}

#[cfg(feature = "persistence")]
const SYSLOG_ACTION_READ: libc::c_int = 2;
#[cfg(feature = "persistence")]
const SYSLOG_ACTION_SIZE_UNREAD: libc::c_int = 9;

/// Takes what the kernel has logged since the last time through `klogctl`, which waits for
/// something to take only with `wait`. Its lines are as `dmesg` shows them already.
#[cfg(feature = "persistence")]
fn syslog_read(wait: bool) -> String {
    if !wait && unsafe { libc::klogctl(SYSLOG_ACTION_SIZE_UNREAD, std::ptr::null_mut(), 0) } <= 0 {
        return String::new();
    }
    let mut buf = vec![0u8; 16384];
    let n = unsafe { libc::klogctl(SYSLOG_ACTION_READ, buf.as_mut_ptr().cast(), buf.len() as libc::c_int) };
    if n <= 0 {
        return String::new();
    }
    buf.truncate(n as usize);
    String::from_utf8_lossy(&buf).into_owned()
}

#[cfg(feature = "persistence")]
static KERNEL_LOG: Mutex<Option<KernelLog>> = Mutex::new(None);

/// How much of one boot's kernel log is kept, against a driver that logs without end.
#[cfg(feature = "persistence")]
const KERNEL_LOG_MAX: u64 = 4 << 20;

/// Starts keeping the kernel's log in `path`, appended to, from the first record the kernel
/// still has.
#[cfg(feature = "persistence")]
pub fn keep_kernel_log(path: &Path) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    use std::io::Read;
    let mut kmsg = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open("/dev/kmsg")?;
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    // Before 3.5, /dev/kmsg opens but only takes writes, and poll on it never waits.
    let mut first = [0u8; 8192];
    let read = kmsg.read(&mut first);
    let readable = !matches!(&read, Err(e) if e.raw_os_error() == Some(libc::EINVAL));
    let fd = kmsg.as_raw_fd();
    let mut log = KernelLog { kmsg: readable.then_some(kmsg), file, written: 0 };
    // The record that read took goes to the file before the rest.
    if let Ok(n) = read {
        log.write(kernel_line(&first[..n]));
    }
    *KERNEL_LOG.lock().unwrap_or_else(|e| e.into_inner()) = Some(log);
    flush_kernel_log();
    // Never closed when readable: the thread below polls it for as long as dwindle runs.
    std::thread::Builder::new().name("kernel log".into()).spawn(move || loop {
        if !readable {
            // Waits for the kernel without the lock, which only writing takes.
            let text = syslog_read(true);
            if let Some(log) = KERNEL_LOG.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                log.write(text);
            }
            continue;
        }
        let mut poll = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        if unsafe { libc::poll(&mut poll, 1, -1) } > 0 {
            flush_kernel_log();
        }
    })?;
    Ok(())
}

/// Writes the kernel's records since the last time to the kernel log's file, and syncs the
/// file.
#[cfg(feature = "persistence")]
pub fn flush_kernel_log() {
    use std::io::Read;
    let mut kernel = KERNEL_LOG.lock().unwrap_or_else(|e| e.into_inner());
    let Some(log) = kernel.as_mut() else { return };
    let Some(kmsg) = log.kmsg.as_mut() else {
        let text = syslog_read(false);
        log.write(text);
        return;
    };
    let mut text = String::new();
    let mut record = [0u8; 8192];
    loop {
        match kmsg.read(&mut record) {
            Ok(0) => break,
            Ok(n) => text.push_str(&kernel_line(&record[..n])),
            // The kernel overwrote records before they were read; the next read goes on
            // from the oldest it has.
            Err(e) if e.raw_os_error() == Some(libc::EPIPE) => text.push_str("(kernel log records lost here, overwritten before they were read)\n"),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            // Nothing more for now.
            Err(_) => break,
        }
    }
    log.write(text);
}

#[cfg(feature = "persistence")]
impl KernelLog {
    /// Appends `text` and syncs the file, up to the most one boot keeps.
    fn write(&mut self, mut text: String) {
        if text.is_empty() || self.written >= KERNEL_LOG_MAX {
            return;
        }
        self.written += text.len() as u64;
        if self.written >= KERNEL_LOG_MAX {
            text.push_str("(the rest of this boot's kernel log isn't kept: the file reached 4 MiB)\n");
        }
        let _ = self.file.write_all(text.as_bytes());
        let _ = self.file.sync_all();
    }
}

/// A `/dev/kmsg` record as `dmesg` shows it: its priority, its time since boot and its text.
/// A record is `PRIORITY,SEQUENCE,MICROSECONDS,FLAGS;TEXT`, then lines of its own keys.
#[cfg(feature = "persistence")]
fn kernel_line(record: &[u8]) -> String {
    let record = String::from_utf8_lossy(record);
    let line = record.lines().next().unwrap_or_default();
    let Some((header, text)) = line.split_once(';') else {
        return format!("{line}\n");
    };
    let mut fields = header.split(',');
    let priority = fields.next().unwrap_or("?");
    // Lab126's kernels put the time in the text already.
    if text.starts_with('[') {
        return format!("<{priority}>{text}\n");
    }
    let micros: u64 = fields.nth(1).and_then(|m| m.parse().ok()).unwrap_or(0);
    format!("<{priority}>[{:5}.{:06}] {text}\n", micros / 1_000_000, micros % 1_000_000)
}

#[cfg(all(test, feature = "persistence"))]
mod tests {
    use super::*;

    #[test]
    fn a_kernel_record_reads_as_dmesg_shows_it() {
        assert_eq!(kernel_line(b"6,339,4542375,-;imx2-wdt 20bc000.wdog: Device shutdown\n SUBSYSTEM=platform\n"), "<6>[    4.542375] imx2-wdt 20bc000.wdog: Device shutdown\n");
        assert_eq!(kernel_line(b"14,800,108549802,-;dwindle: shell: status\n"), "<14>[  108.549802] dwindle: shell: status\n");
        assert_eq!(kernel_line(b"6,5,314866,-;[    0.314866] bt_pwrctrl_init called..\n"), "<6>[    0.314866] bt_pwrctrl_init called..\n", "Lab126's, with the time");
    }
}

#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { $crate::sys::log::write(&format!($($arg)*)) };
}

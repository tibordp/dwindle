//! Ways out: a dead-man timer, a long press on the power button, and reaping
//! orphans (the kernel can still spawn helpers, which get reparented to us).

use std::fs::File;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::log;

/// What to do when a way out triggers. Hosted runs only exit the process.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Pid1,
    Hosted,
}

const DMESG_LOG: &str = "/var/local/dwindle/dmesg.log";

pub fn bail(mode: Mode, why: &str) -> ! {
    match mode {
        Mode::Pid1 => {
            log!("rebooting: {why}");
            // The kernel log is gone after the reboot; keep it for the post-mortem.
            if let Ok(text) = crate::sys::kernel_log() {
                let _ = std::fs::write(DMESG_LOG, text);
            }
            crate::sys::reboot()
        }
        Mode::Hosted => {
            log!("exiting (would reboot as PID 1): {why}");
            std::process::exit(0)
        }
    }
}

/// Dead-man deadline in milliseconds since boot; 0 means disarmed.
static DEADLINE_MS: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    (crate::log::uptime() * 1000.0) as u64
}

/// Reboots `after` from now, or never with `None`.
pub fn set_deadman(after: Option<Duration>) {
    let deadline = after.map_or(0, |d| now_ms() + d.as_millis() as u64);
    DEADLINE_MS.store(deadline, Ordering::SeqCst);
    match after {
        Some(d) => log!("dead-man timer: {}s", d.as_secs()),
        None => log!("dead-man timer: off"),
    }
}

pub fn deadman_remaining() -> Option<Duration> {
    match DEADLINE_MS.load(Ordering::SeqCst) {
        0 => None,
        deadline => Some(Duration::from_millis(deadline.saturating_sub(now_ms()))),
    }
}

/// Starts the timer thread; with `None` it stays disarmed until `set_deadman`.
pub fn spawn_deadman(mode: Mode, after: Option<Duration>) {
    set_deadman(after);
    std::thread::Builder::new()
        .name("deadman".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_millis(500));
            let deadline = DEADLINE_MS.load(Ordering::SeqCst);
            if deadline != 0 && now_ms() >= deadline {
                bail(mode, "dead-man timer expired");
            }
        })
        .expect("spawn deadman");
}

const EV_KEY: u16 = 1;
const INPUT_EVENT_SIZE: usize = 16; // struct timeval (2 x 32 bit) + u16 + u16 + i32

/// Watches the power button: holding it for `hold` reboots, and a shorter
/// press runs `on_press` (if given) on the watcher thread.
pub fn spawn_power_button(mode: Mode, path: &'static str, hold: Duration, on_press: Option<fn()>) {
    std::thread::Builder::new()
        .name("powerbutton".into())
        .spawn(move || {
            let mut file = None;
            for _ in 0..300 {
                match File::open(path) {
                    Ok(f) => {
                        file = Some(f);
                        break;
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(100)),
                }
            }
            let Some(mut file) = file else {
                log!("power button: {path} never appeared");
                return;
            };
            log!("power button: watching {path}, hold {}s to reboot", hold.as_secs());
            if let Err(e) = watch(&mut file, mode, hold, on_press) {
                log!("power button: {e}");
            }
        })
        .expect("spawn powerbutton");
}

/// After `on_press` returns, presses are ignored this long: when it
/// suspended, the press that woke us up is still arriving.
const PRESS_COOLDOWN: Duration = Duration::from_millis(1500);

fn watch(file: &mut File, mode: Mode, hold: Duration, on_press: Option<fn()>) -> io::Result<()> {
    let mut pressed_at: Option<Instant> = None;
    let mut ignore_until = Instant::now();
    let mut buf = [0u8; INPUT_EVENT_SIZE * 16];
    loop {
        let mut pfd = libc::pollfd { fd: file.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        let ready = unsafe { libc::poll(&mut pfd, 1, 100) };
        if ready < 0 {
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e);
            }
        }
        if ready > 0 {
            let n = file.read(&mut buf)?;
            for ev in buf[..n].chunks_exact(INPUT_EVENT_SIZE) {
                let kind = u16::from_ne_bytes([ev[8], ev[9]]);
                let code = u16::from_ne_bytes([ev[10], ev[11]]);
                let value = i32::from_ne_bytes([ev[12], ev[13], ev[14], ev[15]]);
                if kind == EV_KEY {
                    log!("power button: key {code} value {value}");
                    match value {
                        1 if Instant::now() >= ignore_until => pressed_at = Some(Instant::now()),
                        0 => {
                            if let (Some(t), Some(on_press)) = (pressed_at.take(), on_press) {
                                if t.elapsed() < hold {
                                    on_press();
                                    ignore_until = Instant::now() + PRESS_COOLDOWN;
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        if pressed_at.is_some_and(|t| t.elapsed() >= hold) {
            bail(mode, "power button held");
        }
    }
}

pub fn spawn_reaper() {
    std::thread::Builder::new()
        .name("reaper".into())
        .spawn(|| loop {
            let mut status = 0;
            let pid = unsafe { libc::waitpid(-1, &mut status, 0) };
            if pid > 0 {
                log!("reaped pid {pid} (status {status:#x})");
            } else {
                std::thread::sleep(Duration::from_secs(1));
            }
        })
        .expect("spawn reaper");
}

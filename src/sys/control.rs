//! Ways out: a dead-man timer, a long press on the power button, and reaping
//! orphans (the kernel can still spawn helpers, which get reparented to us).

use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::{log, sys::input};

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
            before_leaving();
            crate::sys::reboot()
        }
        Mode::Hosted => {
            log!("exiting (would reboot as PID 1): {why}");
            crate::settings::flush();
            std::process::exit(0)
        }
    }
}

pub fn power_off(mode: Mode, why: &str) -> ! {
    match mode {
        Mode::Pid1 => {
            log!("powering off: {why}");
            before_leaving();
            crate::sys::power_off()
        }
        Mode::Hosted => {
            log!("exiting (would power off as PID 1): {why}");
            crate::settings::flush();
            std::process::exit(0)
        }
    }
}

fn before_leaving() {
    crate::settings::flush();
    // The kernel log is gone after this; keep it for the post-mortem.
    if let Ok(text) = crate::sys::kernel_log() {
        let _ = std::fs::write(DMESG_LOG, text);
    }
}

/// Dead-man deadline in milliseconds since boot; 0 means disarmed.
static DEADLINE_MS: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    (super::log::uptime() * 1000.0) as u64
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

/// Watches the power button: holding it for `hold` reboots, and a shorter
/// press runs `on_press` (if given) on the watcher thread. It must return
/// quickly; the press that wakes the system arrives after the wake, and
/// telling it apart is up to `on_press`.
pub fn spawn_power_button(mode: Mode, path: &'static str, hold: Duration, on_press: Option<fn()>) {
    std::thread::Builder::new()
        .name("powerbutton".into())
        .spawn(move || {
            let mut device = match input::Device::open_waiting(path, Duration::from_secs(30)) {
                Ok(device) => device,
                Err(e) => {
                    log!("power button: {path}: {e}");
                    return;
                }
            };
            log!("power button: watching {path}, hold {}s to reboot", hold.as_secs());
            if let Err(e) = watch(&mut device, mode, hold, on_press) {
                log!("power button: {e}");
            }
        })
        .expect("spawn powerbutton");
}

fn watch(device: &mut input::Device, mode: Mode, hold: Duration, on_press: Option<fn()>) -> io::Result<()> {
    let mut pressed_at: Option<Instant> = None;
    loop {
        // Wake up regularly while the button is down, to notice a long hold.
        if device.poll(Some(Duration::from_millis(100)))? {
            for ev in device.read()? {
                if ev.kind != input::EV_KEY || ev.code != input::KEY_POWER {
                    continue;
                }
                log!("power button: value {}", ev.value);
                match ev.value {
                    1 => pressed_at = Some(Instant::now()),
                    0 => {
                        if let (Some(t), Some(on_press)) = (pressed_at.take(), on_press) {
                            if t.elapsed() < hold {
                                on_press();
                            }
                        }
                    }
                    _ => {}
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

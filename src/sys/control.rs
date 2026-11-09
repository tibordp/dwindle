//! Ways out: a dead-man timer, the power button's presses, and reaping orphans
//! (the kernel can still spawn helpers, which get reparented to us).

use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::{log, sys::{input, process}};

#[cfg(feature = "persistence")]
const DMESG_LOG: &str = "/var/local/dwindle/dmesg.log";

pub fn bail(why: &str) -> ! {
    log!("rebooting: {why}");
    before_leaving();
    crate::sys::reboot()
}

pub fn power_off(why: &str) -> ! {
    log!("powering off: {why}");
    before_leaving();
    crate::sys::power_off()
}

/// Boots the kernel that's been loaded, and failing that, reboots.
#[cfg(feature = "kexec")]
pub fn kexec(why: &str) -> ! {
    log!("starting another kernel: {why}");
    before_leaving();
    unsafe { libc::sync() };
    let e = crate::sys::kexec::exec();
    bail(&format!("couldn't start the loaded kernel: {e}"))
}

fn before_leaving() {
    crate::settings::flush();
    // The kernel log is gone after this; keep it for the post-mortem.
    #[cfg(feature = "persistence")]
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
pub fn spawn_deadman(after: Option<Duration>) {
    set_deadman(after);
    std::thread::Builder::new()
        .name("deadman".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_millis(500));
            let deadline = DEADLINE_MS.load(Ordering::SeqCst);
            if deadline != 0 && now_ms() >= deadline {
                bail("dead-man timer expired");
            }
        })
        .expect("spawn deadman");
}

/// Watches the power button: `on_press` for a short press, when it's let go,
/// and `on_hold` as soon as it has been held for `hold`.
pub fn watch_power_button(path: &str, hold: Duration, on_press: fn(), on_hold: fn()) -> io::Result<()> {
    let mut device = input::Device::open_waiting(path, Duration::from_secs(30))?;
    log!("power button: watching {path}");
    watch(&mut device, hold, on_press, on_hold)
}

fn watch(device: &mut input::Device, hold: Duration, on_press: fn(), on_hold: fn()) -> io::Result<()> {
    let start = Instant::now();
    let mut press = Press::default();
    loop {
        // Wake up regularly while the button is down, to notice a long hold.
        if device.poll(Some(Duration::from_millis(100)))? {
            for ev in device.read()? {
                if ev.kind != input::EV_KEY || ev.code != input::KEY_POWER {
                    continue;
                }
                log!("power button: value {}", ev.value);
                if press.event(ev.value, start.elapsed(), hold) {
                    on_press();
                }
            }
        }
        if press.held(start.elapsed(), hold) {
            log!("power button: held");
            on_hold();
        }
    }
}

/// The button being down, until it's let go or counts as held.
#[derive(Default)]
struct Press {
    since: Option<Duration>,
}

impl Press {
    /// Takes a key event; returns whether it finished a short press.
    fn event(&mut self, value: i32, now: Duration, hold: Duration) -> bool {
        match value {
            1 => {
                self.since = Some(now);
                false
            }
            0 => self.since.take().is_some_and(|at| now.saturating_sub(at) < hold),
            _ => false,
        }
    }

    /// Whether it has now been down for `hold`; true once for each press.
    fn held(&mut self, now: Duration, hold: Duration) -> bool {
        let held = self.since.is_some_and(|at| now.saturating_sub(at) >= hold);
        if held {
            self.since = None;
        }
        held
    }
}

pub fn reap_orphans() -> io::Result<()> {
    loop {
        let mut status = 0;
        let pid = unsafe { libc::waitpid(-1, &mut status, 0) };
        if pid > 0 {
            process::reaped(pid as u32, process::Status(status));
        } else {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOLD: Duration = Duration::from_secs(1);

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn a_short_press_counts_when_it_is_let_go() {
        let mut p = Press::default();
        assert!(!p.event(1, ms(0), HOLD));
        assert!(!p.held(ms(500), HOLD));
        assert!(p.event(0, ms(600), HOLD));
        assert!(!p.held(ms(5000), HOLD), "it's over");
    }

    #[test]
    fn a_long_press_counts_once_while_held_and_not_again_when_let_go() {
        let mut p = Press::default();
        p.event(1, ms(0), HOLD);
        assert!(!p.held(ms(900), HOLD));
        assert!(p.held(ms(1000), HOLD));
        assert!(!p.held(ms(1100), HOLD));
        assert!(!p.event(0, ms(4000), HOLD), "no sleep on letting go");
    }
}

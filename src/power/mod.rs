//! Power management. One controller decides when the screen locks and the system sleeps,
//! how bright the frontlight is and whether Wi-Fi saves power; everything else
//! only declares its needs:
//!
//! - [`hold`]s keep the system awake, the screen unlocked, the light on, the system
//!   running through the power button, or latency low while they live, and are released when
//!   dropped. An app's are taken through the API, for it ([`Handle::hold_for`]): what it
//!   needs of the screen counts only while it's in front ([`set_front`]).
//! - [`Timer`]s fire after a time that counts suspended time too. Waking
//!   ones set the RTC alarm (the controller shares one wake between timers
//!   that allow some slack), and hand their owner a [`Wake`] that holds the
//!   system up until it is dropped, or for [`WAKE_LIMIT`] unless the timer
//!   says otherwise. Lazy ones fire on the next wake. In a quiet wake, one
//!   for timers with the screen still asleep, only those wakes keep the
//!   system up, and holds that keep it running: any other hold waits for a full wake.
//! - [`Step`]s run once before the user-visible sleep and once at the wake
//!   after it: the sleep banner, USB. Quiet wakes for timers skip them.
//! - Touches count as someone being here ([`activity`]): idle, the light dims, then the
//!   screen locks and the system sleeps, as [`Policy`] says. The power button ([`button`])
//!   locks the screen, and sleeps the system too unless the policy says only to lock; pressed
//!   again, it brings everything back.
//!
//! Apps and services use the async API; system services on their own
//! threads may too, or just hold.

pub mod backlight;
mod controller;
mod core;
pub mod history;
mod hw;

use std::future::Future;
use std::pin::Pin;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::sync::oneshot;

use crate::settings::{self, keys};

pub use self::controller::{Handle, Report};
pub use self::core::{ButtonPress, Needs, Policy, WAKE_LIMIT};
pub use self::hw::*;
use self::controller::{Controller, Msg, System};

static GLOBAL: OnceLock<Handle> = OnceLock::new();

fn global() -> Handle {
    GLOBAL.get().cloned().unwrap_or_else(Handle::detached)
}

/// Starts the controller. Without the `sleep` feature nothing ever sleeps.
pub fn start() {
    let (controller, handle) = Controller::new(System, std::sync::Arc::new(crate::sys::clock::since_boot), System::policy(), cfg!(feature = "sleep"));
    if GLOBAL.set(handle).is_err() {
        return;
    }
    settings::watch("/power", || global().send(Msg::Policy(System::policy())));
    settings::watch("/light", || global().send(Msg::Light(light_preference())));
    std::thread::Builder::new().name("power".into()).spawn(move || controller.run()).expect("spawn power");
}

/// Something to do before the system sleeps and after it wakes. Steps
/// sleep in the order they were added and wake in reverse.
///
/// [`Self::sleep`] and [`Self::wake`] are for the sleep the user sees and the full wake after
/// it. [`Self::suspending`] and [`Self::resumed`] are around every suspend, the ones after a
/// quiet wake included, and one that failed: for hardware that can't be left as it is
/// through a suspend.
pub trait Step: Send + Sync + 'static {
    fn sleep(&self);
    fn wake(&self);

    /// Right before each suspend.
    fn suspending(&self) {}

    /// Right after each suspend, however it ended.
    fn resumed(&self) {}
}

pub fn add_shared_step(name: &str, step: std::sync::Arc<dyn Step>) {
    global().send(Msg::Step(name.into(), step));
}

/// While this lives, the controller gives its owner the [`Needs`] it asks for.
/// Taken with [`hold`].
#[must_use = "a hold is released as soon as it is dropped"]
pub struct Hold {
    id: u64,
    needs: Needs,
    handle: Handle,
}

/// A hold called `name` (shown by the `power` command), needing nothing
/// yet: add needs with [`Hold::awake`] and the rest.
pub fn hold(name: impl Into<String>) -> Hold {
    global().hold(name)
}

/// The same, for the app `app`: see [`Handle::hold_for`].
pub fn hold_for(app: &str, name: impl Into<String>) -> Hold {
    global().hold_for(app, name)
}

impl Handle {
    pub fn hold(&self, name: impl Into<String>) -> Hold {
        self.hold_of(None, name.into())
    }

    /// A hold for the app `app`, whose `awake`, `screen` and `light` count only while it's in
    /// front.
    pub fn hold_for(&self, app: &str, name: impl Into<String>) -> Hold {
        self.hold_of(Some(app.to_owned()), name.into())
    }

    fn hold_of(&self, owner: Option<String>, name: String) -> Hold {
        let id = self.id();
        self.send(Msg::Hold { id, name, needs: Needs::NOTHING, owner });
        Hold { id, needs: Needs::NOTHING, handle: self.clone() }
    }

    pub async fn sleep(&self, wake_after: Option<Duration>) -> Result<(), String> {
        let (reply, answer) = oneshot::channel();
        self.send(Msg::Sleep(wake_after, Some(reply)));
        answer.await.unwrap_or_else(|_| Err("there's no power controller".into()))
    }

    pub async fn may_sleep(&self) -> Result<(), String> {
        let (reply, answer) = oneshot::channel();
        self.send(Msg::MaySleep(reply));
        answer.await.unwrap_or_else(|_| Err("there's no power controller".into()))
    }

    pub fn timer(&self, name: impl Into<String>) -> Timer {
        Timer { name: name.into(), wakes: false, slack: Duration::ZERO, limit: Some(WAKE_LIMIT), handle: self.clone() }
    }
}

impl Hold {
    pub(crate) fn from_parts(id: u64, needs: Needs, handle: Handle) -> Hold {
        Hold { id, needs, handle }
    }

    pub fn needs(&self) -> Needs {
        self.needs
    }

    pub fn set(&mut self, needs: Needs) {
        if needs != self.needs {
            self.needs = needs;
            self.handle.send(Msg::Needs(self.id, needs));
        }
    }

    fn with(mut self, needs: Needs) -> Hold {
        self.set(self.needs | needs);
        self
    }

    /// No sleeping when idle. The screen still locks.
    pub fn awake(self) -> Hold {
        self.with(Needs::AWAKE)
    }

    /// No locking the screen when idle, nor sleeping: for someone using the screen from
    /// elsewhere.
    pub fn screen(self) -> Hold {
        self.with(Needs::SCREEN)
    }

    /// No dimming the light when idle, locking the screen, nor sleeping.
    pub fn light(self) -> Hold {
        self.with(Needs::LIGHT)
    }

    /// Wi-Fi power saving off.
    pub fn low_latency(self) -> Hold {
        self.with(Needs::LOW_LATENCY)
    }

    /// The CPU at its top speed, and with it the memory bus.
    pub fn fast_cpu(self) -> Hold {
        self.with(Needs::FAST_CPU)
    }

    /// No sleeping, even for the power button, which locks the screen instead, nor in a
    /// quiet wake: for work the user wants to go on while nobody's looking at the screen,
    /// like writing a disk image, and only while it does.
    pub fn keep_running(self) -> Hold {
        self.with(Needs::KEEP_RUNNING)
    }

    /// Released after `limit` from now even if still alive: a backstop for holds
    /// that could leak. Said again, it counts from then.
    pub fn at_most(self, limit: Duration) -> Hold {
        self.handle.send(Msg::Limit(self.id, Some(self.handle.now() + limit)));
        self
    }

    /// Released only when dropped, whatever limit it had: the one a [`Wake`] comes with,
    /// for a wake that has to last as long as it lasts.
    pub fn no_limit(self) -> Hold {
        self.handle.send(Msg::Limit(self.id, None));
        self
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.handle.send(Msg::Release(self.id));
    }
}

/// The wake a [`Timer`] firing gives its owner. For a waking timer it holds
/// the system awake; drop it when done with the wake. It lets go by itself after
/// [`WAKE_LIMIT`], or the limit the timer set with [`Timer::at_most`] or [`Timer::no_limit`].
#[must_use = "the system may go back to sleep as soon as this is dropped"]
pub struct Wake {
    hold: Option<Hold>,
}

impl Wake {
    /// Whether this woke the system and holds it up.
    pub fn holds(&self) -> bool {
        self.hold.is_some()
    }

    /// The hold itself, to keep, to ask more of, or to give another limit or none.
    pub fn into_hold(self) -> Option<Hold> {
        self.hold
    }
}

/// A named source of deadlines, lazy unless made to wake the system. The
/// futures it makes register when created and cancel when dropped.
pub struct Timer {
    name: String,
    wakes: bool,
    slack: Duration,
    limit: Option<Duration>,
    handle: Handle,
}

impl Timer {
    pub fn new(name: impl Into<String>) -> Timer {
        global().timer(name)
    }

    /// Wake the system for this timer.
    pub fn wakes(mut self) -> Timer {
        self.wakes = true;
        self
    }

    /// May fire up to `slack` late, to share a wake-up with other timers.
    pub fn within(mut self, slack: Duration) -> Timer {
        self.slack = slack;
        self
    }

    /// A wake of this timer's is held for `limit` at most, rather than [`WAKE_LIMIT`]: for
    /// one whose work takes longer than that.
    pub fn at_most(mut self, limit: Duration) -> Timer {
        self.limit = Some(limit);
        self
    }

    /// A wake of this timer's is held until it's dropped, however long that is.
    pub fn no_limit(mut self) -> Timer {
        self.limit = None;
        self
    }

    pub fn after(&self, delay: Duration) -> Sleep {
        self.at(self.handle.now() + delay)
    }

    /// At `deadline`, in time since boot ([`crate::sys::clock::since_boot`]).
    pub fn at(&self, deadline: Duration) -> Sleep {
        let id = self.handle.id();
        let (fire, rx) = oneshot::channel();
        let entry = self::core::TimerEntry { name: self.name.clone(), deadline, slack: self.slack, wakes: self.wakes, limit: self.limit };
        self.handle.send(Msg::Timer { id, entry, fire });
        Sleep { id, rx, handle: self.handle.clone(), done: !self.handle.attached() }
    }

    /// Ticks every `period` from now. Periods missed while asleep are
    /// skipped: a lazy one ticks once on waking.
    pub fn every(self, period: Duration) -> Interval {
        let next = self.handle.now() + period;
        let pending = self.at(next);
        Interval { timer: self, period, next, pending }
    }
}

/// A pending [`Timer`] deadline.
pub struct Sleep {
    id: u64,
    rx: oneshot::Receiver<Wake>,
    handle: Handle,
    done: bool,
}

impl Future for Sleep {
    type Output = Wake;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context) -> Poll<Wake> {
        match Pin::new(&mut self.rx).poll(cx) {
            Poll::Ready(Ok(wake)) => {
                self.done = true;
                Poll::Ready(wake)
            }
            // No controller: it never fires.
            Poll::Ready(Err(_)) => Poll::Pending,
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for Sleep {
    fn drop(&mut self) {
        if !self.done {
            self.handle.send(Msg::Cancel(self.id));
        }
    }
}

pub struct Interval {
    timer: Timer,
    period: Duration,
    next: Duration,
    /// The next tick, set before the last one was handed over: there's no moment with
    /// none set, in which a waking one's alarm would go unset for a sleep.
    pending: Sleep,
}

impl Interval {
    /// The next tick. Dropped before it comes, it's still set, for the next call.
    pub async fn tick(&mut self) -> Wake {
        let wake = (&mut self.pending).await;
        let now = self.timer.handle.now();
        self.next += self.period;
        if self.next <= now {
            let missed = (now - self.next).as_nanos() / self.period.as_nanos() + 1;
            self.next += self.period * missed as u32;
        }
        self.pending = self.timer.at(self.next);
        wake
    }
}

/// Someone is here: touched the screen, say. Cheap enough to call on every
/// touch; the controller hears about it at most once a second.
pub fn activity() {
    static LAST_MS: AtomicU64 = AtomicU64::new(0);
    let handle = global();
    let now = handle.now().as_millis() as u64;
    let last = LAST_MS.load(Ordering::Relaxed);
    if now.saturating_sub(last) >= 1000 && LAST_MS.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        handle.send(Msg::Activity);
    }
}

/// A `power_supply` uevent: USB power may have come or gone, which counts
/// as someone being here.
/// The battery's at its last, as the kernel tells it at 3.2 V or the PMIC's say: off now,
/// cleanly, rather than have the power go mid-write. Not on external power, whatever it says.
pub fn battery_critical() {
    if usb_power().unwrap_or(false) {
        return crate::log!("power: the battery's critical, but there's external power, so staying on");
    }
    crate::log!("power: the battery's critical: powering off");
    let spawned = std::thread::Builder::new().name("battery".into()).spawn(|| crate::service::shutdown(crate::service::Exit::BatteryEmpty, "the battery is empty"));
    if let Err(e) = spawned {
        crate::log!("power: going down: {e}");
    }
}

pub fn supply_changed() {
    global().send(Msg::Supply);
}

/// The power button was pressed: lock the screen and sleep, or bring the screen back.
pub fn button() {
    global().send(Msg::Button);
}

/// Locks the screen, with the system running on, as the power button does when set to.
pub fn lock() {
    global().send(Msg::Lock);
}

/// The app now in front, whose holds count in full.
pub fn set_front(app: Option<&str>) {
    global().send(Msg::Front(app.map(str::to_owned)));
}

/// Locks the screen and sleeps now even if held awake (not if kept running), until the
/// button or, with `wake_after`, until then. Says why not, if not.
pub async fn sleep(wake_after: Option<Duration>) -> Result<(), String> {
    global().sleep(wake_after).await
}

/// Whether [`sleep`] would be taken up right now, and why not: to say so before saying
/// it's going to.
pub async fn may_sleep() -> Result<(), String> {
    global().may_sleep().await
}

/// Brings the screen back from a lock or a quiet wake, as the button does.
pub fn wake_up() {
    global().send(Msg::WakeUp);
}

/// The frontlight level the user wants: the `/light/level` setting, or by default a quarter of
/// the frontlight's range, which differs from one Kindle to another.
pub fn light_preference() -> u32 {
    settings::get(&keys::LIGHT).unwrap_or_else(|| backlight::max().unwrap_or(4095) / 4)
}

/// Sets the frontlight level the user wants (0 to [`crate::power::backlight::max`]),
/// as the `/light/level` setting. Idle, the controller dims it.
pub fn set_light(level: u32) {
    // The setting's watch tells the controller; unchanged, it still counts
    // as someone being here.
    if !settings::set(&keys::LIGHT, Some(level)) {
        global().send(Msg::Light(level));
    }
}

/// Sets the `/power` settings.
pub fn set_policy(policy: Policy) {
    let written = settings::write(|tx| {
        tx.set(&keys::DIM, policy.dim_after);
        tx.set(&keys::SLEEP, policy.sleep_after);
        tx.set(&keys::USB_SLEEP, policy.sleep_after_on_usb);
        tx.set(&keys::BUTTON, policy.button);
    });
    if let Err(e) = written {
        crate::log!("power: {e}");
    }
}

/// Whether anyone needs Wi-Fi to answer quickly. The radio polls this.
pub fn low_latency() -> bool {
    global().shared.low_latency.load(Ordering::Relaxed)
}

/// The controller's state, as of now.
pub fn report() -> Report {
    global().report()
}

impl Report {
    /// One line: the state and who holds it.
    pub fn summary(&self) -> String {
        let held: Vec<&str> = self.holds.iter().filter(|(_, n, _)| *n != Needs::NOTHING).map(|(name, _, _)| name.as_str()).collect();
        if held.is_empty() { self.state.clone() } else { format!("{}; held by {}", self.state, held.join(", ")) }
    }
}

impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let never = |d: Option<Duration>| d.map_or("never".into(), |d| format!("{}s", d.as_secs()));
        writeln!(f, "{}, idle {}s", self.state, self.idle.as_secs())?;
        writeln!(f, "light {} (set to {})", self.light, self.preference)?;
        if let Some(p) = self.policy {
            writeln!(
                f,
                "dims after {}, sleeps after {} ({} on usb power)",
                never(p.dim_after),
                never(p.sleep_after),
                never(p.sleep_after_on_usb)
            )?;
        }
        for (name, needs, age) in &self.holds {
            writeln!(f, "hold  {name}: {needs}, for {}s", age.as_secs())?;
        }
        for (name, due, wakes) in &self.timers {
            writeln!(f, "timer {name}: in {}s{}", due.as_secs(), if *wakes { ", wakes" } else { "" })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;


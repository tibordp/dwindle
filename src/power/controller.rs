//! The controller thread: feeds the rest of the system's messages (holds,
//! timers, activity, the button) into [`Core`], and carries out its plans
//! on a [`Backend`]: the hardware, or a fake one in tests.
//!
//! The screen is told it's locked when the system stays up locked, and not when a lock is
//! only the way into a sleep that happens at once: then the sleep's own steps paint the sleep
//! screen, and the panel changes once. It's told it's unlocked once the screen is in use
//! again, before the wake steps, so that a wake from a sleep that followed a lock refreshes
//! the panel once too.

use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::oneshot;

use super::core::{Awake, Button, Core, HoldEntry, Led, Light, Needs, Plan, Policy, TimerEntry};
use super::{Hold, Step, Wake};
use crate::log;
use crate::settings::{self, keys};

/// How long a sleep or wake step may take before the controller stops
/// waiting for it.
const STEP_LIMIT: Duration = Duration::from_secs(10);

pub(crate) enum Msg {
    /// A hold, with the app it's for, if any.
    Hold { id: u64, name: String, needs: Needs, owner: Option<String> },
    Needs(u64, Needs),
    /// Released at this time if still held, or with `None` only when let go.
    Limit(u64, Option<Duration>),
    Release(u64),
    Timer { id: u64, entry: TimerEntry, fire: oneshot::Sender<Wake> },
    Cancel(u64),
    Activity,
    /// The battery or charger changed; USB power may have come or gone.
    Supply,
    Button,
    /// Lock the screen, with the system running on.
    Lock,
    /// The app now in front.
    Front(Option<String>),
    /// Sleep now, and with a time, wake fully after it. Answered with whether it will.
    Sleep(Option<Duration>, Option<oneshot::Sender<Result<(), String>>>),
    /// Whether a sleep asked for now would be taken up.
    MaySleep(oneshot::Sender<Result<(), String>>),
    WakeUp,
    Light(u32),
    Policy(Policy),
    Step(String, Arc<dyn Step>),
    #[cfg(test)]
    Stop,
}

/// The hardware the controller acts on, or a fake in tests.
pub(crate) trait Backend: Send + 'static {
    /// Time since boot, suspended time included.
    fn now(&self) -> Duration;
    /// The next message, or `None` once `until` has passed.
    fn wait(&mut self, rx: &Receiver<Msg>, until: Option<Duration>) -> Option<Msg>;
    /// Work before a sleep that takes a moment itself: getting state on disk. The controller
    /// looks once more at the messages sent to it after this, and then suspends.
    fn prepare(&mut self) {}
    /// Suspends until the power button, or the alarm `after` from now.
    /// Returns whether the alarm woke us.
    fn suspend(&mut self, after: Option<Duration>) -> io::Result<bool>;
    /// Whether the press that wakes the system is told only after the wake, as a press: see
    /// [`Core::late_waking_press`].
    fn late_waking_press(&self) -> bool {
        false
    }
    fn usb_power(&self) -> bool;
    fn set_light(&mut self, level: u32);
    /// Keeps the CPU at full speed, or lets the governor choose.
    fn set_fast_cpu(&mut self, fast: bool);
    /// The battery's status, as the kernel words it.
    fn battery_status(&self) -> String;
    fn set_led(&mut self, led: Led);
    /// Shows the lock screen, or takes it away. While the sleep steps are down, only what's
    /// shown at the wake changes.
    fn set_locked(&mut self, locked: bool);
    /// The level the user chose, at startup.
    fn light_preference(&self) -> u32;
}

/// The state the controller publishes for others to read without asking it.
#[derive(Default)]
pub(crate) struct Shared {
    pub low_latency: AtomicBool,
    pub report: Mutex<Report>,
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    /// When the controller last decided anything: the times here are as of then, until
    /// [`Report::at`] brings them up to date.
    as_of: Duration,
    pub state: String,
    pub light: u32,
    pub preference: u32,
    pub idle: Duration,
    pub policy: Option<Policy>,
    /// Name, needs, held for.
    pub holds: Vec<(String, Needs, Duration)>,
    /// Name, due in, wakes.
    pub timers: Vec<(String, Duration, bool)>,
}

impl Report {
    /// As it stands at `now`: the controller says how things were when it last had
    /// something to decide, which may be minutes ago, and nothing has changed since
    /// but the time.
    pub fn at(mut self, now: Duration) -> Report {
        let since = now.saturating_sub(self.as_of);
        self.as_of = now;
        self.idle += since;
        self.holds.iter_mut().for_each(|(_, _, held_for)| *held_for += since);
        self.timers.iter_mut().for_each(|(_, due_in, _)| *due_in = due_in.saturating_sub(since));
        self
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The way to the controller. Cloned into every hold and timer; a handle
/// without a controller does nothing, and its timers never fire.
#[derive(Clone)]
pub struct Handle {
    tx: Option<Sender<Msg>>,
    clock: Arc<dyn Fn() -> Duration + Send + Sync>,
    ids: Arc<AtomicU64>,
    pub(crate) shared: Arc<Shared>,
}

impl Handle {
    pub(crate) fn detached() -> Handle {
        Handle { tx: None, clock: Arc::new(crate::sys::clock::since_boot), ids: Arc::default(), shared: Arc::default() }
    }

    pub(crate) fn send(&self, msg: Msg) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(msg);
        }
    }

    pub(crate) fn attached(&self) -> bool {
        self.tx.is_some()
    }

    pub(crate) fn id(&self) -> u64 {
        self.ids.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub fn now(&self) -> Duration {
        (self.clock)()
    }

    /// The controller's state, as of now.
    pub fn report(&self) -> Report {
        lock(&self.shared.report).clone().at(self.now())
    }
}

pub(crate) struct Controller<B: Backend> {
    core: Core,
    backend: B,
    rx: Receiver<Msg>,
    handle: Handle,
    fire: HashMap<u64, oneshot::Sender<Wake>>,
    steps: Vec<(String, Arc<dyn Step>)>,
    /// As last set.
    fast_cpu: Option<bool>,
    preference: u32,
    light: Option<u32>,
    /// Whether the sleep steps ran and the wake steps haven't yet.
    steps_down: bool,
    /// The power light may show the wrong state: the supply changed, or
    /// a sleep may have reset it.
    led_stale: bool,
    /// Whether the screen was last told it's locked.
    locked: bool,
}

impl<B: Backend> Controller<B> {
    /// `can_sleep` is whether the system may suspend at all.
    pub fn new(backend: B, clock: Arc<dyn Fn() -> Duration + Send + Sync>, policy: Policy, can_sleep: bool) -> (Controller<B>, Handle) {
        let (tx, rx) = mpsc::channel();
        let handle = Handle { tx: Some(tx), clock, ids: Arc::default(), shared: Arc::default() };
        let mut core = Core::new(backend.now(), policy, can_sleep);
        core.late_waking_press = backend.late_waking_press();
        let preference = backend.light_preference();
        let controller = Controller {
            core,
            backend,
            rx,
            handle: handle.clone(),
            fire: HashMap::new(),
            steps: Vec::new(),
            fast_cpu: None,
            preference,
            light: None,
            steps_down: false,
            led_stale: true,
            locked: false,
        };
        (controller, handle)
    }

    pub fn run(mut self) {
        loop {
            // One message is usually followed by more (a hold, its needs, its
            // limit): all of it, and then one decision.
            if !self.hear() {
                return;
            }
            let plan = self.plan();
            let staying_up = plan.sleep.is_none() && !plan.again;
            // Locked for a while, or in use again: the screen's told first, so that undoing
            // the sleep steps then shows what it should.
            let locked = match self.core.awake() {
                Awake::Locked if staying_up => Some(true),
                Awake::Full => Some(false),
                _ => None,
            };
            if let Some(locked) = locked
                && locked != self.locked
            {
                self.backend.set_locked(locked);
                self.locked = locked;
            }
            // Up for good, and nothing waiting to sleep: the sleep steps are undone, whether
            // the sleep happened or not.
            if staying_up && self.steps_down && self.core.awake() != Awake::Dark {
                self.wake_steps();
            }
            self.set_light(if self.steps_down { Light::Off } else { plan.light });
            self.handle.shared.low_latency.store(plan.low_latency, Ordering::Relaxed);
            if self.fast_cpu != Some(plan.fast_cpu) {
                self.backend.set_fast_cpu(plan.fast_cpu);
                self.fast_cpu = Some(plan.fast_cpu);
            }
            if std::mem::take(&mut self.led_stale) {
                let led = Led::for_supply(self.backend.usb_power(), &self.backend.battery_status());
                self.backend.set_led(led);
            }
            self.publish(self.backend.now(), plan.light);
            if plan.sleep.is_some() {
                if !self.sleep() {
                    return;
                }
                continue;
            }
            if let Some(msg) = self.backend.wait(&self.rx, plan.next)
                && !self.handle(msg)
            {
                return;
            }
        }
    }

    /// Holds past their limit let go, timers that are due fired, and the plan for now.
    fn plan(&mut self) -> Plan {
        let now = self.backend.now();
        self.core.set_usb_power(now, self.backend.usb_power());
        for h in self.core.expire(now) {
            log!("power: {} held for {}s, past its limit; released", h.name, now.saturating_sub(h.since).as_secs());
        }
        for (id, timer) in self.core.due(now) {
            self.fire(id, timer, now);
        }
        self.core.plan(now)
    }

    /// Everything said so far that hasn't been heard. Returns whether to go on.
    fn hear(&mut self) -> bool {
        while let Ok(msg) = self.rx.try_recv() {
            if !self.handle(msg) {
                return false;
            }
        }
        true
    }

    fn handle(&mut self, msg: Msg) -> bool {
        let now = self.backend.now();
        match msg {
            Msg::Hold { id, name, needs, owner } => self.core.add_hold(id, HoldEntry { name, needs, owner, since: now, until: None, wake: false }),
            Msg::Needs(id, needs) => self.core.set_needs(id, needs, now),
            Msg::Limit(id, until) => self.core.limit(id, until),
            Msg::Release(id) => {
                self.core.release(id, now);
            }
            Msg::Timer { id, entry, fire } => {
                self.core.add_timer(id, entry);
                self.fire.insert(id, fire);
            }
            Msg::Cancel(id) => {
                self.core.cancel(id);
                self.fire.remove(&id);
            }
            Msg::Activity => self.core.activity(now),
            // To look again: the loop reads USB power every time.
            Msg::Supply => self.led_stale = true,
            Msg::Button => match self.core.button(now) {
                Button::Ignored => {}
                Button::Sleep(running) if running.is_empty() => log!("power: button: going to sleep"),
                Button::Sleep(running) => log!("power: button: locked; sleeping once {} lets go", running.join(", ")),
                Button::Locked => log!("power: button: locked"),
                Button::Unlocked => log!("power: button: unlocked"),
                Button::Woke => log!("power: button: waking up"),
            },
            Msg::Lock => {
                if self.core.lock(now) {
                    log!("power: locked");
                }
            }
            Msg::Front(app) => self.core.set_front(app),
            Msg::Sleep(wake_after, reply) => {
                let asked = self.core.request_sleep(now, wake_after);
                if let Err(e) = &asked {
                    log!("power: sleep: {e}");
                }
                if let Some(reply) = reply {
                    let _ = reply.send(asked);
                }
            }
            Msg::MaySleep(reply) => {
                let _ = reply.send(self.core.may_sleep());
            }
            Msg::WakeUp => {
                if self.core.wake_fully(now) {
                    log!("power: in use again");
                }
            }
            Msg::Light(level) => {
                self.preference = level;
                // Setting the light is someone being here.
                self.core.activity(now);
            }
            Msg::Policy(policy) => self.core.policy = policy,
            Msg::Step(name, step) => self.steps.push((name, step)),
            #[cfg(test)]
            Msg::Stop => return false,
        }
        true
    }

    fn fire(&mut self, id: u64, timer: TimerEntry, now: Duration) {
        let Some(tx) = self.fire.remove(&id) else { return };
        // A waking timer holds the system up until its owner is done with
        // the wake. The hold is in place before the owner even runs.
        let hold = timer.wakes.then(|| {
            let id = self.handle.id();
            // For a minute unless the timer said otherwise: a wake is one nobody's looking
            // at, and an owner that's stuck mustn't keep it up for good.
            let until = timer.limit.map(|limit| now + limit);
            self.core.add_hold(id, HoldEntry { name: format!("timer {}", timer.name), needs: Needs::AWAKE, owner: None, since: now, until, wake: true });
            Hold::from_parts(id, Needs::AWAKE, self.handle.clone())
        });
        // If the owner went away meanwhile, the hold is dropped and released.
        let _ = tx.send(Wake { hold });
    }

    fn set_light(&mut self, light: Light) {
        let level = match light {
            Light::On => self.preference,
            Light::Dim => self.preference / 4,
            Light::Off => 0,
        };
        if self.light != Some(level) {
            self.backend.set_light(level);
            self.light = Some(level);
        }
    }

    /// Gets ready, looks once more at whether to, and suspends. Returns whether to go on
    /// afterwards.
    fn sleep(&mut self) -> bool {
        let now = self.backend.now();
        if !self.steps_down {
            log!("power: going to sleep (idle {}s)", self.core.idle(now).as_secs());
            for (name, step) in self.steps.clone() {
                run_step(&name, "sleep", move || step.sleep());
            }
            self.steps_down = true;
        }
        self.backend.prepare();
        // Getting ready took a second or more, and nothing said meanwhile was heard: a
        // hold taken, a timer set, the button pressed again, someone touching the screen.
        // Asleep, it would all wait for the wake, the timer's alarm unset. So it's heard
        // now, and the decision made again with it.
        if !self.hear() {
            return false;
        }
        let Some(alarm) = self.plan().sleep else {
            log!("power: not sleeping after all: something came up while getting ready");
            return true;
        };
        for (name, step) in self.steps.clone() {
            run_step(&name, "suspending", move || step.suspending());
        }
        let after = alarm.map(|a| a.saturating_sub(self.backend.now()).max(Duration::from_secs(1)));
        let suspended = self.backend.suspend(after);
        for (name, step) in self.steps.clone().into_iter().rev() {
            run_step(&name, "resumed", move || step.resumed());
        }
        match suspended {
            Ok(by_alarm) => {
                self.led_stale = true;
                let woke = self.backend.now();
                let how = self.core.slept(woke, by_alarm);
                log!(
                    "power: woke after {:.1}s ({})",
                    woke.saturating_sub(now).as_secs_f32(),
                    match how {
                        Awake::Full if by_alarm => "the alarm, as asked",
                        Awake::Full => "not the alarm",
                        Awake::Dark => "the alarm, quietly",
                        Awake::Locked => "locked",
                    }
                );
            }
            Err(e) => {
                log!("power: suspend: {e}; trying again in {}s", super::core::RETRY.as_secs());
                self.core.sleep_failed(self.backend.now());
            }
        }
        true
    }

    fn wake_steps(&mut self) {
        for (name, step) in self.steps.clone().into_iter().rev() {
            run_step(&name, "wake", move || step.wake());
        }
        self.steps_down = false;
    }

    fn publish(&self, now: Duration, light: Light) {
        let state = match (self.core.awake(), light) {
            (Awake::Dark, _) => "awake quietly (for a timer)",
            (Awake::Locked, _) => "locked",
            (Awake::Full, Light::Dim) => "awake, dimmed",
            (Awake::Full, _) => "awake",
        };
        let report = Report {
            as_of: now,
            state: state.into(),
            light: self.light.unwrap_or(self.preference),
            preference: self.preference,
            idle: self.core.idle(now),
            policy: Some(self.core.policy),
            holds: self.core.holds().map(|h| (h.name.clone(), h.needs, now.saturating_sub(h.since))).collect(),
            timers: self.core.timers().map(|t| (t.name.clone(), t.deadline.saturating_sub(now), t.wakes)).collect(),
        };
        *lock(&self.handle.shared.report) = report;
    }
}

/// Runs a step on its own thread, waiting at most [`STEP_LIMIT`] for it.
fn run_step(name: &str, what: &str, f: impl FnOnce() + Send + 'static) {
    let (done, finished) = mpsc::channel();
    let spawned = std::thread::Builder::new().name(format!("{what} {name}")).spawn(move || {
        f();
        let _ = done.send(());
    });
    if let Err(e) = spawned {
        log!("power: {what} step {name}: {e}");
        return;
    }
    if let Err(RecvTimeoutError::Timeout) = finished.recv_timeout(STEP_LIMIT) {
        log!("power: {what} step {name} still running after {}s; going on without it", STEP_LIMIT.as_secs());
    }
}

/// The real thing.
pub(crate) struct System;

impl System {
    /// The policy as the `/power` settings have it.
    pub fn policy() -> Policy {
        Policy {
            dim_after: settings::get(&keys::DIM),
            sleep_after: settings::get(&keys::SLEEP),
            sleep_after_on_usb: settings::get(&keys::USB_SLEEP),
            button: settings::get(&keys::BUTTON),
        }
    }
}

impl Backend for System {
    fn now(&self) -> Duration {
        crate::sys::clock::since_boot()
    }

    fn wait(&mut self, rx: &Receiver<Msg>, until: Option<Duration>) -> Option<Msg> {
        match until {
            Some(t) => rx.recv_timeout(t.saturating_sub(self.now())).ok(),
            None => rx.recv().ok(),
        }
    }

    fn prepare(&mut self) {
        // The battery may run out while asleep.
        settings::flush();
    }

    fn suspend(&mut self, after: Option<Duration>) -> io::Result<bool> {
        super::hw::suspend(after)
    }

    fn late_waking_press(&self) -> bool {
        matches!(crate::board::get().power_button(), crate::board::PowerButton::Uevent(_))
    }

    fn usb_power(&self) -> bool {
        super::hw::usb_power().unwrap_or(true)
    }

    fn set_light(&mut self, level: u32) {
        // Without a frontlight, as on the Kindle 4, there's nothing to set or to tell about.
        if crate::board::get().power.backlight.is_none() {
            return;
        }
        if let Err(e) = crate::power::backlight::set(level) {
            log!("power: light: {e}");
        }
        crate::changes::notify(crate::changes::Change::Light);
    }

    fn light_preference(&self) -> u32 {
        crate::power::light_preference()
    }

    fn set_fast_cpu(&mut self, fast: bool) {
        if let Err(e) = super::hw::set_fast_cpu(fast) {
            log!("power: cpu speed: {e}");
        }
    }

    fn battery_status(&self) -> String {
        super::hw::battery().map(|b| b.status).unwrap_or_default()
    }

    fn set_led(&mut self, led: Led) {
        if let Err(e) = super::hw::set_led(led) {
            log!("power: led: {e}");
        }
    }

    fn set_locked(&mut self, locked: bool) {
        crate::ui::set_locked(locked);
    }
}

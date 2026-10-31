//! The controller thread: feeds what the rest of the system says (holds,
//! timers, activity, the button) into [`Core`], and carries out its plans
//! on a [`Backend`]: the hardware, or a fake one in tests.

use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::oneshot;

use super::core::{Awake, Button, Core, HoldEntry, Light, Needs, Policy, TimerEntry};
use super::{Hold, Step, Wake};
use crate::log;

/// How long a sleep or wake step may take before the controller stops
/// waiting for it.
const STEP_LIMIT: Duration = Duration::from_secs(10);

pub(crate) enum Msg {
    Hold { id: u64, name: String, needs: Needs },
    Needs(u64, Needs),
    Limit(u64, Duration),
    Release(u64),
    Timer { id: u64, entry: TimerEntry, fire: oneshot::Sender<Wake> },
    Cancel(u64),
    Activity,
    /// The battery or charger changed; USB power may have come or gone.
    Supply,
    Button,
    Sleep(Option<Duration>),
    WakeUp,
    Light(u32),
    Policy(Policy),
    Step(String, Arc<dyn Step>),
    #[cfg(test)]
    Stop,
}

/// What the controller does things with.
pub(crate) trait Backend: Send + 'static {
    /// Time since boot, suspended time included.
    fn now(&self) -> Duration;
    /// The next message, or `None` once `until` has passed.
    fn wait(&mut self, rx: &Receiver<Msg>, until: Option<Duration>) -> Option<Msg>;
    /// Suspends until the power button, or the alarm `after` from now.
    /// Returns whether the alarm woke us.
    fn suspend(&mut self, after: Option<Duration>) -> io::Result<bool>;
    fn usb_power(&self) -> bool;
    fn set_light(&mut self, level: u32);
    /// The level the user chose, at startup.
    fn light_preference(&self) -> u32;
    fn save_light_preference(&mut self, level: u32);
    fn save_policy(&mut self, policy: &Policy);
}

/// What the controller publishes for others to read without asking it.
#[derive(Default)]
pub(crate) struct Shared {
    pub low_latency: AtomicBool,
    pub report: Mutex<Report>,
}

#[derive(Clone, Debug, Default)]
pub struct Report {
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
        Handle { tx: None, clock: Arc::new(crate::clock::since_boot), ids: Arc::default(), shared: Arc::default() }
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
}

pub(crate) struct Controller<B: Backend> {
    core: Core,
    backend: B,
    rx: Receiver<Msg>,
    handle: Handle,
    fire: HashMap<u64, oneshot::Sender<Wake>>,
    steps: Vec<(String, Arc<dyn Step>)>,
    /// Whether this controller owns the frontlight (it doesn't hosted).
    owns_light: bool,
    preference: u32,
    light: Option<u32>,
    /// Whether the sleep steps ran and the wake steps haven't yet.
    steps_down: bool,
}

impl<B: Backend> Controller<B> {
    /// `owner` is false when running hosted: no sleeping, and the light
    /// is only set when asked to.
    pub fn new(backend: B, clock: Arc<dyn Fn() -> Duration + Send + Sync>, policy: Policy, owner: bool) -> (Controller<B>, Handle) {
        let (tx, rx) = mpsc::channel();
        let handle = Handle { tx: Some(tx), clock, ids: Arc::default(), shared: Arc::default() };
        let core = Core::new(backend.now(), policy, owner);
        let preference = backend.light_preference();
        let controller = Controller {
            core,
            backend,
            rx,
            handle: handle.clone(),
            fire: HashMap::new(),
            steps: Vec::new(),
            owns_light: owner,
            preference,
            light: None,
            steps_down: false,
        };
        (controller, handle)
    }

    pub fn run(mut self) {
        loop {
            let now = self.backend.now();
            self.core.set_usb_power(now, self.backend.usb_power());
            for h in self.core.expire(now) {
                log!("power: {} held for {}s, past its limit; released", h.name, now.saturating_sub(h.since).as_secs());
            }
            for (id, timer) in self.core.due(now) {
                self.fire(id, timer, now);
            }
            let plan = self.core.plan(now);
            if plan.sleep.is_none() && self.steps_down && self.core.awake() == Awake::Full && !self.core.retrying() {
                self.wake_steps();
            }
            self.set_light(if self.steps_down { Light::Off } else { plan.light });
            self.handle.shared.low_latency.store(plan.low_latency, Ordering::Relaxed);
            self.publish(now, plan.light);
            if let Some(alarm) = plan.sleep {
                self.sleep(alarm);
                continue;
            }
            if let Some(msg) = self.backend.wait(&self.rx, plan.next) {
                if !self.handle(msg) {
                    return;
                }
            }
        }
    }

    fn handle(&mut self, msg: Msg) -> bool {
        let now = self.backend.now();
        match msg {
            Msg::Hold { id, name, needs } => self.core.add_hold(id, HoldEntry { name, needs, since: now, until: None }),
            Msg::Needs(id, needs) => self.core.set_needs(id, needs),
            Msg::Limit(id, until) => self.core.limit(id, until),
            Msg::Release(id) => {
                self.core.release(id);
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
            // Only to look again: the loop reads the supply every time.
            Msg::Supply => {}
            Msg::Button => match self.core.button(now) {
                Button::Ignored => {}
                Button::Sleep(Ok(())) => log!("power: button: going to sleep"),
                Button::Sleep(Err(e)) => log!("power: button: {e}"),
                Button::Cancelled => log!("power: button: staying awake"),
                Button::Woke => log!("power: button: waking up"),
            },
            Msg::Sleep(wake_after) => match self.core.request_sleep(now, wake_after) {
                Ok(()) => {}
                Err(e) => log!("power: sleep: {e}"),
            },
            Msg::WakeUp => {
                if self.core.wake_fully(now) {
                    log!("power: waking up");
                }
            }
            Msg::Light(level) => {
                self.preference = level;
                self.backend.save_light_preference(level);
                if self.owns_light {
                    // Setting the light is someone being here.
                    self.core.activity(now);
                } else {
                    self.backend.set_light(level);
                }
            }
            Msg::Policy(policy) => {
                self.core.policy = policy;
                self.backend.save_policy(&policy);
            }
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
            self.core.add_hold(id, HoldEntry { name: format!("timer {}", timer.name), needs: Needs::AWAKE, since: now, until: None });
            Hold::from_parts(id, Needs::AWAKE, self.handle.clone())
        });
        // If the owner went away meanwhile, the hold is dropped and released.
        let _ = tx.send(Wake { hold });
    }

    fn set_light(&mut self, light: Light) {
        if !self.owns_light {
            return;
        }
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

    fn sleep(&mut self, alarm: Option<Duration>) {
        let now = self.backend.now();
        if !self.steps_down {
            log!("power: going to sleep (idle {}s)", self.core.idle(now).as_secs());
            for (name, step) in self.steps.clone() {
                run_step(&name, "sleep", move || step.sleep());
            }
            self.steps_down = true;
        }
        let after = alarm.map(|a| a.saturating_sub(self.backend.now()).max(Duration::from_secs(1)));
        match self.backend.suspend(after) {
            Ok(by_alarm) => {
                let woke = self.backend.now();
                let how = self.core.slept(woke, by_alarm);
                log!(
                    "power: woke after {:.1}s ({})",
                    woke.saturating_sub(now).as_secs_f32(),
                    match how {
                        Awake::Full if by_alarm => "the alarm, as asked",
                        Awake::Full => "not the alarm",
                        Awake::Dark => "the alarm, quietly",
                    }
                );
            }
            Err(e) => {
                log!("power: suspend: {e}; trying again in {}s", super::core::RETRY.as_secs());
                self.core.sleep_failed(self.backend.now());
            }
        }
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
            (Awake::Full, Light::Dim) => "awake, dimmed",
            (Awake::Full, _) => "awake",
        };
        let report = Report {
            state: state.into(),
            light: self.light.unwrap_or(self.preference),
            preference: self.preference,
            idle: self.core.idle(now),
            policy: Some(self.core.policy),
            holds: self.core.holds().map(|h| (h.name.clone(), h.needs, now.saturating_sub(h.since))).collect(),
            timers: self.core.timers().map(|t| (t.name.clone(), t.deadline.saturating_sub(now), t.wakes)).collect(),
        };
        *self.handle.shared.report.lock().unwrap() = report;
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

const LIGHT: &str = "/var/local/dwindle/light";
const POLICY: &str = "/var/local/dwindle/power";

impl System {
    /// The saved policy: `dim`, `sleep` and `usb-sleep` lines in seconds,
    /// or `never`.
    pub fn policy() -> Policy {
        let mut policy = Policy::default();
        let Ok(text) = std::fs::read_to_string(POLICY) else { return policy };
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            let value = match value.trim() {
                "never" => None,
                v => match v.parse() {
                    Ok(secs) => Some(Duration::from_secs(secs)),
                    Err(_) => continue,
                },
            };
            match key.trim() {
                "dim" => policy.dim_after = value,
                "sleep" => policy.sleep_after = value,
                "usb-sleep" => policy.sleep_after_on_usb = value,
                _ => {}
            }
        }
        policy
    }
}

fn secs(d: Option<Duration>) -> String {
    d.map_or("never".into(), |d| d.as_secs().to_string())
}

impl Backend for System {
    fn now(&self) -> Duration {
        crate::clock::since_boot()
    }

    fn wait(&mut self, rx: &Receiver<Msg>, until: Option<Duration>) -> Option<Msg> {
        match until {
            Some(t) => rx.recv_timeout(t.saturating_sub(self.now())).ok(),
            None => rx.recv().ok(),
        }
    }

    fn suspend(&mut self, after: Option<Duration>) -> io::Result<bool> {
        super::hw::suspend(after)
    }

    fn usb_power(&self) -> bool {
        super::hw::usb_power().unwrap_or(true)
    }

    fn set_light(&mut self, level: u32) {
        if let Err(e) = crate::backlight::set(level) {
            log!("power: light: {e}");
        }
        crate::changes::notify(crate::changes::Change::Light);
    }

    fn light_preference(&self) -> u32 {
        let saved = std::fs::read_to_string(LIGHT).ok().and_then(|t| t.trim().parse().ok());
        saved.or_else(|| crate::backlight::get().ok()).unwrap_or(0)
    }

    fn save_light_preference(&mut self, level: u32) {
        let _ = std::fs::write(LIGHT, level.to_string());
    }

    fn save_policy(&mut self, p: &Policy) {
        let text = format!("dim={}\nsleep={}\nusb-sleep={}\n", secs(p.dim_after), secs(p.sleep_after), secs(p.sleep_after_on_usb));
        if let Err(e) = std::fs::write(POLICY, text) {
            log!("power: saving {POLICY}: {e}");
        }
    }
}

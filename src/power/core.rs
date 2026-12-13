//! The controller's decisions, free of threads, channels and hardware so
//! they can be tested with a made-up clock. Times are durations since
//! boot, suspended time included.
//!
//! Awake, the system steps down as it's left alone: the light dims, then the screen locks,
//! then the system sleeps. Holds stop it at a step (see [`Needs`]). The power button locks the
//! screen, and with [`ButtonPress::Sleep`] sleeps the system too, as soon as nothing keeps
//! it running; pressed while locked or asleep, it brings everything back.

use std::collections::BTreeMap;
use std::time::Duration;

/// Don't sleep on our own if a wake-up is due sooner than this: resuming
/// costs more than staying up.
pub const MIN_SLEEP: Duration = Duration::from_secs(5);
/// How long a quiet wake stays up when nothing holds it, for lazy timers that came due. Work
/// a waking timer starts keeps its [`super::Wake`]: in a quiet wake, nothing else holds the
/// system up but what keeps it running.
pub const DARK_GRACE: Duration = Duration::from_secs(1);
/// How long the CPU runs at full speed after someone was last here: the
/// governor takes its time to notice a burst of work, and the screen's
/// answer to a touch is exactly such a burst.
pub const FAST_CPU: Duration = Duration::from_secs(2);
/// Presses this soon after the power button woke us are the same press.
pub const BUTTON_COOLDOWN: Duration = Duration::from_millis(1500);
/// How long after a wake the waking press may still arrive, where the press is told late: the
/// Kindle 4's driver waits up to 2.5 s for the button to come up before it says, and only
/// once the system is running again.
pub const LATE_WAKING_PRESS: Duration = Duration::from_secs(5);
/// When the kernel refuses to suspend (a wakeup event in progress).
pub const RETRY: Duration = Duration::from_secs(5);
/// How long a sleep waits after the last hold that kept the system running is let go: a hold
/// can be let go and taken straight back, as between one track and the next.
pub const RUNNING_GRACE: Duration = Duration::from_secs(3);

pub use dwindle_api::power::{Needs, WAKE_LIMIT};

/// What a press of the power button does while the screen is in use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonPress {
    /// Locks the screen and sleeps, as soon as nothing keeps the system running.
    #[default]
    Sleep,
    /// Locks the screen. The system sleeps later, once it's been left alone as long as
    /// [`Policy::sleep_after`] says.
    Lock,
}

impl crate::settings::Type for ButtonPress {
    fn parse(text: &str) -> Result<ButtonPress, String> {
        match text {
            "sleep" => Ok(ButtonPress::Sleep),
            "lock" => Ok(ButtonPress::Lock),
            t => Err(format!("{t:?} isn't sleep or lock")),
        }
    }

    fn format(&self) -> String {
        match self {
            ButtonPress::Sleep => "sleep",
            ButtonPress::Lock => "lock",
        }
        .to_owned()
    }
}

/// When to dim, lock and sleep on our own. `None` is never.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    pub dim_after: Option<Duration>,
    /// When the screen locks, and on battery when the system sleeps too.
    pub sleep_after: Option<Duration>,
    /// When the system sleeps instead of `sleep_after` while on USB power: sleeping drops the
    /// USB link, which is usually the way in while plugged in. The screen still locks at
    /// `sleep_after`.
    pub sleep_after_on_usb: Option<Duration>,
    pub button: ButtonPress,
}

impl Default for Policy {
    fn default() -> Policy {
        use crate::settings::keys;
        Policy {
            dim_after: keys::DIM.default,
            sleep_after: keys::SLEEP.default,
            sleep_after_on_usb: keys::USB_SLEEP.default,
            button: keys::BUTTON.default,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Awake {
    /// Somebody is here: the light is on (or dimmed) and the screen takes touches.
    Full,
    /// The screen is locked and the light off, and the system runs on: only the power button
    /// brings the screen back.
    Locked,
    /// An alarm woke us for a timer: the screen still says asleep, and we
    /// go back to sleep once nothing holds us.
    Dark,
}

#[derive(Clone, Debug)]
pub struct HoldEntry {
    pub name: String,
    pub needs: Needs,
    /// The app it's for, whose `awake`, `screen` and `light` count only while it's in front.
    /// `None` for the system's own.
    pub owner: Option<String>,
    pub since: Duration,
    /// Released at this time if still held: a backstop against leaks.
    pub until: Option<Duration>,
    /// Handed out by a waking timer as it fired, to its owner: the one kind besides one that
    /// keeps the system running that keeps a quiet wake up.
    pub wake: bool,
}

#[derive(Clone, Debug)]
pub struct TimerEntry {
    pub name: String,
    pub deadline: Duration,
    /// How much later than `deadline` it may fire, so that wake-ups can
    /// be shared.
    pub slack: Duration,
    /// Whether it wakes the system. A lazy one that comes due while asleep
    /// fires on the next wake.
    pub wakes: bool,
    /// How long the hold a waking one hands its owner lasts at most, or `None` for as
    /// long as it's held.
    pub limit: Option<Duration>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Light {
    On,
    Dim,
    Off,
}

/// The power light's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Led {
    Off,
    /// Amber.
    Charging,
    /// Green.
    Charged,
}

impl Led {
    /// On USB power, how charging is going, from the battery's status; off
    /// otherwise, as it would drain the battery while asleep.
    pub fn for_supply(usb_power: bool, battery_status: &str) -> Led {
        match (usb_power, battery_status) {
            (true, "Charging") => Led::Charging,
            (true, "Full") => Led::Charged,
            _ => Led::Off,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Plan {
    pub light: Light,
    pub low_latency: bool,
    /// Suspend now, with the RTC alarm set for this time (or none).
    pub sleep: Option<Option<Duration>>,
    /// Keep the CPU at full speed.
    pub fast_cpu: bool,
    /// A sleep failed and is still wanted: it's tried again at `next`, and the services made
    /// ready for it stay so until then.
    pub again: bool,
    /// When to plan again if nothing happens before.
    pub next: Option<Duration>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Button {
    /// The press that woke us, arriving late.
    Ignored,
    /// The screen locked, and the system sleeps as soon as nothing in this list, the holds
    /// that keep it running, is left.
    Sleep(Vec<String>),
    /// The screen locked, with the system running on.
    Locked,
    /// The screen unlocked, and any sleep that was waiting called off.
    Unlocked,
    /// A quiet wake turned into a full one.
    Woke,
}

pub struct Core {
    pub policy: Policy,
    usb_power: bool,
    can_sleep: bool,
    holds: BTreeMap<u64, HoldEntry>,
    timers: BTreeMap<u64, TimerEntry>,
    awake: Awake,
    awake_since: Duration,
    /// When someone was last here: touched the screen, plugged in, or locked the screen,
    /// which the idle sleep after a lock counts from.
    last_activity: Duration,
    ignore_button_until: Duration,
    /// Whether the press that woke the system arrives after the wake as a press of its own,
    /// as on the Kindle 4, rather than as the wake alone.
    pub late_waking_press: bool,
    /// Until when the next press is the one that woke the system, told late.
    waking_press_until: Duration,
    /// A sleep was asked for: it happens as soon as nothing keeps the system running.
    sleep_requested: bool,
    /// A requested sleep with a time limit: wake fully at this time.
    wake_fully_at: Option<Duration>,
    retry_at: Option<Duration>,
    /// The app in front, whose holds count in full.
    front: Option<String>,
    /// When a hold last stopped keeping the system running.
    ran_until: Option<Duration>,
}

impl Core {
    /// `can_sleep` is false in a build without the `sleep` feature.
    pub fn new(now: Duration, policy: Policy, can_sleep: bool) -> Core {
        Core {
            policy,
            usb_power: false,
            can_sleep,
            holds: BTreeMap::new(),
            timers: BTreeMap::new(),
            awake: Awake::Full,
            awake_since: now,
            last_activity: now,
            ignore_button_until: Duration::ZERO,
            late_waking_press: false,
            waking_press_until: Duration::ZERO,
            sleep_requested: false,
            wake_fully_at: None,
            retry_at: None,
            front: None,
            ran_until: None,
        }
    }

    pub fn awake(&self) -> Awake {
        self.awake
    }

    pub fn idle(&self, now: Duration) -> Duration {
        now.saturating_sub(self.last_activity)
    }

    pub fn holds(&self) -> impl Iterator<Item = &HoldEntry> {
        self.holds.values()
    }

    pub fn timers(&self) -> impl Iterator<Item = &TimerEntry> {
        self.timers.values()
    }

    pub fn add_hold(&mut self, id: u64, entry: HoldEntry) {
        self.holds.insert(id, entry);
    }

    pub fn set_needs(&mut self, id: u64, needs: Needs, now: Duration) {
        if let Some(h) = self.holds.get_mut(&id) {
            if h.needs.keep_running && !needs.keep_running {
                self.ran_until = Some(now);
            }
            h.needs = needs;
        }
    }

    /// Releases a hold at `until` if it's still held, or with `None` only when it's let go.
    pub fn limit(&mut self, id: u64, until: Option<Duration>) {
        if let Some(h) = self.holds.get_mut(&id) {
            h.until = until;
        }
    }

    pub fn release(&mut self, id: u64, now: Duration) -> Option<HoldEntry> {
        let released = self.holds.remove(&id);
        if released.as_ref().is_some_and(|h| h.needs.keep_running) {
            self.ran_until = Some(now);
        }
        released
    }

    pub fn add_timer(&mut self, id: u64, entry: TimerEntry) {
        self.timers.insert(id, entry);
    }

    pub fn cancel(&mut self, id: u64) {
        self.timers.remove(&id);
    }

    /// The app now in front, or none.
    pub fn set_front(&mut self, app: Option<String>) {
        self.front = app;
    }

    /// Whether USB supplies power. Plugging or unplugging the cable is
    /// someone being here: otherwise a device on USB power long past the
    /// battery's idle timeout would sleep the moment it is unplugged. It counts with the
    /// screen locked too, though the screen stays locked.
    pub fn set_usb_power(&mut self, now: Duration, on: bool) {
        if on != self.usb_power {
            self.usb_power = on;
            if self.awake != Awake::Dark {
                self.last_activity = self.last_activity.max(now);
            }
        }
    }

    /// Someone touched the screen or pressed a key. Only with the screen in use: nobody is
    /// using a screen that's locked or says asleep.
    pub fn activity(&mut self, now: Duration) {
        if self.awake == Awake::Full {
            self.last_activity = self.last_activity.max(now);
        }
    }

    pub fn button(&mut self, now: Duration) -> Button {
        if now < self.ignore_button_until {
            return Button::Ignored;
        }
        if now < std::mem::take(&mut self.waking_press_until) {
            return Button::Ignored;
        }
        match self.awake {
            Awake::Dark => {
                self.wake_fully(now);
                Button::Woke
            }
            Awake::Locked => {
                self.wake_fully(now);
                Button::Unlocked
            }
            // A build that doesn't sleep, recovery, doesn't lock on its own either: the lock is
            // the way down to a sleep, and recovery's screen has its password on it.
            Awake::Full if !self.can_sleep => Button::Ignored,
            Awake::Full if self.policy.button == ButtonPress::Sleep => {
                self.lock(now);
                self.ask_to_sleep(None);
                Button::Sleep(self.running().map(|h| h.name.clone()).collect())
            }
            Awake::Full => {
                self.lock(now);
                Button::Locked
            }
        }
    }

    /// The holds that keep the system running, whatever's asked of it.
    fn running(&self) -> impl Iterator<Item = &HoldEntry> {
        self.holds.values().filter(|h| h.needs.keep_running)
    }

    /// Whether a sleep that's asked for now would happen now, and why not.
    pub fn may_sleep(&self) -> Result<(), String> {
        if !self.can_sleep {
            return Err("this build doesn't sleep".into());
        }
        let running: Vec<&str> = self.running().map(|h| h.name.as_str()).collect();
        if !running.is_empty() {
            return Err(format!("not now: kept running by {}", running.join(", ")));
        }
        Ok(())
    }

    /// Locks the screen and sleeps as soon as possible, despite holds but for those that
    /// keep the system running, which it refuses for. With `wake_after`, it wakes fully again
    /// after that long.
    pub fn request_sleep(&mut self, now: Duration, wake_after: Option<Duration>) -> Result<(), String> {
        self.may_sleep()?;
        self.lock(now);
        self.ask_to_sleep(wake_after.map(|d| now + d));
        Ok(())
    }

    fn ask_to_sleep(&mut self, wake_fully_at: Option<Duration>) {
        self.sleep_requested = true;
        self.wake_fully_at = wake_fully_at;
        self.retry_at = None;
    }

    /// Locks the screen, with the system running on, for as long as it's held or until it's
    /// been left alone as long as the policy says. Returns whether it was in use.
    pub fn lock(&mut self, now: Duration) -> bool {
        if self.awake != Awake::Full {
            return false;
        }
        self.awake = Awake::Locked;
        self.last_activity = self.last_activity.max(now);
        true
    }

    /// Brings the screen back from a lock or a quiet wake, calling off any sleep that was
    /// waiting. Returns whether it wasn't in use.
    pub fn wake_fully(&mut self, now: Duration) -> bool {
        let was = self.awake;
        self.awake = Awake::Full;
        self.sleep_requested = false;
        self.retry_at = None;
        // A sleep that was to end in a full wake at some time has ended in one. Left set,
        // that time would stand as an alarm always about to go off, and nothing would
        // sleep on its own again.
        self.wake_fully_at = None;
        self.activity(now);
        was != Awake::Full
    }

    /// Releases holds past their limit and returns them.
    pub fn expire(&mut self, now: Duration) -> Vec<HoldEntry> {
        let expired: Vec<u64> = self.holds.iter().filter(|(_, h)| h.until.is_some_and(|u| u <= now)).map(|(id, _)| *id).collect();
        expired.into_iter().filter_map(|id| self.release(id, now)).collect()
    }

    /// Removes and returns the timers due by `now`, earliest first.
    pub fn due(&mut self, now: Duration) -> Vec<(u64, TimerEntry)> {
        let ids: Vec<u64> = self.timers.iter().filter(|(_, t)| t.deadline <= now).map(|(id, _)| *id).collect();
        let mut due: Vec<(u64, TimerEntry)> = ids.into_iter().filter_map(|id| Some((id, self.timers.remove(&id)?))).collect();
        due.sort_by_key(|(_, t)| t.deadline);
        due
    }

    /// When to set the RTC alarm: the latest time that still serves the
    /// waking timer that is least patient. Every timer due by then fires
    /// on that one wake.
    pub fn alarm(&self) -> Option<Duration> {
        let timers = self.timers.values().filter(|t| t.wakes).map(|t| t.deadline + t.slack);
        timers.chain(self.wake_fully_at).min()
    }

    /// What a hold asks for as things are: an app's `awake`, `screen` and `light` only while
    /// it's in front, and in a quiet wake, only a timer's wake and what keeps the system
    /// running. A quiet wake is for the timers that woke it: the rest (a session, a USB mode,
    /// a print) wait for a full wake, as a session that died with the link while asleep
    /// would otherwise keep every quiet wake up.
    fn counts(&self, h: &HoldEntry) -> Needs {
        let in_front = h.owner.is_none() || h.owner == self.front;
        let in_dark = self.awake == Awake::Dark && !h.wake;
        if in_front && !in_dark { h.needs } else { h.needs.in_the_background() }
    }

    fn any(&self, need: impl Fn(&Needs) -> bool) -> bool {
        self.holds.values().any(|h| need(&self.counts(h)))
    }

    /// The plan for now, after locking the screen if it's been left alone long enough.
    pub fn plan(&mut self, now: Duration) -> Plan {
        let mut next: Option<Duration> = None;
        let mut soon = |t: Duration| next = Some(next.map_or(t, |n: Duration| n.min(t)));
        // Awake, timers fire on time; slack is only for sharing wake-ups.
        self.timers.values().for_each(|t| soon(t.deadline));
        self.holds.values().filter_map(|h| h.until).for_each(&mut soon);

        // The screen locks once left alone as long as the battery's sleep says, on USB power
        // too, unless something's using it. The idle sleep counts from the same time.
        if self.awake == Awake::Full
            && self.can_sleep
            && let Some(after) = self.policy.sleep_after
            && !self.any(Needs::stops_idle_lock)
        {
            let at = self.last_activity + after;
            if now >= at {
                self.awake = Awake::Locked;
            } else {
                soon(at);
            }
        }

        let running = self.holds.values().any(|h| h.needs.keep_running);
        // A hold let go of just now may be taken straight back.
        let settling = match self.ran_until {
            Some(t) if !running && now < t + RUNNING_GRACE => {
                soon(t + RUNNING_GRACE);
                true
            }
            _ => false,
        };
        let held = self.any(Needs::stops_idle_sleep);
        let want_sleep = self.can_sleep
            && !running
            && !settling
            && if self.sleep_requested {
                true
            } else {
                let after = match self.awake {
                    Awake::Dark => Some((self.awake_since, DARK_GRACE)),
                    Awake::Full | Awake::Locked => {
                        let after = if self.usb_power { self.policy.sleep_after_on_usb } else { self.policy.sleep_after };
                        after.map(|a| (self.last_activity, a))
                    }
                };
                match after {
                    Some((from, after)) if !held => {
                        let at = from + after;
                        if now < at {
                            soon(at);
                        }
                        now >= at
                    }
                    _ => false,
                }
            };

        // A failed sleep is tried again only while it's still wanted: someone turning up
        // meanwhile, or taking a hold, ends that.
        let again = want_sleep && self.retry_at.is_some_and(|retry| now < retry);
        let sleep = match (want_sleep, self.retry_at) {
            (false, _) => None,
            (true, Some(retry)) if now < retry => {
                soon(retry);
                None
            }
            (true, _) => {
                let alarm = self.alarm();
                // A timer due very soon fires while still awake (its
                // deadline is in `next`); then we try again. Asked to
                // sleep, we sleep anyway and let the alarm wake us.
                if !self.sleep_requested && alarm.is_some_and(|a| a < now + MIN_SLEEP) { None } else { Some(alarm) }
            }
        };

        let light = if sleep.is_some() || self.awake != Awake::Full {
            Light::Off
        } else if self.any(|n| n.light) {
            Light::On
        } else {
            match self.policy.dim_after {
                Some(after) if now < self.last_activity + after => {
                    soon(self.last_activity + after);
                    Light::On
                }
                Some(_) => Light::Dim,
                None => Light::On,
            }
        };

        let recent = self.awake == Awake::Full && now < self.last_activity + FAST_CPU;
        if sleep.is_none() && recent {
            soon(self.last_activity + FAST_CPU);
        }
        let fast_cpu = sleep.is_none() && (recent || self.any(|n| n.fast_cpu));

        Plan { light, low_latency: self.any(|n| n.low_latency), sleep, fast_cpu, again, next }
    }

    /// The system is running again after sleeping. Returns how it woke: fully, with the
    /// screen in use, or quietly for a timer.
    pub fn slept(&mut self, now: Duration, by_alarm: bool) -> Awake {
        self.sleep_requested = false;
        self.retry_at = None;
        // The RTC counts whole seconds.
        let asked = self.wake_fully_at.is_some_and(|t| t <= now + Duration::from_secs(1));
        if !by_alarm || asked {
            self.wake_fully_at = None;
            self.awake = Awake::Full;
            self.last_activity = now;
            if !by_alarm {
                self.ignore_button_until = now + BUTTON_COOLDOWN;
                if self.late_waking_press {
                    self.waking_press_until = now + LATE_WAKING_PRESS;
                }
            }
        } else {
            self.awake = Awake::Dark;
        }
        self.awake_since = now;
        self.awake
    }

    pub fn sleep_failed(&mut self, now: Duration) {
        self.retry_at = Some(now + RETRY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    fn policy() -> Policy {
        Policy { dim_after: Some(s(60)), sleep_after: Some(s(120)), sleep_after_on_usb: None, button: ButtonPress::Sleep }
    }

    fn hold(name: &str, needs: Needs) -> HoldEntry {
        HoldEntry { name: name.into(), needs, owner: None, since: Duration::ZERO, until: None, wake: false }
    }

    fn app_hold(app: &str, name: &str, needs: Needs) -> HoldEntry {
        HoldEntry { owner: Some(app.into()), ..hold(name, needs) }
    }

    fn timer(deadline: u64, slack: u64, wakes: bool) -> TimerEntry {
        TimerEntry { name: format!("t{deadline}"), deadline: s(deadline), slack: s(slack), wakes, limit: Some(WAKE_LIMIT) }
    }

    #[test]
    fn idle_dims_then_locks_and_sleeps() {
        let mut core = Core::new(s(0), policy(), true);
        assert_eq!(core.plan(s(10)), Plan { light: Light::On, low_latency: false, sleep: None, fast_cpu: false, again: false, next: Some(s(60)) });
        assert_eq!(core.plan(s(60)), Plan { light: Light::Dim, low_latency: false, sleep: None, fast_cpu: false, again: false, next: Some(s(120)) });
        assert_eq!(core.plan(s(120)).sleep, Some(None));
        assert_eq!(core.awake(), Awake::Locked);
        assert_eq!(core.plan(s(120)).light, Light::Off);
    }

    #[test]
    fn activity_restarts_the_clock() {
        let mut core = Core::new(s(0), policy(), true);
        core.activity(s(100));
        assert_eq!(core.plan(s(130)).light, Light::On);
        assert_eq!(core.plan(s(219)).sleep, None);
        assert_eq!(core.plan(s(220)).sleep, Some(None));
    }

    #[test]
    fn the_power_light_shows_how_charging_is_going_and_only_on_usb() {
        assert_eq!(Led::for_supply(true, "Charging"), Led::Charging);
        assert_eq!(Led::for_supply(true, "Full"), Led::Charged);
        assert_eq!(Led::for_supply(true, "Not charging"), Led::Off);
        assert_eq!(Led::for_supply(true, "Discharging"), Led::Off);
        for status in ["Charging", "Full", "Discharging", "Not charging"] {
            assert_eq!(Led::for_supply(false, status), Led::Off);
        }
    }

    #[test]
    fn on_usb_power_the_screen_locks_and_the_system_stays_up() {
        let mut core = Core::new(s(0), policy(), true);
        core.set_usb_power(s(0), true);
        assert_eq!(core.plan(s(119)).light, Light::Dim);
        let plan = core.plan(s(10_000));
        assert_eq!((plan.light, plan.sleep, plan.next), (Light::Off, None, None));
        assert_eq!(core.awake(), Awake::Locked);
    }

    #[test]
    fn usb_power_has_its_own_sleep_and_the_lock_waits_for_the_batterys() {
        let mut core = Core::new(s(0), Policy { sleep_after: Some(s(600)), sleep_after_on_usb: Some(s(60)), ..policy() }, true);
        core.set_usb_power(s(0), true);
        // Sooner than the lock: straight to sleep.
        assert_eq!(core.plan(s(60)).sleep, Some(None));
        assert_eq!(core.awake(), Awake::Full);
    }

    #[test]
    fn a_waking_press_told_late_is_the_one_press_ignored() {
        let mut core = Core::new(s(0), policy(), true);
        core.late_waking_press = true;
        core.slept(s(100), false);
        // As on the Kindle 4: the press that woke the system, 2 s after the wake.
        assert_eq!(core.button(s(102)), Button::Ignored);
        assert!(matches!(core.button(s(103)), Button::Sleep(_)), "the next press is a press");
        // A press held too long to be told at all leaves the next one after the wait a press.
        core.slept(s(200), false);
        assert!(matches!(core.button(s(200) + LATE_WAKING_PRESS), Button::Sleep(_)));
    }

    #[test]
    fn unplugging_restarts_the_idle_clock() {
        let mut core = Core::new(s(0), policy(), true);
        core.set_usb_power(s(0), true);
        core.set_usb_power(s(10_000), false);
        let plan = core.plan(s(10_000));
        assert_eq!((plan.light, plan.sleep, plan.fast_cpu), (Light::On, None, true));
        // Once the CPU has slowed down again, the next thing is the dimming.
        assert_eq!(core.plan(s(10_000) + FAST_CPU).next, Some(s(10_060)));
        assert_eq!(core.plan(s(10_120)).sleep, Some(None));
    }

    #[test]
    fn unplugging_while_locked_restarts_the_sleep_clock_and_keeps_the_lock() {
        let mut core = Core::new(s(0), policy(), true);
        core.set_usb_power(s(0), true);
        core.plan(s(10_000));
        assert_eq!(core.awake(), Awake::Locked);
        core.set_usb_power(s(10_000), false);
        let plan = core.plan(s(10_000));
        assert_eq!((plan.light, plan.sleep, plan.next), (Light::Off, None, Some(s(10_120))));
        assert_eq!(core.awake(), Awake::Locked);
        assert_eq!(core.plan(s(10_120)).sleep, Some(None));
    }

    #[test]
    fn an_awake_hold_lets_the_screen_lock_but_not_the_system_sleep() {
        let mut core = Core::new(s(0), policy(), true);
        core.add_hold(1, hold("ssh", Needs::AWAKE));
        assert_eq!(core.plan(s(119)).next, Some(s(120)), "the lock is planned for");
        let plan = core.plan(s(1000));
        assert_eq!((plan.light, plan.sleep, plan.next), (Light::Off, None, None));
        assert_eq!(core.awake(), Awake::Locked);
        core.release(1, s(1000));
        assert_eq!(core.plan(s(1000)).sleep, Some(None));
    }

    #[test]
    fn a_screen_hold_stops_the_lock_but_not_the_dimming() {
        let mut core = Core::new(s(0), policy(), true);
        core.add_hold(1, hold("vnc", Needs::SCREEN));
        let plan = core.plan(s(1000));
        assert_eq!((plan.light, plan.sleep), (Light::Dim, None));
        assert_eq!(core.awake(), Awake::Full);
        core.release(1, s(1000));
        assert_eq!(core.plan(s(1000)).sleep, Some(None));
    }

    #[test]
    fn a_light_hold_stops_dimming_locking_and_sleeping() {
        let mut core = Core::new(s(0), policy(), true);
        core.add_hold(1, hold("snake", Needs::LIGHT));
        let plan = core.plan(s(1000));
        assert_eq!((plan.light, plan.sleep), (Light::On, None));
        assert_eq!(core.awake(), Awake::Full);
    }

    #[test]
    fn an_apps_holds_count_in_full_only_while_it_is_in_front() {
        let mut core = Core::new(s(0), policy(), true);
        core.add_hold(1, app_hold("chess", "chess: game", Needs::AWAKE | Needs::LIGHT | Needs::LOW_LATENCY));
        core.set_front(Some("launcher".into()));
        let plan = core.plan(s(119));
        assert_eq!(plan.light, Light::Dim, "its light doesn't count");
        assert!(plan.low_latency, "what it needs of the network does");
        assert_eq!(core.plan(s(120)).sleep, Some(None), "nor does its awake");

        let mut core = Core::new(s(0), policy(), true);
        core.add_hold(1, app_hold("chess", "chess: game", Needs::AWAKE | Needs::LIGHT));
        core.set_front(Some("chess".into()));
        let plan = core.plan(s(1000));
        assert_eq!((plan.light, plan.sleep), (Light::On, None));
        // Sent to the background, it lets the system step down.
        core.set_front(Some("launcher".into()));
        assert_eq!(core.plan(s(1000)).sleep, Some(None));
    }

    #[test]
    fn what_keeps_the_system_running_counts_from_the_background_too() {
        let mut core = Core::new(s(0), policy(), true);
        core.set_front(Some("launcher".into()));
        core.add_hold(1, app_hold("music", "music: playing", Needs::KEEP_RUNNING | Needs::FAST_CPU));
        let plan = core.plan(s(1000));
        assert_eq!((plan.light, plan.sleep, plan.fast_cpu), (Light::Off, None, true));
        assert_eq!(core.awake(), Awake::Locked, "idle, the screen still locks");
    }

    #[test]
    fn the_button_sleeps_at_once_despite_an_awake_hold() {
        let mut core = Core::new(s(0), policy(), true);
        core.add_hold(1, hold("ssh", Needs::AWAKE | Needs::SCREEN | Needs::LIGHT));
        assert_eq!(core.button(s(5)), Button::Sleep(Vec::new()));
        assert_eq!(core.plan(s(5)).sleep, Some(None));
        core.slept(s(2000), false);
        assert_eq!(core.awake(), Awake::Full);
        assert_eq!(core.plan(s(2001)).sleep, None, "awake again, the hold counts again");
    }

    #[test]
    fn the_button_locks_and_sleeps_once_nothing_keeps_the_system_running() {
        let mut core = Core::new(s(0), policy(), true);
        core.add_hold(1, app_hold("music", "music: playing", Needs::KEEP_RUNNING));
        assert_eq!(core.button(s(5)), Button::Sleep(vec!["music: playing".to_owned()]));
        let plan = core.plan(s(5));
        assert_eq!((plan.light, plan.sleep, plan.next), (Light::Off, None, None));
        assert_eq!(core.awake(), Awake::Locked);
        // Touches don't count while it's locked.
        core.activity(s(100));
        // The music ends, and the sleep asked for happens then, whatever the time, once it's
        // clear the music isn't going on: a moment between tracks isn't the end.
        core.release(1, s(100));
        let plan = core.plan(s(100));
        assert_eq!((plan.sleep, plan.next), (None, Some(s(100) + RUNNING_GRACE)));
        assert_eq!(core.plan(s(100) + RUNNING_GRACE).sleep, Some(None));
    }

    #[test]
    fn keep_running_let_go_and_taken_again_at_once_is_no_sleep() {
        let mut core = Core::new(s(0), policy(), true);
        core.add_hold(1, app_hold("music", "music", Needs::KEEP_RUNNING));
        core.button(s(5));
        // One track ends and the next begins.
        core.release(1, s(100));
        assert_eq!(core.plan(s(101)).sleep, None);
        core.add_hold(2, app_hold("music", "music", Needs::KEEP_RUNNING));
        assert_eq!(core.plan(s(102)).sleep, None);
        assert_eq!(core.plan(s(200)).sleep, None, "still playing");
        // Its needs changed rather than the hold let go: the same.
        core.set_needs(2, Needs::NOTHING, s(300));
        assert_eq!(core.plan(s(301)).sleep, None);
        assert_eq!(core.plan(s(300) + RUNNING_GRACE).sleep, Some(None));
    }

    #[test]
    fn set_to_lock_the_button_locks_and_the_system_sleeps_later() {
        let mut core = Core::new(s(0), Policy { button: ButtonPress::Lock, ..policy() }, true);
        assert_eq!(core.button(s(10)), Button::Locked);
        let plan = core.plan(s(10));
        assert_eq!((plan.light, plan.sleep, plan.next), (Light::Off, None, Some(s(130))));
        // Touches neither unlock nor put the sleep off.
        core.activity(s(50));
        assert_eq!(core.awake(), Awake::Locked);
        assert_eq!(core.plan(s(129)).sleep, None);
        assert_eq!(core.plan(s(130)).sleep, Some(None));
    }

    #[test]
    fn locked_the_system_sleeps_later_only_if_nothing_holds_it_awake() {
        let mut core = Core::new(s(0), Policy { button: ButtonPress::Lock, ..policy() }, true);
        core.add_hold(1, hold("ssh", Needs::AWAKE));
        core.button(s(10));
        assert_eq!(core.plan(s(1000)).sleep, None);
        core.release(1, s(1000));
        assert_eq!(core.plan(s(1000)).sleep, Some(None));
    }

    #[test]
    fn a_press_while_locked_unlocks_and_calls_off_the_sleep() {
        let mut core = Core::new(s(0), policy(), true);
        core.add_hold(1, hold("music", Needs::KEEP_RUNNING));
        core.button(s(5));
        assert_eq!(core.button(s(6)), Button::Unlocked);
        assert_eq!(core.awake(), Awake::Full);
        let plan = core.plan(s(6));
        assert_eq!((plan.light, plan.sleep), (Light::On, None));
        // The music ending now doesn't sleep it: nobody's asking any more.
        core.release(1, s(7));
        assert_eq!(core.plan(s(7)).sleep, None);
        // Idle as long as ever, it steps down as ever, from the unlocking.
        assert_eq!(core.plan(s(125)).sleep, None);
        assert_eq!(core.plan(s(126)).sleep, Some(None));
    }

    #[test]
    fn locking_on_its_own_does_not_ask_for_a_sleep() {
        let mut core = Core::new(s(0), policy(), true);
        core.add_hold(1, hold("ssh", Needs::AWAKE));
        assert!(core.lock(s(10)));
        assert!(!core.lock(s(11)), "locked already");
        assert_eq!(core.plan(s(5000)).sleep, None);
        assert!(core.wake_fully(s(5000)));
        assert!(!core.wake_fully(s(5001)), "in use already");
        assert_eq!(core.awake(), Awake::Full);
    }

    #[test]
    fn the_idle_lock_needs_a_sleep_time() {
        let mut core = Core::new(s(0), Policy { sleep_after: None, ..policy() }, true);
        let plan = core.plan(s(100_000));
        assert_eq!((plan.light, plan.sleep, plan.next), (Light::Dim, None, None));
        assert_eq!(core.awake(), Awake::Full);
    }

    #[test]
    fn keep_running_is_refused_a_sleep_asked_for_but_not_the_button() {
        let mut core = Core::new(s(0), policy(), true);
        core.add_hold(1, hold("disk image", Needs::KEEP_RUNNING));
        assert_eq!(core.may_sleep(), Err("not now: kept running by disk image".into()));
        assert_eq!(core.request_sleep(s(5), None), Err("not now: kept running by disk image".into()));
        assert_eq!(core.awake(), Awake::Full, "a refused sleep doesn't lock either");
        assert_eq!(core.plan(s(1000)).sleep, None);
        // Taken after the sleep was asked for: still wins.
        core.release(1, s(900));
        core.wake_fully(s(1000));
        core.request_sleep(s(1000), None).unwrap();
        core.add_hold(2, hold("disk image", Needs::KEEP_RUNNING));
        assert_eq!(core.plan(s(1000)).sleep, None);
        core.release(2, s(1001));
        assert_eq!(core.plan(s(1001)).sleep, None);
        assert_eq!(core.plan(s(1001) + RUNNING_GRACE).sleep, Some(None));
    }

    #[test]
    fn without_sleep_neither_the_button_nor_idling_locks() {
        let mut core = Core::new(s(0), policy(), false);
        assert_eq!(core.button(s(5)), Button::Ignored);
        let plan = core.plan(s(10_000));
        assert_eq!((plan.light, plan.sleep), (Light::Dim, None));
        assert_eq!(core.awake(), Awake::Full);
        // Asked to lock, it does, and the button unlocks.
        assert!(core.lock(s(10_000)));
        assert_eq!(core.button(s(10_001)), Button::Unlocked);
    }

    #[test]
    fn the_cpu_runs_fast_a_moment_after_someone_was_here() {
        let mut core = Core::new(s(0), policy(), true);
        core.activity(s(10));
        let plan = core.plan(s(10));
        assert!(plan.fast_cpu);
        assert!(plan.next.is_some_and(|n| n <= s(10) + FAST_CPU), "{plan:?}");
        assert!(!core.plan(s(10) + FAST_CPU).fast_cpu);
    }

    #[test]
    fn a_hold_can_keep_the_cpu_fast() {
        let mut core = Core::new(s(0), policy(), true);
        assert!(!core.plan(s(10)).fast_cpu);
        core.add_hold(1, hold("bluetooth audio", Needs::AWAKE | Needs::FAST_CPU));
        assert!(core.plan(s(10)).fast_cpu, "long after any activity");
        core.set_needs(1, Needs::AWAKE, s(10));
        assert!(!core.plan(s(10)).fast_cpu);
    }

    #[test]
    fn low_latency_follows_holds() {
        let mut core = Core::new(s(0), policy(), true);
        assert!(!core.plan(s(1)).low_latency);
        core.add_hold(1, hold("shell", Needs::AWAKE | Needs::LOW_LATENCY));
        assert!(core.plan(s(1)).low_latency);
        core.set_needs(1, Needs::AWAKE, s(10));
        assert!(!core.plan(s(1)).low_latency);
    }

    #[test]
    fn alarm_shares_wakeups_within_slack() {
        let mut core = Core::new(s(0), policy(), true);
        core.add_timer(1, timer(1000, 500, true));
        core.add_timer(2, timer(1300, 100, true));
        core.add_timer(3, timer(2000, 0, true));
        core.add_timer(4, timer(500, 0, false));
        // The least patient is t1300 (by 1400); t1000 can wait until then.
        assert_eq!(core.alarm(), Some(s(1400)));
        assert_eq!(core.plan(s(200)).sleep, Some(Some(s(1400))));
        core.slept(s(1400), true);
        let due: Vec<String> = core.due(s(1400)).into_iter().map(|(_, t)| t.name).collect();
        assert_eq!(due, ["t500", "t1000", "t1300"]);
        assert_eq!(core.alarm(), Some(s(2000)));
    }

    #[test]
    fn awake_timers_fire_on_time() {
        let mut core = Core::new(s(0), policy(), true);
        core.add_timer(1, timer(30, 600, true));
        assert_eq!(core.plan(FAST_CPU).next, Some(s(30)));
        assert!(core.due(s(29)).is_empty());
        assert_eq!(core.due(s(30)).len(), 1);
    }

    #[test]
    fn lazy_timers_never_set_the_alarm() {
        let mut core = Core::new(s(0), policy(), true);
        core.add_timer(1, timer(130, 0, false));
        assert_eq!(core.plan(s(120)).sleep, Some(None));
    }

    #[test]
    fn no_idle_sleep_right_before_a_wakeup() {
        let mut core = Core::new(s(0), policy(), true);
        core.add_timer(1, timer(123, 0, true));
        let plan = core.plan(s(120));
        assert_eq!((plan.sleep, plan.next), (None, Some(s(123))));
        // Asked to, it sleeps and lets the alarm wake it.
        core.request_sleep(s(120), None).unwrap();
        assert_eq!(core.plan(s(120)).sleep, Some(Some(s(123))));
    }

    #[test]
    fn dark_wake_sleeps_again_once_released() {
        let mut core = Core::new(s(0), policy(), true);
        core.add_timer(1, timer(1000, 0, true));
        assert_eq!(core.slept(s(1000), true), Awake::Dark);
        assert_eq!(core.due(s(1000)).len(), 1);
        core.add_hold(9, HoldEntry { wake: true, ..hold("timer t1000", Needs::AWAKE) });
        let plan = core.plan(s(1003));
        assert_eq!((plan.light, plan.sleep), (Light::Off, None));
        core.release(9, s(1003));
        // Activity doesn't count while the screen says asleep, nor does the cable.
        core.activity(s(1003));
        core.set_usb_power(s(1003), true);
        core.set_usb_power(s(1003), false);
        assert_eq!(core.plan(s(1003)).sleep, Some(None));
        // Within the grace period, it waits.
        core.slept(s(5000), true);
        let plan = core.plan(s(5000));
        assert_eq!((plan.sleep, plan.next), (None, Some(s(5000) + DARK_GRACE)));
    }

    #[test]
    fn a_quiet_wake_is_held_up_only_by_its_timers_wakes_and_what_keeps_the_system_running() {
        let mut core = Core::new(s(0), policy(), true);
        // An SSH session from before the sleep, say, whose link went with it.
        core.add_hold(1, hold("ssh", Needs::AWAKE | Needs::SCREEN | Needs::LIGHT));
        core.add_timer(2, timer(1000, 0, true));
        assert_eq!(core.slept(s(1000), true), Awake::Dark);
        core.due(s(1000));
        assert_eq!(core.plan(s(1000) + DARK_GRACE).sleep, Some(None), "an ordinary hold doesn't keep it up");
        core.add_hold(3, HoldEntry { wake: true, ..hold("timer t1000", Needs::AWAKE) });
        assert_eq!(core.plan(s(1002)).sleep, None, "the timer's wake does");
        core.release(3, s(1002));
        core.add_hold(4, hold("disk image", Needs::KEEP_RUNNING));
        assert_eq!(core.plan(s(1003)).sleep, None, "so does keeping it running");
        core.release(4, s(1003));
        // Awake fully, the ordinary hold counts again.
        assert_eq!(core.button(s(1004)), Button::Woke);
        assert_eq!(core.plan(s(5000)).sleep, None);
    }

    #[test]
    fn button_wakes_a_dark_wake_and_ignores_its_own_press() {
        let mut core = Core::new(s(0), policy(), true);
        core.slept(s(1000), true);
        assert_eq!(core.button(s(1001)), Button::Woke);
        assert_eq!(core.awake(), Awake::Full);
        assert_eq!(core.plan(s(1002)).light, Light::On);

        core.slept(s(2000), false);
        assert_eq!(core.button(s(2001)), Button::Ignored);
        assert_eq!(core.button(s(2002)), Button::Sleep(Vec::new()));
        assert_eq!(core.button(s(2003)), Button::Unlocked);
        assert_eq!(core.plan(s(2003)).sleep, None);
    }

    #[test]
    fn a_lock_that_slept_wakes_into_use() {
        let mut core = Core::new(s(0), Policy { button: ButtonPress::Lock, ..policy() }, true);
        core.button(s(10));
        assert_eq!(core.plan(s(130)).sleep, Some(None));
        assert_eq!(core.slept(s(5000), false), Awake::Full);
        let plan = core.plan(s(5000));
        assert_eq!((plan.light, plan.sleep), (Light::On, None));
    }

    #[test]
    fn sleep_for_a_while_wakes_fully() {
        let mut core = Core::new(s(0), policy(), true);
        core.add_timer(1, timer(30, 0, true));
        core.request_sleep(s(10), Some(s(60))).unwrap();
        assert_eq!(core.plan(s(10)).sleep, Some(Some(s(30))));
        assert_eq!(core.slept(s(30), true), Awake::Dark);
        core.due(s(30));
        assert_eq!(core.plan(s(31)).sleep, Some(Some(s(70))));
        assert_eq!(core.slept(s(70), true), Awake::Full);
        assert_eq!(core.plan(s(71)).sleep, None);
    }

    #[test]
    fn failed_sleep_is_retried() {
        let mut core = Core::new(s(0), policy(), true);
        core.request_sleep(s(0), None).unwrap();
        core.sleep_failed(s(0));
        let plan = core.plan(FAST_CPU);
        assert_eq!((plan.sleep, plan.again, plan.next), (None, true, Some(RETRY)));
        assert_eq!(core.plan(RETRY).sleep, Some(None));
    }

    #[test]
    fn a_failed_sleep_nobody_wants_any_more_is_not_tried_again() {
        let mut core = Core::new(s(0), policy(), true);
        assert_eq!(core.plan(s(120)).sleep, Some(None));
        core.sleep_failed(s(120));
        assert!(core.plan(s(121)).again);
        // A touch doesn't count: the screen says asleep.
        core.activity(s(121));
        assert!(core.plan(s(121)).again);
        // Someone presses the button before it's tried again: nothing's waiting to sleep, so
        // the services made ready for it can be undone.
        assert_eq!(core.button(s(121)), Button::Unlocked);
        let plan = core.plan(s(122));
        assert_eq!((plan.sleep, plan.again), (None, false));
        assert!(!core.plan(s(200)).again, "nor long after");
        // Idle again, it sleeps as ever.
        assert_eq!(core.plan(s(241)).sleep, Some(None));
        // A hold does the same as someone turning up.
        core.sleep_failed(s(241));
        core.add_hold(1, hold("ssh", Needs::AWAKE));
        let plan = core.plan(s(242));
        assert_eq!((plan.sleep, plan.again), (None, false));
    }

    #[test]
    fn a_timed_sleep_ended_by_the_button_leaves_no_alarm_behind() {
        let mut core = Core::new(s(0), policy(), true);
        core.add_timer(1, timer(30, 0, true));
        core.request_sleep(s(10), Some(s(60))).unwrap();
        assert_eq!(core.plan(s(10)).sleep, Some(Some(s(30))));
        // The timer wakes it quietly, and the button then fully, before the minute's up.
        assert_eq!(core.slept(s(30), true), Awake::Dark);
        core.due(s(30));
        assert_eq!(core.button(s(31)), Button::Woke);
        assert_eq!(core.alarm(), None, "the wake that was asked for has happened");
        // So it sleeps on its own again, once idle.
        assert_eq!(core.plan(s(150)).sleep, None);
        assert_eq!(core.plan(s(151)).sleep, Some(None));
    }

    #[test]
    fn a_build_without_sleep_never_sleeps() {
        let mut core = Core::new(s(0), policy(), false);
        assert!(core.request_sleep(s(0), None).is_err());
        assert_eq!(core.awake(), Awake::Full, "nor locks for a sleep");
        assert_eq!(core.plan(s(10_000)).sleep, None);
    }

    #[test]
    fn holds_expire() {
        let mut core = Core::new(s(0), policy(), true);
        core.add_hold(1, hold("leaky", Needs::AWAKE));
        core.limit(1, Some(s(300)));
        assert_eq!(core.plan(s(200)).next, Some(s(300)));
        assert!(core.expire(s(299)).is_empty());
        assert_eq!(core.expire(s(300)).len(), 1);
        assert_eq!(core.plan(s(300)).sleep, Some(None));
        // A limit can be taken off again.
        core.add_hold(2, hold("long", Needs::AWAKE));
        core.limit(2, Some(s(400)));
        core.limit(2, None);
        assert!(core.expire(s(10_000)).is_empty());
    }

    #[test]
    fn needs_display() {
        assert_eq!(Needs::NOTHING.to_string(), "nothing");
        assert_eq!((Needs::AWAKE | Needs::LOW_LATENCY).to_string(), "awake low-latency");
        assert_eq!((Needs::KEEP_RUNNING | Needs::FAST_CPU).to_string(), "keep-running fast-cpu");
        assert_eq!(Needs::SCREEN.to_string(), "screen");
    }

    /// Every way into and out of each state, at every step of a long run of random events,
    /// keeps to the rules that hold whatever happened before.
    #[test]
    fn random_events_never_break_the_rules() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut random = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let needs = [Needs::AWAKE, Needs::SCREEN, Needs::LIGHT, Needs::KEEP_RUNNING, Needs::FAST_CPU, Needs::NOTHING];
        for button in [ButtonPress::Sleep, ButtonPress::Lock] {
            let mut core = Core::new(s(0), Policy { button, ..policy() }, true);
            let mut now = s(0);
            for i in 0..20_000u64 {
                now += Duration::from_millis(random(90_000));
                match random(12) {
                    0 => core.activity(now),
                    1 => drop(core.button(now)),
                    2 => drop(core.request_sleep(now, None)),
                    3 => {
                        let owner = [None, Some("music"), Some("chess")][random(3) as usize].map(str::to_owned);
                        core.add_hold(random(6), HoldEntry { owner, ..hold("h", needs[random(6) as usize]) });
                    }
                    4 => drop(core.release(random(6), now)),
                    5 => core.set_front([None, Some("music"), Some("chess")][random(3) as usize].map(str::to_owned)),
                    6 => core.set_usb_power(now, random(2) == 0),
                    7 => drop(core.wake_fully(now)),
                    8 => drop(core.lock(now)),
                    _ => {}
                }
                let plan = core.plan(now);
                let running = core.holds().any(|h| h.needs.keep_running);
                let lit = core.holds().any(|h| core.counts(h).light);
                assert!(!(running && plan.sleep.is_some()), "step {i}: slept while kept running");
                if core.awake() != Awake::Full || plan.sleep.is_some() {
                    assert_eq!(plan.light, Light::Off, "step {i}: lit while locked or asleep");
                } else if lit {
                    assert_eq!(plan.light, Light::On, "step {i}: a light hold went unlit");
                }
                assert!(plan.next.is_none_or(|n| n > now) || plan.sleep.is_some() || plan.again, "step {i}: planned for the past: {plan:?} at {now:?}");
                if let Some(alarm) = plan.sleep {
                    let woke = now + alarm.map_or(s(3600), |a| a.saturating_sub(now));
                    let by_alarm = alarm.is_some() && random(2) == 0;
                    let how = core.slept(woke.max(now), by_alarm);
                    assert_ne!(how, Awake::Locked, "step {i}: woke locked");
                    now = woke.max(now);
                    if how == Awake::Dark {
                        core.due(now);
                    }
                }
            }
        }
    }
}

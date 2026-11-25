//! The controller and the async API together, on a fake backend whose
//! clock jumps ahead whenever the controller would wait for time to pass.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::controller::{Backend, Controller, Handle, Msg};
use super::core::Led;
use super::{ButtonPress, Needs, Policy, Step};

type Events = Arc<Mutex<Vec<String>>>;

fn s(secs: u64) -> Duration {
    Duration::from_secs(secs)
}

struct Fake {
    ms: Arc<AtomicU64>,
    events: Events,
    /// Whether time jumps when the controller waits; frozen, it waits for
    /// messages only.
    jumps: Arc<AtomicBool>,
    usb: Arc<AtomicBool>,
    /// The next suspend fails, as when a wakeup event is in progress.
    fails: Arc<AtomicBool>,
}

impl Fake {
    fn log(&self, e: String) {
        self.events.lock().unwrap().push(e);
    }
}

impl Backend for Fake {
    fn now(&self) -> Duration {
        Duration::from_millis(self.ms.load(Ordering::SeqCst))
    }

    fn wait(&mut self, rx: &Receiver<Msg>, until: Option<Duration>) -> Option<Msg> {
        // Give the tasks under test a moment to answer before time jumps.
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(msg) => return Some(msg),
            Err(RecvTimeoutError::Disconnected) => return None,
            Err(RecvTimeoutError::Timeout) => {}
        }
        match until.filter(|_| self.jumps.load(Ordering::SeqCst)) {
            Some(t) => {
                self.ms.fetch_max(t.as_millis() as u64, Ordering::SeqCst);
                None
            }
            None => rx.recv().ok(),
        }
    }

    /// Sleeps until the alarm, or an hour and then "the button".
    fn suspend(&mut self, after: Option<Duration>) -> std::io::Result<bool> {
        self.log(format!("at {}", self.now().as_secs()));
        if self.fails.swap(false, Ordering::SeqCst) {
            self.log("sleep failed".into());
            return Err(std::io::Error::other("a wakeup event is in progress"));
        }
        self.log(format!("sleep {:?}", after.map(|d| d.as_secs())));
        let slept = after.unwrap_or(s(3600));
        self.ms.fetch_add(slept.as_millis() as u64, Ordering::SeqCst);
        Ok(after.is_some())
    }

    fn usb_power(&self) -> bool {
        self.usb.load(Ordering::SeqCst)
    }

    fn set_light(&mut self, level: u32) {
        self.log(format!("light {level}"));
    }

    fn set_fast_cpu(&mut self, _: bool) {}

    fn battery_status(&self) -> String {
        if self.usb.load(Ordering::SeqCst) { "Charging" } else { "Discharging" }.to_owned()
    }

    fn set_led(&mut self, led: Led) {
        self.log(format!("led {led:?}"));
    }

    fn set_locked(&mut self, locked: bool) {
        self.log(format!("locked {locked}"));
    }

    fn light_preference(&self) -> u32 {
        100
    }
}

struct Rig {
    h: Handle,
    ms: Arc<AtomicU64>,
    jumps: Arc<AtomicBool>,
    usb: Arc<AtomicBool>,
    fails: Arc<AtomicBool>,
    events: Events,
    thread: std::thread::JoinHandle<()>,
}

fn rig(policy: Policy) -> Rig {
    let ms = Arc::new(AtomicU64::new(0));
    let events = Events::default();
    let jumps = Arc::new(AtomicBool::new(true));
    let usb = Arc::new(AtomicBool::new(false));
    let fails = Arc::new(AtomicBool::new(false));
    let fake = Fake { ms: ms.clone(), events: events.clone(), jumps: jumps.clone(), usb: usb.clone(), fails: fails.clone() };
    let clock = ms.clone();
    let (controller, h) = Controller::new(fake, Arc::new(move || Duration::from_millis(clock.load(Ordering::SeqCst))), policy, true);
    let thread = std::thread::spawn(move || controller.run());
    Rig { h, ms, jumps, usb, fails, events, thread }
}

impl Rig {
    fn secs(&self) -> u64 {
        self.ms.load(Ordering::SeqCst) / 1000
    }

    fn log(&self, e: String) {
        self.events.lock().unwrap().push(e);
    }

    fn step(&self, name: &'static str) {
        self.h.send(Msg::Step(name.into(), Arc::new(Rec(name, self.events.clone()))));
    }

    /// The events so far that start with any of `prefixes`.
    fn only(&self, prefixes: &[&str]) -> Vec<String> {
        let events = self.events.lock().unwrap();
        events.iter().filter(|e| prefixes.iter().any(|p| e.starts_with(p))).cloned().collect()
    }

    /// Waits (in real time) until `prefixes`' events start with `want`.
    async fn expect(&self, prefixes: &[&str], want: &[&str]) {
        for _ in 0..300 {
            if self.only(prefixes).starts_with(&want.iter().map(|w| w.to_string()).collect::<Vec<_>>()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("wanted {want:?}, got {:?}", self.only(prefixes));
    }

    fn stop(self) {
        self.h.send(Msg::Stop);
        self.thread.join().unwrap();
    }
}

struct Rec(&'static str, Events);

impl Step for Rec {
    fn sleep(&self) {
        self.1.lock().unwrap().push(format!("{} sleep", self.0));
    }

    fn wake(&self) {
        self.1.lock().unwrap().push(format!("{} wake", self.0));
    }
}

fn policy(dim: Option<u64>, sleep: Option<u64>) -> Policy {
    Policy { dim_after: dim.map(s), sleep_after: sleep.map(s), sleep_after_on_usb: None, button: ButtonPress::Sleep }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn waking_timer_holds_a_quiet_wake_without_steps() {
    let rig = rig(policy(None, Some(10)));
    rig.step("screen");
    let wake = rig.h.timer("job").wakes().no_limit().after(s(60)).await;
    assert!(wake.holds());
    rig.log(format!("fired at {}", rig.secs()));
    // While the wake is held, the controller waits for it, however long, as its timer
    // said it should.
    tokio::time::sleep(Duration::from_millis(200)).await;
    rig.log(format!("done at {}", rig.secs()));
    drop(wake);
    // Idle at 10s, sleeping until the timer is due; up quietly at 60s and
    // asleep again once released. The steps only run around the whole.
    rig.expect(
        &["sleep", "fired", "done", "screen"],
        &["screen sleep", "sleep Some(50)", "fired at 60", "done at 60", "sleep None", "screen wake"],
    )
    .await;
    rig.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lazy_timer_waits_for_a_wake() {
    let rig = rig(policy(None, Some(10)));
    let wake = rig.h.timer("clock").after(s(60)).await;
    assert!(!wake.holds());
    rig.log(format!("fired at {}", rig.secs()));
    rig.expect(&["sleep", "fired"], &["sleep None", "fired at 3610"]).await;
    rig.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unplugging_usb_power_does_not_sleep_at_once() {
    let rig = rig(policy(None, Some(10)));
    rig.usb.store(true, Ordering::SeqCst);
    rig.h.send(Msg::Supply);
    tokio::time::sleep(Duration::from_millis(100)).await;
    // An hour on the cable, then unplugged.
    let unplugged = (rig.ms.fetch_add(3_600_000, Ordering::SeqCst) + 3_600_000) / 1000;
    rig.usb.store(false, Ordering::SeqCst);
    rig.h.send(Msg::Supply);
    let at = format!("at {}", unplugged + 10);
    rig.expect(&["at", "sleep"], &[&at, "sleep None"]).await;
    rig.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_power_light_follows_the_supply_and_is_set_again_after_a_wake() {
    let rig = rig(policy(None, None));
    rig.jumps.store(false, Ordering::SeqCst);
    rig.expect(&["led"], &["led Off"]).await;
    rig.usb.store(true, Ordering::SeqCst);
    rig.h.send(Msg::Supply);
    rig.expect(&["led"], &["led Off", "led Charging"]).await;
    rig.usb.store(false, Ordering::SeqCst);
    rig.h.send(Msg::Supply);
    rig.expect(&["led"], &["led Off", "led Charging", "led Off"]).await;
    // A sleep may have reset it, so it's set again though nothing changed.
    rig.h.send(Msg::Sleep(Some(s(60)), None));
    rig.expect(&["led"], &["led Off", "led Charging", "led Off", "led Off"]).await;
    rig.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hold_keeps_it_awake_until_dropped() {
    let rig = rig(policy(None, Some(10)));
    let hold = rig.h.hold("ssh").awake();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(rig.only(&["sleep"]), Vec::<String>::new());
    drop(hold);
    rig.expect(&["sleep"], &["sleep None"]).await;
    rig.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn held_awake_idle_locks_the_screen_and_sleeps_once_let_go() {
    let rig = rig(policy(None, Some(10)));
    rig.step("screen");
    let hold = rig.h.hold("ssh").awake();
    rig.expect(&["locked", "light"], &["light 100", "locked true", "light 0"]).await;
    assert_eq!(rig.secs(), 10);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(rig.only(&["sleep", "screen"]), Vec::<String>::new());
    drop(hold);
    // Asleep from the lock, and woken by the button an hour later: the screen hears it's
    // unlocked before the wake steps undo the sleep's, so the panel changes once.
    rig.expect(&["locked", "screen", "sleep"], &["locked true", "screen sleep", "sleep None", "locked false", "screen wake"]).await;
    rig.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_button_sleeping_at_once_never_shows_the_lock_screen() {
    let rig = rig(policy(None, None));
    rig.step("screen");
    rig.expect(&["light"], &["light 100"]).await;
    rig.h.send(Msg::Button);
    rig.expect(&["locked", "screen", "sleep"], &["screen sleep", "sleep None", "screen wake"]).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(rig.only(&["locked"]), Vec::<String>::new());
    rig.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_button_with_something_kept_running_locks_and_sleeps_once_it_stops() {
    let rig = rig(policy(None, None));
    rig.step("screen");
    let music = rig.h.hold_for("music", "music: playing").keep_running();
    rig.h.send(Msg::Front(Some("launcher".into())));
    rig.expect(&["light"], &["light 100"]).await;
    rig.h.send(Msg::Button);
    rig.expect(&["locked", "light"], &["light 100", "locked true", "light 0"]).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(rig.only(&["sleep", "screen"]), Vec::<String>::new());
    drop(music);
    rig.expect(&["locked", "screen", "sleep"], &["locked true", "screen sleep", "sleep None", "locked false", "screen wake"]).await;
    rig.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_track_ending_and_the_next_starting_behind_the_lock_is_no_sleep() {
    let rig = rig(policy(None, None));
    rig.step("screen");
    rig.jumps.store(false, Ordering::SeqCst);
    let music = rig.h.hold_for("music", "music").keep_running();
    rig.expect(&["light"], &["light 100"]).await;
    rig.h.send(Msg::Button);
    rig.expect(&["locked"], &["locked true"]).await;
    // Let go of and taken again, a second apart.
    drop(music);
    tokio::time::sleep(Duration::from_millis(200)).await;
    rig.ms.fetch_add(1_000, Ordering::SeqCst);
    let music = rig.h.hold_for("music", "music").keep_running();
    rig.h.send(Msg::Supply);
    tokio::time::sleep(Duration::from_millis(300)).await;
    rig.ms.fetch_add(60_000, Ordering::SeqCst);
    rig.h.send(Msg::Supply);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(rig.only(&["screen", "sleep"]), Vec::<String>::new(), "nothing got ready for a sleep");
    // The music ends for good: asleep a moment later.
    drop(music);
    tokio::time::sleep(Duration::from_millis(200)).await;
    rig.ms.fetch_add(super::core::RUNNING_GRACE.as_millis() as u64, Ordering::SeqCst);
    rig.h.send(Msg::Supply);
    rig.expect(&["screen", "sleep"], &["screen sleep", "sleep None"]).await;
    rig.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_to_lock_the_button_locks_and_a_second_press_unlocks() {
    let rig = rig(Policy { button: ButtonPress::Lock, ..policy(None, None) });
    rig.step("screen");
    rig.jumps.store(false, Ordering::SeqCst);
    rig.expect(&["light"], &["light 100"]).await;
    rig.h.send(Msg::Button);
    rig.expect(&["locked", "light"], &["light 100", "locked true", "light 0"]).await;
    assert_eq!(rig.h.report().state, "locked");
    // A touch doesn't bring it back.
    rig.h.send(Msg::Activity);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(rig.only(&["locked"]), ["locked true"]);
    rig.h.send(Msg::Button);
    rig.expect(&["locked", "light"], &["light 100", "locked true", "light 0", "locked false", "light 100"]).await;
    assert_eq!(rig.only(&["screen", "sleep"]), Vec::<String>::new(), "no sleep steps for a lock");
    rig.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_apps_hold_counts_only_while_it_is_in_front() {
    let rig = rig(policy(None, Some(10)));
    let _game = rig.h.hold_for("chess", "chess: game").awake().light();
    rig.h.send(Msg::Front(Some("chess".into())));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(rig.only(&["sleep", "locked"]), Vec::<String>::new());
    rig.h.send(Msg::Front(Some("launcher".into())));
    rig.expect(&["sleep"], &["sleep None"]).await;
    rig.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn requested_sleep_runs_steps_in_order_and_wakes_in_reverse() {
    let rig = rig(policy(None, None));
    rig.step("screen");
    rig.step("usb");
    let _ssh = rig.h.hold("ssh").awake();
    // Up and lit first: everything said is heard before anything's decided.
    rig.expect(&["light"], &["light 100"]).await;
    rig.h.send(Msg::Button);
    rig.expect(
        &["screen", "usb", "sleep", "light"],
        &["light 100", "light 0", "screen sleep", "usb sleep", "sleep None", "usb wake", "screen wake", "light 100"],
    )
    .await;
    rig.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn light_dims_when_idle_and_comes_back() {
    let rig = rig(policy(Some(30), None));
    rig.expect(&["light"], &["light 100", "light 25"]).await;
    assert_eq!(rig.secs(), 30);
    rig.h.send(Msg::Activity);
    rig.expect(&["light"], &["light 100", "light 25", "light 100"]).await;
    rig.h.send(Msg::Light(40));
    rig.expect(&["light"], &["light 100", "light 25", "light 100", "light 40"]).await;
    rig.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interval_skips_what_it_slept_through() {
    let rig = rig(policy(None, None));
    let mut every = rig.h.timer("tick").every(s(60));
    let mut ticks = Vec::new();
    for i in 0..3 {
        let _wake = every.tick().await;
        ticks.push(rig.secs());
        if i == 0 {
            rig.h.send(Msg::Sleep(None, None));
        }
    }
    // Asleep from 60s to 3660s: one tick on waking, then back in step.
    assert_eq!(ticks, [60, 3660, 3720]);
    rig.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropped_timer_is_cancelled() {
    let rig = rig(policy(None, Some(10)));
    drop(rig.h.timer("job").wakes().after(s(60)));
    // Without the timer, nothing sets the alarm.
    rig.expect(&["sleep"], &["sleep None"]).await;
    rig.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn report_lists_holds_and_timers() {
    let rig = rig(policy(None, None));
    rig.jumps.store(false, Ordering::SeqCst);
    let _hold = rig.h.hold("ssh").awake().low_latency();
    let _sleep = rig.h.timer("renew").wakes().after(s(600));
    for _ in 0..100 {
        if rig.h.report().timers.len() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let report = rig.h.report();
    assert_eq!(report.holds[0].0, "ssh");
    assert_eq!(report.holds[0].1, Needs::AWAKE | Needs::LOW_LATENCY);
    assert_eq!((report.timers[0].0.as_str(), report.timers[0].2), ("renew", true));
    assert_eq!(report.summary(), "awake; held by ssh");
    assert!(rig.h.shared.low_latency.load(Ordering::Relaxed));
    rig.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wake_lets_go_by_itself_after_a_minute() {
    let rig = rig(policy(None, Some(10)));
    let wake = rig.h.timer("job").wakes().after(s(100)).await;
    assert!(wake.holds());
    // Its owner's stuck, and never lets go: up quietly at 100 s, and asleep again a
    // minute later all the same.
    rig.expect(&["at", "sleep"], &["at 10", "sleep Some(90)", "at 160", "sleep None"]).await;
    drop(wake);
    rig.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wake_lasts_as_long_as_its_timer_says() {
    let rig = rig(policy(None, Some(10)));
    let wake = rig.h.timer("job").wakes().at_most(s(600)).after(s(100)).await;
    rig.expect(&["at", "sleep"], &["at 10", "sleep Some(90)", "at 700", "sleep None"]).await;
    drop(wake);
    rig.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wakes_hold_can_be_given_another_limit_or_none() {
    let rig = rig(policy(None, Some(10)));
    rig.jumps.store(false, Ordering::SeqCst);
    let due = rig.h.timer("job").wakes().after(s(1));
    rig.ms.store(2_000, Ordering::SeqCst);
    rig.h.send(Msg::Supply);
    let hold = due.await.into_hold().unwrap().no_limit();
    // Time goes by, far past the minute, and it's still up.
    rig.ms.fetch_add(3_600_000, Ordering::SeqCst);
    rig.h.send(Msg::Supply);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(rig.h.report().holds.iter().any(|(name, ..)| name == "timer job"), "{:?}", rig.h.report().holds);
    drop(hold);
    rig.stop();
}

/// Takes a hold while the steps run, as anything might in that second or two.
struct Late(Handle, Needs, Mutex<Option<crate::power::Hold>>);

impl Step for Late {
    fn sleep(&self) {
        let mut hold = self.0.hold("late");
        hold.set(self.1);
        *self.2.lock().unwrap() = Some(hold);
    }

    fn wake(&self) {}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hold_taken_while_getting_ready_to_sleep_is_not_slept_through() {
    let rig = rig(policy(None, Some(10)));
    rig.step("screen");
    rig.h.send(Msg::Step("late".into(), Arc::new(Late(rig.h.clone(), Needs::AWAKE, Mutex::new(None)))));
    // Idle at 10 s: the steps run, one of them takes a hold, and the screen's step is undone
    // with no sleep in between.
    rig.expect(&["screen", "sleep"], &["screen sleep", "screen wake"]).await;
    assert_eq!(rig.only(&["sleep"]), Vec::<String>::new());
    rig.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keeping_running_taken_while_getting_ready_stops_even_the_button_and_locks() {
    let rig = rig(policy(None, None));
    rig.step("screen");
    rig.h.send(Msg::Step("late".into(), Arc::new(Late(rig.h.clone(), Needs::KEEP_RUNNING, Mutex::new(None)))));
    rig.h.send(Msg::Button);
    // The steps went down, and come back up to the lock screen.
    rig.expect(&["screen", "locked"], &["screen sleep", "locked true", "screen wake"]).await;
    assert_eq!(rig.only(&["sleep"]), Vec::<String>::new());
    // And says so to whoever asks.
    assert_eq!(rig.h.may_sleep().await, Err("not now: kept running by late".to_owned()));
    rig.stop();
}

/// Sets a waking timer while the steps run.
struct Sets(Handle, Mutex<Option<crate::power::Sleep>>);

impl Step for Sets {
    fn sleep(&self) {
        let mut set = self.1.lock().unwrap();
        if set.is_none() {
            *set = Some(self.0.timer("late").wakes().after(s(100)));
        }
    }

    fn wake(&self) {}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_timer_set_while_getting_ready_to_sleep_sets_the_alarm() {
    let rig = rig(policy(None, Some(10)));
    rig.h.send(Msg::Step("sets".into(), Arc::new(Sets(rig.h.clone(), Mutex::new(None)))));
    rig.expect(&["at", "sleep"], &["at 10", "sleep Some(100)"]).await;
    rig.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_sleep_that_nobody_wants_any_more_brings_everything_back() {
    let rig = rig(policy(None, Some(10)));
    rig.jumps.store(false, Ordering::SeqCst);
    rig.step("screen");
    rig.fails.store(true, Ordering::SeqCst);
    // Idle long enough: it gets ready, and the suspend fails.
    rig.ms.store(10_000, Ordering::SeqCst);
    rig.h.send(Msg::Supply);
    rig.expect(&["screen", "sleep"], &["screen sleep", "sleep failed"]).await;
    // A touch doesn't count, as the screen says asleep; the button does, before it's tried
    // again.
    rig.ms.fetch_add(1_000, Ordering::SeqCst);
    rig.h.send(Msg::Activity);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(rig.only(&["screen", "sleep"]), ["screen sleep", "sleep failed"]);
    rig.h.send(Msg::Button);
    rig.expect(&["screen", "sleep"], &["screen sleep", "sleep failed", "screen wake"]).await;
    rig.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_sleep_still_wanted_is_tried_again_without_waking_anything() {
    let rig = rig(policy(None, None));
    rig.step("screen");
    rig.fails.store(true, Ordering::SeqCst);
    rig.h.send(Msg::Button);
    rig.expect(&["screen", "sleep"], &["screen sleep", "sleep failed", "sleep None", "screen wake"]).await;
    rig.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waking_interval_always_has_its_next_tick_set() {
    let rig = rig(policy(None, Some(10)));
    let mut every = rig.h.timer("tick").wakes().every(s(600));
    for _ in 0..3 {
        // Let go of at once, as most would: the next is set already.
        drop(every.tick().await);
    }
    // Each sleep had the next tick's alarm, and never none.
    let sleeps = rig.only(&["sleep"]);
    assert!(sleeps.len() >= 3, "{sleeps:?}");
    assert!(sleeps.iter().all(|s| s != "sleep None"), "{sleeps:?}");
    rig.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn asking_to_sleep_says_whether_it_will() {
    let rig = rig(policy(None, None));
    rig.jumps.store(false, Ordering::SeqCst);
    assert_eq!(rig.h.may_sleep().await, Ok(()));
    let hold = rig.h.hold("flash").keep_running();
    assert_eq!(rig.h.may_sleep().await, Err("not now: kept running by flash".to_owned()));
    assert_eq!(rig.h.sleep(None).await, Err("not now: kept running by flash".to_owned()));
    drop(hold);
    assert_eq!(rig.h.sleep(Some(s(60))).await, Ok(()));
    // The hold let go of just now may be taken again: the sleep waits a moment for that.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(rig.only(&["sleep"]), Vec::<String>::new());
    rig.ms.fetch_add(super::core::RUNNING_GRACE.as_millis() as u64, Ordering::SeqCst);
    rig.h.send(Msg::Supply);
    // The minute counts from asking.
    rig.expect(&["sleep"], &["sleep Some(57)"]).await;
    rig.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_report_is_as_of_now_not_of_the_last_decision() {
    let rig = rig(policy(None, None));
    rig.jumps.store(false, Ordering::SeqCst);
    let _hold = rig.h.hold("ssh").awake();
    let _sleep = rig.h.timer("renew").after(s(600));
    for _ in 0..100 {
        if rig.h.report().timers.len() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Five minutes on, with nothing for the controller to decide meanwhile.
    rig.ms.fetch_add(300_000, Ordering::SeqCst);
    let report = rig.h.report();
    assert_eq!((report.idle, report.holds[0].2, report.timers[0].1), (s(300), s(300), s(300)));
    rig.stop();
}

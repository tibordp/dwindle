//! The controller and the async API together, on a fake backend whose
//! clock jumps ahead whenever the controller would wait for time to pass.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::controller::{Backend, Controller, Handle, Msg};
use super::core::Led;
use super::{Needs, Policy, Step};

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

    fn light_preference(&self) -> u32 {
        100
    }
}

struct Rig {
    h: Handle,
    ms: Arc<AtomicU64>,
    jumps: Arc<AtomicBool>,
    usb: Arc<AtomicBool>,
    events: Events,
    thread: std::thread::JoinHandle<()>,
}

fn rig(policy: Policy) -> Rig {
    let ms = Arc::new(AtomicU64::new(0));
    let events = Events::default();
    let jumps = Arc::new(AtomicBool::new(true));
    let usb = Arc::new(AtomicBool::new(false));
    let fake = Fake { ms: ms.clone(), events: events.clone(), jumps: jumps.clone(), usb: usb.clone() };
    let clock = ms.clone();
    let (controller, h) = Controller::new(fake, Arc::new(move || Duration::from_millis(clock.load(Ordering::SeqCst))), policy, true, true);
    let thread = std::thread::spawn(move || controller.run());
    Rig { h, ms, jumps, usb, events, thread }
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
    Policy { dim_after: dim.map(s), sleep_after: sleep.map(s), sleep_after_on_usb: None }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn waking_timer_holds_a_quiet_wake_without_steps() {
    let rig = rig(policy(None, Some(10)));
    rig.step("screen");
    let wake = rig.h.timer("job").wakes().after(s(60)).await;
    assert!(wake.holds());
    rig.log(format!("fired at {}", rig.secs()));
    // While the wake is held, the controller waits for it, however long.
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
    rig.h.send(Msg::Sleep(Some(s(60))));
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
async fn requested_sleep_runs_steps_in_order_and_wakes_in_reverse() {
    let rig = rig(policy(None, None));
    rig.step("screen");
    rig.step("usb");
    let _ssh = rig.h.hold("ssh").awake();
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
            rig.h.send(Msg::Sleep(None));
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
        if rig.h.shared.report.lock().unwrap().timers.len() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let report = rig.h.shared.report.lock().unwrap().clone();
    assert_eq!(report.holds[0].0, "ssh");
    assert_eq!(report.holds[0].1, Needs::AWAKE | Needs::LOW_LATENCY);
    assert_eq!((report.timers[0].0.as_str(), report.timers[0].2), ("renew", true));
    assert_eq!(report.summary(), "awake; held by ssh");
    assert!(rig.h.shared.low_latency.load(Ordering::Relaxed));
    rig.stop();
}

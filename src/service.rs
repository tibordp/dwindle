//! The services: the background work, declared in one table so that their
//! order, their handling of failure and their steps around a sleep or a
//! shutdown are all in one place.
//!
//! A service is a future on the runtime or a function on a thread of its own.
//! Returning an error counts as failing, and it runs again after a while;
//! returning `Ok` means it's finished. One that only needs to run while something
//! holds is [`Service::keyed`]: it's stopped and run again as that changes, instead
//! of each service watching for it. The system comes down through [`shutdown`],
//! except for the ways out that can't trust anything (a panic, the dead-man timer).

use std::fmt;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Duration;

use tokio::runtime::Handle;
use tokio::sync::{oneshot, watch};

use crate::sys::{self, clock, control, process};
use crate::{changes, log, power};

/// How long a failed service waits before running again, at first and at most.
/// It doubles each time, and starts over after a service has run for [`RETRY_AT_MOST`].
const RETRY_FIRST: Duration = Duration::from_secs(1);
const RETRY_AT_MOST: Duration = Duration::from_secs(60);
/// How long each service gets to get ready for the system going down.
const STOP_LIMIT: Duration = Duration::from_secs(5);

type Boxed = Pin<Box<dyn Future<Output = io::Result<()>> + Send>>;

enum Run {
    Future(Box<dyn Fn(Arc<Status>) -> Boxed + Send + Sync>),
    Thread(Arc<dyn Fn() -> io::Result<()> + Send + Sync>),
}

/// How the system is going down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    Reboot,
    PowerOff,
    /// Off, unarmed, as the kernel says the battery's at its last: the next boot is recovery,
    /// so that a battery that only seems empty can't keep main from ever coming up.
    BatteryEmpty,
    /// Into the kernel already loaded, which boots as a reboot would.
    #[cfg(feature = "kexec")]
    Kexec,
}

impl Exit {
    /// The message for whoever is looking at the screen.
    pub fn message(self) -> &'static str {
        match self {
            Exit::PowerOff if crate::board::get().power.off_waits_for_unplugging && crate::power::usb_power().unwrap_or(false) => {
                "Unplug the USB cable to finish powering off"
            }
            Exit::PowerOff => "Powered off",
            // Shown as a picture, not in words.
            Exit::BatteryEmpty => "",
            Exit::Reboot if sys::armed() => "Restarting",
            Exit::Reboot => "Restarting into recovery",
            #[cfg(feature = "kexec")]
            Exit::Kexec => "Starting another kernel",
        }
    }
}

/// One line of the table.
pub struct Service {
    name: &'static str,
    run: Run,
    after: Vec<&'static str>,
    /// Those after it wait for it to finish, not just to start.
    once: bool,
    retries: bool,
    retry_first: Duration,
    on_sleep: Option<Arc<dyn power::Step>>,
    on_stop: Option<fn(Exit)>,
}

impl Service {
    fn new(name: &'static str, run: Run) -> Service {
        Service { name, run, after: Vec::new(), once: false, retries: true, retry_first: RETRY_FIRST, on_sleep: None, on_stop: None }
    }

    /// A future on the runtime, which can be stopped.
    pub fn task<F, Fut>(name: &'static str, f: F) -> Service
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = io::Result<()>> + Send + 'static,
    {
        Service::new(name, Run::Future(Box::new(move |_| Box::pin(f()))))
    }

    /// A future on the runtime that runs while `key` says something, and with
    /// that something: when it changes, the future is dropped and started again.
    /// `key` is looked at whenever there's a [`changes`] notice, so the state it
    /// reads has to come with one.
    pub fn keyed<K, Key, F, Fut>(name: &'static str, key: Key, f: F) -> Service
    where
        K: PartialEq + Clone + Send + Sync + 'static,
        Key: Fn() -> Option<K> + Send + Sync + 'static,
        F: Fn(K) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = io::Result<()>> + Send + 'static,
    {
        let shared = Arc::new((key, f));
        Service::new(
            name,
            Run::Future(Box::new(move |status| {
                let shared = shared.clone();
                Box::pin(async move {
                    let (key, f) = &*shared;
                    let mut changes = changes::subscribe();
                    loop {
                        let now = key();
                        let Some(k) = now.clone() else {
                            status.set(State::Idle);
                            changed(&mut changes, key, &now).await;
                            continue;
                        };
                        status.set(State::Running);
                        tokio::select! {
                            result = f(k) => {
                                result?;
                                status.set(State::Idle);
                                changed(&mut changes, key, &now).await;
                            }
                            () = changed(&mut changes, key, &now) => {}
                        }
                    }
                })
            })),
        )
    }

    /// A function on a thread of its own, for blocking work. It can't be stopped.
    pub fn thread(name: &'static str, f: impl Fn() -> io::Result<()> + Send + Sync + 'static) -> Service {
        Service::new(name, Run::Thread(Arc::new(f)))
    }

    /// A function on a thread of its own, run to the end: those [`after`](Self::after)
    /// it wait for that, whether or not it worked.
    pub fn once(name: &'static str, f: impl Fn() -> io::Result<()> + Send + Sync + 'static) -> Service {
        Service { once: true, retries: false, ..Service::new(name, Run::Thread(Arc::new(f))) }
    }

    /// Starts this once `name` has started, or finished if it runs [`once`](Self::once).
    pub fn after(mut self, name: &'static str) -> Service {
        self.after.push(name);
        self
    }

    /// If it fails, that's that.
    pub fn no_retry(mut self) -> Service {
        self.retries = false;
        self
    }

    /// Its step before the system sleeps and after it wakes. The later in the
    /// table, the earlier it sleeps and the later it wakes.
    pub fn on_sleep(mut self, step: impl power::Step) -> Service {
        self.on_sleep = Some(Arc::new(step));
        self
    }

    /// Its hook before the system goes down. The later in the table, the
    /// earlier.
    pub fn on_stop(mut self, f: fn(Exit)) -> Service {
        self.on_stop = Some(f);
        self
    }

    #[cfg(test)]
    fn retrying_from(mut self, first: Duration) -> Service {
        self.retry_first = first;
        self
    }
}

/// Returns once `key` no longer says `from`.
async fn changed<K: PartialEq>(notices: &mut tokio::sync::broadcast::Receiver<changes::Change>, key: &impl Fn() -> Option<K>, from: &Option<K>) {
    use tokio::sync::broadcast::error::RecvError;
    loop {
        match notices.recv().await {
            Ok(_) | Err(RecvError::Lagged(_)) => {}
            Err(RecvError::Closed) => std::future::pending().await,
        }
        if key() != *from {
            return;
        }
    }
}

/// A service's state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// For those it comes after.
    Waiting,
    Running,
    /// Keyed, and there's nothing for it to do right now.
    Idle,
    Finished,
    /// Failed, and running again in this long, if at all.
    Failed(Option<Duration>),
    Stopped,
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            State::Waiting => f.write_str("waiting"),
            State::Running => f.write_str("running"),
            State::Idle => f.write_str("idle"),
            State::Finished => f.write_str("finished"),
            State::Failed(Some(again)) => write!(f, "failed, again in {}s", again.as_secs()),
            State::Failed(None) => f.write_str("failed"),
            State::Stopped => f.write_str("stopped"),
        }
    }
}

/// A service as the shell shows it.
#[derive(Clone, Debug)]
pub struct Report {
    pub name: &'static str,
    pub state: State,
    /// When it got there, in time since boot.
    pub since: Duration,
    pub failures: u32,
    pub last_error: Option<String>,
}

impl Report {
    /// How long it's been in that state.
    pub fn lasted(&self) -> Duration {
        clock::since_boot().saturating_sub(self.since)
    }
}

#[derive(Debug)]
struct Status(Mutex<Report>);

impl Status {
    fn set(&self, state: State) {
        let mut report = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if report.state != state {
            report.state = state;
            report.since = clock::since_boot();
        }
    }

    fn failed(&self, error: String) {
        let mut report = self.0.lock().unwrap_or_else(|e| e.into_inner());
        report.failures += 1;
        report.last_error = Some(error);
    }
}

struct Entry {
    service: Service,
    status: Arc<Status>,
    /// Whether those after it can go.
    settled: watch::Sender<bool>,
    /// Whether it should be running, as `service stop` and `start` have it.
    wanted: watch::Sender<bool>,
}

impl Entry {
    fn stoppable(&self) -> bool {
        matches!(self.service.run, Run::Future(_))
    }

    /// Runs it once, to the end.
    async fn run(&self) -> io::Result<()> {
        match &self.service.run {
            Run::Future(f) => f(self.status.clone()).await,
            Run::Thread(f) => {
                let f = f.clone();
                let (done, result) = oneshot::channel();
                std::thread::Builder::new().name(self.service.name.into()).spawn(move || {
                    let _ = done.send(f());
                })?;
                result.await.map_err(|_| io::Error::other("the thread exited without a result"))?
            }
        }
    }

    async fn supervise(self: Arc<Entry>, table: Arc<Table>) {
        let name = self.service.name;
        for dependency in &self.service.after {
            match table.get(dependency) {
                Some(d) => {
                    let _ = d.settled.subscribe().wait_for(|s| *s).await;
                }
                None => log!("service {name}: there's no {dependency} to come after"),
            }
        }
        let mut wanted = self.wanted.subscribe();
        let mut retry = self.service.retry_first;
        loop {
            self.status.set(State::Stopped);
            let _ = wanted.wait_for(|w| *w).await;
            self.status.set(State::Running);
            if !self.service.once {
                self.settled.send_replace(true);
            }
            let started = clock::since_boot();
            let result = tokio::select! {
                result = self.run() => Some(result),
                _ = wanted.wait_for(|w| !*w), if self.stoppable() => None,
            };
            self.settled.send_replace(true);
            let result = match result {
                Some(result) => result,
                None => {
                    log!("service {name}: stopped");
                    continue;
                }
            };
            if let Err(e) = result {
                self.status.failed(e.to_string());
                if !self.service.retries {
                    log!("service {name}: {e}");
                    self.status.set(State::Failed(None));
                } else {
                    if clock::since_boot().saturating_sub(started) >= RETRY_AT_MOST {
                        retry = self.service.retry_first;
                    }
                    log!("service {name}: {e}; again in {}s", retry.as_secs());
                    self.status.set(State::Failed(Some(retry)));
                    tokio::select! {
                        () = tokio::time::sleep(retry) => {}
                        _ = wanted.wait_for(|w| !*w) => {}
                    }
                    retry = (retry * 2).min(RETRY_AT_MOST);
                    continue;
                }
            } else {
                self.status.set(State::Finished);
            }
            // Over, until someone asks for it again.
            let _ = wanted.wait_for(|w| !*w).await;
        }
    }
}

struct Table(Vec<Arc<Entry>>);

impl Table {
    fn get(&self, name: &str) -> Option<&Arc<Entry>> {
        self.0.iter().find(|e| e.service.name == name)
    }

    fn start(services: Vec<Service>, runtime: &Handle) -> Arc<Table> {
        let entries: Vec<Arc<Entry>> = services
            .into_iter()
            .map(|service| {
                let report = Report { name: service.name, state: State::Waiting, since: clock::since_boot(), failures: 0, last_error: None };
                Arc::new(Entry {
                    service,
                    status: Arc::new(Status(Mutex::new(report))),
                    settled: watch::channel(false).0,
                    wanted: watch::channel(true).0,
                })
            })
            .collect();
        let table = Arc::new(Table(entries));
        for entry in table.0.iter().rev() {
            if let Some(step) = &entry.service.on_sleep {
                power::add_shared_step(entry.service.name, step.clone());
            }
        }
        for entry in &table.0 {
            runtime.spawn(entry.clone().supervise(table.clone()));
        }
        table
    }

    fn reports(&self) -> Vec<Report> {
        self.0.iter().map(|e| e.status.0.lock().unwrap_or_else(|p| p.into_inner()).clone()).collect()
    }

    fn set_wanted(&self, name: &str, wanted: bool) -> Result<(), String> {
        let entry = self.get(name).ok_or_else(|| format!("no service {name}"))?;
        if !entry.stoppable() {
            return Err(format!("{name} runs on a thread and can't be stopped"));
        }
        entry.wanted.send_replace(wanted);
        Ok(())
    }

    /// Lets each service get ready for the system going down, last first.
    fn stop_hooks(&self, exit: Exit) {
        for entry in self.0.iter().rev() {
            let Some(f) = entry.service.on_stop else { continue };
            let (done, finished) = mpsc::channel();
            let spawned = std::thread::Builder::new().name(format!("stop {}", entry.service.name)).spawn(move || {
                f(exit);
                let _ = done.send(());
            });
            match spawned {
                Ok(_) => {
                    if finished.recv_timeout(STOP_LIMIT).is_err() {
                        log!("service {}: not ready to go down within {}s; going on without it", entry.service.name, STOP_LIMIT.as_secs());
                    }
                }
                Err(e) => log!("service {}: {e}", entry.service.name),
            }
        }
    }
}

static TABLE: OnceLock<Arc<Table>> = OnceLock::new();

/// Starts the table's services on `runtime`.
pub fn start(services: Vec<Service>, runtime: &Handle) {
    let _ = TABLE.set(Table::start(services, runtime));
}

/// How each service is doing, in the table's order.
pub fn reports() -> Vec<Report> {
    TABLE.get().map(|t| t.reports()).unwrap_or_default()
}

/// Stops a service until it's [`resume`]d.
pub fn stop(name: &str) -> Result<(), String> {
    TABLE.get().ok_or("no services yet")?.set_wanted(name, false)
}

/// Runs a stopped service again.
pub fn resume(name: &str) -> Result<(), String> {
    TABLE.get().ok_or("no services yet")?.set_wanted(name, true)
}

/// The orderly way down: every service gets ready, then the system goes.
/// This blocks, so it can't run on the thread of anything with a hook. Anyone else
/// asking meanwhile just waits for the end.
pub fn shutdown(exit: Exit, why: &str) -> ! {
    static GOING: AtomicBool = AtomicBool::new(false);
    if GOING.swap(true, Ordering::SeqCst) {
        loop {
            std::thread::park();
        }
    }
    if let Some(table) = TABLE.get() {
        table.stop_hooks(exit);
    }
    // Before /var/local and the store are unmounted: the kernel unmounts each chroot's image
    // as its last process goes.
    #[cfg(feature = "chroots")]
    crate::chroots::stop_all();
    process::kill_all();
    match exit {
        Exit::Reboot => control::bail(why),
        Exit::PowerOff | Exit::BatteryEmpty => control::power_off(why),
        #[cfg(feature = "kexec")]
        Exit::Kexec => {
            crate::usb::let_go_for_kexec();
            crate::net::wifi::let_go_for_kexec();
            control::kexec(why)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;
    use crate::changes::Change;

    const MS: Duration = Duration::from_millis(1);

    /// Waits until `f` holds, for at most a couple of seconds.
    async fn until(f: impl Fn() -> bool) {
        for _ in 0..2000 {
            if f() {
                return;
            }
            tokio::time::sleep(MS).await;
        }
        panic!("it never happened");
    }

    fn state(table: &Table, name: &str) -> State {
        table.get(name).unwrap().status.0.lock().unwrap().state.clone()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_failing_service_runs_again_and_says_why() {
        let runs = Arc::new(AtomicU32::new(0));
        let counted = runs.clone();
        let service = Service::task("flaky", move || {
            let n = counted.fetch_add(1, Ordering::SeqCst);
            async move {
                if n < 2 {
                    return Err(io::Error::other("not yet"));
                }
                std::future::pending().await
            }
        });
        let table = Table::start(vec![service.retrying_from(MS)], &Handle::current());
        until(|| runs.load(Ordering::SeqCst) == 3).await;
        until(|| state(&table, "flaky") == State::Running).await;
        let report = &table.reports()[0];
        assert_eq!(report.failures, 2);
        assert_eq!(report.last_error.as_deref(), Some("not yet"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn no_retry_leaves_it_failed() {
        let runs = Arc::new(AtomicU32::new(0));
        let counted = runs.clone();
        let service = Service::thread("once only", move || {
            counted.fetch_add(1, Ordering::SeqCst);
            Err(io::Error::other("no"))
        });
        let table = Table::start(vec![service.no_retry().retrying_from(MS)], &Handle::current());
        until(|| state(&table, "once only") == State::Failed(None)).await;
        tokio::time::sleep(20 * MS).await;
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn finishing_is_not_failing() {
        let table = Table::start(vec![Service::task("short", || async { Ok(()) })], &Handle::current());
        until(|| state(&table, "short") == State::Finished).await;
        assert_eq!(table.reports()[0].failures, 0);
    }

    #[test]
    fn how_long_a_state_has_lasted_is_counted_from_when_it_began() {
        let since = clock::since_boot().saturating_sub(Duration::from_secs(5));
        let report = Report { name: "test", state: State::Running, since, failures: 0, last_error: None };
        assert!((Duration::from_secs(5)..Duration::from_secs(60)).contains(&report.lasted()));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn after_a_once_waits_for_it_to_finish_even_if_it_fails() {
        let gate = Arc::new(Mutex::new(()));
        let held = gate.lock().unwrap();
        let waits = gate.clone();
        let first = Service::once("first", move || {
            drop(waits.lock());
            Err(io::Error::other("didn't work"))
        });
        let second = Service::task("second", || std::future::pending()).after("first");
        let table = Table::start(vec![second, first], &Handle::current());
        tokio::time::sleep(20 * MS).await;
        assert_eq!(state(&table, "second"), State::Waiting);
        drop(held);
        until(|| state(&table, "second") == State::Running).await;
        assert_eq!(state(&table, "first"), State::Failed(None));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn after_a_service_waits_for_it_to_start_only() {
        let first = Service::task("first", || std::future::pending());
        let second = Service::task("second", || std::future::pending()).after("first");
        let table = Table::start(vec![first, second], &Handle::current());
        until(|| state(&table, "second") == State::Running).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_keyed_service_follows_its_key() {
        let key = Arc::new(Mutex::new(None::<u32>));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (read, log) = (key.clone(), seen.clone());
        let service = Service::keyed(
            "keyed",
            move || *read.lock().unwrap(),
            move |k| {
                log.lock().unwrap().push(k);
                std::future::pending()
            },
        );
        let table = Table::start(vec![service], &Handle::current());
        until(|| state(&table, "keyed") == State::Idle).await;
        let set = |value| {
            *key.lock().unwrap() = value;
            changes::notify(Change::Settings);
        };
        set(Some(1));
        until(|| *seen.lock().unwrap() == [1]).await;
        // A notice about anything else changes nothing.
        changes::notify(Change::Light);
        set(Some(2));
        until(|| *seen.lock().unwrap() == [1, 2]).await;
        until(|| state(&table, "keyed") == State::Running).await;
        set(None);
        until(|| state(&table, "keyed") == State::Idle).await;
        assert_eq!(*seen.lock().unwrap(), [1, 2]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_task_stops_and_comes_back() {
        struct Live(Arc<AtomicU32>);
        impl Drop for Live {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let alive = Arc::new(AtomicU32::new(0));
        let counted = alive.clone();
        let service = Service::task("task", move || {
            counted.fetch_add(1, Ordering::SeqCst);
            let live = Live(counted.clone());
            async move {
                let _live = live;
                std::future::pending().await
            }
        });
        let table = Table::start(vec![service], &Handle::current());
        until(|| state(&table, "task") == State::Running).await;
        table.set_wanted("task", false).unwrap();
        until(|| state(&table, "task") == State::Stopped).await;
        until(|| alive.load(Ordering::SeqCst) == 0).await;
        table.set_wanted("task", true).unwrap();
        until(|| alive.load(Ordering::SeqCst) == 1).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_thread_cant_be_stopped_and_neither_can_what_isnt_there() {
        let service = Service::task("task", || std::future::pending());
        let thread = Service::thread("thread", || Ok(()));
        let table = Table::start(vec![service, thread], &Handle::current());
        assert!(table.set_wanted("thread", false).is_err());
        assert!(table.set_wanted("nothing", false).is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn hooks_run_last_first() {
        static ORDER: Mutex<Vec<&str>> = Mutex::new(Vec::new());
        let first = Service::thread("first", || Ok(())).on_stop(|_| ORDER.lock().unwrap().push("first"));
        let last = Service::thread("last", || Ok(())).on_stop(|_| ORDER.lock().unwrap().push("last"));
        let table = Table::start(vec![first, last], &Handle::current());
        table.stop_hooks(Exit::Reboot);
        assert_eq!(*ORDER.lock().unwrap(), ["last", "first"]);
    }
}

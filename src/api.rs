//! PID 1's side of `dwindle-api`: the requests apps make of the system, kept apart for each
//! connection, so that an app's handles are let go of when it's gone.
//!
//! Apps in this process go through here too, on one connection, unchecked. An app in a
//! process of its own has a socket and gets only the interfaces it imports.

use std::any::Any;
use std::collections::HashMap;
use std::future::Future;
use std::os::fd::{AsRawFd, OwnedFd};
use std::pin::Pin;
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::Duration;

use dwindle_api::client::{self, Client};
use dwindle_api::wire::{self, CallId, Error, FromHost, HandleId, ToHost, encode};
#[cfg(feature = "bluetooth")]
use dwindle_api::sound as api_sound;
use dwindle_api::{chroot as api_chroot, changes as api_changes, clock as api_clock, net as api_net, open as api_open, power as api_power, print as api_print, services as api_services, settings as api_settings, store as api_store, system as api_system};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::AsyncWriteExt;
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::mpsc as tmpsc;
use tokio::task::AbortHandle;

use crate::log;
use crate::power::{self, Hold, Needs, Timer};
use crate::sys::{clock, process};
use crate::settings::{self, keys};
use crate::{changes, net, store, ui};

type Answer = Result<Vec<u8>, Error>;

/// How a call goes.
enum Outcome {
    Now(Answer),
    Later(Pin<Box<dyn Future<Output = Answer> + Send>>),
    /// An answer that comes with descriptors, which go first.
    WithFds(Pin<Box<dyn Future<Output = Result<(Vec<u8>, Vec<OwnedFd>), Error>> + Send>>),
}

/// One app's dealings with the system, or all those of the apps in this process.
pub struct Connection {
    /// Which interfaces it gets. `None` is all of them.
    imports: Option<&'static [&'static str]>,
    name: &'static str,
    send: Box<dyn Fn(FromHost, Vec<OwnedFd>) + Send + Sync>,
    runtime: tokio::runtime::Handle,
    /// The handles kept for it, until it says or it's gone.
    handles: Mutex<HashMap<HandleId, Box<dyn Any + Send>>>,
    /// Calls that are taking their time.
    running: Mutex<HashMap<CallId, AbortHandle>>,
    watching: Mutex<Option<AbortHandle>>,
    me: Weak<Connection>,
}

fn args<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, Error> {
    wire::decode(bytes)
}

fn answer<T: Serialize>(value: &T) -> Answer {
    Ok(wire::to_bytes(value))
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Connection {
    pub fn new(name: &'static str, imports: Option<&'static [&'static str]>, send: Box<dyn Fn(FromHost, Vec<OwnedFd>) + Send + Sync>, runtime: tokio::runtime::Handle) -> Arc<Connection> {
        Arc::new_cyclic(|me| Connection {
            imports,
            name,
            send,
            runtime,
            handles: Mutex::default(),
            running: Mutex::default(),
            watching: Mutex::new(None),
            me: me.clone(),
        })
    }

    /// Something the app said.
    pub fn handle(&self, message: ToHost, fds: Vec<OwnedFd>) {
        match message {
            ToHost::Call { id, interface, method, args } => self.call(id, &interface, method, &args, fds),
            ToHost::Cancel(id) => {
                if let Some(call) = lock(&self.running).remove(&id) {
                    call.abort();
                }
            }
            ToHost::Release(handle) => drop(lock(&self.handles).remove(&handle)),
        }
    }

    fn reply(&self, id: CallId, result: Answer) {
        (self.send)(FromHost::Reply { id, result }, Vec::new());
    }

    fn call(&self, id: CallId, interface: &str, method: u16, args: &[u8], fds: Vec<OwnedFd>) {
        if self.imports.is_some_and(|imports| !imports.contains(&interface)) {
            log!("api: {} asked for {interface}, which {} doesn't import", self.name, self.name);
            return self.reply(id, Err(Error::NotImported(interface.to_owned())));
        }
        let outcome = self.dispatch(id, interface, method, args, fds).unwrap_or_else(|e| Outcome::Now(Err(e)));
        match outcome {
            Outcome::Now(result) => self.reply(id, result),
            Outcome::Later(future) => {
                let me = self.me.clone();
                // Held until it's written down, which it looks for when it's done.
                let mut running = lock(&self.running);
                let task = self.runtime.spawn(async move {
                    let result = future.await;
                    if let Some(me) = me.upgrade() {
                        lock(&me.running).remove(&id);
                        me.reply(id, result);
                    }
                });
                running.insert(id, task.abort_handle());
            }
            Outcome::WithFds(future) => {
                let me = self.me.clone();
                let mut running = lock(&self.running);
                let task = self.runtime.spawn(async move {
                    let result = future.await;
                    if let Some(me) = me.upgrade() {
                        lock(&me.running).remove(&id);
                        match result {
                            Ok((answer, fds)) => {
                                (me.send)(FromHost::Descriptors { id }, fds);
                                me.reply(id, Ok(answer));
                            }
                            Err(e) => me.reply(id, Err(e)),
                        }
                    }
                });
                running.insert(id, task.abort_handle());
            }
        }
    }

    /// Keeps `value` for call `id`, unless that's been cancelled, in which case nobody
    /// would ever let go of it.
    fn keep_for_call(&self, id: CallId, handle: HandleId, value: impl Any + Send) -> bool {
        let running = lock(&self.running);
        let wanted = running.contains_key(&id);
        if wanted {
            lock(&self.handles).insert(handle, Box::new(value));
        }
        wanted
    }

    fn dispatch(&self, id: CallId, interface: &str, method: u16, bytes: &[u8], mut fds: Vec<OwnedFd>) -> Result<Outcome, Error> {
        Ok(match (interface, method) {
            (api_services::NAME, api_services::ADVERTISE) => {
                let (handle, port, txt): (HandleId, u16, Vec<String>) = args(bytes)?;
                // Only as itself, under the device's name, on a port anyone may have.
                if port >= 1024 {
                    let service = net::mdns::Service { instance: net::hostname(), kind: kind_of(self.name), subtypes: &[], port, txt };
                    log!("api: {} advertised on port {port}", self.name);
                    lock(&self.handles).insert(handle, Box::new(net::mdns::advertise(service)));
                }
                Outcome::Now(answer(&()))
            }
            (api_power::NAME, api_power::HOLD) => {
                let (handle, name, needs): (HandleId, String, Needs) = args(bytes)?;
                let mut hold = power::hold_for(self.name, self.named(&name));
                hold.set(needs);
                lock(&self.handles).insert(handle, Box::new(hold));
                Outcome::Now(answer(&()))
            }
            (api_power::NAME, api_power::SET_NEEDS) => {
                let (handle, needs): (HandleId, Needs) = args(bytes)?;
                let mut handles = lock(&self.handles);
                let hold = handles.get_mut(&handle).and_then(|h| h.downcast_mut::<Hold>());
                let hold = hold.ok_or_else(|| Error::Failed(format!("no hold {handle}")))?;
                hold.set(needs);
                Outcome::Now(answer(&()))
            }
            (api_power::NAME, api_power::TIMER) => {
                let (handle, name, delay, wakes, slack, limit): (HandleId, String, Duration, bool, Duration, Option<Duration>) = args(bytes)?;
                let mut timer = Timer::new(self.named(&name)).within(slack);
                if wakes {
                    timer = timer.wakes();
                }
                timer = match limit {
                    Some(limit) => timer.at_most(limit),
                    None => timer.no_limit(),
                };
                // Set now, and cancelled by this call being dropped.
                let sleep = timer.after(delay);
                let me = self.me.clone();
                Outcome::Later(Box::pin(async move {
                    let hold = sleep.await.into_hold();
                    let woke = hold.is_some();
                    if let (Some(hold), Some(me)) = (hold, me.upgrade()) {
                        me.keep_for_call(id, handle, hold);
                    }
                    answer(&woke)
                }))
            }
            (api_power::NAME, api_power::AT_MOST) => {
                let (handle, limit): (HandleId, Option<Duration>) = args(bytes)?;
                let mut handles = lock(&self.handles);
                let held = handles.remove(&handle).ok_or_else(|| Error::Failed(format!("no hold {handle}")))?;
                let hold = held.downcast::<Hold>().map_err(|_| Error::Failed(format!("{handle} isn't a hold")))?;
                let hold = match limit {
                    Some(limit) => hold.at_most(limit),
                    None => hold.no_limit(),
                };
                handles.insert(handle, Box::new(hold));
                Outcome::Now(answer(&()))
            }
            (api_changes::NAME, api_changes::WATCH) => {
                self.watch();
                Outcome::Now(answer(&()))
            }
            (api_clock::NAME, api_clock::ZONE_AT) => {
                let t: i64 = args(bytes)?;
                Outcome::Now(answer(&clock::zone_at(t)))
            }
            (api_net::NAME, api_net::ONLINE) => {
                let within: Duration = args(bytes)?;
                Outcome::Later(Box::pin(async move {
                    let interface = net::online(within).await.map_err(|e| Error::Failed(e.to_string()))?;
                    answer(&interface)
                }))
            }
            #[cfg(feature = "chroots")]
            (api_chroot::NAME, api_chroot::LIST) => Outcome::Now(answer(&crate::chroots::listing())),
            #[cfg(feature = "chroots")]
            (api_chroot::NAME, api_chroot::STOP) => {
                let name: String = args(bytes)?;
                log!("api: {} stops {name}", self.name);
                Outcome::Later(Box::pin(async move {
                    let stopped = tokio::task::spawn_blocking(move || crate::chroots::stop(&name)).await.map_err(|e| Error::Failed(e.to_string()))?;
                    stopped.map(|n| wire::to_bytes(&(n as u32))).map_err(|e| Error::Failed(e.to_string()))
                }))
            }
            #[cfg(feature = "chroots")]
            (api_chroot::NAME, api_chroot::REMOVE) => {
                let (name, image): (String, bool) = args(bytes)?;
                log!("api: {} removes {name}{}", self.name, if image { " and its image" } else { "" });
                Outcome::Later(Box::pin(async move {
                    let removed = tokio::task::spawn_blocking(move || crate::chroots::remove_stopping(&name, image)).await.map_err(|e| Error::Failed(e.to_string()))?;
                    removed.map(|()| wire::to_bytes(&())).map_err(|e| Error::Failed(e.to_string()))
                }))
            }
            #[cfg(feature = "chroots")]
            (api_chroot::NAME, api_chroot::CONFIGURE) => {
                let (name, setting): (String, api_chroot::Setting) = args(bytes)?;
                Outcome::Now(crate::chroots::configure(&name, &setting).map(|()| wire::to_bytes(&())).map_err(|e| Error::Failed(e.to_string())))
            }
            #[cfg(feature = "chroots")]
            (api_chroot::NAME, api_chroot::CREATE) => {
                let new: api_chroot::New = args(bytes)?;
                log!("api: {} makes {} from {:?}, {} MiB", self.name, new.name, new.from, new.size >> 20);
                Outcome::Later(Box::pin(async move { crate::chroots::jobs::create(new).map(|()| wire::to_bytes(&())).map_err(|e| Error::Failed(e.to_string())) }))
            }
            #[cfg(feature = "chroots")]
            (api_chroot::NAME, api_chroot::EXPORT) => {
                let name: String = args(bytes)?;
                log!("api: {} exports {name}", self.name);
                Outcome::Later(Box::pin(async move { crate::chroots::jobs::export(&name).map(|path| wire::to_bytes(&path)).map_err(|e| Error::Failed(e.to_string())) }))
            }
            #[cfg(feature = "chroots")]
            (api_chroot::NAME, api_chroot::DISMISS) => {
                let name: String = args(bytes)?;
                crate::chroots::jobs::dismiss(&name);
                Outcome::Now(answer(&()))
            }
            #[cfg(feature = "chroots")]
            (api_chroot::NAME, api_chroot::ROOM) => Outcome::Now(answer(&crate::chroots::room())),
            #[cfg(feature = "chroots")]
            (api_chroot::NAME, api_chroot::SPAWN) => {
                let (session, term, cols, rows): (api_chroot::Session, String, u16, u16) = args(bytes)?;
                log!("api: {} starts a session: {session:?}", self.name);
                Outcome::WithFds(Box::pin(async move {
                    let master = crate::admin::terminal::session(session, term, cols, rows).await.map_err(|e| Error::Failed(e.to_string()))?;
                    Ok((wire::to_bytes(&()), vec![master]))
                }))
            }
            #[cfg(feature = "bluetooth")]
            (api_sound::NAME, api_sound::OPEN) => {
                let (handle, rate): (HandleId, u32) = args(bytes)?;
                let (me, app) = (self.me.clone(), self.name);
                Outcome::WithFds(Box::pin(async move {
                    let opened = tokio::task::spawn_blocking(move || crate::sound::open(app, rate)).await.map_err(|e| Error::Failed(e.to_string()))?;
                    let (claim, opened, fds) = opened.map_err(|e| Error::Failed(e.to_string()))?;
                    let me = me.upgrade().ok_or(Error::Cancelled)?;
                    if !me.keep_for_call(id, handle, claim) {
                        return Err(Error::Cancelled);
                    }
                    Ok((wire::to_bytes(&opened), fds))
                }))
            }
            #[cfg(feature = "bluetooth")]
            (api_sound::NAME, api_sound::PAUSE | api_sound::RESUME) => {
                let handle: HandleId = args(bytes)?;
                self.with_claim(handle, |claim| if method == api_sound::PAUSE { claim.pause() } else { claim.resume() })?;
                Outcome::Now(answer(&()))
            }
            #[cfg(feature = "bluetooth")]
            (api_sound::NAME, api_sound::UNAVAILABLE) => Outcome::Now(answer(&crate::sound::unavailable())),
            #[cfg(feature = "bluetooth")]
            (api_sound::NAME, api_sound::FLUSH) => {
                let handle: HandleId = args(bytes)?;
                self.with_claim(handle, |claim| claim.flush())?;
                Outcome::Now(answer(&()))
            }
            #[cfg(feature = "bluetooth")]
            (api_sound::NAME, api_sound::DRAIN) => {
                let handle: HandleId = args(bytes)?;
                let drainer = self.with_claim(handle, |claim| claim.drainer())?;
                Outcome::Later(Box::pin(async move {
                    tokio::task::spawn_blocking(drainer).await.map_err(|e| Error::Failed(e.to_string()))?;
                    answer(&())
                }))
            }
            (api_store::NAME, api_store::PATH) => Outcome::Now(answer(&store::path().map(|p| p.to_string_lossy().into_owned()))),
            (api_print::NAME, api_print::ENABLED) => Outcome::Now(answer(&settings::get(&keys::PRINT_ENABLED))),
            (api_settings::NAME, api_settings::GET) => {
                let path: String = args(bytes)?;
                self.may_set(&path)?;
                let item = settings::lookup(&path);
                Outcome::Now(answer(&item.and_then(|item| item.set.or(item.default))))
            }
            (api_settings::NAME, api_settings::SET) => {
                let (path, text): (String, String) = args(bytes)?;
                self.may_set(&path)?;
                let written = settings::write(|tx| tx.set_text(&path, &text));
                Outcome::Now(written.map(|_| wire::to_bytes(&())).map_err(Error::Failed))
            }
            (api_open::NAME, api_open::FILE) => {
                let name: String = args(bytes)?;
                let file = fds.pop().ok_or(Error::BadMessage)?;
                let from = self.name;
                Outcome::Later(Box::pin(async move {
                    ui::open_file(from, name, file).await.map_err(|e| match e.kind() {
                        std::io::ErrorKind::NotFound => Error::NoProvider,
                        std::io::ErrorKind::Interrupted => Error::Cancelled,
                        _ => Error::Failed(e.to_string()),
                    })?;
                    answer(&())
                }))
            }
            (api_system::NAME, api_system::HOSTNAME) => Outcome::Now(answer(&net::hostname())),
            (api_system::NAME, api_system::SHOW_ASLEEP) => Outcome::Later(Box::pin(async {
                ui::show_asleep().await.map_err(|e| Error::Failed(e.to_string()))?;
                answer(&())
            })),
            _ => return Err(Error::NoSuchMethod(interface.to_owned(), method)),
        })
    }

    /// A hold's or a timer's name in the power report.
    /// `f` with the sound output this app claimed as `handle`.
    #[cfg(feature = "bluetooth")]
    fn with_claim<R>(&self, handle: HandleId, f: impl FnOnce(&crate::sound::Claim) -> R) -> Result<R, Error> {
        let handles = lock(&self.handles);
        let claim = handles.get(&handle).and_then(|h| h.downcast_ref::<crate::sound::Claim>());
        claim.map(f).ok_or_else(|| Error::Failed(format!("no sound output {handle}")))
    }

    fn named(&self, name: &str) -> String {
        if name == self.name { name.to_owned() } else { format!("{}: {name}", self.name) }
    }

    /// An app gets at the settings under its own name. Those in this process aren't checked.
    fn may_set(&self, path: &str) -> Result<(), Error> {
        let own = self.imports.is_none() || path.strip_prefix('/').and_then(|p| p.strip_prefix(self.name)).is_some_and(|p| p.starts_with('/'));
        if own { Ok(()) } else { Err(Error::Failed(format!("{path} isn't under /{}/", self.name))) }
    }

    /// Passes on notices from now on.
    fn watch(&self) {
        let mut watching = lock(&self.watching);
        if watching.is_some() {
            return;
        }
        let mut notices = changes::subscribe();
        let me = self.me.clone();
        let task = self.runtime.spawn(async move {
            loop {
                let change = match notices.recv().await {
                    Ok(change) => change,
                    // Something's been missed, and any of it could be anything.
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => changes::Change::Settings,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                };
                match me.upgrade() {
                    Some(me) => (me.send)(FromHost::Notice(change), Vec::new()),
                    None => return,
                }
            }
        });
        *watching = Some(task.abort_handle());
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        for call in lock(&self.running).values() {
            call.abort();
        }
        if let Some(watching) = lock(&self.watching).as_ref() {
            watching.abort();
        }
    }
}

/// Lets the apps in this process ask for things.
pub fn serve_here(runtime: tokio::runtime::Handle) {
    let connection = Connection::new("here", None, Box::new(|message, fds| client::client().receive(message, fds)), runtime);
    client::install(Client::new(Box::new(move |message, fds| connection.handle(message, fds))));
}

/// Writes the messages sent on `outgoing`, with their files, until it closes.
async fn write_with_fds(mut to: OwnedWriteHalf, mut outgoing: tmpsc::UnboundedReceiver<(Vec<u8>, Vec<OwnedFd>)>) {
    while let Some((bytes, fds)) = outgoing.recv().await {
        let socket = to.as_ref().as_raw_fd();
        let sent = loop {
            if to.writable().await.is_err() {
                return;
            }
            match to.as_ref().try_io(tokio::io::Interest::WRITABLE, || wire::send_with_fds(socket, &bytes, &fds)) {
                Ok(sent) => break sent,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => return,
            }
        };
        if to.write_all(&bytes[sent..]).await.is_err() {
            return;
        }
    }
}

async fn read_exact_with_fds(from: &OwnedReadHalf, buffer: &mut [u8], fds: &mut Vec<OwnedFd>) -> std::io::Result<()> {
    let socket = from.as_ref().as_raw_fd();
    let mut filled = 0;
    while filled < buffer.len() {
        from.readable().await?;
        match from.as_ref().try_io(tokio::io::Interest::READABLE, || wire::receive_with_fds(socket, &mut buffer[filled..], fds)) {
            Ok(0) => return Err(std::io::ErrorKind::UnexpectedEof.into()),
            Ok(read) => filled += read,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

async fn read_call(from: &OwnedReadHalf) -> std::io::Result<(ToHost, Vec<OwnedFd>)> {
    let mut fds = Vec::new();
    let mut length = [0; 4];
    read_exact_with_fds(from, &mut length, &mut fds).await?;
    let length = u32::from_le_bytes(length);
    if length > wire::MAX_MESSAGE {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("a message of {length} bytes")));
    }
    let mut body = vec![0; length as usize];
    read_exact_with_fds(from, &mut body, &mut fds).await?;
    let message = wire::decode(&body).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    Ok((message, fds))
}

/// An app in a process of its own, as far as anyone else need know.
struct Registered {
    pid: u32,
    imports: &'static [&'static str],
    connection: Weak<Connection>,
}

/// Those there are, and files for those that aren't there yet: starting an app and giving
/// it a file happen in that order, but its connection takes a moment.
#[derive(Default)]
struct Registry {
    apps: HashMap<&'static str, Registered>,
    waiting: HashMap<&'static str, Vec<(String, OwnedFd)>>,
}

static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(Mutex::default);

/// Gives app `app` a file, now or as soon as it's there.
pub fn deliver(app: &'static str, name: String, file: OwnedFd) {
    let mut registry = lock(&REGISTRY);
    match registry.apps.get(app).and_then(|r| r.connection.upgrade()) {
        Some(connection) => (connection.send)(FromHost::Opened { name }, vec![file]),
        None => registry.waiting.entry(app).or_default().push((name, file)),
    }
}

/// Kills the apps with something open under `dir` that didn't get at it for themselves:
/// they don't import the store, so the files they have were handed to them, and they don't
/// get to keep a computer from having it. Says how many there were. An app that imports the
/// store is left to finish its work, as it might be writing.
pub fn stop_holders(dir: &str) -> usize {
    let registry = lock(&REGISTRY);
    let mut stopped = 0;
    for (name, app) in &registry.apps {
        if app.imports.contains(&api_store::NAME) {
            continue;
        }
        let holds = std::fs::read_dir(format!("/proc/{}/fd", app.pid)).is_ok_and(|fds| fds.flatten().any(|fd| std::fs::read_link(fd.path()).is_ok_and(|to| to.starts_with(dir))));
        if holds {
            log!("api: {name} has something open on {dir}, and has to go");
            process::signal(app.pid, libc::SIGKILL);
            stopped += 1;
        }
    }
    stopped
}

/// Serves an app in a process of its own, until its end of `socket` closes, and then lets
/// go of everything it held.
pub async fn serve(name: &'static str, imports: &'static [&'static str], pid: u32, socket: UnixStream) {
    let (from, to) = socket.into_split();
    let (outgoing, to_send) = tmpsc::unbounded_channel();
    tokio::spawn(write_with_fds(to, to_send));
    let send = Box::new(move |message: FromHost, fds| drop(outgoing.send((encode(&message), fds))));
    let connection = Connection::new(name, Some(imports), send, tokio::runtime::Handle::current());
    {
        let mut registry = lock(&REGISTRY);
        registry.apps.insert(name, Registered { pid, imports, connection: Arc::downgrade(&connection) });
        for (name, file) in registry.waiting.remove(name).unwrap_or_default() {
            (connection.send)(FromHost::Opened { name }, vec![file]);
        }
    }
    while let Ok((message, fds)) = read_call(&from).await {
        connection.handle(message, fds);
    }
    let mut registry = lock(&REGISTRY);
    if registry.apps.get(name).is_some_and(|r| r.pid == pid) {
        registry.apps.remove(name);
    }
}

/// The kind of service app `name` is advertised as, kept for good: there's one per app.
fn kind_of(name: &str) -> &'static str {
    static KINDS: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let kind = api_services::kind_of(name);
    let mut kinds = lock(&KINDS);
    if let Some(&known) = kinds.iter().find(|k| **k == kind) {
        return known;
    }
    let known: &'static str = Box::leak(kind.into_boxed_str());
    kinds.push(known);
    known
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn connection(imports: Option<&'static [&'static str]>) -> (Arc<Connection>, Arc<Mutex<Vec<FromHost>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let log = sent.clone();
        let connection = Connection::new("test", imports, Box::new(move |m, _| log.lock().unwrap().push(m)), tokio::runtime::Handle::current());
        (connection, sent)
    }

    fn call(id: CallId, interface: &str, method: u16, args: Vec<u8>) -> ToHost {
        ToHost::Call { id, interface: interface.to_owned(), method, args }
    }

    struct Counted(Arc<AtomicUsize>);

    impl Drop for Counted {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn an_app_gets_only_what_it_imports() {
        let (c, sent) = connection(Some(&[api_system::NAME]));
        c.handle(call(1, api_power::NAME, api_power::HOLD, wire::to_bytes(&(1u32, "x", Needs::AWAKE))), Vec::new());
        assert_eq!(sent.lock().unwrap().pop(), Some(FromHost::Reply { id: 1, result: Err(Error::NotImported(api_power::NAME.to_owned())) }));
        assert!(lock(&c.handles).is_empty());
        c.handle(call(2, api_system::NAME, api_system::HOSTNAME, wire::to_bytes(&())), Vec::new());
        assert!(matches!(sent.lock().unwrap().pop(), Some(FromHost::Reply { id: 2, result: Ok(_) })));
    }

    #[tokio::test]
    async fn an_app_only_gets_at_its_own_settings() {
        let (c, sent) = connection(Some(&[api_settings::NAME]));
        for (id, path) in [(1, "/wifi/pmk"), (2, "/testing"), (3, "/testing2/x"), (4, "/vnc/password")] {
            c.handle(call(id, api_settings::NAME, api_settings::GET, wire::to_bytes(&path)), Vec::new());
            assert!(matches!(sent.lock().unwrap().pop(), Some(FromHost::Reply { result: Err(Error::Failed(_)), .. })), "{path}");
            c.handle(call(id, api_settings::NAME, api_settings::SET, wire::to_bytes(&(path, "x"))), Vec::new());
            assert!(matches!(sent.lock().unwrap().pop(), Some(FromHost::Reply { result: Err(Error::Failed(_)), .. })), "{path}");
        }
        c.handle(call(5, api_settings::NAME, api_settings::GET, wire::to_bytes(&"/test/thing")), Vec::new());
        assert_eq!(sent.lock().unwrap().pop(), Some(FromHost::Reply { id: 5, result: Ok(wire::to_bytes(&None::<String>)) }));
    }

    #[tokio::test]
    async fn nonsense_comes_back_as_an_error() {
        let (c, sent) = connection(None);
        c.handle(call(1, "dwindle:nothing@0.1", 0, Vec::new()), Vec::new());
        assert_eq!(sent.lock().unwrap().pop(), Some(FromHost::Reply { id: 1, result: Err(Error::NoSuchMethod("dwindle:nothing@0.1".to_owned(), 0)) }));
        c.handle(call(2, api_power::NAME, api_power::HOLD, vec![0xff]), Vec::new());
        assert_eq!(sent.lock().unwrap().pop(), Some(FromHost::Reply { id: 2, result: Err(Error::BadMessage) }));
        c.handle(call(3, api_power::NAME, api_power::SET_NEEDS, wire::to_bytes(&(9u32, Needs::AWAKE))), Vec::new());
        assert!(matches!(sent.lock().unwrap().pop(), Some(FromHost::Reply { id: 3, result: Err(Error::Failed(_)) })));
    }

    #[tokio::test]
    async fn a_hold_takes_a_limit_another_or_none_and_a_timer_says_its_wakes() {
        let (c, sent) = connection(None);
        c.handle(call(1, api_power::NAME, api_power::HOLD, wire::to_bytes(&(7u32, "x", Needs::AWAKE))), Vec::new());
        sent.lock().unwrap().clear();
        for (id, limit) in [(2, Some(Duration::from_secs(60))), (3, None), (4, Some(Duration::from_secs(5)))] {
            c.handle(call(id, api_power::NAME, api_power::AT_MOST, wire::to_bytes(&(7u32, limit))), Vec::new());
            assert_eq!(sent.lock().unwrap().pop(), Some(FromHost::Reply { id, result: Ok(wire::to_bytes(&())) }));
        }
        assert!(lock(&c.handles).get(&7).is_some_and(|h| h.is::<Hold>()), "still held, and still a hold");
        c.handle(call(5, api_power::NAME, api_power::AT_MOST, wire::to_bytes(&(8u32, None::<Duration>))), Vec::new());
        assert!(matches!(sent.lock().unwrap().pop(), Some(FromHost::Reply { id: 5, result: Err(Error::Failed(_)) })));
        // With no limit, and with one.
        for (id, limit) in [(6, None), (7, Some(Duration::from_secs(600)))] {
            let timer = (9u32, "t", Duration::from_secs(60), true, Duration::ZERO, limit);
            c.handle(call(id, api_power::NAME, api_power::TIMER, wire::to_bytes(&timer)), Vec::new());
            assert!(lock(&c.running).contains_key(&id), "set, and waited for");
            c.handle(ToHost::Cancel(id), Vec::new());
        }
        assert!(sent.lock().unwrap().is_empty(), "nothing said of a timer that was cancelled");
    }

    #[tokio::test]
    async fn what_was_held_is_let_go_of_when_released_or_when_the_app_has_gone() {
        let (c, _) = connection(None);
        let dropped = Arc::new(AtomicUsize::new(0));
        lock(&c.handles).insert(1, Box::new(Counted(dropped.clone())));
        lock(&c.handles).insert(2, Box::new(Counted(dropped.clone())));
        c.handle(ToHost::Release(1), Vec::new());
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
        drop(c);
        assert_eq!(dropped.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn nothing_is_kept_for_a_call_that_was_cancelled() {
        let (c, _) = connection(None);
        let dropped = Arc::new(AtomicUsize::new(0));
        assert!(!c.keep_for_call(1, 1, Counted(dropped.clone())));
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
        assert!(lock(&c.handles).is_empty());
    }

    #[tokio::test]
    async fn notices_are_passed_on_from_when_it_asks() {
        let (c, sent) = connection(None);
        c.handle(call(1, api_changes::NAME, api_changes::WATCH, wire::to_bytes(&())), Vec::new());
        changes::notify(changes::Change::Lid);
        for _ in 0..1000 {
            if sent.lock().unwrap().iter().any(|m| matches!(m, FromHost::Notice(_))) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        panic!("no notice came");
    }

    #[tokio::test]
    async fn the_time_zone_is_answered_at_once() {
        let (c, sent) = connection(None);
        c.handle(call(1, api_clock::NAME, api_clock::ZONE_AT, wire::to_bytes(&0i64)), Vec::new());
        let Some(FromHost::Reply { result: Ok(bytes), .. }) = sent.lock().unwrap().pop() else { panic!("it should answer") };
        let (_, zone): (i32, String) = wire::decode(&bytes).unwrap();
        assert!(!zone.is_empty());
    }
}

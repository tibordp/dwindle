//! The app's side of the calls.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io::Write;
use std::marker::PhantomData;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::task::{Context, Poll};

use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::sync::{Notify, broadcast, oneshot};

use crate::changes::Change;
use crate::open::Opened;
use crate::wire::{self, CallId, Error, FromHost, HandleId, ToHost};

type Answer = Result<Vec<u8>, Error>;

enum Waiter {
    Future(oneshot::Sender<Answer>),
    Now(mpsc::Sender<Answer>),
    /// Nobody waits: if it failed, that goes to the log, under this name for the call.
    Told(String),
}

/// The way to the host.
pub struct Client {
    send: Box<dyn Fn(ToHost, Vec<OwnedFd>) + Send + Sync>,
    waiting: Mutex<HashMap<CallId, Waiter>>,
    next_call: AtomicU32,
    next_handle: AtomicU32,
    pub(crate) notices: broadcast::Sender<Change>,
    pub(crate) watching: AtomicBool,
    opened: Mutex<VecDeque<Opened>>,
    pub(crate) opened_ready: Notify,
    /// Descriptors that came for a call's answer, until it's taken.
    descriptors: Mutex<HashMap<CallId, Vec<OwnedFd>>>,
}

impl Client {
    pub fn new(send: Box<dyn Fn(ToHost, Vec<OwnedFd>) + Send + Sync>) -> Arc<Client> {
        Arc::new(Client {
            send,
            waiting: Mutex::default(),
            next_call: AtomicU32::new(1),
            next_handle: AtomicU32::new(1),
            notices: broadcast::channel(64).0,
            watching: AtomicBool::new(false),
            opened: Mutex::default(),
            opened_ready: Notify::new(),
            descriptors: Mutex::default(),
        })
    }

    fn waiting(&self) -> std::sync::MutexGuard<'_, HashMap<CallId, Waiter>> {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Something from the host.
    pub fn receive(&self, message: FromHost, mut fds: Vec<OwnedFd>) {
        match message {
            FromHost::Reply { id, result } => match self.waiting().remove(&id) {
                Some(Waiter::Future(answer)) => drop(answer.send(result)),
                Some(Waiter::Now(answer)) => drop(answer.send(result)),
                Some(Waiter::Told(what)) => {
                    if let Err(e) = result {
                        eprintln!("{what}: {e}");
                    }
                }
                // It was cancelled.
                None => {}
            },
            FromHost::Notice(change) => drop(self.notices.send(change)),
            FromHost::Descriptors { id } => {
                self.descriptors.lock().unwrap_or_else(|e| e.into_inner()).insert(id, fds);
            }
            FromHost::Opened { name } => {
                if let Some(fd) = fds.pop() {
                    self.opened.lock().unwrap_or_else(|e| e.into_inner()).push_back(Opened { name, file: fd.into() });
                    self.opened_ready.notify_one();
                }
            }
        }
    }

    pub(crate) fn take_opened(&self) -> Option<Opened> {
        self.opened.lock().unwrap_or_else(|e| e.into_inner()).pop_front()
    }

    fn start(&self, waiter: Waiter, interface: &str, method: u16, args: Vec<u8>, fds: Vec<OwnedFd>) -> CallId {
        let id = self.next_call.fetch_add(1, Ordering::Relaxed);
        self.waiting().insert(id, waiter);
        (self.send)(ToHost::Call { id, interface: interface.to_owned(), method, args }, fds);
        id
    }

    /// A call the host answers right away, which can be waited on from anywhere.
    pub fn call_now<R: DeserializeOwned>(&self, interface: &str, method: u16, args: &impl Serialize) -> Result<R, Error> {
        let (answer, answered) = mpsc::channel();
        self.start(Waiter::Now(answer), interface, method, wire::to_bytes(args), Vec::new());
        let answer = answered.recv().map_err(|_| Error::Failed("lost the connection to dwindle".to_owned()))?;
        wire::decode(&answer?)
    }

    /// A call nobody waits for the answer to: something the host is told, in order with
    /// everything else said to it. If it fails, that goes to the log and no further, so
    /// it's for calls that can't usefully fail.
    pub fn tell(&self, interface: &str, method: u16, args: &impl Serialize) {
        self.start(Waiter::Told(format!("{interface} #{method}")), interface, method, wire::to_bytes(args), Vec::new());
    }

    /// A call that takes as long as it takes. It's on its way as soon as this returns, and
    /// dropping the returned [`Pending`] cancels it.
    pub fn call<R: DeserializeOwned>(self: &Arc<Client>, interface: &str, method: u16, args: &impl Serialize) -> Pending<R> {
        self.call_with_fds(interface, method, args, Vec::new())
    }

    /// The same, with files alongside.
    pub fn call_with_fds<R: DeserializeOwned>(self: &Arc<Client>, interface: &str, method: u16, args: &impl Serialize, fds: Vec<OwnedFd>) -> Pending<R> {
        let (answer, answered) = oneshot::channel();
        let id = self.start(Waiter::Future(answer), interface, method, wire::to_bytes(args), fds);
        Pending { client: self.clone(), id, answered, done: false, result: PhantomData }
    }

    /// A call whose answer comes with descriptors, as a terminal's pty does: the answer, and
    /// them.
    pub async fn call_taking_fds<R: DeserializeOwned>(self: &Arc<Client>, interface: &str, method: u16, args: &impl Serialize) -> Result<(R, Vec<OwnedFd>), Error> {
        let pending: Pending<R> = self.call_with_fds(interface, method, args, Vec::new());
        let id = pending.id;
        let answer = pending.await;
        // They came before the answer, if they came at all.
        let fds = self.descriptors.lock().unwrap_or_else(|e| e.into_inner()).remove(&id).unwrap_or_default();
        answer.map(|r| (r, fds))
    }

    /// A new handle, for a call that makes the host keep something under it.
    pub fn handle(self: &Arc<Client>) -> Handle {
        Handle { client: self.clone(), id: self.next_handle.fetch_add(1, Ordering::Relaxed) }
    }
}

/// A call under way.
pub struct Pending<R> {
    client: Arc<Client>,
    id: CallId,
    answered: oneshot::Receiver<Answer>,
    done: bool,
    result: PhantomData<fn() -> R>,
}

impl<R: DeserializeOwned> Future for Pending<R> {
    type Output = Result<R, Error>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context) -> Poll<Self::Output> {
        match Pin::new(&mut self.answered).poll(cx) {
            Poll::Ready(answer) => {
                self.done = true;
                let answer = answer.map_err(|_| Error::Failed("lost the connection to dwindle".to_owned()));
                Poll::Ready(answer.and_then(|bytes| wire::decode(&bytes?)))
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl<R> Drop for Pending<R> {
    fn drop(&mut self) {
        if !self.done {
            self.client.waiting().remove(&self.id);
            (self.client.send)(ToHost::Cancel(self.id), Vec::new());
        }
    }
}

/// Something the host keeps for this app, for as long as this lives.
pub struct Handle {
    client: Arc<Client>,
    id: HandleId,
}

impl Handle {
    pub fn id(&self) -> HandleId {
        self.id
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        (self.client.send)(ToHost::Release(self.id), Vec::new());
    }
}

static CLIENT: OnceLock<Arc<Client>> = OnceLock::new();

/// Sets the client the interfaces go through, once and for all.
pub fn install(client: Arc<Client>) {
    if CLIENT.set(client).is_err() {
        panic!("there's already a way to the host");
    }
}

/// The client the interfaces go through. There's one by the time an app runs.
pub fn client() -> &'static Arc<Client> {
    CLIENT.get().expect("there's no way to the host")
}

/// For an app in a process of its own: calls go over `socket`, and the host going away
/// ends this process. Its own thread reads the answers, so that waiting for one holds up
/// nothing it depends on.
pub fn connect(socket: UnixStream) -> std::io::Result<()> {
    let from = socket.try_clone()?;
    let to = Mutex::new(socket);
    install(Client::new(Box::new(move |message, fds: Vec<OwnedFd>| {
        let mut to = to.lock().unwrap_or_else(|e| e.into_inner());
        let bytes = wire::encode(&message);
        let sent = wire::send_with_fds(to.as_raw_fd(), &bytes, &fds).and_then(|sent| to.write_all(&bytes[sent..]));
        if sent.is_err() {
            std::process::exit(0);
        }
    })));
    std::thread::Builder::new().name("api".into()).spawn(move || {
        loop {
            match read_message(&from) {
                Some((message, fds)) => client().receive(message, fds),
                None => std::process::exit(0),
            }
        }
    })?;
    Ok(())
}

fn read_exact(from: &UnixStream, buffer: &mut [u8], fds: &mut Vec<OwnedFd>) -> Option<()> {
    let mut filled = 0;
    while filled < buffer.len() {
        match wire::receive_with_fds(from.as_raw_fd(), &mut buffer[filled..], fds) {
            Ok(0) => return None,
            Ok(read) => filled += read,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    Some(())
}

fn read_message(from: &UnixStream) -> Option<(FromHost, Vec<OwnedFd>)> {
    let mut fds = Vec::new();
    let mut length = [0; 4];
    read_exact(from, &mut length, &mut fds)?;
    let length = u32::from_le_bytes(length);
    if length > wire::MAX_MESSAGE {
        return None;
    }
    let mut body = vec![0; length as usize];
    read_exact(from, &mut body, &mut fds)?;
    Some((wire::decode(&body).ok()?, fds))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    fn recording() -> (Arc<Client>, Arc<Mutex<Vec<ToHost>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let log = sent.clone();
        (Client::new(Box::new(move |m, _| log.lock().unwrap().push(m))), sent)
    }

    #[tokio::test]
    async fn a_call_gets_its_own_answer() {
        let (client, sent) = recording();
        let first = client.call::<u32>("i", 1, &());
        let second = client.call::<u32>("i", 2, &());
        client.receive(FromHost::Reply { id: 2, result: Ok(wire::to_bytes(&22u32)) }, Vec::new());
        client.receive(FromHost::Reply { id: 1, result: Ok(wire::to_bytes(&11u32)) }, Vec::new());
        assert_eq!((first.await, second.await), (Ok(11), Ok(22)));
        assert_eq!(sent.lock().unwrap().len(), 2, "nothing was cancelled");
    }

    #[test]
    fn dropping_a_call_cancels_it_and_its_answer_goes_nowhere() {
        let (client, sent) = recording();
        drop(client.call::<u32>("i", 1, &()));
        assert_eq!(sent.lock().unwrap().last(), Some(&ToHost::Cancel(1)));
        client.receive(FromHost::Reply { id: 1, result: Ok(wire::to_bytes(&1u32)) }, Vec::new());
    }

    #[test]
    fn a_call_answered_while_it_is_made_needs_no_waiting() {
        let client = Arc::new(OnceLock::<Arc<Client>>::new());
        let to = client.clone();
        let made = Client::new(Box::new(move |m, _| {
            if let ToHost::Call { id, .. } = m {
                to.get().unwrap().receive(FromHost::Reply { id, result: Ok(wire::to_bytes(&5u32)) }, Vec::new());
            }
        }));
        client.set(made.clone()).ok().unwrap();
        assert_eq!(made.call_now::<u32>("i", 1, &()), Ok(5));
    }

    #[test]
    fn telling_waits_for_nothing_and_its_answer_goes_nowhere() {
        let (client, sent) = recording();
        client.tell("i", 3, &7u32);
        assert_eq!(sent.lock().unwrap().last(), Some(&ToHost::Call { id: 1, interface: "i".into(), method: 3, args: wire::to_bytes(&7u32) }));
        // Answered or refused, nobody's waiting, and nothing's left behind.
        client.receive(FromHost::Reply { id: 1, result: Err(Error::NotImported("i".into())) }, Vec::new());
        assert!(client.waiting().is_empty());
        assert_eq!(sent.lock().unwrap().len(), 1, "and nothing's cancelled");
    }

    #[test]
    fn dropping_a_handle_lets_go_of_it() {
        let (client, sent) = recording();
        let handle = client.handle();
        let id = handle.id();
        drop(handle);
        assert_eq!(sent.lock().unwrap().last(), Some(&ToHost::Release(id)));
    }

    #[tokio::test]
    async fn an_error_comes_back_as_one() {
        let (client, _) = recording();
        let call = client.call::<u32>("i", 1, &());
        client.receive(FromHost::Reply { id: 1, result: Err(Error::NotImported("i".into())) }, Vec::new());
        assert_eq!(call.await, Err(Error::NotImported("i".into())));
    }
}

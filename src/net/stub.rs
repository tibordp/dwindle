//! The stub resolver: the server every program here asks for names, `/etc/resolv.conf` naming
//! nothing else. It listens at 127.0.0.53 and [`V6`], port 53, over UDP and TCP, on `lo`
//! alone, so that nothing on a network reaches it, and 127.0.0.1 and ::1 stay free for a
//! name server of one's own in a chroot.
//!
//! - A `.local` name, or a link-local address backwards, it asks on each network over mDNS
//!   (RFC 6762's one-shot queries). This host's own name, its addresses backwards, and its
//!   services it answers itself, its services alongside other hosts' answers.
//! - Anything else it asks the name servers the resolver chose ([`set_upstreams`]): the
//!   first, then the next if that hasn't answered within a moment, and all again if none
//!   have; over TCP if an answer doesn't fit. Each question goes with an ID of its own, from
//!   a port of its own.
//! - Answers are kept for as long as they say (an hour at most), and the same question asked
//!   again meanwhile, as musl asks every name server listed and both kinds of address at
//!   once, is asked once.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use socket2::{Domain, Protocol, Socket, Type};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio::time::Instant;

use super::dns::{self, Question};
use crate::{log, net};

pub const V4: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 53);
/// A unique local address (RFC 4193) on `lo`, its global ID drawn at random once, as IPv6
/// has no loopback addresses but ::1.
pub const V6: Ipv6Addr = Ipv6Addr::new(0xfd69, 0x2a30, 0x47ff, 0, 0, 0, 0, 0x53);
const PORT: u16 = 53;

/// How long the name servers are given for a question, all tries together: within musl's 5 s.
const ASK_WITHIN: Duration = Duration::from_millis(4500);
/// Before asking the next name server, if none has answered.
const NEXT_SERVER: Duration = Duration::from_millis(400);
/// Before asking them all again, for an answer lost on the way.
const AGAIN: Duration = Duration::from_millis(1500);
/// How long a question over TCP is given, at least.
const TCP_WITHIN: Duration = Duration::from_secs(2);
/// How long an mDNS question is given, and when it's asked again.
const MDNS_WITHIN: Duration = Duration::from_secs(1);
const MDNS_AGAIN: Duration = Duration::from_millis(300);
/// The longest an answer over mDNS is kept, as RFC 6762 has it for one asked like this.
const MDNS_TTL: u32 = 10;
const TTL_MOST: u32 = 3600;
const CACHE_MOST: usize = 512;
/// Questions being answered at once, and of those, being asked.
const CLIENTS_MOST: usize = 256;
const ASKING_MOST: usize = 64;
/// TCP connections at once, and how long one may sit idle.
const CONNECTIONS_MOST: usize = 16;
const TCP_IDLE: Duration = Duration::from_secs(10);
/// The largest an answer over UDP may be without EDNS saying more.
const UDP_LEAST: usize = 512;

static LISTENING_V6: AtomicBool = AtomicBool::new(false);

/// Whether the stub is listening at [`V6`], for `/etc/resolv.conf` to say so.
pub fn listening_v6() -> bool {
    LISTENING_V6.load(Ordering::SeqCst)
}

static STUB: LazyLock<Arc<Stub>> = LazyLock::new(|| Arc::new(Stub::new(PORT)));

/// The name servers to ask from now on; answers cached from others are forgotten.
pub fn set_upstreams(servers: &[IpAddr]) {
    STUB.set_upstreams(servers);
}

/// Forgets every answer kept, and says how many there were.
pub fn flush() -> usize {
    let mut cache = STUB.cache.lock().unwrap_or_else(|e| e.into_inner());
    let kept = cache.entries.len();
    cache.entries.clear();
    kept
}

/// Listens until a socket fails.
pub async fn serve() -> io::Result<()> {
    let stub = STUB.clone();
    let mut tasks = tokio::task::JoinSet::new();
    let v4 = SocketAddr::from((V4, PORT));
    tasks.spawn(serve_udp(stub.clone(), Arc::new(udp(v4)?)));
    tasks.spawn(serve_tcp(stub.clone(), tcp(v4)?));
    let mut at = V4.to_string();
    if net::ipv6() {
        match listen_v6().await {
            Ok((u, t)) => {
                tasks.spawn(serve_udp(stub.clone(), Arc::new(u)));
                tasks.spawn(serve_tcp(stub.clone(), t));
                at = format!("{at} and {V6}");
                if !LISTENING_V6.swap(true, Ordering::SeqCst) {
                    super::resolver::refresh();
                }
            }
            Err(e) => log!("resolver: {V6}: {e}; IPv4 alone"),
        }
    }
    log!("resolver: listening at {at}");
    match tasks.join_next().await {
        Some(Ok(result)) => result,
        Some(Err(e)) => Err(io::Error::other(e)),
        None => Ok(()),
    }
}

async fn listen_v6() -> io::Result<(UdpSocket, TcpListener)> {
    net::add_ipv6_address("lo", V6, 128)?;
    let at = SocketAddr::from((V6, PORT));
    // Loopback's addresses aren't checked for others having them first, so it's there at
    // once; this is in case it isn't.
    let mut tries = 0;
    loop {
        match udp(at).and_then(|u| Ok((u, tcp(at)?))) {
            Err(e) if e.raw_os_error() == Some(libc::EADDRNOTAVAIL) && tries < 10 => {
                tries += 1;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            other => return other,
        }
    }
}

/// A socket at `at` that hears only this host: bound to `lo`, and sharing the port with a
/// name server of one's own listening on every address.
fn socket(at: SocketAddr, kind: Type, protocol: Protocol) -> io::Result<Socket> {
    let socket = Socket::new(Domain::for_address(at), kind, Some(protocol))?;
    if at.is_ipv6() {
        socket.set_only_v6(true)?;
    }
    socket.set_reuse_address(true)?;
    socket.bind_device(Some(b"lo"))?;
    socket.set_nonblocking(true)?;
    socket.bind(&at.into())?;
    Ok(socket)
}

fn udp(at: SocketAddr) -> io::Result<UdpSocket> {
    UdpSocket::from_std(socket(at, Type::DGRAM, Protocol::UDP)?.into())
}

fn tcp(at: SocketAddr) -> io::Result<TcpListener> {
    let socket = socket(at, Type::STREAM, Protocol::TCP)?;
    socket.listen(CONNECTIONS_MOST as i32)?;
    TcpListener::from_std(socket.into())
}

async fn serve_udp(stub: Arc<Stub>, socket: Arc<UdpSocket>) -> io::Result<()> {
    let clients = Arc::new(Semaphore::new(CLIENTS_MOST));
    let mut buf = vec![0u8; 4096];
    loop {
        // An error here is about one datagram; the socket goes on.
        let Ok((n, from)) = socket.recv_from(&mut buf).await else { continue };
        let Ok(permit) = clients.clone().try_acquire_owned() else { continue };
        let (stub, socket, packet) = (stub.clone(), socket.clone(), buf[..n].to_vec());
        tokio::spawn(async move {
            if let Some(reply) = stub.answer(&packet, true).await {
                let _ = socket.send_to(&reply, from).await;
            }
            drop(permit);
        });
    }
}

async fn serve_tcp(stub: Arc<Stub>, listener: TcpListener) -> io::Result<()> {
    let connections = Arc::new(Semaphore::new(CONNECTIONS_MOST));
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            // Out of descriptors, say: that passes.
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let Ok(permit) = connections.clone().try_acquire_owned() else { continue };
        let stub = stub.clone();
        tokio::spawn(async move {
            let _ = connection(&stub, stream).await;
            drop(permit);
        });
    }
}

/// Questions over one connection, each a length and a message, one after another.
async fn connection(stub: &Arc<Stub>, mut stream: TcpStream) -> io::Result<()> {
    loop {
        let len = match tokio::time::timeout(TCP_IDLE, stream.read_u16()).await {
            Ok(len) => len? as usize,
            Err(_) => return Ok(()),
        };
        let mut packet = vec![0u8; len];
        tokio::time::timeout(TCP_IDLE, stream.read_exact(&mut packet)).await.map_err(|_| io::ErrorKind::TimedOut)??;
        let Some(reply) = stub.answer(&packet, false).await else { return Ok(()) };
        let mut framed = (reply.len() as u16).to_be_bytes().to_vec();
        framed.extend_from_slice(&reply);
        stream.write_all(&framed).await?;
    }
}

/// The cache key for an answer: the question, and the parts of the query that make a difference.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    name: Vec<Vec<u8>>,
    kind: u16,
    class: u16,
    edns: bool,
    dnssec: bool,
    checking_disabled: bool,
}

/// A question as asked.
struct Query {
    packet: Vec<u8>,
    id: u16,
    flags: u16,
    question: Question,
    /// Its EDNS: how much it takes over UDP, and whether it wants DNSSEC.
    edns: Option<(u16, bool)>,
}

impl Query {
    fn key(&self) -> Key {
        Key {
            name: dns::lower(&self.question.labels),
            kind: self.question.kind,
            class: self.question.class,
            edns: self.edns.is_some(),
            dnssec: self.edns.is_some_and(|(_, dnssec)| dnssec),
            checking_disabled: self.flags & dns::CD != 0,
        }
    }

    fn udp_most(&self) -> usize {
        self.edns.map_or(UDP_LEAST, |(size, _)| (size as usize).max(UDP_LEAST))
    }

    /// The question as asked, letters' case and all.
    fn question_bytes(&self) -> &[u8] {
        &self.packet[dns::HEADER..self.question.end]
    }

    /// Only the question back, saying `rcode` and with `extra` flags.
    fn reply(&self, rcode: u16, extra: u16) -> Vec<u8> {
        let mut out = dns::header(self.id, dns::QR | dns::RA | (self.flags & dns::RD) | extra | rcode, [1, 0, 0, 0]);
        out.extend_from_slice(self.question_bytes());
        out
    }

    /// `message`, an answer to the same question, as the answer to this one.
    fn answered(&self, message: &[u8]) -> Vec<u8> {
        let mut out = message.to_vec();
        dns::set_word(&mut out, 0, self.id);
        let flags = dns::flags(&out).unwrap_or(0);
        dns::set_word(&mut out, 2, (flags & !dns::RD) | (self.flags & dns::RD) | dns::QR | dns::RA);
        if let Some(q) = dns::question(&out)
            && q.end == self.question.end
        {
            out[dns::HEADER..q.end].copy_from_slice(self.question_bytes());
        }
        out
    }
}

/// Why a message isn't a question to answer: one to ignore, or one to say this to.
enum Bad {
    Ignore,
    Say(u16),
}

fn parse(packet: &[u8]) -> Result<Query, Bad> {
    let (id, flags) = (dns::id(packet).ok_or(Bad::Ignore)?, dns::flags(packet).ok_or(Bad::Ignore)?);
    if packet.len() < dns::HEADER || flags & dns::QR != 0 {
        return Err(Bad::Ignore);
    }
    if flags & dns::OPCODE != 0 {
        return Err(Bad::Say(dns::NOTIMP));
    }
    let question = dns::question(packet).filter(|_| dns::word(packet, 4) == Some(1)).ok_or(Bad::Say(dns::FORMERR))?;
    let records = dns::records(packet).ok_or(Bad::Say(dns::FORMERR))?;
    let edns = records.iter().find(|r| r.kind == dns::TYPE_OPT).map(|r| (r.class, r.ttl & 0x8000 != 0));
    Ok(Query { packet: packet.to_vec(), id, flags, question, edns })
}

/// The reply to a message that makes no sense as a question: `rcode`, and the question if
/// there's one to read.
fn refusal(packet: &[u8], rcode: u16) -> Vec<u8> {
    let (id, flags) = (dns::id(packet).unwrap_or(0), dns::flags(packet).unwrap_or(0));
    let question = dns::question(packet);
    let mut out = dns::header(id, dns::QR | dns::RA | (flags & (dns::RD | dns::OPCODE)) | rcode, [question.is_some() as u16, 0, 0, 0]);
    if let Some(q) = question {
        out.extend_from_slice(&packet[dns::HEADER..q.end]);
    }
    out
}

/// As many of `message`'s records as fit in `most` bytes, EDNS's kept, saying there's more. A
/// name only points back at earlier bytes, so a message cut short after a record is whole.
fn truncated(message: &[u8], most: usize) -> Option<Vec<u8>> {
    let end = dns::question(message)?.end;
    let records = dns::records(message)?;
    let opt = records.iter().find(|r| r.kind == dns::TYPE_OPT).map(|r| &message[r.at..r.data.end]);
    let room = most.checked_sub(opt.map_or(0, <[u8]>::len))?;
    let (mut cut, mut counts) = (end, [0u16; 3]);
    for r in records.iter().take_while(|r| r.kind != dns::TYPE_OPT && r.data.end <= room) {
        cut = r.data.end;
        counts[r.section as usize] += 1;
    }
    if cut > room {
        return None;
    }
    let mut out = message[..cut].to_vec();
    out.extend_from_slice(opt.unwrap_or_default());
    let flags = dns::flags(&out)?;
    dns::set_word(&mut out, 2, flags | dns::TC);
    dns::set_word(&mut out, 6, counts[0]);
    dns::set_word(&mut out, 8, counts[1]);
    dns::set_word(&mut out, 10, counts[2] + u16::from(opt.is_some()));
    Some(out)
}

/// The state shared between those asking: the name servers, the cache, and who's waiting.
struct Stub {
    /// The port name servers are asked at: 53, but for tests.
    port: u16,
    upstreams: Mutex<Vec<IpAddr>>,
    cache: Mutex<Cache>,
    /// For each question being asked, everyone waiting for its answer.
    asking: Mutex<HashMap<Key, Vec<oneshot::Sender<Option<Arc<Vec<u8>>>>>>>,
    asking_most: Arc<Semaphore>,
}

impl Stub {
    fn new(port: u16) -> Stub {
        Stub {
            port,
            upstreams: Mutex::new(Vec::new()),
            cache: Mutex::new(Cache::default()),
            asking: Mutex::new(HashMap::new()),
            asking_most: Arc::new(Semaphore::new(ASKING_MOST)),
        }
    }

    fn set_upstreams(&self, servers: &[IpAddr]) {
        // Itself would be asking itself, round and round.
        let servers: Vec<IpAddr> = servers.iter().copied().filter(|s| *s != IpAddr::V4(V4) && *s != IpAddr::V6(V6)).collect();
        let mut upstreams = self.upstreams.lock().unwrap_or_else(|e| e.into_inner());
        if *upstreams != servers {
            *upstreams = servers;
            self.cache.lock().unwrap_or_else(|e| e.into_inner()).entries.clear();
        }
    }

    /// The answer to `packet`, which came over UDP or not; nothing for one to ignore.
    async fn answer(self: &Arc<Self>, packet: &[u8], udp: bool) -> Option<Vec<u8>> {
        let query = match parse(packet) {
            Ok(query) => query,
            Err(Bad::Ignore) => return None,
            Err(Bad::Say(rcode)) => return Some(refusal(packet, rcode)),
        };
        let key = query.key();
        let cached = self.cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key, Instant::now());
        let message = match cached {
            Some(message) => Some(Arc::new(message)),
            None => self.resolve(&query, key).await,
        };
        let reply = match message {
            Some(message) => query.answered(&message),
            None => query.reply(dns::SERVFAIL, 0),
        };
        if udp && reply.len() > query.udp_most() {
            // Too long for UDP: as much as fits, and it asks again over TCP for the rest.
            return Some(truncated(&reply, query.udp_most()).unwrap_or_else(|| query.reply(dns::NOERROR, dns::TC)));
        }
        Some(reply)
    }

    /// Asks the question, or waits for whoever's asking it already.
    async fn resolve(self: &Arc<Self>, query: &Query, key: Key) -> Option<Arc<Vec<u8>>> {
        let (tell, told) = oneshot::channel();
        let first = {
            let mut asking = self.asking.lock().unwrap_or_else(|e| e.into_inner());
            match asking.get_mut(&key) {
                Some(waiting) => {
                    waiting.push(tell);
                    false
                }
                None => {
                    asking.insert(key.clone(), vec![tell]);
                    true
                }
            }
        };
        if first {
            // On a task of its own, so that one asker giving up doesn't leave the rest waiting.
            let (stub, query) = (self.clone(), Query { packet: query.packet.clone(), question: query.question.clone(), ..*query });
            tokio::spawn(async move {
                let got = match stub.asking_most.clone().try_acquire_owned() {
                    Ok(_permit) => stub.lookup(&query).await.map(Arc::new),
                    Err(_) => None,
                };
                if let Some(message) = &got {
                    stub.cache.lock().unwrap_or_else(|e| e.into_inner()).put(key.clone(), message, Instant::now());
                }
                let waiting = stub.asking.lock().unwrap_or_else(|e| e.into_inner()).remove(&key).unwrap_or_default();
                for tell in waiting {
                    let _ = tell.send(got.clone());
                }
            });
        }
        tokio::time::timeout(ASK_WITHIN + TCP_WITHIN, told).await.ok()?.ok()?
    }

    /// The answer, from wherever it's to be had; nothing if it can't be.
    async fn lookup(&self, query: &Query) -> Option<Vec<u8>> {
        let question = &query.question;
        let hostname = net::hostname();
        if is_own(question, &hostname) {
            return Some(own_answer(question, &own_addresses()));
        }
        if matches!(question.kind, dns::TYPE_PTR | dns::TYPE_ANY)
            && let Some(answer) = own_reverse(question, &hostname, &every_own_address())
        {
            return Some(answer);
        }
        if over_mdns(&question.labels) {
            return Some(ask_mdns(question).await);
        }
        let servers: Vec<SocketAddr> = self.upstreams.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|ip| SocketAddr::new(*ip, self.port)).collect();
        if servers.is_empty() {
            return None;
        }
        let mut packet = query.packet.clone();
        // Recursion is the point, whoever asked: the cache holds whole answers.
        dns::set_word(&mut packet, 2, query.flags | dns::RD);
        forward(&packet, question, &servers).await
    }
}

/// Answers kept, by question.
#[derive(Default)]
struct Cache {
    entries: HashMap<Key, Kept>,
}

struct Kept {
    message: Arc<Vec<u8>>,
    at: Instant,
    until: Instant,
}

impl Cache {
    /// The cached answer for `key`, its TTLs less the time it's been kept.
    fn get(&mut self, key: &Key, now: Instant) -> Option<Vec<u8>> {
        let kept = self.entries.get(key)?;
        if now >= kept.until {
            self.entries.remove(key);
            return None;
        }
        let mut message = kept.message.to_vec();
        age(&mut message, (now - kept.at).as_secs() as u32);
        Some(message)
    }

    fn put(&mut self, key: Key, message: &Arc<Vec<u8>>, now: Instant) {
        let Some(ttl) = lifetime(message).filter(|ttl| *ttl > 0) else { return };
        if self.entries.len() >= CACHE_MOST {
            self.entries.retain(|_, kept| kept.until > now);
        }
        if self.entries.len() >= CACHE_MOST
            && let Some(soonest) = self.entries.iter().min_by_key(|(_, kept)| kept.until).map(|(k, _)| k.clone())
        {
            self.entries.remove(&soonest);
        }
        self.entries.insert(key, Kept { message: message.clone(), at: now, until: now + Duration::from_secs(ttl.into()) });
    }
}

/// How long an answer may be kept, in seconds: as long as its records say, or for one that
/// there's none, as long as its zone says (RFC 2308); nothing for a failure.
fn lifetime(message: &[u8]) -> Option<u32> {
    let rcode = dns::flags(message)? & dns::RCODE;
    let records = dns::records(message)?;
    let answers = records.iter().any(|r| r.section == dns::Section::Answer);
    let ttl = match rcode {
        dns::NOERROR if answers => records.iter().filter(|r| r.section != dns::Section::Additional).map(|r| r.ttl).min()?,
        dns::NOERROR | dns::NXDOMAIN => {
            let soa = records.iter().find(|r| r.section == dns::Section::Authority && r.kind == dns::TYPE_SOA && r.data.len() >= 22)?;
            let minimum = dns::word(message, soa.data.end - 4)? as u32 * 65536 + dns::word(message, soa.data.end - 2)? as u32;
            soa.ttl.min(minimum)
        }
        _ => return None,
    };
    Some(ttl.min(TTL_MOST))
}

/// Takes `by` seconds off every record's TTL but EDNS's, whose TTL is something else.
fn age(message: &mut [u8], by: u32) {
    if by == 0 {
        return;
    }
    for r in dns::records(message).unwrap_or_default() {
        if r.kind != dns::TYPE_OPT {
            dns::set_long(message, r.ttl_at, r.ttl.saturating_sub(by));
        }
    }
}

fn random_id() -> u16 {
    let mut id = [0u8; 2];
    if crate::sys::rng::read_urandom(&mut id).is_err() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().subsec_nanos();
        return nanos as u16 ^ (nanos >> 16) as u16;
    }
    u16::from_ne_bytes(id)
}

/// Whether `reply` answers the question asked as `id`.
fn answers(reply: &[u8], id: u16, question: &Question) -> bool {
    let Some(flags) = dns::flags(reply) else { return false };
    dns::id(reply) == Some(id)
        && flags & dns::QR != 0
        && flags & dns::OPCODE == 0
        && dns::question(reply).is_some_and(|q| dns::same_name(&q.labels, &question.labels) && q.kind == question.kind && q.class == question.class)
}

/// When to ask which of `servers`: each a moment after the last, and all of them again a while
/// later, until the time's up.
fn schedule(servers: &[SocketAddr]) -> Vec<(Duration, SocketAddr)> {
    let mut out = Vec::new();
    let mut round = Duration::ZERO;
    while round < ASK_WITHIN {
        for (i, server) in servers.iter().enumerate() {
            let at = round + NEXT_SERVER * i as u32;
            if at < round + AGAIN && at < ASK_WITHIN {
                out.push((at, *server));
            }
        }
        round += AGAIN;
    }
    out
}

async fn recv(socket: Option<&UdpSocket>, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
    match socket {
        Some(socket) => socket.recv_from(buf).await,
        None => std::future::pending().await,
    }
}

/// Asks `servers` `packet`, a question, and returns the first answer. An answer saying the
/// server failed is waited past, in case another does better; it's the answer if they all say so.
async fn forward(packet: &[u8], question: &Question, servers: &[SocketAddr]) -> Option<Vec<u8>> {
    let id = random_id();
    let mut query = packet.to_vec();
    dns::set_word(&mut query, 0, id);
    let v4 = match servers.iter().any(SocketAddr::is_ipv4) {
        true => UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await.ok(),
        false => None,
    };
    let v6 = match servers.iter().any(SocketAddr::is_ipv6) {
        true => UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0)).await.ok(),
        false => None,
    };
    let sends = schedule(servers);
    let start = Instant::now();
    let mut next = 0;
    let mut failed: Vec<SocketAddr> = Vec::new();
    let mut fallback = None;
    let (mut buf4, mut buf6) = (vec![0u8; 65535], vec![0u8; 65535]);
    loop {
        let send_at = sends.get(next).map(|(at, _)| start + *at);
        let (n, from, v6_reply) = tokio::select! {
            () = tokio::time::sleep_until(send_at.unwrap_or(start)), if send_at.is_some() => {
                let to = sends[next].1;
                next += 1;
                let socket = if to.is_ipv4() { v4.as_ref() } else { v6.as_ref() };
                if let Some(socket) = socket.filter(|_| !failed.contains(&to)) {
                    let _ = socket.send_to(&query, to).await;
                }
                continue;
            }
            () = tokio::time::sleep_until(start + ASK_WITHIN) => return fallback,
            got = recv(v4.as_ref(), &mut buf4) => match got {
                Ok((n, from)) => (n, from, false),
                Err(_) => continue,
            },
            got = recv(v6.as_ref(), &mut buf6) => match got {
                Ok((n, from)) => (n, from, true),
                Err(_) => continue,
            },
        };
        let from = net::canonical(from);
        let reply = if v6_reply { &buf6[..n] } else { &buf4[..n] };
        if !servers.contains(&from) || !answers(reply, id, question) {
            continue;
        }
        let flags = dns::flags(reply).unwrap_or(0);
        if flags & dns::TC != 0 {
            let until = (start + ASK_WITHIN).max(Instant::now() + TCP_WITHIN);
            match ask_tcp(&query, from, id, question, until).await {
                Some(whole) => return Some(whole),
                None => continue,
            }
        }
        match flags & dns::RCODE {
            dns::SERVFAIL | dns::REFUSED | dns::NOTIMP | dns::FORMERR => {
                fallback = Some(reply.to_vec());
                if !failed.contains(&from) {
                    failed.push(from);
                }
                if failed.len() == servers.len() {
                    return fallback;
                }
            }
            _ => return Some(reply.to_vec()),
        }
    }
}

/// Asks `server` `query` over TCP, for an answer too long for UDP.
async fn ask_tcp(query: &[u8], server: SocketAddr, id: u16, question: &Question, until: Instant) -> Option<Vec<u8>> {
    let asking = async {
        let mut stream = TcpStream::connect(server).await.ok()?;
        let mut framed = (query.len() as u16).to_be_bytes().to_vec();
        framed.extend_from_slice(query);
        stream.write_all(&framed).await.ok()?;
        let len = stream.read_u16().await.ok()? as usize;
        let mut reply = vec![0u8; len];
        stream.read_exact(&mut reply).await.ok()?;
        answers(&reply, id, question).then_some(reply)
    };
    tokio::time::timeout_at(until, asking).await.ok().flatten()
}

/// Whether a name's to be asked over mDNS: one in `.local`, or a link-local address's,
/// backwards (RFC 6762's appendix of them).
fn over_mdns(labels: &[Vec<u8>]) -> bool {
    let name = dns::lower(labels);
    let ends = |suffix: &[&str]| name.len() >= suffix.len() && name[name.len() - suffix.len()..].iter().zip(suffix).all(|(a, b)| a == b.as_bytes());
    ends(&["local"])
        || ends(&["254", "169", "in-addr", "arpa"])
        || ["8", "9", "a", "b"].iter().any(|first| ends(&[first, "e", "f", "ip6", "arpa"]))
}

/// This host's addresses on the networks it's on, or loopback's if it's on none: the
/// addresses its own name stands for.
fn own_addresses() -> (Vec<Ipv4Addr>, Vec<Ipv6Addr>) {
    let interfaces = [net::USB_IF, super::wifi::IFNAME];
    let mut v4: Vec<Ipv4Addr> = interfaces.iter().filter_map(|i| net::address(i)).collect();
    // A link-local one is no use without saying which network, as an answer can't.
    let mut v6: Vec<Ipv6Addr> = interfaces.iter().flat_map(|i| net::ipv6_addresses(i).unwrap_or_default()).filter(|a| a.segments()[0] & 0xffc0 != 0xfe80).collect();
    if v4.is_empty() && v6.is_empty() {
        v4.push(Ipv4Addr::LOCALHOST);
        if net::ipv6() {
            v6.push(Ipv6Addr::LOCALHOST);
        }
    }
    (v4, v6)
}

/// Every address this host has on the networks it's on, link-local ones too.
fn every_own_address() -> Vec<IpAddr> {
    let interfaces = [net::USB_IF, super::wifi::IFNAME];
    let v4 = interfaces.iter().filter_map(|i| net::address(i)).map(IpAddr::V4);
    let v6 = interfaces.iter().flat_map(|i| net::ipv6_addresses(i).unwrap_or_default()).map(IpAddr::V6);
    v4.chain(v6).collect()
}

/// An address's name backwards, as a reverse lookup asks: `4.3.2.1.in-addr.arpa`, or
/// `ip6.arpa` after each hex digit.
fn reverse_name(ip: IpAddr) -> Vec<Vec<u8>> {
    let mut labels: Vec<Vec<u8>> = match ip {
        IpAddr::V4(v4) => v4.octets().iter().rev().map(|o| o.to_string().into_bytes()).collect(),
        IpAddr::V6(v6) => v6.octets().iter().rev().flat_map(|o| [o & 0xf, o >> 4]).map(|n| format!("{n:x}").into_bytes()).collect(),
    };
    let suffix: &[&str] = if ip.is_ipv4() { &["in-addr", "arpa"] } else { &["ip6", "arpa"] };
    labels.extend(suffix.iter().map(|l| l.as_bytes().to_vec()));
    labels
}

/// The answer to a reverse lookup of one of `addresses`, this host's: its own name.
fn own_reverse(question: &Question, hostname: &str, addresses: &[IpAddr]) -> Option<Vec<u8>> {
    if !addresses.iter().any(|ip| dns::same_name(&question.labels, &reverse_name(*ip))) {
        return None;
    }
    let mut name = Vec::new();
    dns::encode_labels(&[hostname.as_bytes().to_vec(), b"local".to_vec()], &mut name);
    let mut out = dns::header(0, dns::QR | dns::AA, [1, 1, 0, 0]);
    question.write(&mut out);
    dns::encode_labels(&question.labels, &mut out);
    out.extend_from_slice(&dns::TYPE_PTR.to_be_bytes());
    out.extend_from_slice(&dns::CLASS_IN.to_be_bytes());
    out.extend_from_slice(&MDNS_TTL.to_be_bytes());
    out.extend_from_slice(&(name.len() as u16).to_be_bytes());
    out.extend_from_slice(&name);
    Some(out)
}

/// Whether the name asked about is this host's own, `hostname.local`.
fn is_own(question: &Question, hostname: &str) -> bool {
    dns::same_name(&question.labels, &[hostname.as_bytes().to_vec(), b"local".to_vec()])
}

/// The answer for this host's own name, these its addresses.
fn own_answer(question: &Question, (v4, v6): &(Vec<Ipv4Addr>, Vec<Ipv6Addr>)) -> Vec<u8> {
    let kind = question.kind;
    let mut records = Vec::new();
    if matches!(kind, dns::TYPE_A | dns::TYPE_ANY) {
        records.extend(v4.iter().map(|a| (dns::TYPE_A, a.octets().to_vec())));
    }
    if matches!(kind, dns::TYPE_AAAA | dns::TYPE_ANY) {
        records.extend(v6.iter().map(|a| (dns::TYPE_AAAA, a.octets().to_vec())));
    }
    let mut out = dns::header(0, dns::QR | dns::AA, [1, records.len() as u16, 0, 0]);
    question.write(&mut out);
    for (kind, data) in records {
        dns::encode_labels(&question.labels, &mut out);
        out.extend_from_slice(&kind.to_be_bytes());
        out.extend_from_slice(&dns::CLASS_IN.to_be_bytes());
        out.extend_from_slice(&MDNS_TTL.to_be_bytes());
        out.extend_from_slice(&(data.len() as u16).to_be_bytes());
        out.extend_from_slice(&data);
    }
    out
}

/// The replies mDNS's responders give to `question` on every network this host's on, as one
/// answer: the first to answer, or for a list of services (PTR), all that answer within a
/// moment. No answer is one with no records.
async fn ask_mdns(question: &Question) -> Vec<u8> {
    let id = random_id();
    let mut query = dns::header(id, 0, [1, 0, 0, 0]);
    question.write(&mut query);
    let (heard, mut hearing) = mpsc::channel::<Vec<u8>>(16);
    let mut listening = tokio::task::JoinSet::new();
    let mut sockets = Vec::new();
    for ifname in [net::USB_IF, super::wifi::IFNAME] {
        if let Some(ip) = net::address(ifname) {
            match mdns_v4(ifname, ip) {
                Ok(socket) => sockets.push((Arc::new(socket), SocketAddr::from((MDNS_GROUP, MDNS_PORT)))),
                Err(e) => log!("resolver: mDNS on {ifname}: {e}"),
            }
        }
        let index = net::interface_index(ifname);
        if net::ipv6() && net::ipv6_addresses(ifname).is_some_and(|a| !a.is_empty()) {
            match mdns_v6(ifname, index) {
                Ok(socket) => sockets.push((Arc::new(socket), SocketAddr::from(std::net::SocketAddrV6::new(MDNS_GROUP_V6, MDNS_PORT, 0, index)))),
                Err(e) => log!("resolver: mDNS over IPv6 on {ifname}: {e}"),
            }
        }
    }
    for (socket, _) in &sockets {
        let (socket, heard) = (socket.clone(), heard.clone());
        listening.spawn(async move {
            let mut buf = vec![0u8; 9000];
            loop {
                let Ok((n, _)) = socket.recv_from(&mut buf).await else { continue };
                if heard.send(buf[..n].to_vec()).await.is_err() {
                    return;
                }
            }
        });
    }
    drop(heard);
    let mut gathered = Gathered::default();
    // This host's own services, which its own responder doesn't give to a question like
    // this one: for one of its own, that's all; for a list, others' go with it.
    let name = dns::lower(&question.labels).iter().map(|l| String::from_utf8_lossy(l).into_owned()).collect::<Vec<_>>().join(".");
    if let Some(own) = super::mdns::own_services(&name, question.kind)
        && gathered.take(&own, id, question)
        && question.kind != dns::TYPE_PTR
    {
        listening.abort_all();
        return gathered.message(question);
    }
    let start = Instant::now();
    let mut asked = 0u32;
    loop {
        let again = start + MDNS_AGAIN * asked;
        tokio::select! {
            () = tokio::time::sleep_until(again), if asked < 2 && !sockets.is_empty() => {
                asked += 1;
                for (socket, group) in &sockets {
                    let _ = socket.send_to(&query, group).await;
                }
            }
            () = tokio::time::sleep_until(start + MDNS_WITHIN) => break,
            got = hearing.recv() => match got {
                Some(packet) => {
                    if gathered.take(&packet, id, question) && question.kind != dns::TYPE_PTR {
                        break;
                    }
                }
                None => break,
            },
        }
    }
    listening.abort_all();
    gathered.message(question)
}

const MDNS_PORT: u16 = 5353;
const MDNS_GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
const MDNS_GROUP_V6: Ipv6Addr = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 0xfb);

fn mdns_v4(ifname: &str, ip: Ipv4Addr) -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.bind_device(Some(ifname.as_bytes()))?;
    socket.set_multicast_if_v4(&ip)?;
    socket.set_multicast_ttl_v4(255)?;
    socket.set_nonblocking(true)?;
    socket.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)).into())?;
    UdpSocket::from_std(socket.into())
}

fn mdns_v6(ifname: &str, index: u32) -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_only_v6(true)?;
    socket.bind_device(Some(ifname.as_bytes()))?;
    socket.set_multicast_if_v6(index)?;
    socket.set_multicast_hops_v6(255)?;
    socket.set_nonblocking(true)?;
    socket.bind(&SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)).into())?;
    UdpSocket::from_std(socket.into())
}

/// Records from mDNS answers, each once, written out whole: an mDNS answer's names point
/// into it.
#[derive(Default)]
struct Gathered {
    answers: Vec<Vec<u8>>,
    additional: Vec<Vec<u8>>,
}

impl Gathered {
    /// Takes `packet`'s reply to `question`, asked as `id`; whether it had an answer.
    fn take(&mut self, packet: &[u8], id: u16, question: &Question) -> bool {
        let Some(flags) = dns::flags(packet) else { return false };
        // A responder answering a question like this one says its ID back; one answering
        // everyone, as it may, says 0.
        if flags & dns::QR == 0 || flags & dns::OPCODE != 0 || !matches!(dns::id(packet), Some(i) if i == id || i == 0) {
            return false;
        }
        let Some(records) = dns::records(packet) else { return false };
        let mut answered = false;
        for r in &records {
            let Some((name, _)) = dns::labels(packet, r.at) else { continue };
            let wanted = dns::same_name(&name, &question.labels) && (r.kind == question.kind || question.kind == dns::TYPE_ANY || r.kind == dns::TYPE_CNAME);
            let answer = match () {
                () if wanted && r.section == dns::Section::Answer => true,
                // A service offered comes with records saying where to find it and how.
                () if question.kind == dns::TYPE_PTR && !wanted => false,
                () => continue,
            };
            let Some(record) = whole_record(packet, r, &name) else { continue };
            answered |= answer;
            let list = if answer { &mut self.answers } else { &mut self.additional };
            if !list.iter().any(|kept| same_record(kept, &record)) {
                list.push(record);
            }
        }
        answered
    }

    fn message(&self, question: &Question) -> Vec<u8> {
        let mut out = dns::header(0, dns::QR | dns::AA, [1, self.answers.len() as u16, 0, self.additional.len() as u16]);
        question.write(&mut out);
        for record in self.answers.iter().chain(&self.additional) {
            out.extend_from_slice(record);
        }
        out
    }
}

/// Whether two records written out are the same but for their TTLs.
fn same_record(a: &[u8], b: &[u8]) -> bool {
    let ttl = |r: &[u8]| dns::labels(r, 0).map(|(_, end)| end + 4);
    match (ttl(a), ttl(b)) {
        (Some(x), Some(y)) => x == y && a.len() == b.len() && a[..x].eq_ignore_ascii_case(&b[..y]) && a[x + 4..] == b[y + 4..],
        _ => false,
    }
}

/// `r` of `packet` with its names written out, as an ordinary DNS answer has it: no cache
/// flush bit, and a short TTL. None for a record about nothing being there (NSEC), EDNS's,
/// and a link-local IPv6 address, which is no use without saying which network, as an
/// answer can't.
fn whole_record(packet: &[u8], r: &dns::Record, name: &[Vec<u8>]) -> Option<Vec<u8>> {
    let data = packet.get(r.data.clone())?;
    if r.kind == dns::TYPE_AAAA && data.len() == 16 && data[0] == 0xfe && data[1] & 0xc0 == 0x80 {
        return None;
    }
    let name_at = |at: usize| -> Option<Vec<u8>> {
        let mut out = Vec::new();
        dns::encode_labels(&dns::labels(packet, at)?.0, &mut out);
        Some(out)
    };
    let data = match r.kind {
        dns::TYPE_PTR | dns::TYPE_CNAME | dns::TYPE_NS => name_at(r.data.start)?,
        dns::TYPE_SRV if data.len() > 6 => [&data[..6], &name_at(r.data.start + 6)?].concat(),
        dns::TYPE_SRV | dns::TYPE_NSEC | dns::TYPE_OPT => return None,
        _ => data.to_vec(),
    };
    let mut out = Vec::new();
    dns::encode_labels(name, &mut out);
    out.extend_from_slice(&r.kind.to_be_bytes());
    out.extend_from_slice(&(r.class & 0x7fff).to_be_bytes());
    out.extend_from_slice(&r.ttl.min(MDNS_TTL).to_be_bytes());
    out.extend_from_slice(&(data.len() as u16).to_be_bytes());
    out.extend_from_slice(&data);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::dns::tests::message;

    fn labels(name: &str) -> Vec<Vec<u8>> {
        name.split('.').filter(|l| !l.is_empty()).map(|l| l.as_bytes().to_vec()).collect()
    }

    fn question(name: &str, kind: u16) -> Question {
        Question { labels: labels(name), kind, class: dns::CLASS_IN, end: 0 }
    }

    fn query(id: u16, name: &str, kind: u16) -> Vec<u8> {
        message(id, dns::RD, name, kind, &[])
    }

    /// A name server on loopback at a port of its own, answering each question with `answer`'s
    /// reply (nothing, to say nothing), over UDP and, at the same port, TCP; and how many
    /// questions it's had.
    async fn server(answer: impl Fn(&[u8], bool) -> Option<Vec<u8>> + Send + Sync + 'static) -> (u16, Arc<std::sync::atomic::AtomicUsize>) {
        slow_server(answer, Duration::ZERO).await
    }

    /// The same, answering over UDP only after `delay`.
    async fn slow_server(answer: impl Fn(&[u8], bool) -> Option<Vec<u8>> + Send + Sync + 'static, delay: Duration) -> (u16, Arc<std::sync::atomic::AtomicUsize>) {
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = udp.local_addr().unwrap().port();
        let tcp = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let answer = Arc::new(answer);
        let (a, count) = (answer.clone(), asked.clone());
        let udp = Arc::new(udp);
        tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            loop {
                let (n, from) = udp.recv_from(&mut buf).await.unwrap();
                count.fetch_add(1, Ordering::SeqCst);
                if let Some(reply) = a(&buf[..n], true) {
                    let udp = udp.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(delay).await;
                        udp.send_to(&reply, from).await.unwrap();
                    });
                }
            }
        });
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = tcp.accept().await.unwrap();
                let len = stream.read_u16().await.unwrap() as usize;
                let mut packet = vec![0u8; len];
                stream.read_exact(&mut packet).await.unwrap();
                if let Some(reply) = answer(&packet, false) {
                    stream.write_all(&(reply.len() as u16).to_be_bytes()).await.unwrap();
                    stream.write_all(&reply).await.unwrap();
                }
            }
        });
        (port, asked)
    }

    /// Says `ip` for any A question, for `ttl` seconds.
    fn says(ip: [u8; 4], ttl: u32) -> impl Fn(&[u8], bool) -> Option<Vec<u8>> + Send + Sync + 'static {
        move |q: &[u8], _| {
            let question = dns::question(q).unwrap();
            let name: Vec<String> = question.labels.iter().map(|l| String::from_utf8_lossy(l).into_owned()).collect();
            let name = name.join(".");
            Some(message(dns::id(q).unwrap(), dns::QR | dns::RD | dns::RA, &name, question.kind, &[(&name, dns::TYPE_A, ttl, &ip)]))
        }
    }

    fn stub(port: u16) -> Arc<Stub> {
        let stub = Arc::new(Stub::new(port));
        stub.set_upstreams(&[IpAddr::V4(Ipv4Addr::LOCALHOST)]);
        stub
    }

    fn address(reply: &[u8]) -> Vec<u8> {
        let records = dns::records(reply).unwrap();
        reply[records[0].data.clone()].to_vec()
    }

    #[tokio::test]
    async fn answers_come_back_as_asked_and_are_kept() {
        let (port, asked) = server(says([10, 0, 0, 1], 300)).await;
        let stub = stub(port);
        let reply = stub.answer(&query(0x1234, "Example.com", dns::TYPE_A), true).await.unwrap();
        assert_eq!(dns::id(&reply), Some(0x1234));
        assert_eq!(dns::question(&reply).unwrap().labels, labels("Example.com"));
        assert_eq!(address(&reply), [10, 0, 0, 1]);
        // The same again, in other letters, from the cache.
        let reply = stub.answer(&query(0x4321, "example.COM", dns::TYPE_A), true).await.unwrap();
        assert_eq!(dns::id(&reply), Some(0x4321));
        assert_eq!(dns::question(&reply).unwrap().labels, labels("example.COM"));
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn the_same_question_at_once_is_asked_once() {
        let (port, asked) = slow_server(says([10, 0, 0, 1], 0), Duration::from_millis(200)).await;
        let stub = stub(port);
        let all = (0..4).map(|i| {
            let stub = stub.clone();
            async move { stub.answer(&query(i, "once.example", dns::TYPE_A), true).await.unwrap() }
        });
        let replies = futures_join(all.collect()).await;
        assert!(replies.iter().all(|r| address(r) == [10, 0, 0, 1]));
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }

    async fn futures_join<F: std::future::Future<Output = Vec<u8>> + Send + 'static>(all: Vec<F>) -> Vec<Vec<u8>> {
        let handles: Vec<_> = all.into_iter().map(tokio::spawn).collect();
        let mut out = Vec::new();
        for h in handles {
            out.push(h.await.unwrap());
        }
        out
    }

    #[tokio::test]
    async fn one_that_says_nothing_is_passed_over_for_the_next() {
        let (silent, _) = server(|_, _| None).await;
        let (port, _) = server(says([10, 0, 0, 2], 60)).await;
        let servers = [SocketAddr::from(([127, 0, 0, 1], silent)), SocketAddr::from(([127, 0, 0, 1], port))];
        let started = Instant::now();
        let reply = forward(&query(1, "next.example", dns::TYPE_A), &question("next.example", dns::TYPE_A), &servers).await.unwrap();
        assert_eq!(address(&reply), [10, 0, 0, 2]);
        assert!(started.elapsed() < AGAIN, "{:?}", started.elapsed());
    }

    #[tokio::test]
    async fn a_failure_is_waited_past_and_is_the_answer_if_all_fail() {
        let fail = |q: &[u8], _| Some(message(dns::id(q).unwrap(), dns::QR | dns::SERVFAIL, "x.example", dns::TYPE_A, &[]));
        let (failing, _) = server(fail).await;
        let (port, _) = server(says([10, 0, 0, 3], 60)).await;
        let q = (query(1, "x.example", dns::TYPE_A), question("x.example", dns::TYPE_A));
        let both = [SocketAddr::from(([127, 0, 0, 1], failing)), SocketAddr::from(([127, 0, 0, 1], port))];
        assert_eq!(address(&forward(&q.0, &q.1, &both).await.unwrap()), [10, 0, 0, 3]);
        let reply = forward(&q.0, &q.1, &both[..1]).await.unwrap();
        assert_eq!(dns::flags(&reply).unwrap() & dns::RCODE, dns::SERVFAIL);
    }

    #[tokio::test]
    async fn an_answer_too_long_for_udp_is_asked_over_tcp() {
        let answer = |q: &[u8], udp: bool| {
            let id = dns::id(q).unwrap();
            Some(if udp {
                message(id, dns::QR | dns::TC, "big.example", dns::TYPE_A, &[])
            } else {
                message(id, dns::QR, "big.example", dns::TYPE_A, &[("big.example", dns::TYPE_A, 60, &[10, 0, 0, 4])])
            })
        };
        let (port, _) = server(answer).await;
        let stub = stub(port);
        let reply = stub.answer(&query(9, "big.example", dns::TYPE_A), true).await.unwrap();
        assert_eq!(address(&reply), [10, 0, 0, 4]);
    }

    #[tokio::test]
    async fn too_long_for_the_asker_says_so_and_tcp_has_it_whole() {
        let many: Vec<[u8; 4]> = (0..40).map(|i| [10, 0, 0, i]).collect();
        let answer = move |q: &[u8], _: bool| {
            let records: Vec<(&str, u16, u32, &[u8])> = many.iter().map(|ip| ("many.example", dns::TYPE_A, 60, &ip[..])).collect();
            Some(message(dns::id(q).unwrap(), dns::QR, "many.example", dns::TYPE_A, &records))
        };
        let (port, _) = server(answer).await;
        let stub = stub(port);
        let packet = query(5, "many.example", dns::TYPE_A);
        let udp = stub.answer(&packet, true).await.unwrap();
        assert_ne!(dns::flags(&udp).unwrap() & dns::TC, 0);
        // As many as fit, whole.
        assert!(udp.len() <= UDP_LEAST);
        let fit = dns::records(&udp).unwrap();
        assert!(fit.len() > 20 && fit.len() < 40, "{}", fit.len());
        assert!(fit.iter().all(|r| udp[r.data.clone()][..3] == [10, 0, 0]));
        let tcp = stub.answer(&packet, false).await.unwrap();
        assert_eq!(dns::word(&tcp, 6), Some(40));
    }

    #[tokio::test]
    async fn with_no_name_servers_it_fails_at_once() {
        let stub = Arc::new(Stub::new(PORT));
        let reply = stub.answer(&query(3, "none.example", dns::TYPE_A), true).await.unwrap();
        assert_eq!(dns::flags(&reply).unwrap() & dns::RCODE, dns::SERVFAIL);
    }

    #[test]
    fn nonsense_is_refused_or_ignored() {
        assert!(matches!(parse(&[1, 2, 3]), Err(Bad::Ignore)));
        let mut answer = query(1, "a.example", dns::TYPE_A);
        dns::set_word(&mut answer, 2, dns::QR);
        assert!(matches!(parse(&answer), Err(Bad::Ignore)));
        let mut update = query(1, "a.example", dns::TYPE_A);
        dns::set_word(&mut update, 2, 5 << 11);
        assert!(matches!(parse(&update), Err(Bad::Say(dns::NOTIMP))));
        let reply = refusal(&update, dns::NOTIMP);
        assert_eq!(dns::flags(&reply).unwrap() & dns::RCODE, dns::NOTIMP);
        assert_eq!(dns::question(&reply).unwrap().labels, labels("a.example"));
    }

    #[test]
    fn kept_answers_age_and_none_are_kept_for_less_than_nothing() {
        let mut cache = Cache::default();
        let key = Key { name: labels("a.example"), kind: dns::TYPE_A, class: dns::CLASS_IN, edns: false, dnssec: false, checking_disabled: false };
        let now = Instant::now();
        let reply = Arc::new(message(1, dns::QR, "a.example", dns::TYPE_A, &[("a.example", dns::TYPE_A, 30, &[1, 2, 3, 4])]));
        cache.put(key.clone(), &reply, now);
        let later = cache.get(&key, now + Duration::from_secs(10)).unwrap();
        assert_eq!(dns::records(&later).unwrap()[0].ttl, 20);
        assert_eq!(cache.get(&key, now + Duration::from_secs(30)), None);
        let failed = Arc::new(message(1, dns::QR | dns::SERVFAIL, "a.example", dns::TYPE_A, &[]));
        cache.put(key.clone(), &failed, now);
        assert_eq!(cache.get(&key, now), None);
    }

    #[test]
    fn there_being_nothing_is_kept_as_long_as_the_zone_says() {
        // An SOA saying 3600, its minimum 300.
        let mut soa = Vec::new();
        dns::encode_labels(&labels("ns.example"), &mut soa);
        dns::encode_labels(&labels("admin.example"), &mut soa);
        for n in [1u32, 7200, 900, 1209600, 300] {
            soa.extend_from_slice(&n.to_be_bytes());
        }
        let mut reply = message(1, dns::QR | dns::NXDOMAIN, "gone.example", dns::TYPE_A, &[("example", dns::TYPE_SOA, 3600, &soa)]);
        // As authority, not an answer.
        dns::set_word(&mut reply, 6, 0);
        dns::set_word(&mut reply, 8, 1);
        assert_eq!(lifetime(&reply), Some(300));
        assert_eq!(lifetime(&message(1, dns::QR | dns::NXDOMAIN, "gone.example", dns::TYPE_A, &[])), None);
    }

    #[test]
    fn local_names_and_link_local_addresses_go_over_mdns() {
        assert!(over_mdns(&labels("printer.local")));
        assert!(over_mdns(&labels("Printer.LOCAL")));
        assert!(over_mdns(&labels("4.3.254.169.in-addr.arpa")));
        assert!(over_mdns(&labels("1.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.8.e.f.ip6.arpa")));
        assert!(!over_mdns(&labels("example.com")));
        assert!(!over_mdns(&labels("localhost")));
        assert!(!over_mdns(&labels("4.3.2.1.in-addr.arpa")));
    }

    #[test]
    fn its_own_name_is_its_addresses() {
        let addresses = (vec![Ipv4Addr::new(192, 168, 0, 64)], vec!["2001:db8::1".parse().unwrap()]);
        assert!(is_own(&question("Dwindle.local", dns::TYPE_A), "dwindle"));
        assert!(!is_own(&question("other.local", dns::TYPE_A), "dwindle"));
        let reply = own_answer(&question("Dwindle.local", dns::TYPE_A), &addresses);
        let records = dns::records(&reply).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(&reply[records[0].data.clone()], &[192, 168, 0, 64]);
        let reply = own_answer(&question("dwindle.local", dns::TYPE_AAAA), &addresses);
        assert_eq!(dns::records(&reply).unwrap()[0].kind, dns::TYPE_AAAA);
    }

    #[test]
    fn its_own_addresses_backwards_are_its_name() {
        let ours: Vec<IpAddr> = vec!["192.168.0.64".parse().unwrap(), "fe80::36d2:70ff:fef9:bc01".parse().unwrap()];
        assert_eq!(reverse_name(ours[0]), labels("64.0.168.192.in-addr.arpa"));
        let v6 = "1.0.c.b.9.f.e.f.f.f.0.7.2.d.6.3.0.0.0.0.0.0.0.0.0.0.0.0.0.8.e.f.ip6.arpa";
        assert_eq!(reverse_name(ours[1]), labels(v6));
        for name in ["64.0.168.192.in-addr.arpa", v6] {
            let reply = own_reverse(&question(name, dns::TYPE_PTR), "dwindle", &ours).unwrap();
            let records = dns::records(&reply).unwrap();
            assert_eq!(dns::labels(&reply, records[0].data.start).unwrap().0, labels("dwindle.local"));
        }
        assert_eq!(own_reverse(&question("65.0.168.192.in-addr.arpa", dns::TYPE_PTR), "dwindle", &ours), None);
    }

    #[test]
    fn mdns_answers_are_written_out_whole_once_each() {
        let q = question("printer.local", dns::TYPE_A);
        // A responder's answer: the cache flush bit set, a long TTL, the name a pointer.
        let mut packet = message(7, dns::QR | dns::AA, "printer.local", dns::TYPE_A, &[("printer.local", dns::TYPE_A, 120, &[192, 168, 0, 9])]);
        let records = dns::records(&packet).unwrap();
        dns::set_word(&mut packet, records[0].ttl_at - 2, dns::CLASS_IN | 0x8000);
        let mut gathered = Gathered::default();
        assert!(gathered.take(&packet, 7, &q));
        assert!(gathered.take(&packet, 7, &q));
        // Another's ID, or something else, isn't.
        assert!(!gathered.take(&packet, 8, &q));
        assert!(!gathered.take(&message(7, dns::QR, "other.local", dns::TYPE_A, &[("other.local", dns::TYPE_A, 120, &[1, 1, 1, 1])]), 7, &q));
        let reply = gathered.message(&q);
        let records = dns::records(&reply).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!((records[0].class, records[0].ttl), (dns::CLASS_IN, MDNS_TTL));
        // A link-local IPv6 address isn't, and nor is one that's only that.
        let v6 = question("printer.local", dns::TYPE_AAAA);
        let link_local: Ipv6Addr = "fe80::1".parse().unwrap();
        let global: Ipv6Addr = "2001:db8::9".parse().unwrap();
        let packet = message(7, dns::QR, "printer.local", dns::TYPE_AAAA, &[("printer.local", dns::TYPE_AAAA, 120, &link_local.octets()), ("printer.local", dns::TYPE_AAAA, 120, &global.octets())]);
        let mut v6_gathered = Gathered::default();
        assert!(v6_gathered.take(&packet, 7, &v6));
        assert_eq!(dns::records(&v6_gathered.message(&v6)).unwrap().len(), 1);
        let only = message(7, dns::QR, "printer.local", dns::TYPE_AAAA, &[("printer.local", dns::TYPE_AAAA, 120, &link_local.octets())]);
        assert!(!Gathered::default().take(&only, 7, &v6));
        assert_eq!(&reply[records[0].data.clone()], &[192, 168, 0, 9]);
    }

    #[test]
    fn a_list_of_whats_on_offer_keeps_where_to_find_each() {
        let q = question("_ipp._tcp.local", dns::TYPE_PTR);
        let mut target = Vec::new();
        dns::encode_labels(&labels("Office Printer._ipp._tcp.local"), &mut target);
        let mut srv = vec![0, 0, 0, 0, 2, 119];
        dns::encode_labels(&labels("printer.local"), &mut srv);
        let packet = message(0, dns::QR | dns::AA, "_ipp._tcp.local", dns::TYPE_PTR, &[("_ipp._tcp.local", dns::TYPE_PTR, 4500, &target), ("Office Printer._ipp._tcp.local", dns::TYPE_SRV, 120, &srv)]);
        let mut gathered = Gathered::default();
        assert!(gathered.take(&packet, 99, &q));
        let reply = gathered.message(&q);
        assert_eq!((dns::word(&reply, 6), dns::word(&reply, 10)), (Some(1), Some(1)));
        let records = dns::records(&reply).unwrap();
        assert_eq!(dns::labels(&reply, records[0].data.start).unwrap().0, labels("Office Printer._ipp._tcp.local"));
        assert_eq!(dns::labels(&reply, records[1].data.start + 6).unwrap().0, labels("printer.local"));
    }
}

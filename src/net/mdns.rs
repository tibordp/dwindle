//! Multicast DNS, the responder's side (RFC 6762): answers for
//! `<hostname>.local` on each interface with that interface's own addresses, so
//! `ssh dwindle.local` works over Wi-Fi and USB alike. There's a responder per
//! interface, which runs again whenever its [`State`] changes, and says so.
//!
//! It's on IPv4 and, where the kernel has it and the interface has an address, IPv6 too,
//! answering on either with A and AAAA records alike: an asker on one is as likely to want
//! the other.
//!
//! It also answers for the services [`advertise`]d, as DNS-SD has it (RFC 6763).
//!
//! There's no probing for a name someone else on the network has.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::Mutex;
use std::time::Duration;

use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;

use super::dns::decode_name;
use crate::changes::{self, Change};
use crate::log;
use crate::net;

const PORT: u16 = 5353;
const GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
const GROUP_V6: Ipv6Addr = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 0xfb);

const TYPE_A: u16 = 1;
const TYPE_PTR: u16 = 12;
const TYPE_TXT: u16 = 16;
const TYPE_AAAA: u16 = 28;
const TYPE_SRV: u16 = 33;
const TYPE_NSEC: u16 = 47;
const TYPE_ANY: u16 = 255;
const CLASS_IN: u16 = 1;
/// In a question, that a unicast answer will do; in an answer, that this
/// record replaces the asker's cached ones.
const TOP_BIT: u16 = 0x8000;
const FLAGS_ANSWER: u16 = 0x8400;
/// How long a record may be kept, in seconds, as the RFC suggests for one
/// tied to a host name.
const TTL: u32 = 120;
/// For an asker that isn't mDNS proper, as the RFC asks.
const LEGACY_TTL: u32 = 10;

/// Where everything's advertised to be found: the list every service gets asked for.
const SERVICES_NAME: &str = "_services._dns-sd._udp.local";

/// Something on offer, on this host.
#[derive(Clone, Debug, PartialEq)]
pub struct Service {
    /// Its name, as people see it. A dot in this wouldn't survive.
    pub instance: String,
    /// Like `_ipp._tcp`.
    pub kind: &'static str,
    /// Others it can be asked for as, like `_universal`.
    pub subtypes: &'static [&'static str],
    pub port: u16,
    /// `key=value` lines.
    pub txt: Vec<String>,
}

static SERVICES: Mutex<Vec<Service>> = Mutex::new(Vec::new());

fn services() -> Vec<Service> {
    SERVICES.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Offers this until the returned [`Advertised`] goes away.
pub fn advertise(service: Service) -> Advertised {
    SERVICES.lock().unwrap_or_else(|e| e.into_inner()).push(service.clone());
    changes::notify(Change::Services);
    Advertised(service)
}

pub struct Advertised(Service);

impl Drop for Advertised {
    fn drop(&mut self) {
        let mut list = SERVICES.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(at) = list.iter().position(|s| *s == self.0) {
            list.remove(at);
        }
        drop(list);
        changes::notify(Change::Services);
    }
}

/// A host's addresses on an interface: either kind, or both.
#[derive(Clone, Debug, Default, PartialEq)]
struct Addresses {
    v4: Option<Ipv4Addr>,
    v6: Vec<Ipv6Addr>,
}

impl Addresses {
    /// Writes an A or AAAA record for each, and says how many.
    fn records(&self, out: &mut Vec<u8>, hostname: &str) -> u16 {
        let name = encode_name(hostname);
        if let Some(v4) = self.v4 {
            record(out, &name, TYPE_A, CLASS_IN | TOP_BIT, TTL, &v4.octets());
        }
        for v6 in &self.v6 {
            record(out, &name, TYPE_AAAA, CLASS_IN | TOP_BIT, TTL, &v6.octets());
        }
        self.v4.is_some() as u16 + self.v6.len() as u16
    }
}

impl std::fmt::Display for Addresses {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let all: Vec<String> = self.v4.iter().map(|a| a.to_string()).chain(self.v6.iter().map(|a| a.to_string())).collect();
        write!(f, "{}", all.join(", "))
    }
}

/// The state a responder depends on; it starts again when this changes.
#[derive(Clone, PartialEq)]
pub struct State {
    addresses: Addresses,
    /// Reloading USB makes a new `usb0` with the same address, which the old
    /// socket knows nothing of.
    interface: u32,
    hostname: String,
    services: Vec<Service>,
}

/// The state a responder on `ifname` would answer from, if it has an address of either kind.
pub fn state(ifname: &str) -> Option<State> {
    let addresses = Addresses { v4: net::address(ifname), v6: net::ipv6_addresses(ifname).unwrap_or_default() };
    (addresses.v4.is_some() || !addresses.v6.is_empty())
        .then(|| State { addresses, interface: net::interface_index(ifname), hostname: net::hostname(), services: services() })
}

/// Answers on `ifname`, for as long as `state` is true of it.
pub async fn serve(ifname: &'static str, state: State) -> std::io::Result<()> {
    let v4 = state.addresses.v4.map(|ip| open(ifname, ip)).transpose()?;
    let v6 = if state.addresses.v6.is_empty() {
        None
    } else {
        match open_v6(ifname, state.interface) {
            Ok(socket) => Some(socket),
            // Without it, IPv4's still worth answering on, with both kinds of address.
            Err(e) if v4.is_some() => {
                log!("mdns: IPv6 on {ifname}: {e}");
                None
            }
            Err(e) => return Err(e),
        }
    };
    log!("mdns: {}.local is {} on {ifname}", state.hostname, state.addresses);
    answer(v4.as_ref(), v6.as_ref(), state.interface, &state).await
}

fn open_v6(ifname: &str, interface: u32) -> std::io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_only_v6(true)?;
    socket.set_reuse_address(true)?;
    socket.set_nonblocking(true)?;
    socket.bind_device(Some(ifname.as_bytes()))?;
    socket.bind(&SocketAddrV6::new(Ipv6Addr::UNSPECIFIED, PORT, 0, 0).into())?;
    socket.join_multicast_v6(&GROUP_V6, interface)?;
    socket.set_multicast_if_v6(interface)?;
    socket.set_multicast_loop_v6(false)?;
    socket.set_multicast_hops_v6(255)?;
    UdpSocket::from_std(socket.into())
}

fn open(ifname: &str, ip: Ipv4Addr) -> std::io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    socket.set_nonblocking(true)?;
    socket.bind_device(Some(ifname.as_bytes()))?;
    socket.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, PORT).into())?;
    socket.join_multicast_v4(&GROUP, &ip)?;
    socket.set_multicast_if_v4(&ip)?;
    socket.set_multicast_loop_v4(false)?;
    socket.set_multicast_ttl_v4(255)?;
    UdpSocket::from_std(socket.into())
}

/// Announces the name and the services on offer, as an address changing or the name itself
/// needs, then answers questions, on IPv4, IPv6 or both, each on the one it came in on.
async fn answer(v4: Option<&UdpSocket>, v6: Option<&UdpSocket>, interface: u32, state: &State) -> std::io::Result<()> {
    let groups = [
        v4.map(|socket| (socket, SocketAddr::V4(SocketAddrV4::new(GROUP, PORT)))),
        v6.map(|socket| (socket, SocketAddr::V6(SocketAddrV6::new(GROUP_V6, PORT, 0, interface)))),
    ];
    let groups: Vec<(&UdpSocket, SocketAddr)> = groups.into_iter().flatten().collect();
    let hostname = state.hostname.as_str();
    let announcement = announcement(state);
    for (socket, group) in &groups {
        socket.send_to(&announcement, group).await?;
    }
    let mut again = Box::pin(tokio::time::sleep(Duration::from_secs(1)));
    let mut announced = false;
    let (mut buf4, mut buf6) = ([0u8; 1500], [0u8; 1500]);
    let never = || std::future::pending::<std::io::Result<(usize, SocketAddr)>>();
    loop {
        let (packet, from, which) = tokio::select! {
            () = &mut again, if !announced => {
                announced = true;
                for (socket, group) in &groups {
                    socket.send_to(&announcement, group).await?;
                }
                continue;
            }
            got = async { match v4 { Some(s) => s.recv_from(&mut buf4).await, None => never().await } } => {
                let (n, from) = got?;
                (&buf4[..n], from, 0)
            }
            got = async { match v6 { Some(s) => s.recv_from(&mut buf6).await, None => never().await } } => {
                let (n, from) = got?;
                (&buf6[..n], from, 1)
            }
        };
        let Some((socket, group)) = groups.iter().find(|(_, g)| g.is_ipv6() == (which == 1)) else { continue };
        if let Some(reply) = respond(packet, hostname, &state.addresses, &state.services, from.port()) {
            let to = if reply.unicast { from } else { *group };
            socket.send_to(&reply.packet, to).await?;
        }
    }
}

struct Reply {
    packet: Vec<u8>,
    /// To the asker alone, not to everyone.
    unicast: bool,
}

/// `hostname.local` as DNS writes a name.
fn encode_name(hostname: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(hostname.len() + 8);
    for label in [hostname, "local"] {
        out.push(label.len() as u8);
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0);
    out
}

fn record(out: &mut Vec<u8>, name: &[u8], kind: u16, class: u16, ttl: u32, data: &[u8]) {
    out.extend_from_slice(name);
    out.extend_from_slice(&kind.to_be_bytes());
    out.extend_from_slice(&class.to_be_bytes());
    out.extend_from_slice(&ttl.to_be_bytes());
    out.extend_from_slice(&(data.len() as u16).to_be_bytes());
    out.extend_from_slice(data);
}

fn header(id: u16, questions: u16, answers: u16) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    for field in [id, FLAGS_ANSWER, questions, answers, 0, 0] {
        out.extend_from_slice(&field.to_be_bytes());
    }
    out
}

/// `name` with `.local` already in it, as DNS writes a name.
fn encode_full_name(labels: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    for label in labels {
        out.push(label.len().min(63) as u8);
        out.extend_from_slice(&label.as_bytes()[..label.len().min(63)]);
    }
    out.push(0);
    out
}

impl Service {
    /// The labels of `_ipp._tcp`, with `.local` after them.
    fn kind_labels(&self) -> Vec<&str> {
        self.kind.split('.').chain(["local"]).collect()
    }

    fn kind_name(&self) -> String {
        format!("{}.local", self.kind)
    }

    fn instance_name(&self) -> String {
        format!("{}.{}.local", self.instance.to_ascii_lowercase(), self.kind)
    }

    fn encoded_instance(&self) -> Vec<u8> {
        let mut labels = vec![self.instance.as_str()];
        labels.extend(self.kind_labels());
        encode_full_name(&labels)
    }

    fn ptr(&self, out: &mut Vec<u8>, name: &[u8]) {
        record(out, name, TYPE_PTR, CLASS_IN, TTL, &self.encoded_instance());
    }

    fn srv(&self, out: &mut Vec<u8>, hostname: &str) {
        let mut data = vec![0, 0, 0, 0];
        data.extend_from_slice(&self.port.to_be_bytes());
        data.extend_from_slice(&encode_name(hostname));
        record(out, &self.encoded_instance(), TYPE_SRV, CLASS_IN | TOP_BIT, TTL, &data);
    }

    fn txt(&self, out: &mut Vec<u8>) {
        let mut data = Vec::new();
        for line in &self.txt {
            data.push(line.len().min(255) as u8);
            data.extend_from_slice(&line.as_bytes()[..line.len().min(255)]);
        }
        if data.is_empty() {
            data.push(0);
        }
        record(out, &self.encoded_instance(), TYPE_TXT, CLASS_IN | TOP_BIT, TTL, &data);
    }
}

/// A message with these many records in the answers, and these many more after them.
fn message(answers: u16, additional: u16, records: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + records.len());
    for field in [0, FLAGS_ANSWER, 0, answers, 0, additional] {
        out.extend_from_slice(&field.to_be_bytes());
    }
    out.extend_from_slice(records);
    out
}

/// A message saying all there is to say, unasked.
fn announcement(state: &State) -> Vec<u8> {
    let mut records = Vec::new();
    let mut count = state.addresses.records(&mut records, &state.hostname);
    for service in &state.services {
        service.ptr(&mut records, &encode_full_name(&service.kind_labels()));
        service.srv(&mut records, &state.hostname);
        service.txt(&mut records);
        count += 3;
    }
    message(count, 0, &records)
}

/// The records a question about `name` gets from the services on offer: answers, and the
/// records the asker will want next, each with how many records.
#[derive(Default)]
struct ServiceAnswers {
    answers: Vec<u8>,
    answered: u16,
    extra: Vec<u8>,
    extras: u16,
}

impl ServiceAnswers {
    fn look(&mut self, name: &str, kind: u16, hostname: &str, addresses: &Addresses, services: &[Service]) {
        for service in services {
            let as_subtype = |subtype: &&str| name == format!("{}._sub.{}", subtype.to_ascii_lowercase(), service.kind_name());
            if matches!(kind, TYPE_PTR | TYPE_ANY) && name == SERVICES_NAME {
                let kind_name = encode_full_name(&service.kind_labels());
                record(&mut self.answers, &encode_full_name(&["_services", "_dns-sd", "_udp", "local"]), TYPE_PTR, CLASS_IN, TTL, &kind_name);
                self.answered += 1;
            } else if matches!(kind, TYPE_PTR | TYPE_ANY) && (name == service.kind_name() || service.subtypes.iter().any(|s| as_subtype(&s))) {
                let mut labels: Vec<&str> = Vec::new();
                if let Some(subtype) = service.subtypes.iter().find(|s| as_subtype(s)) {
                    labels.extend([*subtype, "_sub"]);
                }
                labels.extend(service.kind_labels());
                service.ptr(&mut self.answers, &encode_full_name(&labels));
                self.answered += 1;
                service.srv(&mut self.extra, hostname);
                service.txt(&mut self.extra);
                self.extras += 2 + addresses.records(&mut self.extra, hostname);
            } else if name == service.instance_name() {
                if matches!(kind, TYPE_SRV | TYPE_ANY) {
                    service.srv(&mut self.answers, hostname);
                    self.answered += 1;
                    self.extras += addresses.records(&mut self.extra, hostname);
                }
                if matches!(kind, TYPE_TXT | TYPE_ANY) {
                    service.txt(&mut self.answers);
                    self.answered += 1;
                }
            }
        }
    }
}

/// The services this host has on offer that answer `name` (in lower case, with dots) asked as
/// `kind`, as its responder would say it to mDNS proper; for the stub resolver, whose
/// questions its responder doesn't answer.
pub fn own_services(name: &str, kind: u16) -> Option<Vec<u8>> {
    let interfaces = [super::wifi::IFNAME, net::USB_IF];
    let addresses = Addresses {
        v4: interfaces.iter().find_map(|i| net::address(i)),
        v6: interfaces.iter().flat_map(|i| net::ipv6_addresses(i).unwrap_or_default()).collect(),
    };
    let mut found = ServiceAnswers::default();
    found.look(name, kind, &net::hostname(), &addresses, &services());
    (found.answered > 0).then(|| message(found.answered, found.extras, &[found.answers, found.extra].concat()))
}

/// A message with the name's addresses, of the kind asked for, with those of the
/// other kind after them: an asker for one tends to want the other next.
fn address_records(hostname: &str, addresses: &Addresses, kind: u16) -> Vec<u8> {
    let asked = match kind {
        TYPE_A => Addresses { v4: addresses.v4, v6: Vec::new() },
        TYPE_AAAA => Addresses { v4: None, v6: addresses.v6.clone() },
        _ => addresses.clone(),
    };
    let rest = Addresses { v4: addresses.v4.filter(|_| asked.v4.is_none()), v6: if asked.v6.is_empty() { addresses.v6.clone() } else { Vec::new() } };
    let mut records = Vec::new();
    let answers = asked.records(&mut records, hostname);
    let extras = rest.records(&mut records, hostname);
    let mut out = header(0, 0, answers);
    out[10..12].copy_from_slice(&extras.to_be_bytes());
    out.extend_from_slice(&records);
    out
}

/// A message saying that the name has an address only of the other kind (RFC 6762 6.1):
/// otherwise an asker for both waits on the one there isn't.
fn only_record(hostname: &str, addresses: &Addresses) -> Vec<u8> {
    let name = encode_name(hostname);
    let mut data = name.clone();
    // Window 0, then a bitmap: type 1 is A, type 28 is AAAA.
    if addresses.v4.is_some() {
        data.extend_from_slice(&[0, 1, 0x40]);
    } else {
        data.extend_from_slice(&[0, 4, 0, 0, 0, 0x08]);
    }
    let mut out = header(0, 0, 1);
    record(&mut out, &name, TYPE_NSEC, CLASS_IN | TOP_BIT, TTL, &data);
    out
}

/// The answer to a message, if it's a question about this name or the services on offer. `port`
/// is where it came from: an asker not on the mDNS port is an ordinary DNS client or a
/// one-shot query, which gets its question echoed and is answered directly.
fn respond(packet: &[u8], hostname: &str, addresses: &Addresses, services: &[Service], port: u16) -> Option<Reply> {
    let word = |at: usize| Some(u16::from_be_bytes([*packet.get(at)?, *packet.get(at + 1)?]));
    let id = word(0)?;
    // A question, of the standard kind.
    if word(2)? & 0xf800 != 0 {
        return None;
    }
    let wanted = format!("{}.local", hostname.to_ascii_lowercase());
    let legacy = port != PORT;
    let mut found = ServiceAnswers::default();
    let mut all_unicast = true;
    // For a one-shot asker, the first question about something on offer, to echo.
    let mut echo: Option<&[u8]> = None;
    let mut at = 12;
    for _ in 0..word(4)? {
        let start = at;
        let (name, after) = decode_name(packet, at)?;
        let (kind, class) = (word(after)?, word(after + 2)?);
        at = after + 4;
        if class & !TOP_BIT != CLASS_IN {
            continue;
        }
        // Something on offer.
        if name != wanted {
            let before = found.answered;
            found.look(&name, kind, hostname, addresses, services);
            all_unicast &= class & TOP_BIT != 0;
            if legacy && found.answered > before && echo.is_none() {
                echo = packet.get(start..at);
            }
            continue;
        }
        let unicast = legacy || class & TOP_BIT != 0;
        let have = match kind {
            TYPE_A => addresses.v4.is_some(),
            TYPE_AAAA => !addresses.v6.is_empty(),
            TYPE_ANY => true,
            _ => continue,
        };
        let packet = match () {
            () if legacy && have => legacy_answer(id, hostname, addresses, kind),
            () if legacy => continue,
            () if have => address_records(hostname, addresses, kind),
            () => only_record(hostname, addresses),
        };
        return Some(Reply { packet, unicast });
    }
    if found.answered == 0 {
        return None;
    }
    let records = [found.answers, found.extra].concat();
    if let Some(question) = echo {
        // A one-shot asker on a port of its own (RFC 6762 6.7): its question back, and the
        // records as ordinary DNS has them, to it alone.
        let mut packet = header(id, 1, found.answered);
        packet[10..12].copy_from_slice(&found.extras.to_be_bytes());
        packet.extend_from_slice(question);
        packet.extend_from_slice(&legacy_records(&records)?);
        return Some(Reply { packet, unicast: true });
    }
    Some(Reply { packet: message(found.answered, found.extras, &records), unicast: all_unicast })
}

/// `records` as written here, with names in full, made fit for an ordinary DNS client: no
/// cache-flush bit, and kept no longer than [`LEGACY_TTL`].
fn legacy_records(records: &[u8]) -> Option<Vec<u8>> {
    let mut out = records.to_vec();
    let mut at = 0;
    while at < out.len() {
        // The name: labels to a zero, never pointers, as these records are written.
        while *out.get(at)? != 0 {
            at += 1 + *out.get(at)? as usize;
        }
        at += 1;
        let class = u16::from_be_bytes([*out.get(at + 2)?, *out.get(at + 3)?]) & !TOP_BIT;
        out[at + 2..at + 4].copy_from_slice(&class.to_be_bytes());
        out[at + 4..at + 8].copy_from_slice(&LEGACY_TTL.to_be_bytes());
        let length = u16::from_be_bytes([*out.get(at + 8)?, *out.get(at + 9)?]) as usize;
        at += 10 + length;
    }
    (at == out.len()).then_some(out)
}

/// For an ordinary DNS client: its question back, and the addresses of the kind it asked for,
/// as ordinary DNS records.
fn legacy_answer(id: u16, hostname: &str, addresses: &Addresses, kind: u16) -> Vec<u8> {
    let name = encode_name(hostname);
    let v4 = addresses.v4.filter(|_| kind != TYPE_AAAA);
    let v6: &[Ipv6Addr] = if kind == TYPE_A { &[] } else { &addresses.v6 };
    let mut out = header(id, 1, v4.is_some() as u16 + v6.len() as u16);
    out.extend_from_slice(&name);
    out.extend_from_slice(&kind.to_be_bytes());
    out.extend_from_slice(&CLASS_IN.to_be_bytes());
    if let Some(v4) = v4 {
        record(&mut out, &name, TYPE_A, CLASS_IN, LEGACY_TTL, &v4.octets());
    }
    for a in v6 {
        record(&mut out, &name, TYPE_AAAA, CLASS_IN, LEGACY_TTL, &a.octets());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const IP: Ipv4Addr = Ipv4Addr::new(192, 168, 0, 64);

    fn query(name: &str, kind: u16, class: u16) -> Vec<u8> {
        let mut out = Vec::new();
        for field in [0x1234u16, 0, 1, 0, 0, 0] {
            out.extend_from_slice(&field.to_be_bytes());
        }
        for label in name.split('.') {
            out.push(label.len() as u8);
            out.extend_from_slice(label.as_bytes());
        }
        out.push(0);
        out.extend_from_slice(&kind.to_be_bytes());
        out.extend_from_slice(&class.to_be_bytes());
        out
    }

    fn v4() -> Addresses {
        Addresses { v4: Some(IP), v6: Vec::new() }
    }

    fn both() -> Addresses {
        Addresses { v4: Some(IP), v6: vec!["fe80::2fc:8bff:fed2:2552".parse().unwrap()] }
    }

    fn ask(packet: &[u8]) -> Option<Reply> {
        respond(packet, "dwindle", &v4(), &[], PORT)
    }

    fn printer() -> Service {
        Service { instance: "Dwindle".into(), kind: "_ipp._tcp", subtypes: &["_universal"], port: 631, txt: vec!["rp=ipp/print".into(), "pdl=image/urf".into()] }
    }

    fn ask_printer(packet: &[u8]) -> Option<Reply> {
        respond(packet, "dwindle", &v4(), &[printer()], PORT)
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn asked_for_the_kind_of_service_it_says_all_about_it() {
        for name in ["_ipp._tcp.local", "_universal._sub._ipp._tcp.local", "_IPP._tcp.LOCAL"] {
            let reply = ask_printer(&query(name, TYPE_PTR, CLASS_IN)).unwrap();
            let p = reply.packet;
            assert_eq!(p[6..8], [0, 1], "{name}: an answer");
            assert_eq!(p[10..12], [0, 3], "{name}: SRV, TXT, A after it");
            assert!(contains(&p, b"\x07Dwindle\x04_ipp\x04_tcp\x05local\0"), "{name}");
            assert!(contains(&p, b"\x0crp=ipp/print"), "{name}");
            assert!(contains(&p, &[0, 0, 0, 0, 2, 0x77]), "{name}: priority, weight, port 631");
        }
    }

    #[test]
    fn a_one_shot_asker_gets_the_service_back_as_ordinary_dns() {
        let reply = respond(&query("_ipp._tcp.local", TYPE_PTR, CLASS_IN), "dwindle", &v4(), &[printer()], 40_000).unwrap();
        let p = reply.packet;
        assert!(reply.unicast);
        assert_eq!(p[0..2], [0x12, 0x34], "the asker's id");
        assert_eq!((&p[4..6], &p[6..8], &p[10..12]), (&[0u8, 1][..], &[0u8, 1][..], &[0u8, 3][..]), "its question, the PTR, then SRV, TXT and A");
        assert!(contains(&p, b"\x04_ipp\x04_tcp\x05local\0\0\x0c\0\x01"), "the question echoed");
        assert!(contains(&p, &[0, 0, 0, 0, 2, 0x77]), "the port");
        // No record keeps the cache-flush bit or more than ten seconds.
        assert!(!contains(&p, &[0x80, 0x01, 0, 0, 0, 120]), "{p:?}");
        assert!(contains(&p, &[0, 0x21, 0, 0x01, 0, 0, 0, 10]), "SRV, class IN, ten seconds");
    }

    #[test]
    fn asked_by_its_own_name_it_says_where_and_what() {
        let srv = ask_printer(&query("dwindle._ipp._tcp.local", TYPE_SRV, CLASS_IN)).unwrap().packet;
        assert_eq!(srv[6..8], [0, 1]);
        let txt = ask_printer(&query("Dwindle._ipp._tcp.local", TYPE_TXT, CLASS_IN)).unwrap().packet;
        assert!(contains(&txt, b"\x0dpdl=image/urf"));
    }

    #[test]
    fn asked_what_there_is_it_names_the_kinds() {
        let p = ask_printer(&query(SERVICES_NAME, TYPE_PTR, CLASS_IN)).unwrap().packet;
        assert!(contains(&p, b"\x04_ipp\x04_tcp\x05local\0"));
    }

    #[test]
    fn with_nothing_on_offer_or_not_asked_for_it_stays_quiet() {
        assert!(ask(&query("_ipp._tcp.local", TYPE_PTR, CLASS_IN)).is_none());
        assert!(ask_printer(&query("_http._tcp.local", TYPE_PTR, CLASS_IN)).is_none());
    }

    #[test]
    fn several_questions_get_all_their_answers_and_a_unicast_one_only_if_all_are() {
        let mut p = query("_ipp._tcp.local", TYPE_PTR, CLASS_IN);
        p[5] = 2;
        for label in ["_ipp", "_tcp", "local"] {
            p.push(label.len() as u8);
            p.extend_from_slice(label.as_bytes());
        }
        p.push(0);
        p.extend_from_slice(&TYPE_PTR.to_be_bytes());
        p.extend_from_slice(&(CLASS_IN | TOP_BIT).to_be_bytes());
        let reply = ask_printer(&p).unwrap();
        assert_eq!(reply.packet[6..8], [0, 2]);
        assert!(!reply.unicast);
    }

    #[test]
    fn nonsense_about_a_service_does_not_upset_it_either() {
        let good = query("_universal._sub._ipp._tcp.local", TYPE_PTR, CLASS_IN);
        for n in 0..good.len() {
            let _ = ask_printer(&good[..n]);
        }
    }

    #[test]
    fn the_announcement_counts_what_it_holds() {
        let state = State { addresses: v4(), interface: 1, hostname: "dwindle".into(), services: vec![printer()] };
        assert_eq!(announcement(&state)[6..8], [0, 4]);
        let state = State { addresses: both(), ..state };
        assert_eq!(announcement(&state)[6..8], [0, 5]);
    }

    #[test]
    fn asked_for_the_address_it_tells_everyone() {
        let reply = ask(&query("dwindle.local", TYPE_A, CLASS_IN)).unwrap();
        assert!(!reply.unicast);
        let p = reply.packet;
        assert_eq!(p[..12], [0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0]);
        let name = encode_name("dwindle");
        assert_eq!(p[12..12 + name.len()], name);
        let rest = &p[12 + name.len()..];
        // A, in class IN with the cache flush bit, for 120 s, four bytes.
        assert_eq!(rest, [0, 1, 0x80, 1, 0, 0, 0, 120, 0, 4, 192, 168, 0, 64]);
    }

    #[test]
    fn a_name_is_matched_whatever_its_case() {
        assert!(ask(&query("DWINDLE.Local", TYPE_A, CLASS_IN)).is_some());
        assert!(respond(&query("dwindle.local", TYPE_A, CLASS_IN), "DWINDLE", &v4(), &[], PORT).is_some());
    }

    #[test]
    fn other_names_and_other_questions_get_nothing() {
        assert!(ask(&query("other.local", TYPE_A, CLASS_IN)).is_none());
        assert!(ask(&query("dwindle.lan", TYPE_A, CLASS_IN)).is_none());
        assert!(ask(&query("dwindle.local", 16, CLASS_IN)).is_none(), "TXT");
        assert!(ask(&query("dwindle.local", TYPE_A, 3)).is_none(), "another class");
    }

    #[test]
    fn asked_for_a_unicast_answer_it_gives_one() {
        assert!(ask(&query("dwindle.local", TYPE_A, CLASS_IN | TOP_BIT)).unwrap().unicast);
    }

    #[test]
    fn asked_for_ipv6_it_gives_it_and_ipv4_after_it() {
        let p = respond(&query("dwindle.local", TYPE_AAAA, CLASS_IN), "dwindle", &both(), &[], PORT).unwrap().packet;
        assert_eq!(p[6..8], [0, 1], "an AAAA");
        assert_eq!(p[10..12], [0, 1], "an A after it");
        assert!(contains(&p, &[0, 28, 0x80, 1]));
        assert!(contains(&p, &both().v6[0].octets()));
        assert!(contains(&p, &IP.octets()));
    }

    #[test]
    fn with_only_ipv6_asked_for_ipv4_it_says_there_is_none() {
        let only = Addresses { v4: None, v6: both().v6 };
        let p = respond(&query("dwindle.local", TYPE_A, CLASS_IN), "dwindle", &only, &[], PORT).unwrap().packet;
        let name = encode_name("dwindle");
        let rest = &p[12 + name.len()..];
        assert_eq!(rest[..2], TYPE_NSEC.to_be_bytes());
        assert_eq!(rest[rest.len() - 6..], [0, 4, 0, 0, 0, 0x08], "only AAAA");
    }

    #[test]
    fn an_ordinary_dns_client_asking_for_ipv6_gets_it() {
        let p = respond(&query("dwindle.local", TYPE_AAAA, CLASS_IN), "dwindle", &both(), &[], 40000).unwrap().packet;
        assert_eq!(p[4..8], [0, 1, 0, 1]);
        assert_eq!(p[p.len() - 16..], both().v6[0].octets());
        assert!(respond(&query("dwindle.local", TYPE_AAAA, CLASS_IN), "dwindle", &v4(), &[], 40000).is_none());
    }

    #[test]
    fn asked_for_ipv6_it_says_there_is_none() {
        let p = ask(&query("dwindle.local", TYPE_AAAA, CLASS_IN)).unwrap().packet;
        let name = encode_name("dwindle");
        let rest = &p[12 + name.len()..];
        assert_eq!(rest[..2], TYPE_NSEC.to_be_bytes());
        assert_eq!(rest[rest.len() - 3..], [0, 1, 0x40], "only A");
    }

    #[test]
    fn an_answer_is_not_a_question() {
        assert!(ask(&address_records("dwindle", &v4(), TYPE_A)).is_none());
    }

    #[test]
    fn an_ordinary_dns_client_gets_its_question_back_and_a_direct_answer() {
        let reply = respond(&query("dwindle.local", TYPE_A, CLASS_IN), "dwindle", &v4(), &[], 40000).unwrap();
        assert!(reply.unicast);
        let p = reply.packet;
        assert_eq!(p[..2], [0x12, 0x34], "its id");
        assert_eq!(p[4..8], [0, 1, 0, 1], "a question, an answer");
        assert_eq!(p[p.len() - 4..], [192, 168, 0, 64]);
        assert_eq!(p[p.len() - 10..p.len() - 6], LEGACY_TTL.to_be_bytes());
    }

    #[test]
    fn a_later_question_and_a_compressed_name_count_too() {
        // Two questions: one about something else, then this name with
        // "local" pointing back into the first.
        let mut p = query("other.local", TYPE_A, CLASS_IN);
        p[5] = 2;
        let local = 12 + 1 + "other".len();
        p.push(7);
        p.extend_from_slice(b"dwindle");
        p.extend_from_slice(&[0xc0, local as u8]);
        p.extend_from_slice(&[0, 1, 0, 1]);
        assert!(ask(&p).is_some());
    }

    #[test]
    fn nonsense_does_not_upset_it() {
        let good = query("dwindle.local", TYPE_A, CLASS_IN);
        for n in 0..good.len() {
            let _ = ask(&good[..n]);
        }
        // A pointer to itself, and a question count there's no room for.
        let mut looped = query("dwindle.local", TYPE_A, CLASS_IN);
        looped[12] = 0xc0;
        looped[13] = 12;
        assert!(ask(&looped).is_none());
        let mut many = query("x", TYPE_A, CLASS_IN);
        many[4] = 0xff;
        many[5] = 0xff;
        assert!(ask(&many).is_none());
    }
}

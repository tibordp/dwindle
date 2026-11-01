//! Multicast DNS, the responder's side (RFC 6762): answers for
//! `<hostname>.local` on each interface with that interface's own address, so
//! `ssh dwindle.local` works over Wi-Fi and USB alike. A responder per interface
//! starts again whenever its address or the hostname changes, and says so.
//!
//! It only answers for the address. There's no probing for a name someone else
//! on the network has, and no service records.

use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::Duration;

use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;
use tokio::sync::broadcast::error::RecvError;

use crate::changes;
use crate::log;
use crate::net;

const PORT: u16 = 5353;
const GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);

const TYPE_A: u16 = 1;
const TYPE_AAAA: u16 = 28;
const TYPE_NSEC: u16 = 47;
const TYPE_ANY: u16 = 255;
const CLASS_IN: u16 = 1;
/// In a question, that a unicast answer will do; in an answer, that this
/// record replaces what the asker has cached.
const TOP_BIT: u16 = 0x8000;
const FLAGS_ANSWER: u16 = 0x8400;
/// How long a record may be kept, in seconds, as the RFC suggests for one
/// tied to a host name.
const TTL: u32 = 120;
/// For an asker that isn't mDNS proper, as the RFC asks.
const LEGACY_TTL: u32 = 10;

/// Answers on every interface there is or will be, for as long as it runs.
pub async fn serve() {
    for ifname in [net::USB_IF, net::wifi::IFNAME] {
        tokio::spawn(serve_on(ifname));
    }
}

/// What a responder depends on; it starts again when this changes.
#[derive(PartialEq)]
struct State {
    /// The address, and the interface it's on: reloading USB makes a new
    /// `usb0` with the same address, which the old socket knows nothing of.
    address: Option<(Ipv4Addr, u32)>,
    hostname: String,
}

fn state(ifname: &str) -> State {
    State { address: net::address(ifname).map(|ip| (ip, net::interface_index(ifname))), hostname: net::hostname() }
}

async fn serve_on(ifname: &'static str) {
    let mut changes = changes::subscribe();
    loop {
        let now = state(ifname);
        if let Some((ip, _)) = now.address {
            match open(ifname, ip) {
                Ok(socket) => {
                    log!("mdns: {}.local is {ip} on {ifname}", now.hostname);
                    tokio::select! {
                        result = answer(&socket, &now.hostname, ip) => {
                            if let Err(e) = result {
                                log!("mdns: {ifname}: {e}");
                            }
                        }
                        () = changed(&mut changes, ifname, &now) => continue,
                    }
                }
                Err(e) => log!("mdns: {ifname}: {e}"),
            }
        }
        changed(&mut changes, ifname, &now).await;
    }
}

/// Returns once what the responder depends on is no longer `from`.
async fn changed(changes: &mut tokio::sync::broadcast::Receiver<changes::Change>, ifname: &str, from: &State) {
    loop {
        match changes.recv().await {
            Ok(_) | Err(RecvError::Lagged(_)) => {}
            Err(RecvError::Closed) => std::future::pending().await,
        }
        if state(ifname) != *from {
            return;
        }
    }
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

/// Announces the name, as an address changing or the name itself needs, then
/// answers questions.
async fn answer(socket: &UdpSocket, hostname: &str, ip: Ipv4Addr) -> std::io::Result<()> {
    let group = SocketAddrV4::new(GROUP, PORT);
    let announcement = address_record(hostname, ip);
    socket.send_to(&announcement, group).await?;
    let mut again = Box::pin(tokio::time::sleep(Duration::from_secs(1)));
    let mut announced = false;
    let mut buf = [0u8; 1500];
    loop {
        let (n, from) = tokio::select! {
            () = &mut again, if !announced => {
                announced = true;
                socket.send_to(&announcement, group).await?;
                continue;
            }
            got = socket.recv_from(&mut buf) => got?,
        };
        if let Some(reply) = respond(&buf[..n], hostname, ip, from.port()) {
            if reply.unicast {
                socket.send_to(&reply.packet, from).await?;
            } else {
                socket.send_to(&reply.packet, group).await?;
            }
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

/// A name at `at`, in lower case with dots, and where what follows it starts.
fn decode_name(packet: &[u8], mut at: usize) -> Option<(String, usize)> {
    let mut name = String::new();
    let mut end = None;
    // A pointer only goes backwards, unless it's malformed: this ends that.
    for _ in 0..128 {
        let len = *packet.get(at)? as usize;
        match len & 0xc0 {
            0xc0 => {
                let pointer = ((len & 0x3f) << 8) | *packet.get(at + 1)? as usize;
                end.get_or_insert(at + 2);
                at = pointer;
            }
            0 if len == 0 => return Some((name, end.unwrap_or(at + 1))),
            0 => {
                let label = packet.get(at + 1..at + 1 + len)?;
                if !name.is_empty() {
                    name.push('.');
                }
                name.push_str(&String::from_utf8_lossy(label).to_ascii_lowercase());
                at += 1 + len;
            }
            _ => return None,
        }
    }
    None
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

/// A message saying that this is the name's address.
fn address_record(hostname: &str, ip: Ipv4Addr) -> Vec<u8> {
    let mut out = header(0, 0, 1);
    record(&mut out, &encode_name(hostname), TYPE_A, CLASS_IN | TOP_BIT, TTL, &ip.octets());
    out
}

/// A message saying that the name has an address of the kind asked for only
/// in IPv4 (RFC 6762 6.1): otherwise an asker for both waits on the other.
fn no_ipv6_record(hostname: &str) -> Vec<u8> {
    let name = encode_name(hostname);
    let mut data = name.clone();
    // Window 0, one byte of bitmap: only type 1, A.
    data.extend_from_slice(&[0, 1, 0x40]);
    let mut out = header(0, 0, 1);
    record(&mut out, &name, TYPE_NSEC, CLASS_IN | TOP_BIT, TTL, &data);
    out
}

/// The answer to a message, if it's a question about this name. `port` is where
/// it came from: an asker not on the mDNS port is an ordinary DNS client, who
/// gets its question echoed and is answered directly.
fn respond(packet: &[u8], hostname: &str, ip: Ipv4Addr, port: u16) -> Option<Reply> {
    let word = |at: usize| Some(u16::from_be_bytes([*packet.get(at)?, *packet.get(at + 1)?]));
    let id = word(0)?;
    // A question, of the standard kind.
    if word(2)? & 0xf800 != 0 {
        return None;
    }
    let wanted = format!("{}.local", hostname.to_ascii_lowercase());
    let mut at = 12;
    for _ in 0..word(4)? {
        let (name, after) = decode_name(packet, at)?;
        let (kind, class) = (word(after)?, word(after + 2)?);
        at = after + 4;
        if name != wanted || class & !TOP_BIT != CLASS_IN {
            continue;
        }
        let legacy = port != PORT;
        let unicast = legacy || class & TOP_BIT != 0;
        let packet = match kind {
            TYPE_A | TYPE_ANY if legacy => {
                let name = encode_name(hostname);
                let mut out = header(id, 1, 1);
                out.extend_from_slice(&name);
                out.extend_from_slice(&TYPE_A.to_be_bytes());
                out.extend_from_slice(&CLASS_IN.to_be_bytes());
                record(&mut out, &name, TYPE_A, CLASS_IN, LEGACY_TTL, &ip.octets());
                out
            }
            TYPE_A | TYPE_ANY => address_record(hostname, ip),
            TYPE_AAAA if !legacy => no_ipv6_record(hostname),
            _ => continue,
        };
        return Some(Reply { packet, unicast });
    }
    None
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

    fn ask(packet: &[u8]) -> Option<Reply> {
        respond(packet, "dwindle", IP, PORT)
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
        assert!(respond(&query("dwindle.local", TYPE_A, CLASS_IN), "DWINDLE", IP, PORT).is_some());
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
    fn asked_for_ipv6_it_says_there_is_none() {
        let p = ask(&query("dwindle.local", TYPE_AAAA, CLASS_IN)).unwrap().packet;
        let name = encode_name("dwindle");
        let rest = &p[12 + name.len()..];
        assert_eq!(rest[..2], TYPE_NSEC.to_be_bytes());
        assert_eq!(rest[rest.len() - 3..], [0, 1, 0x40], "only A");
    }

    #[test]
    fn an_answer_is_not_a_question() {
        assert!(ask(&address_record("dwindle", IP)).is_none());
    }

    #[test]
    fn an_ordinary_dns_client_gets_its_question_back_and_a_direct_answer() {
        let reply = respond(&query("dwindle.local", TYPE_A, CLASS_IN), "dwindle", IP, 40000).unwrap();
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

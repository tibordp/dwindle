//! `dwindle:services`: being found by other devices on the local network, and finding them,
//! with DNS-SD over multicast DNS.
//!
//! An app is advertised as a service of its own kind, `_dwindle-NAME._tcp` for an app called
//! NAME, under the device's name, for as long as it holds the [`Advertised`] that
//! [`advertise`] returns: the system's mDNS responder answers for it. Finding others is a
//! one-shot question from the app's own socket, which every responder answers directly.

#[cfg(feature = "services")]
use std::io;
#[cfg(feature = "services")]
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
#[cfg(feature = "services")]
use std::time::Duration;

use crate::client::{Handle, client};

pub const NAME: &str = "dwindle:services@0.1";
/// `(HandleId, u16, Vec<String>) -> ()`, told: advertise the app on this port, with these
/// `key=value` lines, until the handle is released.
pub const ADVERTISE: u16 = 0;

/// The kind of service app `app` is advertised as.
pub fn kind_of(app: &str) -> String {
    format!("_dwindle-{app}._tcp")
}

/// While this lives, the app is advertised.
#[must_use = "the app stops being advertised as soon as this is dropped"]
pub struct Advertised {
    _handle: Handle,
}

/// Advertises the app, on `port` of this device, with `txt`'s `key=value` lines.
pub fn advertise(port: u16, txt: Vec<String>) -> Advertised {
    let handle = client().handle();
    client().tell(NAME, ADVERTISE, &(handle.id(), port, txt));
    Advertised { _handle: handle }
}

#[cfg(feature = "services")]
/// A device that offers a kind of service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// The device's name.
    pub instance: String,
    pub address: SocketAddr,
    pub txt: Vec<String>,
}

#[cfg(feature = "services")]
const GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
#[cfg(feature = "services")]
const PORT: u16 = 5353;
#[cfg(feature = "services")]
const TYPE_A: u16 = 1;
#[cfg(feature = "services")]
const TYPE_PTR: u16 = 12;
#[cfg(feature = "services")]
const TYPE_TXT: u16 = 16;
#[cfg(feature = "services")]
const TYPE_SRV: u16 = 33;

/// The devices on the local network that offer `kind`, such as `_dwindle-chess._tcp`, as they
/// answer within `within`.
#[cfg(feature = "services")]
pub async fn browse(kind: &str, within: Duration) -> io::Result<Vec<Found>> {
    let socket = tokio::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
    let question = query(&format!("{kind}.local"));
    socket.send_to(&question, (GROUP, PORT)).await?;
    let mut found: Vec<Found> = Vec::new();
    let mut buf = [0u8; 1500];
    let end = tokio::time::Instant::now() + within;
    // Asked again halfway, as a packet over Wi-Fi can go astray.
    let mut again = Some(tokio::time::Instant::now() + within / 2);
    loop {
        let wake = again.map_or(end, |a| a.min(end));
        match tokio::time::timeout_at(wake, socket.recv_from(&mut buf)).await {
            Ok(got) => {
                let (n, from) = got?;
                for one in answers(&buf[..n], kind, from.ip()) {
                    if !found.iter().any(|f| f.instance == one.instance) {
                        found.push(one);
                    }
                }
            }
            Err(_) if again.is_some_and(|a| tokio::time::Instant::now() >= a) => {
                again = None;
                socket.send_to(&question, (GROUP, PORT)).await?;
            }
            Err(_) if tokio::time::Instant::now() >= end => return Ok(found),
            Err(_) => {}
        }
    }
}

#[cfg(feature = "services")]
/// A one-shot question for `name`'s PTR records.
fn query(name: &str) -> Vec<u8> {
    let mut out = vec![0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    for label in name.split('.') {
        out.push(label.len() as u8);
        out.extend_from_slice(label.as_bytes());
    }
    out.extend_from_slice(&[0, 0, TYPE_PTR as u8, 0, 1]);
    out
}

#[cfg(feature = "services")]
/// A name at `at`, following pointers, and where the rest of the packet starts.
fn name(packet: &[u8], mut at: usize) -> Option<(String, usize)> {
    let mut labels = Vec::new();
    let mut end = None;
    for _ in 0..64 {
        let len = *packet.get(at)? as usize;
        if len == 0 {
            return Some((labels.join("."), end.unwrap_or(at + 1)));
        }
        if len & 0xc0 == 0xc0 {
            end.get_or_insert(at + 2);
            at = ((len & 0x3f) << 8) | *packet.get(at + 1)? as usize;
            continue;
        }
        labels.push(String::from_utf8_lossy(packet.get(at + 1..at + 1 + len)?).into_owned());
        at += 1 + len;
    }
    None
}

#[cfg(feature = "services")]
/// The answers in a reply from `from` about `kind`: each instance, where it is, and its lines.
fn answers(packet: &[u8], kind: &str, from: IpAddr) -> Vec<Found> {
    let word = |at: usize| packet.get(at..at + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
    let (Some(flags), Some(questions)) = (word(2), word(4)) else { return Vec::new() };
    if flags & 0x8000 == 0 {
        return Vec::new();
    }
    let records = (2..=5).filter_map(|i| word(2 * i)).skip(1).map(usize::from).sum::<usize>();
    let mut at = 12;
    for _ in 0..questions {
        let Some((_, after)) = name(packet, at) else { return Vec::new() };
        at = after + 4;
    }
    let kind_name = format!("{kind}.local").to_ascii_lowercase();
    let (mut instances, mut srv, mut txt, mut hosts) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for _ in 0..records {
        let Some((owner, after)) = name(packet, at) else { break };
        let (Some(kind), Some(length)) = (word(after), word(after + 8)) else { break };
        let data = after + 10;
        let Some(bytes) = packet.get(data..data + length as usize) else { break };
        match kind {
            TYPE_PTR if owner.eq_ignore_ascii_case(&kind_name) => {
                if let Some((instance, _)) = name(packet, data) {
                    instances.push(instance);
                }
            }
            TYPE_SRV if bytes.len() > 6 => {
                if let Some((target, _)) = name(packet, data + 6) {
                    srv.push((owner.to_ascii_lowercase(), u16::from_be_bytes([bytes[4], bytes[5]]), target.to_ascii_lowercase()));
                }
            }
            TYPE_TXT => {
                let mut lines = Vec::new();
                let mut i = 0;
                while let Some(&n) = bytes.get(i) {
                    if let Some(line) = bytes.get(i + 1..i + 1 + n as usize).filter(|l| !l.is_empty()) {
                        lines.push(String::from_utf8_lossy(line).into_owned());
                    }
                    i += 1 + n as usize;
                }
                txt.push((owner.to_ascii_lowercase(), lines));
            }
            TYPE_A if bytes.len() == 4 => hosts.push((owner.to_ascii_lowercase(), Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3]))),
            _ => {}
        }
        at = data + length as usize;
    }
    instances
        .into_iter()
        .filter_map(|instance| {
            let key = instance.to_ascii_lowercase();
            let (_, port, target) = srv.iter().find(|(owner, ..)| *owner == key)?;
            let ip = hosts.iter().find(|(host, _)| host == target).map_or(from, |(_, ip)| IpAddr::V4(*ip));
            let lines = txt.iter().find(|(owner, _)| *owner == key).map(|(_, l)| l.clone()).unwrap_or_default();
            // The instance's own label, before the kind.
            let shown = instance.strip_suffix(&format!(".{kind}.local")).unwrap_or(&instance).to_owned();
            Some(Found { instance: shown, address: SocketAddr::new(ip, *port), txt: lines })
        })
        .collect()
}

#[cfg(all(test, feature = "services"))]
mod tests {
    use super::*;

    /// The reply dwindle's responder sends a one-shot asker about a chess game on another Kindle,
    /// with the instance written out and the host's name after a pointer back into it.
    fn reply() -> Vec<u8> {
        let mut p = vec![0, 1, 0x84, 0, 0, 1, 0, 1, 0, 0, 0, 3];
        let kind_at = p.len() as u16;
        p.extend_from_slice(b"\x0e_dwindle-chess\x04_tcp\x05local\x00\x00\x0c\x00\x01");
        // The PTR, owned by the kind (a pointer to the question), pointing at the instance.
        p.extend_from_slice(&[0xc0 | (kind_at >> 8) as u8, kind_at as u8, 0, 12, 0, 1, 0, 0, 0, 10]);
        let instance = b"\x0ddwindle-black\xc0\x0c";
        p.extend_from_slice(&(instance.len() as u16).to_be_bytes());
        let instance_at = p.len() as u16;
        p.extend_from_slice(instance);
        // The SRV: port 40000, on dwindle-black.local.
        let host = b"\x0ddwindle-black\x05local\x00";
        p.extend_from_slice(&[0xc0 | (instance_at >> 8) as u8, instance_at as u8, 0, 33, 0, 1, 0, 0, 0, 10]);
        p.extend_from_slice(&((6 + host.len()) as u16).to_be_bytes());
        p.extend_from_slice(&[0, 0, 0, 0, 0x9c, 0x40]);
        let host_at = p.len() as u16;
        p.extend_from_slice(host);
        // The TXT, and the host's address.
        p.extend_from_slice(&[0xc0 | (instance_at >> 8) as u8, instance_at as u8, 0, 16, 0, 1, 0, 0, 0, 10, 0, 6, 5]);
        p.extend_from_slice(b"v=1.0");
        p.extend_from_slice(&[0xc0 | (host_at >> 8) as u8, host_at as u8, 0, 1, 0, 1, 0, 0, 0, 10, 0, 4, 192, 168, 0, 70]);
        p
    }

    #[test]
    fn a_reply_says_who_offers_the_kind_and_where() {
        let from = IpAddr::V4(Ipv4Addr::new(192, 168, 0, 99));
        let found = answers(&reply(), "_dwindle-chess._tcp", from);
        assert_eq!(found, [Found { instance: "dwindle-black".into(), address: "192.168.0.70:40000".parse().unwrap(), txt: vec!["v=1.0".into()] }]);
        assert!(answers(&reply(), "_dwindle-sudoku._tcp", from).is_empty(), "another kind");
        assert!(answers(&query("_dwindle-chess._tcp.local"), "_dwindle-chess._tcp", from).is_empty(), "a question");
    }

    #[test]
    fn a_question_asks_for_the_kind_once() {
        let q = query("_dwindle-chess._tcp.local");
        assert_eq!(&q[4..6], &[0, 1]);
        assert_eq!(name(&q, 12), Some(("_dwindle-chess._tcp.local".into(), q.len() - 4)));
    }
}

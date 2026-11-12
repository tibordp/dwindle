//! DHCP, both halves: the [`server`] for the host on the USB cable and the
//! [`client`] that gets dwindle an address on Wi-Fi. This is the message
//! they share, as RFC 2131 lays it out, with the options either side uses.

pub mod client;
pub mod server;

use std::io;
use std::net::{Ipv4Addr, SocketAddr};

use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;

const SERVER_PORT: u16 = 67;
const CLIENT_PORT: u16 = 68;

const MAGIC: [u8; 4] = [99, 130, 83, 99];
const BOOTREQUEST: u8 = 1;
const BOOTREPLY: u8 = 2;
/// Replies broadcast: the client has no address to unicast to yet.
const BROADCAST: u16 = 0x8000;
/// The length BOOTP relays expect at least; shorter ones are padded.
const MIN_LEN: usize = 300;

const DISCOVER: u8 = 1;
const OFFER: u8 = 2;
const REQUEST: u8 = 3;
const ACK: u8 = 5;
const NAK: u8 = 6;

// Options.
const PAD: u8 = 0;
const SUBNET_MASK: u8 = 1;
const ROUTER: u8 = 3;
const DNS: u8 = 6;
const HOSTNAME: u8 = 12;
const REQUESTED_IP: u8 = 50;
const LEASE_TIME: u8 = 51;
const MESSAGE_TYPE: u8 = 53;
const SERVER_ID: u8 = 54;
const PARAMETERS: u8 = 55;
const CLIENT_ID: u8 = 61;
const END: u8 = 255;

/// A DHCP message: the fixed header, and the options dwindle reads or
/// writes. Others are skipped when reading.
#[derive(Clone, Debug, Default, PartialEq)]
struct Message {
    op: u8,
    xid: u32,
    flags: u16,
    ciaddr: Option<Ipv4Addr>,
    yiaddr: Option<Ipv4Addr>,
    siaddr: Option<Ipv4Addr>,
    /// The client's hardware address, as an Ethernet MAC.
    chaddr: [u8; 6],
    kind: u8,
    requested: Option<Ipv4Addr>,
    server: Option<Ipv4Addr>,
    mask: Option<Ipv4Addr>,
    router: Option<Ipv4Addr>,
    dns: Vec<Ipv4Addr>,
    lease_secs: Option<u32>,
    hostname: Option<Vec<u8>>,
    client_id: Option<Vec<u8>>,
    /// Options asked for.
    parameters: Vec<u8>,
}

fn addr(v: &[u8]) -> Option<Ipv4Addr> {
    let b: [u8; 4] = v.get(..4)?.try_into().ok()?;
    Some(Ipv4Addr::from(b)).filter(|a| !a.is_unspecified())
}

impl Message {
    fn encode(&self) -> Vec<u8> {
        let mut p = vec![0u8; 240];
        p[0] = self.op;
        p[1] = 1; // Ethernet
        p[2] = 6;
        p[4..8].copy_from_slice(&self.xid.to_be_bytes());
        p[10..12].copy_from_slice(&self.flags.to_be_bytes());
        for (at, a) in [(12, self.ciaddr), (16, self.yiaddr), (20, self.siaddr)] {
            p[at..at + 4].copy_from_slice(&a.unwrap_or(Ipv4Addr::UNSPECIFIED).octets());
        }
        p[28..34].copy_from_slice(&self.chaddr);
        p[236..240].copy_from_slice(&MAGIC);
        let mut option = |code: u8, value: &[u8]| {
            p.push(code);
            p.push(value.len() as u8);
            p.extend_from_slice(value);
        };
        option(MESSAGE_TYPE, &[self.kind]);
        for (code, a) in [(SERVER_ID, self.server), (REQUESTED_IP, self.requested), (SUBNET_MASK, self.mask), (ROUTER, self.router)] {
            if let Some(a) = a {
                option(code, &a.octets());
            }
        }
        if !self.dns.is_empty() {
            option(DNS, &self.dns.iter().flat_map(|a| a.octets()).collect::<Vec<_>>());
        }
        if let Some(secs) = self.lease_secs {
            option(LEASE_TIME, &secs.to_be_bytes());
        }
        for (code, v) in [(CLIENT_ID, &self.client_id), (HOSTNAME, &self.hostname)] {
            if let Some(v) = v {
                option(code, v);
            }
        }
        if !self.parameters.is_empty() {
            option(PARAMETERS, &self.parameters);
        }
        p.push(END);
        p.resize(p.len().max(MIN_LEN), 0);
        p
    }

    /// `None` for anything that isn't a DHCP message.
    fn decode(p: &[u8]) -> Option<Message> {
        if p.len() < 240 || p[236..240] != MAGIC {
            return None;
        }
        let mut m = Message {
            op: p[0],
            xid: u32::from_be_bytes(p[4..8].try_into().ok()?),
            flags: u16::from_be_bytes(p[10..12].try_into().ok()?),
            ciaddr: addr(&p[12..16]),
            yiaddr: addr(&p[16..20]),
            siaddr: addr(&p[20..24]),
            chaddr: p[28..34].try_into().ok()?,
            ..Message::default()
        };
        let mut opts = &p[240..];
        while let [code, rest @ ..] = opts {
            match *code {
                PAD => opts = rest,
                END => break,
                _ => {
                    let [len, rest @ ..] = rest else { break };
                    let v = rest.get(..*len as usize)?;
                    match *code {
                        MESSAGE_TYPE => m.kind = *v.first()?,
                        SERVER_ID => m.server = addr(v),
                        REQUESTED_IP => m.requested = addr(v),
                        SUBNET_MASK => m.mask = addr(v),
                        ROUTER => m.router = addr(v),
                        DNS => m.dns = v.chunks_exact(4).filter_map(addr).collect(),
                        LEASE_TIME => m.lease_secs = Some(u32::from_be_bytes(v.get(..4)?.try_into().ok()?)),
                        HOSTNAME => m.hostname = Some(v.to_vec()),
                        CLIENT_ID => m.client_id = Some(v.to_vec()),
                        PARAMETERS => m.parameters = v.to_vec(),
                        _ => {}
                    }
                    opts = &rest[v.len()..];
                }
            }
        }
        (m.kind != 0).then_some(m)
    }
}

/// A UDP socket on `port` of `ifname` alone, for broadcasts.
fn socket(ifname: &str, port: u16) -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    socket.set_broadcast(true)?;
    socket.bind_device(Some(ifname.as_bytes()))?;
    socket.set_nonblocking(true)?;
    socket.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)).into())?;
    UdpSocket::from_std(socket.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::{HOST_IP, KINDLE_IP, NETMASK};

    const MAC: [u8; 6] = [2, 0, 0, 0, 0, 1];

    /// The client's message through the server, and its answer read back
    /// the way the client reads it.
    fn ask(m: &Message) -> Option<Message> {
        server::respond(&m.encode()).and_then(|r| client::accept(&r, m.xid, &MAC))
    }

    #[test]
    fn messages_read_back_as_written() {
        let m = client::message(REQUEST, 7, &MAC, Some(HOST_IP), Some(KINDLE_IP));
        assert_eq!(Message::decode(&m.encode()), Some(m));
        assert_eq!(Message::decode(&[0; 300]), None);
    }

    #[test]
    fn the_client_gets_its_address_from_the_server() {
        let offer = ask(&client::message(DISCOVER, 1, &MAC, None, None)).unwrap();
        assert_eq!((offer.kind, offer.yiaddr, offer.server), (OFFER, Some(HOST_IP), Some(KINDLE_IP)));
        let ack = ask(&client::message(REQUEST, 2, &MAC, offer.yiaddr, offer.server)).unwrap();
        assert_eq!((ack.kind, ack.mask, ack.router), (ACK, Some(NETMASK), None));
        let lease = client::lease(ack, KINDLE_IP);
        assert_eq!((lease.ip, lease.duration.as_secs()), (HOST_IP, 24 * 3600));
    }

    #[test]
    fn the_server_refuses_any_other_address() {
        let nak = ask(&client::message(REQUEST, 3, &MAC, Some(Ipv4Addr::new(10, 0, 0, 9)), None)).unwrap();
        assert_eq!((nak.kind, nak.yiaddr), (NAK, None));
        // Someone else's transaction, or a reply to another client, is ignored.
        let reply = server::respond(&client::message(DISCOVER, 4, &MAC, None, None).encode()).unwrap();
        assert!(client::accept(&reply, 5, &MAC).is_none());
        assert!(client::accept(&reply, 4, &[9; 6]).is_none());
    }
}

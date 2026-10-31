//! A DHCP client, the other half of [`crate::net::dhcpd`]: discover, request,
//! and renew by requesting the same address again.

use std::io;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use socket2::{Domain, Protocol, Socket, Type};

use crate::sys::rng;

const MAGIC: [u8; 4] = [99, 130, 83, 99];
const DISCOVER: u8 = 1;
const OFFER: u8 = 2;
const REQUEST: u8 = 3;
const ACK: u8 = 5;
const NAK: u8 = 6;

const HOSTNAME: &[u8] = b"dwindle";

#[derive(Clone, Debug)]
pub struct Lease {
    pub ip: Ipv4Addr,
    pub mask: Ipv4Addr,
    pub router: Option<Ipv4Addr>,
    pub dns: Vec<Ipv4Addr>,
    pub server: Ipv4Addr,
    pub duration: Duration,
}

impl Lease {
    /// When to renew: halfway through, as RFC 2131's T1.
    pub fn renew_after(&self) -> Duration {
        self.duration / 2
    }
}

struct Reply {
    kind: u8,
    yiaddr: Ipv4Addr,
    server: Option<Ipv4Addr>,
    mask: Option<Ipv4Addr>,
    router: Option<Ipv4Addr>,
    dns: Vec<Ipv4Addr>,
    lease: Option<u32>,
}

fn open(ifname: &str) -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    socket.set_broadcast(true)?;
    socket.bind_device(Some(ifname.as_bytes()))?;
    socket.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, 68)).into())?;
    Ok(socket.into())
}

fn packet(kind: u8, xid: u32, mac: &[u8; 6], requested: Option<Ipv4Addr>, server: Option<Ipv4Addr>) -> Vec<u8> {
    let mut p = vec![0u8; 240];
    p[0] = 1; // BOOTREQUEST
    p[1] = 1; // Ethernet
    p[2] = 6;
    p[4..8].copy_from_slice(&xid.to_be_bytes());
    p[10] = 0x80; // replies broadcast: there is no address to unicast to yet
    p[28..34].copy_from_slice(mac);
    p[236..240].copy_from_slice(&MAGIC);
    p.extend_from_slice(&[53, 1, kind]);
    p.extend_from_slice(&[61, 7, 1]);
    p.extend_from_slice(mac);
    p.extend_from_slice(&[12, HOSTNAME.len() as u8]);
    p.extend_from_slice(HOSTNAME);
    if let Some(ip) = requested {
        p.extend_from_slice(&[50, 4]);
        p.extend_from_slice(&ip.octets());
    }
    if let Some(ip) = server {
        p.extend_from_slice(&[54, 4]);
        p.extend_from_slice(&ip.octets());
    }
    p.extend_from_slice(&[55, 4, 1, 3, 6, 51]);
    p.push(255);
    p
}

fn addr(v: &[u8]) -> Option<Ipv4Addr> {
    let b: [u8; 4] = v.get(..4)?.try_into().ok()?;
    Some(Ipv4Addr::from(b))
}

fn parse(p: &[u8], xid: u32, mac: &[u8; 6]) -> Option<Reply> {
    if p.len() < 240 || p[0] != 2 || p[4..8] != xid.to_be_bytes() || p[28..34] != *mac || p[236..240] != MAGIC {
        return None;
    }
    let mut r = Reply { kind: 0, yiaddr: addr(&p[16..20])?, server: None, mask: None, router: None, dns: Vec::new(), lease: None };
    let mut opts = &p[240..];
    while let [code, rest @ ..] = opts {
        match *code {
            0 => opts = rest,
            255 => break,
            _ => {
                let [len, rest @ ..] = rest else { break };
                let v = rest.get(..*len as usize)?;
                match *code {
                    53 => r.kind = *v.first()?,
                    54 => r.server = addr(v),
                    1 => r.mask = addr(v),
                    3 => r.router = addr(v),
                    6 => r.dns = v.chunks_exact(4).filter_map(addr).collect(),
                    51 => r.lease = Some(u32::from_be_bytes(v.get(..4)?.try_into().ok()?)),
                    _ => {}
                }
                opts = &rest[*len as usize..];
            }
        }
    }
    Some(r)
}

/// Sends `out` and waits for a reply of one of `kinds`, resending a few
/// times.
fn exchange(socket: &UdpSocket, out: &[u8], xid: u32, mac: &[u8; 6], kinds: &[u8]) -> io::Result<Reply> {
    let mut buf = [0u8; 1500];
    for attempt in 0..4 {
        socket.send_to(out, (Ipv4Addr::BROADCAST, 67))?;
        let deadline = Instant::now() + Duration::from_secs(2 << attempt.min(2));
        while let Some(left) = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) {
            socket.set_read_timeout(Some(left))?;
            let n = match socket.recv(&mut buf) {
                Ok(n) => n,
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => break,
                Err(e) => return Err(e),
            };
            if let Some(reply) = parse(&buf[..n], xid, mac).filter(|r| kinds.contains(&r.kind)) {
                return Ok(reply);
            }
        }
    }
    Err(io::Error::new(io::ErrorKind::TimedOut, "no DHCP reply"))
}

fn xid() -> u32 {
    let mut b = [0u8; 4];
    let _ = rng::read_urandom(&mut b);
    u32::from_ne_bytes(b)
}

fn lease(reply: Reply, server: Ipv4Addr) -> Lease {
    Lease {
        ip: reply.yiaddr,
        mask: reply.mask.unwrap_or(Ipv4Addr::new(255, 255, 255, 0)),
        router: reply.router,
        dns: reply.dns,
        server,
        duration: Duration::from_secs(reply.lease.unwrap_or(3600).max(60) as u64),
    }
}

/// Gets a lease on `ifname`, asking for `previous` first if there was one.
pub fn acquire(ifname: &str, mac: &[u8; 6], previous: Option<Ipv4Addr>) -> io::Result<Lease> {
    let socket = open(ifname)?;
    if let Some(ip) = previous {
        // INIT-REBOOT: ask straight for the old address.
        let xid = xid();
        if let Ok(reply) = exchange(&socket, &packet(REQUEST, xid, mac, Some(ip), None), xid, mac, &[ACK, NAK]) {
            if reply.kind == ACK {
                let server = reply.server.unwrap_or(Ipv4Addr::UNSPECIFIED);
                return Ok(lease(reply, server));
            }
        }
    }
    let xid = xid();
    let offer = exchange(&socket, &packet(DISCOVER, xid, mac, None, None), xid, mac, &[OFFER])?;
    let server = offer.server.ok_or_else(|| io::Error::other("offer without a server id"))?;
    let reply = exchange(&socket, &packet(REQUEST, xid, mac, Some(offer.yiaddr), Some(server)), xid, mac, &[ACK, NAK])?;
    if reply.kind == NAK {
        return Err(io::Error::other(format!("{server} refused {}", offer.yiaddr)));
    }
    Ok(lease(reply, server))
}

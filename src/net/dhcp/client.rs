//! A DHCP client: discover, request, and renew by requesting the same
//! address again.

use std::io;
use std::net::Ipv4Addr;
use std::time::Duration;

use tokio::net::UdpSocket;

use super::{
    ACK, BOOTREPLY, BOOTREQUEST, BROADCAST, CLIENT_PORT, DISCOVER, DNS, LEASE_TIME, Message, NAK, OFFER, REQUEST, ROUTER,
    SERVER_PORT, SUBNET_MASK, socket,
};
use crate::sys::rng;


#[derive(Clone, Debug)]
pub struct Lease {
    pub ip: Ipv4Addr,
    pub mask: Ipv4Addr,
    pub router: Option<Ipv4Addr>,
    pub dns: Vec<Ipv4Addr>,
    pub server: Ipv4Addr,
    pub duration: Duration,
    /// Not from DHCP at all, but the network's fixed address: it never runs out.
    pub fixed: bool,
}

impl Lease {
    /// When to renew: halfway through, as RFC 2131's T1.
    pub fn renew_after(&self) -> Duration {
        self.duration / 2
    }
}

/// A message from a client with `mac`.
pub(super) fn message(kind: u8, xid: u32, mac: &[u8; 6], requested: Option<Ipv4Addr>, server: Option<Ipv4Addr>) -> Message {
    let mut client_id = vec![1]; // Ethernet
    client_id.extend_from_slice(mac);
    Message {
        op: BOOTREQUEST,
        xid,
        flags: BROADCAST,
        chaddr: *mac,
        kind,
        requested,
        server,
        hostname: Some(crate::net::hostname().into_bytes()),
        client_id: Some(client_id),
        parameters: vec![SUBNET_MASK, ROUTER, DNS, LEASE_TIME],
        ..Message::default()
    }
}

/// `packet`, if it is a server's answer in transaction `xid` for `mac`.
pub(super) fn accept(packet: &[u8], xid: u32, mac: &[u8; 6]) -> Option<Message> {
    Message::decode(packet).filter(|m| m.op == BOOTREPLY && m.xid == xid && m.chaddr == *mac)
}

/// Sends `out` and waits for a reply of one of `kinds`, resending a few
/// times.
async fn exchange(socket: &UdpSocket, out: &Message, kinds: &[u8]) -> io::Result<Message> {
    let (packet, mut buf) = (out.encode(), [0u8; 1500]);
    for attempt in 0..4 {
        socket.send_to(&packet, (Ipv4Addr::BROADCAST, SERVER_PORT)).await?;
        let wait = Duration::from_secs(2 << attempt.min(2));
        let reply = tokio::time::timeout(wait, async {
            loop {
                let n = socket.recv(&mut buf).await?;
                if let Some(reply) = accept(&buf[..n], out.xid, &out.chaddr).filter(|r| kinds.contains(&r.kind)) {
                    return Ok::<_, io::Error>(reply);
                }
            }
        });
        if let Ok(reply) = reply.await {
            return reply;
        }
    }
    Err(io::Error::new(io::ErrorKind::TimedOut, "no DHCP reply"))
}

fn xid() -> u32 {
    let mut b = [0u8; 4];
    let _ = rng::read_urandom(&mut b);
    u32::from_ne_bytes(b)
}

/// The lease an ACK grants. Its address is checked by the caller.
pub(super) fn lease(ack: Message, server: Ipv4Addr) -> Lease {
    Lease {
        ip: ack.yiaddr.unwrap_or(Ipv4Addr::UNSPECIFIED),
        mask: ack.mask.unwrap_or(Ipv4Addr::new(255, 255, 255, 0)),
        router: ack.router,
        dns: ack.dns,
        server,
        duration: Duration::from_secs(ack.lease_secs.unwrap_or(3600).max(60) as u64),
        fixed: false,
    }
}

/// Gets a lease on `ifname`, asking for `previous` first if there was one.
pub async fn acquire(ifname: &str, mac: &[u8; 6], previous: Option<Ipv4Addr>) -> io::Result<Lease> {
    let socket = socket(ifname, CLIENT_PORT)?;
    if let Some(ip) = previous {
        // INIT-REBOOT: ask straight for the old address.
        if let Ok(reply) = exchange(&socket, &message(REQUEST, xid(), mac, Some(ip), None), &[ACK, NAK]).await {
            if reply.kind == ACK && reply.yiaddr.is_some() {
                let server = reply.server.unwrap_or(Ipv4Addr::UNSPECIFIED);
                return Ok(lease(reply, server));
            }
        }
    }
    let xid = xid();
    let offer = exchange(&socket, &message(DISCOVER, xid, mac, None, None), &[OFFER]).await?;
    let server = offer.server.ok_or_else(|| io::Error::other("offer without a server id"))?;
    let offered = offer.yiaddr.ok_or_else(|| io::Error::other("offer without an address"))?;
    let reply = exchange(&socket, &message(REQUEST, xid, mac, Some(offered), Some(server)), &[ACK, NAK]).await?;
    if reply.kind == NAK || reply.yiaddr.is_none() {
        return Err(io::Error::other(format!("{server} refused {offered}")));
    }
    Ok(lease(reply, server))
}

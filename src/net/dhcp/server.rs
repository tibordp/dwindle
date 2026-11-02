//! A DHCP server for exactly one client: the host on the other end of the
//! USB cable always gets `HOST_IP`. No router or DNS options are sent, so
//! the host never routes anything but this subnet through the Kindle.

use std::io;
use std::net::Ipv4Addr;

use tokio::net::UdpSocket;

use super::{ACK, BOOTREPLY, BOOTREQUEST, CLIENT_PORT, DISCOVER, Message, NAK, OFFER, REQUEST, SERVER_PORT, socket};
use crate::log;
use crate::net::{HOST_IP, KINDLE_IP, NETMASK};

const LEASE_SECS: u32 = 24 * 3600;

/// Serves DHCP on `ifname`. The socket is tied to the interface as it is now,
/// so this has to start again when the interface is made anew.
pub async fn serve(ifname: &str) -> io::Result<()> {
    let socket = socket(ifname, SERVER_PORT)?;
    log!("dhcp: serving {HOST_IP} on {ifname}");
    answer(&socket).await
}

async fn answer(socket: &UdpSocket) -> io::Result<()> {
    let mut buf = [0u8; 1500];
    loop {
        let (n, _) = socket.recv_from(&mut buf).await?;
        let Some(reply) = respond(&buf[..n]) else { continue };
        socket.send_to(&reply, (Ipv4Addr::BROADCAST, CLIENT_PORT)).await?;
    }
}

/// The answer to a client's message, if it needs one.
pub(super) fn respond(packet: &[u8]) -> Option<Vec<u8>> {
    let req = Message::decode(packet).filter(|m| m.op == BOOTREQUEST)?;
    let requested = req.requested.or(req.ciaddr);
    let kind = match req.kind {
        DISCOVER => OFFER,
        REQUEST if requested.is_none_or(|ip| ip == HOST_IP) => ACK,
        REQUEST => NAK,
        _ => return None,
    };
    log!(
        "dhcp: {} -> {}",
        match req.kind {
            DISCOVER => "discover",
            _ => "request",
        },
        match kind {
            OFFER => "offer",
            ACK => "ack",
            _ => "nak",
        }
    );
    let given = kind != NAK;
    let reply = Message {
        op: BOOTREPLY,
        xid: req.xid,
        flags: req.flags,
        yiaddr: given.then_some(HOST_IP),
        siaddr: Some(KINDLE_IP),
        chaddr: req.chaddr,
        kind,
        server: Some(KINDLE_IP),
        lease_secs: given.then_some(LEASE_SECS),
        mask: given.then_some(NETMASK),
        ..Message::default()
    };
    Some(reply.encode())
}

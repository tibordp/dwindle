//! A DHCP server for exactly one client: the host on the other end of the
//! USB cable always gets `HOST_IP`. No router or DNS options are sent, so
//! the host never routes anything but this subnet through the Kindle.

use std::io;
use std::net::{Ipv4Addr, SocketAddr};

use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;

use crate::log;
use crate::net::{self, HOST_IP, KINDLE_IP, NETMASK};

const MAGIC: [u8; 4] = [99, 130, 83, 99];
const LEASE_SECS: u32 = 24 * 3600;

const DISCOVER: u8 = 1;
const OFFER: u8 = 2;
const REQUEST: u8 = 3;
const ACK: u8 = 5;
const NAK: u8 = 6;

/// Serves DHCP on `ifname` forever, binding again whenever the USB stack
/// is reloaded (the socket is tied to the interface that existed when it
/// was bound).
pub async fn serve(ifname: &str) {
    loop {
        let reloaded = net::USB_RELOADED.notified();
        let result = match open(ifname) {
            Ok(socket) => {
                log!("dhcp: serving {HOST_IP} on {ifname}");
                tokio::select! {
                    result = answer(&socket) => result,
                    () = reloaded => continue,
                }
            }
            Err(e) => Err(e),
        };
        if let Err(e) = result {
            log!("dhcp: {e}; waiting for {ifname} to be reloaded");
            net::USB_RELOADED.notified().await;
        }
    }
}

fn open(ifname: &str) -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    socket.set_broadcast(true)?;
    socket.bind_device(Some(ifname.as_bytes()))?;
    socket.set_nonblocking(true)?;
    socket.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, 67)).into())?;
    UdpSocket::from_std(socket.into())
}

async fn answer(socket: &UdpSocket) -> io::Result<()> {
    let mut buf = [0u8; 1500];
    loop {
        let (n, _) = socket.recv_from(&mut buf).await?;
        let Some(reply) = respond(&buf[..n]) else { continue };
        socket.send_to(&reply, (Ipv4Addr::BROADCAST, 68)).await?;
    }
}

struct Request<'a> {
    packet: &'a [u8],
    kind: u8,
    requested: Option<Ipv4Addr>,
}

fn parse(packet: &[u8]) -> Option<Request<'_>> {
    if packet.len() < 240 || packet[0] != 1 || packet[236..240] != MAGIC {
        return None;
    }
    let (mut kind, mut requested) = (None, None);
    let mut opts = &packet[240..];
    while let [code, rest @ ..] = opts {
        match *code {
            0 => opts = rest,
            255 => break,
            _ => {
                let [len, rest @ ..] = rest else { break };
                let value = rest.get(..*len as usize)?;
                match (*code, value) {
                    (53, [k]) => kind = Some(*k),
                    (50, [a, b, c, d]) => requested = Some(Ipv4Addr::new(*a, *b, *c, *d)),
                    _ => {}
                }
                opts = &rest[*len as usize..];
            }
        }
    }
    let ciaddr = Ipv4Addr::new(packet[12], packet[13], packet[14], packet[15]);
    let requested = requested.or((!ciaddr.is_unspecified()).then_some(ciaddr));
    Some(Request { packet, kind: kind?, requested })
}

fn respond(packet: &[u8]) -> Option<Vec<u8>> {
    let req = parse(packet)?;
    let kind = match req.kind {
        DISCOVER => OFFER,
        REQUEST if req.requested.is_none_or(|ip| ip == HOST_IP) => ACK,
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

    let mut out = vec![0u8; 240];
    out[0] = 2; // BOOTREPLY
    out[1] = 1; // Ethernet
    out[2] = 6;
    out[4..8].copy_from_slice(&req.packet[4..8]); // xid
    out[10..12].copy_from_slice(&req.packet[10..12]); // flags
    if kind != NAK {
        out[16..20].copy_from_slice(&HOST_IP.octets()); // yiaddr
    }
    out[20..24].copy_from_slice(&KINDLE_IP.octets()); // siaddr
    out[28..44].copy_from_slice(&req.packet[28..44]); // chaddr
    out[236..240].copy_from_slice(&MAGIC);
    out.extend_from_slice(&[53, 1, kind]);
    out.extend_from_slice(&[54, 4]);
    out.extend_from_slice(&KINDLE_IP.octets());
    if kind != NAK {
        out.extend_from_slice(&[51, 4]);
        out.extend_from_slice(&LEASE_SECS.to_be_bytes());
        out.extend_from_slice(&[1, 4]);
        out.extend_from_slice(&NETMASK.octets());
    }
    out.push(255);
    out.resize(out.len().max(300), 0);
    Some(out)
}

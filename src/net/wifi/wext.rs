//! Wireless extensions, the interface before cfg80211 and nl80211, for a kernel without
//! cfg80211: the Kindle 4's 2.6.31, whose AR6003 driver speaks only these. Requests are ioctls on
//! a socket, with `struct iwreq`; what happens comes as route netlink link messages carrying an
//! `IFLA_WIRELESS` attribute, a stream of `struct iw_event`, as the scan results do too.
//!
//! The streams are laid out as a 32-bit kernel lays them out: each event a length and a command,
//! two bytes each, then its value; a "point" event's value is a length and flags, two bytes each,
//! then its data.
//!
//! The AR6003's firmware writes the association request's RSN element itself, from the
//! settings given, so the element the handshake sends in message 2 has to be that one: the
//! driver reports the request's elements as `IWEVASSOCREQIE`, which goes out with the connect
//! event that follows.
//!
//! The firmware also keeps trying to connect by itself after any disconnect the host didn't ask
//! for, to whichever AP of the network's name the firmware likes, and a connect given while the
//! firmware is connected or trying first ends that, with a disconnect event of its own. Neither
//! event says why. So [`Wext`] keeps the firmware idle between what the radio asks, stopping the
//! firmware's own trying as soon as a link is lost, and keeps from the radio the disconnects
//! that dwindle's own commands cause: a disconnect means the same as over nl80211.

use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use super::nl80211::{Bss, CIPHER_TKIP, Event, elements};

const SIOCSIWAP: u32 = 0x8B14;
const SIOCGIWAP: u32 = 0x8B15;
const SIOCSIWSCAN: u32 = 0x8B18;
const SIOCGIWSCAN: u32 = 0x8B19;
const SIOCSIWESSID: u32 = 0x8B1A;
const SIOCGIWESSID: u32 = 0x8B1B;
const SIOCGIWFREQ: u32 = 0x8B05;
const SIOCGIWRATE: u32 = 0x8B21;
const SIOCGIWENCODE: u32 = 0x8B2B;
const SIOCSIWPOWER: u32 = 0x8B2C;
const SIOCSIWAUTH: u32 = 0x8B32;
const SIOCSIWENCODEEXT: u32 = 0x8B34;
const IWEVQUAL: u32 = 0x8C01;
const IWEVGENIE: u32 = 0x8C05;
const IWEVASSOCREQIE: u32 = 0x8C07;

const IW_AUTH_WPA_VERSION: u16 = 0;
const IW_AUTH_CIPHER_PAIRWISE: u16 = 1;
const IW_AUTH_CIPHER_GROUP: u16 = 2;
const IW_AUTH_KEY_MGMT: u16 = 3;
const IW_AUTH_80211_AUTH_ALG: u16 = 6;
const IW_AUTH_WPA_VERSION_DISABLED: i32 = 1;
const IW_AUTH_WPA_VERSION_WPA2: i32 = 4;
const IW_AUTH_CIPHER_NONE: i32 = 1;
const IW_AUTH_CIPHER_TKIP: i32 = 4;
const IW_AUTH_CIPHER_CCMP: i32 = 8;
const IW_AUTH_KEY_MGMT_PSK: i32 = 2;
const IW_AUTH_ALG_OPEN_SYSTEM: i32 = 1;

const IW_ENCODE_DISABLED: u16 = 0x8000;
const IW_ENCODE_EXT_RX_SEQ_VALID: u32 = 2;
const IW_ENCODE_EXT_GROUP_KEY: u32 = 4;
const IW_ENCODE_EXT_SET_TX_KEY: u32 = 8;
const IW_ENCODE_ALG_TKIP: u16 = 2;
const IW_ENCODE_ALG_CCMP: u16 = 3;
const IW_SCAN_THIS_ESSID: u16 = 2;
const ARPHRD_ETHER: u16 = 1;

const RTM_NEWLINK: u16 = 16;
const IFLA_WIRELESS: u16 = 11;
const RTMGRP_LINK: u32 = 1;

/// A 32-bit kernel's event header, a length and a command, and a point event's, which adds
/// the data's length and flags.
const LCP_LEN: usize = 4;
const POINT_LEN: usize = LCP_LEN + 4;

/// The most scan results asked for: `iw_point`'s length is 16 bits.
const MAX_SCAN_BUFFER: usize = 65535;

#[repr(C)]
#[derive(Clone, Copy)]
struct IwPoint {
    pointer: *mut libc::c_void,
    length: u16,
    flags: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IwParam {
    value: i32,
    fixed: u8,
    disabled: u8,
    flags: u16,
}

#[repr(C)]
union IwData {
    point: IwPoint,
    param: IwParam,
    addr: libc::sockaddr,
    raw: [u8; 16],
}

#[repr(C)]
struct IwReq {
    name: [u8; libc::IFNAMSIZ],
    u: IwData,
}

pub struct Wext {
    /// For the ioctls.
    sock: OwnedFd,
    /// Route netlink, for the link messages that carry the events.
    events: OwnedFd,
    ifname: String,
    ifindex: u32,
    /// The RSN element of the last association request, for the connect event that follows.
    request_rsn: Option<Vec<u8>>,
    /// Whether the firmware is connected or trying to connect, as the driver tracks that: a
    /// disconnect command then brings a disconnect event.
    busy: bool,
    /// The disconnect events still to come from dwindle's own commands, not for the radio.
    ours: u32,
}

impl Wext {
    pub fn open(ifname: &str, ifindex: u32) -> io::Result<Wext> {
        let sock = socket(libc::AF_INET, libc::SOCK_DGRAM, 0)?;
        let events = socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_NONBLOCK, libc::NETLINK_ROUTE)?;
        let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        addr.nl_groups = RTMGRP_LINK;
        let len = size_of::<libc::sockaddr_nl>() as libc::socklen_t;
        if unsafe { libc::bind(events.as_raw_fd(), (&addr as *const libc::sockaddr_nl).cast(), len) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Wext { sock, events, ifname: ifname.to_owned(), ifindex, request_rsn: None, busy: false, ours: 0 })
    }

    pub fn fd(&self) -> libc::c_int {
        self.events.as_raw_fd()
    }

    /// The events for this interface that have arrived.
    pub fn next(&mut self) -> io::Result<Vec<Event>> {
        let mut out = Vec::new();
        let mut buf = vec![0u8; 16384];
        loop {
            let n = unsafe { libc::recv(self.events.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
            if n < 0 {
                let e = io::Error::last_os_error();
                return match e.kind() {
                    io::ErrorKind::WouldBlock => Ok(out),
                    io::ErrorKind::Interrupted => continue,
                    _ => Err(e),
                };
            }
            for (ifindex, stream) in wireless_attrs(&buf[..n as usize]) {
                if ifindex == self.ifindex {
                    out.extend(stream_events(stream).filter_map(|(cmd, value)| self.event(cmd, value)));
                }
            }
        }
    }

    fn event(&mut self, cmd: u32, value: &[u8]) -> Option<Event> {
        match cmd {
            SIOCGIWSCAN => Some(if point_flags(value) == 0 { Event::ScanDone } else { Event::ScanAborted }),
            SIOCGIWAP => {
                let bssid: [u8; 6] = value.get(2..8)?.try_into().ok()?;
                if bssid != [0; 6] {
                    self.busy = true;
                    return Some(Event::Connect { status: 0, bssid: Some(bssid), timed_out: false, request_rsn: self.request_rsn.take() });
                }
                if self.ours > 0 {
                    self.ours -= 1;
                    return None;
                }
                // A late event of dwindle's last stop: after a stop, the firmware doesn't try
                // again by itself.
                if !self.busy {
                    return None;
                }
                // The join failed or the link was lost, and the firmware is trying again by
                // itself; the radio decides whether and where.
                if let Err(e) = self.stop() {
                    crate::log!("wifi: stopping the firmware's own reconnecting: {e}");
                }
                Some(Event::Disconnect { reason: 0, by_ap: false })
            }
            IWEVASSOCREQIE => {
                self.request_rsn = elements(point_data(value)).find(|(id, _)| *id == 48).map(|(id, body)| [&[id, body.len() as u8][..], body].concat());
                None
            }
            cmd => Some(Event::Other((cmd & 0xff) as u8)),
        }
    }

    fn request(&self, cmd: u32, u: IwData) -> io::Result<IwReq> {
        let mut req = IwReq { name: [0; libc::IFNAMSIZ], u };
        let name = self.ifname.as_bytes();
        req.name[..name.len().min(libc::IFNAMSIZ - 1)].copy_from_slice(&name[..name.len().min(libc::IFNAMSIZ - 1)]);
        if unsafe { libc::ioctl(self.sock.as_raw_fd(), cmd as _, &mut req) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(req)
    }

    fn point(&self, cmd: u32, data: &mut [u8], flags: u16) -> io::Result<IwPoint> {
        let point = IwPoint { pointer: if data.is_empty() { std::ptr::null_mut() } else { data.as_mut_ptr().cast() }, length: data.len() as u16, flags };
        let req = self.request(cmd, IwData { point })?;
        Ok(unsafe { req.u.point })
    }

    fn auth(&self, index: u16, value: i32) -> io::Result<()> {
        self.request(SIOCSIWAUTH, IwData { param: IwParam { value, fixed: 0, disabled: 0, flags: index } })
            .map(drop)
            .map_err(|e| io::Error::new(e.kind(), format!("auth {index}: {e}")))
    }

    /// Starts a scan, probing for the first of `ssids` by name besides the wildcard: the driver
    /// takes one. The result is announced as [`Event::ScanDone`].
    pub fn trigger_scan(&mut self, ssids: &[&[u8]]) -> io::Result<()> {
        match ssids.first() {
            Some(ssid) => {
                let mut req = scan_request(ssid);
                self.point(SIOCSIWSCAN, &mut req, IW_SCAN_THIS_ESSID).map(drop)
            }
            None => self.point(SIOCSIWSCAN, &mut [], 0).map(drop),
        }
    }

    pub fn scan_results(&mut self) -> io::Result<Vec<Bss>> {
        let mut size = 4096;
        loop {
            let mut buf = vec![0u8; size];
            match self.point(SIOCGIWSCAN, &mut buf, 0) {
                Ok(point) => return Ok(scan_entries(&buf[..(point.length as usize).min(size)])),
                Err(e) if e.raw_os_error() == Some(libc::E2BIG) && size < MAX_SCAN_BUFFER => size = (size * 2).min(MAX_SCAN_BUFFER),
                Err(e) => return Err(e),
            }
        }
    }

    /// Associates with `bss` for WPA2-PSK. The firmware writes the RSN element from these
    /// settings, and the driver reports the element before the connect event.
    pub fn connect(&mut self, bss: &Bss, pairwise: u32, group: u32) -> io::Result<()> {
        self.stop()?;
        self.request_rsn = None;
        self.auth(IW_AUTH_WPA_VERSION, IW_AUTH_WPA_VERSION_WPA2)?;
        self.auth(IW_AUTH_CIPHER_PAIRWISE, auth_cipher(pairwise))?;
        self.auth(IW_AUTH_CIPHER_GROUP, auth_cipher(group))?;
        self.auth(IW_AUTH_KEY_MGMT, IW_AUTH_KEY_MGMT_PSK)?;
        self.auth(IW_AUTH_80211_AUTH_ALG, IW_AUTH_ALG_OPEN_SYSTEM)?;
        self.associate(bss)
    }

    /// Associates with `bss`, an open network.
    pub fn connect_open(&mut self, bss: &Bss) -> io::Result<()> {
        self.stop()?;
        self.request_rsn = None;
        self.auth(IW_AUTH_WPA_VERSION, IW_AUTH_WPA_VERSION_DISABLED)?;
        self.auth(IW_AUTH_CIPHER_PAIRWISE, IW_AUTH_CIPHER_NONE)?;
        self.auth(IW_AUTH_CIPHER_GROUP, IW_AUTH_CIPHER_NONE)?;
        self.auth(IW_AUTH_KEY_MGMT, 0)?;
        self.auth(IW_AUTH_80211_AUTH_ALG, IW_AUTH_ALG_OPEN_SYSTEM)?;
        self.associate(bss)
    }

    /// The AP to join, then the network's name, which starts the association.
    fn associate(&mut self, bss: &Bss) -> io::Result<()> {
        self.request(SIOCSIWAP, IwData { addr: ether(&bss.bssid) })?;
        let mut ssid = bss.ssid();
        self.point(SIOCSIWESSID, &mut ssid, 1)?;
        self.busy = true;
        Ok(())
    }

    /// Leaves the network. The AR6003's driver sends no reason: its deauth, `SIOCSIWMLME`, takes
    /// one but drops it, and is refused unless the driver is connected to the AP it's given.
    /// The disconnect event this brings is kept from the radio, which has moved on: it would
    /// otherwise end a join started straight after.
    pub fn disconnect(&mut self, _reason: u16) -> io::Result<()> {
        self.stop()
    }

    /// Leaves the network, or stops trying to join one, if the firmware is doing either; the
    /// disconnect event that brings is kept from the radio.
    fn stop(&mut self) -> io::Result<()> {
        if self.busy {
            self.essid_off()?;
            self.busy = false;
            self.ours += 1;
        }
        Ok(())
    }

    /// `iwconfig wlan0 essid off`: the driver forgets the network's name and the AP asked for,
    /// and, if the firmware is connected or trying to connect, tells it to stop, which brings a
    /// disconnect event. Unlike a deauth, the driver takes this whatever it's doing.
    fn essid_off(&self) -> io::Result<()> {
        self.point(SIOCSIWESSID, &mut [], 0).map(drop)
    }

    /// Installs a key: pairwise when `peer` is given, group otherwise. `seq` is the receive
    /// sequence counter to start from.
    pub fn new_key(&mut self, peer: Option<&[u8; 6]>, idx: u8, cipher: u32, key: &[u8], seq: Option<&[u8]>) -> io::Result<()> {
        let mut ext = encode_ext(peer, cipher, key, seq);
        self.point(SIOCSIWENCODEEXT, &mut ext, u16::from(idx) + 1).map(drop)
    }

    pub fn set_power_save(&mut self, on: bool) -> io::Result<()> {
        self.request(SIOCSIWPOWER, IwData { param: IwParam { value: 0, fixed: 0, disabled: u8::from(!on), flags: 0 } }).map(drop)
    }

    /// What the driver reports of the link now: the signal, in dBm, and the rate the chip sends at, in
    /// kbit/s.
    pub fn station(&mut self) -> io::Result<(Option<i32>, Option<u32>)> {
        let signal = fs::read_to_string("/proc/net/wireless").ok().and_then(|text| proc_signal(&text, &self.ifname));
        let rate = self.request(SIOCGIWRATE, IwData { raw: [0; 16] }).ok().map(|req| unsafe { req.u.param.value });
        Ok((signal, rate.filter(|&bps| bps > 0).map(|bps| bps as u32 / 1000)))
    }
}

fn socket(domain: libc::c_int, kind: libc::c_int, protocol: libc::c_int) -> io::Result<OwnedFd> {
    let fd = unsafe { libc::socket(domain, kind | libc::SOCK_CLOEXEC, protocol) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn ether(mac: &[u8; 6]) -> libc::sockaddr {
    let mut addr: libc::sockaddr = unsafe { std::mem::zeroed() };
    addr.sa_family = ARPHRD_ETHER as libc::sa_family_t;
    for (to, from) in addr.sa_data.iter_mut().zip(mac) {
        *to = *from as libc::c_char;
    }
    addr
}

fn sockaddr_bytes(mac: &[u8; 6]) -> [u8; 16] {
    let mut out = [0u8; 16];
    out[..2].copy_from_slice(&ARPHRD_ETHER.to_ne_bytes());
    out[2..8].copy_from_slice(mac);
    out
}

fn auth_cipher(cipher: u32) -> i32 {
    match cipher {
        CIPHER_TKIP => IW_AUTH_CIPHER_TKIP,
        _ => IW_AUTH_CIPHER_CCMP,
    }
}

/// `struct iw_scan_req` asking for one network by name.
fn scan_request(ssid: &[u8]) -> Vec<u8> {
    let ssid = &ssid[..ssid.len().min(32)];
    // scan_type, essid_len, num_channels, flags; then the BSSID, the name, two channel times
    // and 32 channels.
    let mut req = vec![0u8; 4 + 16 + 32 + 4 + 4 + 32 * 8];
    req[1] = ssid.len() as u8;
    req[20..20 + ssid.len()].copy_from_slice(ssid);
    req
}

/// `struct iw_encode_ext`, followed by the key.
fn encode_ext(peer: Option<&[u8; 6]>, cipher: u32, key: &[u8], seq: Option<&[u8]>) -> Vec<u8> {
    let mut flags = match peer {
        Some(_) => IW_ENCODE_EXT_SET_TX_KEY,
        None => IW_ENCODE_EXT_GROUP_KEY,
    };
    let mut rx_seq = [0u8; 8];
    if let Some(seq) = seq {
        flags |= IW_ENCODE_EXT_RX_SEQ_VALID;
        let n = seq.len().min(8);
        rx_seq[..n].copy_from_slice(&seq[..n]);
    }
    let alg = if cipher == CIPHER_TKIP { IW_ENCODE_ALG_TKIP } else { IW_ENCODE_ALG_CCMP };
    let mut ext = Vec::with_capacity(40 + key.len());
    ext.extend_from_slice(&flags.to_ne_bytes());
    ext.extend_from_slice(&[0; 8]);
    ext.extend_from_slice(&rx_seq);
    ext.extend_from_slice(&sockaddr_bytes(peer.unwrap_or(&[0xff; 6])));
    ext.extend_from_slice(&alg.to_ne_bytes());
    ext.extend_from_slice(&(key.len() as u16).to_ne_bytes());
    ext.extend_from_slice(key);
    ext
}

/// The `IFLA_WIRELESS` attributes of the link messages in a route netlink datagram, with the
/// interface each is for.
fn wireless_attrs(mut buf: &[u8]) -> Vec<(u32, &[u8])> {
    let mut out = Vec::new();
    while buf.len() >= 16 {
        let len = u32::from_ne_bytes(buf[..4].try_into().unwrap()) as usize;
        let kind = u16::from_ne_bytes(buf[4..6].try_into().unwrap());
        if len < 16 || len > buf.len() {
            break;
        }
        let message = &buf[16..len];
        // After the header, `struct ifinfomsg`: family, padding, type, index, flags, change.
        if kind == RTM_NEWLINK && message.len() >= 16 {
            let ifindex = i32::from_ne_bytes(message[4..8].try_into().unwrap()) as u32;
            let mut attrs = &message[16..];
            while attrs.len() >= 4 {
                let alen = u16::from_ne_bytes(attrs[..2].try_into().unwrap()) as usize;
                let akind = u16::from_ne_bytes(attrs[2..4].try_into().unwrap());
                if alen < 4 || alen > attrs.len() {
                    break;
                }
                if akind == IFLA_WIRELESS {
                    out.push((ifindex, &attrs[4..alen]));
                }
                attrs = &attrs[align4(alen).min(attrs.len())..];
            }
        }
        buf = &buf[align4(len).min(buf.len())..];
    }
    out
}

fn align4(n: usize) -> usize {
    (n + 3) & !3
}

/// A stream of events, as (command, value).
fn stream_events(mut stream: &[u8]) -> impl Iterator<Item = (u32, &[u8])> {
    std::iter::from_fn(move || {
        let len = u16::from_ne_bytes(stream.get(..2)?.try_into().ok()?) as usize;
        let cmd = u16::from_ne_bytes(stream.get(2..4)?.try_into().ok()?);
        if len < LCP_LEN || len > stream.len() {
            return None;
        }
        let value = &stream[LCP_LEN..len];
        stream = &stream[len..];
        Some((u32::from(cmd), value))
    })
}

fn point_flags(value: &[u8]) -> u16 {
    value.get(2..4).map_or(0, |f| u16::from_ne_bytes(f.try_into().unwrap()))
}

/// A point event's data.
fn point_data(value: &[u8]) -> &[u8] {
    let len = value.get(..2).map_or(0, |l| u16::from_ne_bytes(l.try_into().unwrap())) as usize;
    let data = value.get(POINT_LEN - LCP_LEN..).unwrap_or_default();
    &data[..len.min(data.len())]
}

/// The networks in scan results: each starts at its BSSID. Their elements are rebuilt from
/// the name and the elements the driver passes on, the RSN and WPA ones among them.
fn scan_entries(stream: &[u8]) -> Vec<Bss> {
    let mut out: Vec<Bss> = Vec::new();
    let mut ssid: Vec<u8> = Vec::new();
    let mut extra: Vec<u8> = Vec::new();
    let finish = |out: &mut Vec<Bss>, ssid: &mut Vec<u8>, extra: &mut Vec<u8>| {
        if let Some(bss) = out.last_mut() {
            let mut ies = vec![0, ssid.len() as u8];
            ies.append(ssid);
            ies.append(extra);
            bss.ies = ies;
        }
    };
    for (cmd, value) in stream_events(stream) {
        match cmd {
            SIOCGIWAP => {
                finish(&mut out, &mut ssid, &mut extra);
                let Some(bssid) = value.get(2..8).and_then(|b| <[u8; 6]>::try_from(b).ok()) else { continue };
                out.push(Bss { bssid, freq: 0, signal_dbm: None, capability: 0x01, ies: Vec::new(), associated: false, seen_ms_ago: 0 });
            }
            _ if out.is_empty() => {}
            SIOCGIWESSID => ssid = point_data(value).iter().take(32).copied().collect(),
            SIOCGIWFREQ => {
                if let Some(freq) = frequency_mhz(value) {
                    out.last_mut().unwrap().freq = freq;
                }
            }
            IWEVQUAL => out.last_mut().unwrap().signal_dbm = value.get(1).map(|&level| level as i8 as i32).filter(|&dbm| dbm < 0),
            SIOCGIWENCODE if point_flags(value) & IW_ENCODE_DISABLED == 0 => out.last_mut().unwrap().capability |= 0x10,
            IWEVGENIE => extra.extend_from_slice(point_data(value)),
            _ => {}
        }
    }
    finish(&mut out, &mut ssid, &mut extra);
    out
}

/// `struct iw_freq`, a mantissa and an exponent: a frequency in Hz, or a channel's number.
fn frequency_mhz(value: &[u8]) -> Option<u32> {
    let m = i32::from_ne_bytes(value.get(..4)?.try_into().ok()?) as i64;
    let e = i16::from_ne_bytes(value.get(4..6)?.try_into().ok()?);
    if e == 0 && m < 1000 {
        return Some(match m {
            14 => 2484,
            1..=13 => 2407 + 5 * m as u32,
            _ => 5000 + 5 * m as u32,
        });
    }
    let hz = m * 10i64.checked_pow(e as u32)?;
    Some((hz / 1_000_000) as u32)
}

/// The signal level, in dBm, in `/proc/net/wireless`'s line for `ifname`. A driver that says
/// its levels are dBm has them printed as such; the AR6003's don't say, and come as the byte
/// that holds them, 256 more.
fn proc_signal(text: &str, ifname: &str) -> Option<i32> {
    let line = text.lines().find(|l| l.trim_start().starts_with(&format!("{ifname}:")))?;
    let level: i32 = line.split_whitespace().nth(3)?.trim_end_matches('.').parse().ok()?;
    Some(if level > 0 { level - 256 } else { level }).filter(|&dbm| dbm < 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::wifi::nl80211::CIPHER_CCMP;

    fn event(cmd: u32, value: &[u8]) -> Vec<u8> {
        let mut e = ((LCP_LEN + value.len()) as u16).to_ne_bytes().to_vec();
        e.extend_from_slice(&(cmd as u16).to_ne_bytes());
        e.extend_from_slice(value);
        e
    }

    fn point(cmd: u32, flags: u16, data: &[u8]) -> Vec<u8> {
        let mut value = (data.len() as u16).to_ne_bytes().to_vec();
        value.extend_from_slice(&flags.to_ne_bytes());
        value.extend_from_slice(data);
        event(cmd, &value)
    }

    #[test]
    fn scan_results_become_networks_with_their_elements() {
        let rsn = [48, 2, 1, 0];
        let mut stream = Vec::new();
        stream.extend(event(SIOCGIWAP, &sockaddr_bytes(&[2, 0, 0, 0, 0, 1])));
        stream.extend(point(SIOCGIWESSID, 1, b"home"));
        // The AR6003 gives the frequency as MHz times 10^5, with an exponent of 1.
        stream.extend(event(SIOCGIWFREQ, &[&(2437i32 * 100_000).to_ne_bytes()[..], &1i16.to_ne_bytes(), &[0, 0]].concat()));
        // A level of 161 + SNR: -60 dBm.
        stream.extend(event(IWEVQUAL, &[35, 196, 161, 7]));
        stream.extend(point(SIOCGIWENCODE, 0x0800 | 0x0001, &[]));
        stream.extend(point(IWEVGENIE, 0, &rsn));
        stream.extend(event(SIOCGIWAP, &sockaddr_bytes(&[2, 0, 0, 0, 0, 2])));
        stream.extend(point(SIOCGIWESSID, 1, b"cafe"));
        stream.extend(point(SIOCGIWENCODE, IW_ENCODE_DISABLED, &[]));
        let found = scan_entries(&stream);
        assert_eq!(found.len(), 2);
        assert_eq!((found[0].bssid, found[0].ssid(), found[0].freq, found[0].signal_dbm), ([2, 0, 0, 0, 0, 1], b"home".to_vec(), 2437, Some(-60)));
        assert!(found[0].privacy());
        assert_eq!(found[0].ie(48), Some(&[1, 0][..]));
        assert_eq!(found[1].ssid(), b"cafe");
        assert!(!found[1].privacy());
    }

    #[test]
    fn link_messages_carry_the_events_for_their_interface() {
        let stream = point(SIOCGIWSCAN, 0, &[]);
        let mut attr = ((4 + stream.len()) as u16).to_ne_bytes().to_vec();
        attr.extend_from_slice(&IFLA_WIRELESS.to_ne_bytes());
        attr.extend_from_slice(&stream);
        while attr.len() % 4 != 0 {
            attr.push(0);
        }
        let mut ifinfo = vec![0u8; 16];
        ifinfo[4..8].copy_from_slice(&7i32.to_ne_bytes());
        let len = 16 + ifinfo.len() + attr.len();
        let mut msg = (len as u32).to_ne_bytes().to_vec();
        msg.extend_from_slice(&RTM_NEWLINK.to_ne_bytes());
        msg.extend_from_slice(&[0; 10]);
        msg.extend_from_slice(&ifinfo);
        msg.extend_from_slice(&attr);
        let attrs = wireless_attrs(&msg);
        assert_eq!(attrs.len(), 1);
        assert_eq!(attrs[0].0, 7);
        assert_eq!(stream_events(attrs[0].1).map(|(cmd, _)| cmd).collect::<Vec<_>>(), [SIOCGIWSCAN]);
    }

    #[test]
    fn the_connect_event_brings_the_rsn_element_the_firmware_sent() {
        let mut w = Wext {
            sock: socket(libc::AF_INET, libc::SOCK_DGRAM, 0).unwrap(),
            events: socket(libc::AF_INET, libc::SOCK_DGRAM, 0).unwrap(),
            ifname: "wlan0".into(),
            ifindex: 3,
            request_rsn: None,
            busy: false,
            ours: 0,
        };
        let ies = [0, 4, b'h', b'o', b'm', b'e', 48, 3, 1, 0, 0];
        let req = point(IWEVASSOCREQIE, 0, &ies);
        let (cmd, value) = stream_events(&req).next().unwrap();
        assert!(w.event(cmd, value).is_none());
        let ap = event(SIOCGIWAP, &sockaddr_bytes(&[2, 0, 0, 0, 0, 1]));
        let (cmd, value) = stream_events(&ap).next().unwrap();
        assert!(matches!(w.event(cmd, value), Some(Event::Connect { request_rsn: Some(ref rsn), .. }) if rsn == &[48, 3, 1, 0, 0]));
        let gone = event(SIOCGIWAP, &sockaddr_bytes(&[0; 6]));
        let (cmd, value) = stream_events(&gone).next().unwrap();
        assert!(matches!(w.event(cmd, value), Some(Event::Disconnect { .. })));
    }

    #[test]
    fn disconnects_from_dwindles_own_commands_are_not_the_radios() {
        let mut w = Wext {
            sock: socket(libc::AF_INET, libc::SOCK_DGRAM, 0).unwrap(),
            events: socket(libc::AF_INET, libc::SOCK_DGRAM, 0).unwrap(),
            ifname: "wlan0".into(),
            ifindex: 3,
            request_rsn: None,
            busy: true,
            ours: 1,
        };
        let gone = event(SIOCGIWAP, &sockaddr_bytes(&[0; 6]));
        let (cmd, value) = stream_events(&gone).next().unwrap();
        assert!(w.event(cmd, value).is_none());
        assert!(matches!(w.event(cmd, value), Some(Event::Disconnect { .. })));
    }

    #[test]
    fn a_disconnect_after_the_firmware_was_stopped_is_not_the_radios() {
        let mut w = Wext {
            sock: socket(libc::AF_INET, libc::SOCK_DGRAM, 0).unwrap(),
            events: socket(libc::AF_INET, libc::SOCK_DGRAM, 0).unwrap(),
            ifname: "wlan0".into(),
            ifindex: 3,
            request_rsn: None,
            busy: false,
            ours: 0,
        };
        let gone = event(SIOCGIWAP, &sockaddr_bytes(&[0; 6]));
        let (cmd, value) = stream_events(&gone).next().unwrap();
        assert!(w.event(cmd, value).is_none());
        assert!(!w.busy);
    }

    #[test]
    fn keys_go_as_iw_encode_ext() {
        let ext = encode_ext(None, CIPHER_CCMP, &[9; 16], Some(&[1, 2, 3, 4, 5, 6]));
        assert_eq!(ext.len(), 40 + 16);
        assert_eq!(u32::from_ne_bytes(ext[..4].try_into().unwrap()), IW_ENCODE_EXT_GROUP_KEY | IW_ENCODE_EXT_RX_SEQ_VALID);
        assert_eq!(&ext[12..20], &[1, 2, 3, 4, 5, 6, 0, 0]);
        assert_eq!(&ext[22..28], &[0xff; 6]);
        assert_eq!(u16::from_ne_bytes(ext[36..38].try_into().unwrap()), IW_ENCODE_ALG_CCMP);
        assert_eq!(u16::from_ne_bytes(ext[38..40].try_into().unwrap()), 16);
    }

    #[test]
    fn the_signal_comes_from_proc_net_wireless() {
        let text = "Inter-| sta-|   Quality        |   Discarded packets\n face | tace | link level noise |  nwid  crypt\n wlan0: 0000   45.  -50.  -95.        0      0\n";
        assert_eq!(proc_signal(text, "wlan0"), Some(-50));
        assert_eq!(proc_signal(text, "usb0"), None);
        // The Kindle 4's line.
        let text = " face | tus | link level noise\n  wlan0: 0001   52  213  160        0      0\n";
        assert_eq!(proc_signal(text, "wlan0"), Some(-43));
    }
}

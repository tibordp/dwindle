//! The kernel's Bluetooth management interface: a socket on HCI's control channel, which takes
//! commands as opcode, controller index, length and parameters, and gives back events in the
//! same form. A command's completion goes only to the socket that sent it; every other event
//! goes to every socket.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::time::{Duration, Instant};

pub const SET_POWERED: u16 = 0x0005;
pub const SET_CONNECTABLE: u16 = 0x0007;
pub const SET_BONDABLE: u16 = 0x0009;
pub const SET_SSP: u16 = 0x000b;
pub const SET_LOCAL_NAME: u16 = 0x000f;
pub const LOAD_LINK_KEYS: u16 = 0x0012;
pub const DISCONNECT: u16 = 0x0014;
pub const PIN_CODE_REPLY: u16 = 0x0016;
pub const PAIR_DEVICE: u16 = 0x0019;
pub const UNPAIR_DEVICE: u16 = 0x001b;
pub const USER_CONFIRM_REPLY: u16 = 0x001c;
pub const USER_CONFIRM_NEG_REPLY: u16 = 0x001d;
pub const START_DISCOVERY: u16 = 0x0023;
pub const STOP_DISCOVERY: u16 = 0x0024;
pub const CONFIRM_NAME: u16 = 0x0025;
/// A device that may connect while the controller isn't connectable to every other.
pub const ADD_DEVICE: u16 = 0x0033;
pub const REMOVE_DEVICE: u16 = 0x0034;

pub const EV_COMMAND_COMPLETE: u16 = 0x0001;
pub const EV_COMMAND_STATUS: u16 = 0x0002;
pub const EV_NEW_LINK_KEY: u16 = 0x0009;
pub const EV_DEVICE_CONNECTED: u16 = 0x000b;
pub const EV_DEVICE_DISCONNECTED: u16 = 0x000c;
pub const EV_PIN_CODE_REQUEST: u16 = 0x000e;
pub const EV_USER_CONFIRM_REQUEST: u16 = 0x000f;
pub const EV_AUTH_FAILED: u16 = 0x0011;
pub const EV_DEVICE_FOUND: u16 = 0x0012;
pub const EV_DISCOVERING: u16 = 0x0013;

/// Classic Bluetooth, as an address's type; as a mask of them, for discovery, it's bit 0.
pub const BR_EDR: u8 = 0;
/// The IO capability that pairs with no PIN and nothing to confirm.
pub const NO_INPUT_NO_OUTPUT: u8 = 3;

/// Command statuses besides success.
pub const NOT_CONNECTED: u8 = 0x02;
pub const NOT_PAIRED: u8 = 0x06;

pub struct Event {
    pub code: u16,
    pub index: u16,
    pub params: Vec<u8>,
}

pub struct Socket(File);

impl Socket {
    pub fn open() -> io::Result<Socket> {
        const HCI_DEV_NONE: u16 = 0xffff;
        const HCI_CHANNEL_CONTROL: u16 = 3;
        let fd = unsafe { libc::socket(super::AF_BLUETOOTH, libc::SOCK_RAW | libc::SOCK_CLOEXEC, super::BTPROTO_HCI) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let socket = Socket(unsafe { File::from_raw_fd(fd) });
        let mut address = [0u8; 6];
        address[..2].copy_from_slice(&(super::AF_BLUETOOTH as u16).to_ne_bytes());
        address[2..4].copy_from_slice(&HCI_DEV_NONE.to_ne_bytes());
        address[4..].copy_from_slice(&HCI_CHANNEL_CONTROL.to_ne_bytes());
        if unsafe { libc::bind(fd, address.as_ptr().cast(), address.len() as libc::socklen_t) } < 0 {
            let e = io::Error::last_os_error();
            return Err(io::Error::new(e.kind(), format!("opening Bluetooth's management socket: {e}")));
        }
        Ok(socket)
    }

    pub fn send(&mut self, opcode: u16, index: u16, params: &[u8]) -> io::Result<()> {
        self.0.write_all(&packet(opcode, index, params))
    }

    /// The next event, or `None` if there's none by `end`.
    pub fn event(&mut self, end: Option<Instant>) -> io::Result<Option<Event>> {
        loop {
            let timeout = match end {
                Some(end) => match end.checked_duration_since(Instant::now()) {
                    Some(left) if !left.is_zero() => left.as_millis().min(i32::MAX as u128) as libc::c_int,
                    _ => return Ok(None),
                },
                None => -1,
            };
            let mut poll = libc::pollfd { fd: self.0.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            if unsafe { libc::poll(&mut poll, 1, timeout) } < 1 {
                continue;
            }
            let mut buffer = [0u8; 1024];
            let n = match self.0.read(&mut buffer) {
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            if let Some(event) = parse(&buffer[..n]) {
                return Ok(Some(event));
            }
        }
    }

    /// Sends a command and waits up to `time` for it to finish, giving back its return parameters.
    /// Other events that come meanwhile go to `other`.
    pub fn command(&mut self, opcode: u16, index: u16, params: &[u8], time: Duration, mut other: impl FnMut(&mut Socket, &Event)) -> Result<Vec<u8>, Failure> {
        self.send(opcode, index, params).map_err(Failure::Io)?;
        let end = Instant::now() + time;
        loop {
            let Some(event) = self.event(Some(end)).map_err(Failure::Io)? else {
                return Err(Failure::Io(io::Error::new(io::ErrorKind::TimedOut, format!("{} took longer than {}s", name(opcode), time.as_secs()))));
            };
            match completion(opcode, &event) {
                Some(Ok(returned)) => return Ok(returned),
                Some(Err(status)) => return Err(Failure::Status(opcode, status)),
                None => other(self, &event),
            }
        }
    }
}

/// A command's failure: an error of the socket's, or the status the command finished with.
#[derive(Debug)]
pub enum Failure {
    Io(io::Error),
    /// The command, and the status it finished with.
    Status(u16, u8),
}

impl From<Failure> for io::Error {
    fn from(failure: Failure) -> io::Error {
        match failure {
            Failure::Io(e) => e,
            Failure::Status(opcode, status) => io::Error::other(format!("{}: {}", name(opcode), status_text(status))),
        }
    }
}

fn packet(opcode: u16, index: u16, params: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(6 + params.len());
    out.extend_from_slice(&opcode.to_le_bytes());
    out.extend_from_slice(&index.to_le_bytes());
    out.extend_from_slice(&(params.len() as u16).to_le_bytes());
    out.extend_from_slice(params);
    out
}

fn parse(bytes: &[u8]) -> Option<Event> {
    let [c0, c1, i0, i1, l0, l1, rest @ ..] = bytes else { return None };
    let params = rest.get(..u16::from_le_bytes([*l0, *l1]) as usize)?.to_vec();
    Some(Event { code: u16::from_le_bytes([*c0, *c1]), index: u16::from_le_bytes([*i0, *i1]), params })
}

/// `opcode`'s return parameters, or the status it failed with, if `event` is its completion.
fn completion(opcode: u16, event: &Event) -> Option<Result<Vec<u8>, u8>> {
    if !matches!(event.code, EV_COMMAND_COMPLETE | EV_COMMAND_STATUS) {
        return None;
    }
    let [o0, o1, status, rest @ ..] = event.params.as_slice() else { return None };
    if u16::from_le_bytes([*o0, *o1]) != opcode {
        return None;
    }
    Some(if *status == 0 { Ok(rest.to_vec()) } else { Err(*status) })
}

/// A command as the log and errors name it.
fn name(opcode: u16) -> String {
    match opcode {
        SET_POWERED => "powering on".into(),
        PAIR_DEVICE => "pairing".into(),
        UNPAIR_DEVICE => "unpairing".into(),
        DISCONNECT => "disconnecting".into(),
        START_DISCOVERY => "scanning".into(),
        LOAD_LINK_KEYS => "loading link keys".into(),
        other => format!("management command {other:#06x}"),
    }
}

/// The management interface's statuses, in its own words.
pub fn status_text(status: u8) -> &'static str {
    match status {
        0x01 => "unknown command",
        0x02 => "not connected",
        0x03 => "failed",
        0x04 => "couldn't connect",
        0x05 => "authentication failed",
        0x06 => "not paired",
        0x07 => "no resources",
        0x08 => "timed out",
        0x09 => "already connected",
        0x0a => "busy",
        0x0b => "rejected",
        0x0c => "not supported",
        0x0d => "invalid parameters",
        0x0e => "disconnected",
        0x0f => "not powered",
        0x10 => "cancelled",
        0x11 => "no such controller",
        0x12 => "blocked by rfkill",
        0x13 => "already paired",
        0x14 => "permission denied",
        _ => "an unknown status",
    }
}

/// An address and its type, as most commands and events start.
pub fn address_info(address: &[u8; 6]) -> [u8; 7] {
    let mut out = [0; 7];
    out[..6].copy_from_slice(address);
    out[6] = BR_EDR;
    out
}

/// A device that discovery found: its address and signal, and its name and class of device
/// from its extended inquiry response.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub address: [u8; 6],
    pub rssi: i8,
    /// The kernel wants to know whether to ask the device for its name.
    pub confirm_name: bool,
    pub name: Option<String>,
    pub class: Option<u32>,
}

/// A Device Found event: address, its type, RSSI, flags, then the EIR's length and data.
pub fn found(params: &[u8]) -> Option<Found> {
    let address: [u8; 6] = params.get(..6)?.try_into().ok()?;
    let rssi = *params.get(7)? as i8;
    let flags = u32::from_le_bytes(params.get(8..12)?.try_into().ok()?);
    let length = u16::from_le_bytes(params.get(12..14)?.try_into().ok()?) as usize;
    let (name, class) = eir(params.get(14..14 + length)?);
    Some(Found { address, rssi, confirm_name: flags & 1 != 0, name, class })
}

/// A Device Connected event: address, its type, flags, then the EIR's length and data, which
/// has the name if the kernel knows it.
pub fn connected_name(params: &[u8]) -> Option<String> {
    let length = u16::from_le_bytes(params.get(11..13)?.try_into().ok()?) as usize;
    eir(params.get(13..13 + length)?).0
}

/// The name and class of device in extended inquiry response data: fields of a length, a
/// type and data. A complete name wins over a shortened one.
fn eir(mut data: &[u8]) -> (Option<String>, Option<u32>) {
    let (mut name, mut short, mut class) = (None, None, None);
    while let [length, rest @ ..] = data {
        let length = *length as usize;
        if length == 0 || rest.len() < length {
            break;
        }
        let (kind, value) = (rest[0], &rest[1..length]);
        let text = || String::from_utf8_lossy(value).trim_end_matches('\0').to_owned();
        match kind {
            0x09 => name = Some(text()),
            0x08 => short = Some(text()),
            0x0d if value.len() == 3 => class = Some(u32::from_le_bytes([value[0], value[1], value[2], 0])),
            _ => {}
        }
        data = &rest[length..];
    }
    (name.or(short), class)
}

/// The kind of device a class of device names, for the kinds people would recognise.
pub fn kind(class: u32) -> Option<&'static str> {
    let (major, minor) = ((class >> 8) & 0x1f, (class >> 2) & 0x3f);
    Some(match (major, minor) {
        (1, _) => "computer",
        (2, _) => "phone",
        (4, 1 | 2) => "headset",
        (4, 5 | 10) => "speaker",
        (4, 6) => "headphones",
        (4, 8) => "car audio",
        (4, _) => "audio",
        (5, m) if m & 0x10 != 0 => "keyboard",
        (5, m) if m & 0x20 != 0 => "mouse",
        (5, _) => "input device",
        _ => return None,
    })
}

/// A Link Key, as Load Link Keys takes it and New Link Key gives it: the address and its type,
/// the key's type, the key, and the PIN's length.
#[derive(Debug, Clone, PartialEq)]
pub struct LinkKey {
    pub address: [u8; 6],
    pub kind: u8,
    pub key: [u8; 16],
}

impl LinkKey {
    pub fn parse(info: &[u8]) -> Option<LinkKey> {
        Some(LinkKey { address: info.get(..6)?.try_into().ok()?, kind: *info.get(7)?, key: info.get(8..24)?.try_into().ok()? })
    }

    pub fn bytes(&self) -> [u8; 25] {
        let mut out = [0; 25];
        out[..7].copy_from_slice(&address_info(&self.address));
        out[7] = self.kind;
        out[8..24].copy_from_slice(&self.key);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_is_its_opcode_index_length_and_parameters() {
        assert_eq!(packet(SET_POWERED, 0, &[1]), [0x05, 0, 0, 0, 1, 0, 1]);
        let event = parse(&[0x01, 0, 0, 0, 4, 0, 0x05, 0, 0, 7, 0xff]).unwrap();
        assert_eq!((event.code, event.index, event.params.as_slice()), (EV_COMMAND_COMPLETE, 0, &[0x05, 0, 0, 7][..]));
        assert_eq!(completion(SET_POWERED, &event), Some(Ok(vec![7])));
        assert_eq!(completion(PAIR_DEVICE, &event), None, "another command's");
        let failed = Event { code: EV_COMMAND_STATUS, index: 0, params: vec![0x19, 0, 0x05] };
        assert_eq!(completion(PAIR_DEVICE, &failed), Some(Err(5)));
    }

    #[test]
    fn a_found_device_with_its_name_and_class() {
        let mut params = vec![0xc7, 0xad, 0x6e, 0x9d, 0x84, 0x08, BR_EDR, (-52i8) as u8, 1, 0, 0, 0];
        let eir = [4, 0x0d, 0x18, 0x04, 0x24, 8, 0x09, b'P', b'x', b'7', b' ', b'S', b'2', b'e', 3, 0x08, b'P', b'x'];
        params.extend_from_slice(&(eir.len() as u16).to_le_bytes());
        params.extend_from_slice(&eir);
        let found = found(&params).unwrap();
        assert_eq!(found.address, [0xc7, 0xad, 0x6e, 0x9d, 0x84, 0x08]);
        assert_eq!((found.rssi, found.confirm_name), (-52, true));
        assert_eq!(found.name.as_deref(), Some("Px7 S2e"), "the complete name over the short");
        assert_eq!(found.class.and_then(kind), Some("headphones"));
    }

    #[test]
    fn link_keys_read_back_as_written() {
        let key = LinkKey { address: [1, 2, 3, 4, 5, 6], kind: 4, key: [9; 16] };
        assert_eq!(LinkKey::parse(&key.bytes()), Some(key));
    }
}

//! A small SDP server: Dwindle's service records, for a connected device that asks. Some
//! headphones look up the source's record before they answer its AVDTP, and wait for it.
//!
//! SDP's requests and responses are a PDU id, a transaction id and the parameters' length, then
//! the parameters, all big-endian; records are attributes, each an id and a value, written as
//! data elements: a header byte of a type and a size, then the value.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use crate::log;

const BTPROTO_L2CAP: libc::c_int = 0;
const SDP_PSM: u16 = 1;

const ERROR_RESPONSE: u8 = 0x01;
const SEARCH_REQUEST: u8 = 0x02;
const SEARCH_RESPONSE: u8 = 0x03;
const ATTRIBUTE_REQUEST: u8 = 0x04;
const ATTRIBUTE_RESPONSE: u8 = 0x05;
const SEARCH_ATTRIBUTE_REQUEST: u8 = 0x06;
const SEARCH_ATTRIBUTE_RESPONSE: u8 = 0x07;

const INVALID_HANDLE: u16 = 0x0002;
const INVALID_SYNTAX: u16 = 0x0003;
const INVALID_CONTINUATION: u16 = 0x0005;

/// A data element: its value, which `bytes` writes with its header.
#[derive(Debug, Clone, PartialEq)]
pub enum Element {
    U16(u16),
    U32(u32),
    Uuid16(u16),
    Text(&'static str),
    Seq(Vec<Element>),
}

impl Element {
    pub fn bytes(&self, out: &mut Vec<u8>) {
        match self {
            Element::U16(v) => {
                out.push(1 << 3 | 1);
                out.extend_from_slice(&v.to_be_bytes());
            }
            Element::U32(v) => {
                out.push(1 << 3 | 2);
                out.extend_from_slice(&v.to_be_bytes());
            }
            Element::Uuid16(v) => {
                out.push(3 << 3 | 1);
                out.extend_from_slice(&v.to_be_bytes());
            }
            Element::Text(text) => {
                out.push(4 << 3 | 5);
                out.push(text.len() as u8);
                out.extend_from_slice(text.as_bytes());
            }
            Element::Seq(items) => {
                let mut body = Vec::new();
                items.iter().for_each(|i| i.bytes(&mut body));
                sequence(&body, out);
            }
        }
    }

    /// Every UUID in it, as 128 bits.
    fn uuids(&self, out: &mut Vec<u128>) {
        match self {
            Element::Uuid16(v) => out.push(uuid128(u32::from(*v))),
            Element::Seq(items) => items.iter().for_each(|i| i.uuids(out)),
            _ => {}
        }
    }
}

/// `body` as a sequence: a length of one byte where it fits, two where it doesn't.
fn sequence(body: &[u8], out: &mut Vec<u8>) {
    if body.len() < 256 {
        out.extend_from_slice(&[6 << 3 | 5, body.len() as u8]);
    } else {
        out.push(6 << 3 | 6);
        out.extend_from_slice(&(body.len() as u16).to_be_bytes());
    }
    out.extend_from_slice(body);
}

/// A 16- or 32-bit UUID in the Bluetooth base UUID, 00000000-0000-1000-8000-00805F9B34FB.
fn uuid128(short: u32) -> u128 {
    (u128::from(short) << 96) | 0x0000_1000_8000_0080_5f9b_34fb
}

/// A service record: its handle, and its attributes by id, in order.
pub struct Record {
    handle: u32,
    attributes: Vec<(u16, Element)>,
}

impl Record {
    fn uuids(&self) -> Vec<u128> {
        let mut out = Vec::new();
        self.attributes.iter().for_each(|(_, value)| value.uuids(&mut out));
        out
    }

    /// The attributes in `wanted`'s ranges, as a sequence of ids and values.
    fn attributes(&self, wanted: &[(u16, u16)]) -> Vec<u8> {
        let mut body = Vec::new();
        for (id, value) in &self.attributes {
            if wanted.iter().any(|(from, to)| (from..=to).contains(&id)) {
                Element::U16(*id).bytes(&mut body);
                value.bytes(&mut body);
            }
        }
        let mut out = Vec::new();
        sequence(&body, &mut out);
        out
    }
}

/// Dwindle's records: an A2DP source.
pub fn records() -> Vec<Record> {
    use Element::*;
    const L2CAP: u16 = 0x0100;
    const AVDTP: u16 = 0x0019;
    const AUDIO_SOURCE: u16 = 0x110a;
    const ADVANCED_AUDIO_DISTRIBUTION: u16 = 0x110d;
    const PUBLIC_BROWSE_ROOT: u16 = 0x1002;
    vec![Record {
        handle: 0x0001_0000,
        attributes: vec![
            (0x0000, U32(0x0001_0000)),
            (0x0001, Seq(vec![Uuid16(AUDIO_SOURCE)])),
            (0x0004, Seq(vec![Seq(vec![Uuid16(L2CAP), U16(0x0019)]), Seq(vec![Uuid16(AVDTP), U16(0x0103)])])),
            (0x0005, Seq(vec![Uuid16(PUBLIC_BROWSE_ROOT)])),
            (0x0009, Seq(vec![Seq(vec![Uuid16(ADVANCED_AUDIO_DISTRIBUTION), U16(0x0103)])])),
            (0x0100, Text("Audio Source")),
            // A player.
            (0x0311, U16(0x0001)),
        ],
    }]
}

/// Reads data elements, as requests carry them.
struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let (head, rest) = (self.0.get(..n)?, self.0.get(n..)?);
        self.0 = rest;
        Some(head)
    }

    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_be_bytes([b[0], b[1]]))
    }

    /// A data element's type and its value's bytes.
    fn element(&mut self) -> Option<(u8, &[u8])> {
        let header = self.take(1)?[0];
        let (kind, size) = (header >> 3, header & 7);
        let length = match size {
            0..=4 if kind == 0 => 0,
            0..=4 => 1 << size,
            5 => usize::from(self.take(1)?[0]),
            6 => usize::from(self.u16()?),
            _ => u32::from_be_bytes(self.take(4)?.try_into().ok()?) as usize,
        };
        Some((kind, self.take(length)?))
    }

    /// A sequence's elements.
    fn sequence(&mut self) -> Option<Vec<(u8, Vec<u8>)>> {
        let (kind, body) = self.element()?;
        if kind != 6 {
            return None;
        }
        let mut inner = Reader(body);
        let mut out = Vec::new();
        while !inner.0.is_empty() {
            let (kind, value) = inner.element()?;
            out.push((kind, value.to_vec()));
        }
        Some(out)
    }
}

/// A search pattern's UUIDs, as 128 bits.
fn pattern(reader: &mut Reader) -> Option<Vec<u128>> {
    reader
        .sequence()?
        .into_iter()
        .map(|(kind, value)| match (kind, value.len()) {
            (3, 2) => Some(uuid128(u32::from(u16::from_be_bytes([value[0], value[1]])))),
            (3, 4) => Some(uuid128(u32::from_be_bytes(value.try_into().ok()?))),
            (3, 16) => Some(u128::from_be_bytes(value.try_into().ok()?)),
            _ => None,
        })
        .collect()
}

/// An attribute id list: single ids and ranges, as ranges.
fn wanted(reader: &mut Reader) -> Option<Vec<(u16, u16)>> {
    reader
        .sequence()?
        .into_iter()
        .map(|(kind, value)| match (kind, value.len()) {
            (1, 2) => {
                let id = u16::from_be_bytes([value[0], value[1]]);
                Some((id, id))
            }
            (1, 4) => Some((u16::from_be_bytes([value[0], value[1]]), u16::from_be_bytes([value[2], value[3]]))),
            _ => None,
        })
        .collect()
}

/// The answer to one request: the response's PDU id and parameters. A response longer than
/// the asker takes goes in parts, each but the last ending in a continuation state, which is
/// where the next part starts.
pub fn answer(records: &[Record], request: &[u8]) -> Vec<u8> {
    let (id, transaction) = (request.first().copied().unwrap_or(0), request.get(1..3).map_or(0, |t| u16::from_be_bytes([t[0], t[1]])));
    let mut reader = Reader(request.get(5..).unwrap_or_default());
    let (pdu, params) = match respond(records, id, &mut reader) {
        Ok(response) => response,
        Err(code) => (ERROR_RESPONSE, code.to_be_bytes().to_vec()),
    };
    let mut out = vec![pdu];
    out.extend_from_slice(&transaction.to_be_bytes());
    out.extend_from_slice(&(params.len() as u16).to_be_bytes());
    out.extend_from_slice(&params);
    out
}

fn respond(records: &[Record], id: u8, reader: &mut Reader) -> Result<(u8, Vec<u8>), u16> {
    let matching = |uuids: &[u128]| records.iter().filter(move |r| uuids.iter().all(|u| r.uuids().contains(u))).collect::<Vec<_>>();
    match id {
        SEARCH_REQUEST => {
            let uuids = pattern(reader).ok_or(INVALID_SYNTAX)?;
            let most = reader.u16().ok_or(INVALID_SYNTAX)?;
            let found: Vec<_> = matching(&uuids).into_iter().take(usize::from(most)).collect();
            let mut out = Vec::new();
            out.extend_from_slice(&(found.len() as u16).to_be_bytes());
            out.extend_from_slice(&(found.len() as u16).to_be_bytes());
            found.iter().for_each(|r| out.extend_from_slice(&r.handle.to_be_bytes()));
            out.push(0);
            Ok((SEARCH_RESPONSE, out))
        }
        ATTRIBUTE_REQUEST => {
            let handle = reader.take(4).map(|b| u32::from_be_bytes(b.try_into().unwrap())).ok_or(INVALID_SYNTAX)?;
            let most = reader.u16().ok_or(INVALID_SYNTAX)?;
            let wanted = wanted(reader).ok_or(INVALID_SYNTAX)?;
            let record = records.iter().find(|r| r.handle == handle).ok_or(INVALID_HANDLE)?;
            Ok((ATTRIBUTE_RESPONSE, part(&record.attributes(&wanted), most, reader)?))
        }
        SEARCH_ATTRIBUTE_REQUEST => {
            let uuids = pattern(reader).ok_or(INVALID_SYNTAX)?;
            let most = reader.u16().ok_or(INVALID_SYNTAX)?;
            let wanted = wanted(reader).ok_or(INVALID_SYNTAX)?;
            let body: Vec<u8> = matching(&uuids).iter().flat_map(|r| r.attributes(&wanted)).collect();
            let mut lists = Vec::new();
            sequence(&body, &mut lists);
            Ok((SEARCH_ATTRIBUTE_RESPONSE, part(&lists, most, reader)?))
        }
        _ => Err(INVALID_SYNTAX),
    }
}

/// The part of `whole` a request asks for, at most `most` bytes from where its continuation
/// state says, as the byte count, the bytes and the next continuation state.
fn part(whole: &[u8], most: u16, reader: &mut Reader) -> Result<Vec<u8>, u16> {
    let from = match reader.take(1).map(|b| b[0]) {
        None | Some(0) => 0,
        Some(2) => usize::from(reader.u16().ok_or(INVALID_CONTINUATION)?),
        Some(_) => return Err(INVALID_CONTINUATION),
    };
    if from > whole.len() {
        return Err(INVALID_CONTINUATION);
    }
    let to = (from + usize::from(most.max(1))).min(whole.len());
    let mut out = Vec::new();
    out.extend_from_slice(&((to - from) as u16).to_be_bytes());
    out.extend_from_slice(&whole[from..to]);
    if to < whole.len() {
        out.push(2);
        out.extend_from_slice(&(to as u16).to_be_bytes());
    } else {
        out.push(0);
    }
    Ok(out)
}

/// Starts the server, once: it listens on SDP's PSM for as long as dwindle runs, and answers
/// each device that connects in a thread of its own.
pub fn serve() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        if let Err(e) = listen() {
            log!("bluetooth: SDP: {e}");
        }
    });
}

fn listen() -> io::Result<()> {
    let fd = unsafe { libc::socket(super::AF_BLUETOOTH, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, BTPROTO_L2CAP) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let listener = unsafe { OwnedFd::from_raw_fd(fd) };
    let mut sockaddr = [0u8; 14];
    sockaddr[..2].copy_from_slice(&(super::AF_BLUETOOTH as u16).to_ne_bytes());
    sockaddr[2..4].copy_from_slice(&SDP_PSM.to_le_bytes());
    if unsafe { libc::bind(fd, sockaddr.as_ptr().cast(), sockaddr.len() as libc::socklen_t) } < 0 || unsafe { libc::listen(fd, 4) } < 0 {
        return Err(io::Error::last_os_error());
    }
    std::thread::Builder::new().name("bluetooth sdp".into()).spawn(move || {
        loop {
            let client = unsafe { libc::accept4(listener.as_raw_fd(), std::ptr::null_mut(), std::ptr::null_mut(), libc::SOCK_CLOEXEC) };
            if client < 0 {
                log!("bluetooth: SDP: {}", io::Error::last_os_error());
                std::thread::sleep(std::time::Duration::from_secs(1));
                continue;
            }
            let client = unsafe { OwnedFd::from_raw_fd(client) };
            let _ = std::thread::Builder::new().name("bluetooth sdp".into()).spawn(move || {
                let records = records();
                let mut request = [0u8; 1024];
                loop {
                    let n = unsafe { libc::read(client.as_raw_fd(), request.as_mut_ptr().cast(), request.len()) };
                    if n <= 0 {
                        break;
                    }
                    let response = answer(&records, &request[..n as usize]);
                    if unsafe { libc::write(client.as_raw_fd(), response.as_ptr().cast(), response.len()) } < 0 {
                        break;
                    }
                }
            });
        }
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_px7_s2es_question_and_its_answer() {
        // An audio source's profile descriptor list, in at most 32 bytes.
        let request = [0x06, 0x00, 0x01, 0x00, 0x0d, 0x35, 0x03, 0x19, 0x11, 0x0a, 0x00, 0x20, 0x35, 0x03, 0x09, 0x00, 0x09, 0x00];
        let response = answer(&records(), &request);
        assert_eq!(
            response,
            [
                0x07, 0x00, 0x01, 0x00, 0x14, // the PDU, the transaction and the length
                0x00, 0x11, // the lists' length
                0x35, 0x0f, 0x35, 0x0d, 0x09, 0x00, 0x09, 0x35, 0x08, 0x35, 0x06, 0x19, 0x11, 0x0d, 0x09, 0x01, 0x03, // the lists
                0x00, // no more
            ]
        );
    }

    #[test]
    fn a_long_answer_comes_in_parts() {
        let all = [0x35, 0x05, 0x0a, 0x00, 0x00, 0xff, 0xff];
        let mut request = vec![0x06, 0x00, 0x02, 0x00, 0x00, 0x35, 0x03, 0x19, 0x11, 0x0a, 0x00, 0x10];
        request.extend_from_slice(&all);
        request.push(0);
        let first = answer(&records(), &request);
        let count = usize::from(u16::from_be_bytes([first[5], first[6]]));
        assert_eq!(count, 16);
        let state = &first[7 + count..];
        assert_eq!(state, [2, 0, 16]);
        let mut whole = first[7..7 + count].to_vec();
        let mut next = request[..request.len() - 1].to_vec();
        next.extend_from_slice(state);
        loop {
            let part = answer(&records(), &next);
            let count = usize::from(u16::from_be_bytes([part[5], part[6]]));
            whole.extend_from_slice(&part[7..7 + count]);
            let state = &part[7 + count..];
            if state == [0] {
                break;
            }
            next.truncate(request.len() - 1);
            next.extend_from_slice(state);
        }
        let mut reader = Reader(&whole);
        let lists = reader.sequence().unwrap();
        assert_eq!(lists.len(), 1, "one record");
    }

    #[test]
    fn a_search_finds_only_what_it_asks_for() {
        let request = [0x02, 0x00, 0x03, 0x00, 0x08, 0x35, 0x03, 0x19, 0x11, 0x0b, 0x00, 0x05, 0x00];
        let response = answer(&records(), &request);
        assert_eq!(&response[5..], [0, 0, 0, 0, 0], "no audio sink here");
        let request = [0x02, 0x00, 0x03, 0x00, 0x08, 0x35, 0x03, 0x19, 0x01, 0x00, 0x00, 0x05, 0x00];
        let response = answer(&records(), &request);
        assert_eq!(&response[5..], [0, 1, 0, 1, 0, 1, 0, 0, 0], "L2CAP, which the source's record has");
    }
}

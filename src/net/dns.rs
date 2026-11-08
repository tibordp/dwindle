//! Reading and writing DNS messages (RFC 1035), as much as the mDNS responder and the stub
//! resolver need: the header, names, the question, and where each record's fields are.

use std::ops::Range;

pub const HEADER: usize = 12;

pub const TYPE_A: u16 = 1;
pub const TYPE_NS: u16 = 2;
pub const TYPE_CNAME: u16 = 5;
pub const TYPE_SOA: u16 = 6;
pub const TYPE_PTR: u16 = 12;
pub const TYPE_AAAA: u16 = 28;
pub const TYPE_SRV: u16 = 33;
pub const TYPE_OPT: u16 = 41;
pub const TYPE_NSEC: u16 = 47;
pub const TYPE_ANY: u16 = 255;
pub const CLASS_IN: u16 = 1;

/// In the header's flags.
pub const QR: u16 = 0x8000;
pub const AA: u16 = 0x0400;
pub const TC: u16 = 0x0200;
pub const RD: u16 = 0x0100;
pub const RA: u16 = 0x0080;
pub const CD: u16 = 0x0010;
pub const OPCODE: u16 = 0x7800;
pub const RCODE: u16 = 0x000f;

pub const NOERROR: u16 = 0;
pub const FORMERR: u16 = 1;
pub const SERVFAIL: u16 = 2;
pub const NXDOMAIN: u16 = 3;
pub const NOTIMP: u16 = 4;
pub const REFUSED: u16 = 5;

/// The longest a name may be, written out.
const NAME_MOST: usize = 255;

pub fn word(packet: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*packet.get(at)?, *packet.get(at + 1)?]))
}

fn long(packet: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(packet.get(at..at + 4)?.try_into().ok()?))
}

pub fn set_word(packet: &mut [u8], at: usize, value: u16) {
    packet[at..at + 2].copy_from_slice(&value.to_be_bytes());
}

pub fn set_long(packet: &mut [u8], at: usize, value: u32) {
    packet[at..at + 4].copy_from_slice(&value.to_be_bytes());
}

pub fn id(packet: &[u8]) -> Option<u16> {
    word(packet, 0)
}

pub fn flags(packet: &[u8]) -> Option<u16> {
    word(packet, 2)
}

/// A header: `id`, `flags`, and how many of each section there are.
pub fn header(id: u16, flags: u16, counts: [u16; 4]) -> Vec<u8> {
    let mut out = Vec::with_capacity(512);
    for field in [id, flags, counts[0], counts[1], counts[2], counts[3]] {
        out.extend_from_slice(&field.to_be_bytes());
    }
    out
}

/// A name's labels at `at`, as they are, following pointers, and where what follows the
/// name starts.
pub fn labels(packet: &[u8], mut at: usize) -> Option<(Vec<Vec<u8>>, usize)> {
    let mut labels = Vec::new();
    let mut length = 1;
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
            0 if len == 0 => return Some((labels, end.unwrap_or(at + 1))),
            0 => {
                length += 1 + len;
                if length > NAME_MOST {
                    return None;
                }
                labels.push(packet.get(at + 1..at + 1 + len)?.to_vec());
                at += 1 + len;
            }
            _ => return None,
        }
    }
    None
}

/// A name at `at`, in lower case with dots, and where what follows it starts.
pub fn decode_name(packet: &[u8], at: usize) -> Option<(String, usize)> {
    let (labels, end) = labels(packet, at)?;
    let text: Vec<String> = labels.iter().map(|l| String::from_utf8_lossy(l).to_ascii_lowercase()).collect();
    Some((text.join("."), end))
}

/// `labels` as a name, uncompressed.
pub fn encode_labels(labels: &[Vec<u8>], out: &mut Vec<u8>) {
    for label in labels {
        out.push(label.len() as u8);
        out.extend_from_slice(label);
    }
    out.push(0);
}

/// Whether two names are the same, as DNS has it: ASCII case aside.
pub fn same_name(a: &[Vec<u8>], b: &[Vec<u8>]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.eq_ignore_ascii_case(y))
}

/// `labels` in lower case, to compare or look up by.
pub fn lower(labels: &[Vec<u8>]) -> Vec<Vec<u8>> {
    labels.iter().map(|l| l.to_ascii_lowercase()).collect()
}

/// A message's first question.
#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    pub labels: Vec<Vec<u8>>,
    pub kind: u16,
    pub class: u16,
    /// Where the question section ends, if this is its only question.
    pub end: usize,
}

pub fn question(packet: &[u8]) -> Option<Question> {
    if word(packet, 4)? == 0 {
        return None;
    }
    let (labels, after) = labels(packet, HEADER)?;
    Some(Question { labels, kind: word(packet, after)?, class: word(packet, after + 2)?, end: after + 4 })
}

impl Question {
    /// As a question section of its own.
    pub fn write(&self, out: &mut Vec<u8>) {
        encode_labels(&self.labels, out);
        out.extend_from_slice(&self.kind.to_be_bytes());
        out.extend_from_slice(&self.class.to_be_bytes());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Answer,
    Authority,
    Additional,
}

/// Where a record is in its message.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    pub section: Section,
    /// Where its name starts.
    pub at: usize,
    pub kind: u16,
    pub class: u16,
    pub ttl: u32,
    /// Where its TTL is, to change it.
    pub ttl_at: usize,
    pub data: Range<usize>,
}

/// Every record in a message, after its questions; none if any of it doesn't make sense.
pub fn records(packet: &[u8]) -> Option<Vec<Record>> {
    let mut at = HEADER;
    for _ in 0..word(packet, 4)? {
        at = labels(packet, at)?.1 + 4;
    }
    let counts = [(Section::Answer, word(packet, 6)?), (Section::Authority, word(packet, 8)?), (Section::Additional, word(packet, 10)?)];
    let mut out = Vec::new();
    for (section, count) in counts {
        for _ in 0..count {
            let start = at;
            let after = labels(packet, at)?.1;
            let length = word(packet, after + 8)? as usize;
            let data = after + 10..after + 10 + length;
            if data.end > packet.len() {
                return None;
            }
            out.push(Record { section, at: start, kind: word(packet, after)?, class: word(packet, after + 2)?, ttl: long(packet, after + 4)?, ttl_at: after + 4, data: data.clone() });
            at = data.end;
        }
    }
    Some(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A message: `flags`, `question` as `name`/`kind`, and these answers, each a name, a
    /// type, a TTL and data, the names written with a pointer to the question's where they
    /// are the same.
    pub(crate) fn message(id: u16, flags: u16, name: &str, kind: u16, answers: &[(&str, u16, u32, &[u8])]) -> Vec<u8> {
        let mut out = header(id, flags, [1, answers.len() as u16, 0, 0]);
        let labels: Vec<Vec<u8>> = name.split('.').filter(|l| !l.is_empty()).map(|l| l.as_bytes().to_vec()).collect();
        Question { labels, kind, class: CLASS_IN, end: 0 }.write(&mut out);
        for (answer, kind, ttl, data) in answers {
            if *answer == name {
                out.extend_from_slice(&[0xc0, HEADER as u8]);
            } else {
                let labels: Vec<Vec<u8>> = answer.split('.').map(|l| l.as_bytes().to_vec()).collect();
                encode_labels(&labels, &mut out);
            }
            out.extend_from_slice(&kind.to_be_bytes());
            out.extend_from_slice(&CLASS_IN.to_be_bytes());
            out.extend_from_slice(&ttl.to_be_bytes());
            out.extend_from_slice(&(data.len() as u16).to_be_bytes());
            out.extend_from_slice(data);
        }
        out
    }

    #[test]
    fn names_follow_pointers_and_keep_their_case() {
        let packet = message(7, QR, "Example.COM", TYPE_A, &[("Example.COM", TYPE_A, 300, &[1, 2, 3, 4])]);
        let q = question(&packet).unwrap();
        assert_eq!(q.labels, [b"Example".to_vec(), b"COM".to_vec()]);
        assert_eq!(q.kind, TYPE_A);
        let records = records(&packet).unwrap();
        assert_eq!(records.len(), 1);
        let (labels, _) = labels(&packet, records[0].at).unwrap();
        assert!(same_name(&labels, &[b"example".to_vec(), b"com".to_vec()]));
        assert_eq!(decode_name(&packet, records[0].at).unwrap().0, "example.com");
        assert_eq!(records[0].ttl, 300);
        assert_eq!(&packet[records[0].data.clone()], &[1, 2, 3, 4]);
    }

    #[test]
    fn nonsense_is_none() {
        // A pointer to itself, a record running off the end, and a name too long.
        let mut looped = header(1, 0, [1, 0, 0, 0]);
        looped.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1]);
        assert_eq!(question(&looped), None);
        let mut short = message(1, QR, "a.b", TYPE_A, &[("a.b", TYPE_A, 1, &[1, 2, 3, 4])]);
        short.truncate(short.len() - 1);
        assert_eq!(records(&short), None);
        let long = vec!["x".repeat(63); 5].join(".");
        assert_eq!(question(&message(1, 0, &long, TYPE_A, &[])), None);
    }
}

//! Generic netlink: just enough to talk to kernel families such as
//! nl80211. Messages are built and parsed by hand; a socket either makes
//! requests (and reads their replies) or listens to multicast groups.

use std::io;
use std::time::Duration;

const NETLINK_GENERIC: libc::c_int = 16;
const SOL_NETLINK: libc::c_int = 270;
const NETLINK_ADD_MEMBERSHIP: libc::c_int = 1;

const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const NLM_F_REQUEST: u16 = 0x1;
const NLM_F_ACK: u16 = 0x4;
const NLM_F_DUMP: u16 = 0x300;
const NLA_F_NESTED: u16 = 0x8000;

const GENL_ID_CTRL: u16 = 0x10;
const CTRL_CMD_GETFAMILY: u8 = 3;
const CTRL_ATTR_FAMILY_ID: u16 = 1;
const CTRL_ATTR_FAMILY_NAME: u16 = 2;
const CTRL_ATTR_MCAST_GROUPS: u16 = 7;
const CTRL_ATTR_MCAST_GRP_NAME: u16 = 1;
const CTRL_ATTR_MCAST_GRP_ID: u16 = 2;

const HEADER: usize = 16 + 4; // nlmsghdr + genlmsghdr

fn align(n: usize) -> usize {
    (n + 3) & !3
}

/// Attributes being built for a message.
#[derive(Default)]
pub struct Attrs(Vec<u8>);

impl Attrs {
    pub fn new() -> Attrs {
        Attrs::default()
    }

    pub fn bytes(mut self, kind: u16, value: &[u8]) -> Attrs {
        self.0.extend_from_slice(&((4 + value.len()) as u16).to_ne_bytes());
        self.0.extend_from_slice(&kind.to_ne_bytes());
        self.0.extend_from_slice(value);
        self.0.resize(align(self.0.len()), 0);
        self
    }

    pub fn u8(self, kind: u16, value: u8) -> Attrs {
        self.bytes(kind, &[value])
    }

    pub fn u16(self, kind: u16, value: u16) -> Attrs {
        self.bytes(kind, &value.to_ne_bytes())
    }

    pub fn u32(self, kind: u16, value: u32) -> Attrs {
        self.bytes(kind, &value.to_ne_bytes())
    }

    pub fn flag(self, kind: u16) -> Attrs {
        self.bytes(kind, &[])
    }

    /// A NUL-terminated string.
    pub fn str(self, kind: u16, value: &str) -> Attrs {
        let mut v = value.as_bytes().to_vec();
        v.push(0);
        self.bytes(kind, &v)
    }

    pub fn nested(self, kind: u16, inner: Attrs) -> Attrs {
        self.bytes(kind | NLA_F_NESTED, &inner.0)
    }
}

/// Parsed attributes, borrowing the message they came from.
pub struct Parsed<'a>(Vec<(u16, &'a [u8])>);

impl<'a> Parsed<'a> {
    pub fn new(mut buf: &'a [u8]) -> Parsed<'a> {
        let mut attrs = Vec::new();
        while buf.len() >= 4 {
            let len = u16::from_ne_bytes([buf[0], buf[1]]) as usize;
            let kind = u16::from_ne_bytes([buf[2], buf[3]]) & 0x3fff;
            if len < 4 || len > buf.len() {
                break;
            }
            attrs.push((kind, &buf[4..len]));
            buf = &buf[align(len).min(buf.len())..];
        }
        Parsed(attrs)
    }

    pub fn get(&self, kind: u16) -> Option<&'a [u8]> {
        self.0.iter().find(|(k, _)| *k == kind).map(|(_, v)| *v)
    }

    pub fn has(&self, kind: u16) -> bool {
        self.get(kind).is_some()
    }

    pub fn u8(&self, kind: u16) -> Option<u8> {
        self.get(kind)?.first().copied()
    }

    pub fn u16(&self, kind: u16) -> Option<u16> {
        Some(u16::from_ne_bytes(self.get(kind)?.get(..2)?.try_into().ok()?))
    }

    pub fn u32(&self, kind: u16) -> Option<u32> {
        Some(u32::from_ne_bytes(self.get(kind)?.get(..4)?.try_into().ok()?))
    }

    pub fn i32(&self, kind: u16) -> Option<i32> {
        self.u32(kind).map(|v| v as i32)
    }

    pub fn nested(&self, kind: u16) -> Option<Parsed<'a>> {
        self.get(kind).map(Parsed::new)
    }

    /// Every attribute, in order (for arrays, where the kind is an index).
    pub fn all(&self) -> impl Iterator<Item = (u16, &'a [u8])> + '_ {
        self.0.iter().copied()
    }
}

/// One generic netlink message: the family's command and its attributes.
pub struct Message {
    pub family: u16,
    pub cmd: u8,
    pub attrs: Vec<u8>,
}

impl Message {
    pub fn parsed(&self) -> Parsed<'_> {
        Parsed::new(&self.attrs)
    }
}

pub struct Socket {
    fd: libc::c_int,
    seq: u32,
    buf: Vec<u8>,
}

impl Drop for Socket {
    fn drop(&mut self) {
        unsafe { libc::close(self.fd) };
    }
}

impl Socket {
    pub fn open() -> io::Result<Socket> {
        let fd = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, NETLINK_GENERIC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let socket = Socket { fd, seq: 1, buf: vec![0; 64 * 1024] };
        let rcvbuf: libc::c_int = 1 << 20;
        unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_RCVBUFFORCE,
                (&rcvbuf as *const libc::c_int).cast(),
                size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        let ret = unsafe {
            libc::bind(fd, (&addr as *const libc::sockaddr_nl).cast(), size_of::<libc::sockaddr_nl>() as libc::socklen_t)
        };
        if ret != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(socket)
    }

    pub fn fd(&self) -> libc::c_int {
        self.fd
    }

    /// Looks up a family's id and its multicast groups by name.
    pub fn resolve(&mut self, name: &str) -> io::Result<(u16, Vec<(String, u32)>)> {
        let replies = self.request(GENL_ID_CTRL, CTRL_CMD_GETFAMILY, false, Attrs::new().str(CTRL_ATTR_FAMILY_NAME, name))?;
        let reply = replies.first().ok_or_else(|| io::Error::other(format!("no {name} family")))?;
        let attrs = reply.parsed();
        let id = attrs.u16(CTRL_ATTR_FAMILY_ID).ok_or_else(|| io::Error::other("family without id"))?;
        let mut groups = Vec::new();
        if let Some(list) = attrs.nested(CTRL_ATTR_MCAST_GROUPS) {
            for (_, group) in list.all() {
                let group = Parsed::new(group);
                let name = group.get(CTRL_ATTR_MCAST_GRP_NAME).map(|n| String::from_utf8_lossy(n).trim_end_matches('\0').to_owned());
                if let (Some(name), Some(id)) = (name, group.u32(CTRL_ATTR_MCAST_GRP_ID)) {
                    groups.push((name, id));
                }
            }
        }
        Ok((id, groups))
    }

    pub fn join(&self, group: u32) -> io::Result<()> {
        let ret = unsafe {
            libc::setsockopt(
                self.fd,
                SOL_NETLINK,
                NETLINK_ADD_MEMBERSHIP,
                (&group as *const u32).cast(),
                size_of::<u32>() as libc::socklen_t,
            )
        };
        if ret != 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    fn send(&mut self, family: u16, cmd: u8, flags: u16, attrs: &Attrs) -> io::Result<u32> {
        self.seq = self.seq.wrapping_add(1);
        let len = HEADER + attrs.0.len();
        let mut msg = Vec::with_capacity(len);
        msg.extend_from_slice(&(len as u32).to_ne_bytes());
        msg.extend_from_slice(&family.to_ne_bytes());
        msg.extend_from_slice(&flags.to_ne_bytes());
        msg.extend_from_slice(&self.seq.to_ne_bytes());
        msg.extend_from_slice(&0u32.to_ne_bytes());
        msg.extend_from_slice(&[cmd, 0, 0, 0]);
        msg.extend_from_slice(&attrs.0);
        let n = unsafe { libc::send(self.fd, msg.as_ptr().cast(), msg.len(), 0) };
        if n < 0 { Err(io::Error::last_os_error()) } else { Ok(self.seq) }
    }

    /// Sends a request and collects its replies: one message and an ack,
    /// or every message of a dump. A kernel error comes back as `Err`.
    pub fn request(&mut self, family: u16, cmd: u8, dump: bool, attrs: Attrs) -> io::Result<Vec<Message>> {
        let flags = NLM_F_REQUEST | NLM_F_ACK | if dump { NLM_F_DUMP } else { 0 };
        let seq = self.send(family, cmd, flags, &attrs)?;
        let mut out = Vec::new();
        loop {
            let n = self.recv_raw(None)?;
            let mut done = false;
            for (kind, _, msg_seq, body) in split(&self.buf[..n]) {
                if msg_seq != seq {
                    continue;
                }
                match kind {
                    NLMSG_ERROR => {
                        let errno = i32::from_ne_bytes(body.get(..4).unwrap_or(&[0; 4]).try_into().unwrap());
                        if errno != 0 {
                            return Err(io::Error::from_raw_os_error(-errno));
                        }
                        done = true;
                    }
                    NLMSG_DONE => done = true,
                    _ => out.extend(message(kind, body)),
                }
            }
            if done {
                return Ok(out);
            }
        }
    }

    /// Receives the next messages to arrive (multicast events), waiting up to
    /// `timeout`; an empty list means it timed out.
    pub fn recv(&mut self, timeout: Option<Duration>) -> io::Result<Vec<Message>> {
        let n = match self.recv_raw(timeout) {
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        Ok(split(&self.buf[..n]).filter_map(|(kind, _, _, body)| message(kind, body)).collect())
    }

    fn recv_raw(&mut self, timeout: Option<Duration>) -> io::Result<usize> {
        if let Some(timeout) = timeout {
            let mut pfd = libc::pollfd { fd: self.fd, events: libc::POLLIN, revents: 0 };
            let ret = unsafe { libc::poll(&mut pfd, 1, timeout.as_millis().min(i32::MAX as u128) as i32) };
            if ret < 0 {
                return Err(io::Error::last_os_error());
            }
            if ret == 0 {
                return Err(io::ErrorKind::TimedOut.into());
            }
        }
        loop {
            let n = unsafe { libc::recv(self.fd, self.buf.as_mut_ptr().cast(), self.buf.len(), 0) };
            if n >= 0 {
                return Ok(n as usize);
            }
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e);
            }
        }
    }
}

/// Splits a datagram into (type, flags, seq, body after nlmsghdr).
fn split(mut buf: &[u8]) -> impl Iterator<Item = (u16, u16, u32, &[u8])> {
    std::iter::from_fn(move || {
        if buf.len() < 16 {
            return None;
        }
        let len = u32::from_ne_bytes(buf[0..4].try_into().unwrap()) as usize;
        if len < 16 || len > buf.len() {
            return None;
        }
        let kind = u16::from_ne_bytes([buf[4], buf[5]]);
        let flags = u16::from_ne_bytes([buf[6], buf[7]]);
        let seq = u32::from_ne_bytes(buf[8..12].try_into().unwrap());
        let body = &buf[16..len];
        buf = &buf[align(len).min(buf.len())..];
        Some((kind, flags, seq, body))
    })
}

fn message(family: u16, body: &[u8]) -> Option<Message> {
    if family == NLMSG_ERROR || family == NLMSG_DONE || body.len() < 4 {
        return None;
    }
    Some(Message { family, cmd: body[0], attrs: body[4..].to_vec() })
}

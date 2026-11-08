//! What goes between an app and the host: length-prefixed messages.

use std::fmt;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::changes::Change;

pub type CallId = u32;
/// What the host keeps for an app. The app picks the number, so that one can be let go
/// of even if the call that makes it is still under way.
pub type HandleId = u32;

/// How big a message may be.
pub const MAX_MESSAGE: u32 = 4 << 20;

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub enum ToHost {
    Call { id: CallId, interface: String, method: u16, args: Vec<u8> },
    /// Nobody's waiting for this call any more.
    Cancel(CallId),
    /// Whatever this is, it's no longer needed.
    Release(HandleId),
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub enum FromHost {
    Reply { id: CallId, result: Result<Vec<u8>, Error> },
    Notice(Change),
    /// A file for this app, alongside.
    Opened { name: String },
    /// Descriptors for call `id`'s answer, which comes next.
    Descriptors { id: CallId },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Error {
    /// This app doesn't say it imports this interface.
    NotImported(String),
    NoSuchMethod(String, u16),
    /// What came with the call, or back from it, can't be understood.
    BadMessage,
    Failed(String),
    /// No app takes that kind of file.
    NoProvider,
    /// Asked which app should have it, the answer was none.
    Cancelled,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::NotImported(interface) => write!(f, "{interface} isn't imported"),
            Error::NoSuchMethod(interface, method) => write!(f, "{interface} has no method {method}"),
            Error::BadMessage => f.write_str("a message that can't be understood"),
            Error::Failed(why) => f.write_str(why),
            Error::NoProvider => f.write_str("no app takes that kind of file"),
            Error::Cancelled => f.write_str("cancelled"),
        }
    }
}

impl std::error::Error for Error {}

/// `message` with its length in front, ready to go.
pub fn encode<T: Serialize>(message: &T) -> Vec<u8> {
    let body = postcard::to_allocvec(message).expect("messages can be encoded");
    let mut out = (body.len() as u32).to_le_bytes().to_vec();
    out.extend_from_slice(&body);
    out
}

/// A message without its length.
pub fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T, Error> {
    postcard::from_bytes(body).map_err(|_| Error::BadMessage)
}

/// How many files can go with one message.
const MOST_FDS: usize = 4;

/// Writes some of `bytes` to a socket, with `fds` alongside the first of them. Says how
/// much was written.
pub fn send_with_fds(socket: RawFd, bytes: &[u8], fds: &[OwnedFd]) -> io::Result<usize> {
    let mut iov = libc::iovec { iov_base: bytes.as_ptr().cast_mut().cast(), iov_len: bytes.len() };
    let mut space = [0u64; 8];
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    if !fds.is_empty() {
        assert!(fds.len() <= MOST_FDS, "too many files for a message");
        let length = size_of_val(fds);
        message.msg_control = space.as_mut_ptr().cast();
        message.msg_controllen = unsafe { libc::CMSG_SPACE(length as u32) } as _;
        unsafe {
            let header = libc::CMSG_FIRSTHDR(&message);
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = libc::CMSG_LEN(length as u32) as _;
            let raw: Vec<RawFd> = fds.iter().map(AsRawFd::as_raw_fd).collect();
            std::ptr::copy_nonoverlapping(raw.as_ptr().cast::<u8>(), libc::CMSG_DATA(header), length);
        }
    }
    let sent = unsafe { libc::sendmsg(socket, &message, libc::MSG_NOSIGNAL) };
    if sent < 0 { Err(io::Error::last_os_error()) } else { Ok(sent as usize) }
}

/// Reads some of what's on a socket into `buffer`, adding what came alongside to `fds`.
/// Says how much was read: 0 is the end.
pub fn receive_with_fds(socket: RawFd, buffer: &mut [u8], fds: &mut Vec<OwnedFd>) -> io::Result<usize> {
    let mut iov = libc::iovec { iov_base: buffer.as_mut_ptr().cast(), iov_len: buffer.len() };
    let mut space = [0u64; 8];
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    message.msg_control = space.as_mut_ptr().cast();
    message.msg_controllen = size_of_val(&space) as _;
    let read = unsafe { libc::recvmsg(socket, &mut message, libc::MSG_CMSG_CLOEXEC) };
    if read < 0 {
        return Err(io::Error::last_os_error());
    }
    unsafe {
        let mut header = libc::CMSG_FIRSTHDR(&message);
        while !header.is_null() {
            if (*header).cmsg_level == libc::SOL_SOCKET && (*header).cmsg_type == libc::SCM_RIGHTS {
                let length = (*header).cmsg_len as usize - libc::CMSG_LEN(0) as usize;
                let data = libc::CMSG_DATA(header).cast::<RawFd>();
                for i in 0..length / size_of::<RawFd>() {
                    fds.push(OwnedFd::from_raw_fd(data.add(i).read_unaligned()));
                }
            }
            header = libc::CMSG_NXTHDR(&message, header);
        }
    }
    Ok(read as usize)
}

/// Arguments or a result.
pub fn to_bytes<T: Serialize>(value: &T) -> Vec<u8> {
    postcard::to_allocvec(value).expect("messages can be encoded")
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Seek, Write};
    use std::os::unix::net::UnixStream;

    use super::*;

    #[test]
    fn a_file_goes_through_a_socket_with_its_message_and_only_that_message() {
        let (a, b) = UnixStream::pair().unwrap();
        let path = std::env::temp_dir().join(format!("dwindle-wire-{}", std::process::id()));
        let mut file = std::fs::OpenOptions::new().create(true).truncate(true).read(true).write(true).open(&path).unwrap();
        file.write_all(b"contents").unwrap();
        file.rewind().unwrap();
        std::fs::remove_file(&path).unwrap();

        assert_eq!(send_with_fds(a.as_raw_fd(), b"one", &[file.into()]).unwrap(), 3);
        assert_eq!(send_with_fds(a.as_raw_fd(), b"two", &[]).unwrap(), 3);

        let (mut buffer, mut fds) = ([0; 3], Vec::new());
        assert_eq!(receive_with_fds(b.as_raw_fd(), &mut buffer, &mut fds).unwrap(), 3);
        assert_eq!((&buffer, fds.len()), (b"one", 1));
        let mut text = String::new();
        std::fs::File::from(fds.pop().unwrap()).read_to_string(&mut text).unwrap();
        assert_eq!(text, "contents");

        assert_eq!(receive_with_fds(b.as_raw_fd(), &mut buffer, &mut fds).unwrap(), 3);
        assert_eq!((&buffer, fds.len()), (b"two", 0));
    }

    #[test]
    fn what_comes_alongside_isnt_kept_through_an_exec() {
        let (a, b) = UnixStream::pair().unwrap();
        let file = std::fs::File::open("/dev/null").unwrap();
        send_with_fds(a.as_raw_fd(), b"x", &[file.into()]).unwrap();
        let (mut buffer, mut fds) = ([0; 1], Vec::new());
        receive_with_fds(b.as_raw_fd(), &mut buffer, &mut fds).unwrap();
        assert_eq!(unsafe { libc::fcntl(fds[0].as_raw_fd(), libc::F_GETFD) }, libc::FD_CLOEXEC);
    }
}

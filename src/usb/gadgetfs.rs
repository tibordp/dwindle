//! USB devices written here rather than in the kernel, through GadgetFS: a filesystem
//! with a file for the controller and one for each endpoint. Writing descriptors to the
//! controller's file shows the device to the computer. Reading it then gives what the
//! computer does, including the control requests the kernel leaves to us, each of which
//! must be answered before the next read. Stock has no such module: it's built from
//! Amazon's source for this kernel and kept on `/var/local`: see `modules/README.md`.
//!
//! The controller's driver can't send a control request's data once the request has
//! been handed on, so ours is patched: whatever a computer can ask to read is given to
//! it up front, as [`Reply`]s, and answered in the kernel. What's left to answer here
//! are requests that write, and what's asked to be read that isn't there gets turned
//! down by the kernel.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::time::Duration;

use crate::sys;

pub const MODULE: &str = "/var/local/dwindle/modules/gadgetfs-replies.ko";
pub const MODULE_NAME: &str = "gadgetfs";
const MOUNT: &str = "/dev/gadget";
/// What the controller's driver calls itself.
const CONTROLLER: &str = "/dev/gadget/fsl-usb2-udc";

/// `struct usb_gadgetfs_event`: 8 bytes of union, then the type.
const EVENT: usize = 12;
const CONNECT: u32 = 1;
const DISCONNECT: u32 = 2;
const SETUP: u32 = 3;
const SUSPEND: u32 = 4;
/// What's written first to the controller's file and to an endpoint's.
const TAG_DEVICE_WITH_REPLIES: u32 = 2;
const TAG_ENDPOINT: u32 = 1;
/// A [`Reply`] for a request with any `wIndex`.
pub const ANY_INDEX: u16 = 0xffff;

pub fn mount() -> io::Result<()> {
    fs::create_dir_all(MOUNT)?;
    sys::mount("gadgetfs", MOUNT, "gadgetfs", 0, None)
}

/// Goes once nothing has its files open. Not being mounted is fine.
pub fn unmount() -> io::Result<()> {
    let path = std::ffi::CString::new(MOUNT).map_err(io::Error::other)?;
    if unsafe { libc::umount(path.as_ptr()) } != 0 {
        let e = io::Error::last_os_error();
        if !matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOENT)) {
            return Err(e);
        }
    }
    Ok(())
}

/// A control request, as `struct usb_ctrlrequest` has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Setup {
    pub request_type: u8,
    pub request: u8,
    pub value: u16,
    pub index: u16,
    pub length: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Connect,
    Disconnect,
    Setup(Setup),
    Suspend,
    /// One this doesn't know, with its type.
    Other(u32),
}

fn parse_event(b: &[u8; EVENT]) -> Event {
    match u32::from_ne_bytes([b[8], b[9], b[10], b[11]]) {
        CONNECT => Event::Connect,
        DISCONNECT => Event::Disconnect,
        SETUP => Event::Setup(Setup {
            request_type: b[0],
            request: b[1],
            value: u16::from_le_bytes([b[2], b[3]]),
            index: u16::from_le_bytes([b[4], b[5]]),
            length: u16::from_le_bytes([b[6], b[7]]),
        }),
        SUSPEND => Event::Suspend,
        other => Event::Other(other),
    }
}

/// What the kernel answers a request to read with.
pub struct Reply {
    pub request_type: u8,
    pub request: u8,
    pub value: u16,
    pub index: u16,
    pub data: Vec<u8>,
}

/// As the patched module reads them: the fields, then the data.
fn encode_replies(replies: &[Reply]) -> Vec<u8> {
    let mut table = Vec::new();
    for r in replies {
        table.extend_from_slice(&[r.request_type, r.request]);
        table.extend_from_slice(&r.value.to_le_bytes());
        table.extend_from_slice(&r.index.to_le_bytes());
        table.extend_from_slice(&(r.data.len() as u16).to_le_bytes());
        table.extend_from_slice(&r.data);
    }
    let mut out = (table.len() as u32).to_ne_bytes().to_vec();
    out.append(&mut table);
    out
}

/// `tag`, then all of `parts`, as one write: the kernel takes it as one message.
fn message(tag: u32, parts: &[&[u8]]) -> Vec<u8> {
    let mut out = tag.to_ne_bytes().to_vec();
    parts.iter().for_each(|p| out.extend_from_slice(p));
    out
}

/// The device, for as long as this lives: closing it takes the device off the bus and
/// fails whatever's waiting on an endpoint.
pub struct Control {
    file: File,
    events: VecDeque<Event>,
}

impl Control {
    /// Shows the computer a device with this configuration, as it's put at full speed and
    /// at high speed, these descriptors, and these answers to what it may ask to read.
    pub fn open(full_speed: &[u8], high_speed: &[u8], device: &[u8], replies: &[Reply]) -> io::Result<Control> {
        let mut file = File::options().read(true).write(true).custom_flags_nonblocking().open(CONTROLLER)?;
        file.write_all(&message(TAG_DEVICE_WITH_REPLIES, &[&encode_replies(replies), full_speed, high_speed, device]))?;
        Ok(Control { file, events: VecDeque::new() })
    }

    /// What happened next, if anything does within `wait`.
    pub fn next(&mut self, wait: Duration) -> io::Result<Option<Event>> {
        if let Some(event) = self.events.pop_front() {
            return Ok(Some(event));
        }
        let mut poll = libc::pollfd { fd: self.file.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        let ready = unsafe { libc::poll(&mut poll, 1, wait.as_millis() as libc::c_int) };
        if ready < 0 {
            let e = io::Error::last_os_error();
            return if e.kind() == io::ErrorKind::Interrupted { Ok(None) } else { Err(e) };
        }
        if ready == 0 {
            return Ok(None);
        }
        let mut buf = [0u8; 4 * EVENT];
        let n = match self.file.read(&mut buf) {
            Ok(n) => n,
            // A request the computer gave up on: nothing to read, and no answer is due.
            Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.raw_os_error() == Some(libc::EIDRM) => return Ok(None),
            Err(e) => return Err(e),
        };
        self.events.extend(buf[..n].chunks_exact(EVENT).filter_map(|c| c.try_into().ok()).map(parse_event));
        Ok(self.events.pop_front())
    }

    /// Answers a request that brings no data, or the data it brought having been read.
    pub fn ack(&self) -> io::Result<()> {
        check(unsafe { libc::read(self.file.as_raw_fd(), std::ptr::null_mut(), 0) })
    }

    /// Reads the data a request brought, which also answers it.
    pub fn receive(&self, length: u16) -> io::Result<Vec<u8>> {
        let mut buf = vec![0; usize::from(length)];
        let n = unsafe { libc::read(self.file.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
        check(n)?;
        buf.truncate(n as usize);
        Ok(buf)
    }

    /// Turns a request to write down. Going the wrong way is how that's said, and comes
    /// back as an error when it worked.
    pub fn stall(&self) {
        let none = [0u8; 0];
        unsafe { libc::write(self.file.as_raw_fd(), none.as_ptr().cast(), 0) };
    }
}

fn check(n: isize) -> io::Result<()> {
    if n < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

trait Nonblocking {
    fn custom_flags_nonblocking(&mut self) -> &mut Self;
}

impl Nonblocking for fs::OpenOptions {
    fn custom_flags_nonblocking(&mut self) -> &mut Self {
        use std::os::unix::fs::OpenOptionsExt;
        self.custom_flags(libc::O_NONBLOCK)
    }
}

/// An endpoint in use. It can only be set up once the computer has chosen a configuration.
pub struct Endpoint {
    file: File,
}

impl Endpoint {
    /// `name` is its file, like `ep1in`, and the descriptors are as it's put at full
    /// speed and at high speed.
    pub fn open(name: &str, full_speed: &[u8], high_speed: &[u8]) -> io::Result<Endpoint> {
        let mut file = File::options().read(true).write(true).open(format!("{MOUNT}/{name}"))?;
        file.write_all(&message(TAG_ENDPOINT, &[full_speed, high_speed]))?;
        Ok(Endpoint { file })
    }

    /// Hands the computer this, whenever it next asks: until then this blocks, and for as
    /// long as it stays away. Taking the device away ends it with an error.
    pub fn send(&mut self, data: &[u8]) -> io::Result<()> {
        self.file.write_all(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_read_as_the_kernel_lays_them_out() {
        let mut b = [0u8; EVENT];
        b[8..12].copy_from_slice(&SETUP.to_ne_bytes());
        b[..8].copy_from_slice(&[0x81, 6, 0, 0x22, 1, 0, 0x40, 0]);
        let setup = Setup { request_type: 0x81, request: 6, value: 0x2200, index: 1, length: 0x40 };
        assert_eq!(parse_event(&b), Event::Setup(setup));
        b[8..12].copy_from_slice(&DISCONNECT.to_ne_bytes());
        assert_eq!(parse_event(&b), Event::Disconnect);
        b[8..12].copy_from_slice(&99u32.to_ne_bytes());
        assert_eq!(parse_event(&b), Event::Other(99));
    }

    #[test]
    fn replies_are_laid_out_as_the_module_reads_them() {
        let reply = Reply { request_type: 0x81, request: 6, value: 0x2200, index: ANY_INDEX, data: vec![7, 8, 9] };
        let bytes = encode_replies(&[reply]);
        assert_eq!(bytes[..4], 11u32.to_ne_bytes());
        assert_eq!(bytes[4..], [0x81, 6, 0x00, 0x22, 0xff, 0xff, 3, 0, 7, 8, 9]);
    }

    #[test]
    fn a_message_is_its_tag_and_then_the_parts() {
        let m = message(TAG_ENDPOINT, &[&[1, 2], &[3]]);
        assert_eq!(m[..4], TAG_ENDPOINT.to_ne_bytes());
        assert_eq!(m[4..], [1, 2, 3]);
    }
}

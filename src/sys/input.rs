//! Reading Linux input devices (evdev): `event0` is the power button,
//! `event1` the touchscreen.

use std::fs::File;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::time::Duration;

pub const EV_SYN: u16 = 0;
pub const EV_KEY: u16 = 1;
pub const EV_ABS: u16 = 3;
pub const SYN_REPORT: u16 = 0;
pub const SYN_MT_REPORT: u16 = 2;
pub const KEY_POWER: u16 = 116;
pub const ABS_MT_SLOT: u16 = 0x2f;
pub const ABS_MT_POSITION_X: u16 = 0x35;
pub const ABS_MT_POSITION_Y: u16 = 0x36;
pub const ABS_MT_TRACKING_ID: u16 = 0x39;

/// struct timeval (two 32-bit longs), then type, code and value.
const EVENT_SIZE: usize = 16;
// _IOR('E', 0x40 + axis, struct input_absinfo), a 24-byte struct.
const EVIOCGABS_BASE: libc::c_ulong = 0x8018_4540;

#[derive(Clone, Copy, Debug)]
pub struct Event {
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

/// An axis's range, as `struct input_absinfo`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct AbsInfo {
    pub value: i32,
    pub minimum: i32,
    pub maximum: i32,
    pub fuzz: i32,
    pub flat: i32,
    pub resolution: i32,
}

const _: () = assert!(size_of::<AbsInfo>() == 24);

pub struct Device {
    file: File,
}

impl Device {
    pub fn open(path: &str) -> io::Result<Device> {
        Ok(Device { file: File::open(path)? })
    }

    /// Opens `path`, retrying for up to `wait` while it does not exist yet.
    pub fn open_waiting(path: &str, wait: Duration) -> io::Result<Device> {
        let deadline = std::time::Instant::now() + wait;
        loop {
            match Device::open(path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound && std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                result => return result,
            }
        }
    }

    pub fn abs_info(&self, axis: u16) -> io::Result<AbsInfo> {
        let mut info = AbsInfo::default();
        let request = EVIOCGABS_BASE + axis as libc::c_ulong;
        if unsafe { libc::ioctl(self.file.as_raw_fd(), request as _, &mut info) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info)
    }

    /// Waits up to `timeout` (forever with `None`) for events to read.
    pub fn poll(&self, timeout: Option<Duration>) -> io::Result<bool> {
        let ms = timeout.map_or(-1, |t| t.as_millis().min(i32::MAX as u128) as i32);
        let mut pfd = libc::pollfd { fd: self.file.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        match unsafe { libc::poll(&mut pfd, 1, ms) } {
            n if n > 0 => Ok(true),
            0 => Ok(false),
            _ => match io::Error::last_os_error() {
                e if e.kind() == io::ErrorKind::Interrupted => Ok(false),
                e => Err(e),
            },
        }
    }

    /// Reads the queued events, blocking until there is one.
    pub fn read(&mut self) -> io::Result<Vec<Event>> {
        let mut buf = [0u8; EVENT_SIZE * 64];
        let n = self.file.read(&mut buf)?;
        Ok(buf[..n]
            .chunks_exact(EVENT_SIZE)
            .map(|ev| Event {
                kind: u16::from_ne_bytes([ev[8], ev[9]]),
                code: u16::from_ne_bytes([ev[10], ev[11]]),
                value: i32::from_ne_bytes([ev[12], ev[13], ev[14], ev[15]]),
            })
            .collect())
    }
}

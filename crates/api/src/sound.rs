//! `dwindle:sound`: the sound output, for one app at a time. An app claims it with [`open`],
//! at the rate it decodes to, and has it until the [`Output`] goes; another app asking
//! meanwhile is refused. The samples go through a ring in shared memory, as a screen's pixels
//! do: stereo, 16-bit, written by the app and read by the system, which resamples them to the
//! output's rate if it has to and applies the volume. Pausing keeps the claim.
//!
//! The ring is a header, then the samples. The header has the frames written so far, which
//! only the app moves on, the frames read so far, which only the system moves on, and the
//! output's [`Status`]; both counts only grow, and a frame goes at the count's place modulo
//! the ring's size. An eventfd each way says that there's something to look at: one the app
//! signals once it's written frames, one the system signals once it's read some, or its status
//! has changed.

use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::client::{Handle, client};
use crate::wire::Error;

pub const NAME: &str = "dwindle:sound@0.1";
/// `(handle, rate) -> Opened`, with the ring's memfd, the samples' eventfd and the room's
/// eventfd: once the output's connected, which can take seconds.
pub const OPEN: u16 = 0;
/// `handle -> ()`, at once.
pub const PAUSE: u16 = 1;
/// `handle -> ()`, at once.
pub const RESUME: u16 = 2;
/// `handle -> ()`: once every frame written has been played.
pub const DRAIN: u16 = 3;
/// `handle -> ()`, at once: the frames written and not yet played go unplayed.
pub const FLUSH: u16 = 4;
/// `() -> Option<String>`, at once: why there's no output, if there isn't one. A
/// [`crate::changes::Change::Sound`] says when to ask again.
pub const UNAVAILABLE: u16 = 5;

/// Where the header's fields are, and where the samples start.
pub const WRITTEN: usize = 0;
pub const READ: usize = 8;
pub const STATUS: usize = 16;
pub const SAMPLES: usize = 64;
/// Bytes in a frame: two channels of 16 bits.
pub const FRAME: usize = 4;

/// The output, as [`open`] gets it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Opened {
    /// Frames the ring holds.
    pub frames: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Playing,
    Paused,
    /// The output's gone: the headphones went away, or were turned off. Nothing more plays.
    Ended,
}

impl Status {
    pub fn code(self) -> u32 {
        match self {
            Status::Playing => 0,
            Status::Paused => 1,
            Status::Ended => 2,
        }
    }

    pub fn from_code(code: u32) -> Status {
        match code {
            0 => Status::Playing,
            1 => Status::Paused,
            _ => Status::Ended,
        }
    }
}

/// The sound output, claimed. Dropped, it's let go of, and the frames still in the ring go
/// unplayed.
pub struct Output {
    handle: Handle,
    memory: *mut u8,
    length: usize,
    frames: u64,
    samples: OwnedFd,
    room: OwnedFd,
}

// The memory is shared with PID 1, and touched only through atomics and copies.
unsafe impl Send for Output {}
unsafe impl Sync for Output {}

/// Claims the output, for samples at `rate` Hz. Fails if another app has it, or there's
/// nowhere for sound to go.
pub async fn open(rate: u32) -> Result<Output, Error> {
    let handle = client().handle();
    let (opened, fds): (Opened, _) = client().call_taking_fds(NAME, OPEN, &(handle.id(), rate)).await?;
    let [memory, samples, room]: [OwnedFd; 3] = fds.try_into().map_err(|_| Error::BadMessage)?;
    let length = SAMPLES + opened.frames as usize * FRAME;
    let mapped = unsafe { libc::mmap(std::ptr::null_mut(), length, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, memory.as_raw_fd(), 0) };
    if mapped == libc::MAP_FAILED {
        return Err(Error::Failed(format!("mapping the sound ring: {}", std::io::Error::last_os_error())));
    }
    Ok(Output { handle, memory: mapped.cast(), length, frames: u64::from(opened.frames), samples, room })
}

/// Why there's no output, if there isn't one: worded for people, to show them.
pub fn unavailable() -> Option<String> {
    client().call_now(NAME, UNAVAILABLE, &()).unwrap_or_else(|e| Some(e.to_string()))
}

impl Output {
    fn counter(&self, at: usize) -> &AtomicU64 {
        unsafe { &*self.memory.add(at).cast::<AtomicU64>() }
    }

    pub fn status(&self) -> Status {
        Status::from_code(unsafe { &*self.memory.add(STATUS).cast::<AtomicU32>() }.load(Ordering::Acquire))
    }

    /// Frames written so far.
    pub fn written(&self) -> u64 {
        self.counter(WRITTEN).load(Ordering::Acquire)
    }

    /// Frames the system has taken so far, to play.
    pub fn played(&self) -> u64 {
        self.counter(READ).load(Ordering::Acquire)
    }

    /// Writes as much of `pcm` as there's room for now, and says how many frames that was.
    pub fn write(&self, pcm: &[[i16; 2]]) -> usize {
        let (written, read) = (self.written(), self.played());
        let room = self.frames.saturating_sub(written.saturating_sub(read)) as usize;
        let count = room.min(pcm.len());
        for (i, frame) in pcm[..count].iter().enumerate() {
            let at = SAMPLES + ((written + i as u64) % self.frames) as usize * FRAME;
            unsafe {
                self.memory.add(at).cast::<[i16; 2]>().write_unaligned(*frame);
            }
        }
        if count > 0 {
            self.counter(WRITTEN).store(written + count as u64, Ordering::Release);
            signal(&self.samples);
        }
        count
    }

    /// Waits up to `wait` for the system to take some frames, or change the status.
    pub fn wait(&self, wait: Duration) {
        let mut poll = libc::pollfd { fd: self.room.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        if unsafe { libc::poll(&mut poll, 1, wait.as_millis().min(i32::MAX as u128) as libc::c_int) } > 0 {
            let mut count = [0u8; 8];
            unsafe { libc::read(self.room.as_raw_fd(), count.as_mut_ptr().cast(), 8) };
        }
    }

    /// Writes all of `pcm`, waiting for room as it goes; stops early, saying how far it got,
    /// if the output has ended.
    pub fn write_all(&self, mut pcm: &[[i16; 2]]) -> usize {
        let total = pcm.len();
        while !pcm.is_empty() && self.status() != Status::Ended {
            let wrote = self.write(pcm);
            pcm = &pcm[wrote..];
            if !pcm.is_empty() {
                self.wait(Duration::from_millis(100));
            }
        }
        total - pcm.len()
    }

    pub async fn pause(&self) -> Result<(), Error> {
        client().call(NAME, PAUSE, &self.handle.id()).await
    }

    pub async fn resume(&self) -> Result<(), Error> {
        client().call(NAME, RESUME, &self.handle.id()).await
    }

    /// Drops the frames written and not yet played, as for skipping to another track: write
    /// once the decoding that wrote them has stopped.
    pub async fn flush(&self) -> Result<(), Error> {
        client().call(NAME, FLUSH, &self.handle.id()).await
    }

    /// Once every frame written so far has been played.
    pub async fn drain(&self) -> Result<(), Error> {
        client().call(NAME, DRAIN, &self.handle.id()).await
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.memory.cast(), self.length) };
    }
}

/// Adds one to an eventfd.
pub fn signal(fd: &OwnedFd) {
    let one = 1u64.to_ne_bytes();
    unsafe { libc::write(fd.as_raw_fd(), one.as_ptr().cast(), 8) };
}

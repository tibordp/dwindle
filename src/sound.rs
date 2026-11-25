//! Sound: one output, which one app at a time claims, through `dwindle:sound`. For now that's
//! the headphones or speaker connected over Bluetooth, which connect as Bluetooth sees to: the
//! app knows only whether there's an output, and why not if there isn't.
//!
//! The app's samples come through a ring in a sealed memfd (see `dwindle_api::sound`), which a
//! thread here reads, resamples where the output can't take the app's rate, scales by the
//! volume, and pushes into the stream. The app's count of frames written can't be trusted: a
//! count beyond the ring's size is taken as a full ring. While it plays, the system stays
//! awake and the CPU fast; paused, it may sleep, which ends the output as Bluetooth goes off.

use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use dwindle_api::sound::{self as api, Status};

use crate::bluetooth::a2dp::{self, Stream};
use crate::bluetooth::sbc::Rate;
use crate::log;
use crate::power;
use crate::settings::{self, keys};

/// How much the ring holds: half a second at 48 kHz.
const RING_FRAMES: u32 = 24_000;

/// The claim on the output, as the app's handle keeps it: let go of when dropped.
pub struct Claim(Arc<Shared>);

impl Drop for Claim {
    fn drop(&mut self) {
        let mut control = self.0.control.lock().unwrap_or_else(|e| e.into_inner());
        control.released = true;
        self.0.changed.notify_all();
    }
}

struct Control {
    paused: bool,
    /// The frames waiting in the ring are to go unplayed.
    flush: bool,
    released: bool,
    /// The thread has let go of the output.
    done: bool,
}

struct Shared {
    app: String,
    control: Mutex<Control>,
    changed: Condvar,
    ring: Ring,
    /// Signalled by the app once it's written frames.
    samples: OwnedFd,
    /// Signalled here once frames are read, or the status changes.
    room: OwnedFd,
}

/// The app with the output, while one has it.
static ACTIVE: Mutex<Option<Arc<Shared>>> = Mutex::new(None);
/// Held while an output opens, so that two apps asking at once can't both have it.
static OPENING: Mutex<()> = Mutex::new(());

/// The ring, mapped here.
struct Ring {
    memory: *mut u8,
    length: usize,
    frames: u64,
}

unsafe impl Send for Ring {}
unsafe impl Sync for Ring {}

impl Ring {
    fn new(frames: u32) -> io::Result<(Ring, OwnedFd)> {
        let length = api::SAMPLES + frames as usize * api::FRAME;
        let fd = unsafe { libc::memfd_create(c"dwindle-sound".as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        File::from(fd.try_clone()?).set_len(length as u64)?;
        let seals = libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL;
        if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_ADD_SEALS, seals) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let memory = unsafe { libc::mmap(std::ptr::null_mut(), length, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd.as_raw_fd(), 0) };
        if memory == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok((Ring { memory: memory.cast(), length, frames: u64::from(frames) }, fd))
    }

    fn counter(&self, at: usize) -> &AtomicU64 {
        unsafe { &*self.memory.add(at).cast::<AtomicU64>() }
    }

    fn set_status(&self, status: Status) {
        unsafe { &*self.memory.add(api::STATUS).cast::<AtomicU32>() }.store(status.code(), Ordering::Release);
    }

    /// Frames written and not yet read, as far as the app's count can be believed.
    fn waiting(&self) -> u64 {
        let (written, read) = (self.counter(api::WRITTEN).load(Ordering::Acquire), self.counter(api::READ).load(Ordering::Acquire));
        written.saturating_sub(read).min(self.frames)
    }

    /// Every frame waiting, gone unplayed.
    fn flush(&self) {
        let waiting = self.waiting();
        let read = self.counter(api::READ).load(Ordering::Acquire);
        self.counter(api::READ).store(read + waiting, Ordering::Release);
    }

    /// Up to `most` frames, taken from the ring.
    fn take(&self, most: usize) -> Vec<[i16; 2]> {
        let read = self.counter(api::READ).load(Ordering::Acquire);
        let count = (self.waiting() as usize).min(most);
        let frames = (0..count)
            .map(|i| {
                let at = api::SAMPLES + ((read + i as u64) % self.frames) as usize * api::FRAME;
                unsafe { self.memory.add(at).cast::<[i16; 2]>().read_unaligned() }
            })
            .collect();
        self.counter(api::READ).store(read + count as u64, Ordering::Release);
        frames
    }
}

impl Drop for Ring {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.memory.cast(), self.length) };
    }
}

fn eventfd() -> io::Result<OwnedFd> {
    let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Waits up to `wait` for `fd` to be signalled, and takes the signal.
fn waited(fd: &OwnedFd, wait: Duration) -> bool {
    let mut poll = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    if unsafe { libc::poll(&mut poll, 1, wait.as_millis() as libc::c_int) } > 0 {
        let mut count = [0u8; 8];
        unsafe { libc::read(fd.as_raw_fd(), count.as_mut_ptr().cast(), 8) };
        return true;
    }
    false
}

/// The output's rate for an app's: the app's own where the output takes it, which A2DP sinks
/// do at 44.1 and 48 kHz, and 48 kHz otherwise, resampled.
fn output_rate(rate: u32) -> Rate {
    if rate == 44_100 { Rate::Hz44100 } else { Rate::Hz48000 }
}

/// Claims the output for `app`, at `rate`, and connects it. Blocks for as long as connecting
/// takes. Gives the claim, the app's answer, and the ring's memfd and the two eventfds.
pub fn open(app: &str, rate: u32) -> io::Result<(Claim, api::Opened, Vec<OwnedFd>)> {
    if !(8_000..=192_000).contains(&rate) {
        return Err(io::Error::other(format!("{rate} Hz isn't a rate sound plays at")));
    }
    let _opening = OPENING.lock().unwrap_or_else(|e| e.into_inner());
    // An app that's let go of the output, to open it again at another rate, say, waits for
    // the last stream to close; one that hasn't keeps it.
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(active) = active else { break };
        let control = active.control.lock().unwrap_or_else(|e| e.into_inner());
        if control.done {
            break;
        }
        if !control.released {
            return Err(io::Error::other(format!("{} is playing sound; it has the output until it stops", active.app)));
        }
        if Instant::now() > end {
            return Err(io::Error::other("the last sound is still stopping"));
        }
        drop(active.changed.wait_timeout(control, Duration::from_millis(100)));
    }

    if let Some(why) = crate::bluetooth::audio_unavailable() {
        return Err(io::Error::new(io::ErrorKind::NotFound, why));
    }
    let stream = a2dp::acquire(output_rate(rate)).map_err(|e| {
        log!("sound: {app} asked for the output: {e}");
        e
    })?;

    let (ring, memory) = Ring::new(RING_FRAMES)?;
    let (samples, room) = (eventfd()?, eventfd()?);
    let fds = vec![memory, samples.try_clone()?, room.try_clone()?];
    let shared = Arc::new(Shared {
        app: app.to_owned(),
        control: Mutex::new(Control { paused: false, flush: false, released: false, done: false }),
        changed: Condvar::new(),
        ring,
        samples,
        room,
    });
    *ACTIVE.lock().unwrap_or_else(|e| e.into_inner()) = Some(shared.clone());
    log!("sound: {app} has the output, at {rate} Hz");
    let thread = shared.clone();
    std::thread::Builder::new().name("sound".into()).spawn(move || run(&thread, stream, rate))?;
    Ok((Claim(shared), api::Opened { frames: RING_FRAMES }, fds))
}

impl Claim {
    pub fn pause(&self) {
        self.set_paused(true);
    }

    pub fn resume(&self) {
        self.set_paused(false);
    }

    /// Drops the frames waiting in the ring: the thread moves the read count on, as only it
    /// does.
    pub fn flush(&self) {
        self.0.control.lock().unwrap_or_else(|e| e.into_inner()).flush = true;
        self.0.changed.notify_all();
    }

    fn set_paused(&self, paused: bool) {
        log!("sound: {} {}", self.0.app, if paused { "pauses" } else { "resumes" });
        self.0.control.lock().unwrap_or_else(|e| e.into_inner()).paused = paused;
        self.0.changed.notify_all();
    }

    /// Something that waits until every frame written so far is played, or the output's gone.
    pub fn drainer(&self) -> impl FnOnce() + Send + use<> {
        let shared = self.0.clone();
        move || {
            let target = shared.ring.counter(api::WRITTEN).load(Ordering::Acquire);
            loop {
                let control = shared.control.lock().unwrap_or_else(|e| e.into_inner());
                if control.done || shared.ring.counter(api::READ).load(Ordering::Acquire) >= target {
                    break;
                }
                drop(shared.changed.wait_timeout(control, Duration::from_millis(50)));
            }
        }
    }
}

/// The output's volume, as a gain: the setting, 0 to 100, cubed, which sounds about even.
fn gain() -> f32 {
    let volume = settings::get(&keys::SOUND_VOLUME).min(100) as f32 / 100.0;
    volume * volume * volume
}

/// Moves the app's samples into `stream` until the app lets go or the output's gone.
fn run(shared: &Shared, stream: Stream, rate: u32) {
    let output_rate = stream.rate();
    let mut resampler = Resampler::new(rate, output_rate.hz());
    // Fast while it plays: at the bus's low frequency the UART only just carries the stream.
    // Whether the system stays up for it is the app's to say. It starts out playing.
    let take_hold = || power::hold(format!("sound {}", shared.app)).fast_cpu();
    let mut hold = Some(take_hold());
    let mut playing = true;
    // None while paused after the sink closed the stream: it's opened again on resuming.
    let mut stream = Some(stream);
    let mut last = String::new();
    let result: io::Result<()> = (|| {
        loop {
            let (paused, released) = {
                let mut control = shared.control.lock().unwrap_or_else(|e| e.into_inner());
                if std::mem::take(&mut control.flush) {
                    shared.ring.flush();
                    api::signal(&shared.room);
                }
                (control.paused, control.released)
            };
            if released {
                return Ok(());
            }
            if stream.as_ref().is_some_and(Stream::ended) {
                let ended = stream.take().map(Stream::close).unwrap_or_default();
                if !paused {
                    last = ended;
                    return Ok(());
                }
                // Some sinks close a stream that's been paused a while.
                log!("sound: the sink closed the paused stream; it starts again on resuming; {ended}");
            }
            if paused && playing {
                if let Some(stream) = &mut stream {
                    stream.pause()?;
                }
                hold = None;
                playing = false;
                shared.ring.set_status(Status::Paused);
                api::signal(&shared.room);
            } else if !paused && !playing {
                hold = Some(take_hold());
                let resumed = match &mut stream {
                    Some(stream) => stream.resume(),
                    None => Err(io::Error::other("closed")),
                };
                if let Err(e) = resumed {
                    log!("sound: resuming: {e}; starting a stream again");
                    let again = a2dp::acquire(output_rate)?;
                    resampler = Resampler::new(rate, again.rate().hz());
                    stream = Some(again);
                }
                playing = true;
                shared.ring.set_status(Status::Playing);
                api::signal(&shared.room);
            }
            let Some(live) = stream.as_mut() else {
                let control = shared.control.lock().unwrap_or_else(|e| e.into_inner());
                drop(shared.changed.wait_timeout(control, Duration::from_millis(100)));
                continue;
            };
            if paused {
                let control = shared.control.lock().unwrap_or_else(|e| e.into_inner());
                drop(shared.changed.wait_timeout(control, Duration::from_millis(100)));
                continue;
            }
            let frames = shared.ring.take(live.packet_samples());
            if frames.is_empty() {
                waited(&shared.samples, Duration::from_millis(20));
                continue;
            }
            api::signal(&shared.room);
            shared.changed.notify_all();
            let gain = gain();
            let frames: Vec<[i16; 2]> = resampler.run(&frames).into_iter().map(|[l, r]| [scale(l, gain), scale(r, gain)]).collect();
            live.push(&frames)?;
        }
    })();
    if let Err(e) = result {
        log!("sound: {}: {e}", shared.app);
    }
    drop(hold);
    shared.ring.set_status(Status::Ended);
    api::signal(&shared.room);
    if let Some(stream) = stream {
        last = stream.close();
    }
    log!("sound: {} let go of the output; {last}", shared.app);
    let mut control = shared.control.lock().unwrap_or_else(|e| e.into_inner());
    control.done = true;
    shared.changed.notify_all();
}

fn scale(sample: i16, gain: f32) -> i16 {
    (f32::from(sample) * gain) as i16
}

/// Taps of the resampling filter, and phases of it between one input sample and the next.
const TAPS: usize = 32;
const PHASES: usize = 128;

/// One rate to another, by a windowed-sinc filter: for each sample out, the input around where
/// it falls, weighed by the filter at that phase. The filter passes up to just below half the
/// lower of the two rates, so nothing above that folds back into the audible band. Nothing at all
/// happens where the rates are the same.
struct Resampler {
    /// Input samples a sample out moves on by.
    step: f64,
    /// Where the next sample out falls in `history`.
    at: f64,
    /// Input not yet left behind: the filter's span around `at`.
    history: Vec<[f32; 2]>,
    /// The filter's taps, a row for each phase.
    filter: Vec<[f32; TAPS]>,
}

impl Resampler {
    fn new(from: u32, to: u32) -> Resampler {
        let step = f64::from(from) / f64::from(to);
        // Below the lower rate's half, with a little room for the filter's slope.
        let cutoff = 0.92 * (1.0 / step).min(1.0);
        let half = (TAPS / 2) as f64;
        let filter = (0..=PHASES)
            .map(|phase| {
                let frac = phase as f64 / PHASES as f64;
                let mut taps = [0f64; TAPS];
                for (k, tap) in taps.iter_mut().enumerate() {
                    // How far this tap's sample is from where the sample out falls.
                    let d = k as f64 - (half - 1.0) - frac;
                    let x = std::f64::consts::PI * cutoff * d;
                    let sinc = if x.abs() < 1e-9 { 1.0 } else { x.sin() / x };
                    // Blackman, over the filter's span.
                    let w = (d + half) / (2.0 * half);
                    let window = 0.42 - 0.5 * (2.0 * std::f64::consts::PI * w).cos() + 0.08 * (4.0 * std::f64::consts::PI * w).cos();
                    *tap = cutoff * sinc * window.max(0.0);
                }
                // Unity gain at 0 Hz, whatever the phase.
                let sum: f64 = taps.iter().sum();
                taps.map(|t| (t / sum) as f32)
            })
            .collect();
        Resampler { step, at: half - 1.0, history: vec![[0.0; 2]; TAPS / 2 - 1], filter }
    }

    fn run(&mut self, input: &[[i16; 2]]) -> Vec<[i16; 2]> {
        if self.step == 1.0 {
            return input.to_vec();
        }
        self.history.extend(input.iter().map(|&[l, r]| [f32::from(l), f32::from(r)]));
        let mut out = Vec::with_capacity((input.len() as f64 / self.step) as usize + 2);
        let lead = TAPS / 2 - 1;
        while (self.at as usize) + TAPS / 2 < self.history.len() {
            let centre = self.at as usize;
            let phase = ((self.at - centre as f64) * PHASES as f64).round() as usize;
            let taps = &self.filter[phase];
            let span = &self.history[centre - lead..centre - lead + TAPS];
            let (mut l, mut r) = (0f32, 0f32);
            for (tap, sample) in taps.iter().zip(span) {
                l += tap * sample[0];
                r += tap * sample[1];
            }
            out.push([l.round().clamp(-32768.0, 32767.0) as i16, r.round().clamp(-32768.0, 32767.0) as i16]);
            self.at += self.step;
        }
        // The samples behind the filter's span go.
        let behind = (self.at as usize).saturating_sub(lead);
        self.history.drain(..behind);
        self.at -= behind as f64;
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_rate_passes_through() {
        let mut same = Resampler::new(48_000, 48_000);
        assert_eq!(same.run(&[[1, 2], [3, 4]]), [[1, 2], [3, 4]]);
    }

    #[test]
    fn resampling_keeps_time() {
        // Less the filter's half span, which stays behind until more comes.
        let mut down = Resampler::new(96_000, 48_000);
        let input: Vec<[i16; 2]> = (0..9600).map(|i| [i as i16, 0]).collect();
        let out: usize = input.chunks(1000).map(|c| down.run(c).len()).sum();
        assert!((4800 - TAPS..=4801).contains(&out), "{out}");
        let mut up = Resampler::new(32_000, 48_000);
        let out: usize = (0..10).map(|_| up.run(&[[0, 0]; 320]).len()).sum();
        assert!((4800 - TAPS * 2..=4801).contains(&out), "{out}");
    }

    /// A tone through 48 to 44.1 kHz in blocks: its level and its frequency come out the same.
    #[test]
    fn a_tone_keeps_its_level_and_pitch() {
        let tone = |rate: f64, n: usize| (0.6 * 32767.0 * (2.0 * std::f64::consts::PI * 1000.0 * n as f64 / rate).sin()) as i16;
        let input: Vec<[i16; 2]> = (0..96_000).map(|n| [tone(48_000.0, n), 0]).collect();
        let mut resampler = Resampler::new(48_000, 44_100);
        let out: Vec<[i16; 2]> = input.chunks(941).flat_map(|c| resampler.run(c)).collect();
        // Past the start, as loud as it went in.
        let signal: f64 = out.iter().skip(1000).take(40_000).map(|s| f64::from(s[0]).powi(2)).sum();
        let rms = (signal / 40_000.0).sqrt();
        assert!((rms - 0.6 * 32767.0 / 2f64.sqrt()).abs() < 200.0, "{rms}");
        // The frequency: a second at 44.1 kHz has a thousand upward crossings of zero.
        let crossings = out.windows(2).skip(1000).take(44_100).filter(|w| w[0][0] < 0 && w[1][0] >= 0).count();
        assert!((999..=1001).contains(&crossings), "{crossings}");
    }

    #[test]
    fn a_ring_believes_no_more_than_it_holds() {
        let (ring, _fd) = Ring::new(16).unwrap();
        ring.counter(api::WRITTEN).store(1_000, Ordering::Release);
        assert_eq!(ring.waiting(), 16);
        assert_eq!(ring.take(100).len(), 16);
        ring.counter(api::WRITTEN).store(3, Ordering::Release);
        assert_eq!(ring.waiting(), 0, "a count that went backwards");
    }
}

/// Why there's no output, if there isn't one.
pub fn unavailable() -> Option<String> {
    crate::bluetooth::audio_unavailable()
}

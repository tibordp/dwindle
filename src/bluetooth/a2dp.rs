//! A2DP's source: audio to a connected sink, such as headphones, as SBC.
//!
//! A sink is a [`Link`]: AVDTP's signalling channel, an L2CAP channel on PSM 25, which either
//! end opens. Headphones that are switched on connect to the Dwindle themselves, find its one
//! endpoint, configure it and open a stream; the Dwindle connects to a paired sink itself as
//! Bluetooth comes on. A thread for each link answers the sink's signals while nothing plays.
//! The stream is a second L2CAP channel to the same PSM, opened by whichever end configured it,
//! which carries RTP packets of SBC frames, paced to the clock.
//!
//! The sound facility [acquires](acquire) a [`Stream`] on the link at the rate it wants, which
//! configures the stream again if it's at another, and starts it; letting go suspends it, and
//! the link stays, for the next.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::hci;
use super::sbc::{self, Encoder, Rate};
use crate::changes::{self, Change};
use crate::log;

const BTPROTO_L2CAP: libc::c_int = 0;
const SOL_BLUETOOTH: libc::c_int = 274;
const BT_SECURITY: libc::c_int = 4;
/// Authenticated with the link key from pairing, and encrypted.
const BT_SECURITY_MEDIUM: u8 = 2;
const SOL_L2CAP: libc::c_int = 6;
const L2CAP_OPTIONS: libc::c_int = 1;
const AVDTP_PSM: u16 = 0x19;

// AVDTP's signals.
const DISCOVER: u8 = 0x01;
const GET_CAPABILITIES: u8 = 0x02;
const SET_CONFIGURATION: u8 = 0x03;
const GET_CONFIGURATION: u8 = 0x04;
const OPEN: u8 = 0x06;
const START: u8 = 0x07;
const CLOSE: u8 = 0x08;
const SUSPEND: u8 = 0x09;
const ABORT: u8 = 0x0a;
const GET_ALL_CAPABILITIES: u8 = 0x0c;
const DELAY_REPORT: u8 = 0x0d;

// Its message types.
const COMMAND: u8 = 0;
const GENERAL_REJECT: u8 = 1;
const ACCEPT: u8 = 2;
const REJECT: u8 = 3;

// Service categories, in capabilities and configurations.
const MEDIA_TRANSPORT: u8 = 1;
const MEDIA_CODEC: u8 = 7;
const AUDIO: u8 = 0;
const SBC: u8 = 0;
const SINK: u8 = 1;
/// The error for a configuration of an endpoint that has one already.
const SEP_IN_USE: u8 = 0x13;

/// Our one stream endpoint: an SBC source.
const OUR_SEID: u8 = 1;
/// The bitpool for high quality, as most sources use: about 330 kbit/s at 44.1 kHz.
const BITPOOL: u8 = 53;

/// How long a signal has to be answered.
const SIGNAL_TIME: Duration = Duration::from_secs(5);
/// How long a sink that opened a stream has to connect its channel.
const TRANSPORT_TIME: Duration = Duration::from_secs(3);

/// Our endpoint's capabilities, as an SBC Codec Information Element: the rates, the channel
/// mode, block length, subband count and allocation the encoder has, and bitpools 2 to 53.
const OUR_SBC: [u8; 4] = [0x20 | 0x10 | 0x01, 0x10 | 0x04 | 0x01, 2, BITPOOL];

fn l2cap_socket() -> io::Result<File> {
    let fd = unsafe { libc::socket(super::AF_BLUETOOTH, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, BTPROTO_L2CAP) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let socket = unsafe { File::from_raw_fd(fd) };
    let security = [BT_SECURITY_MEDIUM, 0];
    check(unsafe { libc::setsockopt(fd, SOL_BLUETOOTH, BT_SECURITY, security.as_ptr().cast(), 2) }, "asking for encryption")?;
    Ok(socket)
}

/// `struct sockaddr_l2`: the family, the PSM, the address, a channel id of 0 and the address's
/// type.
fn sockaddr(address: &[u8; 6], psm: u16) -> [u8; 14] {
    let mut sockaddr = [0u8; 14];
    sockaddr[..2].copy_from_slice(&(super::AF_BLUETOOTH as u16).to_ne_bytes());
    sockaddr[2..4].copy_from_slice(&psm.to_le_bytes());
    sockaddr[4..10].copy_from_slice(address);
    sockaddr
}

/// An L2CAP channel to `address` on `psm`, authenticated and encrypted.
fn connect(address: &[u8; 6], psm: u16) -> io::Result<File> {
    let socket = l2cap_socket()?;
    let timeout = libc::timeval { tv_sec: 10, tv_usec: 0 };
    check(unsafe { libc::setsockopt(socket.as_raw_fd(), libc::SOL_SOCKET, libc::SO_SNDTIMEO, (&raw const timeout).cast(), size_of::<libc::timeval>() as libc::socklen_t) }, "setting a time limit")?;
    let sockaddr = sockaddr(address, psm);
    if unsafe { libc::connect(socket.as_raw_fd(), sockaddr.as_ptr().cast(), sockaddr.len() as libc::socklen_t) } < 0 {
        let e = io::Error::last_os_error();
        let address = hci::format_address(address);
        return Err(match e.raw_os_error() {
            Some(libc::EHOSTDOWN) => io::Error::new(io::ErrorKind::HostUnreachable, format!("{address} didn't answer; it may be off, or out of range")),
            _ => io::Error::new(e.kind(), format!("connecting to {address}: {e}")),
        });
    }
    Ok(socket)
}

/// The largest packet the other end takes on `socket`: the outgoing MTU in
/// `struct l2cap_options`, which comes first.
fn outgoing_mtu(socket: &File) -> io::Result<usize> {
    let mut options = [0u8; 12];
    let mut length = options.len() as libc::socklen_t;
    check(unsafe { libc::getsockopt(socket.as_raw_fd(), SOL_L2CAP, L2CAP_OPTIONS, options.as_mut_ptr().cast(), &mut length) }, "reading the MTU")?;
    Ok(u16::from_ne_bytes([options[0], options[1]]) as usize)
}

fn check(result: libc::c_int, doing: &str) -> io::Result<()> {
    if result < 0 {
        let e = io::Error::last_os_error();
        return Err(io::Error::new(e.kind(), format!("{doing}: {e}")));
    }
    Ok(())
}

fn readable(socket: &File, timeout: Duration) -> bool {
    let mut poll = libc::pollfd { fd: socket.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    unsafe { libc::poll(&mut poll, 1, timeout.as_millis() as libc::c_int) > 0 }
}

/// The stream as configured, by us or by the sink.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Configured {
    /// The sink's endpoint.
    seid: u8,
    element: [u8; 4],
    rate: Rate,
    bitpool: u8,
}

impl Configured {
    /// The configuration, as Get Configuration answers it.
    fn capabilities(&self) -> Vec<u8> {
        let mut out = vec![MEDIA_TRANSPORT, 0, MEDIA_CODEC, 6, AUDIO << 4, SBC];
        out.extend_from_slice(&self.element);
        out
    }
}

/// A configuration of our endpoint that the encoder can make: the rate, and the highest
/// bitpool it allows.
fn accepts(element: [u8; 4]) -> Option<(Rate, u8)> {
    let rate = match element[0] & 0xf0 {
        0x20 => Rate::Hz44100,
        0x10 => Rate::Hz48000,
        _ => return None,
    };
    (element[0] & 0x0f == 0x01 && element[1] == 0x10 | 0x04 | 0x01 && element[3] >= 2).then_some((rate, element[3].min(BITPOOL)))
}

/// AVDTP's signalling channel, and the state of the stream on it.
struct Signalling {
    socket: File,
    label: u8,
    configured: Option<Configured>,
    /// The sink has paused the stream, which it can.
    suspended: bool,
    /// The delay it last reported, in tenths of a millisecond.
    delay: Option<u16>,
    /// The channel's gone.
    closed: bool,
}

impl Signalling {
    /// Sends a command and waits for its answer, answering the sink's own commands meanwhile.
    /// A rejection is an error, with its code.
    fn command(&mut self, signal: u8, params: &[u8]) -> io::Result<Vec<u8>> {
        self.label = (self.label + 1) & 0x0f;
        let mut packet = vec![self.label << 4 | COMMAND, signal];
        packet.extend_from_slice(params);
        self.socket.write_all(&packet)?;
        let end = Instant::now() + SIGNAL_TIME;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() || !readable(&self.socket, left) {
                return Err(io::Error::new(io::ErrorKind::TimedOut, format!("the sink didn't answer {}", signal_name(signal))));
            }
            let message = self.receive()?;
            let [header, id, rest @ ..] = message.as_slice() else { continue };
            let (label, kind, id) = (header >> 4, header & 0x03, id & 0x3f);
            if kind == COMMAND {
                self.answer(label, id, rest)?;
                continue;
            }
            if label != self.label || id != signal {
                continue;
            }
            return match kind {
                ACCEPT => Ok(rest.to_vec()),
                // Set Configuration's rejection names the category first, then the error.
                REJECT => Err(io::Error::other(format!("the sink refused {}: error {:#04x}", signal_name(signal), rest.last().copied().unwrap_or(0)))),
                _ => Err(io::Error::other(format!("the sink doesn't know {}", signal_name(signal)))),
            };
        }
    }

    fn receive(&mut self) -> io::Result<Vec<u8>> {
        let mut buffer = [0u8; 1024];
        let n = self.socket.read(&mut buffer)?;
        if n == 0 {
            self.closed = true;
            return Err(io::Error::new(io::ErrorKind::ConnectionAborted, "the sink closed the connection"));
        }
        Ok(buffer[..n].to_vec())
    }

    /// Answers the sink's commands since the last time, without waiting.
    fn answer_pending(&mut self) -> io::Result<()> {
        while readable(&self.socket, Duration::ZERO) {
            let message = self.receive()?;
            if let [header, id, rest @ ..] = message.as_slice()
                && header & 0x03 == COMMAND
            {
                let (label, id, rest) = (header >> 4, id & 0x3f, rest.to_vec());
                self.answer(label, id, &rest)?;
            }
        }
        Ok(())
    }

    /// Answers a command of the sink's: about our endpoint, its configuration, or a change to
    /// the stream.
    fn answer(&mut self, label: u8, signal: u8, params: &[u8]) -> io::Result<()> {
        let reply = |kind: u8, body: &[u8]| {
            let mut packet = vec![label << 4 | kind, signal];
            packet.extend_from_slice(body);
            packet
        };
        let accept = |body: &[u8]| reply(ACCEPT, body);
        let packet = match signal {
            DISCOVER => accept(&[OUR_SEID << 2 | u8::from(self.configured.is_some()) << 1, AUDIO << 4]),
            GET_CAPABILITIES | GET_ALL_CAPABILITIES => accept(&[MEDIA_TRANSPORT, 0, MEDIA_CODEC, 6, AUDIO << 4, SBC, OUR_SBC[0], OUR_SBC[1], OUR_SBC[2], OUR_SBC[3]]),
            GET_CONFIGURATION => accept(&self.configured.map(|c| c.capabilities()).unwrap_or_default()),
            SET_CONFIGURATION => {
                // Our endpoint, the sink's, then the configuration.
                let theirs = params.get(1).map(|s| s >> 2);
                let element = params.get(2..).and_then(sbc_in);
                match (self.configured, theirs, element.and_then(|e| accepts(e).map(|a| (e, a)))) {
                    (Some(_), ..) => reply(REJECT, &[0, SEP_IN_USE]),
                    (None, Some(seid), Some((element, (rate, bitpool)))) => {
                        log!("bluetooth: the sink configured SBC at {} Hz, bitpool {bitpool}", rate.hz());
                        self.configured = Some(Configured { seid, element, rate, bitpool });
                        accept(&[])
                    }
                    // The codec, unsupported.
                    _ => reply(REJECT, &[MEDIA_CODEC, 0xc1]),
                }
            }
            OPEN => accept(&[]),
            START => {
                self.suspended = false;
                accept(&[])
            }
            SUSPEND => {
                self.suspended = true;
                accept(&[])
            }
            CLOSE | ABORT => {
                log!("bluetooth: the sink {} the stream", if signal == CLOSE { "closed" } else { "aborted" });
                self.configured = None;
                accept(&[])
            }
            DELAY_REPORT => {
                self.delay = params.get(1..3).map(|d| u16::from_be_bytes([d[0], d[1]]));
                accept(&[])
            }
            _ => vec![label << 4 | GENERAL_REJECT, signal],
        };
        self.socket.write_all(&packet)
    }
}

fn signal_name(signal: u8) -> &'static str {
    match signal {
        DISCOVER => "discovering its endpoints",
        GET_CAPABILITIES => "asking for an endpoint's capabilities",
        SET_CONFIGURATION => "the configuration",
        OPEN => "opening the stream",
        START => "starting the stream",
        CLOSE => "closing the stream",
        SUSPEND => "pausing the stream",
        _ => "a signal",
    }
}

/// A sink, connected: its signalling channel, and its stream's channel once there is one.
pub struct Link {
    address: [u8; 6],
    pub name: String,
    signalling: Mutex<Signalling>,
    transport: Mutex<Option<File>>,
    /// Signalled when the transport comes.
    arrived: Condvar,
    /// A [`Stream`] has the link.
    busy: AtomicBool,
    gone: AtomicBool,
}

/// The sinks connected.
static LINKS: Mutex<Vec<Arc<Link>>> = Mutex::new(Vec::new());

fn links() -> std::sync::MutexGuard<'static, Vec<Arc<Link>>> {
    LINKS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The name of the sink connected, if one is.
pub fn connected() -> Option<String> {
    links().iter().find(|l| !l.gone.load(Ordering::SeqCst)).map(|l| l.name.clone())
}

/// Whether a link to `address` is up.
pub fn is_connected(address: &[u8; 6]) -> bool {
    links().iter().any(|l| l.address == *address && !l.gone.load(Ordering::SeqCst))
}

impl Link {
    /// A link on a signalling channel just opened, by either end, with a thread that answers
    /// the sink.
    fn start(address: [u8; 6], socket: File) -> Arc<Link> {
        let name = super::device_name(&address);
        let link = Arc::new(Link {
            address,
            name,
            signalling: Mutex::new(Signalling { socket, label: 0, configured: None, suspended: false, delay: None, closed: false }),
            transport: Mutex::new(None),
            arrived: Condvar::new(),
            busy: AtomicBool::new(false),
            gone: AtomicBool::new(false),
        });
        links().push(link.clone());
        log!("bluetooth: {} is connected for audio", link.name);
        changes::notify(Change::Bluetooth);
        changes::notify(Change::Sound);
        let thread = link.clone();
        let started = std::thread::Builder::new().name("bluetooth link".into()).spawn(move || thread.answer());
        if let Err(e) = started {
            log!("bluetooth: {e}");
        }
        link
    }

    fn signalling(&self) -> std::sync::MutexGuard<'_, Signalling> {
        self.signalling.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Answers the sink while the link's up, then takes it from the list.
    fn answer(&self) {
        let fd = self.signalling().socket.as_raw_fd();
        loop {
            let mut poll = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            if unsafe { libc::poll(&mut poll, 1, 1000) } < 1 {
                continue;
            }
            let mut signalling = self.signalling();
            let result = signalling.answer_pending();
            if result.is_err() || signalling.closed {
                break;
            }
            // A stream with no transport lets go of the one it had.
            if signalling.configured.is_none() {
                drop(signalling);
                if !self.busy.load(Ordering::SeqCst) {
                    *self.transport.lock().unwrap_or_else(|e| e.into_inner()) = None;
                }
            }
        }
        self.gone.store(true, Ordering::SeqCst);
        self.arrived.notify_all();
        links().retain(|l| !std::ptr::eq(&**l, self));
        log!("bluetooth: {} is no longer connected for audio", self.name);
        changes::notify(Change::Bluetooth);
        changes::notify(Change::Sound);
    }

    /// The stream's channel, as the sink opens it, after it's opened the stream.
    fn transport_arrived(&self, socket: File) {
        *self.transport.lock().unwrap_or_else(|e| e.into_inner()) = Some(socket);
        self.arrived.notify_all();
    }

    /// The stream, configured and opened, with its channel: as the sink left it, whatever its
    /// rate, as configuring it again makes some sinks chime; at `rate` if there's none yet.
    /// Gives the configuration and the channel.
    fn ready(&self, rate: Rate) -> io::Result<(Configured, File)> {
        let mut signalling = self.signalling();
        if let Some(configured) = signalling.configured {
            {
                drop(signalling);
                // A sink that's just opened the stream may still be connecting its channel.
                let transport = self.transport.lock().unwrap_or_else(|e| e.into_inner());
                let (transport, _) = self.arrived.wait_timeout_while(transport, TRANSPORT_TIME, |t| t.is_none() && !self.gone.load(Ordering::SeqCst)).unwrap_or_else(|e| e.into_inner());
                if let Some(transport) = transport.as_ref() {
                    return Ok((configured, transport.try_clone()?));
                }
                drop(transport);
                signalling = self.signalling();
            }
            // A stream with no channel: closed, to be configured afresh.
            let _ = signalling.command(CLOSE, &[configured.seid << 2]);
            signalling.configured = None;
            *self.transport.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }

        // The sink's endpoints, and the first audio sink among them that takes SBC.
        let endpoints = signalling.command(DISCOVER, &[])?;
        let mut sink = None;
        for entry in endpoints.chunks_exact(2) {
            let (seid, in_use, media, kind) = (entry[0] >> 2, entry[0] & 0x02 != 0, entry[1] >> 4, (entry[1] >> 3) & 1);
            if in_use || media != AUDIO || kind != SINK {
                continue;
            }
            let capabilities = signalling.command(GET_CAPABILITIES, &[seid << 2])?;
            if let Some(sbc) = sbc_in(&capabilities) {
                sink = Some(Endpoint { seid, sbc });
                break;
            }
        }
        let sink = sink.ok_or_else(|| io::Error::other(format!("{} has no free SBC sink", self.name)))?;
        let (element, bitpool) = configure(sink.sbc, rate).ok_or_else(|| io::Error::other(format!("{} can't take SBC at {} Hz in joint stereo", self.name, rate.hz())))?;
        let configured = Configured { seid: sink.seid, element, rate, bitpool };
        let mut params = vec![sink.seid << 2, OUR_SEID << 2];
        params.extend_from_slice(&configured.capabilities());
        signalling.command(SET_CONFIGURATION, &params)?;
        signalling.configured = Some(configured);
        signalling.command(OPEN, &[sink.seid << 2])?;
        drop(signalling);
        let transport = connect(&self.address, AVDTP_PSM)?;
        let copy = transport.try_clone()?;
        *self.transport.lock().unwrap_or_else(|e| e.into_inner()) = Some(transport);
        Ok((configured, copy))
    }
}

/// Connects to the paired sink at `address`, as Bluetooth comes on.
pub fn connect_sink(address: &[u8; 6]) -> io::Result<()> {
    if is_connected(address) {
        return Ok(());
    }
    let socket = connect(address, AVDTP_PSM)?;
    Link::start(*address, socket);
    Ok(())
}

/// Listens on AVDTP's PSM for as long as dwindle runs, for sinks that connect themselves: a
/// sink's first channel is its signalling, and the next, once it's opened a stream, the
/// stream's. Only paired devices can connect at all.
pub fn listen() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let result = (|| -> io::Result<()> {
            let listener = l2cap_socket()?;
            let any = sockaddr(&[0; 6], AVDTP_PSM);
            check(unsafe { libc::bind(listener.as_raw_fd(), any.as_ptr().cast(), any.len() as libc::socklen_t) }, "listening for AVDTP")?;
            check(unsafe { libc::listen(listener.as_raw_fd(), 4) }, "listening for AVDTP")?;
            std::thread::Builder::new().name("bluetooth avdtp".into()).spawn(move || {
                loop {
                    let mut peer = [0u8; 14];
                    let mut length = peer.len() as libc::socklen_t;
                    let fd = unsafe { libc::accept4(listener.as_raw_fd(), peer.as_mut_ptr().cast(), &mut length, libc::SOCK_CLOEXEC) };
                    if fd < 0 {
                        log!("bluetooth: AVDTP: {}", io::Error::last_os_error());
                        std::thread::sleep(Duration::from_secs(1));
                        continue;
                    }
                    let socket = File::from(unsafe { OwnedFd::from_raw_fd(fd) });
                    let address: [u8; 6] = peer[4..10].try_into().unwrap();
                    let link = links().iter().find(|l| l.address == address && !l.gone.load(Ordering::SeqCst)).cloned();
                    match link {
                        Some(link) => link.transport_arrived(socket),
                        None => {
                            Link::start(address, socket);
                        }
                    }
                }
            })?;
            Ok(())
        })();
        if let Err(e) = result {
            log!("bluetooth: AVDTP: {e}");
        }
    });
}

/// A stream on the connected sink, started: at the rate it's configured for, or at `rate` if it
/// isn't configured yet. Fails if no sink is connected, or one already has a stream.
pub fn acquire(rate: Rate) -> io::Result<Stream> {
    let link = links().iter().find(|l| !l.gone.load(Ordering::SeqCst)).cloned();
    let link = link.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no headphones or speaker is connected"))?;
    if link.busy.swap(true, Ordering::SeqCst) {
        return Err(io::Error::other(format!("{} is playing already", link.name)));
    }
    match Stream::start(link.clone(), rate) {
        Ok(stream) => Ok(stream),
        Err(e) => {
            link.busy.store(false, Ordering::SeqCst);
            Err(e)
        }
    }
}

/// A sink's SBC endpoint: its id, and the SBC it takes.
struct Endpoint {
    seid: u8,
    sbc: [u8; 4],
}

/// The SBC Codec Information Element in capabilities, if they have SBC: categories, each with
/// its length, the media codec's being the media type, the codec type and its element.
fn sbc_in(capabilities: &[u8]) -> Option<[u8; 4]> {
    let mut rest = capabilities;
    while let [category, length, tail @ ..] = rest {
        let value = tail.get(..*length as usize)?;
        if *category == MEDIA_CODEC && value.len() == 6 && value[0] >> 4 == AUDIO && value[1] == SBC {
            return value[2..6].try_into().ok();
        }
        rest = &tail[*length as usize..];
    }
    None
}

/// Our configuration for a sink that takes `theirs`: the rate `rate`, joint stereo, 16 blocks,
/// 8 subbands, loudness, and the highest bitpool both take. `None` if the sink can't take it.
fn configure(theirs: [u8; 4], rate: Rate) -> Option<([u8; 4], u8)> {
    let rate_bit = match rate {
        Rate::Hz44100 => 0x20,
        Rate::Hz48000 => 0x10,
    };
    let needed = [(theirs[0], rate_bit), (theirs[0], 0x01), (theirs[1], 0x10), (theirs[1], 0x04), (theirs[1], 0x01)];
    if needed.iter().any(|(have, bit)| have & bit == 0) {
        return None;
    }
    let (min, max) = (theirs[2].max(2), theirs[3].min(BITPOOL));
    if min > max {
        return None;
    }
    Some(([rate_bit | 0x01, 0x10 | 0x04 | 0x01, min, max], max))
}

/// Where the audio comes from: stereo samples at a rate, a frame at a time.
pub trait Source {
    fn rate(&self) -> Rate;
    /// The next [`sbc::FRAME_SAMPLES`] samples, or `None` at the end.
    fn frame(&mut self) -> Option<Vec<[i16; 2]>>;
}

/// A tone: 440 Hz on the left and 660 Hz on the right, quiet (about −24 dBFS), fading in
/// and out, for `length`.
pub struct Tone {
    at: usize,
    samples: usize,
}

impl Tone {
    pub fn new(length: Duration) -> Tone {
        Tone { at: 0, samples: (length.as_secs_f64() * 44_100.0) as usize }
    }
}

impl Source for Tone {
    fn rate(&self) -> Rate {
        Rate::Hz44100
    }

    fn frame(&mut self) -> Option<Vec<[i16; 2]>> {
        if self.at >= self.samples {
            return None;
        }
        let fade = 4410.0;
        let frame = (self.at..self.at + sbc::FRAME_SAMPLES)
            .map(|n| {
                let t = n as f32 / 44_100.0;
                let gain = 2000.0 * (n as f32 / fade).min(1.0).min(self.samples.saturating_sub(n) as f32 / fade);
                let l = (t * 440.0 * std::f32::consts::TAU).sin() * gain;
                let r = (t * 660.0 * std::f32::consts::TAU).sin() * gain;
                [l as i16, r as i16]
            })
            .collect();
        self.at += sbc::FRAME_SAMPLES;
        Some(frame)
    }
}

/// A WAV file of 16-bit PCM, mono or stereo, at 44.1 or 48 kHz.
pub struct Wav {
    rate: Rate,
    channels: usize,
    data: Vec<u8>,
    at: usize,
}

impl Wav {
    pub fn parse(bytes: Vec<u8>) -> io::Result<Wav> {
        let bad = |why: &str| io::Error::new(io::ErrorKind::InvalidData, why.to_owned());
        if bytes.get(..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
            return Err(bad("not a WAV file"));
        }
        let (mut format, mut data) = (None, None);
        let mut at = 12;
        while let Some(header) = bytes.get(at..at + 8) {
            let length = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
            let body = bytes.get(at + 8..(at + 8 + length).min(bytes.len())).unwrap_or_default();
            match &header[..4] {
                b"fmt " => format = Some(body.to_vec()),
                b"data" => data = Some((at + 8, body.len())),
                _ => {}
            }
            at += 8 + length + length % 2;
        }
        let format = format.ok_or_else(|| bad("a WAV file with no format"))?;
        let (start, length) = data.ok_or_else(|| bad("a WAV file with no samples"))?;
        let field = |i: usize| format.get(i..i + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
        let (kind, channels, bits) = (field(0), field(2), field(14));
        let hz = format.get(4..8).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
        if kind != Some(1) || bits != Some(16) {
            return Err(bad("only 16-bit PCM WAV files play"));
        }
        let rate = match hz {
            Some(44_100) => Rate::Hz44100,
            Some(48_000) => Rate::Hz48000,
            _ => return Err(bad("only WAV files at 44.1 or 48 kHz play")),
        };
        let channels = match channels {
            Some(c @ (1 | 2)) => c as usize,
            _ => return Err(bad("only mono and stereo WAV files play")),
        };
        let mut bytes = bytes;
        bytes.truncate(start + length);
        bytes.drain(..start);
        Ok(Wav { rate, channels, data: bytes, at: 0 })
    }
}

impl Source for Wav {
    fn rate(&self) -> Rate {
        self.rate
    }

    fn frame(&mut self) -> Option<Vec<[i16; 2]>> {
        let size = 2 * self.channels;
        if self.at + size > self.data.len() {
            return None;
        }
        let frame = (0..sbc::FRAME_SAMPLES)
            .map(|i| {
                let at = self.at + i * size;
                let sample = |c: usize| self.data.get(at + 2 * c..at + 2 * c + 2).map_or(0, |b| i16::from_le_bytes([b[0], b[1]]));
                if self.channels == 1 { [sample(0); 2] } else { [sample(0), sample(1)] }
            })
            .collect();
        self.at += sbc::FRAME_SAMPLES * size;
        Some(frame)
    }
}

/// How far behind the clock packets went out, and how long sending one took at most: the
/// sending blocks while the controller has no room for more.
#[derive(Default)]
pub struct Lateness {
    /// Packets late by more than 20 ms, and by more than 100 ms.
    by_20: u32,
    by_100: u32,
    most: Duration,
    writing: Duration,
    /// Times the samples ran out, and the stream started again from the clock.
    pub ran_dry: u32,
}

impl Lateness {
    fn count(&mut self, late: Duration) {
        self.most = self.most.max(late);
        self.by_20 += u32::from(late > Duration::from_millis(20));
        self.by_100 += u32::from(late > Duration::from_millis(100));
    }
}

impl std::fmt::Display for Lateness {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(
            f,
            "{} packets more than 20 ms late, {} more than 100 ms, at most {} ms; sending one took at most {} ms",
            self.by_20,
            self.by_100,
            self.most.as_millis(),
            self.writing.as_millis()
        )?;
        if self.ran_dry > 0 {
            write!(f, "; the samples ran out {} times", self.ran_dry)?;
        }
        Ok(())
    }
}

/// A packet later than this is taken for samples that ran out rather than slow sending: the
/// stream starts again from the clock instead of hurrying to catch up, which would overfill
/// the sink.
const RAN_DRY: Duration = Duration::from_millis(150);

/// A stream on a sink, started: samples pushed into it go out as SBC, a packet at a time, each
/// when its first sample is due.
pub struct Stream {
    link: Arc<Link>,
    transport: File,
    seid: u8,
    rate: Rate,
    bitpool: u8,
    mtu: usize,
    encoder: Encoder,
    per_packet: usize,
    /// Samples not yet a whole frame.
    pending: Vec<[i16; 2]>,
    /// Frames encoded and not yet sent, and how many.
    frames: Vec<u8>,
    count: usize,
    sequence: u16,
    /// In samples, from the start of the stream.
    timestamp: u32,
    /// When the sample at `anchor` was due.
    clock: Instant,
    anchor: u32,
    packets: u32,
    pub late: Lateness,
    set_up: Duration,
}

impl Stream {
    fn start(link: Arc<Link>, rate: Rate) -> io::Result<Stream> {
        let started = Instant::now();
        let (configured, transport) = link.ready(rate)?;
        let rate = configured.rate;
        let mtu = outgoing_mtu(&transport)?;
        link.signalling().command(START, &[configured.seid << 2])?;
        let set_up = started.elapsed();
        log!("bluetooth: playing to {}: SBC at {} Hz, bitpool {}, MTU {mtu}, set up in {:.2}s", link.name, rate.hz(), configured.bitpool, set_up.as_secs_f32());
        let encoder = Encoder::new(rate, configured.bitpool);
        // RTP's header, then A2DP's one byte, the count of frames.
        let per_packet = ((mtu - 13) / encoder.frame_length()).clamp(1, 15);
        Ok(Stream {
            link,
            transport,
            seid: configured.seid,
            rate,
            bitpool: configured.bitpool,
            mtu,
            encoder,
            per_packet,
            pending: Vec::with_capacity(sbc::FRAME_SAMPLES),
            frames: Vec::new(),
            count: 0,
            sequence: 0,
            timestamp: 0,
            clock: Instant::now(),
            anchor: 0,
            packets: 0,
            late: Lateness::default(),
            set_up,
        })
    }

    pub fn rate(&self) -> Rate {
        self.rate
    }

    /// Samples a packet takes.
    pub fn packet_samples(&self) -> usize {
        self.per_packet * sbc::FRAME_SAMPLES
    }

    /// Whether the stream's gone: the sink closed it, or went away.
    pub fn ended(&self) -> bool {
        self.link.gone.load(Ordering::SeqCst) || self.link.signalling().configured.is_none_or(|c| c.seid != self.seid)
    }

    /// Encodes `pcm` and sends each packet it fills, each when it's due, waiting for that.
    pub fn push(&mut self, pcm: &[[i16; 2]]) -> io::Result<()> {
        for &sample in pcm {
            self.pending.push(sample);
            if self.pending.len() == sbc::FRAME_SAMPLES {
                let frame = self.encoder.encode(&self.pending);
                self.pending.clear();
                self.frames.extend(frame);
                self.count += 1;
                if self.count == self.per_packet {
                    self.send()?;
                }
            }
        }
        Ok(())
    }

    /// Sends the frames encoded so far as a packet, when its first sample is due.
    fn send(&mut self) -> io::Result<()> {
        if self.count == 0 {
            return Ok(());
        }
        let due = self.clock + Duration::from_secs_f64(f64::from(self.timestamp - self.anchor) / f64::from(self.rate.hz()));
        let now = Instant::now();
        if due > now {
            std::thread::sleep(due - now);
        } else if now - due > RAN_DRY {
            self.late.ran_dry += 1;
            self.restart_clock();
        } else {
            self.late.count(now - due);
        }
        let mut packet = Vec::with_capacity(13 + self.frames.len());
        packet.extend_from_slice(&[0x80, 96]);
        packet.extend_from_slice(&self.sequence.to_be_bytes());
        packet.extend_from_slice(&self.timestamp.to_be_bytes());
        packet.extend_from_slice(&1u32.to_be_bytes());
        packet.push(self.count as u8);
        packet.extend_from_slice(&self.frames);
        let writing = Instant::now();
        self.transport.write_all(&packet)?;
        self.late.writing = self.late.writing.max(writing.elapsed());
        self.packets += 1;
        self.sequence = self.sequence.wrapping_add(1);
        self.timestamp = self.timestamp.wrapping_add((self.count * sbc::FRAME_SAMPLES) as u32);
        self.frames.clear();
        self.count = 0;
        Ok(())
    }

    /// The next packet due now.
    fn restart_clock(&mut self) {
        self.clock = Instant::now();
        self.anchor = self.timestamp;
    }

    /// Pauses the stream: the frames short of a packet go, and the sink is told.
    pub fn pause(&mut self) -> io::Result<()> {
        self.send()?;
        self.pending.clear();
        self.link.signalling().command(SUSPEND, &[self.seid << 2]).map(drop)
    }

    /// Starts the stream again after a pause, from the clock.
    pub fn resume(&mut self) -> io::Result<()> {
        self.link.signalling().command(START, &[self.seid << 2])?;
        self.restart_clock();
        Ok(())
    }

    /// Sends the last frames, lets them play out, and pauses the stream for the next to start. Says
    /// how it went.
    pub fn close(mut self) -> String {
        if !self.pending.is_empty() {
            let silence = vec![[0i16; 2]; sbc::FRAME_SAMPLES - self.pending.len()];
            let _ = self.push(&silence);
        }
        let _ = self.send();
        if !self.ended() {
            // The sink's buffer plays out first.
            std::thread::sleep(Duration::from_millis(300));
            let _ = self.link.signalling().command(SUSPEND, &[self.seid << 2]);
        }
        let played = Duration::from_secs_f64(f64::from(self.timestamp) / f64::from(self.rate.hz()));
        let delay = self.link.signalling().delay.map_or(String::new(), |d| format!(", the sink's delay {:.0} ms", f64::from(d) / 10.0));
        let text = format!(
            "played {:.1}s to {}: SBC at {} Hz, bitpool {}, {} frames in each of {} packets of up to {} bytes; set up in {:.2}s; {}{delay}",
            played.as_secs_f32(),
            self.link.name,
            self.rate.hz(),
            self.bitpool,
            self.per_packet,
            self.packets,
            self.mtu,
            self.set_up.as_secs_f32(),
            self.late,
        );
        log!("bluetooth: {text}");
        text
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.link.busy.store(false, Ordering::SeqCst);
    }
}

/// Plays `source` to the sink connected, to its end, and says how it went.
pub fn play(mut source: impl Source) -> io::Result<String> {
    // Awake for as long as it plays, and fast: at the bus's low frequency the UART only just
    // carries the stream, and packets fall further and further behind the clock.
    let _hold = crate::power::hold("bluetooth audio").awake().fast_cpu();
    let mut stream = acquire(source.rate())?;
    while !stream.ended() {
        match source.frame() {
            Some(pcm) => stream.push(&pcm)?,
            None => break,
        }
    }
    Ok(stream.close() + "\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sbc_from_a_sinks_capabilities() {
        let capabilities = [MEDIA_TRANSPORT, 0, MEDIA_CODEC, 6, 0x00, SBC, 0xff, 0xff, 2, 250, 8, 0];
        let theirs = sbc_in(&capabilities).unwrap();
        assert_eq!(theirs, [0xff, 0xff, 2, 250]);
        assert_eq!(configure(theirs, Rate::Hz44100), Some(([0x21, 0x15, 2, 53], 53)));
        assert_eq!(configure([0x11, 0x15, 2, 35], Rate::Hz44100), None, "no 44.1 kHz");
        assert_eq!(configure([0x21, 0x15, 2, 35], Rate::Hz44100), Some(([0x21, 0x15, 2, 35], 35)));
        assert_eq!(sbc_in(&[MEDIA_CODEC, 6, 0x00, 0xff, 0, 0, 0, 0]), None, "another codec");
    }

    #[test]
    fn a_wav_files_samples() {
        let mut wav = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x44\xac\0\0\x88\x58\x01\0\x02\0\x10\0data".to_vec();
        let samples: Vec<i16> = (0..256).map(|i| i * 10).collect();
        wav.extend_from_slice(&((samples.len() * 2) as u32).to_le_bytes());
        samples.iter().for_each(|s| wav.extend_from_slice(&s.to_le_bytes()));
        let mut wav = Wav::parse(wav).unwrap();
        assert_eq!((wav.rate(), wav.channels), (Rate::Hz44100, 1));
        let frame = wav.frame().unwrap();
        assert_eq!(frame[3], [30, 30], "mono to both channels");
        assert!(wav.frame().is_some());
        assert!(wav.frame().is_none());
    }
}

//! A2DP's source: audio to a paired sink, such as headphones, as SBC. AVDTP's signalling, over
//! an L2CAP channel to the sink's AVDTP PSM, finds the sink's SBC endpoint, configures it, opens
//! a stream and starts it; the stream is a second L2CAP channel to the same PSM, which carries
//! RTP packets of SBC frames, paced to the clock.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::time::{Duration, Instant};

use super::hci;
use super::sbc::{self, Encoder, Rate};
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

/// Our one stream endpoint: an SBC source.
const OUR_SEID: u8 = 1;
/// The bitpool for high quality, as most sources use: about 330 kbit/s at 44.1 kHz.
const BITPOOL: u8 = 53;

/// How long a signal has to be answered.
const SIGNAL_TIME: Duration = Duration::from_secs(5);

/// Our endpoint's capabilities, as an SBC Codec Information Element: every rate, channel mode,
/// block length, subband count and allocation the encoder has, and bitpools 2 to 53.
const OUR_SBC: [u8; 4] = [0x20 | 0x10 | 0x01, 0x10 | 0x04 | 0x01, 2, BITPOOL];

/// An L2CAP channel to `address` on `psm`, authenticated and encrypted.
fn connect(address: &[u8; 6], psm: u16) -> io::Result<File> {
    let fd = unsafe { libc::socket(super::AF_BLUETOOTH, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, BTPROTO_L2CAP) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let socket = unsafe { File::from_raw_fd(fd) };
    let security = [BT_SECURITY_MEDIUM, 0];
    check(unsafe { libc::setsockopt(fd, SOL_BLUETOOTH, BT_SECURITY, security.as_ptr().cast(), 2) }, "asking for encryption")?;
    let timeout = libc::timeval { tv_sec: 10, tv_usec: 0 };
    check(unsafe { libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_SNDTIMEO, (&raw const timeout).cast(), size_of::<libc::timeval>() as libc::socklen_t) }, "setting a time limit")?;
    // struct sockaddr_l2: the family, the PSM, the address, a channel id of 0 and the
    // address's type.
    let mut sockaddr = [0u8; 14];
    sockaddr[..2].copy_from_slice(&(super::AF_BLUETOOTH as u16).to_ne_bytes());
    sockaddr[2..4].copy_from_slice(&psm.to_le_bytes());
    sockaddr[4..10].copy_from_slice(address);
    if unsafe { libc::connect(fd, sockaddr.as_ptr().cast(), sockaddr.len() as libc::socklen_t) } < 0 {
        let e = io::Error::last_os_error();
        let address = hci::format_address(address);
        return Err(match e.raw_os_error() {
            Some(libc::EHOSTDOWN) => io::Error::new(e.kind(), format!("{address} didn't answer; it may be off, or out of range")),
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

/// The sink's state as its own signals change it: it can pause or end a stream itself.
#[derive(Default)]
struct Peer {
    suspended: bool,
    closed: bool,
    /// The delay it last reported, in tenths of a millisecond.
    delay: Option<u16>,
}

/// AVDTP's signalling channel.
struct Signalling {
    socket: File,
    label: u8,
    peer: Peer,
    /// Our configuration of the sink's endpoint, for a sink that asks for it.
    configuration: Vec<u8>,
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
            self.peer.closed = true;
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

    /// Answers a command of the sink's: about our endpoint, or a change to the stream.
    fn answer(&mut self, label: u8, signal: u8, params: &[u8]) -> io::Result<()> {
        let accept = |body: &[u8]| {
            let mut packet = vec![label << 4 | ACCEPT, signal];
            packet.extend_from_slice(body);
            packet
        };
        let packet = match signal {
            DISCOVER => accept(&[OUR_SEID << 2, AUDIO << 4]),
            GET_CAPABILITIES | GET_ALL_CAPABILITIES => accept(&[MEDIA_TRANSPORT, 0, MEDIA_CODEC, 6, AUDIO << 4, SBC, OUR_SBC[0], OUR_SBC[1], OUR_SBC[2], OUR_SBC[3]]),
            GET_CONFIGURATION => accept(&self.configuration.clone()),
            START => {
                self.peer.suspended = false;
                accept(&[])
            }
            SUSPEND => {
                self.peer.suspended = true;
                accept(&[])
            }
            CLOSE | ABORT => {
                self.peer.closed = true;
                accept(&[])
            }
            DELAY_REPORT => {
                self.peer.delay = params.get(1..3).map(|d| u16::from_be_bytes([d[0], d[1]]));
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
struct Lateness {
    /// Packets late by more than 20 ms, and by more than 100 ms.
    by_20: u32,
    by_100: u32,
    most: Duration,
    writing: Duration,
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
        )
    }
}

/// Plays `source` to the sink at `address` to its end, and says how it went.
pub fn play(address: &[u8; 6], mut source: impl Source) -> io::Result<String> {
    let name = hci::format_address(address);
    // Awake for as long as it plays, and fast: at the bus's low frequency the UART only just
    // carries the stream, and packets fall further and further behind the clock.
    let _hold = crate::power::hold("bluetooth audio").awake().fast_cpu();
    let started = Instant::now();
    let mut signalling = Signalling { socket: connect(address, AVDTP_PSM)?, label: 0, peer: Peer::default(), configuration: Vec::new() };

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
    let sink = sink.ok_or_else(|| io::Error::other(format!("{name} has no free SBC sink")))?;
    let rate = source.rate();
    let (element, bitpool) = configure(sink.sbc, rate).ok_or_else(|| io::Error::other(format!("{name} can't take SBC at {} Hz in joint stereo", rate.hz())))?;
    let mut configuration = vec![sink.seid << 2, OUR_SEID << 2, MEDIA_TRANSPORT, 0, MEDIA_CODEC, 6, AUDIO << 4, SBC];
    configuration.extend_from_slice(&element);
    signalling.configuration = configuration[2..].to_vec();
    signalling.command(SET_CONFIGURATION, &configuration)?;
    signalling.command(OPEN, &[sink.seid << 2])?;
    let mut transport = connect(address, AVDTP_PSM)?;
    let mtu = outgoing_mtu(&transport)?;
    signalling.command(START, &[sink.seid << 2])?;
    let set_up = started.elapsed();
    log!("bluetooth: playing to {name}: SBC at {} Hz, bitpool {bitpool}, MTU {mtu}, set up in {:.2}s", rate.hz(), set_up.as_secs_f32());

    let mut encoder = Encoder::new(rate, bitpool);
    // RTP's header, then A2DP's one byte, the count of frames.
    let per_packet = ((mtu - 13) / encoder.frame_length()).clamp(1, 15);
    let (mut sequence, mut timestamp) = (0u16, 0u32);
    let (mut packets, mut late) = (0u32, Lateness::default());
    let clock = Instant::now();
    let mut ended = false;
    while !ended && !signalling.peer.closed {
        let mut frames = Vec::new();
        let mut count = 0;
        while count < per_packet {
            match source.frame() {
                Some(pcm) => {
                    frames.extend(encoder.encode(&pcm));
                    count += 1;
                }
                None => {
                    ended = true;
                    break;
                }
            }
        }
        if count == 0 {
            break;
        }
        // Sent when its first sample is due, so the sink's buffer fills as fast as it plays.
        let due = clock + Duration::from_secs_f64(f64::from(timestamp) / f64::from(rate.hz()));
        let now = Instant::now();
        if due > now {
            std::thread::sleep(due - now);
        } else {
            late.count(now - due);
        }
        signalling.answer_pending()?;
        while signalling.peer.suspended && !signalling.peer.closed {
            if readable(&signalling.socket, Duration::from_millis(100)) {
                signalling.answer_pending()?;
            }
        }
        let mut packet = Vec::with_capacity(13 + frames.len());
        packet.extend_from_slice(&[0x80, 96]);
        packet.extend_from_slice(&sequence.to_be_bytes());
        packet.extend_from_slice(&timestamp.to_be_bytes());
        packet.extend_from_slice(&1u32.to_be_bytes());
        packet.push(count as u8);
        packet.extend_from_slice(&frames);
        let writing = Instant::now();
        transport.write_all(&packet)?;
        late.writing = late.writing.max(writing.elapsed());
        packets += 1;
        sequence = sequence.wrapping_add(1);
        timestamp = timestamp.wrapping_add((count * sbc::FRAME_SAMPLES) as u32);
    }
    let played = Duration::from_secs_f64(f64::from(timestamp) / f64::from(rate.hz()));
    if !signalling.peer.closed {
        // Let the last packets play out before the stream goes.
        std::thread::sleep(Duration::from_millis(300));
        let _ = signalling.command(CLOSE, &[sink.seid << 2]);
    }
    drop(transport);
    let delay = signalling.peer.delay.map_or(String::new(), |d| format!(", the sink's delay {:.0} ms", f64::from(d) / 10.0));
    let text = format!(
        "played {:.1}s to {name}: SBC at {} Hz, bitpool {bitpool}, {per_packet} frames in each of {packets} packets of up to {mtu} bytes; set up in {:.2}s; {late}{delay}{}\n",
        played.as_secs_f32(),
        rate.hz(),
        set_up.as_secs_f32(),
        if signalling.peer.closed { "; the sink ended it" } else { "" },
    );
    log!("bluetooth: {}", text.trim_end());
    Ok(text)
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

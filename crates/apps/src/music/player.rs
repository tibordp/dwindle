//! Decoding a track into the sound output, in a thread of its own, from its start or from a
//! time into it.

use std::fs::File;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use dwindle_api::sound::{Output, Status};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{CODEC_TYPE_NULL, Decoder, DecoderOptions};
use symphonia::core::errors::Error as DecodeError;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{Limit, MetadataOptions};
use symphonia::core::probe::Hint;
use symphonia::core::units::Time;

/// Frames written to the output at a time, between looks at whether to stop.
const CHUNK: usize = 2048;

/// How a track's decoding ended.
#[derive(Clone, Debug, PartialEq)]
pub enum Ending {
    /// Every frame is in the output.
    Done,
    /// Told to stop, for another track or none.
    Stopped,
    /// The output's gone: the headphones went away.
    OutputGone,
    Failed(String),
}

/// A track, opened for decoding.
pub struct Opened {
    format: Box<dyn FormatReader>,
    track: u32,
    decoder: Box<dyn Decoder>,
    pub rate: u32,
}

/// The track at `path`, opened for decoding.
pub fn open(path: &Path) -> Result<Opened, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let source = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(extension) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(extension);
    }
    let options = MetadataOptions { limit_visual_bytes: Limit::Maximum(0), ..Default::default() };
    let probed = symphonia::default::get_probe().format(&hint, source, &FormatOptions::default(), &options).map_err(|e| format!("can't read it: {e}"))?;
    let format = probed.format;
    let track = format.tracks().iter().find(|t| t.codec_params.codec != CODEC_TYPE_NULL).ok_or("it has no sound in it")?;
    let rate = track.codec_params.sample_rate.ok_or("it doesn't say its sample rate")?;
    let decoder = symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default()).map_err(|e| format!("can't decode it: {e}"))?;
    let track = track.id;
    Ok(Opened { format, track, decoder, rate })
}

/// Decodes `opened` into `output` from `from` seconds in, until it's all there or `stop` says.
pub fn decode(mut opened: Opened, from: u32, output: &Output, stop: &AtomicBool) -> Ending {
    if from > 0 {
        let to = SeekTo::Time { time: Time::from(u64::from(from)), track_id: Some(opened.track) };
        if let Err(e) = opened.format.seek(SeekMode::Coarse, to) {
            return Ending::Failed(format!("can't go to {from} s: {e}"));
        }
        opened.decoder.reset();
    }
    loop {
        let packet = match opened.format.next_packet() {
            Ok(packet) => packet,
            Err(DecodeError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ending::Done,
            Err(DecodeError::ResetRequired) => return Ending::Done,
            Err(e) => return Ending::Failed(e.to_string()),
        };
        if packet.track_id() != opened.track {
            continue;
        }
        let decoded = match opened.decoder.decode(&packet) {
            Ok(decoded) => decoded,
            // A damaged packet: on to the next.
            Err(DecodeError::DecodeError(_)) => continue,
            Err(e) => return Ending::Failed(e.to_string()),
        };
        let spec = *decoded.spec();
        let channels = spec.channels.count().max(1);
        let mut samples = SampleBuffer::<i16>::new(decoded.capacity() as u64, spec);
        samples.copy_interleaved_ref(decoded);
        let frames: Vec<[i16; 2]> = samples.samples().chunks_exact(channels).map(|f| if channels == 1 { [f[0], f[0]] } else { [f[0], f[1]] }).collect();
        for chunk in frames.chunks(CHUNK) {
            let mut rest = chunk;
            while !rest.is_empty() {
                if stop.load(Ordering::SeqCst) {
                    return Ending::Stopped;
                }
                if output.status() == Status::Ended {
                    return Ending::OutputGone;
                }
                let wrote = output.write(rest);
                rest = &rest[wrote..];
                if !rest.is_empty() {
                    output.wait(Duration::from_millis(100));
                }
            }
        }
    }
}

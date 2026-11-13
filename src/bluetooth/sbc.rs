//! An SBC encoder, as the A2DP specification describes one (section 12, "Appendix B"), for
//! the configuration every A2DP sink takes: 8 subbands, 16 blocks, joint stereo and the
//! loudness allocation, at 44.1 or 48 kHz. A frame is 128 samples of each channel, about 2.9 ms
//! at 44.1 kHz.

/// Samples of each channel in a frame: 16 blocks of 8 subbands.
pub const FRAME_SAMPLES: usize = BLOCKS * SUBBANDS;
const BLOCKS: usize = 16;
const SUBBANDS: usize = 8;
const SYNCWORD: u8 = 0x9c;

/// The analysis filter's 80 coefficients, from the specification's table 12.8 (also libsbc's
/// `_sbc_proto_fixed8`, which has elements 4, 13, 14 and 15 of each 16 negated, undone in
/// [`prototype`]).
const PROTO: [f64; 80] = [
    0.00000000E+00, 1.56575398E-04, 3.43256425E-04, 5.54620202E-04, -8.23919506E-04, 1.13992507E-03, 1.47640169E-03, 1.78371725E-03,
    2.01182542E-03, 2.10371989E-03, 1.99454554E-03, 1.61656283E-03, 9.02154502E-04, 1.78805361E-04, 1.64973098E-03, 3.49717454E-03,
    5.65949473E-03, 8.02941163E-03, 1.04584443E-02, 1.27472335E-02, -1.46525263E-02, 1.59045603E-02, 1.62208471E-02, 1.53184106E-02,
    1.29371806E-02, 8.85757540E-03, 2.92408442E-03, -4.91578024E-03, -1.46404076E-02, 2.61098752E-02, 3.90751381E-02, 5.31873032E-02,
    6.79989431E-02, 8.29847578E-02, 9.75753918E-02, 1.11196689E-01, -1.23264548E-01, 1.33264415E-01, 1.40753505E-01, 1.45389847E-01,
    1.46955068E-01, 1.45389847E-01, 1.40753505E-01, 1.33264415E-01, 1.23264548E-01, -1.11196689E-01, -9.75753918E-02, -8.29847578E-02,
    -6.79989431E-02, -5.31873032E-02, -3.90751381E-02, -2.61098752E-02, 1.46404076E-02, -4.91578024E-03, 2.92408442E-03, 8.85757540E-03,
    1.29371806E-02, 1.53184106E-02, 1.62208471E-02, 1.59045603E-02, 1.46525263E-02, -1.27472335E-02, -1.04584443E-02, -8.02941163E-03,
    -5.65949473E-03, -3.49717454E-03, -1.64973098E-03, -1.78805361E-04, -9.02154502E-04, 1.61656283E-03, 1.99454554E-03, 2.10371989E-03,
    2.01182542E-03, 1.78371725E-03, 1.47640169E-03, 1.13992507E-03, 8.23919506E-04, -5.54620202E-04, -3.43256425E-04, -1.56575398E-04,
];

/// [`PROTO`] as the specification has it.
fn prototype() -> [f32; 80] {
    std::array::from_fn(|i| (if matches!(i % 16, 4 | 13 | 14 | 15) { -PROTO[i] } else { PROTO[i] }) as f32)
}

/// The analysis matrix: M[k][i] = cos((k + 0.5)(i − 4)π/8).
fn matrix() -> [[f32; 16]; SUBBANDS] {
    std::array::from_fn(|k| std::array::from_fn(|i| ((k as f64 + 0.5) * (i as f64 - 4.0) * std::f64::consts::PI / 8.0).cos() as f32))
}

/// The loudness allocation's offsets for 8 subbands, at 16, 32, 44.1 and 48 kHz.
const OFFSET8: [[i32; SUBBANDS]; 4] = [[-2, 0, 0, 0, 0, 0, 0, 1], [-3, 0, 0, 0, 0, 0, 1, 2], [-4, 0, 0, 0, 0, 0, 1, 2], [-4, 0, 0, 0, 0, 0, 1, 2]];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rate {
    Hz44100,
    Hz48000,
}

impl Rate {
    pub fn hz(self) -> u32 {
        match self {
            Rate::Hz44100 => 44_100,
            Rate::Hz48000 => 48_000,
        }
    }

    /// Its two bits in the frame header, and its row of [`OFFSET8`].
    fn code(self) -> u8 {
        match self {
            Rate::Hz44100 => 2,
            Rate::Hz48000 => 3,
        }
    }
}

pub struct Encoder {
    rate: Rate,
    bitpool: u8,
    proto: [f32; 80],
    matrix: [[f32; 16]; SUBBANDS],
    /// Each channel's last 80 samples, newest first.
    history: [[f32; 80]; 2],
}

impl Encoder {
    pub fn new(rate: Rate, bitpool: u8) -> Encoder {
        Encoder { rate, bitpool, proto: prototype(), matrix: matrix(), history: [[0.0; 80]; 2] }
    }

    /// Bytes in each frame: the header, the join bits and scale factors, then the samples.
    pub fn frame_length(&self) -> usize {
        4 + (4 * SUBBANDS * 2) / 8 + (SUBBANDS + BLOCKS * self.bitpool as usize).div_ceil(8)
    }

    /// A frame of `pcm`, [`FRAME_SAMPLES`] stereo samples.
    pub fn encode(&mut self, pcm: &[[i16; 2]]) -> Vec<u8> {
        assert_eq!(pcm.len(), FRAME_SAMPLES);
        let mut samples = [[[0f32; SUBBANDS]; 2]; BLOCKS];
        for (block, out) in samples.iter_mut().enumerate() {
            for (ch, out) in out.iter_mut().enumerate() {
                *out = self.analyse(ch, &pcm[block * SUBBANDS..(block + 1) * SUBBANDS]);
            }
        }
        let mut scale = [[0u8; SUBBANDS]; 2];
        for ch in 0..2 {
            for sb in 0..SUBBANDS {
                scale[ch][sb] = scale_factor(samples.iter().map(|b| b[ch][sb]));
            }
        }
        // Joint stereo, a subband at a time but the last: the sum and difference where they
        // take smaller scale factors than left and right.
        let mut join = [false; SUBBANDS];
        for sb in 0..SUBBANDS - 1 {
            let mid = scale_factor(samples.iter().map(|b| (b[0][sb] + b[1][sb]) / 2.0));
            let side = scale_factor(samples.iter().map(|b| (b[0][sb] - b[1][sb]) / 2.0));
            if mid + side < scale[0][sb] + scale[1][sb] {
                join[sb] = true;
                scale[0][sb] = mid;
                scale[1][sb] = side;
                for block in samples.iter_mut() {
                    let (l, r) = (block[0][sb], block[1][sb]);
                    block[0][sb] = (l + r) / 2.0;
                    block[1][sb] = (l - r) / 2.0;
                }
            }
        }
        let bits = allocate(&scale, self.rate, self.bitpool);

        let mut out = Bits::default();
        out.put(SYNCWORD as u32, 8);
        // Rate, 16 blocks, joint stereo, loudness, 8 subbands.
        out.put(u32::from(self.rate.code()) << 6 | 0b11 << 4 | 0b11 << 2 | 0 << 1 | 1, 8);
        out.put(u32::from(self.bitpool), 8);
        out.put(0, 8); // the CRC, filled in below
        for &joined in &join[..SUBBANDS - 1] {
            out.put(u32::from(joined), 1);
        }
        out.put(0, 1);
        for ch in 0..2 {
            for sb in 0..SUBBANDS {
                out.put(u32::from(scale[ch][sb]), 4);
            }
        }
        let checked = out.bits;
        for block in &samples {
            for ch in 0..2 {
                for sb in 0..SUBBANDS {
                    if bits[ch][sb] > 0 {
                        out.put(quantize(block[ch][sb], scale[ch][sb], bits[ch][sb]), bits[ch][sb] as u32);
                    }
                }
            }
        }
        let mut frame = out.finish();
        frame[3] = crc(&frame, checked);
        debug_assert_eq!(frame.len(), self.frame_length());
        frame
    }

    /// One block of 8 new samples of channel `ch` through the analysis filter, into its 8
    /// subband samples.
    fn analyse(&mut self, ch: usize, block: &[[i16; 2]]) -> [f32; SUBBANDS] {
        let x = &mut self.history[ch];
        x.copy_within(0..80 - SUBBANDS, SUBBANDS);
        // The oldest of the new samples goes to x[7], the newest to x[0].
        for (i, sample) in block.iter().enumerate() {
            x[SUBBANDS - 1 - i] = f32::from(sample[ch]);
        }
        let mut y = [0f32; 16];
        for (i, y) in y.iter_mut().enumerate() {
            *y = (0..5).map(|j| self.proto[i + 16 * j] * x[i + 16 * j]).sum();
        }
        std::array::from_fn(|k| self.matrix[k].iter().zip(&y).map(|(m, y)| m * y).sum())
    }
}

/// The smallest scale factor whose range, ±2^(scale factor + 1), holds every sample.
fn scale_factor(samples: impl Iterator<Item = f32>) -> u8 {
    let max = samples.fold(0f32, |m, s| m.max(s.abs()));
    let mut factor = 0;
    while factor < 15 && max >= (2u32 << factor) as f32 {
        factor += 1;
    }
    factor
}

/// A subband sample as `bits` bits, in its scale factor's range: the specification's
/// ((sample / 2^(sf+1)) + 1) × levels / 2, levels being 2^bits − 1.
fn quantize(sample: f32, scale: u8, bits: u8) -> u32 {
    let levels = ((1u32 << bits) - 1) as f32;
    let x = (sample / (2u32 << scale) as f32).clamp(-1.0, 1.0);
    (((x + 1.0) * levels / 2.0) as u32).min((1 << bits) - 1)
}

/// Bits for each channel's subbands, from the bitpool both channels share, by loudness: the
/// specification's allocation for stereo and joint stereo, step for step.
fn allocate(scale: &[[u8; SUBBANDS]; 2], rate: Rate, bitpool: u8) -> [[u8; SUBBANDS]; 2] {
    let bitpool = i32::from(bitpool);
    let offsets = &OFFSET8[rate.code() as usize];
    let mut need = [[0i32; SUBBANDS]; 2];
    for ch in 0..2 {
        for sb in 0..SUBBANDS {
            let sf = i32::from(scale[ch][sb]);
            need[ch][sb] = if sf == 0 {
                -5
            } else {
                let loudness = sf - offsets[sb];
                if loudness > 0 { loudness / 2 } else { loudness }
            };
        }
    }
    let max = need.iter().flatten().copied().max().unwrap_or(0);
    let (mut bitcount, mut slicecount, mut bitslice) = (0, 0, max + 1);
    loop {
        bitslice -= 1;
        bitcount += slicecount;
        slicecount = 0;
        for &n in need.iter().flatten() {
            if n > bitslice + 1 && n < bitslice + 16 {
                slicecount += 1;
            } else if n == bitslice + 1 {
                slicecount += 2;
            }
        }
        if bitcount + slicecount >= bitpool {
            break;
        }
    }
    if bitcount + slicecount == bitpool {
        bitcount += slicecount;
        bitslice -= 1;
    }
    let mut bits = [[0i32; SUBBANDS]; 2];
    for ch in 0..2 {
        for sb in 0..SUBBANDS {
            bits[ch][sb] = if need[ch][sb] < bitslice + 2 { 0 } else { (need[ch][sb] - bitslice).min(16) };
        }
    }
    let (mut ch, mut sb) = (0, 0);
    while bitcount < bitpool && sb < SUBBANDS {
        if bits[ch][sb] >= 2 && bits[ch][sb] < 16 {
            bits[ch][sb] += 1;
            bitcount += 1;
        } else if need[ch][sb] == bitslice + 1 && bitpool > bitcount + 1 {
            bits[ch][sb] = 2;
            bitcount += 2;
        }
        if ch == 1 {
            ch = 0;
            sb += 1;
        } else {
            ch = 1;
        }
    }
    let (mut ch, mut sb) = (0, 0);
    while bitcount < bitpool && sb < SUBBANDS {
        if bits[ch][sb] < 16 {
            bits[ch][sb] += 1;
            bitcount += 1;
        }
        if ch == 1 {
            ch = 0;
            sb += 1;
        } else {
            ch = 1;
        }
    }
    bits.map(|ch| ch.map(|b| b as u8))
}

/// The frame's CRC-8, x^8 + x^4 + x^3 + x^2 + 1 from 0x0F, over its first `bits` bits but the
/// syncword and the CRC's own byte.
fn crc(frame: &[u8], bits: usize) -> u8 {
    let mut crc = 0x0fu8;
    for i in 8..bits {
        if (24..32).contains(&i) {
            continue;
        }
        let bit = (frame[i / 8] >> (7 - i % 8)) & 1;
        let top = (crc >> 7) & 1;
        crc <<= 1;
        if top ^ bit == 1 {
            crc ^= 0x1d;
        }
    }
    crc
}

/// Bits written most significant first.
#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    bits: usize,
}

impl Bits {
    fn put(&mut self, value: u32, count: u32) {
        for i in (0..count).rev() {
            if self.bits % 8 == 0 {
                self.bytes.push(0);
            }
            let bit = ((value >> i) & 1) as u8;
            *self.bytes.last_mut().unwrap() |= bit << (7 - self.bits % 8);
            self.bits += 1;
        }
    }

    fn finish(self) -> Vec<u8> {
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, hz: f32, frames: usize) -> Vec<[i16; 2]> {
        (0..frames * FRAME_SAMPLES)
            .map(|n| {
                let t = n as f32 / rate as f32;
                let l = (t * hz * std::f32::consts::TAU).sin() * 12_000.0;
                let r = (t * hz * 1.5 * std::f32::consts::TAU).sin() * 8_000.0;
                [l as i16, r as i16]
            })
            .collect()
    }

    #[test]
    fn a_frame_is_as_long_as_its_bitpool_says() {
        let mut encoder = Encoder::new(Rate::Hz44100, 53);
        assert_eq!(encoder.frame_length(), 119);
        let pcm = tone(44_100, 440.0, 1);
        let frame = encoder.encode(&pcm);
        assert_eq!(frame.len(), 119);
        assert_eq!(&frame[..3], &[0x9c, 0b1011_1101, 53]);
    }

    #[test]
    fn the_whole_bitpool_is_allocated() {
        let mut scale = [[0u8; SUBBANDS]; 2];
        scale[0] = [9, 8, 7, 6, 5, 4, 3, 2];
        scale[1] = [8, 8, 6, 5, 4, 3, 2, 1];
        for bitpool in [2, 19, 35, 53] {
            let bits = allocate(&scale, Rate::Hz44100, bitpool);
            let total: u32 = bits.iter().flatten().map(|&b| u32::from(b)).sum();
            assert_eq!(total, u32::from(bitpool), "bitpool {bitpool}: {bits:?}");
            assert!(bits.iter().flatten().all(|&b| b != 1 && b <= 16));
        }
    }

    #[test]
    fn the_crc_a_bit_at_a_time_is_the_crc_a_byte_at_a_time() {
        let mut bits = Bits::default();
        bits.put(0x9c, 8);
        bits.put(0x31, 8);
        bits.put(0x35, 8);
        bits.put(0, 8);
        let frame = bits.finish();
        let mut crc_by_bytes = 0x0fu8;
        for byte in [0x31u8, 0x35] {
            crc_by_bytes ^= byte;
            for _ in 0..8 {
                crc_by_bytes = if crc_by_bytes & 0x80 != 0 { (crc_by_bytes << 1) ^ 0x1d } else { crc_by_bytes << 1 };
            }
        }
        assert_eq!(crc(&frame, 32), crc_by_bytes);
    }

    #[test]
    fn scale_factors_hold_their_samples() {
        assert_eq!(scale_factor([0.0, 1.9].into_iter()), 0);
        assert_eq!(scale_factor([2.0].into_iter()), 1);
        assert_eq!(scale_factor([-40_000.0].into_iter()), 15);
        assert_eq!(quantize(-1e9, 3, 4), 0);
        assert_eq!(quantize(1e9, 3, 4), 15);
    }

    /// Decodes this encoder's stream with ffmpeg, where there's one, and compares it with the
    /// input: the reference this encoder is held to. `cargo test -- --ignored sbc` with ffmpeg on the PATH.
    #[test]
    #[ignore]
    fn ffmpeg_decodes_it_to_what_went_in() {
        let dir = std::env::temp_dir().join(format!("dwindle-sbc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (sbc, raw) = (dir.join("tone.sbc"), dir.join("tone.raw"));
        let pcm = tone(44_100, 440.0, 400);
        let mut encoder = Encoder::new(Rate::Hz44100, 53);
        let stream: Vec<u8> = pcm.chunks(FRAME_SAMPLES).flat_map(|frame| encoder.encode(frame)).collect();
        std::fs::write(&sbc, stream).unwrap();
        let status = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "sbc", "-i"])
            .arg(&sbc)
            .args(["-f", "s16le", "-acodec", "pcm_s16le"])
            .arg(&raw)
            .status()
            .expect("ffmpeg");
        assert!(status.success());
        let decoded: Vec<i16> = std::fs::read(&raw).unwrap().chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        let original: Vec<i16> = pcm.iter().flatten().copied().collect();
        // The filter bank delays by 73 samples, as the specification has it; find it rather
        // than trust it.
        let best = (0..200)
            .map(|delay| {
                let (mut signal, mut noise) = (0f64, 0f64);
                for i in 4096..original.len() - 4096 {
                    let (a, b) = (f64::from(original[i]), f64::from(*decoded.get(i + delay * 2).unwrap_or(&0)));
                    signal += a * a;
                    noise += (a - b) * (a - b);
                }
                (delay, 10.0 * (signal / noise.max(1e-9)).log10())
            })
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap();
        println!("delay {} samples, SNR {:.1} dB", best.0, best.1);
        assert!(best.1 > 30.0, "SNR only {:.1} dB at a delay of {}", best.1, best.0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

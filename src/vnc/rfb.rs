//! VNC's protocol (RFB, RFC 6143), the parts that are only bytes: the password check,
//! pixel formats, packing rectangles and keysyms.

use des::Des;
use des::cipher::generic_array::GenericArray;
use des::cipher::{BlockEncrypt, KeyInit};
use dwindle_ui::geom::Rect;
use dwindle_ui::input::{Key, KeyEvent, KeyState, Modifiers};
use flate2::{Compress, Compression, FlushCompress};

const ENCODING_RAW: i32 = 0;
const ENCODING_HEXTILE: i32 = 5;
const ENCODING_ZRLE: i32 = 16;
/// Not a way of sending pixels but a client being able to take a change of screen size.
const ENCODING_DESKTOP_SIZE: i32 = -223;
/// ZRLE's tiles, and the subencodings saying how each is packed.
const ZRLE_TILE: i32 = 64;
const ZRLE_RAW: u8 = 0;
const ZRLE_SOLID: u8 = 1;
const ZRLE_PLAIN_RUNS: u8 = 128;
const ZRLE_PALETTE_RUNS: u8 = 128;
const MOST_PALETTE_RUNS: usize = 127;
const MOST_PACKED_PALETTE: usize = 16;
const HEXTILE_RAW: u8 = 1;
const HEXTILE_BACKGROUND: u8 = 2;
const TILE: i32 = 16;

/// The response a client should send back for this challenge. It's DES, keyed with up to the
/// first 8 bytes of the password with each byte's bits backwards, as VNC has always had it.
pub fn response(password: &str, challenge: &[u8; 16]) -> [u8; 16] {
    let mut key = [0u8; 8];
    for (k, byte) in key.iter_mut().zip(password.as_bytes()) {
        *k = byte.reverse_bits();
    }
    let cipher = Des::new(GenericArray::from_slice(&key));
    let mut out = *challenge;
    for block in out.chunks_exact_mut(8) {
        cipher.encrypt_block(GenericArray::from_mut_slice(block));
    }
    out
}

/// The same bytes, without a difference in how long that takes saying how close it was.
pub fn same(a: &[u8; 16], b: &[u8; 16]) -> bool {
    a.iter().zip(b).fold(0, |differ, (x, y)| differ | (x ^ y)) == 0
}

/// How a client wants its pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelFormat {
    bits: u8,
    depth: u8,
    big_endian: bool,
    true_colour: bool,
    max: [u16; 3],
    shift: [u8; 3],
}

impl PixelFormat {
    /// The format offered, which every client understands.
    pub const fn default() -> PixelFormat {
        PixelFormat { bits: 32, depth: 24, big_endian: false, true_colour: true, max: [255, 255, 255], shift: [16, 8, 0] }
    }

    pub fn encode(&self) -> [u8; 16] {
        let mut out = [0u8; 16];
        out[0] = self.bits;
        out[1] = self.depth;
        out[2] = u8::from(self.big_endian);
        out[3] = u8::from(self.true_colour);
        for i in 0..3 {
            out[4 + i * 2..6 + i * 2].copy_from_slice(&self.max[i].to_be_bytes());
            out[10 + i] = self.shift[i];
        }
        out
    }

    /// The format a client asked for, if it makes sense.
    pub fn parse(bytes: &[u8; 16]) -> Option<PixelFormat> {
        let word = |at: usize| u16::from_be_bytes([bytes[at], bytes[at + 1]]);
        let format = PixelFormat {
            bits: bytes[0],
            depth: bytes[1],
            big_endian: bytes[2] != 0,
            true_colour: bytes[3] != 0,
            max: [word(4), word(6), word(8)],
            shift: [bytes[10], bytes[11], bytes[12]],
        };
        if !matches!(format.bits, 8 | 16 | 32) || (!format.true_colour && format.bits != 8) {
            return None;
        }
        // Everything has to fit in a pixel, or a shift would go off the end of one.
        let fits = format.max.iter().zip(format.shift).all(|(max, shift)| shift < format.bits && (u32::from(*max) << shift) >> shift == u32::from(*max) && u64::from(*max) << shift < 1u64 << format.bits);
        (!format.true_colour || fits).then_some(format)
    }

    /// Whether it wants a colour map, which then has to be sent.
    pub fn wants_colour_map(&self) -> bool {
        !self.true_colour
    }

    fn bytes_per_pixel(&self) -> usize {
        usize::from(self.bits / 8)
    }

    /// Which bytes of a pixel ZRLE sends. It leaves out a byte when a 32-bit pixel has one
    /// that's never used, which is the case for most formats, and otherwise sends them all.
    /// RFC 6143 also asks for a depth of 24 or less, but TigerVNC's and LibVNCServer's servers
    /// don't look at that, so clients don't count on it: a Mac's Screen Sharing asks for a depth
    /// of 32 with 24 bits used, and needs the byte left out.
    fn compressed_bytes(&self) -> std::ops::Range<usize> {
        let size = self.bytes_per_pixel();
        if !self.true_colour || self.bits != 32 {
            return 0..size;
        }
        let top = self.max.iter().zip(self.shift).fold(0u64, |all, (max, shift)| all | (u64::from(*max) << shift));
        // Whichever end the unused byte is at, it's the first or the last as written.
        let unused_top = top >> 24 == 0;
        let unused_bottom = top & 0xff == 0;
        match (unused_top, unused_bottom, self.big_endian) {
            (true, _, false) | (false, true, true) => 0..3,
            (true, _, true) | (false, true, false) => 1..4,
            _ => 0..size,
        }
    }

    /// Each grey as this format has it.
    pub fn table(&self) -> Table {
        let size = self.bytes_per_pixel();
        let mut table = [[0u8; 4]; 256];
        for (grey, entry) in table.iter_mut().enumerate() {
            let value = if self.true_colour {
                self.max.iter().zip(self.shift).fold(0u32, |pixel, (max, shift)| pixel | (((grey as u32 * u32::from(*max) + 127) / 255) << shift))
            } else {
                grey as u32
            };
            let bytes = if self.big_endian { value.to_be_bytes() } else { value.to_le_bytes() };
            let used = if self.big_endian { &bytes[4 - size..] } else { &bytes[..size] };
            entry[..size].copy_from_slice(used);
        }
        Table { table, size, compressed: self.compressed_bytes() }
    }
}

/// How a client's pixels are written.
pub struct Table {
    table: [[u8; 4]; 256],
    size: usize,
    compressed: std::ops::Range<usize>,
}

impl Table {
    fn pixel(&self, grey: u8) -> &[u8] {
        &self.table[usize::from(grey)][..self.size]
    }

    /// As ZRLE sends it.
    fn compressed(&self, grey: u8) -> &[u8] {
        &self.table[usize::from(grey)][self.compressed.clone()]
    }
}

/// A colour map that makes each pixel value that grey.
pub fn grey_colour_map() -> Vec<u8> {
    let mut out = vec![1, 0, 0, 0, 1, 0];
    for grey in 0..=255u8 {
        for _ in 0..3 {
            out.extend_from_slice(&[grey, grey]);
        }
    }
    out
}

/// The encodings to send a client, going by the ones it says it understands, best first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Raw,
    Hextile,
    Zrle,
}

pub fn choose_encoding(offered: &[i32]) -> Encoding {
    offered
        .iter()
        .find_map(|e| match *e {
            ENCODING_ZRLE => Some(Encoding::Zrle),
            ENCODING_HEXTILE => Some(Encoding::Hextile),
            ENCODING_RAW => Some(Encoding::Raw),
            _ => None,
        })
        .unwrap_or(Encoding::Raw)
}

/// Whether a client can be told that the screen's changed size.
pub fn can_resize(offered: &[i32]) -> bool {
    offered.contains(&ENCODING_DESKTOP_SIZE)
}

/// An update that says the screen's now this big, which is all it can say: a client asks for
/// its contents afterwards.
pub fn resized(width: i32, height: i32) -> Vec<u8> {
    let mut out = vec![0, 0, 0, 1, 0, 0, 0, 0];
    out.extend_from_slice(&(width as u16).to_be_bytes());
    out.extend_from_slice(&(height as u16).to_be_bytes());
    out.extend_from_slice(&ENCODING_DESKTOP_SIZE.to_be_bytes());
    out
}

/// A rectangle of a screen `height` tall as it is with the screen on its side, with its top
/// edge on the right.
pub fn to_landscape(rect: Rect, height: i32) -> Rect {
    Rect::new(height - rect.bottom(), rect.x, rect.h, rect.w)
}

/// Back again.
pub fn from_landscape(rect: Rect, height: i32) -> Rect {
    Rect::new(rect.y, height - rect.right(), rect.h, rect.w)
}

/// The state kept between a client's updates: ZRLE's compression runs on from one to the next.
pub struct Stream(Compress);

impl Default for Stream {
    fn default() -> Stream {
        // The fast end: there isn't much left to squeeze after the tiles, and only one CPU.
        Stream(Compress::new(Compression::fast(), true))
    }
}

/// An update with these rectangles, each with its pixels in grey, row after row.
pub fn update(rects: &[(Rect, Vec<u8>)], encoding: Encoding, table: &Table, stream: &mut Stream) -> Vec<u8> {
    let mut out = vec![0, 0];
    out.extend_from_slice(&(rects.len().min(usize::from(u16::MAX)) as u16).to_be_bytes());
    for (rect, pixels) in rects.iter().take(usize::from(u16::MAX)) {
        for value in [rect.x, rect.y, rect.w, rect.h] {
            out.extend_from_slice(&(value as u16).to_be_bytes());
        }
        match encoding {
            Encoding::Raw => {
                out.extend_from_slice(&ENCODING_RAW.to_be_bytes());
                for grey in pixels {
                    out.extend_from_slice(table.pixel(*grey));
                }
            }
            Encoding::Hextile => {
                out.extend_from_slice(&ENCODING_HEXTILE.to_be_bytes());
                hextile(&mut out, *rect, pixels, table);
            }
            Encoding::Zrle => {
                out.extend_from_slice(&ENCODING_ZRLE.to_be_bytes());
                zrle(&mut out, *rect, pixels, table, stream);
            }
        }
    }
    out
}

/// A rectangle in 16-pixel tiles: one of a single grey is hardly anything, and if it's the
/// same as the last it's a single byte, which most of a page is. Any other is sent as it is.
fn hextile(out: &mut Vec<u8>, rect: Rect, pixels: &[u8], table: &Table) {
    let stride = rect.w as usize;
    let mut background = None;
    for top in (0..rect.h).step_by(TILE as usize) {
        let tile_h = TILE.min(rect.h - top) as usize;
        for left in (0..rect.w).step_by(TILE as usize) {
            let tile_w = TILE.min(rect.w - left) as usize;
            let row = |y: usize| {
                let at = (top as usize + y) * stride + left as usize;
                &pixels[at..at + tile_w]
            };
            let first = row(0)[0];
            if (0..tile_h).all(|y| row(y).iter().all(|p| *p == first)) {
                if background == Some(first) {
                    out.push(0);
                } else {
                    out.push(HEXTILE_BACKGROUND);
                    out.extend_from_slice(table.pixel(first));
                    background = Some(first);
                }
            } else {
                out.push(HEXTILE_RAW);
                for y in 0..tile_h {
                    for grey in row(y) {
                        out.extend_from_slice(table.pixel(*grey));
                    }
                }
                // The background after one of these can't be relied on.
                background = None;
            }
        }
    }
}

/// A rectangle as ZRLE has it: its length, then its tiles, compressed.
fn zrle(out: &mut Vec<u8>, rect: Rect, pixels: &[u8], table: &Table, stream: &mut Stream) {
    let mut tiles = Vec::with_capacity(pixels.len() / 8);
    let stride = rect.w as usize;
    let mut tile = Vec::with_capacity((ZRLE_TILE * ZRLE_TILE) as usize);
    for top in (0..rect.h).step_by(ZRLE_TILE as usize) {
        let tile_h = ZRLE_TILE.min(rect.h - top) as usize;
        for left in (0..rect.w).step_by(ZRLE_TILE as usize) {
            let tile_w = ZRLE_TILE.min(rect.w - left) as usize;
            tile.clear();
            for y in 0..tile_h {
                let at = (top as usize + y) * stride + left as usize;
                tile.extend_from_slice(&pixels[at..at + tile_w]);
            }
            zrle_tile(&mut tiles, &tile, tile_w, table);
        }
    }
    let length_at = out.len();
    out.extend_from_slice(&[0; 4]);
    deflate(&mut stream.0, &tiles, out);
    let length = (out.len() - length_at - 4) as u32;
    out[length_at..length_at + 4].copy_from_slice(&length.to_be_bytes());
}

/// All of `input`, flushed so that a client can decode it without waiting for more.
fn deflate(compress: &mut Compress, input: &[u8], out: &mut Vec<u8>) {
    let start = compress.total_in();
    let mut room = input.len() / 2 + 1024;
    loop {
        out.reserve(room);
        let done = (compress.total_in() - start) as usize;
        // It can't fail on a stream used only like this, and if it did, the client would
        // hear about it as a stream that makes no sense.
        let _ = compress.compress_vec(&input[done..], out, FlushCompress::Sync);
        // With room to spare once it's all taken in, the flush has finished too.
        if (compress.total_in() - start) as usize == input.len() && out.capacity() > out.len() {
            return;
        }
        room *= 2;
    }
}

fn zrle_length(out: &mut Vec<u8>, mut run: usize) {
    // A run of one is written as zero, and each 255 adds on.
    run -= 1;
    while run >= 255 {
        out.push(255);
        run -= 255;
    }
    out.push(run as u8);
}

/// The runs of a tile, as (grey, how many).
fn runs_of(tile: &[u8]) -> Vec<(u8, usize)> {
    let mut runs: Vec<(u8, usize)> = Vec::new();
    for grey in tile {
        match runs.last_mut() {
            Some((last, count)) if last == grey => *count += 1,
            _ => runs.push((*grey, 1)),
        }
    }
    runs
}

fn length_bytes(run: usize) -> usize {
    (run - 1) / 255 + 1
}

/// One tile, whichever way comes out smallest.
fn zrle_tile(out: &mut Vec<u8>, tile: &[u8], width: usize, table: &Table) {
    let mut used = [false; 256];
    for grey in tile {
        used[usize::from(*grey)] = true;
    }
    let palette: Vec<u8> = (0..=255u8).filter(|g| used[usize::from(*g)]).collect();
    let pixel = table.compressed(0).len();
    if let [only] = palette[..] {
        out.push(ZRLE_SOLID);
        out.extend_from_slice(table.compressed(only));
        return;
    }
    let runs = runs_of(tile);
    let raw = tile.len() * pixel;
    let plain = runs.iter().map(|(_, run)| pixel + length_bytes(*run)).sum::<usize>();
    let palette_size = palette.len() * pixel;
    let palette_runs = (palette.len() <= MOST_PALETTE_RUNS).then(|| palette_size + runs.iter().map(|(_, run)| if *run == 1 { 1 } else { 1 + length_bytes(*run) }).sum::<usize>());
    let bits = match palette.len() {
        2 => 1,
        3..=4 => 2,
        5..=MOST_PACKED_PALETTE => 4,
        _ => 0,
    };
    let packed = (bits > 0).then(|| palette_size + tile.len().div_ceil(width) * (width * bits).div_ceil(8));
    let best = [Some(raw), Some(plain), palette_runs, packed].into_iter().flatten().min().unwrap_or(raw);
    let index = |grey: u8| palette.iter().position(|p| *p == grey).unwrap_or(0) as u8;
    if palette_runs == Some(best) {
        out.push(ZRLE_PALETTE_RUNS + palette.len() as u8);
        palette.iter().for_each(|g| out.extend_from_slice(table.compressed(*g)));
        for (grey, run) in &runs {
            if *run == 1 {
                out.push(index(*grey));
            } else {
                out.push(index(*grey) | 128);
                zrle_length(out, *run);
            }
        }
    } else if packed == Some(best) {
        out.push(palette.len() as u8);
        palette.iter().for_each(|g| out.extend_from_slice(table.compressed(*g)));
        for row in tile.chunks(width) {
            let (mut byte, mut filled) = (0u8, 0);
            for grey in row {
                byte = (byte << bits) | index(*grey);
                filled += bits;
                if filled == 8 {
                    out.push(byte);
                    (byte, filled) = (0, 0);
                }
            }
            if filled > 0 {
                out.push(byte << (8 - filled));
            }
        }
    } else if plain == best {
        out.push(ZRLE_PLAIN_RUNS);
        for (grey, run) in &runs {
            out.extend_from_slice(table.compressed(*grey));
            zrle_length(out, *run);
        }
    } else {
        out.push(ZRLE_RAW);
        tile.iter().for_each(|g| out.extend_from_slice(table.compressed(*g)));
    }
}

const KEY_SHIFT: [u32; 2] = [0xffe1, 0xffe2];
const KEY_CTRL: [u32; 2] = [0xffe3, 0xffe4];
const KEY_META: [u32; 4] = [0xffe7, 0xffe8, 0xffeb, 0xffec];
const KEY_ALT: [u32; 2] = [0xffe9, 0xffea];

/// The meaning of a key going down or up, keeping track of the modifiers held along the way.
pub fn key_event(keysym: u32, down: bool, modifiers: &mut Modifiers) -> Option<KeyEvent> {
    let held = |which: &[u32]| which.contains(&keysym);
    if held(&KEY_SHIFT) {
        modifiers.shift = down;
    } else if held(&KEY_CTRL) {
        modifiers.ctrl = down;
    } else if held(&KEY_ALT) {
        modifiers.alt = down;
    } else if held(&KEY_META) {
        modifiers.meta = down;
    } else {
        let key = match keysym {
            0xff08 => Key::Backspace,
            0xff09 => Key::Tab,
            0xff0d | 0xff8d => Key::Enter,
            0xff1b => Key::Escape,
            0xffff => Key::Delete,
            0xff50 => Key::Home,
            0xff51 => Key::Left,
            0xff52 => Key::Up,
            0xff53 => Key::Right,
            0xff54 => Key::Down,
            0xff55 => Key::PageUp,
            0xff56 => Key::PageDown,
            0xff57 => Key::End,
            0xffbe..=0xffc9 => Key::F((keysym - 0xffbe + 1) as u8),
            // Latin-1 stands for itself, and anything else is Unicode with this added.
            0x20..=0x7e | 0xa0..=0xff => Key::Char(char::from_u32(keysym)?),
            0x0100_0000..=0x0110_ffff => Key::Char(char::from_u32(keysym - 0x0100_0000)?),
            _ => return None,
        };
        let text = match key {
            Key::Char(c) if !modifiers.ctrl && !modifiers.meta => Some(c),
            _ => None,
        };
        return Some(KeyEvent { key, text, modifiers: *modifiers, state: if down { KeyState::Pressed } else { KeyState::Released }, repeat: false });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_password_check_is_what_vnc_clients_work_out() {
        // Worked out separately, with pycryptodome.
        let challenge: [u8; 16] = std::array::from_fn(|i| i as u8);
        let hex = |bytes: [u8; 16]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(hex(response("password", &challenge)), "b866924125c8eebb9debc1db61c538e2");
        assert_eq!(hex(response("abc", &challenge)), "9c22b4f2088c3465a1562c4b9d6edb04");
        assert_eq!(hex(response("longer than eight", &challenge)), "2b8dd6089fd1e9844f2889eeecc374d9");
        assert_eq!(response("longer than eight", &challenge), response("longer t", &challenge), "only 8 count");
    }

    #[test]
    fn same_means_every_byte() {
        let a = [7u8; 16];
        let mut b = a;
        assert!(same(&a, &b));
        b[15] = 8;
        assert!(!same(&a, &b));
    }

    #[test]
    fn the_default_format_says_what_it_writes() {
        let format = PixelFormat::default();
        assert_eq!(PixelFormat::parse(&format.encode()), Some(format));
        let table = format.table();
        assert_eq!(table.pixel(0), [0, 0, 0, 0]);
        assert_eq!(table.pixel(255), [255, 255, 255, 0], "blue, green, red, nothing");
        assert_eq!(table.pixel(0x40), [0x40, 0x40, 0x40, 0]);
    }

    #[test]
    fn other_formats_scale_and_order_as_they_ask() {
        // 16 bits, 5-6-5, big-endian.
        let mut bytes = [0u8; 16];
        bytes[0] = 16;
        bytes[1] = 16;
        bytes[2] = 1;
        bytes[3] = 1;
        bytes[4..10].copy_from_slice(&[0, 31, 0, 63, 0, 31]);
        bytes[10..13].copy_from_slice(&[11, 5, 0]);
        let table = PixelFormat::parse(&bytes).unwrap().table();
        assert_eq!(table.pixel(255), [0xff, 0xff]);
        assert_eq!(table.pixel(0), [0, 0]);
        // 8 bits, 3-3-2.
        let mut bytes = [0u8; 16];
        bytes[0] = 8;
        bytes[1] = 8;
        bytes[3] = 1;
        bytes[4..10].copy_from_slice(&[0, 7, 0, 7, 0, 3]);
        bytes[10..13].copy_from_slice(&[0, 3, 6]);
        assert_eq!(PixelFormat::parse(&bytes).unwrap().table().pixel(255), [0xff]);
    }

    #[test]
    fn a_colour_map_is_grey_and_just_the_bytes() {
        let mut bytes = [0u8; 16];
        bytes[0] = 8;
        bytes[1] = 8;
        let format = PixelFormat::parse(&bytes).unwrap();
        assert!(format.wants_colour_map());
        assert_eq!(format.table().pixel(9), [9]);
        let map = grey_colour_map();
        assert_eq!(map.len(), 6 + 256 * 6);
        assert_eq!(map[..6], [1, 0, 0, 0, 1, 0]);
        assert_eq!(map[6 + 9 * 6..6 + 10 * 6], [9, 9, 9, 9, 9, 9]);
    }

    #[test]
    fn nonsense_formats_are_refused() {
        let mut bytes = PixelFormat::default().encode();
        bytes[0] = 24;
        assert_eq!(PixelFormat::parse(&bytes), None, "no 24-bit pixels here");
        let mut bytes = PixelFormat::default().encode();
        bytes[10] = 200;
        assert_eq!(PixelFormat::parse(&bytes), None, "a shift off the end");
        let mut bytes = PixelFormat::default().encode();
        bytes[0] = 8;
        bytes[1] = 8;
        assert_eq!(PixelFormat::parse(&bytes), None, "doesn't fit in 8 bits");
        let mut bytes = PixelFormat::default().encode();
        bytes[3] = 0;
        assert_eq!(PixelFormat::parse(&bytes), None, "a colour map for 32 bits");
    }

    #[test]
    fn no_format_at_all_upsets_it() {
        for at in 0..16 {
            for byte in [0, 1, 7, 8, 16, 31, 32, 33, 64, 127, 255] {
                let mut bytes = PixelFormat::default().encode();
                bytes[at] = byte;
                if let Some(format) = PixelFormat::parse(&bytes) {
                    let _ = format.table();
                }
            }
        }
    }

    #[test]
    fn it_uses_what_the_client_lists_first_of_what_it_knows() {
        assert_eq!(choose_encoding(&[]), Encoding::Raw);
        assert_eq!(choose_encoding(&[0, 5]), Encoding::Raw);
        assert_eq!(choose_encoding(&[-239, 7]), Encoding::Raw);
        assert_eq!(choose_encoding(&[16, 5, 0]), Encoding::Zrle);
        assert_eq!(choose_encoding(&[5, 16]), Encoding::Hextile);
    }

    /// Reads back a Hextile rectangle, as a client would.
    fn read_hextile(data: &[u8], rect: Rect) -> (Vec<u8>, usize) {
        let mut pixels = vec![0u8; (rect.w * rect.h) as usize];
        let mut at = 0;
        let mut background = 0;
        for top in (0..rect.h).step_by(16) {
            for left in (0..rect.w).step_by(16) {
                let (w, h) = (16.min(rect.w - left), 16.min(rect.h - top));
                let flags = data[at];
                at += 1;
                if flags & HEXTILE_RAW != 0 {
                    for y in 0..h {
                        for x in 0..w {
                            pixels[((top + y) * rect.w + left + x) as usize] = data[at];
                            at += 1;
                        }
                    }
                } else {
                    if flags & HEXTILE_BACKGROUND != 0 {
                        background = data[at];
                        at += 1;
                    }
                    for y in 0..h {
                        for x in 0..w {
                            pixels[((top + y) * rect.w + left + x) as usize] = background;
                        }
                    }
                }
            }
        }
        (pixels, at)
    }

    fn eight_bit() -> Table {
        let mut bytes = [0u8; 16];
        bytes[0] = 8;
        bytes[1] = 8;
        PixelFormat::parse(&bytes).unwrap().table()
    }

    #[test]
    fn hextile_comes_back_exactly_whatever_the_size() {
        let table = eight_bit();
        for (w, h) in [(1, 1), (16, 16), (17, 15), (40, 33), (5, 100)] {
            let rect = Rect::new(0, 0, w, h);
            let pixels: Vec<u8> = (0..w * h).map(|i| if i % 7 < 3 { 255 } else { (i % 200) as u8 }).collect();
            let mut out = Vec::new();
            hextile(&mut out, rect, &pixels, &table);
            let (back, used) = read_hextile(&out, rect);
            assert_eq!(back, pixels, "{w}x{h}");
            assert_eq!(used, out.len());
        }
    }

    #[test]
    fn a_mostly_white_screen_is_hardly_anything() {
        let rect = Rect::new(0, 0, 1072, 1448);
        let mut pixels = vec![255u8; 1072 * 1448];
        pixels[5000] = 0;
        let mut out = Vec::new();
        hextile(&mut out, rect, &pixels, &eight_bit());
        assert!(out.len() < 7000, "{}", out.len());
        assert_eq!(read_hextile(&out, rect).0, pixels);
    }

    #[test]
    fn an_update_says_how_many_and_where() {
        let rect = Rect::new(3, 4, 1, 1);
        let out = update(&[(rect, vec![9])], Encoding::Raw, &PixelFormat::default().table(), &mut Stream::default());
        assert_eq!(out, [0, 0, 0, 1, 0, 3, 0, 4, 0, 1, 0, 1, 0, 0, 0, 0, 9, 9, 9, 0]);
    }

    /// Reads back ZRLE's encoding of rectangles, as a client does, with one stream throughout.
    struct ZrleClient {
        stream: flate2::Decompress,
        pixel: usize,
    }

    impl ZrleClient {
        fn new(pixel: usize) -> ZrleClient {
            ZrleClient { stream: flate2::Decompress::new(true), pixel }
        }

        fn read(&mut self, data: &[u8], rect: Rect) -> Vec<Vec<u8>> {
            let length = u32::from_be_bytes(data[..4].try_into().unwrap()) as usize;
            assert_eq!(length, data.len() - 4);
            let mut tiles = Vec::with_capacity(1 << 24);
            let before = self.stream.total_in();
            self.stream.decompress_vec(&data[4..], &mut tiles, flate2::FlushDecompress::Sync).unwrap();
            assert_eq!((self.stream.total_in() - before) as usize, length, "it was all flushed");
            let mut out = vec![vec![0u8; self.pixel]; (rect.w * rect.h) as usize];
            let mut at = 0;
            for top in (0..rect.h).step_by(64) {
                for left in (0..rect.w).step_by(64) {
                    let (w, h) = (64.min(rect.w - left) as usize, 64.min(rect.h - top) as usize);
                    let pixels = self.tile(&tiles, &mut at, w, h);
                    for (i, pixel) in pixels.into_iter().enumerate() {
                        out[(top as usize + i / w) * rect.w as usize + left as usize + i % w] = pixel;
                    }
                }
            }
            assert_eq!(at, tiles.len(), "nothing left over");
            out
        }

        fn take(&self, data: &[u8], at: &mut usize) -> Vec<u8> {
            let pixel = data[*at..*at + self.pixel].to_vec();
            *at += self.pixel;
            pixel
        }

        fn run(data: &[u8], at: &mut usize) -> usize {
            let mut run = 1;
            loop {
                let byte = data[*at];
                *at += 1;
                run += usize::from(byte);
                if byte != 255 {
                    return run;
                }
            }
        }

        fn tile(&self, data: &[u8], at: &mut usize, w: usize, h: usize) -> Vec<Vec<u8>> {
            let sub = data[*at];
            *at += 1;
            let count = w * h;
            match sub {
                0 => (0..count).map(|_| self.take(data, at)).collect(),
                1 => vec![self.take(data, at); count],
                2..=16 => {
                    let palette: Vec<Vec<u8>> = (0..sub).map(|_| self.take(data, at)).collect();
                    let bits = if sub == 2 { 1 } else if sub <= 4 { 2 } else { 4 };
                    let mut out = Vec::with_capacity(count);
                    for _ in 0..h {
                        let (mut byte, mut left) = (0u8, 0);
                        for _ in 0..w {
                            if left == 0 {
                                byte = data[*at];
                                *at += 1;
                                left = 8;
                            }
                            out.push(palette[usize::from(byte >> (8 - bits))].clone());
                            byte = byte.wrapping_shl(bits);
                            left -= bits;
                        }
                    }
                    out
                }
                128 => {
                    let mut out = Vec::with_capacity(count);
                    while out.len() < count {
                        let pixel = self.take(data, at);
                        let run = Self::run(data, at);
                        out.extend(std::iter::repeat_n(pixel, run));
                    }
                    assert_eq!(out.len(), count);
                    out
                }
                130..=255 => {
                    let palette: Vec<Vec<u8>> = (0..sub - 128).map(|_| self.take(data, at)).collect();
                    let mut out = Vec::with_capacity(count);
                    while out.len() < count {
                        let index = data[*at];
                        *at += 1;
                        let run = if index & 128 != 0 { Self::run(data, at) } else { 1 };
                        out.extend(std::iter::repeat_n(palette[usize::from(index & 127)].clone(), run));
                    }
                    assert_eq!(out.len(), count);
                    out
                }
                other => panic!("subencoding {other}"),
            }
        }
    }

    /// The bytes of each pixel as a table's ZRLE has them.
    fn expected(pixels: &[u8], table: &Table) -> Vec<Vec<u8>> {
        pixels.iter().map(|g| table.compressed(*g).to_vec()).collect()
    }

    fn zrle_round_trip(rect: Rect, pixels: &[u8], table: &Table) -> usize {
        let (mut stream, mut client) = (Stream::default(), ZrleClient::new(table.compressed(0).len()));
        let mut out = Vec::new();
        zrle(&mut out, rect, pixels, table, &mut stream);
        assert_eq!(client.read(&out, rect), expected(pixels, table));
        out.len()
    }

    /// Pseudo-random, the same each time.
    fn noise(count: usize, seed: u32) -> impl Iterator<Item = u32> {
        let mut state = seed;
        (0..count).map(move |_| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
            state >> 16
        })
    }

    #[test]
    fn every_way_of_packing_a_tile_comes_back_exactly() {
        let table = eight_bit();
        let rect = Rect::new(0, 0, 64, 64);
        // Solid, then two, three, sixteen and many greys, as runs and as noise, which between
        // them get every kind of tile picked.
        for (name, pixels) in [
            ("solid", vec![77u8; 4096]),
            ("two in runs", (0..4096).map(|i| if i / 500 % 2 == 0 { 0 } else { 255 }).collect::<Vec<u8>>()),
            ("two in noise", noise(4096, 1).map(|n| if n & 1 == 0 { 0 } else { 255 }).collect()),
            ("four in noise", noise(4096, 2).map(|n| (n & 3) as u8 * 80).collect()),
            ("sixteen in noise", noise(4096, 3).map(|n| (n & 15) as u8 * 17).collect()),
            ("a hundred in runs", (0..4096).map(|i| (i / 41) as u8).collect()),
            ("two hundred in noise", noise(4096, 4).map(|n| (n % 200) as u8).collect()),
            ("all in noise", noise(4096, 5).map(|n| n as u8).collect()),
            ("all in runs", (0..4096).map(|i| (i / 16) as u8).collect()),
            ("one long run after a change", (0..4096).map(|i| if i == 0 { 1 } else { 2 }).collect()),
        ] {
            let size = zrle_round_trip(rect, &pixels, &table);
            assert!(size < 4096 + 64, "{name}: {size} bytes");
        }
    }

    #[test]
    fn narrow_and_partly_full_tiles_come_back_too() {
        let table = eight_bit();
        for (w, h) in [(1, 1), (1, 70), (70, 1), (3, 3), (65, 65), (130, 7), (7, 130)] {
            for (seed, levels) in [(1, 2), (2, 4), (3, 16), (4, 256)] {
                let pixels: Vec<u8> = noise((w * h) as usize, seed).map(|n| (n % levels) as u8).collect();
                zrle_round_trip(Rect::new(0, 0, w, h), &pixels, &table);
            }
        }
    }

    #[test]
    fn colours_come_back_in_whatever_format_was_asked_for() {
        let mut little = PixelFormat::default().encode();
        let rect = Rect::new(0, 0, 70, 70);
        let pixels: Vec<u8> = noise(4900, 9).map(|n| (n & 3) as u8 * 80).collect();
        assert_eq!(PixelFormat::default().table().compressed(255), [255, 255, 255], "the unused byte left out");
        zrle_round_trip(rect, &pixels, &PixelFormat::default().table());
        // Big-endian, with the unused byte at the front of each pixel written.
        little[2] = 1;
        let big = PixelFormat::parse(&little).unwrap().table();
        assert_eq!(big.compressed(255), [255, 255, 255]);
        zrle_round_trip(rect, &pixels, &big);
        // Using the top three bytes, little-endian: the unused one is written first.
        let mut top = PixelFormat::default().encode();
        top[10..13].copy_from_slice(&[24, 16, 8]);
        let top = PixelFormat::parse(&top).unwrap().table();
        assert_eq!(top.compressed(255), [255, 255, 255]);
        assert_eq!(top.pixel(255), [0, 255, 255, 255]);
        zrle_round_trip(rect, &pixels, &top);
        // Using all four, there's no byte to leave out.
        let mut full = PixelFormat::default().encode();
        full[1] = 32;
        full[4..10].copy_from_slice(&[0, 255, 0, 255, 0, 255]);
        full[10..13].copy_from_slice(&[24, 12, 0]);
        let full = PixelFormat::parse(&full).unwrap().table();
        assert_eq!(full.compressed(0).len(), 4);
        zrle_round_trip(rect, &pixels, &full);
    }

    #[test]
    fn an_unused_byte_is_left_out_whatever_the_depth_says() {
        // The format a Mac's Screen Sharing was seen asking for.
        let mut bytes = PixelFormat::default().encode();
        bytes[1] = 32;
        let asked = PixelFormat::parse(&bytes).unwrap().table();
        assert_eq!(asked.compressed(255), [255, 255, 255]);
        // It still gets all of a pixel where nothing's being left out.
        assert_eq!(asked.pixel(255), [255, 255, 255, 0]);
    }

    #[test]
    fn a_rectangle_turns_and_turns_back() {
        let rect = Rect::new(10, 20, 30, 40);
        // The screen's bottom left is the turned one's top left, and its top edge the right.
        assert_eq!(to_landscape(Rect::new(0, 950, 5, 10), 960), Rect::new(0, 0, 10, 5));
        assert_eq!(to_landscape(Rect::new(0, 0, 5, 10), 960), Rect::new(950, 0, 10, 5));
        assert_eq!(from_landscape(to_landscape(rect, 960), 960), rect);
        assert_eq!(to_landscape(from_landscape(rect, 960), 960), rect);
    }

    #[test]
    fn a_change_of_size_is_a_rectangle_of_its_own_kind() {
        assert_eq!(resized(1448, 1072), [0, 0, 0, 1, 0, 0, 0, 0, 0x05, 0xa8, 0x04, 0x30, 0xff, 0xff, 0xff, 0x21]);
        assert!(can_resize(&[16, -223]));
        assert!(!can_resize(&[16, 5]));
    }

    #[test]
    fn the_compression_runs_on_from_one_rectangle_to_the_next() {
        let table = PixelFormat::default().table();
        let (mut stream, mut client) = (Stream::default(), ZrleClient::new(3));
        let rect = Rect::new(0, 0, 64, 64);
        for seed in 0..6 {
            let pixels: Vec<u8> = noise(4096, seed).map(|n| (n % 40) as u8).collect();
            let mut out = Vec::new();
            zrle(&mut out, rect, &pixels, &table, &mut stream);
            assert_eq!(client.read(&out, rect), expected(&pixels, &table), "rectangle {seed}");
        }
    }

    #[test]
    fn a_screen_thats_all_noise_still_comes_through_whole() {
        // Compression that can't compress has to grow its room to finish.
        let table = PixelFormat::default().table();
        let rect = Rect::new(0, 0, 1072, 1448);
        let pixels: Vec<u8> = noise(1072 * 1448, 7).map(|n| n as u8).collect();
        zrle_round_trip(rect, &pixels, &table);
    }

    #[test]
    fn a_white_screen_is_next_to_nothing() {
        let table = PixelFormat::default().table();
        let size = zrle_round_trip(Rect::new(0, 0, 1072, 1448), &vec![255u8; 1072 * 1448], &table);
        assert!(size < 500, "{size} bytes");
    }

    /// How a real screen comes out, each way, from PGM files named in `VNC_SCREENS`:
    /// `cargo test --lib -- --ignored vnc_sizes --nocapture`.
    #[test]
    #[ignore]
    fn vnc_sizes() {
        let table = PixelFormat::default().table();
        for path in std::env::var("VNC_SCREENS").unwrap().split_whitespace() {
            let bytes = std::fs::read(path).unwrap();
            let mut at = 0;
            let mut fields = Vec::new();
            while fields.len() < 3 {
                let end = at + bytes[at..].iter().position(u8::is_ascii_whitespace).unwrap();
                fields.push(String::from_utf8_lossy(&bytes[at..end]).into_owned());
                at = end + 1;
            }
            let (w, h): (i32, i32) = (fields[1].parse().unwrap(), fields[2].parse().unwrap());
            let at = bytes.len() - (w * h) as usize;
            let rect = Rect::new(0, 0, w, h);
            let pixels = &bytes[at..];
            let size = |encoding| update(&[(rect, pixels.to_vec())], encoding, &table, &mut Stream::default()).len();
            let mut grey = PixelFormat::default().encode();
            grey[0] = 8;
            grey[1] = 8;
            grey[3] = 0;
            let eight = PixelFormat::parse(&grey).unwrap().table();
            let start = std::time::Instant::now();
            let zrle_size = size(Encoding::Zrle);
            let took = start.elapsed();
            let in_eight = update(&[(rect, pixels.to_vec())], Encoding::Zrle, &eight, &mut Stream::default()).len();
            println!("{path}: raw {} hextile {} zrle {zrle_size} ({took:?} here) zrle in 8 bits {in_eight}", size(Encoding::Raw), size(Encoding::Hextile));
        }
    }

    fn key(keysym: u32, down: bool, modifiers: &mut Modifiers) -> Option<KeyEvent> {
        key_event(keysym, down, modifiers)
    }

    #[test]
    fn keys_mean_what_they_say() {
        let mut m = Modifiers::default();
        assert_eq!(key(b'a'.into(), true, &mut m).unwrap().text, Some('a'));
        assert_eq!(key(b'a'.into(), false, &mut m).unwrap().state, KeyState::Released);
        assert_eq!(key(0xff0d, true, &mut m).unwrap().key, Key::Enter);
        assert_eq!(key(0xff08, true, &mut m).unwrap().key, Key::Backspace);
        assert_eq!(key(0xff51, true, &mut m).unwrap().key, Key::Left);
        assert_eq!(key(0xffbe, true, &mut m).unwrap().key, Key::F(1));
        assert_eq!(key(0xe9, true, &mut m).unwrap().text, Some('é'));
        assert_eq!(key(0x0100_0161, true, &mut m).unwrap().text, Some('š'));
        assert_eq!(key(0xfe03, true, &mut m), None, "a key nobody's heard of");
        assert_eq!(key(0x0100_d800, true, &mut m), None, "not a character");
    }

    #[test]
    fn modifiers_stay_held_until_let_go_and_control_types_nothing() {
        let mut m = Modifiers::default();
        assert_eq!(key(0xffe3, true, &mut m), None);
        let held = key(b'c'.into(), true, &mut m).unwrap();
        assert!(held.modifiers.ctrl);
        assert_eq!((held.key, held.text), (Key::Char('c'), None));
        assert_eq!(key(0xffe3, false, &mut m), None);
        assert_eq!(key(b'c'.into(), true, &mut m).unwrap().text, Some('c'));
    }
}

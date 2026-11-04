//! The two kinds of raster a computer sends a printer: PWG raster and Apple's URF. Both
//! are a header per page, then lines packed the same way. What comes in is anyone's on
//! the network, so nothing here trusts it: sizes are checked before anything's made of
//! that size, and running out of input is an error like any other.
//!
//! Pages get kept the same way, in grey with a small header of their own: a page is mostly
//! white, and reading a few kilobytes off the store and unpacking them beats reading megabytes.

use std::io::{self, Read, Write};

const PWG_MAGIC: &[u8; 4] = b"RaS2";
const URF_MAGIC: &[u8; 8] = b"UNIRAST\0";
const PWG_HEADER: usize = 1796;
const URF_HEADER: usize = 32;
const KEPT_MAGIC: &[u8; 4] = b"DWP1";

/// A page bigger than this isn't a page: A3 at 600 dpi is about 70 million pixels, and
/// we offer nothing near that. What gets asked for is checked against this first.
const MOST_SIDE: u32 = 8192;
const MOST_PIXELS: u64 = 40_000_000;
pub const MOST_PAGES: u32 = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Pwg,
    Urf,
}

/// What kind of raster this starts with, if it's one.
pub fn format_of(start: &[u8]) -> Option<Format> {
    if start.starts_with(PWG_MAGIC) {
        Some(Format::Pwg)
    } else if start.starts_with(URF_MAGIC) {
        Some(Format::Urf)
    } else {
        None
    }
}

/// How many bytes are needed to tell.
pub const MAGIC_LEN: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Page {
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
    bytes_per_pixel: usize,
}

fn invalid(why: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why.into())
}

fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

impl Page {
    fn new(width: u32, height: u32, dpi: u32, bits: u32) -> io::Result<Page> {
        if width == 0 || height == 0 || width > MOST_SIDE || height > MOST_SIDE || u64::from(width) * u64::from(height) > MOST_PIXELS {
            return Err(invalid(format!("a page of {width} by {height} won't do")));
        }
        let bytes_per_pixel = match bits {
            8 => 1,
            24 => 3,
            _ => return Err(invalid(format!("{bits} bits per pixel won't do"))),
        };
        Ok(Page { width, height, dpi, bytes_per_pixel })
    }
}

/// Reads a whole buffer, or says there's nothing at all left, which between pages is fine.
fn read_all_or_none(input: &mut impl Read, buf: &mut [u8]) -> io::Result<bool> {
    let mut got = 0;
    while got < buf.len() {
        match input.read(&mut buf[got..]) {
            Ok(0) if got == 0 => return Ok(false),
            Ok(0) => return Err(invalid("it ends part way through a header")),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

fn read_byte(input: &mut impl Read) -> io::Result<u8> {
    let mut byte = [0u8];
    input.read_exact(&mut byte)?;
    Ok(byte[0])
}

/// Grey, from what a pixel was sent as.
fn grey(pixel: &[u8]) -> u8 {
    match *pixel {
        [r, g, b] => ((u32::from(r) * 77 + u32::from(g) * 150 + u32::from(b) * 29) >> 8) as u8,
        [g, ..] => g,
        [] => 255,
    }
}

/// One line, unpacked into `row`, in grey.
fn read_line(input: &mut impl Read, page: &Page, row: &mut [u8]) -> io::Result<()> {
    let width = row.len();
    let mut pixel = [0u8; 3];
    let pixel = &mut pixel[..page.bytes_per_pixel];
    let mut x = 0;
    while x < width {
        let control = read_byte(input)?;
        match control {
            // The rest of the line is white.
            128 => {
                row[x..].fill(255);
                x = width;
            }
            0..=127 => {
                let count = usize::from(control) + 1;
                input.read_exact(pixel)?;
                let end = x.checked_add(count).filter(|e| *e <= width).ok_or_else(|| invalid("a run goes past the end of the line"))?;
                row[x..end].fill(grey(pixel));
                x = end;
            }
            129..=255 => {
                let count = 257 - usize::from(control);
                if x + count > width {
                    return Err(invalid("a run goes past the end of the line"));
                }
                for at in &mut row[x..x + count] {
                    input.read_exact(pixel)?;
                    *at = grey(pixel);
                }
                x += count;
            }
        }
    }
    Ok(())
}

/// Where the lines of a page go, in grey, a byte a pixel, with how many times each comes.
pub trait Lines {
    fn lines(&mut self, row: &[u8], count: u32) -> io::Result<()>;
}

impl Lines for Vec<u8> {
    fn lines(&mut self, row: &[u8], count: u32) -> io::Result<()> {
        for _ in 0..count {
            self.extend_from_slice(row);
        }
        Ok(())
    }
}

/// The lines of a page.
fn read_page(input: &mut impl Read, page: &Page, out: &mut impl Lines) -> io::Result<()> {
    let mut row = vec![0u8; page.width as usize];
    let mut y = 0;
    while y < page.height {
        let repeat = u32::from(read_byte(input)?) + 1;
        read_line(input, page, &mut row)?;
        let lines = repeat.min(page.height - y);
        out.lines(&row, lines)?;
        y += lines;
    }
    Ok(())
}

/// Keeps a page: a header, then its lines packed as they came.
pub struct Kept<W: Write> {
    out: W,
}

impl<W: Write> Kept<W> {
    pub fn new(mut out: W, page: &Page) -> io::Result<Kept<W>> {
        out.write_all(KEPT_MAGIC)?;
        out.write_all(&page.width.to_be_bytes())?;
        out.write_all(&page.height.to_be_bytes())?;
        Ok(Kept { out })
    }

    pub fn finish(mut self) -> io::Result<()> {
        self.out.flush()
    }
}

impl<W: Write> Lines for Kept<W> {
    fn lines(&mut self, row: &[u8], mut count: u32) -> io::Result<()> {
        let packed = pack_line(row);
        while count > 0 {
            let lines = count.min(256);
            self.out.write_all(&[(lines - 1) as u8])?;
            self.out.write_all(&packed)?;
            count -= lines;
        }
        Ok(())
    }
}

/// A line of grey, packed: runs of the same, stretches of different, and white to the end.
fn pack_line(row: &[u8]) -> Vec<u8> {
    let white = row.iter().rposition(|p| *p != 255).map_or(0, |last| last + 1);
    let body = &row[..white];
    let mut out = Vec::with_capacity(16);
    let mut x = 0;
    while x < body.len() {
        let run = body[x..].iter().take(128).take_while(|p| **p == body[x]).count();
        if run > 1 || x + 1 == body.len() {
            out.extend_from_slice(&[(run - 1) as u8, body[x]]);
            x += run;
            continue;
        }
        let start = x;
        x += 1;
        // Different ones, up to where a run starts.
        while x < body.len() && x - start < 128 && body.get(x + 1) != Some(&body[x]) {
            x += 1;
        }
        let count = x - start;
        if count == 1 {
            out.extend_from_slice(&[0, body[start]]);
        } else {
            out.push((257 - count) as u8);
            out.extend_from_slice(&body[start..x]);
        }
    }
    if white < row.len() {
        out.push(128);
    }
    out
}

/// A page kept with [`Kept`], as its size and its pixels. It may be anything by now, as it's
/// been on the store, so it's treated as what came from the network was.
pub fn read_kept(data: &[u8]) -> io::Result<(u32, u32, Vec<u8>)> {
    let header = data.get(..12).filter(|h| h.starts_with(KEPT_MAGIC)).ok_or_else(|| invalid("that's not a page"))?;
    let page = Page::new(word(header, 4), word(header, 8), 0, 8)?;
    let mut pixels = Pixels { pixels: vec![255; page.width as usize * page.height as usize], at: 0 };
    let mut input = &data[12..];
    read_page(&mut input, &page, &mut pixels)?;
    Ok((page.width, page.height, pixels.pixels))
}

/// Lines written straight into a page's worth of pixels.
struct Pixels {
    pixels: Vec<u8>,
    at: usize,
}

impl Lines for Pixels {
    fn lines(&mut self, row: &[u8], count: u32) -> io::Result<()> {
        for _ in 0..count {
            let end = self.at + row.len();
            self.pixels.get_mut(self.at..end).ok_or_else(|| invalid("too many lines"))?.copy_from_slice(row);
            self.at = end;
        }
        Ok(())
    }
}

fn pwg_page(header: &[u8]) -> io::Result<Page> {
    Page::new(word(header, 372), word(header, 376), word(header, 276), word(header, 388))
}

fn urf_page(header: &[u8]) -> io::Result<Page> {
    Page::new(word(header, 12), word(header, 16), word(header, 20), u32::from(header[0]))
}

/// Reads all the pages of a raster. `start` is asked for somewhere to put each, given what
/// it is, and `done` told when it's all there. It returns how many pages it found, and
/// a page cut short or malformed is an error, leaving those before it as they are.
pub fn decode<R: Read, W: Lines>(mut input: R, mut start: impl FnMut(&Page, u32) -> io::Result<W>, mut done: impl FnMut(W, u32) -> io::Result<()>) -> io::Result<u32> {
    let mut magic = [0u8; 4];
    input.read_exact(&mut magic)?;
    let format = if &magic == PWG_MAGIC {
        Format::Pwg
    } else if magic == URF_MAGIC[..4] {
        let mut rest = [0u8; 8];
        input.read_exact(&mut rest)?;
        if rest[..4] != URF_MAGIC[4..] {
            return Err(invalid("it isn't a raster"));
        }
        Format::Urf
    } else {
        return Err(invalid("it isn't a raster"));
    };
    let mut header = vec![0u8; if format == Format::Pwg { PWG_HEADER } else { URF_HEADER }];
    let mut pages = 0;
    while read_all_or_none(&mut input, &mut header)? {
        if pages >= MOST_PAGES {
            return Err(invalid(format!("it's more than {MOST_PAGES} pages")));
        }
        let page = if format == Format::Pwg { pwg_page(&header)? } else { urf_page(&header)? };
        let mut out = start(&page, pages)?;
        read_page(&mut input, &page, &mut out)?;
        done(out, pages)?;
        pages += 1;
    }
    Ok(pages)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    fn pwg_header(width: u32, height: u32, bits: u32) -> Vec<u8> {
        let mut h = vec![0u8; PWG_HEADER];
        h[276..280].copy_from_slice(&300u32.to_be_bytes());
        h[372..376].copy_from_slice(&width.to_be_bytes());
        h[376..380].copy_from_slice(&height.to_be_bytes());
        h[388..392].copy_from_slice(&bits.to_be_bytes());
        h
    }

    fn urf_header(width: u32, height: u32, bits: u8) -> Vec<u8> {
        let mut h = vec![0u8; URF_HEADER];
        h[0] = bits;
        h[12..16].copy_from_slice(&width.to_be_bytes());
        h[16..20].copy_from_slice(&height.to_be_bytes());
        h[20..24].copy_from_slice(&300u32.to_be_bytes());
        h
    }

    /// A one-page grey PWG raster of `lines`.
    pub(in crate::print) fn pwg(width: u32, height: u32, lines: &[u8]) -> Vec<u8> {
        [PWG_MAGIC.as_slice(), &pwg_header(width, height, 8), lines].concat()
    }

    fn urf(width: u32, height: u32, bits: u8, lines: &[u8]) -> Vec<u8> {
        [URF_MAGIC.as_slice(), &1u32.to_be_bytes(), &urf_header(width, height, bits), lines].concat()
    }

    fn pages(data: &[u8]) -> io::Result<Vec<(u32, u32, Vec<u8>)>> {
        let mut found = Vec::new();
        let mut sizes = Vec::new();
        let n = decode(
            data,
            |page, _| {
                sizes.push((page.width, page.height));
                Ok(Vec::new())
            },
            |out: Vec<u8>, _| {
                found.push(out);
                Ok(())
            },
        )?;
        assert_eq!(n as usize, found.len());
        Ok(sizes.into_iter().zip(found).map(|((w, h), out)| (w, h, out)).collect())
    }

    /// Keeps these pixels and reads them back.
    fn round_trip(width: u32, height: u32, pixels: &[u8]) -> Vec<u8> {
        let page = Page::new(width, height, 300, 8).unwrap();
        let mut kept = Vec::new();
        {
            let mut out = Kept::new(&mut kept, &page).unwrap();
            for row in pixels.chunks(width as usize) {
                out.lines(row, 1).unwrap();
            }
            out.finish().unwrap();
        }
        let (w, h, back) = read_kept(&kept).unwrap();
        assert_eq!((w, h), (width, height));
        assert_eq!(back, pixels);
        kept
    }

    #[test]
    fn a_kept_page_comes_back_exactly() {
        round_trip(1, 1, &[7]);
        round_trip(1, 1, &[255]);
        round_trip(3, 2, &[1, 2, 3, 4, 5, 6]);
        round_trip(4, 1, &[9, 9, 255, 255]);
        round_trip(5, 1, &[1, 1, 2, 3, 3]);
        round_trip(6, 1, &[1, 2, 2, 3, 4, 5]);
        round_trip(2, 2, &[255, 255, 255, 255]);
        // Longer than a run or a stretch can be.
        let mut noise = 12345u32;
        let wide: Vec<u8> = (0..4000)
            .map(|i| {
                noise = noise.wrapping_mul(1_103_515_245).wrapping_add(12345);
                if i % 700 < 300 { 40 } else { (noise >> 16) as u8 }
            })
            .collect();
        round_trip(1000, 4, &wide);
        round_trip(500, 1, &[0; 500]);
    }

    #[test]
    fn every_short_line_of_a_few_values_comes_back() {
        let values = [0u8, 1, 255];
        for len in 1..=7u32 {
            for mut n in 0..3u32.pow(len) {
                let mut row = Vec::new();
                for _ in 0..len {
                    row.push(values[(n % 3) as usize]);
                    n /= 3;
                }
                round_trip(len, 1, &row);
            }
        }
    }

    #[test]
    fn a_page_of_text_is_a_small_fraction_of_its_pixels() {
        let (width, height) = (2480u32, 3508u32);
        let mut pixels = vec![255u8; (width * height) as usize];
        for line in (200..3300).step_by(70) {
            for y in line..line + 30 {
                for x in (200..2200).step_by(13) {
                    pixels[y * width as usize + x] = 0;
                    pixels[y * width as usize + x + 1] = 90;
                }
            }
        }
        let kept = round_trip(width, height, &pixels);
        assert!(kept.len() * 5 < pixels.len(), "{} bytes", kept.len());
    }

    #[test]
    fn many_lines_the_same_take_several_repeats() {
        let page = Page::new(2, 600, 300, 8).unwrap();
        let mut kept = Vec::new();
        let mut out = Kept::new(&mut kept, &page).unwrap();
        out.lines(&[5, 5], 600).unwrap();
        drop(out);
        assert_eq!(read_kept(&kept).unwrap().2, vec![5; 1200]);
    }

    #[test]
    fn a_kept_page_gone_bad_is_an_error_and_nothing_worse() {
        let page = Page::new(3, 2, 300, 8).unwrap();
        let mut kept = Vec::new();
        let mut out = Kept::new(&mut kept, &page).unwrap();
        out.lines(&[1, 2, 3], 2).unwrap();
        drop(out);
        assert!(read_kept(b"").is_err());
        assert!(read_kept(b"P5\n1 1\n255\n\0\0\0\0\0").is_err());
        for n in 0..kept.len() {
            assert!(read_kept(&kept[..n]).is_err(), "{n} bytes");
        }
        for at in 0..kept.len() {
            for byte in [0, 1, 127, 128, 129, 255] {
                let mut bad = kept.clone();
                bad[at] = byte;
                let _ = read_kept(&bad);
            }
        }
        let mut huge = KEPT_MAGIC.to_vec();
        huge.extend_from_slice(&[0xff; 8]);
        assert!(read_kept(&huge).is_err());
    }

    #[test]
    fn it_knows_each_kind_by_how_it_starts() {
        assert_eq!(format_of(b"RaS2...."), Some(Format::Pwg));
        assert_eq!(format_of(b"UNIRAST\0"), Some(Format::Urf));
        assert_eq!(format_of(b"%PDF-1.7"), None);
        assert_eq!(format_of(b""), None);
    }

    #[test]
    fn lines_unpack_with_runs_literals_and_white() {
        // One line, then that line again twice: a run of 2, two literals and white to the end.
        let lines = [2, 1, 0x10, 255, 0x20, 0x30, 128];
        let got = pages(&pwg(6, 3, &lines)).unwrap();
        let line = [0x10, 0x10, 0x20, 0x30, 255, 255];
        assert_eq!(got, [(6, 3, [line, line, line].concat())]);
    }

    #[test]
    fn urf_reads_the_same_and_colour_turns_grey() {
        let got = pages(&urf(2, 1, 8, &[0, 1, 0x40])).unwrap();
        assert_eq!(got, [(2, 1, vec![0x40, 0x40])]);
        let got = pages(&urf(1, 1, 24, &[0, 0, 255, 255, 255])).unwrap();
        assert_eq!(got[0].2, [255]);
        let black = pages(&urf(1, 1, 24, &[0, 0, 0, 0, 0])).unwrap();
        assert_eq!(black[0].2, [0]);
    }

    #[test]
    fn several_pages_come_out_separately() {
        let page = [pwg_header(1, 1, 8), vec![0, 0, 0x55]].concat();
        let data = [PWG_MAGIC.as_slice(), &page, &page, &page].concat();
        assert_eq!(pages(&data).unwrap().len(), 3);
    }

    #[test]
    fn a_repeat_past_the_end_of_the_page_stops_at_the_end() {
        assert_eq!(pages(&pwg(1, 2, &[200, 0, 9])).unwrap(), [(1, 2, vec![9, 9])]);
    }

    #[test]
    fn sizes_are_refused_before_anything_is_made_of_them() {
        let huge = pwg(u32::MAX, u32::MAX, &[]);
        assert!(pages(&huge).is_err());
        assert!(pages(&pwg(8192, 8192, &[])).is_err(), "each side is fine, but not both");
        assert!(pages(&pwg(0, 10, &[])).is_err());
        let thin = [PWG_MAGIC.as_slice(), &pwg_header(100, 100, 1)].concat();
        assert!(pages(&thin).is_err(), "one bit a pixel");
        // A bomb: a few bytes claiming a vast page runs out, having made one line of it.
        assert!(pages(&pwg(6000, 6000, &[255, 128])).is_err());
    }

    #[test]
    fn too_many_pages_is_refused() {
        let page = [pwg_header(1, 1, 8), vec![0, 0, 0x55]].concat();
        let mut data = PWG_MAGIC.to_vec();
        for _ in 0..=MOST_PAGES {
            data.extend_from_slice(&page);
        }
        assert!(pages(&data).is_err());
    }

    #[test]
    fn runs_past_the_end_of_a_line_are_refused() {
        assert!(pages(&pwg(2, 1, &[0, 5, 1])).is_err());
        assert!(pages(&pwg(2, 1, &[0, 200, 1])).is_err());
    }

    #[test]
    fn no_way_of_cutting_it_short_upsets_it() {
        // Ending right after the start is a raster of no pages, and no other way is fine.
        let no_page = |data: &[u8]| pages(data).map_or(true, |p| p.is_empty());
        let whole = pwg(6, 3, &[2, 1, 0x10, 255, 0x20, 0x30, 128]);
        for n in 0..whole.len() {
            assert!(no_page(&whole[..n]), "{n} bytes");
        }
        let urf = urf(2, 1, 8, &[0, 1, 0x40]);
        for n in 0..urf.len() {
            assert!(no_page(&urf[..n]), "{n} bytes");
        }
    }

    #[test]
    fn nor_does_any_byte_being_wrong() {
        let whole = pwg(6, 3, &[2, 1, 0x10, 255, 0x20, 0x30, 128]);
        for at in 0..whole.len() {
            for byte in [0, 1, 127, 128, 129, 255] {
                let mut bad = whole.clone();
                bad[at] = byte;
                let _ = pages(&bad);
            }
        }
    }
}

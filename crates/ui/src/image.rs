//! Pictures from files: PNG, JPEG, WebP and GIF (its first frame), made grey, scaled and
//! dithered to the panel's 16 greys once, here, so showing one is only copying it.
//!
//! The format comes from the bytes, never a name. Anything over [`MOST_PIXELS`] is refused
//! from its header, before its pixels take any memory.

use std::fmt;
use std::io::Cursor;

use crate::surface::{Grey, Surface, quantize};

/// The most pixels a picture can have, about 40 megapixels: 40 MB once grey, and more
/// while a WebP is decoded.
pub const MOST_PIXELS: u64 = 40_000_000;

/// How close to white or black a grey is to count as it, so that paper with a little
/// noise in it, as a JPEG's has, stays clean.
const SNAP: Grey = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Not a PNG, JPEG, WebP or GIF.
    Unknown,
    /// More pixels than [`MOST_PIXELS`].
    TooBig,
    /// Damaged or cut short.
    Corrupt,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Error::Unknown => "not a PNG, JPEG, WebP or GIF image",
            Error::TooBig => "image too big to show",
            Error::Corrupt => "image damaged or incomplete",
        })
    }
}

impl std::error::Error for Error {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Png,
    Jpeg,
    Webp,
    Gif,
}

fn sniff(bytes: &[u8]) -> Option<Format> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(Format::Png)
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some(Format::Jpeg)
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some(Format::Webp)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(Format::Gif)
    } else {
        None
    }
}

/// Its width and height, from the header alone, if it's a picture this reads.
pub fn size(bytes: &[u8]) -> Option<(u32, u32)> {
    match sniff(bytes)? {
        Format::Png => {
            let mut decoder = png::Decoder::new(Cursor::new(bytes));
            let info = decoder.read_header_info().ok()?;
            Some((info.width, info.height))
        }
        Format::Jpeg => {
            let mut decoder = jpeg_decoder(bytes);
            decoder.decode_headers().ok()?;
            let (w, h) = decoder.dimensions()?;
            Some((w as u32, h as u32))
        }
        Format::Webp => image_webp::WebPDecoder::new(Cursor::new(bytes)).ok().map(|d| d.dimensions()),
        Format::Gif => gif_size(bytes),
    }
}

/// A GIF's screen size is right after its signature, and the decoder wants more than that.
fn gif_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let &[w0, w1, h0, h1] = bytes.get(6..10)? else { return None };
    Some((u32::from(u16::from_le_bytes([w0, w1])), u32::from(u16::from_le_bytes([h0, h1]))))
}

/// The picture in `bytes`, `width` wide or as wide as it is, but no bigger than `most`
/// (width, height) either way, and in the panel's 16 greys. Transparent pixels are
/// on white paper.
///
/// The greys are dithered with Floyd–Steinberg. With 16 levels its noise is fine enough
/// not to read as a texture, flat black and white (most line art) has no error to spread
/// and stays crisp, and as it's done once here, its not being local costs nothing. An
/// ordered dither's regular grid beats against the sampling that shows a picture smaller.
pub fn decode(bytes: &[u8], width: Option<u32>, most: (u32, u32)) -> Result<Surface, Error> {
    let grey = match sniff(bytes).ok_or(Error::Unknown)? {
        Format::Png => png_grey(bytes)?,
        Format::Jpeg => jpeg_grey(bytes)?,
        Format::Webp => webp_grey(bytes)?,
        Format::Gif => gif_grey(bytes)?,
    };
    let (w, h) = fit((grey.width as u32, grey.height as u32), width, most);
    if u64::from(w) * u64::from(h) > MOST_PIXELS {
        return Err(Error::TooBig);
    }
    let mut out = if (w as i32, h as i32) == (grey.width, grey.height) { grey } else { grey.scaled(grey.bounds(), w as i32, h as i32) };
    dither(&mut out);
    Ok(out)
}

/// How big `natural` comes out, `width` wide if given, within `most`, the same shape.
fn fit(natural: (u32, u32), width: Option<u32>, most: (u32, u32)) -> (u32, u32) {
    let (w, h) = (f64::from(natural.0.max(1)), f64::from(natural.1.max(1)));
    let scale = (width.map_or(w, f64::from) / w).min(f64::from(most.0) / w).min(f64::from(most.1) / h);
    let side = |v: f64, limit: u32| ((v * scale).round() as u32).clamp(1, limit.max(1));
    (side(w, most.0), side(h, most.1))
}

/// Refuses a picture this size before its pixels are read.
fn check(width: u64, height: u64) -> Result<(), Error> {
    if width == 0 || height == 0 {
        Err(Error::Corrupt)
    } else if width * height > MOST_PIXELS {
        Err(Error::TooBig)
    } else {
        Ok(())
    }
}

/// How a decoder lays out a pixel.
#[derive(Clone, Copy)]
enum Layout {
    Grey,
    GreyAlpha,
    Rgb,
    Rgba,
}

impl Layout {
    fn bytes(self) -> usize {
        match self {
            Layout::Grey => 1,
            Layout::GreyAlpha => 2,
            Layout::Rgb => 3,
            Layout::Rgba => 4,
        }
    }

    fn grey(self, px: &[u8]) -> Grey {
        match self {
            Layout::Grey => px[0],
            Layout::GreyAlpha => on_paper(px[0], px[1]),
            Layout::Rgb => luma(px[0], px[1], px[2]),
            Layout::Rgba => on_paper(luma(px[0], px[1], px[2]), px[3]),
        }
    }
}

/// Rec. 601 weights, in 256ths, as a JPEG's own luma has.
fn luma(r: u8, g: u8, b: u8) -> Grey {
    ((77 * u32::from(r) + 150 * u32::from(g) + 29 * u32::from(b) + 128) >> 8) as Grey
}

/// `grey` showing `alpha` of 255 over white.
fn on_paper(grey: Grey, alpha: u8) -> Grey {
    let (g, a) = (u32::from(grey), u32::from(alpha));
    ((g * a + 255 * (255 - a) + 127) / 255) as Grey
}

/// Turns `buf`, pixels laid out as `layout`, into one grey byte each, in place.
fn grey_in_place(buf: &mut Vec<u8>, layout: Layout) {
    let n = layout.bytes();
    for i in 0..buf.len() / n {
        // Pixel `i` is read from at or after `i` before anything is written there.
        buf[i] = layout.grey(&buf[i * n..i * n + n]);
    }
    buf.truncate(buf.len() / n);
}

fn surface(width: u32, height: u32, pixels: Vec<Grey>) -> Surface {
    Surface { width: width as i32, height: height as i32, pixels }
}

fn png_grey(bytes: &[u8]) -> Result<Surface, Error> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    let info = decoder.read_header_info().map_err(|_| Error::Corrupt)?;
    let (width, height) = (info.width, info.height);
    check(u64::from(width), u64::from(height))?;
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|_| Error::Corrupt)?;
    let layout = match reader.output_color_type().0 {
        png::ColorType::Grayscale => Layout::Grey,
        png::ColorType::GrayscaleAlpha => Layout::GreyAlpha,
        png::ColorType::Rgb => Layout::Rgb,
        png::ColorType::Rgba => Layout::Rgba,
        png::ColorType::Indexed => return Err(Error::Corrupt),
    };
    let w = width as usize;
    let mut pixels = vec![255; w * height as usize];
    let mut line = vec![0; w];
    let mut y = 0;
    // A row at a time, so only the grey copy is ever whole.
    while let Some(row) = reader.next_interlaced_row().map_err(|_| Error::Corrupt)? {
        let data = row.data();
        let count = (data.len() / layout.bytes()).min(w);
        for (g, px) in line.iter_mut().zip(data.chunks_exact(layout.bytes())) {
            *g = layout.grey(px);
        }
        match row.interlace() {
            png::InterlaceInfo::Adam7(pass) => png::expand_interlaced_row(&mut pixels, w, &line[..count], pass, 8),
            png::InterlaceInfo::Null(_) => {
                if let Some(target) = pixels.get_mut(y * w..(y + 1) * w) {
                    target[..count].copy_from_slice(&line[..count]);
                }
                y += 1;
            }
        }
    }
    Ok(surface(width, height, pixels))
}

fn jpeg_decoder(bytes: &[u8]) -> zune_jpeg::JpegDecoder<zune_jpeg::zune_core::bytestream::ZCursor<&[u8]>> {
    use zune_jpeg::zune_core::options::DecoderOptions;
    // Its own limits are lower than a JPEG can be; ours are checked instead.
    let options = DecoderOptions::default().set_max_width(usize::from(u16::MAX)).set_max_height(usize::from(u16::MAX));
    zune_jpeg::JpegDecoder::new_with_options(zune_jpeg::zune_core::bytestream::ZCursor::new(bytes), options)
}

fn jpeg_grey(bytes: &[u8]) -> Result<Surface, Error> {
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    let mut decoder = jpeg_decoder(bytes);
    decoder.decode_headers().map_err(|_| Error::Corrupt)?;
    let (width, height) = decoder.dimensions().ok_or(Error::Corrupt)?;
    check(width as u64, height as u64)?;
    // Print colours only go to RGB.
    let (out, layout) = match decoder.input_colorspace() {
        Some(ColorSpace::CMYK | ColorSpace::YCCK) => (ColorSpace::RGB, Layout::Rgb),
        _ => (ColorSpace::Luma, Layout::Grey),
    };
    decoder.set_options(decoder.options().jpeg_set_out_colorspace(out));
    let mut pixels = vec![0; decoder.output_buffer_size().ok_or(Error::Corrupt)?];
    decoder.decode_into(&mut pixels).map_err(|_| Error::Corrupt)?;
    grey_in_place(&mut pixels, layout);
    if pixels.len() != width * height {
        return Err(Error::Corrupt);
    }
    Ok(surface(width as u32, height as u32, pixels))
}

fn webp_grey(bytes: &[u8]) -> Result<Surface, Error> {
    let mut decoder = image_webp::WebPDecoder::new(Cursor::new(bytes)).map_err(|_| Error::Corrupt)?;
    let (width, height) = decoder.dimensions();
    check(u64::from(width), u64::from(height))?;
    let layout = if decoder.has_alpha() { Layout::Rgba } else { Layout::Rgb };
    let mut pixels = vec![0; decoder.output_buffer_size().ok_or(Error::TooBig)?];
    decoder.read_image(&mut pixels).map_err(|_| Error::Corrupt)?;
    grey_in_place(&mut pixels, layout);
    Ok(surface(width, height, pixels))
}

fn gif_options() -> gif::DecodeOptions {
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::Indexed);
    if let Some(limit) = std::num::NonZeroU64::new(MOST_PIXELS) {
        options.set_memory_limit(gif::MemoryLimit::Bytes(limit));
    }
    options
}

fn gif_grey(bytes: &[u8]) -> Result<Surface, Error> {
    let (width, height) = gif_size(bytes).ok_or(Error::Corrupt)?;
    check(u64::from(width), u64::from(height))?;
    let mut decoder = gif_options().read_info(bytes).map_err(|_| Error::Corrupt)?;
    let frame = decoder.next_frame_info().map_err(|_| Error::Corrupt)?.ok_or(Error::Corrupt)?;
    let (left, top, w, h, transparent) = (usize::from(frame.left), usize::from(frame.top), usize::from(frame.width), usize::from(frame.height), frame.transparent);
    check(w as u64, h as u64)?;
    let mut indices = vec![0; decoder.buffer_size()];
    decoder.read_into_buffer(&mut indices).map_err(|_| Error::Corrupt)?;
    let palette = decoder.palette().map_err(|_| Error::Corrupt)?;
    let greys: Vec<Grey> = (0..=255u8)
        .map(|i| match palette.get(usize::from(i) * 3..usize::from(i) * 3 + 3) {
            _ if Some(i) == transparent => 255,
            Some(&[r, g, b]) => luma(r, g, b),
            _ => 0,
        })
        .collect();
    // The first frame may cover only part of the picture, or stray outside it.
    let (cw, ch) = (width as usize, height as usize);
    let mut pixels = vec![255; cw * ch];
    for (y, row) in indices.chunks_exact(w).enumerate().take(ch.saturating_sub(top)) {
        let target = &mut pixels[(top + y) * cw..(top + y + 1) * cw];
        for (p, &i) in target.iter_mut().skip(left).zip(row) {
            *p = greys[usize::from(i)];
        }
    }
    Ok(surface(width, height, pixels))
}

/// Floyd–Steinberg to the 16 greys, along alternate rows in opposite directions so the
/// error doesn't drift one way.
fn dither(s: &mut Surface) {
    let w = s.width as usize;
    if w == 0 {
        return;
    }
    // Error carried to each pixel of this row and the next, in 16ths, with a spare at
    // each end.
    let mut this = vec![0i16; w + 2];
    let mut next = vec![0i16; w + 2];
    for (y, row) in s.pixels.chunks_exact_mut(w).enumerate() {
        let forward = y % 2 == 0;
        for i in 0..w {
            let x = if forward { i } else { w - 1 - i };
            let v = match row[x] {
                v if v <= SNAP => 0,
                v if v >= 255 - SNAP => 255,
                v => v,
            };
            let v = (i16::from(v) + ((this[x + 1] + 8) >> 4)).clamp(0, 255);
            let q = quantize(v as Grey);
            row[x] = q;
            let e = v - i16::from(q);
            let (ahead, behind) = if forward { (x + 2, x) } else { (x, x + 2) };
            this[ahead] += 7 * e;
            next[behind] += 3 * e;
            next[x + 1] += 5 * e;
            next[ahead] += e;
        }
        std::mem::swap(&mut this, &mut next);
        next.fill(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32, color: png::ColorType, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(color);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("header");
        writer.write_image_data(data).expect("data");
        writer.finish().expect("finish");
        out
    }

    /// A left-to-right ramp from black to white.
    fn ramp(width: u32, height: u32) -> Vec<u8> {
        (0..height).flat_map(|_| (0..width).map(move |x| (x * 255 / (width - 1).max(1)) as u8)).collect()
    }

    fn levels_only(s: &Surface) -> bool {
        s.pixels.iter().all(|p| p % 17 == 0)
    }

    #[test]
    fn a_png_comes_back_the_same_size_and_shade() {
        let bytes = png(4, 2, png::ColorType::Grayscale, &[0, 255, 0, 255, 255, 0, 255, 0]);
        assert_eq!(size(&bytes), Some((4, 2)));
        let s = decode(&bytes, None, (100, 100)).expect("decodes");
        assert_eq!((s.width, s.height), (4, 2));
        assert_eq!(s.pixels, [0, 255, 0, 255, 255, 0, 255, 0]);
    }

    #[test]
    fn colour_becomes_its_luma() {
        let bytes = png(3, 1, png::ColorType::Rgb, &[255, 0, 0, 0, 255, 0, 0, 0, 255]);
        let s = decode(&bytes, None, (100, 100)).expect("decodes");
        // Red, green and blue are about 30%, 59% and 11% as bright as white.
        let near = |got: u8, want: u8| (got as i32 - want as i32).abs() <= 17;
        assert!(near(s.pixels[0], 77) && near(s.pixels[1], 150) && near(s.pixels[2], 29), "{:?}", s.pixels);
    }

    #[test]
    fn it_scales_to_a_width_keeping_its_shape_and_never_past_most() {
        let bytes = png(200, 100, png::ColorType::Grayscale, &ramp(200, 100));
        let s = decode(&bytes, Some(50), (1000, 1000)).expect("decodes");
        assert_eq!((s.width, s.height), (50, 25));
        let s = decode(&bytes, Some(800), (1000, 1000)).expect("decodes");
        assert_eq!((s.width, s.height), (800, 400));
        // Too wide for `most`, then too tall.
        let s = decode(&bytes, Some(800), (300, 1000)).expect("decodes");
        assert_eq!((s.width, s.height), (300, 150));
        let s = decode(&bytes, None, (1000, 40)).expect("decodes");
        assert_eq!((s.width, s.height), (80, 40));
    }

    #[test]
    fn shrinking_averages_and_enlarging_blends() {
        // Black and white stripes a pixel wide come out an even grey when halved.
        let stripes: Vec<u8> = (0..64 * 64).map(|i| if i % 2 == 0 { 0 } else { 255 }).collect();
        let s = decode(&png(64, 64, png::ColorType::Grayscale, &stripes), Some(32), (100, 100)).expect("decodes");
        let mean = s.pixels.iter().map(|&p| p as u32).sum::<u32>() / s.pixels.len() as u32;
        assert!((120..=135).contains(&mean), "{mean}");
        // A ramp stays a ramp, without steps bigger than a level or two, when doubled.
        let s = decode(&png(16, 1, png::ColorType::Grayscale, &ramp(16, 1)), Some(32), (100, 100)).expect("decodes");
        assert_eq!((s.width, s.height), (32, 2));
        assert!(s.pixels[..32].windows(2).all(|w| i32::from(w[1]) + 34 >= i32::from(w[0])), "{:?}", s.pixels);
    }

    #[test]
    fn dithered_greys_are_only_the_panels_16_and_keep_the_shade() {
        let bytes = png(256, 64, png::ColorType::Grayscale, &ramp(256, 64));
        let s = decode(&bytes, None, (1000, 1000)).expect("decodes");
        assert!(levels_only(&s));
        // A flat mid grey that isn't a level comes out as a mix of the two around it.
        let flat = png(64, 64, png::ColorType::Grayscale, &[128; 64 * 64]);
        let s = decode(&flat, None, (1000, 1000)).expect("decodes");
        assert!(levels_only(&s));
        assert!(s.pixels.iter().all(|&p| p == 119 || p == 136));
        let mean = s.pixels.iter().map(|&p| p as f64).sum::<f64>() / s.pixels.len() as f64;
        assert!((mean - 128.0).abs() < 1.0, "{mean}");
    }

    #[test]
    fn see_through_is_white_paper() {
        // Black: clear, half and solid.
        let bytes = png(3, 1, png::ColorType::Rgba, &[0, 0, 0, 0, 0, 0, 0, 128, 0, 0, 0, 255]);
        let s = decode(&bytes, None, (100, 100)).expect("decodes");
        assert_eq!(s.pixels[0], 255);
        assert!((119..=136).contains(&s.pixels[1]), "{}", s.pixels[1]);
        assert_eq!(s.pixels[2], 0);
        let bytes = png(1, 1, png::ColorType::GrayscaleAlpha, &[0, 0]);
        assert_eq!(decode(&bytes, None, (100, 100)).expect("decodes").pixels, [255]);
    }

    #[test]
    fn a_gif_and_a_webp_decode_too() {
        let mut gif = Vec::new();
        {
            let mut encoder = gif::Encoder::new(&mut gif, 2, 1, &[0, 0, 0, 255, 255, 255]).expect("encoder");
            encoder.write_frame(&gif::Frame::from_indexed_pixels(2, 1, vec![1, 0], None)).expect("frame");
        }
        assert_eq!(size(&gif), Some((2, 1)));
        assert_eq!(decode(&gif, None, (100, 100)).expect("decodes").pixels, [255, 0]);

        let mut webp = Vec::new();
        image_webp::WebPEncoder::new(&mut webp).encode(&[0, 255, 255, 0], 2, 2, image_webp::ColorType::L8).expect("encodes");
        assert_eq!(size(&webp), Some((2, 2)));
        assert_eq!(decode(&webp, None, (100, 100)).expect("decodes").pixels, [0, 255, 255, 0]);
    }

    #[test]
    fn a_header_claiming_a_huge_picture_is_refused_before_its_pixels() {
        // Only the header: a picture this big would need gigabytes.
        let mut bytes = Vec::new();
        let writer = png::Encoder::new(&mut bytes, 60_000, 60_000).write_header().expect("header");
        drop(writer);
        assert_eq!(size(&bytes), Some((60_000, 60_000)));
        assert_eq!(decode(&bytes, None, (1000, 1000)), Err(Error::TooBig));

        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&[0xff, 0xff, 0xff, 0xff, 0, 0, 0]);
        assert_eq!(size(&gif), Some((65_535, 65_535)));
        assert_eq!(decode(&gif, None, (1000, 1000)), Err(Error::TooBig));
    }

    #[test]
    fn what_isnt_a_picture_or_is_cut_short_says_so() {
        assert_eq!(decode(b"<html>", None, (100, 100)), Err(Error::Unknown));
        assert_eq!(size(b"<html>"), None);
        let bytes = png(16, 16, png::ColorType::Grayscale, &[0; 256]);
        assert_eq!(decode(&bytes[..bytes.len() / 2], None, (100, 100)), Err(Error::Corrupt));
        assert_eq!(decode(&[0xff, 0xd8, 0xff, 0xe0, 0, 16], None, (100, 100)), Err(Error::Corrupt));
    }
}

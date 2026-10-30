//! The E Ink framebuffer: `mxc_epdc_fb` with Lab126's Wario-era ioctls.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;

const FBIOGET_VSCREENINFO: libc::c_ulong = 0x4600;
const FBIOGET_FSCREENINFO: libc::c_ulong = 0x4602;
const FBIOBLANK: libc::c_ulong = 0x4611;
const FB_BLANK_UNBLANK: libc::c_ulong = 0;

// _IOW('F', 0x2E, struct mxcfb_update_data) and
// _IOWR('F', 0x2F, struct mxcfb_update_marker_data); the sizes are encoded
// in the numbers, and are checked below.
const MXCFB_SEND_UPDATE: libc::c_ulong = 0x4048_462E;
const MXCFB_WAIT_FOR_UPDATE_COMPLETE: libc::c_ulong = 0xC008_462F;

// Waveform modes, from Lab126's mxcfb.h for this generation.
/// Fast, black and white only; for typing and highlights.
pub const WAVEFORM_MODE_DU: u32 = 1;
/// 16 grey levels, the high-quality mode.
pub const WAVEFORM_MODE_GC16: u32 = 2;
/// Fastest, black and white only, ghosts heavily.
pub const WAVEFORM_MODE_A2: u32 = 4;
/// 16 grey levels with less flashing, for content on a white background.
pub const WAVEFORM_MODE_GL16: u32 = 5;
/// Only pixels that change are driven.
pub const UPDATE_MODE_PARTIAL: u32 = 0;
/// Every pixel in the region is driven, which flashes but clears ghosting.
pub const UPDATE_MODE_FULL: u32 = 1;
const TEMP_USE_AMBIENT: i32 = 0x1000;

#[repr(C)]
#[derive(Default)]
struct FbBitfield {
    offset: u32,
    length: u32,
    msb_right: u32,
}

#[repr(C)]
#[derive(Default)]
pub struct VarScreenInfo {
    pub xres: u32,
    pub yres: u32,
    pub xres_virtual: u32,
    pub yres_virtual: u32,
    pub xoffset: u32,
    pub yoffset: u32,
    pub bits_per_pixel: u32,
    pub grayscale: u32,
    red: FbBitfield,
    green: FbBitfield,
    blue: FbBitfield,
    transp: FbBitfield,
    nonstd: u32,
    activate: u32,
    height: u32,
    width: u32,
    accel_flags: u32,
    pixclock: u32,
    left_margin: u32,
    right_margin: u32,
    upper_margin: u32,
    lower_margin: u32,
    hsync_len: u32,
    vsync_len: u32,
    sync: u32,
    vmode: u32,
    pub rotate: u32,
    colorspace: u32,
    reserved: [u32; 4],
}

#[repr(C)]
#[derive(Default)]
pub struct FixScreenInfo {
    id: [u8; 16],
    smem_start: libc::c_ulong,
    pub smem_len: u32,
    type_: u32,
    type_aux: u32,
    visual: u32,
    xpanstep: u16,
    ypanstep: u16,
    ywrapstep: u16,
    pub line_length: u32,
    mmio_start: libc::c_ulong,
    mmio_len: u32,
    accel: u32,
    reserved: [u16; 3],
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct Rect {
    pub top: u32,
    pub left: u32,
    pub width: u32,
    pub height: u32,
}

#[repr(C)]
#[derive(Default)]
struct AltBufferData {
    phys_addr: u32,
    width: u32,
    height: u32,
    alt_update_region: Rect,
}

#[repr(C)]
#[derive(Default)]
struct UpdateData {
    update_region: Rect,
    waveform_mode: u32,
    update_mode: u32,
    update_marker: u32,
    hist_bw_waveform_mode: u32,
    hist_gray_waveform_mode: u32,
    temp: i32,
    flags: u32,
    alt_buffer_data: AltBufferData,
}

#[repr(C)]
#[derive(Default)]
struct UpdateMarkerData {
    update_marker: u32,
    collision_test: u32,
}

const _: () = assert!(size_of::<UpdateData>() == 72);
const _: () = assert!(size_of::<UpdateMarkerData>() == 8);

pub struct Framebuffer {
    file: File,
    pub var: VarScreenInfo,
    pub fix: FixScreenInfo,
    mem: *mut u8,
    marker: u32,
}

// The mapping is owned by the Framebuffer and only touched through &mut self.
unsafe impl Send for Framebuffer {}

fn ioctl<T>(file: &File, request: libc::c_ulong, arg: *mut T) -> io::Result<()> {
    if unsafe { libc::ioctl(file.as_raw_fd(), request as _, arg) } < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

impl Framebuffer {
    pub fn open(path: &str) -> io::Result<Framebuffer> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let mut var = VarScreenInfo::default();
        let mut fix = FixScreenInfo::default();
        ioctl(&file, FBIOGET_VSCREENINFO, &mut var)?;
        ioctl(&file, FBIOGET_FSCREENINFO, &mut fix)?;
        if unsafe { libc::ioctl(file.as_raw_fd(), FBIOBLANK as _, FB_BLANK_UNBLANK) } < 0 {
            crate::log!("fb: unblank failed: {}", io::Error::last_os_error());
        }
        let mem = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                fix.smem_len as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if mem == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Framebuffer { file, var, fix, mem: mem.cast(), marker: 0 })
    }

    pub fn width(&self) -> u32 {
        self.var.xres
    }

    pub fn height(&self) -> u32 {
        self.var.yres
    }

    /// The visible page as rows of `line_length` bytes, `height` rows.
    pub fn visible(&mut self) -> &mut [u8] {
        let stride = self.fix.line_length as usize;
        let start = self.var.yoffset as usize * stride;
        let len = (self.var.yres as usize * stride).min(self.fix.smem_len as usize - start);
        unsafe { std::slice::from_raw_parts_mut(self.mem.add(start), len) }
    }

    pub fn stride(&self) -> usize {
        self.fix.line_length as usize
    }

    /// Sends a refresh for `region` and returns its update marker.
    pub fn update(&mut self, region: Rect, waveform_mode: u32, update_mode: u32) -> io::Result<u32> {
        self.marker = self.marker.wrapping_add(1).max(1);
        let mut data = UpdateData {
            update_region: region,
            waveform_mode,
            update_mode,
            update_marker: self.marker,
            temp: TEMP_USE_AMBIENT,
            ..Default::default()
        };
        ioctl(&self.file, MXCFB_SEND_UPDATE, &mut data)?;
        Ok(self.marker)
    }

    pub fn wait(&mut self, marker: u32) -> io::Result<()> {
        let mut data = UpdateMarkerData { update_marker: marker, collision_test: 0 };
        ioctl(&self.file, MXCFB_WAIT_FOR_UPDATE_COMPLETE, &mut data)
    }

    pub fn full_rect(&self) -> Rect {
        Rect { top: 0, left: 0, width: self.width(), height: self.height() }
    }

    /// The visible page as something to draw on.
    pub fn canvas(&mut self) -> Canvas<'_> {
        let (width, height, stride) = (self.width(), self.height(), self.stride());
        Canvas { pixels: self.visible(), width, height, stride }
    }
}

/// An 8-bit greyscale surface: 0 is black, 255 is white.
pub struct Canvas<'a> {
    pub pixels: &'a mut [u8],
    pub width: u32,
    pub height: u32,
    pub stride: usize,
}

impl Canvas<'_> {
    pub fn fill(&mut self, rect: Rect, grey: u8) {
        let right = (rect.left + rect.width).min(self.width) as usize;
        let bottom = (rect.top + rect.height).min(self.height);
        for y in rect.top..bottom {
            let row = y as usize * self.stride;
            self.pixels[row + rect.left as usize..row + right].fill(grey);
        }
    }

    /// Sets one pixel; out-of-bounds pixels are ignored.
    pub fn set(&mut self, x: i32, y: i32, grey: u8) {
        if x >= 0 && y >= 0 && (x as u32) < self.width && (y as u32) < self.height {
            self.pixels[y as usize * self.stride + x as usize] = grey;
        }
    }

    /// A filled circle of radius `r` around (`cx`, `cy`).
    pub fn disc(&mut self, cx: i32, cy: i32, r: i32, grey: u8) {
        for dy in -r..=r {
            for dx in -r..=r {
                if dx * dx + dy * dy <= r * r {
                    self.set(cx + dx, cy + dy, grey);
                }
            }
        }
    }

    /// A line `2r + 1` pixels wide with round ends.
    pub fn line(&mut self, from: (i32, i32), to: (i32, i32), r: i32, grey: u8) {
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let steps = dx.abs().max(dy.abs()).max(1);
        for i in 0..=steps {
            self.disc(from.0 + dx * i / steps, from.1 + dy * i / steps, r, grey);
        }
    }

    /// Blends `grey` over the pixel at (`x`, `y`) with `coverage` (0..=255);
    /// out-of-bounds pixels are ignored.
    pub fn blend(&mut self, x: i32, y: i32, grey: u8, coverage: u8) {
        if x < 0 || y < 0 || x as u32 >= self.width || y as u32 >= self.height || coverage == 0 {
            return;
        }
        let p = &mut self.pixels[y as usize * self.stride + x as usize];
        let (dst, src, a) = (*p as u32, grey as u32, coverage as u32);
        *p = ((src * a + dst * (255 - a) + 127) / 255) as u8;
    }
}

impl Drop for Framebuffer {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.mem.cast(), self.fix.smem_len as usize) };
    }
}

/// Clears the screen to white and draws a black ring in the middle.
pub fn draw_ring(fb: &mut Framebuffer) {
    let (w, h, stride) = (fb.width() as i64, fb.height() as i64, fb.stride());
    let (cx, cy) = (w / 2, h / 2);
    let outer = w.min(h) / 3;
    let inner = outer - 24;
    let pixels = fb.visible();
    for y in 0..h {
        let row = &mut pixels[y as usize * stride..][..w as usize];
        for x in 0..w {
            let d2 = (x - cx).pow(2) + (y - cy).pow(2);
            row[x as usize] = if d2 <= outer * outer && d2 >= inner * inner { 0x00 } else { 0xFF };
        }
    }
}

/// Writes the visible page as a binary PGM, for checking a drawing without
/// looking at the panel.
pub fn dump_pgm(fb: &mut Framebuffer, path: &str) -> io::Result<()> {
    use std::io::Write;
    let (w, h, stride) = (fb.width() as usize, fb.height() as usize, fb.stride());
    let mut out = io::BufWriter::new(File::create(path)?);
    write!(out, "P5\n{w} {h}\n255\n")?;
    let pixels = fb.visible();
    for y in 0..h {
        out.write_all(&pixels[y * stride..][..w])?;
    }
    out.flush()
}

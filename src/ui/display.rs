//! The E Ink framebuffer: NXP's EPDC driver with Lab126's ioctls, which differ from one
//! board's version of the driver to another's ([`Driver`]).

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;

use dwindle_ui::compositor::Waveform;

const FBIOGET_VSCREENINFO: libc::c_ulong = 0x4600;
const FBIOGET_FSCREENINFO: libc::c_ulong = 0x4602;
const FBIOBLANK: libc::c_ulong = 0x4611;
const FB_BLANK_UNBLANK: libc::c_ulong = 0;

// _IOW('F', 0x2E, struct mxcfb_update_data) and
// _IOWR('F', 0x2F, struct mxcfb_update_marker_data); the sizes are encoded
// in the numbers, and are checked below. Rex's update data is longer.
const MXCFB_SEND_UPDATE: libc::c_ulong = 0x4048_462E;
const MXCFB_SEND_UPDATE_REX: libc::c_ulong = 0x4050_462E;
const MXCFB_WAIT_FOR_UPDATE_COMPLETE: libc::c_ulong = 0xC008_462F;
// Lab126's eink framebuffer's, on yoshi: `_IO('F', 0xdd)`, given an `UpdateArea`.
const FBIO_EINK_UPDATE_DISPLAY_AREA: libc::c_ulong = 0x46dd;
/// Lab126's eink framebuffer's events device, on yoshi, whose `fsync` waits until the
/// controller has finished the last update sent: the framebuffer's own doesn't, and the ioctl
/// behind it has a number of Lab126's that isn't in their GPL release.
const EINK_EVENTS: &str = "/dev/eink_events";
/// An update's effects, `fx_type`: only the pixels that change, or every one in the area.
const FX_UPDATE_PARTIAL: i32 = 0;
const FX_UPDATE_FULL: i32 = 1;

/// Only pixels that change are driven.
const UPDATE_MODE_PARTIAL: u32 = 0;
/// Every pixel in the region is driven, which flashes but clears ghosting.
const UPDATE_MODE_FULL: u32 = 1;
const TEMP_USE_AMBIENT: i32 = 0x1000;

/// Lab126's version of the panel driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Driver {
    /// `mxc_epdc_fb`, on the Paperwhite 3.
    Wario,
    /// `mxc_epdc_v2_fb`, on rex: the Kindle basic 10th generation and the Paperwhite 4, with its
    /// own update data and numbers.
    Rex,
    /// Lab126's `eink_fb` over Freescale's EPDC driver, on yoshi, the Kindle 4: updates by area,
    /// full or partial, with no markers, waited for all together, and pixels stored the other
    /// way round, 0 for white.
    Yoshi,
}

impl Driver {
    /// The waveform mode's number, from Lab126's `mxcfb.h` for the driver.
    fn mode(self, waveform: Waveform) -> u32 {
        match (self, waveform) {
            (Driver::Wario, Waveform::Du) => 1,
            (Driver::Wario, Waveform::Gc16) => 2,
            (Driver::Wario, Waveform::A2) => 4,
            (Driver::Wario, Waveform::Gl16) => 5,
            (Driver::Rex, Waveform::Du) => 1,
            (Driver::Rex, Waveform::Gc16) => 2,
            (Driver::Rex, Waveform::Gl16) => 3,
            (Driver::Rex, Waveform::A2) => 6,
            // Yoshi's driver has no waveforms to choose: the update says full or partial.
            (Driver::Yoshi, _) => 0,
        }
    }

    /// Whether the framebuffer stores a pixel as 255 less its grey.
    pub fn inverted(self) -> bool {
        self == Driver::Yoshi
    }
}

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

/// Rex's: dithering fields after `flags`, and the history modes moved to the end.
#[repr(C)]
#[derive(Default)]
struct UpdateDataRex {
    update_region: Rect,
    waveform_mode: u32,
    update_mode: u32,
    update_marker: u32,
    temp: i32,
    flags: u32,
    dither_mode: i32,
    quant_bit: i32,
    alt_buffer_data: AltBufferData,
    hist_bw_waveform_mode: u32,
    hist_gray_waveform_mode: u32,
}

/// `update_area_t`: the area from (x1, y1) up to (x2, y2), not including them, and the
/// effect. A null buffer has it take the framebuffer's pixels.
#[repr(C)]
struct UpdateArea {
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
    which_fx: i32,
    buffer: *mut u8,
}

#[repr(C)]
#[derive(Default)]
struct UpdateMarkerData {
    update_marker: u32,
    collision_test: u32,
}

const _: () = assert!(size_of::<UpdateData>() == 72);
const _: () = assert!(size_of::<UpdateDataRex>() == 80);
const _: () = assert!(size_of::<UpdateMarkerData>() == 8);

/// The waveforms the driver is to choose between if it has to send an update again, for
/// black-and-white updates and for those with greys. An update that changes pixels another is
/// still changing waits for that one, and is then sent with the waveform chosen by the pixels in
/// it, from these two: left unsaid they're DU and GC16, so a cleanup that met the press
/// before it, as most do, went out as GC16 and a stroke as DU. Said, each goes out as it
/// was asked for: a fast one as itself, a full refresh as GC16, anything else as GL16.
fn again(waveform: Waveform, full: bool) -> (Waveform, Waveform) {
    if full {
        return (Waveform::Gc16, Waveform::Gc16);
    }
    let fast = if waveform == Waveform::A2 { Waveform::A2 } else { Waveform::Du };
    (fast, Waveform::Gl16)
}

pub struct Framebuffer {
    file: File,
    driver: Driver,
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
    pub fn open(path: &str, driver: Driver) -> io::Result<Framebuffer> {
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
        Ok(Framebuffer { file, driver, var, fix, mem: mem.cast(), marker: 0 })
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

    /// Sends a refresh for `region` with `waveform`, driving every pixel in it if `full`, and
    /// returns its update marker.
    pub fn update(&mut self, region: Rect, waveform: Waveform, full: bool) -> io::Result<u32> {
        self.marker = self.marker.wrapping_add(1).max(1);
        let (bw, gray) = again(waveform, full);
        let (driver, update_marker) = (self.driver, self.marker);
        let (waveform_mode, update_mode) = (driver.mode(waveform), if full { UPDATE_MODE_FULL } else { UPDATE_MODE_PARTIAL });
        let (hist_bw_waveform_mode, hist_gray_waveform_mode) = (driver.mode(bw), driver.mode(gray));
        match driver {
            Driver::Wario => {
                let mut data = UpdateData {
                    update_region: region,
                    waveform_mode,
                    update_mode,
                    update_marker,
                    hist_bw_waveform_mode,
                    hist_gray_waveform_mode,
                    temp: TEMP_USE_AMBIENT,
                    ..Default::default()
                };
                ioctl(&self.file, MXCFB_SEND_UPDATE, &mut data)?;
            }
            Driver::Rex => {
                let mut data = UpdateDataRex {
                    update_region: region,
                    waveform_mode,
                    update_mode,
                    update_marker,
                    hist_bw_waveform_mode,
                    hist_gray_waveform_mode,
                    temp: TEMP_USE_AMBIENT,
                    ..Default::default()
                };
                ioctl(&self.file, MXCFB_SEND_UPDATE_REX, &mut data)?;
            }
            Driver::Yoshi => {
                let mut area = UpdateArea {
                    x1: region.left as i32,
                    y1: region.top as i32,
                    x2: (region.left + region.width) as i32,
                    y2: (region.top + region.height) as i32,
                    which_fx: if full { FX_UPDATE_FULL } else { FX_UPDATE_PARTIAL },
                    buffer: std::ptr::null_mut(),
                };
                ioctl(&self.file, FBIO_EINK_UPDATE_DISPLAY_AREA, &mut area)?;
            }
        }
        Ok(self.marker)
    }

    pub fn wait(&mut self, marker: u32) -> io::Result<()> {
        // Yoshi's driver can only wait for the last update sent, which is the nearest the driver has
        // to waiting for all of them. Once that's done, waiting again returns at once.
        if self.driver == Driver::Yoshi {
            let events = File::open(EINK_EVENTS)?;
            if unsafe { libc::fsync(events.as_raw_fd()) } < 0 {
                return Err(io::Error::last_os_error());
            }
            return Ok(());
        }
        let mut data = UpdateMarkerData { update_marker: marker, collision_test: 0 };
        ioctl(&self.file, MXCFB_WAIT_FOR_UPDATE_COMPLETE, &mut data)
    }

    /// Whether pixels go into the framebuffer as 255 less their grey.
    pub fn inverted(&self) -> bool {
        self.driver.inverted()
    }

    pub fn full_rect(&self) -> Rect {
        Rect { top: 0, left: 0, width: self.width(), height: self.height() }
    }
}

impl Drop for Framebuffer {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.mem.cast(), self.fix.smem_len as usize) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_update_sent_again_goes_out_as_it_was_asked_for() {
        assert_eq!(again(Waveform::Du, false), (Waveform::Du, Waveform::Gl16));
        assert_eq!(again(Waveform::A2, false), (Waveform::A2, Waveform::Gl16));
        // A cleanup, which was going out as GC16.
        assert_eq!(again(Waveform::Gl16, false), (Waveform::Du, Waveform::Gl16));
        assert_eq!(again(Waveform::Gc16, true), (Waveform::Gc16, Waveform::Gc16));
    }
}

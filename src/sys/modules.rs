//! The kernel modules dwindle loads, each a constant, and where each comes from on the kernel
//! that's running.
//!
//! With the `kernel` feature, our kernel and its modules are built into the binary (`build.rs`,
//! from `kernel/out/<platform>`), along with ours built for Amazon's kernel. On our kernel, the one built
//! in, modules come from the binary and nowhere else. On Amazon's, ours come from the binary and
//! the rest from the root, as stock left them. On any other kernel, a build of ours that isn't
//! this binary's, no module loads, as nothing can tell the kernel a module would have to match,
//! and the error says so.
//!
//! Without the feature, every module comes from `/lib/modules/<release>` on the root, as
//! recovery's do. The kernel built in, and ours built for Amazon's, are for one platform
//! ([`bundle_platform`]): on another, Amazon's kernel gets every module from the root.
//!
//! `insmod PATH` in the shell loads any file by its path, on any kernel.

use std::io;
use std::path::{Path, PathBuf};

use crate::sys;

#[cfg(feature = "kernel")]
pub mod bundle {
    include!(concat!(env!("OUT_DIR"), "/kernel.rs"));
}

/// Amazon's kernel's release on this board, which U-Boot boots.
pub fn amazons() -> &'static str {
    crate::board::get().amazons_kernel
}

/// The platform the kernel built into this binary is for, and ours built for Amazon's kernel.
#[cfg(feature = "kernel")]
pub fn bundle_platform() -> crate::board::Platform {
    crate::board::Platform::from_name(bundle::PLATFORM).unwrap_or(crate::board::Platform::Wario)
}

/// Whether the kernel and modules built in are for the platform this is running on.
#[cfg(feature = "kernel")]
pub fn bundle_is_for_this_board() -> bool {
    bundle_platform() == crate::board::get().platform
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kernel {
    /// Amazon's.
    Amazons,
    /// Ours, as built into this binary.
    #[cfg(feature = "kernel")]
    Bundled,
    /// Any other, by its release and `uname -v`.
    Other { release: String, version: String },
}

impl Kernel {
    pub fn running() -> Kernel {
        Kernel::of(&sys::uname_release(), &sys::uname_version(), amazons())
    }

    /// The kernel with this `release` and `uname -v`, where Amazon's is `amazons`.
    fn of(release: &str, version: &str, amazons: &str) -> Kernel {
        #[cfg(feature = "kernel")]
        if version.split_whitespace().last() == Some(bundle::ID) {
            return Kernel::Bundled;
        }
        if release == amazons {
            return Kernel::Amazons;
        }
        Kernel::Other { release: release.to_owned(), version: version.to_owned() }
    }

    /// Which kernel this is, as `status` and the status page put it after the kernel's name.
    /// `None` when there's nothing to add.
    pub fn describe(&self) -> Option<&'static str> {
        match self {
            Kernel::Amazons => Some("Amazon's"),
            #[cfg(feature = "kernel")]
            Kernel::Bundled => Some("built into dwindle"),
            #[cfg(feature = "kernel")]
            Kernel::Other { .. } => Some("not the one built into dwindle"),
            #[cfg(not(feature = "kernel"))]
            Kernel::Other { .. } => None,
        }
    }
}

/// Which kernel this is, as [`Kernel::describe`] puts it, and why main didn't boot the one built
/// into dwindle, when main didn't.
pub fn which() -> Option<String> {
    let kernel = Kernel::running().describe()?;
    #[cfg(feature = "kernel")]
    if let Some(why) = sys::kexec::why_not_ours() {
        return Some(format!("{kernel}: {why}"));
    }
    Some(kernel.to_owned())
}

/// Where a module comes from on each kernel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(feature = "kernel"), allow(dead_code))]
enum Kind {
    /// Stock's on Amazon's kernel, on the root, and built with our kernel.
    Stock,
    /// Only Amazon's kernel's, on the root: ours has it built in, or no use for it.
    AmazonsOnly,
    /// Ours, built for both kernels.
    Ours,
    /// A module only on our kernel: Amazon's has it built in, so there it's loaded already.
    OursOnly,
}

/// A module dwindle loads. With the `kernel` feature, a build of it for a kernel of ours, or of
/// ours for Amazon's, is the one built into dwindle with its path.
pub struct Module {
    /// As `/proc/modules` and unloading have it.
    pub name: &'static str,
    /// Where it is under `/lib/modules/<release>`.
    pub path: &'static str,
    #[cfg_attr(not(feature = "kernel"), allow(dead_code))]
    kind: Kind,
}

/// One that's stock's on Amazon's kernel, and built with ours.
macro_rules! stock {
    ($name:literal, $path:literal) => {
        Module { name: $name, path: $path, kind: Kind::Stock }
    };
}

/// One that only Amazon's kernel has, on the root: our kernel has it built in, or has no use for
/// it.
macro_rules! ours_only {
    ($name:literal, $path:literal) => {
        Module { name: $name, path: $path, kind: Kind::OursOnly }
    };
}

macro_rules! amazons_only {
    ($name:literal, $path:literal) => {
        Module { name: $name, path: $path, kind: Kind::AmazonsOnly }
    };
}

/// One of ours, built for both kernels.
macro_rules! ours {
    ($name:literal, $path:literal) => {
        Module { name: $name, path: $path, kind: Kind::Ours }
    };
}

// USB: cable detection, the host controller, which the device side needs registered first,
// the device controller, and the gadgets, one at a time.
pub const FSL_OTG_ARC: Module = stock!("fsl_otg_arc", "kernel/drivers/usb/otg/fsl_otg_arc.ko");
pub const EHCI_HCD: Module = stock!("ehci_hcd", "kernel/drivers/usb/host/ehci-hcd.ko");
pub const ARCOTG_UDC: Module = stock!("arcotg_udc", "kernel/drivers/usb/gadget/arcotg_udc.ko");
pub const G_ETHER: Module = stock!("g_ether", "kernel/drivers/usb/gadget/g_ether.ko");
pub const G_FILE_STORAGE: Module = stock!("g_file_storage", "kernel/drivers/usb/gadget/g_file_storage.ko");
pub const G_SERIAL: Module = stock!("g_serial", "kernel/drivers/usb/gadget/g_serial.ko");
/// The HID gadget, patched to take its function's report descriptor as a parameter, for the
/// trackpad: `modules/README.md`.
pub const G_HID: Module = ours!("g_hid", "extra/g_hid.ko");

// Wi-Fi.
pub const CFG80211: Module = stock!("cfg80211", "kernel/compat-wireless/net/wireless/cfg80211.ko");
pub const ATH6KL_SDIO: Module = stock!("ath6kl_sdio", "kernel/compat-wireless/drivers/net/wireless/ath/ath6kl/ath6kl_sdio.ko");

// The panel and touch.
/// Amazon's own module for their gentler waveforms, which their panel driver needs to load. Our
/// panel driver is built without those waveforms, so this module is only loaded on Amazon's
/// kernel.
pub const EINK: Module = amazons_only!("mxc_epdc_eink", "extra/mxc_epdc_eink.ko");
pub const EPDC: Module = stock!("mxc_epdc_fb", "kernel/drivers/video/mxc/mxc_epdc_fb.ko");
pub const CYTTSP4_I2C: Module = stock!("cyttsp4_i2c", "kernel/drivers/input/touchscreen/cyttsp4_i2c.ko");
pub const CYTTSP4_CORE: Module = stock!("cyttsp4_core", "kernel/drivers/input/touchscreen/cyttsp4_core.ko");
pub const CYTTSP4_MT_B: Module = stock!("cyttsp4_mt_b", "kernel/drivers/input/touchscreen/cyttsp4_mt_b.ko");

// The touchscreens on rex. On Amazon's kernel, their initramfs has loaded the panel's driver already, with its waveform; on ours, it's read from the boot image.
pub const CYTTSP5: Module = stock!("cyttsp5", "kernel/drivers/input/touchscreen/cyttsp5.ko");
pub const CYTTSP5_I2C: Module = stock!("cyttsp5_i2c", "kernel/drivers/input/touchscreen/cyttsp5_i2c.ko");
/// The Paperwhite 4's, a Goodix.
pub const GT9XX_TS: Module = stock!("gt9xx_ts", "kernel/drivers/input/touchscreen/gt9xx-ts.ko");
// Its USB gadget, made through configfs: on Amazon's kernel, configfs, the composite framework
// and each function are modules; ours has them built in. The ChipIdea controller is built in.
pub const CONFIGFS: Module = amazons_only!("configfs", "kernel/fs/configfs/configfs.ko");
pub const LIBCOMPOSITE: Module = amazons_only!("libcomposite", "kernel/drivers/usb/gadget/libcomposite.ko");
pub const U_ETHER: Module = amazons_only!("u_ether", "kernel/drivers/usb/gadget/function/u_ether.ko");
pub const USB_F_ECM: Module = amazons_only!("usb_f_ecm", "kernel/drivers/usb/gadget/function/usb_f_ecm.ko");
pub const USB_F_MASS_STORAGE: Module = amazons_only!("usb_f_mass_storage", "kernel/drivers/usb/gadget/function/usb_f_mass_storage.ko");
pub const U_SERIAL: Module = amazons_only!("u_serial", "kernel/drivers/usb/gadget/function/u_serial.ko");
pub const USB_F_ACM: Module = amazons_only!("usb_f_acm", "kernel/drivers/usb/gadget/function/usb_f_acm.ko");
/// Its Wi-Fi, a Broadcom 4343W; cfg80211 is built into both kernels.
pub const BCMDHD: Module = stock!("bcmdhd", "kernel/drivers/net/wireless/bcmdhd/bcmdhd.ko");

// The Kindle 4's, all Amazon's, on their 2.6.31 kernel. The panel's: Lab126's eink framebuffer
// over Freescale's EPDC driver (EPDC above), its waveform read from the flash.
pub const EINK_FB_WAVEFORM: Module = stock!("eink_fb_waveform", "kernel/drivers/video/eink/waveform/eink_fb_waveform.ko");
pub const EINK_FB_HAL: Module = stock!("eink_fb_hal", "kernel/drivers/video/eink/hal/eink_fb_hal.ko");
pub const EINK_FB_HAL_FSLEPDC: Module = stock!("eink_fb_hal_fslepdc", "kernel/drivers/video/eink/hal/eink_fb_hal_fslepdc.ko");
pub const EINK_FB_SHIM: Module = stock!("eink_fb_shim", "kernel/drivers/video/eink/legacy/eink_fb_shim.ko");
// The Kindle 4's buttons: the keypad (Home, Back, Menu, Keyboard and the page buttons) and the arrows with their middle button.
pub const TEQUILA_KEYPAD: Module = stock!("tequila_keypad", "kernel/drivers/input/keyboard/tequila_keypad.ko");
pub const MXC_KEYB: Module = stock!("mxc_keyb", "kernel/drivers/input/keyboard/mxc_keyb.ko");
pub const FIVEWAY: Module = stock!("fiveway", "kernel/drivers/input/fiveway.ko");
/// The Kindle 4's power button, which our kernel builds as a module, with its key on an input
/// device of its own (`modules/yoshi/patches/0009`): Amazon's has it built in.
pub const YOSHI_PBUTTON: Module = ours_only!("yoshi_button", "kernel/drivers/char/yoshi_button.ko");
/// The Kindle 4's Wi-Fi: Atheros's own AR6003 driver, which speaks wireless extensions alone.
pub const AR6003: Module = stock!("ar6003", "kernel/drivers/net/wireless/ar6003/ar6003.ko");

// Ours.
/// Memory for an app and PID 1 to share: `modules/README.md`.
pub const BUFFER: Module = ours!("dwindle_buffer", "extra/dwindle_buffer.ko");
/// kexec, which neither kernel was built with.
pub const KEXEC: Module = ours!("dwindle_kexec", "extra/dwindle_kexec.ko");

enum Source {
    #[cfg_attr(not(feature = "kernel"), allow(dead_code))]
    Built(&'static [u8]),
    Disk(PathBuf),
}

fn disk(release: &str, module: &Module) -> Source {
    Source::Disk(Path::new("/lib/modules").join(release).join(module.path))
}

/// `path`'s build in `list`, one of the lists of modules built into dwindle.
#[cfg(feature = "kernel")]
fn built(list: &'static [(&'static str, &'static [u8])], path: &str) -> Option<&'static [u8]> {
    list.iter().find(|(p, _)| *p == path).map(|(_, image)| *image)
}

/// Where `module` comes from on `kernel`.
fn source(module: &Module, kernel: &Kernel) -> io::Result<Source> {
    #[cfg(feature = "kernel")]
    return match kernel {
        Kernel::Bundled => (module.kind != Kind::AmazonsOnly)
            .then(|| built(bundle::OURS, module.path))
            .flatten()
            .map(Source::Built)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("{} isn't for our kernel", module.name))),
        Kernel::Amazons => Ok((module.kind == Kind::Ours && bundle_is_for_this_board())
            .then(|| built(bundle::AMAZONS, module.path))
            .flatten()
            .map_or_else(|| disk(amazons(), module), Source::Built)),
        Kernel::Other { version, .. } => Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("dwindle's modules only load into the kernel built into dwindle ({}), and this is {version}; insmod PATH loads a module from a file", bundle::ID),
        )),
    };
    #[cfg(not(feature = "kernel"))]
    return Ok(match kernel {
        Kernel::Amazons => disk(amazons(), module),
        Kernel::Other { release, .. } => disk(release, module),
    });
}

/// Loads `module` with `params`, from wherever `module` comes from on this kernel. A module
/// that's loaded already counts as loaded.
pub fn load(module: &Module, params: &str) -> io::Result<()> {
    let kernel = Kernel::running();
    if module.kind == Kind::OursOnly && kernel == Kernel::Amazons {
        return Ok(());
    }
    let result = match source(module, &kernel)? {
        Source::Built(image) => sys::load_module_image(image, params),
        Source::Disk(path) => sys::load_module(&path, params).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display()))),
    };
    result.map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", module.name)))
}

/// Unloads `module`. A module that isn't loaded counts as unloaded.
pub fn unload(module: &Module) -> io::Result<()> {
    sys::unload_module(module.name)
}

/// The node of misc device `name`, which `module` makes, and which is loaded if there's no node
/// yet. The node's made here, as the uevent for it may not have come.
pub fn misc_device(module: &Module, name: &str) -> io::Result<String> {
    let node = format!("/dev/{name}");
    if Path::new(&node).exists() {
        return Ok(node);
    }
    load(module, "")?;
    let number_file = format!("/sys/class/misc/{name}/dev");
    let number = std::fs::read_to_string(&number_file)?;
    let (major, minor) = number
        .trim()
        .split_once(':')
        .and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)))
        .ok_or_else(|| io::Error::other(format!("{number_file}: {number:?}")))?;
    sys::mknod(&node, false, major, minor)?;
    Ok(node)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amazons_kernel_is_known_by_its_release() {
        assert_eq!(Kernel::of("3.0.35-lab126", "#8 PREEMPT Tue Aug 1 13:22:47 PDT 2023", "3.0.35-lab126"), Kernel::Amazons);
        let other = Kernel::of("3.0.35-dwindle", "#1 PREEMPT dwindle 0123456789 00000000", "3.0.35-lab126");
        assert!(matches!(other, Kernel::Other { .. }));
    }

    /// A module stock has, and ours has built for the bundle's platform: a Wi-Fi driver.
    #[cfg(feature = "kernel")]
    fn stocks() -> &'static Module {
        bundle_platform().boards()[0].wifi.as_ref().unwrap().modules[0].0
    }

    #[cfg(feature = "kernel")]
    #[test]
    fn ours_is_known_by_its_build_id_and_gets_only_whats_built_in() {
        let kernel = Kernel::of("4.1.15-dwindle", &format!("#1 SMP PREEMPT dwindle 0123456789-dirty {}", bundle::ID), "4.1.15-lab126");
        assert_eq!(kernel, Kernel::Bundled);
        assert!(matches!(source(stocks(), &kernel), Ok(Source::Built(image)) if image.starts_with(b"\x7fELF")));
        assert!(source(&CONFIGFS, &kernel).is_err(), "only Amazon's kernel has it as a module");
    }

    #[cfg(feature = "kernel")]
    #[test]
    fn every_module_the_bundles_boards_load_is_built_in() {
        if !bundle_platform().amazons_kernel_has_kexec() {
            assert!(built(bundle::AMAZONS, KEXEC.path).is_some(), "no kexec for Amazon's kernel, to boot ours");
        }
        for module in bundle_platform().boards().iter().flat_map(|b| b.modules()) {
            if module.kind != Kind::AmazonsOnly {
                assert!(source(module, &Kernel::Bundled).is_ok(), "{} isn't built in for our kernel", module.path);
            }
            if module.kind == Kind::Ours {
                assert!(built(bundle::AMAZONS, module.path).is_some(), "{} isn't built in for Amazon's kernel", module.path);
            }
        }
    }

    #[cfg(feature = "kernel")]
    #[test]
    fn on_amazons_ours_are_built_in_and_stocks_on_the_root() {
        if bundle_is_for_this_board() && !bundle_platform().amazons_kernel_has_kexec() {
            assert!(matches!(source(&KEXEC, &Kernel::Amazons), Ok(Source::Built(_))));
        }
        assert!(matches!(source(stocks(), &Kernel::Amazons), Ok(Source::Disk(path)) if path.ends_with(stocks().path)));
    }

    #[cfg(feature = "kernel")]
    #[test]
    fn another_build_of_ours_gets_nothing() {
        let kernel = Kernel::of("4.1.15-dwindle", "#1 SMP PREEMPT dwindle 0123456789 00000000", "4.1.15-lab126");
        assert!(source(stocks(), &kernel).is_err());
    }

    #[cfg(not(feature = "kernel"))]
    #[test]
    fn without_the_kernel_everything_is_on_the_root() {
        let kernel = Kernel::of("3.0.35-dwindle", "#1 PREEMPT dwindle 0123456789 00000000", "3.0.35-lab126");
        assert!(matches!(source(&G_ETHER, &kernel), Ok(Source::Disk(path)) if path == Path::new("/lib/modules/3.0.35-dwindle/kernel/drivers/usb/gadget/g_ether.ko")));
    }
}

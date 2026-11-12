//! The kernel modules dwindle loads, each a constant, and where each comes from on the kernel
//! that's running.
//!
//! With the `kernel` feature, our kernel and its modules are built into the binary (`build.rs`,
//! from `kernel/out`), along with ours built for Amazon's kernel. On our kernel, the one built
//! in, modules come from the binary and nowhere else. On Amazon's, ours come from the binary and
//! the rest from the root, as stock left them. On any other kernel, a build of ours that isn't
//! this binary's, no module loads, as nothing can tell the kernel a module would have to match,
//! and the error says so.
//!
//! Without the feature, every module comes from `/lib/modules/<release>` on the root, as
//! recovery's do. The kernel built in, and ours built for Amazon's, are for one board
//! ([`bundle_board`]): on another, Amazon's kernel gets every module from the root.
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

/// The board the kernel built into this binary is for, and ours built for Amazon's kernel.
#[cfg(feature = "kernel")]
pub fn bundle_board() -> &'static crate::board::Board {
    &crate::board::PAPERWHITE_3
}

/// Whether the kernel and modules built in are for the board this is running on.
#[cfg(feature = "kernel")]
pub fn bundle_is_for_this_board() -> bool {
    std::ptr::eq(bundle_board(), crate::board::get())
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

/// A module dwindle loads.
pub struct Module {
    /// As `/proc/modules` and unloading have it.
    pub name: &'static str,
    /// Where it is under `/lib/modules/<release>`.
    pub path: &'static str,
    /// Its build for our kernel. `None` for modules our kernel doesn't have.
    #[cfg(feature = "kernel")]
    ours: Option<&'static [u8]>,
    /// Ours, built for Amazon's kernel. `None` for stock's, on the root.
    #[cfg(feature = "kernel")]
    amazons: Option<&'static [u8]>,
}

/// One that's stock's on Amazon's kernel, and built with ours.
macro_rules! stock {
    ($name:literal, $path:literal, $built:ident) => {
        Module {
            name: $name,
            path: $path,
            #[cfg(feature = "kernel")]
            ours: Some(bundle::ours::$built),
            #[cfg(feature = "kernel")]
            amazons: None,
        }
    };
}

/// One that only Amazon's kernel has, on the root: our kernel has no use for it, or this
/// binary has no kernel for its board.
macro_rules! amazons_only {
    ($name:literal, $path:literal) => {
        Module {
            name: $name,
            path: $path,
            #[cfg(feature = "kernel")]
            ours: None,
            #[cfg(feature = "kernel")]
            amazons: None,
        }
    };
}

/// One of ours, built for both kernels.
macro_rules! ours {
    ($name:literal, $path:literal, $built:ident) => {
        Module {
            name: $name,
            path: $path,
            #[cfg(feature = "kernel")]
            ours: Some(bundle::ours::$built),
            #[cfg(feature = "kernel")]
            amazons: Some(bundle::amazons::$built),
        }
    };
}

// USB: cable detection, the host controller, which the device side needs registered first,
// the device controller, and the gadgets, one at a time.
pub const FSL_OTG_ARC: Module = stock!("fsl_otg_arc", "kernel/drivers/usb/otg/fsl_otg_arc.ko", KERNEL_DRIVERS_USB_OTG_FSL_OTG_ARC_KO);
pub const EHCI_HCD: Module = stock!("ehci_hcd", "kernel/drivers/usb/host/ehci-hcd.ko", KERNEL_DRIVERS_USB_HOST_EHCI_HCD_KO);
pub const ARCOTG_UDC: Module = stock!("arcotg_udc", "kernel/drivers/usb/gadget/arcotg_udc.ko", KERNEL_DRIVERS_USB_GADGET_ARCOTG_UDC_KO);
pub const G_ETHER: Module = stock!("g_ether", "kernel/drivers/usb/gadget/g_ether.ko", KERNEL_DRIVERS_USB_GADGET_G_ETHER_KO);
pub const G_FILE_STORAGE: Module = stock!("g_file_storage", "kernel/drivers/usb/gadget/g_file_storage.ko", KERNEL_DRIVERS_USB_GADGET_G_FILE_STORAGE_KO);
pub const G_SERIAL: Module = stock!("g_serial", "kernel/drivers/usb/gadget/g_serial.ko", KERNEL_DRIVERS_USB_GADGET_G_SERIAL_KO);
/// GadgetFS, patched to answer control requests from a table: `modules/README.md`.
pub const GADGETFS: Module = ours!("gadgetfs", "extra/gadgetfs-replies.ko", EXTRA_GADGETFS_REPLIES_KO);

// Wi-Fi.
pub const CFG80211: Module = stock!("cfg80211", "kernel/compat-wireless/net/wireless/cfg80211.ko", KERNEL_COMPAT_WIRELESS_NET_WIRELESS_CFG80211_KO);
pub const ATH6KL_SDIO: Module = stock!(
    "ath6kl_sdio",
    "kernel/compat-wireless/drivers/net/wireless/ath/ath6kl/ath6kl_sdio.ko",
    KERNEL_COMPAT_WIRELESS_DRIVERS_NET_WIRELESS_ATH_ATH6KL_ATH6KL_SDIO_KO
);

// The panel and touch.
/// Amazon's own module for their gentler waveforms, which their panel driver needs to load. Our
/// panel driver is built without those waveforms, so this module is only loaded on Amazon's
/// kernel.
pub const EINK: Module = amazons_only!("mxc_epdc_eink", "extra/mxc_epdc_eink.ko");
pub const EPDC: Module = stock!("mxc_epdc_fb", "kernel/drivers/video/mxc/mxc_epdc_fb.ko", KERNEL_DRIVERS_VIDEO_MXC_MXC_EPDC_FB_KO);
pub const CYTTSP4_I2C: Module = stock!("cyttsp4_i2c", "kernel/drivers/input/touchscreen/cyttsp4_i2c.ko", KERNEL_DRIVERS_INPUT_TOUCHSCREEN_CYTTSP4_I2C_KO);
pub const CYTTSP4_CORE: Module = stock!("cyttsp4_core", "kernel/drivers/input/touchscreen/cyttsp4_core.ko", KERNEL_DRIVERS_INPUT_TOUCHSCREEN_CYTTSP4_CORE_KO);
pub const CYTTSP4_MT_B: Module = stock!("cyttsp4_mt_b", "kernel/drivers/input/touchscreen/cyttsp4_mt_b.ko", KERNEL_DRIVERS_INPUT_TOUCHSCREEN_CYTTSP4_MT_B_KO);

// The Kindle basic 10th generation's touchscreen, on Amazon's kernel. Their initramfs has
// loaded the panel's driver already, with its waveform.
pub const CYTTSP5: Module = amazons_only!("cyttsp5", "kernel/drivers/input/touchscreen/cyttsp5.ko");
pub const CYTTSP5_I2C: Module = amazons_only!("cyttsp5_i2c", "kernel/drivers/input/touchscreen/cyttsp5_i2c.ko");
// Its USB gadgets: the legacy ones look their functions up through the kernel's module loader,
// which is switched off, so the functions are loaded first. The ChipIdea controller is built in.
pub const CONFIGFS: Module = amazons_only!("configfs", "kernel/fs/configfs/configfs.ko");
pub const LIBCOMPOSITE: Module = amazons_only!("libcomposite", "kernel/drivers/usb/gadget/libcomposite.ko");
pub const U_ETHER: Module = amazons_only!("u_ether", "kernel/drivers/usb/gadget/function/u_ether.ko");
pub const USB_F_ECM: Module = amazons_only!("usb_f_ecm", "kernel/drivers/usb/gadget/function/usb_f_ecm.ko");
pub const USB_F_RNDIS: Module = amazons_only!("usb_f_rndis", "kernel/drivers/usb/gadget/function/usb_f_rndis.ko");
pub const USB_F_MASS_STORAGE: Module = amazons_only!("usb_f_mass_storage", "kernel/drivers/usb/gadget/function/usb_f_mass_storage.ko");
pub const G_ETHER_LEGACY: Module = amazons_only!("g_ether", "kernel/drivers/usb/gadget/legacy/g_ether.ko");
pub const G_MASS_STORAGE: Module = amazons_only!("g_mass_storage", "kernel/drivers/usb/gadget/legacy/g_mass_storage.ko");
/// Its Wi-Fi, a Broadcom 4343W; cfg80211 is built into the kernel.
pub const BCMDHD: Module = amazons_only!("bcmdhd", "kernel/drivers/net/wireless/bcmdhd/bcmdhd.ko");

// Ours.
/// Memory for an app and PID 1 to share: `modules/README.md`.
pub const BUFFER: Module = ours!("dwindle_buffer", "extra/dwindle_buffer.ko", EXTRA_DWINDLE_BUFFER_KO);
/// kexec, which neither kernel was built with.
pub const KEXEC: Module = ours!("dwindle_kexec", "extra/dwindle_kexec.ko", EXTRA_DWINDLE_KEXEC_KO);

enum Source {
    #[cfg_attr(not(feature = "kernel"), allow(dead_code))]
    Built(&'static [u8]),
    Disk(PathBuf),
}

fn disk(release: &str, module: &Module) -> Source {
    Source::Disk(Path::new("/lib/modules").join(release).join(module.path))
}

/// Where `module` comes from on `kernel`.
fn source(module: &Module, kernel: &Kernel) -> io::Result<Source> {
    #[cfg(feature = "kernel")]
    return match kernel {
        Kernel::Bundled => module.ours.map(Source::Built).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("{} isn't for our kernel", module.name))),
        Kernel::Amazons => Ok(module.amazons.filter(|_| bundle_is_for_this_board()).map_or_else(|| disk(amazons(), module), Source::Built)),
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
    let result = match source(module, &Kernel::running())? {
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

    #[cfg(feature = "kernel")]
    #[test]
    fn ours_is_known_by_its_build_id_and_gets_only_whats_built_in() {
        let kernel = Kernel::of("3.0.35-dwindle", &format!("#1 PREEMPT dwindle 0123456789-dirty {}", bundle::ID), "3.0.35-lab126");
        assert_eq!(kernel, Kernel::Bundled);
        assert!(matches!(source(&G_ETHER, &kernel), Ok(Source::Built(image)) if image.starts_with(b"\x7fELF")));
        assert!(source(&EINK, &kernel).is_err());
    }

    #[cfg(feature = "kernel")]
    #[test]
    fn on_amazons_ours_are_built_in_and_stocks_on_the_root() {
        assert!(matches!(source(&KEXEC, &Kernel::Amazons), Ok(Source::Built(_))));
        assert!(matches!(source(&G_ETHER, &Kernel::Amazons), Ok(Source::Disk(path)) if path == Path::new("/lib/modules/3.0.35-lab126/kernel/drivers/usb/gadget/g_ether.ko")));
    }

    #[cfg(feature = "kernel")]
    #[test]
    fn another_build_of_ours_gets_nothing() {
        let kernel = Kernel::of("3.0.35-dwindle", "#1 PREEMPT dwindle 0123456789 00000000", "3.0.35-lab126");
        assert!(source(&G_ETHER, &kernel).is_err());
    }

    #[cfg(not(feature = "kernel"))]
    #[test]
    fn without_the_kernel_everything_is_on_the_root() {
        let kernel = Kernel::of("3.0.35-dwindle", "#1 PREEMPT dwindle 0123456789 00000000", "3.0.35-lab126");
        assert!(matches!(source(&G_ETHER, &kernel), Ok(Source::Disk(path)) if path == Path::new("/lib/modules/3.0.35-dwindle/kernel/drivers/usb/gadget/g_ether.ko")));
    }
}

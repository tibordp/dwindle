//! The device dwindle runs on: the paths, drivers and numbers that differ from one Kindle to
//! another, in one description per board. The rest of dwindle asks [`get`] rather than naming
//! a device itself.
//!
//! The board is recognised at the first [`get`], from the device tree: the Paperwhite 3's
//! kernel has none, so a kernel without a device tree is taken as that.

use std::sync::OnceLock;

use crate::log;
use crate::sys::modules::{self, Module};

/// One kind of Kindle.
pub struct Board {
    /// Its name, for the log and `status`.
    pub name: &'static str,
    pub disk: Disk,
    /// Where Amazon keeps the panel's waveform: see [`crate::sys::waveform`].
    pub waveform: WaveformArea,
    pub panel: Panel,
    pub touch: Touch,
    /// The power button's input device.
    pub power_button: &'static str,
    pub power: Power,
    pub usb: Usb,
    pub wifi: Wifi,
}

/// The eMMC and the partitions dwindle uses.
pub struct Disk {
    /// The whole eMMC.
    pub emmc: &'static str,
    /// The root filesystem, ext3: stock's, with dwindle's binaries in `/sbin`.
    pub root: &'static str,
    /// `/var/local`, ext3.
    pub data: &'static str,
    /// The user store: a disk of its own, with a FAT partition. See [`crate::store`].
    pub store: &'static str,
}

/// A FAT filesystem, read in place and never written.
pub struct WaveformArea {
    pub device: &'static str,
    /// Where the filesystem starts on the device, in bytes.
    pub start: u64,
    /// Where it ends.
    pub end: u64,
}

/// The E Ink panel.
pub struct Panel {
    pub framebuffer: &'static str,
    pub driver: crate::ui::display::Driver,
    /// The panel's and touchscreen's modules, in load order.
    pub modules: &'static [&'static Module],
}

pub struct Touch {
    pub device: &'static str,
    /// The controller's grip suppression switch, which dwindle turns off.
    pub grip_suppression: Option<&'static str>,
}

/// The PMIC's battery, charger, lights and sensors.
pub struct Power {
    /// The battery's power supply class.
    pub battery: &'static str,
    /// The charger's power supply class, for the kind of supply.
    pub charger: &'static str,
    /// A file that's `1` while USB supplies power.
    pub usb_present: &'static str,
    /// The fuel gauge, with its charge and learned capacity in mAh.
    pub gauge: Option<&'static str>,
    /// The hall sensor for a cover's magnet: `1` when covered.
    pub hall: Option<&'static str>,
    pub leds: Leds,
    /// The front light's backlight class.
    pub backlight: &'static str,
}

/// The power light.
pub enum Leds {
    /// The MAX77696's: one LED with a green and an amber channel, which mix, each switched to
    /// manual mode under the chip's I2C `device`.
    Max77696 { device: &'static str },
}

/// The USB device side.
pub struct Usb {
    /// Cable detection, the host controller and the device controller, in load order.
    pub stack: &'static [&'static Module],
    /// The drive's backing file, in sysfs, while the drive gadget is loaded.
    pub drive_backing: &'static str,
    /// The controller's file under GadgetFS, named as its driver calls itself.
    pub gadgetfs_controller: &'static str,
}

pub struct Wifi {
    /// Driver modules in load order, with their parameters.
    pub modules: &'static [(&'static Module, &'static str)],
}

/// The Kindle Paperwhite 3 (7th generation, Wi-Fi), Lab126's "Wario" board, on Amazon's
/// firmware 5.16.2.1.1.
pub static PAPERWHITE_3: Board = Board {
    name: "Kindle Paperwhite 3",
    disk: Disk { emmc: "/dev/mmcblk0", root: "/dev/mmcblk0p1", data: "/dev/mmcblk0p3", store: "/dev/mmcblk0p4" },
    // Before p1, which starts at 32 MiB.
    waveform: WaveformArea { device: "/dev/mmcblk0", start: 0x1c4_1000, end: 0x200_0000 },
    panel: Panel {
        framebuffer: "/dev/fb0",
        driver: crate::ui::display::Driver::Wario,
        // Amazon's eink module is loaded only on their kernel, as ours has no use for it.
        modules: &[&modules::EINK, &modules::EPDC, &modules::CYTTSP4_I2C, &modules::CYTTSP4_CORE, &modules::CYTTSP4_MT_B],
    },
    touch: Touch {
        device: "/dev/input/event1",
        grip_suppression: Some("/sys/devices/platform/imx-i2c.1/i2c-1/1-0024/main_ttsp_core.cyttsp4_i2c_adapter/enable_grip_suppression"),
    },
    power_button: "/dev/input/event0",
    power: Power {
        battery: "/sys/class/power_supply/max77696-battery",
        charger: "/sys/class/power_supply/max77696-charger",
        usb_present: "/sys/class/power_supply/max77696-uic/present",
        gauge: Some("/sys/devices/system/wario_battery/wario_battery0"),
        hall: Some("/sys/devices/system/wario_hall/wario_hall0/hall_detect"),
        leds: Leds::Max77696 { device: "/sys/devices/platform/imx-i2c.0/i2c-0/0-003c" },
        backlight: "/sys/class/backlight/max77696-bl",
    },
    usb: Usb {
        // `fsl_otg_arc` handles cable detection; without `ehci_hcd` registered first the UDC
        // binds but never connects to the bus.
        stack: &[&modules::FSL_OTG_ARC, &modules::EHCI_HCD, &modules::ARCOTG_UDC],
        drive_backing: "/sys/devices/platform/fsl-usb2-udc/gadget/gadget-lun0/file",
        gadgetfs_controller: "/dev/gadget/fsl-usb2-udc",
    },
    wifi: Wifi {
        // As stock loads them; the calibration file is the one for Wi-Fi-only boards.
        modules: &[
            (&modules::CFG80211, ""),
            (&modules::ATH6KL_SDIO, "recovery_enable=1 suspend_mode=1 board_data_file=/opt/ar6k/target/AR6003/hw2.1.1/bin/AR6003_wfo_calfile.bin"),
        ],
    },
};

/// The board this is running on.
pub fn get() -> &'static Board {
    static BOARD: OnceLock<&'static Board> = OnceLock::new();
    BOARD.get_or_init(|| {
        let compatible = std::fs::read("/proc/device-tree/compatible").ok();
        let board = of(compatible.as_deref());
        if let Some(compatible) = compatible.filter(|_| std::ptr::eq(board, &PAPERWHITE_3)) {
            log!("board: unknown, compatible with {}; going on as a {}", names(&compatible).join(", "), board.name);
        }
        board
    })
}

/// The board with this device tree `compatible` list, or without a device tree.
fn of(compatible: Option<&[u8]>) -> &'static Board {
    match compatible {
        None => &PAPERWHITE_3,
        Some(_) => &PAPERWHITE_3,
    }
}

/// `compatible`'s names, which are each ended by a NUL.
fn names(compatible: &[u8]) -> Vec<String> {
    compatible.split(|b| *b == 0).filter(|n| !n.is_empty()).map(|n| String::from_utf8_lossy(n).into_owned()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kernel_without_a_device_tree_is_the_paperwhite_3s() {
        assert!(std::ptr::eq(of(None), &PAPERWHITE_3));
    }

    #[test]
    fn compatible_is_a_list_of_names_each_ended_by_a_nul() {
        assert_eq!(names(b"amzn,imx6sll-rex\0fsl,imx6sll\0"), ["amzn,imx6sll-rex", "fsl,imx6sll"]);
    }
}

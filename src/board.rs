//! The device dwindle runs on: the paths, drivers and numbers that differ from one Kindle to
//! another, in one description per board. The rest of dwindle asks [`get`] rather than naming
//! a device itself.
//!
//! The board is recognised at the first [`get`], from the device tree: the Paperwhite 3's
//! kernel has none, so a kernel without a device tree is taken as that, and so is a device tree
//! of a board not described here.

use std::sync::OnceLock;

use crate::log;
use crate::sys::modules::{self, Module};

/// One kind of Kindle.
pub struct Board {
    /// Its name, for the log and `status`.
    pub name: &'static str,
    /// The release of Amazon's kernel, which U-Boot boots.
    pub amazons_kernel: &'static str,
    /// Options our kernel is booted with besides those of Amazon's command line.
    pub our_kernel_options: &'static [&'static str],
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
    /// The Bluetooth controller, on a board that has one.
    pub bluetooth: Option<Bluetooth>,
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
    /// Amazon's driver, where it can't be built from their source: see [`AmazonsPanel`].
    pub amazons_driver: Option<AmazonsPanel>,
    /// Its width in pixels, upright: things are laid out for 1072 and scaled to this.
    pub width: i32,
    pub driver: crate::ui::display::Driver,
    /// The panel's and touchscreen's modules, in load order.
    pub modules: &'static [&'static Module],
}

/// Amazon's panel driver, loaded into a kernel of ours from the initramfs in the boot image,
/// as Amazon's source can't build it. Their own kernel has it loaded by their initramfs.
pub struct AmazonsPanel {
    /// The partition with the boot image.
    pub boot_image: &'static str,
    /// The module, in the initramfs.
    pub module: &'static str,
    /// Where the driver reads the waveform from, as `waveform_to_use/<name>`: the waveform's
    /// partition is mounted there, read-only.
    pub waveform_at: &'static str,
}

pub struct Touch {
    pub device: &'static str,
    pub protocol: crate::ui::touch::Protocol,
    /// The controller's grip suppression switch, which dwindle turns off.
    pub grip_suppression: Option<&'static str>,
}

/// The PMIC's battery, charger, lights and sensors.
pub struct Power {
    /// The battery's power supply class.
    pub battery: &'static str,
    /// The units its driver reports in.
    pub units: BatteryUnits,
    /// The charger's power supply class, for the kind of supply.
    pub charger: &'static str,
    /// A file that's `1` while USB supplies power.
    pub usb_present: &'static str,
    pub gauge: Gauge,
    /// The hall sensor for a cover's magnet: `1` when covered.
    pub hall: Option<&'static str>,
    pub leds: Leds,
    /// The front light's backlight class.
    pub backlight: &'static str,
    /// A file whose `1` makes the watchdog's reset warm, keeping RAM and the kernel's log in
    /// it: Amazon's kernel makes it cold at every boot. Ours is warm already.
    pub warm_watchdog: Option<&'static str>,
}

/// How a battery driver reports, which differs from the kernel's documented units.
pub enum BatteryUnits {
    /// The MAX77696's: mV, mA, degrees Fahrenheit, and `cycle_count`.
    Max77696,
    /// The kernel's: µV, µA, and degrees Celsius, as the BD71827's are, with its cycles in
    /// `battery_cycle`.
    Bd71827,
}

/// The fuel gauge's reading of the charge, and of the charge when full, as it has learned it.
pub enum Gauge {
    /// Lab126's Wario gauge device: `battery_mAH` and `battery_lmd_mAH`, in mAh.
    Wario(&'static str),
    /// The battery's own `charge_now` and `charge_full`, in µAh.
    Battery,
}

/// The power light.
pub enum Leds {
    /// The MAX77696's: one LED with a green and an amber channel, which mix, each switched to
    /// manual mode under the chip's I2C `device`.
    Max77696 { device: &'static str },
    /// A green and an amber LED class, each lit at `level`.
    Classes { green: &'static str, amber: &'static str, level: u32 },
}

/// The USB device side.
pub struct Usb {
    /// Cable detection, the host controller and the device controller, in load order, where
    /// they're modules.
    pub stack: &'static [&'static Module],
    pub gadgets: Gadgets,
}

/// How the port becomes each mode.
pub enum Gadgets {
    /// A gadget module for each mode, one loaded at a time.
    Modules(GadgetModules),
    /// One gadget made through configfs, with a function for each mode: see `usb::configfs`.
    Configfs(Configfs),
}

pub struct GadgetModules {
    /// The network gadget, CDC ECM.
    pub network: &'static Module,
    /// The drive gadget, and its parameters besides its file: the ids a Mac's eject needs to
    /// reach the driver.
    pub drive: (&'static Module, &'static str),
    /// The serial gadget, with its parameters, where the kernel has one.
    pub serial: Option<(&'static Module, &'static str)>,
    /// The HID gadget, for the trackpad, where the kernel has one.
    pub hid: Option<&'static Module>,
    /// The drive's backing file, in sysfs, while the drive gadget is loaded.
    pub drive_backing: &'static str,
}

/// The modules each part of a configfs gadget needs, in load order, on a kernel that has them
/// as modules. A kernel with them built in loads none.
pub struct Configfs {
    /// configfs and the composite framework.
    pub framework: &'static [&'static Module],
    /// Each function, by the name configfs knows it by.
    pub functions: &'static [(&'static str, &'static [&'static Module])],
}

pub struct Wifi {
    /// Driver modules in load order, with their parameters.
    pub modules: &'static [(&'static Module, &'static str)],
    /// The driver doesn't keep the chip through a suspend, so it's unloaded before one and
    /// loaded again after: see [`crate::net::wifi::Sleep`].
    pub off_asleep: bool,
}

/// A Broadcom Bluetooth controller on a UART, which takes its firmware over the UART before
/// the kernel is given it: see [`crate::bluetooth`].
pub struct Bluetooth {
    /// Powers the controller on and off: `1` or `0`.
    pub power: &'static str,
    pub uart: &'static str,
    /// Lab126's switch for the UART: `1` moves it to its fast clock and lets its interrupts
    /// through. At `0`, the driver drops them unhandled, and a powered controller's first
    /// byte locks the board up until the watchdog resets it.
    pub uart_switch: &'static str,
    /// The UART's clock once switched, in Hz. The driver keeps the rate the clock had when it
    /// started, 4 MHz under Amazon's command line, and sets speeds for that: see
    /// [`crate::bluetooth`].
    pub uart_clock: u32,
    /// Broadcom's firmware, an `.hcd` file.
    pub firmware: &'static str,
    /// The controller's address, as twelve hex digits.
    pub address: &'static str,
}

/// The Kindle Paperwhite 3 (7th generation, Wi-Fi), Lab126's "Wario" board, on Amazon's
/// firmware 5.16.2.1.1.
pub static PAPERWHITE_3: Board = Board {
    name: "Kindle Paperwhite 3",
    amazons_kernel: "3.0.35-lab126",
    our_kernel_options: &[],
    disk: Disk { emmc: "/dev/mmcblk0", root: "/dev/mmcblk0p1", data: "/dev/mmcblk0p3", store: "/dev/mmcblk0p4" },
    // Before p1, which starts at 32 MiB.
    waveform: WaveformArea { device: "/dev/mmcblk0", start: 0x1c4_1000, end: 0x200_0000 },
    panel: Panel {
        framebuffer: "/dev/fb0",
        amazons_driver: None,
        width: 1072,
        driver: crate::ui::display::Driver::Wario,
        // Amazon's eink module is loaded only on their kernel, as ours has no use for it.
        modules: &[&modules::EINK, &modules::EPDC, &modules::CYTTSP4_I2C, &modules::CYTTSP4_CORE, &modules::CYTTSP4_MT_B],
    },
    touch: Touch {
        device: "/dev/input/event1",
        protocol: crate::ui::touch::Protocol::B,
        grip_suppression: Some("/sys/devices/platform/imx-i2c.1/i2c-1/1-0024/main_ttsp_core.cyttsp4_i2c_adapter/enable_grip_suppression"),
    },
    power_button: "/dev/input/event0",
    power: Power {
        battery: "/sys/class/power_supply/max77696-battery",
        units: BatteryUnits::Max77696,
        charger: "/sys/class/power_supply/max77696-charger",
        usb_present: "/sys/class/power_supply/max77696-uic/present",
        gauge: Gauge::Wario("/sys/devices/system/wario_battery/wario_battery0"),
        hall: Some("/sys/devices/system/wario_hall/wario_hall0/hall_detect"),
        leds: Leds::Max77696 { device: "/sys/devices/platform/imx-i2c.0/i2c-0/0-003c" },
        backlight: "/sys/class/backlight/max77696-bl",
        warm_watchdog: None,
    },
    usb: Usb {
        // `fsl_otg_arc` handles cable detection; without `ehci_hcd` registered first the UDC
        // binds but never connects to the bus.
        stack: &[&modules::FSL_OTG_ARC, &modules::EHCI_HCD, &modules::ARCOTG_UDC],
        gadgets: Gadgets::Modules(GadgetModules {
            network: &modules::G_ETHER,
            // As stock loads it.
            drive: (&modules::G_FILE_STORAGE, "removable=1 vendor=0x1949 product=0x0004 release=0x0100"),
            serial: Some((&modules::G_SERIAL, "use_acm=1 iProduct=dwindle")),
            hid: Some(&modules::G_HID),
            drive_backing: "/sys/devices/platform/fsl-usb2-udc/gadget/gadget-lun0/file",
        }),
    },
    wifi: Wifi {
        // As stock loads them; the calibration file is the one for Wi-Fi-only boards.
        modules: &[
            (&modules::CFG80211, ""),
            (&modules::ATH6KL_SDIO, "recovery_enable=1 suspend_mode=1 board_data_file=/opt/ar6k/target/AR6003/hw2.1.1/bin/AR6003_wfo_calfile.bin"),
        ],
        off_asleep: false,
    },
    bluetooth: None,
};

/// The Kindle basic 10th generation (2019), Lab126's "Rex" board, an i.MX6SLL, on Amazon's
/// firmware 5.18.1.1.1.
pub static KINDLE_10: Board = Board {
    name: "Kindle basic 10th generation",
    amazons_kernel: "4.1.15-lab126",
    // Lab126's "Falcon" code, which the bootloader leaves in RAM for Amazon's kernel to reach
    // the eMMC through, never returns when a kernel started by kexec calls it, and the kernel
    // calls it to save its log before every reset. Off, the eMMC goes to the SD/MMC driver:
    // see `sys::fdt`.
    our_kernel_options: &["nofalcon"],
    disk: Disk { emmc: "/dev/mmcblk1", root: "/dev/mmcblk1p8", data: "/dev/mmcblk1p9", store: "/dev/mmcblk1p10" },
    // A partition of its own, "wfm", of 4 MiB.
    waveform: WaveformArea { device: "/dev/mmcblk1p2", start: 0, end: 0x40_0000 },
    panel: Panel {
        framebuffer: "/dev/fb0",
        amazons_driver: Some(AmazonsPanel {
            boot_image: "/dev/mmcblk1p1",
            module: "lib/modules/4.1.15-lab126/kernel/drivers/video/fbdev/mxc/mxc_epdc_v2_fb.ko",
            waveform_at: "/mnt/wfm",
        }),
        width: 600,
        driver: crate::ui::display::Driver::Rex,
        // The panel's driver is loaded already, by Amazon's initramfs.
        modules: &[&modules::CYTTSP5, &modules::CYTTSP5_I2C],
    },
    touch: Touch {
        // After the two power keys, which are built in.
        device: "/dev/input/event2",
        // Amazon's kernel has the driver report in protocol A.
        protocol: crate::ui::touch::Protocol::A,
        grip_suppression: Some("/sys/bus/i2c/devices/1-0024/enable_grip_suppression"),
    },
    // The PMIC's, which the button is wired to; the SoC's own, event0, never fires.
    power_button: "/dev/input/event1",
    power: Power {
        battery: "/sys/class/power_supply/bd71827_bat",
        units: BatteryUnits::Bd71827,
        charger: "/sys/class/power_supply/bd71827_ac",
        // VBUS. `present` is 1 only once the port's been detected as a computer's.
        usb_present: "/sys/class/power_supply/imx_usb_charger/online",
        gauge: Gauge::Battery,
        hall: Some("/sys/bus/platform/devices/rex_hall/hall_detect"),
        leds: Leds::Classes { green: "/sys/class/leds/green", amber: "/sys/class/leds/amber", level: 30 },
        backlight: "/sys/class/backlight/bl",
        warm_watchdog: Some("/sys/class/power_supply/bd71827_bat/watchdog_use_warm_reset"),
    },
    usb: Usb {
        // The ChipIdea controller is built into both kernels, and so is its cable detection.
        // Amazon's has configfs and the functions as modules, ours has them built in.
        stack: &[],
        gadgets: Gadgets::Configfs(Configfs {
            framework: &[&modules::CONFIGFS, &modules::LIBCOMPOSITE],
            functions: &[
                ("ecm", &[&modules::U_ETHER, &modules::USB_F_ECM]),
                ("mass_storage", &[&modules::USB_F_MASS_STORAGE]),
                ("acm", &[&modules::U_SERIAL, &modules::USB_F_ACM]),
                // Only our kernel has it, built in.
                ("hid", &[]),
            ],
        }),
    },
    wifi: Wifi {
        // As stock loads it, with the NVRAM for Wi-Fi-only boards. The driver reads both files
        // itself.
        modules: &[(
            &modules::BCMDHD,
            "iface_name=wlan0 firmware_path=/opt/brcm_4343w/wifi/firmware/fw_bcmdhd_sr.bin nvram_path=/opt/brcm_4343w/wifi/nvram/nvram_wfo.txt",
        )],
        // It resets the chip on every wake, as Lab126 changed it, and its last events as it
        // stops wake the system again at once.
        off_asleep: true,
    },
    // A BCM4343W, as is its Wi-Fi, powered through Lab126's driver. Stock gave the controller
    // to Broadcom's own stack rather than the kernel's.
    bluetooth: Some(Bluetooth {
        power: "/proc/bluetooth/btenable",
        uart: "/dev/ttymxc2",
        uart_switch: "/proc/bluetooth/sleep/uart_clk",
        uart_clock: 80_000_000,
        firmware: "/opt/brcm_4343w/bluetooth/firmware/BCM4343A1_001.002.009.0152.0516.hcd",
        address: "/proc/device-tree/idme/bt_mac_addr/value",
    }),
};

/// The board this is running on.
impl Board {
    /// Every module dwindle loads on this board, on either kernel.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn modules(&self) -> Vec<&'static Module> {
        let mut all: Vec<&'static Module> = self.panel.modules.to_vec();
        all.extend(self.usb.stack);
        match &self.usb.gadgets {
            Gadgets::Modules(gadgets) => {
                all.extend([gadgets.network, gadgets.drive.0]);
                all.extend(gadgets.serial.map(|(module, _)| module));
                all.extend(gadgets.hid);
            }
            Gadgets::Configfs(configfs) => {
                all.extend(configfs.framework);
                all.extend(configfs.functions.iter().flat_map(|(_, modules)| modules.iter().copied()));
            }
        }
        all.extend(self.wifi.modules.iter().map(|(module, _)| *module));
        all
    }
}

pub fn get() -> &'static Board {
    static BOARD: OnceLock<&'static Board> = OnceLock::new();
    BOARD.get_or_init(|| {
        let compatible = std::fs::read("/proc/device-tree/compatible").ok();
        let board = of(compatible.as_deref());
        if let Some(compatible) = compatible.filter(|c| std::ptr::eq(board, &PAPERWHITE_3) && !c.is_empty()) {
            log!("board: unknown, compatible with {}; going on as a {}", names(&compatible).join(", "), board.name);
        }
        board
    })
}

/// The board with this device tree `compatible` list, or without a device tree.
fn of(compatible: Option<&[u8]>) -> &'static Board {
    match compatible {
        Some(c) if names(c).iter().any(|n| n == "amzn,imx6sll-rex") => &KINDLE_10,
        _ => &PAPERWHITE_3,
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
    fn rex_is_the_kindle_basic_10th_generation() {
        assert!(std::ptr::eq(of(Some(b"amzn,imx6sll-rex\0fsl,imx6sll\0")), &KINDLE_10));
        assert!(std::ptr::eq(of(Some(b"fsl,imx6sll-evk\0fsl,imx6sll\0")), &PAPERWHITE_3));
    }

    #[test]
    fn compatible_is_a_list_of_names_each_ended_by_a_nul() {
        assert_eq!(names(b"amzn,imx6sll-rex\0fsl,imx6sll\0"), ["amzn,imx6sll-rex", "fsl,imx6sll"]);
    }
}

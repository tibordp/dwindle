//! Rex: Lab126's i.MX6SLL platform, on Amazon's 4.1.15 kernel. Its device tree says
//! `amzn,imx6sll-rex` whichever Kindle it's in; Amazon's source has trees for the basic 10th
//! generation (Jaeger) and the Paperwhite 4 (Moonshine). dwindle knows the basic 10th
//! generation.

use super::*;
use crate::sys::modules;

/// The Kindle basic 10th generation (2019), Lab126's "Jaeger", on Amazon's firmware 5.18.1.1.1.
pub static JAEGER: Board = Board {
    name: "Kindle basic 10th generation",
    platform: Platform::Rex,
    sku: "jaeger",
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

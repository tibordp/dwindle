//! Wario: Lab126's i.MX6SL platform, on Amazon's 3.0.35 kernel, which has no device tree.
//! dwindle knows one Kindle on it, the Paperwhite 3.

use super::*;
use crate::sys::modules;

/// The Kindle Paperwhite 3 (7th generation, Wi-Fi), Lab126's "Muscat", on Amazon's firmware
/// 5.16.2.1.1.
pub static MUSCAT: Board = Board {
    name: "Kindle Paperwhite 3",
    platform: Platform::Wario,
    sku: "muscat",
    amazons_kernel: "3.0.35-lab126",
    our_kernel_options: &[],
    disk: Disk { emmc: "/dev/mmcblk0", root: "/dev/mmcblk0p1", data: "/dev/mmcblk0p3", store: "/dev/mmcblk0p4" },
    // Before p1, which starts at 32 MiB.
    waveform: Some(WaveformArea { device: "/dev/mmcblk0", start: 0x1c4_1000, end: 0x200_0000 }),
    panel: Panel {
        framebuffer: "/dev/fb0",
        amazons_driver: None,
        pixel_clock: None,
        controller_powered: None,
        width: 1072,
        driver: crate::ui::display::Driver::Wario,
        // Amazon's eink module is loaded only on their kernel, as ours has no use for it.
        modules: &[(&modules::EINK, ""), (&modules::EPDC, ""), (&modules::CYTTSP4_I2C, ""), (&modules::CYTTSP4_CORE, ""), (&modules::CYTTSP4_MT_B, "")],
    },
    touch: Some(Touch {
        device: "/dev/input/event1",
        protocol: crate::ui::touch::Protocol::B,
        grip_suppression: Some("/sys/devices/platform/imx-i2c.1/i2c-1/1-0024/main_ttsp_core.cyttsp4_i2c_adapter/enable_grip_suppression"),
    }),
    buttons: &[],
    power_button: PowerButton::Input("/dev/input/event0"),
    amazons_power_button: None,
    power: Power {
        battery: "/sys/class/power_supply/max77696-battery",
        units: BatteryUnits::Max77696,
        charger: Some("/sys/class/power_supply/max77696-charger"),
        wakealarm: "/sys/class/rtc/rtc0/wakealarm",
        usb_present: "/sys/class/power_supply/max77696-uic/present",
        usb_present_with_cable: false,
        gauge: Gauge::Wario("/sys/devices/system/wario_battery/wario_battery0"),
        hall: Some("/sys/devices/system/wario_hall/wario_hall0/hall_detect"),
        leds: Leds::Max77696 { device: "/sys/devices/platform/imx-i2c.0/i2c-0/0-003c" },
        backlight: Some("/sys/class/backlight/max77696-bl"),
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
    wifi: Some(Wifi {
        // As stock loads them; the calibration file is the one for Wi-Fi-only boards.
        modules: &[
            (&modules::CFG80211, ""),
            (&modules::ATH6KL_SDIO, "recovery_enable=1 suspend_mode=1 board_data_file=/opt/ar6k/target/AR6003/hw2.1.1/bin/AR6003_wfo_calfile.bin"),
        ],
        off_asleep: false,
    }),
    bluetooth: None,
};

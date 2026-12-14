//! Yoshi: Lab126's i.MX50 platform, on Amazon's 2.6.31 kernel, which has no device tree:
//! `/proc/cpuinfo` names the board. dwindle knows one Kindle on it, the Kindle 4, which has no
//! touchscreen: arrows with a middle button, page buttons on each side, and Home, Back, Menu and Keyboard.

use super::*;
use crate::sys::modules;
use crate::ui::buttons::{Button, Buttons};

/// The Kindle 4 (2011), Lab126's "Tequila", on Amazon's firmware 4.1.4.
pub static TEQUILA: Board = Board {
    name: "Kindle 4",
    platform: Platform::Yoshi,
    sku: "tequila",
    amazons_kernel: "2.6.31-rt11-lab126",
    our_kernel_options: &[],
    disk: Disk { emmc: "/dev/mmcblk0", root: "/dev/mmcblk0p1", data: "/dev/mmcblk0p3", store: "/dev/mmcblk0p4" },
    // As on the Paperwhite 3: `waveform_to_use.gz` in a FAT32 filesystem with no partition, which
    // Amazon's initramfs mounts. Our kernel's eink layer asks for the waveform as firmware.
    waveform: Some(WaveformArea { device: "/dev/mmcblk0", start: 0x1c4_1000, end: 0x200_0000 }),
    panel: Panel {
        framebuffer: "/dev/fb0",
        amazons_driver: None,
        pixel_clock: None,
        // Lab126's EPDC driver has no shutdown hook, and the initramfs's splash is still being
        // drawn when main jumps at boot.
        controller_powered: Some("/sys/devices/platform/mxc_epdc_fb/mxc_epdc_powerup"),
        width: 600,
        driver: crate::ui::display::Driver::Yoshi,
        // As stock loads them: the waveform's and the eink layer's modules, Freescale's driver
        // under them without a framebuffer of its own, the HAL that joins the two, and the shim
        // that is `/dev/fb0`. Then the buttons, the power button last, so that the keypad and the
        // arrows keep the input devices they have on Amazon's kernel, where it's built in.
        modules: &[
            (&modules::EINK_FB_WAVEFORM, ""),
            (&modules::EINK_FB_HAL, ""),
            (&modules::EPDC, "dont_register_fb=1"),
            (&modules::EINK_FB_HAL_FSLEPDC, "bootstrap=0"),
            (&modules::EINK_FB_SHIM, ""),
            (&modules::TEQUILA_KEYPAD, ""),
            (&modules::MXC_KEYB, ""),
            (&modules::FIVEWAY, ""),
            (&modules::YOSHI_PBUTTON, ""),
        ],
    },
    touch: None,
    buttons: &[
        Buttons {
            device: "/dev/input/event0",
            keys: &[
                (102, Button::Home),
                (158, Button::Back),
                (139, Button::Menu),
                (29, Button::Keyboard),
                // A pair down each side: the left's forward and back, then the right's.
                (104, Button::PageForward),
                (193, Button::PageBack),
                (191, Button::PageForward),
                (109, Button::PageBack),
            ],
        },
        Buttons {
            device: "/dev/input/event1",
            keys: &[(103, Button::Up), (108, Button::Down), (105, Button::Left), (106, Button::Right), (194, Button::Select)],
        },
    ],
    // On our kernel, a key (modules/yoshi/patches/0009). On Amazon's, a device that says online
    // for each press, but no input device.
    power_button: PowerButton::Input("/dev/input/event2"),
    amazons_power_button: Some(PowerButton::Uevent("yoshibutton")),
    power: Power {
        // Lab126's own battery device rather than a power supply class, reading a TI gauge.
        battery: "/sys/devices/system/yoshi_battery/yoshi_battery0",
        units: BatteryUnits::Yoshi,
        // USB is the only supply, and the USB controller's driver doesn't say what kind.
        charger: None,
        // The PMIC's RTC: the SoC's, `rtc0`, has no alarm.
        wakealarm: "/sys/class/rtc/rtc1/wakealarm",
        // The USB controller's: 1 while a cable supplies power, and gone without one.
        usb_present: "/sys/devices/platform/fsl-usb2-udc/connected",
        usb_present_with_cable: true,
        gauge: Gauge::Yoshi("/sys/devices/system/yoshi_battery/yoshi_battery0"),
        hall: None,
        // The USB controller's driver lights amber through a GPIO and green through the PMIC's
        // keypad light; the PMIC's red, green and blue LED classes are other channels.
        leds: Leds::Charger,
        backlight: None,
        warm_watchdog: None,
    },
    usb: Usb {
        // The device controller is all there is of the stack as modules.
        stack: &[&modules::ARCOTG_UDC],
        gadgets: Gadgets::Modules(GadgetModules {
            network: &modules::G_ETHER,
            // As stock loads it.
            drive: (&modules::G_FILE_STORAGE, "removable=y"),
            serial: Some((&modules::G_SERIAL, "use_acm=1 iProduct=dwindle")),
            hid: None,
            drive_backing: "/sys/devices/platform/fsl-usb2-udc/gadget/gadget-lun0/file",
        }),
    },
    // An AR6003, whose driver here speaks only the wireless extensions, which dwindle doesn't.
    wifi: Some(Wifi {
        // As stock loads the driver. The firmware is asked for by its paths under /opt/ar6k.
        modules: &[(&modules::AR6003, "bmienable=1 wlaninitmode=3 enable_diversity=1")],
        // The driver cuts the chip's power for each suspend, and the firmware loses its keys.
        off_asleep: true,
    }),
    bluetooth: None,
};

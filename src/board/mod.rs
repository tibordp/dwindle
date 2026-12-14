//! The device dwindle runs on: the paths, drivers and numbers that differ from one Kindle to
//! another, in one description per board. The rest of dwindle asks [`get`] rather than naming
//! a device itself.
//!
//! Boards are kept by Lab126's platform, the SoC and the kernel Amazon builds for it, and then by
//! the Kindle on it, its SKU: [`wario`], [`rex`] and [`yoshi`]. Our kernel is built for a
//! platform, so one main build serves every Kindle on it.
//!
//! The board is recognised at the first [`get`], from the device tree, or without one, from the
//! board `/proc/cpuinfo` names: wario's and yoshi's kernels have none. A kernel without a device
//! tree is taken as the Paperwhite 3 unless its board is yoshi's, and so is a device tree of a
//! platform not described here. Every rex Kindle's device tree is compatible with
//! `amzn,imx6sll-rex`, and the Paperwhite 4's has a node for its frontlight, a TI LM3695, which
//! the basic 10th generation's doesn't.

pub mod rex;
pub mod wario;
pub mod yoshi;

use std::path::Path;
use std::sync::OnceLock;

use crate::log;
use crate::sys::modules::Module;

/// Lab126's platforms: a SoC, and the kernel Amazon builds for every Kindle on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    Wario,
    Rex,
    Yoshi,
}

impl Platform {
    /// Its name, as the build's `PLATFORM` and `DWINDLE_PLATFORM` say it.
    pub fn name(self) -> &'static str {
        match self {
            Platform::Wario => "wario",
            Platform::Rex => "rex",
            Platform::Yoshi => "yoshi",
        }
    }

    pub fn from_name(name: &str) -> Option<Platform> {
        [Platform::Wario, Platform::Rex, Platform::Yoshi].into_iter().find(|p| p.name() == name)
    }

    /// Whether Amazon's kernel for it was built with kexec, so that booting ours needs no module
    /// of ours: the Kindle 4's 2.6.31 was, the later ones weren't.
    pub fn amazons_kernel_has_kexec(self) -> bool {
        self == Platform::Yoshi
    }

    /// The Kindles on it that dwindle knows.
    pub fn boards(self) -> &'static [&'static Board] {
        static WARIO: [&Board; 1] = [&wario::MUSCAT];
        static REX: [&Board; 2] = [&rex::JAEGER, &rex::MOONSHINE];
        static YOSHI: [&Board; 1] = [&yoshi::TEQUILA];
        match self {
            Platform::Wario => &WARIO,
            Platform::Rex => &REX,
            Platform::Yoshi => &YOSHI,
        }
    }
}

/// One kind of Kindle.
pub struct Board {
    /// Its name, for the log and `status`.
    pub name: &'static str,
    pub platform: Platform,
    /// Lab126's name for it.
    pub sku: &'static str,
    /// The release of Amazon's kernel, which U-Boot boots.
    pub amazons_kernel: &'static str,
    /// Options our kernel is booted with besides those of Amazon's command line.
    pub our_kernel_options: &'static [&'static str],
    pub disk: Disk,
    /// Where Amazon keeps the panel's waveform, for a panel driver that's given it: see
    /// [`crate::sys::waveform`]. `None` where the driver reads it from the flash itself.
    pub waveform: Option<WaveformArea>,
    pub panel: Panel,
    /// The touchscreen, on a board that has one.
    pub touch: Option<Touch>,
    /// Buttons that drive the interface, on a board without a touchscreen.
    pub buttons: &'static [crate::ui::buttons::Buttons],
    /// How the power button's presses arrive: see [`Board::power_button`].
    power_button: PowerButton,
    /// How they arrive on Amazon's kernel, where that's otherwise than on ours.
    amazons_power_button: Option<PowerButton>,
    pub power: Power,
    pub usb: Usb,
    /// Wi-Fi, on a board whose driver dwindle can use.
    pub wifi: Option<Wifi>,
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
    /// Where the panel's pixel clock comes from on our kernel, where the board's own kernel has
    /// it otherwise than Amazon's source does.
    pub pixel_clock: Option<PixelClock>,
    /// A file that reads other than `0` while the panel's controller is powered up, on a board
    /// whose kernel leaves the controller running through a kexec, as Lab126's EPDC driver for
    /// the Kindle 4 does, having no shutdown hook: our kernel doesn't come up from a jump made
    /// while an update is being drawn. A jump waits for it to read `0`.
    pub controller_powered: Option<&'static str>,
    /// The modules for the panel, the touchscreen or the buttons, in load order, with their
    /// parameters.
    pub modules: &'static [(&'static Module, &'static str)],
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

/// The clock the panel's pixel clock is divided from, as Amazon's kernel for a board sets it in
/// code, and ours is told in the device tree it's booted with (see `sys::fdt`): the mux the
/// pixel clock's divider is under, the clock it's to take, and that clock's rate, each clock by
/// the clock controller's number for it.
pub struct PixelClock {
    pub mux: u32,
    pub source: u32,
    pub rate: u32,
}

/// How the power button's presses arrive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerButton {
    /// As a key on this input device, held or not.
    Input(&'static str),
    /// As a kernel event from the device of this name: `online` for a press let go within
    /// about 2.5 s, or `offline` once the button has been held that long, while it's still
    /// down (Lab126's `drivers/char/yoshi_button.c`).
    Uevent(&'static str),
}

pub struct Touch {
    pub device: &'static str,
    pub protocol: crate::ui::touch::Protocol,
    /// The controller's grip suppression switch, which dwindle turns off.
    pub grip_suppression: Option<&'static str>,
}

/// The PMIC's battery, charger, lights and sensors.
pub struct Power {
    /// The battery's power supply class, or on the Kindle 4, Lab126's battery device.
    pub battery: &'static str,
    /// The units the battery's driver reports in.
    pub units: BatteryUnits,
    /// The charger's power supply class, for the kind of supply, on a board that has one.
    pub charger: Option<&'static str>,
    /// The RTC alarm that wakes the system from suspend: an RTC's `wakealarm`.
    pub wakealarm: &'static str,
    /// A file that's `1` while USB supplies power.
    pub usb_present: &'static str,
    /// Whether `usb_present` is there only while a cable is, added and taken away with an
    /// add and a remove uevent for the device holding the file, as the Kindle 4's USB
    /// controller does.
    pub usb_present_with_cable: bool,
    pub gauge: Gauge,
    /// The hall sensor for a cover's magnet: `1` when covered.
    pub hall: Option<&'static str>,
    pub leds: Leds,
    /// The frontlight's backlight class, on a board with a frontlight.
    pub backlight: Option<&'static str>,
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
    /// Lab126's `yoshi_battery` device, not a power supply class: `battery_voltage` in mV,
    /// `battery_current` in mA, `battery_temperature` in degrees Fahrenheit,
    /// `battery_capacity` with a percent sign, the cycles in hex in `battery_cyct`, and no
    /// status.
    Yoshi,
}

/// The fuel gauge's reading of the charge, and of the charge when full, as it has learned it.
pub enum Gauge {
    /// Lab126's Wario gauge device: `battery_mAH` and `battery_lmd_mAH`, in mAh.
    Wario(&'static str),
    /// Lab126's Yoshi battery device: `battery_mAH` and `battery_lmd`, in mAh.
    Yoshi(&'static str),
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
    /// Lit by the kernel's charger driver itself, with nothing for us to set, as on the
    /// Kindle 4: amber while charging, green once nearly full.
    Charger,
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

/// The board this is running on.
impl Board {
    /// How the power button's presses arrive, on the kernel that's running.
    pub fn power_button(&self) -> PowerButton {
        static ON_AMAZONS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        match self.amazons_power_button {
            Some(button) if *ON_AMAZONS.get_or_init(|| crate::sys::modules::Kernel::running() == crate::sys::modules::Kernel::Amazons) => button,
            _ => self.power_button,
        }
    }

    /// Every module dwindle loads on this board, on either kernel.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn modules(&self) -> Vec<&'static Module> {
        let mut all: Vec<&'static Module> = self.panel.modules.iter().map(|(module, _)| *module).collect();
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
        all.extend(self.wifi.iter().flat_map(|wifi| wifi.modules.iter().map(|(module, _)| *module)));
        all
    }
}

pub fn get() -> &'static Board {
    static BOARD: OnceLock<&'static Board> = OnceLock::new();
    BOARD.get_or_init(|| {
        let compatible = std::fs::read("/proc/device-tree/compatible").ok();
        let cpuinfo = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
        let board = of(compatible.as_deref(), |name| has_compatible(Path::new("/proc/device-tree"), name), hardware(&cpuinfo));
        if let Some(compatible) = compatible.filter(|c| board.platform == Platform::Wario && !c.is_empty()) {
            log!("board: unknown, compatible with {}; going on as a {}", names(&compatible).join(", "), board.name);
        }
        board
    })
}

/// The board with this device tree `compatible` list, or without a device tree. `has` says
/// whether a node in the device tree is compatible with a name, and `hardware` is the board
/// `/proc/cpuinfo` names.
fn of(compatible: Option<&[u8]>, has: impl Fn(&str) -> bool, hardware: &str) -> &'static Board {
    match compatible {
        Some(c) if names(c).iter().any(|n| n == "amzn,imx6sll-rex") => match has("ti,lm3695") {
            true => &rex::MOONSHINE,
            false => &rex::JAEGER,
        },
        None if hardware.contains("YOSHI") => &yoshi::TEQUILA,
        _ => &wario::MUSCAT,
    }
}

/// The board `/proc/cpuinfo` names, on its `Hardware` line.
fn hardware(cpuinfo: &str) -> &str {
    cpuinfo.lines().find_map(|l| l.strip_prefix("Hardware")?.trim_start().strip_prefix(':')).unwrap_or("").trim()
}

/// Whether a node under `dir`, a device tree as `/proc/device-tree` has it, is compatible with
/// `name`.
fn has_compatible(dir: &Path, name: &str) -> bool {
    if std::fs::read(dir.join("compatible")).is_ok_and(|c| names(&c).iter().any(|n| n == name)) {
        return true;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return false };
    entries.flatten().any(|e| e.file_type().is_ok_and(|t| t.is_dir()) && has_compatible(&e.path(), name))
}

/// `compatible`'s names, which are each ended by a NUL.
fn names(compatible: &[u8]) -> Vec<String> {
    compatible.split(|b| *b == 0).filter(|n| !n.is_empty()).map(|n| String::from_utf8_lossy(n).into_owned()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kernel_without_a_device_tree_is_the_paperwhite_3s_unless_its_board_is_yoshis() {
        assert!(std::ptr::eq(of(None, |_| false, ""), &wario::MUSCAT));
        assert!(std::ptr::eq(of(None, |_| false, "Amazon.com MX50 YOSHI Board"), &yoshi::TEQUILA));
    }

    #[test]
    fn the_board_is_on_cpuinfos_hardware_line() {
        let cpuinfo = "Processor\t: ARMv7 Processor rev 5 (v7l)\nHardware\t: Amazon.com MX50 YOSHI Board\nRevision\t: 50011\n";
        assert_eq!(hardware(cpuinfo), "Amazon.com MX50 YOSHI Board");
        assert_eq!(hardware("nothing of the sort"), "");
    }

    #[test]
    fn rex_is_the_paperwhite_4_with_its_front_light_and_the_kindle_basic_10th_generation_without() {
        let rex = b"amzn,imx6sll-rex\0fsl,imx6sll\0";
        assert!(std::ptr::eq(of(Some(rex), |_| false, ""), &rex::JAEGER));
        assert!(std::ptr::eq(of(Some(rex), |n| n == "ti,lm3695", ""), &rex::MOONSHINE));
        assert!(std::ptr::eq(of(Some(b"fsl,imx6sll-evk\0fsl,imx6sll\0"), |_| true, ""), &wario::MUSCAT));
    }

    #[test]
    fn a_compatible_node_is_found_anywhere_in_the_device_tree() {
        let root = std::env::temp_dir().join(format!("dwindle-board-{}", std::process::id()));
        let light = root.join("soc/aips-bus@02100000/i2c@021a0000/lm3695@63");
        std::fs::create_dir_all(&light).unwrap();
        std::fs::write(root.join("compatible"), b"amzn,imx6sll-rex\0fsl,imx6sll\0").unwrap();
        std::fs::write(light.join("compatible"), b"ti,lm3695\0").unwrap();
        assert!(has_compatible(&root, "ti,lm3695"));
        assert!(has_compatible(&root, "fsl,imx6sll"));
        assert!(!has_compatible(&root, "tps61160-backlight"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn every_board_is_on_its_platform_and_is_found_by_its_name() {
        for platform in [Platform::Wario, Platform::Rex, Platform::Yoshi] {
            assert_eq!(Platform::from_name(platform.name()), Some(platform));
            for board in platform.boards() {
                assert_eq!(board.platform, platform, "{}", board.sku);
            }
        }
    }

    #[test]
    fn compatible_is_a_list_of_names_each_ended_by_a_nul() {
        assert_eq!(names(b"amzn,imx6sll-rex\0fsl,imx6sll\0"), ["amzn,imx6sll-rex", "fsl,imx6sll"]);
    }
}

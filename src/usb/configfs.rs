//! The port as one gadget made through configfs, on a board whose kernels have it: the Kindle
//! basic 10th generation's, Amazon's with configfs, the composite framework and each function
//! as modules, ours with them built in. A mode is the gadget's ids and one function, linked
//! into its one configuration while the controller has let go of the gadget. To the computer,
//! a change still looks like the cable being pulled and plugged back in, but nothing is
//! loaded or unloaded for it: the gadget and the network's and serial port's functions stay
//! made from one mode to the next.

use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::path::Path;

use super::Mode;
use crate::board::Configfs;
use crate::log;
use crate::sys::{self, modules::{self, Module}};

const ROOT: &str = "/sys/kernel/config";
const GADGET: &str = "/sys/kernel/config/usb_gadget/dwindle";
const CONFIG: &str = "/sys/kernel/config/usb_gadget/dwindle/configs/c.1";
const DRIVE: &str = "/sys/kernel/config/usb_gadget/dwindle/functions/mass_storage.0";

/// The drive's backing file, empty once the computer has ejected the drive, and missing while
/// the port isn't a drive.
pub const DRIVE_BACKING: &str = "/sys/kernel/config/usb_gadget/dwindle/functions/mass_storage.0/lun.0/file";

/// The function `mode` is made of, as configfs names it and its instance, and the gadget's
/// vendor and product ids and device class with it.
fn function(mode: Mode) -> Option<(&'static str, &'static str, u16, u16, u8)> {
    const PER_INTERFACE: u8 = 0;
    const COMMUNICATIONS: u8 = 2;
    match mode {
        // As g_ether has them.
        Mode::Network => Some(("ecm", "usb0", 0x0525, 0xa4a2, COMMUNICATIONS)),
        // Amazon's, which a Mac's eject needs to reach the driver.
        Mode::Drive => Some(("mass_storage", "0", 0x1949, 0x0004, PER_INTERFACE)),
        // As g_serial has them for ACM, which gives the console /dev/ttyGS0.
        Mode::Serial => Some(("acm", "GS0", 0x0525, 0xa4a7, COMMUNICATIONS)),
        // The trackpad's, which gives it /dev/hidg0.
        #[cfg(feature = "apps")]
        Mode::Hid => Some(("hid", "usb0", super::mouse::VENDOR, super::mouse::PRODUCT, PER_INTERFACE)),
        #[cfg(not(feature = "apps"))]
        Mode::Hid => None,
        Mode::Charge => None,
    }
}

/// What the computer is told the device is called in `mode`.
fn product_name(mode: Mode) -> &'static str {
    match mode {
        #[cfg(feature = "apps")]
        Mode::Hid => super::mouse::NAME,
        _ => "dwindle",
    }
}

/// Whether the board's kernels can make `mode`. Charging needs nothing.
pub fn has(board: &Configfs, mode: Mode) -> bool {
    match function(mode) {
        Some((name, ..)) => board.functions.iter().any(|(n, _)| *n == name),
        None => mode == Mode::Charge,
    }
}

fn write(path: &str, value: &str) -> io::Result<()> {
    fs::write(path, value).map_err(|e| io::Error::new(e.kind(), format!("{path}: {e}")))
}

/// `make`, and if it fails as it does where part of it is a module that isn't loaded, `needs`
/// loaded and `make` again.
fn with(needs: &[&Module], make: impl Fn() -> io::Result<()>) -> io::Result<()> {
    match make() {
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENODEV | libc::ENOENT)) && !needs.is_empty() => {
            for module in needs {
                modules::load(module, "")?;
                log!("module {}: loaded", module.name);
            }
            make()
        }
        result => result,
    }
}

/// configfs mounted, and the gadget made, with its strings and its one configuration.
fn gadget(board: &Configfs) -> io::Result<()> {
    if Path::new(CONFIG).exists() {
        return Ok(());
    }
    let mounted = fs::read_to_string("/proc/mounts")?.lines().any(|l| l.split_whitespace().nth(2) == Some("configfs"));
    if !mounted {
        with(board.framework, || sys::mount("configfs", ROOT, "configfs", 0, None))?;
    }
    if !Path::new(GADGET).exists() {
        with(board.framework, || fs::create_dir(GADGET))?;
    }
    // The kernel leaves the USB version 0, and a Mac then never wakes a serial port it's put
    // to sleep, which hangs opening it.
    write(&format!("{GADGET}/bcdUSB"), "0x0200")?;
    fs::create_dir_all(format!("{GADGET}/strings/0x409"))?;
    write(&format!("{GADGET}/strings/0x409/manufacturer"), "dwindle")?;
    fs::create_dir_all(format!("{CONFIG}/strings/0x409"))?;
    write(&format!("{CONFIG}/strings/0x409/configuration"), "dwindle")?;
    Ok(())
}

/// The function `name.instance`, made if it isn't yet, with what it needs set while it's new.
fn made(board: &Configfs, name: &str, instance: &str) -> io::Result<String> {
    let dir = format!("{GADGET}/functions/{name}.{instance}");
    if Path::new(&dir).exists() {
        return Ok(dir);
    }
    let needs = board.functions.iter().find(|(n, _)| *n == name).map_or(&[][..], |(_, needs)| *needs);
    with(needs, || fs::create_dir(&dir)).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => io::Error::new(e.kind(), format!("this kernel has no {name} gadget function")),
        _ => e,
    })?;
    match name {
        "ecm" => {
            write(&format!("{dir}/dev_addr"), crate::net::DEV_MAC)?;
            write(&format!("{dir}/host_addr"), crate::net::HOST_MAC)?;
        }
        "mass_storage" => write(&format!("{dir}/lun.0/removable"), "1")?,
        #[cfg(feature = "apps")]
        "hid" => {
            use super::mouse;
            write(&format!("{dir}/subclass"), &mouse::SUBCLASS.to_string())?;
            write(&format!("{dir}/protocol"), &mouse::PROTOCOL.to_string())?;
            write(&format!("{dir}/report_length"), &mouse::REPORT_SIZE.to_string())?;
            fs::write(format!("{dir}/report_desc"), mouse::REPORT).map_err(|e| io::Error::new(e.kind(), format!("{dir}/report_desc: {e}")))?;
        }
        _ => {}
    }
    Ok(dir)
}

/// The controller the gadget binds to: the only one there is.
fn controller() -> io::Result<String> {
    let entry = fs::read_dir("/sys/class/udc")?.next().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no USB device controller"))??;
    Ok(entry.file_name().to_string_lossy().into_owned())
}

/// The gadget off the bus, with no function linked into its configuration.
fn let_go() -> io::Result<()> {
    let udc = format!("{GADGET}/UDC");
    if fs::read_to_string(&udc).is_ok_and(|bound| !bound.trim().is_empty()) {
        write(&udc, "\n")?;
    }
    for entry in fs::read_dir(CONFIG)? {
        let entry = entry?;
        if entry.file_type()?.is_symlink() {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// Makes the port `mode`, with the drive's backing file `drive` if it's a drive: empty for a
/// drive with nothing in it, which is how an ejected one looks. Charging leaves the gadget off
/// the bus.
pub fn bind(board: &Configfs, mode: Mode, drive: &str) -> io::Result<()> {
    gadget(board)?;
    let_go()?;
    let Some((name, instance, vendor, product, class)) = function(mode) else {
        return Ok(());
    };
    let dir = made(board, name, instance)?;
    write(&format!("{GADGET}/idVendor"), &format!("0x{vendor:04x}"))?;
    write(&format!("{GADGET}/idProduct"), &format!("0x{product:04x}"))?;
    write(&format!("{GADGET}/bDeviceClass"), &format!("0x{class:02x}"))?;
    write(&format!("{GADGET}/strings/0x409/product"), product_name(mode))?;
    if mode == Mode::Drive {
        write(DRIVE_BACKING, drive)?;
    }
    symlink(&dir, format!("{CONFIG}/{name}.{instance}"))?;
    write(&format!("{GADGET}/UDC"), &controller()?)
}

/// After a wake, the gadget bound again once more if the controller sees the cable but no
/// computer has taken it up within 2 s: bound as the board wakes, the controller isn't
/// ready to tell the computer, and nothing happens until it's bound anew. A charger never
/// takes it up either, and gets the one rebind.
pub fn bound_after_wake() -> io::Result<()> {
    let udc = format!("{GADGET}/UDC");
    let Ok(controller) = fs::read_to_string(&udc).map(|c| c.trim().to_owned()) else {
        return Ok(());
    };
    if controller.is_empty() {
        return Ok(());
    }
    let state = format!("/sys/class/udc/{controller}/state");
    for _ in 0..20 {
        if fs::read_to_string(&state).map_or(true, |s| s.trim() != "powered") {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    log!("usb: nothing took the port up after the wake; binding it again");
    write(&udc, "\n")?;
    write(&udc, &controller)
}

/// Takes the port off the bus. A drive's function goes too, which is what lets go of its
/// backing file for certain, whatever the computer said about removing it.
pub fn unbind(mode: Mode) -> io::Result<()> {
    if !Path::new(CONFIG).exists() {
        return Ok(());
    }
    let_go()?;
    if mode == Mode::Drive && Path::new(DRIVE).exists() {
        fs::remove_dir(DRIVE).map_err(|e| io::Error::new(e.kind(), format!("{DRIVE}: {e}")))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_mode_but_hid_is_one_function_or_none() {
        let board = Configfs { framework: &[], functions: &[("ecm", &[]), ("mass_storage", &[])] };
        assert!(has(&board, Mode::Network));
        assert!(has(&board, Mode::Drive));
        assert!(!has(&board, Mode::Serial), "no acm on this board");
        assert!(has(&board, Mode::Charge));
        assert!(!has(&board, Mode::Hid), "no hid on this board");
        assert_eq!(function(Mode::Drive).map(|(_, _, vendor, product, _)| (vendor, product)), Some((0x1949, 0x0004)));
    }
}

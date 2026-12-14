//! Kernel uevents over netlink: device nodes for hotplugged devices, and
//! firmware requests. On a 3.0 kernel `request_firmware` always goes through
//! userspace, so if nobody answers, drivers stall for 60 s and then fail.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::mpsc;

use crate::changes::{self, Change};
use sha2::{Digest, Sha256};

use crate::{log, power, sys::devices, sys::waveform};

/// Firmware that isn't dwindle's to pass on, so stays where the device has it, by the SHA-256
/// of the files dwindle's been tried with: Wi-Fi's, as Amazon's firmware has them. A file that
/// doesn't match is served all the same, as refusing the file would only leave the driver with
/// nothing, and the mismatch is logged.
const KNOWN: &[(&str, &str)] = &[
    ("/opt/ar6k/target/AR6003/hw2.1.1/bin/fw-4.bin", "cfe94b00a301284bc65d2efd5aee5e9b200d33d883aa0d1b9cb5a67225a3fbae"),
    ("/opt/ar6k/target/AR6003/hw2.1.1/bin/AR6003_wfo_calfile.bin", "6a90902b06c11135cfaefbfd46cc028f2a1e5b4cb4890a1029e2f572e014abfa"),
];

/// A warning about `image`, served from `path`, if it isn't the one dwindle's been tried with.
fn unexpected(path: &Path, image: &[u8]) -> Option<String> {
    let (_, want) = KNOWN.iter().find(|(known, _)| Path::new(known) == path)?;
    let got: String = Sha256::digest(image).iter().map(|b| format!("{b:02x}")).collect();
    (got != *want).then(|| format!("{}: sha256 {got}, not the {want} dwindle's been tried with; serving the file anyway", path.display()))
}

struct Socket(libc::c_int);

impl Socket {
    fn open() -> io::Result<Socket> {
        let fd = unsafe {
            libc::socket(libc::AF_NETLINK, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, libc::NETLINK_KOBJECT_UEVENT)
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let socket = Socket(fd);
        let rcvbuf: libc::c_int = 1 << 20;
        unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_RCVBUFFORCE,
                (&rcvbuf as *const libc::c_int).cast(),
                size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        addr.nl_groups = 1;
        let ret = unsafe {
            libc::bind(
                fd,
                (&addr as *const libc::sockaddr_nl).cast(),
                size_of::<libc::sockaddr_nl>() as libc::socklen_t,
            )
        };
        if ret != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(socket)
    }

    fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        let n = unsafe { libc::recv(self.0, buf.as_mut_ptr().cast(), buf.len(), 0) };
        if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        unsafe { libc::close(self.0) };
    }
}

/// Starts the listener thread and returns once the socket is bound, so that
/// no event raised after this call can be missed.
pub fn spawn() -> io::Result<()> {
    let (ready_tx, ready_rx) = mpsc::channel();
    std::thread::Builder::new().name("uevent".into()).spawn(move || {
        let socket = match Socket::open() {
            Ok(s) => {
                let _ = ready_tx.send(Ok(()));
                s
            }
            Err(e) => {
                let _ = ready_tx.send(Err(e));
                return;
            }
        };
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match socket.recv(&mut buf) {
                Ok(n) => handle(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => log!("uevent recv: {e}"),
            }
        }
    })?;
    ready_rx.recv().map_err(|_| io::Error::other("uevent thread died"))?
}

fn handle(msg: &[u8]) {
    let mut fields = msg.split(|&b| b == 0).filter(|f| !f.is_empty());
    let _header = fields.next(); // "action@devpath"
    let env: HashMap<&str, &str> = fields
        .filter_map(|f| std::str::from_utf8(f).ok()?.split_once('='))
        .collect();
    let action = env.get("ACTION").copied().unwrap_or("");
    let subsystem = env.get("SUBSYSTEM").copied().unwrap_or("");
    let devpath = env.get("DEVPATH").copied().unwrap_or("");

    if let (Some(devname), Some(major), Some(minor)) = (env.get("DEVNAME"), env.get("MAJOR"), env.get("MINOR")) {
        let block = subsystem == "block";
        match (action, major.parse(), minor.parse()) {
            ("add", Ok(major), Ok(minor)) => {
                devices::create(devname, block, major, minor);
            }
            ("remove", _, _) => devices::remove(devname),
            _ => {}
        }
    }

    // The Paperwhite 4's USB detector, the MAX14656, says online and offline on its I2C device,
    // and the Kindle 4's USB controller adds and removes its device.
    if subsystem == "power_supply" || (subsystem == "i2c" && matches!(action, "online" | "offline")) || usb_present_in(action, devpath) {
        power::supply_changed();
        changes::notify(Change::Supply);
    }

    // The kernel says so once, and only off the charger, after waiting out a dip.
    if env.get("BATTERY") == Some(&"critical") {
        power::battery_critical();
    }

    // On a board whose power button is a device that says online for a press, and offline
    // for one held: the power menu, as a held button opens it on the other boards.
    if let crate::board::PowerButton::Uevent(name) = crate::board::get().power_button()
        && devpath.rsplit('/').next() == Some(name)
    {
        match action {
            "online" => power::button(),
            "offline" => crate::ui::power_menu(),
            _ => {}
        }
    }

    if let Some(lid) = env.get("HALLSENSOR") {
        log!("lid {lid}");
        changes::notify(Change::Lid);
    }

    if subsystem == "firmware" && action == "add" {
        let name = env.get("FIRMWARE").copied().unwrap_or("");
        serve_firmware(devpath, name);
    }
}

/// The firmware to answer a request with, and where it's from. The panel's controller asks for
/// the waveform, whatever name it gives, and gets the panel's own; anything else is looked for
/// under `/lib/firmware`.
/// Whether this uevent adds or removes the device whose file says USB power is there, on a
/// board where that file comes and goes with the cable.
fn usb_present_in(action: &str, devpath: &str) -> bool {
    let power = &crate::board::get().power;
    power.usb_present_with_cable
        && matches!(action, "add" | "remove")
        && std::path::Path::new(power.usb_present).parent() == Some(std::path::Path::new(&format!("/sys{devpath}")))
}

fn resolve_firmware(devpath: &str, name: &str) -> io::Result<(String, Vec<u8>)> {
    // A board whose driver reads the waveform itself has none to give, and the file's asked for.
    if devpath.contains("epdc") && crate::board::get().waveform.is_some() {
        let (file, image) = waveform::read()?;
        return Ok((format!("the panel's waveform {file}"), image));
    }
    let path = Path::new("/lib/firmware").join(name);
    let image = fs::read(&path)?;
    if let Some(warning) = unexpected(&path, &image) {
        log!("firmware {warning}");
    }
    Ok((path.display().to_string(), image))
}

fn serve_firmware(devpath: &str, name: &str) {
    let dir = format!("/sys{devpath}");
    let loading = format!("{dir}/loading");
    let (src, image) = match resolve_firmware(devpath, name) {
        Ok(found) => found,
        Err(e) => {
            log!("firmware {name:?} for {devpath}: {e}, refusing");
            let _ = fs::write(&loading, "-1");
            return;
        }
    };
    let result = (|| -> io::Result<usize> {
        fs::write(&loading, "1")?;
        OpenOptions::new().write(true).open(format!("{dir}/data"))?.write_all(&image)?;
        fs::write(&loading, "0")?;
        Ok(image.len())
    })();
    match result {
        Ok(len) => log!("firmware {name:?} for {devpath}: served {src} ({len} bytes)"),
        Err(e) => {
            log!("firmware {name:?} for {devpath}: failed serving {src}: {e}");
            let _ = fs::write(&loading, "-1");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn firmware_other_than_what_was_tried_is_said_so() {
        let path = Path::new("/opt/ar6k/target/AR6003/hw2.1.1/bin/fw-4.bin");
        assert!(unexpected(path, b"not Amazon's").unwrap().contains("serving the file anyway"));
        assert_eq!(unexpected(Path::new("/lib/firmware/other.bin"), b"anything"), None);
    }
}

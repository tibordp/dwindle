//! Kernel uevents over netlink: device nodes for hotplugged devices, and
//! firmware requests. On a 3.0 kernel `request_firmware` always goes through
//! userspace, so if nobody answers, drivers stall for 60 s and then fail.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::mpsc;

use crate::changes::{self, Change};
use crate::{log, power, sys::devices};

/// Waveform for the display controller, served for any firmware request
/// from the EPDC. The first path that exists wins.
const WAVEFORM_PATHS: &[&str] = &["/lib/firmware/dwindle/epdc.wrf.gz"];
#[cfg(feature = "persistence")]
const WAVEFORM_DIR: &str = "/var/local/eink/waveforms";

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

    if subsystem == "power_supply" {
        power::supply_changed();
        changes::notify(Change::Supply);
    }

    // The kernel says so once, and only off the charger, after waiting out a dip.
    if env.get("BATTERY") == Some(&"critical") {
        power::battery_critical();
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

fn resolve_firmware(devpath: &str, name: &str) -> Option<PathBuf> {
    if devpath.contains("epdc") {
        let fixed = WAVEFORM_PATHS.iter().map(PathBuf::from).find(|p| p.exists());
        #[cfg(not(feature = "persistence"))]
        return fixed;
        #[cfg(feature = "persistence")]
        return fixed.or_else(|| {
            let mut found: Vec<PathBuf> = fs::read_dir(WAVEFORM_DIR)
                .ok()?
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.to_string_lossy().ends_with(".wrf.gz"))
                .collect();
            found.sort();
            found.into_iter().next()
        });
    }
    let path = PathBuf::from("/lib/firmware").join(name);
    path.exists().then_some(path)
}

fn serve_firmware(devpath: &str, name: &str) {
    let dir = format!("/sys{devpath}");
    let loading = format!("{dir}/loading");
    let Some(src) = resolve_firmware(devpath, name) else {
        log!("firmware {name:?} for {devpath}: not found, refusing");
        let _ = fs::write(&loading, "-1");
        return;
    };
    let result = (|| -> io::Result<usize> {
        let image = fs::read(&src)?;
        fs::write(&loading, "1")?;
        OpenOptions::new().write(true).open(format!("{dir}/data"))?.write_all(&image)?;
        fs::write(&loading, "0")?;
        Ok(image.len())
    })();
    match result {
        Ok(len) => log!("firmware {name:?} for {devpath}: served {} ({len} bytes)", src.display()),
        Err(e) => {
            log!("firmware {name:?} for {devpath}: failed serving {}: {e}", src.display());
            let _ = fs::write(&loading, "-1");
        }
    }
}

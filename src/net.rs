//! USB networking: the `g_ether` gadget (CDC ECM, which macOS and Linux
//! drive natively) with fixed MACs, so the host keeps its settings for the
//! interface across boots.

use std::io;
use std::net::Ipv4Addr;
use std::path::Path;
use std::time::Duration;

use crate::{log, sys};

pub const USB_IF: &str = "usb0";
pub const KINDLE_IP: Ipv4Addr = Ipv4Addr::new(192, 168, 15, 244);
pub const HOST_IP: Ipv4Addr = Ipv4Addr::new(192, 168, 15, 201);
pub const NETMASK: Ipv4Addr = Ipv4Addr::new(255, 255, 255, 0);

/// Locally administered addresses ("dwn"), device side and host side.
const DEV_MAC: &str = "02:64:77:6e:00:01";
const HOST_MAC: &str = "02:64:77:6e:00:02";

/// Gadget modules in load order, as stock loads them. `fsl_otg_arc` handles
/// cable detection; without `ehci_hcd` registered first the UDC binds but
/// never connects to the bus.
const GADGET_MODULES: &[&str] = &[
    "kernel/drivers/usb/otg/fsl_otg_arc.ko",
    "kernel/drivers/usb/host/ehci-hcd.ko",
    "kernel/drivers/usb/gadget/arcotg_udc.ko",
    "kernel/drivers/usb/gadget/g_ether.ko",
];

const SIOCGIFFLAGS: libc::c_ulong = 0x8913;
const SIOCSIFFLAGS: libc::c_ulong = 0x8914;
const SIOCSIFADDR: libc::c_ulong = 0x8916;
const SIOCSIFNETMASK: libc::c_ulong = 0x891c;

#[repr(C)]
struct IfReq {
    name: [u8; 16],
    data: [u8; 16],
}

impl IfReq {
    fn new(name: &str) -> IfReq {
        let mut req = IfReq { name: [0; 16], data: [0; 16] };
        req.name[..name.len()].copy_from_slice(name.as_bytes());
        req
    }

    fn with_addr(name: &str, addr: Ipv4Addr) -> IfReq {
        let mut req = IfReq::new(name);
        req.data[..2].copy_from_slice(&(libc::AF_INET as u16).to_ne_bytes());
        req.data[4..8].copy_from_slice(&addr.octets());
        req
    }
}

fn ioctl(fd: libc::c_int, request: libc::c_ulong, req: &mut IfReq) -> io::Result<()> {
    if unsafe { libc::ioctl(fd, request as _, req as *mut IfReq) } < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Assigns an address and brings the interface up, like `ifconfig`.
pub fn configure(name: &str, addr: Ipv4Addr, mask: Ipv4Addr) -> io::Result<()> {
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let result = (|| {
        ioctl(fd, SIOCSIFADDR, &mut IfReq::with_addr(name, addr))?;
        ioctl(fd, SIOCSIFNETMASK, &mut IfReq::with_addr(name, mask))?;
        let mut req = IfReq::new(name);
        ioctl(fd, SIOCGIFFLAGS, &mut req)?;
        let flags = i16::from_ne_bytes([req.data[0], req.data[1]]) | (libc::IFF_UP | libc::IFF_RUNNING) as i16;
        req.data[..2].copy_from_slice(&flags.to_ne_bytes());
        ioctl(fd, SIOCSIFFLAGS, &mut req)
    })();
    unsafe { libc::close(fd) };
    result
}

/// Loads the gadget modules and configures `usb0` and `lo`.
pub fn bring_up(modules: &Path) {
    for name in GADGET_MODULES {
        let params = if name.ends_with("g_ether.ko") {
            format!("dev_addr={DEV_MAC} host_addr={HOST_MAC} iProduct=dwindle")
        } else {
            String::new()
        };
        match sys::load_module(&modules.join(name), &params) {
            Ok(()) => log!("module {name}: loaded"),
            Err(e) => log!("module {name}: {e}"),
        }
    }
    if let Err(e) = configure("lo", Ipv4Addr::LOCALHOST, Ipv4Addr::new(255, 0, 0, 0)) {
        log!("net: lo: {e}");
    }
    configure_usb();
}

/// Configures `usb0` once it exists.
pub fn configure_usb() {
    let dev = format!("/sys/class/net/{USB_IF}");
    for _ in 0..50 {
        if Path::new(&dev).exists() {
            match configure(USB_IF, KINDLE_IP, NETMASK) {
                Ok(()) => log!("net: {USB_IF} up at {KINDLE_IP}"),
                Err(e) => log!("net: {USB_IF}: {e}"),
            }
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    log!("net: {USB_IF} did not appear");
}

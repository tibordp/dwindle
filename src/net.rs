//! USB networking: the `g_ether` gadget (CDC ECM, which macOS and Linux
//! drive natively) with fixed MACs, so the host keeps its settings for the
//! interface across boots.

use std::io;
use std::net::Ipv4Addr;
use std::path::Path;
use std::time::Duration;

use tokio::sync::Notify;

use crate::{log, sys};

pub const USB_IF: &str = "usb0";
pub const KINDLE_IP: Ipv4Addr = Ipv4Addr::new(192, 168, 15, 244);
pub const HOST_IP: Ipv4Addr = Ipv4Addr::new(192, 168, 15, 201);
pub const NETMASK: Ipv4Addr = Ipv4Addr::new(255, 255, 255, 0);

/// Locally administered addresses ("dwn"), device side and host side.
const DEV_MAC: &str = "02:64:77:6e:00:01";
const HOST_MAC: &str = "02:64:77:6e:00:02";

/// Gadget modules (file, name) in load order, as stock loads them.
/// `fsl_otg_arc` handles cable detection; without `ehci_hcd` registered
/// first the UDC binds but never connects to the bus.
const GADGET_MODULES: &[(&str, &str)] = &[
    ("kernel/drivers/usb/otg/fsl_otg_arc.ko", "fsl_otg_arc"),
    ("kernel/drivers/usb/host/ehci-hcd.ko", "ehci_hcd"),
    ("kernel/drivers/usb/gadget/arcotg_udc.ko", "arcotg_udc"),
    ("kernel/drivers/usb/gadget/g_ether.ko", "g_ether"),
];

/// Signalled after [`usb_up`] recreates `usb0`, so sockets bound to the
/// old interface can rebind.
pub static USB_RELOADED: Notify = Notify::const_new();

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

fn with_socket<T>(f: impl FnOnce(libc::c_int) -> io::Result<T>) -> io::Result<T> {
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let result = f(fd);
    unsafe { libc::close(fd) };
    result
}

/// Brings an interface up or down without touching its address.
pub fn set_up(name: &str, up: bool) -> io::Result<()> {
    with_socket(|fd| {
        let mut req = IfReq::new(name);
        ioctl(fd, SIOCGIFFLAGS, &mut req)?;
        let mut flags = i16::from_ne_bytes([req.data[0], req.data[1]]);
        let bits = (libc::IFF_UP | libc::IFF_RUNNING) as i16;
        flags = if up { flags | bits } else { flags & !bits };
        req.data[..2].copy_from_slice(&flags.to_ne_bytes());
        ioctl(fd, SIOCSIFFLAGS, &mut req)
    })
}

/// Removes an interface's IPv4 address, and with it its routes.
pub fn clear_address(name: &str) -> io::Result<()> {
    with_socket(|fd| ioctl(fd, SIOCSIFADDR, &mut IfReq::with_addr(name, Ipv4Addr::UNSPECIFIED)))
}

fn sockaddr(addr: Ipv4Addr) -> libc::sockaddr {
    let sin = libc::sockaddr_in {
        sin_family: libc::AF_INET as libc::sa_family_t,
        sin_port: 0,
        sin_addr: libc::in_addr { s_addr: u32::from_ne_bytes(addr.octets()) },
        sin_zero: [0; 8],
    };
    unsafe { std::mem::transmute(sin) }
}

/// Adds a default route through `gateway` on `dev`.
pub fn add_default_route(dev: &str, gateway: Ipv4Addr) -> io::Result<()> {
    const SIOCADDRT: libc::c_ulong = 0x890b;
    let mut name = dev.as_bytes().to_vec();
    name.push(0);
    let mut rt: libc::rtentry = unsafe { std::mem::zeroed() };
    rt.rt_dst = sockaddr(Ipv4Addr::UNSPECIFIED);
    rt.rt_genmask = sockaddr(Ipv4Addr::UNSPECIFIED);
    rt.rt_gateway = sockaddr(gateway);
    rt.rt_flags = libc::RTF_UP | libc::RTF_GATEWAY;
    rt.rt_dev = name.as_mut_ptr().cast();
    with_socket(|fd| {
        match unsafe { libc::ioctl(fd, SIOCADDRT as _, &mut rt as *mut libc::rtentry) } {
            0 => Ok(()),
            _ => match io::Error::last_os_error() {
                e if e.raw_os_error() == Some(libc::EEXIST) => Ok(()),
                e => Err(e),
            },
        }
    })
}

fn load_gadget(modules: &Path) {
    for (file, name) in GADGET_MODULES {
        let params = if *name == "g_ether" {
            format!("dev_addr={DEV_MAC} host_addr={HOST_MAC} iProduct=dwindle")
        } else {
            String::new()
        };
        match sys::load_module(&modules.join(file), &params) {
            Ok(()) => log!("module {file}: loaded"),
            Err(e) => log!("module {file}: {e}"),
        }
    }
}

/// Loads the gadget modules and configures `usb0` and `lo`.
pub fn bring_up(modules: &Path) {
    load_gadget(modules);
    if let Err(e) = configure("lo", Ipv4Addr::LOCALHOST, Ipv4Addr::new(255, 0, 0, 0)) {
        log!("net: lo: {e}");
    }
    configure_usb();
}

/// Unloads the USB stack, host side included. The kernel refuses to
/// suspend while it is attached to a USB host; to the host this looks like
/// the cable being pulled. `fsl_otg_arc` stays: the PMIC's cable detection
/// holds it, and suspend works without unloading it.
pub fn usb_down() {
    for (_, name) in GADGET_MODULES[1..].iter().rev() {
        if let Err(e) = sys::unload_module(name) {
            log!("module {name}: unload: {e}");
        }
    }
}

/// Reloads what [`usb_down`] unloaded and configures the new `usb0`.
pub fn usb_up() {
    load_gadget(&Path::new("/lib/modules").join(sys::uname_release()));
    configure_usb();
    USB_RELOADED.notify_waiters();
}

/// Whether a USB host has the gadget configured (the link is up).
pub fn usb_connected() -> bool {
    std::fs::read_to_string(format!("/sys/class/net/{USB_IF}/carrier")).is_ok_and(|s| s.trim() == "1")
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

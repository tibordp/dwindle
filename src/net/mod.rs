//! Networking: interface configuration, whether there is a default route
//! ([`online`]), and USB networking: the `g_ether` gadget (CDC ECM, which
//! macOS and Linux drive natively) with fixed MACs, so the host keeps its
//! settings for the interface across boots.

pub mod dhcp;
pub mod mdns;
pub mod netlink;
pub mod resolver;
pub mod sntp;
pub mod wifi;

use std::io;
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::{Notify, watch};

use crate::changes::{self, Change};
use crate::{log, power, sys};

/// What this device calls itself on the network and on the screen.
pub fn hostname() -> String {
    crate::settings::get(&crate::settings::keys::HOSTNAME).0.into_owned()
}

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
const SIOCGIFADDR: libc::c_ulong = 0x8915;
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
/// Tells the kernel what the device is called, now and whenever that changes.
pub fn keep_kernel_hostname() {
    let set = || {
        if let Err(e) = sys::sysctl("kernel/hostname", &hostname()) {
            log!("net: setting the hostname: {e}");
        }
    };
    set();
    crate::settings::watch("/system", move || {
        set();
        changes::notify(Change::Hostname);
    });
}

/// An interface's address, if it has one.
pub fn address(name: &str) -> Option<Ipv4Addr> {
    let mut req = IfReq::new(name);
    with_socket(|fd| ioctl(fd, SIOCGIFADDR, &mut req)).ok()?;
    // struct sockaddr_in: family, port, then the address.
    let ip = Ipv4Addr::new(req.data[4], req.data[5], req.data[6], req.data[7]);
    (!ip.is_unspecified()).then_some(ip)
}

/// What the kernel knows an interface by: a new one with the same name gets
/// another. 0 for none.
pub fn interface_index(name: &str) -> u32 {
    std::ffi::CString::new(name).map_or(0, |n| unsafe { libc::if_nametoindex(n.as_ptr()) })
}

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
    set_route(name, false);
    with_socket(|fd| ioctl(fd, SIOCSIFADDR, &mut IfReq::with_addr(name, Ipv4Addr::UNSPECIFIED)))
}

/// The interface the default route goes through, as [`add_default_route`]
/// and [`clear_address`] leave it.
static ROUTE: LazyLock<watch::Sender<Option<String>>> = LazyLock::new(|| watch::Sender::new(None));

fn set_route(dev: &str, up: bool) {
    ROUTE.send_if_modified(|route| match (up, route.as_deref() == Some(dev)) {
        (true, false) => {
            *route = Some(dev.to_owned());
            true
        }
        (false, true) => {
            *route = None;
            true
        }
        _ => false,
    });
}

/// The interface with the default route, if any.
pub fn default_route() -> Option<String> {
    ROUTE.borrow().clone()
}

/// Waits until there is a default route, at most `timeout`, and returns
/// its interface. It only watches: Wi-Fi joins on its own, after a wake
/// too. Callers that need the system up meanwhile hold it.
pub async fn online(timeout: Duration) -> io::Result<String> {
    let mut route = ROUTE.subscribe();
    match tokio::time::timeout(timeout, route.wait_for(Option::is_some)).await {
        Ok(Ok(dev)) => Ok(dev.clone().unwrap_or_default()),
        _ => Err(io::Error::new(io::ErrorKind::TimedOut, "no network")),
    }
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
    })?;
    set_route(dev, true);
    Ok(())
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

/// Watches for links going up or down and addresses changing (the USB
/// cable, Wi-Fi), as [`Change::Link`] notices.
pub fn watch_links() {
    const RTMGRP_LINK: u32 = 0x1;
    const RTMGRP_IPV4_IFADDR: u32 = 0x10;
    let open = || -> io::Result<libc::c_int> {
        let fd = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, libc::NETLINK_ROUTE) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        addr.nl_groups = RTMGRP_LINK | RTMGRP_IPV4_IFADDR;
        let len = size_of::<libc::sockaddr_nl>() as libc::socklen_t;
        if unsafe { libc::bind(fd, (&addr as *const libc::sockaddr_nl).cast(), len) } != 0 {
            let e = io::Error::last_os_error();
            unsafe { libc::close(fd) };
            return Err(e);
        }
        Ok(fd)
    };
    let fd = match open() {
        Ok(fd) => fd,
        Err(e) => {
            log!("net: watching links: {e}");
            return;
        }
    };
    std::thread::Builder::new()
        .name("links".into())
        .spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                // Only that something changed matters, not what.
                let n = unsafe { libc::recv(fd, buf.as_mut_ptr().cast(), buf.len(), 0) };
                if n < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    log!("net: watching links: {}", io::Error::last_os_error());
                    return;
                }
                changes::notify(Change::Link);
            }
        })
        .expect("spawn links");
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

/// The USB side of sleeping. The kernel refuses to suspend while attached
/// to a USB host, so with USB power present the stack is unloaded until
/// the user is back: the host sees the Kindle unplugged meanwhile, quiet
/// wakes included.
#[derive(Default)]
pub struct UsbSleep {
    down: AtomicBool,
}

impl power::Step for UsbSleep {
    fn sleep(&self) {
        if power::usb_power().unwrap_or(true) {
            usb_down();
            self.down.store(true, Ordering::SeqCst);
        }
    }

    fn wake(&self) {
        if self.down.swap(false, Ordering::SeqCst) {
            usb_up();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn online_follows_the_default_route() {
        assert!(online(Duration::from_millis(20)).await.is_err());
        let waiter = tokio::spawn(online(Duration::from_secs(5)));
        tokio::time::sleep(Duration::from_millis(20)).await;
        set_route("wlan0", true);
        assert_eq!(waiter.await.unwrap().unwrap(), "wlan0");
        assert_eq!(default_route().as_deref(), Some("wlan0"));
        // Another interface going away leaves it alone.
        set_route("usb0", false);
        assert_eq!(default_route().as_deref(), Some("wlan0"));
        set_route("wlan0", false);
        assert_eq!(default_route(), None);
    }
}

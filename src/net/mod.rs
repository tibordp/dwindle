//! Networking: interface configuration, whether there is a default route
//! ([`online`]), and USB networking: the `g_ether` gadget (CDC ECM, which
//! macOS and Linux drive natively) with fixed MACs, so the host keeps its
//! settings for the interface across boots.

#[cfg(any(feature = "apps", feature = "persistence"))]
pub mod attempts;
pub mod dhcp;
pub mod dns;
pub mod mdns;
pub mod netlink;
pub mod resolver;
pub mod sntp;
#[cfg(feature = "resolver")]
pub mod stub;
pub mod wifi;

use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use tokio::sync::watch;

use crate::changes::{self, Change};
use crate::{log, sys};

/// This device's name on the network and on the screen.
pub fn hostname() -> String {
    crate::settings::get(&crate::settings::keys::HOSTNAME).0.into_owned()
}

pub const USB_IF: &str = "usb0";
pub const KINDLE_IP: Ipv4Addr = Ipv4Addr::new(192, 168, 15, 244);
pub const HOST_IP: Ipv4Addr = Ipv4Addr::new(192, 168, 15, 201);
pub const NETMASK: Ipv4Addr = Ipv4Addr::new(255, 255, 255, 0);

/// Locally administered addresses ("dwn"), device side and host side.
pub(crate) const DEV_MAC: &str = "02:64:77:6e:00:01";
pub(crate) const HOST_MAC: &str = "02:64:77:6e:00:02";

const SIOCGIFFLAGS: libc::c_ulong = 0x8913;
const SIOCSIFFLAGS: libc::c_ulong = 0x8914;
const SIOCGIFADDR: libc::c_ulong = 0x8915;
const SIOCSIFADDR: libc::c_ulong = 0x8916;
const SIOCSIFNETMASK: libc::c_ulong = 0x891c;
const SIOCGIFNETMASK: libc::c_ulong = 0x891b;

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
/// Tells the kernel the device's name, now and whenever that changes.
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
/// Whether the kernel has IPv6 at all: Amazon's doesn't, ours does. Everything here works
/// without it, as IPv4 only.
pub fn ipv6() -> bool {
    static THERE: LazyLock<bool> = LazyLock::new(|| Path::new("/proc/net/if_inet6").exists());
    *THERE
}

/// An address as someone would write it: an IPv4 one that came in on an IPv6 socket, as
/// `::ffff:192.168.0.34`, is just the IPv4 one.
pub fn canonical(address: SocketAddr) -> SocketAddr {
    match address {
        SocketAddr::V6(v6) => match v6.ip().to_ipv4_mapped() {
            Some(v4) => SocketAddr::from((v4, v6.port())),
            None => address,
        },
        v4 => v4,
    }
}

/// Listens on `port` on every interface, over IPv6 and IPv4 alike if there's IPv6, and IPv4
/// alone otherwise.
pub fn listen(port: u16) -> io::Result<tokio::net::TcpListener> {
    let ipv4 = SocketAddr::from((Ipv4Addr::UNSPECIFIED, port));
    if !ipv6() {
        return listen_at(ipv4);
    }
    // A kernel with IPv6 that has it turned off, as a container may, says so only now.
    listen_at(SocketAddr::from((Ipv6Addr::UNSPECIFIED, port))).or_else(|_| listen_at(ipv4))
}

/// Listens at `address`: as tokio's does, with the address reusable, and for both IPv6 and
/// IPv4 if it's IPv6's any address.
fn listen_at(address: SocketAddr) -> io::Result<tokio::net::TcpListener> {
    use socket2::{Domain, Socket, Type};
    let socket = Socket::new(Domain::for_address(address), Type::STREAM, None)?;
    if address.is_ipv6() {
        socket.set_only_v6(false)?;
    }
    socket.set_reuse_address(true)?;
    socket.set_nonblocking(true)?;
    socket.bind(&address.into())?;
    socket.listen(128)?;
    tokio::net::TcpListener::from_std(socket.into())
}

/// One or more sockets listening for the same thing, as one.
pub struct Listeners(Vec<tokio::net::TcpListener>);

impl Listeners {
    /// On every interface, or only on this Kindle itself: its IPv4 loopback, and its IPv6
    /// one too if there's IPv6, which a single socket can't do both of.
    pub fn new(port: u16, local_only: bool) -> io::Result<Listeners> {
        if !local_only {
            return Ok(Listeners(vec![listen(port)?]));
        }
        let mut listening = vec![listen_at(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))?];
        if ipv6() {
            match listen_at(SocketAddr::from((Ipv6Addr::LOCALHOST, port))) {
                Ok(listener) => listening.push(listener),
                Err(e) => crate::log!("listening on [::1]:{port}: {e}; IPv4 only"),
            }
        }
        Ok(Listeners(listening))
    }

    /// The next connection on any of them, with where it's from as [`canonical`] has it.
    pub async fn accept(&self) -> io::Result<(tokio::net::TcpStream, SocketAddr)> {
        std::future::poll_fn(|cx| {
            for listener in &self.0 {
                if let std::task::Poll::Ready(accepted) = listener.poll_accept(cx) {
                    return std::task::Poll::Ready(accepted.map(|(stream, from)| (stream, canonical(from))));
                }
            }
            std::task::Poll::Pending
        })
        .await
    }

    pub fn addresses(&self) -> Vec<SocketAddr> {
        self.0.iter().filter_map(|l| l.local_addr().ok()).collect()
    }
}

/// The IPv6 addresses on `name`, global ones first, or `None` if the kernel has no IPv6.
pub fn ipv6_addresses(name: &str) -> Option<Vec<Ipv6Addr>> {
    Some(ipv6_prefixes(name)?.into_iter().map(|(a, _)| a).collect())
}

/// The same, each with how long its network's prefix is.
pub fn ipv6_prefixes(name: &str) -> Option<Vec<(Ipv6Addr, u8)>> {
    Some(ipv6_addresses_in(&std::fs::read_to_string("/proc/net/if_inet6").ok()?, name))
}

/// The IPv4 address on `name` with the length of its network's prefix, if it has one.
pub fn ipv4_prefix(name: &str) -> Option<(Ipv4Addr, u8)> {
    let ip = address(name)?;
    let mut req = IfReq::new(name);
    with_socket(|fd| ioctl(fd, SIOCGIFNETMASK, &mut req)).ok()?;
    Some((ip, u32::from(Ipv4Addr::new(req.data[4], req.data[5], req.data[6], req.data[7])).count_ones() as u8))
}

/// From `/proc/net/if_inet6`: the address, the interface's index, the prefix, the scope, flags
/// and the interface, a line each. One that's still being checked for being someone else's
/// isn't anyone's yet, nor is one that turned out to be.
fn ipv6_addresses_in(text: &str, name: &str) -> Vec<(Ipv6Addr, u8)> {
    let mut found: Vec<(u8, Ipv6Addr, u8)> = text
        .lines()
        .filter_map(|line| {
            let words: Vec<&str> = line.split_whitespace().collect();
            let [hex, _, prefix, scope, flags, on] = words.as_slice() else { return None };
            const TENTATIVE_OR_DUPLICATE: u8 = 0x40 | 0x08; // IFA_F_TENTATIVE, IFA_F_DADFAILED
            (*on == name && u8::from_str_radix(flags, 16).ok()? & TENTATIVE_OR_DUPLICATE == 0).then_some(())?;
            let address = Ipv6Addr::from(u128::from_str_radix(hex, 16).ok()?);
            Some((u8::from_str_radix(scope, 16).ok()?, address, u8::from_str_radix(prefix, 16).ok()?))
        })
        .collect();
    found.sort();
    found.into_iter().map(|(_, a, prefix)| (a, prefix)).collect()
}

/// One of an interface's IPv6 settings, in `/proc/sys/net/ipv6/conf/<interface>/`.
pub fn set_ipv6_conf(name: &str, key: &str, value: &str) -> io::Result<()> {
    std::fs::write(format!("/proc/sys/net/ipv6/conf/{name}/{key}"), value)
}

/// `struct in6_ifreq`.
#[repr(C)]
struct In6IfReq {
    addr: [u8; 16],
    prefix: u32,
    ifindex: libc::c_int,
}

/// `struct in6_rtmsg`.
#[repr(C)]
struct In6RtMsg {
    dst: [u8; 16],
    src: [u8; 16],
    gateway: [u8; 16],
    kind: u32,
    dst_len: u16,
    src_len: u16,
    metric: u32,
    info: libc::c_ulong,
    flags: u32,
    ifindex: libc::c_int,
}

/// An ioctl on an IPv6 socket, taking `ok` for done: adding an address that's there or removing
/// one that isn't.
fn ioctl6<T>(request: libc::c_ulong, arg: &mut T, ok: &[i32]) -> io::Result<()> {
    let fd = unsafe { libc::socket(libc::AF_INET6, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let result = match unsafe { libc::ioctl(fd, request as _, arg as *mut T) } {
        0 => Ok(()),
        _ => match io::Error::last_os_error() {
            e if e.raw_os_error().is_some_and(|c| ok.contains(&c)) => Ok(()),
            e => Err(e),
        },
    };
    unsafe { libc::close(fd) };
    result
}

const SIOCADDRT: libc::c_ulong = 0x890b;
const SIOCDELRT: libc::c_ulong = 0x890c;
const SIOCDIFADDR: libc::c_ulong = 0x8936;

/// Gives `name` the address `ip`/`prefix`, which the kernel checks isn't someone else's first.
pub fn add_ipv6_address(name: &str, ip: Ipv6Addr, prefix: u8) -> io::Result<()> {
    let mut req = In6IfReq { addr: ip.octets(), prefix: prefix.into(), ifindex: interface_index(name) as libc::c_int };
    ioctl6(SIOCSIFADDR, &mut req, &[libc::EEXIST])
}

pub fn remove_ipv6_address(name: &str, ip: Ipv6Addr, prefix: u8) -> io::Result<()> {
    let mut req = In6IfReq { addr: ip.octets(), prefix: prefix.into(), ifindex: interface_index(name) as libc::c_int };
    ioctl6(SIOCDIFADDR, &mut req, &[libc::EADDRNOTAVAIL, libc::ENOENT])
}

fn ipv6_default_route(name: &str, gateway: Ipv6Addr, request: libc::c_ulong, ok: &[i32]) -> io::Result<()> {
    let mut rt = In6RtMsg {
        dst: [0; 16],
        src: [0; 16],
        gateway: gateway.octets(),
        kind: 0,
        dst_len: 0,
        src_len: 0,
        metric: 1024,
        info: 0,
        flags: (libc::RTF_UP | libc::RTF_GATEWAY) as u32,
        ifindex: interface_index(name) as libc::c_int,
    };
    ioctl6(request, &mut rt, ok)
}

pub fn add_ipv6_default_route(name: &str, gateway: Ipv6Addr) -> io::Result<()> {
    ipv6_default_route(name, gateway, SIOCADDRT, &[libc::EEXIST])
}

pub fn remove_ipv6_default_route(name: &str, gateway: Ipv6Addr) -> io::Result<()> {
    ipv6_default_route(name, gateway, SIOCDELRT, &[libc::ESRCH, libc::ENOENT])
}

/// Where the IPv6 default routes through `name` go, from the router's advertisements or set.
pub fn ipv6_routers(name: &str) -> Vec<Ipv6Addr> {
    ipv6_routers_in(&std::fs::read_to_string("/proc/net/ipv6_route").unwrap_or_default(), name)
}

/// From `/proc/net/ipv6_route`: destination and its length, source and its, the next hop,
/// metric, use counts, flags and the interface, a line each.
fn ipv6_routers_in(text: &str, name: &str) -> Vec<Ipv6Addr> {
    text.lines()
        .filter_map(|line| {
            let words: Vec<&str> = line.split_whitespace().collect();
            let [dst, dst_len, _, _, gateway, _, _, _, _, on] = words.as_slice() else { return None };
            let gateway = Ipv6Addr::from(u128::from_str_radix(gateway, 16).ok()?);
            (*on == name && u128::from_str_radix(dst, 16).ok()? == 0 && *dst_len == "00" && !gateway.is_unspecified()).then_some(gateway)
        })
        .collect()
}

/// The addresses SLAAC gave `name`, with their prefixes: global ones the kernel will let go
/// of in time, where one set by hand is permanent.
pub fn ipv6_autoconfigured(name: &str) -> Vec<(Ipv6Addr, u8)> {
    let text = std::fs::read_to_string("/proc/net/if_inet6").unwrap_or_default();
    text.lines()
        .filter_map(|line| {
            let words: Vec<&str> = line.split_whitespace().collect();
            let [hex, _, prefix, scope, flags, on] = words.as_slice() else { return None };
            const PERMANENT: u8 = 0x80; // IFA_F_PERMANENT
            let global = u8::from_str_radix(scope, 16).ok()? == 0;
            (*on == name && global && u8::from_str_radix(flags, 16).ok()? & PERMANENT == 0)
                .then(|| Some((Ipv6Addr::from(u128::from_str_radix(hex, 16).ok()?), u8::from_str_radix(prefix, 16).ok()?)))?
        })
        .collect()
}

/// The traffic through an interface since it appeared, as the kernel counts it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Traffic {
    pub rx_bytes: u64,
    pub rx_packets: u64,
    pub tx_bytes: u64,
    pub tx_packets: u64,
    pub rx_errors: u64,
    pub tx_errors: u64,
    pub rx_dropped: u64,
    pub tx_dropped: u64,
}

/// `None` if there's no such interface.
pub fn traffic(name: &str) -> Option<Traffic> {
    let dir = Path::new("/sys/class/net").join(name).join("statistics");
    let read = |counter: &str| std::fs::read_to_string(dir.join(counter)).ok()?.trim().parse().ok();
    Some(Traffic {
        rx_bytes: read("rx_bytes")?,
        rx_packets: read("rx_packets")?,
        tx_bytes: read("tx_bytes")?,
        tx_packets: read("tx_packets")?,
        rx_errors: read("rx_errors").unwrap_or(0),
        tx_errors: read("tx_errors").unwrap_or(0),
        rx_dropped: read("rx_dropped").unwrap_or(0),
        tx_dropped: read("tx_dropped").unwrap_or(0),
    })
}

pub fn address(name: &str) -> Option<Ipv4Addr> {
    let mut req = IfReq::new(name);
    with_socket(|fd| ioctl(fd, SIOCGIFADDR, &mut req)).ok()?;
    // struct sockaddr_in: family, port, then the address.
    let ip = Ipv4Addr::new(req.data[4], req.data[5], req.data[6], req.data[7]);
    (!ip.is_unspecified()).then_some(ip)
}

/// The kernel's index for an interface: a new one with the same name gets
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

/// The parameters `g_ether` is loaded with.
pub(crate) fn gadget_params() -> String {
    format!("dev_addr={DEV_MAC} host_addr={HOST_MAC} iProduct=dwindle")
}

/// Configures `lo`.
pub fn bring_up() {
    if let Err(e) = configure("lo", Ipv4Addr::LOCALHOST, Ipv4Addr::new(255, 0, 0, 0)) {
        log!("net: lo: {e}");
    }
}

/// Watches for links going up or down and addresses changing (the USB
/// cable, Wi-Fi), as [`Change::Link`] notices.
pub fn watch_links() -> io::Result<()> {
    const RTMGRP_LINK: u32 = 0x1;
    const RTMGRP_IPV4_IFADDR: u32 = 0x10;
    // SLAAC giving an address, or taking one away. Without IPv6 nothing's ever sent to it.
    const RTMGRP_IPV6_IFADDR: u32 = 0x100;
    let fd = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, libc::NETLINK_ROUTE) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let closing = |e: io::Error| {
        unsafe { libc::close(fd) };
        e
    };
    let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    addr.nl_groups = RTMGRP_LINK | RTMGRP_IPV4_IFADDR | RTMGRP_IPV6_IFADDR;
    let len = size_of::<libc::sockaddr_nl>() as libc::socklen_t;
    if unsafe { libc::bind(fd, (&addr as *const libc::sockaddr_nl).cast(), len) } != 0 {
        return Err(closing(io::Error::last_os_error()));
    }
    let mut buf = [0u8; 8192];
    loop {
        // Only that something changed matters, not what.
        let n = unsafe { libc::recv(fd, buf.as_mut_ptr().cast(), buf.len(), 0) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(closing(e));
            }
            continue;
        }
        changes::notify(Change::Link);
    }
}

/// The USB interface's index now, which reloading the stack changes: it's a new
/// `usb0`, and anything tied to the old one knows nothing of it.
pub fn usb_index() -> Option<u32> {
    Some(interface_index(USB_IF)).filter(|&i| i != 0)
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
    #[test]
    fn an_ipv4_address_on_an_ipv6_socket_is_shown_as_ipv4() {
        let mapped: SocketAddr = "[::ffff:192.168.0.34]:50192".parse().unwrap();
        assert_eq!(canonical(mapped), "192.168.0.34:50192".parse().unwrap());
        let v6: SocketAddr = "[2a02:8084:2162:c580::1]:22".parse().unwrap();
        assert_eq!(canonical(v6), v6);
    }

    #[tokio::test]
    async fn a_local_listener_takes_ipv4_and_ipv6_loopback() {
        let listeners = Listeners::new(0, true).unwrap();
        assert!(!listeners.addresses().is_empty());
        for address in listeners.addresses() {
            let (accepted, connected) = tokio::join!(listeners.accept(), tokio::net::TcpStream::connect(address));
            let (_, from) = accepted.unwrap();
            assert_eq!(from, connected.unwrap().local_addr().unwrap());
        }
    }

    #[tokio::test]
    async fn listening_everywhere_takes_ipv4() {
        let listener = listen(0).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (accepted, connected) = tokio::join!(listener.accept(), tokio::net::TcpStream::connect(("127.0.0.1", port)));
        connected.unwrap();
        assert_eq!(canonical(accepted.unwrap().1).ip(), std::net::IpAddr::from(Ipv4Addr::LOCALHOST));
    }

    #[test]
    fn ipv6_routers_are_the_default_routes_with_a_next_hop() {
        let text = "00000000000000000000000000000000 00 00000000000000000000000000000000 00 fe8000000000000096988ffffe5ee14c 00000400 00000001 00000000 00450003    wlan0\n2a0280842162c5800000000000000000 40 00000000000000000000000000000000 00 00000000000000000000000000000000 00000100 00000000 00000000 004c0001    wlan0\n00000000000000000000000000000000 00 00000000000000000000000000000000 00 00000000000000000000000000000000 ffffffff 00000001 00000000 00200200       lo\n";
        assert_eq!(ipv6_routers_in(text, "wlan0"), ["fe80::9698:8fff:fe5e:e14c".parse::<Ipv6Addr>().unwrap()]);
        assert!(ipv6_routers_in(text, "lo").is_empty());
    }

    #[test]
    fn ipv6_addresses_are_read_global_first() {
        let text = "fe8000000000000002fc8bfffed22552 03 40 20 80    wlan0\n2a0280842162c58002fc8bfffed22552 03 40 00 00    wlan0\n2a020000000000000000000000000001 03 40 00 40    wlan0\n00000000000000000000000000000001 01 80 10 80       lo\n";
        assert_eq!(
            ipv6_addresses_in(text, "wlan0"),
            [("2a02:8084:2162:c580:2fc:8bff:fed2:2552".parse::<std::net::Ipv6Addr>().unwrap(), 64), ("fe80::2fc:8bff:fed2:2552".parse().unwrap(), 64)]
        );
        assert!(ipv6_addresses_in(text, "usb0").is_empty());
    }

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

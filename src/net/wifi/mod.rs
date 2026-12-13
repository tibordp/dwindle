//! Wi-Fi as a station on WPA2-Personal and open networks. One thread owns the radio:
//! it loads the board's driver (ath6kl, bcmdhd, or on the Kindle 4 the AR6003's own), drives the chip
//! through nl80211 or, on a kernel without cfg80211, wireless extensions, keeps one of the
//! remembered networks joined
//! (scan, connect, 4-way handshake, DHCP) and joins one again when the link
//! drops. The networks are settings, `/wifi/networks/<ssid>/pmk`: the key
//! derived from the passphrase, which itself is not kept, or for an open
//! network `/wifi/networks/<ssid>/open`, which joins with no handshake. The shell talks
//! to it through [`scan`], [`join`], [`forget`] and [`info`].
//!
//! Addresses come from [`keep_leases`], a task on the runtime: once the
//! radio has secured a link it gets a lease, and renews it on a power
//! timer, so time asleep counts towards the lease too. A network with a
//! fixed address (`/wifi/networks/<ssid>/address`, and `router`) gets
//! that instead, with no DHCP, and a change to it takes effect on the link
//! that's up.

pub mod nl80211;
pub mod wext;
pub mod wpa;

use std::fmt;
use std::fs;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{LazyLock, Mutex, Once};
use std::time::{Duration, Instant};

use tokio::sync::{oneshot, watch};

use crate::sys::modules;
use crate::net::dhcp::client::{self as dhcp, Lease};
use self::nl80211::{Bss, CIPHER_CCMP, Event, Events, Nl80211, mac};
use self::wext::Wext;
use self::wpa::{Handshake, Rsn, Step};
use crate::changes::{self, Change};
use crate::settings::{self, keys};
use crate::{log, net, power, sys::rng};

pub const IFNAME: &str = "wlan0";
const NETWORKS: &str = "/wifi/networks";
const ETH_P_PAE: u16 = 0x888e;


const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);
const MIN_BACKOFF: Duration = Duration::from_secs(2);
const MAX_BACKOFF: Duration = Duration::from_secs(60);

#[derive(Clone, PartialEq)]
pub enum Status {
    Off,
    Failed(String),
    /// No network remembered.
    Idle,
    /// For one of these.
    Searching(String),
    Connecting(String),
    Connected { ssid: String, ip: Ipv4Addr, signal_dbm: Option<i32> },
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Status::Off => write!(f, "off"),
            Status::Failed(e) => write!(f, "failed: {e}"),
            Status::Idle => write!(f, "no network"),
            Status::Searching(ssid) => write!(f, "looking for {ssid}"),
            Status::Connecting(ssid) => write!(f, "joining {ssid}"),
            Status::Connected { ssid, ip, signal_dbm } => write!(f, "{ssid} {ip} ({} dBm)", nl80211::signal(*signal_dbm)),
        }
    }
}

static STATUS: Mutex<Status> = Mutex::new(Status::Off);
/// Requests for the radio; they wait for it while it's starting.
static REQUESTS: LazyLock<(Sender<Request>, Mutex<Receiver<Request>>)> = LazyLock::new(|| {
    let (tx, rx) = mpsc::channel();
    (tx, Mutex::new(rx))
});

pub fn status() -> Status {
    STATUS.lock().unwrap().clone()
}

fn set_status(s: Status) {
    let changed = std::mem::replace(&mut *STATUS.lock().unwrap(), s.clone()) != s;
    if changed {
        changes::notify(Change::Wifi);
    }
}

#[derive(Clone, PartialEq)]
struct Network {
    ssid: Vec<u8>,
    /// `None` for an open network.
    pmk: Option<[u8; 32]>,
}

impl Network {
    fn name(&self) -> String {
        String::from_utf8_lossy(&self.ssid).into_owned()
    }
}

/// The remembered networks, as the settings have them.
fn networks() -> Vec<Network> {
    let usable = |name: &str| {
        let ssid = settings::unname(name).filter(|s| (1..=32).contains(&s.len())).ok_or("not an SSID")?;
        let pmk = settings::get_at(&keys::WIFI_PMK, &[name]);
        let open = settings::get_at(&keys::WIFI_OPEN, &[name]);
        Ok::<_, &str>((pmk.is_some() || open).then_some(Network { ssid, pmk }))
    };
    // One with no key and not open isn't remembered, but may have its address set, waiting for
    // it.
    settings::children(NETWORKS)
        .into_iter()
        .filter_map(|name| usable(&name).inspect_err(|why| log!("wifi: {NETWORKS}/{name}: {why}; skipped")).ok().flatten())
        .collect()
}

fn names(networks: &[Network]) -> String {
    networks.iter().map(Network::name).collect::<Vec<_>>().join(", ")
}

/// The networks to look for: `trying` in place of any remembered one of its name.
fn with_trying(trying: Option<&Network>, remembered: Vec<Network>) -> Vec<Network> {
    let others = remembered.into_iter().filter(|n| trying.is_none_or(|t| t.ssid != n.ssid));
    trying.cloned().into_iter().chain(others).collect()
}

/// Why the last network asked for couldn't be joined, until the next one is.
static LAST_FAILURE: Mutex<Option<String>> = Mutex::new(None);

/// Why the last network asked for couldn't be joined.
pub fn last_failure() -> Option<String> {
    LAST_FAILURE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn set_last_failure(why: Option<String>) {
    *LAST_FAILURE.lock().unwrap_or_else(|e| e.into_inner()) = why;
    changes::notify(Change::Wifi);
}

/// A secured link, waiting for or holding a lease. Each is a new one, so
/// a lease for an old one is told apart.
#[derive(Clone, PartialEq)]
struct Link {
    id: u64,
    mac: [u8; 6],
    previous: Option<Ipv4Addr>,
    /// Whose link it is, for its fixed address if it has one.
    ssid: Vec<u8>,
}

/// The link [`keep_leases`] keeps a lease on, if any.
static LINK: LazyLock<watch::Sender<Option<Link>>> = LazyLock::new(|| watch::channel(None).0);

enum Request {
    Scan(oneshot::Sender<io::Result<Vec<Bss>>>),
    /// Try this one now, rather than whichever is strongest, and remember it
    /// if it works.
    Join(Network),
    /// The networks changed.
    Reload,
    Info(oneshot::Sender<String>),
    Link(oneshot::Sender<Option<LinkDetails>>),
    /// A lease for the link `id`, or why there isn't one.
    Lease(u64, io::Result<Lease>),
    /// The system's about to sleep, on a board whose driver doesn't keep the chip through it:
    /// leave the network and unload the driver, then say so.
    Sleep(mpsc::Sender<()>),
    /// Awake again: load the driver and start afresh.
    Wake,
}

fn send(r: Request) -> io::Result<()> {
    if let Status::Failed(why) = status() {
        return Err(io::Error::other(why));
    }
    REQUESTS.0.send(r).map_err(|_| io::Error::other("wifi thread is gone"))
}

/// Scans and returns every network in range.
pub async fn scan() -> io::Result<Vec<Bss>> {
    let (tx, rx) = oneshot::channel();
    send(Request::Scan(tx))?;
    match tokio::time::timeout(Duration::from_secs(15), rx).await {
        Ok(Ok(found)) => found,
        Ok(Err(_)) => Err(io::Error::other("wifi thread is gone")),
        Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, "scan timed out")),
    }
}

/// Joins a network, and remembers it (or its new passphrase) if that works: a
/// mistyped passphrase doesn't cost one that's known to be right. An empty passphrase
/// joins an open network. Deriving the key takes a while, so this blocks.
/// [`last_failure`] says if it doesn't work out.
pub fn join(ssid: &[u8], passphrase: &[u8]) -> io::Result<()> {
    if ssid.is_empty() || ssid.len() > 32 {
        return Err(io::Error::other("an SSID is 1 to 32 bytes"));
    }
    if !passphrase.is_empty() && !(8..=63).contains(&passphrase.len()) {
        return Err(io::Error::other("a WPA2 passphrase is 8 to 63 characters, or none for an open network"));
    }
    let pmk = (!passphrase.is_empty()).then(|| wpa::pmk(passphrase, ssid));
    set_last_failure(None);
    send(Request::Join(Network { ssid: ssid.to_vec(), pmk }))?;
    settings::set(&keys::WIFI_ENABLED, true);
    Ok(())
}

/// Whether the radio is on: off, it leaves its network and stops looking.
pub fn set_enabled(on: bool) {
    settings::set(&keys::WIFI_ENABLED, on);
}

/// The names of the remembered networks.
pub fn remembered() -> Vec<String> {
    networks().iter().map(Network::name).collect()
}

/// Forgets a network, or with `None` all of them, leaving it if it's the
/// one joined. Returns the names forgotten.
pub fn forget(ssid: Option<&[u8]>) -> io::Result<Vec<String>> {
    let names: Vec<String> = settings::children(NETWORKS)
        .into_iter()
        .filter(|n| ssid.is_none_or(|s| settings::unname(n).as_deref() == Some(s)))
        .collect();
    settings::write(|tx| names.iter().for_each(|n| tx.reset(&format!("{NETWORKS}/{n}")))).map_err(io::Error::other)?;
    Ok(names.iter().map(|n| String::from_utf8_lossy(&settings::unname(n).unwrap_or_default()).into_owned()).collect())
}

/// The link that's up, for showing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LinkDetails {
    pub mac: String,
    pub freq_mhz: u32,
    /// Now, where the status has it from when it joined.
    pub signal_dbm: Option<i32>,
    pub bitrate_kbps: Option<u32>,
    pub router: Option<Ipv4Addr>,
    pub dns: Vec<Ipv4Addr>,
}

/// The link, if one's up. Asks the radio, so it waits for it, but not for long.
pub async fn link() -> Option<LinkDetails> {
    let (tx, rx) = oneshot::channel();
    send(Request::Link(tx)).ok()?;
    tokio::time::timeout(Duration::from_secs(2), rx).await.ok()?.ok()?
}

/// The 802.11 channel a frequency is.
pub fn channel(freq_mhz: u32) -> Option<u32> {
    match freq_mhz {
        2484 => Some(14),
        2412..=2472 => Some((freq_mhz - 2407) / 5),
        5000..=5900 => Some((freq_mhz - 5000) / 5),
        _ => None,
    }
}

/// The radio's capabilities and the link, as text.
pub async fn info() -> String {
    let (tx, rx) = oneshot::channel();
    if let Err(e) = send(Request::Info(tx)) {
        return format!("wifi: {e}; {}\n", status());
    }
    match tokio::time::timeout(Duration::from_secs(5), rx).await {
        Ok(Ok(text)) => text,
        _ => "wifi thread busy\n".into(),
    }
}

/// Keeps a lease on each link the radio secures, for as long as it is up:
/// gets one, then renews it halfway through. Runs on the runtime for as
/// long as dwindle does.
pub async fn keep_leases() -> io::Result<()> {
    let mut links = LINK.subscribe();
    let mut notices = changes::subscribe();
    loop {
        let link = links.borrow_and_update().clone();
        if let Some(link) = link {
            let fixed = fixed(&link.ssid);
            tokio::select! {
                () = keep_lease(link.clone(), fixed.clone()) => {}
                changed = links.changed() => {
                    if changed.is_err() {
                        return Ok(());
                    }
                    continue;
                }
                // Its fixed address set, changed or gone: the same link, addressed anew.
                () = fixed_changed(&mut notices, &link.ssid, &fixed) => continue,
            }
        }
        if links.changed().await.is_err() {
            return Ok(());
        }
    }
}

/// How a network's IPv6 address comes: fixed, with its router, or by SLAAC with neither.
#[derive(Clone, Debug, PartialEq)]
struct Ipv6Setting {
    address: Option<settings::StaticAddress6>,
    router: Option<Ipv6Addr>,
}

impl Ipv6Setting {
    fn of(name: &str) -> Ipv6Setting {
        let address = settings::get_at(&keys::WIFI_ADDRESS6, &[name]);
        Ipv6Setting { address, router: address.and(settings::get_at(&keys::WIFI_ROUTER6, &[name])) }
    }
}

/// A network's fixed address as a lease, if it has one: a lease that never runs out,
/// with the name servers left to `/net/nameservers`.
fn fixed(ssid: &[u8]) -> Option<Lease> {
    let name = settings::name(ssid);
    let address = settings::get_at(&keys::WIFI_ADDRESS, &[&name])?;
    Some(Lease {
        ip: address.ip,
        mask: address.mask(),
        router: settings::get_at(&keys::WIFI_ROUTER, &[&name]),
        dns: Vec::new(),
        server: Ipv4Addr::UNSPECIFIED,
        duration: Duration::MAX,
        fixed: true,
    })
}

/// Returns once the network's fixed address isn't `was` any more.
async fn fixed_changed(notices: &mut tokio::sync::broadcast::Receiver<Change>, ssid: &[u8], was: &Option<Lease>) {
    use tokio::sync::broadcast::error::RecvError;
    let addressing = |lease: &Option<Lease>| lease.as_ref().map(|l| (l.ip, l.mask, l.router));
    let ipv6 = Ipv6Setting::of(&settings::name(ssid));
    loop {
        match notices.recv().await {
            Ok(Change::Settings) | Err(RecvError::Lagged(_)) => {}
            Ok(_) => continue,
            Err(RecvError::Closed) => std::future::pending().await,
        }
        // An IPv6 one changing is the link addressed anew too, as that's where it's put on.
        if addressing(&fixed(ssid)) != addressing(was) || Ipv6Setting::of(&settings::name(ssid)) != ipv6 {
            return;
        }
    }
}

/// Returns only if no lease came, once that is reported. A fixed address is a lease from
/// the start, and never needs renewing.
async fn keep_lease(link: Link, fixed: Option<Lease>) {
    let report = |lease| {
        let _ = send(Request::Lease(link.id, lease));
    };
    if let Some(lease) = fixed {
        report(Ok(lease));
        return std::future::pending().await;
    }
    let mut lease = match dhcp::acquire(IFNAME, &link.mac, link.previous).await {
        Ok(lease) => lease,
        Err(e) => return report(Err(e)),
    };
    report(Ok(lease.clone()));
    let mut wait = lease.renew_after();
    loop {
        // Lazy: renewing is no reason to wake up, but the first thing to
        // do after a wake that went past it.
        let _ = power::Timer::new("wifi lease").after(wait).await;
        match dhcp::acquire(IFNAME, &link.mac, Some(lease.ip)).await {
            Ok(new) => {
                lease = new;
                wait = lease.renew_after();
                report(Ok(lease.clone()));
            }
            Err(e) => {
                log!("wifi: renewing: {e}; trying again in a minute");
                wait = Duration::from_secs(60);
            }
        }
    }
}

/// Loads the driver and runs the radio; this returns only if that can't start.
pub fn run() -> io::Result<()> {
    static WATCH: Once = Once::new();
    WATCH.call_once(|| {
        settings::watch("/wifi", || {
            let _ = send(Request::Reload);
        })
    });
    // Nothing to retry: the Wi-Fi page says why, once.
    if crate::board::get().wifi.is_none() {
        set_status(Status::Failed("this Dwindle's Wi-Fi isn't supported yet".into()));
        return Ok(());
    }
    let requests = REQUESTS.1.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let radio = Radio::start().inspect_err(|e| set_status(Status::Failed(e.to_string())))?;
        let why = radio.run(&requests);
        log!("wifi: {why}; starting the radio again");
    }
}

/// Whether the driver was unloaded for the suspend going on, to be loaded again after it.
static UNLOADED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The step that takes Wi-Fi down for each suspend and brings it back after, on a board whose
/// driver doesn't keep the chip through one ([`crate::board::Wifi::off_asleep`]) and with
/// Wi-Fi on: on rex, bcmdhd resets the chip on every wake, and
/// its last events would wake the system as it went to sleep. Quiet wakes have Wi-Fi as full
/// ones do, as a driver that keeps the chip reconnects in both.
#[derive(Default)]
pub struct Sleep;

impl power::Step for Sleep {
    fn sleep(&self) {}

    fn wake(&self) {}

    fn suspending(&self) {
        if !off_asleep() || !settings::get(&keys::WIFI_ENABLED) {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let told = send(Request::Sleep(tx)).is_ok() && rx.recv_timeout(Duration::from_secs(5)).is_ok();
        if !told {
            // The radio isn't running: the driver goes all the same.
            unload_driver();
        }
        UNLOADED.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn resumed(&self) {
        // Straight to the radio, even one that's failed: one starting again loads the driver
        // anyway, and takes a stray wake for nothing.
        if UNLOADED.swap(false, std::sync::atomic::Ordering::SeqCst) {
            let _ = REQUESTS.0.send(Request::Wake);
        }
    }
}

/// Takes Wi-Fi down for another kernel, on a board whose driver doesn't keep the chip through a
/// suspend: that kernel's driver starts the chip afresh, which it can't from one left running.
#[cfg(feature = "kexec")]
pub fn let_go_for_kexec() {
    if off_asleep() {
        unload_driver();
    }
}

/// Whether the board's Wi-Fi driver is unloaded for each suspend.
fn off_asleep() -> bool {
    crate::board::get().wifi.as_ref().is_some_and(|wifi| wifi.off_asleep)
}

/// Unloads the board's Wi-Fi driver, last loaded first.
fn unload_driver() {
    for (module, _) in crate::board::get().wifi.iter().flat_map(|wifi| wifi.modules.iter().rev()) {
        if let Err(e) = modules::unload(module) {
            log!("wifi: unloading {}: {e}", module.name);
        }
    }
}

/// The last link's number, across the radio starting again, so that a lease for a link before
/// can't be taken for one after.
static LINKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How often the radio checks that its interface is the one it opened.
const CHECK_INTERFACE: Duration = Duration::from_secs(2);

/// EAPOL frames to and from the AP, as Ethernet payloads.
struct Eapol {
    fd: libc::c_int,
    ifindex: u32,
}

impl Eapol {
    fn open(ifindex: u32) -> io::Result<Eapol> {
        let proto = ETH_P_PAE.to_be();
        let fd = unsafe { libc::socket(libc::AF_PACKET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK, proto as i32) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let eapol = Eapol { fd, ifindex };
        let addr = eapol.addr(None);
        let ret = unsafe { libc::bind(fd, (&addr as *const libc::sockaddr_ll).cast(), size_of::<libc::sockaddr_ll>() as u32) };
        if ret != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(eapol)
    }

    fn addr(&self, dest: Option<&[u8; 6]>) -> libc::sockaddr_ll {
        let mut addr: libc::sockaddr_ll = unsafe { std::mem::zeroed() };
        addr.sll_family = libc::AF_PACKET as u16;
        addr.sll_protocol = ETH_P_PAE.to_be();
        addr.sll_ifindex = self.ifindex as i32;
        if let Some(dest) = dest {
            addr.sll_halen = 6;
            addr.sll_addr[..6].copy_from_slice(dest);
        }
        addr
    }

    fn recv(&self) -> Option<([u8; 6], Vec<u8>)> {
        let mut buf = vec![0u8; 2048];
        let mut addr: libc::sockaddr_ll = unsafe { std::mem::zeroed() };
        let mut len = size_of::<libc::sockaddr_ll>() as libc::socklen_t;
        let n = unsafe {
            libc::recvfrom(self.fd, buf.as_mut_ptr().cast(), buf.len(), 0, (&mut addr as *mut libc::sockaddr_ll).cast(), &mut len)
        };
        if n <= 0 {
            return None;
        }
        buf.truncate(n as usize);
        Some((addr.sll_addr[..6].try_into().unwrap(), buf))
    }

    fn send(&self, dest: &[u8; 6], frame: &[u8]) -> io::Result<()> {
        let addr = self.addr(Some(dest));
        let n = unsafe {
            libc::sendto(self.fd, frame.as_ptr().cast(), frame.len(), 0, (&addr as *const libc::sockaddr_ll).cast(), size_of::<libc::sockaddr_ll>() as u32)
        };
        if n < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }
}

impl Drop for Eapol {
    fn drop(&mut self) {
        unsafe { libc::close(self.fd) };
    }
}

enum Phase {
    /// Nothing to join.
    Idle,
    /// Look again at this time.
    Waiting(Instant),
    /// A scan for the network is running.
    Searching,
    /// `hs` is `None` on an open network, which is up once associated.
    Associating { bss: Bss, hs: Option<Handshake>, since: Instant },
    /// Secured, or associated with an open network; the lease comes from [`keep_leases`].
    Up { bss: Bss, hs: Option<Handshake>, lease: Option<Lease> },
}

impl Phase {
    /// The 4-way handshake finished. A first one puts the link up, and says
    /// so; the AP renewing the keys of a link that's up leaves it as it is.
    fn secured(self) -> (Phase, bool) {
        match self {
            Phase::Associating { bss, hs, .. } => (Phase::Up { bss, hs, lease: None }, true),
            other => (other, false),
        }
    }
}

/// How the radio is told what to do, and tells what happened: nl80211 where the kernel has
/// cfg80211, and wireless extensions where it doesn't, as on the Kindle 4's 2.6.31.
enum Control {
    Nl80211 { nl: Nl80211, events: Events },
    Wext(Wext),
}

impl Control {
    /// The interface's: a cfg80211 driver gives the interface a `phy80211`, one that speaks
    /// wireless extensions alone only `wireless`.
    fn open(ifindex: u32) -> io::Result<Control> {
        if Path::new(&format!("/sys/class/net/{IFNAME}/phy80211")).exists() {
            let nl = Nl80211::open()?;
            let events = nl.events(&["scan", "mlme"])?;
            return Ok(Control::Nl80211 { nl, events });
        }
        if Path::new(&format!("/sys/class/net/{IFNAME}/wireless")).exists() {
            return Ok(Control::Wext(Wext::open(IFNAME, ifindex)?));
        }
        Err(io::Error::other(format!("{IFNAME} is no Wi-Fi interface the kernel knows of")))
    }

    fn fd(&self) -> libc::c_int {
        match self {
            Control::Nl80211 { events, .. } => events.fd(),
            Control::Wext(w) => w.fd(),
        }
    }

    fn next(&mut self, ifindex: u32) -> io::Result<Vec<Event>> {
        match self {
            Control::Nl80211 { events, .. } => events.next(ifindex, Duration::ZERO),
            Control::Wext(w) => w.next(),
        }
    }

    /// What the radio can do, for the log and `wifi info`, and how many networks a scan probes
    /// for by name, the wildcard included.
    fn describe(&mut self) -> (String, usize) {
        match self {
            Control::Nl80211 { nl, .. } => match nl.wiphy() {
                Ok(w) => (format!("{}; {}", w.name, w.wpa3()), usize::from(w.max_scan_ssids).max(2)),
                Err(e) => (format!("wiphy: {e}"), 2),
            },
            Control::Wext(_) => ("wireless extensions; WPA3: not supported".into(), 2),
        }
    }

    fn station(&mut self, ifindex: u32, bssid: &[u8; 6]) -> io::Result<(Option<i32>, Option<u32>)> {
        match self {
            Control::Nl80211 { nl, .. } => nl.station(ifindex, bssid),
            Control::Wext(w) => w.station(),
        }
    }

    fn trigger_scan(&mut self, ifindex: u32, ssids: &[&[u8]]) -> io::Result<()> {
        match self {
            Control::Nl80211 { nl, .. } => nl.trigger_scan(ifindex, ssids),
            Control::Wext(w) => w.trigger_scan(ssids),
        }
    }

    fn scan_results(&mut self, ifindex: u32) -> io::Result<Vec<Bss>> {
        match self {
            Control::Nl80211 { nl, .. } => nl.scan_results(ifindex),
            Control::Wext(w) => w.scan_results(),
        }
    }

    /// Associates with `bss` for WPA2-PSK. Over nl80211, `rsn_ie` goes into the association
    /// request; over wireless extensions, the firmware writes its own, which comes back with
    /// [`Event::Connect`].
    fn connect(&mut self, ifindex: u32, bss: &Bss, pairwise: u32, group: u32, rsn_ie: &[u8]) -> io::Result<()> {
        match self {
            Control::Nl80211 { nl, .. } => nl.connect(ifindex, bss, pairwise, group, rsn_ie),
            Control::Wext(w) => w.connect(bss, pairwise, group),
        }
    }

    fn connect_open(&mut self, ifindex: u32, bss: &Bss) -> io::Result<()> {
        match self {
            Control::Nl80211 { nl, .. } => nl.connect_open(ifindex, bss),
            Control::Wext(w) => w.connect_open(bss),
        }
    }

    fn disconnect(&mut self, ifindex: u32, reason: u16) -> io::Result<()> {
        match self {
            Control::Nl80211 { nl, .. } => nl.disconnect(ifindex, reason),
            Control::Wext(w) => w.disconnect(reason),
        }
    }

    fn new_key(&mut self, ifindex: u32, peer: Option<&[u8; 6]>, idx: u8, cipher: u32, key: &[u8], seq: Option<&[u8]>) -> io::Result<()> {
        match self {
            Control::Nl80211 { nl, .. } => nl.new_key(ifindex, peer, idx, cipher, key, seq),
            Control::Wext(w) => w.new_key(peer, idx, cipher, key, seq),
        }
    }

    fn set_power_save(&mut self, ifindex: u32, on: bool) -> io::Result<()> {
        match self {
            Control::Nl80211 { nl, .. } => nl.set_power_save(ifindex, on),
            Control::Wext(w) => w.set_power_save(on),
        }
    }
}

struct Radio {
    ctl: Control,
    eapol: Eapol,
    ifindex: u32,
    mac: [u8; 6],
    max_scan_ssids: usize,
    /// As the `/wifi/enabled` setting last read.
    enabled: bool,
    networks: Vec<Network>,
    /// The network being joined or joined.
    current: Option<Network>,
    /// One asked for and not known to work yet, so not remembered yet.
    trying: Option<Network>,
    /// The one `wifi join` asked for, until joined.
    prefer: Option<Vec<u8>>,
    phase: Phase,
    scanning: bool,
    scan_waiters: Vec<oneshot::Sender<io::Result<Vec<Bss>>>>,
    /// The last [`Link`] handed to [`keep_leases`].
    link: u64,
    backoff: Duration,
    last_ip: Option<Ipv4Addr>,
    /// The IPv6 addressing last put on the interface: a network's fixed address and router, or
    /// neither for SLAAC. `None` before any.
    ipv6: Option<Ipv6Setting>,
    /// Power saving as last set on this link; `None` for the driver's
    /// default (on), as after every join.
    power_save: Option<bool>,
}

fn ifmac(name: &str) -> io::Result<[u8; 6]> {
    let text = fs::read_to_string(format!("/sys/class/net/{name}/address"))?;
    let bytes: Vec<u8> = text.trim().split(':').filter_map(|b| u8::from_str_radix(b, 16).ok()).collect();
    bytes.try_into().map_err(|_| io::Error::other(format!("{name}: bad address {text:?}")))
}

impl Radio {
    fn start() -> io::Result<Radio> {
        let wifi = crate::board::get().wifi.as_ref().ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "this Dwindle's Wi-Fi isn't supported yet"))?;
        for (module, params) in wifi.modules {
            modules::load(module, params).map_err(|e| io::Error::other(format!("module {e}")))?;
        }
        let dev = format!("/sys/class/net/{IFNAME}");
        let mut waited = 0;
        while !Path::new(&dev).exists() {
            if waited >= 100 {
                return Err(io::Error::other(format!("{IFNAME} did not appear")));
            }
            std::thread::sleep(Duration::from_millis(100));
            waited += 1;
        }
        net::set_up(IFNAME, true)?;
        let ifindex = unsafe { libc::if_nametoindex(c"wlan0".as_ptr()) };
        if ifindex == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut ctl = Control::open(ifindex)?;
        let eapol = Eapol::open(ifindex)?;
        // The address reads as zero until the firmware has finished
        // starting and handed over the one from the board's ID data.
        let mut mac = ifmac(IFNAME)?;
        for _ in 0..50 {
            if mac != [0; 6] {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
            mac = ifmac(IFNAME)?;
        }
        // At least the wildcard and one network by name: every radio takes that.
        let (caps, max_scan_ssids) = ctl.describe();
        log!("wifi: up as {}; {caps}", nl80211::mac(&mac));
        Ok(Radio {
            ctl,
            eapol,
            ifindex,
            mac,
            max_scan_ssids,
            enabled: true,
            networks: Vec::new(),
            current: None,
            trying: None,
            prefer: None,
            phase: Phase::Idle,
            scanning: false,
            scan_waiters: Vec::new(),
            link: LINKS.load(std::sync::atomic::Ordering::SeqCst),
            backoff: MIN_BACKOFF,
            last_ip: None,
            ipv6: None,
            power_save: None,
        })
    }

    /// Runs until the interface goes away or comes back as another, or the driver's been
    /// unloaded for a suspend that's over now: bcmdhd, on rex,
    /// probes its chip afresh on every wake, and the interface that comes of it is a new one.
    /// Returns why, for the thread to start the radio again.
    fn run(mut self, requests: &Receiver<Request>) -> String {
        self.networks = networks();
        let mut checked = Instant::now();
        self.turn(settings::get(&keys::WIFI_ENABLED));
        if self.enabled {
            if !self.networks.is_empty() {
                log!("wifi: looking for {}", names(&self.networks));
            }
            self.search();
        }
        loop {
            while let Ok(r) = requests.try_recv() {
                if let Request::Sleep(done) = r {
                    return self.sleep(requests, done);
                }
                self.request(r);
            }
            self.tick();
            if checked.elapsed() >= CHECK_INTERFACE {
                checked = Instant::now();
                let now = unsafe { libc::if_nametoindex(c"wlan0".as_ptr()) };
                if now != self.ifindex {
                    let why = if now == 0 { format!("{IFNAME} went away") } else { format!("{IFNAME} came back as another interface") };
                    self.link_down();
                    return why;
                }
            }
            let mut fds = [
                libc::pollfd { fd: self.ctl.fd(), events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: self.eapol.fd, events: libc::POLLIN, revents: 0 },
            ];
            if unsafe { libc::poll(fds.as_mut_ptr(), 2, 250) } <= 0 {
                continue;
            }
            if fds[0].revents != 0 {
                match self.ctl.next(self.ifindex) {
                    Ok(events) => events.into_iter().for_each(|e| self.event(e)),
                    Err(e) => log!("wifi: events: {e}"),
                }
            }
            if fds[1].revents != 0 {
                while let Some((src, frame)) = self.eapol.recv() {
                    self.eapol_frame(src, &frame);
                }
            }
        }
    }

    fn ssid(&self) -> String {
        self.current.as_ref().map(Network::name).unwrap_or_default()
    }

    fn request(&mut self, r: Request) {
        match r {
            Request::Scan(tx) if !self.enabled => {
                let _ = tx.send(Err(io::Error::other("wifi is off")));
            }
            Request::Scan(tx) => {
                self.scan_waiters.push(tx);
                if !self.scanning {
                    if let Err(e) = self.trigger(&[]) {
                        for tx in self.scan_waiters.drain(..) {
                            let _ = tx.send(Err(io::Error::new(e.kind(), e.to_string())));
                        }
                    }
                }
            }
            Request::Join(network) => {
                log!("wifi: joining {}", network.name());
                self.turn(true);
                self.prefer = Some(network.ssid.clone());
                self.trying = Some(network);
                self.networks = with_trying(self.trying.as_ref(), networks());
                self.drop_link();
                self.current = None;
                self.backoff = MIN_BACKOFF;
                self.search();
            }
            Request::Reload => self.reload(),
            // Taken by the loop, before it gets here; and a wake that finds it awake.
            Request::Sleep(done) => {
                let _ = done.send(());
            }
            Request::Wake => {}
            Request::Lease(id, lease) if id == self.link => self.leased(lease),
            Request::Lease(..) => {}
            Request::Link(tx) => {
                let link = match &self.phase {
                    Phase::Up { bss, lease, .. } => {
                        let (signal_dbm, bitrate_kbps) = self.ctl.station(self.ifindex, &bss.bssid).unwrap_or((None, None));
                        Some(LinkDetails {
                            mac: mac(&self.mac),
                            freq_mhz: bss.freq,
                            signal_dbm: signal_dbm.or(bss.signal_dbm),
                            bitrate_kbps,
                            router: lease.as_ref().and_then(|l| l.router),
                            dns: lease.as_ref().map(|l| l.dns.clone()).unwrap_or_default(),
                        })
                    }
                    _ => None,
                };
                let _ = tx.send(link);
            }
            Request::Info(tx) => {
                let (caps, _) = self.ctl.describe();
                let mut text = format!("{IFNAME} {}: {}\n{caps}\n", mac(&self.mac), status());
                if let Some(why) = last_failure() {
                    text += &format!("{why}\n");
                }
                if !self.networks.is_empty() {
                    text += &format!("remembered: {}\n", names(&self.networks));
                }
                if let Phase::Up { bss, lease: Some(lease), .. } = &self.phase {
                    text += &format!(
                        "bssid {} on {} MHz, router {}, dns {}, {}\n",
                        mac(&bss.bssid),
                        bss.freq,
                        lease.router.map(|r| r.to_string()).unwrap_or("none".into()),
                        lease.dns.iter().map(|d| d.to_string()).collect::<Vec<_>>().join(" "),
                        if lease.fixed { "fixed address".to_owned() } else { format!("lease {}s", lease.duration.as_secs()) }
                    );
                    text += &match self.ctl.station(self.ifindex, &bss.bssid) {
                        Ok((signal, rate)) => format!(
                            "signal now {} dBm, sending at {}\n",
                            nl80211::signal(signal),
                            rate.map_or("?".to_owned(), |kbps| format!("{:.1} Mbit/s", kbps as f32 / 1000.0))
                        ),
                        Err(e) => format!("station: {e}\n"),
                    };
                }
                let _ = tx.send(text);
            }
        }
    }

    fn trigger(&mut self, ssids: &[&[u8]]) -> io::Result<()> {
        self.ctl.trigger_scan(self.ifindex, ssids)?;
        self.scanning = true;
        Ok(())
    }

    /// Leaves the network and unloads the driver for a sleep, says so with `done`, and waits
    /// for the wake, answering the requests it can meanwhile.
    fn sleep(mut self, requests: &Receiver<Request>, done: mpsc::Sender<()>) -> String {
        log!("wifi: off for the suspend");
        self.drop_link();
        self.link_down();
        set_status(Status::Off);
        drop(self);
        unload_driver();
        let _ = done.send(());
        loop {
            match requests.recv() {
                Ok(Request::Wake) | Err(_) => return "resumed".into(),
                Ok(Request::Scan(tx)) => {
                    let _ = tx.send(Err(io::Error::other("asleep")));
                }
                Ok(Request::Info(tx)) => {
                    let _ = tx.send("asleep\n".into());
                }
                Ok(Request::Link(tx)) => {
                    let _ = tx.send(None);
                }
                Ok(Request::Sleep(done)) => {
                    let _ = done.send(());
                }
                Ok(Request::Join(_) | Request::Reload | Request::Lease(..)) => {}
            }
        }
    }

    /// Takes in a change to the remembered networks: leaves the one joined
    /// if it was forgotten or its key changed, and looks for the others.
    fn reload(&mut self) {
        let was = self.enabled;
        self.turn(settings::get(&keys::WIFI_ENABLED));
        self.networks = with_trying(self.trying.as_ref(), networks());
        if !self.enabled {
            return;
        }
        if !was {
            self.backoff = MIN_BACKOFF;
            return self.search();
        }
        let gone = self.current.as_ref().is_some_and(|c| !self.networks.contains(c));
        if gone {
            log!("wifi: leaving {}: the network was forgotten, or its key changed", self.ssid());
            self.drop_link();
            self.current = None;
        }
        if gone || self.networks.is_empty() || matches!(self.phase, Phase::Idle | Phase::Waiting(_)) {
            self.search();
        }
    }

    /// The network being joined didn't work out, if there was one: back to the
    /// remembered networks.
    fn join_failed(&mut self, why: &str) {
        let Some(network) = self.trying.take() else { return };
        log!("wifi: couldn't join {}: {why}", network.name());
        set_last_failure(Some(format!("Couldn't join {}: {why}", network.name())));
        self.prefer = None;
        self.networks = networks();
        if self.current.as_ref() == Some(&network) {
            self.current = None;
        }
    }

    /// Turns the radio on or off, if it isn't already. Off, it has left its
    /// network and looks for none; [`Self::search`] brings it back.
    fn turn(&mut self, on: bool) {
        if on != self.enabled {
            log!("wifi: turning {}", if on { "on" } else { "off" });
        }
        if !on {
            self.drop_link();
            self.current = None;
            self.phase = Phase::Idle;
            set_status(Status::Off);
        }
        if on != self.enabled
            && let Err(e) = net::set_up(IFNAME, on)
        {
            log!("wifi: {e}");
        }
        self.enabled = on;
    }

    /// Scans for the remembered networks.
    fn search(&mut self) {
        if !self.enabled {
            return;
        }
        if self.networks.is_empty() {
            self.phase = Phase::Idle;
            set_status(Status::Idle);
            return;
        }
        set_status(Status::Searching(names(&self.networks)));
        // By name too, to find hidden ones: the one asked for first, and as
        // many as the radio probes for besides the wildcard.
        let mut ssids: Vec<Vec<u8>> = self.networks.iter().map(|n| n.ssid.clone()).collect();
        ssids.sort_by_key(|s| self.prefer.as_ref() != Some(s));
        ssids.truncate(self.max_scan_ssids - 1);
        let ssids: Vec<&[u8]> = ssids.iter().map(Vec::as_slice).collect();
        match self.trigger(&ssids) {
            Ok(()) => self.phase = Phase::Searching,
            // Busy: a scan is already running (one the shell asked for);
            // its results will do.
            Err(e) if e.raw_os_error() == Some(libc::EBUSY) => self.phase = Phase::Searching,
            Err(e) => {
                log!("wifi: scan: {e}");
                self.retry_later();
            }
        }
    }

    fn retry_later(&mut self) {
        self.phase = Phase::Waiting(Instant::now() + self.backoff);
        self.backoff = (self.backoff * 2).min(MAX_BACKOFF);
        if !self.networks.is_empty() {
            set_status(Status::Searching(names(&self.networks)));
        }
    }

    /// Leaves the current network, if any, and forgets its address.
    fn drop_link(&mut self) {
        if matches!(self.phase, Phase::Associating { .. } | Phase::Up { .. }) {
            let _ = self.ctl.disconnect(self.ifindex, 3); // deauth: leaving
            self.link_down();
        }
    }

    /// No more lease for the link, and no address on it.
    fn link_down(&mut self) {
        LINK.send_replace(None);
        net::resolver::lease(&[]);
        if let Err(e) = net::clear_address(IFNAME) {
            log!("wifi: clearing address: {e}");
        }
        // A fixed IPv6 address is this network's, not the next one's.
        if let Some(Ipv6Setting { address: Some(a), router }) = self.ipv6.take() {
            if let Some(router) = router {
                let _ = net::remove_ipv6_default_route(IFNAME, router);
            }
            let _ = net::remove_ipv6_address(IFNAME, a.ip, a.prefix);
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        match &self.phase {
            Phase::Waiting(at) if now >= *at => self.search(),
            Phase::Associating { since, hs, .. } if now - *since > HANDSHAKE_TIMEOUT => {
                let open = hs.is_none();
                log!("wifi: no {} within {}s", if open { "association" } else { "handshake" }, HANDSHAKE_TIMEOUT.as_secs());
                self.join_failed(if open { "the network didn't answer" } else { "wrong passphrase?" });
                self.drop_link();
                self.retry_later();
            }
            _ => {}
        }
        // Power saving holds frames for the AP's beacons, adding up to a
        // couple of beacon intervals to every reply; off while anyone needs
        // answers quickly.
        let save = !power::low_latency();
        if matches!(self.phase, Phase::Up { .. }) && self.power_save.unwrap_or(true) != save {
            match self.ctl.set_power_save(self.ifindex, save) {
                Ok(()) => log!("wifi: power saving {}", if save { "on" } else { "off" }),
                Err(e) => log!("wifi: power saving: {e}"),
            }
            // Failed too: not again every tick.
            self.power_save = Some(save);
        }
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::ScanDone | Event::ScanAborted => {
                self.scanning = false;
                let results = match event {
                    Event::ScanDone => self.ctl.scan_results(self.ifindex),
                    _ => Err(io::Error::other("scan aborted")),
                };
                for tx in self.scan_waiters.drain(..) {
                    let _ = tx.send(results.as_ref().map(Clone::clone).map_err(|e| io::Error::new(e.kind(), e.to_string())));
                }
                if matches!(self.phase, Phase::Searching) {
                    match results {
                        Ok(found) => self.choose(found),
                        Err(e) => {
                            log!("wifi: {e}");
                            self.retry_later();
                        }
                    }
                }
            }
            Event::Connect { status, bssid, timed_out, request_rsn } => {
                if status == 0 {
                    log!("wifi: associated with {}", bssid.as_ref().map(mac).unwrap_or_default());
                    // Message 2 has to carry the element the request did.
                    if let (Some(rsn), Phase::Associating { hs: Some(hs), .. }) = (request_rsn, &mut self.phase)
                        && hs.use_station_element(rsn.clone())
                    {
                        log!("wifi: the association request's RSN element was the driver's: {}", rsn.iter().map(|b| format!("{b:02x}")).collect::<String>());
                    }
                    if matches!(self.phase, Phase::Associating { hs: None, .. }) {
                        self.secured("associated with an open network");
                    }
                } else if matches!(self.phase, Phase::Associating { .. }) {
                    log!("wifi: association refused (status {status}{})", if timed_out { ", timed out" } else { "" });
                    self.join_failed("the network refused");
                    self.phase = Phase::Idle;
                    self.retry_later();
                }
            }
            Event::Disconnect { reason, by_ap } => {
                if matches!(self.phase, Phase::Associating { .. } | Phase::Up { .. }) {
                    log!("wifi: disconnected (reason {reason}{})", if by_ap { ", by the AP" } else { "" });
                    // The AP turns away a wrong key by giving up on the handshake.
                    match self.phase {
                        Phase::Associating { hs: Some(_), .. } => self.join_failed("wrong passphrase?"),
                        Phase::Associating { hs: None, .. } => self.join_failed("the network refused"),
                        _ => {}
                    }
                    self.link_down();
                    self.backoff = MIN_BACKOFF;
                    self.retry_later();
                }
            }
            Event::Other(_) => {}
        }
    }

    /// Picks the AP to join, of a remembered network and one dwindle can
    /// join: of the network asked for last if it's there, else the
    /// strongest. Then connects.
    fn choose(&mut self, found: Vec<Bss>) {
        if self.networks.is_empty() {
            return self.search();
        }
        let candidates: Vec<(&Bss, &Network)> =
            found.iter().filter_map(|b| Some((b, self.networks.iter().find(|n| n.ssid == b.ssid())?))).collect();
        // A network with a key needs WPA2-PSK with CCMP; one remembered as open needs an AP with
        // no privacy at all.
        let joinable = |b: &Bss, n: &Network| match n.pmk {
            Some(_) => b.ie(48).and_then(Rsn::parse).is_some_and(|r| r.supported()),
            None => !b.privacy(),
        };
        let usable = candidates
            .iter()
            .filter(|(b, n)| joinable(b, n))
            .max_by_key(|(b, n)| (self.prefer.as_ref() == Some(&n.ssid), b.signal_dbm));
        let Some((bss, network)) = usable.map(|(b, n)| ((*b).clone(), (*n).clone())) else {
            let seen_trying = candidates.iter().any(|(_, n)| self.trying.as_ref().is_some_and(|t| t.ssid == n.ssid));
            let open = self.trying.as_ref().is_some_and(|t| t.pmk.is_none());
            let why = match (seen_trying, open) {
                (false, _) => "not in range",
                (true, false) => "not a WPA2-PSK network",
                (true, true) => "not an open network",
            };
            let names_seen: Vec<Network> = candidates.iter().map(|(_, n)| (*n).clone()).collect();
            let empty = candidates.is_empty();
            self.join_failed(why);
            if empty {
                log!("wifi: none of {} in range", names(&self.networks));
            } else {
                log!("wifi: {} found, but not as remembered: WPA2-PSK with CCMP, or open", names(&names_seen));
            }
            self.retry_later();
            return;
        };
        self.current = Some(network.clone());
        let Some(pmk) = network.pmk else {
            log!("wifi: connecting to {}, open ({}, {} MHz, {} dBm)", network.name(), mac(&bss.bssid), bss.freq, nl80211::signal(bss.signal_dbm));
            set_status(Status::Connecting(network.name()));
            match self.ctl.connect_open(self.ifindex, &bss) {
                Ok(()) => self.phase = Phase::Associating { bss, hs: None, since: Instant::now() },
                Err(e) => {
                    log!("wifi: connect: {e}");
                    self.retry_later();
                }
            }
            return;
        };
        let ap_rsn = Rsn::parse(bss.ie(48).unwrap()).unwrap();
        let our_ie = Rsn::station_element(ap_rsn.group);
        let mut snonce = [0u8; 32];
        if let Err(e) = rng::read_urandom(&mut snonce) {
            log!("wifi: nonce: {e}");
            self.retry_later();
            return;
        }
        let group = ap_rsn.group;
        let hs = Handshake::new(pmk, bss.bssid, self.mac, our_ie.clone(), ap_rsn, snonce);
        log!("wifi: connecting to {} ({}, {} MHz, {} dBm)", network.name(), mac(&bss.bssid), bss.freq, nl80211::signal(bss.signal_dbm));
        set_status(Status::Connecting(network.name()));
        match self.ctl.connect(self.ifindex, &bss, CIPHER_CCMP, group, &our_ie) {
            Ok(()) => self.phase = Phase::Associating { bss, hs: Some(hs), since: Instant::now() },
            Err(e) => {
                log!("wifi: connect: {e}");
                self.retry_later();
            }
        }
    }

    fn eapol_frame(&mut self, src: [u8; 6], frame: &[u8]) {
        let (bss, hs) = match &mut self.phase {
            Phase::Associating { bss, hs: Some(hs), .. } | Phase::Up { bss, hs: Some(hs), .. } if bss.bssid == src => (bss, hs),
            _ => return,
        };
        let group = Rsn::parse(bss.ie(48).unwrap_or_default()).map(|r| r.group).unwrap_or(CIPHER_CCMP);
        match hs.handle(frame) {
            Step::Reply(reply) => {
                if matches!(self.phase, Phase::Up { .. }) {
                    log!("wifi: the AP started a new handshake");
                }
                if let Err(e) = self.eapol.send(&src, &reply) {
                    log!("wifi: eapol send: {e}");
                }
            }
            Step::Complete { reply, tk, gtk } => {
                if let Err(e) = self.eapol.send(&src, &reply) {
                    log!("wifi: eapol send: {e}");
                }
                let installed = self
                    .ctl
                    .new_key(self.ifindex, Some(&src), 0, CIPHER_CCMP, &tk, None)
                    .and_then(|()| self.ctl.new_key(self.ifindex, None, gtk.idx, group, &gtk.key, Some(&gtk.rsc)));
                if let Err(e) = installed {
                    log!("wifi: installing keys: {e}");
                    self.drop_link();
                    self.retry_later();
                    return;
                }
                self.secured("handshake done, keys installed");
            }
            Step::Rekey { reply, gtk } => {
                if let Err(e) = self.eapol.send(&src, &reply) {
                    log!("wifi: eapol send: {e}");
                }
                match self.ctl.new_key(self.ifindex, None, gtk.idx, group, &gtk.key, Some(&gtk.rsc)) {
                    Ok(()) => log!("wifi: group key {} renewed", gtk.idx),
                    Err(e) => log!("wifi: group key: {e}"),
                }
            }
            Step::Replayed { counter, last } => log!("wifi: eapol: message 3 replayed (counter {counter}, last {last})"),
            Step::Ignore(why) => log!("wifi: eapol: {why}"),
        }
    }

    /// The link is secured, by a handshake (`how`), or on an open network by associating. A
    /// first time puts it up, and asks for an address.
    fn secured(&mut self, how: &str) {
        let (phase, new_link) = std::mem::replace(&mut self.phase, Phase::Idle).secured();
        self.phase = phase;
        if new_link {
            log!("wifi: {how}; asking for an address");
            self.power_save = None;
            self.link = LINKS.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            let ssid = self.current.as_ref().map(|n| n.ssid.clone()).unwrap_or_default();
            LINK.send_replace(Some(Link { id: self.link, mac: self.mac, previous: self.last_ip, ssid }));
        } else {
            log!("wifi: {how}, again");
        }
    }

    /// Takes in a lease from [`keep_leases`]: the first for the link puts
    /// it up, later ones may move its address.
    fn leased(&mut self, result: io::Result<Lease>) {
        let Phase::Up { bss, lease: held, .. } = &self.phase else { return };
        let signal_dbm = bss.signal_dbm;
        let before = held.as_ref().map(|l| l.ip);
        let addressing = |l: &Lease| (l.ip, l.mask, l.router, l.dns.clone());
        let was = held.as_ref().map(addressing);
        let lease = match result {
            Ok(lease) => lease,
            Err(e) => {
                log!("wifi: dhcp: {e}");
                self.join_failed("no address from DHCP");
                self.drop_link();
                return self.retry_later();
            }
        };
        let changed = was.as_ref() != Some(&addressing(&lease));
        if before.is_some_and(|ip| ip != lease.ip) {
            log!("wifi: address changed from {} to {}", before.unwrap(), lease.ip);
        }
        if was.is_some() && changed {
            // Taking the address away takes its routes too, for the new ones.
            let _ = net::clear_address(IFNAME);
        }
        if changed {
            if let Err(e) = self.apply(&lease) {
                log!("wifi: configuring {}: {e}", lease.ip);
            }
            log!(
                "wifi: up at {}/{} via {}, {}",
                lease.ip,
                lease.mask,
                lease.router.map(|r| r.to_string()).unwrap_or("nothing".into()),
                if lease.fixed { "fixed".to_owned() } else { format!("leased for {}s", lease.duration.as_secs()) }
            );
            set_status(Status::Connected { ssid: self.ssid(), ip: lease.ip, signal_dbm });
        }
        if before.is_none() {
            if let Some(network) = self.trying.take() {
                let name = settings::name(&network.ssid);
                // As a network with a key or an open one, and no longer as the other.
                let saved = settings::write(|tx| match network.pmk {
                    Some(pmk) => {
                        tx.set_at(&keys::WIFI_PMK, &[&name], Some(pmk));
                        tx.reset(&format!("{NETWORKS}/{name}/open"));
                    }
                    None => {
                        tx.set_at(&keys::WIFI_OPEN, &[&name], true);
                        tx.reset(&format!("{NETWORKS}/{name}/pmk"));
                    }
                });
                if let Err(e) = saved {
                    log!("wifi: remembering {}: {e}", network.name());
                }
                self.networks = networks();
            }
            self.backoff = MIN_BACKOFF;
            if self.prefer.as_ref() == self.current.as_ref().map(|n| &n.ssid) {
                self.prefer = None;
            }
        }
        self.last_ip = Some(lease.ip);
        if let Phase::Up { lease: held, .. } = &mut self.phase {
            *held = Some(lease);
        }
        self.address_ipv6();
    }

    /// Puts the network's IPv6 addressing on the interface, if it's changed: its fixed address
    /// and router, with the router's advertisements ignored, or else SLAAC, as the kernel does
    /// it. Nothing, without IPv6.
    fn address_ipv6(&mut self) {
        if !net::ipv6() {
            return;
        }
        let want = Ipv6Setting::of(&settings::name(self.current.as_ref().map_or(&[][..], |n| &n.ssid)));
        if self.ipv6.as_ref() == Some(&want) {
            return;
        }
        let say = |what: &str, result: io::Result<()>| {
            if let Err(e) = result {
                log!("wifi: {what}: {e}");
            }
        };
        if let Some(Ipv6Setting { address: Some(a), router }) = &self.ipv6 {
            if let Some(router) = router {
                say("taking the IPv6 router away", net::remove_ipv6_default_route(IFNAME, *router));
            }
            say("taking the IPv6 address away", net::remove_ipv6_address(IFNAME, a.ip, a.prefix));
        }
        let advertised = if want.address.is_some() { "0" } else { "1" };
        say("router advertisements", net::set_ipv6_conf(IFNAME, "accept_ra", advertised));
        say("SLAAC", net::set_ipv6_conf(IFNAME, "autoconf", advertised));
        match &want {
            Ipv6Setting { address: Some(a), router } => {
                // Addresses from the advertisements stay until they expire otherwise.
                for (ip, prefix) in net::ipv6_autoconfigured(IFNAME) {
                    say("taking a SLAAC address away", net::remove_ipv6_address(IFNAME, ip, prefix));
                }
                for gateway in net::ipv6_routers(IFNAME) {
                    say("taking an advertised router away", net::remove_ipv6_default_route(IFNAME, gateway));
                }
                say("a fixed IPv6 address", net::add_ipv6_address(IFNAME, a.ip, a.prefix));
                if let Some(router) = router {
                    say("the IPv6 router", net::add_ipv6_default_route(IFNAME, *router));
                }
                log!("wifi: IPv6 at {}/{} via {}", a.ip, a.prefix, router.map_or("nothing".to_owned(), |r| r.to_string()));
            }
            _ if self.ipv6.is_some() => {
                // Rather than wait minutes for the router's next advertisement: IPv6 starting
                // again on the interface solicits one at once.
                say("IPv6 off", net::set_ipv6_conf(IFNAME, "disable_ipv6", "1"));
                say("IPv6 on", net::set_ipv6_conf(IFNAME, "disable_ipv6", "0"));
                log!("wifi: IPv6 by SLAAC");
            }
            _ => {}
        }
        self.ipv6 = Some(want);
    }

    fn apply(&self, lease: &Lease) -> io::Result<()> {
        net::configure(IFNAME, lease.ip, lease.mask)?;
        net::resolver::lease(&lease.dns);
        if let Some(router) = lease.router {
            net::add_default_route(IFNAME, router)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bss() -> Bss {
        Bss { bssid: [1; 6], freq: 2437, signal_dbm: Some(-40), capability: 0, ies: Vec::new(), associated: true, seen_ms_ago: 0 }
    }

    fn hs() -> Handshake {
        let ie = Rsn::station_element(CIPHER_CCMP);
        Handshake::new([0; 32], [1; 6], [2; 6], ie.clone(), Rsn::parse(&ie[2..]).unwrap(), [3; 32])
    }

    #[test]
    fn a_network_being_tried_replaces_a_remembered_one_of_its_name() {
        let net = |ssid: &str, key: u8| Network { ssid: ssid.as_bytes().to_vec(), pmk: Some([key; 32]) };
        let remembered = || vec![net("home", 1), net("work", 2)];
        assert!(with_trying(None, remembered()) == remembered());
        let tried = with_trying(Some(&net("home", 9)), remembered());
        assert!(tried == [net("home", 9), net("work", 2)], "the old key is out of the way, not gone");
        assert!(with_trying(Some(&net("cafe", 3)), remembered()) == [net("cafe", 3), net("home", 1), net("work", 2)]);
    }

    #[test]
    fn a_first_handshake_puts_the_link_up() {
        let (phase, new_link) = Phase::Associating { bss: bss(), hs: Some(hs()), since: Instant::now() }.secured();
        assert!(new_link);
        assert!(matches!(phase, Phase::Up { lease: None, .. }));
    }

    #[test]
    fn the_ap_renewing_keys_leaves_the_link_up_with_its_lease() {
        let lease = Lease {
            ip: Ipv4Addr::new(192, 168, 0, 64),
            mask: Ipv4Addr::new(255, 255, 255, 0),
            router: None,
            dns: Vec::new(),
            server: Ipv4Addr::new(192, 168, 0, 1),
            duration: Duration::from_secs(86400),
            fixed: false,
        };
        let (phase, new_link) = Phase::Up { bss: bss(), hs: Some(hs()), lease: Some(lease) }.secured();
        assert!(!new_link);
        assert!(matches!(phase, Phase::Up { lease: Some(_), .. }));
    }

    #[test]
    fn a_fixed_address_is_a_lease_that_never_runs_out_with_no_name_servers_of_its_own() {
        let ssid = b"Fixed test network";
        let name = settings::name(ssid);
        assert!(fixed(ssid).is_none());
        settings::write(|tx| {
            tx.set_at(&keys::WIFI_ADDRESS, &[&name], Some(settings::StaticAddress { ip: Ipv4Addr::new(192, 168, 0, 64), prefix: 24 }));
            tx.set_at(&keys::WIFI_ROUTER, &[&name], Some(Ipv4Addr::new(192, 168, 0, 1)));
        })
        .unwrap();
        let lease = fixed(ssid).unwrap();
        assert_eq!((lease.ip, lease.mask, lease.router), (Ipv4Addr::new(192, 168, 0, 64), Ipv4Addr::new(255, 255, 255, 0), Some(Ipv4Addr::new(192, 168, 0, 1))));
        assert!(lease.fixed && lease.dns.is_empty());
        // Not remembered without a key, and not complained about either.
        assert!(!networks().iter().any(|n| n.ssid == ssid));
        settings::write(|tx| tx.reset(&format!("{NETWORKS}/{name}"))).unwrap();
        assert!(fixed(ssid).is_none());
    }
}

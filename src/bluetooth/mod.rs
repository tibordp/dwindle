//! Bluetooth, on a board with a Broadcom controller on a UART: the controller powered, its
//! firmware loaded and its address set over the UART, then handed to the kernel's stack as an
//! HCI device, `hci0`, by attaching the HCI line discipline to the UART. The UART stays open
//! in PID 1 while Bluetooth is on: closing it takes the device away from the kernel again.

pub mod a2dp;
pub mod hci;
pub mod mgmt;
mod pairing;
pub mod sbc;
mod sdp;

pub use pairing::{Nearby, disconnect, forget, nearby, pair, paired_addresses, scan};

/// A device paired with, for Settings: its address, its name, and whether it's connected for
/// audio.
#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub address: [u8; 6],
    pub name: String,
    pub connected: bool,
}

pub fn devices() -> Vec<Device> {
    paired_devices().into_iter().map(|(address, name)| Device { address, name, connected: a2dp::is_connected(&address) }).collect()
}

/// Whether Bluetooth is on now.
pub fn is_on() -> bool {
    ON.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

/// Whether this board has Bluetooth.
pub fn present() -> bool {
    board::get().bluetooth.is_some()
}

/// Connects to the paired device at `address`, for audio.
pub fn connect(address: &[u8; 6]) -> io::Result<()> {
    device()?;
    a2dp::connect_sink(address).map_err(|e| match e.kind() {
        io::ErrorKind::HostUnreachable => io::Error::new(e.kind(), format!("{} didn't answer. Switch it on, or bring it nearer.", device_name(address))),
        _ => io::Error::new(e.kind(), format!("Couldn't connect to {}: {e}", device_name(address))),
    })
}

/// The devices paired with, as addresses and names, for sound to try.
pub fn paired_devices() -> Vec<([u8; 6], String)> {
    pairing::paired().into_iter().map(|p| (p.address, if p.name.is_empty() { hci::format_address(&p.address) } else { p.name })).collect()
}

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::sync::Mutex;
use std::thread::sleep;
use std::time::{Duration, Instant};

use crate::board::{self, Bluetooth};
use crate::changes::{self, Change};
use crate::log;
use crate::settings::{self, keys};

/// The UART's speed once the firmware runs. The controller starts at 115200, and the
/// firmware goes over at that.
const SPEED: u32 = 3_000_000;
/// The controller's speed as it starts.
const START_SPEED: u32 = 115_200;

/// The tty line discipline for HCI, and the ioctls of it and of the stack, as `_IOW` and
/// `_IOR` make them.
const N_HCI: libc::c_int = 15;
const HCIUARTSETPROTO: u32 = 0x4004_55c8;
const HCIUARTGETDEVICE: u32 = 0x8004_55ca;
const HCI_UART_H4: libc::c_ulong = 0;
const HCIDEVUP: u32 = 0x4004_48c9;
const HCIGETDEVINFO: u32 = 0x8004_48d3;
const AF_BLUETOOTH: libc::c_int = 31;
const BTPROTO_HCI: libc::c_int = 1;

/// Bluetooth while it's on: the UART, which the kernel's line discipline has, the HCI device
/// the kernel made for it, and the controller's name and versions.
struct On {
    _port: File,
    device: u16,
    controller: String,
}

static ON: Mutex<Option<On>> = Mutex::new(None);

fn board() -> io::Result<&'static Bluetooth> {
    board::get().bluetooth.as_ref().ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "this Dwindle has no Bluetooth"))
}

fn at(path: &str) -> impl FnOnce(io::Error) -> io::Error + '_ {
    move |e| io::Error::new(e.kind(), format!("{path}: {e}"))
}

/// Turns Bluetooth on, if it isn't, and gives the controller's name, versions and address.
pub fn on() -> io::Result<String> {
    let board = board()?;
    let mut on = ON.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(on) = &*on {
        return Ok(describe(on));
    }
    static STEP: std::sync::Once = std::sync::Once::new();
    STEP.call_once(|| crate::power::add_shared_step("bluetooth", std::sync::Arc::new(Sleep)));
    let hcd = fs::read(board.firmware).map_err(at(board.firmware))?;
    let firmware = hci::firmware(&hcd).ok_or_else(|| io::Error::other(format!("{}: cut off", board.firmware)))?;
    let address = fs::read_to_string(board.address).ok().and_then(|a| hci::address(&a));
    if address.is_none() {
        log!("bluetooth: no address in {}; the controller keeps its own", board.address);
    }
    // Off first, so the controller starts from its ROM, in any state it was left in.
    power(board, false)?;
    sleep(Duration::from_millis(20));
    power(board, true)?;
    sleep(Duration::from_millis(200));
    // Before the UART is opened: see `Bluetooth::uart_switch`.
    switch_uart(board, true)?;
    match bring_up(board, &firmware, address) {
        Ok(up) => {
            let text = describe(&up);
            log!("bluetooth: on, {}", text.trim_end());
            *on = Some(up);
            changes::notify(Change::Bluetooth);
            a2dp::listen();
            let calling = std::thread::Builder::new().name("bluetooth calls".into()).spawn(call_paired);
            if let Err(e) = calling {
                log!("bluetooth: {e}");
            }
            Ok(text)
        }
        // The UART is closed by now.
        Err(e) => {
            let _ = switch_uart(board, false);
            let _ = power(board, false);
            Err(e)
        }
    }
}

/// Turns Bluetooth off: the kernel's device goes, and the controller is powered off.
pub fn off() -> io::Result<()> {
    turn_off()?;
    log!("bluetooth: off");
    changes::notify(Change::Bluetooth);
    changes::notify(Change::Sound);
    Ok(())
}

/// How long to keep calling paired devices that don't answer, as Bluetooth comes on: headphones
/// that had a link to the Dwindle when it went down, as on a reboot, hold on to it for half a
/// minute or so, and don't answer until they let go.
const CALLING: Duration = Duration::from_secs(40);

/// Calls the paired devices, as Bluetooth comes on, until one connects for audio, none is left
/// that might answer, or [`CALLING`] is up. Headphones switched on later connect themselves.
fn call_paired() {
    let end = std::time::Instant::now() + CALLING;
    loop {
        let mut unanswered = false;
        for (address, name) in paired_devices() {
            if a2dp::is_connected(&address) || device().is_err() {
                return;
            }
            match a2dp::connect_sink(&address) {
                Ok(()) => return,
                Err(e) if e.kind() == io::ErrorKind::HostUnreachable => unanswered = true,
                Err(e) => log!("bluetooth: calling {name}: {e}"),
            }
        }
        if !unanswered || std::time::Instant::now() > end || a2dp::connected().is_some() {
            return;
        }
        sleep(Duration::from_secs(2));
    }
}

/// Bluetooth as the setting has it, from boot on: on now if it's on, and on or off whenever
/// it changes.
pub fn start() {
    if board::get().bluetooth.is_none() {
        return;
    }
    settings::watch("/bluetooth", || {
        let wanted = settings::get(&keys::BLUETOOTH_ENABLED);
        let is = ON.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        if wanted != is {
            let _ = std::thread::Builder::new().name("bluetooth".into()).spawn(move || apply(wanted));
        }
    });
    if settings::get(&keys::BLUETOOTH_ENABLED) {
        let _ = std::thread::Builder::new().name("bluetooth".into()).spawn(|| apply(true));
    }
}

fn apply(on_: bool) {
    let result = if on_ { on().map(drop) } else { off() };
    if let Err(e) = result {
        log!("bluetooth: {e}");
    }
}

/// Turns Bluetooth on or off, now and across reboots.
pub fn set_enabled(enabled: bool) -> io::Result<String> {
    board()?;
    settings::set(&keys::BLUETOOTH_ENABLED, enabled);
    if enabled { on() } else { off().map(|()| String::new()) }
}

/// The name of a device paired with, or its address.
pub fn device_name(address: &[u8; 6]) -> String {
    paired_devices().into_iter().find(|(a, _)| a == address).map_or_else(|| hci::format_address(address), |(_, name)| name)
}

/// Why there's nowhere for sound to go, if there isn't.
pub fn audio_unavailable() -> Option<String> {
    if board().is_err() {
        return Some("This Dwindle has no Bluetooth, the only way it has to play sound.".into());
    }
    if device().is_err() {
        return Some("Bluetooth is off. Turn it on in Settings, then switch on your headphones.".into());
    }
    if a2dp::connected().is_none() {
        return Some(if paired_devices().is_empty() {
            "No headphones are paired. Pair them in Settings, under Bluetooth.".into()
        } else {
            "No headphones are connected. Switch yours on, and they'll connect.".into()
        });
    }
    None
}

/// Whether Bluetooth was on, and turned off.
fn turn_off() -> io::Result<bool> {
    let board = board()?;
    let mut on = ON.lock().unwrap_or_else(|e| e.into_inner());
    // Closing the UART detaches the line discipline, which removes the device. Closed before
    // the UART's switch goes back: see `Bluetooth::uart_switch`.
    let was = on.take().is_some();
    switch_uart(board, false)?;
    power(board, false)?;
    Ok(was)
}

/// Bluetooth turned off for each suspend and on again after, if it was on. Kept on, the
/// controller would go on drawing current all the while; turned on again, it's back in
/// under a second, after the wake rather than in its way.
struct Sleep;

/// Bluetooth was on when the system suspended.
static ON_AFTER_WAKE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl crate::power::Step for Sleep {
    fn sleep(&self) {}

    fn wake(&self) {}

    fn suspending(&self) {
        match turn_off() {
            Ok(true) => {
                ON_AFTER_WAKE.store(true, std::sync::atomic::Ordering::SeqCst);
                log!("bluetooth: off for the suspend");
            }
            Ok(false) => {}
            Err(e) => log!("bluetooth: turning off for the suspend: {e}"),
        }
    }

    fn resumed(&self) {
        if ON_AFTER_WAKE.swap(false, std::sync::atomic::Ordering::SeqCst) {
            let started = std::thread::Builder::new().name("bluetooth".into()).spawn(|| {
                if let Err(e) = on() {
                    log!("bluetooth: on again after the wake: {e}");
                }
            });
            if let Err(e) = started {
                log!("bluetooth: on again after the wake: {e}");
            }
        }
    }
}

/// Whether Bluetooth is on, the controller's name, versions and address if it is, and the
/// devices paired with.
pub fn status() -> io::Result<String> {
    board()?;
    let on = ON.lock().unwrap_or_else(|e| e.into_inner());
    let connected = a2dp::connected().map_or(String::new(), |name| format!("connected for audio: {name}\n"));
    Ok(on.as_ref().map_or_else(|| "off\n".to_owned(), describe) + &connected + &pairing::paired_lines())
}

/// Plays the WAV file at `path`, or a test tone of 5 s, to the headphones connected.
pub fn play(path: Option<&str>) -> io::Result<String> {
    device()?;
    match path {
        Some(path) => a2dp::play(a2dp::Wav::parse(fs::read(path).map_err(at(path))?).map_err(|e| io::Error::new(e.kind(), format!("{path}: {e}")))?),
        None => a2dp::play(a2dp::Tone::new(Duration::from_secs(5))),
    }
}

/// The kernel's HCI device, while Bluetooth is on.
fn device() -> io::Result<u16> {
    board()?;
    let on = ON.lock().unwrap_or_else(|e| e.into_inner());
    on.as_ref().map(|on| on.device).ok_or_else(|| io::Error::other("Bluetooth is off; bluetooth on turns it on"))
}

fn power(board: &Bluetooth, on: bool) -> io::Result<()> {
    fs::write(board.power, if on { "1" } else { "0" }).map_err(at(board.power))
}

fn switch_uart(board: &Bluetooth, on: bool) -> io::Result<()> {
    fs::write(board.uart_switch, if on { "1" } else { "0" }).map_err(at(board.uart_switch))
}

/// The controller's firmware loaded and running, its address set, and the UART at full
/// speed, then given to the kernel.
fn bring_up(board: &Bluetooth, firmware: &[(u16, &[u8])], address: Option<[u8; 6]>) -> io::Result<On> {
    let mut port = OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK).open(board.uart).map_err(at(board.uart))?;
    raw(&port)?;
    speed(board, &port, START_SPEED)?;
    log!("bluetooth: {} open; resetting the controller", board.uart);
    hci::command(&mut port, hci::RESET, &[])?;
    // The firmware goes over at full speed too.
    faster(board, &mut port)?;
    log!("bluetooth: the controller answered; loading its firmware at {SPEED} baud");

    let started = Instant::now();
    hci::command(&mut port, hci::BCM_DOWNLOAD_MINIDRIVER, &[])?;
    sleep(Duration::from_millis(50));
    for &(opcode, params) in firmware {
        hci::command(&mut port, opcode, params)?;
    }
    // The controller restarts into the firmware, at its starting speed again.
    sleep(Duration::from_millis(250));
    log!("bluetooth: firmware loaded in {:.2}s, {} commands", started.elapsed().as_secs_f32(), firmware.len());
    speed(board, &port, START_SPEED)?;
    unsafe { libc::tcflush(port.as_raw_fd(), libc::TCIFLUSH) };
    hci::command(&mut port, hci::RESET, &[])?;
    if let Some(address) = address {
        hci::command(&mut port, hci::BCM_WRITE_ADDRESS, &address)?;
    }
    faster(board, &mut port)?;
    // Asked at the new speed, which shows the change took.
    let version = hci::command(&mut port, hci::READ_LOCAL_VERSION, &[])?;
    let name = hci::command(&mut port, hci::READ_LOCAL_NAME, &[])?;
    let controller = controller(&version, &name);

    log!("bluetooth: {controller}; giving it to the kernel");
    let fd = port.as_raw_fd();
    check(unsafe { libc::ioctl(fd, libc::TIOCSETD as _, &N_HCI) }, "attaching the HCI line discipline")?;
    check(unsafe { libc::ioctl(fd, HCIUARTSETPROTO as _, HCI_UART_H4) }, "setting the HCI protocol")?;
    let device = check(unsafe { libc::ioctl(fd, HCIUARTGETDEVICE as _, 0) }, "finding the HCI device")? as u16;
    up(device)?;
    pairing::set_up(device)?;
    Ok(On { _port: port, device, controller })
}

/// The controller and the UART both at [`SPEED`].
fn faster(board: &Bluetooth, port: &mut File) -> io::Result<()> {
    let mut params = [0; 6];
    params[2..].copy_from_slice(&SPEED.to_le_bytes());
    hci::command(port, hci::BCM_UART_SPEED, &params)?;
    speed(board, port, SPEED)?;
    sleep(Duration::from_millis(20));
    Ok(())
}

/// Exercises the link to the controller through the kernel for `time`: names of 248 bytes
/// written to the controller and each read back, which checks every byte both ways. The
/// controller's own name is put back after.
pub fn test(time: Duration) -> io::Result<String> {
    let device = device()?;
    let mut socket = File::from(raw_socket(device)?);
    let own = hci::socket_command(&mut socket, hci::READ_LOCAL_NAME, &[])?;
    let own: Vec<u8> = own.get(1..).unwrap_or_default().to_vec();

    let (mut rounds, mut different, mut unanswered) = (0u32, 0u32, 0u32);
    let mut seed = (clock_nanos() | 1) as u32;
    let started = Instant::now();
    while started.elapsed() < time && unanswered < 5 {
        let mut name = [0u8; 248];
        for byte in &mut name[..247] {
            // xorshift, printable.
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            *byte = b' ' + (seed % 95) as u8;
        }
        let back = hci::socket_command(&mut socket, hci::WRITE_LOCAL_NAME, &name).and_then(|_| hci::socket_command(&mut socket, hci::READ_LOCAL_NAME, &[]));
        match back {
            Ok(back) if back.get(1..249) == Some(&name[..]) => {}
            Ok(_) => different += 1,
            Err(e) if e.kind() == io::ErrorKind::TimedOut => unanswered += 1,
            Err(e) => return Err(e),
        }
        rounds += 1;
    }
    let took = started.elapsed().as_secs_f64();
    if own.len() == 248 {
        hci::socket_command(&mut socket, hci::WRITE_LOCAL_NAME, &own)?;
    }
    let text = format!(
        "{rounds} names written and read back in {took:.1}s: {:.0} a second, {:.1} KB/s each way; {different} came back different, {unanswered} unanswered\n",
        f64::from(rounds) / took,
        f64::from(rounds) * 248.0 / took / 1000.0,
    );
    log!("bluetooth: test: {}", text.trim_end());
    Ok(text)
}

fn clock_nanos() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64)
}

/// An HCI socket on `device` that sends commands and gets the events that complete them,
/// beside the kernel, which goes on handling the device as before.
fn raw_socket(device: u16) -> io::Result<OwnedFd> {
    const HCI_CHANNEL_RAW: u16 = 0;
    const SOL_HCI: libc::c_int = 0;
    const HCI_FILTER: libc::c_int = 2;
    let socket = socket()?;
    let mut address = [0u8; 6];
    address[..2].copy_from_slice(&(AF_BLUETOOTH as u16).to_ne_bytes());
    address[2..4].copy_from_slice(&device.to_ne_bytes());
    address[4..].copy_from_slice(&HCI_CHANNEL_RAW.to_ne_bytes());
    check(unsafe { libc::bind(socket.as_raw_fd(), address.as_ptr().cast(), address.len() as libc::socklen_t) }, "binding an HCI socket")?;
    // struct hci_ufilter: the packet types, then the events, as bit masks; any opcode.
    let mut filter = [0u8; 16];
    filter[..4].copy_from_slice(&(1u32 << 4).to_ne_bytes());
    filter[4..8].copy_from_slice(&((1u32 << 0x0e) | (1u32 << 0x0f)).to_ne_bytes());
    check(unsafe { libc::setsockopt(socket.as_raw_fd(), SOL_HCI, HCI_FILTER, filter.as_ptr().cast(), filter.len() as libc::socklen_t) }, "filtering an HCI socket")?;
    Ok(socket)
}

/// The controller's name and versions, from the return parameters of Read Local Version
/// Information and Read Local Name.
fn controller(version: &[u8], name: &[u8]) -> String {
    let name = name.get(1..).unwrap_or_default();
    let name = String::from_utf8_lossy(&name[..name.iter().position(|b| *b == 0).unwrap_or(name.len())]).into_owned();
    let Some(&[_, hci, _, _, _, m0, m1, s0, s1]) = version.get(..9) else {
        return name;
    };
    let bluetooth = match hci {
        6 => "4.0",
        7 => "4.1",
        8 => "4.2",
        9 => "5.0",
        10 => "5.1",
        11 => "5.2",
        _ => "?",
    };
    let maker = match u16::from_le_bytes([m0, m1]) {
        15 => "Broadcom".to_owned(),
        other => format!("manufacturer {other}"),
    };
    format!("{name}, Bluetooth {bluetooth}, {maker}, subversion {:#06x}", u16::from_le_bytes([s0, s1]))
}

/// How Bluetooth is, for `bluetooth`: the device, its address as the kernel has it, whether
/// it's up, and the controller.
fn describe(on: &On) -> String {
    // The device's flags: up, and answering pages, from devices that may connect.
    const HCI_UP: u32 = 1 << 0;
    const HCI_PSCAN: u32 = 1 << 3;
    let (address, up) = match info(on.device) {
        Ok((address, flags)) => (
            hci::format_address(&address),
            match (flags & HCI_UP != 0, flags & HCI_PSCAN != 0) {
                (true, true) => "up, connectable",
                (true, false) => "up",
                (false, _) => "down",
            },
        ),
        Err(e) => (format!("({e})"), "?"),
    };
    format!("hci{} {address}, {up}, {}, UART at {SPEED} baud\n", on.device, on.controller)
}

fn socket() -> io::Result<OwnedFd> {
    let fd = check(unsafe { libc::socket(AF_BLUETOOTH, libc::SOCK_RAW | libc::SOCK_CLOEXEC, BTPROTO_HCI) }, "opening an HCI socket")?;
    Ok(unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
}

/// The device powered up in the kernel, which starts talking to the controller: the stack
/// powers a new device up by itself, and then down again after 2 s unless asked to stay.
fn up(device: u16) -> io::Result<()> {
    let socket = socket()?;
    if unsafe { libc::ioctl(socket.as_raw_fd(), HCIDEVUP as _, libc::c_ulong::from(device)) } < 0 {
        let e = io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::EALREADY) {
            return Err(io::Error::new(e.kind(), format!("powering hci{device} up: {e}")));
        }
    }
    Ok(())
}

/// The device's address and whether it's up, as the kernel has them: `struct hci_dev_info`,
/// whose id comes first, its name of 8 bytes, the address and then the flags.
fn info(device: u16) -> io::Result<([u8; 6], u32)> {
    let socket = socket()?;
    let mut buffer = [0u8; 128];
    buffer[..2].copy_from_slice(&device.to_ne_bytes());
    check(unsafe { libc::ioctl(socket.as_raw_fd(), HCIGETDEVINFO as _, buffer.as_mut_ptr()) }, "reading the HCI device")?;
    let address = buffer[10..16].try_into().unwrap();
    Ok((address, u32::from_ne_bytes(buffer[16..20].try_into().unwrap())))
}

fn raw(port: &File) -> io::Result<()> {
    let fd = port.as_raw_fd();
    let mut t: libc::termios = unsafe { std::mem::zeroed() };
    check(unsafe { libc::tcgetattr(fd, &mut t) }, "reading the UART's settings")?;
    unsafe { libc::cfmakeraw(&mut t) };
    t.c_cflag |= libc::CLOCAL | libc::CREAD | libc::CRTSCTS;
    check(unsafe { libc::tcsetattr(fd, libc::TCSANOW, &t) }, "setting up the UART")?;
    Ok(())
}

/// The UART at `baud`. The driver works out its divider from the clock rate it read when it
/// started, which the UART's switch doesn't change, so it's asked for `baud` scaled by that
/// rate over the clock's real one.
fn speed(board: &Bluetooth, port: &File, baud: u32) -> io::Result<()> {
    let name = std::path::Path::new(board.uart).file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let path = format!("/sys/class/tty/{name}/uartclk");
    let driver: u64 = fs::read_to_string(&path).map_err(at(&path))?.trim().parse().map_err(|_| io::Error::other(format!("{path}: not a number")))?;
    let asked = scaled(baud, driver, board.uart_clock);
    let fd = port.as_raw_fd();
    let mut t: libc::termios2 = unsafe { std::mem::zeroed() };
    check(unsafe { libc::ioctl(fd, libc::TCGETS2 as _, &mut t) }, "reading the UART's settings")?;
    t.c_cflag &= !(libc::CBAUD | libc::CBAUD << libc::IBSHIFT);
    t.c_cflag |= libc::BOTHER | libc::BOTHER << libc::IBSHIFT;
    t.c_ispeed = asked;
    t.c_ospeed = asked;
    check(unsafe { libc::ioctl(fd, libc::TCSETS2 as _, &t) }, "setting the UART's speed")?;
    Ok(())
}

/// `baud` as asked of a driver that takes the clock to be `driver` Hz when it's `real`.
fn scaled(baud: u32, driver: u64, real: u32) -> libc::speed_t {
    (u64::from(baud) * driver / u64::from(real)) as libc::speed_t
}

fn check(result: libc::c_int, doing: &str) -> io::Result<libc::c_int> {
    if result < 0 {
        let e = io::Error::last_os_error();
        return Err(io::Error::new(e.kind(), format!("{doing}: {e}")));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speeds_are_asked_for_the_clock_the_driver_thinks_it_has() {
        assert_eq!(scaled(115_200, 4_000_000, 80_000_000), 5_760);
        assert_eq!(scaled(3_000_000, 4_000_000, 80_000_000), 150_000);
        assert_eq!(scaled(3_000_000, 80_000_000, 80_000_000), 3_000_000);
    }

    #[test]
    fn the_controller_by_its_name_and_versions() {
        let version = [0, 7, 0x00, 0x01, 7, 15, 0, 0x09, 0x22];
        let mut name = vec![0];
        name.extend(b"BCM43430A1\0\0\0");
        assert_eq!(controller(&version, &name), "BCM43430A1, Bluetooth 4.1, Broadcom, subversion 0x2209");
        assert_eq!(controller(&[0], &name), "BCM43430A1");
    }
}

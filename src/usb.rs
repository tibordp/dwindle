//! The USB port: the device the Kindle is to the computer at the other end of the cable.
//! It's one of a network, a drive, a serial console or nothing at all at a time. Where the
//! gadgets are modules, changing means unloading one and loading another; where they're made
//! through configfs ([`configfs`]), the controller lets go of the gadget while its function is
//! swapped. To the computer either looks like the cable being pulled and plugged back in.
//! The mode is a setting, kept for every time the cable goes in. As a drive, the port offers
//! the [user store](crate::store) to a computer once one takes the port up, and has it back
//! when the computer ejects it or the cable comes out; a charger never takes the port up, so
//! the store stays here. The kernel has the store mounted whenever a computer isn't being
//! offered it.
//!
//! An app can also borrow the port as an input device, with [`borrow_hid`]. That's not a
//! setting: the port goes back to the chosen mode once the app lets go, and a reboot
//! forgets it.

mod configfs;
#[cfg(feature = "apps")]
mod mouse;

#[cfg(feature = "apps")]
pub use self::mouse::Button;

use std::fs::{self, File};
use std::io;
use std::os::fd::AsRawFd;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::Duration;

use crate::board::{GadgetModules, Gadgets};
use crate::changes::{self, Change};
use crate::power::{self, Hold};
use crate::settings::{self, keys};
use crate::sys::modules::{self, Module};
use crate::{log, net, store};

/// The modules under the gadgets, in load order: see [`crate::board::Usb::stack`].
fn stack() -> &'static [&'static Module] {
    crate::board::get().usb.stack
}

/// The partition a computer gets as a drive.
fn drive() -> &'static str {
    store::device()
}

fn gadgets() -> &'static Gadgets {
    &crate::board::get().usb.gadgets
}

/// The drive's backing file, in sysfs or configfs. Empty once the computer has ejected it,
/// and missing while the port isn't a drive.
fn drive_backing() -> &'static str {
    match gadgets() {
        Gadgets::Modules(gadgets) => gadgets.drive_backing,
        Gadgets::Configfs(_) => configfs::DRIVE_BACKING,
    }
}

const BLKFLSBUF: libc::c_ulong = 0x1261;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// USB networking, for the shell and everything else over IP.
    Network,
    /// A drive, showing the computer stock's user store.
    Drive,
    /// A serial port, with the shell on it.
    Serial,
    /// Nothing a computer can see.
    Charge,
    /// A mouse, the kernel's HID gadget with the descriptor in `usb/mouse.rs`, for as long as
    /// it's [borrowed](borrow_hid). Nobody can choose it.
    Hid,
}

impl Mode {
    pub fn parse(name: &str) -> Option<Mode> {
        match name {
            "network" => Some(Mode::Network),
            "drive" => Some(Mode::Drive),
            "serial" => Some(Mode::Serial),
            "charge" => Some(Mode::Charge),
            _ => None,
        }
    }

    /// Its gadget module, with its parameters, or `None` for none: charging, or a mode this
    /// board doesn't have ([`Mode::unavailable`]).
    fn module(self, gadgets: &GadgetModules) -> Option<(&'static Module, String)> {
        let (drive, drive_params) = gadgets.drive;
        match self {
            Mode::Network => Some((gadgets.network, net::gadget_params())),
            // With the store mounted here, it's a drive with nothing in it: an ejected one.
            Mode::Drive if store::path().is_some() => Some((drive, drive_params.to_owned())),
            Mode::Drive => Some((drive, format!("file={} {drive_params}", self::drive()))),
            Mode::Serial => gadgets.serial.map(|(module, params)| (module, params.to_owned())),
            Mode::Charge => None,
            #[cfg(feature = "apps")]
            Mode::Hid => gadgets.hid.map(|module| (module, mouse::module_params())),
            // Only an app can borrow the port, and recovery has none of those.
            #[cfg(not(feature = "apps"))]
            Mode::Hid => None,
        }
    }

    /// Why the board doesn't have this mode, if it doesn't.
    pub fn unavailable(self) -> Option<String> {
        let missing = match gadgets() {
            Gadgets::Modules(gadgets) => match self {
                Mode::Serial => gadgets.serial.is_none(),
                Mode::Hid => gadgets.hid.is_none(),
                Mode::Network | Mode::Drive | Mode::Charge => false,
            },
            Gadgets::Configfs(board) => !configfs::has(board, self),
        };
        missing.then(|| format!("{self} isn't available on the {} yet", crate::board::get().name))
    }

    /// Whether there's someone on the other end who'd notice it sleeping: that'd pull a
    /// drive from under the computer, end a console, or leave a pointer stuck.
    fn stays_awake(self) -> bool {
        matches!(self, Mode::Drive | Mode::Serial | Mode::Hid)
    }
}

impl std::fmt::Display for Mode {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            Mode::Network => "network",
            Mode::Drive => "drive",
            Mode::Serial => "serial",
            Mode::Charge => "charge",
            Mode::Hid => "hid",
        })
    }
}

impl settings::Type for Mode {
    fn parse(text: &str) -> Result<Mode, String> {
        Mode::parse(text).ok_or_else(|| format!("{text:?} isn't network, drive, serial or charge"))
    }

    fn format(&self) -> String {
        self.to_string()
    }
}

/// The mode loaded, readable while [`PORT`] is held through a change.
static LOADED: AtomicU8 = AtomicU8::new(Mode::Network as u8);
/// An app has the port as HID, over the chosen mode. Written with [`PORT`] held.
static BORROWED: AtomicBool = AtomicBool::new(false);
/// The store is here, with the drive empty, and goes to the next computer the cable is
/// plugged into: from boot, and once the cable's out after the computer had the drive. A
/// computer that ejects the drive and stays plugged in doesn't get it again.
static OFFER_TO_NEXT: AtomicBool = AtomicBool::new(false);
/// `g_serial` is there for the console to use.
static SERIAL_UP: AtomicBool = AtomicBool::new(false);

/// Held for as long as changing takes.
struct Port {
    /// Unloaded until the user is back: see [`Sleep`].
    asleep: bool,
}

static PORT: Mutex<Port> = Mutex::new(Port { asleep: false });
/// Kept while there's someone on the other end. Apart from [`PORT`], as it's looked at
/// from the runtime.
static AWAKE: Mutex<Option<Hold>> = Mutex::new(None);

fn port() -> std::sync::MutexGuard<'static, Port> {
    PORT.lock().unwrap_or_else(|e| e.into_inner())
}

/// Makes the port `mode`. Where the gadgets are modules, that's the stack and `mode`'s
/// gadget, or just the cable detection if it has none: the stack is logged and carried on
/// from, as only the gadget can tell whether it's working.
fn load(mode: Mode) -> io::Result<()> {
    if let Some(why) = mode.unavailable() {
        return Err(io::Error::new(io::ErrorKind::Unsupported, why));
    }
    match gadgets() {
        Gadgets::Modules(gadgets) => {
            let gadget = mode.module(gadgets);
            let stack = if gadget.is_some() { stack() } else { &stack()[..stack().len().min(1)] };
            for module in stack {
                match modules::load(module, "") {
                    Ok(()) => log!("module {}: loaded", module.name),
                    Err(e) => log!("module {e}"),
                }
            }
            if let Some((module, params)) = gadget {
                modules::load(module, &params)?;
                log!("module {}: loaded", module.name);
            }
        }
        // With the store mounted here, it's a drive with nothing in it: an ejected one.
        Gadgets::Configfs(board) => configfs::bind(board, mode, if store::path().is_some() { "" } else { drive() })?,
    }
    match mode {
        Mode::Network => net::configure_usb(),
        Mode::Serial => SERIAL_UP.store(true, Ordering::SeqCst),
        #[cfg(feature = "apps")]
        Mode::Hid => mouse::start()?,
        #[cfg(not(feature = "apps"))]
        Mode::Hid => {}
        Mode::Drive | Mode::Charge => {}
    }
    changes::notify(Change::Usb);
    Ok(())
}

/// Takes `mode` off the port. Where the gadgets are modules, that's unloading its gadget and
/// the modules under it, but for `fsl_otg_arc`: the PMIC's cable detection holds it, and
/// suspend works without unloading it. If the gadget won't go, everything stays as it was.
fn unload(mode: Mode) -> io::Result<()> {
    if mode == Mode::Serial {
        // The console has the tty open until it hears about this.
        SERIAL_UP.store(false, Ordering::SeqCst);
        changes::notify(Change::Usb);
    }
    #[cfg(feature = "apps")]
    if mode == Mode::Hid {
        mouse::stop();
    }
    match gadgets() {
        Gadgets::Modules(gadgets) => {
            if let Some((module, _)) = mode.module(gadgets) {
                let mut tries = if mode == Mode::Serial { 30 } else { 0 };
                while let Err(e) = modules::unload(module) {
                    if tries == 0 {
                        return Err(io::Error::new(e.kind(), format!("{}: {e}", module.name)));
                    }
                    tries -= 1;
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
        Gadgets::Configfs(_) => configfs::unbind(mode)?,
    }
    if mode == Mode::Drive {
        if let Err(e) = flush() {
            log!("usb: flushing {}: {e}", drive());
        }
    }
    for module in stack().iter().skip(1).rev() {
        if let Err(e) = modules::unload(module) {
            log!("module {}: unload: {e}", module.name);
        }
    }
    changes::notify(Change::Usb);
    Ok(())
}

/// Puts the computer's writes on the eMMC and forgets the partition's cached blocks, so
/// that the next reader sees them.
fn flush() -> io::Result<()> {
    let drive = File::options().read(true).write(true).open(drive())?;
    drive.sync_all()?;
    if unsafe { libc::ioctl(drive.as_raw_fd(), BLKFLSBUF as _) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Whether `device` is mounted, according to the contents of `/proc/mounts`.
fn mounted(mounts: &str, device: &str) -> bool {
    mounts.lines().any(|l| l.split_whitespace().next() == Some(device))
}

/// Both the kernel and the computer writing to a filesystem would wreck it. A drive with the
/// store here is an empty one, which is fine.
fn check(want: Mode) -> io::Result<()> {
    if want == Mode::Drive && store::path().is_none() && mounted(&fs::read_to_string("/proc/mounts")?, drive()) {
        return Err(io::Error::other(format!("{} is mounted", drive())));
    }
    Ok(())
}

/// Whether a computer has taken the port up, where the kernel says (`/sys/class/udc`, from 3.1
/// on), or whether the cable's in, where it doesn't. A charger powers the cable but never
/// takes the port up.
pub(crate) fn computer_there() -> bool {
    let state = fs::read_dir("/sys/class/udc").ok().and_then(|mut d| d.next()).and_then(|e| e.ok()).map(|e| fs::read_to_string(e.path().join("state")));
    match state {
        Some(Ok(state)) => state.trim() == "configured",
        _ => power::usb_power().unwrap_or(true),
    }
}

/// The port as it comes up at boot: the chosen mode, or a network if that doesn't work.
pub fn start() {
    let _port = port();
    let want = mode();
    // A drive starts empty, with the store here, until a computer takes the port up.
    if want == Mode::Drive {
        mount_store();
        OFFER_TO_NEXT.store(true, Ordering::SeqCst);
    }
    match check(want).and_then(|()| load(want)) {
        Ok(()) => LOADED.store(want as u8, Ordering::SeqCst),
        Err(e) => {
            log!("usb: {want}: {e}");
            if let Err(e) = load(Mode::Network) {
                log!("usb: {e}");
            }
        }
    }
    if loaded() != Mode::Drive {
        mount_store();
    }
}

/// The store is there if it can be, and it says so if it can't.
fn mount_store() {
    if let Err(e) = store::mount() {
        log!("store: {e}");
    }
}

fn loaded() -> Mode {
    match LOADED.load(Ordering::SeqCst) {
        m if m == Mode::Drive as u8 => Mode::Drive,
        m if m == Mode::Serial as u8 => Mode::Serial,
        m if m == Mode::Charge as u8 => Mode::Charge,
        m if m == Mode::Hid as u8 => Mode::Hid,
        _ => Mode::Network,
    }
}

/// The chosen mode, for whenever the cable goes in.
pub fn mode() -> Mode {
    settings::get(&keys::USB_MODE)
}

/// The mode right now: the chosen one, unless an app has borrowed the port.
pub fn active() -> Mode {
    loaded()
}

/// The mode the port should have right now.
fn wanted() -> Mode {
    if BORROWED.load(Ordering::SeqCst) { Mode::Hid } else { mode() }
}

/// Makes it this, now and from now on, and offers a drive that was ejected again. If an
/// app has borrowed the port, it's from when that's over. It blocks for as long as the
/// modules take.
pub fn choose(mode: Mode) -> io::Result<()> {
    // Saved first: [`follow`] goes by the setting, and would otherwise put the old mode back
    // as soon as it hears of the change.
    let was = self::mode();
    settings::set(&keys::USB_MODE, mode);
    if !BORROWED.load(Ordering::SeqCst) {
        if let Err(e) = set(mode) {
            settings::set(&keys::USB_MODE, was);
            return Err(e);
        }
        if ejected() {
            reoffer()?;
        }
    }
    Ok(())
}

/// The port as an input device, for as long as this lives. Letting go only says so:
/// [`follow`] puts the port back, as that takes a moment.
#[cfg(feature = "apps")]
pub struct Hid(());

/// Makes the port a mouse until the returned [`Hid`] goes away, or says why it can't be, in
/// which case it stays as it was. It blocks for as long as the modules take.
#[cfg(feature = "apps")]
pub fn borrow_hid() -> io::Result<Hid> {
    let port = port();
    change(&port, Mode::Hid)?;
    BORROWED.store(true, Ordering::SeqCst);
    drop(port);
    changes::notify(Change::Usb);
    Ok(Hid(()))
}

#[cfg(feature = "apps")]
impl Hid {
    /// Whether there's a computer listening.
    pub fn connected(&self) -> bool {
        mouse::connected()
    }

    /// Moves the pointer by this much, in a mouse's counts.
    pub fn moved(&self, x: f32, y: f32) {
        mouse::moved(x, y);
    }

    /// Scrolls by this much, in notches of a wheel, up and to the right being positive.
    pub fn scrolled(&self, x: f32, y: f32) {
        mouse::scrolled(x, y);
    }

    pub fn press(&self, button: Button) {
        mouse::press(button);
    }

    pub fn release(&self, button: Button) {
        mouse::release(button);
    }
}

#[cfg(feature = "apps")]
impl Drop for Hid {
    fn drop(&mut self) {
        BORROWED.store(false, Ordering::SeqCst);
        changes::notify(Change::Usb);
    }
}

/// Whether the computer has ejected the drive.
pub fn ejected() -> bool {
    loaded() == Mode::Drive && fs::read_to_string(drive_backing()).is_ok_and(|file| file.trim().is_empty())
}

/// Whether the drive is empty, with the store here, until a computer takes the port up.
pub fn waiting_for_computer() -> bool {
    ejected() && OFFER_TO_NEXT.load(Ordering::SeqCst)
}

/// Whether taking away the drive could hurt: it's plugged into something that may be
/// using it.
pub fn drive_in_use() -> bool {
    loaded() == Mode::Drive && !ejected() && power::usb_power().unwrap_or(true)
}

/// Offers the drive afresh, the only way to have it back once it's been ejected. Not if
/// something here is using the store, which it says.
fn reoffer() -> io::Result<()> {
    let port = port();
    if !port.asleep {
        store::unmount()?;
        OFFER_TO_NEXT.store(false, Ordering::SeqCst);
        if let Err(e) = unload(Mode::Drive).and_then(|()| load(Mode::Drive)) {
            mount_store();
            return Err(e);
        }
    }
    Ok(())
}

/// The store back here from a drive offered to a computer that's gone without ejecting it:
/// the drive goes, which puts the computer's writes where the kernel sees them, and comes
/// back empty. Recovery leaves the store alone, so there the drive stays offered.
fn take_back() -> io::Result<()> {
    let port = port();
    if port.asleep || !cfg!(feature = "apps") || loaded() != Mode::Drive || ejected() {
        return Ok(());
    }
    unload(Mode::Drive)?;
    mount_store();
    OFFER_TO_NEXT.store(true, Ordering::SeqCst);
    log!("usb: the cable came out with the drive still offered; the store is back here");
    load(Mode::Drive)
}

/// The computer's writes before ejecting the drive are there to see, and the store is
/// back here.
fn after_eject() {
    let _port = port();
    if ejected() {
        if let Err(e) = flush() {
            log!("usb: flushing {}: {e}", drive());
        }
        mount_store();
    }
}

/// The state [`follow`] goes by: whether the cable's in, the mode it should have, and whether
/// it's an ejected drive.
pub fn state() -> (bool, Mode, bool) {
    (power::usb_power().unwrap_or(true), wanted(), ejected())
}

/// Whether there's a serial port for the console to offer the shell on.
pub fn serial_up() -> bool {
    SERIAL_UP.load(Ordering::SeqCst)
}

/// Gives the port the mode it should have by the time it's its turn.
async fn settle() -> io::Result<()> {
    tokio::task::spawn_blocking(|| {
        let port = port();
        change(&port, wanted())
    })
    .await
    .map_err(io::Error::other)?
}

fn stay_awake(mode: Mode, wanted: bool) {
    let mut awake = AWAKE.lock().unwrap_or_else(|e| e.into_inner());
    if wanted != awake.is_some() {
        *awake = wanted.then(|| power::hold(format!("usb {mode}")).awake());
    }
}

/// Gives the port the mode [`state`] says, for as long as that stays as it is. With a drive
/// in a computer it watches for the eject, since nothing says when that happens.
pub async fn follow((plugged, mode, was_ejected): (bool, Mode, bool)) -> io::Result<()> {
    settle().await?;
    if mode == Mode::Drive && loaded() == Mode::Drive {
        if was_ejected {
            tokio::task::spawn_blocking(after_eject).await.map_err(io::Error::other)?;
            if !plugged {
                OFFER_TO_NEXT.store(true, Ordering::SeqCst);
            } else if OFFER_TO_NEXT.load(Ordering::SeqCst) {
                // A computer takes the port up, where a charger never does.
                while !computer_there() {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                tokio::task::spawn_blocking(reoffer).await.map_err(io::Error::other)??;
                return Ok(());
            }
        } else if !plugged {
            tokio::task::spawn_blocking(take_back).await.map_err(io::Error::other)??;
            return Ok(());
        }
    }
    stay_awake(mode, plugged && mode.stays_awake() && !was_ejected);
    if plugged && mode == Mode::Drive && !was_ejected {
        while !ejected() {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        log!("usb: the drive was ejected");
        changes::notify(Change::Usb);
    }
    Ok(())
}

fn set(want: Mode) -> io::Result<()> {
    change(&port(), want)
}

/// Makes the port this, with the store going to a computer or coming back from one. On
/// failure it goes back to its old mode. Something here using the store is a failure.
fn change(port: &Port, want: Mode) -> io::Result<()> {
    let was = loaded();
    if was == want {
        return Ok(());
    }
    // With no computer there to take it, a drive starts empty, with the store here.
    if want == Mode::Drive && computer_there() {
        store::unmount()?;
    } else if want == Mode::Drive {
        OFFER_TO_NEXT.store(true, Ordering::SeqCst);
    }
    if let Err(e) = check(want).and_then(|()| swap(port, was, want)) {
        if want == Mode::Drive {
            mount_store();
        }
        return Err(e);
    }
    if was == Mode::Drive {
        mount_store();
    }
    log!("usb: now {want}");
    LOADED.store(want as u8, Ordering::SeqCst);
    changes::notify(Change::Usb);
    Ok(())
}

/// Unloads the old gadget and loads the wanted one, unless the port is asleep, or puts back
/// the old one if that won't load.
fn swap(port: &Port, was: Mode, want: Mode) -> io::Result<()> {
    if !port.asleep {
        unload(was)?;
        if let Err(e) = load(want) {
            log!("usb: {want}: {e}");
            if let Err(e) = unload(want).and_then(|()| load(was)) {
                log!("usb: back to {was}: {e}");
            }
            return Err(e);
        }
    }
    Ok(())
}

/// Takes the whole of USB down, cable detection too, for another kernel to bring up from
/// nothing: the controller's driver doesn't leave it in a state to be started from.
#[cfg(feature = "kexec")]
pub fn let_go_for_kexec() {
    let _port = port();
    if let Err(e) = unload(loaded()) {
        log!("usb: {e}");
    }
    if let Some(otg) = stack().first()
        && let Err(e) = modules::unload(otg)
    {
        log!("module {}: unload: {e}", otg.name);
    }
}

/// The USB side of sleeping. The kernel refuses to suspend while attached to a USB host,
/// so with USB power present the port's mode is taken off it until the user is back: the
/// host sees the Kindle unplugged meanwhile, quiet wakes included.
#[derive(Default)]
pub struct Sleep;

impl power::Step for Sleep {
    fn sleep(&self) {
        if power::usb_power().unwrap_or(true) {
            let mut port = port();
            if let Err(e) = unload(loaded()) {
                log!("usb: {e}");
            }
            port.asleep = true;
        }
    }

    fn wake(&self) {
        let mut port = port();
        if std::mem::take(&mut port.asleep) {
            let result = load(loaded()).and_then(|()| match gadgets() {
                Gadgets::Configfs(_) => configfs::bound_after_wake(),
                Gadgets::Modules(_) => Ok(()),
            });
            if let Err(e) = result {
                log!("usb: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_go_by_the_names_they_show() {
        for mode in [Mode::Network, Mode::Drive, Mode::Serial, Mode::Charge] {
            assert_eq!(Mode::parse(&mode.to_string()), Some(mode));
        }
        assert_eq!(Mode::parse("host"), None);
        // It can be borrowed, not chosen.
        assert_eq!(Mode::parse(&Mode::Hid.to_string()), None);
    }

    #[test]
    fn a_mounted_partition_is_noticed_only_as_a_device() {
        let mounts = "/dev/mmcblk0p1 / ext3 ro 0 0\n/dev/mmcblk0p3 /var/local ext3 rw 0 0\n";
        assert!(mounted(mounts, "/dev/mmcblk0p3"));
        assert!(!mounted(mounts, drive()));
        assert!(!mounted("tmpfs /dev/mmcblk0p4 tmpfs rw 0 0\n", drive()));
    }
}

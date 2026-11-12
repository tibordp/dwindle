//! The port as a USB mouse. Input told to it through [`moved`] and the like goes to the
//! computer as reports, as fast as it comes for them: input arriving in between is
//! added up, except that every press and release gets a report of its own.
//!
//! A touchscreen says where a finger is about 63 times a second, and a computer asks for
//! reports a thousand times. Handed over as it arrives, movement would come in lumps that
//! show, so each lump is spread over the reports until the next is due.
//!
//! The kernel's HID gadget is the device: `g_hid` with this mouse's descriptor as its
//! parameters ([`module_params`]), or `f_hid` made through configfs. Either takes a report per
//! write to `/dev/hidg0`, one at a time, which paces them to the computer's asking.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::changes::{self, Change};
use crate::log;

/// pid.codes' id for testing.
pub(super) const VENDOR: u16 = 0x1209;
pub(super) const PRODUCT: u16 = 0x0001;
pub(super) const MANUFACTURER: &str = "dwindle";
pub(super) const NAME: &str = "Kindle trackpad";
/// A boot interface's mouse: a report's first three bytes are laid out as the boot protocol
/// has them.
pub(super) const SUBCLASS: u8 = 1;
pub(super) const PROTOCOL: u8 = 2;

/// The HID gadget's file.
const DEVICE: &str = "/dev/hidg0";

/// Buttons, then movement in X and Y, the wheel and sideways scrolling, each -127 to 127.
pub(super) const REPORT: [u8; 61] = [
    0x05, 0x01, // Usage page: generic desktop
    0x09, 0x02, // Usage: mouse
    0xa1, 0x01, // Collection: application
    0x09, 0x01, //   Usage: pointer
    0xa1, 0x00, //   Collection: physical
    0x05, 0x09, //     Usage page: buttons
    0x19, 0x01, //     Usage minimum: 1
    0x29, 0x03, //     Usage maximum: 3
    0x15, 0x00, //     Logical minimum: 0
    0x25, 0x01, //     Logical maximum: 1
    0x95, 0x03, //     Report count: 3
    0x75, 0x01, //     Report size: 1
    0x81, 0x02, //     Input: data, variable, absolute
    0x95, 0x01, //     Report count: 1
    0x75, 0x05, //     Report size: 5
    0x81, 0x01, //     Input: constant, as padding
    0x05, 0x01, //     Usage page: generic desktop
    0x09, 0x30, //     Usage: X
    0x09, 0x31, //     Usage: Y
    0x09, 0x38, //     Usage: wheel
    0x15, 0x81, //     Logical minimum: -127
    0x25, 0x7f, //     Logical maximum: 127
    0x75, 0x08, //     Report size: 8
    0x95, 0x03, //     Report count: 3
    0x81, 0x06, //     Input: data, variable, relative
    0x05, 0x0c, //     Usage page: consumer
    0x0a, 0x38, 0x02, // Usage: AC pan
    0x95, 0x01, //     Report count: 1
    0x81, 0x06, //     Input: data, variable, relative
    0xc0, //       End collection
    0xc0, // End collection
];
pub(super) const REPORT_SIZE: usize = 5;

/// `g_hid`'s parameters, which make its function this mouse.
pub(super) fn module_params() -> String {
    let descriptor: String = REPORT.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "idVendor=0x{VENDOR:04x} idProduct=0x{PRODUCT:04x} iManufacturer={MANUFACTURER} iProduct=\"{NAME}\" \
         subclass={SUBCLASS} protocol={PROTOCOL} report_length={REPORT_SIZE} report_desc={descriptor}"
    )
}

/// How often it looks to see whether it's been told to stop.
const LOOK: Duration = Duration::from_millis(200);
/// The most movement to save up, for a computer that's stopped asking for reports, so
/// that the pointer doesn't leap when it starts again.
const MOST_SAVED: f32 = 1000.0;
/// How many reports a move is spread over: the touchscreen's 16 ms, at one a millisecond,
/// as measured with a Mac. A computer's own acceleration goes by how big each report is,
/// so it hardly sees any: speeding up is left to the caller saying how far to move.
const SPREAD_REPORTS: f32 = 16.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left = 1,
    Right = 2,
    Middle = 4,
}

/// The input waiting to go to the computer.
#[derive(Default)]
struct Pending {
    /// A computer is listening; while none is, nothing's kept.
    listening: bool,
    /// Movement yet to be spread over reports, and how much of it goes in each.
    x: f32,
    y: f32,
    x_rate: f32,
    y_rate: f32,
    /// Movement due, whose whole counts go in the next report.
    x_due: f32,
    y_due: f32,
    wheel: f32,
    pan: f32,
    /// The buttons down, as told so far.
    pressed: u8,
    /// The buttons down, for each change that hasn't gone yet.
    changes: VecDeque<u8>,
    /// The buttons down, as last reported.
    reported: u8,
}

impl Pending {
    fn due(&self) -> bool {
        !self.changes.is_empty() || self.x != 0.0 || self.y != 0.0 || [self.x_due, self.y_due, self.wheel, self.pan].iter().any(|v| v.abs() >= 1.0)
    }

    fn moved(&mut self, x: f32, y: f32) {
        self.x = (self.x + x).clamp(-MOST_SAVED, MOST_SAVED);
        self.y = (self.y + y).clamp(-MOST_SAVED, MOST_SAVED);
        self.x_rate = self.x.abs() / SPREAD_REPORTS;
        self.y_rate = self.y.abs() / SPREAD_REPORTS;
    }

    fn report(&mut self) -> [u8; REPORT_SIZE] {
        // A press or a release is where the pointer's been going, so it goes there first.
        let (x_rate, y_rate) = if self.changes.is_empty() { (self.x_rate, self.y_rate) } else { (f32::MAX, f32::MAX) };
        self.x_due += take(&mut self.x, x_rate);
        self.y_due += take(&mut self.y, y_rate);
        if let Some(buttons) = self.changes.pop_front() {
            self.reported = buttons;
        }
        [self.reported, whole(&mut self.x_due) as u8, whole(&mut self.y_due) as u8, whole(&mut self.wheel) as u8, whole(&mut self.pan) as u8]
    }
}

static PENDING: Mutex<Option<Pending>> = Mutex::new(None);
static DUE: Condvar = Condvar::new();

fn pending() -> MutexGuard<'static, Option<Pending>> {
    PENDING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Applies `change` to the waiting input, if a computer is listening.
fn tell(change: impl FnOnce(&mut Pending)) {
    if let Some(p) = pending().as_mut().filter(|p| p.listening) {
        change(p);
        DUE.notify_all();
    }
}

/// Moves the pointer by this much, in a mouse's counts, which each computer scales its own way.
pub fn moved(x: f32, y: f32) {
    tell(|p| p.moved(x, y));
}

/// Scrolls by this much: in notches of a wheel, up and to the right being positive.
pub fn scrolled(x: f32, y: f32) {
    tell(|p| {
        p.pan = (p.pan + x).clamp(-MOST_SAVED, MOST_SAVED);
        p.wheel = (p.wheel + y).clamp(-MOST_SAVED, MOST_SAVED);
    });
}

pub fn press(button: Button) {
    tell(|p| {
        p.pressed |= button as u8;
        p.changes.push_back(p.pressed);
    });
}

pub fn release(button: Button) {
    tell(|p| {
        p.pressed &= !(button as u8);
        p.changes.push_back(p.pressed);
    });
}

/// Whether a computer has taken it up, and is there to hear about it.
pub fn connected() -> bool {
    pending().as_ref().is_some_and(|p| p.listening)
}

/// As much of `left` as `most` allows, taken from it.
fn take(left: &mut f32, most: f32) -> f32 {
    let taken = left.clamp(-most, most);
    *left -= taken;
    taken
}

/// A signed byte to move by, keeping the remainder for the next. It's always towards
/// zero: the remainder must never be worth a report of its own.
fn whole(moved: &mut f32) -> i8 {
    let whole = moved.trunc().clamp(-127.0, 127.0);
    *moved -= whole;
    whole as i8
}

/// Whether the controller says a computer has configured the gadget, where the kernel says
/// (`/sys/class/udc`, from 3.1 on), or whether the cable's in, where it doesn't.
fn computer_there() -> bool {
    let state = std::fs::read_dir("/sys/class/udc").ok().and_then(|mut d| d.next()).and_then(|e| e.ok()).map(|e| std::fs::read_to_string(e.path().join("state")));
    match state {
        Some(Ok(state)) => state.trim() == "configured",
        _ => crate::power::usb_power().unwrap_or(true),
    }
}

/// Whether the last report has gone, so another can be written, waiting up to `wait`.
fn writable(file: &File, wait: Duration) -> bool {
    let mut poll = libc::pollfd { fd: file.as_raw_fd(), events: libc::POLLOUT, revents: 0 };
    unsafe { libc::poll(&mut poll, 1, wait.as_millis() as libc::c_int) == 1 }
}

/// The next report due, once there is one, or `None` if told to stop or the computer's gone.
fn next_report(stop: &AtomicBool) -> Option<[u8; REPORT_SIZE]> {
    let mut waiting = pending();
    loop {
        if stop.load(Ordering::SeqCst) {
            return None;
        }
        match waiting.as_mut() {
            Some(p) if p.due() => return Some(p.report()),
            _ => {
                let (guard, timeout) = DUE.wait_timeout(waiting, LOOK).unwrap_or_else(|e| e.into_inner());
                waiting = guard;
                if timeout.timed_out() && !computer_there() {
                    return None;
                }
            }
        }
    }
}

/// Sends reports as they're due, until told to stop. A computer is listening once a report
/// has gone to it, and stops when one doesn't go, or the controller or the cable says it's
/// gone; in between, an empty report every second looks for one.
fn report(mut file: File, stop: Arc<AtomicBool>) {
    let mut there = false;
    while !stop.load(Ordering::SeqCst) {
        if !there {
            if computer_there() && writable(&file, LOOK) && file.write_all(&[0; REPORT_SIZE]).is_ok() {
                there = true;
                listening(true);
                log!("usb mouse: on a computer");
            } else {
                std::thread::sleep(PROBE);
            }
            continue;
        }
        if !writable(&file, LOOK) {
            if !computer_there() {
                there = false;
                listening(false);
            }
            continue;
        }
        let sent = match next_report(&stop) {
            Some(report) => file.write_all(&report),
            None => Err(io::Error::from(io::ErrorKind::NotConnected)),
        };
        if sent.is_err() && !stop.load(Ordering::SeqCst) {
            there = false;
            listening(false);
            log!("usb mouse: off the computer");
        }
    }
    listening(false);
}

/// Starts from nothing: any waiting input was for a computer no longer there.
fn listening(listening: bool) {
    *pending() = Some(Pending { listening, ..Pending::default() });
    changes::notify(Change::Usb);
}

/// How long it waits for the gadget's file to appear, and how often it looks.
const APPEARS: Duration = Duration::from_secs(2);
/// How often, with no computer listening, an empty report looks for one.
const PROBE: Duration = Duration::from_secs(1);

struct Running {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

static RUNNING: Mutex<Option<Running>> = Mutex::new(None);

/// Starts reporting to the gadget's file. The gadget must be there, and nothing else on the
/// port.
pub fn start() -> io::Result<()> {
    let mut waited = Duration::ZERO;
    let file = loop {
        match OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(DEVICE) {
            Ok(file) => break file,
            Err(e) if e.kind() == io::ErrorKind::NotFound && waited < APPEARS => {
                std::thread::sleep(LOOK);
                waited += LOOK;
            }
            Err(e) => return Err(io::Error::new(e.kind(), format!("{DEVICE}: {e}"))),
        }
    };
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let thread = std::thread::Builder::new().name("usb mouse".into()).spawn(move || report(file, flag))?;
    *RUNNING.lock().unwrap_or_else(|e| e.into_inner()) = Some(Running { stop, thread });
    Ok(())
}

/// Stops it, so that the gadget can go.
pub fn stop() {
    if let Some(running) = RUNNING.lock().unwrap_or_else(|e| e.into_inner()).take() {
        running.stop.store(true, Ordering::SeqCst);
        DUE.notify_all();
        let _ = running.thread.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn g_hid_is_given_the_descriptor_in_hex() {
        let params = module_params();
        assert!(params.contains("report_length=5 "), "{params}");
        assert!(params.contains("iProduct=\"Kindle trackpad\""), "{params}");
        assert!(params.contains("report_desc=05010902a101"), "{params}");
        assert_eq!(params.split("report_desc=").nth(1).map(str::len), Some(REPORT.len() * 2));
    }

    #[test]
    fn the_report_descriptor_comes_to_as_many_bytes_as_a_report() {
        // Walk its items, adding up the bits of each input.
        let (mut size, mut count, mut bits, mut depth, mut at) = (0u32, 0u32, 0u32, 0i32, 0);
        while at < REPORT.len() {
            let item = REPORT[at];
            let len = usize::from(item & 3);
            let data = REPORT.get(at + 1).copied().unwrap_or(0);
            match item & 0xfc {
                0x74 => size = u32::from(data),
                0x94 => count = u32::from(data),
                0x80 => bits += size * count,
                0xa0 => depth += 1,
                0xc0 => depth -= 1,
                _ => {}
            }
            at += 1 + len;
        }
        assert_eq!(at, REPORT.len());
        assert_eq!(depth, 0);
        assert_eq!(bits as usize, REPORT_SIZE * 8);
    }

    #[test]
    fn what_doesnt_fit_a_report_is_kept_for_the_next() {
        let mut moved = 2.6f32;
        assert_eq!(whole(&mut moved), 2);
        assert!((moved - 0.6).abs() < 0.001);
        let mut back = -2.6f32;
        assert_eq!(whole(&mut back), -2);
        assert!((back + 0.6).abs() < 0.001);
        let mut far = 400.0f32;
        assert_eq!(whole(&mut far), 127);
        assert_eq!(far, 273.0);
    }

    #[test]
    fn reports_stop_once_whats_left_is_less_than_a_count() {
        for tenths in -40..=40 {
            let start = tenths as f32 / 10.0;
            let mut p = Pending { listening: true, wheel: start, pan: -start, ..Pending::default() };
            p.moved(start, -start);
            let mut reports = 0;
            while p.due() {
                p.report();
                reports += 1;
                assert!(reports <= SPREAD_REPORTS as i32 + 8, "{start} goes on reporting");
            }
        }
    }

    /// All the reports a move comes to, as how far each went.
    fn drained(p: &mut Pending) -> Vec<i8> {
        let mut steps = Vec::new();
        while p.due() {
            steps.push(p.report()[1] as i8);
            assert!(steps.len() < 2000, "it goes on");
        }
        steps
    }

    #[test]
    fn a_move_gets_there_in_the_end_a_little_at_a_time() {
        let mut p = Pending { listening: true, ..Pending::default() };
        p.moved(100.0, 0.0);
        let steps = drained(&mut p);
        assert_eq!(steps.iter().map(|s| i32::from(*s)).sum::<i32>(), 100);
        assert_eq!(steps.len(), SPREAD_REPORTS as usize);
        assert!(steps.iter().all(|s| (6..=7).contains(s)), "{steps:?}");
    }

    #[test]
    fn going_backwards_is_just_as_smooth() {
        let mut p = Pending { listening: true, ..Pending::default() };
        p.moved(-30.0, 0.0);
        let steps = drained(&mut p);
        assert_eq!(steps.iter().map(|s| i32::from(*s)).sum::<i32>(), -30);
        assert!(steps.iter().all(|s| (-2..=0).contains(s)), "{steps:?}");
    }

    #[test]
    fn a_steady_finger_is_a_steady_pointer() {
        let mut p = Pending { listening: true, ..Pending::default() };
        let mut steps = Vec::new();
        for _ in 0..10 {
            p.moved(32.0, 0.0);
            for _ in 0..SPREAD_REPORTS as usize {
                steps.push(p.report()[1] as i8);
            }
        }
        assert_eq!(steps.iter().map(|s| i32::from(*s)).sum::<i32>(), 320);
        assert!(steps.iter().all(|s| *s == 2), "{steps:?}");
    }

    #[test]
    fn a_new_move_takes_what_was_left_along_with_it() {
        let mut p = Pending { listening: true, ..Pending::default() };
        p.moved(100.0, 0.0);
        let mut total = 0;
        for _ in 0..8 {
            total += i32::from(p.report()[1] as i8);
        }
        p.moved(50.0, 0.0);
        total += drained(&mut p).iter().map(|s| i32::from(*s)).sum::<i32>();
        assert_eq!(total, 150);
    }

    #[test]
    fn a_vast_move_fits_what_a_report_can_say_and_loses_nothing() {
        let mut p = Pending { listening: true, ..Pending::default() };
        p.moved(MOST_SAVED * 2.0, 0.0);
        let steps = drained(&mut p);
        assert_eq!(steps.iter().map(|s| i32::from(*s)).sum::<i32>(), MOST_SAVED as i32);
    }

    #[test]
    fn a_click_goes_where_the_pointer_was_heading() {
        let mut p = Pending { listening: true, ..Pending::default() };
        p.moved(30.0, 0.0);
        p.changes.push_back(Button::Left as u8);
        assert_eq!(p.report()[..2], [1, 30]);
    }

    #[test]
    fn every_press_and_release_gets_a_report() {
        let mut p = Pending { listening: true, wheel: -1.0, ..Pending::default() };
        p.moved(3.0, 0.0);
        p.pressed = Button::Left as u8;
        p.changes.push_back(p.pressed);
        p.pressed = 0;
        p.changes.push_back(p.pressed);
        assert!(p.due());
        assert_eq!(p.report(), [1, 3, 0, 0xff, 0]);
        assert!(p.due());
        assert_eq!(p.report(), [0, 0, 0, 0, 0]);
        assert!(!p.due());
    }

    #[test]
    fn a_fraction_of_a_count_waits_until_theres_a_whole_one() {
        let mut p = Pending { listening: true, ..Pending::default() };
        p.moved(0.6, 0.0);
        let steps = drained(&mut p);
        assert!(steps.iter().all(|s| *s == 0), "{steps:?}");
        p.moved(0.6, 0.0);
        let steps = drained(&mut p);
        assert_eq!(steps.iter().map(|s| i32::from(*s)).sum::<i32>(), 1);
        assert!((p.x_due - 0.2).abs() < 0.01, "{}", p.x_due);
    }
}

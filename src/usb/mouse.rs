//! The port as a USB mouse, to prove that a USB device can be written in Rust on this
//! kernel. There's nothing behind it yet: each time a computer takes it up it moves the
//! pointer around in a slow circle for a while, and then leaves it alone.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use super::gadgetfs::{self, ANY_INDEX, Control, Endpoint, Event, Reply, Setup};
use crate::log;

/// pid.codes' id for testing.
const VENDOR: u16 = 0x1209;
const PRODUCT: u16 = 0x0001;
const MANUFACTURER: &str = "dwindle";
const NAME: &str = "Kindle mouse";

const ENDPOINT: &str = "ep1in";
const ENDPOINT_ADDRESS: u8 = 0x81;
const MAX_PACKET: u8 = 8;
/// A report per millisecond at most: full speed counts in those, high speed in powers of
/// two of 125 µs.
const INTERVAL_FULL: u8 = 1;
const INTERVAL_HIGH: u8 = 4;

const DESCRIPTOR_DEVICE: u8 = 0x01;
const DESCRIPTOR_CONFIG: u8 = 0x02;
const DESCRIPTOR_STRING: u8 = 0x03;
const DESCRIPTOR_INTERFACE: u8 = 0x04;
const DESCRIPTOR_ENDPOINT: u8 = 0x05;
const DESCRIPTOR_HID: u8 = 0x21;
const DESCRIPTOR_REPORT: u8 = 0x22;

const GET_INTERFACE: u8 = 0x0a;
const GET_DESCRIPTOR: u8 = 0x06;
const SET_CONFIGURATION: u8 = 0x09;
const SET_INTERFACE: u8 = 0x0b;
const HID_GET_REPORT: u8 = 0x01;
const HID_GET_IDLE: u8 = 0x02;
const HID_GET_PROTOCOL: u8 = 0x03;
const HID_SET_REPORT: u8 = 0x09;
const HID_SET_IDLE: u8 = 0x0a;
const HID_SET_PROTOCOL: u8 = 0x0b;
/// Type and recipient of a request: standard or HID class, to the device or interface.
const IN_DEVICE: u8 = 0x80;
const IN_INTERFACE: u8 = 0x81;
const OUT_DEVICE: u8 = 0x00;
const OUT_INTERFACE: u8 = 0x01;
const IN_CLASS: u8 = 0xa1;
const OUT_CLASS: u8 = 0x21;

/// Buttons, then movement in X and Y and the wheel, each -127 to 127.
const REPORT: [u8; 52] = [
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
    0xc0, //       End collection
    0xc0, // End collection
];
const REPORT_SIZE: usize = 4;

const HID: [u8; 9] = [9, DESCRIPTOR_HID, 0x11, 0x01, 0, 1, DESCRIPTOR_REPORT, REPORT.len() as u8, 0];

const fn endpoint(interval: u8) -> [u8; 7] {
    [7, DESCRIPTOR_ENDPOINT, ENDPOINT_ADDRESS, 0x03, MAX_PACKET, 0, interval]
}

const CONFIG_SIZE: usize = 9 + 9 + 9 + 7;

/// One configuration of one interface, a HID boot mouse, with its one endpoint.
fn config(interval: u8) -> [u8; CONFIG_SIZE] {
    let mut c = [0; CONFIG_SIZE];
    // Bus powered, up to 100 mA.
    c[..9].copy_from_slice(&[9, DESCRIPTOR_CONFIG, CONFIG_SIZE as u8, 0, 1, 1, 0, 0x80, 50]);
    c[9..18].copy_from_slice(&[9, DESCRIPTOR_INTERFACE, 0, 0, 1, 0x03, 0x01, 0x02, 0]);
    c[18..27].copy_from_slice(&HID);
    c[27..].copy_from_slice(&endpoint(interval));
    c
}

fn device() -> [u8; 18] {
    let (v, p) = (VENDOR.to_le_bytes(), PRODUCT.to_le_bytes());
    [18, DESCRIPTOR_DEVICE, 0x00, 0x02, 0, 0, 0, 64, v[0], v[1], p[0], p[1], 0x00, 0x01, 1, 2, 0, 1]
}

/// A string descriptor: UTF-16 with its length and type in front.
fn string(text: &str) -> Vec<u8> {
    let units = text.encode_utf16().flat_map(u16::to_le_bytes);
    let body: Vec<u8> = units.collect();
    let mut out = vec![(body.len() + 2) as u8, DESCRIPTOR_STRING];
    out.extend(body);
    out
}

/// What a computer may ask to read. The kernel answers what's about the device; the
/// rest is here.
fn replies() -> Vec<Reply> {
    let reply = |request_type, request, value, index, data: &[u8]| Reply { request_type, request, value, index, data: data.to_vec() };
    let string_of = |kind: u8, index: u8| u16::from(kind) << 8 | u16::from(index);
    vec![
        // The languages there are: US English.
        reply(IN_DEVICE, GET_DESCRIPTOR, string_of(DESCRIPTOR_STRING, 0), ANY_INDEX, &[4, DESCRIPTOR_STRING, 0x09, 0x04]),
        reply(IN_DEVICE, GET_DESCRIPTOR, string_of(DESCRIPTOR_STRING, 1), ANY_INDEX, &string(MANUFACTURER)),
        reply(IN_DEVICE, GET_DESCRIPTOR, string_of(DESCRIPTOR_STRING, 2), ANY_INDEX, &string(NAME)),
        reply(IN_INTERFACE, GET_DESCRIPTOR, string_of(DESCRIPTOR_REPORT, 0), ANY_INDEX, &REPORT),
        reply(IN_INTERFACE, GET_DESCRIPTOR, string_of(DESCRIPTOR_HID, 0), ANY_INDEX, &HID),
        reply(IN_INTERFACE, GET_INTERFACE, 0, ANY_INDEX, &[0]),
        // An input report, with nothing pressed and nothing moved.
        reply(IN_CLASS, HID_GET_REPORT, 0x0100, ANY_INDEX, &[0; REPORT_SIZE]),
        reply(IN_CLASS, HID_GET_IDLE, 0, ANY_INDEX, &[0]),
        // The report protocol, not the boot one, though they're laid out alike.
        reply(IN_CLASS, HID_GET_PROTOCOL, 0, ANY_INDEX, &[1]),
    ]
}

#[derive(Debug, PartialEq, Eq)]
enum Answer {
    Ack,
    /// Data's coming with the request, which we don't use.
    Receive,
    Configure(u8),
    Stall,
}

/// What a computer's request that writes gets.
fn answer(s: &Setup) -> Answer {
    match (s.request_type, s.request) {
        (OUT_DEVICE, SET_CONFIGURATION) => Answer::Configure(s.value as u8),
        (OUT_INTERFACE, SET_INTERFACE) if s.value == 0 => Answer::Ack,
        (OUT_CLASS, HID_SET_IDLE | HID_SET_PROTOCOL) => Answer::Ack,
        (OUT_CLASS, HID_SET_REPORT) if s.length > 0 => Answer::Receive,
        _ => Answer::Stall,
    }
}

/// How often it looks to see whether it's been told to stop.
const LOOK: Duration = Duration::from_millis(200);
const STEP: Duration = Duration::from_millis(16);
const CIRCLE_FOR: Duration = Duration::from_secs(15);
/// Radians and pixels per step: a turn about every 6 s, about 300 pixels wide on a Mac.
const TURN: f32 = 0.0167;
const SPEED: f32 = 2.5;

/// A signed byte to move by, keeping what's left over for the next.
fn whole(moved: &mut f32) -> i8 {
    let whole = moved.round().clamp(-127.0, 127.0);
    *moved -= whole;
    whole as i8
}

/// Sends the circle, then waits to be told to stop.
fn circle(mut endpoint: Endpoint, stop: Arc<AtomicBool>) {
    let (mut angle, mut x, mut y) = (0.0f32, 0.0f32, 0.0f32);
    let steps = CIRCLE_FOR.as_millis() / STEP.as_millis();
    log!("usb mouse: going round in circles");
    for _ in 0..steps {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        angle += TURN;
        x += SPEED * angle.cos();
        y += SPEED * angle.sin();
        let report = [0, whole(&mut x) as u8, whole(&mut y) as u8, 0];
        if let Err(e) = endpoint.send(&report) {
            log!("usb mouse: reporting: {e}");
            return;
        }
        std::thread::sleep(STEP);
    }
    log!("usb mouse: leaving the pointer alone now");
    // The endpoint stays set up until there's no need for it.
    while !stop.load(Ordering::SeqCst) {
        std::thread::sleep(LOOK);
    }
}

struct Reporter {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

impl Reporter {
    fn start() -> std::io::Result<Reporter> {
        let endpoint = Endpoint::open(ENDPOINT, &self::endpoint(INTERVAL_FULL), &self::endpoint(INTERVAL_HIGH))?;
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = std::thread::Builder::new().name("usb mouse".into()).spawn(move || circle(endpoint, flag))?;
        Ok(Reporter { stop, thread })
    }

    /// Stops it. If it's waiting on the computer, that takes the device going away.
    fn tell_to_stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    fn join(self) {
        self.tell_to_stop();
        let _ = self.thread.join();
    }
}

/// Answers the computer until told to stop, and takes the device away.
fn serve(mut control: Control, stop: Arc<AtomicBool>) {
    let mut reporter: Option<Reporter> = None;
    while !stop.load(Ordering::SeqCst) {
        let event = match control.next(LOOK) {
            Ok(Some(event)) => event,
            Ok(None) => continue,
            Err(e) => {
                log!("usb mouse: {e}");
                break;
            }
        };
        match event {
            Event::Connect => log!("usb mouse: connected"),
            Event::Disconnect => {
                log!("usb mouse: disconnected");
                if let Some(r) = &reporter {
                    r.tell_to_stop();
                }
            }
            Event::Suspend | Event::Other(_) => {}
            Event::Setup(setup) => {
                let result = match answer(&setup) {
                    Answer::Ack => control.ack(),
                    Answer::Receive => control.receive(setup.length).map(|_| ()),
                    Answer::Stall => {
                        log!("usb mouse: turning down {setup:?}");
                        control.stall();
                        Ok(())
                    }
                    Answer::Configure(config) => {
                        configure(config, &mut reporter);
                        control.ack()
                    }
                };
                if let Err(e) = result {
                    log!("usb mouse: answering {setup:?}: {e}");
                }
            }
        }
    }
    // Closing this is what ends a report the computer never came for.
    drop(control);
    if let Some(r) = reporter {
        r.join();
    }
    log!("usb mouse: gone");
}

/// Sets the endpoint up if the configuration calls for it, or takes it down. A computer
/// choosing again what it already chose changes nothing.
fn configure(config: u8, reporter: &mut Option<Reporter>) {
    if config == 0 {
        if let Some(r) = reporter {
            r.tell_to_stop();
        }
        return;
    }
    if reporter.as_ref().is_some_and(|r| !r.stop.load(Ordering::SeqCst)) {
        return;
    }
    // One from before a disconnect is on its way out, its report having failed.
    if let Some(r) = reporter.take() {
        r.join();
    }
    match Reporter::start() {
        Ok(r) => *reporter = Some(r),
        Err(e) => log!("usb mouse: {ENDPOINT}: {e}"),
    }
}

struct Running {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

static RUNNING: Mutex<Option<Running>> = Mutex::new(None);

/// Shows a computer the mouse. The module must be loaded and nothing else on the port.
pub fn start() -> std::io::Result<()> {
    gadgetfs::mount()?;
    let opened = Control::open(&config(INTERVAL_FULL), &config(INTERVAL_HIGH), &device(), &replies());
    let control = match opened {
        Ok(control) => control,
        Err(e) => {
            let _ = gadgetfs::unmount();
            return Err(e);
        }
    };
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let thread = std::thread::Builder::new().name("usb mouse ep0".into()).spawn(move || serve(control, flag))?;
    *RUNNING.lock().unwrap_or_else(|e| e.into_inner()) = Some(Running { stop, thread });
    Ok(())
}

/// Takes it away, so that the module can go.
pub fn stop() {
    if let Some(running) = RUNNING.lock().unwrap_or_else(|e| e.into_inner()).take() {
        running.stop.store(true, Ordering::SeqCst);
        let _ = running.thread.join();
    }
    if let Err(e) = gadgetfs::unmount() {
        log!("usb mouse: unmounting: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(request_type: u8, request: u8, value: u16, length: u16) -> Setup {
        Setup { request_type, request, value, index: 0, length }
    }

    #[test]
    fn the_descriptors_add_up() {
        let c = config(INTERVAL_FULL);
        assert_eq!(usize::from(c[2]), c.len());
        assert_eq!(c[7] & 0x80, 0x80, "the kernel wants this bit, and refuses remote wakeup");
        assert_eq!(c[7] & 0x20, 0);
        // Each descriptor's length leads to the next one.
        let mut at = 0;
        let mut kinds = Vec::new();
        while at < c.len() {
            kinds.push(c[at + 1]);
            at += usize::from(c[at]);
        }
        assert_eq!(at, c.len());
        assert_eq!(kinds, [DESCRIPTOR_CONFIG, DESCRIPTOR_INTERFACE, DESCRIPTOR_HID, DESCRIPTOR_ENDPOINT]);
        assert_eq!(usize::from(HID[7]), REPORT.len());
        assert_eq!(usize::from(device()[0]), device().len());
        assert_eq!(config(INTERVAL_HIGH)[33], INTERVAL_HIGH);
    }

    #[test]
    fn the_report_descriptor_comes_to_four_bytes() {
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
    fn what_a_computer_asks_gets_answered() {
        let table = replies();
        let found = |request_type, request, value| &table.iter().find(|r| (r.request_type, r.request, r.value) == (request_type, request, value)).unwrap().data;
        assert_eq!(found(IN_INTERFACE, GET_DESCRIPTOR, 0x2200), &REPORT);
        assert_eq!(found(IN_INTERFACE, GET_DESCRIPTOR, 0x2100), &HID);
        assert_eq!(found(IN_DEVICE, GET_DESCRIPTOR, 0x0300), &[4, 3, 0x09, 0x04]);
        assert_eq!(found(IN_DEVICE, GET_DESCRIPTOR, 0x0301)[..4], [16, 3, b'd', 0]);
        assert_eq!(answer(&setup(OUT_DEVICE, SET_CONFIGURATION, 1, 0)), Answer::Configure(1));
        assert_eq!(answer(&setup(OUT_DEVICE, SET_CONFIGURATION, 0, 0)), Answer::Configure(0));
        assert_eq!(answer(&setup(OUT_CLASS, HID_SET_IDLE, 0, 0)), Answer::Ack);
        assert_eq!(answer(&setup(OUT_CLASS, HID_SET_REPORT, 0x0200, 1)), Answer::Receive);
        assert_eq!(answer(&setup(0x40, 0x99, 0, 0)), Answer::Stall);
    }

    #[test]
    fn what_doesnt_fit_a_report_is_kept_for_the_next() {
        let mut moved = 2.6f32;
        assert_eq!(whole(&mut moved), 3);
        assert!((moved + 0.4).abs() < 0.001);
        let mut far = 400.0f32;
        assert_eq!(whole(&mut far), 127);
        assert_eq!(far, 273.0);
    }
}

//! Finding devices, pairing with them, and the link keys pairing leaves, through the kernel's
//! management socket. Dwindle pairs with no PIN and nothing to confirm, as headphones do, and
//! starts every pairing itself: it isn't connectable, and a confirmation or PIN asked for any
//! device but the one being paired with is refused.
//!
//! A listener in PID 1 keeps a management socket open for as long as dwindle runs, for the
//! events every socket gets: it stores each new link key in the settings, under
//! `/bluetooth/devices/ADDRESS`, and those are loaded into the kernel each time Bluetooth comes
//! on.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::hci;
use super::mgmt::{self, Event, Failure, LinkKey, Socket};
use crate::log;
use crate::settings::{self, Text, keys};

const DEVICES: &str = "/bluetooth/devices";
/// How long a setting-up command has to finish.
const COMMAND_TIME: Duration = Duration::from_secs(5);
/// How long pairing has to finish, the headphones' own prompts included.
const PAIRING_TIME: Duration = Duration::from_secs(60);

/// The device being paired with now: the only one whose request to confirm, or for a PIN, is
/// answered yes.
static PAIRING: Mutex<Option<[u8; 6]>> = Mutex::new(None);

/// Names heard from devices, for the record of a device paired with.
static NAMES: Mutex<Option<HashMap<[u8; 6], String>>> = Mutex::new(None);

fn heard(address: [u8; 6], name: String) {
    NAMES.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default().insert(address, name);
}

fn name_heard(address: &[u8; 6]) -> Option<String> {
    NAMES.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(address).cloned()
}

/// A device paired with, as the settings have it.
pub struct Paired {
    pub address: [u8; 6],
    pub name: String,
    pub key: Option<LinkKey>,
}

pub fn paired() -> Vec<Paired> {
    settings::children(DEVICES)
        .iter()
        .filter_map(|dir| {
            let address = parse_address(dir)?;
            let key = settings::get_at(&keys::BLUETOOTH_KEY, &[dir]).map(|key| LinkKey { address, kind: settings::get_at(&keys::BLUETOOTH_KEY_TYPE, &[dir]) as u8, key });
            Some(Paired { address, name: settings::get_at(&keys::BLUETOOTH_NAME, &[dir]).0.into_owned(), key })
        })
        .collect()
}

/// An address as people write it, `08:84:9D:6E:AD:C7`, in the controller's order.
pub fn parse_address(text: &str) -> Option<[u8; 6]> {
    let digits = text.trim().replace(':', "");
    (text.trim().len() == 17).then(|| hci::address(&digits)).flatten()
}

/// A device as lines about it name it: its name and its address, or the address alone.
fn called(address: &[u8; 6], name: &str) -> String {
    let address = hci::format_address(address);
    if name.is_empty() { address } else { format!("{name} ({address})") }
}

/// The controller `index` set up as Dwindle has it, with the link keys loaded, and powered on.
pub(super) fn set_up(index: u16) -> io::Result<()> {
    listen();
    super::sdp::serve();
    let mut socket = Socket::open()?;
    let mut command = |opcode, params: &[u8]| socket.command(opcode, index, params, COMMAND_TIME, |_, _| {}).map_err(io::Error::from);
    command(mgmt::SET_SSP, &[1])?;
    command(mgmt::SET_BONDABLE, &[1])?;
    command(mgmt::SET_CONNECTABLE, &[0])?;
    // As on the network: the name the user gave this Dwindle.
    let hostname = settings::get(&keys::HOSTNAME).0;
    let mut name = [0u8; 249 + 11];
    let length = hostname.len().min(248);
    name[..length].copy_from_slice(&hostname.as_bytes()[..length]);
    command(mgmt::SET_LOCAL_NAME, &name)?;
    let keys: Vec<LinkKey> = paired().into_iter().filter_map(|p| p.key).collect();
    let mut params = vec![0];
    params.extend_from_slice(&(keys.len() as u16).to_le_bytes());
    keys.iter().for_each(|key| params.extend_from_slice(&key.bytes()));
    command(mgmt::LOAD_LINK_KEYS, &params)?;
    command(mgmt::SET_POWERED, &[1])?;
    // Paired devices may connect, as headphones switched on do; nothing else can.
    for key in &keys {
        command(mgmt::ADD_DEVICE, &allowed(&key.address))?;
    }
    Ok(())
}

/// An address allowed to connect, as Add Device takes it: the address, its type, and the
/// action, which for Classic Bluetooth is allowing it to connect.
fn allowed(address: &[u8; 6]) -> Vec<u8> {
    let mut params = mgmt::address_info(address).to_vec();
    params.push(1);
    params
}

/// Starts the listener, once.
fn listen() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let started = std::thread::Builder::new().name("bluetooth events".into()).spawn(|| {
            loop {
                let result: io::Result<()> = Socket::open().and_then(|mut socket| {
                    loop {
                        if let Some(event) = socket.event(None)? {
                            handle(&mut socket, &event);
                        }
                    }
                });
                if let Err(e) = result {
                    log!("bluetooth: events: {e}; listening again in 5s");
                }
                std::thread::sleep(Duration::from_secs(5));
            }
        });
        if let Err(e) = started {
            log!("bluetooth: events: {e}");
        }
    });
}

fn handle(socket: &mut Socket, event: &Event) {
    let address: Option<[u8; 6]> = event.params.get(..6).and_then(|a| a.try_into().ok());
    let pairing = address.is_some() && *PAIRING.lock().unwrap_or_else(|e| e.into_inner()) == address;
    let reply = |socket: &mut Socket, opcode, params: &[u8]| {
        if let Err(e) = socket.send(opcode, event.index, params) {
            log!("bluetooth: answering a pairing: {e}");
        }
    };
    match (event.code, address) {
        (mgmt::EV_NEW_LINK_KEY, _) => {
            // Whether to keep it, then the key. One not to keep is for this connection only.
            if let (Some(1), Some(key)) = (event.params.first(), event.params.get(1..).and_then(LinkKey::parse)) {
                remember(&key);
            }
        }
        (mgmt::EV_USER_CONFIRM_REQUEST, Some(address)) => {
            let info = mgmt::address_info(&address);
            if pairing {
                reply(socket, mgmt::USER_CONFIRM_REPLY, &info);
            } else {
                log!("bluetooth: {} asked to pair; refused, as Dwindle pairs only when asked to", hci::format_address(&address));
                reply(socket, mgmt::USER_CONFIRM_NEG_REPLY, &info);
            }
        }
        (mgmt::EV_PIN_CODE_REQUEST, Some(address)) => {
            let info = mgmt::address_info(&address);
            if pairing {
                // The PIN of devices from before Secure Simple Pairing that have no keypad.
                let mut params = info.to_vec();
                params.push(4);
                params.extend_from_slice(b"0000");
                params.resize(7 + 1 + 16, 0);
                reply(socket, mgmt::PIN_CODE_REPLY, &params);
            } else {
                log!("bluetooth: {} asked for a PIN; refused, as Dwindle pairs only when asked to", hci::format_address(&address));
                reply(socket, mgmt::PIN_CODE_REPLY + 1, &info);
            }
        }
        (mgmt::EV_DEVICE_FOUND, _) => {
            if let Some(found) = mgmt::found(&event.params)
                && let Some(name) = found.name
            {
                heard(found.address, name);
            }
        }
        (mgmt::EV_DEVICE_CONNECTED, Some(address)) => {
            if let Some(name) = mgmt::connected_name(&event.params) {
                heard(address, name);
            }
            log!("bluetooth: connected to {}", called(&address, &name_of(&address)));
        }
        (mgmt::EV_DEVICE_DISCONNECTED, Some(address)) => {
            let why = match event.params.get(7) {
                Some(1) => "timed out",
                Some(2) => "by Dwindle",
                Some(3) => "by the device",
                Some(4) => "authentication failed",
                _ => "for no reason given",
            };
            log!("bluetooth: disconnected from {}, {why}", called(&address, &name_of(&address)));
        }
        (mgmt::EV_AUTH_FAILED, Some(address)) => {
            let status = event.params.get(7).copied().unwrap_or(0);
            log!("bluetooth: pairing with {} failed: {}", called(&address, &name_of(&address)), mgmt::status_text(status));
        }
        _ => {}
    }
}

/// The name heard from `address`, or the one it had when paired with, or nothing.
fn name_of(address: &[u8; 6]) -> String {
    name_heard(address).unwrap_or_else(|| settings::get_at(&keys::BLUETOOTH_NAME, &[&hci::format_address(address)]).0.into_owned())
}

fn remember(key: &LinkKey) {
    let dir = hci::format_address(&key.address);
    let name = name_of(&key.address);
    let saved = settings::write(|tx| {
        tx.set_at(&keys::BLUETOOTH_KEY, &[&dir], Some(key.key));
        tx.set_at(&keys::BLUETOOTH_KEY_TYPE, &[&dir], u32::from(key.kind));
        tx.set_at(&keys::BLUETOOTH_NAME, &[&dir], Text(Cow::Owned(name.clone())));
    });
    match saved {
        Ok(_) => log!("bluetooth: paired with {}", called(&key.address, &name)),
        Err(e) => log!("bluetooth: keeping the link key for {}: {e}", called(&key.address, &name)),
    }
}

/// A device discovery found.
#[derive(Clone, Debug, PartialEq)]
pub struct Nearby {
    pub address: [u8; 6],
    /// Its name, or its address where it gave none.
    pub name: String,
    /// The kind of device its class names, for the kinds people would recognise.
    pub kind: Option<&'static str>,
    pub rssi: i8,
    pub paired: bool,
}

/// Looks for devices for at most `time`, or until the kernel's discovery ends, about 10 s of
/// asking and then the names of those that didn't give one. Gives the devices found, nearest
/// first.
pub fn nearby(time: Duration) -> io::Result<Vec<Nearby>> {
    let index = super::device()?;
    let mut socket = Socket::open()?;
    let mut found: Vec<mgmt::Found> = Vec::new();
    socket.command(mgmt::START_DISCOVERY, index, &[1 << mgmt::BR_EDR], COMMAND_TIME, |socket, event| record(socket, event, &mut found))?;
    let end = Instant::now() + time;
    loop {
        match socket.event(Some(end))? {
            Some(event) if event.code == mgmt::EV_DISCOVERING && event.params.get(1) == Some(&0) => break,
            Some(event) => record(&mut socket, &event, &mut found),
            None => {
                // Discovery that has just ended on its own can't be stopped, which is fine.
                let _ = socket.command(mgmt::STOP_DISCOVERY, index, &[1 << mgmt::BR_EDR], COMMAND_TIME, |_, _| {});
                break;
            }
        }
    }
    found.sort_by_key(|f| -i16::from(f.rssi));
    let paired: Vec<[u8; 6]> = paired().iter().map(|p| p.address).collect();
    Ok(found
        .into_iter()
        .map(|f| Nearby {
            address: f.address,
            name: f.name.unwrap_or_else(|| hci::format_address(&f.address)),
            kind: f.class.and_then(mgmt::kind),
            rssi: f.rssi,
            paired: paired.contains(&f.address),
        })
        .collect())
}

/// [`nearby`], a line each, for the shell.
pub fn scan(time: Duration) -> io::Result<String> {
    let found = nearby(time)?;
    if found.is_empty() {
        return Ok("nothing found; a device must be in pairing mode, or visible, to be found\n".into());
    }
    Ok(found
        .iter()
        .map(|f| {
            let mark = if f.paired { " (paired)" } else { "" };
            format!("{}  {:>4} dBm  {:<10}  {}{mark}\n", hci::format_address(&f.address), f.rssi, f.kind.unwrap_or(""), f.name)
        })
        .collect())
}

/// Ends the connection to the device at `address`, if there is one.
pub fn disconnect(address: &[u8; 6]) -> io::Result<()> {
    let index = super::device()?;
    let mut socket = Socket::open()?;
    match socket.command(mgmt::DISCONNECT, index, &mgmt::address_info(address), COMMAND_TIME, |_, _| {}) {
        Ok(_) | Err(Failure::Status(_, mgmt::NOT_CONNECTED)) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// A Device Found event's device added to `found`, or merged into the entry for the same
/// device, and the kernel told whether to ask for its name.
fn record(socket: &mut Socket, event: &Event, found: &mut Vec<mgmt::Found>) {
    if event.code != mgmt::EV_DEVICE_FOUND {
        return;
    }
    let Some(device) = mgmt::found(&event.params) else { return };
    if device.confirm_name {
        let mut params = mgmt::address_info(&device.address).to_vec();
        params.push(u8::from(device.name.is_some()));
        let _ = socket.send(mgmt::CONFIRM_NAME, event.index, &params);
    }
    match found.iter_mut().find(|f| f.address == device.address) {
        Some(known) => {
            known.rssi = device.rssi;
            if device.name.is_some() {
                known.name = device.name;
            }
            if device.class.is_some() {
                known.class = device.class;
            }
        }
        None => found.push(device),
    }
}

/// Pairs with the device at `address`, which must be in pairing mode, and keeps its link key.
pub fn pair(address: &str) -> io::Result<String> {
    let address = parse_address(address).ok_or_else(|| io::Error::other(format!("{address:?} isn't an address like 08:84:9D:6E:AD:C7")))?;
    let index = super::device()?;
    let mut socket = Socket::open()?;
    *PAIRING.lock().unwrap_or_else(|e| e.into_inner()) = Some(address);
    let mut params = mgmt::address_info(&address).to_vec();
    params.push(mgmt::NO_INPUT_NO_OUTPUT);
    let result = socket.command(mgmt::PAIR_DEVICE, index, &params, PAIRING_TIME, |_, _| {});
    *PAIRING.lock().unwrap_or_else(|e| e.into_inner()) = None;
    const ALREADY_PAIRED: u8 = 0x13;
    match result {
        Ok(_) => {}
        Err(Failure::Status(_, ALREADY_PAIRED)) => return Ok(format!("already paired with {}\n", called(&address, &name_of(&address)))),
        Err(e) => return Err(e.into()),
    }
    // The listener keeps the key, from an event that comes before or just after.
    let dir = hci::format_address(&address);
    let end = Instant::now() + Duration::from_secs(2);
    while settings::get_at(&keys::BLUETOOTH_KEY, &[&dir]).is_none() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    if settings::get_at(&keys::BLUETOOTH_KEY, &[&dir]).is_none() {
        return Err(io::Error::other(format!("paired with {}, but no link key came to keep", called(&address, &name_of(&address)))));
    }
    if let Err(e) = socket.command(mgmt::ADD_DEVICE, index, &allowed(&address), COMMAND_TIME, |_, _| {}) {
        log!("bluetooth: letting {} connect: {}", called(&address, &name_of(&address)), io::Error::from(e));
    }
    Ok(format!("paired with {}\n", called(&address, &name_of(&address))))
}

/// Forgets the device at `address`: its link key goes from the kernel, if Bluetooth is on, and
/// from the settings, and a connection to it is closed.
pub fn forget(address: &str) -> io::Result<String> {
    let address = parse_address(address).ok_or_else(|| io::Error::other(format!("{address:?} isn't an address like 08:84:9D:6E:AD:C7")))?;
    let dir = hci::format_address(&address);
    let known = settings::children(DEVICES).contains(&dir);
    let name = name_of(&address);
    let mut in_kernel = false;
    if let Ok(index) = super::device() {
        let mut socket = Socket::open()?;
        let mut params = mgmt::address_info(&address).to_vec();
        params.push(1);
        let _ = socket.command(mgmt::REMOVE_DEVICE, index, &mgmt::address_info(&address), COMMAND_TIME, |_, _| {});
        match socket.command(mgmt::UNPAIR_DEVICE, index, &params, COMMAND_TIME, |_, _| {}) {
            Ok(_) => in_kernel = true,
            Err(Failure::Status(_, mgmt::NOT_PAIRED)) => {}
            Err(e) => return Err(e.into()),
        }
    }
    if !known && !in_kernel {
        return Err(io::Error::other(format!("not paired with {dir}")));
    }
    settings::write(|tx| tx.reset(&format!("{DEVICES}/{dir}"))).map_err(io::Error::other)?;
    log!("bluetooth: forgot {}", called(&address, &name));
    Ok(format!("forgot {}\n", called(&address, &name)))
}

/// The addresses of the devices paired with, for completion.
pub fn paired_addresses() -> Vec<String> {
    paired().iter().map(|p| hci::format_address(&p.address)).collect()
}

/// The devices paired with, a line each, for `bluetooth`.
pub fn paired_lines() -> String {
    paired().iter().map(|p| format!("paired: {}\n", called(&p.address, &p.name))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_as_people_write_them() {
        assert_eq!(parse_address("08:84:9D:6E:AD:C7"), Some([0xc7, 0xad, 0x6e, 0x9d, 0x84, 0x08]));
        assert_eq!(parse_address("08849D6EADC7"), None, "without the colons");
        assert_eq!(parse_address("08:84:9D:6E:AD"), None);
    }
}

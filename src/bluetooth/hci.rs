//! HCI over a UART, before the kernel has the controller: commands and their completion as H4
//! packets, and Broadcom's firmware download, which has to happen before the kernel's line
//! discipline is attached.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

/// H4's packet types.
const COMMAND: u8 = 0x01;
const EVENT: u8 = 0x04;
/// The events a command ends with.
const COMMAND_COMPLETE: u8 = 0x0e;
const COMMAND_STATUS: u8 = 0x0f;

pub const RESET: u16 = 0x0c03;
pub const WRITE_LOCAL_NAME: u16 = 0x0c13;
pub const READ_LOCAL_NAME: u16 = 0x0c14;
pub const READ_LOCAL_VERSION: u16 = 0x1001;
/// Broadcom's own: setting the controller's address, its UART's speed, and taking firmware.
pub const BCM_WRITE_ADDRESS: u16 = 0xfc01;
pub const BCM_UART_SPEED: u16 = 0xfc18;
pub const BCM_DOWNLOAD_MINIDRIVER: u16 = 0xfc2e;
pub const BCM_LAUNCH_RAM: u16 = 0xfc4e;

/// How long a command has to complete.
const COMMAND_TIME: Duration = Duration::from_secs(2);

/// A command as H4 sends it.
pub fn packet(opcode: u16, params: &[u8]) -> Vec<u8> {
    let mut out = vec![COMMAND];
    out.extend_from_slice(&opcode.to_le_bytes());
    out.push(params.len() as u8);
    out.extend_from_slice(params);
    out
}

/// Sends a command and waits for it to complete, giving back its return parameters, the
/// status first. A status other than 0 is an error.
pub fn command(port: &mut File, opcode: u16, params: &[u8]) -> io::Result<Vec<u8>> {
    let end = Instant::now() + COMMAND_TIME;
    let context = |e: io::Error| io::Error::new(e.kind(), format!("command {opcode:#06x}: {e}"));
    write(port, &packet(opcode, params), end).map_err(context)?;
    loop {
        let (code, event) = read_event(port, end).map_err(context)?;
        if let Some(result) = completion(opcode, code, &event) {
            return result;
        }
    }
}

/// Sends a command through an HCI socket, while the kernel has the controller, and waits for
/// it to complete as [`command`] does. The socket gives a packet at a time, its type first.
pub fn socket_command(socket: &mut File, opcode: u16, params: &[u8]) -> io::Result<Vec<u8>> {
    let end = Instant::now() + COMMAND_TIME;
    let context = |e: io::Error| io::Error::new(e.kind(), format!("command {opcode:#06x}: {e}"));
    write(socket, &packet(opcode, params), end).map_err(context)?;
    let mut packet = [0u8; 300];
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(context(io::Error::new(io::ErrorKind::TimedOut, "the Bluetooth controller didn't answer")));
        }
        let mut poll = libc::pollfd { fd: socket.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        if unsafe { libc::poll(&mut poll, 1, left.as_millis() as libc::c_int) } < 1 {
            continue;
        }
        let n = match socket.read(&mut packet) {
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
            Err(e) => return Err(context(e)),
        };
        if let [EVENT, code, length, rest @ ..] = &packet[..n]
            && rest.len() >= *length as usize
            && let Some(result) = completion(opcode, *code, &rest[..*length as usize])
        {
            return result;
        }
    }
}

/// `opcode`'s return parameters, if the event `code` with `event` is its completion.
fn completion(opcode: u16, code: u8, event: &[u8]) -> Option<io::Result<Vec<u8>>> {
    match code {
        COMMAND_COMPLETE if event.len() >= 4 && u16::from_le_bytes([event[1], event[2]]) == opcode => Some(match event[3] {
            0 => Ok(event[3..].to_vec()),
            status => Err(io::Error::other(format!("command {opcode:#06x} failed: status {status:#04x}"))),
        }),
        COMMAND_STATUS if event.len() >= 4 && u16::from_le_bytes([event[2], event[3]]) == opcode => Some(match event[0] {
            0 => Ok(vec![0]),
            status => Err(io::Error::other(format!("command {opcode:#06x} failed: status {status:#04x}"))),
        }),
        // Anything else, such as an event from before, isn't this command's.
        _ => None,
    }
}

/// The next event, as its code and parameters, by `end`.
fn read_event(port: &mut File, end: Instant) -> io::Result<(u8, Vec<u8>)> {
    loop {
        let kind = read_byte(port, end)?;
        if kind != EVENT {
            // Not an event: nothing else is expected before the kernel has the controller.
            continue;
        }
        let code = read_byte(port, end)?;
        let length = read_byte(port, end)? as usize;
        let mut params = vec![0; length];
        for byte in &mut params {
            *byte = read_byte(port, end)?;
        }
        return Ok((code, params));
    }
}

/// `bytes` written by `end`, the port being non-blocking: with flow control on, the UART
/// sends nothing while the controller holds CTS off, which it does while unpowered.
fn write(port: &mut File, mut bytes: &[u8], end: Instant) -> io::Result<()> {
    while !bytes.is_empty() {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "the Bluetooth controller didn't take it"));
        }
        let mut poll = libc::pollfd { fd: port.as_raw_fd(), events: libc::POLLOUT, revents: 0 };
        if unsafe { libc::poll(&mut poll, 1, left.as_millis() as libc::c_int) } < 1 {
            continue;
        }
        match port.write(bytes) {
            Ok(n) => bytes = &bytes[n..],
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn read_byte(port: &mut File, end: Instant) -> io::Result<u8> {
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "the Bluetooth controller didn't answer"));
        }
        let mut poll = libc::pollfd { fd: port.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        if unsafe { libc::poll(&mut poll, 1, left.as_millis() as libc::c_int) } < 1 {
            continue;
        }
        let mut byte = [0];
        match port.read(&mut byte) {
            Ok(1) => return Ok(byte[0]),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e),
        }
    }
}

/// The commands in a Broadcom `.hcd` firmware file, which is nothing but HCI commands as
/// opcode, length and parameters, one after another: the RAM written a piece at a time, then
/// launched. `None` if the file is cut off.
pub fn firmware(hcd: &[u8]) -> Option<Vec<(u16, &[u8])>> {
    let mut commands = Vec::new();
    let mut at = 0;
    while at < hcd.len() {
        let header = hcd.get(at..at + 3)?;
        let (opcode, length) = (u16::from_le_bytes([header[0], header[1]]), header[2] as usize);
        commands.push((opcode, hcd.get(at + 3..at + 3 + length)?));
        at += 3 + length;
    }
    Some(commands)
}

/// A Bluetooth address as Amazon keeps it, twelve hex digits, most significant first, ended
/// by a NUL in the device tree, as the controller takes it: least significant byte first.
pub fn address(text: &str) -> Option<[u8; 6]> {
    let text = text.trim_matches(|c: char| c == '\0' || c.is_whitespace());
    if text.len() != 12 {
        return None;
    }
    let mut out = [0; 6];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(10 - 2 * i..12 - 2 * i)?, 16).ok()?;
    }
    Some(out)
}

/// An address as people write it, from the controller's order.
pub fn format_address(address: &[u8; 6]) -> String {
    address.iter().rev().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_is_its_type_opcode_length_and_parameters() {
        assert_eq!(packet(RESET, &[]), [0x01, 0x03, 0x0c, 0x00]);
        assert_eq!(packet(BCM_UART_SPEED, &[0, 0, 0xc0, 0xc6, 0x2d, 0x00]), [0x01, 0x18, 0xfc, 6, 0, 0, 0xc0, 0xc6, 0x2d, 0]);
    }

    #[test]
    fn a_command_completes_with_its_own_opcode_only() {
        assert_eq!(completion(RESET, COMMAND_COMPLETE, &[1, 0x03, 0x0c, 0]).unwrap().unwrap(), [0]);
        assert!(completion(RESET, COMMAND_COMPLETE, &[1, 0x14, 0x0c, 0]).is_none(), "another command's");
        assert!(completion(RESET, COMMAND_COMPLETE, &[1, 0x03, 0x0c, 0x0c]).unwrap().is_err(), "failed");
        assert_eq!(completion(RESET, COMMAND_STATUS, &[0, 1, 0x03, 0x0c]).unwrap().unwrap(), [0]);
        assert!(completion(RESET, 0x05, &[0, 1, 0x03, 0x0c]).is_none(), "not a completion");
    }

    #[test]
    fn firmware_is_commands_one_after_another() {
        let hcd = [0x4c, 0xfc, 2, 0xaa, 0xbb, 0x4e, 0xfc, 4, 1, 2, 3, 4];
        assert_eq!(firmware(&hcd), Some(vec![(0xfc4c, &[0xaa, 0xbb][..]), (BCM_LAUNCH_RAM, &[1, 2, 3, 4][..])]));
        assert_eq!(firmware(&hcd[..4]), None, "cut off");
    }

    #[test]
    fn amazons_address_goes_to_the_controller_backwards() {
        let address = address("08849D6EADC7\0").unwrap();
        assert_eq!(address, [0xc7, 0xad, 0x6e, 0x9d, 0x84, 0x08]);
        assert_eq!(format_address(&address), "08:84:9D:6E:AD:C7");
        assert_eq!(super::address("0884"), None);
    }
}

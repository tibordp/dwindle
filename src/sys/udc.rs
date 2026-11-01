//! A look inside the USB device controller (the i.MX6 OTG core, a ChipIdea
//! controller): its registers, and each endpoint's queue head with the
//! transfer descriptors hanging off it, read through `/dev/mem`. Meant for
//! catching the gadget's transmit side stalling with nothing logged.

use std::fmt::Write as _;
use std::fs;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::time::Duration;

use crate::{log, net};

/// The OTG core's registers; `g_ether` runs on this port.
const BASE: u32 = 0x0218_4000;
#[cfg(feature = "persistence")]
const STALL_DUMP: &str = "/var/local/dwindle/udc-stall.txt";

const REGS: &[(&str, u32)] = &[
    ("USBCMD", 0x140),
    ("USBSTS", 0x144),
    ("USBINTR", 0x148),
    ("FRINDEX", 0x14c),
    ("DEVICEADDR", 0x154),
    ("ENDPTLISTADDR", 0x158),
    ("BURSTSIZE", 0x160),
    ("TXFILLTUNING", 0x164),
    ("ENDPTNAK", 0x178),
    ("ENDPTNAKEN", 0x17c),
    ("PORTSC1", 0x184),
    ("OTGSC", 0x1a4),
    ("USBMODE", 0x1a8),
    ("ENDPTSETUPSTAT", 0x1ac),
    ("ENDPTPRIME", 0x1b0),
    ("ENDPTFLUSH", 0x1b4),
    ("ENDPTSTAT", 0x1b8),
    ("ENDPTCOMPLETE", 0x1bc),
];
const ENDPTCTRL: u32 = 0x1c0;
const DCCPARAMS: u32 = 0x124;

/// Whether `phys..phys + len` lies in RAM. Pointers read out of the
/// controller can be stale garbage on an idle endpoint; following one into
/// unclocked I/O space is an external abort, which kills PID 1.
fn in_ram(phys: u32, len: usize) -> bool {
    let Ok(iomem) = fs::read_to_string("/proc/iomem") else { return false };
    iomem.lines().filter(|l| l.ends_with(": System RAM")).any(|l| {
        let range = l.split(':').next().unwrap_or("").trim();
        let Some((lo, hi)) = range.split_once('-') else { return false };
        let (Ok(lo), Ok(hi)) = (u64::from_str_radix(lo, 16), u64::from_str_radix(hi, 16)) else { return false };
        lo <= phys as u64 && phys as u64 + len as u64 - 1 <= hi
    })
}

/// Reads `words` 32-bit words of physical memory starting at `phys`.
fn peek(phys: u32, words: usize) -> io::Result<Vec<u32>> {
    let mem = fs::OpenOptions::new().read(true).custom_flags(libc::O_SYNC).open("/dev/mem")?;
    let page = phys & !0xfff;
    let len = ((phys - page) as usize + words * 4).next_multiple_of(4096);
    let map = unsafe {
        libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_SHARED, mem.as_raw_fd(), page as libc::off_t)
    };
    if map == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    let start = unsafe { (map as *const u8).add((phys - page) as usize) as *const u32 };
    let values = (0..words).map(|i| unsafe { start.add(i).read_volatile() }).collect();
    unsafe { libc::munmap(map, len) };
    Ok(values)
}

fn stat(name: &str) -> u64 {
    fs::read_to_string(format!("/sys/class/net/{}/statistics/{name}", net::USB_IF))
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

/// Writes one 32-bit word of physical memory.
fn poke(phys: u32, value: u32) -> io::Result<()> {
    let mem = fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_SYNC).open("/dev/mem")?;
    let page = phys & !0xfff;
    let map = unsafe {
        libc::mmap(std::ptr::null_mut(), 4096, libc::PROT_WRITE, libc::MAP_SHARED, mem.as_raw_fd(), page as libc::off_t)
    };
    if map == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    unsafe { ((map as *mut u8).add((phys - page) as usize) as *mut u32).write_volatile(value) };
    unsafe { libc::munmap(map, 4096) };
    Ok(())
}

/// Clears the sticky NAK bits and reads them back after a second: a TX
/// bit coming back means the host is asking that endpoint for data and
/// the controller is refusing it.
fn nak_test() -> String {
    const ENDPTNAK: u32 = BASE + 0x178;
    let result = (|| {
        poke(ENDPTNAK, !0)?;
        let cleared = peek(ENDPTNAK, 1)?[0];
        std::thread::sleep(Duration::from_secs(1));
        Ok::<_, io::Error>((cleared, peek(ENDPTNAK, 1)?[0]))
    })();
    match result {
        Ok((cleared, later)) => format!("ENDPTNAK cleared to {cleared:08x}, 1s later {later:08x}\n"),
        Err(e) => format!("ENDPTNAK test: {e}\n"),
    }
}

/// Everything there is to see, as text. Only safe while the controller is
/// clocked, which it is while a host has it connected.
pub fn dump() -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{}: carrier {}, tx {} packets ({} errors, {} dropped), rx {} packets ({} errors, {} dropped)",
        net::USB_IF,
        net::usb_connected() as u8,
        stat("tx_packets"),
        stat("tx_errors"),
        stat("tx_dropped"),
        stat("rx_packets"),
        stat("rx_errors"),
        stat("rx_dropped"),
    );
    if let Ok(interrupts) = fs::read_to_string("/proc/interrupts") {
        for line in interrupts.lines().filter(|l| l.contains("usb") || l.contains("ehci") || l.contains("arc")) {
            let _ = writeln!(out, "irq {}", line.trim());
        }
    }
    if !net::usb_connected() {
        out.push_str("not connected; the controller may be unclocked, so no registers\n");
        return out;
    }
    let regs = match peek(BASE, 0x200 / 4) {
        Ok(regs) => regs,
        Err(e) => {
            let _ = writeln!(out, "/dev/mem: {e}");
            return out;
        }
    };
    let reg = |offset: u32| regs[offset as usize / 4];
    for (name, offset) in REGS {
        let _ = writeln!(out, "{name:<15} {:08x}", reg(*offset));
    }
    let endpoints = (reg(DCCPARAMS) & 0x1f).clamp(1, 16);
    for ep in 0..endpoints {
        let _ = writeln!(out, "ENDPTCTRL{ep:<6} {:08x}", reg(ENDPTCTRL + 4 * ep));
    }

    // Queue heads: 64 bytes each, out then in for every endpoint. The
    // overlay is the controller's copy of the descriptor it is working on.
    let list = reg(0x158) & !0x7ff;
    if !in_ram(list, endpoints as usize * 2 * 64) {
        let _ = writeln!(out, "queue heads at {list:08x}: not in RAM");
        return out;
    }
    let heads = match peek(list, endpoints as usize * 2 * 16) {
        Ok(heads) => heads,
        Err(e) => {
            let _ = writeln!(out, "queue heads at {list:08x}: {e}");
            return out;
        }
    };
    for ep in 0..endpoints {
        let ctrl = reg(ENDPTCTRL + 4 * ep);
        for (dir, enabled) in [("out", ctrl & 1 << 7 != 0), ("in", ctrl & 1 << 23 != 0)] {
            if !enabled && ep != 0 {
                continue;
            }
            let qh = &heads[(ep as usize * 2 + (dir == "in") as usize) * 16..][..16];
            let _ = writeln!(
                out,
                "ep{ep} {dir}: cap {:08x} current {:08x} next {:08x} token {:08x} buf {:08x}",
                qh[0], qh[1], qh[2], qh[3], qh[4]
            );
            // Walk the descriptors from the one the controller last took.
            let mut td = qh[1] & !0x1f;
            for _ in 0..8 {
                if td == 0 {
                    break;
                }
                if !in_ram(td, 32) {
                    let _ = writeln!(out, "  td {td:08x}: not in RAM");
                    break;
                }
                match peek(td, 8) {
                    Ok(d) => {
                        let _ = writeln!(out, "  td {td:08x}: next {:08x} token {:08x} buf {:08x}", d[0], d[1], d[2]);
                        if d[0] & 1 != 0 {
                            break;
                        }
                        td = d[0] & !0x1f;
                    }
                    Err(e) => {
                        let _ = writeln!(out, "  td {td:08x}: {e}");
                        break;
                    }
                }
            }
        }
    }
    out
}

/// Whether a TCP connection over USB has sent data still waiting for an
/// ack. Connections on other interfaces (Wi-Fi) say nothing about USB.
fn unacked() -> bool {
    // /proc/net/tcp prints the address as the raw u32, in host order.
    let usb = format!("{:08X}:", u32::from_ne_bytes(net::KINDLE_IP.octets()));
    fs::read_to_string("/proc/net/tcp").is_ok_and(|tcp| {
        tcp.lines().skip(1).filter(|line| line.split_whitespace().nth(1).is_some_and(|local| local.starts_with(&usb))).any(|line| {
            line.split_whitespace()
                .nth(4)
                .and_then(|q| q.split(':').next())
                .is_some_and(|tx| u32::from_str_radix(tx, 16).is_ok_and(|n| n > 0))
        })
    })
}

/// A debugging aid, not started at boot: reading `/dev/mem` from PID 1
/// unprompted isn't worth the risk.
///
/// Watches for the transmit side stalling: the host keeps sending, data
/// waits for an ack, and nothing has gone out for a few seconds. Dumps
/// [`dump`] to a file then and again shortly after, once per stall.
pub fn spawn_watch() {
    std::thread::Builder::new()
        .name("udc-watch".into())
        .spawn(|| {
            let (mut tx, mut rx) = (stat("tx_packets"), stat("rx_packets"));
            let mut frozen = 0;
            let mut dumped = false;
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let (tx_now, rx_now) = (stat("tx_packets"), stat("rx_packets"));
                if tx_now != tx || !net::usb_connected() {
                    if dumped && tx_now != tx {
                        log!("udc: transmitting again");
                    }
                    (tx, rx, frozen, dumped) = (tx_now, rx_now, 0, false);
                    continue;
                }
                frozen += 1;
                if dumped || frozen < 3 || rx_now == rx || !unacked() {
                    continue;
                }
                dumped = true;
                log!("udc: nothing sent for {frozen}s with data waiting; dumping");
                let mut text = format!("stall at {:.3}\n{}", super::log::uptime(), dump());
                text.push_str(&nak_test());
                std::thread::sleep(Duration::from_secs(4));
                let _ = write!(text, "\n5s later, at {:.3}\n{}", super::log::uptime(), dump());
                #[cfg(not(feature = "persistence"))]
                log!("udc: {text}");
                #[cfg(feature = "persistence")]
                {
                    let written = fs::File::create(STALL_DUMP).and_then(|mut f| {
                        io::Write::write_all(&mut f, text.as_bytes())?;
                        f.sync_all()
                    });
                    if let Err(e) = written {
                        log!("udc: {STALL_DUMP}: {e}");
                    }
                }
            }
        })
        .expect("spawn udc-watch");
}

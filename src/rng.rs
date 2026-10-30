//! Kernel entropy. Linux 3.0 has no getrandom(2), so crypto crates fall back
//! to /dev/urandom after waiting for /dev/random to become readable, which on
//! an idle device early in boot can take minutes. A seed saved on the
//! previous boot is credited to the pool, then replaced with a fresh one.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;

use crate::log;

pub const SEED: &str = "/var/local/dwindle/random-seed";
const SEED_LEN: usize = 512;

// _IOW('R', 0x03, int[2])
const RNDADDENTROPY: libc::c_ulong = 0x4008_5203;

fn entropy_avail() -> String {
    fs::read_to_string("/proc/sys/kernel/random/entropy_avail")
        .map(|s| s.trim().to_owned())
        .unwrap_or_else(|e| e.to_string())
}

fn credit(seed: &[u8]) -> io::Result<()> {
    // struct rand_pool_info { int entropy_count; int buf_size; __u32 buf[]; }
    let mut info = Vec::with_capacity(8 + seed.len());
    info.extend_from_slice(&((seed.len() * 8) as i32).to_ne_bytes());
    info.extend_from_slice(&(seed.len() as i32).to_ne_bytes());
    info.extend_from_slice(seed);
    let random = OpenOptions::new().write(true).open("/dev/urandom")?;
    if unsafe { libc::ioctl(random.as_raw_fd(), RNDADDENTROPY as _, info.as_ptr()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn read_urandom(buf: &mut [u8]) -> io::Result<()> {
    File::open("/dev/urandom")?.read_exact(buf)
}

fn refresh() -> io::Result<()> {
    let mut seed = [0u8; SEED_LEN];
    read_urandom(&mut seed)?;
    let tmp = format!("{SEED}.tmp");
    let mut file = File::create(&tmp)?;
    file.write_all(&seed)?;
    file.sync_all()?;
    fs::rename(&tmp, SEED)
}

pub fn seed() {
    let before = entropy_avail();
    match fs::read(SEED) {
        Ok(seed) if seed.len() >= 64 => match credit(&seed) {
            Ok(()) => log!("rng: credited {} byte seed (entropy {before} -> {})", seed.len(), entropy_avail()),
            Err(e) => log!("rng: crediting seed: {e}"),
        },
        Ok(_) => log!("rng: seed too short, entropy {before}"),
        Err(e) => log!("rng: no seed ({e}), entropy {before}"),
    }
    // Never credit the same seed twice.
    if let Err(e) = refresh() {
        log!("rng: saving new seed: {e}");
        let _ = fs::remove_file(SEED);
    }
}

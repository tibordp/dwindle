//! The user store: stock's partition for books and documents, a FAT filesystem for
//! anything to keep files on. It's there except while the USB port offers it to a
//! computer as a drive, when it can't be, as both writing to it would wreck it: so
//! code that uses it asks [`path`] each time, and copes with there being none. A
//! [`Change::Store`] says when to look again. Recovery leaves it alone.
//!
//! Something holding files open on it keeps a computer from having it.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::changes::{self, Change};
use crate::sys::looped;
use crate::{log, sys};

/// How it's reached here. The partition is a disk with a partition of its own, for a
/// computer's sake, so that's where the filesystem is, and mounting takes a device that
/// starts there.
const LOOP: &str = "/dev/loop0";
const SECTOR: u64 = 512;
/// On a tmpfs, as the root filesystem stays read-only.
const MOUNT: &str = "/var/run/store";
/// Names as UTF-8, and written out soon rather than when convenient, for a battery-powered
/// thing that can be reset at any time.
/// Apps get at it by being in [`GROUP`], and FAT can't change who owns what, which `quiet`
/// stops being an error for programs that copy a file along with its mode.
const OPTIONS: &str = "utf8,shortname=mixed,flush,uid=0,gid=1000,fmask=0007,dmask=0007,quiet";
/// Those who can use it, and must be as `gid=` above says: the apps importing it.
pub const GROUP: u32 = 1000;

static MOUNTED: AtomicBool = AtomicBool::new(false);

/// The partition.
pub fn device() -> &'static str {
    crate::board::get().disk.store
}

/// Where the filesystem is in the disk starting with `sector`, as an offset and a size in
/// bytes: in its first partition, if that's a FAT one. A computer may have formatted it as
/// having no partitions, in which case it's all of it.
fn filesystem_in(sector: &[u8]) -> (u64, u64) {
    const TABLE: usize = 446;
    if sector.len() < 512 || sector[510..512] != [0x55, 0xaa] || !matches!(sector[TABLE + 4], 0x06 | 0x0b | 0x0c | 0x0e) {
        return (0, 0);
    }
    let word = |at: usize| u64::from(u32::from_le_bytes([sector[at], sector[at + 1], sector[at + 2], sector[at + 3]]));
    (word(TABLE + 8) * SECTOR, word(TABLE + 12) * SECTOR)
}

/// Points the loop device at the filesystem.
fn attach() -> io::Result<()> {
    let mut sector = [0u8; 512];
    File::open(device())?.read_exact_at(&mut sector, 0)?;
    let (offset, size_limit) = filesystem_in(&sector);
    // Writable, or the filesystem would be read-only.
    let partition = File::options().read(true).write(true).open(device())?;
    looped::attach(LOOP, &partition, offset, size_limit, 0, "").map(drop)
}

/// Lets go of the partition.
fn detach() -> io::Result<()> {
    looped::detach(LOOP)
}

/// Where it is, if it's there.
pub fn path() -> Option<&'static Path> {
    MOUNTED.load(Ordering::SeqCst).then(|| Path::new(MOUNT))
}

/// Called by the USB port, once a computer can't get at it.
pub(crate) fn mount() -> io::Result<()> {
    if !cfg!(feature = "apps") || MOUNTED.load(Ordering::SeqCst) {
        return Ok(());
    }
    std::fs::create_dir_all(MOUNT)?;
    let flags = libc::MS_NOATIME | libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
    attach().map_err(|e| io::Error::new(e.kind(), format!("setting up {LOOP}: {e}")))?;
    if let Err(e) = sys::mount(LOOP, MOUNT, "vfat", flags, Some(OPTIONS)) {
        let _ = detach();
        return Err(io::Error::new(e.kind(), format!("mounting {}: {e}", device())));
    }
    MOUNTED.store(true, Ordering::SeqCst);
    log!("store: mounted at {MOUNT}");
    changes::notify(Change::Store);
    Ok(())
}

/// Called by the USB port, before a computer gets at it. It fails if something here is
/// using the store, which stays.
pub(crate) fn unmount() -> io::Result<()> {
    if !MOUNTED.load(Ordering::SeqCst) {
        return Ok(());
    }
    // A chroot's namespace may have it, or its image on it, out of sight of the unmount
    // here: it might be writing, as an app importing the store might.
    #[cfg(feature = "chroots")]
    if let [first, ..] = crate::chroots::holding_store().as_slice() {
        return Err(io::Error::other(format!("chroot {first} is using the user store: chroot stop {first} first")));
    }
    #[cfg_attr(not(feature = "apps"), allow(unused_mut))]
    let mut unmounted = sys::unmount(MOUNT);
    #[cfg(feature = "apps")]
    if unmounted.as_ref().is_err_and(|e| e.raw_os_error() == Some(libc::EBUSY)) && crate::api::stop_holders(MOUNT) > 0 {
        // They've been killed, and the kernel closes their files as they go.
        std::thread::sleep(std::time::Duration::from_millis(200));
        unmounted = sys::unmount(MOUNT);
    }
    unmounted.map_err(|e| {
        if e.raw_os_error() == Some(libc::EBUSY) { io::Error::new(e.kind(), "something on the Kindle is using the user store") } else { e }
    })?;
    MOUNTED.store(false, Ordering::SeqCst);
    if let Err(e) = detach() {
        log!("store: {LOOP}: {e}");
    }
    log!("store: unmounted");
    changes::notify(Change::Store);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disk(kind: u8, start: u32, sectors: u32, signature: [u8; 2]) -> [u8; 512] {
        let mut sector = [0u8; 512];
        sector[446 + 4] = kind;
        sector[446 + 8..446 + 12].copy_from_slice(&start.to_le_bytes());
        sector[446 + 12..446 + 16].copy_from_slice(&sectors.to_le_bytes());
        sector[510..512].copy_from_slice(&signature);
        sector
    }

    #[test]
    fn the_filesystem_is_in_the_first_partition_if_thats_fat() {
        // As it is on this Kindle.
        assert_eq!(filesystem_in(&disk(0x0b, 16, 6_385_648, [0x55, 0xaa])), (8192, 6_385_648 * 512));
        assert_eq!(filesystem_in(&disk(0x83, 16, 100, [0x55, 0xaa])), (0, 0));
        assert_eq!(filesystem_in(&disk(0x0b, 16, 100, [0, 0])), (0, 0));
        assert_eq!(filesystem_in(&[0u8; 100]), (0, 0));
    }
}

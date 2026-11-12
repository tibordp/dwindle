//! Loop devices: a file, or part of one, as a block device that can be mounted. `loop0` is the
//! user store's; chroots take the others as they need them.

use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;

const SET_FD: libc::c_ulong = 0x4c00;
const CLR_FD: libc::c_ulong = 0x4c01;
const SET_STATUS64: libc::c_ulong = 0x4c04;
const GET_STATUS64: libc::c_ulong = 0x4c05;
/// Let go of the file by itself once nothing has the device open, a mount included.
pub const AUTOCLEAR: u32 = 4;

/// `struct loop_info64`.
#[repr(C)]
struct Info {
    device: u64,
    inode: u64,
    rdevice: u64,
    offset: u64,
    size_limit: u64,
    number: u32,
    encrypt_type: u32,
    encrypt_key_size: u32,
    flags: u32,
    file_name: [u8; 64],
    crypt_name: [u8; 64],
    encrypt_key: [u8; 32],
    init: [u64; 2],
}

fn ioctl(file: &File, request: libc::c_ulong, argument: libc::c_ulong) -> io::Result<()> {
    if unsafe { libc::ioctl(file.as_raw_fd(), request as _, argument) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Points `device` at `backing`, from `offset` for `size_limit` bytes (0 for the rest), and
/// returns it open. It's read-only if `backing` was opened so. `name` is the path
/// `/sys/block/loopN/loop/backing_file` shows, cut to 63 bytes.
pub fn attach(device: &str, backing: &File, offset: u64, size_limit: u64, flags: u32, name: &str) -> io::Result<File> {
    let looped = File::options().read(true).write(true).open(device)?;
    ioctl(&looped, SET_FD, backing.as_raw_fd() as libc::c_ulong)?;
    let mut file_name = [0; 64];
    let length = name.len().min(63);
    file_name[..length].copy_from_slice(&name.as_bytes()[..length]);
    let info = Info { device: 0, inode: 0, rdevice: 0, offset, size_limit, number: 0, encrypt_type: 0, encrypt_key_size: 0, flags, file_name, crypt_name: [0; 64], encrypt_key: [0; 32], init: [0; 2] };
    ioctl(&looped, SET_STATUS64, &raw const info as libc::c_ulong).inspect_err(|_| {
        let _ = ioctl(&looped, CLR_FD, 0);
    })?;
    Ok(looped)
}

/// Lets go of the file `device` points at.
pub fn detach(device: &str) -> io::Result<()> {
    ioctl(&File::open(device)?, CLR_FD, 0)
}

/// Whether `device` points at anything.
pub fn in_use(device: &str) -> io::Result<bool> {
    let looped = File::open(device)?;
    let mut info = std::mem::MaybeUninit::<Info>::zeroed();
    match ioctl(&looped, GET_STATUS64, info.as_mut_ptr() as libc::c_ulong) {
        Ok(()) => Ok(true),
        Err(e) if e.raw_os_error() == Some(libc::ENXIO) => Ok(false),
        Err(e) => Err(e),
    }
}

//! Thin wrappers over the syscalls an init needs.

use std::ffi::CString;
use std::io;
use std::path::Path;

fn cstr(s: &str) -> CString {
    CString::new(s).expect("string contains NUL")
}

fn check(ret: libc::c_int) -> io::Result<()> {
    if ret == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

pub fn mount(src: &str, target: &str, fstype: &str, flags: libc::c_ulong, data: Option<&str>) -> io::Result<()> {
    let data = data.map(cstr);
    let data_ptr = data.as_ref().map_or(std::ptr::null(), |d| d.as_ptr().cast());
    check(unsafe {
        libc::mount(cstr(src).as_ptr(), cstr(target).as_ptr(), cstr(fstype).as_ptr(), flags, data_ptr)
    })
}

pub fn mknod(path: &str, block: bool, major: u32, minor: u32) -> io::Result<()> {
    let kind = if block { libc::S_IFBLK } else { libc::S_IFCHR };
    match check(unsafe { libc::mknod(cstr(path).as_ptr(), kind | 0o660, libc::makedev(major, minor)) }) {
        Err(e) if e.raw_os_error() == Some(libc::EEXIST) => Ok(()),
        r => r,
    }
}

pub fn sysctl(name: &str, value: &str) -> io::Result<()> {
    std::fs::write(format!("/proc/sys/{name}"), value)
}

/// Loads a kernel module from a file. `init_module` takes the image from
/// memory; `finit_module` only appeared in Linux 3.8.
pub fn load_module(path: &Path, params: &str) -> io::Result<()> {
    let image = std::fs::read(path)?;
    let params = cstr(params);
    let ret = unsafe { libc::syscall(libc::SYS_init_module, image.as_ptr(), image.len(), params.as_ptr()) };
    if ret == 0 {
        return Ok(());
    }
    match io::Error::last_os_error() {
        e if e.raw_os_error() == Some(libc::EEXIST) => Ok(()),
        e => Err(e),
    }
}

pub fn uname_release() -> String {
    let mut uts: libc::utsname = unsafe { std::mem::zeroed() };
    unsafe { libc::uname(&mut uts) };
    let bytes: Vec<u8> = uts.release.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

pub fn reboot() -> ! {
    unsafe {
        libc::sync();
        libc::reboot(libc::RB_AUTOBOOT);
    }
    // Only reached if the reboot syscall failed; the panic sysctl or the
    // hardware reset are all that's left.
    loop {
        std::thread::park();
    }
}

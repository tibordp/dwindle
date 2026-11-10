//! Thin wrappers over the syscalls an init needs.

pub mod clock;
pub mod control;
pub mod devices;
pub mod input;
#[cfg(feature = "kexec")]
pub mod kexec;
pub mod log;
pub mod looped;
pub mod process;
#[cfg(feature = "chroots")]
pub mod pty;
pub mod rng;
pub mod udc;
#[cfg(feature = "timezones")]
pub mod timezone;
pub mod uevent;
pub mod waveform;

use std::ffi::CString;
use std::io;
use std::path::{Path, PathBuf};

fn cstr(s: &str) -> CString {
    CString::new(s).expect("string contains NUL")
}

fn check(ret: libc::c_int) -> io::Result<()> {
    if ret == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// How much room a filesystem has, in bytes.
pub use dwindle_api::files::{Space, space, write_atomic};

/// Bytes of memory.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Memory {
    pub used: u64,
    pub total: u64,
}

pub fn memory() -> io::Result<Memory> {
    parse_meminfo(&std::fs::read_to_string("/proc/meminfo")?).ok_or_else(|| io::Error::other("unexpected /proc/meminfo"))
}

/// What can't be had back on asking counts as used: not the page cache.
fn parse_meminfo(text: &str) -> Option<Memory> {
    let field = |name: &str| -> Option<u64> {
        let line = text.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))?;
        Some(line.split_whitespace().next()?.parse::<u64>().ok()? * 1024)
    };
    let total = field("MemTotal")?;
    let spare = field("MemFree")? + field("Buffers")? + field("Cached")?;
    Some(Memory { used: total.saturating_sub(spare), total })
}

pub fn mount(src: &str, target: &str, fstype: &str, flags: libc::c_ulong, data: Option<&str>) -> io::Result<()> {
    let data = data.map(cstr);
    let data_ptr = data.as_ref().map_or(std::ptr::null(), |d| d.as_ptr().cast());
    check(unsafe {
        libc::mount(cstr(src).as_ptr(), cstr(target).as_ptr(), cstr(fstype).as_ptr(), flags, data_ptr)
    })
}

/// Goes once nothing has files open on it. Not being mounted is fine.
pub fn unmount(target: &str) -> io::Result<()> {
    match check(unsafe { libc::umount(cstr(target).as_ptr()) }) {
        Err(e) if matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOENT)) => Ok(()),
        r => r,
    }
}

pub fn mknod(path: &str, block: bool, major: u32, minor: u32) -> io::Result<()> {
    let kind = if block { libc::S_IFBLK } else { libc::S_IFCHR };
    match check(unsafe { libc::mknod(cstr(path).as_ptr(), kind | 0o660, libc::makedev(major, minor)) }) {
        Err(e) if e.raw_os_error() == Some(libc::EEXIST) => Ok(()),
        r => r,
    }
}

/// Sets a sysctl. It's written as a line, as writing nothing leaves an empty value
/// unset.
pub fn sysctl(name: &str, value: &str) -> io::Result<()> {
    std::fs::write(format!("/proc/sys/{name}"), format!("{value}\n"))
}

/// Loads a kernel module from a file. `init_module` takes the image from
/// memory; `finit_module` only appeared in Linux 3.8.
pub fn load_module(path: &Path, params: &str) -> io::Result<()> {
    load_module_image(&std::fs::read(path)?, params)
}

/// Loads a kernel module from what's in memory. It being there already is fine.
pub fn load_module_image(image: &[u8], params: &str) -> io::Result<()> {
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

/// Where a module of ours goes: `module` under `/lib/modules/<release>`.
pub fn module_path(module: &str) -> PathBuf {
    Path::new("/lib/modules").join(uname_release()).join(module)
}

/// The node of misc device `name`, made by `module` (see [`module_path`]), which is loaded
/// if there's no node yet. The node's made here, as the uevent for it may not have come.
pub fn misc_device(module: &str, name: &str) -> io::Result<String> {
    let node = format!("/dev/{name}");
    if Path::new(&node).exists() {
        return Ok(node);
    }
    let path = module_path(module);
    load_module(&path, "").map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
    let number_file = format!("/sys/class/misc/{name}/dev");
    let number = std::fs::read_to_string(&number_file)?;
    let (major, minor) = number
        .trim()
        .split_once(':')
        .and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)))
        .ok_or_else(|| io::Error::other(format!("{number_file}: {number:?}")))?;
    mknod(&node, false, major, minor)?;
    Ok(node)
}

/// Unloads a module by name; not being loaded counts as success.
pub fn unload_module(name: &str) -> io::Result<()> {
    let name = cstr(name);
    let ret = unsafe { libc::syscall(libc::SYS_delete_module, name.as_ptr(), libc::O_NONBLOCK) };
    if ret == 0 {
        return Ok(());
    }
    match io::Error::last_os_error() {
        e if e.raw_os_error() == Some(libc::ENOENT) => Ok(()),
        e => Err(e),
    }
}

pub fn remount_root(writable: bool) -> io::Result<()> {
    let mut flags = libc::MS_REMOUNT | libc::MS_NOATIME;
    if !writable {
        flags |= libc::MS_RDONLY;
    }
    mount("/dev/root", "/", "ext3", flags, None)
}

/// Runs `f` with the root filesystem writable, then syncs and makes it
/// read-only again whatever `f` returned.
pub fn with_writable_root<T>(f: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    remount_root(true)?;
    let result = f();
    unsafe { libc::sync() };
    let ro = remount_root(false);
    let value = result?;
    ro.map_err(|e| io::Error::other(format!("done, but / stays writable until reboot: {e}")))?;
    Ok(value)
}

/// The kernel ring buffer, as `dmesg` prints it.
pub fn kernel_log() -> io::Result<String> {
    let size = unsafe { libc::klogctl(10, std::ptr::null_mut(), 0) }; // SYSLOG_ACTION_SIZE_BUFFER
    if size < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut buf = vec![0u8; size as usize];
    let n = unsafe { libc::klogctl(3, buf.as_mut_ptr().cast(), size) }; // SYSLOG_ACTION_READ_ALL
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    buf.truncate(n as usize);
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Names what the next boot runs, once: see `crates/shim`.
const SLOT_FILE: &str = "/etc/dwindle.slot";
/// What's in the main slot.
pub const MAIN_SLOT: &str = "main";

pub fn uname_release() -> String {
    uname(|uts| &uts.release)
}

/// The kernel's build, as `uname -v` has it: its number, options and date.
pub fn uname_version() -> String {
    uname(|uts| &uts.version)
}

fn uname(field: impl Fn(&libc::utsname) -> &[libc::c_char]) -> String {
    let mut uts: libc::utsname = unsafe { std::mem::zeroed() };
    unsafe { libc::uname(&mut uts) };
    let bytes: Vec<u8> = field(&uts).iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The load average over 1, 5 and 15 minutes, and how many processes there are.
pub fn load() -> io::Result<(String, u32)> {
    let text = std::fs::read_to_string("/proc/loadavg")?;
    let words: Vec<&str> = text.split_whitespace().collect();
    let processes = words.get(3).and_then(|w| w.split_once('/')).and_then(|(_, all)| all.parse().ok());
    match (words.get(..3), processes) {
        (Some(load), Some(processes)) => Ok((load.join(" "), processes)),
        _ => Err(io::Error::other(format!("/proc/loadavg: {text:?}"))),
    }
}

/// How much entropy the kernel's pool has, in bits.
pub fn entropy() -> io::Result<u32> {
    std::fs::read_to_string("/proc/sys/kernel/random/entropy_avail")?.trim().parse().map_err(io::Error::other)
}

/// Where a slot's binary is.
pub fn slot_path(slot: &str) -> String {
    format!("/sbin/dwindle.{slot}")
}

/// Boots this slot once on the next boot; without this, the next boot is recovery.
pub fn arm(slot: &str) -> io::Result<()> {
    with_writable_root(|| std::fs::write(SLOT_FILE, slot))
}

/// Whether the next boot would be anything but recovery.
pub fn armed() -> bool {
    Path::new(SLOT_FILE).exists()
}

pub fn reboot() -> ! {
    leave(libc::RB_AUTOBOOT)
}

/// Should the hardware not go off, the kernel ends this process instead,
/// and PID 1 ending is a panic, which reboots.
pub fn power_off() -> ! {
    leave(libc::RB_POWER_OFF)
}

fn leave(how: libc::c_int) -> ! {
    unsafe {
        libc::sync();
        libc::reboot(how);
    }
    // Only reached if the reboot syscall failed; the panic sysctl or the
    // hardware reset are all that's left.
    loop {
        std::thread::park();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_in_use_leaves_out_the_page_cache() {
        let text = "MemTotal:         1000 kB\nMemFree:           500 kB\nBuffers:            10 kB\nCached:             90 kB\nSwapCached:          5 kB\n";
        assert_eq!(parse_meminfo(text), Some(Memory { used: 400 * 1024, total: 1000 * 1024 }));
        assert_eq!(parse_meminfo("MemTotal: 1000 kB\n"), None);
    }
}

//! Thin wrappers over the syscalls an init needs.

pub mod bootimage;
pub mod clock;
pub mod control;
pub mod devices;
pub mod fdt;
pub mod input;
#[cfg(feature = "kexec")]
pub mod kexec;
pub mod log;
pub mod looped;
pub mod modules;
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
use std::path::Path;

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

/// Memory that can't be had back on asking counts as used: not the page cache.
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

/// Loads a kernel module from an image in memory. It being there already is fine.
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

/// Loads a kernel module from an image in memory with its version checks waived: its vermagic
/// and the CRCs of the symbols it imports aren't compared with the kernel's. Only for a module
/// that can't be built for the kernel, and whose build checks it would see the same kernel
/// anyway: Amazon's panel driver on rex, whose kernel has
/// `CONFIG_MODULE_FORCE_LOAD` for it (`modules/README.md`). It being there already is fine.
pub fn load_module_image_unchecked(image: &[u8], params: &str) -> io::Result<()> {
    /// `MODULE_INIT_IGNORE_MODVERSIONS | MODULE_INIT_IGNORE_VERMAGIC`.
    const IGNORE_VERSIONS: libc::c_long = 1 | 2;
    let fd = unsafe { libc::memfd_create(c"module".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let file = unsafe { <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(fd) };
    std::io::Write::write_all(&mut &file, image)?;
    let params = cstr(params);
    let ret = unsafe { libc::syscall(libc::SYS_finit_module, libc::c_long::from(fd), params.as_ptr(), IGNORE_VERSIONS) };
    if ret == 0 {
        return Ok(());
    }
    match io::Error::last_os_error() {
        e if e.raw_os_error() == Some(libc::EEXIST) => Ok(()),
        e => Err(e),
    }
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

/// How readily the kernel picks this process to kill when it runs out of memory, from -1000,
/// never, to 1000, first. Amazon's 2.6.31 has only the older scale, -17 to 15.
pub fn set_oom_score(score: i32) -> io::Result<()> {
    match std::fs::write("/proc/self/oom_score_adj", score.to_string()) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => std::fs::write("/proc/self/oom_adj", oom_adj(score).to_string()),
        result => result,
    }
}

/// The older scale's value for a score: the ends to the ends, as the kernel's own conversion.
fn oom_adj(score: i32) -> i32 {
    if score <= -1000 { -17 } else { score.clamp(-1000, 1000) * 15 / 1000 }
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

/// Names the slot the next boot runs, once: see `crates/shim`.
const SLOT_FILE: &str = "/etc/dwindle.slot";
/// The slot file's name for the main slot.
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

/// The binary a boot that isn't armed runs: see `crates/shim`.
pub const RECOVERY: &str = "/sbin/dwindle.recovery";

/// Where the binary running now was started from, when that isn't the recovery slot.
pub fn started_from() -> Option<std::path::PathBuf> {
    std::fs::read_link("/proc/self/exe").ok().filter(|path| path != Path::new(RECOVERY))
}

/// Whether the recovery slot holds the binary running now.
pub fn is_recovery() -> bool {
    let (Ok(running), Ok(recovery)) = (std::fs::metadata("/proc/self/exe"), std::fs::metadata(RECOVERY)) else {
        return false;
    };
    file_id(&running) == file_id(&recovery)
}

fn file_id(meta: &std::fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (meta.dev(), meta.ino())
}

/// Puts the binary running now in the recovery slot, as a hard link, so that the bytes that
/// become recovery are the ones that booted, with nothing copied or sent again. The previous
/// recovery is kept as `.prev`, as `install` keeps the binary it replaces.
pub fn become_recovery() -> io::Result<()> {
    let running = std::fs::File::open("/proc/self/exe")?;
    let path = std::fs::read_link("/proc/self/exe")?;
    with_writable_root(|| replace_with(&running, &path, Path::new(RECOVERY)))
}

/// Links `path`, which must still be the file `running` has open, over `target`: as `.new`
/// first, then renamed, which the journal makes all or nothing, with a sync on either side.
fn replace_with(running: &std::fs::File, path: &Path, target: &Path) -> io::Result<()> {
    let this = file_id(&running.metadata()?);
    let changed = || io::Error::other(format!("{} has been replaced since this boot, so it isn't the build running now", path.display()));
    if !std::fs::metadata(path).is_ok_and(|meta| file_id(&meta) == this) {
        return Err(changed());
    }
    let new = format!("{}.new", target.display());
    let prev = format!("{}.prev", target.display());
    let _ = std::fs::remove_file(&new);
    std::fs::hard_link(path, &new)?;
    if file_id(&std::fs::metadata(&new)?) != this {
        let _ = std::fs::remove_file(&new);
        return Err(changed());
    }
    if target.exists() {
        let _ = std::fs::remove_file(&prev);
        std::fs::hard_link(target, &prev)?;
    }
    unsafe { libc::sync() };
    std::fs::rename(&new, target)?;
    unsafe { libc::sync() };
    if file_id(&std::fs::metadata(target)?) != this {
        return Err(io::Error::other(format!("{} isn't the build running now after the rename", target.display())));
    }
    Ok(())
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
    // Each step logged, as a hang in any of them leaves only the log to say which.
    crate::log!("syncing the disks");
    unsafe { libc::sync() };
    crate::log!("asking the kernel to {}", if how == libc::RB_POWER_OFF { "power off" } else { "restart" });
    crate::log!("the kernel wouldn't: {}", ask_kernel(how));
    // Only reached if the reboot syscall failed; the panic sysctl or the
    // hardware reset are all that's left.
    loop {
        std::thread::park();
    }
}

/// `reboot(how)`, asked from a child, as stock's reboot command asks: to restart, the kernel
/// maps the asking process's low memory 1:1, which breaks the process's other threads that
/// run while the board's reset code waits, as the Kindle 4's does on its PMIC. Back only if
/// the kernel wouldn't.
pub(crate) fn ask_kernel(how: libc::c_int) -> io::Error {
    match unsafe { libc::fork() } {
        0 => unsafe {
            libc::reboot(how);
            libc::_exit(io::Error::last_os_error().raw_os_error().unwrap_or(1));
        },
        -1 => {
            crate::log!("fork: {}; asking from PID 1", io::Error::last_os_error());
            unsafe { libc::reboot(how) };
            io::Error::last_os_error()
        }
        child => {
            let mut status = 0;
            // Back only if the child is: the reaper may have taken its status first.
            if unsafe { libc::waitpid(child, &mut status, 0) } == child && libc::WIFEXITED(status) {
                io::Error::from_raw_os_error(libc::WEXITSTATUS(status))
            } else {
                io::Error::other("the child asking went without saying why")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_older_oom_scale_keeps_never_and_first() {
        assert_eq!(oom_adj(-1000), -17);
        assert_eq!(oom_adj(1000), 15);
        assert_eq!(oom_adj(0), 0);
        assert_eq!(oom_adj(5000), 15);
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("dwindle-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_running_binary_takes_the_slot_and_the_old_one_is_kept() {
        let dir = scratch("replace");
        let (trial, recovery) = (dir.join("dwindle.trial"), dir.join("dwindle.recovery"));
        std::fs::write(&trial, b"new").unwrap();
        std::fs::write(&recovery, b"old").unwrap();
        let running = std::fs::File::open(&trial).unwrap();
        replace_with(&running, &trial, &recovery).unwrap();
        assert_eq!(std::fs::read(&recovery).unwrap(), b"new");
        assert_eq!(file_id(&std::fs::metadata(&recovery).unwrap()), file_id(&running.metadata().unwrap()));
        assert_eq!(std::fs::read(dir.join("dwindle.recovery.prev")).unwrap(), b"old");
        assert!(!dir.join("dwindle.recovery.new").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_slot_replaced_since_boot_doesnt_become_recovery() {
        let dir = scratch("replaced");
        let (trial, recovery) = (dir.join("dwindle.trial"), dir.join("dwindle.recovery"));
        std::fs::write(&trial, b"booted").unwrap();
        std::fs::write(&recovery, b"old").unwrap();
        let running = std::fs::File::open(&trial).unwrap();
        // As install does: a new file renamed over the slot.
        std::fs::write(dir.join("next"), b"installed since").unwrap();
        std::fs::rename(dir.join("next"), &trial).unwrap();
        assert!(replace_with(&running, &trial, &recovery).is_err());
        assert_eq!(std::fs::read(&recovery).unwrap(), b"old");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn memory_in_use_leaves_out_the_page_cache() {
        let text = "MemTotal:         1000 kB\nMemFree:           500 kB\nBuffers:            10 kB\nCached:             90 kB\nSwapCached:          5 kB\n";
        assert_eq!(parse_meminfo(text), Some(Memory { used: 400 * 1024, total: 1000 * 1024 }));
        assert_eq!(parse_meminfo("MemTotal: 1000 kB\n"), None);
    }
}

//! Booting another kernel in place of this one, which was built without kexec, through our
//! `dwindle_kexec` module: see `modules/README.md`. It goes straight into a slot, with no shim
//! and nothing armed, so a slot that dies there reboots into recovery as at any other boot.

use std::io;
use std::os::fd::AsRawFd;

use crate::{log, sys};

/// Under `/lib/modules/<release>`.
const MODULE: &str = "extra/dwindle_kexec.ko";
/// Ours, built by `modules/build-kernel.sh`, which main boots into in place of Amazon's.
pub const KERNEL: &str = "/boot/zImage";
/// What `uname -v` has in it on ours, as its build says: "#1 PREEMPT dwindle <commit>".
pub const OURS: &str = "dwindle";
/// Where our kernel's modules are. It loads none of Amazon's, so without them it would come
/// up with no USB, no Wi-Fi and no panel.
const MODULES: &str = "/lib/modules/3.0.35-dwindle";
const DEVICE: &str = "dwindle-kexec";

/// `struct dwindle_kexec_load`, in `modules/dwindle_kexec.c`.
#[repr(C)]
struct Load {
    image: u32,
    image_size: u32,
    cmdline: u32,
    cmdline_size: u32,
    mem_start: u32,
    mem_size: u32,
}

/// `_IOW('K', 0, struct dwindle_kexec_load)` and `_IO('K', 1)`.
const LOAD: libc::c_ulong = (1 << 30) | ((std::mem::size_of::<Load>() as libc::c_ulong) << 16) | ((b'K' as libc::c_ulong) << 8);
const EXEC: libc::c_ulong = ((b'K' as libc::c_ulong) << 8) | 1;

fn device() -> io::Result<std::fs::File> {
    let node = sys::misc_device(MODULE, DEVICE)?;
    std::fs::OpenOptions::new().read(true).write(true).open(node)
}

/// Where RAM is, from what `/proc/iomem` says of it.
fn ram(iomem: &str) -> io::Result<(u32, u32)> {
    let line = iomem.lines().find(|l| l.ends_with(" : System RAM")).ok_or_else(|| io::Error::other("no System RAM in /proc/iomem"))?;
    let (from, to) = line.split(' ').next().and_then(|r| r.split_once('-')).ok_or_else(|| io::Error::other(format!("/proc/iomem: {line:?}")))?;
    let parse = |s: &str| u32::from_str_radix(s, 16).map_err(|e| io::Error::other(format!("/proc/iomem: {s:?}: {e}")));
    let (from, to) = (parse(from)?, parse(to)?);
    Ok((from, to - from + 1))
}

/// The panic timeout the kernel starts with, as the shim would set it.
const PANIC: &str = "10";

/// `current`, this kernel's command line, for a kernel to run `slot` itself as PID 1, from the
/// start, in place of the shim.
pub fn command_line(current: &str, slot: &str) -> String {
    let mut words: Vec<&str> = current.split_whitespace().filter(|w| !w.starts_with("init=") && !w.starts_with("panic=")).collect();
    let (panic, init) = (format!("panic={PANIC}"), format!("init={}", sys::slot_path(slot)));
    words.extend([panic.as_str(), init.as_str()]);
    words.join(" ")
}

/// Boots our kernel in place of this one, unless this is it, at boot before anything's been
/// brought up, with the slot this was started as running itself as PID 1. Comes back only if
/// it can't, and the boot then carries on here.
///
/// Also not if this boot came from a kexec already, whatever kernel it's on, as a kernel at
/// [`KERNEL`] that isn't ours would otherwise go round and round. Should ours not come up, the
/// next boot goes through U-Boot and the shim into recovery, from where it can be fixed.
pub fn into_ours() {
    if sys::uname_version().contains(OURS) {
        return;
    }
    let cmdline = match std::fs::read_to_string("/proc/cmdline") {
        Ok(cmdline) => cmdline,
        Err(e) => return log!("kexec: /proc/cmdline: {e}"),
    };
    if cmdline.split_whitespace().any(|w| w.starts_with("init=")) {
        return log!("kexec: this boot came from one, so not again");
    }
    let image = match std::fs::read(KERNEL) {
        Ok(image) => image,
        Err(e) => return log!("kexec: {KERNEL}: {e}; staying on this kernel"),
    };
    if !std::path::Path::new(MODULES).exists() {
        return log!("kexec: {MODULES} isn't there, so {KERNEL} would have no modules; staying on this kernel");
    }
    let exe = std::env::current_exe().ok();
    let slot = exe.as_ref().and_then(|p| p.to_str()?.strip_prefix("/sbin/dwindle.").map(str::to_owned)).unwrap_or_else(|| sys::MAIN_SLOT.to_owned());
    let cmdline = command_line(&cmdline, &slot);
    if let Err(e) = load(&image, &cmdline) {
        return log!("kexec: loading {KERNEL}: {e}; staying on this kernel");
    }
    log!("kexec: into {KERNEL}, {} bytes, as {slot}", image.len());
    unsafe { libc::sync() };
    log!("kexec: {}; staying on this kernel", exec());
}

/// Gets `image`, a zImage, ready to boot with `cmdline`.
pub fn load(image: &[u8], cmdline: &str) -> io::Result<()> {
    let device = device()?;
    let (mem_start, mem_size) = ram(&std::fs::read_to_string("/proc/iomem")?)?;
    let load = Load {
        image: image.as_ptr() as usize as u32,
        image_size: image.len() as u32,
        cmdline: cmdline.as_ptr() as usize as u32,
        cmdline_size: cmdline.len() as u32,
        mem_start,
        mem_size,
    };
    if unsafe { libc::ioctl(device.as_raw_fd(), LOAD as _, &load) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Boots what was loaded. Only comes back if that can't start.
pub fn exec() -> io::Error {
    match device() {
        Ok(device) => {
            unsafe { libc::ioctl(device.as_raw_fd(), EXEC as _) };
            io::Error::last_os_error()
        }
        Err(e) => e,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ram_is_where_iomem_says() {
        let iomem = "02008000-02008fff : imx6q-ecspi.0\n  02008000-02008fff : imx6q-ecspi\n80000000-9fffffff : System RAM\n  8020a000-80674fff : Kernel text\n";
        assert_eq!(ram(iomem).unwrap(), (0x8000_0000, 0x2000_0000));
        assert!(ram("80000000-9fffffff : something else\n").is_err());
    }

    #[test]
    fn a_slot_is_run_from_the_start() {
        let stock = "rootwait log_pos_goal=0x8fff0000 console=ttymxc0,115200 root=/dev/mmcblk0p1 ro quiet";
        let ours = command_line(stock, "main");
        assert_eq!(ours, format!("{stock} panic=10 init=/sbin/dwindle.main"));
        assert_eq!(command_line(&ours, "trial"), format!("{stock} panic=10 init=/sbin/dwindle.trial"));
    }

    #[test]
    fn the_ioctls_are_the_modules() {
        assert_eq!(LOAD, 0x4018_4b00);
        assert_eq!(EXEC, 0x4b01);
    }
}

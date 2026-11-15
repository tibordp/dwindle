//! Booting another kernel in place of this one, which was built without kexec, through our
//! `dwindle_kexec` module: see `modules/README.md`. It goes straight into a slot, with no shim
//! and nothing armed, so a slot that dies there reboots into recovery as at any other boot.

use std::io;
use std::os::fd::AsRawFd;

use crate::sys::modules;
use crate::sys;
#[cfg(feature = "kernel")]
use crate::log;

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

/// `struct dwindle_kexec_load_dt`, for a kernel booted with a device tree.
#[repr(C)]
struct LoadDt {
    image: u32,
    image_size: u32,
    dtb: u32,
    dtb_size: u32,
    mem_start: u32,
    mem_size: u32,
}

/// `_IOW('K', 0, struct dwindle_kexec_load)`, `_IO('K', 1)` and
/// `_IOW('K', 2, struct dwindle_kexec_load_dt)`.
const LOAD: libc::c_ulong = (1 << 30) | ((std::mem::size_of::<Load>() as libc::c_ulong) << 16) | ((b'K' as libc::c_ulong) << 8);
const EXEC: libc::c_ulong = ((b'K' as libc::c_ulong) << 8) | 1;
const LOAD_DT: libc::c_ulong = (1 << 30) | ((std::mem::size_of::<LoadDt>() as libc::c_ulong) << 16) | ((b'K' as libc::c_ulong) << 8) | 2;

fn device() -> io::Result<std::fs::File> {
    let node = modules::misc_device(&modules::KEXEC, DEVICE)?;
    std::fs::OpenOptions::new().read(true).write(true).open(node)
}

/// Where RAM is, from `/proc/iomem`'s System RAM line.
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
/// start, in place of the shim, with the board's `options` for our kernel.
pub fn command_line(current: &str, slot: &str, options: &[&str]) -> String {
    let mut words: Vec<&str> = current.split_whitespace().filter(|w| !w.starts_with("init=") && !w.starts_with("panic=") && !options.contains(w)).collect();
    let (panic, init) = (format!("panic={PANIC}"), format!("init={}", sys::slot_path(slot)));
    words.extend(options);
    words.extend([panic.as_str(), init.as_str()]);
    words.join(" ")
}

/// Why main isn't on the kernel built into dwindle, when [`into_ours`] found it couldn't be.
#[cfg(feature = "kernel")]
static STAYED: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

#[cfg(feature = "kernel")]
pub fn why_not_ours() -> Option<String> {
    STAYED.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Boots the kernel built into this binary in place of the one it's on, at boot before
/// anything's been brought up, with the slot this was started as running itself as PID 1.
/// Comes back only if it can't, and the boot then carries on here, saying why
/// ([`why_not_ours`]): on Amazon's kernel, that's still a way in, with their modules.
///
/// Not from a kernel that came from a kexec already, which would otherwise go round and round.
/// Should ours not come up, the next boot goes through U-Boot and the shim into recovery, from
/// where it can be fixed.
#[cfg(feature = "kernel")]
pub fn into_ours() {
    let why = match modules::Kernel::running() {
        modules::Kernel::Bundled => return,
        modules::Kernel::Other { .. } => "booted on another kernel".to_owned(),
        modules::Kernel::Amazons if !modules::bundle_is_for_this_board() => {
            format!("the kernel built in is for {}, and this is {}", modules::bundle_platform().name(), crate::board::get().platform.name())
        }
        modules::Kernel::Amazons => jump(),
    };
    log!("kexec: {why}; staying on this kernel");
    *STAYED.lock().unwrap_or_else(|e| e.into_inner()) = Some(why);
}

/// Jumps into the kernel built into dwindle, or says why the jump didn't happen.
#[cfg(feature = "kernel")]
fn jump() -> String {
    let cmdline = match std::fs::read_to_string("/proc/cmdline") {
        Ok(cmdline) => cmdline,
        Err(e) => return format!("/proc/cmdline: {e}"),
    };
    if cmdline.split_whitespace().any(|w| w.starts_with("init=")) {
        return "this boot already came from a kexec".to_owned();
    }
    let exe = std::env::current_exe().ok();
    let slot = exe.as_ref().and_then(|p| p.to_str()?.strip_prefix("/sbin/dwindle.").map(str::to_owned)).unwrap_or_else(|| sys::MAIN_SLOT.to_owned());
    let cmdline = command_line(&cmdline, &slot, crate::board::get().our_kernel_options);
    let image = modules::bundle::ZIMAGE;
    if let Err(e) = load(image, &cmdline) {
        return format!("couldn't load the built-in kernel: {e}");
    }
    log!("kexec: into the built-in kernel {}, {} bytes, as {slot}", modules::bundle::ID, image.len());
    unsafe { libc::sync() };
    format!("the jump didn't happen: {}", exec())
}

/// Gets `image`, a zImage, ready to boot with `cmdline`: in a device tree written from this
/// kernel's, on a kernel booted with one, or in ATAGs.
pub fn load(image: &[u8], cmdline: &str) -> io::Result<()> {
    let device = device()?;
    let (mem_start, mem_size) = ram(&std::fs::read_to_string("/proc/iomem")?)?;
    if std::path::Path::new("/proc/device-tree").exists() {
        let dtb = sys::fdt::from_live(cmdline)?;
        let load = LoadDt {
            image: image.as_ptr() as usize as u32,
            image_size: image.len() as u32,
            dtb: dtb.as_ptr() as usize as u32,
            dtb_size: dtb.len() as u32,
            mem_start,
            mem_size,
        };
        if unsafe { libc::ioctl(device.as_raw_fd(), LOAD_DT as _, &load) } < 0 {
            return Err(io::Error::last_os_error());
        }
        return Ok(());
    }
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

/// Boots the loaded kernel. Only comes back if that can't start.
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
        let ours = command_line(stock, "main", &[]);
        assert_eq!(ours, format!("{stock} panic=10 init=/sbin/dwindle.main"));
        assert_eq!(command_line(&ours, "trial", &[]), format!("{stock} panic=10 init=/sbin/dwindle.trial"));
    }

    #[test]
    fn the_boards_options_come_once() {
        let stock = "console=ttymxc0,115200 root=/dev/mmcblk1p8 rootwait quiet";
        let ours = command_line(stock, "main", &["nofalcon"]);
        assert_eq!(ours, format!("{stock} nofalcon panic=10 init=/sbin/dwindle.main"));
        assert_eq!(command_line(&ours, "main", &["nofalcon"]), ours);
    }

    #[test]
    fn the_ioctls_are_the_modules() {
        assert_eq!(LOAD, 0x4018_4b00);
        assert_eq!(EXEC, 0x4b01);
        assert_eq!(LOAD_DT, 0x4018_4b02);
    }
}

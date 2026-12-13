//! `/sbin/init`: the one piece that can't be fixed in place if it's wrong, so it's kept
//! small enough to read in one sitting, and has no dependencies but libc.
//!
//! A slot file naming the slot to boot lasts one boot: it's gone from the disk before that
//! runs, so a slot that dies leads to recovery rather than to itself. With no slot file,
//! or if the slot won't run, it's recovery, which is the last resort: it only changes
//! after running in a slot for long enough to be trusted.
//!
//! This filesystem doesn't promise much after a power cut, and `fdatasync` can't be
//! trusted on this kernel: everything's followed by a whole `sync`. There's no /dev/kmsg
//! this early, so it says nothing: the slot it booted logs where it was started from.
//!
//! Run as a command rather than as PID 1, it's stock's init that's wanted: sysvinit's
//! `reboot` and `halt` run `/sbin/init` with a runlevel, as `telinit`. That goes to stock's
//! init as it is, arguments and all, before anything here is touched.

#![cfg_attr(not(test), no_std, no_main)]

/// A slot's name is part of a path, so it's only ever a plain word.
fn valid(name: &[u8]) -> bool {
    !name.is_empty() && name.len() <= 16 && name.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

fn trim(mut text: &[u8]) -> &[u8] {
    while let [rest @ .., b'\n' | b' ' | b'\r' | b'\t'] = text {
        text = rest;
    }
    text
}

/// The slot a slot file's contents name, if they make sense.
fn slot_named(contents: &[u8]) -> Option<&[u8]> {
    Some(trim(contents)).filter(|name| valid(name))
}

#[cfg(not(test))]
mod boot {
    use core::ffi::{CStr, c_char, c_int};
    use core::ptr::null;

    use super::slot_named;

    const SLOT: &CStr = c"/etc/dwindle.slot";
    const RECOVERY: &CStr = c"/sbin/dwindle.recovery";
    /// Stock's init, as installing kept it, unless `clean --delete` has since removed it.
    const STOCK: &CStr = c"/sbin/init.orig";
    const SLOT_PREFIX: &[u8] = b"/sbin/dwindle.";

    /// Up to `buf`'s worth of a file, if it's there.
    fn read<'a>(path: &CStr, buf: &'a mut [u8]) -> Option<&'a [u8]> {
        unsafe {
            let fd = libc::open(path.as_ptr(), libc::O_RDONLY);
            if fd < 0 {
                return None;
            }
            let n = libc::read(fd, buf.as_mut_ptr().cast(), buf.len());
            libc::close(fd);
            (n >= 0).then(|| &buf[..n as usize])
        }
    }

    fn exists(path: &CStr) -> bool {
        unsafe { libc::access(path.as_ptr(), libc::F_OK) == 0 }
    }

    fn remount_root(writable: bool) -> bool {
        let flags = libc::MS_REMOUNT | libc::MS_NOATIME | if writable { 0 } else { libc::MS_RDONLY };
        unsafe { libc::mount(c"/dev/root".as_ptr(), c"/".as_ptr(), c"ext3".as_ptr(), flags, null()) == 0 }
    }

    /// Takes the slot file off the disk, and returns whether it's gone. A slot that can't
    /// be removed could come back forever, so it isn't booted.
    fn take_slot() -> bool {
        if !remount_root(true) {
            return false;
        }
        unsafe {
            libc::unlink(SLOT.as_ptr());
            libc::sync();
        }
        let gone = !exists(SLOT);
        remount_root(false);
        gone
    }

    /// Runs `path`, which only comes back if it can't.
    fn run(path: &CStr) {
        let argv: [*const c_char; 2] = [path.as_ptr(), null()];
        unsafe { libc::execv(path.as_ptr(), argv.as_ptr()) };
    }

    /// Runs a slot by its name.
    fn run_slot(name: &[u8]) {
        let mut path = [0u8; 64];
        let total = SLOT_PREFIX.len() + name.len();
        if total >= path.len() {
            return;
        }
        path[..SLOT_PREFIX.len()].copy_from_slice(SLOT_PREFIX);
        path[SLOT_PREFIX.len()..total].copy_from_slice(name);
        if let Ok(path) = CStr::from_bytes_until_nul(&path) {
            run(path);
        }
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn main(_argc: c_int, argv: *const *const c_char) -> c_int {
        // A command, not the boot: stock's init takes it, or else recovery.
        if unsafe { libc::getpid() } != 1 {
            unsafe {
                libc::execv(STOCK.as_ptr(), argv);
                libc::execv(RECOVERY.as_ptr(), argv);
            }
            return 127;
        }

        // A dead PID 1 panics the kernel: reboot rather than hang. That's the first thing
        // done, so that nothing after it can leave the device stuck.
        unsafe {
            let mounted = libc::mount(c"proc".as_ptr(), c"/proc".as_ptr(), c"proc".as_ptr(), 0, null()) == 0;
            let fd = libc::open(c"/proc/sys/kernel/panic".as_ptr(), libc::O_WRONLY);
            if fd >= 0 {
                libc::write(fd, b"10\n".as_ptr().cast(), 3);
                libc::close(fd);
            }
            if mounted {
                libc::umount(c"/proc".as_ptr());
            }
        }

        let mut buf = [0u8; 32];
        if let Some(contents) = read(SLOT, &mut buf)
            && take_slot()
            && let Some(name) = slot_named(contents)
        {
            run_slot(name);
        }
        run(RECOVERY);
        // Returning ends PID 1, and so reboots.
        1
    }

    #[panic_handler]
    fn panic(_: &core::panic::PanicInfo) -> ! {
        unsafe { libc::abort() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slot_goes_by_its_name() {
        assert_eq!(slot_named(b"main"), Some(&b"main"[..]));
        assert_eq!(slot_named(b"main\n"), Some(&b"main"[..]));
        assert_eq!(slot_named(b"prev2 \r\n"), Some(&b"prev2"[..]));
    }

    #[test]
    fn a_slot_file_that_makes_no_sense_names_nothing() {
        for nonsense in [&b""[..], b"\n", b"../../bin/sh", b"a/b", b"Main", b"main x", b"waytoolongforanameofaslot", b"\0\0\0\0", b"\xff\xfe"] {
            assert_eq!(slot_named(nonsense), None, "{nonsense:?}");
        }
    }
}

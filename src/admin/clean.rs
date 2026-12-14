//! Clears the disk of the files stock and the jailbreak left: everything on the
//! root and `/var/local` but the paths `docs/filesystem.md` lists. Without being
//! told to delete, it only lists the files that would go.

use std::fmt::Write as _;
use std::fs;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::sys;

/// The paths that stay, with everything inside them. Directories on the way to
/// these stay too.
const KEEP: &[&str] = &[
    // Device nodes for the first process before it has mounted its own `/dev`.
    "/dev/console",
    "/dev/null",
    // Files Amazon's initramfs looks for on the root. The initramfs runs on
    // every boot, updates included.
    "/PRE_GM_DEBUGGING_FEATURES_ENABLED__REMOVE_AT_GMC",
    "/etc/version.txt",
    // Files musl reads.
    "/etc/hosts",
    "/etc/resolv.conf",
    "/etc/services",
    // The boot files, and the firmware and modules the kernel asks for.
    "/boot",
    "/etc/dwindle.slot",
    "/lib/firmware",
    "/lib/modules",
    "/lost+found",
    // Where a rex Kindle's waveform partition is mounted before Amazon's
    // panel driver loads on our kernel.
    "/mnt/wfm",
    // Wi-Fi firmware: the Paperwhite 3's, and rex's.
    "/opt/ar6k",
    "/opt/brcm_4343w",
    "/sbin/init",
    // State.
    "/var/local/apps",
    "/var/local/dwindle",
    "/var/local/lost+found",
];

/// Where something's mounted. The folder has to be there, but the files under
/// the mount can't be reached by anything.
const MOUNT_POINTS: &[&str] = &["/dev", "/proc", "/sys", "/var/local", "/var/run"];

/// Slots, each with its `.prev`.
const SLOTS: &str = "/sbin/dwindle.";

/// Paths in a kept folder that earlier builds left behind.
const LEFTOVERS: &[&str] = &[
    // The waveform's copy, from before it was read from where Amazon keeps it.
    "/lib/firmware/dwindle",
    "/var/local/dwindle/light",
    "/var/local/dwindle/notes",
    "/var/local/dwindle/power",
    "/var/local/dwindle/weather.json",
    "/var/local/dwindle/wifi",
];

/// Files earlier builds put on the root, which this binary has built in: our kernel and its
/// modules, and ours for Amazon's kernel, on the platform the binary's kernel is for. Amazon's own
/// modules stay.
#[cfg(feature = "kernel")]
fn built_in() -> &'static [&'static str] {
    match crate::sys::modules::bundle::PLATFORM {
        "rex" => &[
            "/lib/modules/4.1.15-dwindle",
            "/lib/modules/4.1.15-lab126/extra/dwindle_kexec.ko",
            "/lib/modules/4.1.15-lab126/extra/dwindle_kexec.ko.prev",
        ],
        // Our kernel for the Kindle 4 has been in the binary from the start.
        "yoshi" => &[],
        _ => &[
            "/boot/zImage",
            "/boot/zImage.prev",
            "/lib/modules/3.0.35-dwindle",
            "/lib/modules/3.0.35-lab126/extra/dwindle_buffer.ko",
            "/lib/modules/3.0.35-lab126/extra/dwindle_buffer.ko.prev",
            "/lib/modules/3.0.35-lab126/extra/dwindle_kexec.ko",
            "/lib/modules/3.0.35-lab126/extra/dwindle_kexec.ko.prev",
            "/lib/modules/3.0.35-lab126/extra/gadgetfs-replies.ko",
            "/lib/modules/3.0.35-lab126/extra/gadgetfs-replies.ko.prev",
        ],
    }
}
#[cfg(not(feature = "kernel"))]
fn built_in() -> &'static [&'static str] {
    &[]
}

/// `/var/local` is a filesystem of its own, and walked as one.
const STATE: &str = "/var/local";

/// Where the root is looked at from, with nothing mounted over it.
const UNDERNEATH: &str = "/var/run/clean";

/// Whether `path`, and all that's in it, stays.
fn stays(path: &str) -> bool {
    let within = |dir: &str| path.strip_prefix(dir).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
    let left_over = LEFTOVERS.iter().chain(built_in()).any(|dir| within(dir));
    MOUNT_POINTS.contains(&path) || (!left_over && (path.starts_with(SLOTS) || KEEP.iter().any(|dir| within(dir))))
}

/// The same, for the root, where all `/var/local` is is a place to mount it.
fn stays_on_root(path: &str) -> bool {
    !path.strip_prefix(STATE).is_some_and(|rest| rest.starts_with('/')) && stays(path)
}

/// The root at [`UNDERNEATH`], for as long as this lasts. A bind mount doesn't
/// bring along the mounts under the folder it binds.
struct Underneath;

impl Underneath {
    fn mount() -> io::Result<Underneath> {
        fs::create_dir(UNDERNEATH)?;
        let underneath = Underneath;
        sys::mount("/", UNDERNEATH, "", libc::MS_BIND, None)?;
        // It comes read-only as the root is, and would stay so when the root
        // stops being. Without that it's still only as writable as the root.
        sys::mount("", UNDERNEATH, "", libc::MS_BIND | libc::MS_REMOUNT, None)?;
        Ok(underneath)
    }
}

impl Drop for Underneath {
    fn drop(&mut self) {
        let _ = sys::unmount(UNDERNEATH);
        let _ = fs::remove_dir(UNDERNEATH);
    }
}

#[derive(Default)]
struct Plan {
    /// The entries that go, each before the folder it's in.
    going: Vec<Going>,
    bytes: u64,
    /// The setuid or setgid files that stay.
    setuid: Vec<String>,
}

struct Going {
    /// As it's named on the device.
    name: String,
    path: PathBuf,
    is_dir: bool,
}

impl Plan {
    /// Goes through `dir`, named `name` on the device, staying on `device`.
    /// Returns whether anything in it stays.
    fn walk(&mut self, dir: &Path, name: &str, device: u64, stays: fn(&str) -> bool) -> io::Result<bool> {
        let mut anything_stays = false;
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let child = format!("{name}/{}", entry.file_name().to_string_lossy());
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.dev() != device {
                anything_stays = true;
                continue;
            }
            let inside_stays = meta.is_dir() && self.walk(&path, &child, device, stays)?;
            if stays(&child) || inside_stays {
                anything_stays = true;
                if meta.is_file() && meta.mode() & 0o6000 != 0 {
                    self.setuid.push(child);
                }
            } else {
                if meta.is_file() {
                    self.bytes += meta.size();
                }
                self.going.push(Going { name: child, path, is_dir: meta.is_dir() });
            }
        }
        Ok(anything_stays)
    }

    /// The entries that go from the root, seen at `root`, and `/var/local`, seen at `state`.
    fn of(root: &Path, state: &Path) -> io::Result<Plan> {
        let mut plan = Plan::default();
        plan.walk(root, "", fs::symlink_metadata(root)?.dev(), stays_on_root)?;
        plan.walk(state, STATE, fs::symlink_metadata(state)?.dev(), stays)?;
        Ok(plan)
    }

    /// Removes every entry, carrying on past failures, and returns the failures.
    fn carry_out(&self) -> Vec<String> {
        let remove = |going: &Going| if going.is_dir { fs::remove_dir(&going.path) } else { fs::remove_file(&going.path) };
        let remove = |going: &Going| {
            remove(going).or_else(|e| {
                if e.kind() != io::ErrorKind::PermissionDenied {
                    return Err(e);
                }
                // An entry that won't go may just be marked, or be in a folder that is.
                let _ = unlock(&going.path);
                if let Some(folder) = going.path.parent() {
                    let _ = unlock(folder);
                }
                remove(going)
            })
        };
        self.going.iter().filter_map(|going| remove(going).err().map(|e| format!("{}: {e}", going.name))).collect()
    }
}

/// Clears the immutable and append-only flags, which stop even root from changing `path`:
/// they're how the jailbreak keeps its files through stock's updates. A link can't have
/// them, and isn't opened.
fn unlock(path: &Path) -> io::Result<()> {
    const IMMUTABLE_OR_APPEND_ONLY: libc::c_int = 0x10 | 0x20; // FS_IMMUTABLE_FL, FS_APPEND_FL
    let file = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)?;
    let mut flags: libc::c_int = 0;
    if unsafe { libc::ioctl(file.as_raw_fd(), libc::FS_IOC_GETFLAGS as _, &mut flags) } < 0 {
        return Err(io::Error::last_os_error());
    }
    flags &= !IMMUTABLE_OR_APPEND_ONLY;
    if unsafe { libc::ioctl(file.as_raw_fd(), libc::FS_IOC_SETFLAGS as _, &flags) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Whether the boot binaries are there and are ours, as stock would be gone with nothing
/// to replace it. Ours are programs with [`SLOTS`] in them: the shim makes the slots' paths
/// from it, and recovery's Replace recovery writes to one. Being a program says nothing on
/// the Kindle 4, where stock's init, sysvinit, is one too.
fn can_boot_without_stock(base: &Path) -> io::Result<()> {
    for path in ["sbin/init", "sbin/dwindle.recovery"] {
        let image = fs::read(base.join(path))?;
        if !image.starts_with(b"\x7fELF") || !image.windows(SLOTS.len()).any(|w| w == SLOTS.as_bytes()) {
            return Err(io::Error::other(format!("/{path} isn't a dwindle binary, so the device still needs Amazon's system to boot")));
        }
    }
    Ok(())
}

fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1e6)
}

/// Lists the entries that would go, or with `delete`, removes them.
pub fn run(delete: bool) -> io::Result<String> {
    can_boot_without_stock(Path::new("/"))?;
    let _underneath = Underneath::mount()?;
    let plan = Plan::of(Path::new(UNDERNEATH), Path::new(STATE))?;
    let mut out = String::new();
    let count = plan.going.len();
    if delete {
        let failed = sys::with_writable_root(|| Ok(plan.carry_out()))?;
        // It was stock's user's, and with the setgid bit passed its group on.
        std::os::unix::fs::chown(STATE, Some(0), Some(0))?;
        fs::set_permissions(STATE, fs::Permissions::from_mode(0o755))?;
        for line in &failed {
            let _ = writeln!(out, "{line}");
        }
        let _ = writeln!(out, "removed {} of {count} entries, {}", count - failed.len(), megabytes(plan.bytes));
    } else {
        for going in &plan.going {
            let _ = writeln!(out, "{}", going.name);
        }
        let _ = writeln!(out, "{count} entries, {}; clean --delete removes them", megabytes(plan.bytes));
    }
    for name in &plan.setuid {
        let _ = writeln!(out, "kept, setuid or setgid: {name}");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// A root and a `/var/local`, apart as they are on the device.
    fn tree(test: &str, root: &[&str], state: &[&str]) -> (PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!("dwindle-clean-{}-{test}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (on_root, on_state) = (base.join("root"), base.join("state"));
        for (dir, files) in [(&on_root, root), (&on_state, state)] {
            fs::create_dir_all(dir).unwrap();
            for file in files {
                let path = dir.join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, b"x").unwrap();
            }
        }
        fs::create_dir_all(on_root.join("var/local")).unwrap();
        (on_root, on_state)
    }

    fn remove(root: &Path) {
        fs::remove_dir_all(root.parent().unwrap()).unwrap();
    }

    fn left(base: &Path, dir: &Path, out: &mut BTreeSet<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            out.insert(path.strip_prefix(base).unwrap().to_str().unwrap().to_owned());
            if fs::symlink_metadata(&path).unwrap().is_dir() {
                left(base, &path, out);
            }
        }
    }

    fn all_in(dir: &Path) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        left(dir, dir, &mut out);
        out
    }

    fn set(paths: &[&str]) -> BTreeSet<String> {
        paths.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn what_stays_is_what_is_listed_and_what_is_inside_it() {
        for path in ["/sbin/init", "/sbin/dwindle.main", "/sbin/dwindle.main.prev", "/lib/modules/3.0.35/a.ko", "/var/local/dwindle/settings", "/etc/version.txt", "/dev", "/dev/console", "/proc", "/var/run", "/var/local"] {
            assert!(stays(path), "{path}");
        }
        for path in ["/sbin/init.orig", "/sbin/dwindle", "/sbin/modprobe", "/lib/libc.so", "/libmodules", "/etc/passwd", "/var/local/kmc", "/var/local/eink/images", "/var/local/dwindle/notes/a.txt", "/var/local/dwindle/wifi", "/dev/mmcblk0", "/proc/a", "/var/run/dbus"] {
            assert!(!stays(path), "{path}");
        }
        assert!(stays_on_root("/var/local"));
        assert!(!stays_on_root("/var/local/dwindle/settings"));
    }

    #[test]
    fn whats_built_in_is_left_over_and_amazons_modules_stay() {
        // Our kernel's module folder and Amazon's, and whether earlier builds of the platform
        // put our kernel's files on the root.
        #[cfg(feature = "kernel")]
        let (ours, amazons, built_in) = match crate::sys::modules::bundle::PLATFORM {
            "rex" => ("4.1.15-dwindle", "4.1.15-lab126", true),
            "yoshi" => ("2.6.31-rt11-dwindle", "2.6.31-rt11-lab126", false),
            _ => ("3.0.35-dwindle", "3.0.35-lab126", true),
        };
        #[cfg(not(feature = "kernel"))]
        let (ours, amazons, built_in) = ("3.0.35-dwindle", "3.0.35-lab126", false);
        assert_eq!(stays(&format!("/lib/modules/{ours}/kernel/drivers/usb/gadget/g_ether.ko")), !built_in);
        assert_eq!(stays(&format!("/lib/modules/{amazons}/extra/dwindle_kexec.ko")), !built_in);
        assert!(stays(&format!("/lib/modules/{amazons}/extra/mxc_epdc_eink.ko")));
        assert!(stays(&format!("/lib/modules/{amazons}/kernel/drivers/usb/gadget/g_ether.ko")));
    }

    #[test]
    fn only_the_rest_goes() {
        let (root, state) = tree(
            "rest",
            &["sbin/init", "sbin/init.orig", "sbin/dwindle.main", "lib/libc.so", "lib/modules/3/a.ko", "lib/firmware/a.bin", "lib/firmware/dwindle/epdc.wrf.gz", "usr/java/lib/rt.jar", "opt/amazon/a", "opt/ar6k/fw.bin"],
            &["kmc/bin/gandalf", "eink/images/a", "eink/waveforms/a.wrf.gz", "dwindle/settings", "dwindle/notes/old.txt", "apps/notes/new.txt"],
        );
        let plan = Plan::of(&root, &state).unwrap();
        assert_eq!(plan.carry_out(), Vec::<String>::new());
        assert_eq!(all_in(&root), set(&["lib", "lib/firmware", "lib/firmware/a.bin", "lib/modules", "lib/modules/3", "lib/modules/3/a.ko", "opt", "opt/ar6k", "opt/ar6k/fw.bin", "sbin", "sbin/dwindle.main", "sbin/init", "var", "var/local"]));
        assert_eq!(all_in(&state), set(&["apps", "apps/notes", "apps/notes/new.txt", "dwindle", "dwindle/settings"]));
        remove(&root);
    }

    #[test]
    fn what_is_under_a_mount_goes_but_the_mount_point_stays() {
        let (root, state) = tree(
            "mounts",
            &["dev/console", "dev/null", "dev/mmcblk0", "proc/a", "var/run/dbus/a", "var/local/system/README", "var/local/dwindle/settings"],
            &["dwindle/settings"],
        );
        fs::create_dir(root.join("sys")).unwrap();
        let plan = Plan::of(&root, &state).unwrap();
        assert_eq!(plan.carry_out(), Vec::<String>::new());
        assert_eq!(all_in(&root), set(&["dev", "dev/console", "dev/null", "proc", "sys", "var", "var/local", "var/run"]));
        assert_eq!(all_in(&state), set(&["dwindle", "dwindle/settings"]));
        remove(&root);
    }

    #[test]
    fn a_link_is_removed_and_not_followed() {
        let (root, state) = tree("link", &["sbin/init"], &["dwindle/settings"]);
        std::os::unix::fs::symlink(state.join("dwindle"), root.join("escape")).unwrap();
        let plan = Plan::of(&root, &state).unwrap();
        assert_eq!(plan.going.iter().map(|g| g.name.as_str()).collect::<Vec<_>>(), ["/escape"]);
        assert!(!plan.going[0].is_dir);
        remove(&root);
    }

    #[test]
    fn what_stays_is_reported_if_setuid() {
        let (root, state) = tree("setuid", &["lib/modules/a", "usr/bin/mount"], &[]);
        for file in ["lib/modules/a", "usr/bin/mount"] {
            fs::set_permissions(root.join(file), fs::Permissions::from_mode(0o4755)).unwrap();
        }
        assert_eq!(Plan::of(&root, &state).unwrap().setuid, ["/lib/modules/a"]);
        remove(&root);
    }

    #[test]
    fn stock_is_only_removed_with_our_init_in_place() {
        let (base, _) = tree("boot", &["sbin/init", "sbin/dwindle.recovery"], &[]);
        fs::write(base.join("sbin/init"), b"#!/bin/sh\n/sbin/dwindle.main\n").unwrap();
        fs::write(base.join("sbin/dwindle.recovery"), b"\x7fELF.../sbin/dwindle....").unwrap();
        assert!(can_boot_without_stock(&base).is_err());
        // The Kindle 4's stock init, sysvinit, is a program too.
        fs::write(base.join("sbin/init"), b"\x7fELF.../sbin/init...").unwrap();
        assert!(can_boot_without_stock(&base).is_err());
        fs::write(base.join("sbin/init"), b"\x7fELF.../sbin/dwindle....").unwrap();
        assert!(can_boot_without_stock(&base).is_ok());
        fs::write(base.join("sbin/dwindle.recovery"), b"\x7fELF.../sbin/init...").unwrap();
        assert!(can_boot_without_stock(&base).is_err());
        fs::remove_file(base.join("sbin/dwindle.recovery")).unwrap();
        assert!(can_boot_without_stock(&base).is_err());
        remove(&base);
    }
}

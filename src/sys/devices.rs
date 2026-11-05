//! Device nodes. The kernel has no devtmpfs, so /dev is a tmpfs we populate
//! ourselves: once from sysfs at boot ("coldplug") and then from uevents.

use std::fs;

use crate::{log, sys};

/// Everything else is for root alone.
const FOR_ANYONE: [&str; 4] = ["null", "random", "urandom", "zero"];

/// Creates a node for every device sysfs already knows about.
pub fn coldplug() {
    let mut count = 0;
    for (kind, block) in [("char", false), ("block", true)] {
        let Ok(entries) = fs::read_dir(format!("/sys/dev/{kind}")) else {
            log!("coldplug: /sys/dev/{kind} unreadable");
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some((major, minor)) = parse_dev(&name) else { continue };
            let uevent = fs::read_to_string(entry.path().join("uevent")).unwrap_or_default();
            let devname = uevent
                .lines()
                .find_map(|l| l.strip_prefix("DEVNAME="))
                .map(str::to_owned)
                .or_else(|| fs::read_link(entry.path()).ok()?.file_name().map(|n| n.to_string_lossy().into_owned()));
            if let Some(devname) = devname {
                if create(&devname, block, major, minor) {
                    count += 1;
                }
            }
        }
    }
    log!("coldplug: created {count} device nodes");
}

fn parse_dev(s: &str) -> Option<(u32, u32)> {
    let (major, minor) = s.split_once(':')?;
    Some((major.parse().ok()?, minor.parse().ok()?))
}

/// Creates /dev/<devname>, including any parent directories.
pub fn create(devname: &str, block: bool, major: u32, minor: u32) -> bool {
    let path = format!("/dev/{devname}");
    if let Some(parent) = std::path::Path::new(&path).parent() {
        let _ = fs::create_dir_all(parent);
    }
    match sys::mknod(&path, block, major, minor) {
        Ok(()) => {
            if !block && FOR_ANYONE.contains(&devname) {
                let _ = fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o666));
            }
            true
        }
        Err(e) => {
            log!("mknod {path} ({major}:{minor}): {e}");
            false
        }
    }
}

pub fn remove(devname: &str) {
    let _ = fs::remove_file(format!("/dev/{devname}"));
}

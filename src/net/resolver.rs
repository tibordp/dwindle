//! Name resolution: musl's `getaddrinfo` reads `/etc/resolv.conf` for each
//! lookup, so `std`, tokio and whatever's built on them just work once it says
//! something. On the read-only root that's a symlink to `/var/run/resolv.conf`,
//! so `/var/run` is a tmpfs, written here from the `/net/nameservers` setting if
//! it has any and from the Wi-Fi lease otherwise. USB gives none, by design.

use std::io;
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::sync::Mutex;

use crate::settings::{self, keys};
use crate::{log, sys};

const FILE: &str = "/var/run/resolv.conf";
/// How many name servers musl reads.
const MAX: usize = 3;

/// What the last lease said.
static LEASE: Mutex<Vec<Ipv4Addr>> = Mutex::new(Vec::new());

/// Mounts `/var/run` and keeps the file up to date with the setting from now on.
pub fn start() {
    if let Err(e) = sys::mount("tmpfs", "/var/run", "tmpfs", libc::MS_NOSUID | libc::MS_NODEV, Some("mode=755")) {
        log!("resolver: mount /var/run: {e}");
    }
    settings::watch("/net", write);
    write();
}

/// The Wi-Fi link has these name servers, or none now that it's gone.
pub fn lease(servers: &[Ipv4Addr]) {
    *LEASE.lock().unwrap_or_else(|e| e.into_inner()) = servers.to_vec();
    write();
}

fn write() {
    let chosen = settings::get(&keys::NAMESERVERS).0;
    if chosen.len() > MAX {
        log!("resolver: only the first {MAX} of /net/nameservers will be used");
    }
    let lease: Vec<IpAddr> = LEASE.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|ip| IpAddr::V4(*ip)).collect();
    let result = match contents(&chosen, &lease) {
        Some(text) => sys::write_atomic(Path::new(FILE), text.as_bytes(), 0o644),
        None => std::fs::remove_file(FILE).or_else(|e| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(e) }),
    };
    if let Err(e) = result {
        log!("resolver: {FILE}: {e}");
    }
}

/// What the file says: the name servers chosen if any, else the lease's. With
/// none there's no file, so lookups fail at once rather than ask nobody.
fn contents(chosen: &[IpAddr], lease: &[IpAddr]) -> Option<String> {
    let servers = if chosen.is_empty() { lease } else { chosen };
    (!servers.is_empty()).then(|| servers.iter().map(|s| format!("nameserver {s}\n")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn the_setting_wins_over_the_lease() {
        let (chosen, lease) = ([ip("1.1.1.1"), ip("9.9.9.9")], [ip("192.168.0.1")]);
        assert_eq!(contents(&chosen, &lease).unwrap(), "nameserver 1.1.1.1\nnameserver 9.9.9.9\n");
        assert_eq!(contents(&[], &lease).unwrap(), "nameserver 192.168.0.1\n");
    }

    #[test]
    fn it_stays_when_chosen_with_no_lease_and_goes_with_neither() {
        assert_eq!(contents(&[ip("1.1.1.1")], &[]).unwrap(), "nameserver 1.1.1.1\n");
        assert_eq!(contents(&[], &[]), None);
    }
}

//! Name resolution: musl's `getaddrinfo` reads `/etc/resolv.conf` for each
//! lookup, so `std`, tokio and the libraries built on them just work once it says
//! something. On the read-only root that's a symlink to `/var/run/resolv.conf`,
//! so `/var/run` is a tmpfs, written here. The name servers are the `/net/nameservers`
//! setting's if it has any and the Wi-Fi lease's otherwise. USB gives none, by design.
//!
//! With the stub resolver (the `resolver` feature) the file names the stub alone, which asks
//! those name servers, and `.local` names over mDNS. Without it, as in recovery, it names
//! them, and with none there's no file.

use std::io;
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::sync::Mutex;

use crate::settings::{self, keys};
use crate::{log, sys};

const FILE: &str = "/var/run/resolv.conf";
/// How many name servers musl reads.
#[cfg(not(feature = "resolver"))]
const MAX: usize = 3;

/// The name servers the last lease gave.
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

/// The name servers names are looked up with: those chosen if any, else the lease's.
pub fn upstreams() -> Vec<IpAddr> {
    let chosen = settings::get(&keys::NAMESERVERS).0;
    let lease: Vec<IpAddr> = LEASE.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|ip| IpAddr::V4(*ip)).collect();
    pick(&chosen, &lease)
}

fn pick(chosen: &[IpAddr], lease: &[IpAddr]) -> Vec<IpAddr> {
    if chosen.is_empty() { lease.to_vec() } else { chosen.to_vec() }
}

/// Writes the file again, as something it says has changed.
#[cfg(feature = "resolver")]
pub(super) fn refresh() {
    write();
}

fn write() {
    let servers = upstreams();
    #[cfg(feature = "resolver")]
    let text = {
        super::stub::set_upstreams(&servers);
        Some(stub_contents(super::stub::listening_v6()))
    };
    #[cfg(not(feature = "resolver"))]
    let text = {
        if servers.len() > MAX {
            log!("resolver: only the first {MAX} name servers will be used");
        }
        contents(&servers)
    };
    let result = match text {
        Some(text) => sys::write_atomic(Path::new(FILE), text.as_bytes(), 0o644),
        None => std::fs::remove_file(FILE).or_else(|e| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(e) }),
    };
    if let Err(e) = result {
        log!("resolver: {FILE}: {e}");
    }
}

/// The stub, at both its addresses if it's listening at the IPv6 one.
#[cfg(feature = "resolver")]
fn stub_contents(v6: bool) -> String {
    let mut text = String::new();
    if v6 {
        text.push_str(&format!("nameserver {}\n", super::stub::V6));
    }
    text.push_str(&format!("nameserver {}\n", super::stub::V4));
    text
}

/// The name servers, one a line. With none there's no file, so lookups fail at once
/// rather than ask nobody.
#[cfg(not(feature = "resolver"))]
fn contents(servers: &[IpAddr]) -> Option<String> {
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
        assert_eq!(pick(&chosen, &lease), chosen);
        assert_eq!(pick(&[], &lease), lease);
        assert!(pick(&[], &[]).is_empty());
    }

    #[cfg(not(feature = "resolver"))]
    #[test]
    fn the_file_names_them_and_goes_with_none() {
        assert_eq!(contents(&[ip("1.1.1.1"), ip("9.9.9.9")]).unwrap(), "nameserver 1.1.1.1\nnameserver 9.9.9.9\n");
        assert_eq!(contents(&[]), None);
    }

    #[cfg(feature = "resolver")]
    #[test]
    fn the_file_names_the_stub() {
        assert_eq!(stub_contents(false), "nameserver 127.0.0.53\n");
        assert_eq!(stub_contents(true), "nameserver fd69:2a30:47ff::53\nnameserver 127.0.0.53\n");
    }
}

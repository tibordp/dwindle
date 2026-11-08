//! Every setting there is: its path, type, default and what it is for. A
//! `*` in a path stands for a directory made from it, one per thing (one
//! per Wi-Fi network), named with [`super::name`].

use std::time::Duration;

use std::borrow::Cow;

#[cfg(feature = "timezones")]
use super::Zone;
use super::{Addresses, Entry, Hostname, Key, Text};

pub const LIGHT: Key<u32> = Key::new("/light/level", 1024, "frontlight level when on, 0-4095; it dims to a quarter when idle");

pub const DIM: Key<Option<Duration>> = Key::new("/power/dim", Some(Duration::from_secs(5 * 60)), "idle seconds before the light dims, or never");

pub const SLEEP: Key<Option<Duration>> =
    Key::new("/power/sleep", Some(Duration::from_secs(10 * 60)), "idle seconds before sleeping on battery, or never");

pub const USB_SLEEP: Key<Option<Duration>> = Key::new(
    "/power/usb-sleep",
    None,
    "idle seconds before sleeping on USB power, or never (sleeping drops the USB link)",
);

pub const USB_MODE: Key<crate::usb::Mode> =
    Key::new("/usb/mode", crate::usb::Mode::Network, "what the USB port is to a computer, each time the cable goes in: network, drive, serial or charge");

pub const WIFI_PMK: Key<Option<[u8; 32]>> =
    Key::new("/wifi/networks/*/pmk", None, "the network's WPA2 key, as wpa_passphrase prints it; `wifi join` makes it").secret();

pub const HOSTNAME: Key<Hostname> =
    Key::new("/system/hostname", Hostname(Cow::Borrowed("dwindle")), "what it's called on the network, as NAME.local, and on the screen");

pub const NAMESERVERS: Key<Addresses> = Key::new(
    "/net/nameservers",
    Addresses(Vec::new()),
    "name servers to use instead of what Wi-Fi offers, with DHCP or a fixed address alike, or auto",
);

pub const WIFI_ADDRESS: Key<Option<super::StaticAddress>> = Key::new(
    "/wifi/networks/*/address",
    None,
    "a fixed address on this network, as 192.168.0.64/24 (/24 if left out), or auto to ask for one with DHCP; name servers are /net/nameservers",
);

pub const WIFI_ROUTER: Key<Option<std::net::Ipv4Addr>> =
    Key::new("/wifi/networks/*/router", None, "with a fixed address, where anything not on this network goes, or none to reach only this network");

pub const WIFI_ADDRESS6: Key<Option<super::StaticAddress6>> = Key::new(
    "/wifi/networks/*/address6",
    None,
    "a fixed IPv6 address on this network, as 2a02:8084:2162:c580::64/64 (/64 if left out), or auto to take one from the router's advertisements (SLAAC)",
);

pub const WIFI_ROUTER6: Key<Option<std::net::Ipv6Addr>> =
    Key::new("/wifi/networks/*/router6", None, "with a fixed IPv6 address, where anything not on this network goes over IPv6, or none to reach only this network");

pub const TIME_SERVER: Key<Text> = Key::new("/time/server", Text(Cow::Borrowed("pool.ntp.org")), "the NTP server to set the clock from, or off");

#[cfg(feature = "timezones")]
pub const TIME_ZONE: Key<Zone> = Key::new("/time/zone", Zone(Cow::Borrowed("UTC")), "a zone like Europe/Ljubljana, or a TZ string like CET-1CEST,M3.5.0,M10.5.0/3");

#[cfg(feature = "apps")]
pub const WEATHER_PLACE: Key<Option<super::Place>> = Key::new("/weather/place", None, "where the weather app shows the weather for: latitude, longitude and a name, or nowhere");

#[cfg(feature = "apps")]
pub const PRINT_ENABLED: Key<bool> = Key::new("/print/enabled", true, "whether it's a printer on the network, showing what's printed to it");

#[cfg(feature = "apps")]
pub const VNC_ENABLED: Key<bool> = Key::new("/vnc/enabled", false, "whether anything on the network can see and use the screen with VNC, given the password");

#[cfg(feature = "apps")]
pub const VNC_LOCAL_ONLY: Key<bool> = Key::new("/vnc/local-only", false, "whether VNC only listens on this Kindle itself, to be reached through an SSH tunnel");

#[cfg(feature = "apps")]
pub const VNC_PASSWORD: Key<Text> = Key::new("/vnc/password", Text(Cow::Borrowed("")), "the password for VNC, of which only the first 8 characters count; without one, none is asked for").secret();

#[cfg(feature = "persistence")]
pub const SSH_ENABLED: Key<bool> =
    Key::new("/ssh/enabled", true, "whether SSH listens on port 22; without it, the shell is on a USB serial port, and in recovery");

#[cfg(feature = "persistence")]
pub const SSH_PASSWORD: Key<super::PasswordHash> =
    Key::new("/ssh/password", super::PasswordHash(None), "an Argon2id hash of the password SSH takes besides keys, or none; ssh password sets it").secret();

pub const WIFI_ENABLED: Key<bool> = Key::new("/wifi/enabled", true, "whether the Wi-Fi radio is on");

#[cfg(feature = "chroots")]
pub const CHROOT_IMAGE: Key<Text> =
    Key::new("/chroots/*/image", Text(Cow::Borrowed("")), "the chroot's image, ext3 or squashfs, by its path here, such as /var/run/store/Chroots/alpine.ext3");

#[cfg(feature = "chroots")]
pub const CHROOT_WRITABLE: Key<bool> = Key::new("/chroots/*/writable", true, "whether the chroot's image is mounted read-write; a squashfs one never is");

#[cfg(feature = "chroots")]
pub const CHROOT_USER: Key<Text> =
    Key::new("/chroots/*/user", Text(Cow::Borrowed("")), "whom programs run as in the chroot when nobody says, by name in its /etc/passwd; root if none");

#[cfg(feature = "chroots")]
pub const CHROOT_SYSTEM: Key<Text> =
    Key::new("/chroots/*/system", Text(Cow::Borrowed("")), "what the chroot is, as its /etc/os-release said when it last ran; kept by dwindle");

#[cfg(feature = "chroots")]
pub const CHROOT_MOUNT_SOURCE: Key<Text> = Key::new(
    "/chroots/*/mounts/*/source",
    Text(Cow::Borrowed("")),
    "what's mounted: proc, sys, dev, tmp, resolv, hostname, localtime or store, or a path here to bind",
);

#[cfg(feature = "chroots")]
pub const CHROOT_MOUNT_TARGET: Key<Text> =
    Key::new("/chroots/*/mounts/*/target", Text(Cow::Borrowed("")), "where in the chroot, if not where its source usually goes");

#[cfg(feature = "chroots")]
pub const CHROOT_MOUNT_READONLY: Key<bool> = Key::new("/chroots/*/mounts/*/readonly", false, "whether the chroot can only read it");

pub(super) static ALL: &[&dyn Entry] = &[
    #[cfg(feature = "chroots")]
    &CHROOT_IMAGE,
    #[cfg(feature = "chroots")]
    &CHROOT_WRITABLE,
    #[cfg(feature = "chroots")]
    &CHROOT_USER,
    #[cfg(feature = "chroots")]
    &CHROOT_SYSTEM,
    #[cfg(feature = "chroots")]
    &CHROOT_MOUNT_SOURCE,
    #[cfg(feature = "chroots")]
    &CHROOT_MOUNT_TARGET,
    #[cfg(feature = "chroots")]
    &CHROOT_MOUNT_READONLY,
    &HOSTNAME,
    &NAMESERVERS,
    &TIME_SERVER,
    #[cfg(feature = "timezones")]
    &TIME_ZONE,
    &LIGHT,
    &DIM,
    &SLEEP,
    &USB_SLEEP,
    &USB_MODE,
    &WIFI_ENABLED,
    &WIFI_PMK,
    &WIFI_ADDRESS,
    &WIFI_ROUTER,
    &WIFI_ADDRESS6,
    &WIFI_ROUTER6,
    #[cfg(feature = "apps")]
    &WEATHER_PLACE,
    #[cfg(feature = "apps")]
    &PRINT_ENABLED,
    #[cfg(feature = "apps")]
    &VNC_ENABLED,
    #[cfg(feature = "apps")]
    &VNC_LOCAL_ONLY,
    #[cfg(feature = "apps")]
    &VNC_PASSWORD,
    #[cfg(feature = "persistence")]
    &SSH_ENABLED,
    #[cfg(feature = "persistence")]
    &SSH_PASSWORD,
];

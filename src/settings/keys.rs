//! Every setting there is: its path, type, default and purpose. A
//! `*` in a path stands for a directory made from it, one per thing (one
//! per Wi-Fi network), named with [`super::name`].

use std::time::Duration;

use std::borrow::Cow;

#[cfg(feature = "timezones")]
use super::Zone;
use super::{Addresses, Entry, Hostname, Key, Text};

pub const LIGHT: Key<Option<u32>> = Key::new(
    "/light/level",
    None,
    "frontlight level, from 0 to the frontlight's maximum, which `light` shows, or default for a quarter of it; dims to a quarter when idle",
);

pub const DIM: Key<Option<Duration>> = Key::new("/power/dim", Some(Duration::from_secs(5 * 60)), "idle seconds before the light dims, or never");

pub const SLEEP: Key<Option<Duration>> =
    Key::new("/power/sleep", Some(Duration::from_secs(10 * 60)), "idle seconds before sleeping on battery, or never");

pub const BUTTON: Key<crate::power::ButtonPress> =
    Key::new("/power/button", crate::power::ButtonPress::Sleep, "what the power button does with the screen in use: sleep, or lock the screen with the system running on");

pub const USB_SLEEP: Key<Option<Duration>> = Key::new(
    "/power/usb-sleep",
    None,
    "idle seconds before sleeping on USB power, or never (sleeping drops the USB link)",
);

pub const USB_MODE: Key<crate::usb::Mode> =
    Key::new("/usb/mode", crate::usb::Mode::Network, "how a computer sees the USB port when plugged in: network, drive, serial or charge");

pub const WIFI_PMK: Key<Option<[u8; 32]>> =
    Key::new("/wifi/networks/*/pmk", None, "WPA2 key, as wpa_passphrase prints keys; set by `wifi join`").secret();
pub const WIFI_OPEN: Key<bool> =
    Key::new("/wifi/networks/*/open", false, "an open network, joined with no key; set by `wifi join` with no passphrase");

pub const HOSTNAME: Key<Hostname> =
    Key::new("/system/hostname", Hostname(Cow::Borrowed("dwindle")), "name on the network (NAME.local) and on the screen");

pub const NAMESERVERS: Key<Addresses> = Key::new(
    "/net/nameservers",
    Addresses(Vec::new()),
    "name servers to use, like 1.1.1.1,9.9.9.9, or auto for the ones DHCP gives",
);

pub const WIFI_ADDRESS: Key<Option<super::StaticAddress>> = Key::new(
    "/wifi/networks/*/address",
    None,
    "fixed IPv4 address on this network, like 192.168.0.64/24 (/24 if left out), or auto for DHCP; name servers are in /net/nameservers",
);

pub const WIFI_ROUTER: Key<Option<std::net::Ipv4Addr>> =
    Key::new("/wifi/networks/*/router", None, "gateway for a fixed address, or none to reach only this network");

pub const WIFI_ADDRESS6: Key<Option<super::StaticAddress6>> = Key::new(
    "/wifi/networks/*/address6",
    None,
    "fixed IPv6 address on this network, like 2001:db8::64/64 (/64 if left out), or auto for SLAAC",
);

pub const WIFI_ROUTER6: Key<Option<std::net::Ipv6Addr>> =
    Key::new("/wifi/networks/*/router6", None, "IPv6 gateway for a fixed IPv6 address, or none to reach only this network");

pub const TIME_SERVER: Key<Text> = Key::new("/time/server", Text(Cow::Borrowed("pool.ntp.org")), "NTP server to set the clock from, or off");

#[cfg(feature = "timezones")]
pub const TIME_ZONE: Key<Zone> = Key::new("/time/zone", Zone(Cow::Borrowed("UTC")), "time zone like Europe/Ljubljana, or a TZ string like CET-1CEST,M3.5.0,M10.5.0/3");

#[cfg(feature = "apps")]
pub const WEATHER_PLACE: Key<Option<super::Place>> = Key::new("/weather/place", None, "place for the Weather app, as latitude longitude name (46.05 14.51 Ljubljana), or nowhere");

#[cfg(feature = "apps")]
pub const PRINT_ENABLED: Key<bool> = Key::new("/print/enabled", true, "whether others on the network can print to the Dwindle; the printed pages show in Paper");

#[cfg(feature = "apps")]
pub const VNC_ENABLED: Key<bool> = Key::new("/vnc/enabled", false, "whether others on the network can see and use the screen over VNC");

#[cfg(feature = "apps")]
pub const VNC_LOCAL_ONLY: Key<bool> = Key::new("/vnc/local-only", false, "whether VNC listens only on localhost, for use through an SSH tunnel");

#[cfg(feature = "apps")]
pub const VNC_PASSWORD: Key<Text> = Key::new("/vnc/password", Text(Cow::Borrowed("")), "VNC password, of which only the first 8 characters count; empty for none").secret();

#[cfg(feature = "persistence")]
pub const SSH_ENABLED: Key<bool> =
    Key::new("/ssh/enabled", true, "whether SSH listens on port 22; when off, the shell is still on USB serial and in recovery");

#[cfg(feature = "persistence")]
pub const SSH_PASSWORD: Key<super::PasswordHash> =
    Key::new("/ssh/password", super::PasswordHash(None), "Argon2id hash of a password SSH accepts besides keys, or none; set by `ssh password`").secret();

pub const WIFI_ENABLED: Key<bool> = Key::new("/wifi/enabled", true, "whether the Wi-Fi radio is on");

#[cfg(feature = "chroots")]
pub const CHROOT_IMAGE: Key<Text> =
    Key::new("/chroots/*/image", Text(Cow::Borrowed("")), "full path of the chroot's ext3 or squashfs image, like /var/run/store/Chroots/alpine.ext3");

#[cfg(feature = "chroots")]
pub const CHROOT_WRITABLE: Key<bool> = Key::new("/chroots/*/writable", true, "whether the image is mounted read-write; squashfs never is");

#[cfg(feature = "chroots")]
pub const CHROOT_USER: Key<Text> =
    Key::new("/chroots/*/user", Text(Cow::Borrowed("")), "default user in the chroot: a name from the chroot's /etc/passwd, or a uid like 1000 or 1000:1000; empty for root");

#[cfg(feature = "chroots")]
pub const CHROOT_RELEASE: Key<Text> = Key::new(
    "/chroots/*/release",
    Text(Cow::Borrowed("")),
    "kernel release uname reports in the chroot, like 3.2.0, for software that checks the kernel's version; empty for the real release",
);

#[cfg(feature = "chroots")]
pub const CHROOT_SYSTEM: Key<Text> =
    Key::new("/chroots/*/system", Text(Cow::Borrowed("")), "OS name from the chroot's /etc/os-release, updated each time the chroot runs; set by dwindle");

#[cfg(feature = "chroots")]
pub const CHROOT_MOUNT_SOURCE: Key<Text> = Key::new(
    "/chroots/*/mounts/*/source",
    Text(Cow::Borrowed("")),
    "proc, sys, dev, tmp, resolv, hostname, localtime, store, or a path to bind-mount",
);

#[cfg(feature = "chroots")]
pub const CHROOT_MOUNT_TARGET: Key<Text> =
    Key::new("/chroots/*/mounts/*/target", Text(Cow::Borrowed("")), "path in the chroot; empty for the source's usual place");

#[cfg(feature = "chroots")]
pub const CHROOT_MOUNT_READONLY: Key<bool> = Key::new("/chroots/*/mounts/*/readonly", false, "whether the mount is read-only");

#[cfg(feature = "bluetooth")]
pub const BLUETOOTH_KEY: Key<Option<[u8; 16]>> =
    Key::new("/bluetooth/devices/*/key", None, "link key from pairing with the device; set by `bluetooth pair`").secret();
#[cfg(feature = "bluetooth")]
pub const BLUETOOTH_KEY_TYPE: Key<u32> = Key::new("/bluetooth/devices/*/key-type", 0, "the link key's type, as the controller gave it");
#[cfg(feature = "bluetooth")]
pub const BLUETOOTH_NAME: Key<Text> = Key::new("/bluetooth/devices/*/name", Text(Cow::Borrowed("")), "the device's name, as it gave it when paired");

#[cfg(feature = "bluetooth")]
pub const BLUETOOTH_ENABLED: Key<bool> = Key::new("/bluetooth/enabled", false, "whether Bluetooth is on, for headphones to connect");
#[cfg(feature = "bluetooth")]
pub const SOUND_VOLUME: Key<u32> = Key::new("/sound/volume", 60, "the sound's volume, 0 to 100");

pub(super) static ALL: &[&dyn Entry] = &[
    #[cfg(feature = "chroots")]
    &CHROOT_IMAGE,
    #[cfg(feature = "chroots")]
    &CHROOT_WRITABLE,
    #[cfg(feature = "chroots")]
    &CHROOT_USER,
    #[cfg(feature = "chroots")]
    &CHROOT_RELEASE,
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
    &BUTTON,
    &USB_MODE,
    &WIFI_ENABLED,
    &WIFI_PMK,
    &WIFI_OPEN,
    &WIFI_ADDRESS,
    &WIFI_ROUTER,
    &WIFI_ADDRESS6,
    &WIFI_ROUTER6,
    #[cfg(feature = "bluetooth")]
    &BLUETOOTH_ENABLED,
    #[cfg(feature = "bluetooth")]
    &BLUETOOTH_KEY,
    #[cfg(feature = "bluetooth")]
    &BLUETOOTH_KEY_TYPE,
    #[cfg(feature = "bluetooth")]
    &BLUETOOTH_NAME,
    #[cfg(feature = "bluetooth")]
    &SOUND_VOLUME,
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

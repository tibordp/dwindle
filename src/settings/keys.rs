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

pub const NAMESERVERS: Key<Addresses> =
    Key::new("/net/nameservers", Addresses(Vec::new()), "name servers to use instead of what Wi-Fi offers, or auto; musl reads the first three");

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

pub const WIFI_ENABLED: Key<bool> = Key::new("/wifi/enabled", true, "whether the Wi-Fi radio is on");

pub(super) static ALL: &[&dyn Entry] = &[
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
];

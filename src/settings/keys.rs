//! Every setting there is: its path, type, default and what it is for. A
//! `*` in a path stands for a directory made from it, one per thing (one
//! per Wi-Fi network), named with [`super::name`].

use std::time::Duration;

use super::{Entry, Key};

pub const LIGHT: Key<u32> = Key::new("/light/level", 1024, "frontlight level when on, 0-4095; it dims to a quarter when idle");

pub const DIM: Key<Option<Duration>> = Key::new("/power/dim", Some(Duration::from_secs(5 * 60)), "idle seconds before the light dims, or never");

pub const SLEEP: Key<Option<Duration>> =
    Key::new("/power/sleep", Some(Duration::from_secs(10 * 60)), "idle seconds before sleeping on battery, or never");

pub const USB_SLEEP: Key<Option<Duration>> = Key::new(
    "/power/usb-sleep",
    None,
    "idle seconds before sleeping on USB power, or never (sleeping drops the USB link)",
);

pub const WIFI_PMK: Key<Option<[u8; 32]>> =
    Key::new("/wifi/networks/*/pmk", None, "the network's WPA2 key, as wpa_passphrase prints it; `wifi join` makes it").secret();

pub const WIFI_ENABLED: Key<bool> = Key::new("/wifi/enabled", true, "whether the Wi-Fi radio is on");

pub(super) static ALL: &[&dyn Entry] = &[&LIGHT, &DIM, &SLEEP, &USB_SLEEP, &WIFI_ENABLED, &WIFI_PMK];

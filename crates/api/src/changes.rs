//! `dwindle:changes`: notices that something a screen might show has changed. A notice
//! says only what kind of thing changed, not how.

use std::sync::atomic::Ordering;

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::client::client;

pub const NAME: &str = "dwindle:changes@0.1";
/// `() -> ()`, at once: send notices from now on.
pub const WATCH: u16 = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Change {
    /// The battery, the charger or USB power (a `power_supply` uevent).
    Supply,
    /// A cover closed or opened over the hall sensor.
    Lid,
    /// The frontlight level.
    Light,
    /// A network interface's link went up or down, or its address changed.
    Link,
    /// The USB port's mode changed, or its modules came or went.
    Usb,
    /// The user store came or went.
    Store,
    /// The services offered on the network changed.
    Services,
    /// A printed page arrived.
    Printed,
    /// Wi-Fi's status.
    Wifi,
    /// The device's name.
    Hostname,
    /// The clock was set.
    Time,
    /// A setting, any setting.
    Settings,
    /// A chroot was added, removed, started or stopped, or something being done to one moved on.
    Chroots,
    /// Bluetooth came on or went off, or a device connected or went away.
    Bluetooth,
    /// The sound output came or went.
    Sound,
}

/// Notices from now on. A receiver that falls behind gets `Lagged`: some notices were
/// lost, so look at everything.
pub fn subscribe() -> broadcast::Receiver<Change> {
    let client = client();
    let receiver = client.notices.subscribe();
    if !client.watching.swap(true, Ordering::SeqCst) {
        let watching: Result<(), _> = client.call_now(NAME, WATCH, &());
        if let Err(e) = watching {
            panic!("watching for changes: {e}");
        }
    }
    receiver
}

//! Notices that something a screen might show has changed: services call
//! [`notify`], and whoever shows it [`subscribe`]s and looks again. A
//! notice says only what kind of thing changed, not how.

use std::sync::LazyLock;

use tokio::sync::broadcast;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// The battery, the charger or USB power (a `power_supply` uevent).
    Supply,
    /// A cover closed or opened over the hall sensor.
    Lid,
    /// The frontlight level.
    Light,
    /// A network interface's link went up or down, or its address changed.
    Link,
    /// What the USB port is, or its modules came or went.
    Usb,
    /// The user store came or went.
    Store,
    /// What's offered on the network changed.
    Services,
    /// A printed page arrived.
    Printed,
    /// Wi-Fi's status.
    Wifi,
    /// What the device is called.
    Hostname,
    /// The clock was set.
    Time,
    /// A setting, any setting.
    Settings,
}

static TX: LazyLock<broadcast::Sender<Change>> = LazyLock::new(|| broadcast::channel(64).0);

pub fn notify(change: Change) {
    // Nobody listening is fine.
    let _ = TX.send(change);
}

/// Notices from now on. A receiver that falls behind gets `Lagged`: some
/// notices were lost, so look at everything.
pub fn subscribe() -> broadcast::Receiver<Change> {
    TX.subscribe()
}

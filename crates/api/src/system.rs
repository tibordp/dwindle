//! `dwindle:system`: the system as a whole.

use std::path::PathBuf;

use crate::client::client;
use crate::wire::Error;

pub const NAME: &str = "dwindle:system@0.1";
/// `() -> String`, at once.
pub const HOSTNAME: u16 = 0;
/// `() -> ()`, once it's on the panel.
pub const SHOW_ASLEEP: u16 = 1;

/// The settings app's name, for those wanting to send someone there.
pub const SETTINGS_APP: &str = "settings";

/// A request from an app or a system layer, for an action it can't take itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// Back to the first app.
    Home,
    /// Bring this app to the front.
    Open(&'static str),
    PowerMenu,
    CancelPower,
    /// Lock the screen, with the system running on.
    Lock,
    /// Arm, and reboot into dwindle.
    Reboot,
    /// Arm, and turn off: the next boot, by the power button, is dwindle's.
    PowerOff,
    /// Reboot without arming, which comes up in recovery.
    Recovery,
    /// Start the app in front again, after it stopped by itself.
    Reopen,
    /// Back to the app this one was opened from, or else the first.
    Back,
    /// This one of those being offered, for the system's own question.
    Choose(usize),
    /// None of those being offered.
    ChooseNone,
    /// Ask this app to stop, as going to the back does for an app that doesn't keep
    /// running there. The app is killed if it hasn't stopped a second later. Only the system
    /// sheet asks.
    Close(&'static str),
    /// Kill the process of this app at once. Only the system sheet asks.
    Kill(&'static str),
}

/// Where this app keeps its own files: nobody else can get at it, and it stays across
/// boots.
pub fn data_dir() -> PathBuf {
    std::env::var_os("DWINDLE_DATA").map_or_else(std::env::temp_dir, PathBuf::from)
}

/// The device's name.
pub fn hostname() -> String {
    client().call_now(NAME, HOSTNAME, &()).unwrap_or_else(|e| panic!("the hostname: {e}"))
}

/// Gets the frame the app in front has just painted on to the panel, even if the system is
/// asleep, for an app that keeps itself current through a quiet wake. Keep the wake until
/// this returns.
pub async fn show_asleep() -> Result<(), Error> {
    client().call(NAME, SHOW_ASLEEP, &()).await
}

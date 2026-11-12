//! Notices that something a screen might show has changed: services call
//! [`notify`], and whoever shows it [`subscribe`]s and looks again. A
//! notice names only the kind of thing that changed, not how.

use std::sync::LazyLock;

use tokio::sync::broadcast;

pub use dwindle_api::changes::Change;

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

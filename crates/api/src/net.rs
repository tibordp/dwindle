//! `dwindle:net`: the network, as far as an app needs to know.

use std::time::Duration;

use crate::client::client;
use crate::wire::Error;

pub const NAME: &str = "dwindle:net@0.1";
/// `(within) -> String`, once there's a network, with what the interface is called.
pub const ONLINE: u16 = 0;

/// Waits up to `within` for there to be a network.
pub async fn online(within: Duration) -> Result<String, Error> {
    client().call(NAME, ONLINE, &within).await
}

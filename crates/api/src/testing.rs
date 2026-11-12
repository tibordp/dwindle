//! A host for tests of code that uses the interfaces: it answers the calls answered at once,
//! as a system with nothing set and no store would, and leaves the rest waiting.

use std::sync::{Arc, Once, OnceLock};

use crate::client::{self, Client};
use crate::wire::{self, FromHost, ToHost};
use crate::{changes, clock, power, print, settings, store, system};

/// Puts it in place, if it isn't already.
pub fn install() {
    static ONCE: Once = Once::new();
    static CLIENT: OnceLock<Arc<Client>> = OnceLock::new();
    ONCE.call_once(|| {
        let made = Client::new(Box::new(|message, _| {
            let ToHost::Call { id, interface, method, .. } = message else { return };
            let result = match (interface.as_str(), method) {
                (power::NAME, power::HOLD | power::SET_NEEDS | power::AT_MOST) | (changes::NAME, changes::WATCH) => wire::to_bytes(&()),
                (clock::NAME, clock::ZONE_AT) => wire::to_bytes(&(0i32, "UTC")),
                (system::NAME, system::HOSTNAME) => wire::to_bytes(&"dwindle"),
                (system::NAME, system::SHOW_ASLEEP) => wire::to_bytes(&()),
                (store::NAME, store::PATH) => wire::to_bytes(&None::<String>),
                (settings::NAME, settings::GET) => wire::to_bytes(&None::<String>),
                (settings::NAME, settings::SET) => wire::to_bytes(&()),
                (print::NAME, print::ENABLED) => wire::to_bytes(&true),
                _ => return,
            };
            CLIENT.get().expect("it's there").receive(FromHost::Reply { id, result: Ok(result) }, Vec::new());
        }));
        let _ = CLIENT.set(made.clone());
        client::install(made);
    });
}

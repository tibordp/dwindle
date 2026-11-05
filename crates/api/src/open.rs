//! `dwindle:open`: opening a file with whichever app takes that kind. The asker doesn't
//! say which and needn't know: PID 1 picks, or asks if there are several, and the app
//! gets the open file, not a path, so it needs no access to where it came from.

use std::fs::File;

use crate::client::client;
pub use crate::wire::Error;

pub const NAME: &str = "dwindle:open@0.1";
/// `(name) -> ()`, with the file alongside, once it's with an app.
pub const FILE: u16 = 0;

/// Opens `file`, called `name`, whose extension says what kind it is. An app takes its
/// place, until it asks to go back. [`Error::NoProvider`] says nothing takes that kind.
pub async fn file(file: File, name: &str) -> Result<(), Error> {
    client().call_with_fds(NAME, FILE, &name, vec![file.into()]).await
}

/// A file this app's been given.
pub struct Opened {
    pub name: String,
    pub file: File,
}

/// The next file this app's given, for an app that exports this.
pub async fn next() -> Opened {
    let client = client();
    loop {
        if let Some(opened) = client.take_opened() {
            return opened;
        }
        // One coming after that look leaves a permit, for this to find at once.
        client.opened_ready.notified().await;
    }
}

//! `dwindle:store`: the user store, which is there except while a computer has it. A
//! [`crate::changes::Change::Store`] says when to look again.

use std::path::PathBuf;

use crate::client::client;

pub const NAME: &str = "dwindle:store@0.1";
/// `() -> Option<String>`, at once.
pub const PATH: u16 = 0;

/// Where it is, if it's there.
pub fn path() -> Option<PathBuf> {
    let path: Option<String> = client().call_now(NAME, PATH, &()).unwrap_or_else(|e| panic!("the store: {e}"));
    path.map(PathBuf::from)
}

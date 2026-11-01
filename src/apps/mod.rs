//! The screen apps: component trees, each run as a tokio task by
//! [`crate::ui`].

pub mod launcher;
pub mod sheet;
mod sketch;
mod status;
mod widgets;

use crate::ui::App;

/// The apps, the first in front at start.
pub fn list() -> Vec<App> {
    vec![
        App { name: launcher::NAME, root: launcher::root, zzz: true },
        App { name: "status", root: status::root, zzz: true },
        App { name: "sketch", root: sketch::root, zzz: false },
        App { name: "widgets", root: widgets::root, zzz: false },
    ]
}

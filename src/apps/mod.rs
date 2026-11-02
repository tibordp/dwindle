//! The screen apps: component trees, each run as a tokio task by
//! [`crate::ui`].

#[cfg(feature = "apps")]
pub mod launcher;
mod settings;
pub mod sheet;
#[cfg(feature = "apps")]
mod sketch;
mod status;
#[cfg(feature = "apps")]
mod widgets;

use crate::ui::App;

/// What the system sheet's gear opens.
pub const SETTINGS: &str = "settings";

/// The apps, the first in front at start.
pub fn list() -> Vec<App> {
    vec![
        #[cfg(feature = "apps")]
        App { name: launcher::NAME, root: launcher::root, zzz: true, repaints_for_sleep: false },
        App { name: "status", root: status::root, zzz: true, repaints_for_sleep: false },
        App { name: SETTINGS, root: settings::root, zzz: true, repaints_for_sleep: false },
        #[cfg(feature = "apps")]
        App { name: "sketch", root: sketch::root, zzz: false, repaints_for_sleep: true },
        #[cfg(feature = "apps")]
        App { name: "widgets", root: widgets::root, zzz: false, repaints_for_sleep: false },
    ]
}

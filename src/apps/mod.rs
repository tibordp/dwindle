//! The screen apps. Each is a self-contained tokio task: it gets events
//! from its [`crate::ui::Handle`], draws through it, and reads whatever
//! services it shows.

mod sketch;
mod status;

use crate::ui;

/// Registers the apps with the UI, the status page first, and starts their
/// tasks. Call inside the runtime, before [`ui::run`].
pub fn spawn() {
    tokio::spawn(status::run(ui::register("status")));
    tokio::spawn(sketch::run(ui::register("sketch")));
}

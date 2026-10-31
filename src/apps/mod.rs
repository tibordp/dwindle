//! The screen apps. Each is self-contained: it draws through
//! [`crate::ui::Ui`] and reads whatever services it shows.

mod sketch;
mod status;

pub use sketch::Sketch;
pub use status::Status;

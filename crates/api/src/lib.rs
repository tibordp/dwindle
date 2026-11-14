//! The requests an app can make of the system: interfaces with typed calls, which work the
//! same whether the app runs in PID 1 or in a process of its own.
//!
//! An app declares which interfaces it imports, and PID 1 serves it only those. A
//! resource handed out lasts as long as its [`client::Handle`], and if the app dies, PID 1
//! lets go of everything the app held, so a crash can't leave the system stuck awake.
//!
//! Calls go by interface name and method number ([`wire`]), as other interfaces can come
//! from elsewhere than the system. Some are answered at once and can be waited on from
//! anywhere, even while painting; the rest are futures, and dropping one cancels the call.

pub mod changes;
pub mod chroot;
pub mod client;
pub mod clock;
#[cfg(feature = "https")]
pub mod cookies;
pub mod files;
#[cfg(feature = "https")]
pub mod http;
pub mod net;
pub mod open;
pub mod power;
#[cfg(feature = "print")]
pub mod print;
#[cfg(feature = "print")]
pub mod raster;
pub mod services;
pub mod settings;
pub mod sound;
pub mod store;
pub mod system;
#[cfg(feature = "testing")]
pub mod testing;
pub mod wire;

/// A line for the log, from an app. In a process of its own, the app's stderr goes
/// there, and PID 1 adds who said it.
#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { eprintln!($($arg)*) };
}

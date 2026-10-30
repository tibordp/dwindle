//! dwindle: a single-process userland for the Kindle Paperwhite 3.
//!
//! The binary (`src/main.rs`) is PID 1; this library is everything it is
//! built from, usable on its own: the E Ink panel, text and touch, battery,
//! frontlight, clock, suspend, USB networking and the SSH console.

pub mod backlight;
pub mod clock;
pub mod console;
pub mod control;
pub mod devices;
pub mod dhcp;
pub mod display;
pub mod input;
pub mod log;
pub mod net;
pub mod power;
pub mod rng;
pub mod screen;
pub mod sftp;
pub mod ssh;
pub mod sys;
pub mod text;
pub mod touch;
pub mod uevent;

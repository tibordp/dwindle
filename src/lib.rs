//! dwindle: the userland for the Kindle Paperwhite 3.
//!
//! The binary (`src/main.rs`) is PID 1, and some of the apps, each in a process of its
//! own; this library is everything it is built from, usable on its own.
//!
//! - `sys`: the kernel and the boot plumbing: syscalls, device nodes,
//!   uevents and firmware, entropy, the log, the clock, input devices, the
//!   ways out (dead-man timer, power button, reaping), and a look inside
//!   the USB controller.
//! - `net`: interfaces and routes, USB networking and its DHCP server,
//!   generic netlink, Wi-Fi, mDNS, SNTP and name lookups.
//! - `usb`, `store`: the USB port's mode, and the user store.
//! - `power`: the controller that decides sleep, the light and Wi-Fi
//!   power saving from the holds everything else takes, the timers that wake
//!   the system, and the hardware: battery, charger, CPU, frontlight.
//! - `settings`: the values kept across boots.
//! - `ui`: the E Ink panel, fonts, the touchscreen, and the framework
//!   screen apps run in; `apps`: the table of apps, and those in PID 1. `changes` tells
//!   them when the data they show changed.
//! - `api`: PID 1's side of `dwindle-api`, the requests apps make of the system.
//! - `service`: the table of background services, and the way down.
//! - `admin`: the shell, carried by SSH (with SFTP).
//! - `print`, `vnc`: a printer on the network, and the screen over VNC.
//!
//! `docs/architecture.md` has how it all fits together.

/// The commit this was built from, with "-dirty" if the tree had changes that aren't in it.
pub const BUILD: &str = env!("DWINDLE_BUILD");

pub mod admin;
#[cfg(feature = "apps")]
pub mod api;
pub mod board;
#[cfg(feature = "bluetooth")]
pub mod bluetooth;
pub mod apps;
pub mod changes;
#[cfg(feature = "chroots")]
pub mod chroots;
pub mod net;
pub mod power;
#[cfg(feature = "apps")]
pub mod print;
pub mod service;
pub mod settings;
#[cfg(all(feature = "apps", feature = "bluetooth"))]
pub mod sound;
pub mod store;
pub mod sys;
pub mod ui;
pub mod usb;
#[cfg(feature = "apps")]
pub mod vnc;

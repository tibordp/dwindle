//! dwindle: a single-process userland for the Kindle Paperwhite 3.
//!
//! The binary (`src/main.rs`) is PID 1; this library is everything it is
//! built from, usable on its own.
//!
//! - Services: the E Ink panel (`display`, `text`), input (`input`,
//!   `touch`), `backlight`, `clock`, networking (`net`, `dhcp`, `wifi`,
//!   `netlink`), `log`, and the boot plumbing (`sys`, `devices`,
//!   `uevent`, `rng`, `control`); `udc` looks inside the USB controller.
//!   `changes` tells screens when what they show changed; `settings` is
//!   what is kept across boots.
//! - `power`: the controller that decides sleep, the light and Wi-Fi
//!   power saving from what everything else holds, and the timers that
//!   wake the system.
//! - `ui`: the framework screen apps run in; `apps`: the apps, as tasks.
//! - `shell`: the command interpreter, carried by `ssh` (with `sftp`).

pub mod apps;
pub mod backlight;
pub mod changes;
pub mod clock;
pub mod control;
pub mod devices;
pub mod dhcp;
pub mod display;
pub mod input;
pub mod log;
pub mod net;
pub mod netlink;
pub mod power;
pub mod rng;
pub mod sftp;
pub mod settings;
pub mod shell;
pub mod ssh;
pub mod sys;
pub mod text;
pub mod touch;
pub mod udc;
pub mod ui;
pub mod uevent;
pub mod wifi;

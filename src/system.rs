//! System-wide sequences that span several services.

use std::time::Duration;

use crate::{clock, log, net, power, ui};

/// Puts the system to sleep until the power button, or `wake` from now.
///
/// A banner on the screen says it is asleep. The kernel refuses to suspend
/// while the USB stack is attached to a host, so with USB power present the
/// stack is unloaded for the duration: the host sees the Kindle unplugged
/// until it wakes.
pub fn sleep(wake: Option<Duration>) {
    let since = clock::Civil::from_unix(clock::now());
    let note = format!("asleep since {:02}:{:02} UTC; press power to wake", since.hour, since.minute);
    if let Err(e) = ui::banner(Some(&note)) {
        log!("suspend: banner: {e}");
    }
    log!("suspend: going to sleep{}", wake.map_or(String::new(), |d| format!(" for {}s", d.as_secs())));
    let usb = power::usb_power().unwrap_or(true);
    if usb {
        net::usb_down();
    }
    match power::suspend(wake) {
        Ok(slept) => log!(
            "suspend: woke after {:.1}s ({})",
            slept.duration.as_secs_f32(),
            if slept.by_alarm { "alarm" } else { "not the alarm" }
        ),
        Err(e) => log!("suspend: {e}"),
    }
    if usb {
        net::usb_up();
    }
    if let Err(e) = ui::banner(None) {
        log!("suspend: banner: {e}");
    }
    ui::resumed();
}

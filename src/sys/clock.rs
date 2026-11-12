//! Wall-clock time. The kernel sets the system clock from `rtc0` (the PMIC's
//! RTC) at boot; [`set`] updates both. Those and the log are UTC; [`local`] is
//! the time shown on screen.

use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::time::Duration;

const RTC: &str = "/dev/rtc0";
// _IOW('p', 0x0a, struct rtc_time), a 36-byte struct.
const RTC_SET_TIME: libc::c_ulong = 0x4024_700a;

#[repr(C)]
struct RtcTime {
    sec: i32,
    min: i32,
    hour: i32,
    mday: i32,
    mon: i32,
    year: i32,
    wday: i32,
    yday: i32,
    isdst: i32,
}

const _: () = assert!(size_of::<RtcTime>() == 36);

pub use dwindle_api::clock::{Civil, Local, days_in_month, now, now_precise, since_boot};

/// `2026-10-30 23:09:03 UTC`.
pub fn format(t: i64) -> String {
    format!("{} UTC", Civil::from_unix(t))
}

/// The offset from UTC in seconds at Unix time `t` in the time zone set, and the zone's
/// name then.
pub fn zone_at(t: i64) -> (i32, String) {
    #[cfg(feature = "timezones")]
    return super::timezone::at(t);
    #[cfg(not(feature = "timezones"))]
    {
        let _ = t;
        (0, "UTC".to_owned())
    }
}

/// Unix time `t` in the time zone set.
pub fn local(t: i64) -> Local {
    let (offset, zone) = zone_at(t);
    Local { civil: Civil::from_unix(t + offset as i64), zone }
}

/// `2026-10-30 23:09:03 CET`.
pub fn format_local(t: i64) -> String {
    let l = local(t);
    format!("{} {}", l.civil, l.zone)
}

/// Sets the system clock and the RTC to `t` (Unix seconds).
pub fn set(t: i64) -> io::Result<()> {
    set_precise(Duration::from_secs(t.max(0) as u64))
}

/// Sets the system clock to `t` since the Unix epoch, and the RTC to the second.
pub fn set_precise(t: Duration) -> io::Result<()> {
    let ts = libc::timespec { tv_sec: t.as_secs() as _, tv_nsec: t.subsec_nanos() as _ };
    let t = t.as_secs() as i64;
    if unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &ts) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let c = Civil::from_unix(t);
    let mut tm = RtcTime {
        sec: c.second as i32,
        min: c.minute as i32,
        hour: c.hour as i32,
        mday: c.day as i32,
        mon: c.month as i32 - 1,
        year: c.year - 1900,
        wday: 0,
        yday: 0,
        isdst: 0,
    };
    let rtc = File::open(RTC)?;
    if unsafe { libc::ioctl(rtc.as_raw_fd(), RTC_SET_TIME as _, &mut tm) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

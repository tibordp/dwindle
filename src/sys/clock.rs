//! Wall-clock time. The kernel sets the system clock from `rtc0` (the PMIC's
//! RTC) at boot; [`set`] updates both. Those and the log are UTC; [`local`] is
//! what's shown.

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

fn clock(id: libc::clockid_t) -> Duration {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(id, &mut ts) };
    Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
}

/// Seconds since the Unix epoch.
pub fn now() -> i64 {
    clock(libc::CLOCK_REALTIME).as_secs() as i64
}

/// Time since the Unix epoch, to the nanosecond.
pub fn now_precise() -> Duration {
    clock(libc::CLOCK_REALTIME)
}

/// Time since boot, including time spent suspended (unlike
/// `CLOCK_MONOTONIC`, which the log uses).
pub fn since_boot() -> Duration {
    clock(libc::CLOCK_BOOTTIME)
}

/// A calendar date and time in UTC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Civil {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

impl Civil {
    /// Converts Unix time, using Howard Hinnant's days-to-civil algorithm.
    pub fn from_unix(t: i64) -> Civil {
        let (days, secs) = (t.div_euclid(86400), t.rem_euclid(86400) as u32);
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        let year = (yoe + era * 400 + i64::from(month <= 2)) as i32;
        Civil { year, month, day, hour: secs / 3600, minute: secs / 60 % 60, second: secs % 60 }
    }
}

impl Civil {
    /// `Monday`.
    pub fn weekday(&self) -> &'static str {
        const NAMES: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
        NAMES[self.weekday_number() as usize]
    }

    /// Sunday is 0.
    pub fn weekday_number(&self) -> u32 {
        // Sakamoto's method.
        const OFFSETS: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
        let y = self.year - i32::from(self.month < 3);
        let days = y + y / 4 - y / 100 + y / 400 + OFFSETS[self.month as usize - 1] + self.day as i32;
        days.rem_euclid(7) as u32
    }

    /// `November`.
    pub fn month_name(&self) -> &'static str {
        const NAMES: [&str; 12] =
            ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
        NAMES[self.month as usize - 1]
    }
}

impl std::fmt::Display for Civil {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(
            f,
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }
}

/// How many days a month has.
pub fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        _ => 31,
    }
}

/// `2026-10-30 23:09:03 UTC`.
pub fn format(t: i64) -> String {
    format!("{} UTC", Civil::from_unix(t))
}

/// A moment as it's shown here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Local {
    pub civil: Civil,
    /// What the time zone is called then: `CET`, `UTC`.
    pub zone: String,
}

/// Unix time `t` in the time zone set.
pub fn local(t: i64) -> Local {
    #[cfg(feature = "timezones")]
    let (offset, zone) = super::timezone::at(t);
    #[cfg(not(feature = "timezones"))]
    let (offset, zone) = (0, "UTC".to_owned());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weekdays_and_months_have_their_names() {
        let at = |year, month, day| Civil { year, month, day, hour: 0, minute: 0, second: 0 };
        assert_eq!(at(2026, 11, 2).weekday(), "Monday");
        assert_eq!(at(2026, 11, 2).month_name(), "November");
        assert_eq!(at(1970, 1, 1).weekday(), "Thursday");
        assert_eq!(at(2024, 2, 29).weekday(), "Thursday");
        assert_eq!(at(2000, 3, 1).weekday(), "Wednesday");
        assert_eq!((days_in_month(2024, 2), days_in_month(2026, 2), days_in_month(1900, 2), days_in_month(2000, 2)), (29, 28, 28, 29));
        assert_eq!((days_in_month(2026, 11), days_in_month(2026, 12)), (30, 31));
    }
}

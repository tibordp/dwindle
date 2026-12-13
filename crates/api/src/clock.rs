//! `dwindle:clock`: the time. Reading it takes no asking; the local time zone's name does,
//! as the time zone is the system's.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::client::client;

pub const NAME: &str = "dwindle:clock@0.1";
/// `(unix time) -> (offset from UTC in seconds, the zone's name then)`, at once.
pub const ZONE_AT: u16 = 0;

fn clock(id: libc::clockid_t) -> Duration {
    try_clock(id).unwrap_or_default()
}

/// The clock `id`, or `None` if the kernel hasn't got it.
fn try_clock(id: libc::clockid_t) -> Option<Duration> {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    (unsafe { libc::clock_gettime(id, &mut ts) } == 0).then(|| Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32))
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
    // Only for running tests elsewhere.
    #[cfg(not(target_os = "linux"))]
    return clock(libc::CLOCK_MONOTONIC);
    #[cfg(target_os = "linux")]
    {
        static NO_BOOTTIME: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !NO_BOOTTIME.load(Ordering::Relaxed) {
            match try_clock(libc::CLOCK_BOOTTIME) {
                Some(t) => return t,
                None => NO_BOOTTIME.store(true, Ordering::Relaxed),
            }
        }
        monotonic_and_asleep()
    }
}

/// Time since boot on a kernel without `CLOCK_BOOTTIME`, which came in 2.6.39: the monotonic
/// clock, which stops while suspended, and the time spent suspended, which `/proc/uptime`
/// counts. That's in hundredths of a second, so the time asleep only ever grows, and only by
/// more than its grain, which a suspend is many times over: the sum never goes back.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn monotonic_and_asleep() -> Duration {
    static ASLEEP_NS: AtomicU64 = AtomicU64::new(0);
    let monotonic = clock(libc::CLOCK_MONOTONIC);
    if let Some(uptime) = std::fs::read_to_string("/proc/uptime").ok().and_then(|text| uptime(&text)) {
        let asleep = asleep(uptime, monotonic);
        if asleep > Duration::from_nanos(ASLEEP_NS.load(Ordering::Relaxed)) + ASLEEP_GRAIN {
            ASLEEP_NS.fetch_max(asleep.as_nanos() as u64, Ordering::Relaxed);
        }
    }
    monotonic + Duration::from_nanos(ASLEEP_NS.load(Ordering::Relaxed))
}

/// Less than this between `/proc/uptime` and the monotonic clock is the one's grain, and the
/// time between reading them, rather than a suspend.
const ASLEEP_GRAIN: Duration = Duration::from_millis(50);

/// The uptime in `/proc/uptime`'s first field, seconds to the hundredth.
fn uptime(text: &str) -> Option<Duration> {
    let (secs, hundredths) = text.split_whitespace().next()?.split_once('.')?;
    Some(Duration::from_secs(secs.parse().ok()?) + Duration::from_millis(hundredths.parse::<u64>().ok()? * 10))
}

/// The time spent suspended, from the uptime, which counts it, and the monotonic clock, which
/// doesn't, read just before.
fn asleep(uptime: Duration, monotonic: Duration) -> Duration {
    uptime.saturating_sub(monotonic)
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

/// A moment as it's shown here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Local {
    pub civil: Civil,
    /// The time zone's name then: `CET`, `UTC`.
    pub zone: String,
}

/// Unix time `t` in the time zone set.
pub fn local(t: i64) -> Local {
    let (offset, zone): (i32, String) = client().call_now(NAME, ZONE_AT, &t).unwrap_or_else(|e| panic!("the time zone: {e}"));
    Local { civil: Civil::from_unix(t + i64::from(offset)), zone }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_asleep_is_what_the_uptime_has_over_the_monotonic_clock() {
        assert_eq!(uptime("1234.56 789.01\n"), Some(Duration::from_millis(1_234_560)));
        assert_eq!(uptime("nonsense"), None);
        assert_eq!(asleep(Duration::from_secs(1000), Duration::from_secs(400)), Duration::from_secs(600));
        // The uptime's grain can put it a little behind the monotonic clock: nothing asleep.
        assert_eq!(asleep(Duration::from_millis(400_000), Duration::from_millis(400_008)), Duration::ZERO);
    }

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

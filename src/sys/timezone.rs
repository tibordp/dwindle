//! Time zones, by name from the tz database built into the binary, or as a POSIX
//! TZ string for one whose rules have changed since it was built. Only the times
//! shown are local: the RTC, the system clock and the log are UTC. Not in the
//! recovery build, which is UTC only.

use std::sync::Mutex;

use tz::{TimeZone, TimeZoneSettings};

use crate::settings::{self, keys};

/// No files: everything it needs is in the binary.
const NO_FILES: TimeZoneSettings<'static> = TimeZoneSettings::new(&[], |_| Err("no files".into()));

/// A zone from its name in the database, or else a POSIX TZ string.
pub fn parse(text: &str) -> Result<TimeZone, String> {
    let invalid = || format!("{text:?} is neither a zone like Europe/Ljubljana nor a TZ string like CET-1CEST,M3.5.0,M10.5.0/3");
    if let Some((_, data)) = jiff_tzdb::get(text) {
        return TimeZone::from_tz_data(data).map_err(|_| invalid());
    }
    NO_FILES.parse_posix_tz(text).map_err(|_| invalid())
}

/// Every name in the database.
pub fn names() -> impl Iterator<Item = &'static str> {
    jiff_tzdb::available()
}

/// The zone setting as parsed last, as parsing it isn't free.
static CURRENT: Mutex<Option<(String, TimeZone)>> = Mutex::new(None);

/// The UTC offset in seconds at Unix time `t` in the zone set, and the zone's
/// name then.
pub fn at(t: i64) -> (i32, String) {
    let name = settings::get(&keys::TIME_ZONE).0;
    let mut current = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
    if current.as_ref().is_none_or(|(n, _)| *n != *name) {
        *current = Some((name.to_string(), parse(&name).unwrap_or_else(|_| TimeZone::utc())));
    }
    let zone = current.as_ref().map(|(_, z)| z);
    zone.and_then(|z| z.find_local_time_type(t).ok()).map_or((0, "UTC".to_owned()), |l| (l.ut_offset(), l.time_zone_designation().to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-01-15 and 2026-07-15, at noon UTC.
    const WINTER: i64 = 1_768_478_400;
    const SUMMER: i64 = 1_784_116_800;

    fn offsets(z: &TimeZone) -> (i32, i32) {
        (z.find_local_time_type(WINTER).unwrap().ut_offset(), z.find_local_time_type(SUMMER).unwrap().ut_offset())
    }

    #[test]
    fn a_name_comes_from_the_database_whatever_its_case() {
        assert_eq!(offsets(&parse("Europe/Ljubljana").unwrap()), (3600, 7200));
        assert_eq!(offsets(&parse("europe/ljubljana").unwrap()), (3600, 7200));
        assert_eq!(offsets(&parse("Australia/Sydney").unwrap()), (39600, 36000));
        assert_eq!(offsets(&parse("UTC").unwrap()), (0, 0));
    }

    #[test]
    fn a_posix_string_works_too_and_touches_no_files() {
        assert_eq!(offsets(&parse("CET-1CEST,M3.5.0,M10.5.0/3").unwrap()), (3600, 7200));
        assert_eq!(offsets(&parse("XYZ-3").unwrap()), (10800, 10800));
    }

    #[test]
    fn past_dates_use_the_rules_of_their_time() {
        // Moscow was UTC+4 in 2013, and has been UTC+3 since 2014.
        let moscow = parse("Europe/Moscow").unwrap();
        assert_eq!(moscow.find_local_time_type(1_372_680_000).unwrap().ut_offset(), 4 * 3600);
        assert_eq!(moscow.find_local_time_type(SUMMER).unwrap().ut_offset(), 3 * 3600);
    }

    #[test]
    fn nonsense_and_paths_are_refused() {
        for bad in ["", "Mars/Olympus", "/etc/passwd", ":/etc/localtime", "localtime", "12345"] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }
}

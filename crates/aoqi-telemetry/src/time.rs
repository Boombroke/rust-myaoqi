use std::time::{SystemTime, UNIX_EPOCH};

/// Current UTC timestamp in fixed-width ISO-8601 format (`YYYY-MM-DDTHH:MM:SS.mmmZ`).
///
/// Implemented without external date/time crates; identical width keeps logs
/// readable and lexicographically sortable.
pub fn utc_timestamp() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format_utc_timestamp(now.as_secs() as i64, now.subsec_millis())
}

/// Compact UTC wall-clock time (`HH:MM:SS`) suitable for UI rows and compact logs.
pub fn short_utc_time() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format_short_utc_time(now.as_secs() as i64)
}

/// Current Unix epoch time in milliseconds.
pub fn unix_millis() -> u64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    u64::try_from(now.as_millis()).unwrap_or(u64::MAX)
}

pub(crate) fn format_utc_timestamp(secs: i64, millis: u32) -> String {
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let h = sod / 3600;
    let m = (sod % 3600) / 60;
    let s = sod % 60;
    let ms = millis.min(999);
    format!("{year:04}-{month:02}-{day:02}T{h:02}:{m:02}:{s:02}.{ms:03}Z")
}

pub(crate) fn format_short_utc_time(secs: i64) -> String {
    let sod = secs.rem_euclid(86_400);
    let h = sod / 3600;
    let m = (sod % 3600) / 60;
    let s = sod % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

/// Howard Hinnant's civil-from-days algorithm converting days since 1970-01-01
/// to proleptic Gregorian `(year, month, day)`.
pub(crate) fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_dates_match_known_calendar_points() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_671), (2026, 8, 6));
        // Leap day 2024-02-29: days from 1970-01-01 = 19782
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
        // Day after leap day 2024-03-01
        assert_eq!(civil_from_days(19_783), (2024, 3, 1));
        // Y2K 2000-01-01 = 10957 days
        assert_eq!(civil_from_days(10_957), (2000, 1, 1));
    }

    #[test]
    fn formatted_timestamps_have_exact_iso_and_short_layout() {
        assert_eq!(format_utc_timestamp(0, 0), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            format_utc_timestamp(20_671 * 86_400 + 13 * 3600 + 20 * 60 + 9, 42),
            "2026-08-06T13:20:09.042Z"
        );
        assert_eq!(format_short_utc_time(0), "00:00:00");
        assert_eq!(
            format_short_utc_time(20_671 * 86_400 + 13 * 3600 + 20 * 60 + 9),
            "13:20:09"
        );
    }

    #[test]
    fn live_time_helpers_are_consistent_and_well_formed() {
        let ms_before = unix_millis();
        let ts = utc_timestamp();
        let short = short_utc_time();
        let ms_after = unix_millis();

        assert!(ms_before > 1_700_000_000_000, "unix_millis should be realistic");
        assert!(ms_after >= ms_before);
        assert_eq!(ts.len(), 24);
        assert!(ts.ends_with('Z'));
        assert_eq!(&ts[4..5], "-");
        assert_eq!(&ts[7..8], "-");
        assert_eq!(&ts[10..11], "T");
        assert_eq!(&ts[13..14], ":");
        assert_eq!(&ts[16..17], ":");
        assert_eq!(&ts[19..20], ".");
        assert_eq!(short.len(), 8);
        assert_eq!(&short[2..3], ":");
        assert_eq!(&short[5..6], ":");
    }
}

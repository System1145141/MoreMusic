//! Clock helpers: the library stores Unix milliseconds everywhere.
//!
//! `chrono` is deliberately not a dependency; the two things the crate needs are
//! "now, in milliseconds" and "a compact local timestamp for backup file names".

use std::time::{SystemTime, UNIX_EPOCH};

/// Current Unix time in milliseconds (0 if the clock is before the epoch).
pub fn now_ms() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_millis() as i64,
        Err(_) => 0,
    }
}

/// Split Unix milliseconds into `(year, month, day, hour, minute, second)` in UTC.
///
/// Uses Howard Hinnant's `civil_from_days` algorithm, valid for the whole proleptic
/// Gregorian calendar.
pub fn civil_from_ms(ms: i64) -> (i64, u32, u32, u32, u32, u32) {
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (hour, minute, second) = (
        (rem / 3600) as u32,
        ((rem % 3600) / 60) as u32,
        (rem % 60) as u32,
    );
    let (year, month, day) = civil_from_days(days);
    (year, month, day, hour, minute, second)
}

/// Convert a day count since 1970-01-01 into `(year, month, day)`.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

/// `YYYYMMDD-HHMMSS` (UTC), the backup file stem.
pub fn compact_timestamp(ms: i64) -> String {
    let (y, mo, d, h, mi, s) = civil_from_ms(ms);
    format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}")
}

/// `YYYY-MM-DDTHH:MM:SSZ` (UTC) for JSON payloads.
pub fn iso_timestamp(ms: i64) -> String {
    let (y, mo, d, h, mi, s) = civil_from_ms(ms);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_is_1970() {
        assert_eq!(iso_timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(compact_timestamp(0), "19700101-000000");
    }

    #[test]
    fn known_instants() {
        // 2024-02-29T12:34:56Z (leap day).
        let ms = 1_709_210_096_000;
        assert_eq!(iso_timestamp(ms), "2024-02-29T12:34:56Z");
        assert_eq!(compact_timestamp(ms), "20240229-123456");
    }

    #[test]
    fn round_trip_shape() {
        let now = now_ms();
        let stamp = compact_timestamp(now);
        assert_eq!(stamp.len(), 15);
        assert_eq!(&stamp[8..9], "-");
        assert!(stamp.chars().all(|c| c.is_ascii_digit() || c == '-'));
    }
}

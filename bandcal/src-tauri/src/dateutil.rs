//! Shared date/time utilities used by both feed sync (blockers) and CalDAV sync.

/// Format a chrono UTC DateTime to canonical `.000Z` format that matches JS `toISOString()`.
///
/// This avoids the `+00:00` suffix produced by `to_rfc3339()` which breaks SQLite
/// lexicographic date comparisons against JS-generated `.000Z` strings.
pub fn format_utc_canonical(dt: chrono::DateTime<chrono::Utc>) -> String {
    dt.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// Normalize any RFC 3339 datetime string to canonical `.000Z` format.
///
/// Handles both `+00:00` and `Z` suffixes, as well as non-zero offsets (e.g., `+01:00`).
/// On parse failure, returns the input as-is (best effort fallback).
pub fn normalize_datetime_to_canonical(s: &str) -> String {
    use chrono::DateTime;
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return format_utc_canonical(dt.to_utc());
    }
    s.to_string()
}

/// Convert an icalendar `DatePerhapsTime` to a UTC ISO 8601 / RFC 3339 string.
///
/// - `VALUE=DATE` (all-day): store as local midnight without timezone conversion
///   - start: `YYYY-MM-DDT00:00:00.000Z` (Z represents Berlin local per BandCal convention)
///   - end: subtract 1 day (exclusive DTEND per RFC 5545), store as `YYYY-MM-DDT23:59:59.000Z`
/// - `CalendarDateTime::Utc`: direct conversion
/// - `CalendarDateTime::Floating`: treat as Europe/Berlin local time
/// - `CalendarDateTime::WithTimezone`: fallback to Europe/Berlin (icalendar crate limitation)
pub fn date_perhaps_time_to_utc(dpt: icalendar::DatePerhapsTime, is_end: bool) -> String {
    use chrono::{TimeZone, Utc};
    use chrono_tz::Europe::Berlin;
    use icalendar::CalendarDateTime;

    match dpt {
        // All-day event: VALUE=DATE
        icalendar::DatePerhapsTime::Date(naive_date) => {
            if is_end {
                // DTEND for all-day is exclusive per RFC 5545: subtract 1 day, store 23:59:59
                // No timezone conversion — Z suffix represents Berlin local per BandCal convention
                let d = naive_date.pred_opt().unwrap_or(naive_date);
                format!("{}T23:59:59.000Z", d.format("%Y-%m-%d"))
            } else {
                // Store as local midnight — no timezone conversion for DATE values
                format!("{}T00:00:00.000Z", naive_date.format("%Y-%m-%d"))
            }
        }
        icalendar::DatePerhapsTime::DateTime(cal_dt) => match cal_dt {
            // UTC datetime: direct conversion
            CalendarDateTime::Utc(utc_dt) => format_utc_canonical(utc_dt),
            // Floating: treat as Europe/Berlin local time
            CalendarDateTime::Floating(naive_dt) => {
                Berlin
                    .from_local_datetime(&naive_dt)
                    .latest()
                    .or_else(|| Berlin.from_local_datetime(&naive_dt).earliest())
                    .map(|dt| format_utc_canonical(dt.with_timezone(&Utc)))
                    .unwrap_or_else(|| {
                        // Last resort: treat as UTC (DST spring-forward gap — time does not exist)
                        format_utc_canonical(naive_dt.and_utc())
                    })
            }
            // WithTimezone: fallback to Berlin local (library limitation per RESEARCH.md Pitfall 2)
            CalendarDateTime::WithTimezone { date_time, tzid: _ } => {
                // Use .latest() to resolve ambiguous local time (DST overlap)
                Berlin
                    .from_local_datetime(&date_time)
                    .latest()
                    .or_else(|| Berlin.from_local_datetime(&date_time).earliest())
                    .map(|dt| format_utc_canonical(dt.with_timezone(&Utc)))
                    .unwrap_or_else(|| {
                        // Last resort: treat as UTC
                        format_utc_canonical(date_time.and_utc())
                    })
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{NaiveDate, TimeZone, Utc};
    use icalendar::{CalendarDateTime, DatePerhapsTime};

    #[test]
    fn test_format_utc_canonical() {
        let dt = Utc.with_ymd_and_hms(2026, 3, 15, 18, 0, 0).unwrap();
        assert_eq!(format_utc_canonical(dt), "2026-03-15T18:00:00.000Z");
    }

    #[test]
    fn test_format_utc_canonical_midnight() {
        let dt = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        assert_eq!(format_utc_canonical(dt), "2026-01-01T00:00:00.000Z");
    }

    #[test]
    fn test_date_perhaps_time_utc_datetime() {
        let naive = NaiveDate::from_ymd_opt(2026, 3, 15)
            .unwrap()
            .and_hms_opt(18, 0, 0)
            .unwrap();
        let utc_dt = Utc.from_utc_datetime(&naive);
        let dpt = DatePerhapsTime::DateTime(CalendarDateTime::Utc(utc_dt));
        let result = date_perhaps_time_to_utc(dpt, false);
        assert_eq!(result, "2026-03-15T18:00:00.000Z");
    }

    #[test]
    fn test_date_perhaps_time_floating() {
        // Floating 18:00 treated as Berlin local -> UTC (CET = UTC+1 in March before DST)
        let naive = NaiveDate::from_ymd_opt(2026, 3, 1)
            .unwrap()
            .and_hms_opt(18, 0, 0)
            .unwrap();
        let dpt = DatePerhapsTime::DateTime(CalendarDateTime::Floating(naive));
        let result = date_perhaps_time_to_utc(dpt, false);
        // March 1 is before DST (CET = UTC+1), so 18:00 Berlin = 17:00 UTC
        assert_eq!(result, "2026-03-01T17:00:00.000Z");
    }

    #[test]
    fn test_date_perhaps_time_allday_start() {
        let date = NaiveDate::from_ymd_opt(2026, 7, 15).unwrap();
        let dpt = DatePerhapsTime::Date(date);
        let result = date_perhaps_time_to_utc(dpt, false);
        // All-day DATE: no timezone conversion, store as local midnight
        assert_eq!(result, "2026-07-15T00:00:00.000Z");
    }

    #[test]
    fn test_date_perhaps_time_allday_end() {
        // DTEND for all-day is exclusive per RFC 5545: subtract 1 day, store 23:59:59
        let date = NaiveDate::from_ymd_opt(2026, 7, 16).unwrap();
        let dpt = DatePerhapsTime::Date(date);
        let result = date_perhaps_time_to_utc(dpt, true);
        // No timezone conversion — date stays as July 15
        assert_eq!(result, "2026-07-15T23:59:59.000Z");
    }

    #[test]
    fn test_normalize_datetime_z_unchanged() {
        let result = normalize_datetime_to_canonical("2026-03-15T18:00:00.000Z");
        assert_eq!(result, "2026-03-15T18:00:00.000Z");
    }

    #[test]
    fn test_normalize_datetime_offset_to_z() {
        let result = normalize_datetime_to_canonical("2026-02-27T23:00:00+00:00");
        assert_eq!(result, "2026-02-27T23:00:00.000Z");
    }

    #[test]
    fn test_normalize_datetime_positive_offset() {
        let result = normalize_datetime_to_canonical("2026-03-15T19:00:00+01:00");
        assert_eq!(result, "2026-03-15T18:00:00.000Z");
    }

    #[test]
    fn test_normalize_datetime_invalid_fallback() {
        let result = normalize_datetime_to_canonical("not-a-date");
        assert_eq!(result, "not-a-date");
    }

    #[test]
    fn test_allday_march_no_day_shift() {
        // The original bug: March 25 all-day shifted to March 24 due to CET->UTC
        let date = NaiveDate::from_ymd_opt(2026, 3, 25).unwrap();
        let start = date_perhaps_time_to_utc(DatePerhapsTime::Date(date), false);
        assert_eq!(start, "2026-03-25T00:00:00.000Z");

        let end_exclusive = NaiveDate::from_ymd_opt(2026, 3, 26).unwrap();
        let end = date_perhaps_time_to_utc(DatePerhapsTime::Date(end_exclusive), true);
        assert_eq!(end, "2026-03-25T23:59:59.000Z");
    }

    #[test]
    fn test_floating_dst_spring_forward_gap() {
        // 2026-03-29 02:30 does NOT exist in Europe/Berlin (clocks jump 02:00 -> 03:00)
        // The Floating arm must NOT panic; it should fall back to treating as UTC.
        let naive = NaiveDate::from_ymd_opt(2026, 3, 29)
            .unwrap()
            .and_hms_opt(2, 30, 0)
            .unwrap();
        let dpt = DatePerhapsTime::DateTime(CalendarDateTime::Floating(naive));
        let result = date_perhaps_time_to_utc(dpt, false);
        // Both .latest() and .earliest() return None for a gap time, so fallback is UTC
        assert_eq!(result, "2026-03-29T02:30:00.000Z");
    }

    #[test]
    fn test_floating_dst_fall_back_ambiguity() {
        // 2026-10-25 02:30 exists TWICE in Europe/Berlin (clocks fall back 03:00 -> 02:00)
        // .latest() should resolve to CET (standard time): 02:30 CET = 01:30 UTC
        let naive = NaiveDate::from_ymd_opt(2026, 10, 25)
            .unwrap()
            .and_hms_opt(2, 30, 0)
            .unwrap();
        let dpt = DatePerhapsTime::DateTime(CalendarDateTime::Floating(naive));
        let result = date_perhaps_time_to_utc(dpt, false);
        assert_eq!(result, "2026-10-25T01:30:00.000Z");
    }
}

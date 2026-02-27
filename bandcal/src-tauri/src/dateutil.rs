//! Shared date/time utilities used by both feed sync (blockers) and CalDAV sync.

/// Format a chrono UTC DateTime to canonical `.000Z` format that matches JS `toISOString()`.
///
/// This avoids the `+00:00` suffix produced by `to_rfc3339()` which breaks SQLite
/// lexicographic date comparisons against JS-generated `.000Z` strings.
fn format_utc_canonical(dt: chrono::DateTime<chrono::Utc>) -> String {
    dt.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// Convert an icalendar `DatePerhapsTime` to a UTC ISO 8601 / RFC 3339 string.
///
/// - `VALUE=DATE` (all-day): expand to full-day range in Europe/Berlin
///   - start: 00:00:00 Berlin then converted to UTC
///   - end: 23:59:59 Berlin then converted to UTC (DTEND is exclusive per RFC 5545, so subtract one day first)
/// - `CalendarDateTime::Utc`: direct conversion
/// - `CalendarDateTime::Floating`: treat as Europe/Berlin local time
/// - `CalendarDateTime::WithTimezone`: fallback to Europe/Berlin (icalendar crate limitation)
pub fn date_perhaps_time_to_utc(dpt: icalendar::DatePerhapsTime, is_end: bool) -> String {
    use chrono::{NaiveTime, TimeZone, Utc};
    use chrono_tz::Europe::Berlin;
    use icalendar::CalendarDateTime;

    match dpt {
        // All-day event: VALUE=DATE
        icalendar::DatePerhapsTime::Date(naive_date) => {
            if is_end {
                // DTEND for all-day is exclusive per RFC 5545: subtract 1 day, store 23:59:59 Berlin -> UTC
                let d = naive_date.pred_opt().unwrap_or(naive_date);
                let dt = d.and_time(NaiveTime::from_hms_opt(23, 59, 59).unwrap());
                format_utc_canonical(Berlin.from_local_datetime(&dt).unwrap().with_timezone(&Utc))
            } else {
                let dt = naive_date.and_time(NaiveTime::from_hms_opt(0, 0, 0).unwrap());
                format_utc_canonical(Berlin.from_local_datetime(&dt).unwrap().with_timezone(&Utc))
            }
        }
        icalendar::DatePerhapsTime::DateTime(cal_dt) => match cal_dt {
            // UTC datetime: direct conversion
            CalendarDateTime::Utc(utc_dt) => format_utc_canonical(utc_dt),
            // Floating: treat as Europe/Berlin local time
            CalendarDateTime::Floating(naive_dt) => format_utc_canonical(
                Berlin
                    .from_local_datetime(&naive_dt)
                    .unwrap()
                    .with_timezone(&Utc),
            ),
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
        // July 15 is CEST (UTC+2), so 00:00 Berlin = 22:00 UTC on July 14
        assert_eq!(result, "2026-07-14T22:00:00.000Z");
    }

    #[test]
    fn test_date_perhaps_time_allday_end() {
        // DTEND for all-day is exclusive per RFC 5545: subtract 1 day, store 23:59:59 Berlin
        let date = NaiveDate::from_ymd_opt(2026, 7, 16).unwrap();
        let dpt = DatePerhapsTime::Date(date);
        let result = date_perhaps_time_to_utc(dpt, true);
        // July 15 23:59:59 Berlin (CEST = UTC+2) = July 15 21:59:59 UTC
        assert_eq!(result, "2026-07-15T21:59:59.000Z");
    }
}

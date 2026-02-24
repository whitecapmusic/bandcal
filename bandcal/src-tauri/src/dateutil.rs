//! Shared date/time utilities used by both feed sync (blockers) and CalDAV sync.

/// Convert an icalendar `DatePerhapsTime` to a UTC ISO 8601 / RFC 3339 string.
///
/// - `VALUE=DATE` (all-day): expand to full-day range in Europe/Berlin
///   - start → 00:00:00 Berlin → UTC
///   - end   → 23:59:59 Berlin → UTC (DTEND is exclusive per RFC 5545, so subtract one day first)
/// - `CalendarDateTime::Utc`: direct conversion
/// - `CalendarDateTime::Floating`: treat as Europe/Berlin local time
/// - `CalendarDateTime::WithTimezone`: fallback to Europe/Berlin (icalendar crate limitation)
pub fn date_perhaps_time_to_utc(dpt: icalendar::DatePerhapsTime, is_end: bool) -> String {
    use icalendar::CalendarDateTime;
    use chrono::{NaiveTime, TimeZone, Utc};
    use chrono_tz::Europe::Berlin;

    match dpt {
        // All-day event: VALUE=DATE
        icalendar::DatePerhapsTime::Date(naive_date) => {
            if is_end {
                // DTEND for all-day is exclusive per RFC 5545: subtract 1 day, store 23:59:59 Berlin -> UTC
                let d = naive_date.pred_opt().unwrap_or(naive_date);
                let dt = d.and_time(NaiveTime::from_hms_opt(23, 59, 59).unwrap());
                Berlin.from_local_datetime(&dt)
                    .unwrap()
                    .with_timezone(&Utc)
                    .to_rfc3339()
            } else {
                let dt = naive_date.and_time(NaiveTime::from_hms_opt(0, 0, 0).unwrap());
                Berlin.from_local_datetime(&dt)
                    .unwrap()
                    .with_timezone(&Utc)
                    .to_rfc3339()
            }
        }
        icalendar::DatePerhapsTime::DateTime(cal_dt) => match cal_dt {
            // UTC datetime: direct conversion
            CalendarDateTime::Utc(utc_dt) => utc_dt.to_rfc3339(),
            // Floating: treat as Europe/Berlin local time
            CalendarDateTime::Floating(naive_dt) => {
                Berlin.from_local_datetime(&naive_dt)
                    .unwrap()
                    .with_timezone(&Utc)
                    .to_rfc3339()
            }
            // WithTimezone: fallback to Berlin local (library limitation per RESEARCH.md Pitfall 2)
            CalendarDateTime::WithTimezone { date_time, tzid: _ } => {
                // Use .latest() to resolve ambiguous local time (DST overlap)
                Berlin.from_local_datetime(&date_time)
                    .latest()
                    .or_else(|| Berlin.from_local_datetime(&date_time).earliest())
                    .map(|dt| dt.with_timezone(&Utc).to_rfc3339())
                    .unwrap_or_else(|| {
                        // Last resort: treat as UTC
                        date_time.and_utc().to_rfc3339()
                    })
            }
        },
    }
}

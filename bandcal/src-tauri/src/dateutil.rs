//! Shared date/time utilities used by both feed sync (blockers) and CalDAV sync.

/// Format a chrono UTC DateTime to canonical `.000Z` format that matches JS `toISOString()`.
///
/// This avoids the `+00:00` suffix produced by `to_rfc3339()` which breaks SQLite
/// lexicographic date comparisons against JS-generated `.000Z` strings.
pub fn format_utc_canonical(dt: chrono::DateTime<chrono::Utc>) -> String {
    dt.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// Fail-closed Datumspraefix (`YYYY-MM-DD`) eines Datums-/Zeitstempel-Strings (MAIL-05).
///
/// Ersetzt die ungeprueften `&s[..10]`-Slices: `str::get(..10)` liefert `None` bei
/// kuerzerem Input UND bei einer Zeichengrenzen-Verletzung (Multibyte-Zeichen ueber
/// Byte 10), statt zu paniken. Anschliessend muss der Praefix ein echtes
/// Kalenderdatum sein. Fehlertext deutsch, Eingabe auf 40 Zeichen gekuerzt.
pub fn date_prefix(s: &str) -> Result<&str, String> {
    let invalid = || {
        format!(
            "Ungültiges Datum '{}'",
            s.chars().take(40).collect::<String>()
        )
    };
    let prefix = s.get(..10).ok_or_else(invalid)?;
    chrono::NaiveDate::parse_from_str(prefix, "%Y-%m-%d").map_err(|_| invalid())?;
    Ok(prefix)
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

/// Format a Berlin-localized `chrono_tz` DateTime as the app-wide Pseudo-UTC string.
///
/// Projekt-Idiom "Pseudo-UTC": Berliner WALLCLOCK-Zeit + `.000Z`-Suffix, KEINE
/// UTC-Konvertierung (exakt das Idiom der Utc-/Floating-Arme in
/// `date_perhaps_time_to_utc`). Aufrufer-Kontrakt: `dt` MUSS bereits in
/// Europe/Berlin liegen (Ergebnis von `resolve_tzid_to_berlin` bzw.
/// `.with_timezone(&chrono_tz::Europe::Berlin)`) — diese Funktion konvertiert
/// selbst NICHT nach UTC (das wuerde 20:00 Berlin faelschlich zu 18:00Z machen).
pub fn format_berlin_pseudo_utc(dt: chrono::DateTime<chrono_tz::Tz>) -> String {
    format!("{}.000Z", dt.format("%Y-%m-%dT%H:%M:%S"))
}

/// Berlin-kanonisches "jetzt" als Pseudo-UTC `YYYY-MM-DDTHH:MM:SS.000Z`.
///
/// Zum Vergleich gegen `end_at`/`start_at`-Spalten (gleiches Format, Berlin-
/// Wandzeit). Die SQLite-Uhrzeitfunktion liefert dagegen UTC mit Leerzeichen
/// statt 'T' und sortiert am selben Tag falsch ('T' > ' ').
pub fn now_berlin_canonical() -> String {
    format_berlin_pseudo_utc(chrono::Utc::now().with_timezone(&chrono_tz::Europe::Berlin))
}

/// INT-02 (D-05, D-08): die EINE Zeitbasis eines Event-Sync-Laufs.
///
/// Einzige Quelle aller Fensterstrings des Event-Pulls. Alle Felder beschreiben
/// denselben Instant (`now`), nur in zwei Darstellungen:
/// - `report_start`/`report_end`: ECHTES UTC im CalDAV-REPORT-Format
///   (`%Y%m%dT%H%M%SZ`). Nur fuer den REPORT-Zeitbereich (RFC 4791).
/// - `db_start`/`db_end`/`db_cutoff_30d`: Berlin-Pseudo-UTC (Wallclock + `.000Z`,
///   [`format_berlin_pseudo_utc`]) -- das Speicherformat von `events.start_at/
///   end_at`, `icloud_events.start_at` und `caldav_push_log.pushed_*`.
///
/// Echtes UTC darf NIE gegen diese Spalten gebunden werden: der Versatz
/// (1 h Winter, 2 h Sommer) verschiebt die Fenstergrenze und fuehrt zu
/// Falschabsagen. Fenster: -7 d, +365 d, Cleanup-Schwelle -30 d.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncWindow {
    pub now: chrono::DateTime<chrono::Utc>,
    pub report_start: String,
    pub report_end: String,
    pub db_start: String,
    pub db_end: String,
    pub db_cutoff_30d: String,
}

impl SyncWindow {
    pub fn at(now: chrono::DateTime<chrono::Utc>) -> Self {
        let start = now - chrono::Duration::days(7);
        let end = now + chrono::Duration::days(365);
        let cutoff = now - chrono::Duration::days(30);
        let berlin = |dt: chrono::DateTime<chrono::Utc>| {
            format_berlin_pseudo_utc(dt.with_timezone(&chrono_tz::Europe::Berlin))
        };
        Self {
            now,
            report_start: start.format("%Y%m%dT%H%M%SZ").to_string(),
            report_end: end.format("%Y%m%dT%H%M%SZ").to_string(),
            db_start: berlin(start),
            db_end: berlin(end),
            db_cutoff_30d: berlin(cutoff),
        }
    }
}

/// Resolve a `TZID` + naive local datetime (as found in an ICS `DTSTART;TZID=...`
/// value) to an equivalent `chrono_tz::Europe::Berlin` DateTime.
///
/// Zentrale, gemeinsam genutzte TZID-Auflösung fuer CAL-07 (iCloud-Import,
/// `date_perhaps_time_to_utc`) UND FEED-02 (EXDATE/RDATE, Plan 03-05) — per
/// Lock in 03-CONTEXT.md dieselbe Funktion, nicht zwei Implementierungen.
///
/// NICHT fuer den RRULE-DTSTART: dessen Anker braucht die Quellzone, siehe
/// [`resolve_tzid_in_source_zone`] (HI-01). Beide teilen sich denselben Kern,
/// diese hier dreht das Ergebnis nur zusaetzlich nach Berlin.
///
/// - Unbekannte `tzid` (z.B. ein Windows-Zeitzonenname aus Outlook/Exchange wie
///   "W. Europe Standard Time" statt eines IANA-Namens) faellt auf eine
///   Wallclock-als-Berlin-Interpretation zurueck + `log::warn` (kein Panic,
///   keine Mapping-Tabelle in v0.4).
/// - DST-Overlap (Herbst, `LocalResult::Ambiguous`): deterministisch die
///   FRUEHESTE Interpretation waehlen + `log::warn`.
/// - DST-Gap (Fruehjahr, `LocalResult::None`): Fallback auf UTC-Interpretation
///   der naiven Zeit + `log::warn`.
pub fn resolve_tzid_to_berlin(
    tzid: &str,
    naive: chrono::NaiveDateTime,
) -> chrono::DateTime<chrono_tz::Tz> {
    resolve_tzid_in_source_zone(tzid, naive).with_timezone(&chrono_tz::Europe::Berlin)
}

/// Wie [`resolve_tzid_to_berlin`], gibt den Zeitpunkt aber in seiner
/// QUELLZEITZONE zurueck statt ihn nach Berlin zu drehen (HI-01).
///
/// Beide Funktionen liefern denselben absoluten Zeitpunkt -- der Unterschied ist
/// nur, welche Zone er traegt. Genau darauf kommt es bei der RRULE-Expansion an:
/// RFC 5545 §3.8.5.3 berechnet das Recurrence-Set in der DTSTART-Zone. Wird der
/// Anker vorher nach Berlin gedreht, expandiert `rrule` gegen die BERLINER
/// Wanduhr. Folgen:
///   - `DTSTART:...Z` + `RRULE` (die UTC-Form, die Google ausgibt und die dieses
///     Projekt selbst als Regelfall fuehrt): ab dem letzten Oktober-Sonntag
///     liegen alle Instanzen eine Stunde zu spaet, weil die Berliner Wanduhr
///     konstant gehalten wird statt des UTC-Offsets.
///   - `BYDAY=MO` mit einer Zone, deren Berlin-Umrechnung die Datumsgrenze
///     ueberschreitet (z.B. `America/New_York` abends): Instanzen am falschen Tag.
///   - In beiden Faellen treffen die RECURRENCE-ID-Overrides die verschobenen
///     Master-Okkurrenzen nicht mehr -- der Termin erscheint doppelt.
///
/// Die Fallback-Semantik ist absichtlich identisch: eine unbekannte TZID
/// (Windows-Name wie "W. Europe Standard Time") wird weiterhin als
/// Berlin-Wallclock gelesen. Fuer deutsche Outlook-Feeds ist das die richtige
/// Interpretation, und sie darf sich durch HI-01 nicht aendern.
pub fn resolve_tzid_in_source_zone(
    tzid: &str,
    naive: chrono::NaiveDateTime,
) -> chrono::DateTime<chrono_tz::Tz> {
    use chrono::{LocalResult, TimeZone};

    let berlin = chrono_tz::Europe::Berlin;

    let Ok(source_tz) = tzid.parse::<chrono_tz::Tz>() else {
        // Fürs Log nur die Länge: Der Name stammt aus dem Feed und kann frei
        // benannt sein (SEC-08).
        let chars = tzid.chars().count();
        log::warn!(
            "Unbekannte TZID ({chars} Zeichen) -- Fallback auf Berlin-Wallclock (evtl. \
             Windows-Zeitzonenname statt IANA-Name, z.B. Outlook 'W. Europe Standard Time')"
        );
        return berlin
            .from_local_datetime(&naive)
            .single()
            .unwrap_or_else(|| berlin.from_utc_datetime(&naive));
    };

    match source_tz.from_local_datetime(&naive) {
        LocalResult::Single(dt) => dt,
        LocalResult::Ambiguous(earliest, _latest) => {
            log::warn!(
                "Mehrdeutige Ortszeit {} in TZID {} (DST-Ueberlappung) -- verwende fruehere \
                 Interpretation",
                naive,
                tzid
            );
            earliest
        }
        LocalResult::None => {
            // DST-Luecke (Fruehjahr): die Wanduhrzeit existiert an diesem Tag
            // nicht. Bewusst beibehaltene Entscheidung aus Plan 03-02:
            // UTC-Interpretation der naiven Zeit, abgesichert durch
            // `resolve_tzid_to_berlin_dst_gap_falls_back_to_utc`.
            //
            // BEKANNTE EINSCHRAENKUNG (Gegencheck 2026-07-30, LOW): als
            // RRULE-ANKER traegt das Ergebnis dadurch `chrono_tz::UTC` statt
            // der Quellzone -- eine Serie mit Luecken-DTSTART expandiert also
            // gegen die UTC-Wanduhr und wertet ihr BYDAY gegen UTC aus. Das
            // ist dieselbe Fehlerklasse, die HI-01 beseitigt, nur im Fallback.
            //
            // NICHT geaendert, weil der Input RFC-widrig ist (der DTSTART muss
            // exakt in die 02:00-03:00-Luecke des Umstellungssonntags fallen),
            // ganztaegige Serien ausgeschlossen sind (Mitternacht liegt nie in
            // der Luecke) und weder die UTC- noch eine verschobene Deutung
            // nachweislich "richtig" ist. Wer das aendert, muss den obigen Test
            // und die Kontraktzeile oben mitziehen.
            log::warn!(
                "Nicht existierende Ortszeit {} in TZID {} (DST-Luecke) -- Fallback auf \
                 UTC-Interpretation",
                naive,
                tzid
            );
            chrono::Utc
                .from_utc_datetime(&naive)
                .with_timezone(&chrono_tz::UTC)
        }
    }
}

/// Parse an RFC 5545 §3.3.6 ISO-8601 `DURATION` value string (e.g. `PT1H30M`,
/// `P1D`, `P2W`, `-PT15M`) into a `chrono::Duration`.
///
/// FEED-06-Helper: liefert `None` bei jeder Abweichung von der Grammatik
/// (fail-closed). Die Wochenform (`P1W`, RFC 5545 `dur-week`) ist exklusiv und
/// darf weder mit `D` noch mit einem Zeitteil gemischt werden.
///
/// SEC-04: der Wert stammt aus einem fremden Feed und ist angreiferkontrolliert.
/// Jede Komponente wird ueber `TimeDelta::try_*` gebaut und die Summe per
/// `checked_add` gebildet -- ein Ueberlauf (in einer Komponente oder in der
/// Summe) liefert `None` statt zu paniken.
pub fn parse_ics_duration(s: &str) -> Option<chrono::Duration> {
    use chrono::TimeDelta;

    // Komponenten sind reine Ziffernfolgen (RFC 5545 `dur-*`); `u64` -> `i64`
    // per `try_from`, damit auch ein zu grosser Wert zu `None` fuehrt.
    fn component(raw: &str) -> Option<i64> {
        i64::try_from(raw.parse::<u64>().ok()?).ok()
    }

    let (negative, rest) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let rest = rest.strip_prefix('P')?;
    let (date_part, time_part) = match rest.split_once('T') {
        Some((d, t)) => (d, Some(t)),
        None => (rest, None),
    };

    let mut total = TimeDelta::zero();
    if let Some(weeks_str) = date_part.strip_suffix('W') {
        if time_part.is_some() {
            return None; // Wochenform ist exklusiv
        }
        total = TimeDelta::try_weeks(component(weeks_str)?)?;
    } else {
        if let Some(days_str) = date_part.strip_suffix('D') {
            total = TimeDelta::try_days(component(days_str)?)?;
        } else if !date_part.is_empty() {
            return None; // unbekanntes Datumsformat
        }
        if let Some(t) = time_part {
            let mut remaining = t;
            if let Some(idx) = remaining.find('H') {
                let part = TimeDelta::try_hours(component(&remaining[..idx])?)?;
                total = total.checked_add(&part)?;
                remaining = &remaining[idx + 1..];
            }
            if let Some(idx) = remaining.find('M') {
                let part = TimeDelta::try_minutes(component(&remaining[..idx])?)?;
                total = total.checked_add(&part)?;
                remaining = &remaining[idx + 1..];
            }
            if let Some(idx) = remaining.find('S') {
                let part = TimeDelta::try_seconds(component(&remaining[..idx])?)?;
                total = total.checked_add(&part)?;
            }
        }
    }
    if negative {
        TimeDelta::zero().checked_sub(&total)
    } else {
        Some(total)
    }
}

/// Convert an icalendar `DatePerhapsTime` to a UTC ISO 8601 / RFC 3339 string.
///
/// - `VALUE=DATE` (all-day): store as local midnight without timezone conversion
///   - start: `YYYY-MM-DDT00:00:00.000Z` (Z represents Berlin local per BandCal convention)
///   - end: subtract 1 day (exclusive DTEND per RFC 5545), store as `YYYY-MM-DDT23:59:59.000Z`
/// - `CalendarDateTime::Utc`: convert to Berlin local, store as pseudo-UTC
/// - `CalendarDateTime::Floating`: treat as Berlin local wall-clock (no conversion)
/// - `CalendarDateTime::WithTimezone`: resolve tzid via `resolve_tzid_to_berlin` (CAL-07),
///   then format via `format_berlin_pseudo_utc` — unknown tzid falls back to Berlin wall-clock
pub fn date_perhaps_time_to_utc(dpt: icalendar::DatePerhapsTime, is_end: bool) -> String {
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
            // UTC datetime: convert to Berlin local, store as pseudo-UTC
            CalendarDateTime::Utc(utc_dt) => {
                let berlin_local = utc_dt.with_timezone(&Berlin);
                format!("{}.000Z", berlin_local.format("%Y-%m-%dT%H:%M:%S"))
            }
            // Floating: already Berlin local wall-clock — format directly as pseudo-UTC
            CalendarDateTime::Floating(naive_dt) => {
                format!("{}.000Z", naive_dt.format("%Y-%m-%dT%H:%M:%S"))
            }
            // WithTimezone: resolve the source tzid into Europe/Berlin (CAL-07),
            // then format via the shared Berlin-Pseudo-UTC formatter.
            CalendarDateTime::WithTimezone { date_time, tzid } => {
                format_berlin_pseudo_utc(resolve_tzid_to_berlin(&tzid, date_time))
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{NaiveDate, TimeZone, Utc};
    use icalendar::{CalendarDateTime, DatePerhapsTime};

    /// INT-02 (D-05): Sommerzeit, Versatz 2 h. Erwartete Literale vom Planer
    /// von Hand gerechnet, nicht aus `SyncWindow::at` abgeleitet.
    #[test]
    fn sync_window_summer() {
        let now = Utc.with_ymd_and_hms(2027, 7, 15, 12, 0, 0).unwrap();
        let w = SyncWindow::at(now);
        assert_eq!(w.now, now);
        assert_eq!(w.report_start, "20270708T120000Z");
        assert_eq!(w.db_start, "2027-07-08T14:00:00.000Z");
        assert_eq!(w.report_end, "20280714T120000Z");
        assert_eq!(w.db_end, "2028-07-14T14:00:00.000Z");
        assert_eq!(w.db_cutoff_30d, "2027-06-15T14:00:00.000Z");
    }

    /// INT-02 (D-05): Winterzeit, Versatz 1 h.
    #[test]
    fn sync_window_winter() {
        let now = Utc.with_ymd_and_hms(2027, 1, 15, 12, 0, 0).unwrap();
        let w = SyncWindow::at(now);
        assert_eq!(w.now, now);
        assert_eq!(w.report_start, "20270108T120000Z");
        assert_eq!(w.db_start, "2027-01-08T13:00:00.000Z");
        assert_eq!(w.report_end, "20280115T120000Z");
        assert_eq!(w.db_end, "2028-01-15T13:00:00.000Z");
        assert_eq!(w.db_cutoff_30d, "2026-12-16T13:00:00.000Z");
    }

    #[test]
    fn mail05_date_prefix_accepts_canonical() {
        assert_eq!(date_prefix("2026-11-26T00:00:00.000Z"), Ok("2026-11-26"));
        assert_eq!(date_prefix("2026-11-26"), Ok("2026-11-26"));
    }

    #[test]
    fn mail05_date_prefix_rejects_short_and_multibyte() {
        assert!(date_prefix("2026-11").is_err());
        assert!(date_prefix("").is_err());
        // 'ä' (2 Byte) belegt Byte 9-10 -> Byte 10 liegt mitten im Zeichen
        let straddle = "2026-01-0ä-01T00:00:00.000Z";
        assert!(!straddle.is_char_boundary(10));
        assert!(date_prefix(straddle).is_err());
        // Praefix 10 Byte lang, aber kein Datum
        assert!(date_prefix("abcdefghijk").is_err());
        assert!(date_prefix("2026-13-45T00:00:00Z").is_err());
        // Fehlertext ist deutsch und auf 40 Zeichen gekuerzt
        let long = "x".repeat(100);
        let msg = date_prefix(&long).unwrap_err();
        assert_eq!(msg, format!("Ungültiges Datum '{}'", "x".repeat(40)));
    }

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
        // UTC 18:00 on March 15 (CET, UTC+1) → Berlin local 19:00 → pseudo-UTC "19:00Z"
        let naive = NaiveDate::from_ymd_opt(2026, 3, 15)
            .unwrap()
            .and_hms_opt(18, 0, 0)
            .unwrap();
        let utc_dt = Utc.from_utc_datetime(&naive);
        let dpt = DatePerhapsTime::DateTime(CalendarDateTime::Utc(utc_dt));
        let result = date_perhaps_time_to_utc(dpt, false);
        assert_eq!(result, "2026-03-15T19:00:00.000Z");
    }

    #[test]
    fn test_date_perhaps_time_utc_summer() {
        // UTC 18:00 on July 15 (CEST, UTC+2) → Berlin local 20:00 → pseudo-UTC "20:00Z"
        let naive = NaiveDate::from_ymd_opt(2026, 7, 15)
            .unwrap()
            .and_hms_opt(18, 0, 0)
            .unwrap();
        let utc_dt = Utc.from_utc_datetime(&naive);
        let dpt = DatePerhapsTime::DateTime(CalendarDateTime::Utc(utc_dt));
        let result = date_perhaps_time_to_utc(dpt, false);
        assert_eq!(result, "2026-07-15T20:00:00.000Z");
    }

    #[test]
    fn test_date_perhaps_time_floating() {
        // Floating 18:00 is Berlin local wall-clock → pseudo-UTC "18:00Z" (no conversion)
        let naive = NaiveDate::from_ymd_opt(2026, 3, 1)
            .unwrap()
            .and_hms_opt(18, 0, 0)
            .unwrap();
        let dpt = DatePerhapsTime::DateTime(CalendarDateTime::Floating(naive));
        let result = date_perhaps_time_to_utc(dpt, false);
        assert_eq!(result, "2026-03-01T18:00:00.000Z");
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
        // Floating is Berlin wall-clock → store as-is (no UTC conversion)
        let naive = NaiveDate::from_ymd_opt(2026, 10, 25)
            .unwrap()
            .and_hms_opt(2, 30, 0)
            .unwrap();
        let dpt = DatePerhapsTime::DateTime(CalendarDateTime::Floating(naive));
        let result = date_perhaps_time_to_utc(dpt, false);
        assert_eq!(result, "2026-10-25T02:30:00.000Z");
    }

    #[test]
    fn tzid_foreign_zone_converts_correctly() {
        // AUD-023-Originalszenario: DTSTART;TZID=America/New_York:20260601T190000
        // 19:00 EDT (UTC-4) = 23:00 UTC = 01:00 CEST (UTC+2) am Folgetag.
        let naive = NaiveDate::from_ymd_opt(2026, 6, 1)
            .unwrap()
            .and_hms_opt(19, 0, 0)
            .unwrap();
        let dpt = DatePerhapsTime::DateTime(CalendarDateTime::WithTimezone {
            date_time: naive,
            tzid: "America/New_York".to_string(),
        });
        let result = date_perhaps_time_to_utc(dpt, false);
        assert_eq!(result, "2026-06-02T01:00:00.000Z");
    }

    #[test]
    fn tzid_unknown_falls_back_to_wallclock() {
        // "W. Europe Standard Time" is a Windows tzid (Outlook/Exchange), not IANA --
        // chrono_tz::Tz::from_str fails -- must fall back to Berlin wall-clock, not panic.
        let naive = NaiveDate::from_ymd_opt(2026, 6, 1)
            .unwrap()
            .and_hms_opt(19, 0, 0)
            .unwrap();
        let dpt = DatePerhapsTime::DateTime(CalendarDateTime::WithTimezone {
            date_time: naive,
            tzid: "W. Europe Standard Time".to_string(),
        });
        let result = date_perhaps_time_to_utc(dpt, false);
        assert_eq!(result, "2026-06-01T19:00:00.000Z");
    }

    #[test]
    fn format_berlin_pseudo_utc_keeps_wallclock() {
        // A fallacious UTC conversion would turn 20:00 Berlin into 18:00Z -- this
        // test asserts the Pseudo-UTC formatter keeps the wall-clock time as-is (B1).
        let dt = chrono_tz::Europe::Berlin
            .with_ymd_and_hms(2026, 6, 1, 20, 0, 0)
            .unwrap();
        let result = format_berlin_pseudo_utc(dt);
        assert_eq!(result, "2026-06-01T20:00:00.000Z");
    }

    #[test]
    fn resolve_tzid_to_berlin_dst_gap_falls_back_to_utc() {
        // 2026-03-29 02:30 does not exist in Europe/Berlin (clocks jump 02:00 -> 03:00).
        // resolve_tzid_to_berlin falls back to a UTC interpretation of the naive time.
        let naive = NaiveDate::from_ymd_opt(2026, 3, 29)
            .unwrap()
            .and_hms_opt(2, 30, 0)
            .unwrap();
        let result = resolve_tzid_to_berlin("Europe/Berlin", naive);
        let expected = Utc
            .from_utc_datetime(&naive)
            .with_timezone(&chrono_tz::Europe::Berlin);
        assert_eq!(result, expected);
    }

    #[test]
    fn resolve_tzid_to_berlin_dst_overlap_picks_earliest() {
        // 2026-10-25 02:30 exists TWICE in Europe/Berlin (clocks fall back 03:00 -> 02:00).
        // resolve_tzid_to_berlin deterministically picks the EARLIEST interpretation
        // (CEST / UTC+2), per the CONTEXT.md A4 lock.
        let naive = NaiveDate::from_ymd_opt(2026, 10, 25)
            .unwrap()
            .and_hms_opt(2, 30, 0)
            .unwrap();
        let result = resolve_tzid_to_berlin("Europe/Berlin", naive);
        let earliest = chrono_tz::Europe::Berlin
            .from_local_datetime(&naive)
            .earliest()
            .expect("ambiguous local time must have an earliest interpretation");
        assert_eq!(result, earliest);
        // Sanity: earliest interpretation of the fall-back hour is still CEST (UTC+2).
        use chrono::Offset;
        assert_eq!(result.offset().fix().local_minus_utc(), 2 * 3600);
    }

    #[test]
    fn duration_parses_iso8601() {
        assert_eq!(
            parse_ics_duration("PT1H30M"),
            Some(chrono::Duration::minutes(90))
        );
        assert_eq!(
            parse_ics_duration("P1D"),
            Some(chrono::Duration::minutes(1440))
        );
        assert_eq!(
            parse_ics_duration("P1DT2H"),
            Some(chrono::Duration::minutes(1560))
        );
        assert_eq!(
            parse_ics_duration("-PT15M"),
            Some(chrono::Duration::minutes(-15))
        );
        assert_eq!(
            parse_ics_duration("PT45S"),
            Some(chrono::Duration::seconds(45))
        );
        assert_eq!(
            parse_ics_duration("P2W"),
            Some(chrono::Duration::days(14)) // RFC 5545 dur-week
        );
        assert_eq!(parse_ics_duration("1H"), None); // fehlendes P-Praefix
        assert_eq!(parse_ics_duration("P"), Some(chrono::Duration::zero())); // leere Dauer -> 0
        assert_eq!(parse_ics_duration("garbage"), None);
    }

    /// SEC-04: ein feindlicher DURATION-Wert darf NIE paniken (Overflow in einer
    /// Komponente oder in der Summe liefert `None`).
    #[test]
    fn duration_overflow_parse_no_panic() {
        for input in [
            "P99999999999999D",
            "PT99999999999999H",
            "PT99999999999999999M",
            // Jede Komponente passt fuer sich in chronos Bereich, die Summe nicht.
            "P100000000000DT2000000000000H",
        ] {
            let result = std::panic::catch_unwind(|| parse_ics_duration(input));
            assert!(result.is_ok(), "parse_ics_duration paniked fuer {input}");
            assert_eq!(result.unwrap(), None, "Overflow muss None liefern: {input}");
        }
    }

    /// RFC 5545 `dur-week`: P1W = 7 Tage. Die Wochenform ist exklusiv.
    #[test]
    fn duration_week_form_parses() {
        assert_eq!(parse_ics_duration("P1W"), Some(chrono::Duration::days(7)));
        assert_eq!(parse_ics_duration("P2W"), Some(chrono::Duration::days(14)));
        assert_eq!(parse_ics_duration("P1W2D"), None);
        assert_eq!(parse_ics_duration("P1WT2H"), None);
    }

    /// BE-ERR-04 / D-13 (Phase 15): A Berlin-wallclock-as-UTC ".000Z" string
    /// stored in the DB MUST be byte-identical to format_utc_canonical of the
    /// same chrono::DateTime<Utc>, otherwise lexicographic comparison breaks.
    #[test]
    fn test_format_utc_canonical_matches_db_pseudo_utc_string() {
        let stored: &str = "2026-06-15T14:00:00.000Z";
        let dt = chrono::DateTime::parse_from_rfc3339(stored)
            .expect("Pseudo-UTC parse")
            .with_timezone(&chrono::Utc);
        let formatted = format_utc_canonical(dt);
        assert_eq!(
            formatted, stored,
            "format_utc_canonical must produce byte-identical strings for SQL lex compare"
        );
    }

    /// BE-ERR-04 / D-13 (Phase 15): Negative control. to_rfc3339 produces a
    /// "+00:00" suffix that does NOT match the Pseudo-UTC ".000Z" form.
    #[test]
    fn test_to_rfc3339_does_not_match_db_pseudo_utc_string() {
        let dt = Utc.with_ymd_and_hms(2026, 6, 15, 14, 0, 0).unwrap();
        let rfc = dt.to_rfc3339();
        assert_ne!(rfc, "2026-06-15T14:00:00.000Z");
        assert!(rfc.ends_with("+00:00"));
    }
}

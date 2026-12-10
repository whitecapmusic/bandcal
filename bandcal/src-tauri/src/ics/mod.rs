/// RFC 5545-compliant ICS string builder for BandCal.
///
/// Builds complete VCALENDAR strings with:
/// - Explicit CRLF (\r\n) line endings (RFC 5545 §3.1)
/// - Static VTIMEZONE Europe/Berlin block (RFC 5545 §3.6.5)
/// - ORGANIZER + ATTENDEE role mapping
/// - Line folding at 75 octets (RFC 5545 §3.1)
/// - Text escaping (RFC 5545 §3.3.11)
use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use chrono_tz::Europe::Berlin;

/// Static VTIMEZONE Europe/Berlin block.
/// Source: RFC 5545 §3.6.5 + IANA TZDB; RRULE-based form covers all future dates.
/// Verified via web search 2026-02-23.
pub const VTIMEZONE_BERLIN: &str = "\
BEGIN:VTIMEZONE\r\n\
TZID:Europe/Berlin\r\n\
BEGIN:DAYLIGHT\r\n\
TZOFFSETFROM:+0100\r\n\
TZOFFSETTO:+0200\r\n\
TZNAME:CEST\r\n\
DTSTART:19700329T020000\r\n\
RRULE:FREQ=YEARLY;BYDAY=-1SU;BYMONTH=3\r\n\
END:DAYLIGHT\r\n\
BEGIN:STANDARD\r\n\
TZOFFSETFROM:+0200\r\n\
TZOFFSETTO:+0100\r\n\
TZNAME:CET\r\n\
DTSTART:19701025T030000\r\n\
RRULE:FREQ=YEARLY;BYDAY=-1SU;BYMONTH=10\r\n\
END:STANDARD\r\n\
END:VTIMEZONE\r\n";

/// Attendee information for ICS generation.
pub struct AttendeeInfo {
    pub email: String,
    pub name: String,
    /// "Musiker" | "Crew" | "Manager" | other
    pub role: String,
}

/// Format a DB datetime string as an ICS local-time string (YYYYMMDDTHHmmSS).
///
/// The BandCal UI stores times by appending a literal `Z` suffix to the
/// user-entered local time (Europe/Berlin) without UTC conversion.  For
/// example, a user entering 01:00 Berlin time produces the DB value
/// `2026-02-28T01:00:00.000Z`.  The `Z` is technically incorrect (the value
/// is NOT UTC), but it is an established app-wide convention.
///
/// Therefore this function does NOT perform a UTC→Berlin conversion.  It
/// simply parses the date/time components and formats them as `YYYYMMDDTHHMMSS`
/// for use with `DTSTART;TZID=Europe/Berlin`.
///
/// Example: "2026-02-28T01:00:00.000Z" -> "20260228T010000"
///          "2026-03-15T18:00:00Z"     -> "20260315T180000"
pub fn to_berlin_local(db_datetime: &str) -> String {
    use chrono::NaiveDateTime;

    // DB values are "YYYY-MM-DDTHH:MM:SS.sssZ" or "YYYY-MM-DDTHH:MM:SSZ".
    // Strip the trailing 'Z' (and any milliseconds) to get a plain datetime.
    // The T separator is kept for parsing.
    let base = db_datetime.trim_end_matches(['Z', 'z']);

    // Try with fractional seconds (.sss) first, then without.
    let naive = NaiveDateTime::parse_from_str(base, "%Y-%m-%dT%H:%M:%S%.f")
        .or_else(|_| NaiveDateTime::parse_from_str(base, "%Y-%m-%dT%H:%M:%S"))
        .unwrap_or_else(|_| {
            // Last-resort fallback: parse as a proper UTC instant and use its
            // wall-clock time (maintains correctness for any future UTC values).
            let utc: DateTime<Utc> = db_datetime
                .parse()
                .unwrap_or_else(|_| DateTime::from_timestamp(0, 0).expect("epoch fallback"));
            utc.with_timezone(&Berlin).naive_local()
        });

    naive.format("%Y%m%dT%H%M%S").to_string()
}

/// Fold a single ICS property line per RFC 5545 §3.1.
///
/// If the line is <= 75 octets, append CRLF and return.
/// Otherwise split at 75-octet boundaries (first segment) then 74-octet
/// (continuation segments, accounting for leading SPACE). Returns the full
/// folded string including final CRLF. Does not split mid-UTF-8 codepoint.
pub fn fold_line(line: &str) -> String {
    let max_first = 75usize;
    let max_cont = 74usize; // 74 content bytes + 1 leading SPACE = 75 total

    if line.len() <= max_first {
        return format!("{}\r\n", line);
    }

    let mut result = String::with_capacity(line.len() + 16);
    let bytes = line.as_bytes();
    let mut pos = 0usize;
    let mut first = true;

    while pos < bytes.len() {
        let limit = if first { max_first } else { max_cont };
        let raw_end = (pos + limit).min(bytes.len());

        // Walk back from raw_end until we land on a valid UTF-8 char boundary.
        // This prevents splitting a multi-byte codepoint.
        let end = (pos..=raw_end)
            .rev()
            .find(|&i| std::str::from_utf8(&bytes[pos..i]).is_ok())
            .unwrap_or(raw_end);

        // Safety: we found a valid boundary above.
        let slice = std::str::from_utf8(&bytes[pos..end]).unwrap();

        if !first {
            result.push(' '); // RFC 5545 §3.1: continuation line starts with SPACE
        }
        result.push_str(slice);
        result.push_str("\r\n");

        pos = end;
        first = false;
    }

    result
}

/// Escape special characters in ICS text values per RFC 5545 §3.3.11.
///
/// Escapes: backslash -> \\, semicolon -> \;, comma -> \,, newline/CR -> \n
pub fn escape_text(text: &str) -> String {
    // Order matters: escape backslash first to avoid double-escaping
    text.replace('\\', "\\\\")
        .replace(';', "\\;")
        .replace(',', "\\,")
        .replace("\r\n", "\\n")
        .replace(['\r', '\n'], "\\n")
}

/// Strip CR and LF characters from a string.
///
/// Used at ICS output time (not at DB save) for ORGANIZER and ATTENDEE
/// CN/mailto values, where embedded `\r\n` would inject extra ICS header
/// lines. RFC 5545 §3.1 does not provide an escape mechanism inside
/// quoted-string param values, so we strip rather than escape.
///
/// Scope is strictly `\r` and `\n` only (per phase-16 D-08). Other
/// CN-problematic characters (e.g. `"`) are handled by [`cn_param_value`],
/// which the CN parameters of ORGANIZER and ATTENDEE use instead.
pub(crate) fn strip_crlf(s: &str) -> String {
    s.replace(['\r', '\n'], "")
}

/// Sanitize a display name for use inside a quoted `CN="…"` param-value.
///
/// RFC 5545 §3.1 has no escape mechanism inside a quoted-string param-value,
/// so a `"` in the name cannot be escaped and would close the quote early
/// (parameter injection, e.g. `x";ROLE=CHAIR;CN="y`). Therefore: CR/LF are
/// stripped (see [`strip_crlf`]), every `"` is replaced by `'` (replaced, not
/// removed, so the name stays readable — INT-06 / D-16), and remaining control
/// characters are removed. Comma, colon and semicolon are legal inside the
/// quotes and stay untouched.
fn cn_param_value(s: &str) -> String {
    strip_crlf(s)
        .replace('"', "'")
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

/// Assert that the ICS string has no bare LF — every \n must be preceded by \r.
///
/// Panics with a descriptive message if a bare LF is found.
/// Use in unit tests to enforce RFC 5545 CRLF requirement.
pub fn assert_crlf(ics: &str) {
    let bytes = ics.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            assert!(
                i > 0 && bytes[i - 1] == b'\r',
                "Bare \\n at byte position {} — ICS violates RFC 5545 CRLF requirement. \
                 Context: {:?}",
                i,
                &ics[i.saturating_sub(20)..std::cmp::min(i + 20, ics.len())]
            );
        }
    }
}

/// Build a complete RFC 5545-compliant VCALENDAR string.
///
/// Constructs the full ICS body with explicit CRLF line endings, a static
/// VTIMEZONE Europe/Berlin block, ORGANIZER/ATTENDEE lines with role mapping,
/// and line folding on long properties.
///
/// Manager-role attendees are excluded from the ATTENDEE list (they appear
/// only as the ORGANIZER per RFC 5546 §3.2).
///
/// # Arguments
/// - `method`: "REQUEST" | "CANCEL"
/// - `uid`: event UID (appended with @bandcal.app)
/// - `sequence`: SEQUENCE value from DB
/// - `status`: "TENTATIVE" | "CONFIRMED" | "CANCELLED"
/// - `summary`: event title
/// - `description`: optional description
/// - `location`: optional location
/// - `dtstart`: UTC ISO 8601 string (converted to Berlin local for TZID form)
/// - `dtend`: UTC ISO 8601 string
/// - `organizer_name`: display name of organizer
/// - `organizer_email`: email of organizer (= SMTP From address per RFC 5546)
/// - `attendees`: list of attendees (Manager role excluded from output)
#[allow(clippy::too_many_arguments)]
pub fn build_ics(
    method: &str,
    uid: &str,
    sequence: i64,
    status: &str,
    summary: &str,
    description: Option<&str>,
    location: Option<&str>,
    dtstart: &str,
    dtend: &str,
    all_day: bool,
    organizer_name: &str,
    organizer_email: &str,
    attendees: &[AttendeeInfo],
) -> crate::error::Result<String> {
    let dtstamp = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();

    let mut ics = String::new();

    // VCALENDAR header
    ics.push_str("BEGIN:VCALENDAR\r\n");
    ics.push_str("VERSION:2.0\r\n");
    ics.push_str("PRODID:-//BandCal//BandCal 1.0//DE\r\n");
    ics.push_str("CALSCALE:GREGORIAN\r\n");
    ics.push_str(&format!("METHOD:{}\r\n", method));

    // VTIMEZONE block only needed for timed events (not VALUE=DATE)
    if !all_day {
        ics.push_str(VTIMEZONE_BERLIN);
    }

    // VEVENT
    ics.push_str("BEGIN:VEVENT\r\n");
    ics.push_str(&format!("UID:{}@bandcal.app\r\n", uid));
    ics.push_str(&format!("SEQUENCE:{}\r\n", sequence));
    ics.push_str(&format!("DTSTAMP:{}\r\n", dtstamp));

    if all_day {
        // All-day: VALUE=DATE format (RFC 5545 §3.3.4)
        // MAIL-05: fail-closed statt ungeprueftem Byte-Slice (korrupte DB-Werte -> Err, kein Panic)
        let start_date_str = crate::dateutil::date_prefix(dtstart).map_err(|e| {
            crate::error::AppError::Other(format!("build_ics: ungültiges Start-Datum: {}", e))
        })?; // "YYYY-MM-DD"
        let dtstart_date = start_date_str.replace('-', "");

        // DTEND is exclusive: parse end date and add 1 day
        let end_date_str = crate::dateutil::date_prefix(dtend).map_err(|e| {
            crate::error::AppError::Other(format!("build_ics: ungültiges End-Datum: {}", e))
        })?;
        let end_date = NaiveDate::parse_from_str(end_date_str, "%Y-%m-%d").map_err(|e| {
            crate::error::AppError::Other(format!(
                "build_ics: ungültiges End-Datum '{}': {}",
                end_date_str, e
            ))
        })?;
        let dtend_date = end_date + TimeDelta::days(1);
        let dtend_formatted = dtend_date.format("%Y%m%d").to_string();

        ics.push_str(&format!("DTSTART;VALUE=DATE:{}\r\n", dtstart_date));
        ics.push_str(&format!("DTEND;VALUE=DATE:{}\r\n", dtend_formatted));
    } else {
        // Timed: TZID=Europe/Berlin format
        ics.push_str(&format!(
            "DTSTART;TZID=Europe/Berlin:{}\r\n",
            to_berlin_local(dtstart)
        ));
        ics.push_str(&format!(
            "DTEND;TZID=Europe/Berlin:{}\r\n",
            to_berlin_local(dtend)
        ));
    }

    // SUMMARY — fold if needed
    let summary_escaped = escape_text(summary);
    ics.push_str(&fold_line(&format!("SUMMARY:{}", summary_escaped)));

    // STATUS
    ics.push_str(&format!("STATUS:{}\r\n", status));

    // Optional LOCATION
    if let Some(loc) = location {
        let loc_escaped = escape_text(loc);
        ics.push_str(&fold_line(&format!("LOCATION:{}", loc_escaped)));
    }

    // Optional DESCRIPTION
    if let Some(desc) = description {
        let desc_escaped = escape_text(desc);
        ics.push_str(&fold_line(&format!("DESCRIPTION:{}", desc_escaped)));
    }

    // ORGANIZER — CN quoted per RFC 5545, folded if > 75 octets
    let organizer_line = format!(
        "ORGANIZER;CN=\"{}\":mailto:{}",
        cn_param_value(organizer_name),
        strip_crlf(organizer_email)
    );
    ics.push_str(&fold_line(&organizer_line));

    // ATTENDEEs — exclude Manager role (RFC 5546 §3.2: organizer must not also be attendee)
    for att in attendees {
        if att.role == "Manager" {
            continue;
        }
        let ics_role = match att.role.as_str() {
            "Musiker" => "REQ-PARTICIPANT",
            "Crew" => "OPT-PARTICIPANT",
            _ => "NON-PARTICIPANT",
        };
        let attendee_line = format!(
            "ATTENDEE;ROLE={};PARTSTAT=NEEDS-ACTION;RSVP=TRUE;CN=\"{}\":mailto:{}",
            ics_role,
            cn_param_value(&att.name),
            strip_crlf(&att.email)
        );
        ics.push_str(&fold_line(&attendee_line));
    }

    ics.push_str("END:VEVENT\r\n");
    ics.push_str("END:VCALENDAR\r\n");

    Ok(ics)
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn make_attendees() -> Vec<AttendeeInfo> {
        vec![
            AttendeeInfo {
                email: "lisa@test.de".to_string(),
                name: "Lisa".to_string(),
                role: "Musiker".to_string(),
            },
            AttendeeInfo {
                email: "tom@test.de".to_string(),
                name: "Tom".to_string(),
                role: "Crew".to_string(),
            },
            AttendeeInfo {
                email: "manager@band.de".to_string(),
                name: "Max".to_string(),
                role: "Manager".to_string(),
            },
        ]
    }

    fn build_all_day_ics(start: &str, end: &str) -> crate::error::Result<String> {
        build_ics(
            "REQUEST",
            "abc-123",
            0,
            "CONFIRMED",
            "Ganztags",
            None,
            None,
            start,
            end,
            true,
            "Max Mustermann",
            "max@band.de",
            &make_attendees(),
        )
    }

    #[test]
    fn mail05_build_ics_all_day_corrupt_start_errs() {
        // kurz / Multibyte ueber Byte 10 / kein Datum: vor dem Fix Panic
        for bad in ["2026-1", "", "2026-01-0ä-01T00:00:00Z", "abcdefghijk"] {
            let res = build_all_day_ics(bad, "2026-03-16T00:00:00.000Z");
            assert!(res.is_err(), "Start {bad:?} muss Err liefern");
        }
    }

    #[test]
    fn mail05_build_ics_all_day_corrupt_end_errs() {
        for bad in ["2026-1", "", "2026-01-0ä-01T00:00:00Z", "abcdefghijk"] {
            let res = build_all_day_ics("2026-03-15T00:00:00.000Z", bad);
            assert!(res.is_err(), "Ende {bad:?} muss Err liefern");
        }
        // Positivkontrolle: gueltige Werte bauen weiterhin
        let ok = build_all_day_ics("2026-03-15T00:00:00.000Z", "2026-03-15T00:00:00.000Z")
            .expect("gueltig");
        assert!(ok.contains("DTSTART;VALUE=DATE:20260315"));
        assert!(ok.contains("DTEND;VALUE=DATE:20260316"));
    }

    fn build_request_ics() -> String {
        build_ics(
            "REQUEST",
            "abc-123",
            0,
            "CONFIRMED",
            "Gig im Jazzkeller",
            Some("Ein toller Gig"),
            Some("Jazzkeller Berlin"),
            "2026-03-15T18:00:00Z",
            "2026-03-15T20:00:00Z",
            false,
            "Max Mustermann",
            "max@band.de",
            &make_attendees(),
        )
        .unwrap()
    }

    #[test]
    fn test_crlf_compliance() {
        let ics = build_request_ics();
        assert_crlf(&ics);
    }

    #[test]
    fn test_vtimezone_present() {
        let ics = build_request_ics();
        assert!(
            ics.contains("BEGIN:VTIMEZONE\r\n"),
            "ICS must contain BEGIN:VTIMEZONE"
        );
        assert!(
            ics.contains("END:VTIMEZONE\r\n"),
            "ICS must contain END:VTIMEZONE"
        );
        assert!(
            ics.contains("TZID:Europe/Berlin\r\n"),
            "VTIMEZONE must have TZID:Europe/Berlin"
        );
    }

    #[test]
    fn test_uid_format() {
        let ics = build_request_ics();
        assert!(
            ics.contains("UID:abc-123@bandcal.app\r\n"),
            "UID must be in format uid@bandcal.app"
        );
    }

    #[test]
    fn test_method_request() {
        let ics = build_request_ics();
        assert!(ics.contains("METHOD:REQUEST\r\n"), "METHOD must be REQUEST");
        assert!(
            ics.starts_with("BEGIN:VCALENDAR\r\n"),
            "Must start with BEGIN:VCALENDAR"
        );
        assert!(
            ics.ends_with("END:VCALENDAR\r\n"),
            "Must end with END:VCALENDAR"
        );
        assert!(ics.contains("VERSION:2.0\r\n"), "Must contain VERSION:2.0");
        assert!(
            ics.contains("PRODID:-//BandCal//BandCal 1.0//DE\r\n"),
            "Must contain correct PRODID"
        );
    }

    #[test]
    fn test_method_cancel() {
        let ics = build_ics(
            "CANCEL",
            "abc-123",
            1,
            "CANCELLED",
            "Gig im Jazzkeller",
            None,
            None,
            "2026-03-15T18:00:00Z",
            "2026-03-15T20:00:00Z",
            false,
            "Max Mustermann",
            "max@band.de",
            &[],
        )
        .unwrap();
        assert!(ics.contains("METHOD:CANCEL\r\n"), "METHOD must be CANCEL");
        assert!(
            ics.contains("STATUS:CANCELLED\r\n"),
            "STATUS must be CANCELLED"
        );
    }

    /// Helper: unfold an ICS string by removing CRLF+SPACE continuations.
    fn unfold_ics(ics: &str) -> String {
        ics.replace("\r\n ", "")
    }

    #[test]
    fn test_attendee_role_mapping() {
        let ics = build_request_ics();
        let unfolded = unfold_ics(&ics);
        assert!(
            unfolded.contains("ATTENDEE;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=TRUE;CN=\"Lisa\":mailto:lisa@test.de\r\n"),
            "Musiker must have ROLE=REQ-PARTICIPANT with quoted CN"
        );
        assert!(
            unfolded.contains("ATTENDEE;ROLE=OPT-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=TRUE;CN=\"Tom\":mailto:tom@test.de\r\n"),
            "Crew must have ROLE=OPT-PARTICIPANT with quoted CN"
        );
    }

    #[test]
    fn test_manager_excluded_from_attendees() {
        let ics = build_request_ics();
        // Manager must not appear as ATTENDEE (only as ORGANIZER)
        let attendee_lines: Vec<&str> = ics.lines().filter(|l| l.starts_with("ATTENDEE")).collect();
        for line in &attendee_lines {
            assert!(
                !line.contains("manager@band.de"),
                "Manager must not appear as ATTENDEE: {}",
                line
            );
        }
    }

    #[test]
    fn test_organizer_line() {
        let ics = build_request_ics();
        assert!(
            ics.contains("ORGANIZER;CN=\"Max Mustermann\":mailto:max@band.de\r\n"),
            "ORGANIZER line must use quoted CN format"
        );
    }

    #[test]
    fn test_to_berlin_local_no_conversion() {
        // The DB stores local Berlin time with a spurious Z suffix.
        // to_berlin_local must NOT apply UTC→Berlin conversion; it must
        // preserve the wall-clock time as-is.
        let result = to_berlin_local("2026-03-15T18:00:00Z");
        assert_eq!(
            result, "20260315T180000",
            "Wall-clock time must be preserved (no UTC offset)"
        );
    }

    #[test]
    fn test_to_berlin_local_with_millis() {
        // UI produces millisecond precision: "2026-02-28T01:00:00.000Z"
        let result = to_berlin_local("2026-02-28T01:00:00.000Z");
        assert_eq!(
            result, "20260228T010000",
            "Millisecond suffix must be stripped, time preserved"
        );
    }

    #[test]
    fn test_fold_line_short() {
        // Line <= 75 chars should not be folded, just CRLF appended
        let short = "SUMMARY:Hello";
        let result = fold_line(short);
        assert_eq!(result, "SUMMARY:Hello\r\n", "Short line must not be folded");
        assert!(
            !result.contains("\r\n "),
            "Short line must not have continuation"
        );
    }

    #[test]
    fn test_fold_line_long() {
        // Line > 75 chars must be folded with CRLF + SPACE continuation
        let long_line = "DESCRIPTION:A very long description that exceeds seventy-five octets and must be folded at the boundary";
        let result = fold_line(long_line);

        // Result must end with CRLF
        assert!(result.ends_with("\r\n"), "Folded line must end with CRLF");

        // All lines (split by CRLF) must be <= 75 octets
        let lines: Vec<&str> = result.split("\r\n").filter(|l| !l.is_empty()).collect();
        assert!(
            lines.len() > 1,
            "Long line must be folded into multiple segments"
        );
        for (i, line) in lines.iter().enumerate() {
            assert!(
                line.len() <= 75,
                "Line segment {} has {} octets, max is 75: '{}'",
                i,
                line.len(),
                line
            );
        }
        // Continuation lines must start with SPACE
        for line in lines.iter().skip(1) {
            assert!(
                line.starts_with(' '),
                "Continuation line must start with SPACE: '{}'",
                line
            );
        }
    }

    #[test]
    fn test_escape_text() {
        let input = r#"Hello\World; comma,here"#;
        let escaped = escape_text(input);
        assert!(escaped.contains(r"\\"), "Backslash must be escaped");
        assert!(escaped.contains(r"\;"), "Semicolon must be escaped");
        assert!(escaped.contains(r"\,"), "Comma must be escaped");

        // Newlines must be escaped to \n (literal backslash + n)
        let with_newline = "Line1\nLine2";
        let escaped_nl = escape_text(with_newline);
        assert!(
            escaped_nl.contains("\\n"),
            "Newline must be escaped to \\n in ICS text"
        );
    }

    #[test]
    fn test_sequence_in_output() {
        let ics = build_ics(
            "REQUEST",
            "seq-test",
            5,
            "CONFIRMED",
            "Test",
            None,
            None,
            "2026-03-15T18:00:00Z",
            "2026-03-15T20:00:00Z",
            false,
            "Max",
            "max@band.de",
            &[],
        )
        .unwrap();
        assert!(ics.contains("SEQUENCE:5\r\n"), "SEQUENCE must be 5");
    }

    #[test]
    fn test_status_tentative() {
        let ics = build_ics(
            "REQUEST",
            "status-test",
            0,
            "TENTATIVE",
            "Test",
            None,
            None,
            "2026-03-15T18:00:00Z",
            "2026-03-15T20:00:00Z",
            false,
            "Max",
            "max@band.de",
            &[],
        )
        .unwrap();
        assert!(
            ics.contains("STATUS:TENTATIVE\r\n"),
            "STATUS must be TENTATIVE"
        );
    }

    #[test]
    fn test_status_confirmed() {
        let ics = build_request_ics();
        assert!(
            ics.contains("STATUS:CONFIRMED\r\n"),
            "STATUS must be CONFIRMED"
        );
    }

    #[test]
    fn test_cn_with_comma() {
        // Names with commas must be safely quoted in CN
        let attendees = vec![AttendeeInfo {
            email: "hans@test.de".to_string(),
            name: "Mueller, Hans".to_string(),
            role: "Musiker".to_string(),
        }];
        let ics = build_ics(
            "REQUEST",
            "cn-comma-test",
            0,
            "CONFIRMED",
            "Test Event",
            None,
            None,
            "2026-03-15T18:00:00Z",
            "2026-03-15T20:00:00Z",
            false,
            "Mueller, Hans",
            "hans@test.de",
            &attendees,
        )
        .unwrap();
        assert_crlf(&ics);
        assert!(
            ics.contains("CN=\"Mueller, Hans\""),
            "CN with comma must be double-quoted"
        );
        // Organizer also has comma in name
        assert!(
            ics.contains("ORGANIZER;CN=\"Mueller, Hans\":mailto:hans@test.de"),
            "ORGANIZER CN with comma must be double-quoted"
        );
    }

    #[test]
    fn test_long_attendee_folded() {
        // Create an attendee with a very long name + email to exceed 75 octets
        let long_name = "Maximilian Alexander von Hohenzollern-Sigmaringen";
        let long_email =
            "maximilian.alexander.von.hohenzollern-sigmaringen@very-long-domain-name-example.de";
        let attendees = vec![AttendeeInfo {
            email: long_email.to_string(),
            name: long_name.to_string(),
            role: "Musiker".to_string(),
        }];
        let ics = build_ics(
            "REQUEST",
            "fold-test",
            0,
            "CONFIRMED",
            "Test",
            None,
            None,
            "2026-03-15T18:00:00Z",
            "2026-03-15T20:00:00Z",
            false,
            long_name,
            long_email,
            &attendees,
        )
        .unwrap();
        assert_crlf(&ics);

        // Both ORGANIZER and ATTENDEE lines should be folded (contain CRLF+SPACE continuation)
        // Extract the raw folded content for ATTENDEE
        let attendee_start = ics.find("ATTENDEE;").expect("ATTENDEE line must exist");
        let attendee_section = &ics[attendee_start..];
        // The folded line should have at least one continuation (CRLF + SPACE)
        assert!(
            attendee_section.contains("\r\n "),
            "Long ATTENDEE line must be folded with CRLF+SPACE continuation"
        );

        // Verify each physical line is <= 75 octets
        for line in ics.split("\r\n") {
            if line.is_empty() {
                continue;
            }
            assert!(
                line.len() <= 75,
                "Line exceeds 75 octets ({} octets): '{}'",
                line.len(),
                line
            );
        }
    }

    #[test]
    fn test_dtstart_berlin_tzid() {
        let ics = build_request_ics();
        // DB stores local Berlin time with spurious Z: "2026-03-15T18:00:00Z" means 18:00 Berlin.
        // to_berlin_local must NOT add UTC offset — time must stay at 18:00 / 20:00.
        assert!(
            ics.contains("DTSTART;TZID=Europe/Berlin:20260315T180000\r\n"),
            "DTSTART must use TZID=Europe/Berlin with the DB wall-clock time (no UTC conversion)"
        );
        assert!(
            ics.contains("DTEND;TZID=Europe/Berlin:20260315T200000\r\n"),
            "DTEND must use TZID=Europe/Berlin with the DB wall-clock time (no UTC conversion)"
        );
    }

    // --- cn_param_value / INT-06 (phase 09, D-16) ---

    fn build_cn_ics(organizer_name: &str, attendees: &[AttendeeInfo]) -> String {
        build_ics(
            "REQUEST",
            "cn-quote-test",
            0,
            "CONFIRMED",
            "Test Event",
            None,
            None,
            "2026-03-15T18:00:00Z",
            "2026-03-15T20:00:00Z",
            false,
            organizer_name,
            "max@band.de",
            attendees,
        )
        .unwrap()
    }

    #[test]
    fn int06_ics_cn_quote_in_attendee_name_adds_no_param() {
        let attendees = vec![AttendeeInfo {
            email: "m@test.de".to_string(),
            name: "x\";ROLE=CHAIR;CN=\"y".to_string(),
            role: "Musiker".to_string(),
        }];
        let ics = build_cn_ics("Max Mustermann", &attendees);
        assert_crlf(&ics);
        let unfolded = unfold_ics(&ics);
        let lines: Vec<&str> = unfolded
            .lines()
            .filter(|l| l.starts_with("ATTENDEE"))
            .collect();
        assert_eq!(lines.len(), 1, "exactly one ATTENDEE line expected");
        assert_eq!(
            lines[0].matches('"').count(),
            2,
            "ATTENDEE line must contain exactly two double quotes: {}",
            lines[0]
        );
        assert_eq!(
            lines[0],
            "ATTENDEE;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=TRUE;CN=\"x';ROLE=CHAIR;CN='y\":mailto:m@test.de"
        );
    }

    #[test]
    fn int06_ics_cn_quote_in_organizer_name_adds_no_param() {
        let ics = build_cn_ics("Band \"Die Lauten\"", &make_attendees());
        assert_crlf(&ics);
        let unfolded = unfold_ics(&ics);
        let lines: Vec<&str> = unfolded
            .lines()
            .filter(|l| l.starts_with("ORGANIZER"))
            .collect();
        assert_eq!(lines.len(), 1, "exactly one ORGANIZER line expected");
        assert_eq!(
            lines[0],
            "ORGANIZER;CN=\"Band 'Die Lauten'\":mailto:max@band.de"
        );
    }

    #[test]
    fn int06_ics_cn_control_chars_removed() {
        assert_eq!(cn_param_value("A\u{0007}n\tna\u{007f}"), "Anna");
    }

    #[test]
    fn int06_ics_cn_keeps_comma_colon_semicolon() {
        let input = "Müller, Hans: a;b (Bass) @x";
        assert_eq!(cn_param_value(input), input);
    }

    #[test]
    fn int06_ics_cn_crlf_and_quote_combined() {
        assert_eq!(cn_param_value("Mal\r\n\"lory"), "Mal'lory");
    }

    #[test]
    fn int06_ics_cn_plain_name_is_identity() {
        assert_eq!(cn_param_value("Max Mustermann"), "Max Mustermann");
    }

    // --- strip_crlf unit tests (phase 16 SEC-02) ---

    #[test]
    fn test_strip_crlf_identity_clean_string() {
        assert_eq!(strip_crlf("normal"), "normal");
    }

    #[test]
    fn test_strip_crlf_removes_crlf_sequence() {
        assert_eq!(strip_crlf("foo\r\nbar"), "foobar");
    }

    #[test]
    fn test_strip_crlf_removes_bare_lf() {
        assert_eq!(strip_crlf("foo\nbar"), "foobar");
    }

    #[test]
    fn test_strip_crlf_removes_bare_cr() {
        assert_eq!(strip_crlf("foo\rbar"), "foobar");
    }

    // --- ICS injection integration test (phase 16 SEC-02 D-13.5) ---

    #[test]
    fn test_ics_no_header_injection_via_attendee_name() {
        // Simulate an attacker-controlled name with embedded CRLF that tries to
        // inject a BCC header line into the ATTENDEE block.
        let malicious_attendees = vec![AttendeeInfo {
            email: "lisa@test.de".to_string(),
            name: "Mallory\r\nBCC: evil@x.de".to_string(),
            role: "Musiker".to_string(),
        }];

        let ics = build_ics(
            "REQUEST",
            "abc-123",
            0,
            "CONFIRMED",
            "Gig im Jazzkeller",
            Some("Ein toller Gig"),
            Some("Jazzkeller Berlin"),
            "2026-03-15T18:00:00Z",
            "2026-03-15T20:00:00Z",
            false,
            "Max Mustermann",
            "max@band.de",
            &malicious_attendees,
        )
        .unwrap();

        // 1. RFC 5545 CRLF compliance — assert_crlf must not panic.
        assert_crlf(&ics);

        // 2. No injected BCC header line.
        let bcc_count = ics.lines().filter(|l| l.starts_with("BCC")).count();
        assert_eq!(
            bcc_count, 0,
            "ICS must not contain any BCC header line (CRLF injection blocked)"
        );

        // 3. The stripped CN value must be present after unfolding.
        // strip_crlf produces "MalloryBCC: evil@x.de" (concat without CRLF).
        // Unfold first because line folding may split the CN value across physical lines.
        let unfolded = unfold_ics(&ics);
        assert!(
            unfolded.contains("CN=\"MalloryBCC: evil@x.de\""),
            "ATTENDEE CN must contain the CRLF-stripped concatenation (after unfold). ICS was:\n{}",
            ics
        );

        // 4. Exactly one ATTENDEE line for this single attendee (check unfolded).
        let attendee_count = unfolded
            .lines()
            .filter(|l| l.starts_with("ATTENDEE"))
            .count();
        assert_eq!(
            attendee_count, 1,
            "Exactly one ATTENDEE line expected for one attendee"
        );
    }
}

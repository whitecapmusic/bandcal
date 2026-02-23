/// RFC 5545-compliant ICS string builder for BandCal.
///
/// Builds complete VCALENDAR strings with:
/// - Explicit CRLF (\r\n) line endings (RFC 5545 §3.1)
/// - Static VTIMEZONE Europe/Berlin block (RFC 5545 §3.6.5)
/// - ORGANIZER + ATTENDEE role mapping
/// - Line folding at 75 octets (RFC 5545 §3.1)
/// - Text escaping (RFC 5545 §3.3.11)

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

/// Convert a UTC ISO 8601 string to Europe/Berlin local time formatted as YYYYMMDDTHHmmSS.
///
/// Example: "2026-03-15T18:00:00Z" -> "20260315T190000" (CET = UTC+1)
///          "2026-07-15T17:00:00Z" -> "20260715T190000" (CEST = UTC+2)
pub fn to_berlin_local(utc_iso: &str) -> String {
    todo!("implement to_berlin_local")
}

/// Fold a single ICS property line per RFC 5545 §3.1.
///
/// If the line is <= 75 octets, append CRLF and return.
/// Otherwise split at 75-octet boundaries (first segment) then 74-octet
/// (continuation segments, accounting for leading SPACE). Returns the full
/// folded string including final CRLF. Does not split mid-UTF-8 codepoint.
pub fn fold_line(line: &str) -> String {
    todo!("implement fold_line")
}

/// Escape special characters in ICS text values per RFC 5545 §3.3.11.
///
/// Escapes: backslash -> \\, semicolon -> \;, comma -> \,, newline/CR -> \n
pub fn escape_text(text: &str) -> String {
    todo!("implement escape_text")
}

/// Assert that the ICS string has no bare LF — every \n must be preceded by \r.
///
/// Panics with a descriptive message if a bare LF is found.
/// Use in unit tests to enforce RFC 5545 CRLF requirement.
pub fn assert_crlf(ics: &str) {
    todo!("implement assert_crlf")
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
    organizer_name: &str,
    organizer_email: &str,
    attendees: &[AttendeeInfo],
) -> String {
    todo!("implement build_ics")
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
            "Max Mustermann",
            "max@band.de",
            &make_attendees(),
        )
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
        assert!(
            ics.contains("METHOD:REQUEST\r\n"),
            "METHOD must be REQUEST"
        );
        assert!(ics.starts_with("BEGIN:VCALENDAR\r\n"), "Must start with BEGIN:VCALENDAR");
        assert!(ics.ends_with("END:VCALENDAR\r\n"), "Must end with END:VCALENDAR");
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
            "Max Mustermann",
            "max@band.de",
            &[],
        );
        assert!(ics.contains("METHOD:CANCEL\r\n"), "METHOD must be CANCEL");
        assert!(ics.contains("STATUS:CANCELLED\r\n"), "STATUS must be CANCELLED");
    }

    #[test]
    fn test_attendee_role_mapping() {
        let ics = build_request_ics();
        assert!(
            ics.contains("ATTENDEE;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=TRUE;CN=Lisa:mailto:lisa@test.de\r\n"),
            "Musiker must have ROLE=REQ-PARTICIPANT"
        );
        assert!(
            ics.contains("ATTENDEE;ROLE=OPT-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=TRUE;CN=Tom:mailto:tom@test.de\r\n"),
            "Crew must have ROLE=OPT-PARTICIPANT"
        );
    }

    #[test]
    fn test_manager_excluded_from_attendees() {
        let ics = build_request_ics();
        // Manager must not appear as ATTENDEE (only as ORGANIZER)
        let attendee_lines: Vec<&str> = ics.lines()
            .filter(|l| l.starts_with("ATTENDEE"))
            .collect();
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
            ics.contains("ORGANIZER;CN=Max Mustermann:mailto:max@band.de\r\n"),
            "ORGANIZER line must use correct format"
        );
    }

    #[test]
    fn test_to_berlin_local_cet() {
        // March 15 = CET (UTC+1), so 18:00 UTC -> 19:00 Berlin
        let result = to_berlin_local("2026-03-15T18:00:00Z");
        assert_eq!(result, "20260315T190000", "CET: 18:00 UTC should be 19:00 Berlin");
    }

    #[test]
    fn test_to_berlin_local_cest() {
        // July 15 = CEST (UTC+2), so 17:00 UTC -> 19:00 Berlin
        let result = to_berlin_local("2026-07-15T17:00:00Z");
        assert_eq!(result, "20260715T190000", "CEST: 17:00 UTC should be 19:00 Berlin");
    }

    #[test]
    fn test_fold_line_short() {
        // Line <= 75 chars should not be folded, just CRLF appended
        let short = "SUMMARY:Hello";
        let result = fold_line(short);
        assert_eq!(result, "SUMMARY:Hello\r\n", "Short line must not be folded");
        assert!(!result.contains("\r\n "), "Short line must not have continuation");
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
        assert!(lines.len() > 1, "Long line must be folded into multiple segments");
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
            "Max",
            "max@band.de",
            &[],
        );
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
            "Max",
            "max@band.de",
            &[],
        );
        assert!(ics.contains("STATUS:TENTATIVE\r\n"), "STATUS must be TENTATIVE");
    }

    #[test]
    fn test_status_confirmed() {
        let ics = build_request_ics();
        assert!(ics.contains("STATUS:CONFIRMED\r\n"), "STATUS must be CONFIRMED");
    }

    #[test]
    fn test_dtstart_berlin_tzid() {
        let ics = build_request_ics();
        // 2026-03-15T18:00:00Z -> Berlin CET (+1) -> 19:00
        assert!(
            ics.contains("DTSTART;TZID=Europe/Berlin:20260315T190000\r\n"),
            "DTSTART must use TZID=Europe/Berlin with converted local time"
        );
        assert!(
            ics.contains("DTEND;TZID=Europe/Berlin:20260315T210000\r\n"),
            "DTEND must use TZID=Europe/Berlin with converted local time"
        );
    }
}

//! Was steckt in der Ressource hinter einer iCloud-Quelle (D-44)?
//!
//! Ein DELETE entfernt immer die ganze Ressource. Nur ein Einzeltermin darf
//! deshalb mit dem BandCal-Termin in iCloud verschwinden; eine Serie (und alles,
//! was nicht sicher als Einzeltermin erkannt ist) bleibt stehen.

use icalendar::{CalendarComponent, Component};

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum SourceKind {
    /// Genau ein VEVENT ohne Wiederholung, mit dieser UID.
    Single { uid: String },
    /// Mehr als ein VEVENT oder RRULE, RDATE oder RECURRENCE-ID am VEVENT.
    Series,
    /// Nicht lesbar: im Zweifel wie eine Serie zu behandeln.
    Unreadable,
}

/// Eigenschaften, die aus einem VEVENT einen Teil einer Serie machen.
const SERIES_PROPERTIES: [&str; 3] = ["RRULE", "RDATE", "RECURRENCE-ID"];

/// Beurteilt den ICS-Text einer ganzen Ressource. Es zaehlt, dass die
/// Eigenschaft da ist, nicht ob ihr Wert lesbar ist. RRULEs in VTIMEZONE oder
/// das Wort in einem Text zaehlen nicht.
pub(crate) fn classify_source(ics: &str) -> SourceKind {
    // Dieselbe Groessengrenze wie beim Pull der Events, nicht die der Blocker.
    let Ok(calendar) =
        crate::ics_guard::parse_calendar_checked(ics, crate::caldav::client::MAX_HTTP_BODY_BYTES)
    else {
        return SourceKind::Unreadable;
    };
    let events: Vec<&icalendar::Event> = calendar
        .components
        .iter()
        .filter_map(|c| match c {
            CalendarComponent::Event(event) => Some(event),
            _ => None,
        })
        .collect();
    let [event] = events[..] else {
        return if events.is_empty() {
            SourceKind::Unreadable
        } else {
            SourceKind::Series
        };
    };
    let recurring = event
        .properties()
        .keys()
        .chain(event.multi_properties().keys())
        .any(|name| {
            SERIES_PROPERTIES
                .iter()
                .any(|series| name.eq_ignore_ascii_case(series))
        });
    if recurring {
        return SourceKind::Series;
    }
    match event.get_uid() {
        Some(uid) if !uid.is_empty() => SourceKind::Single {
            uid: uid.to_string(),
        },
        _ => SourceKind::Unreadable,
    }
}

/// [`classify_source`] abseits der async-Worker, wie `parse_calendar_guarded`.
pub(crate) async fn classify_source_guarded(ics: String) -> SourceKind {
    tauri::async_runtime::spawn_blocking(move || classify_source(&ics))
        .await
        .unwrap_or(SourceKind::Unreadable)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn calendar(components: &str) -> String {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//t//DE\r\n{components}END:VCALENDAR\r\n"
        )
    }

    fn vevent(extra: &str) -> String {
        format!(
            "BEGIN:VEVENT\r\nUID:u1\r\nDTSTART:20260601T190000Z\r\n\
             DTEND:20260601T210000Z\r\n{extra}SUMMARY:Test\r\nEND:VEVENT\r\n"
        )
    }

    const TIMEZONE: &str = "BEGIN:VTIMEZONE\r\nTZID:Europe/Berlin\r\nBEGIN:STANDARD\r\n\
         DTSTART:19701025T030000\r\nRRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU\r\n\
         TZOFFSETFROM:+0200\r\nTZOFFSETTO:+0100\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n";

    #[test]
    fn classify_source_cases() {
        let single = SourceKind::Single {
            uid: "u1".to_string(),
        };
        let cases: Vec<(&str, String, SourceKind)> = vec![
            ("Einzeltermin", calendar(&vevent("")), single.clone()),
            (
                "RRULE nur in VTIMEZONE",
                calendar(&format!("{TIMEZONE}{}", vevent(""))),
                single.clone(),
            ),
            (
                "RRULE nur als Wort",
                calendar(&vevent("DESCRIPTION:RRULE:FREQ=WEEKLY\r\n")),
                single,
            ),
            (
                "RRULE",
                calendar(&vevent("RRULE:FREQ=WEEKLY\r\n")),
                SourceKind::Series,
            ),
            (
                "rrule klein",
                calendar(&vevent("rrule:FREQ=WEEKLY\r\n")),
                SourceKind::Series,
            ),
            (
                "nur RDATE",
                calendar(&vevent("RDATE:20260608T190000Z\r\n")),
                SourceKind::Series,
            ),
            (
                "rdate klein",
                calendar(&vevent("rdate:20260608T190000Z\r\n")),
                SourceKind::Series,
            ),
            (
                "ein VEVENT mit RECURRENCE-ID",
                calendar(&vevent("RECURRENCE-ID:20260601T190000Z\r\n")),
                SourceKind::Series,
            ),
            (
                "zwei VEVENTs",
                calendar(&format!("{}{}", vevent(""), vevent(""))),
                SourceKind::Series,
            ),
            ("leer", String::new(), SourceKind::Unreadable),
            (
                "kein ICS",
                "THIS IS NOT ICS".to_string(),
                SourceKind::Unreadable,
            ),
            ("ohne VEVENT", calendar(TIMEZONE), SourceKind::Unreadable),
            (
                "VEVENT ohne UID",
                calendar("BEGIN:VEVENT\r\nDTSTART:20260601T190000Z\r\nEND:VEVENT\r\n"),
                SourceKind::Unreadable,
            ),
        ];
        for (case, ics, expected) in cases {
            assert_eq!(classify_source(&ics), expected, "{case}");
        }
    }
}

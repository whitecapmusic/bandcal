//! SEC-02: Vorpruefung (Tiefe/Groesse) fuer fremde ICS-Texte, bevor der
//! rekursive `icalendar`-Parser sie sieht.
//!
//! Der Parser von `icalendar` 0.17.6 rekursiert pro `BEGIN:` ohne Zaehler; ein
//! tief verschachtelter Body erzeugt einen Stack-Overflow, der den Prozess
//! abbricht und sich nicht abfangen laesst (CWE-674). Jede Parse-Stelle fuer
//! untrusted ICS (Feed, CalDAV) geht deshalb ueber dieses Modul.

/// Maximale Verschachtelungstiefe eines ICS (VCALENDAR zaehlt als Ebene 1).
///
/// Echtes ICS hat 3-4 Ebenen (VCALENDAR > VEVENT > VALARM bzw.
/// VCALENDAR > VTIMEZONE > STANDARD). Gemessene Debug-Absturzschwelle des
/// Parsers: Tiefe 100 geht, Tiefe 200 stuerzt ab. Acht liegt damit mehr als
/// Faktor 12 unter der Schwelle und Faktor 2 ueber realen Daten.
pub(crate) const MAX_ICS_NESTING_DEPTH: usize = 8;

/// Maximale Groesse eines einzelnen CalDAV-REPORT-Eintrags (ein VCALENDAR) im
/// **Blocker**-Pull. Der Event-Pull nutzt stattdessen die REPORT-Kappe
/// `MAX_HTTP_BODY_BYTES` (Review WR-02: Events mit grossen Anhaengen wurden vor
/// Phase 7 importiert und duerfen nicht still einfrieren).
///
/// Der RDATE/EXDATE-Deckel liegt bei 10 000 Werten je Property (je ca. 25 Byte,
/// zusammen etwa 250 KB); 1 MiB ist damit vierfache Reserve. Annahme ohne Korpus
/// echter iCloud-Eintraege (RESEARCH A4). Zu klein waere sicher: der Eintrag
/// zaehlt als uebersprungen und loest keine Loeschung aus.
pub(crate) const MAX_ICS_ENTRY_BYTES: usize = 1024 * 1024;

/// Prueft Groesse und Verschachtelungstiefe, ohne zu parsen.
///
/// Die Groesse wird auf `ics.len()` geprueft, BEVOR `unfold` alloziert. Die
/// Tiefe spiegelt den Parser: auf entfaltetem Text, `BEGIN:`/`END:` ohne
/// Beachtung der Gross-/Kleinschreibung, Trennung an `\n` mit abgeschnittenem
/// `\r`. Ein `END:` senkt die Tiefe per `saturating_sub`. Das ist sicher, weil
/// der Parser bei einem END mit falschem Namen hart abbricht (`cut(context(
/// "mismatching end", tag(name)))`) und also nie tiefer rekursiert als die
/// hier gezaehlte Tiefe.
pub(crate) fn check_ics_limits(ics: &str, max_bytes: usize) -> Result<(), String> {
    if ics.len() > max_bytes {
        return Err(format!(
            "ICS zu gross: {} Bytes (Limit {})",
            ics.len(),
            max_bytes
        ));
    }

    let unfolded = icalendar::parser::unfold(ics);
    let mut depth: usize = 0;
    for line in unfolded.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if starts_with_ignore_ascii_case(line, "BEGIN:") {
            depth += 1;
            if depth > MAX_ICS_NESTING_DEPTH {
                return Err(format!(
                    "ICS zu tief verschachtelt: Tiefe {} (Limit {})",
                    depth, MAX_ICS_NESTING_DEPTH
                ));
            }
        } else if starts_with_ignore_ascii_case(line, "END:") {
            depth = depth.saturating_sub(1);
        }
    }
    Ok(())
}

fn starts_with_ignore_ascii_case(line: &str, prefix: &str) -> bool {
    line.as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

/// Vorpruefung + Parse auf dem aufrufenden Thread (synchron).
pub(crate) fn parse_calendar_checked(
    ics: &str,
    max_bytes: usize,
) -> Result<icalendar::Calendar, String> {
    check_ics_limits(ics, max_bytes)?;
    ics.parse::<icalendar::Calendar>()
        .map_err(|e| format!("ICS-Parse-Fehler: {e}"))
}

/// Vorpruefung (inkl. `unfold`) UND Parse in `spawn_blocking`: der async-Worker
/// macht weder die Voll-Kopie des Entfaltens noch den rekursiven Parse. Die
/// Fehlertexte sind identisch zu `parse_calendar_checked`.
///
/// `tauri::async_runtime::spawn_blocking`, nie `tokio::task::spawn_blocking`:
/// `tokio` ist im Crate ohne das `rt`-Feature deklariert.
pub(crate) async fn parse_calendar_guarded(
    ics: String,
    max_bytes: usize,
) -> Result<icalendar::Calendar, String> {
    tauri::async_runtime::spawn_blocking(move || parse_calendar_checked(&ics, max_bytes))
        .await
        .map_err(|e| format!("ICS-Parse-Task fehlgeschlagen: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    const BIG: usize = 25 * 1024 * 1024;

    /// VCALENDAR (Ebene 1) + `extra` verschachtelte `X-A`-Ebenen; `tag` und
    /// `eol` variieren Schreibweise und Zeilenende. Testtiefe nie ueber 9.
    fn nested(extra: usize, eol: &str, lower: bool) -> String {
        let (b, e, cal, name) = if lower {
            ("begin", "end", "vcalendar", "x-a")
        } else {
            ("BEGIN", "END", "VCALENDAR", "X-A")
        };
        let mut s = format!("{b}:{cal}{eol}VERSION:2.0{eol}");
        for _ in 0..extra {
            s.push_str(&format!("{b}:{name}{eol}"));
        }
        for _ in 0..extra {
            s.push_str(&format!("{e}:{name}{eol}"));
        }
        s.push_str(&format!("{e}:{cal}{eol}"));
        s
    }

    #[test]
    fn ics_guard_depth_9_rejected() {
        let ics = nested(8, "\r\n", false);
        assert!(check_ics_limits(&ics, BIG).is_err());
        assert!(parse_calendar_checked(&ics, BIG).is_err());
    }

    #[test]
    fn ics_guard_depth_8_accepted() {
        // VCALENDAR (1) + 6 X-A + VEVENT = Tiefe 8
        let mut ics = String::from("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n");
        for _ in 0..6 {
            ics.push_str("BEGIN:X-A\r\n");
        }
        ics.push_str("BEGIN:VEVENT\r\nUID:U1\r\nDTSTART:20270301T100000Z\r\nEND:VEVENT\r\n");
        for _ in 0..6 {
            ics.push_str("END:X-A\r\n");
        }
        ics.push_str("END:VCALENDAR\r\n");
        assert!(check_ics_limits(&ics, BIG).is_ok());
        assert!(parse_calendar_checked(&ics, BIG).is_ok());
    }

    #[test]
    fn ics_guard_depth_lowercase_begin() {
        let ics = nested(8, "\r\n", true);
        assert!(check_ics_limits(&ics, BIG).is_err());
    }

    #[test]
    fn ics_guard_depth_lf_only() {
        let ics = nested(8, "\n", false);
        assert!(check_ics_limits(&ics, BIG).is_err());
    }

    #[test]
    fn ics_guard_depth_folded_begin() {
        let mut ics = nested(8, "\r\n", false);
        // eine BEGIN-Zeile falten: "BEG" + CRLF + Leerzeichen + "IN:X-A"
        ics = ics.replacen("BEGIN:X-A", "BEG\r\n IN:X-A", 1);
        // Gegenprobe: Tiefe 8 mit gefaltetem BEGIN waere ohne unfold nur 7
        let shallow = nested(7, "\r\n", false).replacen("BEGIN:X-A", "BEG\r\n IN:X-A", 1);
        assert!(check_ics_limits(&shallow, BIG).is_ok());
        assert!(check_ics_limits(&ics, BIG).is_err());
    }

    #[test]
    fn ics_guard_end_underflow_saturates() {
        let ics = "END:X-A\r\nEND:X-A\r\nEND:X-A\r\nBEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n";
        assert!(check_ics_limits(ics, BIG).is_ok());
        // Unterlauf darf spaetere BEGINs nicht "freibuchen": 9 BEGIN nach dem
        // Unterlauf bleiben Tiefe 9.
        let mut deep = String::from("END:X-A\r\nEND:X-A\r\n");
        for _ in 0..9 {
            deep.push_str("BEGIN:X-A\r\n");
        }
        assert!(check_ics_limits(&deep, BIG).is_err());
    }

    #[test]
    fn ics_guard_mismatched_end_no_crash() {
        let mut ics = String::from("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n");
        for _ in 0..9 {
            ics.push_str("BEGIN:X-A\r\nEND:X-B\r\n");
        }
        ics.push_str("END:VCALENDAR\r\n");
        assert!(check_ics_limits(&ics, BIG).is_ok());
        assert!(parse_calendar_checked(&ics, BIG).is_err());
    }

    #[test]
    fn ics_guard_size_over_limit() {
        let ics = nested(1, "\r\n", false);
        assert!(check_ics_limits(&ics, ics.len() - 1).is_err());
        assert!(check_ics_limits(&ics, ics.len()).is_ok());
    }

    #[test]
    fn ics_guard_guarded_parse_runs() {
        let valid = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:U1\r\nDTSTART:20270301T100000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let cal = tauri::async_runtime::block_on(parse_calendar_guarded(valid.to_string(), BIG))
            .expect("gueltiges ICS");
        assert_eq!(cal.components.len(), 1);

        let deep = nested(8, "\r\n", false);
        let res = tauri::async_runtime::block_on(parse_calendar_guarded(deep, BIG));
        assert!(res.is_err());
    }

    /// WR-04: `parse_calendar_guarded` prueft nur noch im Blocking-Task, der
    /// Fehler nach aussen bleibt dabei identisch zu `parse_calendar_checked`
    /// (Groesse, Tiefe, Parse-Fehler).
    #[test]
    fn ics_guard_guarded_errors_identical_to_checked() {
        let deep = nested(8, "\r\n", false);
        let small = nested(1, "\r\n", false);
        let mut mismatched = String::from("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n");
        mismatched.push_str("BEGIN:X-A\r\nEND:X-B\r\nEND:VCALENDAR\r\n");
        let cases: Vec<(String, usize)> = vec![
            (deep, BIG),
            (small.clone(), small.len() - 1),
            (mismatched, BIG),
        ];
        for (ics, max) in cases {
            let sync_err = parse_calendar_checked(&ics, max).expect_err("sync muss fehlschlagen");
            let guarded_err = tauri::async_runtime::block_on(parse_calendar_guarded(ics, max))
                .expect_err("guarded muss fehlschlagen");
            assert_eq!(sync_err, guarded_err);
        }
    }
}

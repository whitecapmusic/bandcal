//! RRULE/RDATE/EXDATE/RECURRENCE-ID-Expansion (FEED-02), DST-sicher ueber die
//! gemeinsame TZID-Aufloesung aus `dateutil.rs` (CAL-07-Lock, Plan 03-02).
//!
//! ACHTUNG beim DTSTART-ANKER (HI-01): dafuer ist `resolve_tzid_in_source_zone`
//! bzw. [`cal_dt_in_source_zone`] zustaendig, NICHT die Berlin-Variante. RFC 5545
//! §3.8.5.3 berechnet das Recurrence-Set in der DTSTART-Zone; wer den Anker
//! vorher nach Berlin dreht, expandiert gegen die falsche Wanduhr (UTC-verankerte
//! Serien driften dann jeden Winter um eine Stunde). Ueberall SONST ist die
//! Berlin-Variante richtig, weil dort nur der Zeitpunkt zaehlt.
//!
//! Netzwerk- und DB-frei -- reine Datentransformation, konsumiert
//! von `commands::blockers::sync_member_feed_inner` (Plan 03-05 Task 2).
//!
//! Oeffentliche Signaturen (alle `pub(crate)`) nehmen/liefern
//! `chrono_tz::DateTime<Tz>` -- der `rrule::Tz`-Wrapper (eigener Enum-Typ der
//! `rrule`-Crate, NICHT `chrono_tz::Tz`) bleibt modul-intern (Gegencheck B4).
//! `rrule` rechnet in der Quellzeitzone (Wallclock bleibt ueber DST-Wechsel
//! konstant, der UTC-Offset verschiebt sich automatisch) -- NIE naive
//! Stunden-Arithmetik auf Pseudo-UTC-Strings (RESEARCH.md Anti-Pattern,
//! siehe der bestehende manuelle `expand_blocker_instances`-Pfad in
//! `blockers.rs`, der fuer FEED-02 explizit NICHT kopiert werden darf).

use chrono::DateTime;
use chrono_tz::Tz as ChronoTz;
use rrule::{Frequency, RRule, RRuleSet, Tz as RRuleTz, Unvalidated};
use std::str::FromStr;

use crate::dateutil::{format_berlin_pseudo_utc, resolve_tzid_in_source_zone};

/// D-02: Instanz-Sicherung knapp ueber 366 -- `expand_budgeted` meldet
/// `CapReached`, sobald das Cap greift (BLOCK-08-Meldelogik, dieselbe wie der
/// manuelle Serien-Pfad in `create_blocker`). Die unbegrenzte Schwester-Methode
/// der Crate (ohne Cap-Parameter) darf hier NIE verwendet werden (T-03-13).
const INSTANCE_CAP: u16 = 367;

/// D-10 (SEC-03): Obergrenze fuer die Anzahl der Werte je RDATE-/EXDATE-
/// Property einer Serie (ueber alle Property-Zeilen). Echte Feeds fuehren
/// Dutzende bis wenige Hundert Ausnahmen; ein 25-MB-Feed koennte dagegen
/// Millionen Werte tragen und Parser, Sortierung und Mengenoperationen
/// belasten. Darueber wird die Serie uebersprungen (UID geschuetzt).
pub(crate) const MAX_RDATE_EXDATE_VALUES: usize = 10_000;

/// Kanonische Abbildung eines ICS-DateTime-Werts (DTSTART/DTEND/RECURRENCE-ID/
/// EXDATE/RDATE) auf die gemeinsame TZID-Aufloesung aus `dateutil`
/// (CAL-07-Lock: "DIESELBE Funktion", keine zweite TZID-Implementierung).
/// B4: Utc- und Floating-Arm sind explizit behandelt, nicht nur der
/// TZID-Arm.
pub(crate) fn cal_dt_to_berlin(cal_dt: &icalendar::CalendarDateTime) -> DateTime<ChronoTz> {
    cal_dt_in_source_zone(cal_dt).with_timezone(&chrono_tz::Europe::Berlin)
}

/// Wie [`cal_dt_to_berlin`], behaelt aber die QUELLZONE des Werts (HI-01).
/// Derselbe absolute Zeitpunkt, nur mit der Zone, in der der Feed ihn notiert
/// hat.
///
/// Ausschliesslich fuer den DTSTART-ANKER von [`build_rruleset`] gedacht: nur
/// dort entscheidet die Zone ueber die ERZEUGTE MENGE (RFC 5545 §3.8.5.3 --
/// das Recurrence-Set wird in der DTSTART-Zone berechnet). Fuer alles andere
/// bleibt [`cal_dt_to_berlin`] richtig, weil dort nur der Zeitpunkt zaehlt.
/// Die Ergebnis-Okkurrenzen dreht [`expand`] ohnehin wieder nach Berlin.
pub(crate) fn cal_dt_in_source_zone(cal_dt: &icalendar::CalendarDateTime) -> DateTime<ChronoTz> {
    use icalendar::CalendarDateTime;
    match cal_dt {
        // TZID-Arm: naive Wallclock in der Quellzone aufloesen -- und in ihr bleiben.
        CalendarDateTime::WithTimezone { date_time, tzid } => {
            resolve_tzid_in_source_zone(tzid, *date_time)
        }
        // Utc-Arm (B4): "...Z"-Werte bleiben in UTC. Das ist der praktisch
        // wichtigste Fall von HI-01 -- eine UTC-verankerte Serie muss gegen die
        // UTC-Wanduhr expandieren, sonst driftet sie am DST-Wechsel.
        CalendarDateTime::Utc(dt) => resolve_tzid_in_source_zone("UTC", dt.naive_utc()),
        // Floating-Arm (B4): projektweit Berlin-Wallclock (bestehende
        // Konvention der Floating-Behandlung in date_perhaps_time_to_utc).
        CalendarDateTime::Floating(naive) => resolve_tzid_in_source_zone("Europe/Berlin", *naive),
    }
}

/// Grund, warum eine Serie nicht expandiert wird (D-06/D-08). Beide Varianten
/// behandelt der Aufrufer gleich: Serie ueberspringen, Warnung zeigen, UID
/// schuetzen. `Display` ist deutsch, zitiert aber den Rohwert aus dem Feed und
/// darf deshalb nicht ins Log (SEC-08).
#[derive(Debug)]
pub(crate) enum SeriesError {
    /// RRULE unparsebar oder von der Crate abgelehnt.
    Rrule(rrule::RRuleError),
    /// Frequenz, die wir aus Aufwandsgruenden nie expandieren (SECONDLY/MINUTELY).
    UnsupportedFrequency(Frequency),
}

impl std::fmt::Display for SeriesError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SeriesError::Rrule(e) => write!(f, "Wiederholungsregel ungültig: {e}"),
            SeriesError::UnsupportedFrequency(freq) => {
                write!(f, "Wiederholungsfrequenz {freq} wird nicht unterstützt")
            }
        }
    }
}

impl From<rrule::RRuleError> for SeriesError {
    fn from(e: rrule::RRuleError) -> Self {
        SeriesError::Rrule(e)
    }
}

/// AVL-01: schreibt einen `UNTIL` ohne `Z` auf Stringebene in die UTC-Form um.
///
/// Warum Stringebene: `rrule` 0.14 parst einen schwebenden `UNTIL` beim
/// `from_str` in `Tz::LOCAL` (Maschinenzone) und `validate` lehnt ihn danach
/// gegen ein chrono-tz-DTSTART ab; das Feld `until` ist danach nur noch
/// `pub(crate)`, also nicht mehr korrigierbar. Google/Apple liefern genau dieses
/// Muster (ganztaegige Serie, `UNTIL=20270131`).
///
/// - Schluessel `UNTIL` wird ohne Beachtung der Gross-/Kleinschreibung gefunden;
///   alle anderen Teile bleiben in Inhalt und Reihenfolge byte-identisch.
/// - Wert mit `Z` bleibt unveraendert; nicht lesbare Werte ebenfalls (fail-closed:
///   die Crate lehnt ab, der Aufrufer ueberspringt die Serie und schuetzt die UID).
/// - DATE (`YYYYMMDD`) gilt inklusiv: 23:59:59 am selben Tag in der DTSTART-Zone.
/// - Schwebender DATE-TIME (`YYYYMMDDTHHMMSS`) wird in der DTSTART-Zone gelesen;
///   mehrdeutige Ortszeit -> spaetere, Luecke (DST) -> Wert als UTC (hoechstens
///   eine Stunde Versatz am Serienende, nie eine verworfene Serie).
/// - Ausgabe `%Y%m%dT%H%M%SZ` (UTC).
///
/// Schluessel bleiben stabil: `feed_uid` haengt nur am Instanzstart
/// ([`occurrence_key`]), nie am UNTIL.
pub(crate) fn normalize_until(rrule_value: &str, zone: ChronoTz) -> String {
    rrule_value
        .split(';')
        .map(|part| match part.split_once('=') {
            Some((key, value)) if key.trim().eq_ignore_ascii_case("UNTIL") => {
                match until_value_to_utc(value, zone) {
                    Some(utc) => format!("{key}={utc}"),
                    None => part.to_string(),
                }
            }
            _ => part.to_string(),
        })
        .collect::<Vec<_>>()
        .join(";")
}

/// Wert eines schwebenden `UNTIL` -> UTC-String; `None` = unveraendert lassen.
fn until_value_to_utc(value: &str, zone: ChronoTz) -> Option<String> {
    use chrono::{NaiveDate, NaiveDateTime, TimeZone, Utc};

    let value = value.trim();
    let naive: NaiveDateTime = if value.len() == 8 && value.bytes().all(|b| b.is_ascii_digit()) {
        NaiveDate::parse_from_str(value, "%Y%m%d")
            .ok()?
            .and_hms_opt(23, 59, 59)?
    } else if value.len() == 15 && !value.ends_with(['Z', 'z']) {
        NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S").ok()?
    } else {
        return None;
    };
    let utc = match zone.from_local_datetime(&naive) {
        chrono::LocalResult::Single(dt) => dt.with_timezone(&Utc),
        chrono::LocalResult::Ambiguous(_, later) => later.with_timezone(&Utc),
        chrono::LocalResult::None => Utc.from_utc_datetime(&naive),
    };
    Some(utc.format("%Y%m%dT%H%M%SZ").to_string())
}

/// Baut ein `RRuleSet` aus den rohen ICS-Werten eines Master-VEVENTs.
///
/// `dtstart` MUSS in der QUELLZONE kommen ([`cal_dt_in_source_zone`], HI-01) --
/// seine Zone bestimmt, gegen welche Wanduhr `rrule` expandiert. `exdates` und
/// `rdates` duerfen in beliebiger Zone kommen: die Crate reduziert sie auf
/// Unix-Timestamps (`rruleset_iter.rs`), der Abgleich ist also absolut.
///
/// Schnittstelle nach aussen: `chrono_tz`-DateTimes; der `rrule::Tz`-Wrapper
/// bleibt modul-intern (B4). Parse-/Validierungsfehler sind ein typisiertes `Err`
/// (kein Panic -- das IST der D-06-Mechanismus: der Aufrufer ueberspringt die
/// Serie und meldet eine Warnung).
pub(crate) fn build_rruleset(
    dtstart: DateTime<ChronoTz>,
    rrule_value: &str,
    exdates: &[DateTime<ChronoTz>],
    rdates: &[DateTime<ChronoTz>],
) -> Result<RRuleSet, SeriesError> {
    // Hinein: impl From<chrono_tz::Tz> for rrule::Tz (core/timezone_impl.rs).
    let rr_tz: RRuleTz = dtstart.timezone().into();
    let dtstart_rr: DateTime<RRuleTz> = dtstart.with_timezone(&rr_tz);

    // AVL-01: UNTIL ohne Z vor dem Parsen in die UTC-Form bringen.
    let rrule_value = normalize_until(rrule_value, dtstart.timezone());
    let rrule: RRule<Unvalidated> = RRule::from_str(&rrule_value)?;
    // D-08 (SEC-03): Sekunden-/Minutentakt ab altem DTSTART ist der klassische
    // Expansions-Bomber (172.800 Schritte pro Tag Abstand zum Fenster). Die
    // Frequenz wird vor `validate` und vor jedem Set-Bau abgelehnt; der Aufrufer
    // behandelt das wie eine nicht unterstuetzte Regel (Skip + UID-Schutz).
    if matches!(rrule.get_freq(), Frequency::Secondly | Frequency::Minutely) {
        return Err(SeriesError::UnsupportedFrequency(rrule.get_freq()));
    }
    let validated = rrule.validate(dtstart_rr)?;

    let mut set = RRuleSet::new(dtstart_rr).rrule(validated);
    for ex in exdates {
        let ex_tz: RRuleTz = ex.timezone().into();
        set = set.exdate(ex.with_timezone(&ex_tz));
    }
    for rd in rdates {
        let rd_tz: RRuleTz = rd.timezone().into();
        set = set.rdate(rd.with_timezone(&rd_tz));
    }
    Ok(set)
}

/// D-02: setzt das Fenster (−7 Tage … +12 Monate, vom Aufrufer als Parameter
/// uebergeben -- Testbarkeit mit fixen Datumswerten statt `Utc::now()`) ueber
/// die RRuleSet-Window-API (`after`/`before`) durch und kappt bei 366/367
/// Instanzen. `limited` stammt direkt aus `RRuleResult` (kein manueller
/// Zaehler). Die zurueckgegebenen Okkurrenzen sind bereits nach
/// `Europe::Berlin` zurueckkonvertiert (B4) -- die anschliessende
/// Pseudo-UTC-Formatierung ist Sache des Aufrufers (`format_berlin_pseudo_utc`
/// -- NIE der UTC-Formatter aus `dateutil.rs`, siehe Plan-Kopf-FALLE B1).
///
/// Nur noch Test-Huelle um [`expand_budgeted`] mit dem Produktionsbudget
/// (`limited` = Ergebnis ist nicht `Complete`); die Produktion ruft
/// `expand_budgeted` direkt.
#[cfg(test)]
pub(crate) fn expand(
    set: RRuleSet,
    window_start: DateTime<ChronoTz>,
    window_end: DateTime<ChronoTz>,
) -> (Vec<DateTime<ChronoTz>>, bool) {
    let budget = ExpansionBudget {
        max_iterations: MAX_SERIES_ITERATIONS,
        deadline: std::time::Instant::now() + SERIES_TIME_BUDGET,
    };
    let (dates, outcome) = expand_budgeted(set, window_start, window_end, &budget);
    (dates, outcome != Expansion::Complete)
}

/// Budget einer einzelnen Serien-Expansion (D-08, zweite Schicht nach dem
/// Frequenz-Gate). Wird pro Serie neu gebildet (`deadline` = jetzt + Zeitbudget).
pub(crate) struct ExpansionBudget {
    /// Obergrenze fuer die von der Crate gelieferten Treffer (auch die vor dem
    /// Fenster, die nur uebersprungen werden).
    pub(crate) max_iterations: u32,
    /// Absolute Frist; abgelaufen heisst `now() >= deadline`.
    pub(crate) deadline: std::time::Instant,
}

/// Ausgang einer budgetierten Expansion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Expansion {
    /// Die Serie wurde bis zum Fensterende (oder ihrem natuerlichen Ende) gelesen.
    Complete,
    /// Der 367er-Instanz-Cap ([`INSTANCE_CAP`]) hat gegriffen.
    CapReached,
    /// Iterations- oder Zeitbudget erschoepft; das Ergebnis ist unvollstaendig.
    BudgetExceeded,
}

/// D-10: Obergrenze fuer die gelieferten Treffer einer Serie. Gemessener Bedarf
/// einer legitimen Stundenserie seit 2010-01-01 bis zum 367er-Cap: ~148k
/// Iterationen (Fenster ab Planungsstand 2026-11-22); der Bedarf waechst um rund
/// 8,8k pro Jahr, 250k reichen damit bis etwa 2037. Kosten gemessen:
/// ~271-586 ns/Iteration (release), ~3,4 µs (debug) -> ~70 ms bzw. ~0,8 s.
/// `rrule_budget_legit_hourly_since_2010_completes` bricht, wenn der Wert unter
/// den realen Bedarf faellt.
pub(crate) const MAX_SERIES_ITERATIONS: u32 = 250_000;

/// D-10: Zeitbudget pro Serie. Die Frist wird vor dem ersten und nach JEDEM
/// gelieferten Treffer geprueft (`Instant::now()` kostet einige 10 ns, gegen
/// einen Crate-Schritt vernachlaessigbar). Eine feste Pruefzahl waere zu grob:
/// die Crate faehrt pro `next()` bis zu 100k nicht mitgezaehlte Leerschritte
/// (`rrule_iter.rs`) und akzeptiert DTSTART bis Jahr -10000, eine seltene Regel
/// (stuendlich, nur 29. Februar, ab Jahr 1) braucht Millionen Schritte pro
/// Treffer. Der verbleibende Ueberhang ist damit genau ein `next()`-Aufruf.
pub(crate) const SERIES_TIME_BUDGET: std::time::Duration = std::time::Duration::from_secs(2);

/// D-08/D-09: ersetzt den unbegrenzten `.all(367)`-Aufruf durch eine eigene
/// Iterator-Schleife mit Iterationszaehler und Frist. `scan_start` ist die
/// untere Grenze der BEHALTENEN Instanzen (Plan 06-08 uebergibt dort das
/// Fensterende abzueglich der Serienspanne, D-14); Treffer davor zaehlen gegen
/// das Budget, werden aber verworfen. Behalten wird wie bisher inklusiv
/// `scan_start <= Treffer <= window_end`; der erste Treffer hinter `window_end`
/// beendet die Schleife (`Complete`). Die Treffer sind nach Berlin gedreht.
///
/// Restrisiko (RESEARCH Pitfall 6): `WasLimited` ist crate-privat, ein `None`
/// der Crate (eigene Leerlauf-Grenze) ist von "erschoepft" nicht unterscheidbar
/// und gilt als `Complete`. Nach dem D-08-Gate betrifft das nur noch Regeln mit
/// BY-Filtern; eine Heuristik wuerde legitime Serien ohne Treffer faelschlich
/// ueberspringen.
pub(crate) fn expand_budgeted(
    set: RRuleSet,
    scan_start: DateTime<ChronoTz>,
    window_end: DateTime<ChronoTz>,
    budget: &ExpansionBudget,
) -> (Vec<DateTime<ChronoTz>>, Expansion) {
    expand_budgeted_with_clock(
        set,
        scan_start,
        window_end,
        budget,
        &mut std::time::Instant::now,
    )
}

/// Schleife von [`expand_budgeted`] mit injizierbarer Uhr (Tests treiben die Zeit
/// deterministisch, ohne zu schlafen oder zu messen).
pub(crate) fn expand_budgeted_with_clock(
    set: RRuleSet,
    scan_start: DateTime<ChronoTz>,
    window_end: DateTime<ChronoTz>,
    budget: &ExpansionBudget,
    now: &mut dyn FnMut() -> std::time::Instant,
) -> (Vec<DateTime<ChronoTz>>, Expansion) {
    let start_tz: RRuleTz = scan_start.timezone().into();
    let start_rr = scan_start.with_timezone(&start_tz);
    let end_tz: RRuleTz = window_end.timezone().into();
    let end_rr = window_end.with_timezone(&end_tz);

    let mut kept: Vec<DateTime<ChronoTz>> = Vec::new();
    if now() >= budget.deadline {
        return (kept, Expansion::BudgetExceeded);
    }

    // Die Crate-eigenen Validierungsgrenzen bleiben an (wie bei `all`).
    let set = set.limit();
    let mut iterations: u32 = 0;
    for value in &set {
        if value > end_rr {
            return (kept, Expansion::Complete);
        }
        iterations = iterations.saturating_add(1);
        if iterations > budget.max_iterations {
            return (kept, Expansion::BudgetExceeded);
        }
        if value >= start_rr {
            kept.push(value.with_timezone(&chrono_tz::Europe::Berlin));
            if kept.len() >= usize::from(INSTANCE_CAP) {
                return (kept, Expansion::CapReached);
            }
        }
        if now() >= budget.deadline {
            return (kept, Expansion::BudgetExceeded);
        }
    }
    (kept, Expansion::Complete)
}

/// B13: Master OHNE RRULE aber MIT RDATE (gueltig per RFC 5545, real in
/// Outlook-Exporten). Okkurrenzmenge = {DTSTART} ∪ RDATEs − EXDATEs, DIREKT
/// berechnet ohne `rrule`-Crate (kein RRuleSet noetig -- vermeidet die
/// API-Unsicherheit, ob ein Set ohne RRULE ueberhaupt das DTSTART emittiert).
/// Fenster + 366-Cap identisch zur RRULE-Serie angewandt.
pub(crate) fn expand_rdate_only(
    dtstart: DateTime<ChronoTz>,
    rdates: &[DateTime<ChronoTz>],
    exdates: &[DateTime<ChronoTz>],
    window_start: DateTime<ChronoTz>,
    window_end: DateTime<ChronoTz>,
) -> (Vec<DateTime<ChronoTz>>, bool) {
    let mut all: Vec<DateTime<ChronoTz>> = Vec::with_capacity(1 + rdates.len());
    all.push(dtstart);
    all.extend_from_slice(rdates);
    all.sort();
    all.dedup();
    // D-10: O(n) statt O(n·m) -- Instant-Gleichheit wie `DateTime ==`
    // (gleicher Zeitpunkt, unabhaengig von der Zone), als Menge der Sekunden-
    // und Nanosekundenanteile. Eine reine Sekunden-Menge wuerde Sub-Sekunden-
    // Werte vermischen, die ICS nicht kennt; beides zusammen ist exakt.
    let excluded: std::collections::HashSet<(i64, u32)> = exdates
        .iter()
        .map(|d| (d.timestamp(), d.timestamp_subsec_nanos()))
        .collect();
    all.retain(|d| !excluded.contains(&(d.timestamp(), d.timestamp_subsec_nanos())));
    all.retain(|d| *d >= window_start && *d <= window_end);

    let limited = all.len() > usize::from(INSTANCE_CAP);
    all.truncate(usize::from(INSTANCE_CAP));
    (all, limited)
}

/// Liest alle Werte einer MULTI-Property (`EXDATE`/`RDATE`) als
/// Berlin-lokalisierte DateTimes -- Zugriff ueber `multi_properties()`
/// (B5: `property_value("EXDATE"/"RDATE")` liefert IMMER `None`, diese
/// Properties sind in `icalendar` MULTIS). Jede Property-Zeile kann eine
/// eigene TZID tragen (`.params().get("TZID").map(|p| p.value())`, B3); fehlt
/// sie, greift `default_tzid` (ueblicherweise die DTSTART-TZID). Werte mit
/// `Z`-Suffix sind UTC-Form und werden IMMER als solche behandelt, unabhaengig
/// von einer evtl. gesetzten TZID (defensiv gegen malformte Feeds). Liefert
/// einen leeren `Vec`, wenn die Property fehlt (EXDATE/RDATE sind optional,
/// KEIN Fehlerfall) -- panicfrei bei unparsebaren Einzelwerten (die werden
/// uebersprungen, nicht die ganze Property verworfen).
///
/// D-10 (SEC-03): liefert `None`, sobald mehr als `max_values` nicht-leere
/// Rohwerte (ueber alle Property-Zeilen) gesehen wurden -- das Parsen bricht
/// dann sofort ab. Der Aufrufer ueberspringt die Serie und schuetzt ihre UID.
pub(crate) fn extract_multi_datetimes_capped(
    event: &icalendar::Event,
    key: &str,
    default_tzid: Option<&str>,
    master_is_all_day: bool,
    max_values: usize,
) -> Option<Vec<DateTime<ChronoTz>>> {
    use chrono::{NaiveTime, TimeZone};
    use icalendar::Component;

    let Some(properties) = event.multi_properties().get(key) else {
        return Some(Vec::new());
    };

    let mut out = Vec::new();
    let mut seen_values: usize = 0;
    for prop in properties {
        let own_tzid = prop.params().get("TZID").map(icalendar::Parameter::value);
        for raw in prop.value().split(',') {
            let raw = raw.trim();
            if raw.is_empty() {
                continue;
            }
            seen_values += 1;
            if seen_values > max_values {
                log::warn!(
                    "{} mit mehr als {} Werten -- Serie uebersprungen",
                    key,
                    max_values
                );
                return None;
            }
            // Fürs Log nur die Länge: Der Wert selbst stammt aus dem Feed.
            let chars = raw.chars().count();
            let cal_dt = if let Some(naive_str) = raw.strip_suffix('Z') {
                match chrono::NaiveDateTime::parse_from_str(naive_str, "%Y%m%dT%H%M%S") {
                    Ok(naive) => {
                        icalendar::CalendarDateTime::Utc(chrono::Utc.from_utc_datetime(&naive))
                    }
                    Err(_) => {
                        log::warn!(
                            "{key} mit unparsebarem UTC-Wert uebersprungen ({chars} Zeichen)"
                        );
                        continue;
                    }
                }
            } else if !raw.contains('T') && master_is_all_day {
                // HI-03: die DATUMS-Form `EXDATE;VALUE=DATE:20260609`. Das ist die
                // Standardausgabe von Google Calendar und Outlook fuer GANZTAEGIGE
                // Serien und fiel vorher durch alle drei DateTime-Zweige auf
                // `continue` -- still, ohne Warnung. Folge: eine geloeschte Instanz
                // tauchte trotzdem als Blocker auf (EXDATE), und bei RDATE fehlte
                // umgekehrt eine Zusatz-Okkurrenz, das Mitglied erschien also
                // faelschlich FREI. Verletzte D-05 ("EXDATE/gestrichene Instanzen
                // werden entfernt"), nicht D-06 (das regelt nur unparsebare RRULEs).
                //
                // Ein DATE ist per RFC 5545 zonenlos, eine etwaige TZID wird darum
                // bewusst ignoriert. Mitternacht als `Floating` -- exakt wie
                // `blockers.rs::to_calendar_dt_lossy` es fuer den DTSTART einer
                // ganztaegigen Serie tut. Nur so treffen die Schluessel: die
                // Master-Okkurrenz entsteht aus demselben Floating-Mitternacht-Wert.
                match chrono::NaiveDate::parse_from_str(raw, "%Y%m%d") {
                    Ok(date) => {
                        icalendar::CalendarDateTime::Floating(date.and_time(NaiveTime::MIN))
                    }
                    Err(_) => {
                        log::warn!(
                            "{key} mit unparsebarem Datumswert uebersprungen ({chars} Zeichen)"
                        );
                        continue;
                    }
                }
            } else if !raw.contains('T') {
                // Datumsform auf einer GETIMTEN Serie -- ein Typ-Mismatch, den
                // malformte Feeds real produzieren. Bewusst NICHT verarbeitet
                // (Gegencheck P1): die Master-Okkurrenzen liegen zu einer
                // Uhrzeit, ein Mitternachtswert traefe entweder gar nichts
                // (harmlos) oder -- wenn eine Okkurrenz zufaellig auf Berliner
                // Mitternacht faellt, z.B. New York 18:00 EDT oder UTC 23:00 im
                // Winter -- die FALSCHE Instanz. Letzteres loescht eine echte
                // Belegung und laesst das Mitglied faelschlich FREI aussehen,
                // also die unsichere Richtung des Phasen-Leitmotivs.
                //
                // Vor dem Datums-Zweig passierte hier gar nichts; die Warnung
                // ist der eigentliche Fortschritt: der Mismatch ist jetzt
                // sichtbar, statt still zu verpuffen.
                log::warn!(
                    "{key} in Datumsform ({chars} Zeichen) bei einer Serie MIT Uhrzeit -- uebersprungen. \
                     Der Feed mischt DATE- und DATE-TIME-Werte; eine Zuordnung waere geraten."
                );
                continue;
            } else if let Some(tz) = own_tzid.or(default_tzid) {
                match chrono::NaiveDateTime::parse_from_str(raw, "%Y%m%dT%H%M%S") {
                    Ok(naive) => icalendar::CalendarDateTime::WithTimezone {
                        date_time: naive,
                        tzid: tz.to_string(),
                    },
                    Err(_) => {
                        log::warn!(
                            "{key} mit unparsebarem Zeitwert uebersprungen ({chars} Zeichen)"
                        );
                        continue;
                    }
                }
            } else {
                match chrono::NaiveDateTime::parse_from_str(raw, "%Y%m%dT%H%M%S") {
                    Ok(naive) => icalendar::CalendarDateTime::Floating(naive),
                    Err(_) => {
                        log::warn!(
                            "{key} mit unparsebarem Zeitwert uebersprungen ({chars} Zeichen)"
                        );
                        continue;
                    }
                }
            };
            out.push(cal_dt_to_berlin(&cal_dt));
        }
    }
    Some(out)
}

/// Unbegrenzte Variante von [`extract_multi_datetimes_capped`] fuer die
/// Recurrence-Tests; der Produktivpfad (`blockers.rs`) nutzt immer die
/// begrenzte Variante.
#[cfg(test)]
pub(crate) fn extract_multi_datetimes(
    event: &icalendar::Event,
    key: &str,
    default_tzid: Option<&str>,
    master_is_all_day: bool,
) -> Vec<DateTime<ChronoTz>> {
    extract_multi_datetimes_capped(event, key, default_tzid, master_is_all_day, usize::MAX)
        .unwrap_or_default()
}

/// Okkurrenz-Schluessel (D-05): `<UID>#<RECURRENCE-DATE>`, wobei
/// RECURRENCE-DATE der kanonische Pseudo-UTC-Start der ORIGINAL-Okkurrenz ist.
pub(crate) fn occurrence_key(uid: &str, original_start_berlin_pseudo_utc: &str) -> String {
    format!("{}#{}", uid, original_start_berlin_pseudo_utc)
}

/// Eine fertig aufgeloeste Okkurrenz, bereit fuer die Persistenz-Abbildung des
/// Aufrufers (`FeedOccurrence` in `blockers.rs`). Bewusst generisch/minimal --
/// dieses Modul rechnet KEINE Endzeiten/DURATION-Fallbacks (das bleibt
/// `blockers.rs`s FEED-06-Logik, einheitlich fuer Master- UND
/// Override-Okkurrenzen), sondern nur die Schluessel-Zuordnung (D-05).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Occurrence {
    pub(crate) key: String,
    pub(crate) title: String,
    pub(crate) start: DateTime<ChronoTz>,
    pub(crate) end: DateTime<ChronoTz>,
}

/// Baut eine Master-Okkurrenz: Schluessel aus `uid` + Pseudo-UTC-Start (B1),
/// Ende = Start + `duration` (Master-Dauer aus DTEND−DTSTART bzw.
/// FEED-06-DURATION, vom Aufrufer einmal pro Serie berechnet und auf JEDE
/// Okkurrenz angewendet).
///
/// SEC-04: die Addition ist `checked_add_signed`. Laeuft `start + duration`
/// ueber, wird auf `start + 1 h` zurueckgefallen (D-03). Der Feed-Pfad erreicht
/// diesen Zweig nicht -- die Serienspanne ist dort durch die Jahr-9999-Pruefung
/// auf Serienebene (`blockers.rs`) begrenzt und Instanzstarts liegen nie ueber
/// `window_end`, `start + Spanne` bleibt also weit unter chronos Limit. Die
/// Pruefung ist rein defensiv.
///
/// Nur noch Test-Huelle um [`master_occurrence_span`] mit [`SeriesSpan::Exact`];
/// der Produktivpfad (`blockers.rs`) ruft `master_occurrence_span` direkt.
#[cfg(test)]
pub(crate) fn master_occurrence(
    uid: &str,
    start: DateTime<ChronoTz>,
    duration: chrono::Duration,
    title: String,
) -> Occurrence {
    master_occurrence_span(uid, start, SeriesSpan::Exact(duration), title)
}

/// Spanne einer Serien-Okkurrenz (AVL-07). Timed Serien behalten die exakte
/// Dauer (RFC 5545 §3.3.6, RESEARCH A1). Ganztaegige Serien zaehlen
/// KALENDERTAGE: Eine feste Stundenspanne liefe an DST-Tagen (23/25 h) in den
/// Folgetag bzw. endete eine Stunde zu frueh -- das Ende wird je Instanz als
/// Datum (Start + n - 1 Tage) um 23:59:59 Berliner Wanduhr berechnet.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum SeriesSpan {
    Exact(chrono::Duration),
    AllDayDays(u32),
}

/// Wie `master_occurrence`, aber mit [`SeriesSpan`]: `Exact` addiert die Dauer
/// (`checked_add_signed`), `AllDayDays(n)` endet am Datum von `start` + (n - 1)
/// Tage um 23:59:59 (Berliner Wanduhr). Ueberlauf -> Fallback `Exact(1 h)`
/// (D-03, rein defensiv: der Feed-Pfad begrenzt die Spanne vorher).
pub(crate) fn master_occurrence_span(
    uid: &str,
    start: DateTime<ChronoTz>,
    span: SeriesSpan,
    title: String,
) -> Occurrence {
    let computed = match span {
        SeriesSpan::Exact(duration) => start.checked_add_signed(duration),
        SeriesSpan::AllDayDays(days) => {
            let extra = u64::from(days.max(1) - 1);
            start
                .date_naive()
                .checked_add_days(chrono::Days::new(extra))
                .and_then(|date| date.and_hms_opt(23, 59, 59))
                .map(|naive| cal_dt_to_berlin(&icalendar::CalendarDateTime::Floating(naive)))
        }
    };
    let end = computed.unwrap_or_else(|| {
        log::warn!(
            "Dauer der Serie {} laeuft ueber -- Fallback auf Start + 1 h",
            uid
        );
        start
            .checked_add_signed(chrono::TimeDelta::hours(1))
            .unwrap_or(start)
    });
    Occurrence {
        key: occurrence_key(uid, &format_berlin_pseudo_utc(start)),
        title,
        start,
        end,
    }
}

/// Baut eine Override-Okkurrenz aus einem RECURRENCE-ID-VEVENT (D-05). Die
/// RECURRENCE-ID dient AUSSCHLIESSLICH zur Bildung des Lookup-Schluessels
/// (welche Original-Okkurrenz ersetzt wird) -- `own_start`/`own_end`/`title`
/// (die EIGENEN Werte des Override-VEVENTs, vom Aufrufer bereits durch die
/// normale Endzeit-Berechnungskette gejagt) sind die tatsaechlich angezeigten
/// Werte (RESEARCH.md Anti-Pattern: "RECURRENCE-ID-Wert als Anzeige-Zeit
/// verwenden" ist verboten).
pub(crate) fn override_occurrence(
    uid: &str,
    recurrence_id: &icalendar::CalendarDateTime,
    own_start: DateTime<ChronoTz>,
    own_end: DateTime<ChronoTz>,
    title: String,
) -> Occurrence {
    let recurrence_berlin = cal_dt_to_berlin(recurrence_id);
    Occurrence {
        key: occurrence_key(uid, &format_berlin_pseudo_utc(recurrence_berlin)),
        title,
        start: own_start,
        end: own_end,
    }
}

/// D-05: mischt `overrides` in `master_occurrences` per Schluessel. Ein
/// Override, dessen Schluessel eine bestehende Master-Okkurrenz trifft,
/// ERSETZT sie an ihrer Position (eigene DTSTART/DTEND/SUMMARY gewinnen, die
/// RECURRENCE-ID diente nur als Lookup). Ein Override ohne Treffer (EXDATE'te
/// Original-Okkurrenz oder ausserhalb des Fensters) wird als STANDALONE-Eintrag
/// angehaengt (D-05-Leitmotiv: Belegt-Zeiten muessen exakt stimmen).
pub(crate) fn merge_overrides(
    mut master_occurrences: Vec<Occurrence>,
    overrides: Vec<Occurrence>,
) -> Vec<Occurrence> {
    // D-10: O(n) statt O(n·m) -- Schluessel -> Index der Master-Liste einmal
    // aufbauen. Bei doppelten Master-Schluesseln gewinnt wie zuvor (`find`) der
    // ERSTE; Override-Schluessel, die schon als Standalone angehaengt wurden,
    // werden nicht erneut zugeordnet (alter Pfad fand sie ebenfalls, deshalb
    // wandern auch angehaengte Schluessel in die Map).
    let mut index_by_key: std::collections::HashMap<String, usize> =
        std::collections::HashMap::with_capacity(master_occurrences.len());
    for (i, occ) in master_occurrences.iter().enumerate() {
        index_by_key.entry(occ.key.clone()).or_insert(i);
    }
    for over in overrides {
        if let Some(&i) = index_by_key.get(&over.key) {
            master_occurrences[i] = over;
        } else {
            index_by_key.insert(over.key.clone(), master_occurrences.len());
            master_occurrences.push(over);
        }
    }
    master_occurrences
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use icalendar::{Calendar, CalendarComponent, Component};

    /// SEC-04: `master_occurrence` darf bei einer Dauer, die `start + duration`
    /// ueberlaufen laesst, nicht paniken (Ende bleibt > Start).
    #[test]
    fn duration_overflow_master_occurrence_no_panic() {
        let start = chrono_tz::Europe::Berlin
            .with_ymd_and_hms(2027, 1, 1, 10, 0, 0)
            .unwrap();
        let occ = master_occurrence("x@test", start, chrono::TimeDelta::MAX, "T".to_string());
        assert!(occ.end > occ.start);
    }

    // -----------------------------------------------------------------------
    // AVL-01 (06-07): normalize_until
    // -----------------------------------------------------------------------

    /// DATE-UNTIL gilt inklusiv: 23:59:59 Berlin = 22:59:59Z (Winter); andere
    /// Teile und ihre Reihenfolge bleiben byte-identisch.
    #[test]
    fn normalize_until_rewrites_date_inclusive() {
        let berlin = chrono_tz::Europe::Berlin;
        assert_eq!(
            normalize_until("FREQ=DAILY;UNTIL=20270131", berlin),
            "FREQ=DAILY;UNTIL=20270131T225959Z"
        );
        // Sommerzeit: 23:59:59 CEST = 21:59:59Z; Schluessel klein, Reihenfolge bleibt.
        assert_eq!(
            normalize_until("until=20260715;FREQ=DAILY;INTERVAL=2", berlin),
            "until=20260715T215959Z;FREQ=DAILY;INTERVAL=2"
        );
        // Schwebender DATE-TIME in der DTSTART-Zone: 19:00 CET = 18:00Z.
        assert_eq!(
            normalize_until("FREQ=WEEKLY;UNTIL=20270105T190000", berlin),
            "FREQ=WEEKLY;UNTIL=20270105T180000Z"
        );
    }

    /// DST: mehrdeutige Ortszeit -> spaetere Lesart (CET), Luecke -> als UTC.
    #[test]
    fn normalize_until_dst_edges() {
        let berlin = chrono_tz::Europe::Berlin;
        // 25.10.2026 02:30 existiert zweimal; spaeter = CET = 01:30Z.
        assert_eq!(
            normalize_until("FREQ=DAILY;UNTIL=20261025T023000", berlin),
            "FREQ=DAILY;UNTIL=20261025T013000Z"
        );
        // 28.03.2027 02:30 existiert nicht (Luecke) -> Wert als UTC.
        assert_eq!(
            normalize_until("FREQ=DAILY;UNTIL=20270328T023000", berlin),
            "FREQ=DAILY;UNTIL=20270328T023000Z"
        );
    }

    /// Ein bereits UTC-markierter Wert (auch ohne Aenderung am Rest) bleibt
    /// byte-identisch.
    #[test]
    fn normalize_until_keeps_z_value() {
        let berlin = chrono_tz::Europe::Berlin;
        for input in [
            "FREQ=DAILY;UNTIL=20270131T225959Z",
            "FREQ=DAILY;until=20270131T225959z;COUNT=9",
            "FREQ=DAILY;COUNT=5",
        ] {
            assert_eq!(normalize_until(input, berlin), input);
        }
    }

    /// Nicht lesbarer UNTIL bleibt unveraendert (fail-closed, T-06-17): die
    /// Crate lehnt ab, der Aufrufer ueberspringt die Serie.
    #[test]
    fn normalize_until_keeps_unparseable_value() {
        let berlin = chrono_tz::Europe::Berlin;
        for input in [
            "FREQ=DAILY;UNTIL=2027-01-31",
            "FREQ=DAILY;UNTIL=20270231",
            "FREQ=DAILY;UNTIL=",
            "FREQ=DAILY;UNTIL=20270131T2500",
            "FREQ=DAILY;UNTIL=garbage",
        ] {
            assert_eq!(normalize_until(input, berlin), input, "{input}");
        }
        let start = berlin.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap();
        assert!(build_rruleset(start, "FREQ=DAILY;UNTIL=2027-01-31", &[], &[]).is_err());
    }

    // -----------------------------------------------------------------------
    // ICS-Fixtures (Wave 0, RESEARCH.md § "Konkrete DST-Testfixture-Werte" --
    // woertlich uebernommen, plus RDATE-only/EXDATE-Varianten fuer B13).
    // -----------------------------------------------------------------------

    /// FEED-02 DST-Herbst-Testfall: woechentliche Serie 6.10.-27.10.2026 (4
    /// Instanzen), TZID=Europe/Berlin, 20:00 Ortszeit. Erwartung: ALLE 4
    /// Instanzen lesen "20:00:00.000Z" (Wallclock bleibt konstant, auch nach
    /// dem DST-Wechsel am 25.10.).
    const ICS_WEEKLY_ACROSS_FALLBACK: &str = "\
BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
UID:weekly-dst-fallback@test\r\n\
DTSTART;TZID=Europe/Berlin:20261006T200000\r\n\
DTEND;TZID=Europe/Berlin:20261006T220000\r\n\
RRULE:FREQ=WEEKLY;COUNT=4\r\n\
SUMMARY:Bandprobe\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

    /// FEED-02 DST-Fruehjahr-Testfall: woechentliche Serie 16.3.-6.4.2026 (4
    /// Instanzen) -- die letzten beiden liegen NACH dem Wechsel am 29.03.
    const ICS_WEEKLY_ACROSS_SPRINGFORWARD: &str = "\
BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
UID:weekly-dst-springforward@test\r\n\
DTSTART;TZID=Europe/Berlin:20260316T200000\r\n\
DTEND;TZID=Europe/Berlin:20260316T220000\r\n\
RRULE:FREQ=WEEKLY;COUNT=4\r\n\
SUMMARY:Bandprobe\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

    /// FEED-02 EXDATE-Testfall: dieselbe woechentliche Serie, aber die zweite
    /// Instanz (9.6.) ist per EXDATE gestrichen.
    const ICS_WEEKLY_WITH_EXDATE: &str = "\
BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
UID:weekly-exdate@test\r\n\
DTSTART;TZID=Europe/Berlin:20260602T180000\r\n\
DTEND;TZID=Europe/Berlin:20260602T190000\r\n\
RRULE:FREQ=WEEKLY;COUNT=4\r\n\
EXDATE;TZID=Europe/Berlin:20260609T180000\r\n\
SUMMARY:Bandprobe\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

    /// FEED-02 RDATE-only-Testfall (B13, Gegencheck): DTSTART + zwei RDATEs,
    /// KEIN RRULE (gueltig per RFC 5545, kommt real in Outlook-Exporten vor).
    const ICS_RDATE_ONLY: &str = "\
BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
UID:rdate-only@test\r\n\
DTSTART;TZID=Europe/Berlin:20260602T180000\r\n\
DTEND;TZID=Europe/Berlin:20260602T190000\r\n\
RDATE;TZID=Europe/Berlin:20260609T180000,20260616T180000\r\n\
SUMMARY:Sonderprobe\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

    /// HI-03: ganztaegige Wochenserie mit `EXDATE;VALUE=DATE` -- die Standardform,
    /// die Google Calendar und Outlook fuer geloeschte Einzeltermine ganztaegiger
    /// Serien ausgeben. DTSTART traegt hier ebenfalls VALUE=DATE (kein TZID, per
    /// RFC 5545 zonenlos).
    const ICS_ALLDAY_EXDATE_VALUE_DATE: &str = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:allday-exdate@test\r\n",
        "DTSTART;VALUE=DATE:20260602\r\n",
        "DTEND;VALUE=DATE:20260603\r\n",
        "RRULE:FREQ=WEEKLY;COUNT=4\r\n",
        "EXDATE;VALUE=DATE:20260609\r\n",
        "SUMMARY:Ganztagsprobe\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n"
    );

    /// HI-03, der gefaehrlichere Zwilling: dieselbe Datumsform bei RDATE. Ein
    /// stiller Drop laesst hier eine Okkurrenz FEHLEN -- das Mitglied erscheint
    /// faelschlich FREI, die unsichere Richtung des Phasen-Leitmotivs.
    const ICS_ALLDAY_RDATE_VALUE_DATE: &str = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:allday-rdate@test\r\n",
        "DTSTART;VALUE=DATE:20260602\r\n",
        "DTEND;VALUE=DATE:20260603\r\n",
        "RRULE:FREQ=WEEKLY;COUNT=2\r\n",
        "RDATE;VALUE=DATE:20260701\r\n",
        "SUMMARY:Ganztags-Sonderprobe\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n"
    );

    /// HI-01: UTC-verankerte Wochenserie ueber den Oktober-DST-Wechsel.
    /// `DTSTART:...Z` ist die Form, die Google ausgibt und die dieses Projekt
    /// selbst als Regelfall fuehrt. Wird der Anker vor der Expansion nach
    /// Berlin gedreht, haelt rrule die BERLINER Wanduhr konstant und alle
    /// Instanzen nach dem letzten Oktober-Sonntag liegen eine Stunde zu spaet.
    const ICS_UTC_ANCHOR_ACROSS_DST: &str = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:utc-anchor@test\r\n",
        "DTSTART:20261013T160000Z\r\n",
        "DTEND:20261013T170000Z\r\n",
        "RRULE:FREQ=WEEKLY;BYDAY=TU;COUNT=4\r\n",
        "SUMMARY:UTC-Serie\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n"
    );
    /// HI-01: `BYDAY=MO` in einer Zone, deren Berlin-Umrechnung die
    /// Datumsgrenze ueberschreitet (NY-Abendtermin = Berliner Folgetag).
    /// Der Anker muss in New York bleiben, sonst erzeugt rrule Berliner
    /// Montage -- in New York waeren das Sonntage.
    const ICS_NEW_YORK_MONDAY: &str = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:ny-monday@test\r\n",
        "DTSTART;TZID=America/New_York:20260601T190000\r\n",
        "DTEND;TZID=America/New_York:20260601T200000\r\n",
        "RRULE:FREQ=WEEKLY;BYDAY=MO;COUNT=3\r\n",
        "SUMMARY:NY-Probe\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n"
    );

    /// Gegencheck P1: NY 18:00 EDT == Berlin 00:00 des Folgetags. Ein
    /// `EXDATE;VALUE=DATE` traefe hier eine echte Okkurrenz -- die falsche.
    const ICS_NY_MIDNIGHT_BERLIN_WITH_DATE_EXDATE: &str = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:ny-midnight@test\r\n",
        "DTSTART;TZID=America/New_York:20260601T180000\r\n",
        "DTEND;TZID=America/New_York:20260601T190000\r\n",
        "RRULE:FREQ=WEEKLY;BYDAY=MO;COUNT=3\r\n",
        "EXDATE;VALUE=DATE:20260609\r\n",
        "SUMMARY:NY-Mitternachtsfalle\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n"
    );

    /// FEED-02 RECURRENCE-ID-Override-Testfall (Google-Stil, UTC-Zeiten, A2 --
    /// Pflicht-Fixture). DTSTART/RECURRENCE-ID stehen in der "...Z"-UTC-Form --
    /// die Aufloesung laeuft ueber den Utc-Arm von `cal_dt_to_berlin` (B4).
    const ICS_RECURRENCE_OVERRIDE: &str = "\
BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
UID:weekly-tuesday@test\r\n\
DTSTART:20260602T160000Z\r\n\
DTEND:20260602T170000Z\r\n\
RRULE:FREQ=WEEKLY;BYDAY=TU;COUNT=5\r\n\
SUMMARY:Bandprobe\r\n\
END:VEVENT\r\n\
BEGIN:VEVENT\r\n\
UID:weekly-tuesday@test\r\n\
RECURRENCE-ID:20260609T160000Z\r\n\
DTSTART:20260610T170000Z\r\n\
DTEND:20260610T180000Z\r\n\
SUMMARY:Bandprobe (verschoben auf Mittwoch)\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

    // -----------------------------------------------------------------------
    // Test-Helfer
    // -----------------------------------------------------------------------

    fn all_events(calendar: &Calendar) -> Vec<&icalendar::Event> {
        calendar
            .components
            .iter()
            .filter_map(|c| match c {
                CalendarComponent::Event(e) => Some(e),
                _ => None,
            })
            .collect()
    }

    fn first_event(calendar: &Calendar) -> &icalendar::Event {
        all_events(calendar)
            .into_iter()
            .next()
            .expect("keine VEVENT-Komponente in Fixture gefunden")
    }

    fn to_calendar_dt(dpt: icalendar::DatePerhapsTime) -> icalendar::CalendarDateTime {
        match dpt {
            icalendar::DatePerhapsTime::DateTime(cal_dt) => cal_dt,
            icalendar::DatePerhapsTime::Date(_) => {
                panic!("erwartete DateTime, Fixture liefert Date")
            }
        }
    }

    /// Weites, fixes Testfenster (kein `Utc::now()` -- Testbarkeit mit festen
    /// Datumswerten, wie vom Plan gefordert).
    fn wide_window() -> (DateTime<ChronoTz>, DateTime<ChronoTz>) {
        let start = chrono_tz::Europe::Berlin
            .with_ymd_and_hms(2020, 1, 1, 0, 0, 0)
            .unwrap();
        let end = chrono_tz::Europe::Berlin
            .with_ymd_and_hms(2030, 1, 1, 0, 0, 0)
            .unwrap();
        (start, end)
    }

    fn expand_master(event: &icalendar::Event) -> (Vec<DateTime<ChronoTz>>, bool) {
        // HI-01: identisch zur Produktion -- der Anker behaelt seine
        // Quellzone, nur die Ergebnisse werden nach Berlin gedreht.
        let dtstart = cal_dt_in_source_zone(&to_calendar_dt(event.get_start().unwrap()));
        let rrule_value = event.property_value("RRULE").unwrap();
        let all_day = matches!(
            event.get_start().unwrap(),
            icalendar::DatePerhapsTime::Date(_)
        );
        let exdates = extract_multi_datetimes(event, "EXDATE", None, all_day);
        let rdates = extract_multi_datetimes(event, "RDATE", None, all_day);
        let set = build_rruleset(dtstart, rrule_value, &exdates, &rdates).unwrap();
        let (window_start, window_end) = wide_window();
        expand(set, window_start, window_end)
    }

    // -----------------------------------------------------------------------
    // Tests (Namen verbindlich aus 03-VALIDATION.md)
    // -----------------------------------------------------------------------

    #[test]
    fn rrule_weekly_expands_all_instances() {
        let calendar: Calendar = ICS_WEEKLY_ACROSS_FALLBACK.parse().unwrap();
        let event = first_event(&calendar);
        let (dates, limited) = expand_master(event);
        assert_eq!(
            dates.len(),
            4,
            "COUNT=4 muss ALLE 4 Instanzen liefern, kein 7-Tage-Cutoff-Verlust"
        );
        assert!(!limited);
    }

    #[test]
    fn rrule_dst_fallback_no_drift() {
        let calendar: Calendar = ICS_WEEKLY_ACROSS_FALLBACK.parse().unwrap();
        let event = first_event(&calendar);
        let (dates, _limited) = expand_master(event);

        let expected_days = ["2026-10-06", "2026-10-13", "2026-10-20", "2026-10-27"];
        assert_eq!(dates.len(), expected_days.len());
        for (d, day) in dates.iter().zip(expected_days.iter()) {
            assert_eq!(
                format_berlin_pseudo_utc(*d),
                format!("{}T20:00:00.000Z", day),
                "Wallclock muss ueber den DST-Wechsel (25.10.) hinweg 20:00 bleiben"
            );
        }
    }

    #[test]
    fn rrule_dst_springforward_no_drift() {
        let calendar: Calendar = ICS_WEEKLY_ACROSS_SPRINGFORWARD.parse().unwrap();
        let event = first_event(&calendar);
        let (dates, _limited) = expand_master(event);

        let expected_days = ["2026-03-16", "2026-03-23", "2026-03-30", "2026-04-06"];
        assert_eq!(dates.len(), expected_days.len());
        for (d, day) in dates.iter().zip(expected_days.iter()) {
            assert_eq!(
                format_berlin_pseudo_utc(*d),
                format!("{}T20:00:00.000Z", day),
                "Wallclock muss ueber den DST-Wechsel (29.03.) hinweg 20:00 bleiben"
            );
        }
    }

    #[test]
    fn recurrence_id_override_replaces_occurrence() {
        let calendar: Calendar = ICS_RECURRENCE_OVERRIDE.parse().unwrap();
        let events = all_events(&calendar);
        let master = *events
            .iter()
            .find(|e| e.get_recurrence_id().is_none())
            .expect("Master-VEVENT fehlt");
        let override_event = *events
            .iter()
            .find(|e| e.get_recurrence_id().is_some())
            .expect("Override-VEVENT fehlt");

        let uid = master.get_uid().unwrap().to_string();
        let master_start = cal_dt_to_berlin(&to_calendar_dt(master.get_start().unwrap()));
        let master_end = cal_dt_to_berlin(&to_calendar_dt(master.get_end().unwrap()));
        let duration = master_end - master_start;
        let summary = master.get_summary().unwrap().to_string();
        let rrule_value = master.property_value("RRULE").unwrap();

        let (window_start, window_end) = wide_window();
        let set = build_rruleset(master_start, rrule_value, &[], &[]).unwrap();
        let (dates, _limited) = expand(set, window_start, window_end);
        let master_occurrences: Vec<Occurrence> = dates
            .into_iter()
            .map(|start| master_occurrence(&uid, start, duration, summary.clone()))
            .collect();
        assert_eq!(
            master_occurrences.len(),
            5,
            "COUNT=5 vor dem Override-Merge"
        );

        let recurrence_id_cal = to_calendar_dt(override_event.get_recurrence_id().unwrap());
        let own_start = cal_dt_to_berlin(&to_calendar_dt(override_event.get_start().unwrap()));
        let own_end = cal_dt_to_berlin(&to_calendar_dt(override_event.get_end().unwrap()));
        let own_summary = override_event.get_summary().unwrap().to_string();
        let override_occ =
            override_occurrence(&uid, &recurrence_id_cal, own_start, own_end, own_summary);

        let merged = merge_overrides(master_occurrences, vec![override_occ]);

        assert_eq!(merged.len(), 5, "Override ERSETZT, erzeugt keine 6. Zeile");
        assert!(
            !merged
                .iter()
                .any(|o| format_berlin_pseudo_utc(o.start) == "2026-06-09T18:00:00.000Z"),
            "Original-Okkurrenz vom 9.6. muss verdraengt sein"
        );
        let shifted = merged
            .iter()
            .find(|o| format_berlin_pseudo_utc(o.start) == "2026-06-10T19:00:00.000Z")
            .expect("verschobene Okkurrenz am 10.6. 19:00 Berlin nicht gefunden");
        assert_eq!(
            format_berlin_pseudo_utc(shifted.end),
            "2026-06-10T20:00:00.000Z"
        );
        assert_eq!(shifted.title, "Bandprobe (verschoben auf Mittwoch)");
    }

    #[test]
    fn exdate_removes_occurrence() {
        let calendar: Calendar = ICS_WEEKLY_WITH_EXDATE.parse().unwrap();
        let event = first_event(&calendar);
        let (dates, _limited) = expand_master(event);

        assert_eq!(
            dates.len(),
            3,
            "EXDATE muss genau eine von 4 Instanzen entfernen"
        );
        assert!(
            !dates
                .iter()
                .any(|d| format_berlin_pseudo_utc(*d) == "2026-06-09T18:00:00.000Z"),
            "die per EXDATE gestrichene Instanz darf nicht mehr auftauchen"
        );
        let expected_remaining = ["2026-06-02", "2026-06-16", "2026-06-23"];
        for (d, day) in dates.iter().zip(expected_remaining.iter()) {
            assert_eq!(
                format_berlin_pseudo_utc(*d),
                format!("{}T18:00:00.000Z", day)
            );
        }
    }

    #[test]
    fn rdate_without_rrule_expands() {
        let calendar: Calendar = ICS_RDATE_ONLY.parse().unwrap();
        let event = first_event(&calendar);

        let dtstart = cal_dt_to_berlin(&to_calendar_dt(event.get_start().unwrap()));
        assert!(
            event.property_value("RRULE").is_none(),
            "Fixture darf KEIN RRULE tragen (B13-Testfall)"
        );
        let rdates = extract_multi_datetimes(event, "RDATE", None, false);
        assert_eq!(rdates.len(), 2);

        let (window_start, window_end) = wide_window();
        let (dates, limited) = expand_rdate_only(dtstart, &rdates, &[], window_start, window_end);

        assert_eq!(
            dates.len(),
            3,
            "DTSTART + 2 RDATEs -- kein stiller Drop der RDATEs (B13/Gegencheck)"
        );
        assert!(!limited);
        let expected_days = ["2026-06-02", "2026-06-09", "2026-06-16"];
        for (d, day) in dates.iter().zip(expected_days.iter()) {
            assert_eq!(
                format_berlin_pseudo_utc(*d),
                format!("{}T18:00:00.000Z", day)
            );
        }

        // Occurrence-Keys tragen den '#'-Suffix -- es IST eine Serie (B13).
        let uid = event.get_uid().unwrap().to_string();
        for d in &dates {
            let key = occurrence_key(&uid, &format_berlin_pseudo_utc(*d));
            assert!(key.contains('#'));
            assert!(key.starts_with(&uid));
        }
    }

    /// D-10: 9_000 RDATEs, jeder zweite per EXDATE gestrichen -> uebrig bleiben
    /// exakt DTSTART und die ungeraden RDATEs (bis zum Instanz-Cap).
    #[test]
    fn rdate_exdate_large_sets_correct() {
        let dtstart = chrono_tz::Europe::Berlin
            .with_ymd_and_hms(2027, 1, 4, 0, 0, 0)
            .unwrap();
        let at = |i: i64| dtstart + chrono::TimeDelta::hours(i);
        let rdates: Vec<DateTime<ChronoTz>> = (1..=9_000).map(at).collect();
        let exdates: Vec<DateTime<ChronoTz>> = (1..=9_000).filter(|i| i % 2 == 0).map(at).collect();
        let (window_start, window_end) = wide_window();

        let (dates, limited) =
            expand_rdate_only(dtstart, &rdates, &exdates, window_start, window_end);

        assert!(limited, "mehr als INSTANCE_CAP Treffer -> begrenzt");
        assert_eq!(dates.len(), usize::from(INSTANCE_CAP));
        let mut expected = vec![dtstart];
        expected.extend((0..).map(|k| at(2 * k + 1)).take(dates.len() - 1));
        assert_eq!(dates, expected, "nur DTSTART und die ungeraden RDATEs");
    }

    /// D-10: 300 Overrides auf einer Tagesserie ersetzen jeweils ihre
    /// Master-Instanz an gleicher Position; nicht zuordenbare werden in
    /// Eingabereihenfolge angehaengt.
    #[test]
    fn rdate_exdate_override_merge_by_key() {
        let base = chrono_tz::Europe::Berlin
            .with_ymd_and_hms(2027, 1, 4, 18, 0, 0)
            .unwrap();
        let occ = |key: String, title: &str, day: i64| Occurrence {
            key,
            title: title.to_string(),
            start: base + chrono::TimeDelta::days(day),
            end: base + chrono::TimeDelta::days(day) + chrono::TimeDelta::hours(1),
        };
        let masters: Vec<Occurrence> = (0..300)
            .map(|i| occ(format!("u#{i}"), "Master", i))
            .collect();
        let mut overrides: Vec<Occurrence> = (0..300)
            .rev()
            .map(|i| occ(format!("u#{i}"), "Override", i + 1000))
            .collect();
        overrides.extend((0..5).map(|i| occ(format!("u#x{i}"), "Standalone", 2000 + i)));

        let merged = merge_overrides(masters, overrides);

        assert_eq!(merged.len(), 305);
        for (i, o) in merged.iter().take(300).enumerate() {
            assert_eq!(o.key, format!("u#{i}"), "Position bleibt erhalten");
            assert_eq!(o.title, "Override");
            assert_eq!(o.start, base + chrono::TimeDelta::days(i as i64 + 1000));
        }
        for (i, o) in merged.iter().skip(300).enumerate() {
            assert_eq!(o.key, format!("u#x{i}"));
            assert_eq!(o.title, "Standalone");
        }
    }

    #[test]
    fn invalid_rrule_skips_with_warning() {
        let dtstart = chrono_tz::Europe::Berlin
            .with_ymd_and_hms(2026, 6, 2, 18, 0, 0)
            .unwrap();
        let result = build_rruleset(dtstart, "FREQ=BOGUS", &[], &[]);
        assert!(
            result.is_err(),
            "eine unparsebare RRULE muss ein typisiertes Err liefern, nie Panic (D-06)"
        );
    }

    #[test]
    fn rrule_instance_cap_366() {
        // FREQ=DAILY ohne UNTIL/COUNT + weites Fenster -> Cap muss greifen.
        let dtstart = chrono_tz::Europe::Berlin
            .with_ymd_and_hms(2020, 1, 1, 20, 0, 0)
            .unwrap();
        let set = build_rruleset(dtstart, "FREQ=DAILY", &[], &[]).unwrap();
        let (window_start, window_end) = wide_window();
        let (dates, limited) = expand(set, window_start, window_end);

        assert_eq!(dates.len(), usize::from(INSTANCE_CAP));
        assert!(
            limited,
            "D-02: das Cap-Signal muss aus RRuleResult durchgereicht werden"
        );
    }

    // -----------------------------------------------------------------------
    // 06-05 (SEC-03, D-08/D-09/D-10): Expansion unter Iterations- und
    // Zeitbudget. Die Tests pruefen Iterationszahlen und Ergebnisse, nie eine
    // gemessene Dauer; die Zeit kommt ueber eine Uhr-Closure.
    // -----------------------------------------------------------------------

    fn far_deadline() -> std::time::Instant {
        std::time::Instant::now() + std::time::Duration::from_secs(3600)
    }

    /// Uhr, die fuer die ersten `fresh_calls` Aufrufe `t0` liefert und danach
    /// `t0 + 1 h` (Frist `t0 + 1 s` ist dann abgelaufen).
    fn scripted_clock(
        t0: std::time::Instant,
        fresh_calls: usize,
    ) -> impl FnMut() -> std::time::Instant {
        let mut calls = 0usize;
        move || {
            calls += 1;
            if calls <= fresh_calls {
                t0
            } else {
                t0 + std::time::Duration::from_secs(3600)
            }
        }
    }

    #[test]
    fn rrule_budget_expand_hourly_from_1970_exceeds() {
        let dtstart = chrono_tz::Europe::Berlin
            .with_ymd_and_hms(1970, 1, 1, 0, 0, 0)
            .unwrap();
        let set = build_rruleset(dtstart, "FREQ=HOURLY;BYMINUTE=0", &[], &[]).unwrap();
        let (window_start, window_end) = wide_window();
        let budget = ExpansionBudget {
            max_iterations: 1000,
            deadline: far_deadline(),
        };
        let (dates, outcome) = expand_budgeted(set, window_start, window_end, &budget);
        assert!(dates.is_empty(), "{} Treffer", dates.len());
        assert_eq!(outcome, Expansion::BudgetExceeded);
    }

    #[test]
    fn rrule_budget_expand_expired_deadline() {
        let dtstart = chrono_tz::Europe::Berlin
            .with_ymd_and_hms(2027, 1, 1, 10, 0, 0)
            .unwrap();
        let set = build_rruleset(dtstart, "FREQ=DAILY;COUNT=5", &[], &[]).unwrap();
        let (window_start, window_end) = wide_window();
        let budget = ExpansionBudget {
            max_iterations: 1_000_000,
            deadline: std::time::Instant::now(),
        };
        let (dates, outcome) = expand_budgeted(set, window_start, window_end, &budget);
        assert!(dates.is_empty(), "{} Treffer", dates.len());
        assert_eq!(outcome, Expansion::BudgetExceeded);
    }

    /// Fester Planungsstand-Fixture: Fenster 2026-11-22 .. 2027-11-29 (Literale,
    /// nie `Utc::now()`), Serie stuendlich seit 2010-01-01 (~148k Iterationen bis
    /// zum 367er-Cap). Schlaegt der erste Assert fehl, liegt `MAX_SERIES_ITERATIONS`
    /// unter dem realen Bedarf; der zweite beweist, dass die Fixture wirklich
    /// mehr als 140k Iterationen braucht.
    #[test]
    fn rrule_budget_legit_hourly_since_2010_completes() {
        let dtstart = chrono_tz::UTC
            .with_ymd_and_hms(2010, 1, 1, 0, 0, 0)
            .unwrap();
        let window_start = chrono_tz::Europe::Berlin
            .with_ymd_and_hms(2026, 11, 22, 0, 0, 0)
            .unwrap();
        let window_end = chrono_tz::Europe::Berlin
            .with_ymd_and_hms(2027, 11, 29, 0, 0, 0)
            .unwrap();

        let set = build_rruleset(dtstart, "FREQ=HOURLY", &[], &[]).unwrap();
        let budget = ExpansionBudget {
            max_iterations: MAX_SERIES_ITERATIONS,
            deadline: far_deadline(),
        };
        let (dates, outcome) = expand_budgeted(set, window_start, window_end, &budget);
        assert_ne!(
            outcome,
            Expansion::BudgetExceeded,
            "MAX_SERIES_ITERATIONS liegt unter dem Bedarf einer legitimen Stundenserie seit 2010"
        );
        assert_eq!(dates.len(), usize::from(INSTANCE_CAP));

        let set = build_rruleset(dtstart, "FREQ=HOURLY", &[], &[]).unwrap();
        let tight = ExpansionBudget {
            max_iterations: 140_000,
            deadline: far_deadline(),
        };
        let (_, outcome) = expand_budgeted(set, window_start, window_end, &tight);
        assert_eq!(
            outcome,
            Expansion::BudgetExceeded,
            "die Fixture muss mehr als 140_000 Iterationen brauchen, sonst misst der Test nichts"
        );
    }

    /// Die Frist wird nach JEDEM gelieferten Treffer geprueft, nicht nur in
    /// Intervallen: eine Uhr, die ab dem 4. Aufruf abgelaufen ist, stoppt eine
    /// 40-Treffer-Serie nach hoechstens 3 behaltenen Terminen.
    #[test]
    fn rrule_budget_deadline_checked_every_hit() {
        let dtstart = chrono_tz::Europe::Berlin
            .with_ymd_and_hms(2027, 1, 1, 10, 0, 0)
            .unwrap();
        let set = build_rruleset(dtstart, "FREQ=DAILY;COUNT=40", &[], &[]).unwrap();
        let (window_start, window_end) = wide_window();
        let t0 = std::time::Instant::now();
        let budget = ExpansionBudget {
            max_iterations: 1_000_000,
            deadline: t0 + std::time::Duration::from_secs(1),
        };
        let mut clock = scripted_clock(t0, 3);
        let (dates, outcome) =
            expand_budgeted_with_clock(set, window_start, window_end, &budget, &mut clock);
        assert_eq!(outcome, Expansion::BudgetExceeded);
        assert!(dates.len() <= 3, "{} behaltene Termine", dates.len());
    }

    /// Checker-Szenario: dichte Schritte, seltene Treffer (29. Februar stuendlich
    /// ab Jahr 1). Die Uhr ist ab dem zweiten Aufruf abgelaufen; es darf hoechstens
    /// ein `next()` laufen. Kein Zeitvergleich -- der Test endet schnell, weil die
    /// Schleife nach dem ersten Treffer stoppt.
    #[test]
    fn rrule_budget_sparse_rule_bounded() {
        let dtstart = chrono_tz::UTC.with_ymd_and_hms(1, 1, 1, 0, 0, 0).unwrap();
        let set = build_rruleset(dtstart, "FREQ=HOURLY;BYMONTH=2;BYMONTHDAY=29", &[], &[])
            .expect("Jahr 1 muss der Validator akzeptieren");
        let (window_start, window_end) = wide_window();
        let t0 = std::time::Instant::now();
        let budget = ExpansionBudget {
            max_iterations: 1_000_000,
            deadline: t0 + std::time::Duration::from_secs(1),
        };
        let mut clock = scripted_clock(t0, 1);
        let (dates, outcome) =
            expand_budgeted_with_clock(set, window_start, window_end, &budget, &mut clock);
        assert_eq!(outcome, Expansion::BudgetExceeded);
        assert!(dates.len() <= 1, "{} behaltene Termine", dates.len());
    }

    #[test]
    fn cal_dt_to_berlin_covers_utc_and_floating() {
        let utc = icalendar::CalendarDateTime::Utc(
            chrono::Utc.with_ymd_and_hms(2026, 6, 2, 16, 0, 0).unwrap(),
        );
        assert_eq!(
            format_berlin_pseudo_utc(cal_dt_to_berlin(&utc)),
            "2026-06-02T18:00:00.000Z"
        );

        let floating = icalendar::CalendarDateTime::Floating(
            chrono::NaiveDate::from_ymd_opt(2026, 6, 2)
                .unwrap()
                .and_hms_opt(18, 0, 0)
                .unwrap(),
        );
        assert_eq!(
            format_berlin_pseudo_utc(cal_dt_to_berlin(&floating)),
            "2026-06-02T18:00:00.000Z"
        );
    }

    // HI-03: `EXDATE;VALUE=DATE` muss die Instanz wirklich entfernen. Vorher fiel
    // die Datumsform durch alle DateTime-Zweige auf `continue` -- still, und die
    // geloeschte Instanz blieb als Blocker stehen (D-05-Verstoss).
    #[test]
    fn exdate_value_date_removes_occurrence_of_all_day_series() {
        let calendar: Calendar = ICS_ALLDAY_EXDATE_VALUE_DATE.parse().unwrap();
        let event = first_event(&calendar);

        let exdates = extract_multi_datetimes(event, "EXDATE", None, true);
        assert_eq!(
            exdates.len(),
            1,
            "die VALUE=DATE-Form muss geparst werden, nicht still verworfen"
        );

        let dtstart = cal_dt_to_berlin(&icalendar::CalendarDateTime::Floating(
            chrono::NaiveDate::from_ymd_opt(2026, 6, 2)
                .unwrap()
                .and_time(chrono::NaiveTime::MIN),
        ));
        let set = build_rruleset(
            dtstart,
            event.property_value("RRULE").unwrap(),
            &exdates,
            &[],
        )
        .unwrap();
        let (window_start, window_end) = wide_window();
        let (dates, _limited) = expand(set, window_start, window_end);

        assert_eq!(dates.len(), 3, "COUNT=4 minus eine gestrichene Instanz");
        assert!(
            !dates
                .iter()
                .any(|d| d.date_naive() == chrono::NaiveDate::from_ymd_opt(2026, 6, 9).unwrap()),
            "der 09.06. ist per EXDATE gestrichen und darf nicht als Blocker erscheinen"
        );
    }

    // HI-03, gefaehrlichere Richtung: ein still verworfenes `RDATE;VALUE=DATE`
    // laesst eine Okkurrenz FEHLEN -- das Mitglied erschiene faelschlich FREI.
    #[test]
    fn rdate_value_date_adds_occurrence_of_all_day_series() {
        let calendar: Calendar = ICS_ALLDAY_RDATE_VALUE_DATE.parse().unwrap();
        let event = first_event(&calendar);

        let rdates = extract_multi_datetimes(event, "RDATE", None, true);
        assert_eq!(rdates.len(), 1, "die VALUE=DATE-Form muss geparst werden");

        let dtstart = cal_dt_to_berlin(&icalendar::CalendarDateTime::Floating(
            chrono::NaiveDate::from_ymd_opt(2026, 6, 2)
                .unwrap()
                .and_time(chrono::NaiveTime::MIN),
        ));
        let set = build_rruleset(
            dtstart,
            event.property_value("RRULE").unwrap(),
            &[],
            &rdates,
        )
        .unwrap();
        let (window_start, window_end) = wide_window();
        let (dates, _limited) = expand(set, window_start, window_end);

        assert_eq!(dates.len(), 3, "COUNT=2 plus eine RDATE-Zusatzinstanz");
        assert!(
            dates
                .iter()
                .any(|d| d.date_naive() == chrono::NaiveDate::from_ymd_opt(2026, 7, 1).unwrap()),
            "der 01.07. kommt per RDATE dazu -- fehlt er, gilt das Mitglied faelschlich als frei"
        );
    }

    // Die Datumsform muss auf Berliner Mitternacht abbilden -- exakt wie
    // `blockers.rs::to_calendar_dt_lossy` den DTSTART einer ganztaegigen Serie
    // konvertiert. Nur dann treffen EXDATE-Schluessel die Master-Okkurrenzen.
    #[test]
    fn value_date_maps_to_berlin_midnight() {
        let calendar: Calendar = ICS_ALLDAY_EXDATE_VALUE_DATE.parse().unwrap();
        let event = first_event(&calendar);
        let exdates = extract_multi_datetimes(event, "EXDATE", None, true);

        let got = exdates[0];
        assert_eq!(
            got.date_naive(),
            chrono::NaiveDate::from_ymd_opt(2026, 6, 9).unwrap()
        );
        assert_eq!(
            got.time(),
            chrono::NaiveTime::MIN,
            "ein DATE ist zonenlos und wird auf Mitternacht abgebildet"
        );
    }

    // Eine gesetzte TZID darf die Datumsform NICHT verschieben (RFC 5545: ein
    // DATE ist zonenlos). Sonst laege die Instanz je nach Feed-Zone einen Tag
    // daneben und der EXDATE-Schluessel traefe nicht mehr.
    #[test]
    fn value_date_ignores_tzid() {
        let calendar: Calendar = ICS_ALLDAY_EXDATE_VALUE_DATE.parse().unwrap();
        let event = first_event(&calendar);

        let with_ny = extract_multi_datetimes(event, "EXDATE", Some("America/New_York"), true);
        let without = extract_multi_datetimes(event, "EXDATE", None, true);
        assert_eq!(
            with_ny, without,
            "eine default-TZID darf einen zonenlosen DATE-Wert nicht verschieben"
        );
    }

    // HI-01, praktisch wichtigster Fall: eine UTC-verankerte Serie darf am
    // DST-Wechsel NICHT driften. Vor dem Fix lagen alle Instanzen ab dem
    // letzten Oktober-Sonntag eine Stunde zu spaet.
    #[test]
    fn utc_anchored_series_keeps_utc_wallclock_across_dst() {
        let calendar: Calendar = ICS_UTC_ANCHOR_ACROSS_DST.parse().unwrap();
        let event = first_event(&calendar);
        let (dates, _limited) = expand_master(event);

        assert_eq!(dates.len(), 4, "COUNT=4");
        for d in &dates {
            let utc = d.with_timezone(&chrono::Utc);
            assert_eq!(
                utc.time(),
                chrono::NaiveTime::from_hms_opt(16, 0, 0).unwrap(),
                "die UTC-Wanduhr des Ankers muss ueber den DST-Wechsel konstant bleiben, \
                 abweichende Instanz: {}",
                d
            );
        }
    }

    // HI-01: BYDAY muss gegen die Quellzone ausgewertet werden. In New York
    // sind das Montage; nach Berlin gedreht faellt der 19:00-Termin auf den
    // Folgetag, ein Berlin-Anker wuerde daraus NY-Sonntage machen.
    #[test]
    fn byday_is_evaluated_in_source_zone_not_berlin() {
        use chrono::Datelike;

        let calendar: Calendar = ICS_NEW_YORK_MONDAY.parse().unwrap();
        let event = first_event(&calendar);
        let (dates, _limited) = expand_master(event);

        assert_eq!(dates.len(), 3, "COUNT=3");
        for d in &dates {
            let ny = d.with_timezone(&chrono_tz::America::New_York);
            assert_eq!(
                ny.weekday(),
                chrono::Weekday::Mon,
                "BYDAY=MO muss in America/New_York Montage liefern, bekam {} ({})",
                ny,
                ny.weekday()
            );
        }
    }

    // Regressionsschutz fuer den Outlook-Fallback: eine unbekannte TZID
    // (Windows-Name statt IANA) muss weiterhin als Berlin-Wallclock gelesen
    // werden. Fuer deutsche Exchange-Feeds ist das die richtige Deutung, und
    // HI-01 darf sie nicht veraendern.
    #[test]
    fn unknown_tzid_still_falls_back_to_berlin_wallclock() {
        let naive = chrono::NaiveDate::from_ymd_opt(2026, 6, 2)
            .unwrap()
            .and_hms_opt(18, 0, 0)
            .unwrap();

        let anchored = resolve_tzid_in_source_zone("W. Europe Standard Time", naive);
        assert_eq!(anchored.timezone(), chrono_tz::Europe::Berlin);
        assert_eq!(anchored.naive_local(), naive, "Wallclock bleibt erhalten");
    }

    // Gegencheck P1: der Datums-Zweig darf bei einer GETIMTEN Serie NICHT
    // greifen. Faellt eine Okkurrenz zufaellig auf Berliner Mitternacht (hier
    // New York 18:00 EDT), wuerde ein Datums-EXDATE sonst die falsche Instanz
    // loeschen -- eine echte Belegung verschwaende und das Mitglied erschiene
    // faelschlich FREI. Vor dem HI-03-Fix passierte hier nichts; der Fix hatte
    // daraus kurzzeitig einen Fehler in der UNSICHEREN Richtung gemacht.
    #[test]
    fn value_date_is_ignored_on_a_timed_series() {
        let calendar: Calendar = ICS_NY_MIDNIGHT_BERLIN_WITH_DATE_EXDATE.parse().unwrap();
        let event = first_event(&calendar);

        let exdates = extract_multi_datetimes(event, "EXDATE", None, false);
        assert!(
            exdates.is_empty(),
            "eine Datumsform auf einer getimten Serie darf nicht verarbeitet werden"
        );

        let (dates, _limited) = expand_master(event);
        assert_eq!(
            dates.len(),
            3,
            "alle drei Instanzen bleiben -- lieber faelschlich belegt als faelschlich frei"
        );
    }
}

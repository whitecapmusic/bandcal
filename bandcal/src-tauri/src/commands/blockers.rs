use crate::{
    db::AppState,
    error::{AppError, Result},
    logging::url_for_log,
};
use chrono::Datelike;
use icalendar::Component;
use std::sync::atomic::Ordering;
use tauri::Emitter;
use tauri::State;

// ---------------------------------------------------------------------------
// Structs
// ---------------------------------------------------------------------------

/// A blocker row from the `blockers` table.
#[derive(Debug, serde::Serialize, sqlx::FromRow)]
pub struct Blocker {
    pub id: i64,
    pub member_id: i64,
    pub start_at: String,
    pub end_at: String,
    pub title: String,
    pub note: Option<String>,
    pub manager_notes: Option<String>,
    pub all_day: i64, // 0 = timed, 1 = all-day
    pub feed_uid: Option<String>,
    pub source: String, // 'manual' | 'feed'
    pub recurrence_group_id: Option<String>,
    pub created_at: String,
    /// Runde-5-Loeschbarkeits-Flag (0|1, gleiches Idiom wie `all_day`): vom
    /// Backend berechnete Absicht "darf per delete_blocker geloescht werden"
    /// (manual ODER herkunftslose Legacy-Feed-Zeile) -- B11 bleibt sonst in
    /// Kraft, `feed_id` selbst wird NICHT ins Frontend gehoben. Konsument ist
    /// die UI in Plan 03-07.
    pub deletable: i64,
}

/// Eine Zeile der Tabelle `blockers` mit allen 14 Spalten (D-09): das, was
/// `delete_blocker` zurückgibt und `restore_blockers` wieder anlegt. Anders als
/// `Blocker` trägt der Typ auch `feed_id` und `last_seen_sync`, sonst wäre das
/// Wiederherstellen nicht verlustfrei. Serialisiert mit den Spaltennamen.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, sqlx::FromRow)]
pub struct BlockerRow {
    pub id: i64,
    pub member_id: i64,
    pub start_at: String,
    pub end_at: String,
    pub title: String,
    pub note: Option<String>,
    pub all_day: i64,
    pub feed_uid: Option<String>,
    pub source: String,
    pub created_at: String,
    pub recurrence_group_id: Option<String>,
    pub manager_notes: Option<String>,
    pub feed_id: Option<i64>,
    pub last_seen_sync: Option<String>,
}

/// Ergebnis von `restore_blockers` (D-37): wie viele Zeilen wieder da sind und
/// für welche Mitglieder nichts angelegt wurde, weil es sie nicht mehr gibt.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreBlockersOutcome {
    pub restored: usize,
    /// Jede id einmal, aufsteigend.
    pub skipped_member_ids: Vec<i64>,
}

/// Progress event emitted during feed sync.
#[derive(Debug, serde::Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SyncProgress {
    pub done: usize,
    pub total: usize,
    pub member_name: String,
    pub success: bool,
    pub error: Option<String>,
}

/// Aggregate result returned by sync_all_feeds / sync_single_member_feed.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncResult {
    pub succeeded: usize,
    pub failed: Vec<SyncError>,
    pub skipped_no_feed: usize,
    /// true, wenn der Lauf per Cancel-Flag vorzeitig abgebrochen wurde (full_sync
    /// muss "alle Feeds fertig" von "nach Feed 2 von 5 abgebrochen" unterscheiden
    /// koennen).
    pub cancelled: bool,
    /// Nicht-fatale Feed-/RRULE-Warnungen (D-06-Serien-Skip,
    /// BLOCK-08/D-02-366-Cap), pro Eintrag mit Mitgliedsname praefigiert
    /// ("<Mitglied>: <Warnung>") -- gefuellt von `sync_all_feeds_inner` UND
    /// `sync_single_member_feed` (Gegencheck B7). Nicht success-relevant;
    /// Anzeige in der UI folgt in Plan 03-07.
    pub feed_warnings: Vec<String>,
}

/// `Clone` wird von `commands::sync::FullSyncResult` benoetigt (feeds_failed
/// wird dort als Vec<SyncError> uebernommen, 02-02-PLAN.md Task 1).
#[derive(Debug, serde::Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SyncError {
    pub member_name: String,
    pub error: String,
}

/// Recurrence pattern for manual blockers.
#[derive(Debug, serde::Deserialize)]
pub enum RecurrencePattern {
    Weekly,
    Monthly,
}

/// When a recurrence series ends — by date or by count.
#[derive(Debug, serde::Deserialize)]
pub enum RecurrenceEnd {
    Date(String), // ISO date string "YYYY-MM-DD"
    Count(usize), // number of occurrences
}

// ---------------------------------------------------------------------------
// Helper: normalize webcal:// → https:// (FEED-08, shared module)
// ---------------------------------------------------------------------------

use crate::feed_url::normalize_feed_url;

// ---------------------------------------------------------------------------
// Helper: DatePerhapsTime → UTC ISO 8601 string
// Delegates to shared dateutil module (also used by CalDAV sync)
// ---------------------------------------------------------------------------

use crate::dateutil::{
    format_berlin_pseudo_utc, format_utc_canonical, normalize_datetime_to_canonical,
};

// ---------------------------------------------------------------------------
// Internal: sync one member's feed
// ---------------------------------------------------------------------------

pub(crate) struct FeedRow {
    pub(crate) id: i64,
    pub(crate) member_id: i64,
    pub(crate) url: String,
    pub(crate) filter_mode: String,
    pub(crate) member_name: String,
    /// FEED-11/D-04 (Plan 03-06): gespeicherte Conditional-GET-Header aus dem
    /// letzten erfolgreichen 200-Sync -- gehen als If-None-Match/If-Modified-
    /// Since in den naechsten Fetch. Spalten existieren seit Migration 03-01
    /// (Schritt 11), werden ab hier erstmals gelesen/geschrieben.
    pub(crate) etag: Option<String>,
    pub(crate) last_modified: Option<String>,
    /// HI-02 A: Zeitpunkt des letzten VOLLABRUFS (HTTP 200), NICHT des letzten
    /// Sync-Kontakts. Entscheidet, ob der Conditional-GET-Zustand noch
    /// verwendet werden darf (siehe [`conditional_headers_for`]).
    ///
    /// Bewusst NICHT `last_synced_at`: das setzt der 304-Pfad
    /// ([`handle_not_modified`]) bei jedem Kontakt neu. Eine Altersregel, die
    /// dagegen misst, setzt genau die Uhr zurueck, die sie beobachten will --
    /// erste Fassung dieses Fixes hatte exakt diesen Fehler und feuerte im
    /// Normalbetrieb nie (400 Tage taeglicher Sync = 0 Vollabrufe).
    pub(crate) last_full_fetch_at: Option<String>,
    /// Vom Nutzer vergebene Feed-Bezeichnung (kann leer sein). Dient nur dazu,
    /// Warnungen einem Feed zuzuordnen (siehe [`feed_warning_prefix`]).
    pub(crate) label: String,
}

/// Praefix einer Feed-Warnung im Toast: `Max ('Google privat')`, bei leerem
/// oder nur aus Leerraum bestehendem Label `Max`. Nimmt bewusst nur Namen und
/// Label entgegen -- die Feed-URL kann Zugriffstoken tragen und darf nie in
/// einer Warnung auftauchen (T-06-21).
fn feed_warning_prefix(member_name: &str, label: &str) -> String {
    let label = label.trim();
    if label.is_empty() {
        member_name.to_string()
    } else {
        format!("{member_name} ('{label}')")
    }
}

/// HI-02 A: Nach wie vielen Tagen ohne VOLLABRUF der gespeicherte
/// Conditional-GET-Zustand verworfen wird.
///
/// Das Expansionsfenster (−7 Tage … +12 Monate, D-02) ist RELATIV zu „heute",
/// wird bei einem 304 aber nie neu berechnet -- der Feed-Body kommt ja gar
/// nicht erst an. Bei einem inhaltlich stabilen Feed (und ein RRULE-Master ist
/// genau der byte-stabile Fall) wandert das Fenster damit weiter, ohne dass am
/// rechten Rand je neue Serien-Instanzen nachgezogen werden. Sichtbar wird das
/// erst bei Planung mit rund einem Jahr Vorlauf -- also genau dann, wenn es
/// weh tut (Festival-/Gig-Vorlauf).
///
/// Sieben Tage kosten hoechstens einen Vollabruf pro Feed und Woche und halten
/// den Fensterrand hoechstens eine Woche hinter der Realitaet.
const CONDITIONAL_GET_MAX_AGE_DAYS: i64 = 7;

/// HI-02 A: liefert die Conditional-GET-Header nur, solange der letzte
/// VOLLABRUF nicht laenger als [`CONDITIONAL_GET_MAX_AGE_DAYS`] her ist.
///
/// `None` erzwingt einen Vollabruf (200 statt 304) und damit eine frische
/// Expansion mit aktuellem Fenster. Ein fehlendes oder unparsebares
/// `last_full_fetch_at` gilt als „zu alt" -- fail-open Richtung Vollabruf, weil
/// ein unnoetiger Download harmlos ist, ein eingefrorenes Fenster aber nicht.
/// Genau darueber laeuft auch die Migration: Bestandszeilen ohne Wert holen
/// einmalig voll ab.
pub(crate) fn conditional_headers_for(
    feed: &FeedRow,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<crate::net_safety::ConditionalHeaders> {
    if feed.etag.is_none() && feed.last_modified.is_none() {
        return None;
    }

    let last = feed.last_full_fetch_at.as_deref()?;
    // `datetime('now')` in SQLite schreibt "YYYY-MM-DD HH:MM:SS" (UTC, ohne Zone).
    let parsed = chrono::NaiveDateTime::parse_from_str(last, "%Y-%m-%d %H:%M:%S")
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(last, "%Y-%m-%dT%H:%M:%S"))
        .ok()?;
    let age = now.naive_utc() - parsed;

    if age > chrono::Duration::days(CONDITIONAL_GET_MAX_AGE_DAYS) {
        log::info!(
            "Feed {}: Conditional-GET-Zustand ist {} Tage alt -- erzwinge Vollabruf, damit das \
             Expansionsfenster nachwaechst (HI-02 A)",
            feed.id,
            age.num_days()
        );
        return None;
    }

    Some(crate::net_safety::ConditionalHeaders {
        etag: feed.etag.clone(),
        last_modified: feed.last_modified.clone(),
    })
}

/// One parsed occurrence from a member's ICS feed, ready to persist.
/// Separates ICS-parsing (`sync_member_feed_inner`) from the DB-write path
/// (`persist_feed_occurrences`) -- Testnaht + Transaktionsgrenze fuer FEED-11
/// (Plan 03-06).
pub(crate) struct FeedOccurrence {
    pub(crate) feed_uid: String,
    pub(crate) title: String,
    pub(crate) start_at: String,
    pub(crate) end_at: String,
    pub(crate) all_day: bool,
}

/// Ergebnis des Feed-Mappings (D-05/D-17): neben den Okkurrenzen und
/// Warnungen die UIDs, die das Mapping ueberspringen musste, obwohl sie im Feed
/// stehen. Der Persist haelt deren bereits importierte Blocker am Leben. Spaetere
/// Plaene erweitern die Struktur (Budget-Treffer, Roh-Eventzahl).
pub(crate) struct MappedFeed {
    pub(crate) occurrences: Vec<FeedOccurrence>,
    pub(crate) warnings: Vec<String>,
    pub(crate) protected_uids: Vec<String>,
    /// D-10: das Feed-Budget (Gesamtzahl der Okkurrenzen oder gemeinsame Frist)
    /// war erschoepft, das Mapping hat weitere Gruppen ausgelassen. Der Persist
    /// darf dann nichts loeschen -- die ausgelassenen UIDs stehen noch im Feed.
    pub(crate) feed_budget_hit: bool,
    /// AVL-08/D-16: Anzahl ALLER `VEVENT`-Komponenten im Kalender, gezaehlt VOR
    /// Status-, UID-, Fenster- und Filterpruefung. Nur diese Zahl unterscheidet
    /// einen wirklich leeren Feed (0 -> D-11-Hinweis moeglich) von einem Feed,
    /// dessen Termine alle herausgefiltert wurden (> 0, kein Hinweis). Aus
    /// `occurrences.is_empty()` laesst sich das NICHT ableiten.
    pub(crate) raw_event_count: usize,
    /// B-WR-01: das Mapping wurde durch ein BERECHNUNGSBUDGET abgebrochen oder
    /// gekuerzt (Feed-Budget oder eine Serie mit `Expansion::BudgetExceeded`).
    /// Dann speichert `ingest_feed_body` weder ETag noch Last-Modified: ein
    /// spaeterer 304 wuerde den Teilimport samt seiner Warnung einfrieren. NICHT
    /// gesetzt bei rein inhaltlich bedingten Auslassungen (nicht unterstuetzte
    /// RRULE, SECONDLY/MINUTELY, RDATE-Limit, Schutz-UID-Limit) -- die ergaeben
    /// bei jedem Vollabruf dasselbe.
    pub(crate) incomplete_budget: bool,
}

/// Schutz-Eingaben fuer den Persist (D-05/D-06). `Default` = keine Schutz-UIDs
/// (altes Verhalten).
#[derive(Default)]
pub(crate) struct PersistGuards<'a> {
    pub(crate) protected_uids: &'a [String],
    /// D-10: nur upserten -- kein Schutz-UPDATE, kein Generation-Delete, kein
    /// Legacy-Cleanup (Feed-Budget erschoepft, siehe `MappedFeed::feed_budget_hit`).
    pub(crate) skip_generation_delete: bool,
    /// AVL-08/D-16: der Feed lieferte null `VEVENT`-Komponenten
    /// (`MappedFeed::raw_event_count == 0`). Nur dann darf der Persist den
    /// D-11-Hinweis (`member_feeds.empty_kept_blockers`) setzen.
    pub(crate) raw_empty: bool,
}

/// Ergebnis des Persists.
pub(crate) struct PersistOutcome {
    pub(crate) upsert_count: usize,
    /// AVL-08/D-11: `Some(n)`, wenn der Feed roh leer war und n >= 1 noch
    /// wirksame Feed-Blocker (end_at >= jetzt) bestehen blieben. Sonst `None`.
    pub(crate) kept_empty: Option<i64>,
}

/// Konvertiert ein `DatePerhapsTime` in ein `CalendarDateTime` -- ganztaegige
/// (`Date`) Werte werden als Berlin-lokale Mitternacht behandelt (Floating),
/// Zeit-Werte unveraendert durchgereicht. Gemeinsamer Baustein fuer die
/// RRULE-Serien- UND die Einzeltermin-/Override-Verarbeitung (FEED-02/06).
fn to_calendar_dt_lossy(dpt: icalendar::DatePerhapsTime) -> icalendar::CalendarDateTime {
    match dpt {
        icalendar::DatePerhapsTime::DateTime(cal_dt) => cal_dt,
        icalendar::DatePerhapsTime::Date(d) => {
            icalendar::CalendarDateTime::Floating(d.and_hms_opt(0, 0, 0).unwrap())
        }
    }
}

fn to_berlin_datetime(dpt: icalendar::DatePerhapsTime) -> chrono::DateTime<chrono_tz::Tz> {
    crate::recurrence::cal_dt_to_berlin(&to_calendar_dt_lossy(dpt))
}

/// FEED-06 + bestehende Fallback-Kette: berechnet die Endzeit eines VEVENTs in
/// Berlin-Lokalzeit. Reihenfolge: DTEND -> DTSTART+DURATION (FEED-06, RFC 5545
/// §3.3.6) -> 1h-Fallback (timed) / gleicher Tag 23:59:59 (all-day). Gemeinsam
/// genutzt vom Einzeltermin-, Master-Dauer- UND Override-Pfad -- die
/// Endzeit-Berechnung existiert dadurch nur EINMAL statt dreifach dupliziert.
///
/// AVL-05 (D-01..D-04): kaputte Enden werden HIER und nur hier repariert --
/// timed DTEND <= DTSTART, negative/Null-/unlesbare/ueberlaufende DURATION,
/// ganztaegig DTEND < DTSTART und jedes Ende nach Jahr 9999 fallen auf das
/// Fallback-Ende zurueck (timed +1 h, ganztaegig gleicher Tag 23:59:59) und
/// werden ueber `ComputedEnd::repaired` fuer die D-04-Warnung gemeldet.
/// Ausnahme D-02: ganztaegig DTEND == DTSTART ist ein gueltiger Eintages-Blocker
/// (still, nicht gezaehlt). Fehlt DTEND UND DURATION, greift derselbe Fallback
/// ohne `repaired` (kein Fehler, nur fehlende Angabe).
///
/// AVL-07: eine ganztaegige DURATION wird in KALENDERTAGEN gezaehlt
/// (`ceil(Sekunden / 86400)`, mind. 1): Ende = Datum von DTSTART + (Tage - 1)
/// um 23:59:59 Berliner Wanduhr. Eine feste Stundenaddition (24 h) wuerde an
/// DST-Tagen (23 bzw. 25 h) in den Folgetag laufen; `caldav/push.rs` addiert
/// auf den DATE-Teil von `end_at` genau EINEN Tag (exklusives DTEND) und
/// erzeugte dann einen 2-Tages-Blocker. Timed bleibt exakte Dauer (RFC 5545 §3.3.6).
fn compute_end_berlin(
    event: &icalendar::Event,
    dtstart_berlin: chrono::DateTime<chrono_tz::Tz>,
    all_day: bool,
) -> ComputedEnd {
    let fallback = |repaired: bool| {
        let (end, clamped) = fallback_end(dtstart_berlin, all_day);
        ComputedEnd {
            end,
            repaired: repaired || clamped,
        }
    };

    let candidate = if let Some(end_dpt) = event.get_end() {
        let end = match end_dpt {
            icalendar::DatePerhapsTime::DateTime(cal_dt) => {
                crate::recurrence::cal_dt_to_berlin(&cal_dt)
            }
            icalendar::DatePerhapsTime::Date(d) => {
                // D-02: ganztaegig DTEND == DTSTART -> Eintages-Blocker, still.
                if all_day && d == dtstart_berlin.date_naive() {
                    return fallback(false);
                }
                // All-day DTEND ist exklusiv (RFC 5545): 1 Tag zurueck, 23:59:59.
                let d = d.pred_opt().unwrap_or(d);
                let naive = d
                    .and_hms_opt(23, 59, 59)
                    .unwrap_or_else(|| d.and_time(chrono::NaiveTime::MIN));
                crate::recurrence::cal_dt_to_berlin(&icalendar::CalendarDateTime::Floating(naive))
            }
        };
        // D-01 / D-03: Ende nicht nach dem Start -> Fallback (nie tauschen).
        if end <= dtstart_berlin {
            return fallback(true);
        }
        end
    } else if let Some(raw) = event.property_value("DURATION") {
        // FEED-06: DTSTART+DURATION VOR dem 1h/23:59-Fallback.
        // SEC-04 / D-03: unlesbar, <= 0 oder Ueberlauf -> Fallback, gezaehlt.
        // AVL-07: ganztaegig zaehlt DURATION in Kalendertagen, nicht in Stunden.
        let usable =
            crate::dateutil::parse_ics_duration(raw).filter(|dur| *dur > chrono::TimeDelta::zero());
        let end = match usable {
            Some(dur) if all_day => {
                let days = dur.num_seconds().unsigned_abs().div_ceil(86_400).max(1);
                dtstart_berlin
                    .date_naive()
                    .checked_add_days(chrono::Days::new(days - 1))
                    .map(|date| {
                        let naive = date
                            .and_hms_opt(23, 59, 59)
                            .unwrap_or_else(|| date.and_time(chrono::NaiveTime::MIN));
                        crate::recurrence::cal_dt_to_berlin(&icalendar::CalendarDateTime::Floating(
                            naive,
                        ))
                    })
            }
            Some(dur) => dtstart_berlin.checked_add_signed(dur),
            None => None,
        };
        match end {
            Some(end) => end,
            None => return fallback(true),
        }
    } else {
        return fallback(false);
    };

    // Pseudo-UTC-Strings sortieren ab Jahr 10000 falsch ('+'-Praefix, RESEARCH A4).
    if candidate.year() > MAX_YEAR {
        return fallback(true);
    }
    ComputedEnd {
        end: candidate,
        repaired: false,
    }
}

/// Ergebnis von [`compute_end_berlin`]: das (ggf. reparierte) Ende plus die
/// Information, ob eine ungueltige Eingabe repariert wurde (D-04-Zaehlung).
struct ComputedEnd {
    end: chrono::DateTime<chrono_tz::Tz>,
    repaired: bool,
}

/// Letztes Jahr, dessen Pseudo-UTC-Strings (`YYYY-MM-DDTHH:MM:SS.000Z`) noch
/// lexikographisch korrekt sortieren und die 24-Zeichen-Form behalten.
const MAX_YEAR: i32 = 9999;

/// Spaetestes speicherbares Ende: 9999-12-31T23:59:59 Berlin-Wallclock.
fn max_end_berlin() -> chrono::DateTime<chrono_tz::Tz> {
    use chrono::TimeZone;
    chrono_tz::Europe::Berlin
        .with_ymd_and_hms(MAX_YEAR, 12, 31, 23, 59, 59)
        .latest()
        .unwrap_or_else(|| {
            chrono::DateTime::<chrono::Utc>::MAX_UTC.with_timezone(&chrono_tz::Europe::Berlin)
        })
}

/// D-03-Fallback-Ende relativ zu `start`: timed +1 h, ganztaegig gleicher Tag
/// 23:59:59. Liegt das Ergebnis hinter [`max_end_berlin`], wird dorthin gekappt
/// (zweiter Rueckgabewert `true`).
fn fallback_end(
    start: chrono::DateTime<chrono_tz::Tz>,
    all_day: bool,
) -> (chrono::DateTime<chrono_tz::Tz>, bool) {
    let end = if all_day {
        let date = start.date_naive();
        let naive = date
            .and_hms_opt(23, 59, 59)
            .unwrap_or_else(|| date.and_time(chrono::NaiveTime::MIN));
        crate::recurrence::cal_dt_to_berlin(&icalendar::CalendarDateTime::Floating(naive))
    } else {
        start
            .checked_add_signed(chrono::Duration::hours(1))
            .unwrap_or(start)
    };
    let max = max_end_berlin();
    if end > max {
        (max, true)
    } else {
        (end, false)
    }
}

/// Starts ab 9999-12-31T23:59:59 (Berlin) decken keinen speicherbaren Zeitraum
/// mehr ab -- es gibt nichts zu blockieren.
fn start_beyond_max(start: chrono::DateTime<chrono_tz::Tz>) -> bool {
    start >= max_end_berlin()
}

/// Per-Instanz-Kappe (Schicht b): ein Instanz-Ende nach Jahr 9999 wird durch das
/// Fallback-Ende relativ zum Instanz-Start ersetzt. Unerreichbar, solange die
/// Serien-Pruefung (Schicht a) greift; hier als zweite Absicherung.
fn cap_instance_end(
    mut occ: crate::recurrence::Occurrence,
    all_day: bool,
) -> (crate::recurrence::Occurrence, bool) {
    if occ.end.year() > MAX_YEAR {
        occ.end = fallback_end(occ.start, all_day).0;
        (occ, true)
    } else {
        (occ, false)
    }
}

/// `format_berlin_pseudo_utc` speichert Berliner WALLCLOCK-Zeit. In der
/// Oktober-Wiederholstunde (02:00-03:00 doppelt) liefern zeitlich geordnete
/// Instants daher invertierte oder gleiche Strings (`02:30` CEST -> `02:15`
/// CET), und `conflicts.rs` vergleicht genau diese Strings. Ist
/// `end <= start` als String, wird das Ende auf der Wanduhr berechnet
/// (Start-Wanduhr + Instant-Dauer, mind. 1 h). Das Ende wird dadurch nie
/// frueher als das Instant-Ende -- der Blocker waechst nur (sichere Richtung).
/// Nicht gezaehlt: die Eingabe ist gueltig, die Inversion ein Artefakt des
/// Speicherformats.
fn wallclock_ordered_end(
    start: chrono::DateTime<chrono_tz::Tz>,
    end: chrono::DateTime<chrono_tz::Tz>,
) -> chrono::DateTime<chrono_tz::Tz> {
    use chrono::TimeZone;

    if format_berlin_pseudo_utc(end) > format_berlin_pseudo_utc(start) {
        return end;
    }
    let max = max_end_berlin();
    let instant_span = end - start;
    let span = if instant_span > chrono::TimeDelta::zero() {
        instant_span
    } else {
        chrono::TimeDelta::hours(1)
    };
    let resolve = |naive: chrono::NaiveDateTime| {
        chrono_tz::Europe::Berlin
            .from_local_datetime(&naive)
            .latest()
    };
    let one_hour = chrono::TimeDelta::hours(1);
    let ordered = start
        .naive_local()
        .checked_add_signed(span)
        .and_then(|naive| {
            // Fruehjahrs-Luecke: Wanduhrzeit existiert nicht -> +1 h und erneut aufloesen.
            resolve(naive).or_else(|| naive.checked_add_signed(one_hour).and_then(resolve))
        });
    match ordered {
        Some(dt) if dt > max => max,
        Some(dt) => dt,
        None => end,
    }
}

/// Titel-Fallback-Kette (SUMMARY, sonst Mitglieds-Initialen) -- identisch fuer
/// Einzeltermine, Serien-Master und Overrides.
fn resolve_title(event: &icalendar::Event, member_name: &str) -> String {
    event
        .get_summary()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| crate::caldav::push::derive_initials(member_name))
}

/// Einzeltermin-Pfad (KEIN RRULE/RDATE, Pitfall 3: KEIN '#'-Suffix -- der
/// Unique-Key aller Bestands-Einzeltermine bleibt die rohe UID). `cutoff` ist
/// die untere Fenstergrenze (−7 Tage, D-02). AVL-04/D-14: Ueberlappung statt
/// Start-Cutoff -- ein Termin zaehlt, wenn sein ENDE nach `cutoff` liegt, auch
/// wenn er davor begann (z. B. eine mehrwoechige Tour); eine Hoechstdauer gibt
/// es nicht. Termine, die am oder vor `cutoff` enden, werden uebersprungen.
fn build_single_occurrence(
    event: &icalendar::Event,
    member_name: &str,
    cutoff: chrono::DateTime<chrono_tz::Tz>,
) -> Option<(FeedOccurrence, bool)> {
    let uid = event.get_uid()?.to_string();
    let dtstart_dpt = event.get_start()?;
    let all_day = matches!(dtstart_dpt, icalendar::DatePerhapsTime::Date(_));
    let dtstart_berlin = to_berlin_datetime(dtstart_dpt);

    // Einzeltermine haben keine obere Fenstergrenze: ein Start am/nach
    // 9999-12-31T23:59:59 deckt keinen speicherbaren Zeitraum ab.
    if start_beyond_max(dtstart_berlin) {
        log::warn!(
            "Feed-Termin {} liegt jenseits von Jahr 9999 -- uebersprungen",
            uid
        );
        return None;
    }

    let ComputedEnd { end, repaired } = compute_end_berlin(event, dtstart_berlin, all_day);
    // D-14: Ueberlappungsregel auf dem (jahr-geprueften) Ende. `repaired` wird
    // nur fuer tatsaechlich aufgenommene Okkurrenzen gemeldet (06-01).
    if end <= cutoff {
        return None;
    }
    let end_berlin = wallclock_ordered_end(dtstart_berlin, end);
    let title = resolve_title(event, member_name);

    Some((
        FeedOccurrence {
            feed_uid: uid,
            title,
            start_at: normalize_datetime_to_canonical(&format_berlin_pseudo_utc(dtstart_berlin)),
            end_at: normalize_datetime_to_canonical(&format_berlin_pseudo_utc(end_berlin)),
            all_day,
        },
        repaired,
    ))
}

/// Baut eine Override-Okkurrenz (D-05) aus einem RECURRENCE-ID-VEVENT: die
/// RECURRENCE-ID dient NUR zur Schluessel-Bildung, die eigenen DTSTART/DTEND/
/// SUMMARY-Werte des Overrides sind die tatsaechlich angezeigten. Liefert
/// zusaetzlich die eigene All-Day-Eigenschaft (fuer den masterlosen
/// Standalone-Fall).
fn build_override_occurrence(
    uid: &str,
    over: &icalendar::Event,
    member_name: &str,
) -> Option<(crate::recurrence::Occurrence, bool, bool)> {
    let recurrence_id_dpt = over.get_recurrence_id()?;
    let recurrence_id_cal = to_calendar_dt_lossy(recurrence_id_dpt);
    let own_start_dpt = over.get_start()?;
    let own_all_day = matches!(own_start_dpt, icalendar::DatePerhapsTime::Date(_));
    let own_start = to_berlin_datetime(own_start_dpt);
    if start_beyond_max(own_start) {
        log::warn!(
            "Override von {} liegt jenseits von Jahr 9999 -- uebersprungen",
            uid
        );
        return None;
    }
    let ComputedEnd {
        end: own_end,
        repaired,
    } = compute_end_berlin(over, own_start, own_all_day);
    let title = resolve_title(over, member_name);
    let occ =
        crate::recurrence::override_occurrence(uid, &recurrence_id_cal, own_start, own_end, title);
    Some((occ, own_all_day, repaired))
}

/// Reiht eine fertige Okkurrenz ein, sofern der Feed-`filter_mode` sie nicht
/// ausschliesst (`"all_day"` filtert Zeit-Termine heraus). Liefert `true`, wenn
/// die Okkurrenz tatsaechlich aufgenommen wurde (Basis der D-04-Zaehlung).
///
/// D-15: Zeit-Termine von mindestens 24 h Dauer (Tour, mehrtaegige Reise)
/// passen den `all_day`-Filter. Dauer = Differenz der kanonischen Strings
/// (Berliner Wanduhr); eine DST-Nacht kann sie um 1 h verschieben. Nicht
/// lesbare Zeitstempel behalten das bisherige Verhalten (gefiltert).
fn push_occurrence(
    occurrences: &mut Vec<FeedOccurrence>,
    filter_mode: &str,
    occ: FeedOccurrence,
) -> bool {
    if filter_mode == "all_day" && !occ.all_day && !lasts_at_least_24h(&occ) {
        return false;
    }
    occurrences.push(occ);
    true
}

/// D-15: `end_at - start_at >= 24 h` auf den kanonischen Strings.
fn lasts_at_least_24h(occ: &FeedOccurrence) -> bool {
    const FORMAT: &str = "%Y-%m-%dT%H:%M:%S%.3fZ";
    match (
        chrono::NaiveDateTime::parse_from_str(&occ.start_at, FORMAT),
        chrono::NaiveDateTime::parse_from_str(&occ.end_at, FORMAT),
    ) {
        (Ok(start), Ok(end)) => end - start >= chrono::TimeDelta::hours(24),
        _ => false,
    }
}

fn occurrence_from_series(occ: crate::recurrence::Occurrence, all_day: bool) -> FeedOccurrence {
    // Wallclock-Reihenfolge fuer den gespeicherten String (Oktober-Wiederholstunde).
    let end = wallclock_ordered_end(occ.start, occ.end);
    FeedOccurrence {
        feed_uid: occ.key,
        title: occ.title,
        start_at: normalize_datetime_to_canonical(&format_berlin_pseudo_utc(occ.start)),
        end_at: normalize_datetime_to_canonical(&format_berlin_pseudo_utc(end)),
        all_day,
    }
}

/// D-18: fuehrt das synchrone Mapping eines Feeds aus und macht einen Panic zu
/// einem Feed-Fehler (`Err`, beginnt mit "Interner Fehler"). Der Fehler laeuft
/// durch den bestehenden `Err`-Zweig von `sync_all_feeds_inner` /
/// `sync_single_member_feed` (`last_error` gesetzt, folgende Feeds laufen weiter).
///
/// Nur zweite Verteidigungslinie: die checked-Arithmetik (SEC-04, AVL-05) bleibt
/// Pflicht, und die Regressionstests rufen `map_calendar_to_occurrences`
/// absichtlich OHNE diesen Guard, damit ein Revert nicht hinter `catch_unwind`
/// gruen bleibt. Nur fuer synchronen Code -- niemals um `.await` wickeln.
pub(crate) fn guard_mapping<T>(f: impl FnOnce() -> T) -> std::result::Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(|_| {
        // Ohne die Panic-Meldung: Sie kann Text aus dem Feed enthalten.
        log::error!("Panic beim Verarbeiten eines Feeds");
        "Interner Fehler beim Verarbeiten des Feeds – Feed wurde übersprungen".to_string()
    })
}

/// D-07: Nutzer-Warnung fuer eine uebersprungene Serie (UI-SPEC-Text, echte
/// Umlaute, Gedankenstrich U+2013, kein Schlusspunkt). Wird bei jedem VOLLEN
/// Sync-Lauf erneut gezeigt; antwortet der Server auf den Conditional GET mit
/// 304 (unveraenderter Feed), findet kein Mapping statt und die Warnung
/// entfaellt, bis der Conditional-GET-Zustand altert (`CONDITIONAL_GET_MAX_AGE_DAYS`)
/// oder sich der Feed aendert. Plan 06-05 (D-08) nutzt denselben Text wieder.
fn skip_warning_unsupported(summary: &str) -> String {
    format!(
        "Serie '{summary}' übersprungen: Wiederholungsregel nicht unterstützt \u{2013} vorhandene Sperrtermine bleiben erhalten"
    )
}

/// D-09: Nutzer-Warnung, wenn das Berechnungsbudget einer Serie erschoepft war,
/// bevor ein Termin im Fenster lag (UI-SPEC S2: echte Umlaute, U+2013, kein
/// Schlusspunkt).
fn skip_warning_budget(summary: &str) -> String {
    format!(
        "Serie '{summary}' übersprungen: Berechnungslimit überschritten \u{2013} vorhandene Sperrtermine bleiben erhalten"
    )
}

/// D-09: Nutzer-Warnung, wenn das Budget nach einigen Terminen im Fenster
/// erschoepft war; diese Termine werden importiert.
fn partial_warning_budget(summary: &str) -> String {
    format!(
        "Serie '{summary}' nur teilweise importiert: Berechnungslimit erreicht \u{2013} vorhandene Sperrtermine bleiben erhalten"
    )
}

/// Berechnungsbudget pro RRULE-Serie (D-08/D-10). Die Produktion nutzt
/// [`MappingBudget::production`]; Naht-Tests injizieren kleine Werte.
pub(crate) struct MappingBudget {
    pub(crate) max_series_iterations: u32,
    pub(crate) series_time: std::time::Duration,
    /// D-10: gemeinsame Frist fuer das gesamte Mapping eines Feeds.
    pub(crate) feed_time: std::time::Duration,
    /// D-10: Obergrenze aller Okkurrenzen eines Feeds (Einzeltermine, Serien-
    /// Instanzen und Overrides zusammen).
    pub(crate) max_feed_occurrences: usize,
    /// D-10: Obergrenze der RDATE-/EXDATE-Werte je Property und Serie.
    pub(crate) max_rdate_exdate_values: usize,
}

/// D-10: Frist fuer das Mapping EINES Feeds. Die Serienfrist (2 s) bremst nur
/// einzelne Serien; Serien ohne Treffer im Fenster und Feeds mit vielen kleinen
/// Gruppen blieben sonst unbegrenzt (Annahme, nicht gegen ein Korpus echter
/// Feeds validiert: 10 s = 5 volle Serienfristen).
pub(crate) const FEED_TIME_BUDGET: std::time::Duration = std::time::Duration::from_secs(10);

/// D-10: Obergrenze aller Okkurrenzen eines Feeds. Der Persist schreibt alles in
/// EINER Transaktion (SQLite-Schreibsperre) und der Vektor waechst mit; 20_000
/// Zeilen decken auch grosse Vereinskalender ab (Fenster ~1 Jahr).
pub(crate) const MAX_FEED_OCCURRENCES: usize = 20_000;

impl MappingBudget {
    pub(crate) fn production() -> Self {
        Self {
            max_series_iterations: crate::recurrence::MAX_SERIES_ITERATIONS,
            series_time: crate::recurrence::SERIES_TIME_BUDGET,
            feed_time: FEED_TIME_BUDGET,
            max_feed_occurrences: MAX_FEED_OCCURRENCES,
            max_rdate_exdate_values: crate::recurrence::MAX_RDATE_EXDATE_VALUES,
        }
    }
}

/// D-10: Obergrenze der Serien-Warnungen je Feed. Ein 25-MB-Feed mit Tausenden
/// kaputter Serien liesse sonst den Warnungs-Vektor (und das Sync-Ergebnis an
/// die UI) mitwachsen; das Frontend zeigt ohnehin nur 5 (06-02). Der Rest wird
/// zu EINER Sammelzeile verdichtet, das Log nennt je Serie nur die UID.
pub(crate) const MAX_WARNINGS_PER_FEED: usize = 50;

/// D-10: Obergrenze der Schutz-UIDs, ab der der Persist wie bei erschoepftem
/// Feed-Budget nur noch upsertet. Je Schutz-UID laeuft ein UPDATE in der EINEN
/// Schreibtransaktion (SQLite-Schreibsperre); tausende UPDATEs wuerden sie lange
/// halten. Verzicht auf Schutz + Delete ist die sichere Richtung (nichts geht
/// verloren, veraltete Blocker bleiben bis zum naechsten normalen Sync).
pub(crate) const MAX_PROTECTED_UIDS: usize = 1_000;

/// D-10: reiht eine Serien-Warnung ein, solange die Obergrenze nicht erreicht
/// ist; weitere werden nur gezaehlt (Sammelzeile nach Pass 2).
fn push_series_warning(
    warnings: &mut Vec<String>,
    dropped: &mut usize,
    uid: &str,
    message: String,
) {
    if warnings.len() < MAX_WARNINGS_PER_FEED {
        warnings.push(message);
    } else {
        *dropped += 1;
        log::warn!("Feed-Warnung unterdrueckt (UID {uid})");
    }
}

/// D-10: Nutzer-Warnung, wenn das Feed-Budget erschoepft war (UI-SPEC-Text,
/// echte Umlaute, U+2013, kein Schlusspunkt). Feed-weite Zeile, zaehlt nie
/// gegen die Warnungsobergrenze.
fn feed_limit_warning() -> String {
    "Feed-Limit erreicht: weitere Serien übersprungen \u{2013} vorhandene Sperrtermine bleiben erhalten"
        .to_string()
}

/// D-11: Toast-Zeile, wenn ein Feed ohne jeden Termin geliefert wurde und `n`
/// noch wirksame Sperrtermine stehen blieben (UI-SPEC "New and changed warning
/// texts", echte Umlaute, U+2013, kein Schlusspunkt, Singular/Plural).
fn empty_feed_warning(n: i64) -> String {
    if n == 1 {
        "Feed lieferte keine Termine \u{2013} 1 älterer Sperrtermin bleibt vorerst bestehen"
            .to_string()
    } else {
        format!(
            "Feed lieferte keine Termine \u{2013} {n} ältere Sperrtermine bleiben vorerst bestehen"
        )
    }
}

/// Test-Huelle um [`map_calendar_to_feed_budgeted`] mit dem Produktionsbudget.
/// Die Produktion ruft `map_calendar_to_feed_budgeted` ueber `ingest_feed_body`;
/// als Nicht-Test-Code waere diese Funktion tot und `cargo clippy -D warnings`
/// brach den Commit.
#[cfg(test)]
fn map_calendar_to_feed(
    calendar: &icalendar::Calendar,
    member_name: &str,
    filter_mode: &str,
    window_start: chrono::DateTime<chrono_tz::Tz>,
    window_end: chrono::DateTime<chrono_tz::Tz>,
) -> MappedFeed {
    map_calendar_to_feed_budgeted(
        calendar,
        member_name,
        filter_mode,
        window_start,
        window_end,
        &MappingBudget::production(),
    )
}

/// ICS-Parsing -> UID-Gruppierung (Pattern 3) -> RRULE/RDATE-Expansion
/// (FEED-02) -> Override-Merge (D-05) -> `FeedOccurrence`-Mapping. Netzwerk-
/// und DB-frei (Testnaht, 03-05-PLAN.md Task 2e) -- der HTTP-Fetch bleibt
/// alleiniger Job von `sync_member_feed_inner`.
///
/// D-06 (fail-closed): eine unparsebare/nicht unterstuetzte RRULE ueberspringt
/// NUR ihre eigene Serie (mit deutscher Warnung in `warnings`) -- der Rest des
/// Feeds laeuft weiter, niemals Panic, niemals stiller Drop. `window_start`
/// ist zugleich die untere Fenstergrenze (−7 Tage) UND der bestehende
/// Einzeltermin-Cutoff (D-02: beides ist dieselbe Grenze).
///
/// D-05/D-17: `MappedFeed::protected_uids` nennt die UIDs, die das Mapping
/// ueberspringen musste, obwohl sie im Feed stehen -- ihre bereits importierten
/// Blocker bleiben im Persist erhalten.
///
/// D-08/D-09: jede RRULE-Serie laeuft unter `budget` (Iterationszaehler + Frist).
/// Erschoepftes Budget ohne Treffer ueberspringt die Serie, mit Treffern
/// importiert es diese teilweise; beides schuetzt die UID.
pub(crate) fn map_calendar_to_feed_budgeted(
    calendar: &icalendar::Calendar,
    member_name: &str,
    filter_mode: &str,
    window_start: chrono::DateTime<chrono_tz::Tz>,
    window_end: chrono::DateTime<chrono_tz::Tz>,
    budget: &MappingBudget,
) -> MappedFeed {
    use icalendar::CalendarComponent;

    struct EventGroup<'a> {
        master: Option<&'a icalendar::Event>,
        overrides: Vec<&'a icalendar::Event>,
    }

    // Pass 1 (Pattern 3, B2): nach UID gruppieren -- Overrides (RECURRENCE-ID)
    // koennen im ICS VOR ihrem Master stehen, Reihenfolge ist nicht garantiert.
    let mut groups: std::collections::HashMap<String, EventGroup<'_>> =
        std::collections::HashMap::new();
    let mut group_order: Vec<String> = Vec::new();
    // D-05/D-17: UIDs, die im Feed stehen, aber uebersprungen werden. Ein Set
    // (sortiert), damit der Persist je UID genau ein UPDATE ausfuehrt (T-06-10).
    let mut protected_uids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();

    // AVL-08/D-16: jede VEVENT-Komponente zaehlt, auch abgesagte/UID-lose --
    // gezaehlt wird vor allen Filtern (siehe `MappedFeed::raw_event_count`).
    let mut raw_event_count: usize = 0;
    // Je UID die Schluessel abgesagter Einzelinstanzen (siehe Pass 1).
    let mut cancelled_instance_keys: std::collections::HashMap<
        String,
        std::collections::HashSet<String>,
    > = std::collections::HashMap::new();

    for component in &calendar.components {
        let CalendarComponent::Event(event) = component else {
            continue;
        };
        raw_event_count += 1;
        if let Some(icalendar::EventStatus::Cancelled) = event.get_status() {
            // Abgesagter Override (STATUS:CANCELLED + RECURRENCE-ID): sagt genau EINE
            // Instanz der Serie ab, oft ohne EXDATE (Exchange/Outlook). Den Schluessel
            // der Original-Instanz merken, damit der Master sie nicht wieder erzeugt.
            // Ein nicht lesbarer RECURRENCE-ID-Wert liefert None -> Serie bleibt
            // unveraendert (belegt statt frei). Ein abgesagter Master (ohne
            // RECURRENCE-ID) bleibt wie bisher einfach verworfen.
            if let (Some(uid), Some(rid)) = (event.get_uid(), event.get_recurrence_id()) {
                cancelled_instance_keys
                    .entry(uid.to_string())
                    .or_default()
                    .insert(crate::recurrence::occurrence_key(
                        uid,
                        &format_berlin_pseudo_utc(crate::recurrence::cal_dt_to_berlin(
                            &to_calendar_dt_lossy(rid),
                        )),
                    ));
            }
            continue;
        }
        let Some(uid) = event.get_uid() else {
            // D-17: ohne UID gibt es nichts zu schuetzen -- nur loggen.
            log::warn!("Feed-VEVENT ohne UID ignoriert");
            continue;
        };
        let uid = uid.to_string();
        if !groups.contains_key(&uid) {
            group_order.push(uid.clone());
        }
        let group = groups.entry(uid.clone()).or_insert_with(|| EventGroup {
            master: None,
            overrides: Vec::new(),
        });
        // D-17: Override ist, wer die RECURRENCE-ID-PROPERTY traegt -- nicht, wessen
        // Wert sich parsen laesst. `get_recurrence_id()` liefert bei einem
        // unparsebaren Wert None; dann wuerde das VEVENT als Master gelten und den
        // echten Master ueberschreiben. So erreichen defekte Overrides die
        // None-Zweige weiter unten, die die UID schuetzen.
        if event.properties().get("RECURRENCE-ID").is_some() {
            group.overrides.push(event);
        } else if group.master.is_none() {
            group.master = Some(event);
        } else {
            // Zweites VEVENT mit gleicher UID und ohne RECURRENCE-ID: der erste
            // Master bleibt, die UID gilt im Zweifel als belegt.
            log::warn!("Feed enthaelt mehrere Master-VEVENTs fuer UID {uid} -- UID geschuetzt");
            protected_uids.insert(uid);
        }
    }

    let mut occurrences: Vec<FeedOccurrence> = Vec::new();
    // D-10: waehrend Pass 2 enthaelt `warnings` nur Serien-Warnungen (begrenzt
    // ueber `push_series_warning`); feed-weite Zeilen folgen erst danach.
    let mut warnings: Vec<String> = Vec::new();
    let mut dropped_warnings: usize = 0;
    // D-04: Anzahl reparierter Enden, nur fuer tatsaechlich aufgenommene Okkurrenzen.
    let mut repaired_ends: usize = 0;
    // D-10: gemeinsame Frist und Obergrenze fuer das gesamte Feed-Mapping. Die
    // Frist erreicht die Serienschleife nur ueber `min(Serienfrist, Feedfrist)`
    // im ExpansionBudget (dort nach jedem Treffer geprueft); zwischen den
    // Gruppen prueft die Schleife selbst. Ueberhang: ein Iteratorschritt oder
    // eine Nicht-Serien-Gruppe, unabhaengig von der Trefferdichte.
    let feed_deadline = std::time::Instant::now() + budget.feed_time;
    let feed_cap = budget.max_feed_occurrences;
    let mut feed_budget_hit = false;
    // B-WR-01: mindestens eine Serie endete mit `Expansion::BudgetExceeded`.
    let mut series_budget_exceeded = false;

    // Pass 2: pro UID-Gruppe verarbeiten.
    for uid in &group_order {
        if occurrences.len() >= feed_cap || std::time::Instant::now() >= feed_deadline {
            feed_budget_hit = true;
            break;
        }
        let group = groups
            .get(uid)
            .expect("Gruppe existiert für jede UID aus group_order");

        let Some(master) = group.master else {
            // Override(s) ohne zugehoerigen Master -- je Standalone-Eintrag
            // (D-05-Leitmotiv: Belegt-Zeiten muessen exakt stimmen).
            for &over in &group.overrides {
                if occurrences.len() >= feed_cap {
                    feed_budget_hit = true;
                    break;
                }
                if let Some((occ, own_all_day, repaired)) =
                    build_override_occurrence(uid, over, member_name)
                {
                    // AVL-04/D-14: dieselbe Ueberlappungsregel wie im Serienpfad;
                    // ein vor dem Fenster beendeter Override wird bewusst NICHT
                    // geschuetzt (wie vergangene Einzeltermine, D-17).
                    if occ.end <= window_start {
                        continue;
                    }
                    let pushed = push_occurrence(
                        &mut occurrences,
                        filter_mode,
                        occurrence_from_series(occ, own_all_day),
                    );
                    if pushed && repaired {
                        repaired_ends += 1;
                    }
                } else {
                    // D-17: unbrauchbarer Override (kein DTSTART/RECURRENCE-ID
                    // oder jenseits Jahr 9999) -- UID schuetzen, im Zweifel
                    // belegt statt frei.
                    log::warn!(
                        "Feed-Override von {} unbrauchbar (RECURRENCE-ID/DTSTART) -- UID geschuetzt",
                        uid
                    );
                    protected_uids.insert(uid.clone());
                }
            }
            continue;
        };

        let has_rrule = master.property_value("RRULE").is_some();
        let has_rdate = master.multi_properties().get("RDATE").is_some();

        if !has_rrule && !has_rdate {
            // Bestehender Einzeltermin-Pfad.
            if let Some((occ, repaired)) =
                build_single_occurrence(master, member_name, window_start)
            {
                let pushed = push_occurrence(&mut occurrences, filter_mode, occ);
                if pushed && repaired {
                    repaired_ends += 1;
                }
            } else if master.get_start().is_none() {
                // D-17: NUR fehlendes DTSTART ist ein Schutzfall. `None` aus
                // build_single_occurrence heisst sonst vollstaendig vor dem Cutoff (Ende davor) oder
                // jenseits Jahr 9999 -- diese bewusst NICHT schuetzen, sonst
                // blieben vergangene Blocker ewig stehen.
                log::warn!("Feed-Termin {} ohne DTSTART -- UID geschuetzt", uid);
                protected_uids.insert(uid.clone());
            }
            continue;
        }

        // Serien-Pfad (RRULE ODER RDATE, B13).
        let Some(dtstart_dpt) = master.get_start() else {
            // D-17: Serie ohne DTSTART nicht expandierbar -- UID schuetzen.
            log::warn!("Feed-Serie {} ohne DTSTART -- UID geschuetzt", uid);
            protected_uids.insert(uid.clone());
            continue;
        };
        let all_day = matches!(dtstart_dpt, icalendar::DatePerhapsTime::Date(_));
        let dtstart_cal = to_calendar_dt_lossy(dtstart_dpt);
        let default_tzid = match &dtstart_cal {
            icalendar::CalendarDateTime::WithTimezone { tzid, .. } => Some(tzid.as_str()),
            _ => None,
        };
        let dtstart_berlin = crate::recurrence::cal_dt_to_berlin(&dtstart_cal);
        // HI-01: der RRULE-Anker MUSS seine Quellzone behalten -- RFC 5545
        // §3.8.5.3 berechnet das Recurrence-Set in der DTSTART-Zone. Derselbe
        // Zeitpunkt wie `dtstart_berlin`, nur mit der Zone des Feeds. Alles
        // Weitere (Dauer, Fensterlogik, Ausgabe) bleibt Berlin -- `expand`
        // dreht die Ergebnis-Okkurrenzen ohnehin zurueck.
        let dtstart_anchor = crate::recurrence::cal_dt_in_source_zone(&dtstart_cal);
        if start_beyond_max(dtstart_berlin) {
            // Keine Instanz kann im Fenster liegen (Starts >= DTSTART).
            log::warn!(
                "Feed-Serie {} startet jenseits von Jahr 9999 -- uebersprungen",
                uid
            );
            continue;
        }
        let ComputedEnd {
            end: mut master_end_berlin,
            repaired: mut series_repaired,
        } = compute_end_berlin(master, dtstart_berlin, all_day);
        // Schicht (a), einmal pro Serie: Instanz-Starts reichen bis `window_end`,
        // Instanz-Ende = Start + Spanne. Wuerde das Ende einer solchen Instanz
        // hinter Jahr 9999 liegen (oder chronos Bereich sprengen), gilt fuer die
        // ganze Serie die Fallback-Spanne. Begrenzt damit auch den Lookback.
        let span_too_long = window_end
            .checked_add_signed(master_end_berlin - dtstart_berlin)
            .is_none_or(|latest_end| latest_end.year() > MAX_YEAR);
        if span_too_long {
            master_end_berlin = fallback_end(dtstart_berlin, all_day).0;
            series_repaired = true;
        }
        // AVL-07: Spanne einmal pro Serie aus dem jahr-geprueften Master-Ende
        // (Schicht a), nie aus dem rohen ComputedEnd. Ganztaegig in Kalendertagen
        // (DST-Tage haben 23/25 h), timed als exakte Dauer.
        let span = if all_day {
            let days =
                (master_end_berlin.date_naive() - dtstart_berlin.date_naive()).num_days() + 1;
            crate::recurrence::SeriesSpan::AllDayDays(u32::try_from(days.max(1)).unwrap_or(1))
        } else {
            crate::recurrence::SeriesSpan::Exact(master_end_berlin - dtstart_berlin)
        };
        // AVL-04/D-14: Instanzen, die VOR `window_start` beginnen und danach
        // enden, zaehlen. Der Scan beginnt deshalb um die Serienspanne frueher
        // (ganztaegig +1 Tag Reserve gegen 23/25-h-DST-Tage und eine
        // `window_start` spaet am Tag). Ueberlauf -> kein Lookback (Pitfall 9).
        // Trade-off: Vorfenster-Instanzen zaehlen gegen INSTANCE_CAP und das
        // Iterationsbudget; das kann eine Serie nur frueher begrenzen bzw.
        // blockieren lassen -- die sichere Richtung. Die Spanne stammt aus dem
        // jahr-geprueften Master-Ende (Schicht a), ein absurdes DTEND ist hier
        // schon die Fallback-Spanne.
        let lookback = match span {
            crate::recurrence::SeriesSpan::Exact(d) => d,
            crate::recurrence::SeriesSpan::AllDayDays(n) => {
                chrono::Duration::days(i64::from(n) + 1)
            }
        };
        let scan_start = window_start
            .checked_sub_signed(lookback)
            .unwrap_or(window_start);
        let summary = resolve_title(master, member_name);

        // D-10: mehr als `max_rdate_exdate_values` Werte je Property -> Serie
        // uebersprungen (Budget-Warnung), UID geschuetzt (D-05).
        let (Some(exdates), Some(rdates)) = (
            crate::recurrence::extract_multi_datetimes_capped(
                master,
                "EXDATE",
                default_tzid,
                all_day,
                budget.max_rdate_exdate_values,
            ),
            crate::recurrence::extract_multi_datetimes_capped(
                master,
                "RDATE",
                default_tzid,
                all_day,
                budget.max_rdate_exdate_values,
            ),
        ) else {
            log::warn!("Feed-Serie (UID {uid}) uebersprungen: zu viele RDATE/EXDATE-Werte");
            push_series_warning(
                &mut warnings,
                &mut dropped_warnings,
                uid,
                skip_warning_budget(&summary),
            );
            protected_uids.insert(uid.clone());
            continue;
        };

        let (dates, outcome) = if has_rrule {
            let rrule_value = master
                .property_value("RRULE")
                .expect("has_rrule wurde gerade geprüft");
            match crate::recurrence::build_rruleset(dtstart_anchor, rrule_value, &exdates, &rdates)
            {
                Ok(set) => {
                    // D-08: eigene Frist pro Serie; D-10: nie hinter der Feed-Frist.
                    let series_budget = crate::recurrence::ExpansionBudget {
                        max_iterations: budget.max_series_iterations,
                        deadline: (std::time::Instant::now() + budget.series_time)
                            .min(feed_deadline),
                    };
                    crate::recurrence::expand_budgeted(set, scan_start, window_end, &series_budget)
                }
                Err(e) => {
                    // Der Text der rrule-Crate zitiert den Rohwert aus dem Feed.
                    let kind = match e {
                        crate::recurrence::SeriesError::Rrule(_) => "Wiederholungsregel ungültig",
                        crate::recurrence::SeriesError::UnsupportedFrequency(_) => {
                            "Wiederholungsfrequenz nicht unterstützt"
                        }
                    };
                    log::warn!("Feed-Serie (UID {uid}) uebersprungen: {kind}");
                    push_series_warning(
                        &mut warnings,
                        &mut dropped_warnings,
                        uid,
                        skip_warning_unsupported(&summary),
                    );
                    // D-05: die UID steht weiter im Feed -- ihre bereits
                    // importierten Blocker duerfen nicht frei werden.
                    protected_uids.insert(uid.clone());
                    continue;
                }
            }
        } else {
            // RDATE-only-Serien sind endlich; ihre Werteanzahl ist oben durch
            // `max_rdate_exdate_values` begrenzt (D-10), die Filterung linear.
            let (dates, limited) = crate::recurrence::expand_rdate_only(
                dtstart_berlin,
                &rdates,
                &exdates,
                scan_start,
                window_end,
            );
            let outcome = if limited {
                crate::recurrence::Expansion::CapReached
            } else {
                crate::recurrence::Expansion::Complete
            };
            (dates, outcome)
        };

        match outcome {
            crate::recurrence::Expansion::Complete => {}
            crate::recurrence::Expansion::CapReached => {
                push_series_warning(
                    &mut warnings,
                    &mut dropped_warnings,
                    uid,
                    format!("Serie '{}' auf 365 Termine begrenzt", summary),
                );
            }
            crate::recurrence::Expansion::BudgetExceeded => {
                // D-09: in jedem Fall UID schuetzen -- ob nichts oder nur ein Teil
                // der Serie importiert wird, die alten Blocker duerfen nicht frei
                // werden.
                protected_uids.insert(uid.clone());
                series_budget_exceeded = true;
                // D-10: war es die Feed-Frist (nicht die Serienfrist), gilt das
                // Feed-Budget als erschoepft -- der Persist loescht dann nichts.
                if std::time::Instant::now() >= feed_deadline {
                    feed_budget_hit = true;
                }
                if dates.is_empty() {
                    log::warn!(
                        "Feed-Serie (UID {uid}) uebersprungen: Berechnungsbudget erschoepft"
                    );
                    push_series_warning(
                        &mut warnings,
                        &mut dropped_warnings,
                        uid,
                        skip_warning_budget(&summary),
                    );
                    continue;
                }
                log::warn!(
                    "Feed-Serie (UID {uid}) nur teilweise importiert: Berechnungsbudget erschoepft"
                );
                push_series_warning(
                    &mut warnings,
                    &mut dropped_warnings,
                    uid,
                    partial_warning_budget(&summary),
                );
            }
        }

        // Schicht (b): jede Instanz einzeln gegen Jahr 9999 kappen.
        // D-04/AVL-04: gekappte Instanzen und reparierte Overrides werden ueber
        // ihren Schluessel gemerkt und erst NACH dem Ueberlappungsfilter fuer die
        // tatsaechlich aufgenommenen Okkurrenzen gezaehlt (Vorfenster-Instanzen
        // des Lookbacks fallen sonst aus dem Fenster und wuerden mitzaehlen).
        let mut capped_keys: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut master_occurrences: Vec<crate::recurrence::Occurrence> = dates
            .into_iter()
            .map(|start| {
                let occ =
                    crate::recurrence::master_occurrence_span(uid, start, span, summary.clone());
                let (occ, capped) = cap_instance_end(occ, all_day);
                if capped {
                    capped_keys.insert(occ.key.clone());
                }
                occ
            })
            .collect();
        // Abgesagte Einzelinstanzen (STATUS:CANCELLED-Override) entfernen -- gilt
        // fuer RRULE- und RDATE-only-Serien gleichermassen. VOR `merge_overrides`:
        // ein lebender Override gleichen Schluessels haengt sich danach als
        // Standalone wieder an.
        if let Some(cancelled) = cancelled_instance_keys.get(uid) {
            master_occurrences.retain(|occ| !cancelled.contains(&occ.key));
        }

        let mut override_repaired: std::collections::HashMap<String, bool> =
            std::collections::HashMap::new();
        // Eigenes all_day je Override (DTSTART als DATE oder DATE-TIME): die Zeiten
        // des Overrides sind aus DIESER Eigenschaft berechnet, nicht aus der des
        // Masters (wie im masterlosen Standalone-Pfad).
        let mut override_all_day: std::collections::HashMap<String, bool> =
            std::collections::HashMap::new();
        let override_occurrences: Vec<crate::recurrence::Occurrence> = group
            .overrides
            .iter()
            .filter_map(|&over| {
                let built = build_override_occurrence(uid, over, member_name);
                if built.is_none() {
                    // D-17: Override ohne verwertbares RECURRENCE-ID/DTSTART --
                    // die Master-UID schuetzen; die uebrigen Instanzen laufen weiter.
                    log::warn!(
                        "Feed-Override von {} unbrauchbar (RECURRENCE-ID/DTSTART) -- UID geschuetzt",
                        uid
                    );
                    protected_uids.insert(uid.clone());
                }
                built
            })
            .map(|(occ, own_all_day, repaired)| {
                override_repaired.insert(occ.key.clone(), repaired);
                override_all_day.insert(occ.key.clone(), own_all_day);
                occ
            })
            .collect();

        // AVL-04/D-14: Ueberlappungsregel NACH dem Merge. Wuerde sie vorher auf
        // die Overrides wirken, bliebe die ersetzte Original-Instanz eines aus
        // dem Fenster verschobenen Overrides stehen und kaeme zurueck.
        let merged: Vec<crate::recurrence::Occurrence> =
            crate::recurrence::merge_overrides(master_occurrences, override_occurrences)
                .into_iter()
                .filter(|occ| occ.end > window_start)
                .collect();
        let mut emitted_any = false;
        let mut occurrence_repairs: usize = 0;
        for occ in merged {
            if occurrences.len() >= feed_cap {
                feed_budget_hit = true;
                break;
            }
            // Ein Override ersetzt die Instanz gleichen Schluessels; in `merged`
            // steht nur eines von beiden, also entscheidet der Override.
            let repaired_here = override_repaired
                .get(&occ.key)
                .copied()
                .unwrap_or_else(|| capped_keys.contains(&occ.key));
            // Dasselbe gilt fuer all_day: ein Override traegt sein eigenes Flag
            // (bestimmt auch den all_day-Filter und die 24-h-Regel in
            // `push_occurrence`), nur Master-Instanzen erben das der Serie.
            let occ_all_day = override_all_day.get(&occ.key).copied().unwrap_or(all_day);
            if push_occurrence(
                &mut occurrences,
                filter_mode,
                occurrence_from_series(occ, occ_all_day),
            ) {
                emitted_any = true;
                occurrence_repairs += usize::from(repaired_here);
            }
        }
        // Serien-Reparatur zaehlt einmal pro Serie, nur wenn die Serie etwas liefert.
        if emitted_any {
            repaired_ends += usize::from(series_repaired) + occurrence_repairs;
        }
    }

    // D-10: Sammelzeile fuer die unterdrueckten Serien-Warnungen; die feed-weiten
    // Zeilen darunter (D-04, Feed-Limit) zaehlen nie gegen die Obergrenze.
    if dropped_warnings > 0 {
        warnings.push(format!(
            "\u{2026} und {dropped_warnings} weitere Hinweise zu diesem Feed (Details im Protokoll)"
        ));
    }

    if repaired_ends == 1 {
        warnings.push("1 Termin mit ungültiger Endzeit korrigiert".to_string());
    } else if repaired_ends > 1 {
        warnings.push(format!(
            "{repaired_ends} Termine mit ungültiger Endzeit korrigiert"
        ));
    }

    // D-10: feed-weite Zeile, einmal, nach allen Serien-Warnungen.
    if feed_budget_hit {
        log::warn!(
            "Feed-Budget erschoepft ({} Okkurrenzen) -- weitere Gruppen uebersprungen",
            occurrences.len()
        );
        warnings.push(feed_limit_warning());
    }

    MappedFeed {
        occurrences,
        warnings,
        protected_uids: protected_uids.into_iter().collect(),
        feed_budget_hit,
        raw_event_count,
        incomplete_budget: feed_budget_hit || series_budget_exceeded,
    }
}

/// Test-Huelle um [`map_calendar_to_feed`] (Legacy-Signatur). Die Produktion
/// ruft `map_calendar_to_feed` ueber `ingest_feed_body`; als Nicht-Test-Code
/// waere diese Funktion tot und `cargo clippy -D warnings` brach den Commit.
#[cfg(test)]
fn map_calendar_to_occurrences(
    calendar: &icalendar::Calendar,
    member_name: &str,
    filter_mode: &str,
    window_start: chrono::DateTime<chrono_tz::Tz>,
    window_end: chrono::DateTime<chrono_tz::Tz>,
) -> (Vec<FeedOccurrence>, Vec<String>) {
    let mapped = map_calendar_to_feed(calendar, member_name, filter_mode, window_start, window_end);
    (mapped.occurrences, mapped.warnings)
}

/// Roh-Ergebnis eines Feed-Fetches, das `ingest_feed_body` verarbeitet.
pub(crate) struct FetchedFeed {
    pub(crate) body: String,
    pub(crate) etag: Option<String>,
    pub(crate) last_modified: Option<String>,
}

/// HTTP-freie zweite Haelfte des Feed-Syncs: ICS-Parse -> bewachtes Mapping ->
/// bewachter Persist -> member_feeds-UPDATE. `sync_member_feed_inner` holt nur
/// noch (Fetch, 304, Status, Header) und uebergibt hierher -- dadurch ist die
/// Uebergabe `MappedFeed.protected_uids` -> `PersistGuards` testbar
/// (`persist_protected_ingest_seam_keeps_skipped_series`). Fenster werden
/// injiziert; Tests nutzen feste Fenster, nie `Utc::now()`.
pub(crate) async fn ingest_feed_body(
    db: &sqlx::SqlitePool,
    feed: &FeedRow,
    fetched: FetchedFeed,
    window_start: chrono::DateTime<chrono_tz::Tz>,
    window_end: chrono::DateTime<chrono_tz::Tz>,
    budget: &MappingBudget,
) -> std::result::Result<(usize, Vec<String>), String> {
    use icalendar::Calendar;

    // Parse ICS (SEC-02: Tiefen-/Groessen-Vorpruefung, Parse in spawn_blocking).
    // Ein abgelehnter Body verhaelt sich wie ein Parse-Fehler (D-11): Err, die
    // bestehenden Blocker dieses Feeds bleiben unveraendert.
    let calendar: Calendar = crate::ics_guard::parse_calendar_guarded(
        fetched.body,
        crate::caldav::client::MAX_HTTP_BODY_BYTES,
    )
    .await
    .map_err(|reason| {
        // Nur die Fehlerart: hinter dem `:` steht Text aus dem Feed.
        let kind = reason.split(':').next().unwrap_or_default();
        log::warn!("Feed {}: ICS abgelehnt: {kind}", feed.id);
        "Ungültiges ICS-Format".to_string()
    })?;

    // D-18: ein Panic im Mapping bricht nur DIESEN Feed ab (Err), nicht den Sync-Lauf.
    let mapped = guard_mapping(|| {
        map_calendar_to_feed_budgeted(
            &calendar,
            &feed.member_name,
            &feed.filter_mode,
            window_start,
            window_end,
            budget,
        )
    })
    .inspect_err(|_| log::error!("Feed {}: Verarbeitung nach Panic abgebrochen", feed.id))?;

    // Generation-Token fuer diesen Sync-Lauf -- traegt jede upserted Zeile
    // (last_seen_sync) und ist die Grundlage sowohl fuer das Generation-Delete
    // (FEED-04) als auch fuer den ersatz-gedeckten Legacy-Cleanup (Runde 4).
    let sync_generation = uuid::Uuid::new_v4().to_string();
    // Alle Felder explizit (kein `..Default::default()`): ein spaeter ergaenztes
    // Feld ist hier ein Compile-Fehler, bis es verdrahtet ist.
    let guards = PersistGuards {
        protected_uids: &mapped.protected_uids,
        skip_generation_delete: mapped.feed_budget_hit,
        // D-16: roh leer = null VEVENTs, NICHT "null Okkurrenzen nach Filter".
        raw_empty: mapped.raw_event_count == 0,
    };
    let outcome = persist_feed_occurrences_guarded(
        db,
        feed.member_id,
        feed.id,
        &mapped.occurrences,
        &sync_generation,
        &guards,
    )
    .await?;
    let upsert_count = outcome.upsert_count;

    // Update member_feeds row: last_synced_at, event_count, last_error = NULL,
    // etag/last_modified (FEED-11/D-04). WHERE id = ? statt des fruegeren
    // fragilen URL-Matches (member_id, url) -- die id ist jetzt ueberall ueber
    // FeedRow.id verfuegbar.
    //
    // B-WR-01: nach einem durch das Berechnungsbudget (Wallclock) gekuerzten
    // Mapping KEINE Validatoren speichern -- sonst beantwortet der Server den
    // naechsten Sync mit 304, der Teilimport samt Warnung bliebe bis zu
    // CONDITIONAL_GET_MAX_AGE_DAYS eingefroren. Ohne etag/last_modified geht der
    // naechste Sync ohne Conditional-GET-Header raus und expandiert neu.
    // `last_full_fetch_at` bleibt wie bisher.
    let (etag, last_modified) = if mapped.incomplete_budget {
        (None, None)
    } else {
        (fetched.etag.clone(), fetched.last_modified.clone())
    };
    // D-19: `feed` wurde VOR dem HTTP-Abruf geladen. Wurde seither der Filter
    // geaendert oder das Mitglied umbenannt, gehoeren die Validatoren zum alten
    // Zustand und duerfen den Reset nicht ueberschreiben -- sonst antwortet der
    // Server mit 304 und die Aenderung wirkt bis zu
    // CONDITIONAL_GET_MAX_AGE_DAYS nicht. Pruefung und Schreiben sind EIN
    // Statement, es gibt kein Zeitfenster dazwischen. Beide Sync-Einstiege
    // (`sync_all_feeds`, `sync_single_member_feed`) schreiben nur hier.
    sqlx::query(
        "UPDATE member_feeds SET last_synced_at = datetime('now'), last_full_fetch_at = datetime('now'), event_count = ?1, last_error = NULL, \
         etag = CASE WHEN filter_mode = ?2 \
             AND (SELECT name FROM members WHERE members.id = member_feeds.member_id) = ?3 \
             THEN ?4 ELSE NULL END, \
         last_modified = CASE WHEN filter_mode = ?2 \
             AND (SELECT name FROM members WHERE members.id = member_feeds.member_id) = ?3 \
             THEN ?5 ELSE NULL END \
         WHERE id = ?6"
    )
    .bind(upsert_count as i64)
    .bind(&feed.filter_mode)
    .bind(&feed.member_name)
    .bind(&etag)
    .bind(&last_modified)
    .bind(feed.id)
    .execute(db)
    .await
    .map_err(|e| format!("DB-Fehler beim Aktualisieren von member_feeds: {}", e))?;

    // D-11: feed-weite Zeile NACH den Serien-Warnungen (wie die Feed-Limit-Zeile).
    let mut warnings = mapped.warnings;
    if let Some(n) = outcome.kept_empty {
        warnings.push(empty_feed_warning(n));
    }

    Ok((upsert_count, warnings))
}

pub(crate) async fn sync_member_feed_inner(
    db: &sqlx::SqlitePool,
    feed: &FeedRow,
) -> std::result::Result<(usize, Vec<String>), String> {
    use chrono::Utc;

    // Normalize webcal:// → https://
    let normalized_url = normalize_feed_url(&feed.url);

    // FEED-03/05: SSRF-gepinnter Fetch mit Per-Hop-Re-Validierung, Timeout +
    // einmaligem Retry -- ersetzt die fruehere Kombination aus separater
    // Host-Validierung + wiederverwendetem Redirect-Client + client.get
    // (Abschluss FEED-03/FEED-05, zweite Call-Site in feeds.rs). FEED-11/D-04:
    // gespeicherte ETag/Last-Modified-Werte werden als Conditional-GET-Header
    // mitgeschickt.
    // HI-02 A: der gespeicherte Conditional-GET-Zustand wird nach
    // CONDITIONAL_GET_MAX_AGE_DAYS verworfen, sonst friert ein inhaltlich
    // stabiler Feed das rollende Expansionsfenster dauerhaft ein.
    // Zeitbasis-Ausnahme (D-07): HTTP-Alter des Conditional-GET-Zustands, echtes UTC gewollt, weil es nur gegen `last_full_fetch_at` (SQLite `datetime('now')` = echtes UTC) verglichen wird, nicht gegen Berlin-Spalten.
    let response = crate::net_safety::fetch_feed_pinned(
        &normalized_url,
        conditional_headers_for(feed, Utc::now()),
    )
    .await?;

    // FEED-11/D-04: 304 ist KEIN 0-Events-Fall (Open Question 3) -- kein
    // Parse, kein Upsert, kein Delete, kein Zero-Events-Guard. Nur
    // last_synced_at wird angefasst; die gespeicherten etag/last_modified-
    // Werte bleiben unveraendert (der Server hat ja bestaetigt, dass sie noch
    // aktuell sind).
    if response.status() == reqwest::StatusCode::NOT_MODIFIED {
        // Bewusst INFO, nicht DEBUG: ob der Conditional GET greift, war bis
        // hierher im Betrieb voellig unbeobachtbar -- der Zweig loggte nichts,
        // und ein 304 sieht in der UI wie ein Sync ohne Aenderungen aus. Genau
        // deshalb blieb CR-01 (304 wurde als Redirect fehlklassifiziert und
        // endete in einem harten Fehler) so lange unentdeckt. Diese Zeile ist
        // die Abnahmebedingung von FEED-11/D-04.
        log::info!(
            "Feed {} unveraendert (HTTP 304) -- nur last_synced_at aktualisiert, Blocker bleiben unangetastet",
            feed.id
        );
        handle_not_modified(db, feed.id).await?;
        return Ok((0, vec![]));
    }

    if !response.status().is_success() {
        return Err(format!(
            "Feed-Server antwortete mit Fehler: {}",
            response.status()
        ));
    }

    // Response-Header VOR dem body-Konsum sichern (read_body_capped nimmt die
    // Response als Wert) -- fehlt ein Header, wird spaeter explizit NULL
    // gesetzt (sonst wuerde ein Server, der ETags abschafft, hier ewig einen
    // alten Wert weiterschleppen).
    let new_etag = response
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let new_last_modified = response
        .headers()
        .get("last-modified")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    let body = crate::caldav::client::read_body_capped(
        response,
        crate::caldav::client::MAX_HTTP_BODY_BYTES,
    )
    .await?;

    // D-02: rollendes Fenster fuer die RRULE/RDATE-Expansion -- untere Grenze
    // deckt sich mit dem bestehenden 7-Tage-Cutoff des Einzeltermin-Pfads.
    let now_berlin = Utc::now().with_timezone(&chrono_tz::Europe::Berlin);
    let window_start = now_berlin - chrono::Duration::days(7);
    let window_end = now_berlin
        .checked_add_months(chrono::Months::new(12))
        .unwrap_or_else(|| now_berlin + chrono::Duration::days(366));

    // Alles ab hier (Parse, bewachtes Mapping, bewachter Persist, member_feeds-
    // UPDATE) laeuft HTTP-frei in der Testnaht der zweiten Sync-Haelfte.
    let fetched = FetchedFeed {
        body,
        etag: new_etag,
        last_modified: new_last_modified,
    };
    ingest_feed_body(
        db,
        feed,
        fetched,
        window_start,
        window_end,
        &MappingBudget::production(),
    )
    .await
}

/// FEED-11/D-04: 304-Handling-Pfad, extrahiert als eigener Helper fuer
/// Testbarkeit ohne HTTP-Mock. Ruehrt AUSSCHLIESSLICH `last_synced_at` und
/// `last_error` (wird geleert) an --
/// keine Blocker-Zeile, kein Generation-Delete, kein etag/last_modified
/// (die gespeicherten Werte bleiben gueltig, der Server hat sie ja bestaetigt).
///
/// HI-02 A: `last_full_fetch_at` darf hier NIEMALS angefasst werden. Sonst
/// setzt jeder 304 die Uhr zurueck, an der die Alters-Invalidierung misst, und
/// der Conditional-GET-Zustand veraltet nie -- das Expansionsfenster friert
/// dauerhaft ein. Genau diesen Fehler hatte die erste Fassung des Fixes.
/// Abgesichert durch `age_check_survives_a_304_round_trip`.
async fn handle_not_modified(
    pool: &sqlx::SqlitePool,
    feed_id: i64,
) -> std::result::Result<(), String> {
    // `last_error = NULL`: ein 304 beweist, dass der Server den Feed wieder
    // ausliefert -- ein frueherer Fehler (Timeout, 5xx) darf nicht neben dem
    // frischen `last_synced_at` stehen bleiben. `last_full_fetch_at` bleibt tabu.
    sqlx::query(
        "UPDATE member_feeds SET last_synced_at = datetime('now'), last_error = NULL WHERE id = ?",
    )
    .bind(feed_id)
    .execute(pool)
    .await
    .map_err(|e| format!("DB-Fehler beim Aktualisieren von member_feeds (304): {}", e))?;
    Ok(())
}

/// Persist one sync run's parsed occurrences for a single feed (FEED-01/04).
///
/// Upsert-Konfliktziel ist `(feed_id, feed_uid)` statt des fruegeren
/// `(member_id, feed_uid)` -- Voraussetzung fuer FEED-01 (Multi-Feed-Mitglieder
/// behalten die Blocker BEIDER Feeds nach sequenziellen Syncs) und fuer die
/// RRULE-Expansion (Plan 03-05), deren synthetische Okkurrenz-Keys sonst ueber
/// zwei Feeds desselben Mitglieds kollidieren wuerden.
///
/// Loesch-Strategie (ersetzt den in Runde 4 gestrichenen Multi-Feed-Reset,
/// siehe 03-01-PLAN.md Objective):
/// 1. Generation-Delete (FEED-04): loescht NUR Zeilen DIESES Feeds, deren
///    `last_seen_sync` nicht der aktuellen Generation entspricht -- drei
///    gebundene Variablen, kein Placeholder-Bau, kein SQLite-999-Limit,
///    egal wie gross der Feed ist (loest zugleich Pitfall 4 / FEED-01+04 als
///    EIN Query statt zwei Patches).
/// 2. Ersatz-gedeckter Legacy-Cleanup: loescht Legacy-Zeilen
///    (`feed_id IS NULL`) dieses Mitglieds NUR, wenn im selben Lauf eine
///    frische Zeile mit identischem `(member_id, feed_uid)` NACHWEISLICH
///    geschrieben wurde (die Subquery liefert exakt die in DIESEM Lauf
///    geschriebenen UIDs). Begruendung: (1) gelöscht wird ausschliesslich, was
///    BEWIESEN ersetzt wurde -- immun gegen 404/Offline/SSRF-Block/0-Events/
///    7-Tage-Cutoff/filter_mode; (2) ein pauschaler NULL-Sweep (fruehere
///    Runde-2-Fehlform) bleibt VERBOTEN -- er haette bei einem 0-Events-Glitch
///    den kompletten konservierten Bestand vernichtet; (3) Legacy-Zeilen,
///    deren UID nie wieder auftaucht, bleiben DAUERHAFT (safe-side, "im
///    Zweifel belegt") -- dieser Code verspricht keinen Cleanup dafuer; (4)
///    ABHAENGIGKEITS-INVARIANTE: der frische INSERT neben der Legacy-NULL-
///    Zeile setzt den Migrations-Drop des NICHT-partiellen Alt-Index
///    `idx_blockers_member_feed_uid` voraus -- ohne den Drop gaebe es statt
///    "Ersatz" nur einen UNIQUE-Fehler; (5) TRANSAKTIONS-EHRLICHKEIT: bis
///    Plan 03-06 (Wave 4) eine sqlx-Transaktion um diese Funktion legt, laeuft
///    Upsert -> Legacy-Delete UNGESCHUETZT -- ein Absturz dazwischen
///    hinterlaesst ein temporaeres Duplikat (Legacy-NULL-Zeile + frische Zeile
///    gleicher UID); das ist KEIN Verlust, der naechste erfolgreiche Lauf
///    raeumt die Legacy-Zeile ersatz-gedeckt ab (geprueft, unkritisch --
///    dokumentiert).
///
/// INVARIANTE (verengt gegenueber einer frueheren, zu weiten Fassung):
/// "loescht `feed_id IS NULL`-Zeilen ausschliesslich ersatz-gedeckt" -- NICHT
/// "kein Sync-Pfad fasst NULL-Zeilen an" (der member-scoped Orphan-Sweep in
/// `sync_all_feeds_inner` ist die dokumentierte Ausnahme fuer Mitglieder ohne
/// jede member_feeds-Zeile).
///
/// TRANSAKTIONAL (FEED-11/D-04, Plan 03-06): Upsert-Loop, Zero-Events-Guard-
/// Pruefung, Generation-Delete UND ersatz-gedeckter Legacy-Cleanup laufen
/// gemeinsam ueber `&mut *tx` -- entweder committen alle zusammen oder KEINER
/// (Drop ohne Commit rollt automatisch zurueck). Ein Fehler mitten im Ablauf
/// (z.B. ein bereits erfolgreich upserteter Occurrence, gefolgt von einem
/// scheiternden) hinterlaesst damit garantiert keinen Teilzustand mehr --
/// die vormals dokumentierte Luecke ("bis Plan 03-06 eine Transaktion legt,
/// laeuft Upsert -> Legacy-Delete ungeschuetzt") ist damit geschlossen.
///
/// D-05/D-06 (`guards.protected_uids`): UIDs, die das Mapping ueberspringen
/// musste, obwohl sie im Feed stehen, werden in der Transaktion VOR dem
/// Generation-Delete mit der aktuellen Generation gestempelt -- ihre bereits
/// importierten Blocker ueberleben. UIDs, die aus dem Feed verschwunden sind,
/// bleiben ungestempelt und fallen im normalen Generation-Delete.
pub(crate) async fn persist_feed_occurrences_guarded(
    pool: &sqlx::SqlitePool,
    member_id: i64,
    feed_id: i64,
    occurrences: &[FeedOccurrence],
    sync_generation: &str,
    guards: &PersistGuards<'_>,
) -> std::result::Result<PersistOutcome, String> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| format!("DB-Fehler beim Transaktionsstart: {}", e))?;

    let mut upsert_count: usize = 0;

    for occ in occurrences {
        sqlx::query(
            "INSERT INTO blockers \
             (member_id, feed_id, feed_uid, source, title, note, start_at, end_at, all_day, last_seen_sync, created_at) \
             VALUES (?, ?, ?, 'feed', ?, NULL, ?, ?, ?, ?, datetime('now')) \
             ON CONFLICT(feed_id, feed_uid) DO UPDATE SET \
               title=excluded.title, start_at=excluded.start_at, \
               end_at=excluded.end_at, all_day=excluded.all_day, last_seen_sync=excluded.last_seen_sync",
        )
        .bind(member_id)
        .bind(feed_id)
        .bind(&occ.feed_uid)
        .bind(&occ.title)
        .bind(&occ.start_at)
        .bind(&occ.end_at)
        .bind(if occ.all_day { 1i64 } else { 0i64 })
        .bind(sync_generation)
        .execute(&mut *tx)
        .await
        .map_err(|e| {
            let msg = e.to_string();
            if msg.contains("FOREIGN KEY constraint failed") {
                // Der Feed wurde WAEHREND dieses Syncs geloescht (delete_member_feed
                // laeuft bewusst guard-frei, W3-Ruling) -- der ON DELETE CASCADE
                // (FK=ON per sqlx-Default) hat feed_id inzwischen ungueltig
                // gemacht. Dieser Fehlerpfad ist NEU seit FK=ON + feed_id-Bindung;
                // die Kaskade raeumt die Teilergebnisse des gelöschten Feeds
                // selbst auf (kein Datenschaden), der Lauf fuer diesen Feed bricht
                // hier lediglich ab.
                "Feed wurde während des Syncs gelöscht -- der Lauf für diesen Feed wurde abgebrochen (bereits importierte Sperrtermine des Feeds entfernt die aktive Kaskade)".to_string()
            } else {
                format!("DB-Fehler: {}", msg)
            }
        })?;

        upsert_count += 1;
    }

    // D-10: Feed-Budget erschoepft -- das Mapping hat Gruppen ausgelassen, deren
    // UIDs noch im Feed stehen. Nur upserten; kein Schutz-UPDATE, kein
    // Generation-Delete, kein Legacy-Cleanup, damit kein vorhandener Blocker
    // verloren geht.
    // Mehr als MAX_PROTECTED_UIDS Schutz-UIDs verhalten sich genauso (sichere
    // Richtung, vermeidet tausende UPDATEs in einer Schreibtransaktion).
    if guards.skip_generation_delete || guards.protected_uids.len() > MAX_PROTECTED_UIDS {
        log::warn!(
            "Feed {}: Feed-Budget erschoepft oder {} Schutz-UIDs -- Upsert ohne Loeschung (vorhandene Blocker bleiben)",
            feed_id,
            guards.protected_uids.len()
        );
        // AVL-08: Upsert-only-Lauf (Budget/Schutz-Obergrenze) setzt den Hinweis zurueck.
        set_empty_kept_blockers(&mut tx, feed_id, None).await?;
        tx.commit()
            .await
            .map_err(|e| format!("DB-Fehler beim Transaktions-Commit: {}", e))?;
        return Ok(PersistOutcome {
            upsert_count,
            kept_empty: None,
        });
    }

    // D-05/D-06: Schutz-UIDs mit der aktuellen Generation stempeln, bevor der
    // Generation-Delete laeuft. Ausschliesslich gebundene Parameter; Praefix-
    // Vergleich per Funktion statt Muster-Operator, weil UIDs Angreifer-Daten
    // sind: ein Muster-Operator wuerde `%`/`_` als Wildcard lesen und Gross-/
    // Kleinschreibung ignorieren (stempelte fremde UIDs mit). Der `#`-Trenner
    // verhindert, dass `abc` auch `abcd#...` schuetzt.
    for uid in guards.protected_uids {
        sqlx::query(
            "UPDATE blockers SET last_seen_sync = ? \
             WHERE feed_id = ? AND source = 'feed' AND (feed_uid = ? OR instr(feed_uid, ?) = 1)",
        )
        .bind(sync_generation)
        .bind(feed_id)
        .bind(uid)
        .bind(format!("{uid}#"))
        .execute(&mut *tx)
        .await
        .map_err(|e| format!("DB-Fehler beim Schützen übersprungener Serien: {}", e))?;
    }

    let mut kept_empty: Option<i64> = None;

    if occurrences.is_empty() && guards.protected_uids.is_empty() {
        // Zero-Events-Guard (jetzt feed_id-gescoped statt member_id-gescoped):
        // liefert der Feed 0 Events, aber es existieren bereits Feed-Blocker
        // dieses Feeds, ist das vermutlich ein Server-Glitch (leerer Body bei
        // 200 OK) -- Loeschung ueberspringen, um Datenverlust zu vermeiden.
        let existing_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM blockers WHERE feed_id = ? AND source = 'feed'",
        )
        .bind(feed_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| format!("DB-Fehler: {}", e))?;

        if existing_count > 0 {
            log::warn!(
                "Feed {} lieferte 0 Events, aber {} Feed-Blocker existieren -- ueberspringe Loeschung (Schutz vor Datenverlust)",
                feed_id, existing_count
            );
            // Skip deletion entirely -- keep existing blockers safe
        }
        // AVL-08/D-11/D-16: nur ein ROH leerer Feed (null VEVENTs) setzt den
        // Hinweis, und nur mit der Zahl der noch wirksamen Blocker. Ein Feed mit
        // VEVENTs, die der Filter auf null Okkurrenzen reduziert hat, bleibt
        // hinweislos (`kept_empty` None). `end_at` steht als Berlin-Pseudo-UTC in
        // der DB -- gebunden wird `now_berlin_canonical()`, nie SQLite
        // `datetime('now')` (anderes Format, sortiert am selben Tag falsch).
        if guards.raw_empty {
            let effective: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM blockers \
                 WHERE feed_id = ? AND source = 'feed' AND end_at >= ?",
            )
            .bind(feed_id)
            .bind(crate::dateutil::now_berlin_canonical())
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| format!("DB-Fehler: {}", e))?;
            // D-16: 0 wird nie geschrieben -- nur vergangene Blocker = kein Hinweis.
            kept_empty = (effective > 0).then_some(effective);
        }
        // else: keine existierenden Feed-Blocker und keine neuen -- nichts zu tun.
    } else {
        // Generation-Delete (FEED-01/04): ersetzt den alten NOT-IN-Delete samt
        // manuellem Placeholder-Bau -- drei gebundene Variablen statt einer
        // dynamisch wachsenden IN-Liste, kein SQLite-999-Variablenlimit.
        sqlx::query(
            "DELETE FROM blockers WHERE feed_id = ? AND source = 'feed' \
             AND (last_seen_sync IS NULL OR last_seen_sync <> ?)",
        )
        .bind(feed_id)
        .bind(sync_generation)
        .execute(&mut *tx)
        .await
        .map_err(|e| format!("DB-Fehler beim Löschen: {}", e))?;

        // Ersatz-gedeckter Legacy-Cleanup (siehe Funktions-Doc oben).
        sqlx::query(
            "DELETE FROM blockers WHERE member_id = ? AND source = 'feed' AND feed_id IS NULL \
             AND feed_uid IN (\
               SELECT feed_uid FROM blockers WHERE feed_id = ? AND source = 'feed' AND last_seen_sync = ?\
             )",
        )
        .bind(member_id)
        .bind(feed_id)
        .bind(sync_generation)
        .execute(&mut *tx)
        .await
        .map_err(|e| format!("DB-Fehler beim Legacy-Cleanup: {}", e))?;
    }

    // AVL-08: Spalte in DERSELBEN Transaktion setzen/zuruecksetzen. Jeder Zweig
    // ausser dem roh leeren Feed schreibt NULL (naechster nicht-leerer Sync
    // setzt den Hinweis zurueck).
    set_empty_kept_blockers(&mut tx, feed_id, kept_empty).await?;

    tx.commit()
        .await
        .map_err(|e| format!("DB-Fehler beim Transaktions-Commit: {}", e))?;

    Ok(PersistOutcome {
        upsert_count,
        kept_empty,
    })
}

/// AVL-08/D-16: schreibt `member_feeds.empty_kept_blockers` ueber die laufende
/// Persist-Transaktion (`None` = NULL = kein Hinweis). Fehlt die Feed-Zeile
/// (waehrend des Syncs geloescht), trifft das UPDATE null Zeilen -- kein Fehler.
async fn set_empty_kept_blockers(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    feed_id: i64,
    value: Option<i64>,
) -> std::result::Result<(), String> {
    sqlx::query("UPDATE member_feeds SET empty_kept_blockers = ? WHERE id = ?")
        .bind(value)
        .bind(feed_id)
        .execute(&mut **tx)
        .await
        .map_err(|e| format!("DB-Fehler beim Setzen von empty_kept_blockers: {}", e))?;
    Ok(())
}

/// Test-Huelle um [`persist_feed_occurrences_guarded`] ohne Schutz-UIDs
/// (Legacy-Signatur). Die Produktion laeuft ueber `ingest_feed_body`.
#[cfg(test)]
pub(crate) async fn persist_feed_occurrences(
    pool: &sqlx::SqlitePool,
    member_id: i64,
    feed_id: i64,
    occurrences: &[FeedOccurrence],
    sync_generation: &str,
) -> std::result::Result<usize, String> {
    let outcome = persist_feed_occurrences_guarded(
        pool,
        member_id,
        feed_id,
        occurrences,
        sync_generation,
        &PersistGuards::default(),
    )
    .await?;
    Ok(outcome.upsert_count)
}

// ---------------------------------------------------------------------------
// Tauri commands
// ---------------------------------------------------------------------------

/// Internal feed-sync loop, callable without a Tauri `State` wrapper.
/// Used by both the guarded `sync_all_feeds` command and (in a later plan)
/// `full_sync`. `app` is optional so this stays unit-testable without a
/// mocked `AppHandle` (02-VALIDATION.md verbietet Mock-AppHandle-Infrastruktur).
///
/// Bewusste Signatur-Asymmetrie (Checker-Befund B1, siehe 02-01-PLAN.md Task 2):
/// nimmt `&AtomicBool`, waehrend die CalDAV-_inner-Funktionen `&Arc<AtomicBool>`
/// nehmen -- ein `&Arc<AtomicBool>` koerziert per Deref automatisch zu
/// `&AtomicBool` an der Aufrufstelle, die Gegenrichtung existiert nicht.
/// FEED-10 (AUD-062): zaehlt aktive Mitglieder OHNE aktivierten Feed. Beide
/// COUNTs tragen dieselbe `m.active = 1`-Bedingung (Mitglieder-Gesamtzahl UND
/// Mitglieder-mit-Feeds) -- ohne den JOIN in der zweiten COUNT wuerde ein
/// inaktives Mitglied mit einem (weiterhin enabled) Feed die Differenz
/// verfaelschen, obwohl es gar nicht Teil der aktiven Population ist.
pub(crate) async fn count_skipped_no_feed(pool: &sqlx::SqlitePool) -> Result<i64> {
    let total_members: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM members WHERE active = 1")
        .fetch_one(pool)
        .await?;

    let members_with_feeds: i64 = sqlx::query_scalar(
        "SELECT COUNT(DISTINCT mf.member_id) FROM member_feeds mf \
         JOIN members m ON m.id = mf.member_id \
         WHERE mf.enabled = 1 AND m.active = 1",
    )
    .fetch_one(pool)
    .await?;

    Ok((total_members - members_with_feeds).max(0))
}

pub(crate) async fn sync_all_feeds_inner(
    db: &sqlx::SqlitePool,
    app: Option<&tauri::AppHandle>,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<SyncResult> {
    use sqlx::Row;

    // CDAV-02 / D-14 (Phase 15): inactive members are filtered out at query time.
    // Per D-15 already-imported feed blockers stay in the DB (no active cleanup).
    let rows = sqlx::query(
        "SELECT mf.id, mf.member_id, mf.url, mf.filter_mode, mf.etag, mf.last_modified, mf.last_full_fetch_at, \
         mf.label, m.name as member_name \
         FROM member_feeds mf \
         JOIN members m ON m.id = mf.member_id \
         WHERE mf.enabled = 1 AND m.active = 1",
    )
    .fetch_all(db)
    .await?;

    let feeds: Vec<FeedRow> = rows
        .into_iter()
        .map(|r| FeedRow {
            id: r.get("id"),
            member_id: r.get("member_id"),
            url: r.get("url"),
            filter_mode: r.get("filter_mode"),
            member_name: r.get("member_name"),
            etag: r.get("etag"),
            last_modified: r.get("last_modified"),
            last_full_fetch_at: r.get("last_full_fetch_at"),
            label: r.get("label"),
        })
        .collect();

    // FEED-10: Skip-Zaehler zaehlt nur AKTIVE Mitglieder ohne Feed (AUD-062).
    let skipped_no_feed = count_skipped_no_feed(db).await? as usize;
    let total = feeds.len();
    let mut succeeded = 0usize;
    let mut failed: Vec<SyncError> = Vec::new();
    let mut was_cancelled = false;
    let mut feed_warnings: Vec<String> = Vec::new();

    for (idx, feed) in feeds.iter().enumerate() {
        // Check cancellation before each feed
        if cancel.load(Ordering::SeqCst) {
            log::info!("Feed-Sync abgebrochen durch Benutzer");
            was_cancelled = true;
            break;
        }

        log::info!(
            "Sync Feed {}, Mitglied {} ({}/{}): {}",
            feed.id,
            feed.member_id,
            idx + 1,
            total,
            url_for_log(&feed.url)
        );

        let result = sync_member_feed_inner(db, feed).await;
        let (success, error_msg) = match &result {
            Ok((count, warnings)) => {
                succeeded += 1;
                log::info!(
                    "Feed-Sync erfolgreich fuer Feed {}, Mitglied {}: {} Blocker",
                    feed.id,
                    feed.member_id,
                    count
                );
                // Feed-/RRULE-Warnungen mit Mitgliedsname praefigieren (Toast-
                // Zeile in Plan 03-07).
                for w in warnings {
                    feed_warnings.push(format!(
                        "{}: {}",
                        feed_warning_prefix(&feed.member_name, &feed.label),
                        w
                    ));
                }
                (true, None)
            }
            Err(e) => {
                // `e` nennt Host, IP, Status oder DB-Fehler, keine Namen und Titel.
                log::error!(
                    "Feed-Sync Fehler fuer Feed {}, Mitglied {}: {}",
                    feed.id,
                    feed.member_id,
                    e
                );
                // Update last_error in member_feeds -- WHERE id = ? (fragiles
                // URL-Match ersetzt, die id ist jetzt ueber FeedRow.id verfuegbar).
                let _ = sqlx::query("UPDATE member_feeds SET last_error = ? WHERE id = ?")
                    .bind(e)
                    .bind(feed.id)
                    .execute(db)
                    .await;

                failed.push(SyncError {
                    member_name: feed.member_name.clone(),
                    error: e.clone(),
                });
                (false, Some(e.clone()))
            }
        };

        if let Some(app) = app {
            let _ = app.emit(
                "sync_progress",
                SyncProgress {
                    done: idx + 1,
                    total,
                    member_name: feed.member_name.clone(),
                    success,
                    error: error_msg,
                },
            );
        }
    }

    // Clean up orphaned feed blockers (from feeds that were deleted while app was closed).
    //
    // Member-scoped Sweep (bestehend, UNVERAENDERT): loescht bewusst AUCH
    // konservierte feed_id IS NULL-Zeilen von Mitgliedern OHNE einzige
    // member_feeds-Zeile. Das ist gewollt und konsistent (Befund 5): (1) es
    // ist exakt die Semantik des Migrations-Catch-alls; (2) nach dem
    // Task-3-Umbau von delete_member_feed (gezielter feed_id = ?-Delete trifft
    // NULL nie) ist dieser Sweep der EINZIGE Pfad, der Legacy-NULL-Zeilen
    // eines Mitglieds entfernt, das ALLE Feeds geloescht hat -- ohne ihn
    // blockierten diese Zeilen dauerhaft Termine, obwohl gar kein Feed mehr
    // konfiguriert ist (der Task-3-Backfill greift nur beim Uebergang auf
    // GENAU EINEN Feed). (3) Der Sweep laeuft nur im Bulk-Sync und trifft per
    // source='feed' weder manuelle noch caldav-Zeilen. Siehe auch die
    // Invariante an `persist_feed_occurrences` oben -- diese Stelle ist die
    // dokumentierte Ausnahme davon. Randfall: bei komplett leerer
    // member_feeds-Tabelle trifft die Subquery global -- dieselbe Semantik
    // ("kein Feed existiert -> keine feed-staemmigen Blocker"), nur bandweit.
    if let Err(e) = sqlx::query(
        "DELETE FROM blockers WHERE source = 'feed' \
         AND member_id NOT IN (SELECT DISTINCT member_id FROM member_feeds)",
    )
    .execute(db)
    .await
    {
        // M-10: do not swallow the cleanup failure with `.ok()`. Surface it in
        // the result so the user is warned that orphaned feed blockers may
        // linger, without discarding the per-feed sync progress collected above.
        log::error!(
            "Orphan-Cleanup verwaister Feed-Blocker fehlgeschlagen: {}",
            e
        );
        failed.push(SyncError {
            member_name: "Aufräumen verwaister Sperrtermine".to_string(),
            error: e.to_string(),
        });
    }

    // Feed-scoped Sweep (NEU, B12 + Befund 3-korrigiert): der ON DELETE
    // CASCADE-FK auf blockers.feed_id ist zwar AKTIV (sqlx-Default FK=ON),
    // dieser explizite Sweep bleibt als deterministisches Reparaturnetz fuer
    // Bestaende, die einer Kaskade entgangen sind (z.B. Zeilen aus Sitzungen/
    // Tools mit abweichendem PRAGMA oder Test-Fixtures) -- er ist NICHT der
    // einzige Mechanismus, behauptet das auch nicht, und ist idempotent-
    // harmlos. Das `feed_id IS NOT NULL` macht explizit, dass dieser Sweep
    // konservierte NULL-Zeilen NIE trifft. Beide NOT-IN-Subselects sind
    // konstante Subqueries ohne Placeholder-Bau (kein 999-Limit).
    if let Err(e) = sqlx::query(
        "DELETE FROM blockers WHERE source = 'feed' AND feed_id IS NOT NULL \
         AND feed_id NOT IN (SELECT id FROM member_feeds)",
    )
    .execute(db)
    .await
    {
        log::error!(
            "Feed-gescopter Orphan-Cleanup verwaister Feed-Blocker fehlgeschlagen: {}",
            e
        );
        failed.push(SyncError {
            member_name: "Aufräumen verwaister Sperrtermine (Feed-Scope)".to_string(),
            error: e.to_string(),
        });
    }

    log::info!(
        "Feed-Sync abgeschlossen: {} Feeds erfolgreich, {} fehlgeschlagen",
        succeeded,
        failed.len()
    );

    Ok(SyncResult {
        succeeded,
        failed,
        skipped_no_feed,
        cancelled: was_cancelled,
        feed_warnings,
    })
}

/// Sync all enabled feeds for all members. Emits sync_progress events.
#[tauri::command]
pub async fn sync_all_feeds(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
) -> Result<SyncResult> {
    log::info!("Feed-Sync gestartet");

    // D-11: lehnt sofort ab statt zu warten, wenn bereits ein Sync laeuft.
    let _guard = state.try_begin_cancellable().ok_or_else(|| {
        AppError::Other("Es läuft bereits ein Sync — bitte warten oder abbrechen".to_string())
    })?;

    sync_all_feeds_inner(&state.db, Some(&app), &state.sync_cancel).await
}

/// Sync all enabled feeds for a single member.
#[tauri::command]
pub async fn sync_single_member_feed(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    member_id: i64,
) -> Result<SyncResult> {
    log::info!("Einzelner Feed-Sync: Member {}", member_id);

    // SYNC-05/D-11: lehnt sofort ab statt zu warten, wenn bereits ein Sync laeuft
    // (verhindert interleaved Writes gegen einen laufenden Voll-Sync, AUD-021).
    let _guard = state.try_begin_cancellable().ok_or_else(|| {
        AppError::Other("Es läuft bereits ein Sync — bitte warten oder abbrechen".to_string())
    })?;

    use sqlx::Row;

    // CDAV-02 / D-14 audit (Phase 15): this query also JOINs members m ON m.id = mf.member_id.
    // Disposition: NOT FILTERED on `m.active = 1`. Rationale: this command is invoked from the
    // UI per explicit user action for a specific `member_id`. The user already chose which
    // member to sync; defaulting to "skip if inactive" would silently drop the request and
    // surprise the user. The bulk path (sync_all_feeds) IS filtered (D-14) because the user
    // does not pick individual members there. If this proves wrong in practice, add
    // `AND m.active = 1` here too — the change is trivial.
    let rows = sqlx::query(
        "SELECT mf.id, mf.member_id, mf.url, mf.filter_mode, mf.etag, mf.last_modified, mf.last_full_fetch_at, \
         mf.label, m.name as member_name \
         FROM member_feeds mf \
         JOIN members m ON m.id = mf.member_id \
         WHERE mf.enabled = 1 AND mf.member_id = ?",
    )
    .bind(member_id)
    .fetch_all(&state.db)
    .await?;

    let feeds: Vec<FeedRow> = rows
        .into_iter()
        .map(|r| FeedRow {
            id: r.get("id"),
            member_id: r.get("member_id"),
            url: r.get("url"),
            filter_mode: r.get("filter_mode"),
            member_name: r.get("member_name"),
            etag: r.get("etag"),
            last_modified: r.get("last_modified"),
            last_full_fetch_at: r.get("last_full_fetch_at"),
            label: r.get("label"),
        })
        .collect();

    let total = feeds.len();
    let mut succeeded = 0usize;
    let mut failed: Vec<SyncError> = Vec::new();
    let mut feed_warnings: Vec<String> = Vec::new();

    for (idx, feed) in feeds.iter().enumerate() {
        // Ordnet die Serien-Warnungen aus dem Abruf einem Feed zu.
        log::info!("Sync Feed {}", feed.id);
        let result = sync_member_feed_inner(&state.db, feed).await;
        let (success, error_msg) = match &result {
            Ok((_, warnings)) => {
                succeeded += 1;
                // Gegencheck B7: der Einzel-Member-Sync-Pfad befuellt
                // feed_warnings identisch zum Bulk-Pfad (sync_all_feeds_inner).
                for w in warnings {
                    feed_warnings.push(format!(
                        "{}: {}",
                        feed_warning_prefix(&feed.member_name, &feed.label),
                        w
                    ));
                }
                (true, None)
            }
            Err(e) => {
                // WHERE id = ? (fragiles URL-Match ersetzt, siehe sync_all_feeds_inner).
                let _ = sqlx::query("UPDATE member_feeds SET last_error = ? WHERE id = ?")
                    .bind(e)
                    .bind(feed.id)
                    .execute(&state.db)
                    .await;

                failed.push(SyncError {
                    member_name: feed.member_name.clone(),
                    error: e.clone(),
                });
                (false, Some(e.clone()))
            }
        };

        let _ = app.emit(
            "sync_progress",
            SyncProgress {
                done: idx + 1,
                total,
                member_name: feed.member_name.clone(),
                success,
                error: error_msg,
            },
        );
    }

    let skipped_no_feed = if total == 0 { 1 } else { 0 };

    Ok(SyncResult {
        succeeded,
        failed,
        skipped_no_feed,
        cancelled: false,
        feed_warnings,
    })
}

/// Set the sync cancellation flag — the sync loop checks this between feeds.
#[tauri::command]
pub async fn cancel_sync(state: State<'_, AppState>) -> Result<()> {
    state.sync_cancel.store(true, Ordering::SeqCst);
    Ok(())
}

/// Parse and validate a recurrence end condition against the series start.
///
/// H-10: fail-closed. A corrupt `RecurrenceEnd::Date` string previously fell
/// back to the current iteration date (`.unwrap_or(current_start)`) inside the
/// expansion loop, so the `current_start > end_d` break never fired and the
/// loop ran to the 365-instance hard cap — silently creating up to 365
/// blockers. Parsing once, up front, with `?` turns a bad end date into a clear
/// error; we also reject an end date that precedes the start. Returns
/// `Some(date)` for the `Date` variant, `None` for `Count`.
fn resolve_recurrence_end_date(
    end: &RecurrenceEnd,
    start_date: chrono::NaiveDate,
) -> Result<Option<chrono::NaiveDate>> {
    match end {
        RecurrenceEnd::Date(d) => {
            let end_d = chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").map_err(|e| {
                AppError::Other(format!("Ungültiges Recurrence-Enddatum '{}': {}", d, e))
            })?;
            if end_d < start_date {
                return Err(AppError::Other(format!(
                    "Recurrence-Enddatum '{}' liegt vor dem Startdatum '{}'",
                    d, start_date
                )));
            }
            Ok(Some(end_d))
        }
        RecurrenceEnd::Count(_) => Ok(None),
    }
}

/// Create one or more manual blockers (multi-member, optional recurrence expansion).
/// Expand a (possibly recurring) blocker definition into concrete
/// `(start_at, end_at)` canonical-string instances.
///
/// Pure (no DB / Tauri `State`) so it is unit-testable. `start_at`/`end_at` must
/// already be canonical (callers normalize first) and at least 10 chars (date
/// part). M-3: timed instances are rebuilt from a once-parsed wall-clock time
/// via `format_utc_canonical` rather than slicing `&start_at[10..]`, so a
/// non-canonical input fails closed instead of silently persisting a
/// non-canonical row.
///
/// BLOCK-08 (D-02/AUD-065): der zweite Rueckgabewert signalisiert, ob die
/// harte 365-Sicherung gegriffen hat -- vorher wurde die Kappung STILL
/// verworfen (der Aufrufer bekam nur die (bereits gekappten) Instanzen ohne
/// jedes Signal). `create_blocker` reicht das Flag als `truncated` im
/// `CreateBlockerResult` weiter (Warn-Toast folgt in Plan 03-07).
fn expand_blocker_instances(
    start_at: &str,
    end_at: &str,
    all_day: bool,
    recurrence_pattern: Option<RecurrencePattern>,
    recurrence_end: Option<RecurrenceEnd>,
) -> Result<(Vec<(String, String)>, bool)> {
    use chrono::{NaiveDate, NaiveDateTime};

    let Some(pattern) = recurrence_pattern else {
        // Single occurrence -- kann per Definition nie gekappt werden.
        return Ok((vec![(start_at.to_string(), end_at.to_string())], false));
    };

    // Parse start and end as dates for recurrence expansion
    // MAIL-05: date_prefix prueft Laenge/Zeichengrenze statt ungeprueft `[..10]`
    // zu schneiden (Panic bei kurzem oder mehrbyte-Eingabe).
    let start_date = NaiveDate::parse_from_str(
        crate::dateutil::date_prefix(start_at)
            .map_err(|e| AppError::Other(format!("Ungültiges Startdatum: {}", e)))?,
        "%Y-%m-%d",
    )
    .map_err(|e| AppError::Other(format!("Ungültiges Startdatum: {}", e)))?;
    let end_date = NaiveDate::parse_from_str(
        crate::dateutil::date_prefix(end_at)
            .map_err(|e| AppError::Other(format!("Ungültiges Enddatum: {}", e)))?,
        "%Y-%m-%d",
    )
    .map_err(|e| AppError::Other(format!("Ungültiges Enddatum: {}", e)))?;

    let duration = (end_date - start_date).num_days();

    // M-3: derive the wall-clock time-of-day ONCE (fail-closed) so each
    // recurrence instance is rebuilt as a canonical NaiveDateTime string via
    // format_utc_canonical, instead of string-slicing &start_at[10..]. The slice
    // carried whatever separator the (best-effort) normalization left behind — a
    // non-canonical " HH:MM:SS" could reach the INSERT unchanged. Times are
    // unused for all-day blockers (fixed 00:00:00 / 23:59:59).
    let times: Option<(chrono::NaiveTime, chrono::NaiveTime)> = if all_day {
        None
    } else {
        let st = NaiveDateTime::parse_from_str(start_at, "%Y-%m-%dT%H:%M:%S%.fZ")
            .map_err(|e| AppError::Other(format!("Ungültige Startzeit '{}': {}", start_at, e)))?
            .time();
        let et = NaiveDateTime::parse_from_str(end_at, "%Y-%m-%dT%H:%M:%S%.fZ")
            .map_err(|e| AppError::Other(format!("Ungültige Endzeit '{}': {}", end_at, e)))?
            .time();
        Some((st, et))
    };

    let recurrence_end = recurrence_end.unwrap_or(RecurrenceEnd::Count(52)); // safety cap
                                                                             // H-10: resolve & validate the recurrence end date ONCE, fail-closed
                                                                             // (see resolve_recurrence_end_date). Copy value reused in the loop below.
    let recurrence_end_date = resolve_recurrence_end_date(&recurrence_end, start_date)?;

    let mut instances = Vec::new();
    let mut current_start = start_date;
    let mut count = 0usize;
    let mut truncated = false;
    // BLOCK-01: capture the anchor day ONCE, before the loop. The Monthly
    // branch below must always clamp against this original anchor, not
    // against current_start.day() (which is itself the previous iteration's
    // clamped result) -- otherwise a start anchored on day 31 permanently
    // drifts to day 28 after the first February and never recovers.
    let anchor_day = start_date.day();

    loop {
        let current_end = current_start + chrono::Duration::days(duration);

        // Build canonical datetime strings, carrying the time-of-day from the
        // input for timed blockers (M-3) and fixed bounds for all-day ones.
        let (start_str, end_str) = match times {
            None => (
                format!("{}T00:00:00.000Z", current_start),
                format!("{}T23:59:59.000Z", current_end),
            ),
            Some((st, et)) => (
                format_utc_canonical(NaiveDateTime::new(current_start, st).and_utc()),
                format_utc_canonical(NaiveDateTime::new(current_end, et).and_utc()),
            ),
        };

        instances.push((start_str, end_str));
        count += 1;

        // Advance date
        match &pattern {
            RecurrencePattern::Weekly => {
                current_start += chrono::Duration::weeks(1);
            }
            RecurrencePattern::Monthly => {
                // Add one month (handle month-end clamping via chrono)
                let m = current_start.month();
                let y = current_start.year();
                let (new_y, new_m) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
                // Clamp to last day of new month, always against the original
                // anchor_day (not the previous iteration's clamped day).
                let last_day = days_in_month(new_y, new_m)?;
                current_start = NaiveDate::from_ymd_opt(new_y, new_m, anchor_day.min(last_day))
                    .unwrap_or(current_start + chrono::Duration::days(30));
            }
        }

        // Check end condition
        match &recurrence_end {
            RecurrenceEnd::Date(_) => {
                // H-10: use the date parsed once before the loop (fail-closed);
                // no per-iteration parse, no silent fallback to current_start.
                if let Some(end_d) = recurrence_end_date {
                    if current_start > end_d {
                        break;
                    }
                }
            }
            RecurrenceEnd::Count(n) => {
                if count >= *n {
                    break;
                }
            }
        }

        // Hard safety cap to avoid infinite loops (BLOCK-08: signalisiert
        // statt still zu kappen).
        if count >= 365 {
            truncated = true;
            break;
        }
    }

    Ok((instances, truncated))
}

/// BLOCK-02/BLOCK-04 (fail-closed): gemeinsame Zeit-Validierung fuer
/// `create_blocker` UND `update_blocker`, aufgerufen NACH
/// `normalize_datetime_to_canonical` und VOR jedem DB-Write/
/// `expand_blocker_instances`-Aufruf. `normalize_datetime_to_canonical`
/// liefert bei einem Parse-Fehler den Input unveraendert zurueck (best-
/// effort Fallback, siehe dateutil.rs) -- der erneute, STRENGE Parse hier
/// gegen das kanonische Format faengt genau diesen Fall fail-closed ab,
/// statt eine unparsebare Zeit still in die DB durchzureichen (BLOCK-04).
/// BLOCK-02: `end_at <= start_at` wird per lexikografischem String-Vergleich
/// geprueft -- nach der Kanonisierung (`%Y-%m-%dT%H:%M:%S%.3fZ`) sortiert das
/// korrekt (gleicher Trick wie in conflicts.rs).
fn validate_blocker_times(start_at: &str, end_at: &str) -> Result<()> {
    for (label, value) in [("Startzeit", start_at), ("Endzeit", end_at)] {
        chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S%.3fZ").map_err(|_| {
            AppError::Other(format!(
                "Ungültiges Datum/Uhrzeit-Format: '{}' ({})",
                value, label
            ))
        })?;
    }

    if end_at <= start_at {
        return Err(AppError::Other(
            "Endzeit muss nach der Startzeit liegen".to_string(),
        ));
    }

    Ok(())
}

/// BLOCK-08 (D-02/AUD-065): Rueckgabe von `create_blocker` -- `truncated`
/// signalisiert, dass die harte 365-Instanz-Sicherung in
/// `expand_blocker_instances` gegriffen hat (Warn-Toast folgt in Plan
/// 03-07). Serialisiert camelCase (`totalInserted`/`truncated`), gleiches
/// Idiom wie `SyncResult`.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateBlockerResult {
    pub total_inserted: i64,
    pub truncated: bool,
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn create_blocker(
    state: State<'_, AppState>,
    member_ids: Vec<i64>,
    title: String,
    note: Option<String>,
    manager_notes: Option<String>,
    start_at: String,
    end_at: String,
    all_day: bool,
    recurrence_pattern: Option<RecurrencePattern>,
    recurrence_end: Option<RecurrenceEnd>,
) -> Result<CreateBlockerResult> {
    create_blocker_inner(
        &state.db,
        member_ids,
        title,
        note,
        manager_notes,
        start_at,
        end_at,
        all_day,
        recurrence_pattern,
        recurrence_end,
    )
    .await
}

/// Tx-Kern von `create_blocker`, extrahiert fuer Testbarkeit ohne Tauri-
/// `State`-Wrapper (etabliertes `_inner`-Muster).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn create_blocker_inner(
    pool: &sqlx::SqlitePool,
    member_ids: Vec<i64>,
    title: String,
    note: Option<String>,
    manager_notes: Option<String>,
    start_at: String,
    end_at: String,
    all_day: bool,
    recurrence_pattern: Option<RecurrencePattern>,
    recurrence_end: Option<RecurrenceEnd>,
) -> Result<CreateBlockerResult> {
    log::info!("Blocker erstellt fuer Mitglieder {member_ids:?}");

    // Validate date input length before string slicing (INTG-06)
    if start_at.len() < 10 {
        return Err(AppError::Other(
            format!("Ungültiges Startdatum-Format: '{}' (erwartet mind. 10 Zeichen, z.B. 2026-03-01T19:00:00.000Z)", start_at)
        ));
    }
    if end_at.len() < 10 {
        return Err(AppError::Other(
            format!("Ungültiges Enddatum-Format: '{}' (erwartet mind. 10 Zeichen, z.B. 2026-03-01T21:00:00.000Z)", end_at)
        ));
    }

    // Normalize datetimes to canonical .000Z format before any DB writes
    let start_at = normalize_datetime_to_canonical(&start_at);
    let end_at = normalize_datetime_to_canonical(&end_at);

    // BLOCK-02/BLOCK-04: fail-closed VOR jedem DB-Write/expand_blocker_instances.
    validate_blocker_times(&start_at, &end_at)?;

    let mut total_inserted: i64 = 0;

    // Determine date instances to create (pure expansion — see expand_blocker_instances)
    let (instances, truncated): (Vec<(String, String)>, bool) = expand_blocker_instances(
        &start_at,
        &end_at,
        all_day,
        recurrence_pattern,
        recurrence_end,
    )?;

    // Generate a shared recurrence_group_id if there is more than one instance
    let recurrence_group_id: Option<String> = if instances.len() > 1 {
        Some(uuid::Uuid::new_v4().to_string())
    } else {
        None
    };

    // Insert one row per member x per instance (wrapped in transaction for atomicity)
    let mut tx = pool.begin().await?;

    for member_id in &member_ids {
        for (s, e) in &instances {
            sqlx::query(
                "INSERT INTO blockers \
                 (member_id, source, title, note, manager_notes, start_at, end_at, all_day, recurrence_group_id, created_at) \
                 VALUES (?, 'manual', ?, ?, ?, ?, ?, ?, ?, datetime('now'))"
            )
            .bind(member_id)
            .bind(&title)
            .bind(&note)
            .bind(&manager_notes)
            .bind(s)
            .bind(e)
            .bind(if all_day { 1i64 } else { 0i64 })
            .bind(&recurrence_group_id)
            .execute(&mut *tx)
            .await?;

            total_inserted += 1;
        }
    }

    tx.commit().await?;

    Ok(CreateBlockerResult {
        total_inserted,
        truncated,
    })
}

/// List blockers, optionally filtered by member_id and/or including past blockers.
#[tauri::command]
pub async fn list_blockers(
    state: State<'_, AppState>,
    member_id: Option<i64>,
    include_past: Option<bool>,
) -> Result<Vec<Blocker>> {
    list_blockers_inner(&state.db, member_id, include_past).await
}

/// Tx-freier Kern von `list_blockers`, extrahiert fuer Testbarkeit ohne
/// Tauri-`State`-Wrapper (etabliertes `_inner`-Muster).
///
/// Loeschbarkeits-Praedikat der `deletable`-Spalte -- MUSS wortgleich mit dem
/// DELETE-WHERE in `delete_blocker_inner` bleiben (Runde 5): trifft manuelle
/// Blocker UND herkunftslose Legacy-Feed-Zeilen (source='feed' AND feed_id IS
/// NULL), NICHT caldav-Zeilen (haben ebenfalls feed_id IS NULL, aber
/// source='caldav') und NICHT live Feed-Zeilen (feed_id gesetzt).
pub(crate) async fn list_blockers_inner(
    pool: &sqlx::SqlitePool,
    member_id: Option<i64>,
    include_past: Option<bool>,
) -> Result<Vec<Blocker>> {
    // BLOCK-06: `end_at` ist Berlin-Pseudo-UTC im kanonischen Format
    // `YYYY-MM-DDTHH:MM:SS.000Z`. Der Vergleichswert muss im selben Format und
    // in derselben Zeitzone (Berlin-Wandzeit) vorliegen -- SQLites Uhrzeit-
    // Funktion liefert UTC mit Leerzeichen statt 'T' und sortiert dadurch am
    // selben Tag falsch ('T' > ' ').
    let now_canonical = crate::dateutil::now_berlin_canonical();
    list_blockers_inner_at(pool, member_id, include_past, &now_canonical).await
}

/// Kern von `list_blockers_inner` mit injizierbarem "jetzt" (kanonisches
/// Berlin-Pseudo-UTC, z.B. `2026-11-26T15:00:00.000Z`). Der Vergleich ist `>=`:
/// ein Blocker, der genau jetzt endet, wird noch gelistet.
pub(crate) async fn list_blockers_inner_at(
    pool: &sqlx::SqlitePool,
    member_id: Option<i64>,
    include_past: Option<bool>,
    now_canonical: &str,
) -> Result<Vec<Blocker>> {
    let include_past = include_past.unwrap_or(false);

    let query_str = match (member_id.is_some(), include_past) {
        (true, true) => {
            "SELECT id, member_id, start_at, end_at, title, note, manager_notes, all_day, \
             feed_uid, source, recurrence_group_id, created_at, \
             (source = 'manual' OR (source = 'feed' AND feed_id IS NULL)) AS deletable \
             FROM blockers \
             WHERE member_id = ? ORDER BY start_at ASC"
        }
        (true, false) => {
            "SELECT id, member_id, start_at, end_at, title, note, manager_notes, all_day, \
             feed_uid, source, recurrence_group_id, created_at, \
             (source = 'manual' OR (source = 'feed' AND feed_id IS NULL)) AS deletable \
             FROM blockers \
             WHERE member_id = ? AND end_at >= ? ORDER BY start_at ASC"
        }
        (false, true) => {
            "SELECT id, member_id, start_at, end_at, title, note, manager_notes, all_day, \
             feed_uid, source, recurrence_group_id, created_at, \
             (source = 'manual' OR (source = 'feed' AND feed_id IS NULL)) AS deletable \
             FROM blockers \
             ORDER BY start_at ASC"
        }
        (false, false) => {
            "SELECT id, member_id, start_at, end_at, title, note, manager_notes, all_day, \
             feed_uid, source, recurrence_group_id, created_at, \
             (source = 'manual' OR (source = 'feed' AND feed_id IS NULL)) AS deletable \
             FROM blockers \
             WHERE end_at >= ? ORDER BY start_at ASC"
        }
    };

    let mut q = sqlx::query_as::<_, Blocker>(query_str);
    if let Some(mid) = member_id {
        q = q.bind(mid);
    }
    // now_canonical wird nur in den beiden gefilterten Zweigen (include_past ==
    // false) als Parameter gebunden; die include_past-Zweige haben keinen Platzhalter.
    if !include_past {
        q = q.bind(now_canonical);
    }
    let blockers = q.fetch_all(pool).await?;

    Ok(blockers)
}

/// Update a manual blocker (feed-sourced blockers are read-only).
///
/// `AND source = 'manual'` bleibt UNVERAENDERT (Runde 5, Legacy-Oeffnung gilt
/// NUR fuer `delete_blocker`, nicht hier) -- Feed-Daten bleiben read-only: ein
/// editierbarer `source='feed'`-Blocker waere ein Hybrid ohne verlaessliche
/// Herkunft, dessen Werte beim Wiederauftauchen der UID (naechster Sync)
/// stillschweigend ueberschrieben wuerden. Wer den Termin inhaltlich braucht,
/// loescht die Legacy-Zeile (jetzt moeglich) und legt einen manuellen Blocker
/// an.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn update_blocker(
    state: State<'_, AppState>,
    id: i64,
    title: String,
    note: Option<String>,
    manager_notes: Option<String>,
    start_at: String,
    end_at: String,
    all_day: bool,
) -> Result<()> {
    log::info!("Blocker aktualisiert: {id}");

    // Normalize datetimes to canonical .000Z format
    let start_at = normalize_datetime_to_canonical(&start_at);
    let end_at = normalize_datetime_to_canonical(&end_at);

    // BLOCK-02/BLOCK-04: fail-closed VOR dem DB-Write.
    validate_blocker_times(&start_at, &end_at)?;

    let rows_affected = sqlx::query(
        "UPDATE blockers SET title = ?, note = ?, manager_notes = ?, start_at = ?, end_at = ?, all_day = ? \
         WHERE id = ? AND source = 'manual'",
    )
    .bind(&title)
    .bind(&note)
    .bind(&manager_notes)
    .bind(&start_at)
    .bind(&end_at)
    .bind(if all_day { 1i64 } else { 0i64 })
    .bind(id)
    .execute(&state.db)
    .await?
    .rows_affected();

    if rows_affected == 0 {
        return Err(AppError::Other(
            "Blocker nicht gefunden oder ist ein Feed-Blocker (nicht bearbeitbar)".to_string(),
        ));
    }

    Ok(())
}

/// D-03: Umfangs-Vorschau vor dem Serien-Loeschen -- der Dialog zeigt damit
/// "Loescht N Termine fuer M Mitglieder" VOR der Bestaetigung (UI folgt in
/// Plan 03-07). `this_member_count`/`total_count`/`member_count` beziehen
/// sich alle auf die `recurrence_group_id`-Serie des angegebenen Blockers.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockerSeriesScope {
    pub this_member_count: i64,
    pub total_count: i64,
    pub member_count: i64,
}

/// D-03: liefert den Umfang der Serie eines Blockers, OHNE zu loeschen --
/// Vorschau fuer den Bestaetigungsdialog. Kein Treffer (kein Serien-Blocker
/// oder Blocker existiert nicht) liefert lauter Nullen statt eines Fehlers,
/// da eine Vorschau-Abfrage kein "nicht gefunden" braucht.
#[tauri::command]
pub async fn get_blocker_series_scope(
    state: State<'_, AppState>,
    id: i64,
) -> Result<BlockerSeriesScope> {
    get_blocker_series_scope_inner(&state.db, id).await
}

pub(crate) async fn get_blocker_series_scope_inner(
    pool: &sqlx::SqlitePool,
    id: i64,
) -> Result<BlockerSeriesScope> {
    let row: Option<(Option<String>, i64)> = sqlx::query_as(
        "SELECT recurrence_group_id, member_id FROM blockers WHERE id = ? AND source = 'manual'",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;

    let Some((Some(gid), member_id)) = row else {
        return Ok(BlockerSeriesScope {
            this_member_count: 0,
            total_count: 0,
            member_count: 0,
        });
    };

    let this_member_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM blockers WHERE recurrence_group_id = ? AND source = 'manual' AND member_id = ?",
    )
    .bind(&gid)
    .bind(member_id)
    .fetch_one(pool)
    .await?;

    let total_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM blockers WHERE recurrence_group_id = ? AND source = 'manual'",
    )
    .bind(&gid)
    .fetch_one(pool)
    .await?;

    let member_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(DISTINCT member_id) FROM blockers WHERE recurrence_group_id = ? AND source = 'manual'",
    )
    .bind(&gid)
    .fetch_one(pool)
    .await?;

    Ok(BlockerSeriesScope {
        this_member_count,
        total_count,
        member_count,
    })
}

/// Delete a manual blocker or a herkunftslose Legacy-Feed-Zeile (optionally
/// delete entire recurrence series).
#[tauri::command]
pub async fn delete_blocker(
    state: State<'_, AppState>,
    id: i64,
    delete_series: bool,
    all_members: Option<bool>,
) -> Result<Vec<BlockerRow>> {
    delete_blocker_inner(&state.db, id, delete_series, all_members).await
}

/// Schreibsperre als erste Anweisung (Muster aus `events.rs`): eine
/// Transaktion, die erst liest und dann schreibt, scheitert sonst, wenn
/// dazwischen ein anderer Schreiber committet.
const TAKE_WRITE_LOCK_SQL: &str = "UPDATE settings SET id = id WHERE id = 1";

/// Kern von `delete_blocker`, extrahiert fuer Testbarkeit ohne Tauri-
/// `State`-Wrapper (etabliertes `_inner`-Muster).
///
/// Liefert die geloeschten Zeilen vollstaendig zurueck (D-09), sortiert nach
/// `start_at`, dann `id`. Gruppenabfrage und Loeschung laufen in einer
/// Transaktion.
///
/// D-03: `all_members` steuert das Serien-Scoping -- `None`/`Some(false)`
/// (Default) loescht NUR die Serie DIESES Mitglieds (`AND member_id = ?`),
/// `Some(true)` loescht wie zuvor gruppenweit. Die Option haelt die zwei
/// bestehenden 2-Argument-Frontend-Call-Sites (`BlockerList.tsx`,
/// `useSperrterminePage.ts`) zwischen Wave 4 und Wave 5 kompilier- und
/// aufruffaehig -- ohne `allMembers` landet hier `None` -> der sichere
/// member-gescopte Default.
pub(crate) async fn delete_blocker_inner(
    pool: &sqlx::SqlitePool,
    id: i64,
    delete_series: bool,
    all_members: Option<bool>,
) -> Result<Vec<BlockerRow>> {
    log::info!(
        "Blocker geloescht: {} (Serie: {}, alle Mitglieder: {:?})",
        id,
        delete_series,
        all_members
    );

    let mut tx = pool.begin().await?;
    sqlx::query(TAKE_WRITE_LOCK_SQL).execute(&mut *tx).await?;

    // Serien-Lookup bleibt AND source = 'manual' -- Serien existieren nur
    // fuer manuelle Blocker (weder der Feed- noch der caldav-Upsert
    // schreiben je recurrence_group_id); Legacy-Feed-Zeilen liefern hier
    // korrekt None und fallen in den Einzel-Delete-Zweig unten durch.
    let group_id: Option<String> = if delete_series {
        sqlx::query_scalar(
            "SELECT recurrence_group_id FROM blockers WHERE id = ? AND source = 'manual'",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .flatten()
    } else {
        None
    };

    let mut deleted: Vec<BlockerRow> = if let Some(gid) = group_id {
        if all_members == Some(true) {
            // Explizites Opt-in: gruppenweit wie zuvor.
            sqlx::query_as(
                "DELETE FROM blockers WHERE recurrence_group_id = ? AND source = 'manual' \
                 RETURNING id, member_id, start_at, end_at, title, note, all_day, feed_uid, \
                 source, created_at, recurrence_group_id, manager_notes, feed_id, last_seen_sync",
            )
            .bind(&gid)
            .fetch_all(&mut *tx)
            .await?
        } else {
            // D-03-Default: nur die Serie DIESES Mitglieds.
            sqlx::query_as(
                "DELETE FROM blockers WHERE recurrence_group_id = ? AND source = 'manual' \
                 AND member_id = (SELECT member_id FROM blockers WHERE id = ?) \
                 RETURNING id, member_id, start_at, end_at, title, note, all_day, feed_uid, \
                 source, created_at, recurrence_group_id, manager_notes, feed_id, last_seen_sync",
            )
            .bind(&gid)
            .bind(id)
            .fetch_all(&mut *tx)
            .await?
        }
    } else {
        // Einzel-Delete-Praedikat (Runde 5 -- Legacy-Oeffnung, Phantom-Fix
        // Teil 2). Trifft ZWEI Teilmengen: (1) manuelle Blocker; (2)
        // herkunftslose Legacy-Feed-Zeilen (source='feed' AND feed_id IS
        // NULL) -- sowohl TERMINALE Zeilen (UID taucht nie wieder auf) als
        // auch VORUEBERGEHENDE Zeilen eines Multi-Feed-Mitglieds vor dessen
        // erstem Post-Migrations-Sync (Migrations-Backfill greift nur bei
        // genau EINEM Feed). Beide Klassen sind gefahrlos loeschbar: taucht
        // die UID doch wieder auf, legt der naechste Sync eine korrekte Zeile
        // MIT feed_id an. `source='caldav'`-Zeilen tragen EBENFALLS feed_id
        // IS NULL (der caldav.rs-Upsert setzt die Spalte nie), werden vom
        // Praedikat aber NICHT getroffen -- beide Disjunkte verlangen ihren
        // jeweiligen source-Wert explizit. WICHTIG: dieses Praedikat muss zur
        // `deletable`-Spalte in `list_blockers_inner` passen (Test
        // `delete_blocker_agrees_with_list_blockers_deletable`) und zur Regel
        // in `restore_blockers_inner`.
        let rows: Vec<BlockerRow> = sqlx::query_as(
            "DELETE FROM blockers WHERE id = ? \
             AND (source = 'manual' OR (source = 'feed' AND feed_id IS NULL)) \
             RETURNING id, member_id, start_at, end_at, title, note, all_day, feed_uid, \
             source, created_at, recurrence_group_id, manager_notes, feed_id, last_seen_sync",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;

        if rows.is_empty() {
            return Err(AppError::Other(
                "Blocker nicht gefunden oder wird von einem Feed-/iCloud-Sync verwaltet (nicht löschbar)".to_string(),
            ));
        }
        rows
    };

    tx.commit().await?;

    deleted.sort_by(|a, b| (&a.start_at, a.id).cmp(&(&b.start_at, b.id)));
    Ok(deleted)
}

/// D-09: legt von `delete_blocker` gelieferte Zeilen wieder an ("Rückgängig").
#[tauri::command]
pub async fn restore_blockers(
    state: State<'_, AppState>,
    rows: Vec<BlockerRow>,
) -> Result<RestoreBlockersOutcome> {
    restore_blockers_inner(&state.db, rows).await
}

/// Kern von `restore_blockers`. Die Zeilen kommen vom Aufrufer und werden
/// einzeln geprüft: dieselbe Herkunftsregel wie beim Löschen, lesbares Datum,
/// id frei. Eine Transaktion: jeder dieser Fehler verwirft alles.
///
/// D-37: Nur ein inzwischen gelöschtes Mitglied bricht nicht ab. Seine Zeilen
/// werden übersprungen und im Ergebnis genannt. Fehlen alle Mitglieder, wird
/// nichts angelegt und der Aufruf schlägt fehl.
///
/// Die Werte gehen unverändert in die Tabelle. Anders als beim Anlegen ist
/// `end_at == start_at` erlaubt, sonst ließe sich eine ältere Zeile ohne Dauer
/// löschen, aber nicht wiederherstellen.
///
/// Kein iCloud-Aufruf: ids und Inhalte sind gleich, der nächste Sync gleicht ab.
pub(crate) async fn restore_blockers_inner(
    pool: &sqlx::SqlitePool,
    rows: Vec<BlockerRow>,
) -> Result<RestoreBlockersOutcome> {
    if rows.is_empty() {
        return Err(AppError::Other(
            "Es gibt nichts wiederherzustellen.".to_string(),
        ));
    }

    let mut tx = pool.begin().await?;
    sqlx::query(TAKE_WRITE_LOCK_SQL).execute(&mut *tx).await?;

    let mut restored = 0;
    let mut skipped_member_ids = std::collections::BTreeSet::new();
    for row in &rows {
        let deletable = row.feed_id.is_none() && matches!(row.source.as_str(), "manual" | "feed");
        if !deletable {
            return Err(AppError::Other(
                "Diesen Sperrtermin verwaltet ein Sync. Er lässt sich nicht wiederherstellen."
                    .to_string(),
            ));
        }

        let start = chrono::DateTime::parse_from_rfc3339(&row.start_at);
        let end = chrono::DateTime::parse_from_rfc3339(&row.end_at);
        if !matches!((start, end), (Ok(start), Ok(end)) if start <= end) {
            return Err(AppError::Other(
                "Beginn und Ende des Sperrtermins sind ungültig. Er lässt sich nicht wiederherstellen."
                    .to_string(),
            ));
        }

        let taken: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM blockers WHERE id = ?")
            .bind(row.id)
            .fetch_one(&mut *tx)
            .await?;
        if taken != 0 {
            return Err(AppError::Other(
                "Der Sperrtermin ist schon wieder da.".to_string(),
            ));
        }

        // Erst nach den Abbruchgründen: Das Überspringen darf keinen davon verdecken.
        let members: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM members WHERE id = ?")
            .bind(row.member_id)
            .fetch_one(&mut *tx)
            .await?;
        if members == 0 {
            skipped_member_ids.insert(row.member_id);
            continue;
        }

        sqlx::query(
            "INSERT INTO blockers (id, member_id, start_at, end_at, title, note, all_day, \
             feed_uid, source, created_at, recurrence_group_id, manager_notes, feed_id, \
             last_seen_sync) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(row.id)
        .bind(row.member_id)
        .bind(&row.start_at)
        .bind(&row.end_at)
        .bind(&row.title)
        .bind(&row.note)
        .bind(row.all_day)
        .bind(&row.feed_uid)
        .bind(&row.source)
        .bind(&row.created_at)
        .bind(&row.recurrence_group_id)
        .bind(&row.manager_notes)
        .bind(row.feed_id)
        .bind(&row.last_seen_sync)
        .execute(&mut *tx)
        .await?;
        restored += 1;
    }

    if restored == 0 {
        return Err(AppError::Other(
            "Das Mitglied gibt es nicht mehr. Der Sperrtermin lässt sich nicht wiederherstellen."
                .to_string(),
        ));
    }

    tx.commit().await?;
    log::info!(
        "Sperrtermine wiederhergestellt: {restored}, Mitglieder übersprungen: {}",
        skipped_member_ids.len()
    );
    Ok(RestoreBlockersOutcome {
        restored,
        skipped_member_ids: skipped_member_ids.into_iter().collect(),
    })
}

// ---------------------------------------------------------------------------
// Helper: days in month (for monthly recurrence)
// ---------------------------------------------------------------------------

/// BE-ERR-03 / D-09 (Phase 15): returns the number of days in the given month.
/// Replaces the previous `.unwrap().pred_opt().unwrap()` panic chain with
/// proper Result propagation. Errors carry a German message that surfaces
/// as a Toast instead of a process crash.
fn days_in_month(year: i32, month: u32) -> Result<u32> {
    use chrono::Datelike;
    use chrono::NaiveDate;

    let first_next_month = if month == 12 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1)
    };

    let first = first_next_month.ok_or_else(|| {
        AppError::Other(format!("Ungültiges Datum: Jahr {}, Monat {}", year, month))
    })?;

    let last_day = first.pred_opt().ok_or_else(|| {
        AppError::Other(format!(
            "Ungültiges Datum: Jahr {}, Monat {} (kein Vortag berechenbar)",
            year, month
        ))
    })?;

    Ok(last_day.day())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logging::log_scan;
    use sqlx::sqlite::SqlitePoolOptions;
    use sqlx::Row;
    use std::sync::atomic::AtomicBool;

    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        tauri::async_runtime::block_on(fut)
    }

    // -----------------------------------------------------------------------
    // Migration-Datenstatements (FEED-01/04) als Test-Konstanten.
    //
    // setup_pool() migriert immer bis HEAD -- die Datenschritte der Migration
    // (Normalisierung, Merge, Dedupe, Backfill, Catch-all) werden hier daher
    // als eigenstaendig ausfuehrbare SQL-Konstanten nachgebildet und gegen
    // eigens geseedete Pre-Migrations-Zustaende gefahren. Der Drift-Guard-Test
    // unten vergleicht sie (whitespace-normalisiert, robust gegen CRLF/LF- und
    // Einrueckungs-Unterschiede) gegen den ECHTEN Inhalt der Migrationsdatei.
    // -----------------------------------------------------------------------

    const NORMALIZE_WEBCAL_SQL: &str = "UPDATE member_feeds SET url = 'https://' || substr(url, 10) WHERE lower(substr(url, 1, 9)) = 'webcal://';";
    const NORMALIZE_WEBCALS_SQL: &str = "UPDATE member_feeds SET url = 'https://' || substr(url, 11) WHERE lower(substr(url, 1, 10)) = 'webcals://';";
    const MERGE_FILTER_MODE_SQL: &str = "UPDATE member_feeds SET filter_mode = 'all' \
         WHERE filter_mode <> 'all' \
           AND EXISTS ( \
             SELECT 1 FROM member_feeds mf2 \
             WHERE mf2.member_id = member_feeds.member_id \
               AND mf2.url = member_feeds.url \
               AND mf2.id <> member_feeds.id \
               AND mf2.filter_mode = 'all' \
           );";
    const MERGE_LABEL_SQL: &str = "UPDATE member_feeds SET label = ( \
             SELECT group_concat(l, ' + ' ORDER BY l) FROM ( \
                 SELECT DISTINCT mf2.label AS l FROM member_feeds mf2 \
                 WHERE mf2.member_id = member_feeds.member_id \
                   AND mf2.url = member_feeds.url \
                   AND mf2.label <> '' \
             ) \
         ) \
         WHERE member_feeds.id = ( \
             SELECT mf3.id FROM member_feeds mf3 \
             WHERE mf3.member_id = member_feeds.member_id AND mf3.url = member_feeds.url \
             ORDER BY mf3.enabled DESC, mf3.id DESC LIMIT 1 \
         ) \
         AND EXISTS ( \
             SELECT 1 FROM member_feeds mf2 \
             WHERE mf2.member_id = member_feeds.member_id \
               AND mf2.url = member_feeds.url \
               AND mf2.id <> member_feeds.id \
               AND mf2.label <> '' \
               AND mf2.label <> member_feeds.label \
         );";
    const DEDUPE_SQL: &str = "DELETE FROM member_feeds WHERE id NOT IN ( \
             SELECT keep_id FROM ( \
                 SELECT id AS keep_id, \
                        ROW_NUMBER() OVER ( \
                            PARTITION BY member_id, url \
                            ORDER BY enabled DESC, \
                                     CASE WHEN filter_mode = 'all' THEN 0 ELSE 1 END, \
                                     id DESC \
                        ) AS rn \
                 FROM member_feeds \
             ) WHERE rn = 1 \
         );";
    const BACKFILL_SQL: &str = "UPDATE blockers SET feed_id = ( \
             SELECT mf.id FROM member_feeds mf WHERE mf.member_id = blockers.member_id \
         ) \
         WHERE source = 'feed' \
           AND feed_id IS NULL \
           AND (SELECT COUNT(*) FROM member_feeds mf2 WHERE mf2.member_id = blockers.member_id) = 1;";
    const CATCHALL_SQL: &str = "DELETE FROM blockers \
         WHERE source = 'feed' \
           AND feed_id IS NULL \
           AND NOT EXISTS (SELECT 1 FROM member_feeds mf WHERE mf.member_id = blockers.member_id);";
    const CALDAV_INDEX_CREATE_SQL: &str =
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_blockers_caldav_member_uid \
             ON blockers(member_id, feed_uid) WHERE source = 'caldav';";

    /// Kollabiert beliebige Whitespace-Laeufe zu einem Leerzeichen -- macht
    /// den Drift-Vergleich robust gegen CRLF/LF- und Einrueckungs-
    /// Unterschiede zwischen dieser Test-Konstante und der migrations/*.sql-
    /// Datei, ohne die inhaltliche Pruefung selbst abzuschwaechen.
    fn normalize_sql_ws(s: &str) -> String {
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// Guard gegen Drift zwischen den obigen Test-Konstanten und der echten
    /// Migrationsdatei (Kern-Statements: beide Normalisierungs-UPDATEs, beide
    /// Merge-UPDATEs, Dedupe-DELETE, Backfill-UPDATE, Catch-all-DELETE und das
    /// `CREATE UNIQUE INDEX ... WHERE source = 'caldav'`).
    #[test]
    fn migration_sql_statements_match_source_file() {
        let migration = normalize_sql_ws(include_str!(
            "../../migrations/20260722000017_feed_id_and_conditional_get.sql"
        ));
        for (name, stmt) in [
            ("NORMALIZE_WEBCAL_SQL", NORMALIZE_WEBCAL_SQL),
            ("NORMALIZE_WEBCALS_SQL", NORMALIZE_WEBCALS_SQL),
            ("MERGE_FILTER_MODE_SQL", MERGE_FILTER_MODE_SQL),
            ("MERGE_LABEL_SQL", MERGE_LABEL_SQL),
            ("DEDUPE_SQL", DEDUPE_SQL),
            ("BACKFILL_SQL", BACKFILL_SQL),
            ("CATCHALL_SQL", CATCHALL_SQL),
            ("CALDAV_INDEX_CREATE_SQL", CALDAV_INDEX_CREATE_SQL),
        ] {
            let stmt_norm = normalize_sql_ws(stmt);
            assert!(
                migration.contains(&stmt_norm),
                "{} ist (whitespace-normalisiert) nicht mehr wortgleich in der Migrationsdatei enthalten",
                name
            );
        }
    }

    async fn setup_pool() -> sqlx::SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite");
        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .expect("migrations");
        pool
    }

    /// Test 1 (Refactoring-Aequivalenz, leer): Fixture-DB ohne member_feeds ->
    /// sync_all_feeds_inner liefert Ok(SyncResult) mit succeeded=0, failed
    /// leer, cancelled=false.
    #[test]
    fn sync_all_feeds_inner_empty_db_returns_zero_result() {
        block_on(async {
            let pool = setup_pool().await;
            let cancel = AtomicBool::new(false);

            let result = sync_all_feeds_inner(&pool, None, &cancel)
                .await
                .expect("empty-db sync must succeed");

            assert_eq!(result.succeeded, 0);
            assert!(result.failed.is_empty());
            assert!(!result.cancelled);
        });
    }

    /// Test 2 (Cancel-Signal): Fixture-DB mit einem member + member_feed-
    /// Eintrag, cancel VOR dem Aufruf auf true gesetzt -> sync_all_feeds_inner
    /// liefert cancelled=true, succeeded=0 (der Per-Feed-Cancel-Check greift vor
    /// dem ersten Netzwerk-Fetch).
    #[test]
    fn sync_all_feeds_inner_respects_cancel_flag() {
        block_on(async {
            let pool = setup_pool().await;

            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (1, 'M1', 'm1@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("insert member");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES \
                 (1, 1, 'https://feed.test/a.ics', 1)",
            )
            .execute(&pool)
            .await
            .expect("insert feed");

            let cancel = AtomicBool::new(true);

            let result = sync_all_feeds_inner(&pool, None, &cancel)
                .await
                .expect("cancelled sync must still return Ok");

            assert!(result.cancelled, "cancel flag must propagate to result");
            assert_eq!(result.succeeded, 0, "no feed should be processed");
        });
    }

    // -----------------------------------------------------------------------
    // FEED-02 (Task 2): ICS-Parse -> Gruppierung -> Expansion ->
    // FeedOccurrence-Mapping ueber `map_calendar_to_occurrences` -- bewusst
    // netzwerk-/DB-frei (03-05-PLAN.md Task 2e), die Fixture-basierten
    // Einzelfaelle selbst sind bereits in recurrence.rs Task 1 getestet.
    // -----------------------------------------------------------------------

    fn wide_window() -> (
        chrono::DateTime<chrono_tz::Tz>,
        chrono::DateTime<chrono_tz::Tz>,
    ) {
        use chrono::TimeZone;
        let start = chrono_tz::Europe::Berlin
            .with_ymd_and_hms(2020, 1, 1, 0, 0, 0)
            .unwrap();
        let end = chrono_tz::Europe::Berlin
            .with_ymd_and_hms(2030, 1, 1, 0, 0, 0)
            .unwrap();
        (start, end)
    }

    /// Einzeltermin (weder RRULE noch RDATE) behaelt `feed_uid = uid` OHNE
    /// '#'-Suffix (Pitfall 3) -- der Unique-Key aller Bestands-Einzeltermine
    /// darf nicht brechen.
    #[test]
    fn map_calendar_single_event_keeps_uid_without_suffix() {
        let ics = "\
BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
UID:single-event@test\r\n\
DTSTART;TZID=Europe/Berlin:20260602T180000\r\n\
DTEND;TZID=Europe/Berlin:20260602T190000\r\n\
SUMMARY:Einzeltermin\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";
        let calendar: icalendar::Calendar = ics.parse().unwrap();
        let (window_start, window_end) = wide_window();
        let (occurrences, warnings) =
            map_calendar_to_occurrences(&calendar, "Testmitglied", "all", window_start, window_end);

        assert!(warnings.is_empty());
        assert_eq!(occurrences.len(), 1);
        assert_eq!(occurrences[0].feed_uid, "single-event@test");
        assert!(!occurrences[0].feed_uid.contains('#'));
        assert_eq!(occurrences[0].start_at, "2026-06-02T18:00:00.000Z");
        assert_eq!(occurrences[0].end_at, "2026-06-02T19:00:00.000Z");
    }

    /// RRULE-Serie + RECURRENCE-ID-Override (D-05) ueber den vollen
    /// blockers.rs-Pfad: Serien-Okkurrenzen tragen `<UID>#<DATE>`, der
    /// verschobene Termin ersetzt seine Original-Okkurrenz exakt einmal.
    #[test]
    fn map_calendar_rrule_override_produces_suffixed_keys() {
        let ics = "\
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
        let calendar: icalendar::Calendar = ics.parse().unwrap();
        let (window_start, window_end) = wide_window();
        let (occurrences, warnings) =
            map_calendar_to_occurrences(&calendar, "Testmitglied", "all", window_start, window_end);

        assert!(warnings.is_empty());
        assert_eq!(
            occurrences.len(),
            5,
            "Override ERSETZT, erzeugt keine 6. Zeile"
        );
        assert!(
            occurrences.iter().all(|o| o.feed_uid.contains('#')),
            "Serien-Okkurrenzen tragen den '#'-Suffix"
        );
        assert!(
            !occurrences
                .iter()
                .any(|o| o.start_at == "2026-06-09T18:00:00.000Z"),
            "Original-Okkurrenz vom 9.6. muss verdraengt sein"
        );
        let shifted = occurrences
            .iter()
            .find(|o| o.start_at == "2026-06-10T19:00:00.000Z")
            .expect("verschobene Okkurrenz nicht gefunden");
        assert_eq!(shifted.end_at, "2026-06-10T20:00:00.000Z");
        assert_eq!(shifted.title, "Bandprobe (verschoben auf Mittwoch)");
        assert_eq!(
            shifted.feed_uid,
            "weekly-tuesday@test#2026-06-09T18:00:00.000Z"
        );
    }

    /// AVL-01 (06-07): ganztaegige Tagesserie mit `UNTIL=20270131` ohne `Z`
    /// (Google/Apple-Muster) expandiert 62 Tage, das Enddatum inklusiv; die
    /// Serie wird nicht uebersprungen.
    #[test]
    fn map_calendar_until_without_z_allday() {
        let (occurrences, warnings) = map_ics(&["UID:g1
DTSTART;VALUE=DATE:20261201
RRULE:FREQ=DAILY;UNTIL=20270131
SUMMARY:Urlaub"]);
        assert!(warnings.is_empty(), "keine Skip-Warnung: {warnings:?}");
        assert_eq!(occurrences.len(), 62, "01.12.2026 ..= 31.01.2027");
        assert!(
            occurrences
                .iter()
                .any(|o| o.feed_uid == "g1#2026-12-01T00:00:00.000Z"),
            "erster Schluessel stabil"
        );
        assert!(
            occurrences
                .iter()
                .any(|o| o.start_at == "2027-01-31T00:00:00.000Z"),
            "UNTIL-Tag ist inklusiv"
        );
        assert!(
            !occurrences
                .iter()
                .any(|o| o.start_at == "2027-02-01T00:00:00.000Z"),
            "nichts nach dem UNTIL-Tag"
        );
    }

    /// AVL-01: ein schwebender DATE-TIME-UNTIL wird in der DTSTART-Zone
    /// gelesen -- die Instanz vom 05.01.2027 19:00 Berlin ist noch enthalten.
    #[test]
    fn map_calendar_until_floating_datetime_timed() {
        let (occurrences, warnings) = map_ics(&["UID:g2
DTSTART;TZID=Europe/Berlin:20261201T190000
DTEND;TZID=Europe/Berlin:20261201T200000
RRULE:FREQ=WEEKLY;UNTIL=20270105T190000
SUMMARY:Probe"]);
        assert!(warnings.is_empty(), "keine Skip-Warnung: {warnings:?}");
        assert_eq!(occurrences.len(), 6, "01.12. + 5 Wochen bis 05.01.");
        assert!(
            occurrences
                .iter()
                .any(|o| o.start_at == "2027-01-05T19:00:00.000Z"),
            "letzte Instanz am UNTIL-Zeitpunkt"
        );
        assert!(
            !occurrences
                .iter()
                .any(|o| o.start_at == "2027-01-12T19:00:00.000Z"),
            "nichts nach UNTIL"
        );
    }

    /// AVL-01: der Schluessel `UNTIL` wird ohne Beachtung der Gross-/
    /// Kleinschreibung gefunden.
    #[test]
    fn map_calendar_until_lowercase_key() {
        let (occurrences, warnings) = map_ics(&["UID:g3
DTSTART;VALUE=DATE:20261201
RRULE:freq=daily;until=20270131
SUMMARY:Urlaub"]);
        assert!(warnings.is_empty(), "keine Skip-Warnung: {warnings:?}");
        assert_eq!(occurrences.len(), 62);
    }

    /// RDATE-only-Serie (B13, Gegencheck): DTSTART + 2 RDATEs OHNE RRULE
    /// erzeugt 3 Okkurrenzen, alle mit '#'-Suffix (es IST eine Serie).
    #[test]
    fn map_calendar_rdate_only_produces_suffixed_keys() {
        let ics = "\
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
        let calendar: icalendar::Calendar = ics.parse().unwrap();
        let (window_start, window_end) = wide_window();
        let (occurrences, warnings) =
            map_calendar_to_occurrences(&calendar, "Testmitglied", "all", window_start, window_end);

        assert!(warnings.is_empty());
        assert_eq!(
            occurrences.len(),
            3,
            "DTSTART + 2 RDATEs, kein stiller Drop (B13)"
        );
        assert!(occurrences.iter().all(|o| o.feed_uid.contains('#')));
    }

    /// Eine unparsebare RRULE bricht den GESAMTEN Feed-Lauf NICHT ab (D-06):
    /// die gueltige Serie liefert weiterhin Okkurrenzen, die kaputte Serie
    /// erzeugt genau eine Warnung statt eines Panics/Abbruchs.
    #[test]
    fn map_calendar_invalid_rrule_does_not_abort_feed() {
        let ics = "\
BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
UID:broken-rrule@test\r\n\
DTSTART;TZID=Europe/Berlin:20260602T180000\r\n\
DTEND;TZID=Europe/Berlin:20260602T190000\r\n\
RRULE:FREQ=BOGUS\r\n\
SUMMARY:Kaputte Serie\r\n\
END:VEVENT\r\n\
BEGIN:VEVENT\r\n\
UID:valid-rrule@test\r\n\
DTSTART;TZID=Europe/Berlin:20260603T180000\r\n\
DTEND;TZID=Europe/Berlin:20260603T190000\r\n\
RRULE:FREQ=WEEKLY;COUNT=2\r\n\
SUMMARY:Gueltige Serie\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";
        let calendar: icalendar::Calendar = ics.parse().unwrap();
        let (window_start, window_end) = wide_window();
        let (occurrences, warnings) =
            map_calendar_to_occurrences(&calendar, "Testmitglied", "all", window_start, window_end);

        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("Kaputte Serie"));
        assert_eq!(
            occurrences.len(),
            2,
            "die gueltige Serie muss trotz der kaputten Nachbar-Serie ihre 2 Okkurrenzen liefern"
        );
        assert!(occurrences
            .iter()
            .all(|o| o.feed_uid.starts_with("valid-rrule@test#")));
    }

    /// D-07: der Warntext fuer eine uebersprungene Serie ist exakt der UI-SPEC-
    /// Text (echte Umlaute, Gedankenstrich U+2013, kein Schlusspunkt).
    #[test]
    fn skip_warning_text_d07() {
        let (_occ, warnings) = map_ics(&["UID:broken@test
DTSTART;TZID=Europe/Berlin:20270602T180000
DTEND;TZID=Europe/Berlin:20270602T190000
RRULE:FREQ=BOGUS
SUMMARY:Kaputte Serie"]);
        assert_eq!(
            warnings,
            vec![
                "Serie 'Kaputte Serie' übersprungen: Wiederholungsregel nicht unterstützt \u{2013} vorhandene Sperrtermine bleiben erhalten"
                    .to_string()
            ]
        );
    }

    /// FEED-06: DTSTART+DURATION (PT2H) OHNE DTEND ergibt Ende = Start + 2h --
    /// greift VOR dem bisherigen 1h-Fallback.
    #[test]
    fn map_calendar_duration_branch_before_fallback() {
        let ics = "\
BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
UID:duration-event@test\r\n\
DTSTART;TZID=Europe/Berlin:20260602T180000\r\n\
DURATION:PT2H\r\n\
SUMMARY:Langes Konzert\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";
        let calendar: icalendar::Calendar = ics.parse().unwrap();
        let (window_start, window_end) = wide_window();
        let (occurrences, warnings) =
            map_calendar_to_occurrences(&calendar, "Testmitglied", "all", window_start, window_end);

        assert!(warnings.is_empty());
        assert_eq!(occurrences.len(), 1);
        assert_eq!(occurrences[0].start_at, "2026-06-02T18:00:00.000Z");
        assert_eq!(
            occurrences[0].end_at, "2026-06-02T20:00:00.000Z",
            "DURATION PT2H muss VOR dem 1h-Fallback greifen"
        );
    }

    /// SEC-04: ein VEVENT mit uebergrosser DURATION darf nicht paniken, sondern
    /// bekommt das D-03-Fallback-Ende (Start + 1 h); das Nachbar-VEVENT bleibt
    /// unberuehrt. Ruft `map_calendar_to_occurrences` bewusst DIREKT (nicht ueber
    /// `guard_mapping`), sonst bliebe ein Revert hinter `catch_unwind` gruen.
    #[test]
    fn duration_overflow_map_calendar_repairs_end() {
        let ics = "\
BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
UID:overflow@test\r\n\
DTSTART:20270101T100000Z\r\n\
DURATION:P100000000D\r\n\
SUMMARY:Overflow\r\n\
END:VEVENT\r\n\
BEGIN:VEVENT\r\n\
UID:normal@test\r\n\
DTSTART:20270102T100000Z\r\n\
DTEND:20270102T120000Z\r\n\
SUMMARY:Normal\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";
        let calendar: icalendar::Calendar = ics.parse().unwrap();
        let (window_start, window_end) = wide_window();
        let (occurrences, _warnings) =
            map_calendar_to_occurrences(&calendar, "Testmitglied", "all", window_start, window_end);

        assert_eq!(occurrences.len(), 2);
        let overflow = occurrences
            .iter()
            .find(|o| o.feed_uid == "overflow@test")
            .expect("Overflow-Termin muss gemappt werden");
        assert_eq!(overflow.start_at, "2027-01-01T11:00:00.000Z");
        assert_eq!(
            overflow.end_at, "2027-01-01T12:00:00.000Z",
            "uebergrosse DURATION -> Start + 1 h (D-03)"
        );
    }

    // -----------------------------------------------------------------------
    // AVL-05 (D-01..D-04): kaputte Endzeiten werden an EINER Stelle repariert.
    // Alle Tests laufen ueber `map_calendar_to_occurrences` (nie ueber
    // `guard_mapping`) und pruefen die exakten gespeicherten Strings.
    // -----------------------------------------------------------------------

    /// Baut aus VEVENT-Bodies (eine Eigenschaft je Zeile) einen ICS-Kalender.
    fn ics_with(events: &[&str]) -> String {
        let mut ics = String::from("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n");
        for body in events {
            ics.push_str("BEGIN:VEVENT\r\n");
            for line in body.lines() {
                ics.push_str(line.trim());
                ics.push_str("\r\n");
            }
            ics.push_str("END:VEVENT\r\n");
        }
        ics.push_str("END:VCALENDAR\r\n");
        ics
    }

    fn map_ics(events: &[&str]) -> (Vec<FeedOccurrence>, Vec<String>) {
        let calendar: icalendar::Calendar = ics_with(events).parse().unwrap();
        let (window_start, window_end) = wide_window();
        map_calendar_to_occurrences(&calendar, "Testmitglied", "all", window_start, window_end)
    }

    /// D-18: ein Panic im Mapping wird zum Feed-Fehler "Interner Fehler ...".
    #[test]
    fn mapping_panic_guard_turns_panic_into_feed_error() {
        let result = guard_mapping(|| -> usize { panic!("boom") });
        let err = result.expect_err("Panic muss zu Err werden");
        assert!(err.starts_with("Interner Fehler"), "{err}");
    }

    #[test]
    fn mapping_panic_guard_passes_value_through() {
        assert_eq!(guard_mapping(|| 7usize), Ok(7));
    }

    const ONE_REPAIRED: &str = "1 Termin mit ungültiger Endzeit korrigiert";

    /// D-01: timed DTEND vor DTSTART -> Start + 1 h, nie getauscht, gezaehlt.
    #[test]
    fn compute_end_timed_dtend_before_start() {
        let (occ, warnings) = map_ics(&["UID:a@test
DTSTART;TZID=Europe/Berlin:20270115T200000
DTEND;TZID=Europe/Berlin:20270115T180000"]);
        assert_eq!(occ.len(), 1);
        assert_eq!(occ[0].start_at, "2027-01-15T20:00:00.000Z");
        assert_eq!(occ[0].end_at, "2027-01-15T21:00:00.000Z");
        assert_eq!(warnings, vec![ONE_REPAIRED.to_string()]);
    }

    /// D-01: DTEND == DTSTART (timed) -> Start + 1 h.
    #[test]
    fn compute_end_timed_dtend_equal_start() {
        let (occ, warnings) = map_ics(&["UID:a@test
DTSTART;TZID=Europe/Berlin:20270115T200000
DTEND;TZID=Europe/Berlin:20270115T200000"]);
        assert_eq!(occ[0].end_at, "2027-01-15T21:00:00.000Z");
        assert_eq!(warnings, vec![ONE_REPAIRED.to_string()]);
    }

    /// D-03: negative DURATION -> Fallback Start + 1 h.
    #[test]
    fn compute_end_negative_duration() {
        let (occ, warnings) = map_ics(&["UID:a@test
DTSTART;TZID=Europe/Berlin:20270115T200000
DURATION:-PT1H"]);
        assert_eq!(occ[0].end_at, "2027-01-15T21:00:00.000Z");
        assert_eq!(warnings, vec![ONE_REPAIRED.to_string()]);
    }

    /// D-03: DURATION null -> Fallback Start + 1 h.
    #[test]
    fn compute_end_zero_duration() {
        let (occ, warnings) = map_ics(&["UID:a@test
DTSTART;TZID=Europe/Berlin:20270115T200000
DURATION:PT0S"]);
        assert_eq!(occ[0].end_at, "2027-01-15T21:00:00.000Z");
        assert_eq!(warnings, vec![ONE_REPAIRED.to_string()]);
    }

    /// D-02: ganztaegig DTEND == DTSTART -> Eintages-Blocker, still (nicht gezaehlt).
    #[test]
    fn compute_end_allday_dtend_equal_start_silent() {
        let (occ, warnings) = map_ics(&["UID:a@test
DTSTART;VALUE=DATE:20270115
DTEND;VALUE=DATE:20270115"]);
        assert_eq!(occ[0].start_at, "2027-01-15T00:00:00.000Z");
        assert_eq!(occ[0].end_at, "2027-01-15T23:59:59.000Z");
        assert!(
            warnings.is_empty(),
            "D-02 wird nicht gezaehlt: {warnings:?}"
        );
    }

    /// D-03: ganztaegig DTEND < DTSTART -> Ganztags-Fallback, gezaehlt.
    #[test]
    fn compute_end_allday_dtend_before_start_counted() {
        let (occ, warnings) = map_ics(&["UID:a@test
DTSTART;VALUE=DATE:20270115
DTEND;VALUE=DATE:20270110"]);
        assert_eq!(occ[0].end_at, "2027-01-15T23:59:59.000Z");
        assert_eq!(warnings, vec![ONE_REPAIRED.to_string()]);
    }

    /// Invariante ueber einen gemischten Feed: JEDE Okkurrenz hat als gespeicherter
    /// Berlin-Wallclock-String end > start (so vergleicht conflicts.rs), Endjahr
    /// <= 9999 (kein '+'-Praefix). Deckt die Oktober-Wiederholstunde ab.
    #[test]
    fn compute_end_never_inverted_mixed_feed() {
        let (occ, _warnings) = map_ics(&[
            // 1-6: D-01/D-02/D-03-Faelle
            "UID:before@test
DTSTART;TZID=Europe/Berlin:20270115T200000
DTEND;TZID=Europe/Berlin:20270115T180000",
            "UID:equal@test
DTSTART;TZID=Europe/Berlin:20270115T200000
DTEND;TZID=Europe/Berlin:20270115T200000",
            "UID:negdur@test
DTSTART;TZID=Europe/Berlin:20270115T200000
DURATION:-PT1H",
            "UID:zerodur@test
DTSTART;TZID=Europe/Berlin:20270115T200000
DURATION:PT0S",
            "UID:adequal@test
DTSTART;VALUE=DATE:20270115
DTEND;VALUE=DATE:20270115",
            "UID:adbefore@test
DTSTART;VALUE=DATE:20270115
DTEND;VALUE=DATE:20270110",
            // 7: Serien-Master mit DTEND vor DTSTART
            "UID:seriesbad@test
DTSTART;TZID=Europe/Berlin:20270201T200000
DTEND;TZID=Europe/Berlin:20270201T180000
RRULE:FREQ=WEEKLY;COUNT=3",
            // 8-10: Oktober-Wiederholstunde (02:00-03:00 doppelt)
            "UID:octsingle@test
DTSTART:20271031T003000Z
DTEND:20271031T011500Z",
            "UID:octnoend@test
DTSTART:20271031T003000Z",
            "UID:octseries@test
DTSTART:20271024T003000Z
DTEND:20271024T011500Z
RRULE:FREQ=WEEKLY;COUNT=2",
            // 11-12: Serien, deren Spanne ueber Jahr 9999 hinausreichen wuerde
            "UID:yearlytimed@test
DTSTART:20000101T100000Z
DTEND:99991231T100000Z
RRULE:FREQ=YEARLY",
            "UID:yearlyallday@test
DTSTART;VALUE=DATE:20000101
DTEND;VALUE=DATE:99991231
RRULE:FREQ=YEARLY",
            // 13-14: Einzeltermine am Rand von Jahr 9999
            "UID:edge@test
DTSTART;TZID=Europe/Berlin:99991231T233000",
            "UID:beyond@test
DTSTART:99991231T230000Z",
        ]);

        assert!(!occ.is_empty());
        for o in &occ {
            assert!(
                o.end_at.as_str() > o.start_at.as_str(),
                "{}: end {} <= start {}",
                o.feed_uid,
                o.end_at,
                o.start_at
            );
            assert!(!o.end_at.starts_with('+'), "{}: {}", o.feed_uid, o.end_at);
            assert_eq!(o.end_at.len(), 24, "{}: {}", o.feed_uid, o.end_at);
            assert!(
                o.end_at.as_str() <= "9999-12-31T23:59:59.999Z",
                "{}: {}",
                o.feed_uid,
                o.end_at
            );
        }

        let by_uid = |uid: &str| -> Vec<&FeedOccurrence> {
            occ.iter().filter(|o| o.feed_uid.starts_with(uid)).collect()
        };
        let oct_single = by_uid("octsingle@test");
        assert_eq!(oct_single[0].start_at, "2027-10-31T02:30:00.000Z");
        assert_eq!(oct_single[0].end_at, "2027-10-31T03:15:00.000Z");
        let oct_noend = by_uid("octnoend@test");
        assert_eq!(oct_noend[0].end_at, "2027-10-31T03:30:00.000Z");
        let oct_series = by_uid("octseries@test");
        let inst = oct_series
            .iter()
            .find(|o| o.start_at == "2027-10-31T02:30:00.000Z")
            .expect("Instanz vom 31.10.");
        assert_eq!(inst.end_at, "2027-10-31T03:15:00.000Z");
        let edge = by_uid("edge@test");
        assert_eq!(edge[0].end_at, "9999-12-31T23:59:59.000Z");
        assert!(
            by_uid("beyond@test").is_empty(),
            "Start in Jahr 10000 -> keine Okkurrenz"
        );
    }

    /// Serien-Spanne ueber Jahr 9999: Fallback-Spanne EINMAL pro Serie, einmal
    /// gezaehlt (Serien-Ebene), jede Instanz Start + 1 h.
    #[test]
    fn series_span_year_cap_counted_once() {
        let (occ, warnings) = map_ics(&["UID:yearly@test
DTSTART:20000101T100000Z
DTEND:99991231T100000Z
RRULE:FREQ=YEARLY"]);
        assert!(occ.len() >= 5, "mehrere Instanzen im Fenster erwartet");
        for o in &occ {
            assert_eq!(
                o.end_at,
                o.start_at.replace("T11:00:00", "T12:00:00"),
                "Instanz {} muss Start + 1 h enden",
                o.feed_uid
            );
        }
        assert_eq!(warnings, vec![ONE_REPAIRED.to_string()]);
    }

    /// Schicht (b): ein Instanz-Ende nach Jahr 9999 wird relativ zum Instanz-Start
    /// ersetzt und als repariert gemeldet; ein normales Ende bleibt unberuehrt.
    #[test]
    fn cap_instance_end_caps_year_beyond_9999() {
        use chrono::TimeZone;
        let berlin = chrono_tz::Europe::Berlin;
        let make = |end: chrono::DateTime<chrono_tz::Tz>| crate::recurrence::Occurrence {
            key: "k".to_string(),
            title: "t".to_string(),
            start: berlin.with_ymd_and_hms(2027, 1, 1, 10, 0, 0).unwrap(),
            end,
        };
        let far = berlin.with_ymd_and_hms(10025, 3, 1, 10, 0, 0).unwrap();

        let (timed, repaired) = cap_instance_end(make(far), false);
        assert!(repaired);
        assert_eq!(
            timed.end,
            berlin.with_ymd_and_hms(2027, 1, 1, 11, 0, 0).unwrap()
        );

        let (all_day, repaired) = cap_instance_end(make(far), true);
        assert!(repaired);
        assert_eq!(
            all_day.end,
            berlin.with_ymd_and_hms(2027, 1, 1, 23, 59, 59).unwrap()
        );

        let normal_end = berlin.with_ymd_and_hms(2027, 1, 1, 12, 0, 0).unwrap();
        let (unchanged, repaired) = cap_instance_end(make(normal_end), false);
        assert!(!repaired);
        assert_eq!(unchanged.end, normal_end);
    }

    // -----------------------------------------------------------------------
    // AVL-07: ganztaegige Enden in Kalendertagen (DST-Tage haben 23/25 Stunden)
    // -----------------------------------------------------------------------

    /// Schickt ein gemapptes Feed-Ereignis durch den iCloud-Push-Pfad
    /// (`compute_segments` -> `build_segment_ics`) und liefert den ICS-Text.
    /// Die Strings stammen aus dem Mapping, nie handgeschrieben (Naht-Test).
    fn push_ics_for(occ: &FeedOccurrence) -> String {
        let segments = crate::caldav::push::compute_segments(&[(
            occ.start_at.clone(),
            occ.end_at.clone(),
            "MM".to_string(),
            occ.all_day,
        )]);
        assert_eq!(segments.len(), 1, "genau ein Segment erwartet");
        let seg = &segments[0];
        crate::caldav::push::build_segment_ics("seg@test", "MM", &seg.start, &seg.end, seg.all_day)
            .expect("ICS muss gebaut werden")
    }

    /// AVL-07: DURATION:P1D am Tag vor der Sommerzeit endet am selben Kalendertag
    /// 23:59:59 (vorher: Folgetag 00:00:00 -> 2-Tages-Blocker im iCloud-Push).
    #[test]
    fn allday_duration_p1d_before_spring_dst() {
        let (occ, warnings) = map_ics(&["UID:d1@test
DTSTART;VALUE=DATE:20270327
DURATION:P1D"]);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(occ.len(), 1);
        assert_eq!(occ[0].start_at, "2027-03-27T00:00:00.000Z");
        assert_eq!(occ[0].end_at, "2027-03-27T23:59:59.000Z");
    }

    /// AVL-07: P3D zaehlt Kalendertage (nicht 72 h): dritter Tag 23:59:59.
    #[test]
    fn allday_duration_p3d() {
        let (occ, warnings) = map_ics(&["UID:d3@test
DTSTART;VALUE=DATE:20270115
DURATION:P3D"]);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(occ[0].end_at, "2027-01-17T23:59:59.000Z");
    }

    /// AVL-07: PT36H wird auf ganze Kalendertage aufgerundet (ceil) -> 2 Tage.
    #[test]
    fn allday_duration_pt36h_rounds_up() {
        let (occ, warnings) = map_ics(&["UID:d36@test
DTSTART;VALUE=DATE:20270115
DURATION:PT36H"]);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(occ[0].end_at, "2027-01-16T23:59:59.000Z");
    }

    /// AVL-07 Naht: das gemappte P1D-Ende ergibt im iCloud-Push DTEND = Start + 1 Tag.
    #[test]
    fn allday_duration_push_seam_single_day() {
        let (occ, _w) = map_ics(&["UID:d1s@test
DTSTART;VALUE=DATE:20270327
DURATION:P1D"]);
        assert_eq!(occ.len(), 1);
        assert!(occ[0].all_day);
        let ics = push_ics_for(&occ[0]);
        assert!(ics.contains("DTSTART;VALUE=DATE:20270327"), "{ics}");
        assert!(ics.contains("DTEND;VALUE=DATE:20270328"), "{ics}");
        assert!(!ics.contains("20270329"), "{ics}");
    }

    /// Findet die Instanz einer Serie anhand ihres gemappten Starts.
    fn instance_at<'a>(occ: &'a [FeedOccurrence], start_at: &str) -> &'a FeedOccurrence {
        occ.iter()
            .find(|o| o.start_at == start_at)
            .unwrap_or_else(|| panic!("Instanz {start_at} fehlt"))
    }

    /// AVL-07: ganztaegige Serie ueber den Sommerzeit-Wechsel (23-h-Tag): jede
    /// Instanz endet an IHREM Kalendertag um 23:59:59 (vorher 29.03. 00:59:59).
    #[test]
    fn dst_allday_series_spring() {
        let (occ, warnings) = map_ics(&["UID:dstspring@test
DTSTART;VALUE=DATE:20270326
DTEND;VALUE=DATE:20270327
RRULE:FREQ=DAILY;COUNT=4"]);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(occ.len(), 4);
        assert_eq!(
            instance_at(&occ, "2027-03-28T00:00:00.000Z").end_at,
            "2027-03-28T23:59:59.000Z"
        );
        assert_eq!(
            instance_at(&occ, "2027-03-26T00:00:00.000Z").end_at,
            "2027-03-26T23:59:59.000Z"
        );
    }

    /// AVL-07: Herbst-Wechsel (25-h-Tag): Instanz vom 31.10. endet 31.10. 23:59:59
    /// (vorher 22:59:59).
    #[test]
    fn dst_allday_series_autumn() {
        let (occ, warnings) = map_ics(&["UID:dstautumn@test
DTSTART;VALUE=DATE:20271030
DTEND;VALUE=DATE:20271031
RRULE:FREQ=DAILY;COUNT=4"]);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            instance_at(&occ, "2027-10-31T00:00:00.000Z").end_at,
            "2027-10-31T23:59:59.000Z"
        );
    }

    /// AVL-07: mehrtaegige ganztaegige Serie (2 Tage): Instanz ab 27.03. endet am
    /// zweiten Tag (28.03.) 23:59:59, nicht erst am 29.03. um 00:59:59.
    #[test]
    fn dst_allday_multiday_series() {
        let (occ, warnings) = map_ics(&["UID:dstmulti@test
DTSTART;VALUE=DATE:20270320
DTEND;VALUE=DATE:20270322
RRULE:FREQ=WEEKLY;COUNT=3"]);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            instance_at(&occ, "2027-03-20T00:00:00.000Z").end_at,
            "2027-03-21T23:59:59.000Z"
        );
        assert_eq!(
            instance_at(&occ, "2027-03-27T00:00:00.000Z").end_at,
            "2027-03-28T23:59:59.000Z"
        );
    }

    /// AVL-07 Naht: die Instanz vom 28.03. ergibt im iCloud-Push DTEND 29.03.
    /// (nicht 30.03. -> kein 2-Tages-Blocker).
    #[test]
    fn dst_allday_series_push_seam() {
        let (occ, _w) = map_ics(&["UID:dstseam@test
DTSTART;VALUE=DATE:20270326
DTEND;VALUE=DATE:20270327
RRULE:FREQ=DAILY;COUNT=4"]);
        let ics = push_ics_for(instance_at(&occ, "2027-03-28T00:00:00.000Z"));
        assert!(ics.contains("DTSTART;VALUE=DATE:20270328"), "{ics}");
        assert!(ics.contains("DTEND;VALUE=DATE:20270329"), "{ics}");
        assert!(!ics.contains("20270330"), "{ics}");
    }

    /// RESEARCH A1: timed Serien behalten die exakte Dauer (Start + 2 h), auch
    /// ueber den Sommerzeit-Wechsel.
    #[test]
    fn dst_timed_series_keeps_exact_duration() {
        let (occ, warnings) = map_ics(&["UID:dsttimed@test
DTSTART;TZID=Europe/Berlin:20270326T190000
DTEND;TZID=Europe/Berlin:20270326T210000
RRULE:FREQ=DAILY;COUNT=4"]);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(occ.len(), 4);
        for (day, end_day) in [("26", "26"), ("27", "27"), ("28", "28"), ("29", "29")] {
            let inst = instance_at(&occ, &format!("2027-03-{day}T19:00:00.000Z"));
            assert_eq!(inst.end_at, format!("2027-03-{end_day}T21:00:00.000Z"));
        }
    }

    /// AVL-07 + Schicht (a): eine ganztaegige Serie mit Spanne bis Jahr 9999 bekommt
    /// die Eintages-Fallback-Spanne aus dem jahr-geprueften Master-Ende: jede Instanz
    /// endet an ihrem eigenen Tag, kein '+'-Praefix, Jahr <= 9999. Die Warnung zaehlt
    /// EINMAL (Serien-Ebene); wuerde die Spanne aus dem rohen Ende gebaut, zaehlte
    /// nur `cap_instance_end` -- pro Instanz.
    #[test]
    fn dst_allday_series_year_cap() {
        let (occ, warnings) = map_ics(&["UID:adcap@test
DTSTART;VALUE=DATE:20000101
DTEND;VALUE=DATE:99991231
RRULE:FREQ=YEARLY"]);
        assert!(occ.len() >= 5, "mehrere Instanzen im Fenster erwartet");
        for o in &occ {
            assert_eq!(o.end_at.len(), 24, "{}", o.end_at);
            assert!(!o.end_at.starts_with('+'), "{}", o.end_at);
            assert_eq!(
                o.end_at,
                format!("{}T23:59:59.000Z", &o.start_at[..10]),
                "Instanz {} muss an ihrem eigenen Tag enden",
                o.start_at
            );
        }
        assert_eq!(warnings, vec![ONE_REPAIRED.to_string()]);
    }

    /// D-04: drei reparierte Termine + ein D-02-Termin (nicht gezaehlt) -> genau
    /// EINE Warnung mit Plural.
    #[test]
    fn invalid_end_warning_counts_per_feed() {
        let (_occ, warnings) = map_ics(&[
            "UID:a@test
DTSTART;TZID=Europe/Berlin:20270115T200000
DTEND;TZID=Europe/Berlin:20270115T180000",
            "UID:b@test
DTSTART;TZID=Europe/Berlin:20270116T200000
DURATION:-PT1H",
            "UID:c@test
DTSTART;TZID=Europe/Berlin:20270117T200000
DURATION:P100000000D",
            "UID:d@test
DTSTART;VALUE=DATE:20270118
DTEND;VALUE=DATE:20270118",
            "UID:e@test
DTSTART;TZID=Europe/Berlin:20270119T200000
DTEND;TZID=Europe/Berlin:20270119T220000",
        ]);
        assert_eq!(
            warnings,
            vec!["3 Termine mit ungültiger Endzeit korrigiert".to_string()]
        );
    }

    /// D-04: Singular bei genau einem reparierten Termin.
    #[test]
    fn invalid_end_warning_singular() {
        let (_occ, warnings) = map_ics(&["UID:a@test
DTSTART;TZID=Europe/Berlin:20270115T200000
DTEND;TZID=Europe/Berlin:20270115T180000"]);
        assert_eq!(warnings, vec!["1 Termin mit ungültiger Endzeit korrigiert"]);
    }

    // -----------------------------------------------------------------------
    // FEED-10 (Task 3, AUD-062): Skip-Zaehler zaehlt nur aktive Mitglieder.
    // -----------------------------------------------------------------------

    /// Seed: 2 aktive Mitglieder (1 mit Feed, 1 ohne) + 1 INAKTIVES Mitglied
    /// ohne Feed. Der Helper muss 1 liefern (nur das aktive feedlose
    /// Mitglied), nicht 2 -- ein inaktives Mitglied darf die aktive Population
    /// weder als "hat Feed" noch als "hat kein Feed" mitzaehlen.
    #[test]
    fn skipped_no_feed_counts_only_active() {
        block_on(async {
            let pool = setup_pool().await;

            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES \
                 (1, 'Aktiv-mit-Feed', 'a@test.local', 1), \
                 (2, 'Aktiv-ohne-Feed', 'b@test.local', 1), \
                 (3, 'Inaktiv-ohne-Feed', 'c@test.local', 0)",
            )
            .execute(&pool)
            .await
            .expect("insert members");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES \
                 (10, 1, 'https://a.test/f.ics', 1)",
            )
            .execute(&pool)
            .await
            .expect("insert feed");

            let skipped = count_skipped_no_feed(&pool)
                .await
                .expect("count_skipped_no_feed must succeed");

            assert_eq!(
                skipped, 1,
                "nur das aktive feedlose Mitglied zaehlt, nicht 2"
            );
        });
    }

    /// Zusatz-Regressionsprobe fuer den eigentlichen AUD-062-Bug: ein
    /// INAKTIVES Mitglied MIT (weiterhin enabled) Feed darf die aktive
    /// Population nicht verfaelschen -- ohne den `m.active = 1`-Join in der
    /// "Mitglieder-mit-Feeds"-COUNT wuerde dieses Mitglied den Skip-Zaehler
    /// faelschlich senken, obwohl es gar nicht Teil der aktiven Population ist.
    #[test]
    fn skipped_no_feed_ignores_inactive_member_with_feed() {
        block_on(async {
            let pool = setup_pool().await;

            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES \
                 (1, 'Aktiv-ohne-Feed', 'a@test.local', 1), \
                 (2, 'Inaktiv-mit-Feed', 'b@test.local', 0)",
            )
            .execute(&pool)
            .await
            .expect("insert members");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES \
                 (20, 2, 'https://b.test/f.ics', 1)",
            )
            .execute(&pool)
            .await
            .expect("insert feed (inactive member)");

            let skipped = count_skipped_no_feed(&pool)
                .await
                .expect("count_skipped_no_feed must succeed");

            assert_eq!(
                skipped, 1,
                "das inaktive Mitglied MIT Feed darf die aktive Population nicht verfaelschen"
            );
        });
    }

    // -----------------------------------------------------------------------
    // FEED-01/04: feed_id-Migration + Generation-Delete + ersatz-gedeckter
    // Legacy-Cleanup.
    // -----------------------------------------------------------------------

    /// Post-Migrations-Schema mit feed_id = NULL-Blockern seeden. Faelle:
    /// Mitglied mit 1 ENABLED Feed und Mitglied mit 1 DISABLED Feed (B2!) --
    /// beide werden backfilled. Zusaetzlich Fidelitaets-Assert (Befund 3c):
    /// PRAGMA foreign_keys liefert 1 auf dem Test-Pool.
    #[test]
    fn feed_id_migration_backfill_single_feed() {
        block_on(async {
            let pool = setup_pool().await;

            let fk: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
                .fetch_one(&pool)
                .await
                .expect("pragma foreign_keys");
            assert_eq!(fk, 1, "FK-Enforcement muss per sqlx-Default AN sein");

            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (1, 'A', 'a@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member a");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES (10, 1, 'https://a.test/f.ics', 1)",
            )
            .execute(&pool)
            .await
            .expect("feed a (enabled)");
            sqlx::query(
                "INSERT INTO blockers (member_id, start_at, end_at, title, source, feed_uid) \
                 VALUES (1, '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'A Blocker', 'feed', 'uid-a')",
            )
            .execute(&pool)
            .await
            .expect("blocker a");

            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (2, 'B', 'b@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member b");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES (20, 2, 'https://b.test/f.ics', 0)",
            )
            .execute(&pool)
            .await
            .expect("feed b (disabled)");
            sqlx::query(
                "INSERT INTO blockers (member_id, start_at, end_at, title, source, feed_uid) \
                 VALUES (2, '2026-06-02T00:00:00.000Z', '2026-06-02T23:59:59.000Z', 'B Blocker', 'feed', 'uid-b')",
            )
            .execute(&pool)
            .await
            .expect("blocker b");

            sqlx::query(BACKFILL_SQL)
                .execute(&pool)
                .await
                .expect("backfill");

            let feed_id_a: Option<i64> =
                sqlx::query_scalar("SELECT feed_id FROM blockers WHERE feed_uid = 'uid-a'")
                    .fetch_one(&pool)
                    .await
                    .expect("select a");
            assert_eq!(
                feed_id_a,
                Some(10),
                "enabled Single-Feed muss backfilled werden"
            );

            let feed_id_b: Option<i64> =
                sqlx::query_scalar("SELECT feed_id FROM blockers WHERE feed_uid = 'uid-b'")
                    .fetch_one(&pool)
                    .await
                    .expect("select b");
            assert_eq!(
                feed_id_b,
                Some(20),
                "auch ein DISABLED Single-Feed ist die eindeutige Herkunft (B2)"
            );
        });
    }

    /// Vier Konstellationen: Normalisierung -> Merge (3a filter_mode-Hebung,
    /// 3b Label-Verkettung) -> Dedupe. Da das HEAD-Schema den
    /// idx_member_feeds_member_url-Index bereits enthaelt, wird er zuerst
    /// gedroppt (repliziert die reale Pre-Dedupe-Reihenfolge) und am Ende
    /// wieder angelegt.
    #[test]
    fn feed_dedupe_normalizes_merges_and_keeps_best_row() {
        block_on(async {
            let pool = setup_pool().await;

            sqlx::query("DROP INDEX idx_member_feeds_member_url")
                .execute(&pool)
                .await
                .expect("drop unique index (Pre-Dedupe-Zustand replizieren)");

            // Mitglied A: disabled webcal-Variante (id 10, label 'Privat') +
            // enabled https (id 25, all_day, leeres Label).
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (1, 'A', 'a@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member a");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled, filter_mode, label) VALUES \
                 (10, 1, 'webcal://x/a.ics', 0, 'all', 'Privat'), \
                 (25, 1, 'https://x/a.ics', 1, 'all_day', '')",
            )
            .execute(&pool)
            .await
            .expect("feeds a");
            // Legacy-NULL-Blocker fuer Mitglied A (Kaskaden-Invarianz-Probe).
            sqlx::query(
                "INSERT INTO blockers (member_id, start_at, end_at, title, source, feed_uid) \
                 VALUES (1, '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'A Legacy', 'feed', 'uid-a-legacy')",
            )
            .execute(&pool)
            .await
            .expect("legacy blocker a");

            // Mitglied B: zwei enabled Feeds, gleiche normalisierte URL,
            // filter_mode 'all_day' (30) vs 'all' (40).
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (2, 'B', 'b@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member b");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled, filter_mode, label) VALUES \
                 (30, 2, 'https://y/b.ics', 1, 'all_day', ''), \
                 (40, 2, 'https://y/b.ics', 1, 'all', '')",
            )
            .execute(&pool)
            .await
            .expect("feeds b");

            // Mitglied C: zwei attribut-identische Zeilen (50, 60) -> MAX-id-Tie-Break.
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (3, 'C', 'c@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member c");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled, filter_mode, label) VALUES \
                 (50, 3, 'https://z/c.ics', 1, 'all', ''), \
                 (60, 3, 'https://z/c.ics', 1, 'all', '')",
            )
            .execute(&pool)
            .await
            .expect("feeds c");

            // Mitglied D (Teil-3d-Realfall): zwei verschiedene nicht-leere Labels.
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (4, 'D', 'd@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member d");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled, filter_mode, label) VALUES \
                 (70, 4, 'webcal://x/d.ics', 1, 'all', 'Handy-Kalender'), \
                 (80, 4, 'https://x/d.ics', 1, 'all', 'Arbeit')",
            )
            .execute(&pool)
            .await
            .expect("feeds d");

            sqlx::query(NORMALIZE_WEBCAL_SQL)
                .execute(&pool)
                .await
                .expect("normalize webcal");
            sqlx::query(NORMALIZE_WEBCALS_SQL)
                .execute(&pool)
                .await
                .expect("normalize webcals");
            sqlx::query(MERGE_FILTER_MODE_SQL)
                .execute(&pool)
                .await
                .expect("merge filter_mode (3a)");
            sqlx::query(MERGE_LABEL_SQL)
                .execute(&pool)
                .await
                .expect("merge label (3b)");

            let legacy_before: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM blockers WHERE feed_uid = 'uid-a-legacy'")
                    .fetch_one(&pool)
                    .await
                    .expect("legacy count before dedupe");
            assert_eq!(legacy_before, 1);

            sqlx::query(DEDUPE_SQL)
                .execute(&pool)
                .await
                .expect("dedupe");

            // Kaskaden-Invariante: Dedupe VOR Backfill kann nichts kaskadieren --
            // die Legacy-NULL-Zeile existiert unveraendert.
            let legacy_after_dedupe: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM blockers WHERE feed_uid = 'uid-a-legacy'")
                    .fetch_one(&pool)
                    .await
                    .expect("legacy count after dedupe");
            assert_eq!(
                legacy_after_dedupe, 1,
                "Dedupe VOR Backfill darf nichts kaskadieren (jedes feed_id ist noch NULL)"
            );

            sqlx::query(BACKFILL_SQL)
                .execute(&pool)
                .await
                .expect("backfill");

            // A4-Regression: Single-Feed nach Dedupe -> Legacy traegt feed_id=25.
            let legacy_feed_id: Option<i64> =
                sqlx::query_scalar("SELECT feed_id FROM blockers WHERE feed_uid = 'uid-a-legacy'")
                    .fetch_one(&pool)
                    .await
                    .expect("legacy feed_id after backfill");
            assert_eq!(legacy_feed_id, Some(25));

            // Konstellation A: genau 1 Zeile, id=25, url https, filter_mode='all', label='Privat'.
            let rows_a = sqlx::query(
                "SELECT id, url, filter_mode, label FROM member_feeds WHERE member_id = 1",
            )
            .fetch_all(&pool)
            .await
            .expect("member a feeds");
            assert_eq!(rows_a.len(), 1);
            assert_eq!(rows_a[0].get::<i64, _>("id"), 25);
            assert_eq!(rows_a[0].get::<String, _>("url"), "https://x/a.ics");
            assert_eq!(rows_a[0].get::<String, _>("filter_mode"), "all");
            assert_eq!(rows_a[0].get::<String, _>("label"), "Privat");

            // Konstellation B: id 40 ueberlebt mit filter_mode='all'.
            let rows_b =
                sqlx::query("SELECT id, filter_mode FROM member_feeds WHERE member_id = 2")
                    .fetch_all(&pool)
                    .await
                    .expect("member b feeds");
            assert_eq!(rows_b.len(), 1);
            assert_eq!(rows_b[0].get::<i64, _>("id"), 40);
            assert_eq!(rows_b[0].get::<String, _>("filter_mode"), "all");

            // Konstellation C: MAX-id-Tie-Break -> id 60 ueberlebt.
            let ids_c: Vec<i64> =
                sqlx::query_scalar("SELECT id FROM member_feeds WHERE member_id = 3")
                    .fetch_all(&pool)
                    .await
                    .expect("member c feeds");
            assert_eq!(ids_c, vec![60]);

            // Konstellation D: id 80 ueberlebt mit label='Arbeit + Handy-Kalender'
            // (Verkettung, alphabetisch -- KEIN stiller Verlust des Verlierer-Labels).
            let rows_d = sqlx::query("SELECT id, label FROM member_feeds WHERE member_id = 4")
                .fetch_all(&pool)
                .await
                .expect("member d feeds");
            assert_eq!(rows_d.len(), 1);
            assert_eq!(rows_d[0].get::<i64, _>("id"), 80);
            assert_eq!(
                rows_d[0].get::<String, _>("label"),
                "Arbeit + Handy-Kalender"
            );

            sqlx::query(
                "CREATE UNIQUE INDEX idx_member_feeds_member_url ON member_feeds(member_id, url)",
            )
            .execute(&pool)
            .await
            .expect("recreate unique index");
        });
    }

    /// Fuenf Konstellationen (Runde 4 -- der Reset ist weg, die konservierte
    /// Klasse ist GROESSER): alle Migrations-Datenstatements laufen lassen,
    /// asserten, dass NUR Zero-Feed-Zeilen entfernt werden.
    #[test]
    fn feed_id_migration_preserves_unrebuildable() {
        block_on(async {
            let pool = setup_pool().await;

            // (1) INAKTIVES Mitglied mit 2 Feeds (verschiedene URLs) -> ERHALTEN.
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (1, 'M1', 'm1@test.local', 0)",
            )
            .execute(&pool)
            .await
            .expect("m1");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES \
                 (10, 1, 'https://m1.test/a.ics', 1), (11, 1, 'https://m1.test/b.ics', 1)",
            )
            .execute(&pool)
            .await
            .expect("feeds m1");
            sqlx::query(
                "INSERT INTO blockers (member_id, start_at, end_at, title, source, feed_uid) \
                 VALUES (1, '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'M1', 'feed', 'uid-m1')",
            )
            .execute(&pool)
            .await
            .expect("blocker m1");

            // (2) aktives Mitglied mit 2 DISABLED Feeds -> ERHALTEN.
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (2, 'M2', 'm2@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("m2");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES \
                 (20, 2, 'https://m2.test/a.ics', 0), (21, 2, 'https://m2.test/b.ics', 0)",
            )
            .execute(&pool)
            .await
            .expect("feeds m2");
            sqlx::query(
                "INSERT INTO blockers (member_id, start_at, end_at, title, source, feed_uid) \
                 VALUES (2, '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'M2', 'feed', 'uid-m2')",
            )
            .execute(&pool)
            .await
            .expect("blocker m2");

            // (3) aktives Mitglied mit 1 enabled + 1 disabled Feed (GEMISCHT) -> ERHALTEN.
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (3, 'M3', 'm3@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("m3");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES \
                 (30, 3, 'https://m3.test/a.ics', 1), (31, 3, 'https://m3.test/b.ics', 0)",
            )
            .execute(&pool)
            .await
            .expect("feeds m3");
            sqlx::query(
                "INSERT INTO blockers (member_id, start_at, end_at, title, source, feed_uid) \
                 VALUES (3, '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'M3', 'feed', 'uid-m3')",
            )
            .execute(&pool)
            .await
            .expect("blocker m3");

            // (4) aktives Mitglied mit 2 ENABLED Feeds (verschiedene URLs) -- der
            // fruehere Reset-Fall, jetzt konserviert.
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (4, 'M4', 'm4@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("m4");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES \
                 (40, 4, 'https://m4.test/a.ics', 1), (41, 4, 'https://m4.test/b.ics', 1)",
            )
            .execute(&pool)
            .await
            .expect("feeds m4");
            sqlx::query(
                "INSERT INTO blockers (member_id, start_at, end_at, title, source, feed_uid) \
                 VALUES (4, '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'M4', 'feed', 'uid-m4')",
            )
            .execute(&pool)
            .await
            .expect("blocker m4");

            // (5) Mitglied ohne member_feeds-Zeile -> Catch-all loescht.
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (5, 'M5', 'm5@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("m5");
            sqlx::query(
                "INSERT INTO blockers (member_id, start_at, end_at, title, source, feed_uid) \
                 VALUES (5, '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'M5', 'feed', 'uid-m5')",
            )
            .execute(&pool)
            .await
            .expect("blocker m5");

            sqlx::query(NORMALIZE_WEBCAL_SQL)
                .execute(&pool)
                .await
                .expect("normalize webcal");
            sqlx::query(NORMALIZE_WEBCALS_SQL)
                .execute(&pool)
                .await
                .expect("normalize webcals");
            sqlx::query(MERGE_FILTER_MODE_SQL)
                .execute(&pool)
                .await
                .expect("merge filter_mode");
            sqlx::query(MERGE_LABEL_SQL)
                .execute(&pool)
                .await
                .expect("merge label");
            sqlx::query(DEDUPE_SQL)
                .execute(&pool)
                .await
                .expect("dedupe");
            sqlx::query(BACKFILL_SQL)
                .execute(&pool)
                .await
                .expect("backfill");
            sqlx::query(CATCHALL_SQL)
                .execute(&pool)
                .await
                .expect("catchall");

            for (uid, label) in [
                ("uid-m1", "M1 (inaktiv, 2 Feeds)"),
                ("uid-m2", "M2 (2 disabled Feeds)"),
                ("uid-m3", "M3 (gemischt enabled+disabled)"),
                ("uid-m4", "M4 (2 enabled Feeds, frueherer Reset-Fall)"),
            ] {
                let feed_id: Option<i64> =
                    sqlx::query_scalar("SELECT feed_id FROM blockers WHERE feed_uid = ?")
                        .bind(uid)
                        .fetch_one(&pool)
                        .await
                        .unwrap_or_else(|_| panic!("{} Zeile fehlt", label));
                assert_eq!(
                    feed_id, None,
                    "{}: Zeile mit mehr als einem Feed muss konserviert (NULL) bleiben",
                    label
                );
            }

            let count_m5: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM blockers WHERE feed_uid = 'uid-m5'")
                    .fetch_one(&pool)
                    .await
                    .expect("count m5");
            assert_eq!(
                count_m5, 0,
                "Zero-Feed-Mitglied: Catch-all muss die Zeile geloescht haben"
            );

            // Invarianten-Assert: keine feed_id IS NULL-Zeile mehr, deren
            // Mitglied genau 1 (Backfill) oder 0 (Catch-all) Feeds hat.
            let leftover: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM blockers b WHERE b.source = 'feed' AND b.feed_id IS NULL \
                 AND (SELECT COUNT(*) FROM member_feeds mf WHERE mf.member_id = b.member_id) <= 1",
            )
            .fetch_one(&pool)
            .await
            .expect("invariant count");
            assert_eq!(leftover, 0);
        });
    }

    /// persist_feed_occurrences zweimal aufrufen (Feed 10 mit Set A + Generation
    /// G1, Feed 20 mit Set B + Generation G2) -- nach dem zweiten Lauf muessen
    /// die Blocker BEIDER Feeds existieren (kein gegenseitiges Wegputzen mehr).
    #[test]
    fn multi_feed_survives_sequential_sync() {
        block_on(async {
            let pool = setup_pool().await;
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (1, 'M1', 'm1@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES \
                 (10, 1, 'https://feed-one.test/a.ics', 1), (20, 1, 'https://feed-two.test/b.ics', 1)",
            )
            .execute(&pool)
            .await
            .expect("feeds");

            let occ_a = vec![FeedOccurrence {
                feed_uid: "uid-feed1".to_string(),
                title: "Feed1 Blocker".to_string(),
                start_at: "2026-06-01T00:00:00.000Z".to_string(),
                end_at: "2026-06-01T23:59:59.000Z".to_string(),
                all_day: true,
            }];
            persist_feed_occurrences(&pool, 1, 10, &occ_a, "gen-1")
                .await
                .expect("persist feed 10");

            let occ_b = vec![FeedOccurrence {
                feed_uid: "uid-feed2".to_string(),
                title: "Feed2 Blocker".to_string(),
                start_at: "2026-06-02T00:00:00.000Z".to_string(),
                end_at: "2026-06-02T23:59:59.000Z".to_string(),
                all_day: true,
            }];
            persist_feed_occurrences(&pool, 1, 20, &occ_b, "gen-2")
                .await
                .expect("persist feed 20");

            let count_feed1: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM blockers WHERE feed_uid = 'uid-feed1' AND feed_id = 10",
            )
            .fetch_one(&pool)
            .await
            .expect("count feed1");
            assert_eq!(
                count_feed1, 1,
                "Feed-1-Blocker muss nach dem Sync von Feed 2 weiterhin existieren"
            );

            let count_feed2: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM blockers WHERE feed_uid = 'uid-feed2' AND feed_id = 20",
            )
            .fetch_one(&pool)
            .await
            .expect("count feed2");
            assert_eq!(count_feed2, 1);
        });
    }

    /// Szenario 1: 1200 Blocker mit altem Generation-Token fuer einen Feed
    /// seeden, persist_feed_occurrences mit kleinem neuen Set + neuem Token ->
    /// genau die nicht mehr gesehenen Zeilen weg, KEIN SQL-Fehler (kein
    /// SQLite-999-Variablenlimit). Szenario 2 (Legacy-Skalen-Beweis): 1100
    /// feed_id IS NULL-Zeilen seeden, deren feed_uids den 1100 Occurrences
    /// eines Laufs entsprechen -> EIN Aufruf ersetzt alle 1100 ohne Fehler.
    #[test]
    fn generation_delete_handles_large_uid_set() {
        block_on(async {
            let pool = setup_pool().await;
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (1, 'M1', 'm1@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES (10, 1, 'https://big.test/a.ics', 1)",
            )
            .execute(&pool)
            .await
            .expect("feed");

            for i in 0..1200 {
                sqlx::query(
                    "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title, last_seen_sync) \
                     VALUES (1, 10, ?, 'feed', '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'Big', 'gen-old')",
                )
                .bind(format!("uid-big-{}", i))
                .execute(&pool)
                .await
                .expect("seed big uid");
            }

            let small_occ = vec![FeedOccurrence {
                feed_uid: "uid-big-0".to_string(),
                title: "Big".to_string(),
                start_at: "2026-06-01T00:00:00.000Z".to_string(),
                end_at: "2026-06-01T23:59:59.000Z".to_string(),
                all_day: true,
            }];
            persist_feed_occurrences(&pool, 1, 10, &small_occ, "gen-new")
                .await
                .expect("persist small set over 1200 stale rows");

            let remaining: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM blockers WHERE feed_id = 10")
                    .fetch_one(&pool)
                    .await
                    .expect("count remaining");
            assert_eq!(
                remaining, 1,
                "nur die im neuen Lauf gesehene Zeile darf uebrig bleiben, kein SQL-Fehler bei >999 UIDs"
            );

            // Szenario 2: eigener Feed + Mitglied, 1100 Legacy-NULL-Zeilen.
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (2, 'M2', 'm2@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member2");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES (99, 2, 'https://legacy.test/a.ics', 1)",
            )
            .execute(&pool)
            .await
            .expect("feed2");

            let mut legacy_occ: Vec<FeedOccurrence> = Vec::new();
            for i in 0..1100 {
                let uid = format!("uid-legacy-{}", i);
                sqlx::query(
                    "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title) \
                     VALUES (2, NULL, ?, 'feed', '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'Legacy')",
                )
                .bind(&uid)
                .execute(&pool)
                .await
                .expect("seed legacy row");
                legacy_occ.push(FeedOccurrence {
                    feed_uid: uid,
                    title: "Legacy".to_string(),
                    start_at: "2026-06-01T00:00:00.000Z".to_string(),
                    end_at: "2026-06-01T23:59:59.000Z".to_string(),
                    all_day: true,
                });
            }

            persist_feed_occurrences(&pool, 2, 99, &legacy_occ, "gen-legacy-replace")
                .await
                .expect("ein Aufruf ersetzt alle 1100 Legacy-Zeilen ohne SQL-Fehler");

            let legacy_remaining: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM blockers WHERE member_id = 2 AND feed_id IS NULL",
            )
            .fetch_one(&pool)
            .await
            .expect("count legacy remaining");
            assert_eq!(
                legacy_remaining, 0,
                "alle 1100 Legacy-Zeilen muessen ersatz-gedeckt ersetzt worden sein"
            );

            let fresh_remaining: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM blockers WHERE feed_id = 99")
                    .fetch_one(&pool)
                    .await
                    .expect("count fresh remaining");
            assert_eq!(fresh_remaining, 1100);
        });
    }

    /// FEED-11/D-04 (Wave 0): der 304-Zweig ruehrt AUSSCHLIESSLICH
    /// last_synced_at an -- Feed + 3 Blocker seeden, Helper aufrufen, alle
    /// 3 Blocker bleiben unveraendert und etag/last_modified werden NICHT
    /// angefasst (der Server hat sie ja bestaetigt).
    #[test]
    fn conditional_get_304_preserves_blockers() {
        block_on(async {
            let pool = setup_pool().await;
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (1, 'M1', 'm1@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled, etag, last_modified) VALUES \
                 (10, 1, 'https://feed.test/a.ics', 1, 'W/\"old-etag\"', 'Mon, 01 Jan 2026 00:00:00 GMT')",
            )
            .execute(&pool)
            .await
            .expect("feed");
            for i in 0..3 {
                sqlx::query(
                    "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title, last_seen_sync) \
                     VALUES (1, 10, ?, 'feed', '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'Block', 'gen-old')",
                )
                .bind(format!("uid-{}", i))
                .execute(&pool)
                .await
                .expect("seed blocker");
            }

            handle_not_modified(&pool, 10).await.expect("304-Handling");

            let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM blockers WHERE feed_id = 10")
                .fetch_one(&pool)
                .await
                .expect("count");
            assert_eq!(count, 3, "304 darf keine Blocker-Zeile anfassen");

            let row = sqlx::query(
                "SELECT etag, last_modified, last_synced_at FROM member_feeds WHERE id = 10",
            )
            .fetch_one(&pool)
            .await
            .expect("member_feeds row");
            let etag: Option<String> = row.get("etag");
            let last_modified: Option<String> = row.get("last_modified");
            let last_synced_at: Option<String> = row.get("last_synced_at");
            assert_eq!(
                etag.as_deref(),
                Some("W/\"old-etag\""),
                "304 darf etag nicht anfassen"
            );
            assert_eq!(
                last_modified.as_deref(),
                Some("Mon, 01 Jan 2026 00:00:00 GMT"),
                "304 darf last_modified nicht anfassen"
            );
            assert!(
                last_synced_at.is_some(),
                "last_synced_at muss gesetzt werden"
            );
        });
    }

    /// D-04 (Runde-6-Gegencheck: war Acceptance-Kriterium ohne Namen/
    /// VALIDATION-Zeile). Simuliert per Test-Trigger einen echten
    /// Constraint-Fehler (RAISE ABORT surfacet in SQLite als
    /// SQLITE_CONSTRAINT_TRIGGER) auf der ZWEITEN von zwei Occurrences --
    /// ohne die Transaktion aus Task 1(b) waere die erste Occurrence zu
    /// diesem Zeitpunkt bereits committet. Zusaetzlich ein Vorbestand mit
    /// AELTERER Generation, den das Generation-Delete regulaer entfernen
    /// wuerde, KAEME die Funktion so weit -- bleibt er stehen, ist das der
    /// Beweis, dass auch die Delete-Phase nie committet wurde.
    #[test]
    fn persist_feed_occurrences_rolls_back_on_midway_error() {
        block_on(async {
            let pool = setup_pool().await;
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (1, 'M1', 'm1@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES (10, 1, 'https://feed.test/a.ics', 1)",
            )
            .execute(&pool)
            .await
            .expect("feed");
            sqlx::query(
                "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title, last_seen_sync) \
                 VALUES (1, 10, 'uid-old', 'feed', '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'Old', 'gen-old')",
            )
            .execute(&pool)
            .await
            .expect("seed old row");

            sqlx::query(
                "CREATE TRIGGER poison_feed_uid BEFORE INSERT ON blockers \
                 WHEN NEW.feed_uid = 'uid-poison' \
                 BEGIN SELECT RAISE(ABORT, 'test poison trigger'); END;",
            )
            .execute(&pool)
            .await
            .expect("trigger");

            let occurrences = vec![
                FeedOccurrence {
                    feed_uid: "uid-new-1".to_string(),
                    title: "New1".to_string(),
                    start_at: "2026-06-02T00:00:00.000Z".to_string(),
                    end_at: "2026-06-02T23:59:59.000Z".to_string(),
                    all_day: true,
                },
                FeedOccurrence {
                    feed_uid: "uid-poison".to_string(),
                    title: "Poison".to_string(),
                    start_at: "2026-06-03T00:00:00.000Z".to_string(),
                    end_at: "2026-06-03T23:59:59.000Z".to_string(),
                    all_day: true,
                },
            ];

            let result = persist_feed_occurrences(&pool, 1, 10, &occurrences, "gen-new").await;
            assert!(
                result.is_err(),
                "die Poison-Occurrence muss die Funktion fehlschlagen lassen"
            );

            let new1_count: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM blockers WHERE feed_uid = 'uid-new-1'")
                    .fetch_one(&pool)
                    .await
                    .expect("count new1");
            assert_eq!(
                new1_count, 0,
                "die vor dem Fehler erfolgreich upsertete Occurrence muss durch den Rollback wieder verschwinden"
            );

            let old_count: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM blockers WHERE feed_uid = 'uid-old'")
                    .fetch_one(&pool)
                    .await
                    .expect("count old");
            assert_eq!(
                old_count, 1,
                "das Generation-Delete darf die alte Zeile nicht angefasst haben (nie committet)"
            );
        });
    }

    /// Mitglied 1 mit Feed 10, drei Legacy-Zeilen (feed_id IS NULL, feed_uid
    /// 'uid-A'/'uid-B'/'uid-C'), ein manueller Blocker; Mitglied 2 mit eigener
    /// Legacy-Zeile feed_uid 'uid-A' (Scoping-Probe). persist_feed_occurrences
    /// fuer Feed 10 mit Occurrence-Set {'uid-A'} und frischer Generation ->
    /// Mitglied-1-Legacy 'uid-A' GELOESCHT (Ersatz bewiesen), 'uid-B'/'uid-C'
    /// EXISTIEREN unveraendert, die frische Feed-10-Zeile 'uid-A' existiert,
    /// der manuelle Blocker unangetastet, und Mitglied-2s 'uid-A'-Legacy-Zeile
    /// EXISTIERT (member_id-Scope!). Zweiter Teilfall: leeres Set (0-Events-
    /// Glitch) -> alle verbliebenen Legacy-Zeilen existieren weiterhin.
    #[test]
    fn legacy_null_rows_replaced_only_with_proof() {
        block_on(async {
            let pool = setup_pool().await;
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (1, 'M1', 'm1@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member1");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES (10, 1, 'https://legacy.test/a.ics', 1)",
            )
            .execute(&pool)
            .await
            .expect("feed10");
            for uid in ["uid-A", "uid-B", "uid-C"] {
                sqlx::query(
                    "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title) \
                     VALUES (1, NULL, ?, 'feed', '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'Legacy')",
                )
                .bind(uid)
                .execute(&pool)
                .await
                .expect("legacy row");
            }
            sqlx::query(
                "INSERT INTO blockers (member_id, start_at, end_at, title, source) \
                 VALUES (1, '2026-06-05T00:00:00.000Z', '2026-06-05T23:59:59.000Z', 'Manuell', 'manual')",
            )
            .execute(&pool)
            .await
            .expect("manual blocker");

            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (2, 'M2', 'm2@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member2");
            sqlx::query(
                "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title) \
                 VALUES (2, NULL, 'uid-A', 'feed', '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'Legacy2')",
            )
            .execute(&pool)
            .await
            .expect("member2 legacy");

            let occ = vec![FeedOccurrence {
                feed_uid: "uid-A".to_string(),
                title: "Frisch".to_string(),
                start_at: "2026-06-01T00:00:00.000Z".to_string(),
                end_at: "2026-06-01T23:59:59.000Z".to_string(),
                all_day: true,
            }];
            persist_feed_occurrences(&pool, 1, 10, &occ, "gen-1")
                .await
                .expect("persist with proof");

            let m1_legacy_a: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM blockers WHERE member_id = 1 AND feed_id IS NULL AND feed_uid = 'uid-A'",
            )
            .fetch_one(&pool)
            .await
            .expect("m1 legacy a");
            assert_eq!(
                m1_legacy_a, 0,
                "Legacy uid-A muss ersatz-gedeckt geloescht sein"
            );

            for uid in ["uid-B", "uid-C"] {
                let count: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM blockers WHERE member_id = 1 AND feed_id IS NULL AND feed_uid = ?",
                )
                .bind(uid)
                .fetch_one(&pool)
                .await
                .expect("legacy remaining");
                assert_eq!(count, 1, "{} ohne Ersatz muss unveraendert bleiben", uid);
            }

            let fresh: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM blockers WHERE feed_id = 10 AND feed_uid = 'uid-A'",
            )
            .fetch_one(&pool)
            .await
            .expect("fresh row");
            assert_eq!(fresh, 1);

            let manual_count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM blockers WHERE member_id = 1 AND source = 'manual'",
            )
            .fetch_one(&pool)
            .await
            .expect("manual count");
            assert_eq!(manual_count, 1, "manueller Blocker bleibt unangetastet");

            let m2_legacy: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM blockers WHERE member_id = 2 AND feed_id IS NULL AND feed_uid = 'uid-A'",
            )
            .fetch_one(&pool)
            .await
            .expect("m2 legacy");
            assert_eq!(
                m2_legacy, 1,
                "member_id-Scope: Mitglied 2s eigene uid-A-Legacy-Zeile bleibt unberuehrt"
            );

            // Zweiter Teilfall: leeres Set (0-Events-Glitch) -> keine weitere Loeschung.
            persist_feed_occurrences(&pool, 1, 10, &[], "gen-2")
                .await
                .expect("empty set must not error");

            for uid in ["uid-B", "uid-C"] {
                let count: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM blockers WHERE member_id = 1 AND feed_id IS NULL AND feed_uid = ?",
                )
                .bind(uid)
                .fetch_one(&pool)
                .await
                .expect("legacy remaining after empty run");
                assert_eq!(
                    count, 1,
                    "leerer Lauf darf keine Legacy-Zeile ohne Ersatz loeschen"
                );
            }
        });
    }

    /// Mitglied 1 mit einem DISABLED Feed (kein Netzwerk-Fetch im Lauf) + 2
    /// Legacy-NULL-Zeilen + 1 manueller Blocker; Mitglied 2 OHNE
    /// member_feeds-Zeile + 1 Legacy-NULL-Zeile + 1 manueller Blocker.
    /// sync_all_feeds_inner laufen lassen -> Mitglied-1-Legacy-Zeilen
    /// EXISTIEREN (Mitglied hat eine member_feeds-Zeile -> Sweep greift
    /// nicht), Mitglied-2-Legacy-Zeile GELOESCHT (Zero-Feed-Sweep, gewollte
    /// dokumentierte Ausnahme), beide manuelle Blocker unangetastet.
    #[test]
    fn legacy_null_rows_survive_all_feeds_sweep() {
        block_on(async {
            let pool = setup_pool().await;

            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (1, 'M1', 'm1@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member1");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES (10, 1, 'https://m1.test/a.ics', 0)",
            )
            .execute(&pool)
            .await
            .expect("feed1 disabled");
            for uid in ["uid-m1-a", "uid-m1-b"] {
                sqlx::query(
                    "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title) \
                     VALUES (1, NULL, ?, 'feed', '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'Legacy1')",
                )
                .bind(uid)
                .execute(&pool)
                .await
                .expect("legacy m1");
            }
            sqlx::query(
                "INSERT INTO blockers (member_id, start_at, end_at, title, source) \
                 VALUES (1, '2026-06-05T00:00:00.000Z', '2026-06-05T23:59:59.000Z', 'Manuell1', 'manual')",
            )
            .execute(&pool)
            .await
            .expect("manual m1");

            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (2, 'M2', 'm2@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member2");
            sqlx::query(
                "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title) \
                 VALUES (2, NULL, 'uid-m2', 'feed', '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'Legacy2')",
            )
            .execute(&pool)
            .await
            .expect("legacy m2");
            sqlx::query(
                "INSERT INTO blockers (member_id, start_at, end_at, title, source) \
                 VALUES (2, '2026-06-05T00:00:00.000Z', '2026-06-05T23:59:59.000Z', 'Manuell2', 'manual')",
            )
            .execute(&pool)
            .await
            .expect("manual m2");

            let cancel = AtomicBool::new(false);
            sync_all_feeds_inner(&pool, None, &cancel)
                .await
                .expect("sync_all_feeds_inner must succeed even with a disabled-only feed");

            let m1_legacy: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM blockers WHERE member_id = 1 AND feed_id IS NULL AND source = 'feed'",
            )
            .fetch_one(&pool)
            .await
            .expect("m1 legacy count");
            assert_eq!(
                m1_legacy, 2,
                "Mitglied 1 hat eine member_feeds-Zeile -> Sweep greift nicht"
            );

            let m2_legacy: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM blockers WHERE member_id = 2 AND source = 'feed'",
            )
            .fetch_one(&pool)
            .await
            .expect("m2 legacy count");
            assert_eq!(
                m2_legacy, 0,
                "Zero-Feed-Sweep muss Mitglied 2s Legacy-Zeile entfernt haben"
            );

            let manual_count: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM blockers WHERE source = 'manual'")
                    .fetch_one(&pool)
                    .await
                    .expect("manual count");
            assert_eq!(
                manual_count, 2,
                "beide manuellen Blocker bleiben unangetastet"
            );
        });
    }

    // normalize_feed_url-Regressionstests sind nach feed_url.rs umgezogen
    // (FEED-08, Plan 03-01 Task 1) -- siehe dortiges #[cfg(test)] mod tests.

    // ---------------------------------------------------------------------
    // H-10: resolve_recurrence_end_date must be fail-closed — a corrupt end
    // date errors instead of silently letting the expansion loop run to the
    // 365-instance hard cap.
    // ---------------------------------------------------------------------

    #[test]
    fn recurrence_end_date_valid_after_start() {
        let start = chrono::NaiveDate::from_ymd_opt(2026, 6, 1).unwrap();
        let r = resolve_recurrence_end_date(&RecurrenceEnd::Date("2026-12-31".to_string()), start)
            .expect("valid end date");
        assert_eq!(
            r,
            Some(chrono::NaiveDate::from_ymd_opt(2026, 12, 31).unwrap())
        );
    }

    #[test]
    fn recurrence_end_count_is_none() {
        let start = chrono::NaiveDate::from_ymd_opt(2026, 6, 1).unwrap();
        let r = resolve_recurrence_end_date(&RecurrenceEnd::Count(5), start).expect("count ok");
        assert_eq!(r, None);
    }

    #[test]
    fn recurrence_end_date_garbage_errors_not_silent() {
        let start = chrono::NaiveDate::from_ymd_opt(2026, 6, 1).unwrap();
        let err =
            resolve_recurrence_end_date(&RecurrenceEnd::Date("not-a-date".to_string()), start)
                .expect_err("garbage end date must error (fail-closed, not 365 blockers)");
        match err {
            AppError::Other(m) => assert!(m.contains("Recurrence-Enddatum"), "got: {}", m),
            other => panic!("unexpected error variant: {:?}", other),
        }
    }

    #[test]
    fn recurrence_end_date_before_start_errors() {
        let start = chrono::NaiveDate::from_ymd_opt(2026, 6, 1).unwrap();
        let err =
            resolve_recurrence_end_date(&RecurrenceEnd::Date("2026-01-01".to_string()), start)
                .expect_err("end before start must error");
        match err {
            AppError::Other(m) => assert!(m.contains("vor dem Startdatum"), "got: {}", m),
            other => panic!("unexpected error variant: {:?}", other),
        }
    }

    // ---------------------------------------------------------------------
    // BE-ERR-03 / D-10 (Phase 15): days_in_month edge-case coverage.
    // Replaces the previous panic chain `.unwrap().pred_opt().unwrap()`
    // with proper `Result<u32, AppError>` propagation. Tests cover:
    //   - Schaltjahr-Februar (2024-02 -> 29)
    //   - Nicht-Schaltjahr-Februar (2025-02 -> 28)
    //   - Dezember mit Year-Overflow (2025-12 -> 31)
    //   - April Standard (2026-04 -> 30)
    //   - Ungueltiger Monat liefert deutschen Err statt Panic
    // ---------------------------------------------------------------------

    #[test]
    fn test_days_in_month_leap_year_february() {
        assert_eq!(days_in_month(2024, 2).unwrap(), 29);
    }

    #[test]
    fn test_days_in_month_non_leap_year_february() {
        assert_eq!(days_in_month(2025, 2).unwrap(), 28);
    }

    #[test]
    fn test_days_in_month_december_year_overflow() {
        // Dezember triggert den `if month == 12` Pfad mit year+1 lookup.
        assert_eq!(days_in_month(2025, 12).unwrap(), 31);
    }

    #[test]
    fn test_days_in_month_april_standard_30() {
        assert_eq!(days_in_month(2026, 4).unwrap(), 30);
    }

    #[test]
    fn test_days_in_month_invalid_month_returns_err() {
        // month = 13 ist ungueltig; chrono gibt None -> AppError::Other
        // mit deutschem Fehlertext statt Panic.
        let result = days_in_month(2026, 13);
        assert!(result.is_err(), "month=13 should be Err, got {:?}", result);
        let msg = format!("{}", result.unwrap_err());
        assert!(
            msg.contains("Ungültiges Datum"),
            "error message should be German: {}",
            msg
        );
    }

    // ---------------------------------------------------------------------
    // M-3: expand_blocker_instances rebuilds each timed recurrence instance
    // as a canonical .000Z string via format_utc_canonical, instead of
    // slicing &start_at[10..]. Non-canonical input fails closed.
    // ---------------------------------------------------------------------

    #[test]
    fn expand_no_recurrence_passes_through() {
        let (r, truncated) = expand_blocker_instances(
            "2026-03-01T19:00:00.000Z",
            "2026-03-01T21:00:00.000Z",
            false,
            None,
            None,
        )
        .expect("single occurrence");
        assert_eq!(
            r,
            vec![(
                "2026-03-01T19:00:00.000Z".to_string(),
                "2026-03-01T21:00:00.000Z".to_string()
            )]
        );
        assert!(!truncated, "single occurrence can never be truncated");
    }

    #[test]
    fn expand_weekly_timed_instances_are_canonical() {
        let (r, truncated) = expand_blocker_instances(
            "2026-03-01T19:00:00.000Z",
            "2026-03-01T21:00:00.000Z",
            false,
            Some(RecurrencePattern::Weekly),
            Some(RecurrenceEnd::Count(3)),
        )
        .expect("weekly expansion");
        assert_eq!(r.len(), 3);
        assert!(!truncated);
        // Time-of-day preserved, date advances by 7 days, all canonical .000Z.
        assert_eq!(r[0].0, "2026-03-01T19:00:00.000Z");
        assert_eq!(r[1].0, "2026-03-08T19:00:00.000Z");
        assert_eq!(r[2].0, "2026-03-15T19:00:00.000Z");
        assert_eq!(r[2].1, "2026-03-15T21:00:00.000Z");
        for (s, e) in &r {
            assert!(
                s.ends_with(".000Z") && !s.contains('+'),
                "canonical start: {}",
                s
            );
            assert!(
                e.ends_with(".000Z") && !e.contains('+'),
                "canonical end: {}",
                e
            );
        }
    }

    #[test]
    fn expand_monthly_anchor_holds() {
        // BLOCK-01: a monthly recurrence anchored on 2026-01-31 must keep the
        // anchor day (31) every month, clamping only to each month's actual
        // last day, instead of drifting permanently to day 28 after February.
        let (r, _truncated) = expand_blocker_instances(
            "2026-01-31T00:00:00.000Z",
            "2026-01-31T23:59:59.000Z",
            true,
            Some(RecurrencePattern::Monthly),
            Some(RecurrenceEnd::Count(4)),
        )
        .expect("monthly expansion");
        assert_eq!(r.len(), 4);
        assert_eq!(r[0].0, "2026-01-31T00:00:00.000Z");
        assert_eq!(r[1].0, "2026-02-28T00:00:00.000Z");
        assert_eq!(r[2].0, "2026-03-31T00:00:00.000Z");
        assert_eq!(r[3].0, "2026-04-30T00:00:00.000Z");
    }

    #[test]
    fn expand_allday_weekly_uses_fixed_bounds() {
        let (r, _truncated) = expand_blocker_instances(
            "2026-03-01T00:00:00.000Z",
            "2026-03-01T23:59:59.000Z",
            true,
            Some(RecurrencePattern::Weekly),
            Some(RecurrenceEnd::Count(2)),
        )
        .expect("all-day weekly");
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].0, "2026-03-01T00:00:00.000Z");
        assert_eq!(r[0].1, "2026-03-01T23:59:59.000Z");
        assert_eq!(r[1].0, "2026-03-08T00:00:00.000Z");
        assert_eq!(r[1].1, "2026-03-08T23:59:59.000Z");
    }

    #[test]
    fn expand_timed_non_canonical_input_fails_closed() {
        // A space-separated input (what a failed normalization could pass
        // through) has no 'T' separator -> the once-parse rejects it instead
        // of slicing a non-canonical " HH:MM:SS" suffix into the DB (M-3).
        let r = expand_blocker_instances(
            "2026-03-01 19:00:00",
            "2026-03-01 21:00:00",
            false,
            Some(RecurrencePattern::Weekly),
            Some(RecurrenceEnd::Count(3)),
        );
        assert!(
            r.is_err(),
            "non-canonical timed input must fail closed, got {:?}",
            r
        );
    }

    /// MAIL-05 (blockers): ein zu kurzer oder an der Zeichengrenze mehrbytiger
    /// Datumsstring darf `expand_blocker_instances` nicht panicen lassen, sondern
    /// muss `Err` liefern (vorher ungeprueftes `[..10]`).
    #[test]
    fn mail05_blockers_corrupt_recurrence_dates_err() {
        for (start, end) in [
            ("2026-1", "2026-03-01T21:00:00.000Z"),
            ("2026-03-01T19:00:00.000Z", "2026-0"),
            // 'ä' (2 Byte) liegt auf Byte 9..11 -> Byte 10 ist keine Zeichengrenze.
            ("2026-03-0ä-01", "2026-03-01T21:00:00.000Z"),
            ("2026-03-01T19:00:00.000Z", "2026-03-0ä-01"),
            ("", ""),
        ] {
            let r = expand_blocker_instances(
                start,
                end,
                false,
                Some(RecurrencePattern::Weekly),
                Some(RecurrenceEnd::Count(3)),
            );
            assert!(r.is_err(), "({start:?}, {end:?}) must be Err, got {r:?}");
        }
    }

    async fn seed_member_with_blocker_ending(pool: &sqlx::SqlitePool, end_at: &str, id: i64) {
        sqlx::query(
            "INSERT OR IGNORE INTO members (id, name, email, active) VALUES (1, 'M1', 'm1@test.local', 1)",
        )
        .execute(pool)
        .await
        .expect("member");
        sqlx::query(
            "INSERT INTO blockers (id, member_id, source, title, start_at, end_at)              VALUES (?, 1, 'manual', 'B', '2020-01-01T00:00:00.000Z', ?)",
        )
        .bind(id)
        .bind(end_at)
        .execute(pool)
        .await
        .expect("seed blocker");
    }

    /// BLOCK-06: Grenzfall mit injiziertem "jetzt" -- Ende == jetzt wird gelistet
    /// (`>=`), eine Minute davor nicht, 2099 bleibt.
    #[test]
    fn block06_boundary_with_injected_now() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_with_blocker_ending(&pool, "2026-11-26T15:00:00.000Z", 1).await;
            seed_member_with_blocker_ending(&pool, "2026-11-26T14:59:00.000Z", 2).await;
            seed_member_with_blocker_ending(&pool, "2099-01-01T00:00:00.000Z", 3).await;

            let now = "2026-11-26T15:00:00.000Z";
            for member in [None, Some(1)] {
                let ids: Vec<i64> = list_blockers_inner_at(&pool, member, Some(false), now)
                    .await
                    .expect("list")
                    .iter()
                    .map(|b| b.id)
                    .collect();
                assert!(ids.contains(&1), "end == now must be listed ({member:?})");
                assert!(!ids.contains(&2), "end < now must be hidden ({member:?})");
                assert!(ids.contains(&3), "2099 must be listed ({member:?})");
            }

            // include_past=true ignoriert den Filter (und bindet kein "jetzt").
            let all = list_blockers_inner_at(&pool, None, Some(true), now)
                .await
                .expect("list all");
            assert_eq!(all.len(), 3);
        });
    }

    /// BLOCK-06: ein Blocker, der heute vor einer Minute endete (Berlin-
    /// Pseudo-UTC), ist ausgeblendet; einer, der in einer Minute endet, nicht.
    /// Das alte SQL (`end_at >= datetime('now')`) listete den ersten, weil 'T'
    /// nach dem Leerzeichen sortiert. Blinder Fleck: in der ersten Minute nach
    /// Mitternacht (Berlin) faellt `jetzt - 1 min` auf den Vortag; der Test
    /// bleibt gueltig, trennt dann aber nicht mehr "gleicher Tag" vom Vortag.
    #[test]
    fn block06_same_day_past_blocker_hidden() {
        use chrono::Duration;
        block_on(async {
            let pool = setup_pool().await;
            let berlin_now = chrono::Utc::now().with_timezone(&chrono_tz::Europe::Berlin);
            let ended =
                crate::dateutil::format_berlin_pseudo_utc(berlin_now - Duration::minutes(1));
            let ends_soon =
                crate::dateutil::format_berlin_pseudo_utc(berlin_now + Duration::minutes(1));
            seed_member_with_blocker_ending(&pool, &ended, 1).await;
            seed_member_with_blocker_ending(&pool, &ends_soon, 2).await;

            for member in [None, Some(1)] {
                let ids: Vec<i64> = list_blockers_inner(&pool, member, None)
                    .await
                    .expect("list")
                    .iter()
                    .map(|b| b.id)
                    .collect();
                assert!(
                    !ids.contains(&1),
                    "ended 1 min ago must be hidden ({member:?})"
                );
                assert!(
                    ids.contains(&2),
                    "ends in 1 min must be listed ({member:?})"
                );
            }
        });
    }

    /// BLOCK-06: Legacy-Zeilen weit in der Zukunft (2099) bleiben gelistet.
    #[test]
    fn block06_legacy_2099_still_listed() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_with_blocker_ending(&pool, "2099-01-01T23:59:59.000Z", 1).await;
            let blockers = list_blockers_inner(&pool, None, None).await.expect("list");
            assert_eq!(blockers.len(), 1);
        });
    }

    /// BLOCK-02: `end_at <= start_at` wird abgelehnt (Backend), positive
    /// Gegenprobe `end_at > start_at` bleibt Ok.
    #[test]
    fn create_blocker_rejects_end_before_start() {
        let start = "2026-03-01T19:00:00.000Z";
        let end_before = "2026-03-01T18:00:00.000Z";
        let err = validate_blocker_times(start, end_before).expect_err("end < start must error");
        assert!(
            err.to_string().contains("Endzeit"),
            "unexpected error message: {}",
            err
        );

        let err_equal = validate_blocker_times(start, start).expect_err("end == start must error");
        assert!(err_equal.to_string().contains("Endzeit"));

        let end_after = "2026-03-01T20:00:00.000Z";
        assert!(
            validate_blocker_times(start, end_after).is_ok(),
            "end > start must be accepted"
        );
    }

    /// BLOCK-04: unparsebare Datetimes werden fail-closed abgelehnt statt
    /// still durchgereicht.
    #[test]
    fn create_blocker_rejects_unparseable_datetime() {
        let valid_end = "2026-03-01T20:00:00.000Z";
        for bad in ["2026-13-45T99:99:99.000Z", "kein-datum", ""] {
            let err = validate_blocker_times(bad, valid_end)
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("Ungültiges"),
                "unexpected error message for '{}': {}",
                bad,
                err
            );
        }
    }

    /// Zusaetzlicher DB-Level-Test (nicht Namens-verbindlich, "zusaetzlich"
    /// im Plan): ein Validierungsfehler in create_blocker_inner darf KEINE
    /// Zeile schreiben.
    #[test]
    fn create_blocker_validation_error_writes_no_row() {
        block_on(async {
            let pool = setup_pool().await;
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (1, 'M1', 'm1@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member");

            let result = create_blocker_inner(
                &pool,
                vec![1],
                "Invalid".to_string(),
                None,
                None,
                "2026-03-01T19:00:00.000Z".to_string(),
                "2026-03-01T18:00:00.000Z".to_string(), // end < start
                false,
                None,
                None,
            )
            .await;
            assert!(result.is_err(), "end < start must be rejected");

            let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM blockers")
                .fetch_one(&pool)
                .await
                .expect("count");
            assert_eq!(count, 0, "Validierungsfehler darf keine Zeile schreiben");
        });
    }

    /// D-03: Serien-Delete scoped standardmaessig NUR auf die Serie DIESES
    /// Mitglieds -- Serie (gleiche recurrence_group_id) mit je 3 Terminen
    /// fuer Mitglied A und B; `delete_blocker_inner(id_von_A, true, None)`
    /// loescht NUR As 3 Termine, Bs 3 bleiben unangetastet.
    #[test]
    fn delete_series_scoped_to_member_by_default() {
        block_on(async {
            let pool = setup_pool().await;
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES \
                 (1, 'A', 'a@test.local', 1), (2, 'B', 'b@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("members");

            for (idx, id) in [101i64, 102, 103].into_iter().enumerate() {
                sqlx::query(
                    "INSERT INTO blockers (id, member_id, source, title, start_at, end_at, recurrence_group_id) \
                     VALUES (?, 1, 'manual', 'A-Serie', ?, ?, 'grp-1')",
                )
                .bind(id)
                .bind(format!("2026-06-0{}T00:00:00.000Z", idx + 1))
                .bind(format!("2026-06-0{}T23:59:59.000Z", idx + 1))
                .execute(&pool)
                .await
                .expect("insert A");
            }
            for (idx, id) in [201i64, 202, 203].into_iter().enumerate() {
                sqlx::query(
                    "INSERT INTO blockers (id, member_id, source, title, start_at, end_at, recurrence_group_id) \
                     VALUES (?, 2, 'manual', 'B-Serie', ?, ?, 'grp-1')",
                )
                .bind(id)
                .bind(format!("2026-07-0{}T00:00:00.000Z", idx + 1))
                .bind(format!("2026-07-0{}T23:59:59.000Z", idx + 1))
                .execute(&pool)
                .await
                .expect("insert B");
            }

            delete_blocker_inner(&pool, 101, true, None)
                .await
                .expect("delete series scoped to A");

            let remaining_a: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM blockers WHERE member_id = 1")
                    .fetch_one(&pool)
                    .await
                    .expect("count A");
            assert_eq!(remaining_a, 0, "As Serie muss vollstaendig weg sein");

            let remaining_b: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM blockers WHERE member_id = 2")
                    .fetch_one(&pool)
                    .await
                    .expect("count B");
            assert_eq!(remaining_b, 3, "Bs Serie darf NICHT angefasst werden");
        });
    }

    /// D-03: `get_blocker_series_scope_inner` liefert den korrekten Umfang
    /// VOR dem Loeschen; `all_members: Some(true)` loescht anschliessend
    /// gruppenweit (alle 6 Termine, beide Mitglieder).
    #[test]
    fn delete_series_all_members_returns_scope() {
        block_on(async {
            let pool = setup_pool().await;
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES \
                 (1, 'A', 'a@test.local', 1), (2, 'B', 'b@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("members");

            for (idx, id) in [101i64, 102, 103].into_iter().enumerate() {
                sqlx::query(
                    "INSERT INTO blockers (id, member_id, source, title, start_at, end_at, recurrence_group_id) \
                     VALUES (?, 1, 'manual', 'A-Serie', ?, ?, 'grp-2')",
                )
                .bind(id)
                .bind(format!("2026-06-0{}T00:00:00.000Z", idx + 1))
                .bind(format!("2026-06-0{}T23:59:59.000Z", idx + 1))
                .execute(&pool)
                .await
                .expect("insert A");
            }
            for (idx, id) in [201i64, 202, 203].into_iter().enumerate() {
                sqlx::query(
                    "INSERT INTO blockers (id, member_id, source, title, start_at, end_at, recurrence_group_id) \
                     VALUES (?, 2, 'manual', 'B-Serie', ?, ?, 'grp-2')",
                )
                .bind(id)
                .bind(format!("2026-07-0{}T00:00:00.000Z", idx + 1))
                .bind(format!("2026-07-0{}T23:59:59.000Z", idx + 1))
                .execute(&pool)
                .await
                .expect("insert B");
            }

            let scope = get_blocker_series_scope_inner(&pool, 101)
                .await
                .expect("scope preview");
            assert_eq!(scope.this_member_count, 3);
            assert_eq!(scope.total_count, 6);
            assert_eq!(scope.member_count, 2);

            delete_blocker_inner(&pool, 101, true, Some(true))
                .await
                .expect("delete series for all members");

            let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM blockers")
                .fetch_one(&pool)
                .await
                .expect("count remaining");
            assert_eq!(
                remaining, 0,
                "alle 6 Termine beider Mitglieder muessen weg sein"
            );
        });
    }

    /// BLOCK-08 (D-02/AUD-065): eine manuelle Serie "woechentlich bis 2035"
    /// (der CONTEXT-Testfall) wird bei Instanz 365 gekappt und `truncated`
    /// wird true; eine kurze Gegenprobe-Serie bleibt `truncated == false`.
    #[test]
    fn create_blocker_365_cap_sets_truncated() {
        block_on(async {
            let pool = setup_pool().await;
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (1, 'M1', 'm1@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member");

            let capped = create_blocker_inner(
                &pool,
                vec![1],
                "Probe".to_string(),
                None,
                None,
                "2026-01-01T19:00:00.000Z".to_string(),
                "2026-01-01T21:00:00.000Z".to_string(),
                false,
                Some(RecurrencePattern::Weekly),
                Some(RecurrenceEnd::Date("2035-01-01".to_string())),
            )
            .await
            .expect("weekly series until 2035 must succeed (capped, not rejected)");
            assert_eq!(capped.total_inserted, 365, "muss exakt am 365-Cap greifen");
            assert!(capped.truncated, "muss die Kappung signalisieren");

            let short = create_blocker_inner(
                &pool,
                vec![1],
                "Kurzserie".to_string(),
                None,
                None,
                "2026-02-01T19:00:00.000Z".to_string(),
                "2026-02-01T21:00:00.000Z".to_string(),
                false,
                Some(RecurrencePattern::Weekly),
                Some(RecurrenceEnd::Count(3)),
            )
            .await
            .expect("short series must succeed");
            assert_eq!(short.total_inserted, 3);
            assert!(
                !short.truncated,
                "kurze Serie darf NICHT als gekappt gemeldet werden"
            );
        });
    }

    /// FEED-01 (Phantom-Fix Teil 2, Runde 5): eine herkunftslose Legacy-
    /// Feed-Zeile (source='feed', feed_id IS NULL) ist per
    /// `delete_blocker_inner` loeschbar.
    #[test]
    fn delete_blocker_removes_legacy_feed_row() {
        block_on(async {
            let pool = setup_pool().await;
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (1, 'M1', 'm1@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member");
            sqlx::query(
                "INSERT INTO blockers (id, member_id, source, feed_id, feed_uid, title, start_at, end_at) \
                 VALUES (1, 1, 'feed', NULL, 'legacy-1', 'Legacy', '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z')",
            )
            .execute(&pool)
            .await
            .expect("seed legacy feed row");

            delete_blocker_inner(&pool, 1, false, None)
                .await
                .expect("legacy feed row must be deletable");

            let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM blockers WHERE id = 1")
                .fetch_one(&pool)
                .await
                .expect("count");
            assert_eq!(count, 0);
        });
    }

    /// FEED-01: der gefaehrlichste Teil des neuen Praedikats -- weder eine
    /// `source='caldav'`-Zeile (hat EBENFALLS feed_id IS NULL!) noch eine
    /// live `source='feed'`-Zeile MIT gesetztem feed_id darf ueber
    /// `delete_blocker_inner` loeschbar sein.
    #[test]
    fn delete_blocker_rejects_caldav_and_live_feed_rows() {
        block_on(async {
            let pool = setup_pool().await;
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (1, 'M1', 'm1@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES (10, 1, 'https://feed.test/a.ics', 1)",
            )
            .execute(&pool)
            .await
            .expect("feed");

            sqlx::query(
                "INSERT INTO blockers (id, member_id, source, feed_uid, title, start_at, end_at) \
                 VALUES (1, 1, 'caldav', 'caldav-uid', 'iCloud', '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z')",
            )
            .execute(&pool)
            .await
            .expect("seed caldav row");
            sqlx::query(
                "INSERT INTO blockers (id, member_id, source, feed_id, feed_uid, title, start_at, end_at) \
                 VALUES (2, 1, 'feed', 10, 'live-uid', 'Live-Feed', '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z')",
            )
            .execute(&pool)
            .await
            .expect("seed live feed row");

            let err_caldav = delete_blocker_inner(&pool, 1, false, None)
                .await
                .expect_err("caldav row must not be deletable");
            assert!(err_caldav.to_string().contains("nicht löschbar"));

            let err_live = delete_blocker_inner(&pool, 2, false, None)
                .await
                .expect_err("live feed row must not be deletable");
            assert!(err_live.to_string().contains("nicht löschbar"));

            let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM blockers")
                .fetch_one(&pool)
                .await
                .expect("count");
            assert_eq!(count, 2, "beide Zeilen muessen unveraendert existieren");
        });
    }

    /// FEED-01: `list_blockers_inner` liefert das `deletable`-Flag,
    /// wortgleich zum Loesch-Praedikat -- manual=1, Legacy-feed-NULL=1,
    /// live-feed-mit-feed_id=0, caldav=0. PFLICHT (Runde-6-Gegencheck):
    /// `end_at` weit in der Zukunft seeden, sonst haengt der `(false,false)`-
    /// Default-Filter (`end_at >= <jetzt kanonisch>`, siehe BLOCK-06)
    /// datumsabhaengig am Test statt am deletable-Praedikat.
    #[test]
    fn list_blockers_marks_legacy_deletable() {
        block_on(async {
            let pool = setup_pool().await;
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (1, 'M1', 'm1@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES (10, 1, 'https://feed.test/a.ics', 1)",
            )
            .execute(&pool)
            .await
            .expect("feed");

            sqlx::query(
                "INSERT INTO blockers (id, member_id, source, title, start_at, end_at) \
                 VALUES (1, 1, 'manual', 'Manual', '2099-01-01T00:00:00.000Z', '2099-01-01T23:59:59.000Z')",
            )
            .execute(&pool)
            .await
            .expect("seed manual");
            sqlx::query(
                "INSERT INTO blockers (id, member_id, source, feed_id, feed_uid, title, start_at, end_at) \
                 VALUES (2, 1, 'feed', NULL, 'legacy-uid', 'Legacy', '2099-01-01T00:00:00.000Z', '2099-01-01T23:59:59.000Z')",
            )
            .execute(&pool)
            .await
            .expect("seed legacy");
            sqlx::query(
                "INSERT INTO blockers (id, member_id, source, feed_id, feed_uid, title, start_at, end_at) \
                 VALUES (3, 1, 'feed', 10, 'live-uid', 'Live', '2099-01-01T00:00:00.000Z', '2099-01-01T23:59:59.000Z')",
            )
            .execute(&pool)
            .await
            .expect("seed live");
            sqlx::query(
                "INSERT INTO blockers (id, member_id, source, feed_uid, title, start_at, end_at) \
                 VALUES (4, 1, 'caldav', 'caldav-uid', 'iCloud', '2099-01-01T00:00:00.000Z', '2099-01-01T23:59:59.000Z')",
            )
            .execute(&pool)
            .await
            .expect("seed caldav");

            let blockers = list_blockers_inner(&pool, None, Some(true))
                .await
                .expect("list blockers");
            let deletable_by_id: std::collections::HashMap<i64, i64> =
                blockers.iter().map(|b| (b.id, b.deletable)).collect();

            assert_eq!(
                deletable_by_id.get(&1),
                Some(&1),
                "manual muss deletable=1 sein"
            );
            assert_eq!(
                deletable_by_id.get(&2),
                Some(&1),
                "Legacy-Feed-Zeile muss deletable=1 sein"
            );
            assert_eq!(
                deletable_by_id.get(&3),
                Some(&0),
                "live Feed-Zeile (feed_id gesetzt) muss deletable=0 sein"
            );
            assert_eq!(
                deletable_by_id.get(&4),
                Some(&0),
                "caldav-Zeile muss deletable=0 sein"
            );
        });
    }

    // -------------------------------------------------------------------
    // HI-02 A: Alters-Invalidierung des Conditional-GET-Zustands
    // -------------------------------------------------------------------

    fn feed_row_with(etag: Option<&str>, last_full_fetch_at: Option<&str>) -> FeedRow {
        FeedRow {
            id: 10,
            member_id: 1,
            url: "https://feed.test/a.ics".to_string(),
            filter_mode: "all".to_string(),
            member_name: "Testmitglied".to_string(),
            etag: etag.map(str::to_string),
            last_modified: None,
            last_full_fetch_at: last_full_fetch_at.map(str::to_string),
            label: String::new(),
        }
    }

    fn at(s: &str) -> chrono::DateTime<chrono::Utc> {
        use chrono::TimeZone;
        chrono::Utc.from_utc_datetime(
            &chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").unwrap(),
        )
    }

    // Frischer Zustand -> Conditional GET greift, der Server darf mit 304
    // antworten. Das ist der Normalfall und muss erhalten bleiben.
    #[test]
    fn conditional_headers_kept_while_state_is_fresh() {
        let feed = feed_row_with(Some("\"abc\""), Some("2026-07-30 09:00:00"));
        let headers = conditional_headers_for(&feed, at("2026-08-02 09:00:00"));
        assert!(
            headers.is_some(),
            "3 Tage alt -- der Conditional GET muss weiter genutzt werden"
        );
        assert_eq!(headers.unwrap().etag.as_deref(), Some("\"abc\""));
    }

    // Ueber der Altersgrenze -> Header werden verworfen, der naechste Sync holt
    // den Feed voll ab und expandiert mit frischem Fenster (der eigentliche
    // HI-02-A-Fix).
    #[test]
    fn conditional_headers_dropped_once_state_is_stale() {
        let feed = feed_row_with(Some("\"abc\""), Some("2026-07-01 09:00:00"));
        assert!(
            conditional_headers_for(&feed, at("2026-07-30 09:00:00")).is_none(),
            "29 Tage alt -- es MUSS ein Vollabruf erzwungen werden, sonst waechst \
             das Expansionsfenster nie nach"
        );
    }

    // Genau an der Grenze noch gueltig -- die Regel ist ">", nicht ">=", damit
    // ein taeglicher Sync nicht am Stichtag zufaellig kippt.
    #[test]
    fn conditional_headers_survive_exactly_at_the_age_limit() {
        let feed = feed_row_with(Some("\"abc\""), Some("2026-07-23 09:00:00"));
        assert!(
            conditional_headers_for(&feed, at("2026-07-30 09:00:00")).is_some(),
            "exakt 7 Tage sind noch innerhalb der Grenze"
        );
    }

    // Unbekanntes/fehlendes last_synced_at -> fail-open Richtung Vollabruf.
    // Ein unnoetiger Download ist harmlos, ein eingefrorenes Fenster nicht.
    #[test]
    fn missing_or_unparseable_last_sync_forces_full_fetch() {
        assert!(
            conditional_headers_for(
                &feed_row_with(Some("\"abc\""), None),
                at("2026-07-30 09:00:00")
            )
            .is_none(),
            "ohne last_synced_at darf kein Conditional GET riskiert werden"
        );
        assert!(
            conditional_headers_for(
                &feed_row_with(Some("\"abc\""), Some("kaputt")),
                at("2026-07-30 09:00:00")
            )
            .is_none(),
            "unparsebarer Zeitstempel ebenso"
        );
    }

    // Ohne gespeicherten Zustand gibt es nichts mitzuschicken -- und es darf
    // auch keine leere ConditionalHeaders-Struktur rausgehen.
    #[test]
    fn no_stored_state_means_no_conditional_headers() {
        assert!(
            conditional_headers_for(
                &feed_row_with(None, Some("2026-07-30 09:00:00")),
                at("2026-07-30 09:30:00")
            )
            .is_none(),
            "weder etag noch last_modified -> keine Header"
        );
    }

    // HI-02 A, Regressionstest fuer den Fehler der ERSTEN Fassung dieses Fixes:
    // damals mass die Altersregel `last_synced_at`, das der 304-Pfad selbst auf
    // jetzt setzt -- jeder 304 machte den Zustand wieder "frisch", die Grenze
    // wurde nie erreicht (empirisch 0 Vollabrufe in 400 Tagen taeglichem Sync).
    //
    // Die damaligen Tests waren gruen, weil sie `conditional_headers_for`
    // ISOLIERT mit handgesetzten Zeitstempeln pruefen und den Wert nie durch
    // `handle_not_modified` zurueckschickten. Genau dieselbe Naht-Luecke, die
    // schon CR-01 durchgelassen hatte: von beiden Seiten getestet, in der Mitte
    // durchtrennt. Dieser Test schliesst den Kreis ueber die echte DB.
    #[test]
    fn age_check_survives_a_304_round_trip() {
        block_on(async {
            let pool = setup_pool().await;
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (1, 'M', 'm@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, label, etag, last_synced_at, \
                 last_full_fetch_at) \
                 VALUES (10, 1, 'https://feed.test/a.ics', 'F', '\"abc\"', \
                 datetime('now','-30 days'), datetime('now','-30 days'))",
            )
            .execute(&pool)
            .await
            .expect("feed");

            async fn load(pool: &sqlx::SqlitePool) -> FeedRow {
                let r = sqlx::query(
                    "SELECT id, member_id, url, filter_mode, etag, last_modified, \
                     last_full_fetch_at FROM member_feeds WHERE id = 10",
                )
                .fetch_one(pool)
                .await
                .expect("feed laden");
                FeedRow {
                    id: r.get("id"),
                    member_id: r.get("member_id"),
                    url: r.get("url"),
                    filter_mode: r.get("filter_mode"),
                    member_name: "M".to_string(),
                    etag: r.get("etag"),
                    last_modified: r.get("last_modified"),
                    last_full_fetch_at: r.get("last_full_fetch_at"),
                    label: String::new(),
                }
            }

            let now = chrono::Utc::now();

            assert!(
                conditional_headers_for(&load(&pool).await, now).is_none(),
                "Vorbedingung: 30 Tage alt -> Vollabruf muss erzwungen werden"
            );

            // DER entscheidende Schritt: ein 304 laeuft durch.
            handle_not_modified(&pool, 10).await.expect("304-Pfad");

            assert!(
                conditional_headers_for(&load(&pool).await, now).is_none(),
                "ein 304 darf die Altersuhr NICHT zuruecksetzen -- sonst erreicht die \
                 Grenze nie und das Expansionsfenster friert dauerhaft ein"
            );

            // Gegenprobe: `last_synced_at` wurde vom 304 sehr wohl aktualisiert
            // (die UI-Anzeige "Letzter Sync" und D-12 haengen daran).
            let synced: String =
                sqlx::query_scalar("SELECT last_synced_at FROM member_feeds WHERE id = 10")
                    .fetch_one(&pool)
                    .await
                    .expect("last_synced_at");
            let full: String =
                sqlx::query_scalar("SELECT last_full_fetch_at FROM member_feeds WHERE id = 10")
                    .fetch_one(&pool)
                    .await
                    .expect("last_full_fetch_at");
            assert_ne!(
                synced, full,
                "der 304 aktualisiert last_synced_at, aber NICHT last_full_fetch_at"
            );
        });
    }

    // -----------------------------------------------------------------------
    // 06-04 (D-05/D-06): Bestandsschutz fuer uebersprungene Serien. Seam-Tests
    // laufen Mapping -> Persist auf einer In-Memory-DB mit echten Migrationen.
    // -----------------------------------------------------------------------

    /// Mitglied 1 + Feed 10 (FKs sind AN), passend zu `feed_row_with`.
    async fn seed_member_and_feed(pool: &sqlx::SqlitePool) {
        sqlx::query(
            "INSERT INTO members (id, name, email, active) VALUES (1, 'M1', 'm1@test.local', 1)",
        )
        .execute(pool)
        .await
        .expect("member 1");
        sqlx::query(
            "INSERT INTO member_feeds (id, member_id, url, enabled) \
             VALUES (10, 1, 'https://feed.test/a.ics', 1)",
        )
        .execute(pool)
        .await
        .expect("feed 10");
    }

    /// Alle Feed-UIDs von Feed 10, sortiert.
    async fn feed_uids_of_feed_10(pool: &sqlx::SqlitePool) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT feed_uid FROM blockers WHERE feed_id = 10 AND source = 'feed' ORDER BY feed_uid",
        )
        .fetch_all(pool)
        .await
        .expect("feed uids")
    }

    fn uids_starting_with(uids: &[String], prefix: &str) -> usize {
        uids.iter().filter(|u| u.starts_with(prefix)).count()
    }

    /// Ganztaegige Wochenserie mit UID `S` (COUNT=5 -> 5 Zeilen, nie am 365er-Cap).
    fn series_s(rrule: &str) -> String {
        format!("UID:S\nDTSTART;VALUE=DATE:20270104\nRRULE:{rrule}\nSUMMARY:Serie S")
    }

    const SINGLE_E: &str =
        "UID:E\nDTSTART:20270301T100000Z\nDTEND:20270301T110000Z\nSUMMARY:Einzel E";

    /// Mapping -> bewachter Persist (genau die Uebergabe, die `ingest_feed_body`
    /// in der Produktion macht, hier ohne den member_feeds-UPDATE).
    async fn map_and_persist(
        pool: &sqlx::SqlitePool,
        events: &[&str],
        generation: &str,
    ) -> MappedFeed {
        let calendar: icalendar::Calendar = ics_with(events).parse().unwrap();
        let (window_start, window_end) = wide_window();
        let mapped =
            map_calendar_to_feed(&calendar, "Testmitglied", "all", window_start, window_end);
        persist_feed_occurrences_guarded(
            pool,
            1,
            10,
            &mapped.occurrences,
            generation,
            &PersistGuards {
                protected_uids: &mapped.protected_uids,
                skip_generation_delete: mapped.feed_budget_hit,
                raw_empty: mapped.raw_event_count == 0,
            },
        )
        .await
        .expect("guarded persist");
        mapped
    }

    fn occ_for(uid: &str) -> FeedOccurrence {
        FeedOccurrence {
            feed_uid: uid.to_string(),
            title: "T".to_string(),
            start_at: "2027-03-01T10:00:00.000Z".to_string(),
            end_at: "2027-03-01T11:00:00.000Z".to_string(),
            all_day: false,
        }
    }

    /// D-05: eine uebersprungene Serie (RRULE nicht unterstuetzt) behaelt ihre
    /// importierten Blocker; ein normaler Termin im selben Feed loest trotzdem
    /// den Generation-Delete aus (das war die Luecke).
    #[test]
    fn persist_protected_uid_survives_skipped_series() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;

            let first = map_and_persist(
                &pool,
                &[&series_s("FREQ=WEEKLY;COUNT=5"), SINGLE_E],
                "gen-1",
            )
            .await;
            assert!(first.protected_uids.is_empty());
            let uids = feed_uids_of_feed_10(&pool).await;
            assert_eq!(uids_starting_with(&uids, "S#"), 5, "{uids:?}");

            let second = map_and_persist(&pool, &[&series_s("FREQ=FOO"), SINGLE_E], "gen-2").await;
            assert_eq!(second.protected_uids, vec!["S".to_string()]);
            let uids = feed_uids_of_feed_10(&pool).await;
            assert_eq!(
                uids_starting_with(&uids, "S#"),
                5,
                "die Serie S darf nicht frei werden: {uids:?}"
            );
            assert!(uids.iter().any(|u| u == "E"), "E bleibt: {uids:?}");
        });
    }

    /// D-06: verschwindet die Serien-UID komplett aus dem Feed, loescht der
    /// normale Generation-Delete ihre Blocker.
    #[test]
    fn persist_protected_uid_vanished_uid_deleted() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;

            map_and_persist(
                &pool,
                &[&series_s("FREQ=WEEKLY;COUNT=5"), SINGLE_E],
                "gen-1",
            )
            .await;
            map_and_persist(&pool, &[&series_s("FREQ=FOO"), SINGLE_E], "gen-2").await;
            let third = map_and_persist(&pool, &[SINGLE_E], "gen-3").await;
            assert!(third.protected_uids.is_empty());

            let uids = feed_uids_of_feed_10(&pool).await;
            assert_eq!(uids_starting_with(&uids, "S#"), 0, "{uids:?}");
            assert!(uids.iter().any(|u| u == "E"), "{uids:?}");
        });
    }

    /// D-06 (nur uebersprungene Serien im Feed): keine Okkurrenzen, aber
    /// Schutz-UIDs -> Schutz-UPDATE, dann Generation-Delete -- die verschwundene
    /// Einzel-UID V wird geloescht, die geschuetzte Serie S bleibt.
    #[test]
    fn persist_protected_only_feed_deletes_vanished() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;
            let v = "UID:V\nDTSTART:20270302T100000Z\nDTEND:20270302T110000Z\nSUMMARY:Einzel V";

            map_and_persist(&pool, &[&series_s("FREQ=WEEKLY;COUNT=5"), v], "gen-1").await;
            let uids = feed_uids_of_feed_10(&pool).await;
            assert_eq!(uids.len(), 6, "{uids:?}");

            let second = map_and_persist(&pool, &[&series_s("FREQ=FOO")], "gen-2").await;
            assert!(second.occurrences.is_empty());
            assert_eq!(second.protected_uids, vec!["S".to_string()]);

            let uids = feed_uids_of_feed_10(&pool).await;
            assert_eq!(uids_starting_with(&uids, "S#"), 5, "S bleibt: {uids:?}");
            assert!(
                !uids.iter().any(|u| u == "V"),
                "V ist verschwunden: {uids:?}"
            );
        });
    }

    /// Ganztaegige Tagesserie 01.12.2026 .. UNTIL (62 Tage bis 31.01.2027).
    fn until_series(until: &str) -> String {
        format!(
            "UID:G\nDTSTART;VALUE=DATE:20261201\nRRULE:FREQ=DAILY;UNTIL={until}\nSUMMARY:Urlaub"
        )
    }

    /// Anzahl Zeilen von Feed 10 mit exakt dieser `last_seen_sync`-Generation.
    async fn rows_with_generation(pool: &sqlx::SqlitePool, generation: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM blockers WHERE feed_id = 10 AND source = 'feed' \
             AND last_seen_sync = ?",
        )
        .bind(generation)
        .fetch_one(pool)
        .await
        .expect("generation count")
    }

    /// AVL-01 (Schluesselstabilitaet): dieselbe Serie mit `UNTIL=...Z` und mit
    /// schwebendem `UNTIL=20270131` liefert dieselben 62 `feed_uid`s -- die
    /// bereits importierten Instanzen werden an Ort und Stelle aktualisiert,
    /// keine wird geloescht. Die 62 im zweiten Mapping werden ausdruecklich
    /// geprueft: die Zeilenzahl allein bliebe durch den 06-04-Schutz auch ohne
    /// Fix gruen.
    #[test]
    fn until_key_stability_across_z_forms() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;

            let first = map_and_persist(&pool, &[&until_series("20270131T225959Z")], "gen-1").await;
            assert_eq!(first.occurrences.len(), 62);
            let uids_gen1 = feed_uids_of_feed_10(&pool).await;
            assert_eq!(uids_gen1.len(), 62, "{uids_gen1:?}");

            let second = map_and_persist(&pool, &[&until_series("20270131")], "gen-2").await;
            assert_eq!(
                second.occurrences.len(),
                62,
                "die Serie muss expandiert werden, nicht nur geschuetzt sein"
            );
            assert!(second.warnings.is_empty(), "{:?}", second.warnings);
            assert!(second.protected_uids.is_empty(), "nicht uebersprungen");

            let uids_gen2 = feed_uids_of_feed_10(&pool).await;
            assert_eq!(uids_gen2, uids_gen1, "identische feed_uid-Menge");
            assert_eq!(
                rows_with_generation(&pool, "gen-1").await,
                0,
                "alle Zeilen wurden per Upsert auf gen-2 gehoben"
            );
            assert_eq!(rows_with_generation(&pool, "gen-2").await, 62);
        });
    }

    /// AVL-01: Zeilen aus gen-1 bleiben erhalten, wenn die Serie in gen-2 wegen
    /// eines unlesbaren UNTIL uebersprungen wird (geschuetzt, D-07-Warnung);
    /// ist der UNTIL in gen-3 schwebend/lesbar, expandiert sie wieder mit
    /// denselben Schluesseln.
    #[test]
    fn until_skipped_then_fixed_keeps_rows() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;

            let first = map_and_persist(&pool, &[&until_series("20270131T225959Z")], "gen-1").await;
            assert_eq!(first.occurrences.len(), 62);
            let uids_gen1 = feed_uids_of_feed_10(&pool).await;
            assert_eq!(uids_gen1.len(), 62);

            // gen-2: UNTIL unlesbar -> Serie uebersprungen, UID geschuetzt.
            let second = map_and_persist(&pool, &[&until_series("2027-01-31")], "gen-2").await;
            assert!(second.occurrences.is_empty());
            assert_eq!(second.protected_uids, vec!["G".to_string()]);
            assert_eq!(
                second.warnings,
                vec![
                    "Serie 'Urlaub' übersprungen: Wiederholungsregel nicht unterstützt \u{2013} vorhandene Sperrtermine bleiben erhalten"
                        .to_string()
                ]
            );
            assert_eq!(feed_uids_of_feed_10(&pool).await, uids_gen1);

            // gen-3: schwebender UNTIL -> wieder 62 Instanzen, gleiche Schluessel.
            let third = map_and_persist(&pool, &[&until_series("20270131")], "gen-3").await;
            assert_eq!(third.occurrences.len(), 62);
            assert!(third.warnings.is_empty(), "{:?}", third.warnings);
            assert_eq!(feed_uids_of_feed_10(&pool).await, uids_gen1);
            assert_eq!(rows_with_generation(&pool, "gen-3").await, 62);
        });
    }

    // -----------------------------------------------------------------------
    // AVL-04 / D-14: ein Termin, der vor dem Fensterbeginn startet, aber danach
    // endet, ist ein Blocker (Ueberlappung statt Start-Cutoff).
    // -----------------------------------------------------------------------

    /// Fenster 2027-01-10 .. 2028-01-10 (Berlin).
    fn window_jan_2027() -> (
        chrono::DateTime<chrono_tz::Tz>,
        chrono::DateTime<chrono_tz::Tz>,
    ) {
        window_from(2027, 1, 10)
    }

    /// Fenster `y-m-d 00:00` .. ein Jahr spaeter (Berlin).
    fn window_from(
        y: i32,
        m: u32,
        d: u32,
    ) -> (
        chrono::DateTime<chrono_tz::Tz>,
        chrono::DateTime<chrono_tz::Tz>,
    ) {
        use chrono::TimeZone;
        let start = chrono_tz::Europe::Berlin
            .with_ymd_and_hms(y, m, d, 0, 0, 0)
            .unwrap();
        let end = chrono_tz::Europe::Berlin
            .with_ymd_and_hms(y + 1, m, d, 0, 0, 0)
            .unwrap();
        (start, end)
    }

    /// Kurzform fuer Assert-Meldungen (`FeedOccurrence` ist nicht `Debug`).
    fn brief(occs: &[FeedOccurrence]) -> Vec<(String, String, String)> {
        occs.iter()
            .map(|o| (o.feed_uid.clone(), o.start_at.clone(), o.end_at.clone()))
            .collect()
    }

    /// Mapping mit frei waehlbarem Fenster und Filter.
    fn map_in(
        events: &[&str],
        filter_mode: &str,
        window: (
            chrono::DateTime<chrono_tz::Tz>,
            chrono::DateTime<chrono_tz::Tz>,
        ),
    ) -> MappedFeed {
        let calendar: icalendar::Calendar = ics_with(events).parse().unwrap();
        map_calendar_to_feed(&calendar, "Testmitglied", filter_mode, window.0, window.1)
    }

    /// Mapping -> bewachter Persist mit frei waehlbarem Fenster.
    async fn map_and_persist_in(
        pool: &sqlx::SqlitePool,
        events: &[&str],
        generation: &str,
        window: (
            chrono::DateTime<chrono_tz::Tz>,
            chrono::DateTime<chrono_tz::Tz>,
        ),
    ) -> MappedFeed {
        let mapped = map_in(events, "all", window);
        persist_feed_occurrences_guarded(
            pool,
            1,
            10,
            &mapped.occurrences,
            generation,
            &PersistGuards {
                protected_uids: &mapped.protected_uids,
                skip_generation_delete: mapped.feed_budget_hit,
                raw_empty: mapped.raw_event_count == 0,
            },
        )
        .await
        .expect("guarded persist");
        mapped
    }

    /// 21-taegige Tour, beginnt 9 Tage vor dem Fenster (Fenster ab 10.01.2027).
    const TOUR_TIMED: &str = "UID:tour
DTSTART;TZID=Europe/Berlin:20270101T100000
DTEND;TZID=Europe/Berlin:20270122T180000
SUMMARY:Tour";

    /// AVL-04 / D-14: Start vor dem Fenster, Ende danach -> ein Blocker.
    #[test]
    fn long_event_overlaps_window_single() {
        let mapped = map_in(&[TOUR_TIMED], "all", window_jan_2027());
        assert_eq!(
            mapped.occurrences.len(),
            1,
            "{:?}",
            brief(&mapped.occurrences)
        );
        let occ = &mapped.occurrences[0];
        assert_eq!(occ.feed_uid, "tour");
        assert_eq!(occ.start_at, "2027-01-01T10:00:00.000Z");
        assert_eq!(occ.end_at, "2027-01-22T18:00:00.000Z");
    }

    /// Erfolgskriterium 2: die Tour liegt im Feed, beginnt vor dem Fenster und
    /// wird vom Generation-Delete des naechsten Syncs NICHT geloescht. Zweiter
    /// Sync mit spaeterem Fenster (Start 19 Tage hinter dem Fensterbeginn).
    #[test]
    fn long_event_overlaps_window_persist_survives() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;

            let first =
                map_and_persist_in(&pool, &[TOUR_TIMED, SINGLE_E], "gen-1", window_jan_2027())
                    .await;
            assert_eq!(
                first.occurrences.len(),
                2,
                "{:?}",
                brief(&first.occurrences)
            );
            let uids = feed_uids_of_feed_10(&pool).await;
            assert_eq!(uids_starting_with(&uids, "tour"), 1, "{uids:?}");

            let second = map_and_persist_in(
                &pool,
                &[TOUR_TIMED, SINGLE_E],
                "gen-2",
                window_from(2027, 1, 20),
            )
            .await;
            assert_eq!(
                second.occurrences.len(),
                2,
                "{:?}",
                brief(&second.occurrences)
            );
            let uids = feed_uids_of_feed_10(&pool).await;
            assert_eq!(uids_starting_with(&uids, "tour"), 1, "{uids:?}");
            let seen: String = sqlx::query_scalar(
                "SELECT last_seen_sync FROM blockers WHERE feed_id = 10 AND feed_uid = 'tour'",
            )
            .fetch_one(&pool)
            .await
            .expect("tour row");
            assert_eq!(seen, "gen-2", "per Upsert auf die neue Generation gehoben");
        });
    }

    /// Ende vor dem Fensterbeginn -> weiterhin verworfen.
    #[test]
    fn long_event_overlaps_window_ended_before_dropped() {
        let mapped = map_in(
            &["UID:old
DTSTART;TZID=Europe/Berlin:20270101T100000
DTEND;TZID=Europe/Berlin:20270105T100000
SUMMARY:Alt"],
            "all",
            window_jan_2027(),
        );
        assert!(
            mapped.occurrences.is_empty(),
            "{:?}",
            brief(&mapped.occurrences)
        );
    }

    /// Ganztaegiger Urlaub 30.12.2026 .. 19.01.2027 (DTEND exklusiv).
    #[test]
    fn long_event_overlaps_window_allday_vacation() {
        let mapped = map_in(
            &["UID:vac
DTSTART;VALUE=DATE:20261230
DTEND;VALUE=DATE:20270120
SUMMARY:Urlaub"],
            "all",
            window_jan_2027(),
        );
        assert_eq!(
            mapped.occurrences.len(),
            1,
            "{:?}",
            brief(&mapped.occurrences)
        );
        let occ = &mapped.occurrences[0];
        assert!(occ.all_day);
        assert_eq!(occ.start_at, "2026-12-30T00:00:00.000Z");
        assert_eq!(occ.end_at, "2027-01-19T23:59:59.000Z");
    }

    /// Wochenserie, ganztaegig Fr-So (3 Tage): die Instanz 08.-10.01.2027 beginnt
    /// vor dem Fensterbeginn (10.01.), endet aber danach -> enthalten; die
    /// Instanz 01.-03.01. endet davor -> nicht enthalten.
    #[test]
    fn long_event_overlaps_window_series_instance() {
        let mapped = map_in(
            &["UID:wk
DTSTART;VALUE=DATE:20261225
DTEND;VALUE=DATE:20261228
RRULE:FREQ=WEEKLY;COUNT=8
SUMMARY:Wochenende"],
            "all",
            window_jan_2027(),
        );
        let straddling = mapped
            .occurrences
            .iter()
            .find(|o| o.start_at == "2027-01-08T00:00:00.000Z")
            .unwrap_or_else(|| panic!("Instanz 08.01. fehlt: {:?}", brief(&mapped.occurrences)));
        assert_eq!(straddling.end_at, "2027-01-10T23:59:59.000Z");
        assert!(
            !mapped
                .occurrences
                .iter()
                .any(|o| o.start_at == "2027-01-01T00:00:00.000Z"),
            "Instanz 01.-03.01. endet vor dem Fenster: {:?}",
            brief(&mapped.occurrences)
        );
        assert!(
            mapped
                .occurrences
                .iter()
                .any(|o| o.start_at == "2027-01-15T00:00:00.000Z"),
            "Instanzen im Fenster bleiben"
        );
    }

    /// RDATE-only-Master (ohne RRULE): Wert 08.01.2027, Spanne 3 Tage -> enthalten.
    #[test]
    fn long_event_overlaps_window_rdate_instance() {
        let mapped = map_in(
            &["UID:rd
DTSTART;VALUE=DATE:20261215
DTEND;VALUE=DATE:20261218
RDATE;VALUE=DATE:20270108
SUMMARY:Rdate"],
            "all",
            window_jan_2027(),
        );
        assert_eq!(
            mapped.occurrences.len(),
            1,
            "{:?}",
            brief(&mapped.occurrences)
        );
        assert_eq!(mapped.occurrences[0].start_at, "2027-01-08T00:00:00.000Z");
        assert_eq!(mapped.occurrences[0].end_at, "2027-01-10T23:59:59.000Z");
    }

    /// Timed-Wochenserie 01.01.2027 .. (6 Termine) mit Override fuer den 15.01.
    const WEEKLY_TIMED: &str = "UID:ser
DTSTART;TZID=Europe/Berlin:20270101T100000
DTEND;TZID=Europe/Berlin:20270101T110000
RRULE:FREQ=WEEKLY;COUNT=6
SUMMARY:Probe";

    /// Override des 15.01.-Termins, komplett vor das Fenster verschoben: es gibt
    /// weder eine Dezember-Okkurrenz noch (der Wasserfall!) die Original-Instanz
    /// vom 15.01. Der Filter muss NACH `merge_overrides` laufen.
    #[test]
    fn long_event_overlaps_window_override_moved_out() {
        let mapped = map_in(
            &[
                WEEKLY_TIMED,
                "UID:ser
RECURRENCE-ID;TZID=Europe/Berlin:20270115T100000
DTSTART;TZID=Europe/Berlin:20261220T100000
DTEND;TZID=Europe/Berlin:20261221T100000
SUMMARY:Probe verschoben",
            ],
            "all",
            window_jan_2027(),
        );
        let occs = brief(&mapped.occurrences);
        assert!(
            !mapped
                .occurrences
                .iter()
                .any(|o| o.start_at.starts_with("2026-12")),
            "verschobener Override liegt vor dem Fenster: {occs:?}"
        );
        assert!(
            !mapped
                .occurrences
                .iter()
                .any(|o| o.feed_uid.starts_with("ser#2027-01-15")),
            "die ersetzte Original-Instanz darf nicht wiederkehren: {occs:?}"
        );
        assert_eq!(
            mapped.occurrences.len(),
            3,
            "22.01., 29.01., 05.02.: {occs:?}"
        );
    }

    /// Override, der den Fensterbeginn ueberspannt (05.01. .. 12.01.) -> behalten,
    /// unter dem Schluessel der ersetzten Instanz (15.01.).
    #[test]
    fn long_event_overlaps_window_override_spanning_cutoff() {
        let mapped = map_in(
            &[
                WEEKLY_TIMED,
                "UID:ser
RECURRENCE-ID;TZID=Europe/Berlin:20270115T100000
DTSTART;TZID=Europe/Berlin:20270105T100000
DTEND;TZID=Europe/Berlin:20270112T100000
SUMMARY:Probe lang",
            ],
            "all",
            window_jan_2027(),
        );
        let occs = brief(&mapped.occurrences);
        let kept = mapped
            .occurrences
            .iter()
            .find(|o| o.feed_uid.starts_with("ser#2027-01-15"))
            .unwrap_or_else(|| panic!("Override fehlt: {occs:?}"));
        assert_eq!(kept.start_at, "2027-01-05T10:00:00.000Z");
        assert_eq!(kept.end_at, "2027-01-12T10:00:00.000Z");
        assert_eq!(
            mapped.occurrences.len(),
            4,
            "Override + 22.01., 29.01., 05.02.: {occs:?}"
        );
    }

    /// Override-only-Gruppen (Master fehlt im Feed): vor dem Fenster beendet ->
    /// verworfen, den Fensterbeginn ueberspannend -> behalten.
    #[test]
    fn long_event_overlaps_window_masterless_override() {
        let mapped = map_in(
            &[
                "UID:m1
RECURRENCE-ID;TZID=Europe/Berlin:20261220T100000
DTSTART;TZID=Europe/Berlin:20261220T100000
DTEND;TZID=Europe/Berlin:20261221T100000
SUMMARY:Alt",
                "UID:m2
RECURRENCE-ID;TZID=Europe/Berlin:20270105T100000
DTSTART;TZID=Europe/Berlin:20270105T100000
DTEND;TZID=Europe/Berlin:20270112T100000
SUMMARY:Lang",
            ],
            "all",
            window_jan_2027(),
        );
        let occs = brief(&mapped.occurrences);
        assert_eq!(mapped.occurrences.len(), 1, "{occs:?}");
        assert!(
            mapped.occurrences[0].feed_uid.starts_with("m2#"),
            "{occs:?}"
        );
        assert_eq!(mapped.occurrences[0].end_at, "2027-01-12T10:00:00.000Z");
    }

    /// Jahres-Cap + Lookback: DTEND im Jahr 9999 wird durch die Serien-Pruefung
    /// (Schicht a) zur 1-h-Fallback-Spanne; der Lookback nutzt diese Spanne und
    /// zieht keine Tausende Vorfenster-Instanzen. Nur der 01.01.2028 liegt im
    /// Fenster (der 01.01.2027 endet vor dem Fensterbeginn).
    #[test]
    fn long_event_overlaps_window_year_cap_series() {
        let mapped = map_in(
            &["UID:yc
DTSTART:20000101T100000Z
DTEND:99991231T100000Z
RRULE:FREQ=YEARLY
SUMMARY:Absurd"],
            "all",
            window_jan_2027(),
        );
        let occs = brief(&mapped.occurrences);
        assert_eq!(mapped.occurrences.len(), 1, "{occs:?}");
        let occ = &mapped.occurrences[0];
        assert!(occ.start_at.starts_with("2028-01-01T"), "{occs:?}");
        assert!(!occ.end_at.starts_with('+'), "{occs:?}");
        let start = chrono::NaiveDateTime::parse_from_str(&occ.start_at, "%Y-%m-%dT%H:%M:%S%.3fZ")
            .expect("start");
        let end = chrono::NaiveDateTime::parse_from_str(&occ.end_at, "%Y-%m-%dT%H:%M:%S%.3fZ")
            .expect("end");
        assert_eq!(end - start, chrono::TimeDelta::hours(1), "{occs:?}");
        let ws = chrono::NaiveDate::from_ymd_opt(2027, 1, 10)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap();
        assert!(end > ws, "jedes Ende liegt nach dem Fensterbeginn");
    }

    /// D-15: `filter_mode = "all_day"` laesst Zeit-Termine ab 24 h durch (eine
    /// Tour von Mo bis Fr ist kein Probentermin); kuerzere bleiben gefiltert.
    #[test]
    fn filter_all_day_long_timed() {
        let mapped = map_in(
            &[
                "UID:tour
DTSTART;TZID=Europe/Berlin:20270201T100000
DTEND;TZID=Europe/Berlin:20270205T180000
SUMMARY:Tour",
                "UID:probe
DTSTART;TZID=Europe/Berlin:20270202T190000
DTEND;TZID=Europe/Berlin:20270202T220000
SUMMARY:Probe",
                "UID:frei
DTSTART;VALUE=DATE:20270210
DTEND;VALUE=DATE:20270211
SUMMARY:Frei",
            ],
            "all_day",
            wide_window(),
        );
        let uids: Vec<&str> = mapped
            .occurrences
            .iter()
            .map(|o| o.feed_uid.as_str())
            .collect();
        assert!(uids.contains(&"tour"), "Tour ab 24 h bleibt: {uids:?}");
        assert!(uids.contains(&"frei"), "Ganztaegig bleibt: {uids:?}");
        assert!(
            !uids.contains(&"probe"),
            "3-h-Probe wird gefiltert: {uids:?}"
        );
    }

    /// D-15 Grenze: genau 24 h passen, 23:59 h nicht.
    #[test]
    fn filter_all_day_exactly_24h() {
        let mapped = map_in(
            &[
                "UID:t24
DTSTART;TZID=Europe/Berlin:20270201T100000
DTEND;TZID=Europe/Berlin:20270202T100000
SUMMARY:24 h",
                "UID:t23
DTSTART;TZID=Europe/Berlin:20270203T100000
DTEND;TZID=Europe/Berlin:20270204T095900
SUMMARY:23:59 h",
            ],
            "all_day",
            wide_window(),
        );
        let uids: Vec<&str> = mapped
            .occurrences
            .iter()
            .map(|o| o.feed_uid.as_str())
            .collect();
        assert_eq!(uids, vec!["t24"], "{uids:?}");
    }

    /// T-06-08: UIDs sind Angreifer-Daten. `%`/`_` in einer geschuetzten UID
    /// duerfen keine Nachbar-UID stempeln (kein LIKE-Wildcard).
    #[test]
    fn persist_protected_uid_wildcard_is_literal() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;

            let seed = [occ_for("a%_#1"), occ_for("abc#1"), occ_for("abcd#1")];
            persist_feed_occurrences_guarded(
                &pool,
                1,
                10,
                &seed,
                "gen-1",
                &PersistGuards::default(),
            )
            .await
            .expect("seed");

            let protected = vec!["a%_".to_string()];
            persist_feed_occurrences_guarded(
                &pool,
                1,
                10,
                &[occ_for("E")],
                "gen-2",
                &PersistGuards {
                    protected_uids: &protected,
                    ..Default::default()
                },
            )
            .await
            .expect("guarded");

            let uids = feed_uids_of_feed_10(&pool).await;
            assert!(uids.iter().any(|u| u == "a%_#1"), "geschuetzt: {uids:?}");
            assert!(
                !uids.iter().any(|u| u == "abc#1"),
                "`a%_` ist kein Muster, abc#1 muss fallen: {uids:?}"
            );
            assert!(!uids.iter().any(|u| u == "abcd#1"), "{uids:?}");
        });
    }

    /// Der `#`-Trenner verhindert, dass `abc` die UID `abcd` mitschuetzt.
    #[test]
    fn persist_protected_uid_prefix_needs_separator() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;

            let seed = [occ_for("abc#1"), occ_for("abcd#1"), occ_for("abc")];
            persist_feed_occurrences_guarded(
                &pool,
                1,
                10,
                &seed,
                "gen-1",
                &PersistGuards::default(),
            )
            .await
            .expect("seed");

            let protected = vec!["abc".to_string()];
            persist_feed_occurrences_guarded(
                &pool,
                1,
                10,
                &[occ_for("E")],
                "gen-2",
                &PersistGuards {
                    protected_uids: &protected,
                    ..Default::default()
                },
            )
            .await
            .expect("guarded");

            let uids = feed_uids_of_feed_10(&pool).await;
            assert!(uids.iter().any(|u| u == "abc#1"), "{uids:?}");
            assert!(uids.iter().any(|u| u == "abc"), "{uids:?}");
            assert!(!uids.iter().any(|u| u == "abcd#1"), "{uids:?}");
        });
    }

    /// Naht durch die Produktions-Uebergabe: `ingest_feed_body` muss
    /// `MappedFeed.protected_uids` an den Persist reichen. Wird dort eine leere
    /// Liste uebergeben, loescht der Generation-Delete (E laeuft mit) die
    /// S-Zeilen -- dieser Test faellt dann.
    #[test]
    fn persist_protected_ingest_seam_keeps_skipped_series() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;
            let feed = feed_row_with(None, None);
            let (window_start, window_end) = wide_window();

            let ics_1 = ics_with(&[&series_s("FREQ=WEEKLY;COUNT=5"), SINGLE_E]);
            let (count_1, _warnings) = ingest_feed_body(
                &pool,
                &feed,
                FetchedFeed {
                    body: ics_1,
                    etag: None,
                    last_modified: None,
                },
                window_start,
                window_end,
                &MappingBudget::production(),
            )
            .await
            .expect("ingest 1");
            assert_eq!(count_1, 6);
            let uids = feed_uids_of_feed_10(&pool).await;
            assert_eq!(uids_starting_with(&uids, "S#"), 5, "{uids:?}");

            let ics_2 = ics_with(&[&series_s("FREQ=FOO"), SINGLE_E]);
            let (count_2, warnings) = ingest_feed_body(
                &pool,
                &feed,
                FetchedFeed {
                    body: ics_2,
                    etag: None,
                    last_modified: None,
                },
                window_start,
                window_end,
                &MappingBudget::production(),
            )
            .await
            .expect("ingest 2");
            assert!(
                warnings.iter().any(|w| w.contains("Serie S")),
                "{warnings:?}"
            );

            let uids = feed_uids_of_feed_10(&pool).await;
            assert_eq!(
                uids_starting_with(&uids, "S#"),
                5,
                "uebersprungene Serie muss ueber die Naht geschuetzt bleiben: {uids:?}"
            );
            assert!(uids.iter().any(|u| u == "E"), "{uids:?}");

            let event_count: i64 =
                sqlx::query_scalar("SELECT event_count FROM member_feeds WHERE id = 10")
                    .fetch_one(&pool)
                    .await
                    .expect("event_count");
            assert_eq!(event_count, count_2 as i64);
        });
    }

    /// SEC-02 (07-01, D-09/D-11): ein zu tief verschachtelter Feed-Body wird vor
    /// dem Parse abgelehnt; `ingest_feed_body` verhaelt sich wie bei einem
    /// Parse-Fehler (`Err`), bestehende Zeilen des Feeds bleiben unveraendert.
    /// Testtiefe nie ueber 9 (D-14): ohne Vorpruefung parst der Body, es gibt
    /// keinen echten Stack-Overflow.
    #[test]
    fn ics_guard_feed_ingest_rejects_deep_keeps_rows() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;
            let feed = feed_row_with(None, None);
            let (window_start, window_end) = wide_window();

            let single = |uid: &str| {
                format!(
                    "UID:{uid}\nDTSTART:20270301T100000Z\nDTEND:20270301T110000Z\nSUMMARY:Einzel {uid}"
                )
            };

            let ok_ics = ics_with(&[&single("U1")]);
            let (count_1, _w) = ingest_feed_body(
                &pool,
                &feed,
                FetchedFeed {
                    body: ok_ics,
                    etag: None,
                    last_modified: None,
                },
                window_start,
                window_end,
                &MappingBudget::production(),
            )
            .await
            .expect("ingest 1");
            assert_eq!(count_1, 1);
            assert_eq!(feed_uids_of_feed_10(&pool).await, vec!["U1".to_string()]);

            // Gesamttiefe 9: VCALENDAR (1) + 8 verschachtelte X-A. Ein
            // oberstes VEVENT U2 ist vorhanden, damit der Body ohne Guard
            // tatsaechlich Zeilen erzeugen wuerde.
            let mut deep = ics_with(&[&single("U2")]);
            deep = deep.replace("END:VCALENDAR\r\n", "");
            for _ in 0..8 {
                deep.push_str("BEGIN:X-A\r\n");
            }
            for _ in 0..8 {
                deep.push_str("END:X-A\r\n");
            }
            deep.push_str("END:VCALENDAR\r\n");

            let result = ingest_feed_body(
                &pool,
                &feed,
                FetchedFeed {
                    body: deep,
                    etag: None,
                    last_modified: None,
                },
                window_start,
                window_end,
                &MappingBudget::production(),
            )
            .await;
            assert_eq!(
                result.err().as_deref(),
                Some("Ungültiges ICS-Format"),
                "Tiefe-9-Body muss vor dem Parse abgelehnt werden"
            );
            assert_eq!(
                feed_uids_of_feed_10(&pool).await,
                vec!["U1".to_string()],
                "bestehende Zeile U1 bleibt, U2 wird nicht importiert"
            );
        });
    }

    // -----------------------------------------------------------------------
    // 06-04 (D-17): Events ohne UID/DTSTART werden nur geloggt; die (Master-)UID
    // wird geschuetzt, damit ein defekter Eintrag das Mitglied nicht frei macht.
    // -----------------------------------------------------------------------

    /// D-17: Serien-Master mit RRULE, aber ohne DTSTART -> UID geschuetzt, keine
    /// Nutzer-Warnung, importierte Zeilen bleiben (das normale Event E loest den
    /// Generation-Delete aus).
    #[test]
    fn d17_master_without_dtstart_protects_uid() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;
            let good =
                "UID:M\nDTSTART;VALUE=DATE:20270111\nRRULE:FREQ=WEEKLY;COUNT=3\nSUMMARY:Serie M";
            let broken = "UID:M\nRRULE:FREQ=WEEKLY;COUNT=3\nSUMMARY:Serie M";

            map_and_persist(&pool, &[good, SINGLE_E], "gen-1").await;
            let uids = feed_uids_of_feed_10(&pool).await;
            assert_eq!(uids_starting_with(&uids, "M#"), 3, "{uids:?}");

            let second = map_and_persist(&pool, &[broken, SINGLE_E], "gen-2").await;
            assert!(second.protected_uids.contains(&"M".to_string()));
            assert!(second.warnings.is_empty(), "{:?}", second.warnings);
            let uids = feed_uids_of_feed_10(&pool).await;
            assert_eq!(uids_starting_with(&uids, "M#"), 3, "{uids:?}");
        });
    }

    /// D-17: Einzeltermin ohne DTSTART -> UID geschuetzt, Zeile bleibt.
    #[test]
    fn d17_single_without_dtstart_protects_uid() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;
            let good = "UID:M\nDTSTART:20270310T100000Z\nDTEND:20270310T110000Z\nSUMMARY:Einzel M";
            let broken = "UID:M\nSUMMARY:Einzel M";

            map_and_persist(&pool, &[good, SINGLE_E], "gen-1").await;
            let second = map_and_persist(&pool, &[broken, SINGLE_E], "gen-2").await;
            assert!(second.protected_uids.contains(&"M".to_string()));
            assert!(second.warnings.is_empty(), "{:?}", second.warnings);
            let uids = feed_uids_of_feed_10(&pool).await;
            assert!(uids.iter().any(|u| u == "M"), "M bleibt: {uids:?}");
        });
    }

    /// D-17 (Gegenprobe): ein Einzeltermin VOR dem Fenster-Cutoff ist KEIN
    /// Schutzfall -- sonst blieben vergangene Blocker ewig stehen.
    #[test]
    fn d17_past_single_is_not_protected() {
        let calendar: icalendar::Calendar = ics_with(&["UID:old@test
DTSTART:20190101T100000Z
DTEND:20190101T110000Z
SUMMARY:Alt"])
        .parse()
        .unwrap();
        let (window_start, window_end) = wide_window();
        let mapped =
            map_calendar_to_feed(&calendar, "Testmitglied", "all", window_start, window_end);
        assert!(mapped.occurrences.is_empty());
        assert!(
            mapped.protected_uids.is_empty(),
            "{:?}",
            mapped.protected_uids
        );
    }

    /// D-17: Override ohne DTSTART -> Master-UID geschuetzt, die uebrigen
    /// Serien-Instanzen werden weiter ausgegeben.
    #[test]
    fn d17_override_without_dtstart_protects_master() {
        let calendar: icalendar::Calendar = ics_with(&[
            "UID:M\nDTSTART;VALUE=DATE:20270111\nRRULE:FREQ=WEEKLY;COUNT=3\nSUMMARY:Serie M",
            "UID:M\nRECURRENCE-ID;VALUE=DATE:20270118\nSUMMARY:Override ohne Start",
        ])
        .parse()
        .unwrap();
        let (window_start, window_end) = wide_window();
        let mapped =
            map_calendar_to_feed(&calendar, "Testmitglied", "all", window_start, window_end);
        assert!(
            mapped.protected_uids.contains(&"M".to_string()),
            "{:?}",
            mapped.protected_uids
        );
        assert_eq!(
            mapped
                .occurrences
                .iter()
                .filter(|o| o.feed_uid.starts_with("M#"))
                .count(),
            3,
            "die restlichen Instanzen bleiben erhalten"
        );
    }

    /// D-17: VEVENT ohne UID -> nichts zu schuetzen, nur Log; kein Panic, keine
    /// Okkurrenz, keine Warnung.
    #[test]
    fn d17_event_without_uid_is_ignored() {
        let calendar: icalendar::Calendar =
            ics_with(&["DTSTART:20270301T100000Z\nDTEND:20270301T110000Z\nSUMMARY:Ohne UID"])
                .parse()
                .unwrap();
        let (window_start, window_end) = wide_window();
        let mapped =
            map_calendar_to_feed(&calendar, "Testmitglied", "all", window_start, window_end);
        assert!(mapped.occurrences.is_empty());
        assert!(mapped.warnings.is_empty());
        assert!(mapped.protected_uids.is_empty());
    }

    /// D-17: masterloser Override (nur RECURRENCE-ID-Events im Feed) ohne
    /// DTSTART -> UID geschuetzt, importierte Zeile bleibt.
    #[test]
    fn d17_masterless_override_without_dtstart_protects_uid() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;
            let good = "UID:O\nRECURRENCE-ID:20270118T100000Z\nDTSTART:20270119T100000Z\nDTEND:20270119T110000Z\nSUMMARY:Override O";
            let broken = "UID:O\nRECURRENCE-ID:20270118T100000Z\nSUMMARY:Override O";

            map_and_persist(&pool, &[good, SINGLE_E], "gen-1").await;
            let uids = feed_uids_of_feed_10(&pool).await;
            assert_eq!(uids_starting_with(&uids, "O#"), 1, "{uids:?}");

            let second = map_and_persist(&pool, &[broken, SINGLE_E], "gen-2").await;
            assert!(second.protected_uids.contains(&"O".to_string()));
            let uids = feed_uids_of_feed_10(&pool).await;
            assert_eq!(uids_starting_with(&uids, "O#"), 1, "{uids:?}");
        });
    }

    // -----------------------------------------------------------------------
    // 06-04 Gap (D-17): Gruppierung nach PRAESENZ der RECURRENCE-ID-Property.
    // `get_recurrence_id()` liefert bei unparsebarem Wert None -- ein solches
    // VEVENT darf weder den Master ueberschreiben noch stillschweigend
    // verschwinden, sondern muss als (defekter) Override die UID schuetzen.
    // -----------------------------------------------------------------------

    const SERIES_M: &str =
        "UID:M\nDTSTART;VALUE=DATE:20270111\nRRULE:FREQ=WEEKLY;COUNT=3\nSUMMARY:Serie M";
    /// Defekter Override: RECURRENCE-ID-Wert nicht parsebar, aber eigene
    /// DTSTART/DTEND vorhanden (so wuerde er als Einzeltermin `M` gemappt).
    const BROKEN_OVERRIDE_M: &str = "UID:M\nRECURRENCE-ID:garbage\nDTSTART:20270119T100000Z\nDTEND:20270119T110000Z\nSUMMARY:Override kaputt";

    fn map_events(events: &[&str]) -> MappedFeed {
        let calendar: icalendar::Calendar = ics_with(events).parse().unwrap();
        let (window_start, window_end) = wide_window();
        map_calendar_to_feed(&calendar, "Testmitglied", "all", window_start, window_end)
    }

    /// Produktionsnaht `ingest_feed_body` fuer einen Feed-Body aus VEVENT-Bodies.
    async fn ingest_events(pool: &sqlx::SqlitePool, events: &[&str]) {
        let feed = feed_row_with(None, None);
        let (window_start, window_end) = wide_window();
        ingest_feed_body(
            pool,
            &feed,
            FetchedFeed {
                body: ics_with(events),
                etag: None,
                last_modified: None,
            },
            window_start,
            window_end,
            &MappingBudget::production(),
        )
        .await
        .expect("ingest");
    }

    /// Defekter Override NACH dem Master (Produktionsnaht). Ohne Fix ueberschreibt
    /// er den Master (`group.master = Some(event)`): `M` wird Einzeltermin, der
    /// Generation-Delete entfernt alle `M#...`-Zeilen -> der erste
    /// `uids_starting_with(.., "M#") == 3`-Assert bricht, ebenso
    /// `protected_uids.contains("M")`.
    #[test]
    fn d17_gap_broken_override_after_master_keeps_series_via_seam() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;

            ingest_events(&pool, &[SERIES_M, SINGLE_E]).await;
            let uids = feed_uids_of_feed_10(&pool).await;
            assert_eq!(uids_starting_with(&uids, "M#"), 3, "{uids:?}");

            ingest_events(&pool, &[SERIES_M, BROKEN_OVERRIDE_M, SINGLE_E]).await;
            let uids = feed_uids_of_feed_10(&pool).await;
            assert_eq!(
                uids_starting_with(&uids, "M#"),
                3,
                "Serien-Zeilen muessen trotz defektem Override ueberleben: {uids:?}"
            );
            assert!(
                !uids.iter().any(|u| u == "M"),
                "defekter Override darf nicht als Einzeltermin M gemappt werden: {uids:?}"
            );

            let mapped = map_events(&[SERIES_M, BROKEN_OVERRIDE_M, SINGLE_E]);
            assert!(
                mapped.protected_uids.contains(&"M".to_string()),
                "{:?}",
                mapped.protected_uids
            );
        });
    }

    /// Defekter Override VOR dem Master. Ohne Fix ueberschreibt der Master den
    /// Override (er landet nie in `group.overrides`) -> `protected_uids` bleibt
    /// leer und der `contains("M")`-Assert bricht.
    #[test]
    fn d17_gap_broken_override_before_master_protects_uid() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;

            map_and_persist(&pool, &[SERIES_M, SINGLE_E], "gen-1").await;
            let second =
                map_and_persist(&pool, &[BROKEN_OVERRIDE_M, SERIES_M, SINGLE_E], "gen-2").await;
            assert!(
                second.protected_uids.contains(&"M".to_string()),
                "{:?}",
                second.protected_uids
            );
            let uids = feed_uids_of_feed_10(&pool).await;
            assert_eq!(uids_starting_with(&uids, "M#"), 3, "{uids:?}");
            assert!(!uids.iter().any(|u| u == "M"), "{uids:?}");
        });
    }

    /// Zweites VEVENT mit gleicher UID und OHNE RECURRENCE-ID nach dem echten
    /// Master. Ohne Fix gewinnt das letzte (`group.master` ueberschrieben): M wird
    /// Einzeltermin, die `M#...`-Zeilen verschwinden -> `M#`-Zaehl-Assert bricht.
    /// Mit Fix gewinnt der erste Master, die UID ist geschuetzt.
    #[test]
    fn d17_gap_duplicate_master_keeps_first_and_protects_uid() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;
            let duplicate =
                "UID:M\nDTSTART:20270301T100000Z\nDTEND:20270301T110000Z\nSUMMARY:Doppelt M";

            ingest_events(&pool, &[SERIES_M, SINGLE_E]).await;
            ingest_events(&pool, &[SERIES_M, duplicate, SINGLE_E]).await;
            let uids = feed_uids_of_feed_10(&pool).await;
            assert_eq!(
                uids_starting_with(&uids, "M#"),
                3,
                "erster Master gewinnt, Serie bleibt: {uids:?}"
            );
            assert!(
                !uids.iter().any(|u| u == "M"),
                "Duplikat darf nicht als Einzeltermin gemappt werden: {uids:?}"
            );

            let mapped = map_events(&[SERIES_M, duplicate, SINGLE_E]);
            assert!(
                mapped.protected_uids.contains(&"M".to_string()),
                "{:?}",
                mapped.protected_uids
            );
        });
    }

    /// Regression-Guard: ein gueltiger Override (RECURRENCE-ID mit TZID) ersetzt
    /// weiterhin genau seine Instanz und schuetzt nichts. Bricht, falls die
    /// Praesenz-Gruppierung gueltige Overrides faelschlich aussortiert.
    #[test]
    fn d17_gap_valid_tzid_override_still_replaces_instance() {
        let series = "UID:M\nDTSTART;TZID=Europe/Berlin:20270111T100000\nDTEND;TZID=Europe/Berlin:20270111T110000\nRRULE:FREQ=WEEKLY;COUNT=3\nSUMMARY:Serie M";
        let over = "UID:M\nRECURRENCE-ID;TZID=Europe/Berlin:20270118T100000\nDTSTART;TZID=Europe/Berlin:20270119T100000\nDTEND;TZID=Europe/Berlin:20270119T110000\nSUMMARY:Override M";
        let mapped = map_events(&[series, over]);
        assert!(
            mapped.protected_uids.is_empty(),
            "{:?}",
            mapped.protected_uids
        );
        let starts: Vec<&str> = mapped
            .occurrences
            .iter()
            .filter(|o| o.feed_uid.starts_with("M#"))
            .map(|o| o.start_at.as_str())
            .collect();
        assert_eq!(starts.len(), 3, "{starts:?}");
        assert!(
            starts.contains(&"2027-01-19T10:00:00.000Z"),
            "verschobene Instanz fehlt: {starts:?}"
        );
        assert!(
            !starts.contains(&"2027-01-18T10:00:00.000Z"),
            "Original-Instanz muss verdraengt sein: {starts:?}"
        );
    }

    // -----------------------------------------------------------------------
    // 06-05 (SEC-03, D-08): FREQ=SECONDLY/MINUTELY wird vor jeder Expansion
    // abgelehnt. Startwerte bewusst nahe am Testfenster (2020-01-01), damit
    // auch ein roter Lauf (alte Expansion) nie haengt.
    // -----------------------------------------------------------------------

    /// Serie `sec` mit der gegebenen Frequenz plus ein normaler Einzeltermin E.
    fn sec_series(dtstart: &str, rrule: &str) -> String {
        format!("UID:sec\nDTSTART:{dtstart}\nRRULE:{rrule}\nSUMMARY:Takt-Serie")
    }

    /// D-07-Text exakt (echte Umlaute, U+2013, kein Schlusspunkt) -- bewusst als
    /// Literal und nicht ueber `skip_warning_unsupported`, sonst waere der
    /// Vergleich tautologisch.
    const SKIP_TEXT_TAKT: &str = "Serie 'Takt-Serie' übersprungen: Wiederholungsregel nicht unterstützt \u{2013} vorhandene Sperrtermine bleiben erhalten";

    fn assert_freq_rejected_via_mapping(dtstart: &str, rrule: &str) {
        let series = sec_series(dtstart, rrule);
        let calendar: icalendar::Calendar = ics_with(&[&series, SINGLE_E]).parse().unwrap();
        let (window_start, window_end) = wide_window();
        let (occurrences, warnings) =
            map_calendar_to_occurrences(&calendar, "Testmitglied", "all", window_start, window_end);
        assert!(
            !occurrences.iter().any(|o| o.feed_uid.starts_with("sec#")),
            "{rrule}: die Serie darf nicht expandiert werden: {} Treffer",
            occurrences
                .iter()
                .filter(|o| o.feed_uid.starts_with("sec#"))
                .count()
        );
        assert!(
            occurrences.iter().any(|o| o.feed_uid == "E"),
            "der Einzeltermin im selben Feed muss weiter importiert werden"
        );
        assert!(
            warnings.iter().any(|w| w == SKIP_TEXT_TAKT),
            "D-07-Text fehlt: {warnings:?}"
        );
    }

    #[test]
    fn rrule_budget_secondly_rejected_via_mapping() {
        // 2 Tage vor dem Fenster: ein roter Lauf braucht ~173k Iterationen (~0.6 s debug).
        assert_freq_rejected_via_mapping("20191230T000000Z", "FREQ=SECONDLY");
    }

    #[test]
    fn rrule_budget_minutely_rejected_via_mapping() {
        // 31 Tage vor dem Fenster: ~45k Iterationen.
        assert_freq_rejected_via_mapping("20191201T000000Z", "FREQ=MINUTELY");
    }

    #[test]
    fn rrule_budget_minutely_rejected_build() {
        use chrono::TimeZone;
        let dtstart = chrono_tz::Europe::Berlin
            .with_ymd_and_hms(2026, 6, 2, 18, 0, 0)
            .unwrap();
        for rule in [
            "FREQ=MINUTELY",
            "FREQ=SECONDLY;COUNT=5",
            "FREQ=MINUTELY;COUNT=3",
        ] {
            assert!(
                crate::recurrence::build_rruleset(dtstart, rule, &[], &[]).is_err(),
                "{rule} muss schon beim Bauen des Sets abgelehnt werden"
            );
        }
        // Gegenprobe: HOURLY bleibt erlaubt.
        assert!(crate::recurrence::build_rruleset(dtstart, "FREQ=HOURLY", &[], &[]).is_ok());
    }

    /// D-05 ueber die D-08-Ablehnung: eine zuvor importierte Serie `sec` bleibt
    /// stehen, wenn der Feed sie jetzt als SECONDLY liefert (E loest den
    /// Generation-Delete aus).
    #[test]
    fn rrule_budget_secondly_protects_existing_blockers() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;

            let good = sec_series("20270104T100000Z", "FREQ=DAILY;COUNT=5");
            map_and_persist(&pool, &[&good, SINGLE_E], "gen-1").await;
            let uids = feed_uids_of_feed_10(&pool).await;
            assert_eq!(uids_starting_with(&uids, "sec#"), 5, "{uids:?}");

            let bad = sec_series("20191230T000000Z", "FREQ=SECONDLY");
            let second = map_and_persist(&pool, &[&bad, SINGLE_E], "gen-2").await;
            assert_eq!(second.protected_uids, vec!["sec".to_string()]);
            let uids = feed_uids_of_feed_10(&pool).await;
            assert_eq!(
                uids_starting_with(&uids, "sec#"),
                5,
                "abgelehnte Serie darf ihre Blocker nicht verlieren: {uids:?}"
            );
            assert!(uids.iter().any(|u| u == "E"), "{uids:?}");
        });
    }

    // -----------------------------------------------------------------------
    // 06-05 (D-09/D-10): Budget pro Serie, injizierbar ueber `MappingBudget`.
    // -----------------------------------------------------------------------

    fn map_events_budgeted(events: &[&str], budget: &MappingBudget) -> MappedFeed {
        let calendar: icalendar::Calendar = ics_with(events).parse().unwrap();
        let (window_start, window_end) = wide_window();
        map_calendar_to_feed_budgeted(
            &calendar,
            "Testmitglied",
            "all",
            window_start,
            window_end,
            budget,
        )
    }

    fn small_budget(max_series_iterations: u32) -> MappingBudget {
        MappingBudget {
            max_series_iterations,
            series_time: std::time::Duration::from_secs(3600),
            ..MappingBudget::production()
        }
    }

    const SKIP_TEXT_BUDGET: &str = "Serie 'Takt-Serie' übersprungen: Berechnungslimit überschritten \u{2013} vorhandene Sperrtermine bleiben erhalten";
    const PARTIAL_TEXT_BUDGET: &str = "Serie 'Takt-Serie' nur teilweise importiert: Berechnungslimit erreicht \u{2013} vorhandene Sperrtermine bleiben erhalten";

    #[test]
    fn rrule_budget_mapping_skips_over_budget_series() {
        let series = sec_series("19700101T000000Z", "FREQ=HOURLY;BYMINUTE=0");
        let mapped = map_events_budgeted(&[&series, SINGLE_E], &small_budget(1000));
        assert!(
            !mapped
                .occurrences
                .iter()
                .any(|o| o.feed_uid.starts_with("sec#")),
            "uebersprungene Serie darf keine Termine liefern"
        );
        assert!(mapped.occurrences.iter().any(|o| o.feed_uid == "E"));
        assert!(
            mapped.warnings.iter().any(|w| w == SKIP_TEXT_BUDGET),
            "{:?}",
            mapped.warnings
        );
        assert_eq!(mapped.protected_uids, vec!["sec".to_string()]);
    }

    #[test]
    fn rrule_budget_mapping_partial_import() {
        let series = sec_series("20260101T000000Z", "FREQ=DAILY");
        let mapped = map_events_budgeted(&[&series], &small_budget(10));
        let n = mapped
            .occurrences
            .iter()
            .filter(|o| o.feed_uid.starts_with("sec#"))
            .count();
        assert!((1..=10).contains(&n), "{n} Termine");
        assert!(
            mapped.warnings.iter().any(|w| w == PARTIAL_TEXT_BUDGET),
            "{:?}",
            mapped.warnings
        );
        assert_eq!(mapped.protected_uids, vec!["sec".to_string()]);
    }

    // -----------------------------------------------------------------------
    // 06-06 (D-10): Feed-weites Budget -- Gesamtzahl der Okkurrenzen und eine
    // gemeinsame Feed-Frist. Kleine Werte werden ueber `MappingBudget`
    // injiziert; kein Test vergleicht eine gemessene Dauer.
    // -----------------------------------------------------------------------

    const FEED_LIMIT_TEXT: &str = "Feed-Limit erreicht: weitere Serien übersprungen \u{2013} vorhandene Sperrtermine bleiben erhalten";

    /// `n` verschiedene Tagesserien mit je COUNT=`count` (UID `s0`, `s1`, ...).
    fn many_daily_series(n: usize, count: usize) -> Vec<String> {
        (0..n)
            .map(|i| {
                format!(
                    "UID:s{i}\nDTSTART:20270104T100000Z\nRRULE:FREQ=DAILY;COUNT={count}\nSUMMARY:Serie {i}"
                )
            })
            .collect()
    }

    /// Ohne Feed-Cap lieferten 70 x 300 = 21_000 Okkurrenzen (keine Serie erreicht
    /// den 367er-Cap, also auch keine Cap-Warnung).
    #[test]
    fn feed_budget_aggregate_cap() {
        let events = many_daily_series(70, 300);
        let refs: Vec<&str> = events.iter().map(String::as_str).collect();
        let calendar: icalendar::Calendar = ics_with(&refs).parse().unwrap();
        let (window_start, window_end) = wide_window();
        let (occurrences, warnings) =
            map_calendar_to_occurrences(&calendar, "Testmitglied", "all", window_start, window_end);
        assert!(
            occurrences.len() <= 20_000,
            "Feed-Cap verletzt: {} Okkurrenzen",
            occurrences.len()
        );
        assert_eq!(
            warnings.iter().filter(|w| *w == FEED_LIMIT_TEXT).count(),
            1,
            "{warnings:?}"
        );
    }

    /// Zwei Wochenserien (je 5 Termine), Cap 5 -> genau die erste Serie, Flag
    /// gesetzt; Cap 3 -> die erste Serie wird mitten drin abgeschnitten.
    #[test]
    fn feed_budget_small_cap_sets_flag() {
        let a = "UID:wa\nDTSTART;VALUE=DATE:20270104\nRRULE:FREQ=WEEKLY;COUNT=5\nSUMMARY:Serie A";
        let b = "UID:wb\nDTSTART;VALUE=DATE:20270105\nRRULE:FREQ=WEEKLY;COUNT=5\nSUMMARY:Serie B";
        let cap5 = MappingBudget {
            max_feed_occurrences: 5,
            ..MappingBudget::production()
        };
        let mapped = map_events_budgeted(&[a, b], &cap5);
        assert_eq!(mapped.occurrences.len(), 5);
        assert!(mapped.feed_budget_hit);
        assert!(mapped.warnings.iter().any(|w| w == FEED_LIMIT_TEXT));

        let cap3 = MappingBudget {
            max_feed_occurrences: 3,
            ..MappingBudget::production()
        };
        let mapped = map_events_budgeted(&[a, b], &cap3);
        assert_eq!(mapped.occurrences.len(), 3);
        assert!(mapped.feed_budget_hit);

        // Gegenprobe: passt alles unter den Cap, bleibt das Flag aus.
        let mapped = map_events_budgeted(&[a, b], &MappingBudget::production());
        assert_eq!(mapped.occurrences.len(), 10);
        assert!(!mapped.feed_budget_hit);
        assert!(!mapped.warnings.iter().any(|w| w == FEED_LIMIT_TEXT));
    }

    /// Abgelaufene Feed-Frist (injiziert als `Duration::ZERO`, keine Zeitmessung):
    /// keine Serien-Instanz, Flag und Warnung gesetzt.
    #[test]
    fn feed_budget_expired_deadline() {
        let series = sec_series("20270104T100000Z", "FREQ=DAILY;COUNT=5");
        let expired = MappingBudget {
            feed_time: std::time::Duration::ZERO,
            ..MappingBudget::production()
        };
        let mapped = map_events_budgeted(&[&series, SINGLE_E], &expired);
        assert!(
            !mapped
                .occurrences
                .iter()
                .any(|o| o.feed_uid.starts_with("sec#")),
            "bei abgelaufener Feed-Frist darf keine Serien-Instanz entstehen"
        );
        assert!(mapped.feed_budget_hit);
        assert!(
            mapped.warnings.iter().any(|w| w == FEED_LIMIT_TEXT),
            "{:?}",
            mapped.warnings
        );
    }

    /// Persist-Seite: mit `skip_generation_delete` bleibt die aus dem Mapping
    /// ausgelassene UID Z stehen, die neuen Okkurrenzen werden trotzdem upserted.
    #[test]
    fn feed_budget_hit_skips_generation_delete() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;
            persist_feed_occurrences(&pool, 1, 10, &[occ_for("E"), occ_for("Z")], "gen-1")
                .await
                .expect("gen 1");

            let outcome = persist_feed_occurrences_guarded(
                &pool,
                1,
                10,
                &[occ_for("E"), occ_for("N")],
                "gen-2",
                &PersistGuards {
                    skip_generation_delete: true,
                    ..Default::default()
                },
            )
            .await
            .expect("gen 2");
            assert_eq!(outcome.upsert_count, 2);

            let uids = feed_uids_of_feed_10(&pool).await;
            assert_eq!(uids, vec!["E", "N", "Z"], "Z darf nicht geloescht werden");
        });
    }

    /// Naht durch die Produktions-Uebergabe: `ingest_feed_body` muss
    /// `MappedFeed.feed_budget_hit` als `skip_generation_delete` weiterreichen.
    /// Mit `false` dort laeuft der Generation-Delete (E stempelt die Generation)
    /// und Z verschwindet.
    #[test]
    fn feed_budget_ingest_seam_hit_keeps_vanished_blockers() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;
            let feed = feed_row_with(None, None);
            let (window_start, window_end) = wide_window();
            let single_z =
                "UID:Z\nDTSTART:20270302T100000Z\nDTEND:20270302T110000Z\nSUMMARY:Einzel Z";

            ingest_feed_body(
                &pool,
                &feed,
                FetchedFeed {
                    body: ics_with(&[SINGLE_E, single_z]),
                    etag: None,
                    last_modified: None,
                },
                window_start,
                window_end,
                &MappingBudget::production(),
            )
            .await
            .expect("ingest 1");
            let uids = feed_uids_of_feed_10(&pool).await;
            assert!(uids.iter().any(|u| u == "Z"), "{uids:?}");

            // Generation 2: E, dann eine Serie; Z fehlt im Feed. Cap 1 -> die Serie
            // wird ausgelassen, das Budget gilt als erschoepft.
            let tiny = MappingBudget {
                max_feed_occurrences: 1,
                ..MappingBudget::production()
            };
            let (_, warnings) = ingest_feed_body(
                &pool,
                &feed,
                FetchedFeed {
                    body: ics_with(&[SINGLE_E, &series_s("FREQ=WEEKLY;COUNT=5")]),
                    etag: None,
                    last_modified: None,
                },
                window_start,
                window_end,
                &tiny,
            )
            .await
            .expect("ingest 2");
            assert!(
                warnings.iter().any(|w| w == FEED_LIMIT_TEXT),
                "{warnings:?}"
            );
            let uids = feed_uids_of_feed_10(&pool).await;
            assert!(uids.iter().any(|u| u == "E"), "{uids:?}");
            assert!(
                uids.iter().any(|u| u == "Z"),
                "Z darf bei erschoepftem Feed-Budget nicht geloescht werden: {uids:?}"
            );
        });
    }

    // -----------------------------------------------------------------------
    // Nyquist-Luecken (Phase 6): Verdrahtung/Randfaelle, die bisher ungeprueft
    // waren. Jeder Test ist per Mutation auf der Produktion nachgewiesen.
    // -----------------------------------------------------------------------

    /// SEC-04/D-18 (Naht): ein Panic im Mapping MUSS in `ingest_feed_body` zum
    /// Feed-Fehler werden. Panic-Ausloeser ohne Produktionsaenderung: eine
    /// `feed_time`, die `Instant::now() + feed_time` ueberlaufen laesst. Bricht
    /// der Guard weg, propagiert das Panic und der Test schlaegt fehl.
    #[test]
    fn nyquist_sec04_ingest_feed_body_turns_mapping_panic_into_feed_error() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;
            persist_feed_occurrences(&pool, 1, 10, &[occ_for("E"), occ_for("Z")], "gen-1")
                .await
                .expect("seed");
            preset_empty_kept(&pool, 7).await;
            let (window_start, window_end) = wide_window();
            let poison = MappingBudget {
                feed_time: std::time::Duration::MAX,
                ..MappingBudget::production()
            };

            let result = ingest_feed_body(
                &pool,
                &feed_row_with(None, None),
                FetchedFeed {
                    body: ics_with(&[SINGLE_E]),
                    etag: None,
                    last_modified: None,
                },
                window_start,
                window_end,
                &poison,
            )
            .await;

            let err = result.expect_err("Mapping-Panic muss zu Err werden");
            assert!(err.starts_with("Interner Fehler"), "{err}");
            // Keine Zeile angefasst: Z bleibt, E nicht ersetzt, Hinweis unveraendert.
            assert_eq!(feed_uids_of_feed_10(&pool).await, vec!["E", "Z"]);
            let seen: Vec<String> =
                sqlx::query_scalar("SELECT last_seen_sync FROM blockers WHERE feed_id = 10")
                    .fetch_all(&pool)
                    .await
                    .expect("last_seen_sync");
            assert!(seen.iter().all(|s| s == "gen-1"), "{seen:?}");
            assert_eq!(empty_kept_of_feed_10(&pool).await, Some(7));
        });
    }

    /// AVL-04: Lookback einer TIMED-Serie (`SeriesSpan::Exact`). Woechentliche
    /// 3-Tage-Instanzen ab 01.01.2027 10:00; Fenster ab 10.01.2027: die Instanz
    /// vom 08.01. laeuft noch (Ende 11.01.) und zaehlt, die vom 01.01. nicht.
    fn nyquist_timed_series() -> &'static str {
        "UID:lb\nDTSTART;TZID=Europe/Berlin:20270101T100000\nDTEND;TZID=Europe/Berlin:20270104T100000\nRRULE:FREQ=WEEKLY;COUNT=4\nSUMMARY:Mehrtaegig"
    }

    #[test]
    fn nyquist_avl04_timed_series_lookback_includes_running_instance() {
        for mode in ["all", "all_day"] {
            let mapped = map_in(&[nyquist_timed_series()], mode, window_jan_2027());
            let starts: Vec<&str> = mapped
                .occurrences
                .iter()
                .map(|o| o.start_at.as_str())
                .collect();
            assert!(
                starts.contains(&"2027-01-08T10:00:00.000Z"),
                "{mode}: laufende Instanz fehlt: {:?}",
                brief(&mapped.occurrences)
            );
            assert!(
                !starts.contains(&"2027-01-01T10:00:00.000Z"),
                "{mode}: beendete Instanz darf nicht zaehlen: {starts:?}"
            );
            assert!(
                starts.contains(&"2027-01-15T10:00:00.000Z"),
                "{mode}: {starts:?}"
            );
        }
    }

    /// AVL-08: Upsert-only-Lauf (Feed-Budget) setzt `empty_kept_blockers` zurueck.
    #[test]
    fn nyquist_avl08_budget_early_return_resets_empty_kept_blockers() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;
            preset_empty_kept(&pool, 4).await;
            assert_eq!(empty_kept_of_feed_10(&pool).await, Some(4));

            persist_feed_occurrences_guarded(
                &pool,
                1,
                10,
                &[occ_for("E")],
                "gen-1",
                &PersistGuards {
                    skip_generation_delete: true,
                    ..Default::default()
                },
            )
            .await
            .expect("persist");
            assert_eq!(empty_kept_of_feed_10(&pool).await, None);
        });
    }

    /// AVL-08: mehr als MAX_PROTECTED_UIDS Schutz-UIDs -> gleicher Early-Return,
    /// Hinweis wird zurueckgesetzt.
    #[test]
    fn nyquist_avl08_over_limit_protected_uids_reset_empty_kept_blockers() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;
            preset_empty_kept(&pool, 4).await;
            let many: Vec<String> = (0..=MAX_PROTECTED_UIDS).map(|i| format!("p{i}")).collect();

            persist_feed_occurrences_guarded(
                &pool,
                1,
                10,
                &[occ_for("E")],
                "gen-1",
                &PersistGuards {
                    protected_uids: &many,
                    ..Default::default()
                },
            )
            .await
            .expect("persist");
            assert_eq!(empty_kept_of_feed_10(&pool).await, None);
        });
    }

    /// SEC-03: Feed-Cap in der Schleife ueber masterlose Overrides. Eine UID mit
    /// 4 Overrides ohne Master und Cap 2 -> 2 Okkurrenzen, Flag gesetzt.
    #[test]
    fn nyquist_sec03_masterless_overrides_respect_feed_cap() {
        let events: Vec<String> = (1..=4)
            .map(|d| {
                format!(
                    "UID:orph\nRECURRENCE-ID;TZID=Europe/Berlin:2027010{d}T100000\nDTSTART;TZID=Europe/Berlin:2027010{d}T100000\nDTEND;TZID=Europe/Berlin:2027010{d}T110000\nSUMMARY:Orphan {d}"
                )
            })
            .collect();
        let refs: Vec<&str> = events.iter().map(String::as_str).collect();
        let cap2 = MappingBudget {
            max_feed_occurrences: 2,
            ..MappingBudget::production()
        };
        let mapped = map_events_budgeted(&refs, &cap2);
        assert_eq!(
            mapped.occurrences.len(),
            2,
            "{:?}",
            brief(&mapped.occurrences)
        );
        assert!(mapped.feed_budget_hit);

        // Gegenprobe: ohne kleinen Cap kommen alle 4 und das Flag bleibt aus.
        let all = map_events_budgeted(&refs, &MappingBudget::production());
        assert_eq!(all.occurrences.len(), 4);
        assert!(!all.feed_budget_hit);
    }

    // -----------------------------------------------------------------------
    // 06-06 (D-10, Task 2): RDATE/EXDATE-Wertelimit.
    // -----------------------------------------------------------------------

    /// RDATE-only-Master (UID `R`) mit `n` stuendlichen UTC-RDATEs ab 05.01.2027.
    fn rdate_series(n: usize) -> String {
        let base = chrono::NaiveDate::from_ymd_opt(2027, 1, 5)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap();
        let values: Vec<String> = (0..n)
            .map(|i| {
                (base + chrono::TimeDelta::hours(i as i64))
                    .format("%Y%m%dT%H%M%SZ")
                    .to_string()
            })
            .collect();
        format!(
            "UID:R\nDTSTART:20270104T100000Z\nRDATE:{}\nSUMMARY:Rdate-Serie",
            values.join(",")
        )
    }

    /// Mehr als 10_000 RDATE-Werte -> Serie uebersprungen (Budget-Text), UID
    /// geschuetzt, vorhandene Zeilen bleiben ueber den Persist erhalten.
    #[test]
    fn rdate_exdate_value_limit_skips_series() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;

            // Generation 1: kleine RDATE-Serie (DTSTART + 3 RDATEs = 4 Zeilen).
            map_and_persist(&pool, &[&rdate_series(3), SINGLE_E], "gen-1").await;
            let uids = feed_uids_of_feed_10(&pool).await;
            assert_eq!(uids_starting_with(&uids, "R#"), 4, "{uids:?}");

            // Generation 2: dieselbe UID mit 10_001 Werten.
            let second = map_and_persist(&pool, &[&rdate_series(10_001), SINGLE_E], "gen-2").await;
            assert!(
                !second
                    .occurrences
                    .iter()
                    .any(|o| o.feed_uid.starts_with("R#")),
                "uebergrosse RDATE-Liste darf keine Termine liefern"
            );
            assert!(
                second.warnings.iter().any(|w| w
                    == "Serie 'Rdate-Serie' übersprungen: Berechnungslimit überschritten \u{2013} vorhandene Sperrtermine bleiben erhalten"),
                "{:?}",
                second.warnings
            );
            assert_eq!(second.protected_uids, vec!["R".to_string()]);
            let uids = feed_uids_of_feed_10(&pool).await;
            assert_eq!(
                uids_starting_with(&uids, "R#"),
                4,
                "die Zeilen der uebersprungenen Serie bleiben: {uids:?}"
            );
            assert!(uids.iter().any(|u| u == "E"), "{uids:?}");

            // Gegenprobe: genau 10_000 Werte sind erlaubt (-> Serie wird expandiert,
            // auf 367 Termine begrenzt).
            let at_limit =
                map_events_budgeted(&[&rdate_series(10_000)], &MappingBudget::production());
            assert!(
                at_limit
                    .occurrences
                    .iter()
                    .any(|o| o.feed_uid.starts_with("R#")),
                "10_000 Werte liegen noch im Limit"
            );
        });
    }

    // -----------------------------------------------------------------------
    // 06-06 (D-10, Task 3): Schutz-UIDs und Warnungen sind begrenzt.
    // -----------------------------------------------------------------------

    /// Mehr als 1_000 Schutz-UIDs -> der Persist verhaelt sich wie bei erschoepftem
    /// Feed-Budget: nur upserten, kein Generation-Delete (V bleibt).
    #[test]
    fn protected_uids_over_limit_skips_delete() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;
            persist_feed_occurrences(&pool, 1, 10, &[occ_for("E"), occ_for("V")], "gen-1")
                .await
                .expect("gen 1");

            let protected: Vec<String> = (0..1_001).map(|i| format!("p{i}")).collect();
            persist_feed_occurrences_guarded(
                &pool,
                1,
                10,
                &[occ_for("E"), occ_for("N")],
                "gen-2",
                &PersistGuards {
                    protected_uids: &protected,
                    ..Default::default()
                },
            )
            .await
            .expect("gen 2");
            let uids = feed_uids_of_feed_10(&pool).await;
            assert_eq!(uids, vec!["E", "N", "V"], "V darf nicht geloescht werden");

            // Gegenprobe: genau 1_000 Schutz-UIDs loesen den normalen Delete aus.
            let at_limit: Vec<String> = (0..1_000).map(|i| format!("p{i}")).collect();
            persist_feed_occurrences_guarded(
                &pool,
                1,
                10,
                &[occ_for("E")],
                "gen-3",
                &PersistGuards {
                    protected_uids: &at_limit,
                    ..Default::default()
                },
            )
            .await
            .expect("gen 3");
            let uids = feed_uids_of_feed_10(&pool).await;
            assert_eq!(uids, vec!["E"], "bis 1_000 UIDs laeuft der Delete normal");
        });
    }

    /// 60 Serien mit unbekannter Frequenz -> 50 Einzelwarnungen plus eine
    /// Sammelzeile; feed-weite Zeilen (D-04) bleiben ungekuerzt.
    #[test]
    fn warnings_capped_per_feed() {
        let mut events: Vec<String> = (0..60)
            .map(|i| {
                format!("UID:bad{i}\nDTSTART:20270104T100000Z\nRRULE:FREQ=FOO\nSUMMARY:Serie {i}")
            })
            .collect();
        // D-04: Einzeltermin mit Ende vor dem Start -> "1 Termin ... korrigiert".
        events.push(
            "UID:fix\nDTSTART:20270301T100000Z\nDTEND:20270301T090000Z\nSUMMARY:Kaputt".to_string(),
        );
        let refs: Vec<&str> = events.iter().map(String::as_str).collect();

        let mapped = map_events_budgeted(&refs, &MappingBudget::production());

        let per_series = mapped
            .warnings
            .iter()
            .filter(|w| w.starts_with("Serie '"))
            .count();
        assert_eq!(per_series, 50, "{:?}", mapped.warnings);
        let summary_lines: Vec<&String> = mapped
            .warnings
            .iter()
            .filter(|w| w.contains("weitere Hinweise"))
            .collect();
        assert_eq!(
            summary_lines,
            vec!["\u{2026} und 10 weitere Hinweise zu diesem Feed (Details im Protokoll)"],
            "{:?}",
            mapped.warnings
        );
        assert!(
            mapped
                .warnings
                .iter()
                .any(|w| w == "1 Termin mit ungültiger Endzeit korrigiert"),
            "D-04-Zeile darf nie gekuerzt werden: {:?}",
            mapped.warnings
        );
        assert_eq!(mapped.warnings.len(), 52, "{:?}", mapped.warnings);
        assert_eq!(mapped.protected_uids.len(), 60);
    }

    // -----------------------------------------------------------------------
    // 06-09 (AVL-08, D-11/D-16): member_feeds.empty_kept_blockers.
    // -----------------------------------------------------------------------

    const EMPTY_ICS: &str = "BEGIN:VCALENDAR
VERSION:2.0
END:VCALENDAR
";

    /// Feed-Blocker mit frei waehlbarem Ende (Pseudo-UTC-Format wie in der DB).
    fn occ_ending(uid: &str, end_at: &str) -> FeedOccurrence {
        FeedOccurrence {
            feed_uid: uid.to_string(),
            title: "T".to_string(),
            start_at: "1999-01-01T10:00:00.000Z".to_string(),
            end_at: end_at.to_string(),
            all_day: false,
        }
    }

    /// Leerer Feed (null VEVENT-Komponenten) -> bewachter Persist, genau wie
    /// `ingest_feed_body` ihn aufruft (ohne member_feeds-UPDATE).
    async fn persist_raw_empty(pool: &sqlx::SqlitePool, generation: &str) -> PersistOutcome {
        let calendar: icalendar::Calendar = EMPTY_ICS.parse().unwrap();
        let (window_start, window_end) = wide_window();
        let mapped =
            map_calendar_to_feed(&calendar, "Testmitglied", "all", window_start, window_end);
        assert_eq!(mapped.raw_event_count, 0);
        persist_feed_occurrences_guarded(
            pool,
            1,
            10,
            &mapped.occurrences,
            generation,
            &PersistGuards {
                protected_uids: &mapped.protected_uids,
                skip_generation_delete: mapped.feed_budget_hit,
                raw_empty: mapped.raw_event_count == 0,
            },
        )
        .await
        .expect("persist raw empty")
    }

    /// D-11: leerer Feed + 3 noch wirksame Blocker (Ende 2099) + 1 vergangener
    /// (Ende 2000) -> n = 3 in der Spalte, alle 4 Blocker bleiben, die Liste
    /// liefert den Wert ans Frontend.
    #[test]
    fn empty_kept_blockers_set_on_raw_empty_feed() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;
            let seed = [
                occ_ending("a", "2099-01-01T10:00:00.000Z"),
                occ_ending("b", "2099-02-01T10:00:00.000Z"),
                occ_ending("c", "2099-03-01T10:00:00.000Z"),
                occ_ending("old", "2000-01-01T10:00:00.000Z"),
            ];
            persist_feed_occurrences(&pool, 1, 10, &seed, "gen-1")
                .await
                .expect("seed");

            let outcome = persist_raw_empty(&pool, "gen-2").await;
            assert_eq!(outcome.kept_empty, Some(3));
            assert_eq!(feed_uids_of_feed_10(&pool).await.len(), 4);

            let feeds = crate::commands::feeds::list_member_feeds_inner(&pool, 1)
                .await
                .expect("list");
            let feed = feeds.iter().find(|f| f.id == 10).expect("feed 10");
            assert_eq!(feed.empty_kept_blockers, Some(3));
        });
    }

    async fn empty_kept_of_feed_10(pool: &sqlx::SqlitePool) -> Option<i64> {
        sqlx::query_scalar::<_, Option<i64>>(
            "SELECT empty_kept_blockers FROM member_feeds WHERE id = 10",
        )
        .fetch_one(pool)
        .await
        .expect("empty_kept_blockers")
    }

    async fn preset_empty_kept(pool: &sqlx::SqlitePool, n: i64) {
        sqlx::query("UPDATE member_feeds SET empty_kept_blockers = ? WHERE id = 10")
            .bind(n)
            .execute(pool)
            .await
            .expect("preset");
    }

    /// Festes Zukunftsfenster 2098-01-01 .. 2099-01-01 (Berlin), Literale, damit
    /// `end_at >= jetzt` fuer Jahrzehnte wahr bleibt.
    fn far_future_window() -> (
        chrono::DateTime<chrono_tz::Tz>,
        chrono::DateTime<chrono_tz::Tz>,
    ) {
        use chrono::TimeZone;
        (
            chrono_tz::Europe::Berlin
                .with_ymd_and_hms(2098, 1, 1, 0, 0, 0)
                .unwrap(),
            chrono_tz::Europe::Berlin
                .with_ymd_and_hms(2099, 1, 1, 0, 0, 0)
                .unwrap(),
        )
    }

    /// Zeittermin 2098-06-01 19:00-21:00 Berlin (kuerzer als 24 h, damit der
    /// all_day-Filter ihn ausschliesst, siehe D-15).
    const FUTURE_EVENING: &str = "UID:F\nDTSTART;TZID=Europe/Berlin:20980601T190000\nDTEND;TZID=Europe/Berlin:20980601T210000\nSUMMARY:Zukunft";

    /// D-16: der naechste Sync, der etwas abbildet, setzt den Hinweis zurueck.
    #[test]
    fn empty_kept_blockers_reset_by_non_empty_sync() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;
            persist_feed_occurrences(
                &pool,
                1,
                10,
                &[occ_ending("a", "2099-01-01T10:00:00.000Z")],
                "gen-1",
            )
            .await
            .expect("seed");
            persist_raw_empty(&pool, "gen-2").await;
            assert_eq!(empty_kept_of_feed_10(&pool).await, Some(1));

            map_and_persist(&pool, &[SINGLE_E], "gen-3").await;
            assert_eq!(empty_kept_of_feed_10(&pool).await, None);
        });
    }

    /// D-16: nur vergangene Blocker -> NULL (nicht 0), Blocker bleiben.
    #[test]
    fn empty_kept_blockers_null_when_only_past_blockers() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;
            persist_feed_occurrences(
                &pool,
                1,
                10,
                &[
                    occ_ending("p1", "2000-01-01T10:00:00.000Z"),
                    occ_ending("p2", "2000-02-01T10:00:00.000Z"),
                ],
                "gen-1",
            )
            .await
            .expect("seed");
            preset_empty_kept(&pool, 7).await;

            let outcome = persist_raw_empty(&pool, "gen-2").await;
            assert_eq!(outcome.kept_empty, None);
            assert_eq!(empty_kept_of_feed_10(&pool).await, None);
            assert_eq!(feed_uids_of_feed_10(&pool).await.len(), 2);
        });
    }

    /// D-16: VEVENTs vorhanden, aber alle vor dem Fenster -> kein Hinweis,
    /// nichts geloescht (Zero-Events-Guard unveraendert).
    #[test]
    fn empty_kept_blockers_null_when_filtered_empty() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;
            persist_feed_occurrences(
                &pool,
                1,
                10,
                &[occ_ending("a", "2099-01-01T10:00:00.000Z")],
                "gen-1",
            )
            .await
            .expect("seed");
            preset_empty_kept(&pool, 7).await;

            let mapped = map_in(&[SINGLE_E], "all", far_future_window());
            assert_eq!(mapped.raw_event_count, 1);
            assert!(mapped.occurrences.is_empty());
            let outcome = persist_feed_occurrences_guarded(
                &pool,
                1,
                10,
                &mapped.occurrences,
                "gen-2",
                &PersistGuards {
                    protected_uids: &mapped.protected_uids,
                    skip_generation_delete: mapped.feed_budget_hit,
                    raw_empty: mapped.raw_event_count == 0,
                },
            )
            .await
            .expect("persist");
            assert_eq!(outcome.kept_empty, None);
            assert_eq!(empty_kept_of_feed_10(&pool).await, None);
            assert_eq!(feed_uids_of_feed_10(&pool).await, vec!["a"]);
        });
    }

    /// Der 304-Pfad fasst die Spalte nie an.
    #[test]
    fn empty_kept_blockers_untouched_by_304() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;
            preset_empty_kept(&pool, 5).await;

            handle_not_modified(&pool, 10).await.expect("304");
            assert_eq!(empty_kept_of_feed_10(&pool).await, Some(5));
        });
    }

    #[test]
    fn empty_kept_blockers_warning_text() {
        assert_eq!(
            empty_feed_warning(12),
            "Feed lieferte keine Termine – 12 ältere Sperrtermine bleiben vorerst bestehen"
        );
        assert_eq!(
            empty_feed_warning(1),
            "Feed lieferte keine Termine – 1 älterer Sperrtermin bleibt vorerst bestehen"
        );
    }

    /// Naht durch die Produktions-Uebergabe: `ingest_feed_body` muss
    /// `raw_event_count == 0` als `raw_empty` weiterreichen und die D-11-Zeile
    /// pushen.
    #[test]
    fn empty_kept_blockers_ingest_seam_raw_empty() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;
            let feed = feed_row_with(None, None);
            let (window_start, window_end) = far_future_window();

            ingest_feed_body(
                &pool,
                &feed,
                FetchedFeed {
                    body: ics_with(&[FUTURE_EVENING]),
                    etag: None,
                    last_modified: None,
                },
                window_start,
                window_end,
                &MappingBudget::production(),
            )
            .await
            .expect("ingest 1");
            assert_eq!(feed_uids_of_feed_10(&pool).await.len(), 1);
            assert_eq!(empty_kept_of_feed_10(&pool).await, None);

            let (_, warnings) = ingest_feed_body(
                &pool,
                &feed,
                FetchedFeed {
                    body: EMPTY_ICS.to_string(),
                    etag: None,
                    last_modified: None,
                },
                window_start,
                window_end,
                &MappingBudget::production(),
            )
            .await
            .expect("ingest 2");

            assert_eq!(feed_uids_of_feed_10(&pool).await.len(), 1, "Blocker bleibt");
            let feeds = crate::commands::feeds::list_member_feeds_inner(&pool, 1)
                .await
                .expect("list");
            let listed = feeds.iter().find(|f| f.id == 10).expect("feed 10");
            assert_eq!(listed.empty_kept_blockers, Some(1));
            assert_eq!(warnings, vec![empty_feed_warning(1)]);
        });
    }

    /// Naht D-16 (roh vs. gefiltert): ein Feed, dessen einziger Termin vom
    /// all_day-Filter entfernt wird, hat `raw_event_count` 1 -> kein Hinweis.
    #[test]
    fn empty_kept_blockers_ingest_seam_filtered_no_hint() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;
            let mut feed = feed_row_with(None, None);
            let (window_start, window_end) = far_future_window();

            ingest_feed_body(
                &pool,
                &feed,
                FetchedFeed {
                    body: ics_with(&[FUTURE_EVENING]),
                    etag: None,
                    last_modified: None,
                },
                window_start,
                window_end,
                &MappingBudget::production(),
            )
            .await
            .expect("ingest 1");
            assert_eq!(feed_uids_of_feed_10(&pool).await.len(), 1);

            feed.filter_mode = "all_day".to_string();
            let (_, warnings) = ingest_feed_body(
                &pool,
                &feed,
                FetchedFeed {
                    body: ics_with(&[FUTURE_EVENING]),
                    etag: None,
                    last_modified: None,
                },
                window_start,
                window_end,
                &MappingBudget::production(),
            )
            .await
            .expect("ingest 2");

            assert_eq!(feed_uids_of_feed_10(&pool).await.len(), 1, "Blocker bleibt");
            assert_eq!(empty_kept_of_feed_10(&pool).await, None);
            assert!(
                !warnings
                    .iter()
                    .any(|w| w.starts_with("Feed lieferte keine Termine")),
                "{warnings:?}"
            );
        });
    }

    // -----------------------------------------------------------------------
    // 06-09 Task 3: Feed-Label im Warnungs-Praefix.
    // -----------------------------------------------------------------------

    #[test]
    fn feed_warning_prefix_with_label() {
        assert_eq!(
            feed_warning_prefix("Max", "Google privat"),
            "Max ('Google privat')"
        );
    }

    #[test]
    fn feed_warning_prefix_without_label() {
        assert_eq!(feed_warning_prefix("Max", ""), "Max");
        assert_eq!(feed_warning_prefix("Max", "   "), "Max");
    }

    /// T-06-21: die Feed-URL (kann Zugriffstoken tragen) darf nie in eine
    /// Warnzeile gelangen -- weder mit noch ohne Label.
    #[test]
    fn feed_warning_prefix_never_contains_url() {
        let mut feed = feed_row_with(None, None);
        feed.url = "https://x.example/feed.ics?token=abc".to_string();
        for label in ["", "Google privat"] {
            feed.label = label.to_string();
            let line = format!(
                "{}: {}",
                feed_warning_prefix(feed.member_name.as_str(), feed.label.as_str()),
                empty_feed_warning(2)
            );
            assert!(!line.contains("https://"), "{line}");
            assert!(!line.contains("token"), "{line}");
        }
    }

    // -----------------------------------------------------------------------
    // 06-Review: A-WR-01 (abgesagter Override), A-WR-02 (all_day des Overrides),
    // B-WR-01 (kein Conditional-GET-Zustand nach Wallclock-Abbruch), B-WR-02
    // (304 leert last_error).
    // -----------------------------------------------------------------------

    fn map_events_mode(events: &[&str], filter_mode: &str) -> MappedFeed {
        let calendar: icalendar::Calendar = ics_with(events).parse().unwrap();
        let (window_start, window_end) = wide_window();
        map_calendar_to_feed(
            &calendar,
            "Testmitglied",
            filter_mode,
            window_start,
            window_end,
        )
    }

    /// Woechentliche Berliner Serie `M` (11./18./25.01. und 01.02.2027, 10 Uhr).
    const WEEKLY_M: &str = "UID:M\nDTSTART;TZID=Europe/Berlin:20270111T100000\nDTEND;TZID=Europe/Berlin:20270111T110000\nRRULE:FREQ=WEEKLY;COUNT=4\nSUMMARY:Probe";
    /// Abgesagte Einzelinstanz der Serie `M` vom 18.01.2027 (STATUS:CANCELLED +
    /// RECURRENCE-ID, wie Exchange/Outlook sie ohne EXDATE senden).
    const CANCELLED_OVERRIDE_M: &str = "UID:M\nRECURRENCE-ID;TZID=Europe/Berlin:20270118T100000\nSTATUS:CANCELLED\nDTSTART;TZID=Europe/Berlin:20270118T100000\nDTEND;TZID=Europe/Berlin:20270118T110000\nSUMMARY:Probe abgesagt";

    fn series_starts(mapped: &MappedFeed, prefix: &str) -> Vec<String> {
        let mut starts: Vec<String> = mapped
            .occurrences
            .iter()
            .filter(|o| o.feed_uid.starts_with(prefix))
            .map(|o| o.start_at.clone())
            .collect();
        starts.sort();
        starts
    }

    /// A-WR-01: ein Override mit STATUS:CANCELLED entfernt genau seine Instanz
    /// aus der RRULE-Expansion des Masters (sonst Geister-Blocker).
    #[test]
    fn review_a_wr01_cancelled_override_removes_rrule_instance() {
        let mapped = map_events(&[WEEKLY_M, CANCELLED_OVERRIDE_M]);
        let starts = series_starts(&mapped, "M#");
        assert_eq!(
            starts,
            vec![
                "2027-01-11T10:00:00.000Z".to_string(),
                "2027-01-25T10:00:00.000Z".to_string(),
                "2027-02-01T10:00:00.000Z".to_string(),
            ],
            "abgesagte Instanz vom 18.01. darf nicht erscheinen"
        );
        assert!(mapped.protected_uids.is_empty());
    }

    /// A-WR-01, RDATE-only-Pfad: dieselbe Absage greift auch ohne RRULE.
    #[test]
    fn review_a_wr01_cancelled_override_removes_rdate_instance() {
        let master = "UID:M\nDTSTART;TZID=Europe/Berlin:20270111T100000\nDTEND;TZID=Europe/Berlin:20270111T110000\nRDATE;TZID=Europe/Berlin:20270118T100000,20270125T100000\nSUMMARY:Probe";
        let mapped = map_events(&[master, CANCELLED_OVERRIDE_M]);
        let starts = series_starts(&mapped, "M#");
        assert!(
            !starts.iter().any(|s| s.starts_with("2027-01-18")),
            "abgesagte RDATE-Instanz darf nicht erscheinen: {starts:?}"
        );
        assert_eq!(starts.len(), 2, "{starts:?}");
    }

    /// A-WR-01: abgesagter Master (ohne RECURRENCE-ID) bleibt unveraendert
    /// verworfen -- nichts wird importiert.
    #[test]
    fn review_a_wr01_cancelled_master_stays_dropped() {
        let cancelled_master = "UID:M\nSTATUS:CANCELLED\nDTSTART;TZID=Europe/Berlin:20270111T100000\nDTEND;TZID=Europe/Berlin:20270111T110000\nRRULE:FREQ=WEEKLY;COUNT=4\nSUMMARY:Probe";
        let mapped = map_events(&[cancelled_master, SINGLE_E]);
        assert!(series_starts(&mapped, "M").is_empty());
        assert!(mapped.occurrences.iter().any(|o| o.feed_uid == "E"));
    }

    /// A-WR-01, sichere Richtung: ist die RECURRENCE-ID des abgesagten Overrides
    /// nicht lesbar, bleibt die Serie unveraendert (belegt statt frei).
    #[test]
    fn review_a_wr01_cancelled_override_with_garbage_rid_leaves_series() {
        let garbage = "UID:M\nRECURRENCE-ID:garbage\nSTATUS:CANCELLED\nDTSTART;TZID=Europe/Berlin:20270118T100000\nDTEND;TZID=Europe/Berlin:20270118T110000\nSUMMARY:kaputt";
        let mapped = map_events(&[WEEKLY_M, garbage]);
        assert_eq!(series_starts(&mapped, "M#").len(), 4);
    }

    /// A-WR-01 ueber die Produktions-Naht: der vorher importierte `M#...`-Satz
    /// des 18.01. wird im zweiten Sync (Absage) durch das Generation-Delete
    /// entfernt.
    #[test]
    fn review_a_wr01_ingest_seam_deletes_cancelled_instance_row() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;
            let feed = feed_row_with(None, None);
            let (window_start, window_end) = wide_window();
            for (events, expected) in [
                (vec![WEEKLY_M, SINGLE_E], 4usize),
                (vec![WEEKLY_M, CANCELLED_OVERRIDE_M, SINGLE_E], 3usize),
            ] {
                ingest_feed_body(
                    &pool,
                    &feed,
                    FetchedFeed {
                        body: ics_with(&events),
                        etag: None,
                        last_modified: None,
                    },
                    window_start,
                    window_end,
                    &MappingBudget::production(),
                )
                .await
                .expect("ingest");
                let uids = feed_uids_of_feed_10(&pool).await;
                assert_eq!(uids_starting_with(&uids, "M#"), expected, "{uids:?}");
            }
            let uids = feed_uids_of_feed_10(&pool).await;
            assert!(
                !uids.iter().any(|u| u.contains("2027-01-18")),
                "Zeile der abgesagten Instanz muss geloescht sein: {uids:?}"
            );
        });
    }

    /// A-WR-02 (a): ganztaegiger Override in einer Zeit-Serie behaelt sein
    /// eigenes all_day und passiert deshalb den all_day-Feed-Filter.
    #[test]
    fn review_a_wr02_all_day_override_in_timed_series_survives_all_day_filter() {
        let over = "UID:M\nRECURRENCE-ID;TZID=Europe/Berlin:20270118T100000\nDTSTART;VALUE=DATE:20270118\nSUMMARY:Ganztag";
        let mapped = map_events_mode(&[WEEKLY_M, over], "all_day");
        let kept: Vec<&FeedOccurrence> = mapped
            .occurrences
            .iter()
            .filter(|o| o.feed_uid.starts_with("M#"))
            .collect();
        assert_eq!(kept.len(), 1, "nur der Ganztags-Override erwartet");
        assert!(
            kept[0].all_day,
            "all_day des Overrides: {}",
            kept[0].start_at
        );
        assert!(
            kept[0].start_at.starts_with("2027-01-18"),
            "{}",
            kept[0].start_at
        );
    }

    /// A-WR-02 (b): Zeit-Override (14-15 Uhr) in einer ganztaegigen Serie wird
    /// mit all_day=false und seinen eigenen Zeiten gespeichert.
    #[test]
    fn review_a_wr02_timed_override_in_all_day_series_is_not_all_day() {
        let master =
            "UID:M\nDTSTART;VALUE=DATE:20270111\nRRULE:FREQ=WEEKLY;COUNT=3\nSUMMARY:Ganztags-Serie";
        let over = "UID:M\nRECURRENCE-ID;VALUE=DATE:20270118\nDTSTART;TZID=Europe/Berlin:20270118T140000\nDTEND;TZID=Europe/Berlin:20270118T150000\nSUMMARY:Zeit-Termin";
        let mapped = map_events_mode(&[master, over], "all");
        let moved: Vec<&FeedOccurrence> = mapped
            .occurrences
            .iter()
            .filter(|o| o.start_at.starts_with("2027-01-18"))
            .collect();
        assert_eq!(moved.len(), 1, "genau eine Instanz am 18.01.");
        assert!(
            !moved[0].all_day,
            "all_day des Zeit-Overrides: {}",
            moved[0].start_at
        );
        assert_eq!(moved[0].start_at, "2027-01-18T14:00:00.000Z");
        assert_eq!(moved[0].end_at, "2027-01-18T15:00:00.000Z");
        // Die uebrigen Instanzen bleiben ganztaegig.
        let others = mapped
            .occurrences
            .iter()
            .filter(|o| o.feed_uid.starts_with("M#") && !o.start_at.starts_with("2027-01-18"));
        assert_eq!(others.clone().count(), 2);
        assert!(others.into_iter().all(|o| o.all_day));
    }

    async fn feed_10_conditional_state(
        pool: &sqlx::SqlitePool,
    ) -> (Option<String>, Option<String>) {
        sqlx::query_as::<_, (Option<String>, Option<String>)>(
            "SELECT etag, last_modified FROM member_feeds WHERE id = 10",
        )
        .fetch_one(pool)
        .await
        .expect("etag/last_modified")
    }

    async fn ingest_with_validators(
        pool: &sqlx::SqlitePool,
        events: &[&str],
        budget: &MappingBudget,
    ) {
        let feed = feed_row_with(None, None);
        // D-19: Validatoren werden nur gespeichert, wenn Filter und Name der
        // FeedRow noch zur DB passen. Ohne diese Angleichung waeren auch die
        // beiden B-WR-01-Negativfaelle immer (None, None) und damit wirkungslos.
        sqlx::query("UPDATE members SET name = ? WHERE id = 1")
            .bind(&feed.member_name)
            .execute(pool)
            .await
            .expect("name angleichen");
        sqlx::query("UPDATE member_feeds SET filter_mode = ? WHERE id = 10")
            .bind(&feed.filter_mode)
            .execute(pool)
            .await
            .expect("filter angleichen");
        let (window_start, window_end) = wide_window();
        ingest_feed_body(
            pool,
            &feed,
            FetchedFeed {
                body: ics_with(events),
                etag: Some("\"v1\"".to_string()),
                last_modified: Some("Mon, 01 Jan 2027 00:00:00 GMT".to_string()),
            },
            window_start,
            window_end,
            budget,
        )
        .await
        .expect("ingest");
    }

    /// B-WR-01: nach einem Wallclock-Abbruch (Feed-Frist) duerfen ETag und
    /// Last-Modified NICHT gespeichert werden, sonst friert ein 304 den
    /// Teilimport ein.
    #[test]
    fn review_b_wr01_expired_feed_budget_stores_no_validators() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;
            let expired = MappingBudget {
                feed_time: std::time::Duration::ZERO,
                ..MappingBudget::production()
            };
            ingest_with_validators(&pool, &[SINGLE_E], &expired).await;
            assert_eq!(feed_10_conditional_state(&pool).await, (None, None));
        });
    }

    /// B-WR-01: dasselbe, wenn nur eine einzelne Serie ihr Budget ueberschreitet.
    #[test]
    fn review_b_wr01_series_budget_exceeded_stores_no_validators() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;
            let series = sec_series("20260101T000000Z", "FREQ=DAILY");
            ingest_with_validators(&pool, &[&series, SINGLE_E], &small_budget(10)).await;
            assert_eq!(feed_10_conditional_state(&pool).await, (None, None));
        });
    }

    /// B-WR-01, Gegenprobe: ein normaler Ingest -- auch mit deterministisch
    /// uebersprungener Serie (unsupported RRULE) -- speichert die Validatoren.
    #[test]
    fn review_b_wr01_normal_and_deterministic_skip_store_validators() {
        block_on(async {
            let expected = (
                Some("\"v1\"".to_string()),
                Some("Mon, 01 Jan 2027 00:00:00 GMT".to_string()),
            );
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;
            ingest_with_validators(&pool, &[SINGLE_E], &MappingBudget::production()).await;
            assert_eq!(feed_10_conditional_state(&pool).await, expected);

            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;
            let unsupported = series_s("FREQ=FOO");
            ingest_with_validators(
                &pool,
                &[&unsupported, SINGLE_E],
                &MappingBudget::production(),
            )
            .await;
            assert_eq!(feed_10_conditional_state(&pool).await, expected);
        });
    }

    /// Feed 10 so laden, wie es beide Sync-Einstiege tun (JOIN auf `members`).
    async fn load_feed_10(pool: &sqlx::SqlitePool) -> FeedRow {
        let r = sqlx::query(
            "SELECT mf.id, mf.member_id, mf.url, mf.filter_mode, mf.etag, mf.last_modified, \
             mf.last_full_fetch_at, mf.label, m.name as member_name \
             FROM member_feeds mf JOIN members m ON m.id = mf.member_id WHERE mf.id = 10",
        )
        .fetch_one(pool)
        .await
        .expect("load feed 10");
        FeedRow {
            id: r.get("id"),
            member_id: r.get("member_id"),
            url: r.get("url"),
            filter_mode: r.get("filter_mode"),
            member_name: r.get("member_name"),
            etag: r.get("etag"),
            last_modified: r.get("last_modified"),
            last_full_fetch_at: r.get("last_full_fetch_at"),
            label: r.get("label"),
        }
    }

    /// Zweite Haelfte eines Feed-Syncs mit frischen Validatoren vom Server.
    async fn ingest_fetched_v1(
        pool: &sqlx::SqlitePool,
        feed: &FeedRow,
        events: &[&str],
    ) -> std::result::Result<(usize, Vec<String>), String> {
        let (window_start, window_end) = far_future_window();
        ingest_feed_body(
            pool,
            feed,
            FetchedFeed {
                body: ics_with(events),
                etag: Some("\"v1\"".to_string()),
                last_modified: Some("Mon, 01 Jan 2027 00:00:00 GMT".to_string()),
            },
            window_start,
            window_end,
            &MappingBudget::production(),
        )
        .await
    }

    /// D-19: aendern sich Filter oder Mitgliedsname, waehrend der Sync laeuft,
    /// darf er die Validatoren des alten Zustands nicht speichern.
    #[test]
    fn int10_stale_feed_row_does_not_store_validators() {
        block_on(async {
            let mut states = Vec::new();
            for case in ["filter", "name", "unveraendert"] {
                let pool = setup_pool().await;
                seed_member_and_feed(&pool).await;
                let feed = load_feed_10(&pool).await;
                assert_eq!(feed.filter_mode, "all_day", "Ausgangszustand");

                // Aenderung zwischen Laden und Schreiben, je Fall genau eine.
                match case {
                    "filter" => crate::commands::feeds::update_member_feed_filter_inner(
                        &pool,
                        10,
                        "all".to_string(),
                    )
                    .await
                    .expect("filterwechsel"),
                    "name" => {
                        sqlx::query("UPDATE members SET name = 'Neuer Name' WHERE id = 1")
                            .execute(&pool)
                            .await
                            .expect("umbenennung");
                    }
                    _ => {}
                }

                ingest_fetched_v1(&pool, &feed, &[FUTURE_EVENING])
                    .await
                    .expect("ingest");

                let synced: Option<String> =
                    sqlx::query_scalar("SELECT last_synced_at FROM member_feeds WHERE id = 10")
                        .fetch_one(&pool)
                        .await
                        .expect("last_synced_at");
                assert!(synced.is_some(), "{case}: last_synced_at gesetzt");
                states.push((case, feed_10_conditional_state(&pool).await));
            }

            let stored = (
                Some("\"v1\"".to_string()),
                Some("Mon, 01 Jan 2027 00:00:00 GMT".to_string()),
            );
            assert_eq!(
                states,
                vec![
                    ("filter", (None, None)),
                    ("name", (None, None)),
                    ("unveraendert", stored),
                ]
            );
        });
    }

    /// D-21: Feed loeschen, waehrend sein Sync laeuft. Der Fremdschluessel
    /// bricht den Lauf beim ersten INSERT ab, es bleibt kein Blocker zurueck.
    #[test]
    fn d21_feed_deleted_during_sync_leaves_no_blockers() {
        const SECOND: &str = "UID:G\nDTSTART;TZID=Europe/Berlin:20980602T190000\nDTEND;TZID=Europe/Berlin:20980602T210000\nSUMMARY:Zukunft 2";
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;
            // 'all': mit dem Default 'all_day' fielen beide Termine weg, der
            // INSERT und damit der Fremdschluessel wuerden nie erreicht.
            crate::commands::feeds::update_member_feed_filter_inner(&pool, 10, "all".to_string())
                .await
                .expect("filter");
            let feed = load_feed_10(&pool).await;

            crate::commands::feeds::delete_member_feed_inner(&pool, 10)
                .await
                .expect("delete");
            let result = ingest_fetched_v1(&pool, &feed, &[FUTURE_EVENING, SECOND]).await;

            let blockers: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM blockers WHERE feed_id = 10")
                    .fetch_one(&pool)
                    .await
                    .expect("blockers zaehlen");
            assert_eq!(blockers, 0, "keine Blocker des geloeschten Feeds");
            let feeds: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM member_feeds")
                .fetch_one(&pool)
                .await
                .expect("feeds zaehlen");
            assert_eq!(feeds, 0, "der Lauf legt den Feed nicht wieder an");
            let err = result.expect_err("der Lauf endet mit einem Feed-Fehler");
            assert!(
                err.contains("Feed wurde während des Syncs gelöscht"),
                "{err}"
            );
        });
    }

    /// B-WR-02: ein 304 raeumt `last_error` ab, ruehrt `last_full_fetch_at`
    /// aber nicht an (HI-02-A-Invariante).
    #[test]
    fn review_b_wr02_not_modified_clears_last_error_keeps_full_fetch_clock() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_and_feed(&pool).await;
            sqlx::query(
                "UPDATE member_feeds SET last_error = 'Timeout', etag = '\"abc\"', \
                 last_full_fetch_at = '2026-01-01 00:00:00' WHERE id = 10",
            )
            .execute(&pool)
            .await
            .expect("seed error");

            handle_not_modified(&pool, 10).await.expect("304-Pfad");

            let (last_error, full_fetch): (Option<String>, Option<String>) = sqlx::query_as(
                "SELECT last_error, last_full_fetch_at FROM member_feeds WHERE id = 10",
            )
            .fetch_one(&pool)
            .await
            .expect("zeile");
            assert_eq!(last_error, None, "304 muss last_error leeren");
            assert_eq!(full_fetch.as_deref(), Some("2026-01-01 00:00:00"));
        });
    }

    // -----------------------------------------------------------------------
    // SEC-08 (Phase 11): der Feed-Weg schreibt IDs ins Log, keine Namen,
    // Titel, Rohwerte oder Adressen mit Pfad.
    // -----------------------------------------------------------------------

    #[test]
    fn sec08_feed_sync_logs_only_ids() {
        if log_scan::child_logger() {
            block_on(async {
                let pool = setup_pool().await;
                sqlx::query(
                    "INSERT INTO members (id, name, email, active) \
                     VALUES (4711, 'Klarname-Probe', 'probe@test.local', 1)",
                )
                .execute(&pool)
                .await
                .expect("Mitglied");
                // Direkt per SQL: `add_member_feed_inner` lehnt 127.0.0.1 ab.
                sqlx::query(
                    "INSERT INTO member_feeds (id, member_id, url) \
                     VALUES (815, 4711, 'https://nutzer:geheim@127.0.0.1/token123.ics')",
                )
                .execute(&pool)
                .await
                .expect("Feed");

                let result = sync_all_feeds_inner(&pool, None, &AtomicBool::new(false))
                    .await
                    .expect("Sync");

                // Die Oberfläche nennt weiterhin den Namen.
                assert_eq!(result.failed.len(), 1);
                assert_eq!(result.failed[0].member_name, "Klarname-Probe");
                let error = &result.failed[0].error;
                assert!(error.contains("keine öffentliche Adresse"), "{error}");
                let last_error: Option<String> =
                    sqlx::query_scalar("SELECT last_error FROM member_feeds WHERE id = 815")
                        .fetch_one(&pool)
                        .await
                        .expect("last_error");
                assert_eq!(last_error.as_ref(), Some(error));
            });
            return;
        }

        let log = log_scan::run_in_child(
            "commands::blockers::tests::sec08_feed_sync_logs_only_ids",
            &[],
        );
        for marker in ["Sync Feed", "Feed-Sync Fehler"] {
            let line = log
                .lines()
                .find(|line| line.contains(marker))
                .unwrap_or_else(|| panic!("Zeile „{marker}“ fehlt: {log}"));
            assert!(line.contains("Feed 815"), "{line}");
            assert!(line.contains("Mitglied 4711"), "{line}");
        }
        assert!(log.contains("https://127.0.0.1/…"), "{log}");
        for secret in ["Klarname-Probe", "nutzer", "geheim", "token123"] {
            assert!(!log.contains(secret), "{secret} steht im Log: {log}");
        }
    }

    #[test]
    fn sec08_feed_mapping_logs_no_titles_or_foreign_text() {
        if log_scan::child_logger() {
            let (window_start, window_end) = wide_window();
            let map = |ics: String, budget: MappingBudget| {
                let calendar: icalendar::Calendar = ics.parse().expect("ICS");
                map_calendar_to_feed_budgeted(
                    &calendar,
                    "Klarname-Probe",
                    "all",
                    window_start,
                    window_end,
                    &budget,
                )
            };
            let series = |uid: String, rule: &str, extra: &str| {
                format!(
                    "UID:{uid}\nSUMMARY:Klarname-Serie\nDTSTART:20270104T190000\n\
                     DTEND:20270104T210000\nRRULE:{rule}\n{extra}"
                )
            };

            // Eine kaputte Regel mehr als die Warnungsobergrenze: die letzte
            // Warnung wird nur noch protokolliert.
            let broken: Vec<String> = (0..=MAX_WARNINGS_PER_FEED)
                .map(|i| series(format!("kaputt-{i}"), "FREQ=Geheimregel", ""))
                .collect();
            let broken: Vec<&str> = broken.iter().map(String::as_str).collect();
            let mapped = map(ics_with(&broken), MappingBudget::production());
            // Die Oberfläche nennt weiterhin den Titel.
            assert!(mapped.warnings[0].contains("Klarname-Serie"));

            let mut budget = MappingBudget::production();
            budget.max_rdate_exdate_values = 0;
            let too_many = series(
                "zuviele".into(),
                "FREQ=DAILY;COUNT=3",
                "EXDATE:20270105T190000",
            );
            map(ics_with(&[too_many.as_str()]), budget);

            let mut budget = MappingBudget::production();
            budget.series_time = std::time::Duration::ZERO;
            let slow = series("langsam".into(), "FREQ=DAILY;COUNT=3", "");
            map(ics_with(&[slow.as_str()]), budget);

            let panic = guard_mapping(|| -> usize { panic!("Klarname-Panik") });
            assert!(panic.is_err());

            block_on(async {
                let body = "BEGIN:VCALENDAR\r\nKlarname-Datei".to_string();
                crate::commands::feeds::validate_feed_body(body.clone())
                    .await
                    .expect_err("Prüfung muss ablehnen");

                let pool = setup_pool().await;
                let feed = FeedRow {
                    id: 815,
                    member_id: 4711,
                    url: "https://h.example/k.ics".into(),
                    filter_mode: "all".into(),
                    member_name: "Klarname-Probe".into(),
                    etag: None,
                    last_modified: None,
                    last_full_fetch_at: None,
                    label: String::new(),
                };
                let fetched = FetchedFeed {
                    body,
                    etag: None,
                    last_modified: None,
                };
                ingest_feed_body(
                    &pool,
                    &feed,
                    fetched,
                    window_start,
                    window_end,
                    &MappingBudget::production(),
                )
                .await
                .expect_err("Sync muss ablehnen");
            });
            return;
        }

        let log = log_scan::run_in_child(
            "commands::blockers::tests::sec08_feed_mapping_logs_no_titles_or_foreign_text",
            &[],
        );
        for expected in [
            "UID kaputt-0",
            "Feed-Warnung unterdrueckt (UID kaputt-50)",
            "UID zuviele",
            "UID langsam",
            "Panic beim Verarbeiten eines Feeds",
            "Feed-Validierung: ICS abgelehnt",
            "Feed 815: ICS abgelehnt",
        ] {
            assert!(log.contains(expected), "„{expected}“ fehlt: {log}");
        }
        let log = log.to_lowercase();
        for secret in ["klarname", "geheimregel"] {
            assert!(!log.contains(secret), "{secret} steht im Log: {log}");
        }
    }

    #[test]
    fn sec08_feed_raw_values_stay_out_of_log() {
        // Frei benannte Zonen: kurz, und lang mit Umlauten (Zeichen, nicht Bytes).
        let zones = [
            "Klarname-Zone".to_string(),
            format!("{}Klarname-Zone", "ü".repeat(64)),
        ];
        if log_scan::child_logger() {
            for (value, default_tzid, all_day) in [
                ("Klarname1Z", None, false),
                ("Klarname-2", None, true),
                ("Klarname-3", None, false),
                ("KlarnameT4", Some("Europe/Berlin"), false),
                ("KlarnameT5", None, false),
            ] {
                let mut event = icalendar::Event::new();
                event.add_multi_property("EXDATE", value);
                let parsed = crate::recurrence::extract_multi_datetimes_capped(
                    &event,
                    "EXDATE",
                    default_tzid,
                    all_day,
                    100,
                );
                assert_eq!(parsed.map(|values| values.len()), Some(0), "{value}");
            }
            let naive = chrono::NaiveDate::from_ymd_opt(2027, 1, 4)
                .and_then(|date| date.and_hms_opt(19, 0, 0))
                .expect("Datum");
            for zone in &zones {
                crate::dateutil::resolve_tzid_in_source_zone(zone, naive);
            }
            return;
        }

        let log = log_scan::run_in_child(
            "commands::blockers::tests::sec08_feed_raw_values_stay_out_of_log",
            &[],
        );
        assert_eq!(
            log.matches("EXDATE").count(),
            5,
            "je Wert eine Warnung: {log}"
        );
        assert_eq!(log.matches("(10 Zeichen)").count(), 5, "{log}");
        assert_eq!(log.matches("Unbekannte TZID").count(), 2, "{log}");
        for chars in ["(13 Zeichen)", "(77 Zeichen)"] {
            assert_eq!(log.matches(chars).count(), 1, "{chars}: {log}");
        }
        assert!(!log.contains("Klarname"), "{log}");
        assert!(!log.contains("üüü"), "{log}");
    }

    /// Variablen, die Namen, Titel, fremden Text oder Adressen tragen.
    const SEC08_FORBIDDEN: [&str; 11] = [
        "member_name",
        "title",
        "summary",
        "raw",
        "detail",
        "reason",
        "label",
        "message",
        "url",
        "normalized",
        "normalized_url",
    ];
    /// Diese davon sind in einem Aufruf von `url_for_log` erlaubt.
    const SEC08_ADDRESSES: [&str; 3] = ["url", "normalized", "normalized_url"];

    /// `(Zeile, Name)` je verbotener Variable in einem Log-Aufruf.
    fn sec08_log_violations(source: &str) -> Vec<(usize, String)> {
        let mut found = Vec::new();
        for call in log_scan::calls(source) {
            for name in &call.inline {
                if SEC08_FORBIDDEN.contains(&name.as_str()) {
                    found.push((call.line, name.clone()));
                }
            }
            for arg in &call.args {
                // Bereiche innerhalb von `url_for_log( … )`.
                let redacted: Vec<std::ops::Range<usize>> = arg
                    .match_indices("url_for_log(")
                    .map(|(at, hit)| {
                        let mut depth = 1;
                        let from = at + hit.len();
                        let len = arg[from..].find(|c| {
                            depth += match c {
                                '(' => 1,
                                ')' => -1,
                                _ => 0,
                            };
                            depth == 0
                        });
                        from..from + len.unwrap_or(arg.len() - from)
                    })
                    .collect();
                let is_ident = |c: char| c.is_alphanumeric() || c == '_';
                let mut at = 0;
                for ident in arg.split(|c| !is_ident(c)) {
                    let start = at;
                    at += ident.len()
                        + arg[at + ident.len()..]
                            .chars()
                            .next()
                            .map_or(0, char::len_utf8);
                    // `message` zählt nur allein: `e.message` ist eigener Text.
                    let forbidden = SEC08_FORBIDDEN.contains(&ident)
                        && (ident != "message" || arg.trim_start_matches('&') == "message");
                    let allowed = SEC08_ADDRESSES.contains(&ident)
                        && redacted.iter().any(|range| range.contains(&start));
                    if forbidden && !allowed {
                        found.push((call.line, ident.to_string()));
                    }
                }
            }
        }
        found
    }

    #[test]
    fn sec08_feed_log_scan_flags_every_forbidden_name() {
        let source = r#"fn a() {
    log::info!("{member_name} {title} {summary:?} {message}");
    log::warn!("{} {} {}", raw, feed.url, normalized);
    log::error!("{} {} {}", detail.len(), reason, &message);
    log::info!("{} {} {}", url, normalized_url, feed.label);
    log::info!("{}", url_for_log(&title));
    log::info!("{} {} {}", url_for_log(&feed.url), url_for_log(normalized), e.message);
}
"#;
        let found = sec08_log_violations(source);
        for name in SEC08_FORBIDDEN {
            assert!(found.iter().any(|(_, n)| n == name), "{name}: {found:?}");
        }
        assert!(found.contains(&(6, "title".to_string())), "{found:?}");
        assert!(found.iter().all(|(line, _)| *line != 7), "{found:?}");
    }

    #[test]
    fn sec08_feed_log_sources_are_clean() {
        for (file, source) in [
            ("commands/feeds.rs", include_str!("feeds.rs")),
            ("commands/blockers.rs", include_str!("blockers.rs")),
            ("net_safety.rs", include_str!("../net_safety.rs")),
            ("recurrence.rs", include_str!("../recurrence.rs")),
            ("dateutil.rs", include_str!("../dateutil.rs")),
        ] {
            assert!(
                !log_scan::calls(source).is_empty(),
                "{file}: nichts gelesen"
            );
            let found = sec08_log_violations(source);
            assert!(found.is_empty(), "{file}: {found:?}");
        }
    }

    /// Ohne diese Zeile gehören die Serien-Warnungen eines Einzel-Syncs zu
    /// keinem Feed. Das Command braucht ein `AppHandle`, deshalb am Quelltext.
    #[test]
    fn sec08_feed_single_sync_names_feed_id() {
        let source = include_str!("blockers.rs").replace("\r\n", "\n");
        let from = source
            .find("pub async fn sync_single_member_feed(")
            .expect("Command");
        let body = &source[from..];
        let body = &body[..body.find("\n}\n").expect("Ende")];
        let fetch = body
            .find("sync_member_feed_inner(")
            .expect("Abruf im Command");
        let loop_start = body.find("for (idx, feed)").expect("Schleife");
        assert!(
            body[loop_start..fetch].contains(r#"log::info!("Sync Feed {}", feed.id);"#),
            "vor dem Abruf fehlt die Zeile mit der Feed-ID"
        );
    }

    // -------------------------------------------------------------------
    // D-09 (Phase 15): Löschen gibt die Zeilen zurück
    // -------------------------------------------------------------------

    const SELECT_ALL_ROWS_SQL: &str = "SELECT id, member_id, start_at, end_at, title, note, \
         all_day, feed_uid, source, created_at, recurrence_group_id, manager_notes, feed_id, \
         last_seen_sync FROM blockers ORDER BY id";

    async fn all_rows(pool: &sqlx::SqlitePool) -> Vec<BlockerRow> {
        sqlx::query_as(SELECT_ALL_ROWS_SQL)
            .fetch_all(pool)
            .await
            .expect("rows")
    }

    async fn seed_members_and_feed(pool: &sqlx::SqlitePool) {
        sqlx::query(
            "INSERT INTO members (id, name, email, active) VALUES \
             (1, 'A', 'a@test.local', 1), (2, 'B', 'b@test.local', 1)",
        )
        .execute(pool)
        .await
        .expect("members");
        sqlx::query(
            "INSERT INTO member_feeds (id, member_id, url, enabled) \
             VALUES (10, 1, 'https://feed.test/a.ics', 1)",
        )
        .execute(pool)
        .await
        .expect("feed");
    }

    /// Jede Spalte trägt einen Wert, den kein Default trifft: eine vergessene
    /// Spalte fällt so beim Vergleich auf.
    fn probe_row(id: i64, member_id: i64, day: u32) -> BlockerRow {
        BlockerRow {
            id,
            member_id,
            start_at: format!("2099-06-{day:02}T00:00:00.000Z"),
            end_at: format!("2099-06-{day:02}T23:59:59.000Z"),
            title: format!("Urlaub {id}"),
            note: Some(format!("Notiz {id}")),
            all_day: 1,
            feed_uid: None,
            source: "manual".to_string(),
            created_at: "2020-01-02 03:04:05".to_string(),
            recurrence_group_id: None,
            manager_notes: Some(format!("Intern {id}")),
            feed_id: None,
            last_seen_sync: None,
        }
    }

    fn series_row(id: i64, member_id: i64, day: u32) -> BlockerRow {
        BlockerRow {
            recurrence_group_id: Some("grp-1".to_string()),
            ..probe_row(id, member_id, day)
        }
    }

    fn legacy_row(id: i64, member_id: i64, day: u32) -> BlockerRow {
        BlockerRow {
            source: "feed".to_string(),
            feed_uid: Some(format!("legacy-{id}")),
            last_seen_sync: Some("2021-02-03T04:05:06.000Z".to_string()),
            ..probe_row(id, member_id, day)
        }
    }

    async fn insert_row(pool: &sqlx::SqlitePool, row: &BlockerRow) {
        sqlx::query(
            "INSERT INTO blockers (id, member_id, start_at, end_at, title, note, all_day, \
             feed_uid, source, created_at, recurrence_group_id, manager_notes, feed_id, \
             last_seen_sync) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(row.id)
        .bind(row.member_id)
        .bind(&row.start_at)
        .bind(&row.end_at)
        .bind(&row.title)
        .bind(&row.note)
        .bind(row.all_day)
        .bind(&row.feed_uid)
        .bind(&row.source)
        .bind(&row.created_at)
        .bind(&row.recurrence_group_id)
        .bind(&row.manager_notes)
        .bind(row.feed_id)
        .bind(&row.last_seen_sync)
        .execute(pool)
        .await
        .expect("insert row");
    }

    /// Serie mit je zwei Terminen für A und B. Die ids laufen absichtlich
    /// gegen `start_at`, damit die Sortierung der Rückgabe geprüft wird.
    async fn seed_series(pool: &sqlx::SqlitePool) {
        for row in [
            series_row(101, 1, 20),
            series_row(102, 1, 10),
            series_row(201, 2, 15),
            series_row(202, 2, 5),
        ] {
            insert_row(pool, &row).await;
        }
    }

    /// Hält die 14 Spalten fest: kommt eine Spalte dazu, muss `BlockerRow`
    /// mitwachsen, sonst verliert das Wiederherstellen sie still.
    #[test]
    fn delete_blocker_row_type_covers_every_column() {
        block_on(async {
            let pool = setup_pool().await;
            let mut columns: Vec<String> =
                sqlx::query_scalar("SELECT name FROM pragma_table_info('blockers')")
                    .fetch_all(&pool)
                    .await
                    .expect("columns");
            let json = serde_json::to_value(probe_row(1, 1, 1)).expect("json");
            let mut keys: Vec<String> = json.as_object().expect("object").keys().cloned().collect();
            columns.sort();
            keys.sort();
            assert_eq!(keys.len(), 14);
            assert_eq!(keys, columns);
        });
    }

    #[test]
    fn delete_blocker_returns_single_row_with_all_columns() {
        block_on(async {
            let pool = setup_pool().await;
            seed_members_and_feed(&pool).await;
            insert_row(&pool, &probe_row(7, 1, 1)).await;

            let deleted = delete_blocker_inner(&pool, 7, false, None)
                .await
                .expect("delete");

            assert_eq!(deleted, vec![probe_row(7, 1, 1)]);
            assert!(all_rows(&pool).await.is_empty());
        });
    }

    #[test]
    fn delete_blocker_returns_member_series_sorted() {
        block_on(async {
            let pool = setup_pool().await;
            seed_members_and_feed(&pool).await;
            seed_series(&pool).await;

            let deleted = delete_blocker_inner(&pool, 101, true, None)
                .await
                .expect("delete");

            assert_eq!(
                deleted,
                vec![series_row(102, 1, 10), series_row(101, 1, 20)]
            );
            assert_eq!(all_rows(&pool).await.len(), 2);
        });
    }

    #[test]
    fn delete_blocker_returns_whole_group_sorted() {
        block_on(async {
            let pool = setup_pool().await;
            seed_members_and_feed(&pool).await;
            seed_series(&pool).await;

            let deleted = delete_blocker_inner(&pool, 101, true, Some(true))
                .await
                .expect("delete");

            assert_eq!(
                deleted,
                vec![
                    series_row(202, 2, 5),
                    series_row(102, 1, 10),
                    series_row(201, 2, 15),
                    series_row(101, 1, 20),
                ]
            );
            assert!(all_rows(&pool).await.is_empty());
        });
    }

    #[test]
    fn delete_blocker_returns_legacy_feed_row_with_sync_columns() {
        block_on(async {
            let pool = setup_pool().await;
            seed_members_and_feed(&pool).await;
            insert_row(&pool, &legacy_row(3, 1, 1)).await;

            // Auch mit delete_series: eine Feed-Zeile ist nie Teil einer Serie.
            let deleted = delete_blocker_inner(&pool, 3, true, Some(true))
                .await
                .expect("delete");

            assert_eq!(deleted, vec![legacy_row(3, 1, 1)]);
        });
    }

    #[test]
    fn delete_blocker_rejection_leaves_table_unchanged() {
        block_on(async {
            let pool = setup_pool().await;
            seed_members_and_feed(&pool).await;
            insert_row(&pool, &probe_row(1, 1, 1)).await;
            insert_row(
                &pool,
                &BlockerRow {
                    source: "caldav".to_string(),
                    feed_uid: Some("caldav-uid".to_string()),
                    ..probe_row(2, 1, 2)
                },
            )
            .await;
            insert_row(
                &pool,
                &BlockerRow {
                    source: "feed".to_string(),
                    feed_uid: Some("live-uid".to_string()),
                    feed_id: Some(10),
                    ..probe_row(3, 1, 3)
                },
            )
            .await;
            let before = all_rows(&pool).await;

            for id in [2, 3, 999] {
                for delete_series in [false, true] {
                    let err = delete_blocker_inner(&pool, id, delete_series, Some(true))
                        .await
                        .expect_err("not deletable");
                    assert!(err.to_string().contains("nicht löschbar"));
                }
            }

            assert_eq!(all_rows(&pool).await, before);
        });
    }

    /// G5: Was die Liste als löschbar zeigt, nimmt `delete_blocker` an, und
    /// umgekehrt. Jede der vier Abfragen von `list_blockers` trägt ihre eigene
    /// Kopie der Bedingung, deshalb laufen alle vier.
    #[test]
    fn delete_blocker_agrees_with_list_blockers_deletable() {
        block_on(async {
            for member_id in [None, Some(1)] {
                for include_past in [true, false] {
                    let pool = setup_pool().await;
                    seed_members_and_feed(&pool).await;
                    let origins = [
                        probe_row(1, 1, 1),
                        legacy_row(2, 1, 2),
                        BlockerRow {
                            source: "feed".to_string(),
                            feed_uid: Some("live-uid".to_string()),
                            feed_id: Some(10),
                            ..probe_row(3, 1, 3)
                        },
                        BlockerRow {
                            source: "caldav".to_string(),
                            feed_uid: Some("caldav-uid".to_string()),
                            ..probe_row(4, 1, 4)
                        },
                    ];
                    for row in &origins {
                        insert_row(&pool, row).await;
                    }

                    let listed = list_blockers_inner(&pool, member_id, Some(include_past))
                        .await
                        .expect("list");
                    assert_eq!(listed.len(), 4);

                    for blocker in listed {
                        let deleted = delete_blocker_inner(&pool, blocker.id, false, None).await;
                        assert_eq!(
                            deleted.is_ok(),
                            blocker.deletable == 1,
                            "id {} (member_id {member_id:?}, include_past {include_past})",
                            blocker.id
                        );
                    }
                }
            }
        });
    }

    // -------------------------------------------------------------------
    // D-09 (Phase 15): restore_blockers
    // -------------------------------------------------------------------

    /// Löscht und gibt die Zeilen so weiter wie die Oberfläche: als JSON.
    async fn delete_for_restore(
        pool: &sqlx::SqlitePool,
        id: i64,
        delete_series: bool,
        all_members: Option<bool>,
    ) -> Vec<BlockerRow> {
        let deleted = delete_blocker_inner(pool, id, delete_series, all_members)
            .await
            .expect("delete");
        let json = serde_json::to_string(&deleted).expect("to json");
        serde_json::from_str(&json).expect("from json")
    }

    async fn assert_restore_round_trip(rows: &[BlockerRow], delete_series: bool) {
        let pool = setup_pool().await;
        seed_members_and_feed(&pool).await;
        for row in rows {
            insert_row(&pool, row).await;
        }
        let before = all_rows(&pool).await;

        let deleted = delete_for_restore(&pool, rows[0].id, delete_series, Some(true)).await;
        assert!(all_rows(&pool).await.is_empty());
        restore_blockers_inner(&pool, deleted)
            .await
            .expect("restore");

        assert_eq!(all_rows(&pool).await, before);
    }

    #[test]
    fn restore_blockers_round_trip_single() {
        block_on(assert_restore_round_trip(&[probe_row(7, 1, 1)], false));
    }

    #[test]
    fn restore_blockers_round_trip_series() {
        block_on(assert_restore_round_trip(
            &[
                series_row(101, 1, 20),
                series_row(102, 1, 10),
                series_row(201, 2, 15),
            ],
            true,
        ));
    }

    #[test]
    fn restore_blockers_round_trip_legacy_feed_row() {
        block_on(assert_restore_round_trip(&[legacy_row(3, 1, 1)], false));
    }

    /// Ältere Zeilen ohne Dauer lassen sich löschen, also auch wiederherstellen.
    #[test]
    fn restore_blockers_round_trip_row_without_duration() {
        let row = BlockerRow {
            end_at: "2099-06-01T00:00:00.000Z".to_string(),
            ..legacy_row(3, 1, 1)
        };
        block_on(assert_restore_round_trip(&[row], false));
    }

    const MEMBER_GONE: &str =
        "Das Mitglied gibt es nicht mehr. Der Sperrtermin lässt sich nicht wiederherstellen.";

    async fn delete_member(pool: &sqlx::SqlitePool, id: i64) {
        sqlx::query("DELETE FROM members WHERE id = ?")
            .bind(id)
            .execute(pool)
            .await
            .expect("delete member");
    }

    /// Löscht eine Serie, deren mittlere Zeile Mitglied 2 gehört, und danach
    /// dieses Mitglied. Gibt die Zeilen von vorher und die gelöschten zurück.
    async fn series_with_member_2_gone(
        pool: &sqlx::SqlitePool,
    ) -> (Vec<BlockerRow>, Vec<BlockerRow>) {
        seed_members_and_feed(pool).await;
        for row in [
            series_row(1, 1, 1),
            series_row(2, 2, 2),
            series_row(3, 1, 3),
        ] {
            insert_row(pool, &row).await;
        }
        let before = all_rows(pool).await;
        let deleted = delete_for_restore(pool, 1, true, Some(true)).await;
        assert_eq!(deleted[1].member_id, 2, "Fehlendes Mitglied in der Mitte");
        delete_member(pool, 2).await;
        (before, deleted)
    }

    /// D-37: Die übrigen Zeilen kommen unverändert zurück.
    #[test]
    fn restore_blockers_skips_missing_members() {
        block_on(async {
            let pool = setup_pool().await;
            let (before, deleted) = series_with_member_2_gone(&pool).await;

            let outcome = restore_blockers_inner(&pool, deleted)
                .await
                .expect("restore");

            assert_eq!(
                outcome,
                RestoreBlockersOutcome {
                    restored: 2,
                    skipped_member_ids: vec![2],
                }
            );
            let expected: Vec<BlockerRow> =
                before.into_iter().filter(|r| r.member_id == 1).collect();
            assert_eq!(all_rows(&pool).await, expected);
        });
    }

    #[test]
    fn restore_blockers_lists_each_missing_member_once() {
        block_on(async {
            let pool = setup_pool().await;
            seed_members_and_feed(&pool).await;
            delete_member(&pool, 2).await;
            let rows = vec![
                probe_row(1, 3, 1),
                probe_row(2, 1, 2),
                probe_row(3, 2, 3),
                probe_row(4, 3, 4),
            ];

            let outcome = restore_blockers_inner(&pool, rows).await.expect("restore");

            assert_eq!(outcome.restored, 1);
            assert_eq!(outcome.skipped_member_ids, vec![2, 3]);
        });
    }

    #[test]
    fn restore_blockers_all_members_missing_creates_nothing() {
        block_on(async {
            let pool = setup_pool().await;
            seed_members_and_feed(&pool).await;
            delete_member(&pool, 2).await;
            let rows = vec![series_row(1, 2, 1), series_row(2, 2, 2)];

            assert_restore_rejected(&pool, rows, MEMBER_GONE).await;
            assert!(all_rows(&pool).await.is_empty());
        });
    }

    /// Nur das fehlende Mitglied wird übersprungen, eine vergebene id bricht
    /// weiter alles ab, auch in derselben Zeile.
    #[test]
    fn restore_blockers_missing_member_does_not_hide_a_taken_id() {
        block_on(async {
            let pool = setup_pool().await;
            seed_members_and_feed(&pool).await;
            insert_row(&pool, &probe_row(5, 1, 5)).await;
            delete_member(&pool, 2).await;
            let message = "Der Sperrtermin ist schon wieder da.";

            // Fehlendes Mitglied in der ersten, vergebene id in der zweiten Zeile.
            assert_restore_rejected(&pool, vec![probe_row(1, 2, 1), probe_row(5, 1, 2)], message)
                .await;
            // Beides in derselben Zeile, davor eine freie.
            assert_restore_rejected(&pool, vec![probe_row(1, 1, 1), probe_row(5, 2, 2)], message)
                .await;
        });
    }

    #[test]
    fn restore_blockers_outcome_serializes_camel_case() {
        let outcome = RestoreBlockersOutcome {
            restored: 2,
            skipped_member_ids: vec![2],
        };

        assert_eq!(
            serde_json::to_value(&outcome).expect("to json"),
            serde_json::json!({ "restored": 2, "skippedMemberIds": [2] })
        );
    }

    /// `rows` wird abgelehnt, und die Tabelle bleibt, wie sie war.
    async fn assert_restore_rejected(
        pool: &sqlx::SqlitePool,
        rows: Vec<BlockerRow>,
        message: &str,
    ) {
        let before = all_rows(pool).await;
        let case = format!("{:?}", rows.last());
        let err = restore_blockers_inner(pool, rows).await.expect_err(&case);
        assert_eq!(err.to_string(), message, "{case}");
        assert_eq!(all_rows(pool).await, before, "{case}");
    }

    #[test]
    fn restore_blockers_taken_id_changes_nothing() {
        block_on(async {
            let pool = setup_pool().await;
            seed_members_and_feed(&pool).await;
            insert_row(&pool, &probe_row(2, 2, 2)).await;
            let message = "Der Sperrtermin ist schon wieder da.";

            // Die erste Zeile wäre frei, die zweite ist vergeben.
            assert_restore_rejected(&pool, vec![probe_row(1, 1, 1), probe_row(2, 1, 3)], message)
                .await;
            // Dieselbe id zweimal in einem Aufruf.
            assert_restore_rejected(&pool, vec![probe_row(1, 1, 1), probe_row(1, 1, 1)], message)
                .await;
        });
    }

    #[test]
    fn restore_blockers_rejects_rows_delete_would_not_delete() {
        block_on(async {
            let pool = setup_pool().await;
            seed_members_and_feed(&pool).await;
            let with = |source: &str, feed_id: Option<i64>| BlockerRow {
                source: source.to_string(),
                feed_id,
                feed_uid: Some("fremd".to_string()),
                ..probe_row(2, 1, 2)
            };

            for row in [
                with("caldav", None),
                with("feed", Some(10)),
                with("manual", Some(10)),
                with("sonstwas", None),
            ] {
                assert_restore_rejected(
                    &pool,
                    vec![probe_row(1, 1, 1), row],
                    "Diesen Sperrtermin verwaltet ein Sync. Er lässt sich nicht wiederherstellen.",
                )
                .await;
            }
        });
    }

    #[test]
    fn restore_blockers_rejects_empty_list() {
        block_on(async {
            let pool = setup_pool().await;
            assert_restore_rejected(&pool, Vec::new(), "Es gibt nichts wiederherzustellen.").await;
        });
    }

    #[test]
    fn restore_blockers_rejects_bad_dates() {
        block_on(async {
            let pool = setup_pool().await;
            seed_members_and_feed(&pool).await;
            let with = |start: &str, end: &str| BlockerRow {
                start_at: start.to_string(),
                end_at: end.to_string(),
                ..probe_row(2, 1, 2)
            };
            let start = "2099-06-02T10:00:00.000Z";
            let end = "2099-06-02T11:00:00.000Z";

            for row in [
                with(end, start),
                with("kein-datum", end),
                with(start, "2099-13-45T99:99:99.000Z"),
                with("", end),
            ] {
                assert_restore_rejected(
                    &pool,
                    vec![probe_row(1, 1, 1), row],
                    "Beginn und Ende des Sperrtermins sind ungültig. Er lässt sich nicht wiederherstellen.",
                )
                .await;
            }
        });
    }
}

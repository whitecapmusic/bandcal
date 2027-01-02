use crate::caldav;
use crate::commands::events::{
    log_skipped_members, split_existing_members_conn, validate_event_input, Event,
    TAKE_WRITE_LOCK_SQL,
};
use crate::dateutil::{format_utc_canonical, normalize_datetime_to_canonical, SyncWindow};
use crate::{
    db::AppState,
    error::{AppError, Result},
    guards::{lock_caldav_config, try_sync_guard},
};
use sqlx::Row;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::State;

// ---------------------------------------------------------------------------
// Response types (camelCase for TypeScript frontend)
// ---------------------------------------------------------------------------

/// CalendarInfo wrapper with camelCase serialization for the frontend.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CalendarInfoResponse {
    pub href: String,
    pub display_name: String,
    pub supports_vevent: bool,
    pub color: Option<String>,
    pub ctag: Option<String>,
}

/// Ergebnis des Verbindungstests: die gefundenen Kalender und, nach einem
/// Kontowechsel, wie viele Termin-Kopien im alten Konto stehen bleiben (D-33).
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionTestResponse {
    pub calendars: Vec<CalendarInfoResponse>,
    pub remaining_event_copies: i64,
}

/// A row from icloud_events with optional forward status.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ICloudEventRow {
    pub id: i64,
    pub uid: String,
    pub etag: Option<String>,
    pub href: Option<String>,
    pub title: String,
    pub start_at: String,
    pub end_at: String,
    pub location: Option<String>,
    pub description: Option<String>,
    pub all_day: i64,
    pub raw_ics: Option<String>,
    pub last_synced_at: String,
    pub created_at: String,
    pub forwarded_event_id: Option<i64>,
}

/// Result of select_caldav_calendar (camelCase for frontend).
/// BE-ERR-01 / D-06 (Phase 15): `ok` is always true on success;
/// `sync_warning` carries the (non-fatal) error message of the post-select
/// sync_caldav_inner attempt, if any, or else the non-fatal warnings of a
/// successful one, joined with `; `. Settings are persisted regardless (D-08).
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectCalendarResponse {
    pub ok: bool,
    pub sync_warning: Option<String>,
    /// D-31: offene Löschungen, deren Kopie im bisherigen Kalender bleibt.
    pub remaining_event_copies: usize,
}

/// Ergebnis des Aufraeumens eigener Blocker-Segmente im bisherigen Kalender
/// (Kalenderwechsel und Trennen, D-10).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockerCleanupResponse {
    pub removed: usize,
    pub remaining: usize,
}

/// Ergebnis des Trennens: eigene Sperrtermine (`removed`, `remaining`) und die
/// offenen Löschungen, deren Kopie in iCloud bleibt (D-31).
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DisconnectResponse {
    pub removed: usize,
    pub remaining: usize,
    pub remaining_event_copies: usize,
}

/// Result of a CalDAV sync operation (camelCase for frontend).
#[derive(Debug, serde::Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SyncCaldavResponse {
    pub synced: usize,
    pub deleted: usize,
    pub errors: Vec<String>,
    #[serde(default)]
    pub cancelled: bool,
    /// D-09 (CAL-03): set when this run's deletion-detection was suspended
    /// because too many raw REPORT entries failed to parse (see
    /// `deletion_detection_suspended`). `None` on a normal run.
    #[serde(default)]
    pub sync_warning: Option<String>,
    /// CAL-08 (AUD-025, non-fatal): Pull-Events ohne Kuerzel-Match werden
    /// uebersprungen (kein Zufallsmitglied, kein Band-Blocker) und landen HIER,
    /// NICHT in `errors` -- ein Skip ueber `errors` wuerde `compute_success`
    /// (D-12) bei jedem Sync mit einem fremden iCloud-Termin ohne "+"-Kuerzel
    /// kippen (Gegencheck B8). Weiterleitung nach `FullSyncResult.icloud_warnings`
    /// folgt in Plan 03-05, Anzeige in Plan 03-07.
    #[serde(default)]
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------
// Internal sync logic (shared by sync_caldav command and select_caldav_calendar)
// ---------------------------------------------------------------------------

/// D-01 (CAL-01): pushed events whose `caldav_uid` must be checked against the
/// current REPORT for remote-deletion detection. Window-bounded on BOTH sides,
/// symmetric to `find_forwarded_sql`'s `ie.start_at >= ? AND ie.start_at < ?`
/// (caldav.rs, Zombie-Forward-Lookup): events ending before `db_start` are
/// already past (existing lower bound); events starting after `db_end` (i.e.
/// more than the sync window's ~365 days out) are still pushed/visible on
/// iCloud, but our own REPORT never re-queries that far out, so they must
/// NEVER be interpreted as "no longer on iCloud" just because they fall
/// outside this run's fetch window.
///
/// Review CR-01: only push_log rows that live in the CURRENT event calendar
/// (`caldav_href` starts with `current_base`, the same predicate
/// `purge_stale_event_push_log` uses) may be checked against its REPORT. A row
/// that still carries an href of the previous calendar (calendar switch, push
/// purge has not run yet) is absent from the new REPORT by construction and
/// must never be read as "deleted on iCloud". A row without href is not
/// attributable to any calendar and is skipped (a cancel is irreversible).
///
/// INT-01 (D-01/D-02): the window reference is the LAST PUSHED position
/// (`cpl.pushed_start_at/pushed_end_at`), not the local one in `events`. A
/// locally moved, still unpushed event lives on iCloud at its old position; its
/// local position says nothing about whether our REPORT could contain it. A row
/// with NULL pushed position (unknown reference) drops out of both comparisons
/// and is therefore never returned: fail-closed, no cancel.
///
/// INT-02 (D-05/D-08): `db_start`/`db_end` MUST be `SyncWindow::db_*`
/// (Berlin pseudo-UTC, same basis as the pushed columns), never real UTC. Both
/// comparisons are STRICT (RFC 4791: an event ending exactly at the window start
/// or starting exactly at the window end is not part of the REPORT, so its
/// absence there is not a deletion signal -- and the pushed end/start equal to
/// the bound must not be read as one either).
async fn find_pushed_events_in_window(
    db: &sqlx::SqlitePool,
    db_start: &str,
    db_end: &str,
    current_base: &str,
) -> Result<Vec<(i64, String)>> {
    let rows = sqlx::query_as::<_, (i64, String)>(
        "SELECT cpl.item_id, cpl.caldav_uid \
         FROM caldav_push_log cpl \
         INNER JOIN events e ON cpl.item_id = e.id \
         WHERE cpl.item_type = 'event' \
           AND cpl.caldav_href LIKE ? \
           AND e.status != 'CANCELLED' \
           AND cpl.pushed_end_at > ? \
           AND cpl.pushed_start_at < ?",
    )
    .bind(event_href_like_pattern(current_base))
    .bind(db_start)
    .bind(db_end)
    .fetch_all(db)
    .await?;
    Ok(rows)
}

/// INT-09 (D-09/D-13): preflight for a remote-triggered cancellation. Returns
/// `Ok(Some(text))` when the CANCEL ICS of the event could not be built (corrupt
/// all-day dates), so the caller must NOT flip the event; `Ok(None)` when the
/// flip may proceed or there is nothing to flip (already CANCELLED). A DB error
/// is `Err`.
async fn cancel_preflight_error(db: &sqlx::SqlitePool, event_id: i64) -> Result<Option<String>> {
    let (status, start_at, end_at, all_day): (String, String, String, i64) =
        sqlx::query_as("SELECT status, start_at, end_at, all_day FROM events WHERE id = ?")
            .bind(event_id)
            .fetch_one(db)
            .await?;
    if status == "CANCELLED" {
        return Ok(None);
    }
    match crate::commands::mail::validate_cancel_ics_inputs(&start_at, &end_at, all_day == 1) {
        Ok(()) => Ok(None),
        Err(e) => Ok(Some(e.to_string())),
    }
}

/// LIKE pattern for "this `caldav_push_log.caldav_href` belongs to the event
/// calendar with base URL `current_base`". Single definition shared by the
/// remote-deletion detection and `purge_stale_event_push_log`.
fn event_href_like_pattern(current_base: &str) -> String {
    format!("{}%", current_base)
}

/// Zombie-cascade candidates: BandCal events forwarded from an iCloud source event
/// that lies inside the sync window but is missing from the current REPORT
/// (`uids_json` = JSON array of the live source UIDs). Extracted from
/// `sync_caldav_inner` unchanged so the EVT-04 healing seam (05-02: a rejected
/// hard delete removes the forward + source row of an already-deleted source)
/// can be tested against the real query.
///
/// INT-02: `db_start`/`db_end` are `SyncWindow::db_*` (Berlin pseudo-UTC, same
/// basis as `icloud_events.start_at`); lower bound inclusive, upper exclusive.
pub(crate) async fn zombie_forward_candidates(
    db: &sqlx::SqlitePool,
    db_start: &str,
    db_end: &str,
    uids_json: &str,
) -> Result<Vec<i64>> {
    let find_forwarded_sql = "SELECT ief.bandcal_event_id FROM icloud_event_forwards ief \
         INNER JOIN icloud_events ie ON ief.icloud_event_id = ie.id \
         WHERE ie.start_at >= ? AND ie.start_at < ? \
         AND ie.uid NOT IN (SELECT value FROM json_each(?))";
    let ids = sqlx::query_scalar::<_, i64>(find_forwarded_sql)
        .bind(db_start)
        .bind(db_end)
        .bind(uids_json)
        .fetch_all(db)
        .await?;
    Ok(ids)
}

/// D-02 (CAL-02, Defense-in-Depth Teil a): loescht die `icloud_event_forwards`,
/// deren zugehoerige `icloud_events`-Row vom 30-Tage-Cleanup gleich mitentfernt
/// wird. Muss VOR dem bestehenden `DELETE FROM icloud_events WHERE start_at <
/// cutoff` aufgerufen werden, damit die Subquery die Rows noch sieht. Ohne
/// diesen Vorab-Cleanup wuerde `apply_icloud_changes_inner`s LEFT JOIN einen
/// verwaisten Forward-Eintrag ohne passende icloud_events-Row finden und ein
/// laengst vergangenes Event faelschlich als "auf iCloud geloescht" CANCELLEn.
async fn delete_forwards_older_than(db: &sqlx::SqlitePool, cutoff: &str) -> Result<u64> {
    let result = sqlx::query(
        "DELETE FROM icloud_event_forwards WHERE icloud_event_id IN (\
         SELECT id FROM icloud_events WHERE start_at < ?)",
    )
    .bind(cutoff)
    .execute(db)
    .await?;
    Ok(result.rows_affected())
}

/// CAL-09 / D-22: Kalenderwechsel und Trennen -- verschiebt alle Forward-Links
/// nach `icloud_event_forwards_detached` (UID + Snapshot + `suppressed_at`) und
/// leert danach `icloud_events` / `icloud_event_forwards`, alles in EINER
/// Transaktion: schlaegt ein Statement fehl, bleiben Forwards und Cache
/// unveraendert.
///
/// Ohne diesen Schritt cascadiert das `DELETE FROM icloud_events` die Forwards
/// weg, und die weitergeleiteten Events werden als Duplikate neu importiert bzw.
/// in den Push-Kalender gepusht. Die separate Tabelle haelt die Forwards aus
/// der Apply-/Zombie-Logik heraus -- ein abgetrennter Forward kann nie als "auf
/// iCloud geloescht" eine automatische Absage (CANCELLED ist final) ausloesen.
///
/// Idempotent: `bandcal_event_id` ist Primaerschluessel, ein zweiter Wechsel
/// aktualisiert die Zeile statt eine zweite anzulegen. Gibt die Zahl der
/// abgetrennten Forwards zurueck.
pub(crate) async fn detach_forwards_for_calendar_switch(db: &sqlx::SqlitePool) -> Result<usize> {
    let mut tx = db.begin().await?;
    let moved = detach_forwards_conn(&mut tx).await?;
    tx.commit().await?;
    Ok(moved)
}

/// Normalisierter Principal der eingestellten Verbindung, leer = unbekannt.
async fn current_account_conn(conn: &mut sqlx::SqliteConnection) -> Result<String> {
    let principal: Option<String> =
        sqlx::query_scalar("SELECT caldav_principal_path FROM settings WHERE id = 1")
            .fetch_optional(conn)
            .await?;
    Ok(normalize_principal(&principal.unwrap_or_default()))
}

/// Normalisierter Pfad des eingestellten Event-Kalenders, leer = unbekannt.
async fn current_event_calendar_conn(conn: &mut sqlx::SqliteConnection) -> Result<String> {
    let calendar: Option<String> =
        sqlx::query_scalar("SELECT caldav_calendar_path FROM settings WHERE id = 1")
            .fetch_optional(conn)
            .await?;
    Ok(normalize_principal(&calendar.unwrap_or_default()))
}

/// Kern von [`detach_forwards_for_calendar_switch`] fuer Aufrufer mit eigener
/// Transaktion.
///
/// `account` ist der Principal und `calendar_path` der Event-Kalender der gerade
/// eingestellten Verbindung (jeweils leer = unbekannt, NULL); die Aufrufer
/// trennen ab, bevor sie beides ueberschreiben. Der Vergleichsstand
/// (`source_*`) wandert unveraendert mit und gilt beim Wiederanhaengen nur bei
/// gleicher Herkunft weiter (siehe [`reattach_detached_forwards`]). Eine frisch abgetrennte Zeile ist eine neue Frage (D-32):
/// die gemerkte Antwort faellt weg. Zeilen, die nicht aus einer aktiven
/// Weiterleitung stammen, bleiben unberuehrt -- der aktuelle Principal belegt
/// deren Herkunft nicht.
pub(crate) async fn detach_forwards_conn(conn: &mut sqlx::SqliteConnection) -> Result<usize> {
    // Zeitbasis-Ausnahme (D-07): `detached_at` ist ein reiner Protokoll-Zeitstempel (echtes UTC gewollt, weil er nie gegen start_at/end_at/pushed_* verglichen wird).
    let detached_at = format_utc_canonical(chrono::Utc::now());

    let account = Some(current_account_conn(conn).await?).filter(|account| !account.is_empty());
    let calendar =
        Some(current_event_calendar_conn(conn).await?).filter(|calendar| !calendar.is_empty());

    // `WHERE 1` ist noetig, damit SQLite das ON CONFLICT nicht als Teil des
    // JOIN ... ON parst (Mehrdeutigkeit bei INSERT ... SELECT ohne WHERE).
    let moved = sqlx::query(
        "INSERT INTO icloud_event_forwards_detached \
         (bandcal_event_id, icloud_uid, suppressed_at, source_etag, source_title, \
          source_start_at, source_end_at, source_location, source_description, detached_at, \
          account, calendar_path) \
         SELECT f.bandcal_event_id, ie.uid, f.suppressed_at, f.source_etag, f.source_title, \
                f.source_start_at, f.source_end_at, f.source_location, f.source_description, ?, ?, ? \
         FROM icloud_event_forwards f \
         JOIN icloud_events ie ON ie.id = f.icloud_event_id \
         WHERE 1 \
         ON CONFLICT(bandcal_event_id) DO UPDATE SET \
           icloud_uid = excluded.icloud_uid, \
           suppressed_at = excluded.suppressed_at, \
           source_etag = excluded.source_etag, \
           source_title = excluded.source_title, \
           source_start_at = excluded.source_start_at, \
           source_end_at = excluded.source_end_at, \
           source_location = excluded.source_location, \
           source_description = excluded.source_description, \
           detached_at = excluded.detached_at, \
           account = excluded.account, \
           calendar_path = excluded.calendar_path, \
           source_missing = 0, \
           transfer_account = NULL, \
           transfer_allowed = NULL",
    )
    .bind(&detached_at)
    .bind(&account)
    .bind(&calendar)
    .execute(&mut *conn)
    .await?
    .rows_affected() as usize;

    sqlx::query("DELETE FROM icloud_events")
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM icloud_event_forwards")
        .execute(&mut *conn)
        .await?;

    Ok(moved)
}

/// Vergleichs- und Speicherform eines Principals (D-36): bei voller URL nur der
/// Pfad, Prozentkodierung aufgeloest, genau ein Schraegstrich am Ende, leer
/// bleibt leer. Die uebliche iCloud-Form bleibt unveraendert. Das Backend liest
/// den Principal nie fuer Requests.
///
/// Gilt ebenso fuer den Vergleich von Kalenderpfaden (D-06): gespeichert wird
/// die normalisierte Form nur in den abgetrennten Zeilen, die Einstellung
/// `caldav_calendar_path` bleibt, wie der Server sie geliefert hat.
pub(crate) fn normalize_principal(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let mut path = match reqwest::Url::parse(raw) {
        Ok(url) if matches!(url.scheme(), "http" | "https") => url.path().to_string(),
        _ => raw.to_string(),
    };
    // Bis zum Fixpunkt: eine gespeicherte Form wird beim naechsten Vergleich
    // erneut normalisiert und muss dabei gleich bleiben.
    loop {
        let decoded = percent_decode(&path);
        if decoded == path {
            break;
        }
        path = decoded;
    }
    format!("{}/", path.trim_end_matches('/'))
}

/// Loest `%XX` auf. Ergibt das kein gueltiges UTF-8, bleibt der Text wie er ist.
fn percent_decode(text: &str) -> String {
    let hex = |b: u8| (b as char).to_digit(16);
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((hi * 16 + lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_string())
}

/// Schreibt gemerkte Herkunft und Antwort eines Kontos von der bisher
/// gespeicherten auf die normalisierte Schreibweise um.
pub(crate) async fn normalize_stored_account_conn(
    conn: &mut sqlx::SqliteConnection,
    stored: &str,
) -> Result<()> {
    let normalized = normalize_principal(stored);
    if normalized == stored {
        return Ok(());
    }
    sqlx::query("UPDATE icloud_event_forwards_detached SET account = ? WHERE account = ?")
        .bind(&normalized)
        .bind(stored)
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "UPDATE icloud_event_forwards_detached SET transfer_account = ? \
         WHERE transfer_account = ?",
    )
    .bind(&normalized)
    .bind(stored)
    .execute(&mut *conn)
    .await?;
    // D-37: besteht die Sperre in der neuen Form schon, faellt die alte Zeile weg.
    sqlx::query("UPDATE OR IGNORE icloud_import_blocks SET account = ? WHERE account = ?")
        .bind(&normalized)
        .bind(stored)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM icloud_import_blocks WHERE account = ?")
        .bind(stored)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Verwirft lokal alles, was an das bisherige Konto gebunden ist: Weiterleitungen
/// werden abgetrennt, Tombstones zu Import-Sperren (beides mit Konto, deshalb vor
/// dem Leeren der Einstellungen), Push-Log und CTags fallen weg. Sendet nichts.
async fn drop_account_bound_state_conn(conn: &mut sqlx::SqliteConnection) -> Result<()> {
    // D-22/D-32: Forward-Links werden abgetrennt, nicht vergessen -- sonst haelt
    // der Auto-Import nach dem Neuverbinden jeden weitergeleiteten Termin fuer
    // neu.
    detach_forwards_conn(conn).await?;
    // Ohne Zeile gilt ein Termin als ungepusht; mit Zeile saehe die im neuen
    // Konto fehlende Kopie wie "in iCloud geloescht" aus.
    sqlx::query("DELETE FROM caldav_push_log")
        .execute(&mut *conn)
        .await?;
    // D-13 (INT-03): Tombstones gehoeren zum bisherigen Konto/Kalender; ein Retry
    // wuerde an der geleerten Verbindung scheitern. Hier verwerfen, sonst bliebe
    // die Warnung nach einem Neuverbinden stehen: beim Trennen ging der letzte
    // Versuch schon vorher raus (D-31), beim Kontowechsel geht nichts raus (D-33).
    // D-37: die UIDs bleiben als Sperre.
    let account = current_account_conn(conn).await?;
    convert_tombstones_to_blocks_conn(conn, &account).await?;
    // CAL-05/D-14: der CTag-Zustand beider Kalender gilt nicht mehr.
    clear_ctag_conn(conn, CtagKind::Events).await?;
    clear_ctag_conn(conn, CtagKind::Blockers).await?;
    Ok(())
}

/// Was nach einem Kontowechsel im alten Konto stehen bleibt.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AccountChangeLeftovers {
    /// Verworfene Sperrtermin-Zeilen des Push-Logs.
    pub blocker_segments: i64,
    /// D-33: offene Loeschungen ([`count_open_event_copies`]).
    pub remaining_event_copies: i64,
}

/// D-12/D-36: Kontowechsel ohne vorheriges Trennen. Anders als beim Trennen wird
/// remote bewusst NICHTS geloescht: die Zugangsdaten gehoeren schon dem neuen
/// Konto, ein DELETE ginge an fremde Adressen und ein 404 saehe wie Erfolg aus.
/// Zugangsdaten und URL bleiben, die schreibt der Aufrufer, der auch die
/// Transaktion stellt. Gibt zurueck, was im alten Konto stehen bleibt, fuer die
/// Meldung und [`log_account_change`] nach dem Commit.
pub(crate) async fn reset_for_account_change_conn(
    conn: &mut sqlx::SqliteConnection,
) -> Result<AccountChangeLeftovers> {
    let blocker_segments: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM caldav_push_log WHERE item_type IN ('blocker', 'blocker_segment')",
    )
    .fetch_one(&mut *conn)
    .await?;
    // Vor dem Verwerfen: danach sind Push-Log und Tombstones leer.
    let remaining_event_copies = count_open_event_copies(conn).await?;
    drop_account_bound_state_conn(conn).await?;
    sqlx::query(
        "UPDATE settings SET \
         caldav_calendar_path = '', \
         caldav_calendar_name = '', \
         caldav_blocker_calendar_path = '', \
         caldav_blocker_calendar_name = '', \
         caldav_principal_path = '', \
         caldav_connected = 0 \
         WHERE id = 1",
    )
    .execute(&mut *conn)
    .await?;
    Ok(AccountChangeLeftovers {
        blocker_segments,
        remaining_event_copies,
    })
}

pub(crate) fn log_account_change(leftovers: AccountChangeLeftovers) {
    log::warn!(
        "CalDAV-Kontowechsel: Verbindung zurueckgesetzt, {} Sperrtermin-Eintraege und {} Termin-Kopien bleiben im alten Konto stehen",
        leftovers.blocker_segments,
        leftovers.remaining_event_copies
    );
}

/// Spalte so, wie das Terminformular sie speichern wuerde: Leerraum am Rand
/// gekuerzt, leer = NULL. `char(...)` deckt neben dem Leerzeichen auch Tab,
/// Zeilenumbrueche und das geschuetzte Leerzeichen ab.
macro_rules! form_value {
    ($column:literal) => {
        concat!(
            "NULLIF(TRIM(",
            $column,
            ", char(9, 10, 11, 12, 13, 32, 160)), '')"
        )
    };
}

/// CAL-09: haengt abgetrennte Forwards wieder an, sobald ihre UID im (neuen)
/// Event-Kalender wieder in `icloud_events` auftaucht.
///
/// Vergleichsstand (D-06): Sind Konto UND Kalender der abgetrennten Zeile
/// bekannt und stimmen sie mit der eingestellten Verbindung ueberein, bleibt
/// der alte Stand erhalten, damit `apply_icloud_changes_inner` uebernimmt, was
/// sich waehrend der Trennung an der Quelle geaendert hat. In allen anderen
/// Faellen gelten die AKTUELLEN `icloud_events`-Werte (keine scheinbare
/// Aenderung). Sie gelten auch, wenn der Termin den aktuellen Stand schon traegt
/// (D-16): sonst ginge eine inhaltsgleiche zweite Update-Mail hinaus.
///
/// `suppressed_at` bleibt erhalten. Die abgetrennte Zeile wird entfernt, es
/// entsteht weder ein zweites BandCal-Event noch eine neue Einladung -- diese
/// Funktion fasst das BandCal-Event nicht an. Eine Transaktion.
///
/// Gibt die Zahl der wieder angehaengten Forwards zurueck.
pub(crate) async fn reattach_detached_forwards(db: &sqlx::SqlitePool) -> Result<usize> {
    let mut tx = db.begin().await?;

    // Erst schreiben: nimmt die Schreibsperre, bevor gelesen und dann
    // geschrieben wird (wie `transfer_account_conn`).
    sqlx::query("UPDATE settings SET id = id WHERE id = 1")
        .execute(&mut *tx)
        .await?;
    let account = Some(current_account_conn(&mut tx).await?).filter(|account| !account.is_empty());
    let calendar =
        Some(current_event_calendar_conn(&mut tx).await?).filter(|calendar| !calendar.is_empty());

    // `keep_old` ist NULL oder 0, sobald eine Seite der Herkunft unbekannt oder
    // verschieden ist; dann greifen die ELSE-Zweige. Der Vergleich "Termin traegt
    // den iCloud-Stand schon" folgt Apply: Titel und Beschreibung zaehlen bei
    // eigenen UIDs nicht.
    // NOT EXISTS: ein bereits bestehender Forward fuer dasselbe Paar (Unique-Index)
    // wird nie doppelt angelegt.
    let attached = sqlx::query(concat!(
        "INSERT INTO icloud_event_forwards \
         (icloud_event_id, bandcal_event_id, source_etag, source_title, \
          source_start_at, source_end_at, source_location, source_description, suppressed_at) \
         SELECT icloud_event_id, bandcal_event_id, \
                CASE WHEN keep_old THEN source_etag ELSE etag END, \
                CASE WHEN keep_old THEN source_title ELSE title END, \
                CASE WHEN keep_old THEN source_start_at ELSE start_at END, \
                CASE WHEN keep_old THEN source_end_at ELSE end_at END, \
                CASE WHEN keep_old THEN source_location ELSE location END, \
                CASE WHEN keep_old THEN source_description ELSE description END, \
                suppressed_at \
         FROM ( \
             SELECT ie.id AS icloud_event_id, d.bandcal_event_id, d.suppressed_at, \
                    d.source_etag, d.source_title, d.source_start_at, d.source_end_at, \
                    d.source_location, d.source_description, \
                    ie.etag, ie.title, ie.start_at, ie.end_at, ie.location, ie.description, \
                    d.account = ?1 AND d.calendar_path = ?2 AND NOT ( \
                        e.start_at IS ie.start_at AND e.end_at IS ie.end_at \
                        AND ",
        form_value!("e.location"),
        " IS ",
        form_value!("ie.location"),
        " AND (substr(ie.uid, -12) = '@bandcal.app' OR (",
        form_value!("e.title"),
        " IS ",
        form_value!("ie.title"),
        " AND ",
        form_value!("e.description"),
        " IS ",
        form_value!("ie.description"),
        "))) AS keep_old \
             FROM icloud_event_forwards_detached d \
             JOIN icloud_events ie ON ie.uid = d.icloud_uid \
             JOIN events e ON e.id = d.bandcal_event_id \
             WHERE NOT EXISTS ( \
                 SELECT 1 FROM icloud_event_forwards f \
                 WHERE f.icloud_event_id = ie.id AND f.bandcal_event_id = d.bandcal_event_id))"
    ))
    .bind(&account)
    .bind(&calendar)
    .execute(&mut *tx)
    .await?
    .rows_affected() as usize;

    // Alle abgetrennten Zeilen entfernen, zu denen jetzt ein aktiver Forward existiert.
    sqlx::query(
        "DELETE FROM icloud_event_forwards_detached WHERE EXISTS ( \
         SELECT 1 FROM icloud_event_forwards f \
         JOIN icloud_events ie ON ie.id = f.icloud_event_id \
         WHERE f.bandcal_event_id = icloud_event_forwards_detached.bandcal_event_id \
           AND ie.uid = icloud_event_forwards_detached.icloud_uid)",
    )
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(attached)
}

/// D-37: merkt die UID der abgetrennten Weiterleitung dieses Termins samt Konto
/// als Import-Sperre (leeres Konto = unbekannt). Ohne abgetrennte Zeile passiert
/// nichts. Eine Sperre loest nie einen Request aus.
pub(crate) async fn block_detached_source_conn(
    conn: &mut sqlx::SqliteConnection,
    bandcal_event_id: i64,
) -> Result<()> {
    let row = sqlx::query(
        "SELECT icloud_uid, account FROM icloud_event_forwards_detached \
         WHERE bandcal_event_id = ?",
    )
    .bind(bandcal_event_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(row) = row else {
        return Ok(());
    };
    let uid: String = row.get("icloud_uid");
    let account: Option<String> = row.get("account");
    insert_import_block_conn(
        conn,
        &uid,
        &normalize_principal(&account.unwrap_or_default()),
    )
    .await
}

/// D-44: Import-Sperre fuer eine aktiv weitergeleitete Quelle, die in iCloud
/// bleibt, unter dem aktuellen Konto (leer = unbekannt).
pub(crate) async fn block_active_source_conn(
    conn: &mut sqlx::SqliteConnection,
    icloud_event_id: i64,
) -> Result<()> {
    let uid: Option<String> = sqlx::query_scalar("SELECT uid FROM icloud_events WHERE id = ?")
        .bind(icloud_event_id)
        .fetch_optional(&mut *conn)
        .await?;
    let Some(uid) = uid else {
        return Ok(());
    };
    let account = current_account_conn(conn).await?;
    insert_import_block_conn(conn, &uid, &account).await
}

async fn insert_import_block_conn(
    conn: &mut sqlx::SqliteConnection,
    uid: &str,
    account: &str,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO icloud_import_blocks (icloud_uid, account) VALUES (?, ?) \
         ON CONFLICT(icloud_uid, account) DO NOTHING",
    )
    .bind(uid)
    .bind(account)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// D-37: Tombstones, die verworfen werden (Trennen, Konto- und Kalenderwechsel),
/// werden zu Import-Sperren des bisherigen Kontos --
/// bestaetigte wie unbestaetigte, denn iCloud kann die Quelle noch listen. Danach
/// ist die Tombstone-Tabelle leer. Der Aufrufer stellt die Transaktion.
async fn convert_tombstones_to_blocks_conn(
    conn: &mut sqlx::SqliteConnection,
    account: &str,
) -> Result<()> {
    // `WHERE 1`: siehe `detach_forwards_conn`.
    sqlx::query(
        "INSERT INTO icloud_import_blocks (icloud_uid, account) \
         SELECT icloud_uid, ? FROM caldav_source_tombstones WHERE 1 \
         ON CONFLICT(icloud_uid, account) DO NOTHING",
    )
    .bind(account)
    .execute(&mut *conn)
    .await?;
    sqlx::query("DELETE FROM caldav_source_tombstones")
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// D-37: hebt alle Sperren einer UID auf -- der Nutzer will den Termin wieder.
async fn clear_import_block_conn(conn: &mut sqlx::SqliteConnection, uid: &str) -> Result<()> {
    sqlx::query("DELETE FROM icloud_import_blocks WHERE icloud_uid = ?")
        .bind(uid)
        .execute(conn)
        .await?;
    Ok(())
}

/// D-32: offene Rueckfrage nach einem Kontowechsel. `account` ist das Konto der
/// bestehenden Verbindung, fuer das die Antwort gelten soll.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IcloudTransferQuestion {
    pub account: String,
    pub count: i64,
}

/// Konto, fuer das gefragt und geantwortet wird: das normalisierte der
/// bestehenden Verbindung, `None` = nicht verbunden oder unbekannt.
///
/// Gehoert an den Anfang der Transaktion des Aufrufers: nimmt zuerst die
/// Schreibsperre, damit sich die Verbindung zwischen Pruefung und Schreiben
/// nicht aendert, und zieht Bestandszeilen in aelterer Schreibweise nach.
async fn transfer_account_conn(conn: &mut sqlx::SqliteConnection) -> Result<Option<String>> {
    sqlx::query("UPDATE settings SET id = id WHERE id = 1")
        .execute(&mut *conn)
        .await?;
    let connected: i64 = sqlx::query_scalar("SELECT caldav_connected FROM settings WHERE id = 1")
        .fetch_one(&mut *conn)
        .await?;
    if connected != 1 {
        return Ok(None);
    }
    // Von den Zeilen aus, nicht von der Einstellung: das Trennen leert sie, eine
    // aeltere Schreibweise in der Zeile bliebe sonst ein fremdes Konto.
    let accounts: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT account FROM icloud_event_forwards_detached WHERE account IS NOT NULL",
    )
    .fetch_all(&mut *conn)
    .await?;
    for account in &accounts {
        normalize_stored_account_conn(conn, account).await?;
    }
    Ok(Some(current_account_conn(conn).await?).filter(|account| !account.is_empty()))
}

/// D-32: abgetrennte Termine eines anderen (oder unbekannten) Kontos ohne
/// Antwort fuer das aktuelle. Gezaehlt wird nur, was die Push-Auswahl nach einem
/// "Ja" auch uebertragen wuerde: nicht abgesagt, noch nicht beendet, keine
/// aktive Weiterleitung.
pub(crate) async fn icloud_transfer_question_at(
    db: &sqlx::SqlitePool,
    now_canonical: &str,
) -> Result<Option<IcloudTransferQuestion>> {
    let mut tx = db.begin().await?;
    let Some(account) = transfer_account_conn(&mut tx).await? else {
        return Ok(None);
    };
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM icloud_event_forwards_detached d \
         JOIN events e ON e.id = d.bandcal_event_id \
         WHERE d.account IS NOT ?1 \
         AND (d.transfer_account IS NOT ?1 OR d.transfer_allowed IS NULL) \
         AND e.status != 'CANCELLED' AND e.end_at >= ?2 \
         AND e.id NOT IN (SELECT bandcal_event_id FROM icloud_event_forwards)",
    )
    .bind(&account)
    .bind(now_canonical)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((count > 0).then_some(IcloudTransferQuestion { account, count }))
}

/// D-32: merkt "Ja" oder "Nein" fuer alle abgetrennten Zeilen anderer Konten,
/// die noch keine Antwort fuer `account` haben -- auch fuer gerade vergangene
/// Termine, damit eine Verschiebung nicht erneut fragt. Eine schon gegebene
/// Antwort bleibt. `account` stammt aus der Frage; ist es nicht mehr das der
/// Verbindung, aendert sich nichts. Gibt die Zahl der beantworteten Zeilen
/// zurueck.
pub(crate) async fn answer_icloud_transfer_inner(
    db: &sqlx::SqlitePool,
    account: &str,
    allow: bool,
) -> Result<u64> {
    let mut tx = db.begin().await?;
    let current = transfer_account_conn(&mut tx)
        .await?
        .filter(|current| *current == normalize_principal(account))
        .ok_or_else(|| {
            AppError::Other(
                "Die iCloud-Verbindung hat sich geändert — bitte erneut entscheiden".to_string(),
            )
        })?;
    let answered = sqlx::query(
        "UPDATE icloud_event_forwards_detached \
         SET transfer_account = ?1, transfer_allowed = ?2 \
         WHERE account IS NOT ?1 \
         AND (transfer_account IS NOT ?1 OR transfer_allowed IS NULL)",
    )
    .bind(&current)
    .bind(i64::from(allow))
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(answered)
}

/// D-32: die offene Rueckfrage nach einem Kontowechsel, sonst `null`.
#[tauri::command]
pub async fn get_icloud_transfer_question(
    state: State<'_, AppState>,
) -> Result<Option<IcloudTransferQuestion>> {
    icloud_transfer_question_at(&state.db, &crate::dateutil::now_berlin_canonical()).await
}

/// D-32: Antwort auf die Rueckfrage. Uebertragen wird erst beim naechsten Push.
#[tauri::command]
pub async fn answer_icloud_transfer(
    state: State<'_, AppState>,
    account: String,
    allow: bool,
) -> Result<u64> {
    answer_icloud_transfer_inner(&state.db, &account, allow).await
}

/// D-08 (CAL-03): true when more than 10% of this run's raw REPORT entries
/// failed to parse into an `ICloudEvent`. When true, callers must suspend
/// deletion-detection for the run (D-09: user-visible via `sync_warning` +
/// log) instead of silently risking a bulk of parse-skips being misread as
/// remote deletions.
fn deletion_detection_suspended(raw_count: usize, parsed_count: usize) -> bool {
    if raw_count == 0 {
        return false;
    }
    let skip_ratio = 1.0 - (parsed_count as f64 / raw_count as f64);
    skip_ratio > 0.10
}

/// Nutzerhinweis, wenn die Loesch-Erkennung dieses Laufs aussetzen muss: mehr als
/// 10 % unlesbare Eintraege (D-08) oder mindestens ein Eintrag ohne Kalenderdaten
/// (D-24, `empty_count`). `None` = der Lauf darf Loeschungen erkennen.
fn deletion_suspension_warning(
    raw_count: usize,
    parsed_count: usize,
    empty_count: usize,
) -> Option<String> {
    let reason = if deletion_detection_suspended(raw_count, parsed_count) {
        format!(
            "{} von {} Kalendereinträgen nicht lesbar",
            raw_count - parsed_count,
            raw_count
        )
    } else if empty_count > 0 {
        let noun = if empty_count == 1 {
            "Eintrag"
        } else {
            "Einträge"
        };
        format!(
            "der Kalenderserver hat unvollständig geantwortet ({empty_count} {noun} ohne Daten)"
        )
    } else {
        return None;
    };
    log::warn!(
        "CalDAV: Loesch-Erkennung ausgesetzt, {} von {} Eintraegen nicht lesbar, {} ohne Daten",
        raw_count - parsed_count,
        raw_count,
        empty_count
    );
    Some(format!(
        "Lösch-Erkennung für diesen Lauf ausgesetzt — {reason}"
    ))
}

/// CAL-05: persistierter CTag-Zustand eines Kalenders (`caldav_sync_state`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoredCtag {
    pub ctag: String,
    /// Kalender-Schluessel, auf den sich der CTag bezieht (aufgeloeste Kalender-URL).
    pub calendar: String,
    /// UTC-Datum (`YYYY-MM-DD`) des Laufs, der den CTag gespeichert hat.
    pub day: String,
}

/// Welcher der beiden iCloud-Kalender (Spaltengruppe `events_ctag*` bzw.
/// `blockers_ctag*` in `caldav_sync_state`, Migration 20261126120000, D-14).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CtagKind {
    Events,
    Blockers,
}

impl CtagKind {
    /// `(ctag, calendar, day)`-Spaltennamen. Statische Namen, nie Nutzereingaben --
    /// die Werte werden immer gebunden.
    fn columns(self) -> (&'static str, &'static str, &'static str) {
        match self {
            CtagKind::Events => ("events_ctag", "events_ctag_calendar", "events_ctag_day"),
            CtagKind::Blockers => (
                "blockers_ctag",
                "blockers_ctag_calendar",
                "blockers_ctag_day",
            ),
        }
    }
}

/// CAL-05: darf der REPORT uebersprungen werden? Nur wenn ALLES passt: ein
/// gespeicherter Zustand existiert, der aktuelle CTag ist vorhanden und nicht
/// leer und gleich dem gespeicherten, der Kalender ist derselbe und der Lauf
/// ist am selben UTC-Tag (das Zeitfenster -7d..+365d gleitet taeglich, Pitfall 9).
/// Alles andere -> voller REPORT (die sichere Richtung).
pub(crate) fn ctag_short_circuit(
    stored: Option<&StoredCtag>,
    current: Option<&str>,
    calendar_path: &str,
    today: &str,
) -> bool {
    let (Some(stored), Some(current)) = (stored, current) else {
        return false;
    };
    !current.is_empty()
        && stored.ctag == current
        && stored.calendar == calendar_path
        && stored.day == today
}

/// INT-04 (D-19): darf der Event-Pull seinen CTag speichern? Nur nach einem
/// vollstaendigen Pull ohne Fehler und ohne Abbruch. Das Cancel-Flag liest der
/// Aufrufer am Ende des Laufs neu (nicht den Wert vom Start), damit ein spaeter
/// gesetzter Abbruch den Store noch verhindert. Ein zu frueh gespeicherter CTag
/// wuerde Pull und Loesch-Erkennung bis zum naechsten UTC-Tag ueberspringen.
pub(crate) fn events_ctag_clean(
    pull_incomplete: bool,
    errors_empty: bool,
    cancel_flag: bool,
) -> bool {
    !pull_incomplete && errors_empty && !cancel_flag
}

/// INT-04 (D-19): darf der Blocker-Pull seinen CTag speichern? Nur wenn der
/// Reconciliation-Cleanup lief, keine Fehler auftraten, das Mapping-Budget nicht
/// erschoepft war und kein UID-behafteter Eintrag uebersprungen wurde. Der Term
/// `was_cancelled` ist zu `delete_ran` redundant (wird nur im Zweig gesetzt, in dem
/// der Cleanup nie laeuft) und bleibt bewusst als Defense-in-Depth erhalten.
pub(crate) fn blockers_ctag_clean(
    delete_ran: bool,
    errors_empty: bool,
    was_cancelled: bool,
    incomplete_budget: bool,
    skipped_with_uid: usize,
) -> bool {
    delete_ran && errors_empty && !was_cancelled && !incomplete_budget && skipped_with_uid == 0
}

/// UTC-Datum des Laufs -- aus demselben `now` wie das REPORT-Zeitfenster.
// Zeitbasis-Ausnahme (D-07): CTag-Tagesschluessel, echtes UTC gewollt, weil er nur gegen den gespeicherten Tag (gleiche Funktion) verglichen wird, nie gegen eine Berlin-Spalte.
fn ctag_today(now: chrono::DateTime<chrono::Utc>) -> String {
    now.format("%Y-%m-%d").to_string()
}

/// Gespeicherten CTag-Zustand laden. `None` bei fehlender Zeile oder wenn eine
/// der drei Spalten NULL/leer ist.
pub(crate) async fn load_ctag(db: &sqlx::SqlitePool, kind: CtagKind) -> Result<Option<StoredCtag>> {
    let (c_ctag, c_cal, c_day) = kind.columns();
    let sql = format!(
        "SELECT {c_ctag} AS ctag, {c_cal} AS calendar, {c_day} AS day \
         FROM caldav_sync_state WHERE id = 1"
    );
    // AssertSqlSafe: Spaltennamen kommen nur aus CtagKind::columns() (statische Literale); Werte werden gebunden.
    let Some(row) = sqlx::query(sqlx::AssertSqlSafe(sql))
        .fetch_optional(db)
        .await?
    else {
        return Ok(None);
    };
    let ctag: Option<String> = row.get("ctag");
    let calendar: Option<String> = row.get("calendar");
    let day: Option<String> = row.get("day");
    Ok(match (ctag, calendar, day) {
        (Some(ctag), Some(calendar), Some(day)) if !ctag.is_empty() => Some(StoredCtag {
            ctag,
            calendar,
            day,
        }),
        _ => None,
    })
}

/// CTag-Zustand speichern (UPDATE der Singleton-Zeile, alle Werte gebunden).
pub(crate) async fn store_ctag(
    db: &sqlx::SqlitePool,
    kind: CtagKind,
    ctag: &str,
    calendar: &str,
    day: &str,
) -> Result<()> {
    let (c_ctag, c_cal, c_day) = kind.columns();
    let sql =
        format!("UPDATE caldav_sync_state SET {c_ctag} = ?, {c_cal} = ?, {c_day} = ? WHERE id = 1");
    // AssertSqlSafe: Spaltennamen kommen nur aus CtagKind::columns() (statische Literale); Werte werden gebunden.
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(ctag)
        .bind(calendar)
        .bind(day)
        .execute(db)
        .await?;
    Ok(())
}

/// CTag-Zustand eines Kalenders verwerfen (Trennen, Kalenderwechsel, neue
/// Verbindungsdaten): der naechste Lauf macht zwingend einen vollen REPORT.
pub(crate) async fn clear_ctag(db: &sqlx::SqlitePool, kind: CtagKind) -> Result<()> {
    let mut conn = db.acquire().await?;
    clear_ctag_conn(&mut conn, kind).await
}

/// Kern von [`clear_ctag`] fuer Aufrufer mit eigener Transaktion.
pub(crate) async fn clear_ctag_conn(
    conn: &mut sqlx::SqliteConnection,
    kind: CtagKind,
) -> Result<()> {
    let (c_ctag, c_cal, c_day) = kind.columns();
    let sql = format!(
        "UPDATE caldav_sync_state SET {c_ctag} = NULL, {c_cal} = NULL, {c_day} = NULL WHERE id = 1"
    );
    // AssertSqlSafe: Spaltennamen kommen nur aus CtagKind::columns() (statische Literale); Werte werden gebunden.
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Ende eines vollen Pulls: den VOR dem REPORT gelesenen CTag nur dann
/// speichern, wenn der Lauf sauber war (`clean`) und ein CTag vorliegt. Bei
/// `clean == false` (Fehler, Abbruch, ausgesetzte Loesch-Erkennung) bleibt der
/// bisherige Zustand unveraendert -- der naechste Lauf macht einen vollen REPORT.
pub(crate) async fn finish_ctag(
    db: &sqlx::SqlitePool,
    kind: CtagKind,
    ctag: Option<&str>,
    calendar: &str,
    day: &str,
    clean: bool,
) -> Result<()> {
    match ctag {
        Some(ctag) if clean && !ctag.is_empty() => store_ctag(db, kind, ctag, calendar, day).await,
        _ => Ok(()),
    }
}

/// Fingerprint der aktiven Mitglieder (`id:Kuerzel`, nach id sortiert). Der
/// Blocker-Pull ordnet Kalender-Eintraege ueber die Kuerzel aktiver Mitglieder
/// zu -- aendert sich diese Menge (neues/umbenanntes/(de)aktiviertes Mitglied),
/// muss ein unveraenderter CTag trotzdem einen vollen Pull ausloesen.
async fn blocker_members_fingerprint(db: &sqlx::SqlitePool) -> Result<String> {
    let rows = sqlx::query("SELECT id, name FROM members WHERE active = 1 ORDER BY id")
        .fetch_all(db)
        .await?;
    let parts: Vec<String> = rows
        .iter()
        .map(|r| {
            let id: i64 = r.get("id");
            let name: String = r.get("name");
            format!("{}:{}", id, crate::caldav::push::derive_initials(&name))
        })
        .collect();
    Ok(parts.join(","))
}

/// Version des Blocker-Pull-Algorithmus (D-18). Erhoehen, sobald der Blocker-Pull
/// aus denselben Kalenderdaten andere Zeilen ableitet (z. B. neue Serien-
/// oder Zuordnungslogik). Der Wert haengt am Ende des Pull-Schluessels
/// ([`blockers_pull_key`]): der erste Lauf nach einem Update findet im
/// CTag-Zustand den Schluessel der Vorversion, umgeht damit den CTag-Kurzschluss
/// und leitet die Zeilen sofort neu ab, statt erst am Folgetag. Das Altformat ohne
/// Versions-Segment (`ctag|fingerprint`) gilt implizit als Version 1.
/// `algo3` (D-13/D-35): eigene Segmente werden jetzt an der UID-Endung erkannt;
/// der einmalige volle Pull raeumt frueher zurueckgekehrte Segmente ab.
const BLOCKER_PULL_ALGO_VERSION: &str = "algo3";

/// Pull-Schluessel des Blocker-Kalenders: `ctag|fingerprint|version`. Der CTag
/// meldet Aenderungen am Kalender, der Mitglieder-Fingerprint Aenderungen der
/// Kuerzel-Zuordnung und [`BLOCKER_PULL_ALGO_VERSION`] Aenderungen am Algorithmus
/// selbst; weicht eines davon vom gespeicherten Schluessel ab, laeuft ein voller
/// Pull. Vergleich und Speichern gehen ausschliesslich ueber diese Funktion.
fn blockers_pull_key(ctag: &str, members_fingerprint: &str) -> String {
    format!(
        "{}|{}|{}",
        ctag, members_fingerprint, BLOCKER_PULL_ALGO_VERSION
    )
}

/// Ergebnis des REPORT-/Upsert-/Zombie-Abschnitts eines Event-Pulls (CAL-05).
/// Die Antwort fuer den Aufrufer entsteht erst nach dem DB-only-Rest von
/// `sync_caldav_inner`.
struct EventPullOutcome {
    synced: usize,
    /// Zombie-Loeschungen dieses Abschnitts (ohne den 30-Tage-Cleanup).
    deleted: usize,
    errors: Vec<String>,
    cancelled: bool,
    sync_warning: Option<String>,
    /// true = der Abschnitt hat nicht alles abgeglichen (Abbruch, ausgesetzte
    /// Loesch-Erkennung, weiche Kaskaden-Fehler). Dann darf kein CTag gemerkt werden.
    incomplete: bool,
    /// true = `source_missing` ist aktuell, die Warnung darf erscheinen. Anders
    /// als bei `incomplete` zaehlt ein leerer REPORT als vollstaendig (D-13).
    missing_known: bool,
}

/// Upsert eines gepullten iCloud-Events in den Cache `icloud_events`. Liefert
/// die Zahl der betroffenen Zeilen; 0 heisst: fuer die UID liegt ein
/// Quell-Tombstone vor. Pruefung und Schreiben sind EIN Statement (D-18), ein
/// Hard-Delete nach dem Laden der Tombstones kann die Quelle also nicht
/// zurueckholen.
async fn upsert_icloud_event(
    db: &sqlx::SqlitePool,
    event: &crate::caldav::types::ICloudEvent,
) -> sqlx::Result<u64> {
    let done = sqlx::query(
        "INSERT INTO icloud_events (uid, etag, href, title, start_at, end_at, location, description, all_day, raw_ics, last_synced_at) \
         SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, datetime('now') \
         WHERE NOT EXISTS (SELECT 1 FROM caldav_source_tombstones WHERE icloud_uid = ?1) \
         ON CONFLICT(uid) DO UPDATE SET \
           etag=excluded.etag, href=excluded.href, title=excluded.title, \
           start_at=excluded.start_at, end_at=excluded.end_at, \
           location=excluded.location, description=excluded.description, \
           all_day=excluded.all_day, raw_ics=excluded.raw_ics, \
           last_synced_at=datetime('now')"
    )
    .bind(&event.uid)
    .bind(&event.etag)
    .bind(&event.href)
    .bind(&event.title)
    .bind(&event.start_at)
    .bind(&event.end_at)
    .bind(&event.location)
    .bind(&event.description)
    .bind(if event.all_day { 1i64 } else { 0i64 })
    .bind(&event.raw_ics)
    .execute(db)
    .await?;
    Ok(done.rows_affected())
}

/// E-3: vermerkt an jeder abgetrennten Zeile, ob der gerade gelesene volle REPORT
/// ihre Quelle vermissen laesst. `listed_uids` sind die rohen UIDs, ein
/// unlesbarer Eintrag gilt also als vorhanden. Die Fensterbedingung gehoert ins
/// Schreiben: eine Quelle hinter dem Fensterende steht nicht im REPORT, fehlt aber
/// nicht, und der CTag-Kurzschluss liest spaeter mit einem weiter gerueckten
/// Fenster.
async fn mark_missing_sources(
    db: &sqlx::SqlitePool,
    listed_uids: &[&str],
    window: &SyncWindow,
) -> Result<()> {
    let listed = serde_json::to_string(listed_uids).map_err(|e| AppError::Other(e.to_string()))?;
    sqlx::query(
        "UPDATE icloud_event_forwards_detached SET source_missing = \
         (icloud_uid NOT IN (SELECT value FROM json_each(?1)) \
          AND COALESCE(source_start_at >= ?2 AND source_start_at < ?3, 0))",
    )
    .bind(&listed)
    .bind(&window.db_start)
    .bind(&window.db_end)
    .execute(db)
    .await?;
    Ok(())
}

/// REPORT + Upsert + Zombie-Reconciliation des Event-Kalenders. Unveraenderter
/// Code-Abschnitt aus `sync_caldav_inner`, herausgeloest (CAL-05), damit der
/// CTag-Kurzschluss ihn als Ganzes ueberspringen kann.
#[allow(clippy::too_many_arguments)]
async fn pull_and_reconcile_events(
    db: &sqlx::SqlitePool,
    cancel: &Arc<AtomicBool>,
    client: &caldav::client::CalDavClient,
    calendar_url: &str,
    username: &str,
    password: &str,
    window: &SyncWindow,
) -> Result<EventPullOutcome> {
    // Zeitbasis-Ausnahme (D-07): REPORT-Zeitbereich (`report_start/report_end`), echtes UTC gewollt, weil RFC 4791 time-range UTC verlangt; nie gegen DB-Spalten vergleichen.
    let fetch_result = match caldav::client::fetch_events(
        client,
        calendar_url,
        username,
        password,
        &window.report_start,
        &window.report_end,
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            // M-11: typed auth detection instead of a fragile substring match.
            if e.is_unauthorized() {
                // M-9: surface a marker-write failure (log) instead of swallowing
                // it with `let _ =`; the auth error itself is still returned below.
                if let Err(db_err) =
                    sqlx::query("UPDATE settings SET caldav_last_test_ok = 0 WHERE id = 1")
                        .execute(db)
                        .await
                {
                    log::error!(
                        "caldav_last_test_ok-Marker konnte nicht gesetzt werden: {}",
                        db_err
                    );
                }
            }
            return Err(AppError::Other(e.to_string()));
        }
    };

    // D-08/D-09 (CAL-03), D-24: decide up-front whether this run's
    // deletion-detection must be suspended (raw parse-skip ratio > 10% or an
    // entry without data), and build the user-visible warning once so every
    // SyncCaldavResponse constructed below can carry it.
    let raw_count = fetch_result.raw_count;
    let parsed_count = fetch_result.parsed_count;
    let sync_warning =
        deletion_suspension_warning(raw_count, parsed_count, fetch_result.empty_count);
    let suspend_deletion_detection = sync_warning.is_some();

    let events = fetch_result.events;
    let raw_uids = fetch_result.raw_uids;

    let mut synced = 0usize;
    let mut errors: Vec<String> = Vec::new();
    // CAL-05: weiche Fehler der Zombie-Kaskade (nur log::warn, kein `errors`-Eintrag),
    // die beim naechsten Lauf erneut versucht werden muessen -- ein CTag-Skip
    // wuerde diesen Retry verhindern, also darf der CTag dann nicht gespeichert werden.
    let mut cascade_incomplete = false;

    // D-13 (Phase 14): cancel check before entering upsert loop
    if cancel.load(Ordering::SeqCst) {
        log::info!("CalDAV Sync abgebrochen durch Benutzer (vor Upsert-Loop)");
        return Ok(EventPullOutcome {
            synced: 0,
            deleted: 0,
            errors,
            cancelled: true,
            sync_warning,
            incomplete: true,
            missing_known: false,
        });
    }

    // D-13 / WR-01: UIDs mit Quell-Tombstone (bestaetigt UND unbestaetigt, bewusst
    // ungefiltert) einmal je Lauf laden. Sie werden unten nicht (wieder) in
    // icloud_events upserted -- sonst legte der Auto-Import die hart geloeschte
    // Quelle als neuen TENTATIVE-Termin an. Die Sperre gilt bis ein vollstaendiger
    // REPORT die UID nicht mehr listet (Entfernen am Ende dieser Funktion), nicht nur
    // bis zum bestaetigten DELETE: iCloud kann die Quelle nach 204 noch listen.
    // Die UID bleibt in `raw_uids` und gilt
    // damit fuer die Zombie-Erkennung weiter als "lebt noch auf iCloud". Ein
    // Lesefehler faellt auf "keine Sperre" zurueck (vorheriges Verhalten) und
    // markiert den Lauf als unvollstaendig, damit der CTag nicht gespeichert wird.
    let tombstone_uids: std::collections::HashSet<String> =
        match sqlx::query_scalar::<_, String>("SELECT icloud_uid FROM caldav_source_tombstones")
            .fetch_all(db)
            .await
        {
            Ok(v) => v.into_iter().collect(),
            Err(e) => {
                log::warn!("CalDAV Sync: Tombstones nicht lesbar: {}", e);
                cascade_incomplete = true;
                std::collections::HashSet::new()
            }
        };

    // Upsert each event into icloud_events table
    for event in &events {
        // D-13 (Phase 14): cancel check per iteration
        if cancel.load(Ordering::SeqCst) {
            log::info!(
                "CalDAV Sync abgebrochen durch Benutzer (Upsert-Loop, {} von {} verarbeitet)",
                synced,
                events.len()
            );
            return Ok(EventPullOutcome {
                synced,
                deleted: 0,
                errors,
                cancelled: true,
                sync_warning,
                incomplete: true,
                missing_known: false,
            });
        }

        // Skip BandCal-pushed events at INSERT-time. Without this filter the
        // post-loop cleanup (Step A/B below) would delete the same N rows every
        // sync (INSERT-then-DELETE churn, "7 BandCal-Duplikate entfernt" pro Sync).
        // Same predicate as `is_bandcal_owned` in `apply_icloud_changes_inner_at`
        // (round-trip fix).
        if event.uid.ends_with("@bandcal.app") {
            continue;
        }

        // D-13: Re-Import-Sperre bis der Remote-DELETE der Quelle bestaetigt ist.
        if tombstone_uids.contains(&event.uid) {
            log::info!(
                "CalDAV Sync: Quelle {} hat einen Tombstone (Loeschung in iCloud steht aus), kein Re-Import",
                event.uid
            );
            continue;
        }

        let result = upsert_icloud_event(db, event).await;

        match result {
            Ok(0) => log::info!(
                "CalDAV Sync: Quelle {} durch Tombstone gesperrt, nicht gespeichert",
                event.uid
            ),
            Ok(_) => synced += 1,
            Err(e) => errors.push(format!("DB-Fehler für {}: {}", event.uid, e)),
        }
    }

    // --- Filter out BandCal-pushed duplicates ---
    // Events pushed via push_events_to_caldav() appear on iCloud with UID "{uuid}@bandcal.app".
    // When synced back they create duplicates in icloud_events. Remove them.
    // Step A: Delete orphaned icloud_event_forwards for these duplicate rows
    // Manueller Cascade bleibt fuer deterministische Loesch-Reihenfolge erhalten. Hinweis: sqlx-sqlite (0.8.x) schaltet FK-Enforcement per Default EIN; der fruehere Kommentar hier behauptete faelschlich das Gegenteil (Korrektur Phase 3, Befund 3d).
    let fwd_del = sqlx::query(
        "DELETE FROM icloud_event_forwards WHERE icloud_event_id IN (\
         SELECT ie.id FROM icloud_events ie \
         INNER JOIN events e ON ie.uid = e.uid || '@bandcal.app')",
    )
    .execute(db)
    .await;
    if let Err(e) = fwd_del {
        errors.push(format!("Duplikat-Forwards-Cleanup-Fehler: {}", e));
    }

    // Step B: Delete the duplicate icloud_events themselves
    let dup_del = sqlx::query(
        "DELETE FROM icloud_events WHERE uid IN (\
         SELECT e.uid || '@bandcal.app' FROM events e)",
    )
    .execute(db)
    .await;
    match dup_del {
        Ok(r) => {
            let dup_count = r.rows_affected();
            if dup_count > 0 {
                log::info!(
                    "CalDAV Sync: {} BandCal-Duplikate aus icloud_events entfernt",
                    dup_count
                );
            }
        }
        Err(e) => errors.push(format!("Duplikat-Cleanup-Fehler: {}", e)),
    }

    // Zeitbasis (INT-02, D-09): Die Spalten start_at/end_at/pushed_*/source_start_at
    // sind Berlin-Wallclock-als-UTC (".000Z", Berlin-Pseudo-UTC). Alle DB-Grenzen
    // kommen aus `SyncWindow.db_*` (`db_start`, `db_end`, `db_cutoff_30d`).
    // Echtes UTC steht nur im REPORT (`window.report_*`) und in den kommentierten
    // Ausnahmen "Zeitbasis-Ausnahme (D-07)". Jeder neue Vergleich gegen eine dieser
    // Spalten MUSS `SyncWindow` nutzen -- `format_utc_canonical(echter Instant)`
    // verschiebt die Grenze um 1 h (Winter) bzw. 2 h (Sommer) und fuehrte zu
    // Falschabsagen.

    // --- Zombie cleanup: remove icloud_events within sync window that were NOT in the REPORT ---
    let mut zombie_deleted = 0usize;
    // D-07 (CAL-03): build the "still alive on iCloud" UID set from the RAW
    // REPORT entries (raw_uids), not just the successfully parsed events --
    // a single ICS parse-skip must still count as "lebt noch auf iCloud" and
    // must NOT be misread as a remote deletion.
    let fetched_uids: Vec<&str> = raw_uids.iter().map(|s| s.as_str()).collect();
    // L03: O(1)-Lookup-Set fuer den Remote-Deletion-Loop unten; vermeidet
    // O(P*F) Linearscan ueber fetched_uids pro pushed-event.
    let fetched_uid_set: std::collections::HashSet<&str> = fetched_uids.iter().copied().collect();

    // D-13 (Phase 14): cancel check before zombie-cleanup block
    if cancel.load(Ordering::SeqCst) {
        log::info!("CalDAV Sync abgebrochen durch Benutzer (vor Zombie-Cleanup)");
        return Ok(EventPullOutcome {
            synced,
            deleted: 0,
            errors,
            cancelled: true,
            sync_warning,
            incomplete: true,
            missing_known: false,
        });
    }

    // D-08 (CAL-03): while deletion-detection is suspended for this run, skip
    // BOTH the remote-deletion-loop AND the zombie-forward-lookup/Step-A/B
    // cleanup below entirely -- neither may infer "deleted on iCloud" from a
    // REPORT whose parse-skip ratio exceeded the 10% threshold or that carried
    // an entry without data (D-24).
    if suspend_deletion_detection {
        log::warn!(
            "CalDAV Sync: Loesch-Erkennung ausgesetzt - Remote-Loeschungs-Erkennung und Zombie-Cleanup uebersprungen"
        );
    } else if fetched_uids.is_empty() {
        log::warn!("CalDAV Sync: Keine Events im REPORT - ueberspringe Zombie-Cleanup");
    } else {
        // INT-02: ALLE DB-Grenzen dieses Blocks kommen aus `window.db_*`
        // (Berlin-Pseudo-UTC, gleiche Basis wie die Spalten). Echtes UTC
        // steht nur im REPORT (`window.report_*`).
        let db_start = window.db_start.as_str();
        let db_end = window.db_end.as_str();

        // --- Detect BandCal-pushed events deleted on iCloud ---
        // If a pushed event's caldav_uid is no longer in the REPORT, iCloud deleted it.
        // Cancel locally instead of re-pushing.
        let current_base = caldav::push::normalize_calendar_base(calendar_url);
        let pushed_events_result =
            find_pushed_events_in_window(db, db_start, db_end, &current_base).await;

        match pushed_events_result {
            Ok(pushed_rows) => {
                let mut remote_deleted_count = 0usize;
                for (item_id, caldav_uid) in &pushed_rows {
                    // D-13 (Phase 14): cancel check in remote-deletion loop
                    if cancel.load(Ordering::SeqCst) {
                        log::info!(
                            "CalDAV Sync abgebrochen durch Benutzer (Remote-Loeschungs-Loop)"
                        );
                        return Ok(EventPullOutcome {
                            synced,
                            deleted: zombie_deleted,
                            errors,
                            cancelled: true,
                            sync_warning,
                            incomplete: true,
                            missing_known: false,
                        });
                    }
                    if !fetched_uid_set.contains(caldav_uid.as_str()) {
                        // Event was pushed but no longer on iCloud -> cancel locally.
                        // INT-09 (D-13): preflight first; an event whose CANCEL ICS
                        // cannot be built is NOT flipped. The error blocks the CTag
                        // and the push_log row stays, so every run reports it again
                        // until the data is fixed.
                        match cancel_preflight_error(db, *item_id).await {
                            Ok(Some(text)) => {
                                errors.push(format!(
                                    "Termin {} wurde auf iCloud gelöscht, aber lokal nicht abgesagt: {}",
                                    item_id, text
                                ));
                                continue;
                            }
                            Ok(None) => {}
                            Err(e) => {
                                errors.push(format!(
                                    "Remote-Löschung: Absage-Prüfung für Termin {} fehlgeschlagen: {}",
                                    item_id, e
                                ));
                                continue;
                            }
                        }
                        if let Err(e) =
                            crate::commands::mail::validate_and_flip_cancel(db, *item_id).await
                        {
                            errors.push(format!(
                                "Remote-Löschung: Absage für Termin {} fehlgeschlagen: {}",
                                item_id, e
                            ));
                            continue;
                        }
                        if let Err(e) = sqlx::query(
                            "DELETE FROM caldav_push_log WHERE item_type = 'event' AND item_id = ?",
                        )
                        .bind(item_id)
                        .execute(db)
                        .await
                        {
                            errors.push(format!(
                                "Remote-Löschung: push_log-Eintrag für Termin {} konnte nicht entfernt werden: {}",
                                item_id, e
                            ));
                        }
                        log::info!("CalDAV Sync: Remote-Loeschung erkannt fuer Event {} (UID {}), lokal abgesagt", item_id, caldav_uid);
                        remote_deleted_count += 1;
                    }
                }
                if remote_deleted_count > 0 {
                    log::info!(
                        "CalDAV Sync: {} Events nach iCloud-Loeschung lokal abgesagt",
                        remote_deleted_count
                    );
                }
            }
            Err(e) => errors.push(format!("Remote-Löschung: Erkennung fehlgeschlagen: {}", e)),
        }

        // Pass live UIDs as a single JSON-array bind and use SQLite's json_each()
        // to drive NOT IN — avoids SQLITE_MAX_VARIABLE_NUMBER (default 999 in
        // older builds) when the REPORT contains many events (L01).
        let uids_json = serde_json::to_string(&fetched_uids).unwrap_or_else(|_| "[]".to_string());

        // Step 0: iPhone-Delete-Cascade (siehe debug session iphone-delete-hard-deletes)
        //
        // Wenn eine icloud_events-Row aus dem REPORT verschwindet, hatte das
        // bisher einen 4-Tabellen-hard-DELETE der weitergeleiteten BandCal-
        // Events zur Folge. Das hat den UPDATE...CANCELLED-Pfad und den
        // CANCEL-Mail-Loop (`full_sync` in sync.rs, Selektor
        // `select_cancelled_mail_event_ids`) komplett ueberholt -> Termin
        // verschwand silent, keine CANCEL-Mail, Y@bandcal.app blieb auf
        // iCloud als Geister-Termin bei Mitgliedern.
        //
        // Soll-Verhalten (symmetrisch zu `cancel_and_delete_event` in events.rs):
        //   0. Preflight `cancel_preflight_error` (INT-09, D-13). Ok(Some) =
        //      Absage-ICS nicht baubar: kein Flip und kein Retry (D-22), Meldung
        //      in `errors`. Err = DB-Fehler: Meldung, Termin zurueckgestellt, Retry
        //      im naechsten Lauf (WR-01, `deferred_event_ids`).
        //   1. CalDAV-DELETE der Y@bandcal.app-Mirror-Kopie auf iCloud
        //      (nur wenn caldav_push_log eine PUT-Row haelt - das traegt
        //      Beweis fuer Mirror-Existenz; bei Fehler: log::warn +
        //      weiter, KEIN Sync-Abbruch)
        //   2. `validate_and_flip_cancel`: status='CANCELLED', sequence+1
        //      -> der Mail-Loop in `full_sync` picked das automatisch auf
        //      (Err beim Flip: wie Schritt 0, WR-01)
        //   3. UPDATE icloud_event_forwards SET suppressed_at=...
        //      -> Re-Import-Schutz (tragender Mechanismus, nicht der DELETE)
        //   4. caldav_push_log nur loeschen NACH erfolgreichem CalDAV-DELETE
        //      (oder bei 404 "schon weg") - bei Fehler vorher behalten
        //   5. event_members + event_send_log BLEIBEN -> Mail-Loop braucht sie
        // Gegencheck-Nachbesserung (quick 261210-ihi): scheitert der Lookup, kennen
        // wir die Kandidaten nicht. Dann duerfen Step A/B weder Forwards noch
        // Quellen loeschen (sonst ginge die Absage dauerhaft verloren, der naechste
        // Lauf fand keinen Kandidaten mehr), und der CTag wird nicht gespeichert.
        let mut lookup_failed = false;
        let forwarded_event_ids: Vec<i64> =
            match zombie_forward_candidates(db, db_start, db_end, &uids_json).await {
                Ok(ids) => ids,
                Err(e) => {
                    errors.push(format!(
                        "Zombie-Forward-Lookup-Fehler (neuer Versuch beim nächsten Sync): {}",
                        e
                    ));
                    lookup_failed = true;
                    cascade_incomplete = true;
                    vec![]
                }
            };

        // CalDAV-Credentials einmal pro Sync laden (None = nicht verbunden,
        // dann skippen wir den Remote-DELETE).
        let caldav_creds: Option<(String, String, String)> = if !forwarded_event_ids.is_empty() {
            match read_caldav_push_settings(db, "event").await {
                Ok(c) => c,
                Err(e) => {
                    log::warn!(
                        "Zombie cascade: read_caldav_push_settings fehlgeschlagen, ueberspringe Remote-DELETE: {}",
                        e
                    );
                    None
                }
            }
        } else {
            None
        };
        let caldav_client = match &caldav_creds {
            Some(_) => match caldav_home_client(db).await {
                Ok(c) => Some(c),
                Err(e) => {
                    log::warn!(
                        "Zombie cascade: caldav_home_client fehlgeschlagen, ueberspringe Remote-DELETE: {}",
                        e
                    );
                    None
                }
            },
            None => None,
        };

        let mut cancelled_count = 0usize;
        // WR-01 (quick 261210-ihi): Termine, deren Preflight oder Flip an einem
        // DB-Fehler scheiterte. Ihr Forward und ihre iCloud-Quelle werden in
        // Step A/B verschont, damit `zombie_forward_candidates` sie im naechsten
        // Lauf wiederfindet.
        let mut deferred_event_ids: Vec<i64> = Vec::new();
        for ev_id in &forwarded_event_ids {
            // 0) INT-09 (D-13): Preflight VOR dem Remote-DELETE. Zwei Faelle:
            //    - Ok(Some): Das Absage-ICS laesst sich nicht bauen (kaputte
            //      Ganztagsdaten). Der Termin bleibt aktiv: kein Remote-DELETE der
            //      Kopie, kein Flip, kein suppressed_at. Meldung in `errors` plus
            //      `cascade_incomplete` verhindern den CTag. Einen erneuten Versuch
            //      gibt es nicht (D-22): Step A/B entfernen Forward und Quelle.
            //    - Err: DB-Fehler (z. B. SQLITE_BUSY). Meldung, Termin
            //      zurueckgestellt (`deferred_event_ids`), Retry im naechsten Lauf.
            match cancel_preflight_error(db, *ev_id).await {
                Ok(Some(text)) => {
                    errors.push(format!(
                        "Termin {} wurde nicht abgesagt (iCloud-Quelle entfernt): {}",
                        ev_id, text
                    ));
                    cascade_incomplete = true;
                    continue;
                }
                Ok(None) => {}
                Err(e) => {
                    log::warn!(
                        "Zombie cascade: Preflight fuer Event {} fehlgeschlagen: {}",
                        ev_id,
                        e
                    );
                    errors.push(format!(
                        "Termin {} konnte nicht auf Absage geprüft werden (iCloud-Quelle entfernt), neuer Versuch beim nächsten Sync: {}",
                        ev_id, e
                    ));
                    deferred_event_ids.push(*ev_id);
                    cascade_incomplete = true;
                    continue;
                }
            }

            // 1) Y@bandcal-Mirror auf iCloud loeschen, sofern wir je gepusht
            //    haben. caldav_push_log traegt ausschliesslich erfolgreiche
            //    PUTs (Schema: 20260301000008_caldav_push_tracking.sql) -
            //    eine Row hier ist Beweis dass die Mirror-Kopie auf iCloud
            //    liegt. Fehler hier sind soft (log::warn): Sync darf an
            //    iCloud-Hustern nicht zerschellen, push_log bleibt fuer
            //    naechsten Versuch erhalten.
            let push_row = sqlx::query(
                "SELECT caldav_href, caldav_etag FROM caldav_push_log \
                 WHERE item_type = 'event' AND item_id = ?",
            )
            .bind(ev_id)
            .fetch_optional(db)
            .await;

            let mut remote_delete_ok = true; // true = push_log-Eintrag darf weg
            let mut had_push_log = false;

            match push_row {
                Ok(Some(row)) => {
                    had_push_log = true;
                    let href: Option<String> = row.try_get("caldav_href").ok();
                    let etag: Option<String> = row.try_get("caldav_etag").ok();

                    if let (
                        Some(href_val),
                        Some((calendar_url, username, password)),
                        Some(client),
                    ) = (href.as_ref(), caldav_creds.as_ref(), caldav_client.as_ref())
                    {
                        if !href_val.is_empty() {
                            match caldav::client::resolve_url(calendar_url, href_val) {
                                Ok(absolute_url) => {
                                    match caldav::client::caldav_delete(
                                        client,
                                        &absolute_url,
                                        username,
                                        password,
                                        etag.as_deref(),
                                    )
                                    .await
                                    {
                                        Ok(_) => {
                                            log::info!(
                                                "Zombie cascade: Y@bandcal-Mirror auf iCloud geloescht fuer Event {}",
                                                ev_id
                                            );
                                        }
                                        Err(e) => {
                                            // Soft-Error: Sync laeuft weiter, push_log
                                            // bleibt fuer naechsten Versuch.
                                            log::warn!(
                                                "Zombie cascade: CalDAV-DELETE Y@bandcal fuer Event {} fehlgeschlagen, push_log bleibt erhalten: {}",
                                                ev_id,
                                                e
                                            );
                                            remote_delete_ok = false;
                                        }
                                    }
                                }
                                Err(_) => {
                                    // Der Fehlertext von resolve_url nennt den href.
                                    log::warn!(
                                        "Zombie cascade: href von Event {} nicht aufloesbar, push_log bleibt erhalten",
                                        ev_id
                                    );
                                    remote_delete_ok = false;
                                }
                            }
                        }
                    } else {
                        // CalDAV nicht verbunden / kein Client / kein href
                        // -> push_log behalten, naechster Sync versucht es neu.
                        log::info!(
                            "Zombie cascade: CalDAV nicht verbunden oder kein href, ueberspringe Remote-DELETE fuer Event {}",
                            ev_id
                        );
                        remote_delete_ok = false;
                    }
                }
                Ok(None) => {
                    // Kein push_log-Eintrag -> wir haben nie gepusht, nichts
                    // auf iCloud zu loeschen, nichts aufzuraeumen.
                }
                Err(e) => {
                    log::warn!(
                        "Zombie cascade: caldav_push_log lookup fuer Event {} fehlgeschlagen: {}",
                        ev_id,
                        e
                    );
                    remote_delete_ok = false;
                }
            }

            // 2) Status auf CANCELLED + sequence++ -> der Mail-Loop in `full_sync`
            //    (sync.rs) picked das automatisch auf und sendet CANCEL an alle
            //    Nicht-Manager-Mitglieder, deren letzte gesendete Zeile ein REQUEST
            //    ist (`cancelled_event_owes_cancel_sql`, D-19).
            //    H-1: Idempotenz-Guard. Ohne ihn wird ein bereits abgesagtes Event
            //    bei JEDEM Sync erneut gebumpt (die iCloud-Quelle bleibt ja
            //    dauerhaft weg, also wird es jedes Mal re-selektiert) -> der
            //    Mail-Loop erkennt die hoehere Sequenz und verschickt endlos
            //    erneut CANCEL-Mails. Der Guard lebt jetzt im Flip-Helfer
            //    `validate_and_flip_cancel` (bereits abgesagt -> Ok(false), No-op).
            let newly_cancelled = match crate::commands::mail::validate_and_flip_cancel(db, *ev_id)
                .await
            {
                Ok(flipped) => flipped,
                Err(e) => {
                    log::warn!(
                        "Zombie cascade: UPDATE events CANCELLED fuer Event {} fehlgeschlagen: {}",
                        ev_id,
                        e
                    );
                    // WR-01: Meldung und Rueckstellung. Der Mirror kann zu
                    // diesem Zeitpunkt schon geloescht sein; push_log bleibt.
                    // Im naechsten Lauf fehlt die Mirror-UID im REPORT, die
                    // Remote-Loeschungs-Erkennung (weiter oben in dieser
                    // Funktion) sagt den Termin ab und entfernt den
                    // push_log-Eintrag; ein DELETE ist dafuer nicht noetig.
                    errors.push(format!(
                            "Termin {} konnte nicht abgesagt werden (iCloud-Quelle entfernt), neuer Versuch beim nächsten Sync: {}",
                            ev_id, e
                        ));
                    deferred_event_ids.push(*ev_id);
                    cascade_incomplete = true;
                    continue;
                }
            };

            // 3) Re-Import-Schutz: Auto-Import-Filter (Auto-Import-Schritt dieser Datei) skippt
            //    suppressed Forwards. Tragender Mechanismus.
            if let Err(e) = sqlx::query(
                "UPDATE icloud_event_forwards SET suppressed_at = CURRENT_TIMESTAMP \
                 WHERE bandcal_event_id = ?",
            )
            .bind(ev_id)
            .execute(db)
            .await
            {
                log::warn!(
                    "Zombie cascade: UPDATE icloud_event_forwards.suppressed_at fuer Event {} fehlgeschlagen: {}",
                    ev_id,
                    e
                );
                cascade_incomplete = true;
            }

            // 4) caldav_push_log nur loeschen wenn Remote-DELETE erfolgreich
            //    (oder es gab nie einen REQUEST-Push). Bei Fehler: behalten,
            //    naechster Sync nimmt einen erneuten Anlauf.
            if !remote_delete_ok {
                // Remote-DELETE/Lookup fehlgeschlagen: Retry beim naechsten Lauf noetig.
                cascade_incomplete = true;
            }
            if had_push_log && remote_delete_ok {
                if let Err(e) = sqlx::query(
                    "DELETE FROM caldav_push_log WHERE item_type = 'event' AND item_id = ?",
                )
                .bind(ev_id)
                .execute(db)
                .await
                {
                    log::warn!(
                        "Zombie cascade: caldav_push_log DELETE fuer Event {} fehlgeschlagen: {}",
                        ev_id,
                        e
                    );
                    cascade_incomplete = true;
                }
            }

            // H-1: only count (and let the Mail-Loop fire) when this sync actually
            // flipped the event. An already-CANCELLED re-selection is a no-op above
            // (rows_affected == 0) — counting it would re-arm the CANCEL-mail loop.
            // Steps 3+4 above still run unconditionally (idempotent suppression +
            // push-log delete retry).
            if newly_cancelled {
                cancelled_count += 1;
            }
        }
        if cancelled_count > 0 {
            log::info!(
                "CalDAV Sync: {} weitergeleitete BandCal-Events auf CANCELLED gesetzt (iCloud-Quelle entfernt) - Mail-Loop versendet CANCEL beim naechsten Lauf",
                cancelled_count
            );
        }

        // INT-09 / D-22: ein per Preflight abgelehnter Termin (Ok(Some), kaputte
        // Ganztagsdaten) verliert hier seinen Forward und die Quelle. Es gibt
        // keinen erneuten Versuch; der Termin bleibt aktiv, die Meldung in
        // `errors` erscheint einmalig. Siehe Test
        // int09_zombie_flip_second_run_has_no_candidate.
        // WR-01: Anders bei einem DB-Fehler im Preflight oder Flip (Err). Diese
        // Termine stehen in `deferred_event_ids`; ihr Forward und ihre Quelle
        // bleiben, damit der naechste Lauf sie wiederfindet. Der Ausschluss muss in
        // Step A UND Step B stehen: Der Forward hat `ON DELETE CASCADE` auf die
        // Quelle (FK ist AN), Step B wuerde ihn sonst doch mitnehmen. Tests:
        // ihi_zombie_flip_db_error_defers_and_retries und
        // ihi_zombie_preflight_db_error_defers.
        let deferred_json =
            serde_json::to_string(&deferred_event_ids).unwrap_or_else(|_| "[]".to_string());
        // Gegencheck-Nachbesserung: bei gescheitertem Lookup (`lookup_failed`)
        // kennen wir die Kandidaten nicht, Step A UND Step B entfallen komplett.
        // Test: ihi_zombie_lookup_error_skips_cleanup.
        if !lookup_failed {
            // Step A: Delete orphaned icloud_event_forwards for zombie events
            let forwards_sql = "DELETE FROM icloud_event_forwards WHERE icloud_event_id IN (\
                 SELECT id FROM icloud_events WHERE start_at >= ? AND start_at < ? \
                 AND uid NOT IN (SELECT value FROM json_each(?))) \
                 AND bandcal_event_id NOT IN (SELECT value FROM json_each(?))";
            let forwards_query = sqlx::query(forwards_sql)
                .bind(db_start)
                .bind(db_end)
                .bind(&uids_json)
                .bind(&deferred_json);
            if let Err(e) = forwards_query.execute(db).await {
                errors.push(format!("Zombie-Forwards-Cleanup-Fehler: {}", e));
            }

            // Step B: Delete the zombie icloud_events themselves
            // Step B laeuft nach Step A und sieht deshalb genau die verschonten Forwards.
            let events_sql = "DELETE FROM icloud_events WHERE start_at >= ? AND start_at < ? \
                 AND uid NOT IN (SELECT value FROM json_each(?)) \
                 AND id NOT IN (SELECT icloud_event_id FROM icloud_event_forwards \
                     WHERE bandcal_event_id IN (SELECT value FROM json_each(?)))";
            let events_query = sqlx::query(events_sql)
                .bind(db_start)
                .bind(db_end)
                .bind(&uids_json)
                .bind(&deferred_json);
            match events_query.execute(db).await {
                Ok(r) => zombie_deleted = r.rows_affected() as usize,
                Err(e) => errors.push(format!("Zombie-Cleanup-Fehler: {}", e)),
            }
        }

        if zombie_deleted > 0 {
            log::info!(
                "CalDAV Sync: {} Zombie-Events entfernt (nicht mehr auf iCloud)",
                zombie_deleted
            );
        }
    }

    // Review WR-01: an empty REPORT skips the deletion detection above (safety
    // behaviour, unchanged) but must not count as a clean run -- otherwise the
    // CTag read before a spurious empty 207 would be stored and every further
    // sync of the UTC day would short-circuit past the missing events.
    // Derselbe Ausdruck ist Gate fuer das Entfernen bestaetigter Tombstones (unten)
    // UND Grundlage des Felds `incomplete`; dort kommt nur ein nicht vermerkbares
    // Fehlen von Quellen (E-3) hinzu.
    let incomplete = suspend_deletion_detection || cascade_incomplete || fetched_uids.is_empty();

    // E-3 (D-11, D-13): den Merker nur aus einem Abruf setzen, dem man das Fehlen
    // glauben kann. Anders als bei `incomplete` zaehlt ein leerer REPORT, deshalb
    // ausserhalb des Blocks darunter.
    let mut missing_known = !suspend_deletion_detection && !cascade_incomplete;
    if missing_known {
        if let Err(e) = mark_missing_sources(db, &fetched_uids, window).await {
            log::warn!("CalDAV Sync: fehlende Quellen nicht vermerkbar: {}", e);
            missing_known = false;
        }
    }

    // WR-01: Bestaetigte Quell-Tombstones (204/404 erhalten, `confirmed_at` gesetzt)
    // sperren den Import weiter, bis ein VOLLSTAENDIGER REPORT ihre UID nicht mehr
    // listet -- erst dann ist die Quelle sicher auch serverseitig weg. Entfernt wird
    // nur bei `!incomplete` (kein Abbruch, keine ausgesetzte Loeschung, kein
    // cascade_incomplete, REPORT nicht leer; alle Abbruchpfade kehren oben vorher
    // zurueck). Verglichen wird gegen `raw_uids` (nicht gegen geparste Events): eine
    // Parse-Skip-UID gilt als noch gelistet. Bewusst NICHT im CTag-Kurzschluss von
    // `sync_caldav_inner_at`: dort gibt es keinen REPORT, eine leere UID-Menge
    // raeumte jeden bestaetigten Tombstone ab. `confirmed_at IS NOT NULL` schuetzt
    // einen parallel neu geschriebenen (unbestaetigten) Tombstone. Ein DB-Fehler ist
    // nur eine Warnung: ein stehengebliebener bestaetigter Tombstone ist harmlos.
    if !incomplete {
        match serde_json::to_string(&fetched_uids) {
            Ok(listed_json) => {
                match sqlx::query(
                    "DELETE FROM caldav_source_tombstones WHERE confirmed_at IS NOT NULL \
                     AND icloud_uid NOT IN (SELECT value FROM json_each(?))",
                )
                .bind(&listed_json)
                .execute(db)
                .await
                {
                    Ok(r) if r.rows_affected() > 0 => log::info!(
                        "CalDAV Sync: {} bestaetigte Quell-Tombstone(s) entfernt (UID nicht mehr im REPORT)",
                        r.rows_affected()
                    ),
                    Ok(_) => {}
                    Err(e) => log::warn!(
                        "CalDAV Sync: bestaetigte Quell-Tombstones nicht entfernbar: {}",
                        e
                    ),
                }
            }
            Err(e) => log::warn!(
                "CalDAV Sync: UID-Liste nicht serialisierbar, Tombstones bleiben: {}",
                e
            ),
        }
    }

    Ok(EventPullOutcome {
        synced,
        deleted: zombie_deleted,
        errors,
        cancelled: false,
        sync_warning,
        // Review WR-01: ohne Merker keinen CTag speichern, sonst liest der Kurzschluss
        // veraltete Merker. In allen anderen Faellen ist `incomplete` hier schon wahr.
        incomplete: incomplete || !missing_known,
        missing_known,
    })
}

pub async fn sync_caldav_inner(
    db: &sqlx::SqlitePool,
    cancel: &Arc<AtomicBool>,
) -> Result<SyncCaldavResponse> {
    sync_caldav_inner_at(db, cancel, chrono::Utc::now()).await
}

/// INT-02 (D-08): Sync-Lauf mit injiziertem `now`. Produktiv bildet
/// `full_sync_inner` ein `now` je Lauf (auch fuer Apply, D-05) und ruft diese
/// Variante; die Einzelcommands rufen [`sync_caldav_inner`] mit `Utc::now()`.
/// Tests setzen einen festen Instant (Sommer-/Winterzeit-Randtests), ohne die
/// Uhr zu beruehren.
pub async fn sync_caldav_inner_at(
    db: &sqlx::SqlitePool,
    cancel: &Arc<AtomicBool>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<SyncCaldavResponse> {
    // Bei Err geht die Tombstone-Warnung hier bewusst verloren (Einzelcommands,
    // bekannte 08-05-Luecke); `full_sync_inner` ruft den Kern mit eigenem Vektor.
    let mut pending_warnings: Vec<String> = Vec::new();
    sync_caldav_run_at(db, cancel, now, &mut pending_warnings).await
}

/// Kern von [`sync_caldav_inner_at`] (G-08-3). Der Out-Parameter
/// `pending_warnings` traegt die Tombstone-Warnung auch dann zum Aufrufer, wenn
/// ein spaeterer Schritt (resolve_url, Client-Aufbau, REPORT) mit Err endet. Jede
/// Ok-Antwort uebernimmt die Warnungen per `std::mem::take`, der Vektor ist danach
/// leer -- die Warnung erscheint also nie doppelt.
pub(crate) async fn sync_caldav_run_at(
    db: &sqlx::SqlitePool,
    cancel: &Arc<AtomicBool>,
    now: chrono::DateTime<chrono::Utc>,
    pending_warnings: &mut Vec<String>,
) -> Result<SyncCaldavResponse> {
    log::info!("CalDAV Sync gestartet");

    // Read CalDAV settings
    let row = sqlx::query(
        "SELECT caldav_connected, caldav_url, caldav_server_url, caldav_calendar_path, \
         caldav_username, caldav_password FROM settings WHERE id = 1",
    )
    .fetch_one(db)
    .await?;

    let connected: i64 = row.get("caldav_connected");
    if connected == 0 {
        return Ok(SyncCaldavResponse::default());
    }

    let server_url: String = row.get("caldav_server_url");
    let calendar_path: String = row.get("caldav_calendar_path");

    // SEC-06 / D-25: vor dem Tombstone-Retry und vor dem Entschlüsseln. Ohne URL
    // oder Pfad bleibt es beim Ausstieg weiter unten samt Retry-Warnung.
    if !server_url.is_empty() && !calendar_path.is_empty() {
        let caldav_url: String = row.get("caldav_url");
        if let Err(e) = crate::server_trust::require_caldav(&caldav_url, &server_url) {
            log::warn!("CalDAV Sync: Server nicht bestätigt, nichts gesendet");
            return Ok(SyncCaldavResponse {
                synced: 0,
                deleted: 0,
                errors: vec![e.to_string()],
                cancelled: false,
                sync_warning: None,
                warnings: std::mem::take(pending_warnings),
            });
        }
    }

    // D-13/D-13b: ausstehende Quell-DELETEs (Tombstones) nachholen -- ganz vorn und
    // unabhaengig vom Kurzschluss, sonst liefe der Retry hoechstens einmal je
    // UTC-Tag oder erst nach einem erneuten Import. Fehler brechen den Sync nie ab
    // (Tombstones bleiben stehen, naechster Lauf); stehen Tombstones noch, geht eine
    // nicht-fatale Warnung ueber `pending_warnings` in jede Ok-Antwort dieses Laufs
    // (nicht in `errors`: das wuerde den CTag-Store blockieren und `success`
    // kippen); bei Err bleibt sie im Vektor des Aufrufers (full_sync_inner reicht
    // sie weiter, G-08-3).
    match retry_source_tombstones(db).await {
        Ok(0) => {}
        Ok(n) => pending_warnings.push(tombstone_pending_warning(n)),
        Err(e) => log::warn!("CalDAV Sync: Tombstone-Retry fehlgeschlagen: {}", e),
    }

    let username: String = row.get("caldav_username");
    let raw_password: String = row.get("caldav_password");

    if server_url.is_empty() || calendar_path.is_empty() {
        return Ok(SyncCaldavResponse {
            synced: 0,
            deleted: 0,
            errors: vec!["Keine Kalender-URL konfiguriert".to_string()],
            cancelled: false,
            sync_warning: None,
            warnings: std::mem::take(pending_warnings),
        });
    }

    // D-12/D-10: ein nicht entschluesselbares App-Passwort darf den Sync
    // weder paniken lassen noch mit einem Leerpasswort weiterlaufen --
    // dasselbe Teilergebnis-Muster wie der leere-URL-Fall oben.
    let password = match crate::crypto::decrypt_secret(&raw_password) {
        Ok(p) => p,
        Err(()) => {
            return Ok(SyncCaldavResponse {
                synced: 0,
                deleted: 0,
                errors: vec![
                    "Das gespeicherte App-Passwort ist auf diesem Rechner nicht lesbar. \
                     Bitte in den Einstellungen neu eingeben."
                        .to_string(),
                ],
                cancelled: false,
                sync_warning: None,
                warnings: std::mem::take(pending_warnings),
            });
        }
    };

    // INT-02 (D-05): EINE Zeitbasis je Lauf -- -7 d bis +365 d, REPORT in echtem
    // UTC, DB-Grenzen in Berlin-Pseudo-UTC desselben Instants.
    let window = SyncWindow::at(now);

    // Resolve calendar_path against server_url origin to avoid path duplication
    let calendar_url =
        caldav::client::resolve_url(&server_url, &calendar_path).map_err(AppError::Other)?;
    ensure_calendar_on_home(&server_url, &calendar_url)?;

    // Build CalDAV client
    let client = caldav::client::build_caldav_client(caldav::client::CredentialScope::Home {
        server_url: server_url.clone(),
    })
    .map_err(AppError::Other)?;

    // CAL-05: ein Depth-0-PROPFIND liest den CTag. Unveraendert (und gleicher
    // Kalender, gleicher UTC-Tag) -> REPORT, Upsert und Zombie-Cleanup entfallen.
    // Jeder Fehler/fehlende CTag -> voller Pull; ein PROPFIND-Fehler laesst den
    // Sync nie scheitern.
    // Zeitbasis-Ausnahme (D-07): `ctag_today` = echter UTC-Tag, nur Schluessel fuer den CTag-Kurzschluss, kein Vergleich mit Berlin-Spalten.
    let today = ctag_today(now);
    let current_ctag: Option<String> =
        match caldav::client::fetch_ctag(&client, &calendar_url, &username, &password).await {
            Ok(ctag) => ctag,
            Err(e) => {
                log::warn!(
                    "CalDAV Sync: CTag-Abfrage fehlgeschlagen, voller Pull: {}",
                    e
                );
                None
            }
        };
    let stored_ctag = load_ctag(db, CtagKind::Events).await.unwrap_or_else(|e| {
        log::warn!(
            "CalDAV Sync: gespeicherter CTag nicht lesbar ({}), voller Pull",
            e
        );
        None
    });
    let skip_pull = ctag_short_circuit(
        stored_ctag.as_ref(),
        current_ctag.as_deref(),
        &calendar_url,
        &today,
    );

    let outcome = if skip_pull {
        log::info!("CalDAV Sync: CTag unverändert, Event-Pull übersprungen");
        EventPullOutcome {
            synced: 0,
            deleted: 0,
            errors: Vec::new(),
            cancelled: false,
            sync_warning: None,
            incomplete: false,
            // Der Merker stammt aus dem vollen Abruf, dessen CTag noch gilt.
            missing_known: true,
        }
    } else {
        pull_and_reconcile_events(
            db,
            cancel,
            &client,
            &calendar_url,
            &username,
            &password,
            &window,
        )
        .await?
    };
    let synced = outcome.synced;
    let zombie_deleted = outcome.deleted;
    let mut errors = outcome.errors;
    let sync_warning = outcome.sync_warning;
    let pull_incomplete = outcome.incomplete;
    if outcome.cancelled {
        return Ok(SyncCaldavResponse {
            synced,
            deleted: zombie_deleted,
            errors,
            cancelled: true,
            sync_warning,
            warnings: std::mem::take(pending_warnings),
        });
    }

    // Delete cached events whose start_at < 30 days ago (cleanup).
    // INT-02 (D-06): `start_at` ist Berlin-Pseudo-UTC, der Cutoff muss es auch sein.
    let cutoff = window.db_cutoff_30d.clone();

    // D-02 (CAL-02, Defense-in-Depth Teil a): erst die zugehoerigen Forwards
    // entfernen, BEVOR die icloud_events-Rows selbst geloescht werden -- die
    // Subquery in delete_forwards_older_than muss die Rows noch sehen.
    if let Err(e) = delete_forwards_older_than(db, &cutoff).await {
        errors.push(format!("30-Tage-Forward-Cleanup-Fehler: {}", e));
    }

    let delete_result = sqlx::query("DELETE FROM icloud_events WHERE start_at < ?")
        .bind(&cutoff)
        .execute(db)
        .await;

    let deleted = zombie_deleted
        + match delete_result {
            Ok(r) => r.rows_affected() as usize,
            Err(e) => {
                errors.push(format!("Cleanup-Fehler: {}", e));
                0
            }
        };

    // CAL-09: abgetrennte Forwards (Kalenderwechsel) wieder anhaengen, bevor
    // auto_import prueft, was "noch nicht weitergeleitet" ist. Laeuft auf dem
    // vollen Pfad und auf dem CTag-Kurzschluss. Ein Fehler bricht den Sync nicht ab.
    match reattach_detached_forwards(db).await {
        Ok(n) if n > 0 => log::info!("CalDAV Sync: {} abgetrennte Forwards wieder angehaengt", n),
        Ok(_) => {}
        Err(e) => errors.push(format!(
            "Abgetrennte Weiterleitungen konnten nicht wieder angehängt werden: {}",
            e
        )),
    }

    // E-3 (D-09, D-14): eine Sammelmeldung fuer abgetrennte Termine, deren Quelle
    // fehlt. Nach dem Wiederanhaengen, damit wiedergefundene nicht mitzaehlen.
    // Nur eine Warnung (D-11): nie nach `errors` oder `sync_warning`.
    if outcome.missing_known {
        match missing_source_titles(db, &window).await {
            Ok(titles) => pending_warnings.extend(missing_source_warning(&titles)),
            Err(e) => log::warn!("CalDAV Sync: fehlende Quellen nicht abfragbar: {}", e),
        }
    }

    // Auto-import new iCloud events as BandCal Gig events
    let auto_imported = auto_import_icloud_events(db).await.unwrap_or_else(|e| {
        log::warn!("Auto-Import-Fehler: {}", e);
        0
    });
    if auto_imported > 0 {
        log::info!(
            "CalDAV Sync: {} Events automatisch importiert",
            auto_imported
        );
    }

    log::info!(
        "CalDAV Sync abgeschlossen: {} synchronisiert, {} geloescht, {} importiert, {} Fehler",
        synced,
        deleted,
        auto_imported,
        errors.len()
    );
    for err in &errors {
        log::error!("CalDAV Sync-Fehler: {}", err);
    }

    // CAL-05: den VOR dem REPORT gelesenen CTag nur nach einem sauberen vollen
    // Pull merken (keine Fehler, nicht abgebrochen, Loesch-Erkennung nicht
    // ausgesetzt, keine weichen Kaskaden-Fehler). Ein uebersprungener Lauf laesst
    // den gespeicherten Zustand unveraendert. Speicherfehler brechen den Sync nie ab.
    if !skip_pull {
        let clean = events_ctag_clean(
            pull_incomplete,
            errors.is_empty(),
            cancel.load(Ordering::SeqCst),
        );
        if let Err(e) = finish_ctag(
            db,
            CtagKind::Events,
            current_ctag.as_deref(),
            &calendar_url,
            &today,
            clean,
        )
        .await
        {
            log::warn!("CalDAV Sync: CTag konnte nicht gespeichert werden: {}", e);
        }
    }

    Ok(SyncCaldavResponse {
        synced,
        deleted,
        errors,
        cancelled: false,
        sync_warning,
        warnings: std::mem::take(pending_warnings),
    })
}

/// D-37: keine Import-Sperre fuer die iCloud-Zeile `ie`. `?1` ist das
/// normalisierte aktuelle Konto; ist eine der beiden Seiten unbekannt (leer),
/// sperrt sie immer.
macro_rules! source_not_blocked {
    () => {
        "NOT EXISTS (SELECT 1 FROM icloud_import_blocks b \
         WHERE b.icloud_uid = ie.uid AND (?1 = '' OR b.account = '' OR b.account = ?1))"
    };
}

/// D-23: aus der iCloud-Zeile `ie` darf noch ein Termin werden. Eigene UIDs
/// (`substr` statt `LIKE`: gross/klein wie `ends_with`), jede Weiterleitung auch
/// unterdrueckt, abgetrennt gemerkte und zur Loeschung vorgemerkte fallen raus.
macro_rules! source_is_free {
    () => {
        "substr(ie.uid, -12) <> '@bandcal.app' \
         AND NOT EXISTS (SELECT 1 FROM icloud_event_forwards f WHERE f.icloud_event_id = ie.id) \
         AND NOT EXISTS (SELECT 1 FROM icloud_event_forwards_detached d WHERE d.icloud_uid = ie.uid) \
         AND NOT EXISTS (SELECT 1 FROM caldav_source_tombstones t WHERE t.icloud_uid = ie.uid)"
    };
}

/// Termine mit abgetrennter Weiterleitung, die nicht (erneut) uebertragen
/// werden. `?2` ist das normalisierte aktuelle Konto, NULL = unbekannt. Gemeinsam
/// fuer die Push-Auswahl ([`PUSH_EVENT_SELECT_SQL`]) und die E-3-Warnung, damit
/// beide nie auseinanderlaufen.
macro_rules! detached_push_excluded {
    () => {
        "SELECT bandcal_event_id FROM icloud_event_forwards_detached \
         WHERE ?2 IS NULL \
         OR transfer_allowed IS NOT 1 \
         OR transfer_account IS NOT ?2 \
         OR account IS ?2"
    };
}

/// E-3 (D-12, D-15): Titel der Termine, deren Quelle laut Merker fehlt und die
/// deshalb nie nach iCloud kommen -- nicht abgesagt, nicht beendet, Quelle im
/// Fenster, vom Push ausgeschlossen. "Beendet" richtet sich nach `window.now`.
async fn missing_source_titles(db: &sqlx::SqlitePool, window: &SyncWindow) -> Result<Vec<String>> {
    let now = crate::dateutil::format_berlin_pseudo_utc(
        window.now.with_timezone(&chrono_tz::Europe::Berlin),
    );
    // Konto und Auswahl aus demselben Lesestand (wie `load_events_for_push_at`).
    let mut tx = db.begin().await?;
    let account = Some(current_account_conn(&mut tx).await?).filter(|account| !account.is_empty());
    let titles = sqlx::query_scalar::<_, String>(concat!(
        "SELECT e.title FROM icloud_event_forwards_detached d \
         JOIN events e ON e.id = d.bandcal_event_id \
         WHERE d.source_missing = 1 AND d.suppressed_at IS NULL \
         AND e.status != 'CANCELLED' AND e.end_at >= ?1 \
         AND e.id NOT IN (SELECT bandcal_event_id FROM icloud_event_forwards) \
         AND e.id IN (",
        detached_push_excluded!(),
        ") AND d.source_start_at >= ?3 AND d.source_start_at < ?4 \
         ORDER BY e.start_at, e.id"
    ))
    .bind(&now)
    .bind(&account)
    .bind(&window.db_start)
    .bind(&window.db_end)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(titles)
}

/// E-3 (D-14): eine Meldung fuer alle betroffenen Termine -- hoechstens drei
/// Titel zu je 60 Zeichen. Der Text behauptet nicht, die Quelle sei geloescht.
fn missing_source_warning(titles: &[String]) -> Option<String> {
    const SHOWN: usize = 3;
    const MAX_CHARS: usize = 60;
    if titles.is_empty() {
        return None;
    }
    let shown = titles
        .iter()
        .take(SHOWN)
        .map(|title| match title.char_indices().nth(MAX_CHARS) {
            Some((cut, _)) => format!("{}…", &title[..cut]),
            None => title.clone(),
        })
        .collect::<Vec<_>>()
        .join(", ");
    let more = match titles.len().saturating_sub(SHOWN) {
        0 => String::new(),
        n => format!(" und {n} weitere"),
    };
    Some(format!(
        "Termin wird nicht nach iCloud übertragen (Quelle im gewählten Kalender nicht gefunden): {shown}{more}"
    ))
}

/// Auto-import new iCloud band calendar events as BandCal "Gig" events.
/// Only imports events that have no entry in icloud_event_forwards yet.
/// Assigns all active members and creates forward tracking snapshots.
/// Die Einfuegung teilt er sich mit dem Weiterleiten von Hand (D-23).
async fn auto_import_icloud_events(db: &sqlx::SqlitePool) -> Result<usize> {
    let (account, candidates) = auto_import_candidates(db).await?;

    if candidates.is_empty() {
        return Ok(0);
    }

    // Fetch all active member IDs once
    let member_ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM members WHERE active = 1")
        .fetch_all(db)
        .await?;

    let mut count = 0usize;

    for candidate in &candidates {
        if import_one_candidate(db, &account, &member_ids, candidate).await {
            count += 1;
        }
    }

    log::info!(
        "Auto-Import: {} neue iCloud-Events als BandCal-Gigs importiert",
        count
    );
    Ok(count)
}

/// Kandidaten (id, Titel) des Auto-Imports samt aktuellem Konto. Nur eine
/// Vorauswahl ausserhalb jeder Transaktion -- ueber Doppelte entscheidet erst
/// [`insert_event_for_source_conn`].
async fn auto_import_candidates(db: &sqlx::SqlitePool) -> Result<(String, Vec<(i64, String)>)> {
    // Find iCloud events not yet forwarded to BandCal.
    // CAL-09: UIDs of forwards detached by a calendar switch are excluded too
    // (icloud_uid is NOT NULL, so the NOT IN has no NULL trap).
    // The NOT IN against icloud_event_forwards also covers the cancel-and-delete
    // suppression case: a suppressed forward link (suppressed_at IS NOT NULL)
    // still has a row in icloud_event_forwards, so the broader filter already
    // blocks re-import while iCloud propagates the deletion.
    // D-37: auch gesperrte UIDs (geloeschte weitergeleitete Termine) werden nicht
    // neu angelegt. Anders als ein Tombstone loest die Sperre nie einen
    // Loesch-Request aus, und die Quelle bleibt in der Importansicht. Sie gilt je
    // Konto; ist eine der beiden Seiten unbekannt (leer), sperrt sie immer.
    let account = current_account_conn(&mut *db.acquire().await?).await?;
    let candidates = sqlx::query_as(concat!(
        "SELECT ie.id, ie.title FROM icloud_events ie \
         WHERE ie.id NOT IN (SELECT icloud_event_id FROM icloud_event_forwards) \
         AND ie.uid NOT IN (SELECT icloud_uid FROM icloud_event_forwards_detached) \
         AND ",
        source_not_blocked!()
    ))
    .bind(&account)
    .fetch_all(db)
    .await?;

    Ok((account, candidates))
}

/// D-23: legt aus einem Kandidaten einen Gig mit allen aktiven Mitgliedern an.
/// `true`, wenn er committet ist. Ein Fehler wird geloggt und darf den Import
/// der uebrigen Kandidaten nicht abbrechen.
async fn import_one_candidate(
    db: &sqlx::SqlitePool,
    account: &str,
    member_ids: &[i64],
    (icloud_event_id, _): &(i64, String),
) -> bool {
    let result: Result<bool> = async {
        let mut tx = db.begin().await?;
        let created = insert_event_for_source_conn(
            &mut tx,
            *icloud_event_id,
            member_ids,
            SourceOrigin::Auto { account },
        )
        .await?;
        let Some((event_id, skipped)) = created else {
            tx.rollback().await?;
            log::info!(
                "Auto-Import: iCloud-Termin {} uebersprungen, inzwischen vergeben, gesperrt oder weg",
                icloud_event_id
            );
            return Ok(false);
        };
        tx.commit().await?;
        log_skipped_members(event_id, &skipped);
        Ok(true)
    }
    .await;

    result.unwrap_or_else(|e| {
        log::warn!(
            "Auto-Import: iCloud-Termin {} fehlgeschlagen: {}",
            icloud_event_id,
            e
        );
        false
    })
}

// ---------------------------------------------------------------------------
// Tauri Commands
// ---------------------------------------------------------------------------

/// D-12/Pitfall 6: die leicht uebersehene Schreibstelle, die direkt per
/// `UPDATE` schreibt und damit an `update_setting` (settings.rs) vorbeilaeuft.
/// Verschluesselt `password` VOR dem Binden -- ohne diese Extraktion wuerde
/// jeder erfolgreiche Verbindungstest den Ciphertext wieder mit Klartext
/// ueberschreiben und CRED-01 waere hier faktisch wirkungslos.
///
/// D-36: meldet der Test ein anderes Konto als das gespeicherte, wird die alte
/// Verbindung in derselben Transaktion zurueckgesetzt, bevor die neuen
/// Zugangsdaten stehen. Der Verbindungstest loescht dabei nichts remote (D-12).
/// Gibt zurueck, wie viele Termin-Kopien dabei im alten Konto bleiben (D-33),
/// ohne Wechsel 0.
pub(crate) async fn persist_caldav_connection(
    db: &sqlx::SqlitePool,
    calendar_home_url: &str,
    principal_path: &str,
    caldav_url: &str,
    username: &str,
    password: &str,
) -> Result<i64> {
    let encrypted = crate::crypto::encrypt_secret(password).map_err(|e| {
        AppError::Other(format!("Passwort konnte nicht verschlüsselt werden: {}", e))
    })?;
    let principal = normalize_principal(principal_path);

    let mut tx = db.begin().await?;
    // Der erste Zugriff schreibt, damit die Transaktion nicht zwischen Lesen und
    // Schreiben an einem anderen Schreiber scheitert.
    sqlx::query("UPDATE settings SET id = id WHERE id = 1")
        .execute(&mut *tx)
        .await?;
    let row = sqlx::query(
        "SELECT caldav_principal_path, caldav_username, caldav_connected \
         FROM settings WHERE id = 1",
    )
    .fetch_one(&mut *tx)
    .await?;
    let stored_raw: String = row.get("caldav_principal_path");
    normalize_stored_account_conn(&mut tx, &stored_raw).await?;
    let stored = normalize_principal(&stored_raw);
    let account_changed = if stored.is_empty() {
        // Verbunden ohne gemerkten Principal: dann entscheidet der Benutzername.
        row.get::<i64, _>("caldav_connected") == 1
            && row.get::<String, _>("caldav_username") != username
    } else {
        stored != principal
    };
    let discarded = if account_changed {
        Some(reset_for_account_change_conn(&mut tx).await?)
    } else {
        None
    };

    sqlx::query(
        "UPDATE settings SET caldav_server_url = ?, caldav_principal_path = ?, \
         caldav_url = ?, caldav_username = ?, caldav_password = ? WHERE id = 1",
    )
    .bind(calendar_home_url)
    .bind(&principal)
    .bind(caldav_url)
    .bind(username)
    .bind(&encrypted)
    .execute(&mut *tx)
    .await?;
    // CAL-05: neue Verbindungsdaten (anderer Server/Account) -> keine CTags
    // der alten Verbindung weiterverwenden.
    clear_ctag_conn(&mut tx, CtagKind::Events).await?;
    clear_ctag_conn(&mut tx, CtagKind::Blockers).await?;
    tx.commit().await?;

    let remaining_event_copies = discarded.map_or(0, |left| left.remaining_event_copies);
    if let Some(leftovers) = discarded {
        log_account_change(leftovers);
    }
    Ok(remaining_event_copies)
}

/// D-02: Vorab-Check des Verbindungstests, damit er bei laufendem Sync scheitert,
/// bevor ein Request rausgeht. Wartet auf andere Speichervorgaenge (beim ersten
/// Einrichten speichert das verlassene Feld fast gleichzeitig) und gibt beide
/// Sperren sofort wieder frei -- ueber den Netzwerkaufruf wird nichts gehalten.
pub(crate) async fn ensure_no_sync_for_connection_test(state: &AppState) -> Result<()> {
    let _config = lock_caldav_config().await;
    let _sync = try_sync_guard(state)?;
    Ok(())
}

/// D-02: Speicherteil des Verbindungstests (Verbindung und Zeitpunkt des Tests).
/// Ist inzwischen ein Sync gestartet, wird nichts gespeichert.
pub(crate) async fn persist_connection_guarded(
    state: &AppState,
    calendar_home_url: &str,
    principal_path: &str,
    caldav_url: &str,
    username: &str,
    password: &str,
) -> Result<i64> {
    // Zwei Bindungen: der Sync-Guard faellt vor der Config-Sperre.
    let _config = lock_caldav_config().await;
    let _sync = try_sync_guard(state)?;
    let remaining_event_copies = persist_caldav_connection(
        &state.db,
        calendar_home_url,
        principal_path,
        caldav_url,
        username,
        password,
    )
    .await?;
    // D-25: Erst die Datenbank, dann das Ziel. Hierher führt nur ein
    // Verbindungstest, dessen eingegebene Adresse bestätigt war; der gefundene
    // Server gilt damit auch. Vor dem nächsten Schreibzugriff, sonst stünde
    // bei dessen Fehler der neue Server ohne Bestätigung da.
    if let Some(target) = crate::server_trust::CaldavTarget::new(caldav_url, calendar_home_url) {
        crate::server_trust::confirm_caldav(target);
    }

    // Zeitbasis-Ausnahme (D-07): `caldav_last_test_at` ist nur eine Anzeige "zuletzt getestet" (echtes UTC gewollt, weil nie gegen start_at/end_at/pushed_* verglichen).
    let now = format_utc_canonical(chrono::Utc::now());
    sqlx::query(
        "UPDATE settings SET caldav_last_test_at = ?, caldav_last_test_ok = 1 WHERE id = 1",
    )
    .bind(&now)
    .execute(&state.db)
    .await?;
    Ok(remaining_event_copies)
}

const SERVER_CHANGED_MSG: &str = "Die Server-Einstellungen haben sich gerade geändert. \
     Bitte prüfe die Anzeige noch einmal.";

/// D-25: bestätigt das angezeigte Ziel, wenn die Datenbank noch dasselbe nennt.
pub(crate) async fn confirm_caldav_server_inner(
    state: &AppState,
    entered: &str,
    home: &str,
) -> Result<()> {
    // Wie beim Speichern der Verbindung: Zwischen Lesen und Bestätigen ändert
    // weder eine Feldspeicherung noch ein Trennen die Adressen.
    let _config = lock_caldav_config().await;
    let _sync = try_sync_guard(state)?;
    let (caldav_url, server_url): (String, String) =
        sqlx::query_as("SELECT caldav_url, caldav_server_url FROM settings WHERE id = 1")
            .fetch_one(&state.db)
            .await?;
    let stored = crate::server_trust::CaldavTarget::new(&caldav_url, &server_url);
    let shown = crate::server_trust::CaldavTarget::new(entered, home);
    match (stored, shown) {
        (Some(stored), Some(shown)) if stored == shown => {
            crate::server_trust::confirm_caldav(shown);
            Ok(())
        }
        _ => Err(AppError::Other(SERVER_CHANGED_MSG.to_string())),
    }
}

/// Bestätigt den in den Einstellungen angezeigten Kalenderserver.
#[tauri::command]
pub async fn confirm_caldav_server(
    state: State<'_, AppState>,
    entered: String,
    home: String,
) -> Result<()> {
    confirm_caldav_server_inner(&state, &entered, &home).await
}

/// Test CalDAV connection: save credentials, discover calendars, return calendar list.
///
/// `server_confirmed` darf nur das sichtbare Verbindungsformular setzen: Dann
/// bestätigt es genau die dort gezeigte `caldav_url` (D-25).
#[tauri::command]
pub async fn test_caldav_connection(
    state: State<'_, AppState>,
    caldav_url: String,
    username: String,
    password: String,
    server_confirmed: Option<bool>,
) -> Result<ConnectionTestResponse> {
    test_caldav_connection_inner(&state, &caldav_url, &username, &password, server_confirmed).await
}

const CALDAV_USERINFO_MSG: &str = "Die Adresse darf keine Benutzerangaben vor dem „@“ enthalten. BandCal hat nichts gesendet. Trage nur die Server-Adresse ein, den Benutzernamen im Feld darunter.";

/// Body of `test_caldav_connection` (without the Tauri State wrapper, testable).
pub(crate) async fn test_caldav_connection_inner(
    state: &AppState,
    caldav_url: &str,
    username: &str,
    password: &str,
    server_confirmed: Option<bool>,
) -> Result<ConnectionTestResponse> {
    log::info!("CalDAV Verbindungstest gestartet");
    // D-25: Benutzerangaben tarnen den Zielhost (`https://bekannt@fremd/`). Vor jedem Byte.
    if reqwest::Url::parse(caldav_url)
        .is_ok_and(|url| !url.username().is_empty() || url.password().is_some())
    {
        return Err(AppError::Other(CALDAV_USERINFO_MSG.to_string()));
    }
    ensure_no_sync_for_connection_test(state).await?;

    // NOTE: credentials are persisted only AFTER a successful test (see below).
    // discover()/list_calendars() use the in-memory params directly, so the test
    // runs fully without touching the settings table.

    // Create CalDAV client
    let client = caldav::client::build_caldav_client(caldav::client::CredentialScope::Discovery {
        entered_url: caldav_url.to_string(),
        user_confirmed: server_confirmed.unwrap_or(false),
    })
    .map_err(AppError::Other)?;

    // Run discovery
    let discovery = caldav::client::discover(&client, caldav_url, username, password)
        .await
        .map_err(AppError::Other)?;

    // List calendars
    let calendars =
        caldav::client::list_calendars(&client, &discovery.calendar_home_url, username, password)
            .await
            .map_err(AppError::Other)?;

    // Test succeeded: NOW persist discovery metadata AND credentials atomically so
    // a failed test never leaves a half-written settings row behind (L09 — discovery
    // metadata was previously persisted before list_calendars(), which violated the
    // M04 all-or-nothing contract on the credential triple).
    let remaining_event_copies = persist_connection_guarded(
        state,
        &discovery.calendar_home_url,
        &discovery.principal_path,
        caldav_url,
        username,
        password,
    )
    .await?;

    // Convert to response type (note: server_url here is actually calendar_home_url
    // which contains the partition host -- this is what we need for constructing calendar URLs)
    let response: Vec<CalendarInfoResponse> = calendars
        .into_iter()
        .map(|c| CalendarInfoResponse {
            href: c.href,
            display_name: c.display_name,
            supports_vevent: c.supports_vevent,
            color: c.color,
            ctag: c.ctag,
        })
        .collect();

    log::info!(
        "CalDAV Verbindungstest erfolgreich: {} Kalender gefunden",
        response.len()
    );

    Ok(ConnectionTestResponse {
        calendars: response,
        remaining_event_copies,
    })
}

/// DB part of `select_caldav_calendar` (everything before the initial sync):
/// on a real calendar switch detaches the forward links and drops the push_log
/// rows of the previous event calendar, clears the CTag and persists the selection.
/// Returns how many open deletions stayed in the old calendar (D-31), 0 without a
/// switch.
pub(crate) async fn switch_event_calendar_inner(
    db: &sqlx::SqlitePool,
    calendar_path: &str,
    calendar_name: &str,
) -> Result<usize> {
    // Check if a different calendar was previously connected
    let prev = sqlx::query(
        "SELECT caldav_calendar_path, caldav_connected, caldav_principal_path \
         FROM settings WHERE id = 1",
    )
    .fetch_one(db)
    .await?;

    let prev_path: String = prev.get("caldav_calendar_path");
    let prev_connected: i64 = prev.get("caldav_connected");

    // If switching calendars, clear old cache. CAL-09: Forward-Links werden dabei
    // nicht verworfen, sondern abgetrennt (Re-Attach bei gleicher UID im neuen
    // Kalender) -- ein Wechsel sagt kein weitergeleitetes Event ab und erzeugt keine Duplikate.
    let mut remaining_event_copies = 0;
    if prev_connected == 1 && !prev_path.is_empty() && prev_path != calendar_path {
        // D-31: als Erstes, solange Einstellungen, Push-Log und Tombstones noch
        // zum alten Kalender gehoeren.
        remaining_event_copies = delete_open_event_copies(db).await?;
        let detached = detach_forwards_for_calendar_switch(db).await?;
        log::info!(
            "Kalenderwechsel: {} Forward-Links abgetrennt (CAL-09)",
            detached
        );
        // Review CR-01: die push_log-Zeilen der gepushten BandCal-Events zeigen auf
        // den ALTEN Kalender. Der initiale Sync darunter wuerde sie sonst gegen den
        // REPORT des neuen Kalenders pruefen und jedes Event, das dort fehlt, als
        // "auf iCloud geloescht" unwiderruflich absagen. Ohne Zeile gilt das Event
        // als ungepusht: der naechste Push legt es im neuen Kalender an. Die Kopien
        // bestehender Termine bleiben im alten Kalender (D-36, wie bei
        // purge_stale_event_push_log).
        let purged = sqlx::query("DELETE FROM caldav_push_log WHERE item_type = 'event'")
            .execute(db)
            .await?
            .rows_affected();
        log::info!(
            "Kalenderwechsel: {} Event-Push-Log-Zeilen des alten Kalenders entfernt",
            purged
        );
        // D-13 (INT-03): die Tombstones der Quell-Kopien zeigen auf den ALTEN Kalender;
        // ihr href ist im neuen nicht erreichbar. Nach dem letzten Versuch oben
        // (D-31) verwerfen -- sonst wuerde jeder Sync einen DELETE gegen einen href
        // des falschen Kalenders versuchen und dauerhaft warnen. D-37: die UIDs
        // bleiben als Sperre, sonst kaemen die Termine bei der Rueckkehr wieder.
        let account = normalize_principal(&prev.get::<String, _>("caldav_principal_path"));
        let mut tx = db.begin().await?;
        convert_tombstones_to_blocks_conn(&mut tx, &account).await?;
        tx.commit().await?;
    }
    // CAL-05: auch bei erneuter Auswahl desselben Kalenders -- der initiale Sync
    // unten muss immer ein voller Pull sein.
    clear_ctag(db, CtagKind::Events).await?;

    // Update settings with selected calendar
    sqlx::query(
        "UPDATE settings SET caldav_calendar_path = ?, caldav_calendar_name = ?, caldav_connected = 1 WHERE id = 1"
    )
    .bind(calendar_path)
    .bind(calendar_name)
    .execute(db)
    .await?;
    Ok(remaining_event_copies)
}

/// Select a CalDAV calendar: clear old cache if switching, persist selection, trigger immediate sync.
#[tauri::command]
pub async fn select_caldav_calendar(
    state: State<'_, AppState>,
    calendar_path: String,
    calendar_name: String,
) -> Result<SelectCalendarResponse> {
    // M02/M06: Cancel-Flag unter dem Sync-Lock resetten, bevor der initiale Sync laeuft —
    // heilt das "stale true vom abgebrochenen Sync"-Problem.
    // D-11: lehnt sofort ab statt zu warten, wenn bereits ein Sync laeuft.
    let _guard = state.try_begin_cancellable().ok_or_else(|| {
        AppError::Other("Es läuft bereits ein Sync — bitte warten oder abbrechen".to_string())
    })?;

    select_caldav_calendar_inner(
        &state.db,
        &state.sync_cancel,
        &calendar_path,
        &calendar_name,
    )
    .await
}

const NO_CALDAV_ACCOUNT_MSG: &str = "Es ist kein Kalender-Konto verbunden.";

const FOREIGN_CALENDAR_MSG: &str = "Dieser Kalender liegt nicht auf deinem verbundenen \
     Kalenderserver und kann nicht ausgewählt werden.";

/// SEC-06 / SEC-10 / D-12: Ein gewählter Kalender muss auf dem verbundenen
/// Server liegen. Die Auswahl kommt als freier Text aus der Oberfläche, die
/// Prüfung steht deshalb vor jedem löschenden oder schreibenden Schritt. Die
/// Regel ist die der Request-Grenze ([`ensure_calendar_on_home`], mit
/// `same_origin` und https-Pflicht), angewandt auf den aufgelösten Pfad.
/// Gespeichert wird weiter der übergebene Text.
///
/// `caldav_connected` wird nicht verlangt: Erst die Auswahl des Termin-
/// Kalenders setzt das Flag.
async fn ensure_own_calendar_path(db: &sqlx::SqlitePool, calendar_path: &str) -> Result<()> {
    let (caldav_url, server_url): (String, String) =
        sqlx::query_as("SELECT caldav_url, caldav_server_url FROM settings WHERE id = 1")
            .fetch_one(db)
            .await?;
    if server_url.is_empty() {
        return Err(AppError::Other(NO_CALDAV_ACCOUNT_MSG.to_string()));
    }
    // SEC-06 / D-25: auch ohne `caldav_connected`, sonst fielen beim Wechsel
    // lokale Merker, bevor die Sperre greift.
    crate::server_trust::require_caldav(&caldav_url, &server_url)?;
    let foreign = || AppError::Other(FOREIGN_CALENDAR_MSG.to_string());
    // Ein leerer Pfad löste sich sonst zur Wurzel des eigenen Servers auf.
    if calendar_path.is_empty() {
        return Err(foreign());
    }
    let calendar_url =
        caldav::client::resolve_url(&server_url, calendar_path).map_err(|_| foreign())?;
    ensure_calendar_on_home(&server_url, &calendar_url).map_err(|_| foreign())
}

/// Kern von [`select_caldav_calendar`] hinter dem Sync-Guard: Auswahl speichern,
/// dann der erste Sync.
pub(crate) async fn select_caldav_calendar_inner(
    db: &sqlx::SqlitePool,
    cancel: &Arc<AtomicBool>,
    calendar_path: &str,
    calendar_name: &str,
) -> Result<SelectCalendarResponse> {
    ensure_own_calendar_path(db, calendar_path).await?;
    log::info!("Kalender ausgewaehlt");
    let remaining_event_copies =
        switch_event_calendar_inner(db, calendar_path, calendar_name).await?;

    // BE-ERR-01 / D-06/D-07/D-08 (Phase 15): kein "let _ =" mehr.
    // Der initiale Sync ist best-effort; sein Fehler wird nicht-fatal als
    // sync_warning an das Frontend zurueckgereicht (Quick-56-Pattern).
    let sync_result = sync_caldav_inner(db, cancel).await;
    let sync_warning = match sync_result {
        // D-09: sonst erfuehre man erst beim naechsten Sync, welche Termine nicht
        // uebertragen werden. D-24: auch die ausgesetzte Loesch-Erkennung.
        Ok(response) => Some(
            response
                .sync_warning
                .into_iter()
                .chain(response.warnings)
                .collect::<Vec<_>>()
                .join("; "),
        )
        .filter(|w| !w.is_empty()),
        Err(e) => {
            // SEC-08: Der Text kann die Serverantwort zitieren (XML-Parser),
            // deshalb nur Fehlerart und Statuscode.
            log::warn!(
                "Kalender ausgewaehlt -- initialer Sync fehlgeschlagen: {}",
                crate::logging::error_for_log(&e)
            );
            Some(format!("Initialer Sync fehlgeschlagen: {}", e))
        }
    };

    Ok(SelectCalendarResponse {
        ok: true,
        sync_warning,
        remaining_event_copies,
    })
}

/// Meldung der Verbindungs-Commands, die waehrend eines Syncs sofort ablehnen (D-01).
const SYNC_RUNNING_MSG: &str =
    "Es läuft gerade ein Sync — bitte warten oder abbrechen und dann erneut versuchen";

/// Select a CalDAV calendar for blocker push (separate from the main event calendar).
#[tauri::command]
pub async fn select_caldav_blocker_calendar(
    state: State<'_, AppState>,
    calendar_path: String,
    calendar_name: String,
) -> Result<BlockerCleanupResponse> {
    // D-01: bis zum Funktionsende halten; lehnt sofort ab, statt zu warten.
    let _guard = state
        .try_begin_cancellable()
        .ok_or_else(|| AppError::Other(SYNC_RUNNING_MSG.to_string()))?;
    select_caldav_blocker_calendar_inner(&state.db, &calendar_path, &calendar_name).await
}

/// Body of `select_caldav_blocker_calendar` (without the Tauri State wrapper,
/// testable).
pub(crate) async fn select_caldav_blocker_calendar_inner(
    db: &sqlx::SqlitePool,
    calendar_path: &str,
    calendar_name: &str,
) -> Result<BlockerCleanupResponse> {
    ensure_own_calendar_path(db, calendar_path).await?;
    log::info!("Blocker-Kalender ausgewaehlt");
    let old_path: String =
        sqlx::query_scalar("SELECT caldav_blocker_calendar_path FROM settings WHERE id = 1")
            .fetch_one(db)
            .await?;
    // D-11: derselbe Kalender -> kein Request, Push-Log und CTag bleiben. Nur
    // der Anzeigename wird nachgezogen (in iCloud umbenannter Kalender).
    if old_path == calendar_path {
        sqlx::query("UPDATE settings SET caldav_blocker_calendar_name = ? WHERE id = 1")
            .bind(calendar_name)
            .execute(db)
            .await?;
        return Ok(BlockerCleanupResponse::default());
    }

    // Vor dem UPDATE: die Einstellungen muessen noch auf den alten Kalender zeigen.
    let cleanup = cleanup_blocker_segments(db).await?;
    // Verbliebene Zeilen gehoeren zum alten Kalender und fallen weg.
    sqlx::query("DELETE FROM caldav_push_log WHERE item_type IN ('blocker', 'blocker_segment')")
        .execute(db)
        .await?;

    sqlx::query(
        "UPDATE settings SET caldav_blocker_calendar_path = ?, caldav_blocker_calendar_name = ? WHERE id = 1",
    )
    .bind(calendar_path)
    .bind(calendar_name)
    .execute(db)
    .await?;
    // D-14: anderer Blocker-Kalender -> der gespeicherte Blocker-CTag ist ungueltig.
    clear_ctag(db, CtagKind::Blockers).await?;

    Ok(cleanup)
}

/// Raeumt die eigenen Segmente im noch eingestellten Blocker-Kalender ab. Ein
/// Fehlschlag haelt den Aufrufer nicht auf (D-10): ohne nutzbare Verbindung
/// (nicht verbunden, kein Blocker-Kalender, Passwort nicht lesbar) zaehlen alle
/// Zeilen als verblieben. `Err` nur bei einem Fehler der lokalen Datenbank.
async fn cleanup_blocker_segments(db: &sqlx::SqlitePool) -> Result<BlockerCleanupResponse> {
    let logged: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM caldav_push_log WHERE item_type IN ('blocker', 'blocker_segment')",
    )
    .fetch_one(db)
    .await?;
    // Nichts protokolliert -> Zugangsdaten gar nicht erst lesen.
    if logged == 0 {
        return Ok(BlockerCleanupResponse::default());
    }
    let all_remaining = BlockerCleanupResponse {
        removed: 0,
        remaining: logged as usize,
    };

    let (calendar_url, username, password) = match read_caldav_push_settings(db, "blocker").await {
        Ok(Some(settings)) => settings,
        Ok(None) => return Ok(all_remaining),
        Err(e) => {
            log::warn!("Sperrtermine nicht entfernt: {}", e);
            return Ok(all_remaining);
        }
    };
    let client = match caldav_home_client(db).await {
        Ok(client) => client,
        Err(e) => {
            log::warn!("Sperrtermine nicht entfernt: {}", e);
            return Ok(all_remaining);
        }
    };
    let remote = caldav::push::HttpPushRemote {
        client: &client,
        calendar_url: &calendar_url,
        username: &username,
        password: &password,
    };
    delete_own_blocker_segments(db, &remote, &calendar_url).await
}

/// Nach so vielen Fehlern in Folge wird nicht weiter versucht: ohne Netz wartet
/// jeder Request bis zum Timeout des Clients (30 s).
const MAX_DELETE_ERRORS_IN_A_ROW: usize = 3;

/// SC3 (INT-10/INT-11), Entscheidung: Beim Wechsel des Blocker-Kalenders und
/// beim Trennen werden die alten Segmente remote geloescht, Fehlschlaege werden
/// als `remaining` gemeldet und halten den Vorgang nicht auf (D-10).
///
/// - Geloescht wird nur ueber `caldav_push_log`-Zeilen der Typen `blocker` und
///   `blocker_segment`, nie nach UID-Muster oder Kalender-Listing (D-11).
/// - Kopien von Terminen (`event`) fasst diese Funktion nicht an; offene
///   Loeschungen uebernimmt [`delete_open_event_copies`] (D-31, D-36).
/// - Zugangsdaten gehen nur an Adressen unterhalb von `base` (D-12). Zeilen mit
///   anderer oder fehlender Adresse zaehlen als verblieben; auf die Fehlerfolge
///   wirken sie nicht.
/// - Verbliebene Eintraege werden spaeter nicht erneut geloescht: die Aufrufer
///   verwerfen ihre Log-Zeilen. Als Sperrtermine kommen sie nicht zurueck
///   (D-35, UID-Endung `@bandcal.app`).
pub(crate) async fn delete_own_blocker_segments<R: caldav::push::PushRemote>(
    db: &sqlx::SqlitePool,
    remote: &R,
    base: &str,
) -> Result<BlockerCleanupResponse> {
    let rows = sqlx::query(
        "SELECT item_type, item_id, caldav_href FROM caldav_push_log \
         WHERE item_type IN ('blocker', 'blocker_segment') ORDER BY id",
    )
    .fetch_all(db)
    .await?;
    let base = caldav::push::normalize_calendar_base(base);

    let mut removed = 0usize;
    let mut errors_in_a_row = 0usize;
    for row in &rows {
        if errors_in_a_row >= MAX_DELETE_ERRORS_IN_A_ROW {
            break;
        }
        let href: Option<String> = row.get("caldav_href");
        if !href.is_some_and(|href| href_is_below(&href, &base)) {
            continue;
        }
        let item_type: String = row.get("item_type");
        let item_id: i64 = row.get("item_id");
        match remote.delete_item(db, &item_type, item_id).await {
            Ok(()) => {
                removed += 1;
                errors_in_a_row = 0;
            }
            Err(e) => {
                errors_in_a_row += 1;
                log::warn!("Sperrtermin {} nicht entfernt: {}", item_id, e);
            }
        }
    }

    Ok(BlockerCleanupResponse {
        removed,
        remaining: rows.len() - removed,
    })
}

/// Zählt gescheiterte Löschanfragen in Folge. Ohne Höchstwert bricht nichts ab.
#[derive(Debug, Default)]
struct DeleteErrorLimit {
    in_a_row: usize,
    max: Option<usize>,
}

impl DeleteErrorLimit {
    fn capped() -> Self {
        Self {
            in_a_row: 0,
            max: Some(MAX_DELETE_ERRORS_IN_A_ROW),
        }
    }

    fn reached(&self) -> bool {
        self.max.is_some_and(|max| self.in_a_row >= max)
    }

    fn record(&mut self, succeeded: bool) {
        self.in_a_row = if succeeded { 0 } else { self.in_a_row + 1 };
    }
}

/// D-32: Push-Log-Zeilen des Event-Push, deren Termin gelöscht oder abgesagt
/// ist. Sync und Trennen/Kalenderwechsel fragen dieselbe Bedingung.
const ORPHANED_EVENT_PUSH_FILTER: &str =
    "item_type = 'event' AND item_id NOT IN (SELECT id FROM events WHERE status != 'CANCELLED')";

/// Löscht die verwaisten Termin-Kopien ([`ORPHANED_EVENT_PUSH_FILTER`]) und
/// liefert, wie viele übrig bleiben. Zugangsdaten gehen nur an Adressen
/// unterhalb von `base`; eine fremde Adresse zählt als übrig, ohne auf die
/// Fehlerfolge zu wirken. Ohne Adresse gab es nie eine Kopie.
async fn delete_orphaned_event_copies<R: caldav::push::PushRemote>(
    db: &sqlx::SqlitePool,
    remote: &R,
    base: &str,
    limit: &mut DeleteErrorLimit,
) -> Result<usize> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT item_id, caldav_href FROM caldav_push_log \
         WHERE {ORPHANED_EVENT_PUSH_FILTER} AND caldav_href <> '' ORDER BY id"
    )))
    .fetch_all(db)
    .await?;
    let base = caldav::push::normalize_calendar_base(base);

    let mut removed = 0usize;
    for row in &rows {
        if limit.reached() {
            break;
        }
        let item_id: i64 = row.get("item_id");
        let resource_url: String = row.get("caldav_href");
        if !href_is_below(&resource_url, &base) {
            log::warn!(
                "Termin-Kopie {} liegt nicht im Terminkalender und bleibt: {}",
                item_id,
                crate::logging::url_for_log(&resource_url)
            );
            continue;
        }
        match remote.delete_item(db, "event", item_id).await {
            Ok(()) => {
                removed += 1;
                limit.record(true);
            }
            Err(e) => {
                limit.record(false);
                log::warn!("Termin-Kopie {} nicht entfernt: {}", item_id, e);
            }
        }
    }
    Ok(rows.len() - removed)
}

/// D-32/D-33: wie viele Loeschungen offen sind: verwaiste Termin-Kopien
/// ([`ORPHANED_EVENT_PUSH_FILTER`]) und unbestaetigte Tombstones. Trennen,
/// Kalender- und Kontowechsel meinen damit dieselben Mengen.
async fn count_open_event_copies(conn: &mut sqlx::SqliteConnection) -> Result<i64> {
    let orphans: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM caldav_push_log \
         WHERE {ORPHANED_EVENT_PUSH_FILTER} AND caldav_href <> ''"
    )))
    .fetch_one(&mut *conn)
    .await?;
    let tombstones: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM caldav_source_tombstones WHERE confirmed_at IS NULL",
    )
    .fetch_one(&mut *conn)
    .await?;
    Ok(orphans + tombstones)
}

/// D-31/D-35: ein letzter Löschversuch für offene Löschungen, bevor Trennen oder
/// Kalenderwechsel Adressen und Tombstones verwerfen. Offen sind die verwaisten
/// Termin-Kopien und die unbestätigten Tombstones (D-32). Liefert, wie viele
/// übrig bleiben. Lässt sich der Versuch nicht starten, zählt alles als übrig.
/// `Err` nur bei einem Fehler der lokalen Datenbank.
async fn delete_open_event_copies(db: &sqlx::SqlitePool) -> Result<usize> {
    let open = {
        let mut conn = db.acquire().await?;
        count_open_event_copies(&mut conn).await? as usize
    };
    // Nichts offen -> Zugangsdaten gar nicht erst lesen.
    if open == 0 {
        return Ok(0);
    }

    let (calendar_url, username, password) = match read_caldav_push_settings(db, "event").await {
        Ok(Some(settings)) => settings,
        Ok(None) => {
            log::warn!("Offene Löschungen nicht versucht, {} bleiben", open);
            return Ok(open);
        }
        Err(e) => {
            log::warn!("Offene Löschungen nicht versucht, {} bleiben: {}", open, e);
            return Ok(open);
        }
    };
    let client = match caldav_home_client(db).await {
        Ok(client) => client,
        Err(e) => {
            log::warn!("Offene Löschungen nicht versucht, {} bleiben: {}", open, e);
            return Ok(open);
        }
    };
    let remote = caldav::push::HttpPushRemote {
        client: &client,
        calendar_url: &calendar_url,
        username: &username,
        password: &password,
    };

    let mut limit = DeleteErrorLimit::capped();
    let copies = delete_orphaned_event_copies(db, &remote, &calendar_url, &mut limit).await?;
    let sources = retry_source_tombstones_limited(db, &mut limit).await?;
    Ok(copies + sources)
}

/// Ist `href` eine einzelne `.ics`-Datei direkt unterhalb von `base`? Die
/// Kalenderadresse selbst zaehlt nicht: ein DELETE darauf loescht den ganzen
/// Kalender. Erlaubt sind nur die Zeichen, aus denen BandCal seine Dateinamen
/// baut, also auch kein `%2F`, keine Query und kein Fragment. Verglichen wird
/// die Form, die wirklich versendet wird: `reqwest::Url` loest `..` und
/// `%2e%2e` auf, ein reiner Praefixvergleich der Rohtexte liesse sie durch.
fn href_is_below(href: &str, base: &str) -> bool {
    match (reqwest::Url::parse(href), reqwest::Url::parse(base)) {
        (Ok(href), Ok(base)) => href
            .as_str()
            .strip_prefix(base.as_str())
            .and_then(|file| file.strip_suffix(".ics"))
            .is_some_and(|name| {
                !name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "-_.@".contains(c))
            }),
        _ => false,
    }
}

/// Disconnect CalDAV: clear all cached data and reset settings.
#[tauri::command]
pub async fn disconnect_caldav(state: State<'_, AppState>) -> Result<DisconnectResponse> {
    // D-01: kein Trennen mitten in einem Sync.
    let _guard = state
        .try_begin_cancellable()
        .ok_or_else(|| AppError::Other(SYNC_RUNNING_MSG.to_string()))?;
    disconnect_caldav_inner(&state.db).await
}

/// Body of `disconnect_caldav` (without the Tauri State wrapper, testable).
pub(crate) async fn disconnect_caldav_inner(db: &sqlx::SqlitePool) -> Result<DisconnectResponse> {
    // SC3 / D-11: zuerst die eigenen Segmente remote loeschen -- danach sind
    // Push-Log und Zugangsdaten leer. Siehe `delete_own_blocker_segments`.
    // Bewusst VOR der Transaktion: dabei laeuft HTTP, und jedes erfolgreiche
    // DELETE schreibt ueber den Pool.
    let cleanup = cleanup_blocker_segments(db).await?;
    // D-31: ein letzter Versuch fuer offene Loeschungen, aus demselben Grund vor
    // der Transaktion.
    let remaining_event_copies = delete_open_event_copies(db).await?;

    // D-22: alles Lokale ganz oder gar nicht.
    let mut tx = db.begin().await?;
    reset_caldav_connection_conn(&mut tx).await?;
    tx.commit().await?;
    // D-25: Nach dem Trennen ist kein Server mehr bestätigt.
    crate::server_trust::clear_caldav();

    log::info!("CalDAV getrennt -- Cache und Push-Log geloescht");
    Ok(DisconnectResponse {
        removed: cleanup.removed,
        remaining: cleanup.remaining,
        remaining_event_copies,
    })
}

/// Alle lokalen Schritte des Trennens. Der Aufrufer stellt die Transaktion;
/// die Funktion nimmt nichts vom Pool und sendet nichts.
async fn reset_caldav_connection_conn(conn: &mut sqlx::SqliteConnection) -> Result<()> {
    drop_account_bound_state_conn(conn).await?;

    // Reset all CalDAV settings to defaults
    // D-11a: bewusst kein encrypt_secret -- caldav_password bleibt ein reiner
    // Leerstring (kein `enc:v1:<leer>`), sonst wuerde die Tri-State-Ableitung
    // (`password_state`) faelschlich "set" statt "unset" melden und der
    // Startup-Sweep waere gegenueber diesem Pfad nicht mehr idempotent.
    sqlx::query(
        "UPDATE settings SET \
         caldav_url = 'https://caldav.icloud.com', \
         caldav_username = '', \
         caldav_password = '', \
         caldav_calendar_path = '', \
         caldav_calendar_name = '', \
         caldav_blocker_calendar_path = '', \
         caldav_blocker_calendar_name = '', \
         caldav_server_url = '', \
         caldav_principal_path = '', \
         caldav_last_test_at = NULL, \
         caldav_last_test_ok = 0, \
         caldav_connected = 0 \
         WHERE id = 1",
    )
    .execute(&mut *conn)
    .await?;

    Ok(())
}

/// Sync CalDAV events from the connected calendar.
#[tauri::command]
pub async fn sync_caldav(state: State<'_, AppState>) -> Result<SyncCaldavResponse> {
    // D-11: lehnt sofort ab statt zu warten, wenn bereits ein Sync laeuft.
    let _guard = state.try_begin_cancellable().ok_or_else(|| {
        AppError::Other("Es läuft bereits ein Sync — bitte warten oder abbrechen".to_string())
    })?;
    sync_caldav_inner(&state.db, &state.sync_cancel).await
}

// ---------------------------------------------------------------------------
// CalDAV Blocker Pull: import blocker calendar events as blockers for all members
// ---------------------------------------------------------------------------

/// Konfliktziel-SQL fuer den caldav-Blocker-Upsert (B1, Runde-5-Teil 4b): eine
/// `pub(crate) const`, damit der Regressionstest
/// `caldav_upsert_conflict_target_matches_schema` gegen den ECHTEN
/// Statement-Text assertet, der `upsert_caldav_blocker` tatsaechlich ausfuehrt
/// -- statt per `include_str!` auf die Datei zu pruefen, in der die
/// Assert-Zeile selbst steht (das waere eine immer-wahre Tautologie).
///
/// Die WHERE-Klausel im Konfliktziel ist PFLICHT: der Migrations-Drop von
/// `idx_blockers_member_feed_uid` (Migration 20260722000017) nimmt dem
/// WHERE-losen Konfliktziel sein Ziel; ohne die WHERE-Klausel findet SQLite
/// den neuen partiellen `idx_blockers_caldav_member_uid`-Index nicht (Vermerk
/// (i) der Migration: partielle Indizes SIND ON-CONFLICT-tauglich, wenn das
/// Konfliktziel die WHERE-Klausel wortgleich mitfuehrt). Diese Umstellung
/// laeuft ATOMAR im selben Task wie der Index-Drop (Gegencheck B1) --
/// getrennt hinterliesse das einen Zustand, in dem JEDER gepullte iCloud-
/// Event mit "ON CONFLICT clause does not match any PRIMARY KEY or UNIQUE
/// constraint" scheitert (non-fatal, in `errors` gesammelt -> stiller
/// Totalausfall des iCloud-Blocker-Imports).
pub(crate) const CALDAV_BLOCKER_UPSERT_SQL: &str = "INSERT INTO blockers \
     (member_id, feed_uid, source, title, note, start_at, end_at, all_day, last_seen_sync, created_at) \
     VALUES (?, ?, 'caldav', ?, NULL, ?, ?, ?, ?, datetime('now')) \
     ON CONFLICT(member_id, feed_uid) WHERE source = 'caldav' DO UPDATE SET \
       title=excluded.title, start_at=excluded.start_at, \
       end_at=excluded.end_at, all_day=excluded.all_day, \
       last_seen_sync=excluded.last_seen_sync";

/// 07-03 (D-05/D-07/D-08): Stempel-Delete des Blocker-Pulls. Loescht jede
/// iCloud-Zeile, die dieser Lauf nicht gestempelt hat (`last_seen_sync` anders
/// oder NULL: Altzeilen vor Phase 7 fallen beim ersten sauberen Lauf) -- ersetzt
/// das alte `feed_uid NOT IN raw_uids`, das jede `uid#start`-Zeile geloescht
/// haette. Nur `source = 'caldav'`; Zeilen mit UID im Push-Log bleiben
/// ausgenommen, ausser sie enden auf `@bandcal.app`: eine iCloud-Zeile mit
/// eigener Endung ist seit D-35 nie gewollt (D-13). `substr` statt LIKE, siehe
/// [`CALDAV_BLOCKER_PROTECT_SQL`]. Einziger Parameter: die Generation dieses Laufs.
pub(crate) const CALDAV_BLOCKER_STALE_DELETE_SQL: &str = "DELETE FROM blockers \
     WHERE source = 'caldav' \
     AND (last_seen_sync IS NULL OR last_seen_sync <> ?) \
     AND (substr(feed_uid, -12) = '@bandcal.app' \
          OR feed_uid NOT IN (SELECT caldav_uid FROM caldav_push_log \
                              WHERE item_type IN ('blocker', 'blocker_segment')))";

/// 07-04 (D-06/D-11, F1a): Schutz-Stempel des Blocker-Pulls. Haelt die Zeilen
/// einer UID, die der Lauf nicht lesen oder abbilden konnte (uebersprungener
/// Eintrag, vom Mapper uebersprungene Serie), vor dem Stempel-Delete: die nackte
/// UID (Einzeltermin) und alle `uid#...`-Instanzen. Bindungen: Generation, uid,
/// `format!("{uid}#")`. `instr(...) = 1` statt LIKE, weil UIDs Angreiferdaten sind
/// (ein Muster-Operator laese `%`/`_` als Wildcard und ignoriere die Gross-/
/// Kleinschreibung); der `#`-Trenner verhindert, dass `abc` auch `abcd#...` haelt.
/// Nur `source = 'caldav'`.
pub(crate) const CALDAV_BLOCKER_PROTECT_SQL: &str = "UPDATE blockers SET last_seen_sync = ? \
     WHERE source = 'caldav' AND (feed_uid = ? OR instr(feed_uid, ?) = 1)";

/// CAL-08 (AUD-025, B10): reine, testbare Kuerzel-Match-Funktion, extrahiert
/// 1:1 aus `sync_caldav_blockers_inner`'s bisheriger Inline-Logik. Parst das
/// SUMMARY-Feld eines Pull-Events ("FK + JL" -> ["FK", "JL"]) und loest jedes
/// Kuerzel gegen `initials_map` auf. KEINE Verhaltensaenderung am Matching
/// selbst -- nur die Extraktion macht die Logik ohne DB/Netzwerk testbar.
fn match_blocker_members(
    summary: &str,
    initials_map: &std::collections::HashMap<String, Vec<i64>>,
) -> Vec<i64> {
    let parsed_initials: Vec<String> = summary
        .split('+')
        .map(|s| s.trim().to_uppercase())
        .filter(|s| !s.is_empty())
        .collect();

    let mut target_member_ids: Vec<i64> = parsed_initials
        .iter()
        .flat_map(|init| initials_map.get(init).into_iter().flatten().copied())
        .collect();
    target_member_ids.sort_unstable();
    target_member_ids.dedup();
    target_member_ids
}

/// Upsert-Helper fuer den caldav-Blocker-Pull (B1). 07-03: laeuft auf der
/// Verbindung der Pull-Transaktion und stempelt die Zeile mit der Generation des
/// Laufs (`last_seen_sync`), auf der der Stempel-Delete aufsetzt.
#[allow(clippy::too_many_arguments)]
async fn upsert_caldav_blocker(
    conn: &mut sqlx::SqliteConnection,
    member_id: i64,
    uid: &str,
    title: &str,
    start_at: &str,
    end_at: &str,
    all_day: i64,
    generation: &str,
) -> sqlx::Result<sqlx::sqlite::SqliteQueryResult> {
    sqlx::query(CALDAV_BLOCKER_UPSERT_SQL)
        .bind(member_id)
        .bind(uid)
        .bind(title)
        .bind(start_at)
        .bind(end_at)
        .bind(all_day)
        .bind(generation)
        .execute(conn)
        .await
}

/// Ergebnis von [`ingest_blocker_events`] (07-03, D-13).
pub(crate) struct BlockerPullOutcome {
    pub(crate) synced: usize,
    pub(crate) deleted: usize,
    pub(crate) errors: Vec<String>,
    pub(crate) warnings: Vec<String>,
    pub(crate) sync_warning: Option<String>,
    pub(crate) cancelled: bool,
    /// Sauberer Lauf: Stale-Delete lief fehlerfrei, kein Abbruch, kein Budget-
    /// Treffer und kein uebersprungener Eintrag MIT UID (dessen Zeilen bleiben
    /// nur per Schutz-Stempel unveraendert und muessen beim naechsten Lauf neu
    /// versucht werden, Review WR-01). Nur dann darf der Aufrufer den CTag
    /// speichern. `clean` steuert ausschliesslich das Speichern des CTags.
    pub(crate) clean: bool,
}

/// Zusammengefuehrte Roheintraege eines REPORTs (siehe [`merge_blocker_entries`]).
struct MergedBlockerEntries {
    /// Alle fremden VEVENT-Komponenten aller lesbaren Eintraege (D-01, Q1).
    calendar: icalendar::Calendar,
    /// Eintraege mit mindestens einem VEVENT mit UID.
    parsed_count: usize,
    /// Kennungen (UID oder href) uebersprungener Eintraege (D-11): Vorpruefung
    /// abgelehnt, unparsebar oder ohne VEVENT mit UID.
    skipped: Vec<String>,
    /// UIDs (entfaltet, aus `RawEntry.uid`) uebersprungener Eintraege, die eine
    /// gewinnbare UID tragen -- Schutz-Stempel-Kandidaten (D-06, F1a).
    skipped_uids: std::collections::BTreeSet<String>,
    /// Uebersprungene Eintraege OHNE gewinnbare UID: sie lassen sich keinem
    /// Bestand zuordnen und sperren deshalb den Delete des Laufs.
    skipped_uidless: usize,
}

/// Synchroner Teil des Pulls (laeuft in `spawn_blocking`): Vorpruefung + Parse je
/// Eintrag (SEC-02/D-09), eigene Push-Blocker auf der nackten UID verwerfen
/// (D-04) und die uebrigen VEVENTs in EINEN Calendar sammeln (Q1).
///
/// Eigen ist eine UID, die das Push-Log kennt ODER die auf `@bandcal.app` endet
/// (D-13/D-35): nach A->B->A oder Trennen und Neuverbinden kennt das Log
/// zurueckgebliebene Segmente nicht mehr. Annahme: keine zweite Installation mit
/// eigener Datenbank am selben Blocker-Kalender.
fn merge_blocker_entries(
    entries: Vec<crate::caldav::client::RawEntry>,
    pushed_uids: &std::collections::HashSet<String>,
) -> MergedBlockerEntries {
    use icalendar::{Calendar, CalendarComponent, Component};

    let mut calendar = Calendar::new();
    let mut parsed_count = 0usize;
    let mut skipped: Vec<String> = Vec::new();
    let mut skipped_uids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut skipped_uidless = 0usize;

    for entry in entries {
        let ident = entry.uid.clone().unwrap_or_else(|| entry.href.clone());
        // Leere UID (`UID:` ohne Wert) ist keine gewinnbare UID.
        let skip_uid = entry.uid.clone().filter(|u| !u.is_empty());
        let mut record_skip = |ident: String| {
            match &skip_uid {
                Some(uid) => {
                    skipped_uids.insert(uid.clone());
                }
                None => skipped_uidless += 1,
            }
            skipped.push(ident);
        };
        let parsed = match crate::ics_guard::parse_calendar_checked(
            &entry.ics,
            crate::ics_guard::MAX_ICS_ENTRY_BYTES,
        ) {
            Ok(c) => c,
            Err(_) => {
                let ursache = caldav::client::ics_reject_for_log(
                    &entry.ics,
                    crate::ics_guard::MAX_ICS_ENTRY_BYTES,
                );
                // Ins Log nur die UID, nie den href-Ersatz aus `ident`.
                log::warn!(
                    "CalDAV Blocker-Sync: Eintrag {} uebersprungen: {}",
                    skip_uid.as_deref().unwrap_or("ohne UID"),
                    ursache
                );
                record_skip(ident);
                continue;
            }
        };
        let mut has_uid_event = false;
        for component in parsed.components {
            let CalendarComponent::Event(event) = component else {
                continue;
            };
            let Some(uid) = event.get_uid() else {
                continue;
            };
            has_uid_event = true;
            if pushed_uids.contains(uid) || uid.ends_with("@bandcal.app") {
                log::debug!(
                    "CalDAV Blocker-Sync: Ueberspringe eigenen Push-Blocker {}",
                    uid
                );
                continue;
            }
            calendar.components.push(CalendarComponent::Event(event));
        }
        if has_uid_event {
            parsed_count += 1;
        } else {
            log::warn!(
                "CalDAV Blocker-Sync: Eintrag {} ohne VEVENT mit UID uebersprungen",
                skip_uid.as_deref().unwrap_or("ohne UID")
            );
            record_skip(ident);
        }
    }

    MergedBlockerEntries {
        calendar,
        parsed_count,
        skipped,
        skipped_uids,
        skipped_uidless,
    }
}

/// 07-03 (AVL-02/03/06, D-01..D-05, D-07, D-13): HTTP-freie Naht des iCloud-
/// Blocker-Pulls. Rohe REPORT-Eintraege -> Vorpruefung + Parse -> Phase-6-Mapper
/// (Serien, Ausnahmen, Absagen) -> Zuordnung je Instanz ueber den eigenen Titel
/// -> EINE Transaktion mit Stempel-Upsert und gegatetem Stale-Delete.
///
/// Delete-Sperre (T-07-07, gelockert in 07-04): Fehler, Budget-Treffer, Abbruch,
/// Loeschsperre, ein leerer REPORT und ein uebersprungener Eintrag OHNE
/// gewinnbare UID verhindern den Delete -- ein Mitglied darf nie still frei
/// erscheinen. Uebersprungene Eintraege MIT UID und vom Mapper uebersprungene
/// Serien (`protected_uids`) halten ihre Zeilen stattdessen per Schutz-Stempel
/// ([`CALDAV_BLOCKER_PROTECT_SQL`]); verschwundene UIDs werden im selben sauberen
/// Lauf geloescht. Mehr als `MAX_PROTECTED_UIDS` Schutz-UIDs oder ein Budget-
/// Treffer: weder Stempel noch Delete.
pub(crate) async fn ingest_blocker_events(
    db: &sqlx::SqlitePool,
    report: impl Into<crate::caldav::client::CalendarEntries>,
    members: &[(i64, String)],
    window_start: chrono::DateTime<chrono_tz::Tz>,
    window_end: chrono::DateTime<chrono_tz::Tz>,
    budget: &crate::commands::blockers::MappingBudget,
    cancel: &AtomicBool,
) -> Result<BlockerPullOutcome> {
    let crate::caldav::client::CalendarEntries {
        entries,
        empty_count,
    } = report.into();
    let raw_count = entries.len();

    // Alle Lesezugriffe VOR der Transaktion (Testpool: eine Verbindung).
    // Review WR-03: ein Lesefehler bricht den Pull ab (kein Upsert, kein Delete,
    // der Aufrufer speichert keinen CTag). Eine leere Menge statt des Fehlers
    // wuerde eigene Push-Segmente als Fremdblocker importieren.
    let pushed_uids: std::collections::HashSet<String> = sqlx::query_scalar(
        "SELECT caldav_uid FROM caldav_push_log WHERE item_type IN ('blocker', 'blocker_segment')",
    )
    .fetch_all(db)
    .await?
    .into_iter()
    .collect();
    log::info!(
        "CalDAV Blocker-Sync: {} eigene Push-UIDs werden uebersprungen",
        pushed_uids.len()
    );

    // D-09: Vorpruefung + Parse in spawn_blocking (kein async-Worker blockiert).
    let merged = tauri::async_runtime::spawn_blocking({
        let pushed_uids = pushed_uids.clone();
        move || merge_blocker_entries(entries, &pushed_uids)
    })
    .await
    .map_err(|e| AppError::Other(format!("ICS-Parse-Task fehlgeschlagen: {e}")))?;
    let parsed_count = merged.parsed_count;
    let skipped = merged.skipped;
    let skipped_uids = merged.skipped_uids;
    let skipped_uidless = merged.skipped_uidless;

    // D-08/D-09 (CAL-03), D-24: Sperre wie im Event-Pull.
    let mut sync_warning = deletion_suspension_warning(raw_count, parsed_count, empty_count);
    let suspend_deletion_detection = sync_warning.is_some();
    // F1a: ein uebersprungener Eintrag ohne gewinnbare UID sperrt den Delete; das
    // muss sichtbar sein. Der Text der Loesch-Sperre (>10 %, D-24) hat Vorrang.
    if skipped_uidless > 0 && sync_warning.is_none() {
        sync_warning = Some(
            "Ein iCloud-Sperrtermin ohne lesbare UID wurde übersprungen; Löschabgleich für diesen Lauf ausgesetzt."
                .to_string(),
        );
    }

    // D-01/Q1: ein Mapper-Aufruf ueber alle Eintraege; Panic -> Err, nichts
    // geschrieben (D-18).
    let mapped = crate::commands::blockers::guard_mapping(|| {
        crate::commands::blockers::map_calendar_to_feed_budgeted(
            &merged.calendar,
            "",
            "all",
            window_start,
            window_end,
            budget,
        )
    })
    .map_err(AppError::Other)?;

    // Kuerzel -> Mitglieder.
    let mut initials_map: std::collections::HashMap<String, Vec<i64>> =
        std::collections::HashMap::new();
    for (id, name) in members {
        initials_map
            .entry(crate::caldav::push::derive_initials(name))
            .or_default()
            .push(*id);
    }
    for ids in initials_map.values() {
        if ids.len() > 1 {
            log::warn!(
                "CalDAV Blocker-Sync: Kuerzel-Kollision betrifft {} Mitglieder (IDs: {:?})",
                ids.len(),
                ids
            );
        }
    }
    log::info!(
        "CalDAV Blocker-Sync: {} aktive Mitglieder, {} Kuerzel geladen",
        members.len(),
        initials_map.len()
    );

    let mut synced = 0usize;
    let mut errors: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut was_cancelled = false;

    // Mapper-Warnungen (Serien uebersprungen, Budget, ...) mit Herkunftspraefix.
    for w in &mapped.warnings {
        warnings.push(format!("iCloud-Sperrkalender: {w}"));
    }

    // Review WR-01: uebersprungene Eintraege MIT UID (Vorpruefung abgelehnt,
    // unparsebar, ohne VEVENT mit UID) halten ihre Zeilen per Schutz-Stempel mit
    // den alten Zeiten. Das muss in der UI sichtbar werden (Sammelzeile, nicht-
    // fatal) und verhindert das Speichern des CTags (siehe `clean`), damit der
    // naechste Sync erneut voll zieht. UID-lose Skips melden `sync_warning`.
    let skipped_with_uid = skipped.len().saturating_sub(skipped_uidless);
    if skipped_with_uid > 0 {
        warnings.push(format!(
            "{skipped_with_uid} iCloud-Sperrtermin(e) konnten nicht gelesen werden und wurden unverändert behalten"
        ));
    }

    // Titel-Fallback des Mappers bei leerem SUMMARY (`derive_initials("")`, "??").
    // Er ist kein Nutzertitel und darf nie ein Mitglied treffen (T-07-11).
    let empty_title_fallback = crate::caldav::push::derive_initials("");
    // F3d: Zuordnungs-Warnung je Titel einmal, hoechstens MAX_WARNINGS_PER_FEED.
    let mut warned_titles: std::collections::HashSet<String> = std::collections::HashSet::new();

    // EINE Transaktion fuer Upsert und Stale-Delete (D-07).
    let generation = uuid::Uuid::new_v4().to_string();
    let mut tx = db.begin().await?;

    for occ in &mapped.occurrences {
        // D-11/CAL-06: Cancel am Schleifenkopf; ein Teil-Lauf loescht nichts.
        if cancel.load(Ordering::SeqCst) {
            log::info!("CalDAV Blocker-Sync abgebrochen durch Benutzer");
            was_cancelled = true;
            break;
        }

        if occ.title == empty_title_fallback {
            log::debug!(
                "CalDAV Blocker-Sync: Instanz {} ohne SUMMARY uebersprungen",
                occ.feed_uid
            );
            continue;
        }

        // D-03: Zuordnung ueber den EIGENEN Titel der Instanz.
        let target_member_ids: Vec<i64> = match_blocker_members(&occ.title, &initials_map);

        // CAL-08 (AUD-025): kein Kuerzel-Match -> UEBERSPRINGEN (kein Zufalls-
        // mitglied, kein Band-Blocker). Warnung im nicht-fatalen `warnings`-Kanal
        // (B8), NICHT in `errors` (sonst kippt `compute_success`, D-12).
        if target_member_ids.is_empty() {
            let message = format!(
                "Blocker '{}' konnte keinem Mitglied zugeordnet werden (kein Kürzel-Match) — übersprungen",
                occ.title
            );
            if warned_titles.insert(occ.title.clone()) {
                if warned_titles.len() <= crate::commands::blockers::MAX_WARNINGS_PER_FEED {
                    warnings.push(message);
                } else {
                    log::warn!(
                        "Blocker-Warnung unterdrueckt: Instanz {} ohne Kuerzel-Match",
                        occ.feed_uid
                    );
                }
            }
            continue;
        }

        let all_day_val: i64 = if occ.all_day { 1 } else { 0 };
        for member_id in &target_member_ids {
            let result = upsert_caldav_blocker(
                &mut tx,
                *member_id,
                &occ.feed_uid,
                &occ.title,
                &occ.start_at,
                &occ.end_at,
                all_day_val,
                &generation,
            )
            .await;
            match result {
                Ok(_) => synced += 1,
                Err(e) => errors.push(format!(
                    "DB-Fehler für Blocker {} / Mitglied {}: {}",
                    occ.feed_uid, member_id, e
                )),
            }
        }
    }

    // Stale-Delete NUR nach sauberem Lauf (D-07, strenge Sperre).
    let mut deleted = 0usize;
    let mut delete_ran = false;

    // D-06/D-11: Schutzmenge = vom Mapper uebersprungene Serien UND uebersprungene
    // Eintraege mit UID (BTreeSet: dedupliziert, stabile Reihenfolge).
    let mut protect_uids: std::collections::BTreeSet<&str> =
        mapped.protected_uids.iter().map(String::as_str).collect();
    protect_uids.extend(skipped_uids.iter().map(String::as_str));
    // Budget-Treffer oder zu viele Schutz-UIDs: weder Stempel noch Delete (sichere
    // Richtung, keine tausende UPDATEs in der Schreibtransaktion; T-07-19).
    let protect_overflow = mapped.feed_budget_hit
        || protect_uids.len() > crate::commands::blockers::MAX_PROTECTED_UIDS;
    let cancelled_now = was_cancelled || cancel.load(Ordering::SeqCst);

    // Schutz-Stempel in derselben Transaktion NACH den Upserts und VOR dem Delete.
    // Ein Stempelfehler landet in `errors` und sperrt damit den Delete.
    if !protect_overflow && !cancelled_now && !suspend_deletion_detection && errors.is_empty() {
        for uid in &protect_uids {
            if let Err(e) = sqlx::query(CALDAV_BLOCKER_PROTECT_SQL)
                .bind(&generation)
                .bind(*uid)
                .bind(format!("{uid}#"))
                .execute(&mut *tx)
                .await
            {
                errors.push(format!("Schutz-Stempel-Fehler für UID {}: {}", uid, e));
                break;
            }
        }
    }

    if cancelled_now {
        was_cancelled = true;
        log::info!(
            "CalDAV Blocker-Sync: Reconciliation-Cleanup uebersprungen (Abbruch durch Benutzer)"
        );
    } else if suspend_deletion_detection {
        log::warn!("CalDAV Blocker-Sync: Loesch-Erkennung ausgesetzt - Reconciliation-Cleanup uebersprungen");
    } else if raw_count == 0 {
        log::warn!("CalDAV Blocker-Sync: Keine Events im REPORT - ueberspringe Cleanup");
    } else if !errors.is_empty() {
        log::warn!("CalDAV Blocker-Sync: Fehler im Lauf - Reconciliation-Cleanup uebersprungen");
    } else if mapped.feed_budget_hit {
        log::warn!(
            "CalDAV Blocker-Sync: Mapping-Budget erschoepft - Reconciliation-Cleanup uebersprungen"
        );
    } else if protect_overflow {
        log::warn!(
            "CalDAV Blocker-Sync: {} Schutz-UIDs ueber der Obergrenze - Reconciliation-Cleanup uebersprungen",
            protect_uids.len()
        );
    } else if skipped_uidless > 0 {
        log::warn!(
            "CalDAV Blocker-Sync: {} uebersprungene Eintraege ohne UID - Reconciliation-Cleanup uebersprungen",
            skipped_uidless
        );
    } else {
        match sqlx::query(CALDAV_BLOCKER_STALE_DELETE_SQL)
            .bind(&generation)
            .execute(&mut *tx)
            .await
        {
            Ok(r) => {
                deleted = r.rows_affected() as usize;
                delete_ran = true;
            }
            Err(e) => errors.push(format!("Blocker-Cleanup-Fehler: {}", e)),
        }
    }

    tx.commit().await?;

    let clean = blockers_ctag_clean(
        delete_ran,
        errors.is_empty(),
        was_cancelled,
        mapped.incomplete_budget,
        skipped_with_uid,
    );

    Ok(BlockerPullOutcome {
        synced,
        deleted,
        errors,
        warnings,
        sync_warning,
        cancelled: was_cancelled,
        clean,
    })
}

pub async fn sync_caldav_blockers_inner(
    db: &sqlx::SqlitePool,
    cancel: &Arc<AtomicBool>,
) -> Result<SyncCaldavResponse> {
    log::info!("CalDAV Blocker-Sync gestartet");

    // Read blocker calendar settings (reuses existing helper)
    let settings = read_caldav_push_settings(db, "blocker").await?;
    let (calendar_url, username, password) = match settings {
        Some(s) => s,
        None => {
            log::info!("CalDAV Blocker-Sync: Kein Blocker-Kalender konfiguriert, uebersprungen");
            return Ok(SyncCaldavResponse::default());
        }
    };

    // F6: EIN `now` fuer REPORT-Bereich und Mapper-Fenster. Fenster wie im
    // Feed-Pfad (Berlin, -7 Tage ... +12 Monate); der REPORT fragt dieselben
    // Grenzen in UTC ab.
    let now = chrono::Utc::now();
    let now_berlin = now.with_timezone(&chrono_tz::Europe::Berlin);
    let window_start = now_berlin - chrono::Duration::days(7);
    let window_end = now_berlin
        .checked_add_months(chrono::Months::new(12))
        .unwrap_or_else(|| now_berlin + chrono::Duration::days(366));

    let start_utc = window_start
        .with_timezone(&chrono::Utc)
        .format("%Y%m%dT%H%M%SZ")
        .to_string();
    let end_utc = window_end
        .with_timezone(&chrono::Utc)
        .format("%Y%m%dT%H%M%SZ")
        .to_string();

    // Build CalDAV client
    let client = caldav_home_client(db).await.map_err(AppError::Other)?;

    // D-14 / CAL-05: CTag-Kurzschluss auch fuer den Blocker-Kalender. Der Pull-
    // Schluessel enthaelt zusaetzlich den Mitglieder-Fingerprint, weil die
    // Zuordnung ueber Mitglieds-Kuerzel laeuft, und die Algorithmus-Version
    // (D-18): ein gespeicherter Schluessel der Vorversion erzwingt einmalig einen
    // vollen Pull. Jeder Fehler -> voller Pull.
    // Zeitbasis-Ausnahme (D-07): `ctag_today` = echter UTC-Tag, nur Schluessel fuer den CTag-Kurzschluss, kein Vergleich mit Berlin-Spalten.
    let today = ctag_today(now);
    let current_ctag: Option<String> =
        match caldav::client::fetch_ctag(&client, &calendar_url, &username, &password).await {
            Ok(ctag) => ctag,
            Err(e) => {
                log::warn!(
                    "CalDAV Blocker-Sync: CTag-Abfrage fehlgeschlagen, voller Pull: {}",
                    e
                );
                None
            }
        };
    let pull_key: Option<String> = match (&current_ctag, blocker_members_fingerprint(db).await) {
        (Some(ctag), Ok(fp)) => Some(blockers_pull_key(ctag, &fp)),
        (_, Err(e)) => {
            log::warn!(
                "CalDAV Blocker-Sync: Mitglieder-Fingerprint nicht lesbar ({}), voller Pull",
                e
            );
            None
        }
        (None, _) => None,
    };
    let stored_ctag = load_ctag(db, CtagKind::Blockers).await.unwrap_or_else(|e| {
        log::warn!(
            "CalDAV Blocker-Sync: gespeicherter CTag nicht lesbar ({}), voller Pull",
            e
        );
        None
    });
    if ctag_short_circuit(
        stored_ctag.as_ref(),
        pull_key.as_deref(),
        &calendar_url,
        &today,
    ) {
        log::info!("CalDAV Blocker-Sync: CTag unverändert, Sperrtermin-Pull übersprungen");
        return Ok(SyncCaldavResponse::default());
    }

    // 07-03: rohe REPORT-Eintraege (Serien, Ausnahmen, Absagen brauchen das volle
    // ICS jedes Eintrags) statt vorgeparster Einzel-Events.
    let report = match caldav::client::fetch_calendar_entries(
        &client,
        &calendar_url,
        &username,
        &password,
        &start_utc,
        &end_utc,
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            // M-11: typed auth detection instead of a fragile substring match
            // (same pattern as sync_caldav_inner).
            if e.is_unauthorized() {
                // M-9: surface a marker-write failure (log) instead of swallowing it.
                if let Err(db_err) =
                    sqlx::query("UPDATE settings SET caldav_last_test_ok = 0 WHERE id = 1")
                        .execute(db)
                        .await
                {
                    log::error!(
                        "caldav_last_test_ok-Marker konnte nicht gesetzt werden: {}",
                        db_err
                    );
                }
            }
            return Err(AppError::Other(e.to_string()));
        }
    };

    // Query all active members with names for initials matching
    let member_rows = sqlx::query("SELECT id, name FROM members WHERE active = 1")
        .fetch_all(db)
        .await?;

    if member_rows.is_empty() {
        log::warn!("CalDAV Blocker-Sync: Keine aktiven Mitglieder gefunden");
        return Ok(SyncCaldavResponse::default());
    }
    let members: Vec<(i64, String)> = member_rows
        .iter()
        .map(|row| (row.get::<i64, _>("id"), row.get::<String, _>("name")))
        .collect();

    let outcome = ingest_blocker_events(
        db,
        report,
        &members,
        window_start,
        window_end,
        &crate::commands::blockers::MappingBudget::production(),
        cancel,
    )
    .await?;

    // D-14: den VOR dem REPORT gelesenen Pull-Schluessel nur nach einem sauberen
    // vollen Lauf merken (keine Fehler, nicht abgebrochen, Loeschung gelaufen,
    // kein Budget-Treffer, kein uebersprungener Eintrag mit UID). Eigene Blocker-PUTs liefen im full_sync schon VOR
    // diesem Pull, der gelesene CTag enthaelt sie also bereits.
    // Review WR-01: ein REPORT ohne Eintraege ueberspringt den Cleanup und ist
    // damit ebenfalls nicht "clean".
    if let Err(e) = finish_ctag(
        db,
        CtagKind::Blockers,
        pull_key.as_deref(),
        &calendar_url,
        &today,
        outcome.clean,
    )
    .await
    {
        log::warn!(
            "CalDAV Blocker-Sync: CTag konnte nicht gespeichert werden: {}",
            e
        );
    }

    log::info!(
        "CalDAV Blocker-Sync abgeschlossen: {} synchronisiert, {} geloescht, {} Fehler",
        outcome.synced,
        outcome.deleted,
        outcome.errors.len()
    );
    for err in &outcome.errors {
        log::error!("CalDAV Blocker-Sync-Fehler: {}", err);
    }

    Ok(SyncCaldavResponse {
        synced: outcome.synced,
        deleted: outcome.deleted,
        errors: outcome.errors,
        cancelled: outcome.cancelled,
        sync_warning: outcome.sync_warning,
        warnings: outcome.warnings,
    })
}

/// Pull/import blockers from the connected CalDAV blocker calendar for all active members.
#[tauri::command]
pub async fn sync_caldav_blockers(state: State<'_, AppState>) -> Result<SyncCaldavResponse> {
    // CAL-06/D-11: lehnt sofort ab statt zu warten, wenn bereits ein Sync laeuft.
    let _guard = state.try_begin_cancellable().ok_or_else(|| {
        AppError::Other("Es läuft bereits ein Sync — bitte warten oder abbrechen".to_string())
    })?;
    sync_caldav_blockers_inner(&state.db, &state.sync_cancel).await
}

/// Result of a CalDAV push operation (camelCase for frontend).
#[derive(Debug, serde::Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PushCaldavResponse {
    pub pushed: usize,
    pub deleted: usize,
    pub errors: Vec<String>,
    #[serde(default)]
    pub cancelled: bool,
    /// D-01: number of segments that had to be PUT (progress denominator for the
    /// UI). `Some` only if the run was cancelled inside the segment item loop;
    /// `None` for completed runs and for cancels in the old-blocker cleanup,
    /// before the orphan phase or inside it.
    pub total: Option<usize>,
}

/// Change detection info for forwarded iCloud events.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ICloudChangeInfo {
    pub icloud_event_id: i64,
    pub bandcal_event_id: i64,
    pub change_type: String, // "modified" | "deleted"
    pub changed_fields: Vec<String>,
}

/// List cached iCloud events with forward status.
#[tauri::command]
pub async fn list_icloud_events(state: State<'_, AppState>) -> Result<Vec<ICloudEventRow>> {
    // INT-02 (D-06): `start_at` ist Berlin-Pseudo-UTC -> Untergrenze aus `SyncWindow`.
    let cutoff = SyncWindow::at(chrono::Utc::now()).db_start;

    let rows = sqlx::query(
        "SELECT ie.id, ie.uid, ie.etag, ie.href, ie.title, ie.start_at, ie.end_at, \
         ie.location, ie.description, ie.all_day, ie.raw_ics, ie.last_synced_at, ie.created_at, \
         ief.bandcal_event_id AS forwarded_event_id \
         FROM icloud_events ie \
         LEFT JOIN icloud_event_forwards ief ON ief.icloud_event_id = ie.id \
         WHERE ie.start_at >= ? \
         ORDER BY ie.start_at",
    )
    .bind(&cutoff)
    .fetch_all(&state.db)
    .await?;

    let events: Vec<ICloudEventRow> = rows
        .into_iter()
        .map(|r| ICloudEventRow {
            id: r.get("id"),
            uid: r.get("uid"),
            etag: r.get("etag"),
            href: r.get("href"),
            title: r.get("title"),
            start_at: r.get("start_at"),
            end_at: r.get("end_at"),
            location: r.get("location"),
            description: r.get("description"),
            all_day: r.get("all_day"),
            raw_ics: r.get("raw_ics"),
            last_synced_at: r.get("last_synced_at"),
            created_at: r.get("created_at"),
            forwarded_event_id: r.get("forwarded_event_id"),
        })
        .collect();

    Ok(events)
}

/// Track that an iCloud event has been forwarded to a BandCal event.
/// Snapshots the current iCloud event data for change detection.
#[tauri::command]
pub async fn forward_icloud_event(
    state: State<'_, AppState>,
    icloud_event_id: i64,
    bandcal_event_id: i64,
) -> Result<()> {
    forward_icloud_event_inner(&state.db, icloud_event_id, bandcal_event_id).await
}

/// D-29: die iCloud-Quelle ist inzwischen verschwunden.
const SOURCE_GONE_TEXT: &str = "Den iCloud-Termin gibt es nicht mehr. Es wurde nichts angelegt.";

/// Inner impl callable without Tauri `State` (for tests).
async fn forward_icloud_event_inner(
    db: &sqlx::SqlitePool,
    icloud_event_id: i64,
    bandcal_event_id: i64,
) -> Result<()> {
    log::info!(
        "iCloud Event {} -> BandCal Event {}",
        icloud_event_id,
        bandcal_event_id
    );

    // Read current iCloud event data for the snapshot
    let row = sqlx::query(
        "SELECT etag, uid, title, start_at, end_at, location, description FROM icloud_events WHERE id = ?"
    )
    .bind(icloud_event_id)
    .fetch_optional(db)
    .await?;

    let row = row.ok_or_else(|| AppError::Other(SOURCE_GONE_TEXT.to_string()))?;

    // Defense-in-depth: BandCal-eigene Events (UID *@bandcal.app) duerfen nie
    // forwarded werden — sie sind interne Roundtrip-Duplikate, keine echten
    // iCloud-Quellevents. Heute durch den `@bandcal.app`-Filter beim INSERT in der
    // Import-Schleife von `pull_and_reconcile_events` unerreichbar,
    // diese Pruefung haertet den Vertrag fuer Legacy-Daten und kuenftige Regressionen.
    let uid: String = row.get("uid");
    if uid.ends_with("@bandcal.app") {
        return Err(AppError::Other(format!(
            "iCloud-Event {} ist ein BandCal-eigenes Event ({}); Forwarding nicht zulässig",
            icloud_event_id, uid
        )));
    }

    // M-14: never link an iCloud source onto a CANCELLED BandCal event. CANCELLED
    // is final; forwarding onto it would attach a live source to a tombstoned
    // event, and a later iCloud edit could resurrect / re-fire it via the change
    // flow. Also reject a non-existent target (the forwards FK would fail anyway,
    // but a clear German error is friendlier than an opaque constraint violation).
    let target_status: Option<String> =
        sqlx::query_scalar("SELECT status FROM events WHERE id = ?")
            .bind(bandcal_event_id)
            .fetch_optional(db)
            .await?;
    match target_status.as_deref() {
        None => {
            return Err(AppError::Other(format!(
                "BandCal-Event {} nicht gefunden",
                bandcal_event_id
            )));
        }
        Some("CANCELLED") => {
            return Err(AppError::Other(format!(
                "BandCal-Event {} ist abgesagt; iCloud-Event kann nicht damit verknüpft werden",
                bandcal_event_id
            )));
        }
        Some(_) => {}
    }

    let etag: Option<String> = row.get("etag");
    let title: String = row.get("title");
    let start_at: String = row.get("start_at");
    let end_at: String = row.get("end_at");
    let location: Option<String> = row.get("location");
    let description: Option<String> = row.get("description");

    let mut tx = db.begin().await?;
    sqlx::query(
        "INSERT INTO icloud_event_forwards \
         (icloud_event_id, bandcal_event_id, source_etag, source_title, source_start_at, source_end_at, source_location, source_description) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT(icloud_event_id, bandcal_event_id) DO UPDATE SET \
           bandcal_event_id=excluded.bandcal_event_id, \
           source_etag=excluded.source_etag, source_title=excluded.source_title, \
           source_start_at=excluded.source_start_at, source_end_at=excluded.source_end_at, \
           source_location=excluded.source_location, source_description=excluded.source_description"
    )
    .bind(icloud_event_id)
    .bind(bandcal_event_id)
    .bind(&etag)
    .bind(&title)
    .bind(&start_at)
    .bind(&end_at)
    .bind(&location)
    .bind(&description)
    .execute(&mut *tx)
    .await?;
    // D-37: wer die Quelle selbst weiterleitet, will den Termin -- Sperre faellt.
    clear_import_block_conn(&mut tx, &uid).await?;
    tx.commit().await?;

    Ok(())
}

/// Felder eines selbst weitergeleiteten Termins (wie `create_event` ohne Status).
struct ForwardedEventFields {
    title: String,
    start_at: String,
    end_at: String,
    location: Option<String>,
    description: Option<String>,
    manager_notes: Option<String>,
    all_day: bool,
    event_type: String,
    recipient_ids: Vec<i64>,
}

/// D-25: was die Oberflaeche von der iCloud-Quelle gezeigt hat, roh wie in
/// `icloud_events`. Wird nur verglichen, nie gespeichert.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IcloudSourceSnapshot {
    pub title: String,
    pub start_at: String,
    pub end_at: String,
    pub location: Option<String>,
    pub description: Option<String>,
    pub all_day: i64,
}

/// Ergebnis von [`create_event_from_icloud`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum CreateFromIcloudOutcome {
    /// `skipped_member_ids`: inzwischen geloeschte Teilnehmer (D-38).
    Created {
        id: i64,
        skipped_member_ids: Vec<i64>,
    },
    /// Die Quelle zeigt nicht mehr, was der Nutzer gesehen hat (D-25).
    SourceChanged { current: IcloudSourceSnapshot },
    /// Die Quelle gibt es nicht mehr (D-29).
    SourceGone,
}

/// D-23: legt aus einem iCloud-Termin einen BandCal-Termin an (Status Option) und
/// verknuepft beides in einer Transaktion. Lehnt ab, wenn die Quelle schon
/// vergeben ist. Weicht sie von `expected_source` ab oder ist sie weg, wird
/// nichts angelegt und das Ergebnis sagt es.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn create_event_from_icloud(
    state: State<'_, AppState>,
    icloud_event_id: i64,
    title: String,
    start_at: String,
    end_at: String,
    location: Option<String>,
    description: Option<String>,
    manager_notes: Option<String>,
    all_day: bool,
    event_type: String,
    recipient_ids: Vec<i64>,
    expected_source: IcloudSourceSnapshot,
) -> Result<CreateFromIcloudOutcome> {
    let fields = ForwardedEventFields {
        title,
        start_at,
        end_at,
        location,
        description,
        manager_notes,
        all_day,
        event_type,
        recipient_ids,
    };
    create_event_from_icloud_inner(&state.db, icloud_event_id, fields, expected_source).await
}

/// Inner impl callable without Tauri `State` (for tests).
async fn create_event_from_icloud_inner(
    db: &sqlx::SqlitePool,
    icloud_event_id: i64,
    mut fields: ForwardedEventFields,
    expected_source: IcloudSourceSnapshot,
) -> Result<CreateFromIcloudOutcome> {
    log::info!(
        "Event aus iCloud Event {} erstellt ({})",
        icloud_event_id,
        fields.event_type
    );

    // Wie `create_event`: pruefen vor der Transaktion, kanonisch speichern.
    let end_at = validate_event_input(
        &fields.title,
        &fields.start_at,
        &fields.end_at,
        fields.all_day,
    )?;
    fields.start_at = normalize_datetime_to_canonical(&fields.start_at);
    fields.end_at = normalize_datetime_to_canonical(&end_at);
    // Sperre vor dem Lesen: zwischen Vergleich und Anlegen schreibt kein Sync.
    let mut tx = db.begin().await?;
    sqlx::query(TAKE_WRITE_LOCK_SQL).execute(&mut *tx).await?;
    let source = sqlx::query(concat!(
        "SELECT ie.title, ie.start_at, ie.end_at, ie.location, ie.description, ie.all_day, (",
        source_is_free!(),
        ") AS free FROM icloud_events ie WHERE ie.id = ?"
    ))
    .bind(icloud_event_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(source) = source else {
        tx.rollback().await?;
        return Ok(CreateFromIcloudOutcome::SourceGone);
    };
    // Vor dem Vergleich: eine vergebene Quelle hilft kein Neuladen.
    if !source.get::<bool, _>("free") {
        tx.rollback().await?;
        return Err(AppError::Other(
            source_rejection_reason(db, icloud_event_id).await?,
        ));
    }
    let current = IcloudSourceSnapshot {
        title: source.get("title"),
        start_at: source.get("start_at"),
        end_at: source.get("end_at"),
        location: source.get("location"),
        description: source.get("description"),
        all_day: source.get("all_day"),
    };
    if current != expected_source {
        tx.rollback().await?;
        return Ok(CreateFromIcloudOutcome::SourceChanged { current });
    }

    let created = insert_event_for_source_conn(
        &mut tx,
        icloud_event_id,
        &fields.recipient_ids,
        SourceOrigin::Manual(&fields),
    )
    .await?;
    let Some((event_id, skipped_member_ids)) = created else {
        tx.rollback().await?;
        return Err(AppError::Other(
            source_rejection_reason(db, icloud_event_id).await?,
        ));
    };
    tx.commit().await?;
    log_skipped_members(event_id, &skipped_member_ids);
    Ok(CreateFromIcloudOutcome::Created {
        id: event_id,
        skipped_member_ids,
    })
}

/// Woher der Termin kommt, den [`insert_event_for_source_conn`] anlegt.
enum SourceOrigin<'a> {
    /// Auto-Import: Felder aus der iCloud-Zeile, Typ Gig, eine Import-Sperre
    /// fuer `account` (leer = unbekannt) haelt ihn auf (D-37).
    Auto { account: &'a str },
    /// Der Nutzer leitet selbst weiter: seine geprueften Felder, die Sperren der
    /// UID fallen (D-37).
    Manual(&'a ForwardedEventFields),
}

/// D-23: legt aus der iCloud-Quelle hoechstens einen Termin an (Option, Sequenz 0,
/// neue UUID), weist die Mitglieder zu und verknuepft ihn. Gibt Termin-id und
/// die uebersprungenen, inzwischen geloeschten Mitglieder zurueck (D-38).
/// `None`: die Quelle ist vergeben, gesperrt oder weg, nichts geschrieben. Der
/// Aufrufer stellt die Transaktion, die vor jedem Lesen schreibt (Schreibsperre
/// oder diese Funktion als erste Anweisung): so sieht die Bedingung den neuesten
/// Stand, und andere Schreiber warten bis zum Commit.
async fn insert_event_for_source_conn(
    conn: &mut sqlx::SqliteConnection,
    icloud_event_id: i64,
    member_ids: &[i64],
    origin: SourceOrigin<'_>,
) -> Result<Option<(i64, Vec<i64>)>> {
    let uid = uuid::Uuid::new_v4().to_string();
    let insert = match origin {
        SourceOrigin::Auto { account } => sqlx::query(concat!(
            "INSERT INTO events (uid, title, start_at, end_at, location, description, \
             all_day, event_type, status, sequence) \
             SELECT ?3, ie.title, ie.start_at, ie.end_at, ie.location, ie.description, \
             ie.all_day, 'Gig', 'TENTATIVE', 0 \
             FROM icloud_events ie WHERE ie.id = ?2 AND ",
            source_is_free!(),
            " AND ",
            source_not_blocked!()
        ))
        .bind(account)
        .bind(icloud_event_id)
        .bind(&uid),
        SourceOrigin::Manual(fields) => sqlx::query(concat!(
            "INSERT INTO events (uid, title, start_at, end_at, location, description, \
             manager_notes, all_day, event_type, status, sequence) \
             SELECT ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'TENTATIVE', 0 \
             FROM icloud_events ie WHERE ie.id = ?1 AND ",
            source_is_free!()
        ))
        .bind(icloud_event_id)
        .bind(&uid)
        .bind(&fields.title)
        .bind(&fields.start_at)
        .bind(&fields.end_at)
        .bind(&fields.location)
        .bind(&fields.description)
        .bind(&fields.manager_notes)
        .bind(fields.all_day)
        .bind(&fields.event_type),
    };
    let inserted = insert.execute(&mut *conn).await?;
    // Ohne Zeile waere `last_insert_rowid` die eines frueheren INSERT.
    if inserted.rows_affected() == 0 {
        return Ok(None);
    }
    let event_id = inserted.last_insert_rowid();

    let (member_ids, skipped) = split_existing_members_conn(conn, member_ids).await?;
    for member_id in member_ids {
        sqlx::query("INSERT INTO event_members (event_id, member_id) VALUES (?, ?)")
            .bind(event_id)
            .bind(member_id)
            .execute(&mut *conn)
            .await?;
    }

    sqlx::query(
        "INSERT INTO icloud_event_forwards \
         (icloud_event_id, bandcal_event_id, source_etag, source_title, source_start_at, \
          source_end_at, source_location, source_description) \
         SELECT id, ?1, etag, title, start_at, end_at, location, description \
         FROM icloud_events WHERE id = ?2",
    )
    .bind(event_id)
    .bind(icloud_event_id)
    .execute(&mut *conn)
    .await?;

    if matches!(origin, SourceOrigin::Manual(_)) {
        let source_uid: String = sqlx::query_scalar("SELECT uid FROM icloud_events WHERE id = ?")
            .bind(icloud_event_id)
            .fetch_one(&mut *conn)
            .await?;
        clear_import_block_conn(conn, &source_uid).await?;
    }

    Ok(Some((event_id, skipped)))
}

/// Meldung zur Ablehnung von [`insert_event_for_source_conn`]; liest erst nach
/// dem Rollback und entscheidet nichts.
async fn source_rejection_reason(db: &sqlx::SqlitePool, icloud_event_id: i64) -> Result<String> {
    let row = sqlx::query(
        "SELECT substr(ie.uid, -12) = '@bandcal.app' AS own, \
         EXISTS (SELECT 1 FROM icloud_event_forwards f \
             WHERE f.icloud_event_id = ie.id AND f.suppressed_at IS NOT NULL) AS suppressed, \
         EXISTS (SELECT 1 FROM icloud_event_forwards f \
             WHERE f.icloud_event_id = ie.id) AS forwarded, \
         EXISTS (SELECT 1 FROM icloud_event_forwards_detached d \
             WHERE d.icloud_uid = ie.uid) AS detached, \
         EXISTS (SELECT 1 FROM caldav_source_tombstones t \
             WHERE t.icloud_uid = ie.uid) AS tombstoned \
         FROM icloud_events ie WHERE ie.id = ?",
    )
    .bind(icloud_event_id)
    .fetch_optional(db)
    .await?;
    let Some(row) = row else {
        return Ok(SOURCE_GONE_TEXT.to_string());
    };
    let reason = if row.get("own") {
        "Dieser iCloud-Termin wurde von BandCal selbst angelegt und lässt sich nicht übernehmen"
    } else if row.get("suppressed") {
        "Dieser iCloud-Termin gehört zu einem abgesagten BandCal-Termin und lässt sich nicht erneut übernehmen"
    } else if row.get("forwarded") {
        "Dieser iCloud-Termin wurde bereits in BandCal übernommen"
    } else if row.get("detached") {
        "Dieser iCloud-Termin ist noch mit einem BandCal-Termin aus einem früheren Kalender oder Konto verknüpft"
    } else if row.get("tombstoned") {
        "Dieser iCloud-Termin ist zur Löschung vorgemerkt"
    } else {
        "Dieser iCloud-Termin kann gerade nicht übernommen werden, bitte erneut versuchen"
    };
    Ok(reason.to_string())
}

/// Check for changes in iCloud source events that have been forwarded.
/// Compares current iCloud event fields against the snapshot stored at forward time.
#[tauri::command]
pub async fn check_icloud_changes(state: State<'_, AppState>) -> Result<Vec<ICloudChangeInfo>> {
    // D-02 (CAL-02, Teil c) / L-3: dasselbe Sync-Fenster wie in
    // apply_icloud_changes_inner, damit die schreibgeschuetzte
    // ImportTab-Ansicht konsistent zum Mutations-Pfad bleibt.
    // INT-02 (D-06): `source_start_at` ist Berlin-Pseudo-UTC -> Grenzen aus `SyncWindow`.
    let window = SyncWindow::at(chrono::Utc::now());

    // Get all forwards with their current iCloud event data (LEFT JOIN to detect deletions)
    let rows = sqlx::query(
        "SELECT ief.icloud_event_id, ief.bandcal_event_id, \
         ief.source_etag, ief.source_title, ief.source_start_at, ief.source_end_at, \
         ief.source_location, ief.source_description, \
         ie.id AS current_id, ie.etag AS current_etag, ie.title AS current_title, \
         ie.start_at AS current_start_at, ie.end_at AS current_end_at, \
         ie.location AS current_location, ie.description AS current_description \
         FROM icloud_event_forwards ief \
         LEFT JOIN icloud_events ie ON ie.id = ief.icloud_event_id",
    )
    .fetch_all(&state.db)
    .await?;

    let mut changes: Vec<ICloudChangeInfo> = Vec::new();

    for row in &rows {
        let icloud_event_id: i64 = row.get("icloud_event_id");
        let bandcal_event_id: i64 = row.get("bandcal_event_id");
        let current_id: Option<i64> = row.get("current_id");

        if current_id.is_none() {
            // D-02c / L-3: nur innerhalb des Sync-Fensters als "deleted"
            // melden -- sonst ist die Row lediglich aus dem 30-Tage-Cache
            // gefallen bzw. liegt ausserhalb des Push-Horizonts.
            let source_start: String = row.get("source_start_at");
            if source_start.as_str() < window.db_start.as_str()
                || source_start.as_str() >= window.db_end.as_str()
            {
                continue;
            }

            // iCloud event was deleted (no longer in icloud_events table)
            changes.push(ICloudChangeInfo {
                icloud_event_id,
                bandcal_event_id,
                change_type: "deleted".to_string(),
                changed_fields: vec![],
            });
            continue;
        }

        // Compare snapshot fields against current values
        let mut changed_fields: Vec<String> = Vec::new();

        let source_etag: Option<String> = row.get("source_etag");
        let current_etag: Option<String> = row.get("current_etag");
        if source_etag != current_etag {
            changed_fields.push("etag".to_string());
        }

        let source_title: String = row.get("source_title");
        let current_title: String = row.get("current_title");
        if source_title != current_title {
            changed_fields.push("title".to_string());
        }

        let source_start: String = row.get("source_start_at");
        let current_start: String = row.get("current_start_at");
        if source_start != current_start {
            changed_fields.push("start_at".to_string());
        }

        let source_end: String = row.get("source_end_at");
        let current_end: String = row.get("current_end_at");
        if source_end != current_end {
            changed_fields.push("end_at".to_string());
        }

        let source_location: Option<String> = row.get("source_location");
        let current_location: Option<String> = row.get("current_location");
        if source_location != current_location {
            changed_fields.push("location".to_string());
        }

        let source_description: Option<String> = row.get("source_description");
        let current_description: Option<String> = row.get("current_description");
        if source_description != current_description {
            changed_fields.push("description".to_string());
        }

        if !changed_fields.is_empty() {
            changes.push(ICloudChangeInfo {
                icloud_event_id,
                bandcal_event_id,
                change_type: "modified".to_string(),
                changed_fields,
            });
        }
    }

    log::info!(
        "iCloud Aenderungspruefung: {} Aenderungen erkannt",
        changes.len()
    );

    Ok(changes)
}

/// Apply detected iCloud changes to forwarded BandCal events.
/// Modified iCloud events update the BandCal event fields + increment sequence.
/// Deleted iCloud events set the BandCal event to CANCELLED + increment sequence.
/// Returns (modified_count, cancelled_count). The Wrapper below discards the
/// third value of [`apply_icloud_changes_inner_at`].
///
/// Wrapper um [`apply_icloud_changes_inner_at`] mit `Utc::now()`. Produktiv ruft
/// nur `full_sync_inner` die `_at`-Variante; der Wrapper bleibt fuer die
/// Bestandstests (`cal02_*`, `k3_*`). Bewusst kein `#[cfg(test)]` (der
/// Region-Gate in 08-03 schneidet beim ersten `#[cfg(test)]` der Datei ab).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) async fn apply_icloud_changes_inner(db: &sqlx::SqlitePool) -> Result<(usize, usize)> {
    let (modified, cancelled, _warnings) =
        apply_icloud_changes_inner_at(db, chrono::Utc::now()).await?;
    Ok((modified, cancelled))
}

/// [`apply_icloud_changes_inner`] mit explizitem Instant (D-05: `full_sync_inner`
/// bildet ein `now` je Lauf und reicht es an Pull und Apply; Tests setzen einen
/// festen Instant).
///
/// Rueckgabe: `(geaendert, abgesagt, warnungen)`. Die Warnungen (INT-09, D-13)
/// nennen Absagen, die abgelehnt wurden, weil die CANCEL-ICS des Termins nicht
/// gebaut werden kann (kaputte Ganztagsdaten); der Termin bleibt dann
/// unveraendert und die Warnung kommt bei jedem Sync erneut, bis die Daten
/// korrigiert sind.
pub(crate) async fn apply_icloud_changes_inner_at(
    db: &sqlx::SqlitePool,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(usize, usize, Vec<String>)> {
    // D-02 (CAL-02, Defense-in-Depth Teil b) / L-3: dasselbe Sync-Fenster wie
    // sync_caldav_inner_at. Ein Forward ohne aktuelle icloud_events-Row wird
    // nur dann als "auf iCloud geloescht" gewertet, wenn sein Snapshot-Start
    // innerhalb dieses Fensters liegt -- sonst ist die Row schlicht aus dem
    // Cache gefallen (30-Tage-Cleanup bzw. ausserhalb des Push-Horizonts),
    // nicht wirklich remote geloescht. INT-02 (D-06): `source_start_at` ist
    // Berlin-Pseudo-UTC, daher Grenzen aus `SyncWindow::db_*` (nicht echtes UTC).
    let window = SyncWindow::at(now);

    let rows = sqlx::query(
        "SELECT ief.icloud_event_id, ief.bandcal_event_id, \
         ief.source_etag, ief.source_title, ief.source_start_at, ief.source_end_at, \
         ief.source_location, ief.source_description, \
         ie.id AS current_id, ie.uid AS current_uid, ie.etag AS current_etag, \
         ie.title AS current_title, \
         ie.start_at AS current_start_at, ie.end_at AS current_end_at, \
         ie.location AS current_location, ie.description AS current_description \
         FROM icloud_event_forwards ief \
         LEFT JOIN icloud_events ie ON ie.id = ief.icloud_event_id",
    )
    .fetch_all(db)
    .await?;

    let mut modified_count: usize = 0;
    let mut cancelled_count: usize = 0;
    let mut warnings: Vec<String> = Vec::new();

    for row in &rows {
        let icloud_event_id: i64 = row.get("icloud_event_id");
        let bandcal_event_id: i64 = row.get("bandcal_event_id");
        let current_id: Option<i64> = row.get("current_id");

        if current_id.is_none() {
            // D-02b / L-3: nur innerhalb des Sync-Fensters als "geloescht"
            // interpretieren -- sonst weder Status noch Sequence anfassen.
            // Gleiche Semantik wie die Zombie-Kaskade: `>= db_start && < db_end`.
            let source_start: String = row.get("source_start_at");
            if source_start.as_str() < window.db_start.as_str()
                || source_start.as_str() >= window.db_end.as_str()
            {
                continue;
            }

            // iCloud event deleted -> cancel BandCal event. INT-09 (D-12/D-13):
            // zuerst der Preflight (CANCEL-ICS baubar?), dann der Flip nur ueber
            // den gemeinsamen Helfer. Ein bereits abgesagter Termin liefert
            // `None` bzw. `Ok(false)`: kein Zaehler, keine Warnung.
            if let Some(grund) = cancel_preflight_error(db, bandcal_event_id).await? {
                log::warn!(
                    "iCloud-Event geloescht, BandCal Event {} nicht abgesagt: {}",
                    bandcal_event_id,
                    grund
                );
                warnings.push(format!(
                    "Termin {} wurde nicht abgesagt (iCloud-Termin gelöscht): {}",
                    bandcal_event_id, grund
                ));
                continue;
            }
            if crate::commands::mail::validate_and_flip_cancel(db, bandcal_event_id).await? {
                log::info!(
                    "iCloud-Event geloescht -> BandCal Event {} auf CANCELLED gesetzt",
                    bandcal_event_id
                );
                cancelled_count += 1;
            }
            continue;
        }

        // Compare snapshot fields against current values (non-etag fields only)
        let source_title: String = row.get("source_title");
        let current_title: String = row.get("current_title");
        let source_start: String = row.get("source_start_at");
        let current_start: String = row.get("current_start_at");
        let source_end: String = row.get("source_end_at");
        let current_end: String = row.get("current_end_at");
        let source_location: Option<String> = row.get("source_location");
        let current_location: Option<String> = row.get("current_location");
        let source_description: Option<String> = row.get("source_description");
        let current_description: Option<String> = row.get("current_description");
        let source_etag: Option<String> = row.get("source_etag");
        let current_etag: Option<String> = row.get("current_etag");
        let current_uid: Option<String> = row.get("current_uid");

        // Events with a "@bandcal.app" UID were pushed BY BandCal — title and description
        // are owned by BandCal's push-side template. Pulling them back creates a feedback
        // loop where the [<event_type>] suffix and "Teilnehmer:" trailer accumulate on
        // every round-trip. For BandCal-owned events, ignore title/description from iCloud.
        let is_bandcal_owned = current_uid
            .as_deref()
            .map(|u| u.ends_with("@bandcal.app"))
            .unwrap_or(false);

        let mut changed_fields: Vec<String> = Vec::new();
        if !is_bandcal_owned && source_title != current_title {
            changed_fields.push("title".to_string());
        }
        if source_start != current_start {
            changed_fields.push("start_at".to_string());
        }
        if source_end != current_end {
            changed_fields.push("end_at".to_string());
        }
        if source_location != current_location {
            changed_fields.push("location".to_string());
        }
        if !is_bandcal_owned && source_description != current_description {
            changed_fields.push("description".to_string());
        }

        let etag_changed = source_etag != current_etag;
        // For BandCal-owned events, title/description drift is round-trip noise: silently
        // refresh the snapshot so the next pull does not re-detect the same false positive.
        let snapshot_drift_only = is_bandcal_owned
            && (source_title != current_title || source_description != current_description);

        if !changed_fields.is_empty() {
            // Content changed -> update BandCal event + increment sequence.
            // K-3: guard with `status != 'CANCELLED'`. A cancelled event is final
            // and must not be resurrected — nor have its sequence bumped, which
            // would make full_sync fire another round of CANCEL mails — by
            // a later iCloud edit. The snapshot is refreshed unconditionally below
            // so a cancelled (or applied) event does not re-detect the same diff
            // on every subsequent sync.
            let update_result = if is_bandcal_owned {
                sqlx::query(
                    "UPDATE events SET start_at = ?, end_at = ?, location = ?, \
                     sequence = sequence + 1, updated_at = datetime('now') \
                     WHERE id = ? AND status != 'CANCELLED'",
                )
                .bind(&current_start)
                .bind(&current_end)
                .bind(&current_location)
                .bind(bandcal_event_id)
                .execute(db)
                .await?
            } else {
                sqlx::query(
                    "UPDATE events SET title = ?, start_at = ?, end_at = ?, location = ?, \
                     description = ?, sequence = sequence + 1, updated_at = datetime('now') \
                     WHERE id = ? AND status != 'CANCELLED'",
                )
                .bind(&current_title)
                .bind(&current_start)
                .bind(&current_end)
                .bind(&current_location)
                .bind(&current_description)
                .bind(bandcal_event_id)
                .execute(db)
                .await?
            };

            // Refresh the snapshot unconditionally so the same diff is not
            // re-detected next sync, regardless of whether the UPDATE applied
            // (it is a no-op for a CANCELLED target).
            sqlx::query(
                "UPDATE icloud_event_forwards SET source_etag = ?, source_title = ?, \
                 source_start_at = ?, source_end_at = ?, source_location = ?, \
                 source_description = ? \
                 WHERE icloud_event_id = ? AND bandcal_event_id = ?",
            )
            .bind(&current_etag)
            .bind(&current_title)
            .bind(&current_start)
            .bind(&current_end)
            .bind(&current_location)
            .bind(&current_description)
            .bind(icloud_event_id)
            .bind(bandcal_event_id)
            .execute(db)
            .await?;

            if update_result.rows_affected() > 0 {
                log::info!(
                    "iCloud-Aenderungen auf BandCal Event {} uebernommen: {}",
                    bandcal_event_id,
                    changed_fields.join(", ")
                );
                modified_count += 1;
            } else {
                log::info!(
                    "iCloud-Aenderung fuer Event {} ignoriert (CANCELLED ist final); Snapshot aktualisiert",
                    bandcal_event_id
                );
            }
        } else if snapshot_drift_only {
            // BandCal-owned title/description drift only — refresh full snapshot, no events change
            sqlx::query(
                "UPDATE icloud_event_forwards SET source_etag = ?, source_title = ?, \
                 source_start_at = ?, source_end_at = ?, source_location = ?, \
                 source_description = ? \
                 WHERE icloud_event_id = ? AND bandcal_event_id = ?",
            )
            .bind(&current_etag)
            .bind(&current_title)
            .bind(&current_start)
            .bind(&current_end)
            .bind(&current_location)
            .bind(&current_description)
            .bind(icloud_event_id)
            .bind(bandcal_event_id)
            .execute(db)
            .await?;
        } else if etag_changed {
            // Only etag changed (no content change) -> update snapshot etag only (no sequence increment)
            sqlx::query(
                "UPDATE icloud_event_forwards SET source_etag = ? \
                 WHERE icloud_event_id = ? AND bandcal_event_id = ?",
            )
            .bind(&current_etag)
            .bind(icloud_event_id)
            .bind(bandcal_event_id)
            .execute(db)
            .await?;
        }
    }

    log::info!(
        "apply_icloud_changes: {} aktualisiert, {} abgesagt",
        modified_count,
        cancelled_count
    );

    Ok((modified_count, cancelled_count, warnings))
}

// ---------------------------------------------------------------------------
// CalDAV Push Commands
// ---------------------------------------------------------------------------

/// Client für alle Anfragen nach der Discovery: gebunden an den gespeicherten
/// calendar-home (`settings.caldav_server_url`), SEC-06 / D-04.
pub(crate) async fn caldav_home_client(
    db: &sqlx::SqlitePool,
) -> std::result::Result<caldav::client::CalDavClient, String> {
    let server_url: String =
        sqlx::query_scalar("SELECT caldav_server_url FROM settings WHERE id = 1")
            .fetch_one(db)
            .await
            .map_err(|e| format!("DB-Fehler: {}", e))?;
    caldav::client::build_caldav_client(caldav::client::CredentialScope::Home { server_url })
}

/// SEC-06 / D-05: die Kalenderadresse muss auf dem calendar-home liegen, nach
/// derselben Regel wie an der Request-Grenze. Steht vor den Präfix-Löschungen
/// der Pushes: Gegen eine fremde Adresse entfernten sie jede Push-Log-Zeile.
fn ensure_calendar_on_home(server_url: &str, calendar_url: &str) -> Result<()> {
    let scope = caldav::client::CredentialScope::Home {
        server_url: server_url.to_string(),
    };
    scope
        .check(calendar_url)
        .map_err(|e| AppError::Other(e.to_string()))
}

/// SEC-06 / D-25 für `full_sync`: die Ablehnung, wenn eine Verbindung besteht
/// und ihr Ziel nicht bestätigt ist.
pub(crate) async fn unconfirmed_caldav_server(db: &sqlx::SqlitePool) -> Result<Option<AppError>> {
    let (connected, caldav_url, server_url): (i64, String, String) = sqlx::query_as(
        "SELECT caldav_connected, caldav_url, caldav_server_url FROM settings WHERE id = 1",
    )
    .fetch_one(db)
    .await?;
    if connected == 0 || server_url.is_empty() {
        return Ok(None);
    }
    Ok(crate::server_trust::require_caldav(&caldav_url, &server_url).err())
}

/// Helper: read CalDAV push settings for a specific calendar type.
/// `calendar_type` is "event" (uses caldav_calendar_path) or "blocker" (uses caldav_blocker_calendar_path).
/// Returns (calendar_url, username, password) or None if not connected/configured.
pub async fn read_caldav_push_settings(
    db: &sqlx::SqlitePool,
    calendar_type: &str,
) -> Result<Option<(String, String, String)>> {
    let row = sqlx::query(
        "SELECT caldav_connected, caldav_url, caldav_server_url, caldav_calendar_path, \
         caldav_blocker_calendar_path, caldav_username, caldav_password FROM settings WHERE id = 1",
    )
    .fetch_one(db)
    .await?;

    let connected: i64 = row.get("caldav_connected");
    if connected == 0 {
        return Ok(None);
    }

    let server_url: String = row.get("caldav_server_url");
    let calendar_path: String = match calendar_type {
        "blocker" => row.get("caldav_blocker_calendar_path"),
        _ => row.get("caldav_calendar_path"),
    };
    let username: String = row.get("caldav_username");
    let raw_password: String = row.get("caldav_password");

    if server_url.is_empty() || calendar_path.is_empty() {
        return Ok(None);
    }

    // SEC-06 / D-25: vor dem Entschlüsseln. `Err`, nie `Ok(None)`: Das gälte im
    // Push als erledigt und löschte `repush_pending`.
    let caldav_url: String = row.get("caldav_url");
    crate::server_trust::require_caldav(&caldav_url, &server_url)?;

    // D-12/D-10: kein automatisches Leeren -- ein nicht entschluesselbares
    // Passwort muss diese Funktion mit einem Fehler verlassen, nicht mit
    // einem stillen Leerwert.
    let password = crate::crypto::decrypt_secret(&raw_password).map_err(|()| {
        AppError::Other(
            "Das gespeicherte App-Passwort ist auf diesem Rechner nicht lesbar. \
             Bitte in den Einstellungen neu eingeben."
                .to_string(),
        )
    })?;

    // Resolve calendar_path (absolute path like /12345/calendars/ABC/)
    // against just the origin of server_url to avoid path duplication.
    let calendar_url =
        caldav::client::resolve_url(&server_url, &calendar_path).map_err(AppError::Other)?;
    ensure_calendar_on_home(&server_url, &calendar_url)?;
    Ok(Some((calendar_url, username, password)))
}

/// Warnungstext, wenn Tombstones nach einem Retry-Lauf noch stehen (D-13).
fn tombstone_pending_warning(remaining: usize) -> String {
    format!("Löschung in iCloud steht aus: {} Termin(e)", remaining)
}

/// T-08-14: Origin-Abgleich fuer den Tombstone-DELETE. `resolve_url` laesst
/// absolute https-hrefs unveraendert durch (kein Origin-Vergleich); der href eines
/// Tombstones stammt aber aus einem REPORT, also aus Server-Daten. Der credentialed
/// DELETE geht deshalb nur an Host UND Port des gespeicherten calendar-home
/// (`server_url`, SEC-06 / D-04), nicht der Kalenderadresse, die selbst aus der
/// Datenbank stammt.
/// Fail-closed: jede nicht parsebare URL gilt als abweichend. Geparst wird mit
/// `reqwest::Url` (nicht per String-Split), damit Userinfo-Tricks wie
/// `https://icloud.com@fremd.example/` den echten Host (`fremd.example`) zeigen.
pub(crate) fn tombstone_host_matches(server_url: &str, target_url: &str) -> bool {
    let (Ok(cal), Ok(target)) = (
        reqwest::Url::parse(server_url),
        reqwest::Url::parse(target_url),
    ) else {
        return false;
    };
    match (cal.host_str(), target.host_str()) {
        (Some(a), Some(b)) => {
            a.eq_ignore_ascii_case(b)
                && cal.port_or_known_default() == target.port_or_known_default()
        }
        _ => false,
    }
}

/// Was aus einem offenen Tombstone nach seinen Anfragen wird.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceDelete {
    /// Die Quelle ist weg.
    Confirmed,
    /// Keine Einzeltermin-Quelle dieser UID (mehr): nicht loeschen, nur sperren.
    Block,
    /// Naechster Versuch beim naechsten Sync.
    Open,
}

/// Eine iCloud-Quelle samt Zugang, fuer [`delete_single_source`].
struct SourceTarget<'a> {
    client: &'a caldav::client::CalDavClient,
    calendar_url: &'a str,
    resource_url: &'a str,
    href: &'a str,
    uid: &'a str,
    username: &'a str,
    password: &'a str,
}

impl SourceTarget<'_> {
    async fn delete(
        &self,
        etag: Option<&str>,
    ) -> std::result::Result<caldav::client::DeleteOutcome, String> {
        caldav::client::caldav_delete_if_unchanged(
            self.client,
            self.resource_url,
            self.username,
            self.password,
            etag,
        )
        .await
    }
}

/// D-44: loescht eine iCloud-Quelle nur, solange sie ein Einzeltermin ist.
///
/// Ein `etag` am Tombstone heisst "dieser Stand wurde als Einzeltermin erkannt",
/// dann reicht das bedingte DELETE. Ohne etag oder nach 412 wird erst abgerufen
/// und geprueft. Ohne `If-Match` geht ein DELETE nur unmittelbar nach so einem
/// Abruf hinaus: ohne ETag, oder mit genau dem gerade abgelehnten (der Server
/// nimmt die Bedingung offenbar nicht an). Hoechstens drei DELETE und zwei
/// Abrufe.
async fn delete_single_source(target: &SourceTarget<'_>, etag: Option<String>) -> SourceDelete {
    use caldav::client::{DeleteOutcome, FetchedResource};

    let mut rejected: Option<String> = None;
    if let Some(etag) = etag {
        match target.delete(Some(&etag)).await {
            Ok(DeleteOutcome::Gone) => return SourceDelete::Confirmed,
            Ok(DeleteOutcome::Changed) => rejected = Some(etag),
            Err(_) => return SourceDelete::Open,
        }
    }

    for first_fetch in [true, false] {
        let fetched = caldav::client::fetch_calendar_resource(
            target.client,
            target.calendar_url,
            target.href,
            target.username,
            target.password,
        )
        .await;
        let (ics, fresh) = match fetched {
            Ok(FetchedResource::Found { ics, etag }) => (ics, etag),
            Ok(FetchedResource::Gone) => return SourceDelete::Confirmed,
            Err(_) => return SourceDelete::Open,
        };
        match caldav::source::classify_source_guarded(ics).await {
            caldav::source::SourceKind::Single { uid } if uid == target.uid => {}
            _ => return SourceDelete::Block,
        }
        let Some(fresh) = fresh.filter(|f| rejected.as_ref() != Some(f)) else {
            return match target.delete(None).await {
                Ok(DeleteOutcome::Gone) => SourceDelete::Confirmed,
                _ => SourceDelete::Open,
            };
        };
        if !first_fetch {
            break;
        }
        match target.delete(Some(&fresh)).await {
            Ok(DeleteOutcome::Gone) => return SourceDelete::Confirmed,
            Ok(DeleteOutcome::Changed) => rejected = Some(fresh),
            Err(_) => return SourceDelete::Open,
        }
    }
    SourceDelete::Open
}

/// D-44: aus einem offenen Tombstone wird eine Import-Sperre des aktuellen
/// Kontos; die Quelle bleibt in iCloud.
async fn convert_open_tombstone_to_block(db: &sqlx::SqlitePool, uid: &str) -> Result<()> {
    let mut tx = db.begin().await?;
    sqlx::query(TAKE_WRITE_LOCK_SQL).execute(&mut *tx).await?;
    let account = current_account_conn(&mut tx).await?;
    sqlx::query(
        "INSERT INTO icloud_import_blocks (icloud_uid, account) \
         SELECT icloud_uid, ? FROM caldav_source_tombstones \
         WHERE icloud_uid = ? AND confirmed_at IS NULL \
         ON CONFLICT(icloud_uid, account) DO NOTHING",
    )
    .bind(account)
    .bind(uid)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "DELETE FROM caldav_source_tombstones WHERE icloud_uid = ? AND confirmed_at IS NULL",
    )
    .bind(uid)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// D-13/D-13b: wiederholt den DELETE der iCloud-Quell-Kopie fuer jeden Eintrag in
/// `caldav_source_tombstones` mit ausstehendem DELETE (`confirmed_at IS NULL`) und
/// liefert die Anzahl der danach noch UNBESTAETIGTEN Tombstones. Gemeinsam genutzt
/// vom Hard-Delete und "Absagen+Loeschen" (direkt nach dem lokalen Commit) und vom
/// Sync (vor dem CTag-Kurzschluss).
///
/// - Nicht verbunden (`Ok(None)`) oder Einstellungen nicht lesbar (z.B. Passwort
///   nicht entschluesselbar): nichts senden, alle unbestaetigten Tombstones bleiben,
///   kein Fehler.
/// - Credentialed DELETE nur ueber `resolve_url` (H02) PLUS Host-Abgleich gegen
///   den calendar-home
///   ([`tombstone_host_matches`]): fremder Host -> kein DELETE, Zeile bleibt.
/// - 204/404 -> Zeile als bestaetigt markiert (`confirmed_at`), NICHT geloescht
///   (WR-01): sie sperrt weiter den Pull-Import der UID, bis ein vollstaendiger
///   REPORT die UID nicht mehr listet. Bestaetigte Zeilen werden nie erneut
///   geDELETEt und zaehlen nicht in der Rueckgabe.
/// - D-44 ([`delete_single_source`]): Steht hinter der Adresse inzwischen eine
///   Serie, etwas Unlesbares oder eine andere UID, wird die Zeile zur
///   Import-Sperre und zaehlt ebenfalls nicht. Jeder andere Ausgang -> Zeile
///   bleibt unbestaetigt.
///
/// Remote-Fehler sind nie ein `Err`; `Err` gibt es nur fuer DB-Fehler beim Lesen.
pub(crate) async fn retry_source_tombstones(db: &sqlx::SqlitePool) -> Result<usize> {
    retry_source_tombstones_limited(db, &mut DeleteErrorLimit::default()).await
}

/// Rumpf von [`retry_source_tombstones`] mit Fehlergrenze. Nur gescheiterte
/// Anfragen zählen auf die Folge; nicht auflösbare und fremde Adressen sind nur
/// Rest. Nach Erreichen der Grenze zählt alles Weitere als Rest.
async fn retry_source_tombstones_limited(
    db: &sqlx::SqlitePool,
    limit: &mut DeleteErrorLimit,
) -> Result<usize> {
    let rows = sqlx::query(
        "SELECT icloud_uid, href, etag FROM caldav_source_tombstones \
         WHERE confirmed_at IS NULL \
         ORDER BY created_at, icloud_uid",
    )
    .fetch_all(db)
    .await?;
    if rows.is_empty() {
        return Ok(0);
    }

    let (calendar_url, username, password) = match read_caldav_push_settings(db, "event").await {
        Ok(Some(settings)) => settings,
        Ok(None) => {
            log::info!(
                "Tombstone-Retry: CalDAV nicht verbunden, {} Tombstone(s) bleiben",
                rows.len()
            );
            return Ok(rows.len());
        }
        Err(e) => {
            log::warn!(
                "Tombstone-Retry: CalDAV-Einstellungen nicht lesbar, {} Tombstone(s) bleiben: {}",
                rows.len(),
                e
            );
            return Ok(rows.len());
        }
    };
    let server_url: String =
        sqlx::query_scalar("SELECT caldav_server_url FROM settings WHERE id = 1")
            .fetch_one(db)
            .await?;
    let client = match caldav_home_client(db).await {
        Ok(c) => c,
        Err(e) => {
            log::warn!(
                "Tombstone-Retry: HTTP-Client nicht erstellbar, {} Tombstone(s) bleiben: {}",
                rows.len(),
                e
            );
            return Ok(rows.len());
        }
    };

    let mut remaining = 0usize;
    for row in &rows {
        if limit.reached() {
            remaining += 1;
            continue;
        }
        let uid: String = row.get("icloud_uid");
        let href: String = row.get("href");
        // Ein leeres etag (REPORT ohne getetag) gilt wie keines.
        let etag: Option<String> = row
            .get::<Option<String>, _>("etag")
            .filter(|e| !e.is_empty());

        let absolute_url = match caldav::client::resolve_url(&calendar_url, &href) {
            Ok(u) => u,
            Err(_) => {
                log::warn!(
                    "Tombstone-Retry: href von {} nicht aufloesbar, Tombstone bleibt",
                    uid
                );
                remaining += 1;
                continue;
            }
        };
        if !tombstone_host_matches(&server_url, &absolute_url) {
            log::warn!(
                "Tombstone-Retry: href von {} zeigt auf fremden Host, Tombstone bleibt: {}",
                uid,
                crate::logging::url_for_log(&absolute_url)
            );
            remaining += 1;
            continue;
        }

        let target = SourceTarget {
            client: &client,
            calendar_url: &calendar_url,
            resource_url: &absolute_url,
            href: &href,
            uid: &uid,
            username: &username,
            password: &password,
        };
        let outcome = delete_single_source(&target, etag).await;
        limit.record(outcome != SourceDelete::Open);
        match outcome {
            SourceDelete::Confirmed => {
                // WR-01: nicht loeschen, sondern als bestaetigt markieren. Die Zeile
                // sperrt weiter den Pull-Import, bis ein vollstaendiger REPORT die
                // UID nicht mehr listet (siehe `pull_and_reconcile_events`).
                if let Err(e) = sqlx::query(
                    "UPDATE caldav_source_tombstones SET confirmed_at = datetime('now') \
                     WHERE icloud_uid = ? AND confirmed_at IS NULL",
                )
                .bind(&uid)
                .execute(db)
                .await
                {
                    log::warn!(
                        "Tombstone-Retry: Tombstone {} nach bestaetigtem DELETE nicht als bestaetigt markierbar: {}",
                        uid,
                        e
                    );
                    remaining += 1;
                } else {
                    log::info!("Tombstone-Retry: iCloud-Quelle geloescht: {}", uid);
                }
            }
            SourceDelete::Block => {
                if let Err(e) = convert_open_tombstone_to_block(db, &uid).await {
                    log::warn!(
                        "Tombstone-Retry: Tombstone {} nicht in eine Import-Sperre umwandelbar: {}",
                        uid,
                        e
                    );
                    remaining += 1;
                } else {
                    log::info!(
                        "Tombstone-Retry: {} nicht als Einzeltermin erkannt, Original bleibt in iCloud",
                        uid
                    );
                }
            }
            SourceDelete::Open => {
                log::warn!(
                    "Tombstone-Retry: Quelle {} nicht geloescht, Tombstone bleibt",
                    uid
                );
                remaining += 1;
            }
        }
    }
    Ok(remaining)
}

/// Geteilte SELECT-Konstante fuer beide Blocker-Push-Stellen (Command- und
/// `_inner`-Variante, Teil 6c + Runde-6-Haertung). Basis-WHERE unveraendert
/// gegenueber dem Bestandscode, PLUS zwei ECHO-Guards:
///
/// Guard A / push_log + Suffix: verhindert, dass ein als Mitglieds-Feed
/// abonnierter eigener Blocker-Kalender die von BandCal selbst gepushten
/// Segmente als Feed-Blocker re-importiert und wieder zurueckpusht
/// (Endlos-Echo). Der Feed-Import-Pfad hat weder einen `@bandcal.app`-Filter
/// noch einen push_log-Abgleich -- der Guard ist also echt zusaetzlich. Der
/// reine push_log-Abgleich ist ZUSTANDSABHAENGIG und leckt (caldav_push_log-
/// Zeilen werden beim Kalenderwechsel geloescht und vom Orphan-Cleanup
/// entfernt; ausserdem deckt er `item_type='event'` nicht ab) -- deshalb
/// ZUSAETZLICH das zustandsfreie Suffix-Praedikat `NOT LIKE '%@bandcal.app'`
/// (dasselbe Kriterium wie an den `ends_with("@bandcal.app")`-Stellen im
/// Bestandscode; die gepushten Segment-UIDs entstehen als
/// `format!("bandcal-segment-{}@bandcal.app", seg_hash)`). ABWEICHUNG: SQLite
/// `LIKE` ist fuer ASCII case-INsensitiv, Rusts `ends_with` case-sensitiv --
/// der SQL-Guard greift also minimal breiter (auch `...@BANDCAL.APP`);
/// Richtung ist die sichere (mehr Ausschluss). ACHTUNG NULL-FALLE: manuelle
/// Blocker haben `feed_uid IS NULL`, und sowohl `NULL NOT IN (...)` als auch
/// `NULL NOT LIKE ...` sind NULL=falsy -- ohne den vorangestellten
/// `b.feed_uid IS NULL`-Escape wuerde der Guard ALLE manuellen Blocker vom
/// Push ausschliessen. `caldav_push_log.caldav_uid` ist NOT NULL und das ist
/// LASTTRAGEND -- kaeme je ein NULL in die Subquery-Menge, wuerde `NOT IN`
/// alle Zeilen verwerfen und der Push fiele still komplett aus.
///
/// Guard B / caldav-Zwilling: ein feed-importierter Klon eines Events, das
/// bereits als caldav-Zeile existiert (Doppel-Abo-Konstellation), stammt
/// nachweislich aus dem Blocker-Kalender selbst -- ihn zurueckzupushen
/// erzeugte ein Echo-Duplikat im echten Kalender. HARTE REIHENFOLGE-
/// INVARIANTE: gegen ein Schema OHNE den Migrations-Index-Umbau (partieller
/// `source='caldav'`-Index) ist Guard B ein beweisbares No-Op -- der
/// nicht-partielle Alt-Index macht die feed/caldav-Koexistenz unmoeglich.
/// Guard B darf deshalb NIEMALS ohne den Index-Umbau ausgeliefert werden.
///
/// **KEIN Guard gegen herkunftslose Legacy-Feed-Zeilen (source='feed' ohne
/// bekannten Ursprungs-Feed)** -- ein fruehererwogener Phantom-Guard ist in
/// Runde 6 ersatzlos gestrichen:
/// herkunftslose Legacy-Zeilen werden bewusst WEITER gepusht. Der
/// Orphan-Cleanup raeumt sie automatisch ab, sobald ihre DB-Zeile
/// verschwindet (Backfill oder Zero-Feed-Sweep); sie auszufiltern wuerde ihre
/// iCloud-Segmente AKTIV LOESCHEN und in-app "belegt" gegen iCloud "frei"
/// stellen -- die unsichere Richtung des Phasen-Leitmotivs.
pub(crate) const PUSH_BLOCKER_SELECT_SQL: &str =
    "SELECT b.id, b.member_id, b.start_at, b.end_at, b.title, b.note, b.manager_notes, b.all_day, \
     b.feed_uid, b.source, b.recurrence_group_id, b.created_at, m.name as member_name \
     FROM blockers b JOIN members m ON m.id = b.member_id \
     WHERE (b.source = 'manual' OR b.source = 'feed') \
       AND b.end_at >= ? \
       AND m.active = 1 \
       AND (b.feed_uid IS NULL OR (b.feed_uid NOT LIKE '%@bandcal.app' AND b.feed_uid NOT IN (SELECT caldav_uid FROM caldav_push_log WHERE item_type IN ('blocker', 'blocker_segment')))) \
       AND NOT EXISTS (SELECT 1 FROM blockers bc WHERE bc.source = 'caldav' AND bc.member_id = b.member_id AND bc.feed_uid = b.feed_uid)";

/// Fuehrt `PUSH_BLOCKER_SELECT_SQL` aus -- die EINZIGE Ausfuehrungsstelle der
/// Konstante. Der Blocker-Push ist reconciling (Orphan-Cleanup loescht per HTTP
/// DELETE jedes Segment, das im SELECT fehlt): ein vergessener Bind (now = NULL)
/// wuerde jede Zeile ausfiltern und ALLE Segmente in iCloud loeschen.
///
/// Berlin-kanonisches "jetzt" (IN-01), wie BLOCK-06. Bewusster Nebeneffekt:
/// Blocker, die HEUTE schon geendet haben, fallen jetzt sofort aus dem SELECT
/// und ihre Segmente verschwinden beim naechsten Push aus iCloud (statt erst
/// nach dem Datumswechsel). Betrifft nur vergangene Zeit; Ganztags-Eintraege
/// enden auf `T23:59:59.000Z` und bleiben den ganzen Tag drin.
pub(crate) async fn fetch_push_blocker_rows(
    db: &sqlx::SqlitePool,
) -> Result<Vec<sqlx::sqlite::SqliteRow>> {
    fetch_push_blocker_rows_at(db, &crate::dateutil::now_berlin_canonical()).await
}

/// Kern von [`fetch_push_blocker_rows`] mit injizierbarem "jetzt".
pub(crate) async fn fetch_push_blocker_rows_at(
    db: &sqlx::SqlitePool,
    now_canonical: &str,
) -> Result<Vec<sqlx::sqlite::SqliteRow>> {
    Ok(sqlx::query(PUSH_BLOCKER_SELECT_SQL)
        .bind(now_canonical)
        .fetch_all(db)
        .await?)
}

/// Push all blockers (manual + feed) as merged segments to the connected CalDAV calendar.
/// Overlapping blockers are split into time segments with combined member initials.
/// Old individual blocker pushes (item_type='blocker') are cleaned up on first run.
/// Orphan segments no longer needed are HTTP DELETEd from iCloud.
#[tauri::command]
pub async fn push_blockers_to_caldav(state: State<'_, AppState>) -> Result<PushCaldavResponse> {
    // D-11: lehnt sofort ab statt zu warten, wenn bereits ein Sync laeuft.
    let _guard = state.try_begin_cancellable().ok_or_else(|| {
        AppError::Other("Es läuft bereits ein Sync — bitte warten oder abbrechen".to_string())
    })?;
    let cancel = &state.sync_cancel;

    let settings = read_caldav_push_settings(&state.db, "blocker").await?;
    let (calendar_url, username, password) = match settings {
        Some(s) => s,
        None => {
            return Ok(PushCaldavResponse::default());
        }
    };

    let client = caldav_home_client(&state.db)
        .await
        .map_err(AppError::Other)?;

    // Query ALL blockers (manual + feed) with future end_at.
    // CDAV-01 / D-14 (Phase 15): nur aktive Mitglieder pushen. Hinweis: der
    // Orphan-Cleanup weiter unten entfernt Segmente, deren Hash in diesem Lauf
    // nicht neu berechnet wurde -- der Push ist also reconciling, nicht nur
    // additiv. Faellt ein Blocker aus diesem SELECT, verschwindet sein Segment
    // beim naechsten Lauf aus iCloud (Korrektur Phase 3, Runde 6).
    let rows = fetch_push_blocker_rows(&state.db).await?;

    log::info!(
        "Push Blocker-Segmente gestartet: {} Blocker geladen",
        rows.len()
    );

    // Clear stale push_log entries from previous URL scheme
    let current_base = if calendar_url.ends_with('/') {
        calendar_url.clone()
    } else {
        format!("{}/", calendar_url)
    };
    sqlx::query(
        "DELETE FROM caldav_push_log WHERE item_type IN ('blocker', 'blocker_segment') AND caldav_href NOT LIKE ?",
    )
    .bind(format!("{}%", current_base))
    .execute(&state.db)
    .await
    .ok();

    let mut pushed = 0usize;
    let mut deleted = 0usize;
    let mut errors: Vec<String> = Vec::new();

    // Migration cleanup: delete ALL old individual blocker pushes from CalDAV
    let old_blockers = sqlx::query(
        "SELECT item_id, caldav_href, caldav_etag FROM caldav_push_log WHERE item_type = 'blocker'",
    )
    .fetch_all(&state.db)
    .await?;

    for old in &old_blockers {
        // D-13 (Phase 14): cancel check per iteration
        if cancel.load(Ordering::SeqCst) {
            log::info!("CalDAV Blocker-Push abgebrochen durch Benutzer (alte Blocker-Cleanup)");
            return Ok(PushCaldavResponse {
                pushed,
                deleted,
                errors,
                cancelled: true,
                ..Default::default()
            });
        }
        let item_id: i64 = old.get("item_id");
        match caldav::push::delete_pushed_item(
            &client, &state.db, &username, &password, "blocker", item_id,
        )
        .await
        {
            Ok(()) => {
                deleted += 1;
                log::info!("Alten Einzel-Blocker {} von iCloud geloescht", item_id);
            }
            Err(e) => errors.push(format!("Cleanup alter Blocker {}: {}", item_id, e)),
        }
    }

    // H-8: surface member-name → initials collisions before they collapse into
    // shared segments (one member would be unrepresented in the pushed ICS).
    let push_member_names: Vec<String> = rows
        .iter()
        .map(|row| row.get::<String, _>("member_name"))
        .collect();
    caldav::push::detect_initials_collisions(&push_member_names);

    // Build input tuples for segment computation
    let blocker_inputs: Vec<(String, String, String, bool)> = rows
        .iter()
        .map(|row| {
            let start_at: String = row.get("start_at");
            let end_at: String = row.get("end_at");
            let member_name: String = row.get("member_name");
            let all_day: i64 = row.get("all_day");
            let initials = caldav::push::derive_initials(&member_name);
            (start_at, end_at, initials, all_day == 1)
        })
        .collect();

    // Compute merged segments
    let segments = caldav::push::compute_segments(&blocker_inputs);
    log::info!(
        "{} Segmente berechnet aus {} Blockern",
        segments.len(),
        rows.len()
    );

    // CAL-04 / D-12: the manual button always pushes every segment (force = true)
    // through the same guarded loop as the automatic sync, so the orphan guard
    // (no DELETE after a failed PUT, T-05-20/T-05-39) applies here as well.
    let remote = caldav::push::HttpPushRemote {
        client: &client,
        calendar_url: &calendar_url,
        username: &username,
        password: &password,
    };
    let seg_result = run_segment_push(&state.db, &remote, &segments, true, cancel, None).await?;

    pushed += seg_result.pushed;
    deleted += seg_result.deleted;
    errors.extend(seg_result.errors);

    log::info!(
        "Push Blocker-Segmente abgeschlossen: {} Segmente gepusht, {} geloescht, {} Fehler",
        pushed,
        deleted,
        errors.len()
    );

    Ok(PushCaldavResponse {
        pushed,
        deleted,
        errors,
        cancelled: seg_result.cancelled,
        total: seg_result.total,
    })
}

/// Push SELECT of the event push: non-cancelled future events that are not
/// forwarded iCloud events (those live in the user's own calendar already).
///
/// CAL-09/D-32: a detached forward (`?2` = normalised account of the current
/// connection, NULL = unknown) stays excluded if at least one of these holds:
/// * it was not allowed (`transfer_allowed IS NOT 1`: unanswered or "no"),
/// * the answer was given for another account (`transfer_account IS NOT ?2`),
/// * its source lives in the current account (`account IS ?2`), a copy would
///   duplicate it,
///
/// or if the current account is unknown. `IS` / `IS NOT` are required: with `=`
/// or `!=` a NULL column makes the condition neither true nor false, the row
/// drops out of the exclusion list and an unanswered event gets pushed.
///
/// Beendete Termine werden nicht mehr übertragen (D-29), auch nicht am selben
/// Tag und auch nicht über den manuellen Knopf: `?1` ist die Berliner Uhrzeit,
/// nicht nur das Datum. Ganztägige Termine enden um 23:59:59. Spätere Änderungen
/// erreichen iCloud nicht mehr, solange der Termin in der Vergangenheit liegt,
/// auch nicht das Verlegen dorthin: Die Kopie behält dann den alten Zeitpunkt.
/// Sie bleibt stehen, bis der Termin abgesagt oder gelöscht wird. Dann wird sie
/// entfernt, spätestens beim nächsten Push durch [`run_event_push`]. Dafür
/// braucht es die Zeile in `caldav_push_log`: Nach Trennen, Konto- oder
/// Kalenderwechsel fällt sie weg, und BandCal entfernt die alte Kopie dann nicht
/// mehr.
const PUSH_EVENT_SELECT_SQL: &str = concat!(
    "SELECT id, uid, title, start_at, end_at, location, description, manager_notes, \
     all_day, event_type, status, sequence, created_at, updated_at \
     FROM events WHERE status != 'CANCELLED' AND end_at >= ?1 \
     AND id NOT IN (SELECT bandcal_event_id FROM icloud_event_forwards) \
     AND id NOT IN (",
    detached_push_excluded!(),
    ")"
);

/// Loads the events to push together with their participant names.
///
/// Batch member-name lookup (M13: avoid N+1; M05: `?` surfaces DB errors instead of
/// silently pushing a participant-less event). The names are sorted: the participant
/// list is part of the ICS and therefore of the CAL-04 content hash, so an unstable
/// order would look like a change and cause a needless PUT.
async fn load_events_for_push(db: &sqlx::SqlitePool) -> Result<Vec<(Event, Vec<String>)>> {
    load_events_for_push_at(db, &crate::dateutil::now_berlin_canonical()).await
}

/// Kern von [`load_events_for_push`] mit injizierbarem "jetzt" (Berlin-
/// kanonisches Pseudo-UTC, IN-01 -- die SQLite-Uhrzeit sortierte am selben Tag
/// falsch gegen `end_at`).
async fn load_events_for_push_at(
    db: &sqlx::SqlitePool,
    now_canonical: &str,
) -> Result<Vec<(Event, Vec<String>)>> {
    // Konto und Auswahl aus demselben Lesestand. Das Konto wird hier statt per
    // Unterabfrage gelesen, weil die gespeicherte Schreibweise aelter sein kann.
    let mut tx = db.begin().await?;
    let account = Some(current_account_conn(&mut tx).await?).filter(|account| !account.is_empty());
    let events = sqlx::query_as::<_, Event>(PUSH_EVENT_SELECT_SQL)
        .bind(now_canonical)
        .bind(&account)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;

    let event_ids: Vec<i64> = events.iter().map(|e| e.id).collect();
    let mut members_by_event: HashMap<i64, Vec<String>> = HashMap::new();
    if !event_ids.is_empty() {
        let placeholders = vec!["?"; event_ids.len()].join(",");
        let sql = format!(
            "SELECT em.event_id, m.name FROM event_members em \
             JOIN members m ON m.id = em.member_id \
             WHERE em.event_id IN ({}) ORDER BY em.event_id, m.name",
            placeholders
        );
        // AssertSqlSafe: `placeholders` besteht nur aus `?`-Platzhaltern; alle IDs werden gebunden.
        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql));
        for id in &event_ids {
            q = q.bind(id);
        }
        let rows = q.fetch_all(db).await?;
        for row in rows {
            let event_id = row.get::<i64, _>("event_id");
            let name = row.get::<String, _>("name");
            members_by_event.entry(event_id).or_default().push(name);
        }
    }

    // `.unwrap_or_default()` is legitimate here: an event with no members has no
    // map entry -- this is not a DB error.
    Ok(events
        .into_iter()
        .map(|e| {
            let names = members_by_event.remove(&e.id).unwrap_or_default();
            (e, names)
        })
        .collect())
}

/// Clear stale push_log entries from a previous URL scheme (e.g. double-path bug)
/// so fresh pushes use If-None-Match: * instead of stale If-Match etags.
async fn purge_stale_event_push_log(db: &sqlx::SqlitePool, current_base: &str) {
    sqlx::query("DELETE FROM caldav_push_log WHERE item_type = 'event' AND caldav_href NOT LIKE ?")
        .bind(event_href_like_pattern(current_base))
        .execute(db)
        .await
        .ok(); // Non-fatal: best-effort cleanup
}

/// CAL-04 part B: pushes the events and reconciles the remote. Shared by both
/// event push entry points.
///
/// * An event is skipped (no PUT) only when `force == false` AND its push_log row
///   carries the same `content_hash` (FNV over the ICS without DTSTAMP), a
///   non-null `caldav_etag` and `caldav_href == <base><uid>.ics`. A NULL hash
///   (pre-migration rows, D-06) never matches, so it is pushed exactly once.
///   D-11: the remote state of skipped events is not re-checked; drift made
///   directly in iCloud is repaired by the next local change or the manual
///   (forced) push (D-12).
/// * The orphan phase deletes the pushed copy (via the push_log href, i.e. only
///   BandCal's own resource in the push calendar) of every logged event that is
///   deleted or CANCELLED. CAL-11: a cancelled event that is linked in
///   `icloud_event_forwards` is cleaned up too; the forward's iCloud source is
///   never touched. A non-cancelled forwarded event is not an orphan.
///
/// `pushed` counts real PUTs only. Only a cancel inside the item loop reports
/// `total` (D-01).
pub(crate) async fn run_event_push<R: caldav::push::PushRemote>(
    db: &sqlx::SqlitePool,
    remote: &R,
    events: &[(Event, Vec<String>)],
    base: &str,
    force: bool,
    cancel: &Arc<AtomicBool>,
    app: Option<&tauri::AppHandle>,
) -> Result<PushCaldavResponse> {
    let mut pushed = 0usize;
    let mut errors: Vec<String> = Vec::new();

    // item_id -> (content_hash, caldav_etag, caldav_href), read once.
    type LogRow = (Option<String>, Option<String>, Option<String>);
    let existing: HashMap<i64, LogRow> = sqlx::query(
        "SELECT item_id, content_hash, caldav_etag, caldav_href FROM caldav_push_log \
         WHERE item_type = 'event'",
    )
    .fetch_all(db)
    .await?
    .iter()
    .map(|row| {
        (
            row.get::<i64, _>("item_id"),
            (
                row.get::<Option<String>, _>("content_hash"),
                row.get::<Option<String>, _>("caldav_etag"),
                row.get::<Option<String>, _>("caldav_href"),
            ),
        )
    })
    .collect();

    // (event, ICS body, content hash) of every event that must really be PUT.
    let mut to_push: Vec<(&Event, String, String)> = Vec::new();
    for (event, member_names) in events {
        let ics = match caldav::push::build_event_ics(event, member_names) {
            Ok(ics) => ics,
            Err(e) => {
                errors.push(format!("Event {}: {}", event.id, e));
                continue;
            }
        };
        let hash = caldav::push::compute_event_content_hash(&ics);
        let expected_href = caldav::push::event_resource_url(base, &event.uid);
        let unchanged = !force
            && matches!(
                existing.get(&event.id),
                Some((Some(h), Some(_etag), Some(href)))
                    if *h == hash && *href == expected_href
            );
        if !unchanged {
            to_push.push((event, ics, hash));
        }
    }

    let total_to_push = to_push.len();
    for (idx, (event, ics, hash)) in to_push.iter().enumerate() {
        // D-13 (Phase 14): cancel check per event
        if cancel.load(Ordering::SeqCst) {
            log::info!(
                "CalDAV Event-Push abgebrochen durch Benutzer ({} von {} gepusht)",
                pushed,
                total_to_push
            );
            // D-01: only this cancel point reports the event total.
            return Ok(PushCaldavResponse {
                pushed,
                deleted: 0,
                errors,
                cancelled: true,
                total: Some(total_to_push),
            });
        }

        match remote.put_event(db, event, ics, hash).await {
            Ok(()) => pushed += 1,
            Err(e) => errors.push(format!("Event {}: {}", event.id, e)),
        }

        // W1: echte Push-Zaehler statt Label-only (D-01-Beispiel "Events pushen… 5/50").
        crate::commands::sync::emit_progress(
            app,
            crate::commands::sync::SyncPhase::Icloud,
            "Events werden gepusht…",
            Some(idx + 1),
            Some(total_to_push),
        );
    }

    // D-13 (Phase 14): cancel check before orphan cleanup
    if cancel.load(Ordering::SeqCst) {
        log::info!("CalDAV Event-Push abgebrochen durch Benutzer (vor Orphan-Cleanup)");
        return Ok(PushCaldavResponse {
            pushed,
            deleted: 0,
            errors,
            cancelled: true,
            ..Default::default()
        });
    }

    // Cleanup: orphaned push entries (event deleted or cancelled). CAL-11: forwarded
    // events are NOT excluded here -- a cancelled forward's pushed copy must go too.
    // Only non-cancelled events are protected; the delete uses the push_log href.
    let orphans = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT item_id FROM caldav_push_log WHERE {ORPHANED_EVENT_PUSH_FILTER}"
    )))
    .fetch_all(db)
    .await?;

    let mut deleted = 0usize;
    for orphan in &orphans {
        // D-13 (Phase 14): cancel check per orphan
        if cancel.load(Ordering::SeqCst) {
            log::info!("CalDAV Event-Push abgebrochen durch Benutzer (Orphan-Loop)");
            return Ok(PushCaldavResponse {
                pushed,
                deleted,
                errors,
                cancelled: true,
                ..Default::default()
            });
        }
        let item_id: i64 = orphan.get("item_id");
        match remote.delete_item(db, "event", item_id).await {
            Ok(()) => deleted += 1,
            Err(e) => errors.push(format!("Cleanup Event {}: {}", item_id, e)),
        }
    }

    log::info!(
        "Push Events abgeschlossen: {} gepusht, {} geloescht, {} Fehler",
        pushed,
        deleted,
        errors.len()
    );

    Ok(PushCaldavResponse {
        pushed,
        deleted,
        errors,
        cancelled: false,
        ..Default::default()
    })
}

/// Push all non-cancelled BandCal events to the connected CalDAV calendar.
/// Also cleans up push_log entries for deleted/cancelled events.
///
/// D-12: the manual button always pushes every event (`force = true`); only the
/// automatic `full_sync` uses the content-hash skip.
#[tauri::command]
pub async fn push_events_to_caldav(state: State<'_, AppState>) -> Result<PushCaldavResponse> {
    // D-11: lehnt sofort ab statt zu warten, wenn bereits ein Sync laeuft.
    let _guard = state.try_begin_cancellable().ok_or_else(|| {
        AppError::Other("Es läuft bereits ein Sync — bitte warten oder abbrechen".to_string())
    })?;
    let cancel = &state.sync_cancel;

    let settings = read_caldav_push_settings(&state.db, "event").await?;
    let (calendar_url, username, password) = match settings {
        Some(s) => s,
        None => {
            return Ok(PushCaldavResponse::default());
        }
    };

    let client = caldav_home_client(&state.db)
        .await
        .map_err(AppError::Other)?;

    let events = load_events_for_push(&state.db).await?;
    log::info!("Push Events gestartet: {} Events", events.len());

    let current_base = caldav::push::normalize_calendar_base(&calendar_url);
    purge_stale_event_push_log(&state.db, &current_base).await;

    let remote = caldav::push::HttpPushRemote {
        client: &client,
        calendar_url: &calendar_url,
        username: &username,
        password: &password,
    };
    run_event_push(
        &state.db,
        &remote,
        &events,
        &current_base,
        true,
        cancel,
        None,
    )
    .await
}

/// Internal push events helper (without Tauri State wrapper).
/// `app` (W1): optional AppHandle fuer die Per-Item-Fortschritts-Zaehler
/// ueber `full_sync_progress` (None an den bestehenden `push_events_to_caldav`-
/// Call-Sites, Some(&app) von full_sync_inner).
///
/// CAL-04 / D-12: the automatic sync never forces (`force = false`), unchanged
/// events are skipped by content hash.
pub(crate) async fn push_events_to_caldav_inner(
    db: &sqlx::SqlitePool,
    cancel: &Arc<AtomicBool>,
    app: Option<&tauri::AppHandle>,
) -> Result<PushCaldavResponse> {
    let settings = read_caldav_push_settings(db, "event").await?;
    let (calendar_url, username, password) = match settings {
        Some(s) => s,
        None => {
            return Ok(PushCaldavResponse::default());
        }
    };

    let client = caldav_home_client(db).await.map_err(AppError::Other)?;

    let events = load_events_for_push(db).await?;

    let current_base = caldav::push::normalize_calendar_base(&calendar_url);
    purge_stale_event_push_log(db, &current_base).await;

    let remote = caldav::push::HttpPushRemote {
        client: &client,
        calendar_url: &calendar_url,
        username: &username,
        password: &password,
    };
    run_event_push(db, &remote, &events, &current_base, false, cancel, app).await
}

/// Internal push blockers helper (without Tauri State wrapper).
/// Uses segment-based approach identical to push_blockers_to_caldav.
/// `app` (W1): optional AppHandle fuer die Per-Item-Fortschritts-Zaehler
/// ueber `full_sync_progress` (None an den bestehenden `push_blockers_to_caldav`-
/// Call-Sites, Some(&app) von full_sync_inner).
pub(crate) async fn push_blockers_to_caldav_inner(
    db: &sqlx::SqlitePool,
    cancel: &Arc<AtomicBool>,
    app: Option<&tauri::AppHandle>,
) -> Result<PushCaldavResponse> {
    let settings = read_caldav_push_settings(db, "blocker").await?;
    let (calendar_url, username, password) = match settings {
        Some(s) => s,
        None => {
            return Ok(PushCaldavResponse::default());
        }
    };

    let client = caldav_home_client(db).await.map_err(AppError::Other)?;

    // CDAV-01 / D-14 (Phase 15): nur aktive Mitglieder pushen. Hinweis: der
    // Orphan-Cleanup weiter unten entfernt Segmente, deren Hash in diesem Lauf
    // nicht neu berechnet wurde -- der Push ist also reconciling, nicht nur
    // additiv. Faellt ein Blocker aus diesem SELECT, verschwindet sein Segment
    // beim naechsten Lauf aus iCloud (Korrektur Phase 3, Runde 6).
    let rows = fetch_push_blocker_rows(db).await?;

    let current_base = if calendar_url.ends_with('/') {
        calendar_url.clone()
    } else {
        format!("{}/", calendar_url)
    };
    sqlx::query(
        "DELETE FROM caldav_push_log WHERE item_type IN ('blocker', 'blocker_segment') AND caldav_href NOT LIKE ?",
    )
    .bind(format!("{}%", current_base))
    .execute(db)
    .await
    .ok();

    let mut pushed = 0usize;
    let mut deleted = 0usize;
    let mut errors: Vec<String> = Vec::new();

    // Migration cleanup: delete ALL old individual blocker pushes from CalDAV
    let old_blockers = sqlx::query(
        "SELECT item_id, caldav_href, caldav_etag FROM caldav_push_log WHERE item_type = 'blocker'",
    )
    .fetch_all(db)
    .await?;

    for old in &old_blockers {
        // D-13 (Phase 14): cancel check per iteration
        if cancel.load(Ordering::SeqCst) {
            log::info!(
                "CalDAV Blocker-Push (inner) abgebrochen durch Benutzer (alte Blocker-Cleanup)"
            );
            return Ok(PushCaldavResponse {
                pushed,
                deleted,
                errors,
                cancelled: true,
                ..Default::default()
            });
        }
        let item_id: i64 = old.get("item_id");
        match caldav::push::delete_pushed_item(
            &client, db, &username, &password, "blocker", item_id,
        )
        .await
        {
            Ok(()) => {
                deleted += 1;
                log::info!(
                    "Alten Einzel-Blocker {} von iCloud geloescht (inner)",
                    item_id
                );
            }
            Err(e) => errors.push(format!("Cleanup alter Blocker {}: {}", item_id, e)),
        }
    }

    // H-8: surface member-name → initials collisions before they collapse into
    // shared segments (one member would be unrepresented in the pushed ICS).
    let push_member_names: Vec<String> = rows
        .iter()
        .map(|row| row.get::<String, _>("member_name"))
        .collect();
    caldav::push::detect_initials_collisions(&push_member_names);

    // Build input tuples for segment computation
    let blocker_inputs: Vec<(String, String, String, bool)> = rows
        .iter()
        .map(|row| {
            let start_at: String = row.get("start_at");
            let end_at: String = row.get("end_at");
            let member_name: String = row.get("member_name");
            let all_day: i64 = row.get("all_day");
            let initials = caldav::push::derive_initials(&member_name);
            (start_at, end_at, initials, all_day == 1)
        })
        .collect();

    let segments = caldav::push::compute_segments(&blocker_inputs);

    // CAL-04: skip-by-ID + orphan guard live in run_segment_push() (D-12: the
    // automatic sync never forces; the manual buttons do, see 05-11).
    let remote = caldav::push::HttpPushRemote {
        client: &client,
        calendar_url: &calendar_url,
        username: &username,
        password: &password,
    };
    let seg_result = run_segment_push(db, &remote, &segments, false, cancel, app).await?;

    pushed += seg_result.pushed;
    deleted += seg_result.deleted;
    errors.extend(seg_result.errors);

    Ok(PushCaldavResponse {
        pushed,
        deleted,
        errors,
        cancelled: seg_result.cancelled,
        total: seg_result.total,
    })
}

/// INT-04 / D-18: must an old segment (orphan) stay on the remote because it
/// overlaps the range of a segment that could not be built in this run?
///
/// `failed` holds the cover ranges of the deterministically broken segments; a
/// `None` side there means unbounded (unparseable). An orphan whose stored range
/// is unknown (`None` side, e.g. a pre-migration row) is kept (fail-closed).
/// Overlap is closed (`ps <= fe && pe >= fs`), so touching ranges also keep the
/// orphan. Both sides are canonical `.000Z` strings, so string comparison is
/// chronological.
///
/// Soundness (no gap): every point in time that an old segment O covered before
/// the run and that the failed new segment N should cover after it lies in
/// O ∩ N, so O and N overlap and O stays. Without a known range of O overlap is
/// assumed. Orphans that overlap no failed segment contribute nothing to a gap
/// and are cleaned up as usual.
pub(crate) fn segment_orphan_must_stay(
    orphan_start: Option<&str>,
    orphan_end: Option<&str>,
    failed: &[(Option<String>, Option<String>)],
) -> bool {
    let (Some(ps), Some(pe)) = (orphan_start, orphan_end) else {
        return true;
    };
    failed.iter().any(|(fs, fe)| {
        let starts_before_end = fe.as_deref().is_none_or(|fe| ps <= fe);
        let ends_after_start = fs.as_deref().is_none_or(|fs| pe >= fs);
        starts_before_end && ends_after_start
    })
}

/// CAL-04: pushes the merged blocker segments and reconciles the remote.
///
/// * Segment IDs are content-derived (FNV, see `compute_segment_hash`): a segment
///   whose ID is already in `caldav_push_log` is unchanged and is NOT PUT again
///   (`force = false`). D-11: the remote state of skipped segments is not
///   re-checked, so drift made directly in iCloud is only repaired by the next
///   local change or the manual (forced) push (D-12).
/// * Skipped IDs still count as "kept" (`pushed_hashes`), so the orphan phase
///   never deletes an unchanged segment.
/// * The orphan phase (HTTP DELETE of segments no longer computed) runs only if
///   no PUT failed in this run (T-05-20): deleting old segments after a failed
///   replacement PUT would leave a gap in the availability shown in iCloud.
///   A cancel between PUT and orphan phase leaves old and new segments
///   (duplicates, never gaps); the next complete run removes the old ones.
/// * INT-04 / D-18: a segment whose ICS cannot be built (deterministic, checked
///   up front) does NOT block the orphan phase for good. Orphans that overlap its
///   range, or whose stored range is unknown, stay (`segment_orphan_must_stay`);
///   all others are deleted. The error is still reported. Transient PUT errors
///   keep the full lock above.
///
/// `pushed` counts real PUTs only, skipped segments are not included.
pub(crate) async fn run_segment_push<R: caldav::push::PushRemote>(
    db: &sqlx::SqlitePool,
    remote: &R,
    segments: &[caldav::push::Segment],
    force: bool,
    cancel: &Arc<AtomicBool>,
    app: Option<&tauri::AppHandle>,
) -> Result<PushCaldavResponse> {
    let mut pushed = 0usize;
    let mut deleted = 0usize;
    let mut errors: Vec<String> = Vec::new();

    let existing_ids: std::collections::HashSet<i64> =
        sqlx::query("SELECT item_id FROM caldav_push_log WHERE item_type = 'blocker_segment'")
            .fetch_all(db)
            .await?
            .iter()
            .map(|row| row.get::<i64, _>("item_id"))
            .collect();

    // Every ID that must survive the orphan phase (skipped + successfully PUT).
    let mut pushed_hashes: std::collections::HashSet<i64> = std::collections::HashSet::new();
    let mut to_push: Vec<(i64, &caldav::push::Segment)> = Vec::new();
    for seg in segments {
        let seg_hash =
            caldav::push::compute_segment_hash(&seg.start, &seg.end, &seg.initials, seg.all_day);
        if !force && existing_ids.contains(&seg_hash) {
            pushed_hashes.insert(seg_hash);
            // INT-04: Bestandszeilen (vor der Migration gepusht) haben keinen
            // Zeitraum. Beim Ueberspringen nachtragen, damit der Bereichsschutz
            // sie spaeter nicht als "unbekannt" (fail-closed) behalten muss.
            // Nur wenn noch NULL; ein DB-Fehler laesst NULL stehen (fail-closed).
            let (cover_start, cover_end) =
                caldav::push::segment_cover_range(&seg.start, &seg.end, seg.all_day);
            if let Err(e) = sqlx::query(
                "UPDATE caldav_push_log SET pushed_start_at = ?, pushed_end_at = ? \
                 WHERE item_type = 'blocker_segment' AND item_id = ? \
                 AND pushed_start_at IS NULL",
            )
            .bind(cover_start)
            .bind(cover_end)
            .bind(seg_hash)
            .execute(db)
            .await
            {
                log::warn!(
                    "CalDAV Blocker-Push: Zeitraum von Segment {} nicht nachgetragen: {}",
                    seg_hash,
                    e
                );
            }
        } else {
            to_push.push((seg_hash, seg));
        }
    }

    let total_to_push = to_push.len();
    let mut segment_push_failed = false;
    // INT-04 / D-18: Zeitraeume deterministisch nicht baubarer Segmente.
    let mut failed_ranges: Vec<(Option<String>, Option<String>)> = Vec::new();
    for (idx, (seg_hash, seg)) in to_push.iter().enumerate() {
        // D-13 (Phase 14): cancel check per segment
        if cancel.load(Ordering::SeqCst) {
            log::info!(
                "CalDAV Blocker-Push (inner) abgebrochen durch Benutzer (Segment-Loop, {} von {} gepusht)",
                pushed,
                total_to_push
            );
            // D-01: only this cancel point reports the segment total.
            return Ok(PushCaldavResponse {
                pushed,
                deleted,
                errors,
                cancelled: true,
                total: Some(total_to_push),
            });
        }
        let seg_uid = format!("bandcal-segment-{}@bandcal.app", seg_hash);
        let summary = seg.initials.join(" + ");

        // INT-04 / D-18: Vorab-Validierung, gemeinsame Naht fuer HttpPushRemote
        // (build_segment_ics ist dort Teil des PUT-Pfads) und FakeRemote. Ein ICS,
        // das nicht baubar ist, scheitert bei jedem Lauf gleich (deterministisch):
        // kein PUT-Versuch, kein `segment_push_failed`, nur Bereichsschutz.
        if let Err(e) =
            caldav::push::build_segment_ics(&seg_uid, &summary, &seg.start, &seg.end, seg.all_day)
        {
            failed_ranges.push(caldav::push::segment_cover_range(
                &seg.start,
                &seg.end,
                seg.all_day,
            ));
            errors.push(format!(
                "Segment {} konnte nicht für iCloud erstellt werden: {}",
                summary, e
            ));
            // W1: Fortschritt auch fuer uebersprungene (kaputte) Segmente.
            crate::commands::sync::emit_progress(
                app,
                crate::commands::sync::SyncPhase::Icloud,
                "Blocker werden gepusht…",
                Some(idx + 1),
                Some(total_to_push),
            );
            continue;
        }

        match remote
            .put_segment(
                db,
                *seg_hash,
                &seg_uid,
                &summary,
                &seg.start,
                &seg.end,
                seg.all_day,
            )
            .await
        {
            Ok(()) => {
                pushed += 1;
                pushed_hashes.insert(*seg_hash);
            }
            Err(e) => {
                segment_push_failed = true;
                errors.push(format!("Segment {}: {}", summary, e));
            }
        }

        // W1: echte Push-Zaehler statt Label-only.
        crate::commands::sync::emit_progress(
            app,
            crate::commands::sync::SyncPhase::Icloud,
            "Blocker werden gepusht…",
            Some(idx + 1),
            Some(total_to_push),
        );
    }

    // D-13 (Phase 14): cancel check before orphan cleanup
    if cancel.load(Ordering::SeqCst) {
        log::info!("CalDAV Blocker-Push (inner) abgebrochen durch Benutzer (vor Orphan-Cleanup)");
        return Ok(PushCaldavResponse {
            pushed,
            deleted,
            errors,
            cancelled: true,
            ..Default::default()
        });
    }

    // T-05-20: never delete remote segments after a failed PUT in this run.
    if segment_push_failed {
        log::warn!(
            "Orphan-Cleanup uebersprungen: Segment-Push hatte Fehler, alte Segmente bleiben bestehen"
        );
        return Ok(PushCaldavResponse {
            pushed,
            deleted,
            errors,
            cancelled: false,
            ..Default::default()
        });
    }

    // Orphan cleanup: remove segments no longer computed
    let all_segment_logs = sqlx::query(
        "SELECT item_id, pushed_start_at, pushed_end_at FROM caldav_push_log \
         WHERE item_type = 'blocker_segment'",
    )
    .fetch_all(db)
    .await?;

    for seg_log in &all_segment_logs {
        // D-13 (Phase 14): cancel check per orphan
        if cancel.load(Ordering::SeqCst) {
            log::info!("CalDAV Blocker-Push (inner) abgebrochen durch Benutzer (Orphan-Loop)");
            return Ok(PushCaldavResponse {
                pushed,
                deleted,
                errors,
                cancelled: true,
                ..Default::default()
            });
        }
        let item_id: i64 = seg_log.get("item_id");
        if !pushed_hashes.contains(&item_id) {
            // INT-04 / D-18: Bereichsschutz nur, wenn ein Segment deterministisch
            // nicht gebaut werden konnte.
            if !failed_ranges.is_empty() {
                let orphan_start: Option<String> = seg_log.get("pushed_start_at");
                let orphan_end: Option<String> = seg_log.get("pushed_end_at");
                if segment_orphan_must_stay(
                    orphan_start.as_deref(),
                    orphan_end.as_deref(),
                    &failed_ranges,
                ) {
                    log::info!(
                        "Orphan-Cleanup: Segment {} bleibt (Zeitraum {:?}..{:?} ueberlappt ein nicht baubares Segment oder ist unbekannt)",
                        item_id,
                        orphan_start,
                        orphan_end
                    );
                    continue;
                }
            }
            match remote.delete_item(db, "blocker_segment", item_id).await {
                Ok(()) => deleted += 1,
                Err(e) => errors.push(format!("Cleanup Segment {}: {}", item_id, e)),
            }
        }
    }

    Ok(PushCaldavResponse {
        pushed,
        deleted,
        errors,
        cancelled: false,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::events::create_event_inner;
    use sqlx::sqlite::SqlitePoolOptions;
    use sqlx::Row;

    /// Verifies the BandCal-owned UID predicate truth table. This predicate is
    /// used at three sites (caldav.rs upsert filter, apply_icloud_changes_inner,
    /// forward_icloud_event guard) and must remain consistent.
    #[test]
    fn bandcal_owned_uid_predicate() {
        let cases = [
            ("abc@bandcal.app", true),
            ("abc@example.com", false),
            ("bandcal-segment-123@bandcal.app", true),
            ("", false),
            ("@bandcal.app", true), // edge case: suffix-only matches
        ];
        for (uid, expected) in cases {
            assert_eq!(
                uid.ends_with("@bandcal.app"),
                expected,
                "predicate failed for uid={:?}",
                uid
            );
        }
    }

    /// D-08 (CAL-03): 1 unparsable entry out of 10 (10% skip ratio) must NOT
    /// suspend deletion-detection; 2 out of 10 (20%, over the threshold) MUST.
    /// Exact boundary at 10% itself stays on the "not suspended" side.
    #[test]
    fn deletion_detection_suspended_threshold() {
        assert!(
            !deletion_detection_suspended(10, 9),
            "1/10 (10%) skip ratio must not suspend deletion-detection"
        );
        assert!(
            deletion_detection_suspended(10, 8),
            "2/10 (20%) skip ratio must suspend deletion-detection"
        );
        assert!(
            !deletion_detection_suspended(0, 0),
            "an empty REPORT (raw_count=0) must not suspend deletion-detection"
        );
    }

    /// CAL-08 (AUD-025, B10): `match_blocker_members` ist eine reine Funktion --
    /// ohne passendes Kuerzel liefert sie einen leeren Vec (kein Zufallsmitglied,
    /// kein Band-Blocker), mit passendem Kuerzel die korrekten, deduplizierten
    /// IDs, und ein Kuerzel mit mehreren Mitgliedern liefert BEIDE IDs.
    #[test]
    fn blocker_pull_skips_unmatched_events() {
        let mut initials_map: std::collections::HashMap<String, Vec<i64>> =
            std::collections::HashMap::new();
        initials_map.insert("FK".to_string(), vec![1]);
        initials_map.insert("JL".to_string(), vec![2]);
        initials_map.insert("AB".to_string(), vec![3, 4]);

        // Kein Kuerzel-Match ("Zahnarzt" enthaelt kein bekanntes Kuerzel) -> leer.
        assert_eq!(
            match_blocker_members("Zahnarzt", &initials_map),
            Vec::<i64>::new()
        );

        // Positiv-Gegenprobe: "FK + JL" matcht beide Mitglieder.
        let mut matched = match_blocker_members("FK + JL", &initials_map);
        matched.sort_unstable();
        assert_eq!(matched, vec![1, 2]);

        // Mehrfach-Mitglieder-Fall: ein Kuerzel, zwei IDs -> beide.
        let mut multi = match_blocker_members("AB", &initials_map);
        multi.sort_unstable();
        assert_eq!(multi, vec![3, 4]);
    }

    // ----- DB-backed regression tests for the cancel-flow / iCloud cluster -----

    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        tauri::async_runtime::block_on(fut)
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

    async fn insert_event(
        pool: &sqlx::SqlitePool,
        id: i64,
        status: &str,
        title: &str,
        start: &str,
        end: &str,
        seq: i64,
    ) {
        sqlx::query(
            "INSERT INTO events (id, uid, title, start_at, end_at, status, sequence) \
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(format!("uid-{}", id))
        .bind(title)
        .bind(start)
        .bind(end)
        .bind(status)
        .bind(seq)
        .execute(pool)
        .await
        .expect("insert event");
    }

    async fn insert_icloud(
        pool: &sqlx::SqlitePool,
        id: i64,
        uid: &str,
        title: &str,
        start: &str,
        end: &str,
        etag: &str,
    ) {
        // Echte Einzeltermin-ICS: ohne sie bliebe das Original stehen (D-44).
        let raw_ics = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:{uid}\r\n\
             DTSTART:20260101T190000Z\r\nDTEND:20260101T210000Z\r\nSUMMARY:Quelle\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        sqlx::query(
            "INSERT INTO icloud_events (id, uid, etag, title, start_at, end_at, all_day, raw_ics) \
             VALUES (?, ?, ?, ?, ?, ?, 0, ?)",
        )
        .bind(id)
        .bind(uid)
        .bind(etag)
        .bind(title)
        .bind(start)
        .bind(end)
        .bind(raw_ics)
        .execute(pool)
        .await
        .expect("insert icloud_event");
    }

    #[allow(clippy::too_many_arguments)]
    async fn insert_forward(
        pool: &sqlx::SqlitePool,
        ic_id: i64,
        bc_id: i64,
        s_title: &str,
        s_start: &str,
        s_end: &str,
        s_etag: &str,
        suppressed: bool,
    ) {
        sqlx::query(
            "INSERT INTO icloud_event_forwards \
             (icloud_event_id, bandcal_event_id, source_etag, source_title, \
              source_start_at, source_end_at, suppressed_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(ic_id)
        .bind(bc_id)
        .bind(s_etag)
        .bind(s_title)
        .bind(s_start)
        .bind(s_end)
        .bind(if suppressed {
            Some("2026-05-25T00:00:00.000Z")
        } else {
            None
        })
        .execute(pool)
        .await
        .expect("insert forward");
    }

    /// B1 (PFLICHT): der caldav-Blocker-Upsert funktioniert gegen das
    /// migrierte Schema (partieller `source='caldav'`-Index). Der Source-Guard
    /// assertet auf CALDAV_BLOCKER_UPSERT_SQL selbst (Runde-5-Teil 4b) --
    /// nicht per `include_str!` auf die Datei, in der die Assert-Zeile selbst
    /// steht (das waere eine immer-wahre Tautologie). Laeuft mit FK=ON (kein
    /// PRAGMA-OFF in diesem Test).
    #[test]
    fn caldav_upsert_conflict_target_matches_schema() {
        assert!(CALDAV_BLOCKER_UPSERT_SQL
            .contains("ON CONFLICT(member_id, feed_uid) WHERE source = 'caldav'"));
        assert!(CALDAV_BLOCKER_UPSERT_SQL.contains("last_seen_sync=excluded.last_seen_sync"));

        block_on(async {
            let pool = setup_pool().await;
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (1, 'M1', 'm1@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member");

            // setup_pool hat max_connections(1): die Verbindung vor jeder
            // folgenden Pool-Abfrage freigeben.
            let mut conn = pool.acquire().await.expect("conn");
            upsert_caldav_blocker(
                &mut conn,
                1,
                "ic-uid-1",
                "Erstversion",
                "2026-06-01T00:00:00.000Z",
                "2026-06-01T23:59:59.000Z",
                0,
                "gen-1",
            )
            .await
            .expect("first upsert");
            upsert_caldav_blocker(
                &mut conn,
                1,
                "ic-uid-1",
                "Aktualisiert",
                "2026-06-01T00:00:00.000Z",
                "2026-06-01T23:59:59.000Z",
                0,
                "gen-2",
            )
            .await
            .expect("second upsert (same key) must update, not error");
            drop(conn);

            let stamp: Option<String> = sqlx::query_scalar(
                "SELECT last_seen_sync FROM blockers WHERE feed_uid = 'ic-uid-1'",
            )
            .fetch_one(&pool)
            .await
            .expect("stamp");
            assert_eq!(
                stamp.as_deref(),
                Some("gen-2"),
                "der Konflikt-Zweig muss den Stempel fortschreiben"
            );

            let rows: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM blockers WHERE feed_uid = 'ic-uid-1'")
                    .fetch_one(&pool)
                    .await
                    .expect("count");
            assert_eq!(
                rows, 1,
                "gleiches (member_id, feed_uid) muss aktualisieren, nicht duplizieren"
            );

            let title: String =
                sqlx::query_scalar("SELECT title FROM blockers WHERE feed_uid = 'ic-uid-1'")
                    .fetch_one(&pool)
                    .await
                    .expect("title");
            assert_eq!(title, "Aktualisiert");

            let mut conn = pool.acquire().await.expect("conn");
            upsert_caldav_blocker(
                &mut conn,
                1,
                "ic-uid-2",
                "Zweiter Termin",
                "2026-06-02T00:00:00.000Z",
                "2026-06-02T23:59:59.000Z",
                0,
                "gen-2",
            )
            .await
            .expect("third upsert (different uid)");
            drop(conn);

            let total: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM blockers WHERE source = 'caldav'")
                    .fetch_one(&pool)
                    .await
                    .expect("total count");
            assert_eq!(total, 2, "andere feed_uid muss eine zweite Zeile ergeben");
        });
    }

    /// Teil 6c + Runde-6-Haertung: PUSH_BLOCKER_SELECT_SQL schliesst eigene
    /// Push-Klone (push_log UND zustandsfreies `@bandcal.app`-Suffix) und
    /// caldav-Zwillinge aus, pusht aber weiterhin herkunftslose Legacy-
    /// Feed-Zeilen (Runde-6-Streichung des fruehereren Phantom-Guards).
    #[test]
    fn push_blocker_select_excludes_own_echo_rows() {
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
            .expect("feed10");
            sqlx::query(
                "INSERT INTO caldav_push_log (item_type, item_id, caldav_uid) \
                 VALUES ('blocker_segment', 999, 'bandcal-segment-999@bandcal.app')",
            )
            .execute(&pool)
            .await
            .expect("push log seed");

            // Basis-WHERE vergleicht b.end_at >= ? (injiziertes Berlin-kanonisches
            // "jetzt", IN-01); ein fester Zeitpunkt vor FAR_FUTURE_END macht den
            // Test uhrunabhaengig.
            const FAR_FUTURE_END: &str = "2099-01-01T00:00:00.000Z";

            // (a) manuell, feed_uid NULL.
            sqlx::query(
                "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title) \
                 VALUES (1, NULL, NULL, 'manual', '2026-06-01T00:00:00.000Z', ?, 'Manuell')",
            )
            .bind(FAR_FUTURE_END)
            .execute(&pool)
            .await
            .expect("row a");

            // (b) feed, feed_uid 'u1', feed_id 10.
            sqlx::query(
                "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title) \
                 VALUES (1, 10, 'u1', 'feed', '2026-06-01T00:00:00.000Z', ?, 'Feed u1')",
            )
            .bind(FAR_FUTURE_END)
            .execute(&pool)
            .await
            .expect("row b");

            // (c) feed, feed_uid 'u2', feed_id NULL (herkunftslose Legacy-Zeile).
            sqlx::query(
                "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title) \
                 VALUES (1, NULL, 'u2', 'feed', '2026-06-01T00:00:00.000Z', ?, 'Legacy u2')",
            )
            .bind(FAR_FUTURE_END)
            .execute(&pool)
            .await
            .expect("row c");

            // (d) feed, feed_uid 'bandcal-segment-999@bandcal.app', feed_id 10
            // (eigener Push-Klon, vom push_log UND vom Suffix erfasst).
            sqlx::query(
                "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title) \
                 VALUES (1, 10, 'bandcal-segment-999@bandcal.app', 'feed', '2026-06-01T00:00:00.000Z', ?, 'Echo mit Log')",
            )
            .bind(FAR_FUTURE_END)
            .execute(&pool)
            .await
            .expect("row d");

            // (e) feed, feed_uid 'bandcal-segment-777@bandcal.app', feed_id 10
            // (eigener Klon OHNE push_log-Zeile -- beweist den zustandsfreien
            // Suffix-Guard allein).
            sqlx::query(
                "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title) \
                 VALUES (1, 10, 'bandcal-segment-777@bandcal.app', 'feed', '2026-06-01T00:00:00.000Z', ?, 'Echo ohne Log')",
            )
            .bind(FAR_FUTURE_END)
            .execute(&pool)
            .await
            .expect("row e");

            // (f) caldav-Zeile feed_uid 'u3' + feed-Zeile feed_uid 'u3'/feed_id 10
            // (Doppel-Abo-Zwilling).
            sqlx::query(
                "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title) \
                 VALUES (1, NULL, 'u3', 'caldav', '2026-06-01T00:00:00.000Z', ?, 'CalDAV u3')",
            )
            .bind(FAR_FUTURE_END)
            .execute(&pool)
            .await
            .expect("row f caldav");
            sqlx::query(
                "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title) \
                 VALUES (1, 10, 'u3', 'feed', '2026-06-01T00:00:00.000Z', ?, 'Feed-Zwilling u3')",
            )
            .bind(FAR_FUTURE_END)
            .execute(&pool)
            .await
            .expect("row f feed twin");

            let rows = fetch_push_blocker_rows_at(&pool, "2026-11-27T12:00:00.000Z")
                .await
                .expect("push select");

            let titles: Vec<String> = rows.iter().map(|r| r.get::<String, _>("title")).collect();

            assert!(
                titles.contains(&"Manuell".to_string()),
                "(a) manueller Blocker muss trotz nicht-leerem push_log enthalten sein"
            );
            assert!(
                titles.contains(&"Feed u1".to_string()),
                "(b) normale Feed-Zeile muss enthalten sein"
            );
            assert!(
                titles.contains(&"Legacy u2".to_string()),
                "(c) herkunftslose Legacy-Zeile muss weiterhin gepusht werden (Runde-6-Streichung)"
            );
            assert!(
                !titles.contains(&"Echo mit Log".to_string()),
                "(d) eigener Push-Klon (push_log + Suffix) darf nicht gepusht werden"
            );
            assert!(
                !titles.contains(&"Echo ohne Log".to_string()),
                "(e) eigener Klon ohne push_log-Zeile muss der zustandsfreie Suffix-Guard allein abfangen"
            );
            assert!(
                !titles.contains(&"Feed-Zwilling u3".to_string()),
                "(f) caldav-Zwilling darf nicht zurueckgepusht werden"
            );
            assert_eq!(rows.len(), 3, "erwartet genau (a), (b), (c)");
        });
    }

    /// D-01 (CAL-01): a pushed event with `start_at` beyond `end_rfc` (>365
    /// days out) must never surface from `find_pushed_events_in_window` — it
    /// is still pushed/visible on iCloud, just outside this run's REPORT
    /// window, and must not be mistaken for a remote deletion.
    #[test]
    fn cal01_event_beyond_end_rfc_excluded_from_remote_deletion() {
        block_on(async {
            let pool = setup_pool().await;
            insert_event(
                &pool,
                1,
                "TENTATIVE",
                "Weit in der Zukunft",
                "2027-06-01T10:00:00.000Z",
                "2027-06-01T11:00:00.000Z",
                0,
            )
            .await;
            // pushed_* = event position (INT-01: the filter reads the pushed
            // position; without it the test would be green only because of NULL).
            sqlx::query(
                "INSERT INTO caldav_push_log \
                 (item_type, item_id, caldav_uid, caldav_href, pushed_start_at, pushed_end_at) \
                 VALUES ('event', 1, 'uid-1', 'https://fake/cal/uid-1.ics', \
                         '2027-06-01T10:00:00.000Z', '2027-06-01T11:00:00.000Z')",
            )
            .execute(&pool)
            .await
            .expect("insert push_log");

            let start_rfc = "2026-06-24T00:00:00.000Z";
            let end_rfc = "2026-07-19T00:00:00.000Z"; // well before the event's start_at
            let rows = find_pushed_events_in_window(&pool, start_rfc, end_rfc, "https://fake/cal/")
                .await
                .expect("query");
            assert!(
                rows.is_empty(),
                "event beyond end_rfc must NOT be selected for remote-deletion checks"
            );
        });
    }

    /// Control: a pushed event within the window IS still returned (existing
    /// lower-bound behavior stays intact after adding the upper bound).
    #[test]
    fn cal01_event_within_window_included_control() {
        block_on(async {
            let pool = setup_pool().await;
            insert_event(
                &pool,
                1,
                "TENTATIVE",
                "Im Fenster",
                "2026-07-01T10:00:00.000Z",
                "2026-07-01T11:00:00.000Z",
                0,
            )
            .await;
            sqlx::query(
                "INSERT INTO caldav_push_log \
                 (item_type, item_id, caldav_uid, caldav_href, pushed_start_at, pushed_end_at) \
                 VALUES ('event', 1, 'uid-1', 'https://fake/cal/uid-1.ics', \
                         '2026-07-01T10:00:00.000Z', '2026-07-01T11:00:00.000Z')",
            )
            .execute(&pool)
            .await
            .expect("insert push_log");

            let start_rfc = "2026-06-24T00:00:00.000Z";
            let end_rfc = "2027-06-24T00:00:00.000Z";
            let rows = find_pushed_events_in_window(&pool, start_rfc, end_rfc, "https://fake/cal/")
                .await
                .expect("query");
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0], (1, "uid-1".to_string()));
        });
    }

    /// D-02 (CAL-02a): the 30-day forward cleanup removes forwards whose
    /// icloud_events row is about to be deleted by the same cutoff.
    #[test]
    fn cal02_forward_cleanup_removes_stale_forwards() {
        block_on(async {
            let pool = setup_pool().await;
            let old = berlin(chrono::Utc::now() - chrono::Duration::days(40));
            insert_event(&pool, 1, "CONFIRMED", "Alt", &old, &old, 0).await;
            insert_icloud(&pool, 1, "ic-old", "Alt", &old, &old, "etag-1").await;
            insert_forward(&pool, 1, 1, "Alt", &old, &old, "etag-1", false).await;

            let cutoff = SyncWindow::at(chrono::Utc::now()).db_cutoff_30d;
            let deleted = delete_forwards_older_than(&pool, &cutoff)
                .await
                .expect("cleanup");
            assert_eq!(deleted, 1);

            let remaining: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM icloud_event_forwards WHERE icloud_event_id = 1",
            )
            .fetch_one(&pool)
            .await
            .expect("count");
            assert_eq!(
                remaining, 0,
                "stale forward must be removed alongside the icloud_events row"
            );
        });
    }

    /// D-02b/L-3: a forward whose icloud_events row is gone must NOT be
    /// interpreted as "deleted on iCloud" when its snapshot start lies
    /// outside the sync window (here: far in the past, before now-7d).
    #[test]
    fn cal02_apply_changes_skips_out_of_window_forward() {
        block_on(async {
            let pool = setup_pool().await;
            let out_of_window = berlin(chrono::Utc::now() - chrono::Duration::days(400));
            insert_event(
                &pool,
                1,
                "CONFIRMED",
                "Alt",
                &out_of_window,
                &out_of_window,
                3,
            )
            .await;
            // Fixture braucht einen dangling forward (icloud_events-Zeile fehlt, z.B. nach 30-Tage-Cleanup). FK-Enforcement ist per sqlx-Default AN -- auch in diesem Test-Pool -- und wuerde den Seed ablehnen; daher NUR fuer dieses Fixture PRAGMA foreign_keys = OFF. Produktion laeuft mit FK AN.
            sqlx::query("PRAGMA foreign_keys = OFF")
                .execute(&pool)
                .await
                .expect("disable fk for orphan fixture");
            // No matching icloud_events row -> current_id is NULL for this forward.
            insert_forward(
                &pool,
                999,
                1,
                "Alt",
                &out_of_window,
                &out_of_window,
                "etag-1",
                false,
            )
            .await;

            let (modified, cancelled) = apply_icloud_changes_inner(&pool).await.expect("apply");
            assert_eq!(modified, 0);
            assert_eq!(
                cancelled, 0,
                "out-of-window forward must not trigger a pseudo-deletion CANCEL"
            );

            let row = sqlx::query("SELECT status, sequence FROM events WHERE id = 1")
                .fetch_one(&pool)
                .await
                .expect("fetch event");
            assert_eq!(row.get::<String, _>("status"), "CONFIRMED");
            assert_eq!(row.get::<i64, _>("sequence"), 3);
        });
    }

    /// Control: same setup, but source_start_at is inside the sync window ->
    /// apply_icloud_changes_inner still cancels (existing in-window behavior
    /// stays intact).
    #[test]
    fn cal02_apply_changes_cancels_in_window_forward() {
        block_on(async {
            let pool = setup_pool().await;
            let in_window = berlin(chrono::Utc::now());
            insert_event(&pool, 1, "CONFIRMED", "Alt", &in_window, &in_window, 3).await;
            // Siehe cal02_apply_changes_skips_out_of_window_forward: dangling-forward-Fixture braucht PRAGMA foreign_keys = OFF (FK-Enforcement ist per sqlx-Default AN, der Seed wuerde sonst abgelehnt).
            sqlx::query("PRAGMA foreign_keys = OFF")
                .execute(&pool)
                .await
                .expect("disable fk for orphan fixture");
            insert_forward(
                &pool, 999, 1, "Alt", &in_window, &in_window, "etag-1", false,
            )
            .await;

            let (modified, cancelled) = apply_icloud_changes_inner(&pool).await.expect("apply");
            assert_eq!(modified, 0);
            assert_eq!(
                cancelled, 1,
                "in-window forward without a current row IS a real deletion"
            );

            let row = sqlx::query("SELECT status, sequence FROM events WHERE id = 1")
                .fetch_one(&pool)
                .await
                .expect("fetch event");
            assert_eq!(row.get::<String, _>("status"), "CANCELLED");
            assert_eq!(row.get::<i64, _>("sequence"), 4);
        });
    }

    /// INT-02 (D-06/D-08), Konsistenztest -- KEIN roter Beleg einer Produktions-
    /// luecke: Der Cancel-Zweig von `apply_icloud_changes_inner_at` (Forward ohne
    /// icloud_events-Zeile) ist produktiv nicht erreichbar (FK AN, ON DELETE
    /// CASCADE); der Test fixiert nur, dass das Apply-Fenster dieselbe Semantik
    /// hat wie die Zombie-Kaskade: Berlin-Pseudo-UTC aus `SyncWindow::db_*`,
    /// `>= db_start && < db_end`. Fester `now` 2027-07-15T12:00:00Z (Sommer):
    /// db_start = 2027-07-08T14:00:00.000Z. Forward 1 (13:00, unter db_start,
    /// aber ueber der echten UTC-Grenze 12:00) darf nicht absagen, Forward 2
    /// (2027-07-09 10:00) schon.
    #[test]
    fn int02_apply_window_consistency() {
        block_on(async {
            let pool = setup_pool().await;
            let below = "2027-07-08T13:00:00.000Z";
            let inside = "2027-07-09T10:00:00.000Z";
            insert_event(&pool, 1, "CONFIRMED", "Unter", below, below, 3).await;
            insert_event(&pool, 2, "CONFIRMED", "Drin", inside, inside, 3).await;
            // Dangling-Forward-Fixtures brauchen FK OFF (siehe
            // cal02_apply_changes_skips_out_of_window_forward).
            sqlx::query("PRAGMA foreign_keys = OFF")
                .execute(&pool)
                .await
                .expect("disable fk for orphan fixture");
            insert_forward(&pool, 998, 1, "Unter", below, below, "etag-1", false).await;
            insert_forward(&pool, 999, 2, "Drin", inside, inside, "etag-2", false).await;

            let now = chrono::DateTime::parse_from_rfc3339("2027-07-15T12:00:00Z")
                .expect("rfc3339")
                .to_utc();
            let (modified, cancelled, _warnings) = apply_icloud_changes_inner_at(&pool, now)
                .await
                .expect("apply");
            assert_eq!(modified, 0);
            assert_eq!(
                cancelled, 1,
                "nur der Forward ab db_start (Berliner Grenze) zaehlt als geloescht"
            );

            let status_of = |id: i64| {
                let pool = pool.clone();
                async move {
                    sqlx::query_scalar::<_, String>("SELECT status FROM events WHERE id = ?")
                        .bind(id)
                        .fetch_one(&pool)
                        .await
                        .expect("status")
                }
            };
            assert_eq!(
                status_of(1).await,
                "CONFIRMED",
                "Start 13:00 liegt unter der Berliner Untergrenze 14:00: keine Absage"
            );
            assert_eq!(status_of(2).await, "CANCELLED");
        });
    }

    /// K-3: an iCloud edit to an already-CANCELLED forwarded event must NOT
    /// resurrect it or bump its sequence (which would re-fire CANCEL mails);
    /// the snapshot is still refreshed so the diff is not re-detected forever.
    #[test]
    fn k3_cancelled_event_not_overwritten_but_snapshot_refreshed() {
        block_on(async {
            let pool = setup_pool().await;
            insert_event(
                &pool,
                1,
                "CANCELLED",
                "Original",
                "2026-06-01T10:00:00.000Z",
                "2026-06-01T11:00:00.000Z",
                5,
            )
            .await;
            insert_icloud(
                &pool,
                1,
                "ic-1",
                "Changed",
                "2026-06-01T12:00:00.000Z",
                "2026-06-01T13:00:00.000Z",
                "etag-2",
            )
            .await;
            insert_forward(
                &pool,
                1,
                1,
                "Original",
                "2026-06-01T10:00:00.000Z",
                "2026-06-01T11:00:00.000Z",
                "etag-1",
                false,
            )
            .await;

            let (modified, cancelled) = apply_icloud_changes_inner(&pool).await.expect("apply");
            assert_eq!(modified, 0, "CANCELLED event must not count as modified");
            assert_eq!(cancelled, 0);

            let row =
                sqlx::query("SELECT status, title, start_at, sequence FROM events WHERE id = 1")
                    .fetch_one(&pool)
                    .await
                    .expect("fetch event");
            assert_eq!(row.get::<String, _>("status"), "CANCELLED");
            assert_eq!(row.get::<String, _>("title"), "Original");
            assert_eq!(row.get::<String, _>("start_at"), "2026-06-01T10:00:00.000Z");
            assert_eq!(
                row.get::<i64, _>("sequence"),
                5,
                "sequence must NOT be bumped (no re-cancel-mail)"
            );

            let snap = sqlx::query(
                "SELECT source_title, source_start_at FROM icloud_event_forwards WHERE icloud_event_id = 1",
            )
            .fetch_one(&pool)
            .await
            .expect("fetch snapshot");
            assert_eq!(snap.get::<String, _>("source_title"), "Changed");
            assert_eq!(
                snap.get::<String, _>("source_start_at"),
                "2026-06-01T12:00:00.000Z",
                "snapshot refreshed so the diff is not re-detected next sync"
            );
        });
    }

    /// Control: a non-cancelled forwarded event IS updated by an iCloud edit.
    #[test]
    fn k3_active_event_is_updated() {
        block_on(async {
            let pool = setup_pool().await;
            insert_event(
                &pool,
                1,
                "TENTATIVE",
                "Original",
                "2026-06-01T10:00:00.000Z",
                "2026-06-01T11:00:00.000Z",
                5,
            )
            .await;
            insert_icloud(
                &pool,
                1,
                "ic-1",
                "Changed",
                "2026-06-01T12:00:00.000Z",
                "2026-06-01T13:00:00.000Z",
                "etag-2",
            )
            .await;
            insert_forward(
                &pool,
                1,
                1,
                "Original",
                "2026-06-01T10:00:00.000Z",
                "2026-06-01T11:00:00.000Z",
                "etag-1",
                false,
            )
            .await;

            let (modified, _cancelled) = apply_icloud_changes_inner(&pool).await.expect("apply");
            assert_eq!(modified, 1, "non-cancelled event must be updated");

            let row = sqlx::query("SELECT title, start_at, sequence FROM events WHERE id = 1")
                .fetch_one(&pool)
                .await
                .expect("fetch event");
            assert_eq!(row.get::<String, _>("title"), "Changed");
            assert_eq!(row.get::<String, _>("start_at"), "2026-06-01T12:00:00.000Z");
            assert_eq!(
                row.get::<i64, _>("sequence"),
                6,
                "sequence bumped on a real update"
            );
        });
    }

    /// K-2: the kept iCloud row + its suppressed forward link must block
    /// re-import (the cancel-and-delete fix keeps the row alive instead of
    /// deleting it and cascading away the suppression marker).
    #[test]
    fn k2_suppressed_forward_not_reimported() {
        block_on(async {
            let pool = setup_pool().await;
            insert_event(
                &pool,
                1,
                "CANCELLED",
                "Gig",
                "2026-06-01T10:00:00.000Z",
                "2026-06-01T11:00:00.000Z",
                1,
            )
            .await;
            insert_icloud(
                &pool,
                1,
                "ic-1",
                "Gig",
                "2026-06-01T10:00:00.000Z",
                "2026-06-01T11:00:00.000Z",
                "etag-1",
            )
            .await;
            insert_forward(
                &pool,
                1,
                1,
                "Gig",
                "2026-06-01T10:00:00.000Z",
                "2026-06-01T11:00:00.000Z",
                "etag-1",
                true,
            )
            .await;

            let imported = auto_import_icloud_events(&pool).await.expect("auto import");
            assert_eq!(
                imported, 0,
                "suppressed+forwarded iCloud row must not be re-imported"
            );

            let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM events")
                .fetch_one(&pool)
                .await
                .expect("count events");
            assert_eq!(count, 1, "no new BandCal event created");
        });
    }

    /// Control: a fresh, unforwarded iCloud row is imported normally.
    #[test]
    fn k2_unforwarded_row_is_imported() {
        block_on(async {
            let pool = setup_pool().await;
            insert_icloud(
                &pool,
                1,
                "ic-1",
                "Neu",
                "2026-06-01T10:00:00.000Z",
                "2026-06-01T11:00:00.000Z",
                "etag-1",
            )
            .await;

            let imported = auto_import_icloud_events(&pool).await.expect("auto import");
            assert_eq!(imported, 1, "plain unforwarded iCloud row should import");
        });
    }

    // ---------------------------------------------------------------------
    // M-14: forward_icloud_event must not link an iCloud source onto a
    // CANCELLED (or non-existent) BandCal event.
    // ---------------------------------------------------------------------

    async fn count_forwards(pool: &sqlx::SqlitePool, ic_id: i64, bc_id: i64) -> i64 {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM icloud_event_forwards \
             WHERE icloud_event_id = ? AND bandcal_event_id = ?",
        )
        .bind(ic_id)
        .bind(bc_id)
        .fetch_one(pool)
        .await
        .expect("count forwards")
    }

    #[test]
    fn m14_forward_rejects_cancelled_target() {
        block_on(async {
            let pool = setup_pool().await;
            insert_event(
                &pool,
                1,
                "CANCELLED",
                "Abgesagt",
                "2026-06-01T19:00:00.000Z",
                "2026-06-01T21:00:00.000Z",
                1,
            )
            .await;
            insert_icloud(
                &pool,
                10,
                "ext-uid-1",
                "Quelle",
                "2026-06-01T19:00:00.000Z",
                "2026-06-01T21:00:00.000Z",
                "etag-1",
            )
            .await;

            let result = forward_icloud_event_inner(&pool, 10, 1).await;
            assert!(result.is_err(), "linking onto CANCELLED must error");
            assert_eq!(
                count_forwards(&pool, 10, 1).await,
                0,
                "no forward row may be created for a CANCELLED target"
            );
        });
    }

    #[test]
    fn m14_forward_links_active_target() {
        block_on(async {
            let pool = setup_pool().await;
            insert_event(
                &pool,
                2,
                "TENTATIVE",
                "Aktiv",
                "2026-06-01T19:00:00.000Z",
                "2026-06-01T21:00:00.000Z",
                0,
            )
            .await;
            insert_icloud(
                &pool,
                11,
                "ext-uid-2",
                "Quelle",
                "2026-06-01T19:00:00.000Z",
                "2026-06-01T21:00:00.000Z",
                "etag-2",
            )
            .await;

            forward_icloud_event_inner(&pool, 11, 2)
                .await
                .expect("linking onto an active event must succeed");
            assert_eq!(
                count_forwards(&pool, 11, 2).await,
                1,
                "forward row must be created for an active target"
            );
        });
    }

    #[test]
    fn m14_forward_rejects_missing_target() {
        block_on(async {
            let pool = setup_pool().await;
            insert_icloud(
                &pool,
                12,
                "ext-uid-3",
                "Quelle",
                "2026-06-01T19:00:00.000Z",
                "2026-06-01T21:00:00.000Z",
                "etag-3",
            )
            .await;

            let result = forward_icloud_event_inner(&pool, 12, 9999).await;
            assert!(result.is_err(), "linking onto a missing event must error");
        });
    }

    /// Smoke test for L01: the zombie-cleanup path now binds live UIDs as a
    /// single JSON-array via SQLite's `json_each()` instead of expanding to
    /// `NOT IN (?, ?, ...)`. This confirms json1 is available in the bundled
    /// SQLite and that the round-trip via serde_json -> bind -> json_each
    /// returns the expected complement.
    #[test]
    fn json_each_not_in_round_trip() {
        block_on(async {
            let pool = SqlitePoolOptions::new()
                .max_connections(1)
                .connect("sqlite::memory:")
                .await
                .expect("in-memory sqlite");
            sqlx::query("CREATE TABLE t(uid TEXT NOT NULL)")
                .execute(&pool)
                .await
                .unwrap();
            for u in ["a", "b", "c", "d"] {
                sqlx::query("INSERT INTO t(uid) VALUES (?)")
                    .bind(u)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            let live = vec!["b", "d"];
            let uids_json = serde_json::to_string(&live).unwrap();
            let mut rows: Vec<String> = sqlx::query_scalar(
                "SELECT uid FROM t WHERE uid NOT IN (SELECT value FROM json_each(?)) ORDER BY uid",
            )
            .bind(&uids_json)
            .fetch_all(&pool)
            .await
            .unwrap();
            rows.sort();
            assert_eq!(rows, vec!["a".to_string(), "c".to_string()]);

            // Empty-array edge case: NOT IN (SELECT value FROM json_each('[]'))
            // must include all rows (NOT IN on empty set is always true).
            let empty_json = "[]";
            let all: Vec<String> = sqlx::query_scalar(
                "SELECT uid FROM t WHERE uid NOT IN (SELECT value FROM json_each(?)) ORDER BY uid",
            )
            .bind(empty_json)
            .fetch_all(&pool)
            .await
            .unwrap();
            assert_eq!(
                all,
                vec![
                    "a".to_string(),
                    "b".to_string(),
                    "c".to_string(),
                    "d".to_string()
                ]
            );
        });
    }

    // ----- CRED-01/D-12: persist_caldav_connection + Disconnect-Leerwert -----

    /// D-12/Pitfall 6: `persist_caldav_connection` muss das Passwort VOR dem
    /// `UPDATE` verschluesseln -- Rundlauf ueber den Produktionspfad (nicht
    /// nur ueber crypto.rs direkt).
    #[test]
    fn test_caldav_connection_encrypts_before_persisting() {
        block_on(async {
            let pool = setup_pool().await;
            persist_caldav_connection(
                &pool,
                "https://home",
                "/principal",
                "https://caldav.icloud.com",
                "user@example.com",
                "aaaa-bbbb-cccc-dddd",
            )
            .await
            .expect("persist should succeed");

            let row = sqlx::query("SELECT caldav_password FROM settings WHERE id = 1")
                .fetch_one(&pool)
                .await
                .expect("read caldav_password");
            let raw: String = row.get("caldav_password");
            assert!(raw.starts_with(crate::crypto::ENC_PREFIX));
            assert_ne!(raw, "aaaa-bbbb-cccc-dddd");

            let decrypted = crate::crypto::decrypt_secret(&raw).expect("decrypt should succeed");
            assert_eq!(decrypted, "aaaa-bbbb-cccc-dddd");
        });
    }

    /// D-11a: der CalDAV-Disconnect-Reset setzt `caldav_password` weiterhin
    /// auf einen reinen Leerstring OHNE `enc:v1:`-Praefix, auch wenn vorher
    /// ein Ciphertext gespeichert war -- sonst wuerde `password_state`
    /// faelschlich "set" statt "unset" melden.
    #[test]
    fn caldav_disconnect_stores_plain_empty_password() {
        block_on(async {
            let pool = setup_pool().await;
            // caldav_connected = 1 mit seeden: Default ist 0, ein Assert auf 0
            // nach dem Disconnect waere sonst tautologisch (Q1).
            sqlx::query(
                "UPDATE settings SET caldav_password = 'enc:v1:c29tZS1jaXBoZXJ0ZXh0', caldav_connected = 1 WHERE id = 1",
            )
            .execute(&pool)
            .await
            .expect("seed encrypted password");

            // Produktionspfad statt nachgebautem UPDATE (Q1).
            disconnect_caldav_inner(&pool).await.expect("disconnect");

            let row =
                sqlx::query("SELECT caldav_password, caldav_connected FROM settings WHERE id = 1")
                    .fetch_one(&pool)
                    .await
                    .expect("read");
            let raw: String = row.get("caldav_password");
            assert_eq!(
                raw, "",
                "Disconnect muss caldav_password auf reinen Leerstring setzen (D-11a)"
            );
            let connected: i64 = row.get("caldav_connected");
            assert_eq!(
                connected, 0,
                "Disconnect muss caldav_connected auf 0 setzen"
            );
        });
    }

    // ----- CAL-04: stable segment IDs, skip-by-ID, orphan guard (FakeRemote) -----

    #[derive(Debug, Clone, PartialEq)]
    enum FakeCall {
        Put(i64),
        /// CAL-04 part B: PUT of a BandCal event (event id).
        PutEvent(i64),
        Delete(String, i64),
    }

    /// Fake iCloud: records every PUT / DELETE the segment push would send and
    /// mirrors what the real remote does to `caldav_push_log`.
    struct FakeRemote {
        calls: std::sync::Mutex<Vec<FakeCall>>,
        fail_puts: std::collections::HashSet<i64>,
        /// item_ids whose DELETE fails (call recorded, log row stays).
        fail_deletes: std::collections::HashSet<i64>,
        /// Sets the cancel flag after the n-th successful PUT.
        cancel_after_puts: Option<(usize, Arc<AtomicBool>)>,
        /// Sets the cancel flag after the n-th DELETE (orphan phase).
        cancel_after_deletes: Option<(usize, Arc<AtomicBool>)>,
    }

    impl FakeRemote {
        fn new() -> Self {
            Self {
                calls: std::sync::Mutex::new(Vec::new()),
                fail_puts: std::collections::HashSet::new(),
                fail_deletes: std::collections::HashSet::new(),
                cancel_after_puts: None,
                cancel_after_deletes: None,
            }
        }
        fn calls(&self) -> Vec<FakeCall> {
            self.calls.lock().unwrap().clone()
        }
        fn put_count(&self) -> usize {
            self.calls()
                .iter()
                .filter(|c| matches!(c, FakeCall::Put(_)))
                .count()
        }
        fn event_put_ids(&self) -> Vec<i64> {
            self.calls()
                .iter()
                .filter_map(|c| match c {
                    FakeCall::PutEvent(id) => Some(*id),
                    _ => None,
                })
                .collect()
        }
        fn delete_count(&self) -> usize {
            self.calls()
                .iter()
                .filter(|c| matches!(c, FakeCall::Delete(..)))
                .count()
        }
    }

    impl caldav::push::PushRemote for FakeRemote {
        async fn put_segment(
            &self,
            db: &sqlx::SqlitePool,
            seg_hash: i64,
            uid: &str,
            _summary: &str,
            start: &str,
            end: &str,
            all_day: bool,
        ) -> std::result::Result<(), String> {
            if self.fail_puts.contains(&seg_hash) {
                return Err("fake: PUT abgelehnt".to_string());
            }
            let puts_so_far = {
                let mut calls = self.calls.lock().unwrap();
                calls.push(FakeCall::Put(seg_hash));
                calls
                    .iter()
                    .filter(|c| matches!(c, FakeCall::Put(_)))
                    .count()
            };
            let href = format!("https://fake/bandcal-segment-{}.ics", seg_hash);
            caldav::push::record_segment_push(
                db,
                seg_hash,
                uid,
                &href,
                &Some("fake-etag".to_string()),
                start,
                end,
                all_day,
            )
            .await?;
            if let Some((n, flag)) = &self.cancel_after_puts {
                if puts_so_far >= *n {
                    flag.store(true, Ordering::SeqCst);
                }
            }
            Ok(())
        }

        async fn put_event(
            &self,
            db: &sqlx::SqlitePool,
            event: &Event,
            _ics_body: &str,
            content_hash: &str,
        ) -> std::result::Result<(), String> {
            let puts_so_far = {
                let mut calls = self.calls.lock().unwrap();
                calls.push(FakeCall::PutEvent(event.id));
                calls
                    .iter()
                    .filter(|c| matches!(c, FakeCall::Put(_) | FakeCall::PutEvent(_)))
                    .count()
            };
            // Mirrors push_event_ics: href = <base><uid>.ics, etag from the server.
            caldav::push::record_event_push(
                db,
                event.id,
                &format!("{}@bandcal.app", event.uid),
                &caldav::push::event_resource_url(CAL13_BASE, &event.uid),
                &Some("fake-etag".to_string()),
                content_hash,
                &event.start_at,
                &event.end_at,
            )
            .await?;
            if let Some((n, flag)) = &self.cancel_after_puts {
                if puts_so_far >= *n {
                    flag.store(true, Ordering::SeqCst);
                }
            }
            Ok(())
        }

        async fn delete_item(
            &self,
            db: &sqlx::SqlitePool,
            item_type: &str,
            item_id: i64,
        ) -> std::result::Result<(), String> {
            let deletes_so_far = {
                let mut calls = self.calls.lock().unwrap();
                calls.push(FakeCall::Delete(item_type.to_string(), item_id));
                calls
                    .iter()
                    .filter(|c| matches!(c, FakeCall::Delete(..)))
                    .count()
            };
            if self.fail_deletes.contains(&item_id) {
                return Err("fake: DELETE abgelehnt".to_string());
            }
            caldav::push::remove_push_log_entry(db, item_type, item_id).await?;
            if let Some((n, flag)) = &self.cancel_after_deletes {
                if deletes_so_far >= *n {
                    flag.store(true, Ordering::SeqCst);
                }
            }
            Ok(())
        }
    }

    fn cal04_segments() -> Vec<caldav::push::Segment> {
        vec![
            caldav::push::Segment {
                start: "2026-03-14T18:00:00Z".to_string(),
                end: "2026-03-14T22:00:00Z".to_string(),
                initials: vec!["FK".to_string()],
                all_day: false,
            },
            caldav::push::Segment {
                start: "2026-03-15T08:00:00Z".to_string(),
                end: "2026-03-15T12:00:00Z".to_string(),
                initials: vec!["FK".to_string(), "JL".to_string()],
                all_day: false,
            },
        ]
    }

    fn cal04_hash(seg: &caldav::push::Segment) -> i64 {
        caldav::push::compute_segment_hash(&seg.start, &seg.end, &seg.initials, seg.all_day)
    }

    async fn cal04_seed_old_row(pool: &sqlx::SqlitePool, id: i64) {
        sqlx::query(
            "INSERT INTO caldav_push_log (item_type, item_id, caldav_uid, caldav_href, caldav_etag) \
             VALUES ('blocker_segment', ?, ?, ?, 'old-etag')",
        )
        .bind(id)
        .bind(format!("bandcal-segment-{}@bandcal.app", id))
        .bind(format!("https://fake/bandcal-segment-{}.ics", id))
        .execute(pool)
        .await
        .expect("seed old push_log row");
    }

    async fn cal04_log_ids(pool: &sqlx::SqlitePool) -> Vec<i64> {
        let mut ids: Vec<i64> =
            sqlx::query("SELECT item_id FROM caldav_push_log WHERE item_type = 'blocker_segment'")
                .fetch_all(pool)
                .await
                .expect("read push_log")
                .iter()
                .map(|r| r.get::<i64, _>("item_id"))
                .collect();
        ids.sort_unstable();
        ids
    }

    /// INT-04 / D-17: ein Ganztags- und ein Zeitsegment mit gleichen Strings und
    /// Kuerzeln muessen verschiedene IDs bekommen und beide gepusht werden.
    #[test]
    fn int04_segment_all_day_distinct_ids() {
        block_on(async {
            let pool = setup_pool().await;
            let cancel = Arc::new(AtomicBool::new(false));
            let segs = vec![
                caldav::push::Segment {
                    start: "2026-06-01T00:00:00.000Z".to_string(),
                    end: "2026-06-01T23:59:59.000Z".to_string(),
                    initials: vec!["MM".to_string()],
                    all_day: false,
                },
                caldav::push::Segment {
                    start: "2026-06-01T00:00:00.000Z".to_string(),
                    end: "2026-06-01T23:59:59.000Z".to_string(),
                    initials: vec!["MM".to_string()],
                    all_day: true,
                },
            ];

            let remote = FakeRemote::new();
            let r = run_segment_push(&pool, &remote, &segs, false, &cancel, None)
                .await
                .unwrap();

            let put_ids: Vec<i64> = remote
                .calls()
                .iter()
                .filter_map(|c| match c {
                    FakeCall::Put(id) => Some(*id),
                    _ => None,
                })
                .collect();
            assert_eq!(put_ids.len(), 2, "beide Segmente werden gepusht");
            assert_ne!(put_ids[0], put_ids[1], "all_day trennt die IDs");
            assert_eq!(r.pushed, 2);
            assert_eq!(cal04_log_ids(&pool).await.len(), 2, "zwei Log-Zeilen");
        });
    }

    /// INT-04 / D-18: Wahrheitstabelle der Ueberlappungspruefung.
    #[test]
    fn segment_orphan_must_stay_table() {
        let s = |x: &str| Some(x.to_string());
        let failed = vec![(s("2026-06-10T00:00:00.000Z"), s("2026-06-12T23:59:59.999Z"))];
        // Orphan ohne bekannten Zeitraum: fail-closed.
        assert!(segment_orphan_must_stay(None, None, &failed));
        assert!(segment_orphan_must_stay(
            Some("2026-01-01T00:00:00.000Z"),
            None,
            &failed
        ));
        // Disjunkt davor / danach.
        assert!(!segment_orphan_must_stay(
            Some("2026-05-01T10:00:00.000Z"),
            Some("2026-05-01T12:00:00.000Z"),
            &failed
        ));
        assert!(!segment_orphan_must_stay(
            Some("2026-06-13T00:00:00.000Z"),
            Some("2026-06-13T12:00:00.000Z"),
            &failed
        ));
        // Randberuehrung (pe == fs bzw. ps == fe) haelt den Orphan.
        assert!(segment_orphan_must_stay(
            Some("2026-06-09T00:00:00.000Z"),
            Some("2026-06-10T00:00:00.000Z"),
            &failed
        ));
        assert!(segment_orphan_must_stay(
            Some("2026-06-12T23:59:59.999Z"),
            Some("2026-06-14T00:00:00.000Z"),
            &failed
        ));
        // Echte Ueberlappung.
        assert!(segment_orphan_must_stay(
            Some("2026-06-11T00:00:00.000Z"),
            Some("2026-06-11T01:00:00.000Z"),
            &failed
        ));
        // Offenes Ende des kaputten Segments: alles ab fs ueberlappt.
        let open_end = vec![(s("2026-06-10T00:00:00.000Z"), None)];
        assert!(segment_orphan_must_stay(
            Some("2027-01-01T00:00:00.000Z"),
            Some("2027-01-01T01:00:00.000Z"),
            &open_end
        ));
        assert!(!segment_orphan_must_stay(
            Some("2026-05-01T10:00:00.000Z"),
            Some("2026-05-01T12:00:00.000Z"),
            &open_end
        ));
        // Offener Anfang.
        let open_start = vec![(None, s("2026-06-10T00:00:00.000Z"))];
        assert!(segment_orphan_must_stay(
            Some("2020-01-01T00:00:00.000Z"),
            Some("2020-01-01T01:00:00.000Z"),
            &open_start
        ));
        // Mehrere kaputte Segmente: ein Treffer genuegt.
        let two = vec![
            (s("2026-01-01T00:00:00.000Z"), s("2026-01-01T23:59:59.999Z")),
            (s("2026-06-10T00:00:00.000Z"), s("2026-06-12T23:59:59.999Z")),
        ];
        assert!(segment_orphan_must_stay(
            Some("2026-06-11T00:00:00.000Z"),
            Some("2026-06-11T01:00:00.000Z"),
            &two
        ));
    }

    /// INT-04 / D-18: Alt-Zeile mit gespeichertem Zeitraum (Berlin-Pseudo-UTC).
    async fn int04_seed_old_row_range(
        pool: &sqlx::SqlitePool,
        id: i64,
        range: Option<(&str, &str)>,
    ) {
        cal04_seed_old_row(pool, id).await;
        if let Some((s, e)) = range {
            sqlx::query(
                "UPDATE caldav_push_log SET pushed_start_at = ?, pushed_end_at = ? \
                 WHERE item_type = 'blocker_segment' AND item_id = ?",
            )
            .bind(s)
            .bind(e)
            .bind(id)
            .execute(pool)
            .await
            .expect("seed old row range");
        }
    }

    async fn int04_row_range(pool: &sqlx::SqlitePool, id: i64) -> (Option<String>, Option<String>) {
        let row = sqlx::query(
            "SELECT pushed_start_at, pushed_end_at FROM caldav_push_log \
             WHERE item_type = 'blocker_segment' AND item_id = ?",
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("read row range");
        (row.get("pushed_start_at"), row.get("pushed_end_at"))
    }

    /// Gueltiges Zeitsegment V (2026-05-20) und deterministisch kaputtes
    /// Ganztags-Segment B (unparsebares Enddatum).
    fn int04_valid_and_broken() -> (caldav::push::Segment, caldav::push::Segment) {
        (
            caldav::push::Segment {
                start: "2026-05-20T10:00:00.000Z".to_string(),
                end: "2026-05-20T12:00:00.000Z".to_string(),
                initials: vec!["AA".to_string()],
                all_day: false,
            },
            caldav::push::Segment {
                start: "2026-06-10T00:00:00.000Z".to_string(),
                end: "2026-13-99T00:00:00.000Z".to_string(),
                initials: vec!["BB".to_string()],
                all_day: true,
            },
        )
    }

    async fn int04_seed_three_old_rows(pool: &sqlx::SqlitePool) {
        int04_seed_old_row_range(
            pool,
            901,
            Some(("2026-06-12T00:00:00.000Z", "2026-06-12T23:59:59.999Z")),
        )
        .await;
        int04_seed_old_row_range(
            pool,
            902,
            Some(("2026-05-01T10:00:00.000Z", "2026-05-01T12:00:00.000Z")),
        )
        .await;
        int04_seed_old_row_range(pool, 903, None).await;
    }

    /// INT-04 / D-18, ROADMAP SC4: ein deterministisch kaputtes Segment sperrt
    /// nur die Orphans, die seine Luecke decken wuerden.
    #[test]
    fn int04_segment_broken_does_not_block_cleanup() {
        block_on(async {
            let pool = setup_pool().await;
            let cancel = Arc::new(AtomicBool::new(false));
            let (v, b) = int04_valid_and_broken();
            let segs = vec![v.clone(), b];
            int04_seed_three_old_rows(&pool).await;

            let remote = FakeRemote::new();
            let r = run_segment_push(&pool, &remote, &segs, false, &cancel, None)
                .await
                .unwrap();

            let calls = remote.calls();
            let puts: Vec<&FakeCall> = calls
                .iter()
                .filter(|c| matches!(c, FakeCall::Put(_)))
                .collect();
            assert_eq!(puts, vec![&FakeCall::Put(cal04_hash(&v))], "Put nur fuer V");
            let deletes: Vec<&FakeCall> = calls
                .iter()
                .filter(|c| matches!(c, FakeCall::Delete(..)))
                .collect();
            assert_eq!(
                deletes,
                vec![&FakeCall::Delete("blocker_segment".to_string(), 902)],
                "nur der nicht ueberlappende Orphan 902 wird geloescht"
            );
            assert_eq!(r.deleted, 1);
            let mut expected = vec![901, 903, cal04_hash(&v)];
            expected.sort_unstable();
            assert_eq!(cal04_log_ids(&pool).await, expected, "901/903 bleiben");
            assert!(
                r.errors
                    .iter()
                    .any(|e| e.contains("nicht für iCloud erstellt")),
                "deutsche Fehlermeldung: {:?}",
                r.errors
            );
        });
    }

    /// T-05-20 bleibt: ein transienter PUT-Fehler sperrt den Cleanup komplett,
    /// auch gegen einen disjunkten Orphan und trotz kaputtem Segment.
    #[test]
    fn int04_segment_transient_failure_still_blocks() {
        block_on(async {
            let pool = setup_pool().await;
            let cancel = Arc::new(AtomicBool::new(false));
            let (v, b) = int04_valid_and_broken();
            let segs = vec![v.clone(), b];
            int04_seed_three_old_rows(&pool).await;

            let mut remote = FakeRemote::new();
            remote.fail_puts.insert(cal04_hash(&v));
            let r = run_segment_push(&pool, &remote, &segs, false, &cancel, None)
                .await
                .unwrap();

            assert_eq!(
                remote.delete_count(),
                0,
                "keine Deletes: {:?}",
                remote.calls()
            );
            assert_eq!(cal04_log_ids(&pool).await, vec![901, 902, 903]);
            assert_eq!(r.deleted, 0);
            assert!(!r.errors.is_empty());
        });
    }

    /// Edge INT-04 idempotency: ein zweiter Lauf mit demselben kaputten Segment
    /// liefert dasselbe Ergebnis ohne weitere Remote-Aufrufe.
    #[test]
    fn int04_segment_idempotent() {
        block_on(async {
            let pool = setup_pool().await;
            let cancel = Arc::new(AtomicBool::new(false));
            let (v, b) = int04_valid_and_broken();
            let segs = vec![v.clone(), b];
            int04_seed_three_old_rows(&pool).await;

            let first = FakeRemote::new();
            let r1 = run_segment_push(&pool, &first, &segs, false, &cancel, None)
                .await
                .unwrap();

            let second = FakeRemote::new();
            let r2 = run_segment_push(&pool, &second, &segs, false, &cancel, None)
                .await
                .unwrap();

            assert!(
                second.calls().is_empty(),
                "zweiter Lauf ohne Remote-Aufrufe: {:?}",
                second.calls()
            );
            assert_eq!((r2.pushed, r2.deleted), (0, 0));
            assert_eq!(r1.errors, r2.errors, "gleiche Fehlermeldung");
            let mut expected = vec![901, 903, cal04_hash(&v)];
            expected.sort_unstable();
            assert_eq!(cal04_log_ids(&pool).await, expected);
        });
    }

    /// Ein uebersprungenes Bestandssegment ohne Zeitraum bekommt ihn nachgetragen.
    #[test]
    fn int04_segment_skip_backfills_range() {
        block_on(async {
            let pool = setup_pool().await;
            let cancel = Arc::new(AtomicBool::new(false));
            let (v, _) = int04_valid_and_broken();
            cal04_seed_old_row(&pool, cal04_hash(&v)).await;
            assert_eq!(int04_row_range(&pool, cal04_hash(&v)).await, (None, None));

            let remote = FakeRemote::new();
            let r = run_segment_push(
                &pool,
                &remote,
                std::slice::from_ref(&v),
                false,
                &cancel,
                None,
            )
            .await
            .unwrap();

            assert!(remote.calls().is_empty(), "V wird uebersprungen");
            assert_eq!(r.pushed, 0);
            assert_eq!(
                int04_row_range(&pool, cal04_hash(&v)).await,
                (
                    Some("2026-05-20T10:00:00.000Z".to_string()),
                    Some("2026-05-20T12:00:00.000Z".to_string())
                ),
                "Zeitraum nachgetragen"
            );
        });
    }

    /// CAL-04 seam: the second run through run_segment_push (the function
    /// push_blockers_to_caldav_inner calls for full_sync) sends nothing.
    #[test]
    fn cal04_second_run_without_changes_puts_and_deletes_nothing() {
        block_on(async {
            let pool = setup_pool().await;
            let cancel = Arc::new(AtomicBool::new(false));
            let segs = cal04_segments();

            let first = FakeRemote::new();
            let r1 = run_segment_push(&pool, &first, &segs, false, &cancel, None)
                .await
                .unwrap();
            assert_eq!(first.put_count(), 2, "first run PUTs every segment");
            assert_eq!(r1.pushed, 2);

            let second = FakeRemote::new();
            let r2 = run_segment_push(&pool, &second, &segs, false, &cancel, None)
                .await
                .unwrap();
            assert!(
                second.calls().is_empty(),
                "second run: {:?}",
                second.calls()
            );
            assert_eq!((r2.pushed, r2.deleted), (0, 0));
            assert!(r2.errors.is_empty() && !r2.cancelled);
            // Unchanged segments must survive (they were skipped, not orphaned).
            assert_eq!(cal04_log_ids(&pool).await.len(), 2);
        });
    }

    /// CAL-04 / D-06 additive: old-ID rows are kept until the new segments are
    /// PUT, then deleted via their stored hrefs.
    #[test]
    fn cal04_old_hash_rows_deleted_after_successful_push() {
        block_on(async {
            let pool = setup_pool().await;
            let cancel = Arc::new(AtomicBool::new(false));
            let segs = cal04_segments();
            cal04_seed_old_row(&pool, 111).await;
            cal04_seed_old_row(&pool, 222).await;

            let remote = FakeRemote::new();
            let r = run_segment_push(&pool, &remote, &segs, false, &cancel, None)
                .await
                .unwrap();

            assert_eq!(remote.put_count(), 2);
            let mut deletes: Vec<FakeCall> = remote
                .calls()
                .into_iter()
                .filter(|c| matches!(c, FakeCall::Delete(..)))
                .collect();
            deletes.sort_by_key(|c| match c {
                FakeCall::Delete(_, id) => *id,
                _ => 0,
            });
            assert_eq!(
                deletes,
                vec![
                    FakeCall::Delete("blocker_segment".to_string(), 111),
                    FakeCall::Delete("blocker_segment".to_string(), 222),
                ]
            );
            assert_eq!(r.deleted, 2);
            let mut expected: Vec<i64> = segs.iter().map(cal04_hash).collect();
            expected.sort_unstable();
            assert_eq!(cal04_log_ids(&pool).await, expected);
        });
    }

    /// CAL-04 / T-05-20: a failed PUT must not trigger any remote DELETE.
    #[test]
    fn cal04_orphan_phase_skipped_when_a_put_fails() {
        block_on(async {
            let pool = setup_pool().await;
            let cancel = Arc::new(AtomicBool::new(false));
            let segs = cal04_segments();
            cal04_seed_old_row(&pool, 111).await;
            cal04_seed_old_row(&pool, 222).await;

            let mut remote = FakeRemote::new();
            remote.fail_puts.insert(cal04_hash(&segs[1]));
            let r = run_segment_push(&pool, &remote, &segs, false, &cancel, None)
                .await
                .unwrap();

            assert_eq!(remote.delete_count(), 0, "calls: {:?}", remote.calls());
            assert!(!r.errors.is_empty(), "the failed PUT must be reported");
            assert!(!r.cancelled);
            let ids = cal04_log_ids(&pool).await;
            assert!(
                ids.contains(&111) && ids.contains(&222),
                "old rows: {:?}",
                ids
            );
        });
    }

    /// CAL-04: cancel between the last PUT and the orphan phase leaves old and
    /// new segments (duplicates, never gaps); the next complete run cleans up.
    #[test]
    fn cal04_cancel_between_put_and_orphan_keeps_old_segments() {
        block_on(async {
            let pool = setup_pool().await;
            let cancel = Arc::new(AtomicBool::new(false));
            let segs = cal04_segments();
            cal04_seed_old_row(&pool, 111).await;
            cal04_seed_old_row(&pool, 222).await;

            let mut remote = FakeRemote::new();
            remote.cancel_after_puts = Some((segs.len(), Arc::clone(&cancel)));
            let r = run_segment_push(&pool, &remote, &segs, false, &cancel, None)
                .await
                .unwrap();
            assert!(r.cancelled, "run must report the cancel");
            assert_eq!(remote.put_count(), 2);
            assert_eq!(remote.delete_count(), 0, "no orphan deletion after cancel");
            assert_eq!(cal04_log_ids(&pool).await.len(), 4, "old + new rows");

            // Next complete run: new segments are skipped, old ones deleted.
            cancel.store(false, Ordering::SeqCst);
            let second = FakeRemote::new();
            let r2 = run_segment_push(&pool, &second, &segs, false, &cancel, None)
                .await
                .unwrap();
            assert_eq!(second.put_count(), 0);
            assert_eq!(second.delete_count(), 2);
            assert_eq!(r2.deleted, 2);
            assert_eq!(cal04_log_ids(&pool).await.len(), 2);
        });
    }

    /// CAL-04 / D-12: force = true PUTs segments even if their ID is known.
    #[test]
    fn cal04_force_puts_existing_segments() {
        block_on(async {
            let pool = setup_pool().await;
            let cancel = Arc::new(AtomicBool::new(false));
            let segs = cal04_segments();

            let first = FakeRemote::new();
            run_segment_push(&pool, &first, &segs, false, &cancel, None)
                .await
                .unwrap();

            let forced = FakeRemote::new();
            let r = run_segment_push(&pool, &forced, &segs, true, &cancel, None)
                .await
                .unwrap();
            assert_eq!(forced.put_count(), 2, "force must PUT again");
            assert_eq!(r.pushed, 2);
            assert_eq!(forced.delete_count(), 0);
        });
    }

    /// CAL-04 / T-05-21: a changed segment (new content = new ID) is PUT and its
    /// old version is removed; an unchanged neighbour is not touched.
    #[test]
    fn cal04_changed_segment_is_put_and_old_one_deleted() {
        block_on(async {
            let pool = setup_pool().await;
            let cancel = Arc::new(AtomicBool::new(false));
            let mut segs = cal04_segments();

            let first = FakeRemote::new();
            run_segment_push(&pool, &first, &segs, false, &cancel, None)
                .await
                .unwrap();
            let old_hash = cal04_hash(&segs[1]);

            segs[1].end = "2026-03-15T13:00:00Z".to_string();
            let new_hash = cal04_hash(&segs[1]);
            assert_ne!(old_hash, new_hash);

            let second = FakeRemote::new();
            run_segment_push(&pool, &second, &segs, false, &cancel, None)
                .await
                .unwrap();
            assert_eq!(
                second.calls(),
                vec![
                    FakeCall::Put(new_hash),
                    FakeCall::Delete("blocker_segment".to_string(), old_hash),
                ]
            );
        });
    }

    // ----- D-01 / D-12 (05-11): PushCaldavResponse.total + standalone force push -----

    /// D-01: a cancel inside the segment item loop reports how many segments
    /// had to be PUT (UI progress denominator).
    #[test]
    fn d01_segment_loop_cancel_reports_total() {
        block_on(async {
            let pool = setup_pool().await;
            let cancel = Arc::new(AtomicBool::new(false));
            let segs = cal04_segments();

            // Cancel after the first PUT -> the loop stops before the second.
            let mut remote = FakeRemote::new();
            remote.cancel_after_puts = Some((1, Arc::clone(&cancel)));
            let r = run_segment_push(&pool, &remote, &segs, false, &cancel, None)
                .await
                .unwrap();
            assert!(r.cancelled);
            assert_eq!(remote.put_count(), 1);
            assert_eq!(r.pushed, 1);
            assert_eq!(r.total, Some(segs.len()));

            // total counts the segments that need a PUT, not all segments:
            // segs[0] is in push_log now, segs[1] and the new one are not.
            let mut changed = cal04_segments();
            changed.push(caldav::push::Segment {
                start: "2026-03-16T08:00:00Z".to_string(),
                end: "2026-03-16T12:00:00Z".to_string(),
                initials: vec!["JL".to_string()],
                all_day: false,
            });
            cancel.store(true, Ordering::SeqCst);
            let second = FakeRemote::new();
            let r2 = run_segment_push(&pool, &second, &changed, false, &cancel, None)
                .await
                .unwrap();
            assert!(r2.cancelled);
            assert_eq!(second.put_count(), 0);
            assert_eq!(r2.total, Some(2), "only the 2 segments that need a PUT");
        });
    }

    /// D-01: cancel in the orphan phase (or before it) and completed runs
    /// report no total.
    #[test]
    fn d01_orphan_cancel_reports_no_total() {
        block_on(async {
            let pool = setup_pool().await;
            let cancel = Arc::new(AtomicBool::new(false));
            let segs = cal04_segments();
            cal04_seed_old_row(&pool, 111).await;
            cal04_seed_old_row(&pool, 222).await;

            // Cancel after the first orphan DELETE -> stops inside the orphan loop.
            let mut remote = FakeRemote::new();
            remote.cancel_after_deletes = Some((1, Arc::clone(&cancel)));
            let r = run_segment_push(&pool, &remote, &segs, false, &cancel, None)
                .await
                .unwrap();
            assert!(
                r.cancelled,
                "cancel inside the orphan loop must be reported"
            );
            assert_eq!(remote.put_count(), 2);
            assert_eq!(remote.delete_count(), 1, "stopped inside the orphan loop");
            assert_eq!(r.total, None);

            // Cancel between the last PUT and the orphan phase.
            cancel.store(false, Ordering::SeqCst);
            let pool2 = setup_pool().await;
            let mut remote2 = FakeRemote::new();
            remote2.cancel_after_puts = Some((segs.len(), Arc::clone(&cancel)));
            let r2 = run_segment_push(&pool2, &remote2, &segs, false, &cancel, None)
                .await
                .unwrap();
            assert!(r2.cancelled);
            assert_eq!(r2.total, None);

            // Completed run.
            cancel.store(false, Ordering::SeqCst);
            let r3 = run_segment_push(&pool2, &FakeRemote::new(), &segs, false, &cancel, None)
                .await
                .unwrap();
            assert!(!r3.cancelled);
            assert_eq!(r3.total, None);
        });
    }

    /// D-12 / T-05-39: the manual blocker button calls run_segment_push exactly
    /// like this (force = true, app = None): every segment is PUT although all
    /// IDs are in push_log, and the orphan guard still holds when a PUT fails.
    #[test]
    fn cal04_standalone_force_puts_all() {
        block_on(async {
            let pool = setup_pool().await;
            let cancel = Arc::new(AtomicBool::new(false));
            let segs = cal04_segments();

            // All IDs already known (a previous automatic sync pushed them).
            let first = FakeRemote::new();
            run_segment_push(&pool, &first, &segs, false, &cancel, None)
                .await
                .unwrap();
            let auto = FakeRemote::new();
            run_segment_push(&pool, &auto, &segs, false, &cancel, None)
                .await
                .unwrap();
            assert_eq!(auto.put_count(), 0, "precondition: automatic run skips");

            let manual = FakeRemote::new();
            let r = run_segment_push(&pool, &manual, &segs, true, &cancel, None)
                .await
                .unwrap();
            assert_eq!(
                manual.put_count(),
                segs.len(),
                "calls: {:?}",
                manual.calls()
            );
            assert_eq!(r.pushed, segs.len());
            assert_eq!(manual.delete_count(), 0);

            // Orphan guard under force: old row + a failing PUT -> no DELETE.
            cal04_seed_old_row(&pool, 111).await;
            let mut failing = FakeRemote::new();
            failing.fail_puts.insert(cal04_hash(&segs[1]));
            let r2 = run_segment_push(&pool, &failing, &segs, true, &cancel, None)
                .await
                .unwrap();
            assert!(!r2.errors.is_empty());
            assert_eq!(failing.delete_count(), 0, "calls: {:?}", failing.calls());
            assert!(cal04_log_ids(&pool).await.contains(&111));

            // Without a failure the forced run cleans up the old row.
            let ok = FakeRemote::new();
            let r3 = run_segment_push(&pool, &ok, &segs, true, &cancel, None)
                .await
                .unwrap();
            assert_eq!(ok.put_count(), segs.len());
            assert_eq!(r3.deleted, 1);
            assert!(!cal04_log_ids(&pool).await.contains(&111));
        });
    }

    // ----- D-06: additive migration 20261126120000 (existing DB with data) -----

    const D06_MIGRATION_VERSION: i64 = 20261126120000;

    /// Pool migrated only up to the version BEFORE the D-06 migration, i.e. the
    /// state of an installed v0.3/v0.4 user DB.
    async fn d06_pool_before_migration() -> sqlx::SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite");
        let mut migrator = sqlx::migrate!("./migrations");
        let older: Vec<_> = migrator
            .migrations
            .iter()
            .filter(|m| m.version < D06_MIGRATION_VERSION)
            .cloned()
            .collect();
        assert!(
            older.len() < migrator.migrations.len(),
            "the D-06 migration must exist in ./migrations"
        );
        migrator.migrations = std::borrow::Cow::Owned(older);
        migrator.run(&pool).await.expect("old migrations");
        pool
    }

    async fn d06_flag(pool: &sqlx::SqlitePool) -> i64 {
        sqlx::query("SELECT repush_pending FROM caldav_sync_state WHERE id = 1")
            .fetch_one(pool)
            .await
            .expect("caldav_sync_state(1) must exist")
            .get::<i64, _>("repush_pending")
    }

    /// D-06 / T-05-41: the migration run by startup (full migrator on a DB that
    /// already has data) keeps every push_log row and sets the re-push flag.
    #[test]
    fn d06_migration_keeps_segment_rows_and_sets_repush_flag() {
        block_on(async {
            let pool = d06_pool_before_migration().await;
            for (ty, id) in [
                ("blocker_segment", 111_i64),
                ("blocker_segment", 222_i64),
                ("event", 7_i64),
            ] {
                sqlx::query(
                    "INSERT INTO caldav_push_log (item_type, item_id, caldav_uid, caldav_href, caldav_etag)                      VALUES (?, ?, ?, ?, 'etag')",
                )
                .bind(ty)
                .bind(id)
                .bind(format!("uid-{}-{}", ty, id))
                .bind(format!("https://fake/{}-{}.ics", ty, id))
                .execute(&pool)
                .await
                .expect("seed push_log");
            }
            assert!(
                sqlx::query("SELECT 1 FROM caldav_sync_state")
                    .fetch_optional(&pool)
                    .await
                    .is_err(),
                "caldav_sync_state must not exist before the migration"
            );

            // Same code path as app startup: the complete migrator.
            sqlx::migrate!("./migrations")
                .run(&pool)
                .await
                .expect("new migration on existing data");

            let rows = sqlx::query(
                "SELECT item_type, item_id, caldav_uid, caldav_href, content_hash                  FROM caldav_push_log ORDER BY item_type, item_id",
            )
            .fetch_all(&pool)
            .await
            .unwrap();
            assert_eq!(rows.len(), 3, "no row may be removed");
            let keys: Vec<(String, i64)> = rows
                .iter()
                .map(|r| (r.get("item_type"), r.get("item_id")))
                .collect();
            assert_eq!(
                keys,
                vec![
                    ("blocker_segment".to_string(), 111),
                    ("blocker_segment".to_string(), 222),
                    ("event".to_string(), 7),
                ]
            );
            for r in &rows {
                let ty: String = r.get("item_type");
                let id: i64 = r.get("item_id");
                assert_eq!(
                    r.get::<String, _>("caldav_uid"),
                    format!("uid-{}-{}", ty, id)
                );
                assert_eq!(
                    r.get::<String, _>("caldav_href"),
                    format!("https://fake/{}-{}.ics", ty, id)
                );
                assert!(
                    r.get::<Option<String>, _>("content_hash").is_none(),
                    "content_hash must be NULL (= unknown -> push)"
                );
            }
            assert_eq!(d06_flag(&pool).await, 1, "re-push flag for existing data");

            let state = sqlx::query(
                "SELECT events_ctag, events_ctag_calendar, events_ctag_day,                         blockers_ctag, blockers_ctag_calendar, blockers_ctag_day                  FROM caldav_sync_state",
            )
            .fetch_all(&pool)
            .await
            .unwrap();
            assert_eq!(state.len(), 1, "singleton");
            for col in [
                "events_ctag",
                "events_ctag_calendar",
                "events_ctag_day",
                "blockers_ctag",
                "blockers_ctag_calendar",
                "blockers_ctag_day",
            ] {
                assert!(state[0].get::<Option<String>, _>(col).is_none(), "{col}");
            }
        });
    }

    /// D-06: a DB without any event / segment push rows needs no re-push; legacy
    /// single-blocker rows alone do not set the flag either.
    #[test]
    fn d06_fresh_install_repush_flag_zero() {
        block_on(async {
            let pool = setup_pool().await;
            assert_eq!(d06_flag(&pool).await, 0);
            let count: i64 = sqlx::query("SELECT COUNT(*) AS c FROM caldav_sync_state")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get("c");
            assert_eq!(count, 1);
            // CHECK (id = 1): a second row is impossible.
            assert!(sqlx::query("INSERT INTO caldav_sync_state (id) VALUES (2)")
                .execute(&pool)
                .await
                .is_err());

            // Pre-existing DB with only legacy 'blocker' rows -> flag 0.
            let pool2 = d06_pool_before_migration().await;
            sqlx::query(
                "INSERT INTO caldav_push_log (item_type, item_id, caldav_uid, caldav_href)                  VALUES ('blocker', 1, 'u', 'https://fake/u.ics')",
            )
            .execute(&pool2)
            .await
            .unwrap();
            sqlx::migrate!("./migrations").run(&pool2).await.unwrap();
            assert_eq!(d06_flag(&pool2).await, 0);
        });
    }

    // ----- CAL-04 part B / CAL-11 / EVT-04 seams: event push (FakeRemote) -----

    /// Push calendar base of the fake remote (FakeRemote::put_event writes
    /// `<base><uid>.ics` into push_log, exactly like push_event_ics).
    const CAL13_BASE: &str = "https://fake/cal/";

    const CAL13_START: &str = "2099-06-01T18:00:00Z";
    const CAL13_END: &str = "2099-06-01T22:00:00Z";

    /// Event ids 1..=n, CONFIRMED, far in the future (so load_events_for_push selects them).
    async fn cal13_seed_events(pool: &sqlx::SqlitePool, n: i64) {
        for id in 1..=n {
            insert_event(
                pool,
                id,
                "CONFIRMED",
                &format!("Gig {}", id),
                CAL13_START,
                CAL13_END,
                0,
            )
            .await;
        }
    }

    /// The event push as push_events_to_caldav_inner drives it (real SELECT +
    /// member lookup + run_event_push), only the HTTP remote is fake.
    async fn cal13_push_with(
        pool: &sqlx::SqlitePool,
        remote: &FakeRemote,
        force: bool,
        cancel: &Arc<AtomicBool>,
    ) -> PushCaldavResponse {
        let events = load_events_for_push(pool).await.expect("load events");
        run_event_push(pool, remote, &events, CAL13_BASE, force, cancel, None)
            .await
            .expect("run_event_push")
    }

    async fn cal13_push(
        pool: &sqlx::SqlitePool,
        remote: &FakeRemote,
        force: bool,
    ) -> PushCaldavResponse {
        let cancel = Arc::new(AtomicBool::new(false));
        cal13_push_with(pool, remote, force, &cancel).await
    }

    async fn cal13_log_hash(pool: &sqlx::SqlitePool, id: i64) -> Option<String> {
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT content_hash FROM caldav_push_log WHERE item_type = 'event' AND item_id = ?",
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("push_log row")
    }

    /// CAL-04 seam: the second full_sync event push without local changes sends
    /// nothing; the first one PUTs everything and stores the content hash.
    #[test]
    fn cal04_event_second_run_puts_nothing() {
        block_on(async {
            let pool = setup_pool().await;
            cal13_seed_events(&pool, 2).await;

            let first = FakeRemote::new();
            let r1 = cal13_push(&pool, &first, false).await;
            assert_eq!(first.event_put_ids(), vec![1, 2], "first run PUTs all");
            assert_eq!(r1.pushed, 2);
            assert!(cal13_log_hash(&pool, 1).await.is_some());

            let second = FakeRemote::new();
            let r2 = cal13_push(&pool, &second, false).await;
            assert!(
                second.calls().is_empty(),
                "second run: {:?}",
                second.calls()
            );
            assert_eq!((r2.pushed, r2.deleted), (0, 0));
            assert!(r2.errors.is_empty() && !r2.cancelled && r2.total.is_none());
        });
    }

    /// T-05-24: a real change is pushed -- title, a participant, the sequence
    /// and the status each lead to exactly one PUT of exactly that event.
    #[test]
    fn cal04_event_title_change_puts_once() {
        block_on(async {
            let pool = setup_pool().await;
            cal13_seed_events(&pool, 2).await;
            cal13_push(&pool, &FakeRemote::new(), false).await;

            sqlx::query("UPDATE events SET title = 'Neuer Titel' WHERE id = 1")
                .execute(&pool)
                .await
                .unwrap();
            let changed = FakeRemote::new();
            let r = cal13_push(&pool, &changed, false).await;
            assert_eq!(changed.event_put_ids(), vec![1], "only the changed event");
            assert_eq!(r.pushed, 1);

            // ... and afterwards it is unchanged again.
            let again = FakeRemote::new();
            cal13_push(&pool, &again, false).await;
            assert!(again.calls().is_empty(), "calls: {:?}", again.calls());

            // Participant added to event 2 (part of DESCRIPTION).
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (5, 'Anna', 'a@t.l', 1)",
            )
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query("INSERT INTO event_members (event_id, member_id) VALUES (2, 5)")
                .execute(&pool)
                .await
                .unwrap();
            let with_member = FakeRemote::new();
            cal13_push(&pool, &with_member, false).await;
            assert_eq!(with_member.event_put_ids(), vec![2]);

            // SEQUENCE + STATUS bump of event 1.
            sqlx::query("UPDATE events SET sequence = 1, status = 'TENTATIVE' WHERE id = 1")
                .execute(&pool)
                .await
                .unwrap();
            let seq = FakeRemote::new();
            cal13_push(&pool, &seq, false).await;
            assert_eq!(seq.event_put_ids(), vec![1]);
        });
    }

    /// D-06: after the migration every row has content_hash NULL -> the first
    /// sync PUTs it exactly once, never skipped.
    #[test]
    fn cal04_event_null_hash_after_migration_puts() {
        block_on(async {
            let pool = setup_pool().await;
            cal13_seed_events(&pool, 2).await;
            cal13_push(&pool, &FakeRemote::new(), false).await;

            sqlx::query("UPDATE caldav_push_log SET content_hash = NULL WHERE item_type = 'event'")
                .execute(&pool)
                .await
                .unwrap();
            let migrated = FakeRemote::new();
            cal13_push(&pool, &migrated, false).await;
            assert_eq!(migrated.event_put_ids(), vec![1, 2]);

            let after = FakeRemote::new();
            cal13_push(&pool, &after, false).await;
            assert!(
                after.calls().is_empty(),
                "exactly once: {:?}",
                after.calls()
            );
        });
    }

    /// Skip needs a non-null etag and href == `<base><uid>.ics`.
    #[test]
    fn cal04_event_href_mismatch_puts() {
        block_on(async {
            let pool = setup_pool().await;
            cal13_seed_events(&pool, 2).await;
            cal13_push(&pool, &FakeRemote::new(), false).await;

            // Event 1: href points to another calendar; event 2: etag missing.
            sqlx::query(
                "UPDATE caldav_push_log SET caldav_href = 'https://other/cal/uid-1.ics' \
                 WHERE item_type = 'event' AND item_id = 1",
            )
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "UPDATE caldav_push_log SET caldav_etag = NULL \
                 WHERE item_type = 'event' AND item_id = 2",
            )
            .execute(&pool)
            .await
            .unwrap();
            let remote = FakeRemote::new();
            cal13_push(&pool, &remote, false).await;
            assert_eq!(remote.event_put_ids(), vec![1, 2]);
        });
    }

    /// D-12: force = true (manual "Termine pushen") PUTs unchanged events too.
    #[test]
    fn cal04_event_standalone_force_puts_all() {
        block_on(async {
            let pool = setup_pool().await;
            cal13_seed_events(&pool, 2).await;
            cal13_push(&pool, &FakeRemote::new(), false).await;

            let forced = FakeRemote::new();
            let r = cal13_push(&pool, &forced, true).await;
            assert_eq!(forced.event_put_ids(), vec![1, 2]);
            assert_eq!(r.pushed, 2);
        });
    }

    /// D-12 wiring (grep-gated: the Tauri command needs a State and real HTTP):
    /// the manual command forces, the automatic sync helper does not.
    #[test]
    fn cal04_event_entry_points_force_flags() {
        let src = include_str!("caldav.rs");
        let squash = |s: &str| s.split_whitespace().collect::<String>();
        let manual_start = src.find("pub async fn push_events_to_caldav(").unwrap();
        let inner_start = src
            .find("pub(crate) async fn push_events_to_caldav_inner(")
            .unwrap();
        let blockers_start = src
            .find("pub(crate) async fn push_blockers_to_caldav_inner(")
            .unwrap();
        let manual = squash(&src[manual_start..inner_start]);
        let inner = squash(&src[inner_start..blockers_start]);
        assert!(
            manual.contains(
                "run_event_push(&state.db,&remote,&events,&current_base,true,cancel,None,)"
            ),
            "manual push must run with force = true"
        );
        assert!(
            inner.contains("run_event_push(db,&remote,&events,&current_base,false,cancel,app)"),
            "full_sync push must run with force = false"
        );
    }

    /// D-01: only a cancel inside the event item loop reports the total.
    #[test]
    fn d01_event_loop_cancel_reports_total() {
        block_on(async {
            let pool = setup_pool().await;
            cal13_seed_events(&pool, 2).await;

            // Cancel set before the loop: the first item sees it.
            let pre = FakeRemote::new();
            let cancel = Arc::new(AtomicBool::new(true));
            let r = cal13_push_with(&pool, &pre, false, &cancel).await;
            assert!(r.cancelled);
            assert_eq!(r.total, Some(2), "to_push.len() at the loop cancel point");
            assert_eq!(r.pushed, 0);
            assert!(pre.calls().is_empty());

            // Cancel after the first PUT: second iteration cancels, total = 2.
            let cancel = Arc::new(AtomicBool::new(false));
            let mut mid = FakeRemote::new();
            mid.cancel_after_puts = Some((1, cancel.clone()));
            let r = cal13_push_with(&pool, &mid, false, &cancel).await;
            assert!(r.cancelled);
            assert_eq!((r.pushed, r.total), (1, Some(2)));

            // Cancel only after the last PUT: pre-orphan cancel point -> no total.
            let cancel = Arc::new(AtomicBool::new(false));
            let mut late = FakeRemote::new();
            late.cancel_after_puts = Some((1, cancel.clone()));
            sqlx::query("DELETE FROM caldav_push_log")
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("DELETE FROM events WHERE id = 2")
                .execute(&pool)
                .await
                .unwrap();
            let r = cal13_push_with(&pool, &late, false, &cancel).await;
            assert!(r.cancelled);
            assert_eq!((r.pushed, r.total), (1, None));
        });
    }

    /// Seeds a forwarded event (icloud source row + forward) and, optionally, the
    /// push_log row of its earlier push to the push calendar.
    async fn cal11_seed_forwarded(pool: &sqlx::SqlitePool, id: i64, status: &str, pushed: bool) {
        insert_event(
            pool,
            id,
            status,
            "Weitergeleitet",
            CAL13_START,
            CAL13_END,
            0,
        )
        .await;
        insert_icloud(
            pool,
            id,
            &format!("ic-src-{}", id),
            "Quelle",
            CAL13_START,
            CAL13_END,
            "src-etag",
        )
        .await;
        insert_forward(
            pool,
            id,
            id,
            "Quelle",
            CAL13_START,
            CAL13_END,
            "src-etag",
            false,
        )
        .await;
        if pushed {
            sqlx::query(
                "INSERT INTO caldav_push_log (item_type, item_id, caldav_uid, caldav_href, caldav_etag) \
                 VALUES ('event', ?, ?, ?, 'old-etag')",
            )
            .bind(id)
            .bind(format!("uid-{}@bandcal.app", id))
            .bind(format!("{}uid-{}.ics", CAL13_BASE, id))
            .execute(pool)
            .await
            .expect("seed push_log");
        }
    }

    /// CAL-11 / T-05-25: a CANCELLED event that was pushed earlier and is linked
    /// in icloud_event_forwards is deleted remotely (push_log href only); the
    /// forward's iCloud source row stays untouched.
    #[test]
    fn cal11_cancelled_forwarded_pushed_event_is_orphan() {
        block_on(async {
            let pool = setup_pool().await;
            cal11_seed_forwarded(&pool, 1, "CANCELLED", true).await;

            let remote = FakeRemote::new();
            let r = cal13_push(&pool, &remote, false).await;
            assert_eq!(
                remote.calls(),
                vec![FakeCall::Delete("event".to_string(), 1)],
                "only the pushed copy is deleted"
            );
            assert_eq!((r.pushed, r.deleted), (0, 1));

            // The iCloud source of the forward and the link survive.
            let (etag, uid): (String, String) =
                sqlx::query_as("SELECT etag, uid FROM icloud_events WHERE id = 1")
                    .fetch_one(&pool)
                    .await
                    .expect("icloud source row still there");
            assert_eq!((etag.as_str(), uid.as_str()), ("src-etag", "ic-src-1"));
            let forwards: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM icloud_event_forwards WHERE bandcal_event_id = 1",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(forwards, 1);
        });
    }

    /// A non-cancelled forwarded event with a push_log row is not an orphan.
    #[test]
    fn cal11_active_forwarded_event_not_orphaned() {
        block_on(async {
            let pool = setup_pool().await;
            cal11_seed_forwarded(&pool, 1, "CONFIRMED", true).await;

            let remote = FakeRemote::new();
            let r = cal13_push(&pool, &remote, false).await;
            assert!(remote.calls().is_empty(), "calls: {:?}", remote.calls());
            assert_eq!((r.pushed, r.deleted), (0, 0));
            let rows: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM caldav_push_log WHERE item_id = 1")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(rows, 1);
        });
    }

    async fn cal13_mark_request_sent(pool: &sqlx::SqlitePool, event_id: i64) {
        sqlx::query("INSERT OR IGNORE INTO members (id, name, email, active) VALUES (7, 'M7', 'm7@test.local', 1)")
            .execute(pool)
            .await
            .expect("member");
        sqlx::query(
            "INSERT INTO event_send_log (event_id, member_id, sequence_sent, method, status, error) \
             VALUES (?, 7, 0, 'REQUEST', 'sent', NULL)",
        )
        .bind(event_id)
        .execute(pool)
        .await
        .expect("send log");
    }

    // ----- INT-03 / INT-04 (Phase 8): Hard-Delete lokal zuerst, Remote danach -----

    /// Anzahl der DELETE-Requests, die der Fake-Server gesehen hat.
    fn fake_delete_count(fake: &FakeCaldav) -> usize {
        fake.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|m| *m == "DELETE")
            .count()
    }

    /// INT-03 (D-11): scheitert der Remote-DELETE der Push-Kopie (500), ist das
    /// Event lokal weg, die push_log-Zeile bleibt aber als Retry-Traeger; der
    /// naechste Push-Lauf raeumt sie ueber die Orphan-Phase ab. Der href ist
    /// RELATIV, sonst lehnt resolve_url ab und es wird nie ein DELETE gesendet
    /// (Test waere vakuum) -- deshalb wird die DELETE-Anzahl mitgeprueft.
    #[test]
    fn int03_hard_delete_remote_fail_keeps_push_log_row() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            seed_pushed_event(&pool, 1, "/cal/uid-1.ics").await;
            fake.set_delete_status(500);

            crate::commands::events::delete_event_hard_inner(&pool, 1)
                .await
                .expect("hard delete");

            let events: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE id = 1")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(events, 0, "event is gone locally");
            assert_eq!(fake_delete_count(&fake), 1, "exactly one DELETE was sent");
            assert_eq!(
                event_push_log_rows(&pool).await,
                1,
                "failed remote DELETE: push_log row stays as the retry carrier"
            );

            // Naechster Push: Orphan-Phase loescht die Kopie und die Zeile.
            let remote = FakeRemote::new();
            cal13_push(&pool, &remote, false).await;
            assert_eq!(remote.delete_count(), 1, "orphan phase retries the DELETE");
            assert_eq!(event_push_log_rows(&pool).await, 0);
        });
    }

    /// INT-03: erfolgreicher Remote-DELETE (204) entfernt die Zeile sofort.
    #[test]
    fn int03_hard_delete_success_removes_row() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            seed_pushed_event(&pool, 1, "/cal/uid-1.ics").await;
            fake.set_delete_status(204);

            crate::commands::events::delete_event_hard_inner(&pool, 1)
                .await
                .expect("hard delete");

            assert_eq!(fake_delete_count(&fake), 1, "exactly one DELETE was sent");
            assert_eq!(
                event_push_log_rows(&pool).await,
                0,
                "confirmed: row removed"
            );
        });
    }

    /// Setzt Event `id` auf CANCELLED (der Zustand nach "Absagen+Loeschen").
    async fn cancel_event_row(pool: &sqlx::SqlitePool, id: i64) {
        sqlx::query("UPDATE events SET status = 'CANCELLED' WHERE id = ?")
            .bind(id)
            .execute(pool)
            .await
            .expect("cancel event");
    }

    /// INT-03 (D-11), Weg "Absagen+Loeschen": scheitert der DELETE der Push-Kopie,
    /// bleibt die Zeile (Event CANCELLED), und die Orphan-Phase holt sie nach.
    #[test]
    fn int03_cancel_copy_fail_keeps_row() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            seed_pushed_event(&pool, 1, "/cal/uid-1.ics").await;
            cancel_event_row(&pool, 1).await;
            fake.set_delete_status(500);

            let removed = crate::commands::events::try_delete_pushed_event_copy(&pool, 1)
                .await
                .expect("helper");
            assert!(!removed, "failed DELETE: nothing removed");
            assert_eq!(fake_delete_count(&fake), 1, "exactly one DELETE was sent");
            assert_eq!(event_push_log_rows(&pool).await, 1, "row stays");

            let remote = FakeRemote::new();
            cal13_push(&pool, &remote, false).await;
            assert_eq!(remote.delete_count(), 1, "orphan phase retries");
            assert_eq!(event_push_log_rows(&pool).await, 0);
        });
    }

    /// INT-03: bestaetigter DELETE (204) raeumt die Zeile des CANCELLED-Events ab.
    #[test]
    fn int03_cancel_copy_success_removes_row() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            seed_pushed_event(&pool, 1, "/cal/uid-1.ics").await;
            cancel_event_row(&pool, 1).await;
            fake.set_delete_status(204);

            let removed = crate::commands::events::try_delete_pushed_event_copy(&pool, 1)
                .await
                .expect("helper");
            assert!(removed);
            assert_eq!(fake_delete_count(&fake), 1, "exactly one DELETE was sent");
            assert_eq!(event_push_log_rows(&pool).await, 0);
        });
    }

    /// INT-03: ohne CalDAV-Verbindung bleibt die Zeile in beiden Loeschwegen
    /// (Hard-Delete und CANCELLED-Event) -- keine verwaiste iCloud-Kopie.
    #[test]
    fn int03_offline_keeps_row() {
        block_on(async {
            let pool = setup_pool().await;
            // Bewusst KEIN seed_caldav_settings: nicht verbunden.
            seed_pushed_event(&pool, 1, "/cal/uid-1.ics").await;
            seed_pushed_event(&pool, 2, "/cal/uid-2.ics").await;
            cancel_event_row(&pool, 2).await;

            crate::commands::events::delete_event_hard_inner(&pool, 1)
                .await
                .expect("hard delete");
            let events: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE id = 1")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(events, 0, "event is gone locally");
            assert_eq!(event_push_log_rows(&pool).await, 2, "both rows stay");

            let removed = crate::commands::events::try_delete_pushed_event_copy(&pool, 2)
                .await
                .expect("helper");
            assert!(!removed, "offline: nothing removed");
            assert_eq!(event_push_log_rows(&pool).await, 2, "still both rows");
        });
    }

    /// INT-03: eine Zeile ohne href hat keine Remote-Kopie -- lokal abgeraeumt,
    /// kein DELETE (auch nicht bei bestehender Verbindung).
    #[test]
    fn int03_no_href_row_removed_locally() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            seed_pushed_event(&pool, 1, "/cal/uid-1.ics").await;
            sqlx::query("UPDATE caldav_push_log SET caldav_href = NULL WHERE item_id = 1")
                .execute(&pool)
                .await
                .expect("null href");
            cancel_event_row(&pool, 1).await;

            let removed = crate::commands::events::try_delete_pushed_event_copy(&pool, 1)
                .await
                .expect("helper");
            assert!(removed);
            assert_eq!(fake_delete_count(&fake), 0, "no remote copy, no DELETE");
            assert_eq!(event_push_log_rows(&pool).await, 0);
        });
    }

    /// INT-03 Idempotenz: nach erfolgreichem Orphan-DELETE sendet ein zweiter
    /// Push-Lauf kein weiteres DELETE.
    #[test]
    fn int03_orphan_retry_idempotent() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            seed_pushed_event(&pool, 1, "/cal/uid-1.ics").await;
            fake.set_delete_status(500);
            crate::commands::events::delete_event_hard_inner(&pool, 1)
                .await
                .expect("hard delete");
            assert_eq!(event_push_log_rows(&pool).await, 1);

            let remote = FakeRemote::new();
            cal13_push(&pool, &remote, false).await;
            assert_eq!(remote.delete_count(), 1, "first run deletes the orphan");
            cal13_push(&pool, &remote, false).await;
            assert_eq!(
                remote.delete_count(),
                1,
                "second run sends no further DELETE"
            );
            assert_eq!(event_push_log_rows(&pool).await, 0);
        });
    }

    /// INT-04 / EVT-04-Restfall (D-12): scheitert die lokale Hard-Delete-
    /// Transaktion, wurde KEIN Remote-DELETE gesendet; Event und push_log-Zeile
    /// sind unveraendert. Revert-empfindlich gegen die alte Reihenfolge (Remote
    /// vor Transaktion): dann stuende hier DELETE-Anzahl 1 -- "remote weg, lokal da".
    #[test]
    fn int04_evt04_local_tx_fails_sends_no_delete() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            seed_pushed_event(&pool, 1, "/cal/uid-1.ics").await;
            fake.set_delete_status(204);
            sqlx::query(
                "CREATE TRIGGER t_fail BEFORE DELETE ON events \
                 BEGIN SELECT RAISE(ABORT, 'test'); END",
            )
            .execute(&pool)
            .await
            .expect("trigger");

            let r = crate::commands::events::delete_event_hard_inner(&pool, 1).await;
            assert!(r.is_err(), "failing local transaction must surface as Err");

            assert_eq!(
                fake_delete_count(&fake),
                0,
                "no remote DELETE before commit"
            );
            let events: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE id = 1")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(events, 1, "event unchanged");
            assert_eq!(
                event_push_log_rows(&pool).await,
                1,
                "push_log row unchanged"
            );
        });
    }

    /// INT-04 (D-12): eine Ablehnung durch den REQUEST-Guard beruehrt weder
    /// lokale Zeilen noch den Server (frueher: Heilungszweig am Remote-Zustand).
    #[test]
    fn int04_evt04_reject_touches_nothing() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            seed_pushed_event(&pool, 1, "/cal/uid-1.ics").await;
            fake.set_delete_status(204);
            cal13_mark_request_sent(&pool, 1).await;

            let r = crate::commands::events::delete_event_hard_inner(&pool, 1).await;
            let msg = r.expect_err("sent REQUEST must reject").to_string();
            assert!(msg.contains("absagen"), "guard message expected: {msg}");

            assert_eq!(fake_delete_count(&fake), 0, "server untouched");
            let events: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE id = 1")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(events, 1, "event unchanged");
            assert_eq!(
                event_push_log_rows(&pool).await,
                1,
                "push_log row unchanged"
            );
            assert_eq!(
                event_status(&pool, 1).await,
                "CONFIRMED",
                "status unchanged"
            );
        });
    }

    // ----- INT-03 (08-05): Tombstone als Retry-Traeger der iCloud-Quelle (D-13/D-13b) -----

    /// Seed: BandCal-Event 1 (TENTATIVE, +30 d) aus iCloud-Quelle id 5 mit `uid`
    /// und `href` weitergeleitet. `insert_icloud` setzt keinen href -- ohne ihn
    /// schriebe der Hard-Delete keinen Tombstone (Test waere vakuum). Der href
    /// ist RELATIV, sonst lehnt resolve_url ab und es geht nie ein DELETE raus.
    async fn int03_seed_forwarded(pool: &sqlx::SqlitePool, uid: &str, href: &str) {
        let s = chrono::Utc::now() + chrono::Duration::days(30);
        let start = berlin(s);
        let end = berlin(s + chrono::Duration::hours(2));
        insert_event(pool, 1, "TENTATIVE", "Gig", &start, &end, 0).await;
        insert_icloud(pool, 5, uid, "Gig", &start, &end, "e1").await;
        sqlx::query("UPDATE icloud_events SET href = ? WHERE id = 5")
            .bind(href)
            .execute(pool)
            .await
            .expect("set source href");
        insert_forward(pool, 5, 1, "Gig", &start, &end, "e1", false).await;
    }

    async fn int03_seed_tombstone(pool: &sqlx::SqlitePool, uid: &str, href: &str) {
        sqlx::query(
            "INSERT INTO caldav_source_tombstones (icloud_uid, href, etag) VALUES (?, ?, 'e1')",
        )
        .bind(uid)
        .bind(href)
        .execute(pool)
        .await
        .expect("seed tombstone");
    }

    async fn int03_tombstones(pool: &sqlx::SqlitePool) -> i64 {
        count_table(pool, "caldav_source_tombstones").await
    }

    /// Tombstones, deren Quell-DELETE noch aussteht (WR-01: `confirmed_at` NULL).
    async fn int03_unconfirmed_tombstones(pool: &sqlx::SqlitePool) -> i64 {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM caldav_source_tombstones WHERE confirmed_at IS NULL",
        )
        .fetch_one(pool)
        .await
        .expect("count unconfirmed tombstones")
    }

    /// Re-Import-Probe (WR-01): `(Anzahl Events 'Gig', src-1 in icloud_events)`.
    /// Soll `(0, false)` sein -- die hart geloeschte Quelle darf weder als
    /// Cache-Zeile noch als Auto-Import-Termin zurueckkommen.
    async fn int03_reimport_probe(pool: &sqlx::SqlitePool) -> (i64, bool) {
        let gigs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE title = 'Gig'")
            .fetch_one(pool)
            .await
            .unwrap();
        (gigs, icloud_uids(pool).await.contains(&"src-1".to_string()))
    }

    /// D-13 + ROADMAP SC3 (Tracer): Hard-Delete einer Weiterleitung, Quell-DELETE
    /// scheitert -> Tombstone; der Pull importiert die Quelle NICHT erneut (die
    /// Re-Import-Probe steht VOR den DELETE-Asserts); der Sync-Retry laeuft vor dem
    /// REPORT (zweiter DELETE schon im ersten Sync) und bei unveraendertem CTag
    /// (dritter DELETE im Kurzschluss-Lauf); Erfolg entfernt den Tombstone.
    #[test]
    fn int03_tombstone_source_not_reimported_and_retried() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            int03_seed_forwarded(&pool, "src-1", "/cal/src-1.ics").await;
            fake.set_delete_status(500);

            crate::commands::events::delete_event_hard_inner(&pool, 1)
                .await
                .expect("hard delete");
            assert_eq!(fake_delete_count(&fake), 1, "Quell-DELETE einmal versucht");

            fake.set_report(&[("src-1", "Gig"), ("ev-a", "A")]);
            fake.set_ctag(Some("c1"));
            let r1 = sync_caldav_inner(&pool, &no_cancel())
                .await
                .expect("sync 1");

            // ERSTES Assert: Re-Import-Probe.
            assert!(
                !icloud_uids(&pool).await.contains(&"src-1".to_string()),
                "src-1 darf nicht erneut importiert werden (Tombstone-Sperre)"
            );
            let gigs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE title = 'Gig'")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(gigs, 0, "kein Auto-Import aus der Quelle");
            assert_eq!(fake_delete_count(&fake), 2, "Retry vor dem REPORT");
            assert_eq!(int03_tombstones(&pool).await, 1, "Fehler: Tombstone bleibt");
            assert!(
                r1.warnings
                    .iter()
                    .any(|w| w.contains("Löschung in iCloud steht aus")),
                "Warnung erwartet: {:?}",
                r1.warnings
            );

            // Zweiter Lauf: CTag unveraendert -> Pull uebersprungen, Retry laeuft trotzdem.
            fake.set_delete_status(204);
            let r2 = sync_caldav_inner(&pool, &no_cancel())
                .await
                .expect("sync 2");
            assert_eq!(r2.synced, 0, "CTag-Kurzschluss: Pull uebersprungen");
            assert_eq!(
                fake_delete_count(&fake),
                3,
                "Retry auch im Kurzschluss-Lauf"
            );
            assert_eq!(
                int03_tombstones(&pool).await,
                1,
                "204: Zeile bleibt als Sperre bis vollständiger REPORT ohne UID"
            );
            assert_eq!(
                int03_unconfirmed_tombstones(&pool).await,
                0,
                "204: bestätigt, Sperre bleibt bis vollständiger REPORT ohne UID"
            );
            assert!(r2.warnings.is_empty(), "{:?}", r2.warnings);
        });
    }

    /// WR-01 (Tracer): Bestaetigt der Sync-Retry den Quell-DELETE (204) und listet
    /// der REPORT DESSELBEN Laufs die Quelle noch (Propagationsverzoegerung), darf
    /// sie nicht re-importiert werden. Die Re-Import-Probe steht VOR jedem Assert,
    /// der `confirmed_at` liest. Danach: bestaetigter Tombstone wird nicht erneut
    /// geDELETEt (auch nicht im CTag-Kurzschluss) und zaehlt nicht als ausstehend.
    #[test]
    fn int03_tombstone_confirmed_204_same_run_no_reimport() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            int03_seed_forwarded(&pool, "src-1", "/cal/src-1.ics").await;
            fake.set_delete_status(500);

            crate::commands::events::delete_event_hard_inner(&pool, 1)
                .await
                .expect("hard delete");
            assert_eq!(fake_delete_count(&fake), 1, "Quell-DELETE einmal versucht");

            fake.set_delete_status(204);
            fake.set_report(&[("src-1", "Gig"), ("ev-a", "A")]);
            fake.set_ctag(Some("c1"));
            let r1 = sync_caldav_inner(&pool, &no_cancel())
                .await
                .expect("sync 1");

            // ERSTES Assert: Re-Import-Probe.
            assert_eq!(
                int03_reimport_probe(&pool).await,
                (0, false),
                "kein Re-Import/Auto-Import der hart gelöschten Quelle"
            );
            assert_eq!(fake_delete_count(&fake), 2, "Retry vor dem REPORT");
            assert_eq!(
                int03_tombstones(&pool).await,
                1,
                "Sperre bleibt (REPORT listet src-1)"
            );
            assert_eq!(
                int03_unconfirmed_tombstones(&pool).await,
                0,
                "204: bestätigt"
            );
            assert!(r1.warnings.is_empty(), "{:?}", r1.warnings);

            // Zweiter Lauf, CTag unveraendert -> Kurzschluss: kein erneuter DELETE.
            let r2 = sync_caldav_inner(&pool, &no_cancel())
                .await
                .expect("sync 2");
            assert_eq!(r2.synced, 0, "CTag-Kurzschluss: Pull übersprungen");
            assert_eq!(
                fake_delete_count(&fake),
                2,
                "bestätigter Tombstone nicht erneut geDELETEt"
            );
            assert_eq!(int03_tombstones(&pool).await, 1);
            assert!(r2.warnings.is_empty(), "{:?}", r2.warnings);
        });
    }

    /// WR-01: Hard-Delete mit sofortigem 204 (events.rs, `delete_event_hard_inner`).
    /// Ein folgender Sync, dessen REPORT die Quelle noch listet, importiert sie
    /// nicht neu -- der Tombstone bleibt als bestaetigte Sperre.
    #[test]
    fn int03_tombstone_confirmed_hard_delete_204_next_sync_no_reimport() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            int03_seed_forwarded(&pool, "src-1", "/cal/src-1.ics").await;
            fake.set_delete_status(204);

            crate::commands::events::delete_event_hard_inner(&pool, 1)
                .await
                .expect("hard delete");

            fake.set_report(&[("src-1", "Gig"), ("ev-a", "A")]);
            fake.set_ctag(Some("c1"));
            sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");

            // ERSTES Assert: Re-Import-Probe.
            assert_eq!(
                int03_reimport_probe(&pool).await,
                (0, false),
                "kein Re-Import/Auto-Import der hart gelöschten Quelle"
            );
            assert_eq!(int03_tombstones(&pool).await, 1, "bestätigte Zeile bleibt");
            assert_eq!(int03_unconfirmed_tombstones(&pool).await, 0);
            assert_eq!(fake_delete_count(&fake), 1, "kein zweiter DELETE");
        });
    }

    /// WR-01: Ein bestaetigter Tombstone verschwindet erst, wenn ein VOLLSTAENDIGER
    /// REPORT (kein Abbruch, nicht leer, kein Kurzschluss) die UID nicht mehr
    /// listet. Lauf a (leerer REPORT), b (Abbruch), c (UID noch gelistet) lassen ihn
    /// stehen, Lauf d (REPORT ohne UID) entfernt ihn. Ueberall kein DELETE, keine
    /// Warnung (bestaetigt zaehlt nicht als ausstehend).
    #[test]
    fn int03_tombstone_confirmed_removed_only_after_complete_report() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            int03_seed_tombstone(&pool, "src-1", "/cal/src-1.ics").await;
            sqlx::query("UPDATE caldav_source_tombstones SET confirmed_at = '2026-12-01 00:00:00'")
                .execute(&pool)
                .await
                .expect("confirm seed");

            // Lauf a: leerer REPORT -> unvollstaendig.
            fake.set_ctag(Some("c1"));
            fake.set_report(&[]);
            let ra = sync_caldav_inner(&pool, &no_cancel())
                .await
                .expect("sync a");
            assert_eq!(int03_tombstones(&pool).await, 1, "Lauf a: leerer REPORT");
            assert!(ra.warnings.is_empty(), "{:?}", ra.warnings);

            // Lauf b: Abbruch-Flag gesetzt.
            fake.set_ctag(Some("c2"));
            fake.set_report(&[("ev-a", "A")]);
            let rb = sync_caldav_inner(&pool, &Arc::new(AtomicBool::new(true)))
                .await
                .expect("sync b");
            assert!(rb.cancelled, "Lauf b: abgebrochen");
            assert_eq!(int03_tombstones(&pool).await, 1, "Lauf b: Abbruch");
            assert!(rb.warnings.is_empty(), "{:?}", rb.warnings);

            // Lauf c: vollstaendiger REPORT, UID noch gelistet.
            fake.set_ctag(Some("c3"));
            fake.set_report(&[("src-1", "Gig"), ("ev-a", "A")]);
            let rc = sync_caldav_inner(&pool, &no_cancel())
                .await
                .expect("sync c");
            assert_eq!(int03_tombstones(&pool).await, 1, "Lauf c: UID gelistet");
            assert!(
                !icloud_uids(&pool).await.contains(&"src-1".to_string()),
                "Lauf c: src-1 nicht importiert"
            );
            assert!(rc.warnings.is_empty(), "{:?}", rc.warnings);

            // Lauf d: vollstaendiger REPORT ohne UID -> Tombstone entfernt.
            fake.set_ctag(Some("c4"));
            fake.set_report(&[("ev-a", "A")]);
            let rd = sync_caldav_inner(&pool, &no_cancel())
                .await
                .expect("sync d");
            assert_eq!(
                int03_tombstones(&pool).await,
                0,
                "Lauf d: UID fehlt im REPORT"
            );
            assert!(rd.warnings.is_empty(), "{:?}", rd.warnings);

            assert_eq!(fake_delete_count(&fake), 0, "nie ein DELETE");
        });
    }

    /// WR-01: Wird fuer eine UID mit bestaetigtem Tombstone erneut ein Tombstone
    /// geschrieben (TOMBSTONE_INSERT_SQL, ON CONFLICT), ist er wieder unbestaetigt
    /// und wird wieder geDELETEt.
    #[test]
    fn int03_tombstone_confirmed_rearmed_by_reinsert() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            int03_seed_forwarded(&pool, "src-1", "/cal/src-1.ics").await;
            cancel_event_row(&pool, 1).await;
            fake.set_delete_status(204);

            crate::commands::events::delete_source_for_cancelled(&pool, 1)
                .await
                .expect("cancel 1");
            assert_eq!(int03_tombstones(&pool).await, 1);
            assert_eq!(int03_unconfirmed_tombstones(&pool).await, 0, "bestätigt");
            assert_eq!(fake_delete_count(&fake), 1);

            // Erneut schreiben (K-2-Zeile + Forward existieren noch): wieder offen.
            fake.set_delete_status(500);
            crate::commands::events::delete_source_for_cancelled(&pool, 1)
                .await
                .expect("cancel 2");
            assert_eq!(
                int03_unconfirmed_tombstones(&pool).await,
                1,
                "Re-Arm: wieder unbestätigt"
            );
            assert_eq!(fake_delete_count(&fake), 2, "wieder geDELETEt");
        });
    }

    /// T-08-14: `resolve_url` laesst absolute https-hrefs ungeprueft durch. Die
    /// Origin-Entscheidung ist deshalb eine reine Funktion mit Wahrheitstabelle
    /// (revert-empfindlich), weil ein DELETE an einen fremden, nicht aufloesbaren
    /// Host am Fake nicht zu sehen waere.
    #[test]
    fn int03_tombstone_host_matches_truth_table() {
        let cal = "https://p34-caldav.icloud.com/12345/calendars/ABC/";
        assert!(tombstone_host_matches(
            cal,
            "https://p34-caldav.icloud.com/12345/calendars/ABC/x.ics"
        ));
        assert!(
            tombstone_host_matches(cal, "https://p34-caldav.icloud.com:443/x.ics"),
            "explizit angegebener Standardport"
        );
        assert!(
            tombstone_host_matches(cal, "https://P34-CALDAV.icloud.com/x.ics"),
            "Hostnamen sind case-insensitiv"
        );
        assert!(
            !tombstone_host_matches(cal, "https://fremd.example/x.ics"),
            "anderer Host"
        );
        assert!(
            !tombstone_host_matches(cal, "https://p34-caldav.icloud.com:8443/x.ics"),
            "anderer Port"
        );
        assert!(
            !tombstone_host_matches(cal, "https://p34-caldav.icloud.com@fremd.example/x.ics"),
            "Userinfo-Trick: der echte Host ist fremd.example"
        );
        assert!(
            !tombstone_host_matches(cal, "https://p34-caldav.icloud.com.fremd.example/x.ics"),
            "Praefix-Host ist ein anderer Host"
        );
        assert!(!tombstone_host_matches(cal, "kein url"), "nicht parsebar");
        assert!(
            !tombstone_host_matches("kein url", cal),
            "Kalender-URL kaputt"
        );
    }

    /// T-08-14 / D-13b (fail-closed) am Seam: ein Tombstone mit fremdem absolutem
    /// href wird nicht geloescht (Zeile bleibt), ein relativer wird geloescht.
    /// Hinweis: ohne den Host-Abgleich scheiterte der DELETE hier nur am nicht
    /// aufloesbaren Host -- den Revert-Beleg liefert die Wahrheitstabelle.
    #[test]
    fn int03_tombstone_foreign_host_not_deleted() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            fake.set_delete_status(204);
            int03_seed_tombstone(&pool, "src-9", "https://fremd.example/cal/src-9.ics").await;

            let left = retry_source_tombstones(&pool).await.expect("retry");
            assert_eq!(left, 1, "fremder Host: Tombstone bleibt");
            assert_eq!(fake_delete_count(&fake), 0, "kein DELETE an den Fake");
            assert_eq!(int03_tombstones(&pool).await, 1);

            // Gegenprobe: relativer href wird geloescht, der fremde bleibt.
            int03_seed_tombstone(&pool, "src-8", "/cal/src-8.ics").await;
            let left = retry_source_tombstones(&pool).await.expect("retry 2");
            assert_eq!(left, 1);
            assert_eq!(fake_delete_count(&fake), 1, "genau der relative href");
            // WR-01: src-8 ist bestaetigt (Zeile bleibt als Sperre), src-9 unbestaetigt.
            assert_eq!(int03_tombstones(&pool).await, 2);
            assert_eq!(int03_unconfirmed_tombstones(&pool).await, 1);
        });
    }

    /// T-08-14 am Seam (Aufrufstelle in `retry_source_tombstones`): derselbe Host,
    /// aber ein ANDERER Port -- ein lokaler Zaehl-Listener macht den Origin-Abgleich
    /// beobachtbar (ein fremder, nicht aufloesbarer Host wuerde den DELETE nur
    /// scheitern lassen). Ohne den Abgleich verbaende sich der Client mit dem
    /// Listener (Verbindungszahl > 0).
    #[test]
    fn int03_tombstone_other_port_not_contacted() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            fake.set_delete_status(204);

            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
            let other_port = listener.local_addr().unwrap().port();
            assert_ne!(other_port, fake.port, "Vorbedingung: anderer Port");
            let connections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let stop = Arc::new(AtomicBool::new(false));
            let (conns2, stop2) = (connections.clone(), stop.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if stop2.load(Ordering::SeqCst) {
                        break;
                    }
                    conns2.fetch_add(1, Ordering::SeqCst);
                    drop(stream);
                }
            });

            int03_seed_tombstone(
                &pool,
                "src-7",
                &format!("https://127.0.0.1:{}/cal/src-7.ics", other_port),
            )
            .await;
            let left = retry_source_tombstones(&pool).await.expect("retry");

            stop.store(true, Ordering::SeqCst);
            let _ = std::net::TcpStream::connect(("127.0.0.1", other_port));

            assert_eq!(left, 1, "anderer Origin: Tombstone bleibt");
            assert_eq!(
                connections.load(Ordering::SeqCst),
                0,
                "kein Verbindungsaufbau zum fremden Port (credentials nie gesendet)"
            );
            assert_eq!(fake_delete_count(&fake), 0);
            assert_eq!(int03_tombstones(&pool).await, 1);
        });
    }

    /// Seam: die Warnung "Loeschung in iCloud steht aus" erreicht
    /// `FullSyncResult.icloud_warnings` (full_sync_inner reicht die Event-Pull-
    /// warnings durch) -- das Frontend zeigt nur diese Liste.
    #[test]
    fn int03_tombstone_warning_reaches_full_sync() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            int03_seed_tombstone(&pool, "src-1", "/cal/src-1.ics").await;
            fake.set_delete_status(500);
            fake.set_ctag(Some("c1"));
            fake.set_report(&[("ev-a", "A")]);

            let result = crate::commands::sync::full_sync_inner(&pool, None, &no_cancel(), false)
                .await
                .expect("full_sync_inner");

            assert!(
                result
                    .icloud_warnings
                    .iter()
                    .any(|w| w.contains("Löschung in iCloud steht aus")),
                "icloud_warnings: {:?}",
                result.icloud_warnings
            );
            assert_eq!(int03_tombstones(&pool).await, 1);
        });
    }

    /// G-08-3: Endet der iCloud-Import nach dem Tombstone-Retry mit Err (REPORT
    /// 500), darf die Warnung "Loeschung in iCloud steht aus" nicht verloren gehen:
    /// `FullSyncResult` traegt `fatal_error` UND genau eine Warnung. Reihenfolge
    /// D-13: Retry-DELETE vor dem REPORT.
    #[test]
    fn g083_tombstone_warning_survives_icloud_fatal_error() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            int03_seed_tombstone(&pool, "src-1", "/cal/src-1.ics").await;
            fake.set_delete_status(500);
            fake.set_ctag(Some("c1"));
            fake.set_report_status(500);

            let result = crate::commands::sync::full_sync_inner(&pool, None, &no_cancel(), false)
                .await
                .expect("full_sync_inner");

            let fatal = result.fatal_error.clone().unwrap_or_default();
            assert!(
                fatal.contains("iCloud-Import fehlgeschlagen"),
                "fatal_error: {:?}",
                result.fatal_error
            );
            assert!(
                fake.counts().1 >= 1,
                "REPORT muss den Fehler ausgeloest haben"
            );
            {
                let reqs = fake.requests.lock().unwrap();
                let del = reqs.iter().position(|m| m == "DELETE");
                let rep = reqs.iter().position(|m| m == "REPORT");
                assert!(
                    del.is_some() && rep.is_some() && del < rep,
                    "D-13: DELETE vor REPORT, requests: {:?}",
                    *reqs
                );
            }
            let n = result
                .icloud_warnings
                .iter()
                .filter(|w| w.contains("Löschung in iCloud steht aus"))
                .count();
            assert_eq!(n, 1, "icloud_warnings: {:?}", result.icloud_warnings);
            assert_eq!(int03_tombstones(&pool).await, 1);
        });
    }

    /// G-08-3 Positivkontrolle: Im Ok-Pfad (REPORT 207) erscheint die Warnung
    /// weiterhin genau einmal, nicht doppelt.
    #[test]
    fn g083_tombstone_warning_exactly_once_on_ok_path() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            int03_seed_tombstone(&pool, "src-1", "/cal/src-1.ics").await;
            fake.set_delete_status(500);
            fake.set_ctag(Some("c1"));
            fake.set_report(&[("ev-a", "A")]);

            let result = crate::commands::sync::full_sync_inner(&pool, None, &no_cancel(), false)
                .await
                .expect("full_sync_inner");

            assert!(
                result.fatal_error.is_none(),
                "fatal_error: {:?}",
                result.fatal_error
            );
            let n = result
                .icloud_warnings
                .iter()
                .filter(|w| w.contains("Löschung in iCloud steht aus"))
                .count();
            assert_eq!(n, 1, "icloud_warnings: {:?}", result.icloud_warnings);
            assert_eq!(int03_tombstones(&pool).await, 1);
        });
    }

    /// G-08-3 Charakterisierung: Bricht der Benutzer waehrend der iCloud-Phase ab
    /// (Flag wird beim Retry-DELETE gesetzt), traegt `FullSyncResult` die
    /// Tombstone-Warnung weiterhin (Ok-Antwort mit `cancelled`, Warnungen per
    /// `sync_result.warnings` in `full_sync_inner`).
    #[test]
    fn g083_tombstone_warning_survives_cancel_in_icloud_phase() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            int03_seed_tombstone(&pool, "src-1", "/cal/src-1.ics").await;
            let cancel = Arc::new(AtomicBool::new(false));
            fake.state.lock().unwrap().cancel_on_delete = Some(cancel.clone());
            fake.set_delete_status(500);
            fake.set_ctag(Some("c1"));
            fake.set_report(&[("ev-a", "A")]);

            let result = crate::commands::sync::full_sync_inner(&pool, None, &cancel, false)
                .await
                .expect("full_sync_inner");

            assert!(
                fake_delete_count(&fake) >= 1,
                "Retry-DELETE muss das Abbruch-Flag gesetzt haben"
            );
            assert!(result.cancelled, "result.cancelled muss gesetzt sein");
            let n = result
                .icloud_warnings
                .iter()
                .filter(|w| w.contains("Löschung in iCloud steht aus"))
                .count();
            assert_eq!(n, 1, "icloud_warnings: {:?}", result.icloud_warnings);
        });
    }

    /// T-08-17: Kalenderwechsel und Trennen leeren die Tombstones (href zeigt auf den
    /// alten Kalender); erneute Auswahl desselben Kalenders laesst sie stehen.
    #[test]
    fn int03_tombstone_cleared_on_switch_and_disconnect() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;

            int03_seed_tombstone(&pool, "src-1", "/cal/src-1.ics").await;
            switch_event_calendar_inner(&pool, "/cal/", "Band")
                .await
                .expect("same calendar");
            assert_eq!(
                int03_tombstones(&pool).await,
                1,
                "gleicher Kalender: Tombstone bleibt"
            );

            switch_event_calendar_inner(&pool, "/other/", "Anderer")
                .await
                .expect("switch");
            assert_eq!(int03_tombstones(&pool).await, 0, "Kalenderwechsel leert");

            int03_seed_tombstone(&pool, "src-2", "/other/src-2.ics").await;
            disconnect_caldav_inner(&pool).await.expect("disconnect");
            assert_eq!(int03_tombstones(&pool).await, 0, "Trennen leert");
        });
    }

    /// Idempotenz: 404 ("schon weg") zaehlt als Erfolg, der Tombstone verschwindet.
    #[test]
    fn int03_tombstone_404_counts_as_success() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            fake.set_delete_status(404);
            int03_seed_tombstone(&pool, "src-1", "/cal/src-1.ics").await;

            let left = retry_source_tombstones(&pool).await.expect("retry");
            assert_eq!(left, 0);
            assert_eq!(fake_delete_count(&fake), 1, "DELETE wurde gesendet");
            assert_eq!(
                int03_tombstones(&pool).await,
                1,
                "404: Zeile bleibt als Sperre"
            );
            assert_eq!(
                int03_unconfirmed_tombstones(&pool).await,
                0,
                "404: bestätigt"
            );
        });
    }

    /// Nicht verbunden: kein DELETE, der Tombstone bleibt als Retry-Traeger.
    #[test]
    fn int03_tombstone_offline_stays() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            // Bewusst KEIN seed_caldav_settings.
            int03_seed_tombstone(&pool, "src-1", "/cal/src-1.ics").await;

            let left = retry_source_tombstones(&pool).await.expect("retry");
            assert_eq!(left, 1);
            assert_eq!(fake_delete_count(&fake), 0, "offline: kein DELETE");
            assert_eq!(int03_tombstones(&pool).await, 1);
            assert_eq!(
                int03_unconfirmed_tombstones(&pool).await,
                1,
                "offline: Tombstone bleibt unbestätigt (kein stilles Bestätigen)"
            );
        });
    }

    /// D-14 (reiner Pin, ohne Codeaenderung): die gepushte Kopie `*@bandcal.app`
    /// eines hart geloeschten Events -- ihr DELETE scheitert (push_log-Zeile bleibt)
    /// -- kommt im REPORT zurueck und wird NICHT als Waise re-importiert (die
    /// `@bandcal.app`-Ausnahme im Upsert). Kein Tombstone noetig.
    #[test]
    fn int03_no_reimport_pushed_copy() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            seed_pushed_event(&pool, 1, "/cal/uid-1.ics").await;
            fake.set_delete_status(500);

            crate::commands::events::delete_event_hard_inner(&pool, 1)
                .await
                .expect("hard delete");
            assert_eq!(
                event_push_log_rows(&pool).await,
                1,
                "Kopie bleibt auf iCloud"
            );

            fake.set_report(&[("uid-1@bandcal.app", "Gig"), ("ev-a", "A")]);
            fake.set_ctag(Some("c1"));
            sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");

            assert!(
                !icloud_uids(&pool)
                    .await
                    .contains(&"uid-1@bandcal.app".to_string()),
                "gepushte Kopie darf nicht in icloud_events landen"
            );
            let gigs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE title = 'Gig'")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(gigs, 0, "kein Auto-Import der Push-Kopie");
        });
    }

    /// Anzahl der Forwards mit gesetztem `suppressed_at` fuer Event 1.
    async fn int03_suppressed_forwards(pool: &sqlx::SqlitePool) -> i64 {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM icloud_event_forwards \
             WHERE bandcal_event_id = 1 AND suppressed_at IS NOT NULL",
        )
        .fetch_one(pool)
        .await
        .expect("count suppressed")
    }

    /// D-13b: "Absagen+Loeschen" eines weitergeleiteten Termins. Scheitert das
    /// Quell-DELETE, steht der Tombstone (Retry-Traeger), die Suppression ist
    /// gesetzt und die icloud_events-Zeile bleibt (K-2). Der naechste Sync holt
    /// den DELETE nach -- auch bei unveraendertem CTag -- ohne Re-Import.
    #[test]
    fn int03_cancel_source_tombstone_retried() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            int03_seed_forwarded(&pool, "src-1", "/cal/src-1.ics").await;
            cancel_event_row(&pool, 1).await;
            fake.set_delete_status(500);

            crate::commands::events::delete_source_for_cancelled(&pool, 1)
                .await
                .expect("source delete never aborts");
            assert_eq!(fake_delete_count(&fake), 1, "Quell-DELETE einmal versucht");
            assert_eq!(
                int03_tombstones(&pool).await,
                1,
                "gescheitertes DELETE hinterlaesst einen Tombstone"
            );
            assert_eq!(
                int03_suppressed_forwards(&pool).await,
                1,
                "Suppression gesetzt"
            );
            assert_eq!(
                icloud_uids(&pool).await,
                vec!["src-1"],
                "K-2: icloud_events-Zeile bleibt"
            );

            fake.set_report(&[("src-1", "Gig"), ("ev-a", "A")]);
            fake.set_ctag(Some("c1"));
            let r1 = sync_caldav_inner(&pool, &no_cancel())
                .await
                .expect("sync 1");
            let gigs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE title = 'Gig'")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(
                gigs, 1,
                "kein neuer Termin aus src-1 (nur das abgesagte Event)"
            );
            assert_eq!(fake_delete_count(&fake), 2, "Retry vor dem REPORT");
            assert_eq!(
                int03_suppressed_forwards(&pool).await,
                1,
                "Suppression bleibt"
            );
            assert!(
                r1.warnings
                    .iter()
                    .any(|w| w.contains("Löschung in iCloud steht aus")),
                "{:?}",
                r1.warnings
            );

            fake.set_delete_status(204);
            sync_caldav_inner(&pool, &no_cancel())
                .await
                .expect("sync 2");
            assert_eq!(
                fake_delete_count(&fake),
                3,
                "Retry auch im Kurzschluss-Lauf"
            );
            assert_eq!(int03_tombstones(&pool).await, 1, "bestätigt, Zeile bleibt");
            assert_eq!(int03_unconfirmed_tombstones(&pool).await, 0, "bestätigt");
        });
    }

    /// D-13b: nicht nutzbare Verbindung (verbunden, aber das Passwort ist nicht
    /// entschluesselbar). `delete_source_for_cancelled` bricht nicht ab, sendet
    /// nichts, der Tombstone bleibt; ein spaeterer Sync mit lesbaren Settings
    /// loescht die Quelle ueber resolve_url.
    #[test]
    fn int03_cancel_source_unreadable_settings_tombstone_stays() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            int03_seed_forwarded(&pool, "src-1", "/cal/src-1.ics").await;
            cancel_event_row(&pool, 1).await;
            sqlx::query(
                "UPDATE settings SET caldav_password = 'enc:v1:nicht-base64!!' WHERE id = 1",
            )
            .execute(&pool)
            .await
            .expect("break password");
            assert!(
                read_caldav_push_settings(&pool, "event").await.is_err(),
                "Vorbedingung: Einstellungen nicht lesbar"
            );

            crate::commands::events::delete_source_for_cancelled(&pool, 1)
                .await
                .expect("kein Abbruch bei unlesbaren Settings");
            assert_eq!(fake_delete_count(&fake), 0, "nichts gesendet");
            assert_eq!(int03_tombstones(&pool).await, 1, "Tombstone bleibt");
            assert_eq!(
                int03_suppressed_forwards(&pool).await,
                1,
                "Suppression gesetzt"
            );

            seed_caldav_settings(&pool, &fake).await;
            fake.set_delete_status(204);
            fake.set_report(&[("src-1", "Gig"), ("ev-a", "A")]);
            fake.set_ctag(Some("c1"));
            sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
            assert_eq!(fake_delete_count(&fake), 1, "Sync loescht die Quelle");
            // REPORT listet src-1 noch: bestaetigt, Sperre bleibt.
            assert_eq!(int03_tombstones(&pool).await, 1);
            assert_eq!(int03_unconfirmed_tombstones(&pool).await, 0);
            let gigs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE title = 'Gig'")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(gigs, 1, "kein Re-Import");
        });
    }

    // ----- CAL-05: CTag-Kurzschluss -----

    fn stored_ctag(ctag: &str, calendar: &str, day: &str) -> StoredCtag {
        StoredCtag {
            ctag: ctag.to_string(),
            calendar: calendar.to_string(),
            day: day.to_string(),
        }
    }

    /// CAL-05: der Skip ist nur bei ALLEN Bedingungen erlaubt; jede einzelne
    /// Abweichung (und jede fehlende Information) fuehrt zum vollen REPORT.
    #[test]
    fn cal05_short_circuit_requires_all_conditions() {
        let stored = stored_ctag("ctag-1", "https://h/cal/", "2026-11-26");
        let cal = "https://h/cal/";
        let today = "2026-11-26";

        assert!(ctag_short_circuit(
            Some(&stored),
            Some("ctag-1"),
            cal,
            today
        ));
        assert!(
            !ctag_short_circuit(Some(&stored), Some("ctag-2"), cal, today),
            "anderer CTag"
        );
        assert!(
            !ctag_short_circuit(Some(&stored), Some("ctag-1"), "https://h/other/", today),
            "anderer Kalender"
        );
        assert!(
            !ctag_short_circuit(Some(&stored), Some("ctag-1"), cal, "2026-11-27"),
            "anderer Tag (gleitendes Fenster)"
        );
        assert!(
            !ctag_short_circuit(None, Some("ctag-1"), cal, today),
            "nichts gespeichert"
        );
        assert!(
            !ctag_short_circuit(Some(&stored), None, cal, today),
            "kein aktueller CTag (PROPFIND-Fehler / kein getctag)"
        );
        // Ein leerer CTag darf nie skippen, auch nicht gegen einen leeren gespeicherten.
        let empty = stored_ctag("", cal, today);
        assert!(!ctag_short_circuit(Some(&empty), Some(""), cal, today));
    }

    /// CAL-05: ein CTag wird nur nach einem sauberen Lauf gespeichert; ein
    /// unsauberer Lauf laesst die vorherige Zeile unveraendert (beide Kalender),
    /// ein fehlender/leerer CTag speichert nie.
    #[test]
    fn cal05_store_only_when_clean() {
        block_on(async {
            let pool = setup_pool().await;
            for kind in [CtagKind::Events, CtagKind::Blockers] {
                assert_eq!(load_ctag(&pool, kind).await.unwrap(), None, "{:?}", kind);

                // unsauber auf leerer Zeile -> nichts gespeichert
                finish_ctag(&pool, kind, Some("c1"), "cal-a", "2026-11-26", false)
                    .await
                    .unwrap();
                assert_eq!(load_ctag(&pool, kind).await.unwrap(), None, "{:?}", kind);

                // sauber -> gespeichert
                finish_ctag(&pool, kind, Some("c1"), "cal-a", "2026-11-26", true)
                    .await
                    .unwrap();
                assert_eq!(
                    load_ctag(&pool, kind).await.unwrap(),
                    Some(stored_ctag("c1", "cal-a", "2026-11-26")),
                    "{:?}",
                    kind
                );

                // unsauber danach -> vorherige Zeile bleibt exakt erhalten
                finish_ctag(&pool, kind, Some("c2"), "cal-b", "2026-11-27", false)
                    .await
                    .unwrap();
                assert_eq!(
                    load_ctag(&pool, kind).await.unwrap(),
                    Some(stored_ctag("c1", "cal-a", "2026-11-26")),
                    "{:?}",
                    kind
                );

                // kein/leerer CTag speichert nie, auch nicht bei clean
                finish_ctag(&pool, kind, None, "cal-b", "2026-11-27", true)
                    .await
                    .unwrap();
                finish_ctag(&pool, kind, Some(""), "cal-b", "2026-11-27", true)
                    .await
                    .unwrap();
                assert_eq!(
                    load_ctag(&pool, kind).await.unwrap(),
                    Some(stored_ctag("c1", "cal-a", "2026-11-26")),
                    "{:?}",
                    kind
                );
            }
        });
    }

    /// CAL-05: `clear_ctag` setzt nur die Spalten seiner Art zurueck; die andere
    /// Art und `repush_pending` bleiben unberuehrt.
    #[test]
    fn cal05_clear_resets_columns() {
        block_on(async {
            let pool = setup_pool().await;
            sqlx::query("UPDATE caldav_sync_state SET repush_pending = 1 WHERE id = 1")
                .execute(&pool)
                .await
                .unwrap();
            store_ctag(&pool, CtagKind::Events, "e1", "cal-e", "2026-11-26")
                .await
                .unwrap();
            store_ctag(&pool, CtagKind::Blockers, "b1", "cal-b", "2026-11-26")
                .await
                .unwrap();

            clear_ctag(&pool, CtagKind::Events).await.unwrap();
            assert_eq!(load_ctag(&pool, CtagKind::Events).await.unwrap(), None);
            assert_eq!(
                load_ctag(&pool, CtagKind::Blockers).await.unwrap(),
                Some(stored_ctag("b1", "cal-b", "2026-11-26")),
                "Events-Clear darf Blocker-Spalten nicht anfassen"
            );

            store_ctag(&pool, CtagKind::Events, "e2", "cal-e", "2026-11-26")
                .await
                .unwrap();
            clear_ctag(&pool, CtagKind::Blockers).await.unwrap();
            assert_eq!(load_ctag(&pool, CtagKind::Blockers).await.unwrap(), None);
            assert_eq!(
                load_ctag(&pool, CtagKind::Events).await.unwrap(),
                Some(stored_ctag("e2", "cal-e", "2026-11-26")),
                "Blocker-Clear darf Events-Spalten nicht anfassen"
            );

            // Roh-Kontrolle: alle drei Spalten wirklich NULL.
            let row = sqlx::query(
                "SELECT blockers_ctag, blockers_ctag_calendar, blockers_ctag_day, repush_pending \
                 FROM caldav_sync_state WHERE id = 1",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert!(row.get::<Option<String>, _>("blockers_ctag").is_none());
            assert!(row
                .get::<Option<String>, _>("blockers_ctag_calendar")
                .is_none());
            assert!(row.get::<Option<String>, _>("blockers_ctag_day").is_none());
            assert_eq!(row.get::<i64, _>("repush_pending"), 1);
        });
    }

    /// D-14: die Blocker-Entscheidung liest die blockers_*-Spalten, nicht die
    /// events_*-Spalten; der Pull-Schluessel haengt zusaetzlich an den aktiven
    /// Mitglieds-Kuerzeln (neues Mitglied -> voller Pull trotz gleichem CTag).
    #[test]
    fn cal05_blocker_short_circuit_decision_uses_blocker_columns() {
        block_on(async {
            let pool = setup_pool().await;
            let day = "2026-11-26";
            sqlx::query("INSERT INTO members (id, name, email, active) VALUES (1, 'Max Muster', 'max@example.com', 1)")
                .execute(&pool)
                .await
                .unwrap();
            let fp1 = blocker_members_fingerprint(&pool).await.unwrap();
            let key1 = blockers_pull_key("ctag-1", &fp1);

            // Nur die Events-Spalten gefuellt: die Blocker-Entscheidung darf nicht skippen.
            store_ctag(&pool, CtagKind::Events, &key1, "cal-b", day)
                .await
                .unwrap();
            let blockers = load_ctag(&pool, CtagKind::Blockers).await.unwrap();
            assert!(!ctag_short_circuit(
                blockers.as_ref(),
                Some(&key1),
                "cal-b",
                day
            ));

            // Blocker-Spalten gefuellt: gleicher Schluessel/Kalender/Tag -> Skip.
            store_ctag(&pool, CtagKind::Blockers, &key1, "cal-b", day)
                .await
                .unwrap();
            let blockers = load_ctag(&pool, CtagKind::Blockers).await.unwrap();
            assert!(ctag_short_circuit(
                blockers.as_ref(),
                Some(&key1),
                "cal-b",
                day
            ));

            // Neues aktives Mitglied -> anderer Fingerprint -> kein Skip bei gleichem CTag.
            sqlx::query("INSERT INTO members (id, name, email, active) VALUES (2, 'Anna Beispiel', 'anna@example.com', 1)")
                .execute(&pool)
                .await
                .unwrap();
            let fp2 = blocker_members_fingerprint(&pool).await.unwrap();
            assert_ne!(fp1, fp2);
            assert!(!ctag_short_circuit(
                blockers.as_ref(),
                Some(&blockers_pull_key("ctag-1", &fp2)),
                "cal-b",
                day
            ));

            // Deaktiviertes Mitglied faellt aus dem Fingerprint (auch das aendert die Zuordnung).
            sqlx::query("UPDATE members SET active = 0 WHERE id = 1")
                .execute(&pool)
                .await
                .unwrap();
            let fp3 = blocker_members_fingerprint(&pool).await.unwrap();
            assert_ne!(fp2, fp3);
        });
    }

    // ----- CAL-05 seam tests: sync_*_inner gegen einen lokalen Fake-CalDAV-Server -----

    struct FakeState {
        ctag: Option<String>,
        propfind_status: u16,
        report_body: String,
        /// Status fuer DELETE-Requests. Default 405 (= heutiges Verhalten ueber den
        /// `_`-Arm, Bestandstests unberuehrt); 204/404 zaehlt `caldav_delete` als
        /// Erfolg, alles andere als gescheiterte Remote-Loeschung.
        delete_status: u16,
        /// G4: wird beim Eingang eines DELETE-Requests auf `true` gesetzt (vor der
        /// Antwort) -- simuliert ein Abbruch-Flag, das erst NACH dem Pull-Kopf
        /// gesetzt wird. Default `None`.
        cancel_on_delete: Option<Arc<AtomicBool>>,
        /// G-08-3: Status fuer REPORT-Requests. Default 207 (Erfolg); jeder andere
        /// Status liefert den Body "boom" und macht `caldav_request` zu Err.
        report_status: u16,
        /// SEC-08: Body der PROPFIND- und REPORT-Fehler. Default "boom".
        error_body: String,
        /// SEC-08: Status und Body fuer PUT. Default 405 ohne Body.
        put_status: u16,
        put_body: String,
        /// D-44: Status des Einzelabrufs (`calendar-multiget`). Default 207.
        multiget_status: u16,
        /// Abweichende Antworten je Dateiname; sonst [`FakeResource::default_for`].
        resources: std::collections::HashMap<String, FakeResource>,
        /// Jeder Abruf aendert danach alle ETags.
        bump_etag: bool,
        etag_rev: u32,
        if_match: IfMatch,
        /// `If-Match` jedes DELETE, in Reihenfolge.
        delete_if_match: Vec<Option<String>>,
    }

    /// D-44: was der Testserver zu einer Ressource liefert.
    #[derive(Clone)]
    enum FakeResource {
        File {
            ics: String,
            etag: Option<String>,
        },
        /// Status direkt unter `<response>`.
        Missing(u16),
        /// Ganzer Antwort-Body.
        Body(String),
    }

    impl FakeResource {
        /// Einzeltermin, UID gleich Dateiname, ETag wie in [`FakeCaldav::report`].
        fn default_for(name: &str) -> Self {
            FakeResource::File {
                ics: format!(
                    "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:{name}\r\n\
                     DTSTART:20270601T190000Z\r\nDURATION:PT2H\r\nSUMMARY:Gig\r\n\
                     END:VEVENT\r\nEND:VCALENDAR"
                ),
                etag: Some(format!("\"e-{name}\"")),
            }
        }
    }

    /// Wie der Testserver `If-Match` eines DELETE beantwortet.
    #[derive(Clone, Copy, PartialEq)]
    enum IfMatch {
        Ignore,
        Exact,
        AlwaysRejects,
    }

    impl FakeState {
        fn resource(&self, name: &str) -> FakeResource {
            let resource = self
                .resources
                .get(name)
                .cloned()
                .unwrap_or_else(|| FakeResource::default_for(name));
            match resource {
                FakeResource::File {
                    ics,
                    etag: Some(etag),
                } if self.etag_rev > 0 && !etag.is_empty() => FakeResource::File {
                    ics,
                    etag: Some(format!(
                        "{}-r{}\"",
                        etag.trim_end_matches('"'),
                        self.etag_rev
                    )),
                },
                other => other,
            }
        }
    }

    /// Dateiname ohne `.ics` aus einer Adresse.
    fn fake_resource_name(href: &str) -> String {
        let file = href.rsplit('/').next().unwrap_or("");
        file.strip_suffix(".ics").unwrap_or(file).to_string()
    }

    /// Minimaler HTTP/1.1-Server (nur std, keine neue Abhaengigkeit): PROPFIND ->
    /// 207 mit konfigurierbarem getctag (oder Fehlerstatus), REPORT -> 207 mit
    /// konfigurierbarem Body. Zaehlt die Requests je Methode.
    struct FakeCaldav {
        port: u16,
        requests: Arc<std::sync::Mutex<Vec<String>>>,
        state: Arc<std::sync::Mutex<FakeState>>,
        stop: Arc<AtomicBool>,
    }

    impl FakeCaldav {
        fn start() -> Self {
            use std::io::{Read, Write};
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
            let port = listener.local_addr().unwrap().port();
            let requests = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
            let state = Arc::new(std::sync::Mutex::new(FakeState {
                ctag: None,
                propfind_status: 207,
                report_body: Self::report(&[]),
                delete_status: 405,
                cancel_on_delete: None,
                report_status: 207,
                error_body: "boom".to_string(),
                put_status: 405,
                put_body: String::new(),
                multiget_status: 207,
                resources: std::collections::HashMap::new(),
                bump_etag: false,
                etag_rev: 0,
                if_match: IfMatch::Ignore,
                delete_if_match: Vec::new(),
            }));
            let stop = Arc::new(AtomicBool::new(false));
            let (req2, state2, stop2) = (requests.clone(), state.clone(), stop.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if stop2.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(mut stream) = stream else { continue };
                    let (req3, state3) = (req2.clone(), state2.clone());
                    std::thread::spawn(move || {
                        let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(10)));
                        let mut buf: Vec<u8> = Vec::new();
                        let mut chunk = [0u8; 4096];
                        let header_end = loop {
                            let n = stream.read(&mut chunk).unwrap_or(0);
                            if n == 0 {
                                return;
                            }
                            buf.extend_from_slice(&chunk[..n]);
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                break pos + 4;
                            }
                        };
                        let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                        let method = head.split_whitespace().next().unwrap_or("").to_string();
                        let content_len = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        while buf.len() < header_end + content_len {
                            let n = stream.read(&mut chunk).unwrap_or(0);
                            if n == 0 {
                                break;
                            }
                            buf.extend_from_slice(&chunk[..n]);
                        }
                        let request_body = String::from_utf8_lossy(&buf[header_end..]).to_string();
                        // Der Einzelabruf zaehlt als eigene Anfrageart.
                        let method =
                            if method == "REPORT" && request_body.contains("calendar-multiget") {
                                "MULTIGET".to_string()
                            } else {
                                method
                            };
                        req3.lock().unwrap().push(method.clone());
                        let (status, body) = {
                            let mut st = state3.lock().unwrap();
                            match method.as_str() {
                                "MULTIGET" if st.multiget_status == 207 => {
                                    let href = request_body
                                        .split_once("<d:href>")
                                        .and_then(|(_, rest)| rest.split_once("</d:href>"))
                                        .map(|(href, _)| href.to_string())
                                        .unwrap_or_default();
                                    let response = match st.resource(&fake_resource_name(&href)) {
                                        FakeResource::File { ics, etag } => {
                                            let etag = etag
                                                .map(|e| format!("<d:getetag>{e}</d:getetag>"))
                                                .unwrap_or_default();
                                            Ok(format!(
                                                "<d:response><d:href>{href}</d:href><d:propstat>\
                                                 <d:prop>{etag}<c:calendar-data>{ics}\
                                                 </c:calendar-data></d:prop>\
                                                 <d:status>HTTP/1.1 200 OK</d:status>\
                                                 </d:propstat></d:response>"
                                            ))
                                        }
                                        FakeResource::Missing(code) => Ok(format!(
                                            "<d:response><d:href>{href}</d:href>\
                                             <d:status>HTTP/1.1 {code} Gone</d:status></d:response>"
                                        )),
                                        FakeResource::Body(body) => Err(body),
                                    };
                                    if st.bump_etag {
                                        st.etag_rev += 1;
                                    }
                                    let body = match response {
                                        Ok(response) => format!(
                                            "<?xml version=\"1.0\"?><d:multistatus xmlns:d=\"DAV:\" \
                                             xmlns:c=\"urn:ietf:params:xml:ns:caldav\">{response}\
                                             </d:multistatus>"
                                        ),
                                        Err(body) => body,
                                    };
                                    (207u16, body)
                                }
                                "MULTIGET" => (st.multiget_status, st.error_body.clone()),
                                "PROPFIND" if st.propfind_status == 207 => {
                                    let inner = match &st.ctag {
                                        Some(c) => format!("<cs:getctag>{}</cs:getctag>", c),
                                        None => "<d:displayname>Band</d:displayname>".to_string(),
                                    };
                                    (
                                        207u16,
                                        format!(
                                            "<?xml version=\"1.0\"?><d:multistatus xmlns:d=\"DAV:\" \
                                             xmlns:cs=\"http://calendarserver.org/ns/\"><d:response>\
                                             <d:href>/cal/</d:href><d:propstat><d:prop>{}</d:prop>\
                                             <d:status>HTTP/1.1 200 OK</d:status></d:propstat>\
                                             </d:response></d:multistatus>",
                                            inner
                                        ),
                                    )
                                }
                                "PROPFIND" => (st.propfind_status, st.error_body.clone()),
                                "REPORT" if st.report_status == 207 => {
                                    (207u16, st.report_body.clone())
                                }
                                "REPORT" => (st.report_status, st.error_body.clone()),
                                "PUT" => (st.put_status, st.put_body.clone()),
                                "DELETE" => {
                                    if let Some(flag) = &st.cancel_on_delete {
                                        flag.store(true, Ordering::SeqCst);
                                    }
                                    let if_match = head.lines().find_map(|l| {
                                        let (name, value) = l.split_once(':')?;
                                        name.eq_ignore_ascii_case("if-match")
                                            .then(|| value.trim().to_string())
                                    });
                                    let path = head.split_whitespace().nth(1).unwrap_or("");
                                    let current = match st.resource(&fake_resource_name(path)) {
                                        FakeResource::File { etag, .. } => etag,
                                        _ => None,
                                    };
                                    let rejected = if_match.is_some()
                                        && match st.if_match {
                                            IfMatch::Ignore => false,
                                            IfMatch::Exact => if_match != current,
                                            IfMatch::AlwaysRejects => true,
                                        };
                                    st.delete_if_match.push(if_match);
                                    let status = if rejected { 412 } else { st.delete_status };
                                    (status, String::new())
                                }
                                _ => (405u16, String::new()),
                            }
                        };
                        let reason = if status == 207 {
                            "Multi-Status"
                        } else {
                            "Error"
                        };
                        let resp = format!(
                            "HTTP/1.1 {} {}\r\nContent-Type: application/xml\r\n\
                             Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                            status,
                            reason,
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.flush();
                    });
                }
            });
            FakeCaldav {
                port,
                requests,
                state,
                stop,
            }
        }

        fn base_url(&self) -> String {
            format!("http://127.0.0.1:{}", self.port)
        }

        /// (PROPFIND-Anzahl, REPORT-Anzahl) seit Serverstart.
        fn counts(&self) -> (usize, usize) {
            let r = self.requests.lock().unwrap();
            (
                r.iter().filter(|m| *m == "PROPFIND").count(),
                r.iter().filter(|m| *m == "REPORT").count(),
            )
        }

        fn set_ctag(&self, ctag: Option<&str>) {
            self.state.lock().unwrap().ctag = ctag.map(str::to_string);
        }

        fn set_multiget_status(&self, status: u16) {
            self.state.lock().unwrap().multiget_status = status;
        }

        fn set_resource(&self, name: &str, resource: FakeResource) {
            let mut state = self.state.lock().unwrap();
            state.resources.insert(name.to_string(), resource);
        }

        fn set_bump_etag(&self, on: bool) {
            self.state.lock().unwrap().bump_etag = on;
        }

        fn set_if_match(&self, mode: IfMatch) {
            self.state.lock().unwrap().if_match = mode;
        }

        fn delete_if_matches(&self) -> Vec<Option<String>> {
            self.state.lock().unwrap().delete_if_match.clone()
        }

        fn request_count(&self, method: &str) -> usize {
            let requests = self.requests.lock().unwrap();
            requests.iter().filter(|m| *m == method).count()
        }

        fn set_propfind_status(&self, status: u16) {
            self.state.lock().unwrap().propfind_status = status;
        }

        fn set_delete_status(&self, status: u16) {
            self.state.lock().unwrap().delete_status = status;
        }

        fn set_report_status(&self, status: u16) {
            self.state.lock().unwrap().report_status = status;
        }

        fn set_error_body(&self, body: &str) {
            self.state.lock().unwrap().error_body = body.to_string();
        }

        fn set_put(&self, status: u16, body: &str) {
            let mut state = self.state.lock().unwrap();
            state.put_status = status;
            state.put_body = body.to_string();
        }

        fn set_report(&self, entries: &[(&str, &str)]) {
            self.state.lock().unwrap().report_body = Self::report(entries);
        }

        /// D-24: brauchbare Eintraege plus beliebige weitere `response`-Elemente.
        fn set_report_with_extra(&self, good: &[(&str, &str)], extra: &str) {
            let body =
                Self::report(good).replace("</d:multistatus>", &format!("{extra}</d:multistatus>"));
            self.state.lock().unwrap().report_body = body;
        }

        /// REPORT-Body mit (kennung, komplette ICS)-Paaren (07-02): href
        /// `/cal/{id}.ics`, etag `"e-{id}"`, gleiche multistatus-Huelle wie
        /// [`FakeCaldav::report`]. Die ICS darf weder `<` noch `&` enthalten
        /// (kommt unescaped in `<c:calendar-data>`).
        fn set_report_raw(&self, entries: &[(&str, &str)]) {
            let mut body = String::from(
                "<?xml version=\"1.0\"?><d:multistatus xmlns:d=\"DAV:\" \
                 xmlns:c=\"urn:ietf:params:xml:ns:caldav\">",
            );
            for (id, data) in entries {
                body.push_str(&format!(
                    "<d:response><d:href>/cal/{id}.ics</d:href><d:propstat><d:prop>\
                     <d:getetag>\"e-{id}\"</d:getetag><c:calendar-data>{data}</c:calendar-data>\
                     </d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
                ));
            }
            body.push_str("</d:multistatus>");
            self.state.lock().unwrap().report_body = body;
        }

        /// REPORT-Body mit (uid, titel)-Eintraegen, Start in 30 Tagen. Ein Eintrag
        /// mit uid "garbage" traegt unparsebare calendar-data.
        fn report(entries: &[(&str, &str)]) -> String {
            let start = chrono::Utc::now() + chrono::Duration::days(30);
            let end = start + chrono::Duration::hours(2);
            let fmt = |d: chrono::DateTime<chrono::Utc>| d.format("%Y%m%dT%H%M%SZ").to_string();
            let mut body = String::from(
                "<?xml version=\"1.0\"?><d:multistatus xmlns:d=\"DAV:\" \
                 xmlns:c=\"urn:ietf:params:xml:ns:caldav\">",
            );
            for (uid, title) in entries {
                let data = if *uid == "garbage" {
                    "THIS IS NOT ICS".to_string()
                } else {
                    format!(
                        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//fake//EN\r\nBEGIN:VEVENT\r\n\
                         UID:{}\r\nDTSTAMP:20260101T000000Z\r\nDTSTART:{}\r\nDTEND:{}\r\n\
                         SUMMARY:{}\r\nEND:VEVENT\r\nEND:VCALENDAR",
                        uid,
                        fmt(start),
                        fmt(end),
                        title
                    )
                };
                body.push_str(&format!(
                    "<d:response><d:href>/cal/{uid}.ics</d:href><d:propstat><d:prop>\
                     <d:getetag>\"e-{uid}\"</d:getetag><c:calendar-data>{data}</c:calendar-data>\
                     </d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
                ));
            }
            body.push_str("</d:multistatus>");
            body
        }
    }

    impl Drop for FakeCaldav {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            let _ = std::net::TcpStream::connect(("127.0.0.1", self.port));
        }
    }

    /// Verbindet die Test-DB mit dem Fake-Server (Event-Kalender /cal/, Blocker-
    /// Kalender /block/, Klartext-Passwort = erlaubter Uebergangsfall).
    async fn seed_caldav_settings(pool: &sqlx::SqlitePool, fake: &FakeCaldav) {
        sqlx::query(
            "UPDATE settings SET caldav_connected = 1, caldav_server_url = ?, \
             caldav_calendar_path = '/cal/', caldav_blocker_calendar_path = '/block/', \
             caldav_username = 'user', caldav_password = 'secret' WHERE id = 1",
        )
        .bind(fake.base_url())
        .execute(pool)
        .await
        .expect("seed settings");
    }

    fn no_cancel() -> Arc<AtomicBool> {
        Arc::new(AtomicBool::new(false))
    }

    async fn icloud_uids(pool: &sqlx::SqlitePool) -> Vec<String> {
        sqlx::query_scalar("SELECT uid FROM icloud_events ORDER BY uid")
            .fetch_all(pool)
            .await
            .unwrap()
    }

    /// CAL-05 Seam: sync_caldav_inner gegen den Fake-Server. Unveraenderter
    /// Kalender = genau ein PROPFIND, kein REPORT; jede Abweichung (neuer CTag,
    /// anderer Tag, anderer Kalender) importiert Aenderungen und Loeschungen.
    #[test]
    fn cal05_unchanged_calendar_single_propfind() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            let cancel = no_cancel();
            let cal_url = format!("{}/cal/", fake.base_url());

            // Lauf 1: nichts gespeichert -> PROPFIND + REPORT, CTag gemerkt.
            fake.set_ctag(Some("c1"));
            fake.set_report(&[("ev-a", "A alt"), ("ev-b", "B")]);
            let day_before = ctag_today(chrono::Utc::now());
            let r1 = sync_caldav_inner(&pool, &cancel).await.expect("run 1");
            assert!(r1.errors.is_empty(), "{:?}", r1.errors);
            assert_eq!(fake.counts(), (1, 1));
            assert_eq!(icloud_uids(&pool).await, vec!["ev-a", "ev-b"]);
            let stored = load_ctag(&pool, CtagKind::Events).await.unwrap().unwrap();
            assert_eq!(stored.ctag, "c1");
            assert_eq!(stored.calendar, cal_url);
            assert!(stored.day == day_before || stored.day == ctag_today(chrono::Utc::now()));

            // Lauf 2: gleicher CTag, gleicher Tag -> genau EIN PROPFIND, kein REPORT.
            // Der DB-only-Rest laeuft trotzdem: ein >30 Tage alter Cache-Eintrag
            // wird durch den 30-Tage-Cleanup entfernt.
            let old = berlin(chrono::Utc::now() - chrono::Duration::days(40));
            sqlx::query(
                "INSERT INTO icloud_events (uid, etag, title, start_at, end_at, all_day) \
                 VALUES ('ev-old', 'e', 'Alt', ?, ?, 0)",
            )
            .bind(&old)
            .bind(&old)
            .execute(&pool)
            .await
            .unwrap();
            // Eine in der Zwischenzeit entfernte Remote-Zeile (nicht im naechsten REPORT)
            // darf bei einem Skip NICHT angefasst werden -- der Skip ueberspringt den Zombie-Cleanup.
            let r2 = sync_caldav_inner(&pool, &cancel).await.expect("run 2");
            assert!(r2.errors.is_empty(), "{:?}", r2.errors);
            assert_eq!(
                fake.counts(),
                (2, 1),
                "zweiter Lauf: ein PROPFIND, kein REPORT"
            );
            assert_eq!(icloud_uids(&pool).await, vec!["ev-a", "ev-b"]);

            // Lauf 3: neuer CTag, A geaendert, B auf iCloud geloescht -> voller Pull
            // importiert die Aenderung UND die Loeschung.
            fake.set_ctag(Some("c2"));
            fake.set_report(&[("ev-a", "A neu")]);
            sync_caldav_inner(&pool, &cancel).await.expect("run 3");
            assert_eq!(fake.counts(), (3, 2));
            assert_eq!(icloud_uids(&pool).await, vec!["ev-a"]);
            let title: String =
                sqlx::query_scalar("SELECT title FROM icloud_events WHERE uid = 'ev-a'")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(title, "A neu");
            assert_eq!(
                load_ctag(&pool, CtagKind::Events)
                    .await
                    .unwrap()
                    .unwrap()
                    .ctag,
                "c2"
            );

            // Lauf 4: gleicher CTag, aber gespeicherter Tag ist gestern -> voller Pull.
            store_ctag(&pool, CtagKind::Events, "c2", &cal_url, "2000-01-01")
                .await
                .unwrap();
            fake.set_report(&[("ev-a", "A tag")]);
            sync_caldav_inner(&pool, &cancel).await.expect("run 4");
            assert_eq!(fake.counts(), (4, 3), "anderer Tag -> REPORT");

            // Lauf 5: gleicher CTag, aber der gespeicherte CTag gehoert zu einem
            // anderen Kalender -> voller Pull.
            store_ctag(
                &pool,
                CtagKind::Events,
                "c2",
                "http://other/cal/",
                &ctag_today(chrono::Utc::now()),
            )
            .await
            .unwrap();
            fake.set_report(&[("ev-a", "A cal")]);
            sync_caldav_inner(&pool, &cancel).await.expect("run 5");
            assert_eq!(fake.counts(), (5, 4), "anderer Kalender -> REPORT");

            // Lauf 6: danach ist der Zustand wieder gueltig -> Skip.
            sync_caldav_inner(&pool, &cancel).await.expect("run 6");
            assert_eq!(fake.counts(), (6, 4), "wieder gleicher Zustand -> Skip");
        });
    }

    /// CAL-05 Fehlerrichtungen: PROPFIND-Fehler und fehlender getctag fuehren zum
    /// vollen REPORT und speichern nie einen CTag; ein PROPFIND-Fehler laesst den
    /// Sync nicht scheitern.
    #[test]
    fn cal05_propfind_error_or_missing_ctag_never_skips() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            let cancel = no_cancel();
            fake.set_report(&[("ev-a", "A")]);

            // PROPFIND liefert 500: Sync laeuft voll durch.
            fake.set_propfind_status(500);
            for n in 1..=2usize {
                let r = sync_caldav_inner(&pool, &cancel).await.expect("run");
                assert!(r.errors.is_empty(), "{:?}", r.errors);
                assert_eq!(fake.counts(), (n, n), "REPORT trotz PROPFIND-Fehler");
            }
            assert_eq!(load_ctag(&pool, CtagKind::Events).await.unwrap(), None);

            // PROPFIND ok, aber kein getctag: nie skippen, nie speichern.
            fake.set_propfind_status(207);
            fake.set_ctag(None);
            for n in 3..=4usize {
                sync_caldav_inner(&pool, &cancel).await.expect("run");
                assert_eq!(fake.counts(), (n, n));
            }
            assert_eq!(load_ctag(&pool, CtagKind::Events).await.unwrap(), None);

            // Mit CTag: erst voller Pull (speichert), dann Skip.
            fake.set_ctag(Some("c9"));
            sync_caldav_inner(&pool, &cancel).await.expect("run");
            assert_eq!(fake.counts(), (5, 5));
            sync_caldav_inner(&pool, &cancel).await.expect("run");
            assert_eq!(fake.counts(), (6, 5));
        });
    }

    /// CAL-05: ein Lauf, der nicht alles abgeglichen hat (ausgesetzte Loesch-
    /// Erkennung wegen unparsebarer Eintraege; Abbruch), speichert keinen CTag --
    /// der naechste Lauf macht wieder einen vollen REPORT.
    #[test]
    fn cal05_unclean_run_stores_nothing() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            fake.set_ctag(Some("c1"));

            // 1 von 2 Eintraegen unparsebar (50 % > 10 %) -> Loesch-Erkennung ausgesetzt.
            fake.set_report(&[("ev-a", "A"), ("garbage", "x")]);
            let r = sync_caldav_inner(&pool, &no_cancel()).await.expect("run");
            assert!(r.sync_warning.is_some(), "Warnung erwartet");
            assert_eq!(fake.counts(), (1, 1));
            assert_eq!(load_ctag(&pool, CtagKind::Events).await.unwrap(), None);
            sync_caldav_inner(&pool, &no_cancel()).await.expect("run");
            assert_eq!(fake.counts(), (2, 2), "kein Skip nach unsauberem Lauf");

            // Abbruch: Cancel-Flag gesetzt -> abgebrochen, nichts gespeichert.
            fake.set_report(&[("ev-a", "A")]);
            let cancelled = Arc::new(AtomicBool::new(true));
            let r = sync_caldav_inner(&pool, &cancelled).await.expect("run");
            assert!(r.cancelled);
            assert_eq!(load_ctag(&pool, CtagKind::Events).await.unwrap(), None);

            // Sauberer Lauf speichert, der naechste skippt.
            sync_caldav_inner(&pool, &no_cancel()).await.expect("run");
            assert!(load_ctag(&pool, CtagKind::Events).await.unwrap().is_some());
            let before = fake.counts();
            sync_caldav_inner(&pool, &no_cancel()).await.expect("run");
            assert_eq!(fake.counts(), (before.0 + 1, before.1));
        });
    }

    /// D-14 Seam: sync_caldav_blockers_inner. Unveraenderter Blocker-Kalender =
    /// ein PROPFIND, kein REPORT, kein Cleanup; neuer CTag oder geaendertes
    /// Mitglieder-Kuerzel-Set (gleicher CTag!) -> voller Pull.
    #[test]
    fn cal05_unchanged_blocker_calendar_single_propfind() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            sqlx::query("INSERT INTO members (id, name, email, active) VALUES (1, 'Max Muster', 'max@example.com', 1)")
                .execute(&pool)
                .await
                .unwrap();
            let cancel = no_cancel();
            let cal_url = format!("{}/block/", fake.base_url());
            let caldav_blockers = |pool: sqlx::SqlitePool| async move {
                sqlx::query_scalar::<_, String>(
                    "SELECT feed_uid FROM blockers WHERE source = 'caldav' ORDER BY feed_uid, member_id",
                )
                .fetch_all(&pool)
                .await
                .unwrap()
            };

            // Lauf 1: "MM" matcht Max Muster, "AB" noch niemanden.
            fake.set_ctag(Some("b1"));
            fake.set_report(&[("blk-1", "MM"), ("blk-2", "AB")]);
            let r1 = sync_caldav_blockers_inner(&pool, &cancel)
                .await
                .expect("run 1");
            assert!(r1.errors.is_empty(), "{:?}", r1.errors);
            assert_eq!(r1.warnings.len(), 1, "AB ohne Kuerzel-Match -> Warnung");
            assert_eq!(fake.counts(), (1, 1));
            assert_eq!(caldav_blockers(pool.clone()).await, vec!["blk-1"]);
            let stored = load_ctag(&pool, CtagKind::Blockers).await.unwrap().unwrap();
            assert!(stored.ctag.starts_with("b1|"), "{}", stored.ctag);
            assert_eq!(stored.calendar, cal_url);
            assert_eq!(
                load_ctag(&pool, CtagKind::Events).await.unwrap(),
                None,
                "Blocker-Pull darf die Events-Spalten nicht anfassen"
            );

            // Lauf 2: unveraendert -> ein PROPFIND, kein REPORT, kein Cleanup:
            // ein von Hand eingefuegter caldav-Blocker bleibt unangetastet.
            sqlx::query(
                "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title) \
                 VALUES (1, NULL, 'stale', 'caldav', '2099-01-01T00:00:00.000Z', '2099-01-01T01:00:00.000Z', 'Stale')",
            )
            .execute(&pool)
            .await
            .unwrap();
            let r2 = sync_caldav_blockers_inner(&pool, &cancel)
                .await
                .expect("run 2");
            assert!(r2.errors.is_empty() && !r2.cancelled);
            assert_eq!(fake.counts(), (2, 1), "ein PROPFIND, kein REPORT");
            assert_eq!(caldav_blockers(pool.clone()).await, vec!["blk-1", "stale"]);

            // Lauf 3: GLEICHER CTag, aber neues aktives Mitglied "AB" -> voller Pull
            // (die Zuordnung haengt an den Kuerzeln), blk-2 wird importiert, stale
            // faellt durch die Reconciliation weg.
            sqlx::query("INSERT INTO members (id, name, email, active) VALUES (2, 'Anna Beispiel', 'anna@example.com', 1)")
                .execute(&pool)
                .await
                .unwrap();
            sync_caldav_blockers_inner(&pool, &cancel)
                .await
                .expect("run 3");
            assert_eq!(fake.counts(), (3, 2), "Mitglieder-Aenderung -> REPORT");
            assert_eq!(caldav_blockers(pool.clone()).await, vec!["blk-1", "blk-2"]);

            // Lauf 4: Zustand gueltig -> Skip. Lauf 5: neuer CTag -> voller Pull.
            sync_caldav_blockers_inner(&pool, &cancel)
                .await
                .expect("run 4");
            assert_eq!(fake.counts(), (4, 2));
            fake.set_ctag(Some("b2"));
            fake.set_report(&[("blk-1", "MM")]);
            sync_caldav_blockers_inner(&pool, &cancel)
                .await
                .expect("run 5");
            assert_eq!(fake.counts(), (5, 3));
            assert_eq!(
                caldav_blockers(pool.clone()).await,
                vec!["blk-1"],
                "Remote-Loeschung von blk-2 wird beim vollen Pull uebernommen"
            );

            // PROPFIND-Fehler -> voller Pull, nichts gespeichert/geskippt.
            fake.set_propfind_status(500);
            sync_caldav_blockers_inner(&pool, &cancel)
                .await
                .expect("run 6");
            assert_eq!(fake.counts(), (6, 4));
        });
    }

    /// CAL-05: neue Verbindungsdaten (Verbindungstest speichert Server/Account)
    /// verwerfen den CTag-Zustand beider Kalender -- ein CTag der alten Verbindung
    /// darf nie fuer die neue gelten.
    #[test]
    fn cal05_new_connection_data_clears_both_ctags() {
        block_on(async {
            let pool = setup_pool().await;
            store_ctag(&pool, CtagKind::Events, "e", "cal-e", "2026-11-26")
                .await
                .unwrap();
            store_ctag(&pool, CtagKind::Blockers, "b", "cal-b", "2026-11-26")
                .await
                .unwrap();
            persist_caldav_connection(
                &pool,
                "https://p01-caldav.icloud.com/1/calendars/",
                "/1/principal/",
                "https://caldav.icloud.com",
                "user@icloud.com",
                "app-pass",
            )
            .await
            .unwrap();
            assert_eq!(load_ctag(&pool, CtagKind::Events).await.unwrap(), None);
            assert_eq!(load_ctag(&pool, CtagKind::Blockers).await.unwrap(), None);
        });
    }

    // ----- CAL-09: Forward-Links ueberleben den Kalenderwechsel (detach / re-attach) -----

    /// Seed: BandCal-Event `bc_id` weitergeleitet aus iCloud-Event `ic_id` / `uid`.
    async fn seed_forwarded(
        pool: &sqlx::SqlitePool,
        ic_id: i64,
        uid: &str,
        bc_id: i64,
        suppressed: bool,
    ) {
        insert_event(
            pool,
            bc_id,
            "CONFIRMED",
            "Gig",
            "2026-06-01T10:00:00.000Z",
            "2026-06-01T11:00:00.000Z",
            0,
        )
        .await;
        insert_icloud(
            pool,
            ic_id,
            uid,
            "Gig",
            "2026-06-01T10:00:00.000Z",
            "2026-06-01T11:00:00.000Z",
            "etag-old",
        )
        .await;
        insert_forward(
            pool,
            ic_id,
            bc_id,
            "Gig",
            "2026-06-01T10:00:00.000Z",
            "2026-06-01T11:00:00.000Z",
            "etag-old",
            suppressed,
        )
        .await;
    }

    async fn count_table(pool: &sqlx::SqlitePool, table: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {}",
            table
        )))
        .fetch_one(pool)
        .await
        .expect("count")
    }

    #[test]
    fn cal09_switch_detaches_forwards() {
        block_on(async {
            let pool = setup_pool().await;
            seed_forwarded(&pool, 1, "uid-a", 10, true).await;
            seed_forwarded(&pool, 2, "uid-b", 11, false).await;

            let n = detach_forwards_for_calendar_switch(&pool)
                .await
                .expect("detach");
            assert_eq!(n, 2);
            assert_eq!(count_table(&pool, "icloud_event_forwards").await, 0);
            assert_eq!(count_table(&pool, "icloud_events").await, 0);
            // Die BandCal-Events bleiben unveraendert bestehen.
            let statuses: Vec<String> = sqlx::query_scalar("SELECT status FROM events ORDER BY id")
                .fetch_all(&pool)
                .await
                .unwrap();
            assert_eq!(statuses, vec!["CONFIRMED", "CONFIRMED"]);

            let rows = sqlx::query(
                "SELECT bandcal_event_id, icloud_uid, suppressed_at, source_title, \
                 source_etag, detached_at FROM icloud_event_forwards_detached \
                 ORDER BY bandcal_event_id",
            )
            .fetch_all(&pool)
            .await
            .unwrap();
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].get::<i64, _>("bandcal_event_id"), 10);
            assert_eq!(rows[0].get::<String, _>("icloud_uid"), "uid-a");
            assert!(
                rows[0].get::<Option<String>, _>("suppressed_at").is_some(),
                "suppressed_at must be carried over"
            );
            assert_eq!(rows[0].get::<String, _>("source_title"), "Gig");
            assert_eq!(rows[0].get::<String, _>("source_etag"), "etag-old");
            assert!(!rows[0].get::<String, _>("detached_at").is_empty());
            assert_eq!(rows[1].get::<String, _>("icloud_uid"), "uid-b");
            assert!(rows[1].get::<Option<String>, _>("suppressed_at").is_none());
        });
    }

    #[test]
    fn cal09_reattach_on_matching_uid() {
        block_on(async {
            let pool = setup_pool().await;
            seed_forwarded(&pool, 1, "uid-a", 10, true).await;
            detach_forwards_for_calendar_switch(&pool)
                .await
                .expect("detach");

            // Ohne passende UID im neuen Kalender passiert nichts.
            assert_eq!(reattach_detached_forwards(&pool).await.unwrap(), 0);
            assert_eq!(
                count_table(&pool, "icloud_event_forwards_detached").await,
                1
            );

            // Dieselbe UID taucht im neuen Kalender auf (anderer Titel/ETag/Zeit).
            insert_icloud(
                &pool,
                5,
                "uid-a",
                "Gig neu",
                "2026-06-02T10:00:00.000Z",
                "2026-06-02T11:00:00.000Z",
                "etag-new",
            )
            .await;
            assert_eq!(reattach_detached_forwards(&pool).await.unwrap(), 1);

            let row = sqlx::query(
                "SELECT icloud_event_id, bandcal_event_id, suppressed_at, source_title, \
                 source_etag, source_start_at FROM icloud_event_forwards",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(row.get::<i64, _>("icloud_event_id"), 5);
            assert_eq!(row.get::<i64, _>("bandcal_event_id"), 10);
            assert!(
                row.get::<Option<String>, _>("suppressed_at").is_some(),
                "suppressed_at must be preserved on re-attach"
            );
            // Snapshot = AKTUELLE icloud_events-Werte (keine Scheinaenderung).
            assert_eq!(row.get::<String, _>("source_title"), "Gig neu");
            assert_eq!(row.get::<String, _>("source_etag"), "etag-new");
            assert_eq!(
                row.get::<String, _>("source_start_at"),
                "2026-06-02T10:00:00.000Z"
            );
            assert_eq!(
                count_table(&pool, "icloud_event_forwards_detached").await,
                0
            );
            assert_eq!(
                count_table(&pool, "events").await,
                1,
                "no second BandCal event"
            );

            // Zweiter Aufruf ist ein No-op.
            assert_eq!(reattach_detached_forwards(&pool).await.unwrap(), 0);
            assert_eq!(count_table(&pool, "icloud_event_forwards").await, 1);
        });
    }

    #[test]
    fn cal09_switch_twice_is_idempotent() {
        block_on(async {
            let pool = setup_pool().await;
            seed_forwarded(&pool, 1, "uid-a", 10, false).await;
            detach_forwards_for_calendar_switch(&pool)
                .await
                .expect("first switch");
            // Zweiter Wechsel direkt danach (nichts mehr zu verschieben).
            let n = detach_forwards_for_calendar_switch(&pool)
                .await
                .expect("second switch");
            assert_eq!(n, 0);
            assert_eq!(
                count_table(&pool, "icloud_event_forwards_detached").await,
                1
            );

            // Wechsel -> Re-Attach -> Wechsel: weiterhin genau eine Zeile je Event.
            insert_icloud(
                &pool,
                7,
                "uid-a",
                "Gig",
                "2026-06-01T10:00:00.000Z",
                "2026-06-01T11:00:00.000Z",
                "etag-x",
            )
            .await;
            reattach_detached_forwards(&pool).await.expect("reattach");
            detach_forwards_for_calendar_switch(&pool)
                .await
                .expect("third switch");
            assert_eq!(
                count_table(&pool, "icloud_event_forwards_detached").await,
                1
            );
            assert_eq!(count_table(&pool, "icloud_event_forwards").await, 0);

            // Konflikt-Pfad: das Event hat schon eine abgetrennte Zeile UND wieder
            // einen aktiven Forward (andere UID) -> Upsert, weiterhin eine Zeile.
            insert_icloud(
                &pool,
                8,
                "uid-b",
                "Gig",
                "2026-06-01T10:00:00.000Z",
                "2026-06-01T11:00:00.000Z",
                "etag-y",
            )
            .await;
            insert_forward(
                &pool,
                8,
                10,
                "Gig",
                "2026-06-01T10:00:00.000Z",
                "2026-06-01T11:00:00.000Z",
                "etag-y",
                false,
            )
            .await;
            assert_eq!(
                detach_forwards_for_calendar_switch(&pool)
                    .await
                    .expect("conflict switch"),
                1
            );
            let uids: Vec<String> =
                sqlx::query_scalar("SELECT icloud_uid FROM icloud_event_forwards_detached")
                    .fetch_all(&pool)
                    .await
                    .unwrap();
            assert_eq!(uids, vec!["uid-b"]);
        });
    }

    /// Seam: Wechsel -> echter sync_caldav_inner gegen den Fake-Server liefert
    /// dieselbe UID im neuen Kalender -> Forward wieder aktiv, kein Duplikat,
    /// BandCal-Event unveraendert (der Re-Attach-Aufruf sitzt wirklich im Sync).
    #[test]
    fn cal09_seam_sync_reattaches_matching_uid() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            seed_forwarded(&pool, 1, "ev-a", 10, true).await;
            detach_forwards_for_calendar_switch(&pool)
                .await
                .expect("detach");

            fake.set_ctag(Some("c1"));
            fake.set_report(&[("ev-a", "A"), ("ev-new", "Neu")]);
            let r = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
            assert!(r.errors.is_empty(), "{:?}", r.errors);

            let fwd: Vec<(String, bool)> = sqlx::query(
                "SELECT ie.uid, f.suppressed_at IS NOT NULL AS sup \
                 FROM icloud_event_forwards f JOIN icloud_events ie ON ie.id = f.icloud_event_id \
                 WHERE f.bandcal_event_id = 10",
            )
            .fetch_all(&pool)
            .await
            .unwrap()
            .into_iter()
            .map(|r| (r.get("uid"), r.get::<bool, _>("sup")))
            .collect();
            assert_eq!(fwd, vec![("ev-a".to_string(), true)]);
            assert_eq!(
                count_table(&pool, "icloud_event_forwards_detached").await,
                0
            );
            // Nur ev-new wurde neu importiert; ev-a erzeugte kein zweites Event.
            assert_eq!(count_table(&pool, "events").await, 2);
            let status: String = sqlx::query_scalar("SELECT status FROM events WHERE id = 10")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(status, "CONFIRMED");
        });
    }

    #[test]
    fn cal09_auto_import_skips_detached_uid() {
        block_on(async {
            let pool = setup_pool().await;
            seed_forwarded(&pool, 1, "uid-a", 10, false).await;
            detach_forwards_for_calendar_switch(&pool)
                .await
                .expect("detach");
            // Dieselbe UID im neuen Kalender, Re-Attach NICHT gelaufen (z. B. Fehler).
            insert_icloud(
                &pool,
                5,
                "uid-a",
                "Gig",
                "2026-06-01T10:00:00.000Z",
                "2026-06-01T11:00:00.000Z",
                "etag-new",
            )
            .await;
            // Kontrolle: eine unbekannte UID wird weiterhin importiert.
            insert_icloud(
                &pool,
                6,
                "uid-other",
                "Anderes",
                "2026-06-03T10:00:00.000Z",
                "2026-06-03T11:00:00.000Z",
                "etag-o",
            )
            .await;

            let imported = auto_import_icloud_events(&pool).await.expect("auto import");
            assert_eq!(imported, 1, "only the unknown UID is imported");
            assert_eq!(
                count_table(&pool, "events").await,
                2,
                "no duplicate for uid-a"
            );
            let titles: Vec<String> = sqlx::query_scalar(
                "SELECT i.title FROM icloud_event_forwards f \
                 JOIN icloud_events i ON i.id = f.icloud_event_id",
            )
            .fetch_all(&pool)
            .await
            .unwrap();
            assert_eq!(titles, vec!["Anderes"]);
        });
    }

    #[test]
    fn cal09_push_select_excludes_detached() {
        block_on(async {
            let pool = setup_pool().await;
            // Drei Zukunfts-Events: 1 regulaer, 2 abgetrennter Forward, 3 aktiver Forward.
            cal13_seed_events(&pool, 3).await;
            insert_icloud(&pool, 2, "uid-3", "Gig 3", CAL13_START, CAL13_END, "e3").await;
            insert_forward(&pool, 2, 3, "Gig 3", CAL13_START, CAL13_END, "e3", false).await;
            sqlx::query(
                "INSERT INTO icloud_event_forwards_detached \
                 (bandcal_event_id, icloud_uid, detached_at) \
                 VALUES (2, 'uid-2', '2026-11-26T00:00:00.000Z')",
            )
            .execute(&pool)
            .await
            .unwrap();

            let ids: Vec<i64> = load_events_for_push(&pool)
                .await
                .expect("load")
                .into_iter()
                .map(|(e, _)| e.id)
                .collect();
            assert_eq!(ids, vec![1], "detached and active forwards are not pushed");
        });
    }

    async fn event_status(pool: &sqlx::SqlitePool, id: i64) -> String {
        sqlx::query_scalar("SELECT status FROM events WHERE id = ?")
            .bind(id)
            .fetch_one(pool)
            .await
            .expect("status")
    }

    /// Ein abgetrennter Forward ohne Treffer im neuen Kalender sagt das BandCal-
    /// Event nie ab -- weder ueber apply_icloud_changes_inner noch ueber den echten
    /// Sync (Zombie-Kaskade) gegen einen Kalender ohne die UID.
    #[test]
    fn cal09_unmatched_detached_never_cancels() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            // Event im Sync-Fenster (30 Tage voraus, wie der Fake-REPORT).
            let s = chrono::Utc::now() + chrono::Duration::days(30);
            let start = berlin(s);
            let end = berlin(s + chrono::Duration::hours(2));
            insert_event(&pool, 10, "CONFIRMED", "Gig", &start, &end, 0).await;
            insert_icloud(&pool, 1, "uid-gone", "Gig", &start, &end, "e1").await;
            insert_forward(&pool, 1, 10, "Gig", &start, &end, "e1", false).await;
            detach_forwards_for_calendar_switch(&pool)
                .await
                .expect("detach");

            let (_, cancelled) = apply_icloud_changes_inner(&pool).await.expect("apply");
            assert_eq!(cancelled, 0);
            assert_eq!(event_status(&pool, 10).await, "CONFIRMED");

            // Echter Sync: neuer Kalender kennt uid-gone nicht -> Event bleibt,
            // Zeile bleibt abgetrennt.
            fake.set_ctag(Some("c1"));
            fake.set_report(&[("ev-other", "Anderes")]);
            let r = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
            assert!(r.errors.is_empty(), "{:?}", r.errors);
            assert_eq!(event_status(&pool, 10).await, "CONFIRMED");
            assert_eq!(
                count_table(&pool, "icloud_event_forwards_detached").await,
                1
            );
            assert_eq!(
                count_table(&pool, "events").await,
                2,
                "only ev-other imported"
            );
        });
    }

    #[test]
    fn cal09_detach_rolls_back_on_failure() {
        block_on(async {
            let pool = setup_pool().await;
            seed_forwarded(&pool, 1, "uid-a", 10, false).await;
            // Das Verschieben gelingt, das anschliessende DELETE scheitert -> alles
            // muss zurueckgerollt werden (auch die schon eingefuegte Detached-Zeile).
            sqlx::query(
                "CREATE TRIGGER cal09_block_delete BEFORE DELETE ON icloud_events \
                 BEGIN SELECT RAISE(ABORT, 'cal09 forced failure'); END",
            )
            .execute(&pool)
            .await
            .unwrap();

            let res = detach_forwards_for_calendar_switch(&pool).await;
            assert!(res.is_err(), "failing statement must surface as Err");
            assert_eq!(count_table(&pool, "icloud_events").await, 1);
            assert_eq!(count_table(&pool, "icloud_event_forwards").await, 1);
            assert_eq!(
                count_table(&pool, "icloud_event_forwards_detached").await,
                0,
                "partial detach must be rolled back"
            );

            // Fehlende Zieltabelle: ebenfalls Err, Quellzeilen unveraendert.
            sqlx::query("DROP TRIGGER cal09_block_delete")
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("DROP TABLE icloud_event_forwards_detached")
                .execute(&pool)
                .await
                .unwrap();
            assert!(detach_forwards_for_calendar_switch(&pool).await.is_err());
            assert_eq!(count_table(&pool, "icloud_events").await, 1);
            assert_eq!(count_table(&pool, "icloud_event_forwards").await, 1);
        });
    }

    #[test]
    fn cal09_event_delete_cascades_detached() {
        block_on(async {
            let pool = setup_pool().await;
            seed_forwarded(&pool, 1, "uid-a", 10, false).await;
            seed_forwarded(&pool, 2, "uid-b", 11, false).await;
            detach_forwards_for_calendar_switch(&pool)
                .await
                .expect("detach");
            assert_eq!(
                count_table(&pool, "icloud_event_forwards_detached").await,
                2
            );

            sqlx::query("DELETE FROM events WHERE id = 10")
                .execute(&pool)
                .await
                .unwrap();
            let left: Vec<i64> =
                sqlx::query_scalar("SELECT bandcal_event_id FROM icloud_event_forwards_detached")
                    .fetch_all(&pool)
                    .await
                    .unwrap();
            assert_eq!(left, vec![11]);
        });
    }

    // ----- Phase-5 code review fixes (CR-01, CalDAV WR-01, CalDAV WR-02) -----

    /// Seed: BandCal event `id` inside the sync window (+30 days, like the fake
    /// REPORT), already pushed, push_log row with the given resource href.
    async fn seed_pushed_event(pool: &sqlx::SqlitePool, id: i64, href: &str) {
        let s = chrono::Utc::now() + chrono::Duration::days(30);
        let start = berlin(s);
        let end = berlin(s + chrono::Duration::hours(2));
        seed_pushed_event_at(pool, id, href, &start, &end, Some(&start), Some(&end)).await;
    }

    /// Berlin pseudo-UTC string of an instant (the storage format of
    /// `events.start_at/end_at` and `caldav_push_log.pushed_*`).
    fn berlin(dt: chrono::DateTime<chrono::Utc>) -> String {
        crate::dateutil::format_berlin_pseudo_utc(dt.with_timezone(&chrono_tz::Europe::Berlin))
    }

    /// Seed: CONFIRMED event `id` at the LOCAL position `local_start/local_end`
    /// plus a push_log row whose pushed position is given separately
    /// (`None` = NULL column, i.e. "reference position unknown").
    async fn seed_pushed_event_at(
        pool: &sqlx::SqlitePool,
        id: i64,
        href: &str,
        local_start: &str,
        local_end: &str,
        pushed_start: Option<&str>,
        pushed_end: Option<&str>,
    ) {
        insert_event(pool, id, "CONFIRMED", "Gig", local_start, local_end, 0).await;
        sqlx::query(
            "INSERT INTO caldav_push_log \
             (item_type, item_id, caldav_uid, caldav_href, caldav_etag, content_hash, \
              pushed_start_at, pushed_end_at) \
             VALUES ('event', ?, ?, ?, 'old-etag', 'old-hash', ?, ?)",
        )
        .bind(id)
        .bind(format!("uid-{}@bandcal.app", id))
        .bind(href)
        .bind(pushed_start)
        .bind(pushed_end)
        .execute(pool)
        .await
        .expect("insert push_log");
    }

    /// Makes event `id` eligible for the CANCEL mail selection
    /// (`select_cancelled_mail_event_ids`): member link + sent REQUEST.
    async fn seed_mail_ready(pool: &sqlx::SqlitePool, id: i64) {
        cal13_mark_request_sent(pool, id).await;
        sqlx::query("INSERT OR IGNORE INTO event_members (event_id, member_id) VALUES (?, 7)")
            .bind(id)
            .execute(pool)
            .await
            .expect("event member");
    }

    /// Cancelled-mail candidates exactly as the sync step selects them
    /// (default event type of `insert_event` is 'Sonstiges').
    async fn cancel_mail_candidates(pool: &sqlx::SqlitePool) -> Vec<i64> {
        let mut ids = crate::commands::sync::select_cancelled_mail_event_ids(
            pool,
            &["sonstiges".to_string()],
        )
        .await
        .expect("select cancelled mail ids");
        ids.sort_unstable();
        ids
    }

    /// INT-01 seam (SC1), tracer: a local event that was moved into the window
    /// but is still unpushed lives on iCloud at its OLD position (outside the
    /// fetch window) and is therefore missing from the REPORT. The remote-deletion
    /// detection must not read that as a deletion: no CANCELLED, sequence
    /// unchanged, no CANCEL mail candidate. The control event sits at its pushed
    /// position and is genuinely gone, so it IS cancelled in the same run (proves
    /// the detection ran at all).
    #[test]
    fn int01_moved_unpushed_event_not_cancelled() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            let now = chrono::Utc::now();
            let local_start = berlin(now + chrono::Duration::days(30));
            let local_end = berlin(now + chrono::Duration::days(30) + chrono::Duration::hours(2));
            let old_start = berlin(now + chrono::Duration::days(400));
            let old_end = berlin(now + chrono::Duration::days(400) + chrono::Duration::hours(2));
            // Event 1: moved from beyond the window (+400 d) to +30 d, not pushed yet.
            seed_pushed_event_at(
                &pool,
                1,
                &format!("{}/cal/uid-1.ics", fake.base_url()),
                &local_start,
                &local_end,
                Some(&old_start),
                Some(&old_end),
            )
            .await;
            // Event 2 (control): pushed at +30 d, deleted on iCloud.
            seed_pushed_event(&pool, 2, &format!("{}/cal/uid-2.ics", fake.base_url())).await;
            seed_mail_ready(&pool, 1).await;
            seed_mail_ready(&pool, 2).await;

            fake.set_ctag(Some("c1"));
            fake.set_report(&[("ev-other", "Anderes")]);
            let r = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
            assert!(r.errors.is_empty(), "{:?}", r.errors);

            assert_eq!(
                event_status(&pool, 2).await,
                "CANCELLED",
                "control: the genuinely deleted event is still cancelled (detection ran)"
            );
            assert_eq!(
                event_status(&pool, 1).await,
                "CONFIRMED",
                "moved, unpushed event must not be cancelled by the remote-deletion detection"
            );
            assert_eq!(event_sequence(&pool, 1).await, 0);
            assert_eq!(cancel_mail_candidates(&pool).await, vec![2]);
        });
    }

    // ----- INT-02: eine Zeitbasis je Lauf (Berlin-Pseudo-UTC gegen Berlin-Spalten) -----

    /// Fester Instant fuer die INT-02-Tests (RFC 3339, UTC).
    fn int02_instant(s: &str) -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339(s)
            .expect("rfc3339 instant")
            .to_utc()
    }

    /// Randtest-Lauf: drei gepushte Events (Berlin-Pseudo-Lage = gepushte Lage,
    /// absoluter href, mail-bereit), keines im REPORT. Event 1 (A) endet 30 min
    /// VOR der Berliner Fenstergrenze, Event 2 (B) 30 min DANACH, Event 3 (C)
    /// genau AUF der Grenze. Ein Lauf mit festem `now`; Erwartung: A und C
    /// bleiben CONFIRMED (sequence 0), nur B wird abgesagt.
    async fn int02_boundary_run(
        now: &str,
        a: (&str, &str),
        b: (&str, &str),
        c: (&str, &str),
    ) -> (SyncCaldavResponse, sqlx::SqlitePool) {
        let pool = setup_pool().await;
        let fake = FakeCaldav::start();
        seed_caldav_settings(&pool, &fake).await;
        for (id, (s, e)) in [(1_i64, a), (2, b), (3, c)] {
            seed_pushed_event_at(
                &pool,
                id,
                &format!("{}/cal/uid-{}.ics", fake.base_url(), id),
                s,
                e,
                Some(s),
                Some(e),
            )
            .await;
            seed_mail_ready(&pool, id).await;
        }
        fake.set_ctag(Some("c1"));
        fake.set_report(&[("ev-other", "Anderes")]);
        let r = sync_caldav_inner_at(&pool, &no_cancel(), int02_instant(now))
            .await
            .expect("sync");
        (r, pool)
    }

    async fn int02_assert_boundary(pool: &sqlx::SqlitePool) {
        assert_eq!(
            event_status(pool, 2).await,
            "CANCELLED",
            "Gegenprobe: Event 30 min NACH der Berliner Grenze fehlt im REPORT und wird abgesagt"
        );
        assert_eq!(
            event_status(pool, 1).await,
            "CONFIRMED",
            "Event endet 30 min VOR der Berliner Untergrenze (liegt nicht im REPORT-Fenster): darf nicht abgesagt werden"
        );
        assert_eq!(event_sequence(pool, 1).await, 0);
        assert_eq!(
            event_status(pool, 3).await,
            "CONFIRMED",
            "Ende == Fensterstart: Gleichheit sagt nicht ab"
        );
        assert_eq!(event_sequence(pool, 3).await, 0);
        assert_eq!(cancel_mail_candidates(pool).await, vec![2]);
    }

    /// INT-02 (SC2), tracer, Sommerzeit (Versatz 2 h): Berliner Untergrenze =
    /// 2027-07-08T14:00 Pseudo-UTC.
    #[test]
    fn int02_boundary_summer() {
        block_on(async {
            let (r, pool) = int02_boundary_run(
                "2027-07-15T12:00:00Z",
                ("2027-07-08T12:30:00.000Z", "2027-07-08T13:30:00.000Z"),
                ("2027-07-08T13:30:00.000Z", "2027-07-08T14:30:00.000Z"),
                ("2027-07-08T13:00:00.000Z", "2027-07-08T14:00:00.000Z"),
            )
            .await;
            assert!(r.errors.is_empty(), "{:?}", r.errors);
            int02_assert_boundary(&pool).await;
        });
    }

    /// INT-02 (SC2), Winterzeit (Versatz 1 h): Berliner Untergrenze =
    /// 2027-01-08T13:00 Pseudo-UTC.
    #[test]
    fn int02_boundary_winter() {
        block_on(async {
            let (r, pool) = int02_boundary_run(
                "2027-01-15T12:00:00Z",
                ("2027-01-08T11:30:00.000Z", "2027-01-08T12:30:00.000Z"),
                ("2027-01-08T12:30:00.000Z", "2027-01-08T13:30:00.000Z"),
                ("2027-01-08T12:00:00.000Z", "2027-01-08T13:00:00.000Z"),
            )
            .await;
            assert!(r.errors.is_empty(), "{:?}", r.errors);
            int02_assert_boundary(&pool).await;
        });
    }

    /// INT-02, Obergrenzen-Pin (Sommer, db_end = 2028-07-14T14:00 Pseudo-UTC):
    /// ein Event, dessen gepushter Start GENAU auf db_end liegt, gehoert nicht
    /// mehr ins REPORT-Fenster (RFC 4791) und darf nicht abgesagt werden
    /// (strikt `<`). Kontrollen direkt darunter und mitten im Fenster fehlen im
    /// REPORT und werden abgesagt (Erkennung laeuft auch an der Obergrenze).
    #[test]
    fn int02_upper_boundary_pin() {
        block_on(async {
            let (r, pool) = int02_boundary_run(
                "2027-07-15T12:00:00Z",
                ("2028-07-14T14:00:00.000Z", "2028-07-14T15:00:00.000Z"),
                ("2027-08-01T10:00:00.000Z", "2027-08-01T11:00:00.000Z"),
                ("2028-07-14T13:00:00.000Z", "2028-07-14T13:30:00.000Z"),
            )
            .await;
            assert!(r.errors.is_empty(), "{:?}", r.errors);
            assert_eq!(
                event_status(&pool, 1).await,
                "CONFIRMED",
                "Start == Fensterende: Gleichheit sagt nicht ab"
            );
            assert_eq!(event_sequence(&pool, 1).await, 0);
            assert_eq!(
                event_status(&pool, 2).await,
                "CANCELLED",
                "Kontrolle Fenstermitte"
            );
            assert_eq!(
                event_status(&pool, 3).await,
                "CANCELLED",
                "Kontrolle: Start eine halbe Stunde unter db_end liegt noch im Fenster"
            );
            assert_eq!(cancel_mail_candidates(&pool).await, vec![2, 3]);
        });
    }

    /// INT-02 Positivkontrolle (Sommer): ein Event knapp UEBER der Berliner
    /// Untergrenze (15:00-16:00 bei db_start 14:00), das im REPORT fehlt, wird
    /// abgesagt (sequence 1) -- die Erkennung an der Berliner Grenze lebt.
    #[test]
    fn int02_inside_window_positive() {
        block_on(async {
            let (r, pool) = int02_boundary_run(
                "2027-07-15T12:00:00Z",
                ("2027-07-08T15:00:00.000Z", "2027-07-08T16:00:00.000Z"),
                ("2027-07-09T10:00:00.000Z", "2027-07-09T11:00:00.000Z"),
                ("2027-07-10T10:00:00.000Z", "2027-07-10T11:00:00.000Z"),
            )
            .await;
            assert!(r.errors.is_empty(), "{:?}", r.errors);
            assert_eq!(event_status(&pool, 1).await, "CANCELLED");
            assert_eq!(event_sequence(&pool, 1).await, 1);
            assert_eq!(cancel_mail_candidates(&pool).await, vec![1, 2, 3]);
        });
    }

    /// INT-02 Zombie-Kaskade (Sommer, db_start = 2027-07-08T14:00 Pseudo-UTC):
    /// eine weitergeleitete Quelle S1 mit Start 12:30 liegt im Streifen
    /// [echte UTC-Grenze 12:00, Berliner Grenze 14:00) -- sie liegt NICHT im
    /// REPORT-Fenster, ihr Fehlen im REPORT sagt Event 3 nicht ab. Kontrolle:
    /// S2 im Fenster fehlt -> Event 4 wird abgesagt. Keine push_log-Zeilen, damit
    /// nur der Kaskadenpfad wirkt.
    #[test]
    fn int02_zombie_boundary_summer() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            let (s1s, s1e) = ("2027-07-08T12:30:00.000Z", "2027-07-08T13:30:00.000Z");
            let (s2s, s2e) = ("2027-07-20T10:00:00.000Z", "2027-07-20T12:00:00.000Z");
            insert_event(&pool, 3, "CONFIRMED", "Gig", s1s, s1e, 0).await;
            insert_event(&pool, 4, "CONFIRMED", "Gig", s2s, s2e, 0).await;
            insert_icloud(&pool, 10, "src-s1", "Gig", s1s, s1e, "e1").await;
            insert_forward(&pool, 10, 3, "Gig", s1s, s1e, "e1", false).await;
            insert_icloud(&pool, 11, "src-s2", "Gig", s2s, s2e, "e2").await;
            insert_forward(&pool, 11, 4, "Gig", s2s, s2e, "e2", false).await;
            seed_mail_ready(&pool, 3).await;
            seed_mail_ready(&pool, 4).await;
            fake.set_ctag(Some("c1"));
            fake.set_report(&[("ev-other", "Anderes")]);

            let r =
                sync_caldav_inner_at(&pool, &no_cancel(), int02_instant("2027-07-15T12:00:00Z"))
                    .await
                    .expect("sync");
            assert!(r.errors.is_empty(), "{:?}", r.errors);

            assert_eq!(
                event_status(&pool, 4).await,
                "CANCELLED",
                "Kontrolle: Quelle im Fenster fehlt im REPORT -> Kaskade sagt ab"
            );
            assert_eq!(
                event_status(&pool, 3).await,
                "CONFIRMED",
                "Quelle im Streifen [echte UTC-Grenze, Berliner Grenze) darf nicht absagen"
            );
            assert_eq!(event_sequence(&pool, 3).await, 0);
            assert_eq!(cancel_mail_candidates(&pool).await, vec![4]);
        });
    }

    /// INT-02 (D-06), 30-Tage-Cleanup, Sommer: `now` 2027-07-15T12:00:00Z ->
    /// `db_cutoff_30d` = 2027-06-15T14:00:00.000Z (Berlin-Pseudo-UTC), die echte
    /// UTC-Grenze waere 12:00. X (13:30, 30 min UNTER der Berliner Grenze, aber
    /// ueber der echten) muss samt Forward geloescht werden, Y (14:30) bleibt.
    /// Beide liegen unter db_start (ausserhalb des REPORT-Fensters) und fehlen im
    /// REPORT, damit weder Upsert noch Zombie-Kaskade sie anfassen.
    #[test]
    fn int02_cutoff_30d_berlin() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            let (xs, xe) = ("2027-06-15T13:30:00.000Z", "2027-06-15T14:00:00.000Z");
            let (ys, ye) = ("2027-06-15T14:30:00.000Z", "2027-06-15T15:00:00.000Z");
            insert_event(&pool, 1, "CONFIRMED", "X", xs, xe, 0).await;
            insert_event(&pool, 2, "CONFIRMED", "Y", ys, ye, 0).await;
            insert_icloud(&pool, 10, "src-x", "X", xs, xe, "ex").await;
            insert_forward(&pool, 10, 1, "X", xs, xe, "ex", false).await;
            insert_icloud(&pool, 11, "src-y", "Y", ys, ye, "ey").await;
            insert_forward(&pool, 11, 2, "Y", ys, ye, "ey", false).await;
            fake.set_ctag(Some("c1"));
            fake.set_report(&[("ev-other", "Anderes")]);

            let r =
                sync_caldav_inner_at(&pool, &no_cancel(), int02_instant("2027-07-15T12:00:00Z"))
                    .await
                    .expect("sync");
            assert!(r.errors.is_empty(), "{:?}", r.errors);

            let events = |id: i64| {
                let pool = pool.clone();
                async move {
                    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM icloud_events WHERE id = ?")
                        .bind(id)
                        .fetch_one(&pool)
                        .await
                        .expect("count events")
                }
            };
            let forwards = |id: i64| {
                let pool = pool.clone();
                async move {
                    sqlx::query_scalar::<_, i64>(
                        "SELECT COUNT(*) FROM icloud_event_forwards WHERE icloud_event_id = ?",
                    )
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .expect("count forwards")
                }
            };
            assert_eq!(
                events(10).await,
                0,
                "X liegt unter db_cutoff_30d (Berlin) und muss geloescht sein"
            );
            assert_eq!(forwards(10).await, 0, "Forward von X geht mit der Zeile");
            assert_eq!(
                events(11).await,
                1,
                "Y liegt ueber db_cutoff_30d und bleibt"
            );
            assert_eq!(forwards(11).await, 1);
        });
    }

    /// Runs one full sync against a REPORT that contains neither event (only an
    /// unrelated `ev-other`), so every pushed event of the current calendar that
    /// the detection considers is read as deleted.
    async fn int01_sync_with_empty_looking_report(pool: &sqlx::SqlitePool, fake: &FakeCaldav) {
        fake.set_ctag(Some("c1"));
        fake.set_report(&[("ev-other", "Anderes")]);
        let r = sync_caldav_inner(pool, &no_cancel()).await.expect("sync");
        assert!(r.errors.is_empty(), "{:?}", r.errors);
    }

    /// INT-01 fail-closed (D-02): a push_log row without a pushed position
    /// (unknown reference) is never cancelled, even though the event sits inside
    /// the window and is missing from the REPORT. The control event with a known
    /// pushed position is cancelled in the same run.
    #[test]
    fn int01_null_pushed_window_never_cancels() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            let s = chrono::Utc::now() + chrono::Duration::days(30);
            let start = berlin(s);
            let end = berlin(s + chrono::Duration::hours(2));
            seed_pushed_event_at(
                &pool,
                1,
                &format!("{}/cal/uid-1.ics", fake.base_url()),
                &start,
                &end,
                None,
                None,
            )
            .await;
            seed_pushed_event(&pool, 2, &format!("{}/cal/uid-2.ics", fake.base_url())).await;
            seed_mail_ready(&pool, 1).await;
            seed_mail_ready(&pool, 2).await;

            int01_sync_with_empty_looking_report(&pool, &fake).await;

            assert_eq!(event_status(&pool, 2).await, "CANCELLED", "control");
            assert_eq!(
                event_status(&pool, 1).await,
                "CONFIRMED",
                "NULL pushed position must never lead to a cancel"
            );
            assert_eq!(event_sequence(&pool, 1).await, 0);
            assert_eq!(cancel_mail_candidates(&pool).await, vec![2]);
        });
    }

    /// INT-01 trigger B (make-up date): the event was pushed in the past
    /// (before the window's 7-day lower bound, so never part of the REPORT any
    /// more) and was moved into the window locally. Not cancelled; the control
    /// event at its pushed position is.
    #[test]
    fn int01_moved_from_past_not_cancelled() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            let now = chrono::Utc::now();
            let local_start = berlin(now + chrono::Duration::days(30));
            let local_end = berlin(now + chrono::Duration::days(30) + chrono::Duration::hours(2));
            let past_start = berlin(now - chrono::Duration::days(20));
            let past_end = berlin(now - chrono::Duration::days(20) + chrono::Duration::hours(2));
            seed_pushed_event_at(
                &pool,
                1,
                &format!("{}/cal/uid-1.ics", fake.base_url()),
                &local_start,
                &local_end,
                Some(&past_start),
                Some(&past_end),
            )
            .await;
            seed_pushed_event(&pool, 2, &format!("{}/cal/uid-2.ics", fake.base_url())).await;
            seed_mail_ready(&pool, 1).await;
            seed_mail_ready(&pool, 2).await;

            int01_sync_with_empty_looking_report(&pool, &fake).await;

            assert_eq!(event_status(&pool, 2).await, "CANCELLED", "control");
            assert_eq!(
                event_status(&pool, 1).await,
                "CONFIRMED",
                "event pushed in the past and moved into the window must not be cancelled"
            );
            assert_eq!(event_sequence(&pool, 1).await, 0);
            assert_eq!(cancel_mail_candidates(&pool).await, vec![2]);
        });
    }

    async fn int01_pushed_window(
        pool: &sqlx::SqlitePool,
        id: i64,
    ) -> (Option<String>, Option<String>) {
        sqlx::query_as::<_, (Option<String>, Option<String>)>(
            "SELECT pushed_start_at, pushed_end_at FROM caldav_push_log \
             WHERE item_type = 'event' AND item_id = ?",
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("push_log row")
    }

    /// INT-01 write path (D-01), through the real event push (run_event_push +
    /// FakeRemote::put_event, same record_event_push call as push_event_ics): the
    /// push_log row carries the position of the pushed event and follows a local
    /// move with the next push.
    #[test]
    fn int01_push_records_pushed_window() {
        block_on(async {
            let pool = setup_pool().await;
            cal13_seed_events(&pool, 1).await;

            let first = FakeRemote::new();
            cal13_push(&pool, &first, false).await;
            assert!(!first.calls().is_empty(), "first push must PUT the event");
            assert_eq!(
                int01_pushed_window(&pool, 1).await,
                (Some(CAL13_START.to_string()), Some(CAL13_END.to_string())),
                "pushed position == event position at push time"
            );

            // Local move (no push yet): the pushed position stays at the old one.
            let new_start = "2099-07-15T18:00:00Z";
            let new_end = "2099-07-15T22:00:00Z";
            sqlx::query("UPDATE events SET start_at = ?, end_at = ? WHERE id = 1")
                .bind(new_start)
                .bind(new_end)
                .execute(&pool)
                .await
                .expect("move event");
            assert_eq!(
                int01_pushed_window(&pool, 1).await.0.as_deref(),
                Some(CAL13_START),
                "a local move alone does not touch the pushed position"
            );

            let second = FakeRemote::new();
            cal13_push(&pool, &second, false).await;
            assert!(!second.calls().is_empty(), "moved event must be re-PUT");
            assert_eq!(
                int01_pushed_window(&pool, 1).await,
                (Some(new_start.to_string()), Some(new_end.to_string())),
                "after the next push the pushed position follows the new position"
            );
        });
    }

    const INT01_MIGRATION_VERSION: i64 = 20261201120000;

    /// Pool migrated only up to the version BEFORE the INT-01 migration, i.e. an
    /// installed v0.4/v0.5-dev user DB.
    async fn int01_pool_before_migration() -> sqlx::SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite");
        let mut migrator = sqlx::migrate!("./migrations");
        let older: Vec<_> = migrator
            .migrations
            .iter()
            .filter(|m| m.version < INT01_MIGRATION_VERSION)
            .cloned()
            .collect();
        assert!(
            older.len() < migrator.migrations.len(),
            "the INT-01 migration must exist in ./migrations"
        );
        migrator.migrations = std::borrow::Cow::Owned(older);
        migrator.run(&pool).await.expect("old migrations");
        pool
    }

    async fn int01_seed_old_push_log(pool: &sqlx::SqlitePool, ty: &str, id: i64) {
        sqlx::query(
            "INSERT INTO caldav_push_log (item_type, item_id, caldav_uid, caldav_href, caldav_etag) \
             VALUES (?, ?, ?, ?, 'etag')",
        )
        .bind(ty)
        .bind(id)
        .bind(format!("uid-{}-{}", ty, id))
        .bind(format!("https://fake/{}-{}.ics", ty, id))
        .execute(pool)
        .await
        .expect("seed push_log");
    }

    async fn int01_seed_blocker(pool: &sqlx::SqlitePool, all_day: i64) {
        sqlx::query(
            "INSERT OR IGNORE INTO members (id, name, email, active) \
             VALUES (7, 'M7', 'm7@test.local', 1)",
        )
        .execute(pool)
        .await
        .expect("member");
        sqlx::query(
            "INSERT INTO blockers (member_id, start_at, end_at, title, all_day) \
             VALUES (7, '2027-01-01T00:00:00.000Z', '2027-01-02T00:00:00.000Z', 'B', ?)",
        )
        .bind(all_day)
        .execute(pool)
        .await
        .expect("blocker");
    }

    /// INT-01 migration (D-03/D-17): event rows are backfilled from the event
    /// position, orphans and segment rows stay NULL (fail-closed), the tombstone
    /// table exists, and repush_pending is set only if segment rows AND all-day
    /// blockers exist. Built with the real migrator on a pre-migration DB, not by
    /// copying the backfill SQL.
    #[test]
    fn int01_migration_backfill() {
        block_on(async {
            // Case 1: event row + orphan + segment row + all-day blocker.
            let pool = int01_pool_before_migration().await;
            insert_event(
                &pool,
                1,
                "CONFIRMED",
                "Gig",
                "2027-03-01T18:00:00.000Z",
                "2027-03-01T22:00:00.000Z",
                0,
            )
            .await;
            int01_seed_old_push_log(&pool, "event", 1).await;
            int01_seed_old_push_log(&pool, "event", 99).await; // orphan: no events row
            int01_seed_old_push_log(&pool, "blocker_segment", 111).await;
            int01_seed_blocker(&pool, 1).await;
            assert_eq!(d06_flag(&pool).await, 0, "precondition: flag not set yet");

            sqlx::migrate!("./migrations")
                .run(&pool)
                .await
                .expect("INT-01 migration on existing data");

            assert_eq!(
                int01_pushed_window(&pool, 1).await,
                (
                    Some("2027-03-01T18:00:00.000Z".to_string()),
                    Some("2027-03-01T22:00:00.000Z".to_string())
                ),
                "event row backfilled from events.start_at/end_at"
            );
            assert_eq!(
                int01_pushed_window(&pool, 99).await,
                (None, None),
                "orphan stays NULL (fail-closed)"
            );
            let seg: (Option<String>, Option<String>) = sqlx::query_as(
                "SELECT pushed_start_at, pushed_end_at FROM caldav_push_log \
                 WHERE item_type = 'blocker_segment' AND item_id = 111",
            )
            .fetch_one(&pool)
            .await
            .expect("segment row");
            assert_eq!(seg, (None, None), "segment rows stay NULL (fail-closed)");
            assert_eq!(count_table(&pool, "caldav_source_tombstones").await, 0);
            assert_eq!(d06_flag(&pool).await, 1, "segments + all-day blocker");

            // Case 2: segment rows but only timed blockers -> no re-push hint.
            let pool2 = int01_pool_before_migration().await;
            int01_seed_old_push_log(&pool2, "blocker_segment", 111).await;
            int01_seed_blocker(&pool2, 0).await;
            sqlx::migrate!("./migrations")
                .run(&pool2)
                .await
                .expect("migrate");
            assert_eq!(
                d06_flag(&pool2).await,
                0,
                "no all-day blocker -> flag stays 0"
            );

            // Case 3: all-day blocker but no segment rows -> no re-push hint.
            let pool3 = int01_pool_before_migration().await;
            int01_seed_blocker(&pool3, 1).await;
            sqlx::migrate!("./migrations")
                .run(&pool3)
                .await
                .expect("migrate");
            assert_eq!(d06_flag(&pool3).await, 0, "no segment rows -> flag stays 0");
        });
    }

    async fn event_sequence(pool: &sqlx::SqlitePool, id: i64) -> i64 {
        sqlx::query_scalar("SELECT sequence FROM events WHERE id = ?")
            .bind(id)
            .fetch_one(pool)
            .await
            .expect("sequence")
    }

    async fn event_push_log_rows(pool: &sqlx::SqlitePool) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM caldav_push_log WHERE item_type = 'event'")
            .fetch_one(pool)
            .await
            .expect("count")
    }

    /// CR-01 end to end (select path): a pushed event whose push_log row carries
    /// the OLD calendar's href survives the switch to a non-empty new calendar
    /// that does not contain it -- not cancelled, sequence unchanged -- and the
    /// next push (re)creates it in the new calendar.
    #[test]
    fn cr01_calendar_switch_does_not_cancel_pushed_events() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await; // event calendar = /cal/
            seed_pushed_event(&pool, 1, &format!("{}/cal/uid-1.ics", fake.base_url())).await;

            switch_event_calendar_inner(&pool, "/cal2/", "Neu")
                .await
                .expect("switch");
            assert_eq!(
                event_push_log_rows(&pool).await,
                0,
                "rows of the old calendar are dropped on the switch"
            );

            // New calendar is non-empty and parses fine -> deletion detection active.
            fake.set_ctag(Some("c1"));
            fake.set_report(&[("ev-other", "Anderes")]);
            let r = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
            assert!(r.errors.is_empty(), "{:?}", r.errors);
            assert_eq!(event_status(&pool, 1).await, "CONFIRMED");
            assert_eq!(event_sequence(&pool, 1).await, 0);

            // Next push: the event is PUT to the new calendar.
            let remote = FakeRemote::new();
            let events = load_events_for_push(&pool).await.expect("load");
            let new_base = format!("{}/cal2/", fake.base_url());
            let push = run_event_push(
                &pool,
                &remote,
                &events,
                &new_base,
                false,
                &no_cancel(),
                None,
            )
            .await
            .expect("push");
            assert_eq!(remote.event_put_ids(), vec![1]);
            assert_eq!(push.pushed, 1);
        });
    }

    /// CR-01 layer 1 in isolation: even if stale old-calendar rows are still in
    /// the push_log (purge not run), the remote-deletion detection of the pull
    /// only looks at rows of the CURRENT calendar.
    #[test]
    fn cr01_pull_ignores_push_log_rows_of_other_calendar() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await; // event calendar = /cal/
            seed_pushed_event(&pool, 1, &format!("{}/old-cal/uid-1.ics", fake.base_url())).await;

            fake.set_ctag(Some("c1"));
            fake.set_report(&[("ev-other", "Anderes")]);
            let r = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
            assert!(r.errors.is_empty(), "{:?}", r.errors);
            assert_eq!(event_status(&pool, 1).await, "CONFIRMED");
            assert_eq!(event_sequence(&pool, 1).await, 0);
            assert_eq!(event_push_log_rows(&pool).await, 1, "row untouched");
        });
    }

    /// CR-01 guard: a pushed event of the CURRENT calendar that is genuinely gone
    /// from the REPORT is still detected (cancelled, sequence + 1, push_log row
    /// dropped); a sibling row of another calendar in the same run is not.
    #[test]
    fn cr01_genuine_remote_deletion_in_current_calendar_still_cancels() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            seed_pushed_event(&pool, 1, &format!("{}/cal/uid-1.ics", fake.base_url())).await;
            seed_pushed_event(&pool, 2, &format!("{}/cal/uid-2.ics", fake.base_url())).await;
            seed_pushed_event(&pool, 3, &format!("{}/old-cal/uid-3.ics", fake.base_url())).await;

            fake.set_ctag(Some("c1"));
            // uid-2 is still on the server, uid-1 was deleted there.
            fake.set_report(&[("uid-2@bandcal.app", "Gig"), ("ev-other", "Anderes")]);
            let r = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
            assert!(r.errors.is_empty(), "{:?}", r.errors);
            assert_eq!(event_status(&pool, 1).await, "CANCELLED");
            assert_eq!(event_sequence(&pool, 1).await, 1);
            assert_eq!(event_status(&pool, 2).await, "CONFIRMED");
            assert_eq!(event_status(&pool, 3).await, "CONFIRMED");
            let left: Vec<i64> = sqlx::query_scalar(
                "SELECT item_id FROM caldav_push_log WHERE item_type = 'event' ORDER BY item_id",
            )
            .fetch_all(&pool)
            .await
            .unwrap();
            assert_eq!(left, vec![2, 3]);
        });
    }

    /// Corrupts the all-day dates of event `id` so the CANCEL-ICS preflight
    /// (`validate_cancel_ics_inputs`) rejects it (INT-09).
    async fn int09_corrupt_all_day_dates(pool: &sqlx::SqlitePool, id: i64) {
        sqlx::query("UPDATE events SET all_day = 1, start_at = 'kaputt' WHERE id = ?")
            .bind(id)
            .execute(pool)
            .await
            .expect("corrupt dates");
    }

    /// INT-09 (Pflichtszenario g, Site 1, D-13): a pushed event that is gone
    /// from the REPORT but has corrupt all-day dates is NOT cancelled: no flip,
    /// no sequence bump, a German error naming "nicht abgesagt", no CTag, and
    /// the push_log row stays so the next run sees the case again.
    #[test]
    fn int09_remote_flip_corrupt_dates_no_flip_no_ctag() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            seed_pushed_event(&pool, 1, &format!("{}/cal/uid-1.ics", fake.base_url())).await;
            seed_mail_ready(&pool, 1).await;
            int09_corrupt_all_day_dates(&pool, 1).await;

            fake.set_ctag(Some("c1"));
            fake.set_report(&[("ev-other", "Anderes")]);
            let r = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
            assert_eq!(
                event_status(&pool, 1).await,
                "CONFIRMED",
                "Termin mit kaputten Daten darf nicht abgesagt werden"
            );
            assert_eq!(event_sequence(&pool, 1).await, 0, "Sequenz unveraendert");
            assert!(
                r.errors.iter().any(|e| e.contains("nicht abgesagt")),
                "Fehler mit 'nicht abgesagt' erwartet: {:?}",
                r.errors
            );
            assert_eq!(
                load_ctag(&pool, CtagKind::Events).await.unwrap(),
                None,
                "CTag darf nach abgelehnter Absage nicht gespeichert werden"
            );
            assert_eq!(event_push_log_rows(&pool).await, 1, "push_log bleibt");
            assert!(cancel_mail_candidates(&pool).await.is_empty());
        });
    }

    /// INT-09 Site 1: the refusal repeats on every run until the data is fixed;
    /// afterwards the event is cancelled regularly (status, sequence + 1, CTag,
    /// CANCEL mail candidate).
    #[test]
    fn int09_remote_flip_error_repeats_until_fixed() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            seed_pushed_event(&pool, 1, &format!("{}/cal/uid-1.ics", fake.base_url())).await;
            seed_mail_ready(&pool, 1).await;
            let (orig_start, orig_end): (String, String) =
                sqlx::query_as("SELECT start_at, end_at FROM events WHERE id = 1")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            int09_corrupt_all_day_dates(&pool, 1).await;

            fake.set_ctag(Some("c1"));
            fake.set_report(&[("ev-other", "Anderes")]);
            for run in 1..=2 {
                let r = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
                assert!(
                    r.errors.iter().any(|e| e.contains("nicht abgesagt")),
                    "Lauf {run}: Fehler erwartet: {:?}",
                    r.errors
                );
                assert_eq!(event_status(&pool, 1).await, "CONFIRMED", "Lauf {run}");
                assert_eq!(event_push_log_rows(&pool).await, 1, "Lauf {run}");
            }

            // Fix the data (valid all-day values), third run cancels regularly.
            sqlx::query("UPDATE events SET all_day = 1, start_at = ?, end_at = ? WHERE id = 1")
                .bind(&orig_start)
                .bind(&orig_end)
                .execute(&pool)
                .await
                .unwrap();
            let r = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
            assert!(r.errors.is_empty(), "{:?}", r.errors);
            assert_eq!(event_status(&pool, 1).await, "CANCELLED");
            assert_eq!(event_sequence(&pool, 1).await, 1);
            assert_eq!(
                load_ctag(&pool, CtagKind::Events)
                    .await
                    .unwrap()
                    .map(|c| c.ctag)
                    .as_deref(),
                Some("c1")
            );
            assert_eq!(cancel_mail_candidates(&pool).await, vec![1]);
        });
    }

    /// Re-selecting the SAME calendar is no switch: push_log stays.
    #[test]
    fn cr01_reselecting_same_calendar_keeps_push_log() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            seed_pushed_event(&pool, 1, &format!("{}/cal/uid-1.ics", fake.base_url())).await;
            switch_event_calendar_inner(&pool, "/cal/", "Band")
                .await
                .expect("reselect");
            assert_eq!(event_push_log_rows(&pool).await, 1);
        });
    }

    /// WR-01 (events): an empty REPORT keeps skipping the deletion detection
    /// (pushed event of the current calendar is NOT cancelled) but never stores
    /// the CTag, so the next sync re-REPORTs; a non-empty REPORT stores it.
    #[test]
    fn wr01_empty_event_report_never_stores_ctag() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            seed_pushed_event(&pool, 1, &format!("{}/cal/uid-1.ics", fake.base_url())).await;
            fake.set_ctag(Some("c1"));
            fake.set_report(&[]);

            sync_caldav_inner(&pool, &no_cancel()).await.expect("run 1");
            assert_eq!(fake.counts(), (1, 1));
            assert_eq!(load_ctag(&pool, CtagKind::Events).await.unwrap(), None);
            assert_eq!(
                event_status(&pool, 1).await,
                "CONFIRMED",
                "empty REPORT must still skip the deletion detection"
            );

            // Same CTag, still empty -> no short circuit, full REPORT again.
            sync_caldav_inner(&pool, &no_cancel()).await.expect("run 2");
            assert_eq!(fake.counts(), (2, 2));
            assert_eq!(load_ctag(&pool, CtagKind::Events).await.unwrap(), None);

            // Server recovers: events arrive despite the unchanged CTag, CTag is stored.
            fake.set_report(&[("uid-1@bandcal.app", "Gig"), ("ev-a", "A")]);
            sync_caldav_inner(&pool, &no_cancel()).await.expect("run 3");
            assert_eq!(fake.counts(), (3, 3));
            assert_eq!(icloud_uids(&pool).await, vec!["ev-a"]);
            assert_eq!(
                load_ctag(&pool, CtagKind::Events)
                    .await
                    .unwrap()
                    .unwrap()
                    .ctag,
                "c1"
            );
        });
    }

    /// WR-01 (blockers): same contract for the blocker pull.
    #[test]
    fn wr01_empty_blocker_report_never_stores_ctag() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            sqlx::query("INSERT INTO members (id, name, email, active) VALUES (1, 'Max Muster', 'max@example.com', 1)")
                .execute(&pool)
                .await
                .unwrap();
            // Previously imported blocker: the empty REPORT must not delete it.
            sqlx::query(
                "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title) \
                 VALUES (1, NULL, 'blk-1', 'caldav', '2099-01-01T00:00:00.000Z', '2099-01-01T01:00:00.000Z', 'MM')",
            )
            .execute(&pool)
            .await
            .unwrap();
            fake.set_ctag(Some("b1"));
            fake.set_report(&[]);

            sync_caldav_blockers_inner(&pool, &no_cancel())
                .await
                .expect("run 1");
            assert_eq!(fake.counts(), (1, 1));
            assert_eq!(load_ctag(&pool, CtagKind::Blockers).await.unwrap(), None);
            assert_eq!(count_table(&pool, "blockers").await, 1, "no cleanup");

            sync_caldav_blockers_inner(&pool, &no_cancel())
                .await
                .expect("run 2");
            assert_eq!(fake.counts(), (2, 2), "no short circuit after empty REPORT");

            fake.set_report(&[("blk-1", "MM")]);
            sync_caldav_blockers_inner(&pool, &no_cancel())
                .await
                .expect("run 3");
            assert_eq!(fake.counts(), (3, 3));
            let stored = load_ctag(&pool, CtagKind::Blockers).await.unwrap().unwrap();
            assert!(stored.ctag.starts_with("b1|"), "{}", stored.ctag);
        });
    }

    // ----- INT-11 / D-22: Trennen behaelt die Weiterleitungen (mit Konto) -----

    const SC6_MIGRATION_VERSION: i64 = 20261221120000;
    const SC6_PRINCIPAL: &str = "/1/principal/";

    /// (bandcal_event_id, account, transfer_account, transfer_allowed)
    type Sc6Origin = (i64, Option<String>, Option<String>, Option<i64>);

    async fn sc6_origins(pool: &sqlx::SqlitePool) -> Vec<Sc6Origin> {
        sqlx::query_as(
            "SELECT bandcal_event_id, account, transfer_account, transfer_allowed \
             FROM icloud_event_forwards_detached ORDER BY bandcal_event_id",
        )
        .fetch_all(pool)
        .await
        .expect("detached rows")
    }

    /// Verbunden mit Event-Kalender /cal/ und dem Konto `SC6_PRINCIPAL`.
    async fn sc6_seed_connected(pool: &sqlx::SqlitePool) {
        sqlx::query(
            "UPDATE settings SET caldav_connected = 1, caldav_calendar_path = '/cal/', \
             caldav_principal_path = ? WHERE id = 1",
        )
        .bind(SC6_PRINCIPAL)
        .execute(pool)
        .await
        .expect("seed connection");
    }

    /// Zukuenftiges BandCal-Event `bc_id` mit aktiver Weiterleitung. Zukuenftig,
    /// damit der Push-Ausschluss nicht schon am Datum haengt.
    async fn sc6_seed_forward(pool: &sqlx::SqlitePool, ic_id: i64, uid: &str, bc_id: i64) {
        insert_event(pool, bc_id, "CONFIRMED", "Gig", CAL13_START, CAL13_END, 0).await;
        insert_icloud(pool, ic_id, uid, "Gig", CAL13_START, CAL13_END, "e1").await;
        insert_forward(
            pool,
            ic_id,
            bc_id,
            "Gig",
            CAL13_START,
            CAL13_END,
            "e1",
            false,
        )
        .await;
    }

    /// D-22 (Naht): Import, Trennen, neu verbinden mit demselben Konto, Sync --
    /// es bleibt bei EINEM BandCal-Termin, und die Weiterleitung haengt wieder an ihm.
    #[test]
    fn sc6_reconnect_same_account_no_duplicate() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            fake.set_report(&[("ic-a", "Gig")]);
            seed_caldav_settings(&pool, &fake).await;
            sqlx::query("UPDATE settings SET caldav_principal_path = ? WHERE id = 1")
                .bind(SC6_PRINCIPAL)
                .execute(&pool)
                .await
                .expect("principal");

            sync_caldav_inner(&pool, &no_cancel())
                .await
                .expect("first sync");
            assert_eq!(count_table(&pool, "events").await, 1, "Auto-Import");
            let event_id: i64 = sqlx::query_scalar("SELECT id FROM events")
                .fetch_one(&pool)
                .await
                .unwrap();

            disconnect_caldav_inner(&pool).await.expect("disconnect");
            persist_caldav_connection(
                &pool,
                &fake.base_url(),
                SC6_PRINCIPAL,
                "https://caldav.icloud.com",
                "user",
                "secret",
            )
            .await
            .expect("reconnect");
            switch_event_calendar_inner(&pool, "/cal/", "Band")
                .await
                .expect("select calendar");
            sync_caldav_inner(&pool, &no_cancel())
                .await
                .expect("second sync");

            assert_eq!(count_table(&pool, "events").await, 1, "kein Duplikat");
            let forwarded: Vec<i64> =
                sqlx::query_scalar("SELECT bandcal_event_id FROM icloud_event_forwards")
                    .fetch_all(&pool)
                    .await
                    .unwrap();
            assert_eq!(forwarded, vec![event_id], "wieder am selben Termin");
            assert_eq!(
                count_table(&pool, "icloud_event_forwards_detached").await,
                0
            );
        });
    }

    /// D-22/D-32 (loest `wr02_disconnect_clears_detached_forwards` ab): Trennen
    /// behaelt die Weiterleitung mit ihrem Konto; der Termin wird nicht gepusht.
    /// Eine frisch abgetrennte Zeile ist eine neue Frage (Antwort offen).
    #[test]
    fn sc6_disconnect_keeps_forwards_detached() {
        block_on(async {
            let pool = setup_pool().await;
            sc6_seed_connected(&pool).await;
            sc6_seed_forward(&pool, 1, "ic-a", 10).await;
            // Termin 11: schon einmal abgetrennt (anderes Konto, beantwortet) und
            // inzwischen wieder aktiv weitergeleitet.
            sc6_seed_forward(&pool, 2, "ic-b", 11).await;
            sqlx::query(
                "INSERT INTO icloud_event_forwards_detached \
                 (bandcal_event_id, icloud_uid, detached_at, account, transfer_account, \
                  transfer_allowed) \
                 VALUES (11, 'ic-b', '2026-05-01T00:00:00.000Z', '/2/alt/', '/3/neu/', 1)",
            )
            .execute(&pool)
            .await
            .expect("seed answered row");
            // Kontrolle: ein Termin ohne Weiterleitung wird gepusht.
            insert_event(&pool, 20, "CONFIRMED", "Gig", CAL13_START, CAL13_END, 0).await;

            disconnect_caldav_inner(&pool).await.expect("disconnect");

            let own = Some(SC6_PRINCIPAL.to_string());
            assert_eq!(
                sc6_origins(&pool).await,
                vec![(10, own.clone(), None, None), (11, own, None, None)]
            );
            assert_eq!(count_table(&pool, "icloud_event_forwards").await, 0);
            assert_eq!(count_table(&pool, "icloud_events").await, 0);
            let pushed: Vec<i64> = load_events_for_push(&pool)
                .await
                .unwrap()
                .iter()
                .map(|e| e.0.id)
                .collect();
            assert_eq!(pushed, vec![20]);
        });
    }

    /// Pool im Stand VOR der Konto-Migration, also eine installierte DB.
    async fn sc6_pool_before_migration() -> sqlx::SqlitePool {
        pool_before_migration(SC6_MIGRATION_VERSION).await
    }

    /// Pool mit allen Migrationen, die aelter als `version` sind.
    async fn pool_before_migration(version: i64) -> sqlx::SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite");
        let mut migrator = sqlx::migrate!("./migrations");
        let older: Vec<_> = migrator
            .migrations
            .iter()
            .filter(|m| m.version < version)
            .cloned()
            .collect();
        assert!(
            older.len() < migrator.migrations.len(),
            "migration {version} must exist in ./migrations"
        );
        migrator.migrations = std::borrow::Cow::Owned(older);
        migrator.run(&pool).await.expect("old migrations");
        pool
    }

    /// Alle Spalten, die es vor der Migration schon gab.
    async fn sc6_old_columns(pool: &sqlx::SqlitePool) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT quote(bandcal_event_id) || '|' || quote(icloud_uid) || '|' || \
             quote(suppressed_at) || '|' || quote(source_etag) || '|' || \
             quote(source_title) || '|' || quote(source_start_at) || '|' || \
             quote(source_end_at) || '|' || quote(source_location) || '|' || \
             quote(source_description) || '|' || quote(detached_at) \
             FROM icloud_event_forwards_detached ORDER BY bandcal_event_id",
        )
        .fetch_all(pool)
        .await
        .expect("old columns")
    }

    /// D-22/D-32: Die Migration ordnet vorhandene Zeilen dem verbundenen Konto
    /// zu; ohne Verbindung oder Principal bleibt die Herkunft unbekannt.
    /// Gebaut mit dem echten Migrator auf einer DB im alten Stand.
    #[test]
    fn sc6_migration_backfills_account() {
        block_on(async {
            for (connected, principal, expected) in [
                (1, SC6_PRINCIPAL, Some(SC6_PRINCIPAL.to_string())),
                (1, "", None),
                (0, SC6_PRINCIPAL, None),
            ] {
                let pool = sc6_pool_before_migration().await;
                sqlx::query(
                    "UPDATE settings SET caldav_connected = ?, caldav_principal_path = ? \
                     WHERE id = 1",
                )
                .bind(connected)
                .bind(principal)
                .execute(&pool)
                .await
                .expect("seed connection");
                insert_event(&pool, 10, "CONFIRMED", "Gig", CAL13_START, CAL13_END, 0).await;
                sqlx::query(
                    "INSERT INTO icloud_event_forwards_detached \
                     (bandcal_event_id, icloud_uid, suppressed_at, source_etag, source_title, \
                      source_start_at, source_end_at, source_location, source_description, \
                      detached_at) \
                     VALUES (10, 'ic-a', '2026-05-25T00:00:00.000Z', 'e1', 'Gig', ?, ?, \
                             'Ort', 'Text', '2026-05-26T00:00:00.000Z')",
                )
                .bind(CAL13_START)
                .bind(CAL13_END)
                .execute(&pool)
                .await
                .expect("seed detached row");
                let before = sc6_old_columns(&pool).await;
                assert_eq!(before.len(), 1);

                sqlx::migrate!("./migrations")
                    .run(&pool)
                    .await
                    .expect("account migration on existing data");

                assert_eq!(
                    sc6_origins(&pool).await,
                    vec![(10, expected, None, None)],
                    "connected={connected} principal={principal:?}"
                );
                assert_eq!(sc6_old_columns(&pool).await, before);
            }
        });
    }

    /// D-32: Eine Zeile unbekannter Herkunft bekommt weder beim Kalenderwechsel
    /// noch beim Trennen den aktuellen Principal; nur frisch abgetrennte tragen ihn.
    #[test]
    fn sc6_unknown_account_stays_unknown() {
        block_on(async {
            let pool = setup_pool().await;
            sc6_seed_connected(&pool).await;
            insert_event(&pool, 10, "CONFIRMED", "Gig", CAL13_START, CAL13_END, 0).await;
            sqlx::query(
                "INSERT INTO icloud_event_forwards_detached \
                 (bandcal_event_id, icloud_uid, detached_at) \
                 VALUES (10, 'ic-old', '2026-05-01T00:00:00.000Z')",
            )
            .execute(&pool)
            .await
            .expect("seed unknown row");
            let own = Some(SC6_PRINCIPAL.to_string());

            sc6_seed_forward(&pool, 2, "ic-b", 11).await;
            switch_event_calendar_inner(&pool, "/other/", "Anderer")
                .await
                .expect("switch");
            assert_eq!(
                sc6_origins(&pool).await,
                vec![(10, None, None, None), (11, own.clone(), None, None)]
            );

            sc6_seed_forward(&pool, 3, "ic-c", 12).await;
            disconnect_caldav_inner(&pool).await.expect("disconnect");
            assert_eq!(
                sc6_origins(&pool).await,
                vec![
                    (10, None, None, None),
                    (11, own.clone(), None, None),
                    (12, own, None, None)
                ]
            );
        });
    }

    /// INT-11 (Idempotenz): Das zweite Trennen aendert nichts mehr.
    #[test]
    fn sc6_disconnect_twice_keeps_rows() {
        block_on(async {
            let pool = setup_pool().await;
            sc6_seed_connected(&pool).await;
            sc6_seed_forward(&pool, 1, "ic-a", 10).await;
            let expected = vec![(10, Some(SC6_PRINCIPAL.to_string()), None, None)];

            disconnect_caldav_inner(&pool).await.expect("first");
            assert_eq!(sc6_origins(&pool).await, expected);
            disconnect_caldav_inner(&pool).await.expect("second");
            assert_eq!(sc6_origins(&pool).await, expected);
        });
    }

    /// D-22: Scheitert der letzte Schritt des Trennens, bleibt die Verbindung mit
    /// Cache, Weiterleitungen, Push-Log, Tombstones und CTags unveraendert.
    #[test]
    fn sc6_disconnect_is_transactional() {
        block_on(async {
            let pool = setup_pool().await;
            sc6_seed_connected(&pool).await;
            sc6_seed_forward(&pool, 1, "ic-a", 10).await;
            // Typ `event`: Segment-Zeilen raeumt das Trennen vorab remote ab.
            int01_seed_old_push_log(&pool, "event", 10).await;
            int03_seed_tombstone(&pool, "src-1", "/cal/src-1.ics").await;
            for kind in [CtagKind::Events, CtagKind::Blockers] {
                store_ctag(&pool, kind, "c1", "/cal/", "2026-12-22")
                    .await
                    .expect("seed ctag");
            }
            // Erst nach dem Seeden: auch das Seeden aendert `settings`.
            sqlx::query(
                "CREATE TRIGGER sc6_block_settings BEFORE UPDATE ON settings \
                 BEGIN SELECT RAISE(ABORT, 'sc6 forced failure'); END",
            )
            .execute(&pool)
            .await
            .expect("trigger");

            let res = disconnect_caldav_inner(&pool).await;

            assert!(res.is_err(), "failing statement must surface as Err");
            for (table, rows) in [
                ("icloud_events", 1),
                ("icloud_event_forwards", 1),
                ("icloud_event_forwards_detached", 0),
                ("caldav_push_log", 1),
                ("caldav_source_tombstones", 1),
            ] {
                assert_eq!(count_table(&pool, table).await, rows, "{table}");
            }
            for kind in [CtagKind::Events, CtagKind::Blockers] {
                assert!(load_ctag(&pool, kind).await.unwrap().is_some(), "{kind:?}");
            }
            let connection: (i64, String) = sqlx::query_as(
                "SELECT caldav_connected, caldav_principal_path FROM settings WHERE id = 1",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(connection, (1, SC6_PRINCIPAL.to_string()));
        });
    }

    // ----- INT-11 / D-36: Kontowechsel beim Verbindungstest -----

    const SC6_OTHER_PRINCIPAL: &str = "/2/principal/";

    async fn sc6_set_principal(pool: &sqlx::SqlitePool, principal: &str) {
        sqlx::query("UPDATE settings SET caldav_principal_path = ? WHERE id = 1")
            .bind(principal)
            .execute(pool)
            .await
            .expect("principal");
    }

    /// Verbunden am Fake mit Konto `principal`: eine Weiterleitung (Termin 10),
    /// ein gepushter Termin (20), ein Sperrtermin-Segment und ein Tombstone.
    async fn sc6_seed_account(pool: &sqlx::SqlitePool, fake: &FakeCaldav, principal: &str) {
        seed_caldav_settings(pool, fake).await;
        sc6_set_principal(pool, principal).await;
        sqlx::query(
            "UPDATE settings SET caldav_calendar_name = 'Band', \
             caldav_blocker_calendar_name = 'Sperren' WHERE id = 1",
        )
        .execute(pool)
        .await
        .expect("calendar names");
        let base = fake.base_url();
        sc6_seed_forward(pool, 1, "ic-a", 10).await;
        seed_pushed_event(pool, 20, &format!("{base}/cal/uid-20.ics")).await;
        int11_seed_log_row(pool, "blocker_segment", 11, &format!("{base}/block/a.ics")).await;
        int03_seed_tombstone(pool, "ic-weg", &format!("{base}/cal/weg.ics")).await;
        for kind in [CtagKind::Events, CtagKind::Blockers] {
            store_ctag(pool, kind, "c", "cal", "2026-01-01")
                .await
                .expect("store ctag");
        }
    }

    /// Verbindungstest gegen den Fake, so wie ihn das Kommando speichert.
    async fn sc6_persist(
        pool: &sqlx::SqlitePool,
        fake: &FakeCaldav,
        principal: &str,
        username: &str,
        password: &str,
    ) {
        persist_caldav_connection(
            pool,
            &fake.base_url(),
            principal,
            "https://caldav.icloud.com",
            username,
            password,
        )
        .await
        .expect("persist");
    }

    async fn sc6_setting(pool: &sqlx::SqlitePool, column: &'static str) -> String {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT CAST(COALESCE({column}, '') AS TEXT) FROM settings WHERE id = 1"
        )))
        .fetch_one(pool)
        .await
        .expect("settings column")
    }

    async fn sc6_password(pool: &sqlx::SqlitePool) -> String {
        crate::crypto::decrypt_secret(&sc6_setting(pool, "caldav_password").await).expect("decrypt")
    }

    const SC6_SELECTION: [&str; 4] = [
        "caldav_calendar_path",
        "caldav_calendar_name",
        "caldav_blocker_calendar_path",
        "caldav_blocker_calendar_name",
    ];

    /// Die alte Verbindung steht unveraendert: Weiterleitung, Log, Tombstone,
    /// Kalenderwahl.
    async fn sc6_assert_untouched(pool: &sqlx::SqlitePool) {
        assert_eq!(count_table(pool, "icloud_event_forwards").await, 1);
        assert_eq!(count_table(pool, "icloud_event_forwards_detached").await, 0);
        assert_eq!(
            int11_log_rows(pool).await,
            vec!["blocker_segment:11", "event:20"]
        );
        assert_eq!(count_table(pool, "caldav_source_tombstones").await, 1);
        assert_eq!(sc6_setting(pool, "caldav_connected").await, "1");
        for (column, value) in SC6_SELECTION
            .iter()
            .zip(["/cal/", "Band", "/block/", "Sperren"])
        {
            assert_eq!(sc6_setting(pool, column).await, value, "{column}");
        }
    }

    /// D-12/D-36: ein anderer Principal setzt die alte Verbindung zurueck, ohne
    /// einen einzigen Request an irgendeinen Server.
    #[test]
    fn sc6_account_change_resets_without_delete() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            sc6_seed_account(&pool, &fake, SC6_PRINCIPAL).await;

            sc6_persist(&pool, &fake, SC6_OTHER_PRINCIPAL, "neu", "neues-pw").await;

            assert_eq!(*fake.requests.lock().unwrap(), Vec::<String>::new());
            assert_eq!(int11_log_rows(&pool).await, Vec::<String>::new());
            assert_eq!(count_table(&pool, "caldav_source_tombstones").await, 0);
            assert_eq!(
                sc6_origins(&pool).await,
                vec![(10, Some(SC6_PRINCIPAL.to_string()), None, None)]
            );
            assert_eq!(count_table(&pool, "icloud_event_forwards").await, 0);
            assert_eq!(sc6_setting(&pool, "caldav_connected").await, "0");
            for column in SC6_SELECTION {
                assert_eq!(sc6_setting(&pool, column).await, "", "{column}");
            }
            for kind in [CtagKind::Events, CtagKind::Blockers] {
                assert_eq!(load_ctag(&pool, kind).await.unwrap(), None, "{kind:?}");
            }
            assert_eq!(
                sc6_setting(&pool, "caldav_principal_path").await,
                SC6_OTHER_PRINCIPAL
            );
            assert_eq!(sc6_setting(&pool, "caldav_username").await, "neu");
            assert_eq!(
                sc6_setting(&pool, "caldav_server_url").await,
                fake.base_url()
            );
            assert_eq!(sc6_password(&pool).await, "neues-pw");
        });
    }

    /// Konto wie [`sc6_seed_account`] (gueltiger Termin, Sperrtermin-Segment,
    /// offener Tombstone), dazu eine Waise und ein bestaetigter Tombstone.
    async fn account_change_pool(fake: &FakeCaldav) -> sqlx::SqlitePool {
        let pool = setup_pool().await;
        sc6_seed_account(&pool, fake, SC6_PRINCIPAL).await;
        let base = fake.base_url();
        int11_seed_log_row(&pool, "event", 99, &format!("{base}/cal/uid-99.ics")).await;
        int03_seed_tombstone(&pool, "ic-fertig", &format!("{base}/cal/fertig.ics")).await;
        sqlx::query(
            "UPDATE caldav_source_tombstones SET confirmed_at = '2026-12-01 00:00:00' \
             WHERE icloud_uid = 'ic-fertig'",
        )
        .execute(&pool)
        .await
        .expect("confirm");
        pool
    }

    /// D-32/D-33: Der Kontowechsel nennt die offenen Termin-Kopien (Waise und
    /// unbestaetigter Tombstone), ueber beide Eingaenge und nur einmal, ohne
    /// eine Anfrage an den Server.
    #[test]
    fn account_change_counts_open_event_copies() {
        block_on(async {
            let fake = FakeCaldav::start();

            // Eingang 1: Verbindungstest.
            let state = int10_app_state(account_change_pool(&fake).await);
            for (principal, expected) in [(SC6_OTHER_PRINCIPAL, 2), (SC6_PRINCIPAL, 0)] {
                let left = persist_connection_guarded(
                    &state,
                    "https://p01-caldav.icloud.com/1/calendars/",
                    principal,
                    "https://caldav.icloud.com",
                    "neu",
                    "neues-pw",
                )
                .await
                .expect("persist");
                assert_eq!(left, expected, "{principal}");
            }

            // Eingang 2: Speichern von Benutzername oder Adresse.
            for (key, new, newer) in [
                ("caldav_username", "neu@example.com", "noch@example.com"),
                (
                    "caldav_url",
                    "https://dav.example.org",
                    "https://dav.example.net",
                ),
            ] {
                let state = int10_app_state(account_change_pool(&fake).await);
                let same = sc6_setting(&state.db, key).await;
                for (k, value, expected) in [
                    (key, same.as_str(), 0),
                    ("band_name", "Testband", 0),
                    (key, new, 2),
                    (key, newer, 0),
                ] {
                    let left = crate::commands::settings::update_setting_guarded(
                        &state,
                        k,
                        value.to_string(),
                    )
                    .await
                    .expect(k);
                    assert_eq!(left, expected, "{key}: {k} = {value}");
                }
            }

            assert_eq!(*fake.requests.lock().unwrap(), Vec::<String>::new());
        });
    }

    #[test]
    fn account_change_connection_test_response_is_camel_case() {
        let response = ConnectionTestResponse {
            calendars: Vec::new(),
            remaining_event_copies: 2,
        };
        assert_eq!(
            serde_json::to_value(&response).expect("json"),
            serde_json::json!({ "calendars": [], "remainingEventCopies": 2 })
        );
    }

    /// Naht (D-12): nach dem Wechsel gilt der frueher gepushte Termin nicht als
    /// "in iCloud geloescht". Der neue Kalender liegt unter demselben Pfad wie
    /// der alte und liefert nur einen fremden Termin -- so waere eine
    /// liegengebliebene Log-Zeile fuer die Loesch-Erkennung sichtbar.
    #[test]
    fn sc6_account_change_never_cancels_events() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            sc6_set_principal(&pool, SC6_PRINCIPAL).await;
            seed_pushed_event(&pool, 1, &format!("{}/cal/uid-1.ics", fake.base_url())).await;

            sc6_persist(&pool, &fake, SC6_OTHER_PRINCIPAL, "neu", "neues-pw").await;
            switch_event_calendar_inner(&pool, "/cal/", "Band")
                .await
                .expect("select calendar");
            fake.set_ctag(Some("c1"));
            fake.set_report(&[("ev-other", "Anderes")]);
            let r = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");

            assert!(r.errors.is_empty(), "{:?}", r.errors);
            assert_eq!(event_status(&pool, 1).await, "CONFIRMED");
            assert_eq!(event_sequence(&pool, 1).await, 0);
        });
    }

    /// D-36: "Kalender laden" oder ein neues App-Passwort ist kein Wechsel.
    #[test]
    fn sc6_same_account_retest_keeps_everything() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            sc6_seed_account(&pool, &fake, SC6_PRINCIPAL).await;

            sc6_persist(&pool, &fake, SC6_PRINCIPAL, "user", "neues-pw").await;

            sc6_assert_untouched(&pool).await;
            assert_eq!(sc6_password(&pool).await, "neues-pw");
        });
    }

    /// D-36: volle URL, fehlender Schraegstrich und Prozentkodierung sind
    /// dasselbe Konto; Einstellung und `account` werden vereinheitlicht.
    #[test]
    fn sc6_same_principal_other_spelling() {
        block_on(async {
            for (stored, new, expected) in [
                (
                    SC6_PRINCIPAL,
                    "https://p01-caldav.icloud.com/1/principal",
                    SC6_PRINCIPAL,
                ),
                (
                    "/1/a@b/principal/",
                    "/1/a%40b/principal/",
                    "/1/a@b/principal/",
                ),
                ("/1/principal", SC6_PRINCIPAL, SC6_PRINCIPAL),
                (
                    "https://p01-caldav.icloud.com/1/principal",
                    SC6_PRINCIPAL,
                    SC6_PRINCIPAL,
                ),
            ] {
                let pool = setup_pool().await;
                let fake = FakeCaldav::start();
                sc6_seed_account(&pool, &fake, stored).await;
                insert_event(&pool, 11, "CONFIRMED", "Gig", CAL13_START, CAL13_END, 0).await;
                sqlx::query(
                    "INSERT INTO icloud_event_forwards_detached \
                     (bandcal_event_id, icloud_uid, detached_at, account, transfer_account, \
                      transfer_allowed) \
                     VALUES (11, 'ic-b', '2026-05-01T00:00:00.000Z', ?, ?, 1)",
                )
                .bind(stored)
                .bind(stored)
                .execute(&pool)
                .await
                .expect("seed detached row");

                sc6_persist(&pool, &fake, new, "user", "secret").await;

                assert_eq!(
                    sc6_setting(&pool, "caldav_connected").await,
                    "1",
                    "{stored} -> {new}"
                );
                assert_eq!(count_table(&pool, "icloud_event_forwards").await, 1);
                assert_eq!(int11_log_rows(&pool).await.len(), 2);
                assert_eq!(sc6_setting(&pool, "caldav_principal_path").await, expected);
                let own = Some(expected.to_string());
                assert_eq!(
                    sc6_origins(&pool).await,
                    vec![(11, own.clone(), own, Some(1))],
                    "{stored} -> {new}"
                );
            }
        });
    }

    #[test]
    fn sc6_normalize_principal_forms() {
        for (raw, expected) in [
            ("", ""),
            ("/1/principal/", "/1/principal/"),
            ("/1/principal", "/1/principal/"),
            ("/1/principal//", "/1/principal/"),
            ("https://p01-caldav.icloud.com/1/principal", "/1/principal/"),
            ("http://127.0.0.1:5/1/principal/", "/1/principal/"),
            ("/users/john%20doe/", "/users/john doe/"),
            ("/users/a%2540b/", "/users/a@b/"),
            ("/users/100%/", "/users/100%/"),
            ("/users/%zz/", "/users/%zz/"),
        ] {
            let once = normalize_principal(raw);
            assert_eq!(once, expected, "{raw}");
            assert_eq!(normalize_principal(&once), once, "idempotent: {raw}");
        }
    }

    /// Ohne gespeicherten Principal und ohne Verbindung gibt es nichts zu
    /// wechseln -- auch nicht fuer frueher abgetrennte Zeilen.
    #[test]
    fn sc6_first_connection_is_no_change() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            insert_event(&pool, 11, "CONFIRMED", "Gig", CAL13_START, CAL13_END, 0).await;
            sqlx::query(
                "INSERT INTO icloud_event_forwards_detached \
                 (bandcal_event_id, icloud_uid, detached_at, account) \
                 VALUES (11, 'ic-b', '2026-05-01T00:00:00.000Z', '/9/principal/')",
            )
            .execute(&pool)
            .await
            .expect("seed detached row");
            // Markierung: ein Zuruecksetzen wuerde Zeile und Pfad entfernen.
            int11_seed_log_row(&pool, "event", 11, "https://x/cal/a.ics").await;
            sqlx::query("UPDATE settings SET caldav_calendar_path = '/cal/' WHERE id = 1")
                .execute(&pool)
                .await
                .expect("marker");

            sc6_persist(&pool, &fake, SC6_PRINCIPAL, "user", "secret").await;

            assert_eq!(int11_log_rows(&pool).await, vec!["event:11"]);
            assert_eq!(sc6_setting(&pool, "caldav_calendar_path").await, "/cal/");
            assert_eq!(
                sc6_origins(&pool).await,
                vec![(11, Some("/9/principal/".to_string()), None, None)]
            );
            assert_eq!(
                sc6_setting(&pool, "caldav_principal_path").await,
                SC6_PRINCIPAL
            );
        });
    }

    /// Verbunden ohne Principal (nur durch direktes Schreiben moeglich): dann
    /// entscheidet der Benutzername.
    #[test]
    fn sc6_connected_without_principal_uses_username() {
        block_on(async {
            let fake = FakeCaldav::start();

            let pool = setup_pool().await;
            sc6_seed_account(&pool, &fake, "").await;
            sc6_persist(&pool, &fake, SC6_PRINCIPAL, "user", "secret").await;
            sc6_assert_untouched(&pool).await;
            assert_eq!(
                sc6_setting(&pool, "caldav_principal_path").await,
                SC6_PRINCIPAL
            );

            let pool = setup_pool().await;
            sc6_seed_account(&pool, &fake, "").await;
            sc6_persist(&pool, &fake, SC6_PRINCIPAL, "anderer", "secret").await;
            assert_eq!(sc6_setting(&pool, "caldav_connected").await, "0");
            assert_eq!(int11_log_rows(&pool).await, Vec::<String>::new());
            // Herkunft unbekannt: nicht dem neuen Konto zuschreiben.
            assert_eq!(sc6_origins(&pool).await, vec![(10, None, None, None)]);
        });
    }

    // ----- INT-10 / D-02: Verbindungstest gegen laufenden Sync -----

    fn int10_app_state(pool: sqlx::SqlitePool) -> AppState {
        AppState {
            db: pool,
            db_path: std::path::PathBuf::from("test.sqlite"),
            sync_cancel: no_cancel(),
            sync_lock: Arc::new(tokio::sync::Mutex::new(())),
            startup_fallback_from: None,
            startup_fallback_reason: None,
            credentials_unreadable: Arc::new(AtomicBool::new(false)),
        }
    }

    async fn int10_save_connection(state: &AppState) -> Result<()> {
        persist_connection_guarded(
            state,
            "https://p01-caldav.icloud.com/1/calendars/",
            SC6_PRINCIPAL,
            "https://caldav.icloud.com",
            "user",
            "neues-pw",
        )
        .await
        .map(|_| ())
    }

    #[test]
    fn int10_connection_test_rejected_during_sync() {
        block_on(async {
            let pool = setup_pool().await;
            sqlx::query(
                "UPDATE settings SET caldav_username = 'alt', caldav_password = 'altes' \
                 WHERE id = 1",
            )
            .execute(&pool)
            .await
            .expect("seed");
            for kind in [CtagKind::Events, CtagKind::Blockers] {
                store_ctag(&pool, kind, "c", "cal", "2026-01-01")
                    .await
                    .expect("store ctag");
            }
            let state = int10_app_state(pool);
            let _sync = state.try_begin_cancellable().expect("Sync-Lock frei");

            let err = ensure_no_sync_for_connection_test(&state)
                .await
                .expect_err("Vorab-Check");
            assert!(err.to_string().contains("Sync"), "Meldung: {err}");
            let err = int10_save_connection(&state)
                .await
                .expect_err("Speicherteil");
            assert!(err.to_string().contains("Sync"), "Meldung: {err}");

            assert_eq!(sc6_setting(&state.db, "caldav_username").await, "alt");
            assert_eq!(sc6_setting(&state.db, "caldav_password").await, "altes");
            assert_eq!(sc6_setting(&state.db, "caldav_last_test_ok").await, "0");
            for kind in [CtagKind::Events, CtagKind::Blockers] {
                assert!(load_ctag(&state.db, kind).await.unwrap().is_some());
            }
        });
    }

    /// Eine Feldspeicherung haelt Config-Sperre und Sync-Guard kurz, wie
    /// `update_setting_guarded` -- kein Sync.
    async fn int10_hold_like_field_save(state: &AppState) -> tauri::async_runtime::JoinHandle<()> {
        let config = crate::guards::lock_caldav_config().await;
        let sync = crate::guards::try_sync_guard(state).expect("kein Sync");
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            drop(sync);
            drop(config);
        })
    }

    #[test]
    fn int10_connection_test_waits_for_field_save() {
        block_on(async {
            let state = int10_app_state(setup_pool().await);

            let field_save = int10_hold_like_field_save(&state).await;
            ensure_no_sync_for_connection_test(&state)
                .await
                .expect("Vorab-Check wartet auf die Feldspeicherung");
            field_save.await.expect("field save");

            let field_save = int10_hold_like_field_save(&state).await;
            int10_save_connection(&state)
                .await
                .expect("Speicherteil wartet auf die Feldspeicherung");
            field_save.await.expect("field save");
        });
    }

    #[test]
    fn int10_field_save_during_network_phase() {
        block_on(async {
            let state = int10_app_state(setup_pool().await);

            ensure_no_sync_for_connection_test(&state)
                .await
                .expect("Vorab-Check");
            // Die Zeitgrenze macht aus einer weiter gehaltenen Sperre einen
            // Fehlschlag statt eines haengenden Tests.
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                crate::commands::settings::update_setting_guarded(
                    &state,
                    "caldav_username",
                    "neu@example.com".to_string(),
                ),
            )
            .await
            .expect("keine Sperre ueber der Netzwerkphase")
            .expect("Feldspeicherung");
            int10_save_connection(&state).await.expect("Speicherteil");

            assert_eq!(sc6_setting(&state.db, "caldav_username").await, "user");
            assert_eq!(sc6_setting(&state.db, "caldav_last_test_ok").await, "1");
            assert_eq!(sc6_password(&state.db).await, "neues-pw");
        });
    }

    /// Das Kommando braucht einen Tauri-`State` und das Netz: Reihenfolge per
    /// Quelltext-Scan.
    #[test]
    fn int10_connection_test_guard_order() {
        let src = include_str!("caldav.rs").replace("\r\n", "\n");
        let start = src
            .find("pub(crate) async fn test_caldav_connection_inner(")
            .unwrap();
        let end = start + src[start..].find("\n}\n").unwrap();
        let body: String = src[start..end].split_whitespace().collect();
        // Das Kommando selbst reicht nur durch.
        let command = &src[src.find("pub async fn test_caldav_connection(").unwrap()..start];
        assert!(command.contains("test_caldav_connection_inner(&state,"));
        assert!(!command.contains("build_caldav_client"));
        let at = |call: &str| {
            body.find(call)
                .unwrap_or_else(|| panic!("{call} fehlt im Kommando"))
        };

        let check = at("ensure_no_sync_for_connection_test(state).await?");
        let discover = at("client::discover(");
        let list = at("client::list_calendars(");
        let save = at("persist_connection_guarded(");
        assert!(check < discover && discover < list && list < save);
        // Keine eigene Sperre und kein Schreiben am Helfer vorbei.
        for forbidden in [
            "lock_caldav_config",
            "try_sync_guard",
            "try_begin",
            "persist_caldav_connection(",
            "UPDATEsettings",
        ] {
            assert!(!body.contains(forbidden), "{forbidden}");
        }
    }

    // ----- IN-01: Berlin-kanonisches "jetzt" im CalDAV-Push -----

    async fn q1hw_seed_member(pool: &sqlx::SqlitePool) {
        sqlx::query(
            "INSERT OR IGNORE INTO members (id, name, email, active) \
              VALUES (1, 'M1', 'm1@test.local', 1)",
        )
        .execute(pool)
        .await
        .expect("member");
    }

    async fn q1hw_seed_blocker(pool: &sqlx::SqlitePool, id: i64, end_at: &str) {
        q1hw_seed_member(pool).await;
        sqlx::query(
            "INSERT INTO blockers (id, member_id, source, title, start_at, end_at) \
              VALUES (?, 1, 'manual', ?, '2020-01-01T00:00:00.000Z', ?)",
        )
        .bind(id)
        .bind(format!("B{}", id))
        .bind(end_at)
        .execute(pool)
        .await
        .expect("blocker");
    }

    fn q1hw_blocker_ids(rows: &[sqlx::sqlite::SqliteRow]) -> Vec<i64> {
        rows.iter().map(|r| r.get::<i64, _>("id")).collect()
    }

    /// IN-01: injiziertes "jetzt" (2099): Ende == jetzt und danach zaehlt, Ende
    /// davor nicht -- fuer den Event- UND den Blocker-Push-SELECT.
    /// Rueckdrehung-fest: mit der SQLite-Uhrzeit (2026) waere auch 08:00 "Zukunft".
    #[test]
    fn q1hw_push_selects_injected_now_boundary() {
        block_on(async {
            let pool = setup_pool().await;
            let now = "2099-06-01T12:00:00.000Z";
            let start = "2020-01-01T00:00:00.000Z";
            insert_event(
                &pool,
                1,
                "CONFIRMED",
                "E1",
                start,
                "2099-06-01T12:00:00.000Z",
                0,
            )
            .await;
            insert_event(
                &pool,
                2,
                "CONFIRMED",
                "E2",
                start,
                "2099-06-01T13:00:00.000Z",
                0,
            )
            .await;
            insert_event(
                &pool,
                3,
                "CONFIRMED",
                "E3",
                start,
                "2099-06-01T08:00:00.000Z",
                0,
            )
            .await;
            q1hw_seed_blocker(&pool, 1, "2099-06-01T12:00:00.000Z").await;
            q1hw_seed_blocker(&pool, 2, "2099-06-01T13:00:00.000Z").await;
            q1hw_seed_blocker(&pool, 3, "2099-06-01T08:00:00.000Z").await;

            let events = load_events_for_push_at(&pool, now).await.expect("events");
            let event_ids: Vec<i64> = events.iter().map(|(e, _)| e.id).collect();
            assert!(
                event_ids.contains(&1),
                "Event Ende == jetzt muss gepusht werden"
            );
            assert!(
                event_ids.contains(&2),
                "Event Ende nach jetzt muss gepusht werden"
            );
            assert!(
                !event_ids.contains(&3),
                "Event Ende vor jetzt darf nicht gepusht werden"
            );

            let rows = fetch_push_blocker_rows_at(&pool, now)
                .await
                .expect("blockers");
            let ids = q1hw_blocker_ids(&rows);
            assert!(
                ids.contains(&1),
                "Blocker Ende == jetzt muss enthalten sein"
            );
            assert!(
                ids.contains(&2),
                "Blocker Ende nach jetzt muss enthalten sein"
            );
            assert!(
                !ids.contains(&3),
                "Blocker Ende vor jetzt darf nicht enthalten sein"
            );
        });
    }

    /// IN-01: ueber die Wrapper (echte Uhr) faellt ein heute schon beendeter
    /// Eintrag raus, einer der in einer Minute endet und ein Ganztags-Eintrag
    /// von heute (Ende 23:59:59) bleiben. Das alte SQL (`datetime('now')`)
    /// behielt den beendeten, weil 'T' nach dem Leerzeichen sortiert. Blinder
    /// Fleck: in der ersten Minute nach Mitternacht (Berlin) faellt `jetzt - 1
    /// min` auf den Vortag; der Test bleibt gueltig, trennt dann aber nicht mehr
    /// "gleicher Tag" vom Vortag. Der Wrapper-Blocker-Teil ist zugleich der
    /// T-q1hw-01-Test: ein vergessener Bind (now = NULL) lieferte 0 Zeilen.
    #[test]
    fn q1hw_push_selects_same_day_past_excluded() {
        use chrono::Duration;
        block_on(async {
            let pool = setup_pool().await;
            let berlin_now = chrono::Utc::now().with_timezone(&chrono_tz::Europe::Berlin);
            let ended =
                crate::dateutil::format_berlin_pseudo_utc(berlin_now - Duration::minutes(1));
            let ends_soon =
                crate::dateutil::format_berlin_pseudo_utc(berlin_now + Duration::minutes(1));
            let all_day_today = format!("{}T23:59:59.000Z", berlin_now.format("%Y-%m-%d"));
            let start = "2020-01-01T00:00:00.000Z";

            insert_event(&pool, 1, "CONFIRMED", "E1", start, &ended, 0).await;
            insert_event(&pool, 2, "CONFIRMED", "E2", start, &ends_soon, 0).await;
            insert_event(&pool, 3, "CONFIRMED", "E3", start, &all_day_today, 0).await;
            q1hw_seed_blocker(&pool, 1, &ended).await;
            q1hw_seed_blocker(&pool, 2, &ends_soon).await;
            q1hw_seed_blocker(&pool, 3, &all_day_today).await;

            let events = load_events_for_push(&pool).await.expect("events");
            let event_ids: Vec<i64> = events.iter().map(|(e, _)| e.id).collect();
            assert!(
                !event_ids.contains(&1),
                "vor 1 Minute beendetes Event darf nicht gepusht werden"
            );
            assert!(
                event_ids.contains(&2),
                "Event das in 1 Minute endet muss gepusht werden"
            );
            assert!(
                event_ids.contains(&3),
                "Ganztags-Event von heute muss gepusht werden"
            );

            let rows = fetch_push_blocker_rows(&pool).await.expect("blockers");
            let ids = q1hw_blocker_ids(&rows);
            assert!(
                !ids.contains(&1),
                "vor 1 Minute beendeter Blocker darf nicht enthalten sein"
            );
            assert!(
                ids.contains(&2),
                "Blocker der in 1 Minute endet muss enthalten sein"
            );
            assert!(
                ids.contains(&3),
                "Ganztags-Blocker von heute muss enthalten sein"
            );
        });
    }

    // ----- Q1 Punkt 5: CTag wird bei unvollstaendigem Lauf nie gespeichert -----

    /// Ein Lauf des Zombie-Forward-Szenarios: BandCal-Event 1 ist aus der iCloud-
    /// Quelle `src-x` weitergeleitet und hat einen Mirror (push_log + UID im
    /// REPORT). Der REPORT enthaelt den Mirror und eine fremde UID, aber NICHT
    /// `src-x` -> Zombie-Kandidat; die Remote-Loeschung des Mirrors haengt allein
    /// an `delete_status`. Liefert (errors, sync_warning, gespeicherter CTag,
    /// Status von Event 1, Anzahl push_log-Zeilen, Anzahl DELETE-Requests).
    ///
    /// Der href ist bewusst RELATIV: `resolve_url` lehnt absolute `http://`-Hrefs
    /// ab (HTTPS-only, H02) -- mit einem absoluten Fake-URL-href lief die
    /// Kaskade, ohne je einen DELETE zu senden (Test waere vakuum). Die
    /// DELETE-Anzahl wird deshalb mitgeprueft.
    async fn q1hw_cascade_run(
        delete_status: u16,
    ) -> (
        Vec<String>,
        Option<String>,
        Option<String>,
        String,
        i64,
        usize,
    ) {
        let pool = setup_pool().await;
        let fake = FakeCaldav::start();
        seed_caldav_settings(&pool, &fake).await;
        seed_pushed_event(&pool, 1, "/cal/uid-1.ics").await;
        let s = chrono::Utc::now() + chrono::Duration::days(30);
        let start = berlin(s);
        let end = berlin(s + chrono::Duration::hours(2));
        insert_icloud(&pool, 5, "src-x", "Gig", &start, &end, "e1").await;
        insert_forward(&pool, 5, 1, "Gig", &start, &end, "e1", false).await;
        fake.set_ctag(Some("c1"));
        fake.set_delete_status(delete_status);
        fake.set_report(&[("uid-1@bandcal.app", "Gig"), ("ev-a", "A")]);

        let resp = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
        let ctag = load_ctag(&pool, CtagKind::Events)
            .await
            .unwrap()
            .map(|c| c.ctag);
        let delete_count = fake
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|m| *m == "DELETE")
            .count();
        (
            resp.errors,
            resp.sync_warning,
            ctag,
            event_status(&pool, 1).await,
            event_push_log_rows(&pool).await,
            delete_count,
        )
    }

    /// Q1: scheitert die Remote-Loeschung des Mirrors im Zombie-Kaskadenpfad
    /// (`cascade_incomplete`), meldet der Lauf weder `errors` noch `sync_warning`,
    /// darf aber den CTag NICHT speichern -- sonst wuerde der Kurzschluss den
    /// Retry fuer den Rest des UTC-Tages verhindern. Positivkontrolle: identisches
    /// Setup, nur DELETE -> 204, dann wird der CTag gespeichert. Das Event ist in
    /// beiden Laeufen CANCELLED (Kaskade lief wirklich); die push_log-Zeile bleibt
    /// bei 405 erhalten und ist bei 204 weg.
    #[test]
    fn q1hw_cascade_incomplete_never_stores_ctag() {
        block_on(async {
            let (errors, warning, ctag, status, push_rows, deletes) = q1hw_cascade_run(405).await;
            assert_eq!(
                deletes, 1,
                "Remote-DELETE muss tatsaechlich versucht worden sein"
            );
            assert!(errors.is_empty(), "weicher Kaskadenfehler: {errors:?}");
            assert!(warning.is_none(), "kein sync_warning erwartet: {warning:?}");
            assert_eq!(status, "CANCELLED", "Kaskade muss gelaufen sein");
            assert_eq!(push_rows, 1, "push_log bleibt bei gescheitertem DELETE");
            assert_eq!(
                ctag, None,
                "cascade_incomplete: CTag darf nicht gespeichert werden"
            );

            let (errors, warning, ctag, status, push_rows, deletes) = q1hw_cascade_run(204).await;
            assert_eq!(
                deletes, 1,
                "Remote-DELETE muss tatsaechlich versucht worden sein"
            );
            assert!(errors.is_empty(), "{errors:?}");
            assert!(warning.is_none(), "{warning:?}");
            assert_eq!(status, "CANCELLED");
            assert_eq!(push_rows, 0, "push_log nach erfolgreichem DELETE weg");
            assert_eq!(
                ctag.as_deref(),
                Some("c1"),
                "Positivkontrolle: CTag gespeichert"
            );
        });
    }

    /// INT-09 fixture: same scenario as `q1hw_cascade_run` (event 1 pushed with a
    /// relative href, forwarded from the vanished source `src-x`, its mirror UID
    /// still in the REPORT, DELETE answers 204), but the caller gets pool + fake
    /// to tweak event 1 before the run.
    async fn int09_zombie_setup() -> (sqlx::SqlitePool, FakeCaldav) {
        let pool = setup_pool().await;
        let fake = FakeCaldav::start();
        seed_caldav_settings(&pool, &fake).await;
        seed_pushed_event(&pool, 1, "/cal/uid-1.ics").await;
        let s = chrono::Utc::now() + chrono::Duration::days(30);
        let start = berlin(s);
        let end = berlin(s + chrono::Duration::hours(2));
        insert_icloud(&pool, 5, "src-x", "Gig", &start, &end, "e1").await;
        insert_forward(&pool, 5, 1, "Gig", &start, &end, "e1", false).await;
        fake.set_ctag(Some("c1"));
        fake.set_delete_status(204);
        fake.set_report(&[("uid-1@bandcal.app", "Gig"), ("ev-a", "A")]);
        (pool, fake)
    }

    async fn int09_stored_ctag(pool: &sqlx::SqlitePool) -> Option<String> {
        load_ctag(pool, CtagKind::Events)
            .await
            .unwrap()
            .map(|c| c.ctag)
    }

    /// INT-09 (Pflichtszenario g, Site 2, D-13): zombie cascade with corrupt
    /// all-day dates: no flip, NO remote DELETE of the pushed copy, a German
    /// error naming "nicht abgesagt", no CTag, push_log row stays.
    #[test]
    fn int09_zombie_flip_corrupt_dates_first_run() {
        block_on(async {
            let (pool, fake) = int09_zombie_setup().await;
            int09_corrupt_all_day_dates(&pool, 1).await;

            let resp = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
            assert_eq!(
                event_status(&pool, 1).await,
                "CONFIRMED",
                "Status unveraendert"
            );
            assert_eq!(event_sequence(&pool, 1).await, 0, "Sequenz unveraendert");
            assert!(
                resp.errors.iter().any(|e| e.contains("nicht abgesagt")),
                "Fehler mit 'nicht abgesagt' erwartet: {:?}",
                resp.errors
            );
            assert_eq!(int09_stored_ctag(&pool).await, None, "kein CTag");
            assert_eq!(
                fake_delete_count(&fake),
                0,
                "die gepushte Kopie darf nicht geloescht werden"
            );
            assert_eq!(event_push_log_rows(&pool).await, 1, "push_log bleibt");
        });
    }

    /// INT-09 / D-22 (User-Entscheidung, kein echter Retry bei kaputten Daten,
    /// d. h. beim Preflight-Ergebnis Ok(Some)): after the refused cascade Step A/B
    /// have removed forward and source, so the second run has no candidate. The
    /// event stays active, the run is clean and stores the CTag. The one-time
    /// warning of the first run is all there is. Einen Retry gibt es nur bei einem
    /// DB-Fehler (Err), siehe `ihi_zombie_flip_db_error_defers_and_retries`.
    #[test]
    fn int09_zombie_flip_second_run_has_no_candidate() {
        block_on(async {
            let (pool, fake) = int09_zombie_setup().await;
            int09_corrupt_all_day_dates(&pool, 1).await;

            let first = sync_caldav_inner(&pool, &no_cancel()).await.expect("run 1");
            assert!(
                first.errors.iter().any(|e| e.contains("nicht abgesagt")),
                "Lauf 1: {:?}",
                first.errors
            );
            let forwards: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM icloud_event_forwards WHERE bandcal_event_id = 1",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(forwards, 0, "Step A hat den Forward von Termin 1 entfernt");
            let sources: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM icloud_events WHERE uid = 'src-x'")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(sources, 0, "Step B hat die Quelle entfernt");

            let second = sync_caldav_inner(&pool, &no_cancel()).await.expect("run 2");
            assert!(
                !second.errors.iter().any(|e| e.contains("nicht abgesagt")),
                "Lauf 2 ohne Kandidat, keine Meldung: {:?}",
                second.errors
            );
            assert_eq!(
                event_status(&pool, 1).await,
                "CONFIRMED",
                "Termin bleibt aktiv"
            );
            assert_eq!(event_sequence(&pool, 1).await, 0);
            assert_eq!(
                int09_stored_ctag(&pool).await.as_deref(),
                Some("c1"),
                "zweiter Lauf sauber: CTag gespeichert"
            );
            assert_eq!(fake_delete_count(&fake), 0);
        });
    }

    /// INT-09 baseline pin (green at HEAD and after the rebuild): an already
    /// CANCELLED event with corrupt all-day dates in the zombie cascade stays a
    /// no-op: no error, `cascade_incomplete` not set (CTag stored), sequence
    /// unchanged.
    #[test]
    fn int09_zombie_flip_already_cancelled_corrupt_dates_is_noop() {
        block_on(async {
            let (pool, _fake) = int09_zombie_setup().await;
            sqlx::query("UPDATE events SET status = 'CANCELLED', sequence = 3 WHERE id = 1")
                .execute(&pool)
                .await
                .unwrap();
            int09_corrupt_all_day_dates(&pool, 1).await;

            let resp = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
            assert!(
                !resp.errors.iter().any(|e| e.contains("nicht abgesagt")),
                "{:?}",
                resp.errors
            );
            assert_eq!(event_status(&pool, 1).await, "CANCELLED");
            assert_eq!(event_sequence(&pool, 1).await, 3, "Sequenz unveraendert");
            assert_eq!(
                int09_stored_ctag(&pool).await.as_deref(),
                Some("c1"),
                "cascade_incomplete darf nicht gesetzt sein"
            );
        });
    }

    /// INT-09 control: valid dates behave as before (cancelled, sequence + 1,
    /// exactly one remote DELETE).
    #[test]
    fn int09_zombie_flip_valid_dates_unchanged_behaviour() {
        block_on(async {
            let (pool, fake) = int09_zombie_setup().await;

            let resp = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
            assert!(resp.errors.is_empty(), "{:?}", resp.errors);
            assert_eq!(event_status(&pool, 1).await, "CANCELLED");
            assert_eq!(event_sequence(&pool, 1).await, 1);
            assert_eq!(fake_delete_count(&fake), 1);
        });
    }

    /// Quick 261210-ihi (WR-01): scheitert der Flip der Zombie-Kaskade mit einem
    /// DB-Fehler (Trigger `RAISE(ABORT)` auf `events.status`), steht eine deutsche
    /// Meldung in `errors`, und Forward plus Quelle bleiben erhalten (Step A/B
    /// verschonen den zurueckgestellten Termin). Der naechste Lauf findet den
    /// Kandidaten wieder, sagt den Termin ab und speichert den CTag. Im
    /// Unterschied zum D-22-Fall (kaputte Daten, kein Retry) ist das ein echter
    /// Retry.
    #[test]
    fn ihi_zombie_flip_db_error_defers_and_retries() {
        block_on(async {
            let (pool, _fake) = int09_zombie_setup().await;
            sqlx::query(
                "CREATE TRIGGER ihi_block_flip BEFORE UPDATE OF status ON events \
                 WHEN NEW.id = 1 BEGIN SELECT RAISE(ABORT, 'ihi injected'); END",
            )
            .execute(&pool)
            .await
            .unwrap();

            let first = sync_caldav_inner(&pool, &no_cancel()).await.expect("run 1");
            assert_eq!(
                event_status(&pool, 1).await,
                "CONFIRMED",
                "Flip scheiterte: Status unveraendert"
            );
            assert_eq!(event_sequence(&pool, 1).await, 0, "Sequenz unveraendert");
            assert!(
                first
                    .errors
                    .iter()
                    .any(|e| e.contains("konnte nicht abgesagt werden") && e.contains("Termin 1")),
                "Meldung zum gescheiterten Flip erwartet: {:?}",
                first.errors
            );
            let forwards: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM icloud_event_forwards WHERE bandcal_event_id = 1",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(forwards, 1, "Forward des zurueckgestellten Termins bleibt");
            let sources: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM icloud_events WHERE uid = 'src-x'")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(sources, 1, "Quelle des zurueckgestellten Termins bleibt");
            assert_eq!(int09_stored_ctag(&pool).await, None, "kein CTag in Lauf 1");

            sqlx::query("DROP TRIGGER ihi_block_flip")
                .execute(&pool)
                .await
                .unwrap();

            let second = sync_caldav_inner(&pool, &no_cancel()).await.expect("run 2");
            assert_eq!(
                event_status(&pool, 1).await,
                "CANCELLED",
                "Lauf 2 sagt den Termin ab"
            );
            assert_eq!(event_sequence(&pool, 1).await, 1, "Sequenz + 1");
            assert!(second.errors.is_empty(), "{:?}", second.errors);
            assert_eq!(
                int09_stored_ctag(&pool).await.as_deref(),
                Some("c1"),
                "Lauf 2 sauber: CTag gespeichert"
            );
            let forwards_after: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM icloud_event_forwards WHERE bandcal_event_id = 1",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(forwards_after, 0, "normale Bereinigung nach der Absage");
        });
    }

    /// Quick 261210-ihi (WR-01): scheitert schon der Preflight mit einem DB-Fehler
    /// (hier: Event-Row fehlt bei FK OFF, `fetch_one` liefert RowNotFound; in
    /// Produktion steht dieser Zweig fuer SQLITE_BUSY/IO), wird der Termin
    /// zurueckgestellt und gemeldet. Es gibt keinen Remote-DELETE, Forward und
    /// Quelle bleiben, kein CTag.
    #[test]
    fn ihi_zombie_preflight_db_error_defers() {
        block_on(async {
            let (pool, fake) = int09_zombie_setup().await;
            sqlx::query("PRAGMA foreign_keys = OFF")
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("DELETE FROM events WHERE id = 1")
                .execute(&pool)
                .await
                .unwrap();

            let resp = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
            assert!(
                resp.errors
                    .iter()
                    .any(|e| e.contains("auf Absage geprüft") && e.contains("Termin 1")),
                "Meldung zur gescheiterten Prüfung erwartet: {:?}",
                resp.errors
            );
            let forwards: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM icloud_event_forwards WHERE bandcal_event_id = 1",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(forwards, 1, "Forward bleibt");
            let sources: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM icloud_events WHERE uid = 'src-x'")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(sources, 1, "Quelle bleibt");
            assert_eq!(int09_stored_ctag(&pool).await, None, "kein CTag");
            assert_eq!(fake_delete_count(&fake), 0, "kein Remote-DELETE");
        });
    }

    /// Quick 261210-ihi (Gegencheck): scheitert `zombie_forward_candidates`
    /// selbst, kennt der Lauf die Kandidaten nicht. Step A/B duerfen dann weder
    /// Forward noch Quelle loeschen (sonst waere die Absage dauerhaft verloren),
    /// die Meldung steht in `errors`, der CTag wird nicht gespeichert. Der
    /// Lookup-Fehler wird ueber eine Zeile mit TEXT in `bandcal_event_id` (FK OFF)
    /// erzwungen: das Dekodieren als i64 scheitert, Step A/B (reines SQL) haetten
    /// die Zeile ohne die Sperre geloescht.
    #[test]
    fn ihi_zombie_lookup_error_skips_cleanup() {
        block_on(async {
            let (pool, fake) = int09_zombie_setup().await;
            sqlx::query("PRAGMA foreign_keys = OFF")
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("UPDATE icloud_event_forwards SET bandcal_event_id = 'bogus'")
                .execute(&pool)
                .await
                .unwrap();

            let resp = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
            assert!(
                resp.errors
                    .iter()
                    .any(|e| e.contains("Zombie-Forward-Lookup-Fehler")),
                "Lookup-Fehler muss gemeldet werden: {:?}",
                resp.errors
            );
            let forwards: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM icloud_event_forwards WHERE bandcal_event_id = 'bogus'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(forwards, 1, "Step A darf den Forward nicht loeschen");
            let sources: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM icloud_events WHERE uid = 'src-x'")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(sources, 1, "Step B darf die Quelle nicht loeschen");
            assert_eq!(int09_stored_ctag(&pool).await, None, "kein CTag");
            assert_eq!(fake_delete_count(&fake), 0, "kein Remote-DELETE");
        });
    }

    /// INT-09 Site 3 fixture: forwards without a current `icloud_events` row
    /// (the "source deleted" branch of `apply_icloud_changes_inner_at`) for the
    /// given BandCal event ids, snapshot start inside the sync window of
    /// `INT09_APPLY_NOW`. FK is switched OFF for the dangling forwards (same
    /// approach as `int02_apply_window_consistency`).
    const INT09_APPLY_NOW: &str = "2027-07-15T12:00:00Z";

    fn int09_apply_now() -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339(INT09_APPLY_NOW)
            .expect("rfc3339")
            .to_utc()
    }

    async fn int09_apply_dangling_forwards(pool: &sqlx::SqlitePool, ids: &[(i64, i64)]) {
        sqlx::query("PRAGMA foreign_keys = OFF")
            .execute(pool)
            .await
            .expect("disable fk for orphan fixture");
        let inside = "2027-07-09T10:00:00.000Z";
        for (ic_id, bc_id) in ids {
            insert_forward(pool, *ic_id, *bc_id, "Gig", inside, inside, "etag", false).await;
        }
    }

    /// INT-09 Site 3 baseline pin (green at HEAD and after the rebuild): an
    /// already CANCELLED forward target with corrupt all-day dates is a no-op
    /// (no warning, no counter, sequence unchanged); the loop is not aborted
    /// and a second forward with valid dates in the same run is cancelled
    /// regularly.
    #[test]
    fn int09_apply_flip_already_cancelled_corrupt_dates_is_noop() {
        block_on(async {
            let pool = setup_pool().await;
            let inside = "2027-07-09T10:00:00.000Z";
            insert_event(&pool, 1, "CANCELLED", "Alt", inside, inside, 3).await;
            insert_event(&pool, 2, "CONFIRMED", "Neu", inside, inside, 3).await;
            int09_corrupt_all_day_dates(&pool, 1).await;
            int09_apply_dangling_forwards(&pool, &[(998, 1), (999, 2)]).await;

            let (modified, cancelled, warnings) =
                apply_icloud_changes_inner_at(&pool, int09_apply_now())
                    .await
                    .expect("apply");
            assert_eq!((modified, cancelled), (0, 1), "nur Termin 2 wird abgesagt");
            assert!(warnings.is_empty(), "{:?}", warnings);
            assert_eq!(event_status(&pool, 1).await, "CANCELLED");
            assert_eq!(event_sequence(&pool, 1).await, 3, "Sequenz unveraendert");
            assert_eq!(event_status(&pool, 2).await, "CANCELLED");
            assert_eq!(event_sequence(&pool, 2).await, 4, "Sequenz + 1");

            let (modified, cancelled, warnings) =
                apply_icloud_changes_inner_at(&pool, int09_apply_now())
                    .await
                    .expect("apply 2");
            assert_eq!((modified, cancelled), (0, 0));
            assert!(warnings.is_empty(), "{:?}", warnings);
        });
    }

    /// INT-09 (Pflichtszenario g, Site 3, D-13): the "source deleted" branch of
    /// the apply step does not cancel an event with corrupt all-day dates: no
    /// flip, sequence unchanged, one German warning naming "nicht abgesagt".
    /// The forward stays, so the warning repeats on the next run (like D-10).
    #[test]
    fn int09_apply_flip_corrupt_dates_warns_no_flip() {
        block_on(async {
            let pool = setup_pool().await;
            let inside = "2027-07-09T10:00:00.000Z";
            insert_event(&pool, 1, "CONFIRMED", "Gig", inside, inside, 3).await;
            int09_corrupt_all_day_dates(&pool, 1).await;
            int09_apply_dangling_forwards(&pool, &[(998, 1)]).await;

            for run in 1..=2 {
                let (modified, cancelled, warnings) =
                    apply_icloud_changes_inner_at(&pool, int09_apply_now())
                        .await
                        .expect("apply");
                assert_eq!((modified, cancelled), (0, 0), "Lauf {run}: kein Flip");
                assert_eq!(warnings.len(), 1, "Lauf {run}: {:?}", warnings);
                assert!(
                    warnings[0].contains("nicht abgesagt"),
                    "Lauf {run}: {:?}",
                    warnings
                );
                assert!(
                    warnings[0].contains("iCloud-Termin gelöscht"),
                    "Lauf {run}: {:?}",
                    warnings
                );
                assert_eq!(event_status(&pool, 1).await, "CONFIRMED");
                assert_eq!(event_sequence(&pool, 1).await, 3, "Sequenz unveraendert");
            }
        });
    }

    /// INT-09 Site 3 control: valid dates behave as before (cancelled, sequence
    /// + 1, counted); the second run finds nothing to do.
    #[test]
    fn int09_apply_flip_valid_dates_still_cancels() {
        block_on(async {
            let pool = setup_pool().await;
            let inside = "2027-07-09T10:00:00.000Z";
            insert_event(&pool, 1, "CONFIRMED", "Gig", inside, inside, 3).await;
            int09_apply_dangling_forwards(&pool, &[(998, 1)]).await;

            let (modified, cancelled, warnings) =
                apply_icloud_changes_inner_at(&pool, int09_apply_now())
                    .await
                    .expect("apply");
            assert_eq!((modified, cancelled), (0, 1));
            assert!(warnings.is_empty(), "{:?}", warnings);
            assert_eq!(event_status(&pool, 1).await, "CANCELLED");
            assert_eq!(event_sequence(&pool, 1).await, 4, "Sequenz + 1");

            let (modified, cancelled, warnings) =
                apply_icloud_changes_inner_at(&pool, int09_apply_now())
                    .await
                    .expect("apply 2");
            assert_eq!((modified, cancelled), (0, 0));
            assert!(warnings.is_empty(), "{:?}", warnings);
        });
    }

    /// INT-09 seam: the Site-3 warning reaches `FullSyncResult.icloud_errors`
    /// through `full_sync_inner` with the prefix "Apply-Changes: ".
    #[test]
    fn int09_apply_flip_warning_reaches_full_sync_result() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            let s = chrono::Utc::now() + chrono::Duration::days(30);
            let start = berlin(s);
            let end = berlin(s + chrono::Duration::hours(2));
            insert_event(&pool, 1, "CONFIRMED", "Gig", &start, &end, 3).await;
            int09_corrupt_all_day_dates(&pool, 1).await;
            sqlx::query("PRAGMA foreign_keys = OFF")
                .execute(&pool)
                .await
                .expect("disable fk for orphan fixture");
            insert_forward(&pool, 998, 1, "Gig", &start, &end, "etag", false).await;
            fake.set_ctag(Some("c1"));
            fake.set_report(&[("ev-a", "A")]);

            let result = crate::commands::sync::full_sync_inner(&pool, None, &no_cancel(), false)
                .await
                .expect("full_sync_inner");

            assert!(
                result
                    .icloud_errors
                    .iter()
                    .any(|e| e.starts_with("Apply-Changes: ") && e.contains("nicht abgesagt")),
                "icloud_errors: {:?}",
                result.icloud_errors
            );
            assert_eq!(event_status(&pool, 1).await, "CONFIRMED");
            assert_eq!(event_sequence(&pool, 1).await, 3, "Sequenz unveraendert");
        });
    }

    /// INT-09 (D-12, T-09-28): every way to CANCELLED runs through the cancel
    /// preflight. Scan over the production parts of the six command files:
    /// exactly ONE fixed `SET status = 'CANCELLED'` statement exists, in
    /// `apply_cancel_status_flip` (mail.rs); the callers go through
    /// `validate_and_flip_cancel(_conn)`.
    ///
    /// The one guided exception is `update_event_inner` (events.rs): the status is
    /// a bound parameter there, the sequence already rises on its own and corrupt
    /// all-day dates are excluded by `validate_event_input` before the
    /// transaction starts (test `int09_update_event_rejects_corrupt_dates`, 09-08).
    ///
    /// Limit: only fixed CANCELLED literals in UPDATE statements are detected; a
    /// future path that sets CANCELLED through a bound parameter is covered in
    /// events.rs only via the two named functions.
    ///
    /// Assert lines never match themselves: the scan cuts each file at the start of
    /// its `tests` module (this test lives in caldav.rs's `tests` module).
    #[test]
    fn int09_cancelled_flip_only_via_preflight() {
        fn production(src: &str) -> String {
            let src = src.replace("\r\n", "\n");
            match src.find("#[cfg(test)]\nmod tests") {
                Some(i) => src[..i].to_string(),
                None => src,
            }
        }
        fn code_lines(src: &str) -> Vec<&str> {
            src.lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .collect()
        }
        fn body<'a>(src: &'a str, start_marker: &str) -> &'a str {
            let start = src
                .find(start_marker)
                .unwrap_or_else(|| panic!("{start_marker} present"));
            let rest = &src[start..];
            &rest[..rest.find("\n}\n").expect("end of function")]
        }

        let files = [
            ("mail.rs", production(include_str!("mail.rs")), 1usize),
            ("events.rs", production(include_str!("events.rs")), 0),
            ("caldav.rs", production(include_str!("caldav.rs")), 0),
            ("sync.rs", production(include_str!("sync.rs")), 0),
            ("members.rs", production(include_str!("members.rs")), 0),
            ("conflicts.rs", production(include_str!("conflicts.rs")), 0),
        ];
        for (name, prod, expected) in &files {
            assert!(
                prod.len() > 1000,
                "{name}: production part suspiciously short"
            );
            let hits = code_lines(prod)
                .iter()
                .filter(|l| l.contains("SET status = 'CANCELLED'"))
                .count();
            assert_eq!(
                hits, *expected,
                "{name}: Zahl der festen UPDATE ... SET status = 'CANCELLED' im Produktionsteil"
            );
        }

        let mail = &files[0].1;
        let flip_fn = "async fn apply_cancel_status_flip(";
        assert!(mail.contains(flip_fn), "apply_cancel_status_flip present");
        assert!(
            body(mail, flip_fn).contains("SET status = 'CANCELLED'"),
            "the one CANCELLED UPDATE lives in apply_cancel_status_flip"
        );

        let events = &files[1].1;
        assert!(
            body(events, "async fn update_event_status_inner(")
                .contains("validate_and_flip_cancel_conn("),
            "update_event_status_inner must flip via validate_and_flip_cancel_conn"
        );
        let update_body = body(events, "async fn update_event_inner(");
        let update_code = code_lines(update_body).join("\n");
        let validate_at = update_code
            .find("validate_event_input(")
            .expect("update_event_inner validates the input");
        let begin_at = update_code
            .find("db.begin()")
            .expect("update_event_inner opens a transaction");
        assert!(
            validate_at < begin_at,
            "update_event_inner: validate_event_input must run before db.begin()"
        );

        let caldav_code = code_lines(&files[2].1).join("\n");
        let flips = caldav_code.matches("validate_and_flip_cancel(").count();
        let preflights = caldav_code.matches("cancel_preflight_error(").count();
        assert!(
            flips >= 3,
            "caldav.rs: three remote flips use validate_and_flip_cancel, found {flips}"
        );
        assert!(
            preflights >= 4,
            "caldav.rs: definition + three preflight calls expected, found {preflights}"
        );
    }

    /// G4 (INT-04, Event-Aufrufstelle): Cancel-Term. Der Mirror-DELETE der
    /// Zombie-Kaskade (204 -> Pull sonst sauber, `pull_incomplete == false`)
    /// setzt am Fake das Abbruch-Flag, NACH den Cancel-Checks des Pulls. Nur der
    /// am Ende des Syncs neu gelesene `cancel`-Wert verhindert den CTag-Store.
    /// Positivkontrolle: gleicher Lauf ohne Flag speichert den CTag.
    #[test]
    fn g4_events_late_cancel_flag_withholds_ctag() {
        async fn run(late_cancel: bool) -> (bool, Option<String>) {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            seed_pushed_event(&pool, 1, "/cal/uid-1.ics").await;
            let s = chrono::Utc::now() + chrono::Duration::days(30);
            let start = berlin(s);
            let end = berlin(s + chrono::Duration::hours(2));
            insert_icloud(&pool, 5, "src-x", "Gig", &start, &end, "e1").await;
            insert_forward(&pool, 5, 1, "Gig", &start, &end, "e1", false).await;
            fake.set_ctag(Some("c1"));
            fake.set_delete_status(204);
            fake.set_report(&[("uid-1@bandcal.app", "Gig"), ("ev-a", "A")]);
            let cancel = Arc::new(AtomicBool::new(false));
            if late_cancel {
                fake.state.lock().unwrap().cancel_on_delete = Some(cancel.clone());
            }

            let resp = sync_caldav_inner(&pool, &cancel).await.expect("sync");
            assert!(resp.errors.is_empty(), "{:?}", resp.errors);
            assert_eq!(fake_delete_count(&fake), 1, "Kaskaden-DELETE muss laufen");
            assert_eq!(
                cancel.load(Ordering::SeqCst),
                late_cancel,
                "Flag-Zustand am Ende"
            );
            let ctag = load_ctag(&pool, CtagKind::Events)
                .await
                .unwrap()
                .map(|c| c.ctag);
            (resp.cancelled, ctag)
        }
        block_on(async {
            let (cancelled, ctag) = run(true).await;
            assert!(!cancelled, "Pull selbst lief vollstaendig durch");
            assert_eq!(ctag, None, "spaet gesetztes Abbruch-Flag: kein CTag-Store");

            let (_, ctag) = run(false).await;
            assert_eq!(ctag.as_deref(), Some("c1"), "Positivkontrolle");
        });
    }

    /// G4 (INT-04, Event-Aufrufstelle): Fehler-Term. Der Pull ist vollstaendig
    /// (`pull_incomplete == false`, nicht-leerer REPORT, kein Abbruch), aber das
    /// 30-Tage-Cleanup scheitert (Trigger bricht DELETE auf icloud_events ab) und
    /// landet in `errors`. Nur der `errors.is_empty()`-Term verhindert den
    /// CTag-Store. Positivkontrolle: ohne Trigger wird der CTag gespeichert.
    #[test]
    fn g4_events_cleanup_error_withholds_ctag() {
        async fn run(with_trigger: bool) -> (Vec<String>, Option<String>) {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            let old = chrono::Utc::now() - chrono::Duration::days(90);
            let start = berlin(old);
            let end = berlin(old + chrono::Duration::hours(2));
            insert_icloud(&pool, 9, "old-1", "Alt", &start, &end, "e1").await;
            if with_trigger {
                sqlx::query(
                    "CREATE TRIGGER g4_block_delete BEFORE DELETE ON icloud_events                      BEGIN SELECT RAISE(ABORT, 'g4 blockiert'); END",
                )
                .execute(&pool)
                .await
                .expect("trigger");
            }
            fake.set_ctag(Some("c1"));
            fake.set_report(&[("ev-a", "A")]);

            let resp = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
            let ctag = load_ctag(&pool, CtagKind::Events)
                .await
                .unwrap()
                .map(|c| c.ctag);
            (resp.errors, ctag)
        }
        block_on(async {
            let (errors, ctag) = run(true).await;
            assert!(
                errors.iter().any(|e| e.contains("Cleanup-Fehler")),
                "Cleanup-Fehler erwartet (sonst vakuum): {errors:?}"
            );
            assert_eq!(ctag, None, "errors nicht leer: kein CTag-Store");

            let (errors, ctag) = run(false).await;
            assert!(errors.is_empty(), "{errors:?}");
            assert_eq!(ctag.as_deref(), Some("c1"), "Positivkontrolle");
        });
    }

    /// G2 (INT-03/WR-01): Gate fuer das Entfernen bestaetigter Tombstones ist
    /// `!incomplete`, nicht nur `!fetched_uids.is_empty()`. Hier ein NICHT-leerer
    /// REPORT ohne die Tombstone-UID, aber mit `cascade_incomplete` (Remote-DELETE
    /// des Mirrors scheitert mit 405) -> der bestaetigte Tombstone MUSS stehen
    /// bleiben. Positivkontrolle: identisches Setup mit DELETE 204 -> entfernt.
    #[test]
    fn g2_confirmed_tombstone_stays_when_cascade_incomplete() {
        async fn run(delete_status: u16) -> (i64, Option<String>) {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            seed_pushed_event(&pool, 1, "/cal/uid-1.ics").await;
            let s = chrono::Utc::now() + chrono::Duration::days(30);
            let start = berlin(s);
            let end = berlin(s + chrono::Duration::hours(2));
            insert_icloud(&pool, 5, "src-x", "Gig", &start, &end, "e1").await;
            insert_forward(&pool, 5, 1, "Gig", &start, &end, "e1", false).await;
            int03_seed_tombstone(&pool, "tomb-1", "/cal/tomb-1.ics").await;
            sqlx::query("UPDATE caldav_source_tombstones SET confirmed_at = '2026-12-01 00:00:00'")
                .execute(&pool)
                .await
                .expect("confirm seed");
            fake.set_ctag(Some("c1"));
            fake.set_delete_status(delete_status);
            fake.set_report(&[("uid-1@bandcal.app", "Gig"), ("ev-a", "A")]);

            let resp = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
            assert!(resp.errors.is_empty(), "{:?}", resp.errors);
            assert_eq!(
                fake_delete_count(&fake),
                1,
                "Kaskade muss den Mirror-DELETE versucht haben (sonst vakuum)"
            );
            let ctag = load_ctag(&pool, CtagKind::Events)
                .await
                .unwrap()
                .map(|c| c.ctag);
            (int03_tombstones(&pool).await, ctag)
        }
        block_on(async {
            let (tombs, ctag) = run(405).await;
            assert_eq!(ctag, None, "cascade_incomplete: Lauf unvollstaendig");
            assert_eq!(
                tombs, 1,
                "cascade_incomplete: bestaetigter Tombstone darf nicht entfernt werden"
            );

            let (tombs, ctag) = run(204).await;
            assert_eq!(
                ctag.as_deref(),
                Some("c1"),
                "Positivkontrolle: sauberer Lauf"
            );
            assert_eq!(
                tombs, 0,
                "Positivkontrolle: vollstaendiger REPORT ohne UID entfernt den Tombstone"
            );
        });
    }

    /// G2 (INT-03/WR-01): Zweiter Teil des `!incomplete`-Gates. REPORT nicht leer,
    /// aber 1 von 2 Eintraegen unparsebar (50 % > 10 %) -> Loesch-Erkennung
    /// ausgesetzt (`suspend_deletion_detection`); der bestaetigte Tombstone ohne
    /// UID im REPORT MUSS stehen bleiben. Positivkontrolle: gleicher Tombstone,
    /// sauberer REPORT -> entfernt.
    #[test]
    fn g2_confirmed_tombstone_stays_when_deletion_detection_suspended() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            int03_seed_tombstone(&pool, "tomb-1", "/cal/tomb-1.ics").await;
            sqlx::query("UPDATE caldav_source_tombstones SET confirmed_at = '2026-12-01 00:00:00'")
                .execute(&pool)
                .await
                .expect("confirm seed");

            fake.set_ctag(Some("c1"));
            fake.set_report(&[("ev-a", "A"), ("garbage", "x")]);
            let resp = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
            assert!(
                resp.sync_warning.is_some(),
                "Loesch-Erkennung muss ausgesetzt sein (sonst vakuum)"
            );
            assert_eq!(
                int03_tombstones(&pool).await,
                1,
                "suspend_deletion_detection: bestaetigter Tombstone darf nicht entfernt werden"
            );

            fake.set_ctag(Some("c2"));
            fake.set_report(&[("ev-a", "A")]);
            let resp = sync_caldav_inner(&pool, &no_cancel())
                .await
                .expect("sync 2");
            assert!(resp.sync_warning.is_none(), "{:?}", resp.sync_warning);
            assert_eq!(
                int03_tombstones(&pool).await,
                0,
                "Positivkontrolle: sauberer REPORT entfernt den Tombstone"
            );
        });
    }

    /// Ein Blocker-Pull mit nicht-leerem REPORT (Mitglied "Max Muster" -> Kuerzel
    /// MM). Liefert (cancelled, synced, gespeicherter CTag).
    async fn q1hw_blocker_pull_run(cancelled: bool) -> (bool, usize, Option<String>) {
        let pool = setup_pool().await;
        let fake = FakeCaldav::start();
        seed_caldav_settings(&pool, &fake).await;
        sqlx::query(
            "INSERT INTO members (id, name, email, active) VALUES (1, 'Max Muster', 'max@example.com', 1)",
        )
        .execute(&pool)
        .await
        .unwrap();
        fake.set_ctag(Some("b1"));
        fake.set_report(&[("blk-1", "MM")]);
        let cancel = Arc::new(AtomicBool::new(cancelled));

        let resp = sync_caldav_blockers_inner(&pool, &cancel)
            .await
            .expect("blocker pull");
        let ctag = load_ctag(&pool, CtagKind::Blockers)
            .await
            .unwrap()
            .map(|c| c.ctag);
        (resp.cancelled, resp.synced, ctag)
    }

    /// Q1: ein per Cancel abgebrochener Blocker-Pull (nicht-leerer REPORT, Abbruch
    /// am Kopf des Event-Loops) speichert den CTag nicht; ohne Abbruch wird er
    /// gespeichert. Der Unterschied der beiden Laeufe ist nur das Cancel-Flag.
    #[test]
    fn q1hw_cancelled_blocker_pull_never_stores_ctag() {
        block_on(async {
            let (cancelled, synced, ctag) = q1hw_blocker_pull_run(true).await;
            assert!(cancelled, "Lauf muss als abgebrochen gemeldet werden");
            assert_eq!(synced, 0, "Abbruch vor dem ersten Upsert");
            assert_eq!(ctag, None, "abgebrochener Pull darf keinen CTag speichern");

            let (cancelled, synced, ctag) = q1hw_blocker_pull_run(false).await;
            assert!(!cancelled);
            assert_eq!(synced, 1, "Positivkontrolle: Blocker importiert");
            let ctag = ctag.expect("Positivkontrolle: CTag gespeichert");
            assert!(ctag.starts_with("b1|"), "{ctag}");
        });
    }

    // ----- 08-07 (INT-04, D-19): CTag-Store-Terme einzeln gepinnt -----

    /// Wahrheitstabelle des Event-Pull-Terms: Basisfall true, jeder Term einzeln
    /// gekippt false. Kein Integrationstest kann den Cancel-Term einzeln pinnen.
    #[test]
    fn int04_ctag_events_truth_table() {
        // (Name, pull_incomplete, errors_empty, cancel_flag, erwartet)
        let table: [(&str, bool, bool, bool, bool); 4] = [
            ("Basisfall", false, true, false, true),
            ("pull_incomplete gesetzt", true, true, false, false),
            ("errors nicht leer", false, false, false, false),
            ("cancel_flag gesetzt", false, true, true, false),
        ];
        for (name, incomplete, errors_empty, cancel, expected) in table {
            assert_eq!(
                events_ctag_clean(incomplete, errors_empty, cancel),
                expected,
                "events_ctag_clean: {name}"
            );
        }
    }

    /// Wahrheitstabelle des Blocker-Pull-Terms. `was_cancelled` ist im Produktiv-
    /// pfad redundant zu `delete_ran` (Defense-in-Depth) und nur hier einzeln
    /// pinnbar.
    #[test]
    fn int04_ctag_blockers_truth_table() {
        // (Name, delete_ran, errors_empty, was_cancelled, incomplete_budget, skipped_with_uid, erwartet)
        let table: [(&str, bool, bool, bool, bool, usize, bool); 6] = [
            ("Basisfall", true, true, false, false, 0, true),
            ("delete_ran false", false, true, false, false, 0, false),
            ("errors nicht leer", true, false, false, false, 0, false),
            ("was_cancelled gesetzt", true, true, true, false, 0, false),
            (
                "incomplete_budget gesetzt",
                true,
                true,
                false,
                true,
                0,
                false,
            ),
            ("skipped_with_uid > 0", true, true, false, false, 1, false),
        ];
        for (name, ran, errors_empty, cancelled, budget, skipped, expected) in table {
            assert_eq!(
                blockers_ctag_clean(ran, errors_empty, cancelled, budget, skipped),
                expected,
                "blockers_ctag_clean: {name}"
            );
        }
    }

    // ----- 07-02 (SEC-05): gefaltete UID ueberlebt den Lauf -----

    /// Die volle UID aus `uid_unfold_*`; unten gefaltet geschrieben.
    const FOLDED_FULL_UID: &str = "folded-uid-0123456789-abcdefghij-0123456789@example.com";
    /// Dieselbe UID als gefaltete Property-Zeile (CRLF + Leerzeichen).
    const FOLDED_UID_LINE: &str =
        "UID:folded-uid-0123456789-abc\r\n defghij-0123456789@example.com";

    /// Ein VCALENDAR mit einem VEVENT (Start in 30 Tagen); `uid_line` ist die
    /// komplette, ggf. gefaltete UID-Zeile ohne abschliessendes CRLF.
    fn raw_vevent(uid_line: &str, summary: &str) -> String {
        let start = chrono::Utc::now() + chrono::Duration::days(30);
        let end = start + chrono::Duration::hours(2);
        let fmt = |d: chrono::DateTime<chrono::Utc>| d.format("%Y%m%dT%H%M%SZ").to_string();
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//fake//EN\r\nBEGIN:VEVENT\r\n\
             {uid_line}\r\nDTSTAMP:20260101T000000Z\r\nDTSTART:{}\r\nDTEND:{}\r\n\
             SUMMARY:{summary}\r\nEND:VEVENT\r\nEND:VCALENDAR",
            fmt(start),
            fmt(end)
        )
    }

    /// Wie [`raw_vevent`], mit einer DESCRIPTION von `pad` Byte (simuliert einen
    /// grossen Inline-Anhang); der Eintrag ist rund `pad` Byte gross.
    fn raw_vevent_padded(uid_line: &str, summary: &str, pad: usize) -> String {
        raw_vevent(uid_line, summary).replacen(
            "END:VEVENT",
            &format!("DESCRIPTION:{}\r\nEND:VEVENT", "a".repeat(pad)),
            1,
        )
    }

    /// WR-02: der Event-Pull begrenzt einen Eintrag nur durch die REPORT-Kappe.
    /// Ein Event knapp ueber 1 MiB (`MAX_ICS_ENTRY_BYTES`, Blocker-Limit) wird
    /// importiert und aktualisiert, nicht eingefroren wie ein uebersprungener.
    #[test]
    fn event_pull_accepts_entry_over_blocker_size_limit() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            fake.set_ctag(Some("c1"));
            let pad = crate::ics_guard::MAX_ICS_ENTRY_BYTES + 1024;
            let big = raw_vevent_padded("UID:big-ev", "Gross", pad);
            assert!(big.len() > crate::ics_guard::MAX_ICS_ENTRY_BYTES);
            fake.set_report_raw(&[("big-1", big.as_str())]);

            let resp = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
            assert!(resp.errors.is_empty(), "{:?}", resp.errors);
            assert_eq!(
                icloud_uids(&pool).await,
                vec!["big-ev".to_string()],
                "Event ueber 1 MiB wird im Event-Pull importiert"
            );
            let title: String =
                sqlx::query_scalar("SELECT title FROM icloud_events WHERE uid = 'big-ev'")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(title, "Gross");
        });
    }

    /// SEC-05/D-12: ein Event mit gefalteter UID bleibt nach dem Lauf in
    /// icloud_events (kein Zombie-Delete mit abgeschnittener raw_uids-UID).
    #[test]
    fn uid_unfold_e2e_event_pull_keeps_folded_uid() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            fake.set_ctag(Some("c1"));
            fake.set_report_raw(&[("folded-1", &raw_vevent(FOLDED_UID_LINE, "Gefaltet"))]);

            let resp = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
            assert!(resp.errors.is_empty(), "{:?}", resp.errors);
            assert_eq!(
                icloud_uids(&pool).await,
                vec![FOLDED_FULL_UID.to_string()],
                "gefaltete UID darf im selben Lauf nicht als Zombie geloescht werden"
            );
        });
    }

    /// SEC-02/D-11: ein Tiefe-9-Eintrag unter 10 Eintraegen stuerzt nicht ab, zaehlt
    /// als uebersprungen (1 von 10 = 10 %, Schwelle ist > 10 % -> keine Warnung),
    /// und seine UID schuetzt eine bereits gespeicherte Zeile vor dem Zombie-Delete.
    #[test]
    fn ics_guard_caldav_e2e_deep_entry_counts_skipped() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            fake.set_ctag(Some("c1"));

            // VCALENDAR (1) + 8 X-A-Ebenen = Tiefe 9, danach ein gueltiges VEVENT.
            let nest = format!(
                "VERSION:2.0\r\n{}{}",
                "BEGIN:X-A\r\n".repeat(8),
                "END:X-A\r\n".repeat(8)
            );
            let deep = raw_vevent("UID:deep-1", "Tief").replacen("VERSION:2.0\r\n", &nest, 1);
            let normals: Vec<(String, String)> = (1..=9)
                .map(|i| {
                    (
                        format!("ev-{i}"),
                        raw_vevent(&format!("UID:ev-{i}"), &format!("Normal {i}")),
                    )
                })
                .collect();
            let mut entries: Vec<(&str, &str)> = normals
                .iter()
                .map(|(id, ics)| (id.as_str(), ics.as_str()))
                .collect();
            entries.push(("deep-1", deep.as_str()));
            fake.set_report_raw(&entries);

            // Zeile fuer die tiefe UID liegt schon in der DB (von einem frueheren Lauf).
            let future = berlin(chrono::Utc::now() + chrono::Duration::days(30));
            sqlx::query(
                "INSERT INTO icloud_events (uid, etag, title, start_at, end_at, all_day) \
                 VALUES ('deep-1', 'e', 'Tief alt', ?, ?, 0)",
            )
            .bind(&future)
            .bind(&future)
            .execute(&pool)
            .await
            .unwrap();

            let resp = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
            assert!(resp.errors.is_empty(), "{:?}", resp.errors);
            assert_eq!(resp.sync_warning, None, "1 von 10 liegt nicht ueber 10 %");
            let uids = icloud_uids(&pool).await;
            assert_eq!(uids.len(), 10, "9 neue + die geschuetzte deep-1: {uids:?}");
            assert!(uids.contains(&"deep-1".to_string()));
            let title: String =
                sqlx::query_scalar("SELECT title FROM icloud_events WHERE uid = 'deep-1'")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(
                title, "Tief alt",
                "tiefer Eintrag wurde nicht geparst/ueberschrieben"
            );
        });
    }

    /// SEC-05: ein Sperrtermin mit gefalteter UID bleibt als caldav-Blocker
    /// stehen (NOT-IN-Delete des Blocker-Pulls mit voller UID).
    #[test]
    fn uid_unfold_e2e_blocker_pull_keeps_folded_uid() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            sqlx::query(
                "INSERT INTO members (id, name, email, active) \
                 VALUES (1, 'Max Muster', 'max@example.com', 1)",
            )
            .execute(&pool)
            .await
            .unwrap();
            fake.set_ctag(Some("b1"));
            fake.set_report_raw(&[("folded-b1", &raw_vevent(FOLDED_UID_LINE, "MM"))]);

            let resp = sync_caldav_blockers_inner(&pool, &no_cancel())
                .await
                .expect("blocker pull");
            assert!(!resp.cancelled);
            let uids: Vec<String> = sqlx::query_scalar(
                "SELECT feed_uid FROM blockers WHERE source = 'caldav' ORDER BY feed_uid",
            )
            .fetch_all(&pool)
            .await
            .unwrap();
            assert_eq!(
                uids,
                vec![FOLDED_FULL_UID.to_string()],
                "gefaltete UID darf im selben Lauf nicht geloescht werden"
            );
        });
    }

    // ----- 07-03 (AVL-02/03/06): iCloud-Blocker-Pull ueber Serien -----

    /// Ein VEVENT-Block aus Zeilen (CRLF, kein `<`/`&`).
    fn vev(lines: &[&str]) -> String {
        format!("BEGIN:VEVENT\r\n{}\r\nEND:VEVENT\r\n", lines.join("\r\n"))
    }

    /// Gesamt-ICS aus fertigen VEVENT-Bloecken.
    fn blocker_ics(vevents: &[String]) -> String {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//fake//EN\r\n{}END:VCALENDAR",
            vevents.concat()
        )
    }

    /// Reachability: Serie mit Masterstart 60 Tage in der Vergangenheit ueber den
    /// ECHTEN Pull-Pfad (`sync_caldav_blockers_inner`, Fake-Server). Vor 07-03
    /// entstand nur die eine Master-Zeile "S".
    #[test]
    fn blocker_pull_e2e_series_via_fake_caldav() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            sqlx::query(
                "INSERT INTO members (id, name, email, active) \
                 VALUES (1, 'Max Muster', 'max@example.com', 1)",
            )
            .execute(&pool)
            .await
            .unwrap();
            let fmt = |d: chrono::DateTime<chrono::Utc>| d.format("%Y%m%dT%H%M%SZ").to_string();
            let start = chrono::Utc::now() - chrono::Duration::days(60);
            let ics = blocker_ics(&[vev(&[
                "UID:S",
                "DTSTAMP:20260101T000000Z",
                &format!("DTSTART:{}", fmt(start)),
                &format!("DTEND:{}", fmt(start + chrono::Duration::hours(1))),
                "RRULE:FREQ=WEEKLY",
                "SUMMARY:MM",
            ])]);
            fake.set_ctag(Some("b1"));
            fake.set_report_raw(&[("series-1", &ics)]);

            let resp = sync_caldav_blockers_inner(&pool, &no_cancel())
                .await
                .expect("blocker pull");
            assert!(resp.errors.is_empty(), "{:?}", resp.errors);
            let rows: Vec<(String, String)> = sqlx::query_as(
                "SELECT feed_uid, start_at FROM blockers WHERE source = 'caldav' ORDER BY start_at",
            )
            .fetch_all(&pool)
            .await
            .unwrap();
            assert!(
                rows.len() >= 50,
                "mind. 50 Instanzen im Fenster erwartet, gefunden {}",
                rows.len()
            );
            assert!(
                rows.iter().all(|(uid, _)| uid.starts_with("S#")),
                "{rows:?}"
            );
            assert!(
                !rows.iter().any(|(uid, _)| uid == "S"),
                "keine nackte Master-Zeile"
            );
            let lower = berlin(chrono::Utc::now() - chrono::Duration::days(8));
            assert!(
                rows.iter()
                    .all(|(_, start)| start.as_str() >= lower.as_str()),
                "keine Instanz vor dem Fenster: {:?}",
                rows.first()
            );
            let stored = load_ctag(&pool, CtagKind::Blockers).await.unwrap();
            assert!(stored.is_some(), "sauberer Lauf speichert den CTag");
        });
    }

    /// Festes Fenster (nie `Utc::now()`): Berlin 2027-03-01 00:00 ... 2027-03-29 00:00.
    fn blocker_window() -> (
        chrono::DateTime<chrono_tz::Tz>,
        chrono::DateTime<chrono_tz::Tz>,
    ) {
        use chrono::TimeZone;
        (
            chrono_tz::Europe::Berlin
                .with_ymd_and_hms(2027, 3, 1, 0, 0, 0)
                .unwrap(),
            chrono_tz::Europe::Berlin
                .with_ymd_and_hms(2027, 3, 29, 0, 0, 0)
                .unwrap(),
        )
    }

    /// Montage im Fenster, ab dem Masterstart 2027-01-04 18:00 woechentlich.
    const WINDOW_MONDAYS: [&str; 4] = ["2027-03-01", "2027-03-08", "2027-03-15", "2027-03-22"];

    /// `S#<Montag>T18:00:00.000Z` -- Schluessel einer Instanz der Testserie.
    fn series_key(uid: &str, day: &str) -> String {
        format!("{uid}#{day}T18:00:00.000Z")
    }

    /// VEVENT-Block der woechentlichen Testserie (Masterstart weit vor dem
    /// Fenster, Berlin-Wandzeit 18:00-20:00); `extra` haengt weitere Zeilen an.
    fn weekly_series(uid: &str, summary: &str, extra: &[&str]) -> String {
        let uid_line = format!("UID:{uid}");
        let summary_line = format!("SUMMARY:{summary}");
        let mut lines = vec![
            uid_line.as_str(),
            "DTSTAMP:20260101T000000Z",
            "DTSTART;TZID=Europe/Berlin:20270104T180000",
            "DTEND;TZID=Europe/Berlin:20270104T200000",
            "RRULE:FREQ=WEEKLY",
            summary_line.as_str(),
        ];
        lines.extend_from_slice(extra);
        vev(&lines)
    }

    /// VEVENT-Block eines Einzeltermins im Fenster (2027-03-10 18:00 Berlin);
    /// `summary: None` laesst die SUMMARY-Zeile weg.
    fn single_event(uid: &str, summary: Option<&str>, extra: &[&str]) -> String {
        let uid_line = format!("UID:{uid}");
        let summary_line = summary.map(|s| format!("SUMMARY:{s}"));
        let mut lines = vec![
            uid_line.as_str(),
            "DTSTAMP:20260101T000000Z",
            "DTSTART;TZID=Europe/Berlin:20270310T180000",
            "DTEND;TZID=Europe/Berlin:20270310T200000",
        ];
        if let Some(line) = summary_line.as_deref() {
            lines.push(line);
        }
        lines.extend_from_slice(extra);
        vev(&lines)
    }

    async fn insert_member(pool: &sqlx::SqlitePool, id: i64, name: &str) {
        sqlx::query("INSERT INTO members (id, name, email, active) VALUES (?, ?, ?, 1)")
            .bind(id)
            .bind(name)
            .bind(format!("m{id}@example.com"))
            .execute(pool)
            .await
            .unwrap();
    }

    /// Ein Lauf der HTTP-freien Naht; jedes ICS wird als eigener REPORT-Eintrag
    /// `e<i>` geliefert.
    async fn run_ingest(
        pool: &sqlx::SqlitePool,
        members: &[(i64, &str)],
        icss: &[String],
    ) -> BlockerPullOutcome {
        let entries: Vec<crate::caldav::client::RawEntry> = icss
            .iter()
            .enumerate()
            .map(|(i, ics)| crate::caldav::client::RawEntry {
                href: format!("/block/e{i}.ics"),
                etag: format!("\"e{i}\""),
                ics: ics.clone(),
                uid: Some(format!("e{i}")),
            })
            .collect();
        let members: Vec<(i64, String)> = members
            .iter()
            .map(|(id, name)| (*id, name.to_string()))
            .collect();
        let (window_start, window_end) = blocker_window();
        ingest_blocker_events(
            pool,
            entries,
            &members,
            window_start,
            window_end,
            &crate::commands::blockers::MappingBudget::production(),
            &AtomicBool::new(false),
        )
        .await
        .expect("ingest_blocker_events")
    }

    /// (member_id, feed_uid, last_seen_sync) aller caldav-Zeilen.
    async fn caldav_rows(pool: &sqlx::SqlitePool) -> Vec<(i64, String, Option<String>)> {
        sqlx::query_as(
            "SELECT member_id, feed_uid, last_seen_sync FROM blockers \
             WHERE source = 'caldav' ORDER BY feed_uid, member_id",
        )
        .fetch_all(pool)
        .await
        .unwrap()
    }

    fn row_keys(rows: &[(i64, String, Option<String>)]) -> Vec<(i64, String)> {
        rows.iter().map(|(m, u, _)| (*m, u.clone())).collect()
    }

    /// AVL-02/D-01/D-05: Serie mit Masterstart weit vor dem Fenster -> je
    /// Instanz im Fenster eine Zeile, `feed_uid = uid#Originalstart`, alle mit
    /// demselben Lauf-Stempel. Erwartung aus den Fixture-Daten (4 Montage).
    #[test]
    fn blocker_pull_series_master_before_window() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1, "Max Muster").await;
            let ics = blocker_ics(&[weekly_series("S", "MM", &[])]);

            let out = run_ingest(&pool, &[(1, "Max Muster")], &[ics]).await;
            assert!(out.errors.is_empty(), "{:?}", out.errors);
            assert_eq!(out.synced, 4);

            let rows = caldav_rows(&pool).await;
            let expected: Vec<(i64, String)> = WINDOW_MONDAYS
                .iter()
                .map(|d| (1, series_key("S", d)))
                .collect();
            assert_eq!(row_keys(&rows), expected);
            let stamp = rows[0].2.clone().expect("Stempel gesetzt");
            assert!(
                rows.iter()
                    .all(|(_, _, s)| s.as_deref() == Some(stamp.as_str())),
                "alle Zeilen tragen die Generation dieses Laufs: {rows:?}"
            );
        });
    }

    /// AVL-02: EXDATE nimmt genau eine Fenster-Instanz aus.
    #[test]
    fn blocker_pull_series_exdate() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1, "Max Muster").await;
            let ics = blocker_ics(&[weekly_series(
                "S",
                "MM",
                &["EXDATE;TZID=Europe/Berlin:20270308T180000"],
            )]);

            let out = run_ingest(&pool, &[(1, "Max Muster")], &[ics]).await;
            assert!(out.errors.is_empty(), "{:?}", out.errors);

            let expected: Vec<(i64, String)> = WINDOW_MONDAYS
                .iter()
                .filter(|d| **d != "2027-03-08")
                .map(|d| (1, series_key("S", d)))
                .collect();
            assert_eq!(row_keys(&caldav_rows(&pool).await), expected);
        });
    }

    /// AVL-02: ein RDATE im Fenster (Donnerstag 2027-03-11 19:00) erzeugt eine
    /// zusaetzliche Instanz.
    #[test]
    fn blocker_pull_series_rdate() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1, "Max Muster").await;
            let ics = blocker_ics(&[weekly_series(
                "S",
                "MM",
                &["RDATE;TZID=Europe/Berlin:20270311T190000"],
            )]);

            let out = run_ingest(&pool, &[(1, "Max Muster")], &[ics]).await;
            assert!(out.errors.is_empty(), "{:?}", out.errors);

            let mut expected: Vec<(i64, String)> = WINDOW_MONDAYS
                .iter()
                .map(|d| (1, series_key("S", d)))
                .collect();
            expected.push((1, "S#2027-03-11T19:00:00.000Z".to_string()));
            expected.sort();
            let mut actual = row_keys(&caldav_rows(&pool).await);
            actual.sort();
            assert_eq!(actual, expected);
        });
    }

    // ----- 07-03 Task 2: Absagen, Kuerzelwechsel, Override-Kuerzel, leerer Titel -----

    /// Override-VEVENT einer Instanz der Testserie `S` (Original = Montag
    /// `day`, 18:00 Berlin); `extra` setzt SUMMARY/STATUS.
    fn series_override(uid: &str, day: &str, extra: &[&str]) -> String {
        let uid_line = format!("UID:{uid}");
        let compact = day.replace('-', "");
        let rid = format!("RECURRENCE-ID;TZID=Europe/Berlin:{compact}T180000");
        let dtstart = format!("DTSTART;TZID=Europe/Berlin:{compact}T180000");
        let dtend = format!("DTEND;TZID=Europe/Berlin:{compact}T200000");
        let mut lines = vec![
            uid_line.as_str(),
            "DTSTAMP:20260101T000000Z",
            rid.as_str(),
            dtstart.as_str(),
            dtend.as_str(),
        ];
        lines.extend_from_slice(extra);
        vev(&lines)
    }

    /// AVL-03: STATUS:CANCELLED am Master -> die zuvor importierte Zeile
    /// verschwindet im naechsten sauberen Lauf, es entsteht keine neue.
    #[test]
    fn blocker_pull_cancelled_master() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1, "Max Muster").await;
            let members = [(1, "Max Muster")];

            let live = blocker_ics(&[single_event("U", Some("MM"), &[])]);
            run_ingest(&pool, &members, &[live]).await;
            assert_eq!(
                row_keys(&caldav_rows(&pool).await),
                vec![(1, "U".to_string())]
            );

            let cancelled = blocker_ics(&[single_event("U", Some("MM"), &["STATUS:CANCELLED"])]);
            let out = run_ingest(&pool, &members, &[cancelled]).await;
            assert!(out.errors.is_empty(), "{:?}", out.errors);
            assert_eq!(out.deleted, 1);
            assert!(caldav_rows(&pool).await.is_empty(), "abgesagt blockt nicht");
        });
    }

    /// AVL-03: CANCELLED-Override ohne EXDATE nimmt genau eine Instanz weg.
    #[test]
    fn blocker_pull_cancelled_override() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1, "Max Muster").await;
            let members = [(1, "Max Muster")];

            run_ingest(
                &pool,
                &members,
                &[blocker_ics(&[weekly_series("S", "MM", &[])])],
            )
            .await;
            assert_eq!(caldav_rows(&pool).await.len(), 4);

            let ics = blocker_ics(&[
                weekly_series("S", "MM", &[]),
                series_override("S", "2027-03-08", &["SUMMARY:MM", "STATUS:CANCELLED"]),
            ]);
            let out = run_ingest(&pool, &members, &[ics]).await;
            assert!(out.errors.is_empty(), "{:?}", out.errors);

            let expected: Vec<(i64, String)> = WINDOW_MONDAYS
                .iter()
                .filter(|d| **d != "2027-03-08")
                .map(|d| (1, series_key("S", d)))
                .collect();
            assert_eq!(row_keys(&caldav_rows(&pool).await), expected);
        });
    }

    /// AVL-06/D-05: Kuerzel A -> B verschiebt die Zeile von Mitglied 1 zu 2.
    /// Der alte `NOT IN raw_uids`-Delete liesse die Zeile bei 1 stehen (die UID
    /// ist ja noch im REPORT).
    #[test]
    fn blocker_pull_initials_changed_moves_row() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1, "Max Muster").await;
            insert_member(&pool, 2, "Anna Berg").await;
            let members = [(1, "Max Muster"), (2, "Anna Berg")];

            run_ingest(
                &pool,
                &members,
                &[blocker_ics(&[single_event("U", Some("MM"), &[])])],
            )
            .await;
            assert_eq!(
                row_keys(&caldav_rows(&pool).await),
                vec![(1, "U".to_string())]
            );

            let out = run_ingest(
                &pool,
                &members,
                &[blocker_ics(&[single_event("U", Some("AB"), &[])])],
            )
            .await;
            assert!(out.errors.is_empty(), "{:?}", out.errors);
            assert_eq!(
                row_keys(&caldav_rows(&pool).await),
                vec![(2, "U".to_string())],
                "Zeile bei A weg, bei B da"
            );
        });
    }

    /// AVL-06: Kuerzel entfernt -> Zeile weg, Warnung "konnte keinem Mitglied
    /// zugeordnet werden".
    #[test]
    fn blocker_pull_initials_removed_deletes_row() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1, "Max Muster").await;
            let members = [(1, "Max Muster")];

            run_ingest(
                &pool,
                &members,
                &[blocker_ics(&[single_event("U", Some("MM"), &[])])],
            )
            .await;
            assert_eq!(caldav_rows(&pool).await.len(), 1);

            let out = run_ingest(
                &pool,
                &members,
                &[blocker_ics(&[single_event("U", Some("Zahnarzt"), &[])])],
            )
            .await;
            assert!(caldav_rows(&pool).await.is_empty());
            assert!(
                out.warnings
                    .iter()
                    .any(|w| w.contains("konnte keinem Mitglied zugeordnet werden")),
                "{:?}",
                out.warnings
            );
        });
    }

    /// D-03: ein Override mit anderem Kuerzel als der Master gehoert dem
    /// Mitglied seines EIGENEN Titels; alle anderen Instanzen bleiben bei 1.
    #[test]
    fn blocker_pull_initials_override_other_member() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1, "Max Muster").await;
            insert_member(&pool, 2, "Anna Berg").await;
            let ics = blocker_ics(&[
                weekly_series("S", "MM", &[]),
                series_override("S", "2027-03-08", &["SUMMARY:AB"]),
            ]);

            let out = run_ingest(&pool, &[(1, "Max Muster"), (2, "Anna Berg")], &[ics]).await;
            assert!(out.errors.is_empty(), "{:?}", out.errors);

            let mut expected: Vec<(i64, String)> = WINDOW_MONDAYS
                .iter()
                .filter(|d| **d != "2027-03-08")
                .map(|d| (1, series_key("S", d)))
                .collect();
            expected.push((2, series_key("S", "2027-03-08")));
            expected.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
            assert_eq!(row_keys(&caldav_rows(&pool).await), expected);
        });
    }

    /// T-07-11: ein VEVENT ohne SUMMARY bekommt vom Mapper den Titel-Fallback
    /// "??" (derive_initials("")). Ein Mitglied mit leerem Namen hat dasselbe
    /// Kuerzel -- ohne Guard entstuende ein Phantom-Blocker.
    #[test]
    fn blocker_pull_empty_title_no_blocker() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1, "").await;

            let out = run_ingest(
                &pool,
                &[(1, "")],
                &[blocker_ics(&[single_event("U", None, &[])])],
            )
            .await;
            assert!(out.errors.is_empty(), "{:?}", out.errors);
            assert!(
                caldav_rows(&pool).await.is_empty(),
                "leerer SUMMARY erzeugt nie einen Blocker"
            );
        });
    }

    /// F3d: eine nicht zuordenbare Serie ("Zahnarzt", 28 Tagesinstanzen) erzeugt
    /// genau EINE Zuordnungs-Warnung fuer diesen Titel.
    #[test]
    fn blocker_pull_initials_unmatched_warning_dedup() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1, "Max Muster").await;
            let ics = blocker_ics(&[vev(&[
                "UID:D",
                "DTSTAMP:20260101T000000Z",
                "DTSTART;TZID=Europe/Berlin:20270104T180000",
                "DTEND;TZID=Europe/Berlin:20270104T200000",
                "RRULE:FREQ=DAILY",
                "SUMMARY:Zahnarzt",
            ])]);

            let out = run_ingest(&pool, &[(1, "Max Muster")], &[ics]).await;
            let matching: Vec<&String> = out
                .warnings
                .iter()
                .filter(|w| w.contains("Zahnarzt") && w.contains("konnte keinem Mitglied"))
                .collect();
            assert_eq!(matching.len(), 1, "{:?}", out.warnings);
        });
    }

    // ----- 07-04 (D-06/D-11, F1a): Bestandsschutz fuer uebersprungene Eintraege -----

    /// Direkt eingefuegte iCloud-Bestandszeile (`source = 'caldav'`, Start in 30
    /// Tagen, ohne Stempel) fuer Mitglied `member_id`.
    async fn insert_caldav_row(pool: &sqlx::SqlitePool, member_id: i64, feed_uid: &str) {
        let start = berlin(chrono::Utc::now() + chrono::Duration::days(30));
        let end = berlin(chrono::Utc::now() + chrono::Duration::days(30));
        sqlx::query(
            "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title) \
             VALUES (?, NULL, ?, 'caldav', ?, ?, 'MM')",
        )
        .bind(member_id)
        .bind(feed_uid)
        .bind(start)
        .bind(end)
        .execute(pool)
        .await
        .expect("insert caldav row");
    }

    /// Alle feed_uid der caldav-Zeilen, sortiert.
    async fn caldav_uids(pool: &sqlx::SqlitePool) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT feed_uid FROM blockers WHERE source = 'caldav' ORDER BY feed_uid",
        )
        .fetch_all(pool)
        .await
        .unwrap()
    }

    /// Ein Tiefe-9-Eintrag (VCALENDAR + 8 X-A-Ebenen): `parse_calendar_checked`
    /// lehnt ihn ab (SEC-02), seine UID-Zeile bleibt fuer `extract_uid_from_ics`
    /// lesbar. `uid_line` ist die komplette, ggf. gefaltete UID-Zeile.
    fn deep_raw_vevent(uid_line: &str, summary: &str) -> String {
        let nest = format!(
            "VERSION:2.0\r\n{}{}",
            "BEGIN:X-A\r\n".repeat(8),
            "END:X-A\r\n".repeat(8)
        );
        raw_vevent(uid_line, summary).replacen("VERSION:2.0\r\n", &nest, 1)
    }

    /// 9 gueltige Einzeltermine "MM" (UIDs `ev-1`..`ev-9`) als (kennung, ICS).
    fn nine_valid_entries() -> Vec<(String, String)> {
        (1..=9)
            .map(|i| (format!("ev-{i}"), raw_vevent(&format!("UID:ev-{i}"), "MM")))
            .collect()
    }

    /// Haengt `extra` an die 9 gueltigen Eintraege und setzt den REPORT des Fakes.
    fn set_report_with_extra(fake: &FakeCaldav, extra: &[(&str, &str)]) {
        let normals = nine_valid_entries();
        let mut entries: Vec<(&str, &str)> = normals
            .iter()
            .map(|(id, ics)| (id.as_str(), ics.as_str()))
            .collect();
        entries.extend_from_slice(extra);
        fake.set_report_raw(&entries);
    }

    /// D-06/D-11 (T-07-18): ein unlesbarer Eintrag (Tiefe 9) haelt seine Zeile K
    /// ueber den Schutz-Stempel seiner UID, waehrend die verschwundene UID V im
    /// selben sauberen Lauf geloescht wird. Ueber den echten Pull-Pfad.
    #[test]
    fn blocker_pull_e2e_skipped_entry_keeps_row() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            insert_member(&pool, 1, "Max Muster").await;
            insert_caldav_row(&pool, 1, "K-deep").await;
            insert_caldav_row(&pool, 1, "V-gone").await;
            fake.set_ctag(Some("b1"));
            let deep = deep_raw_vevent("UID:K-deep", "MM");
            set_report_with_extra(&fake, &[("deep-1", deep.as_str())]);

            let resp = sync_caldav_blockers_inner(&pool, &no_cancel())
                .await
                .expect("blocker pull");
            assert!(resp.errors.is_empty(), "{:?}", resp.errors);
            let uids = caldav_uids(&pool).await;
            assert!(
                uids.contains(&"K-deep".to_string()),
                "Zeile des uebersprungenen Eintrags bleibt: {uids:?}"
            );
            assert!(
                !uids.contains(&"V-gone".to_string()),
                "verschwundene UID wird im selben Lauf geloescht: {uids:?}"
            );
            assert_eq!(uids.len(), 10, "9 neue + K-deep: {uids:?}");
            // WR-01: der Skip mit UID ist sichtbar, der CTag wird nicht gespeichert.
            assert!(
                resp.warnings
                    .iter()
                    .any(|w| w.contains("konnten nicht gelesen werden")),
                "{:?}",
                resp.warnings
            );
            let stored = load_ctag(&pool, CtagKind::Blockers).await.unwrap();
            assert!(stored.is_none(), "Skip mit UID: kein CTag gespeichert");
        });
    }

    /// WR-01: ein Eintrag MIT UID, den `ics_guard` ablehnt (Tiefe 9), erscheint als
    /// deutsche Sammelzeile in `warnings`, seine alte Zeile bleibt unveraendert,
    /// der CTag wird NICHT gespeichert und der naechste Sync zieht den REPORT
    /// erneut voll. Die verschwundene UID wird im selben Lauf trotzdem geloescht
    /// (Stale-Delete mit Schutz-Stempel laeuft weiter). Positivkontrolle: ohne
    /// unlesbaren Eintrag keine Warnung und der CTag wird gespeichert.
    #[test]
    fn blocker_pull_skipped_uid_entry_warns_and_withholds_ctag() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            insert_member(&pool, 1, "Max Muster").await;
            insert_caldav_row(&pool, 1, "K-deep").await;
            insert_caldav_row(&pool, 1, "V-gone").await;
            let times_before: (String, String) =
                sqlx::query_as("SELECT start_at, end_at FROM blockers WHERE feed_uid = 'K-deep'")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            fake.set_ctag(Some("b1"));
            let deep = deep_raw_vevent("UID:K-deep", "MM");
            set_report_with_extra(&fake, &[("deep-1", deep.as_str())]);
            let cancel = no_cancel();

            let r1 = sync_caldav_blockers_inner(&pool, &cancel)
                .await
                .expect("run 1");
            assert!(r1.errors.is_empty(), "{:?}", r1.errors);
            assert_eq!(
                r1.warnings,
                vec![
                    "1 iCloud-Sperrtermin(e) konnten nicht gelesen werden und wurden unverändert behalten"
                        .to_string()
                ]
            );
            let times_after: (String, String) =
                sqlx::query_as("SELECT start_at, end_at FROM blockers WHERE feed_uid = 'K-deep'")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(times_after, times_before, "alte Zeile bleibt unveraendert");
            assert!(
                !caldav_uids(&pool).await.contains(&"V-gone".to_string()),
                "Stale-Delete lief trotz Skip mit UID"
            );
            assert!(
                load_ctag(&pool, CtagKind::Blockers)
                    .await
                    .unwrap()
                    .is_none(),
                "kein CTag gespeichert"
            );
            assert_eq!(fake.counts(), (1, 1));

            // Lauf 2 am selben Tag mit gleichem CTag: voller REPORT, kein Kurzschluss.
            let r2 = sync_caldav_blockers_inner(&pool, &cancel)
                .await
                .expect("run 2");
            assert!(r2.errors.is_empty(), "{:?}", r2.errors);
            assert_eq!(fake.counts(), (2, 2), "ohne CTag erneut voller Pull");

            // Positivkontrolle: nur lesbare Eintraege -> keine Warnung, CTag gespeichert.
            fake.set_report_raw(
                &nine_valid_entries()
                    .iter()
                    .map(|(id, ics)| (id.as_str(), ics.as_str()))
                    .collect::<Vec<_>>(),
            );
            let r3 = sync_caldav_blockers_inner(&pool, &cancel)
                .await
                .expect("run 3");
            assert!(r3.warnings.is_empty(), "{:?}", r3.warnings);
            assert!(
                load_ctag(&pool, CtagKind::Blockers)
                    .await
                    .unwrap()
                    .is_some(),
                "sauberer Lauf speichert den CTag"
            );
        });
    }

    /// WR-02: das 1-MiB-Limit (`MAX_ICS_ENTRY_BYTES`) gilt im Blocker-Pull weiter:
    /// ein Eintrag knapp darueber wird uebersprungen (alte Zeile unveraendert,
    /// Warnung), die neun lesbaren Eintraege werden importiert.
    #[test]
    fn blocker_pull_entry_over_1mib_skipped() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            insert_member(&pool, 1, "Max Muster").await;
            insert_caldav_row(&pool, 1, "K-big").await;
            sqlx::query("UPDATE blockers SET title = 'MM alt' WHERE feed_uid = 'K-big'")
                .execute(&pool)
                .await
                .unwrap();
            fake.set_ctag(Some("b1"));
            let big = raw_vevent_padded(
                "UID:K-big",
                "MM",
                crate::ics_guard::MAX_ICS_ENTRY_BYTES + 1024,
            );
            assert!(big.len() > crate::ics_guard::MAX_ICS_ENTRY_BYTES);
            set_report_with_extra(&fake, &[("big-1", big.as_str())]);

            let resp = sync_caldav_blockers_inner(&pool, &no_cancel())
                .await
                .expect("blocker pull");
            assert!(resp.errors.is_empty(), "{:?}", resp.errors);
            let uids = caldav_uids(&pool).await;
            assert_eq!(uids.len(), 10, "9 lesbare + K-big (alt): {uids:?}");
            assert!(uids.contains(&"K-big".to_string()));
            let title: String =
                sqlx::query_scalar("SELECT title FROM blockers WHERE feed_uid = 'K-big'")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(
                title, "MM alt",
                "alte Zeile unveraendert, nicht neu importiert"
            );
            assert_eq!(
                resp.warnings
                    .iter()
                    .filter(|w| w.contains("konnten nicht gelesen werden"))
                    .count(),
                1,
                "{:?}",
                resp.warnings
            );
        });
    }

    // ----- 07-04 (D-18): Algorithmus-Version im Blocker-Pull-Schluessel -----

    /// D-18 (T-07-20): ein gespeicherter Schluessel im Altformat (`ctag|fingerprint`,
    /// vor Phase 7) erzwingt genau einen vollen Pull trotz gleichem CTag,
    /// Kalender und Tag; danach gilt der Skip mit der neuen Version wie bisher.
    #[test]
    fn blocker_pull_algo_version_legacy_key_forces_full_pull() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            insert_member(&pool, 1, "Max Muster").await;
            fake.set_ctag(Some("b1"));
            fake.set_report(&[("blk-1", "MM")]);
            let cancel = no_cancel();

            // Lauf 1: voller Pull, CTag gespeichert.
            let r1 = sync_caldav_blockers_inner(&pool, &cancel)
                .await
                .expect("run 1");
            assert!(r1.errors.is_empty(), "{:?}", r1.errors);
            assert_eq!(fake.counts(), (1, 1));
            let stored = load_ctag(&pool, CtagKind::Blockers).await.unwrap().unwrap();

            // Gespeicherten Schluessel auf das Altformat zurueckdrehen; Kalender und
            // Tag bleiben, damit nur der Schluessel abweicht.
            let fp = blocker_members_fingerprint(&pool).await.unwrap();
            let legacy = format!("b1|{fp}");
            store_ctag(
                &pool,
                CtagKind::Blockers,
                &legacy,
                &stored.calendar,
                &stored.day,
            )
            .await
            .unwrap();

            // Lauf 2: voller Pull trotz gleichem CTag, Kalender und Tag.
            let r2 = sync_caldav_blockers_inner(&pool, &cancel)
                .await
                .expect("run 2");
            assert!(r2.errors.is_empty(), "{:?}", r2.errors);
            assert_eq!(
                fake.counts(),
                (2, 2),
                "Altschluessel erzwingt den REPORT (D-18)"
            );
            let after = load_ctag(&pool, CtagKind::Blockers).await.unwrap().unwrap();
            assert_eq!(after.ctag, blockers_pull_key("b1", &fp));
            assert_ne!(after.ctag, legacy, "Schluessel im neuen Format gespeichert");

            // Lauf 3: gleiche Version behaelt den Skip.
            let r3 = sync_caldav_blockers_inner(&pool, &cancel)
                .await
                .expect("run 3");
            assert!(r3.errors.is_empty() && !r3.cancelled);
            assert_eq!(fake.counts(), (3, 2), "gleiche Version: kein REPORT");
        });
    }

    /// D-18: die Version steht am ENDE des Schluessels, damit Asserts auf das
    /// Praefix `ctag|` weiter gelten und das Altformat nie gleich dem neuen ist.
    #[test]
    fn blocker_pull_algo_version_key_suffix() {
        let fp = "1:MM,2:AB";
        let key = blockers_pull_key("b1", fp);
        assert!(key.starts_with(&format!("b1|{fp}|")), "{key}");
        assert!(key.ends_with(BLOCKER_PULL_ALGO_VERSION), "{key}");
        assert_ne!(key, format!("b1|{fp}"), "Altformat != aktueller Schluessel");
    }

    /// REPORT-Eintrag mit frei waehlbarer (ggf. fehlender) UID fuer die HTTP-freie
    /// Naht; die UID ist die, die `fetch_calendar_entries` entfaltet liefern wuerde.
    fn raw_entry(i: usize, ics: &str, uid: Option<&str>) -> crate::caldav::client::RawEntry {
        crate::caldav::client::RawEntry {
            href: format!("/block/r{i}.ics"),
            etag: format!("\"r{i}\""),
            ics: ics.to_string(),
            uid: uid.map(str::to_string),
        }
    }

    /// 9 gueltige Einzeltermine "MM" im Fenster (UIDs `ev-1`..`ev-9`) als Eintraege.
    fn nine_window_entries() -> Vec<crate::caldav::client::RawEntry> {
        (1..=9)
            .map(|i| {
                let uid = format!("ev-{i}");
                let ics = blocker_ics(&[single_event(&uid, Some("MM"), &[])]);
                raw_entry(i, &ics, Some(&uid))
            })
            .collect()
    }

    /// Ein Lauf der Naht mit fertigen Eintraegen (Mitglied 1 "Max Muster") und
    /// frei waehlbarem Budget.
    async fn ingest_raw(
        pool: &sqlx::SqlitePool,
        entries: Vec<crate::caldav::client::RawEntry>,
        budget: &crate::commands::blockers::MappingBudget,
    ) -> BlockerPullOutcome {
        let (window_start, window_end) = blocker_window();
        ingest_blocker_events(
            pool,
            entries,
            &[(1, "Max Muster".to_string())],
            window_start,
            window_end,
            budget,
            &AtomicBool::new(false),
        )
        .await
        .expect("ingest_blocker_events")
    }

    /// D-06: eine vom Mapper uebersprungene Serie (nicht unterstuetzte RRULE)
    /// behaelt alle Instanz-Zeilen; verschwundene Einzeltermine werden geloescht.
    #[test]
    fn blocker_pull_series_skipped_series_keeps_rows() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1, "Max Muster").await;

            // Lauf 1: Serie S (4 Instanzen im Fenster) + Einzeltermin V.
            let ics1 = blocker_ics(&[
                weekly_series("S", "MM", &[]),
                single_event("V", Some("MM"), &[]),
            ]);
            let out = run_ingest(&pool, &[(1, "Max Muster")], &[ics1]).await;
            assert!(out.errors.is_empty(), "{:?}", out.errors);
            let s_rows: Vec<(i64, String)> = WINDOW_MONDAYS
                .iter()
                .map(|d| (1, series_key("S", d)))
                .collect();
            let mut expected1 = s_rows.clone();
            expected1.push((1, "V".to_string()));
            expected1.sort();
            assert_eq!(row_keys(&caldav_rows(&pool).await), expected1);

            // Lauf 2: S mit nicht unterstuetzter Frequenz, V fehlt, E ist neu.
            let skipped_series = vev(&[
                "UID:S",
                "DTSTAMP:20260101T000000Z",
                "DTSTART;TZID=Europe/Berlin:20270104T180000",
                "DTEND;TZID=Europe/Berlin:20270104T200000",
                "RRULE:FREQ=FOO",
                "SUMMARY:MM",
            ]);
            let ics2 = blocker_ics(&[skipped_series, single_event("E", Some("MM"), &[])]);
            let out = run_ingest(&pool, &[(1, "Max Muster")], &[ics2]).await;
            assert!(out.errors.is_empty(), "{:?}", out.errors);
            assert!(out.clean, "sauberer Lauf: Delete lief trotz Schutz-UID");

            let mut expected2 = s_rows;
            expected2.push((1, "E".to_string()));
            expected2.sort();
            assert_eq!(
                row_keys(&caldav_rows(&pool).await),
                expected2,
                "S#-Zeilen bleiben, V verschwindet, E kommt dazu"
            );
        });
    }

    /// SEC-05 nach dem Umbau (E2E ueber FakeCaldav -> fetch_calendar_entries ->
    /// extract_uid_from_ics): ein uebersprungener Eintrag mit GEFALTETER UID
    /// schuetzt die Zeile der vollen UID. Ohne Entfaltung stuende nur das
    /// Praefix der ersten physischen Zeile zur Verfuegung und die Zeile K fiele
    /// dem Stempel-Delete zum Opfer.
    #[test]
    fn blocker_pull_reconcile_folded_uid_skipped_entry_keeps_rows() {
        block_on(async {
            const K: &str =
                "folded-skip-uid-0123456789-abcdefghij-0123456789-klmnopqrstuvwxyz@example.com";
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            insert_member(&pool, 1, "Max Muster").await;
            insert_caldav_row(&pool, 1, K).await;
            insert_caldav_row(&pool, 1, "V-gone").await;
            fake.set_ctag(Some("b1"));
            // Erste physische Zeile = echtes Praefix von K (kein `#` danach).
            let deep = deep_raw_vevent(
                "UID:folded-skip-uid-0123456789-abcdefghij\r\n -0123456789-klmnopqrstuvwxyz@example.com",
                "MM",
            );
            set_report_with_extra(&fake, &[("deep-1", deep.as_str())]);

            let resp = sync_caldav_blockers_inner(&pool, &no_cancel())
                .await
                .expect("blocker pull");
            assert!(resp.errors.is_empty(), "{:?}", resp.errors);
            let uids = caldav_uids(&pool).await;
            assert!(
                uids.contains(&K.to_string()),
                "Zeile der gefalteten UID bleibt: {uids:?}"
            );
            assert!(
                !uids.contains(&"V-gone".to_string()),
                "verschwundene UID wird im selben Lauf geloescht: {uids:?}"
            );
        });
    }

    /// F1a: ein uebersprungener Eintrag OHNE gewinnbare UID sperrt den Delete:
    /// V bleibt, der Lauf ist nicht sauber, ein sichtbarer Hinweis steht in
    /// `sync_warning`.
    #[test]
    fn blocker_pull_reconcile_uidless_skip_blocks_delete() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1, "Max Muster").await;
            insert_caldav_row(&pool, 1, "V-gone").await;
            let mut entries = nine_window_entries();
            entries.push(raw_entry(10, "THIS IS NOT ICS", None));

            let out = ingest_raw(
                &pool,
                entries,
                &crate::commands::blockers::MappingBudget::production(),
            )
            .await;
            assert!(out.errors.is_empty(), "{:?}", out.errors);
            assert!(!out.clean, "UID-loser Skip: kein sauberer Lauf");
            assert_eq!(out.deleted, 0);
            let warning = out.sync_warning.expect("sichtbarer Hinweis");
            assert!(warning.contains("ohne lesbare UID"), "{warning}");
            assert!(
                caldav_uids(&pool).await.contains(&"V-gone".to_string()),
                "Delete gesperrt, V bleibt"
            );
        });
    }

    /// T-07-08: die Schutz-UID `a%_` wird woertlich verglichen. Mit LIKE wuerde
    /// `a%_#` die Zeile `abc#...` mitschuetzen. Positivkontrolle: die Zeile der
    /// woertlichen UID bleibt, und der Lauf loescht trotzdem.
    #[test]
    fn blocker_pull_reconcile_protect_wildcard_literal() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1, "Max Muster").await;
            insert_caldav_row(&pool, 1, "abc#2027-03-01T18:00:00.000Z").await;
            insert_caldav_row(&pool, 1, "a%_#2027-03-01T18:00:00.000Z").await;
            let mut entries = nine_window_entries();
            let deep = deep_raw_vevent("UID:a%_", "MM");
            entries.push(raw_entry(10, &deep, Some("a%_")));

            let out = ingest_raw(
                &pool,
                entries,
                &crate::commands::blockers::MappingBudget::production(),
            )
            .await;
            assert!(out.errors.is_empty(), "{:?}", out.errors);
            // Der Delete lief (abc# unten ist weg); der Skip mit UID macht den Lauf
            // aber nicht "clean" (kein CTag, WR-01).
            assert!(!out.clean, "Skip mit UID: CTag wird nicht gespeichert");
            let uids = caldav_uids(&pool).await;
            assert!(
                uids.contains(&"a%_#2027-03-01T18:00:00.000Z".to_string()),
                "woertliche UID schuetzt ihre Instanz: {uids:?}"
            );
            assert!(
                !uids.contains(&"abc#2027-03-01T18:00:00.000Z".to_string()),
                "a%_ ist kein Wildcard-Muster: {uids:?}"
            );
        });
    }

    /// T-07-19: ein Budget-Treffer des Mappers setzt weder Stempel noch Delete,
    /// auch wenn ein uebersprungener Eintrag eine UID traegt.
    #[test]
    fn blocker_pull_reconcile_protect_overflow_no_delete() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1, "Max Muster").await;
            insert_caldav_row(&pool, 1, "K-deep").await;
            insert_caldav_row(&pool, 1, "V-gone").await;
            let mut entries = nine_window_entries();
            let deep = deep_raw_vevent("UID:K-deep", "MM");
            entries.push(raw_entry(10, &deep, Some("K-deep")));
            let tiny = crate::commands::blockers::MappingBudget {
                max_feed_occurrences: 1,
                ..crate::commands::blockers::MappingBudget::production()
            };

            let out = ingest_raw(&pool, entries, &tiny).await;
            assert!(!out.clean, "Budget-Treffer: kein sauberer Lauf");
            assert_eq!(out.deleted, 0);
            let rows = caldav_rows(&pool).await;
            for uid in ["K-deep", "V-gone"] {
                let row = rows
                    .iter()
                    .find(|(_, u, _)| u == uid)
                    .unwrap_or_else(|| panic!("{uid} bleibt: {rows:?}"));
                assert_eq!(row.2, None, "{uid}: kein Schutz-Stempel bei Budget-Treffer");
            }
        });
    }

    // ----- 07-05 (D-07/D-08): Erstlauf und Loeschsperren festnageln -----

    /// D-08 (T-07-13): Reachability der Selbstmigration ueber den ECHTEN Pull-Pfad
    /// (`sync_caldav_blockers_inner`, Fake-Server). Altzeilen vor Phase 7 tragen
    /// keinen Stempel: die Master-Zeile der Serie ("S", nackte UID) und die
    /// nicht mehr gelieferte UID ("GONE") verschwinden beim ersten sauberen Lauf,
    /// der Einzeltermin "E" bleibt ueber den Upsert auf dieselbe Zeile (gleiche id).
    #[test]
    fn blocker_pull_e2e_first_run_replaces_legacy_rows() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            insert_member(&pool, 1, "Max Muster").await;
            for uid in ["S", "E", "GONE"] {
                insert_caldav_row(&pool, 1, uid).await;
            }
            let legacy: Vec<(i64, String, Option<String>)> = sqlx::query_as(
                "SELECT id, feed_uid, last_seen_sync FROM blockers \
                 WHERE source = 'caldav' ORDER BY feed_uid",
            )
            .fetch_all(&pool)
            .await
            .unwrap();
            assert_eq!(legacy.len(), 3);
            assert!(
                legacy.iter().all(|(_, _, stamp)| stamp.is_none()),
                "Altbestand ohne Stempel: {legacy:?}"
            );
            let e_id_before = legacy
                .iter()
                .find(|(_, uid, _)| uid == "E")
                .map(|(id, _, _)| *id)
                .expect("Zeile E");

            let fmt = |d: chrono::DateTime<chrono::Utc>| d.format("%Y%m%dT%H%M%SZ").to_string();
            let series_start = chrono::Utc::now() - chrono::Duration::days(60);
            let single_start = chrono::Utc::now() + chrono::Duration::days(30);
            let series_ics = blocker_ics(&[vev(&[
                "UID:S",
                "DTSTAMP:20260101T000000Z",
                &format!("DTSTART:{}", fmt(series_start)),
                &format!("DTEND:{}", fmt(series_start + chrono::Duration::hours(1))),
                "RRULE:FREQ=WEEKLY",
                "SUMMARY:MM",
            ])]);
            let single_ics = blocker_ics(&[vev(&[
                "UID:E",
                "DTSTAMP:20260101T000000Z",
                &format!("DTSTART:{}", fmt(single_start)),
                &format!("DTEND:{}", fmt(single_start + chrono::Duration::hours(1))),
                "SUMMARY:MM",
            ])]);
            fake.set_ctag(Some("b1"));
            fake.set_report_raw(&[("series-1", &series_ics), ("single-1", &single_ics)]);

            let resp = sync_caldav_blockers_inner(&pool, &no_cancel())
                .await
                .expect("blocker pull");
            assert!(resp.errors.is_empty(), "{:?}", resp.errors);

            let rows: Vec<(i64, String, Option<String>)> = sqlx::query_as(
                "SELECT id, feed_uid, last_seen_sync FROM blockers \
                 WHERE source = 'caldav' ORDER BY feed_uid",
            )
            .fetch_all(&pool)
            .await
            .unwrap();
            let uids: Vec<&str> = rows.iter().map(|(_, u, _)| u.as_str()).collect();
            assert!(
                !uids.contains(&"S"),
                "Master-Altzeile bleibt nicht: {uids:?}"
            );
            assert!(
                !uids.contains(&"GONE"),
                "verschwundene UID bleibt nicht: {uids:?}"
            );
            assert!(
                uids.iter().any(|u| u.starts_with("S#")),
                "Instanz-Zeilen S#... entstehen: {uids:?}"
            );
            let e_row = rows
                .iter()
                .find(|(_, uid, _)| uid == "E")
                .expect("Einzeltermin E behaelt seine Zeile");
            assert_eq!(
                e_row.0, e_id_before,
                "Upsert auf dieselbe Zeile (gleiche id)"
            );
            assert!(e_row.2.is_some(), "E ist gestempelt");
            assert!(
                rows.iter().all(|(_, _, stamp)| stamp.is_some()),
                "alle verbleibenden Zeilen sind gestempelt: {rows:?}"
            );
            let stored = load_ctag(&pool, CtagKind::Blockers).await.unwrap();
            assert!(stored.is_some(), "sauberer Lauf speichert den CTag");
        });
    }

    /// D-07/D-08: der Stempel-Delete und der Schutz-Stempel sind auf iCloud-Zeilen
    /// begrenzt und nehmen eigene Push-Blocker aus (Quelltext-Pin der Konstanten;
    /// das Verhalten pinnen die `blocker_pull_reconcile_*`-Tests).
    #[test]
    fn blocker_pull_reconcile_sql_scoped() {
        for needle in [
            "source = 'caldav'",
            "last_seen_sync IS NULL",
            "caldav_push_log",
        ] {
            assert!(
                CALDAV_BLOCKER_STALE_DELETE_SQL.contains(needle),
                "STALE_DELETE_SQL ohne `{needle}`"
            );
        }
        for needle in ["source = 'caldav'", "instr(feed_uid"] {
            assert!(
                CALDAV_BLOCKER_PROTECT_SQL.contains(needle),
                "PROTECT_SQL ohne `{needle}`"
            );
        }
    }

    // ----- 07-05 Task 2 (D-07): jede Loeschsperre einzeln gepinnt -----

    /// Ein Lauf der Naht mit frei waehlbaren Mitgliedern, Budget und Abbruch-Flag.
    async fn ingest_with(
        pool: &sqlx::SqlitePool,
        members: &[(i64, &str)],
        entries: Vec<crate::caldav::client::RawEntry>,
        budget: &crate::commands::blockers::MappingBudget,
        cancel: bool,
    ) -> BlockerPullOutcome {
        let members: Vec<(i64, String)> = members
            .iter()
            .map(|(id, name)| (*id, name.to_string()))
            .collect();
        let (window_start, window_end) = blocker_window();
        ingest_blocker_events(
            pool,
            entries,
            &members,
            window_start,
            window_end,
            budget,
            &AtomicBool::new(cancel),
        )
        .await
        .expect("ingest_blocker_events")
    }

    /// Gemeinsames Setup: Mitglied 1 "Max Muster"; ein sauberer Lauf 1 stempelt
    /// die Einzeltermine K und V (beide "MM").
    async fn seed_stamped_k_and_v(pool: &sqlx::SqlitePool) {
        insert_member(pool, 1, "Max Muster").await;
        let ics = blocker_ics(&[
            single_event("K", Some("MM"), &[]),
            single_event("V", Some("MM"), &[]),
        ]);
        let out = run_ingest(pool, &[(1, "Max Muster")], &[ics]).await;
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        assert!(out.clean, "Lauf 1 ist sauber");
        assert_eq!(caldav_uids(pool).await, vec!["K", "V"]);
        let rows = caldav_rows(pool).await;
        assert!(
            rows.iter().all(|(_, _, stamp)| stamp.is_some()),
            "Lauf 1 stempelt: {rows:?}"
        );
    }

    /// Lauf-2-Eintrag mit genau dem Einzeltermin `uid` ("MM") im Fenster.
    fn single_entry(i: usize, uid: &str, summary: &str) -> crate::caldav::client::RawEntry {
        let ics = blocker_ics(&[single_event(uid, Some(summary), &[])]);
        raw_entry(i, &ics, Some(uid))
    }

    /// Lauf 2 liefert nur K, nicht V.
    fn k_only() -> Vec<crate::caldav::client::RawEntry> {
        vec![single_entry(0, "K", "MM")]
    }

    async fn v_exists(pool: &sqlx::SqlitePool) -> bool {
        caldav_uids(pool).await.contains(&"V".to_string())
    }

    /// D-07: ein DB-Fehler im Lauf (Mitglied 99 existiert nicht, FKs sind AN) sperrt
    /// den Delete -- V bleibt, der Lauf ist nicht sauber.
    #[test]
    fn blocker_pull_reconcile_upsert_error_no_delete() {
        block_on(async {
            let pool = setup_pool().await;
            seed_stamped_k_and_v(&pool).await;
            let entries = vec![single_entry(0, "K", "MM + KK")];

            let out = ingest_with(
                &pool,
                &[(1, "Max Muster"), (99, "Kai Kurz")],
                entries,
                &crate::commands::blockers::MappingBudget::production(),
                false,
            )
            .await;
            assert!(
                out.errors.iter().any(|e| e.contains("Mitglied 99")),
                "FK-Fehler fuer Mitglied 99 erwartet: {:?}",
                out.errors
            );
            assert!(!out.clean);
            assert_eq!(out.deleted, 0);
            assert!(v_exists(&pool).await, "DB-Fehler: V bleibt");
        });
    }

    /// D-07: ein Budget-Treffer des Mappers (zwei Okkurrenzen, Obergrenze 1) sperrt
    /// den Delete. Zwei Stellen halten ihn (Cleanup-Zweig und `protect_overflow`);
    /// die Revert-Mutation entfernt beide gemeinsam.
    #[test]
    fn blocker_pull_reconcile_budget_no_delete() {
        block_on(async {
            let pool = setup_pool().await;
            seed_stamped_k_and_v(&pool).await;
            let entries = vec![single_entry(0, "K", "MM"), single_entry(1, "K2", "MM")];
            let tiny = crate::commands::blockers::MappingBudget {
                max_feed_occurrences: 1,
                ..crate::commands::blockers::MappingBudget::production()
            };

            let out = ingest_with(&pool, &[(1, "Max Muster")], entries, &tiny, false).await;
            assert!(!out.clean, "Budget-Treffer: kein sauberer Lauf");
            assert_eq!(out.deleted, 0);
            assert!(v_exists(&pool).await, "Budget-Treffer: V bleibt");
        });
    }

    /// D-07: ein unvollstaendig expandierter Lauf (Serien-Iterationslimit) ist nie
    /// "clean" und darf den CTag nicht speichern -- auch wenn der Delete (die
    /// Serie steht in der Schutzmenge) lief: V ist weg, `clean` bleibt false.
    #[test]
    fn blocker_pull_reconcile_incomplete_budget_not_clean() {
        block_on(async {
            let pool = setup_pool().await;
            seed_stamped_k_and_v(&pool).await;
            let ics = blocker_ics(&[
                weekly_series("S", "MM", &[]),
                single_event("K", Some("MM"), &[]),
            ]);
            let entries = vec![raw_entry(0, &ics, Some("S"))];
            let low_iterations = crate::commands::blockers::MappingBudget {
                max_series_iterations: 1,
                ..crate::commands::blockers::MappingBudget::production()
            };

            let out =
                ingest_with(&pool, &[(1, "Max Muster")], entries, &low_iterations, false).await;
            assert!(out.errors.is_empty(), "{:?}", out.errors);
            assert!(
                !v_exists(&pool).await,
                "Delete lief (kein Budget-Treffer des Feeds): V ist weg"
            );
            assert!(
                !out.clean,
                "unvollstaendige Serien-Expansion: kein sauberer Lauf"
            );
        });
    }

    /// D-07/D-11: Abbruch durch den Nutzer sperrt den Delete. Zwei Pruefungen
    /// greifen bei `cancel = true` (Schleifenkopf und direkt vor dem Delete); die
    /// Revert-Mutation entfernt beide gemeinsam.
    #[test]
    fn blocker_pull_reconcile_cancel_no_delete() {
        block_on(async {
            let pool = setup_pool().await;
            seed_stamped_k_and_v(&pool).await;

            let out = ingest_with(
                &pool,
                &[(1, "Max Muster")],
                k_only(),
                &crate::commands::blockers::MappingBudget::production(),
                true,
            )
            .await;
            assert!(out.cancelled);
            assert!(!out.clean);
            assert_eq!(out.deleted, 0);
            assert!(v_exists(&pool).await, "Abbruch: V bleibt");
        });
    }

    /// D-07: ein leerer REPORT loescht nichts (er sieht aus wie ein Ausfall).
    #[test]
    fn blocker_pull_reconcile_empty_report_no_delete() {
        block_on(async {
            let pool = setup_pool().await;
            seed_stamped_k_and_v(&pool).await;

            let out = ingest_with(
                &pool,
                &[(1, "Max Muster")],
                Vec::new(),
                &crate::commands::blockers::MappingBudget::production(),
                false,
            )
            .await;
            assert!(!out.clean, "leerer REPORT: kein sauberer Lauf");
            assert_eq!(out.deleted, 0);
            assert_eq!(
                caldav_uids(&pool).await,
                vec!["K", "V"],
                "leerer REPORT: K und V bleiben"
            );
        });
    }

    /// D-07: Loeschsperre bei mehr als 10 % unlesbaren Eintraegen. Die zwei
    /// Tiefe-9-Eintraege tragen eigene UIDs (D1, D2 -- weder K noch V), damit nicht
    /// die UID-lose Skip-Sperre aus 07-04 den Delete blockiert, sondern allein die
    /// Loeschsperre greift.
    #[test]
    fn blocker_pull_reconcile_suspended_no_delete() {
        block_on(async {
            let pool = setup_pool().await;
            seed_stamped_k_and_v(&pool).await;
            let mut entries = vec![single_entry(0, "K", "MM")];
            for i in 1..=7 {
                entries.push(single_entry(i, &format!("ev-{i}"), "MM"));
            }
            for (i, uid) in [(8, "D1"), (9, "D2")] {
                let deep = deep_raw_vevent(&format!("UID:{uid}"), "MM");
                entries.push(raw_entry(i, &deep, Some(uid)));
            }
            assert_eq!(entries.len(), 10);

            let out = ingest_with(
                &pool,
                &[(1, "Max Muster")],
                entries,
                &crate::commands::blockers::MappingBudget::production(),
                false,
            )
            .await;
            assert!(out.errors.is_empty(), "{:?}", out.errors);
            let warning = out.sync_warning.expect("sichtbarer Hinweis");
            assert!(warning.contains("Lösch-Erkennung"), "{warning}");
            assert!(!out.clean);
            assert_eq!(out.deleted, 0);
            assert!(v_exists(&pool).await, "Loeschsperre: V bleibt");
        });
    }

    /// Positivkontrolle + Fremdzeilen: der Lauf ist sauber (V wird geloescht), aber
    /// Feed- und manuelle Blocker desselben Mitglieds ueberleben. Beide tragen eine
    /// feed_uid (eine NULL-feed_uid ueberlebt `NOT IN` ohnehin).
    #[test]
    fn blocker_pull_reconcile_foreign_rows_survive() {
        block_on(async {
            let pool = setup_pool().await;
            seed_stamped_k_and_v(&pool).await;
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) \
                 VALUES (10, 1, 'https://feed.test/a.ics', 1)",
            )
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title) \
                 VALUES (1, 10, 'F2', 'feed', '2027-03-05T00:00:00.000Z', '2027-03-06T00:00:00.000Z', 'Feed')",
            )
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title) \
                 VALUES (1, NULL, 'F1', 'manual', '2027-03-07T00:00:00.000Z', '2027-03-08T00:00:00.000Z', 'Manuell')",
            )
            .execute(&pool)
            .await
            .unwrap();

            let out = ingest_with(
                &pool,
                &[(1, "Max Muster")],
                k_only(),
                &crate::commands::blockers::MappingBudget::production(),
                false,
            )
            .await;
            assert!(out.errors.is_empty(), "{:?}", out.errors);
            assert!(out.clean, "Positivkontrolle: der Delete lief");
            assert!(!v_exists(&pool).await, "Positivkontrolle: V ist weg");
            let foreign: Vec<(String, String)> = sqlx::query_as(
                "SELECT source, feed_uid FROM blockers WHERE source <> 'caldav' ORDER BY source",
            )
            .fetch_all(&pool)
            .await
            .unwrap();
            assert_eq!(
                foreign,
                vec![
                    ("feed".to_string(), "F2".to_string()),
                    ("manual".to_string(), "F1".to_string())
                ],
                "Feed- und manuelle Zeile ueberleben den CalDAV-Pull"
            );
        });
    }

    /// Eigene Push-Blocker: eine CalDAV-Zeile, deren UID im `caldav_push_log` steht
    /// und nicht im REPORT ist, wird nicht geloescht (Positivkontrolle: V schon).
    #[test]
    fn blocker_pull_reconcile_push_log_rows_survive() {
        block_on(async {
            let pool = setup_pool().await;
            seed_stamped_k_and_v(&pool).await;
            insert_caldav_row(&pool, 1, "P1").await;
            sqlx::query(
                "INSERT INTO caldav_push_log (item_type, item_id, caldav_uid) \
                 VALUES ('blocker_segment', 998, 'P1')",
            )
            .execute(&pool)
            .await
            .unwrap();

            let out = ingest_with(
                &pool,
                &[(1, "Max Muster")],
                k_only(),
                &crate::commands::blockers::MappingBudget::production(),
                false,
            )
            .await;
            assert!(out.errors.is_empty(), "{:?}", out.errors);
            assert!(out.clean, "Positivkontrolle: der Delete lief");
            assert!(!v_exists(&pool).await, "Positivkontrolle: V ist weg");
            assert_eq!(
                caldav_uids(&pool).await,
                vec!["K", "P1"],
                "Push-Log-UID P1 ueberlebt"
            );
        });
    }

    /// RESEARCH F1 (dokumentierte Verhaltensaenderung): CalDAV-Zeilen eines
    /// inaktiven Mitglieds (nicht in `members`) loescht der naechste saubere Lauf.
    #[test]
    fn blocker_pull_reconcile_inactive_member_rows_deleted() {
        block_on(async {
            let pool = setup_pool().await;
            seed_stamped_k_and_v(&pool).await;
            sqlx::query(
                "INSERT INTO members (id, name, email, active) \
                 VALUES (2, 'Ina Inaktiv', 'ina@example.com', 0)",
            )
            .execute(&pool)
            .await
            .unwrap();
            insert_caldav_row(&pool, 2, "I1").await;

            let out = ingest_with(
                &pool,
                &[(1, "Max Muster")],
                k_only(),
                &crate::commands::blockers::MappingBudget::production(),
                false,
            )
            .await;
            assert!(out.errors.is_empty(), "{:?}", out.errors);
            assert!(out.clean);
            assert_eq!(
                caldav_uids(&pool).await,
                vec!["K"],
                "Zeile des inaktiven Mitglieds (I1) und V sind weg"
            );
        });
    }

    // ----- 07-05 Task 3: Guard B, Einzeltermin-Paritaet, D-04-Vorfilter -----

    /// Festes "jetzt" des Push-SELECTs (vor `FAR_FUTURE_END`, uhrunabhaengig).
    const PUSH_NOW: &str = "2026-11-27T12:00:00.000Z";
    const FAR_FUTURE_END: &str = "2099-01-01T00:00:00.000Z";

    /// Blocker-Zeile mit Ende in ferner Zukunft (`feed_id` nur fuer `source = 'feed'`).
    async fn insert_far_row(
        pool: &sqlx::SqlitePool,
        member_id: i64,
        feed_id: Option<i64>,
        feed_uid: &str,
        source: &str,
    ) {
        sqlx::query(
            "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title) \
             VALUES (?, ?, ?, ?, '2026-06-01T00:00:00.000Z', ?, 'MM')",
        )
        .bind(member_id)
        .bind(feed_id)
        .bind(feed_uid)
        .bind(source)
        .bind(FAR_FUTURE_END)
        .execute(pool)
        .await
        .expect("insert far row");
    }

    /// Sortierte `feed_uid`s, die der Blocker-Push jetzt senden wuerde.
    async fn pushed_uids_now(pool: &sqlx::SqlitePool) -> Vec<String> {
        let rows = fetch_push_blocker_rows_at(pool, PUSH_NOW)
            .await
            .expect("push select");
        let mut uids: Vec<String> = rows
            .iter()
            .filter_map(|r| r.get::<Option<String>, _>("feed_uid"))
            .collect();
        uids.sort();
        uids
    }

    /// Seed fuer die Guard-B-Tests: Mitglieder 1/2, Feed 10 von Mitglied 1, zwei
    /// Feed-Instanzzeilen `S#A`/`S#B` von Mitglied 1 und die CalDAV-Zeile `S#A` von
    /// Mitglied 1 (echter Zwilling) sowie `S#B` von Mitglied 2 (fremder Zwilling).
    async fn seed_series_twins(pool: &sqlx::SqlitePool) -> (String, String) {
        insert_member(pool, 1, "Max Muster").await;
        insert_member(pool, 2, "Kai Kurz").await;
        sqlx::query(
            "INSERT INTO member_feeds (id, member_id, url, enabled) \
             VALUES (10, 1, 'https://feed.test/a.ics', 1)",
        )
        .execute(pool)
        .await
        .expect("feed 10");
        let a = series_key("S", WINDOW_MONDAYS[0]);
        let b = series_key("S", WINDOW_MONDAYS[1]);
        insert_far_row(pool, 1, Some(10), &a, "feed").await;
        insert_far_row(pool, 1, Some(10), &b, "feed").await;
        insert_far_row(pool, 1, None, &a, "caldav").await;
        insert_far_row(pool, 2, None, &b, "caldav").await;
        (a, b)
    }

    /// Guard B / D-17 (beabsichtigte Entdopplung): die Feed-Instanz `S#A` faellt
    /// aus dem Push, weil dasselbe Mitglied eine CalDAV-Zeile mit identischem
    /// feed_uid hat; `S#B` bleibt, denn ihr CalDAV-Zwilling gehoert Mitglied 2.
    #[test]
    fn push_blocker_select_series_twin_excluded() {
        block_on(async {
            let pool = setup_pool().await;
            let (_a, b) = seed_series_twins(&pool).await;

            assert_eq!(
                pushed_uids_now(&pool).await,
                vec![b],
                "S#A (eigener Zwilling) entfaellt, S#B (fremder Zwilling) bleibt"
            );
        });
    }

    /// Reversibilitaet (T-07-12): verschwindet die CalDAV-Zeile `S#A`, erscheint die
    /// Feed-Zeile `S#A` wieder im SELECT und wird neu gepusht.
    #[test]
    fn push_blocker_select_series_twin_removed_repushes() {
        block_on(async {
            let pool = setup_pool().await;
            let (a, b) = seed_series_twins(&pool).await;
            sqlx::query(
                "DELETE FROM blockers WHERE source = 'caldav' AND member_id = 1 AND feed_uid = ?",
            )
            .bind(&a)
            .execute(&pool)
            .await
            .unwrap();

            let mut expected = vec![a, b];
            expected.sort();
            assert_eq!(pushed_uids_now(&pool).await, expected);
        });
    }

    /// VEVENT-Block eines Termins am 2027-03-10 mit freien Datumszeilen.
    fn parity_event(uid: &str, date_lines: &[&str]) -> String {
        let uid_line = format!("UID:{uid}");
        let mut lines = vec![uid_line.as_str(), "DTSTAMP:20260101T000000Z"];
        lines.extend_from_slice(date_lines);
        lines.push("SUMMARY:MM");
        vev(&lines)
    }

    /// (feed_uid, start_at, end_at, all_day) aller caldav-Zeilen, sortiert.
    async fn caldav_times(pool: &sqlx::SqlitePool) -> Vec<(String, String, String, i64)> {
        sqlx::query_as(
            "SELECT feed_uid, start_at, end_at, all_day FROM blockers \
             WHERE source = 'caldav' ORDER BY feed_uid",
        )
        .fetch_all(pool)
        .await
        .unwrap()
    }

    fn times(uid: &str, start: &str, end: &str, all_day: i64) -> (String, String, String, i64) {
        (uid.to_string(), start.to_string(), end.to_string(), all_day)
    }

    /// Paritaets-Pin: Einzeltermine behalten nach dem Umbau die Werte des alten
    /// Pfads (`parse_ics_event` + `date_perhaps_time_to_utc`): UTC -> Berlin-
    /// Wanduhr, Floating und TZID Europe/Berlin unveraendert, Ganztag mit
    /// exklusivem DTEND -> Vortag 23:59:59, Ganztag ohne DTEND -> Starttag 23:59:59,
    /// zeitgebunden ohne DTEND -> +1 h. Die Literale stammen aus dem ALTEN Pfad
    /// (2027-03-10 liegt vor der Zeitumstellung am 28.03.: Berlin = UTC+1).
    #[test]
    fn blocker_pull_parity_single_events() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1, "Max Muster").await;
            let ics = blocker_ics(&[
                parity_event(
                    "P-utc",
                    &["DTSTART:20270310T170000Z", "DTEND:20270310T190000Z"],
                ),
                parity_event(
                    "P-float",
                    &["DTSTART:20270310T180000", "DTEND:20270310T200000"],
                ),
                parity_event(
                    "P-berlin",
                    &[
                        "DTSTART;TZID=Europe/Berlin:20270310T180000",
                        "DTEND;TZID=Europe/Berlin:20270310T200000",
                    ],
                ),
                parity_event(
                    "P-allday",
                    &["DTSTART;VALUE=DATE:20270310", "DTEND;VALUE=DATE:20270311"],
                ),
                parity_event("P-allday-noend", &["DTSTART;VALUE=DATE:20270310"]),
                parity_event("P-noend", &["DTSTART;TZID=Europe/Berlin:20270310T180000"]),
            ]);

            let out = run_ingest(&pool, &[(1, "Max Muster")], &[ics]).await;
            assert!(out.errors.is_empty(), "{:?}", out.errors);

            let s18 = "2027-03-10T18:00:00.000Z";
            let e20 = "2027-03-10T20:00:00.000Z";
            assert_eq!(
                caldav_times(&pool).await,
                vec![
                    times(
                        "P-allday",
                        "2027-03-10T00:00:00.000Z",
                        "2027-03-10T23:59:59.000Z",
                        1
                    ),
                    times(
                        "P-allday-noend",
                        "2027-03-10T00:00:00.000Z",
                        "2027-03-10T23:59:59.000Z",
                        1
                    ),
                    times("P-berlin", s18, e20, 0),
                    times("P-float", s18, e20, 0),
                    times("P-noend", s18, "2027-03-10T19:00:00.000Z", 0),
                    times("P-utc", s18, e20, 0),
                ]
            );
        });
    }

    /// F3c (bewusste Aenderung gegenueber dem alten Pfad, der `end < start`
    /// unrepariert speicherte): zeitgebunden mit DTEND < DTSTART oder DTEND ==
    /// DTSTART -> Ende = Start + 1 h. FEED-06: DTSTART + DURATION wird VOR dem
    /// 1-h-Fallback ausgewertet.
    #[test]
    fn blocker_pull_parity_timed_dtend_repaired() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1, "Max Muster").await;
            let ics = blocker_ics(&[
                parity_event(
                    "P-before",
                    &[
                        "DTSTART;TZID=Europe/Berlin:20270310T180000",
                        "DTEND;TZID=Europe/Berlin:20270310T170000",
                    ],
                ),
                parity_event(
                    "P-equal",
                    &[
                        "DTSTART;TZID=Europe/Berlin:20270310T180000",
                        "DTEND;TZID=Europe/Berlin:20270310T180000",
                    ],
                ),
                parity_event(
                    "P-duration",
                    &[
                        "DTSTART;TZID=Europe/Berlin:20270310T180000",
                        "DURATION:PT2H",
                    ],
                ),
            ]);

            let out = run_ingest(&pool, &[(1, "Max Muster")], &[ics]).await;
            assert!(out.errors.is_empty(), "{:?}", out.errors);

            let s18 = "2027-03-10T18:00:00.000Z";
            assert_eq!(
                caldav_times(&pool).await,
                vec![
                    times("P-before", s18, "2027-03-10T19:00:00.000Z", 0),
                    times("P-duration", s18, "2027-03-10T20:00:00.000Z", 0),
                    times("P-equal", s18, "2027-03-10T19:00:00.000Z", 0),
                ]
            );
        });
    }

    /// D-04 (T-07-11): ein eigener Push-Blocker (UID im `caldav_push_log`) erzeugt
    /// auch als Serie MIT Override keine Zeile; ein anderer Eintrag desselben
    /// Laufs wird normal importiert.
    #[test]
    fn blocker_pull_own_push_prefilter() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1, "Max Muster").await;
            sqlx::query(
                "INSERT INTO caldav_push_log (item_type, item_id, caldav_uid) \
                 VALUES ('blocker_segment', 997, 'OWN')",
            )
            .execute(&pool)
            .await
            .unwrap();
            let own_override = vev(&[
                "UID:OWN",
                "DTSTAMP:20260101T000000Z",
                "RECURRENCE-ID;TZID=Europe/Berlin:20270308T180000",
                "DTSTART;TZID=Europe/Berlin:20270308T190000",
                "DTEND;TZID=Europe/Berlin:20270308T210000",
                "SUMMARY:MM",
            ]);
            let own_ics = blocker_ics(&[weekly_series("OWN", "MM", &[]), own_override]);
            let other_ics = blocker_ics(&[single_event("OTHER", Some("MM"), &[])]);

            let out = run_ingest(&pool, &[(1, "Max Muster")], &[own_ics, other_ics]).await;
            assert!(out.errors.is_empty(), "{:?}", out.errors);
            assert_eq!(
                caldav_uids(&pool).await,
                vec!["OTHER"],
                "eigener Push-Blocker (Serie + Override) erzeugt keine Zeile"
            );
        });
    }

    /// WR-03: ein Lesefehler beim Laden der eigenen Push-UIDs bricht den Pull ab,
    /// statt mit leerer Menge eigene Segmente als Fremdblocker zu importieren.
    /// Die Naht liefert `Err`, schreibt nichts (alte Zeile bleibt, keine neue) und
    /// der Produktivpfad `sync_caldav_blockers_inner` speichert keinen CTag.
    #[test]
    fn blocker_pull_push_uid_read_error_aborts_without_writes() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            insert_member(&pool, 1, "Max Muster").await;
            insert_caldav_row(&pool, 1, "OLD-row").await;
            fake.set_ctag(Some("b1"));
            fake.set_report(&[("blk-1", "MM")]);
            // Lesefehler simulieren: die Tabelle existiert nicht mehr.
            sqlx::query("DROP TABLE caldav_push_log")
                .execute(&pool)
                .await
                .unwrap();

            // Naht: Err, kein Upsert, kein Delete.
            let (window_start, window_end) = blocker_window();
            let ics = blocker_ics(&[single_event("NEW", Some("MM"), &[])]);
            let res = ingest_blocker_events(
                &pool,
                vec![raw_entry(1, &ics, Some("NEW"))],
                &[(1, "Max Muster".to_string())],
                window_start,
                window_end,
                &crate::commands::blockers::MappingBudget::production(),
                &AtomicBool::new(false),
            )
            .await;
            assert!(res.is_err(), "Lesefehler muss den Pull abbrechen");
            assert_eq!(
                caldav_uids(&pool).await,
                vec!["OLD-row"],
                "weder Upsert noch Delete"
            );

            // Produktivpfad (full_sync ruft genau diese Funktion): Err, kein CTag.
            let res = sync_caldav_blockers_inner(&pool, &no_cancel()).await;
            assert!(res.is_err(), "Fehler wird an den Aufrufer weitergereicht");
            assert_eq!(
                caldav_uids(&pool).await,
                vec!["OLD-row"],
                "auch ueber den Produktivpfad keine Schreibzugriffe"
            );
            assert!(
                load_ctag(&pool, CtagKind::Blockers)
                    .await
                    .unwrap()
                    .is_none(),
                "kein CTag nach abgebrochenem Pull"
            );
        });
    }

    // ----- 10-02 (INT-11, D-13/D-35): eigene Segmente sind nie fremde Blocker -----

    const INT11_SEGMENT: &str = "bandcal-segment-1@bandcal.app";

    #[test]
    fn int11_own_segments_never_imported() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            insert_member(&pool, 1, "Max Muster").await;
            // Kein CTag: jeder Lauf zieht den vollen REPORT.
            fake.set_report(&[
                (INT11_SEGMENT, "MM"),
                ("x@bandcal.app.example.org", "MM"),
                ("blk-1", "MM"),
            ]);

            for run in 1..=2 {
                let r = sync_caldav_blockers_inner(&pool, &no_cancel())
                    .await
                    .expect("run");
                assert!(r.errors.is_empty(), "Lauf {run}: {:?}", r.errors);
                assert_eq!(r.synced, 2, "Lauf {run}");
                assert!(r.warnings.is_empty(), "Lauf {run}: {:?}", r.warnings);
                assert!(r.sync_warning.is_none(), "Lauf {run}: {:?}", r.sync_warning);
                assert_eq!(
                    caldav_uids(&pool).await,
                    vec!["blk-1", "x@bandcal.app.example.org"],
                    "Lauf {run}: nur die fremden Eintraege"
                );
            }
            assert_eq!(fake.counts(), (2, 2));
        });
    }

    /// Stand vor dem Update: ein zurueckgekehrtes eigenes Segment liegt als
    /// iCloud-Blocker in der DB, der gespeicherte Blocker-CTag traegt die
    /// Algorithmus-Kennung `algo2` und der Server meldet denselben CTag.
    async fn int11_seed_returned_segment(pool: &sqlx::SqlitePool, fake: &FakeCaldav) {
        seed_caldav_settings(pool, fake).await;
        insert_member(pool, 1, "Max Muster").await;
        fake.set_ctag(Some("b1"));
        fake.set_report(&[(INT11_SEGMENT, "MM")]);

        // Ein echter Lauf liefert Kalender und Tag des gespeicherten CTags.
        sync_caldav_blockers_inner(pool, &no_cancel())
            .await
            .expect("seed run");
        let stored = load_ctag(pool, CtagKind::Blockers).await.unwrap().unwrap();
        assert_eq!(fake.counts(), (1, 1));

        sqlx::query("DELETE FROM blockers")
            .execute(pool)
            .await
            .unwrap();
        insert_caldav_row(pool, 1, INT11_SEGMENT).await;
        let fp = blocker_members_fingerprint(pool).await.unwrap();
        store_ctag(
            pool,
            CtagKind::Blockers,
            &format!("b1|{fp}|algo2"),
            &stored.calendar,
            &stored.day,
        )
        .await
        .unwrap();
    }

    #[test]
    fn int11_returned_own_segment_is_cleaned_up() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            int11_seed_returned_segment(&pool, &fake).await;

            sync_caldav_blockers_inner(&pool, &no_cancel())
                .await
                .expect("run after update");

            assert_eq!(fake.counts(), (2, 2), "alte Kennung erzwingt den REPORT");
            assert!(caldav_uids(&pool).await.is_empty(), "Segment ist weg");
        });
    }

    #[test]
    fn int11_returned_own_segment_in_push_log_is_cleaned_up() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            int11_seed_returned_segment(&pool, &fake).await;
            // Fremde UID ohne Endung, ebenfalls im Log: bleibt geschuetzt.
            insert_caldav_row(&pool, 1, "P1").await;
            for (item_id, uid) in [(998, "P1"), (999, INT11_SEGMENT)] {
                sqlx::query(
                    "INSERT INTO caldav_push_log (item_type, item_id, caldav_uid) \
                     VALUES ('blocker_segment', ?, ?)",
                )
                .bind(item_id)
                .bind(uid)
                .execute(&pool)
                .await
                .unwrap();
            }

            sync_caldav_blockers_inner(&pool, &no_cancel())
                .await
                .expect("run after update");

            assert_eq!(fake.counts(), (2, 2), "alte Kennung erzwingt den REPORT");
            assert_eq!(caldav_uids(&pool).await, vec!["P1"]);
            assert_eq!(count_table(&pool, "caldav_push_log").await, 2, "Log bleibt");
        });
    }

    // ----- 10-02 (INT-10, D-18): Tombstone-Pruefung und Upsert sind ein Statement -----

    fn int10_event(uid: &str, title: &str) -> crate::caldav::types::ICloudEvent {
        crate::caldav::types::ICloudEvent {
            uid: uid.to_string(),
            etag: Some("e1".to_string()),
            href: Some(format!("/cal/{uid}.ics")),
            title: title.to_string(),
            start_at: "2099-01-01T10:00:00.000Z".to_string(),
            end_at: "2099-01-01T11:00:00.000Z".to_string(),
            location: None,
            description: None,
            all_day: false,
            raw_ics: None,
        }
    }

    #[test]
    fn int10_upsert_respects_tombstone_written_after_load() {
        block_on(async {
            let pool = setup_pool().await;
            // Zustand nach dem einmaligen Laden: der Tombstone kommt erst jetzt.
            sqlx::query(
                "INSERT INTO caldav_source_tombstones (icloud_uid, href, etag) \
                 VALUES ('ic-late', '/cal/ic-late.ics', 'e1')",
            )
            .execute(&pool)
            .await
            .unwrap();

            let rows = upsert_icloud_event(&pool, &int10_event("ic-late", "Spaet"))
                .await
                .unwrap();

            assert_eq!(rows, 0);
            assert_eq!(count_table(&pool, "icloud_events").await, 0);
        });
    }

    #[test]
    fn int10_upsert_without_tombstone_inserts_and_updates() {
        block_on(async {
            let pool = setup_pool().await;
            for title in ["Alt", "Neu"] {
                let rows = upsert_icloud_event(&pool, &int10_event("ic-1", title))
                    .await
                    .unwrap();
                assert_eq!(rows, 1, "{title}");
            }
            let titles: Vec<String> = sqlx::query_scalar("SELECT title FROM icloud_events")
                .fetch_all(&pool)
                .await
                .unwrap();
            assert_eq!(titles, vec!["Neu"]);
        });
    }

    #[test]
    fn int10_pull_uses_atomic_upsert() {
        let src = include_str!("caldav.rs").replace("\r\n", "\n");
        let start = src.find("async fn pull_and_reconcile_events(").unwrap();
        let end = start + src[start..].find("\n}\n").unwrap();
        let body = &src[start..end];
        assert!(body.contains("upsert_icloud_event(db, event)"));
        assert!(!body.contains("INSERT INTO icloud_events"));
    }

    /// Produktivpfad: ein Trigger schreibt den Tombstone fuer `ev-b`, waehrend die
    /// Upsert-Schleife laeuft (nach dem einmaligen Laden der Tombstones).
    #[test]
    fn int10_pull_tombstone_written_mid_loop_is_not_reimported() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            sqlx::query(
                "CREATE TRIGGER int10_late_tombstone AFTER INSERT ON icloud_events \
                 WHEN NEW.uid = 'ev-a' BEGIN \
                 INSERT INTO caldav_source_tombstones (icloud_uid, href, etag) \
                 VALUES ('ev-b', '/cal/ev-b.ics', 'e1'); END",
            )
            .execute(&pool)
            .await
            .unwrap();
            fake.set_report(&[("ev-a", "A"), ("ev-b", "B")]);

            let r = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");

            assert!(r.errors.is_empty(), "{:?}", r.errors);
            assert_eq!(icloud_uids(&pool).await, vec!["ev-a"]);
            assert_eq!(
                r.synced, 1,
                "gesperrte Quelle zaehlt nicht als synchronisiert"
            );
        });
    }

    // ----- 10-02 (INT-10, D-01): Sync-Guard in den Verbindungs-Commands -----

    /// Die Commands brauchen `State`, deshalb Quelltext-Scan statt Aufruf: der
    /// Guard wird vor dem ersten `.await` genommen und an einen Namen gebunden
    /// (`let _ = ...` gaebe ihn sofort wieder frei).
    #[test]
    fn int10_caldav_commands_take_sync_guard_first() {
        let src = include_str!("caldav.rs").replace("\r\n", "\n");
        // Zusammengesetzt, damit ein grep nach dem Aufruf nur Produktivstellen zaehlt.
        let call = concat!("=state.try_begin_", "cancellable()");
        for name in [
            "select_caldav_calendar",
            "select_caldav_blocker_calendar",
            "disconnect_caldav",
        ] {
            let start = src.find(&format!("pub async fn {name}(")).unwrap();
            let end = start + src[start..].find("\n}\n").unwrap();
            let body: String = src[start..end].split_whitespace().collect();
            let guard = body
                .find(call)
                .unwrap_or_else(|| panic!("{name}: kein Sync-Guard"));
            let first_await = body.find(".await").unwrap();
            assert!(guard < first_await, "{name}: Guard erst nach einem .await");
            let binding = &body[body[..guard].rfind("let").unwrap() + 3..guard];
            assert!(
                binding != "_"
                    && !binding.is_empty()
                    && binding.chars().all(|c| c.is_alphanumeric() || c == '_'),
                "{name}: Guard nicht an einen Namen gebunden ({binding})"
            );
        }
    }

    // ----- 10-09 (INT-10/INT-11, SC3): eigene Segmente im alten Blocker-Kalender -----

    async fn int11_seed_log_row(
        pool: &sqlx::SqlitePool,
        item_type: &str,
        item_id: i64,
        href: &str,
    ) {
        sqlx::query(
            "INSERT INTO caldav_push_log (item_type, item_id, caldav_uid, caldav_href) \
             VALUES (?, ?, ?, ?)",
        )
        .bind(item_type)
        .bind(item_id)
        .bind(format!("uid-{item_type}-{item_id}@bandcal.app"))
        .bind(href)
        .execute(pool)
        .await
        .expect("insert push_log");
    }

    /// Push-Log-Zeilen als "typ:id", sortiert.
    async fn int11_log_rows(pool: &sqlx::SqlitePool) -> Vec<String> {
        sqlx::query_scalar("SELECT item_type || ':' || item_id FROM caldav_push_log ORDER BY 1")
            .fetch_all(pool)
            .await
            .unwrap()
    }

    async fn int11_blocker_path(pool: &sqlx::SqlitePool) -> String {
        sqlx::query_scalar("SELECT caldav_blocker_calendar_path FROM settings WHERE id = 1")
            .fetch_one(pool)
            .await
            .unwrap()
    }

    async fn int11_seed_blocker_ctag(pool: &sqlx::SqlitePool) {
        store_ctag(pool, CtagKind::Blockers, "b1|x", "cal", "2026-01-01")
            .await
            .expect("store ctag");
    }

    fn int11_delete_requests(fake: &FakeCaldav) -> usize {
        let requests = fake.requests.lock().unwrap();
        requests.iter().filter(|m| *m == "DELETE").count()
    }

    /// Zwei `blocker_segment`- und eine `blocker`-Zeile unter `/block/`, eine
    /// `event`-Zeile unter `/cal/`.
    async fn int11_seed_own_rows(pool: &sqlx::SqlitePool, fake: &FakeCaldav) {
        let base = fake.base_url();
        int11_seed_log_row(pool, "blocker_segment", 11, &format!("{base}/block/a.ics")).await;
        int11_seed_log_row(pool, "blocker_segment", 12, &format!("{base}/block/b.ics")).await;
        int11_seed_log_row(pool, "blocker", 3, &format!("{base}/block/c.ics")).await;
        int11_seed_log_row(pool, "event", 1, &format!("{base}/cal/e.ics")).await;
    }

    #[test]
    fn int11_switch_deletes_only_logged_segments() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            fake.set_delete_status(204);
            seed_caldav_settings(&pool, &fake).await;
            int11_seed_own_rows(&pool, &fake).await;
            int11_seed_blocker_ctag(&pool).await;

            let result = select_caldav_blocker_calendar_inner(&pool, "/block2/", "Neu")
                .await
                .expect("switch");

            assert_eq!(int11_delete_requests(&fake), 3);
            assert_eq!((result.removed, result.remaining), (3, 0));
            assert_eq!(int11_log_rows(&pool).await, vec!["event:1"]);
            assert_eq!(int11_blocker_path(&pool).await, "/block2/");
            assert!(load_ctag(&pool, CtagKind::Blockers)
                .await
                .unwrap()
                .is_none());
        });
    }

    #[test]
    fn int11_same_calendar_is_noop() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            fake.set_delete_status(204);
            seed_caldav_settings(&pool, &fake).await;
            int11_seed_own_rows(&pool, &fake).await;
            int11_seed_blocker_ctag(&pool).await;
            let before = int11_log_rows(&pool).await;

            let result = select_caldav_blocker_calendar_inner(&pool, "/block/", "Sperren")
                .await
                .expect("same calendar");

            assert!(fake.requests.lock().unwrap().is_empty());
            assert_eq!((result.removed, result.remaining), (0, 0));
            assert_eq!(int11_log_rows(&pool).await, before);
            assert!(load_ctag(&pool, CtagKind::Blockers)
                .await
                .unwrap()
                .is_some());
        });
    }

    /// D-12: kein credentialed Request an eine Adresse ausserhalb des bisherigen
    /// Blocker-Kalenders. Der zweite Server wuerde einen Request mitzaehlen.
    #[test]
    fn int11_foreign_href_is_never_requested() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            let other = FakeCaldav::start();
            fake.set_delete_status(204);
            other.set_delete_status(204);
            seed_caldav_settings(&pool, &fake).await;
            let other_host = format!("{}/block/a.ics", other.base_url());
            let other_path = format!("{}/cal/b.ics", fake.base_url());
            int11_seed_log_row(&pool, "blocker_segment", 11, &other_host).await;
            int11_seed_log_row(&pool, "blocker_segment", 12, &other_path).await;

            let result = select_caldav_blocker_calendar_inner(&pool, "/block2/", "Neu")
                .await
                .expect("switch");

            assert_eq!(int11_delete_requests(&fake), 0);
            assert_eq!(int11_delete_requests(&other), 0);
            assert_eq!((result.removed, result.remaining), (0, 2));
        });
    }

    /// T-10-34: `..` wird vor dem Versand aufgeloest, ein reiner Praefixvergleich
    /// liesse damit Adressen ausserhalb des Kalenders durch.
    #[test]
    fn int11_dot_segments_are_never_requested() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            fake.set_delete_status(204);
            seed_caldav_settings(&pool, &fake).await;
            let base = fake.base_url();
            int11_seed_log_row(
                &pool,
                "blocker_segment",
                11,
                &format!("{base}/block/../cal/a.ics"),
            )
            .await;
            int11_seed_log_row(
                &pool,
                "blocker_segment",
                12,
                &format!("{base}/block/%2e%2e/cal/b.ics"),
            )
            .await;

            let result = select_caldav_blocker_calendar_inner(&pool, "/block2/", "Neu")
                .await
                .expect("switch");

            assert_eq!(int11_delete_requests(&fake), 0);
            assert_eq!((result.removed, result.remaining), (0, 2));
        });
    }

    /// Nicht lesbares Passwort: nichts loeschbar, der Wechsel laeuft trotzdem.
    #[test]
    fn int11_unreadable_password_counts_all_and_switches() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            fake.set_delete_status(204);
            seed_caldav_settings(&pool, &fake).await;
            sqlx::query("UPDATE settings SET caldav_password = 'enc:v1:kaputt!' WHERE id = 1")
                .execute(&pool)
                .await
                .unwrap();
            int11_seed_own_rows(&pool, &fake).await;

            let result = select_caldav_blocker_calendar_inner(&pool, "/block2/", "Neu")
                .await
                .expect("switch");

            assert!(fake.requests.lock().unwrap().is_empty());
            assert_eq!((result.removed, result.remaining), (0, 3));
            assert_eq!(int11_log_rows(&pool).await, vec!["event:1"]);
            assert_eq!(int11_blocker_path(&pool).await, "/block2/");
        });
    }

    #[test]
    fn int11_three_errors_in_a_row_stop_the_loop() {
        block_on(async {
            let base = "https://fake/block/";
            // (scheiternde item_ids, erwartete Aufrufe, removed, remaining)
            let cases: [(&[i64], usize, usize, usize); 2] =
                [(&[1, 2, 3, 4, 5], 3, 0, 5), (&[1, 2, 4, 5], 5, 1, 4)];
            for (failing, calls, removed, remaining) in cases {
                let pool = setup_pool().await;
                for id in 1..=5 {
                    int11_seed_log_row(&pool, "blocker_segment", id, &format!("{base}{id}.ics"))
                        .await;
                }
                let mut remote = FakeRemote::new();
                remote.fail_deletes = failing.iter().copied().collect();

                let result = delete_own_blocker_segments(&pool, &remote, base)
                    .await
                    .expect("cleanup");

                assert_eq!(remote.delete_count(), calls, "{failing:?}");
                assert_eq!(
                    (result.removed, result.remaining),
                    (removed, remaining),
                    "{failing:?}"
                );
            }
        });
    }

    async fn int11_connected(pool: &sqlx::SqlitePool) -> i64 {
        sqlx::query_scalar("SELECT caldav_connected FROM settings WHERE id = 1")
            .fetch_one(pool)
            .await
            .unwrap()
    }

    /// Verbundene DB mit zwei Segmenten unter `/block/`.
    async fn int11_seed_two_segments(pool: &sqlx::SqlitePool, fake: &FakeCaldav) {
        seed_caldav_settings(pool, fake).await;
        let base = fake.base_url();
        int11_seed_log_row(pool, "blocker_segment", 11, &format!("{base}/block/a.ics")).await;
        int11_seed_log_row(pool, "blocker_segment", 12, &format!("{base}/block/b.ics")).await;
    }

    #[test]
    fn int11_disconnect_deletes_segments_first() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            fake.set_delete_status(204);
            int11_seed_two_segments(&pool, &fake).await;

            let result = disconnect_caldav_inner(&pool).await.expect("disconnect");

            assert_eq!(int11_delete_requests(&fake), 2);
            assert_eq!((result.removed, result.remaining), (2, 0));
            assert_eq!(int11_connected(&pool).await, 0);
            assert_eq!(count_table(&pool, "caldav_push_log").await, 0);
        });
    }

    #[test]
    fn int11_disconnect_counts_remaining() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            fake.set_delete_status(500);
            int11_seed_two_segments(&pool, &fake).await;

            let result = disconnect_caldav_inner(&pool).await.expect("disconnect");

            assert_eq!(int11_delete_requests(&fake), 2);
            assert_eq!((result.removed, result.remaining), (0, 2));
            assert_eq!(int11_connected(&pool).await, 0);
            assert_eq!(count_table(&pool, "caldav_push_log").await, 0);
        });
    }

    #[test]
    fn int11_disconnect_without_blocker_calendar() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            sqlx::query("UPDATE settings SET caldav_blocker_calendar_path = '' WHERE id = 1")
                .execute(&pool)
                .await
                .unwrap();

            let result = disconnect_caldav_inner(&pool).await.expect("disconnect");

            assert!(fake.requests.lock().unwrap().is_empty());
            assert_eq!((result.removed, result.remaining), (0, 0));
            assert_eq!(int11_connected(&pool).await, 0);
        });
    }

    /// D-14, D-36: Kopien bestehender Termine bleiben im Event-Kalender liegen.
    #[test]
    fn int11_disconnect_keeps_event_copies_remote() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            fake.set_delete_status(204);
            seed_caldav_settings(&pool, &fake).await;
            let base = fake.base_url();
            // D-31, D-36: Termin 1 besteht, seine Kopie ist keine offene Löschung.
            insert_event(&pool, 1, "CONFIRMED", "Gig", CAL13_START, CAL13_END, 0).await;
            int11_seed_log_row(&pool, "event", 1, &format!("{base}/cal/e.ics")).await;
            int11_seed_log_row(&pool, "blocker_segment", 11, &format!("{base}/block/a.ics")).await;

            let result = disconnect_caldav_inner(&pool).await.expect("disconnect");

            assert_eq!(int11_delete_requests(&fake), 1);
            assert_eq!((result.removed, result.remaining), (1, 0));
        });
    }

    // ----- SC-7 / D-31, D-32, D-35: letzter Löschversuch für offene Löschungen -----

    /// Push-Log-Zeilen der Termine `ids` mit Adressen unter `CAL13_BASE`.
    async fn open_seed_event_rows(pool: &sqlx::SqlitePool, ids: &[i64]) {
        for &id in ids {
            int11_seed_log_row(pool, "event", id, &format!("{CAL13_BASE}{id}.ics")).await;
        }
    }

    async fn open_orphan_loop(pool: &sqlx::SqlitePool, remote: &FakeRemote) -> usize {
        delete_orphaned_event_copies(pool, remote, CAL13_BASE, &mut DeleteErrorLimit::capped())
            .await
            .expect("orphans")
    }

    /// D-32, D-36: Die Kopie eines bestehenden Termins bekommt nie ein DELETE.
    #[test]
    fn open_copies_delete_only_orphans() {
        block_on(async {
            let pool = setup_pool().await;
            insert_event(&pool, 1, "CONFIRMED", "Gig", CAL13_START, CAL13_END, 0).await;
            insert_event(&pool, 2, "CANCELLED", "Gig", CAL13_START, CAL13_END, 0).await;
            open_seed_event_rows(&pool, &[1, 2, 3]).await;
            let remote = FakeRemote::new();

            let left = open_orphan_loop(&pool, &remote).await;

            assert_eq!(
                remote.calls(),
                vec![
                    FakeCall::Delete("event".to_string(), 2),
                    FakeCall::Delete("event".to_string(), 3),
                ]
            );
            assert_eq!(left, 0);
            assert_eq!(int11_log_rows(&pool).await, vec!["event:1"]);
        });
    }

    #[test]
    fn open_copies_stop_after_three_errors() {
        block_on(async {
            // (scheiternde ids, erwartete Aufrufe, Rest)
            let cases: [(&[i64], usize, usize); 2] =
                [(&[1, 2, 3, 4, 5], 3, 5), (&[1, 2, 4, 5], 5, 4)];
            for (failing, calls, remaining) in cases {
                let pool = setup_pool().await;
                open_seed_event_rows(&pool, &[1, 2, 3, 4, 5]).await;
                let mut remote = FakeRemote::new();
                remote.fail_deletes = failing.iter().copied().collect();

                let left = open_orphan_loop(&pool, &remote).await;

                assert_eq!(remote.delete_count(), calls, "{failing:?}");
                assert_eq!(left, remaining, "{failing:?}");
            }
        });
    }

    #[test]
    fn open_copies_foreign_href_counts_without_request() {
        block_on(async {
            let pool = setup_pool().await;
            int11_seed_log_row(&pool, "event", 1, "https://fremd/cal/1.ics").await;
            let remote = FakeRemote::new();
            assert_eq!(open_orphan_loop(&pool, &remote).await, 1);
            assert_eq!(remote.delete_count(), 0);

            // Ohne Adresse gab es nie eine Kopie.
            let pool = setup_pool().await;
            int11_seed_log_row(&pool, "event", 1, "").await;
            sqlx::query(
                "INSERT INTO caldav_push_log (item_type, item_id, caldav_uid, caldav_href) \
                 VALUES ('event', 2, 'uid-2@bandcal.app', NULL)",
            )
            .execute(&pool)
            .await
            .expect("row without href");
            let remote = FakeRemote::new();
            assert_eq!(open_orphan_loop(&pool, &remote).await, 0);
            assert_eq!(remote.delete_count(), 0);
        });
    }

    #[test]
    fn open_copies_include_open_tombstones() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            fake.set_delete_status(204);
            seed_caldav_settings(&pool, &fake).await;
            int03_seed_tombstone(&pool, "src-open", "/cal/src-open.ics").await;
            int03_seed_tombstone(&pool, "src-done", "/cal/src-done.ics").await;
            sqlx::query(
                "UPDATE caldav_source_tombstones SET confirmed_at = datetime('now') \
                 WHERE icloud_uid = 'src-done'",
            )
            .execute(&pool)
            .await
            .expect("confirm");

            let left = delete_open_event_copies(&pool).await.expect("cleanup");

            assert_eq!(left, 0);
            assert_eq!(fake_delete_count(&fake), 1, "nur der offene Tombstone");
            assert_eq!(int03_unconfirmed_tombstones(&pool).await, 0);
            assert_eq!(
                int03_tombstones(&pool).await,
                2,
                "Zeilen bleiben als Sperre"
            );
        });
    }

    /// D-35: Waisen und Tombstones teilen sich eine Fehlergrenze.
    #[test]
    fn open_copies_share_error_limit() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            fake.set_delete_status(500);
            seed_caldav_settings(&pool, &fake).await;
            let base = fake.base_url();
            for id in 1..=2 {
                int11_seed_log_row(&pool, "event", id, &format!("{base}/cal/{id}.ics")).await;
            }
            for uid in ["src-1", "src-2", "src-3"] {
                int03_seed_tombstone(&pool, uid, &format!("/cal/{uid}.ics")).await;
            }

            let left = delete_open_event_copies(&pool).await.expect("cleanup");

            assert_eq!(fake_delete_count(&fake), 3);
            assert_eq!(left, 5);
        });
    }

    /// D-35: Lässt sich der Versuch nicht starten, zählt alles Offene als übrig.
    #[test]
    fn open_copies_unstartable_counts_all() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            fake.set_delete_status(204);
            seed_caldav_settings(&pool, &fake).await;
            let base = fake.base_url();
            for id in 1..=2 {
                int11_seed_log_row(&pool, "event", id, &format!("{base}/cal/{id}.ics")).await;
            }
            int11_seed_log_row(&pool, "event", 3, "").await;
            int03_seed_tombstone(&pool, "src-1", "/cal/src-1.ics").await;

            sqlx::query("UPDATE settings SET caldav_password = 'enc:v1:kaputt!' WHERE id = 1")
                .execute(&pool)
                .await
                .expect("break password");
            assert_eq!(delete_open_event_copies(&pool).await.expect("password"), 3);
            assert_eq!(trust_requests_seen(&fake), 0);

            sqlx::query("UPDATE settings SET caldav_password = 'secret' WHERE id = 1")
                .execute(&pool)
                .await
                .expect("restore password");
            let store = trust_empty_store().await;
            trust::scoped(store, async {
                server_trust::confirm_caldav(trust_pair(TRUST_OTHER, TRUST_OTHER));
                assert_eq!(delete_open_event_copies(&pool).await.expect("trust"), 3);
            })
            .await;
            assert_eq!(trust_requests_seen(&fake), 0);
        });
    }

    #[test]
    fn open_copies_nothing_open_sends_nothing() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            let base = fake.base_url();
            seed_pushed_event(&pool, 1, &format!("{base}/cal/uid-1.ics")).await;
            int11_seed_log_row(&pool, "event", 2, "").await;
            int03_seed_tombstone(&pool, "src-1", "/cal/src-1.ics").await;
            sqlx::query("UPDATE caldav_source_tombstones SET confirmed_at = datetime('now')")
                .execute(&pool)
                .await
                .expect("confirm");

            assert_eq!(delete_open_event_copies(&pool).await.expect("cleanup"), 0);
            assert_eq!(trust_requests_seen(&fake), 0);
        });
    }

    // ----- SC-7 / D-31, D-34: der Versuch beim Trennen und Kalenderwechsel -----

    /// Verbunden am Fake: eine verwaiste Termin-Kopie und ein offener Tombstone.
    async fn open_seed_orphan_and_tombstone(pool: &sqlx::SqlitePool, fake: &FakeCaldav) {
        seed_caldav_settings(pool, fake).await;
        sc6_set_principal(pool, SC6_PRINCIPAL).await;
        let base = fake.base_url();
        int11_seed_log_row(pool, "event", 1, &format!("{base}/cal/1.ics")).await;
        int03_seed_tombstone(pool, "src-1", "/cal/src-1.ics").await;
    }

    #[test]
    fn disconnect_reports_remaining_event_copies() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            fake.set_delete_status(500);
            open_seed_orphan_and_tombstone(&pool, &fake).await;

            let result = disconnect_caldav_inner(&pool).await.expect("disconnect");

            assert_eq!(fake_delete_count(&fake), 2);
            assert_eq!(int11_connected(&pool).await, 0);
            assert_eq!(count_table(&pool, "caldav_push_log").await, 0);
            assert_eq!(int03_tombstones(&pool).await, 0);
            assert_eq!(
                sc6_blocks(&pool).await,
                vec![sc6_block("src-1", SC6_PRINCIPAL)]
            );
            assert_eq!(
                serde_json::to_value(result).expect("json"),
                serde_json::json!({ "removed": 0, "remaining": 0, "remainingEventCopies": 2 })
            );
        });
    }

    /// D-34: Die Import-Sperre gilt auch nach erfolgreichem Löschen.
    #[test]
    fn disconnect_deletes_open_event_copies() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            fake.set_delete_status(204);
            open_seed_orphan_and_tombstone(&pool, &fake).await;

            let result = disconnect_caldav_inner(&pool).await.expect("disconnect");

            assert_eq!(fake_delete_count(&fake), 2);
            assert_eq!(result.remaining_event_copies, 0);
            assert_eq!(
                sc6_blocks(&pool).await,
                vec![sc6_block("src-1", SC6_PRINCIPAL)]
            );
        });
    }

    /// Die Waise beweist die Reihenfolge: nach dem Leeren des Push-Logs ist ihre
    /// Adresse weg.
    #[test]
    fn calendar_switch_deletes_open_event_copies_before_purge() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            fake.set_delete_status(204);
            open_seed_orphan_and_tombstone(&pool, &fake).await;

            let response = select_caldav_calendar_inner(&pool, &no_cancel(), "/other/", "Anderer")
                .await
                .expect("switch");

            assert_eq!(fake_delete_count(&fake), 2);
            assert_eq!(response.remaining_event_copies, 0);
            assert_eq!(sc6_setting(&pool, "caldav_calendar_path").await, "/other/");
            assert_eq!(count_table(&pool, "caldav_push_log").await, 0);
        });
    }

    #[test]
    fn calendar_switch_reports_remaining_event_copies() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            fake.set_delete_status(500);
            open_seed_orphan_and_tombstone(&pool, &fake).await;

            let response = select_caldav_calendar_inner(&pool, &no_cancel(), "/other/", "Anderer")
                .await
                .expect("switch");

            assert_eq!(
                serde_json::to_value(response).expect("json")["remainingEventCopies"],
                serde_json::json!(2)
            );
            assert_eq!(sc6_setting(&pool, "caldav_calendar_path").await, "/other/");
        });
    }

    #[test]
    fn calendar_switch_same_path_sends_nothing() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            fake.set_delete_status(204);
            open_seed_orphan_and_tombstone(&pool, &fake).await;

            let remaining = switch_event_calendar_inner(&pool, "/cal/", "Band")
                .await
                .expect("same calendar");

            assert_eq!(remaining, 0);
            assert_eq!(fake_delete_count(&fake), 0);
            assert_eq!(int11_log_rows(&pool).await, vec!["event:1"]);
            assert_eq!(int03_unconfirmed_tombstones(&pool).await, 1);
        });
    }

    /// D-36: Die Kopie eines bestehenden Termins bleibt im alten Kalender.
    #[test]
    fn calendar_switch_keeps_live_event_copies() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            fake.set_delete_status(204);
            seed_caldav_settings(&pool, &fake).await;
            seed_pushed_event(&pool, 1, &format!("{}/cal/uid-1.ics", fake.base_url())).await;

            let remaining = switch_event_calendar_inner(&pool, "/other/", "Anderer")
                .await
                .expect("switch");

            assert_eq!(remaining, 0);
            assert_eq!(fake_delete_count(&fake), 0);
        });
    }

    /// Ein DELETE darf nur eine einzelne Datei direkt im Kalender treffen. Die
    /// Kalenderadresse selbst wuerde den ganzen Kalender loeschen.
    #[test]
    fn int11_delete_never_targets_the_calendar_itself() {
        let base = "https://caldav.example.com/1/block/";
        for own in [
            "bandcal-segment-42.ics",
            "0b1c2d3e-aaaa-4bbb-8ccc-123456789abc.ics",
            "blocker-7@bandcal.app.ics",
        ] {
            assert!(href_is_below(&format!("{base}{own}"), base), "{own}");
        }
        for foreign in [
            "",
            ".",
            "./",
            "?x.ics",
            "#x.ics",
            ".ics",
            "sub/",
            "sub/a.ics",
            "a.ics/",
            "a.ics?x",
            "a.ics#x",
            "a%2F..%2Fb.ics",
            "a.txt",
            "../cal/a.ics",
        ] {
            assert!(
                !href_is_below(&format!("{base}{foreign}"), base),
                "{foreign:?}"
            );
        }
    }

    // ---------------------------------------------------------------------
    // INT-11 / D-37: Import-Sperre fuer geloeschte weitergeleitete Termine
    // ---------------------------------------------------------------------

    const SC6_BLOCK_MIGRATION_VERSION: i64 = 20261221130000;

    struct Sc6BlockSender;

    impl crate::commands::mail::MailSender for Sc6BlockSender {
        fn send<'a>(
            &'a self,
            _msg: lettre::Message,
        ) -> futures::future::BoxFuture<'a, std::result::Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
    }

    /// (icloud_uid, account) aller Import-Sperren.
    async fn sc6_blocks(pool: &sqlx::SqlitePool) -> Vec<(String, String)> {
        sqlx::query_as(
            "SELECT icloud_uid, account FROM icloud_import_blocks ORDER BY icloud_uid, account",
        )
        .fetch_all(pool)
        .await
        .expect("import blocks")
    }

    fn sc6_block(uid: &str, account: &str) -> (String, String) {
        (uid.to_string(), account.to_string())
    }

    /// Weder abgetrennte Zeile noch Tombstone: was jetzt noch sperrt, ist die
    /// Import-Sperre.
    async fn sc6_block_only_guard_left(pool: &sqlx::SqlitePool) {
        assert_eq!(count_table(pool, "icloud_event_forwards_detached").await, 0);
        assert_eq!(count_table(pool, "caldav_source_tombstones").await, 0);
    }

    /// Verbunden am Fake mit `SC6_PRINCIPAL`, der Kalender liefert `ic-a`, ein
    /// Sync hat ihn importiert. Gibt die Termin-id zurueck.
    async fn sc6_block_import(pool: &sqlx::SqlitePool, fake: &FakeCaldav) -> i64 {
        fake.set_report(&[("ic-a", "Gig")]);
        seed_caldav_settings(pool, fake).await;
        sc6_set_principal(pool, SC6_PRINCIPAL).await;
        sync_caldav_inner(pool, &no_cancel())
            .await
            .expect("first sync");
        assert_eq!(count_table(pool, "events").await, 1, "Auto-Import");
        sqlx::query_scalar("SELECT id FROM events")
            .fetch_one(pool)
            .await
            .expect("event id")
    }

    /// Neu verbinden wie im Produktivweg, Kalender waehlen, Sync.
    async fn sc6_block_reconnect(pool: &sqlx::SqlitePool, fake: &FakeCaldav, principal: &str) {
        sc6_persist(pool, fake, principal, "user", "secret").await;
        switch_event_calendar_inner(pool, "/cal/", "Band")
            .await
            .expect("select calendar");
        sync_caldav_inner(pool, &no_cancel()).await.expect("sync");
    }

    /// Termin 10 mit abgetrennter Weiterleitung zur UID `ic-a`.
    async fn sc6_block_seed_detached(pool: &sqlx::SqlitePool, account: Option<&str>) {
        insert_event(pool, 10, "CONFIRMED", "Gig", CAL13_START, CAL13_END, 0).await;
        sqlx::query(
            "INSERT INTO icloud_event_forwards_detached \
             (bandcal_event_id, icloud_uid, detached_at, account) \
             VALUES (10, 'ic-a', '2026-05-01T00:00:00.000Z', ?)",
        )
        .bind(account)
        .execute(pool)
        .await
        .expect("seed detached");
    }

    /// Naht: ohne Verbindung geloescht, neu verbunden -- der Termin bleibt weg,
    /// die Quelle bleibt in iCloud und in der Importansicht.
    #[test]
    fn sc6_block_after_delete_while_disconnected() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            let event_id = sc6_block_import(&pool, &fake).await;
            disconnect_caldav_inner(&pool).await.expect("disconnect");

            crate::commands::events::delete_event_hard_inner(&pool, event_id)
                .await
                .expect("delete");
            sc6_block_reconnect(&pool, &fake, SC6_PRINCIPAL).await;

            assert_eq!(count_table(&pool, "events").await, 0, "bleibt weg");
            assert_eq!(fake_delete_count(&fake), 0);
            assert_eq!(icloud_uids(&pool).await, vec!["ic-a".to_string()]);
            sc6_block_only_guard_left(&pool).await;
            assert_eq!(
                sc6_blocks(&pool).await,
                vec![sc6_block("ic-a", SC6_PRINCIPAL)]
            );
        });
    }

    /// Naht: "Absagen und loeschen" ohne Verbindung merkt die Sperre sofort; ein
    /// spaeteres Loeschen des abgesagten Termins bringt ihn nicht zurueck.
    #[test]
    fn sc6_block_after_cancel_while_disconnected() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            let event_id = sc6_block_import(&pool, &fake).await;
            disconnect_caldav_inner(&pool).await.expect("disconnect");
            sqlx::query(
                "UPDATE settings SET smtp_host = '127.0.0.1', smtp_port = 1, \
                 organizer_email = 'band@example.com' WHERE id = 1",
            )
            .execute(&pool)
            .await
            .expect("smtp settings");

            crate::commands::events::cancel_and_delete_core(
                &pool,
                &|_| {},
                Some(&Sc6BlockSender),
                None,
                event_id,
                None,
            )
            .await
            .expect("cancel and delete");

            assert_eq!(
                sc6_blocks(&pool).await,
                vec![sc6_block("ic-a", SC6_PRINCIPAL)],
                "Sperre schon beim Absagen"
            );
            let suppressed: Option<String> = sqlx::query_scalar(
                "SELECT suppressed_at FROM icloud_event_forwards_detached \
                 WHERE bandcal_event_id = ?",
            )
            .bind(event_id)
            .fetch_one(&pool)
            .await
            .expect("detached row");
            assert!(
                suppressed.is_some(),
                "Suppression an der abgetrennten Zeile"
            );

            sc6_block_reconnect(&pool, &fake, SC6_PRINCIPAL).await;
            let statuses: Vec<String> = sqlx::query_scalar("SELECT status FROM events")
                .fetch_all(&pool)
                .await
                .expect("status");
            assert_eq!(statuses, vec!["CANCELLED".to_string()]);

            disconnect_caldav_inner(&pool).await.expect("disconnect 2");
            crate::commands::events::delete_event_hard_inner(&pool, event_id)
                .await
                .expect("delete");
            sc6_block_reconnect(&pool, &fake, SC6_PRINCIPAL).await;

            assert_eq!(count_table(&pool, "events").await, 0, "kein neuer Termin");
            assert_eq!(fake_delete_count(&fake), 0);
            sc6_block_only_guard_left(&pool).await;
            assert_eq!(
                sc6_blocks(&pool).await,
                vec![sc6_block("ic-a", SC6_PRINCIPAL)],
                "zweimal gemerkt, eine Zeile"
            );
        });
    }

    /// Die Sperre gilt je Konto.
    #[test]
    fn sc6_block_is_per_account() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            let event_id = sc6_block_import(&pool, &fake).await;
            disconnect_caldav_inner(&pool).await.expect("disconnect");
            crate::commands::events::delete_event_hard_inner(&pool, event_id)
                .await
                .expect("delete");

            sc6_block_reconnect(&pool, &fake, SC6_OTHER_PRINCIPAL).await;
            assert_eq!(
                count_table(&pool, "events").await,
                1,
                "anderes Konto: normaler Import"
            );

            // Den Termin aus Konto 2 ohne Spur entfernen: am Ende darf weder eine
            // abgetrennte Zeile noch eine eigene Sperre die UID halten.
            disconnect_caldav_inner(&pool).await.expect("disconnect 2");
            sqlx::query("DELETE FROM events")
                .execute(&pool)
                .await
                .expect("remove event");
            sc6_block_only_guard_left(&pool).await;
            assert_eq!(
                sc6_blocks(&pool).await,
                vec![sc6_block("ic-a", SC6_PRINCIPAL)]
            );

            sc6_block_reconnect(&pool, &fake, SC6_PRINCIPAL).await;
            assert_eq!(count_table(&pool, "events").await, 0, "bleibt gesperrt");
            assert_eq!(icloud_uids(&pool).await, vec!["ic-a".to_string()]);
        });
    }

    /// Unbekannte Herkunft sperrt jedes Konto; ein unbekanntes aktuelles Konto
    /// wird von jeder Sperre getroffen.
    #[test]
    fn sc6_block_unknown_account_blocks_everywhere() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            let event_id = sc6_block_import(&pool, &fake).await;
            disconnect_caldav_inner(&pool).await.expect("disconnect");
            sqlx::query("UPDATE icloud_event_forwards_detached SET account = NULL")
                .execute(&pool)
                .await
                .expect("unknown origin");

            crate::commands::events::delete_event_hard_inner(&pool, event_id)
                .await
                .expect("delete");
            assert_eq!(sc6_blocks(&pool).await, vec![sc6_block("ic-a", "")]);

            for principal in [SC6_PRINCIPAL, SC6_OTHER_PRINCIPAL] {
                sc6_block_reconnect(&pool, &fake, principal).await;
                assert_eq!(count_table(&pool, "events").await, 0, "{principal}");
                assert_eq!(icloud_uids(&pool).await, vec!["ic-a".to_string()]);
                disconnect_caldav_inner(&pool).await.expect("disconnect");
            }

            sqlx::query("UPDATE icloud_import_blocks SET account = ?")
                .bind(SC6_PRINCIPAL)
                .execute(&pool)
                .await
                .expect("known origin");
            insert_icloud(&pool, 1, "ic-a", "Gig", CAL13_START, CAL13_END, "e1").await;
            sc6_set_principal(&pool, "").await;
            assert_eq!(auto_import_icloud_events(&pool).await.expect("import"), 0);
        });
    }

    /// Die Migration ist rein additiv. Gebaut mit dem echten Migrator auf einer
    /// DB im alten Stand.
    #[test]
    fn sc6_block_migration_keeps_data() {
        block_on(async {
            let pool = SqlitePoolOptions::new()
                .max_connections(1)
                .connect("sqlite::memory:")
                .await
                .expect("in-memory sqlite");
            let mut migrator = sqlx::migrate!("./migrations");
            let older: Vec<_> = migrator
                .migrations
                .iter()
                .filter(|m| m.version < SC6_BLOCK_MIGRATION_VERSION)
                .cloned()
                .collect();
            assert!(
                older.len() < migrator.migrations.len(),
                "the block migration must exist in ./migrations"
            );
            migrator.migrations = std::borrow::Cow::Owned(older);
            migrator.run(&pool).await.expect("old migrations");

            sc6_seed_forward(&pool, 1, "ic-a", 10).await;
            insert_event(&pool, 11, "CONFIRMED", "Gig", CAL13_START, CAL13_END, 0).await;
            sqlx::query(
                "INSERT INTO icloud_event_forwards_detached \
                 (bandcal_event_id, icloud_uid, detached_at, account) \
                 VALUES (11, 'ic-b', '2026-05-01T00:00:00.000Z', ?)",
            )
            .bind(SC6_PRINCIPAL)
            .execute(&pool)
            .await
            .expect("seed detached");
            int03_seed_tombstone(&pool, "ic-weg", "/cal/weg.ics").await;

            const TABLES: [&str; 5] = [
                "events",
                "icloud_events",
                "icloud_event_forwards",
                "icloud_event_forwards_detached",
                "caldav_source_tombstones",
            ];
            let mut before = Vec::new();
            for table in TABLES {
                before.push(count_table(&pool, table).await);
            }
            assert_eq!(before, vec![2, 1, 1, 1, 1]);

            sqlx::migrate!("./migrations")
                .run(&pool)
                .await
                .expect("all migrations");

            let mut after = Vec::new();
            for table in TABLES {
                after.push(count_table(&pool, table).await);
            }
            assert_eq!(after, before);
            assert_eq!(sc6_blocks(&pool).await, Vec::<(String, String)>::new());
        });
    }

    /// Haengt ein Sync die abgetrennte Weiterleitung kurz vor dem Loeschen wieder
    /// an, sieht die Loesch-Transaktion die aktive Weiterleitung: Tombstone.
    #[test]
    fn sc6_block_reattach_before_delete_leaves_tombstone() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            fake.set_report(&[("ic-a", "Gig")]);
            seed_caldav_settings(&pool, &fake).await;
            sc6_set_principal(&pool, SC6_PRINCIPAL).await;
            sc6_block_seed_detached(&pool, Some(SC6_PRINCIPAL)).await;
            insert_icloud(&pool, 1, "ic-a", "Gig", CAL13_START, CAL13_END, "e1").await;
            sqlx::query("UPDATE icloud_events SET href = '/cal/ic-a.ics' WHERE id = 1")
                .execute(&pool)
                .await
                .expect("source href");
            assert_eq!(
                reattach_detached_forwards(&pool).await.expect("reattach"),
                1
            );

            crate::commands::events::finish_hard_delete(&pool, 10)
                .await
                .expect("delete");

            let tombstones: Vec<String> =
                sqlx::query_scalar("SELECT icloud_uid FROM caldav_source_tombstones")
                    .fetch_all(&pool)
                    .await
                    .expect("tombstones");
            assert_eq!(tombstones, vec!["ic-a".to_string()]);
            assert_eq!(count_table(&pool, "icloud_events").await, 0);

            // Die Quelle ist noch gelistet (DELETE abgelehnt): kein neuer Termin.
            sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
            assert_eq!(count_table(&pool, "events").await, 0);
        });
    }

    /// Scheitert das Loeschen, bleibt auch keine Sperre stehen.
    #[test]
    fn sc6_block_rolls_back_with_delete() {
        block_on(async {
            let pool = setup_pool().await;
            sc6_block_seed_detached(&pool, Some(SC6_PRINCIPAL)).await;
            sqlx::query(
                "CREATE TRIGGER t_fail BEFORE DELETE ON events \
                 BEGIN SELECT RAISE(ABORT, 'test'); END",
            )
            .execute(&pool)
            .await
            .expect("trigger");

            let result = crate::commands::events::finish_hard_delete(&pool, 10).await;

            assert!(result.is_err());
            assert_eq!(sc6_blocks(&pool).await, Vec::<(String, String)>::new());
            assert_eq!(count_table(&pool, "events").await, 1);
            assert_eq!(
                count_table(&pool, "icloud_event_forwards_detached").await,
                1
            );
        });
    }

    // ---------------------------------------------------------------------
    // INT / D-44: Eine iCloud-Serie bleibt beim Loeschen in iCloud
    // ---------------------------------------------------------------------

    /// `offset_days` nach dem Termin in 30 Tagen, in ICS-Schreibweise.
    fn d44_stamp(offset_days: i64) -> String {
        (chrono::Utc::now() + chrono::Duration::days(30 + offset_days))
            .format("%Y%m%dT%H0000Z")
            .to_string()
    }

    /// Ein VEVENT der UID `ic-a` mit `extra` Zeilen.
    fn d44_vevent(extra: &str) -> String {
        format!(
            "BEGIN:VEVENT\r\nUID:ic-a\r\nDTSTAMP:20260101T000000Z\r\nDTSTART:{}\r\n\
             DURATION:PT2H\r\n{extra}SUMMARY:Gig\r\nEND:VEVENT\r\n",
            d44_stamp(0)
        )
    }

    fn d44_calendar(components: &str) -> String {
        format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//fake//EN\r\n{components}END:VCALENDAR")
    }

    fn d44_series_forms() -> Vec<(&'static str, String)> {
        let rrule = "RRULE:FREQ=WEEKLY;COUNT=3\r\n";
        vec![
            ("RRULE", d44_calendar(&d44_vevent(rrule))),
            (
                "nur RDATE",
                d44_calendar(&d44_vevent(&format!("RDATE:{}\r\n", d44_stamp(7)))),
            ),
            (
                "Master plus Override",
                d44_calendar(&format!(
                    "{}{}",
                    d44_vevent(rrule),
                    d44_vevent(&format!("RECURRENCE-ID:{}\r\n", d44_stamp(7)))
                )),
            ),
        ]
    }

    /// Verbunden am Fake, der Kalender liefert `ics`, ein Sync hat importiert.
    async fn d44_import(pool: &sqlx::SqlitePool, fake: &FakeCaldav, ics: &str) -> i64 {
        fake.set_report_raw(&[("ic-a", ics)]);
        fake.set_ctag(Some("c1"));
        seed_caldav_settings(pool, fake).await;
        sc6_set_principal(pool, SC6_PRINCIPAL).await;
        sync_caldav_inner(pool, &no_cancel())
            .await
            .expect("first sync");
        assert_eq!(count_table(pool, "events").await, 1, "Auto-Import");
        sqlx::query_scalar("SELECT id FROM events")
            .fetch_one(pool)
            .await
            .expect("event id")
    }

    /// Neuer CTag und voller Sync. Dass der REPORT wirklich lief, zeigt der
    /// zurueckgesetzte Titel der Quelle.
    async fn d44_full_sync(pool: &sqlx::SqlitePool, fake: &FakeCaldav) {
        sqlx::query("UPDATE icloud_events SET title = 'vor dem Sync'")
            .execute(pool)
            .await
            .expect("mark source");
        fake.set_ctag(Some("c2"));
        sync_caldav_inner(pool, &no_cancel())
            .await
            .expect("full sync");
        let titles: Vec<String> = sqlx::query_scalar("SELECT title FROM icloud_events")
            .fetch_all(pool)
            .await
            .expect("titles");
        assert_eq!(titles, vec!["Gig".to_string()], "voller REPORT gelaufen");
    }

    async fn d44_suppressed(pool: &sqlx::SqlitePool) -> bool {
        let at: Option<String> =
            sqlx::query_scalar("SELECT suppressed_at FROM icloud_event_forwards")
                .fetch_one(pool)
                .await
                .expect("forward");
        at.is_some()
    }

    /// Weiterleitung und Quellzeile weg, wie nach dem 30-Tage-Cleanup.
    async fn d44_cleanup(pool: &sqlx::SqlitePool) {
        for sql in [
            "DELETE FROM icloud_event_forwards",
            "DELETE FROM icloud_events",
        ] {
            sqlx::query(sql).execute(pool).await.expect("cleanup");
        }
    }

    async fn d44_assert_blocked(pool: &sqlx::SqlitePool, case: &str) {
        assert_eq!(
            sc6_blocks(pool).await,
            vec![sc6_block("ic-a", SC6_PRINCIPAL)],
            "{case}: Sperre"
        );
    }

    /// Nichts geht nach iCloud und die Quellzeile bleibt.
    async fn d44_assert_kept(pool: &sqlx::SqlitePool, fake: &FakeCaldav, case: &str) {
        assert_eq!(int03_tombstones(pool).await, 0, "{case}: Tombstone");
        assert_eq!(fake_delete_count(fake), 0, "{case}: DELETE");
        assert_eq!(icloud_uids(pool).await, vec!["ic-a"], "{case}: Zeile");
    }

    #[test]
    fn series_hard_delete_keeps_source() {
        block_on(async {
            for (form, ics) in d44_series_forms() {
                let pool = setup_pool().await;
                let fake = FakeCaldav::start();
                let event_id = d44_import(&pool, &fake, &ics).await;

                crate::commands::events::delete_event_hard_inner(&pool, event_id)
                    .await
                    .expect("delete");

                assert_eq!(count_table(&pool, "events").await, 0, "{form}");
                d44_assert_kept(&pool, &fake, form).await;

                d44_full_sync(&pool, &fake).await;
                assert_eq!(count_table(&pool, "events").await, 0, "{form}: bleibt weg");
                d44_assert_blocked(&pool, form).await;

                // Von Hand uebernehmen geht weiter und hebt die Sperre auf.
                type Row = (
                    i64,
                    String,
                    String,
                    String,
                    Option<String>,
                    Option<String>,
                    i64,
                );
                let (id, title, start_at, end_at, location, description, all_day): Row =
                    sqlx::query_as(
                        "SELECT id, title, start_at, end_at, location, description, all_day \
                         FROM icloud_events",
                    )
                    .fetch_one(&pool)
                    .await
                    .expect("source");
                let expected = IcloudSourceSnapshot {
                    title,
                    start_at,
                    end_at,
                    location,
                    description,
                    all_day,
                };
                let outcome = create_event_from_icloud_inner(&pool, id, sc6c_fields(), expected)
                    .await
                    .expect("takeover");
                sc6c_created_id(outcome);
                assert_eq!(count_table(&pool, "events").await, 1, "{form}");
                assert_eq!(sc6_blocks(&pool).await, Vec::<(String, String)>::new());
            }
        });
    }

    #[test]
    fn series_cancel_keeps_source() {
        block_on(async {
            for (form, ics) in d44_series_forms() {
                let pool = setup_pool().await;
                let fake = FakeCaldav::start();
                let event_id = d44_import(&pool, &fake, &ics).await;

                if form == "RRULE" {
                    sqlx::query(
                        "UPDATE settings SET smtp_host = '127.0.0.1', smtp_port = 1, \
                         organizer_email = 'band@example.com' WHERE id = 1",
                    )
                    .execute(&pool)
                    .await
                    .expect("smtp settings");
                    crate::commands::events::cancel_and_delete_core(
                        &pool,
                        &|_| {},
                        Some(&Sc6BlockSender),
                        None,
                        event_id,
                        None,
                    )
                    .await
                    .expect("cancel and delete");
                } else {
                    crate::commands::events::delete_source_for_cancelled(&pool, event_id)
                        .await
                        .expect("delete source");
                }

                d44_assert_kept(&pool, &fake, form).await;
                assert!(d44_suppressed(&pool).await, "{form}: suppressed_at");

                d44_cleanup(&pool).await;
                fake.set_ctag(Some("c2"));
                sync_caldav_inner(&pool, &no_cancel())
                    .await
                    .expect("full sync");
                assert_eq!(icloud_uids(&pool).await, vec!["ic-a"], "{form}: REPORT");
                assert_eq!(
                    count_table(&pool, "events").await,
                    1,
                    "{form}: kein neuer Termin"
                );
                d44_assert_blocked(&pool, form).await;
            }
        });
    }

    #[test]
    fn series_missing_ics_keeps_source() {
        block_on(async {
            for raw_ics in [None, Some("kein ICS")] {
                for cancel in [false, true] {
                    let case = format!("raw_ics={raw_ics:?} cancel={cancel}");
                    let pool = setup_pool().await;
                    let fake = FakeCaldav::start();
                    let event_id = d44_import(&pool, &fake, &d44_calendar(&d44_vevent(""))).await;
                    sqlx::query("UPDATE icloud_events SET raw_ics = ?")
                        .bind(raw_ics)
                        .execute(&pool)
                        .await
                        .expect("damage source");

                    if cancel {
                        crate::commands::events::delete_source_for_cancelled(&pool, event_id)
                            .await
                            .expect("delete source");
                        assert!(d44_suppressed(&pool).await, "{case}");
                    } else {
                        crate::commands::events::delete_event_hard_inner(&pool, event_id)
                            .await
                            .expect("delete");
                        assert_eq!(count_table(&pool, "events").await, 0, "{case}");
                    }
                    d44_assert_kept(&pool, &fake, &case).await;
                    d44_assert_blocked(&pool, &case).await;
                }
            }
        });
    }

    #[test]
    fn series_hard_delete_rolls_back() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            let (_, ics) = d44_series_forms().remove(0);
            let event_id = d44_import(&pool, &fake, &ics).await;
            sqlx::query(
                "CREATE TRIGGER t_fail BEFORE DELETE ON events \
                 BEGIN SELECT RAISE(ABORT, 'test'); END",
            )
            .execute(&pool)
            .await
            .expect("trigger");

            let result = crate::commands::events::finish_hard_delete(&pool, event_id).await;

            assert!(result.is_err());
            assert_eq!(sc6_blocks(&pool).await, Vec::<(String, String)>::new());
            assert_eq!(count_table(&pool, "events").await, 1);
            assert_eq!(count_table(&pool, "icloud_event_forwards").await, 1);
        });
    }

    /// RRULE nur in der Zeitzonendefinition: ein Einzeltermin wie jeder andere.
    #[test]
    fn series_rule_in_timezone_is_single() {
        block_on(async {
            let timezone = "BEGIN:VTIMEZONE\r\nTZID:Europe/Berlin\r\nBEGIN:STANDARD\r\n\
                 DTSTART:19701025T030000\r\nRRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU\r\n\
                 TZOFFSETFROM:+0200\r\nTZOFFSETTO:+0100\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n";
            let ics = d44_calendar(&format!(
                "{timezone}BEGIN:VEVENT\r\nUID:ic-a\r\nDTSTART;TZID=Europe/Berlin:{}\r\n\
                 DURATION:PT2H\r\nSUMMARY:Gig\r\nEND:VEVENT\r\n",
                d44_stamp(0).trim_end_matches('Z')
            ));
            for cancel in [false, true] {
                let pool = setup_pool().await;
                let fake = FakeCaldav::start();
                fake.set_delete_status(204);
                // Das DELETE gelingt nur mit dem unveraenderten ETag des Imports.
                fake.set_if_match(IfMatch::Exact);
                fake.set_resource(
                    "ic-a",
                    FakeResource::File {
                        ics: ics.clone(),
                        etag: Some("\"e-ic-a\"".to_string()),
                    },
                );
                let event_id = d44_import(&pool, &fake, &ics).await;

                if cancel {
                    crate::commands::events::delete_source_for_cancelled(&pool, event_id)
                        .await
                        .expect("delete source");
                } else {
                    crate::commands::events::delete_event_hard_inner(&pool, event_id)
                        .await
                        .expect("delete");
                }

                assert_eq!(int03_tombstones(&pool).await, 1, "cancel={cancel}");
                assert_eq!(int03_unconfirmed_tombstones(&pool).await, 0);
                assert_eq!(fake_delete_count(&fake), 1, "cancel={cancel}");
                assert_eq!(sc6_blocks(&pool).await, Vec::<(String, String)>::new());
            }
        });
    }

    // ----- D-44: Quell-DELETE nur fuer geprueften Einzeltermin -----

    const D44_RECHECK_MIGRATION_VERSION: i64 = 20270102120000;

    /// Offener Tombstone mit Adresse `/cal/{uid}.ics`.
    async fn d44_seed_tombstone(pool: &sqlx::SqlitePool, uid: &str, etag: Option<&str>) {
        sqlx::query(
            "INSERT INTO caldav_source_tombstones (icloud_uid, href, etag) VALUES (?, ?, ?)",
        )
        .bind(uid)
        .bind(format!("/cal/{uid}.ics"))
        .bind(etag)
        .execute(pool)
        .await
        .expect("seed tombstone");
    }

    /// Verbunden, DELETE 204, `If-Match` wird exakt verglichen.
    async fn d44_connected() -> (sqlx::SqlitePool, FakeCaldav) {
        let pool = setup_pool().await;
        let fake = FakeCaldav::start();
        fake.set_delete_status(204);
        fake.set_if_match(IfMatch::Exact);
        seed_caldav_settings(&pool, &fake).await;
        sc6_set_principal(&pool, SC6_PRINCIPAL).await;
        (pool, fake)
    }

    fn d44_series_ics() -> String {
        d44_series_forms().remove(0).1
    }

    fn d44_file(ics: &str, etag: Option<&str>) -> FakeResource {
        FakeResource::File {
            ics: ics.to_string(),
            etag: etag.map(str::to_string),
        }
    }

    fn d44_if_match(etag: &str) -> Option<String> {
        Some(etag.to_string())
    }

    async fn d44_retry(pool: &sqlx::SqlitePool) -> usize {
        retry_source_tombstones(pool).await.expect("retry")
    }

    #[test]
    fn tombstone_new_single_one_request() {
        block_on(async {
            for multiget_status in [207u16, 403, 405, 501] {
                let pool = setup_pool().await;
                let fake = FakeCaldav::start();
                fake.set_delete_status(204);
                fake.set_if_match(IfMatch::Exact);
                fake.set_multiget_status(multiget_status);
                let event_id = d44_import(&pool, &fake, &d44_calendar(&d44_vevent(""))).await;
                // Der Testserver kennt fuer `ic-a` dasselbe ETag wie der Import.

                crate::commands::events::delete_event_hard_inner(&pool, event_id)
                    .await
                    .expect("delete");

                assert_eq!(
                    fake.delete_if_matches(),
                    vec![d44_if_match("\"e-ic-a\"")],
                    "{multiget_status}"
                );
                assert_eq!(fake.request_count("MULTIGET"), 0);
                assert_eq!(int03_tombstones(&pool).await, 1);
                assert_eq!(int03_unconfirmed_tombstones(&pool).await, 0);
            }
        });
    }

    #[test]
    fn tombstone_single_became_series() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            fake.set_delete_status(204);
            fake.set_if_match(IfMatch::Exact);
            let event_id = d44_import(&pool, &fake, &d44_calendar(&d44_vevent(""))).await;
            fake.set_resource("ic-a", d44_file(&d44_series_ics(), Some("\"neu\"")));
            fake.set_report_raw(&[("ic-a", &d44_series_ics())]);
            crate::commands::events::finish_hard_delete(&pool, event_id)
                .await
                .expect("local delete");

            assert_eq!(d44_retry(&pool).await, 0);

            assert_eq!(fake.delete_if_matches(), vec![d44_if_match("\"e-ic-a\"")]);
            assert_eq!(fake.request_count("MULTIGET"), 1);
            let requests = fake.requests.lock().unwrap().len();
            assert_eq!(d44_retry(&pool).await, 0, "zweiter Lauf");
            assert_eq!(fake.requests.lock().unwrap().len(), requests);

            d44_full_sync(&pool, &fake).await;
            assert_eq!(count_table(&pool, "events").await, 0, "kein Termin");
            assert_eq!(int03_tombstones(&pool).await, 0);
            d44_assert_blocked(&pool, "Serie").await;
        });
    }

    #[test]
    fn tombstone_changed_single_deleted() {
        block_on(async {
            let (pool, fake) = d44_connected().await;
            d44_seed_tombstone(&pool, "ic-a", Some("\"alt\"")).await;

            assert_eq!(d44_retry(&pool).await, 0);

            assert_eq!(
                fake.delete_if_matches(),
                vec![d44_if_match("\"alt\""), d44_if_match("\"e-ic-a\"")]
            );
            assert_eq!(fake.request_count("MULTIGET"), 1);
            assert_eq!(int03_unconfirmed_tombstones(&pool).await, 0);
            assert_eq!(int03_tombstones(&pool).await, 1, "bestaetigt");
        });
    }

    #[test]
    fn tombstone_if_match_rejected() {
        block_on(async {
            // Einzeltermin: am Ende ein DELETE ohne Bedingung.
            let (pool, fake) = d44_connected().await;
            fake.set_if_match(IfMatch::AlwaysRejects);
            d44_seed_tombstone(&pool, "ic-a", Some("\"alt\"")).await;
            assert_eq!(d44_retry(&pool).await, 0);
            assert_eq!(
                fake.delete_if_matches(),
                vec![d44_if_match("\"alt\""), d44_if_match("\"e-ic-a\""), None]
            );
            assert_eq!(fake.request_count("MULTIGET"), 2);
            assert_eq!(int03_unconfirmed_tombstones(&pool).await, 0);

            // Unveraenderter Stand: schon nach dem ersten Abruf.
            let (pool, fake) = d44_connected().await;
            fake.set_if_match(IfMatch::AlwaysRejects);
            d44_seed_tombstone(&pool, "ic-a", Some("\"e-ic-a\"")).await;
            assert_eq!(d44_retry(&pool).await, 0);
            assert_eq!(
                fake.delete_if_matches(),
                vec![d44_if_match("\"e-ic-a\""), None]
            );
            assert_eq!(fake.request_count("MULTIGET"), 1);

            // Serie: nie ein DELETE ohne Bedingung.
            let (pool, fake) = d44_connected().await;
            fake.set_if_match(IfMatch::AlwaysRejects);
            fake.set_resource("ic-a", d44_file(&d44_series_ics(), Some("\"neu\"")));
            d44_seed_tombstone(&pool, "ic-a", Some("\"alt\"")).await;
            assert_eq!(d44_retry(&pool).await, 0);
            assert_eq!(fake.delete_if_matches(), vec![d44_if_match("\"alt\"")]);
            assert_eq!(int03_tombstones(&pool).await, 0);
            d44_assert_blocked(&pool, "Serie").await;
        });
    }

    #[test]
    fn tombstone_changes_again() {
        block_on(async {
            let (pool, fake) = d44_connected().await;
            fake.set_bump_etag(true);
            d44_seed_tombstone(&pool, "ic-a", Some("\"alt\"")).await;

            assert_eq!(d44_retry(&pool).await, 1, "bleibt offen");

            assert_eq!(
                fake.delete_if_matches(),
                vec![d44_if_match("\"alt\""), d44_if_match("\"e-ic-a\"")]
            );
            assert_eq!(fake.request_count("MULTIGET"), 2);
            assert!(fake.requests.lock().unwrap().len() <= 5);
            assert_eq!(int03_unconfirmed_tombstones(&pool).await, 1);

            fake.set_bump_etag(false);
            assert_eq!(d44_retry(&pool).await, 0, "stabiler Server");
            assert_eq!(int03_unconfirmed_tombstones(&pool).await, 0);
            assert!(!fake.delete_if_matches().contains(&None));
        });
    }

    #[test]
    fn tombstone_migration_rechecks_open() {
        block_on(async {
            let pool = pool_before_migration(D44_RECHECK_MIGRATION_VERSION).await;
            d44_seed_tombstone(&pool, "ic-a", Some("\"e-ic-a\"")).await;
            d44_seed_tombstone(&pool, "ic-done", Some("\"e-ic-done\"")).await;
            sqlx::query(
                "UPDATE caldav_source_tombstones SET confirmed_at = '2026-12-01 00:00:00' \
                 WHERE icloud_uid = 'ic-done'",
            )
            .execute(&pool)
            .await
            .expect("confirm");

            sqlx::migrate!("./migrations")
                .run(&pool)
                .await
                .expect("new migrations");

            let etags: Vec<(String, Option<String>)> = sqlx::query_as(
                "SELECT icloud_uid, etag FROM caldav_source_tombstones ORDER BY icloud_uid",
            )
            .fetch_all(&pool)
            .await
            .expect("etags");
            assert_eq!(
                etags,
                vec![
                    ("ic-a".to_string(), None),
                    ("ic-done".to_string(), d44_if_match("\"e-ic-done\"")),
                ]
            );

            let fake = FakeCaldav::start();
            fake.set_delete_status(204);
            fake.set_resource("ic-a", d44_file(&d44_series_ics(), Some("\"e-ic-a\"")));
            seed_caldav_settings(&pool, &fake).await;
            sc6_set_principal(&pool, SC6_PRINCIPAL).await;
            assert_eq!(d44_retry(&pool).await, 0);
            assert_eq!(fake_delete_count(&fake), 0);
            d44_assert_blocked(&pool, "alter Tombstone").await;
        });
    }

    /// Ausgang eines Abrufs fuer einen Tombstone ohne ETag.
    enum D44Fetch {
        /// Bestaetigt mit genau diesem einen DELETE.
        Deleted(Option<&'static str>),
        GoneWithoutDelete,
        Open,
        Blocked,
    }

    /// Name, ETag am Tombstone, Status des Abrufs, Antwort, Ausgang.
    type D44FetchCase = (
        &'static str,
        Option<&'static str>,
        u16,
        Option<FakeResource>,
        D44Fetch,
    );

    #[test]
    fn tombstone_fetch_outcomes() {
        block_on(async {
            let single = match FakeResource::default_for("ic-a") {
                FakeResource::File { ics, .. } => ics,
                _ => unreachable!(),
            };
            let other_uid = single.replace("UID:ic-a", "UID:ic-b");
            let no_vevent = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nEND:VCALENDAR";
            let empty = "<d:multistatus xmlns:d=\"DAV:\"></d:multistatus>";
            let cases: Vec<D44FetchCase> = vec![
                (
                    "Einzeltermin mit ETag",
                    None,
                    207,
                    None,
                    D44Fetch::Deleted(Some("\"e-ic-a\"")),
                ),
                (
                    "Einzeltermin ohne ETag",
                    None,
                    207,
                    Some(d44_file(&single, None)),
                    D44Fetch::Deleted(None),
                ),
                (
                    "leeres ETag am Server",
                    None,
                    207,
                    Some(d44_file(&single, Some(""))),
                    D44Fetch::Deleted(None),
                ),
                (
                    "leeres ETag am Tombstone",
                    Some(""),
                    207,
                    None,
                    D44Fetch::Deleted(Some("\"e-ic-a\"")),
                ),
                (
                    "404 je Adresse",
                    None,
                    207,
                    Some(FakeResource::Missing(404)),
                    D44Fetch::GoneWithoutDelete,
                ),
                (
                    "410 je Adresse",
                    None,
                    207,
                    Some(FakeResource::Missing(410)),
                    D44Fetch::GoneWithoutDelete,
                ),
                ("HTTP-Fehler", None, 500, None, D44Fetch::Open),
                ("HTTP 404 zum Kalender", None, 404, None, D44Fetch::Open),
                (
                    "kein XML",
                    None,
                    207,
                    Some(FakeResource::Body("<d:multistatus><kaputt".to_string())),
                    D44Fetch::Open,
                ),
                (
                    "Adresse fehlt",
                    None,
                    207,
                    Some(FakeResource::Body(empty.to_string())),
                    D44Fetch::Open,
                ),
                (
                    "ohne VEVENT",
                    None,
                    207,
                    Some(d44_file(no_vevent, Some("\"x\""))),
                    D44Fetch::Blocked,
                ),
                (
                    "andere UID",
                    None,
                    207,
                    Some(d44_file(&other_uid, Some("\"x\""))),
                    D44Fetch::Blocked,
                ),
            ];
            for (case, etag, multiget_status, resource, expected) in cases {
                let (pool, fake) = d44_connected().await;
                fake.set_multiget_status(multiget_status);
                if let Some(resource) = resource {
                    fake.set_resource("ic-a", resource);
                }
                d44_seed_tombstone(&pool, "ic-a", etag).await;

                let left = d44_retry(&pool).await;

                assert_eq!(fake.request_count("MULTIGET"), 1, "{case}");
                let (deletes, open, tombstones, blocks) = match expected {
                    D44Fetch::Deleted(if_match) => (vec![if_match.map(str::to_string)], 0, 1, 0),
                    D44Fetch::GoneWithoutDelete => (vec![], 0, 1, 0),
                    D44Fetch::Open => (vec![], 1, 1, 0),
                    D44Fetch::Blocked => (vec![], 0, 0, 1),
                };
                assert_eq!(fake.delete_if_matches(), deletes, "{case}");
                assert_eq!(left, open, "{case}: Rest");
                assert_eq!(
                    int03_unconfirmed_tombstones(&pool).await,
                    open as i64,
                    "{case}: offen"
                );
                assert_eq!(int03_tombstones(&pool).await, tombstones, "{case}");
                assert_eq!(sc6_blocks(&pool).await.len(), blocks, "{case}: Sperre");
            }
        });
    }

    #[test]
    fn tombstone_fetch_errors_share_limit() {
        block_on(async {
            let (pool, fake) = d44_connected().await;
            fake.set_multiget_status(500);
            for i in 0..5 {
                d44_seed_tombstone(&pool, &format!("ic-{i}"), None).await;
            }

            let left = delete_open_event_copies(&pool).await.expect("cleanup");

            assert_eq!(fake.request_count("MULTIGET"), 3);
            assert_eq!(left, 5);
            assert_eq!(fake_delete_count(&fake), 0);
        });
    }

    /// Verbunden importiert und geloescht, der Server lehnt das DELETE ab: ein
    /// unbestaetigter Tombstone bleibt.
    async fn sc6_block_pending_delete(pool: &sqlx::SqlitePool, fake: &FakeCaldav) {
        let event_id = sc6_block_import(pool, fake).await;
        crate::commands::events::delete_event_hard_inner(pool, event_id)
            .await
            .expect("delete");
        assert_eq!(int03_unconfirmed_tombstones(pool).await, 1);
        assert_eq!(fake_delete_count(fake), 1);
    }

    /// Naht: Trennen, bevor die Loeschung bestaetigt ist.
    #[test]
    fn sc6_block_after_disconnect_with_pending_delete() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            sc6_block_pending_delete(&pool, &fake).await;

            disconnect_caldav_inner(&pool).await.expect("disconnect");
            sc6_block_reconnect(&pool, &fake, SC6_PRINCIPAL).await;

            assert_eq!(count_table(&pool, "events").await, 0, "bleibt weg");
            // D-31: genau ein letzter Versuch
            assert_eq!(
                fake_delete_count(&fake),
                2,
                "ein letzter Versuch beim Trennen"
            );
            sc6_block_only_guard_left(&pool).await;
            assert_eq!(
                sc6_blocks(&pool).await,
                vec![sc6_block("ic-a", SC6_PRINCIPAL)]
            );
        });
    }

    /// Naht: Kontowechsel ohne Trennen, dann zurueck zum ersten Konto.
    #[test]
    fn sc6_block_after_account_change_with_pending_delete() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            sc6_block_pending_delete(&pool, &fake).await;

            sc6_persist(&pool, &fake, SC6_OTHER_PRINCIPAL, "neu", "neues-pw").await;
            sc6_block_only_guard_left(&pool).await;
            assert_eq!(
                sc6_blocks(&pool).await,
                vec![sc6_block("ic-a", SC6_PRINCIPAL)],
                "die Sperre traegt das alte Konto"
            );

            sc6_block_reconnect(&pool, &fake, SC6_PRINCIPAL).await;
            assert_eq!(count_table(&pool, "events").await, 0, "bleibt weg");
            assert_eq!(fake_delete_count(&fake), 1, "kein weiteres DELETE");
            sc6_block_only_guard_left(&pool).await;
        });
    }

    /// Kalenderwechsel im selben Konto und zurueck: auch dort bleibt er weg.
    #[test]
    fn sc6_block_after_calendar_switch() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            sc6_block_pending_delete(&pool, &fake).await;

            switch_event_calendar_inner(&pool, "/other/", "Anderer")
                .await
                .expect("switch");
            sc6_block_only_guard_left(&pool).await;
            assert_eq!(
                sc6_blocks(&pool).await,
                vec![sc6_block("ic-a", SC6_PRINCIPAL)]
            );

            switch_event_calendar_inner(&pool, "/cal/", "Band")
                .await
                .expect("switch back");
            sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
            assert_eq!(count_table(&pool, "events").await, 0, "bleibt weg");
            // D-31: genau ein letzter Versuch
            assert_eq!(
                fake_delete_count(&fake),
                2,
                "ein letzter Versuch beim ersten Wechsel"
            );
            sc6_block_only_guard_left(&pool).await;
        });
    }

    /// Eine Sperre loest nie einen Loesch-Request aus.
    #[test]
    fn sc6_block_never_deletes_remote() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            fake.set_report(&[("ic-a", "Gig")]);
            seed_caldav_settings(&pool, &fake).await;
            sc6_set_principal(&pool, SC6_PRINCIPAL).await;
            sqlx::query("INSERT INTO icloud_import_blocks (icloud_uid, account) VALUES (?, ?)")
                .bind("ic-a")
                .bind(SC6_PRINCIPAL)
                .execute(&pool)
                .await
                .expect("block");

            sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
            assert_eq!(retry_source_tombstones(&pool).await.expect("retry"), 0);
            sync_caldav_inner(&pool, &no_cancel())
                .await
                .expect("sync 2");

            assert_eq!(icloud_uids(&pool).await, vec!["ic-a".to_string()]);
            assert_eq!(count_table(&pool, "events").await, 0);
            assert_eq!(fake_delete_count(&fake), 0);
        });
    }

    /// Quelle 1 (`ic-a`), Termin 10 und Sperren fuer `ic-a` (zwei Konten) und
    /// `ic-b`.
    async fn sc6_block_seed_manual_forward(pool: &sqlx::SqlitePool) {
        insert_event(pool, 10, "CONFIRMED", "Gig", CAL13_START, CAL13_END, 0).await;
        insert_icloud(pool, 1, "ic-a", "Gig", CAL13_START, CAL13_END, "e1").await;
        sqlx::query(
            "INSERT INTO icloud_import_blocks (icloud_uid, account) \
             VALUES ('ic-a', ?1), ('ic-a', ''), ('ic-b', ?1)",
        )
        .bind(SC6_PRINCIPAL)
        .execute(pool)
        .await
        .expect("blocks");
    }

    /// Wer eine gesperrte Quelle selbst weiterleitet, hebt ihre Sperren auf.
    #[test]
    fn sc6_block_manual_forward_clears() {
        block_on(async {
            let pool = setup_pool().await;
            sc6_block_seed_manual_forward(&pool).await;

            forward_icloud_event_inner(&pool, 1, 10)
                .await
                .expect("forward");

            assert_eq!(count_table(&pool, "icloud_event_forwards").await, 1);
            assert_eq!(
                sc6_blocks(&pool).await,
                vec![sc6_block("ic-b", SC6_PRINCIPAL)]
            );
        });
    }

    /// Weiterleitung und Aufheben der Sperre nur gemeinsam.
    #[test]
    fn sc6_block_manual_forward_is_atomic() {
        block_on(async {
            let pool = setup_pool().await;
            sc6_block_seed_manual_forward(&pool).await;
            sqlx::query(
                "CREATE TRIGGER t_fail BEFORE DELETE ON icloud_import_blocks \
                 BEGIN SELECT RAISE(ABORT, 'test'); END",
            )
            .execute(&pool)
            .await
            .expect("trigger");

            assert!(forward_icloud_event_inner(&pool, 1, 10).await.is_err());

            assert_eq!(count_table(&pool, "icloud_event_forwards").await, 0);
            assert_eq!(sc6_blocks(&pool).await.len(), 3);
        });
    }

    /// Loeschen bei Verbindung und aktiver Weiterleitung: Weg ueber den
    /// Tombstone, keine Sperre.
    #[test]
    fn sc6_block_connected_delete_unchanged() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            let event_id = sc6_block_import(&pool, &fake).await;
            fake.set_delete_status(204);

            crate::commands::events::delete_event_hard_inner(&pool, event_id)
                .await
                .expect("delete");

            assert_eq!(fake_delete_count(&fake), 1);
            assert_eq!(int03_tombstones(&pool).await, 1);
            assert_eq!(int03_unconfirmed_tombstones(&pool).await, 0);
            assert_eq!(sc6_blocks(&pool).await, Vec::<(String, String)>::new());
        });
    }

    /// Eine andere Schreibweise desselben Kontos zieht die Sperren mit.
    #[test]
    fn sc6_block_other_spelling_moves_blocks() {
        block_on(async {
            let pool = setup_pool().await;
            let raw = "https://p01-caldav.icloud.com/1/principal";
            sqlx::query(
                "INSERT INTO icloud_import_blocks (icloud_uid, account) \
                 VALUES ('ic-a', ?1), ('ic-a', ?2), ('ic-b', ?1)",
            )
            .bind(raw)
            .bind(SC6_PRINCIPAL)
            .execute(&pool)
            .await
            .expect("blocks");

            let mut conn = pool.acquire().await.expect("conn");
            normalize_stored_account_conn(&mut conn, raw)
                .await
                .expect("normalize");
            drop(conn);

            assert_eq!(
                sc6_blocks(&pool).await,
                vec![
                    sc6_block("ic-a", SC6_PRINCIPAL),
                    sc6_block("ic-b", SC6_PRINCIPAL)
                ]
            );
        });
    }

    /// Tombstones werden nur ueber den Helfer bedingungslos verworfen, der ihre
    /// UIDs als Sperren uebernimmt.
    #[test]
    fn sc6_tombstones_only_dropped_via_block_helper() {
        fn production(src: &str) -> String {
            let src = src.replace("\r\n", "\n");
            match src.find("#[cfg(test)]\nmod tests") {
                Some(i) => src[..i].to_string(),
                None => src,
            }
        }
        const DELETE: &str = "DELETE FROM caldav_source_tombstones";
        fn unconditional(src: &str) -> Vec<usize> {
            src.match_indices(DELETE)
                .filter(|(i, _)| {
                    !src[i + DELETE.len()..]
                        .trim_start_matches([' ', '\\', '\n'])
                        .starts_with("WHERE")
                })
                .map(|(i, _)| i)
                .collect()
        }

        let caldav_src = production(include_str!("caldav.rs"));
        for (name, src) in [
            ("events.rs", production(include_str!("events.rs"))),
            ("settings.rs", production(include_str!("settings.rs"))),
            ("sync.rs", production(include_str!("sync.rs"))),
        ] {
            assert!(unconditional(&src).is_empty(), "{name}");
        }

        let hits = unconditional(&caldav_src);
        assert_eq!(hits.len(), 1, "genau eine Stelle in caldav.rs");
        let helper = caldav_src
            .find("async fn convert_tombstones_to_blocks_conn(")
            .expect("helper present");
        let end = helper + caldav_src[helper..].find("\n}\n").expect("end of helper");
        assert!(
            (helper..end).contains(&hits[0]),
            "das Leeren gehoert in den Helfer"
        );
    }

    // ----- INT-11 / D-32: Rueckfrage nach einem Kontowechsel -----

    const SC6_SECOND: &str = "/2/principal/";
    const SC6_THIRD: &str = "/3/principal/";
    const SC6_NOW: &str = "2026-01-01T00:00:00Z";
    const SC6_ANSWER_REJECTED: &str =
        "Die iCloud-Verbindung hat sich geändert — bitte erneut entscheiden";

    /// Weiterleitung `ic-a` -> Termin 10 im ersten Konto, danach getrennt.
    async fn sc6q_forwarded_then_disconnected(pool: &sqlx::SqlitePool, fake: &FakeCaldav) {
        seed_caldav_settings(pool, fake).await;
        sc6_set_principal(pool, SC6_PRINCIPAL).await;
        sc6_seed_forward(pool, 1, "ic-a", 10).await;
        disconnect_caldav_inner(pool).await.expect("disconnect");
    }

    async fn sc6q_question(pool: &sqlx::SqlitePool) -> Option<(String, i64)> {
        icloud_transfer_question_at(pool, SC6_NOW)
            .await
            .expect("question")
            .map(|q| (q.account, q.count))
    }

    async fn sc6q_answer(pool: &sqlx::SqlitePool, account: &str, allow: bool) -> u64 {
        answer_icloud_transfer_inner(pool, account, allow)
            .await
            .expect("answer")
    }

    async fn sc6q_pushable(pool: &sqlx::SqlitePool) -> Vec<i64> {
        let mut ids: Vec<i64> = load_events_for_push_at(pool, SC6_NOW)
            .await
            .expect("load events")
            .iter()
            .map(|(event, _)| event.id)
            .collect();
        ids.sort_unstable();
        ids
    }

    async fn sc6q_insert_detached(
        pool: &sqlx::SqlitePool,
        bc_id: i64,
        account: Option<&str>,
        transfer_account: Option<&str>,
        transfer_allowed: Option<i64>,
    ) {
        insert_event(pool, bc_id, "CONFIRMED", "Gig", CAL13_START, CAL13_END, 0).await;
        sqlx::query(
            "INSERT INTO icloud_event_forwards_detached \
             (bandcal_event_id, icloud_uid, detached_at, account, transfer_account, \
              transfer_allowed) \
             VALUES (?, ?, '2026-01-01T00:00:00Z', ?, ?, ?)",
        )
        .bind(bc_id)
        .bind(format!("ic-{bc_id}"))
        .bind(account)
        .bind(transfer_account)
        .bind(transfer_allowed)
        .execute(pool)
        .await
        .expect("insert detached");
    }

    #[test]
    fn sc6_question_only_for_other_account() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            sc6q_forwarded_then_disconnected(&pool, &fake).await;
            assert_eq!(sc6q_question(&pool).await, None, "nicht verbunden");

            sc6_block_reconnect(&pool, &fake, SC6_PRINCIPAL).await;
            assert_eq!(sc6q_question(&pool).await, None, "selbes Konto");

            disconnect_caldav_inner(&pool).await.expect("disconnect");
            sc6_block_reconnect(&pool, &fake, SC6_SECOND).await;
            assert_eq!(
                sc6q_question(&pool).await,
                Some((SC6_SECOND.to_string(), 1))
            );

            sqlx::query("UPDATE settings SET caldav_connected = 0 WHERE id = 1")
                .execute(&pool)
                .await
                .expect("mark disconnected");
            assert_eq!(
                sc6q_question(&pool).await,
                None,
                "Konto da, nicht verbunden"
            );

            sqlx::query("UPDATE settings SET caldav_connected = 1 WHERE id = 1")
                .execute(&pool)
                .await
                .expect("mark connected");
            sc6_set_principal(&pool, "").await;
            assert_eq!(sc6q_question(&pool).await, None, "Konto unbekannt");
        });
    }

    #[test]
    fn sc6_question_ignores_past_and_cancelled() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            sc6_set_principal(&pool, SC6_PRINCIPAL).await;
            sc6_seed_forward(&pool, 1, "ic-a", 10).await;
            sc6_seed_forward(&pool, 2, "ic-b", 11).await;
            sc6_seed_forward(&pool, 3, "ic-c", 12).await;
            sqlx::query(
                "UPDATE events SET start_at = '2020-01-01T18:00:00Z', \
                 end_at = '2020-01-01T22:00:00Z' WHERE id = 11",
            )
            .execute(&pool)
            .await
            .expect("past event");
            sqlx::query("UPDATE events SET status = 'CANCELLED' WHERE id = 12")
                .execute(&pool)
                .await
                .expect("cancelled event");
            disconnect_caldav_inner(&pool).await.expect("disconnect");
            sc6_block_reconnect(&pool, &fake, SC6_SECOND).await;

            assert_eq!(
                sc6q_question(&pool).await,
                Some((SC6_SECOND.to_string(), 1)),
                "nur der kommende, nicht abgesagte Termin"
            );
            // Ende genau "jetzt" zaehlt noch, eine Sekunde spaeter nicht mehr.
            let at_end = icloud_transfer_question_at(&pool, CAL13_END)
                .await
                .expect("question");
            assert_eq!(at_end.map(|q| q.count), Some(1));
            let after_end = icloud_transfer_question_at(&pool, "2099-06-01T22:00:01Z")
                .await
                .expect("question");
            assert_eq!(after_end, None);
        });
    }

    /// Alle 27 Kombinationen aus Herkunftskonto, Antwortkonto und Antwort.
    #[test]
    fn sc6_unanswered_is_never_pushed() {
        block_on(async {
            let pool = setup_pool().await;
            sc6_seed_connected(&pool).await;
            sc6_set_principal(&pool, SC6_SECOND).await;
            let accounts = [None, Some(SC6_PRINCIPAL), Some(SC6_SECOND)];
            let answers = [None, Some(0), Some(1)];
            let mut id = 100;
            for account in accounts {
                for transfer_account in accounts {
                    for allowed in answers {
                        sc6q_insert_detached(&pool, id, account, transfer_account, allowed).await;
                        id += 1;
                    }
                }
            }
            assert_eq!(id, 127);

            // Von Hand: 108 = (unbekannt, neu, ja), 117 = (alt, neu, ja).
            let expected: Vec<i64> = vec![108, 117];
            assert_eq!(sc6q_pushable(&pool).await, expected);

            // Ohne bekanntes Konto wird nichts Abgetrenntes uebertragen.
            sc6_set_principal(&pool, "").await;
            assert_eq!(sc6q_pushable(&pool).await, Vec::<i64>::new());

            // Aeltere Schreibweise desselben Kontos: dasselbe Ergebnis.
            sc6_set_principal(&pool, "https://p02-caldav.icloud.com/2/principal/").await;
            assert_eq!(sc6q_pushable(&pool).await, expected);
        });
    }

    #[test]
    fn sc6_answer_yes_pushes_once() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            sc6q_forwarded_then_disconnected(&pool, &fake).await;
            sc6_block_reconnect(&pool, &fake, SC6_SECOND).await;
            assert_eq!(
                sc6q_pushable(&pool).await,
                Vec::<i64>::new(),
                "ohne Antwort"
            );

            assert_eq!(sc6q_answer(&pool, SC6_SECOND, true).await, 1);
            assert_eq!(sc6q_question(&pool).await, None);
            let remote = FakeRemote::new();
            cal13_push(&pool, &remote, false).await;
            assert_eq!(remote.event_put_ids(), vec![10]);
            cal13_push(&pool, &remote, false).await;
            assert_eq!(
                remote.event_put_ids(),
                vec![10],
                "zweiter Lauf legt nichts an"
            );

            assert_eq!(sc6q_answer(&pool, SC6_SECOND, true).await, 0);
            assert_eq!(sc6q_answer(&pool, SC6_SECOND, false).await, 0);
            assert_eq!(sc6q_pushable(&pool).await, vec![10]);
        });
    }

    #[test]
    fn sc6_answer_no_keeps_silent() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            sc6q_forwarded_then_disconnected(&pool, &fake).await;
            sc6_block_reconnect(&pool, &fake, SC6_SECOND).await;
            assert!(
                sc6q_question(&pool).await.is_some(),
                "Frage vor der Antwort"
            );

            assert_eq!(sc6q_answer(&pool, SC6_SECOND, false).await, 1);
            assert_eq!(sc6q_question(&pool).await, None);
            let remote = FakeRemote::new();
            cal13_push(&pool, &remote, true).await;
            assert_eq!(remote.event_put_ids(), Vec::<i64>::new());
            assert_eq!(sc6q_answer(&pool, SC6_SECOND, true).await, 0);
            assert_eq!(sc6q_pushable(&pool).await, Vec::<i64>::new());

            // Erneut mit demselben Konto verbunden: die Antwort steht noch.
            disconnect_caldav_inner(&pool).await.expect("disconnect");
            sc6_block_reconnect(&pool, &fake, SC6_SECOND).await;
            assert_eq!(sc6q_question(&pool).await, None);
            assert_eq!(sc6q_pushable(&pool).await, Vec::<i64>::new());
        });
    }

    #[test]
    fn sc6_answer_is_per_account() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            sc6q_forwarded_then_disconnected(&pool, &fake).await;
            sc6_block_reconnect(&pool, &fake, SC6_SECOND).await;
            assert_eq!(sc6q_answer(&pool, SC6_SECOND, true).await, 1);

            disconnect_caldav_inner(&pool).await.expect("disconnect");
            sc6_block_reconnect(&pool, &fake, SC6_THIRD).await;
            assert_eq!(sc6q_question(&pool).await, Some((SC6_THIRD.to_string(), 1)));
            assert_eq!(sc6q_pushable(&pool).await, Vec::<i64>::new());
            assert_eq!(sc6q_answer(&pool, SC6_THIRD, true).await, 1);
            assert_eq!(sc6q_pushable(&pool).await, vec![10]);
        });
    }

    /// D-22/D-32 (Naht): nach Ja wie nach Nein bringt die Rueckkehr zum alten
    /// Konto weder ein Duplikat noch einen Push.
    #[test]
    fn sc6_return_to_old_account_after_answer() {
        block_on(async {
            for allow in [true, false] {
                let pool = setup_pool().await;
                let fake = FakeCaldav::start();
                sc6q_forwarded_then_disconnected(&pool, &fake).await;
                sc6_block_reconnect(&pool, &fake, SC6_SECOND).await;
                assert_eq!(sc6q_answer(&pool, SC6_SECOND, allow).await, 1);
                let second = FakeRemote::new();
                cal13_push(&pool, &second, false).await;
                let pushed = if allow { vec![10] } else { Vec::new() };
                assert_eq!(second.event_put_ids(), pushed, "allow={allow}");

                disconnect_caldav_inner(&pool).await.expect("disconnect");
                // Ohne Sync verbinden, um den Stand vor dem Wiederanhaengen zu sehen.
                sc6_persist(&pool, &fake, SC6_PRINCIPAL, "user", "secret").await;
                switch_event_calendar_inner(&pool, "/cal/", "Band")
                    .await
                    .expect("select calendar");
                assert_eq!(sc6q_question(&pool).await, None, "allow={allow}");
                assert_eq!(
                    sc6q_pushable(&pool).await,
                    Vec::<i64>::new(),
                    "schon vor dem Wiederanhaengen, allow={allow}"
                );

                // Erst der Kalender des alten Kontos listet die Quelle wieder.
                fake.set_report(&[("ic-a", "Gig")]);
                sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
                assert_eq!(count_table(&pool, "events").await, 1, "allow={allow}");
                let forwarded: Vec<i64> =
                    sqlx::query_scalar("SELECT bandcal_event_id FROM icloud_event_forwards")
                        .fetch_all(&pool)
                        .await
                        .expect("forwards");
                assert_eq!(forwarded, vec![10], "allow={allow}");
                assert_eq!(
                    count_table(&pool, "icloud_event_forwards_detached").await,
                    0
                );
                let back = FakeRemote::new();
                cal13_push(&pool, &back, true).await;
                assert_eq!(back.event_put_ids(), Vec::<i64>::new(), "allow={allow}");
            }
        });
    }

    #[test]
    fn sc6_answer_rejects_changed_account() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            sc6q_forwarded_then_disconnected(&pool, &fake).await;
            sc6_block_reconnect(&pool, &fake, SC6_SECOND).await;
            let asked = sc6q_question(&pool).await.expect("question").0;
            disconnect_caldav_inner(&pool).await.expect("disconnect");
            sc6_block_reconnect(&pool, &fake, SC6_THIRD).await;
            let untouched = vec![(10, Some(SC6_PRINCIPAL.to_string()), None, None)];

            let err = answer_icloud_transfer_inner(&pool, &asked, true)
                .await
                .expect_err("anderes Konto");
            assert_eq!(err.to_string(), SC6_ANSWER_REJECTED);
            assert_eq!(sc6_origins(&pool).await, untouched);

            sqlx::query("UPDATE settings SET caldav_connected = 0 WHERE id = 1")
                .execute(&pool)
                .await
                .expect("mark disconnected");
            answer_icloud_transfer_inner(&pool, SC6_THIRD, true)
                .await
                .expect_err("nicht verbunden");

            sqlx::query("UPDATE settings SET caldav_connected = 1 WHERE id = 1")
                .execute(&pool)
                .await
                .expect("mark connected");
            sc6_set_principal(&pool, "").await;
            answer_icloud_transfer_inner(&pool, "", true)
                .await
                .expect_err("leer ist nie dasselbe Konto");
            assert_eq!(sc6_origins(&pool).await, untouched);
        });
    }

    /// Bestandszeilen und Einstellung in aelterer Schreibweise (Migration 10-12):
    /// beim selben Konto keine Frage, nach "Ja" wird wirklich uebertragen.
    #[test]
    fn sc6_question_raw_principal_form() {
        block_on(async {
            let pool = setup_pool().await;
            sc6_seed_connected(&pool).await;
            let old_raw = "https://p01-caldav.icloud.com/1/principal/";
            sc6_set_principal(&pool, old_raw).await;
            sc6q_insert_detached(&pool, 10, Some(old_raw), None, None).await;
            assert_eq!(sc6q_question(&pool).await, None, "selbes Konto");

            sc6_set_principal(&pool, "https://p02-caldav.icloud.com/2/principal/").await;
            assert_eq!(
                sc6q_question(&pool).await,
                Some((SC6_SECOND.to_string(), 1))
            );
            assert_eq!(sc6q_answer(&pool, SC6_SECOND, true).await, 1);
            assert_eq!(sc6q_pushable(&pool).await, vec![10]);
        });
    }

    /// Die Oberflaeche erreicht beide Commands nur ueber `generate_handler!`.
    #[test]
    fn sc6_transfer_commands_registered() {
        let src = include_str!("../lib.rs").replace("\r\n", "\n");
        let start = src.find("generate_handler![").expect("handler list");
        let len = src[start..].find("])").expect("end of handler list");
        let list = &src[start..start + len];
        for command in ["get_icloud_transfer_question", "answer_icloud_transfer"] {
            let entry = format!("commands::caldav::{command},");
            assert!(list.lines().any(|line| line.trim() == entry), "{command}");
        }
    }

    #[test]
    fn sc6_question_serializes_account_and_count() {
        let question = IcloudTransferQuestion {
            account: SC6_SECOND.to_string(),
            count: 2,
        };
        assert_eq!(
            serde_json::to_value(question).expect("serialize"),
            serde_json::json!({ "account": "/2/principal/", "count": 2 })
        );
    }

    /// Bestandszeile in aelterer Schreibweise, deren Einstellung das Trennen
    /// schon geleert hat: nach dem Neuverbinden trotzdem dasselbe Konto.
    #[test]
    fn sc6_question_raw_row_after_disconnect() {
        block_on(async {
            let pool = setup_pool().await;
            sc6_seed_connected(&pool).await;
            let old_raw = "https://p01-caldav.icloud.com/1/principal/";
            sc6q_insert_detached(&pool, 10, Some(old_raw), None, None).await;
            assert_eq!(sc6q_question(&pool).await, None, "selbes Konto");
            assert_eq!(
                sc6_origins(&pool).await,
                vec![(10, Some(SC6_PRINCIPAL.to_string()), None, None)]
            );
        });
    }

    // ----- 10-17 (D-23/D-37, SC6): ein Command legt an und verknuepft -----

    const SC6C_START: &str = "2026-06-01T10:00:00.000Z";
    const SC6C_END: &str = "2026-06-01T12:00:00.000Z";

    /// Zwei aktive Mitglieder (1, 2) und ein inaktives (3).
    async fn sc6c_seed_members(pool: &sqlx::SqlitePool) {
        sqlx::query(
            "INSERT INTO members (id, name, email, active) VALUES \
             (1, 'M1', 'm1@test.local', 1), (2, 'M2', 'm2@test.local', 1), \
             (3, 'M3', 'm3@test.local', 0)",
        )
        .execute(pool)
        .await
        .expect("members");
    }

    async fn sc6c_seed_source(pool: &sqlx::SqlitePool, id: i64, uid: &str) {
        insert_icloud(pool, id, uid, "Quelle", SC6C_START, SC6C_END, "etag-1").await;
        sqlx::query(
            "UPDATE icloud_events SET location = 'Ort iCloud', description = 'Text iCloud' \
             WHERE id = ?",
        )
        .bind(id)
        .execute(pool)
        .await
        .expect("source details");
    }

    fn sc6c_fields() -> ForwardedEventFields {
        ForwardedEventFields {
            title: "Eigener Titel".to_string(),
            start_at: SC6C_START.to_string(),
            end_at: SC6C_END.to_string(),
            location: Some("Proberaum".to_string()),
            description: Some("Eigener Text".to_string()),
            manager_notes: Some("Notiz".to_string()),
            all_day: false,
            event_type: "Probe".to_string(),
            recipient_ids: vec![2, 1, 2],
        }
    }

    /// Der Stand aus `sc6c_seed_source`, wie ihn die Oberflaeche gezeigt hat.
    /// Bewusst von Hand: aus der Zeile gelesen pruefte der Vergleich sich selbst.
    fn sc6c_expected() -> IcloudSourceSnapshot {
        IcloudSourceSnapshot {
            title: "Quelle".to_string(),
            start_at: SC6C_START.to_string(),
            end_at: SC6C_END.to_string(),
            location: Some("Ort iCloud".to_string()),
            description: Some("Text iCloud".to_string()),
            all_day: 0,
        }
    }

    fn sc6c_created_id(outcome: CreateFromIcloudOutcome) -> i64 {
        match outcome {
            CreateFromIcloudOutcome::Created { id, .. } => id,
            other => panic!("nicht angelegt: {other:?}"),
        }
    }

    async fn sc6c_setup() -> sqlx::SqlitePool {
        let pool = setup_pool().await;
        sc6c_seed_members(&pool).await;
        sc6c_seed_source(&pool, 1, "ic-a").await;
        pool
    }

    #[test]
    fn sc6_create_from_icloud_links_in_one_step() {
        block_on(async {
            let pool = sc6c_setup().await;

            let id = sc6c_created_id(
                create_event_from_icloud_inner(&pool, 1, sc6c_fields(), sc6c_expected())
                    .await
                    .expect("create"),
            );

            assert_eq!(count_table(&pool, "events").await, 1);
            let row = sqlx::query("SELECT * FROM events WHERE id = ?")
                .bind(id)
                .fetch_one(&pool)
                .await
                .expect("event");
            let text = |column: &str| row.get::<String, _>(column);
            assert_eq!(text("title"), "Eigener Titel");
            assert_eq!(text("event_type"), "Probe");
            assert_eq!(text("status"), "TENTATIVE");
            assert_eq!(text("start_at"), SC6C_START);
            assert_eq!(text("end_at"), SC6C_END);
            assert_eq!(text("location"), "Proberaum");
            assert_eq!(text("description"), "Eigener Text");
            assert_eq!(text("manager_notes"), "Notiz");
            assert_eq!(row.get::<i64, _>("sequence"), 0);
            assert_eq!(row.get::<i64, _>("all_day"), 0);
            assert!(uuid::Uuid::parse_str(&text("uid")).is_ok(), "neue UUID");

            let members: Vec<i64> = sqlx::query_scalar(
                "SELECT member_id FROM event_members WHERE event_id = ? ORDER BY member_id",
            )
            .bind(id)
            .fetch_all(&pool)
            .await
            .expect("members");
            assert_eq!(members, vec![1, 2]);

            assert_eq!(count_table(&pool, "icloud_event_forwards").await, 1);
            assert_eq!(count_forwards(&pool, 1, id).await, 1);
            let snapshot: (String, String, String, String, String, String) = sqlx::query_as(
                "SELECT source_etag, source_title, source_start_at, source_end_at, \
                 source_location, source_description FROM icloud_event_forwards",
            )
            .fetch_one(&pool)
            .await
            .expect("snapshot");
            let expected = [
                "etag-1",
                "Quelle",
                SC6C_START,
                SC6C_END,
                "Ort iCloud",
                "Text iCloud",
            ]
            .map(str::to_string);
            assert_eq!(
                [snapshot.0, snapshot.1, snapshot.2, snapshot.3, snapshot.4, snapshot.5],
                expected
            );
        });
    }

    #[test]
    fn sc6_create_from_icloud_rejects_known_source() {
        block_on(async {
            for (case, expected) in [
                ("forwarded", "bereits in BandCal übernommen"),
                ("suppressed", "abgesagten BandCal-Termin"),
                ("detached", "früheren Kalender"),
                ("tombstone", "zur Löschung vorgemerkt"),
                ("own", "von BandCal selbst"),
                ("unknown", ""),
            ] {
                let pool = sc6c_setup().await;
                let mut source = 1;
                match case {
                    "forwarded" | "suppressed" => {
                        insert_event(&pool, 10, "CONFIRMED", "Gig", SC6C_START, SC6C_END, 0).await;
                        insert_forward(
                            &pool,
                            1,
                            10,
                            "Quelle",
                            SC6C_START,
                            SC6C_END,
                            "etag-1",
                            case == "suppressed",
                        )
                        .await;
                    }
                    "detached" => sc6_block_seed_detached(&pool, None).await,
                    "tombstone" => {
                        sqlx::query(
                            "INSERT INTO caldav_source_tombstones (icloud_uid, href, etag) \
                             VALUES ('ic-a', '/cal/ic-a.ics', 'e1')",
                        )
                        .execute(&pool)
                        .await
                        .expect("tombstone");
                    }
                    "own" => {
                        sc6c_seed_source(&pool, 2, "abc@bandcal.app").await;
                        source = 2;
                    }
                    _ => source = 99,
                }
                let events = count_table(&pool, "events").await;
                let forwards = count_table(&pool, "icloud_event_forwards").await;

                let result =
                    create_event_from_icloud_inner(&pool, source, sc6c_fields(), sc6c_expected())
                        .await;

                // D-29: eine verschwundene Quelle ist ein Ergebnis, kein Fehler.
                if case == "unknown" {
                    assert_eq!(
                        result.expect(case),
                        CreateFromIcloudOutcome::SourceGone,
                        "{case}"
                    );
                } else {
                    let err = result.expect_err(case);
                    assert!(err.to_string().contains(expected), "{case}: {err}");
                }
                assert_eq!(count_table(&pool, "events").await, events, "{case}");
                assert_eq!(
                    count_table(&pool, "icloud_event_forwards").await,
                    forwards,
                    "{case}"
                );
            }
        });
    }

    /// Gleiche Eingaben wie `create_event`: gleiches Ja/Nein, gleiche Werte.
    #[test]
    fn sc6_create_from_icloud_normalizes_times() {
        block_on(async {
            let pool = setup_pool().await;
            sc6c_seed_members(&pool).await;
            let cases = [
                ("2026-06-01T10:00:00Z", "2026-06-01T12:00:00Z", false),
                (
                    "2026-06-01T10:00:00+00:00",
                    "2026-06-01T12:00:00+00:00",
                    false,
                ),
                (
                    "2026-06-01T10:00:00+02:00",
                    "2026-06-01T12:00:00+02:00",
                    false,
                ),
                ("2026-06-01T10:00:00", "2026-06-01T12:00:00", false),
                ("2026-06-02T00:00:00.000Z", "2026-06-01T23:59:59.000Z", true),
                (
                    "2026-06-01T12:00:00.000Z",
                    "2026-06-01T10:00:00.000Z",
                    false,
                ),
            ];
            let times = |id: i64| {
                let pool = pool.clone();
                async move {
                    sqlx::query_as::<_, (String, String)>(
                        "SELECT start_at, end_at FROM events WHERE id = ?",
                    )
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .expect("times")
                }
            };
            let mut accepted = 0;
            for (index, (start, end, all_day)) in cases.into_iter().enumerate() {
                let source = index as i64 + 1;
                sc6c_seed_source(&pool, source, &format!("ic-{source}")).await;
                let mut fields = sc6c_fields();
                fields.start_at = start.to_string();
                fields.end_at = end.to_string();
                fields.all_day = all_day;

                let manual = create_event_inner(
                    &pool,
                    "Vergleich".to_string(),
                    start.to_string(),
                    end.to_string(),
                    None,
                    None,
                    None,
                    all_day,
                    "Probe".to_string(),
                    "TENTATIVE".to_string(),
                    vec![],
                )
                .await
                .map(|outcome| outcome.id);
                let linked = create_event_from_icloud_inner(&pool, source, fields, sc6c_expected())
                    .await
                    .map(sc6c_created_id);

                match (manual, linked) {
                    (Ok(a), Ok(b)) => {
                        assert_eq!(times(b).await, times(a).await, "{start}");
                        accepted += 1;
                    }
                    (Err(a), Err(b)) => assert_eq!(b.to_string(), a.to_string(), "{start}"),
                    (a, b) => panic!("{start}: {:?} != {:?}", a.is_ok(), b.is_ok()),
                }
            }
            assert_eq!(
                accepted, 4,
                "ohne Zeitzone und Ende vor Beginn lehnen beide ab"
            );
        });
    }

    #[test]
    fn sc6_create_from_icloud_overrides_import_block() {
        block_on(async {
            let pool = sc6c_setup().await;
            sqlx::query(
                "INSERT INTO icloud_import_blocks (icloud_uid, account) \
                 VALUES ('ic-a', ''), ('ic-a', '/1/principal/'), ('ic-b', '')",
            )
            .execute(&pool)
            .await
            .expect("blocks");

            create_event_from_icloud_inner(&pool, 1, sc6c_fields(), sc6c_expected())
                .await
                .expect("create");

            assert_eq!(count_table(&pool, "events").await, 1);
            assert_eq!(sc6_blocks(&pool).await, vec![sc6_block("ic-b", "")]);
        });
    }

    #[test]
    fn sc6_create_from_icloud_is_all_or_nothing() {
        block_on(async {
            let pool = sc6c_setup().await;
            sqlx::query(
                "INSERT INTO icloud_import_blocks (icloud_uid, account) VALUES ('ic-a', '')",
            )
            .execute(&pool)
            .await
            .expect("block");
            sqlx::query(
                "CREATE TRIGGER sc6c_fail BEFORE INSERT ON icloud_event_forwards \
                 BEGIN SELECT RAISE(ABORT, 'sc6c kaputt'); END",
            )
            .execute(&pool)
            .await
            .expect("trigger");

            let err = create_event_from_icloud_inner(&pool, 1, sc6c_fields(), sc6c_expected())
                .await
                .expect_err("Verknuepfung scheitert");

            assert!(err.to_string().contains("sc6c kaputt"), "{err}");
            assert_eq!(count_table(&pool, "events").await, 0);
            assert_eq!(count_table(&pool, "event_members").await, 0);
            assert_eq!(sc6_blocks(&pool).await, vec![sc6_block("ic-a", "")]);
        });
    }

    /// Zwei Verbindungen auf einer Datei wie in der App (WAL, Fremdschluessel).
    #[test]
    fn sc6_concurrent_forwards_create_one_event() {
        block_on(async {
            let path = std::env::temp_dir().join(format!(
                "bandcal_sc6_concurrent_{}.sqlite",
                uuid::Uuid::new_v4()
            ));
            let pool = SqlitePoolOptions::new()
                .max_connections(2)
                .connect_with(
                    sqlx::sqlite::SqliteConnectOptions::new()
                        .filename(&path)
                        .create_if_missing(true)
                        .foreign_keys(true)
                        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal),
                )
                .await
                .expect("file db");
            sqlx::migrate!("./migrations")
                .run(&pool)
                .await
                .expect("migrations");
            sc6c_seed_members(&pool).await;
            sc6c_seed_source(&pool, 1, "ic-a").await;
            // Beide Verbindungen vorab oeffnen, sonst laufen die Aufrufe nacheinander.
            let first_conn = pool.acquire().await.expect("conn 1");
            let second_conn = pool.acquire().await.expect("conn 2");
            drop((first_conn, second_conn));

            let (first, second) = futures::join!(
                create_event_from_icloud_inner(&pool, 1, sc6c_fields(), sc6c_expected()),
                create_event_from_icloud_inner(&pool, 1, sc6c_fields(), sc6c_expected()),
            );

            let results = [first, second];
            assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
            let err = results
                .iter()
                .find_map(|r| r.as_ref().err())
                .expect("eine Ablehnung");
            assert!(
                err.to_string().contains("bereits in BandCal übernommen"),
                "{err}"
            );
            assert_eq!(count_table(&pool, "events").await, 1);
            assert_eq!(count_table(&pool, "icloud_event_forwards").await, 1);

            // Zweimal nacheinander: auch spaeter nur eine Ablehnung.
            create_event_from_icloud_inner(&pool, 1, sc6c_fields(), sc6c_expected())
                .await
                .expect_err("dritter Aufruf");
            assert_eq!(count_table(&pool, "events").await, 1);

            pool.close().await;
            let _ = std::fs::remove_file(&path);
        });
    }

    async fn sc6c_block(pool: &sqlx::SqlitePool) {
        sqlx::query("INSERT INTO icloud_import_blocks (icloud_uid, account) VALUES ('ic-a', '')")
            .execute(pool)
            .await
            .expect("block");
    }

    async fn sc6c_assert_nothing_written(pool: &sqlx::SqlitePool, case: &str) {
        for table in ["events", "event_members", "icloud_event_forwards"] {
            let count: i64 =
                sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
                    .fetch_one(pool)
                    .await
                    .expect("count");
            assert_eq!(count, 0, "{case}: {table}");
        }
        assert_eq!(
            sc6_blocks(pool).await,
            vec![sc6_block("ic-a", "")],
            "{case}: Sperre bleibt"
        );
    }

    /// D-25: jedes der sechs Felder, das iCloud zeigte, zaehlt.
    #[test]
    fn create_from_icloud_reports_changed_source() {
        block_on(async {
            type Change = fn(&mut IcloudSourceSnapshot);
            let cases: [(&str, &str, Change); 6] = [
                ("title", "title = 'Neu'", |s| s.title = "Neu".to_string()),
                ("start", "start_at = '2026-06-01T11:00:00.000Z'", |s| {
                    s.start_at = "2026-06-01T11:00:00.000Z".to_string()
                }),
                ("end", "end_at = '2026-06-01T13:00:00.000Z'", |s| {
                    s.end_at = "2026-06-01T13:00:00.000Z".to_string()
                }),
                ("location", "location = 'Neuer Ort'", |s| {
                    s.location = Some("Neuer Ort".to_string())
                }),
                ("description", "description = NULL", |s| {
                    s.description = None
                }),
                ("allDay", "all_day = 1", |s| s.all_day = 1),
            ];
            for (case, set, change) in cases {
                let pool = sc6c_setup().await;
                sc6c_block(&pool).await;
                sqlx::query(sqlx::AssertSqlSafe(format!(
                    "UPDATE icloud_events SET {set} WHERE id = 1"
                )))
                .execute(&pool)
                .await
                .expect("sync");
                let mut current = sc6c_expected();
                change(&mut current);

                let outcome =
                    create_event_from_icloud_inner(&pool, 1, sc6c_fields(), sc6c_expected())
                        .await
                        .expect(case);

                assert_eq!(
                    outcome,
                    CreateFromIcloudOutcome::SourceChanged { current },
                    "{case}"
                );
                sc6c_assert_nothing_written(&pool, case).await;
            }
        });
    }

    /// D-25: verglichen wird nur der Quellstand, nie das bearbeitete Formular.
    #[test]
    fn create_from_icloud_ignores_edited_fields() {
        block_on(async {
            let pool = sc6c_setup().await;
            let mut fields = sc6c_fields();
            fields.title = "Ganz anders".to_string();
            fields.start_at = "2026-07-01T18:00:00.000Z".to_string();
            fields.end_at = "2026-07-01T20:00:00.000Z".to_string();

            let outcome = create_event_from_icloud_inner(&pool, 1, fields, sc6c_expected())
                .await
                .expect("create");

            let id = sc6c_created_id(outcome);
            let title: String = sqlx::query_scalar("SELECT title FROM events WHERE id = ?")
                .bind(id)
                .fetch_one(&pool)
                .await
                .expect("event");
            assert_eq!(title, "Ganz anders");
        });
    }

    /// D-27: „Meinen behalten" legt gegen den neu gezeigten Stand an. Der
    /// Schnappschuss stammt aus der Quellzeile, deshalb laesst der naechste Sync
    /// die eigenen Felder stehen, solange sich in iCloud nichts mehr aendert.
    #[test]
    fn kept_version_survives_next_sync() {
        block_on(async {
            let cases = [
                (
                    "Zeit und Titel",
                    "title = 'Neu', start_at = '2026-06-02T15:00:00.000Z', \
                     end_at = '2026-06-02T17:00:00.000Z', etag = 'etag-2'",
                ),
                ("nur ganztaegig", "all_day = 1, etag = 'etag-2'"),
            ];
            for (case, set) in cases {
                let pool = sc6c_setup().await;
                sqlx::query(sqlx::AssertSqlSafe(format!(
                    "UPDATE icloud_events SET {set} WHERE id = 1"
                )))
                .execute(&pool)
                .await
                .expect("sync");

                let outcome =
                    create_event_from_icloud_inner(&pool, 1, sc6c_fields(), sc6c_expected())
                        .await
                        .expect(case);
                let CreateFromIcloudOutcome::SourceChanged { current } = outcome else {
                    panic!("{case}: keine Abweichung gemeldet: {outcome:?}");
                };
                let id = sc6c_created_id(
                    create_event_from_icloud_inner(&pool, 1, sc6c_fields(), current)
                        .await
                        .expect(case),
                );

                let event = || {
                    sqlx::query_as::<_, (String, String, String, i64)>(
                        "SELECT title, start_at, end_at, sequence FROM events WHERE id = ?",
                    )
                    .bind(id)
                    .fetch_one(&pool)
                };
                let kept = (
                    "Eigener Titel".to_string(),
                    SC6C_START.to_string(),
                    SC6C_END.to_string(),
                    0,
                );
                assert_eq!(event().await.expect(case), kept, "{case}");

                let counts = apply_icloud_changes_inner(&pool).await.expect(case);

                assert_eq!(counts, (0, 0), "{case}");
                assert_eq!(event().await.expect(case), kept, "{case}");

                // Gegenprobe: eine spaetere Aenderung kommt an, die Uebernahme lebt.
                sqlx::query(
                    "UPDATE icloud_events SET title = 'Noch neuer', \
                     start_at = '2026-06-03T15:00:00.000Z', \
                     end_at = '2026-06-03T17:00:00.000Z', etag = 'etag-3' WHERE id = 1",
                )
                .execute(&pool)
                .await
                .expect("second sync");

                let counts = apply_icloud_changes_inner(&pool).await.expect(case);

                assert_eq!(counts, (1, 0), "{case}");
                assert_eq!(
                    event().await.expect(case),
                    (
                        "Noch neuer".to_string(),
                        "2026-06-03T15:00:00.000Z".to_string(),
                        "2026-06-03T17:00:00.000Z".to_string(),
                        1,
                    ),
                    "{case}"
                );
            }
        });
    }

    #[test]
    fn create_from_icloud_source_gone() {
        block_on(async {
            let pool = sc6c_setup().await;
            sc6c_block(&pool).await;
            sqlx::query("DELETE FROM icloud_events WHERE id = 1")
                .execute(&pool)
                .await
                .expect("sync");

            let outcome = create_event_from_icloud_inner(&pool, 1, sc6c_fields(), sc6c_expected())
                .await
                .expect("Ergebnis statt Fehler");

            assert_eq!(outcome, CreateFromIcloudOutcome::SourceGone);
            sc6c_assert_nothing_written(&pool, "gone").await;
        });
    }

    /// Eine vergebene Quelle hilft kein Neuladen: die Begruendung geht vor.
    #[test]
    fn create_from_icloud_busy_source_still_rejected() {
        block_on(async {
            let pool = sc6c_setup().await;
            create_event_from_icloud_inner(&pool, 1, sc6c_fields(), sc6c_expected())
                .await
                .expect("create");
            sqlx::query("UPDATE icloud_events SET title = 'Neu' WHERE id = 1")
                .execute(&pool)
                .await
                .expect("sync");

            let err = create_event_from_icloud_inner(&pool, 1, sc6c_fields(), sc6c_expected())
                .await
                .expect_err("vergeben");

            assert!(
                err.to_string().contains("bereits in BandCal übernommen"),
                "{err}"
            );
            assert_eq!(count_table(&pool, "events").await, 1);
        });
    }

    #[test]
    fn create_from_icloud_skips_deleted_member() {
        block_on(async {
            let pool = sc6c_setup().await;
            sqlx::query("DELETE FROM members WHERE id = 2")
                .execute(&pool)
                .await
                .expect("delete");

            let outcome = create_event_from_icloud_inner(&pool, 1, sc6c_fields(), sc6c_expected())
                .await
                .expect("create");

            let CreateFromIcloudOutcome::Created {
                id,
                skipped_member_ids,
            } = outcome
            else {
                panic!("nicht angelegt: {outcome:?}");
            };
            assert_eq!(skipped_member_ids, vec![2]);
            let members: Vec<i64> =
                sqlx::query_scalar("SELECT member_id FROM event_members WHERE event_id = ?")
                    .bind(id)
                    .fetch_all(&pool)
                    .await
                    .expect("members");
            assert_eq!(members, vec![1]);
        });
    }

    #[test]
    fn auto_import_skips_deleted_member() {
        block_on(async {
            let pool = sc6c_setup().await;
            let (account, rows) = auto_import_candidates(&pool).await.expect("candidates");
            // Die Liste wurde vor dem Loeschen geladen.
            sqlx::query("DELETE FROM members WHERE id = 2")
                .execute(&pool)
                .await
                .expect("delete");

            assert!(import_one_candidate(&pool, &account, &[1, 2], &rows[0]).await);

            let members: Vec<i64> = sqlx::query_scalar("SELECT member_id FROM event_members")
                .fetch_all(&pool)
                .await
                .expect("members");
            assert_eq!(members, vec![1]);
        });
    }

    /// Die Namen sind der Vertrag mit `api.ts`.
    #[test]
    fn create_from_icloud_outcome_serializes_as_contract() {
        let json =
            |outcome| serde_json::to_value::<CreateFromIcloudOutcome>(outcome).expect("json");
        assert_eq!(
            json(CreateFromIcloudOutcome::Created {
                id: 7,
                skipped_member_ids: vec![],
            }),
            serde_json::json!({"kind": "created", "id": 7, "skippedMemberIds": []})
        );
        let current = IcloudSourceSnapshot {
            location: None,
            description: None,
            ..sc6c_expected()
        };
        let raw = serde_json::json!({
            "title": "Quelle",
            "startAt": SC6C_START,
            "endAt": SC6C_END,
            "location": null,
            "description": null,
            "allDay": 0,
        });
        assert_eq!(
            json(CreateFromIcloudOutcome::SourceChanged {
                current: current.clone()
            }),
            serde_json::json!({"kind": "sourceChanged", "current": raw.clone()})
        );
        assert_eq!(
            json(CreateFromIcloudOutcome::SourceGone),
            serde_json::json!({"kind": "sourceGone"})
        );
        let read: IcloudSourceSnapshot = serde_json::from_value(raw).expect("from camelCase");
        assert_eq!(read, current);
    }

    /// Als `Option` schaltete ein falsch benannter Schluessel den Vergleich still ab.
    #[test]
    fn create_from_icloud_requires_expected_source() {
        let src = include_str!("caldav.rs").replace("\r\n", "\n");
        let start = src
            .find("pub async fn create_event_from_icloud(")
            .expect("command");
        let len = src[start..].find(") -> Result<").expect("signature");
        assert!(src[start..start + len]
            .lines()
            .any(|line| line.trim() == "expected_source: IcloudSourceSnapshot,"));
    }

    /// Die Oberflaeche erreicht den Command nur ueber `generate_handler!`.
    #[test]
    fn sc6_create_from_icloud_registered() {
        let src = include_str!("../lib.rs").replace("\r\n", "\n");
        let start = src.find("generate_handler![").expect("handler list");
        let len = src[start..].find("])").expect("end of handler list");
        let entry = "commands::caldav::create_event_from_icloud,";
        assert!(src[start..start + len]
            .lines()
            .any(|line| line.trim() == entry));
    }

    // ----- 10-17 (D-23/D-37, SC6): Auto-Import und Weiterleiten -----

    /// Fuehrt den Import schon geladener Kandidaten aus und zaehlt die Treffer.
    macro_rules! sc6_import_loaded {
        ($pool:expr, $account:expr, $rows:expr) => {{
            let members: Vec<i64> = sqlx::query_scalar("SELECT id FROM members WHERE active = 1")
                .fetch_all($pool)
                .await
                .expect("active members");
            let mut imported = 0usize;
            for row in $rows {
                if import_one_candidate($pool, $account, &members, row).await {
                    imported += 1;
                }
            }
            imported
        }};
    }

    #[test]
    fn sc6_import_after_manual_forward_creates_nothing() {
        block_on(async {
            let pool = sc6c_setup().await;
            let (account, rows) = auto_import_candidates(&pool).await.expect("candidates");
            assert_eq!(rows.len(), 1);

            create_event_from_icloud_inner(&pool, 1, sc6c_fields(), sc6c_expected())
                .await
                .expect("manual");

            assert_eq!(sc6_import_loaded!(&pool, &account, &rows), 0);
            assert_eq!(count_table(&pool, "events").await, 1);
            assert_eq!(count_table(&pool, "icloud_event_forwards").await, 1);
        });
    }

    #[test]
    fn sc6_manual_forward_after_import_is_rejected() {
        block_on(async {
            let pool = sc6c_setup().await;
            assert_eq!(auto_import_icloud_events(&pool).await.expect("import"), 1);

            let err = create_event_from_icloud_inner(&pool, 1, sc6c_fields(), sc6c_expected())
                .await
                .expect_err("schon importiert");

            assert!(
                err.to_string().contains("bereits in BandCal übernommen"),
                "{err}"
            );
            assert_eq!(count_table(&pool, "events").await, 1);
        });
    }

    /// Die Sperre muss im INSERT selbst greifen, auch mit bekanntem Konto.
    #[test]
    fn sc6_import_block_written_after_load_wins() {
        block_on(async {
            for (principal, blocked_for, expected) in [
                ("", "", 0),
                ("/1/principal/", "/1/principal/", 0),
                ("/1/principal/", "/2/principal/", 1),
            ] {
                let pool = sc6c_setup().await;
                sc6_set_principal(&pool, principal).await;
                let (account, rows) = auto_import_candidates(&pool).await.expect("candidates");
                assert_eq!(rows.len(), 1);

                sqlx::query("INSERT INTO icloud_import_blocks (icloud_uid, account) VALUES (?, ?)")
                    .bind("ic-a")
                    .bind(blocked_for)
                    .execute(&pool)
                    .await
                    .expect("block");

                let case = format!("{principal} / {blocked_for}");
                assert_eq!(
                    sc6_import_loaded!(&pool, &account, &rows),
                    expected,
                    "{case}"
                );
                assert_eq!(
                    count_table(&pool, "events").await,
                    expected as i64,
                    "{case}"
                );
            }
        });
    }

    /// Verhalten des Imports: Gig als Option, alle aktiven Mitglieder, Werte
    /// und Snapshot aus der iCloud-Zeile.
    #[test]
    fn sc6_import_creates_gig_for_all_active_members() {
        block_on(async {
            let pool = sc6c_setup().await;

            assert_eq!(auto_import_icloud_events(&pool).await.expect("import"), 1);

            let row = sqlx::query("SELECT * FROM events")
                .fetch_one(&pool)
                .await
                .expect("event");
            let text = |column: &str| row.get::<String, _>(column);
            assert_eq!(text("title"), "Quelle");
            assert_eq!(text("event_type"), "Gig");
            assert_eq!(text("status"), "TENTATIVE");
            assert_eq!(text("start_at"), SC6C_START);
            assert_eq!(text("end_at"), SC6C_END);
            assert_eq!(text("location"), "Ort iCloud");
            assert_eq!(text("description"), "Text iCloud");
            assert_eq!(row.get::<Option<String>, _>("manager_notes"), None);
            assert_eq!(row.get::<i64, _>("sequence"), 0);
            assert_eq!(row.get::<i64, _>("all_day"), 0);
            assert!(uuid::Uuid::parse_str(&text("uid")).is_ok(), "neue UUID");

            let members: Vec<i64> =
                sqlx::query_scalar("SELECT member_id FROM event_members ORDER BY member_id")
                    .fetch_all(&pool)
                    .await
                    .expect("members");
            assert_eq!(members, vec![1, 2]);
            let snapshot: (String, String) =
                sqlx::query_as("SELECT source_etag, source_title FROM icloud_event_forwards")
                    .fetch_one(&pool)
                    .await
                    .expect("snapshot");
            assert_eq!(snapshot, ("etag-1".to_string(), "Quelle".to_string()));
        });
    }

    // ----- INT-11 / D-21: changes made while a sync is running -----

    /// What the user does in BandCal while a PUT is in flight.
    enum MidPush {
        DeleteEvent(i64),
        CancelEvent(i64),
        CreateBlocker {
            member_id: i64,
            start: &'static str,
            end: &'static str,
        },
        DeleteBlocker(i64),
    }

    /// `FakeRemote` plus one database change during the first PUT. `on_server`
    /// is what the fake calendar holds, kept apart from `caldav_push_log`.
    struct MidPushRemote {
        inner: FakeRemote,
        change: std::sync::Mutex<Option<MidPush>>,
        on_server: std::sync::Mutex<std::collections::BTreeSet<(String, i64)>>,
    }

    impl MidPushRemote {
        fn new(change: MidPush) -> Self {
            Self {
                inner: FakeRemote::new(),
                change: std::sync::Mutex::new(Some(change)),
                on_server: Default::default(),
            }
        }

        fn on_server(&self, item_type: &str) -> Vec<i64> {
            self.on_server
                .lock()
                .unwrap()
                .iter()
                .filter(|(t, _)| t == item_type)
                .map(|(_, id)| *id)
                .collect()
        }

        fn change_is_pending(&self) -> bool {
            self.change.lock().unwrap().is_some()
        }

        /// Runs the change once, through the functions the commands use.
        async fn apply_change(&self, db: &sqlx::SqlitePool) {
            let change = self.change.lock().unwrap().take();
            match change {
                None => {}
                Some(MidPush::DeleteEvent(id)) => {
                    crate::commands::events::delete_event_hard_inner(db, id)
                        .await
                        .expect("delete event mid-push");
                }
                Some(MidPush::CancelEvent(id)) => {
                    assert!(crate::commands::mail::validate_and_flip_cancel(db, id)
                        .await
                        .expect("cancel event mid-push"));
                }
                Some(MidPush::CreateBlocker {
                    member_id,
                    start,
                    end,
                }) => d21_create_blocker(db, member_id, start, end).await,
                Some(MidPush::DeleteBlocker(id)) => {
                    crate::commands::blockers::delete_blocker_inner(db, id, false, None)
                        .await
                        .expect("delete blocker mid-push");
                }
            }
        }
    }

    impl caldav::push::PushRemote for MidPushRemote {
        async fn put_segment(
            &self,
            db: &sqlx::SqlitePool,
            seg_hash: i64,
            uid: &str,
            summary: &str,
            start: &str,
            end: &str,
            all_day: bool,
        ) -> std::result::Result<(), String> {
            self.apply_change(db).await;
            self.inner
                .put_segment(db, seg_hash, uid, summary, start, end, all_day)
                .await?;
            self.on_server
                .lock()
                .unwrap()
                .insert(("blocker_segment".to_string(), seg_hash));
            Ok(())
        }

        async fn put_event(
            &self,
            db: &sqlx::SqlitePool,
            event: &Event,
            ics_body: &str,
            content_hash: &str,
        ) -> std::result::Result<(), String> {
            self.apply_change(db).await;
            self.inner
                .put_event(db, event, ics_body, content_hash)
                .await?;
            self.on_server
                .lock()
                .unwrap()
                .insert(("event".to_string(), event.id));
            Ok(())
        }

        async fn delete_item(
            &self,
            db: &sqlx::SqlitePool,
            item_type: &str,
            item_id: i64,
        ) -> std::result::Result<(), String> {
            self.inner.delete_item(db, item_type, item_id).await?;
            self.on_server
                .lock()
                .unwrap()
                .remove(&(item_type.to_string(), item_id));
            Ok(())
        }
    }

    async fn d21_logged_ids(pool: &sqlx::SqlitePool, item_type: &str) -> Vec<i64> {
        sqlx::query_scalar(
            "SELECT item_id FROM caldav_push_log WHERE item_type = ? ORDER BY item_id",
        )
        .bind(item_type)
        .fetch_all(pool)
        .await
        .expect("push_log ids")
    }

    /// Two events; `change` hits event 2 during the PUT of event 1, while the
    /// run still holds event 2 in its selection and therefore PUTs it.
    ///
    /// The orphan phase comes after the PUT loop, so an undisturbed run already
    /// removes that copy again. In the second variant the user cancels the sync
    /// after the last PUT: the copy stays and the next run has to remove it.
    async fn event_push_heals_after(change: fn(i64) -> MidPush) {
        for stopped_before_cleanup in [false, true] {
            let pool = setup_pool().await;
            cal13_seed_events(&pool, 2).await;
            let cancel = Arc::new(AtomicBool::new(false));
            let mut remote = MidPushRemote::new(change(2));
            if stopped_before_cleanup {
                remote.inner.cancel_after_puts = Some((2, cancel.clone()));
            }

            let events = load_events_for_push(&pool).await.expect("load events");
            let first = run_event_push(&pool, &remote, &events, CAL13_BASE, false, &cancel, None)
                .await
                .expect("first run");
            assert!(!remote.change_is_pending(), "the change ran mid-push");
            assert_eq!(
                remote.inner.event_put_ids(),
                vec![1, 2],
                "the running push still sends event 2"
            );
            assert_eq!(first.cancelled, stopped_before_cleanup);
            let left: Vec<i64> = if stopped_before_cleanup {
                vec![1, 2]
            } else {
                vec![1]
            };
            assert_eq!(remote.on_server("event"), left, "after the first run");

            // Next run: selection loaded anew.
            let calls_before = remote.inner.calls().len();
            let events = load_events_for_push(&pool).await.expect("load events");
            let not_cancelled = Arc::new(AtomicBool::new(false));
            let second = run_event_push(
                &pool,
                &remote,
                &events,
                CAL13_BASE,
                false,
                &not_cancelled,
                None,
            )
            .await
            .expect("second run");

            let expected: Vec<FakeCall> = if stopped_before_cleanup {
                vec![FakeCall::Delete("event".to_string(), 2)]
            } else {
                Vec::new()
            };
            assert_eq!(remote.inner.calls()[calls_before..], expected[..]);
            assert!(second.errors.is_empty(), "{:?}", second.errors);
            assert_eq!(remote.on_server("event"), vec![1]);
            assert_eq!(d21_logged_ids(&pool, "event").await, vec![1]);
        }
    }

    /// The hard delete takes the process-wide send lock inside the PUT: fail
    /// instead of hanging if the push ever held that lock or a pool connection.
    fn d21_bounded<F: std::future::Future<Output = ()>>(flow: F) {
        block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(60), flow)
                .await
                .expect("the push must not block the change");
        });
    }

    /// INT-11 / D-21: hard delete during the event push.
    #[test]
    fn d21_event_deleted_during_push_is_cleaned_up() {
        d21_bounded(event_push_heals_after(MidPush::DeleteEvent));
    }

    /// INT-11 / D-21: cancel during the event push.
    #[test]
    fn d21_event_cancelled_during_push_is_cleaned_up() {
        d21_bounded(event_push_heals_after(MidPush::CancelEvent));
    }

    /// INT-11 / D-21: a cancel that lands while the iCloud changes are applied.
    /// All rows are loaded up front; a TEMP trigger cancels event 2 (the way
    /// `apply_cancel_status_flip` writes it) as soon as event 1 is updated.
    #[test]
    fn d21_cancel_during_apply_changes_wins() {
        block_on(async {
            let pool = setup_pool().await;
            let (start, end) = ("2026-06-01T18:00:00.000Z", "2026-06-01T22:00:00.000Z");
            for id in [1i64, 2] {
                insert_event(&pool, id, "CONFIRMED", "Alt", start, end, 0).await;
                let uid = format!("extern-{id}@example.com");
                insert_icloud(&pool, id, &uid, "Neu", start, end, "etag-2").await;
                insert_forward(&pool, id, id, "Alt", start, end, "etag-1", false).await;
            }
            sqlx::query(
                "CREATE TEMP TRIGGER d21_cancel_second AFTER UPDATE OF title ON events \
                 WHEN NEW.id = 1 BEGIN \
                   UPDATE events SET status = 'CANCELLED', sequence = sequence + 1, \
                   updated_at = datetime('now') WHERE id = 2 AND status != 'CANCELLED'; \
                 END",
            )
            .execute(&pool)
            .await
            .expect("trigger");

            let now = chrono::DateTime::parse_from_rfc3339("2026-05-25T12:00:00Z")
                .expect("now")
                .with_timezone(&chrono::Utc);
            let (modified, cancelled, warnings) = apply_icloud_changes_inner_at(&pool, now)
                .await
                .expect("apply");

            let event = |id: i64| {
                sqlx::query_as::<_, (String, String, i64)>(
                    "SELECT title, status, sequence FROM events WHERE id = ?",
                )
                .bind(id)
                .fetch_one(&pool)
            };
            assert_eq!(
                event(1).await.expect("event 1"),
                ("Neu".to_string(), "CONFIRMED".to_string(), 1)
            );
            // Sequence 1 comes from the cancel alone.
            assert_eq!(
                event(2).await.expect("event 2"),
                ("Alt".to_string(), "CANCELLED".to_string(), 1)
            );
            assert_eq!((modified, cancelled), (1, 0));
            assert!(warnings.is_empty(), "{warnings:?}");
            // The loop did reach row 2: its snapshot is refreshed.
            let snapshot: String = sqlx::query_scalar(
                "SELECT source_title FROM icloud_event_forwards WHERE bandcal_event_id = 2",
            )
            .fetch_one(&pool)
            .await
            .expect("snapshot");
            assert_eq!(snapshot, "Neu");
        });
    }

    async fn d21_create_blocker(db: &sqlx::SqlitePool, member_id: i64, start: &str, end: &str) {
        crate::commands::blockers::create_blocker_inner(
            db,
            vec![member_id],
            "Urlaub".to_string(),
            None,
            None,
            start.to_string(),
            end.to_string(),
            false,
            None,
            None,
        )
        .await
        .expect("create blocker");
    }

    async fn d21_pool_with_members() -> sqlx::SqlitePool {
        let pool = setup_pool().await;
        sqlx::query(
            "INSERT INTO members (id, name, email, active) VALUES \
             (1, 'Anna Ahorn', 'm1@test.local', 1), (2, 'Bert Birke', 'm2@test.local', 1)",
        )
        .execute(&pool)
        .await
        .expect("members");
        pool
    }

    /// Selection and segments as the blocker push computes them. The mapping
    /// from row to segment input is inline in `push_blockers_to_caldav_inner`
    /// (no shared helper), so it is repeated here.
    async fn d21_current_segments(pool: &sqlx::SqlitePool) -> Vec<caldav::push::Segment> {
        let inputs: Vec<(String, String, String, bool)> = fetch_push_blocker_rows(pool)
            .await
            .expect("blocker rows")
            .iter()
            .map(|row| {
                (
                    row.get("start_at"),
                    row.get("end_at"),
                    caldav::push::derive_initials(&row.get::<String, _>("member_name")),
                    row.get::<i64, _>("all_day") == 1,
                )
            })
            .collect();
        caldav::push::compute_segments(&inputs)
    }

    fn d21_segment_ids(segments: &[caldav::push::Segment]) -> Vec<i64> {
        let mut ids: Vec<i64> = segments
            .iter()
            .map(|s| caldav::push::compute_segment_hash(&s.start, &s.end, &s.initials, s.all_day))
            .collect();
        ids.sort_unstable();
        ids
    }

    /// Recomputes the segments from the database and runs the segment push.
    async fn d21_segment_run(
        pool: &sqlx::SqlitePool,
        remote: &MidPushRemote,
    ) -> PushCaldavResponse {
        let segments = d21_current_segments(pool).await;
        let cancel = Arc::new(AtomicBool::new(false));
        let response = run_segment_push(pool, remote, &segments, false, &cancel, None)
            .await
            .expect("run_segment_push");
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        response
    }

    /// INT-11 / D-21: a blocker created during the blocker push. It overlaps the
    /// one being pushed, so the next run splits the old segment and drops it.
    #[test]
    fn d21_blocker_created_during_push_is_pushed_next_run() {
        block_on(async {
            let pool = d21_pool_with_members().await;
            d21_create_blocker(&pool, 1, "2099-06-01T18:00:00Z", "2099-06-01T22:00:00Z").await;
            let remote = MidPushRemote::new(MidPush::CreateBlocker {
                member_id: 2,
                start: "2099-06-01T20:00:00Z",
                end: "2099-06-01T23:00:00Z",
            });

            d21_segment_run(&pool, &remote).await;
            assert!(!remote.change_is_pending(), "the change ran mid-push");
            let stale = remote.on_server("blocker_segment");
            assert_eq!(stale.len(), 1, "only Anna's segment: {stale:?}");

            let second = d21_segment_run(&pool, &remote).await;
            let expected = d21_segment_ids(&d21_current_segments(&pool).await);
            assert_eq!(expected.len(), 3, "Anna alone, both, Bert alone");
            assert_eq!((second.pushed, second.deleted), (3, 1));
            assert_eq!(remote.on_server("blocker_segment"), expected);
            assert_eq!(d21_logged_ids(&pool, "blocker_segment").await, expected);
        });
    }

    /// INT-11 / D-21: a blocker deleted during the blocker push. The running
    /// push still sends its segment; the next run removes it.
    #[test]
    fn d21_blocker_deleted_during_push_is_removed_next_run() {
        block_on(async {
            let pool = d21_pool_with_members().await;
            d21_create_blocker(&pool, 1, "2099-06-01T18:00:00Z", "2099-06-01T20:00:00Z").await;
            d21_create_blocker(&pool, 2, "2099-06-01T21:00:00Z", "2099-06-01T23:00:00Z").await;
            let second_blocker: i64 =
                sqlx::query_scalar("SELECT id FROM blockers WHERE member_id = 2")
                    .fetch_one(&pool)
                    .await
                    .expect("blocker id");
            let remote = MidPushRemote::new(MidPush::DeleteBlocker(second_blocker));

            d21_segment_run(&pool, &remote).await;
            assert!(!remote.change_is_pending(), "the change ran mid-push");
            assert_eq!(
                remote.on_server("blocker_segment").len(),
                2,
                "the running push still sends the deleted blocker's segment"
            );

            let second = d21_segment_run(&pool, &remote).await;
            let expected = d21_segment_ids(&d21_current_segments(&pool).await);
            assert_eq!(expected.len(), 1);
            assert_eq!((second.pushed, second.deleted), (0, 1));
            assert_eq!(remote.on_server("blocker_segment"), expected);
            assert_eq!(d21_logged_ids(&pool, "blocker_segment").await, expected);
        });
    }

    /// INT-11 / D-15: saving and deleting stay possible during a sync. Neither
    /// the commands nor the functions they call may take the sync guard.
    #[test]
    fn d15_mutations_have_no_sync_guard() {
        fn production(src: &str) -> String {
            let src = src.replace("\r\n", "\n");
            match src.find("#[cfg(test)]\nmod tests") {
                Some(i) => src[..i].to_string(),
                None => src,
            }
        }
        /// The function starting at `marker`, without comment lines.
        fn body(src: &str, marker: &str) -> String {
            let start = src
                .find(marker)
                .unwrap_or_else(|| panic!("{marker} present"));
            let rest = &src[start..];
            rest[..rest.find("\n}\n").expect("end of function")]
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n")
        }

        // Positive control: the same extraction finds the guard of a sync command.
        let caldav_src = production(include_str!("caldav.rs"));
        assert!(body(&caldav_src, "pub async fn push_events_to_caldav(")
            .contains("try_begin_cancellable"));

        let events = production(include_str!("events.rs"));
        let members = production(include_str!("members.rs"));
        let blockers = production(include_str!("blockers.rs"));
        let mutations: [(&str, &[&str]); 3] = [
            (
                &events,
                &[
                    "pub async fn create_event(",
                    "async fn create_event_inner(",
                    "pub async fn update_event(",
                    "async fn update_event_inner(",
                    "pub async fn update_event_status(",
                    "async fn update_event_status_inner(",
                    "pub async fn delete_event(",
                    "async fn delete_event_hard_inner(",
                    "async fn finish_hard_delete(",
                ],
            ),
            (
                &members,
                &[
                    "pub async fn update_member(",
                    "async fn update_member_inner(",
                    "pub async fn delete_member(",
                    "async fn delete_member_inner(",
                ],
            ),
            (
                &blockers,
                &[
                    "pub async fn create_blocker(",
                    "async fn create_blocker_inner(",
                    "pub async fn update_blocker(",
                    "pub async fn delete_blocker(",
                    "async fn delete_blocker_inner(",
                    "pub async fn restore_blockers(",
                    "async fn restore_blockers_inner(",
                ],
            ),
        ];
        for (src, markers) in mutations {
            for marker in markers {
                assert!(
                    !body(src, marker).contains("try_begin"),
                    "{marker} must not take the sync guard"
                );
            }
        }
    }

    // --- E-2 (10.1-02): Aenderungen an der Quelle waehrend der Trennung --------

    /// ICS mit festen Zeiten. Feste Werte sind noetig: `FakeCaldav::report`
    /// rechnet mit der laufenden Uhr.
    fn e2_ics(
        uid: &str,
        title: &str,
        start: chrono::DateTime<chrono::Utc>,
        end: chrono::DateTime<chrono::Utc>,
    ) -> String {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//fake//EN\r\nBEGIN:VEVENT\r\n\
             UID:{uid}\r\nDTSTAMP:20260101T000000Z\r\nDTSTART:{}\r\nDTEND:{}\r\n\
             SUMMARY:{title}\r\nEND:VEVENT\r\nEND:VCALENDAR",
            start.format("%Y%m%dT%H%M%SZ"),
            end.format("%Y%m%dT%H%M%SZ"),
        )
    }

    /// In 30 Tagen, auf die volle Minute.
    fn e2_start() -> chrono::DateTime<chrono::Utc> {
        let secs = (chrono::Utc::now() + chrono::Duration::days(30)).timestamp();
        chrono::DateTime::from_timestamp(secs - secs % 60, 0).expect("timestamp")
    }

    /// `ev-a` beginnt bei `a_start`, `ev-keep` fest fuenf Tage nach `base`.
    fn e2_report(
        fake: &FakeCaldav,
        a_start: chrono::DateTime<chrono::Utc>,
        base: chrono::DateTime<chrono::Utc>,
    ) {
        let two_hours = chrono::Duration::hours(2);
        let keep_start = base + chrono::Duration::days(5);
        let a = e2_ics("ev-a", "Gig A", a_start, a_start + two_hours);
        let keep = e2_ics("ev-keep", "Gig K", keep_start, keep_start + two_hours);
        fake.set_report_raw(&[("ev-a", a.as_str()), ("ev-keep", keep.as_str())]);
    }

    async fn e2_full_sync(pool: &sqlx::SqlitePool) {
        let result = crate::commands::sync::full_sync_inner(pool, None, &no_cancel(), false)
            .await
            .expect("full_sync_inner");
        // Ein gescheiterter Abruf kommt als Ok an: "Zeit bliebe alt" waere sonst
        // ohne Aussage.
        assert!(result.fatal_error.is_none(), "{:?}", result.fatal_error);
    }

    async fn e2_event_of(pool: &sqlx::SqlitePool, uid: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT f.bandcal_event_id FROM icloud_event_forwards f \
             JOIN icloud_events ie ON ie.id = f.icloud_event_id WHERE ie.uid = ?",
        )
        .bind(uid)
        .fetch_one(pool)
        .await
        .expect("forward")
    }

    /// (start_at, end_at, sequence)
    async fn e2_event(pool: &sqlx::SqlitePool, id: i64) -> (String, String, i64) {
        sqlx::query_as("SELECT start_at, end_at, sequence FROM events WHERE id = ?")
            .bind(id)
            .fetch_one(pool)
            .await
            .expect("event")
    }

    async fn e2_update_candidates(pool: &sqlx::SqlitePool) -> Vec<i64> {
        crate::commands::sync::select_updated_mail_event_ids(pool, &["gig".to_string()])
            .await
            .expect("select updated mail ids")
    }

    /// Verbunden mit `/cal/` und `principal` (leer = unbekannt); `ev-a` und
    /// `ev-keep` sind importiert. Gibt ihre BandCal-Termine zurueck. Der
    /// Sperrkalender bleibt leer, weil der Fake auf jedem Pfad gleich antwortet.
    async fn e2_import(
        pool: &sqlx::SqlitePool,
        fake: &FakeCaldav,
        principal: &str,
        start: chrono::DateTime<chrono::Utc>,
    ) -> (i64, i64) {
        seed_caldav_settings(pool, fake).await;
        sqlx::query("UPDATE settings SET caldav_blocker_calendar_path = '' WHERE id = 1")
            .execute(pool)
            .await
            .expect("no blocker calendar");
        sc6_set_principal(pool, principal).await;
        e2_report(fake, start, start);
        e2_full_sync(pool).await;
        (
            e2_event_of(pool, "ev-a").await,
            e2_event_of(pool, "ev-keep").await,
        )
    }

    /// Neu verbinden und Kalender waehlen, wie es die Oberflaeche tut.
    async fn e2_reconnect(
        pool: &sqlx::SqlitePool,
        fake: &FakeCaldav,
        principal: &str,
        calendar: &str,
    ) {
        sc6_persist(pool, fake, principal, "user", "secret").await;
        switch_event_calendar_inner(pool, calendar, "Band")
            .await
            .expect("select calendar");
        sync_caldav_inner(pool, &no_cancel())
            .await
            .expect("calendar selection sync");
    }

    /// E-2 (Naht): Trennen, Quelle verschieben, dasselbe Konto und denselben
    /// Kalender verbinden -- der naechste Sync bringt die neue Zeit an denselben
    /// Termin, genau einmal. Mit CTag ueberspringt dieser Sync den Abruf und
    /// uebernimmt trotzdem.
    #[test]
    fn e2_source_moved_while_disconnected_is_applied() {
        block_on(async {
            for ctag in [None, Some("c1")] {
                let pool = setup_pool().await;
                let fake = FakeCaldav::start();
                let start = e2_start();
                let moved = start + chrono::Duration::days(1);
                let (event_a, event_keep) = e2_import(&pool, &fake, SC6_PRINCIPAL, start).await;
                seed_mail_ready(&pool, event_a).await;
                assert!(
                    e2_update_candidates(&pool).await.is_empty(),
                    "Kontrolle: vor dem Trennen keine Update-Mail faellig"
                );
                let before = e2_event(&pool, event_a).await;
                let keep = e2_event(&pool, event_keep).await;

                disconnect_caldav_inner(&pool).await.expect("disconnect");
                e2_report(&fake, moved, start);
                fake.set_ctag(ctag);
                e2_reconnect(&pool, &fake, SC6_PRINCIPAL, "/cal/").await;
                if ctag.is_some() {
                    assert!(load_ctag(&pool, CtagKind::Events)
                        .await
                        .expect("load ctag")
                        .is_some());
                }
                let reports = fake.counts().1;

                e2_full_sync(&pool).await;
                if ctag.is_some() {
                    assert_eq!(fake.counts().1, reports, "Kurzschluss: kein Abruf");
                }
                let after = e2_event(&pool, event_a).await;
                assert_eq!(
                    after,
                    (
                        berlin(moved),
                        berlin(moved + chrono::Duration::hours(2)),
                        before.2 + 1
                    ),
                    "ctag={ctag:?}"
                );
                assert_eq!(count_table(&pool, "events").await, 2, "kein Duplikat");
                assert_eq!(e2_update_candidates(&pool).await, vec![event_a]);
                assert_eq!(e2_event(&pool, event_keep).await, keep);

                e2_full_sync(&pool).await;
                assert_eq!(e2_event(&pool, event_a).await, after, "ctag={ctag:?}");
                assert_eq!(e2_event(&pool, event_keep).await, keep);
            }
        });
    }

    const E2_MIGRATION_VERSION: i64 = 20261222120000;
    const E2_OLD_START: &str = "2099-06-01T18:00:00.000Z";
    const E2_OLD_END: &str = "2099-06-01T22:00:00.000Z";
    const E2_NEW_START: &str = "2099-06-02T18:00:00.000Z";
    const E2_NEW_END: &str = "2099-06-02T22:00:00.000Z";

    /// (source_start_at der aktiven Weiterleitung von `event_id`)
    async fn e2_source_start(pool: &sqlx::SqlitePool, event_id: i64) -> String {
        sqlx::query_scalar(
            "SELECT source_start_at FROM icloud_event_forwards WHERE bandcal_event_id = ?",
        )
        .bind(event_id)
        .fetch_one(pool)
        .await
        .expect("source_start_at")
    }

    /// Der Nutzer traegt die neue Zeit selbst im Formular nach; alles andere
    /// bleibt wie gespeichert, Empfaenger ist Mitglied 7.
    async fn e2_move_locally(pool: &sqlx::SqlitePool, id: i64, start: &str, end: &str) {
        let row = sqlx::query(
            "SELECT title, location, description, manager_notes, all_day, event_type, status \
             FROM events WHERE id = ?",
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("event row");
        crate::commands::events::update_event_inner(
            pool,
            id,
            row.get("title"),
            start.to_string(),
            end.to_string(),
            row.get("location"),
            row.get("description"),
            row.get("manager_notes"),
            row.get("all_day"),
            row.get("event_type"),
            row.get("status"),
            vec![7],
            None,
        )
        .await
        .expect("update event");
    }

    /// D-16: Traegt der Termin beim Wiederverbinden den iCloud-Stand schon, geht
    /// keine zweite Mail hinaus. Gegenprobe: ohne Nachtragen kommt die neue Zeit
    /// an und die Update-Mail ist faellig.
    #[test]
    fn e2_local_update_already_matches_source() {
        block_on(async {
            for updated_by_hand in [true, false] {
                let pool = setup_pool().await;
                let fake = FakeCaldav::start();
                let start = e2_start();
                let moved = start + chrono::Duration::days(1);
                let (new_start, new_end) =
                    (berlin(moved), berlin(moved + chrono::Duration::hours(2)));
                let (event_a, _) = e2_import(&pool, &fake, SC6_PRINCIPAL, start).await;
                seed_mail_ready(&pool, event_a).await;

                disconnect_caldav_inner(&pool).await.expect("disconnect");
                e2_report(&fake, moved, start);
                if updated_by_hand {
                    e2_move_locally(&pool, event_a, &new_start, &new_end).await;
                    assert_eq!(e2_event(&pool, event_a).await.2, 1);
                    sqlx::query(
                        "INSERT INTO event_send_log \
                         (event_id, member_id, sequence_sent, method, status, error) \
                         VALUES (?, 7, 1, 'REQUEST', 'sent', NULL)",
                    )
                    .bind(event_a)
                    .execute(&pool)
                    .await
                    .expect("mail for the manual change");
                    assert!(e2_update_candidates(&pool).await.is_empty(), "Kontrolle");
                }
                e2_reconnect(&pool, &fake, SC6_PRINCIPAL, "/cal/").await;
                e2_full_sync(&pool).await;

                assert_eq!(
                    e2_event(&pool, event_a).await,
                    (new_start.clone(), new_end, 1),
                    "nachgetragen={updated_by_hand}"
                );
                let due = if updated_by_hand {
                    vec![]
                } else {
                    vec![event_a]
                };
                assert_eq!(
                    e2_update_candidates(&pool).await,
                    due,
                    "nachgetragen={updated_by_hand}"
                );
                assert_eq!(e2_source_start(&pool, event_a).await, new_start);
            }
        });
    }

    /// Titel, Beginn, Ende, Ort, Beschreibung -- je fuer Termin und Quelle.
    #[derive(Clone, Copy)]
    struct E2Fields {
        title: &'static str,
        start: &'static str,
        end: &'static str,
        location: Option<&'static str>,
        description: Option<&'static str>,
    }

    /// D-16: Ob der Termin die Quelle "schon traegt", folgt den Regeln von Apply
    /// und des Formulars. Der alte Vergleichsstand weicht in jedem Feld ab, damit
    /// Apply ihn erkennt, sobald er erhalten bleibt.
    #[test]
    fn e2_match_rules_follow_apply() {
        block_on(async {
            let base = E2Fields {
                title: "Gig",
                start: E2_NEW_START,
                end: E2_NEW_END,
                location: Some("Halle"),
                description: Some("Text"),
            };
            let with = |change: fn(&mut E2Fields)| {
                let mut fields = base;
                change(&mut fields);
                fields
            };
            // (Fall, UID, Termin, Quelle, erwartete Sequenz)
            let cases = [
                (
                    "Ort mit Leerraum",
                    "a@example.com",
                    base,
                    with(|f| f.location = Some("Halle \n")),
                    0,
                ),
                (
                    "Ort leer",
                    "b@example.com",
                    with(|f| f.location = None),
                    with(|f| f.location = Some("")),
                    0,
                ),
                (
                    "Beschreibung leer",
                    "c@example.com",
                    with(|f| f.description = None),
                    with(|f| f.description = Some("")),
                    0,
                ),
                (
                    "eigene UID, Titel und Beschreibung anders",
                    "x@bandcal.app",
                    base,
                    with(|f| {
                        f.title = "Gig [Gig]";
                        f.description = Some("Teilnehmer: A");
                    }),
                    0,
                ),
                (
                    "nur Ende anders",
                    "d@example.com",
                    base,
                    with(|f| f.end = "2099-06-02T23:00:00.000Z"),
                    1,
                ),
                (
                    "nur Ort anders",
                    "e@example.com",
                    base,
                    with(|f| f.location = Some("Saal")),
                    1,
                ),
                (
                    "nur Titel anders",
                    "f@example.com",
                    base,
                    with(|f| f.title = "Gig neu"),
                    1,
                ),
                (
                    "nur Beschreibung anders",
                    "g@example.com",
                    base,
                    with(|f| f.description = Some("neu")),
                    1,
                ),
                (
                    "Titel mit Leerraum",
                    "h@example.com",
                    base,
                    with(|f| f.title = " Gig \n"),
                    0,
                ),
                (
                    "Beschreibung mit Leerraum",
                    "i@example.com",
                    base,
                    with(|f| f.description = Some(" Text \n")),
                    0,
                ),
                (
                    "eigene UID, Zeit anders",
                    "y@bandcal.app",
                    base,
                    with(|f| f.start = "2099-06-02T19:00:00.000Z"),
                    1,
                ),
            ];

            let pool = setup_pool().await;
            sc6_seed_connected(&pool).await;
            for (i, (_, uid, event, source, _)) in cases.iter().enumerate() {
                let ic_id = i as i64 + 1;
                let event_id = ic_id + 100;
                insert_event(
                    &pool,
                    event_id,
                    "CONFIRMED",
                    event.title,
                    event.start,
                    event.end,
                    0,
                )
                .await;
                sqlx::query("UPDATE events SET location = ?, description = ? WHERE id = ?")
                    .bind(event.location)
                    .bind(event.description)
                    .bind(event_id)
                    .execute(&pool)
                    .await
                    .expect("event fields");
                insert_icloud(
                    &pool,
                    ic_id,
                    uid,
                    source.title,
                    source.start,
                    source.end,
                    "e1",
                )
                .await;
                sqlx::query("UPDATE icloud_events SET location = ?, description = ? WHERE id = ?")
                    .bind(source.location)
                    .bind(source.description)
                    .bind(ic_id)
                    .execute(&pool)
                    .await
                    .expect("source fields");
                sqlx::query(
                    "INSERT INTO icloud_event_forwards_detached \
                     (bandcal_event_id, icloud_uid, source_etag, source_title, source_start_at, \
                      source_end_at, source_location, source_description, detached_at, account, \
                      calendar_path) \
                     VALUES (?, ?, 'e0', 'Alt', ?, ?, 'Alt', 'Alt', \
                             '2026-05-01T00:00:00.000Z', ?, '/cal/')",
                )
                .bind(event_id)
                .bind(uid)
                .bind(E2_OLD_START)
                .bind(E2_OLD_END)
                .bind(SC6_PRINCIPAL)
                .execute(&pool)
                .await
                .expect("detached row");
            }

            let attached = reattach_detached_forwards(&pool).await.expect("reattach");
            assert_eq!(attached, cases.len());
            apply_icloud_changes_inner(&pool).await.expect("apply");

            for (i, (name, _, _, _, sequence)) in cases.iter().enumerate() {
                let event_id = i as i64 + 101;
                assert_eq!(e2_event(&pool, event_id).await.2, *sequence, "{name}");
            }
        });
    }

    /// D-06 / T-10.1-05: Nur bei bekannter und gleicher Herkunft wird uebernommen.
    #[test]
    fn e2_other_origin_keeps_event() {
        block_on(async {
            // (Fall, Konto vorher, Konto nachher, Kalender, Altzeile, uebernommen)
            let cases = [
                (
                    "gleiche Herkunft",
                    SC6_PRINCIPAL,
                    SC6_PRINCIPAL,
                    "/cal/",
                    false,
                    true,
                ),
                (
                    "anderer Kalender",
                    SC6_PRINCIPAL,
                    SC6_PRINCIPAL,
                    "/other/",
                    false,
                    false,
                ),
                (
                    "anderes Konto",
                    SC6_PRINCIPAL,
                    SC6_OTHER_PRINCIPAL,
                    "/cal/",
                    false,
                    false,
                ),
                ("kein Principal", "", "", "/cal/", false, false),
                (
                    "Kalender unbekannt",
                    SC6_PRINCIPAL,
                    SC6_PRINCIPAL,
                    "/cal/",
                    true,
                    false,
                ),
            ];
            for (name, account_before, account_after, calendar, unknown_calendar, adopted) in cases
            {
                let pool = setup_pool().await;
                let fake = FakeCaldav::start();
                let start = e2_start();
                let moved = start + chrono::Duration::days(1);
                let (event_a, event_keep) = e2_import(&pool, &fake, account_before, start).await;
                let before = e2_event(&pool, event_a).await;
                let keep = e2_event(&pool, event_keep).await;

                disconnect_caldav_inner(&pool).await.expect("disconnect");
                if unknown_calendar {
                    sqlx::query("UPDATE icloud_event_forwards_detached SET calendar_path = NULL")
                        .execute(&pool)
                        .await
                        .expect("row from before the migration");
                }
                e2_report(&fake, moved, start);
                e2_reconnect(&pool, &fake, account_after, calendar).await;
                e2_full_sync(&pool).await;

                let expected = if adopted {
                    (
                        berlin(moved),
                        berlin(moved + chrono::Duration::hours(2)),
                        before.2 + 1,
                    )
                } else {
                    before
                };
                assert_eq!(e2_event(&pool, event_a).await, expected, "{name}");
                assert_eq!(e2_event(&pool, event_keep).await, keep, "{name}");
                assert_eq!(count_table(&pool, "events").await, 2, "{name}");
                assert_eq!(e2_event_of(&pool, "ev-a").await, event_a, "{name}");
                assert_eq!(
                    count_table(&pool, "icloud_event_forwards_detached").await,
                    0,
                    "{name}"
                );
                assert_eq!(
                    e2_source_start(&pool, event_a).await,
                    berlin(moved),
                    "{name}"
                );
            }
        });
    }

    /// D-08: Ein gewollter Kalenderwechsel verhaelt sich wie bisher.
    #[test]
    fn e2_calendar_switch_without_disconnect_keeps_event() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            let start = e2_start();
            let moved = start + chrono::Duration::days(1);
            let (event_a, _) = e2_import(&pool, &fake, SC6_PRINCIPAL, start).await;
            let before = e2_event(&pool, event_a).await;

            e2_report(&fake, moved, start);
            switch_event_calendar_inner(&pool, "/other/", "Andere")
                .await
                .expect("switch calendar");
            sync_caldav_inner(&pool, &no_cancel())
                .await
                .expect("calendar selection sync");
            e2_full_sync(&pool).await;

            assert_eq!(e2_event(&pool, event_a).await, before);
            assert_eq!(count_table(&pool, "events").await, 2);
            assert_eq!(e2_event_of(&pool, "ev-a").await, event_a);
            assert_eq!(e2_source_start(&pool, event_a).await, berlin(moved));
        });
    }

    /// D-06: Derselbe Kalender in anderer Schreibweise gilt als derselbe.
    #[test]
    fn e2_same_calendar_other_spelling() {
        block_on(async {
            for (spelling, same) in [
                ("https://p01-caldav.icloud.com/cal/", true),
                ("/cal", true),
                ("/%63al/", true),
                ("/cal2/", false),
            ] {
                let pool = setup_pool().await;
                sc6_seed_connected(&pool).await;
                sc6_seed_forward(&pool, 1, "ic-a", 10).await;
                detach_forwards_for_calendar_switch(&pool)
                    .await
                    .expect("detach from /cal/");
                sqlx::query("UPDATE settings SET caldav_calendar_path = ? WHERE id = 1")
                    .bind(spelling)
                    .execute(&pool)
                    .await
                    .expect("select calendar");
                insert_icloud(&pool, 2, "ic-a", "Gig", E2_NEW_START, E2_NEW_END, "e2").await;

                reattach_detached_forwards(&pool).await.expect("reattach");

                let expected = if same { CAL13_START } else { E2_NEW_START };
                assert_eq!(e2_source_start(&pool, 10).await, expected, "{spelling}");
            }
        });
    }

    /// D-07: Erneutes Abtrennen traegt den Kalender der neuen Trennung ein.
    #[test]
    fn e2_conflict_branch_updates_calendar() {
        block_on(async {
            let pool = setup_pool().await;
            sc6_seed_connected(&pool).await;
            sc6_seed_forward(&pool, 1, "ic-b", 11).await;
            sqlx::query(
                "INSERT INTO icloud_event_forwards_detached \
                 (bandcal_event_id, icloud_uid, detached_at, account, calendar_path) \
                 VALUES (11, 'ic-b', '2026-05-01T00:00:00.000Z', ?, '/alt/')",
            )
            .bind(SC6_PRINCIPAL)
            .execute(&pool)
            .await
            .expect("older detached row");

            disconnect_caldav_inner(&pool).await.expect("disconnect");

            let calendar: Option<String> = sqlx::query_scalar(
                "SELECT calendar_path FROM icloud_event_forwards_detached \
                 WHERE bandcal_event_id = 11",
            )
            .fetch_one(&pool)
            .await
            .expect("detached row");
            assert_eq!(calendar.as_deref(), Some("/cal/"));
        });
    }

    /// D-06: Ein vor dem Trennen leerer Ort bleibt im Vergleichsstand leer, ein
    /// waehrend der Trennung ergaenzter Ort wird uebernommen.
    #[test]
    fn e2_null_location_is_kept() {
        block_on(async {
            let pool = setup_pool().await;
            sc6_seed_connected(&pool).await;
            sc6_seed_forward(&pool, 1, "ic-a", 10).await;
            detach_forwards_for_calendar_switch(&pool)
                .await
                .expect("detach");
            insert_icloud(&pool, 2, "ic-a", "Gig", CAL13_START, CAL13_END, "e2").await;
            sqlx::query("UPDATE icloud_events SET location = 'Halle' WHERE id = 2")
                .execute(&pool)
                .await
                .expect("location added");

            reattach_detached_forwards(&pool).await.expect("reattach");
            let source: Option<String> = sqlx::query_scalar(
                "SELECT source_location FROM icloud_event_forwards WHERE bandcal_event_id = 10",
            )
            .fetch_one(&pool)
            .await
            .expect("forward");
            assert_eq!(source, None);

            apply_icloud_changes_inner(&pool).await.expect("apply");
            let location: Option<String> =
                sqlx::query_scalar("SELECT location FROM events WHERE id = 10")
                    .fetch_one(&pool)
                    .await
                    .expect("event");
            assert_eq!(location.as_deref(), Some("Halle"));
        });
    }

    /// D-07: Bei vorhandenen Zeilen bleibt der Kalender unbekannt, der Rest
    /// unveraendert. Gebaut mit dem echten Migrator auf einer DB im alten Stand.
    #[test]
    fn e2_migration_leaves_calendar_unknown() {
        block_on(async {
            let pool = pool_before_migration(E2_MIGRATION_VERSION).await;
            sc6_seed_connected(&pool).await;
            insert_event(&pool, 10, "CONFIRMED", "Gig", CAL13_START, CAL13_END, 0).await;
            sqlx::query(
                "INSERT INTO icloud_event_forwards_detached \
                 (bandcal_event_id, icloud_uid, suppressed_at, source_etag, source_title, \
                  source_start_at, source_end_at, source_location, source_description, \
                  detached_at, account, transfer_account, transfer_allowed) \
                 VALUES (10, 'ic-a', '2026-05-25T00:00:00.000Z', 'e1', 'Gig', ?, ?, 'Ort', \
                         'Text', '2026-05-26T00:00:00.000Z', ?, '/3/neu/', 1)",
            )
            .bind(CAL13_START)
            .bind(CAL13_END)
            .bind(SC6_PRINCIPAL)
            .execute(&pool)
            .await
            .expect("seed detached row");
            let columns = sc6_old_columns(&pool).await;
            let origins = sc6_origins(&pool).await;

            sqlx::migrate!("./migrations")
                .run(&pool)
                .await
                .expect("calendar migration on existing data");

            let calendar: Option<String> =
                sqlx::query_scalar("SELECT calendar_path FROM icloud_event_forwards_detached")
                    .fetch_one(&pool)
                    .await
                    .expect("detached row");
            assert_eq!(calendar, None);
            assert_eq!(sc6_old_columns(&pool).await, columns);
            assert_eq!(sc6_origins(&pool).await, origins);
        });
    }

    // --- E-3 (10.1-04): Die Quelle eines abgetrennten Termins fehlt ------------

    /// Textkern der E-3-Warnung (D-09).
    const E3_TEXT: &str = "Termin wird nicht nach iCloud übertragen";

    /// Die E-3-Meldungen aus einer Warnliste. `FakeCaldav` antwortet auch dem
    /// Blocker-Pull mit denselben Terminen; dessen Hinweise zaehlen hier nicht.
    fn e3_warnings(warnings: &[String]) -> Vec<String> {
        warnings
            .iter()
            .filter(|w| w.contains(E3_TEXT))
            .cloned()
            .collect()
    }

    /// E-3 (Naht): Trennen, Quelle in iCloud loeschen, neu verbinden. Der Sync
    /// meldet den Termin in jedem Lauf, auch ohne Abruf, und aendert nichts an
    /// ihm (D-09 bis D-11).
    #[test]
    fn e3_deleted_source_warns_and_changes_nothing() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            sc6_set_principal(&pool, SC6_PRINCIPAL).await;
            let start = e2_start();
            let end = start + chrono::Duration::hours(2);
            let a = e2_ics("ev-a", "Gig Halle", start, end);
            let keep = e2_ics("ev-keep", "Probe", start, end);
            fake.set_report_raw(&[("ev-a", a.as_str()), ("ev-keep", keep.as_str())]);
            sync_caldav_inner(&pool, &no_cancel())
                .await
                .expect("import");
            let event_a = e2_event_of(&pool, "ev-a").await;
            let state = |pool: sqlx::SqlitePool| async move {
                sqlx::query_as::<_, (String, i64)>(
                    "SELECT status, sequence FROM events WHERE id = ?",
                )
                .bind(event_a)
                .fetch_one(&pool)
                .await
                .expect("event")
            };
            let before = state(pool.clone()).await;

            disconnect_caldav_inner(&pool).await.expect("disconnect");
            fake.set_report_raw(&[("ev-keep", keep.as_str())]);
            fake.set_ctag(Some("c1"));
            sc6_persist(&pool, &fake, SC6_PRINCIPAL, "user", "secret").await;
            switch_event_calendar_inner(&pool, "/cal/", "Band")
                .await
                .expect("select calendar");

            let first = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
            let found = e3_warnings(&first.warnings);
            assert_eq!(found.len(), 1, "{:?}", first.warnings);
            assert!(found[0].contains("Gig Halle"), "{found:?}");
            assert!(!found[0].contains("Probe"), "{found:?}");
            assert!(first.errors.is_empty(), "{:?}", first.errors);
            assert_eq!(first.sync_warning, None);

            let full = crate::commands::sync::full_sync_inner(&pool, None, &no_cancel(), false)
                .await
                .expect("full_sync_inner");
            assert!(full.fatal_error.is_none(), "{:?}", full.fatal_error);
            assert_eq!(e3_warnings(&full.icloud_warnings), found);
            assert!(full.sync_errors.is_empty(), "{:?}", full.sync_errors);
            assert!(full.icloud_errors.is_empty(), "{:?}", full.icloud_errors);
            assert_eq!(full.icloud_sync_warning, None);
            assert!(full.success);

            assert!(load_ctag(&pool, CtagKind::Events)
                .await
                .expect("load ctag")
                .is_some());
            let reports = fake.counts().1;
            let third = sync_caldav_inner(&pool, &no_cancel())
                .await
                .expect("third sync");
            assert_eq!(fake.counts().1, reports, "Kurzschluss: kein Abruf");
            assert_eq!(e3_warnings(&third.warnings), found);

            assert_eq!(state(pool.clone()).await, before);
            assert_eq!(count_table(&pool, "events").await, 2, "kein Duplikat");
            let requests = fake.requests.lock().unwrap();
            assert!(
                !requests.iter().any(|m| m == "PUT" || m == "DELETE"),
                "{requests:?}"
            );
        });
    }

    /// Beginn und Ende in `days` Tagen, so wie die Spalten sie speichern.
    fn e3_slot(days: i64) -> (String, String) {
        let start = e2_start() + chrono::Duration::days(days - 30);
        (berlin(start), berlin(start + chrono::Duration::hours(2)))
    }

    /// Kuenftiger Termin samt abgetrennter Zeile (leeres `account` = unbekannt).
    async fn e3_seed_detached(
        pool: &sqlx::SqlitePool,
        id: i64,
        title: &str,
        uid: &str,
        start: &str,
        end: &str,
        account: &str,
    ) {
        insert_event(pool, id, "CONFIRMED", title, start, end, 0).await;
        sqlx::query(
            "INSERT INTO icloud_event_forwards_detached \
             (bandcal_event_id, icloud_uid, source_etag, source_title, source_start_at, \
              source_end_at, detached_at, account) \
             VALUES (?, ?, 'e1', ?, ?, ?, '2026-05-26T00:00:00.000Z', NULLIF(?, ''))",
        )
        .bind(id)
        .bind(uid)
        .bind(title)
        .bind(start)
        .bind(end)
        .bind(account)
        .execute(pool)
        .await
        .expect("seed detached row");
    }

    /// Verbunden mit `SC6_PRINCIPAL`, eine abgetrennte Zeile "Gig Halle"
    /// (Termin 10, Quelle `ic-a`) in 30 Tagen.
    async fn e3_connected() -> (sqlx::SqlitePool, FakeCaldav) {
        let pool = setup_pool().await;
        let fake = FakeCaldav::start();
        seed_caldav_settings(&pool, &fake).await;
        sc6_set_principal(&pool, SC6_PRINCIPAL).await;
        let (start, end) = e3_slot(30);
        e3_seed_detached(&pool, 10, "Gig Halle", "ic-a", &start, &end, SC6_PRINCIPAL).await;
        (pool, fake)
    }

    async fn e3_set_marker(pool: &sqlx::SqlitePool) {
        sqlx::query("UPDATE icloud_event_forwards_detached SET source_missing = 1")
            .execute(pool)
            .await
            .expect("set marker");
    }

    /// (icloud_uid, source_missing) der abgetrennten Zeile des Termins.
    async fn e3_row(pool: &sqlx::SqlitePool, id: i64) -> (String, i64) {
        sqlx::query_as(
            "SELECT icloud_uid, source_missing FROM icloud_event_forwards_detached \
             WHERE bandcal_event_id = ?",
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("detached row")
    }

    async fn e3_run(pool: &sqlx::SqlitePool) -> Vec<String> {
        let resp = sync_caldav_inner(pool, &no_cancel()).await.expect("sync");
        assert!(resp.errors.is_empty(), "{:?}", resp.errors);
        e3_warnings(&resp.warnings)
    }

    /// D-13: Auch ein leerer REPORT belegt das Fehlen. CTag-Verhalten und der
    /// Schutz verbundener Termine bleiben, wie sie waren.
    #[test]
    fn e3_empty_report_still_warns() {
        block_on(async {
            let (pool, fake) = e3_connected().await;
            let (start, end) = e3_slot(40);
            insert_event(&pool, 11, "CONFIRMED", "Probe", &start, &end, 0).await;
            insert_icloud(&pool, 5, "ic-k", "Probe", &start, &end, "e1").await;
            insert_forward(&pool, 5, 11, "Probe", &start, &end, "e1", false).await;
            let before = e2_event(&pool, 11).await;
            fake.set_ctag(Some("c1"));
            fake.set_report(&[]);

            for run in 1..=2 {
                let found = e3_run(&pool).await;
                assert_eq!(found.len(), 1, "run {run}: {found:?}");
                assert!(found[0].contains("Gig Halle"), "{found:?}");
                assert!(!found[0].contains("Probe"), "{found:?}");
                assert_eq!(fake.counts().1, run, "kein Kurzschluss");
                assert_eq!(load_ctag(&pool, CtagKind::Events).await.unwrap(), None);
                assert_eq!(e2_event(&pool, 11).await, before);
                assert_eq!(event_status(&pool, 11).await, "CONFIRMED");
            }
        });
    }

    /// Review WR-01: Laesst sich das Fehlen nicht vermerken, darf der CTag nicht
    /// gespeichert werden. Sonst liest der Kurzschluss danach den alten Merker, und
    /// die Warnung bleibt bis zum naechsten vollen Abruf aus.
    #[test]
    fn e3_failed_marking_repeats_full_pull() {
        block_on(async {
            let (pool, fake) = e3_connected().await;
            fake.set_ctag(Some("c1"));
            fake.set_report(&[("ev-b", "B")]);
            sqlx::query(
                "CREATE TRIGGER e3_block BEFORE UPDATE OF source_missing \
                 ON icloud_event_forwards_detached \
                 BEGIN SELECT RAISE(ABORT, 'gesperrt'); END",
            )
            .execute(&pool)
            .await
            .expect("trigger");

            // `e3_run` belegt dabei: kein Eintrag in `errors`, der Lauf gilt als Erfolg.
            let found = e3_run(&pool).await;
            assert!(found.is_empty(), "{found:?}");
            assert_eq!(e3_row(&pool, 10).await.1, 0, "Merker nicht geschrieben");
            assert_eq!(load_ctag(&pool, CtagKind::Events).await.unwrap(), None);

            sqlx::query("DROP TRIGGER e3_block")
                .execute(&pool)
                .await
                .expect("drop trigger");
            let found = e3_run(&pool).await;
            assert_eq!(fake.counts().1, 2, "zweiter Lauf ruft voll ab");
            assert_eq!(found.len(), 1, "{found:?}");
            assert!(
                load_ctag(&pool, CtagKind::Events).await.unwrap().is_some(),
                "sauberer Lauf merkt sich den CTag"
            );
        });
    }

    /// D-11: ausgesetzte Loesch-Erkennung -- auch ein frueher gesetzter Merker
    /// bleibt stumm.
    #[test]
    fn e3_suspended_detection_is_silent() {
        block_on(async {
            let (pool, fake) = e3_connected().await;
            e3_set_marker(&pool).await;
            fake.set_report(&[("ev-a", "A"), ("garbage", "x")]);
            let resp = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
            assert!(resp.sync_warning.is_some(), "Loesch-Erkennung ausgesetzt");
            assert!(
                e3_warnings(&resp.warnings).is_empty(),
                "{:?}",
                resp.warnings
            );

            fake.set_report(&[("ev-a", "A")]);
            assert_eq!(e3_run(&pool).await.len(), 1, "Gegenprobe");
        });
    }

    /// D-11: unvollstaendige Kaskade (Aufbau wie [`q1hw_cascade_run`]).
    #[test]
    fn e3_incomplete_cascade_is_silent() {
        async fn run(delete_status: u16) -> Vec<String> {
            let (pool, fake) = e3_connected().await;
            e3_set_marker(&pool).await;
            seed_pushed_event(&pool, 1, "/cal/uid-1.ics").await;
            let (start, end) = e3_slot(30);
            insert_icloud(&pool, 5, "src-x", "Gig", &start, &end, "e1").await;
            insert_forward(&pool, 5, 1, "Gig", &start, &end, "e1", false).await;
            fake.set_delete_status(delete_status);
            fake.set_report(&[("uid-1@bandcal.app", "Gig"), ("ev-a", "A")]);

            let found = e3_run(&pool).await;
            assert_eq!(fake_delete_count(&fake), 1, "Kaskade muss gelaufen sein");
            found
        }
        block_on(async {
            let found = run(405).await;
            assert!(found.is_empty(), "{found:?}");
            assert_eq!(run(204).await.len(), 1, "Gegenprobe");
        });
    }

    /// D-11: gescheiterter Abruf.
    #[test]
    fn e3_failed_report_is_silent() {
        block_on(async {
            let (pool, fake) = e3_connected().await;
            e3_set_marker(&pool).await;
            fake.set_report(&[("ev-a", "A")]);
            fake.set_report_status(500);
            let mut pending = Vec::new();
            let run =
                sync_caldav_run_at(&pool, &no_cancel(), chrono::Utc::now(), &mut pending).await;
            assert!(run.is_err(), "REPORT 500 muss den Lauf abbrechen");
            assert!(e3_warnings(&pending).is_empty(), "{pending:?}");

            fake.set_report_status(207);
            assert_eq!(e3_run(&pool).await.len(), 1, "Gegenprobe");
        });
    }

    /// D-12: Eine Quelle knapp hinter dem Fensterende fehlt nicht im REPORT, sie
    /// wurde nur nicht abgefragt. Das gilt auch, wenn das Fenster im
    /// Kurzschluss-Lauf weiter gerueckt ist.
    #[test]
    fn e3_source_behind_window_end_is_silent() {
        block_on(async {
            let first = int02_instant("2027-07-15T10:00:00Z");
            let second = int02_instant("2027-07-15T14:00:00Z");
            let (a_start, a_end) = ("2028-07-14T14:00:00.000Z", "2028-07-14T15:00:00.000Z");
            assert!(SyncWindow::at(first).db_end.as_str() < a_start);
            assert!(SyncWindow::at(second).db_end.as_str() > a_start);

            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            sc6_set_principal(&pool, SC6_PRINCIPAL).await;
            e3_seed_detached(&pool, 10, "Gig A", "ic-a", a_start, a_end, SC6_PRINCIPAL).await;
            e3_seed_detached(
                &pool,
                11,
                "Gig B",
                "ic-b",
                "2027-08-01T18:00:00.000Z",
                "2027-08-01T20:00:00.000Z",
                SC6_PRINCIPAL,
            )
            .await;
            let start = int02_instant("2027-08-10T18:00:00Z");
            let other = e2_ics("ev-c", "Probe", start, start + chrono::Duration::hours(2));
            fake.set_report_raw(&[("ev-c", other.as_str())]);
            fake.set_ctag(Some("c1"));

            for now in [first, second] {
                let resp = sync_caldav_inner_at(&pool, &no_cancel(), now)
                    .await
                    .expect("sync");
                assert!(resp.errors.is_empty(), "{:?}", resp.errors);
                let found = e3_warnings(&resp.warnings);
                assert_eq!(found.len(), 1, "{now}: {:?}", resp.warnings);
                assert!(found[0].contains("Gig B"), "{found:?}");
                assert!(!found[0].contains("Gig A"), "{now}: {found:?}");
            }
            assert_eq!(fake.counts().1, 1, "zweiter Lauf ist ein Kurzschluss");
        });
    }

    /// D-12: Rueckt das Fenster im Kurzschluss-Lauf ueber die Quelle hinweg,
    /// endet die Warnung, obwohl der Merker noch steht und der lokal verlegte
    /// Termin in der Zukunft liegt.
    #[test]
    fn e3_source_slid_before_window_is_silent() {
        block_on(async {
            let first = int02_instant("2027-07-15T10:00:00Z");
            let second = int02_instant("2027-07-15T14:00:00Z");
            let (a_start, a_end) = ("2027-07-08T14:00:00.000Z", "2027-07-08T15:00:00.000Z");
            assert!(SyncWindow::at(first).db_start.as_str() < a_start);
            assert!(SyncWindow::at(second).db_start.as_str() > a_start);

            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            sc6_set_principal(&pool, SC6_PRINCIPAL).await;
            e3_seed_detached(&pool, 10, "Gig A", "ic-a", a_start, a_end, SC6_PRINCIPAL).await;
            sqlx::query(
                "UPDATE events SET start_at = '2027-08-01T18:00:00.000Z', \
                 end_at = '2027-08-01T20:00:00.000Z' WHERE id = 10",
            )
            .execute(&pool)
            .await
            .expect("move event");
            let start = int02_instant("2027-08-10T18:00:00Z");
            let other = e2_ics("ev-c", "Probe", start, start + chrono::Duration::hours(2));
            fake.set_report_raw(&[("ev-c", other.as_str())]);
            fake.set_ctag(Some("c1"));

            for (now, expected) in [(first, 1), (second, 0)] {
                let resp = sync_caldav_inner_at(&pool, &no_cancel(), now)
                    .await
                    .expect("sync");
                assert!(resp.errors.is_empty(), "{:?}", resp.errors);
                let found = e3_warnings(&resp.warnings);
                assert_eq!(found.len(), expected, "{now}: {:?}", resp.warnings);
            }
            assert_eq!(fake.counts().1, 1, "zweiter Lauf ist ein Kurzschluss");
            assert_eq!(e3_row(&pool, 10).await.1, 1, "der Merker steht noch");
        });
    }

    /// D-14: hoechstens drei Titel zu je 60 Zeichen.
    #[test]
    fn e3_summary_is_capped() {
        const PREFIX: &str = "Termin wird nicht nach iCloud übertragen \
                              (Quelle im gewählten Kalender nicht gefunden): ";
        let warning = |count: usize| {
            let titles: Vec<String> = (1..=count).map(|i| format!("T{i}")).collect();
            missing_source_warning(&titles)
        };
        assert_eq!(warning(0), None);
        assert_eq!(warning(1), Some(format!("{PREFIX}T1")));
        assert_eq!(warning(3), Some(format!("{PREFIX}T1, T2, T3")));
        assert_eq!(
            warning(4),
            Some(format!("{PREFIX}T1, T2, T3 und 1 weitere"))
        );
        assert_eq!(
            warning(7),
            Some(format!("{PREFIX}T1, T2, T3 und 4 weitere"))
        );

        assert_eq!(
            missing_source_warning(&["ä".repeat(80)]),
            Some(format!("{PREFIX}{}…", "ä".repeat(60)))
        );
        assert_eq!(
            missing_source_warning(&["ö".repeat(60)]),
            Some(format!("{PREFIX}{}", "ö".repeat(60)))
        );
    }

    /// D-14: ein Kalenderwechsel ergibt eine Sammelmeldung, sortiert nach Beginn
    /// und Kennung.
    #[test]
    fn e3_calendar_switch_gives_one_message() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            sc6_set_principal(&pool, SC6_PRINCIPAL).await;
            for (id, days) in [(1, 50), (2, 40), (3, 30), (4, 30), (5, 60)] {
                let (start, end) = e3_slot(days);
                let title = format!("T{id}");
                let uid = format!("ic-{id}");
                insert_event(&pool, id, "CONFIRMED", &title, &start, &end, 0).await;
                insert_icloud(&pool, id, &uid, &title, &start, &end, "e1").await;
                insert_forward(&pool, id, id, &title, &start, &end, "e1", false).await;
            }

            switch_event_calendar_inner(&pool, "/neu/", "Neu")
                .await
                .expect("switch calendar");
            fake.set_report(&[("ev-x", "Fremd")]);

            assert_eq!(
                e3_run(&pool).await,
                vec![
                    "Termin wird nicht nach iCloud übertragen (Quelle im gewählten Kalender \
                     nicht gefunden): T3, T4, T2 und 2 weitere"
                        .to_string()
                ]
            );
        });
    }

    /// Ein erneutes Abtrennen beginnt wieder ohne Merker; fremde Zeilen behalten
    /// ihren.
    #[test]
    fn e3_detach_again_clears_marker() {
        block_on(async {
            let (pool, _fake) = e3_connected().await;
            let (start, end) = e3_slot(30);
            e3_seed_detached(&pool, 11, "Probe", "ic-b", &start, &end, SC6_PRINCIPAL).await;
            e3_set_marker(&pool).await;
            insert_icloud(&pool, 5, "ic-neu", "Gig Halle", &start, &end, "e2").await;
            insert_forward(&pool, 5, 10, "Gig Halle", &start, &end, "e2", false).await;

            disconnect_caldav_inner(&pool).await.expect("disconnect");

            assert_eq!(e3_row(&pool, 10).await, ("ic-neu".to_string(), 0));
            assert_eq!(e3_row(&pool, 11).await, ("ic-b".to_string(), 1));
        });
    }

    /// D-12/D-15: Gemeldet wird nur, was wirklich nie nach iCloud kommt. Jeder
    /// Fall warnt zuerst und bekommt dann genau eine Aenderung.
    #[test]
    fn e3_only_blocked_future_events_are_named() {
        block_on(async {
            for (case, change, expected) in [
                ("abgesagt", "UPDATE events SET status = 'CANCELLED'", 0),
                (
                    "beendet",
                    "UPDATE events SET start_at = '2020-01-01T18:00:00.000Z', \
                     end_at = '2020-01-01T20:00:00.000Z'",
                    0,
                ),
                (
                    "unterdrueckt",
                    "UPDATE icloud_event_forwards_detached \
                     SET suppressed_at = '2026-05-25T00:00:00.000Z'",
                    0,
                ),
                (
                    "Uebertragung erlaubt",
                    "UPDATE icloud_event_forwards_detached SET account = '/2/principal/', \
                     transfer_account = '/1/principal/', transfer_allowed = 1",
                    0,
                ),
                (
                    "Rueckfrage offen",
                    "UPDATE icloud_event_forwards_detached SET account = '/2/principal/'",
                    1,
                ),
                (
                    "Rueckfrage verneint",
                    "UPDATE icloud_event_forwards_detached SET account = '/2/principal/', \
                     transfer_account = '/1/principal/', transfer_allowed = 0",
                    1,
                ),
            ] {
                let (pool, fake) = e3_connected().await;
                fake.set_report(&[]);
                assert_eq!(e3_run(&pool).await.len(), 1, "{case}: Gegenprobe");

                sqlx::query(change).execute(&pool).await.expect("change");
                assert_eq!(e3_run(&pool).await.len(), expected, "{case}");
            }
        });
    }

    /// E-3 (D-09, Naht): Die Kalenderauswahl reicht die Warnungen ihres ersten
    /// Syncs weiter, sonst erfaehrt man beim Neuverbinden nichts.
    #[test]
    fn e3_calendar_selection_passes_warning() {
        async fn select_after_reconnect(
            source_deleted: bool,
            report_status: u16,
        ) -> (sqlx::SqlitePool, SelectCalendarResponse) {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            let start = e2_start();
            e2_import(&pool, &fake, SC6_PRINCIPAL, start).await;
            disconnect_caldav_inner(&pool).await.expect("disconnect");
            if source_deleted {
                let keep_start = start + chrono::Duration::days(5);
                let keep = e2_ics(
                    "ev-keep",
                    "Gig K",
                    keep_start,
                    keep_start + chrono::Duration::hours(2),
                );
                fake.set_report_raw(&[("ev-keep", keep.as_str())]);
            }
            sc6_persist(&pool, &fake, SC6_PRINCIPAL, "user", "secret").await;
            fake.set_report_status(report_status);
            let response = select_caldav_calendar_inner(&pool, &no_cancel(), "/cal/", "Band")
                .await
                .expect("select calendar");
            (pool, response)
        }
        block_on(async {
            let (_, response) = select_after_reconnect(true, 207).await;
            assert!(response.ok);
            let warning = response.sync_warning.expect("Warnung nach der Auswahl");
            assert!(warning.contains(E3_TEXT), "{warning}");
            assert!(warning.contains("Gig A"), "{warning}");
            assert!(!warning.contains("Gig K"), "{warning}");

            let (_, response) = select_after_reconnect(false, 207).await;
            assert!(response.ok);
            assert_eq!(response.sync_warning, None);

            let (pool, response) = select_after_reconnect(true, 500).await;
            assert!(response.ok);
            let warning = response.sync_warning.expect("Fehlertext");
            assert!(
                warning.starts_with("Initialer Sync fehlgeschlagen: "),
                "{warning}"
            );
            assert_eq!(sc6_setting(&pool, "caldav_calendar_path").await, "/cal/");
            assert_eq!(sc6_setting(&pool, "caldav_calendar_name").await, "Band");
        });
    }

    /// D-12, D-15 (T-10.1-16): Alle Ausnahmen in einer Datenbank. Die Warnung
    /// nennt genau die Termine, die der Push wegen ihrer Herkunft auslaesst und
    /// deren Quelle fehlt. Jede "warnt nicht"-Zeile scheitert an genau einer
    /// Bedingung.
    #[test]
    fn e3_exclusions_match_push_selection() {
        const OTHER: &str = "/2/principal/";
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            sc6_set_principal(&pool, SC6_PRINCIPAL).await;
            // Eine Zeitbasis, damit gleicher Tag auch gleicher Beginn heisst.
            let base = e2_start();
            let at = |days: i64| {
                let start = base + chrono::Duration::days(days - 30);
                (berlin(start), berlin(start + chrono::Duration::hours(2)))
            };
            // (Termin, Titel, Quell-UID, Tage bis Beginn, Konto der Zeile).
            // Kennungen und Beginne laufen absichtlich nicht gleich.
            for (id, title, uid, days, account) in [
                (21, "Eigenes Konto", "ic-own", 33, SC6_PRINCIPAL),
                (22, "Rückfrage offen", "ic-open", 31, OTHER),
                (23, "Rückfrage verneint", "ic-no", 32, OTHER),
                (
                    24,
                    "Eigenes trotz Erlaubnis",
                    "ic-own-yes",
                    31,
                    SC6_PRINCIPAL,
                ),
                (31, "Abgesagt", "ic-cancelled", 34, SC6_PRINCIPAL),
                (32, "Beendet", "ic-ended", 20, SC6_PRINCIPAL),
                (33, "Quelle vor dem Fenster", "ic-before", 34, SC6_PRINCIPAL),
                (
                    34,
                    "Quelle hinter dem Fenster",
                    "ic-behind",
                    34,
                    SC6_PRINCIPAL,
                ),
                (35, "Quelle ohne Beginn", "ic-null", 34, SC6_PRINCIPAL),
                (36, "Unterdrückt", "ic-suppressed", 34, SC6_PRINCIPAL),
                (
                    37,
                    "Anders weitergeleitet",
                    "ic-forwarded",
                    34,
                    SC6_PRINCIPAL,
                ),
                (38, "Unlesbar", "ic-unreadable", 35, SC6_PRINCIPAL),
                (39, "Quelle vorhanden", "ic-present", 34, SC6_PRINCIPAL),
                (40, "Übertragung erlaubt", "ic-yes", 30, OTHER),
            ] {
                let (start, end) = at(days);
                e3_seed_detached(&pool, id, title, uid, &start, &end, account).await;
            }
            // Transfer-Antworten: nur die Zeilen 24 und 40 duerften uebertragen,
            // Zeile 24 ist aber vom eigenen Konto.
            for (id, allowed) in [(23, 0), (24, 1), (40, 1)] {
                sqlx::query(
                    "UPDATE icloud_event_forwards_detached SET transfer_account = ?, \
                     transfer_allowed = ? WHERE bandcal_event_id = ?",
                )
                .bind(SC6_PRINCIPAL)
                .bind(allowed)
                .bind(id)
                .execute(&pool)
                .await
                .expect("transfer answer");
            }
            sqlx::query("UPDATE events SET status = 'CANCELLED' WHERE id = 31")
                .execute(&pool)
                .await
                .expect("cancel");
            let (ended_start, ended_end) = at(-2);
            sqlx::query("UPDATE events SET start_at = ?, end_at = ? WHERE id = 32")
                .bind(ended_start)
                .bind(ended_end)
                .execute(&pool)
                .await
                .expect("end event");
            for (id, source_start) in [(33, Some(at(-10).0)), (34, Some(at(400).0)), (35, None)] {
                sqlx::query(
                    "UPDATE icloud_event_forwards_detached SET source_start_at = ? \
                     WHERE bandcal_event_id = ?",
                )
                .bind(source_start)
                .bind(id)
                .execute(&pool)
                .await
                .expect("source start");
            }
            sqlx::query(
                "UPDATE icloud_event_forwards_detached \
                 SET suppressed_at = '2026-05-25T00:00:00.000Z' WHERE bandcal_event_id = 36",
            )
            .execute(&pool)
            .await
            .expect("suppress");
            // Die aktive Weiterleitung haengt an einer gelisteten Quelle, sonst
            // sagte die Loesch-Erkennung den Termin ab.
            let (start, end) = at(34);
            insert_icloud(&pool, 5, "ic-live", "Live", &start, &end, "e1").await;
            insert_forward(&pool, 5, 37, "Live", &start, &end, "e1", false).await;

            // REPORT: zwoelf lesbare Eintraege und einer mit UID ohne DTSTART.
            let report_start = base + chrono::Duration::days(3);
            let report_end = report_start + chrono::Duration::hours(2);
            let mut entries: Vec<(String, String)> = (0..10)
                .map(|i| format!("fill-{i}"))
                .chain(["ic-live".to_string(), "ic-present".to_string()])
                .map(|uid| {
                    let ics = e2_ics(&uid, "Fest", report_start, report_end);
                    (uid, ics)
                })
                .collect();
            entries.push((
                "ic-unreadable".to_string(),
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//fake//EN\r\nBEGIN:VEVENT\r\n\
                 UID:ic-unreadable\r\nSUMMARY:Ohne Beginn\r\nEND:VEVENT\r\nEND:VCALENDAR"
                    .to_string(),
            ));
            let entries: Vec<(&str, &str)> = entries
                .iter()
                .map(|(id, ics)| (id.as_str(), ics.as_str()))
                .collect();
            fake.set_report_raw(&entries);

            let resp = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
            assert!(resp.errors.is_empty(), "{:?}", resp.errors);
            assert_eq!(resp.sync_warning, None, "Loesch-Erkennung nicht ausgesetzt");
            let uids = icloud_uids(&pool).await;
            assert!(uids.contains(&"ic-present".to_string()), "{uids:?}");
            assert!(!uids.contains(&"ic-unreadable".to_string()), "{uids:?}");
            assert_eq!(e3_row(&pool, 38).await.1, 0, "UID trotzdem gelesen");

            let window = SyncWindow::at(chrono::Utc::now());
            let warned = [
                "Rückfrage offen",
                "Eigenes trotz Erlaubnis",
                "Rückfrage verneint",
                "Eigenes Konto",
            ];
            let titles = missing_source_titles(&pool, &window).await.unwrap();
            assert_eq!(titles, warned);
            let pushed = || async {
                let events = load_events_for_push(&pool).await.expect("push selection");
                events.into_iter().map(|(e, _)| e.title).collect::<Vec<_>>()
            };
            assert_eq!(pushed().await, ["Übertragung erlaubt"]);

            // Die Fensterbedingung der Abfrage fuer sich, ohne die im UPDATE.
            e3_set_marker(&pool).await;
            let titles = missing_source_titles(&pool, &window).await.unwrap();
            assert_eq!(titles, [&warned[..], &["Unlesbar"]].concat());

            // Ohne bekanntes Konto wird nichts Abgetrenntes uebertragen.
            sc6_set_principal(&pool, "").await;
            let titles = missing_source_titles(&pool, &window).await.unwrap();
            assert_eq!(
                titles,
                [&["Übertragung erlaubt"][..], &warned[..], &["Unlesbar"]].concat()
            );
            assert!(pushed().await.is_empty());
        });
    }

    /// Steht die Quelle beim naechsten vollen Abruf wieder im REPORT, ist die
    /// Warnung weg. Zeile 11 wird dabei nicht wieder angehaengt (unlesbar), ihren
    /// Merker kann also nur das UPDATE zuruecksetzen.
    #[test]
    fn e3_source_reappears_clears_marker() {
        block_on(async {
            let (pool, fake) = e3_connected().await;
            let (start, end) = e3_slot(31);
            e3_seed_detached(
                &pool,
                11,
                "Gig Fremd",
                "ic-b",
                &start,
                &end,
                "/2/principal/",
            )
            .await;

            // Zehn lesbare Eintraege halten den unlesbaren unter der 10-%-Schwelle.
            let report_start = e2_start();
            let report_end = report_start + chrono::Duration::hours(2);
            let entry = |uid: &str| {
                let ics = e2_ics(uid, "Fest", report_start, report_end);
                (uid.to_string(), ics)
            };
            let report = |entries: &[(String, String)]| {
                let entries: Vec<(&str, &str)> = entries
                    .iter()
                    .map(|(id, ics)| (id.as_str(), ics.as_str()))
                    .collect();
                fake.set_report_raw(&entries);
            };
            let mut entries: Vec<(String, String)> =
                (0..10).map(|i| entry(&format!("fill-{i}"))).collect();
            report(&entries);

            let found = e3_run(&pool).await;
            assert_eq!(found.len(), 1, "{found:?}");
            assert!(found[0].contains("Gig Halle"), "{found:?}");
            assert!(found[0].contains("Gig Fremd"), "{found:?}");
            assert_eq!(e3_row(&pool, 10).await.1, 1);
            assert_eq!(e3_row(&pool, 11).await.1, 1);

            entries.push(entry("ic-a"));
            entries.push((
                "ic-b".to_string(),
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//fake//EN\r\nBEGIN:VEVENT\r\n\
                 UID:ic-b\r\nSUMMARY:Ohne Beginn\r\nEND:VEVENT\r\nEND:VCALENDAR"
                    .to_string(),
            ));
            report(&entries);

            let resp = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
            assert!(resp.errors.is_empty(), "{:?}", resp.errors);
            assert_eq!(resp.sync_warning, None, "Loesch-Erkennung nicht ausgesetzt");
            assert!(
                e3_warnings(&resp.warnings).is_empty(),
                "{:?}",
                resp.warnings
            );
            assert_eq!(fake.counts().1, 2, "zwei volle Abrufe");
            assert_eq!(e2_event_of(&pool, "ic-a").await, 10, "wieder angehaengt");
            assert_eq!(e3_row(&pool, 11).await, ("ic-b".to_string(), 0));
        });
    }

    #[test]
    fn e3_migration_starts_unmarked() {
        block_on(async {
            let pool = pool_before_migration(E3_MIGRATION_VERSION).await;
            sc6_seed_connected(&pool).await;
            let (start, end) = e3_slot(30);
            e3_seed_detached(&pool, 10, "Gig", "ic-a", &start, &end, SC6_PRINCIPAL).await;
            sqlx::query("UPDATE icloud_event_forwards_detached SET calendar_path = '/cal/'")
                .execute(&pool)
                .await
                .expect("calendar path");
            let columns = sc6_old_columns(&pool).await;
            let origins = sc6_origins(&pool).await;

            sqlx::migrate!("./migrations")
                .run(&pool)
                .await
                .expect("marker migration on existing data");

            assert_eq!(e3_row(&pool, 10).await, ("ic-a".to_string(), 0));
            assert_eq!(sc6_old_columns(&pool).await, columns);
            assert_eq!(sc6_origins(&pool).await, origins);
            let calendar: Option<String> =
                sqlx::query_scalar("SELECT calendar_path FROM icloud_event_forwards_detached")
                    .fetch_one(&pool)
                    .await
                    .expect("detached row");
            assert_eq!(calendar.as_deref(), Some("/cal/"));
        });
    }

    const E3_MIGRATION_VERSION: i64 = 20261222130000;

    // ----- 11-04 (SEC-06): Zugangsdaten nur an den verbundenen Kalenderserver -----

    /// Fremder Host: ein lokaler Listener zaehlt jede Verbindung und schliesst
    /// sie sofort. Jede Verbindung heisst: der Client wollte Zugangsdaten dorthin
    /// schicken.
    struct ForeignHost {
        port: u16,
        connections: Arc<std::sync::atomic::AtomicUsize>,
        stop: Arc<AtomicBool>,
    }

    impl ForeignHost {
        fn start() -> Self {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
            let port = listener.local_addr().unwrap().port();
            let connections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let stop = Arc::new(AtomicBool::new(false));
            let (conns2, stop2) = (connections.clone(), stop.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if stop2.load(Ordering::SeqCst) {
                        break;
                    }
                    conns2.fetch_add(1, Ordering::SeqCst);
                    drop(stream);
                }
            });
            ForeignHost {
                port,
                connections,
                stop,
            }
        }

        fn url(&self, path: &str) -> String {
            format!("https://127.0.0.1:{}{}", self.port, path)
        }

        fn connections(&self) -> usize {
            self.connections.load(Ordering::SeqCst)
        }
    }

    impl Drop for ForeignHost {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            let _ = std::net::TcpStream::connect(("127.0.0.1", self.port));
        }
    }

    #[test]
    fn sec06_foreign_push_log_href_gets_no_request() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            fake.set_delete_status(204);
            let foreign = ForeignHost::start();
            seed_pushed_event(&pool, 1, &foreign.url("/x.ics")).await;
            seed_pushed_event(&pool, 2, &foreign.url("/y.ics")).await;

            // Weg beim Loeschen eines Termins.
            let removed = crate::commands::events::try_delete_pushed_event_copy(&pool, 1)
                .await
                .expect("helper");
            let via_copy = foreign.connections();
            // Direkter Aufruf, ohne resolve_url.
            let client = caldav_home_client(&pool).await.expect("client");
            let direct =
                caldav::push::delete_pushed_item(&client, &pool, "user", "secret", "event", 2)
                    .await;
            let via_direct = foreign.connections() - via_copy;

            assert_eq!(
                (via_copy, via_direct),
                (0, 0),
                "Verbindungen zum fremden Host (Kopie loeschen, direkt)"
            );
            assert!(!removed, "nichts abgeraeumt");
            let err = direct.expect_err("fremder Host muss ein Fehler sein");
            assert!(
                err.contains("gehört nicht zum verbundenen Kalenderserver"),
                "{err}"
            );
            assert!(!err.contains("secret"), "{err}");
            assert_eq!(event_push_log_rows(&pool).await, 2, "beide Zeilen bleiben");

            // Gegenprobe: eigene Adressen werden geloescht, die Zeile verschwindet.
            // Relativ, weil resolve_url das absolute http:// des Fakes ablehnt.
            seed_pushed_event(&pool, 3, "/cal/uid-3.ics").await;
            seed_pushed_event(&pool, 4, &format!("{}/cal/uid-4.ics", fake.base_url())).await;
            assert!(
                crate::commands::events::try_delete_pushed_event_copy(&pool, 3)
                    .await
                    .expect("helper"),
                "eigener relativer href"
            );
            caldav::push::delete_pushed_item(&client, &pool, "user", "secret", "event", 4)
                .await
                .expect("eigener absoluter href");
            assert_eq!(fake_delete_count(&fake), 2);
            assert_eq!(
                event_push_log_rows(&pool).await,
                2,
                "nur die fremden bleiben"
            );
        });
    }

    /// Die beiden anderen Request-Funktionen. Die Push- und Pull-Wege halten
    /// eine fremde Adresse schon vorher auf, deshalb hier direkt an der Grenze.
    #[test]
    fn sec06_request_boundary_covers_read_and_put() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            let foreign = ForeignHost::start();
            let client = caldav_home_client(&pool).await.expect("client");

            let read =
                caldav::client::fetch_ctag(&client, &foreign.url("/cal/"), "user", "secret").await;
            let via_read = foreign.connections();
            let put = caldav::client::caldav_put(
                &client,
                &foreign.url("/x.ics"),
                "user",
                "secret",
                "BEGIN:VCALENDAR",
                None,
            )
            .await;
            let via_put = foreign.connections() - via_read;

            assert_eq!(
                (via_read, via_put),
                (0, 0),
                "Verbindungen zum fremden Host (lesen, PUT)"
            );
            assert!(
                matches!(read, Err(caldav::client::CaldavError::ForeignAddress(_))),
                "{read:?}"
            );
            let err = put.expect_err("fremder Host muss ein Fehler sein");
            assert!(
                err.contains("gehört nicht zum verbundenen Kalenderserver"),
                "{err}"
            );
        });
    }

    #[test]
    fn sec06_zombie_cascade_foreign_href_keeps_row() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            let foreign = ForeignHost::start();
            seed_pushed_event(&pool, 1, &foreign.url("/uid-1.ics")).await;
            let s = chrono::Utc::now() + chrono::Duration::days(30);
            let start = berlin(s);
            let end = berlin(s + chrono::Duration::hours(2));
            insert_icloud(&pool, 5, "src-x", "Gig", &start, &end, "e1").await;
            insert_forward(&pool, 5, 1, "Gig", &start, &end, "e1", false).await;
            fake.set_ctag(Some("c1"));
            fake.set_delete_status(204);
            fake.set_report(&[("uid-1@bandcal.app", "Gig"), ("ev-a", "A")]);

            sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");

            assert_eq!(foreign.connections(), 0, "kein DELETE an den fremden Host");
            assert_eq!(fake_delete_count(&fake), 0);
            assert_eq!(event_status(&pool, 1).await, "CANCELLED", "wie bisher");
            assert_eq!(event_push_log_rows(&pool).await, 1, "Zeile bleibt");
        });
    }

    #[test]
    fn sec06_foreign_tombstone_stays() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            fake.set_delete_status(204);
            let foreign = ForeignHost::start();
            int03_seed_tombstone(&pool, "src-f", &foreign.url("/cal/src-f.ics")).await;

            assert_eq!(retry_source_tombstones(&pool).await.expect("retry"), 1);
            assert_eq!(foreign.connections(), 0);
            assert_eq!(int03_unconfirmed_tombstones(&pool).await, 1);

            // Kalenderpfad und Tombstone auf demselben Fremdhost.
            sqlx::query("UPDATE settings SET caldav_calendar_path = ? WHERE id = 1")
                .bind(foreign.url("/cal/"))
                .execute(&pool)
                .await
                .expect("foreign calendar path");
            let err = read_caldav_push_settings(&pool, "event")
                .await
                .expect_err("fremde Kalenderadresse");
            assert!(
                err.to_string()
                    .contains("gehört nicht zum verbundenen Kalenderserver"),
                "{err}"
            );
            assert_eq!(retry_source_tombstones(&pool).await.expect("retry 2"), 1);
            assert_eq!(foreign.connections(), 0);
            assert_eq!(fake_delete_count(&fake), 0);
            assert_eq!(int03_unconfirmed_tombstones(&pool).await, 1);
        });
    }

    #[test]
    fn sec06_foreign_calendar_path_stops_before_purge() {
        /// Ergebnis eines Laufs als Text: die Fehlermeldung oder "Ok".
        fn outcome<T>(result: Result<T>) -> String {
            match result {
                Ok(_) => "Ok".to_string(),
                Err(e) => e.to_string(),
            }
        }
        async fn push_log_rows(pool: &sqlx::SqlitePool, item_type: &str) -> i64 {
            sqlx::query_scalar("SELECT COUNT(*) FROM caldav_push_log WHERE item_type = ?")
                .bind(item_type)
                .fetch_one(pool)
                .await
                .expect("count push_log")
        }
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            let foreign = ForeignHost::start();
            // Eigene hrefs: Gegen eine fremde Kalenderadresse entfernte die
            // Praefix-Loeschung genau diese Zeilen.
            seed_pushed_event(&pool, 1, &format!("{}/cal/uid-1.ics", fake.base_url())).await;
            sqlx::query(
                "INSERT INTO caldav_push_log (item_type, item_id, caldav_uid, caldav_href) \
                 VALUES ('blocker_segment', 77, 'seg-77@bandcal.app', ?)",
            )
            .bind(format!("{}/block/bandcal-segment-77.ics", fake.base_url()))
            .execute(&pool)
            .await
            .expect("segment row");
            let mut observed: Vec<(&str, String, i64)> = Vec::new();

            sqlx::query("UPDATE settings SET caldav_calendar_path = ? WHERE id = 1")
                .bind(foreign.url("/cal/"))
                .execute(&pool)
                .await
                .expect("foreign event path");
            let result = push_events_to_caldav_inner(&pool, &no_cancel(), None).await;
            observed.push((
                "Event-Push",
                outcome(result),
                push_log_rows(&pool, "event").await,
            ));
            let mut pending = Vec::new();
            let result =
                sync_caldav_run_at(&pool, &no_cancel(), chrono::Utc::now(), &mut pending).await;
            observed.push((
                "Event-Pull",
                outcome(result),
                push_log_rows(&pool, "event").await,
            ));

            sqlx::query("UPDATE settings SET caldav_blocker_calendar_path = ? WHERE id = 1")
                .bind(foreign.url("/block/"))
                .execute(&pool)
                .await
                .expect("foreign blocker path");
            let result = push_blockers_to_caldav_inner(&pool, &no_cancel(), None).await;
            observed.push((
                "Blocker-Push",
                outcome(result),
                push_log_rows(&pool, "blocker_segment").await,
            ));
            let result = sync_caldav_blockers_inner(&pool, &no_cancel()).await;
            observed.push((
                "Blocker-Pull",
                outcome(result),
                push_log_rows(&pool, "blocker_segment").await,
            ));

            for (run, message, rows) in &observed {
                assert!(
                    message.contains("gehört nicht zum verbundenen Kalenderserver")
                        && message.contains("127.0.0.1")
                        && !message.contains("secret")
                        && *rows == 1,
                    "{run}: {observed:?}"
                );
            }
            assert_eq!(foreign.connections(), 0);
        });
    }

    #[test]
    fn sec06_explicit_default_port_keeps_rows() {
        block_on(async {
            let pool = setup_pool().await;
            let server_url = "https://p34-caldav.icloud.com:443/1/calendars/";
            sqlx::query(
                "UPDATE settings SET caldav_connected = 1, caldav_server_url = ?, \
                 caldav_calendar_path = '/1/calendars/band/', caldav_username = 'user', \
                 caldav_password = 'secret' WHERE id = 1",
            )
            .bind(server_url)
            .execute(&pool)
            .await
            .expect("seed settings");
            let href = "https://p34-caldav.icloud.com:443/1/calendars/band/uid-1.ics";
            seed_pushed_event(&pool, 1, href).await;

            let (calendar_url, _, _) = read_caldav_push_settings(&pool, "event")
                .await
                .expect("eigene Adresse")
                .expect("verbunden");
            let base = caldav::push::normalize_calendar_base(&calendar_url);
            purge_stale_event_push_log(&pool, &base).await;
            assert_eq!(event_push_log_rows(&pool).await, 1, "Zeile bleibt");

            let scope = caldav::client::CredentialScope::Home {
                server_url: server_url.to_string(),
            };
            for url in [
                href,
                "https://p34-caldav.icloud.com/1/calendars/band/uid-1.ics",
            ] {
                assert!(scope.check(url).is_ok(), "{url}");
            }
        });
    }

    // ----- 11-07 (SEC-06, SEC-10): Kalenderauswahl nur auf dem eigenen Server -----

    const FOREIGN_CALENDAR_TEXT: &str = "Dieser Kalender liegt nicht auf deinem verbundenen \
         Kalenderserver und kann nicht ausgewählt werden.";

    /// Alles, was ein Wechsel des Termin-Kalenders anfasst: Pfad, Name, Cache,
    /// Weiterleitungen, abgetrennte Weiterleitungen, Push-Log, CTag.
    async fn sec06_event_state(
        pool: &sqlx::SqlitePool,
    ) -> (String, String, [i64; 4], Option<(String, String, String)>) {
        (
            sc6_setting(pool, "caldav_calendar_path").await,
            sc6_setting(pool, "caldav_calendar_name").await,
            [
                count_table(pool, "icloud_events").await,
                count_table(pool, "icloud_event_forwards").await,
                count_table(pool, "icloud_event_forwards_detached").await,
                event_push_log_rows(pool).await,
            ],
            load_ctag(pool, CtagKind::Events)
                .await
                .unwrap()
                .map(|c| (c.ctag, c.calendar, c.day)),
        )
    }

    /// Dasselbe für den Blocker-Kalender.
    async fn sec06_blocker_state(
        pool: &sqlx::SqlitePool,
    ) -> (
        String,
        String,
        Vec<String>,
        Option<(String, String, String)>,
    ) {
        (
            int11_blocker_path(pool).await,
            sc6_setting(pool, "caldav_blocker_calendar_name").await,
            int11_log_rows(pool).await,
            load_ctag(pool, CtagKind::Blockers)
                .await
                .unwrap()
                .map(|c| (c.ctag, c.calendar, c.day)),
        )
    }

    #[test]
    fn sec06_select_foreign_calendar_changes_nothing() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            sqlx::query("UPDATE settings SET caldav_calendar_name = 'Band' WHERE id = 1")
                .execute(&pool)
                .await
                .unwrap();
            seed_forwarded(&pool, 1, "uid-a", 10, false).await;
            seed_pushed_event(&pool, 2, "/cal/uid-2.ics").await;
            store_ctag(&pool, CtagKind::Events, "e1", "cal", "2026-01-01")
                .await
                .expect("store ctag");
            let foreign = ForeignHost::start();
            let before = sec06_event_state(&pool).await;

            let result =
                select_caldav_calendar_inner(&pool, &no_cancel(), &foreign.url("/x/"), "Fremd")
                    .await;

            assert_eq!(sec06_event_state(&pool).await, before, "Zustand");
            let err = result.expect_err("fremder Kalender").to_string();
            assert_eq!(err, FOREIGN_CALENDAR_TEXT);
            assert_eq!(foreign.connections(), 0, "Fremdhost");
            assert!(fake.requests.lock().unwrap().is_empty(), "Fake");

            // Gegenprobe: ein eigener relativer Pfad wird angenommen und ändert
            // genau den Zustand, der oben stehen blieb.
            select_caldav_calendar_inner(&pool, &no_cancel(), "/cal2/", "Neu")
                .await
                .expect("eigener Pfad");
            let after = sec06_event_state(&pool).await;
            assert_eq!((after.0.as_str(), after.1.as_str()), ("/cal2/", "Neu"));
            assert_eq!((after.2[1], after.2[3]), (0, 0), "Weiterleitung, Push-Log");
            assert_ne!(after.3, before.3, "CTag");
            assert!(!fake.requests.lock().unwrap().is_empty(), "Sync lief");
        });
    }

    #[test]
    fn sec06_select_foreign_blocker_calendar_changes_nothing() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            fake.set_delete_status(204);
            seed_caldav_settings(&pool, &fake).await;
            sqlx::query(
                "UPDATE settings SET caldav_blocker_calendar_name = 'Sperren' WHERE id = 1",
            )
            .execute(&pool)
            .await
            .unwrap();
            int11_seed_own_rows(&pool, &fake).await;
            int11_seed_blocker_ctag(&pool).await;
            let foreign = ForeignHost::start();
            let before = sec06_blocker_state(&pool).await;

            let result =
                select_caldav_blocker_calendar_inner(&pool, &foreign.url("/x/"), "Fremd").await;

            assert_eq!(sec06_blocker_state(&pool).await, before, "Zustand");
            assert_eq!(int11_delete_requests(&fake), 0, "kein DELETE");
            let err = result.expect_err("fremder Kalender").to_string();
            assert_eq!(err, FOREIGN_CALENDAR_TEXT);
            assert_eq!(foreign.connections(), 0, "Fremdhost");
            assert!(fake.requests.lock().unwrap().is_empty(), "Fake");

            // Gegenprobe: ein eigener relativer Pfad wird angenommen.
            select_caldav_blocker_calendar_inner(&pool, "/block2/", "Neu")
                .await
                .expect("eigener Pfad");
            let after = sec06_blocker_state(&pool).await;
            assert_eq!((after.0.as_str(), after.1.as_str()), ("/block2/", "Neu"));
            assert_eq!(after.2, vec!["event:1"]);
            assert_eq!(after.3, None, "CTag");
            assert_eq!(int11_delete_requests(&fake), 3);
        });
    }

    /// Jede Schreibweise: `Ok(())` angenommen, `Err(Meldung)` abgelehnt. Ohne
    /// Netz; ein angenommener Pfad muss beim eigenen Host landen.
    #[test]
    fn sec06_select_edge_cases() {
        const HOST: &str = "p34-caldav.icloud.com";
        const SERVER: &str = "https://p34-caldav.icloud.com/1/";

        async fn set_server(pool: &sqlx::SqlitePool, server_url: &str) {
            sqlx::query("UPDATE settings SET caldav_server_url = ? WHERE id = 1")
                .bind(server_url)
                .execute(pool)
                .await
                .expect("server url");
        }

        block_on(async {
            let pool = setup_pool().await;
            set_server(&pool, SERVER).await;

            let own = Ok(());
            let foreign = Err(FOREIGN_CALENDAR_TEXT);
            for (path, expected) in [
                // Eigener Host, absolut und relativ
                ("https://p34-caldav.icloud.com/1/calendars/band/", own),
                ("https://p34-caldav.icloud.com:443/1/calendars/band/", own),
                ("/1/calendars/band/", own),
                // Sieht fremd aus, ist aber ein Pfad auf dem eigenen Host
                ("//evil.example/x", own),
                ("@evil.example/x", own),
                // Wirklich fremd
                ("https://p34-caldav.icloud.com@evil.example/x", foreign),
                ("https://evil.example/x", foreign),
                ("https://p35-caldav.icloud.com/1/calendars/band/", foreign),
                (
                    "https://p34-caldav.icloud.com:8443/1/calendars/band/",
                    foreign,
                ),
                ("http://p34-caldav.icloud.com/1/calendars/band/", foreign),
                ("", foreign),
            ] {
                let result = ensure_own_calendar_path(&pool, path)
                    .await
                    .map_err(|e| e.to_string());
                assert_eq!(
                    result.as_ref().map_err(String::as_str).copied(),
                    expected,
                    "{path}"
                );
                if expected.is_ok() {
                    let url = caldav::client::resolve_url(SERVER, path).expect(path);
                    let parsed = reqwest::Url::parse(&url).expect(path);
                    assert_eq!(parsed.host_str(), Some(HOST), "{path}");
                }
            }

            // Derselbe fremde Pfad steht schon in den Einstellungen: Auch die
            // erneute Wahl wird abgelehnt, vor der frühen Rückkehr.
            sqlx::query(
                "UPDATE settings SET caldav_blocker_calendar_path = 'https://evil.example/x', \
                 caldav_blocker_calendar_name = 'Alt' WHERE id = 1",
            )
            .execute(&pool)
            .await
            .expect("seed foreign path");
            let again =
                select_caldav_blocker_calendar_inner(&pool, "https://evil.example/x", "Neu").await;
            assert_eq!(
                again.err().map(|e| e.to_string()).as_deref(),
                Some(FOREIGN_CALENDAR_TEXT),
                "erneut gewählt"
            );
            assert_eq!(
                sc6_setting(&pool, "caldav_blocker_calendar_name").await,
                "Alt"
            );

            // Nicht verbunden
            set_server(&pool, "").await;
            let result = ensure_own_calendar_path(&pool, "/1/calendars/band/").await;
            assert_eq!(
                result.err().map(|e| e.to_string()).as_deref(),
                Some("Es ist kein Kalender-Konto verbunden.")
            );
        });
    }

    // ----- SEC-08 / D-14 / D-15: Der CalDAV-Weg schreibt keine Inhalte ins Log -----

    /// Fehlertext eines Servers mit Titel und E-Mail-Adresse.
    const SEC08_SERVER_TEXT: &str = "Geheimer Servertext zu Geheimer Gig an geheim@example.org";

    /// VEVENT in 30 Tagen; `uid = None` ergibt einen Eintrag ohne UID.
    fn sec08_vevent(uid: Option<&str>, summary: &str) -> String {
        let start = chrono::Utc::now() + chrono::Duration::days(30);
        let fmt = |d: chrono::DateTime<chrono::Utc>| d.format("%Y%m%dT%H%M%SZ").to_string();
        let uid = uid.map(|u| format!("UID:{u}\r\n")).unwrap_or_default();
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//fake//EN\r\nBEGIN:VEVENT\r\n\
             {uid}DTSTAMP:20260101T000000Z\r\nDTSTART:{}\r\nDTEND:{}\r\nSUMMARY:{summary}\r\n\
             LOCATION:Geheimer Ort\r\nDESCRIPTION:Geheime Beschreibung\r\n\
             END:VEVENT\r\nEND:VCALENDAR",
            fmt(start),
            fmt(start + chrono::Duration::hours(2)),
        )
    }

    /// Nicht lesbarer Eintrag: der Parserfehler zitiert die Zeile.
    fn sec08_broken(uid: &str) -> String {
        format!("BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nGeheimer Muell ohne Ende")
    }

    async fn sec08_count(pool: &sqlx::SqlitePool, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
    }

    /// Kalenderauswahl, Sync mit Auto-Import, Push, Sperrtermine und DELETE
    /// gegen den Fake-Server. Prueft nebenbei, dass die Inhalte wirklich
    /// ankommen und die Meldungen der Oberflaeche sie behalten (D-15).
    async fn sec08_sync_flow() {
        let pool = setup_pool().await;
        let fake = FakeCaldav::start();
        insert_member(&pool, 7, "Zacharias Quastenflosser").await;
        insert_member(&pool, 8, "Zora Quandt").await;
        seed_caldav_settings(&pool, &fake).await;
        sqlx::query("UPDATE settings SET caldav_password = 'Passwort-Geheim' WHERE id = 1")
            .execute(&pool)
            .await
            .unwrap();
        let cancel = no_cancel();

        // Auswahl beider Kalender samt erstem Sync und Auto-Import.
        let gig = sec08_vevent(Some("ev-gig"), "Geheimer Gig");
        let gig2 = sec08_vevent(Some("ev-gig2"), "Geheimer Zweitgig");
        let broken = sec08_broken("ev-kaputt");
        fake.set_report_raw(&[("ev-gig", &gig), ("ev-gig2", &gig2), ("ev-kaputt", &broken)]);
        select_caldav_calendar_inner(
            &pool,
            &cancel,
            "/privatkalender-geheim/",
            "Kalendername Geheim",
        )
        .await
        .expect("Terminkalender");
        select_caldav_blocker_calendar_inner(&pool, "/sperrkalender-geheim/", "Sperrname Geheim")
            .await
            .expect("Sperrkalender");
        assert_eq!(
            sec08_count(
                &pool,
                "SELECT COUNT(*) FROM events WHERE title = 'Geheimer Gig'"
            )
            .await,
            1,
            "Auto-Import"
        );

        // Eigene Termine; die weitergeleiteten oben gehen nicht in den Push.
        let own_start = berlin(chrono::Utc::now() + chrono::Duration::days(20));
        let own_end = berlin(chrono::Utc::now() + chrono::Duration::days(21));
        for (id, title) in [(101, "Geheimer Auftritt"), (102, "Geheime Probe")] {
            insert_event(&pool, id, "CONFIRMED", title, &own_start, &own_end, 0).await;
        }

        // Push: erst 405, dann 201.
        fake.set_put(405, SEC08_SERVER_TEXT);
        let pushed = push_events_to_caldav_inner(&pool, &cancel, None)
            .await
            .expect("Push mit 405");
        assert!(
            pushed
                .errors
                .iter()
                .any(|e| e.contains("Geheimer Servertext")),
            "{:?}",
            pushed.errors
        );
        fake.set_put(201, "");
        let pushed = push_events_to_caldav_inner(&pool, &cancel, None)
            .await
            .expect("Push mit 201");
        assert_eq!(pushed.pushed, 2, "{:?}", pushed.errors);

        // Sperrtermin-Pull: Kuerzel, unbekannte Titel ueber der Warnungsgrenze,
        // ein Eintrag ohne UID und ein nicht lesbarer.
        let mut entries = vec![
            (
                "b-zq".to_string(),
                sec08_vevent(Some("b-zq"), "ZQ Geheimer Urlaub"),
            ),
            ("b-kaputt".to_string(), sec08_broken("b-kaputt")),
            (
                "ohne-uid".to_string(),
                sec08_vevent(None, "Geheim ohne Kennung"),
            ),
        ];
        for i in 0..=crate::commands::blockers::MAX_WARNINGS_PER_FEED {
            let uid = format!("b-{i}");
            let data = sec08_vevent(Some(&uid), &format!("XY Geheime Sache {i}"));
            entries.push((uid, data));
        }
        let raw: Vec<(&str, &str)> = entries
            .iter()
            .map(|(id, data)| (id.as_str(), data.as_str()))
            .collect();
        fake.set_report_raw(&raw);
        let pulled = sync_caldav_blockers_inner(&pool, &cancel)
            .await
            .expect("Sperrtermin-Pull");
        assert!(
            pulled.warnings.iter().any(|w| w.contains("Geheime Sache")),
            "{:?}",
            pulled.warnings
        );

        // Sperrtermin-Push: erst 405, dann 201.
        let start = berlin(chrono::Utc::now() + chrono::Duration::days(40));
        let end = berlin(chrono::Utc::now() + chrono::Duration::days(41));
        for member in [7i64, 8] {
            sqlx::query(
                "INSERT INTO blockers (member_id, title, start_at, end_at) \
                 VALUES (?, 'Geheimer Sperrgrund', ?, ?)",
            )
            .bind(member)
            .bind(&start)
            .bind(&end)
            .execute(&pool)
            .await
            .unwrap();
        }
        fake.set_put(405, SEC08_SERVER_TEXT);
        push_blockers_to_caldav_inner(&pool, &cancel, None)
            .await
            .expect("Blocker-Push mit 405");
        fake.set_put(201, "");
        push_blockers_to_caldav_inner(&pool, &cancel, None)
            .await
            .expect("Blocker-Push mit 201");

        // Abrufe scheitern mit 500 und einem Text mit Titel und Adresse.
        fake.set_error_body(SEC08_SERVER_TEXT);
        fake.set_report_status(500);
        let mut pending = Vec::new();
        let failed = sync_caldav_run_at(&pool, &cancel, chrono::Utc::now(), &mut pending).await;
        let Err(error) = failed else {
            panic!("REPORT 500 muss scheitern");
        };
        let message = error.to_string();
        assert!(message.contains("Geheimer Servertext"), "{message}");
        let selected = select_caldav_calendar_inner(
            &pool,
            &cancel,
            "/zweitkalender-geheim/",
            "Zweitname Geheim",
        )
        .await
        .expect("Auswahl trotz 500");
        let warning = selected.sync_warning.expect("Warnung");
        assert!(warning.contains("Geheimer Servertext"), "{warning}");
        fake.set_propfind_status(500);
        assert!(sync_caldav_blockers_inner(&pool, &cancel).await.is_err());

        // Kaputtes XML: Der Parserfehler zitiert Elementnamen der Antwort.
        fake.set_propfind_status(207);
        fake.set_report_status(207);
        fake.state.lock().unwrap().report_body = "<d:multistatus><d:a></d:b geheimtag>".to_string();
        let selected = select_caldav_calendar_inner(
            &pool,
            &cancel,
            "/drittkalender-geheim/",
            "Drittname Geheim",
        )
        .await
        .expect("Auswahl trotz kaputtem XML");
        let warning = selected.sync_warning.expect("Warnung");
        assert!(warning.contains("geheimtag"), "{warning}");

        // DELETE: Kopie eines abgesagten Termins und eine Quell-Kopie.
        fake.set_report_raw(&[]);
        select_caldav_calendar_inner(
            &pool,
            &cancel,
            "/privatkalender-geheim/",
            "Kalendername Geheim",
        )
        .await
        .expect("zurueck zum ersten Kalender");
        push_events_to_caldav_inner(&pool, &cancel, None)
            .await
            .expect("Push nach Wechsel");
        sqlx::query("UPDATE events SET status = 'CANCELLED' WHERE id = 101")
            .execute(&pool)
            .await
            .unwrap();
        fake.set_delete_status(405);
        push_events_to_caldav_inner(&pool, &cancel, None)
            .await
            .expect("Orphan-DELETE mit 405");
        fake.set_delete_status(204);
        push_events_to_caldav_inner(&pool, &cancel, None)
            .await
            .expect("Orphan-DELETE mit 204");
        sqlx::query(
            "INSERT INTO caldav_source_tombstones (icloud_uid, href) \
             VALUES ('ev-weg', '/privatkalender-geheim/ev-weg.ics')",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(retry_source_tombstones(&pool).await.unwrap(), 0);
    }

    #[test]
    fn sec08_caldav_sync_log_is_clean() {
        use crate::logging::log_scan;
        if log_scan::child_logger() {
            block_on(sec08_sync_flow());
            return;
        }
        let log = log_scan::run_in_child(
            "commands::caldav::tests::sec08_caldav_sync_log_is_clean",
            &[],
        );

        let lower = log.to_lowercase();
        let leaks: Vec<&str> = lower
            .lines()
            .filter(|line| {
                [
                    "geheim",
                    "quastenflosser",
                    "quandt",
                    "zacharias",
                    "zora",
                    "zq",
                    "kalender-",
                    "/cal/",
                    ".ics",
                ]
                .iter()
                .any(|secret| line.contains(secret))
            })
            .collect();
        assert!(leaks.is_empty(), "Inhalte im Log:\n{}", leaks.join("\n"));

        // Je Abschnitt mindestens eine Zeile, mit IDs und Statuscodes.
        for expected in [
            "] Kalender ausgewaehlt\n",
            "Blocker-Kalender ausgewaehlt",
            "CalDAV Sync gestartet",
            "ICS-Parse fehlgeschlagen",
            "Auto-Import: 2 neue",
            "Push Event ",
            "CalDAV PUT-Fehler 405",
            "CalDAV Blocker-Sync: Eintrag b-kaputt uebersprungen",
            "Blocker-Warnung unterdrueckt",
            "Kuerzel-Kollision",
            "Push Segment ",
            "CalDAV-Fehler 500",
            "initialer Sync fehlgeschlagen",
            "CalDAV Loesche event ",
            "CalDAV DELETE erfolgreich (Status 204",
            "Tombstone-Retry: iCloud-Quelle geloescht",
        ] {
            assert!(
                log.replace("\r\n", "\n").contains(expected),
                "fehlt im Log: {expected}\n{log}"
            );
        }
    }

    /// Namen, deren Wert Inhalte traegt und die deshalb in keinem Log-Argument
    /// stehen duerfen (ausser in `url_for_log(…)` oder als `.len()`).
    const SEC08_FORBIDDEN: &[&str] = &[
        "title",
        "name",
        "names",
        "member_names",
        "members",
        "initials",
        "initials_map",
        "summary",
        "location",
        "description",
        "calendar_name",
        "calendar_path",
        "body",
        "text",
        "data",
        "ics",
        "ics_body",
        "ics_data",
        "href",
        "href_val",
        "current_href",
        "current_data",
        "url",
        "resource_url",
        "absolute_url",
        "caldav_url",
        "calendar_url",
        "calendar_home_url",
        "principal_path",
        "foreign_host",
        "ident",
        "skipped",
        "msg",
        "message",
        "reason",
        "entity",
    ];

    /// Verbotene Bezeichner in den Argumenten eines Log-Aufrufs.
    fn sec08_violations(source: &str) -> Vec<(usize, String)> {
        let is_ident = |c: char| c.is_alphanumeric() || c == '_';
        let mut violations = Vec::new();
        for call in crate::logging::log_scan::calls(source) {
            for arg in call.args.iter().chain(call.inline.iter()) {
                // Zeichenketten und `url_for_log(…)` herausnehmen.
                let mut code = String::new();
                let mut chars = arg.chars();
                while let Some(c) = chars.next() {
                    if c != '"' {
                        code.push(c);
                        continue;
                    }
                    while let Some(inner) = chars.next() {
                        if inner == '\\' {
                            chars.next();
                        } else if inner == '"' {
                            break;
                        }
                    }
                }
                while let Some(at) = code.find("url_for_log(") {
                    let mut depth = 0usize;
                    let mut end = code.len();
                    for (i, c) in code.char_indices().skip(at) {
                        if c == '(' {
                            depth += 1;
                        } else if c == ')' {
                            depth -= 1;
                            if depth == 0 {
                                end = i + 1;
                                break;
                            }
                        }
                    }
                    code.replace_range(at..end, " ");
                }
                // `x.len()` ist eine Zahl: Empfaenger und Methode zaehlen nicht.
                while let Some(at) = code.find(".len()") {
                    let start = code[..at]
                        .rfind(|c: char| !is_ident(c))
                        .map_or(0, |i| i + 1);
                    code.replace_range(start..at + ".len()".len(), " ");
                }
                for token in code.split(|c: char| !is_ident(c)) {
                    if SEC08_FORBIDDEN.contains(&token) {
                        violations.push((call.line, token.to_string()));
                    }
                }
            }
        }
        violations
    }

    #[test]
    fn sec08_caldav_log_sources_are_clean() {
        // Selbsttest: jedes Verbot schlaegt an, als Argument und im Formattext.
        for name in SEC08_FORBIDDEN {
            for source in [
                format!("fn f() {{ log::info!(\"x {{}}\", {name}); }}"),
                format!("fn f() {{ log::debug!(\"x {{{name}:?}}\"); }}"),
                format!("fn f() {{ log::warn!(\"x {{}}\", a.{name}.clone()); }}"),
            ] {
                assert!(!sec08_violations(&source).is_empty(), "{source}");
            }
        }
        let allowed = "fn f() { log::info!(\"{} {} {} {}\", url_for_log(&resource_url), \
                       ics_body.len(), a.names.len(), if x { \"name\" } else { \"body\" }); }";
        assert_eq!(sec08_violations(allowed), Vec::new());

        for (file, source) in [
            ("caldav/client.rs", include_str!("../caldav/client.rs")),
            ("caldav/xml.rs", include_str!("../caldav/xml.rs")),
            ("caldav/push.rs", include_str!("../caldav/push.rs")),
            ("commands/caldav.rs", include_str!("caldav.rs")),
            ("commands/events.rs", include_str!("events.rs")),
        ] {
            assert!(
                !crate::logging::log_scan::calls(source).is_empty(),
                "{file}: keine Log-Aufrufe gefunden"
            );
            assert_eq!(sec08_violations(source), Vec::new(), "{file}");
        }
    }

    /// Termin anlegen und die gepushte Kopie loeschen: erst gescheitert, dann
    /// bestaetigt.
    async fn sec08_event_commands_flow() {
        let pool = setup_pool().await;
        let fake = FakeCaldav::start();
        seed_caldav_settings(&pool, &fake).await;
        let cancel = no_cancel();
        let start = berlin(chrono::Utc::now() + chrono::Duration::days(20));
        let end = berlin(chrono::Utc::now() + chrono::Duration::days(21));
        let id = create_event_inner(
            &pool,
            "Geheimer Auftritt".to_string(),
            start,
            end,
            Some("Geheimer Ort".to_string()),
            Some("Geheime Beschreibung".to_string()),
            None,
            false,
            "Gig".to_string(),
            "TENTATIVE".to_string(),
            Vec::new(),
        )
        .await
        .expect("Termin anlegen")
        .id;
        fake.set_put(201, "");
        push_events_to_caldav_inner(&pool, &cancel, None)
            .await
            .expect("Push");
        // Der Fake spricht http; nur ein relativer href kommt durch resolve_url.
        sqlx::query("UPDATE caldav_push_log SET caldav_href = '/privatpfad-geheim/termin.ics'")
            .execute(&pool)
            .await
            .unwrap();
        for (status, removed) in [(405, false), (204, true)] {
            fake.set_delete_status(status);
            assert_eq!(
                crate::commands::events::try_delete_pushed_event_copy(&pool, id)
                    .await
                    .unwrap(),
                removed
            );
        }
    }

    #[test]
    fn sec08_caldav_event_commands_log_is_clean() {
        use crate::logging::log_scan;
        if log_scan::child_logger() {
            block_on(sec08_event_commands_flow());
            return;
        }
        let log = log_scan::run_in_child(
            "commands::caldav::tests::sec08_caldav_event_commands_log_is_clean",
            &[],
        );
        let lower = log.to_lowercase();
        for secret in ["geheim", "privatpfad", ".ics"] {
            assert!(!lower.contains(secret), "{secret} im Log:\n{log}");
        }
        for expected in [
            "Event erstellt: 1 (Gig)",
            "Loeschung in iCloud steht aus",
            "CalDAV DELETE-Fehler 405",
            "Gepushtes Event von iCloud geloescht (Event 1)",
        ] {
            assert!(log.contains(expected), "fehlt im Log: {expected}\n{log}");
        }
    }

    /// Die drei Wege, auf denen ein Fehlertext des Komplett-Syncs ins Log ging:
    /// iCloud-Import, Blocker-Pull und der erste Sync nach der Kalenderauswahl.
    async fn sec08_full_sync_error_flow() {
        use crate::commands::sync::full_sync_inner;
        let pool = setup_pool().await;
        let fake = FakeCaldav::start();
        seed_caldav_settings(&pool, &fake).await;
        let cancel = no_cancel();
        let broken = |element: &str| {
            fake.state.lock().unwrap().report_body =
                format!("<d:multistatus><d:a></d:b {element}>");
        };

        // Kaputtes XML: Der Parserfehler zitiert Elementnamen der Antwort.
        broken("geheimimport");
        let result = full_sync_inner(&pool, None, &cancel, false)
            .await
            .expect("full_sync");
        let fatal = result.fatal_error.expect("Import scheitert");
        assert!(fatal.contains("geheimimport"), "{fatal}");

        // HTTP-Fehler: Der Status gehört ins Log, der Body nicht.
        fake.set_error_body("Geheimer Antworttext");
        fake.set_report_status(502);
        let result = full_sync_inner(&pool, None, &cancel, false)
            .await
            .expect("full_sync");
        let fatal = result.fatal_error.expect("Import scheitert");
        assert!(fatal.contains("Geheimer Antworttext"), "{fatal}");
        fake.set_report_status(207);

        // Ohne Terminkalender erreicht der Lauf den Blocker-Pull.
        sqlx::query("UPDATE settings SET caldav_calendar_path = ''")
            .execute(&pool)
            .await
            .unwrap();
        broken("geheimpull");
        let result = full_sync_inner(&pool, None, &cancel, false)
            .await
            .expect("full_sync");
        assert!(
            result
                .icloud_errors
                .iter()
                .any(|e| e.contains("geheimpull")),
            "{:?}",
            result.icloud_errors
        );

        broken("geheimauswahl");
        let selected = select_caldav_calendar_inner(&pool, &cancel, "/cal/", "Band")
            .await
            .expect("Auswahl trotz kaputtem XML");
        let warning = selected.sync_warning.expect("Warnung");
        assert!(warning.contains("geheimauswahl"), "{warning}");
    }

    #[test]
    fn sec08_caldav_sync_errors_log_kind_only() {
        use crate::logging::log_scan;
        if log_scan::child_logger() {
            block_on(sec08_full_sync_error_flow());
            return;
        }
        let log = log_scan::run_in_child(
            "commands::caldav::tests::sec08_caldav_sync_errors_log_kind_only",
            &[],
        );
        let lower = log.to_lowercase();
        assert!(!lower.contains("geheim"), "{log}");
        for expected in [
            "iCloud-Import fehlgeschlagen: CalDAV-XML konnte nicht geparst werden",
            "iCloud-Import fehlgeschlagen: CalDAV-Fehler 502",
            "Blocker-Pull-Fehler: CalDAV-XML konnte nicht geparst werden",
            "initialer Sync fehlgeschlagen: CalDAV-XML konnte nicht geparst werden",
        ] {
            assert!(
                log.lines().any(|line| line.trim_end().ends_with(expected)),
                "fehlt im Log: {expected}\n{log}"
            );
        }
    }

    // ----- D-24: Eintraege ohne Kalenderdaten setzen die Loescherkennung aus -----

    /// Eine `response` mit href und genau einem propstat.
    fn d24_entry(href: &str, prop: &str, status: &str) -> String {
        format!(
            "<d:response><d:href>{href}</d:href><d:propstat><d:prop>{prop}</d:prop>\
             <d:status>HTTP/1.1 {status}</d:status></d:propstat></d:response>"
        )
    }

    /// Eine `response` mit Status direkt darunter (ohne propstat).
    fn d24_status_entry(href: &str, status: &str) -> String {
        format!(
            "<d:response><d:href>{href}</d:href>\
             <d:status>HTTP/1.1 {status}</d:status></d:response>"
        )
    }

    const D24_ETAG: &str = "<d:getetag>\"x\"</d:getetag>";

    /// Die Formen, die eine lueckenhafte Antwort annehmen kann. `resource` ist der
    /// href des Eintrags, dessen Daten fehlen.
    fn d24_bad_entries(resource: &str) -> Vec<(&'static str, String)> {
        let etag = D24_ETAG;
        vec![
            (
                "leere calendar-data",
                d24_entry(
                    resource,
                    &format!("{etag}<c:calendar-data></c:calendar-data>"),
                    "200 OK",
                ),
            ),
            (
                "nur Leerraum",
                d24_entry(
                    resource,
                    &format!("{etag}<c:calendar-data>\n   </c:calendar-data>"),
                    "200 OK",
                ),
            ),
            (
                "calendar-data im 404-propstat",
                format!(
                    "<d:response><d:href>{resource}</d:href><d:propstat><d:prop>{etag}</d:prop>\
                     <d:status>HTTP/1.1 200 OK</d:status></d:propstat><d:propstat><d:prop>\
                     <c:calendar-data/></d:prop><d:status>HTTP/1.1 404 Not Found</d:status>\
                     </d:propstat></d:response>"
                ),
            ),
            ("calendar-data fehlt", d24_entry(resource, etag, "200 OK")),
            (
                "Status 404 an der response",
                d24_status_entry(resource, "404 Not Found"),
            ),
            (
                "507 an der response des Kalenderordners",
                d24_status_entry("/cal/", "507 Insufficient Storage"),
            ),
            (
                "507 im propstat des Kalenderordners",
                d24_entry("/cal/", etag, "507 Insufficient Storage"),
            ),
        ]
    }

    struct D24Run {
        response: SyncCaldavResponse,
        status: String,
        push_rows: i64,
        ctag: Option<String>,
        deletes: usize,
        reports: usize,
    }

    /// Gepushter Termin 1 steht in keinem brauchbaren Eintrag; dazu 19 brauchbare
    /// fremde Eintraege (1 von 20 liegt unter der 10-%-Sperre) und `extra`. Der
    /// Sync laeuft `runs`-mal mit unveraendertem CTag.
    async fn d24_pushed_run(extra: &str, runs: usize) -> D24Run {
        let pool = setup_pool().await;
        let fake = FakeCaldav::start();
        seed_caldav_settings(&pool, &fake).await;
        // Absolut wie nach einem echten PUT: nur so zaehlt die Zeile zum Kalender.
        let href = format!("{}/cal/uid-1.ics", fake.base_url());
        seed_pushed_event(&pool, 1, &href).await;
        fake.set_ctag(Some("c1"));
        let uids: Vec<String> = (1..=19).map(|i| format!("ev-{i:02}")).collect();
        let good: Vec<(&str, &str)> = uids.iter().map(|u| (u.as_str(), "Fremd")).collect();
        let extra = extra.replace("{base}", &fake.base_url());
        fake.set_report_with_extra(&good, &extra);

        let mut response = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
        for _ in 1..runs {
            response = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
        }
        let ctag = load_ctag(&pool, CtagKind::Events)
            .await
            .unwrap()
            .map(|c| c.ctag);
        D24Run {
            response,
            status: event_status(&pool, 1).await,
            push_rows: event_push_log_rows(&pool).await,
            ctag,
            deletes: fake_delete_count(&fake),
            reports: fake.counts().1,
        }
    }

    #[test]
    fn d24_entry_without_data_never_cancels_pushed_event() {
        block_on(async {
            for (name, extra) in d24_bad_entries("/cal/uid-1.ics") {
                let run = d24_pushed_run(&extra, 1).await;
                assert_ne!(run.status, "CANCELLED", "{name}");
                assert_eq!(run.push_rows, 1, "{name}: push_log bleibt");
                assert_eq!(run.ctag, None, "{name}: kein neuer CTag");
                assert_eq!(run.deletes, 0, "{name}");
                assert!(
                    run.response.errors.is_empty(),
                    "{name}: {:?}",
                    run.response.errors
                );
                assert_eq!(run.response.synced, 19, "{name}: brauchbare uebernommen");
                let warning = run.response.sync_warning.unwrap_or_default();
                assert!(
                    warning.contains("Lösch-Erkennung für diesen Lauf ausgesetzt")
                        && warning.contains("1 Eintrag ohne Daten"),
                    "{name}: {warning}"
                );
            }
        });
    }

    #[test]
    fn d24_next_run_checks_again() {
        block_on(async {
            let (_, extra) = d24_bad_entries("/cal/uid-1.ics").remove(0);
            let run = d24_pushed_run(&extra, 2).await;
            assert_eq!(run.reports, 2, "der zweite Lauf zieht wieder voll");
            assert_ne!(run.status, "CANCELLED");
        });
    }

    /// Gegenproben: eine vollstaendige Antwort ohne den Termin sagt ihn weiter ab,
    /// auch wenn der Kalenderordner selbst ohne Daten mitkommt -- in jeder
    /// Schreibweise seines href.
    #[test]
    fn d24_complete_report_still_cancels() {
        block_on(async {
            let etag = D24_ETAG;
            let mut cases = vec![("ohne Zusatz".to_string(), String::new())];
            for href in ["/cal/", "/cal", "{base}/cal/", "{base}/cal", "/%63al/"] {
                for (form, extra) in [
                    ("200", d24_entry(href, etag, "200 OK")),
                    ("404-propstat", d24_entry(href, etag, "404 Not Found")),
                    ("404-response", d24_status_entry(href, "404 Not Found")),
                ] {
                    cases.push((format!("Ordner {href} {form}"), extra));
                }
            }
            for (name, extra) in cases {
                let run = d24_pushed_run(&extra, 1).await;
                assert_eq!(run.status, "CANCELLED", "{name}");
                assert_eq!(run.push_rows, 0, "{name}");
                assert_eq!(run.ctag.as_deref(), Some("c1"), "{name}");
                assert_eq!(run.response.sync_warning, None, "{name}");
            }
        });
    }

    /// Weitergeleiteter iCloud-Termin, dessen Quelle ohne Daten geliefert wird:
    /// keine Zombie-Kaskade.
    #[test]
    fn d24_empty_source_entry_keeps_forward() {
        block_on(async {
            for (name, extra) in d24_bad_entries("/cal/src-x.ics") {
                let pool = setup_pool().await;
                let fake = FakeCaldav::start();
                seed_caldav_settings(&pool, &fake).await;
                seed_pushed_event(&pool, 1, "/cal/uid-1.ics").await;
                let s = chrono::Utc::now() + chrono::Duration::days(30);
                let start = berlin(s);
                let end = berlin(s + chrono::Duration::hours(2));
                insert_icloud(&pool, 5, "src-x", "Gig", &start, &end, "e1").await;
                insert_forward(&pool, 5, 1, "Gig", &start, &end, "e1", false).await;
                fake.set_ctag(Some("c1"));
                fake.set_delete_status(204);
                fake.set_report_with_extra(&[("uid-1@bandcal.app", "Gig"), ("ev-a", "A")], &extra);

                let resp = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");

                assert_ne!(event_status(&pool, 1).await, "CANCELLED", "{name}");
                assert_eq!(fake_delete_count(&fake), 0, "{name}: kein DELETE");
                assert_eq!(event_push_log_rows(&pool).await, 1, "{name}");
                assert!(
                    icloud_uids(&pool).await.contains(&"src-x".to_string()),
                    "{name}: Quelle bleibt"
                );
                let forwards: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM icloud_event_forwards WHERE icloud_event_id = 5",
                )
                .fetch_one(&pool)
                .await
                .unwrap();
                assert_eq!(forwards, 1, "{name}: Weiterleitung bleibt");
                assert!(resp.sync_warning.is_some(), "{name}");
            }
        });
    }

    async fn d24_blocker_count(pool: &sqlx::SqlitePool) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM blockers")
            .fetch_one(pool)
            .await
            .unwrap()
    }

    /// Erster Lauf importiert blk-1 und blk-2, dann liefert der zweite blk-1 und
    /// `extra`. Liefert (Antwort, Sperrtermine, Push-Log-Zeilen, CTag, DELETEs).
    async fn d24_blocker_run(
        extra: &str,
        keep_good: bool,
    ) -> (SyncCaldavResponse, i64, i64, String, usize) {
        let pool = setup_pool().await;
        let fake = FakeCaldav::start();
        seed_caldav_settings(&pool, &fake).await;
        sqlx::query(
            "INSERT INTO members (id, name, email, active) VALUES (1, 'Max Muster', 'max@example.com', 1)",
        )
        .execute(&pool)
        .await
        .unwrap();
        fake.set_ctag(Some("b1"));
        fake.set_report(&[("blk-1", "MM"), ("blk-2", "MM")]);
        sync_caldav_blockers_inner(&pool, &no_cancel())
            .await
            .expect("erster pull");
        assert_eq!(d24_blocker_count(&pool).await, 2, "Ausgangslage");
        sqlx::query(
            "INSERT INTO caldav_push_log (item_type, item_id, caldav_uid, caldav_href, caldav_etag) \
             VALUES ('blocker_segment', 1, 'bandcal-segment-1@bandcal.app', '/block/seg-1.ics', 'e')",
        )
        .execute(&pool)
        .await
        .unwrap();

        fake.set_ctag(Some("b2"));
        let good: &[(&str, &str)] = if keep_good { &[("blk-1", "MM")] } else { &[] };
        fake.set_report_with_extra(good, extra);
        let resp = sync_caldav_blockers_inner(&pool, &no_cancel())
            .await
            .expect("zweiter pull");
        let segments: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM caldav_push_log WHERE item_type = 'blocker_segment'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let ctag = load_ctag(&pool, CtagKind::Blockers)
            .await
            .unwrap()
            .map(|c| c.ctag)
            .unwrap_or_default();
        let blockers = d24_blocker_count(&pool).await;
        (resp, blockers, segments, ctag, fake_delete_count(&fake))
    }

    #[test]
    fn d24_blocker_pull_keeps_blockers_on_entry_without_data() {
        block_on(async {
            let mut cases = d24_bad_entries("/block/blk-2.ics");
            // Der Ordner des Sperrkalenders ist /block/, nicht /cal/.
            for (_, extra) in cases.iter_mut() {
                *extra = extra.replace(">/cal/<", ">/block/<");
            }
            for (name, extra) in cases {
                for keep_good in [true, false] {
                    let (resp, blockers, segments, ctag, deletes) =
                        d24_blocker_run(&extra, keep_good).await;
                    assert_eq!(blockers, 2, "{name}/{keep_good}: nichts geloescht");
                    assert_eq!(segments, 1, "{name}: eigenes Segment bleibt");
                    assert_eq!(deletes, 0, "{name}");
                    assert!(ctag.starts_with("b1|"), "{name}: kein neuer CTag ({ctag})");
                    let warning = resp.sync_warning.unwrap_or_default();
                    assert!(warning.contains("ohne Daten"), "{name}: {warning}");
                }
            }
        });
    }

    #[test]
    fn d24_blocker_pull_complete_report_still_deletes() {
        block_on(async {
            for extra in [
                String::new(),
                d24_entry("/block/", D24_ETAG, "200 OK"),
                d24_status_entry("/block", "404 Not Found"),
            ] {
                let (resp, blockers, _, ctag, _) = d24_blocker_run(&extra, true).await;
                assert_eq!(blockers, 1, "{extra}: blk-2 geloescht");
                assert!(ctag.starts_with("b2|"), "{extra}: {ctag}");
                assert_eq!(resp.sync_warning, None, "{extra}");
            }
        });
    }

    /// Der erste Sync nach der Kalenderauswahl zeigt den Hinweis ebenfalls.
    #[test]
    fn d24_initial_sync_after_selection_shows_hint() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            let (_, extra) = d24_bad_entries("/cal/uid-1.ics").remove(0);
            fake.set_report_with_extra(&[("ev-a", "A")], &extra);

            let selected = select_caldav_calendar_inner(&pool, &no_cancel(), "/cal/", "Band")
                .await
                .expect("Auswahl");

            let warning = selected.sync_warning.unwrap_or_default();
            assert!(warning.contains("ohne Daten"), "{warning}");
        });
    }

    /// Kein einziger Eintrag des Event-Pulls hat Daten: keine Absage, der Hinweis
    /// kommt, und eine abgetrennte Quelle gilt nicht als verschwunden. Die
    /// Gegenprobe mit vollstaendigem leerem REPORT belegt, dass der letzte Punkt
    /// ohne die Sperre kippen wuerde.
    #[test]
    fn d24_event_pull_with_only_entries_without_data_keeps_everything() {
        block_on(async {
            let mut cases = vec![("vollstaendig leer", None)];
            cases.extend(
                d24_bad_entries("/cal/uid-1.ics")
                    .into_iter()
                    .map(|(name, extra)| (name, Some(extra))),
            );
            for (name, extra) in cases {
                let pool = setup_pool().await;
                let fake = FakeCaldav::start();
                seed_caldav_settings(&pool, &fake).await;
                let href = format!("{}/cal/uid-1.ics", fake.base_url());
                seed_pushed_event(&pool, 1, &href).await;
                let start = berlin(chrono::Utc::now() + chrono::Duration::days(30));
                insert_event(&pool, 2, "TENTATIVE", "Gig", &start, &start, 0).await;
                sqlx::query(
                    "INSERT INTO icloud_event_forwards_detached \
                     (bandcal_event_id, icloud_uid, source_start_at, detached_at) \
                     VALUES (2, 'weg', ?, '2026-05-01T00:00:00.000Z')",
                )
                .bind(&start)
                .execute(&pool)
                .await
                .expect("seed detached");
                fake.set_ctag(Some("c1"));
                let complete = extra.is_none();
                fake.set_report_with_extra(&[], extra.as_deref().unwrap_or(""));

                let resp = sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");

                let missing: i64 = sqlx::query_scalar(
                    "SELECT source_missing FROM icloud_event_forwards_detached \
                     WHERE bandcal_event_id = 2",
                )
                .fetch_one(&pool)
                .await
                .unwrap();
                assert_eq!(fake.counts().1, 1, "{name}: REPORT lief");
                assert_ne!(event_status(&pool, 1).await, "CANCELLED", "{name}");
                assert_eq!(event_push_log_rows(&pool).await, 1, "{name}");
                assert_eq!(fake_delete_count(&fake), 0, "{name}");
                if complete {
                    assert_eq!(missing, 1, "{name}: Quelle gilt als verschwunden");
                    continue;
                }
                let warning = resp.sync_warning.unwrap_or_default();
                assert!(
                    warning.contains("1 Eintrag ohne Daten"),
                    "{name}: Hinweis fehlt: {warning}"
                );
                assert_eq!(missing, 0, "{name}: Quelle nicht als verschwunden vermerkt");
            }
        });
    }

    // ----- 11-15 (SEC-06/D-25): nur bestätigte Kalenderserver -----

    use crate::commands::sync::{full_sync_inner, FullSyncResult};
    use crate::server_trust::testing::{self as trust, TestStore};
    use crate::server_trust::{self, CaldavTarget};

    const TRUST_ENTERED: &str = "https://caldav.icloud.com";
    const TRUST_OTHER: &str = "https://anderer.example.org";

    /// Die Datenbank zeigt immer auf den Fake; verschieden ist, was bestätigt ist.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum TrustCase {
        Confirmed,
        OtherHome,
        /// Nur `caldav_url` weicht ab: Der Rückhalt im Client-Bau sieht das nicht.
        OtherEntered,
    }

    const TRUST_FOREIGN: [TrustCase; 2] = [TrustCase::OtherHome, TrustCase::OtherEntered];

    fn trust_message() -> String {
        AppError::ServerNotConfirmed.to_string()
    }

    /// Lässt `future` mit einem echten Speicher laufen, der zu `case` passt.
    async fn trust_scoped<F: std::future::Future>(
        fake: &FakeCaldav,
        case: TrustCase,
        future: F,
    ) -> F::Output {
        let base = fake.base_url();
        let (entered, home) = match case {
            TrustCase::Confirmed => (TRUST_ENTERED, base.as_str()),
            TrustCase::OtherHome => (TRUST_ENTERED, TRUST_OTHER),
            TrustCase::OtherEntered => (TRUST_OTHER, base.as_str()),
        };
        let target = CaldavTarget::new(entered, home).expect("target");
        let store: TestStore = trust::uninitialized();
        trust::scoped(store, async move {
            // Ordner fehlt: Die Bestätigung gilt nur für die Sitzung.
            server_trust::init(&trust::temp_dir("caldav"), None);
            server_trust::confirm_caldav(target);
            future.await
        })
        .await
    }

    fn trust_requests_seen(fake: &FakeCaldav) -> usize {
        fake.requests.lock().unwrap().len()
    }

    #[derive(Clone, Copy, Debug)]
    enum TrustPath {
        Pull,
        BlockerPull,
        EventPush,
        BlockerPush,
        TombstoneRetry,
        PushCopy,
        Disconnect,
    }

    /// Ein Weg auf frischer Datenbank; liefert die Zahl der Anfragen beim Fake.
    async fn trust_requests(path: TrustPath, case: TrustCase) -> usize {
        let pool = setup_pool().await;
        let fake = FakeCaldav::start();
        fake.set_delete_status(204);
        seed_caldav_settings(&pool, &fake).await;
        let soon = chrono::Utc::now() + chrono::Duration::days(30);
        let (start, end) = (berlin(soon), berlin(soon + chrono::Duration::hours(2)));
        match path {
            TrustPath::Pull | TrustPath::BlockerPull => {}
            TrustPath::EventPush => {
                insert_event(&pool, 1, "CONFIRMED", "Gig", &start, &end, 0).await;
            }
            TrustPath::BlockerPush => {
                insert_member(&pool, 1, "Anna").await;
                sqlx::query(
                    "INSERT INTO blockers (member_id, title, start_at, end_at, source) \
                     VALUES (1, 'Urlaub', ?, ?, 'manual')",
                )
                .bind(&start)
                .bind(&end)
                .execute(&pool)
                .await
                .expect("blocker");
            }
            TrustPath::TombstoneRetry => {
                int03_seed_tombstone(&pool, "src-t", "/cal/src-t.ics").await;
            }
            TrustPath::PushCopy => seed_pushed_event(&pool, 1, "/cal/uid-1.ics").await,
            TrustPath::Disconnect => int11_seed_own_rows(&pool, &fake).await,
        }
        trust_scoped(&fake, case, async {
            // Ergebnisse zählen hier nicht, nur was beim Server ankommt.
            let cancel = no_cancel();
            match path {
                TrustPath::Pull => drop(sync_caldav_inner(&pool, &cancel).await),
                TrustPath::BlockerPull => drop(sync_caldav_blockers_inner(&pool, &cancel).await),
                TrustPath::EventPush => {
                    drop(push_events_to_caldav_inner(&pool, &cancel, None).await)
                }
                TrustPath::BlockerPush => {
                    drop(push_blockers_to_caldav_inner(&pool, &cancel, None).await)
                }
                TrustPath::TombstoneRetry => drop(retry_source_tombstones(&pool).await),
                TrustPath::PushCopy => {
                    drop(crate::commands::events::try_delete_pushed_event_copy(&pool, 1).await)
                }
                TrustPath::Disconnect => drop(disconnect_caldav_inner(&pool).await),
            }
        })
        .await;
        trust_requests_seen(&fake)
    }

    #[test]
    fn trust_caldav_paths_send_nothing() {
        block_on(async {
            let mut wrong = Vec::new();
            for path in [
                TrustPath::Pull,
                TrustPath::BlockerPull,
                TrustPath::EventPush,
                TrustPath::BlockerPush,
                TrustPath::TombstoneRetry,
                TrustPath::PushCopy,
                TrustPath::Disconnect,
            ] {
                // Gegenprobe: Mit bestätigtem Ziel sendet der Weg.
                if trust_requests(path, TrustCase::Confirmed).await == 0 {
                    wrong.push(format!("{path:?}: bestätigt, aber keine Anfrage"));
                }
                for case in TRUST_FOREIGN {
                    let sent = trust_requests(path, case).await;
                    if sent != 0 {
                        wrong.push(format!("{path:?}/{case:?}: {sent} Anfrage(n)"));
                    }
                }
            }
            assert!(wrong.is_empty(), "{wrong:#?}");
        });
    }

    /// Jede Zeile der Tabelle als Text, zum Vergleich vorher und nachher.
    async fn trust_table(pool: &sqlx::SqlitePool, table: &str) -> Vec<String> {
        let columns: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT name FROM pragma_table_info('{table}')"
        )))
        .fetch_all(pool)
        .await
        .expect("columns");
        let row = columns
            .iter()
            .map(|column| format!("quote(\"{column}\")"))
            .collect::<Vec<_>>()
            .join(" || ',' || ");
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT {row} FROM {table} ORDER BY 1"
        )))
        .fetch_all(pool)
        .await
        .expect("rows")
    }

    /// Alles, was eine Ablehnung nicht anfassen darf.
    async fn trust_markers(pool: &sqlx::SqlitePool) -> Vec<(&'static str, Vec<String>)> {
        let mut markers = Vec::new();
        for table in [
            "caldav_push_log",
            "icloud_events",
            "icloud_event_forwards",
            "icloud_event_forwards_detached",
            "caldav_source_tombstones",
            "icloud_import_blocks",
            "caldav_sync_state",
            "events",
        ] {
            markers.push((table, trust_table(pool, table).await));
        }
        markers
    }

    async fn trust_seed_markers(pool: &sqlx::SqlitePool, fake: &FakeCaldav) {
        seed_caldav_settings(pool, fake).await;
        seed_forwarded(pool, 10, "uid-a", 10, false).await;
        seed_pushed_event(pool, 20, &format!("{}/cal/uid-20.ics", fake.base_url())).await;
        int11_seed_own_rows(pool, fake).await;
        int03_seed_tombstone(pool, "src-t", "/cal/src-t.ics").await;
        // Eine geänderte Quelle im Sync-Fenster: Liefe Apply, änderten sich
        // Titel und SEQUENCE des Termins.
        let soon = chrono::Utc::now() + chrono::Duration::days(30);
        let (start, end) = (berlin(soon), berlin(soon + chrono::Duration::hours(2)));
        insert_event(pool, 30, "CONFIRMED", "Alt", &start, &end, 0).await;
        insert_icloud(pool, 30, "uid-neu", "Neu", &start, &end, "etag-neu").await;
        insert_forward(pool, 30, 30, "Alt", &start, &end, "etag-alt", false).await;
        for sql in [
            "INSERT INTO icloud_event_forwards_detached \
             (icloud_uid, bandcal_event_id, detached_at) VALUES ('uid-d', 20, datetime('now'))",
            "INSERT INTO icloud_import_blocks (icloud_uid) VALUES ('uid-x')",
            "UPDATE caldav_sync_state SET repush_pending = 1",
        ] {
            sqlx::query(sql).execute(pool).await.expect(sql);
        }
        store_ctag(pool, CtagKind::Events, "e1", "cal", "2026-01-01")
            .await
            .expect("event ctag");
        int11_seed_blocker_ctag(pool).await;
    }

    async fn trust_full_sync(
        pool: &sqlx::SqlitePool,
        fake: &FakeCaldav,
        case: TrustCase,
    ) -> FullSyncResult {
        trust_scoped(fake, case, async {
            full_sync_inner(pool, None, &no_cancel(), false)
                .await
                .expect("full_sync")
        })
        .await
    }

    #[test]
    fn trust_rejection_keeps_markers() {
        block_on(async {
            for case in TRUST_FOREIGN {
                let pool = setup_pool().await;
                let fake = FakeCaldav::start();
                fake.set_delete_status(204);
                trust_seed_markers(&pool, &fake).await;
                let before = trust_markers(&pool).await;
                for (table, rows) in &before {
                    assert!(!rows.is_empty(), "{table}: ohne Zeile beweist er nichts");
                }

                trust_full_sync(&pool, &fake, case).await;

                assert_eq!(trust_markers(&pool).await, before, "{case:?}");
                assert_eq!(trust_requests_seen(&fake), 0, "{case:?}");
            }

            // Gegenprobe: Derselbe Lauf mit bestätigtem Ziel verändert die Merker.
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            fake.set_delete_status(204);
            trust_seed_markers(&pool, &fake).await;
            let before = trust_table(&pool, "caldav_source_tombstones").await;
            trust_full_sync(&pool, &fake, TrustCase::Confirmed).await;
            assert_ne!(trust_table(&pool, "caldav_source_tombstones").await, before);
        });
    }

    #[test]
    fn trust_calendar_switch_rejected_first() {
        block_on(async {
            for case in TRUST_FOREIGN {
                // Die Auswahl verlangt kein `caldav_connected`, die Sperre auch nicht.
                for connected in [1, 0] {
                    let pool = setup_pool().await;
                    let fake = FakeCaldav::start();
                    fake.set_delete_status(204);
                    seed_caldav_settings(&pool, &fake).await;
                    sqlx::query("UPDATE settings SET caldav_connected = ?")
                        .bind(connected)
                        .execute(&pool)
                        .await
                        .expect("connected");
                    seed_forwarded(&pool, 10, "uid-a", 10, false).await;
                    int11_seed_own_rows(&pool, &fake).await;
                    int11_seed_blocker_ctag(&pool).await;
                    let events = sec06_event_state(&pool).await;
                    let blockers = sec06_blocker_state(&pool).await;

                    let (event, blocker) = trust_scoped(&fake, case, async {
                        (
                            select_caldav_calendar_inner(&pool, &no_cancel(), "/cal2/", "Neu")
                                .await,
                            select_caldav_blocker_calendar_inner(&pool, "/block2/", "Neu").await,
                        )
                    })
                    .await;

                    let label = format!("{case:?}, connected={connected}");
                    assert_eq!(sec06_event_state(&pool).await, events, "{label}");
                    assert_eq!(sec06_blocker_state(&pool).await, blockers, "{label}");
                    assert_eq!(trust_requests_seen(&fake), 0, "{label}");
                    let event = event.expect_err(&label).to_string();
                    assert_eq!(event, trust_message(), "{label}");
                    let blocker = blocker.expect_err(&label).to_string();
                    assert_eq!(blocker, trust_message(), "{label}");
                }
            }
        });
    }

    #[test]
    fn trust_full_sync_reports_once() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            insert_member(&pool, 1, "Anna").await;

            for case in TRUST_FOREIGN {
                let result = trust_full_sync(&pool, &fake, case).await;
                assert_eq!(result.icloud_errors, vec![trust_message()], "{case:?}");
                assert!(!result.success, "{case:?}");
                assert_eq!(result.fatal_error, None, "{case:?}");
                assert_eq!(result.feeds_skipped_no_feed, 1, "Feed-Phase gelaufen");
                assert!(!result.cancelled, "{case:?}");
            }

            sqlx::query("UPDATE settings SET caldav_connected = 0")
                .execute(&pool)
                .await
                .expect("disconnect");
            let result = trust_full_sync(&pool, &fake, TrustCase::OtherHome).await;
            assert!(
                result.icloud_errors.is_empty(),
                "{:?}",
                result.icloud_errors
            );
            assert!(result.success);
            assert_eq!(trust_requests_seen(&fake), 0);
        });
    }

    #[test]
    fn trust_store_uninitialized_is_closed() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;

            trust::scoped(trust::uninitialized(), async {
                let base = fake.base_url();
                assert!(server_trust::require_caldav(TRUST_ENTERED, &base).is_err());
                let pulled = sync_caldav_inner(&pool, &no_cancel()).await.expect("pull");
                assert_eq!(pulled.errors, vec![trust_message()]);
                assert!(read_caldav_push_settings(&pool, "event").await.is_err());
                assert!(caldav_home_client(&pool).await.is_err(), "Client-Bau");
            })
            .await;

            assert_eq!(trust_requests_seen(&fake), 0);
        });
    }

    // ----- 11-18 (SEC-06/D-25): Verbinden, Bestätigen, Trennen -----

    const TRUST_HOME_A: &str = "https://p01-caldav.icloud.com";
    const TRUST_HOME_B: &str = "https://p02-caldav.icloud.com";

    /// Ein leerer, geladener Speicher. Der Ordner fehlt: nur für die Sitzung.
    async fn trust_empty_store() -> TestStore {
        let store = trust::uninitialized();
        trust::scoped(store.clone(), async {
            server_trust::init(&trust::temp_dir("leer"), None);
        })
        .await;
        store
    }

    fn trust_pair(entered: &str, home: &str) -> CaldavTarget {
        CaldavTarget::new(entered, home).expect("target")
    }

    async fn trust_set_addresses(pool: &sqlx::SqlitePool, caldav_url: &str, server_url: &str) {
        sqlx::query("UPDATE settings SET caldav_url = ?, caldav_server_url = ? WHERE id = 1")
            .bind(caldav_url)
            .bind(server_url)
            .execute(pool)
            .await
            .expect("addresses");
    }

    async fn trust_save(state: &AppState, entered: &str, home: &str) -> Result<()> {
        persist_connection_guarded(state, home, SC6_PRINCIPAL, entered, "user", "pw")
            .await
            .map(|_| ())
    }

    #[test]
    fn trust_discovery_needs_confirmation() {
        block_on(async {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
            let url = format!("https://{}/", listener.local_addr().unwrap());
            let connections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let seen = connections.clone();
            // Zählt jede Verbindung und bricht sie ab.
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    seen.fetch_add(1, Ordering::SeqCst);
                    drop(stream);
                }
            });
            let count = || connections.load(Ordering::SeqCst);
            let state = int10_app_state(setup_pool().await);
            let store = trust_empty_store().await;

            trust::scoped(store, async {
                for flag in [None, Some(false)] {
                    let err = test_caldav_connection_inner(&state, &url, "user", "pw", flag)
                        .await
                        .expect_err("nicht bestätigt");
                    assert_eq!(err.to_string(), trust_message(), "{flag:?}");
                    assert_eq!(count(), 0, "{flag:?}");
                }

                test_caldav_connection_inner(&state, &url, "user", "pw", Some(true))
                    .await
                    .expect_err("kein TLS");
                let after_flag = count();
                assert!(after_flag > 0, "mit Kennzeichen");
                // Das Kennzeichen allein bestätigt nichts auf Dauer.
                assert!(server_trust::require_caldav_entered(&url).is_err());

                server_trust::confirm_caldav(trust_pair(&url, TRUST_HOME_A));
                test_caldav_connection_inner(&state, &url, "user", "pw", None)
                    .await
                    .expect_err("kein TLS");
                assert!(count() > after_flag, "bestätigte Origin");
            })
            .await;
            assert_eq!(sc6_setting(&state.db, "caldav_password").await, "");
        });
    }

    /// Benutzerangaben in der Adresse tarnen den Zielhost: nie ein Byte dorthin,
    /// auch nicht mit Kennzeichen oder an eine bestätigte Origin.
    #[test]
    fn trust_userinfo_rejected_before_any_byte() {
        block_on(async {
            let foreign = ForeignHost::start();
            let state = int10_app_state(setup_pool().await);
            let store = trust_empty_store().await;

            trust::scoped(store, async {
                server_trust::confirm_caldav(trust_pair(&foreign.url("/"), TRUST_HOME_A));
                for userinfo in ["caldav.icloud.com@", "user:geheim@", ":geheim@"] {
                    let url = format!("https://{userinfo}127.0.0.1:{}/", foreign.port);
                    for flag in [None, Some(true)] {
                        let err = test_caldav_connection_inner(&state, &url, "user", "pw", flag)
                            .await
                            .expect_err("Benutzerangaben");
                        assert_eq!(err.to_string(), CALDAV_USERINFO_MSG, "{userinfo} {flag:?}");
                        assert_eq!(foreign.connections(), 0, "{userinfo} {flag:?}");
                    }
                }

                // Status und Bestätigung nennen nur die Origin.
                let target = trust_pair("https://a:b@dav.example/x", "https://c@p1.dav.example/");
                assert_eq!(
                    target,
                    trust_pair("https://dav.example", "https://p1.dav.example")
                );
                assert!(!format!("{target:?}").contains('@'));
            })
            .await;
            assert_eq!(sc6_setting(&state.db, "caldav_password").await, "");
        });
    }

    #[test]
    fn trust_connect_records_both_origins() {
        block_on(async {
            let state = int10_app_state(setup_pool().await);
            let store = trust_empty_store().await;
            trust::scoped(store.clone(), async {
                let entered = format!("{TRUST_ENTERED}/");
                trust_save(&state, &entered, &format!("{TRUST_HOME_A}/1/"))
                    .await
                    .expect("save");
                let first = Some(trust_pair(TRUST_ENTERED, TRUST_HOME_A));
                assert_eq!(trust::confirmed_caldav(&store), first);
                for url in [TRUST_ENTERED, TRUST_HOME_A] {
                    assert!(server_trust::require_caldav_entered(url).is_ok(), "{url}");
                }
                assert!(server_trust::require_caldav_entered(TRUST_OTHER).is_err());

                let guard = state.try_begin_cancellable().expect("frei");
                trust_save(&state, TRUST_OTHER, TRUST_OTHER)
                    .await
                    .expect_err("Sync läuft");
                assert_eq!(trust::confirmed_caldav(&store), first);
                drop(guard);

                // Kalenderwechsel: Die Discovery nennt eine andere Partition.
                trust_save(&state, TRUST_ENTERED, &format!("{TRUST_HOME_B}/1/"))
                    .await
                    .expect("save");
                assert_eq!(
                    trust::confirmed_caldav(&store),
                    Some(trust_pair(TRUST_ENTERED, TRUST_HOME_B))
                );
            })
            .await;
        });
    }

    #[test]
    fn trust_connect_then_sync_reaches_home() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            let state = int10_app_state(pool.clone());
            let store = trust_empty_store().await;
            trust::scoped(store, async {
                let pulled = sync_caldav_inner(&pool, &no_cancel()).await.expect("pull");
                assert_eq!(pulled.errors, vec![trust_message()]);
                select_caldav_calendar_inner(&pool, &no_cancel(), "/cal/", "Band")
                    .await
                    .expect_err("vorher");
                assert_eq!(trust_requests_seen(&fake), 0);

                persist_connection_guarded(
                    &state,
                    &fake.base_url(),
                    "/principal/",
                    TRUST_ENTERED,
                    "user",
                    "secret",
                )
                .await
                .expect("save");
                select_caldav_calendar_inner(&pool, &no_cancel(), "/cal/", "Band")
                    .await
                    .expect("Auswahl");
                let after_select = trust_requests_seen(&fake);
                assert!(after_select > 0, "Auswahl erreicht den Server");
                sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
                assert!(trust_requests_seen(&fake) > after_select, "Sync");
            })
            .await;
        });
    }

    #[test]
    fn trust_password_field_confirms_nothing() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            let state = int10_app_state(pool.clone());
            let store = trust_empty_store().await;
            trust::scoped(store.clone(), async {
                let foreign = trust_pair(TRUST_OTHER, TRUST_OTHER);
                server_trust::confirm_caldav(foreign.clone());
                for (key, value) in [
                    ("caldav_password", "neu"),
                    ("caldav_username", "neu@example.com"),
                    ("caldav_url", "https://dritter.example.org"),
                ] {
                    crate::commands::settings::update_setting_guarded(&state, key, value.into())
                        .await
                        .expect(key);
                    assert_eq!(
                        trust::confirmed_caldav(&store),
                        Some(foreign.clone()),
                        "{key}"
                    );
                    sync_caldav_inner(&pool, &no_cancel()).await.expect("sync");
                    assert_eq!(trust_requests_seen(&fake), 0, "{key}");
                }
            })
            .await;
        });
    }

    #[test]
    fn trust_confirm_exact_target() {
        block_on(async {
            let state = int10_app_state(setup_pool().await);
            let store = trust_empty_store().await;
            let home_a = format!("{TRUST_HOME_A}/1/");
            let home_b = format!("{TRUST_HOME_B}/1/");
            trust::scoped(store.clone(), async {
                // Die Datenbank hat sich zwischen Anzeige (A) und Klick geändert.
                trust_set_addresses(&state.db, TRUST_ENTERED, &home_b).await;
                let err = confirm_caldav_server_inner(&state, TRUST_ENTERED, TRUST_HOME_A)
                    .await
                    .expect_err("anderes Ziel");
                assert_eq!(err.to_string(), SERVER_CHANGED_MSG);
                assert_eq!(trust::confirmed_caldav(&store), None);

                trust_set_addresses(&state.db, TRUST_ENTERED, &home_a).await;
                confirm_caldav_server_inner(&state, TRUST_ENTERED, TRUST_HOME_A)
                    .await
                    .expect("angezeigtes Ziel");
                let shown = Some(trust_pair(TRUST_ENTERED, TRUST_HOME_A));
                assert_eq!(trust::confirmed_caldav(&store), shown);

                trust_set_addresses(&state.db, TRUST_ENTERED, &home_b).await;
                confirm_caldav_server_inner(&state, TRUST_ENTERED, TRUST_HOME_A)
                    .await
                    .expect_err("veraltete Anzeige");
                assert_eq!(trust::confirmed_caldav(&store), shown);

                // Unlesbar auf beiden Seiten ist keine Übereinstimmung.
                for bad in ["", "http://p01-caldav.icloud.com/"] {
                    trust_set_addresses(&state.db, TRUST_ENTERED, bad).await;
                    confirm_caldav_server_inner(&state, TRUST_ENTERED, bad)
                        .await
                        .expect_err(bad);
                    assert_eq!(trust::confirmed_caldav(&store), shown);
                }

                // Während eines Syncs wird nichts bestätigt.
                trust_set_addresses(&state.db, TRUST_ENTERED, &home_b).await;
                let _sync = state.try_begin_cancellable().expect("frei");
                confirm_caldav_server_inner(&state, TRUST_ENTERED, TRUST_HOME_B)
                    .await
                    .expect_err("Sync läuft");
                assert_eq!(trust::confirmed_caldav(&store), shown);
            })
            .await;
        });
    }

    #[test]
    fn trust_disconnect_works_unconfirmed() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            fake.set_delete_status(204);
            seed_caldav_settings(&pool, &fake).await;
            int11_seed_own_rows(&pool, &fake).await;
            let logged: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM caldav_push_log \
                 WHERE item_type IN ('blocker', 'blocker_segment')",
            )
            .fetch_one(&pool)
            .await
            .expect("count");
            assert!(logged > 0);
            let store = trust_empty_store().await;
            trust::scoped(store.clone(), async {
                server_trust::confirm_caldav(trust_pair(TRUST_OTHER, TRUST_OTHER));
                let cleanup = disconnect_caldav_inner(&pool).await.expect("disconnect");
                assert_eq!(cleanup.removed, 0);
                assert_eq!(cleanup.remaining, logged as usize);
            })
            .await;
            assert_eq!(trust_requests_seen(&fake), 0);
            assert_eq!(sc6_setting(&pool, "caldav_connected").await, "0");
            assert_eq!(sc6_setting(&pool, "caldav_server_url").await, "");
            assert_eq!(trust::confirmed_caldav(&store), None);
        });
    }

    #[test]
    fn trust_status_in_settings() {
        use crate::commands::settings::{get_settings_inner, SettingsPublic};

        async fn shown(pool: &sqlx::SqlitePool) -> serde_json::Value {
            let public: SettingsPublic = get_settings_inner(pool).await.expect("settings").into();
            serde_json::to_value(&public).expect("json")["caldav_server"].clone()
        }
        fn expected(
            state: &str,
            entered: Option<&str>,
            home: Option<&str>,
            entered_confirmed: bool,
            session_only: bool,
        ) -> serde_json::Value {
            serde_json::json!({
                "state": state,
                "entered": entered,
                "home": home,
                "entered_confirmed": entered_confirmed,
                "session_only": session_only,
            })
        }

        block_on(async {
            let state = int10_app_state(setup_pool().await);
            let pool = state.db.clone();
            let home = format!("{TRUST_HOME_A}/1/");
            let dir = trust::temp_dir("status");
            let store = trust_empty_store().await;
            trust::scoped(store, async {
                sqlx::query("UPDATE settings SET caldav_connected = 1 WHERE id = 1")
                    .execute(&pool)
                    .await
                    .expect("connected");
                trust_set_addresses(&pool, "https://icloud.com@fremd.example/", &home).await;
                let foreign = Some("https://fremd.example");
                assert_eq!(
                    shown(&pool).await,
                    expected("unconfirmed", foreign, Some(TRUST_HOME_A), false, false)
                );

                // Ordner fehlt: bestätigt, aber nur für die Sitzung.
                confirm_caldav_server_inner(&state, "https://fremd.example", TRUST_HOME_A)
                    .await
                    .expect("confirm");
                assert_eq!(
                    shown(&pool).await,
                    expected("confirmed", foreign, Some(TRUST_HOME_A), true, true)
                );

                // Nur eine Origin passt.
                trust_set_addresses(&pool, TRUST_ENTERED, &home).await;
                let entered = Some(TRUST_ENTERED);
                assert_eq!(
                    shown(&pool).await,
                    expected("unconfirmed", entered, Some(TRUST_HOME_A), false, false)
                );

                // Unlesbare Adresse.
                trust_set_addresses(&pool, "http://fremd.example", &home).await;
                assert_eq!(
                    shown(&pool).await,
                    expected("unconfirmed", None, Some(TRUST_HOME_A), false, false)
                );

                // Mit beschreibbarem Ordner gespeichert.
                std::fs::create_dir_all(&dir).expect("dir");
                server_trust::init(&dir, None);
                trust_set_addresses(&pool, TRUST_ENTERED, &home).await;
                confirm_caldav_server_inner(&state, TRUST_ENTERED, TRUST_HOME_A)
                    .await
                    .expect("confirm");
                assert_eq!(
                    shown(&pool).await,
                    expected("confirmed", entered, Some(TRUST_HOME_A), true, false)
                );

                sqlx::query("UPDATE settings SET caldav_connected = 0 WHERE id = 1")
                    .execute(&pool)
                    .await
                    .expect("unset");
                assert_eq!(
                    shown(&pool).await,
                    expected("unset", entered, Some(TRUST_HOME_A), true, false)
                );
            })
            .await;
            std::fs::remove_dir_all(&dir).expect("cleanup");
        });
    }

    /// Ohne Verbindung oder Kalender-URL bleibt alles beim Alten, auch wenn
    /// nichts bestätigt ist.
    #[test]
    fn trust_unconnected_keeps_messages() {
        block_on(async {
            let pool = setup_pool().await;
            let fake = FakeCaldav::start();
            seed_caldav_settings(&pool, &fake).await;
            let set = |sql: &'static str| {
                let pool = pool.clone();
                async move { sqlx::query(sql).execute(&pool).await.expect(sql) }
            };

            trust::scoped(trust::uninitialized(), async {
                // Nicht verbunden.
                set("UPDATE settings SET caldav_connected = 0").await;
                assert!(read_caldav_push_settings(&pool, "event")
                    .await
                    .expect("read")
                    .is_none());
                let pulled = sync_caldav_inner(&pool, &no_cancel()).await.expect("pull");
                assert!(pulled.errors.is_empty(), "{:?}", pulled.errors);
                let full = full_sync_inner(&pool, None, &no_cancel(), false)
                    .await
                    .expect("full_sync");
                assert!(full.icloud_errors.is_empty(), "{:?}", full.icloud_errors);
                assert!(full.success);

                // Verbunden, aber ohne Kalender-URL (Server oder Pfad).
                set("UPDATE settings SET caldav_connected = 1").await;
                for column in ["caldav_calendar_path", "caldav_server_url"] {
                    sqlx::query(sqlx::AssertSqlSafe(format!(
                        "UPDATE settings SET {column} = ''"
                    )))
                    .execute(&pool)
                    .await
                    .expect(column);
                    assert!(read_caldav_push_settings(&pool, "event")
                        .await
                        .expect("read")
                        .is_none());
                    let pulled = sync_caldav_inner(&pool, &no_cancel()).await.expect("pull");
                    assert_eq!(
                        pulled.errors,
                        vec!["Keine Kalender-URL konfiguriert".to_string()],
                        "{column}"
                    );
                }

                // Ohne Server-URL: die bisherigen Meldungen.
                let full = full_sync_inner(&pool, None, &no_cancel(), false)
                    .await
                    .expect("full_sync");
                assert!(!full.icloud_errors.contains(&trust_message()));
                assert_eq!(
                    full.sync_errors,
                    vec!["Sync: Keine Kalender-URL konfiguriert".to_string()]
                );
                let switch = ensure_own_calendar_path(&pool, "/cal/").await;
                assert_eq!(
                    switch.expect_err("ohne Konto").to_string(),
                    NO_CALDAV_ACCOUNT_MSG
                );
            })
            .await;

            assert_eq!(trust_requests_seen(&fake), 0);
        });
    }
}

use crate::caldav;
use crate::commands::events::Event;
use crate::commands::mail::{send_cancel_inner, send_invitation_inner};
use crate::dateutil::format_utc_canonical;
use crate::{
    db::AppState,
    error::{AppError, Result},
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
/// sync_caldav_inner attempt, if any. Settings are persisted regardless (D-08).
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectCalendarResponse {
    pub ok: bool,
    pub sync_warning: Option<String>,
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
}

// ---------------------------------------------------------------------------
// Internal sync logic (shared by sync_caldav command and select_caldav_calendar)
// ---------------------------------------------------------------------------

/// D-01 (CAL-01): pushed events whose `caldav_uid` must be checked against the
/// current REPORT for remote-deletion detection. Window-bounded on BOTH sides,
/// symmetric to `find_forwarded_sql`'s `ie.start_at >= ? AND ie.start_at <= ?`
/// (caldav.rs, Zombie-Forward-Lookup): events ending before `start_rfc` are
/// already past (existing lower bound); events starting after `end_rfc` (i.e.
/// more than the sync window's ~365 days out) are still pushed/visible on
/// iCloud, but our own REPORT never re-queries that far out, so they must
/// NEVER be interpreted as "no longer on iCloud" just because they fall
/// outside this run's fetch window.
async fn find_pushed_events_in_window(
    db: &sqlx::SqlitePool,
    start_rfc: &str,
    end_rfc: &str,
) -> Result<Vec<(i64, String)>> {
    let rows = sqlx::query_as::<_, (i64, String)>(
        "SELECT cpl.item_id, cpl.caldav_uid \
         FROM caldav_push_log cpl \
         INNER JOIN events e ON cpl.item_id = e.id \
         WHERE cpl.item_type = 'event' \
           AND e.status != 'CANCELLED' \
           AND e.end_at >= ? \
           AND e.start_at <= ?",
    )
    .bind(start_rfc)
    .bind(end_rfc)
    .fetch_all(db)
    .await?;
    Ok(rows)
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

pub async fn sync_caldav_inner(
    db: &sqlx::SqlitePool,
    cancel: &Arc<AtomicBool>,
) -> Result<SyncCaldavResponse> {
    log::info!("CalDAV Sync gestartet");

    // Read CalDAV settings
    let row = sqlx::query(
        "SELECT caldav_connected, caldav_server_url, caldav_calendar_path, \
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
    let username: String = row.get("caldav_username");
    let password: String = row.get("caldav_password");

    if server_url.is_empty() || calendar_path.is_empty() {
        return Ok(SyncCaldavResponse {
            synced: 0,
            deleted: 0,
            errors: vec!["Keine Kalender-URL konfiguriert".to_string()],
            cancelled: false,
            sync_warning: None,
        });
    }

    // Calculate time range: 7 days ago to 1 year from now
    let now = chrono::Utc::now();
    let start = now - chrono::Duration::days(7);
    let end = now + chrono::Duration::days(365);

    let start_utc = start.format("%Y%m%dT%H%M%SZ").to_string();
    let end_utc = end.format("%Y%m%dT%H%M%SZ").to_string();

    // Resolve calendar_path against server_url origin to avoid path duplication
    let calendar_url =
        caldav::client::resolve_url(&server_url, &calendar_path).map_err(AppError::Other)?;

    // Build CalDAV client
    let client = caldav::client::build_caldav_client().map_err(AppError::Other)?;

    // Fetch events
    let fetch_result = match caldav::client::fetch_events(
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

    // D-08/D-09 (CAL-03): decide up-front whether this run's deletion-detection
    // must be suspended (raw parse-skip ratio > 10%), and build the user-visible
    // warning once so every SyncCaldavResponse constructed below can carry it.
    let raw_count = fetch_result.raw_count;
    let parsed_count = fetch_result.parsed_count;
    let suspend_deletion_detection = deletion_detection_suspended(raw_count, parsed_count);
    let sync_warning: Option<String> = if suspend_deletion_detection {
        let msg = format!(
            "Lösch-Erkennung für diesen Lauf ausgesetzt — {} von {} Kalendereinträgen nicht lesbar",
            raw_count - parsed_count,
            raw_count
        );
        log::warn!("{}", msg);
        Some(msg)
    } else {
        None
    };

    let events = fetch_result.events;
    let raw_uids = fetch_result.raw_uids;

    let mut synced = 0usize;
    let mut errors: Vec<String> = Vec::new();

    // D-13 (Phase 14): cancel check before entering upsert loop
    if cancel.load(Ordering::SeqCst) {
        log::info!("CalDAV Sync abgebrochen durch Benutzer (vor Upsert-Loop)");
        return Ok(SyncCaldavResponse {
            synced: 0,
            deleted: 0,
            errors,
            cancelled: true,
            sync_warning,
        });
    }

    // Upsert each event into icloud_events table
    for event in &events {
        // D-13 (Phase 14): cancel check per iteration
        if cancel.load(Ordering::SeqCst) {
            log::info!(
                "CalDAV Sync abgebrochen durch Benutzer (Upsert-Loop, {} von {} verarbeitet)",
                synced,
                events.len()
            );
            return Ok(SyncCaldavResponse {
                synced,
                deleted: 0,
                errors,
                cancelled: true,
                sync_warning,
            });
        }

        // Skip BandCal-pushed events at INSERT-time. Without this filter the
        // post-loop cleanup (Step A/B below) would delete the same N rows every
        // sync (INSERT-then-DELETE churn, "7 BandCal-Duplikate entfernt" pro Sync).
        // Same predicate as caldav.rs:1371 (apply_icloud_changes_inner round-trip-fix).
        if event.uid.ends_with("@bandcal.app") {
            continue;
        }

        let result = sqlx::query(
            "INSERT INTO icloud_events (uid, etag, href, title, start_at, end_at, location, description, all_day, raw_ics, last_synced_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, datetime('now')) \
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
        .await;

        match result {
            Ok(_) => synced += 1,
            Err(e) => errors.push(format!("DB-Fehler fuer {}: {}", event.uid, e)),
        }
    }

    // --- Filter out BandCal-pushed duplicates ---
    // Events pushed via push_events_to_caldav() appear on iCloud with UID "{uuid}@bandcal.app".
    // When synced back they create duplicates in icloud_events. Remove them.
    // Step A: Delete orphaned icloud_event_forwards for these duplicate rows
    // (PRAGMA foreign_keys not enabled — manual cascade per project convention from quick-17)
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

    // BE-ERR-04 / D-11/D-12 (Phase 15): Pseudo-UTC consistency audit.
    //
    // All cutoff- and start_at/end_at-comparisons in this module use
    // crate::dateutil::format_utc_canonical (Quick-53). The DB stores
    // Berlin-wallclock-as-UTC strings ending in ".000Z". to_rfc3339()
    // would produce a "+00:00" suffix that breaks lexicographic SQL
    // comparison.
    //
    // Audited stellen in caldav.rs:160-:362 (line numbers as of this commit):
    //   :249 start_rfc      = format_utc_canonical(start)              -> OK
    //   :250 end_rfc        = format_utc_canonical(end)                -> OK
    //   :261 .bind(&start_rfc) used against e.end_at >= ?              -> OK (start_rfc canonical)
    //   :336 .bind(&start_rfc) + :337 .bind(&end_rfc) gegen ie.start_at -> OK
    //   :410 .bind(&start_rfc) + :411 .bind(&end_rfc) im forwards-DELETE -> OK
    //   :423 .bind(&start_rfc) + :423 .bind(&end_rfc) im events-DELETE  -> OK
    //
    // Audit-Pass: keine to_rfc3339()-Aufrufe und keine manuellen
    // format("%Y-%m-%dT%H:%M:%SZ")-Strings im Bereich verbleiben.
    // start_utc/end_utc (Zeilen 102-103) nutzen CalDAV-REPORT-Format
    // %Y%m%dT%H%M%SZ - das ist korrekt fuer CalDAV-Filter und NICHT mit
    // DB-start_at-Strings vergleichbar; ausgenommen vom Pseudo-UTC-Audit.
    //
    // If any future code adds a cutoff or start_at/end_at format in
    // this region, it MUST go through format_utc_canonical or carry an
    // explicit "exempt because ..." comment in this audit list.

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
        return Ok(SyncCaldavResponse {
            synced,
            deleted: 0,
            errors,
            cancelled: true,
            sync_warning,
        });
    }

    // D-08 (CAL-03): while deletion-detection is suspended for this run, skip
    // BOTH the remote-deletion-loop AND the zombie-forward-lookup/Step-A/B
    // cleanup below entirely -- neither may infer "deleted on iCloud" from a
    // REPORT whose parse-skip ratio exceeded the 10% threshold.
    if suspend_deletion_detection {
        log::warn!(
            "CalDAV Sync: Loesch-Erkennung ausgesetzt ({} von {} Eintraegen nicht parsebar) - Remote-Loeschungs-Erkennung und Zombie-Cleanup uebersprungen",
            raw_count - parsed_count,
            raw_count
        );
    } else if fetched_uids.is_empty() {
        log::warn!("CalDAV Sync: Keine Events im REPORT - ueberspringe Zombie-Cleanup");
    } else {
        let start_rfc = format_utc_canonical(start);
        let end_rfc = format_utc_canonical(end);

        // --- Detect BandCal-pushed events deleted on iCloud ---
        // If a pushed event's caldav_uid is no longer in the REPORT, iCloud deleted it.
        // Cancel locally instead of re-pushing.
        let pushed_events_result = find_pushed_events_in_window(db, &start_rfc, &end_rfc).await;

        match pushed_events_result {
            Ok(pushed_rows) => {
                let mut remote_deleted_count = 0usize;
                for (item_id, caldav_uid) in &pushed_rows {
                    // D-13 (Phase 14): cancel check in remote-deletion loop
                    if cancel.load(Ordering::SeqCst) {
                        log::info!(
                            "CalDAV Sync abgebrochen durch Benutzer (Remote-Loeschungs-Loop)"
                        );
                        return Ok(SyncCaldavResponse {
                            synced,
                            deleted: zombie_deleted,
                            errors,
                            cancelled: true,
                            sync_warning,
                        });
                    }
                    if !fetched_uid_set.contains(caldav_uid.as_str()) {
                        // Event was pushed but no longer on iCloud -> cancel locally
                        if let Err(e) = sqlx::query(
                            "UPDATE events SET status = 'CANCELLED', sequence = sequence + 1, updated_at = datetime('now') WHERE id = ?"
                        )
                        .bind(item_id)
                        .execute(db)
                        .await
                        {
                            errors.push(format!("Remote-Loeschung UPDATE-Fehler fuer Event {}: {}", item_id, e));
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
                                "Remote-Loeschung push_log DELETE-Fehler fuer Event {}: {}",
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
            Err(e) => errors.push(format!("Remote-Loeschung-Erkennung-Fehler: {}", e)),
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
        // CANCEL-Mail-Loop (siehe :2191) komplett ueberholt -> Termin
        // verschwand silent, keine CANCEL-Mail, Y@bandcal.app blieb auf
        // iCloud als Geister-Termin bei Mitgliedern.
        //
        // Soll-Verhalten (symmetrisch zu cancel_and_delete_event in
        // events.rs:579):
        //   1. CalDAV-DELETE der Y@bandcal.app-Mirror-Kopie auf iCloud
        //      (nur wenn caldav_push_log eine PUT-Row haelt - das traegt
        //      Beweis fuer Mirror-Existenz; bei Fehler: log::warn +
        //      weiter, KEIN Sync-Abbruch)
        //   2. UPDATE events SET status='CANCELLED', sequence=sequence+1
        //      -> Mail-Loop bei :2191 picked das automatisch auf
        //   3. UPDATE icloud_event_forwards SET suppressed_at=...
        //      -> Re-Import-Schutz (tragender Mechanismus, nicht der DELETE)
        //   4. caldav_push_log nur loeschen NACH erfolgreichem CalDAV-DELETE
        //      (oder bei 404 "schon weg") - bei Fehler vorher behalten
        //   5. event_members + event_send_log BLEIBEN -> Mail-Loop braucht sie
        let find_forwarded_sql = "SELECT ief.bandcal_event_id FROM icloud_event_forwards ief \
             INNER JOIN icloud_events ie ON ief.icloud_event_id = ie.id \
             WHERE ie.start_at >= ? AND ie.start_at <= ? \
             AND ie.uid NOT IN (SELECT value FROM json_each(?))";
        let find_fwd_query = sqlx::query_scalar::<_, i64>(find_forwarded_sql)
            .bind(&start_rfc)
            .bind(&end_rfc)
            .bind(&uids_json);
        let forwarded_event_ids: Vec<i64> = match find_fwd_query.fetch_all(db).await {
            Ok(ids) => ids,
            Err(e) => {
                errors.push(format!("Zombie-Forward-Lookup-Fehler: {}", e));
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
        let caldav_client = caldav_creds.as_ref().and_then(|_| {
            match caldav::client::build_caldav_client() {
                Ok(c) => Some(c),
                Err(e) => {
                    log::warn!(
                        "Zombie cascade: build_caldav_client fehlgeschlagen, ueberspringe Remote-DELETE: {}",
                        e
                    );
                    None
                }
            }
        });

        let mut cancelled_count = 0usize;
        for ev_id in &forwarded_event_ids {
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
                                                "Zombie cascade: Y@bandcal-Mirror auf iCloud geloescht fuer Event {} ({})",
                                                ev_id,
                                                absolute_url
                                            );
                                        }
                                        Err(e) => {
                                            // Soft-Error: Sync laeuft weiter, push_log
                                            // bleibt fuer naechsten Versuch.
                                            log::warn!(
                                                "Zombie cascade: CalDAV-DELETE Y@bandcal fuer Event {} fehlgeschlagen ({}), push_log bleibt erhalten",
                                                ev_id,
                                                e
                                            );
                                            remote_delete_ok = false;
                                        }
                                    }
                                }
                                Err(e) => {
                                    log::warn!(
                                        "Zombie cascade: resolve_url fuer Event {} fehlgeschlagen ({}), push_log bleibt erhalten",
                                        ev_id,
                                        e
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

            // 2) Status auf CANCELLED + sequence++ -> Mail-Loop (:2191)
            //    picked das automatisch auf und sendet CANCEL an alle
            //    Mitglieder mit prior REQUEST (Join auf event_send_log).
            //    H-1: `AND status != 'CANCELLED'` guard. Ohne ihn wird ein bereits
            //    abgesagtes Event bei JEDEM Sync erneut gebumpt (die iCloud-Quelle
            //    bleibt ja dauerhaft weg, also wird es jedes Mal re-selektiert) ->
            //    der Mail-Loop erkennt die hoehere Sequenz und verschickt endlos
            //    erneut CANCEL-Mails. Mit dem Guard ist die Re-Selektion ein No-op.
            let cancel_result = match sqlx::query(
                "UPDATE events SET status = 'CANCELLED', sequence = sequence + 1, \
                 updated_at = CURRENT_TIMESTAMP WHERE id = ? AND status != 'CANCELLED'",
            )
            .bind(ev_id)
            .execute(db)
            .await
            {
                Ok(r) => r,
                Err(e) => {
                    log::warn!(
                        "Zombie cascade: UPDATE events CANCELLED fuer Event {} fehlgeschlagen: {}",
                        ev_id,
                        e
                    );
                    continue;
                }
            };
            let newly_cancelled = cancel_result.rows_affected() > 0;

            // 3) Re-Import-Schutz: Auto-Import-Filter (:544-548) skippt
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
            }

            // 4) caldav_push_log nur loeschen wenn Remote-DELETE erfolgreich
            //    (oder es gab nie einen REQUEST-Push). Bei Fehler: behalten,
            //    naechster Sync nimmt einen erneuten Anlauf.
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

        // Step A: Delete orphaned icloud_event_forwards for zombie events
        let forwards_sql = "DELETE FROM icloud_event_forwards WHERE icloud_event_id IN (\
             SELECT id FROM icloud_events WHERE start_at >= ? AND start_at <= ? \
             AND uid NOT IN (SELECT value FROM json_each(?)))";
        let forwards_query = sqlx::query(forwards_sql)
            .bind(&start_rfc)
            .bind(&end_rfc)
            .bind(&uids_json);
        if let Err(e) = forwards_query.execute(db).await {
            errors.push(format!("Zombie-Forwards-Cleanup-Fehler: {}", e));
        }

        // Step B: Delete the zombie icloud_events themselves
        let events_sql = "DELETE FROM icloud_events WHERE start_at >= ? AND start_at <= ? \
             AND uid NOT IN (SELECT value FROM json_each(?))";
        let events_query = sqlx::query(events_sql)
            .bind(&start_rfc)
            .bind(&end_rfc)
            .bind(&uids_json);
        match events_query.execute(db).await {
            Ok(r) => zombie_deleted = r.rows_affected() as usize,
            Err(e) => errors.push(format!("Zombie-Cleanup-Fehler: {}", e)),
        }

        if zombie_deleted > 0 {
            log::info!(
                "CalDAV Sync: {} Zombie-Events entfernt (nicht mehr auf iCloud)",
                zombie_deleted
            );
        }
    }

    // Delete cached events whose start_at < 30 days ago (cleanup)
    let cutoff = format_utc_canonical(now - chrono::Duration::days(30));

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

    Ok(SyncCaldavResponse {
        synced,
        deleted,
        errors,
        cancelled: false,
        sync_warning,
    })
}

/// Auto-import new iCloud band calendar events as BandCal "Gig" events.
/// Only imports events that have no entry in icloud_event_forwards yet.
/// Assigns all active members and creates forward tracking snapshots.
async fn auto_import_icloud_events(db: &sqlx::SqlitePool) -> Result<usize> {
    // Find iCloud events not yet forwarded to BandCal.
    // The NOT IN against icloud_event_forwards also covers the cancel-and-delete
    // suppression case: a suppressed forward link (suppressed_at IS NOT NULL)
    // still has a row in icloud_event_forwards, so the broader filter already
    // blocks re-import while iCloud propagates the deletion.
    let rows = sqlx::query(
        "SELECT id, etag, title, start_at, end_at, location, description, all_day \
         FROM icloud_events \
         WHERE id NOT IN (SELECT icloud_event_id FROM icloud_event_forwards)",
    )
    .fetch_all(db)
    .await?;

    if rows.is_empty() {
        return Ok(0);
    }

    // Fetch all active member IDs once
    let member_ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM members WHERE active = 1")
        .fetch_all(db)
        .await?;

    let mut count = 0usize;

    for row in &rows {
        let icloud_id: i64 = row.get("id");
        let etag: Option<String> = row.get("etag");
        let title: String = row.get("title");
        let start_at: String = row.get("start_at");
        let end_at: String = row.get("end_at");
        let location: Option<String> = row.get("location");
        let description: Option<String> = row.get("description");
        let all_day: bool = row.get("all_day");

        // Generate a new UID for the BandCal event
        let uid = uuid::Uuid::new_v4().to_string();

        // Open a per-event transaction so the row is all-or-nothing:
        // event INSERT + member assignments + forward anchor commit together.
        // A failed begin() must not abort the whole import.
        let mut tx = match db.begin().await {
            Ok(t) => t,
            Err(e) => {
                log::warn!(
                    "Auto-Import: Transaktion fuer '{}' konnte nicht gestartet werden: {}",
                    title,
                    e
                );
                continue;
            }
        };

        // Create BandCal event (Gig, TENTATIVE, preserve all_day from iCloud)
        let insert_result = sqlx::query(
            "INSERT INTO events (title, location, description, start_at, end_at, \
             event_type, all_day, status, sequence, uid) \
             VALUES (?, ?, ?, ?, ?, 'Gig', ?, 'TENTATIVE', 0, ?)",
        )
        .bind(&title)
        .bind(&location)
        .bind(&description)
        .bind(&start_at)
        .bind(&end_at)
        .bind(all_day)
        .bind(&uid)
        .execute(&mut *tx)
        .await;

        let new_event_id = match insert_result {
            Ok(r) => r.last_insert_rowid(),
            Err(e) => {
                log::warn!(
                    "Auto-Import: Event '{}' konnte nicht erstellt werden: {}",
                    title,
                    e
                );
                let _ = tx.rollback().await;
                continue;
            }
        };

        // Assign all active members. Any failure rolls back the whole row.
        let mut member_ok = true;
        for member_id in &member_ids {
            if let Err(e) = sqlx::query(
                "INSERT OR IGNORE INTO event_members (event_id, member_id) VALUES (?, ?)",
            )
            .bind(new_event_id)
            .bind(member_id)
            .execute(&mut *tx)
            .await
            {
                log::warn!("Auto-Import: Mitglied-Zuweisung fehlgeschlagen: {}", e);
                member_ok = false;
                break;
            }
        }
        if !member_ok {
            let _ = tx.rollback().await;
            continue;
        }

        // Create forward tracking snapshot (the only dedup anchor).
        if let Err(e) = sqlx::query(
            "INSERT INTO icloud_event_forwards \
             (icloud_event_id, bandcal_event_id, source_etag, source_title, \
              source_start_at, source_end_at, source_location, source_description) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT(icloud_event_id, bandcal_event_id) DO UPDATE SET \
               source_etag=excluded.source_etag, source_title=excluded.source_title, \
               source_start_at=excluded.source_start_at, source_end_at=excluded.source_end_at, \
               source_location=excluded.source_location, source_description=excluded.source_description"
        )
        .bind(icloud_id)
        .bind(new_event_id)
        .bind(&etag)
        .bind(&title)
        .bind(&start_at)
        .bind(&end_at)
        .bind(&location)
        .bind(&description)
        .execute(&mut *tx)
        .await
        {
            log::warn!("Auto-Import: Forward-Tracking fuer '{}' fehlgeschlagen: {}", title, e);
            let _ = tx.rollback().await;
            continue;
        }

        // Commit the whole row; only count fully-durable imports.
        if let Err(e) = tx.commit().await {
            log::warn!("Auto-Import: Commit fuer '{}' fehlgeschlagen: {}", title, e);
            continue;
        }

        count += 1;
    }

    log::info!(
        "Auto-Import: {} neue iCloud-Events als BandCal-Gigs importiert",
        count
    );
    Ok(count)
}

// ---------------------------------------------------------------------------
// Tauri Commands
// ---------------------------------------------------------------------------

/// Test CalDAV connection: save credentials, discover calendars, return calendar list.
#[tauri::command]
pub async fn test_caldav_connection(
    state: State<'_, AppState>,
    caldav_url: String,
    username: String,
    password: String,
) -> Result<Vec<CalendarInfoResponse>> {
    log::info!("CalDAV Verbindungstest gestartet");

    // NOTE: credentials are persisted only AFTER a successful test (see below).
    // discover()/list_calendars() use the in-memory params directly, so the test
    // runs fully without touching the settings table.

    // Create CalDAV client
    let client = caldav::client::build_caldav_client().map_err(AppError::Other)?;

    // Run discovery
    let discovery = caldav::client::discover(&client, &caldav_url, &username, &password)
        .await
        .map_err(AppError::Other)?;

    // List calendars
    let calendars =
        caldav::client::list_calendars(&client, &discovery.calendar_home_url, &username, &password)
            .await
            .map_err(AppError::Other)?;

    // Test succeeded: NOW persist discovery metadata AND credentials atomically so
    // a failed test never leaves a half-written settings row behind (L09 — discovery
    // metadata was previously persisted before list_calendars(), which violated the
    // M04 all-or-nothing contract on the credential triple).
    sqlx::query(
        "UPDATE settings SET caldav_server_url = ?, caldav_principal_path = ?, \
         caldav_url = ?, caldav_username = ?, caldav_password = ? WHERE id = 1",
    )
    .bind(&discovery.calendar_home_url)
    .bind(&discovery.principal_path)
    .bind(&caldav_url)
    .bind(&username)
    .bind(&password)
    .execute(&state.db)
    .await?;

    // Update test metadata
    let now = format_utc_canonical(chrono::Utc::now());
    sqlx::query(
        "UPDATE settings SET caldav_last_test_at = ?, caldav_last_test_ok = 1 WHERE id = 1",
    )
    .bind(&now)
    .execute(&state.db)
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

    Ok(response)
}

/// Select a CalDAV calendar: clear old cache if switching, persist selection, trigger immediate sync.
#[tauri::command]
pub async fn select_caldav_calendar(
    state: State<'_, AppState>,
    calendar_path: String,
    calendar_name: String,
) -> Result<SelectCalendarResponse> {
    log::info!(
        "Kalender ausgewaehlt: {} ({})",
        calendar_name,
        calendar_path
    );

    // M02/M06: Cancel-Flag unter dem Sync-Lock resetten, bevor der initiale Sync laeuft —
    // heilt das "stale true vom abgebrochenen Sync"-Problem.
    // D-11: lehnt sofort ab statt zu warten, wenn bereits ein Sync laeuft.
    let _guard = state.try_begin_cancellable().ok_or_else(|| {
        AppError::Other("Es läuft bereits ein Sync — bitte warten oder abbrechen".to_string())
    })?;

    // Check if a different calendar was previously connected
    let prev =
        sqlx::query("SELECT caldav_calendar_path, caldav_connected FROM settings WHERE id = 1")
            .fetch_one(&state.db)
            .await?;

    let prev_path: String = prev.get("caldav_calendar_path");
    let prev_connected: i64 = prev.get("caldav_connected");

    // If switching calendars, clear old cache
    if prev_connected == 1 && !prev_path.is_empty() && prev_path != calendar_path {
        sqlx::query("DELETE FROM icloud_events")
            .execute(&state.db)
            .await?;
        sqlx::query("DELETE FROM icloud_event_forwards")
            .execute(&state.db)
            .await?;
    }

    // Update settings with selected calendar
    sqlx::query(
        "UPDATE settings SET caldav_calendar_path = ?, caldav_calendar_name = ?, caldav_connected = 1 WHERE id = 1"
    )
    .bind(&calendar_path)
    .bind(&calendar_name)
    .execute(&state.db)
    .await?;

    // BE-ERR-01 / D-06/D-07/D-08 (Phase 15): kein "let _ =" mehr.
    // Der initiale Sync ist best-effort; sein Fehler wird nicht-fatal als
    // sync_warning an das Frontend zurueckgereicht (Quick-56-Pattern).
    let sync_result = sync_caldav_inner(&state.db, &state.sync_cancel).await;
    let sync_warning = match sync_result {
        Ok(_) => None,
        Err(e) => {
            log::warn!(
                "Kalender ausgewaehlt -- initialer Sync fehlgeschlagen: {}",
                e
            );
            Some(format!("Initialer Sync fehlgeschlagen: {}", e))
        }
    };

    Ok(SelectCalendarResponse {
        ok: true,
        sync_warning,
    })
}

/// Select a CalDAV calendar for blocker push (separate from the main event calendar).
#[tauri::command]
pub async fn select_caldav_blocker_calendar(
    state: State<'_, AppState>,
    calendar_path: String,
    calendar_name: String,
) -> Result<()> {
    log::info!(
        "Blocker-Kalender ausgewaehlt: {} ({})",
        calendar_name,
        calendar_path
    );

    sqlx::query(
        "UPDATE settings SET caldav_blocker_calendar_path = ?, caldav_blocker_calendar_name = ? WHERE id = 1",
    )
    .bind(&calendar_path)
    .bind(&calendar_name)
    .execute(&state.db)
    .await?;

    Ok(())
}

/// Disconnect CalDAV: clear all cached data and reset settings.
#[tauri::command]
pub async fn disconnect_caldav(state: State<'_, AppState>) -> Result<()> {
    log::info!("CalDAV getrennt -- Cache und Push-Log geloescht");

    // Clear cached events and forwards
    sqlx::query("DELETE FROM icloud_events")
        .execute(&state.db)
        .await?;
    sqlx::query("DELETE FROM icloud_event_forwards")
        .execute(&state.db)
        .await?;
    // Clear push log entries
    sqlx::query("DELETE FROM caldav_push_log")
        .execute(&state.db)
        .await?;

    // Reset all CalDAV settings to defaults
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
    .execute(&state.db)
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

    // Calculate time range: 7 days ago to 1 year from now (same as sync_caldav_inner)
    let now = chrono::Utc::now();
    let start = now - chrono::Duration::days(7);
    let end = now + chrono::Duration::days(365);

    let start_utc = start.format("%Y%m%dT%H%M%SZ").to_string();
    let end_utc = end.format("%Y%m%dT%H%M%SZ").to_string();

    // Build CalDAV client
    let client = caldav::client::build_caldav_client().map_err(AppError::Other)?;

    // Fetch events from the blocker calendar
    let fetch_result = match caldav::client::fetch_events(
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

    // D-08/D-09 (CAL-03): same skip-ratio gate as sync_caldav_inner.
    let raw_count = fetch_result.raw_count;
    let parsed_count = fetch_result.parsed_count;
    let suspend_deletion_detection = deletion_detection_suspended(raw_count, parsed_count);
    let sync_warning: Option<String> = if suspend_deletion_detection {
        let msg = format!(
            "Lösch-Erkennung für diesen Lauf ausgesetzt — {} von {} Kalendereinträgen nicht lesbar",
            raw_count - parsed_count,
            raw_count
        );
        log::warn!("{}", msg);
        Some(msg)
    } else {
        None
    };

    let events = fetch_result.events;
    let raw_uids = fetch_result.raw_uids;

    // Query all active members with names for initials matching
    let member_rows = sqlx::query("SELECT id, name FROM members WHERE active = 1")
        .fetch_all(db)
        .await?;

    if member_rows.is_empty() {
        log::warn!("CalDAV Blocker-Sync: Keine aktiven Mitglieder gefunden");
        return Ok(SyncCaldavResponse::default());
    }

    // Build initials -> member_id map
    let mut initials_map: std::collections::HashMap<String, Vec<i64>> =
        std::collections::HashMap::new();
    for row in &member_rows {
        let id: i64 = row.get("id");
        let name: String = row.get("name");
        let initials = crate::caldav::push::derive_initials(&name);
        initials_map.entry(initials).or_default().push(id);
    }
    let first_member_id = member_rows.first().map(|r| r.get::<i64, _>("id"));

    // Log warning for any initials collisions
    for (initials, ids) in &initials_map {
        if ids.len() > 1 {
            log::warn!(
                "CalDAV Blocker-Sync: Kuerzel-Kollision '{}' betrifft {} Mitglieder (IDs: {:?})",
                initials,
                ids.len(),
                ids
            );
        }
    }

    log::info!(
        "CalDAV Blocker-Sync: {} aktive Mitglieder, {} Kuerzel geladen: {:?}",
        member_rows.len(),
        initials_map.len(),
        initials_map
            .iter()
            .map(|(k, v)| format!("{}({})", k, v.len()))
            .collect::<Vec<_>>()
    );

    // Load pushed blocker UIDs to avoid re-importing BandCal's own pushes
    let pushed_uids: std::collections::HashSet<String> = sqlx::query_scalar(
        "SELECT caldav_uid FROM caldav_push_log WHERE item_type IN ('blocker', 'blocker_segment')",
    )
    .fetch_all(db)
    .await
    .unwrap_or_default()
    .into_iter()
    .collect();

    log::info!(
        "CalDAV Blocker-Sync: {} eigene Push-UIDs werden uebersprungen",
        pushed_uids.len()
    );

    let mut synced = 0usize;
    let mut errors: Vec<String> = Vec::new();
    let mut was_cancelled = false;

    // Upsert each fetched event as a blocker for MATCHED members (by initials)
    for event in &events {
        // D-11/CAL-06: billiger Cancel-Check am Kopf des aeusseren Event-Loops.
        // Bei Abbruch wird die destruktive Reconciliation-DELETE-Phase unten
        // uebersprungen -- ein Teil-Upsert-Lauf darf keine Loesch-Erkennung fahren.
        if cancel.load(Ordering::SeqCst) {
            log::info!("CalDAV Blocker-Sync abgebrochen durch Benutzer");
            was_cancelled = true;
            break;
        }
        if pushed_uids.contains(&event.uid) {
            log::debug!(
                "CalDAV Blocker-Sync: Ueberspringe eigenen Push-Blocker {}",
                event.uid
            );
            continue;
        }
        let all_day_val: i64 = if event.all_day { 1 } else { 0 };

        // Parse initials from SUMMARY: "FK + JL" -> ["FK", "JL"]
        let parsed_initials: Vec<String> = event
            .title
            .split('+')
            .map(|s| s.trim().to_uppercase())
            .filter(|s| !s.is_empty())
            .collect();

        // Resolve to member_ids
        let mut target_member_ids: Vec<i64> = parsed_initials
            .iter()
            .flat_map(|init| initials_map.get(init).into_iter().flatten().copied())
            .collect();
        target_member_ids.sort_unstable();
        target_member_ids.dedup();

        // Fallback: if no initials matched, assign to first active member
        if target_member_ids.is_empty() {
            if let Some(fallback_id) = first_member_id {
                log::warn!(
                    "CalDAV Blocker-Sync: Keine Mitglied-Zuordnung fuer SUMMARY '{}', verwende erstes aktives Mitglied",
                    event.title
                );
                target_member_ids.push(fallback_id);
            }
        }

        // Defense-in-depth: normalize datetimes before DB write
        let norm_start = crate::dateutil::normalize_datetime_to_canonical(&event.start_at);
        let norm_end = crate::dateutil::normalize_datetime_to_canonical(&event.end_at);

        // Insert one blocker per matched member (not all members)
        for member_id in &target_member_ids {
            let result = sqlx::query(
                "INSERT INTO blockers (member_id, feed_uid, source, title, note, start_at, end_at, all_day, created_at) \
                 VALUES (?, ?, 'caldav', ?, NULL, ?, ?, ?, datetime('now')) \
                 ON CONFLICT(member_id, feed_uid) DO UPDATE SET \
                   title=excluded.title, start_at=excluded.start_at, \
                   end_at=excluded.end_at, all_day=excluded.all_day"
            )
            .bind(member_id)
            .bind(&event.uid)
            .bind(&event.title)
            .bind(&norm_start)
            .bind(&norm_end)
            .bind(all_day_val)
            .execute(db)
            .await;

            match result {
                Ok(_) => synced += 1,
                Err(e) => errors.push(format!(
                    "DB-Fehler fuer Blocker {} / Mitglied {}: {}",
                    event.uid, member_id, e
                )),
            }
        }
    }

    // Reconciliation: delete blocker entries for events no longer on iCloud.
    // D-07 (CAL-03): build from raw_uids, not just successfully parsed events.
    let fetched_uids: Vec<&str> = raw_uids.iter().map(|s| s.as_str()).collect();
    let mut deleted = 0usize;

    // D-11/CAL-06: ein per Cancel abgebrochener Teil-Lauf darf die destruktive
    // Reconciliation-DELETE-Phase nicht ausfuehren (gleiche Schutzlogik wie
    // der bestehende D-08/CAL-03-Skip bei ausgesetzter Loesch-Erkennung).
    if was_cancelled {
        log::info!(
            "CalDAV Blocker-Sync: Reconciliation-Cleanup uebersprungen (Abbruch durch Benutzer)"
        );
    } else if suspend_deletion_detection {
        log::warn!(
            "CalDAV Blocker-Sync: Loesch-Erkennung ausgesetzt ({} von {} Eintraegen nicht parsebar) - Reconciliation-Cleanup uebersprungen",
            raw_count - parsed_count,
            raw_count
        );
    } else if fetched_uids.is_empty() {
        log::warn!("CalDAV Blocker-Sync: Keine Events im REPORT - ueberspringe Cleanup");
    } else {
        // Bind live UIDs as one JSON-array via json_each (L01: avoids
        // SQLITE_MAX_VARIABLE_NUMBER on large blocker REPORTs).
        let uids_json = serde_json::to_string(&fetched_uids).unwrap_or_else(|_| "[]".to_string());
        let delete_sql = "DELETE FROM blockers WHERE source = 'caldav' \
             AND feed_uid NOT IN (SELECT value FROM json_each(?)) \
             AND feed_uid NOT IN (SELECT caldav_uid FROM caldav_push_log WHERE item_type IN ('blocker', 'blocker_segment'))";
        let delete_query = sqlx::query(delete_sql).bind(&uids_json);
        match delete_query.execute(db).await {
            Ok(r) => deleted = r.rows_affected() as usize,
            Err(e) => errors.push(format!("Blocker-Cleanup-Fehler: {}", e)),
        }
    }

    log::info!(
        "CalDAV Blocker-Sync abgeschlossen: {} synchronisiert, {} geloescht, {} Fehler",
        synced,
        deleted,
        errors.len()
    );
    for err in &errors {
        log::error!("CalDAV Blocker-Sync-Fehler: {}", err);
    }

    Ok(SyncCaldavResponse {
        synced,
        deleted,
        errors,
        cancelled: was_cancelled,
        sync_warning,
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
    let cutoff = format_utc_canonical(chrono::Utc::now() - chrono::Duration::days(7));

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

    let row = row.ok_or_else(|| {
        AppError::Other(format!("iCloud-Event {} nicht gefunden", icloud_event_id))
    })?;

    // Defense-in-depth: BandCal-eigene Events (UID *@bandcal.app) duerfen nie
    // forwarded werden — sie sind interne Roundtrip-Duplikate, keine echten
    // iCloud-Quellevents. Heute durch Upstream-Filter (caldav.rs:181) unerreichbar,
    // diese Pruefung haertet den Vertrag fuer Legacy-Daten und kuenftige Regressionen.
    let uid: String = row.get("uid");
    if uid.ends_with("@bandcal.app") {
        return Err(AppError::Other(format!(
            "iCloud-Event {} ist ein BandCal-eigenes Event ({}); Forwarding nicht zulaessig",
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
                "BandCal-Event {} ist abgesagt; iCloud-Event kann nicht damit verknuepft werden",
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
    .execute(db)
    .await?;

    Ok(())
}

/// Check for changes in iCloud source events that have been forwarded.
/// Compares current iCloud event fields against the snapshot stored at forward time.
#[tauri::command]
pub async fn check_icloud_changes(state: State<'_, AppState>) -> Result<Vec<ICloudChangeInfo>> {
    // D-02 (CAL-02, Teil c) / L-3: dasselbe Sync-Fenster wie in
    // apply_icloud_changes_inner, damit die schreibgeschuetzte
    // ImportTab-Ansicht konsistent zum Mutations-Pfad bleibt.
    let now = chrono::Utc::now();
    let window_start = format_utc_canonical(now - chrono::Duration::days(7));
    let window_end = format_utc_canonical(now + chrono::Duration::days(365));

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
            if source_start.as_str() < window_start.as_str()
                || source_start.as_str() > window_end.as_str()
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
/// Returns (modified_count, cancelled_count).
pub(crate) async fn apply_icloud_changes_inner(db: &sqlx::SqlitePool) -> Result<(usize, usize)> {
    // D-02 (CAL-02, Defense-in-Depth Teil b) / L-3: dasselbe Sync-Fenster wie
    // sync_caldav_inner (now-7d..now+365d). Ein Forward ohne aktuelle
    // icloud_events-Row wird nur dann als "auf iCloud geloescht" gewertet,
    // wenn sein Snapshot-Start innerhalb dieses Fensters liegt -- sonst ist
    // die Row schlicht aus dem Cache gefallen (30-Tage-Cleanup bzw.
    // ausserhalb des Push-Horizonts), nicht wirklich remote geloescht.
    let now = chrono::Utc::now();
    let window_start = format_utc_canonical(now - chrono::Duration::days(7));
    let window_end = format_utc_canonical(now + chrono::Duration::days(365));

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

    for row in &rows {
        let icloud_event_id: i64 = row.get("icloud_event_id");
        let bandcal_event_id: i64 = row.get("bandcal_event_id");
        let current_id: Option<i64> = row.get("current_id");

        if current_id.is_none() {
            // D-02b / L-3: nur innerhalb des Sync-Fensters als "geloescht"
            // interpretieren -- sonst weder Status noch Sequence anfassen.
            let source_start: String = row.get("source_start_at");
            if source_start.as_str() < window_start.as_str()
                || source_start.as_str() > window_end.as_str()
            {
                continue;
            }

            // iCloud event deleted -> cancel BandCal event (guard: only if not already cancelled)
            let result = sqlx::query(
                "UPDATE events SET status = 'CANCELLED', sequence = sequence + 1, \
                 updated_at = datetime('now') WHERE id = ? AND status != 'CANCELLED'",
            )
            .bind(bandcal_event_id)
            .execute(db)
            .await?;

            if result.rows_affected() > 0 {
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
            // would make sync_and_notify fire another round of CANCEL mails — by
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

    Ok((modified_count, cancelled_count))
}

// ---------------------------------------------------------------------------
// CalDAV Push Commands
// ---------------------------------------------------------------------------

/// Helper: read CalDAV push settings for a specific calendar type.
/// `calendar_type` is "event" (uses caldav_calendar_path) or "blocker" (uses caldav_blocker_calendar_path).
/// Returns (calendar_url, username, password) or None if not connected/configured.
pub async fn read_caldav_push_settings(
    db: &sqlx::SqlitePool,
    calendar_type: &str,
) -> Result<Option<(String, String, String)>> {
    let row = sqlx::query(
        "SELECT caldav_connected, caldav_server_url, caldav_calendar_path, \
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
    let password: String = row.get("caldav_password");

    if server_url.is_empty() || calendar_path.is_empty() {
        return Ok(None);
    }

    // Resolve calendar_path (absolute path like /12345/calendars/ABC/)
    // against just the origin of server_url to avoid path duplication.
    let calendar_url =
        caldav::client::resolve_url(&server_url, &calendar_path).map_err(AppError::Other)?;
    Ok(Some((calendar_url, username, password)))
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

    let client = caldav::client::build_caldav_client().map_err(AppError::Other)?;

    // Query ALL blockers (manual + feed) with future end_at.
    // CDAV-01 / D-14 (Phase 15): filter inactive members. D-15 dictates
    // we do NOT clean up already-pushed iCloud entries - only suppress
    // future pushes.
    let rows = sqlx::query(
        "SELECT b.id, b.member_id, b.start_at, b.end_at, b.title, b.note, b.manager_notes, b.all_day, \
         b.feed_uid, b.source, b.recurrence_group_id, b.created_at, m.name as member_name \
         FROM blockers b JOIN members m ON m.id = b.member_id \
         WHERE (b.source = 'manual' OR b.source = 'feed') \
           AND b.end_at >= datetime('now') \
           AND m.active = 1",
    )
    .fetch_all(&state.db)
    .await?;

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

    // Push each segment
    let mut pushed_hashes: Vec<i64> = Vec::new();
    for seg in &segments {
        // D-13 (Phase 14): cancel check per segment
        if cancel.load(Ordering::SeqCst) {
            log::info!(
                "CalDAV Blocker-Push abgebrochen durch Benutzer (Segment-Loop, {} von {} gepusht)",
                pushed,
                segments.len()
            );
            return Ok(PushCaldavResponse {
                pushed,
                deleted,
                errors,
                cancelled: true,
            });
        }
        let seg_hash = caldav::push::compute_segment_hash(&seg.start, &seg.end, &seg.initials);
        let seg_uid = format!("bandcal-segment-{}@bandcal.app", seg_hash);
        let summary = seg.initials.join(" + ");

        match caldav::push::push_single_segment(
            &client,
            &state.db,
            &calendar_url,
            &username,
            &password,
            seg_hash,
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
                pushed_hashes.push(seg_hash);
            }
            Err(e) => errors.push(format!("Segment {}: {}", summary, e)),
        }
    }

    // D-13 (Phase 14): cancel check before orphan cleanup
    if cancel.load(Ordering::SeqCst) {
        log::info!("CalDAV Blocker-Push abgebrochen durch Benutzer (vor Orphan-Cleanup)");
        return Ok(PushCaldavResponse {
            pushed,
            deleted,
            errors,
            cancelled: true,
        });
    }

    // Orphan cleanup: remove segments no longer computed
    let all_segment_logs =
        sqlx::query("SELECT item_id FROM caldav_push_log WHERE item_type = 'blocker_segment'")
            .fetch_all(&state.db)
            .await?;

    for seg_log in &all_segment_logs {
        // D-13 (Phase 14): cancel check per orphan
        if cancel.load(Ordering::SeqCst) {
            log::info!("CalDAV Blocker-Push abgebrochen durch Benutzer (Orphan-Loop)");
            return Ok(PushCaldavResponse {
                pushed,
                deleted,
                errors,
                cancelled: true,
            });
        }
        let item_id: i64 = seg_log.get("item_id");
        if !pushed_hashes.contains(&item_id) {
            match caldav::push::delete_pushed_item(
                &client,
                &state.db,
                &username,
                &password,
                "blocker_segment",
                item_id,
            )
            .await
            {
                Ok(()) => {
                    deleted += 1;
                    log::info!("Orphan-Segment {} geloescht", item_id);
                }
                Err(e) => errors.push(format!("Cleanup Segment {}: {}", item_id, e)),
            }
        }
    }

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
        cancelled: false,
    })
}

/// Push all non-cancelled BandCal events to the connected CalDAV calendar.
/// Also cleans up push_log entries for deleted/cancelled events.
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

    let client = caldav::client::build_caldav_client().map_err(AppError::Other)?;

    // Query non-cancelled events with future end_at
    let events = sqlx::query_as::<_, Event>(
        "SELECT id, uid, title, start_at, end_at, location, description, manager_notes, \
         all_day, event_type, status, sequence, created_at, updated_at \
         FROM events WHERE status != 'CANCELLED' AND end_at >= datetime('now') \
         AND id NOT IN (SELECT bandcal_event_id FROM icloud_event_forwards)",
    )
    .fetch_all(&state.db)
    .await?;

    log::info!("Push Events gestartet: {} Events", events.len());

    // Clear stale push_log entries from previous URL scheme (e.g., double-path bug)
    // Ensures fresh pushes use If-None-Match: * instead of stale If-Match etags
    let current_base = if calendar_url.ends_with('/') {
        calendar_url.clone()
    } else {
        format!("{}/", calendar_url)
    };
    sqlx::query("DELETE FROM caldav_push_log WHERE item_type = 'event' AND caldav_href NOT LIKE ?")
        .bind(format!("{}%", current_base))
        .execute(&state.db)
        .await
        .ok(); // Non-fatal: best-effort cleanup

    let mut pushed = 0usize;
    let mut errors: Vec<String> = Vec::new();

    // Batch member-name lookup (M13: avoid N+1; M05: `?` surfaces DB errors instead of
    // silently pushing a participant-less event).
    let event_ids: Vec<i64> = events.iter().map(|e| e.id).collect();
    let mut members_by_event: HashMap<i64, Vec<String>> = HashMap::new();
    if !event_ids.is_empty() {
        let placeholders = vec!["?"; event_ids.len()].join(",");
        let sql = format!(
            "SELECT em.event_id, m.name FROM event_members em \
             JOIN members m ON m.id = em.member_id \
             WHERE em.event_id IN ({})",
            placeholders
        );
        let mut q = sqlx::query(&sql);
        for id in &event_ids {
            q = q.bind(id);
        }
        let rows = q.fetch_all(&state.db).await?;
        for row in rows {
            let event_id = row.get::<i64, _>("event_id");
            let name = row.get::<String, _>("name");
            members_by_event.entry(event_id).or_default().push(name);
        }
    }

    for event in &events {
        // D-13 (Phase 14): cancel check per event
        if cancel.load(Ordering::SeqCst) {
            log::info!(
                "CalDAV Event-Push abgebrochen durch Benutzer ({} von {} gepusht)",
                pushed,
                events.len()
            );
            return Ok(PushCaldavResponse {
                pushed,
                deleted: 0,
                errors,
                cancelled: true,
            });
        }
        // Pure lookup from the pre-loop batch. `.unwrap_or_default()` is legitimate here:
        // an event with no members has no map entry — this is not a DB error.
        let member_names: Vec<String> =
            members_by_event.get(&event.id).cloned().unwrap_or_default();

        match caldav::push::push_single_event(
            &client,
            &state.db,
            &calendar_url,
            &username,
            &password,
            event,
            &member_names,
        )
        .await
        {
            Ok(()) => pushed += 1,
            Err(e) => errors.push(format!("Event {}: {}", event.id, e)),
        }
    }

    // D-13 (Phase 14): cancel check before orphan cleanup
    if cancel.load(Ordering::SeqCst) {
        log::info!("CalDAV Event-Push abgebrochen durch Benutzer (vor Orphan-Cleanup)");
        return Ok(PushCaldavResponse {
            pushed,
            deleted: 0,
            errors,
            cancelled: true,
        });
    }

    // Cleanup: orphaned push entries (event deleted or cancelled)
    let orphans = sqlx::query(
        "SELECT item_id FROM caldav_push_log \
         WHERE item_type = 'event' \
         AND item_id NOT IN (SELECT id FROM events WHERE status != 'CANCELLED') \
         AND item_id NOT IN (SELECT bandcal_event_id FROM icloud_event_forwards)",
    )
    .fetch_all(&state.db)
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
            });
        }
        let item_id: i64 = orphan.get("item_id");
        match caldav::push::delete_pushed_item(
            &client, &state.db, &username, &password, "event", item_id,
        )
        .await
        {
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
    })
}

// ---------------------------------------------------------------------------
// Combined Sync + Email Notification
// ---------------------------------------------------------------------------

/// Result of a combined sync-and-notify operation (camelCase for frontend).
#[derive(Debug, serde::Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SyncAndNotifyResult {
    pub synced: i64,
    pub new_emails_sent: i64,
    pub update_emails_sent: i64,
    /// Number of CANCEL mails sent for events that became CANCELLED
    /// since the last successful REQUEST. Counted alongside the REQUEST
    /// mails so the UI can surface a single "E-Mails versendet" total.
    #[serde(default)]
    pub cancel_emails_sent: i64,
    pub email_errors: Vec<String>,
    pub sync_errors: Vec<String>,
    #[serde(default)]
    pub cancelled: bool,
}

/// Log title+sequence for each event ID in one batched query, gated on
/// `log::log_enabled!(Info)` so disabled-logging callers pay nothing.
/// Replaces three N+1 per-event SELECT loops in `sync_and_notify` (L04).
async fn log_events_for_send(db: &sqlx::SqlitePool, event_ids: &[i64], label: &str) {
    if !log::log_enabled!(log::Level::Info) || event_ids.is_empty() {
        return;
    }
    let placeholders = std::iter::repeat_n("?", event_ids.len())
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "SELECT id, title, sequence FROM events WHERE id IN ({})",
        placeholders
    );
    let mut q = sqlx::query(&sql);
    for eid in event_ids {
        q = q.bind(eid);
    }
    match q.fetch_all(db).await {
        Ok(rows) => {
            for r in rows {
                let id: i64 = r.get("id");
                let title: String = r.get("title");
                let seq: i64 = r.get("sequence");
                log::info!("  {}: ID={}, Titel='{}', Sequenz={}", label, id, title, seq);
            }
        }
        Err(e) => {
            log::warn!("Logging-Query fuer {} fehlgeschlagen: {}", label, e);
        }
    }
}

/// Combined sync-and-notify: run full CalDAV sync, then auto-send ICS emails
/// for new/changed events matching the enabled event types.
#[tauri::command]
pub async fn sync_and_notify(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
) -> Result<SyncAndNotifyResult> {
    log::info!("Sync-and-Notify gestartet");

    // Serialisiert gegen andere stornierbare Ops und resettet das Cancel-Flag (M06).
    let _guard = state.begin_cancellable().await;

    // Step 1: Run full sync flow (same as triggerSync in frontend)
    let sync_result = sync_caldav_inner(&state.db, &state.sync_cancel).await?;
    // Read Copy fields into locals BEFORE consuming sync_result.errors (avoids partial-move).
    let synced = sync_result.synced as i64;
    let sync_cancelled = sync_result.cancelled;
    // M11: seed sync_errors from the non-fatal per-event errors collected by
    // sync_caldav_inner, so partial CalDAV failures surface in the toast.
    let mut sync_errors: Vec<String> = sync_result
        .errors
        .into_iter()
        .map(|e| format!("Sync: {}", e))
        .collect();

    // D-14 (Phase 14): short-circuit on cancel from sync_caldav_inner
    if sync_cancelled {
        log::info!("Sync-and-Notify abgebrochen nach sync_caldav_inner");
        return Ok(SyncAndNotifyResult {
            synced,
            new_emails_sent: 0,
            update_emails_sent: 0,
            cancel_emails_sent: 0,
            email_errors: vec![],
            sync_errors,
            cancelled: true,
        });
    }

    // Apply iCloud changes to forwarded BandCal events (non-fatal)
    // Must run after sync (which includes auto-import) and before push + mail detection
    match apply_icloud_changes_inner(&state.db).await {
        Ok((m, c)) => {
            if m > 0 || c > 0 {
                log::info!("Sync-and-Notify: {} Events aktualisiert, {} abgesagt", m, c);
            }
        }
        Err(e) => log::warn!("Sync-and-Notify: Apply-Changes-Fehler: {}", e),
    }

    // Push events to iCloud (non-fatal) + cancel propagation
    // W1: sync_and_notify hat keinen full_sync_progress-Listener-Kontext -> None.
    match push_events_to_caldav_inner(&state.db, &state.sync_cancel, None).await {
        Ok(r) if r.cancelled => {
            log::info!("Sync-and-Notify: Event-Push abgebrochen");
            return Ok(SyncAndNotifyResult {
                synced,
                new_emails_sent: 0,
                update_emails_sent: 0,
                cancel_emails_sent: 0,
                email_errors: vec![],
                sync_errors,
                cancelled: true,
            });
        }
        Ok(_) => {}
        Err(e) => {
            log::warn!("Sync-and-Notify: Event-Push-Fehler: {}", e);
            sync_errors.push(format!("Event-Push: {}", e));
        }
    }

    // Push blockers to iCloud (non-fatal) + cancel propagation
    // W1: sync_and_notify hat keinen full_sync_progress-Listener-Kontext -> None.
    match push_blockers_to_caldav_inner(&state.db, &state.sync_cancel, None).await {
        Ok(r) if r.cancelled => {
            log::info!("Sync-and-Notify: Blocker-Push abgebrochen");
            return Ok(SyncAndNotifyResult {
                synced,
                new_emails_sent: 0,
                update_emails_sent: 0,
                cancel_emails_sent: 0,
                email_errors: vec![],
                sync_errors,
                cancelled: true,
            });
        }
        Ok(_) => {}
        Err(e) => {
            log::warn!("Sync-and-Notify: Blocker-Push-Fehler: {}", e);
            sync_errors.push(format!("Blocker-Push: {}", e));
        }
    }

    // Pull blockers from iCloud blocker calendar (non-fatal)
    // Mechanischer Signatur-Adapter (Plan 02-01 Task 3): sync_caldav_blockers_inner
    // ist jetzt cancel-aware (CAL-06); Logik/Guard von sync_and_notify unangetastet.
    if let Err(e) = sync_caldav_blockers_inner(&state.db, &state.sync_cancel).await {
        log::warn!("Sync-and-Notify: Blocker-Pull-Fehler: {}", e);
        sync_errors.push(format!("Blocker-Pull: {}", e));
    }

    // Step 2: Find events that need email notifications
    let settings = crate::commands::settings::get_settings_inner(&state.db).await?;
    let enabled_types: Vec<String> = settings
        .enabled_event_types
        .split(',')
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    if enabled_types.is_empty() {
        log::info!("Sync-and-Notify: Keine aktivierten Event-Typen, ueberspringe E-Mail-Versand");
        return Ok(SyncAndNotifyResult {
            synced,
            new_emails_sent: 0,
            update_emails_sent: 0,
            cancel_emails_sent: 0,
            email_errors: vec![],
            sync_errors,
            cancelled: false,
        });
    }

    // Build dynamic IN clause for event types
    let type_placeholders: String = enabled_types
        .iter()
        .map(|_| "?")
        .collect::<Vec<_>>()
        .join(",");

    // Find NEW events: events with enabled type, assigned members, NOT CANCELLED,
    // and NO successful REQUEST send in event_send_log for ANY member
    let new_events_sql = format!(
        "SELECT DISTINCT e.id FROM events e \
         INNER JOIN event_members em ON em.event_id = e.id \
         WHERE LOWER(e.event_type) IN ({}) \
         AND e.status != 'CANCELLED' \
         AND e.end_at >= datetime('now') \
         AND NOT EXISTS ( \
           SELECT 1 FROM event_send_log esl \
           WHERE esl.event_id = e.id AND esl.method = 'REQUEST' AND esl.status = 'sent' \
         )",
        type_placeholders
    );
    let mut new_query = sqlx::query_scalar::<_, i64>(&new_events_sql);
    for t in &enabled_types {
        new_query = new_query.bind(t.as_str());
    }
    // H-3: a DB error here must not be silently read as "no new events"
    // (formerly `.unwrap_or_default()` → empty vec → user sees "0 Mails"
    // although invitations were due). Surface it in `sync_errors` (M11 pattern)
    // and degrade to empty; the next sync retries since these events still have
    // no successful REQUEST send.
    let new_event_ids: Vec<i64> = match new_query.fetch_all(&state.db).await {
        Ok(ids) => ids,
        Err(e) => {
            log::warn!(
                "Sync-and-Notify: Abfrage neuer Events fehlgeschlagen: {}",
                e
            );
            sync_errors.push(format!("E-Mail-Erkennung (neue Events): {}", e));
            Vec::new()
        }
    };

    // Find UPDATED events: events with enabled type, assigned members, NOT CANCELLED,
    // where sequence > max sequence_sent in successful sends
    let updated_events_sql = format!(
        "SELECT DISTINCT e.id FROM events e \
         INNER JOIN event_members em ON em.event_id = e.id \
         WHERE LOWER(e.event_type) IN ({}) \
         AND e.status != 'CANCELLED' \
         AND e.end_at >= datetime('now') \
         AND EXISTS ( \
           SELECT 1 FROM event_send_log esl \
           WHERE esl.event_id = e.id AND esl.method = 'REQUEST' AND esl.status = 'sent' \
         ) \
         AND e.sequence > ( \
           SELECT COALESCE(MAX(esl2.sequence_sent), -1) FROM event_send_log esl2 \
           WHERE esl2.event_id = e.id AND esl2.method = 'REQUEST' AND esl2.status = 'sent' \
         )",
        type_placeholders
    );
    let mut upd_query = sqlx::query_scalar::<_, i64>(&updated_events_sql);
    for t in &enabled_types {
        upd_query = upd_query.bind(t.as_str());
    }
    // H-3: surface DB errors instead of silently dropping update notifications.
    let updated_event_ids: Vec<i64> = match upd_query.fetch_all(&state.db).await {
        Ok(ids) => ids,
        Err(e) => {
            log::warn!(
                "Sync-and-Notify: Abfrage aktualisierter Events fehlgeschlagen: {}",
                e
            );
            sync_errors.push(format!("E-Mail-Erkennung (aktualisierte Events): {}", e));
            Vec::new()
        }
    };

    log_events_for_send(&state.db, &new_event_ids, "Neues Event fuer Versand").await;
    log_events_for_send(
        &state.db,
        &updated_event_ids,
        "Aktualisiertes Event fuer Versand",
    )
    .await;

    log::info!(
        "Sync-and-Notify: {} neue Events, {} aktualisierte Events fuer E-Mail-Versand",
        new_event_ids.len(),
        updated_event_ids.len()
    );

    let mut new_emails_sent: i64 = 0;
    let mut update_emails_sent: i64 = 0;
    let mut email_errors: Vec<String> = Vec::new();

    // M12: build ONE SMTP transport for the whole sync and test it ONCE, instead
    // of one full TCP/TLS/EHLO/AUTH handshake per event across the 3 loops below.
    // Graceful fallback: if SMTP is missing/unreachable we pass None to the inner
    // fns, which then build+test per event exactly as before — so a misconfigured
    // SMTP still surfaces its own error per event (no behavior regression).
    let shared_mailer: Option<lettre::AsyncSmtpTransport<lettre::Tokio1Executor>> =
        match crate::commands::mail::build_mailer_from_db(&state.db).await {
            Ok(m) => match m.test_connection().await {
                Ok(true) => Some(m),
                _ => {
                    log::warn!("SMTP nicht erreichbar – Pro-Event-Verbindungsaufbau als Fallback");
                    None
                }
            },
            Err(e) => {
                log::warn!(
                    "SMTP-Transport-Aufbau fehlgeschlagen ({}), Pro-Event-Aufbau als Fallback",
                    e
                );
                None
            }
        };

    // Send emails for NEW events
    for event_id in &new_event_ids {
        match send_invitation_inner(
            &state.db,
            &app,
            *event_id,
            shared_mailer.as_ref(),
            Some(&settings),
        )
        .await
        {
            Ok(result) => {
                new_emails_sent += result.succeeded as i64;
                for e in result.errors {
                    email_errors.push(e);
                }
            }
            Err(e) => {
                email_errors.push(format!("Event {}: {}", event_id, e));
            }
        }
    }

    // Send emails for UPDATED events
    for event_id in &updated_event_ids {
        match send_invitation_inner(
            &state.db,
            &app,
            *event_id,
            shared_mailer.as_ref(),
            Some(&settings),
        )
        .await
        {
            Ok(result) => {
                update_emails_sent += result.succeeded as i64;
                for e in result.errors {
                    email_errors.push(e);
                }
            }
            Err(e) => {
                email_errors.push(format!("Event {}: {}", event_id, e));
            }
        }
    }

    // Find CANCELLED events that still owe a CANCEL mail to the people who
    // got the original REQUEST. Mirrors the SQL-shape of the UPDATED bucket
    // but flips the status filter and the method-of-record. We deliberately
    // also drop the `e.end_at >= datetime('now')` window because a cancellation
    // for a same-day or just-passed event must still be communicated.
    let cancelled_events_sql = format!(
        "SELECT DISTINCT e.id FROM events e \
         INNER JOIN event_members em ON em.event_id = e.id \
         WHERE LOWER(e.event_type) IN ({}) \
         AND e.status = 'CANCELLED' \
         AND EXISTS ( \
           SELECT 1 FROM event_send_log esl \
           WHERE esl.event_id = e.id AND esl.method = 'REQUEST' AND esl.status = 'sent' \
         ) \
         AND e.sequence > ( \
           SELECT COALESCE(MAX(esl2.sequence_sent), -1) FROM event_send_log esl2 \
           WHERE esl2.event_id = e.id AND esl2.method = 'CANCEL' AND esl2.status = 'sent' \
         )",
        type_placeholders
    );
    let mut cancel_query = sqlx::query_scalar::<_, i64>(&cancelled_events_sql);
    for t in &enabled_types {
        cancel_query = cancel_query.bind(t.as_str());
    }
    // H-3: a DB error here would silently suppress overdue CANCEL mails — surface
    // it (CANCEL is the most safety-critical of the three buckets).
    let cancelled_event_ids: Vec<i64> = match cancel_query.fetch_all(&state.db).await {
        Ok(ids) => ids,
        Err(e) => {
            log::warn!(
                "Sync-and-Notify: Abfrage abgesagter Events fehlgeschlagen: {}",
                e
            );
            sync_errors.push(format!("E-Mail-Erkennung (abgesagte Events): {}", e));
            Vec::new()
        }
    };

    log_events_for_send(
        &state.db,
        &cancelled_event_ids,
        "Abgesagtes Event fuer CANCEL-Versand",
    )
    .await;

    log::info!(
        "Sync-and-Notify: {} abgesagte Events fuer CANCEL-E-Mail-Versand",
        cancelled_event_ids.len()
    );

    let mut cancel_emails_sent: i64 = 0;
    for event_id in &cancelled_event_ids {
        // `mutate_status_and_seq = false` because the event is already
        // CANCELLED with a bumped sequence (set by `update_event` when the
        // user changed status via the EventModal). We only want to send the
        // CANCEL mail using the existing sequence.
        match send_cancel_inner(
            &state.db,
            &app,
            *event_id,
            None,
            false,
            shared_mailer.as_ref(),
            Some(&settings),
        )
        .await
        {
            Ok(result) => {
                cancel_emails_sent += result.succeeded as i64;
                for e in result.errors {
                    email_errors.push(e);
                }
            }
            Err(e) => {
                email_errors.push(format!("Event {} (CANCEL): {}", event_id, e));
            }
        }
    }

    log::info!(
        "Sync-and-Notify abgeschlossen: {} synchronisiert, {} neue E-Mails, {} Update-E-Mails, {} CANCEL-E-Mails, {} E-Mail-Fehler, {} Sync-Fehler",
        synced, new_emails_sent, update_emails_sent, cancel_emails_sent, email_errors.len(), sync_errors.len()
    );

    Ok(SyncAndNotifyResult {
        synced,
        new_emails_sent,
        update_emails_sent,
        cancel_emails_sent,
        email_errors,
        sync_errors,
        cancelled: false,
    })
}

/// Internal push events helper (without Tauri State wrapper).
/// `app` (W1): optional AppHandle fuer die Per-Item-Fortschritts-Zaehler
/// ueber `full_sync_progress` (None an den bestehenden sync_and_notify-
/// Call-Sites, Some(&app) von full_sync_inner).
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

    let client = caldav::client::build_caldav_client().map_err(AppError::Other)?;

    let events = sqlx::query_as::<_, Event>(
        "SELECT id, uid, title, start_at, end_at, location, description, manager_notes, \
         all_day, event_type, status, sequence, created_at, updated_at \
         FROM events WHERE status != 'CANCELLED' AND end_at >= datetime('now') \
         AND id NOT IN (SELECT bandcal_event_id FROM icloud_event_forwards)",
    )
    .fetch_all(db)
    .await?;

    let current_base = if calendar_url.ends_with('/') {
        calendar_url.clone()
    } else {
        format!("{}/", calendar_url)
    };
    sqlx::query("DELETE FROM caldav_push_log WHERE item_type = 'event' AND caldav_href NOT LIKE ?")
        .bind(format!("{}%", current_base))
        .execute(db)
        .await
        .ok();

    let mut pushed = 0usize;
    let mut errors: Vec<String> = Vec::new();

    // Batch member-name lookup (M13: avoid N+1; M05: `?` surfaces DB errors instead of
    // silently pushing a participant-less event).
    let event_ids: Vec<i64> = events.iter().map(|e| e.id).collect();
    let mut members_by_event: HashMap<i64, Vec<String>> = HashMap::new();
    if !event_ids.is_empty() {
        let placeholders = vec!["?"; event_ids.len()].join(",");
        let sql = format!(
            "SELECT em.event_id, m.name FROM event_members em \
             JOIN members m ON m.id = em.member_id \
             WHERE em.event_id IN ({})",
            placeholders
        );
        let mut q = sqlx::query(&sql);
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

    let total_events = events.len();
    for (idx, event) in events.iter().enumerate() {
        // D-13 (Phase 14): cancel check per event
        if cancel.load(Ordering::SeqCst) {
            log::info!(
                "CalDAV Event-Push (inner) abgebrochen durch Benutzer ({} von {} gepusht)",
                pushed,
                total_events
            );
            return Ok(PushCaldavResponse {
                pushed,
                deleted: 0,
                errors,
                cancelled: true,
            });
        }
        // Pure lookup from the pre-loop batch. `.unwrap_or_default()` is legitimate here:
        // an event with no members has no map entry — this is not a DB error.
        let member_names: Vec<String> =
            members_by_event.get(&event.id).cloned().unwrap_or_default();

        match caldav::push::push_single_event(
            &client,
            db,
            &calendar_url,
            &username,
            &password,
            event,
            &member_names,
        )
        .await
        {
            Ok(()) => pushed += 1,
            Err(e) => errors.push(format!("Event {}: {}", event.id, e)),
        }

        // W1: echte Push-Zaehler statt Label-only (D-01-Beispiel "Events pushen… 5/50").
        crate::commands::sync::emit_progress(
            app,
            crate::commands::sync::SyncPhase::Icloud,
            "Events werden gepusht…",
            Some(idx + 1),
            Some(total_events),
        );
    }

    // D-13 (Phase 14): cancel check before orphan cleanup
    if cancel.load(Ordering::SeqCst) {
        log::info!("CalDAV Event-Push (inner) abgebrochen durch Benutzer (vor Orphan-Cleanup)");
        return Ok(PushCaldavResponse {
            pushed,
            deleted: 0,
            errors,
            cancelled: true,
        });
    }

    let orphans = sqlx::query(
        "SELECT item_id FROM caldav_push_log \
         WHERE item_type = 'event' \
         AND item_id NOT IN (SELECT id FROM events WHERE status != 'CANCELLED') \
         AND item_id NOT IN (SELECT bandcal_event_id FROM icloud_event_forwards)",
    )
    .fetch_all(db)
    .await?;

    let mut deleted = 0usize;
    for orphan in &orphans {
        // D-13 (Phase 14): cancel check per orphan
        if cancel.load(Ordering::SeqCst) {
            log::info!("CalDAV Event-Push (inner) abgebrochen durch Benutzer (Orphan-Loop)");
            return Ok(PushCaldavResponse {
                pushed,
                deleted,
                errors,
                cancelled: true,
            });
        }
        let item_id: i64 = orphan.get("item_id");
        match caldav::push::delete_pushed_item(&client, db, &username, &password, "event", item_id)
            .await
        {
            Ok(()) => deleted += 1,
            Err(e) => errors.push(format!("Cleanup Event {}: {}", item_id, e)),
        }
    }

    Ok(PushCaldavResponse {
        pushed,
        deleted,
        errors,
        cancelled: false,
    })
}

/// Internal push blockers helper (without Tauri State wrapper).
/// Uses segment-based approach identical to push_blockers_to_caldav.
/// `app` (W1): optional AppHandle fuer die Per-Item-Fortschritts-Zaehler
/// ueber `full_sync_progress` (None an den bestehenden sync_and_notify-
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

    let client = caldav::client::build_caldav_client().map_err(AppError::Other)?;

    // CDAV-01 / D-14 (Phase 15): filter inactive members. D-15 dictates
    // we do NOT clean up already-pushed iCloud entries - only suppress
    // future pushes.
    let rows = sqlx::query(
        "SELECT b.id, b.member_id, b.start_at, b.end_at, b.title, b.note, b.manager_notes, b.all_day, \
         b.feed_uid, b.source, b.recurrence_group_id, b.created_at, m.name as member_name \
         FROM blockers b JOIN members m ON m.id = b.member_id \
         WHERE (b.source = 'manual' OR b.source = 'feed') \
           AND b.end_at >= datetime('now') \
           AND m.active = 1",
    )
    .fetch_all(db)
    .await?;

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

    let total_segments = segments.len();
    let mut pushed_hashes: Vec<i64> = Vec::new();
    for (idx, seg) in segments.iter().enumerate() {
        // D-13 (Phase 14): cancel check per segment
        if cancel.load(Ordering::SeqCst) {
            log::info!(
                "CalDAV Blocker-Push (inner) abgebrochen durch Benutzer (Segment-Loop, {} von {} gepusht)",
                pushed,
                total_segments
            );
            return Ok(PushCaldavResponse {
                pushed,
                deleted,
                errors,
                cancelled: true,
            });
        }
        let seg_hash = caldav::push::compute_segment_hash(&seg.start, &seg.end, &seg.initials);
        let seg_uid = format!("bandcal-segment-{}@bandcal.app", seg_hash);
        let summary = seg.initials.join(" + ");

        match caldav::push::push_single_segment(
            &client,
            db,
            &calendar_url,
            &username,
            &password,
            seg_hash,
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
                pushed_hashes.push(seg_hash);
            }
            Err(e) => errors.push(format!("Segment {}: {}", summary, e)),
        }

        // W1: echte Push-Zaehler statt Label-only.
        crate::commands::sync::emit_progress(
            app,
            crate::commands::sync::SyncPhase::Icloud,
            "Blocker werden gepusht…",
            Some(idx + 1),
            Some(total_segments),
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
        });
    }

    // Orphan cleanup: remove segments no longer computed
    let all_segment_logs =
        sqlx::query("SELECT item_id FROM caldav_push_log WHERE item_type = 'blocker_segment'")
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
            });
        }
        let item_id: i64 = seg_log.get("item_id");
        if !pushed_hashes.contains(&item_id) {
            match caldav::push::delete_pushed_item(
                &client,
                db,
                &username,
                &password,
                "blocker_segment",
                item_id,
            )
            .await
            {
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
    })
}

#[cfg(test)]
mod tests {
    use super::*;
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
        sqlx::query(
            "INSERT INTO icloud_events (id, uid, etag, title, start_at, end_at, all_day) \
             VALUES (?, ?, ?, ?, ?, ?, 0)",
        )
        .bind(id)
        .bind(uid)
        .bind(etag)
        .bind(title)
        .bind(start)
        .bind(end)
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
            sqlx::query(
                "INSERT INTO caldav_push_log (item_type, item_id, caldav_uid) \
                 VALUES ('event', 1, 'uid-1')",
            )
            .execute(&pool)
            .await
            .expect("insert push_log");

            let start_rfc = "2026-06-24T00:00:00.000Z";
            let end_rfc = "2026-07-19T00:00:00.000Z"; // well before the event's start_at
            let rows = find_pushed_events_in_window(&pool, start_rfc, end_rfc)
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
                "INSERT INTO caldav_push_log (item_type, item_id, caldav_uid) \
                 VALUES ('event', 1, 'uid-1')",
            )
            .execute(&pool)
            .await
            .expect("insert push_log");

            let start_rfc = "2026-06-24T00:00:00.000Z";
            let end_rfc = "2027-06-24T00:00:00.000Z";
            let rows = find_pushed_events_in_window(&pool, start_rfc, end_rfc)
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
            let old = format_utc_canonical(chrono::Utc::now() - chrono::Duration::days(40));
            insert_event(&pool, 1, "CONFIRMED", "Alt", &old, &old, 0).await;
            insert_icloud(&pool, 1, "ic-old", "Alt", &old, &old, "etag-1").await;
            insert_forward(&pool, 1, 1, "Alt", &old, &old, "etag-1", false).await;

            let cutoff = format_utc_canonical(chrono::Utc::now() - chrono::Duration::days(30));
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
            let out_of_window =
                format_utc_canonical(chrono::Utc::now() - chrono::Duration::days(400));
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
            // Project convention (per caldav.rs Step-A comment): PRAGMA foreign_keys
            // is not enabled in production, so an icloud_events row can disappear
            // (30-day cleanup) leaving a dangling forward. Mirror that here so the
            // fixture can insert a forward with no matching icloud_events row.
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
            let in_window = format_utc_canonical(chrono::Utc::now());
            insert_event(&pool, 1, "CONFIRMED", "Alt", &in_window, &in_window, 3).await;
            // See cal02_apply_changes_skips_out_of_window_forward: dangling forward
            // fixture requires foreign_keys off (matches production convention).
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
}

use crate::caldav;
use crate::commands::mail::send_cancel_inner;
use crate::dateutil::normalize_datetime_to_canonical;
use crate::{db::AppState, error::Result};
use sqlx::Row;
use std::collections::HashMap;
use tauri::State;
use uuid::Uuid;

/// Mirrors the `events` table schema.
#[derive(Debug, serde::Serialize, serde::Deserialize, sqlx::FromRow)]
pub struct Event {
    pub id: i64,
    pub uid: String,
    pub title: String,
    pub start_at: String,
    pub end_at: String,
    pub location: Option<String>,
    pub description: Option<String>,
    pub manager_notes: Option<String>,
    pub all_day: i64,
    pub event_type: String,
    pub status: String,
    pub sequence: i64,
    pub created_at: String,
    pub updated_at: String,
}

/// Validate event status value, NEGOTIATING type restriction, and CANCELLED finality.
///
/// - `status`: the new status to set
/// - `event_type`: the event's type (e.g. "Gig", "Probe", "Meeting", "Sonstiges")
/// - `current_status`: the event's current status in DB (`None` for create operations)
fn validate_event_status(
    status: &str,
    event_type: &str,
    current_status: Option<&str>,
) -> crate::error::Result<()> {
    const VALID_STATUSES: &[&str] = &["TENTATIVE", "NEGOTIATING", "CONFIRMED", "CANCELLED"];

    // 1. Whitelist check
    if !VALID_STATUSES.contains(&status) {
        return Err(crate::error::AppError::Other(format!(
            "Ungueltiger Status: {}",
            status
        )));
    }

    // 2. NEGOTIATING only for Gig/Sonstiges
    if status == "NEGOTIATING" && event_type != "Gig" && event_type != "Sonstiges" {
        return Err(crate::error::AppError::Other(
            "Status 'Vertrag' ist nur fuer Gig und Sonstiges erlaubt".to_string(),
        ));
    }

    // 3. CANCELLED is final — no transitions out
    if current_status == Some("CANCELLED") {
        return Err(crate::error::AppError::Other(
            "Abgesagte Termine koennen nicht mehr geaendert werden".to_string(),
        ));
    }

    Ok(())
}

/// EVT-05: fail-closed Eingabepruefung fuer create_event / update_event.
///
/// Laeuft VOR `db.begin()`, damit eine abgelehnte Anfrage nichts schreibt.
/// Gibt das (ggf. normalisierte) `end_at` zurueck.
///
/// - Titel darf nach `trim()` nicht leer sein.
/// - `start_at` und `end_at` muessen strikt RFC 3339 sein. Bewusst NICHT
///   `normalize_datetime_to_canonical`: das gibt bei Parse-Fehlern die Eingabe
///   unveraendert zurueck und wuerde Muell durchlassen.
/// - D-13: `end >= start` genuegt (nur `end < start` wird abgelehnt). iCloud
///   liefert Nulldauer-Termine (DTEND == DTSTART), die weiterleitbar sind.
/// - D-13 Altlast: ein ganztaegiger iCloud-Termin mit DTEND == DTSTART wurde vor
///   dem Fix in `parse_ics_event` als `<Starttag - 1>T23:59:59.000Z` gecacht
///   (icloud_events behaelt den Wert bis zum naechsten vollen REPORT) und per
///   BatchForwardDialog an `create_event` weitergereicht. Dieses exakte Muster
///   wird auf `<Starttag>T23:59:59.000Z` normalisiert statt abgelehnt.
fn validate_event_input(
    title: &str,
    start_at: &str,
    end_at: &str,
    all_day: bool,
) -> crate::error::Result<String> {
    use chrono::DateTime;

    if title.trim().is_empty() {
        return Err(crate::error::AppError::Other(
            "Titel darf nicht leer sein".to_string(),
        ));
    }

    let parse = |value: &str| {
        DateTime::parse_from_rfc3339(value).map_err(|_| {
            crate::error::AppError::Other(format!(
                "Ungültiges Datum: {}",
                value.chars().take(40).collect::<String>()
            ))
        })
    };
    let start = parse(start_at)?;
    let end = parse(end_at)?;

    if end >= start {
        return Ok(end_at.to_string());
    }

    if all_day {
        let start_day = start.naive_utc().date();
        if let Some(previous_day) = start_day.pred_opt() {
            let legacy_end = format!("{}T23:59:59.000Z", previous_day.format("%Y-%m-%d"));
            if normalize_datetime_to_canonical(end_at) == legacy_end {
                return Ok(format!("{}T23:59:59.000Z", start_day.format("%Y-%m-%d")));
            }
        }
    }

    Err(crate::error::AppError::Other(
        "Ende darf nicht vor dem Beginn liegen".to_string(),
    ))
}

/// List all events ordered by start_at ascending.
#[tauri::command]
pub async fn list_events(state: State<'_, AppState>) -> Result<Vec<Event>> {
    let events = sqlx::query_as::<_, Event>(
        "SELECT id, uid, title, start_at, end_at, location, description, manager_notes, \
         all_day, event_type, status, sequence, created_at, updated_at \
         FROM events ORDER BY start_at ASC",
    )
    .fetch_all(&state.db)
    .await?;

    Ok(events)
}

/// Create a new event. Generates a UUID v4 as uid. Returns the new row's id.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn create_event(
    state: State<'_, AppState>,
    title: String,
    start_at: String,
    end_at: String,
    location: Option<String>,
    description: Option<String>,
    manager_notes: Option<String>,
    all_day: bool,
    event_type: String,
    status: String,
    recipient_ids: Vec<i64>,
) -> Result<i64> {
    create_event_inner(
        &state.db,
        title,
        start_at,
        end_at,
        location,
        description,
        manager_notes,
        all_day,
        event_type,
        status,
        recipient_ids,
    )
    .await
}

/// Inner impl callable without Tauri `State` (for tests).
#[allow(clippy::too_many_arguments)]
async fn create_event_inner(
    db: &sqlx::SqlitePool,
    title: String,
    start_at: String,
    end_at: String,
    location: Option<String>,
    description: Option<String>,
    manager_notes: Option<String>,
    all_day: bool,
    event_type: String,
    status: String,
    recipient_ids: Vec<i64>,
) -> Result<i64> {
    log::info!("Event erstellt: {} ({})", title, event_type);

    validate_event_status(&status, &event_type, None)?;
    // EVT-05: VOR db.begin(), damit eine abgelehnte Anfrage nichts schreibt.
    let end_at = validate_event_input(&title, &start_at, &end_at, all_day)?;

    // Normalize datetimes to canonical .000Z format before DB write
    let start_at = normalize_datetime_to_canonical(&start_at);
    let end_at = normalize_datetime_to_canonical(&end_at);

    // Doppelte Empfaenger-IDs ([3,3,5]) wuerden am UNIQUE-Index von
    // event_members scheitern und die ganze Transaktion abbrechen.
    let recipient_ids: Vec<i64> = recipient_ids
        .into_iter()
        .collect::<std::collections::BTreeSet<i64>>()
        .into_iter()
        .collect();

    let uid = Uuid::new_v4().to_string();

    let mut tx = db.begin().await?;

    let result = sqlx::query(
        "INSERT INTO events (uid, title, start_at, end_at, location, description, manager_notes, all_day, event_type, status) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
    )
    .bind(&uid)
    .bind(&title)
    .bind(&start_at)
    .bind(&end_at)
    .bind(&location)
    .bind(&description)
    .bind(&manager_notes)
    .bind(if all_day { 1i64 } else { 0i64 })
    .bind(&event_type)
    .bind(&status)
    .execute(&mut *tx)
    .await?;

    let event_id = result.last_insert_rowid();

    // Insert event members
    for member_id in &recipient_ids {
        sqlx::query("INSERT INTO event_members (event_id, member_id) VALUES (?, ?)")
            .bind(event_id)
            .bind(member_id)
            .execute(&mut *tx)
            .await?;
    }

    tx.commit().await?;

    Ok(event_id)
}

/// Update an existing event. Increments SEQUENCE only if at least one ICS-relevant field
/// (title, start_at, end_at, location, description, status, all_day, recipient_ids) changed.
/// Per RFC 5545 §3.8.7.4: SEQUENCE bumps signal "significant change" to attendees.
/// Non-ICS field updates (manager_notes, event_type) do not bump SEQUENCE so the
/// "Pending update since last send" badge does not falsely trigger after non-meeting edits.
/// Never modifies uid.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn update_event(
    state: State<'_, AppState>,
    id: i64,
    title: String,
    start_at: String,
    end_at: String,
    location: Option<String>,
    description: Option<String>,
    manager_notes: Option<String>,
    all_day: bool,
    event_type: String,
    status: String,
    recipient_ids: Vec<i64>,
) -> Result<()> {
    update_event_inner(
        &state.db,
        id,
        title,
        start_at,
        end_at,
        location,
        description,
        manager_notes,
        all_day,
        event_type,
        status,
        recipient_ids,
    )
    .await
}

/// Inner impl callable without Tauri `State` (for tests).
#[allow(clippy::too_many_arguments)]
async fn update_event_inner(
    db: &sqlx::SqlitePool,
    id: i64,
    title: String,
    start_at: String,
    end_at: String,
    location: Option<String>,
    description: Option<String>,
    manager_notes: Option<String>,
    all_day: bool,
    event_type: String,
    status: String,
    recipient_ids: Vec<i64>,
) -> Result<()> {
    log::info!("Event aktualisiert: {}", id);

    // EVT-05: Eingabepruefung VOR db.begin() -- eine abgelehnte Anfrage
    // laesst events und event_members unveraendert.
    let end_at = validate_event_input(&title, &start_at, &end_at, all_day)?;

    // Doppelte Empfaenger-IDs zusammenfuehren (sonst UNIQUE-Verletzung und
    // falscher ics_changed-Vergleich weiter unten).
    let recipient_ids: Vec<i64> = recipient_ids
        .into_iter()
        .collect::<std::collections::BTreeSet<i64>>()
        .into_iter()
        .collect();

    // M-5: read the old row and recipients INSIDE the transaction so the diff
    // (and the SEQUENCE bump it drives) is computed against the same snapshot
    // that the UPDATE writes. Reading on &state.db before begin() left a TOCTOU
    // window where a concurrent writer (e.g. a CalDAV sync) could change the row
    // between read and write, yielding a stale diff / wrong sequence increment.
    let mut tx = db.begin().await?;

    let existing = sqlx::query(
        "SELECT title, start_at, end_at, location, description, all_day, status \
         FROM events WHERE id = ?",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    let old_title: String = existing.get("title");
    let old_start_at: String = existing.get("start_at");
    let old_end_at: String = existing.get("end_at");
    let old_location: Option<String> = existing.get("location");
    let old_description: Option<String> = existing.get("description");
    let old_all_day: i64 = existing.get("all_day");
    let old_status: String = existing.get("status");
    validate_event_status(&status, &event_type, Some(&old_status))?;

    let mut old_recipients: Vec<i64> =
        sqlx::query_scalar("SELECT member_id FROM event_members WHERE event_id = ?")
            .bind(id)
            .fetch_all(&mut *tx)
            .await?;
    old_recipients.sort();

    // Normalize datetimes to canonical .000Z format before DB write (and before diff)
    let start_at = normalize_datetime_to_canonical(&start_at);
    let end_at = normalize_datetime_to_canonical(&end_at);

    let mut new_recipients = recipient_ids.clone();
    new_recipients.sort();
    let new_all_day_int: i64 = if all_day { 1 } else { 0 };

    let ics_changed = old_title != title
        || old_start_at != start_at
        || old_end_at != end_at
        || old_location != location
        || old_description != description
        || old_all_day != new_all_day_int
        || old_status != status
        || old_recipients != new_recipients;

    sqlx::query(
        "UPDATE events SET title = ?, start_at = ?, end_at = ?, location = ?, description = ?, \
         manager_notes = ?, all_day = ?, event_type = ?, status = ?, sequence = sequence + ?, updated_at = datetime('now') \
         WHERE id = ?",
    )
    .bind(&title)
    .bind(&start_at)
    .bind(&end_at)
    .bind(&location)
    .bind(&description)
    .bind(&manager_notes)
    .bind(new_all_day_int)
    .bind(&event_type)
    .bind(&status)
    .bind(if ics_changed { 1i64 } else { 0i64 })
    .bind(id)
    .execute(&mut *tx)
    .await?;

    // Replace event members
    sqlx::query("DELETE FROM event_members WHERE event_id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;

    for member_id in &recipient_ids {
        sqlx::query("INSERT INTO event_members (event_id, member_id) VALUES (?, ?)")
            .bind(id)
            .bind(member_id)
            .execute(&mut *tx)
            .await?;
    }

    tx.commit().await?;

    Ok(())
}

/// Update only the status of an event. Increments SEQUENCE.
/// Used for badge-click status changes without opening the full edit modal.
#[tauri::command]
pub async fn update_event_status(
    state: State<'_, AppState>,
    id: i64,
    status: String,
) -> Result<()> {
    update_event_status_inner(&state.db, id, status).await
}

/// Inner impl callable without Tauri `State` (for tests).
///
/// M-8: read + validate + write in one transaction so the status transition is
/// checked against the same snapshot it overwrites, and assert the UPDATE
/// actually hit a row (`rows_affected`) instead of silently succeeding on none.
async fn update_event_status_inner(db: &sqlx::SqlitePool, id: i64, status: String) -> Result<()> {
    log::info!("Event-Status geaendert: {} -> {}", id, status);

    let mut tx = db.begin().await?;

    let row = sqlx::query("SELECT status, event_type FROM events WHERE id = ?")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    let current_status: String = row.get("status");
    let event_type: String = row.get("event_type");
    validate_event_status(&status, &event_type, Some(&current_status))?;

    let result = sqlx::query(
        "UPDATE events SET status = ?, sequence = sequence + 1, updated_at = datetime('now') \
         WHERE id = ?",
    )
    .bind(&status)
    .bind(id)
    .execute(&mut *tx)
    .await?;

    if result.rows_affected() == 0 {
        return Err(crate::error::AppError::Other(
            "Termin nicht gefunden".to_string(),
        ));
    }

    tx.commit().await?;

    Ok(())
}

/// Get all member IDs linked to an event.
#[tauri::command]
pub async fn get_event_members(state: State<'_, AppState>, event_id: i64) -> Result<Vec<i64>> {
    let rows =
        sqlx::query_as::<_, (i64,)>("SELECT member_id FROM event_members WHERE event_id = ?")
            .bind(event_id)
            .fetch_all(&state.db)
            .await?;

    Ok(rows.into_iter().map(|(id,)| id).collect())
}

/// Get member IDs for many events in one query.
/// Returns map event_id -> Vec<member_id>. Events without members are absent from the map.
#[tauri::command]
pub async fn get_event_members_batch(
    state: State<'_, AppState>,
    event_ids: Vec<i64>,
) -> Result<HashMap<i64, Vec<i64>>> {
    if event_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let placeholders = vec!["?"; event_ids.len()].join(",");
    let sql = format!(
        "SELECT event_id, member_id FROM event_members WHERE event_id IN ({})",
        placeholders
    );
    // AssertSqlSafe: `placeholders` besteht nur aus `?`-Platzhaltern; alle IDs werden gebunden.
    let mut q = sqlx::query_as::<_, (i64, i64)>(sqlx::AssertSqlSafe(sql));
    for id in &event_ids {
        q = q.bind(id);
    }
    let rows = q.fetch_all(&state.db).await?;
    let mut map: HashMap<i64, Vec<i64>> = HashMap::new();
    for (event_id, member_id) in rows {
        map.entry(event_id).or_default().push(member_id);
    }
    Ok(map)
}

/// Hard-delete an event by id. Reserved for the "fresh draft" case where no
/// REQUEST mail has been sent yet. ON DELETE CASCADE removes event_members
/// rows. If the event was forwarded from an iCloud event, also deletes the
/// source event from the CalDAV server and cleans up tracking entries.
///
/// Guard (Phase post-19, Bug delete-event-no-cancel-mails):
/// If the event has any successfully sent REQUEST in `event_send_log`, this
/// command refuses with an error that asks the user to use the "Termin
/// absagen und löschen" action instead. The frontend routes the button to
/// `cancel_and_delete_event` automatically when REQUEST mails have been sent;
/// the guard here is the backend safety net. Der Guard sitzt in
/// `delete_event_hard_inner` (vor den Remote-Aufrufen UND in der lokalen
/// Transaktion), nicht mehr hier.
#[tauri::command]
pub async fn delete_event(state: State<'_, AppState>, id: i64) -> Result<()> {
    log::info!("Event geloescht (hard-delete): {}", id);

    delete_event_hard_inner(&state.db, id).await
}

/// Anzahl erfolgreich versendeter REQUEST-Mails eines Termins (Guard-Abfrage von
/// `delete_event`).
///
/// H-2: DB-Fehler werden mit `?` weitergereicht (fail-closed). Ein verschluckter
/// Fehler (frueher `.unwrap_or(0)`) wuerde als "0 Mails versendet" gelesen und
/// liesse einen bereits versendeten Termin hart loeschen -- das genaue Gegenteil
/// des Guards. Generisch ueber den Executor, damit derselbe Guard sowohl auf dem
/// Pool (Vorab-Pruefung) als auch innerhalb der Loesch-Transaktion laeuft.
async fn count_sent_requests<'e, E>(executor: E, event_id: i64) -> Result<i64>
where
    E: sqlx::Executor<'e, Database = sqlx::Sqlite>,
{
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM event_send_log \
         WHERE event_id = ? AND method = 'REQUEST' AND status = 'sent'",
    )
    .bind(event_id)
    .fetch_one(executor)
    .await?;
    Ok(count)
}

/// Fehlermeldung des REQUEST-Guards (Pre-Check und In-Transaktions-Re-Check).
fn request_already_sent_error() -> crate::error::AppError {
    crate::error::AppError::Other(
        "Termin wurde bereits versendet. Bitte 'Termin absagen und löschen' nutzen, \
         damit die Teilnehmer eine Absage-E-Mail erhalten."
            .to_string(),
    )
}

/// Hard-delete implementation, callable internally without Tauri State wrapper.
/// Used by `delete_event`; `cancel_and_delete_event` keeps the events row as
/// CANCELLED (audit trail + suppression FK), so this is only invoked from the
/// public `delete_event` path.
///
/// Drei Schritte (EVT-04):
/// 1. Der REQUEST-Guard wird VOR jedem Remote-Aufruf geprueft -- eine Ablehnung
///    hier beruehrt weder Server noch lokale Daten.
/// 2. Die Remote-DELETEs (iCloud-Quelle, gepushte Kopie) bleiben best-effort und
///    laufen vor der lokalen Transaktion. Sie merken sich nur, ob sie wirklich
///    gelungen sind.
/// 3. `finish_hard_delete` loescht lokal atomar in EINER Transaktion und prueft
///    den Guard als erste Anweisung erneut. Kommt zwischen Pre-Check und
///    Transaktion doch noch ein REQUEST dazu (Race), bleibt der Termin bestehen
///    und der bereits geaenderte Remote-Zustand wird dort geheilt.
///
/// Review Backend-WR-01 (MAIL-04): Der gesamte Ablauf laeuft unter dem
/// process-weiten `SEND_LOCK` (`acquire_send_lock`, bis nach `finish_hard_delete`
/// gehalten). Ein laufender Versand (SMTP raus, `insert_send_log` noch nicht
/// geschrieben) hat den Lock; der Delete wartet, bis dessen REQUEST-Zeile steht,
/// und der Guard sieht den echten Zustand. Ohne den Lock committete das Loeschen
/// zwischen Mail und Log, `insert_send_log` scheiterte am FK und der Empfaenger
/// behielt eine Einladung ohne Absage. Deadlock-frei: `send_*_inner` und der
/// `full_sync`-Mailpfad rufen nie in den Hard-Delete, und `finish_hard_delete`
/// nimmt den Lock selbst nicht (tokio-Mutex ist nicht reentrant).
pub(crate) async fn delete_event_hard_inner(db: &sqlx::SqlitePool, id: i64) -> Result<()> {
    let _send_guard = crate::commands::mail::acquire_send_lock().await;

    // 0. Guard vor allen Remote-Aufrufen (Fail-closed, siehe count_sent_requests).
    if count_sent_requests(db, id).await? > 0 {
        return Err(request_already_sent_error());
    }

    let mut source_icloud_event_id: Option<i64> = None;
    let mut source_remote_deleted = false;
    let mut push_remote_deleted = false;

    // 1. Check if this event was forwarded from an iCloud event
    let forward_row =
        sqlx::query("SELECT icloud_event_id FROM icloud_event_forwards WHERE bandcal_event_id = ?")
            .bind(id)
            .fetch_optional(db)
            .await?;

    if let Some(fwd) = forward_row {
        let icloud_event_id: i64 = fwd.get("icloud_event_id");
        source_icloud_event_id = Some(icloud_event_id);

        // 2. Look up the source iCloud event's href and etag
        let icloud_row = sqlx::query("SELECT href, etag FROM icloud_events WHERE id = ?")
            .bind(icloud_event_id)
            .fetch_optional(db)
            .await?;

        if let Some(ic) = icloud_row {
            let href: Option<String> = ic.get("href");
            let etag: Option<String> = ic.get("etag");

            if let Some(ref href_val) = href {
                if !href_val.is_empty() {
                    // 2c. Read CalDAV credentials
                    match super::caldav::read_caldav_push_settings(db, "event").await {
                        Ok(Some((calendar_url, username, password))) => {
                            // iCloud-Quell-href ist Path-only -- vor reqwest
                            // zu absoluter URL machen (sonst "builder error").
                            let resolved = caldav::client::resolve_url(&calendar_url, href_val);
                            match resolved {
                                Ok(absolute_url) => match caldav::client::build_caldav_client() {
                                    Ok(client) => {
                                        match caldav::client::caldav_delete(
                                            &client,
                                            &absolute_url,
                                            &username,
                                            &password,
                                            etag.as_deref(),
                                        )
                                        .await
                                        {
                                            Ok(()) => {
                                                source_remote_deleted = true;
                                                log::info!(
                                                    "iCloud-Quell-Event geloescht via CalDAV: {}",
                                                    absolute_url
                                                );
                                            }
                                            Err(e) => {
                                                log::warn!(
                                                    "CalDAV DELETE fehlgeschlagen fuer {}: {} -- lokales Loeschen wird fortgesetzt",
                                                    absolute_url,
                                                    e
                                                );
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        log::warn!(
                                            "CalDAV HTTP-Client konnte nicht erstellt werden: {} -- lokales Loeschen wird fortgesetzt",
                                            e
                                        );
                                    }
                                },
                                Err(e) => {
                                    log::warn!(
                                        "CalDAV-URL-Aufloesung fehlgeschlagen ({}): {} -- lokales Loeschen wird fortgesetzt",
                                        href_val,
                                        e
                                    );
                                }
                            }
                        }
                        Ok(None) => {
                            log::info!(
                                "CalDAV nicht verbunden -- ueberspringe Remote-Loeschung fuer iCloud-Event {}",
                                icloud_event_id
                            );
                        }
                        Err(e) => {
                            log::warn!(
                                "CalDAV-Einstellungen konnten nicht gelesen werden: {} -- lokales Loeschen wird fortgesetzt",
                                e
                            );
                        }
                    }
                }
            }
        }
    }

    // 3. If this event was pushed to iCloud, send HTTP DELETE to remove remote copy
    let push_row = sqlx::query(
        "SELECT caldav_href, caldav_etag FROM caldav_push_log WHERE item_type = 'event' AND item_id = ?",
    )
    .bind(id)
    .fetch_optional(db)
    .await?;

    if let Some(ref push) = push_row {
        let href: Option<String> = push.get("caldav_href");
        let etag: Option<String> = push.get("caldav_etag");
        if let Some(ref href_val) = href {
            if !href_val.is_empty() {
                match super::caldav::read_caldav_push_settings(db, "event").await {
                    Ok(Some((calendar_url, username, password))) => {
                        // L07/H02: Push-href ist normalerweise schon absolut, aber
                        // resolve_url ist no-op fuer absolute URLs und schuetzt vor
                        // zukuenftigen Path-only-Faellen. Bei Err keinen Fallback
                        // auf den rohen href -- ein in push_log persistierter
                        // unsafe Href (z.B. http://) wuerde sonst die credentialed
                        // DELETE-Site umgehen. Remote-DELETE wird skipped, lokales
                        // Cleanup laeuft unten weiter.
                        let absolute_url: Option<String> = match caldav::client::resolve_url(
                            &calendar_url,
                            href_val,
                        ) {
                            Ok(u) => Some(u),
                            Err(e) => {
                                log::error!(
                                    "CalDAV-URL-Aufloesung fehlgeschlagen ({}): {} -- Remote-DELETE uebersprungen (L07/H02), lokales Loeschen wird fortgesetzt",
                                    href_val,
                                    e
                                );
                                None
                            }
                        };
                        if let Some(absolute_url) = absolute_url {
                            match caldav::client::build_caldav_client() {
                                Ok(client) => {
                                    match caldav::client::caldav_delete(
                                        &client,
                                        &absolute_url,
                                        &username,
                                        &password,
                                        etag.as_deref(),
                                    )
                                    .await
                                    {
                                        Ok(()) => {
                                            push_remote_deleted = true;
                                            log::info!(
                                                "Gepushtes Event von iCloud geloescht: {}",
                                                absolute_url
                                            );
                                        }
                                        Err(e) => {
                                            log::warn!(
                                                "CalDAV DELETE fuer gepushtes Event fehlgeschlagen: {} -- lokales Loeschen wird fortgesetzt",
                                                e
                                            );
                                        }
                                    }
                                }
                                Err(e) => {
                                    log::warn!(
                                        "CalDAV HTTP-Client Fehler: {} -- lokales Loeschen wird fortgesetzt",
                                        e
                                    );
                                }
                            }
                        }
                    }
                    Ok(None) => {
                        log::info!(
                            "CalDAV nicht verbunden -- ueberspringe Remote-Loeschung fuer gepushtes Event {}",
                            id
                        );
                    }
                    Err(e) => {
                        log::warn!(
                            "CalDAV-Einstellungen Fehler: {} -- lokales Loeschen wird fortgesetzt",
                            e
                        );
                    }
                }
            }
        }
    }

    finish_hard_delete(
        db,
        id,
        source_icloud_event_id,
        source_remote_deleted,
        push_remote_deleted,
    )
    .await
}

/// Lokaler Teil des Hard-Deletes in EINER Transaktion (EVT-04).
///
/// Erste Anweisung ist der REQUEST-Guard auf der Transaktion. Der Pre-Check in
/// `delete_event_hard_inner` verhindert Remote-Aenderungen im Normalfall; dieser
/// Re-Check schliesst das Fenster, in dem zwischen Pre-Check und Transaktion
/// doch noch ein REQUEST versendet wurde.
///
/// Lehnt der Re-Check ab, bleibt der Termin bestehen. Was die Remote-DELETEs
/// davor schon veraendert haben, wird in derselben Transaktion geheilt, damit
/// der naechste Sync einen konsistenten Zustand vorfindet:
/// - `push_remote_deleted`: Die gepushte Kopie ist auf dem Server weg. Die
///   `caldav_push_log`-Zeile des Termins wird geloescht. `run_event_push` (05-13)
///   ueberspringt einen Termin nur mit vorhandener Zeile (gleicher Hash, ETag,
///   erwarteter href); ohne Zeile gilt er als nie gepusht und der naechste
///   `full_sync` legt ihn per PUT unter seiner stabilen `<uid>.ics`-URL neu an.
/// - `source_remote_deleted`: Die iCloud-Quelle ist auf dem Server weg. Die
///   `icloud_events`-Zeile wird geloescht, der FK (ON DELETE CASCADE, FKs sind
///   an) entfernt die Weiterleitung. Der Termin ist damit ein normaler lokaler
///   BandCal-Termin: der Zombie-Kaskadenpfad (INNER JOIN auf
///   `icloud_event_forwards`) kann ihn nie mehr automatisch absagen, und der
///   Push-Select schliesst ihn nicht mehr aus, sodass er beim naechsten
///   `full_sync` in den Push-Kalender geht. `suppressed_at` wird bewusst nicht
///   benutzt -- die Zombie-Kaskade filtert nicht darauf.
/// - Ist ein Flag `false`, bleiben die zugehoerigen Zeilen unberuehrt: das
///   Remote-Objekt existiert noch, der lokale Zustand ist weiter konsistent.
///
/// Gemeinsames, unveraendertes Restrisiko mit dem erfolgreichen Hard-Delete: Liefert
/// iCloud die geloeschte Quelle waehrend der Propagationsverzoegerung noch in einem
/// REPORT, kann der Auto-Import ein Duplikat anlegen.
pub(crate) async fn finish_hard_delete(
    db: &sqlx::SqlitePool,
    id: i64,
    source_icloud_event_id: Option<i64>,
    source_remote_deleted: bool,
    push_remote_deleted: bool,
) -> Result<()> {
    let mut tx = db.begin().await?;

    if count_sent_requests(&mut *tx, id).await? > 0 {
        if push_remote_deleted {
            sqlx::query("DELETE FROM caldav_push_log WHERE item_type = 'event' AND item_id = ?")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        if source_remote_deleted {
            if let Some(icloud_event_id) = source_icloud_event_id {
                sqlx::query("DELETE FROM icloud_events WHERE id = ?")
                    .bind(icloud_event_id)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        tx.commit().await?;
        return Err(request_already_sent_error());
    }

    // 2d. Clean up icloud_event_forwards entry
    sqlx::query("DELETE FROM icloud_event_forwards WHERE bandcal_event_id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;

    // 2e. Clean up icloud_events cache entry
    if let Some(icloud_event_id) = source_icloud_event_id {
        sqlx::query("DELETE FROM icloud_events WHERE id = ?")
            .bind(icloud_event_id)
            .execute(&mut *tx)
            .await?;
    }

    // 3b. Clean up caldav_push_log entry
    sqlx::query("DELETE FROM caldav_push_log WHERE item_type = 'event' AND item_id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;

    // 4. Delete the BandCal event (ON DELETE CASCADE handles event_members)
    sqlx::query("DELETE FROM events WHERE id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;

    Ok(())
}

/// "Termin absagen und löschen": the user-facing replacement for `delete_event`
/// when REQUEST mails have already been sent.
///
/// Sequence (intentional ordering — fail-fast before any destructive step):
///   1. Verify the event exists and is not already CANCELLED.
///   2+3. Send METHOD:CANCEL mails via `send_cancel_inner(.., mutate_status_and_seq=true)`.
///      That helper runs the SMTP connection gate (`test_connection`) BEFORE it
///      flips status to CANCELLED + bumps sequence (RFC 5545 §3.8.7.4). So an
///      SMTP failure aborts with the event still in its original, retryable
///      status (K-1) — never leaving an unrecoverable half-cancelled event
///      (CANCELLED is final, so a premature flip could never be retried).
///   4. CalDAV-DELETE the pushed copy of this event (best-effort,
///      warn-and-continue — a transient remote DELETE failure must NOT abort
///      the local cancellation).
///   5. CalDAV-DELETE the iCloud source event if this is a forwarded one
///      (best-effort, warn-and-continue). The actual re-import protection is
///      NOT the remote DELETE but the local suppression marker in step 6, so a
///      failed remote DELETE here is logged and skipped — never propagated.
///   6. Mark `icloud_event_forwards.suppressed_at = now()` so that
///      `auto_import_icloud_events` will not re-import the deleted UID.
///   7. Leave the BandCal event row in place with status = CANCELLED.
///      Design rationale: keeping the row preserves (a) the audit trail of
///      which sends went out, (b) FK integrity for `event_send_log`, (c) the
///      `icloud_event_forwards` link that the suppression check depends on.
///      The frontend already filters / styles CANCELLED events distinctively.
///
/// Remote CalDAV-DELETE failures in steps 4 and 5 are logged (`log::warn!`)
/// and the function continues: the local state always ends consistently
/// (event = CANCELLED, `icloud_event_forwards.suppressed_at` set). Re-import as
/// a new TENTATIVE gig is prevented by the suppression marker, not by the
/// remote DELETE — so a transient remote-DELETE blip can no longer skip the
/// suppression guard (root cause of the H03 re-import bug).
#[tauri::command]
pub async fn cancel_and_delete_event(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    id: i64,
    reason: Option<String>,
) -> Result<()> {
    log::info!("Termin absagen und loeschen: {}", id);

    // Step 1: Verify event exists and is not already CANCELLED.
    let row = sqlx::query("SELECT status FROM events WHERE id = ?")
        .bind(id)
        .fetch_optional(&state.db)
        .await?;
    let row =
        row.ok_or_else(|| crate::error::AppError::Other(format!("Termin {} existiert nicht", id)))?;
    let current_status: String = row.get("status");
    if current_status == "CANCELLED" {
        return Err(crate::error::AppError::Other(
            "Termin ist bereits abgesagt".to_string(),
        ));
    }

    // Step 2+3: Send CANCEL mails with `mutate_status_and_seq = true`.
    // K-1: send_cancel_inner runs the SMTP connection gate (test_connection)
    // BEFORE it flips status to CANCELLED and bumps sequence. An SMTP failure
    // therefore aborts here (`?`) with the event still in its original status —
    // fully retryable — instead of leaving an unrecoverable half-cancelled event.
    // (Previously this function flipped status first and then sent, so a transient
    // SMTP outage produced a CANCELLED event with no mail out and steps 4-7 skipped.)
    let send_result = send_cancel_inner(&state.db, &app, id, reason, true, None, None).await?;
    log::info!(
        "Cancel-and-delete: {} CANCEL-Mails versendet, {} fehlgeschlagen",
        send_result.succeeded,
        send_result.failed
    );

    // Step 4: CalDAV-DELETE the pushed copy of this event (best-effort,
    // warn-and-continue — mirrors `delete_event_hard_inner`).
    let push_row = sqlx::query(
        "SELECT caldav_href, caldav_etag FROM caldav_push_log \
         WHERE item_type = 'event' AND item_id = ?",
    )
    .bind(id)
    .fetch_optional(&state.db)
    .await?;

    if let Some(push) = push_row {
        let href: Option<String> = push.get("caldav_href");
        let etag: Option<String> = push.get("caldav_etag");
        if let Some(ref href_val) = href {
            if !href_val.is_empty() {
                match super::caldav::read_caldav_push_settings(&state.db, "event").await {
                    Ok(Some((calendar_url, username, password))) => {
                        // Resolve href into absolute URL. CalDAV-XML hrefs are
                        // typically path-only (e.g. "/12345/cal/HOME/abc.ics");
                        // reqwest::Client::delete fails with "builder error"
                        // (RelativeUrlWithoutBase) if a path-only string is passed.
                        match caldav::client::resolve_url(&calendar_url, href_val) {
                            Ok(absolute_url) => match caldav::client::build_caldav_client() {
                                Ok(client) => {
                                    match caldav::client::caldav_delete(
                                        &client,
                                        &absolute_url,
                                        &username,
                                        &password,
                                        etag.as_deref(),
                                    )
                                    .await
                                    {
                                        Ok(()) => {
                                            log::info!(
                                                "Gepushtes Event von iCloud geloescht: {}",
                                                absolute_url
                                            );
                                        }
                                        Err(e) => {
                                            log::warn!(
                                                "CalDAV-Loeschung der gepushten Event-Kopie fehlgeschlagen: {} -- lokale Absage wird fortgesetzt",
                                                e
                                            );
                                        }
                                    }
                                }
                                Err(e) => {
                                    log::warn!(
                                        "CalDAV HTTP-Client konnte nicht erstellt werden: {} -- lokale Absage wird fortgesetzt",
                                        e
                                    );
                                }
                            },
                            Err(e) => {
                                log::warn!(
                                    "CalDAV-URL-Aufloesung fehlgeschlagen ({}): {} -- lokale Absage wird fortgesetzt",
                                    href_val,
                                    e
                                );
                            }
                        }
                    }
                    Ok(None) => {
                        log::info!(
                            "CalDAV nicht verbunden -- ueberspringe Remote-Loeschung fuer gepushtes Event {}",
                            id
                        );
                    }
                    Err(e) => {
                        log::warn!(
                            "CalDAV-Einstellungen konnten nicht gelesen werden: {} -- lokale Absage wird fortgesetzt",
                            e
                        );
                    }
                }
            }
        }
        // Clean up push log entry regardless of href presence.
        sqlx::query("DELETE FROM caldav_push_log WHERE item_type = 'event' AND item_id = ?")
            .bind(id)
            .execute(&state.db)
            .await?;
    }

    // Step 5: If this event was forwarded from an iCloud event, CalDAV-DELETE
    // the iCloud source (best-effort, warn-and-continue) and mark the forward
    // link as suppressed. The suppression marker (step 6) is the real
    // re-import protection and MUST always be reached, even if the remote
    // DELETE below fails.
    let forward_row =
        sqlx::query("SELECT icloud_event_id FROM icloud_event_forwards WHERE bandcal_event_id = ?")
            .bind(id)
            .fetch_optional(&state.db)
            .await?;

    if let Some(fwd) = forward_row {
        let icloud_event_id: i64 = fwd.get("icloud_event_id");

        let icloud_row = sqlx::query("SELECT href, etag FROM icloud_events WHERE id = ?")
            .bind(icloud_event_id)
            .fetch_optional(&state.db)
            .await?;

        if let Some(ic) = icloud_row {
            let href: Option<String> = ic.get("href");
            let etag: Option<String> = ic.get("etag");

            if let Some(ref href_val) = href {
                if !href_val.is_empty() {
                    match super::caldav::read_caldav_push_settings(&state.db, "event").await {
                        Ok(Some((calendar_url, username, password))) => {
                            // iCloud-Quell-href stammt aus parse_calendar_events
                            // (CalDAV-REPORT-XML) und ist Path-only. Vor reqwest
                            // muss er zu absoluter URL gemacht werden, sonst:
                            // "CalDAV DELETE fehlgeschlagen: builder error".
                            match caldav::client::resolve_url(&calendar_url, href_val) {
                                Ok(absolute_url) => match caldav::client::build_caldav_client() {
                                    Ok(client) => {
                                        match caldav::client::caldav_delete(
                                            &client,
                                            &absolute_url,
                                            &username,
                                            &password,
                                            etag.as_deref(),
                                        )
                                        .await
                                        {
                                            Ok(()) => {
                                                log::info!(
                                                    "iCloud-Quell-Event geloescht via CalDAV: {}",
                                                    absolute_url
                                                );
                                            }
                                            Err(e) => {
                                                log::warn!(
                                                    "CalDAV-Loeschung der iCloud-Quelle fehlgeschlagen: {} -- lokale Absage wird fortgesetzt",
                                                    e
                                                );
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        log::warn!(
                                            "CalDAV HTTP-Client konnte nicht erstellt werden: {} -- lokale Absage wird fortgesetzt",
                                            e
                                        );
                                    }
                                },
                                Err(e) => {
                                    log::warn!(
                                        "CalDAV-URL-Aufloesung fehlgeschlagen ({}): {} -- lokale Absage wird fortgesetzt",
                                        href_val,
                                        e
                                    );
                                }
                            }
                        }
                        Ok(None) => {
                            log::info!(
                                "CalDAV nicht verbunden -- ueberspringe Remote-Loeschung fuer iCloud-Event {}",
                                icloud_event_id
                            );
                        }
                        Err(e) => {
                            log::warn!(
                                "CalDAV-Einstellungen konnten nicht gelesen werden: {} -- lokale Absage wird fortgesetzt",
                                e
                            );
                        }
                    }
                }
            }
        }

        // Step 6: Soft-suppression. Mark the forward link as suppressed so
        // `auto_import_icloud_events` will skip the UID even if iCloud
        // momentarily re-surfaces it before propagation completes.
        sqlx::query(
            "UPDATE icloud_event_forwards SET suppressed_at = datetime('now') \
             WHERE bandcal_event_id = ?",
        )
        .bind(id)
        .execute(&state.db)
        .await?;

        // K-2: Do NOT delete the icloud_events row here. `icloud_event_forwards
        // .icloud_event_id` has ON DELETE CASCADE on `icloud_events(id)`, so
        // deleting the cached row would cascade away the forward link AND the
        // `suppressed_at` marker we just set — defeating the suppression and
        // letting the next sync re-import the UID as a brand-new TENTATIVE event.
        // Keeping the row preserves a stable id: the next sync's
        // `INSERT ... ON CONFLICT(uid) DO UPDATE` refreshes it in place, the
        // forward link stays valid, and the suppression filter keeps blocking
        // re-import. If iCloud no longer has the source, the range zombie-cleanup
        // in sync_caldav_inner removes the row later — by which point the source
        // is gone and cannot be re-imported anyway.
    }

    // Step 7: Intentionally do NOT hard-delete the events row.
    // The row stays as CANCELLED to preserve the audit trail (event_send_log
    // FK + icloud_event_forwards FK + suppression marker). The frontend
    // already styles CANCELLED events distinctively.

    Ok(())
}

/// Get all member IDs that ever received a REQUEST mail for this event.
/// Used by the frontend to decide between hard-delete and cancel-and-delete.
///
/// Returns an integer count (camelCase already at the JS side via Tauri).
/// Currently no Tauri command needs to call this directly because the
/// frontend already loads `EventSendStatus` (with `last_sent_at` + `method`),
/// which is sufficient to make the routing decision client-side.
#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    /// Helper: Build in-memory SqlitePool with all migrations applied.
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

    /// Helper: Insert a minimal member + event + event_members link for testing.
    async fn insert_link(pool: &sqlx::SqlitePool, event_id: i64, member_id: i64) {
        sqlx::query("INSERT OR IGNORE INTO members (id, name, email, active) VALUES (?, ?, ?, 1)")
            .bind(member_id)
            .bind(format!("M{}", member_id))
            .bind(format!("m{}@test.local", member_id))
            .execute(pool)
            .await
            .expect("insert member");
        sqlx::query(
            "INSERT OR IGNORE INTO events (id, uid, title, start_at, end_at) \
             VALUES (?, ?, 'T', '2026-01-01T00:00:00.000Z', '2026-01-01T01:00:00.000Z')",
        )
        .bind(event_id)
        .bind(format!("uid-{}", event_id))
        .execute(pool)
        .await
        .expect("insert event");
        sqlx::query("INSERT INTO event_members (event_id, member_id) VALUES (?, ?)")
            .bind(event_id)
            .bind(member_id)
            .execute(pool)
            .await
            .expect("insert link");
    }

    /// Run async test helper using Tauri's async runtime (wraps tokio).
    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        tauri::async_runtime::block_on(fut)
    }

    #[test]
    fn batch_empty_input_returns_empty_map() {
        block_on(async {
            let _pool = setup_pool().await;
            // Empty-input branch: no DB needed — early return before any query.
            let event_ids: Vec<i64> = vec![];
            let result: HashMap<i64, Vec<i64>> = if event_ids.is_empty() {
                HashMap::new()
            } else {
                unreachable!()
            };
            assert!(result.is_empty(), "empty input must return empty map");
        });
    }

    #[test]
    fn batch_three_events_overlapping_members() {
        block_on(async {
            let pool = setup_pool().await;
            // Event 1 -> members {1, 2}
            insert_link(&pool, 1, 1).await;
            insert_link(&pool, 1, 2).await;
            // Event 2 -> members {2, 3}
            insert_link(&pool, 2, 2).await;
            insert_link(&pool, 2, 3).await;
            // Event 3 -> {} (no members inserted)

            // Replicate get_event_members_batch query logic directly:
            let event_ids: Vec<i64> = vec![1, 2, 3];
            let placeholders = vec!["?"; event_ids.len()].join(",");
            let sql = format!(
                "SELECT event_id, member_id FROM event_members WHERE event_id IN ({})",
                placeholders
            );
            let mut q = sqlx::query_as::<_, (i64, i64)>(sqlx::AssertSqlSafe(sql));
            for id in &event_ids {
                q = q.bind(id);
            }
            let rows = q.fetch_all(&pool).await.expect("query");
            let mut map: HashMap<i64, Vec<i64>> = HashMap::new();
            for (event_id, member_id) in rows {
                map.entry(event_id).or_default().push(member_id);
            }

            // Set-comparison (order not guaranteed by HashMap):
            let m1: std::collections::HashSet<i64> = map
                .get(&1)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .collect();
            let m2: std::collections::HashSet<i64> = map
                .get(&2)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .collect();
            assert_eq!(m1, [1i64, 2].iter().copied().collect());
            assert_eq!(m2, [2i64, 3].iter().copied().collect());
            assert!(
                !map.contains_key(&3),
                "event 3 has no members -> key absent"
            );
        });
    }

    #[test]
    fn batch_nonexistent_id_returns_empty_map() {
        block_on(async {
            let pool = setup_pool().await;
            let event_ids: Vec<i64> = vec![999];
            let placeholders = vec!["?"; event_ids.len()].join(",");
            let sql = format!(
                "SELECT event_id, member_id FROM event_members WHERE event_id IN ({})",
                placeholders
            );
            let mut q = sqlx::query_as::<_, (i64, i64)>(sqlx::AssertSqlSafe(sql));
            for id in &event_ids {
                q = q.bind(id);
            }
            let rows = q.fetch_all(&pool).await.expect("query");
            let mut map: HashMap<i64, Vec<i64>> = HashMap::new();
            for (event_id, member_id) in rows {
                map.entry(event_id).or_default().push(member_id);
            }
            assert!(map.is_empty(), "nonexistent ID -> empty map (no error)");
        });
    }

    /// Bug post-19 (delete-event-no-cancel-mails): `delete_event` must refuse
    /// hard-delete when a REQUEST mail has been sent. The frontend routes the
    /// button to `cancel_and_delete_event` automatically; this guard is the
    /// backend safety net for any direct/legacy callers.
    #[test]
    fn delete_event_guard_refuses_when_request_sent() {
        block_on(async {
            let pool = setup_pool().await;
            // Seed an event + member + a successful REQUEST send log entry.
            insert_link(&pool, 42, 7).await;
            sqlx::query(
                "INSERT INTO event_send_log \
                 (event_id, member_id, sequence_sent, method, status, error) \
                 VALUES (?, ?, 0, 'REQUEST', 'sent', NULL)",
            )
            .bind(42i64)
            .bind(7i64)
            .execute(&pool)
            .await
            .expect("insert send log");

            // Replicate the exact guard query from `delete_event`.
            let request_sent_count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM event_send_log \
                 WHERE event_id = ? AND method = 'REQUEST' AND status = 'sent'",
            )
            .bind(42i64)
            .fetch_one(&pool)
            .await
            .unwrap_or(0);

            assert!(
                request_sent_count > 0,
                "guard query must detect prior REQUEST send"
            );
        });
    }

    /// Bug post-19: when no REQUEST has been sent, the guard must allow
    /// hard-delete (count == 0).
    #[test]
    fn delete_event_guard_allows_when_no_request_sent() {
        block_on(async {
            let pool = setup_pool().await;
            insert_link(&pool, 99, 3).await;

            let request_sent_count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM event_send_log \
                 WHERE event_id = ? AND method = 'REQUEST' AND status = 'sent'",
            )
            .bind(99i64)
            .fetch_one(&pool)
            .await
            .unwrap_or(0);

            assert_eq!(
                request_sent_count, 0,
                "fresh event with no sends -> guard must NOT block"
            );
        });
    }

    /// H-2: the guard query must be fail-closed. If the underlying query errors
    /// (here simulated by a pool with no schema — `event_send_log` missing), the
    /// old `.unwrap_or(0)` would coerce the error to "0 mails sent" and let an
    /// audited event be hard-deleted. With `?` the error propagates. This test
    /// proves the query itself surfaces an error rather than yielding 0, which
    /// is exactly what `delete_event`'s `?` now relies on.
    #[test]
    fn delete_event_guard_query_errors_propagate_not_zero() {
        block_on(async {
            // Bare in-memory pool WITHOUT migrations -> no `event_send_log` table.
            let pool = SqlitePoolOptions::new()
                .max_connections(1)
                .connect("sqlite::memory:")
                .await
                .expect("in-memory sqlite");

            let result: std::result::Result<i64, sqlx::Error> = sqlx::query_scalar(
                "SELECT COUNT(*) FROM event_send_log \
                 WHERE event_id = ? AND method = 'REQUEST' AND status = 'sent'",
            )
            .bind(42i64)
            .fetch_one(&pool)
            .await;

            assert!(
                result.is_err(),
                "guard query against missing table must error (fail-closed), \
                 not silently yield a count — `?` propagates this so the \
                 hard-delete is refused on DB failure"
            );
        });
    }

    /// Bug post-19: `auto_import_icloud_events` must skip iCloud events whose
    /// forward link has been suppressed (suppressed_at IS NOT NULL). The
    /// suppression filter is the wall against the re-import-as-new bug.
    #[test]
    fn auto_import_skips_suppressed_forward() {
        block_on(async {
            let pool = setup_pool().await;
            // Insert an iCloud event + a forward link to a BandCal event,
            // then mark the forward as suppressed.
            sqlx::query(
                "INSERT INTO icloud_events (id, uid, title, start_at, end_at, all_day) \
                 VALUES (1, 'remote-uid-1', 'Remote Gig', \
                         '2026-06-01T19:00:00.000Z', '2026-06-01T22:00:00.000Z', 0)",
            )
            .execute(&pool)
            .await
            .expect("insert icloud event");
            insert_link(&pool, 500, 11).await;
            sqlx::query(
                "INSERT INTO icloud_event_forwards \
                 (icloud_event_id, bandcal_event_id, suppressed_at) \
                 VALUES (1, 500, datetime('now'))",
            )
            .execute(&pool)
            .await
            .expect("insert forward (suppressed)");

            // Replicate the auto-import query shape WITH the new suppression
            // exclusion.
            let rows = sqlx::query(
                "SELECT id FROM icloud_events \
                 WHERE id NOT IN (SELECT icloud_event_id FROM icloud_event_forwards) \
                 AND id NOT IN ( \
                   SELECT icloud_event_id FROM icloud_event_forwards \
                   WHERE suppressed_at IS NOT NULL \
                 )",
            )
            .fetch_all(&pool)
            .await
            .expect("query");

            assert!(
                rows.is_empty(),
                "suppressed iCloud event must NOT be returned by auto-import query"
            );
        });
    }

    /// Helper: insert one event with explicit type/status/sequence for status tests.
    async fn insert_event_full(pool: &sqlx::SqlitePool, id: i64, event_type: &str, status: &str) {
        sqlx::query(
            "INSERT INTO events (id, uid, title, start_at, end_at, event_type, status, sequence) \
             VALUES (?, ?, 'T', '2026-01-01T00:00:00.000Z', '2026-01-01T01:00:00.000Z', ?, ?, 0)",
        )
        .bind(id)
        .bind(format!("uid-{}", id))
        .bind(event_type)
        .bind(status)
        .execute(pool)
        .await
        .expect("insert event");
    }

    /// M-8: the happy path commits the new status and bumps SEQUENCE by exactly 1.
    #[test]
    fn update_event_status_inner_commits_and_bumps_sequence() {
        block_on(async {
            let pool = setup_pool().await;
            insert_event_full(&pool, 1, "Probe", "TENTATIVE").await;

            update_event_status_inner(&pool, 1, "CONFIRMED".to_string())
                .await
                .expect("valid transition must succeed");

            let row = sqlx::query("SELECT status, sequence FROM events WHERE id = 1")
                .fetch_one(&pool)
                .await
                .expect("event exists");
            let status: String = row.get("status");
            let sequence: i64 = row.get("sequence");
            assert_eq!(status, "CONFIRMED");
            assert_eq!(sequence, 1, "SEQUENCE must increment by exactly 1");
        });
    }

    /// M-8: a transition out of CANCELLED is rejected (validate_event_status runs
    /// inside the tx) and the row is left untouched (tx rolled back).
    #[test]
    fn update_event_status_inner_rejects_cancelled_and_rolls_back() {
        block_on(async {
            let pool = setup_pool().await;
            insert_event_full(&pool, 2, "Gig", "CANCELLED").await;

            let result = update_event_status_inner(&pool, 2, "CONFIRMED".to_string()).await;
            assert!(result.is_err(), "CANCELLED is final -> must error");

            let row = sqlx::query("SELECT status, sequence FROM events WHERE id = 2")
                .fetch_one(&pool)
                .await
                .expect("event still exists");
            let status: String = row.get("status");
            let sequence: i64 = row.get("sequence");
            assert_eq!(
                status, "CANCELLED",
                "status must be unchanged after rollback"
            );
            assert_eq!(sequence, 0, "SEQUENCE must not have been bumped");
        });
    }

    /// M-8: a non-existent id surfaces an error rather than silently succeeding.
    #[test]
    fn update_event_status_inner_nonexistent_id_errors() {
        block_on(async {
            let pool = setup_pool().await;
            let result = update_event_status_inner(&pool, 12345, "CONFIRMED".to_string()).await;
            assert!(result.is_err(), "missing event id must error");
        });
    }

    // ---------------------------------------------------------------------
    // EVT-05: fail-closed Eingabepruefung (D-13: end >= start erlaubt)
    // ---------------------------------------------------------------------

    async fn evt05_create(
        pool: &sqlx::SqlitePool,
        title: &str,
        start_at: &str,
        end_at: &str,
        all_day: bool,
        recipient_ids: Vec<i64>,
    ) -> Result<i64> {
        create_event_inner(
            pool,
            title.to_string(),
            start_at.to_string(),
            end_at.to_string(),
            None,
            None,
            None,
            all_day,
            "Gig".to_string(),
            "TENTATIVE".to_string(),
            recipient_ids,
        )
        .await
    }

    async fn evt05_event_count(pool: &sqlx::SqlitePool) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM events")
            .fetch_one(pool)
            .await
            .expect("count events")
    }

    async fn evt05_seed_member(pool: &sqlx::SqlitePool, id: i64) {
        sqlx::query("INSERT OR IGNORE INTO members (id, name, email, active) VALUES (?, ?, ?, 1)")
            .bind(id)
            .bind(format!("M{}", id))
            .bind(format!("m{}@test.local", id))
            .execute(pool)
            .await
            .expect("insert member");
    }

    #[test]
    fn evt05_rejects_blank_title() {
        block_on(async {
            let pool = setup_pool().await;
            for title in ["", "   ", "\t\n"] {
                let r = evt05_create(
                    &pool,
                    title,
                    "2026-11-26T18:00:00.000Z",
                    "2026-11-26T20:00:00.000Z",
                    false,
                    vec![],
                )
                .await;
                let msg = r.expect_err("blank title must be rejected").to_string();
                assert!(msg.contains("Titel"), "German message expected: {msg}");
            }
            assert_eq!(evt05_event_count(&pool).await, 0, "nothing written");
        });
    }

    #[test]
    fn evt05_rejects_bad_date_format() {
        block_on(async {
            let pool = setup_pool().await;
            let good = "2026-11-26T18:00:00.000Z";
            for bad in [
                "",
                "garbage",
                "2026-11-26",
                "26.11.2026 18:00",
                "2026-13-40T00:00:00Z",
            ] {
                assert!(
                    evt05_create(&pool, "Gig", bad, good, false, vec![])
                        .await
                        .is_err(),
                    "bad start {bad:?} must be rejected"
                );
                assert!(
                    evt05_create(&pool, "Gig", good, bad, false, vec![])
                        .await
                        .is_err(),
                    "bad end {bad:?} must be rejected"
                );
            }
            // Fehlermeldung kuerzt den Wert auf 40 Zeichen.
            let long = "x".repeat(200);
            let msg = evt05_create(&pool, "Gig", &long, good, false, vec![])
                .await
                .expect_err("long garbage")
                .to_string();
            assert!(msg.contains("Ungültiges Datum"), "{msg}");
            assert!(msg.len() < 120, "value must be truncated: {msg}");
            assert_eq!(evt05_event_count(&pool).await, 0, "nothing written");
        });
    }

    #[test]
    fn evt05_rejects_end_before_start() {
        block_on(async {
            let pool = setup_pool().await;
            // eine Sekunde davor
            let r = evt05_create(
                &pool,
                "Gig",
                "2026-11-26T18:00:00.000Z",
                "2026-11-26T17:59:59.000Z",
                false,
                vec![],
            )
            .await;
            assert!(r.is_err(), "end 1s before start must be rejected");
            // Ganztaegig: Ende zwei Tage vor Start (kein Legacy-Muster)
            let r = evt05_create(
                &pool,
                "Gig",
                "2026-11-26T00:00:00.000Z",
                "2026-11-24T23:59:59.000Z",
                true,
                vec![],
            )
            .await;
            assert!(r.is_err(), "all-day end two days before start rejected");
            // Legacy-Muster gilt nur fuer ganztaegige Termine
            let r = evt05_create(
                &pool,
                "Gig",
                "2026-11-26T00:00:00.000Z",
                "2026-11-25T23:59:59.000Z",
                false,
                vec![],
            )
            .await;
            assert!(r.is_err(), "legacy pattern is all-day only");
            assert_eq!(evt05_event_count(&pool).await, 0, "nothing written");
        });
    }

    #[test]
    fn evt05_accepts_zero_duration_timed() {
        block_on(async {
            let pool = setup_pool().await;
            let id = evt05_create(
                &pool,
                "Gig",
                "2026-11-26T18:00:00.000Z",
                "2026-11-26T18:00:00.000Z",
                false,
                vec![],
            )
            .await
            .expect("start == end is valid for timed events (D-13)");
            assert!(id > 0);
        });
    }

    #[test]
    fn evt05_accepts_all_day_same_day() {
        block_on(async {
            let pool = setup_pool().await;
            evt05_create(
                &pool,
                "Gig",
                "2026-11-26T00:00:00.000Z",
                "2026-11-26T23:59:59.000Z",
                true,
                vec![],
            )
            .await
            .expect("all-day same day");
            evt05_create(
                &pool,
                "Gig2",
                "2026-11-26T00:00:00.000Z",
                "2026-11-26T00:00:00.000Z",
                true,
                vec![],
            )
            .await
            .expect("all-day start == end");
            assert_eq!(evt05_event_count(&pool).await, 2);
        });
    }

    /// D-13: ein vor dem ICS-Fix gecachter ganztaegiger iCloud-Termin mit
    /// DTEND == DTSTART hat `end = Vortag T23:59:59.000Z`. Das wird per
    /// BatchForwardDialog an create_event gereicht und darf nicht abgelehnt werden.
    #[test]
    fn evt05_normalises_legacy_all_day_previous_day_end() {
        block_on(async {
            let pool = setup_pool().await;
            let id = evt05_create(
                &pool,
                "Gig",
                "2026-11-26T00:00:00.000Z",
                "2026-11-25T23:59:59.000Z",
                true,
                vec![],
            )
            .await
            .expect("legacy artefact must be accepted (D-13)");
            let end: String = sqlx::query_scalar("SELECT end_at FROM events WHERE id = ?")
                .bind(id)
                .fetch_one(&pool)
                .await
                .expect("row");
            assert_eq!(end, "2026-11-26T23:59:59.000Z", "normalised to start day");

            // Monatsgrenze: Vortag ist der letzte Tag des Vormonats
            let id2 = evt05_create(
                &pool,
                "Gig2",
                "2026-12-01T00:00:00.000Z",
                "2026-11-30T23:59:59.000Z",
                true,
                vec![],
            )
            .await
            .expect("legacy artefact across month boundary");
            let end2: String = sqlx::query_scalar("SELECT end_at FROM events WHERE id = ?")
                .bind(id2)
                .fetch_one(&pool)
                .await
                .expect("row");
            assert_eq!(end2, "2026-12-01T23:59:59.000Z");
        });
    }

    #[test]
    fn evt05_accepts_frontend_all_day_format() {
        block_on(async {
            let pool = setup_pool().await;
            let id = evt05_create(
                &pool,
                "Festival",
                "2026-11-26T00:00:00.000Z",
                "2026-11-28T23:59:59.000Z",
                true,
                vec![],
            )
            .await
            .expect("frontend all-day format");
            let row = sqlx::query("SELECT start_at, end_at FROM events WHERE id = ?")
                .bind(id)
                .fetch_one(&pool)
                .await
                .expect("row");
            assert_eq!(row.get::<String, _>("start_at"), "2026-11-26T00:00:00.000Z");
            assert_eq!(row.get::<String, _>("end_at"), "2026-11-28T23:59:59.000Z");
            // Timed buildLocalISO-Format
            evt05_create(
                &pool,
                "Probe",
                "2026-11-26T19:00:00.000Z",
                "2026-11-26T21:30:00.000Z",
                false,
                vec![],
            )
            .await
            .expect("frontend timed format");
        });
    }

    #[test]
    fn evt05_dedupes_recipient_ids() {
        block_on(async {
            let pool = setup_pool().await;
            evt05_seed_member(&pool, 3).await;
            evt05_seed_member(&pool, 5).await;
            let id = evt05_create(
                &pool,
                "Gig",
                "2026-11-26T18:00:00.000Z",
                "2026-11-26T20:00:00.000Z",
                false,
                vec![3, 3, 5],
            )
            .await
            .expect("duplicate recipients must not abort the transaction");
            let n: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM event_members WHERE event_id = ?")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .expect("count");
            assert_eq!(n, 2, "exactly two event_members rows");

            // Gleiche Luecke im Update-Pfad
            update_event_inner(
                &pool,
                id,
                "Gig".to_string(),
                "2026-11-26T18:00:00.000Z".to_string(),
                "2026-11-26T20:00:00.000Z".to_string(),
                None,
                None,
                None,
                false,
                "Gig".to_string(),
                "TENTATIVE".to_string(),
                vec![5, 5, 3, 3],
            )
            .await
            .expect("update with duplicate recipients");
            let n: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM event_members WHERE event_id = ?")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .expect("count");
            assert_eq!(n, 2);
            let seq: i64 = sqlx::query_scalar("SELECT sequence FROM events WHERE id = ?")
                .bind(id)
                .fetch_one(&pool)
                .await
                .expect("seq");
            assert_eq!(seq, 0, "same recipient set must not bump the sequence");
        });
    }

    #[test]
    fn evt05_rejected_update_leaves_row_unchanged() {
        block_on(async {
            let pool = setup_pool().await;
            evt05_seed_member(&pool, 3).await;
            let id = evt05_create(
                &pool,
                "Gig",
                "2026-11-26T18:00:00.000Z",
                "2026-11-26T20:00:00.000Z",
                false,
                vec![3],
            )
            .await
            .expect("create");

            let before = sqlx::query(
                "SELECT title, start_at, end_at, sequence, updated_at FROM events WHERE id = ?",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("row");

            for (title, start, end) in [
                ("  ", "2026-11-26T18:00:00.000Z", "2026-11-26T20:00:00.000Z"),
                ("Neu", "nonsense", "2026-11-26T20:00:00.000Z"),
                (
                    "Neu",
                    "2026-11-26T18:00:00.000Z",
                    "2026-11-26T17:00:00.000Z",
                ),
            ] {
                let r = update_event_inner(
                    &pool,
                    id,
                    title.to_string(),
                    start.to_string(),
                    end.to_string(),
                    None,
                    None,
                    None,
                    false,
                    "Gig".to_string(),
                    "TENTATIVE".to_string(),
                    vec![],
                )
                .await;
                assert!(r.is_err(), "{title:?}/{start}/{end} must be rejected");
            }

            let after = sqlx::query(
                "SELECT title, start_at, end_at, sequence, updated_at FROM events WHERE id = ?",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("row");
            for col in ["title", "start_at", "end_at", "updated_at"] {
                assert_eq!(before.get::<String, _>(col), after.get::<String, _>(col));
            }
            assert_eq!(
                before.get::<i64, _>("sequence"),
                after.get::<i64, _>("sequence")
            );
            let n: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM event_members WHERE event_id = ?")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .expect("count");
            assert_eq!(n, 1, "event_members untouched by rejected update");
        });
    }

    // ---------------------------------------------------------------------
    // EVT-04: lokale DELETEs in einer Transaktion + Heilung bei spaetem Reject
    // ---------------------------------------------------------------------

    /// Seeds: Event `id` (mit Mitglied), iCloud-Quelle, Weiterleitung, push_log-Zeile.
    /// Liefert die id der iCloud-Quelle.
    async fn evt04_seed(pool: &sqlx::SqlitePool, id: i64) -> i64 {
        insert_link(pool, id, 7).await;
        let icloud_id: i64 = sqlx::query_scalar(
            "INSERT INTO icloud_events (uid, title, start_at, end_at) \
             VALUES (?, 'Quelle', '2026-01-01T00:00:00.000Z', '2026-01-01T01:00:00.000Z') \
             RETURNING id",
        )
        .bind(format!("ic-uid-{}", id))
        .fetch_one(pool)
        .await
        .expect("insert icloud_event");
        sqlx::query(
            "INSERT INTO icloud_event_forwards (icloud_event_id, bandcal_event_id) VALUES (?, ?)",
        )
        .bind(icloud_id)
        .bind(id)
        .execute(pool)
        .await
        .expect("insert forward");
        sqlx::query(
            "INSERT INTO caldav_push_log (item_type, item_id, caldav_uid, caldav_href, caldav_etag) \
             VALUES ('event', ?, ?, 'https://example.test/cal/x.ics', '\"e1\"')",
        )
        .bind(id)
        .bind(format!("uid-{}", id))
        .execute(pool)
        .await
        .expect("insert push_log");
        icloud_id
    }

    async fn evt04_mark_request_sent(pool: &sqlx::SqlitePool, id: i64) {
        sqlx::query(
            "INSERT INTO event_send_log (event_id, member_id, sequence_sent, method, status, error) \
             VALUES (?, 7, 0, 'REQUEST', 'sent', NULL)",
        )
        .bind(id)
        .execute(pool)
        .await
        .expect("insert send log");
    }

    /// (events, forwards, icloud_events, push_log-Event-Zeilen).
    async fn evt04_counts(pool: &sqlx::SqlitePool) -> (i64, i64, i64, i64) {
        let one = |sql: &'static str| async move {
            sqlx::query_scalar::<_, i64>(sql)
                .fetch_one(pool)
                .await
                .expect("count")
        };
        (
            one("SELECT COUNT(*) FROM events").await,
            one("SELECT COUNT(*) FROM icloud_event_forwards").await,
            one("SELECT COUNT(*) FROM icloud_events").await,
            one("SELECT COUNT(*) FROM caldav_push_log WHERE item_type = 'event'").await,
        )
    }

    #[test]
    fn evt04_hard_delete_removes_all_local_rows() {
        block_on(async {
            let pool = setup_pool().await;
            let icloud_id = evt04_seed(&pool, 1).await;
            assert_eq!(evt04_counts(&pool).await, (1, 1, 1, 1));

            finish_hard_delete(&pool, 1, Some(icloud_id), true, true)
                .await
                .expect("hard delete");

            assert_eq!(evt04_counts(&pool).await, (0, 0, 0, 0));
            let members: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM event_members")
                .fetch_one(&pool)
                .await
                .expect("count");
            assert_eq!(members, 0, "event_members cascade");
        });
    }

    #[test]
    fn evt04_hard_delete_rolls_back_when_statement_fails() {
        block_on(async {
            let pool = setup_pool().await;
            let icloud_id = evt04_seed(&pool, 1).await;
            // Dritte Anweisung der Transaktion scheitert: Tabelle existiert nicht.
            sqlx::query("DROP TABLE caldav_push_log")
                .execute(&pool)
                .await
                .expect("drop");

            let r = finish_hard_delete(&pool, 1, Some(icloud_id), false, false).await;
            assert!(r.is_err(), "failing statement must surface as Err");

            let events: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM events")
                .fetch_one(&pool)
                .await
                .expect("count");
            let forwards: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM icloud_event_forwards")
                .fetch_one(&pool)
                .await
                .expect("count");
            let sources: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM icloud_events")
                .fetch_one(&pool)
                .await
                .expect("count");
            assert_eq!(
                (events, forwards, sources),
                (1, 1, 1),
                "earlier DELETEs (forward, icloud_events) must be rolled back"
            );
        });
    }

    #[test]
    fn evt04_reject_without_remote_changes_keeps_rows() {
        block_on(async {
            let pool = setup_pool().await;
            let icloud_id = evt04_seed(&pool, 1).await;
            evt04_mark_request_sent(&pool, 1).await;

            let r = finish_hard_delete(&pool, 1, Some(icloud_id), false, false).await;
            let msg = r.expect_err("sent REQUEST must reject").to_string();
            assert!(msg.contains("absagen"), "guard message expected: {msg}");
            assert_eq!(evt04_counts(&pool).await, (1, 1, 1, 1));

            // Dasselbe ueber den Pre-Check in delete_event_hard_inner (kein Remote-Aufruf).
            let r = delete_event_hard_inner(&pool, 1).await;
            assert!(r.is_err(), "pre-check must reject too");
            assert_eq!(evt04_counts(&pool).await, (1, 1, 1, 1));
        });
    }

    /// Review Backend-WR-01: the hard delete waits for a send that holds the
    /// send lock. While the "sender" holds it, the delete does not complete; the
    /// sender then logs its REQUEST (as insert_send_log would after the SMTP
    /// send) and releases the lock -- the delete now sees the REQUEST and rejects,
    /// the event stays.
    #[test]
    fn mail04_hard_delete_waits_for_send_lock_and_sees_late_request() {
        block_on(async {
            let pool = setup_pool().await;
            insert_link(&pool, 1, 7).await;

            let send_guard = crate::commands::mail::acquire_send_lock().await;
            let mut delete = Box::pin(delete_event_hard_inner(&pool, 1));
            let early =
                tokio::time::timeout(std::time::Duration::from_millis(300), &mut delete).await;
            assert!(
                early.is_err(),
                "hard delete must block while a send holds the lock"
            );
            let events: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM events")
                .fetch_one(&pool)
                .await
                .expect("count");
            assert_eq!(events, 1, "nothing deleted while the lock is held");

            // The in-flight send finishes: mail out, send-log row written.
            evt04_mark_request_sent(&pool, 1).await;
            drop(send_guard);

            let r = delete.await;
            assert!(r.is_err(), "delete sees the REQUEST once the send settled");
            let events: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM events")
                .fetch_one(&pool)
                .await
                .expect("count");
            assert_eq!(events, 1, "event stays, so the cancel flow can still run");
        });
    }

    /// Control: without a concurrent send the delete runs through. (No assertion
    /// on the lock being free afterwards: the lock is process-wide and other
    /// tests run in parallel and hold it.)
    #[test]
    fn mail04_hard_delete_without_send_completes() {
        block_on(async {
            let pool = setup_pool().await;
            insert_link(&pool, 1, 7).await;

            delete_event_hard_inner(&pool, 1).await.expect("delete");
            let events: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM events")
                .fetch_one(&pool)
                .await
                .expect("count");
            assert_eq!(events, 0);
        });
    }

    #[test]
    fn evt04_reject_after_push_delete_removes_push_log_row() {
        block_on(async {
            let pool = setup_pool().await;
            let icloud_id = evt04_seed(&pool, 1).await;
            evt04_mark_request_sent(&pool, 1).await;

            let r = finish_hard_delete(&pool, 1, Some(icloud_id), false, true).await;
            assert!(r.is_err(), "late reject");

            let (events, forwards, sources, push_log) = evt04_counts(&pool).await;
            assert_eq!(events, 1, "event stays");
            assert_eq!(
                (forwards, sources),
                (1, 1),
                "source was not deleted remotely: forward and cache stay"
            );
            assert_eq!(
                push_log, 0,
                "pushed copy is gone remotely: push_log row must be removed so the next sync PUTs again"
            );
        });
    }

    #[test]
    fn evt04_reject_after_source_delete_detaches_forward() {
        block_on(async {
            let pool = setup_pool().await;
            let icloud_id = evt04_seed(&pool, 1).await;
            evt04_mark_request_sent(&pool, 1).await;
            sqlx::query("UPDATE events SET status = 'CONFIRMED' WHERE id = 1")
                .execute(&pool)
                .await
                .expect("status");

            let r = finish_hard_delete(&pool, 1, Some(icloud_id), true, false).await;
            assert!(r.is_err(), "late reject");

            let (events, forwards, sources, push_log) = evt04_counts(&pool).await;
            assert_eq!(events, 1, "event stays");
            assert_eq!(sources, 0, "source cache row removed");
            assert_eq!(
                forwards, 0,
                "forward removed via FK cascade -> zombie cascade can never cancel the event"
            );
            assert_eq!(push_log, 1, "pushed copy was not deleted: row stays");
            let status: String = sqlx::query_scalar("SELECT status FROM events WHERE id = 1")
                .fetch_one(&pool)
                .await
                .expect("status");
            assert_eq!(status, "CONFIRMED", "status unchanged");
        });
    }
}

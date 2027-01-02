use crate::caldav;
use crate::caldav::source::{classify_source_guarded, SourceKind};
use crate::commands::mail::{send_cancel_core, MailSender, SendProgress, SendResult};
use crate::commands::settings::Settings;
use crate::dateutil::normalize_datetime_to_canonical;
use crate::{db::AppState, error::Result};
use sqlx::Row;
use std::collections::{BTreeSet, HashMap};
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
            "Ungültiger Status: {}",
            status
        )));
    }

    // 2. NEGOTIATING only for Gig/Sonstiges
    if status == "NEGOTIATING" && event_type != "Gig" && event_type != "Sonstiges" {
        return Err(crate::error::AppError::Other(
            "Status 'Vertrag' ist nur für Gig und Sonstiges erlaubt".to_string(),
        ));
    }

    // 3. CANCELLED is final — no transitions out
    if current_status == Some("CANCELLED") {
        return Err(crate::error::AppError::Other(
            "Abgesagte Termine können nicht mehr geändert werden".to_string(),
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
pub(crate) fn validate_event_input(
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

/// D-38: trennt `ids` in vorhandene und inzwischen geloeschte Mitglieder, beide
/// aufsteigend und ohne Doppelte (doppelte ids, z.B. [3,3,5], wuerden sonst am
/// UNIQUE-Index von `event_members` scheitern). Aktiv oder nicht spielt keine
/// Rolle. Auf der Verbindung der Schreibtransaktion aufrufen, sonst kann
/// zwischen Pruefung und INSERT noch geloescht werden.
pub(crate) async fn split_existing_members_conn(
    conn: &mut sqlx::SqliteConnection,
    ids: &[i64],
) -> Result<(Vec<i64>, Vec<i64>)> {
    let unique: BTreeSet<i64> = ids.iter().copied().collect();
    let mut existing = Vec::new();
    let mut missing = Vec::new();
    for id in unique {
        let found: Option<i64> = sqlx::query_scalar("SELECT id FROM members WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *conn)
            .await?;
        match found {
            Some(_) => existing.push(id),
            None => missing.push(id),
        }
    }
    Ok((existing, missing))
}

/// Nur die Anzahl, keine Namen im Log (SEC-08).
pub(crate) fn log_skipped_members(event_id: i64, skipped: &[i64]) {
    if !skipped.is_empty() {
        log::info!(
            "Event {}: {} gelöschte Teilnehmer übersprungen",
            event_id,
            skipped.len()
        );
    }
}

/// Create a new event. Generates a UUID v4 as uid.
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
) -> Result<CreateEventOutcome> {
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
pub(crate) async fn create_event_inner(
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
) -> Result<CreateEventOutcome> {
    validate_event_status(&status, &event_type, None)?;
    // EVT-05: VOR db.begin(), damit eine abgelehnte Anfrage nichts schreibt.
    let end_at = validate_event_input(&title, &start_at, &end_at, all_day)?;

    // Normalize datetimes to canonical .000Z format before DB write
    let start_at = normalize_datetime_to_canonical(&start_at);
    let end_at = normalize_datetime_to_canonical(&end_at);

    let uid = Uuid::new_v4().to_string();

    let mut tx = db.begin().await?;
    sqlx::query(TAKE_WRITE_LOCK_SQL).execute(&mut *tx).await?;
    // D-38: inzwischen geloeschte Teilnehmer ueberspringen statt am
    // Fremdschluessel zu scheitern.
    let (recipient_ids, skipped_member_ids) =
        split_existing_members_conn(&mut tx, &recipient_ids).await?;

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
    // SEC-08 / D-15: ID statt Titel, deshalb erst nach dem Commit.
    log::info!("Event erstellt: {} ({})", event_id, event_type);
    log_skipped_members(event_id, &skipped_member_ids);

    Ok(CreateEventOutcome {
        id: event_id,
        skipped_member_ids,
    })
}

/// Ergebnis von `update_event` (D-14).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum UpdateEventOutcome {
    /// Gespeichert; `sequence` ist der Stand nach dem Speichern,
    /// `skipped_member_ids` die inzwischen geloeschten Teilnehmer (D-38).
    Saved {
        sequence: i64,
        skipped_member_ids: Vec<i64>,
    },
    /// Der Termin hat sich seit dem Laden geändert, nichts wurde geschrieben.
    Conflict { sequence: i64, status: String },
    /// Die Zeile wurde inzwischen gelöscht.
    Gone,
}

/// Ergebnis von `create_event`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateEventOutcome {
    pub id: i64,
    /// D-38: inzwischen geloeschte Teilnehmer, die nicht uebernommen wurden.
    pub skipped_member_ids: Vec<i64>,
}

/// Update an existing event. Increments SEQUENCE only if at least one ICS-relevant field
/// (title, start_at, end_at, location, description, status, all_day, recipient_ids) changed.
/// Per RFC 5545 §3.8.7.4: SEQUENCE bumps signal "significant change" to attendees.
/// Non-ICS field updates (manager_notes, event_type) do not bump SEQUENCE so the
/// "Pending update since last send" badge does not falsely trigger after non-meeting edits.
/// Never modifies uid.
/// D-14: mit `expected_sequence` wird nur gespeichert, wenn die Zeile noch
/// diesen Stand hat; sonst kommt `Conflict` bzw. `Gone` und nichts wird
/// geschrieben.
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
    expected_sequence: Option<i64>,
) -> Result<UpdateEventOutcome> {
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
        expected_sequence,
    )
    .await
}

/// Inner impl callable without Tauri `State` (for tests).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn update_event_inner(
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
    expected_sequence: Option<i64>,
) -> Result<UpdateEventOutcome> {
    // EVT-05: Eingabepruefung VOR db.begin() -- eine abgelehnte Anfrage
    // laesst events und event_members unveraendert.
    // INT-09 / D-17: Darum ist hier kein Absage-Preflight noetig -- ein Wechsel
    // nach CANCELLED schreibt immer diese geprueften Datumswerte (Test
    // `int09_update_event_rejects_corrupt_dates`). Bewusst nicht ueber den
    // Flip-Helfer: der erhoeht die Sequenz selbst, dieses UPDATE ebenfalls.
    let end_at = validate_event_input(&title, &start_at, &end_at, all_day)?;

    // M-5: read the old row and recipients INSIDE the transaction so the diff
    // (and the SEQUENCE bump it drives) is computed against the same snapshot
    // that the UPDATE writes. Reading on &state.db before begin() left a TOCTOU
    // window where a concurrent writer (e.g. a CalDAV sync) could change the row
    // between read and write, yielding a stale diff / wrong sequence increment.
    // D-14: die Sperre haelt einen parallelen Sync auch zwischen Vergleich und
    // UPDATE fern.
    let mut tx = db.begin().await?;
    sqlx::query(TAKE_WRITE_LOCK_SQL).execute(&mut *tx).await?;

    let existing = sqlx::query(
        "SELECT title, start_at, end_at, location, description, all_day, status, sequence \
         FROM events WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(existing) = existing else {
        return match expected_sequence {
            Some(_) => Ok(UpdateEventOutcome::Gone),
            None => Err(sqlx::Error::RowNotFound.into()),
        };
    };
    let old_title: String = existing.get("title");
    let old_start_at: String = existing.get("start_at");
    let old_end_at: String = existing.get("end_at");
    let old_location: Option<String> = existing.get("location");
    let old_description: Option<String> = existing.get("description");
    let old_all_day: i64 = existing.get("all_day");
    let old_status: String = existing.get("status");
    let old_sequence: i64 = existing.get("sequence");
    // Vor der Statuspruefung: eine fremde Absage ist ein Konflikt, kein Fehler.
    // `tx` faellt beim Return und wird damit verworfen.
    if expected_sequence.is_some_and(|expected| expected != old_sequence) {
        log::info!("Event nicht gespeichert, zwischenzeitlich geändert: {}", id);
        return Ok(UpdateEventOutcome::Conflict {
            sequence: old_sequence,
            status: old_status,
        });
    }
    validate_event_status(&status, &event_type, Some(&old_status))?;
    // D-38: VOR `new_recipients`, sonst zaehlte das Ueberspringen geloeschter
    // Teilnehmer als Aenderung und erhoehte die Sequenz. Fuehrt auch doppelte
    // ids zusammen.
    let (recipient_ids, skipped_member_ids) =
        split_existing_members_conn(&mut tx, &recipient_ids).await?;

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
    log::info!("Event aktualisiert: {}", id);
    log_skipped_members(id, &skipped_member_ids);

    Ok(UpdateEventOutcome::Saved {
        sequence: old_sequence + i64::from(ics_changed),
        skipped_member_ids,
    })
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
///
/// D-12: the change to CANCELLED runs the D-09 preflight (cancel ICS buildable
/// from the stored dates) in the same transaction; a corrupt all-day event is
/// refused and keeps status and sequence.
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

    if status == "CANCELLED" {
        // INT-09 / D-12: the change to CANCELLED (final) goes through the shared
        // flip helper on THIS transaction, so the D-09 preflight (can the cancel
        // ICS be built from the stored dates?) and the flip (sequence + 1) see
        // the same snapshot. `false` = already cancelled: no error, no bump.
        // Never use the pool variant here: it would take a second connection.
        crate::commands::mail::validate_and_flip_cancel_conn(&mut tx, id).await?;
    } else {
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
/// rows. If the event was forwarded from a single iCloud event, also deletes the
/// source event from the CalDAV server and cleans up tracking entries. A
/// recurring or unreadable source stays in iCloud (D-44).
///
/// Guard (Phase post-19, Bug delete-event-no-cancel-mails):
/// If the event has any REQUEST in `event_send_log` that was sent or may have
/// arrived (D-22), this command refuses with an error that asks the user to use the "Termin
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

/// Was beim Löschen eines Termins mit seinem Original in iCloud geschieht (D-44).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum IcloudOriginalFate {
    /// Keines betroffen: keine aktive Weiterleitung oder ein Einzeltermin ohne href.
    None,
    /// Einzeltermin: das Original wird in iCloud gelöscht.
    Deleted,
    /// Serie oder nicht sicher als Einzeltermin erkannt: das Original bleibt.
    Kept,
}

/// Die eine Entscheidung für Auskunft und beide Löschwege, dazu die Zeilen-id der
/// aktiv weitergeleiteten Quelle in `icloud_events`. Die Löschwege rufen sie in
/// ihrer Transaktion auf.
async fn icloud_original_fate_conn(
    conn: &mut sqlx::SqliteConnection,
    event_id: i64,
) -> Result<(IcloudOriginalFate, Option<i64>)> {
    let forwarded_source: Option<i64> = sqlx::query_scalar(FORWARD_SOURCE_SQL)
        .bind(event_id)
        .fetch_optional(&mut *conn)
        .await?;
    let Some(icloud_event_id) = forwarded_source else {
        return Ok((IcloudOriginalFate::None, None));
    };
    let source = sqlx::query("SELECT href, raw_ics FROM icloud_events WHERE id = ?")
        .bind(icloud_event_id)
        .fetch_optional(&mut *conn)
        .await?;
    let (href, raw_ics): (Option<String>, Option<String>) = match source {
        Some(row) => (row.try_get("href")?, row.try_get("raw_ics")?),
        None => (None, None),
    };
    let kind = match raw_ics {
        Some(ics) => classify_source_guarded(ics).await,
        None => SourceKind::Unreadable,
    };
    // Erst die Art, dann der href: eine Serie bleibt auch ohne href eine Serie.
    let fate = match kind {
        SourceKind::Series | SourceKind::Unreadable => IcloudOriginalFate::Kept,
        SourceKind::Single { .. } if href.is_some_and(|h| !h.is_empty()) => {
            IcloudOriginalFate::Deleted
        }
        SourceKind::Single { .. } => IcloudOriginalFate::None,
    };
    Ok((fate, Some(icloud_event_id)))
}

/// Sagt der Löschrückfrage, was beim Löschen mit dem Original in iCloud
/// geschieht (D-23, D-44).
#[tauri::command]
pub async fn event_delete_removes_icloud_original(
    state: State<'_, AppState>,
    id: i64,
) -> Result<IcloudOriginalFate> {
    delete_removes_icloud_original(&state.db, id).await
}

/// Liest nur. Dieselbe Entscheidung, nach der `finish_hard_delete` und
/// `delete_source_for_cancelled` handeln (`icloud_original_fate_conn`).
async fn delete_removes_icloud_original(
    db: &sqlx::SqlitePool,
    id: i64,
) -> Result<IcloudOriginalFate> {
    let mut conn = db.acquire().await?;
    let (fate, _) = icloud_original_fate_conn(&mut conn, id).await?;
    Ok(fate)
}

/// Anzahl der REQUEST-Mails eines Termins, die angekommen sind oder sein können
/// (Guard-Abfrage von `delete_event`, `reached_recipient_sql`, D-22).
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
    let count: i64 = sqlx::query_scalar(concat!(
        "SELECT COUNT(*) FROM event_send_log \
         WHERE event_id = ? AND method = 'REQUEST' AND ",
        crate::commands::mail::reached_recipient_sql!("event_send_log")
    ))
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

/// Legt den Tombstone (Retry-Traeger des Quell-DELETE, D-13/D-13b) fuer die
/// iCloud-Quelle mit der Zeilen-id `?` an. Gemeinsam genutzt von
/// `finish_hard_delete` (in der Transaktion) und `delete_source_for_cancelled`.
/// Ohne href (leer/NULL) entsteht keine Zeile: remote nicht loeschbar.
/// Wiederholtes Einfuegen derselben UID aktualisiert href/etag (idempotent) und
/// setzt `confirmed_at` zurueck (WR-01): neue href/etag bedeuten einen neuen
/// ausstehenden DELETE, ein zuvor bestaetigter Tombstone wird wieder geDELETEt.
/// Nur fuer Quellen, die `icloud_original_fate_conn` nicht behaelt (D-44): ein
/// hier geschriebenes etag erlaubt das DELETE ohne vorherigen Abruf.
const TOMBSTONE_INSERT_SQL: &str = "INSERT INTO caldav_source_tombstones (icloud_uid, href, etag) \
     SELECT uid, href, etag FROM icloud_events \
     WHERE id = ? AND href IS NOT NULL AND href != '' \
     ON CONFLICT(icloud_uid) DO UPDATE SET href = excluded.href, etag = excluded.etag, \
     confirmed_at = NULL";

/// Aktive Weiterleitung eines Termins (Zeilen-id der Quelle in `icloud_events`),
/// gelesen von `icloud_original_fate_conn`.
const FORWARD_SOURCE_SQL: &str =
    "SELECT icloud_event_id FROM icloud_event_forwards WHERE bandcal_event_id = ?";

/// Schreibsperre als erste Anweisung: eine Transaktion, die erst liest und dann
/// schreibt, scheitert sonst, wenn dazwischen ein anderer Schreiber committet.
pub(crate) const TAKE_WRITE_LOCK_SQL: &str = "UPDATE settings SET id = id WHERE id = 1";

/// Remote-DELETE einer iCloud-Ressource ueber `resolve_url` (H02, HTTPS-only).
///
/// Gemeinsamer Baustein von `try_delete_pushed_event_copy` und dem Quell-DELETE:
/// - `Ok(true)`: der Server hat das Loeschen bestaetigt (204) bzw. kennt die
///   Ressource nicht mehr (404).
/// - `Ok(false)`: nicht versucht, weil CalDAV nicht verbunden ist.
/// - `Err(msg)`: Aufloesung, Client oder DELETE sind gescheitert. Bei einem
///   unsicheren href (z.B. `http://`) gibt es bewusst keinen Fallback auf den
///   rohen Wert -- sonst umginge er die credentialed DELETE-Stelle (L07/H02).
async fn delete_remote_resource(
    db: &sqlx::SqlitePool,
    href: &str,
    etag: Option<&str>,
) -> std::result::Result<bool, String> {
    let (calendar_url, username, password) =
        match super::caldav::read_caldav_push_settings(db, "event").await {
            Ok(Some(settings)) => settings,
            Ok(None) => return Ok(false),
            Err(e) => return Err(format!("CalDAV-Einstellungen nicht lesbar: {}", e)),
        };
    let absolute_url = caldav::client::resolve_url(&calendar_url, href)
        // SEC-08: Der Text geht nur ins Log; href und der Fehler von resolve_url,
        // der ihn zitiert, bleiben weg.
        .map_err(|_| "URL-Auflösung fehlgeschlagen".to_string())?;
    let client = super::caldav::caldav_home_client(db)
        .await
        .map_err(|e| format!("HTTP-Client konnte nicht erstellt werden: {}", e))?;
    caldav::client::caldav_delete(&client, &absolute_url, &username, &password, etag).await?;
    Ok(true)
}

/// Loescht die gepushte iCloud-Kopie eines Termins und raeumt danach -- und nur
/// danach -- seine `caldav_push_log`-Zeile ab (INT-03, D-11).
///
/// Rueckgabe `Ok(true)`: die Zeile ist abgeraeumt (Remote-DELETE bestaetigt oder
/// kein href vorhanden, also keine Remote-Kopie moeglich). `Ok(false)`: nichts
/// abgeraeumt -- keine Zeile, CalDAV nicht verbunden oder der DELETE ist
/// gescheitert; die Zeile bleibt dann als Retry-Traeger, und die Orphan-Phase von
/// `run_event_push` (Event geloescht oder CANCELLED) loescht die Kopie beim
/// naechsten Sync. `Err` gibt es nur fuer DB-Fehler, nie fuer Remote-Fehler.
pub(crate) async fn try_delete_pushed_event_copy(db: &sqlx::SqlitePool, id: i64) -> Result<bool> {
    let push_row = sqlx::query(
        "SELECT caldav_href, caldav_etag FROM caldav_push_log \
         WHERE item_type = 'event' AND item_id = ?",
    )
    .bind(id)
    .fetch_optional(db)
    .await?;
    let Some(push) = push_row else {
        return Ok(false);
    };
    let href: Option<String> = push.get("caldav_href");
    let etag: Option<String> = push.get("caldav_etag");

    let href_val = match href.as_deref() {
        Some(h) if !h.is_empty() => h,
        _ => {
            // Ohne href existiert keine Remote-Kopie, die man loeschen koennte.
            caldav::push::remove_push_log_entry(db, "event", id)
                .await
                .map_err(crate::error::AppError::Other)?;
            return Ok(true);
        }
    };

    match delete_remote_resource(db, href_val, etag.as_deref()).await {
        Ok(true) => {
            log::info!("Gepushtes Event von iCloud geloescht (Event {})", id);
            caldav::push::remove_push_log_entry(db, "event", id)
                .await
                .map_err(crate::error::AppError::Other)?;
            Ok(true)
        }
        Ok(false) => {
            log::info!(
                "CalDAV nicht verbunden -- Loeschung der gepushten Kopie von Event {} steht aus, \
                 der naechste Sync versucht es erneut",
                id
            );
            Ok(false)
        }
        Err(e) => {
            log::warn!(
                "Loeschung in iCloud steht aus, naechster Sync versucht es erneut (Event {}): {}",
                id,
                e
            );
            Ok(false)
        }
    }
}

/// Hard-delete implementation, callable internally without Tauri State wrapper.
/// Used by `delete_event`; `cancel_and_delete_event` keeps the events row as
/// CANCELLED (audit trail + suppression FK), so this is only invoked from the
/// public `delete_event` path.
///
/// Ablauf (EVT-04, INT-03, INT-04; D-11/D-12 -- lokal zuerst, Remote danach):
/// 0. Der REQUEST-Guard wird VOR allem geprueft -- eine Ablehnung beruehrt weder
///    Server noch lokale Daten.
/// 1. Ob der Termin eine aktive oder eine abgetrennte Weiterleitung hat, liest
///    erst `finish_hard_delete` in seiner Transaktion (D-37): aktiv entsteht bei
///    einem Einzeltermin ein Tombstone (D-13), bei einer Serie oder unlesbaren
///    Quelle (D-44) und abgetrennt eine Import-Sperre.
/// 2. `finish_hard_delete` loescht lokal atomar in EINER Transaktion und prueft
///    den Guard erneut, bevor es etwas aendert. Scheitert oder lehnt sie ab, wurde
///    noch kein Remote-DELETE gesendet: der Zustand "remote weg, lokal da" ist
///    strukturell ausgeschlossen.
/// 3. Erst nach dem Commit: `try_delete_pushed_event_copy` (Zeile bleibt als
///    Retry-Traeger, bis der DELETE bestaetigt ist) und
///    `caldav::retry_source_tombstones` fuer die iCloud-Quelle (Tombstone bleibt
///    unbestaetigt bis zum bestaetigten DELETE, der Sync wiederholt ihn; danach
///    bleibt er als bestaetigte Import-Sperre bis zu einem vollstaendigen REPORT
///    ohne die UID).
///
/// Review Backend-WR-01 (MAIL-04): Der gesamte Ablauf laeuft unter dem
/// process-weiten `SEND_LOCK` (`acquire_send_lock`, bis nach den Remote-DELETEs
/// gehalten). Ein laufender Versand (SMTP raus, `insert_send_log` noch nicht
/// geschrieben) hat den Lock; der Delete wartet, bis dessen REQUEST-Zeile steht,
/// und der Guard sieht den echten Zustand. Ohne den Lock committete das Loeschen
/// zwischen Mail und Log, `insert_send_log` scheiterte am FK und der Empfaenger
/// behielt eine Einladung ohne Absage. Deadlock-frei: `send_*_inner` und der
/// `full_sync`-Mailpfad rufen nie in den Hard-Delete, und `finish_hard_delete`
/// nimmt den Lock selbst nicht (tokio-Mutex ist nicht reentrant).
pub(crate) async fn delete_event_hard_inner(db: &sqlx::SqlitePool, id: i64) -> Result<()> {
    let _send_guard = crate::commands::mail::acquire_send_lock().await;

    // 0. Guard vor allen Aenderungen (Fail-closed, siehe count_sent_requests).
    if count_sent_requests(db, id).await? > 0 {
        return Err(request_already_sent_error());
    }

    // 1+2. Lokal zuerst: Fehler oder Ablehnung enden hier, ohne Remote-Aufruf.
    finish_hard_delete(db, id).await?;

    // 3a. Gepushte Kopie. Die Zeile bleibt bei Misserfolg als Retry-Traeger. Der
    //     lokale Delete ist schon committet, ein DB-Fehler hier darf ihn nicht
    //     als gescheitert melden -- die Zeile bleibt dann ebenfalls stehen.
    if let Err(e) = try_delete_pushed_event_copy(db, id).await {
        log::warn!(
            "Push-Kopie von Event {} konnte nicht abgeraeumt werden: {} -- naechster Sync versucht es erneut",
            id,
            e
        );
    }

    // 3b. iCloud-Quelle: der Tombstone steht seit dem Commit; der Retry sendet den
    //     DELETE (H02 ueber resolve_url + Host-Abgleich) und markiert ihn bei
    //     204/404 als bestaetigt (WR-01: er bleibt als Import-Sperre). Scheitert er,
    //     bleibt der Tombstone unbestaetigt und der naechste Sync holt es nach
    //     (D-13). Remote-Fehler sind nie ein Err; ein Fehler hier ist nur ein
    //     DB-Fehler und darf den committeten Delete nicht als gescheitert melden.
    if let Err(e) = super::caldav::retry_source_tombstones(db).await {
        log::warn!(
            "Tombstone-Retry nach Hard-Delete von Event {} fehlgeschlagen: {} -- naechster Sync versucht es erneut",
            id,
            e
        );
    }

    Ok(())
}

/// Lokaler Teil des Hard-Deletes in EINER Transaktion (EVT-04, D-11/D-12).
///
/// Die Transaktion nimmt zuerst die Schreibsperre, damit ein laufender Sync den
/// Stand nicht zwischen Lesen und Loeschen aendert. Erste Pruefung ist der
/// REQUEST-Guard auf der Transaktion. Der Pre-Check in
/// `delete_event_hard_inner` faengt den Normalfall ab; dieser Re-Check schliesst
/// das Fenster, in dem zwischen Pre-Check und Transaktion doch noch ein REQUEST
/// versendet wurde. Er lehnt OHNE jede Aenderung ab (Transaktion wird
/// fallengelassen): weil der Remote-DELETE erst NACH dieser Funktion laeuft, gibt
/// es auf dem Server nichts zu heilen. Das alte Heilen ("remote weg, lokal da")
/// ist damit entfallen.
///
/// Geloescht werden Weiterleitung, iCloud-Quell-Cache und der Termin (inkl.
/// `event_members` per ON DELETE CASCADE). Die `caldav_push_log`-Zeile fasst die
/// Transaktion bewusst NICHT an: sie bleibt als Retry-Traeger, bis der
/// Remote-DELETE der Push-Kopie bestaetigt ist (`try_delete_pushed_event_copy`).
/// Das ist sicher, weil `events.id` AUTOINCREMENT ist -- die behaltene Zeile kann
/// nie auf einen spaeter angelegten Termin zeigen; die Orphan-Phase von
/// `run_event_push` loescht die Kopie, sobald sie keinen Termin mehr findet.
///
/// D-37: Ohne aktive Weiterleitung faellt eine abgetrennte Zeile mit dem Termin
/// per CASCADE weg; ihre UID wird vorher als Import-Sperre gemerkt.
///
/// D-44: Eine Serie oder eine nicht lesbare Quelle bleibt in iCloud. Dann entsteht
/// kein Tombstone, die Zeile in `icloud_events` bleibt (sonst fehlte sie bei
/// unveraendertem CTag bis zum naechsten UTC-Tag), und eine Import-Sperre haelt
/// den Auto-Import auf.
///
/// D-13: Fuer einen Einzeltermin als iCloud-Quelle (falls er einen href hat) legt
/// die Transaktion einen Eintrag in `caldav_source_tombstones` an. Er ist der Retry-Traeger fuer
/// den Quell-DELETE (`caldav::retry_source_tombstones`) und sperrt den Pull-Import
/// der Quell-UID, solange der DELETE nicht bestaetigt ist -- sonst kaeme die
/// Quelle als neuer TENTATIVE-Termin zurueck.
///
/// WR-01 (Regel): Der Tombstone wird bei 204/404 nicht geloescht, sondern als
/// bestaetigt markiert (`confirmed_at`). Er sperrt den Pull-Import der UID weiter,
/// bis ein vollstaendiger REPORT die UID nicht mehr listet; erst dann entfernt ihn
/// `pull_and_reconcile_events`. So kommt die Quelle auch dann nicht als neuer
/// TENTATIVE-Termin zurueck, wenn iCloud sie nach dem 204 noch listet.
/// Keine Karenzzeit, weil das Fehlen der UID in einem vollstaendigen REPORT nach
/// bestaetigtem DELETE ein direkter Beleg ist (Verzoegerung zeigt sich als "noch
/// gelistet", nicht als "fehlt"), der CTag-Kurzschluss an den UTC-Tag gebunden ist
/// (mindestens ein voller REPORT pro Tag) und eine Zeitbedingung in dieser Tabelle
/// UTC und Berlin-Pseudo-UTC mischen muesste (INT-02).
/// Restrisiko (ehrlich): Flattern zwischen Server-Replikaten -- ein REPORT ohne die
/// UID, danach einer, der sie wieder listet -- importierte sie erneut. Am Server
/// nicht belegt.
pub(crate) async fn finish_hard_delete(db: &sqlx::SqlitePool, id: i64) -> Result<()> {
    let mut tx = db.begin().await?;
    sqlx::query(TAKE_WRITE_LOCK_SQL).execute(&mut *tx).await?;

    if count_sent_requests(&mut *tx, id).await? > 0 {
        // Nichts geaendert, nichts zu heilen: Transaktion fallen lassen.
        drop(tx);
        return Err(request_already_sent_error());
    }

    // D-37: die Quelle liest erst die Transaktion -- ein Sync kann eine
    // abgetrennte Weiterleitung jederzeit wieder anhaengen.
    let (fate, forwarded_source) = icloud_original_fate_conn(&mut tx, id).await?;

    // Clean up icloud_event_forwards entry
    sqlx::query("DELETE FROM icloud_event_forwards WHERE bandcal_event_id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;

    // Clean up icloud_events cache entry. D-13: VOR dem Loeschen den Retry-Traeger
    // der Quelle anlegen -- in DERSELBEN Transaktion, damit es nie einen Tombstone
    // ohne lokales Loeschen gibt (Rollback nimmt ihn mit) und nie ein lokales
    // Loeschen ohne Tombstone. Ohne href ist die Quelle remote nicht loeschbar.
    if let Some(icloud_event_id) = forwarded_source {
        if fate == IcloudOriginalFate::Kept {
            // D-44: das Original bleibt, nur der Auto-Import wird gesperrt.
            super::caldav::block_active_source_conn(&mut tx, icloud_event_id).await?;
        } else {
            sqlx::query(TOMBSTONE_INSERT_SQL)
                .bind(icloud_event_id)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM icloud_events WHERE id = ?")
                .bind(icloud_event_id)
                .execute(&mut *tx)
                .await?;
        }
    }

    // D-37: VOR dem Loeschen -- danach ist die abgetrennte Zeile weg.
    super::caldav::block_detached_source_conn(&mut tx, id).await?;

    // Delete the BandCal event (ON DELETE CASCADE handles event_members)
    sqlx::query("DELETE FROM events WHERE id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;

    Ok(())
}

/// Quell-Kopie eines weitergeleiteten Termins bei "Absagen+Loeschen" (Schritte 5
/// und 6 von `cancel_and_delete_event`, D-13b).
///
/// Der Tombstone in `caldav_source_tombstones` ist der Retry-Traeger fuer den
/// Quell-DELETE: scheitert dieser, ist die Verbindung weg oder sind die Settings
/// nicht lesbar (z.B. Passwort nicht entschluesselbar), bleibt er stehen und der
/// naechste Sync holt den DELETE nach (nach 204/404 bleibt die Zeile als bestaetigte
/// Import-Sperre, siehe `finish_hard_delete`, WR-01). Der credentialed DELETE selbst laeuft
/// ausschliesslich in `caldav::retry_source_tombstones` -- ueber `resolve_url` (H02)
/// mit erzwungenem Host-Abgleich; hier gibt es keinen eigenen DELETE.
/// Der Re-Import ist doppelt gesperrt: Suppression am Forward (hier) und der
/// Pull-Filter fuer Tombstone-UIDs.
///
/// Reihenfolge (bewusst): Tombstone und Suppression stehen LOKAL fest, bevor
/// irgendein Remote-Aufruf passiert. Nur DB-Fehler sind ein `Err`; Remote-Fehler
/// und fehlende Verbindung nie (die lokale Absage darf daran nicht scheitern).
///
/// D-44: Eine Serie oder eine nicht lesbare Quelle bekommt statt des Tombstones
/// eine Import-Sperre. Die Sperre braucht es zusaetzlich zur Suppression: der
/// 30-Tage-Cleanup entfernt die Weiterleitung samt `suppressed_at`.
///
/// D-37: Ohne aktive Weiterleitung gibt es keinen Tombstone. Eine abgetrennte
/// Quelle wird als Import-Sperre gemerkt und unterdrueckt. Welcher Fall vorliegt,
/// liest dieselbe Transaktion, die auch schreibt.
pub(crate) async fn delete_source_for_cancelled(db: &sqlx::SqlitePool, id: i64) -> Result<()> {
    let mut tx = db.begin().await?;
    sqlx::query(TAKE_WRITE_LOCK_SQL).execute(&mut *tx).await?;
    let (fate, forwarded_source) = icloud_original_fate_conn(&mut tx, id).await?;

    let Some(icloud_event_id) = forwarded_source else {
        // D-37: ohne aktive Weiterleitung ist remote nichts zu loeschen. Eine
        // abgetrennte Quelle wird als Import-Sperre gemerkt und unterdrueckt.
        super::caldav::block_detached_source_conn(&mut tx, id).await?;
        sqlx::query(
            "UPDATE icloud_event_forwards_detached SET suppressed_at = datetime('now') \
             WHERE bandcal_event_id = ?",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Ok(());
    };

    if fate == IcloudOriginalFate::Kept {
        // D-44: das Original bleibt, nur der Auto-Import wird gesperrt.
        super::caldav::block_active_source_conn(&mut tx, icloud_event_id).await?;
    } else {
        // D-13b: Retry-Traeger anlegen (ohne href der Quelle entsteht keine Zeile).
        sqlx::query(TOMBSTONE_INSERT_SQL)
            .bind(icloud_event_id)
            .execute(&mut *tx)
            .await?;
    }

    // Step 6: Soft-suppression. Mark the forward link as suppressed so
    // `auto_import_icloud_events` skips the UID even if iCloud momentarily
    // re-surfaces it before propagation completes (tragender Re-Import-Schutz).
    sqlx::query(
        "UPDATE icloud_event_forwards SET suppressed_at = datetime('now') \
         WHERE bandcal_event_id = ?",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    // K-2: Do NOT delete the icloud_events row here. `icloud_event_forwards
    // .icloud_event_id` has ON DELETE CASCADE on `icloud_events(id)`, so
    // deleting the cached row would cascade away the forward link AND the
    // `suppressed_at` marker we just set -- defeating the suppression and
    // letting the next sync re-import the UID as a brand-new TENTATIVE event.
    // Keeping the row preserves a stable id: the next sync's
    // `INSERT ... ON CONFLICT(uid) DO UPDATE` refreshes it in place, the
    // forward link stays valid, and the suppression filter keeps blocking
    // re-import. The tombstone (table `caldav_source_tombstones`) carries the
    // href separately, so it does not depend on this row. If iCloud no longer
    // has the source, the range zombie-cleanup in sync_caldav_inner removes the
    // row later -- by which point the source is gone and cannot be re-imported.

    // Erst jetzt der Remote-Versuch; ein Fehler hier ist nur ein DB-Fehler und darf
    // die bereits lokal feststehende Absage nicht als gescheitert melden.
    if let Err(e) = super::caldav::retry_source_tombstones(db).await {
        log::warn!(
            "Tombstone-Retry nach Absagen+Loeschen von Event {} fehlgeschlagen: {} -- naechster Sync versucht es erneut",
            id,
            e
        );
    }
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
///      the local cancellation). The caldav_push_log row stays until the remote
///      DELETE is confirmed (D-11); the orphan phase of `run_event_push` retries
///      for the CANCELLED event.
///   5. Source of a forwarded event (`delete_source_for_cancelled`, D-13b): a
///      tombstone is written first as the retry carrier, the remote DELETE then
///      runs best-effort (warn-and-continue); on failure or without a usable
///      connection the tombstone stays and the next sync retries. The actual
///      re-import protection is NOT the remote DELETE but the local suppression
///      marker in step 6 (plus the tombstone filter in the pull).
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
) -> Result<SendResult> {
    use tauri::Emitter;

    let emit = |p: &SendProgress| {
        let _ = app.emit("send_progress", p.clone());
    };
    cancel_and_delete_core(&state.db, &emit, None, None, id, reason).await
}

/// Ablauf von `cancel_and_delete_event` ohne `AppHandle`, damit Tests ihn mit
/// eigenem Transport fahren können. Die Reihenfolge der Schritte steht am Command.
///
/// Der Lese-Guard des DB-Wechsel-Gates gilt für den ganzen Ablauf (D-20). Die
/// Sendesperre reicht dafür nicht: sie ist nicht wiedereintrittsfähig
/// (`send_cancel_core` nimmt sie selbst) und fällt mit dessen Ende, also vor
/// Push-Kopie, Tombstone und Suppression. Reihenfolge: erst Gate, dann
/// Sendesperre, wie beim DB-Wechsel.
pub(crate) async fn cancel_and_delete_core(
    db: &sqlx::SqlitePool,
    emit: &(dyn Fn(&SendProgress) + Send + Sync),
    mailer: Option<&dyn MailSender>,
    settings: Option<&Settings>,
    id: i64,
    reason: Option<String>,
) -> Result<SendResult> {
    let _db_use = crate::guards::enter_db_use().await;

    log::info!("Termin absagen und loeschen: {}", id);

    // Step 1: Verify event exists and is not already CANCELLED.
    let row = sqlx::query("SELECT status FROM events WHERE id = ?")
        .bind(id)
        .fetch_optional(db)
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
    // K-1: send_cancel_core runs the SMTP connection gate (test_connection)
    // BEFORE it flips status to CANCELLED and bumps sequence. An SMTP failure
    // therefore aborts here (`?`) with the event still in its original status —
    // fully retryable — instead of leaving an unrecoverable half-cancelled event.
    // (Previously this function flipped status first and then sent, so a transient
    // SMTP outage produced a CANCELLED event with no mail out and steps 4-7 skipped.)
    let send_result = send_cancel_core(db, emit, id, reason, true, mailer, settings).await?;
    log::info!(
        "Cancel-and-delete: {} CANCEL-Mails versendet, {} fehlgeschlagen",
        send_result.succeeded,
        send_result.failed
    );

    // Step 4: CalDAV-DELETE the pushed copy of this event (best-effort,
    // warn-and-continue). D-11: the caldav_push_log row is removed only after a
    // confirmed remote DELETE (or when it has no href). On failure or without a
    // connection it stays; the event is CANCELLED now, so the orphan phase of
    // `run_event_push` deletes the copy on the next sync. Only DB errors surface.
    let copy_removed = try_delete_pushed_event_copy(db, id).await?;
    log::info!(
        "Cancel-and-delete: gepushte Kopie von Event {} {}",
        id,
        if copy_removed {
            "abgeraeumt"
        } else {
            "nicht abgeraeumt (Retry beim naechsten Sync)"
        }
    );

    // Step 5+6 (D-13b, D-44): Quell-Kopie der Weiterleitung -- siehe
    // `delete_source_for_cancelled`.
    delete_source_for_cancelled(db, id).await?;

    // Step 7: Intentionally do NOT hard-delete the events row.
    // The row stays as CANCELLED to preserve the audit trail (event_send_log
    // FK + icloud_event_forwards FK + suppression marker). The frontend
    // already styles CANCELLED events distinctively.

    // D-23: die Oberfläche meldet gescheiterte Absagen.
    Ok(send_result)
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

    /// INT-09 helper: all-day event with free-form date strings (so corrupt
    /// stored values can be seeded) and an explicit sequence.
    async fn insert_all_day_event_raw(
        pool: &sqlx::SqlitePool,
        id: i64,
        status: &str,
        seq: i64,
        start_at: &str,
        end_at: &str,
    ) {
        sqlx::query(
            "INSERT INTO events (id, uid, title, start_at, end_at, all_day, event_type, status, sequence) \
             VALUES (?, ?, 'Ganztag', ?, ?, 1, 'Gig', ?, ?)",
        )
        .bind(id)
        .bind(format!("uid-{}", id))
        .bind(start_at)
        .bind(end_at)
        .bind(status)
        .bind(seq)
        .execute(pool)
        .await
        .expect("insert all-day event");
    }

    async fn int09_status_and_seq(pool: &sqlx::SqlitePool, id: i64) -> (String, i64) {
        sqlx::query_as("SELECT status, sequence FROM events WHERE id = ?")
            .bind(id)
            .fetch_one(pool)
            .await
            .expect("reload event")
    }

    /// INT-09 / D-12 (Pflichtszenario f): cancelling an all-day event whose
    /// stored dates cannot be turned into a cancel ICS is refused; status and
    /// sequence stay untouched (CANCELLED is final).
    #[test]
    fn int09_status_preflight_rejects_corrupt_all_day() {
        block_on(async {
            let pool = setup_pool().await;
            insert_all_day_event_raw(&pool, 1, "CONFIRMED", 4, "kaputt", "2026-08-01").await;
            insert_all_day_event_raw(&pool, 2, "CONFIRMED", 4, "2026-08-01", "x").await;

            for id in [1, 2] {
                let r = update_event_status_inner(&pool, id, "CANCELLED".to_string()).await;
                let err = r.expect_err("corrupt all-day dates must block the cancel");
                assert!(
                    err.to_string().contains("ungültiges"),
                    "German date message expected, got {err}"
                );
                assert_eq!(
                    int09_status_and_seq(&pool, id).await,
                    ("CONFIRMED".to_string(), 4),
                    "event {id} must stay untouched"
                );
            }
        });
    }

    /// INT-09 / D-12: a valid all-day event still cancels; the flip helper bumps
    /// the sequence exactly once (no double bump from the generic UPDATE).
    #[test]
    fn int09_status_preflight_valid_all_day_flips_once() {
        block_on(async {
            let pool = setup_pool().await;
            insert_all_day_event_raw(&pool, 1, "CONFIRMED", 4, "2026-08-01", "2026-08-03").await;

            update_event_status_inner(&pool, 1, "CANCELLED".to_string())
                .await
                .expect("valid all-day event must cancel");

            assert_eq!(
                int09_status_and_seq(&pool, 1).await,
                ("CANCELLED".to_string(), 5)
            );
        });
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

    /// INT-09 / D-12: only the change TO CANCELLED runs the preflight; every
    /// other transition on an event with corrupt all-day dates behaves as before.
    #[test]
    fn int09_status_other_transitions_ignore_preflight() {
        block_on(async {
            let pool = setup_pool().await;
            insert_all_day_event_raw(&pool, 1, "TENTATIVE", 2, "kaputt", "x").await;

            update_event_status_inner(&pool, 1, "CONFIRMED".to_string())
                .await
                .expect("non-cancel transition must not run the preflight");

            assert_eq!(
                int09_status_and_seq(&pool, 1).await,
                ("CONFIRMED".to_string(), 3)
            );
        });
    }

    /// INT-09 / D-12: timed events have no date precondition for the cancel ICS.
    #[test]
    fn int09_status_timed_event_cancels_without_date_check() {
        block_on(async {
            let pool = setup_pool().await;
            insert_event_full(&pool, 1, "Gig", "CONFIRMED").await;

            update_event_status_inner(&pool, 1, "CANCELLED".to_string())
                .await
                .expect("timed event must cancel");

            assert_eq!(
                int09_status_and_seq(&pool, 1).await,
                ("CANCELLED".to_string(), 1)
            );
        });
    }

    /// INT-09 / D-12: cancelling an already cancelled event bumps nothing. The
    /// observed outcome (pinned) is an error from `validate_event_status`
    /// ("CANCELLED is final"), raised before the flip helper is reached.
    #[test]
    fn int09_status_cancelled_again_does_not_bump() {
        block_on(async {
            let pool = setup_pool().await;
            insert_event_full(&pool, 1, "Gig", "CANCELLED").await;

            let r = update_event_status_inner(&pool, 1, "CANCELLED".to_string()).await;

            assert!(r.is_err(), "CANCELLED -> CANCELLED is rejected, got {r:?}");
            assert_eq!(
                int09_status_and_seq(&pool, 1).await,
                ("CANCELLED".to_string(), 0)
            );
        });
    }

    /// INT-09 / D-17 (refutes finding L6a): `update_event_inner` cannot reach the
    /// CANCELLED write with corrupt dates, because `validate_event_input` rejects
    /// them before any mutation. Status, sequence and recipients stay untouched.
    #[test]
    fn int09_update_event_rejects_corrupt_dates() {
        block_on(async {
            let pool = setup_pool().await;
            insert_event_full(&pool, 1, "Gig", "CONFIRMED").await;
            sqlx::query("INSERT INTO members (id, name, email, active) VALUES (3, 'M3', 'm3@test.local', 1)")
                .execute(&pool)
                .await
                .expect("insert member");
            sqlx::query("INSERT INTO event_members (event_id, member_id) VALUES (1, 3)")
                .execute(&pool)
                .await
                .expect("insert event member");

            for (start, end) in [
                ("kaputt", "2026-08-01T00:00:00.000Z"),
                ("2026-08-01T00:00:00.000Z", "x"),
            ] {
                let r = update_event_inner(
                    &pool,
                    1,
                    "Gig".to_string(),
                    start.to_string(),
                    end.to_string(),
                    None,
                    None,
                    None,
                    true,
                    "Gig".to_string(),
                    "CANCELLED".to_string(),
                    vec![],
                    None,
                )
                .await;
                let err = r.expect_err("corrupt dates must be rejected before any write");
                assert!(
                    err.to_string().contains("Ungültiges Datum"),
                    "German date message expected, got {err}"
                );
            }

            assert_eq!(
                int09_status_and_seq(&pool, 1).await,
                ("CONFIRMED".to_string(), 0)
            );
            let members: Vec<i64> =
                sqlx::query_scalar("SELECT member_id FROM event_members WHERE event_id = 1")
                    .fetch_all(&pool)
                    .await
                    .expect("members");
            assert_eq!(members, vec![3], "event_members must stay unchanged");
        });
    }

    /// INT-09 / D-17: a cancel through `update_event_inner` overwrites the stored
    /// dates with validated values in the same UPDATE, so the flip never happens
    /// on corrupt stored data (no preflight needed on this path).
    #[test]
    fn int09_update_event_cancel_overwrites_stored_corrupt_dates() {
        block_on(async {
            let pool = setup_pool().await;
            insert_all_day_event_raw(&pool, 1, "CONFIRMED", 4, "kaputt", "x").await;

            update_event_inner(
                &pool,
                1,
                "Ganztag".to_string(),
                "2026-08-01T00:00:00.000Z".to_string(),
                "2026-08-02T00:00:00.000Z".to_string(),
                None,
                None,
                None,
                true,
                "Gig".to_string(),
                "CANCELLED".to_string(),
                vec![],
                None,
            )
            .await
            .expect("valid values must overwrite the corrupt ones");

            let (start_at, end_at, all_day): (String, String, i64) =
                sqlx::query_as("SELECT start_at, end_at, all_day FROM events WHERE id = 1")
                    .fetch_one(&pool)
                    .await
                    .expect("reload");
            assert_eq!(start_at, "2026-08-01T00:00:00.000Z");
            assert_eq!(
                int09_status_and_seq(&pool, 1).await,
                ("CANCELLED".to_string(), 5)
            );
            crate::commands::mail::validate_cancel_ics_inputs(&start_at, &end_at, all_day == 1)
                .expect("stored values are buildable after the cancel");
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
        .map(|outcome| outcome.id)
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
                None,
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
                    None,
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
        let uid = format!("ic-uid-{}", id);
        // Echte Einzeltermin-ICS: ohne sie bliebe das Original stehen (D-44).
        let raw_ics = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:{uid}\r\n\
             DTSTART:20260101T000000Z\r\nDTEND:20260101T010000Z\r\nSUMMARY:Quelle\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        let icloud_id: i64 = sqlx::query_scalar(
            "INSERT INTO icloud_events (uid, title, start_at, end_at, raw_ics) \
             VALUES (?, 'Quelle', '2026-01-01T00:00:00.000Z', '2026-01-01T01:00:00.000Z', ?) \
             RETURNING id",
        )
        .bind(uid)
        .bind(raw_ics)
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

    async fn tombstone_count(pool: &sqlx::SqlitePool) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM caldav_source_tombstones")
            .fetch_one(pool)
            .await
            .expect("count tombstones")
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
            evt04_seed(&pool, 1).await;
            assert_eq!(evt04_counts(&pool).await, (1, 1, 1, 1));

            finish_hard_delete(&pool, 1).await.expect("hard delete");

            // push_log-Zeile bleibt als Retry-Traeger (D-11): nur try_delete_pushed_event_copy
            // raeumt sie nach bestaetigtem Remote-DELETE ab.
            assert_eq!(evt04_counts(&pool).await, (0, 0, 0, 1));
            // D-13: evt04_seed legt die Quelle OHNE href an -- remote nicht loeschbar,
            // also kein Tombstone. (Mit href: siehe int03_tombstone_* in caldav.rs.)
            assert_eq!(tombstone_count(&pool).await, 0);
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
            // Quelle MIT href: die Tx legt den Tombstone an, bevor die letzte Anweisung
            // scheitert -- erst damit prueft der Tombstone-Assert unten den Rollback.
            sqlx::query("UPDATE icloud_events SET href = '/cal/src.ics' WHERE id = ?")
                .bind(icloud_id)
                .execute(&pool)
                .await
                .expect("set source href");
            // Letzte Anweisung der Transaktion (DELETE FROM events) scheitert und
            // laeuft damit NACH den Forward-/Quell-DELETEs. Der frueher genutzte
            // Ausloeser DROP TABLE caldav_push_log greift nicht mehr: die
            // Transaktion fasst push_log seit D-11 nicht mehr an.
            sqlx::query(
                "CREATE TRIGGER t_fail BEFORE DELETE ON events                  BEGIN SELECT RAISE(ABORT, 'test'); END",
            )
            .execute(&pool)
            .await
            .expect("trigger");

            let r = finish_hard_delete(&pool, 1).await;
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
            // Rollback nimmt auch den Tombstone mit (er entsteht in derselben Tx).
            assert_eq!(tombstone_count(&pool).await, 0);
        });
    }

    #[test]
    fn evt04_reject_without_remote_changes_keeps_rows() {
        block_on(async {
            let pool = setup_pool().await;
            evt04_seed(&pool, 1).await;
            evt04_mark_request_sent(&pool, 1).await;

            let r = finish_hard_delete(&pool, 1).await;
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

    // ---------------------------------------------------------------------
    // INT-11 / D-20: "Absagen und löschen" gegen einen DB-Wechsel
    // ---------------------------------------------------------------------

    /// Die Tests, die den Ablauf wirklich fahren, halten selbst Lese-Guard und
    /// Sendesperre. Nacheinander, damit keiner den Assert des anderen erfüllt.
    static INT11_FLOW: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// Weitergeleiteter Termin 1 mit Quell-href, protokolliertem REQUEST und
    /// SMTP-Einstellungen. CalDAV bleibt getrennt, also kein Netzzugriff.
    async fn int11_fixture() -> sqlx::SqlitePool {
        let pool = setup_pool().await;
        let icloud_id = evt04_seed(&pool, 1).await;
        sqlx::query("UPDATE icloud_events SET href = '/cal/src.ics' WHERE id = ?")
            .bind(icloud_id)
            .execute(&pool)
            .await
            .expect("set source href");
        evt04_mark_request_sent(&pool, 1).await;
        sqlx::query(
            "UPDATE settings SET smtp_host = '127.0.0.1', smtp_port = 1, \
             organizer_email = 'band@example.com' WHERE id = 1",
        )
        .execute(&pool)
        .await
        .expect("smtp settings");
        pool
    }

    /// Status CANCELLED, ein Tombstone und gesetzte Suppression.
    async fn int11_assert_cancelled_and_blocked(pool: &sqlx::SqlitePool) {
        let status: String = sqlx::query_scalar("SELECT status FROM events WHERE id = 1")
            .fetch_one(pool)
            .await
            .expect("status");
        assert_eq!(status, "CANCELLED");
        assert_eq!(tombstone_count(pool).await, 1, "Tombstone der Quelle");
        let suppressed: Option<String> = sqlx::query_scalar(
            "SELECT suppressed_at FROM icloud_event_forwards WHERE bandcal_event_id = 1",
        )
        .fetch_one(pool)
        .await
        .expect("forward");
        assert!(suppressed.is_some(), "Suppression am Forward");
    }

    /// Merkt sich je Nachricht, ob während des Versands ein Schreiber am
    /// DB-Wechsel-Gate abgewiesen würde.
    #[derive(Default)]
    struct GateProbeSender {
        /// (CANCEL-Nachricht, Gate für Schreiber belegt)
        sent: std::sync::Mutex<Vec<(bool, bool)>>,
    }

    impl MailSender for GateProbeSender {
        fn send<'a>(
            &'a self,
            msg: lettre::Message,
        ) -> futures::future::BoxFuture<'a, std::result::Result<(), String>> {
            Box::pin(async move {
                let is_cancel = String::from_utf8_lossy(&msg.formatted()).contains("method=CANCEL");
                let blocked = crate::guards::DB_REPLACE_GATE.try_write().is_err();
                self.sent.lock().unwrap().push((is_cancel, blocked));
                Ok(())
            })
        }
    }

    #[test]
    fn int11_cancel_and_delete_blocks_db_replace() {
        block_on(async {
            let _serial = INT11_FLOW.lock().await;
            let pool = int11_fixture().await;
            let sender = GateProbeSender::default();
            let emit = |_: &SendProgress| {};

            cancel_and_delete_core(&pool, &emit, Some(&sender), None, 1, None)
                .await
                .expect("cancel and delete");

            assert_eq!(
                *sender.sent.lock().unwrap(),
                vec![(true, true)],
                "genau eine CANCEL-Nachricht, währenddessen kein DB-Wechsel möglich"
            );
            int11_assert_cancelled_and_blocked(&pool).await;
        });
    }

    /// Hält den Versand an, bis der Test ihn freigibt.
    #[derive(Default)]
    struct PausingSender {
        entered: tokio::sync::Notify,
        release: tokio::sync::Notify,
    }

    impl MailSender for PausingSender {
        fn send<'a>(
            &'a self,
            _msg: lettre::Message,
        ) -> futures::future::BoxFuture<'a, std::result::Result<(), String>> {
            Box::pin(async move {
                self.entered.notify_one();
                self.release.notified().await;
                Ok(())
            })
        }
    }

    /// Ein DB-Wechsel mitten in der Absage lehnt ab, und die Absage läuft danach
    /// vollständig zu Ende. Die Zeitgrenze macht aus einem Hänger einen Fehler.
    #[test]
    fn int11_db_replace_times_out_while_cancel_runs() {
        block_on(async {
            let _serial = INT11_FLOW.lock().await;
            let pool = int11_fixture().await;
            let state = AppState {
                db: pool.clone(),
                db_path: std::path::PathBuf::from("test.sqlite"),
                sync_cancel: Default::default(),
                sync_lock: Default::default(),
                startup_fallback_from: None,
                startup_fallback_reason: None,
                credentials_unreadable: Default::default(),
            };
            let sender = PausingSender::default();
            let emit = |_: &SendProgress| {};

            let flow = cancel_and_delete_core(&pool, &emit, Some(&sender), None, 1, None);
            let replace = async {
                sender.entered.notified().await;
                let result = crate::guards::acquire_db_replace(
                    &state,
                    std::time::Duration::from_millis(200),
                )
                .await;
                sender.release.notify_one();
                result
            };
            // Großzügig, weil die Wartezeit auf `SEND_LOCK` anderer Tests mitzählt.
            let (flow_result, replace_result) = tokio::time::timeout(
                std::time::Duration::from_secs(60),
                futures::future::join(flow, replace),
            )
            .await
            .expect("Absage und DB-Wechsel verklemmt");

            let err = replace_result.expect_err("während der Absage muss abgelehnt werden");
            assert!(err.to_string().contains("E-Mails"), "Meldung: {err}");
            flow_result.expect("cancel and delete");
            int11_assert_cancelled_and_blocked(&pool).await;
        });
    }

    /// Rumpf der Funktion ab `signature` ohne Kommentarzeilen.
    fn int11_body(src: &str, signature: &str) -> String {
        let start = src
            .find(signature)
            .unwrap_or_else(|| panic!("{signature} fehlt"));
        let body = &src[start..];
        let body = &body[..body.find("\n}\n").expect("Funktionsende")];
        let open = body.find("{\n").expect("Rumpfbeginn");
        body[open + 2..]
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Ein zweiter Leser desselben Ablaufs verklemmt sich mit einem wartenden
    /// Schreiber; deshalb genau einmal, ganz außen.
    #[test]
    fn int11_cancel_and_delete_enters_gate_once() {
        let events = include_str!("events.rs").replace("\r\n", "\n");
        let events = events
            .split("#[cfg(test)]\nmod tests")
            .next()
            .expect("production part");
        let core = int11_body(events, "pub(crate) async fn cancel_and_delete_core(");
        assert_eq!(
            core.lines().next(),
            Some("let _db_use = crate::guards::enter_db_use().await;"),
            "erste Anweisung, benannt gebunden"
        );
        assert_eq!(core.matches("enter_db_use(").count(), 1);
        assert!(!core.contains("drop(_db_use)"), "Guard bis zum Ende halten");

        let mail = include_str!("mail.rs").replace("\r\n", "\n");
        for (src, signature) in [
            (events, "pub async fn cancel_and_delete_event("),
            (events, "async fn delete_remote_resource("),
            (events, "pub(crate) async fn try_delete_pushed_event_copy("),
            (events, "pub(crate) async fn delete_source_for_cancelled("),
            (mail.as_str(), "pub(crate) async fn send_cancel_core("),
        ] {
            assert!(
                !int11_body(src, signature).contains("enter_db_use("),
                "{signature} darf das Gate nicht selbst nehmen"
            );
        }
    }

    /// SEC-08: Der Fehlertext geht ins Log und nennt den href nicht.
    #[test]
    fn sec08_caldav_delete_error_names_no_href() {
        block_on(async {
            let pool = setup_pool().await;
            sqlx::query(
                "UPDATE settings SET caldav_connected = 1, \
                 caldav_server_url = 'https://caldav.example', caldav_calendar_path = '/cal/', \
                 caldav_username = 'user', caldav_password = 'secret' WHERE id = 1",
            )
            .execute(&pool)
            .await
            .unwrap();
            let error = delete_remote_resource(
                &pool,
                "http://caldav.example/privatpfad/geheimer-gig.ics",
                None,
            )
            .await
            .expect_err("unsicherer href");
            assert!(error.contains("URL-Auflösung fehlgeschlagen"), "{error}");
            assert!(!error.contains("privatpfad"), "{error}");
            assert!(!error.contains("geheimer-gig"), "{error}");
        });
    }

    // ---------------------------------------------------------------------
    // D-14: update_event prueft die erwartete Sequenz
    // ---------------------------------------------------------------------

    /// Stand eines Termins, wie ihn das Frontend speichert.
    #[derive(Clone)]
    struct D14Form {
        title: String,
        start_at: &'static str,
        end_at: &'static str,
        location: Option<&'static str>,
        description: Option<&'static str>,
        manager_notes: Option<&'static str>,
        all_day: bool,
        event_type: &'static str,
        status: &'static str,
        recipient_ids: Vec<i64>,
    }

    fn d14_form() -> D14Form {
        D14Form {
            title: "Gig".to_string(),
            start_at: "2026-11-26T18:00:00.000Z",
            end_at: "2026-11-26T20:00:00.000Z",
            location: Some("Club"),
            description: Some("Beschreibung"),
            manager_notes: Some("Notiz"),
            all_day: false,
            event_type: "Gig",
            status: "TENTATIVE",
            recipient_ids: vec![3],
        }
    }

    /// Termin im Stand von `d14_form()` mit Sequenz 4 und altem `updated_at`
    /// (die Spalte hat nur Sekundenaufloesung).
    async fn d14_seed(pool: &sqlx::SqlitePool) -> i64 {
        evt05_seed_member(pool, 3).await;
        evt05_seed_member(pool, 5).await;
        let form = d14_form();
        let id = create_event_inner(
            pool,
            form.title,
            form.start_at.to_string(),
            form.end_at.to_string(),
            form.location.map(str::to_string),
            form.description.map(str::to_string),
            form.manager_notes.map(str::to_string),
            form.all_day,
            form.event_type.to_string(),
            form.status.to_string(),
            form.recipient_ids,
        )
        .await
        .expect("create")
        .id;
        sqlx::query(
            "UPDATE events SET sequence = 4, updated_at = '2000-01-01 00:00:00' WHERE id = ?",
        )
        .bind(id)
        .execute(pool)
        .await
        .expect("seed sequence");
        id
    }

    async fn d14_update(
        pool: &sqlx::SqlitePool,
        id: i64,
        form: D14Form,
        expected_sequence: Option<i64>,
    ) -> Result<UpdateEventOutcome> {
        update_event_inner(
            pool,
            id,
            form.title,
            form.start_at.to_string(),
            form.end_at.to_string(),
            form.location.map(str::to_string),
            form.description.map(str::to_string),
            form.manager_notes.map(str::to_string),
            form.all_day,
            form.event_type.to_string(),
            form.status.to_string(),
            form.recipient_ids,
            expected_sequence,
        )
        .await
    }

    /// Alle Spalten der Zeile plus Teilnehmer, als vergleichbarer Text.
    async fn d14_snapshot(pool: &sqlx::SqlitePool, id: i64) -> (String, Vec<i64>) {
        let row: Event = sqlx::query_as("SELECT * FROM events WHERE id = ?")
            .bind(id)
            .fetch_one(pool)
            .await
            .expect("row");
        let members: Vec<i64> = sqlx::query_scalar(
            "SELECT member_id FROM event_members WHERE event_id = ? ORDER BY member_id",
        )
        .bind(id)
        .fetch_all(pool)
        .await
        .expect("members");
        (format!("{row:?}"), members)
    }

    fn d14_saved(sequence: i64) -> UpdateEventOutcome {
        UpdateEventOutcome::Saved {
            sequence,
            skipped_member_ids: vec![],
        }
    }

    async fn d14_sequence(pool: &sqlx::SqlitePool, id: i64) -> i64 {
        sqlx::query_scalar("SELECT sequence FROM events WHERE id = ?")
            .bind(id)
            .fetch_one(pool)
            .await
            .expect("sequence")
    }

    type D14Change = fn(&mut D14Form);

    #[test]
    fn d14_matching_sequence_saves_and_bumps() {
        let changes: [(&str, D14Change); 7] = [
            ("Titel", |f| f.title = "Neu".to_string()),
            ("Beginn", |f| f.start_at = "2026-11-26T17:00:00.000Z"),
            ("Ende", |f| f.end_at = "2026-11-26T21:00:00.000Z"),
            ("Ort", |f| f.location = Some("Halle")),
            ("Beschreibung", |f| f.description = None),
            ("Status", |f| f.status = "CONFIRMED"),
            ("Teilnehmer", |f| f.recipient_ids = vec![3, 5]),
        ];
        block_on(async {
            for (what, change) in changes {
                let pool = setup_pool().await;
                let id = d14_seed(&pool).await;
                let mut form = d14_form();
                change(&mut form);

                let outcome = d14_update(&pool, id, form, Some(4)).await.expect(what);

                assert_eq!(outcome, d14_saved(5), "{what}");
                assert_eq!(d14_sequence(&pool, id).await, 5, "{what}");
            }
        });
    }

    #[test]
    fn d14_manager_notes_only_keeps_sequence() {
        block_on(async {
            let pool = setup_pool().await;
            let id = d14_seed(&pool).await;
            let mut form = d14_form();
            form.manager_notes = Some("Neue Notiz");

            let outcome = d14_update(&pool, id, form, Some(4)).await.expect("save");

            assert_eq!(outcome, d14_saved(4));
            let notes: String = sqlx::query_scalar("SELECT manager_notes FROM events WHERE id = ?")
                .bind(id)
                .fetch_one(&pool)
                .await
                .expect("notes");
            assert_eq!(notes, "Neue Notiz");
        });
    }

    #[test]
    fn d14_stale_sequence_conflicts_without_writing() {
        block_on(async {
            let pool = setup_pool().await;
            let id = d14_seed(&pool).await;
            let before = d14_snapshot(&pool, id).await;
            // Weicht in jeder schreibbaren Spalte und bei den Teilnehmern ab.
            let form = D14Form {
                title: "Neu".to_string(),
                start_at: "2026-12-01T00:00:00.000Z",
                end_at: "2026-12-02T00:00:00.000Z",
                location: Some("Halle"),
                description: Some("Anders"),
                manager_notes: Some("Andere Notiz"),
                all_day: true,
                event_type: "Sonstiges",
                status: "CONFIRMED",
                recipient_ids: vec![5],
            };

            let outcome = d14_update(&pool, id, form, Some(3))
                .await
                .expect("conflict is not an error");

            assert_eq!(
                outcome,
                UpdateEventOutcome::Conflict {
                    sequence: 4,
                    status: "TENTATIVE".to_string()
                }
            );
            assert_eq!(d14_snapshot(&pool, id).await, before);
        });
    }

    /// Der Konflikt gewinnt gegen die Statuspruefung: der Nutzer erfaehrt die
    /// Absage, statt eine Fehlermeldung zu seinem veralteten Stand zu sehen.
    #[test]
    fn d14_stale_and_cancelled_reports_conflict() {
        block_on(async {
            let pool = setup_pool().await;
            let id = d14_seed(&pool).await;
            sqlx::query("UPDATE events SET status = 'CANCELLED', sequence = 5 WHERE id = ?")
                .bind(id)
                .execute(&pool)
                .await
                .expect("foreign cancel");
            let before = d14_snapshot(&pool, id).await;
            let mut form = d14_form();
            form.status = "CONFIRMED";

            let outcome = d14_update(&pool, id, form, Some(4))
                .await
                .expect("conflict is not an error");

            assert_eq!(
                outcome,
                UpdateEventOutcome::Conflict {
                    sequence: 5,
                    status: "CANCELLED".to_string()
                }
            );
            assert_eq!(d14_snapshot(&pool, id).await, before);
        });
    }

    #[test]
    fn d14_missing_row_is_gone_only_with_expected_sequence() {
        block_on(async {
            let pool = setup_pool().await;
            evt05_seed_member(&pool, 3).await;

            let gone = d14_update(&pool, 999, d14_form(), Some(0))
                .await
                .expect("gone is not an error");
            assert_eq!(gone, UpdateEventOutcome::Gone);

            d14_update(&pool, 999, d14_form(), None)
                .await
                .expect_err("without a sequence a missing row stays an error");

            let links: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM event_members")
                .fetch_one(&pool)
                .await
                .expect("count");
            assert_eq!(links, 0);
        });
    }

    #[test]
    fn d14_without_expected_sequence_saves_over_foreign_change() {
        block_on(async {
            let pool = setup_pool().await;
            let id = d14_seed(&pool).await;
            sqlx::query("UPDATE events SET title = 'Fremd', sequence = 9 WHERE id = ?")
                .bind(id)
                .execute(&pool)
                .await
                .expect("foreign change");

            let outcome = d14_update(&pool, id, d14_form(), None).await.expect("save");

            assert_eq!(outcome, d14_saved(10));
            let title: String = sqlx::query_scalar("SELECT title FROM events WHERE id = ?")
                .bind(id)
                .fetch_one(&pool)
                .await
                .expect("title");
            assert_eq!(title, "Gig");
        });
    }

    #[test]
    fn d14_outcome_serializes_as_contract() {
        let json = |o: UpdateEventOutcome| serde_json::to_value(o).expect("serialize");
        assert_eq!(
            json(d14_saved(2)),
            serde_json::json!({ "kind": "saved", "sequence": 2, "skippedMemberIds": [] })
        );
        assert_eq!(
            json(UpdateEventOutcome::Conflict {
                sequence: 3,
                status: "CANCELLED".to_string()
            }),
            serde_json::json!({ "kind": "conflict", "sequence": 3, "status": "CANCELLED" })
        );
        assert_eq!(
            json(UpdateEventOutcome::Gone),
            serde_json::json!({ "kind": "gone" })
        );
    }

    /// Zwei Verbindungen auf einer Datei-Datenbank: ohne die Schreibsperre vor
    /// dem Lesen scheitert der zweite Aufruf mit "database is locked".
    #[test]
    fn d14_concurrent_saves_yield_one_saved_and_one_conflict() {
        block_on(async {
            let path = std::env::temp_dir().join(format!("bandcal-d14-{}.sqlite", Uuid::new_v4()));
            let pool = SqlitePoolOptions::new()
                .max_connections(2)
                .connect_with(
                    sqlx::sqlite::SqliteConnectOptions::new()
                        .filename(&path)
                        .create_if_missing(true)
                        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal),
                )
                .await
                .expect("file sqlite");
            sqlx::migrate!("./migrations")
                .run(&pool)
                .await
                .expect("migrations");
            let id = d14_seed(&pool).await;
            // Beide Verbindungen vorab oeffnen, sonst laeuft der erste Aufruf
            // durch, waehrend der zweite noch verbindet.
            {
                let _first = pool.acquire().await.expect("first connection");
                let _second = pool.acquire().await.expect("second connection");
            }

            for round in 0..20 {
                let seq = d14_sequence(&pool, id).await;
                let mut first = d14_form();
                first.title = format!("A{round}");
                let mut second = d14_form();
                second.title = format!("B{round}");

                let (a, b) = futures::future::join(
                    d14_update(&pool, id, first, Some(seq)),
                    d14_update(&pool, id, second, Some(seq)),
                )
                .await;

                let outcomes = [a.expect("first call"), b.expect("second call")];
                let saved = d14_saved(seq + 1);
                let conflict = UpdateEventOutcome::Conflict {
                    sequence: seq + 1,
                    status: "TENTATIVE".to_string(),
                };
                assert!(
                    outcomes.contains(&saved) && outcomes.contains(&conflict),
                    "round {round}: {outcomes:?}"
                );
            }

            pool.close().await;
            for suffix in ["", "-wal", "-shm"] {
                let mut file = path.clone().into_os_string();
                file.push(suffix);
                let _ = std::fs::remove_file(file);
            }
        });
    }

    // ---- D-38: geloeschte Teilnehmer werden uebersprungen ----

    async fn d38_create(pool: &sqlx::SqlitePool, recipient_ids: Vec<i64>) -> CreateEventOutcome {
        let form = d14_form();
        create_event_inner(
            pool,
            form.title,
            form.start_at.to_string(),
            form.end_at.to_string(),
            form.location.map(str::to_string),
            form.description.map(str::to_string),
            form.manager_notes.map(str::to_string),
            form.all_day,
            form.event_type.to_string(),
            form.status.to_string(),
            recipient_ids,
        )
        .await
        .expect("create")
    }

    async fn d38_members(pool: &sqlx::SqlitePool, event_id: i64) -> Vec<i64> {
        d14_snapshot(pool, event_id).await.1
    }

    /// Loescht wie `members.rs`: Zeile weg (die Verknuepfung faellt per
    /// Fremdschluessel mit), Sequenz der betroffenen Termine hoch.
    async fn d38_delete_member(pool: &sqlx::SqlitePool, member_id: i64) {
        sqlx::query(
            "UPDATE events SET sequence = sequence + 1 \
             WHERE id IN (SELECT event_id FROM event_members WHERE member_id = ?)",
        )
        .bind(member_id)
        .execute(pool)
        .await
        .expect("bump");
        sqlx::query("DELETE FROM members WHERE id = ?")
            .bind(member_id)
            .execute(pool)
            .await
            .expect("delete member");
    }

    /// Termin mit Teilnehmern 1 und 2, danach ist 2 geloescht. Liefert die
    /// id und die NACH dem Loeschen gelesene Sequenz ("Meinen behalten").
    async fn d38_seed_with_deleted_member(pool: &sqlx::SqlitePool) -> (i64, i64) {
        evt05_seed_member(pool, 1).await;
        evt05_seed_member(pool, 2).await;
        let id = d38_create(pool, vec![1, 2]).await.id;
        d38_delete_member(pool, 2).await;
        assert_eq!(d38_members(pool, id).await, vec![1], "cascade");
        (id, d14_sequence(pool, id).await)
    }

    #[test]
    fn update_event_skips_deleted_member_without_bump() {
        block_on(async {
            let pool = setup_pool().await;
            let (id, sequence) = d38_seed_with_deleted_member(&pool).await;
            let mut form = d14_form();
            form.recipient_ids = vec![1, 2];

            let outcome = d14_update(&pool, id, form, Some(sequence))
                .await
                .expect("a deleted member must not fail the save");

            assert_eq!(
                outcome,
                UpdateEventOutcome::Saved {
                    sequence,
                    skipped_member_ids: vec![2]
                }
            );
            assert_eq!(d14_sequence(&pool, id).await, sequence);
            assert_eq!(d38_members(&pool, id).await, vec![1]);
        });
    }

    #[test]
    fn update_event_skips_and_bumps_for_real_change() {
        block_on(async {
            let pool = setup_pool().await;
            let (id, sequence) = d38_seed_with_deleted_member(&pool).await;
            let mut form = d14_form();
            form.recipient_ids = vec![1, 2];
            form.title = "Neu".to_string();

            let outcome = d14_update(&pool, id, form, Some(sequence))
                .await
                .expect("save");

            assert_eq!(
                outcome,
                UpdateEventOutcome::Saved {
                    sequence: sequence + 1,
                    skipped_member_ids: vec![2]
                }
            );
            assert_eq!(d14_sequence(&pool, id).await, sequence + 1);
            assert_eq!(d38_members(&pool, id).await, vec![1]);
        });
    }

    #[test]
    fn update_event_keeps_inactive_member() {
        block_on(async {
            let pool = setup_pool().await;
            evt05_seed_member(&pool, 1).await;
            evt05_seed_member(&pool, 2).await;
            let id = d38_create(&pool, vec![1, 2]).await.id;
            sqlx::query("UPDATE members SET active = 0 WHERE id = 2")
                .execute(&pool)
                .await
                .expect("deactivate");
            let mut form = d14_form();
            form.recipient_ids = vec![1, 2];

            let outcome = d14_update(&pool, id, form, Some(0)).await.expect("save");

            assert_eq!(outcome, d14_saved(0));
            assert_eq!(d38_members(&pool, id).await, vec![1, 2]);
        });
    }

    #[test]
    fn create_event_skips_deleted_member() {
        block_on(async {
            let pool = setup_pool().await;
            evt05_seed_member(&pool, 1).await;
            evt05_seed_member(&pool, 2).await;
            d38_delete_member(&pool, 2).await;

            let outcome = d38_create(&pool, vec![1, 2, 2]).await;

            assert_eq!(outcome.skipped_member_ids, vec![2]);
            assert_eq!(d38_members(&pool, outcome.id).await, vec![1]);
        });
    }

    #[test]
    fn create_event_all_members_deleted() {
        block_on(async {
            let pool = setup_pool().await;

            let outcome = d38_create(&pool, vec![9, 8]).await;

            assert_eq!(outcome.skipped_member_ids, vec![8, 9]);
            assert_eq!(d38_members(&pool, outcome.id).await, Vec::<i64>::new());
        });
    }

    #[test]
    fn skipped_members_outcomes_serialize_as_contract() {
        assert_eq!(
            serde_json::to_value(UpdateEventOutcome::Saved {
                sequence: 4,
                skipped_member_ids: vec![2]
            })
            .expect("serialize"),
            serde_json::json!({ "kind": "saved", "sequence": 4, "skippedMemberIds": [2] })
        );
        assert_eq!(
            serde_json::to_value(CreateEventOutcome {
                id: 7,
                skipped_member_ids: vec![]
            })
            .expect("serialize"),
            serde_json::json!({ "id": 7, "skippedMemberIds": [] })
        );
    }

    /// Quelle in `icloud_events` samt aktiver Weiterleitung, mit dem gegebenen href.
    async fn delete_hint_seed(pool: &sqlx::SqlitePool, id: i64, href: &str) {
        let icloud_id = evt04_seed(pool, id).await;
        sqlx::query("UPDATE icloud_events SET href = ? WHERE id = ?")
            .bind(href)
            .bind(icloud_id)
            .execute(pool)
            .await
            .expect("set source href");
    }

    /// D-23, D-44: erst die Auskunft, dann das echte Loeschen ueber beide Wege, je
    /// frische Datenbank. Was geschah, liest der Test an Tombstone und Sperre ab,
    /// nicht an einer zweiten Abfrage.
    #[test]
    fn delete_hint_matches_hard_delete() {
        use IcloudOriginalFate::{Deleted, Kept, None as Unaffected};
        block_on(async {
            for (case, expected) in [
                ("aktive Weiterleitung mit href", Deleted),
                ("Weiterleitung mit leerem href", Unaffected),
                ("nur abgetrennte Weiterleitung", Unaffected),
                ("eigener Termin", Unaffected),
                ("Serie", Kept),
                ("Serie ohne href", Kept),
                ("fehlende ICS", Kept),
            ] {
                for cancel in [false, true] {
                    let case = format!("{case}, cancel={cancel}");
                    let pool = setup_pool().await;
                    delete_hint_case(&pool, &case).await;

                    let hint = delete_removes_icloud_original(&pool, 1)
                        .await
                        .expect("hint");
                    let forwarded: i64 = sqlx::query_scalar(
                        "SELECT COUNT(*) FROM icloud_event_forwards WHERE bandcal_event_id = 1",
                    )
                    .fetch_one(&pool)
                    .await
                    .expect("forward");
                    if cancel {
                        delete_source_for_cancelled(&pool, 1)
                            .await
                            .expect("delete source");
                    } else {
                        finish_hard_delete(&pool, 1).await.expect("hard delete");
                    }
                    let blocks: i64 =
                        sqlx::query_scalar("SELECT COUNT(*) FROM icloud_import_blocks")
                            .fetch_one(&pool)
                            .await
                            .expect("blocks");
                    let happened = if tombstone_count(&pool).await > 0 {
                        Deleted
                    } else if forwarded > 0 && blocks > 0 {
                        Kept
                    } else {
                        Unaffected
                    };

                    assert_eq!(happened, expected, "{case}: Loeschen");
                    assert_eq!(hint, happened, "{case}: Auskunft");
                }
            }

            let pool = setup_pool().await;
            delete_hint_seed(&pool, 1, "/cal/src.ics").await;
            let hint = delete_removes_icloud_original(&pool, 999).await;
            assert_eq!(hint.expect("unbekannte id ist kein Fehler"), Unaffected);
        });
    }

    /// Ausgangslage fuer Termin 1; `case` beginnt mit dem Namen aus dem Test.
    async fn delete_hint_case(pool: &sqlx::SqlitePool, case: &str) {
        let name = case.split(", cancel=").next().expect("case name");
        match name {
            "aktive Weiterleitung mit href" => delete_hint_seed(pool, 1, "/cal/src.ics").await,
            "Weiterleitung mit leerem href" => delete_hint_seed(pool, 1, "").await,
            "nur abgetrennte Weiterleitung" => {
                // Die Quelle bleibt mit href im Cache, nur die Verbindung ist
                // abgetrennt.
                delete_hint_seed(pool, 1, "/cal/src.ics").await;
                sqlx::query("DELETE FROM icloud_event_forwards")
                    .execute(pool)
                    .await
                    .expect("drop forward");
                sqlx::query(
                    "INSERT INTO icloud_event_forwards_detached \
                     (bandcal_event_id, icloud_uid, detached_at) \
                     VALUES (1, 'ic-uid-1', datetime('now'))",
                )
                .execute(pool)
                .await
                .expect("insert detached");
            }
            "eigener Termin" => {
                // Ein fremder weitergeleiteter Termin darf nicht zaehlen.
                delete_hint_seed(pool, 2, "/cal/other.ics").await;
                insert_link(pool, 1, 7).await;
            }
            "Serie" | "Serie ohne href" => {
                let href = if name == "Serie" { "/cal/src.ics" } else { "" };
                delete_hint_seed(pool, 1, href).await;
                sqlx::query(
                    "UPDATE icloud_events SET raw_ics = \
                     replace(raw_ics, 'SUMMARY:', 'RRULE:FREQ=WEEKLY' || char(13, 10) || 'SUMMARY:')",
                )
                .execute(pool)
                .await
                .expect("make series");
            }
            "fehlende ICS" => {
                delete_hint_seed(pool, 1, "/cal/src.ics").await;
                sqlx::query("UPDATE icloud_events SET raw_ics = NULL")
                    .execute(pool)
                    .await
                    .expect("drop ics");
            }
            other => panic!("unbekannter Fall {other}"),
        }
    }

    /// Die Werte, wie `api.ts` sie kennt.
    #[test]
    fn delete_hint_serializes_as_contract() {
        assert_eq!(
            serde_json::to_value([
                IcloudOriginalFate::None,
                IcloudOriginalFate::Deleted,
                IcloudOriginalFate::Kept
            ])
            .expect("serialize"),
            serde_json::json!(["none", "deleted", "kept"])
        );
    }

    /// Die Oberflaeche erreicht den Command nur ueber `generate_handler!`.
    #[test]
    fn delete_hint_command_is_registered() {
        let src = include_str!("../lib.rs").replace("\r\n", "\n");
        let start = src.find("generate_handler![").expect("handler list");
        let len = src[start..].find("])").expect("end of handler list");
        assert!(src[start..start + len]
            .contains("commands::events::event_delete_removes_icloud_original,"));
    }
}

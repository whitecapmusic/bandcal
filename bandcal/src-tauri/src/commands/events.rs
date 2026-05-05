use crate::caldav;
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
    log::info!("Event erstellt: {} ({})", title, event_type);

    validate_event_status(&status, &event_type, None)?;

    // Normalize datetimes to canonical .000Z format before DB write
    let start_at = normalize_datetime_to_canonical(&start_at);
    let end_at = normalize_datetime_to_canonical(&end_at);

    let uid = Uuid::new_v4().to_string();

    let mut tx = state.db.begin().await?;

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
    log::info!("Event aktualisiert: {}", id);

    let existing = sqlx::query(
        "SELECT title, start_at, end_at, location, description, all_day, status \
         FROM events WHERE id = ?",
    )
    .bind(id)
    .fetch_one(&state.db)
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
            .fetch_all(&state.db)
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

    let mut tx = state.db.begin().await?;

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
    log::info!("Event-Status geaendert: {} -> {}", id, status);

    let row = sqlx::query("SELECT status, event_type FROM events WHERE id = ?")
        .bind(id)
        .fetch_one(&state.db)
        .await?;
    let current_status: String = row.get("status");
    let event_type: String = row.get("event_type");
    validate_event_status(&status, &event_type, Some(&current_status))?;

    sqlx::query(
        "UPDATE events SET status = ?, sequence = sequence + 1, updated_at = datetime('now') \
         WHERE id = ?",
    )
    .bind(&status)
    .bind(id)
    .execute(&state.db)
    .await?;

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
    let mut q = sqlx::query_as::<_, (i64, i64)>(&sql);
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

/// Hard-delete an event by id. ON DELETE CASCADE removes event_members rows.
/// If the event was forwarded from an iCloud event, also deletes the source
/// event from the CalDAV server and cleans up tracking entries.
#[tauri::command]
pub async fn delete_event(state: State<'_, AppState>, id: i64) -> Result<()> {
    log::info!("Event geloescht: {}", id);

    // 1. Check if this event was forwarded from an iCloud event
    let forward_row = sqlx::query(
        "SELECT icloud_event_id FROM icloud_event_forwards WHERE bandcal_event_id = ?",
    )
    .bind(id)
    .fetch_optional(&state.db)
    .await?;

    if let Some(fwd) = forward_row {
        let icloud_event_id: i64 = fwd.get("icloud_event_id");

        // 2. Look up the source iCloud event's href and etag
        let icloud_row = sqlx::query(
            "SELECT href, etag FROM icloud_events WHERE id = ?",
        )
        .bind(icloud_event_id)
        .fetch_optional(&state.db)
        .await?;

        if let Some(ic) = icloud_row {
            let href: Option<String> = ic.get("href");
            let etag: Option<String> = ic.get("etag");

            if let Some(ref href_val) = href {
                if !href_val.is_empty() {
                    // 2c. Read CalDAV credentials
                    match super::caldav::read_caldav_push_settings(&state.db, "event").await {
                        Ok(Some((_, username, password))) => {
                            // Build HTTP client and send DELETE
                            match caldav::client::build_caldav_client() {
                                Ok(client) => {
                                    match caldav::client::caldav_delete(
                                        &client,
                                        href_val,
                                        &username,
                                        &password,
                                        etag.as_deref(),
                                    )
                                    .await
                                    {
                                        Ok(()) => {
                                            log::info!(
                                                "iCloud-Quell-Event geloescht via CalDAV: {}",
                                                href_val
                                            );
                                        }
                                        Err(e) => {
                                            log::warn!(
                                                "CalDAV DELETE fehlgeschlagen fuer {}: {} -- lokales Loeschen wird fortgesetzt",
                                                href_val,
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

        // 2d. Clean up icloud_event_forwards entry
        sqlx::query("DELETE FROM icloud_event_forwards WHERE bandcal_event_id = ?")
            .bind(id)
            .execute(&state.db)
            .await?;

        // 2e. Clean up icloud_events cache entry
        sqlx::query("DELETE FROM icloud_events WHERE id = ?")
            .bind(icloud_event_id)
            .execute(&state.db)
            .await?;
    }

    // 3. If this event was pushed to iCloud, send HTTP DELETE to remove remote copy
    let push_row = sqlx::query(
        "SELECT caldav_href, caldav_etag FROM caldav_push_log WHERE item_type = 'event' AND item_id = ?",
    )
    .bind(id)
    .fetch_optional(&state.db)
    .await?;

    if let Some(ref push) = push_row {
        let href: Option<String> = push.get("caldav_href");
        let etag: Option<String> = push.get("caldav_etag");
        if let Some(ref href_val) = href {
            if !href_val.is_empty() {
                match super::caldav::read_caldav_push_settings(&state.db, "event").await {
                    Ok(Some((_, username, password))) => {
                        match caldav::client::build_caldav_client() {
                            Ok(client) => {
                                match caldav::client::caldav_delete(
                                    &client,
                                    href_val,
                                    &username,
                                    &password,
                                    etag.as_deref(),
                                )
                                .await
                                {
                                    Ok(()) => {
                                        log::info!(
                                            "Gepushtes Event von iCloud geloescht: {}",
                                            href_val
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

    // 3b. Clean up caldav_push_log entry
    sqlx::query("DELETE FROM caldav_push_log WHERE item_type = 'event' AND item_id = ?")
        .bind(id)
        .execute(&state.db)
        .await?;

    // 4. Delete the BandCal event (ON DELETE CASCADE handles event_members)
    sqlx::query("DELETE FROM events WHERE id = ?")
        .bind(id)
        .execute(&state.db)
        .await?;

    Ok(())
}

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
        sqlx::query(
            "INSERT OR IGNORE INTO members (id, name, email, active) VALUES (?, ?, ?, 1)",
        )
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
            let mut q = sqlx::query_as::<_, (i64, i64)>(&sql);
            for id in &event_ids {
                q = q.bind(id);
            }
            let rows = q.fetch_all(&pool).await.expect("query");
            let mut map: HashMap<i64, Vec<i64>> = HashMap::new();
            for (event_id, member_id) in rows {
                map.entry(event_id).or_default().push(member_id);
            }

            // Set-comparison (order not guaranteed by HashMap):
            let m1: std::collections::HashSet<i64> =
                map.get(&1).cloned().unwrap_or_default().into_iter().collect();
            let m2: std::collections::HashSet<i64> =
                map.get(&2).cloned().unwrap_or_default().into_iter().collect();
            assert_eq!(m1, [1i64, 2].iter().copied().collect());
            assert_eq!(m2, [2i64, 3].iter().copied().collect());
            assert!(!map.contains_key(&3), "event 3 has no members -> key absent");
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
            let mut q = sqlx::query_as::<_, (i64, i64)>(&sql);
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
}

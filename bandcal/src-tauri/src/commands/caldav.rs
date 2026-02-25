use crate::caldav;
use crate::{
    db::AppState,
    error::{AppError, Result},
};
use sqlx::Row;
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

/// Result of a CalDAV sync operation (camelCase for frontend).
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncCaldavResponse {
    pub synced: usize,
    pub deleted: usize,
    pub errors: Vec<String>,
}

// ---------------------------------------------------------------------------
// Internal sync logic (shared by sync_caldav command and select_caldav_calendar)
// ---------------------------------------------------------------------------

pub async fn sync_caldav_inner(db: &sqlx::SqlitePool) -> Result<SyncCaldavResponse> {
    // Read CalDAV settings
    let row = sqlx::query(
        "SELECT caldav_connected, caldav_server_url, caldav_calendar_path, \
         caldav_username, caldav_password FROM settings WHERE id = 1",
    )
    .fetch_one(db)
    .await?;

    let connected: i64 = row.get("caldav_connected");
    if connected == 0 {
        return Ok(SyncCaldavResponse {
            synced: 0,
            deleted: 0,
            errors: vec![],
        });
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
        });
    }

    // Calculate time range: 7 days ago to 1 year from now
    let now = chrono::Utc::now();
    let start = now - chrono::Duration::days(7);
    let end = now + chrono::Duration::days(365);

    let start_utc = start.format("%Y%m%dT%H%M%SZ").to_string();
    let end_utc = end.format("%Y%m%dT%H%M%SZ").to_string();

    // Construct full calendar URL
    let calendar_url = format!("{}{}", server_url.trim_end_matches('/'), calendar_path);

    // Build CalDAV client
    let client = caldav::client::build_caldav_client().map_err(AppError::Other)?;

    // Fetch events
    let events = match caldav::client::fetch_events(
        &client,
        &calendar_url,
        &username,
        &password,
        &start_utc,
        &end_utc,
    )
    .await
    {
        Ok(evts) => evts,
        Err(e) => {
            // On 401 error: mark connection as faulty
            if e.contains("401") || e.contains("ungueltig") || e.contains("Passwort") {
                let _ = sqlx::query("UPDATE settings SET caldav_last_test_ok = 0 WHERE id = 1")
                    .execute(db)
                    .await;
            }
            return Err(AppError::Other(e));
        }
    };

    let mut synced = 0usize;
    let mut errors: Vec<String> = Vec::new();

    // Upsert each event into icloud_events table
    for event in &events {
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

    // Delete cached events whose start_at < 30 days ago (cleanup)
    let cutoff = (now - chrono::Duration::days(30)).to_rfc3339();
    let delete_result = sqlx::query("DELETE FROM icloud_events WHERE start_at < ?")
        .bind(&cutoff)
        .execute(db)
        .await;

    let deleted = match delete_result {
        Ok(r) => r.rows_affected() as usize,
        Err(e) => {
            errors.push(format!("Cleanup-Fehler: {}", e));
            0
        }
    };

    Ok(SyncCaldavResponse {
        synced,
        deleted,
        errors,
    })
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
    // Save URL/username/password to settings immediately
    sqlx::query(
        "UPDATE settings SET caldav_url = ?, caldav_username = ?, caldav_password = ? WHERE id = 1",
    )
    .bind(&caldav_url)
    .bind(&username)
    .bind(&password)
    .execute(&state.db)
    .await?;

    // Create CalDAV client
    let client = caldav::client::build_caldav_client().map_err(AppError::Other)?;

    // Run discovery
    let discovery = caldav::client::discover(&client, &caldav_url, &username, &password)
        .await
        .map_err(AppError::Other)?;

    // Save discovery results
    sqlx::query(
        "UPDATE settings SET caldav_server_url = ?, caldav_principal_path = ? WHERE id = 1",
    )
    .bind(&discovery.calendar_home_url)
    .bind(&discovery.principal_path)
    .execute(&state.db)
    .await?;

    // List calendars
    let calendars =
        caldav::client::list_calendars(&client, &discovery.calendar_home_url, &username, &password)
            .await
            .map_err(AppError::Other)?;

    // Update test metadata
    let now = chrono::Utc::now().to_rfc3339();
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

    Ok(response)
}

/// Select a CalDAV calendar: clear old cache if switching, persist selection, trigger immediate sync.
#[tauri::command]
pub async fn select_caldav_calendar(
    state: State<'_, AppState>,
    calendar_path: String,
    calendar_name: String,
) -> Result<()> {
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

    // Trigger immediate sync of the selected calendar
    let _ = sync_caldav_inner(&state.db).await;

    Ok(())
}

/// Disconnect CalDAV: clear all cached data and reset settings.
#[tauri::command]
pub async fn disconnect_caldav(state: State<'_, AppState>) -> Result<()> {
    // Clear cached events and forwards
    sqlx::query("DELETE FROM icloud_events")
        .execute(&state.db)
        .await?;
    sqlx::query("DELETE FROM icloud_event_forwards")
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
    sync_caldav_inner(&state.db).await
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
    let cutoff = (chrono::Utc::now() - chrono::Duration::days(7)).to_rfc3339();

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
    // Read current iCloud event data for the snapshot
    let row = sqlx::query(
        "SELECT etag, title, start_at, end_at, location, description FROM icloud_events WHERE id = ?"
    )
    .bind(icloud_event_id)
    .fetch_optional(&state.db)
    .await?;

    let row = row.ok_or_else(|| {
        AppError::Other(format!("iCloud-Event {} nicht gefunden", icloud_event_id))
    })?;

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
    .execute(&state.db)
    .await?;

    Ok(())
}

/// Check for changes in iCloud source events that have been forwarded.
/// Compares current iCloud event fields against the snapshot stored at forward time.
#[tauri::command]
pub async fn check_icloud_changes(state: State<'_, AppState>) -> Result<Vec<ICloudChangeInfo>> {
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

    Ok(changes)
}

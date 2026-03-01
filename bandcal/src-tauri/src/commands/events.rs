use crate::{db::AppState, error::Result};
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

/// Update an existing event. Increments SEQUENCE. Never modifies uid.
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

    let mut tx = state.db.begin().await?;

    sqlx::query(
        "UPDATE events SET title = ?, start_at = ?, end_at = ?, location = ?, description = ?, \
         manager_notes = ?, all_day = ?, event_type = ?, status = ?, sequence = sequence + 1, updated_at = datetime('now') \
         WHERE id = ?",
    )
    .bind(&title)
    .bind(&start_at)
    .bind(&end_at)
    .bind(&location)
    .bind(&description)
    .bind(&manager_notes)
    .bind(if all_day { 1i64 } else { 0i64 })
    .bind(&event_type)
    .bind(&status)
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

/// Hard-delete an event by id. ON DELETE CASCADE removes event_members rows.
#[tauri::command]
pub async fn delete_event(state: State<'_, AppState>, id: i64) -> Result<()> {
    log::info!("Event geloescht: {}", id);

    sqlx::query("DELETE FROM events WHERE id = ?")
        .bind(id)
        .execute(&state.db)
        .await?;

    Ok(())
}

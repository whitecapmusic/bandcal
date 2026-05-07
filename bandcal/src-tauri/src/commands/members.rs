use crate::commands::settings::is_valid_email;
use crate::{
    db::AppState,
    error::{AppError, Result},
};
use tauri::State;

/// Mirrors the `members` table schema.
/// tags is stored as a JSON string e.g. '["tag1","tag2"]'.
#[derive(Debug, serde::Serialize, serde::Deserialize, sqlx::FromRow)]
pub struct Member {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub role: String,
    pub instrument: Option<String>,
    pub tags: Option<String>,
    pub active: i64,
    pub created_at: String,
    pub updated_at: String,
}

/// List all members ordered by name.
#[tauri::command]
pub async fn list_members(state: State<'_, AppState>) -> Result<Vec<Member>> {
    let members = sqlx::query_as::<_, Member>(
        "SELECT id, name, email, role, instrument, tags, active, created_at, updated_at \
         FROM members ORDER BY name ASC",
    )
    .fetch_all(&state.db)
    .await?;

    Ok(members)
}

/// Create a new member. Returns the new row's id.
#[tauri::command]
pub async fn create_member(
    state: State<'_, AppState>,
    name: String,
    email: String,
    role: String,
    instrument: Option<String>,
    tags: Option<String>,
) -> Result<i64> {
    if !is_valid_email(&email) {
        return Err(AppError::Other(
            "Ungültige E-Mail-Adresse — bitte prüfen Sie das Format".to_string(),
        ));
    }
    let result = sqlx::query(
        "INSERT INTO members (name, email, role, instrument, tags) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(&name)
    .bind(&email)
    .bind(&role)
    .bind(&instrument)
    .bind(&tags)
    .execute(&state.db)
    .await?;

    Ok(result.last_insert_rowid())
}

/// Update an existing member by id.
#[tauri::command]
pub async fn update_member(
    state: State<'_, AppState>,
    id: i64,
    name: String,
    email: String,
    role: String,
    instrument: Option<String>,
    tags: Option<String>,
) -> Result<()> {
    if !is_valid_email(&email) {
        return Err(AppError::Other(
            "Ungültige E-Mail-Adresse — bitte prüfen Sie das Format".to_string(),
        ));
    }
    sqlx::query(
        "UPDATE members SET name = ?, email = ?, role = ?, instrument = ?, tags = ?, \
         updated_at = datetime('now') WHERE id = ?",
    )
    .bind(&name)
    .bind(&email)
    .bind(&role)
    .bind(&instrument)
    .bind(&tags)
    .bind(id)
    .execute(&state.db)
    .await?;

    Ok(())
}

/// Toggle the active state of a member by id.
/// active: bool — true = 1 (active), false = 0 (inactive)
#[tauri::command]
pub async fn toggle_member_active(state: State<'_, AppState>, id: i64, active: bool) -> Result<()> {
    let active_int: i64 = if active { 1 } else { 0 };

    sqlx::query("UPDATE members SET active = ?, updated_at = datetime('now') WHERE id = ?")
        .bind(active_int)
        .bind(id)
        .execute(&state.db)
        .await?;

    Ok(())
}

/// Delete a member and all associated data (feeds, blockers, event_members, send log).
/// Uses manual deletion in a transaction because PRAGMA foreign_keys is not enabled.
#[tauri::command]
pub async fn delete_member(state: State<'_, AppState>, id: i64) -> Result<()> {
    let mut tx = state.db.begin().await?;

    // Delete in dependency order: most dependent first
    sqlx::query("DELETE FROM event_send_log WHERE member_id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM event_members WHERE member_id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM blockers WHERE member_id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM member_feeds WHERE member_id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM members WHERE id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;
    Ok(())
}

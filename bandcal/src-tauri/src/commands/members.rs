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

/// Hard-deletes a member after rejecting the call if open REQUEST mails exist
/// (CANCEL must be sent via the event-edit-modal removal path first).
/// Uses manual deletion in a transaction because PRAGMA foreign_keys is not enabled.
#[tauri::command]
pub async fn delete_member(state: State<'_, AppState>, id: i64) -> Result<()> {
    delete_member_inner(&state.db, id).await
}

/// Inner implementation for `delete_member` — testable via in-memory SQLite.
///
/// Per BEH01/BEH02 (.planning/todos/pending/59 + 60):
/// - **BEH01 Guard:** Refuses the delete when the member still has rows in
///   `event_send_log` with `method='REQUEST' AND status='sent'`. This preserves
///   the audit trail required by `mail.rs` CANCEL-detection JOIN — the user must
///   first remove the member from the affected events (which sends CANCEL mails
///   automatically) before hard-deleting.
/// - **BEH02 SEQUENCE bump:** Increments `events.sequence` (and refreshes
///   `events.updated_at`) for every event the member is attached to, BEFORE the
///   `event_members` rows are deleted. This satisfies RFC 5545 §3.8.7.4 — any
///   future ICS export of those events advertises a higher SEQUENCE than any
///   prior REQUEST/CANCEL mail, so calendar clients accept the update.
///
/// All steps run inside a single transaction — on any error the entire op rolls
/// back (no partial state).
async fn delete_member_inner(db: &sqlx::SqlitePool, id: i64) -> Result<()> {
    let mut tx = db.begin().await?;

    // (a) Guard (BEH01): refuse if any open REQUEST send-log rows exist.
    let open_requests: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM event_members em \
         JOIN event_send_log esl \
           ON esl.event_id = em.event_id AND esl.member_id = em.member_id \
         WHERE em.member_id = ? AND esl.method = 'REQUEST' AND esl.status = 'sent'",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if open_requests > 0 {
        // Early-return drops `tx` and rolls back implicitly (matches the
        // convention used in `update_event_status_inner` in events.rs).
        return Err(AppError::Other(
            "Mitglied hat offene Einladungen. Bitte zuerst aus betroffenen Events entfernen (CANCEL-Mail wird automatisch verschickt) und dann loeschen.".to_string(),
        ));
    }

    // (b) SEQUENCE bump (BEH02): MUST run BEFORE the `event_members` DELETE
    // below — otherwise the subquery returns zero rows.
    sqlx::query(
        "UPDATE events SET sequence = sequence + 1, updated_at = datetime('now') \
         WHERE id IN (SELECT DISTINCT event_id FROM event_members WHERE member_id = ?)",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;

    // (c) Existing DELETEs in dependency order: most dependent first.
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

use crate::{db::AppState, error::Result};
use tauri::State;

// ---------------------------------------------------------------------------
// Structs
// ---------------------------------------------------------------------------

/// A single conflict: one member blocked by one blocker during the queried window.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictInfo {
    pub member_id: i64,
    pub member_name: String,
    pub blocker_title: String,
}

/// Aggregate event counts by status for the dashboard.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardStats {
    pub total: i64,
    pub options: i64,
    pub negotiating: i64,
    pub confirmed: i64,
    pub cancelled: i64,
}

/// Conflict data for a batch of events (maps event_id to conflicting member+blocker).
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EventConflict {
    pub event_id: i64,
    pub member_id: i64,
    pub member_name: String,
    pub blocker_title: String,
}

// ---------------------------------------------------------------------------
// Tauri commands
// ---------------------------------------------------------------------------

/// Normalize a datetime string so that SQLite lexicographic comparison works reliably.
///
/// Both `2026-02-28T11:00:00.000Z` (JS toISOString) and `2026-02-27T23:00:00+00:00`
/// (chrono to_rfc3339) represent valid UTC, but their suffixes differ in ASCII sort order.
/// We parse and re-format to a canonical `YYYY-MM-DDTHH:MM:SS.000Z` form so that SQLite
/// string comparisons produce correct chronological ordering.
fn normalize_datetime(s: &str) -> String {
    use chrono::DateTime;
    // Try RFC 3339 (covers both +00:00 and Z variants)
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return dt.to_utc().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    }
    // Fallback: return as-is (best effort)
    s.to_string()
}

/// Check if any of the given members have blockers overlapping [start_at, end_at).
///
/// Returns one ConflictInfo row per (member, blocker) overlap.
/// - Does NOT apply a recency cutoff — historical conflicts are shown.
/// - Does NOT filter by role — callers decide what roles to query.
/// - Returns empty Vec immediately if member_ids is empty.
#[tauri::command]
pub async fn check_conflicts(
    state: State<'_, AppState>,
    start_at: String,
    end_at: String,
    member_ids: Vec<i64>,
) -> Result<Vec<ConflictInfo>> {
    if member_ids.is_empty() {
        return Ok(Vec::new());
    }

    use sqlx::Row;

    // Normalize input datetimes to canonical UTC format so that SQLite lexicographic
    // comparison works correctly regardless of whether blocker dates use +00:00 or .000Z.
    let start_at_norm = normalize_datetime(&start_at);
    let end_at_norm = normalize_datetime(&end_at);

    // Build IN-list placeholders manually (sqlx does not support Vec binding for IN)
    let placeholders: String = member_ids
        .iter()
        .enumerate()
        .map(|(i, _)| {
            if i == 0 {
                "?".to_string()
            } else {
                ",?".to_string()
            }
        })
        .collect();

    // Use REPLACE to normalize stored blocker dates at query time so both formats compare correctly.
    let query_str = format!(
        "SELECT DISTINCT m.id AS member_id, m.name AS member_name, b.title AS blocker_title \
         FROM members m \
         JOIN blockers b ON b.member_id = m.id \
         WHERE m.id IN ({}) \
           AND REPLACE(b.start_at, '+00:00', '.000Z') < ? \
           AND REPLACE(b.end_at, '+00:00', '.000Z') > ? \
           AND m.active = 1",
        placeholders
    );

    let mut q = sqlx::query(&query_str);
    for id in &member_ids {
        q = q.bind(*id);
    }
    q = q.bind(&end_at_norm);
    q = q.bind(&start_at_norm);

    let rows = q.fetch_all(&state.db).await?;

    Ok(rows
        .into_iter()
        .map(|r| ConflictInfo {
            member_id: r.get("member_id"),
            member_name: r.get("member_name"),
            blocker_title: r.get("blocker_title"),
        })
        .collect())
}

/// Return aggregate event counts grouped by status.
///
/// Used by the dashboard to display overview numbers.
#[tauri::command]
pub async fn get_dashboard_stats(state: State<'_, AppState>) -> Result<DashboardStats> {
    use sqlx::Row;

    let row = sqlx::query(
        "SELECT \
           COUNT(*) AS total, \
           COALESCE(SUM(CASE WHEN status = 'TENTATIVE'    THEN 1 ELSE 0 END), 0) AS options, \
           COALESCE(SUM(CASE WHEN status = 'NEGOTIATING'  THEN 1 ELSE 0 END), 0) AS negotiating, \
           COALESCE(SUM(CASE WHEN status = 'CONFIRMED'    THEN 1 ELSE 0 END), 0) AS confirmed, \
           COALESCE(SUM(CASE WHEN status = 'CANCELLED'    THEN 1 ELSE 0 END), 0) AS cancelled \
         FROM events",
    )
    .fetch_one(&state.db)
    .await?;

    Ok(DashboardStats {
        total: row.get::<i64, _>("total"),
        options: row.get::<i64, _>("options"),
        negotiating: row.get::<i64, _>("negotiating"),
        confirmed: row.get::<i64, _>("confirmed"),
        cancelled: row.get::<i64, _>("cancelled"),
    })
}

/// Return conflict data for a batch of event IDs in one query.
///
/// Only considers non-Manager active members who are listed as event members.
/// Returns empty Vec immediately if event_ids is empty.
#[tauri::command]
pub async fn get_conflicts_for_events(
    state: State<'_, AppState>,
    event_ids: Vec<i64>,
) -> Result<Vec<EventConflict>> {
    if event_ids.is_empty() {
        return Ok(Vec::new());
    }

    use sqlx::Row;

    // Build IN-list placeholders
    let placeholders: String = event_ids
        .iter()
        .enumerate()
        .map(|(i, _)| {
            if i == 0 {
                "?".to_string()
            } else {
                ",?".to_string()
            }
        })
        .collect();

    // Use REPLACE to normalize both blocker and event date formats so that SQLite
    // lexicographic comparison works correctly ('+00:00' vs '.000Z' suffix mismatch).
    let query_str = format!(
        "SELECT DISTINCT \
           em.event_id, \
           m.id AS member_id, \
           m.name AS member_name, \
           b.title AS blocker_title \
         FROM members m \
         JOIN event_members em ON em.member_id = m.id \
         JOIN blockers b ON b.member_id = m.id \
         JOIN events e ON e.id = em.event_id \
         WHERE em.event_id IN ({}) \
           AND REPLACE(b.start_at, '+00:00', '.000Z') < REPLACE(e.end_at, '+00:00', '.000Z') \
           AND REPLACE(b.end_at, '+00:00', '.000Z') > REPLACE(e.start_at, '+00:00', '.000Z') \
           AND m.active = 1 \
           AND m.role != 'Manager'",
        placeholders
    );

    let mut q = sqlx::query(&query_str);
    for id in &event_ids {
        q = q.bind(*id);
    }

    let rows = q.fetch_all(&state.db).await?;

    Ok(rows
        .into_iter()
        .map(|r| EventConflict {
            event_id: r.get("event_id"),
            member_id: r.get("member_id"),
            member_name: r.get("member_name"),
            blocker_title: r.get("blocker_title"),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalize_datetime_z_suffix() {
        let result = normalize_datetime("2026-03-15T18:00:00.000Z");
        assert_eq!(result, "2026-03-15T18:00:00.000Z");
    }

    #[test]
    fn test_normalize_datetime_offset_suffix() {
        let result = normalize_datetime("2026-02-27T23:00:00+00:00");
        assert_eq!(result, "2026-02-27T23:00:00.000Z");
    }

    #[test]
    fn test_normalize_datetime_positive_offset() {
        // +01:00 should convert to UTC
        let result = normalize_datetime("2026-03-15T19:00:00+01:00");
        assert_eq!(result, "2026-03-15T18:00:00.000Z");
    }

    #[test]
    fn test_normalize_datetime_fallback() {
        // Invalid format returns as-is
        let result = normalize_datetime("not-a-date");
        assert_eq!(result, "not-a-date");
    }
}

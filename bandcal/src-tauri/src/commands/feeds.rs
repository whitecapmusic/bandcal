use crate::{
    db::AppState,
    error::{AppError, Result},
};
use tauri::State;

/// Mirrors the `member_feeds` table schema.
#[derive(Debug, serde::Serialize, sqlx::FromRow)]
pub struct MemberFeed {
    pub id: i64,
    pub member_id: i64,
    pub url: String,
    pub label: String,
    pub enabled: i64,
    pub last_synced_at: Option<String>,
    pub event_count: Option<i64>,
    pub last_error: Option<String>,
    pub filter_mode: String, // 'all_day' | 'all'
}

/// Result returned from feed URL validation.
#[derive(Debug, serde::Serialize)]
pub struct FeedValidationResult {
    pub url: String,
    pub event_count: usize,
    pub converted: bool,
}

/// Validate a feed URL: normalize webcal→https, fetch, parse ICS, return event count.
/// Does not access the database.
#[tauri::command]
pub async fn validate_feed(url: String) -> Result<FeedValidationResult> {
    use icalendar::{Calendar, CalendarComponent};

    // Normalize webcal:// to https://
    let converted = url.starts_with("webcal://");
    let normalized = if converted {
        url.replacen("webcal://", "https://", 1)
    } else {
        url.clone()
    };

    log::info!("Feed-Validierung: {}", normalized);

    // SSRF guard (K-6): only public HTTPS hosts — reject loopback/metadata/intranet.
    crate::net_safety::validate_public_feed_url(&normalized)
        .await
        .map_err(AppError::Other)?;

    // Build a redirect-aware, SSRF-guarded client.
    let client = crate::net_safety::build_guarded_client().map_err(AppError::Other)?;

    // Fetch the feed URL
    let response = client
        .get(&normalized)
        .header("User-Agent", "BandCal/1.0")
        .send()
        .await
        .map_err(|e| AppError::Other(format!("Feed-Abruf fehlgeschlagen: {}", e)))?;

    if !response.status().is_success() {
        return Err(AppError::Other(format!(
            "Feed-Server antwortete mit Fehler: {}",
            response.status()
        )));
    }

    let body = crate::caldav::client::read_body_capped(
        response,
        crate::caldav::client::MAX_HTTP_BODY_BYTES,
    )
    .await
    .map_err(AppError::Other)?;

    // Parse the ICS body
    let calendar: Calendar = body
        .parse()
        .map_err(|_| AppError::Other("Ungultiges ICS-Format".to_string()))?;

    // Count VEVENT components
    let event_count = calendar
        .components
        .iter()
        .filter(|c| matches!(c, CalendarComponent::Event(_)))
        .count();

    log::info!("Feed validiert: {} Events", event_count);

    Ok(FeedValidationResult {
        url: normalized,
        event_count,
        converted,
    })
}

/// Add a feed URL for a member. Returns the new feed row id.
#[tauri::command]
pub async fn add_member_feed(
    state: State<'_, AppState>,
    member_id: i64,
    url: String,
    label: String,
) -> Result<i64> {
    log::info!("Feed hinzugefuegt fuer Member {}: {}", member_id, url);

    let result = sqlx::query("INSERT INTO member_feeds (member_id, url, label) VALUES (?, ?, ?)")
        .bind(member_id)
        .bind(&url)
        .bind(&label)
        .execute(&state.db)
        .await?;

    Ok(result.last_insert_rowid())
}

/// List all feeds for a member ordered by id.
#[tauri::command]
pub async fn list_member_feeds(
    state: State<'_, AppState>,
    member_id: i64,
) -> Result<Vec<MemberFeed>> {
    let feeds = sqlx::query_as::<_, MemberFeed>(
        "SELECT id, member_id, url, label, enabled, last_synced_at, event_count, last_error, filter_mode \
         FROM member_feeds WHERE member_id = ? ORDER BY id ASC"
    )
    .bind(member_id)
    .fetch_all(&state.db)
    .await?;

    Ok(feeds)
}

/// Toggle the enabled state of a feed.
#[tauri::command]
pub async fn toggle_member_feed(
    state: State<'_, AppState>,
    feed_id: i64,
    enabled: bool,
) -> Result<()> {
    let enabled_int: i64 = if enabled { 1 } else { 0 };

    sqlx::query("UPDATE member_feeds SET enabled = ? WHERE id = ?")
        .bind(enabled_int)
        .bind(feed_id)
        .execute(&state.db)
        .await?;

    Ok(())
}

/// Delete a feed by id and clean up its imported blockers.
/// After deletion, re-syncs remaining feeds for the member to restore their blockers.
#[tauri::command]
pub async fn delete_member_feed(state: State<'_, AppState>, feed_id: i64) -> Result<()> {
    use sqlx::Row;

    log::info!("Feed geloescht: {}, re-sync verbleibender Feeds", feed_id);

    // Find the member_id before deleting so we can clean up orphaned blockers
    let member_id: Option<i64> =
        sqlx::query_scalar("SELECT member_id FROM member_feeds WHERE id = ?")
            .bind(feed_id)
            .fetch_optional(&state.db)
            .await?;

    // Delete the feed row
    sqlx::query("DELETE FROM member_feeds WHERE id = ?")
        .bind(feed_id)
        .execute(&state.db)
        .await?;

    if let Some(mid) = member_id {
        // Remove ALL feed-sourced blockers for this member (we'll restore from remaining feeds)
        sqlx::query("DELETE FROM blockers WHERE member_id = ? AND source = 'feed'")
            .bind(mid)
            .execute(&state.db)
            .await?;

        // Query remaining enabled feeds for this member
        let rows = sqlx::query(
            "SELECT mf.member_id, mf.url, mf.filter_mode, m.name as member_name \
             FROM member_feeds mf \
             JOIN members m ON m.id = mf.member_id \
             WHERE mf.enabled = 1 AND mf.member_id = ?",
        )
        .bind(mid)
        .fetch_all(&state.db)
        .await?;

        let remaining_feeds: Vec<super::blockers::FeedRow> = rows
            .into_iter()
            .map(|r| super::blockers::FeedRow {
                member_id: r.get("member_id"),
                url: r.get("url"),
                filter_mode: r.get("filter_mode"),
                member_name: r.get("member_name"),
            })
            .collect();

        // Re-sync each remaining feed sequentially to restore their blockers
        for feed in &remaining_feeds {
            match super::blockers::sync_member_feed_inner(&state.db, feed).await {
                Ok(count) => log::info!(
                    "Re-sync Feed {}: {} Blocker wiederhergestellt",
                    feed.url,
                    count
                ),
                Err(e) => log::warn!("Re-sync Feed {} fehlgeschlagen: {}", feed.url, e),
            }
        }
    }

    Ok(())
}

/// Update the filter_mode of a feed ('all_day' | 'all').
#[tauri::command]
pub async fn update_member_feed_filter(
    state: State<'_, AppState>,
    feed_id: i64,
    filter_mode: String,
) -> Result<()> {
    sqlx::query("UPDATE member_feeds SET filter_mode = ? WHERE id = ?")
        .bind(&filter_mode)
        .bind(feed_id)
        .execute(&state.db)
        .await?;

    Ok(())
}

use crate::{
    db::AppState,
    error::{AppError, Result},
};
use std::sync::atomic::Ordering;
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

    // Normalize webcal://webcals:// to https:// (FEED-08, shared module --
    // ersetzt die frühere Inline-Logik hier, die nur lowercase "webcal://"
    // kannte und "webcals://" gar nicht behandelte, AUD-059).
    let normalized = crate::feed_url::normalize_feed_url(&url);
    let converted = normalized != url;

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

    // H-4: the destructive part — deleting the feed row and wiping this member's
    // feed-sourced blockers — must be atomic. Previously both DELETEs ran
    // directly on the pool, so a failure after the first left an inconsistent
    // state (feed gone but its blockers orphaned). Wrap the member lookup, both
    // DELETEs, and the remaining-feeds read in a single transaction so the
    // remaining-feeds snapshot already excludes the just-deleted feed.
    let mut tx = state.db.begin().await?;

    // Find the member_id before deleting so we can clean up orphaned blockers.
    let member_id: Option<i64> =
        sqlx::query_scalar("SELECT member_id FROM member_feeds WHERE id = ?")
            .bind(feed_id)
            .fetch_optional(&mut *tx)
            .await?;

    // Delete the feed row.
    sqlx::query("DELETE FROM member_feeds WHERE id = ?")
        .bind(feed_id)
        .execute(&mut *tx)
        .await?;

    let remaining_feeds: Vec<super::blockers::FeedRow> = if let Some(mid) = member_id {
        // Remove ALL feed-sourced blockers for this member (we'll restore from
        // the remaining feeds below).
        sqlx::query("DELETE FROM blockers WHERE member_id = ? AND source = 'feed'")
            .bind(mid)
            .execute(&mut *tx)
            .await?;

        // Query remaining enabled feeds for this member (within the tx → excludes
        // the deleted feed).
        let rows = sqlx::query(
            "SELECT mf.id, mf.member_id, mf.url, mf.filter_mode, m.name as member_name \
             FROM member_feeds mf \
             JOIN members m ON m.id = mf.member_id \
             WHERE mf.enabled = 1 AND mf.member_id = ?",
        )
        .bind(mid)
        .fetch_all(&mut *tx)
        .await?;

        rows.into_iter()
            .map(|r| super::blockers::FeedRow {
                id: r.get("id"),
                member_id: r.get("member_id"),
                url: r.get("url"),
                filter_mode: r.get("filter_mode"),
                member_name: r.get("member_name"),
            })
            .collect()
    } else {
        Vec::new()
    };

    // Commit the deletion before re-syncing. `sync_member_feed_inner` hits the
    // network and does its own pool writes, so it cannot share this tx; and a
    // partial re-sync (some feeds restored, one failing) must NOT roll back the
    // already-correct deletion.
    tx.commit().await?;

    // Re-sync each remaining feed sequentially to restore their blockers
    // (best-effort, post-commit). H-4: re-sync failures were previously only
    // `log::warn!`-ed while the command returned Ok(()), silently leaving the
    // member with missing blockers. Aggregate failures and surface them.
    //
    // SYNC-05/W3-Ruling: das Loeschen selbst (oben) bleibt guard-frei, damit es
    // auch waehrend eines laufenden Voll-Syncs funktioniert. NUR der Post-Commit-
    // Re-Sync-Loop wird gegen einen laufenden Sync serialisiert (AUD-021) --
    // laeuft bereits ein Sync, wird der Re-Sync komplett uebersprungen statt
    // interleaved gegen dieselben blockers-Zeilen zu schreiben; die Sperrtermine
    // werden beim naechsten Sync ohnehin wiederhergestellt.
    let mut resync_errors: Vec<String> = Vec::new();
    match state.try_begin_cancellable() {
        Some(_guard) => {
            for feed in &remaining_feeds {
                // Cancel-Check pro Feed (Idiom aus blockers.rs sync_all_feeds_inner).
                if state.sync_cancel.load(Ordering::SeqCst) {
                    log::info!("Re-sync nach Feed-Loeschung abgebrochen durch Benutzer");
                    break;
                }
                match super::blockers::sync_member_feed_inner(&state.db, feed).await {
                    Ok(count) => log::info!(
                        "Re-sync Feed {}: {} Blocker wiederhergestellt",
                        feed.url,
                        count
                    ),
                    Err(e) => {
                        log::warn!("Re-sync Feed {} fehlgeschlagen: {}", feed.url, e);
                        resync_errors.push(format!("{}: {}", feed.url, e));
                    }
                }
            }
        }
        None => {
            if !remaining_feeds.is_empty() {
                log::info!(
                    "Feed geloescht, Re-Sync uebersprungen -- es laeuft bereits ein Sync (Sperrtermine werden beim naechsten Sync wiederhergestellt)"
                );
            }
        }
    }

    if !resync_errors.is_empty() {
        return Err(AppError::Other(format!(
            "Feed gelöscht, aber {} verbleibende(r) Feed(s) konnten nicht wiederhergestellt \
             werden — möglicherweise fehlen Sperrtermine: {}",
            resync_errors.len(),
            resync_errors.join("; ")
        )));
    }

    Ok(())
}

/// Update the filter_mode of a feed ('all_day' | 'all').
///
/// L02: validate against the whitelist before writing. sync_member_feed_inner
/// branches on `== "all_day"`; an unknown value would silently downgrade the
/// filter to "no-op" on the next sync. update_setting's SEC-05 whitelist does
/// not cover this column, so this command owns the gate.
#[tauri::command]
pub async fn update_member_feed_filter(
    state: State<'_, AppState>,
    feed_id: i64,
    filter_mode: String,
) -> Result<()> {
    const ALLOWED: &[&str] = &["all", "all_day"];
    if !ALLOWED.contains(&filter_mode.as_str()) {
        return Err(AppError::Other(format!(
            "Ungueltiger filter_mode: {:?} (erlaubt: {:?})",
            filter_mode, ALLOWED
        )));
    }

    sqlx::query("UPDATE member_feeds SET filter_mode = ? WHERE id = ?")
        .bind(&filter_mode)
        .bind(feed_id)
        .execute(&state.db)
        .await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use sqlx::sqlite::SqlitePoolOptions;
    use sqlx::Row;

    /// In-memory SqlitePool with all migrations applied.
    /// `max_connections(1)` so a transaction and subsequent pool reads share the
    /// same underlying `sqlite::memory:` database.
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

    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        tauri::async_runtime::block_on(fut)
    }

    /// Seed one member, two enabled feeds, two feed-sourced blockers (one per
    /// feed), and one manual blocker. Returns (member_id, feed1_id, feed2_id).
    async fn seed_member_with_two_feeds(pool: &sqlx::SqlitePool) -> (i64, i64, i64) {
        sqlx::query(
            "INSERT INTO members (id, name, email, active) VALUES (1, 'M1', 'm1@test.local', 1)",
        )
        .execute(pool)
        .await
        .expect("insert member");
        sqlx::query(
            "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES \
             (10, 1, 'https://feed-one.test/a.ics', 1), \
             (20, 1, 'https://feed-two.test/b.ics', 1)",
        )
        .execute(pool)
        .await
        .expect("insert feeds");
        // Two feed-sourced blockers + one manual blocker for the same member.
        sqlx::query(
            "INSERT INTO blockers (member_id, start_at, end_at, title, source, feed_uid) VALUES \
             (1, '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'Feed1 Blocker', 'feed', 'uid-feed1'), \
             (1, '2026-06-02T00:00:00.000Z', '2026-06-02T23:59:59.000Z', 'Feed2 Blocker', 'feed', 'uid-feed2'), \
             (1, '2026-06-03T00:00:00.000Z', '2026-06-03T23:59:59.000Z', 'Manual Blocker', 'manual', NULL)",
        )
        .execute(pool)
        .await
        .expect("insert blockers");
        (1, 10, 20)
    }

    async fn count(pool: &sqlx::SqlitePool, sql: &str) -> i64 {
        sqlx::query_scalar::<_, i64>(sql)
            .fetch_one(pool)
            .await
            .expect("count query")
    }

    /// H-4: the destructive part of `delete_member_feed` (delete feed row +
    /// wipe member's feed-sourced blockers + read remaining feeds) runs in a
    /// single committed transaction. After commit: the deleted feed is gone,
    /// the other feed remains, ALL feed-sourced blockers are wiped (to be
    /// restored by re-sync), the manual blocker is untouched, and the
    /// remaining-feeds snapshot excludes the deleted feed.
    #[test]
    fn delete_feed_tx_commits_atomic_and_scopes_blockers() {
        block_on(async {
            let pool = setup_pool().await;
            let (mid, feed1, _feed2) = seed_member_with_two_feeds(&pool).await;

            // Replicate the committed-tx portion of delete_member_feed for feed1.
            let mut tx = pool.begin().await.expect("begin");
            let member_id: Option<i64> =
                sqlx::query_scalar("SELECT member_id FROM member_feeds WHERE id = ?")
                    .bind(feed1)
                    .fetch_optional(&mut *tx)
                    .await
                    .expect("select member_id");
            assert_eq!(member_id, Some(mid));

            sqlx::query("DELETE FROM member_feeds WHERE id = ?")
                .bind(feed1)
                .execute(&mut *tx)
                .await
                .expect("delete feed row");
            sqlx::query("DELETE FROM blockers WHERE member_id = ? AND source = 'feed'")
                .bind(mid)
                .execute(&mut *tx)
                .await
                .expect("delete feed blockers");

            let remaining: Vec<i64> = sqlx::query(
                "SELECT mf.id FROM member_feeds mf JOIN members m ON m.id = mf.member_id \
                 WHERE mf.enabled = 1 AND mf.member_id = ?",
            )
            .bind(mid)
            .fetch_all(&mut *tx)
            .await
            .expect("select remaining")
            .into_iter()
            .map(|r| r.get::<i64, _>("id"))
            .collect();
            assert_eq!(
                remaining,
                vec![20],
                "snapshot must exclude the deleted feed"
            );

            tx.commit().await.expect("commit");

            // Post-commit assertions on the pool.
            assert_eq!(
                count(&pool, "SELECT COUNT(*) FROM member_feeds WHERE id = 10").await,
                0,
                "deleted feed row must be gone"
            );
            assert_eq!(
                count(&pool, "SELECT COUNT(*) FROM member_feeds WHERE id = 20").await,
                1,
                "other feed must remain"
            );
            assert_eq!(
                count(&pool, "SELECT COUNT(*) FROM blockers WHERE source = 'feed'").await,
                0,
                "all feed-sourced blockers wiped (restored later by re-sync)"
            );
            assert_eq!(
                count(
                    &pool,
                    "SELECT COUNT(*) FROM blockers WHERE source = 'manual'"
                )
                .await,
                1,
                "manual blocker must be untouched"
            );
        });
    }

    /// H-4: the wrapping is a real transaction — a rollback (simulating a
    /// failure inside the destructive block) leaves the feed row and its
    /// blockers fully intact, never a half-deleted state.
    #[test]
    fn delete_feed_tx_rolls_back_cleanly() {
        block_on(async {
            let pool = setup_pool().await;
            let (mid, feed1, _feed2) = seed_member_with_two_feeds(&pool).await;

            let mut tx = pool.begin().await.expect("begin");
            sqlx::query("DELETE FROM member_feeds WHERE id = ?")
                .bind(feed1)
                .execute(&mut *tx)
                .await
                .expect("delete feed row");
            sqlx::query("DELETE FROM blockers WHERE member_id = ? AND source = 'feed'")
                .bind(mid)
                .execute(&mut *tx)
                .await
                .expect("delete feed blockers");
            // Abort instead of commit.
            tx.rollback().await.expect("rollback");

            assert_eq!(
                count(
                    &pool,
                    "SELECT COUNT(*) FROM member_feeds WHERE member_id = 1"
                )
                .await,
                2,
                "rollback must restore both feed rows"
            );
            assert_eq!(
                count(&pool, "SELECT COUNT(*) FROM blockers WHERE source = 'feed'").await,
                2,
                "rollback must restore both feed-sourced blockers"
            );
        });
    }
}

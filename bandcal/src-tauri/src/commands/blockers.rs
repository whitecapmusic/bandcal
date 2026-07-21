use crate::{
    db::AppState,
    error::{AppError, Result},
};
use chrono::Datelike;
use icalendar::Component;
use std::sync::atomic::Ordering;
use tauri::Emitter;
use tauri::State;

// ---------------------------------------------------------------------------
// Structs
// ---------------------------------------------------------------------------

/// A blocker row from the `blockers` table.
#[derive(Debug, serde::Serialize, sqlx::FromRow)]
pub struct Blocker {
    pub id: i64,
    pub member_id: i64,
    pub start_at: String,
    pub end_at: String,
    pub title: String,
    pub note: Option<String>,
    pub manager_notes: Option<String>,
    pub all_day: i64, // 0 = timed, 1 = all-day
    pub feed_uid: Option<String>,
    pub source: String, // 'manual' | 'feed'
    pub recurrence_group_id: Option<String>,
    pub created_at: String,
}

/// Progress event emitted during feed sync.
#[derive(Debug, serde::Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SyncProgress {
    pub done: usize,
    pub total: usize,
    pub member_name: String,
    pub success: bool,
    pub error: Option<String>,
}

/// Aggregate result returned by sync_all_feeds / sync_single_member_feed.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncResult {
    pub succeeded: usize,
    pub failed: Vec<SyncError>,
    pub skipped_no_feed: usize,
    /// true, wenn der Lauf per Cancel-Flag vorzeitig abgebrochen wurde (full_sync
    /// muss "alle Feeds fertig" von "nach Feed 2 von 5 abgebrochen" unterscheiden
    /// koennen).
    pub cancelled: bool,
}

/// `Clone` wird von `commands::sync::FullSyncResult` benoetigt (feeds_failed
/// wird dort als Vec<SyncError> uebernommen, 02-02-PLAN.md Task 1).
#[derive(Debug, serde::Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SyncError {
    pub member_name: String,
    pub error: String,
}

/// Recurrence pattern for manual blockers.
#[derive(Debug, serde::Deserialize)]
pub enum RecurrencePattern {
    Weekly,
    Monthly,
}

/// When a recurrence series ends — by date or by count.
#[derive(Debug, serde::Deserialize)]
pub enum RecurrenceEnd {
    Date(String), // ISO date string "YYYY-MM-DD"
    Count(usize), // number of occurrences
}

// ---------------------------------------------------------------------------
// Helper: normalize webcal:// → https://
// ---------------------------------------------------------------------------

fn normalize_feed_url(url: &str) -> String {
    if let Some(stripped) = url.strip_prefix("webcal://") {
        format!("https://{}", stripped)
    } else if let Some(stripped) = url.strip_prefix("webcals://") {
        format!("https://{}", stripped)
    } else {
        url.to_string()
    }
}

// ---------------------------------------------------------------------------
// Helper: DatePerhapsTime → UTC ISO 8601 string
// Delegates to shared dateutil module (also used by CalDAV sync)
// ---------------------------------------------------------------------------

use crate::dateutil::{
    date_perhaps_time_to_utc, format_utc_canonical, normalize_datetime_to_canonical,
};

// ---------------------------------------------------------------------------
// Internal: sync one member's feed
// ---------------------------------------------------------------------------

pub(crate) struct FeedRow {
    pub(crate) member_id: i64,
    pub(crate) url: String,
    pub(crate) filter_mode: String,
    pub(crate) member_name: String,
}

pub(crate) async fn sync_member_feed_inner(
    db: &sqlx::SqlitePool,
    feed: &FeedRow,
) -> std::result::Result<usize, String> {
    use chrono::Utc;
    use icalendar::{Calendar, CalendarComponent};

    // Normalize webcal:// → https://
    let normalized_url = normalize_feed_url(&feed.url);

    // SSRF guard (K-6): only public HTTPS hosts — reject loopback/metadata/intranet.
    crate::net_safety::validate_public_feed_url(&normalized_url).await?;

    // Build a redirect-aware, SSRF-guarded client.
    let client = crate::net_safety::build_guarded_client()?;

    // Fetch the feed
    let response = client
        .get(&normalized_url)
        .header("User-Agent", "BandCal/1.0")
        .send()
        .await
        .map_err(|e| format!("Feed-Abruf fehlgeschlagen: {}", e))?;

    if !response.status().is_success() {
        return Err(format!(
            "Feed-Server antwortete mit Fehler: {}",
            response.status()
        ));
    }

    let body = crate::caldav::client::read_body_capped(
        response,
        crate::caldav::client::MAX_HTTP_BODY_BYTES,
    )
    .await?;

    // Parse ICS
    let calendar: Calendar = body
        .parse()
        .map_err(|_| "Ungultiges ICS-Format".to_string())?;

    // Cutoff: events whose DTSTART is more than 7 days in the past are skipped
    let cutoff = (Utc::now() - chrono::Duration::days(7))
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();

    let mut seen_uids: Vec<String> = Vec::new();
    let mut upsert_count: usize = 0;

    for component in &calendar.components {
        if let CalendarComponent::Event(event) = component {
            // Skip CANCELLED events
            if let Some(icalendar::EventStatus::Cancelled) = event.get_status() {
                continue;
            }

            // Get UID
            let uid = match event.get_uid() {
                Some(u) => u.to_string(),
                None => continue, // skip events without UID
            };

            // Get DTSTART
            let dtstart = match event.get_start() {
                Some(s) => s,
                None => continue, // skip events without DTSTART
            };

            // Detect all-day
            let all_day = matches!(dtstart, icalendar::DatePerhapsTime::Date(_));

            // Apply filter_mode: if 'all_day', skip timed events
            if feed.filter_mode == "all_day" && !all_day {
                continue;
            }

            // Skip events >7 days in the past (compare UTC string lexicographically)
            let start_utc = date_perhaps_time_to_utc(dtstart.clone(), false);
            if start_utc < cutoff {
                continue;
            }

            // Get DTEND (or compute default)
            let end_utc = match event.get_end() {
                Some(e) => date_perhaps_time_to_utc(e, true),
                None => {
                    if all_day {
                        // All-day: store same day at 23:59:59
                        // Z suffix = Berlin local time (project convention), no timezone conversion
                        if let icalendar::DatePerhapsTime::Date(d) = dtstart.clone() {
                            use chrono::Datelike;
                            format!("{}-{:02}-{:02}T23:59:59.000Z", d.year(), d.month(), d.day())
                        } else {
                            start_utc.clone()
                        }
                    } else {
                        // Timed: end = start + 1 hour
                        use chrono::DateTime;
                        // M-6: on an unparseable DTSTART, skip this event with a
                        // warning instead of fabricating a 1970 end. The old
                        // 1970-01-01 fallback produced a blocker whose end was
                        // decades before its (future) start — a corrupt row that
                        // had already passed the >7-days-past cutoff on start_utc.
                        match DateTime::parse_from_rfc3339(&start_utc) {
                            Ok(s) => (s + chrono::Duration::hours(1))
                                .to_utc()
                                .format("%Y-%m-%dT%H:%M:%S%.3fZ")
                                .to_string(),
                            Err(e) => {
                                log::warn!(
                                    "Feed-Blocker uebersprungen: ungueltiges DTSTART '{}' (UID {}): {}",
                                    start_utc,
                                    uid,
                                    e
                                );
                                continue;
                            }
                        }
                    }
                }
            };

            // Titel aus ICS-SUMMARY; Fallback auf Mitglieds-Initialen wenn SUMMARY fehlt/leer
            let title = event
                .get_summary()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| crate::caldav::push::derive_initials(&feed.member_name));

            // Defense-in-depth: normalize datetimes before DB write
            let start_utc = normalize_datetime_to_canonical(&start_utc);
            let end_utc = normalize_datetime_to_canonical(&end_utc);

            // Upsert blocker with composite unique index on (member_id, feed_uid)
            sqlx::query(
                "INSERT INTO blockers \
                 (member_id, feed_uid, source, title, note, start_at, end_at, all_day, created_at) \
                 VALUES (?, ?, 'feed', ?, NULL, ?, ?, ?, datetime('now')) \
                 ON CONFLICT(member_id, feed_uid) DO UPDATE SET \
                   title=excluded.title, start_at=excluded.start_at, \
                   end_at=excluded.end_at, all_day=excluded.all_day",
            )
            .bind(feed.member_id)
            .bind(&uid)
            .bind(&title)
            .bind(&start_utc)
            .bind(&end_utc)
            .bind(if all_day { 1i64 } else { 0i64 })
            .execute(db)
            .await
            .map_err(|e| format!("DB-Fehler: {}", e))?;

            seen_uids.push(uid);
            upsert_count += 1;
        }
    }

    // Delete removed feed events (blockers no longer in the feed)
    if seen_uids.is_empty() {
        // Guard: if feed returned 0 events but member has existing feed blockers,
        // this is likely a server glitch (empty body on 200 OK). Skip deletion
        // to prevent data loss.
        let existing_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM blockers WHERE member_id = ? AND source = 'feed'",
        )
        .bind(feed.member_id)
        .fetch_one(db)
        .await
        .map_err(|e| format!("DB-Fehler: {}", e))?;

        if existing_count > 0 {
            log::warn!(
                "Feed fuer {} lieferte 0 Events, aber {} Feed-Blocker existieren -- ueberspringe Loeschung (Schutz vor Datenverlust)",
                feed.member_name, existing_count
            );
            // Skip deletion entirely -- keep existing blockers safe
        } else {
            // No existing feed blockers and no new ones -- nothing to do
        }
    } else {
        // Build IN-list manually (sqlx does not support Vec binding for IN)
        let placeholders: String = seen_uids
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
        let query_str = format!(
            "DELETE FROM blockers WHERE member_id = ? AND source = 'feed' AND feed_uid NOT IN ({})",
            placeholders
        );
        let mut q = sqlx::query(&query_str).bind(feed.member_id);
        for uid in &seen_uids {
            q = q.bind(uid);
        }
        q.execute(db)
            .await
            .map_err(|e| format!("DB-Fehler beim Löschen: {}", e))?;
    }

    // Update member_feeds row: last_synced_at, event_count, last_error = NULL
    sqlx::query(
        "UPDATE member_feeds SET last_synced_at = datetime('now'), event_count = ?, last_error = NULL \
         WHERE member_id = ? AND url = ?"
    )
    .bind(upsert_count as i64)
    .bind(feed.member_id)
    .bind(&feed.url)
    .execute(db)
    .await
    .map_err(|e| format!("DB-Fehler beim Aktualisieren von member_feeds: {}", e))?;

    Ok(upsert_count)
}

// ---------------------------------------------------------------------------
// Tauri commands
// ---------------------------------------------------------------------------

/// Internal feed-sync loop, callable without a Tauri `State` wrapper.
/// Used by both the guarded `sync_all_feeds` command and (in a later plan)
/// `full_sync`. `app` is optional so this stays unit-testable without a
/// mocked `AppHandle` (02-VALIDATION.md verbietet Mock-AppHandle-Infrastruktur).
///
/// Bewusste Signatur-Asymmetrie (Checker-Befund B1, siehe 02-01-PLAN.md Task 2):
/// nimmt `&AtomicBool`, waehrend die CalDAV-_inner-Funktionen `&Arc<AtomicBool>`
/// nehmen -- ein `&Arc<AtomicBool>` koerziert per Deref automatisch zu
/// `&AtomicBool` an der Aufrufstelle, die Gegenrichtung existiert nicht.
pub(crate) async fn sync_all_feeds_inner(
    db: &sqlx::SqlitePool,
    app: Option<&tauri::AppHandle>,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<SyncResult> {
    use sqlx::Row;

    // CDAV-02 / D-14 (Phase 15): inactive members are filtered out at query time.
    // Per D-15 already-imported feed blockers stay in the DB (no active cleanup).
    let rows = sqlx::query(
        "SELECT mf.member_id, mf.url, mf.filter_mode, m.name as member_name \
         FROM member_feeds mf \
         JOIN members m ON m.id = mf.member_id \
         WHERE mf.enabled = 1 AND m.active = 1",
    )
    .fetch_all(db)
    .await?;

    let feeds: Vec<FeedRow> = rows
        .into_iter()
        .map(|r| FeedRow {
            member_id: r.get("member_id"),
            url: r.get("url"),
            filter_mode: r.get("filter_mode"),
            member_name: r.get("member_name"),
        })
        .collect();

    // Count members with no enabled feeds (skipped)
    let total_members: i64 =
        sqlx::query_scalar("SELECT COUNT(DISTINCT id) FROM members WHERE active = 1")
            .fetch_one(db)
            .await?;

    let members_with_feeds: i64 =
        sqlx::query_scalar("SELECT COUNT(DISTINCT member_id) FROM member_feeds WHERE enabled = 1")
            .fetch_one(db)
            .await?;

    let skipped_no_feed = (total_members - members_with_feeds).max(0) as usize;
    let total = feeds.len();
    let mut succeeded = 0usize;
    let mut failed: Vec<SyncError> = Vec::new();
    let mut was_cancelled = false;

    for (idx, feed) in feeds.iter().enumerate() {
        // Check cancellation before each feed
        if cancel.load(Ordering::SeqCst) {
            log::info!("Feed-Sync abgebrochen durch Benutzer");
            was_cancelled = true;
            break;
        }

        log::info!(
            "Sync Feed {} ({}/{}): {}",
            feed.member_name,
            idx + 1,
            total,
            feed.url
        );

        let result = sync_member_feed_inner(db, feed).await;
        let (success, error_msg) = match &result {
            Ok(count) => {
                succeeded += 1;
                log::info!(
                    "Feed-Sync erfolgreich fuer {}: {} Blocker",
                    feed.member_name,
                    count
                );
                (true, None)
            }
            Err(e) => {
                log::error!("Feed-Sync Fehler fuer {}: {}", feed.member_name, e);
                // Update last_error in member_feeds
                let _ = sqlx::query(
                    "UPDATE member_feeds SET last_error = ? WHERE member_id = ? AND url = ?",
                )
                .bind(e)
                .bind(feed.member_id)
                .bind(&feed.url)
                .execute(db)
                .await;

                failed.push(SyncError {
                    member_name: feed.member_name.clone(),
                    error: e.clone(),
                });
                (false, Some(e.clone()))
            }
        };

        if let Some(app) = app {
            let _ = app.emit(
                "sync_progress",
                SyncProgress {
                    done: idx + 1,
                    total,
                    member_name: feed.member_name.clone(),
                    success,
                    error: error_msg,
                },
            );
        }
    }

    // Clean up orphaned feed blockers (from feeds that were deleted while app was closed)
    if let Err(e) = sqlx::query(
        "DELETE FROM blockers WHERE source = 'feed' \
         AND member_id NOT IN (SELECT DISTINCT member_id FROM member_feeds)",
    )
    .execute(db)
    .await
    {
        // M-10: do not swallow the cleanup failure with `.ok()`. Surface it in
        // the result so the user is warned that orphaned feed blockers may
        // linger, without discarding the per-feed sync progress collected above.
        log::error!(
            "Orphan-Cleanup verwaister Feed-Blocker fehlgeschlagen: {}",
            e
        );
        failed.push(SyncError {
            member_name: "Aufräumen verwaister Sperrtermine".to_string(),
            error: e.to_string(),
        });
    }

    log::info!(
        "Feed-Sync abgeschlossen: {} Feeds erfolgreich, {} fehlgeschlagen",
        succeeded,
        failed.len()
    );

    Ok(SyncResult {
        succeeded,
        failed,
        skipped_no_feed,
        cancelled: was_cancelled,
    })
}

/// Sync all enabled feeds for all members. Emits sync_progress events.
#[tauri::command]
pub async fn sync_all_feeds(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
) -> Result<SyncResult> {
    log::info!("Feed-Sync gestartet");

    // D-11: lehnt sofort ab statt zu warten, wenn bereits ein Sync laeuft.
    let _guard = state.try_begin_cancellable().ok_or_else(|| {
        AppError::Other("Es läuft bereits ein Sync — bitte warten oder abbrechen".to_string())
    })?;

    sync_all_feeds_inner(&state.db, Some(&app), &state.sync_cancel).await
}

/// Sync all enabled feeds for a single member.
#[tauri::command]
pub async fn sync_single_member_feed(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    member_id: i64,
) -> Result<SyncResult> {
    log::info!("Einzelner Feed-Sync: Member {}", member_id);

    // SYNC-05/D-11: lehnt sofort ab statt zu warten, wenn bereits ein Sync laeuft
    // (verhindert interleaved Writes gegen einen laufenden Voll-Sync, AUD-021).
    let _guard = state.try_begin_cancellable().ok_or_else(|| {
        AppError::Other("Es läuft bereits ein Sync — bitte warten oder abbrechen".to_string())
    })?;

    use sqlx::Row;

    // CDAV-02 / D-14 audit (Phase 15): this query also JOINs members m ON m.id = mf.member_id.
    // Disposition: NOT FILTERED on `m.active = 1`. Rationale: this command is invoked from the
    // UI per explicit user action for a specific `member_id`. The user already chose which
    // member to sync; defaulting to "skip if inactive" would silently drop the request and
    // surprise the user. The bulk path (sync_all_feeds) IS filtered (D-14) because the user
    // does not pick individual members there. If this proves wrong in practice, add
    // `AND m.active = 1` here too — the change is trivial.
    let rows = sqlx::query(
        "SELECT mf.member_id, mf.url, mf.filter_mode, m.name as member_name \
         FROM member_feeds mf \
         JOIN members m ON m.id = mf.member_id \
         WHERE mf.enabled = 1 AND mf.member_id = ?",
    )
    .bind(member_id)
    .fetch_all(&state.db)
    .await?;

    let feeds: Vec<FeedRow> = rows
        .into_iter()
        .map(|r| FeedRow {
            member_id: r.get("member_id"),
            url: r.get("url"),
            filter_mode: r.get("filter_mode"),
            member_name: r.get("member_name"),
        })
        .collect();

    let total = feeds.len();
    let mut succeeded = 0usize;
    let mut failed: Vec<SyncError> = Vec::new();

    for (idx, feed) in feeds.iter().enumerate() {
        let result = sync_member_feed_inner(&state.db, feed).await;
        let (success, error_msg) = match &result {
            Ok(_) => {
                succeeded += 1;
                (true, None)
            }
            Err(e) => {
                let _ = sqlx::query(
                    "UPDATE member_feeds SET last_error = ? WHERE member_id = ? AND url = ?",
                )
                .bind(e)
                .bind(feed.member_id)
                .bind(&feed.url)
                .execute(&state.db)
                .await;

                failed.push(SyncError {
                    member_name: feed.member_name.clone(),
                    error: e.clone(),
                });
                (false, Some(e.clone()))
            }
        };

        let _ = app.emit(
            "sync_progress",
            SyncProgress {
                done: idx + 1,
                total,
                member_name: feed.member_name.clone(),
                success,
                error: error_msg,
            },
        );
    }

    let skipped_no_feed = if total == 0 { 1 } else { 0 };

    Ok(SyncResult {
        succeeded,
        failed,
        skipped_no_feed,
        cancelled: false,
    })
}

/// Set the sync cancellation flag — the sync loop checks this between feeds.
#[tauri::command]
pub async fn cancel_sync(state: State<'_, AppState>) -> Result<()> {
    state.sync_cancel.store(true, Ordering::SeqCst);
    Ok(())
}

/// Parse and validate a recurrence end condition against the series start.
///
/// H-10: fail-closed. A corrupt `RecurrenceEnd::Date` string previously fell
/// back to the current iteration date (`.unwrap_or(current_start)`) inside the
/// expansion loop, so the `current_start > end_d` break never fired and the
/// loop ran to the 365-instance hard cap — silently creating up to 365
/// blockers. Parsing once, up front, with `?` turns a bad end date into a clear
/// error; we also reject an end date that precedes the start. Returns
/// `Some(date)` for the `Date` variant, `None` for `Count`.
fn resolve_recurrence_end_date(
    end: &RecurrenceEnd,
    start_date: chrono::NaiveDate,
) -> Result<Option<chrono::NaiveDate>> {
    match end {
        RecurrenceEnd::Date(d) => {
            let end_d = chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").map_err(|e| {
                AppError::Other(format!("Ungültiges Recurrence-Enddatum '{}': {}", d, e))
            })?;
            if end_d < start_date {
                return Err(AppError::Other(format!(
                    "Recurrence-Enddatum '{}' liegt vor dem Startdatum '{}'",
                    d, start_date
                )));
            }
            Ok(Some(end_d))
        }
        RecurrenceEnd::Count(_) => Ok(None),
    }
}

/// Create one or more manual blockers (multi-member, optional recurrence expansion).
/// Expand a (possibly recurring) blocker definition into concrete
/// `(start_at, end_at)` canonical-string instances.
///
/// Pure (no DB / Tauri `State`) so it is unit-testable. `start_at`/`end_at` must
/// already be canonical (callers normalize first) and at least 10 chars (date
/// part). M-3: timed instances are rebuilt from a once-parsed wall-clock time
/// via `format_utc_canonical` rather than slicing `&start_at[10..]`, so a
/// non-canonical input fails closed instead of silently persisting a
/// non-canonical row.
fn expand_blocker_instances(
    start_at: &str,
    end_at: &str,
    all_day: bool,
    recurrence_pattern: Option<RecurrencePattern>,
    recurrence_end: Option<RecurrenceEnd>,
) -> Result<Vec<(String, String)>> {
    use chrono::{NaiveDate, NaiveDateTime};

    let Some(pattern) = recurrence_pattern else {
        // Single occurrence
        return Ok(vec![(start_at.to_string(), end_at.to_string())]);
    };

    // Parse start and end as dates for recurrence expansion
    let start_date = NaiveDate::parse_from_str(&start_at[..10], "%Y-%m-%d")
        .map_err(|e| AppError::Other(format!("Ungültiges Startdatum: {}", e)))?;
    let end_date = NaiveDate::parse_from_str(&end_at[..10], "%Y-%m-%d")
        .map_err(|e| AppError::Other(format!("Ungültiges Enddatum: {}", e)))?;

    let duration = (end_date - start_date).num_days();

    // M-3: derive the wall-clock time-of-day ONCE (fail-closed) so each
    // recurrence instance is rebuilt as a canonical NaiveDateTime string via
    // format_utc_canonical, instead of string-slicing &start_at[10..]. The slice
    // carried whatever separator the (best-effort) normalization left behind — a
    // non-canonical " HH:MM:SS" could reach the INSERT unchanged. Times are
    // unused for all-day blockers (fixed 00:00:00 / 23:59:59).
    let times: Option<(chrono::NaiveTime, chrono::NaiveTime)> = if all_day {
        None
    } else {
        let st = NaiveDateTime::parse_from_str(start_at, "%Y-%m-%dT%H:%M:%S%.fZ")
            .map_err(|e| AppError::Other(format!("Ungültige Startzeit '{}': {}", start_at, e)))?
            .time();
        let et = NaiveDateTime::parse_from_str(end_at, "%Y-%m-%dT%H:%M:%S%.fZ")
            .map_err(|e| AppError::Other(format!("Ungültige Endzeit '{}': {}", end_at, e)))?
            .time();
        Some((st, et))
    };

    let recurrence_end = recurrence_end.unwrap_or(RecurrenceEnd::Count(52)); // safety cap
                                                                             // H-10: resolve & validate the recurrence end date ONCE, fail-closed
                                                                             // (see resolve_recurrence_end_date). Copy value reused in the loop below.
    let recurrence_end_date = resolve_recurrence_end_date(&recurrence_end, start_date)?;

    let mut instances = Vec::new();
    let mut current_start = start_date;
    let mut count = 0usize;
    // BLOCK-01: capture the anchor day ONCE, before the loop. The Monthly
    // branch below must always clamp against this original anchor, not
    // against current_start.day() (which is itself the previous iteration's
    // clamped result) -- otherwise a start anchored on day 31 permanently
    // drifts to day 28 after the first February and never recovers.
    let anchor_day = start_date.day();

    loop {
        let current_end = current_start + chrono::Duration::days(duration);

        // Build canonical datetime strings, carrying the time-of-day from the
        // input for timed blockers (M-3) and fixed bounds for all-day ones.
        let (start_str, end_str) = match times {
            None => (
                format!("{}T00:00:00.000Z", current_start),
                format!("{}T23:59:59.000Z", current_end),
            ),
            Some((st, et)) => (
                format_utc_canonical(NaiveDateTime::new(current_start, st).and_utc()),
                format_utc_canonical(NaiveDateTime::new(current_end, et).and_utc()),
            ),
        };

        instances.push((start_str, end_str));
        count += 1;

        // Advance date
        match &pattern {
            RecurrencePattern::Weekly => {
                current_start += chrono::Duration::weeks(1);
            }
            RecurrencePattern::Monthly => {
                // Add one month (handle month-end clamping via chrono)
                let m = current_start.month();
                let y = current_start.year();
                let (new_y, new_m) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
                // Clamp to last day of new month, always against the original
                // anchor_day (not the previous iteration's clamped day).
                let last_day = days_in_month(new_y, new_m)?;
                current_start = NaiveDate::from_ymd_opt(new_y, new_m, anchor_day.min(last_day))
                    .unwrap_or(current_start + chrono::Duration::days(30));
            }
        }

        // Check end condition
        match &recurrence_end {
            RecurrenceEnd::Date(_) => {
                // H-10: use the date parsed once before the loop (fail-closed);
                // no per-iteration parse, no silent fallback to current_start.
                if let Some(end_d) = recurrence_end_date {
                    if current_start > end_d {
                        break;
                    }
                }
            }
            RecurrenceEnd::Count(n) => {
                if count >= *n {
                    break;
                }
            }
        }

        // Hard safety cap to avoid infinite loops
        if count >= 365 {
            break;
        }
    }

    Ok(instances)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn create_blocker(
    state: State<'_, AppState>,
    member_ids: Vec<i64>,
    title: String,
    note: Option<String>,
    manager_notes: Option<String>,
    start_at: String,
    end_at: String,
    all_day: bool,
    recurrence_pattern: Option<RecurrencePattern>,
    recurrence_end: Option<RecurrenceEnd>,
) -> Result<i64> {
    log::info!(
        "Blocker erstellt: '{}' fuer {} Mitglieder",
        title,
        member_ids.len()
    );

    // Validate date input length before string slicing (INTG-06)
    if start_at.len() < 10 {
        return Err(AppError::Other(
            format!("Ungueltiges Startdatum-Format: '{}' (erwartet mind. 10 Zeichen, z.B. 2026-03-01T19:00:00.000Z)", start_at)
        ));
    }
    if end_at.len() < 10 {
        return Err(AppError::Other(
            format!("Ungueltiges Enddatum-Format: '{}' (erwartet mind. 10 Zeichen, z.B. 2026-03-01T21:00:00.000Z)", end_at)
        ));
    }

    // Normalize datetimes to canonical .000Z format before any DB writes
    let start_at = normalize_datetime_to_canonical(&start_at);
    let end_at = normalize_datetime_to_canonical(&end_at);

    let mut total_inserted: i64 = 0;

    // Determine date instances to create (pure expansion — see expand_blocker_instances)
    let instances: Vec<(String, String)> = expand_blocker_instances(
        &start_at,
        &end_at,
        all_day,
        recurrence_pattern,
        recurrence_end,
    )?;

    // Generate a shared recurrence_group_id if there is more than one instance
    let recurrence_group_id: Option<String> = if instances.len() > 1 {
        Some(uuid::Uuid::new_v4().to_string())
    } else {
        None
    };

    // Insert one row per member x per instance (wrapped in transaction for atomicity)
    let mut tx = state.db.begin().await?;

    for member_id in &member_ids {
        for (s, e) in &instances {
            sqlx::query(
                "INSERT INTO blockers \
                 (member_id, source, title, note, manager_notes, start_at, end_at, all_day, recurrence_group_id, created_at) \
                 VALUES (?, 'manual', ?, ?, ?, ?, ?, ?, ?, datetime('now'))"
            )
            .bind(member_id)
            .bind(&title)
            .bind(&note)
            .bind(&manager_notes)
            .bind(s)
            .bind(e)
            .bind(if all_day { 1i64 } else { 0i64 })
            .bind(&recurrence_group_id)
            .execute(&mut *tx)
            .await?;

            total_inserted += 1;
        }
    }

    tx.commit().await?;

    Ok(total_inserted)
}

/// List blockers, optionally filtered by member_id and/or including past blockers.
#[tauri::command]
pub async fn list_blockers(
    state: State<'_, AppState>,
    member_id: Option<i64>,
    include_past: Option<bool>,
) -> Result<Vec<Blocker>> {
    let include_past = include_past.unwrap_or(false);

    let query_str = match (member_id.is_some(), include_past) {
        (true, true) => {
            "SELECT id, member_id, start_at, end_at, title, note, manager_notes, all_day, \
             feed_uid, source, recurrence_group_id, created_at FROM blockers \
             WHERE member_id = ? ORDER BY start_at ASC"
        }
        (true, false) => {
            "SELECT id, member_id, start_at, end_at, title, note, manager_notes, all_day, \
             feed_uid, source, recurrence_group_id, created_at FROM blockers \
             WHERE member_id = ? AND end_at >= datetime('now') ORDER BY start_at ASC"
        }
        (false, true) => {
            "SELECT id, member_id, start_at, end_at, title, note, manager_notes, all_day, \
             feed_uid, source, recurrence_group_id, created_at FROM blockers \
             ORDER BY start_at ASC"
        }
        (false, false) => {
            "SELECT id, member_id, start_at, end_at, title, note, manager_notes, all_day, \
             feed_uid, source, recurrence_group_id, created_at FROM blockers \
             WHERE end_at >= datetime('now') ORDER BY start_at ASC"
        }
    };

    let mut q = sqlx::query_as::<_, Blocker>(query_str);
    if let Some(mid) = member_id {
        q = q.bind(mid);
    }
    let blockers = q.fetch_all(&state.db).await?;

    Ok(blockers)
}

/// Update a manual blocker (feed-sourced blockers are read-only).
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn update_blocker(
    state: State<'_, AppState>,
    id: i64,
    title: String,
    note: Option<String>,
    manager_notes: Option<String>,
    start_at: String,
    end_at: String,
    all_day: bool,
) -> Result<()> {
    log::info!("Blocker aktualisiert: {} ('{}')", id, title);

    // Normalize datetimes to canonical .000Z format
    let start_at = normalize_datetime_to_canonical(&start_at);
    let end_at = normalize_datetime_to_canonical(&end_at);

    let rows_affected = sqlx::query(
        "UPDATE blockers SET title = ?, note = ?, manager_notes = ?, start_at = ?, end_at = ?, all_day = ? \
         WHERE id = ? AND source = 'manual'",
    )
    .bind(&title)
    .bind(&note)
    .bind(&manager_notes)
    .bind(&start_at)
    .bind(&end_at)
    .bind(if all_day { 1i64 } else { 0i64 })
    .bind(id)
    .execute(&state.db)
    .await?
    .rows_affected();

    if rows_affected == 0 {
        return Err(AppError::Other(
            "Blocker nicht gefunden oder ist ein Feed-Blocker (nicht bearbeitbar)".to_string(),
        ));
    }

    Ok(())
}

/// Delete a manual blocker (optionally delete entire recurrence series).
#[tauri::command]
pub async fn delete_blocker(
    state: State<'_, AppState>,
    id: i64,
    delete_series: bool,
) -> Result<()> {
    log::info!("Blocker geloescht: {} (Serie: {})", id, delete_series);

    if delete_series {
        // Look up the recurrence_group_id for this blocker
        let group_id: Option<String> = sqlx::query_scalar(
            "SELECT recurrence_group_id FROM blockers WHERE id = ? AND source = 'manual'",
        )
        .bind(id)
        .fetch_optional(&state.db)
        .await?
        .flatten();

        if let Some(gid) = group_id {
            // Delete all blockers in the same recurrence series
            sqlx::query("DELETE FROM blockers WHERE recurrence_group_id = ? AND source = 'manual'")
                .bind(&gid)
                .execute(&state.db)
                .await?;
            return Ok(());
        }
    }

    // Delete just this blocker
    let rows_affected = sqlx::query("DELETE FROM blockers WHERE id = ? AND source = 'manual'")
        .bind(id)
        .execute(&state.db)
        .await?
        .rows_affected();

    if rows_affected == 0 {
        return Err(AppError::Other(
            "Blocker nicht gefunden oder ist ein Feed-Blocker (nicht löschbar)".to_string(),
        ));
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Helper: days in month (for monthly recurrence)
// ---------------------------------------------------------------------------

/// BE-ERR-03 / D-09 (Phase 15): returns the number of days in the given month.
/// Replaces the previous `.unwrap().pred_opt().unwrap()` panic chain with
/// proper Result propagation. Errors carry a German message that surfaces
/// as a Toast instead of a process crash.
fn days_in_month(year: i32, month: u32) -> Result<u32> {
    use chrono::Datelike;
    use chrono::NaiveDate;

    let first_next_month = if month == 12 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1)
    };

    let first = first_next_month.ok_or_else(|| {
        AppError::Other(format!("Ungültiges Datum: Jahr {}, Monat {}", year, month))
    })?;

    let last_day = first.pred_opt().ok_or_else(|| {
        AppError::Other(format!(
            "Ungültiges Datum: Jahr {}, Monat {} (kein Vortag berechenbar)",
            year, month
        ))
    })?;

    Ok(last_day.day())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;
    use std::sync::atomic::AtomicBool;

    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        tauri::async_runtime::block_on(fut)
    }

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

    /// Test 1 (Refactoring-Aequivalenz, leer): Fixture-DB ohne member_feeds ->
    /// sync_all_feeds_inner liefert Ok(SyncResult) mit succeeded=0, failed
    /// leer, cancelled=false.
    #[test]
    fn sync_all_feeds_inner_empty_db_returns_zero_result() {
        block_on(async {
            let pool = setup_pool().await;
            let cancel = AtomicBool::new(false);

            let result = sync_all_feeds_inner(&pool, None, &cancel)
                .await
                .expect("empty-db sync must succeed");

            assert_eq!(result.succeeded, 0);
            assert!(result.failed.is_empty());
            assert!(!result.cancelled);
        });
    }

    /// Test 2 (Cancel-Signal): Fixture-DB mit einem member + member_feed-
    /// Eintrag, cancel VOR dem Aufruf auf true gesetzt -> sync_all_feeds_inner
    /// liefert cancelled=true, succeeded=0 (der Per-Feed-Cancel-Check greift vor
    /// dem ersten Netzwerk-Fetch).
    #[test]
    fn sync_all_feeds_inner_respects_cancel_flag() {
        block_on(async {
            let pool = setup_pool().await;

            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (1, 'M1', 'm1@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("insert member");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES \
                 (1, 1, 'https://feed.test/a.ics', 1)",
            )
            .execute(&pool)
            .await
            .expect("insert feed");

            let cancel = AtomicBool::new(true);

            let result = sync_all_feeds_inner(&pool, None, &cancel)
                .await
                .expect("cancelled sync must still return Ok");

            assert!(result.cancelled, "cancel flag must propagate to result");
            assert_eq!(result.succeeded, 0, "no feed should be processed");
        });
    }

    #[test]
    fn test_normalize_webcal() {
        assert_eq!(
            normalize_feed_url("webcal://example.com/cal.ics"),
            "https://example.com/cal.ics"
        );
    }

    #[test]
    fn test_normalize_webcals() {
        assert_eq!(
            normalize_feed_url("webcals://example.com/cal.ics"),
            "https://example.com/cal.ics"
        );
    }

    #[test]
    fn test_normalize_https_unchanged() {
        assert_eq!(
            normalize_feed_url("https://example.com/cal.ics"),
            "https://example.com/cal.ics"
        );
    }

    #[test]
    fn test_normalize_http_unchanged() {
        assert_eq!(
            normalize_feed_url("http://example.com/cal.ics"),
            "http://example.com/cal.ics"
        );
    }

    // ---------------------------------------------------------------------
    // H-10: resolve_recurrence_end_date must be fail-closed — a corrupt end
    // date errors instead of silently letting the expansion loop run to the
    // 365-instance hard cap.
    // ---------------------------------------------------------------------

    #[test]
    fn recurrence_end_date_valid_after_start() {
        let start = chrono::NaiveDate::from_ymd_opt(2026, 6, 1).unwrap();
        let r = resolve_recurrence_end_date(&RecurrenceEnd::Date("2026-12-31".to_string()), start)
            .expect("valid end date");
        assert_eq!(
            r,
            Some(chrono::NaiveDate::from_ymd_opt(2026, 12, 31).unwrap())
        );
    }

    #[test]
    fn recurrence_end_count_is_none() {
        let start = chrono::NaiveDate::from_ymd_opt(2026, 6, 1).unwrap();
        let r = resolve_recurrence_end_date(&RecurrenceEnd::Count(5), start).expect("count ok");
        assert_eq!(r, None);
    }

    #[test]
    fn recurrence_end_date_garbage_errors_not_silent() {
        let start = chrono::NaiveDate::from_ymd_opt(2026, 6, 1).unwrap();
        let err =
            resolve_recurrence_end_date(&RecurrenceEnd::Date("not-a-date".to_string()), start)
                .expect_err("garbage end date must error (fail-closed, not 365 blockers)");
        match err {
            AppError::Other(m) => assert!(m.contains("Recurrence-Enddatum"), "got: {}", m),
            other => panic!("unexpected error variant: {:?}", other),
        }
    }

    #[test]
    fn recurrence_end_date_before_start_errors() {
        let start = chrono::NaiveDate::from_ymd_opt(2026, 6, 1).unwrap();
        let err =
            resolve_recurrence_end_date(&RecurrenceEnd::Date("2026-01-01".to_string()), start)
                .expect_err("end before start must error");
        match err {
            AppError::Other(m) => assert!(m.contains("vor dem Startdatum"), "got: {}", m),
            other => panic!("unexpected error variant: {:?}", other),
        }
    }

    // ---------------------------------------------------------------------
    // BE-ERR-03 / D-10 (Phase 15): days_in_month edge-case coverage.
    // Replaces the previous panic chain `.unwrap().pred_opt().unwrap()`
    // with proper `Result<u32, AppError>` propagation. Tests cover:
    //   - Schaltjahr-Februar (2024-02 -> 29)
    //   - Nicht-Schaltjahr-Februar (2025-02 -> 28)
    //   - Dezember mit Year-Overflow (2025-12 -> 31)
    //   - April Standard (2026-04 -> 30)
    //   - Ungueltiger Monat liefert deutschen Err statt Panic
    // ---------------------------------------------------------------------

    #[test]
    fn test_days_in_month_leap_year_february() {
        assert_eq!(days_in_month(2024, 2).unwrap(), 29);
    }

    #[test]
    fn test_days_in_month_non_leap_year_february() {
        assert_eq!(days_in_month(2025, 2).unwrap(), 28);
    }

    #[test]
    fn test_days_in_month_december_year_overflow() {
        // Dezember triggert den `if month == 12` Pfad mit year+1 lookup.
        assert_eq!(days_in_month(2025, 12).unwrap(), 31);
    }

    #[test]
    fn test_days_in_month_april_standard_30() {
        assert_eq!(days_in_month(2026, 4).unwrap(), 30);
    }

    #[test]
    fn test_days_in_month_invalid_month_returns_err() {
        // month = 13 ist ungueltig; chrono gibt None -> AppError::Other
        // mit deutschem Fehlertext statt Panic.
        let result = days_in_month(2026, 13);
        assert!(result.is_err(), "month=13 should be Err, got {:?}", result);
        let msg = format!("{}", result.unwrap_err());
        assert!(
            msg.contains("Ungültiges Datum"),
            "error message should be German: {}",
            msg
        );
    }

    // ---------------------------------------------------------------------
    // M-3: expand_blocker_instances rebuilds each timed recurrence instance
    // as a canonical .000Z string via format_utc_canonical, instead of
    // slicing &start_at[10..]. Non-canonical input fails closed.
    // ---------------------------------------------------------------------

    #[test]
    fn expand_no_recurrence_passes_through() {
        let r = expand_blocker_instances(
            "2026-03-01T19:00:00.000Z",
            "2026-03-01T21:00:00.000Z",
            false,
            None,
            None,
        )
        .expect("single occurrence");
        assert_eq!(
            r,
            vec![(
                "2026-03-01T19:00:00.000Z".to_string(),
                "2026-03-01T21:00:00.000Z".to_string()
            )]
        );
    }

    #[test]
    fn expand_weekly_timed_instances_are_canonical() {
        let r = expand_blocker_instances(
            "2026-03-01T19:00:00.000Z",
            "2026-03-01T21:00:00.000Z",
            false,
            Some(RecurrencePattern::Weekly),
            Some(RecurrenceEnd::Count(3)),
        )
        .expect("weekly expansion");
        assert_eq!(r.len(), 3);
        // Time-of-day preserved, date advances by 7 days, all canonical .000Z.
        assert_eq!(r[0].0, "2026-03-01T19:00:00.000Z");
        assert_eq!(r[1].0, "2026-03-08T19:00:00.000Z");
        assert_eq!(r[2].0, "2026-03-15T19:00:00.000Z");
        assert_eq!(r[2].1, "2026-03-15T21:00:00.000Z");
        for (s, e) in &r {
            assert!(
                s.ends_with(".000Z") && !s.contains('+'),
                "canonical start: {}",
                s
            );
            assert!(
                e.ends_with(".000Z") && !e.contains('+'),
                "canonical end: {}",
                e
            );
        }
    }

    #[test]
    fn expand_monthly_anchor_holds() {
        // BLOCK-01: a monthly recurrence anchored on 2026-01-31 must keep the
        // anchor day (31) every month, clamping only to each month's actual
        // last day, instead of drifting permanently to day 28 after February.
        let r = expand_blocker_instances(
            "2026-01-31T00:00:00.000Z",
            "2026-01-31T23:59:59.000Z",
            true,
            Some(RecurrencePattern::Monthly),
            Some(RecurrenceEnd::Count(4)),
        )
        .expect("monthly expansion");
        assert_eq!(r.len(), 4);
        assert_eq!(r[0].0, "2026-01-31T00:00:00.000Z");
        assert_eq!(r[1].0, "2026-02-28T00:00:00.000Z");
        assert_eq!(r[2].0, "2026-03-31T00:00:00.000Z");
        assert_eq!(r[3].0, "2026-04-30T00:00:00.000Z");
    }

    #[test]
    fn expand_allday_weekly_uses_fixed_bounds() {
        let r = expand_blocker_instances(
            "2026-03-01T00:00:00.000Z",
            "2026-03-01T23:59:59.000Z",
            true,
            Some(RecurrencePattern::Weekly),
            Some(RecurrenceEnd::Count(2)),
        )
        .expect("all-day weekly");
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].0, "2026-03-01T00:00:00.000Z");
        assert_eq!(r[0].1, "2026-03-01T23:59:59.000Z");
        assert_eq!(r[1].0, "2026-03-08T00:00:00.000Z");
        assert_eq!(r[1].1, "2026-03-08T23:59:59.000Z");
    }

    #[test]
    fn expand_timed_non_canonical_input_fails_closed() {
        // A space-separated input (what a failed normalization could pass
        // through) has no 'T' separator -> the once-parse rejects it instead
        // of slicing a non-canonical " HH:MM:SS" suffix into the DB (M-3).
        let r = expand_blocker_instances(
            "2026-03-01 19:00:00",
            "2026-03-01 21:00:00",
            false,
            Some(RecurrencePattern::Weekly),
            Some(RecurrenceEnd::Count(3)),
        );
        assert!(
            r.is_err(),
            "non-canonical timed input must fail closed, got {:?}",
            r
        );
    }
}

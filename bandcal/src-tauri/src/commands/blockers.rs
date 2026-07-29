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
// Helper: normalize webcal:// → https:// (FEED-08, shared module)
// ---------------------------------------------------------------------------

use crate::feed_url::normalize_feed_url;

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
    pub(crate) id: i64,
    pub(crate) member_id: i64,
    pub(crate) url: String,
    pub(crate) filter_mode: String,
    pub(crate) member_name: String,
}

/// One parsed occurrence from a member's ICS feed, ready to persist.
/// Separates ICS-parsing (`sync_member_feed_inner`) from the DB-write path
/// (`persist_feed_occurrences`) -- Testnaht + Transaktionsgrenze fuer FEED-11
/// (Plan 03-06).
pub(crate) struct FeedOccurrence {
    pub(crate) feed_uid: String,
    pub(crate) title: String,
    pub(crate) start_at: String,
    pub(crate) end_at: String,
    pub(crate) all_day: bool,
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

    let mut occurrences: Vec<FeedOccurrence> = Vec::new();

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

            occurrences.push(FeedOccurrence {
                feed_uid: uid,
                title,
                start_at: start_utc,
                end_at: end_utc,
                all_day,
            });
        }
    }

    // Generation-Token fuer diesen Sync-Lauf -- traegt jede upserted Zeile
    // (last_seen_sync) und ist die Grundlage sowohl fuer das Generation-Delete
    // (FEED-04) als auch fuer den ersatz-gedeckten Legacy-Cleanup (Runde 4).
    let sync_generation = uuid::Uuid::new_v4().to_string();
    let upsert_count =
        persist_feed_occurrences(db, feed.member_id, feed.id, &occurrences, &sync_generation)
            .await?;

    // Update member_feeds row: last_synced_at, event_count, last_error = NULL.
    // WHERE id = ? statt des fruegeren fragilen URL-Matches (member_id, url) --
    // die id ist jetzt ueberall ueber FeedRow.id verfuegbar.
    sqlx::query(
        "UPDATE member_feeds SET last_synced_at = datetime('now'), event_count = ?, last_error = NULL \
         WHERE id = ?"
    )
    .bind(upsert_count as i64)
    .bind(feed.id)
    .execute(db)
    .await
    .map_err(|e| format!("DB-Fehler beim Aktualisieren von member_feeds: {}", e))?;

    Ok(upsert_count)
}

/// Persist one sync run's parsed occurrences for a single feed (FEED-01/04).
///
/// Upsert-Konfliktziel ist `(feed_id, feed_uid)` statt des fruegeren
/// `(member_id, feed_uid)` -- Voraussetzung fuer FEED-01 (Multi-Feed-Mitglieder
/// behalten die Blocker BEIDER Feeds nach sequenziellen Syncs) und fuer die
/// RRULE-Expansion (Plan 03-05), deren synthetische Okkurrenz-Keys sonst ueber
/// zwei Feeds desselben Mitglieds kollidieren wuerden.
///
/// Loesch-Strategie (ersetzt den in Runde 4 gestrichenen Multi-Feed-Reset,
/// siehe 03-01-PLAN.md Objective):
/// 1. Generation-Delete (FEED-04): loescht NUR Zeilen DIESES Feeds, deren
///    `last_seen_sync` nicht der aktuellen Generation entspricht -- drei
///    gebundene Variablen, kein Placeholder-Bau, kein SQLite-999-Limit,
///    egal wie gross der Feed ist (loest zugleich Pitfall 4 / FEED-01+04 als
///    EIN Query statt zwei Patches).
/// 2. Ersatz-gedeckter Legacy-Cleanup: loescht Legacy-Zeilen
///    (`feed_id IS NULL`) dieses Mitglieds NUR, wenn im selben Lauf eine
///    frische Zeile mit identischem `(member_id, feed_uid)` NACHWEISLICH
///    geschrieben wurde (die Subquery liefert exakt die in DIESEM Lauf
///    geschriebenen UIDs). Begruendung: (1) gelöscht wird ausschliesslich, was
///    BEWIESEN ersetzt wurde -- immun gegen 404/Offline/SSRF-Block/0-Events/
///    7-Tage-Cutoff/filter_mode; (2) ein pauschaler NULL-Sweep (fruehere
///    Runde-2-Fehlform) bleibt VERBOTEN -- er haette bei einem 0-Events-Glitch
///    den kompletten konservierten Bestand vernichtet; (3) Legacy-Zeilen,
///    deren UID nie wieder auftaucht, bleiben DAUERHAFT (safe-side, "im
///    Zweifel belegt") -- dieser Code verspricht keinen Cleanup dafuer; (4)
///    ABHAENGIGKEITS-INVARIANTE: der frische INSERT neben der Legacy-NULL-
///    Zeile setzt den Migrations-Drop des NICHT-partiellen Alt-Index
///    `idx_blockers_member_feed_uid` voraus -- ohne den Drop gaebe es statt
///    "Ersatz" nur einen UNIQUE-Fehler; (5) TRANSAKTIONS-EHRLICHKEIT: bis
///    Plan 03-06 (Wave 4) eine sqlx-Transaktion um diese Funktion legt, laeuft
///    Upsert -> Legacy-Delete UNGESCHUETZT -- ein Absturz dazwischen
///    hinterlaesst ein temporaeres Duplikat (Legacy-NULL-Zeile + frische Zeile
///    gleicher UID); das ist KEIN Verlust, der naechste erfolgreiche Lauf
///    raeumt die Legacy-Zeile ersatz-gedeckt ab (geprueft, unkritisch --
///    dokumentiert).
///
/// INVARIANTE (verengt gegenueber einer frueheren, zu weiten Fassung):
/// "loescht `feed_id IS NULL`-Zeilen ausschliesslich ersatz-gedeckt" -- NICHT
/// "kein Sync-Pfad fasst NULL-Zeilen an" (der member-scoped Orphan-Sweep in
/// `sync_all_feeds_inner` ist die dokumentierte Ausnahme fuer Mitglieder ohne
/// jede member_feeds-Zeile).
pub(crate) async fn persist_feed_occurrences(
    pool: &sqlx::SqlitePool,
    member_id: i64,
    feed_id: i64,
    occurrences: &[FeedOccurrence],
    sync_generation: &str,
) -> std::result::Result<usize, String> {
    let mut upsert_count: usize = 0;

    for occ in occurrences {
        sqlx::query(
            "INSERT INTO blockers \
             (member_id, feed_id, feed_uid, source, title, note, start_at, end_at, all_day, last_seen_sync, created_at) \
             VALUES (?, ?, ?, 'feed', ?, NULL, ?, ?, ?, ?, datetime('now')) \
             ON CONFLICT(feed_id, feed_uid) DO UPDATE SET \
               title=excluded.title, start_at=excluded.start_at, \
               end_at=excluded.end_at, all_day=excluded.all_day, last_seen_sync=excluded.last_seen_sync",
        )
        .bind(member_id)
        .bind(feed_id)
        .bind(&occ.feed_uid)
        .bind(&occ.title)
        .bind(&occ.start_at)
        .bind(&occ.end_at)
        .bind(if occ.all_day { 1i64 } else { 0i64 })
        .bind(sync_generation)
        .execute(pool)
        .await
        .map_err(|e| {
            let msg = e.to_string();
            if msg.contains("FOREIGN KEY constraint failed") {
                // Der Feed wurde WAEHREND dieses Syncs geloescht (delete_member_feed
                // laeuft bewusst guard-frei, W3-Ruling) -- der ON DELETE CASCADE
                // (FK=ON per sqlx-Default) hat feed_id inzwischen ungueltig
                // gemacht. Dieser Fehlerpfad ist NEU seit FK=ON + feed_id-Bindung;
                // die Kaskade raeumt die Teilergebnisse des gelöschten Feeds
                // selbst auf (kein Datenschaden), der Lauf fuer diesen Feed bricht
                // hier lediglich ab.
                "Feed wurde waehrend des Syncs geloescht -- der Lauf fuer diesen Feed wurde abgebrochen (bereits importierte Sperrtermine des Feeds entfernt die aktive Kaskade)".to_string()
            } else {
                format!("DB-Fehler: {}", msg)
            }
        })?;

        upsert_count += 1;
    }

    if occurrences.is_empty() {
        // Zero-Events-Guard (jetzt feed_id-gescoped statt member_id-gescoped):
        // liefert der Feed 0 Events, aber es existieren bereits Feed-Blocker
        // dieses Feeds, ist das vermutlich ein Server-Glitch (leerer Body bei
        // 200 OK) -- Loeschung ueberspringen, um Datenverlust zu vermeiden.
        let existing_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM blockers WHERE feed_id = ? AND source = 'feed'")
                .bind(feed_id)
                .fetch_one(pool)
                .await
                .map_err(|e| format!("DB-Fehler: {}", e))?;

        if existing_count > 0 {
            log::warn!(
                "Feed {} lieferte 0 Events, aber {} Feed-Blocker existieren -- ueberspringe Loeschung (Schutz vor Datenverlust)",
                feed_id, existing_count
            );
            // Skip deletion entirely -- keep existing blockers safe
        }
        // else: keine existierenden Feed-Blocker und keine neuen -- nichts zu tun.
    } else {
        // Generation-Delete (FEED-01/04): ersetzt den alten NOT-IN-Delete samt
        // manuellem Placeholder-Bau -- drei gebundene Variablen statt einer
        // dynamisch wachsenden IN-Liste, kein SQLite-999-Variablenlimit.
        sqlx::query(
            "DELETE FROM blockers WHERE feed_id = ? AND source = 'feed' \
             AND (last_seen_sync IS NULL OR last_seen_sync <> ?)",
        )
        .bind(feed_id)
        .bind(sync_generation)
        .execute(pool)
        .await
        .map_err(|e| format!("DB-Fehler beim Löschen: {}", e))?;

        // Ersatz-gedeckter Legacy-Cleanup (siehe Funktions-Doc oben).
        sqlx::query(
            "DELETE FROM blockers WHERE member_id = ? AND source = 'feed' AND feed_id IS NULL \
             AND feed_uid IN (\
               SELECT feed_uid FROM blockers WHERE feed_id = ? AND source = 'feed' AND last_seen_sync = ?\
             )",
        )
        .bind(member_id)
        .bind(feed_id)
        .bind(sync_generation)
        .execute(pool)
        .await
        .map_err(|e| format!("DB-Fehler beim Legacy-Cleanup: {}", e))?;
    }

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
        "SELECT mf.id, mf.member_id, mf.url, mf.filter_mode, m.name as member_name \
         FROM member_feeds mf \
         JOIN members m ON m.id = mf.member_id \
         WHERE mf.enabled = 1 AND m.active = 1",
    )
    .fetch_all(db)
    .await?;

    let feeds: Vec<FeedRow> = rows
        .into_iter()
        .map(|r| FeedRow {
            id: r.get("id"),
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
                // Update last_error in member_feeds -- WHERE id = ? (fragiles
                // URL-Match ersetzt, die id ist jetzt ueber FeedRow.id verfuegbar).
                let _ = sqlx::query("UPDATE member_feeds SET last_error = ? WHERE id = ?")
                    .bind(e)
                    .bind(feed.id)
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

    // Clean up orphaned feed blockers (from feeds that were deleted while app was closed).
    //
    // Member-scoped Sweep (bestehend, UNVERAENDERT): loescht bewusst AUCH
    // konservierte feed_id IS NULL-Zeilen von Mitgliedern OHNE einzige
    // member_feeds-Zeile. Das ist gewollt und konsistent (Befund 5): (1) es
    // ist exakt die Semantik des Migrations-Catch-alls; (2) nach dem
    // Task-3-Umbau von delete_member_feed (gezielter feed_id = ?-Delete trifft
    // NULL nie) ist dieser Sweep der EINZIGE Pfad, der Legacy-NULL-Zeilen
    // eines Mitglieds entfernt, das ALLE Feeds geloescht hat -- ohne ihn
    // blockierten diese Zeilen dauerhaft Termine, obwohl gar kein Feed mehr
    // konfiguriert ist (der Task-3-Backfill greift nur beim Uebergang auf
    // GENAU EINEN Feed). (3) Der Sweep laeuft nur im Bulk-Sync und trifft per
    // source='feed' weder manuelle noch caldav-Zeilen. Siehe auch die
    // Invariante an `persist_feed_occurrences` oben -- diese Stelle ist die
    // dokumentierte Ausnahme davon. Randfall: bei komplett leerer
    // member_feeds-Tabelle trifft die Subquery global -- dieselbe Semantik
    // ("kein Feed existiert -> keine feed-staemmigen Blocker"), nur bandweit.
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

    // Feed-scoped Sweep (NEU, B12 + Befund 3-korrigiert): der ON DELETE
    // CASCADE-FK auf blockers.feed_id ist zwar AKTIV (sqlx-Default FK=ON),
    // dieser explizite Sweep bleibt als deterministisches Reparaturnetz fuer
    // Bestaende, die einer Kaskade entgangen sind (z.B. Zeilen aus Sitzungen/
    // Tools mit abweichendem PRAGMA oder Test-Fixtures) -- er ist NICHT der
    // einzige Mechanismus, behauptet das auch nicht, und ist idempotent-
    // harmlos. Das `feed_id IS NOT NULL` macht explizit, dass dieser Sweep
    // konservierte NULL-Zeilen NIE trifft. Beide NOT-IN-Subselects sind
    // konstante Subqueries ohne Placeholder-Bau (kein 999-Limit).
    if let Err(e) = sqlx::query(
        "DELETE FROM blockers WHERE source = 'feed' AND feed_id IS NOT NULL \
         AND feed_id NOT IN (SELECT id FROM member_feeds)",
    )
    .execute(db)
    .await
    {
        log::error!(
            "Feed-gescopter Orphan-Cleanup verwaister Feed-Blocker fehlgeschlagen: {}",
            e
        );
        failed.push(SyncError {
            member_name: "Aufräumen verwaister Sperrtermine (Feed-Scope)".to_string(),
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
        "SELECT mf.id, mf.member_id, mf.url, mf.filter_mode, m.name as member_name \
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
            id: r.get("id"),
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
                // WHERE id = ? (fragiles URL-Match ersetzt, siehe sync_all_feeds_inner).
                let _ = sqlx::query("UPDATE member_feeds SET last_error = ? WHERE id = ?")
                    .bind(e)
                    .bind(feed.id)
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
    use sqlx::Row;
    use std::sync::atomic::AtomicBool;

    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        tauri::async_runtime::block_on(fut)
    }

    // -----------------------------------------------------------------------
    // Migration-Datenstatements (FEED-01/04) als Test-Konstanten.
    //
    // setup_pool() migriert immer bis HEAD -- die Datenschritte der Migration
    // (Normalisierung, Merge, Dedupe, Backfill, Catch-all) werden hier daher
    // als eigenstaendig ausfuehrbare SQL-Konstanten nachgebildet und gegen
    // eigens geseedete Pre-Migrations-Zustaende gefahren. Der Drift-Guard-Test
    // unten vergleicht sie (whitespace-normalisiert, robust gegen CRLF/LF- und
    // Einrueckungs-Unterschiede) gegen den ECHTEN Inhalt der Migrationsdatei.
    // -----------------------------------------------------------------------

    const NORMALIZE_WEBCAL_SQL: &str = "UPDATE member_feeds SET url = 'https://' || substr(url, 10) WHERE lower(substr(url, 1, 9)) = 'webcal://';";
    const NORMALIZE_WEBCALS_SQL: &str = "UPDATE member_feeds SET url = 'https://' || substr(url, 11) WHERE lower(substr(url, 1, 10)) = 'webcals://';";
    const MERGE_FILTER_MODE_SQL: &str = "UPDATE member_feeds SET filter_mode = 'all' \
         WHERE filter_mode <> 'all' \
           AND EXISTS ( \
             SELECT 1 FROM member_feeds mf2 \
             WHERE mf2.member_id = member_feeds.member_id \
               AND mf2.url = member_feeds.url \
               AND mf2.id <> member_feeds.id \
               AND mf2.filter_mode = 'all' \
           );";
    const MERGE_LABEL_SQL: &str = "UPDATE member_feeds SET label = ( \
             SELECT group_concat(l, ' + ' ORDER BY l) FROM ( \
                 SELECT DISTINCT mf2.label AS l FROM member_feeds mf2 \
                 WHERE mf2.member_id = member_feeds.member_id \
                   AND mf2.url = member_feeds.url \
                   AND mf2.label <> '' \
             ) \
         ) \
         WHERE member_feeds.id = ( \
             SELECT mf3.id FROM member_feeds mf3 \
             WHERE mf3.member_id = member_feeds.member_id AND mf3.url = member_feeds.url \
             ORDER BY mf3.enabled DESC, mf3.id DESC LIMIT 1 \
         ) \
         AND EXISTS ( \
             SELECT 1 FROM member_feeds mf2 \
             WHERE mf2.member_id = member_feeds.member_id \
               AND mf2.url = member_feeds.url \
               AND mf2.id <> member_feeds.id \
               AND mf2.label <> '' \
               AND mf2.label <> member_feeds.label \
         );";
    const DEDUPE_SQL: &str = "DELETE FROM member_feeds WHERE id NOT IN ( \
             SELECT keep_id FROM ( \
                 SELECT id AS keep_id, \
                        ROW_NUMBER() OVER ( \
                            PARTITION BY member_id, url \
                            ORDER BY enabled DESC, \
                                     CASE WHEN filter_mode = 'all' THEN 0 ELSE 1 END, \
                                     id DESC \
                        ) AS rn \
                 FROM member_feeds \
             ) WHERE rn = 1 \
         );";
    const BACKFILL_SQL: &str = "UPDATE blockers SET feed_id = ( \
             SELECT mf.id FROM member_feeds mf WHERE mf.member_id = blockers.member_id \
         ) \
         WHERE source = 'feed' \
           AND feed_id IS NULL \
           AND (SELECT COUNT(*) FROM member_feeds mf2 WHERE mf2.member_id = blockers.member_id) = 1;";
    const CATCHALL_SQL: &str = "DELETE FROM blockers \
         WHERE source = 'feed' \
           AND feed_id IS NULL \
           AND NOT EXISTS (SELECT 1 FROM member_feeds mf WHERE mf.member_id = blockers.member_id);";
    const CALDAV_INDEX_CREATE_SQL: &str = "CREATE UNIQUE INDEX IF NOT EXISTS idx_blockers_caldav_member_uid \
             ON blockers(member_id, feed_uid) WHERE source = 'caldav';";

    /// Kollabiert beliebige Whitespace-Laeufe zu einem Leerzeichen -- macht
    /// den Drift-Vergleich robust gegen CRLF/LF- und Einrueckungs-
    /// Unterschiede zwischen dieser Test-Konstante und der migrations/*.sql-
    /// Datei, ohne die inhaltliche Pruefung selbst abzuschwaechen.
    fn normalize_sql_ws(s: &str) -> String {
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// Guard gegen Drift zwischen den obigen Test-Konstanten und der echten
    /// Migrationsdatei (Kern-Statements: beide Normalisierungs-UPDATEs, beide
    /// Merge-UPDATEs, Dedupe-DELETE, Backfill-UPDATE, Catch-all-DELETE und das
    /// `CREATE UNIQUE INDEX ... WHERE source = 'caldav'`).
    #[test]
    fn migration_sql_statements_match_source_file() {
        let migration = normalize_sql_ws(include_str!(
            "../../migrations/20260722000017_feed_id_and_conditional_get.sql"
        ));
        for (name, stmt) in [
            ("NORMALIZE_WEBCAL_SQL", NORMALIZE_WEBCAL_SQL),
            ("NORMALIZE_WEBCALS_SQL", NORMALIZE_WEBCALS_SQL),
            ("MERGE_FILTER_MODE_SQL", MERGE_FILTER_MODE_SQL),
            ("MERGE_LABEL_SQL", MERGE_LABEL_SQL),
            ("DEDUPE_SQL", DEDUPE_SQL),
            ("BACKFILL_SQL", BACKFILL_SQL),
            ("CATCHALL_SQL", CATCHALL_SQL),
            ("CALDAV_INDEX_CREATE_SQL", CALDAV_INDEX_CREATE_SQL),
        ] {
            let stmt_norm = normalize_sql_ws(stmt);
            assert!(
                migration.contains(&stmt_norm),
                "{} ist (whitespace-normalisiert) nicht mehr wortgleich in der Migrationsdatei enthalten",
                name
            );
        }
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

    // -----------------------------------------------------------------------
    // FEED-01/04: feed_id-Migration + Generation-Delete + ersatz-gedeckter
    // Legacy-Cleanup.
    // -----------------------------------------------------------------------

    /// Post-Migrations-Schema mit feed_id = NULL-Blockern seeden. Faelle:
    /// Mitglied mit 1 ENABLED Feed und Mitglied mit 1 DISABLED Feed (B2!) --
    /// beide werden backfilled. Zusaetzlich Fidelitaets-Assert (Befund 3c):
    /// PRAGMA foreign_keys liefert 1 auf dem Test-Pool.
    #[test]
    fn feed_id_migration_backfill_single_feed() {
        block_on(async {
            let pool = setup_pool().await;

            let fk: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
                .fetch_one(&pool)
                .await
                .expect("pragma foreign_keys");
            assert_eq!(fk, 1, "FK-Enforcement muss per sqlx-Default AN sein");

            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (1, 'A', 'a@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member a");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES (10, 1, 'https://a.test/f.ics', 1)",
            )
            .execute(&pool)
            .await
            .expect("feed a (enabled)");
            sqlx::query(
                "INSERT INTO blockers (member_id, start_at, end_at, title, source, feed_uid) \
                 VALUES (1, '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'A Blocker', 'feed', 'uid-a')",
            )
            .execute(&pool)
            .await
            .expect("blocker a");

            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (2, 'B', 'b@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member b");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES (20, 2, 'https://b.test/f.ics', 0)",
            )
            .execute(&pool)
            .await
            .expect("feed b (disabled)");
            sqlx::query(
                "INSERT INTO blockers (member_id, start_at, end_at, title, source, feed_uid) \
                 VALUES (2, '2026-06-02T00:00:00.000Z', '2026-06-02T23:59:59.000Z', 'B Blocker', 'feed', 'uid-b')",
            )
            .execute(&pool)
            .await
            .expect("blocker b");

            sqlx::query(BACKFILL_SQL)
                .execute(&pool)
                .await
                .expect("backfill");

            let feed_id_a: Option<i64> =
                sqlx::query_scalar("SELECT feed_id FROM blockers WHERE feed_uid = 'uid-a'")
                    .fetch_one(&pool)
                    .await
                    .expect("select a");
            assert_eq!(feed_id_a, Some(10), "enabled Single-Feed muss backfilled werden");

            let feed_id_b: Option<i64> =
                sqlx::query_scalar("SELECT feed_id FROM blockers WHERE feed_uid = 'uid-b'")
                    .fetch_one(&pool)
                    .await
                    .expect("select b");
            assert_eq!(
                feed_id_b,
                Some(20),
                "auch ein DISABLED Single-Feed ist die eindeutige Herkunft (B2)"
            );
        });
    }

    /// Vier Konstellationen: Normalisierung -> Merge (3a filter_mode-Hebung,
    /// 3b Label-Verkettung) -> Dedupe. Da das HEAD-Schema den
    /// idx_member_feeds_member_url-Index bereits enthaelt, wird er zuerst
    /// gedroppt (repliziert die reale Pre-Dedupe-Reihenfolge) und am Ende
    /// wieder angelegt.
    #[test]
    fn feed_dedupe_normalizes_merges_and_keeps_best_row() {
        block_on(async {
            let pool = setup_pool().await;

            sqlx::query("DROP INDEX idx_member_feeds_member_url")
                .execute(&pool)
                .await
                .expect("drop unique index (Pre-Dedupe-Zustand replizieren)");

            // Mitglied A: disabled webcal-Variante (id 10, label 'Privat') +
            // enabled https (id 25, all_day, leeres Label).
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (1, 'A', 'a@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member a");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled, filter_mode, label) VALUES \
                 (10, 1, 'webcal://x/a.ics', 0, 'all', 'Privat'), \
                 (25, 1, 'https://x/a.ics', 1, 'all_day', '')",
            )
            .execute(&pool)
            .await
            .expect("feeds a");
            // Legacy-NULL-Blocker fuer Mitglied A (Kaskaden-Invarianz-Probe).
            sqlx::query(
                "INSERT INTO blockers (member_id, start_at, end_at, title, source, feed_uid) \
                 VALUES (1, '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'A Legacy', 'feed', 'uid-a-legacy')",
            )
            .execute(&pool)
            .await
            .expect("legacy blocker a");

            // Mitglied B: zwei enabled Feeds, gleiche normalisierte URL,
            // filter_mode 'all_day' (30) vs 'all' (40).
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (2, 'B', 'b@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member b");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled, filter_mode, label) VALUES \
                 (30, 2, 'https://y/b.ics', 1, 'all_day', ''), \
                 (40, 2, 'https://y/b.ics', 1, 'all', '')",
            )
            .execute(&pool)
            .await
            .expect("feeds b");

            // Mitglied C: zwei attribut-identische Zeilen (50, 60) -> MAX-id-Tie-Break.
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (3, 'C', 'c@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member c");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled, filter_mode, label) VALUES \
                 (50, 3, 'https://z/c.ics', 1, 'all', ''), \
                 (60, 3, 'https://z/c.ics', 1, 'all', '')",
            )
            .execute(&pool)
            .await
            .expect("feeds c");

            // Mitglied D (Teil-3d-Realfall): zwei verschiedene nicht-leere Labels.
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (4, 'D', 'd@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member d");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled, filter_mode, label) VALUES \
                 (70, 4, 'webcal://x/d.ics', 1, 'all', 'Handy-Kalender'), \
                 (80, 4, 'https://x/d.ics', 1, 'all', 'Arbeit')",
            )
            .execute(&pool)
            .await
            .expect("feeds d");

            sqlx::query(NORMALIZE_WEBCAL_SQL)
                .execute(&pool)
                .await
                .expect("normalize webcal");
            sqlx::query(NORMALIZE_WEBCALS_SQL)
                .execute(&pool)
                .await
                .expect("normalize webcals");
            sqlx::query(MERGE_FILTER_MODE_SQL)
                .execute(&pool)
                .await
                .expect("merge filter_mode (3a)");
            sqlx::query(MERGE_LABEL_SQL)
                .execute(&pool)
                .await
                .expect("merge label (3b)");

            let legacy_before: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM blockers WHERE feed_uid = 'uid-a-legacy'",
            )
            .fetch_one(&pool)
            .await
            .expect("legacy count before dedupe");
            assert_eq!(legacy_before, 1);

            sqlx::query(DEDUPE_SQL)
                .execute(&pool)
                .await
                .expect("dedupe");

            // Kaskaden-Invariante: Dedupe VOR Backfill kann nichts kaskadieren --
            // die Legacy-NULL-Zeile existiert unveraendert.
            let legacy_after_dedupe: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM blockers WHERE feed_uid = 'uid-a-legacy'",
            )
            .fetch_one(&pool)
            .await
            .expect("legacy count after dedupe");
            assert_eq!(
                legacy_after_dedupe, 1,
                "Dedupe VOR Backfill darf nichts kaskadieren (jedes feed_id ist noch NULL)"
            );

            sqlx::query(BACKFILL_SQL)
                .execute(&pool)
                .await
                .expect("backfill");

            // A4-Regression: Single-Feed nach Dedupe -> Legacy traegt feed_id=25.
            let legacy_feed_id: Option<i64> = sqlx::query_scalar(
                "SELECT feed_id FROM blockers WHERE feed_uid = 'uid-a-legacy'",
            )
            .fetch_one(&pool)
            .await
            .expect("legacy feed_id after backfill");
            assert_eq!(legacy_feed_id, Some(25));

            // Konstellation A: genau 1 Zeile, id=25, url https, filter_mode='all', label='Privat'.
            let rows_a = sqlx::query("SELECT id, url, filter_mode, label FROM member_feeds WHERE member_id = 1")
                .fetch_all(&pool)
                .await
                .expect("member a feeds");
            assert_eq!(rows_a.len(), 1);
            assert_eq!(rows_a[0].get::<i64, _>("id"), 25);
            assert_eq!(rows_a[0].get::<String, _>("url"), "https://x/a.ics");
            assert_eq!(rows_a[0].get::<String, _>("filter_mode"), "all");
            assert_eq!(rows_a[0].get::<String, _>("label"), "Privat");

            // Konstellation B: id 40 ueberlebt mit filter_mode='all'.
            let rows_b = sqlx::query("SELECT id, filter_mode FROM member_feeds WHERE member_id = 2")
                .fetch_all(&pool)
                .await
                .expect("member b feeds");
            assert_eq!(rows_b.len(), 1);
            assert_eq!(rows_b[0].get::<i64, _>("id"), 40);
            assert_eq!(rows_b[0].get::<String, _>("filter_mode"), "all");

            // Konstellation C: MAX-id-Tie-Break -> id 60 ueberlebt.
            let ids_c: Vec<i64> = sqlx::query_scalar("SELECT id FROM member_feeds WHERE member_id = 3")
                .fetch_all(&pool)
                .await
                .expect("member c feeds");
            assert_eq!(ids_c, vec![60]);

            // Konstellation D: id 80 ueberlebt mit label='Arbeit + Handy-Kalender'
            // (Verkettung, alphabetisch -- KEIN stiller Verlust des Verlierer-Labels).
            let rows_d = sqlx::query("SELECT id, label FROM member_feeds WHERE member_id = 4")
                .fetch_all(&pool)
                .await
                .expect("member d feeds");
            assert_eq!(rows_d.len(), 1);
            assert_eq!(rows_d[0].get::<i64, _>("id"), 80);
            assert_eq!(rows_d[0].get::<String, _>("label"), "Arbeit + Handy-Kalender");

            sqlx::query("CREATE UNIQUE INDEX idx_member_feeds_member_url ON member_feeds(member_id, url)")
                .execute(&pool)
                .await
                .expect("recreate unique index");
        });
    }

    /// Fuenf Konstellationen (Runde 4 -- der Reset ist weg, die konservierte
    /// Klasse ist GROESSER): alle Migrations-Datenstatements laufen lassen,
    /// asserten, dass NUR Zero-Feed-Zeilen entfernt werden.
    #[test]
    fn feed_id_migration_preserves_unrebuildable() {
        block_on(async {
            let pool = setup_pool().await;

            // (1) INAKTIVES Mitglied mit 2 Feeds (verschiedene URLs) -> ERHALTEN.
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (1, 'M1', 'm1@test.local', 0)",
            )
            .execute(&pool)
            .await
            .expect("m1");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES \
                 (10, 1, 'https://m1.test/a.ics', 1), (11, 1, 'https://m1.test/b.ics', 1)",
            )
            .execute(&pool)
            .await
            .expect("feeds m1");
            sqlx::query(
                "INSERT INTO blockers (member_id, start_at, end_at, title, source, feed_uid) \
                 VALUES (1, '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'M1', 'feed', 'uid-m1')",
            )
            .execute(&pool)
            .await
            .expect("blocker m1");

            // (2) aktives Mitglied mit 2 DISABLED Feeds -> ERHALTEN.
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (2, 'M2', 'm2@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("m2");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES \
                 (20, 2, 'https://m2.test/a.ics', 0), (21, 2, 'https://m2.test/b.ics', 0)",
            )
            .execute(&pool)
            .await
            .expect("feeds m2");
            sqlx::query(
                "INSERT INTO blockers (member_id, start_at, end_at, title, source, feed_uid) \
                 VALUES (2, '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'M2', 'feed', 'uid-m2')",
            )
            .execute(&pool)
            .await
            .expect("blocker m2");

            // (3) aktives Mitglied mit 1 enabled + 1 disabled Feed (GEMISCHT) -> ERHALTEN.
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (3, 'M3', 'm3@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("m3");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES \
                 (30, 3, 'https://m3.test/a.ics', 1), (31, 3, 'https://m3.test/b.ics', 0)",
            )
            .execute(&pool)
            .await
            .expect("feeds m3");
            sqlx::query(
                "INSERT INTO blockers (member_id, start_at, end_at, title, source, feed_uid) \
                 VALUES (3, '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'M3', 'feed', 'uid-m3')",
            )
            .execute(&pool)
            .await
            .expect("blocker m3");

            // (4) aktives Mitglied mit 2 ENABLED Feeds (verschiedene URLs) -- der
            // fruehere Reset-Fall, jetzt konserviert.
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (4, 'M4', 'm4@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("m4");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES \
                 (40, 4, 'https://m4.test/a.ics', 1), (41, 4, 'https://m4.test/b.ics', 1)",
            )
            .execute(&pool)
            .await
            .expect("feeds m4");
            sqlx::query(
                "INSERT INTO blockers (member_id, start_at, end_at, title, source, feed_uid) \
                 VALUES (4, '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'M4', 'feed', 'uid-m4')",
            )
            .execute(&pool)
            .await
            .expect("blocker m4");

            // (5) Mitglied ohne member_feeds-Zeile -> Catch-all loescht.
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (5, 'M5', 'm5@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("m5");
            sqlx::query(
                "INSERT INTO blockers (member_id, start_at, end_at, title, source, feed_uid) \
                 VALUES (5, '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'M5', 'feed', 'uid-m5')",
            )
            .execute(&pool)
            .await
            .expect("blocker m5");

            sqlx::query(NORMALIZE_WEBCAL_SQL)
                .execute(&pool)
                .await
                .expect("normalize webcal");
            sqlx::query(NORMALIZE_WEBCALS_SQL)
                .execute(&pool)
                .await
                .expect("normalize webcals");
            sqlx::query(MERGE_FILTER_MODE_SQL)
                .execute(&pool)
                .await
                .expect("merge filter_mode");
            sqlx::query(MERGE_LABEL_SQL)
                .execute(&pool)
                .await
                .expect("merge label");
            sqlx::query(DEDUPE_SQL)
                .execute(&pool)
                .await
                .expect("dedupe");
            sqlx::query(BACKFILL_SQL)
                .execute(&pool)
                .await
                .expect("backfill");
            sqlx::query(CATCHALL_SQL)
                .execute(&pool)
                .await
                .expect("catchall");

            for (uid, label) in [
                ("uid-m1", "M1 (inaktiv, 2 Feeds)"),
                ("uid-m2", "M2 (2 disabled Feeds)"),
                ("uid-m3", "M3 (gemischt enabled+disabled)"),
                ("uid-m4", "M4 (2 enabled Feeds, frueherer Reset-Fall)"),
            ] {
                let feed_id: Option<i64> =
                    sqlx::query_scalar("SELECT feed_id FROM blockers WHERE feed_uid = ?")
                        .bind(uid)
                        .fetch_one(&pool)
                        .await
                        .unwrap_or_else(|_| panic!("{} Zeile fehlt", label));
                assert_eq!(
                    feed_id, None,
                    "{}: Zeile mit mehr als einem Feed muss konserviert (NULL) bleiben",
                    label
                );
            }

            let count_m5: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM blockers WHERE feed_uid = 'uid-m5'")
                    .fetch_one(&pool)
                    .await
                    .expect("count m5");
            assert_eq!(
                count_m5, 0,
                "Zero-Feed-Mitglied: Catch-all muss die Zeile geloescht haben"
            );

            // Invarianten-Assert: keine feed_id IS NULL-Zeile mehr, deren
            // Mitglied genau 1 (Backfill) oder 0 (Catch-all) Feeds hat.
            let leftover: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM blockers b WHERE b.source = 'feed' AND b.feed_id IS NULL \
                 AND (SELECT COUNT(*) FROM member_feeds mf WHERE mf.member_id = b.member_id) <= 1",
            )
            .fetch_one(&pool)
            .await
            .expect("invariant count");
            assert_eq!(leftover, 0);
        });
    }

    /// persist_feed_occurrences zweimal aufrufen (Feed 10 mit Set A + Generation
    /// G1, Feed 20 mit Set B + Generation G2) -- nach dem zweiten Lauf muessen
    /// die Blocker BEIDER Feeds existieren (kein gegenseitiges Wegputzen mehr).
    #[test]
    fn multi_feed_survives_sequential_sync() {
        block_on(async {
            let pool = setup_pool().await;
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (1, 'M1', 'm1@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES \
                 (10, 1, 'https://feed-one.test/a.ics', 1), (20, 1, 'https://feed-two.test/b.ics', 1)",
            )
            .execute(&pool)
            .await
            .expect("feeds");

            let occ_a = vec![FeedOccurrence {
                feed_uid: "uid-feed1".to_string(),
                title: "Feed1 Blocker".to_string(),
                start_at: "2026-06-01T00:00:00.000Z".to_string(),
                end_at: "2026-06-01T23:59:59.000Z".to_string(),
                all_day: true,
            }];
            persist_feed_occurrences(&pool, 1, 10, &occ_a, "gen-1")
                .await
                .expect("persist feed 10");

            let occ_b = vec![FeedOccurrence {
                feed_uid: "uid-feed2".to_string(),
                title: "Feed2 Blocker".to_string(),
                start_at: "2026-06-02T00:00:00.000Z".to_string(),
                end_at: "2026-06-02T23:59:59.000Z".to_string(),
                all_day: true,
            }];
            persist_feed_occurrences(&pool, 1, 20, &occ_b, "gen-2")
                .await
                .expect("persist feed 20");

            let count_feed1: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM blockers WHERE feed_uid = 'uid-feed1' AND feed_id = 10",
            )
            .fetch_one(&pool)
            .await
            .expect("count feed1");
            assert_eq!(
                count_feed1, 1,
                "Feed-1-Blocker muss nach dem Sync von Feed 2 weiterhin existieren"
            );

            let count_feed2: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM blockers WHERE feed_uid = 'uid-feed2' AND feed_id = 20",
            )
            .fetch_one(&pool)
            .await
            .expect("count feed2");
            assert_eq!(count_feed2, 1);
        });
    }

    /// Szenario 1: 1200 Blocker mit altem Generation-Token fuer einen Feed
    /// seeden, persist_feed_occurrences mit kleinem neuen Set + neuem Token ->
    /// genau die nicht mehr gesehenen Zeilen weg, KEIN SQL-Fehler (kein
    /// SQLite-999-Variablenlimit). Szenario 2 (Legacy-Skalen-Beweis): 1100
    /// feed_id IS NULL-Zeilen seeden, deren feed_uids den 1100 Occurrences
    /// eines Laufs entsprechen -> EIN Aufruf ersetzt alle 1100 ohne Fehler.
    #[test]
    fn generation_delete_handles_large_uid_set() {
        block_on(async {
            let pool = setup_pool().await;
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (1, 'M1', 'm1@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES (10, 1, 'https://big.test/a.ics', 1)",
            )
            .execute(&pool)
            .await
            .expect("feed");

            for i in 0..1200 {
                sqlx::query(
                    "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title, last_seen_sync) \
                     VALUES (1, 10, ?, 'feed', '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'Big', 'gen-old')",
                )
                .bind(format!("uid-big-{}", i))
                .execute(&pool)
                .await
                .expect("seed big uid");
            }

            let small_occ = vec![FeedOccurrence {
                feed_uid: "uid-big-0".to_string(),
                title: "Big".to_string(),
                start_at: "2026-06-01T00:00:00.000Z".to_string(),
                end_at: "2026-06-01T23:59:59.000Z".to_string(),
                all_day: true,
            }];
            persist_feed_occurrences(&pool, 1, 10, &small_occ, "gen-new")
                .await
                .expect("persist small set over 1200 stale rows");

            let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM blockers WHERE feed_id = 10")
                .fetch_one(&pool)
                .await
                .expect("count remaining");
            assert_eq!(
                remaining, 1,
                "nur die im neuen Lauf gesehene Zeile darf uebrig bleiben, kein SQL-Fehler bei >999 UIDs"
            );

            // Szenario 2: eigener Feed + Mitglied, 1100 Legacy-NULL-Zeilen.
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (2, 'M2', 'm2@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member2");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES (99, 2, 'https://legacy.test/a.ics', 1)",
            )
            .execute(&pool)
            .await
            .expect("feed2");

            let mut legacy_occ: Vec<FeedOccurrence> = Vec::new();
            for i in 0..1100 {
                let uid = format!("uid-legacy-{}", i);
                sqlx::query(
                    "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title) \
                     VALUES (2, NULL, ?, 'feed', '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'Legacy')",
                )
                .bind(&uid)
                .execute(&pool)
                .await
                .expect("seed legacy row");
                legacy_occ.push(FeedOccurrence {
                    feed_uid: uid,
                    title: "Legacy".to_string(),
                    start_at: "2026-06-01T00:00:00.000Z".to_string(),
                    end_at: "2026-06-01T23:59:59.000Z".to_string(),
                    all_day: true,
                });
            }

            persist_feed_occurrences(&pool, 2, 99, &legacy_occ, "gen-legacy-replace")
                .await
                .expect("ein Aufruf ersetzt alle 1100 Legacy-Zeilen ohne SQL-Fehler");

            let legacy_remaining: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM blockers WHERE member_id = 2 AND feed_id IS NULL",
            )
            .fetch_one(&pool)
            .await
            .expect("count legacy remaining");
            assert_eq!(
                legacy_remaining, 0,
                "alle 1100 Legacy-Zeilen muessen ersatz-gedeckt ersetzt worden sein"
            );

            let fresh_remaining: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM blockers WHERE feed_id = 99")
                    .fetch_one(&pool)
                    .await
                    .expect("count fresh remaining");
            assert_eq!(fresh_remaining, 1100);
        });
    }

    /// Mitglied 1 mit Feed 10, drei Legacy-Zeilen (feed_id IS NULL, feed_uid
    /// 'uid-A'/'uid-B'/'uid-C'), ein manueller Blocker; Mitglied 2 mit eigener
    /// Legacy-Zeile feed_uid 'uid-A' (Scoping-Probe). persist_feed_occurrences
    /// fuer Feed 10 mit Occurrence-Set {'uid-A'} und frischer Generation ->
    /// Mitglied-1-Legacy 'uid-A' GELOESCHT (Ersatz bewiesen), 'uid-B'/'uid-C'
    /// EXISTIEREN unveraendert, die frische Feed-10-Zeile 'uid-A' existiert,
    /// der manuelle Blocker unangetastet, und Mitglied-2s 'uid-A'-Legacy-Zeile
    /// EXISTIERT (member_id-Scope!). Zweiter Teilfall: leeres Set (0-Events-
    /// Glitch) -> alle verbliebenen Legacy-Zeilen existieren weiterhin.
    #[test]
    fn legacy_null_rows_replaced_only_with_proof() {
        block_on(async {
            let pool = setup_pool().await;
            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (1, 'M1', 'm1@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member1");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES (10, 1, 'https://legacy.test/a.ics', 1)",
            )
            .execute(&pool)
            .await
            .expect("feed10");
            for uid in ["uid-A", "uid-B", "uid-C"] {
                sqlx::query(
                    "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title) \
                     VALUES (1, NULL, ?, 'feed', '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'Legacy')",
                )
                .bind(uid)
                .execute(&pool)
                .await
                .expect("legacy row");
            }
            sqlx::query(
                "INSERT INTO blockers (member_id, start_at, end_at, title, source) \
                 VALUES (1, '2026-06-05T00:00:00.000Z', '2026-06-05T23:59:59.000Z', 'Manuell', 'manual')",
            )
            .execute(&pool)
            .await
            .expect("manual blocker");

            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (2, 'M2', 'm2@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member2");
            sqlx::query(
                "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title) \
                 VALUES (2, NULL, 'uid-A', 'feed', '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'Legacy2')",
            )
            .execute(&pool)
            .await
            .expect("member2 legacy");

            let occ = vec![FeedOccurrence {
                feed_uid: "uid-A".to_string(),
                title: "Frisch".to_string(),
                start_at: "2026-06-01T00:00:00.000Z".to_string(),
                end_at: "2026-06-01T23:59:59.000Z".to_string(),
                all_day: true,
            }];
            persist_feed_occurrences(&pool, 1, 10, &occ, "gen-1")
                .await
                .expect("persist with proof");

            let m1_legacy_a: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM blockers WHERE member_id = 1 AND feed_id IS NULL AND feed_uid = 'uid-A'",
            )
            .fetch_one(&pool)
            .await
            .expect("m1 legacy a");
            assert_eq!(m1_legacy_a, 0, "Legacy uid-A muss ersatz-gedeckt geloescht sein");

            for uid in ["uid-B", "uid-C"] {
                let count: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM blockers WHERE member_id = 1 AND feed_id IS NULL AND feed_uid = ?",
                )
                .bind(uid)
                .fetch_one(&pool)
                .await
                .expect("legacy remaining");
                assert_eq!(count, 1, "{} ohne Ersatz muss unveraendert bleiben", uid);
            }

            let fresh: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM blockers WHERE feed_id = 10 AND feed_uid = 'uid-A'",
            )
            .fetch_one(&pool)
            .await
            .expect("fresh row");
            assert_eq!(fresh, 1);

            let manual_count: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM blockers WHERE member_id = 1 AND source = 'manual'")
                    .fetch_one(&pool)
                    .await
                    .expect("manual count");
            assert_eq!(manual_count, 1, "manueller Blocker bleibt unangetastet");

            let m2_legacy: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM blockers WHERE member_id = 2 AND feed_id IS NULL AND feed_uid = 'uid-A'",
            )
            .fetch_one(&pool)
            .await
            .expect("m2 legacy");
            assert_eq!(
                m2_legacy, 1,
                "member_id-Scope: Mitglied 2s eigene uid-A-Legacy-Zeile bleibt unberuehrt"
            );

            // Zweiter Teilfall: leeres Set (0-Events-Glitch) -> keine weitere Loeschung.
            persist_feed_occurrences(&pool, 1, 10, &[], "gen-2")
                .await
                .expect("empty set must not error");

            for uid in ["uid-B", "uid-C"] {
                let count: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM blockers WHERE member_id = 1 AND feed_id IS NULL AND feed_uid = ?",
                )
                .bind(uid)
                .fetch_one(&pool)
                .await
                .expect("legacy remaining after empty run");
                assert_eq!(count, 1, "leerer Lauf darf keine Legacy-Zeile ohne Ersatz loeschen");
            }
        });
    }

    /// Mitglied 1 mit einem DISABLED Feed (kein Netzwerk-Fetch im Lauf) + 2
    /// Legacy-NULL-Zeilen + 1 manueller Blocker; Mitglied 2 OHNE
    /// member_feeds-Zeile + 1 Legacy-NULL-Zeile + 1 manueller Blocker.
    /// sync_all_feeds_inner laufen lassen -> Mitglied-1-Legacy-Zeilen
    /// EXISTIEREN (Mitglied hat eine member_feeds-Zeile -> Sweep greift
    /// nicht), Mitglied-2-Legacy-Zeile GELOESCHT (Zero-Feed-Sweep, gewollte
    /// dokumentierte Ausnahme), beide manuelle Blocker unangetastet.
    #[test]
    fn legacy_null_rows_survive_all_feeds_sweep() {
        block_on(async {
            let pool = setup_pool().await;

            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (1, 'M1', 'm1@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member1");
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES (10, 1, 'https://m1.test/a.ics', 0)",
            )
            .execute(&pool)
            .await
            .expect("feed1 disabled");
            for uid in ["uid-m1-a", "uid-m1-b"] {
                sqlx::query(
                    "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title) \
                     VALUES (1, NULL, ?, 'feed', '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'Legacy1')",
                )
                .bind(uid)
                .execute(&pool)
                .await
                .expect("legacy m1");
            }
            sqlx::query(
                "INSERT INTO blockers (member_id, start_at, end_at, title, source) \
                 VALUES (1, '2026-06-05T00:00:00.000Z', '2026-06-05T23:59:59.000Z', 'Manuell1', 'manual')",
            )
            .execute(&pool)
            .await
            .expect("manual m1");

            sqlx::query(
                "INSERT INTO members (id, name, email, active) VALUES (2, 'M2', 'm2@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member2");
            sqlx::query(
                "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title) \
                 VALUES (2, NULL, 'uid-m2', 'feed', '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'Legacy2')",
            )
            .execute(&pool)
            .await
            .expect("legacy m2");
            sqlx::query(
                "INSERT INTO blockers (member_id, start_at, end_at, title, source) \
                 VALUES (2, '2026-06-05T00:00:00.000Z', '2026-06-05T23:59:59.000Z', 'Manuell2', 'manual')",
            )
            .execute(&pool)
            .await
            .expect("manual m2");

            let cancel = AtomicBool::new(false);
            sync_all_feeds_inner(&pool, None, &cancel)
                .await
                .expect("sync_all_feeds_inner must succeed even with a disabled-only feed");

            let m1_legacy: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM blockers WHERE member_id = 1 AND feed_id IS NULL AND source = 'feed'",
            )
            .fetch_one(&pool)
            .await
            .expect("m1 legacy count");
            assert_eq!(m1_legacy, 2, "Mitglied 1 hat eine member_feeds-Zeile -> Sweep greift nicht");

            let m2_legacy: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM blockers WHERE member_id = 2 AND source = 'feed'")
                    .fetch_one(&pool)
                    .await
                    .expect("m2 legacy count");
            assert_eq!(m2_legacy, 0, "Zero-Feed-Sweep muss Mitglied 2s Legacy-Zeile entfernt haben");

            let manual_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM blockers WHERE source = 'manual'")
                .fetch_one(&pool)
                .await
                .expect("manual count");
            assert_eq!(manual_count, 2, "beide manuellen Blocker bleiben unangetastet");
        });
    }

    // normalize_feed_url-Regressionstests sind nach feed_url.rs umgezogen
    // (FEED-08, Plan 03-01 Task 1) -- siehe dortiges #[cfg(test)] mod tests.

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

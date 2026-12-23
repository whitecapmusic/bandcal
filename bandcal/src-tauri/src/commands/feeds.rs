use crate::{
    db::AppState,
    error::{AppError, Result},
    logging::url_for_log,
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
    /// AVL-08/D-11: Anzahl der Feed-Blocker, die bei einem roh leeren Feed
    /// behalten wurden (end_at >= jetzt). NULL = kein Hinweis.
    pub empty_kept_blockers: Option<i64>,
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
    // Normalize webcal://webcals:// to https:// (FEED-08, shared module --
    // ersetzt die frühere Inline-Logik hier, die nur lowercase "webcal://"
    // kannte und "webcals://" gar nicht behandelte, AUD-059).
    let normalized = crate::feed_url::normalize_feed_url(&url);
    let converted = normalized != url;

    log::info!("Feed-Validierung: {}", url_for_log(&normalized));

    // FEED-03/05: SSRF-gepinnter Fetch mit Per-Hop-Re-Validierung, Timeout +
    // einmaligem Retry -- ersetzt die fruehere Kombination aus separater
    // Host-Validierung + wiederverwendetem Redirect-Client + client.get
    // (zweite Call-Site, siehe blockers.rs::sync_member_feed_inner).
    let response = crate::net_safety::fetch_feed_pinned(&normalized, None)
        .await
        .map_err(AppError::Other)?;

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

    let event_count = validate_feed_body(body).await?;

    log::info!("Feed validiert: {} Events", event_count);

    Ok(FeedValidationResult {
        url: normalized,
        event_count,
        converted,
    })
}

/// HTTP-freier Kern von `validate_feed` (SEC-02, D-09): Tiefen-/Groessen-
/// Vorpruefung, Parse in `spawn_blocking`, Zaehlung der VEVENTs. Ein
/// abgelehnter oder nicht parsbarer Body liefert `Ungultiges ICS-Format`; ins
/// Log geht nur die Fehlerart (SEC-08).
pub(crate) async fn validate_feed_body(body: String) -> Result<usize> {
    use icalendar::CalendarComponent;

    let calendar =
        crate::ics_guard::parse_calendar_guarded(body, crate::caldav::client::MAX_HTTP_BODY_BYTES)
            .await
            .map_err(|reason| {
                // Nur die Fehlerart: hinter dem `:` steht Text aus dem Feed.
                let kind = reason.split(':').next().unwrap_or_default();
                log::warn!("Feed-Validierung: ICS abgelehnt: {kind}");
                AppError::Other("Ungultiges ICS-Format".to_string())
            })?;

    // Count VEVENT components
    Ok(calendar
        .components
        .iter()
        .filter(|c| matches!(c, CalendarComponent::Event(_)))
        .count())
}

/// Add a feed URL for a member. Returns the new feed row id.
///
/// FEED-07 (AUD-058): serverseitige Validierung VOR dem INSERT
/// (Defense-in-Depth, unabhaengig vom Frontend):
/// 1. URL via `feed_url::normalize_feed_url` normalisieren und die
///    NORMALISIERTE URL speichern -- dieselbe Regel, mit der die Migration
///    (Plan 03-01 Task 2, Schritt a.2) den Bestand normalisiert hat.
///    Duplikat-Vorabcheck und UNIQUE-Index arbeiten dadurch auf einer
///    konsistenten URL-Form (Revision A4).
/// 2. Syntax-Check via `feed_url::https_host`: liefert er `None` (kein
///    https-Schema oder leerer Host -- deckt auch die leere URL fuer
///    Neuzugaenge ab), deutscher Fehler.
/// 3. Limit 5 Feeds pro Mitglied.
/// 4. Duplikat-Vorabcheck auf der normalisierten URL; der
///    `UNIQUE(member_id, url)`-Index (Migration 20260722000017) bleibt als
///    DB-Backstop (`sqlx::Error` -> `AppError::Db`).
#[tauri::command]
pub async fn add_member_feed(
    state: State<'_, AppState>,
    member_id: i64,
    url: String,
    label: String,
) -> Result<i64> {
    add_member_feed_inner(&state.db, member_id, url, label).await
}

pub(crate) async fn add_member_feed_inner(
    pool: &sqlx::SqlitePool,
    member_id: i64,
    url: String,
    label: String,
) -> Result<i64> {
    let normalized = crate::feed_url::normalize_feed_url(&url);

    let Some(host) = crate::feed_url::https_host(&normalized) else {
        return Err(AppError::Other(
            "Ungueltige Feed-URL: erwartet eine https://-URL mit gueltigem Host".to_string(),
        ));
    };
    // D-02: Abgelehnt wird nur ein Ziel, das sicher intern ist, also ein
    // IP-Literal. Kein DNS beim Speichern, Namen prueft der Abruf.
    if host
        .parse()
        .is_ok_and(|ip| crate::net_safety::is_blocked_ip(&ip))
    {
        return Err(AppError::Other(
            "Diese Adresse zeigt auf ein internes Netz und kann nicht als Feed verwendet werden."
                .to_string(),
        ));
    }

    let existing_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM member_feeds WHERE member_id = ?")
            .bind(member_id)
            .fetch_one(pool)
            .await?;
    if existing_count >= 5 {
        return Err(AppError::Other("Maximal 5 Feeds pro Mitglied".to_string()));
    }

    let dup_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM member_feeds WHERE member_id = ? AND url = ?")
            .bind(member_id)
            .bind(&normalized)
            .fetch_one(pool)
            .await?;
    if dup_count > 0 {
        return Err(AppError::Other(
            "Dieser Feed ist fuer dieses Mitglied bereits hinterlegt".to_string(),
        ));
    }

    log::info!(
        "Feed hinzugefuegt fuer Mitglied {}: {}",
        member_id,
        url_for_log(&normalized)
    );

    let result = sqlx::query("INSERT INTO member_feeds (member_id, url, label) VALUES (?, ?, ?)")
        .bind(member_id)
        .bind(&normalized)
        .bind(&label)
        .execute(pool)
        .await?;

    Ok(result.last_insert_rowid())
}

/// List all feeds for a member ordered by id.
#[tauri::command]
pub async fn list_member_feeds(
    state: State<'_, AppState>,
    member_id: i64,
) -> Result<Vec<MemberFeed>> {
    list_member_feeds_inner(&state.db, member_id).await
}

/// Pool-basierter Kern von [`list_member_feeds`] (testbar ohne Tauri-State).
pub(crate) async fn list_member_feeds_inner(
    pool: &sqlx::SqlitePool,
    member_id: i64,
) -> Result<Vec<MemberFeed>> {
    let feeds = sqlx::query_as::<_, MemberFeed>(
        "SELECT id, member_id, url, label, enabled, last_synced_at, event_count, last_error, filter_mode, \
         empty_kept_blockers \
         FROM member_feeds WHERE member_id = ? ORDER BY id ASC"
    )
    .bind(member_id)
    .fetch_all(pool)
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
///
/// FEED-01-Teil / Phantom-Fix Teil 1 (Runde 5, User-freigegeben): der fruehere
/// Post-Commit-Re-Sync-Loop ist ERSATZLOS ENTFERNT. Seit der gezielten
/// `feed_id = ?`-Loeschung (statt des fruegeren member-weiten Wipes
/// `WHERE member_id = ? AND source = 'feed'`) werden Sibling-Feed-Blocker nie
/// mehr angetastet -- es gibt nichts wiederherzustellen. Damit entfaellt auch
/// die Phase-2-Sonderbehandlung (`try_begin_cancellable`-Serialisierung) an
/// dieser Stelle.
#[tauri::command]
pub async fn delete_member_feed(state: State<'_, AppState>, feed_id: i64) -> Result<()> {
    delete_member_feed_inner(&state.db, feed_id).await
}

/// Tx-Kern von `delete_member_feed`, extrahiert fuer Testbarkeit ohne
/// Tauri-`State`-Wrapper (etabliertes `_inner`-Muster, siehe `add_member_feed_inner`).
pub(crate) async fn delete_member_feed_inner(pool: &sqlx::SqlitePool, feed_id: i64) -> Result<()> {
    log::info!("Feed geloescht: {}", feed_id);

    // H-4: bleibt eine einzige Transaktion (deterministische Loesch-
    // Reihenfolge, kein halb-geloeschter Zwischenzustand bei Fehlern).
    let mut tx = pool.begin().await?;

    // 1. member_id-Lookup (bestehend) -- die Variable bleibt LEBENDIG: sie
    // traegt jetzt den Backfill in Schritt 4.
    let member_id: Option<i64> =
        sqlx::query_scalar("SELECT member_id FROM member_feeds WHERE id = ?")
            .bind(feed_id)
            .fetch_optional(&mut *tx)
            .await?;

    // 2. Gezielter Blocker-Delete NUR fuer DIESEN Feed (ersetzt den fruegeren
    // member-weiten Wipe). Konservierte Legacy-NULL-Zeilen des Mitglieds
    // bleiben per SQL-Semantik unberuehrt -- `feed_id = ?` matcht NULL nie.
    // Der `ON DELETE CASCADE`-FK ist AKTIV (Befund 3, FK=ON per sqlx-Default)
    // und wuerde beim folgenden Zeilen-Delete ebenfalls greifen; der
    // explizite Delete VOR dem Zeilen-Delete bleibt als PRIMAERER,
    // deterministischer und selbstdokumentierender Mechanismus bestehen
    // (robust auch gegen Verbindungen/Fixtures mit abweichendem PRAGMA) --
    // NICHT als einziger Mechanismus.
    sqlx::query("DELETE FROM blockers WHERE feed_id = ?")
        .bind(feed_id)
        .execute(&mut *tx)
        .await?;

    // 3. Feed-Zeile loeschen -- REIHENFOLGE-UMSTELLUNG (Teil 6a): HIERHER
    // verschoben, hinter den Blocker-Delete. Stuende sie davor, haette die
    // aktive Kaskade die Blocker bereits geloescht und Schritt 2 waere ein
    // No-Op gewesen.
    sqlx::query("DELETE FROM member_feeds WHERE id = ?")
        .bind(feed_id)
        .execute(&mut *tx)
        .await?;

    // 4. Phantom-Fix Teil 1 (Runde 5): reduziert sich das Mitglied auf genau
    // EINEN verbleibenden Feed, bekommen dessen vorher mehrdeutige
    // Legacy-NULL-Zeilen eine eindeutige Herkunft -- sie werden ab dem
    // naechsten Sync regulaer per Generation-Delete/Upsert abgebaut. Ohne
    // diesen Schritt blieben 100% der Blocker eines geloeschten Feeds
    // PERMANENT als Phantome (kein Re-Sync-Loop mehr, kein Zero-Feed-Sweep,
    // dauerhafte Falschkonflikte in conflicts.rs). BEWUSSTE ENTSCHEIDUNG
    // (Runde-6-Gegencheck): der COUNT(*) unterscheidet NICHT nach `enabled` --
    // bleibt genau ein DEAKTIVIERTER Feed uebrig, werden die Legacy-Zeilen
    // trotzdem an ihn gebunden, obwohl er nie synct. Das ist konsistent zum
    // Migrations-Backfill (Plan 03-01 Task 2, Schritt a.5: ein einzelner
    // disabled Feed ist trotzdem die EINDEUTIGE Herkunft) und immer noch
    // besser als NULL, weil die aktive Kaskade die Zeilen beim spaeteren
    // Loeschen dieses Feeds mit abraeumt. Der `NOT EXISTS`-Kollisions-Guard
    // ist PFLICHT (anders als beim Migrations-Backfill): zur Laufzeit koennen
    // unter dem verbleibenden Feed bereits frische Zeilen mit derselben
    // `feed_uid` existieren -- ohne Guard verletzte das UPDATE den
    // `(feed_id, feed_uid)`-Unique-Index und die GESAMTE Loesch-Transaktion
    // schluege fehl. Die vom Guard ausgenommenen Zeilen sind exakt die, die
    // der ersatz-gedeckte Cleanup beim naechsten Sync ohnehin abraeumt (UID
    // nachweislich wieder da).
    if let Some(mid) = member_id {
        sqlx::query(
            "UPDATE blockers SET feed_id = (SELECT mf.id FROM member_feeds mf WHERE mf.member_id = blockers.member_id) \
             WHERE source = 'feed' AND feed_id IS NULL AND member_id = ? \
             AND (SELECT COUNT(*) FROM member_feeds mf2 WHERE mf2.member_id = blockers.member_id) = 1 \
             AND NOT EXISTS (SELECT 1 FROM blockers b2 WHERE b2.feed_uid = blockers.feed_uid \
               AND b2.feed_id = (SELECT mf.id FROM member_feeds mf WHERE mf.member_id = blockers.member_id))",
        )
        .bind(mid)
        .execute(&mut *tx)
        .await?;
    }

    // 5. Commit.
    tx.commit().await?;

    Ok(())
}

/// Update the filter_mode of a feed ('all_day' | 'all').
///
/// L02: validate against the whitelist before writing. sync_member_feed_inner
/// branches on `== "all_day"`; an unknown value would silently downgrade the
/// filter to "no-op" on the next sync. update_setting's SEC-05 whitelist does
/// not cover this column, so this command owns the gate.
///
/// HI-02 B: der Wechsel MUSS `etag`/`last_modified` mit zuruecksetzen. Der
/// Filter greift erst bei der VERARBEITUNG (`push_occurrence`), nicht beim
/// Fetch -- ohne Reset antwortet der Server beim naechsten Sync mit 304, es
/// wird nichts neu verarbeitet, und die unter dem alten Filter geschriebenen
/// Blocker-Zeilen bleiben unveraendert stehen. `all_day` -> `all` hiesse dann:
/// getimte Termine werden nie nachgeliefert und das Mitglied erscheint
/// faelschlich FREI -- die unsichere Seite des Phasen-Leitmotivs, und still.
/// (Vor dem CR-01-Fix fiel das nicht auf, weil ein 304 damals noch mit einem
/// harten Fehler endete.)
///
/// Dieselbe Pflicht gilt fuer JEDEN kuenftigen Schalter, der beeinflusst, wie
/// ein unveraenderter Feed-Body verarbeitet wird.
#[tauri::command]
pub async fn update_member_feed_filter(
    state: State<'_, AppState>,
    feed_id: i64,
    filter_mode: String,
) -> Result<()> {
    update_member_feed_filter_inner(&state.db, feed_id, filter_mode).await
}

pub(crate) async fn update_member_feed_filter_inner(
    pool: &sqlx::SqlitePool,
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

    sqlx::query(
        "UPDATE member_feeds SET filter_mode = ?, etag = NULL, last_modified = NULL WHERE id = ?",
    )
    .bind(&filter_mode)
    .bind(feed_id)
    .execute(pool)
    .await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logging::log_scan;
    use sqlx::sqlite::SqlitePoolOptions;
    use sqlx::Row;

    /// Am Redaktor vorbei: er trennt an Leerzeichen, alles hinter dem ersten
    /// bliebe stehen (SEC-08).
    #[test]
    fn sec08_feed_address_with_space_is_hidden() {
        if log_scan::child_logger() {
            block_on(async {
                let pool = setup_pool().await;
                sqlx::query(
                    "INSERT INTO members (id, name, email, active) \
                     VALUES (4711, 'Klarname-Probe', 'probe@test.local', 1)",
                )
                .execute(&pool)
                .await
                .expect("Mitglied");
                add_member_feed_inner(
                    &pool,
                    4711,
                    "https://h.example/privat kalender/token123.ics?key=abc".to_string(),
                    String::new(),
                )
                .await
                .expect("Feed speichern");
                // Internes IP-Literal: abgelehnt vor DNS und Verbindung.
                validate_feed("https://127.0.0.1/privat kalender/token123.ics?key=abc".to_string())
                    .await
                    .expect_err("interne Adresse");
            });
            return;
        }

        let log = log_scan::run_in_child(
            "commands::feeds::tests::sec08_feed_address_with_space_is_hidden",
            &[],
        );
        assert!(log.contains("Mitglied 4711"), "{log}");
        assert!(log.contains("https://h.example/…"), "{log}");
        assert!(log.contains("https://127.0.0.1/…"), "{log}");
        for secret in ["kalender", "token123", "key=abc"] {
            assert!(!log.contains(secret), "{secret} steht im Log: {log}");
        }
    }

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

    // SEC-02 (07-01, D-09): validate_feed_body ist der HTTP-freie Kern von
    // validate_feed und parst nur noch ueber den ics_guard.

    #[test]
    fn ics_guard_validate_feed_body_counts_events() {
        let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n\
                   BEGIN:VEVENT\r\nUID:A\r\nDTSTART:20270301T100000Z\r\nEND:VEVENT\r\n\
                   BEGIN:VEVENT\r\nUID:B\r\nDTSTART:20270302T100000Z\r\nEND:VEVENT\r\n\
                   END:VCALENDAR\r\n";
        let n = block_on(validate_feed_body(ics.to_string())).expect("gueltig");
        assert_eq!(n, 2);
    }

    #[test]
    fn ics_guard_validate_feed_body_rejects_deep() {
        // Gesamttiefe 9: VCALENDAR + 8 X-A (Testtiefe nie ueber 9, D-14).
        let mut ics = String::from(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n\
             BEGIN:VEVENT\r\nUID:A\r\nDTSTART:20270301T100000Z\r\nEND:VEVENT\r\n",
        );
        for _ in 0..8 {
            ics.push_str("BEGIN:X-A\r\n");
        }
        for _ in 0..8 {
            ics.push_str("END:X-A\r\n");
        }
        ics.push_str("END:VCALENDAR\r\n");
        let err = block_on(validate_feed_body(ics)).expect_err("zu tief");
        assert!(err.to_string().contains("Ungultiges ICS-Format"), "{err}");
    }

    #[test]
    fn ics_guard_validate_feed_body_rejects_garbage() {
        let err = block_on(validate_feed_body("kein ics".to_string())).expect_err("Muell");
        assert!(err.to_string().contains("Ungultiges ICS-Format"), "{err}");
    }

    /// Seed one member, two enabled feeds, two feed_id-belegte Feed-Blocker
    /// (einer pro Feed), und ein manueller Blocker. Returns (member_id,
    /// feed1_id, feed2_id). Erweitert (Plan 03-01 Task 3) um `feed_id` --
    /// Vorbedingung fuer FEED-01-Tests.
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
        // Two feed-sourced blockers (feed_id-belegt) + one manual blocker.
        sqlx::query(
            "INSERT INTO blockers (member_id, feed_id, start_at, end_at, title, source, feed_uid) VALUES \
             (1, 10, '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'Feed1 Blocker', 'feed', 'uid-feed1'), \
             (1, 20, '2026-06-02T00:00:00.000Z', '2026-06-02T23:59:59.000Z', 'Feed2 Blocker', 'feed', 'uid-feed2'), \
             (1, NULL, '2026-06-03T00:00:00.000Z', '2026-06-03T23:59:59.000Z', 'Manual Blocker', 'manual', NULL)",
        )
        .execute(pool)
        .await
        .expect("insert blockers");
        (1, 10, 20)
    }

    async fn count(pool: &sqlx::SqlitePool, sql: &'static str) -> i64 {
        sqlx::query_scalar::<_, i64>(sql)
            .fetch_one(pool)
            .await
            .expect("count query")
    }

    /// H-4 + Reihenfolge-Umstellung Teil 6a: der Blocker-Delete laeuft jetzt
    /// gezielt ueber `feed_id` und VOR dem Feed-Zeilen-Delete. Nach Commit:
    /// der geloeschte Feed ist weg, der andere bleibt, NUR feed1's Blocker
    /// sind weg (Sibling-Schutz fuer feed2), der manuelle Blocker ist
    /// unangetastet, und die remaining-feeds-Momentaufnahme schliesst den
    /// geloeschten Feed aus.
    #[test]
    fn delete_feed_tx_commits_atomic_and_scopes_blockers() {
        block_on(async {
            let pool = setup_pool().await;
            let (mid, feed1, _feed2) = seed_member_with_two_feeds(&pool).await;

            // Replicate the committed-tx portion of delete_member_feed_inner for feed1.
            let mut tx = pool.begin().await.expect("begin");
            let member_id: Option<i64> =
                sqlx::query_scalar("SELECT member_id FROM member_feeds WHERE id = ?")
                    .bind(feed1)
                    .fetch_optional(&mut *tx)
                    .await
                    .expect("select member_id");
            assert_eq!(member_id, Some(mid));

            sqlx::query("DELETE FROM blockers WHERE feed_id = ?")
                .bind(feed1)
                .execute(&mut *tx)
                .await
                .expect("delete feed1 blockers");
            sqlx::query("DELETE FROM member_feeds WHERE id = ?")
                .bind(feed1)
                .execute(&mut *tx)
                .await
                .expect("delete feed row");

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
                count(&pool, "SELECT COUNT(*) FROM blockers WHERE feed_id = 10").await,
                0,
                "feed1's blocker must be gone"
            );
            assert_eq!(
                count(&pool, "SELECT COUNT(*) FROM blockers WHERE feed_id = 20").await,
                1,
                "sibling feed2's blocker must remain untouched (Sibling-Schutz)"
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
            let (_mid, feed1, _feed2) = seed_member_with_two_feeds(&pool).await;

            let mut tx = pool.begin().await.expect("begin");
            sqlx::query("DELETE FROM blockers WHERE feed_id = ?")
                .bind(feed1)
                .execute(&mut *tx)
                .await
                .expect("delete feed1 blockers");
            sqlx::query("DELETE FROM member_feeds WHERE id = ?")
                .bind(feed1)
                .execute(&mut *tx)
                .await
                .expect("delete feed row");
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

    // -------------------------------------------------------------------
    // FEED-07: add_member_feed_inner serverseitige Validierung
    // -------------------------------------------------------------------

    async fn seed_active_member(pool: &sqlx::SqlitePool, id: i64) {
        sqlx::query(
            "INSERT INTO members (id, name, email, active) VALUES (?, 'M', 'm@test.local', 1)",
        )
        .bind(id)
        .execute(pool)
        .await
        .expect("insert member");
    }

    #[test]
    fn add_member_feed_rejects_over_limit() {
        block_on(async {
            let pool = setup_pool().await;
            seed_active_member(&pool, 1).await;

            for i in 0..5 {
                add_member_feed_inner(
                    &pool,
                    1,
                    format!("https://feed{}.test/a.ics", i),
                    String::new(),
                )
                .await
                .unwrap_or_else(|e| panic!("feed {} must be accepted: {}", i, e));
            }

            let result = add_member_feed_inner(
                &pool,
                1,
                "https://feed5.test/a.ics".to_string(),
                String::new(),
            )
            .await;
            let err = result.expect_err("6. Feed muss abgelehnt werden");
            assert!(
                err.to_string().contains("Maximal 5"),
                "Fehlermeldung muss das Limit nennen: {}",
                err
            );
        });
    }

    #[test]
    fn add_member_feed_rejects_duplicate_url_in_both_forms() {
        block_on(async {
            let pool = setup_pool().await;
            seed_active_member(&pool, 1).await;

            add_member_feed_inner(
                &pool,
                1,
                "https://dup.test/a.ics".to_string(),
                String::new(),
            )
            .await
            .expect("erster Insert muss klappen");

            // Form 1: exakt gleiche URL.
            let err_exact = add_member_feed_inner(
                &pool,
                1,
                "https://dup.test/a.ics".to_string(),
                String::new(),
            )
            .await
            .expect_err("exaktes Duplikat muss abgelehnt werden");
            assert!(err_exact.to_string().contains("bereits hinterlegt"));

            // Form 2 (Revision A4): webcal://-Variante einer bereits als
            // https:// hinterlegten URL -- Duplikatpruefung arbeitet auf der
            // normalisierten Form.
            let err_normalized = add_member_feed_inner(
                &pool,
                1,
                "webcal://dup.test/a.ics".to_string(),
                String::new(),
            )
            .await
            .expect_err("normalisiertes Duplikat muss abgelehnt werden");
            assert!(err_normalized.to_string().contains("bereits hinterlegt"));
        });
    }

    #[test]
    fn add_member_feed_normalization_persists() {
        block_on(async {
            let pool = setup_pool().await;
            seed_active_member(&pool, 1).await;

            let feed_id = add_member_feed_inner(
                &pool,
                1,
                "Webcal://norm.test/a.ics".to_string(),
                String::new(),
            )
            .await
            .expect("Insert mit webcal-Variante muss klappen");

            let url: String = sqlx::query_scalar("SELECT url FROM member_feeds WHERE id = ?")
                .bind(feed_id)
                .fetch_one(&pool)
                .await
                .expect("select url");
            assert_eq!(
                url, "https://norm.test/a.ics",
                "gespeicherte URL muss normalisiert sein"
            );
        });
    }

    #[test]
    fn add_member_feed_rejects_invalid_syntax() {
        block_on(async {
            let pool = setup_pool().await;
            seed_active_member(&pool, 1).await;

            for bad_url in [
                "http://plain.test/a.ics",
                "",
                "https:///no-host",
                "kein-schema",
            ] {
                let result =
                    add_member_feed_inner(&pool, 1, bad_url.to_string(), String::new()).await;
                assert!(result.is_err(), "'{}' muss abgelehnt werden", bad_url);
            }
        });
    }

    // -- SEC-01/D-02: Zugangsdaten bleiben erlaubt, interne Ziele nicht -----

    #[test]
    fn sec01_feed_with_userinfo_stays_allowed() {
        block_on(async {
            let pool = setup_pool().await;
            seed_active_member(&pool, 1).await;
            let url = "https://user:geheim@8.8.8.8/k.ics";

            add_member_feed_inner(&pool, 1, url.to_string(), String::new())
                .await
                .expect("Adresse mit Zugangsdaten muss speicherbar bleiben");

            let stored: String = sqlx::query_scalar("SELECT url FROM member_feeds")
                .fetch_one(&pool)
                .await
                .expect("gespeicherte Adresse");
            assert_eq!(stored, url);
        });
    }

    #[test]
    fn sec01_feed_with_blocked_ip_literal_is_rejected() {
        block_on(async {
            let pool = setup_pool().await;
            seed_active_member(&pool, 1).await;

            for url in [
                "https://127.0.0.1/k.ics",
                "https://[::1]/k.ics",
                "https://192.168.0.5/k.ics",
                "https://127.0.0.1#@8.8.8.8/k.ics",
            ] {
                let err = add_member_feed_inner(&pool, 1, url.to_string(), String::new())
                    .await
                    .expect_err(url)
                    .to_string();
                assert!(err.contains("internes Netz"), "{url}: {err}");
                assert!(
                    !err.contains("k.ics"),
                    "Meldung nennt die Adresse nicht: {err}"
                );
            }

            let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM member_feeds")
                .fetch_one(&pool)
                .await
                .expect("Anzahl");
            assert_eq!(count, 0, "keine abgelehnte Adresse gespeichert");
        });
    }

    // -------------------------------------------------------------------
    // Phantom-Fix Teil 1 (Runde 5): delete_member_feed_inner mit
    // Legacy-Backfill.
    // -------------------------------------------------------------------

    /// Mitglied mit Feeds 10+20 (feed_id-belegte Blocker je Feed) + ZWEI
    /// Legacy-NULL-Zeilen (feed_uid 'L1', 'L2') + eine frische Feed-20-Zeile
    /// mit feed_uid 'L2' (Kollisions-Probe). Feed 10 loeschen -> Feed-20-
    /// Blocker existieren unveraendert (Sibling-Schutz), Legacy 'L1' traegt
    /// jetzt feed_id=20 (Backfill), Legacy 'L2' bleibt feed_id IS NULL
    /// (Kollisions-Guard -- wird beim naechsten Sync ersatz-gedeckt
    /// abgeraeumt), und die Feed-10-Blocker sind weg.
    #[test]
    fn delete_feed_backfills_legacy_null_to_last_remaining_feed() {
        block_on(async {
            let pool = setup_pool().await;
            seed_active_member(&pool, 1).await;
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES \
                 (10, 1, 'https://feed-one.test/a.ics', 1), (20, 1, 'https://feed-two.test/b.ics', 1)",
            )
            .execute(&pool)
            .await
            .expect("feeds");
            sqlx::query(
                "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title) VALUES \
                 (1, 10, 'uid-feed10', 'feed', '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'Feed10 Blocker'), \
                 (1, 20, 'uid-feed20', 'feed', '2026-06-02T00:00:00.000Z', '2026-06-02T23:59:59.000Z', 'Feed20 Blocker'), \
                 (1, NULL, 'L1', 'feed', '2026-06-03T00:00:00.000Z', '2026-06-03T23:59:59.000Z', 'Legacy L1'), \
                 (1, NULL, 'L2', 'feed', '2026-06-04T00:00:00.000Z', '2026-06-04T23:59:59.000Z', 'Legacy L2'), \
                 (1, 20, 'L2', 'feed', '2026-06-05T00:00:00.000Z', '2026-06-05T23:59:59.000Z', 'Frisch unter Feed 20')",
            )
            .execute(&pool)
            .await
            .expect("blockers");

            delete_member_feed_inner(&pool, 10)
                .await
                .expect("delete feed 10");

            // Sibling-Schutz: Feed 20s ORIGINALE Zeilen (uid-feed20 + die
            // schon vorher unter Feed 20 liegende frische L2-Zeile) bleiben
            // unveraendert -- unabhaengig vom gleich folgenden L1-Backfill,
            // der feed_id=20 als DRITTE Zeile hinzufuegt.
            let feed20_original_count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM blockers WHERE feed_id = 20 AND feed_uid IN ('uid-feed20', 'L2')",
            )
            .fetch_one(&pool)
            .await
            .expect("feed20 original count");
            assert_eq!(
                feed20_original_count, 2,
                "Feed 20 traegt weiterhin seine originale + die frische L2-Zeile (Sibling-Schutz)"
            );

            let l1_feed_id: Option<i64> =
                sqlx::query_scalar("SELECT feed_id FROM blockers WHERE feed_uid = 'L1'")
                    .fetch_one(&pool)
                    .await
                    .expect("l1");
            assert_eq!(
                l1_feed_id,
                Some(20),
                "Legacy L1 muss auf den letzten verbleibenden Feed backfilled werden"
            );

            let l2_null_count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM blockers WHERE feed_uid = 'L2' AND feed_id IS NULL",
            )
            .fetch_one(&pool)
            .await
            .expect("l2 null count");
            assert_eq!(
                l2_null_count, 1,
                "Kollisions-Guard darf die bereits unter Feed 20 existierende feed_uid 'L2' nicht ueberschreiben"
            );

            let feed10_count: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM blockers WHERE feed_uid = 'uid-feed10'")
                    .fetch_one(&pool)
                    .await
                    .expect("feed10 count");
            assert_eq!(feed10_count, 0, "Feed-10-Blocker muessen weg sein");
        });
    }

    /// Mitglied mit DREI Feeds (10, 20, 30) + einer Legacy-NULL-Zeile; Feed 10
    /// loeschen -> es bleiben 2 Feeds, die NULL-Zeile bleibt UNVERAENDERT NULL
    /// (Backfill greift nur bei genau EINEM Rest-Feed -- Mehrdeutigkeit bleibt
    /// Mehrdeutigkeit, kein Raten).
    #[test]
    fn delete_feed_keeps_null_rows_when_multiple_feeds_remain() {
        block_on(async {
            let pool = setup_pool().await;
            seed_active_member(&pool, 1).await;
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, enabled) VALUES \
                 (10, 1, 'https://feed-one.test/a.ics', 1), \
                 (20, 1, 'https://feed-two.test/b.ics', 1), \
                 (30, 1, 'https://feed-three.test/c.ics', 1)",
            )
            .execute(&pool)
            .await
            .expect("feeds");
            sqlx::query(
                "INSERT INTO blockers (member_id, feed_id, feed_uid, source, start_at, end_at, title) VALUES \
                 (1, 10, 'uid-feed10', 'feed', '2026-06-01T00:00:00.000Z', '2026-06-01T23:59:59.000Z', 'Feed10 Blocker'), \
                 (1, NULL, 'L1', 'feed', '2026-06-02T00:00:00.000Z', '2026-06-02T23:59:59.000Z', 'Legacy L1')",
            )
            .execute(&pool)
            .await
            .expect("blockers");

            delete_member_feed_inner(&pool, 10)
                .await
                .expect("delete feed 10");

            let remaining_feeds: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM member_feeds WHERE member_id = 1")
                    .fetch_one(&pool)
                    .await
                    .expect("remaining feeds");
            assert_eq!(
                remaining_feeds, 2,
                "es muessen genau 2 Feeds uebrig bleiben"
            );

            let l1_feed_id: Option<i64> =
                sqlx::query_scalar("SELECT feed_id FROM blockers WHERE feed_uid = 'L1'")
                    .fetch_one(&pool)
                    .await
                    .expect("l1");
            assert_eq!(
                l1_feed_id, None,
                "bei mehr als einem Rest-Feed bleibt die Legacy-Zeile unveraendert NULL (kein Raten)"
            );
        });
    }

    // HI-02 B: ein Filterwechsel MUSS etag/last_modified verwerfen. Sonst
    // antwortet der Server beim naechsten Sync mit 304, es wird nichts neu
    // verarbeitet, und die unter dem ALTEN Filter geschriebenen Blocker bleiben
    // stehen -- bei 'all_day' -> 'all' fehlen dann die getimten Termine und das
    // Mitglied erscheint faelschlich FREI. Seit dem CR-01-Fix scheitert das
    // nicht mehr sichtbar, sondern still; deshalb dieser Test.
    #[test]
    fn filter_change_clears_conditional_get_state() {
        block_on(async {
            let pool = setup_pool().await;
            seed_active_member(&pool, 1).await;

            let feed_id = add_member_feed_inner(
                &pool,
                1,
                "https://feed.test/a.ics".to_string(),
                "F".to_string(),
            )
            .await
            .expect("feed anlegen");

            sqlx::query(
                "UPDATE member_feeds SET filter_mode = 'all_day', etag = '\"abc123\"',                  last_modified = 'Wed, 21 Oct 2026 07:28:00 GMT' WHERE id = ?",
            )
            .bind(feed_id)
            .execute(&pool)
            .await
            .expect("conditional-get-Zustand setzen");

            update_member_feed_filter_inner(&pool, feed_id, "all".to_string())
                .await
                .expect("filter umstellen");

            let row = sqlx::query(
                "SELECT filter_mode, etag, last_modified FROM member_feeds WHERE id = ?",
            )
            .bind(feed_id)
            .fetch_one(&pool)
            .await
            .expect("feed lesen");

            assert_eq!(row.get::<String, _>("filter_mode"), "all");
            assert_eq!(
                row.get::<Option<String>, _>("etag"),
                None,
                "etag muss verworfen werden, sonst liefert der naechste Sync 304"
            );
            assert_eq!(
                row.get::<Option<String>, _>("last_modified"),
                None,
                "last_modified muss ebenfalls verworfen werden"
            );
        });
    }

    // Gegenprobe: ein ungueltiger Wert wird abgelehnt UND darf den
    // Conditional-GET-Zustand nicht anfassen (sonst kostet jede Fehleingabe
    // einen unnoetigen Vollabruf).
    #[test]
    fn rejected_filter_value_leaves_conditional_get_state_intact() {
        block_on(async {
            let pool = setup_pool().await;
            seed_active_member(&pool, 1).await;

            let feed_id = add_member_feed_inner(
                &pool,
                1,
                "https://feed.test/b.ics".to_string(),
                "F".to_string(),
            )
            .await
            .expect("feed anlegen");

            sqlx::query("UPDATE member_feeds SET etag = '\"keep-me\"' WHERE id = ?")
                .bind(feed_id)
                .execute(&pool)
                .await
                .expect("etag setzen");

            let err = update_member_feed_filter_inner(&pool, feed_id, "bogus".to_string())
                .await
                .expect_err("ungueltiger filter_mode muss abgelehnt werden");
            assert!(err.to_string().contains("Ungueltiger filter_mode"));

            let etag: Option<String> =
                sqlx::query_scalar("SELECT etag FROM member_feeds WHERE id = ?")
                    .bind(feed_id)
                    .fetch_one(&pool)
                    .await
                    .expect("etag lesen");
            assert_eq!(etag.as_deref(), Some("\"keep-me\""));
        });
    }
}

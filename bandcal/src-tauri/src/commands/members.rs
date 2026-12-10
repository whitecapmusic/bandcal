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
/// Uses manual deletion in a transaction: deterministische Loesch-Reihenfolge, die nicht vom FK-Enforcement-Status der Verbindung abhaengt (sqlx-sqlite schaltet PRAGMA foreign_keys per Default EIN).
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

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    /// Helper: build in-memory SqlitePool with all migrations applied.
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

    /// Run async helper using Tauri's async runtime (wraps tokio).
    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        tauri::async_runtime::block_on(fut)
    }

    /// Helper: insert one member with id `mid`. Email must be UNIQUE per schema.
    async fn insert_member(pool: &sqlx::SqlitePool, mid: i64) {
        sqlx::query("INSERT OR IGNORE INTO members (id, name, email, active) VALUES (?, ?, ?, 1)")
            .bind(mid)
            .bind(format!("M{}", mid))
            .bind(format!("m{}@test.local", mid))
            .execute(pool)
            .await
            .expect("insert member");
    }

    /// Helper: insert one event with id `eid`, default sequence = 0.
    async fn insert_event(pool: &sqlx::SqlitePool, eid: i64) {
        sqlx::query(
            "INSERT OR IGNORE INTO events (id, uid, title, start_at, end_at) \
             VALUES (?, ?, 'T', '2026-01-01T00:00:00.000Z', '2026-01-01T01:00:00.000Z')",
        )
        .bind(eid)
        .bind(format!("uid-{}", eid))
        .execute(pool)
        .await
        .expect("insert event");
    }

    /// Helper: link member to event in event_members junction table.
    async fn link(pool: &sqlx::SqlitePool, eid: i64, mid: i64) {
        sqlx::query("INSERT INTO event_members (event_id, member_id) VALUES (?, ?)")
            .bind(eid)
            .bind(mid)
            .execute(pool)
            .await
            .expect("insert event_members link");
    }

    /// Helper: insert a successful REQUEST send-log row for this (event, member).
    async fn insert_sent_request(pool: &sqlx::SqlitePool, eid: i64, mid: i64) {
        sqlx::query(
            "INSERT INTO event_send_log (event_id, member_id, method, status) \
             VALUES (?, ?, 'REQUEST', 'sent')",
        )
        .bind(eid)
        .bind(mid)
        .execute(pool)
        .await
        .expect("insert event_send_log");
    }

    /// Helper (INT-07): insert one send-log row with explicit method, status
    /// and `sequence_sent`. Rows are inserted in call order, so a later call
    /// gets the higher `id` (the D-05 tie-break).
    async fn insert_log(
        pool: &sqlx::SqlitePool,
        eid: i64,
        mid: i64,
        method: &str,
        status: &str,
        sequence_sent: i64,
    ) {
        sqlx::query(
            "INSERT INTO event_send_log (event_id, member_id, method, status, sequence_sent) \
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(eid)
        .bind(mid)
        .bind(method)
        .bind(status)
        .bind(sequence_sent)
        .execute(pool)
        .await
        .expect("insert event_send_log row");
    }

    /// Helper (INT-07): remove the membership row (member removed from event).
    async fn unlink(pool: &sqlx::SqlitePool, eid: i64, mid: i64) {
        sqlx::query("DELETE FROM event_members WHERE event_id = ? AND member_id = ?")
            .bind(eid)
            .bind(mid)
            .execute(pool)
            .await
            .expect("delete event_members link");
    }

    /// INT-07 / Pflichtszenario (d) / D-08: a member who was removed from an
    /// event after a sent REQUEST (CANCEL still owed) must NOT be deletable —
    /// the delete would cascade the REQUEST row away and the CANCEL would
    /// never be sent.
    #[test]
    fn int07_blocks_removed_member_with_open_cancel() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1).await;
            insert_event(&pool, 1).await;
            link(&pool, 1, 1).await;
            insert_log(&pool, 1, 1, "REQUEST", "sent", 0).await;
            unlink(&pool, 1, 1).await;

            let res = delete_member_inner(&pool, 1).await;
            let err = res.expect_err("removed member with open CANCEL must not be deletable");
            let msg = format!("{}", err);
            assert!(
                msg.contains("offene Einladungen"),
                "german guard message expected, got: {msg}"
            );

            let n_members: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM members WHERE id = 1")
                .fetch_one(&pool)
                .await
                .expect("count members");
            assert_eq!(n_members, 1, "member row must still exist after guard");
            let n_log: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM event_send_log WHERE member_id = 1")
                    .fetch_one(&pool)
                    .await
                    .expect("count event_send_log");
            assert_eq!(n_log, 1, "send-log row (open duty) must survive the guard");
            let seq: i64 = sqlx::query_scalar("SELECT sequence FROM events WHERE id = 1")
                .fetch_one(&pool)
                .await
                .expect("read sequence");
            assert_eq!(seq, 0, "events.sequence must NOT be bumped on guard refuse");
        });
    }

    /// INT-07 / D-08 (deadlock relief): a member whose last sent row per event
    /// is a CANCEL is deletable even while still enrolled in the (cancelled)
    /// event.
    #[test]
    fn int07_deletable_when_cancel_sent_on_cancelled_event() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1).await;
            insert_event(&pool, 1).await;
            sqlx::query("UPDATE events SET status = 'CANCELLED' WHERE id = 1")
                .execute(&pool)
                .await
                .expect("cancel event");
            link(&pool, 1, 1).await;
            insert_log(&pool, 1, 1, "REQUEST", "sent", 0).await;
            insert_log(&pool, 1, 1, "CANCEL", "sent", 1).await;

            delete_member_inner(&pool, 1)
                .await
                .expect("member with delivered CANCEL must be deletable");

            let n_members: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM members WHERE id = 1")
                .fetch_one(&pool)
                .await
                .expect("count members");
            assert_eq!(n_members, 0, "member row must be deleted");
            let n_log: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM event_send_log WHERE member_id = 1")
                    .fetch_one(&pool)
                    .await
                    .expect("count event_send_log");
            assert_eq!(n_log, 0, "send-log rows must be gone with the member");
        });
    }

    /// Happy path: no send-log rows → delete succeeds, sequence bumped once,
    /// member row is gone afterwards.
    #[test]
    fn delete_member_happy_path_bumps_sequence() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1).await;
            insert_event(&pool, 100).await;
            link(&pool, 100, 1).await;

            delete_member_inner(&pool, 1).await.expect("delete ok");

            let seq: i64 = sqlx::query_scalar("SELECT sequence FROM events WHERE id = 100")
                .fetch_one(&pool)
                .await
                .expect("read sequence");
            assert_eq!(seq, 1, "events.sequence must be bumped to 1");

            let n_members: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM members WHERE id = 1")
                .fetch_one(&pool)
                .await
                .expect("count members");
            assert_eq!(n_members, 0, "member row must be deleted");
        });
    }

    /// Guard fires: REQUEST send-log row blocks the delete; member + send-log
    /// preserved; sequence NOT bumped (rollback intact).
    #[test]
    fn delete_member_guard_blocks_when_open_request() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1).await;
            insert_event(&pool, 100).await;
            link(&pool, 100, 1).await;
            insert_sent_request(&pool, 100, 1).await;

            let err = delete_member_inner(&pool, 1)
                .await
                .expect_err("guard must refuse delete");
            let msg = format!("{}", err);
            assert!(
                msg.contains("offene Einladungen"),
                "german guard message expected, got: {msg}"
            );

            let n_members: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM members WHERE id = 1")
                .fetch_one(&pool)
                .await
                .expect("count members");
            assert_eq!(n_members, 1, "member row must still exist after guard");

            let n_log: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM event_send_log WHERE member_id = 1")
                    .fetch_one(&pool)
                    .await
                    .expect("count event_send_log");
            assert_eq!(n_log, 1, "send-log row must still exist after guard");

            let seq: i64 = sqlx::query_scalar("SELECT sequence FROM events WHERE id = 100")
                .fetch_one(&pool)
                .await
                .expect("read sequence");
            assert_eq!(seq, 0, "events.sequence must NOT be bumped on guard refuse");
        });
    }

    /// Multi-event: member attached to 2 events → both get sequence bumped by 1.
    #[test]
    fn delete_member_bumps_sequence_for_all_attached_events() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1).await;
            insert_event(&pool, 100).await;
            insert_event(&pool, 200).await;
            link(&pool, 100, 1).await;
            link(&pool, 200, 1).await;

            delete_member_inner(&pool, 1).await.expect("delete ok");

            let seq_100: i64 = sqlx::query_scalar("SELECT sequence FROM events WHERE id = 100")
                .fetch_one(&pool)
                .await
                .expect("read sequence 100");
            let seq_200: i64 = sqlx::query_scalar("SELECT sequence FROM events WHERE id = 200")
                .fetch_one(&pool)
                .await
                .expect("read sequence 200");
            assert_eq!(seq_100, 1, "event 100 sequence must be 1");
            assert_eq!(seq_200, 1, "event 200 sequence must be 1");
        });
    }

    /// Helper (UI-02): Mitglied 1 mit 3 Blockern und 1 Feed.
    async fn seed_member_with_blockers_and_feed(pool: &sqlx::SqlitePool) {
        insert_member(pool, 1).await;
        sqlx::query(
            "INSERT INTO member_feeds (id, member_id, url, enabled)              VALUES (10, 1, 'https://feed.test/a.ics', 1)",
        )
        .execute(pool)
        .await
        .expect("insert feed");
        for i in 1..=3 {
            sqlx::query(
                "INSERT INTO blockers (member_id, source, title, start_at, end_at)                  VALUES (1, 'manual', ?, '2099-01-01T00:00:00.000Z', '2099-01-01T23:59:59.000Z')",
            )
            .bind(format!("B{i}"))
            .execute(pool)
            .await
            .expect("insert blocker");
        }
    }

    /// UI-02: nach `delete_member` bleiben weder Blocker noch Feeds des Mitglieds.
    #[test]
    fn ui02_delete_member_leaves_no_blockers_or_feeds() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_with_blockers_and_feed(&pool).await;

            delete_member_inner(&pool, 1).await.expect("delete member");

            let blockers: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM blockers WHERE member_id = 1")
                    .fetch_one(&pool)
                    .await
                    .expect("count blockers");
            let feeds: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM member_feeds WHERE member_id = 1")
                    .fetch_one(&pool)
                    .await
                    .expect("count feeds");
            assert_eq!(blockers, 0);
            assert_eq!(feeds, 0);
        });
    }

    /// UI-02: ein paralleler Single-Feed-Sync, der nach dem Loeschen einfuegt,
    /// scheitert am Schema (FK ON, sqlx-Default) -- keine Geister-Blocker. Der
    /// Sync-Pfad behandelt "FOREIGN KEY constraint failed" bereits
    /// (blockers.rs). Schlaegt diese Zusicherung fehl, ist FK-Enforcement aus.
    #[test]
    fn ui02_insert_after_delete_member_fails_fk() {
        block_on(async {
            let pool = setup_pool().await;
            seed_member_with_blockers_and_feed(&pool).await;
            delete_member_inner(&pool, 1).await.expect("delete member");

            let blocker_err = sqlx::query(
                "INSERT INTO blockers (member_id, source, title, start_at, end_at)                  VALUES (1, 'feed', 'Ghost', '2099-01-01T00:00:00.000Z', '2099-01-01T23:59:59.000Z')",
            )
            .execute(&pool)
            .await
            .expect_err("blocker insert for deleted member must fail");
            assert!(
                blocker_err
                    .to_string()
                    .contains("FOREIGN KEY constraint failed"),
                "got: {blocker_err}"
            );

            let feed_err = sqlx::query(
                "INSERT INTO member_feeds (member_id, url, enabled)                  VALUES (1, 'https://feed.test/b.ics', 1)",
            )
            .execute(&pool)
            .await
            .expect_err("feed insert for deleted member must fail");
            assert!(
                feed_err
                    .to_string()
                    .contains("FOREIGN KEY constraint failed"),
                "got: {feed_err}"
            );

            let ghosts: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM blockers WHERE member_id = 1")
                    .fetch_one(&pool)
                    .await
                    .expect("count");
            assert_eq!(ghosts, 0, "no blocker row for the deleted id may exist");
        });
    }
}

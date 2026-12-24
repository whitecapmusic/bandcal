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
    update_member_inner(&state.db, id, &name, &email, &role, instrument, tags).await
}

/// Inner implementation for `update_member` — testable via in-memory SQLite.
///
/// INT-12 / D-25: a rename also updates what was derived from the old name, in
/// the same transaction:
/// - feed blockers of this member whose title equals the old initials (the
///   fallback for an event without SUMMARY) get the new initials. A real title
///   that happens to equal them is renamed too and heals on the next full fetch.
/// - `etag` / `last_modified` of this member's feeds are cleared, so the next
///   sync fetches them in full.
///
/// An unknown `id` is `Ok` without effect.
pub(crate) async fn update_member_inner(
    db: &sqlx::SqlitePool,
    id: i64,
    name: &str,
    email: &str,
    role: &str,
    instrument: Option<String>,
    tags: Option<String>,
) -> Result<()> {
    if !is_valid_email(email) {
        return Err(AppError::Other(
            "Ungültige E-Mail-Adresse — bitte prüfen Sie das Format".to_string(),
        ));
    }
    let mut tx = db.begin().await?;

    // The first statement writes: a transaction that reads first and writes
    // later fails with SQLITE_BUSY if a sync committed in between.
    sqlx::query("UPDATE members SET updated_at = datetime('now') WHERE id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let old_name: Option<String> = sqlx::query_scalar("SELECT name FROM members WHERE id = ?")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
    let Some(old_name) = old_name else {
        return Ok(());
    };

    sqlx::query(
        "UPDATE members SET name = ?, email = ?, role = ?, instrument = ?, tags = ? \
         WHERE id = ?",
    )
    .bind(name)
    .bind(email)
    .bind(role)
    .bind(&instrument)
    .bind(&tags)
    .bind(id)
    .execute(&mut *tx)
    .await?;

    if old_name != name {
        let old_initials = crate::caldav::push::derive_initials(&old_name);
        let new_initials = crate::caldav::push::derive_initials(name);
        if old_initials != new_initials {
            sqlx::query(
                "UPDATE blockers SET title = ? \
                 WHERE source = 'feed' AND member_id = ? AND title = ?",
            )
            .bind(&new_initials)
            .bind(id)
            .bind(&old_initials)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(
            "UPDATE member_feeds SET etag = NULL, last_modified = NULL WHERE member_id = ?",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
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

/// Hard-deletes a member after rejecting the call if a send-log obligation is
/// still open (see `delete_member_inner`). The delete path sends no mail, but it
/// takes the send lock.
/// Uses manual deletion in a transaction: deterministische Loesch-Reihenfolge, die nicht vom FK-Enforcement-Status der Verbindung abhaengt (sqlx-sqlite schaltet PRAGMA foreign_keys per Default EIN).
#[tauri::command]
pub async fn delete_member(state: State<'_, AppState>, id: i64) -> Result<()> {
    delete_member_inner(&state.db, id).await
}

/// Inner implementation for `delete_member` — testable via in-memory SQLite.
///
/// Per BEH01/BEH02 (.planning/todos/pending/59 + 60), guard reworked by
/// INT-07 / D-08 / D-20:
/// - **Guard (BEH01, INT-07):** Refuses the delete while the member has an open
///   obligation in any event, i.e. for some event the member holds an invitation,
///   sent or possibly delivered (D-22; `LAST_SENT_IS_REQUEST_SQL`, D-05, variant 2:
///   no membership clause, no time filter). This contains the old BEH01 case
///   (still enrolled, REQUEST sent) and the case the old guard missed: a member
///   already removed from the event whose CANCEL is still owed — the DELETE
///   below would cascade the REQUEST rows away and the CANCEL could never be
///   sent. A delivered CANCEL ends the obligation, so a member in a cancelled
///   event is deletable (D-08, resolves the former deadlock). No time filter
///   (D-20): obligations on past events block too.
/// - **Send lock (INT-11 / D-16):** The delete path sends no mail (D-08), but it
///   holds the send lock so that the guard sees the current send log: without
///   it the delete could run between an SMTP send and its log row, and the owed
///   CANCEL would be lost. Taken before `begin()` (D-04), released on return.
/// - **BEH02 SEQUENCE bump:** Increments `events.sequence` (and refreshes
///   `events.updated_at`) for every event the member is attached to, BEFORE the
///   `event_members` rows are deleted. This satisfies RFC 5545 §3.8.7.4 — any
///   future ICS export of those events advertises a higher SEQUENCE than any
///   prior REQUEST/CANCEL mail, so calendar clients accept the update.
///
/// All steps run inside a single transaction — on any error the entire op rolls
/// back (no partial state).
async fn delete_member_inner(db: &sqlx::SqlitePool, id: i64) -> Result<()> {
    let _send_guard = crate::commands::mail::acquire_send_lock().await;
    let mut tx = db.begin().await?;

    // (a) Guard (BEH01 / INT-07): count the distinct events with an open duty.
    // AssertSqlSafe: the only interpolated part is the constant
    // `LAST_SENT_IS_REQUEST_SQL` (no user input); `member_id` is bound. Runs on
    // the transaction, never on the pool.
    let sql_open = format!(
        "SELECT COUNT(DISTINCT l.event_id) FROM event_send_log l \
         WHERE l.member_id = ? AND {}",
        crate::commands::mail::LAST_SENT_IS_REQUEST_SQL
    );
    let open_events: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql_open))
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    if open_events > 0 {
        // Early-return drops `tx` and rolls back implicitly (matches the
        // convention used in `update_event_status_inner` in events.rs).
        let termine = if open_events == 1 {
            "1 Termin".to_string()
        } else {
            format!("{open_events} Terminen")
        };
        return Err(AppError::Other(format!(
            "Mitglied hat offene Einladungen oder Absagen in {termine}. Bei laufenden Terminen das Mitglied im Termin austragen und danach „Update senden“ wählen. Bei abgesagten Terminen am Termin „Absage senden“ wählen. Danach löschen."
        )));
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

    // --- INT-12 / D-25: rename rewrites fallback titles and feed validators ---

    /// Member 1 "Anna Meier" and member 2 "Arne Moll" (both "AM"), each with
    /// feeds carrying validators, plus feed and manual blockers.
    async fn seed_rename(pool: &sqlx::SqlitePool) {
        for (mid, name) in [(1_i64, "Anna Meier"), (2, "Arne Moll")] {
            sqlx::query(
                "INSERT INTO members (id, name, email, role, active) \
                 VALUES (?, ?, ?, 'member', 1)",
            )
            .bind(mid)
            .bind(name)
            .bind(format!("m{mid}@test.local"))
            .execute(pool)
            .await
            .expect("insert member");
        }
        for (fid, mid) in [(1_i64, 1_i64), (2, 1), (3, 2)] {
            sqlx::query(
                "INSERT INTO member_feeds (id, member_id, url, etag, last_modified) \
                 VALUES (?, ?, ?, '\"v1\"', 'Mon, 01 Jan 2029 00:00:00 GMT')",
            )
            .bind(fid)
            .bind(mid)
            .bind(format!("https://feed.test/{fid}.ics"))
            .execute(pool)
            .await
            .expect("insert feed");
        }
        for (bid, mid, title, source) in [
            (1_i64, 1_i64, "AM", "feed"),
            (2, 1, "Urlaub", "feed"),
            (3, 1, "AM", "manual"),
            (4, 2, "AM", "feed"),
        ] {
            sqlx::query(
                "INSERT INTO blockers (id, member_id, start_at, end_at, title, source) \
                 VALUES (?, ?, '2029-01-01T00:00:00Z', '2029-01-02T00:00:00Z', ?, ?)",
            )
            .bind(bid)
            .bind(mid)
            .bind(title)
            .bind(source)
            .execute(pool)
            .await
            .expect("insert blocker");
        }
    }

    async fn blocker_titles(pool: &sqlx::SqlitePool) -> Vec<String> {
        sqlx::query_scalar("SELECT title FROM blockers ORDER BY id")
            .fetch_all(pool)
            .await
            .expect("titles")
    }

    /// (etag set, last_modified set) per feed, ordered by feed id.
    async fn feed_validators(pool: &sqlx::SqlitePool) -> Vec<(bool, bool)> {
        sqlx::query_as(
            "SELECT etag IS NOT NULL, last_modified IS NOT NULL FROM member_feeds ORDER BY id",
        )
        .fetch_all(pool)
        .await
        .expect("validators")
    }

    async fn member_name_email_role(pool: &sqlx::SqlitePool) -> (String, String, String) {
        sqlx::query_as("SELECT name, email, role FROM members WHERE id = 1")
            .fetch_one(pool)
            .await
            .expect("member")
    }

    async fn update_1(pool: &sqlx::SqlitePool, name: &str, email: &str, role: &str) -> Result<()> {
        update_member_inner(pool, 1, name, email, role, None, None).await
    }

    #[test]
    fn int12_rename_updates_fallback_titles() {
        block_on(async {
            let pool = setup_pool().await;
            seed_rename(&pool).await;

            update_1(&pool, "Anna Schulz", "m1@test.local", "member")
                .await
                .expect("rename");

            assert_eq!(blocker_titles(&pool).await, ["AS", "Urlaub", "AM", "AM"]);
            assert_eq!(
                feed_validators(&pool).await,
                [(false, false), (false, false), (true, true)]
            );
        });
    }

    /// Same initials, different name: titles stay, validators are reset anyway.
    #[test]
    fn int12_rename_with_same_initials_still_resets_feeds() {
        block_on(async {
            let pool = setup_pool().await;
            seed_rename(&pool).await;

            update_1(&pool, "Anne Meier", "m1@test.local", "member")
                .await
                .expect("rename");

            assert_eq!(blocker_titles(&pool).await, ["AM", "Urlaub", "AM", "AM"]);
            assert_eq!(
                feed_validators(&pool).await,
                [(false, false), (false, false), (true, true)]
            );
        });
    }

    #[test]
    fn int12_other_fields_do_not_reset_feeds() {
        block_on(async {
            let pool = setup_pool().await;
            seed_rename(&pool).await;

            update_1(&pool, "Anna Meier", "neu@test.local", "tech")
                .await
                .expect("update");

            assert_eq!(
                member_name_email_role(&pool).await,
                (
                    "Anna Meier".to_string(),
                    "neu@test.local".to_string(),
                    "tech".to_string()
                )
            );
            assert_eq!(blocker_titles(&pool).await, ["AM", "Urlaub", "AM", "AM"]);
            assert_eq!(
                feed_validators(&pool).await,
                [(true, true), (true, true), (true, true)]
            );
        });
    }

    #[test]
    fn int12_rename_is_all_or_nothing() {
        block_on(async {
            let pool = setup_pool().await;
            seed_rename(&pool).await;
            sqlx::query(
                "CREATE TRIGGER fail_feed_update BEFORE UPDATE ON member_feeds \
                 BEGIN SELECT RAISE(ABORT, 'boom'); END",
            )
            .execute(&pool)
            .await
            .expect("trigger");

            let err = update_1(&pool, "Anna Schulz", "m1@test.local", "member")
                .await
                .expect_err("feed reset fails");
            assert!(err.to_string().contains("boom"), "message: {err}");

            assert_eq!(member_name_email_role(&pool).await.0, "Anna Meier");
            assert_eq!(blocker_titles(&pool).await, ["AM", "Urlaub", "AM", "AM"]);
        });
    }

    #[test]
    fn int12_invalid_email_rejected_and_unknown_id_ok() {
        block_on(async {
            let pool = setup_pool().await;
            seed_rename(&pool).await;

            let err = update_1(&pool, "Anna Schulz", "kaputt", "member")
                .await
                .expect_err("invalid email");
            assert_eq!(
                err.to_string(),
                "Ungültige E-Mail-Adresse — bitte prüfen Sie das Format"
            );
            assert_eq!(member_name_email_role(&pool).await.0, "Anna Meier");

            update_member_inner(&pool, 99, "Nie Da", "x@test.local", "member", None, None)
                .await
                .expect("unknown id stays Ok");
            assert_eq!(blocker_titles(&pool).await, ["AM", "Urlaub", "AM", "AM"]);
        });
    }

    /// INT-11 / D-16: while a send holds the send lock, the delete does not
    /// run. The "sender" then logs its REQUEST (as `insert_send_log` would after
    /// the SMTP send) and releases the lock -- the delete now sees the open
    /// obligation and rejects, member and log row stay.
    #[test]
    fn int11_delete_member_waits_for_send_and_sees_request() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1).await;
            insert_event(&pool, 1).await;
            link(&pool, 1, 1).await;

            let send_guard = crate::commands::mail::acquire_send_lock().await;
            let mut delete = Box::pin(delete_member_inner(&pool, 1));
            let early =
                tokio::time::timeout(std::time::Duration::from_millis(300), &mut delete).await;
            assert!(
                early.is_err(),
                "member delete must block while a send holds the lock"
            );
            let members: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM members WHERE id = 1")
                .fetch_one(&pool)
                .await
                .expect("count members");
            assert_eq!(members, 1, "nothing deleted while the lock is held");

            insert_sent_request(&pool, 1, 1).await;
            drop(send_guard);

            let err = delete
                .await
                .expect_err("delete must see the REQUEST once the send settled");
            assert!(
                err.to_string().contains("offene Einladungen oder Absagen"),
                "message: {err}"
            );
            let members: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM members WHERE id = 1")
                .fetch_one(&pool)
                .await
                .expect("count members");
            let log: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM event_send_log WHERE member_id = 1")
                    .fetch_one(&pool)
                    .await
                    .expect("count log");
            assert_eq!((members, log), (1, 1), "member and log row stay");
        });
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

    /// INT-07 / D-20: the message names the number of affected events and the
    /// way out (manual send). Two open rows of the same pair count as ONE event.
    #[test]
    fn int07_error_names_event_count_and_way_out() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1).await;
            insert_event(&pool, 1).await;
            insert_event(&pool, 2).await;
            // Event 1: two REQUEST rows for the same pair (re-send after an edit).
            insert_log(&pool, 1, 1, "REQUEST", "sent", 0).await;
            insert_log(&pool, 1, 1, "REQUEST", "sent", 1).await;
            // Event 2: one REQUEST row.
            insert_log(&pool, 2, 1, "REQUEST", "sent", 0).await;

            let err = delete_member_inner(&pool, 1)
                .await
                .expect_err("open duties must block");
            let msg = format!("{}", err);
            assert!(
                msg.contains("in 2 Terminen"),
                "two events must be counted as 2, got: {msg}"
            );
            // WR-02: Die Meldung nennt den echten Ausweg (EventModal: „Update senden“
            // bei laufenden, „Absage senden“ bei abgesagten Terminen; erst Austragen
            // erzeugt das CANCEL).
            for needle in ["Update senden", "Absage senden", "austragen"] {
                assert!(
                    msg.contains(needle),
                    "way out ({needle}) expected, got: {msg}"
                );
            }
            assert!(
                msg.contains("offene Einladungen oder Absagen"),
                "german guard message expected, got: {msg}"
            );
            // Wortlaut identisch zur Fixture in bandcal/src/__tests__/routes/Members.test.tsx;
            // beide Stellen muessen zusammen geaendert werden.
            assert!(
                msg.contains("Mitglied hat offene Einladungen oder Absagen in 2 Terminen. Bei laufenden Terminen das Mitglied im Termin austragen und danach „Update senden“ wählen. Bei abgesagten Terminen am Termin „Absage senden“ wählen. Danach löschen."),
                "exact guard text expected, got: {msg}"
            );
        });

        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1).await;
            insert_event(&pool, 1).await;
            insert_log(&pool, 1, 1, "REQUEST", "sent", 0).await;

            let err = delete_member_inner(&pool, 1)
                .await
                .expect_err("open duty must block");
            let msg = format!("{}", err);
            assert!(
                msg.contains("in 1 Termin."),
                "singular form expected, got: {msg}"
            );
        });
    }

    /// INT-07 / D-20: no time filter — an obligation on an event that ended in
    /// the past still blocks the delete.
    #[test]
    fn int07_past_event_obligation_blocks() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1).await;
            insert_event(&pool, 1).await;
            sqlx::query(
                "UPDATE events SET start_at = '2020-01-01T00:00:00.000Z', \
                 end_at = '2020-01-01T01:00:00.000Z' WHERE id = 1",
            )
            .execute(&pool)
            .await
            .expect("move event into the past");
            insert_log(&pool, 1, 1, "REQUEST", "sent", 0).await;

            delete_member_inner(&pool, 1)
                .await
                .expect_err("obligation on a past event must still block (D-20)");
        });
    }

    /// INT-07 control (old BEH01 case): still enrolled with a sent REQUEST
    /// stays blocked — contained in the new predicate.
    #[test]
    fn int07_still_linked_with_sent_request_blocks() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1).await;
            insert_event(&pool, 1).await;
            link(&pool, 1, 1).await;
            insert_log(&pool, 1, 1, "REQUEST", "sent", 0).await;

            delete_member_inner(&pool, 1)
                .await
                .expect_err("enrolled member with sent REQUEST must stay blocked");
        });
    }

    /// INT-07 control: removed from the event, REQUEST then CANCEL delivered —
    /// the duty is done, delete succeeds.
    #[test]
    fn int07_deletable_after_cancel_sent_unlinked() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1).await;
            insert_event(&pool, 1).await;
            link(&pool, 1, 1).await;
            insert_log(&pool, 1, 1, "REQUEST", "sent", 0).await;
            insert_log(&pool, 1, 1, "CANCEL", "sent", 1).await;
            unlink(&pool, 1, 1).await;

            delete_member_inner(&pool, 1)
                .await
                .expect("delivered CANCEL ends the duty");
        });
    }

    /// INT-07 control: failed rows are invisible to the predicate. A lone
    /// failed REQUEST is no duty; a failed CANCEL after a sent REQUEST does
    /// not end the duty.
    #[test]
    fn int07_failed_rows_do_not_block() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1).await;
            insert_event(&pool, 1).await;
            insert_log(&pool, 1, 1, "REQUEST", "failed", 0).await;

            delete_member_inner(&pool, 1)
                .await
                .expect("a failed REQUEST creates no CANCEL duty");
        });

        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1).await;
            insert_event(&pool, 1).await;
            insert_log(&pool, 1, 1, "REQUEST", "sent", 0).await;
            insert_log(&pool, 1, 1, "CANCEL", "failed", 1).await;

            delete_member_inner(&pool, 1)
                .await
                .expect_err("a failed CANCEL must not end the duty");
        });
    }

    /// INT-07 control: re-entry after a delivered CANCEL opens a new duty.
    #[test]
    fn int07_reentry_blocks_again() {
        block_on(async {
            let pool = setup_pool().await;
            insert_member(&pool, 1).await;
            insert_event(&pool, 1).await;
            insert_log(&pool, 1, 1, "REQUEST", "sent", 0).await;
            insert_log(&pool, 1, 1, "CANCEL", "sent", 1).await;
            insert_log(&pool, 1, 1, "REQUEST", "sent", 2).await;

            delete_member_inner(&pool, 1)
                .await
                .expect_err("re-entry (REQUEST after CANCEL) must block again");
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

    /// SEC-13 / D-22: Eine nur möglicherweise angekommene Einladung ist eine
    /// offene Pflicht; das Mitglied darf nicht gelöscht werden.
    #[test]
    fn sec13_maybe_invitation_blocks_member_delete() {
        tauri::async_runtime::block_on(async {
            let pool = setup_pool().await;
            sqlx::query("INSERT INTO members (id, name, email) VALUES (1, 'Anna', 'a@x.de')")
                .execute(&pool)
                .await
                .expect("member");
            sqlx::query(
                "INSERT INTO events (id, uid, title, start_at, end_at) VALUES \
                 (1, 'uid-1', 'Test', '2026-08-01T18:00:00.000Z', '2026-08-01T20:00:00.000Z')",
            )
            .execute(&pool)
            .await
            .expect("event");
            sqlx::query(
                "INSERT INTO event_send_log \
                 (event_id, member_id, method, status, maybe_delivered) \
                 VALUES (1, 1, 'REQUEST', 'failed', 1)",
            )
            .execute(&pool)
            .await
            .expect("log row");

            let err = delete_member_inner(&pool, 1)
                .await
                .expect_err("offene Pflicht");

            assert!(
                err.to_string().contains("offene Einladungen"),
                "unerwartet: {err}"
            );
        });
    }
}

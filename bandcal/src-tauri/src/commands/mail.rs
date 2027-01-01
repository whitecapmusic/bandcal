use crate::{
    db::AppState,
    error::{AppError, Result},
};
use serde::{Deserialize, Serialize};
/// Email construction helpers and Tauri send commands for BandCal.
///
/// Provides:
/// - German date formatter (UTC ISO -> Berlin local, German weekday/month names)
/// - Email subject builder (type prefix, AKTUALISIERT, ABGESAGT)
/// - Plain text email builder (German body text)
/// - HTML email builder (branded, table-based, inline CSS, cancel/update variants)
/// - MIME email builder (multipart/mixed -> multipart/alternative nesting per Outlook requirement)
/// - Tauri commands: send_event_invitation, send_event_cancel, check_send_conflicts, get_event_send_status
use tauri::State;

// ---------------------------------------------------------------------------
// Data types for Tauri commands
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ConflictMember {
    pub id: i64,
    pub name: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct RecipientStatus {
    pub member_id: i64,
    pub member_name: String,
    pub status: String,
    pub sent_at: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct EventSendStatus {
    pub last_sent_at: Option<String>,
    pub has_pending_update: bool,
    pub recipients: Vec<RecipientStatus>,
    pub method: Option<String>,
    /// WR-01 (Phase 05 review): true iff a REQUEST that reached the recipient,
    /// or may have (`reached_recipient_sql`, D-22), exists for the event, for ANY
    /// member (also since-removed or deactivated ones). This is exactly the
    /// invitation condition the cancel paths use (sync.rs
    /// catch-up EXISTS, direct cancel recipient expansion), unlike `recipients`,
    /// which only lists current active non-manager assignees with their latest
    /// row. The CancelDialog derives "invited" from it. snake_case like the rest
    /// of the struct (no `rename_all`).
    pub has_sent_request: bool,
    /// G-09-1 / D-24: true iff the event is NOT cancelled and at least one
    /// currently assigned, active, non-Manager member has a sent REQUEST with
    /// `sequence_sent >= events.sequence` (= someone already holds the current
    /// state). The badge uses it to tell "Teilweise gesendet" (true) from
    /// "Nicht gesendet" (false) when the event still owes a mail. Always false for
    /// CANCELLED events. `recipients` cannot answer this: it only carries the
    /// latest log row's status, neither `sequence_sent` nor the method.
    pub has_current_recipient: bool,
    /// IN-03 (09-REVIEW): true iff the event is NOT cancelled and at least one
    /// currently assigned, active, non-Manager member lacks a sent REQUEST covering
    /// the current state (`pending_member_sql`, the first half of
    /// `active_event_owes_mail_sql`). `has_pending_update && !has_pending_member` on
    /// a non-cancelled event therefore means only an open CANCEL to removed members
    /// is owed (SendDialog wording). Always false for CANCELLED events.
    /// `recipients` cannot answer this: it carries neither the sequence nor the
    /// method of the latest log row.
    pub has_pending_member: bool,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SendProgress {
    /// MAIL-10: the `send_progress` event bus is global (a manual dialog and the
    /// `full_sync` mail phase share it) — dialogs filter on this id. Keep the
    /// struct snake_case (no `rename_all`): the frontend reads `event_id`.
    pub event_id: i64,
    pub current: usize,
    pub total: usize,
    pub member_name: String,
    pub success: bool,
}

impl SendProgress {
    /// Single constructor for every `send_progress` payload, so no emit site
    /// can forget the `event_id` (MAIL-10).
    pub(crate) fn new(
        event_id: i64,
        current: usize,
        total: usize,
        member_name: &str,
        success: bool,
    ) -> Self {
        Self {
            event_id,
            current,
            total,
            member_name: member_name.to_string(),
            success,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SendResult {
    pub succeeded: usize,
    pub failed: usize,
    pub errors: Vec<String>,
    /// MAIL-06: recipients the duplicate guard skipped (already up to date).
    /// Not part of `total` in progress events. `default` keeps older payloads
    /// without the field deserializable.
    #[serde(default)]
    pub skipped: usize,
    /// D-39: nichts gesendet, weil der Termin sich seit der Anzeige geändert
    /// hat. Alle Zähler sind dann 0.
    #[serde(default)]
    pub stale: bool,
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Format a DB datetime string as a German date/time string.
///
/// The BandCal UI stores local Berlin times with a spurious `Z` suffix
/// (no UTC conversion is applied on save).  This function therefore does NOT
/// convert from UTC to Berlin — it parses the wall-clock time directly and
/// formats it in German.
///
/// Example: "2026-02-28T01:00:00.000Z" -> "Samstag, 28. Februar 2026, 01:00 Uhr"
fn format_german_datetime(db_datetime: &str) -> String {
    use chrono::{Datelike, NaiveDateTime, Timelike};

    // Strip trailing Z (and milliseconds) to obtain a plain naive datetime.
    let base = db_datetime.trim_end_matches(['Z', 'z']);

    let naive = match NaiveDateTime::parse_from_str(base, "%Y-%m-%dT%H:%M:%S%.f")
        .or_else(|_| NaiveDateTime::parse_from_str(base, "%Y-%m-%dT%H:%M:%S"))
    {
        Ok(dt) => dt,
        Err(e) => {
            // M-4: never silently format an unparseable date as the misleading
            // "1. Januar 2000, 00:00 Uhr". Log it and surface a clear sentinel so
            // the recipient sees that something is wrong rather than a plausible
            // but wrong date. (DB datetimes are canonical .000Z and should always
            // parse; this guards corruption / future schema drift.)
            log::error!(
                "Ungueltiges Datum fuer Mail-Formatierung: '{}': {}",
                db_datetime,
                e
            );
            return "Datum ungültig".to_string();
        }
    };

    let weekday = match naive.weekday() {
        chrono::Weekday::Mon => "Montag",
        chrono::Weekday::Tue => "Dienstag",
        chrono::Weekday::Wed => "Mittwoch",
        chrono::Weekday::Thu => "Donnerstag",
        chrono::Weekday::Fri => "Freitag",
        chrono::Weekday::Sat => "Samstag",
        chrono::Weekday::Sun => "Sonntag",
    };
    let month = match naive.month() {
        1 => "Januar",
        2 => "Februar",
        3 => "März",
        4 => "April",
        5 => "Mai",
        6 => "Juni",
        7 => "Juli",
        8 => "August",
        9 => "September",
        10 => "Oktober",
        11 => "November",
        12 => "Dezember",
        _ => unreachable!(),
    };

    format!(
        "{}, {}. {} {}, {:02}:{:02} Uhr",
        weekday,
        naive.day(),
        month,
        naive.year(),
        naive.hour(),
        naive.minute(),
    )
}

/// Build the email subject line with type prefix and optional modifier.
///
/// - First send:  "[Gig] Auftritt im Jazzkeller"
/// - Update:      "[AKTUALISIERT] [Gig] Auftritt im Jazzkeller"
/// - Cancel:      "[ABGESAGT] [Gig] Auftritt im Jazzkeller"
fn build_subject(method: &str, event_type: &str, title: &str, is_update: bool) -> String {
    let type_label = match event_type.to_lowercase().as_str() {
        "gig" => "Gig",
        "probe" => "Probe",
        "meeting" => "Meeting",
        _ => "Sonstiges",
    };
    let type_prefix = format!("[{}]", type_label);
    match method {
        "CANCEL" => format!("[ABGESAGT] {} {}", type_prefix, title),
        _ if is_update => format!("[AKTUALISIERT] {} {}", type_prefix, title),
        _ => format!("{} {}", type_prefix, title),
    }
}

/// Insert one `event_send_log` row, retrying once on a transient SQLite lock.
///
/// The durable send-record is what the duplicate-mail guard relies on: if the
/// row is missing, the next sync re-sends the same mail. So a lost INSERT must
/// never be silently swallowed — callers treat an `Err` here as a per-recipient
/// failure even though the SMTP send already happened (K-7).
#[allow(clippy::too_many_arguments)]
async fn insert_send_log(
    db: &sqlx::SqlitePool,
    event_id: i64,
    member_id: i64,
    sequence_sent: i64,
    method: &str,
    status: &str,
    error: Option<&str>,
    maybe_delivered: bool,
) -> std::result::Result<(), String> {
    let mut attempt: u32 = 0;
    loop {
        let res = sqlx::query(
            "INSERT INTO event_send_log \
             (event_id, member_id, sequence_sent, method, status, error, maybe_delivered) \
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(event_id)
        .bind(member_id)
        .bind(sequence_sent)
        .bind(method)
        .bind(status)
        .bind(error)
        .bind(maybe_delivered)
        .execute(db)
        .await;

        match res {
            Ok(_) => return Ok(()),
            Err(e) => {
                let msg = e.to_string();
                let lower = msg.to_lowercase();
                let transient = lower.contains("locked") || lower.contains("busy");
                if transient && attempt == 0 {
                    attempt += 1;
                    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                    continue;
                }
                return Err(msg);
            }
        }
    }
}

/// MAIL-04: process-wide send lock. A manual "Einladung senden" and the
/// `full_sync` mail phase both end in `send_invitation_inner` /
/// `send_cancel_inner`; without serialization both can pass the duplicate guard
/// before either has written its send-log row and the recipient gets the mail
/// twice. The lock is taken once at the top of each of those two entry points
/// (they never call each other — tokio's Mutex is not reentrant) and covers
/// guard check, SMTP send and `insert_send_log`.
///
/// Other holders send no mail but must not run between a send and its log row
/// (hard delete of an event, delete of a member) or replace the database under
/// a send (`guards::acquire_db_replace`). Always taken before `begin()` (D-04).
static SEND_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Acquire the process-wide send lock (see `SEND_LOCK`).
pub(crate) async fn acquire_send_lock() -> tokio::sync::MutexGuard<'static, ()> {
    SEND_LOCK.lock().await
}

/// MAIL-04: duplicate guard shared by all three production sites. `true` when a
/// `sent` row for this event/member/method at `sequence_sent >= min_seq`
/// already exists. The `Result` is NOT collapsed: a DB error must never read
/// as "not sent yet" (old `unwrap_or(0)` turned a DB hiccup into a resend).
pub(crate) async fn recipient_already_sent(
    db: &sqlx::SqlitePool,
    event_id: i64,
    member_id: i64,
    min_seq: i64,
    method: &str,
) -> std::result::Result<bool, sqlx::Error> {
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM event_send_log \
         WHERE event_id = ? AND member_id = ? AND sequence_sent >= ? \
         AND method = ? AND status = 'sent'",
    )
    .bind(event_id)
    .bind(member_id)
    .bind(min_seq)
    .bind(method)
    .fetch_one(db)
    .await?;
    Ok(count > 0)
}

/// SEC-13 / D-22: the ONE definition of "this `event_send_log` row reached the
/// recipient, or may have": it is `sent`, or it is a REQUEST that ran into the
/// send timeout (`maybe_delivered`, status stays `failed`). A timed-out CANCEL
/// does not count, so it stays open. `$row` is the table alias or name.
/// Parenthesised, so it can stand next to other `AND` conditions.
///
/// Not for "is the current state already sent?": that stays `status = 'sent'`
/// (`recipient_already_sent`, `SENT_CURRENT_REQUEST_SQL`), so a timed-out
/// invitation is sent again (D-08).
macro_rules! reached_recipient_sql {
    ($row:literal) => {
        concat!(
            "(",
            $row,
            ".status = 'sent' OR (",
            $row,
            ".method = 'REQUEST' AND ",
            $row,
            ".maybe_delivered = 1))"
        )
    };
}
pub(crate) use reached_recipient_sql;

/// INT-05 / D-05 / D-22: the ONE definition of "the last row of the pair
/// (event, member) that reached the recipient is a REQUEST", i.e. the member
/// holds an invitation that no later CANCEL has revoked — an open CANCEL
/// obligation.
///
/// Written against the fixed alias `l` (table `event_send_log`); the inner
/// subquery uses `l2`. Row `l` must be a `REQUEST` that counts per
/// `reached_recipient_sql` AND carry the highest `id` among all counting rows of
/// the same (event_id, member_id) pair. The tie-break is `id`, never `sent_at`
/// (second resolution, see MAIL-07). Other `failed`/`pending` rows are invisible
/// to it: a failed CANCEL does not end the obligation.
///
/// Usage variants (follow-up plans stick to them):
/// 1. with a "no `event_members` row" clause — removed-member selection of
///    the invitation core (here) and the `OR EXISTS` of the updated selector;
/// 2. without membership clause, without time filter — delete guard;
/// 3. without membership clause, with `m.role != 'Manager'` — cancelled selector.
///
/// The guard in `partition_recipients` is the inverse (`last_sent_method`
/// is `CANCEL` -> done).
pub(crate) const LAST_SENT_IS_REQUEST_SQL: &str = concat!(
    "l.method = 'REQUEST' AND ",
    reached_recipient_sql!("l"),
    " AND l.id = (SELECT MAX(l2.id) FROM event_send_log l2 \
     WHERE l2.event_id = l.event_id AND l2.member_id = l.member_id AND ",
    reached_recipient_sql!("l2"),
    ")"
);

/// INT-08 / D-19 (variant 3 of `LAST_SENT_IS_REQUEST_SQL`): the ONE definition
/// of "this CANCELLED event still owes a CANCEL mail", shared by the sync
/// selector (`select_cancelled_mail_event_ids`) and the status display
/// (`has_pending_update` of CANCELLED events, D-21).
///
/// A boolean SQL expression correlated on the alias `e` (table `events`): it
/// holds when at least one non-Manager member holds an invitation for the event
/// (`LAST_SENT_IS_REQUEST_SQL`). No membership clause (the members of a cancelled event stay in
/// `event_members`), no `m.active` filter and no sequence comparison; the role
/// filter mirrors `expanded_cancel_recipients_and_attendees`. The fragment
/// declares its own `l`/`m` aliases inside the `EXISTS`, so it can be embedded
/// into queries that already use `l`. It carries no placeholders and no user
/// input.
pub(crate) fn cancelled_event_owes_cancel_sql() -> String {
    format!(
        "EXISTS (SELECT 1 FROM event_send_log l \
         INNER JOIN members m ON m.id = l.member_id \
         WHERE l.event_id = e.id AND m.role != 'Manager' AND {LAST_SENT_IS_REQUEST_SQL})"
    )
}

/// INT-08 / D-09 "pending" (P): the event has at least one member the invitation
/// core would write to (assigned, not a Manager, active; filters as in
/// `send_invitation_core`) for whom NO sent REQUEST row with
/// `sequence_sent >= events.sequence` exists. Correlated on `e.id` /
/// `e.sequence` of the outer query. Part one of
/// [`active_event_owes_mail_sql`].
fn pending_member_sql() -> String {
    format!(
        "EXISTS ( \
           SELECT 1 FROM event_members em \
           INNER JOIN members m ON m.id = em.member_id \
           WHERE em.event_id = e.id AND m.role != 'Manager' AND m.active = 1 \
           AND NOT EXISTS ( {SENT_CURRENT_REQUEST_SQL} ) \
         )"
    )
}

/// G-09-1 / D-24: the ONE shared sub-condition "a sent REQUEST of member `m` for
/// event `e` that covers the current state": a row with `method = 'REQUEST'`,
/// `status = 'sent'` and `sequence_sent >= e.sequence`. Used negated in
/// [`pending_member_sql`] (-> `active_event_owes_mail_sql`) and positively in
/// [`event_has_current_recipient_sql`], so "owes a mail" and "someone already
/// holds the current state" cannot drift apart. Correlated on the aliases `e`
/// (events) and `m` (members) of the enclosing query; its own alias is `esl`. A
/// bare SELECT (to be wrapped in `EXISTS ( ... )`), no placeholders, no user
/// input.
const SENT_CURRENT_REQUEST_SQL: &str = "\
SELECT 1 FROM event_send_log esl \
WHERE esl.event_id = e.id AND esl.member_id = m.id \
AND esl.method = 'REQUEST' AND esl.status = 'sent' \
AND esl.sequence_sent >= e.sequence";

/// G-09-1 / D-24: boolean SQL expression correlated on the alias `e` (table
/// `events`: `e.id`, `e.sequence`): at least one assigned, active, non-Manager
/// member (the same filters as [`pending_member_sql`]) holds a sent REQUEST that
/// covers the current state ([`SENT_CURRENT_REQUEST_SQL`]). Does NOT look at the
/// event status; the callers force `false` for CANCELLED events. No placeholders,
/// no user input.
pub(crate) fn event_has_current_recipient_sql() -> String {
    format!(
        "EXISTS ( \
           SELECT 1 FROM event_members em \
           INNER JOIN members m ON m.id = em.member_id \
           WHERE em.event_id = e.id AND m.role != 'Manager' AND m.active = 1 \
           AND EXISTS ( {SENT_CURRENT_REQUEST_SQL} ) \
         )"
    )
}

/// G-09-1 / D-23 (analogous to D-21, `cancelled_event_owes_cancel_sql`): the ONE
/// definition of "this non-cancelled event still owes a mail", shared by the
/// sync selectors (`select_new_mail_event_ids_at`,
/// `select_updated_mail_event_ids_at`) and the status display
/// (`has_pending_update` of non-CANCELLED events, single and batch path).
///
/// A boolean SQL expression in parentheses, correlated on the alias `e` (table
/// `events`: `e.id`, `e.sequence`): it holds when at least one assigned, active,
/// non-Manager member lacks a sent REQUEST with `sequence_sent >= e.sequence`
/// (pending member) OR at least one no-longer-assigned member's last sent row is
/// a REQUEST (open CANCEL obligation, `LAST_SENT_IS_REQUEST_SQL`, no role/active
/// filter, as in the updated selector). It is New ∪ Updated without type and
/// time filters: New = owes AND NOT invited, Updated = owes AND invited, where
/// invited means a *sent* REQUEST. A CANCEL obligation can also stem from a
/// timed-out REQUEST only (D-22); such an event counts as New, and the invitation
/// core sends the CANCEL there as well.
///
/// The type and time filters deliberately stay in the selectors, not here:
/// (1) enabled types and auto-send are sync settings, not a state of the event,
/// and the manual send works for every type; (2) a status that flips to "sent"
/// merely through the passage of time would be wrong; (3) the status functions
/// have neither `now` nor the settings. It carries no placeholders and no user
/// input.
pub(crate) fn active_event_owes_mail_sql() -> String {
    let pending = pending_member_sql();
    format!(
        "({pending} OR EXISTS ( \
           SELECT 1 FROM event_send_log l \
           WHERE l.event_id = e.id AND {LAST_SENT_IS_REQUEST_SQL} \
           AND NOT EXISTS ( \
             SELECT 1 FROM event_members emd \
             WHERE emd.event_id = l.event_id AND emd.member_id = l.member_id \
           ) \
         ))"
    )
}

/// INT-05 / D-05 / D-22: method (`REQUEST` or `CANCEL`) of the last row of the
/// pair (event, member) that reached the recipient (`reached_recipient_sql`),
/// picked by highest `id`; `None` without any such row.
/// The `Result` is NOT collapsed (fail-closed, like `recipient_already_sent`).
pub(crate) async fn last_sent_method(
    db: &sqlx::SqlitePool,
    event_id: i64,
    member_id: i64,
) -> std::result::Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(concat!(
        "SELECT method FROM event_send_log WHERE event_id = ? AND member_id = ? AND ",
        reached_recipient_sql!("event_send_log"),
        " ORDER BY id DESC LIMIT 1"
    ))
    .bind(event_id)
    .bind(member_id)
    .fetch_optional(db)
    .await
}

/// MAIL-08: did this member ever receive a *sent* REQUEST for this event?
/// Drives the per-recipient `[AKTUALISIERT]` subject prefix. No sequence
/// condition: any earlier successful REQUEST makes a re-send an update, and
/// that stays true for every repeat (idempotent). Failed/pending rows and
/// other members' rows do not count. Must run under `SEND_LOCK`.
pub(crate) async fn recipient_had_request(
    db: &sqlx::SqlitePool,
    event_id: i64,
    member_id: i64,
) -> std::result::Result<bool, sqlx::Error> {
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM event_send_log \
         WHERE event_id = ? AND member_id = ? AND method = 'REQUEST' AND status = 'sent'",
    )
    .bind(event_id)
    .bind(member_id)
    .fetch_one(db)
    .await?;
    Ok(count > 0)
}

/// Outcome of the duplicate guard for one recipient.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum GuardDecision {
    /// Already sent at this sequence — skip silently.
    Skip,
    /// Not sent yet — proceed.
    Send,
    /// Guard query failed — count the recipient as failed, never send.
    Fail(String),
}

/// MAIL-04: fail-closed mapping of the guard query result.
pub(crate) fn guard_decision(r: std::result::Result<bool, sqlx::Error>) -> GuardDecision {
    match r {
        Ok(true) => GuardDecision::Skip,
        Ok(false) => GuardDecision::Send,
        Err(e) => GuardDecision::Fail(format!("Versandstatus konnte nicht geprüft werden: {e}")),
    }
}

/// Owned recipient of an invitation / removed-member CANCEL (`SqliteRow` is not
/// `Clone`, which `partition_recipients` needs).
#[derive(Clone)]
struct EventRecipient {
    id: i64,
    name: String,
    email: String,
    role: String,
}

fn event_recipients(rows: &[sqlx::sqlite::SqliteRow]) -> Vec<EventRecipient> {
    use sqlx::Row;
    rows.iter()
        .map(|m| EventRecipient {
            id: m.get("id"),
            name: m.get("name"),
            email: m.get("email"),
            role: m.get("role"),
        })
        .collect()
}

/// MAIL-06: split `recipients` by the duplicate guard BEFORE any send, so the
/// progress `total` equals recipients minus skipped and the bar reaches 100 %.
/// Returns `(to_send, skipped, guard_failed)`:
/// - `to_send`: guard said Send,
/// - `skipped`: count already up to date (reported, not in `total`). For
///   `REQUEST` that means sent at `>= min_seq`; for `CANCEL` (INT-05 / D-05)
///   the last sent row of the pair is already a `CANCEL` — independent of the
///   sequence, so a later sequence bump never repeats a delivered CANCEL
///   (`min_seq` is not evaluated for `CANCEL`),
/// - `guard_failed`: the guard query errored — fail-closed (MAIL-04), the caller
///   counts them as failed (never sent, never skipped) with the German message.
///
/// Must run under `SEND_LOCK` (same protection as the old inline guard).
pub(crate) async fn partition_recipients<T: Clone>(
    db: &sqlx::SqlitePool,
    event_id: i64,
    min_seq: i64,
    method: &str,
    recipients: &[T],
    member_id_of: impl Fn(&T) -> i64,
) -> (Vec<T>, usize, Vec<(T, String)>) {
    let mut to_send = Vec::new();
    let mut skipped = 0usize;
    let mut guard_failed = Vec::new();
    for r in recipients {
        let member_id = member_id_of(r);
        let already_done = if method == "CANCEL" {
            last_sent_method(db, event_id, member_id)
                .await
                .map(|m| m.as_deref() == Some("CANCEL"))
        } else {
            recipient_already_sent(db, event_id, member_id, min_seq, method).await
        };
        match guard_decision(already_done) {
            GuardDecision::Skip => {
                if method == "CANCEL" {
                    log::debug!(
                        "Ueberspringe CANCEL fuer member_id={}: letzte gesendete Nachricht ist bereits eine Absage (Event {})",
                        member_id,
                        event_id
                    );
                } else {
                    log::debug!(
                        "Ueberspringe {} fuer member_id={}: bereits gesendet bei Sequenz >= {} fuer Event {}",
                        method,
                        member_id,
                        min_seq,
                        event_id
                    );
                }
                skipped += 1;
            }
            GuardDecision::Send => to_send.push(r.clone()),
            GuardDecision::Fail(msg) => {
                log::error!(
                    "Duplikat-Pruefung ({}) fehlgeschlagen fuer member_id={}: {}",
                    method,
                    member_id,
                    msg
                );
                guard_failed.push((r.clone(), msg));
            }
        }
    }
    (to_send, skipped, guard_failed)
}

/// Build the plain-text email body in German.
#[allow(clippy::too_many_arguments)]
fn build_plain_text(
    event_title: &str,
    _event_type: &str,
    _status: &str,
    start: &str,
    end: &str,
    location: Option<&str>,
    description: Option<&str>,
    organizer_name: &str,
    organizer_email: &str,
    method: &str,
    cancel_reason: Option<&str>,
) -> String {
    let mut body = String::new();

    if method == "CANCEL" {
        body.push_str("ABGESAGT\n\n");
        if let Some(reason) = cancel_reason {
            if !reason.trim().is_empty() {
                body.push_str(&format!("Absagegrund: {}\n\n", reason));
            }
        }
    }

    body.push_str(&format!("Einladung: {}\n\n", event_title));
    body.push_str(&format!("Wann: {}\n", format_german_datetime(start)));
    body.push_str(&format!("    bis {}\n", format_german_datetime(end)));

    if let Some(loc) = location {
        if !loc.trim().is_empty() {
            body.push_str(&format!("\nWo: {}\n", loc));
        }
    }

    if let Some(desc) = description {
        if !desc.trim().is_empty() {
            body.push_str(&format!("\nBeschreibung: {}\n", desc));
        }
    }

    body.push_str(&format!(
        "\n--\nGesendet von {} <{}>\n",
        organizer_name, organizer_email
    ));

    body
}

/// Build a branded HTML email body in German.
///
/// Table-based layout with inline CSS only (email-safe, no external stylesheets).
/// Supports three variants:
/// - Normal (REQUEST, first send): header with type color, event details
/// - Update (REQUEST, is_update): same as normal (diff highlighting deferred to v2)
/// - Cancel (CANCEL): red banner, strikethrough event details, optional cancel reason
#[allow(clippy::too_many_arguments)]
fn build_html_email(
    band_name: &str,
    event_title: &str,
    event_type: &str,
    _status: &str,
    start: &str,
    end: &str,
    location: Option<&str>,
    description: Option<&str>,
    organizer_name: &str,
    organizer_email: &str,
    method: &str,
    cancel_reason: Option<&str>,
    _changes: Option<&[(String, String, String)]>,
) -> String {
    // Muted type colors (per user decision)
    let header_color = match event_type.to_lowercase().as_str() {
        "gig" => "#C4B5FD",     // violet-300
        "probe" => "#6EE7B7",   // emerald-300
        "meeting" => "#FCD34D", // amber-300
        _ => "#D1D5DB",         // gray-300
    };

    let type_label = match event_type.to_lowercase().as_str() {
        "gig" => "Gig",
        "probe" => "Probe",
        "meeting" => "Meeting",
        _ => "Sonstiges",
    };

    let is_cancel = method == "CANCEL";

    // Format date/time strings
    let start_fmt = format_german_datetime(start);
    let end_fmt = format_german_datetime(end);

    // Title display (with strikethrough if cancelled)
    let title_display = if is_cancel {
        format!("<del>{}</del>", html_escape(event_title))
    } else {
        html_escape(event_title)
    };

    // Cancel banner
    let cancel_banner = if is_cancel {
        let reason_html = if let Some(r) = cancel_reason {
            if !r.trim().is_empty() {
                format!(
                    "<p style=\"margin:8px 0 0 0; font-size:14px;\">Absagegrund: {}</p>",
                    html_escape(r)
                )
            } else {
                String::new()
            }
        } else {
            String::new()
        };
        format!(
            "<tr>\
               <td style=\"background:#EF4444; color:#ffffff; padding:16px 24px; text-align:center;\">\
                 <strong style=\"font-size:18px;\">ABGESAGT</strong>\
                 {}\
               </td>\
             </tr>",
            reason_html
        )
    } else {
        String::new()
    };

    // "Wann" row — strikethrough if cancelled
    let when_style = if is_cancel {
        " text-decoration:line-through; color:#9CA3AF;"
    } else {
        ""
    };
    let location_row = match location {
        Some(loc) if !loc.trim().is_empty() => {
            let loc_style = if is_cancel {
                " text-decoration:line-through; color:#9CA3AF;"
            } else {
                ""
            };
            format!(
                "<tr>\
                   <td style=\"padding:0 24px 12px;\
                     font-family:Arial,Helvetica,sans-serif; font-size:15px; color:#374151;{}\">\
                     <strong>Wo:</strong> {}\
                   </td>\
                 </tr>",
                loc_style,
                html_escape(loc)
            )
        }
        _ => String::new(),
    };

    let description_row = match description {
        Some(desc) if !desc.trim().is_empty() => {
            let desc_style = if is_cancel {
                " text-decoration:line-through; color:#9CA3AF;"
            } else {
                ""
            };
            format!(
                "<tr>\
                   <td style=\"padding:0 24px 12px;\
                     font-family:Arial,Helvetica,sans-serif; font-size:15px; color:#374151;{}\">\
                     <strong>Beschreibung:</strong><br>{}\
                   </td>\
                 </tr>",
                desc_style,
                nl2br(&html_escape(desc))
            )
        }
        _ => String::new(),
    };

    format!(
        r#"<!DOCTYPE html>
<html>
<head><meta charset="utf-8"></head>
<body style="margin:0; padding:20px; background:#f0f0f0; font-family:Arial,Helvetica,sans-serif;">
<table width="100%" cellpadding="0" cellspacing="0" style="max-width:600px; margin:0 auto; background:#ffffff; border-radius:8px; overflow:hidden;">

  <!-- Header -->
  <tr>
    <td style="background:{header_color}; padding:24px;">
      <p style="margin:0 0 8px 0; font-size:12px; color:#4B5563; font-family:Arial,Helvetica,sans-serif;">BandCal &mdash; {band_name_html}</p>
      <span style="display:inline-block; background:rgba(0,0,0,0.15); color:#1F2937; padding:3px 10px; border-radius:12px; font-size:12px; font-weight:bold; font-family:Arial,Helvetica,sans-serif;">{type_label}</span>
    </td>
  </tr>

  {cancel_banner}

  <!-- Title -->
  <tr>
    <td style="padding:24px 24px 16px; font-family:Arial,Helvetica,sans-serif;">
      <h2 style="margin:0; font-size:22px; color:#111827;">{title_display}</h2>
    </td>
  </tr>

  <!-- Wann -->
  <tr>
    <td style="padding:0 24px 12px; font-family:Arial,Helvetica,sans-serif; font-size:15px; color:#374151;{when_style}">
      <strong>Wann:</strong> {start_fmt}<br>
      <span style="margin-left:48px;">bis {end_fmt}</span>
    </td>
  </tr>

  {location_row}

  {description_row}

  <!-- Spacer -->
  <tr><td style="padding:12px 0;">&nbsp;</td></tr>

  <!-- Footer -->
  <tr>
    <td style="background:#f5f5f5; padding:12px 24px; font-family:Arial,Helvetica,sans-serif; font-size:12px; color:#6B7280;">
      Einladung von {organizer_name_html} &lt;{organizer_email_html}&gt;
    </td>
  </tr>

</table>
</body>
</html>"#,
        header_color = header_color,
        band_name_html = html_escape(band_name),
        type_label = type_label,
        cancel_banner = cancel_banner,
        title_display = title_display,
        when_style = when_style,
        start_fmt = start_fmt,
        end_fmt = end_fmt,
        location_row = location_row,
        description_row = description_row,
        organizer_name_html = html_escape(organizer_name),
        organizer_email_html = html_escape(organizer_email),
    )
}

/// Escape HTML special characters for safe embedding in HTML body.
fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Convert newlines to HTML <br> tags.
fn nl2br(s: &str) -> String {
    s.replace('\n', "<br>")
}

/// Build a header mailbox from a display name and an address (D-14).
///
/// Never parses free text: the address is parsed on its own and the name is
/// attached with `Mailbox::new`, so commas, `@`, brackets, quotes, colons and
/// semicolons in a name are encoded by lettre instead of breaking the parse or
/// being dropped. CR and LF are removed from the name (SMTP header-injection
/// guard, K-4); the name is trimmed, and an empty result yields a mailbox
/// without display name (never an empty one in the header).
pub(crate) fn build_mailbox(name: &str, email: &str) -> Result<lettre::message::Mailbox> {
    let address: lettre::Address = email.trim().parse()?;
    let name = crate::ics::strip_crlf(name);
    let name = name.trim();
    let display = if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    };
    Ok(lettre::message::Mailbox::new(display, address))
}

/// Build a lettre::Message with the correct MIME structure for cross-client
/// calendar Accept/Decline buttons.
///
/// CRITICAL nesting (per RESEARCH.md Pattern 3 and Outlook MS-STANOICAL spec):
///   multipart/mixed
///     -> multipart/alternative  (FIRST child — Outlook requirement!)
///        -> text/plain
///        -> text/html
///        -> text/calendar; charset=utf-8; method={METHOD}  (inline ICS)
///     -> application/ics attachment named "einladung.ics"  (SECOND child)
///
/// One fresh Message per recipient (never reuse builders -- Pitfall 7).
#[allow(clippy::too_many_arguments)]
fn build_mime_email(
    from: &str,
    from_name: &str,
    to_email: &str,
    to_name: &str,
    subject: &str,
    plain_text: &str,
    html_body: &str,
    ics_content: &str,
    method: &str,
) -> std::result::Result<lettre::Message, AppError> {
    use lettre::message::{header::ContentType, Attachment, Message, MultiPart, SinglePart};

    // From and To are built structurally (D-14). The CR/LF protection against
    // SMTP header injection (K-4) lives in `build_mailbox`.
    let from_mailbox = build_mailbox(from_name, from)?;
    let to_mailbox = build_mailbox(to_name, to_email)?;

    // text/calendar content type with method parameter
    let cal_ct = ContentType::parse(&format!("text/calendar; charset=utf-8; method={}", method))
        .map_err(|e| AppError::Other(format!("Invalid calendar content type: {}", e)))?;

    // application/ics for the attachment
    let ics_attach_ct = ContentType::parse("application/ics")
        .map_err(|e| AppError::Other(format!("Invalid ICS attachment content type: {}", e)))?;

    let ics_bytes = ics_content.as_bytes().to_vec();

    let email = Message::builder()
        .from(from_mailbox)
        .to(to_mailbox)
        // Strip CR/LF from the subject (built from the user-controlled event
        // title) to close the SMTP Subject-header-injection vector (K-4).
        .subject(crate::ics::strip_crlf(subject))
        .multipart(
            MultiPart::mixed()
                // FIRST child: multipart/alternative (Outlook iMIP requirement)
                .multipart(
                    MultiPart::alternative()
                        .singlepart(SinglePart::plain(plain_text.to_string()))
                        .singlepart(SinglePart::html(html_body.to_string()))
                        .singlepart(
                            SinglePart::builder()
                                .header(cal_ct)
                                .body(ics_content.to_string()),
                        ),
                )
                // SECOND child: application/ics attachment (Gmail, Outlook attachment view)
                .singlepart(
                    Attachment::new(String::from("einladung.ics")).body(ics_bytes, ics_attach_ct),
                ),
        )?;

    Ok(email)
}

// ---------------------------------------------------------------------------
// Tauri commands
// ---------------------------------------------------------------------------

/// Check if any event members have blockers overlapping with the event time.
///
/// Returns a list of members (non-Manager, active) who have conflicts.
/// Used by the frontend send dialog to display a yellow conflict warning.
#[tauri::command]
pub async fn check_send_conflicts(
    state: State<'_, AppState>,
    event_id: i64,
) -> Result<Vec<ConflictMember>> {
    use sqlx::Row;

    // Get event time range
    let event_row = sqlx::query("SELECT start_at, end_at FROM events WHERE id = ?")
        .bind(event_id)
        .fetch_one(&state.db)
        .await?;

    let start_at: String = event_row.get("start_at");
    let end_at: String = event_row.get("end_at");

    let rows = sqlx::query(
        "SELECT DISTINCT m.id, m.name \
         FROM members m \
         JOIN event_members em ON em.member_id = m.id \
         JOIN blockers b ON b.member_id = m.id \
         WHERE em.event_id = ? \
           AND b.start_at < ? \
           AND b.end_at > ? \
           AND m.role != 'Manager' \
           AND m.active = 1",
    )
    .bind(event_id)
    .bind(&end_at)
    .bind(&start_at)
    .fetch_all(&state.db)
    .await?;

    Ok(rows
        .into_iter()
        .map(|r| ConflictMember {
            id: r.get("id"),
            name: r.get("name"),
        })
        .collect())
}

/// Get the send status for all members linked to an event.
///
/// Returns per-recipient status (sent/failed/ausstehend), timestamps, and a
/// `has_pending_update` flag that is true when the event still owes a mail
/// (G-09-1: non-CANCELLED = `active_event_owes_mail_sql`, CANCELLED =
/// `cancelled_event_owes_cancel_sql`; no sequence comparison).
///
/// Uses a single LEFT JOIN with ROW_NUMBER() to fetch per-member latest send
/// log in one query instead of N+1 individual queries.
#[tauri::command]
pub async fn get_event_send_status(
    state: State<'_, AppState>,
    event_id: i64,
) -> Result<EventSendStatus> {
    get_event_send_status_inner(&state.db, event_id).await
}

/// Pool-based body of `get_event_send_status` (testable without Tauri State).
pub(crate) async fn get_event_send_status_inner(
    db: &sqlx::SqlitePool,
    event_id: i64,
) -> Result<EventSendStatus> {
    use sqlx::Row;

    // Single query: join members with their latest send log entry via ROW_NUMBER()
    let rows = sqlx::query(
        "SELECT m.id AS member_id, m.name AS member_name, \
                l.status AS log_status, l.sent_at, l.error, l.method \
         FROM members m \
         JOIN event_members em ON em.member_id = m.id \
         LEFT JOIN ( \
           SELECT event_id, member_id, status, sent_at, error, method, \
                  ROW_NUMBER() OVER (PARTITION BY member_id ORDER BY sent_at DESC, id DESC) AS rn \
           FROM event_send_log \
           WHERE event_id = ? \
         ) l ON l.member_id = m.id AND l.rn = 1 \
         WHERE em.event_id = ? AND m.active = 1 AND m.role != 'Manager'",
    )
    .bind(event_id)
    .bind(event_id)
    .fetch_all(db)
    .await?;

    let mut recipients: Vec<RecipientStatus> = Vec::new();
    let mut last_sent_at_global: Option<String> = None;
    let mut last_method: Option<String> = None;

    for row in &rows {
        let member_id: i64 = row.get("member_id");
        let member_name: String = row.get("member_name");
        let log_status: Option<String> = row.get("log_status");
        let sent_at: Option<String> = row.get("sent_at");
        let error: Option<String> = row.get("error");
        let method: Option<String> = row.get("method");

        let status = log_status.unwrap_or_else(|| "ausstehend".to_string());

        // Track global last sent and method
        if let Some(ref ts) = sent_at {
            match &last_sent_at_global {
                None => {
                    last_sent_at_global = Some(ts.clone());
                }
                Some(current) if ts > current => {
                    last_sent_at_global = Some(ts.clone());
                }
                _ => {}
            }
        }
        if last_method.is_none() {
            if let Some(ref m) = method {
                last_method = Some(m.clone());
            }
        }

        recipients.push(RecipientStatus {
            member_id,
            member_name,
            status,
            sent_at,
            error,
        });
    }

    // Does the event still owe a mail? (G-09-1: same definitions as the sync selectors)
    // And does anyone already hold the current state? (D-24, `has_current_recipient`)
    let (has_pending_update, has_current_recipient, has_pending_member) = {
        // AssertSqlSafe: die Fragmente `cancelled_event_owes_cancel_sql()`,
        // `active_event_owes_mail_sql()`, `event_has_current_recipient_sql()` und
        // `pending_member_sql()` sind Konstanten ohne Platzhalter und ohne Nutzereingabe; `event_id` wird gebunden.
        let sql = format!(
            "SELECT e.status, {owes_cancel} AS owes_cancel, {owes_mail} AS owes_mail, \
             {has_current} AS has_current, {pending_member} AS pending_member \
             FROM events e \
             WHERE e.id = ?",
            owes_cancel = cancelled_event_owes_cancel_sql(),
            owes_mail = active_event_owes_mail_sql(),
            has_current = event_has_current_recipient_sql(),
            pending_member = pending_member_sql(),
        );
        let row = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(event_id)
            .fetch_optional(db)
            .await?;

        match row {
            None => (false, false, false),
            Some(r) => {
                let status: String = r.get("status");
                if status == "CANCELLED" {
                    // D-21: same definition as the sync selector; D-24: no current
                    // recipient and no pending member for a cancelled event.
                    (r.get::<bool, _>("owes_cancel"), false, false)
                } else {
                    // G-09-1 / D-23: New ∪ Updated without type and time filter.
                    (
                        r.get::<bool, _>("owes_mail"),
                        r.get::<bool, _>("has_current"),
                        r.get::<bool, _>("pending_member"),
                    )
                }
            }
        }
    };

    let has_sent_request: bool = sqlx::query_scalar(concat!(
        "SELECT EXISTS (SELECT 1 FROM event_send_log \
         WHERE event_id = ? AND method = 'REQUEST' AND ",
        reached_recipient_sql!("event_send_log"),
        ")"
    ))
    .bind(event_id)
    .fetch_one(db)
    .await?;

    Ok(EventSendStatus {
        last_sent_at: last_sent_at_global,
        has_pending_update,
        recipients,
        method: last_method,
        has_sent_request,
        has_current_recipient,
        has_pending_member,
    })
}

/// Get send statuses for multiple events in a single batch call.
///
/// Instead of N individual `get_event_send_status` IPC calls (one per event),
/// this command fetches all statuses in just three SQL queries total.
/// Returns a HashMap of event_id -> EventSendStatus.
#[tauri::command]
pub async fn get_send_statuses_batch(
    state: State<'_, AppState>,
    event_ids: Vec<i64>,
) -> Result<std::collections::HashMap<i64, EventSendStatus>> {
    get_send_statuses_batch_inner(&state.db, event_ids).await
}

/// Pool-based body of `get_send_statuses_batch` (testable without Tauri State).
pub(crate) async fn get_send_statuses_batch_inner(
    db: &sqlx::SqlitePool,
    event_ids: Vec<i64>,
) -> Result<std::collections::HashMap<i64, EventSendStatus>> {
    use sqlx::Row;
    use std::collections::HashMap;

    if event_ids.is_empty() {
        return Ok(HashMap::new());
    }

    // Build positional placeholder string: ?,?,?...
    let placeholders = event_ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");

    // --- Query 1: Recipients with latest send log per (event_id, member_id) ---
    let sql_recipients = format!(
        "SELECT em.event_id, m.id AS member_id, m.name AS member_name, \
                l.status AS log_status, l.sent_at, l.error, l.method \
         FROM members m \
         JOIN event_members em ON em.member_id = m.id \
         LEFT JOIN ( \
           SELECT event_id, member_id, status, sent_at, error, method, \
                  ROW_NUMBER() OVER (PARTITION BY event_id, member_id ORDER BY sent_at DESC, id DESC) AS rn \
           FROM event_send_log \
           WHERE event_id IN ({placeholders}) \
         ) l ON l.member_id = m.id AND l.event_id = em.event_id AND l.rn = 1 \
         WHERE em.event_id IN ({placeholders}) AND m.active = 1 AND m.role != 'Manager'",
        placeholders = placeholders,
    );

    // AssertSqlSafe: `placeholders` besteht nur aus `?`-Platzhaltern (eine pro ID); alle IDs werden gebunden.
    let mut q = sqlx::query(sqlx::AssertSqlSafe(sql_recipients));
    // Bind event_ids twice (subquery + outer WHERE)
    for &id in &event_ids {
        q = q.bind(id);
    }
    for &id in &event_ids {
        q = q.bind(id);
    }
    let rows = q.fetch_all(db).await?;

    // Group results by event_id
    struct EventData {
        recipients: Vec<RecipientStatus>,
        last_sent_at: Option<String>,
        last_method: Option<String>,
    }

    let mut per_event: HashMap<i64, EventData> = HashMap::new();

    for row in &rows {
        let event_id: i64 = row.get("event_id");
        let member_id: i64 = row.get("member_id");
        let member_name: String = row.get("member_name");
        let log_status: Option<String> = row.get("log_status");
        let sent_at: Option<String> = row.get("sent_at");
        let error: Option<String> = row.get("error");
        let method: Option<String> = row.get("method");

        let status = log_status.unwrap_or_else(|| "ausstehend".to_string());

        let data = per_event.entry(event_id).or_insert_with(|| EventData {
            recipients: Vec::new(),
            last_sent_at: None,
            last_method: None,
        });

        // Track global last sent and method per event
        if let Some(ref ts) = sent_at {
            match &data.last_sent_at {
                None => {
                    data.last_sent_at = Some(ts.clone());
                }
                Some(current) if ts > current => {
                    data.last_sent_at = Some(ts.clone());
                }
                _ => {}
            }
        }
        if data.last_method.is_none() {
            if let Some(ref m) = method {
                data.last_method = Some(m.clone());
            }
        }

        data.recipients.push(RecipientStatus {
            member_id,
            member_name,
            status,
            sent_at,
            error,
        });
    }

    // --- Query 2: events that still owe a mail (G-09-1, D-21) ---
    let sql_pending = format!(
        "SELECT e.id AS event_id, e.status, \
         {owes_cancel} AS owes_cancel, {owes_mail} AS owes_mail, \
         {has_current} AS has_current, {pending_member} AS pending_member \
         FROM events e \
         WHERE e.id IN ({placeholders})",
        placeholders = placeholders,
        owes_cancel = cancelled_event_owes_cancel_sql(),
        owes_mail = active_event_owes_mail_sql(),
        has_current = event_has_current_recipient_sql(),
        pending_member = pending_member_sql(),
    );

    // AssertSqlSafe: `placeholders` besteht nur aus `?`-Platzhaltern (eine pro ID); alle IDs werden gebunden.
    // `cancelled_event_owes_cancel_sql()`, `active_event_owes_mail_sql()` und `event_has_current_recipient_sql()` und `pending_member_sql()` sind Konstanten ohne Nutzereingabe.
    let mut q2 = sqlx::query(sqlx::AssertSqlSafe(sql_pending));
    for &id in &event_ids {
        q2 = q2.bind(id);
    }
    let pending_rows = q2.fetch_all(db).await?;

    let mut pending_map: HashMap<i64, bool> = HashMap::new();
    let mut current_map: HashMap<i64, bool> = HashMap::new();
    let mut pending_member_map: HashMap<i64, bool> = HashMap::new();
    for row in &pending_rows {
        let eid: i64 = row.get("event_id");
        let status: String = row.get("status");
        let (pending, current, pending_member) = if status == "CANCELLED" {
            // D-21: same definition as the sync selector; D-24: no current
            // recipient and no pending member for a cancelled event.
            (row.get::<bool, _>("owes_cancel"), false, false)
        } else {
            // G-09-1 / D-23: New ∪ Updated without type and time filter.
            (
                row.get::<bool, _>("owes_mail"),
                row.get::<bool, _>("has_current"),
                row.get::<bool, _>("pending_member"),
            )
        };
        pending_map.insert(eid, pending);
        current_map.insert(eid, current);
        pending_member_map.insert(eid, pending_member);
    }

    // --- Query 3: events with a REQUEST held by ANY member (WR-01, D-22) ---
    let sql_sent_request = format!(
        "SELECT DISTINCT event_id FROM event_send_log \
         WHERE event_id IN ({placeholders}) AND method = 'REQUEST' AND {reached}",
        reached = reached_recipient_sql!("event_send_log"),
        placeholders = placeholders,
    );
    // AssertSqlSafe: `placeholders` besteht nur aus `?`-Platzhaltern (eine pro ID), `reached` ist eine
    // Konstante; alle IDs werden gebunden.
    let mut q3 = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql_sent_request));
    for &id in &event_ids {
        q3 = q3.bind(id);
    }
    let sent_request_ids: std::collections::HashSet<i64> =
        q3.fetch_all(db).await?.into_iter().collect();

    // --- Combine into final result ---
    let mut result: HashMap<i64, EventSendStatus> = HashMap::new();
    for &eid in &event_ids {
        let data = per_event.remove(&eid);
        let has_pending_update = pending_map.get(&eid).copied().unwrap_or(false);
        let has_current_recipient = current_map.get(&eid).copied().unwrap_or(false);
        let has_pending_member = pending_member_map.get(&eid).copied().unwrap_or(false);
        let has_sent_request = sent_request_ids.contains(&eid);

        match data {
            Some(d) => {
                result.insert(
                    eid,
                    EventSendStatus {
                        last_sent_at: d.last_sent_at,
                        has_pending_update,
                        recipients: d.recipients,
                        method: d.last_method,
                        has_sent_request,
                        has_current_recipient,
                        has_pending_member,
                    },
                );
            }
            None => {
                result.insert(
                    eid,
                    EventSendStatus {
                        last_sent_at: None,
                        has_pending_update,
                        recipients: Vec::new(),
                        method: None,
                        has_sent_request,
                        has_current_recipient,
                        has_pending_member,
                    },
                );
            }
        }
    }

    Ok(result)
}

/// Zeitlimits je SMTP-Vorgang (SEC-13 / D-07). `.timeout()` am lettre-Builder
/// begrenzt im Tokio-Pfad nur den TCP-Connect, deshalb umschliesst
/// [`TimedMailer`] jeden Vorgang selbst.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SmtpLimits {
    /// TCP-Verbindungsaufbau (lettre-Builder).
    pub connect: std::time::Duration,
    /// Verbindungstest samt Begrüssung, TLS und Anmeldung.
    pub test: std::time::Duration,
    /// Senden einer Mail.
    pub send: std::time::Duration,
}

/// Werte im Betrieb.
pub(crate) const SMTP_LIMITS: SmtpLimits = SmtpLimits {
    connect: std::time::Duration::from_secs(15),
    test: std::time::Duration::from_secs(30),
    send: std::time::Duration::from_secs(60),
};

/// Im Testbuild kurze Fristen. Connect bleibt, weil ein geschlossener Port
/// unter Windows rund 2 s braucht.
fn smtp_limits() -> SmtpLimits {
    if cfg!(test) {
        SmtpLimits {
            test: std::time::Duration::from_secs(5),
            send: std::time::Duration::from_secs(2),
            ..SMTP_LIMITS
        }
    } else {
        SMTP_LIMITS
    }
}

/// Warum ein SMTP-Vorgang scheiterte. Die Texte landen je Empfänger im
/// Versandprotokoll und in der Oberfläche (D-08).
#[derive(Debug, thiserror::Error)]
pub(crate) enum MailFailure {
    #[error("{0}")]
    Smtp(#[from] lettre::transport::smtp::Error),

    #[error("Der Mailserver hat nicht innerhalb von {0} Sekunden geantwortet. Die E-Mail wurde nicht gesendet.")]
    ConnectTimeout(u64),

    /// Nur für Mails, deren Senden schon begonnen hat.
    #[error("Zeitüberschreitung beim Senden nach {0} Sekunden. Die E-Mail ist möglicherweise schon angekommen.")]
    SendTimeout(u64),

    #[error("Nicht gesendet, weil der Mailserver zuvor nicht geantwortet hat.")]
    Unusable,

    #[error(
        "Der Mailserver hat den Verbindungstest nicht bestätigt. Die E-Mail wurde nicht gesendet."
    )]
    NotConfirmed,
}

impl From<MailFailure> for AppError {
    fn from(failure: MailFailure) -> Self {
        match failure {
            MailFailure::Smtp(e) => AppError::Smtp(e),
            other => AppError::Other(other.to_string()),
        }
    }
}

/// So viele Sende-Zeitlimits in Folge sperren den [`TimedMailer`].
const MAX_SEND_TIMEOUTS_IN_A_ROW: u8 = 2;

/// SMTP-Transport mit Zeitlimit um jeden Vorgang (SEC-13). Der lettre-Transport
/// ist privat, damit nichts ohne Limit sendet.
///
/// Gesperrt wird der Mailer nach einem Verbindungs-Zeitlimit und nach dem
/// zweiten Sende-Zeitlimit in Folge. Nach dem ersten Sende-Zeitlimit sendet er
/// mit einem neuen Transport weiter, damit ein einzelner hängender Empfänger
/// die übrigen nicht aussperrt (D-08).
pub(crate) struct TimedMailer {
    /// Baut den Ersatz-Transport. Nur `build()` legt einen eigenen Pool an;
    /// ein `clone()` des Transports teilte sich den Pool mit dem alten.
    builder: lettre::transport::smtp::AsyncSmtpTransportBuilder,
    state: std::sync::Mutex<MailerState>,
    limits: SmtpLimits,
}

struct MailerState {
    transport: lettre::AsyncSmtpTransport<lettre::Tokio1Executor>,
    send_timeouts_in_a_row: u8,
    unusable: bool,
}

/// Ohne Felder: Builder und Transport tragen die Zugangsdaten.
impl std::fmt::Debug for TimedMailer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TimedMailer").finish_non_exhaustive()
    }
}

impl TimedMailer {
    fn state(&self) -> std::sync::MutexGuard<'_, MailerState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Der aktuelle Transport, solange der Mailer nicht gesperrt ist.
    fn transport(
        &self,
    ) -> std::result::Result<lettre::AsyncSmtpTransport<lettre::Tokio1Executor>, MailFailure> {
        let state = self.state();
        if state.unusable {
            return Err(MailFailure::Unusable);
        }
        Ok(state.transport.clone())
    }

    fn block(&self, failure: MailFailure) -> MailFailure {
        self.state().unusable = true;
        failure
    }

    /// Die abgebrochene Verbindung geht in den Pool ihres Transports zurück,
    /// ihre verspätete Antwort würde der nächsten Mail zugerechnet. Deshalb
    /// wird dieser Transport nie wieder benutzt: entweder ersetzt ihn ein neuer
    /// oder der Mailer ist gesperrt.
    fn send_timed_out(&self, seconds: u64) -> MailFailure {
        let mut state = self.state();
        state.send_timeouts_in_a_row += 1;
        if state.send_timeouts_in_a_row >= MAX_SEND_TIMEOUTS_IN_A_ROW {
            state.unusable = true;
        } else {
            state.transport = self.builder.clone().build();
        }
        MailFailure::SendTimeout(seconds)
    }

    /// Verbindungstest unter dem Test-Limit. Es wurde nichts gesendet, deshalb
    /// behauptet kein Fehler von hier eine mögliche Ankunft.
    pub(crate) async fn test_connection(&self) -> std::result::Result<(), MailFailure> {
        let transport = self.transport()?;
        match tokio::time::timeout(self.limits.test, transport.test_connection()).await {
            Err(_) => Err(self.block(MailFailure::ConnectTimeout(self.limits.test.as_secs()))),
            // Das Connect-Limit von lettre greift vor dem Test-Limit und kommt
            // als lettre-Fehler an.
            Ok(Err(e)) if e.is_timeout() => {
                Err(self.block(MailFailure::ConnectTimeout(self.limits.connect.as_secs())))
            }
            Ok(Err(e)) => Err(e.into()),
            Ok(Ok(false)) => Err(MailFailure::NotConfirmed),
            Ok(Ok(true)) => Ok(()),
        }
    }

    /// Erst die Verbindung prüfen, dann senden. Erst der zweite Schritt gilt
    /// als begonnen.
    pub(crate) async fn deliver(
        &self,
        msg: lettre::Message,
    ) -> std::result::Result<(), MailFailure> {
        self.test_connection().await?;
        self.send_checked(msg).await
    }

    /// Der Sendeschritt. Nur sein Ausgang zählt die Sende-Zeitlimits: ein
    /// bestandener Verbindungstest setzt den Zähler nicht zurück.
    ///
    /// Restlücke (aus dem lettre-Quelltext gelesen): das Sende-Limit umfasst
    /// mehr als `DATA`. lettre gibt die geprüfte Verbindung in einer eigenen
    /// Aufgabe an den Pool zurück und kann deshalb eine zweite öffnen oder die
    /// alte erneut mit NOOP prüfen; danach folgen `MAIL FROM`, `RCPT TO` und
    /// das Warten auf `354`. Schweigt der Server an einer dieser Stellen, nennt
    /// die Meldung eine mögliche Ankunft, obwohl kein Inhalt gesendet wurde.
    async fn send_checked(&self, msg: lettre::Message) -> std::result::Result<(), MailFailure> {
        let transport = self.transport()?;
        let started = std::time::Instant::now();
        let sending = lettre::AsyncTransport::send(&transport, msg);
        match tokio::time::timeout(self.limits.send, sending).await {
            Err(_) => Err(self.send_timed_out(self.limits.send.as_secs())),
            // Ein Zeitlimit aus lettre oder dem Betriebssystem, vor unserem.
            Ok(Err(e)) if e.is_timeout() => {
                Err(self.send_timed_out(started.elapsed().as_secs().max(1)))
            }
            Ok(outcome) => {
                self.state().send_timeouts_in_a_row = 0;
                outcome.map(|_| ()).map_err(MailFailure::from)
            }
        }
    }
}

/// Build a [`TimedMailer`] from settings WITHOUT testing the connection.
///
/// Reused by `send_invitation_inner`, `send_cancel_inner` and `full_sync`
/// so the encryption-match + credential wiring lives in exactly one place. The
/// caller is responsible for `test_connection()` (the SMTP gate) — see M12.
pub(crate) fn build_mailer(settings: &crate::commands::settings::Settings) -> Result<TimedMailer> {
    build_mailer_with_limits(settings, smtp_limits())
}

fn build_mailer_with_limits(
    settings: &crate::commands::settings::Settings,
    limits: SmtpLimits,
) -> Result<TimedMailer> {
    use lettre::transport::smtp::authentication::Credentials;
    use lettre::{AsyncSmtpTransport, Tokio1Executor};

    // SEC-13 / D-25: erst das Ziel, dann das Passwort. Geprüft und benutzt wird
    // dieselbe `settings`-Instanz. Jeder Versandweg läuft durch diese Stelle.
    let target = crate::server_trust::require_smtp(settings)?;

    // D-12/WR-07: deckt alle vier build_mailer-Aufrufer ab (build_mailer_from_db,
    // mail.rs:1065/:1686, sync.rs:536). Ruft direkt settings::smtp_password_for_send
    // statt roh crypto::decrypt_secret auf, damit der Tri-State ausgewertet wird:
    // ein leeres gespeichertes Passwort bricht hier sofort mit "SMTP-Passwort ist
    // erforderlich" ab, statt als Ok(String::new()) durchzurutschen und waehrend
    // eines Syncs pro Event einen rohen SMTP-Auth-Fehler zu erzeugen. Der
    // Unreadable-Wortlaut kommt jetzt strukturell aus derselben Quelle wie bei
    // smtp_password_for_send, statt hier separat dupliziert zu sein.
    let smtp_password = crate::commands::settings::smtp_password_for_send(&settings.smtp_password)?;
    let creds = Credentials::new(settings.smtp_user.clone(), smtp_password);
    let host = target.host().to_string();
    let port = target.port();

    // H-6: only an EXPLICIT "NONE" may use the unencrypted transport (with a
    // loud warning). Any other unknown value (legacy/typo like "ssl", "None",
    // "", or a value smuggled in via an imported DB) must be rejected — never
    // silently fall back to plaintext, which would leak credentials + body.
    let builder = match settings.smtp_encryption.as_str() {
        "SSL" => AsyncSmtpTransport::<Tokio1Executor>::relay(&host)?
            .port(port)
            .credentials(creds)
            .timeout(Some(limits.connect)),
        "STARTTLS" => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&host)?
            .port(port)
            .credentials(creds)
            .timeout(Some(limits.connect)),
        "NONE" => {
            log::warn!(
                "SMTP-Verschlüsselung NONE — Zugangsdaten und E-Mail-Inhalt werden im Klartext übertragen"
            );
            AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&host)
                .port(port)
                .credentials(creds)
                .timeout(Some(limits.connect))
        }
        other => return Err(crate::server_trust::unknown_smtp_encryption(other)),
    };
    Ok(TimedMailer {
        state: std::sync::Mutex::new(MailerState {
            transport: builder.clone().build(),
            send_timeouts_in_a_row: 0,
            unusable: false,
        }),
        builder,
        limits,
    })
}

/// Load settings from the DB, enforce the SMTP-host guard, and build the mailer.
/// Used by `full_sync` to build ONE shared transport for all 3 mail loops.
pub(crate) async fn build_mailer_from_db(db: &sqlx::SqlitePool) -> Result<TimedMailer> {
    let settings = crate::commands::settings::get_settings_inner(db).await?;
    if settings.smtp_host.trim().is_empty() {
        return Err(AppError::Other(
            "SMTP-Host ist nicht konfiguriert".to_string(),
        ));
    }
    build_mailer(&settings)
}

/// Ein gescheiterter Versand, wie ihn die Sendeschleifen protokollieren.
#[derive(Debug)]
pub(crate) struct SendFailure {
    /// Text für Versandprotokoll und Oberfläche.
    pub(crate) message: String,
    /// Die Mail lief ins Sende-Zeitlimit und ist möglicherweise angekommen.
    pub(crate) maybe_delivered: bool,
}

/// Geboxtes `Send`-Future aus Bordmitteln, damit der Produktivcode ohne die
/// Crate `futures` auskommt.
type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// Transport seam of the send cores (INT-09 / D-03): production sends through
/// the SMTP transport, tests observe the messages through a recording fake.
/// Deliberately narrow (one method, string error) so a fake can fail single
/// recipients; the user-facing error texts are those of `MailFailure`.
pub(crate) trait MailSender: Send + Sync {
    fn send<'a>(&'a self, msg: lettre::Message) -> BoxFuture<'a, std::result::Result<(), String>>;

    /// Wie [`Self::send`], sagt aber zusätzlich, ob die Mail angekommen sein
    /// kann. Die Sendeschleifen rufen nur diese Methode. Ohne eigene
    /// Implementierung gilt ein Fehlschlag als sicher nicht angekommen; wer
    /// wirklich über SMTP sendet, muss sie überschreiben.
    fn send_tracked<'a>(
        &'a self,
        msg: lettre::Message,
    ) -> BoxFuture<'a, std::result::Result<(), SendFailure>> {
        let sending = self.send(msg);
        Box::pin(async move {
            sending.await.map_err(|message| SendFailure {
                message,
                maybe_delivered: false,
            })
        })
    }
}

impl MailSender for TimedMailer {
    fn send<'a>(&'a self, msg: lettre::Message) -> BoxFuture<'a, std::result::Result<(), String>> {
        Box::pin(async move { self.send_tracked(msg).await.map_err(|e| e.message) })
    }

    fn send_tracked<'a>(
        &'a self,
        msg: lettre::Message,
    ) -> BoxFuture<'a, std::result::Result<(), SendFailure>> {
        Box::pin(async move {
            self.deliver(msg).await.map_err(|e| SendFailure {
                maybe_delivered: matches!(e, MailFailure::SendTimeout(_)),
                message: e.to_string(),
            })
        })
    }
}

/// Ob der gescheiterte Versand angekommen sein kann.
fn maybe_delivered(result: &std::result::Result<(), SendFailure>) -> bool {
    matches!(
        result,
        Err(SendFailure {
            maybe_delivered: true,
            ..
        })
    )
}

/// Nimmt den Fehler eines Empfängers in die Liste auf. Möglicherweise
/// angekommene Mails stehen vorn, denn die Dialoge zeigen nur den ersten Fehler
/// (D-23). `maybe_listed` zählt sie.
fn list_send_error(
    errors: &mut Vec<String>,
    maybe_listed: &mut usize,
    member_name: &str,
    failure: &SendFailure,
) {
    let text = format!("{member_name}: {}", failure.message);
    if failure.maybe_delivered {
        errors.insert(*maybe_listed, text);
        *maybe_listed += 1;
    } else {
        errors.push(text);
    }
}

/// Der Versand scheiterte UND liess sich nicht protokollieren. Ohne Zeile weiss
/// BandCal nichts von einer möglicherweise angekommenen Mail, deshalb erfährt es
/// der Nutzer. Das Log nennt nur IDs.
fn unlogged_failure(member_name: &str, member_id: i64, event_id: i64, log_err: &str) -> String {
    log::error!(
        "Send-Log INSERT nach Versandfehler fehlgeschlagen (Termin {}, Mitglied {}): {}",
        event_id,
        member_id,
        crate::logging::error_text_for_log(log_err)
    );
    format!("{member_name}: Versand-Protokoll konnte nicht gespeichert werden.")
}

/// Send event invitations (METHOD:REQUEST) to all non-Manager active members.
///
/// For each recipient:
/// 1. Builds a per-recipient ICS via crate::ics::build_ics
/// 2. Builds subject, plain text, and HTML email
/// 3. Sends via SMTP transport
/// 4. Inserts a row into event_send_log
/// 5. Emits "send_progress" Tauri event
///
/// Returns SendResult with success/failure counts.
#[tauri::command]
pub async fn send_event_invitation(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    event_id: i64,
    expected_sequence: Option<i64>,
) -> Result<SendResult> {
    send_invitation_inner(&state.db, &app, event_id, expected_sequence, None, None).await
}

/// Inner implementation of send_event_invitation, callable without Tauri State wrapper.
/// Used by both the Tauri command and `full_sync`.
///
/// Thin AppHandle wrapper: the whole logic (incl. the send lock) lives in
/// `send_invitation_core`, which tests drive without an AppHandle. The closure
/// only forwards progress to the webview.
pub(crate) async fn send_invitation_inner(
    db: &sqlx::SqlitePool,
    app: &tauri::AppHandle,
    event_id: i64,
    expected_sequence: Option<i64>,
    shared_mailer: Option<&TimedMailer>,
    shared_settings: Option<&crate::commands::settings::Settings>,
) -> Result<SendResult> {
    use tauri::Emitter;

    let emit = |p: &SendProgress| {
        let _ = app.emit("send_progress", p.clone());
    };
    send_invitation_core(
        db,
        &emit,
        event_id,
        expected_sequence,
        shared_mailer.map(|m| m as &dyn MailSender),
        shared_settings,
    )
    .await
}

/// Body of `send_invitation_inner`, decoupled from `tauri::AppHandle` via `emit`
/// and from the concrete SMTP transport via `MailSender` (INT-09 / D-01, D-03).
/// The send lock is the FIRST statement (MAIL-04) — keep it that way, the test
/// `mail04_entry_points_take_lock_before_guard_and_send` enforces the order.
pub(crate) async fn send_invitation_core(
    db: &sqlx::SqlitePool,
    emit: &(dyn Fn(&SendProgress) + Send + Sync),
    event_id: i64,
    expected_sequence: Option<i64>,
    shared_mailer: Option<&dyn MailSender>,
    shared_settings: Option<&crate::commands::settings::Settings>,
) -> Result<SendResult> {
    use crate::commands::settings::get_settings_inner;
    use crate::ics::{build_ics, AttendeeInfo};
    use sqlx::Row;

    // MAIL-04: serialize guard check + SMTP send + send-log insert process-wide.
    let _send_guard = acquire_send_lock().await;

    // L10: optional shared Settings (full_sync loads once and threads them in,
    // avoiding K Singleton-Reads). None -> per-call load preserves the single-call
    // contract for direct callers.
    let owned_settings;
    let settings: &crate::commands::settings::Settings = match shared_settings {
        Some(s) => s,
        None => {
            owned_settings = get_settings_inner(db).await?;
            &owned_settings
        }
    };

    // Validate SMTP config
    if settings.smtp_host.trim().is_empty() {
        return Err(AppError::Other(
            "SMTP-Host ist nicht konfiguriert".to_string(),
        ));
    }

    // Load event. Under the send lock: a delete waits for that lock, so the row
    // cannot vanish any more once it has been read here.
    let event = sqlx::query(
        "SELECT id, uid, title, start_at, end_at, location, description, \
         all_day, event_type, status, sequence FROM events WHERE id = ?",
    )
    .bind(event_id)
    .fetch_optional(db)
    .await?
    .ok_or(AppError::EventGone)?;

    let event_uid: String = event.get("uid");
    let event_title: String = event.get("title");
    log::info!("E-Mail-Einladung vorbereiten: Termin {}", event_id);
    let event_start: String = event.get("start_at");
    let event_end: String = event.get("end_at");
    let event_location: Option<String> = event.get("location");
    let event_desc: Option<String> = event.get("description");
    let event_all_day: i64 = event.get("all_day");
    let event_type: String = event.get("event_type");
    let event_status: String = event.get("status");
    let event_seq: i64 = event.get("sequence");

    // Map DB status to ICS STATUS
    let ics_status = match event_status.to_lowercase().as_str() {
        "option" | "tentative" => "TENTATIVE",
        "negotiating" => "TENTATIVE", // Vertrag maps to TENTATIVE in ICS
        "abgesagt" | "cancelled" => "CANCELLED",
        _ => "CONFIRMED",
    };

    // INT-11 / D-17: a cancelled event gets no invitation. Checked under the
    // send lock and keyed on the ICS status, so no REQUEST carrying
    // STATUS:CANCELLED can leave; open CANCEL mails are `send_cancel_core`'s job.
    if ics_status == "CANCELLED" {
        return Err(AppError::EventCancelled);
    }

    // D-39: der Nutzer hat einen anderen Stand gesehen als die eben geladene
    // Zeile. Unter der Sendesperre und vor jedem Kontakt mit dem Mailer.
    // Ohne Erwartung (D-40) wird nicht verglichen.
    if let Some(expected) = expected_sequence.filter(|&expected| expected != event_seq) {
        log::info!(
            "E-Mail-Einladung nicht gesendet: Termin {} wurde geändert (erwartet {}, aktuell {})",
            event_id,
            expected,
            event_seq
        );
        return Ok(SendResult {
            succeeded: 0,
            failed: 0,
            errors: Vec::new(),
            skipped: 0,
            stale: true,
        });
    }

    // Load all non-Manager active event members
    let members = sqlx::query(
        "SELECT m.id, m.name, m.email, m.role \
         FROM members m \
         JOIN event_members em ON em.member_id = m.id \
         WHERE em.event_id = ? AND m.role != 'Manager' AND m.active = 1",
    )
    .bind(event_id)
    .fetch_all(db)
    .await?;

    // Also load ALL active event members for ATTENDEE list in ICS (including full list)
    let all_members = sqlx::query(
        "SELECT m.id, m.name, m.email, m.role \
         FROM members m \
         JOIN event_members em ON em.member_id = m.id \
         WHERE em.event_id = ? AND m.active = 1",
    )
    .bind(event_id)
    .fetch_all(db)
    .await?;

    // BE-ERR-02 / D-01 + INT-05 / D-05, D-06: removed-member CANCEL diff.
    // Members whose LAST sent row is a REQUEST (an open CANCEL obligation, see
    // `LAST_SENT_IS_REQUEST_SQL`) and who are no longer in event_members. They
    // must receive a METHOD:CANCEL ICS so their calendar clients drop the
    // event; a member whose CANCEL was already delivered is not selected
    // again. NOTE: deliberately NO `m.active = 1` filter — an inactive
    // ex-member still deserves the cancellation (D-01).
    // AssertSqlSafe: the only interpolated part is the constant
    // `LAST_SENT_IS_REQUEST_SQL` (no user input); `event_id` is bound.
    let sql_removed = format!(
        "SELECT DISTINCT m.id, m.name, m.email, m.role \
         FROM event_send_log l \
         JOIN members m ON m.id = l.member_id \
         WHERE l.event_id = ? \
           AND {LAST_SENT_IS_REQUEST_SQL} \
           AND NOT EXISTS (SELECT 1 FROM event_members em \
                           WHERE em.event_id = l.event_id AND em.member_id = l.member_id) \
         ORDER BY m.id"
    );
    let removed_members = sqlx::query(sqlx::AssertSqlSafe(sql_removed))
        .bind(event_id)
        .fetch_all(db)
        .await?;

    // `SqliteRow` is not `Clone`; `partition_recipients` needs an owned,
    // cloneable recipient (MAIL-06).
    let members = event_recipients(&members);
    let removed_members = event_recipients(&removed_members);

    log::info!(
        "send_invitation_inner: {} removed members will receive CANCEL, {} active members will receive REQUEST (event {})",
        removed_members.len(),
        members.len(),
        event_id
    );

    // MAIL-08: the [AKTUALISIERT] decision is made per recipient inside the
    // REQUEST loop (recipient_had_request) — an event-wide flag would prefix
    // the first invitation of a newly added member.

    // Build SMTP transport (or reuse the shared one from full_sync).
    // M12: when `shared_mailer` is Some, the caller already built + tested it ONCE,
    // so we skip the per-event handshake. When None, we build + test here.
    //
    // `owned_mailer` MUST be declared before the match so it outlives the borrow
    // returned in the `None` arm.
    let owned_mailer;
    let mailer: &dyn MailSender = match shared_mailer {
        Some(m) => m,
        None => {
            owned_mailer = build_mailer(settings)?;
            // D-02 (Phase 14): Verified — no events-table writes occur before this gate.
            // send_invitation_inner only SELECTs from events; status/sequence/updated_at
            // are owned by update_event and never mutated here. Any future addition MUST
            // stay below this line.
            // D-03: single SMTP gate. For the None path the test runs here; for the Some
            // path it already ran once in the caller (full_sync).
            // SEC-13: `SEND_LOCK` wird bei einem hängenden Server höchstens rund
            // 210 s gehalten (dieser Test 30 s, dann für zwei Mails je Prüfung
            // 30 s und Senden 60 s); danach scheitern alle übrigen Empfänger
            // sofort. Mit dem Transport aus `full_sync` entfällt dieser Test
            // (180 s). Antwortet der Server langsam oder hängt nur jede zweite
            // Mail, gilt das Limit je Mail und die Sperre hält entsprechend
            // länger.
            owned_mailer.test_connection().await.map_err(|e| {
                log::error!(
                    "SMTP-Verbindungstest fehlgeschlagen: {}",
                    crate::logging::error_text_for_log(&e.to_string())
                );
                AppError::from(e)
            })?;
            &owned_mailer
        }
    };

    // MAIL-06: partition up front (still under SEND_LOCK) so `total` only counts
    // recipients that will really be processed — skipped ones (already up to
    // date) are reported separately and never inflate/stall the progress bar.
    let (cancel_to_send, cancel_skipped, cancel_guard_failed) =
        partition_recipients(db, event_id, event_seq, "CANCEL", &removed_members, |m| {
            m.id
        })
        .await;
    let (request_to_send, request_skipped, request_guard_failed) =
        partition_recipients(db, event_id, event_seq, "REQUEST", &members, |m| m.id).await;
    let skipped = cancel_skipped + request_skipped;
    let total = cancel_to_send.len()
        + cancel_guard_failed.len()
        + request_to_send.len()
        + request_guard_failed.len();
    // D-24: from here until the last log row, closing the window has to ask.
    // Guard failures are never sent, so they do not count.
    let _send_marker = crate::send_activity::begin_if(cancel_to_send.len() + request_to_send.len());
    log::info!(
        "E-Mail-Einladung senden: Event {} an {} Empfaenger ({} bereits aktuell uebersprungen)",
        event_id,
        total,
        skipped
    );

    let mut succeeded = 0usize;
    let mut failed = 0usize;
    let mut errors: Vec<String> = Vec::new();
    let mut maybe_listed = 0usize;
    // Running progress counter: every processed recipient emits exactly one
    // send_progress, so `done` reaches `total` exactly once.
    let mut done = 0usize;

    // MAIL-04: a failing guard query fails the recipient closed (never sent,
    // never skipped) — it is part of `total` and counts as failed.
    for (member, msg) in cancel_guard_failed
        .iter()
        .chain(request_guard_failed.iter())
    {
        failed += 1;
        errors.push(format!("{}: {}", member.name, msg));
        done += 1;
        emit(&SendProgress::new(
            event_id,
            done,
            total,
            &member.name,
            false,
        ));
    }
    // D-04: Both CANCEL and REQUEST bundles aggregate into the same
    // succeeded/failed/errors counters. Final SendResult is the union.

    // Build attendee list for ICS (all active members)
    let attendees: Vec<AttendeeInfo> = all_members
        .iter()
        .map(|m| AttendeeInfo {
            email: m.get::<String, _>("email"),
            name: m.get::<String, _>("name"),
            role: m.get::<String, _>("role"),
        })
        .collect();

    // D-01..D-04: CANCEL bundle for removed members.
    // Sent BEFORE the REQUEST bundle so a removed member is informed first.
    // Shares the same SEQUENCE (event_seq) as the REQUEST bundle (D-02) and
    // the same SMTP gate (single test_connection above, D-03).
    for member in cancel_to_send.iter() {
        let member_id: i64 = member.id;
        let member_name: String = member.name.clone();
        let member_email: String = member.email.clone();
        // Duplicate guard already ran in `partition_recipients` (MAIL-04/MAIL-06).

        // MAIL-01 / Landmine L-1: the removed member is by definition NOT in
        // `all_members` (it was selected via the event_members-anti-join,
        // :1023-1035 above), so the shared `attendees` list never contains it.
        // Without this, the CANCEL ICS lists no ATTENDEE matching the
        // recipient's own address, and RFC-5546-compliant calendar clients
        // (Google/Outlook/Apple) silently discard the CANCEL. Build a
        // per-member attendee list: the shared list PLUS this removed member,
        // deduplicated by email (defensive — a removed member should never
        // already appear in `attendees`, but a dupe would still be harmless
        // to a calendar client; we dedupe to keep the ICS clean regardless).
        let mut removed_attendees: Vec<AttendeeInfo> = attendees
            .iter()
            .filter(|a| a.email != member_email)
            .map(|a| AttendeeInfo {
                email: a.email.clone(),
                name: a.name.clone(),
                role: a.role.clone(),
            })
            .collect();
        removed_attendees.push(AttendeeInfo {
            email: member_email.clone(),
            name: member_name.clone(),
            role: member.role.clone(),
        });

        // Build CANCEL ICS — same argument shape as send_event_cancel.
        let ics = build_ics(
            "CANCEL",
            &event_uid,
            event_seq,
            "CANCELLED",
            &event_title,
            event_desc.as_deref(),
            event_location.as_deref(),
            &event_start,
            &event_end,
            event_all_day == 1,
            &settings.organizer_name,
            &settings.organizer_email,
            &removed_attendees,
        )?;

        let subject = build_subject("CANCEL", &event_type, &event_title, false);
        let plain = build_plain_text(
            &event_title,
            &event_type,
            "abgesagt",
            &event_start,
            &event_end,
            event_location.as_deref(),
            event_desc.as_deref(),
            &settings.organizer_name,
            &settings.organizer_email,
            "CANCEL",
            None, // No reason: removed-member-CANCEL is implicit (member dropped from event).
        );
        let html = build_html_email(
            &settings.band_name,
            &event_title,
            &event_type,
            "abgesagt",
            &event_start,
            &event_end,
            event_location.as_deref(),
            event_desc.as_deref(),
            &settings.organizer_name,
            &settings.organizer_email,
            "CANCEL",
            None,
            None,
        );

        let send_result = match build_mime_email(
            &settings.organizer_email,
            &settings.organizer_name,
            &member_email,
            &member_name,
            &subject,
            &plain,
            &html,
            &ics,
            "CANCEL",
        ) {
            Ok(email) => mailer.send_tracked(email).await,
            Err(e) => Err(SendFailure {
                message: e.to_string(),
                maybe_delivered: false,
            }),
        };

        let (log_status, log_error) = match &send_result {
            Ok(_) => {
                log::info!(
                    "Removed-member CANCEL erfolgreich gesendet an Mitglied {} (Termin {})",
                    member_id,
                    event_id
                );
                ("sent", None)
            }
            Err(SendFailure { message: e, .. }) => {
                log::error!(
                    "Removed-member CANCEL Fehler fuer Mitglied {} (Termin {}): {}",
                    member_id,
                    event_id,
                    crate::logging::error_text_for_log(e)
                );
                ("failed", Some(e.clone()))
            }
        };

        let log_result = insert_send_log(
            db,
            event_id,
            member_id,
            event_seq,
            "CANCEL",
            log_status,
            log_error.as_deref(),
            maybe_delivered(&send_result),
        )
        .await;

        match (&send_result, &log_result) {
            (Ok(_), Ok(_)) => succeeded += 1,
            (Ok(_), Err(log_err)) => {
                // Mail went out but the durable record could not be persisted.
                // Counting this as success would let the next sync re-send (K-7),
                // so surface it as a failure with an explicit warning.
                log::error!(
                    "Send-Log INSERT (CANCEL removed-member) fehlgeschlagen fuer member_id={} (Mail war erfolgreich): {}",
                    member_id,
                    log_err
                );
                failed += 1;
                errors.push(format!(
                    "{}: Mail gesendet, aber Versand-Protokoll konnte nicht gespeichert werden ({}). Bei erneutem Senden droht eine Doppel-Mail.",
                    member_name, log_err
                ));
            }
            (Err(e), log_result) => {
                failed += 1;
                list_send_error(&mut errors, &mut maybe_listed, &member_name, e);
                if let Err(log_err) = log_result {
                    errors.push(unlogged_failure(&member_name, member_id, event_id, log_err));
                }
            }
        }

        done += 1;
        emit(&SendProgress::new(
            event_id,
            done,
            total,
            &member_name,
            log_status == "sent",
        ));
    }

    for member in request_to_send.iter() {
        let member_id: i64 = member.id;
        let member_name: String = member.name.clone();
        let member_email: String = member.email.clone();
        // Duplicate guard already ran in `partition_recipients` (MAIL-04/MAIL-06).

        // Build ICS for this send
        let ics = build_ics(
            "REQUEST",
            &event_uid,
            event_seq,
            ics_status,
            &event_title,
            event_desc.as_deref(),
            event_location.as_deref(),
            &event_start,
            &event_end,
            event_all_day == 1,
            &settings.organizer_name,
            &settings.organizer_email,
            &attendees,
        )?;

        // MAIL-08: per-recipient update decision, evaluated under the send lock.
        // Only a previously *sent* REQUEST to this very member makes it an update.
        let is_update = match recipient_had_request(db, event_id, member_id).await {
            Ok(v) => v,
            Err(e) => {
                let msg = format!("Versandstatus konnte nicht geprüft werden: {e}");
                log::error!(
                    "Update-Pruefung (REQUEST) fehlgeschlagen fuer member_id={}: {}",
                    member_id,
                    msg
                );
                failed += 1;
                errors.push(format!("{}: {}", member_name, msg));
                done += 1;
                emit(&SendProgress::new(
                    event_id,
                    done,
                    total,
                    &member_name,
                    false,
                ));
                continue;
            }
        };

        let subject = build_subject("REQUEST", &event_type, &event_title, is_update);
        let plain = build_plain_text(
            &event_title,
            &event_type,
            &event_status,
            &event_start,
            &event_end,
            event_location.as_deref(),
            event_desc.as_deref(),
            &settings.organizer_name,
            &settings.organizer_email,
            "REQUEST",
            None,
        );
        let html = build_html_email(
            &settings.band_name,
            &event_title,
            &event_type,
            &event_status,
            &event_start,
            &event_end,
            event_location.as_deref(),
            event_desc.as_deref(),
            &settings.organizer_name,
            &settings.organizer_email,
            "REQUEST",
            None,
            None,
        );

        let send_result = match build_mime_email(
            &settings.organizer_email,
            &settings.organizer_name,
            &member_email,
            &member_name,
            &subject,
            &plain,
            &html,
            &ics,
            "REQUEST",
        ) {
            Ok(email) => mailer.send_tracked(email).await,
            Err(e) => Err(SendFailure {
                message: e.to_string(),
                maybe_delivered: false,
            }),
        };

        let (log_status, log_error) = match &send_result {
            Ok(_) => {
                log::info!(
                    "E-Mail erfolgreich gesendet an Mitglied {} (Termin {})",
                    member_id,
                    event_id
                );
                ("sent", None)
            }
            Err(SendFailure { message: e, .. }) => {
                log::error!(
                    "E-Mail-Fehler fuer Mitglied {} (Termin {}): {}",
                    member_id,
                    event_id,
                    crate::logging::error_text_for_log(e)
                );
                ("failed", Some(e.clone()))
            }
        };

        // Send log INSERT: single statement, inherently atomic in SQLite.
        // Intentionally NOT wrapped in a multi-statement transaction because
        // the SMTP send above is an irreversible external side effect (INTG-04).
        let log_result = insert_send_log(
            db,
            event_id,
            member_id,
            event_seq,
            "REQUEST",
            log_status,
            log_error.as_deref(),
            maybe_delivered(&send_result),
        )
        .await;

        // Update counters
        match (&send_result, &log_result) {
            (Ok(_), Ok(_)) => succeeded += 1,
            (Ok(_), Err(log_err)) => {
                // Mail went out but the durable record could not be persisted.
                // Counting this as success would let the next sync re-send (K-7),
                // so surface it as a failure with an explicit warning.
                log::error!(
                    "Send-Log INSERT fehlgeschlagen fuer member_id={} (Mail war erfolgreich): {}",
                    member_id,
                    log_err
                );
                failed += 1;
                errors.push(format!(
                    "{}: Mail gesendet, aber Versand-Protokoll konnte nicht gespeichert werden ({}). Bei erneutem Senden droht eine Doppel-Mail.",
                    member_name, log_err
                ));
            }
            (Err(e), log_result) => {
                failed += 1;
                list_send_error(&mut errors, &mut maybe_listed, &member_name, e);
                if let Err(log_err) = log_result {
                    errors.push(unlogged_failure(&member_name, member_id, event_id, log_err));
                }
            }
        }

        // Emit progress event
        done += 1;
        emit(&SendProgress::new(
            event_id,
            done,
            total,
            &member_name,
            log_status == "sent",
        ));
    }

    log::info!(
        "E-Mail-Einladung abgeschlossen: {} erfolgreich, {} fehlgeschlagen",
        succeeded,
        failed
    );

    Ok(SendResult {
        succeeded,
        failed,
        errors,
        skipped,
        stale: false,
    })
}

/// A CANCEL recipient in the expanded (REQUEST-send-log-driven) recipient
/// circle. Deliberately owns its data (rather than borrowing a `SqliteRow`)
/// so it can be returned from `expanded_cancel_recipients_and_attendees`
/// without tying its lifetime to the query, and so it can be constructed
/// and asserted on directly in DB-only regression tests.
#[derive(Clone)]
struct CancelRecipient {
    id: i64,
    name: String,
    email: String,
}

/// MAIL-02 + MAIL-02-Zusatzfix (Landmine L-1): builds the expanded CANCEL
/// recipient set (REQUEST-send-log-driven, includes inactive/removed
/// members) together with an ATTENDEE list for the CANCEL ICS that covers
/// the SAME expanded circle — union of active `event_members` and the
/// expanded recipient set, deduplicated by email. Every CANCEL recipient
/// therefore also appears as ATTENDEE in the ICS they receive (RFC 5546).
///
/// Extracted as a standalone DB-only helper (no SMTP dependency) so this
/// recipient/attendee consistency can be regression-tested directly, without
/// a live SMTP connection — see
/// `mail02_cancel_reaches_removed_and_inactive_members_with_attendee_match`.
async fn expanded_cancel_recipients_and_attendees(
    db: &sqlx::SqlitePool,
    event_id: i64,
) -> Result<(Vec<CancelRecipient>, Vec<crate::ics::AttendeeInfo>)> {
    use crate::ics::AttendeeInfo;
    use sqlx::Row;

    // MAIL-02 / D-22: the REQUEST send-log is the sole source of truth for who must
    // receive a CANCEL — deliberately NO `event_members` JOIN and NO
    // `m.active = 1` filter. A member who was later deactivated or removed
    // from event_members still received the original invite and must be
    // told it is off, otherwise their calendar keeps a stale entry (D-01
    // analog for MAIL-01, applied to the cancel path).
    let members = sqlx::query(concat!(
        "SELECT DISTINCT m.id, m.name, m.email, m.role \
         FROM members m \
         JOIN event_send_log esl ON esl.member_id = m.id \
         WHERE esl.event_id = ? AND m.role != 'Manager' \
           AND esl.method = 'REQUEST' AND ",
        reached_recipient_sql!("esl")
    ))
    .bind(event_id)
    .fetch_all(db)
    .await?;

    // All active members for ATTENDEE list in ICS
    let all_members = sqlx::query(
        "SELECT m.id, m.name, m.email, m.role \
         FROM members m \
         JOIN event_members em ON em.member_id = m.id \
         WHERE em.event_id = ? AND m.active = 1",
    )
    .bind(event_id)
    .fetch_all(db)
    .await?;

    // `attendees` must cover the SAME expanded recipient circle as `members`
    // above (REQUEST-log-driven, inactive/removed members included) —
    // otherwise a newly-reached inactive/removed CANCEL recipient is not
    // listed as ATTENDEE in the ICS they receive, and RFC-5546-compliant
    // calendar clients silently discard the CANCEL (identical failure mode
    // to MAIL-01). Union `all_members` (active event_members) with
    // `members` (the expanded CANCEL recipient set), deduplicated by email.
    let mut attendees: Vec<AttendeeInfo> = all_members
        .iter()
        .map(|m| AttendeeInfo {
            email: m.get::<String, _>("email"),
            name: m.get::<String, _>("name"),
            role: m.get::<String, _>("role"),
        })
        .collect();
    for m in members.iter() {
        let email: String = m.get("email");
        if !attendees.iter().any(|a| a.email == email) {
            attendees.push(AttendeeInfo {
                email,
                name: m.get("name"),
                role: m.get("role"),
            });
        }
    }

    let recipients: Vec<CancelRecipient> = members
        .iter()
        .map(|m| CancelRecipient {
            id: m.get("id"),
            name: m.get("name"),
            email: m.get("email"),
        })
        .collect();

    Ok((recipients, attendees))
}

/// MAIL-03 / Landmine L-2: idempotent CANCELLED status-flip + sequence bump.
/// `AND status != 'CANCELLED'` makes a retry against an already-CANCELLED
/// event a no-op UPDATE (0 rows affected), so `sequence` is not bumped a
/// second time. This guard is NOT meant to stop legitimate resend attempts
/// to members whose CANCEL previously failed — that is the per-member
/// duplicate guard in `send_cancel_inner` (INT-05: the last sent row of the
/// member is already a CANCEL; failed CANCELs stay owed), which is untouched
/// by this function.
///
/// Extracted as a standalone helper so this guard can be regression-tested
/// directly, without a live SMTP connection — see
/// `mail03_retry_on_cancelled_event_does_not_rebump_sequence`.
///
/// Runs on the given connection (so a caller can keep it inside an open
/// transaction) and reports whether a row was actually changed.
async fn apply_cancel_status_flip(
    conn: &mut sqlx::SqliteConnection,
    event_id: i64,
) -> Result<bool> {
    let result = sqlx::query(
        "UPDATE events SET status = 'CANCELLED', sequence = sequence + 1, \
         updated_at = datetime('now') WHERE id = ? AND status != 'CANCELLED'",
    )
    .bind(event_id)
    .execute(conn)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// D-09: mirror of every input check `build_ics` can reject, so a cancel that
/// cannot build its ICS is refused BEFORE the irreversible status flip.
/// `build_ics` only fails on all-day values (`date_prefix` of start and end —
/// the end-date `NaiveDate` parse after it re-parses the very same, already
/// validated prefix); timed events go through the infallible `to_berlin_local`.
/// Parity with `build_ics` is pinned by `d09_preflight_matches_build_ics`.
pub(crate) fn validate_cancel_ics_inputs(
    start_at: &str,
    end_at: &str,
    all_day: bool,
) -> Result<()> {
    if !all_day {
        return Ok(());
    }
    crate::dateutil::date_prefix(start_at)
        .map_err(|e| AppError::Other(format!("Der Termin hat ein ungültiges Start-Datum: {e}")))?;
    crate::dateutil::date_prefix(end_at)
        .map_err(|e| AppError::Other(format!("Der Termin hat ein ungültiges End-Datum: {e}")))?;
    Ok(())
}

/// D-09 preflight + flip: validates everything `build_ics` needs from the event
/// and only then calls `apply_cancel_status_flip`. A corrupt event returns `Err`
/// and stays untouched (status AND sequence) — "Der Termin wurde nicht
/// abgesagt." stays true for build_ics-class failures. CANCELLED is final, so
/// the status must never flip for a cancel that cannot proceed. Post-flip
/// per-recipient SMTP failures are unchanged (event stays CANCELLED).
///
/// Connection variant: runs on the caller's connection so that
/// `update_event_status_inner` can keep preflight and flip inside its open
/// transaction (D-12). Returns `Ok(true)` if the event was flipped now.
///
/// The preflight protects only the change TO CANCELLED: an already cancelled
/// event is a no-op (`Ok(false)`, sequence untouched) regardless of its dates,
/// checked BEFORE the preflight. This keeps the remote sites idempotent for
/// cancelled events (H-1), which so far relied on the status condition in the
/// UPDATE of `apply_cancel_status_flip` (still kept there as a second guard).
pub(crate) async fn validate_and_flip_cancel_conn(
    conn: &mut sqlx::SqliteConnection,
    event_id: i64,
) -> Result<bool> {
    let (status, start_at, end_at, all_day): (String, String, String, i64) =
        sqlx::query_as("SELECT status, start_at, end_at, all_day FROM events WHERE id = ?")
            .bind(event_id)
            .fetch_one(&mut *conn)
            .await?;
    if status == "CANCELLED" {
        return Ok(false);
    }
    validate_cancel_ics_inputs(&start_at, &end_at, all_day == 1)?;
    apply_cancel_status_flip(conn, event_id).await
}

/// Pool variant of [`validate_and_flip_cancel_conn`]: acquires one connection
/// and delegates. NEVER call this while a transaction is open on the same pool
/// (it would wait for a second connection — a hang with a one-connection pool,
/// and outside the transaction in production); use the `_conn` variant there.
pub(crate) async fn validate_and_flip_cancel(db: &sqlx::SqlitePool, event_id: i64) -> Result<bool> {
    let mut conn = db.acquire().await?;
    validate_and_flip_cancel_conn(&mut conn, event_id).await
}

/// Send cancellation emails (METHOD:CANCEL) to all non-Manager active event members.
///
/// Also updates the event status to 'CANCELLED' and increments SEQUENCE before sending.
/// Sends METHOD:CANCEL ICS with red HTML template variant.
///
/// Thin wrapper around `send_cancel_inner` with `mutate_status_and_seq = true`,
/// because this Tauri command is invoked by the CancelDialog and is responsible
/// for the status flip.
#[tauri::command]
pub async fn send_event_cancel(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    event_id: i64,
    cancel_reason: Option<String>,
) -> Result<SendResult> {
    send_cancel_inner(&state.db, &app, event_id, cancel_reason, true, None, None).await
}

/// Inner implementation of send_event_cancel, callable without Tauri State wrapper.
///
/// Used by both the Tauri command (`send_event_cancel`) and `full_sync`.
///
/// `mutate_status_and_seq`:
/// - `true`  -> sets event status to CANCELLED and bumps sequence (used by the
///   CancelDialog flow where the event has not yet been flipped).
/// - `false` -> assumes the caller already flipped status to CANCELLED and bumped
///   the sequence (used by `full_sync` after `update_event` has
///   already done both). The function still loads the (current)
///   sequence from the DB so the ICS carries the right value.
pub(crate) async fn send_cancel_inner(
    db: &sqlx::SqlitePool,
    app: &tauri::AppHandle,
    event_id: i64,
    cancel_reason: Option<String>,
    mutate_status_and_seq: bool,
    shared_mailer: Option<&TimedMailer>,
    shared_settings: Option<&crate::commands::settings::Settings>,
) -> Result<SendResult> {
    use tauri::Emitter;

    // Thin AppHandle wrapper: all logic (incl. the send lock and the D-09
    // preflight) lives in `send_cancel_core`, which tests drive without an
    // AppHandle. The closure only forwards progress to the webview.
    let emit = |p: &SendProgress| {
        let _ = app.emit("send_progress", p.clone());
    };
    send_cancel_core(
        db,
        &emit,
        event_id,
        cancel_reason,
        mutate_status_and_seq,
        shared_mailer.map(|m| m as &dyn MailSender),
        shared_settings,
    )
    .await
}

/// Body of `send_cancel_inner`, decoupled from `tauri::AppHandle` via `emit` so
/// the real cancel path (preflight, flip, partition, send loop) is testable.
/// The send lock is the FIRST statement (MAIL-04) — keep it that way, the test
/// `mail04_entry_points_take_lock_before_guard_and_send` enforces the order.
pub(crate) async fn send_cancel_core(
    db: &sqlx::SqlitePool,
    emit: &(dyn Fn(&SendProgress) + Send + Sync),
    event_id: i64,
    cancel_reason: Option<String>,
    mutate_status_and_seq: bool,
    shared_mailer: Option<&dyn MailSender>,
    shared_settings: Option<&crate::commands::settings::Settings>,
) -> Result<SendResult> {
    use crate::commands::settings::get_settings_inner;
    use crate::ics::build_ics;
    use sqlx::Row;

    // MAIL-04: serialize guard check + SMTP send + send-log insert process-wide.
    let _send_guard = acquire_send_lock().await;

    log::info!(
        "Absage-E-Mail senden (inner): Event {} (mutate_status_and_seq={})",
        event_id,
        mutate_status_and_seq
    );

    // L10: optional shared Settings — see send_invitation_inner for rationale.
    let owned_settings;
    let settings: &crate::commands::settings::Settings = match shared_settings {
        Some(s) => s,
        None => {
            owned_settings = get_settings_inner(db).await?;
            &owned_settings
        }
    };

    if settings.smtp_host.trim().is_empty() {
        return Err(AppError::Other(
            "SMTP-Host ist nicht konfiguriert".to_string(),
        ));
    }

    // Load the event metadata. Sequence is read AFTER any potential UPDATE below.
    let event = sqlx::query(
        "SELECT id, uid, title, start_at, end_at, location, description, \
         all_day, event_type, status, sequence FROM events WHERE id = ?",
    )
    .bind(event_id)
    .fetch_one(db)
    .await?;

    let event_uid: String = event.get("uid");
    let event_title: String = event.get("title");
    let event_start: String = event.get("start_at");
    let event_end: String = event.get("end_at");
    let event_location: Option<String> = event.get("location");
    let event_desc: Option<String> = event.get("description");
    let event_all_day: i64 = event.get("all_day");
    let event_type: String = event.get("event_type");

    // MAIL-02 + Landmine L-1: expanded recipient set (REQUEST-send-log
    // driven, inactive/removed members included) and a matching ATTENDEE
    // list for the ICS (union with active event_members, deduped by email).
    // Extracted into `expanded_cancel_recipients_and_attendees` so the
    // recipient/attendee RFC-5546 consistency can be regression-tested
    // directly (DB-only, no SMTP dependency).
    let (members, attendees) = expanded_cancel_recipients_and_attendees(db, event_id).await?;

    let total_event_members: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM event_members em \
         JOIN members m ON m.id = em.member_id \
         WHERE em.event_id = ? AND m.role != 'Manager' AND m.active = 1",
    )
    .bind(event_id)
    .fetch_one(db)
    .await?;

    log::info!(
        "Cancel mail (inner): {} of {} event members previously received REQUEST",
        members.len(),
        total_event_members
    );

    // Build SMTP transport (or reuse the shared one from full_sync) — M12.
    // `owned_mailer` MUST be declared before the match so it outlives the borrow.
    let owned_mailer;
    let mailer: &dyn MailSender = match shared_mailer {
        Some(m) => m,
        None => {
            owned_mailer = build_mailer(settings)?;
            // SMTP gate before any DB mutation, mirroring the public command's contract.
            // (Some path: gate already ran once in full_sync.)
            // SEC-13: Obergrenze für `SEND_LOCK` wie in `send_invitation_core`.
            owned_mailer.test_connection().await.map_err(|e| {
                log::error!(
                    "SMTP-Verbindungstest fehlgeschlagen: {}",
                    crate::logging::error_text_for_log(&e.to_string())
                );
                AppError::from(e)
            })?;
            &owned_mailer
        }
    };

    if mutate_status_and_seq {
        // Public command path: flip status + bump sequence after SMTP gate.
        // MAIL-03 / L-2: idempotent against retries (extracted, see
        // `apply_cancel_status_flip`). NOT meant to stop legitimate resend
        // attempts to members whose CANCEL previously failed — that is the
        // per-member duplicate guard below (INT-05 / D-18: last sent row of
        // the member is already a CANCEL -> skipped, a removed member who
        // already got theirs is not told twice), which is untouched.
        // D-09: validate everything build_ics needs BEFORE the irreversible
        // flip, so a corrupt event stays unchanged ("nicht abgesagt").
        validate_and_flip_cancel(db, event_id).await?;
    }

    // Reload the (now incremented, or already-bumped) sequence for ICS generation.
    let event_seq: i64 = sqlx::query_scalar::<_, i64>("SELECT sequence FROM events WHERE id = ?")
        .bind(event_id)
        .fetch_one(db)
        .await?;

    // MAIL-06: partition up front (under SEND_LOCK) — `total` excludes skipped
    // recipients, guard errors count as failed and are part of `total`.
    let (to_send, skipped, guard_failed) =
        partition_recipients(db, event_id, event_seq, "CANCEL", &members, |m| m.id).await;
    let total = to_send.len() + guard_failed.len();
    // D-24: see `send_invitation_core`. `total` would also count guard failures.
    let _send_marker = crate::send_activity::begin_if(to_send.len());
    let mut succeeded = 0usize;
    let mut failed = 0usize;
    let mut errors: Vec<String> = Vec::new();
    let mut maybe_listed = 0usize;
    let mut done = 0usize;

    let reason_str = cancel_reason.as_deref();

    // MAIL-04: guard query failed -> failed closed (never sent, never skipped).
    for (member, msg) in guard_failed.iter() {
        failed += 1;
        errors.push(format!("{}: {}", member.name, msg));
        done += 1;
        emit(&SendProgress::new(
            event_id,
            done,
            total,
            &member.name,
            false,
        ));
    }

    for member in to_send.iter() {
        let member_id: i64 = member.id;
        let member_name: String = member.name.clone();
        let member_email: String = member.email.clone();
        // Duplicate guard already ran in `partition_recipients` (MAIL-04/MAIL-06).

        let ics = build_ics(
            "CANCEL",
            &event_uid,
            event_seq,
            "CANCELLED",
            &event_title,
            event_desc.as_deref(),
            event_location.as_deref(),
            &event_start,
            &event_end,
            event_all_day == 1,
            &settings.organizer_name,
            &settings.organizer_email,
            &attendees,
        )?;

        let subject = build_subject("CANCEL", &event_type, &event_title, false);
        let plain = build_plain_text(
            &event_title,
            &event_type,
            "abgesagt",
            &event_start,
            &event_end,
            event_location.as_deref(),
            event_desc.as_deref(),
            &settings.organizer_name,
            &settings.organizer_email,
            "CANCEL",
            reason_str,
        );
        let html = build_html_email(
            &settings.band_name,
            &event_title,
            &event_type,
            "abgesagt",
            &event_start,
            &event_end,
            event_location.as_deref(),
            event_desc.as_deref(),
            &settings.organizer_name,
            &settings.organizer_email,
            "CANCEL",
            reason_str,
            None,
        );

        let send_result = match build_mime_email(
            &settings.organizer_email,
            &settings.organizer_name,
            &member_email,
            &member_name,
            &subject,
            &plain,
            &html,
            &ics,
            "CANCEL",
        ) {
            Ok(email) => mailer.send_tracked(email).await,
            Err(e) => Err(SendFailure {
                message: e.to_string(),
                maybe_delivered: false,
            }),
        };

        let (log_status, log_error) = match &send_result {
            Ok(_) => {
                log::info!(
                    "Absage-E-Mail erfolgreich gesendet an Mitglied {} (Termin {})",
                    member_id,
                    event_id
                );
                ("sent", None)
            }
            Err(SendFailure { message: e, .. }) => {
                log::error!(
                    "Absage-E-Mail-Fehler fuer Mitglied {} (Termin {}): {}",
                    member_id,
                    event_id,
                    crate::logging::error_text_for_log(e)
                );
                ("failed", Some(e.clone()))
            }
        };

        let log_result = insert_send_log(
            db,
            event_id,
            member_id,
            event_seq,
            "CANCEL",
            log_status,
            log_error.as_deref(),
            maybe_delivered(&send_result),
        )
        .await;

        match (&send_result, &log_result) {
            (Ok(_), Ok(_)) => succeeded += 1,
            (Ok(_), Err(log_err)) => {
                // Mail went out but the durable record could not be persisted.
                // Counting this as success would let the next sync re-send (K-7),
                // so surface it as a failure with an explicit warning.
                log::error!(
                    "Send-Log INSERT (CANCEL) fehlgeschlagen fuer member_id={} (Mail war erfolgreich): {}",
                    member_id,
                    log_err
                );
                failed += 1;
                errors.push(format!(
                    "{}: Mail gesendet, aber Versand-Protokoll konnte nicht gespeichert werden ({}). Bei erneutem Senden droht eine Doppel-Mail.",
                    member_name, log_err
                ));
            }
            (Err(e), log_result) => {
                failed += 1;
                list_send_error(&mut errors, &mut maybe_listed, &member_name, e);
                if let Err(log_err) = log_result {
                    errors.push(unlogged_failure(&member_name, member_id, event_id, log_err));
                }
            }
        }

        done += 1;
        emit(&SendProgress::new(
            event_id,
            done,
            total,
            &member_name,
            log_status == "sent",
        ));
    }

    Ok(SendResult {
        succeeded,
        failed,
        errors,
        skipped,
        stale: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- H-6: SMTP encryption must never silently fall back to plaintext ---

    /// Build a Settings with the given smtp_encryption; all other fields default.
    fn settings_with_encryption(enc: &str) -> crate::commands::settings::Settings {
        crate::commands::settings::Settings {
            id: 1,
            theme: "light".to_string(),
            timezone: "Europe/Berlin".to_string(),
            organizer_name: String::new(),
            organizer_email: String::new(),
            smtp_host: "smtp.example.com".to_string(),
            smtp_port: 587,
            smtp_user: "user".to_string(),
            smtp_password: "pw".to_string(),
            smtp_encryption: enc.to_string(),
            smtp_last_test_at: None,
            smtp_last_test_ok: 0,
            sidebar_collapsed: 0,
            band_name: String::new(),
            caldav_url: String::new(),
            caldav_username: String::new(),
            caldav_password: String::new(),
            caldav_calendar_path: String::new(),
            caldav_calendar_name: String::new(),
            caldav_server_url: String::new(),
            caldav_principal_path: String::new(),
            caldav_last_test_at: None,
            caldav_last_test_ok: 0,
            caldav_connected: 0,
            caldav_blocker_calendar_path: String::new(),
            caldav_blocker_calendar_name: String::new(),
            band_logo: String::new(),
            enabled_event_types: String::new(),
            auto_send_mail_on_sync: 0,
        }
    }

    #[test]
    fn build_mailer_rejects_unknown_encryption() {
        // H-6: legacy/typo/imported values must NOT silently produce a plaintext
        // transport — they must error BEFORE any transport is built.
        // (We can't assert the SSL/STARTTLS/NONE success path here: lettre's
        // transport `.build()` needs the process crypto provider / tokio runtime
        // that the app installs at startup but the unit-test harness does not —
        // building one aborts the test process. The success path is covered by
        // the live SMTP-test command instead.)
        for bad in ["ssl", "None", "", "tls", "garbage"] {
            let r = build_mailer(&settings_with_encryption(bad));
            assert!(
                r.is_err(),
                "encryption {:?} must be rejected, not silent plaintext",
                bad
            );
        }
    }

    // --- WR-07: build_mailer wertet den Passwort-Tri-State aus ---

    #[test]
    fn build_mailer_rejects_unset_password() {
        // Leeres gespeichertes Passwort -- der Fehler faellt VOR dem
        // Transportbau, deshalb ist der Test wie
        // build_mailer_rejects_unknown_encryption ohne Crypto-Provider/
        // Tokio-Runtime lauffaehig.
        let mut settings = settings_with_encryption("SSL");
        settings.smtp_password = String::new();

        let r = build_mailer(&settings);
        let err = r.expect_err("empty stored password must be rejected");
        assert!(
            err.to_string().contains("SMTP-Passwort ist erforderlich"),
            "unexpected error text: {}",
            err
        );
    }

    #[test]
    fn build_mailer_unreadable_password_wording_matches_settings() {
        // Nicht dekodierbarer Ciphertext -- Base64-Decode schlaegt fehl, also
        // PasswordState::Unreadable, ohne DPAPI-Aufruf.
        let mut settings = settings_with_encryption("SSL");
        settings.smtp_password = "enc:v1:!!!".to_string();

        let r = build_mailer(&settings);
        let err = r.expect_err("unreadable stored password must be rejected");

        // Gegen die zweite Funktion vergleichen, nicht gegen ein dupliziertes
        // String-Literal, damit ein spaeteres Auseinanderdriften auffliegt.
        let expected = crate::commands::settings::smtp_password_for_send("enc:v1:!!!")
            .expect_err("smtp_password_for_send must also reject an undecodable ciphertext");
        assert_eq!(err.to_string(), expected.to_string());
    }

    // --- K-4: SMTP header injection guard ---

    #[test]
    fn test_build_mime_email_strips_subject_header_injection() {
        let email = build_mime_email(
            "organizer@example.com",
            "Veranstalter",
            "member@example.com",
            "Mitglied",
            "Probe\r\nBcc: attacker@example.com",
            "plain",
            "<p>html</p>",
            "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n",
            "REQUEST",
        )
        .expect("email builds with sanitized subject");

        let formatted = String::from_utf8(email.formatted()).expect("utf8");
        // No injected standalone Bcc header line may survive.
        assert!(
            !formatted.contains("\r\nBcc:"),
            "CRLF in subject must not inject a header line"
        );
    }

    #[test]
    fn test_build_mime_email_strips_display_name_crlf() {
        // A CRLF in the display name is stripped before it reaches the header.
        // (A colon-bearing name is no longer rejected: build_mailbox attaches
        // the name with Mailbox::new and lettre encodes it, see INT-06.)
        let email = build_mime_email(
            "organizer@example.com",
            "Anna\r\nReally",
            "member@example.com",
            "Mitglied",
            "Betreff",
            "plain",
            "<p>html</p>",
            "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n",
            "REQUEST",
        )
        .expect("email builds with sanitized from-name");

        let formatted = String::from_utf8(email.formatted()).expect("utf8");
        assert!(
            !formatted.contains("Anna\r\nReally"),
            "CRLF in display name must be stripped before it reaches the header"
        );
    }

    // --- format_german_datetime ---

    #[test]
    fn test_format_german_datetime_with_millis() {
        let result = format_german_datetime("2026-03-15T18:00:00.000Z");
        assert_eq!(result, "Sonntag, 15. M\u{00e4}rz 2026, 18:00 Uhr");
    }

    #[test]
    fn test_format_german_datetime_without_millis() {
        let result = format_german_datetime("2026-02-28T01:00:00Z");
        assert_eq!(result, "Samstag, 28. Februar 2026, 01:00 Uhr");
    }

    #[test]
    fn test_format_german_datetime_midnight() {
        let result = format_german_datetime("2026-01-01T00:00:00.000Z");
        assert_eq!(result, "Donnerstag, 1. Januar 2026, 00:00 Uhr");
    }

    #[test]
    fn test_format_german_datetime_december() {
        let result = format_german_datetime("2026-12-25T20:30:00.000Z");
        assert_eq!(result, "Freitag, 25. Dezember 2026, 20:30 Uhr");
    }

    /// M-4: an unparseable datetime must NOT format as "1. Januar 2000" — it
    /// returns a clear sentinel (and logs an error) instead of a plausible
    /// wrong date.
    #[test]
    fn test_format_german_datetime_invalid_returns_sentinel() {
        let result = format_german_datetime("not-a-date");
        assert_eq!(result, "Datum ungültig");
        assert!(
            !result.contains("2000"),
            "must not fall back to the misleading year 2000"
        );
    }

    // --- build_subject ---

    #[test]
    fn test_build_subject_first_send_gig() {
        assert_eq!(
            build_subject("REQUEST", "Gig", "Auftritt im Jazzkeller", false),
            "[Gig] Auftritt im Jazzkeller"
        );
    }

    #[test]
    fn test_build_subject_first_send_probe() {
        assert_eq!(
            build_subject("REQUEST", "Probe", "Bandprobe", false),
            "[Probe] Bandprobe"
        );
    }

    #[test]
    fn test_build_subject_update() {
        assert_eq!(
            build_subject("REQUEST", "Probe", "Bandprobe", true),
            "[AKTUALISIERT] [Probe] Bandprobe"
        );
    }

    #[test]
    fn test_build_subject_cancel() {
        assert_eq!(
            build_subject("CANCEL", "Gig", "Auftritt im Jazzkeller", false),
            "[ABGESAGT] [Gig] Auftritt im Jazzkeller"
        );
    }

    #[test]
    fn test_build_subject_cancel_ignores_is_update() {
        // CANCEL takes precedence over is_update
        assert_eq!(
            build_subject("CANCEL", "Meeting", "Besprechung", true),
            "[ABGESAGT] [Meeting] Besprechung"
        );
    }

    #[test]
    fn test_build_subject_unknown_type() {
        assert_eq!(
            build_subject("REQUEST", "UnknownType", "Test", false),
            "[Sonstiges] Test"
        );
    }

    // --- html_escape ---

    #[test]
    fn test_html_escape_angle_brackets() {
        assert_eq!(
            html_escape("<script>alert('xss')</script>"),
            "&lt;script&gt;alert('xss')&lt;/script&gt;"
        );
    }

    #[test]
    fn test_html_escape_ampersand() {
        assert_eq!(html_escape("a&b"), "a&amp;b");
    }

    #[test]
    fn test_html_escape_quotes() {
        assert_eq!(html_escape("\"quoted\""), "&quot;quoted&quot;");
    }

    #[test]
    fn test_html_escape_no_special_chars() {
        assert_eq!(html_escape("plain text"), "plain text");
    }

    // --- nl2br ---

    #[test]
    fn test_nl2br_single_newline() {
        assert_eq!(nl2br("line1\nline2"), "line1<br>line2");
    }

    #[test]
    fn test_nl2br_multiple_newlines() {
        assert_eq!(nl2br("a\nb\nc"), "a<br>b<br>c");
    }

    #[test]
    fn test_nl2br_no_newlines() {
        assert_eq!(nl2br("no breaks"), "no breaks");
    }

    // --- build_plain_text ---

    #[test]
    fn test_build_plain_text_request() {
        let result = build_plain_text(
            "Bandprobe",
            "Probe",
            "TENTATIVE",
            "2026-03-15T19:00:00.000Z",
            "2026-03-15T21:00:00.000Z",
            Some("Proberaum"),
            Some("Bitte Noten mitbringen"),
            "Max Mustermann",
            "max@band.de",
            "REQUEST",
            None,
        );
        assert!(result.contains("Einladung: Bandprobe"));
        assert!(result.contains("Sonntag, 15. M\u{00e4}rz 2026, 19:00 Uhr"));
        assert!(result.contains("Wo: Proberaum"));
        assert!(result.contains("Beschreibung: Bitte Noten mitbringen"));
        assert!(!result.contains("ABGESAGT"));
    }

    #[test]
    fn test_build_plain_text_cancel() {
        let result = build_plain_text(
            "Bandprobe",
            "Probe",
            "CANCELLED",
            "2026-03-15T19:00:00.000Z",
            "2026-03-15T21:00:00.000Z",
            None,
            None,
            "Max",
            "max@band.de",
            "CANCEL",
            Some("Krankheit"),
        );
        assert!(result.contains("ABGESAGT"));
        assert!(result.contains("Absagegrund: Krankheit"));
    }

    #[test]
    fn test_build_plain_text_no_location_no_description() {
        let result = build_plain_text(
            "Test",
            "Probe",
            "TENTATIVE",
            "2026-03-15T19:00:00.000Z",
            "2026-03-15T21:00:00.000Z",
            None,
            None,
            "Max",
            "max@band.de",
            "REQUEST",
            None,
        );
        assert!(!result.contains("Wo:"));
        assert!(!result.contains("Beschreibung:"));
    }

    // ----- DB-backed regression tests for the MAIL-01/02/03 cluster fix -----
    //
    // These exercise `apply_cancel_status_flip` and
    // `expanded_cancel_recipients_and_attendees` directly (DB-only, no SMTP)
    // instead of `send_cancel_inner` as a whole — a full call requires a live
    // SMTP handshake (`build_mailer` + `test_connection`), which is
    // impractical in a unit test. Both helpers are the exact production
    // logic `send_cancel_inner` calls, so this proves the fixed behaviour
    // without duplicating it.

    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        tauri::async_runtime::block_on(fut)
    }

    async fn mem_pool() -> sqlx::SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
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

    /// Minimal `events` fixture row (only the columns our queries touch).
    async fn insert_event(pool: &sqlx::SqlitePool, id: i64, status: &str, seq: i64) {
        sqlx::query(
            "INSERT INTO events (id, uid, title, start_at, end_at, status, sequence) \
             VALUES (?, ?, 'Testevent', '2026-08-01T18:00:00.000Z', \
             '2026-08-01T20:00:00.000Z', ?, ?)",
        )
        .bind(id)
        .bind(format!("uid-{}", id))
        .bind(status)
        .bind(seq)
        .execute(pool)
        .await
        .expect("insert event");
    }

    #[allow(clippy::too_many_arguments)]
    async fn insert_member(
        pool: &sqlx::SqlitePool,
        id: i64,
        name: &str,
        email: &str,
        role: &str,
        active: i64,
    ) {
        sqlx::query("INSERT INTO members (id, name, email, role, active) VALUES (?, ?, ?, ?, ?)")
            .bind(id)
            .bind(name)
            .bind(email)
            .bind(role)
            .bind(active)
            .execute(pool)
            .await
            .expect("insert member");
    }

    async fn insert_event_member(pool: &sqlx::SqlitePool, event_id: i64, member_id: i64) {
        sqlx::query("INSERT INTO event_members (event_id, member_id) VALUES (?, ?)")
            .bind(event_id)
            .bind(member_id)
            .execute(pool)
            .await
            .expect("insert event_member");
    }

    /// MAIL-03 / Landmine L-2: a CANCEL retry against an event that is
    /// already CANCELLED must not bump `sequence` a second time — otherwise
    /// a legitimate resend attempt bumps SEQUENCE on every retry, which
    /// would make RFC-5546 conflict resolution on the recipient's calendar
    /// client unreliable (T-02-02).
    #[test]
    fn mail03_retry_on_cancelled_event_does_not_rebump_sequence() {
        block_on(async {
            let pool = mem_pool().await;
            insert_event(&pool, 1, "CANCELLED", 5).await;

            {
                let mut conn = pool.acquire().await.expect("connection");
                let flipped = apply_cancel_status_flip(&mut conn, 1)
                    .await
                    .expect("status flip must not error on an already-CANCELLED event");
                assert!(!flipped, "nothing to flip on an already-CANCELLED event");
            }

            let (status, seq): (String, i64) =
                sqlx::query_as("SELECT status, sequence FROM events WHERE id = ?")
                    .bind(1)
                    .fetch_one(&pool)
                    .await
                    .expect("reload event");

            assert_eq!(status, "CANCELLED");
            assert_eq!(
                seq, 5,
                "a retry against an already-CANCELLED event must not bump sequence again"
            );
        });
    }

    /// MAIL-03 / Landmine L-2 (sanity counterpart): a genuine first-time
    /// cancel of a non-CANCELLED event DOES flip status and bump sequence by
    /// exactly one — proves the guard only suppresses the *retry* case.
    #[test]
    fn mail03_first_cancel_flips_status_and_bumps_sequence_once() {
        block_on(async {
            let pool = mem_pool().await;
            insert_event(&pool, 1, "TENTATIVE", 2).await;

            {
                let mut conn = pool.acquire().await.expect("connection");
                let flipped = apply_cancel_status_flip(&mut conn, 1)
                    .await
                    .expect("status flip on a non-CANCELLED event must succeed");
                assert!(flipped, "a first cancel changes one row");
            }

            let (status, seq): (String, i64) =
                sqlx::query_as("SELECT status, sequence FROM events WHERE id = ?")
                    .bind(1)
                    .fetch_one(&pool)
                    .await
                    .expect("reload event");

            assert_eq!(status, "CANCELLED");
            assert_eq!(seq, 3, "first cancel must bump sequence by exactly one");
        });
    }

    /// MAIL-02 + Landmine L-1 (combined Cluster-B regression): a member who
    /// was removed from `event_members` (or deactivated) but has a
    /// successful REQUEST send-log entry for the event must appear BOTH in
    /// the expanded CANCEL recipient set AND in the ATTENDEE list of the ICS
    /// built for that recipient set — otherwise an RFC-5546-compliant
    /// calendar client silently discards the CANCEL (T-02-01).
    #[test]
    fn mail02_cancel_reaches_removed_and_inactive_members_with_attendee_match() {
        block_on(async {
            let pool = mem_pool().await;
            insert_event(&pool, 1, "CONFIRMED", 0).await;

            // Active member, still in event_members: baseline "normal" recipient.
            insert_member(&pool, 1, "Anna Aktiv", "anna@band.de", "Musiker", 1).await;
            insert_event_member(&pool, 1, 1).await;
            insert_send_log(&pool, 1, 1, 0, "REQUEST", "sent", None, false)
                .await
                .expect("insert send log (active member)");

            // Removed member: got the original REQUEST, then was taken out of
            // event_members entirely (e.g. no longer plays this gig).
            insert_member(&pool, 2, "Bert Entfernt", "bert@band.de", "Musiker", 1).await;
            insert_send_log(&pool, 1, 2, 0, "REQUEST", "sent", None, false)
                .await
                .expect("insert send log (removed member)");
            // Deliberately no insert_event_member for member 2.

            // Deactivated member: still in event_members, but `active = 0`.
            insert_member(&pool, 3, "Clara Inaktiv", "clara@band.de", "Musiker", 0).await;
            insert_event_member(&pool, 1, 3).await;
            insert_send_log(&pool, 1, 3, 0, "REQUEST", "sent", None, false)
                .await
                .expect("insert send log (deactivated member)");

            let (recipients, attendees) = expanded_cancel_recipients_and_attendees(&pool, 1)
                .await
                .expect("expanded recipients/attendees query");

            let recipient_emails: Vec<&str> = recipients.iter().map(|r| r.email.as_str()).collect();
            assert!(
                recipient_emails.contains(&"bert@band.de"),
                "removed member must still be a CANCEL recipient (MAIL-02): {:?}",
                recipient_emails
            );
            assert!(
                recipient_emails.contains(&"clara@band.de"),
                "deactivated member must still be a CANCEL recipient (MAIL-02): {:?}",
                recipient_emails
            );
            assert!(
                recipient_emails.contains(&"anna@band.de"),
                "active member must remain a CANCEL recipient: {:?}",
                recipient_emails
            );

            // RFC-5546 core assertion: every recipient must also be listed as
            // ATTENDEE, otherwise the calendar client silently drops the CANCEL.
            let attendee_emails: Vec<&str> = attendees.iter().map(|a| a.email.as_str()).collect();
            for email in &recipient_emails {
                assert!(
                    attendee_emails.contains(email),
                    "recipient {} must also appear as ATTENDEE in the CANCEL ICS (Landmine L-1): attendees={:?}",
                    email,
                    attendee_emails
                );
            }
        });
    }

    // ----- MAIL-04: duplicate guard fails closed + send lock serializes -----

    /// Insert one `event_send_log` row with explicit `sent_at`.
    async fn insert_log_row(
        pool: &sqlx::SqlitePool,
        event_id: i64,
        member_id: i64,
        seq: i64,
        method: &str,
        status: &str,
        sent_at: &str,
    ) {
        sqlx::query(
            "INSERT INTO event_send_log              (event_id, member_id, sequence_sent, method, status, sent_at)              VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(event_id)
        .bind(member_id)
        .bind(seq)
        .bind(method)
        .bind(status)
        .bind(sent_at)
        .execute(pool)
        .await
        .expect("insert send log row");
    }

    #[test]
    fn mail04_guard_decision_err_is_fail() {
        // Old behaviour: unwrap_or(0) > 0 == false == "send". An Err must now
        // be a Fail, never Send.
        let d = guard_decision(Err(sqlx::Error::PoolClosed));
        match d {
            GuardDecision::Fail(msg) => assert!(
                msg.starts_with("Versandstatus konnte nicht geprüft werden"),
                "German error text expected, got {msg:?}"
            ),
            other => panic!("guard error must fail closed, got {other:?}"),
        }
        assert_eq!(guard_decision(Ok(true)), GuardDecision::Skip);
        assert_eq!(guard_decision(Ok(false)), GuardDecision::Send);
    }

    #[test]
    fn mail04_recipient_already_sent_closed_pool_errs() {
        block_on(async {
            let pool = mem_pool().await;
            pool.close().await;
            let r = recipient_already_sent(&pool, 1, 1, 0, "REQUEST").await;
            assert!(r.is_err(), "closed pool must surface as Err, got {r:?}");
            assert!(matches!(guard_decision(r), GuardDecision::Fail(_)));
        });
    }

    #[test]
    fn mail04_recipient_already_sent_counts_matching_rows() {
        block_on(async {
            let pool = mem_pool().await;
            insert_event(&pool, 1, "CONFIRMED", 2).await;
            insert_member(&pool, 1, "Anna", "anna@band.de", "member", 1).await;
            insert_member(&pool, 2, "Bert", "bert@band.de", "member", 1).await;

            // Only a failed row, wrong member, wrong method, too-low sequence:
            // none of them may count.
            insert_log_row(&pool, 1, 1, 2, "REQUEST", "failed", "2026-11-26 10:00:00").await;
            insert_log_row(&pool, 1, 2, 2, "REQUEST", "sent", "2026-11-26 10:00:00").await;
            insert_log_row(&pool, 1, 1, 2, "CANCEL", "sent", "2026-11-26 10:00:00").await;
            insert_log_row(&pool, 1, 1, 1, "REQUEST", "sent", "2026-11-26 10:00:00").await;
            assert!(!recipient_already_sent(&pool, 1, 1, 2, "REQUEST")
                .await
                .unwrap());

            // The matching row (sent, same member, method, seq >= min_seq).
            insert_log_row(&pool, 1, 1, 3, "REQUEST", "sent", "2026-11-26 10:00:01").await;
            assert!(recipient_already_sent(&pool, 1, 1, 2, "REQUEST")
                .await
                .unwrap());
            // Sequence above everything logged -> not yet sent.
            assert!(!recipient_already_sent(&pool, 1, 1, 4, "REQUEST")
                .await
                .unwrap());
        });
    }

    /// Runs the production protocol of one recipient: lock -> guard -> (SMTP
    /// stand-in) -> send log, writing the log row only when the guard said Send.
    async fn one_recipient_protocol(pool: sqlx::SqlitePool) {
        let _guard = acquire_send_lock().await;
        let decision = guard_decision(recipient_already_sent(&pool, 1, 1, 1, "REQUEST").await);
        if decision == GuardDecision::Send {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            insert_send_log(&pool, 1, 1, 1, "REQUEST", "sent", None, false)
                .await
                .expect("insert_send_log");
        }
    }

    #[test]
    fn mail04_lock_serializes_guard_and_log() {
        block_on(async {
            // Shared-cache in-memory DB so both tasks really use 2 connections
            // against one database.
            let pool = sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(2)
                .connect("sqlite:file:mail04_lock?mode=memory&cache=shared")
                .await
                .expect("shared in-memory sqlite");
            sqlx::migrate!("./migrations")
                .run(&pool)
                .await
                .expect("migrations");
            insert_event(&pool, 1, "CONFIRMED", 1).await;
            insert_member(&pool, 1, "Anna", "anna@band.de", "member", 1).await;

            let a = tokio::spawn(one_recipient_protocol(pool.clone()));
            let b = tokio::spawn(one_recipient_protocol(pool.clone()));
            a.await.expect("task a");
            b.await.expect("task b");

            let sent: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM event_send_log                  WHERE event_id = 1 AND member_id = 1 AND status = 'sent'",
            )
            .fetch_one(&pool)
            .await
            .expect("count");
            assert_eq!(sent, 1, "send lock must let exactly one task send");
        });
    }

    /// Q1 (MAIL-04 seam): `Some(reason)` if `line` does not bind the send-lock
    /// guard to a real name. Accepted: `let <ident> = ...acquire_send_lock().await;`
    /// (optionally `let mut`), `<ident>` neither empty nor `_`. A `_`-prefixed
    /// name like `_send_guard` IS a real binding (lives to end of scope); only
    /// the bare `_` pattern drops the guard immediately.
    fn named_lock_binding_error(line: &str) -> Option<String> {
        let t = line.trim();
        let Some(rest) = t.strip_prefix("let ") else {
            return Some(format!("no `let` binding: `{t}`"));
        };
        let rest = rest.strip_prefix("mut ").unwrap_or(rest);
        let ident: String = rest
            .chars()
            .take_while(|c| !c.is_whitespace() && *c != ':' && *c != '=')
            .collect();
        if ident.is_empty() || ident == "_" {
            return Some(format!("guard bound to `{ident}` (dropped at once): `{t}`"));
        }
        if !t.ends_with("acquire_send_lock().await;") {
            return Some(format!(
                "does not end in `acquire_send_lock().await;`: `{t}`"
            ));
        }
        None
    }

    fn assert_named_lock_binding(line: &str, ctx: &str) {
        if let Some(why) = named_lock_binding_error(line) {
            panic!("{ctx}: send lock must be held in a named binding -- {why}");
        }
    }

    /// Pins the checker itself: it must reject `let _ =`, a bare expression and a
    /// trailing-expression form, and accept the production form.
    #[test]
    fn q1hw_lock_binding_checker_rejects_dropping_forms() {
        for bad in [
            "    let _ = acquire_send_lock().await;",
            "    acquire_send_lock().await;",
            "    let _ = crate::commands::mail::acquire_send_lock().await;",
            "    let = acquire_send_lock().await;",
            "    let g = acquire_send_lock().await.clone();",
        ] {
            assert!(
                named_lock_binding_error(bad).is_some(),
                "must reject: {bad}"
            );
        }
        for good in [
            "    let _send_guard = acquire_send_lock().await;",
            "    let _send_guard = crate::commands::mail::acquire_send_lock().await;",
            "    let mut guard = acquire_send_lock().await;",
        ] {
            assert!(
                named_lock_binding_error(good).is_none(),
                "must accept: {good}"
            );
        }
    }

    /// Q1 / T-q1hw-03: EVERY production `acquire_send_lock().await` in mail.rs,
    /// events.rs and members.rs binds the guard to a real name. The scan is cut
    /// before the test module (`#[cfg(test)]` + `mod tests`), so it never matches
    /// its own literals or the lock probes in the tests. The count floor keeps the
    /// test from going vacuous (today: mail.rs x2, events.rs x1, members.rs x1).
    #[test]
    fn q1hw_send_lock_guards_are_held() {
        let mut total = 0;
        for (file, src) in [
            ("mail.rs", include_str!("mail.rs")),
            ("events.rs", include_str!("events.rs")),
            ("members.rs", include_str!("members.rs")),
        ] {
            let src = src.replace("\r\n", "\n");
            let prod = src
                .split("#[cfg(test)]\nmod tests")
                .next()
                .expect("production part");
            for (i, line) in prod.lines().enumerate() {
                if line.trim_start().starts_with("//")
                    || !line.contains("acquire_send_lock().await")
                {
                    continue;
                }
                total += 1;
                assert_named_lock_binding(line, &format!("{file}:{}", i + 1));
            }
        }
        assert!(
            total >= 4,
            "expected >= 4 production lock sites, found {total} (test would be vacuous)"
        );
    }

    /// D-04: in every production function that takes the send lock, no
    /// transaction or connection is opened before it -- a lock holder waiting for
    /// a connection and a connection holder waiting for the lock would deadlock
    /// (and `close()` waits for every connection without a timeout). Looks at the
    /// lines between the enclosing column-0 `fn` and the lock. It does not follow
    /// calls: a caller that already holds a transaction is not seen.
    #[test]
    fn int10_send_lock_before_begin() {
        for (file, src) in [
            ("mail.rs", include_str!("mail.rs")),
            ("events.rs", include_str!("events.rs")),
            ("members.rs", include_str!("members.rs")),
        ] {
            let src = src.replace("\r\n", "\n");
            let prod = src
                .split("#[cfg(test)]\nmod tests")
                .next()
                .expect("production part");
            let mut sites = 0;
            let mut body: Vec<&str> = Vec::new();
            for (i, line) in prod.lines().enumerate() {
                let code = line.trim_start();
                if code.starts_with("//") {
                    continue;
                }
                if !line.starts_with(char::is_whitespace) && line.contains("fn ") {
                    body.clear();
                }
                if line.contains("acquire_send_lock().await") {
                    sites += 1;
                    let early = body.iter().find(|l| {
                        [".begin()", ".begin_with(", ".acquire()", ".try_acquire()"]
                            .iter()
                            .any(|needle| l.contains(needle))
                    });
                    assert!(
                        early.is_none(),
                        "{file}:{}: send lock must be taken before `{}`",
                        i + 1,
                        early.map(|l| l.trim()).unwrap_or_default()
                    );
                }
                body.push(line);
            }
            assert!(
                sites >= 1,
                "{file}: no production send-lock site (scan would be vacuous)"
            );
        }
    }

    /// Seam guard for MAIL-04: the protocol test above uses a stand-in flow, so
    /// it stays green if a production entry point drops the lock. This scans the
    /// production source: in both send entry points the lock must be taken before
    /// the first duplicate-guard query and before the first SMTP send.
    #[test]
    fn mail04_entry_points_take_lock_before_guard_and_send() {
        // Normalise line endings: with core.autocrlf=true the working tree may be
        // CRLF, and the "\n}\n" function-end search below would never match.
        let src = include_str!("mail.rs").replace("\r\n", "\n");
        for entry in [
            // D-09 / INT-09: `send_invitation_inner` and `send_cancel_inner` are
            // thin AppHandle wrappers; the real entry logic (lock, preflight,
            // guard, send) lives in the two cores.
            "pub(crate) async fn send_invitation_core(",
            "pub(crate) async fn send_cancel_core(",
        ] {
            let start = src.find(entry).expect("entry point present");
            // Bound to the function body (first closing brace at column 0), so a
            // later occurrence elsewhere in the file can never satisfy the order.
            let body = &src[start..];
            let body = &body[..body.find("\n}\n").expect("end of function")];
            let lock = body
                .find("acquire_send_lock().await")
                .unwrap_or_else(|| panic!("{entry} must take the send lock"));
            // MAIL-06: the duplicate guard now runs in `partition_recipients`
            // (built on `recipient_already_sent` + `guard_decision`).
            let guard = body
                .find("partition_recipients(")
                .unwrap_or_else(|| panic!("{entry} must run the duplicate guard"));
            // rustfmt splits `mailer.send(..)` over two lines, so match the call
            // itself (`.send_tracked(email)`), never a `mailer.send_tracked` literal — that would
            // only ever match this test's own source text.
            let send = body
                .find(".send_tracked(email)")
                .expect("SMTP send present");
            assert!(
                lock < guard,
                "{entry}: lock must precede the duplicate guard"
            );
            assert!(lock < send, "{entry}: lock must precede the SMTP send");
            // Q1: the guard must be BOUND to a real name. `let _ = ...await` and a
            // bare expression drop the guard at once, leaving the lock useless.
            let line_start = body[..lock].rfind('\n').map_or(0, |i| i + 1);
            let line_end = body[lock..].find('\n').map_or(body.len(), |i| lock + i);
            assert_named_lock_binding(&body[line_start..line_end], entry);
            // First statement: nothing touching the DB or settings before the lock.
            assert!(
                !body[..lock].contains(".await") && !body[..lock].contains("sqlx::query"),
                "{entry}: the lock must be the first statement"
            );
        }

        // The AppHandle wrappers must only delegate: no own guard/send logic that
        // would bypass the lock in the core.
        for (wrapper_fn, core_call) in [
            (
                "pub(crate) async fn send_invitation_inner(",
                "send_invitation_core(",
            ),
            (
                "pub(crate) async fn send_cancel_inner(",
                "send_cancel_core(",
            ),
        ] {
            let start = src.find(wrapper_fn).expect("wrapper present");
            let wrapper = &src[start..];
            let wrapper = &wrapper[..wrapper.find("\n}\n").expect("end of wrapper")];
            assert!(
                wrapper.contains(core_call),
                "{wrapper_fn} must delegate to {core_call}"
            );
            assert!(
                !wrapper.contains(".send(email)")
                    && !wrapper.contains(".send_tracked(email)")
                    && !wrapper.contains("partition_recipients("),
                "{wrapper_fn} must not send or guard on its own"
            );
        }
    }

    // ----- D-09 preflight + the real cancel path (send_cancel_core) -----

    async fn insert_all_day_event(
        pool: &sqlx::SqlitePool,
        id: i64,
        status: &str,
        seq: i64,
        start_at: &str,
        end_at: &str,
    ) {
        sqlx::query(
            "INSERT INTO events (id, uid, title, start_at, end_at, all_day, status, sequence) \
             VALUES (?, ?, 'Ganztag', ?, ?, 1, ?, ?)",
        )
        .bind(id)
        .bind(format!("uid-{}", id))
        .bind(start_at)
        .bind(end_at)
        .bind(status)
        .bind(seq)
        .execute(pool)
        .await
        .expect("insert all-day event");
    }

    async fn status_and_seq(pool: &sqlx::SqlitePool, id: i64) -> (String, i64) {
        sqlx::query_as("SELECT status, sequence FROM events WHERE id = ?")
            .bind(id)
            .fetch_one(pool)
            .await
            .expect("reload event")
    }

    /// SMTP settings pointing at a closed local port: a mailer built from them
    /// opens no connection until `send`, and a send fails fast (refused).
    fn unreachable_smtp_settings() -> crate::commands::settings::Settings {
        let mut s = settings_with_encryption("NONE");
        s.smtp_host = "127.0.0.1".to_string();
        s.smtp_port = 1;
        s.organizer_email = "band@example.com".to_string();
        s
    }

    #[test]
    fn d09_preflight_rejects_corrupt_dates_without_flip() {
        block_on(async {
            let pool = mem_pool().await;
            insert_all_day_event(&pool, 1, "CONFIRMED", 4, "kaputt", "2026-08-01").await;
            insert_all_day_event(&pool, 2, "CONFIRMED", 7, "2026-08-01", "x").await;

            for id in [1, 2] {
                let r = validate_and_flip_cancel(&pool, id).await;
                let err = r.expect_err("corrupt dates must be rejected before the flip");
                assert!(
                    err.to_string().contains("ungültiges"),
                    "German date message expected, got {err}"
                );
            }
            // Untouched: status AND sequence (a flip would give CANCELLED / +1).
            assert_eq!(status_and_seq(&pool, 1).await, ("CONFIRMED".into(), 4));
            assert_eq!(status_and_seq(&pool, 2).await, ("CONFIRMED".into(), 7));
        });
    }

    #[test]
    fn d09_preflight_valid_event_flips() {
        block_on(async {
            let pool = mem_pool().await;
            insert_event(&pool, 1, "CONFIRMED", 2).await; // timed
            insert_all_day_event(&pool, 2, "TENTATIVE", 5, "2026-08-01", "2026-08-03").await;

            validate_and_flip_cancel(&pool, 1).await.expect("timed ok");
            validate_and_flip_cancel(&pool, 2)
                .await
                .expect("all-day ok");

            assert_eq!(status_and_seq(&pool, 1).await, ("CANCELLED".into(), 3));
            assert_eq!(status_and_seq(&pool, 2).await, ("CANCELLED".into(), 6));
        });
    }

    /// INT-09 / D-12: the flip helper reports whether it actually flipped, and
    /// the sequence moves only once.
    #[test]
    fn int09_flip_conn_reports_whether_it_flipped() {
        block_on(async {
            let pool = mem_pool().await;
            insert_all_day_event(&pool, 1, "CONFIRMED", 4, "2026-08-01", "2026-08-02").await;

            let first = validate_and_flip_cancel(&pool, 1).await.expect("first");
            let second = validate_and_flip_cancel(&pool, 1).await.expect("second");

            assert!(first, "first call flips");
            assert!(!second, "second call finds it already cancelled");
            assert_eq!(status_and_seq(&pool, 1).await, ("CANCELLED".into(), 5));
        });
    }

    /// INT-09 / D-12: the preflight protects only the change TO CANCELLED. An
    /// already cancelled event is a no-op whatever its dates look like (keeps
    /// the remote sites idempotent for cancelled events), via pool and conn.
    #[test]
    fn int09_flip_conn_already_cancelled_corrupt_dates_is_noop() {
        block_on(async {
            let pool = mem_pool().await;
            insert_all_day_event(&pool, 1, "CANCELLED", 5, "kaputt", "2026-08-01").await;
            insert_all_day_event(&pool, 2, "CANCELLED", 5, "2026-08-01", "x").await;

            for id in [1, 2] {
                let r = validate_and_flip_cancel(&pool, id).await;
                assert_eq!(
                    r.as_ref().ok(),
                    Some(&false),
                    "pool variant, event {id}: already cancelled must be Ok(false), got {r:?}"
                );
                {
                    let mut conn = pool.acquire().await.expect("connection");
                    let r = validate_and_flip_cancel_conn(&mut conn, id).await;
                    assert_eq!(
                        r.as_ref().ok(),
                        Some(&false),
                        "conn variant, event {id}: already cancelled must be Ok(false), got {r:?}"
                    );
                }
            }
            assert_eq!(status_and_seq(&pool, 1).await, ("CANCELLED".into(), 5));
            assert_eq!(status_and_seq(&pool, 2).await, ("CANCELLED".into(), 5));
        });
    }

    /// INT-09 / D-12 consequence for `send_cancel_core` (mutate = true): an
    /// already cancelled event with corrupt all-day dates no longer fails at the
    /// preflight (the status check comes first), it fails when the ICS of the
    /// first open recipient is built. Nothing is sent, the sequence stands, no
    /// CANCEL row is logged.
    #[test]
    fn int09_cancel_core_already_cancelled_corrupt_dates_sends_nothing() {
        block_on(async {
            let pool = mem_pool().await;
            insert_all_day_event(&pool, 1, "CANCELLED", 5, "kaputt", "x").await;
            insert_member(&pool, 1, "Anna", "anna@band.de", "Musiker", 1).await;
            insert_event_member(&pool, 1, 1).await;
            insert_log_row(&pool, 1, 1, 4, "REQUEST", "sent", "2026-11-26 10:00:00").await;

            let settings = unreachable_smtp_settings();
            let rec = RecordingSender::new();
            let emit = |_: &SendProgress| {};
            let r =
                send_cancel_core(&pool, &emit, 1, None, true, Some(&rec), Some(&settings)).await;

            // Pinned observation: the ICS build of the first open recipient fails.
            let err = r.expect_err("corrupt dates fail at the ICS build, not at the preflight");
            assert!(
                err.to_string().contains("Datum"),
                "date error from the ICS build expected, got {err}"
            );
            assert!(rec.sent().is_empty(), "nothing may be sent");
            assert_eq!(status_and_seq(&pool, 1).await, ("CANCELLED".into(), 5));
            let cancel_rows: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM event_send_log WHERE event_id = 1 AND method = 'CANCEL'",
            )
            .fetch_one(&pool)
            .await
            .expect("count cancel rows");
            assert_eq!(cancel_rows, 0, "no CANCEL row logged");
        });
    }

    #[test]
    fn d09_preflight_idempotent_on_cancelled() {
        block_on(async {
            let pool = mem_pool().await;
            insert_all_day_event(&pool, 1, "CANCELLED", 5, "2026-08-01", "2026-08-01").await;

            validate_and_flip_cancel(&pool, 1)
                .await
                .expect("already CANCELLED must stay Ok");
            assert_eq!(status_and_seq(&pool, 1).await, ("CANCELLED".into(), 5));
        });
    }

    /// The preflight mirrors `build_ics`; this pins the parity so a future
    /// `build_ics` input check cannot silently drift away from the preflight.
    #[test]
    fn d09_preflight_matches_build_ics() {
        let cases = [
            ("2026-08-01", "2026-08-03", true),
            ("2026-08-01T00:00:00.000Z", "2026-08-01T00:00:00.000Z", true),
            ("kaputt", "2026-08-01", true),
            ("2026-08-01", "x", true),
            ("2026-13-45", "2026-08-01", true),
            ("2026-08-01", "", true),
            ("", "", true),
            (
                "2026-08-01T18:00:00.000Z",
                "2026-08-01T20:00:00.000Z",
                false,
            ),
            ("kaputt", "kaputt", false),
        ];
        for (start, end, all_day) in cases {
            let ics = crate::ics::build_ics(
                "CANCEL",
                "u",
                1,
                "CANCELLED",
                "T",
                None,
                None,
                start,
                end,
                all_day,
                "O",
                "o@x.de",
                &[],
            );
            let pre = validate_cancel_ics_inputs(start, end, all_day);
            assert_eq!(
                ics.is_err(),
                pre.is_err(),
                "build_ics/preflight disagree for ({start:?}, {end:?}, all_day={all_day})"
            );
        }
    }

    /// The seam: the production cancel path (not just the helper). Without the
    /// preflight call in `send_cancel_core` the flip would run before `build_ics`
    /// fails and the event would end up CANCELLED with sequence + 1.
    #[test]
    fn d09_send_cancel_path_corrupt_dates_leave_event_unchanged() {
        block_on(async {
            let pool = mem_pool().await;
            insert_all_day_event(&pool, 1, "CONFIRMED", 4, "kaputt", "2026-08-01").await;
            insert_member(&pool, 1, "Anna", "anna@band.de", "Musiker", 1).await;
            insert_event_member(&pool, 1, 1).await;
            insert_log_row(&pool, 1, 1, 4, "REQUEST", "sent", "2026-11-26 10:00:00").await;

            let settings = unreachable_smtp_settings();
            let mailer = build_mailer(&settings).expect("mailer (no connection yet)");
            let emitted = std::sync::Mutex::new(Vec::<SendProgress>::new());
            let emit = |p: &SendProgress| emitted.lock().unwrap().push(p.clone());

            let r =
                send_cancel_core(&pool, &emit, 1, None, true, Some(&mailer), Some(&settings)).await;

            assert!(r.is_err(), "corrupt dates must fail the cancel, got {r:?}");
            assert_eq!(status_and_seq(&pool, 1).await, ("CONFIRMED".into(), 4));
            assert!(emitted.lock().unwrap().is_empty(), "no mail, no progress");
        });
    }

    // ----- INT-09: send cores over the MailSender seam (no AppHandle, no SMTP) -----

    /// One message as the recording fake saw it.
    #[derive(Clone, Debug)]
    struct Recorded {
        /// SMTP envelope recipients.
        to: Vec<String>,
        /// `REQUEST` or `CANCEL`, read from the unencoded `method=` parameter of
        /// the text/calendar part (the ICS body itself may be transfer-encoded).
        method: String,
        /// The whole message as it would go over the wire.
        wire: String,
        /// Typed `To:` header: (display name, address).
        to_mailbox: Option<(Option<String>, String)>,
        /// Typed `From:` header: (display name, address).
        from_mailbox: Option<(Option<String>, String)>,
    }

    /// Recording transport: stores every accepted message, refuses recipients
    /// listed in `fail_for` (nothing recorded for them).
    struct RecordingSender {
        sent: std::sync::Mutex<Vec<Recorded>>,
        fail_for: Vec<String>,
    }

    impl RecordingSender {
        fn new() -> Self {
            Self::failing(&[])
        }

        fn failing(addrs: &[&str]) -> Self {
            Self {
                sent: std::sync::Mutex::new(Vec::new()),
                fail_for: addrs.iter().map(|a| a.to_string()).collect(),
            }
        }

        fn sent(&self) -> Vec<Recorded> {
            self.sent.lock().unwrap().clone()
        }
    }

    impl MailSender for RecordingSender {
        fn send<'a>(
            &'a self,
            msg: lettre::Message,
        ) -> futures::future::BoxFuture<'a, std::result::Result<(), String>> {
            Box::pin(async move {
                let to: Vec<String> = msg.envelope().to().iter().map(|a| a.to_string()).collect();
                if to.iter().any(|a| self.fail_for.contains(a)) {
                    return Err("injected".to_string());
                }
                let wire = String::from_utf8_lossy(&msg.formatted()).into_owned();
                let method = if wire.contains("method=CANCEL") {
                    "CANCEL"
                } else {
                    "REQUEST"
                };
                let first = |m: lettre::message::Mailboxes| {
                    m.iter()
                        .next()
                        .map(|b| (b.name.clone(), b.email.to_string()))
                };
                let to_mailbox = msg
                    .headers()
                    .get::<lettre::message::header::To>()
                    .and_then(|h| first(h.into()));
                let from_mailbox = msg
                    .headers()
                    .get::<lettre::message::header::From>()
                    .and_then(|h| first(h.into()));
                self.sent.lock().unwrap().push(Recorded {
                    to,
                    method: method.to_string(),
                    wire,
                    to_mailbox,
                    from_mailbox,
                });
                Ok(())
            })
        }
    }

    /// (member_id, method, status, sequence_sent) of every send-log row of an event.
    async fn send_log_rows(
        pool: &sqlx::SqlitePool,
        event_id: i64,
    ) -> Vec<(i64, String, String, i64)> {
        sqlx::query_as::<_, (i64, String, String, i64)>(
            "SELECT member_id, method, status, sequence_sent FROM event_send_log \
             WHERE event_id = ? ORDER BY member_id, method, id",
        )
        .bind(event_id)
        .fetch_all(pool)
        .await
        .expect("send log rows")
    }

    /// Event 1 (CONFIRMED, seq 1) with Anna/Bert (Musiker), Max (Manager) and
    /// Ina (Musiker, inactive) — all assigned to the event.
    async fn invitation_fixture(pool: &sqlx::SqlitePool) {
        insert_event(pool, 1, "CONFIRMED", 1).await;
        for (id, name, email, role, active) in [
            (1, "Anna", "anna@band.de", "Musiker", 1),
            (2, "Bert", "bert@band.de", "Musiker", 1),
            (3, "Max", "max@band.de", "Manager", 1),
            (4, "Ina", "ina@band.de", "Musiker", 0),
        ] {
            insert_member(pool, id, name, email, role, active).await;
            insert_event_member(pool, 1, id).await;
        }
    }

    /// Records like `RecordingSender` and notes for every mail whether BandCal
    /// counts a send as running at that moment.
    struct ActivityProbeSender {
        rec: RecordingSender,
        seen: std::sync::Mutex<Vec<(String, bool)>>,
    }

    impl MailSender for ActivityProbeSender {
        fn send<'a>(
            &'a self,
            msg: lettre::Message,
        ) -> futures::future::BoxFuture<'a, std::result::Result<(), String>> {
            Box::pin(async move {
                let active = crate::send_activity::is_active();
                self.rec.send(msg).await?;
                let method = self.rec.sent().last().expect("recorded").method.clone();
                self.seen.lock().unwrap().push((method, active));
                Ok(())
            })
        }
    }

    /// SC6 / D-24: while a core hands a mail to the transport, closing the
    /// window has to ask. Reading the global state is safe here: every other
    /// global marker is held by a core under `SEND_LOCK`, which we hold.
    #[test]
    fn sc6_send_core_marks_activity() {
        block_on(async {
            let pool = mem_pool().await;
            invitation_fixture(&pool).await;
            let settings = unreachable_smtp_settings();
            let probe = ActivityProbeSender {
                rec: RecordingSender::new(),
                seen: Default::default(),
            };
            let emit = |_: &SendProgress| {};

            send_invitation_core(&pool, &emit, 1, None, Some(&probe), Some(&settings))
                .await
                .expect("invitation");
            send_cancel_core(&pool, &emit, 1, None, true, Some(&probe), Some(&settings))
                .await
                .expect("cancel");

            let seen = probe.seen.lock().unwrap().clone();
            let expected: Vec<(String, bool)> = ["REQUEST", "REQUEST", "CANCEL", "CANCEL"]
                .iter()
                .map(|m| (m.to_string(), true))
                .collect();
            assert_eq!(seen, expected);
        });
    }

    #[test]
    fn int09_core_sends_request_without_apphandle() {
        block_on(async {
            let pool = mem_pool().await;
            invitation_fixture(&pool).await;
            let settings = unreachable_smtp_settings();
            let rec = RecordingSender::new();
            let emitted = std::sync::Mutex::new(Vec::<SendProgress>::new());
            let emit = |p: &SendProgress| emitted.lock().unwrap().push(p.clone());

            let r = send_invitation_core(&pool, &emit, 1, None, Some(&rec), Some(&settings))
                .await
                .expect("core runs without AppHandle");

            assert_eq!((r.succeeded, r.failed, r.skipped), (2, 0, 0));
            let sent = rec.sent();
            assert_eq!(sent.len(), 2, "Manager and inactive member get no mail");
            assert!(sent.iter().all(|m| m.method == "REQUEST"));
            assert_eq!(sent[0].to, vec!["anna@band.de".to_string()]);
            assert_eq!(sent[1].to, vec!["bert@band.de".to_string()]);
            assert_eq!(
                sent[0].to_mailbox,
                Some((Some("Anna".to_string()), "anna@band.de".to_string()))
            );
            assert_eq!(
                sent[0].from_mailbox.as_ref().map(|(_, a)| a.as_str()),
                Some("band@example.com")
            );
            assert!(sent[0].wire.contains("method=REQUEST"));
            let rows = send_log_rows(&pool, 1).await;
            let ev = emitted.lock().unwrap();
            assert_eq!(ev.len(), 2);
            assert!(ev.iter().all(|p| p.event_id == 1 && p.total == 2));
            assert_eq!(
                rows,
                vec![
                    (1, "REQUEST".to_string(), "sent".to_string(), 1),
                    (2, "REQUEST".to_string(), "sent".to_string(), 1),
                ]
            );
        });
    }

    /// INT-11 / D-17: a cancelled event (stale "Erneut senden" toast, or a
    /// cancel between selection and send) gets no invitation any more.
    #[test]
    fn int11_invitation_rejects_cancelled_event() {
        block_on(async {
            let pool = mem_pool().await;
            invitation_fixture(&pool).await;
            validate_and_flip_cancel(&pool, 1).await.expect("cancel");
            let settings = unreachable_smtp_settings();
            let rec = RecordingSender::new();
            let emit = |_: &SendProgress| {};

            let r = send_invitation_core(&pool, &emit, 1, None, Some(&rec), Some(&settings)).await;

            assert!(
                matches!(r, Err(AppError::EventCancelled)),
                "cancelled event must be refused, sent: {}",
                rec.sent().len()
            );
            assert!(rec.sent().is_empty());
            assert!(send_log_rows(&pool, 1).await.is_empty());

            // Refused before a mailer is built: without a shared one, the
            // unreachable SMTP server is never contacted.
            let r = send_invitation_core(&pool, &emit, 1, None, None, Some(&settings)).await;
            assert!(matches!(r, Err(AppError::EventCancelled)));
        });
    }

    /// A new event deleted between selection and send ends in the variant that
    /// `full_sync` skips, not in a raw database error.
    #[test]
    fn int11_invitation_for_deleted_event_is_event_gone() {
        block_on(async {
            let pool = mem_pool().await;
            invitation_fixture(&pool).await;
            crate::commands::events::finish_hard_delete(&pool, 1)
                .await
                .expect("delete");
            let settings = unreachable_smtp_settings();
            let rec = RecordingSender::new();
            let emit = |_: &SendProgress| {};

            let r = send_invitation_core(&pool, &emit, 1, None, Some(&rec), Some(&settings)).await;

            assert!(matches!(r, Err(AppError::EventGone)));
            assert!(rec.sent().is_empty());
        });
    }

    /// Records like `RecordingSender` and cancels event 1 right after the first
    /// accepted message, the way the status command does it (no send lock).
    struct CancelAfterFirstSender {
        pool: sqlx::SqlitePool,
        rec: RecordingSender,
        accepted: std::sync::atomic::AtomicUsize,
    }

    impl MailSender for CancelAfterFirstSender {
        fn send<'a>(
            &'a self,
            msg: lettre::Message,
        ) -> futures::future::BoxFuture<'a, std::result::Result<(), String>> {
            Box::pin(async move {
                self.rec.send(msg).await?;
                let order = std::sync::atomic::Ordering::SeqCst;
                if self.accepted.fetch_add(1, order) == 0 {
                    // Needs a pool connection inside `send`: fail fast instead of
                    // hanging if the send loop ever holds one across the call.
                    // Only this step is timed. The whole flow also waits for
                    // other tests that hold the process-wide `SEND_LOCK`.
                    let cancel = validate_and_flip_cancel(&self.pool, 1);
                    tokio::time::timeout(std::time::Duration::from_secs(10), cancel)
                        .await
                        .expect("send loop must not block the cancel")
                        .map_err(|e| e.to_string())?;
                }
                Ok(())
            })
        }
    }

    /// INT-11 / D-17: a cancel that lands inside the recipient loop heals. The
    /// running send still finishes its REQUESTs; the open CANCEL obligation
    /// then reaches everyone who got one, exactly once.
    #[test]
    fn int11_cancel_during_recipient_loop_heals() {
        block_on(async {
            let pool = mem_pool().await;
            invitation_fixture(&pool).await;
            sqlx::query("UPDATE events SET event_type = 'Gig' WHERE id = 1")
                .execute(&pool)
                .await
                .expect("event type");
            let settings = unreachable_smtp_settings();
            let sender = CancelAfterFirstSender {
                pool: pool.clone(),
                rec: RecordingSender::new(),
                accepted: Default::default(),
            };
            let emit = |_: &SendProgress| {};
            let both = vec!["anna@band.de".to_string(), "bert@band.de".to_string()];
            let recipients = |method: &str| -> Vec<String> {
                let mut to: Vec<String> = sender
                    .rec
                    .sent()
                    .into_iter()
                    .filter(|m| m.method == method)
                    .flat_map(|m| m.to)
                    .collect();
                to.sort();
                to
            };

            send_invitation_core(&pool, &emit, 1, None, Some(&sender), Some(&settings))
                .await
                .expect("running send finishes");
            assert_eq!(recipients("REQUEST"), both);
            let status: String = sqlx::query_scalar("SELECT status FROM events WHERE id = 1")
                .fetch_one(&pool)
                .await
                .expect("status");
            assert_eq!(status, "CANCELLED");

            let gig = ["gig".to_string()];
            let owed = crate::commands::sync::select_cancelled_mail_event_ids(&pool, &gig)
                .await
                .expect("selector");
            assert_eq!(owed, vec![1]);
            send_cancel_core(&pool, &emit, 1, None, false, Some(&sender), Some(&settings))
                .await
                .expect("cancel send");
            assert_eq!(recipients("CANCEL"), both, "one CANCEL per invited member");

            // Second pass: nothing is owed any more and nothing goes out.
            let owed = crate::commands::sync::select_cancelled_mail_event_ids(&pool, &gig)
                .await
                .expect("selector");
            assert!(owed.is_empty());
            send_cancel_core(&pool, &emit, 1, None, false, Some(&sender), Some(&settings))
                .await
                .expect("second cancel pass");
            assert_eq!(recipients("CANCEL"), both);
        });
    }

    // ----- INT-11 / D-21: changes saved while a send is running -----

    /// What the user saves in BandCal while a send is running.
    enum MidSend {
        /// The edit dialog with only the location changed.
        NewLocation,
        /// New name and address for Bert, who is still waiting for his mail.
        RenameBert,
    }

    /// Records like `RecordingSender` and saves one change right after the first
    /// accepted message, through the functions the commands use.
    struct ChangeAfterFirstSender {
        pool: sqlx::SqlitePool,
        rec: RecordingSender,
        change: std::sync::Mutex<Option<MidSend>>,
    }

    impl MailSender for ChangeAfterFirstSender {
        fn send<'a>(
            &'a self,
            msg: lettre::Message,
        ) -> futures::future::BoxFuture<'a, std::result::Result<(), String>> {
            Box::pin(async move {
                self.rec.send(msg).await?;
                let change = self.change.lock().unwrap().take();
                let saved = match change {
                    None => Ok(()),
                    Some(MidSend::NewLocation) => crate::commands::events::update_event_inner(
                        &self.pool,
                        1,
                        "Testevent".to_string(),
                        "2026-08-01T18:00:00.000Z".to_string(),
                        "2026-08-01T20:00:00.000Z".to_string(),
                        Some("Halle 7".to_string()),
                        None,
                        None,
                        false,
                        "Gig".to_string(),
                        "CONFIRMED".to_string(),
                        vec![1, 2, 3, 4],
                        None,
                    )
                    .await
                    .map(|_| ()),
                    Some(MidSend::RenameBert) => {
                        crate::commands::members::update_member_inner(
                            &self.pool,
                            2,
                            "Berta Neu",
                            "berta.neu@band.de",
                            "Musiker",
                            None,
                            None,
                        )
                        .await
                    }
                };
                saved.map_err(|e| e.to_string())
            })
        }
    }

    /// `invitation_fixture` as a Gig, plus a sender that applies `change`.
    async fn d21_send_fixture(change: MidSend) -> ChangeAfterFirstSender {
        let pool = mem_pool().await;
        invitation_fixture(&pool).await;
        sqlx::query("UPDATE events SET event_type = 'Gig' WHERE id = 1")
            .execute(&pool)
            .await
            .expect("event type");
        ChangeAfterFirstSender {
            pool,
            rec: RecordingSender::new(),
            change: std::sync::Mutex::new(Some(change)),
        }
    }

    async fn d21_updated_ids(pool: &sqlx::SqlitePool) -> Vec<i64> {
        crate::commands::sync::select_updated_mail_event_ids_at(
            pool,
            &["gig".to_string()],
            "2026-07-01T00:00:00.000Z",
        )
        .await
        .expect("selector")
    }

    fn d21_recipients(sent: &[Recorded]) -> Vec<String> {
        sent.iter().flat_map(|m| m.to.clone()).collect()
    }

    /// The sender writes to the database inside `send`: fail instead of hanging
    /// if the send loop ever holds a connection or the send lock against it.
    /// Generous, because other tests hold the process-wide lock for a while.
    fn d21_bounded<F: std::future::Future<Output = ()>>(flow: F) {
        block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(60), flow)
                .await
                .expect("send loop must not block the change");
        });
    }

    /// INT-11 / D-21: the event is edited inside the recipient loop. The running
    /// send finishes with the old content, the next run sends everyone exactly
    /// one update.
    #[test]
    fn d21_update_event_during_send_triggers_update() {
        d21_bounded(async {
            let sender = d21_send_fixture(MidSend::NewLocation).await;
            let pool = sender.pool.clone();
            let settings = unreachable_smtp_settings();
            let emit = |_: &SendProgress| {};
            let both = vec!["anna@band.de".to_string(), "bert@band.de".to_string()];

            send_invitation_core(&pool, &emit, 1, None, Some(&sender), Some(&settings))
                .await
                .expect("running send finishes");
            assert_eq!(d21_recipients(&sender.rec.sent()), both);
            let saved: (Option<String>, i64) =
                sqlx::query_as("SELECT location, sequence FROM events WHERE id = 1")
                    .fetch_one(&pool)
                    .await
                    .expect("event");
            assert_eq!(saved, (Some("Halle 7".to_string()), 2));

            assert_eq!(d21_updated_ids(&pool).await, vec![1]);
            send_invitation_core(&pool, &emit, 1, None, Some(&sender), Some(&settings))
                .await
                .expect("update send");
            assert_eq!(
                d21_recipients(&sender.rec.sent()[2..]),
                both,
                "exactly one update each"
            );
            let request =
                |member: i64, seq: i64| (member, "REQUEST".to_string(), "sent".to_string(), seq);
            assert_eq!(
                send_log_rows(&pool, 1).await,
                vec![request(1, 1), request(1, 2), request(2, 1), request(2, 2)]
            );

            // Third run: nothing is owed and nothing goes out.
            assert!(d21_updated_ids(&pool).await.is_empty());
            send_invitation_core(&pool, &emit, 1, None, Some(&sender), Some(&settings))
                .await
                .expect("third send");
            assert_eq!(sender.rec.sent().len(), 4);
        });
    }

    /// INT-11 / D-21: a member is renamed inside the recipient loop. The running
    /// send still uses the address it loaded (a change right after the send
    /// looks the same), logs under the member ID and nothing goes out twice.
    #[test]
    fn d21_update_member_during_send_no_duplicate() {
        d21_bounded(async {
            let sender = d21_send_fixture(MidSend::RenameBert).await;
            let pool = sender.pool.clone();
            let settings = unreachable_smtp_settings();
            let emit = |_: &SendProgress| {};
            let both = vec!["anna@band.de".to_string(), "bert@band.de".to_string()];

            send_invitation_core(&pool, &emit, 1, None, Some(&sender), Some(&settings))
                .await
                .expect("running send finishes");
            assert_eq!(d21_recipients(&sender.rec.sent()), both);
            let email: String = sqlx::query_scalar("SELECT email FROM members WHERE id = 2")
                .fetch_one(&pool)
                .await
                .expect("member");
            assert_eq!(email, "berta.neu@band.de", "the change was saved mid-send");
            let rows = vec![
                (1, "REQUEST".to_string(), "sent".to_string(), 1),
                (2, "REQUEST".to_string(), "sent".to_string(), 1),
            ];
            assert_eq!(send_log_rows(&pool, 1).await, rows);

            assert!(d21_updated_ids(&pool).await.is_empty());
            let second =
                send_invitation_core(&pool, &emit, 1, None, Some(&sender), Some(&settings))
                    .await
                    .expect("second send");
            assert_eq!((second.succeeded, second.failed, second.skipped), (0, 0, 2));
            assert_eq!(sender.rec.sent().len(), 2);
            assert_eq!(send_log_rows(&pool, 1).await, rows);
        });
    }

    #[test]
    fn int09_core_sends_cancel_to_removed_member() {
        block_on(async {
            let pool = mem_pool().await;
            invitation_fixture(&pool).await;
            // Cora got a REQUEST at seq 1 but is no longer assigned to the event.
            insert_member(&pool, 5, "Cora", "cora@band.de", "Musiker", 1).await;
            insert_log_row(&pool, 1, 5, 1, "REQUEST", "sent", "2026-11-26 10:00:00").await;
            let settings = unreachable_smtp_settings();
            let rec = RecordingSender::new();
            let emit = |_: &SendProgress| {};

            let r = send_invitation_core(&pool, &emit, 1, None, Some(&rec), Some(&settings))
                .await
                .expect("core runs");

            assert_eq!((r.succeeded, r.failed, r.skipped), (3, 0, 0));
            let cancels: Vec<Recorded> = rec
                .sent()
                .into_iter()
                .filter(|m| m.method == "CANCEL")
                .collect();
            assert_eq!(cancels.len(), 1);
            assert_eq!(cancels[0].to, vec!["cora@band.de".to_string()]);
        });
    }

    #[test]
    fn int09_core_failed_recipient_is_logged_failed() {
        block_on(async {
            let pool = mem_pool().await;
            invitation_fixture(&pool).await;
            let settings = unreachable_smtp_settings();
            let rec = RecordingSender::failing(&["bert@band.de"]);
            let emit = |_: &SendProgress| {};

            let r = send_invitation_core(&pool, &emit, 1, None, Some(&rec), Some(&settings))
                .await
                .expect("per-recipient failures are Ok(SendResult)");

            assert_eq!((r.succeeded, r.failed, r.skipped), (1, 1, 0));
            let sent = rec.sent();
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0].to, vec!["anna@band.de".to_string()]);
            assert_eq!(
                send_log_rows(&pool, 1).await,
                vec![
                    (1, "REQUEST".to_string(), "sent".to_string(), 1),
                    (2, "REQUEST".to_string(), "failed".to_string(), 1),
                ]
            );
        });
    }

    /// `invitation_fixture` mit dem Termin auf `sequence` 3.
    async fn invitation_fixture_at_seq_3(pool: &sqlx::SqlitePool) {
        invitation_fixture(pool).await;
        sqlx::query("UPDATE events SET sequence = 3 WHERE id = 1")
            .execute(pool)
            .await
            .expect("sequence");
    }

    /// D-39: Weicht die gezeigte `sequence` ab, geht nichts nach außen. Der
    /// Lauf ohne geteilten Transport belegt, dass vor dem ersten SMTP-Kontakt
    /// geprüft wird: der Verbindungstest gegen den unerreichbaren Server käme
    /// sonst als Fehler zurück.
    #[test]
    fn send_invitation_stale_sequence_sends_nothing() {
        block_on(async {
            let pool = mem_pool().await;
            invitation_fixture_at_seq_3(&pool).await;
            let settings = unreachable_smtp_settings();
            let rec = RecordingSender::new();
            let emitted = std::sync::Mutex::new(Vec::<SendProgress>::new());
            let emit = |p: &SendProgress| emitted.lock().unwrap().push(p.clone());

            for mailer in [Some(&rec as &dyn MailSender), None] {
                let r = send_invitation_core(&pool, &emit, 1, Some(2), mailer, Some(&settings))
                    .await
                    .expect("veralteter Stand ist kein Fehler");

                assert!(r.stale);
                assert_eq!((r.succeeded, r.failed, r.skipped), (0, 0, 0));
                assert!(r.errors.is_empty(), "{:?}", r.errors);
            }

            assert!(rec.sent().is_empty());
            assert!(emitted.lock().unwrap().is_empty());
            assert!(send_log_rows(&pool, 1).await.is_empty());
        });
    }

    #[test]
    fn send_invitation_matching_sequence_sends() {
        block_on(async {
            let pool = mem_pool().await;
            invitation_fixture_at_seq_3(&pool).await;
            let settings = unreachable_smtp_settings();
            let rec = RecordingSender::new();
            let emit = |_: &SendProgress| {};

            let r = send_invitation_core(&pool, &emit, 1, Some(3), Some(&rec), Some(&settings))
                .await
                .expect("passender Stand");

            assert!(!r.stale);
            assert_eq!((r.succeeded, r.failed, r.skipped), (2, 0, 0));
            assert_eq!(rec.sent().len(), 2);
        });
    }

    /// D-40: Voll-Sync und Sammel-Weiterleiten schicken keine Erwartung mit.
    #[test]
    fn send_invitation_without_expectation_sends() {
        block_on(async {
            let pool = mem_pool().await;
            invitation_fixture_at_seq_3(&pool).await;
            let settings = unreachable_smtp_settings();
            let rec = RecordingSender::new();
            let emit = |_: &SendProgress| {};

            let r = send_invitation_core(&pool, &emit, 1, None, Some(&rec), Some(&settings))
                .await
                .expect("ohne Erwartung");

            assert!(!r.stale);
            assert_eq!((r.succeeded, r.failed, r.skipped), (2, 0, 0));
            assert_eq!(rec.sent().len(), 2);
        });
    }

    #[test]
    fn send_invitation_cancelled_beats_stale() {
        block_on(async {
            let pool = mem_pool().await;
            insert_event(&pool, 1, "CANCELLED", 3).await;
            let settings = unreachable_smtp_settings();
            let rec = RecordingSender::new();
            let emit = |_: &SendProgress| {};

            let r =
                send_invitation_core(&pool, &emit, 1, Some(2), Some(&rec), Some(&settings)).await;

            assert!(matches!(r, Err(AppError::EventCancelled)), "{r:?}");
            assert!(rec.sent().is_empty());
        });
    }

    #[test]
    fn send_result_serializes_stale() {
        let result = SendResult {
            succeeded: 0,
            failed: 0,
            errors: Vec::new(),
            skipped: 0,
            stale: true,
        };
        let json = serde_json::to_value(&result).expect("serialize");
        assert_eq!(json["stale"], serde_json::Value::Bool(true));

        let old: SendResult =
            serde_json::from_str(r#"{"succeeded":1,"failed":0,"errors":[]}"#).expect("altes JSON");
        assert!(!old.stale);
    }

    /// D-39: Das Frontend schickt `expectedSequence`. Heißt der Parameter hier
    /// anders oder reicht eine Hülle ihn nicht weiter, liest der Kern `None`
    /// und prüft still nichts.
    #[test]
    fn send_event_invitation_names_expected_sequence() {
        let src = include_str!("mail.rs").replace("\r\n", "\n");
        let compact = |s: &str| s.split_whitespace().collect::<String>();
        for (entry, call) in [
            (
                "pub async fn send_event_invitation(",
                "send_invitation_inner(&state.db,&app,event_id,expected_sequence,",
            ),
            (
                "pub(crate) async fn send_invitation_inner(",
                "send_invitation_core(db,&emit,event_id,expected_sequence,",
            ),
        ] {
            let start = src.find(entry).expect("function present");
            let function = &src[start..];
            let function = &function[..function.find("\n}\n").expect("end of function")];
            let (signature, body) = function.split_once("{\n").expect("body");
            assert!(
                compact(signature).contains("event_id:i64,expected_sequence:Option<i64>,"),
                "{entry}: Parameter direkt hinter event_id"
            );
            assert!(
                compact(body).contains(call),
                "{entry}: expected_sequence muss weitergereicht werden"
            );
        }
    }

    /// Cancelled all-day event 1 (seq 3); Anna and Bert got a REQUEST at seq 2.
    async fn cancel_fixture(pool: &sqlx::SqlitePool) {
        insert_all_day_event(pool, 1, "CANCELLED", 3, "2026-08-01", "2026-08-01").await;
        for (id, name, email) in [(1, "Anna", "anna@band.de"), (2, "Bert", "bert@band.de")] {
            insert_member(pool, id, name, email, "Musiker", 1).await;
            insert_event_member(pool, 1, id).await;
            insert_log_row(pool, 1, id, 2, "REQUEST", "sent", "2026-11-26 10:00:00").await;
        }
    }

    #[test]
    fn int09_core_cancel_records_cancel_method() {
        block_on(async {
            let pool = mem_pool().await;
            cancel_fixture(&pool).await;
            let settings = unreachable_smtp_settings();
            let rec = RecordingSender::new();
            let emit = |_: &SendProgress| {};

            let r = send_cancel_core(&pool, &emit, 1, None, false, Some(&rec), Some(&settings))
                .await
                .expect("cancel core runs without AppHandle");

            assert_eq!((r.succeeded, r.failed, r.skipped), (2, 0, 0));
            let sent = rec.sent();
            assert_eq!(sent.len(), 2);
            assert!(sent.iter().all(|m| m.method == "CANCEL"));
            let cancel_rows: Vec<_> = send_log_rows(&pool, 1)
                .await
                .into_iter()
                .filter(|r| r.1 == "CANCEL")
                .collect();
            assert_eq!(
                cancel_rows,
                vec![
                    (1, "CANCEL".to_string(), "sent".to_string(), 3),
                    (2, "CANCEL".to_string(), "sent".to_string(), 3),
                ]
            );
        });
    }

    #[test]
    fn int09_core_cancel_failed_recipient_is_logged_failed() {
        block_on(async {
            let pool = mem_pool().await;
            cancel_fixture(&pool).await;
            let settings = unreachable_smtp_settings();
            let rec = RecordingSender::failing(&["bert@band.de"]);
            let emit = |_: &SendProgress| {};

            let r = send_cancel_core(&pool, &emit, 1, None, false, Some(&rec), Some(&settings))
                .await
                .expect("per-recipient failures are Ok(SendResult)");

            assert_eq!((r.succeeded, r.failed, r.skipped), (1, 1, 0));
            assert_eq!(rec.sent().len(), 1);
            let cancel_rows: Vec<_> = send_log_rows(&pool, 1)
                .await
                .into_iter()
                .filter(|r| r.1 == "CANCEL")
                .collect();
            assert_eq!(
                cancel_rows,
                vec![
                    (1, "CANCEL".to_string(), "sent".to_string(), 3),
                    (2, "CANCEL".to_string(), "failed".to_string(), 3),
                ]
            );
        });
    }

    // ----- INT-08 / D-19: a partly failed CANCEL is retried by the next sync -----

    /// CANCELLED event 1 (type Gig, seq 3) with Anna, Bert and Cora, each
    /// holding a sent REQUEST at seq 2.
    async fn int08_cancel_fixture(pool: &sqlx::SqlitePool) {
        insert_event(pool, 1, "CANCELLED", 3).await;
        sqlx::query("UPDATE events SET event_type = 'Gig' WHERE id = 1")
            .execute(pool)
            .await
            .expect("set event type");
        for (id, name, email) in [
            (1, "Anna", "anna@band.de"),
            (2, "Bert", "bert@band.de"),
            (3, "Cora", "cora@band.de"),
        ] {
            insert_member(pool, id, name, email, "Musiker", 1).await;
            insert_event_member(pool, 1, id).await;
            insert_log_row(pool, 1, id, 2, "REQUEST", "sent", "2026-11-26 10:00:00").await;
        }
    }

    /// The seam selector -> `send_cancel_core` -> selector: one recipient of
    /// three fails, the event stays selected and only that recipient is
    /// served by the retry; afterwards it drops out of the selection.
    #[test]
    fn int08_partial_cancel_retried_next_sync() {
        block_on(async {
            let pool = mem_pool().await;
            int08_cancel_fixture(&pool).await;
            let types = vec!["gig".to_string()];
            let settings = unreachable_smtp_settings();
            let emit = |_: &SendProgress| {};

            let ids = crate::commands::sync::select_cancelled_mail_event_ids(&pool, &types)
                .await
                .expect("select 1");
            assert!(ids.contains(&1), "(1) owed CANCEL must be selected");

            let failing = RecordingSender::failing(&["bert@band.de"]);
            let r = send_cancel_core(
                &pool,
                &emit,
                1,
                None,
                false,
                Some(&failing),
                Some(&settings),
            )
            .await
            .expect("first run");
            assert_eq!(
                (r.succeeded, r.failed, r.skipped),
                (2, 1, 0),
                "(2) Bert fails"
            );

            let ids = crate::commands::sync::select_cancelled_mail_event_ids(&pool, &types)
                .await
                .expect("select 2");
            assert!(
                ids.contains(&1),
                "(3) a partly failed CANCEL must stay selected for the next sync"
            );

            let ok = RecordingSender::new();
            let r = send_cancel_core(&pool, &emit, 1, None, false, Some(&ok), Some(&settings))
                .await
                .expect("retry run");
            let sent = ok.sent();
            assert_eq!(sent.len(), 1, "(4) only the failed recipient is served");
            assert_eq!(sent[0].method, "CANCEL");
            assert_eq!(sent[0].to, vec!["bert@band.de".to_string()]);
            assert_eq!((r.succeeded, r.failed, r.skipped), (1, 0, 2), "(4) counts");

            let ids = crate::commands::sync::select_cancelled_mail_event_ids(&pool, &types)
                .await
                .expect("select 3");
            assert!(
                !ids.contains(&1),
                "(5) fully served event must not be selected again"
            );
        });
    }

    /// D-18/D-19: all recipients hold a sent CANCEL; the sequence is bumped
    /// again afterwards (e.g. a later edit). The event is not selected again and
    /// the core sends nothing, everyone counts as skipped.
    #[test]
    fn int08_done_cancel_rebump_sends_nothing() {
        block_on(async {
            let pool = mem_pool().await;
            int08_cancel_fixture(&pool).await;
            for id in [1, 2, 3] {
                insert_log_row(&pool, 1, id, 3, "CANCEL", "sent", "2026-11-26 11:00:00").await;
            }
            sqlx::query("UPDATE events SET sequence = 4 WHERE id = 1")
                .execute(&pool)
                .await
                .expect("re-bump");

            let ids =
                crate::commands::sync::select_cancelled_mail_event_ids(&pool, &["gig".to_string()])
                    .await
                    .expect("select");
            assert!(!ids.contains(&1), "done CANCELs must not be selected again");

            let settings = unreachable_smtp_settings();
            let rec = RecordingSender::new();
            let emit = |_: &SendProgress| {};
            let r = send_cancel_core(&pool, &emit, 1, None, false, Some(&rec), Some(&settings))
                .await
                .expect("core runs");
            assert!(rec.sent().is_empty(), "no second CANCEL");
            assert_eq!((r.succeeded, r.failed, r.skipped), (0, 0, 3));
        });
    }

    // ----- INT-06: display names with special characters (D-14, D-15) -----

    /// Name classes that broke the free-text mailbox parse: comma, `@`, round
    /// brackets, double quote, colon, semicolon, and all of them combined.
    const INT06_NAMES: [&str; 7] = [
        "Müller, Hans",
        "Hans (Gitarre)",
        "A@B",
        "Re: Band",
        "a;b",
        "Say \"Hi\"",
        "Müller, Hans (Bass) \"Mü\": a;b@c",
    ];

    /// Every member name of the table goes out as typed: the typed `To:` header
    /// carries the exact name and the address, the envelope is untouched.
    #[test]
    fn int06_core_member_name_special_chars() {
        block_on(async {
            let pool = mem_pool().await;
            insert_event(&pool, 1, "CONFIRMED", 1).await;
            for (i, name) in INT06_NAMES.iter().enumerate() {
                let id = i as i64 + 1;
                insert_member(&pool, id, name, &format!("m{id}@band.de"), "Musiker", 1).await;
                insert_event_member(&pool, 1, id).await;
            }
            let settings = unreachable_smtp_settings();
            let rec = RecordingSender::new();
            let emit = |_: &SendProgress| {};

            let r = send_invitation_core(&pool, &emit, 1, None, Some(&rec), Some(&settings))
                .await
                .expect("core runs");

            assert_eq!(
                (r.succeeded, r.failed),
                (INT06_NAMES.len(), 0),
                "every special-character name must be sent (succeeded, failed)"
            );
            let sent = rec.sent();
            for (i, name) in INT06_NAMES.iter().enumerate() {
                let addr = format!("m{}@band.de", i + 1);
                let m = sent
                    .iter()
                    .find(|m| m.to == vec![addr.clone()])
                    .unwrap_or_else(|| panic!("no message to {addr} for name {name:?}"));
                assert_eq!(
                    m.to_mailbox,
                    Some((Some(name.to_string()), addr.clone())),
                    "typed To: header must carry the exact name {name:?}"
                );
            }
        });
    }

    /// Same for the organizer name in `From:`. One fresh pool per name: on the
    /// same event at an unchanged sequence the duplicate guard would skip every
    /// run after the first, because the REQUEST for it was already sent.
    #[test]
    fn int06_core_organizer_name_special_chars() {
        for name in INT06_NAMES {
            block_on(async {
                let pool = mem_pool().await;
                insert_event(&pool, 1, "CONFIRMED", 1).await;
                insert_member(&pool, 1, "Anna", "anna@band.de", "Musiker", 1).await;
                insert_event_member(&pool, 1, 1).await;
                let mut settings = unreachable_smtp_settings();
                settings.organizer_name = name.to_string();
                let rec = RecordingSender::new();
                let emit = |_: &SendProgress| {};

                let r = send_invitation_core(&pool, &emit, 1, None, Some(&rec), Some(&settings))
                    .await
                    .expect("core runs");

                assert_eq!(
                    (r.succeeded, r.failed),
                    (1, 0),
                    "organizer name {name:?} must not break the send (succeeded, failed)"
                );
                let sent = rec.sent();
                assert_eq!(sent.len(), 1, "exactly one message for {name:?}");
                assert_eq!(
                    sent[0].from_mailbox,
                    Some((Some(name.to_string()), "band@example.com".to_string())),
                    "typed From: header must carry the exact organizer name {name:?}"
                );
            });
        }
    }

    /// An empty or whitespace-only name yields no display name at all (an empty
    /// one would render as `""` in the header); the address is trimmed.
    #[test]
    fn int06_build_mailbox_empty_name_has_no_display_name() {
        for name in ["", "   ", "\r\n"] {
            let m = build_mailbox(name, "a@b.de").expect("valid address");
            assert_eq!(m.name, None, "name {name:?} must give no display name");
            assert_eq!(m.email.to_string(), "a@b.de");
        }
        let m = build_mailbox("Anna", " a@b.de ").expect("address is trimmed");
        assert_eq!(m.name.as_deref(), Some("Anna"));
        assert_eq!(m.email.to_string(), "a@b.de");
    }

    #[test]
    fn int06_build_mailbox_invalid_address_is_address_error() {
        let r = build_mailbox("Anna", "kein-at");
        assert!(
            matches!(r, Err(AppError::Address(_))),
            "an invalid address must stay an AppError::Address, got {r:?}"
        );
    }

    /// The cancel path goes through the same `build_mime_email`: a recipient and
    /// an organizer with special characters in their names still get the CANCEL.
    #[test]
    fn int06_cancel_core_special_chars() {
        block_on(async {
            let pool = mem_pool().await;
            insert_all_day_event(&pool, 1, "CANCELLED", 3, "2026-08-01", "2026-08-01").await;
            insert_member(
                &pool,
                1,
                "Müller, Hans (Bass)",
                "hans@band.de",
                "Musiker",
                1,
            )
            .await;
            insert_event_member(&pool, 1, 1).await;
            insert_log_row(&pool, 1, 1, 2, "REQUEST", "sent", "2026-11-26 10:00:00").await;
            let mut settings = unreachable_smtp_settings();
            settings.organizer_name = "Re: Band".to_string();
            let rec = RecordingSender::new();
            let emit = |_: &SendProgress| {};

            let r = send_cancel_core(&pool, &emit, 1, None, false, Some(&rec), Some(&settings))
                .await
                .expect("cancel core runs");

            assert_eq!((r.succeeded, r.failed), (1, 0), "(succeeded, failed)");
            let sent = rec.sent();
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0].method, "CANCEL");
            assert_eq!(
                sent[0].to_mailbox,
                Some((
                    Some("Müller, Hans (Bass)".to_string()),
                    "hans@band.de".to_string()
                ))
            );
            assert_eq!(
                sent[0].from_mailbox,
                Some((Some("Re: Band".to_string()), "band@example.com".to_string()))
            );
        });
    }

    /// A member name carrying CR LF and a header line does not add a header:
    /// the message goes out and no wire line starts with `Bcc:`.
    #[test]
    fn int06_crlf_payload_adds_no_header_line() {
        block_on(async {
            let pool = mem_pool().await;
            insert_event(&pool, 1, "CONFIRMED", 1).await;
            insert_member(
                &pool,
                1,
                "Anna\r\nBcc: evil@x.de",
                "anna@band.de",
                "Musiker",
                1,
            )
            .await;
            insert_event_member(&pool, 1, 1).await;
            let settings = unreachable_smtp_settings();
            let rec = RecordingSender::new();
            let emit = |_: &SendProgress| {};

            let r = send_invitation_core(&pool, &emit, 1, None, Some(&rec), Some(&settings))
                .await
                .expect("core runs");

            assert_eq!((r.succeeded, r.failed), (1, 0), "(succeeded, failed)");
            let sent = rec.sent();
            assert_eq!(sent.len(), 1);
            assert!(
                !sent[0]
                    .wire
                    .split("\r\n")
                    .any(|l| l.to_ascii_lowercase().starts_with("bcc:")),
                "no Bcc header line may be injected via the display name"
            );
            assert_eq!(sent[0].to, vec!["anna@band.de".to_string()]);
        });
    }

    // ----- INT-05: exactly one CANCEL per removal (D-05, D-06, D-18) -----

    /// Event 1 (CONFIRMED, seq 1) with Anna (1) and Bert (2), both assigned and
    /// both already holding a sent REQUEST at seq 1.
    async fn int05_fixture(pool: &sqlx::SqlitePool) {
        insert_event(pool, 1, "CONFIRMED", 1).await;
        for (id, name, email) in [(1, "Anna", "anna@band.de"), (2, "Bert", "bert@band.de")] {
            insert_member(pool, id, name, email, "Musiker", 1).await;
            insert_event_member(pool, 1, id).await;
            insert_log_row(pool, 1, id, 1, "REQUEST", "sent", "2026-11-26 10:00:00").await;
        }
    }

    /// Remove `member_id` from the event (what the UI does on "austragen").
    async fn int05_unassign(pool: &sqlx::SqlitePool, member_id: i64) {
        sqlx::query("DELETE FROM event_members WHERE event_id = 1 AND member_id = ?")
            .bind(member_id)
            .execute(pool)
            .await
            .expect("unassign member");
    }

    async fn int05_set_sequence(pool: &sqlx::SqlitePool, seq: i64) {
        sqlx::query("UPDATE events SET sequence = ? WHERE id = 1")
            .bind(seq)
            .execute(pool)
            .await
            .expect("set sequence");
    }

    /// One invitation-core run against `settings`; returns the result and the
    /// messages the fake transport accepted.
    async fn int05_run_invitation(
        pool: &sqlx::SqlitePool,
        sender: &RecordingSender,
    ) -> (SendResult, Vec<Recorded>) {
        let settings = unreachable_smtp_settings();
        let emit = |_: &SendProgress| {};
        let r = send_invitation_core(pool, &emit, 1, None, Some(sender), Some(&settings))
            .await
            .expect("invitation core runs");
        (r, sender.sent())
    }

    fn int05_count(sent: &[Recorded], method: &str, addr: &str) -> usize {
        sent.iter()
            .filter(|m| m.method == method && m.to == vec![addr.to_string()])
            .count()
    }

    async fn int05_cancel_rows_for(pool: &sqlx::SqlitePool, member_id: i64, status: &str) -> usize {
        send_log_rows(pool, 1)
            .await
            .into_iter()
            .filter(|r| r.0 == member_id && r.1 == "CANCEL" && r.2 == status)
            .count()
    }

    /// Scenario (a) / ROADMAP SC1: a delivered CANCEL stays delivered across
    /// later sequence bumps.
    #[test]
    fn int05_no_second_cancel_after_sequence_bump() {
        block_on(async {
            let pool = mem_pool().await;
            int05_fixture(&pool).await;
            int05_unassign(&pool, 1).await;
            int05_set_sequence(&pool, 2).await;

            let rec1 = RecordingSender::new();
            let (_, sent1) = int05_run_invitation(&pool, &rec1).await;
            assert_eq!(
                int05_count(&sent1, "CANCEL", "anna@band.de"),
                1,
                "run 1 sends exactly one CANCEL to the removed member"
            );

            int05_set_sequence(&pool, 3).await;
            let rec2 = RecordingSender::new();
            let (_, sent2) = int05_run_invitation(&pool, &rec2).await;
            assert_eq!(
                int05_count(&sent2, "CANCEL", "anna@band.de"),
                0,
                "run 2 (after a sequence bump) must not repeat the CANCEL"
            );
            assert_eq!(
                int05_count(&sent2, "REQUEST", "bert@band.de"),
                1,
                "Bert still gets his REQUEST update"
            );
            assert_eq!(int05_cancel_rows_for(&pool, 1, "sent").await, 1);
        });
    }

    /// D-18: cancelling the event later does not send the removed member a
    /// second CANCEL; the remaining member gets theirs.
    #[test]
    fn int05_cancel_after_removal() {
        block_on(async {
            let pool = mem_pool().await;
            int05_fixture(&pool).await;
            int05_unassign(&pool, 1).await;
            int05_set_sequence(&pool, 2).await;
            let rec1 = RecordingSender::new();
            int05_run_invitation(&pool, &rec1).await;

            let settings = unreachable_smtp_settings();
            let rec = RecordingSender::new();
            let emit = |_: &SendProgress| {};
            let r = send_cancel_core(&pool, &emit, 1, None, true, Some(&rec), Some(&settings))
                .await
                .expect("cancel core runs");

            let sent = rec.sent();
            assert_eq!(
                sent.len(),
                1,
                "only Bert gets a CANCEL, got messages to {:?}",
                sent.iter().map(|m| m.to.clone()).collect::<Vec<_>>()
            );
            assert_eq!(sent[0].method, "CANCEL");
            assert_eq!(sent[0].to, vec!["bert@band.de".to_string()]);
            assert_eq!((r.succeeded, r.skipped), (1, 1));
            let status: String = sqlx::query_scalar("SELECT status FROM events WHERE id = 1")
                .fetch_one(&pool)
                .await
                .expect("event status");
            assert_eq!(status, "CANCELLED");
        });
    }

    /// A member whose CANCEL is already delivered is neither a recipient nor
    /// counted as skipped by the invitation core (the selection drops them).
    #[test]
    fn int05_done_cancel_is_not_a_recipient() {
        block_on(async {
            let pool = mem_pool().await;
            insert_event(&pool, 1, "CONFIRMED", 3).await;
            insert_member(&pool, 1, "Anna", "anna@band.de", "Musiker", 1).await;
            // Anna: invited at seq 1, cancelled at seq 2, no longer assigned.
            insert_log_row(&pool, 1, 1, 1, "REQUEST", "sent", "2026-11-26 10:00:00").await;
            insert_log_row(&pool, 1, 1, 2, "CANCEL", "sent", "2026-11-26 11:00:00").await;

            let settings = unreachable_smtp_settings();
            let rec = RecordingSender::new();
            let emitted = std::sync::Mutex::new(Vec::<SendProgress>::new());
            let emit = |p: &SendProgress| emitted.lock().unwrap().push(p.clone());
            let r = send_invitation_core(&pool, &emit, 1, None, Some(&rec), Some(&settings))
                .await
                .expect("invitation core runs");

            assert_eq!(
                (r.succeeded, r.failed, r.skipped),
                (0, 0, 0),
                "a done CANCEL is not selected, so it is not even skipped"
            );
            assert!(rec.sent().is_empty());
            assert!(emitted.lock().unwrap().is_empty());
        });
    }

    /// Scenario (b): removed -> CANCEL, re-invited -> REQUEST, removed again ->
    /// exactly one more CANCEL, and no further one afterwards.
    #[test]
    fn int05_reentry_gets_exactly_one_more_cancel() {
        block_on(async {
            let pool = mem_pool().await;
            int05_fixture(&pool).await;
            int05_unassign(&pool, 1).await;
            int05_set_sequence(&pool, 2).await;
            let (_, sent) = int05_run_invitation(&pool, &RecordingSender::new()).await;
            assert_eq!(int05_count(&sent, "CANCEL", "anna@band.de"), 1);

            // Re-assigned: she gets a REQUEST again.
            insert_event_member(&pool, 1, 1).await;
            int05_set_sequence(&pool, 3).await;
            let (_, sent) = int05_run_invitation(&pool, &RecordingSender::new()).await;
            assert_eq!(int05_count(&sent, "REQUEST", "anna@band.de"), 1);
            assert_eq!(int05_count(&sent, "CANCEL", "anna@band.de"), 0);

            // Removed again: exactly one more CANCEL.
            int05_unassign(&pool, 1).await;
            int05_set_sequence(&pool, 4).await;
            let (_, sent) = int05_run_invitation(&pool, &RecordingSender::new()).await;
            assert_eq!(
                int05_count(&sent, "CANCEL", "anna@band.de"),
                1,
                "the second removal is owed one CANCEL"
            );

            int05_set_sequence(&pool, 5).await;
            let (_, sent) = int05_run_invitation(&pool, &RecordingSender::new()).await;
            assert_eq!(int05_count(&sent, "CANCEL", "anna@band.de"), 0);
            assert_eq!(int05_cancel_rows_for(&pool, 1, "sent").await, 2);
        });
    }

    /// Re-assigned and removed again BEFORE the next send: she never got the
    /// new REQUEST, so no second CANCEL is owed.
    #[test]
    fn int05_reentry_removed_before_send_gets_no_cancel() {
        block_on(async {
            let pool = mem_pool().await;
            int05_fixture(&pool).await;
            int05_unassign(&pool, 1).await;
            int05_set_sequence(&pool, 2).await;
            int05_run_invitation(&pool, &RecordingSender::new()).await;

            insert_event_member(&pool, 1, 1).await;
            int05_set_sequence(&pool, 3).await;
            int05_unassign(&pool, 1).await;
            int05_set_sequence(&pool, 4).await;

            let (_, sent) = int05_run_invitation(&pool, &RecordingSender::new()).await;
            assert_eq!(
                sent.iter()
                    .filter(|m| m.to == vec!["anna@band.de".to_string()])
                    .count(),
                0,
                "no message to Anna at all"
            );
            assert_eq!(int05_cancel_rows_for(&pool, 1, "sent").await, 1);
        });
    }

    /// A failed CANCEL does not end the obligation; the next run retries.
    #[test]
    fn int05_failed_cancel_keeps_obligation() {
        block_on(async {
            let pool = mem_pool().await;
            int05_fixture(&pool).await;
            int05_unassign(&pool, 1).await;
            int05_set_sequence(&pool, 2).await;

            let failing = RecordingSender::failing(&["anna@band.de"]);
            let (r, sent) = int05_run_invitation(&pool, &failing).await;
            assert_eq!(int05_count(&sent, "CANCEL", "anna@band.de"), 0);
            assert!(r.failed >= 1);
            assert_eq!(int05_cancel_rows_for(&pool, 1, "failed").await, 1);
            assert_eq!(int05_cancel_rows_for(&pool, 1, "sent").await, 0);

            let (_, sent) = int05_run_invitation(&pool, &RecordingSender::new()).await;
            assert_eq!(
                int05_count(&sent, "CANCEL", "anna@band.de"),
                1,
                "the retry delivers the CANCEL"
            );
            assert_eq!(int05_cancel_rows_for(&pool, 1, "sent").await, 1);
        });
    }

    /// D-01 (old phase) stays: an inactive removed member still gets the CANCEL.
    #[test]
    fn int05_inactive_removed_member_still_gets_cancel() {
        block_on(async {
            let pool = mem_pool().await;
            int05_fixture(&pool).await;
            int05_unassign(&pool, 1).await;
            sqlx::query("UPDATE members SET active = 0 WHERE id = 1")
                .execute(&pool)
                .await
                .expect("deactivate member");
            int05_set_sequence(&pool, 2).await;

            let (_, sent) = int05_run_invitation(&pool, &RecordingSender::new()).await;
            assert_eq!(int05_count(&sent, "CANCEL", "anna@band.de"), 1);
        });
    }

    /// D-05: the last sent row is picked by highest `id`, not by `sent_at`;
    /// failed rows are invisible.
    #[test]
    fn int05_last_sent_method_picks_highest_id() {
        block_on(async {
            let pool = mem_pool().await;
            insert_event(&pool, 1, "CONFIRMED", 1).await;
            insert_member(&pool, 1, "Anna", "anna@band.de", "Musiker", 1).await;
            insert_member(&pool, 2, "Bert", "bert@band.de", "Musiker", 1).await;
            let ts = "2026-11-26 10:00:00";
            // Anna: REQUEST then CANCEL within the same second -> CANCEL (id wins).
            insert_log_row(&pool, 1, 1, 1, "REQUEST", "sent", ts).await;
            insert_log_row(&pool, 1, 1, 2, "CANCEL", "sent", ts).await;
            // Bert: only failed rows -> None.
            insert_log_row(&pool, 1, 2, 1, "REQUEST", "failed", ts).await;
            insert_log_row(&pool, 1, 2, 1, "CANCEL", "failed", ts).await;

            assert_eq!(
                last_sent_method(&pool, 1, 1).await.unwrap().as_deref(),
                Some("CANCEL")
            );
            assert_eq!(last_sent_method(&pool, 1, 2).await.unwrap(), None);
            // A later sent REQUEST with an EARLIER sent_at still wins by id.
            insert_log_row(&pool, 1, 1, 3, "REQUEST", "sent", "2026-11-26 09:00:00").await;
            assert_eq!(
                last_sent_method(&pool, 1, 1).await.unwrap().as_deref(),
                Some("REQUEST")
            );
        });
    }

    /// T-09-02: the recording fake lives in `mod tests` only. The needles are
    /// assembled with `concat!` so this test never matches its own source.
    #[test]
    fn int09_no_test_items_in_production_part() {
        let src = include_str!("mail.rs").replace("\r\n", "\n");
        let first_marker = src
            .find(concat!("#[cfg(", "test)]"))
            .expect("test module marker");
        let module_marker = src
            .find(concat!("#[cfg(", "test)]\nmod ", "tests"))
            .expect("tests module marker");
        assert_eq!(
            first_marker, module_marker,
            "no cfg-gated item may precede the tests module"
        );
        let prod = &src[..first_marker];
        assert!(
            prod.contains(concat!("pub(crate) trait ", "MailSender")),
            "production half must hold the trait (test would be vacuous otherwise)"
        );
        assert!(!prod.contains(concat!("Recording", "Sender")));
        assert!(!prod.contains(concat!("struct ", "Recorded")));
    }

    // ----- MAIL-06 on the production cancel path (skipped + total + progress) -----

    #[test]
    fn mail06_send_cancel_core_reports_skipped_and_correct_total() {
        block_on(async {
            let pool = mem_pool().await;
            insert_all_day_event(&pool, 1, "CANCELLED", 3, "2026-08-01", "2026-08-01").await;
            for (id, name, email) in [
                (1, "Anna", "anna@band.de"),
                (2, "Bert", "bert@band.de"),
                (3, "Cora", "cora@band.de"),
            ] {
                insert_member(&pool, id, name, email, "Musiker", 1).await;
                insert_event_member(&pool, 1, id).await;
                insert_log_row(&pool, 1, id, 2, "REQUEST", "sent", "2026-11-26 10:00:00").await;
            }
            // Anna already got the CANCEL at the current sequence -> skipped.
            insert_log_row(&pool, 1, 1, 3, "CANCEL", "sent", "2026-11-26 11:00:00").await;

            let settings = unreachable_smtp_settings();
            let mailer = build_mailer(&settings).expect("mailer (no connection yet)");
            let emitted = std::sync::Mutex::new(Vec::<SendProgress>::new());
            let emit = |p: &SendProgress| emitted.lock().unwrap().push(p.clone());

            let r = send_cancel_core(&pool, &emit, 1, None, false, Some(&mailer), Some(&settings))
                .await
                .expect("per-recipient SMTP failures are Ok(SendResult)");

            // Bert + Cora are attempted (refused connection -> failed), Anna skipped.
            assert_eq!((r.succeeded, r.failed, r.skipped), (0, 2, 1));
            let ev = emitted.lock().unwrap();
            assert_eq!(ev.len(), 2, "one progress per processed recipient");
            assert!(ev.iter().all(|p| p.event_id == 1 && p.total == 2));
            assert_eq!(
                ev.iter().map(|p| p.current).collect::<Vec<_>>(),
                vec![1, 2],
                "current reaches total exactly once, never beyond"
            );
        });
    }

    #[test]
    fn mail06_send_cancel_core_all_up_to_date_emits_no_progress() {
        block_on(async {
            let pool = mem_pool().await;
            insert_all_day_event(&pool, 1, "CANCELLED", 3, "2026-08-01", "2026-08-01").await;
            insert_member(&pool, 1, "Anna", "anna@band.de", "Musiker", 1).await;
            insert_event_member(&pool, 1, 1).await;
            insert_log_row(&pool, 1, 1, 2, "REQUEST", "sent", "2026-11-26 10:00:00").await;
            insert_log_row(&pool, 1, 1, 3, "CANCEL", "sent", "2026-11-26 11:00:00").await;

            let settings = unreachable_smtp_settings();
            let mailer = build_mailer(&settings).expect("mailer (no connection yet)");
            let emitted = std::sync::Mutex::new(Vec::<SendProgress>::new());
            let emit = |p: &SendProgress| emitted.lock().unwrap().push(p.clone());

            let r = send_cancel_core(&pool, &emit, 1, None, false, Some(&mailer), Some(&settings))
                .await
                .expect("all up to date is Ok");

            assert_eq!((r.succeeded, r.failed, r.skipped), (0, 0, 1));
            assert!(
                emitted.lock().unwrap().is_empty(),
                "no dangling 0/0 progress event"
            );
        });
    }

    // ----- MAIL-10: every send_progress payload carries event_id -----

    #[test]
    fn mail10_send_progress_serializes_event_id() {
        let v = serde_json::to_value(SendProgress::new(42, 1, 3, "Anna", true))
            .expect("serialize SendProgress");
        assert_eq!(v["event_id"], 42, "snake_case key event_id expected: {v}");
        assert_eq!(v["current"], 1);
        assert_eq!(v["total"], 3);
        assert_eq!(v["member_name"], "Anna");
        assert_eq!(v["success"], true);
    }

    /// Seam guard: the constructor test above stays green if an emit site builds
    /// the struct literal itself and forgets `event_id`. In the production
    /// source only the struct definition and `impl` may spell `SendProgress {`.
    #[test]
    fn mail10_no_send_progress_literal_outside_constructor() {
        let src = include_str!("mail.rs");
        let prod = &src[..src.find("#[cfg(test)]").expect("test module marker")];
        let hits: Vec<&str> = prod
            .lines()
            .filter(|l| l.contains("SendProgress {"))
            .map(str::trim)
            .collect();
        assert_eq!(
            hits,
            vec!["pub struct SendProgress {", "impl SendProgress {"],
            "emit sites must go through SendProgress::new"
        );
    }

    // ----- MAIL-06: partition recipients up front (skipped + correct total) -----

    /// Seed event 1 (sequence 2) with members 1..=3; member 1 already received a
    /// REQUEST at the current sequence.
    async fn seed_three_recipients_one_sent(pool: &sqlx::SqlitePool) {
        insert_event(pool, 1, "CONFIRMED", 2).await;
        for (id, name, email) in [
            (1, "Anna", "anna@band.de"),
            (2, "Bert", "bert@band.de"),
            (3, "Cora", "cora@band.de"),
        ] {
            insert_member(pool, id, name, email, "Musiker", 1).await;
            insert_event_member(pool, 1, id).await;
        }
        insert_log_row(pool, 1, 1, 2, "REQUEST", "sent", "2026-11-26 10:00:00").await;
    }

    #[test]
    fn mail06_partition_counts_skipped() {
        block_on(async {
            let pool = mem_pool().await;
            seed_three_recipients_one_sent(&pool).await;

            let (to_send, skipped, guard_failed) =
                partition_recipients(&pool, 1, 2, "REQUEST", &[1i64, 2, 3], |m| *m).await;

            // 2 sent + 1 skipped -> total (to_send + guard_failed) is 2, not 3.
            assert_eq!(to_send, vec![2, 3]);
            assert_eq!(skipped, 1);
            assert!(guard_failed.is_empty());
            assert_eq!(to_send.len() + guard_failed.len(), 2);

            // A higher sequence invalidates the earlier send: nobody is skipped.
            let (to_send, skipped, guard_failed) =
                partition_recipients(&pool, 1, 3, "REQUEST", &[1i64, 2, 3], |m| *m).await;
            assert_eq!((to_send.len(), skipped, guard_failed.len()), (3, 0, 0));

            // Everybody up to date: boundary — nothing to send, nothing failed.
            insert_log_row(&pool, 1, 2, 2, "REQUEST", "sent", "2026-11-26 10:00:01").await;
            insert_log_row(&pool, 1, 3, 2, "REQUEST", "sent", "2026-11-26 10:00:02").await;
            let (to_send, skipped, guard_failed) =
                partition_recipients(&pool, 1, 2, "REQUEST", &[1i64, 2, 3], |m| *m).await;
            assert_eq!((to_send.len(), skipped, guard_failed.len()), (0, 3, 0));
        });
    }

    #[test]
    fn mail06_partition_guard_error_is_failed() {
        block_on(async {
            let pool = mem_pool().await;
            pool.close().await;

            let (to_send, skipped, guard_failed) =
                partition_recipients(&pool, 1, 2, "REQUEST", &[1i64, 2, 3], |m| *m).await;

            // Fail-closed: never sent, never skipped — all three count as failed.
            assert!(to_send.is_empty());
            assert_eq!(skipped, 0);
            assert_eq!(guard_failed.len(), 3);
            for (_, msg) in &guard_failed {
                assert!(
                    msg.starts_with("Versandstatus konnte nicht geprüft werden"),
                    "German error text expected, got {msg:?}"
                );
            }
        });
    }

    #[test]
    fn mail06_partition_empty() {
        block_on(async {
            let pool = mem_pool().await;
            let none: [i64; 0] = [];
            let (to_send, skipped, guard_failed) =
                partition_recipients(&pool, 1, 2, "REQUEST", &none, |m| *m).await;
            assert!(to_send.is_empty());
            assert_eq!(skipped, 0);
            assert!(guard_failed.is_empty());
        });
    }

    #[test]
    fn mail06_send_result_deserializes_without_skipped() {
        let r: SendResult = serde_json::from_str(r#"{"succeeded":2,"failed":1,"errors":["x"]}"#)
            .expect("old payload without skipped must still deserialize");
        assert_eq!((r.succeeded, r.failed, r.skipped), (2, 1, 0));
        let v = serde_json::to_value(&r).expect("serialize");
        assert_eq!(v["skipped"], 0, "skipped is always serialized: {v}");
    }

    // ----- MAIL-07: same-second log rows resolve to the highest id -----

    #[test]
    fn mail07_same_second_rows_pick_highest_id() {
        block_on(async {
            let pool = mem_pool().await;
            insert_event(&pool, 1, "CONFIRMED", 1).await;
            insert_event(&pool, 2, "CONFIRMED", 1).await;
            insert_member(&pool, 1, "Anna", "anna@band.de", "member", 1).await;
            insert_event_member(&pool, 1, 1).await;
            insert_event_member(&pool, 2, 1).await;

            let ts = "2026-11-26 10:00:00";
            // Event 1: failed first (lower id), then sent (higher id) -> sent.
            insert_log_row(&pool, 1, 1, 1, "REQUEST", "failed", ts).await;
            insert_log_row(&pool, 1, 1, 1, "REQUEST", "sent", ts).await;
            // Event 2: reversed insert order -> failed.
            insert_log_row(&pool, 2, 1, 1, "REQUEST", "sent", ts).await;
            insert_log_row(&pool, 2, 1, 1, "REQUEST", "failed", ts).await;

            let s1 = get_event_send_status_inner(&pool, 1)
                .await
                .expect("status 1");
            assert_eq!(s1.recipients[0].status, "sent");
            let s2 = get_event_send_status_inner(&pool, 2)
                .await
                .expect("status 2");
            assert_eq!(s2.recipients[0].status, "failed");

            // Same tiebreak in the batch query.
            let batch = get_send_statuses_batch_inner(&pool, vec![1, 2])
                .await
                .expect("batch");
            assert_eq!(batch[&1].recipients[0].status, "sent");
            assert_eq!(batch[&2].recipients[0].status, "failed");
        });
    }

    // ----- WR-01 (Phase 05 review): has_sent_request mirrors the cancel paths -----

    /// Single + batch variant must agree; asserts both for the given event.
    async fn assert_has_sent_request(pool: &sqlx::SqlitePool, event_id: i64, expected: bool) {
        let single = get_event_send_status_inner(pool, event_id)
            .await
            .expect("single status");
        assert_eq!(
            single.has_sent_request, expected,
            "single, event {event_id}"
        );
        let batch = get_send_statuses_batch_inner(pool, vec![event_id])
            .await
            .expect("batch status");
        assert_eq!(
            batch[&event_id].has_sent_request, expected,
            "batch, event {event_id}"
        );
    }

    #[test]
    fn wr01_has_sent_request_only_with_sent_request_row() {
        block_on(async {
            let pool = mem_pool().await;
            insert_event(&pool, 1, "CONFIRMED", 1).await; // nothing logged
            insert_event(&pool, 2, "CONFIRMED", 1).await; // failed REQUEST only
            insert_event(&pool, 3, "CONFIRMED", 1).await; // sent CANCEL only
            insert_event(&pool, 4, "CONFIRMED", 1).await; // sent REQUEST
            insert_member(&pool, 1, "Anna", "anna@band.de", "member", 1).await;
            for e in 1..=4 {
                insert_event_member(&pool, e, 1).await;
            }
            let ts = "2026-11-26 10:00:00";
            insert_log_row(&pool, 2, 1, 1, "REQUEST", "failed", ts).await;
            insert_log_row(&pool, 3, 1, 1, "CANCEL", "sent", ts).await;
            insert_log_row(&pool, 4, 1, 1, "REQUEST", "sent", ts).await;

            assert_has_sent_request(&pool, 1, false).await;
            assert_has_sent_request(&pool, 2, false).await;
            assert_has_sent_request(&pool, 3, false).await;
            assert_has_sent_request(&pool, 4, true).await;
        });
    }

    #[test]
    fn wr01_has_sent_request_survives_removed_deactivated_and_failed_latest() {
        block_on(async {
            let pool = mem_pool().await;
            insert_member(&pool, 1, "Anna", "anna@band.de", "member", 1).await;
            insert_member(&pool, 2, "Bert", "bert@band.de", "member", 0).await;
            // Event 1: invited member Anna was removed from the event afterwards,
            // Bert (never invited) is the only current assignee.
            insert_event(&pool, 1, "CONFIRMED", 1).await;
            insert_event_member(&pool, 1, 2).await;
            insert_log_row(&pool, 1, 1, 1, "REQUEST", "sent", "2026-11-26 10:00:00").await;
            // Event 2: invited member is deactivated (filtered from `recipients`).
            insert_event(&pool, 2, "CONFIRMED", 1).await;
            insert_event_member(&pool, 2, 2).await;
            insert_log_row(&pool, 2, 2, 1, "REQUEST", "sent", "2026-11-26 10:00:00").await;
            // Event 3: earlier sent REQUEST, latest row is a failed update REQUEST.
            insert_event(&pool, 3, "CONFIRMED", 2).await;
            insert_event_member(&pool, 3, 1).await;
            insert_log_row(&pool, 3, 1, 1, "REQUEST", "sent", "2026-11-26 10:00:00").await;
            insert_log_row(&pool, 3, 1, 2, "REQUEST", "failed", "2026-11-26 11:00:00").await;

            for e in 1..=3 {
                assert_has_sent_request(&pool, e, true).await;
            }
            // Documents WHY the recipient list is the wrong source: it does not
            // show a sent row for events 1 and 2, and event 3's latest is failed.
            let s1 = get_event_send_status_inner(&pool, 1).await.expect("s1");
            assert!(s1.recipients.iter().all(|r| r.status != "sent"));
            let s3 = get_event_send_status_inner(&pool, 3).await.expect("s3");
            assert!(s3.recipients.iter().all(|r| r.status != "sent"));
        });
    }

    #[test]
    fn wr01_send_status_serializes_has_sent_request_snake_case() {
        let v = serde_json::to_value(EventSendStatus {
            last_sent_at: None,
            has_pending_update: false,
            recipients: Vec::new(),
            method: None,
            has_sent_request: true,
            has_current_recipient: false,
            has_pending_member: true,
        })
        .expect("serialize");
        assert_eq!(
            v["has_sent_request"], true,
            "api.ts reads has_sent_request: {v}"
        );
        assert_eq!(
            v["has_pending_member"], true,
            "api.ts reads has_pending_member: {v}"
        );
    }

    // ----- MAIL-08: per-recipient [AKTUALISIERT] decision -----

    async fn mail08_fixture() -> sqlx::SqlitePool {
        let pool = mem_pool().await;
        insert_event(&pool, 1, "CONFIRMED", 2).await;
        insert_member(&pool, 1, "Anna", "anna@band.de", "member", 1).await;
        insert_member(&pool, 2, "Bert", "bert@band.de", "member", 1).await;
        pool
    }

    #[test]
    fn mail08_new_member_not_update() {
        block_on(async {
            let pool = mail08_fixture().await;
            // Anna already got a sent REQUEST; Bert was added later and got none.
            insert_log_row(&pool, 1, 1, 1, "REQUEST", "sent", "2026-11-26 10:00:00").await;
            assert!(!recipient_had_request(&pool, 1, 2).await.unwrap());
        });
    }

    #[test]
    fn mail08_previously_sent_member_is_update() {
        block_on(async {
            let pool = mail08_fixture().await;
            insert_log_row(&pool, 1, 1, 1, "REQUEST", "sent", "2026-11-26 10:00:00").await;
            assert!(recipient_had_request(&pool, 1, 1).await.unwrap());
            // Idempotent: a further sent REQUEST (the update itself, higher
            // sequence) keeps every repeat an update.
            insert_log_row(&pool, 1, 1, 2, "REQUEST", "sent", "2026-11-26 11:00:00").await;
            assert!(recipient_had_request(&pool, 1, 1).await.unwrap());
        });
    }

    #[test]
    fn mail08_failed_request_row_not_update() {
        block_on(async {
            let pool = mail08_fixture().await;
            insert_log_row(&pool, 1, 2, 1, "REQUEST", "failed", "2026-11-26 10:00:00").await;
            // A CANCEL row must not count either.
            insert_log_row(&pool, 1, 2, 1, "CANCEL", "sent", "2026-11-26 10:05:00").await;
            assert!(!recipient_had_request(&pool, 1, 2).await.unwrap());
        });
    }

    #[test]
    fn mail08_query_error_is_err() {
        block_on(async {
            let pool = mail08_fixture().await;
            pool.close().await;
            assert!(recipient_had_request(&pool, 1, 1).await.is_err());
        });
    }

    #[test]
    fn mail08_subject_for_mixed_recipients() {
        block_on(async {
            let pool = mail08_fixture().await;
            insert_log_row(&pool, 1, 1, 1, "REQUEST", "sent", "2026-11-26 10:00:00").await;
            let mut subjects = Vec::new();
            for member_id in [1_i64, 2] {
                let is_update = recipient_had_request(&pool, 1, member_id).await.unwrap();
                subjects.push(build_subject("REQUEST", "gig", "Auftritt", is_update));
            }
            assert_eq!(subjects[0], "[AKTUALISIERT] [Gig] Auftritt");
            assert_eq!(subjects[1], "[Gig] Auftritt");
        });
    }

    // ----- INT-08 / INT-05: the seam selector -> send core -> selector (D-07, D-09) -----

    /// Selector inputs for tests that live in this module: the fixture events
    /// carry no `event_type`, so event 1 becomes a Gig; "now" lies before the
    /// fixture date (never the real clock).
    const INT08_NOW: &str = "2026-07-01T00:00:00.000Z";

    async fn int08_make_gig(pool: &sqlx::SqlitePool) {
        sqlx::query("UPDATE events SET event_type = 'Gig' WHERE id = 1")
            .execute(pool)
            .await
            .expect("set event type");
    }

    /// (NEW ids, UPDATED ids) as the sync's selectors see the database now.
    async fn int08_selected(pool: &sqlx::SqlitePool) -> (Vec<i64>, Vec<i64>) {
        let types = vec!["gig".to_string()];
        let new = crate::commands::sync::select_new_mail_event_ids_at(pool, &types, INT08_NOW)
            .await
            .expect("new selector");
        let updated =
            crate::commands::sync::select_updated_mail_event_ids_at(pool, &types, INT08_NOW)
                .await
                .expect("updated selector");
        (new, updated)
    }

    /// Scenario (e) / ROADMAP SC4: 3 recipients, one fails. The next selector
    /// run picks the event again, the core mails only the failed recipient,
    /// afterwards no selector picks the event any more.
    #[test]
    fn int08_partial_first_invite_resent_next_sync() {
        block_on(async {
            let pool = mem_pool().await;
            insert_event(&pool, 1, "CONFIRMED", 1).await;
            int08_make_gig(&pool).await;
            for (id, name, email) in [
                (1, "Anna", "anna@band.de"),
                (2, "Bert", "bert@band.de"),
                (3, "Cora", "cora@band.de"),
            ] {
                insert_member(&pool, id, name, email, "Musiker", 1).await;
                insert_event_member(&pool, 1, id).await;
            }

            let (new, _) = int08_selected(&pool).await;
            assert!(new.contains(&1), "(1) fresh event is NEW, got {new:?}");

            let rec1 = RecordingSender::failing(&["bert@band.de"]);
            let (r1, _) = int05_run_invitation(&pool, &rec1).await;
            assert_eq!(
                (r1.succeeded, r1.failed, r1.skipped),
                (2, 1, 0),
                "(2) first run: Bert fails"
            );

            let (new, updated) = int08_selected(&pool).await;
            assert!(
                !new.contains(&1),
                "(3) a REQUEST went out, so the event is no longer NEW, got {new:?}"
            );
            assert!(
                updated.contains(&1),
                "(3) Bert still owes a REQUEST: UPDATED must select the event, got {updated:?}"
            );

            let rec2 = RecordingSender::new();
            let (r2, sent2) = int05_run_invitation(&pool, &rec2).await;
            assert_eq!(sent2.len(), 1, "(4) only the failed recipient is mailed");
            assert_eq!(sent2[0].method, "REQUEST");
            assert_eq!(sent2[0].to, vec!["bert@band.de".to_string()]);
            assert_eq!((r2.succeeded, r2.failed, r2.skipped), (1, 0, 2));

            let (new, updated) = int08_selected(&pool).await;
            assert!(
                !new.contains(&1) && !updated.contains(&1),
                "(5) nothing pending any more: new={new:?} updated={updated:?}"
            );
        });
    }

    /// Scenario (c) / D-07: the last assigned member is removed. The UPDATED
    /// selector picks the event through the open CANCEL obligation, exactly one
    /// CANCEL goes out, then no selector fires and a later sequence bump stays
    /// silent.
    #[test]
    fn int05_last_member_removed_gets_exactly_one_cancel() {
        block_on(async {
            let pool = mem_pool().await;
            insert_event(&pool, 1, "CONFIRMED", 1).await;
            int08_make_gig(&pool).await;
            insert_member(&pool, 1, "Anna", "anna@band.de", "Musiker", 1).await;
            insert_event_member(&pool, 1, 1).await;
            insert_log_row(&pool, 1, 1, 1, "REQUEST", "sent", "2026-11-26 10:00:00").await;
            int05_unassign(&pool, 1).await;
            int05_set_sequence(&pool, 2).await;

            let (_, updated) = int08_selected(&pool).await;
            assert!(
                updated.contains(&1),
                "(1) open CANCEL obligation must select the event, got {updated:?}"
            );

            let rec = RecordingSender::new();
            let (_, sent) = int05_run_invitation(&pool, &rec).await;
            assert_eq!(sent.len(), 1, "(2) exactly one message");
            assert_eq!(sent[0].method, "CANCEL");
            assert_eq!(sent[0].to, vec!["anna@band.de".to_string()]);

            let (new, updated) = int08_selected(&pool).await;
            assert!(
                !new.contains(&1) && !updated.contains(&1),
                "(3) obligation settled: new={new:?} updated={updated:?}"
            );

            int05_set_sequence(&pool, 3).await;
            let rec2 = RecordingSender::new();
            let (_, sent2) = int05_run_invitation(&pool, &rec2).await;
            assert!(sent2.is_empty(), "(4) no second CANCEL after a bump");
        });
    }

    // ----- SEC-13: Zeitlimits je SMTP-Vorgang -----

    use crate::commands::smtp_fake::{Mode, SmtpFake};
    use std::time::Duration;

    const MAYBE_ARRIVED: &str = "möglicherweise schon angekommen";
    const NOT_SENT_DEAD: &str = "Nicht gesendet, weil der Mailserver zuvor nicht geantwortet hat.";

    /// Die `sec13_`-Tests halten `SEND_LOCK` sekundenlang. Nacheinander steht
    /// höchstens einer davon in der Schlange, sonst liefe ein Bestandstest mit
    /// begrenzter Wartezeit auf die Sperre (`guards.rs`, 15 s) in sein Limit.
    static SEC13_ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn fake_smtp_settings(server: &SmtpFake) -> crate::commands::settings::Settings {
        let mut s = unreachable_smtp_settings();
        s.smtp_port = i64::from(server.port());
        s
    }

    /// Rahmen um jeden Aufruf gegen den Testserver: ein Hänger wird zum
    /// Fehlschlag statt zum stehenden Testlauf. Grosszügig, weil die Frist auch
    /// das Warten auf `SEND_LOCK` enthält.
    async fn within<T>(fut: impl std::future::Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(60), fut)
            .await
            .expect("SMTP-Vorgang hängt: kein Zeitlimit hat gegriffen")
    }

    /// (member_id, status, error) in der Reihenfolge des Versands.
    async fn send_log_errors(pool: &sqlx::SqlitePool, event_id: i64) -> Vec<(i64, String, String)> {
        sqlx::query_as::<_, (i64, String, Option<String>)>(
            "SELECT member_id, status, error FROM event_send_log \
             WHERE event_id = ? ORDER BY id",
        )
        .bind(event_id)
        .fetch_all(pool)
        .await
        .expect("send log rows")
        .into_iter()
        .map(|(id, status, error)| (id, status, error.unwrap_or_default()))
        .collect()
    }

    /// `invitation_fixture` plus ein dritter Empfänger.
    async fn three_recipient_fixture(pool: &sqlx::SqlitePool) {
        invitation_fixture(pool).await;
        insert_member(pool, 5, "Cora", "cora@band.de", "Musiker", 1).await;
        insert_event_member(pool, 1, 5).await;
    }

    /// UID und SEQUENCE aus dem text/calendar-Teil einer empfangenen Nachricht.
    fn ics_uid_and_sequence(message: &str) -> (String, i64) {
        use base64::Engine;
        let part = message
            .split("\r\n--")
            .find(|p| p.contains("text/calendar"))
            .expect("calendar part");
        let (headers, body) = part.split_once("\r\n\r\n").expect("part headers");
        let headers = headers.to_ascii_lowercase();
        let ics = if headers.contains("content-transfer-encoding: base64") {
            let packed: String = body.split_whitespace().collect();
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(packed)
                .expect("base64 ICS");
            String::from_utf8(bytes).expect("utf-8 ICS")
        } else {
            body.replace("=\r\n", "")
        };
        let value = |key: &str| {
            ics.lines()
                .find_map(|l| l.strip_prefix(key))
                .unwrap_or_else(|| panic!("{key} fehlt in {ics}"))
                .trim()
                .to_string()
        };
        (value("UID:"), value("SEQUENCE:").parse().expect("sequence"))
    }

    /// D-07/D-08: Der Server liest jede Nachricht und schweigt dann. Nur die
    /// beiden begonnenen Mails dürfen angekommen sein, die dritte wurde nie
    /// gesendet, und der nächste Lauf schickt allen dieselbe UID und SEQUENCE
    /// erneut.
    #[test]
    fn sec13_timeout_marks_only_the_started_mail() {
        block_on(async {
            let _one = SEC13_ONE_AT_A_TIME.lock().await;
            let pool = mem_pool().await;
            three_recipient_fixture(&pool).await;
            let (uid, sequence): (String, i64) =
                sqlx::query_as("SELECT uid, sequence FROM events WHERE id = 1")
                    .fetch_one(&pool)
                    .await
                    .expect("event");
            // So steht die UID in der ICS.
            let before = (format!("{uid}@bandcal.app"), sequence);
            let emit = |_: &SendProgress| {};

            let hanging = SmtpFake::start(Mode::SilentAfterData);
            let settings = fake_smtp_settings(&hanging);
            let r = within(send_invitation_core(
                &pool,
                &emit,
                1,
                None,
                None,
                Some(&settings),
            ))
            .await
            .expect("Ergebnis je Empfänger");
            let elapsed = hanging.first_connection().expect("connected").elapsed();

            assert_eq!((r.succeeded, r.failed), (0, 3), "{:?}", r.errors);
            let rows = send_log_errors(&pool, 1).await;
            assert_eq!(rows.len(), 3);
            assert!(rows.iter().all(|row| row.1 == "failed"), "{rows:?}");
            assert!(rows[0].2.contains(MAYBE_ARRIVED), "{}", rows[0].2);
            assert!(rows[1].2.contains(MAYBE_ARRIVED), "{}", rows[1].2);
            assert_eq!(rows[2].2, NOT_SENT_DEAD);
            // Zwei Mail-Limits im Testbuild (2 s), kein drittes.
            assert!(elapsed < Duration::from_secs(6), "{elapsed:?}");
            assert_eq!(
                hanging.messages().len(),
                2,
                "genau zwei Nachrichten mit DATA"
            );
            for message in hanging.messages() {
                assert_eq!(ics_uid_and_sequence(&message), before);
            }

            let healthy = SmtpFake::start(Mode::Normal);
            let settings = fake_smtp_settings(&healthy);
            let r = within(send_invitation_core(
                &pool,
                &emit,
                1,
                None,
                None,
                Some(&settings),
            ))
            .await
            .expect("Wiederholung");

            assert_eq!((r.succeeded, r.failed), (3, 0), "{:?}", r.errors);
            let messages = healthy.messages();
            assert_eq!(messages.len(), 3);
            for message in &messages {
                assert_eq!(ics_uid_and_sequence(message), before);
            }
        });
    }

    /// D-07: Ein stummer Server scheitert am Verbindungstest. Nichts wurde
    /// gesendet, nichts protokolliert, und die Sperre ist danach wieder frei.
    #[test]
    fn sec13_silent_server_fails_the_gate() {
        block_on(async {
            let _one = SEC13_ONE_AT_A_TIME.lock().await;
            let pool = mem_pool().await;
            invitation_fixture(&pool).await;
            let emitted = std::sync::Mutex::new(Vec::<SendProgress>::new());
            let emit = |p: &SendProgress| emitted.lock().unwrap().push(p.clone());

            let silent = SmtpFake::start(Mode::SilentAfterConnect);
            let settings = fake_smtp_settings(&silent);
            let err = within(send_invitation_core(
                &pool,
                &emit,
                1,
                None,
                None,
                Some(&settings),
            ))
            .await
            .expect_err("Verbindungstest muss scheitern")
            .to_string();
            let elapsed = silent.first_connection().expect("connected").elapsed();

            assert!(err.contains("nicht innerhalb von 5 Sekunden"), "{err}");
            assert!(!err.contains("möglicherweise"), "{err}");
            assert!(elapsed < Duration::from_secs(8), "{elapsed:?}");
            assert!(send_log_errors(&pool, 1).await.is_empty());
            assert!(emitted.lock().unwrap().is_empty());

            let healthy = SmtpFake::start(Mode::Normal);
            let settings = fake_smtp_settings(&healthy);
            let r = within(send_invitation_core(
                &pool,
                &emit,
                1,
                None,
                None,
                Some(&settings),
            ))
            .await
            .expect("Sperre ist frei");
            assert_eq!((r.succeeded, r.failed), (2, 0), "{:?}", r.errors);
        });
    }

    /// D-08 auf dem Absageweg: zwei begonnene, eine nicht gesendete Mail, und
    /// der zweite Lauf schickt allen CANCEL mit derselben SEQUENCE.
    #[test]
    fn sec13_cancel_timeout_is_failed_and_retried() {
        block_on(async {
            let _one = SEC13_ONE_AT_A_TIME.lock().await;
            let pool = mem_pool().await;
            three_recipient_fixture(&pool).await;
            for member_id in [1, 2, 5] {
                insert_log_row(
                    &pool,
                    1,
                    member_id,
                    1,
                    "REQUEST",
                    "sent",
                    "2026-11-26 10:00:00",
                )
                .await;
            }
            let emit = |_: &SendProgress| {};
            let cancel = ("uid-1@bandcal.app".to_string(), 2);

            let hanging = SmtpFake::start(Mode::SilentAfterData);
            let settings = fake_smtp_settings(&hanging);
            let r = within(send_cancel_core(
                &pool,
                &emit,
                1,
                None,
                true,
                None,
                Some(&settings),
            ))
            .await
            .expect("Ergebnis je Empfänger");

            assert_eq!((r.succeeded, r.failed), (0, 3), "{:?}", r.errors);
            let rows = send_log_errors(&pool, 1).await;
            // Die ersten drei Zeilen sind die REQUEST-Vorgeschichte.
            assert_eq!(rows.len(), 6, "{rows:?}");
            assert!(rows[3].2.contains(MAYBE_ARRIVED), "{}", rows[3].2);
            assert!(rows[4].2.contains(MAYBE_ARRIVED), "{}", rows[4].2);
            assert_eq!(rows[5].2, NOT_SENT_DEAD);
            assert_eq!(hanging.messages().len(), 2);
            for message in hanging.messages() {
                assert_eq!(ics_uid_and_sequence(&message), cancel);
            }

            let healthy = SmtpFake::start(Mode::Normal);
            let settings = fake_smtp_settings(&healthy);
            let r = within(send_cancel_core(
                &pool,
                &emit,
                1,
                None,
                true,
                None,
                Some(&settings),
            ))
            .await
            .expect("Wiederholung");

            assert_eq!((r.succeeded, r.failed), (3, 0), "{:?}", r.errors);
            assert_eq!(
                healthy.recipients(),
                ["anna@band.de", "bert@band.de", "cora@band.de"]
            );
            for message in healthy.messages() {
                assert!(message.contains("method=CANCEL"));
                assert_eq!(ics_uid_and_sequence(&message), cancel);
            }
        });
    }

    async fn point_test_mail_at(pool: &sqlx::SqlitePool, server: &SmtpFake) {
        let password = crate::crypto::encrypt_secret("smtp-geheim").expect("encrypt");
        sqlx::query(
            "UPDATE settings SET smtp_host = '127.0.0.1', smtp_port = ?, smtp_user = 'user', \
             smtp_password = ?, smtp_encryption = 'NONE', \
             organizer_email = 'band@example.com' WHERE id = 1",
        )
        .bind(i64::from(server.port()))
        .bind(password)
        .execute(pool)
        .await
        .expect("settings row");
    }

    #[test]
    fn sec13_test_mail_times_out() {
        use crate::commands::settings::send_test_email_inner;
        block_on(async {
            let pool = mem_pool().await;
            let send = || within(send_test_email_inner(&pool, "probe@band.de"));

            let silent = SmtpFake::start(Mode::SilentAfterConnect);
            point_test_mail_at(&pool, &silent).await;
            let err = send().await.expect_err("stumm").to_string();
            assert!(err.contains("nicht innerhalb von"), "{err}");
            assert!(!err.contains("möglicherweise"), "{err}");

            let hanging = SmtpFake::start(Mode::SilentAfterData);
            point_test_mail_at(&pool, &hanging).await;
            let err = send().await.expect_err("schweigt nach DATA").to_string();
            assert!(err.contains(MAYBE_ARRIVED), "{err}");

            let healthy = SmtpFake::start(Mode::Normal);
            point_test_mail_at(&pool, &healthy).await;
            send().await.expect("Testmail an gesunden Server");
            assert_eq!(healthy.messages().len(), 1);
        });
    }

    /// `full_sync` teilt einen Transport über alle Termine: nach zwei
    /// Sende-Zeitlimits in Folge wird der Server nicht mehr angesprochen.
    #[test]
    fn sec13_shared_dead_mailer_fails_fast() {
        block_on(async {
            let _one = SEC13_ONE_AT_A_TIME.lock().await;
            let pool = mem_pool().await;
            invitation_fixture(&pool).await;
            insert_event(&pool, 2, "CONFIRMED", 1).await;
            insert_event_member(&pool, 2, 1).await;
            insert_event_member(&pool, 2, 2).await;
            let emit = |_: &SendProgress| {};
            let hanging = SmtpFake::start(Mode::SilentAfterData);
            let settings = fake_smtp_settings(&hanging);
            let mailer = build_mailer(&settings).expect("mailer");
            let send = |event_id| {
                within(send_invitation_core(
                    &pool,
                    &emit,
                    event_id,
                    None,
                    Some(&mailer),
                    Some(&settings),
                ))
            };

            send(1).await.expect("erster Termin");
            let connections = hanging.connections();
            let r = send(2).await.expect("zweiter Termin");

            assert_eq!((r.succeeded, r.failed), (0, 2), "{:?}", r.errors);
            let rows = send_log_errors(&pool, 2).await;
            assert!(rows.iter().all(|row| row.2 == NOT_SENT_DEAD), "{rows:?}");
            // Keine neue Verbindung, also auch keine Wartezeit.
            assert_eq!(hanging.connections(), connections);
            assert_eq!(hanging.messages().len(), 2);
        });
    }

    // ----- WR-C1: ein hängender Empfänger lässt die übrigen nicht verhungern -----

    /// Mailer mit 1 s Sende-Limit, damit die Versandsperre kurz belegt bleibt.
    fn short_send_mailer(settings: &crate::commands::settings::Settings) -> TimedMailer {
        let limits = SmtpLimits {
            send: Duration::from_secs(1),
            ..smtp_limits()
        };
        build_mailer_with_limits(settings, limits).expect("mailer")
    }

    fn hang_for(recipients: &[&str], reject: Option<&str>) -> Mode {
        Mode::Hang {
            recipients: recipients.iter().map(|r| r.to_string()).collect(),
            late_reply: None,
            reject: reject.map(str::to_string),
        }
    }

    /// Einladung an Anna, Bert, Cora und Dora in dieser Reihenfolge.
    async fn invite_four(mode: Mode) -> (SmtpFake, Vec<(i64, String, String)>) {
        let pool = mem_pool().await;
        three_recipient_fixture(&pool).await;
        insert_member(&pool, 6, "Dora", "dora@band.de", "Musiker", 1).await;
        insert_event_member(&pool, 1, 6).await;
        let emit = |_: &SendProgress| {};
        let server = SmtpFake::start(mode);
        let settings = fake_smtp_settings(&server);
        let mailer = short_send_mailer(&settings);
        within(send_invitation_core(
            &pool,
            &emit,
            1,
            None,
            Some(&mailer),
            Some(&settings),
        ))
        .await
        .expect("Ergebnis je Empfänger");
        let rows = send_log_errors(&pool, 1).await;
        (server, rows)
    }

    fn statuses(rows: &[(i64, String, String)]) -> Vec<&str> {
        rows.iter().map(|row| row.1.as_str()).collect()
    }

    #[test]
    fn sec13_hung_recipient_does_not_starve_the_others() {
        block_on(async {
            let _one = SEC13_ONE_AT_A_TIME.lock().await;
            let (server, rows) = invite_four(hang_for(&["anna@band.de"], None)).await;

            assert_eq!(
                statuses(&rows),
                ["failed", "sent", "sent", "sent"],
                "{rows:?}"
            );
            assert!(rows[0].2.contains(MAYBE_ARRIVED), "{}", rows[0].2);
            let by_connection = server.recipients_by_connection();
            let hung = by_connection[0].0;
            assert!(
                by_connection[1..].iter().all(|(c, _)| *c != hung),
                "die hängende Verbindung darf nie wieder benutzt werden: {by_connection:?}"
            );
        });
    }

    /// Die Antwort auf Annas Mail kommt nach dem Sende-Limit, aber noch während
    /// die nächste Mail läuft. Würde sie Bert zugerechnet, stimmten seine
    /// Ablehnung und Coras Zusage nicht mehr.
    #[test]
    fn sec13_late_reply_is_not_attributed_to_the_next_mail() {
        block_on(async {
            let _one = SEC13_ONE_AT_A_TIME.lock().await;
            let (server, rows) = invite_four(Mode::Hang {
                recipients: vec!["anna@band.de".to_string()],
                late_reply: Some(Duration::from_millis(1500)),
                reject: Some("bert@band.de".to_string()),
            })
            .await;

            assert_eq!(
                statuses(&rows),
                ["failed", "failed", "sent", "sent"],
                "{rows:?}"
            );
            assert!(rows[0].2.contains(MAYBE_ARRIVED), "{}", rows[0].2);
            assert!(rows[1].2.contains("bert@band.de"), "{}", rows[1].2);
            assert_eq!(server.messages().len(), 3);
            let by_connection = server.recipients_by_connection();
            let hung = by_connection[0].0;
            assert_eq!(
                by_connection.iter().filter(|(c, _)| *c == hung).count(),
                1,
                "{by_connection:?}"
            );
        });
    }

    /// Erfolg und gewöhnlicher SMTP-Fehler setzen den Zähler zurück: zwei
    /// Sende-Zeitlimits sperren erst, wenn sie aufeinander folgen.
    #[test]
    fn sec13_send_timeouts_count_only_in_a_row() {
        block_on(async {
            let _one = SEC13_ONE_AT_A_TIME.lock().await;
            let hanging = ["anna@band.de", "cora@band.de"];

            let (_, rows) = invite_four(hang_for(&hanging, None)).await;
            assert_eq!(
                statuses(&rows),
                ["failed", "sent", "failed", "sent"],
                "{rows:?}"
            );
            assert!(rows[2].2.contains(MAYBE_ARRIVED), "{}", rows[2].2);

            let (_, rows) = invite_four(hang_for(&hanging, Some("bert@band.de"))).await;
            assert_eq!(
                statuses(&rows),
                ["failed", "failed", "failed", "sent"],
                "{rows:?}"
            );
            assert!(rows[2].2.contains(MAYBE_ARRIVED), "{}", rows[2].2);
        });
    }

    #[test]
    fn sec13_two_send_timeouts_in_a_row_block_the_mailer() {
        block_on(async {
            let _one = SEC13_ONE_AT_A_TIME.lock().await;
            let (server, rows) =
                invite_four(hang_for(&["anna@band.de", "bert@band.de"], None)).await;

            assert_eq!(statuses(&rows), ["failed"; 4], "{rows:?}");
            assert!(rows[1].2.contains(MAYBE_ARRIVED), "{}", rows[1].2);
            assert_eq!(rows[2].2, NOT_SENT_DEAD);
            assert_eq!(rows[3].2, NOT_SENT_DEAD);
            assert_eq!(server.recipients(), ["anna@band.de", "bert@band.de"]);
        });
    }

    /// Die Kernaufrufe, die `full_sync` mit seinem gemeinsamen Mailer macht:
    /// nach dem Termin mit dem hängenden Empfänger bekommen der nächste Termin
    /// und die Absage ihre Mails.
    #[test]
    fn sec13_later_events_and_cancels_are_sent_after_a_hung_mail() {
        block_on(async {
            let _one = SEC13_ONE_AT_A_TIME.lock().await;
            let pool = mem_pool().await;
            invitation_fixture(&pool).await;
            insert_event(&pool, 2, "CONFIRMED", 1).await;
            insert_event_member(&pool, 2, 2).await;
            insert_event(&pool, 3, "CANCELLED", 2).await;
            insert_event_member(&pool, 3, 2).await;
            insert_log_row(&pool, 3, 2, 1, "REQUEST", "sent", "2026-11-26 10:00:00").await;
            let emit = |_: &SendProgress| {};
            let server = SmtpFake::start(hang_for(&["anna@band.de"], None));
            let settings = fake_smtp_settings(&server);
            let mailer = short_send_mailer(&settings);
            let invite = |event_id| {
                within(send_invitation_core(
                    &pool,
                    &emit,
                    event_id,
                    None,
                    Some(&mailer),
                    Some(&settings),
                ))
            };

            let first = invite(1).await.expect("erster Termin");
            assert_eq!(
                (first.succeeded, first.failed),
                (1, 1),
                "{:?}",
                first.errors
            );
            let second = invite(2).await.expect("zweiter Termin");
            assert_eq!(
                (second.succeeded, second.failed),
                (1, 0),
                "{:?}",
                second.errors
            );
            let cancel = within(send_cancel_core(
                &pool,
                &emit,
                3,
                None,
                false,
                Some(&mailer),
                Some(&settings),
            ))
            .await
            .expect("Absage");
            assert_eq!(
                (cancel.succeeded, cancel.failed),
                (1, 0),
                "{:?}",
                cancel.errors
            );
        });
    }

    /// Ein gewöhnlicher SMTP-Fehler verbraucht den Transport nicht.
    #[test]
    fn sec13_rejected_recipient_keeps_transport_usable() {
        block_on(async {
            let _one = SEC13_ONE_AT_A_TIME.lock().await;
            let pool = mem_pool().await;
            three_recipient_fixture(&pool).await;
            let emit = |_: &SendProgress| {};
            let server = SmtpFake::start(Mode::Reject("bert@band.de".to_string()));
            let settings = fake_smtp_settings(&server);

            let r = within(send_invitation_core(
                &pool,
                &emit,
                1,
                None,
                None,
                Some(&settings),
            ))
            .await
            .expect("Ergebnis je Empfänger");

            assert_eq!((r.succeeded, r.failed), (2, 1), "{:?}", r.errors);
            let rows = send_log_errors(&pool, 1).await;
            assert_eq!(
                rows.iter().map(|row| row.1.as_str()).collect::<Vec<_>>(),
                ["sent", "failed", "sent"]
            );
            assert!(rows[1].2.contains("bert@band.de"), "{}", rows[1].2);
            assert_eq!(server.messages().len(), 2);
        });
    }

    /// `Ok(false)` des Verbindungstests liess das Gate früher durch.
    #[test]
    fn sec13_unconfirmed_check_is_an_error() {
        block_on(async {
            let _one = SEC13_ONE_AT_A_TIME.lock().await;
            let pool = mem_pool().await;
            invitation_fixture(&pool).await;
            let emit = |_: &SendProgress| {};
            let server = SmtpFake::start(Mode::RejectNoop);
            let settings = fake_smtp_settings(&server);

            let err = within(send_invitation_core(
                &pool,
                &emit,
                1,
                None,
                None,
                Some(&settings),
            ))
            .await
            .expect_err("Gate")
            .to_string();

            assert!(err.contains("nicht bestätigt"), "{err}");
            assert!(send_log_errors(&pool, 1).await.is_empty());
            assert!(server.messages().is_empty());
        });
    }

    /// Das Connect-Limit von lettre liegt unter dem Test-Limit und kommt als
    /// lettre-Fehler an. Auch er sperrt den Transport, sonst wartete jeder
    /// weitere Empfänger erneut. Unter Windows braucht die Ablehnung eines
    /// geschlossenen Ports rund 2 s, deshalb greift hier das Limit von 1 s.
    #[cfg(windows)]
    #[test]
    fn sec13_connect_timeout_blocks_further_attempts() {
        block_on(async {
            let limits = SmtpLimits {
                connect: Duration::from_secs(1),
                ..smtp_limits()
            };
            let mailer =
                build_mailer_with_limits(&unreachable_smtp_settings(), limits).expect("mailer");

            let first = within(mailer.test_connection()).await;
            assert!(
                matches!(first, Err(MailFailure::ConnectTimeout(1))),
                "{first:?}"
            );
            let second = within(mailer.test_connection()).await;
            assert!(matches!(second, Err(MailFailure::Unusable)), "{second:?}");
        });
    }

    /// Ein Zeitlimit, das lettre beim Senden selbst meldet, zählt wie unseres:
    /// möglicherweise angekommen, beim zweiten in Folge gesperrt. Gesendet wird
    /// hier ohne Verbindungstest an einen geschlossenen Port.
    #[cfg(windows)]
    #[test]
    fn sec13_lettre_timeout_while_sending_counts_as_send_timeout() {
        block_on(async {
            let limits = SmtpLimits {
                connect: Duration::from_secs(1),
                ..smtp_limits()
            };
            let mailer =
                build_mailer_with_limits(&unreachable_smtp_settings(), limits).expect("mailer");
            let message = || {
                lettre::Message::builder()
                    .from("band@example.com".parse().expect("from"))
                    .to("anna@band.de".parse().expect("to"))
                    .body(String::new())
                    .expect("message")
            };

            for _ in 0..2 {
                let result = within(mailer.send_checked(message())).await;
                assert!(
                    matches!(result, Err(MailFailure::SendTimeout(_))),
                    "{result:?}"
                );
            }
            let third = within(mailer.send_checked(message())).await;
            assert!(matches!(third, Err(MailFailure::Unusable)), "{third:?}");
        });
    }

    #[test]
    fn sec13_production_limits() {
        assert_eq!(SMTP_LIMITS.connect, Duration::from_secs(15));
        assert_eq!(SMTP_LIMITS.test, Duration::from_secs(30));
        assert_eq!(SMTP_LIMITS.send, Duration::from_secs(60));
    }

    // ----- SEC-08: Versand-Log mit IDs -----

    /// Läuft im Kindprozess: Einladung, Absage an Entfernte, Absage des Termins,
    /// Testmail und ein nicht erreichbarer Server.
    async fn sec08_mail_flow() {
        use crate::commands::settings::send_test_email_inner;
        const MEMBERS: [(i64, &str, &str); 4] = [
            (8101, "Wanda Quirl", "wanda.quirl@geheim.example"),
            (8102, "Bodo Strunz", "bodo.strunz@geheim.example"),
            (8103, "Cleo Pampel", "cleo.pampel@geheim.example"),
            (8104, "Dora Dudel", "dora.dudel@geheim.example"),
        ];
        let pool = mem_pool().await;
        let emit = |_: &SendProgress| {};
        for id in [4711, 4712] {
            insert_event(&pool, id, "CONFIRMED", 1).await;
        }
        sqlx::query("UPDATE events SET title = 'Geheimgig Zwirbel'")
            .execute(&pool)
            .await
            .expect("Titel");
        for (id, name, email) in MEMBERS {
            insert_member(&pool, id, name, email, "Musiker", 1).await;
            insert_event_member(&pool, 4711, id).await;
        }
        insert_event_member(&pool, 4712, 8101).await;
        let unassign = |id: i64| {
            let pool = pool.clone();
            async move {
                sqlx::query("DELETE FROM event_members WHERE event_id = 4711 AND member_id = ?")
                    .bind(id)
                    .execute(&pool)
                    .await
                    .expect("Zuordnung lösen");
            }
        };

        // 1. Einladung: Bodo wird mit 550 abgelehnt, der Server nennt die Adresse.
        let server = SmtpFake::start(Mode::Reject(MEMBERS[1].2.to_string()));
        let settings = fake_smtp_settings(&server);
        let r = within(send_invitation_core(
            &pool,
            &emit,
            4711,
            None,
            None,
            Some(&settings),
        ))
        .await
        .expect("Einladung");
        assert_eq!((r.succeeded, r.failed), (3, 1), "{:?}", r.errors);
        let rows = send_log_errors(&pool, 4711).await;
        let rejected = rows.iter().find(|row| row.0 == 8102).expect("Zeile");
        assert!(
            rejected.2.contains(MEMBERS[1].2) && rejected.2.contains("unbekannt"),
            "die Oberfläche behält den vollen Text: {}",
            rejected.2
        );

        // 2. Cleo und Dora entfernt: eine Absage scheitert, eine kommt an.
        unassign(8103).await;
        unassign(8104).await;
        sqlx::query("UPDATE events SET sequence = 2 WHERE id = 4711")
            .execute(&pool)
            .await
            .expect("Sequenz");
        let server = SmtpFake::start(Mode::Reject(MEMBERS[2].2.to_string()));
        let settings = fake_smtp_settings(&server);
        within(send_invitation_core(
            &pool,
            &emit,
            4711,
            None,
            None,
            Some(&settings),
        ))
        .await
        .expect("Update");

        // 3. Termin absagen: Bodo wird abgelehnt.
        let server = SmtpFake::start(Mode::Reject(MEMBERS[1].2.to_string()));
        let settings = fake_smtp_settings(&server);
        let r = within(send_cancel_core(
            &pool,
            &emit,
            4711,
            None,
            true,
            None,
            Some(&settings),
        ))
        .await
        .expect("Absage");
        assert_eq!(r.failed, 1, "{:?}", r.errors);

        // 4. Testmail: abgelehnt und angenommen.
        let target = "testziel@geheim.example";
        let server = SmtpFake::start(Mode::Reject(target.to_string()));
        point_test_mail_at(&pool, &server).await;
        let err = within(send_test_email_inner(&pool, target))
            .await
            .expect_err("abgelehnt");
        assert!(err.to_string().contains(target), "{err}");
        let server = SmtpFake::start(Mode::Normal);
        point_test_mail_at(&pool, &server).await;
        within(send_test_email_inner(&pool, target))
            .await
            .expect("Testmail");

        // 5. Kein Server erreichbar: Einladung und Absage scheitern am Test.
        let dead = unreachable_smtp_settings();
        within(send_invitation_core(
            &pool,
            &emit,
            4712,
            None,
            None,
            Some(&dead),
        ))
        .await
        .expect_err("Einladung ohne Server");
        within(send_cancel_core(
            &pool,
            &emit,
            4712,
            None,
            true,
            None,
            Some(&dead),
        ))
        .await
        .expect_err("Absage ohne Server");
    }

    #[test]
    fn sec08_mail_log_has_no_recipients() {
        use crate::logging::log_scan;
        if log_scan::child_logger() {
            block_on(sec08_mail_flow());
            return;
        }
        let log = log_scan::run_in_child(
            "commands::mail::tests::sec08_mail_log_has_no_recipients",
            &[],
        );
        for expected in [
            "E-Mail-Einladung vorbereiten: Termin 4711",
            "E-Mail erfolgreich gesendet an Mitglied 8101 (Termin 4711)",
            "E-Mail-Fehler fuer Mitglied 8102 (Termin 4711): permanent error (550)",
            "Removed-member CANCEL erfolgreich gesendet an Mitglied 8104 (Termin 4711)",
            "Removed-member CANCEL Fehler fuer Mitglied 8103 (Termin 4711): permanent error (550)",
            "Absage-E-Mail erfolgreich gesendet an Mitglied 8101 (Termin 4711)",
            "Absage-E-Mail-Fehler fuer Mitglied 8102 (Termin 4711): permanent error (550)",
            "Test-E-Mail senden",
            "SMTP-Verbindungstest fehlgeschlagen: Connection error",
        ] {
            assert!(
                log.lines().any(|line| line.trim_end().ends_with(expected)),
                "fehlt im Log: {expected}\n{log}"
            );
        }
        for secret in [
            "Quirl",
            "Strunz",
            "Pampel",
            "Dudel",
            "Zwirbel",
            "geheim",
            "testziel",
            "unbekannt",
            "[E-Mail]",
        ] {
            assert!(!log.contains(secret), "{secret} steht im Log:\n{log}");
        }
    }

    // ----- SEC-13 / D-22: möglicherweise angekommene Einladungen -----

    const ANNA: &str = "anna@band.de";
    /// Vor dem Termin der Fixtures, damit die Sync-Selektoren ihn sehen.
    const BEFORE_EVENT: &str = "2026-07-01T00:00:00.000Z";

    fn all_types() -> Vec<String> {
        ["gig", "probe", "meeting", "sonstiges"]
            .map(String::from)
            .to_vec()
    }

    /// Einladung des Termins 1 gegen einen Server im Modus `mode`, mit 1 s
    /// Sende-Limit und 1 s Test-Limit.
    async fn invite_against(pool: &sqlx::SqlitePool, mode: Mode) -> (SmtpFake, SendResult) {
        let server = SmtpFake::start(mode);
        let settings = fake_smtp_settings(&server);
        let limits = SmtpLimits {
            send: Duration::from_secs(1),
            test: Duration::from_secs(1),
            ..smtp_limits()
        };
        let mailer = build_mailer_with_limits(&settings, limits).expect("mailer");
        let emit = |_: &SendProgress| {};
        let result = within(send_invitation_core(
            pool,
            &emit,
            1,
            None,
            Some(&mailer),
            Some(&settings),
        ))
        .await
        .expect("Ergebnis je Empfänger");
        (server, result)
    }

    /// Termin 1 (CONFIRMED, SEQUENCE 1) mit Anna, deren Einladung ins
    /// Sende-Zeitlimit lief. Liefert dazu UID und SEQUENCE der Einladung.
    async fn maybe_invited() -> (sqlx::SqlitePool, (String, i64)) {
        let pool = mem_pool().await;
        insert_event(&pool, 1, "CONFIRMED", 1).await;
        insert_member(&pool, 1, "Anna", ANNA, "Musiker", 1).await;
        insert_event_member(&pool, 1, 1).await;
        let (server, result) = invite_against(&pool, Mode::SilentAfterData).await;
        assert_eq!(
            (result.succeeded, result.failed),
            (0, 1),
            "{:?}",
            result.errors
        );
        assert!(
            result.errors[0].contains(MAYBE_ARRIVED),
            "{:?}",
            result.errors
        );
        let invitation = ics_uid_and_sequence(&server.messages()[0]);
        (pool, invitation)
    }

    async fn cancel_against(
        pool: &sqlx::SqlitePool,
        server: &SmtpFake,
        mutate: bool,
    ) -> SendResult {
        let settings = fake_smtp_settings(server);
        let limits = SmtpLimits {
            send: Duration::from_secs(1),
            ..smtp_limits()
        };
        let mailer = build_mailer_with_limits(&settings, limits).expect("mailer");
        let emit = |_: &SendProgress| {};
        within(send_cancel_core(
            pool,
            &emit,
            1,
            None,
            mutate,
            Some(&mailer),
            Some(&settings),
        ))
        .await
        .expect("Absage")
    }

    fn assert_one_cancel_to_anna(server: &SmtpFake, invitation: &(String, i64)) {
        assert_eq!(server.recipients(), [ANNA]);
        let messages = server.messages();
        assert_eq!(messages.len(), 1);
        assert!(messages[0].contains("method=CANCEL"), "{}", messages[0]);
        let (uid, sequence) = ics_uid_and_sequence(&messages[0]);
        assert_eq!(uid, invitation.0);
        assert!(sequence >= invitation.1, "{sequence}");
    }

    /// (a) Absagen. Vorher meldet der Status beiden Lesern „eingeladen“, sonst
    /// böte der CancelDialog nur eine Absage ohne Mail an.
    #[test]
    fn sec13_maybe_invitation_is_cancelled_on_cancel() {
        block_on(async {
            let _one = SEC13_ONE_AT_A_TIME.lock().await;
            let (pool, invitation) = maybe_invited().await;

            let single = get_event_send_status_inner(&pool, 1).await.expect("Status");
            let batch = get_send_statuses_batch_inner(&pool, vec![1])
                .await
                .expect("Status (Batch)");
            assert!(single.has_sent_request, "Einzelabfrage");
            assert!(batch[&1].has_sent_request, "Sammelabfrage");
            assert!(!single.has_current_recipient, "nicht sicher angekommen");

            let healthy = SmtpFake::start(Mode::Normal);
            let r = cancel_against(&pool, &healthy, true).await;

            assert_eq!((r.succeeded, r.failed), (1, 0), "{:?}", r.errors);
            assert_one_cancel_to_anna(&healthy, &invitation);
        });
    }

    /// (b) Absagen und löschen.
    #[test]
    fn sec13_maybe_invitation_is_cancelled_on_cancel_and_delete() {
        block_on(async {
            let _one = SEC13_ONE_AT_A_TIME.lock().await;
            let (pool, invitation) = maybe_invited().await;
            let healthy = SmtpFake::start(Mode::Normal);
            let settings = fake_smtp_settings(&healthy);
            let emit = |_: &SendProgress| {};

            within(crate::commands::events::cancel_and_delete_core(
                &pool,
                &emit,
                None,
                Some(&settings),
                1,
                None,
            ))
            .await
            .expect("Absagen und löschen");

            assert_one_cancel_to_anna(&healthy, &invitation);
        });
    }

    /// (c) Austragen und aktualisieren. Schuldet der Termin nur noch diese
    /// Absage, wählt ihn auch der Komplett-Sync.
    #[test]
    fn sec13_maybe_invitation_is_cancelled_after_unassigning() {
        block_on(async {
            let _one = SEC13_ONE_AT_A_TIME.lock().await;
            let (pool, invitation) = maybe_invited().await;
            sqlx::query("DELETE FROM event_members WHERE event_id = 1 AND member_id = 1")
                .execute(&pool)
                .await
                .expect("austragen");
            let selected = crate::commands::sync::select_new_mail_event_ids_at(
                &pool,
                &all_types(),
                BEFORE_EVENT,
            )
            .await
            .expect("Auswahl");
            assert_eq!(selected, [1]);

            let healthy = SmtpFake::start(Mode::Normal);
            let settings = fake_smtp_settings(&healthy);
            let emit = |_: &SendProgress| {};
            let r = within(send_invitation_core(
                &pool,
                &emit,
                1,
                None,
                None,
                Some(&settings),
            ))
            .await
            .expect("Update");

            assert_eq!((r.succeeded, r.failed), (1, 0), "{:?}", r.errors);
            assert_one_cancel_to_anna(&healthy, &invitation);
        });
    }

    /// (d) Komplett-Sync: ein abgesagter Termin wird gewählt und beliefert.
    #[test]
    fn sec13_maybe_invitation_is_selected_for_cancelled_events() {
        block_on(async {
            let _one = SEC13_ONE_AT_A_TIME.lock().await;
            let (pool, invitation) = maybe_invited().await;
            sqlx::query("UPDATE events SET status = 'CANCELLED', sequence = 2 WHERE id = 1")
                .execute(&pool)
                .await
                .expect("absagen");
            let selected =
                crate::commands::sync::select_cancelled_mail_event_ids(&pool, &all_types())
                    .await
                    .expect("Auswahl");
            assert_eq!(selected, [1]);

            let healthy = SmtpFake::start(Mode::Normal);
            let r = cancel_against(&pool, &healthy, false).await;

            assert_eq!((r.succeeded, r.failed), (1, 0), "{:?}", r.errors);
            assert_one_cancel_to_anna(&healthy, &invitation);
        });
    }

    /// D-08: Der Termin bleibt, also geht die Einladung unverändert noch einmal
    /// raus, ohne als Aktualisierung zu gelten.
    #[test]
    fn sec13_maybe_invitation_is_sent_again() {
        block_on(async {
            let _one = SEC13_ONE_AT_A_TIME.lock().await;
            let (pool, invitation) = maybe_invited().await;
            let selected = crate::commands::sync::select_new_mail_event_ids_at(
                &pool,
                &all_types(),
                BEFORE_EVENT,
            )
            .await
            .expect("Auswahl");
            assert_eq!(selected, [1]);

            let (healthy, r) = invite_against(&pool, Mode::Normal).await;

            assert_eq!(
                (r.succeeded, r.failed, r.skipped),
                (1, 0, 0),
                "{:?}",
                r.errors
            );
            let message = &healthy.messages()[0];
            assert!(message.contains("method=REQUEST"));
            assert!(!message.contains("AKTUALISIERT"), "{message}");
            assert_eq!(ics_uid_and_sequence(message), invitation);
        });
    }

    /// Sicher nicht gesendet heisst keine Absage: „Nicht gesendet, weil …“,
    /// Verbindungs-Zeitlimit und 550.
    #[test]
    fn sec13_maybe_not_for_mail_that_was_surely_not_sent() {
        block_on(async {
            let _one = SEC13_ONE_AT_A_TIME.lock().await;

            // Zwei Sende-Zeitlimits sperren; Cora wird nie angeschrieben.
            let pool = mem_pool().await;
            three_recipient_fixture(&pool).await;
            let (_server, first) = invite_against(&pool, Mode::SilentAfterData).await;
            assert_eq!(first.failed, 3, "{:?}", first.errors);
            assert!(
                first.errors[2].contains(NOT_SENT_DEAD),
                "{:?}",
                first.errors
            );
            let healthy = SmtpFake::start(Mode::Normal);
            let r = cancel_against(&pool, &healthy, true).await;
            assert_eq!((r.succeeded, r.failed), (2, 0), "{:?}", r.errors);
            assert_eq!(healthy.recipients(), [ANNA, "bert@band.de"]);

            for mode in [Mode::SilentAfterConnect, Mode::Reject(ANNA.to_string())] {
                let pool = mem_pool().await;
                insert_event(&pool, 1, "CONFIRMED", 1).await;
                insert_member(&pool, 1, "Anna", ANNA, "Musiker", 1).await;
                insert_event_member(&pool, 1, 1).await;
                let (_server, first) = invite_against(&pool, mode.clone()).await;
                assert_eq!(first.failed, 1, "{mode:?}: {:?}", first.errors);
                assert!(
                    !first.errors[0].contains(MAYBE_ARRIVED),
                    "{:?}",
                    first.errors
                );
                let status = get_event_send_status_inner(&pool, 1).await.expect("Status");
                assert!(!status.has_sent_request, "{mode:?}");

                let healthy = SmtpFake::start(Mode::Normal);
                let r = cancel_against(&pool, &healthy, true).await;
                assert_eq!((r.succeeded, r.failed), (0, 0), "{mode:?}: {:?}", r.errors);
                assert!(healthy.recipients().is_empty(), "{mode:?}");
                crate::commands::events::delete_event_hard_inner(&pool, 1)
                    .await
                    .expect("nie eingeladen: hartes Löschen erlaubt");
            }
        });
    }

    /// Auch nach einer zugestellten Absage entsteht durch eine neue, nur
    /// möglicherweise angekommene Einladung wieder eine Absage-Pflicht.
    #[test]
    fn sec13_maybe_invitation_after_a_delivered_cancel_is_cancelled_again() {
        block_on(async {
            let _one = SEC13_ONE_AT_A_TIME.lock().await;
            let pool = mem_pool().await;
            insert_event(&pool, 1, "CONFIRMED", 1).await;
            insert_member(&pool, 1, "Anna", ANNA, "Musiker", 1).await;
            insert_event_member(&pool, 1, 1).await;
            insert_log_row(&pool, 1, 1, 0, "REQUEST", "sent", "2026-06-01 10:00:00").await;
            insert_log_row(&pool, 1, 1, 0, "CANCEL", "sent", "2026-06-02 10:00:00").await;
            let (server, first) = invite_against(&pool, Mode::SilentAfterData).await;
            assert_eq!(first.failed, 1, "{:?}", first.errors);
            let invitation = ics_uid_and_sequence(&server.messages()[0]);

            let healthy = SmtpFake::start(Mode::Normal);
            let r = cancel_against(&pool, &healthy, true).await;

            assert_eq!((r.succeeded, r.skipped), (1, 0), "{:?}", r.errors);
            assert_one_cancel_to_anna(&healthy, &invitation);
        });
    }

    /// Eine Absage im Zeitlimit bleibt offen; nach der bestätigten ist Schluss.
    #[test]
    fn sec13_maybe_cancel_stays_open_until_confirmed() {
        block_on(async {
            let _one = SEC13_ONE_AT_A_TIME.lock().await;
            let (pool, invitation) = maybe_invited().await;

            let hanging = SmtpFake::start(Mode::SilentAfterData);
            let r = cancel_against(&pool, &hanging, true).await;
            assert_eq!((r.succeeded, r.failed), (0, 1), "{:?}", r.errors);
            assert_eq!(hanging.messages().len(), 1);
            let selected =
                crate::commands::sync::select_cancelled_mail_event_ids(&pool, &all_types())
                    .await
                    .expect("Auswahl");
            assert_eq!(selected, [1], "Absage bleibt offen");

            let healthy = SmtpFake::start(Mode::Normal);
            let r = cancel_against(&pool, &healthy, false).await;
            assert_eq!((r.succeeded, r.failed), (1, 0), "{:?}", r.errors);
            assert_one_cancel_to_anna(&healthy, &invitation);

            let after = SmtpFake::start(Mode::Normal);
            let r = cancel_against(&pool, &after, false).await;
            assert_eq!((r.succeeded, r.skipped), (0, 1), "{:?}", r.errors);
            assert!(after.recipients().is_empty());
            let selected =
                crate::commands::sync::select_cancelled_mail_event_ids(&pool, &all_types())
                    .await
                    .expect("Auswahl");
            assert!(selected.is_empty());
        });
    }

    /// Das Backend lehnt das harte Löschen ab wie bei einer gesendeten
    /// Einladung, auch wenn das Mitglied inzwischen ausgetragen ist.
    #[test]
    fn sec13_maybe_invitation_blocks_hard_delete() {
        block_on(async {
            let _one = SEC13_ONE_AT_A_TIME.lock().await;
            let (pool, _) = maybe_invited().await;
            sqlx::query("DELETE FROM event_members WHERE event_id = 1")
                .execute(&pool)
                .await
                .expect("austragen");

            let err = crate::commands::events::delete_event_hard_inner(&pool, 1)
                .await
                .expect_err("hartes Löschen");

            assert!(
                err.to_string().contains("bereits versendet"),
                "unerwartet: {err}"
            );
            let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE id = 1")
                .fetch_one(&pool)
                .await
                .expect("zählen");
            assert_eq!(left, 1);
        });
    }

    /// Scheitert der Versand und lässt er sich nicht protokollieren, fehlt die
    /// Grundlage für die spätere Absage. Das erfährt der Nutzer.
    #[test]
    fn sec13_maybe_unlogged_failure_is_reported() {
        block_on(async {
            let _one = SEC13_ONE_AT_A_TIME.lock().await;
            let pool = mem_pool().await;
            insert_event(&pool, 1, "CONFIRMED", 1).await;
            insert_member(&pool, 1, "Anna", ANNA, "Musiker", 1).await;
            insert_event_member(&pool, 1, 1).await;
            sqlx::query(
                "CREATE TRIGGER kein_protokoll BEFORE INSERT ON event_send_log \
                 BEGIN SELECT RAISE(ABORT, 'voll'); END",
            )
            .execute(&pool)
            .await
            .expect("trigger");

            let (_server, result) = invite_against(&pool, Mode::SilentAfterData).await;

            assert_eq!(result.failed, 1, "{:?}", result.errors);
            assert_eq!(result.errors.len(), 2, "{:?}", result.errors);
            assert!(result.errors[0].contains(MAYBE_ARRIVED));
            assert!(
                result.errors[1].contains("Versand-Protokoll konnte nicht gespeichert werden"),
                "{:?}",
                result.errors
            );
        });
    }

    /// D-23: Die Oberfläche zeigt nur den ersten Fehler. Eine möglicherweise
    /// angekommene Mail steht deshalb vorn, auch nach einer Ablehnung.
    #[test]
    fn sec13_maybe_error_is_listed_first() {
        block_on(async {
            let _one = SEC13_ONE_AT_A_TIME.lock().await;
            let pool = mem_pool().await;
            three_recipient_fixture(&pool).await;
            let mode = Mode::Hang {
                recipients: vec!["bert@band.de".to_string(), "cora@band.de".to_string()],
                late_reply: None,
                reject: Some(ANNA.to_string()),
            };

            let (_server, result) = invite_against(&pool, mode).await;

            assert_eq!(result.failed, 3, "{:?}", result.errors);
            assert!(
                result.errors[0].starts_with("Bert: ") && result.errors[0].contains(MAYBE_ARRIVED),
                "{:?}",
                result.errors
            );
            assert!(
                result.errors[1].starts_with("Cora: "),
                "{:?}",
                result.errors
            );
            assert!(
                result.errors[2].starts_with("Anna: "),
                "{:?}",
                result.errors
            );
        });
    }

    /// D-23: Absagen und löschen gibt das Ergebnis der Absagen an die Oberfläche.
    #[test]
    fn sec13_maybe_cancel_and_delete_returns_the_send_result() {
        block_on(async {
            let _one = SEC13_ONE_AT_A_TIME.lock().await;
            let (pool, _) = maybe_invited().await;
            let hanging = SmtpFake::start(Mode::SilentAfterData);
            let settings = fake_smtp_settings(&hanging);
            let mailer = short_send_mailer(&settings);
            let emit = |_: &SendProgress| {};

            let result = within(crate::commands::events::cancel_and_delete_core(
                &pool,
                &emit,
                Some(&mailer),
                Some(&settings),
                1,
                None,
            ))
            .await
            .expect("Absagen und löschen");

            assert_eq!(
                (result.succeeded, result.failed),
                (0, 1),
                "{:?}",
                result.errors
            );
            assert!(
                result.errors[0].contains(MAYBE_ARRIVED),
                "{:?}",
                result.errors
            );
        });
    }

    /// Bestehende Zeilen gelten nach der Migration als sicher nicht angekommen.
    #[test]
    fn sec13_maybe_migration_defaults_existing_rows_to_zero() {
        const VERSION: i64 = 20261224120000;
        block_on(async {
            let pool = sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(1)
                .connect("sqlite::memory:")
                .await
                .expect("in-memory sqlite");
            let mut migrator = sqlx::migrate!("./migrations");
            let older: Vec<_> = migrator
                .iter()
                .filter(|m| m.version < VERSION)
                .cloned()
                .collect();
            migrator.migrations = std::borrow::Cow::Owned(older);
            migrator.run(&pool).await.expect("alte Migrationen");
            insert_event(&pool, 1, "CONFIRMED", 1).await;
            insert_member(&pool, 1, "Anna", ANNA, "Musiker", 1).await;
            insert_log_row(&pool, 1, 1, 1, "REQUEST", "failed", "2026-06-01 10:00:00").await;

            sqlx::migrate!("./migrations")
                .run(&pool)
                .await
                .expect("alle Migrationen");

            let value: i64 = sqlx::query_scalar("SELECT maybe_delivered FROM event_send_log")
                .fetch_one(&pool)
                .await
                .expect("Spalte");
            assert_eq!(value, 0);
        });
    }

    // ----- D-25: Mailserver nur nach Bestätigung (`trust_smtp_`) -----

    use crate::server_trust::testing::with_smtp;
    use crate::server_trust::SmtpTarget;

    fn smtp_rejection() -> String {
        AppError::MailServerNotConfirmed.to_string()
    }

    fn smtp_target(host: &str, port: i64, encryption: &str) -> SmtpTarget {
        SmtpTarget::new(host, port, encryption).expect("Ziel")
    }

    fn foreign_target() -> SmtpTarget {
        smtp_target("mail.example.org", 587, "STARTTLS")
    }

    /// Das Ziel, auf das `point_test_mail_at` zeigt.
    fn fake_target(server: &SmtpFake) -> SmtpTarget {
        smtp_target("127.0.0.1", i64::from(server.port()), "NONE")
    }

    /// Einladungstermin, Versand auf `server` gerichtet, Passwort lesbar.
    async fn mail_pool_at(server: &SmtpFake) -> sqlx::SqlitePool {
        let pool = mem_pool().await;
        invitation_fixture(&pool).await;
        point_test_mail_at(&pool, server).await;
        pool
    }

    async fn set_column(pool: &sqlx::SqlitePool, column: &str, value: &str) {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE settings SET {column} = ? WHERE id = 1"
        )))
        .bind(value)
        .execute(pool)
        .await
        .expect("settings column");
    }

    /// Alle Wege, die den gespeicherten Mailserver ansprechen.
    #[derive(Debug, Clone, Copy)]
    enum SendPath {
        TestMail,
        Invitation,
        Cancel,
        CancelAndDelete,
        SharedMailer,
    }

    const SEND_PATHS: [SendPath; 5] = [
        SendPath::TestMail,
        SendPath::Invitation,
        SendPath::Cancel,
        SendPath::CancelAndDelete,
        SendPath::SharedMailer,
    ];

    async fn run_path(pool: &sqlx::SqlitePool, path: SendPath) -> std::result::Result<(), String> {
        use crate::commands::events::cancel_and_delete_core;
        use crate::commands::settings::send_test_email_inner;
        let emit = |_: &SendProgress| {};
        let outcome: Result<()> = match path {
            SendPath::TestMail => send_test_email_inner(pool, "probe@band.de").await.map(drop),
            SendPath::Invitation => send_invitation_core(pool, &emit, 1, None, None, None)
                .await
                .map(drop),
            SendPath::Cancel => send_cancel_core(pool, &emit, 1, None, true, None, None)
                .await
                .map(drop),
            SendPath::CancelAndDelete => cancel_and_delete_core(pool, &emit, None, None, 1, None)
                .await
                .map(drop),
            SendPath::SharedMailer => match build_mailer_from_db(pool).await {
                Ok(mailer) => mailer.test_connection().await.map_err(AppError::from),
                Err(e) => Err(e),
            },
        };
        outcome.map_err(|e| e.to_string())
    }

    #[test]
    fn trust_smtp_paths_connect_nowhere() {
        block_on(async {
            let _one = SEC13_ONE_AT_A_TIME.lock().await;
            for path in SEND_PATHS {
                for confirmed in [Some(foreign_target()), None] {
                    let server = SmtpFake::start(Mode::Normal);
                    let pool = mail_pool_at(&server).await;
                    let outcome = within(with_smtp(confirmed, run_path(&pool, path))).await;
                    assert_eq!(server.connections(), 0, "{path:?}");
                    assert_eq!(outcome, Err(smtp_rejection()), "{path:?}");
                }

                let server = SmtpFake::start(Mode::Normal);
                let pool = mail_pool_at(&server).await;
                let confirmed = Some(fake_target(&server));
                let outcome = within(with_smtp(confirmed, run_path(&pool, path))).await;
                assert_eq!(outcome, Ok(()), "{path:?}");
                assert!(server.connections() >= 1, "Gegenprobe {path:?}");
            }
        });
    }

    #[test]
    fn trust_smtp_each_part_counts() {
        block_on(async {
            let _one = SEC13_ONE_AT_A_TIME.lock().await;
            let server = SmtpFake::start(Mode::Normal);
            let pool = mail_pool_at(&server).await;
            let port = i64::from(server.port());
            let other_port = if port == 65_535 { port - 1 } else { port + 1 };
            let send = |confirmed: SmtpTarget| {
                within(with_smtp(
                    Some(confirmed),
                    run_path(&pool, SendPath::TestMail),
                ))
            };

            for (part, confirmed) in [
                ("Host", smtp_target("localhost", port, "NONE")),
                ("Port", smtp_target("127.0.0.1", other_port, "NONE")),
                (
                    "STARTTLS zu NONE",
                    smtp_target("127.0.0.1", port, "STARTTLS"),
                ),
            ] {
                assert_eq!(send(confirmed).await, Err(smtp_rejection()), "{part}");
                assert_eq!(server.connections(), 0, "{part}");
            }

            // Derselbe Schnitt wie im Transport: gleicher Port, gleiches Ziel.
            set_column(&pool, "smtp_port", &(port + 65_536).to_string()).await;
            assert_eq!(send(fake_target(&server)).await, Ok(()));
            assert_eq!(server.messages().len(), 1);
        });
    }

    #[test]
    fn trust_smtp_cancel_keeps_event() {
        async fn snapshot(
            pool: &sqlx::SqlitePool,
        ) -> (String, i64, Vec<(i64, String, String, i64)>, Vec<i64>) {
            let (status, sequence): (String, i64) =
                sqlx::query_as("SELECT status, sequence FROM events WHERE id = 1")
                    .fetch_one(pool)
                    .await
                    .expect("Termin vorhanden");
            let members = sqlx::query_scalar(
                "SELECT member_id FROM event_members WHERE event_id = 1 ORDER BY member_id",
            )
            .fetch_all(pool)
            .await
            .expect("members");
            (status, sequence, send_log_rows(pool, 1).await, members)
        }

        block_on(async {
            let _one = SEC13_ONE_AT_A_TIME.lock().await;
            let server = SmtpFake::start(Mode::Normal);
            let pool = mail_pool_at(&server).await;
            for member in [1, 2] {
                insert_log_row(
                    &pool,
                    1,
                    member,
                    1,
                    "REQUEST",
                    "sent",
                    "2026-07-01T10:00:00Z",
                )
                .await;
            }
            // Bert ist ausgetragen, seine Absage steht noch aus.
            sqlx::query("DELETE FROM event_members WHERE event_id = 1 AND member_id = 2")
                .execute(&pool)
                .await
                .expect("austragen");
            let before = snapshot(&pool).await;

            for path in [
                SendPath::Invitation,
                SendPath::Cancel,
                SendPath::CancelAndDelete,
            ] {
                let outcome =
                    within(with_smtp(Some(foreign_target()), run_path(&pool, path))).await;
                assert_eq!(snapshot(&pool).await, before, "{path:?}");
                assert_eq!(outcome, Err(smtp_rejection()), "{path:?}");
            }
            assert_eq!(server.connections(), 0);

            // Nach der Bestätigung geht die offene Absage noch hinaus.
            let confirmed = Some(fake_target(&server));
            let outcome = within(with_smtp(confirmed, run_path(&pool, SendPath::Invitation))).await;
            assert_eq!(outcome, Ok(()));
            assert!(
                send_log_rows(&pool, 1)
                    .await
                    .iter()
                    .any(
                        |(id, method, status, _)| (*id, method.as_str(), status.as_str())
                            == (2, "CANCEL", "sent")
                    ),
                "Absage an Bert"
            );
        });
    }

    #[test]
    fn trust_smtp_empty_host_keeps_message() {
        block_on(async {
            let _one = SEC13_ONE_AT_A_TIME.lock().await;
            let server = SmtpFake::start(Mode::Normal);
            let pool = mail_pool_at(&server).await;
            set_column(&pool, "smtp_host", "").await;
            for path in SEND_PATHS {
                let outcome =
                    within(with_smtp(Some(foreign_target()), run_path(&pool, path))).await;
                let expected = match path {
                    SendPath::TestMail => "SMTP-Host ist erforderlich",
                    _ => "SMTP-Host ist nicht konfiguriert",
                };
                assert_eq!(outcome, Err(expected.to_string()), "{path:?}");
            }
        });
    }

    #[test]
    fn trust_smtp_check_precedes_password() {
        block_on(async {
            let _one = SEC13_ONE_AT_A_TIME.lock().await;
            let server = SmtpFake::start(Mode::Normal);
            let pool = mail_pool_at(&server).await;
            set_column(&pool, "smtp_password", "enc:v1:!!!").await;
            for path in SEND_PATHS {
                let outcome =
                    within(with_smtp(Some(foreign_target()), run_path(&pool, path))).await;
                assert_eq!(outcome, Err(smtp_rejection()), "{path:?}");

                let confirmed = Some(fake_target(&server));
                let outcome = within(with_smtp(confirmed, run_path(&pool, path))).await;
                let err = outcome.expect_err("unlesbar");
                assert!(err.contains("nicht lesbar"), "{path:?}: {err}");
            }
        });
    }
}

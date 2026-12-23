//! CalDAV push module: VEVENT generation and push orchestration.
//!
//! Converts BandCal blockers and events into RFC 5545-compliant ICS strings
//! and pushes them to a CalDAV server via PUT/DELETE.

use crate::commands::events::Event;
use crate::ics::{escape_text, fold_line, to_berlin_local, VTIMEZONE_BERLIN};
use chrono::{NaiveDate, TimeDelta};
use fnv::FnvHasher;
use sqlx::Row;
use std::hash::Hasher;

use super::client::{self, CalDavClient};
use crate::logging::url_for_log;

// ---------------------------------------------------------------------------
// Segment types and computation
// ---------------------------------------------------------------------------

/// A merged time segment with combined member initials.
#[derive(Debug, Clone)]
pub struct Segment {
    pub start: String,
    pub end: String,
    pub initials: Vec<String>,
    pub all_day: bool,
}

/// Extract initials from a member name.
///
/// "Rolf Lehmann" -> "RL", "Flo K" -> "FK", "Madonna" -> "MA"
pub fn derive_initials(name: &str) -> String {
    let parts: Vec<&str> = name.split_whitespace().collect();
    match parts.len() {
        0 => "??".to_string(),
        1 => {
            let mut chars = parts[0].chars();
            let first = chars.next().unwrap_or('?');
            let second = chars.next().unwrap_or('?');
            format!("{}{}", first, second).to_uppercase()
        }
        _ => {
            let first = parts[0].chars().next().unwrap_or('?');
            let last = parts[parts.len() - 1].chars().next().unwrap_or('?');
            format!("{}{}", first, last).to_uppercase()
        }
    }
}

/// Detect (and `log::warn!`) member-name → initials collisions.
///
/// H-8: two distinct member names that derive the same 2-letter initials
/// (e.g. "Rolf Lehmann" and "Ralf Lange" → "RL") collapse into a single
/// `Segment` (`compute_segments` dedups by initials string), so one member is
/// silently unrepresented in the pushed blocker summary. We can't widen the
/// 2-letter scheme without breaking the pull-side initials→member round-trip,
/// so — mirroring the pull-side collision check in `sync_caldav_blockers_inner`
/// — we surface the ambiguity in the log. Changing the segment hash to include
/// member IDs is deliberately avoided: it would orphan already-pushed segments.
///
/// Returns the colliding groups as `(initials, sorted distinct names)` so the
/// caller and tests can inspect them. Distinct names only — the same member
/// appearing on several blockers is not a collision.
pub fn detect_initials_collisions(member_names: &[String]) -> Vec<(String, Vec<String>)> {
    let mut map: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    for name in member_names {
        let initials = derive_initials(name);
        let entry = map.entry(initials).or_default();
        if !entry.contains(name) {
            entry.push(name.clone());
        }
    }
    let collisions: Vec<(String, Vec<String>)> = map
        .into_iter()
        .filter(|(_, names)| names.len() > 1)
        .map(|(initials, mut names)| {
            names.sort();
            (initials, names)
        })
        .collect();
    // SEC-08 / D-15: weder Kuerzel noch Namen ins Log, nur die Anzahl.
    for (_, names) in &collisions {
        log::warn!(
            "CalDAV Blocker-Push: Kuerzel-Kollision betrifft {} Mitglieder \
             — im gepushten ICS-Segment erscheinen sie zusammengefasst",
            names.len()
        );
    }
    collisions
}

/// Compute a stable hash ID for a segment based on its boundaries and initials.
///
/// CAL-04: FNV-1a-64 over explicitly fed bytes, so the ID is identical across
/// Rust versions and app restarts (the std default hasher is not guaranteed
/// stable). Fields are separated by 0x1F (unit separator) so that
/// ("ab", "c") and ("a", "bc") never collide. Never hash a `str` through the
/// `Hash` trait here: it appends a 0xFF terminator whose exact form is not part
/// of any stability guarantee. The 63-bit mask keeps the value a non-negative
/// SQLite INTEGER. The ID is an identifier, not a security hash.
///
/// INT-04 / D-17: `all_day` flows into the hash ONLY when true (byte 0x01 plus
/// `SEP`, appended after the initials). Why only for true: the IDs of timed
/// segments stay byte-identical to the pre-INT-04 IDs, so no full re-push of the
/// whole blocker calendar happens. Only all-day segments get a new ID (one-time
/// re-push, additive); their old rows are removed by the orphan phase of the
/// next error-free run. Without the flag an all-day and a timed segment with
/// identical strings and initials collided on one ID.
pub fn compute_segment_hash(start: &str, end: &str, initials: &[String], all_day: bool) -> i64 {
    const SEP: u8 = 0x1F;
    let mut hasher = FnvHasher::default();
    hasher.write(start.as_bytes());
    hasher.write(&[SEP]);
    hasher.write(end.as_bytes());
    hasher.write(&[SEP]);
    for ini in initials {
        hasher.write(ini.as_bytes());
        hasher.write(&[SEP]);
    }
    if all_day {
        hasher.write(&[0x01, SEP]);
    }
    (hasher.finish() as i64) & 0x7FFFFFFFFFFFFFFF
}

/// Compute merged time segments from overlapping blockers.
///
/// Input tuples: (start_at, end_at, initials, all_day).
/// Separates all-day and timed blockers. For each group, splits at boundary
/// points, finds overlapping members per sub-interval, then merges adjacent
/// sub-intervals with identical member sets.
///
/// **BUG-04 invariant:** boundaries are ordered with `boundaries.sort()` and
/// overlap is tested with `b.0 <= seg_start && b.1 >= seg_end` — i.e. the
/// datetime strings are compared *lexicographically*. Lexicographic order only
/// equals chronological order while every timestamp is in the canonical
/// fixed-width form produced by `dateutil::format_utc_canonical`
/// (`YYYY-MM-DDTHH:MM:SS.000Z`). Every write path into `blockers.start_at/end_at`
/// normalizes via `normalize_datetime_to_canonical`, so this holds today; the
/// debug-only assertion below catches a future write path that forgets to
/// normalize (e.g. a stray `+00:00` suffix) before it can silently corrupt
/// segment merging. Release builds are unaffected.
pub fn compute_segments(blockers: &[(String, String, String, bool)]) -> Vec<Segment> {
    // Debug-only canonical-form guard (see invariant in the doc comment above).
    // `normalize_datetime_to_canonical` is idempotent on already-canonical input,
    // so any inequality means a non-canonical string slipped through.
    #[cfg(debug_assertions)]
    for b in blockers {
        debug_assert_eq!(
            crate::dateutil::normalize_datetime_to_canonical(&b.0),
            b.0,
            "compute_segments: non-canonical start_at '{}' breaks lexicographic ordering",
            b.0
        );
        debug_assert_eq!(
            crate::dateutil::normalize_datetime_to_canonical(&b.1),
            b.1,
            "compute_segments: non-canonical end_at '{}' breaks lexicographic ordering",
            b.1
        );
    }

    let mut result = Vec::new();

    // Separate into all_day and timed groups
    let all_day_blockers: Vec<&(String, String, String, bool)> =
        blockers.iter().filter(|b| b.3).collect();
    let timed_blockers: Vec<&(String, String, String, bool)> =
        blockers.iter().filter(|b| !b.3).collect();

    for (group, is_all_day) in [(&all_day_blockers, true), (&timed_blockers, false)] {
        if group.is_empty() {
            continue;
        }

        // Collect all boundary points
        let mut boundaries: Vec<String> = Vec::new();
        for b in group {
            boundaries.push(b.0.clone()); // start
            boundaries.push(b.1.clone()); // end
        }
        boundaries.sort();
        boundaries.dedup();

        if boundaries.len() < 2 {
            continue;
        }

        // For each consecutive pair, find overlapping blockers
        let mut sub_intervals: Vec<(String, String, Vec<String>)> = Vec::new();
        for i in 0..boundaries.len() - 1 {
            let seg_start = &boundaries[i];
            let seg_end = &boundaries[i + 1];

            let mut initials: Vec<String> = Vec::new();
            for b in group {
                // blocker overlaps if blocker.start <= seg_start AND blocker.end >= seg_end
                if b.0 <= *seg_start && b.1 >= *seg_end && !initials.contains(&b.2) {
                    initials.push(b.2.clone());
                }
            }
            initials.sort();

            if !initials.is_empty() {
                sub_intervals.push((seg_start.clone(), seg_end.clone(), initials));
            }
        }

        // Merge adjacent sub-intervals with identical initials
        let mut i = 0;
        while i < sub_intervals.len() {
            let merged_start = sub_intervals[i].0.clone();
            let mut merged_end = sub_intervals[i].1.clone();
            let merged_initials = sub_intervals[i].2.clone();

            while i + 1 < sub_intervals.len()
                && sub_intervals[i + 1].0 == merged_end
                && sub_intervals[i + 1].2 == merged_initials
            {
                i += 1;
                merged_end = sub_intervals[i].1.clone();
            }

            result.push(Segment {
                start: merged_start,
                end: merged_end,
                initials: merged_initials,
                all_day: is_all_day,
            });

            i += 1;
        }
    }

    result
}

/// Build a VCALENDAR ICS string for a merged blocker segment.
///
/// H-9: returns `Err` on an unparseable all-day end date instead of silently
/// substituting a placeholder date — a wrong date must never be pushed to
/// iCloud as if it were correct.
pub fn build_segment_ics(
    segment_uid: &str,
    summary: &str,
    start_at: &str,
    end_at: &str,
    all_day: bool,
) -> Result<String, String> {
    // Zeitbasis-Ausnahme (D-07): DTSTAMP, echtes UTC gewollt, weil RFC 5545 einen UTC-Erstellzeitpunkt verlangt und er nie gegen DB-Spalten verglichen wird.
    let dtstamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();

    let mut ics = String::new();

    ics.push_str("BEGIN:VCALENDAR\r\n");
    ics.push_str("VERSION:2.0\r\n");
    ics.push_str("PRODID:-//BandCal//BandCal 1.0//DE\r\n");

    if !all_day {
        ics.push_str(VTIMEZONE_BERLIN);
    }

    ics.push_str("BEGIN:VEVENT\r\n");
    ics.push_str(&format!("UID:{}\r\n", segment_uid));
    ics.push_str(&format!("DTSTAMP:{}\r\n", dtstamp));

    if all_day {
        // MAIL-05: fail-closed statt ungeprueftem Byte-Slice
        let start_date_str = crate::dateutil::date_prefix(start_at)
            .map_err(|e| format!("build_segment_ics: Startdatum: {}", e))?;
        let dtstart = start_date_str.replace('-', "");

        let end_date_str = crate::dateutil::date_prefix(end_at)
            .map_err(|e| format!("build_segment_ics: Enddatum: {}", e))?;
        let end_date = NaiveDate::parse_from_str(end_date_str, "%Y-%m-%d").map_err(|e| {
            format!(
                "build_segment_ics: ungültiges Enddatum '{}': {}",
                end_date_str, e
            )
        })?;
        let dtend_date = end_date + TimeDelta::days(1);
        let dtend = dtend_date.format("%Y%m%d").to_string();

        ics.push_str(&format!("DTSTART;VALUE=DATE:{}\r\n", dtstart));
        ics.push_str(&format!("DTEND;VALUE=DATE:{}\r\n", dtend));
    } else {
        ics.push_str(&format!(
            "DTSTART;TZID=Europe/Berlin:{}\r\n",
            to_berlin_local(start_at)
        ));
        ics.push_str(&format!(
            "DTEND;TZID=Europe/Berlin:{}\r\n",
            to_berlin_local(end_at)
        ));
    }

    ics.push_str(&fold_line(&format!("SUMMARY:{}", escape_text(summary))));
    ics.push_str(&fold_line(&format!(
        "DESCRIPTION:Sperrtermine: {}",
        escape_text(summary)
    )));
    ics.push_str("TRANSP:OPAQUE\r\n");
    ics.push_str("STATUS:CONFIRMED\r\n");
    ics.push_str("END:VEVENT\r\n");
    ics.push_str("END:VCALENDAR\r\n");

    Ok(ics)
}

/// Push a single merged segment to CalDAV.
#[allow(clippy::too_many_arguments)]
pub async fn push_single_segment(
    http_client: &CalDavClient,
    db: &sqlx::SqlitePool,
    base_calendar_url: &str,
    username: &str,
    password: &str,
    segment_hash: i64,
    segment_uid: &str,
    summary: &str,
    start_at: &str,
    end_at: &str,
    all_day: bool,
) -> Result<(), String> {
    let base = if base_calendar_url.ends_with('/') {
        base_calendar_url.to_string()
    } else {
        format!("{}/", base_calendar_url)
    };
    let resource_url = format!("{}bandcal-segment-{}.ics", base, segment_hash);
    log::info!(
        "Push Segment {} -> {}",
        segment_hash,
        url_for_log(&resource_url)
    );

    let etag: Option<String> = sqlx::query(
        "SELECT caldav_etag FROM caldav_push_log WHERE item_type = 'blocker_segment' AND item_id = ?",
    )
    .bind(segment_hash)
    .fetch_optional(db)
    .await
    .map_err(|e| format!("DB-Fehler: {}", e))?
    .and_then(|row| row.get("caldav_etag"));

    let ics_body = build_segment_ics(segment_uid, summary, start_at, end_at, all_day)?;

    let new_etag = client::caldav_put(
        http_client,
        &resource_url,
        username,
        password,
        &ics_body,
        etag.as_deref(),
    )
    .await?;

    log::info!("Segment {} gepusht, ETag={:?}", segment_hash, new_etag);

    record_segment_push(
        db,
        segment_hash,
        segment_uid,
        &resource_url,
        &new_etag,
        start_at,
        end_at,
        all_day,
    )
    .await
}

/// INT-04 / D-18: the time range a segment covers, as stored in
/// `caldav_push_log.pushed_start_at/pushed_end_at` (Berlin pseudo-UTC, canonical
/// `.000Z`).
///
/// All-day segments are normalized to day boundaries (`T00:00:00.000Z` of the
/// start day, `T23:59:59.999Z` of the end day, mirroring the DTEND+1 day the ICS
/// carries); timed segments are normalized to the canonical form. A side that
/// cannot be parsed is `None` (= unbounded for the overlap guard, fail-closed).
pub(crate) fn segment_cover_range(
    start: &str,
    end: &str,
    all_day: bool,
) -> (Option<String>, Option<String>) {
    if all_day {
        let start_at = crate::dateutil::date_prefix(start)
            .ok()
            .map(|d| format!("{}T00:00:00.000Z", d));
        let end_at = crate::dateutil::date_prefix(end)
            .ok()
            .filter(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").is_ok())
            .map(|d| format!("{}T23:59:59.999Z", d));
        (start_at, end_at)
    } else {
        let canon = |s: &str| {
            chrono::DateTime::parse_from_rfc3339(s)
                .ok()
                .map(|_| crate::dateutil::normalize_datetime_to_canonical(s))
        };
        (canon(start), canon(end))
    }
}

/// Upserts the `caldav_push_log` row of a pushed blocker segment, including the
/// range it covers (INT-04, `segment_cover_range`) for the orphan range guard.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn record_segment_push(
    db: &sqlx::SqlitePool,
    seg_hash: i64,
    uid: &str,
    href: &str,
    etag: &Option<String>,
    start_at: &str,
    end_at: &str,
    all_day: bool,
) -> Result<(), String> {
    let (pushed_start, pushed_end) = segment_cover_range(start_at, end_at, all_day);
    sqlx::query(
        "INSERT INTO caldav_push_log (item_type, item_id, caldav_uid, caldav_href, caldav_etag, \
           pushed_start_at, pushed_end_at) \
         VALUES ('blocker_segment', ?, ?, ?, ?, ?, ?) \
         ON CONFLICT(item_type, item_id) DO UPDATE SET \
           caldav_etag=excluded.caldav_etag, caldav_href=excluded.caldav_href, \
           pushed_start_at=excluded.pushed_start_at, pushed_end_at=excluded.pushed_end_at, \
           updated_at=datetime('now')",
    )
    .bind(seg_hash)
    .bind(uid)
    .bind(href)
    .bind(etag)
    .bind(pushed_start)
    .bind(pushed_end)
    .execute(db)
    .await
    .map_err(|e| format!("DB-Fehler beim Speichern des Push-Logs: {}", e))?;

    Ok(())
}

/// Abstraction over the destructive remote writes of the segment push, so the
/// reconciling logic (`run_segment_push`) can be tested against a fake remote.
/// `pub(crate)` keeps the async-fn-in-trait lint quiet.
pub(crate) trait PushRemote {
    #[allow(clippy::too_many_arguments)]
    async fn put_segment(
        &self,
        db: &sqlx::SqlitePool,
        seg_hash: i64,
        uid: &str,
        summary: &str,
        start: &str,
        end: &str,
        all_day: bool,
    ) -> Result<(), String>;

    /// CAL-04: PUT one event (ICS already built, `content_hash` excludes DTSTAMP).
    async fn put_event(
        &self,
        db: &sqlx::SqlitePool,
        event: &Event,
        ics_body: &str,
        content_hash: &str,
    ) -> Result<(), String>;

    async fn delete_item(
        &self,
        db: &sqlx::SqlitePool,
        item_type: &str,
        item_id: i64,
    ) -> Result<(), String>;
}

/// Production `PushRemote`: real CalDAV PUT / DELETE against iCloud.
pub(crate) struct HttpPushRemote<'a> {
    pub client: &'a CalDavClient,
    pub calendar_url: &'a str,
    pub username: &'a str,
    pub password: &'a str,
}

impl PushRemote for HttpPushRemote<'_> {
    async fn put_segment(
        &self,
        db: &sqlx::SqlitePool,
        seg_hash: i64,
        uid: &str,
        summary: &str,
        start: &str,
        end: &str,
        all_day: bool,
    ) -> Result<(), String> {
        push_single_segment(
            self.client,
            db,
            self.calendar_url,
            self.username,
            self.password,
            seg_hash,
            uid,
            summary,
            start,
            end,
            all_day,
        )
        .await
    }

    async fn put_event(
        &self,
        db: &sqlx::SqlitePool,
        event: &Event,
        ics_body: &str,
        content_hash: &str,
    ) -> Result<(), String> {
        push_event_ics(
            self.client,
            db,
            self.calendar_url,
            self.username,
            self.password,
            event,
            ics_body,
            content_hash,
        )
        .await
    }

    async fn delete_item(
        &self,
        db: &sqlx::SqlitePool,
        item_type: &str,
        item_id: i64,
    ) -> Result<(), String> {
        delete_pushed_item(
            self.client,
            db,
            self.username,
            self.password,
            item_type,
            item_id,
        )
        .await
    }
}

// ---------------------------------------------------------------------------
// VEVENT generation: Events
// ---------------------------------------------------------------------------

/// Build a complete VCALENDAR string for a BandCal event.
///
/// Includes event type in SUMMARY, member names in DESCRIPTION,
/// and maps BandCal status to RFC 5545 status.
///
/// H-9: returns `Err` on an unparseable all-day end date instead of silently
/// substituting a placeholder date that would land on iCloud unnoticed.
pub fn build_event_ics(event: &Event, member_names: &[String]) -> Result<String, String> {
    // Zeitbasis-Ausnahme (D-07): DTSTAMP, echtes UTC gewollt, weil RFC 5545 einen UTC-Erstellzeitpunkt verlangt und er nie gegen DB-Spalten verglichen wird.
    let dtstamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    let is_all_day = event.all_day == 1;

    let mut ics = String::new();

    // VCALENDAR envelope
    ics.push_str("BEGIN:VCALENDAR\r\n");
    ics.push_str("VERSION:2.0\r\n");
    ics.push_str("PRODID:-//BandCal//BandCal 1.0//DE\r\n");

    // VTIMEZONE block only needed for timed events
    if !is_all_day {
        ics.push_str(VTIMEZONE_BERLIN);
    }

    // VEVENT
    ics.push_str("BEGIN:VEVENT\r\n");
    ics.push_str(&format!("UID:{}@bandcal.app\r\n", event.uid));
    ics.push_str(&format!("SEQUENCE:{}\r\n", event.sequence));
    ics.push_str(&format!("DTSTAMP:{}\r\n", dtstamp));

    if is_all_day {
        // All-day: VALUE=DATE format (RFC 5545 §3.3.4)
        // MAIL-05: fail-closed statt ungeprueftem Byte-Slice
        let start_date_str = crate::dateutil::date_prefix(&event.start_at).map_err(|e| {
            format!(
                "build_event_ics: Startdatum für Event {} (uid={}): {}",
                event.id, event.uid, e
            )
        })?;
        let dtstart_date = start_date_str.replace('-', "");

        let end_date_str = crate::dateutil::date_prefix(&event.end_at).map_err(|e| {
            format!(
                "build_event_ics: Enddatum für Event {} (uid={}): {}",
                event.id, event.uid, e
            )
        })?;
        let end_date = NaiveDate::parse_from_str(end_date_str, "%Y-%m-%d").map_err(|e| {
            format!(
                "build_event_ics: ungültiges Enddatum '{}' für Event {} (uid={}): {}",
                end_date_str, event.id, event.uid, e
            )
        })?;
        let dtend_date = end_date + TimeDelta::days(1);
        let dtend_formatted = dtend_date.format("%Y%m%d").to_string();

        ics.push_str(&format!("DTSTART;VALUE=DATE:{}\r\n", dtstart_date));
        ics.push_str(&format!("DTEND;VALUE=DATE:{}\r\n", dtend_formatted));
    } else {
        // Timed: TZID=Europe/Berlin format
        ics.push_str(&format!(
            "DTSTART;TZID=Europe/Berlin:{}\r\n",
            to_berlin_local(&event.start_at)
        ));
        ics.push_str(&format!(
            "DTEND;TZID=Europe/Berlin:{}\r\n",
            to_berlin_local(&event.end_at)
        ));
    }

    // SUMMARY: include event type for clarity
    let summary = format!("{} [{}]", event.title, event.event_type);
    ics.push_str(&fold_line(&format!("SUMMARY:{}", escape_text(&summary))));

    // Optional LOCATION
    if let Some(ref loc) = event.location {
        if !loc.is_empty() {
            ics.push_str(&fold_line(&format!("LOCATION:{}", escape_text(loc))));
        }
    }

    // DESCRIPTION: include event description + participant list
    let participants = escape_text(&format!("Teilnehmer: {}", member_names.join(", ")));
    let desc = match &event.description {
        Some(d) if !d.is_empty() => format!("{}\\n\\n{}", escape_text(d), participants),
        _ => participants,
    };
    ics.push_str(&fold_line(&format!("DESCRIPTION:{}", desc)));

    // STATUS: map BandCal status to RFC 5545
    let ics_status = match event.status.as_str() {
        "TENTATIVE" => "TENTATIVE",
        "CONFIRMED" => "CONFIRMED",
        "CANCELLED" => "CANCELLED",
        "NEGOTIATING" => "TENTATIVE",
        _ => "TENTATIVE",
    };
    ics.push_str(&format!("STATUS:{}\r\n", ics_status));

    ics.push_str("TRANSP:OPAQUE\r\n");

    ics.push_str("END:VEVENT\r\n");
    ics.push_str("END:VCALENDAR\r\n");

    Ok(ics)
}

// ---------------------------------------------------------------------------
// Push orchestration: single event
// ---------------------------------------------------------------------------

/// CAL-04: content hash of a pushed event ICS (FNV-1a-64, 16 lowercase hex digits).
///
/// Hashes every line EXCEPT `DTSTAMP:` (that line carries `Utc::now()` and would
/// make every run look like a change). Everything else that ends up on iCloud
/// (UID, SEQUENCE, DTSTART/DTEND incl. all-day form, SUMMARY, LOCATION,
/// DESCRIPTION incl. the participant list, STATUS) is part of the ICS body and
/// therefore part of the hash: a real change can never be skipped.
pub fn compute_event_content_hash(ics: &str) -> String {
    let mut hasher = FnvHasher::default();
    for line in ics.lines() {
        if line.starts_with("DTSTAMP:") {
            continue;
        }
        hasher.write(line.as_bytes());
        hasher.write(b"\r\n");
    }
    format!("{:016x}", hasher.finish())
}

/// Resource URL of an event in the push calendar: `<base><uid>.ics`.
/// `base` must already end with a slash (see `normalize_calendar_base`).
pub(crate) fn event_resource_url(base: &str, event_uid: &str) -> String {
    format!("{}{}.ics", base, event_uid)
}

/// Ensures the trailing slash so path segment joins correctly.
pub(crate) fn normalize_calendar_base(base_calendar_url: &str) -> String {
    if base_calendar_url.ends_with('/') {
        base_calendar_url.to_string()
    } else {
        format!("{}/", base_calendar_url)
    }
}

/// PUT an already built event ICS to CalDAV (create or update the resource) and
/// upsert the tracking record in `caldav_push_log` including `content_hash`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn push_event_ics(
    http_client: &CalDavClient,
    db: &sqlx::SqlitePool,
    base_calendar_url: &str,
    username: &str,
    password: &str,
    event: &Event,
    ics_body: &str,
    content_hash: &str,
) -> Result<(), String> {
    let caldav_uid = format!("{}@bandcal.app", event.uid);

    // Always compute resource URL fresh from base_calendar_url (never reuse stale href from push_log)
    let base = normalize_calendar_base(base_calendar_url);
    let resource_url = event_resource_url(&base, &event.uid);
    log::info!(
        "Push Event {} (uid={}) -> {}",
        event.id,
        event.uid,
        url_for_log(&resource_url)
    );

    // Only fetch etag from push_log for conditional update
    let etag: Option<String> = sqlx::query(
        "SELECT caldav_etag FROM caldav_push_log WHERE item_type = 'event' AND item_id = ?",
    )
    .bind(event.id)
    .fetch_optional(db)
    .await
    .map_err(|e| format!("DB-Fehler: {}", e))?
    .and_then(|row| row.get("caldav_etag"));

    // PUT to CalDAV
    let new_etag = client::caldav_put(
        http_client,
        &resource_url,
        username,
        password,
        ics_body,
        etag.as_deref(),
    )
    .await?;

    log::info!("Event {} gepusht, ETag={:?}", event.id, new_etag);

    record_event_push(
        db,
        event.id,
        &caldav_uid,
        &resource_url,
        &new_etag,
        content_hash,
        &event.start_at,
        &event.end_at,
    )
    .await
}

/// Upserts the `caldav_push_log` row of a pushed event (incl. `content_hash`).
///
/// `start_at`/`end_at` is the position of the event the pushed ICS was built
/// from (Berlin pseudo-UTC like `events`). It is stored as
/// `pushed_start_at`/`pushed_end_at` and is the reference of the remote-deletion
/// detection: iCloud still holds the event at THIS position, not at a later
/// local one (INT-01, D-01).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn record_event_push(
    db: &sqlx::SqlitePool,
    event_id: i64,
    uid: &str,
    href: &str,
    etag: &Option<String>,
    content_hash: &str,
    start_at: &str,
    end_at: &str,
) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO caldav_push_log \
         (item_type, item_id, caldav_uid, caldav_href, caldav_etag, content_hash, \
          pushed_start_at, pushed_end_at) \
         VALUES ('event', ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT(item_type, item_id) DO UPDATE SET \
           caldav_etag=excluded.caldav_etag, caldav_href=excluded.caldav_href, \
           content_hash=excluded.content_hash, \
           pushed_start_at=excluded.pushed_start_at, \
           pushed_end_at=excluded.pushed_end_at, updated_at=datetime('now')",
    )
    .bind(event_id)
    .bind(uid)
    .bind(href)
    .bind(etag)
    .bind(content_hash)
    .bind(start_at)
    .bind(end_at)
    .execute(db)
    .await
    .map_err(|e| format!("DB-Fehler beim Speichern des Push-Logs: {}", e))?;

    Ok(())
}

// ---------------------------------------------------------------------------
// Delete pushed item from CalDAV
// ---------------------------------------------------------------------------

/// Removes one row from `caldav_push_log` (no remote call).
pub(crate) async fn remove_push_log_entry(
    db: &sqlx::SqlitePool,
    item_type: &str,
    item_id: i64,
) -> Result<(), String> {
    sqlx::query("DELETE FROM caldav_push_log WHERE item_type = ? AND item_id = ?")
        .bind(item_type)
        .bind(item_id)
        .execute(db)
        .await
        .map_err(|e| format!("DB-Fehler beim Loeschen des Push-Logs: {}", e))?;
    Ok(())
}

/// Delete a previously pushed item from the CalDAV server.
/// Removes the tracking record from `caldav_push_log`.
/// No-op if the item was never pushed.
pub async fn delete_pushed_item(
    http_client: &CalDavClient,
    db: &sqlx::SqlitePool,
    username: &str,
    password: &str,
    item_type: &str,
    item_id: i64,
) -> Result<(), String> {
    log::info!("CalDAV Loesche {} {}", item_type, item_id);

    // Look up push_log entry
    let existing = sqlx::query(
        "SELECT caldav_href, caldav_etag FROM caldav_push_log WHERE item_type = ? AND item_id = ?",
    )
    .bind(item_type)
    .bind(item_id)
    .fetch_optional(db)
    .await
    .map_err(|e| format!("DB-Fehler: {}", e))?;

    if let Some(row) = existing {
        let href: Option<String> = row.get("caldav_href");
        let etag: Option<String> = row.get("caldav_etag");

        // DELETE from CalDAV if we have a resource URL
        if let Some(ref resource_url) = href {
            client::caldav_delete(
                http_client,
                resource_url,
                username,
                password,
                etag.as_deref(),
            )
            .await?;
        }

        // Remove tracking record
        remove_push_log_entry(db, item_type, item_id).await?;
    } else {
        // If not found in push_log: no-op (was never pushed)
        log::debug!(
            "Kein Push-Log fuer {} {} -- uebersprungen",
            item_type,
            item_id
        );
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::events::Event;

    /// CAL-04: the segment ID is persisted in `caldav_push_log` and used as the
    /// remote file name, so it must never change between Rust versions or app
    /// runs. The literal was cross-checked with an independent FNV-1a-64
    /// implementation (Python) over start|0x1F|end|0x1F|"FK"|0x1F|"JL"|0x1F,
    /// masked to 63 bits. If this test fails, every existing segment would be
    /// re-pushed under a new ID: change the literal only on purpose.
    #[test]
    fn cal04_segment_hash_known_answer() {
        let h = compute_segment_hash(
            "2026-03-14T18:00:00Z",
            "2026-03-14T22:00:00Z",
            &["FK".to_string(), "JL".to_string()],
            false,
        );
        assert_eq!(h, 3171956873123125855);
        assert!(h >= 0, "63-bit mask keeps the ID non-negative");
    }

    /// INT-04 / D-17: Ganztags-Variante der Known-Answer-Eingabe. Literal
    /// unabhaengig per Python-FNV-1a-64 ueber start SEP end SEP "FK" SEP "JL"
    /// SEP 0x01 SEP gerechnet (63-Bit-Maske), nicht aus dem Programmlauf kopiert.
    #[test]
    fn cal04_segment_hash_known_answer_all_day() {
        let h = compute_segment_hash(
            "2026-03-14T18:00:00Z",
            "2026-03-14T22:00:00Z",
            &["FK".to_string(), "JL".to_string()],
            true,
        );
        assert_eq!(h, 3620528993460825951);
        assert!(h >= 0, "63-bit mask keeps the ID non-negative");
    }

    /// CAL-04: field separators prevent boundary collisions.
    #[test]
    fn cal04_segment_hash_field_boundaries() {
        let a = compute_segment_hash("ab", "c", &[], false);
        let b = compute_segment_hash("a", "bc", &[], false);
        assert_ne!(a, b);
        let c = compute_segment_hash("s", "e", &["AB".to_string(), "C".to_string()], false);
        let d = compute_segment_hash("s", "e", &["A".to_string(), "BC".to_string()], false);
        assert_ne!(c, d);
    }

    /// INT-04 / D-18: covered range as stored for the orphan range guard.
    #[test]
    fn segment_cover_range_cases() {
        // All-day: day boundaries, single day.
        assert_eq!(
            segment_cover_range("2026-06-12T00:00:00.000Z", "2026-06-12T00:00:00.000Z", true),
            (
                Some("2026-06-12T00:00:00.000Z".to_string()),
                Some("2026-06-12T23:59:59.999Z".to_string())
            )
        );
        // Timed: canonical form (fixture without milliseconds).
        assert_eq!(
            segment_cover_range("2026-03-14T10:00:00Z", "2026-03-14T12:00:00Z", false),
            (
                Some("2026-03-14T10:00:00.000Z".to_string()),
                Some("2026-03-14T12:00:00.000Z".to_string())
            )
        );
        // Unparseable all-day end: start known, end unbounded.
        assert_eq!(
            segment_cover_range("2026-06-10T00:00:00.000Z", "2026-13-99T00:00:00.000Z", true),
            (Some("2026-06-10T00:00:00.000Z".to_string()), None)
        );
        // Unparseable timed start: unbounded.
        assert_eq!(
            segment_cover_range("kaputt", "2026-03-14T12:00:00Z", false),
            (None, Some("2026-03-14T12:00:00.000Z".to_string()))
        );
    }

    fn all_day_event(start_at: &str, end_at: &str) -> Event {
        Event {
            id: 1,
            uid: "test-uid".to_string(),
            title: "Test".to_string(),
            start_at: start_at.to_string(),
            end_at: end_at.to_string(),
            location: None,
            description: None,
            manager_notes: None,
            all_day: 1,
            event_type: "Gig".to_string(),
            status: "CONFIRMED".to_string(),
            sequence: 0,
            created_at: "2026-01-01T00:00:00.000Z".to_string(),
            updated_at: "2026-01-01T00:00:00.000Z".to_string(),
        }
    }

    /// CAL-04: the content hash ignores DTSTAMP (Utc::now) but reacts to every
    /// field that ends up in the pushed ICS (T-05-24: no real change is skipped).
    #[test]
    fn cal04_event_content_hash_ignores_dtstamp() {
        // Same event, two different DTSTAMPs -> equal hash.
        let a = "BEGIN:VEVENT\r\nUID:x\r\nDTSTAMP:20260101T000000Z\r\nSUMMARY:A\r\nEND:VEVENT\r\n";
        let b = "BEGIN:VEVENT\r\nUID:x\r\nDTSTAMP:20991231T235959Z\r\nSUMMARY:A\r\nEND:VEVENT\r\n";
        assert_eq!(compute_event_content_hash(a), compute_event_content_hash(b));
        // Differing SUMMARY -> different hash.
        let c = a.replace("SUMMARY:A", "SUMMARY:B");
        assert_ne!(
            compute_event_content_hash(a),
            compute_event_content_hash(&c)
        );
        // 16 lowercase hex digits.
        let h = compute_event_content_hash(a);
        assert_eq!(h.len(), 16);
        assert!(h
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_uppercase()));

        // Through the real builder: two builds of one event differ at most in
        // DTSTAMP, so the hash is stable; each pushed field changes it.
        let mut ev = all_day_event("2026-06-01T00:00:00.000Z", "2026-06-02T00:00:00.000Z");
        let base = compute_event_content_hash(&build_event_ics(&ev, &[]).unwrap());
        assert_eq!(
            base,
            compute_event_content_hash(&build_event_ics(&ev, &[]).unwrap())
        );
        let with_member =
            compute_event_content_hash(&build_event_ics(&ev, &["Anna".to_string()]).unwrap());
        assert_ne!(base, with_member, "participant list is part of the hash");
        ev.sequence = 1;
        assert_ne!(
            base,
            compute_event_content_hash(&build_event_ics(&ev, &[]).unwrap()),
            "SEQUENCE is part of the hash"
        );
        ev.sequence = 0;
        ev.status = "CANCELLED".to_string();
        assert_ne!(
            base,
            compute_event_content_hash(&build_event_ics(&ev, &[]).unwrap()),
            "STATUS is part of the hash"
        );
        ev.status = "CONFIRMED".to_string();
        ev.all_day = 0;
        assert_ne!(
            base,
            compute_event_content_hash(&build_event_ics(&ev, &[]).unwrap()),
            "all-day vs timed is part of the hash"
        );
    }

    /// H-9: a valid all-day event yields DTEND = end_date + 1 day (RFC 5545
    /// exclusive end), and never the old `2026-01-01` placeholder.
    #[test]
    fn build_event_ics_valid_all_day_has_exclusive_dtend() {
        let ev = all_day_event("2026-06-01T00:00:00.000Z", "2026-06-03T00:00:00.000Z");
        let ics = build_event_ics(&ev, &[]).expect("valid date must build");
        assert!(ics.contains("DTSTART;VALUE=DATE:20260601"), "ics: {}", ics);
        // 2026-06-03 + 1 day exclusive end = 2026-06-04
        assert!(ics.contains("DTEND;VALUE=DATE:20260604"), "ics: {}", ics);
        assert!(
            !ics.contains("20260101"),
            "old placeholder date must never appear: {}",
            ics
        );
    }

    /// H-9: an unparseable all-day end date returns Err (push skipped + error
    /// surfaced) instead of silently substituting a placeholder date.
    #[test]
    fn build_event_ics_bad_all_day_end_date_errors() {
        let ev = all_day_event("2026-06-01T00:00:00.000Z", "2026-13-99T00:00:00.000Z");
        let result = build_event_ics(&ev, &[]);
        assert!(result.is_err(), "bad end date must error, got Ok");
        let msg = result.unwrap_err();
        assert!(
            msg.contains("2026-13-99"),
            "error must name the offending date: {}",
            msg
        );
    }

    /// H-9: same fail-closed contract for blocker segments — valid date builds,
    /// exclusive DTEND.
    #[test]
    fn build_segment_ics_valid_all_day_ok() {
        let ics = build_segment_ics(
            "seg-uid",
            "RL",
            "2026-06-01T00:00:00.000Z",
            "2026-06-01T00:00:00.000Z",
            true,
        )
        .expect("valid date must build");
        // single all-day blocker: end 2026-06-01 + 1 day = 2026-06-02
        assert!(ics.contains("DTEND;VALUE=DATE:20260602"), "ics: {}", ics);
    }

    /// MAIL-05: corrupt segment dates (short / multibyte straddling byte 10 /
    /// non-date) return Err instead of panicking on the byte slice.
    #[test]
    fn mail05_build_segment_ics_corrupt_date_errs() {
        for bad in ["2026-1", "", "2026-01-0ä-01T00:00:00Z", "abcdefghijk"] {
            let as_start = build_segment_ics("u", "RL", bad, "2026-06-01T00:00:00.000Z", true);
            assert!(as_start.is_err(), "start {bad:?} must error");
            let as_end = build_segment_ics("u", "RL", "2026-06-01T00:00:00.000Z", bad, true);
            assert!(as_end.is_err(), "end {bad:?} must error");
        }
    }

    /// MAIL-05: same for whole-event all-day builder, incl. multibyte char at byte 9-10.
    #[test]
    fn mail05_build_event_ics_corrupt_date_errs() {
        for bad in ["2026-1", "", "2026-01-0ä-01T00:00:00Z", "abcdefghijk"] {
            let ev = all_day_event(bad, "2026-06-01T00:00:00.000Z");
            assert!(
                build_event_ics(&ev, &[]).is_err(),
                "start {bad:?} must error"
            );
            let ev = all_day_event("2026-06-01T00:00:00.000Z", bad);
            assert!(build_event_ics(&ev, &[]).is_err(), "end {bad:?} must error");
        }
    }

    /// H-9: unparseable segment end date returns Err.
    #[test]
    fn build_segment_ics_bad_all_day_end_date_errors() {
        let result = build_segment_ics(
            "seg-uid",
            "RL",
            "2026-06-01T00:00:00.000Z",
            "2026-13-99T00:00:00.000Z",
            true,
        );
        assert!(result.is_err(), "bad end date must error, got Ok");
    }

    /// H-8: two distinct member names that derive the same initials are reported
    /// as one collision group (sorted distinct names); non-colliding names are
    /// not. "Rolf Lehmann" and "Ralf Lange" both derive "RL".
    #[test]
    fn detect_initials_collisions_finds_shared_initials() {
        let names = vec![
            "Rolf Lehmann".to_string(),
            "Ralf Lange".to_string(),
            "Flo Keller".to_string(), // "FK" — no collision
        ];
        let collisions = detect_initials_collisions(&names);
        assert_eq!(
            collisions.len(),
            1,
            "exactly one colliding group expected: {:?}",
            collisions
        );
        assert_eq!(collisions[0].0, "RL");
        assert_eq!(
            collisions[0].1,
            vec!["Ralf Lange".to_string(), "Rolf Lehmann".to_string()],
            "distinct names, sorted"
        );
    }

    /// H-8: the same member appearing on several blockers is NOT a collision.
    #[test]
    fn detect_initials_collisions_ignores_repeated_same_member() {
        let names = vec!["Rolf Lehmann".to_string(), "Rolf Lehmann".to_string()];
        assert!(
            detect_initials_collisions(&names).is_empty(),
            "same name repeated is not a collision"
        );
    }

    /// H-8: no false positives when all initials are distinct.
    #[test]
    fn detect_initials_collisions_none_when_distinct() {
        let names = vec!["Anna Berg".to_string(), "Carl Dorn".to_string()];
        assert!(detect_initials_collisions(&names).is_empty());
    }

    /// BUG-04: behavior baseline — two adjacent timed blockers for the same
    /// member (canonical timestamps) merge into a single contiguous segment.
    #[test]
    fn compute_segments_merges_adjacent_same_initials() {
        let blockers = vec![
            (
                "2026-06-01T10:00:00.000Z".to_string(),
                "2026-06-01T11:00:00.000Z".to_string(),
                "RL".to_string(),
                false,
            ),
            (
                "2026-06-01T11:00:00.000Z".to_string(),
                "2026-06-01T12:00:00.000Z".to_string(),
                "RL".to_string(),
                false,
            ),
        ];
        let segments = compute_segments(&blockers);
        assert_eq!(
            segments.len(),
            1,
            "adjacent same-member blockers must merge"
        );
        assert_eq!(segments[0].start, "2026-06-01T10:00:00.000Z");
        assert_eq!(segments[0].end, "2026-06-01T12:00:00.000Z");
        assert_eq!(segments[0].initials, vec!["RL".to_string()]);
    }

    /// BUG-04: the debug-only canonical-form guard fires when a non-canonical
    /// timestamp (`+00:00` instead of `.000Z`) reaches `compute_segments`,
    /// surfacing a future write-path drift instead of silently mis-ordering.
    /// Only meaningful with debug assertions enabled (the default for `cargo test`).
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "non-canonical")]
    fn compute_segments_rejects_non_canonical_datetime_in_debug() {
        let blockers = vec![(
            "2026-06-01T10:00:00+00:00".to_string(), // non-canonical offset suffix
            "2026-06-01T11:00:00.000Z".to_string(),
            "RL".to_string(),
            false,
        )];
        let _ = compute_segments(&blockers);
    }
}

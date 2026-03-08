//! CalDAV push module: VEVENT generation and push orchestration.
//!
//! Converts BandCal blockers and events into RFC 5545-compliant ICS strings
//! and pushes them to a CalDAV server via PUT/DELETE.

use crate::commands::events::Event;
use crate::ics::{escape_text, fold_line, to_berlin_local, VTIMEZONE_BERLIN};
use chrono::{NaiveDate, TimeDelta};
use sqlx::Row;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use super::client;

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

/// Compute a stable hash ID for a segment based on its boundaries and initials.
pub fn compute_segment_hash(start: &str, end: &str, initials: &[String]) -> i64 {
    let mut hasher = DefaultHasher::new();
    start.hash(&mut hasher);
    end.hash(&mut hasher);
    for ini in initials {
        ini.hash(&mut hasher);
    }
    let hash = hasher.finish();
    (hash as i64) & 0x7FFFFFFFFFFFFFFF
}

/// Compute merged time segments from overlapping blockers.
///
/// Input tuples: (start_at, end_at, initials, all_day).
/// Separates all-day and timed blockers. For each group, splits at boundary
/// points, finds overlapping members per sub-interval, then merges adjacent
/// sub-intervals with identical member sets.
pub fn compute_segments(blockers: &[(String, String, String, bool)]) -> Vec<Segment> {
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
                if b.0 <= *seg_start && b.1 >= *seg_end {
                    if !initials.contains(&b.2) {
                        initials.push(b.2.clone());
                    }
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
pub fn build_segment_ics(
    segment_uid: &str,
    summary: &str,
    start_at: &str,
    end_at: &str,
    all_day: bool,
) -> String {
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
        let start_date_str = &start_at[..10];
        let dtstart = start_date_str.replace('-', "");

        let end_date_str = &end_at[..10];
        let end_date = NaiveDate::parse_from_str(end_date_str, "%Y-%m-%d")
            .unwrap_or_else(|_| NaiveDate::from_ymd_opt(2026, 1, 1).unwrap());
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

    ics
}

/// Push a single merged segment to CalDAV.
pub async fn push_single_segment(
    http_client: &reqwest::Client,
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
    log::info!("Push Segment {} ({}) -> {}", segment_hash, summary, resource_url);

    let etag: Option<String> = sqlx::query(
        "SELECT caldav_etag FROM caldav_push_log WHERE item_type = 'blocker_segment' AND item_id = ?",
    )
    .bind(segment_hash)
    .fetch_optional(db)
    .await
    .map_err(|e| format!("DB-Fehler: {}", e))?
    .and_then(|row| row.get("caldav_etag"));

    let ics_body = build_segment_ics(segment_uid, summary, start_at, end_at, all_day);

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

    sqlx::query(
        "INSERT INTO caldav_push_log (item_type, item_id, caldav_uid, caldav_href, caldav_etag) \
         VALUES ('blocker_segment', ?, ?, ?, ?) \
         ON CONFLICT(item_type, item_id) DO UPDATE SET \
           caldav_etag=excluded.caldav_etag, caldav_href=excluded.caldav_href, updated_at=datetime('now')",
    )
    .bind(segment_hash)
    .bind(segment_uid)
    .bind(&resource_url)
    .bind(&new_etag)
    .execute(db)
    .await
    .map_err(|e| format!("DB-Fehler beim Speichern des Push-Logs: {}", e))?;

    Ok(())
}

// ---------------------------------------------------------------------------
// VEVENT generation: Blockers
// ---------------------------------------------------------------------------

/// Build a complete VCALENDAR string for a single blocker.
///
/// All-day events use `VALUE=DATE` format with exclusive DTEND (day after last day).
/// Timed events use `DTSTART;TZID=Europe/Berlin` format.
pub fn build_blocker_ics(
    blocker_uid: &str,
    title: &str,
    start_at: &str,
    end_at: &str,
    all_day: bool,
    member_name: &str,
    note: Option<&str>,
    manager_notes: Option<&str>,
) -> String {
    let dtstamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();

    let mut ics = String::new();

    // VCALENDAR envelope
    ics.push_str("BEGIN:VCALENDAR\r\n");
    ics.push_str("VERSION:2.0\r\n");
    ics.push_str("PRODID:-//BandCal//BandCal 1.0//DE\r\n");

    // VTIMEZONE block
    ics.push_str(VTIMEZONE_BERLIN);

    // VEVENT
    ics.push_str("BEGIN:VEVENT\r\n");
    ics.push_str(&format!("UID:{}\r\n", blocker_uid));
    ics.push_str(&format!("DTSTAMP:{}\r\n", dtstamp));

    if all_day {
        // All-day: VALUE=DATE format
        // Parse date portion from start_at (first 10 chars: YYYY-MM-DD)
        let start_date_str = &start_at[..10];
        let dtstart = start_date_str.replace('-', "");

        // DTEND is exclusive in VALUE=DATE: parse end date and add 1 day
        let end_date_str = &end_at[..10];
        let end_date = NaiveDate::parse_from_str(end_date_str, "%Y-%m-%d")
            .unwrap_or_else(|_| NaiveDate::from_ymd_opt(2026, 1, 1).unwrap());
        let dtend_date = end_date + TimeDelta::days(1);
        let dtend = dtend_date.format("%Y%m%d").to_string();

        ics.push_str(&format!("DTSTART;VALUE=DATE:{}\r\n", dtstart));
        ics.push_str(&format!("DTEND;VALUE=DATE:{}\r\n", dtend));
    } else {
        // Timed: TZID=Europe/Berlin format
        ics.push_str(&format!(
            "DTSTART;TZID=Europe/Berlin:{}\r\n",
            to_berlin_local(start_at)
        ));
        ics.push_str(&format!(
            "DTEND;TZID=Europe/Berlin:{}\r\n",
            to_berlin_local(end_at)
        ));
    }

    // SUMMARY: prefixed with member name for shared calendar visibility
    let summary = format!("{} - {}", member_name, title);
    ics.push_str(&fold_line(&format!("SUMMARY:{}", escape_text(&summary))));

    // DESCRIPTION
    let mut desc = match note {
        Some(n) => format!("Sperrtermin von {}\\n{}", member_name, escape_text(n)),
        None => format!("Sperrtermin von {}", member_name),
    };
    if let Some(mn) = manager_notes {
        if !mn.is_empty() {
            desc.push_str(&format!("\\n\\nManager-Notizen:\\n{}", escape_text(mn)));
        }
    }
    ics.push_str(&fold_line(&format!("DESCRIPTION:{}", desc)));

    ics.push_str("TRANSP:OPAQUE\r\n");
    ics.push_str("STATUS:CONFIRMED\r\n");

    ics.push_str("END:VEVENT\r\n");
    ics.push_str("END:VCALENDAR\r\n");

    ics
}

// ---------------------------------------------------------------------------
// VEVENT generation: Events
// ---------------------------------------------------------------------------

/// Build a complete VCALENDAR string for a BandCal event.
///
/// Includes event type in SUMMARY, member names in DESCRIPTION,
/// and maps BandCal status to RFC 5545 status.
pub fn build_event_ics(event: &Event, member_names: &[String]) -> String {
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
        let start_date_str = &event.start_at[..10];
        let dtstart_date = start_date_str.replace('-', "");

        let end_date_str = &event.end_at[..10];
        let end_date = NaiveDate::parse_from_str(end_date_str, "%Y-%m-%d")
            .unwrap_or_else(|_| NaiveDate::from_ymd_opt(2026, 1, 1).unwrap());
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

    // DESCRIPTION: include event description + participant list + manager notes
    let participants = format!("Teilnehmer: {}", member_names.join(", "));
    let mut desc = match &event.description {
        Some(d) if !d.is_empty() => format!("{}\\n\\n{}", escape_text(d), participants),
        _ => participants,
    };
    if let Some(ref mn) = event.manager_notes {
        if !mn.is_empty() {
            desc.push_str(&format!("\\n\\nManager-Notizen:\\n{}", escape_text(mn)));
        }
    }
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

    ics
}

// ---------------------------------------------------------------------------
// Push orchestration: single blocker
// ---------------------------------------------------------------------------

/// Push a single blocker to CalDAV. Creates or updates the resource.
/// Upserts the tracking record in `caldav_push_log`.
pub async fn push_single_blocker(
    http_client: &reqwest::Client,
    db: &sqlx::SqlitePool,
    base_calendar_url: &str,
    username: &str,
    password: &str,
    blocker_id: i64,
    title: &str,
    start_at: &str,
    end_at: &str,
    all_day: bool,
    member_name: &str,
    note: Option<&str>,
    manager_notes: Option<&str>,
) -> Result<(), String> {
    let caldav_uid = format!("bandcal-blocker-{}@bandcal.app", blocker_id);

    // Always compute resource URL fresh from base_calendar_url (never reuse stale href from push_log)
    // Ensure trailing slash so path segment joins correctly
    let base = if base_calendar_url.ends_with('/') {
        base_calendar_url.to_string()
    } else {
        format!("{}/", base_calendar_url)
    };
    let resource_url = format!("{}bandcal-blocker-{}.ics", base, blocker_id);
    log::info!("Push Blocker {} -> {}", blocker_id, resource_url);

    // Only fetch etag from push_log for conditional update
    let etag: Option<String> = sqlx::query(
        "SELECT caldav_etag FROM caldav_push_log WHERE item_type = 'blocker' AND item_id = ?",
    )
    .bind(blocker_id)
    .fetch_optional(db)
    .await
    .map_err(|e| format!("DB-Fehler: {}", e))?
    .and_then(|row| row.get("caldav_etag"));

    // Generate ICS
    let ics_body = build_blocker_ics(&caldav_uid, title, start_at, end_at, all_day, member_name, note, manager_notes);

    // PUT to CalDAV
    let new_etag = client::caldav_put(
        http_client,
        &resource_url,
        username,
        password,
        &ics_body,
        etag.as_deref(),
    )
    .await?;

    log::info!("Blocker {} gepusht, ETag={:?}", blocker_id, new_etag);

    // Upsert push_log
    sqlx::query(
        "INSERT INTO caldav_push_log (item_type, item_id, caldav_uid, caldav_href, caldav_etag) \
         VALUES ('blocker', ?, ?, ?, ?) \
         ON CONFLICT(item_type, item_id) DO UPDATE SET \
           caldav_etag=excluded.caldav_etag, caldav_href=excluded.caldav_href, updated_at=datetime('now')",
    )
    .bind(blocker_id)
    .bind(&caldav_uid)
    .bind(&resource_url)
    .bind(&new_etag)
    .execute(db)
    .await
    .map_err(|e| format!("DB-Fehler beim Speichern des Push-Logs: {}", e))?;

    Ok(())
}

// ---------------------------------------------------------------------------
// Push orchestration: single event
// ---------------------------------------------------------------------------

/// Push a single event to CalDAV. Creates or updates the resource.
/// Upserts the tracking record in `caldav_push_log`.
pub async fn push_single_event(
    http_client: &reqwest::Client,
    db: &sqlx::SqlitePool,
    base_calendar_url: &str,
    username: &str,
    password: &str,
    event: &Event,
    member_names: &[String],
) -> Result<(), String> {
    let caldav_uid = format!("{}@bandcal.app", event.uid);

    // Always compute resource URL fresh from base_calendar_url (never reuse stale href from push_log)
    // Ensure trailing slash so path segment joins correctly
    let base = if base_calendar_url.ends_with('/') {
        base_calendar_url.to_string()
    } else {
        format!("{}/", base_calendar_url)
    };
    let resource_url = format!("{}{}.ics", base, event.uid);
    log::info!("Push Event {} (uid={}) -> {}", event.id, event.uid, resource_url);

    // Only fetch etag from push_log for conditional update
    let etag: Option<String> = sqlx::query(
        "SELECT caldav_etag FROM caldav_push_log WHERE item_type = 'event' AND item_id = ?",
    )
    .bind(event.id)
    .fetch_optional(db)
    .await
    .map_err(|e| format!("DB-Fehler: {}", e))?
    .and_then(|row| row.get("caldav_etag"));

    // Generate ICS
    let ics_body = build_event_ics(event, member_names);

    // PUT to CalDAV
    let new_etag = client::caldav_put(
        http_client,
        &resource_url,
        username,
        password,
        &ics_body,
        etag.as_deref(),
    )
    .await?;

    log::info!("Event {} gepusht, ETag={:?}", event.id, new_etag);

    // Upsert push_log
    sqlx::query(
        "INSERT INTO caldav_push_log (item_type, item_id, caldav_uid, caldav_href, caldav_etag) \
         VALUES ('event', ?, ?, ?, ?) \
         ON CONFLICT(item_type, item_id) DO UPDATE SET \
           caldav_etag=excluded.caldav_etag, caldav_href=excluded.caldav_href, updated_at=datetime('now')",
    )
    .bind(event.id)
    .bind(&caldav_uid)
    .bind(&resource_url)
    .bind(&new_etag)
    .execute(db)
    .await
    .map_err(|e| format!("DB-Fehler beim Speichern des Push-Logs: {}", e))?;

    Ok(())
}

// ---------------------------------------------------------------------------
// Delete pushed item from CalDAV
// ---------------------------------------------------------------------------

/// Delete a previously pushed item from the CalDAV server.
/// Removes the tracking record from `caldav_push_log`.
/// No-op if the item was never pushed.
pub async fn delete_pushed_item(
    http_client: &reqwest::Client,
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
            client::caldav_delete(http_client, resource_url, username, password, etag.as_deref())
                .await?;
        }

        // Remove tracking record
        sqlx::query("DELETE FROM caldav_push_log WHERE item_type = ? AND item_id = ?")
            .bind(item_type)
            .bind(item_id)
            .execute(db)
            .await
            .map_err(|e| format!("DB-Fehler beim Loeschen des Push-Logs: {}", e))?;
    } else {
        // If not found in push_log: no-op (was never pushed)
        log::debug!("Kein Push-Log fuer {} {} -- uebersprungen", item_type, item_id);
    }

    Ok(())
}

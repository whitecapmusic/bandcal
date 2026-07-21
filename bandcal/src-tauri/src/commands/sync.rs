//! `full_sync(notify)` -- der konsolidierte Sync-Orchestrator (SYNC-01/ENH-01).
//!
//! Ersetzt die heutige 5-Command-Kette im Frontend durch EINE einzige
//! abbrechbare Backend-Operation: Feeds -> iCloud (Import+Apply+Push+Pull) ->
//! E-Mails, unter genau EINEM `try_begin_cancellable`-Guard, ausschliesslich
//! `_inner`-Aufrufe (Deadlock-Konvention, siehe 02-RESEARCH.md Pitfall 1).
//!
//! `sync_and_notify` (caldav.rs) bleibt bis zu seiner Entfernung in Plan
//! 02-03 (D-13) unangetastet bestehen -- `full_sync` ist die neue,
//! zu bevorzugende Oberflaeche und wird in Task 2 vollstaendig implementiert.

use crate::commands::blockers::{sync_all_feeds_inner, SyncError};
use crate::commands::caldav::{
    apply_icloud_changes_inner, push_blockers_to_caldav_inner, push_events_to_caldav_inner,
    sync_caldav_blockers_inner, sync_caldav_inner,
};
use crate::commands::mail::{send_cancel_inner, send_invitation_inner};
use crate::commands::settings::get_settings_inner;
use crate::{
    db::AppState,
    error::{AppError, Result},
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::State;

// ---------------------------------------------------------------------------
// Progress event types (D-01/D-02)
// ---------------------------------------------------------------------------

/// Die drei Sammel-Phasen von `full_sync` (D-02: keine separaten Sub-Phasen,
/// Flackern vermeiden).
#[derive(Debug, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncPhase {
    Feeds,
    Icloud,
    Emails,
}

/// Event `full_sync_progress` (bewusst NEU -- das bestehende `sync_progress`-
/// Schema bleibt fuer `sync_all_feeds`/`sync_single_member_feed` unveraendert,
/// RESEARCH.md Anti-Pattern 4). Wird von `full_sync_inner` selbst und, fuer die
/// iCloud-Push-Zaehler (W1), von `push_events_to_caldav_inner`/
/// `push_blockers_to_caldav_inner` in caldav.rs ueber `emit_progress` emittiert.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FullSyncProgress {
    pub phase: SyncPhase,
    /// Deutsches Phasen-Label, z. B. "Feeds werden synchronisiert…".
    pub label: String,
    pub done: Option<usize>,
    pub total: Option<usize>,
}

/// Emittiert ein `full_sync_progress`-Event, sofern ein `AppHandle` vorhanden
/// ist (app=None im Testpfad, 02-VALIDATION.md verbietet Mock-AppHandle-
/// Infrastruktur). `pub(crate)`, damit die Push-_inner-Funktionen in caldav.rs
/// denselben Helper fuer ihre Per-Item-Zaehler nutzen koennen (W1).
pub(crate) fn emit_progress(
    app: Option<&tauri::AppHandle>,
    phase: SyncPhase,
    label: &str,
    done: Option<usize>,
    total: Option<usize>,
) {
    if let Some(app) = app {
        use tauri::Emitter;
        let _ = app.emit(
            "full_sync_progress",
            FullSyncProgress {
                phase,
                label: label.to_string(),
                done,
                total,
            },
        );
    }
}

// ---------------------------------------------------------------------------
// Result type (D-10/D-12/B6)
// ---------------------------------------------------------------------------

/// Aggregiertes Ergebnis von `full_sync`. Fasst die Zaehler aller drei Phasen
/// zusammen und liefert ein eindeutig auswertbares `success`-Feld (D-12), das
/// das Frontend ohne Heuristik pruefen kann.
#[derive(Debug, serde::Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct FullSyncResult {
    // --- Phase 1: Feeds ---
    pub feeds_succeeded: usize,
    pub feeds_failed: Vec<SyncError>,
    pub feeds_skipped_no_feed: usize,

    // --- Phase 2: iCloud (Import + Apply + Push Events + Push Blockers + Pull Blockers, D-02 zusammengefasst) ---
    pub icloud_synced: i64,
    pub icloud_deleted: usize,
    pub events_pushed: usize,
    pub blockers_pushed: usize,
    pub blockers_pulled: usize,
    /// Nicht-fatale Fehler aus Import/Apply/Push/Pull (D-09: blockieren die
    /// Mail-Phase NICHT).
    pub icloud_errors: Vec<String>,
    /// D-09/CAL-03-Erbe: gesetzt, wenn die Loesch-Erkennung fuer diesen Lauf
    /// ausgesetzt wurde (Skip-Quote > 10%).
    pub icloud_sync_warning: Option<String>,

    /// B6-Pflichtfeld: nicht-fatale Per-Event-CalDAV-Fehler aus
    /// `sync_caldav_inner` (M11-Seeding) UND die drei H-3-Mail-Erkennungs-
    /// Query-Fehler. Ohne dieses Feld waere "zero errors of any kind" (D-12)
    /// aus dem Result nicht berechenbar (AUD-049-Klasse Silent-Failure).
    pub sync_errors: Vec<String>,

    // --- Phase 3: E-Mails (nur befuellt wenn notify=true) ---
    pub new_emails_sent: i64,
    pub update_emails_sent: i64,
    pub cancel_emails_sent: i64,
    pub email_errors: Vec<String>,

    /// D-10: gesetzt, wenn einer der beiden vormals hart-fatalen Pfade
    /// (iCloud-Import `sync_caldav_inner` oder `get_settings_inner`)
    /// fehlschlug. Die Mail-Phase wurde in diesem Fall NICHT ausgefuehrt; die
    /// bis dahin gesammelten Feed-/iCloud-Zaehler bleiben trotzdem sichtbar.
    pub fatal_error: Option<String>,

    /// true, wenn `full_sync` per User-Abbruch vorzeitig zurueckkehrte -- alle
    /// obigen Zaehler sind der Teil-Stand bis zum Abbruch.
    pub cancelled: bool,

    /// D-12 woertlich: true genau dann, wenn der Lauf komplett fehlerfrei und
    /// nicht abgebrochen durchlief (inkl. `sync_errors`, Checker-Befund B6).
    /// Wird von `compute_success` berechnet und von `full_sync` vor der
    /// Rueckgabe gesetzt.
    pub success: bool,
}

/// D-12 woertlich: "fehlerfreier Durchlauf -- zero errors of any kind". true
/// nur, wenn ALLE Fehlerklassen leer sind, kein `fatal_error`, keine Skip-
/// Quoten-Warnung und kein Abbruch. Als reine Funktion, damit sie (Task 3)
/// isoliert unit-testbar ist.
pub(crate) fn compute_success(r: &FullSyncResult) -> bool {
    !r.cancelled
        && r.fatal_error.is_none()
        && r.feeds_failed.is_empty()
        && r.icloud_errors.is_empty()
        && r.sync_errors.is_empty()
        && r.email_errors.is_empty()
        && r.icloud_sync_warning.is_none()
}

// ---------------------------------------------------------------------------
// Public command
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn full_sync(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    notify: bool,
) -> Result<FullSyncResult> {
    // D-11: identischer Kollisions-String wie an allen anderen sieben
    // try_begin_cancellable-Aufrufstellen (Plan 02-01). Genau EIN Guard fuer
    // die gesamte Operation (D-11/SYNC-01) -- full_sync_inner haelt selbst nie
    // den Lock (Signatur nimmt &SqlitePool statt State, Deadlock-Konvention).
    let _guard = state.try_begin_cancellable().ok_or_else(|| {
        AppError::Other("Es läuft bereits ein Sync — bitte warten oder abbrechen".to_string())
    })?;
    let mut result = full_sync_inner(&state.db, Some(&app), &state.sync_cancel, notify).await?;
    result.success = compute_success(&result);
    Ok(result)
}

/// Orchestriert Feeds -> iCloud -> E-Mails unter einem einzigen, extern
/// gehaltenen Guard. Ruft ausschliesslich `_inner`-Funktionen auf (nie einen
/// geguardeten Public-Command) -- typseitig erzwungen durch `&SqlitePool`
/// statt `State<'_, AppState>` (SYNC-01, Selbst-Deadlock-Vermeidung).
///
/// `cancel` MUSS `&Arc<AtomicBool>` sein (nicht `&AtomicBool`, Checker-Befund
/// B1): die CalDAV-_inner-Familie (`sync_caldav_inner`, `push_events_to_caldav_inner`,
/// `push_blockers_to_caldav_inner`, `sync_caldav_blockers_inner`) nimmt
/// `&Arc<AtomicBool>`; `sync_all_feeds_inner` nimmt bewusst `&AtomicBool`
/// (Plan 02-01) -- Deref-Koerzierung deckt genau diese eine Aufrufstelle ab,
/// die Gegenrichtung existiert nicht. Diese Asymmetrie ist beabsichtigt.
pub(crate) async fn full_sync_inner(
    db: &sqlx::SqlitePool,
    app: Option<&tauri::AppHandle>,
    cancel: &Arc<AtomicBool>,
    notify: bool,
) -> Result<FullSyncResult> {
    log::info!("full_sync gestartet (notify={})", notify);
    let mut result = FullSyncResult::default();

    // =========================================================================
    // PHASE FEEDS
    // =========================================================================
    emit_progress(
        app,
        SyncPhase::Feeds,
        "Feeds werden synchronisiert…",
        None,
        None,
    );
    match sync_all_feeds_inner(db, app, cancel).await {
        Err(e) => {
            log::warn!("full_sync: Feed-Sync fehlgeschlagen: {}", e);
            result.fatal_error = Some(format!("Feed-Sync fehlgeschlagen: {}", e));
            return Ok(result);
        }
        Ok(r) => {
            result.feeds_succeeded = r.succeeded;
            result.feeds_failed = r.failed;
            result.feeds_skipped_no_feed = r.skipped_no_feed;
            if r.cancelled {
                log::info!(
                    "full_sync: nach Feed-Phase abgebrochen ({} von {} Feeds erledigt)",
                    result.feeds_succeeded,
                    result.feeds_succeeded + result.feeds_failed.len()
                );
                result.cancelled = true;
                return Ok(result);
            }
        }
    }

    // =========================================================================
    // PHASE ICLOUD (Import + Apply + Event-Push + Blocker-Push + Blocker-Pull,
    // D-02: eine Sammel-Phase)
    // =========================================================================
    emit_progress(
        app,
        SyncPhase::Icloud,
        "iCloud wird synchronisiert…",
        None,
        None,
    );

    // Kritischer Zusatzfund #1 (Pitfall 3/D-10): match statt `?` -- ein nackter
    // Err wuerde die bereits gelaufene Feed-Phase kommentarlos verschlucken.
    let sync_result = match sync_caldav_inner(db, cancel).await {
        Err(e) => {
            log::warn!("full_sync: iCloud-Import fehlgeschlagen: {}", e);
            result.fatal_error = Some(format!("iCloud-Import fehlgeschlagen: {}", e));
            return Ok(result);
        }
        Ok(r) => r,
    };
    result.icloud_synced = sync_result.synced as i64;
    result.icloud_sync_warning = sync_result.sync_warning;
    // B6/M11: nicht-fatale Per-Event-CalDAV-Fehler aus sync_caldav_inner in
    // sync_errors uebernehmen -- exakt das M11-Seeding aus sync_and_notify
    // (caldav.rs). Ohne dieses Seeding waere ein Lauf mit stillen Per-Event-
    // Fehlern faelschlich "fehlerfrei" (AUD-049-Klasse).
    result
        .sync_errors
        .extend(sync_result.errors.into_iter().map(|e| format!("Sync: {}", e)));
    if sync_result.cancelled {
        log::info!("full_sync: nach iCloud-Import abgebrochen");
        result.cancelled = true;
        return Ok(result);
    }

    // Apply iCloud changes to forwarded BandCal events (non-fatal, D-09).
    match apply_icloud_changes_inner(db).await {
        Ok((modified, cancelled_count)) => {
            if modified > 0 || cancelled_count > 0 {
                log::info!(
                    "full_sync: {} Events aktualisiert, {} abgesagt",
                    modified,
                    cancelled_count
                );
            }
        }
        Err(e) => {
            log::warn!("full_sync: Apply-Changes-Fehler: {}", e);
            result.icloud_errors.push(format!("Apply-Changes: {}", e));
        }
    }

    // Push events to iCloud (non-fatal, D-09) + cancel propagation.
    match push_events_to_caldav_inner(db, cancel, app).await {
        Ok(r) if r.cancelled => {
            log::info!("full_sync: Event-Push abgebrochen");
            result.events_pushed = r.pushed;
            result.icloud_deleted += r.deleted;
            result.icloud_errors.extend(r.errors);
            result.cancelled = true;
            return Ok(result);
        }
        Ok(r) => {
            result.events_pushed = r.pushed;
            result.icloud_deleted += r.deleted;
            result.icloud_errors.extend(r.errors);
        }
        Err(e) => {
            log::warn!("full_sync: Event-Push-Fehler: {}", e);
            result.icloud_errors.push(format!("Event-Push: {}", e));
        }
    }

    // Push blockers to iCloud (non-fatal, D-09) + cancel propagation.
    match push_blockers_to_caldav_inner(db, cancel, app).await {
        Ok(r) if r.cancelled => {
            log::info!("full_sync: Blocker-Push abgebrochen");
            result.blockers_pushed = r.pushed;
            result.icloud_deleted += r.deleted;
            result.icloud_errors.extend(r.errors);
            result.cancelled = true;
            return Ok(result);
        }
        Ok(r) => {
            result.blockers_pushed = r.pushed;
            result.icloud_deleted += r.deleted;
            result.icloud_errors.extend(r.errors);
        }
        Err(e) => {
            log::warn!("full_sync: Blocker-Push-Fehler: {}", e);
            result.icloud_errors.push(format!("Blocker-Push: {}", e));
        }
    }

    // Pull blockers from iCloud blocker calendar (non-fatal, D-09).
    match sync_caldav_blockers_inner(db, cancel).await {
        Ok(r) => {
            result.blockers_pulled = r.synced;
            result.icloud_deleted += r.deleted;
            result.icloud_errors.extend(r.errors);
            if result.icloud_sync_warning.is_none() {
                result.icloud_sync_warning = r.sync_warning;
            }
        }
        Err(e) => {
            log::warn!("full_sync: Blocker-Pull-Fehler: {}", e);
            result.icloud_errors.push(format!("Blocker-Pull: {}", e));
        }
    }

    // Phasen-Grenz-Kurzschluss: ein waehrend der iCloud-Phase gesetztes
    // Cancel-Flag darf keinesfalls in die Mail-Phase durchsickern (SYNC-02).
    if cancel.load(Ordering::SeqCst) {
        log::info!("full_sync: Abbruch an der Phasengrenze iCloud -> E-Mails");
        result.cancelled = true;
        return Ok(result);
    }

    if !notify {
        result.success = compute_success(&result);
        return Ok(result);
    }

    // =========================================================================
    // PHASE EMAILS (nur wenn notify=true)
    // =========================================================================
    let app = match app {
        Some(a) => a,
        None => {
            // Nur im Test erreichbar (app=None, 02-VALIDATION.md verbietet
            // Mock-AppHandle-Infrastruktur) -- der Produktionspfad hat immer
            // Some(app). Mail-Phase ueberspringen, Teilergebnis zurueckgeben.
            result.success = compute_success(&result);
            return Ok(result);
        }
    };

    emit_progress(
        Some(app),
        SyncPhase::Emails,
        "E-Mails werden versendet…",
        None,
        None,
    );

    // Kritischer Zusatzfund #2 (Pitfall 3/D-10): match statt `?` -- der zweite
    // vormals hart-fatale Pfad (caldav.rs get_settings_inner-Aufruf).
    let settings = match get_settings_inner(db).await {
        Ok(s) => s,
        Err(e) => {
            log::warn!("full_sync: Settings-Laden fehlgeschlagen: {}", e);
            result.fatal_error = Some(format!("Settings-Laden fehlgeschlagen: {}", e));
            return Ok(result);
        }
    };

    let enabled_types: Vec<String> = settings
        .enabled_event_types
        .split(',')
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    if enabled_types.is_empty() {
        log::info!("full_sync: keine aktivierten Event-Typen, ueberspringe E-Mail-Versand");
        result.success = compute_success(&result);
        return Ok(result);
    }

    let type_placeholders: String = enabled_types
        .iter()
        .map(|_| "?")
        .collect::<Vec<_>>()
        .join(",");

    // Find NEW events: enabled type, assigned members, NOT CANCELLED, no
    // successful REQUEST send yet.
    let new_events_sql = format!(
        "SELECT DISTINCT e.id FROM events e \
         INNER JOIN event_members em ON em.event_id = e.id \
         WHERE LOWER(e.event_type) IN ({}) \
         AND e.status != 'CANCELLED' \
         AND e.end_at >= datetime('now') \
         AND NOT EXISTS ( \
           SELECT 1 FROM event_send_log esl \
           WHERE esl.event_id = e.id AND esl.method = 'REQUEST' AND esl.status = 'sent' \
         )",
        type_placeholders
    );
    let mut new_query = sqlx::query_scalar::<_, i64>(&new_events_sql);
    for t in &enabled_types {
        new_query = new_query.bind(t.as_str());
    }
    // H-3/B6: ein DB-Fehler hier darf nicht still als "keine neuen Events"
    // gelesen werden (der User saehe "0 Mails", obwohl Einladungen faellig
    // waren) -- in sync_errors surfacen (M11-Muster) statt zu verschlucken.
    let new_event_ids: Vec<i64> = match new_query.fetch_all(db).await {
        Ok(ids) => ids,
        Err(e) => {
            log::warn!("full_sync: Abfrage neuer Events fehlgeschlagen: {}", e);
            result
                .sync_errors
                .push(format!("E-Mail-Erkennung (neue Events): {}", e));
            Vec::new()
        }
    };

    // Find UPDATED events: enabled type, assigned members, NOT CANCELLED,
    // sequence > max sequence_sent.
    let updated_events_sql = format!(
        "SELECT DISTINCT e.id FROM events e \
         INNER JOIN event_members em ON em.event_id = e.id \
         WHERE LOWER(e.event_type) IN ({}) \
         AND e.status != 'CANCELLED' \
         AND e.end_at >= datetime('now') \
         AND EXISTS ( \
           SELECT 1 FROM event_send_log esl \
           WHERE esl.event_id = e.id AND esl.method = 'REQUEST' AND esl.status = 'sent' \
         ) \
         AND e.sequence > ( \
           SELECT COALESCE(MAX(esl2.sequence_sent), -1) FROM event_send_log esl2 \
           WHERE esl2.event_id = e.id AND esl2.method = 'REQUEST' AND esl2.status = 'sent' \
         )",
        type_placeholders
    );
    let mut upd_query = sqlx::query_scalar::<_, i64>(&updated_events_sql);
    for t in &enabled_types {
        upd_query = upd_query.bind(t.as_str());
    }
    let updated_event_ids: Vec<i64> = match upd_query.fetch_all(db).await {
        Ok(ids) => ids,
        Err(e) => {
            log::warn!(
                "full_sync: Abfrage aktualisierter Events fehlgeschlagen: {}",
                e
            );
            result
                .sync_errors
                .push(format!("E-Mail-Erkennung (aktualisierte Events): {}", e));
            Vec::new()
        }
    };

    // Find CANCELLED events that still owe a CANCEL mail.
    let cancelled_events_sql = format!(
        "SELECT DISTINCT e.id FROM events e \
         INNER JOIN event_members em ON em.event_id = e.id \
         WHERE LOWER(e.event_type) IN ({}) \
         AND e.status = 'CANCELLED' \
         AND EXISTS ( \
           SELECT 1 FROM event_send_log esl \
           WHERE esl.event_id = e.id AND esl.method = 'REQUEST' AND esl.status = 'sent' \
         ) \
         AND e.sequence > ( \
           SELECT COALESCE(MAX(esl2.sequence_sent), -1) FROM event_send_log esl2 \
           WHERE esl2.event_id = e.id AND esl2.method = 'CANCEL' AND esl2.status = 'sent' \
         )",
        type_placeholders
    );
    let mut cancel_query = sqlx::query_scalar::<_, i64>(&cancelled_events_sql);
    for t in &enabled_types {
        cancel_query = cancel_query.bind(t.as_str());
    }
    // H-3: ein DB-Fehler hier wuerde faellige CANCEL-Mails still unterdruecken
    // -- der sicherheitskritischste der drei Erkennungs-Pfade.
    let cancelled_event_ids: Vec<i64> = match cancel_query.fetch_all(db).await {
        Ok(ids) => ids,
        Err(e) => {
            log::warn!("full_sync: Abfrage abgesagter Events fehlgeschlagen: {}", e);
            result
                .sync_errors
                .push(format!("E-Mail-Erkennung (abgesagte Events): {}", e));
            Vec::new()
        }
    };

    log::info!(
        "full_sync: {} neue, {} aktualisierte, {} abgesagte Events fuer E-Mail-Versand",
        new_event_ids.len(),
        updated_event_ids.len(),
        cancelled_event_ids.len()
    );

    let combined_total = new_event_ids.len() + updated_event_ids.len() + cancelled_event_ids.len();
    let mut mail_done = 0usize;

    // M12: EIN SMTP-Transport fuer den gesamten Lauf statt eines Handschlags
    // pro Event. Graceful fallback: bei fehlendem/nicht erreichbarem SMTP wird
    // None an die _inner-Fns gereicht, die dann pro Event selbst auf-/testen.
    let shared_mailer: Option<lettre::AsyncSmtpTransport<lettre::Tokio1Executor>> =
        match crate::commands::mail::build_mailer_from_db(db).await {
            Ok(m) => match m.test_connection().await {
                Ok(true) => Some(m),
                _ => {
                    log::warn!(
                        "full_sync: SMTP nicht erreichbar – Pro-Event-Verbindungsaufbau als Fallback"
                    );
                    None
                }
            },
            Err(e) => {
                log::warn!(
                    "full_sync: SMTP-Transport-Aufbau fehlgeschlagen ({}), Pro-Event-Aufbau als Fallback",
                    e
                );
                None
            }
        };

    // Send emails for NEW events (SYNC-04: Cancel-Check vor jedem einzelnen
    // send_invitation_inner-Aufruf -- Event-Granularitaet, nicht Per-Mail-
    // Granularitaet).
    for event_id in &new_event_ids {
        if cancel.load(Ordering::SeqCst) {
            log::info!(
                "full_sync: Mailversand abgebrochen ({} von {} bereits versendet, NEW-Schleife)",
                mail_done,
                combined_total
            );
            result.cancelled = true;
            return Ok(result);
        }
        match send_invitation_inner(db, app, *event_id, shared_mailer.as_ref(), Some(&settings))
            .await
        {
            Ok(r) => {
                result.new_emails_sent += r.succeeded as i64;
                result.email_errors.extend(r.errors);
            }
            Err(e) => {
                result
                    .email_errors
                    .push(format!("Event {}: {}", event_id, e));
            }
        }
        mail_done += 1;
        emit_progress(
            Some(app),
            SyncPhase::Emails,
            "E-Mails werden versendet…",
            Some(mail_done),
            Some(combined_total),
        );
    }

    // Send emails for UPDATED events.
    for event_id in &updated_event_ids {
        if cancel.load(Ordering::SeqCst) {
            log::info!(
                "full_sync: Mailversand abgebrochen ({} von {} bereits versendet, UPDATED-Schleife)",
                mail_done,
                combined_total
            );
            result.cancelled = true;
            return Ok(result);
        }
        match send_invitation_inner(db, app, *event_id, shared_mailer.as_ref(), Some(&settings))
            .await
        {
            Ok(r) => {
                result.update_emails_sent += r.succeeded as i64;
                result.email_errors.extend(r.errors);
            }
            Err(e) => {
                result
                    .email_errors
                    .push(format!("Event {}: {}", event_id, e));
            }
        }
        mail_done += 1;
        emit_progress(
            Some(app),
            SyncPhase::Emails,
            "E-Mails werden versendet…",
            Some(mail_done),
            Some(combined_total),
        );
    }

    // Send CANCEL mails for CANCELLED events. Am sicherheitskritischsten --
    // unwiderrufliche Absage-Mails.
    for event_id in &cancelled_event_ids {
        if cancel.load(Ordering::SeqCst) {
            log::info!(
                "full_sync: Mailversand abgebrochen ({} von {} bereits versendet, CANCELLED-Schleife)",
                mail_done,
                combined_total
            );
            result.cancelled = true;
            return Ok(result);
        }
        // `mutate_status_and_seq = false`: das Event ist bereits CANCELLED mit
        // bereits erhoehter Sequenz -- wir senden nur die CANCEL-Mail mit der
        // bestehenden Sequenz.
        match send_cancel_inner(
            db,
            app,
            *event_id,
            None,
            false,
            shared_mailer.as_ref(),
            Some(&settings),
        )
        .await
        {
            Ok(r) => {
                result.cancel_emails_sent += r.succeeded as i64;
                result.email_errors.extend(r.errors);
            }
            Err(e) => {
                result
                    .email_errors
                    .push(format!("Event {} (CANCEL): {}", event_id, e));
            }
        }
        mail_done += 1;
        emit_progress(
            Some(app),
            SyncPhase::Emails,
            "E-Mails werden versendet…",
            Some(mail_done),
            Some(combined_total),
        );
    }

    log::info!(
        "full_sync abgeschlossen: {} synchronisiert, {} neue E-Mails, {} Update-E-Mails, {} CANCEL-E-Mails, {} E-Mail-Fehler, {} Sync-Fehler",
        result.icloud_synced,
        result.new_emails_sent,
        result.update_emails_sent,
        result.cancel_emails_sent,
        result.email_errors.len(),
        result.sync_errors.len()
    );

    result.cancelled = false;
    result.success = compute_success(&result);
    Ok(result)
}

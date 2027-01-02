//! `full_sync(notify)` -- der konsolidierte Sync-Orchestrator (SYNC-01/ENH-01).
//!
//! Ersetzt die heutige 5-Command-Kette im Frontend durch EINE einzige
//! abbrechbare Backend-Operation: Feeds -> iCloud (Import+Apply+Push+Pull) ->
//! E-Mails, unter genau EINEM `try_begin_cancellable`-Guard, ausschliesslich
//! `_inner`-Aufrufe (Deadlock-Konvention, siehe 02-RESEARCH.md Pitfall 1).
//!
//! `full_sync` ist die alleinige Sync-Oberflaeche -- der vormalige
//! kombinierte Sync-und-Mail-Command wurde in Plan 02-03 (D-13) ersatzlos
//! entfernt.

use crate::commands::blockers::{sync_all_feeds_inner, SyncError};
use crate::commands::caldav::{
    apply_icloud_changes_inner_at, push_blockers_to_caldav_inner, push_events_to_caldav_inner,
    sync_caldav_blockers_inner, sync_caldav_run_at, unconfirmed_caldav_server, PushCaldavResponse,
};
use crate::commands::mail::{send_cancel_inner, send_invitation_inner};
use crate::commands::settings::get_settings_inner;
use crate::logging::{error_for_log, error_text_for_log};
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
    /// Nicht-fatale Feed-/RRULE-Warnungen aus der Feed-Phase (D-06-Serien-Skip,
    /// BLOCK-08/D-02-366-Cap; Plan 03-05 Task 3) -- NICHT success-relevant,
    /// siehe `compute_success`. Anzeige in der UI folgt in Plan 03-07.
    pub feed_warnings: Vec<String>,

    // --- Phase 2: iCloud (Import + Apply + Push Events + Push Blockers + Pull Blockers, D-02 zusammengefasst) ---
    pub icloud_synced: i64,
    pub icloud_deleted: usize,
    pub events_pushed: usize,
    pub blockers_pushed: usize,
    /// D-01: Nenner fuer "86 von 522 Terminen gepusht" -- `Some` nur, wenn der
    /// Event-Push INNERHALB seiner Item-Schleife abgebrochen wurde (siehe
    /// `PushCaldavResponse.total`); sonst `None`. JSON: `eventsPushTotal`.
    pub events_push_total: Option<usize>,
    /// D-01: wie `events_push_total`, fuer den Blocker-Segment-Push.
    /// JSON: `blockersPushTotal`.
    pub blockers_push_total: Option<usize>,
    pub blockers_pulled: usize,
    /// Nicht-fatale Fehler aus Import/Apply/Push/Pull (D-09: blockieren die
    /// Mail-Phase NICHT).
    pub icloud_errors: Vec<String>,
    /// Nicht-fatale CAL-08-Warnungen (Blocker-Pull ohne Kuerzel-Match wurde
    /// uebersprungen, Plan 03-04 `SyncCaldavResponse.warnings` durchgereicht;
    /// Plan 03-05 Task 3, Gegencheck B8) -- NICHT success-relevant, siehe
    /// `compute_success`. Anzeige in der UI folgt in Plan 03-07.
    pub icloud_warnings: Vec<String>,
    /// W-2: automatisch abgesagte Termine (Titel und Datum), nicht
    /// success-relevant.
    pub icloud_auto_cancelled: Vec<String>,
    /// W-2: im Abruf fehlende, aber nicht abgesagte Termine samt Grund.
    pub icloud_cancel_skipped: Vec<String>,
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

/// Eintrag fuer `email_errors`, wenn eine Einladung im Sync-Lauf mit `error`
/// gescheitert ist. `None` heisst ueberspringen: Der Termin wurde zwischen
/// Auswahl und Versand abgesagt (INT-11 / D-17) oder geloescht, das ist kein
/// Fehler des Laufs.
fn invitation_error_entry(event_id: i64, error: &AppError) -> Option<String> {
    match error {
        AppError::EventCancelled | AppError::EventGone => None,
        other => Some(format!("Event {}: {}", event_id, other)),
    }
}

/// D-01: uebernimmt ein Event-Push-Ergebnis (abgebrochen ODER abgeschlossen)
/// in `result` -- EINE Stelle fuer beide Zweige, damit der Nenner (`total`)
/// auf dem Abbruchpfad nicht verloren gehen kann. Liefert `r.cancelled`.
fn apply_events_push(result: &mut FullSyncResult, r: PushCaldavResponse) -> bool {
    let cancelled = r.cancelled;
    result.events_pushed = r.pushed;
    result.events_push_total = r.total;
    result.icloud_deleted += r.deleted;
    result.icloud_errors.extend(r.errors);
    if cancelled {
        result.cancelled = true;
    }
    cancelled
}

/// D-01: Gegenstueck zu `apply_events_push` fuer den Blocker-Segment-Push.
fn apply_blockers_push(result: &mut FullSyncResult, r: PushCaldavResponse) -> bool {
    let cancelled = r.cancelled;
    result.blockers_pushed = r.pushed;
    result.blockers_push_total = r.total;
    result.icloud_deleted += r.deleted;
    result.icloud_errors.extend(r.errors);
    if cancelled {
        result.cancelled = true;
    }
    cancelled
}

/// D-06: ein Push-Schritt gilt als "durchgelaufen", wenn er als Ganzes `Ok`
/// war und nicht abgebrochen wurde. Einzelne Item-Fehler in `errors` zaehlen
/// bewusst NICHT (Praezisierung D-06: fehlgeschlagene Items holt der normale
/// Hash-Vergleich nach, der Hinweis bleibt einmalig).
fn push_step_completed(r: &Result<PushCaldavResponse>) -> bool {
    matches!(r, Ok(resp) if !resp.cancelled)
}

/// D-06: setzt `caldav_sync_state.repush_pending` auf 0, aber nur, wenn BEIDE
/// Push-Schritte durchgelaufen sind. Ein Fehler wird vom Aufrufer geloggt und
/// laesst den Sync nicht scheitern (das Flag bleibt dann 1, der Hinweis
/// erscheint erneut).
async fn clear_repush_pending_if_completed(
    db: &sqlx::SqlitePool,
    events_completed: bool,
    blockers_completed: bool,
) -> Result<()> {
    if !(events_completed && blockers_completed) {
        return Ok(());
    }
    sqlx::query("UPDATE caldav_sync_state SET repush_pending = 0 WHERE id = 1")
        .execute(db)
        .await?;
    Ok(())
}

/// D-06: liest das Re-Push-Flag fuer das Frontend (Hinweis-Toast, UI-SPEC S5).
/// Fehlende Zeile -> `false`.
pub(crate) async fn get_caldav_repush_pending_inner(db: &sqlx::SqlitePool) -> Result<bool> {
    let row: Option<i64> =
        sqlx::query_scalar("SELECT repush_pending FROM caldav_sync_state WHERE id = 1")
            .fetch_optional(db)
            .await?;
    Ok(row.map(|v| v != 0).unwrap_or(false))
}

// ---------------------------------------------------------------------------
// Public command
// ---------------------------------------------------------------------------

/// D-06: read-only; liefert, ob nach der Hash-Migration noch ein vollstaendiger
/// Re-Push aussteht. Keine Parameter, kein Sende-Pfad (Phase-2 D-07).
#[tauri::command]
pub async fn get_caldav_repush_pending(state: State<'_, AppState>) -> Result<bool> {
    get_caldav_repush_pending_inner(&state.db).await
}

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

/// SEC-13 / D-25: Stehen Mails an und ist der Mailserver nicht bestätigt,
/// meldet der Lauf das einmal statt je Termin; `true` beendet die Mail-Phase.
/// Ein leerer Host läuft in den bisherigen Weg und behält dessen Meldung.
fn reject_unconfirmed_mail_server(
    result: &mut FullSyncResult,
    settings: &crate::commands::settings::Settings,
    pending: usize,
) -> bool {
    if pending == 0 || settings.smtp_host.trim().is_empty() {
        return false;
    }
    let Err(e) = crate::server_trust::require_smtp(settings) else {
        return false;
    };
    log::warn!("full_sync: Mailversand übersprungen: {}", error_for_log(&e));
    result.email_errors.push(e.to_string());
    result.success = compute_success(result);
    true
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
            log::warn!("full_sync: Feed-Sync fehlgeschlagen: {}", error_for_log(&e));
            result.fatal_error = Some(format!("Feed-Sync fehlgeschlagen: {}", e));
            return Ok(result);
        }
        Ok(r) => {
            result.feeds_succeeded = r.succeeded;
            result.feeds_failed = r.failed;
            result.feeds_skipped_no_feed = r.skipped_no_feed;
            result.feed_warnings = r.feed_warnings;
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

    // SEC-06 / D-25: Ein nicht bestätigter Kalenderserver überspringt die ganze
    // Phase, samt Apply und Re-Push-Flag. Kein `?`, die Feed-Phase ist gelaufen.
    let rejected = match unconfirmed_caldav_server(db).await {
        Ok(rejected) => rejected,
        Err(e) => {
            log::warn!(
                "full_sync: iCloud-Import fehlgeschlagen: {}",
                error_for_log(&e)
            );
            result.fatal_error = Some(format!("iCloud-Import fehlgeschlagen: {}", e));
            return Ok(result);
        }
    };
    if let Some(e) = rejected {
        log::warn!("full_sync: Kalenderserver nicht bestätigt, iCloud-Phase übersprungen");
        result.icloud_errors.push(e.to_string());
    } else {
        // INT-02 (D-05): EIN `now` je full_sync-Lauf fuer Pull (Fenster, Cleanup)
        // und Apply -- beide leiten ihre Berlin-Pseudo-UTC-Grenzen daraus ab.
        let now = chrono::Utc::now();

        // Kritischer Zusatzfund #1 (Pitfall 3/D-10): match statt `?` -- ein nackter
        // Err wuerde die bereits gelaufene Feed-Phase kommentarlos verschlucken.
        let mut tombstone_warnings: Vec<String> = Vec::new();
        let run = sync_caldav_run_at(db, cancel, now, &mut tombstone_warnings).await;
        // G-08-3: nach einem Err verwarf dieser Pfad sonst die Tombstone-Warnung
        // ("Loeschung in iCloud steht aus"). Bei Ok ist der Vektor leer (mem::take),
        // die Warnung kommt dann ueber `sync_result.warnings`.
        result.icloud_warnings.append(&mut tombstone_warnings);
        let sync_result = match run {
            Err(e) => {
                log::warn!(
                    "full_sync: iCloud-Import fehlgeschlagen: {}",
                    error_for_log(&e)
                );
                result.fatal_error = Some(format!("iCloud-Import fehlgeschlagen: {}", e));
                return Ok(result);
            }
            Ok(r) => r,
        };
        result.icloud_synced = sync_result.synced as i64;
        // W-2: vor dem Abbruch-Return, Absagen dieses Laufs sind schon passiert.
        result.icloud_auto_cancelled = sync_result.auto_cancelled;
        result.icloud_cancel_skipped = sync_result.cancel_skipped;
        result.icloud_sync_warning = sync_result.sync_warning;
        // D-13 (INT-03): nicht-fatale Event-Pull-Hinweise ("Loeschung in iCloud steht
        // aus") nach icloud_warnings durchreichen -- nur diese Liste zeigt das
        // Frontend. Bewusst NICHT in icloud_errors/sync_errors, sonst kippt success
        // (Muster und Begruendung wie beim Blocker-Pull, "CAL-08/Gegencheck B8").
        result.icloud_warnings.extend(sync_result.warnings);
        // B6/M11: nicht-fatale Per-Event-CalDAV-Fehler aus sync_caldav_inner in
        // sync_errors uebernehmen (M11-Seeding-Muster). Ohne dieses Seeding waere
        // ein Lauf mit stillen Per-Event-Fehlern faelschlich "fehlerfrei"
        // (AUD-049-Klasse).
        result.sync_errors.extend(
            sync_result
                .errors
                .into_iter()
                .map(|e| format!("Sync: {}", e)),
        );
        if sync_result.cancelled {
            log::info!("full_sync: nach iCloud-Import abgebrochen");
            result.cancelled = true;
            return Ok(result);
        }

        // Apply iCloud changes to forwarded BandCal events (non-fatal, D-09).
        match apply_icloud_changes_inner_at(db, now).await {
            Ok((modified, cancelled_count, apply_warnings)) => {
                if modified > 0 || cancelled_count > 0 {
                    log::info!(
                        "full_sync: {} Events aktualisiert, {} abgesagt",
                        modified,
                        cancelled_count
                    );
                }
                // INT-09 (D-13): abgelehnte Absagen erreichen den Nutzer ueber
                // icloud_errors (Sync gilt damit nicht als fehlerfrei).
                // Die Quelle protokolliert jede Warnung mit der Termin-ID.
                if !apply_warnings.is_empty() {
                    log::warn!(
                        "full_sync: {} Apply-Changes-Warnung(en)",
                        apply_warnings.len()
                    );
                }
                for w in apply_warnings {
                    result.icloud_errors.push(format!("Apply-Changes: {}", w));
                }
            }
            Err(e) => {
                log::warn!("full_sync: Apply-Changes-Fehler: {}", error_for_log(&e));
                result.icloud_errors.push(format!("Apply-Changes: {}", e));
            }
        }

        // Push events to iCloud (non-fatal, D-09) + cancel propagation.
        let events_push =
            push_events_to_caldav_inner(db, cancel, app, &sync_result.unclear_event_ids).await;
        // D-06: vor dem Verbrauch des Ergebnisses festhalten, ob der Schritt
        // durchgelaufen ist (Ok und nicht abgebrochen).
        let events_push_completed = push_step_completed(&events_push);
        match events_push {
            Ok(r) => {
                if apply_events_push(&mut result, r) {
                    log::info!("full_sync: Event-Push abgebrochen");
                    return Ok(result);
                }
            }
            Err(e) => {
                log::warn!("full_sync: Event-Push-Fehler: {}", error_for_log(&e));
                result.icloud_errors.push(format!("Event-Push: {}", e));
            }
        }

        // Push blockers to iCloud (non-fatal, D-09) + cancel propagation.
        let blockers_push = push_blockers_to_caldav_inner(db, cancel, app).await;
        let blockers_push_completed = push_step_completed(&blockers_push);
        match blockers_push {
            Ok(r) => {
                if apply_blockers_push(&mut result, r) {
                    log::info!("full_sync: Blocker-Push abgebrochen");
                    return Ok(result);
                }
            }
            Err(e) => {
                log::warn!("full_sync: Blocker-Push-Fehler: {}", error_for_log(&e));
                result.icloud_errors.push(format!("Blocker-Push: {}", e));
            }
        }

        // D-06: Re-Push-Hinweis erst nach einem vollstaendig durchgelaufenen,
        // nicht abgebrochenen Push beider Schritte zuruecksetzen. Ein Abbruch oder
        // ein als Ganzes fehlgeschlagener Schritt hat oben schon per `return`
        // verlassen bzw. liefert hier `false` -- das Flag bleibt dann 1. Ein
        // inzwischen gesetztes Cancel-Flag zaehlt ebenfalls als Abbruch (der Push
        // kann ohne Konfiguration trivial durchlaufen, ohne es zu pruefen).
        let not_cancelled = !cancel.load(Ordering::SeqCst);
        if let Err(e) = clear_repush_pending_if_completed(
            db,
            events_push_completed && not_cancelled,
            blockers_push_completed && not_cancelled,
        )
        .await
        {
            log::warn!(
                "full_sync: Re-Push-Flag konnte nicht zurückgesetzt werden: {}",
                error_for_log(&e)
            );
        }

        // Pull blockers from iCloud blocker calendar (non-fatal, D-09).
        match sync_caldav_blockers_inner(db, cancel).await {
            Ok(r) => {
                result.blockers_pulled = r.synced;
                result.icloud_deleted += r.deleted;
                result.icloud_errors.extend(r.errors);
                // CAL-08/Gegencheck B8: SyncCaldavResponse.warnings (Plan 03-04)
                // durchreichen -- NICHT in icloud_errors (wuerde compute_success
                // bei jedem Sync mit einem fremden iCloud-Termin ohne Kuerzel
                // kippen, D-12-Regression).
                result.icloud_warnings.extend(r.warnings);
                if result.icloud_sync_warning.is_none() {
                    result.icloud_sync_warning = r.sync_warning;
                }
            }
            Err(e) => {
                log::warn!("full_sync: Blocker-Pull-Fehler: {}", error_for_log(&e));
                result.icloud_errors.push(format!("Blocker-Pull: {}", e));
            }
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
            log::warn!(
                "full_sync: Settings-Laden fehlgeschlagen: {}",
                error_for_log(&e)
            );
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

    // Die drei Erkennungs-Queries stehen als modulweite Funktionen (testbar,
    // IN-01); die Fehler-Labels bleiben hier.
    // H-3/B6: ein DB-Fehler hier darf nicht still als "keine neuen Events"
    // gelesen werden (der User saehe "0 Mails", obwohl Einladungen faellig
    // waren) -- in sync_errors surfacen (M11-Muster) statt zu verschlucken.
    let new_event_ids: Vec<i64> = match select_new_mail_event_ids(db, &enabled_types).await {
        Ok(ids) => ids,
        Err(e) => {
            log::warn!("full_sync: Abfrage neuer Events fehlgeschlagen: {}", e);
            result
                .sync_errors
                .push(format!("E-Mail-Erkennung (neue Events): {}", e));
            Vec::new()
        }
    };

    let updated_event_ids: Vec<i64> = match select_updated_mail_event_ids(db, &enabled_types).await
    {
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

    // H-3: ein DB-Fehler hier wuerde faellige CANCEL-Mails still unterdruecken
    // -- der sicherheitskritischste der drei Erkennungs-Pfade.
    let cancelled_event_ids: Vec<i64> =
        match select_cancelled_mail_event_ids(db, &enabled_types).await {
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

    // D-25: vor Versandmarker und gemeinsamem Mailer.
    if reject_unconfirmed_mail_server(&mut result, &settings, combined_total) {
        return Ok(result);
    }

    // D-24: ein Marker um die ganze Mail-Phase, damit auch die Pausen zwischen
    // zwei Terminen als Versand gelten. Ohne ausstehende Mail keiner.
    let _send_marker = crate::send_activity::begin_if(combined_total);

    // M12: EIN SMTP-Transport fuer den gesamten Lauf statt eines Handschlags
    // pro Event. Graceful fallback: bei fehlendem/nicht erreichbarem SMTP wird
    // None an die _inner-Fns gereicht, die dann pro Event selbst auf-/testen.
    let shared_mailer: Option<crate::commands::mail::TimedMailer> =
        match crate::commands::mail::build_mailer_from_db(db).await {
            Ok(m) => match m.test_connection().await {
                Ok(()) => Some(m),
                Err(e) => {
                    log::warn!(
                        "full_sync: SMTP nicht erreichbar, Pro-Event-Verbindungsaufbau als Fallback: {}",
                        error_text_for_log(&e.to_string())
                    );
                    None
                }
            },
            Err(e) => {
                log::warn!(
                    "full_sync: SMTP-Transport-Aufbau fehlgeschlagen, Pro-Event-Aufbau als Fallback: {}",
                    error_for_log(&e)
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
        match send_invitation_inner(
            db,
            app,
            *event_id,
            None,
            shared_mailer.as_ref(),
            Some(&settings),
        )
        .await
        {
            Ok(r) => {
                result.new_emails_sent += r.succeeded as i64;
                result.email_errors.extend(r.errors);
            }
            Err(e) => match invitation_error_entry(*event_id, &e) {
                Some(entry) => result.email_errors.push(entry),
                None => log::info!(
                    "full_sync: Event {} ist abgesagt oder gelöscht, Einladung übersprungen",
                    event_id
                ),
            },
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
        match send_invitation_inner(
            db,
            app,
            *event_id,
            None,
            shared_mailer.as_ref(),
            Some(&settings),
        )
        .await
        {
            Ok(r) => {
                result.update_emails_sent += r.succeeded as i64;
                result.email_errors.extend(r.errors);
            }
            Err(e) => match invitation_error_entry(*event_id, &e) {
                Some(entry) => result.email_errors.push(entry),
                None => log::info!(
                    "full_sync: Event {} ist abgesagt oder gelöscht, Einladung übersprungen",
                    event_id
                ),
            },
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

/// Platzhalter-Liste `?,?,...` fuer `IN (...)` ueber die aktivierten Event-Typen.
fn type_placeholders(enabled_types: &[String]) -> String {
    enabled_types
        .iter()
        .map(|_| "?")
        .collect::<Vec<_>>()
        .join(",")
}

/// INT-08 "schon eingeladen" (R): fuer das Event existiert irgendeine gesendete
/// REQUEST-Zeile. Trennt NEW (noch keine) von UPDATED (mindestens eine).
const ALREADY_INVITED_SQL: &str = "\
EXISTS ( \
  SELECT 1 FROM event_send_log esr \
  WHERE esr.event_id = e.id AND esr.method = 'REQUEST' AND esr.status = 'sent' \
)";

/// NEUE Events: aktivierter Typ, NICHT CANCELLED, Ende in der Zukunft, noch kein
/// erfolgreicher REQUEST-Versand im Event und der Termin schuldet eine Mail
/// (`active_event_owes_mail_sql`, D-09 pro Mitglied statt eventweit; G-09-1:
/// dieselbe Definition wie die Statusanzeige). "Schuldet" heisst hier: ein
/// ausstehendes Mitglied, oder eine Absage an ein ausgetragenes Mitglied, dessen
/// Einladung nur moeglicherweise ankam (D-22). Berlin-kanonisches "jetzt" (IN-01): die
/// SQLite-Uhrzeitfunktion lieferte UTC mit Leerzeichen und sortierte am selben
/// Tag falsch gegen `end_at`.
pub(crate) async fn select_new_mail_event_ids(
    db: &sqlx::SqlitePool,
    enabled_types: &[String],
) -> sqlx::Result<Vec<i64>> {
    select_new_mail_event_ids_at(db, enabled_types, &crate::dateutil::now_berlin_canonical()).await
}

/// Kern von [`select_new_mail_event_ids`] mit injizierbarem "jetzt".
/// Bind-Reihenfolge: erst alle Typ-Platzhalter (stehen vorne im SQL), dann now.
/// D-10: eine dauerhaft kaputte Adresse haelt das Event in der Auswahl (je Sync
/// ein Versuch, kein Retry-Deckel).
pub(crate) async fn select_new_mail_event_ids_at(
    db: &sqlx::SqlitePool,
    enabled_types: &[String],
    now_canonical: &str,
) -> sqlx::Result<Vec<i64>> {
    let sql = format!(
        "SELECT e.id FROM events e \
          WHERE LOWER(e.event_type) IN ({types}) \
          AND e.status != 'CANCELLED' \
          AND e.end_at >= ? \
          AND {owes} \
          AND NOT {invited}",
        types = type_placeholders(enabled_types),
        owes = crate::commands::mail::active_event_owes_mail_sql(),
        invited = ALREADY_INVITED_SQL,
    );
    // AssertSqlSafe: type_placeholders() liefert nur `?`-Platzhalter, die uebrigen
    // Fragmente (`active_event_owes_mail_sql()`, `ALREADY_INVITED_SQL`) sind
    // Konstanten ohne Platzhalter und ohne Nutzereingabe; die Typen werden gebunden.
    let mut q = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql));
    for t in enabled_types {
        q = q.bind(t.as_str());
    }
    q.bind(now_canonical).fetch_all(db).await
}

/// AKTUALISIERTE Events: aktivierter Typ, NICHT CANCELLED, Ende in der Zukunft,
/// bereits ein erfolgreicher REQUEST im Event und der Termin schuldet eine Mail
/// (`active_event_owes_mail_sql`, G-09-1: dieselbe Definition wie die
/// Statusanzeige): ein ausstehendes Mitglied (D-09: auch nachtraeglich
/// Zugeordnete und frueher gescheiterte Empfaenger) ODER eine offene CANCEL-Pflicht
/// (D-07, D-05: ein Mitglied haelt eine Einladung (`LAST_SENT_IS_REQUEST_SQL`) und
/// ist nicht mehr zugeordnet; so wird auch das Austragen des letzten
/// Mitglieds ausgeloest). Kein Rollen-/Aktiv-Filter auf der Pflicht, der
/// Versandkern filtert Ausgetragene ebenfalls nicht. Berlin-kanonisches "jetzt".
pub(crate) async fn select_updated_mail_event_ids(
    db: &sqlx::SqlitePool,
    enabled_types: &[String],
) -> sqlx::Result<Vec<i64>> {
    select_updated_mail_event_ids_at(db, enabled_types, &crate::dateutil::now_berlin_canonical())
        .await
}

/// Kern von [`select_updated_mail_event_ids`] mit injizierbarem "jetzt".
/// Bind-Reihenfolge wie beim New-Selektor; D-10 gilt ebenso.
pub(crate) async fn select_updated_mail_event_ids_at(
    db: &sqlx::SqlitePool,
    enabled_types: &[String],
    now_canonical: &str,
) -> sqlx::Result<Vec<i64>> {
    let sql = format!(
        "SELECT e.id FROM events e \
          WHERE LOWER(e.event_type) IN ({types}) \
          AND e.status != 'CANCELLED' \
          AND e.end_at >= ? \
          AND {invited} \
          AND {owes}",
        types = type_placeholders(enabled_types),
        invited = ALREADY_INVITED_SQL,
        owes = crate::commands::mail::active_event_owes_mail_sql(),
    );
    // AssertSqlSafe: type_placeholders() liefert nur `?`-Platzhalter, die uebrigen
    // Fragmente (`active_event_owes_mail_sql()`, `ALREADY_INVITED_SQL`) sind
    // Konstanten ohne Platzhalter und ohne Nutzereingabe; die Typen werden gebunden.
    let mut q = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql));
    for t in enabled_types {
        q = q.bind(t.as_str());
    }
    q.bind(now_canonical).fetch_all(db).await
}

/// CANCELLED Events aktivierter Typen, die noch eine CANCEL-Mail schulden
/// (INT-08 / D-19). Pro Mitglied: gewaehlt wird ein Termin, wenn fuer mindestens
/// ein Nicht-Manager-Mitglied eine Einladung haelt (`LAST_SENT_IS_REQUEST_SQL`)
/// (`cancelled_event_owes_cancel_sql`, dieselbe Definition wie die
/// Statusanzeige). Ein teilweise gescheitertes CANCEL bleibt damit bis zum
/// letzten Empfaenger gewaehlt; kein Sequenzvergleich, kein JOIN auf
/// `event_members`, kein now-Vergleich (auch vergangene Termine werden nachgesendet).
pub(crate) async fn select_cancelled_mail_event_ids(
    db: &sqlx::SqlitePool,
    enabled_types: &[String],
) -> sqlx::Result<Vec<i64>> {
    let sql = format!(
        "SELECT e.id FROM events e \
          WHERE LOWER(e.event_type) IN ({}) \
          AND e.status = 'CANCELLED' \
          AND {}",
        type_placeholders(enabled_types),
        crate::commands::mail::cancelled_event_owes_cancel_sql(),
    );
    // AssertSqlSafe: type_placeholders() liefert nur `?`-Platzhalter, das Fragment
    // ist eine Konstante ohne Nutzereingabe; die Typen werden gebunden.
    let mut q = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql));
    for t in enabled_types {
        q = q.bind(t.as_str());
    }
    q.fetch_all(db).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    // Rust-DB-Fixture-Muster aus caldav.rs (block_on/setup_pool), reused wie in
    // 02-PATTERNS.md dokumentiert.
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

    fn build_state(pool: sqlx::SqlitePool) -> AppState {
        AppState {
            db: pool,
            db_path: std::path::PathBuf::from("test.sqlite"),
            sync_cancel: Arc::new(AtomicBool::new(false)),
            sync_lock: Arc::new(tokio::sync::Mutex::new(())),
            startup_fallback_from: None,
            startup_fallback_reason: None,
            credentials_unreadable: Arc::new(AtomicBool::new(false)),
        }
    }

    // ----- Test 1: Regression-Tripwire (Checker-Befund W4) -----
    //
    // KEIN SYNC-01-Nachweis: full_sync_inner nimmt &SqlitePool statt
    // State<'_, AppState> und hat daher konstruktionsbedingt gar keinen
    // Zugriff auf einen AppState-Lock -- dieser Test kann heute nicht
    // fehlschlagen. Er bleibt als Stolperdraht gegen ein kuenftiges
    // Refactoring, das full_sync_inner wieder State-/Lock-Zugriff geben
    // wuerde (das waere ein Selbst-Deadlock im nicht-reentranten Mutex).
    // Der massgebliche SYNC-01-Nachweis sind die Grep-Gates aus Task 2
    // (nur _inner-Aufrufe) und die Signatur selbst (&SqlitePool).
    #[test]
    fn regression_tripwire_full_sync_inner_never_touches_the_appstate_lock() {
        block_on(async {
            let pool = setup_pool().await;
            let state = build_state(pool);
            let _held_guard = state
                .try_begin_cancellable()
                .expect("Guard muss zu Testbeginn frei sein");

            let outcome = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                full_sync_inner(&state.db, None, &state.sync_cancel, false),
            )
            .await;

            let result = outcome
                .expect(
                    "Timeout -- full_sync_inner haengt trotz gehaltenem AppState-Guard \
                     (Regression-Tripwire ausgeloest, siehe Testkommentar)",
                )
                .expect("full_sync_inner darf trotz gehaltenem Guard keinen Err liefern");
            // Ohne CalDAV-Konfiguration und ohne Feeds laeuft der Lauf trivial
            // fehlerfrei durch -- der Punkt des Tests ist die Timeout-Grenze,
            // nicht dieses Detail.
            assert!(!result.cancelled);
        });
    }

    // ----- Test 2: Cancel-Propagierung (SYNC-02) -----
    #[test]
    fn full_sync_inner_cancel_set_before_start_short_circuits_push_and_mail() {
        block_on(async {
            let pool = setup_pool().await;
            let cancel = Arc::new(AtomicBool::new(true));

            let result = full_sync_inner(&pool, None, &cancel, true)
                .await
                .expect("full_sync_inner darf nie Err liefern");

            assert!(
                result.cancelled,
                "ein vor dem Start gesetztes Cancel-Flag muss cancelled=true liefern"
            );
            assert_eq!(
                result.new_emails_sent + result.update_emails_sent + result.cancel_emails_sent,
                0,
                "bei Abbruch vor der Mail-Phase duerfen KEINE E-Mails versendet worden sein"
            );
            assert_eq!(
                result.events_pushed, 0,
                "bei Abbruch vor/waehrend der iCloud-Phase duerfen keine Events gepusht worden sein"
            );
            assert!(
                !result.success,
                "ein abgebrochener Lauf darf niemals success=true liefern (D-12)"
            );
        });
    }

    // ----- Test 3: D-10-Teilergebnis -----
    #[test]
    fn full_sync_inner_without_caldav_config_returns_structured_ok_not_bare_err() {
        block_on(async {
            let pool = setup_pool().await;
            let cancel = Arc::new(AtomicBool::new(false));

            let result = full_sync_inner(&pool, None, &cancel, false).await.expect(
                "full_sync_inner darf NIE einen nackten Err liefern -- D-10 verlangt ein \
                     strukturiertes Teilergebnis (verifiziert: sync_caldav_inner liefert bei \
                     caldav_connected=0 [Default-Settings-Row] Ok(SyncCaldavResponse::default()), \
                     kein Err -- die Kernaussage dieses Tests ist trotzdem, dass ein Err diesen \
                     Test explodieren liesse statt die Feed-Zaehler zu verschlucken)",
            );

            assert!(
                result.fatal_error.is_none(),
                "ohne CalDAV-Konfiguration ist sync_caldav_inner kein Fehlerpfad"
            );
            assert_eq!(result.feeds_succeeded, 0);
            assert!(result.feeds_failed.is_empty());
            assert!(!result.cancelled);
        });
    }

    // ----- INT-11 / D-17: abgesagte Termine in den Einladungsschleifen -----
    #[test]
    fn int11_sync_skips_only_cancelled_or_deleted() {
        assert_eq!(invitation_error_entry(7, &AppError::EventCancelled), None);
        assert_eq!(invitation_error_entry(7, &AppError::EventGone), None);
        assert_eq!(
            invitation_error_entry(7, &AppError::Other("SMTP kaputt".to_string())),
            Some("Event 7: SMTP kaputt".to_string())
        );
    }

    /// Die Mail-Phase laeuft ohne AppHandle nicht, deshalb ein Quelltext-Scan:
    /// NEW- und UPDATED-Schleife ordnen ihren Fehler ueber den Helfer ein.
    #[test]
    fn int11_both_invitation_loops_use_helper() {
        // core.autocrlf=true: der Arbeitsbaum kann CRLF sein.
        let src = include_str!("sync.rs").replace("\r\n", "\n");
        let start = src
            .find("pub(crate) async fn full_sync_inner(")
            .expect("full_sync_inner present");
        let body = &src[start..];
        let body = &body[..body.find("\n}\n").expect("end of function")];
        assert_eq!(
            body.matches("invitation_error_entry(").count(),
            2,
            "beide Einladungsschleifen muessen den Helfer benutzen"
        );
    }

    /// SC6 / D-24: Die Mail-Phase laeuft ohne AppHandle nicht, deshalb ein
    /// Quelltext-Scan. Er verlangt je Funktion genau einen benannt gebundenen
    /// Marker auf Funktionsebene (4 Leerzeichen, also in keiner Schleife), an
    /// der richtigen Stelle und mit der Zahl der anzuschreibenden Empfaenger.
    #[test]
    fn sc6_full_sync_marks_mail_phase() {
        // core.autocrlf=true: der Arbeitsbaum kann CRLF sein.
        fn body(src: &str, entry: &str) -> String {
            let src = src.replace("\r\n", "\n");
            let body = &src[src.find(entry).expect("function present")..];
            body[..body.find("\n}\n").expect("end of function")].to_string()
        }
        // Position des Aufrufs und die ganze `let`-Anweisung ohne Leerraum.
        fn marker(body: &str, entry: &str) -> (usize, String) {
            const CALL: &str = "send_activity::begin_if(";
            assert_eq!(body.matches(CALL).count(), 1, "{entry}: ein Marker");
            let at = body.find(CALL).expect("marker");
            let start = body[..at].rfind("\n    let ").expect("let before marker");
            let end = at + body[at..].find(';').expect("end of statement");
            let statement: String = body[start..end].split_whitespace().collect();
            (at, statement.replace(",)", ")"))
        }

        let entry = "pub(crate) async fn full_sync_inner(";
        let sync = body(include_str!("sync.rs"), entry);
        let (at, statement) = marker(&sync, entry);
        assert_eq!(
            statement,
            "let_send_marker=crate::send_activity::begin_if(combined_total)"
        );
        let mailer = sync.find("build_mailer_from_db(").expect("shared mailer");
        assert!(at < mailer, "Marker vor dem Aufbau des Mailers");
        // D-25: Die Ablehnung beendet die Mail-Phase vor Marker und Mailer.
        let rejection = sync
            .find("if reject_unconfirmed_mail_server(&mut result, &settings, combined_total) {")
            .expect("Ablehnung des nicht bestätigten Mailservers");
        assert!(rejection < at, "Ablehnung vor dem Marker");

        for (entry, pending) in [
            (
                "pub(crate) async fn send_invitation_core(",
                "cancel_to_send.len()+request_to_send.len()",
            ),
            ("pub(crate) async fn send_cancel_core(", "to_send.len()"),
        ] {
            let core = body(include_str!("mail.rs"), entry);
            let (at, statement) = marker(&core, entry);
            assert_eq!(
                statement,
                format!("let_send_marker=crate::send_activity::begin_if({pending})"),
                "{entry}"
            );
            let partition = core.rfind("partition_recipients(").expect("recipients");
            let send = core.find(".send_tracked(email)").expect("SMTP send");
            assert!(partition < at, "{entry}: Marker nach den Empfaengern");
            assert!(at < send, "{entry}: Marker vor dem ersten Versand");
        }
    }

    // ----- Test 4: D-12/B6 -- compute_success -----
    #[test]
    fn compute_success_matches_d12_zero_errors_of_any_kind_semantics() {
        // Positiv-Basisfall: komplett leeres Default-Result ist der einzige
        // Fall, der success=true liefern darf.
        let clean = FullSyncResult::default();
        assert!(
            compute_success(&clean),
            "ein komplett fehlerfreies, nicht abgebrochenes Default-Result muss success=true liefern"
        );

        // Negativfall 1: feeds_failed.
        let mut r = FullSyncResult::default();
        r.feeds_failed.push(SyncError {
            member_name: "Testmitglied".to_string(),
            error: "Feed nicht erreichbar".to_string(),
        });
        assert!(
            !compute_success(&r),
            "ein feeds_failed-Eintrag muss success=false erzwingen"
        );

        // Negativfall 2: icloud_errors.
        let mut r = FullSyncResult::default();
        r.icloud_errors
            .push("Event-Push: Netzwerkfehler".to_string());
        assert!(
            !compute_success(&r),
            "ein icloud_errors-Eintrag muss success=false erzwingen"
        );

        // Negativfall 3 (B6-Kernfall): sync_errors -- genau die Fehlerklasse,
        // die vor B6 unentdeckt "Letzter Sync" gesetzt haette (stille
        // Mail-Erkennungs-Query-Panne, AUD-049-Klasse).
        let mut r = FullSyncResult::default();
        r.sync_errors
            .push("E-Mail-Erkennung (neue Events): Datenbankfehler".to_string());
        assert!(
            !compute_success(&r),
            "ein sync_errors-Eintrag muss success=false erzwingen (B6-Negativfall)"
        );

        // Negativfall 4: email_errors.
        let mut r = FullSyncResult::default();
        r.email_errors.push("Event 42: SMTP-Fehler".to_string());
        assert!(
            !compute_success(&r),
            "ein email_errors-Eintrag muss success=false erzwingen"
        );

        // Negativfall 5: icloud_sync_warning (Skip-Quoten-Warnung zaehlt als
        // unvollstaendiger Lauf, D-12-Diskretionsentscheidung).
        let r = FullSyncResult {
            icloud_sync_warning: Some("Loesch-Erkennung ausgesetzt (Skip-Quote > 10%)".to_string()),
            ..Default::default()
        };
        assert!(
            !compute_success(&r),
            "eine icloud_sync_warning muss success=false erzwingen"
        );

        // Negativfall 6: cancelled.
        let r = FullSyncResult {
            cancelled: true,
            ..Default::default()
        };
        assert!(
            !compute_success(&r),
            "ein abgebrochener Lauf muss success=false erzwingen"
        );

        // Negativfall 7: fatal_error (D-10-Teilergebnis-Pfad).
        let r = FullSyncResult {
            fatal_error: Some("iCloud-Import fehlgeschlagen: Zeitueberschreitung".to_string()),
            ..Default::default()
        };
        assert!(
            !compute_success(&r),
            "ein fatal_error muss success=false erzwingen"
        );
    }

    // ----- Test 5 (Plan 03-05 Task 3, B8): Warnungen kippen success NICHT -----
    #[test]
    fn warnings_do_not_flip_success() {
        // FullSyncResult mit leeren Fehler-Vecs, aber befuellten
        // feed_warnings + icloud_warnings -- eine Serie-gekappt-Warnung oder
        // ein CAL-08-Skip ist kein Sync-Fehler (D-12: Warnungen != Fehler).
        let mut r = FullSyncResult::default();
        r.feed_warnings
            .push("Anna: Serie 'Bandprobe' auf 365 Termine begrenzt".to_string());
        r.icloud_warnings
            .push("Zahnarzt: kein Mitglied zugeordnet, uebersprungen".to_string());

        assert!(
            compute_success(&r),
            "feed_warnings/icloud_warnings duerfen success NICHT auf false kippen"
        );
    }

    // ----- D-01: Push-Nenner im FullSyncResult -----

    #[test]
    fn d01_full_sync_result_camel_case_totals() {
        // Pinnt den JSON-Vertrag, den die TS-Seite (05-17) spiegelt.
        let v = serde_json::to_value(FullSyncResult::default()).unwrap();
        let obj = v.as_object().expect("FullSyncResult ist ein JSON-Objekt");
        assert!(obj.contains_key("eventsPushTotal"));
        assert!(obj.contains_key("blockersPushTotal"));
        assert!(obj["eventsPushTotal"].is_null());
        assert!(obj["blockersPushTotal"].is_null());
    }

    #[test]
    fn w2_full_sync_result_camel_case_notices() {
        let v = serde_json::to_value(FullSyncResult::default()).unwrap();
        let obj = v.as_object().expect("FullSyncResult ist ein JSON-Objekt");
        assert!(obj["icloudAutoCancelled"].is_array());
        assert!(obj["icloudCancelSkipped"].is_array());
    }

    #[test]
    fn d01_cancelled_event_push_sets_total() {
        let mut result = FullSyncResult::default();
        let r = PushCaldavResponse {
            pushed: 86,
            cancelled: true,
            total: Some(522),
            ..Default::default()
        };
        let cancelled = apply_events_push(&mut result, r);
        assert!(cancelled);
        assert!(result.cancelled);
        assert_eq!(result.events_pushed, 86);
        assert_eq!(result.events_push_total, Some(522));
        assert_eq!(result.blockers_push_total, None);
    }

    #[test]
    fn d01_cancelled_blocker_push_sets_total() {
        let mut result = FullSyncResult::default();
        let r = PushCaldavResponse {
            pushed: 10,
            deleted: 2,
            errors: vec!["x".to_string()],
            cancelled: true,
            total: Some(40),
        };
        assert!(apply_blockers_push(&mut result, r));
        assert!(result.cancelled);
        assert_eq!(result.blockers_pushed, 10);
        assert_eq!(result.blockers_push_total, Some(40));
        assert_eq!(result.icloud_deleted, 2);
        assert_eq!(result.icloud_errors, vec!["x".to_string()]);
        assert_eq!(result.events_push_total, None);
    }

    #[test]
    fn d01_completed_push_has_no_total() {
        let mut result = FullSyncResult::default();
        let cancelled = apply_events_push(
            &mut result,
            PushCaldavResponse {
                pushed: 522,
                ..Default::default()
            },
        );
        assert!(!cancelled);
        assert!(!result.cancelled);
        assert_eq!(result.events_pushed, 522);
        assert_eq!(result.events_push_total, None);
        let cancelled = apply_blockers_push(&mut result, PushCaldavResponse::default());
        assert!(!cancelled);
        assert_eq!(result.blockers_push_total, None);
    }

    // ----- D-06: repush_pending-Flag -----

    async fn set_repush_flag(pool: &sqlx::SqlitePool, v: i64) {
        sqlx::query("UPDATE caldav_sync_state SET repush_pending = ? WHERE id = 1")
            .bind(v)
            .execute(pool)
            .await
            .expect("flag setzen");
    }

    async fn read_repush_flag(pool: &sqlx::SqlitePool) -> i64 {
        sqlx::query_scalar("SELECT repush_pending FROM caldav_sync_state WHERE id = 1")
            .fetch_one(pool)
            .await
            .expect("flag lesen")
    }

    #[test]
    fn d06_clean_sync_clears_repush_flag() {
        block_on(async {
            let pool = setup_pool().await;
            set_repush_flag(&pool, 1).await;
            let cancel = Arc::new(AtomicBool::new(false));

            let result = full_sync_inner(&pool, None, &cancel, false)
                .await
                .expect("full_sync_inner liefert Ok");

            assert!(!result.cancelled);
            assert_eq!(
                read_repush_flag(&pool).await,
                0,
                "ein durchgelaufener Push beider Schritte muss das Flag auf 0 setzen"
            );
        });
    }

    #[test]
    fn d06_cancelled_sync_keeps_flag() {
        block_on(async {
            let pool = setup_pool().await;
            set_repush_flag(&pool, 1).await;
            let cancel = Arc::new(AtomicBool::new(true));

            let result = full_sync_inner(&pool, None, &cancel, false)
                .await
                .expect("full_sync_inner liefert Ok");

            assert!(result.cancelled);
            assert_eq!(
                read_repush_flag(&pool).await,
                1,
                "ein abgebrochener Sync darf das Flag nicht zuruecksetzen"
            );
        });
    }

    #[test]
    fn d06_item_errors_still_count_as_completed() {
        // D-06-Praezisierung: Item-Fehler blockieren den Reset nicht.
        let with_errors: Result<PushCaldavResponse> = Ok(PushCaldavResponse {
            pushed: 5,
            errors: vec!["Termin X: HTTP 500".to_string()],
            ..Default::default()
        });
        assert!(
            push_step_completed(&with_errors),
            "Ok mit nicht-leeren errors und cancelled=false gilt als durchgelaufen"
        );
        let clean: Result<PushCaldavResponse> = Ok(PushCaldavResponse::default());
        assert!(push_step_completed(&clean));
    }

    #[test]
    fn d06_err_step_keeps_flag() {
        block_on(async {
            let cancelled: Result<PushCaldavResponse> = Ok(PushCaldavResponse {
                cancelled: true,
                total: Some(10),
                ..Default::default()
            });
            assert!(!push_step_completed(&cancelled), "Abbruch zaehlt nicht");
            let failed: Result<PushCaldavResponse> =
                Err(AppError::Other("Netzwerk weg".to_string()));
            assert!(
                !push_step_completed(&failed),
                "ein als Ganzes fehlgeschlagener Schritt zaehlt nicht"
            );

            // Die Kombination der Schritt-Ergebnisse entscheidet ueber den Reset.
            let pool = setup_pool().await;
            set_repush_flag(&pool, 1).await;
            clear_repush_pending_if_completed(&pool, true, push_step_completed(&failed))
                .await
                .expect("kein DB-Fehler");
            assert_eq!(read_repush_flag(&pool).await, 1);
            clear_repush_pending_if_completed(&pool, false, true)
                .await
                .expect("kein DB-Fehler");
            assert_eq!(read_repush_flag(&pool).await, 1);
            clear_repush_pending_if_completed(&pool, true, true)
                .await
                .expect("kein DB-Fehler");
            assert_eq!(read_repush_flag(&pool).await, 0);
        });
    }

    #[test]
    fn d06_get_repush_pending_reads_row() {
        block_on(async {
            let pool = setup_pool().await;
            set_repush_flag(&pool, 1).await;
            assert!(get_caldav_repush_pending_inner(&pool).await.unwrap());
            set_repush_flag(&pool, 0).await;
            assert!(!get_caldav_repush_pending_inner(&pool).await.unwrap());
            sqlx::query("DELETE FROM caldav_sync_state")
                .execute(&pool)
                .await
                .unwrap();
            assert!(
                !get_caldav_repush_pending_inner(&pool).await.unwrap(),
                "fehlende Zeile -> false"
            );
        });
    }

    // ----- IN-01: Berlin-kanonisches "jetzt" in der Mail-Erkennung -----

    /// Seedet Mitglied 1 plus ein Gig-Event mit Ende `end_at`, dem Mitglied
    /// zugeordnet. `sent_request`: ein gesendeter REQUEST bei sequence 0 und
    /// event.sequence 1 (-> "aktualisiert"); sonst kein Log (-> "neu").
    async fn q1hw_seed_mail_event(
        pool: &sqlx::SqlitePool,
        id: i64,
        end_at: &str,
        sent_request: bool,
    ) {
        sqlx::query(
            "INSERT OR IGNORE INTO members (id, name, email, active) \
              VALUES (1, 'M1', 'm1@test.local', 1)",
        )
        .execute(pool)
        .await
        .expect("member");
        sqlx::query(
            "INSERT INTO events (id, uid, title, start_at, end_at, event_type, status, sequence) \
              VALUES (?, ?, 'E', '2020-01-01T00:00:00.000Z', ?, 'Gig', 'CONFIRMED', ?)",
        )
        .bind(id)
        .bind(format!("uid-{}", id))
        .bind(end_at)
        .bind(if sent_request { 1_i64 } else { 0_i64 })
        .execute(pool)
        .await
        .expect("event");
        sqlx::query("INSERT INTO event_members (event_id, member_id) VALUES (?, 1)")
            .bind(id)
            .execute(pool)
            .await
            .expect("event_member");
        if sent_request {
            sqlx::query(
                "INSERT INTO event_send_log (event_id, member_id, sequence_sent, method, status) \
                  VALUES (?, 1, 0, 'REQUEST', 'sent')",
            )
            .bind(id)
            .execute(pool)
            .await
            .expect("send log");
        }
    }

    fn q1hw_gig_types() -> Vec<String> {
        vec!["gig".to_string()]
    }

    // ----- INT-08: New-/Updated-Selektor pro Mitglied (D-09, D-07) -----

    /// Injiziertes "jetzt" fuer die int08-Tests: alle Fixture-Events enden danach.
    const INT08_NOW: &str = "2099-06-01T12:00:00.000Z";

    /// Legt Mitglied `id` an (idempotent); E-Mail leitet sich aus der ID ab.
    async fn int08_member(pool: &sqlx::SqlitePool, id: i64, role: &str, active: i64) {
        sqlx::query(
            "INSERT OR IGNORE INTO members (id, name, email, role, active) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(format!("M{id}"))
        .bind(format!("m{id}@test.local"))
        .bind(role)
        .bind(active)
        .execute(pool)
        .await
        .expect("member");
    }

    /// Seedet ein Gig-Event (CONFIRMED, Ende nach `INT08_NOW`) mit Sequenz
    /// `seq`. `members`: (Mitglied-ID, Rolle, aktiv), alle dem Event zugeordnet.
    /// `log`: (Mitglied-ID, Methode, Status, sequence_sent) in Einfuegereihenfolge;
    /// Mitglieder, die nur im Log stehen, werden als aktive Musiker angelegt,
    /// aber nicht zugeordnet (= ausgetragen).
    async fn int08_seed(
        pool: &sqlx::SqlitePool,
        event_id: i64,
        seq: i64,
        members: &[(i64, &str, i64)],
        log: &[(i64, &str, &str, i64)],
    ) {
        sqlx::query(
            "INSERT INTO events (id, uid, title, start_at, end_at, event_type, status, sequence) \
              VALUES (?, ?, 'E', '2099-07-01T10:00:00.000Z', '2099-07-01T12:00:00.000Z', \
              'Gig', 'CONFIRMED', ?)",
        )
        .bind(event_id)
        .bind(format!("uid-{event_id}"))
        .bind(seq)
        .execute(pool)
        .await
        .expect("event");
        for (id, role, active) in members {
            int08_member(pool, *id, role, *active).await;
            sqlx::query("INSERT INTO event_members (event_id, member_id) VALUES (?, ?)")
                .bind(event_id)
                .bind(*id)
                .execute(pool)
                .await
                .expect("event_member");
        }
        for (member_id, method, status, seq_sent) in log {
            int08_member(pool, *member_id, "Musiker", 1).await;
            sqlx::query(
                "INSERT INTO event_send_log (event_id, member_id, sequence_sent, method, status) \
                  VALUES (?, ?, ?, ?, ?)",
            )
            .bind(event_id)
            .bind(*member_id)
            .bind(*seq_sent)
            .bind(*method)
            .bind(*status)
            .execute(pool)
            .await
            .expect("send log");
        }
    }

    /// (NEW-IDs, UPDATED-IDs) zum injizierten "jetzt".
    async fn int08_selected(pool: &sqlx::SqlitePool) -> (Vec<i64>, Vec<i64>) {
        let new = select_new_mail_event_ids_at(pool, &q1hw_gig_types(), INT08_NOW)
            .await
            .expect("new selector");
        let updated = select_updated_mail_event_ids_at(pool, &q1hw_gig_types(), INT08_NOW)
            .await
            .expect("updated selector");
        (new, updated)
    }

    /// Nur Manager und ein inaktiver Musiker verbleiben, das ausgetragene
    /// Mitglied hat sein CANCEL schon erhalten: niemand ist ausstehend, keine
    /// CANCEL-Pflicht offen -> kein Dauer-Feuern (D-07-Pruefauftrag).
    #[test]
    fn int08_no_pending_only_manager_or_inactive() {
        block_on(async {
            let pool = setup_pool().await;
            int08_seed(
                &pool,
                1,
                2,
                &[(1, "Manager", 1), (2, "Musiker", 0)],
                &[(3, "REQUEST", "sent", 1), (3, "CANCEL", "sent", 2)],
            )
            .await;
            let (new, updated) = int08_selected(&pool).await;
            assert!(
                !new.contains(&1),
                "Manager/inaktiv sind keine Empfaenger, NEW darf nicht feuern: {new:?}"
            );
            assert!(
                !updated.contains(&1),
                "Manager/inaktiv sind keine Empfaenger, UPDATED darf nicht feuern: {updated:?}"
            );
        });
    }

    /// Mitglied 1 hat die aktuelle Sequenz, Mitglied 2 wurde nachtraeglich
    /// zugeordnet und hat nichts erhalten -> UPDATED waehlt das Event.
    #[test]
    fn int08_late_added_member_selected() {
        block_on(async {
            let pool = setup_pool().await;
            int08_seed(
                &pool,
                1,
                1,
                &[(1, "Musiker", 1), (2, "Musiker", 1)],
                &[(1, "REQUEST", "sent", 1)],
            )
            .await;
            let (new, updated) = int08_selected(&pool).await;
            assert!(
                updated.contains(&1),
                "nachtraeglich zugeordnetes Mitglied muss UPDATED ausloesen: {updated:?}"
            );
            assert!(!new.contains(&1), "bereits eingeladen, nicht NEW: {new:?}");
        });
    }

    /// NEW und UPDATED sind disjunkt; die Zuordnung ist NEW, UPDATED, keine,
    /// UPDATED (Event 4 haengt nur an der offenen CANCEL-Pflicht des
    /// ausgetragenen Mitglieds 3, D-07).
    #[test]
    fn int08_new_and_updated_are_disjoint() {
        block_on(async {
            let pool = setup_pool().await;
            // 1: ausstehend, kein Log -> NEW
            int08_seed(&pool, 1, 1, &[(1, "Musiker", 1)], &[]).await;
            // 2: frueherer REQUEST bei seq 1, Event jetzt seq 2 -> UPDATED
            int08_seed(
                &pool,
                2,
                2,
                &[(1, "Musiker", 1)],
                &[(1, "REQUEST", "sent", 1)],
            )
            .await;
            // 3: alle aktuell -> keine
            int08_seed(
                &pool,
                3,
                1,
                &[(1, "Musiker", 1)],
                &[(1, "REQUEST", "sent", 1)],
            )
            .await;
            // 4: nur Manager verbleibt, Mitglied 3 hat REQUEST und wurde ausgetragen
            int08_seed(
                &pool,
                4,
                1,
                &[(2, "Manager", 1)],
                &[(3, "REQUEST", "sent", 1)],
            )
            .await;

            let (mut new, mut updated) = int08_selected(&pool).await;
            new.sort();
            updated.sort();
            assert!(
                new.iter().all(|id| !updated.contains(id)),
                "NEW und UPDATED muessen disjunkt sein: new={new:?} updated={updated:?}"
            );
            assert_eq!(new, vec![1], "NEW");
            assert_eq!(updated, vec![2, 4], "UPDATED");
        });
    }

    /// Die offene CANCEL-Pflicht umgeht die Filter aus D-11 nicht: abgesagte,
    /// beendete und typ-deaktivierte Events bleiben draussen (diese Pflichten
    /// loest der Sync nicht ab, vgl. D-20 in 09-05); Kontrolle: Event 4 wird
    /// gewaehlt.
    #[test]
    fn int08_open_cancel_duty_respects_filters() {
        block_on(async {
            let pool = setup_pool().await;
            for id in 1..=4 {
                int08_seed(
                    &pool,
                    id,
                    1,
                    &[(2, "Manager", 1)],
                    &[(3, "REQUEST", "sent", 1)],
                )
                .await;
            }
            sqlx::query("UPDATE events SET status = 'CANCELLED' WHERE id = 1")
                .execute(&pool)
                .await
                .expect("cancel");
            sqlx::query("UPDATE events SET end_at = '2099-01-01T00:00:00.000Z' WHERE id = 2")
                .execute(&pool)
                .await
                .expect("past");
            sqlx::query("UPDATE events SET event_type = 'Sonstiges' WHERE id = 3")
                .execute(&pool)
                .await
                .expect("type");
            let (_, updated) = int08_selected(&pool).await;
            assert_eq!(
                updated,
                vec![4],
                "nur das ungefilterte Event 4 traegt die Pflicht in die Auswahl"
            );
        });
    }

    /// Ein fehlgeschlagener REQUEST zaehlt nicht als "eingeladen": das Event
    /// bleibt NEW, nicht UPDATED.
    #[test]
    fn int08_failed_request_only_is_new() {
        block_on(async {
            let pool = setup_pool().await;
            int08_seed(
                &pool,
                1,
                1,
                &[(1, "Musiker", 1)],
                &[(1, "REQUEST", "failed", 1)],
            )
            .await;
            let (new, updated) = int08_selected(&pool).await;
            assert!(new.contains(&1), "nur REQUEST/failed -> NEW: {new:?}");
            assert!(
                !updated.contains(&1),
                "nur REQUEST/failed -> nicht UPDATED: {updated:?}"
            );
        });
    }

    /// IN-01: mit injiziertem "jetzt" (2099) zaehlt Ende == jetzt und Ende
    /// danach, Ende davor nicht -- fuer "neu" UND "aktualisiert". Rueckdrehung-
    /// fest: mit der SQLite-Uhrzeit (2026) waere auch das 08:00-Event "Zukunft".
    #[test]
    fn q1hw_mail_detection_injected_now_boundary() {
        block_on(async {
            let now = "2099-06-01T12:00:00.000Z";
            for updated in [false, true] {
                let pool = setup_pool().await;
                q1hw_seed_mail_event(&pool, 1, "2099-06-01T12:00:00.000Z", updated).await;
                q1hw_seed_mail_event(&pool, 2, "2099-06-01T13:00:00.000Z", updated).await;
                q1hw_seed_mail_event(&pool, 3, "2099-06-01T08:00:00.000Z", updated).await;

                let ids = if updated {
                    select_updated_mail_event_ids_at(&pool, &q1hw_gig_types(), now).await
                } else {
                    select_new_mail_event_ids_at(&pool, &q1hw_gig_types(), now).await
                }
                .expect("select");
                let label = if updated { "aktualisiert" } else { "neu" };
                assert!(
                    ids.contains(&1),
                    "Ende == jetzt muss gewaehlt sein ({label})"
                );
                assert!(
                    ids.contains(&2),
                    "Ende nach jetzt muss gewaehlt sein ({label})"
                );
                assert!(
                    !ids.contains(&3),
                    "Ende vor jetzt darf nicht gewaehlt sein ({label})"
                );
            }
        });
    }

    /// IN-01: ueber die Wrapper (echte Uhr) wird ein heute schon beendetes Event
    /// nicht gewaehlt, eines das in einer Minute endet und ein Ganztags-Event
    /// von heute (Ende 23:59:59) schon. Das alte SQL (`datetime('now')`) listete
    /// das beendete, weil 'T' nach dem Leerzeichen sortiert. Blinder Fleck: in
    /// der ersten Minute nach Mitternacht (Berlin) faellt `jetzt - 1 min` auf den
    /// Vortag; der Test bleibt gueltig, trennt dann aber nicht mehr "gleicher
    /// Tag" vom Vortag.
    #[test]
    fn q1hw_mail_detection_same_day_past_event_skipped() {
        use chrono::Duration;
        block_on(async {
            let berlin_now = chrono::Utc::now().with_timezone(&chrono_tz::Europe::Berlin);
            let ended =
                crate::dateutil::format_berlin_pseudo_utc(berlin_now - Duration::minutes(1));
            let ends_soon =
                crate::dateutil::format_berlin_pseudo_utc(berlin_now + Duration::minutes(1));
            let all_day_today = format!("{}T23:59:59.000Z", berlin_now.format("%Y-%m-%d"));

            for updated in [false, true] {
                let pool = setup_pool().await;
                q1hw_seed_mail_event(&pool, 1, &ended, updated).await;
                q1hw_seed_mail_event(&pool, 2, &ends_soon, updated).await;
                q1hw_seed_mail_event(&pool, 3, &all_day_today, updated).await;

                let ids = if updated {
                    select_updated_mail_event_ids(&pool, &q1hw_gig_types()).await
                } else {
                    select_new_mail_event_ids(&pool, &q1hw_gig_types()).await
                }
                .expect("select");
                let label = if updated { "aktualisiert" } else { "neu" };
                assert!(
                    !ids.contains(&1),
                    "vor 1 Minute beendet darf nicht gewaehlt sein ({label})"
                );
                assert!(
                    ids.contains(&2),
                    "endet in 1 Minute muss gewaehlt sein ({label})"
                );
                assert!(
                    ids.contains(&3),
                    "Ganztags-Event von heute muss gewaehlt sein ({label})"
                );
            }
        });
    }

    // ----- Q1 Punkt 4: has_pending_update gegen das CANCEL-Praedikat -----

    /// Pin: fuer CANCELLED-Events (Typ Gig, aktivierter Typ, Mitglied 1 aktiv und
    /// kein Manager) liefern `get_event_send_status_inner`, `get_send_statuses_
    /// batch_inner` und die Sync-Auswahl `select_cancelled_mail_event_ids` fuer
    /// "schuldet noch eine Mail" denselben Wert. Der Erwartungswert steht als
    /// feste Spalte in der Tabelle, nie aus einer der Seiten abgeleitet.
    ///
    /// Faelle (event.sequence; Log-Zeilen method/status/sequence_sent):
    ///   A seq 1; keine Zeilen -> false
    ///   B seq 1; REQUEST sent 0 -> true
    ///   C seq 1; REQUEST sent 0, CANCEL sent 1 -> false (trennscharf: bricht, wenn
    ///     has_pending_update nur REQUEST-Zeilen zaehlt oder der Sync gegen
    ///     MAX(REQUEST) vergleicht)
    ///   D seq 1; REQUEST failed 0 -> false
    ///   E seq 1; REQUEST sent 0, CANCEL failed 1 -> true (bricht, wenn eine Seite
    ///     den Status-Filter `sent` verliert)
    ///   F seq 2; REQUEST sent 0, REQUEST sent 1 -> true
    ///   G seq 2; REQUEST sent 0, CANCEL sent 1 -> false (D-18/D-19/D-21: eine
    ///     erneute Sequenz-Erhoehung nach gesendetem CANCEL schuldet nichts mehr;
    ///     frueher true, vgl. Re-Bump in members.rs)
    ///   H seq 1; REQUEST sent 1, kein CANCEL -> true (frueher ausgeklammert:
    ///     has_pending_update verglich Sequenzen und waere false gewesen; seit
    ///     D-21 teilen alle drei Seiten das D-05-Praedikat)
    #[test]
    fn q1hw_pending_update_matches_sync_cancel_predicate() {
        type LogRow = (&'static str, &'static str, i64);
        let cases: [(&str, i64, Vec<LogRow>, bool); 8] = [
            ("A", 1, vec![], false),
            ("B", 1, vec![("REQUEST", "sent", 0)], true),
            (
                "C",
                1,
                vec![("REQUEST", "sent", 0), ("CANCEL", "sent", 1)],
                false,
            ),
            ("D", 1, vec![("REQUEST", "failed", 0)], false),
            (
                "E",
                1,
                vec![("REQUEST", "sent", 0), ("CANCEL", "failed", 1)],
                true,
            ),
            (
                "F",
                2,
                vec![("REQUEST", "sent", 0), ("REQUEST", "sent", 1)],
                true,
            ),
            (
                "G",
                2,
                vec![("REQUEST", "sent", 0), ("CANCEL", "sent", 1)],
                false,
            ),
            ("H", 1, vec![("REQUEST", "sent", 1)], true),
        ];
        block_on(async {
            let pool = setup_pool().await;
            sqlx::query(
                "INSERT INTO members (id, name, email, active) \
                  VALUES (1, 'M1', 'm1@test.local', 1)",
            )
            .execute(&pool)
            .await
            .expect("member");

            for (i, (_, seq, rows, _)) in cases.iter().enumerate() {
                let id = i as i64 + 1;
                sqlx::query(
                    "INSERT INTO events (id, uid, title, start_at, end_at, event_type, status, sequence) \
                      VALUES (?, ?, 'E', '2099-01-01T10:00:00.000Z', '2099-01-01T12:00:00.000Z', 'Gig', 'CANCELLED', ?)",
                )
                .bind(id)
                .bind(format!("uid-{}", id))
                .bind(seq)
                .execute(&pool)
                .await
                .expect("event");
                sqlx::query("INSERT INTO event_members (event_id, member_id) VALUES (?, 1)")
                    .bind(id)
                    .execute(&pool)
                    .await
                    .expect("event_member");
                for (method, status, seq_sent) in rows {
                    sqlx::query(
                        "INSERT INTO event_send_log (event_id, member_id, sequence_sent, method, status) \
                          VALUES (?, 1, ?, ?, ?)",
                    )
                    .bind(id)
                    .bind(seq_sent)
                    .bind(method)
                    .bind(status)
                    .execute(&pool)
                    .await
                    .expect("send log");
                }
            }

            let ids: Vec<i64> = (1..=cases.len() as i64).collect();
            let batch = crate::commands::mail::get_send_statuses_batch_inner(&pool, ids)
                .await
                .expect("batch");
            let sync_ids = select_cancelled_mail_event_ids(&pool, &["gig".to_string()])
                .await
                .expect("sync select");

            for (i, (name, _, _, expected)) in cases.iter().enumerate() {
                let id = i as i64 + 1;
                let single = crate::commands::mail::get_event_send_status_inner(&pool, id)
                    .await
                    .expect("single");
                assert_eq!(
                    single.has_pending_update, *expected,
                    "Fall {name}: get_event_send_status_inner.has_pending_update"
                );
                assert_eq!(
                    batch[&id].has_pending_update, *expected,
                    "Fall {name}: get_send_statuses_batch_inner.has_pending_update"
                );
                assert_eq!(
                    sync_ids.contains(&id),
                    *expected,
                    "Fall {name}: select_cancelled_mail_event_ids"
                );
            }
        });
    }

    // ----- G-09-1: has_pending_update nicht abgesagter Termine gegen New-/Updated-Selektor -----

    /// (Name, Sequenz, zugeordnet (ID, Rolle, aktiv), Log (ID, Methode, Status,
    /// sequence_sent), erwartetes `has_pending_update`).
    type G091Case = (
        &'static str,
        i64,
        Vec<(i64, &'static str, i64)>,
        Vec<(i64, &'static str, &'static str, i64)>,
        bool,
    );

    /// Fixture der Faelle A bis L (alle CONFIRMED, Typ Gig, Ende nach `INT08_NOW`;
    /// Event-ID = laufende Nummer ab 1, Mitglieder-IDs je Fall disjunkt). Liefert
    /// je Fall (Name, Event-ID, erwartetes `has_pending_update`); die Erwartung
    /// ist eine feste Spalte, nie aus einer Seite abgeleitet. Von 09-12
    /// wiederverwendbar.
    ///
    /// Fall (Sequenz; zugeordnet; Log) -> "Termin schuldet Mail":
    ///   A seq 0; M aktiv; kein Log -> true (New)
    ///   B seq 0; M1, M2; M1 REQUEST sent 0, M2 REQUEST failed 0 -> true (Teilversand)
    ///   C seq 0; M1, M2; beide REQUEST sent 0 -> false
    ///   D seq 1; M; REQUEST sent 0 -> true
    ///   E seq 0; M1 zugeordnet REQUEST sent 0; M2 nur im Log REQUEST sent 0 -> true
    ///     (ausgetragen, CANCEL offen)
    ///   F seq 0; niemand zugeordnet; M nur im Log REQUEST sent 0 -> true
    ///   G seq 0; M; REQUEST failed 0 -> true (New, komplett gescheitert)
    ///   H seq 1; M1 zugeordnet REQUEST sent 0; M2 nur im Log REQUEST sent 0 und
    ///     CANCEL sent 1 -> true (M1 ausstehend; MAX ueber CANCEL-Zeile taeuscht)
    ///   I seq 1; nur ein Manager (aktiv) und ein inaktiver Musiker, der Inaktive
    ///     hat REQUEST sent 0 -> false (Gegenrichtung)
    ///   J seq 1; M; REQUEST sent 0 und REQUEST sent 1 -> false
    ///   K seq 0; niemand zugeordnet; kein Log -> false
    ///   L seq 1; M zugeordnet; REQUEST sent 0 und CANCEL sent 1 -> true (CANCEL zum
    ///     aktuellen Stand ist kein aktueller REQUEST)
    async fn g091_seed_cases(pool: &sqlx::SqlitePool) -> Vec<(&'static str, i64, bool)> {
        const M: &str = "Musiker";
        const R: &str = "REQUEST";
        const C: &str = "CANCEL";
        let cases: Vec<G091Case> = vec![
            ("A", 0, vec![(10, M, 1)], vec![], true),
            (
                "B",
                0,
                vec![(20, M, 1), (21, M, 1)],
                vec![(20, R, "sent", 0), (21, R, "failed", 0)],
                true,
            ),
            (
                "C",
                0,
                vec![(30, M, 1), (31, M, 1)],
                vec![(30, R, "sent", 0), (31, R, "sent", 0)],
                false,
            ),
            ("D", 1, vec![(40, M, 1)], vec![(40, R, "sent", 0)], true),
            (
                "E",
                0,
                vec![(50, M, 1)],
                vec![(50, R, "sent", 0), (51, R, "sent", 0)],
                true,
            ),
            ("F", 0, vec![], vec![(60, R, "sent", 0)], true),
            ("G", 0, vec![(70, M, 1)], vec![(70, R, "failed", 0)], true),
            (
                "H",
                1,
                vec![(80, M, 1)],
                vec![(80, R, "sent", 0), (81, R, "sent", 0), (81, C, "sent", 1)],
                true,
            ),
            (
                "I",
                1,
                vec![(90, "Manager", 1), (91, M, 0)],
                vec![(91, R, "sent", 0)],
                false,
            ),
            (
                "J",
                1,
                vec![(100, M, 1)],
                vec![(100, R, "sent", 0), (100, R, "sent", 1)],
                false,
            ),
            ("K", 0, vec![], vec![], false),
            // Defensiver Pin fuer den Methodenfilter in SENT_CURRENT_REQUEST_SQL
            // (WR-01 aus 09-REVIEW). Im Produktivfluss unerreichbar: Wiederzuordnen
            // aendert die Empfaengerliste und erhoeht damit die Sequenz (events.rs,
            // ics_changed bzw. sequence + 1 in update_event), Mitglied-Loeschen
            // erhoeht sie ebenfalls (members.rs, BEH02). Kein Bug-Fix.
            (
                "L",
                1,
                vec![(140, M, 1)],
                vec![(140, R, "sent", 0), (140, C, "sent", 1)],
                true,
            ),
        ];
        let mut out = Vec::new();
        for (i, (name, seq, members, log, expected)) in cases.iter().enumerate() {
            let id = i as i64 + 1;
            int08_seed(pool, id, *seq, members, log).await;
            out.push((*name, id, *expected));
        }
        out
    }

    /// G-09-1 (UAT Test 4): fuer nicht abgesagte Termine (aktivierter Typ, Ende in
    /// der Zukunft) ist `has_pending_update` in Einzel- und Batch-Pfad genau dann
    /// true, wenn New- oder Updated-Selektor den Termin waehlt. Feste
    /// Erwartungsspalte (`g091_seed_cases`). Der Test bricht nicht am ersten Fall
    /// ab, sondern sammelt alle Abweichungen (Fall, Seite, Ist, Soll).
    #[test]
    fn g091_pending_update_matches_new_and_updated_selectors() {
        block_on(async {
            let pool = setup_pool().await;
            let cases = g091_seed_cases(&pool).await;
            let ids: Vec<i64> = cases.iter().map(|(_, id, _)| *id).collect();
            let batch = crate::commands::mail::get_send_statuses_batch_inner(&pool, ids)
                .await
                .expect("batch");
            let (new, updated) = int08_selected(&pool).await;

            let mut mismatches: Vec<String> = Vec::new();
            for (name, id, expected) in &cases {
                let single = crate::commands::mail::get_event_send_status_inner(&pool, *id)
                    .await
                    .expect("single")
                    .has_pending_update;
                let batch_val = batch[id].has_pending_update;
                let selected = new.contains(id) || updated.contains(id);
                for (side, actual) in [
                    ("Einzelstatus", single),
                    ("Batch", batch_val),
                    ("New-/Updated-Selektor", selected),
                ] {
                    if actual != *expected {
                        mismatches.push(format!(
                            "Fall {name}, {side}: Ist {actual}, Soll {expected}"
                        ));
                    }
                }
            }
            assert!(
                mismatches.is_empty(),
                "Abweichungen ({}): {:#?}",
                mismatches.len(),
                mismatches
            );
        });
    }

    /// D-23: die Anzeige kennt weder Zeit- noch Typfilter. Zwei Termine wie
    /// Fall B (Teilversand): einer endet vor `INT08_NOW`, einer hat einen nicht
    /// aktivierten Typ. Anzeige true, aber kein Selektor waehlt den Termin.
    #[test]
    fn g091_display_ignores_time_and_type_filters() {
        block_on(async {
            let pool = setup_pool().await;
            for (id, m1, m2) in [(1_i64, 20_i64, 21_i64), (2, 30, 31)] {
                int08_seed(
                    &pool,
                    id,
                    0,
                    &[(m1, "Musiker", 1), (m2, "Musiker", 1)],
                    &[(m1, "REQUEST", "sent", 0), (m2, "REQUEST", "failed", 0)],
                )
                .await;
            }
            sqlx::query("UPDATE events SET end_at = '2000-01-01T12:00:00.000Z' WHERE id = 1")
                .execute(&pool)
                .await
                .expect("end_at");
            sqlx::query("UPDATE events SET event_type = 'Probe' WHERE id = 2")
                .execute(&pool)
                .await
                .expect("event_type");

            let batch = crate::commands::mail::get_send_statuses_batch_inner(&pool, vec![1, 2])
                .await
                .expect("batch");
            let (new, updated) = int08_selected(&pool).await;
            for (id, label) in [(1_i64, "Ende vergangen"), (2, "Typ nicht aktiviert")] {
                let single = crate::commands::mail::get_event_send_status_inner(&pool, id)
                    .await
                    .expect("single");
                assert!(single.has_pending_update, "{label}: Einzelanzeige true");
                assert!(batch[&id].has_pending_update, "{label}: Batch-Anzeige true");
                assert!(
                    !new.contains(&id) && !updated.contains(&id),
                    "{label}: kein Selektor waehlt den Termin"
                );
            }
        });
    }

    /// G-09-1 / D-24 und IN-03: `has_current_recipient` und `has_pending_member` in
    /// Einzel- und Batch-Pfad gegen eine feste Erwartungsspalte (nie aus einer Seite
    /// abgeleitet; je Fall ein Paar). Fixture A bis L aus `g091_seed_cases`, dazu
    /// fuenf Zusatzfaelle (Event-IDs 13 bis 17):
    ///   M seq 0; nur ein inaktiver Musiker zugeordnet, REQUEST sent 0 -> false/false
    ///   N seq 0; nur ein Manager zugeordnet, REQUEST sent 0 -> false/false
    ///   O wie C, Status per UPDATE auf CANCELLED -> false/false
    ///   P seq 0; aktiver Musiker zugeordnet, kein Log, Status per UPDATE auf
    ///     CANCELLED -> false/false (das rohe SQL waere pending true: prueft das
    ///     Erzwingen bei CANCELLED)
    ///   Q seq 1; Musiker 1 REQUEST sent 0 und 1, Musiker 2 REQUEST sent 0 ->
    ///     true/true (IN-03-Gegenbeispiel: `has_current_recipient` allein trennt
    ///     reine Absage-Schuld nicht von ausstehenden Mitgliedern)
    /// Der Test sammelt alle Abweichungen (Fall, Feld, Seite, Ist, Soll).
    #[test]
    fn g091_has_current_recipient_matches_table() {
        block_on(async {
            let pool = setup_pool().await;
            let cases = g091_seed_cases(&pool).await;
            // (Fall, Event-ID, has_current_recipient, has_pending_member)
            let mut expected: Vec<(&'static str, i64, bool, bool)> = Vec::new();
            // A bis L in Fixture-Reihenfolge (feste Spalte).
            let fixture_column = [
                (false, true),  // A
                (true, true),   // B
                (true, false),  // C
                (false, true),  // D
                (true, false),  // E
                (false, false), // F
                (false, true),  // G
                (false, true),  // H
                (false, false), // I
                (true, false),  // J
                (false, false), // K
                (false, true),  // L
            ];
            assert_eq!(
                cases.len(),
                fixture_column.len(),
                "Fixture g091_seed_cases und Erwartungsspalte muessen gleich lang sein"
            );
            for ((name, id, _), (current, pending)) in cases.iter().zip(fixture_column) {
                expected.push((*name, *id, current, pending));
            }
            let base = cases.len() as i64;
            int08_seed(
                &pool,
                base + 1,
                0,
                &[(110, "Musiker", 0)],
                &[(110, "REQUEST", "sent", 0)],
            )
            .await;
            expected.push(("M", base + 1, false, false));
            int08_seed(
                &pool,
                base + 2,
                0,
                &[(120, "Manager", 1)],
                &[(120, "REQUEST", "sent", 0)],
            )
            .await;
            expected.push(("N", base + 2, false, false));
            int08_seed(
                &pool,
                base + 3,
                0,
                &[(130, "Musiker", 1), (131, "Musiker", 1)],
                &[(130, "REQUEST", "sent", 0), (131, "REQUEST", "sent", 0)],
            )
            .await;
            sqlx::query("UPDATE events SET status = 'CANCELLED' WHERE id = ?")
                .bind(base + 3)
                .execute(&pool)
                .await
                .expect("cancel O");
            expected.push(("O", base + 3, false, false));
            int08_seed(&pool, base + 4, 0, &[(150, "Musiker", 1)], &[]).await;
            sqlx::query("UPDATE events SET status = 'CANCELLED' WHERE id = ?")
                .bind(base + 4)
                .execute(&pool)
                .await
                .expect("cancel P");
            expected.push(("P", base + 4, false, false));
            int08_seed(
                &pool,
                base + 5,
                1,
                &[(160, "Musiker", 1), (161, "Musiker", 1)],
                &[
                    (160, "REQUEST", "sent", 0),
                    (160, "REQUEST", "sent", 1),
                    (161, "REQUEST", "sent", 0),
                ],
            )
            .await;
            expected.push(("Q", base + 5, true, true));

            let ids: Vec<i64> = expected.iter().map(|(_, id, _, _)| *id).collect();
            let batch = crate::commands::mail::get_send_statuses_batch_inner(&pool, ids)
                .await
                .expect("batch");

            let mut mismatches: Vec<String> = Vec::new();
            for (name, id, want_current, want_pending) in &expected {
                let single = crate::commands::mail::get_event_send_status_inner(&pool, *id)
                    .await
                    .expect("single");
                for (field, side, actual, want) in [
                    (
                        "has_current_recipient",
                        "Einzelstatus",
                        single.has_current_recipient,
                        *want_current,
                    ),
                    (
                        "has_current_recipient",
                        "Batch",
                        batch[id].has_current_recipient,
                        *want_current,
                    ),
                    (
                        "has_pending_member",
                        "Einzelstatus",
                        single.has_pending_member,
                        *want_pending,
                    ),
                    (
                        "has_pending_member",
                        "Batch",
                        batch[id].has_pending_member,
                        *want_pending,
                    ),
                ] {
                    if actual != want {
                        mismatches.push(format!(
                            "Fall {name}, {field}, {side}: Ist {actual}, Soll {want}"
                        ));
                    }
                }
            }
            assert!(
                mismatches.is_empty(),
                "Abweichungen ({}): {:#?}",
                mismatches.len(),
                mismatches
            );
        });
    }

    // ----- INT-08 / D-19: Cancelled-Selektor pro Mitglied -----

    /// Legt einen CANCELLED-Termin (Seq 3, Typ `event_type`) und ein Mitglied mit
    /// `role` an, dessen letzte gesendete Zeile ein REQUEST ist. Kein
    /// `event_members`-Eintrag; den setzt der Aufrufer bei Bedarf.
    async fn int08_seed_cancelled(
        pool: &sqlx::SqlitePool,
        event_id: i64,
        event_type: &str,
        member_id: i64,
        role: &str,
    ) {
        sqlx::query(
            "INSERT INTO events (id, uid, title, start_at, end_at, event_type, status, sequence) \
              VALUES (?, ?, 'E', '2099-01-01T10:00:00.000Z', '2099-01-01T12:00:00.000Z', ?, 'CANCELLED', 3)",
        )
        .bind(event_id)
        .bind(format!("uid-{}", event_id))
        .bind(event_type)
        .execute(pool)
        .await
        .expect("event");
        sqlx::query("INSERT INTO members (id, name, email, role, active) VALUES (?, 'M', ?, ?, 1)")
            .bind(member_id)
            .bind(format!("m{}@test.local", member_id))
            .bind(role)
            .execute(pool)
            .await
            .expect("member");
        sqlx::query(
            "INSERT INTO event_send_log (event_id, member_id, sequence_sent, method, status) \
              VALUES (?, ?, 2, 'REQUEST', 'sent')",
        )
        .bind(event_id)
        .bind(member_id)
        .execute(pool)
        .await
        .expect("send log");
    }

    /// Der Selektor spiegelt den Empfaengerfilter von `send_cancel_core`: ein
    /// inzwischen zum Manager gewordenes Mitglied mit offenem REQUEST macht den
    /// Termin nicht waehlbar. Kontrolle: derselbe Aufbau mit Rolle Musiker wird
    /// gewaehlt (sonst waere der Test leer).
    #[test]
    fn int08_cancelled_selector_ignores_manager_only() {
        block_on(async {
            let pool = setup_pool().await;
            int08_seed_cancelled(&pool, 1, "Gig", 1, "Manager").await;
            int08_seed_cancelled(&pool, 2, "Gig", 2, "Musiker").await;

            let ids = select_cancelled_mail_event_ids(&pool, &["gig".to_string()])
                .await
                .expect("select");
            assert!(!ids.contains(&1), "Manager-only darf nicht gewaehlt werden");
            assert!(ids.contains(&2), "Kontrolle: Musiker wird gewaehlt");
        });
    }

    /// Ein ausgetragenes Mitglied (keine `event_members`-Zeile) mit offenem
    /// REQUEST schuldet weiter ein CANCEL: kein JOIN auf `event_members`.
    #[test]
    fn int08_cancelled_selector_without_event_members() {
        block_on(async {
            let pool = setup_pool().await;
            int08_seed_cancelled(&pool, 1, "Gig", 1, "Musiker").await;
            let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM event_members")
                .fetch_one(&pool)
                .await
                .expect("count");
            assert_eq!(rows, 0, "Fixture: keine event_members-Zeilen");

            let ids = select_cancelled_mail_event_ids(&pool, &["gig".to_string()])
                .await
                .expect("select");
            assert!(ids.contains(&1), "ohne event_members trotzdem gewaehlt");
        });
    }

    /// Typfilter: ein Termin eines nicht aktivierten Typs wird nicht gewaehlt,
    /// derselbe Termin mit aktiviertem Typ schon.
    #[test]
    fn int08_cancelled_selector_respects_type_filter() {
        block_on(async {
            let pool = setup_pool().await;
            int08_seed_cancelled(&pool, 1, "Gig", 1, "Musiker").await;

            let other = select_cancelled_mail_event_ids(&pool, &["probe".to_string()])
                .await
                .expect("select other type");
            assert!(!other.contains(&1), "Typ nicht in der Liste");

            let enabled = select_cancelled_mail_event_ids(&pool, &["gig".to_string()])
                .await
                .expect("select enabled type");
            assert!(enabled.contains(&1), "Kontrolle: aktivierter Typ");
        });
    }

    /// Fehler reisen in `full_sync` nur als Fehlerart ins Log. Die Push- und
    /// Datenbankwege lassen sich nicht gezielt zum Scheitern bringen, deshalb
    /// am Quelltext.
    #[test]
    fn sec08_sync_log_errors_are_classified() {
        let calls = crate::logging::log_scan::calls(include_str!("sync.rs"));
        assert!(calls.len() >= 20, "nur {} Aufrufe", calls.len());
        let raw = |name: &str| matches!(name.trim_start_matches('&'), "e" | "err" | "w");
        // Die drei Erkennungs-Abfragen liefern `sqlx::Error`, also nie
        // Kalender- oder Servertext.
        let database = |format: &str| {
            format.contains("full_sync: Abfrage") && format.contains("Events fehlgeschlagen")
        };
        let found: Vec<_> = calls
            .iter()
            .filter(|c| !database(&c.format))
            .filter(|c| c.args.iter().any(|a| raw(a)) || c.inline.iter().any(|n| raw(n)))
            .map(|c| (c.line, c.format.clone()))
            .collect();
        assert!(found.is_empty(), "{found:#?}");
    }

    // ----- D-25: nicht bestätigter Mailserver -----

    #[test]
    fn trust_smtp_full_sync_reports_once() {
        use crate::commands::settings::get_settings_inner;
        use crate::server_trust::testing::with_smtp;
        use crate::server_trust::SmtpTarget;
        block_on(async {
            let pool = setup_pool().await;
            sqlx::query(
                "INSERT INTO members (id, name, email, role, active) \
                 VALUES (1, 'Anna', 'anna@band.de', 'Musiker', 1)",
            )
            .execute(&pool)
            .await
            .expect("member");
            for id in 1..=3i64 {
                sqlx::query(
                    "INSERT INTO events (id, uid, title, start_at, end_at, status, sequence, \
                     event_type) VALUES (?, ?, 'Gig', '2099-08-01T18:00:00.000Z', \
                     '2099-08-01T20:00:00.000Z', 'CONFIRMED', 1, 'gig')",
                )
                .bind(id)
                .bind(format!("uid-{id}"))
                .execute(&pool)
                .await
                .expect("event");
                sqlx::query("INSERT INTO event_members (event_id, member_id) VALUES (?, 1)")
                    .bind(id)
                    .execute(&pool)
                    .await
                    .expect("event member");
            }
            sqlx::query(
                "UPDATE settings SET smtp_host = 'fremd.example', smtp_port = 587, \
                 smtp_password = 'secret', smtp_encryption = 'STARTTLS' WHERE id = 1",
            )
            .execute(&pool)
            .await
            .expect("settings");
            let settings = get_settings_inner(&pool).await.expect("settings");
            let types = vec!["gig".to_string()];
            let pending = select_new_mail_event_ids(&pool, &types)
                .await
                .expect("new")
                .len()
                + select_updated_mail_event_ids(&pool, &types)
                    .await
                    .expect("updated")
                    .len()
                + select_cancelled_mail_event_ids(&pool, &types)
                    .await
                    .expect("cancelled")
                    .len();
            assert_eq!(pending, 3);

            let confirmed = SmtpTarget::new("mail.example.org", 587, "STARTTLS");
            with_smtp(confirmed, async {
                // Vorher `true`, damit die Neuberechnung belegt ist.
                let fresh = || FullSyncResult {
                    success: true,
                    ..Default::default()
                };

                let mut result = fresh();
                assert!(reject_unconfirmed_mail_server(
                    &mut result,
                    &settings,
                    pending
                ));
                assert_eq!(
                    result.email_errors,
                    [AppError::MailServerNotConfirmed.to_string()]
                );
                assert!(!result.success);

                let mut result = fresh();
                assert!(!reject_unconfirmed_mail_server(&mut result, &settings, 0));
                assert!(result.email_errors.is_empty() && result.success);

                // Leerer Host: der bisherige Weg samt Meldung.
                let mut empty = get_settings_inner(&pool).await.expect("settings");
                empty.smtp_host = "  ".to_string();
                let mut result = fresh();
                assert!(!reject_unconfirmed_mail_server(
                    &mut result,
                    &empty,
                    pending
                ));
                assert!(result.email_errors.is_empty());
            })
            .await;

            let own = SmtpTarget::new("fremd.example", 587, "STARTTLS");
            with_smtp(own, async {
                let mut result = FullSyncResult::default();
                assert!(!reject_unconfirmed_mail_server(
                    &mut result,
                    &settings,
                    pending
                ));
                assert!(result.email_errors.is_empty());
            })
            .await;
        });
    }
}

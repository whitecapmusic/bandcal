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

use crate::commands::blockers::SyncError;
use crate::{
    db::AppState,
    error::{AppError, Result},
};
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
// Public command (Platzhalter -- volle Orchestrierung folgt in Task 2)
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn full_sync(
    state: State<'_, AppState>,
    _app: tauri::AppHandle,
    _notify: bool,
) -> Result<FullSyncResult> {
    // D-11: identischer Kollisions-String wie an allen anderen sieben
    // try_begin_cancellable-Aufrufstellen (Plan 02-01).
    let _guard = state.try_begin_cancellable().ok_or_else(|| {
        AppError::Other("Es läuft bereits ein Sync — bitte warten oder abbrechen".to_string())
    })?;
    // TODO(Task 2): full_sync_inner(&state.db, Some(&_app), &state.sync_cancel, _notify).await
    Ok(FullSyncResult::default())
}

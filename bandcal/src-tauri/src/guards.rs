//! INT-10: Sperren für Abläufe, die die Datenbankdatei ersetzen oder die
//! CalDAV-Einstellungen ändern.

use crate::{db::AppState, error::Result};
use std::time::Duration;

/// Wie lange ein DB-Wechsel auf Versand und laufende DB-Nutzung wartet, bevor
/// er ablehnt (D-03).
pub(crate) const DB_REPLACE_LOCK_WAIT: Duration = Duration::from_secs(15);

/// Alles, was ein DB-ersetzender Command bis zum Neustart halten muss.
#[derive(Debug)]
pub(crate) struct DbReplaceGuards {}

/// Durchreicher ohne Sperren (roter Lauf).
pub(crate) async fn acquire_db_replace(
    _state: &AppState,
    _wait: Duration,
) -> Result<DbReplaceGuards> {
    Ok(DbReplaceGuards {})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::mail::acquire_send_lock;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Instant;

    /// Kurzes Warten für Ablehnungs-Asserts: die Sperre hält der Test selbst.
    const SHORT_WAIT: Duration = Duration::from_millis(50);

    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        tauri::async_runtime::block_on(fut)
    }

    async fn test_state() -> AppState {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite");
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

    #[test]
    fn int10_replace_rejects_during_sync() {
        block_on(async {
            let state = test_state().await;
            let _sync = state.try_begin_cancellable().expect("Sync-Lock frei");

            // Das volle Timeout übergeben: eine sofortige Ablehnung belegt,
            // dass gegen den Sync gar nicht gewartet wird (D-01).
            let started = Instant::now();
            let err = acquire_db_replace(&state, DB_REPLACE_LOCK_WAIT)
                .await
                .expect_err("während eines Syncs muss abgelehnt werden");

            assert!(
                started.elapsed() < Duration::from_secs(5),
                "Ablehnung darf nicht warten"
            );
            assert!(err.to_string().contains("Sync"), "Meldung: {err}");
            assert!(
                !state.sync_cancel.load(Ordering::SeqCst),
                "der laufende Sync darf nicht abgebrochen werden"
            );
        });
    }

    #[test]
    fn int10_replace_rejects_when_send_lock_held() {
        block_on(async {
            let state = test_state().await;
            let _send = acquire_send_lock().await;

            let err = acquire_db_replace(&state, SHORT_WAIT)
                .await
                .expect_err("bei belegter Sendesperre muss abgelehnt werden");

            assert!(err.to_string().contains("E-Mails"), "Meldung: {err}");
            assert!(
                state.try_begin_cancellable().is_some(),
                "der Sync-Lock muss nach der Ablehnung wieder frei sein"
            );
        });
    }

    #[test]
    fn int10_replace_holds_sync_and_send_lock() {
        block_on(async {
            let state = test_state().await;
            let _guards = acquire_db_replace(&state, DB_REPLACE_LOCK_WAIT)
                .await
                .expect("Sperren erhältlich");

            assert!(
                state.try_begin_cancellable().is_none(),
                "kein Sync während des DB-Wechsels"
            );
            assert!(
                tokio::time::timeout(SHORT_WAIT, acquire_send_lock())
                    .await
                    .is_err(),
                "kein Versand während des DB-Wechsels"
            );
        });
    }
}

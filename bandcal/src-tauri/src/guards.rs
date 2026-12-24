//! INT-10: Sperren für Abläufe, die die Datenbankdatei ersetzen oder die
//! CalDAV-Einstellungen ändern.

//!
//! Reihenfolge überall: Sync-Guard (try), DB-Wechsel-Gate, Sendesperre
//! (D-03). Die Sendesperre wird nie nach einem `begin()` genommen, sonst droht
//! ein Deadlock mit `close()`, das ohne Timeout auf alle Verbindungen wartet
//! (D-04).

use crate::{
    commands::mail::acquire_send_lock,
    db::AppState,
    error::{AppError, Result},
};
use std::time::Duration;
use tokio::sync::{Mutex, MutexGuard, OwnedMutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

const SYNC_BUSY: &str =
    "Es läuft gerade ein Sync — bitte warten oder abbrechen und dann erneut versuchen";
const SEND_BUSY: &str = "Es werden gerade E-Mails versendet oder Termine gelöscht — bitte kurz warten und dann erneut versuchen";

/// Wie lange ein DB-Wechsel auf Versand und laufende DB-Nutzung wartet, bevor
/// er ablehnt (D-03).
pub(crate) const DB_REPLACE_LOCK_WAIT: Duration = Duration::from_secs(15);

/// Schreiber: ein DB-Wechsel. Leser: mehrstufige Abläufe, die währenddessen
/// denselben Pool brauchen (`enter_db_use`).
pub(crate) static DB_REPLACE_GATE: RwLock<()> = RwLock::const_new(());

/// Kurze Sperre für alles, was CalDAV-Einstellungen schreibt.
static CALDAV_CONFIG_LOCK: Mutex<()> = Mutex::const_new(());

/// Wartet, bis andere Schreiber der CalDAV-Einstellungen fertig sind, damit kurz
/// nacheinander gespeicherte Felder sich nicht gegenseitig mit der Sync-Meldung
/// ablehnen. Reihenfolge: erst diese Sperre, dann `try_sync_guard`; den
/// Sync-Guard vor ihr wieder freigeben. Nie über einen Netzwerkaufruf halten.
pub(crate) async fn lock_caldav_config() -> MutexGuard<'static, ()> {
    CALDAV_CONFIG_LOCK.lock().await
}

/// Alles, was ein DB-ersetzender Command bis zum Neustart halten muss.
/// Feldreihenfolge = Freigabereihenfolge, also umgekehrt zum Erwerb.
#[derive(Debug)]
pub(crate) struct DbReplaceGuards {
    _send: MutexGuard<'static, ()>,
    _gate: RwLockWriteGuard<'static, ()>,
    _sync: OwnedMutexGuard<()>,
}

/// Sync-Guard ohne Warten; lehnt während eines laufenden Syncs ab (D-01).
pub(crate) fn try_sync_guard(state: &AppState) -> Result<OwnedMutexGuard<()>> {
    state
        .try_begin_cancellable()
        .ok_or_else(|| AppError::Other(SYNC_BUSY.to_string()))
}

/// Nimmt alle Sperren für einen DB-Wechsel. Gegen einen Sync wird nicht
/// gewartet; Gate und Sendesperre müssen zusammen innerhalb von `wait` frei
/// werden. Bei `Err` ist nichts mehr belegt und nichts geändert.
pub(crate) async fn acquire_db_replace(
    state: &AppState,
    wait: Duration,
) -> Result<DbReplaceGuards> {
    let sync = try_sync_guard(state)?;
    let (gate, send) = tokio::time::timeout(wait, async {
        let gate = DB_REPLACE_GATE.write().await;
        let send = acquire_send_lock().await;
        (gate, send)
    })
    .await
    .map_err(|_| AppError::Other(SEND_BUSY.to_string()))?;

    // SEC-06 / D-25: Die neue Datenbank darf sich beim nächsten Start nicht
    // selbst bestätigen. Bei `Err` fallen die Sperren, nichts ist geändert.
    crate::server_trust::seal()?;

    Ok(DbReplaceGuards {
        _send: send,
        _gate: gate,
        _sync: sync,
    })
}

/// Lese-Guard für mehrstufige Abläufe, die kein DB-Wechsel unterbrechen darf.
/// Nie verschachteln: ein wartender Schreiber blockiert den zweiten Leser.
pub(crate) async fn enter_db_use() -> RwLockReadGuard<'static, ()> {
    DB_REPLACE_GATE.read().await
}

#[cfg(test)]
mod tests {
    use super::*;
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
            assert!(
                tokio::time::timeout(SHORT_WAIT, enter_db_use())
                    .await
                    .is_err(),
                "kein mehrstufiger DB-Ablauf während des DB-Wechsels"
            );
        });
    }
}

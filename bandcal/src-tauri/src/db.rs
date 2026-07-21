use sqlx::{sqlite::SqliteConnectOptions, Pool, Sqlite, SqlitePool};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::{App, Manager};

/// Shared application state managed by Tauri.
/// All Tauri commands that access the database receive this via `State<'_, AppState>`.
pub struct AppState {
    pub db: Pool<Sqlite>,
    /// Resolved path to the SQLite database file (default or custom).
    pub db_path: PathBuf,
    /// Cancellation flag for the background feed-sync loop.
    /// Set to `true` by `cancel_sync` command; reset to `false` at sync start.
    pub sync_cancel: Arc<AtomicBool>,
    /// Serialisiert alle stornierbaren Sync-/Push-Operationen, damit nebenläufige
    /// Commands sich nicht gegenseitig das Cancel-Flag zurücksetzen (M06).
    /// Wird für die gesamte Dauer einer Operation gehalten.
    pub sync_lock: Arc<tokio::sync::Mutex<()>>,
}

impl AppState {
    /// Startet eine stornierbare Sync-/Push-Operation.
    ///
    /// Holt zuerst den exklusiven Sync-Lock (serialisiert gegen jede andere
    /// stornierbare Operation), DANN wird das Cancel-Flag gelöscht. Gibt einen
    /// Guard zurück, der für die gesamte Operation gehalten werden muss; beim
    /// Droppen wird der Lock freigegeben.
    ///
    /// Reihenfolge ist wichtig: Der Reset passiert *nach* dem Holen des Locks,
    /// sodass eine vorherige Operation vollständig beendet ist, bevor wir das Flag
    /// löschen — und `cancel_sync` (das nur das Flag setzt, aber nie den Lock holt)
    /// bleibt jederzeit reaktionsfähig.
    pub async fn begin_cancellable(&self) -> tokio::sync::OwnedMutexGuard<()> {
        let guard = self.sync_lock.clone().lock_owned().await;
        self.sync_cancel.store(false, Ordering::SeqCst);
        guard
    }

    /// Nicht-blockierende Variante (D-11): lehnt sofort mit `None` ab, statt zu
    /// warten, wenn bereits eine andere stornierbare Operation läuft.
    ///
    /// Kritische Reihenfolge (Pitfall 5): der Cancel-Reset darf NUR passieren,
    /// wenn der Lock tatsächlich erworben wurde — der `?`-Kurzschluss auf
    /// `try_lock_owned().ok()` verhindert den Reset bei belegtem Lock, sodass ein
    /// gerade laufender (evtl. gerade abgebrochener) Sync sein Cancel-Flag durch
    /// einen fast gleichzeitigen, abgelehnten zweiten Versuch nicht verliert.
    pub fn try_begin_cancellable(&self) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        let guard = self.sync_lock.clone().try_lock_owned().ok()?;
        self.sync_cancel.store(false, Ordering::SeqCst);
        Some(guard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        tauri::async_runtime::block_on(fut)
    }

    async fn build_state() -> AppState {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite");

        AppState {
            db: pool,
            db_path: PathBuf::from("test.sqlite"),
            sync_cancel: Arc::new(AtomicBool::new(false)),
            sync_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    /// Test 1 (Kollision): ein gehaltener Guard laesst einen zweiten
    /// try_begin_cancellable-Aufruf sofort mit None scheitern -- kein .await,
    /// kein Blockieren.
    #[test]
    fn try_begin_cancellable_rejects_when_locked() {
        block_on(async {
            let state = build_state().await;
            let _held = state.try_begin_cancellable().expect("erster Guard frei");
            assert!(
                state.try_begin_cancellable().is_none(),
                "zweiter Versuch muss sofort None liefern"
            );
        });
    }

    /// Test 2 (Pitfall 5, Flag-Erhalt): ein abgelehnter try_begin_cancellable-
    /// Aufruf darf das Cancel-Flag eines laufenden (bereits auf true gesetzten)
    /// Syncs nicht zuruecksetzen.
    #[test]
    fn try_begin_cancellable_preserves_cancel_flag_on_rejection() {
        block_on(async {
            let state = build_state().await;
            let _held = state.try_begin_cancellable().expect("erster Guard frei");
            state.sync_cancel.store(true, Ordering::SeqCst);

            assert!(
                state.try_begin_cancellable().is_none(),
                "Lock ist belegt -- muss None liefern"
            );
            assert!(
                state.sync_cancel.load(Ordering::SeqCst),
                "abgelehnter Versuch darf das Cancel-Flag nicht zuruecksetzen"
            );
        });
    }

    /// Test 3 (Reset im Erfolgsfall): ist der Lock frei, resettet ein
    /// erfolgreicher try_begin_cancellable-Aufruf das Cancel-Flag auf false.
    #[test]
    fn try_begin_cancellable_resets_flag_on_success() {
        block_on(async {
            let state = build_state().await;
            state.sync_cancel.store(true, Ordering::SeqCst);

            let guard = state.try_begin_cancellable();
            assert!(guard.is_some(), "Lock ist frei -- muss Some liefern");
            assert!(
                !state.sync_cancel.load(Ordering::SeqCst),
                "erfolgreicher Erwerb muss das Cancel-Flag zuruecksetzen"
            );
        });
    }
}

/// Initialize the SQLite database for the application.
///
/// - Reads `bandcal-config.json` from the app data directory for a custom DB path
/// - If custom path is configured but inaccessible, falls back to default and resets config
/// - Uses WAL journal mode by default; switches to DELETE for network/UNC paths
/// - Runs all pending sqlx migrations from `./migrations/`
///
/// Returns both the `SqlitePool` and the resolved `PathBuf` for the database file.
pub async fn setup_db(app: &App) -> (SqlitePool, PathBuf) {
    let app_data_dir = app
        .path()
        .app_data_dir()
        .expect("Failed to resolve app data directory");

    std::fs::create_dir_all(&app_data_dir).expect("Failed to create app data directory");

    // Read external config for custom DB path
    let config = crate::config::read_config(&app_data_dir);

    let (db_path, is_network) = if let Some(ref custom) = config.db_path {
        let custom_path = PathBuf::from(custom);
        let custom_dir = custom_path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."));

        // Validate: directory must exist and be accessible
        if custom_dir.exists() {
            let network = crate::config::is_network_path(custom_dir);
            log::info!(
                "Verwende benutzerdefinierten Datenbank-Pfad: {} (Netzwerk: {})",
                custom_path.display(),
                network
            );
            (custom_path, network)
        } else {
            log::warn!(
                "Benutzerdefinierter Datenbank-Pfad nicht erreichbar: {} -- Fallback auf Standard",
                custom_path.display()
            );
            // Reset config to default
            let reset_config = crate::config::DbConfig { db_path: None };
            if let Err(e) = crate::config::write_config(&app_data_dir, &reset_config) {
                log::error!("Config-Reset fehlgeschlagen: {}", e);
            }
            (app_data_dir.join("bandcal.sqlite"), false)
        }
    } else {
        (app_data_dir.join("bandcal.sqlite"), false)
    };

    // Ensure the parent directory exists for the resolved path
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent).expect("Failed to create database directory");
    }

    let journal_mode = if is_network {
        log::info!("Netzwerk-Pfad erkannt -- verwende DELETE Journal-Modus");
        sqlx::sqlite::SqliteJournalMode::Delete
    } else {
        sqlx::sqlite::SqliteJournalMode::Wal
    };

    let options = SqliteConnectOptions::from_str(&format!(
        "sqlite:{}",
        db_path.to_str().expect("Path contains invalid UTF-8")
    ))
    .expect("Failed to parse SQLite connection string")
    .create_if_missing(true)
    .journal_mode(journal_mode);

    let db = SqlitePool::connect_with(options).await.unwrap_or_else(|e| {
        log::error!("Datenbank-Verbindung fehlgeschlagen: {}", e);
        panic!("Failed to open SQLite database: {}", e);
    });

    log::info!("Datenbank initialisiert: {}", db_path.display());

    sqlx::migrate!("./migrations")
        .run(&db)
        .await
        .unwrap_or_else(|e| {
            log::error!("Datenbank-Migrationen fehlgeschlagen: {}", e);
            panic!("Failed to run database migrations: {}", e);
        });

    log::info!("Migrationen ausgefuehrt");

    (db, db_path)
}

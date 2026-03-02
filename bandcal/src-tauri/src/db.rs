use sqlx::{sqlite::SqliteConnectOptions, Pool, Sqlite, SqlitePool};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::atomic::AtomicBool;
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

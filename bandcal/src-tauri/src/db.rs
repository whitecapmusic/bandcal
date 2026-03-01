use sqlx::{sqlite::SqliteConnectOptions, Pool, Sqlite, SqlitePool};
use std::str::FromStr;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use tauri::{App, Manager};

/// Shared application state managed by Tauri.
/// All Tauri commands that access the database receive this via `State<'_, AppState>`.
pub struct AppState {
    pub db: Pool<Sqlite>,
    /// Cancellation flag for the background feed-sync loop.
    /// Set to `true` by `cancel_sync` command; reset to `false` at sync start.
    pub sync_cancel: Arc<AtomicBool>,
}

/// Initialize the SQLite database for the application.
///
/// - Resolves the OS-specific app data directory via Tauri's path resolver
/// - Creates the directory if it doesn't exist
/// - Opens (or creates) `bandcal.sqlite` with WAL journal mode for better concurrency
/// - Runs all pending sqlx migrations from `./migrations/`
///
/// NOTE: Uses the runtime query API (`sqlx::query()`) throughout, not the compile-time
/// `query!` macro. This avoids requiring DATABASE_URL or sqlx-data.json at compile time.
pub async fn setup_db(app: &App) -> SqlitePool {
    let mut path = app
        .path()
        .app_data_dir()
        .expect("Failed to resolve app data directory");

    std::fs::create_dir_all(&path).expect("Failed to create app data directory");

    path.push("bandcal.sqlite");

    let options = SqliteConnectOptions::from_str(&format!(
        "sqlite:{}",
        path.to_str().expect("Path contains invalid UTF-8")
    ))
    .expect("Failed to parse SQLite connection string")
    .create_if_missing(true)
    .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal);

    let db = SqlitePool::connect_with(options).await.unwrap_or_else(|e| {
        log::error!("Datenbank-Verbindung fehlgeschlagen: {}", e);
        panic!("Failed to open SQLite database: {}", e);
    });

    log::info!("Datenbank initialisiert: {}", path.display());

    sqlx::migrate!("./migrations")
        .run(&db)
        .await
        .unwrap_or_else(|e| {
            log::error!("Datenbank-Migrationen fehlgeschlagen: {}", e);
            panic!("Failed to run database migrations: {}", e);
        });

    log::info!("Migrationen ausgefuehrt");

    db
}

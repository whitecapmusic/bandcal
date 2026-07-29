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

/// Version-Literal der feed_id-Migration (Phase 3) -- MUSS mit dem echten
/// Dateinamen unter `migrations/` uebereinstimmen. Der Test
/// `pre_04_backup_version_matches_migration_file` beweist per `include_str!`,
/// dass genau diese Datei existiert.
///
/// BEGRUENDUNG (Runde-6-Gegencheck): weicht dieses Literal je vom echten
/// Dateinamen ab (Umbenennung, Renumbering, Tippfehler), ist `already_migrated`
/// DAUERHAFT false -- dann legt JEDER Start ein neues Backup an, und
/// `std::fs::rename` ueberschreibt `bandcal.pre-0.4.bak.sqlite` beim zweiten
/// Start mit einem POST-Migrations-Stand. Der Downgrade-Pfad waere still
/// zerstoert, ohne jede Fehlermeldung -- exakt das Gegenteil des Zwecks.
const PRE_04_MIGRATION_VERSION: i64 = 20260722000017;

impl AppState {
    /// Startet eine stornierbare Sync-/Push-Operation (D-11: einzige verbleibende
    /// Variante seit der Entfernung des blockierenden `begin_cancellable` in
    /// Plan 02-03 — alle Aufrufer laufen jetzt sofort-ablehnend statt zu warten).
    ///
    /// Holt den exklusiven Sync-Lock nicht-blockierend; ist er bereits belegt,
    /// wird sofort `None` zurückgegeben statt zu warten. Bei erfolgreichem Erwerb
    /// wird das Cancel-Flag gelöscht und ein Guard zurückgegeben, der für die
    /// gesamte Operation gehalten werden muss; beim Droppen wird der Lock
    /// freigegeben.
    ///
    /// Kritische Reihenfolge (Pitfall 5): der Cancel-Reset darf NUR passieren,
    /// wenn der Lock tatsächlich erworben wurde — der `?`-Kurzschluss auf
    /// `try_lock_owned().ok()` verhindert den Reset bei belegtem Lock, sodass ein
    /// gerade laufender (evtl. gerade abgebrochener) Sync sein Cancel-Flag durch
    /// einen fast gleichzeitigen, abgelehnten zweiten Versuch nicht verliert —
    /// und `cancel_sync` (das nur das Flag setzt, aber nie den Lock holt) bleibt
    /// jederzeit reaktionsfähig.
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

    /// Runde-6-Gegencheck: das Backup-Versions-Literal MUSS zum echten
    /// Migrationsdateinamen passen -- sonst ist `already_migrated` dauerhaft
    /// false und jeder Start ueberschreibt das Prae-0.4-Backup still mit
    /// einem Post-Migrations-Stand (siehe Kommentar an PRE_04_MIGRATION_VERSION).
    #[test]
    fn pre_04_backup_version_matches_migration_file() {
        // Beweist per include_str!, dass die Datei zu genau dieser Version
        // existiert (Pfadtiefe relativ zu src/).
        const _MIGRATION_FILE_EXISTS: &str =
            include_str!("../migrations/20260722000017_feed_id_and_conditional_get.sql");
        assert_eq!(PRE_04_MIGRATION_VERSION, 20260722000017);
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

    // Muss VOR dem Connect erfasst werden -- create_if_missing(true) legt die
    // Datei sonst an und der Check waere immer true.
    let db_existed = db_path.exists();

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

    // --- Einmaliges Prae-0.4-Backup (Phase 3 / PRE_04_MIGRATION_VERSION) ---
    // Die feed_id-Migration ist eine Einbahnstrasse: nach dem Drop von
    // idx_blockers_member_feed_uid findet ein aelterer Build kein
    // ON-CONFLICT-Ziel mehr, und sqlx::migrate! panikt auf die unbekannte
    // Version. VACUUM INTO schreibt einen konsistenten Snapshot inkl.
    // WAL-Inhalt in EINE Datei -- -wal/-shm-Seitendateien muessen nicht
    // mitkopiert werden. Die Konsistenz kommt aus der impliziten
    // Lese-Transaktion, in der VACUUM INTO laeuft (Snapshot-Isolation) --
    // nicht daraus, dass die Verbindung "offen" ist.
    // ENTSCHEIDUNG: ein fehlgeschlagenes Backup blockiert den Start NICHT --
    // die Migration selbst ist transaktional (sqlx wrappt jede Datei); das
    // Backup ist ein Downgrade-Pfad, kein Integritaetsschutz. Ein Start-Block
    // (z.B. bei voller Platte) wuerde die App auch dann unbenutzbar machen,
    // wenn die Migration problemlos durchliefe. D-07: still -- nur Log.
    // Die Endung .sqlite (statt .bak) ist PFLICHT: import_database filtert
    // den nativen Picker auf ["sqlite", "db"] -- ein .bak waere dort
    // unsichtbar und das Backup de facto nicht wiederherstellbar.
    // BEWUSST KEIN Datei-Existenz-Guard auf den Backup-Pfad: (1) already_migrated deckt
    // dessen erklaerten Zweck ("nicht aus Post-Migrations-Stand nachbauen")
    // vollstaendig ab; (2) nach import_database einer alten Sicherung waere
    // exists() true bei already_migrated == false -- die Einbahnstrassen-
    // Migration liefe OHNE frisches Backup ueber die importierten Daten,
    // waehrend das liegende Backup einen ANDEREN Datenstand beschreibt.
    // std::fs::rename ersetzt ein vorhandenes Ziel (Unix rename / Windows
    // MOVEFILE_REPLACE_EXISTING) -- das Backup beschreibt damit immer den
    // JUENGSTEN Prae-Migrations-Stand.
    // Bekannte Einschraenkung (dokumentiert, nicht geloest): kein
    // Single-Instance-Schutz im Projekt -- zwei parallele App-Starts koennen
    // beide bis hierher laufen; der zweite scheitert dann am .part-Ziel und
    // loggt einen Fehler (dank .part + rename ohne Korruptionsrisiko).
    //
    // ENTSCHEIDUNG (Kehrseite von D-07): ein fehlgeschlagenes Backup wird
    // NICHT wiederholt. Die Migration laeuft trotzdem, _sqlx_migrations
    // bekommt ihre Zeile, und ab dem naechsten Start greift
    // already_migrated == true. Bei voller Platte oder schreibgeschuetztem/
    // gesperrtem Ziel (Windows: rename scheitert mit PermissionDenied) heisst
    // das nicht "beim naechsten Mal nochmal", sondern "Downgrade-Pfad
    // dauerhaft weg, nur eine log::error!-Zeile" -- bewusst so (D-07).
    // Beim Parallelstart zweier Instanzen kann der Fehlerzweig des zweiten
    // Prozesses via remove_file(&tmp_path) dem ersten seinen fertigen
    // Snapshot unter dem rename wegraeumen -- dann haben BEIDE kein Backup.
    // Weiterhin keine Korruption und kein Start-Block.
    let backup_path = db_path.with_extension("pre-0.4.bak.sqlite");
    if db_existed {
        // Nur sichern, solange PRE_04_MIGRATION_VERSION noch NICHT appliziert
        // ist. Fehler/fehlende Tabelle -> safe-side (Backup anlegen).
        let already_migrated =
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM _sqlx_migrations WHERE version = ?")
                .bind(PRE_04_MIGRATION_VERSION)
                .fetch_one(&db)
                .await
                .map(|n| n > 0)
                .unwrap_or(false);
        if !already_migrated {
            let tmp_path = backup_path.with_extension("sqlite.part");
            // PFLICHT: .part-Leiche (sauberer Abbruch ODER harter Prozess-Kill
            // mitten im VACUUM) wuerde sonst jeden weiteren Versuch blockieren;
            // das Rollback-Journal des abgebrochenen VACUUM-Ziels ebenfalls
            // entfernen, damit SQLite keinen stale Hot-Journal-Playback in das
            // frische Ziel versucht.
            let _ = std::fs::remove_file(&tmp_path);
            let _ = std::fs::remove_file(std::path::PathBuf::from(format!(
                "{}-journal",
                tmp_path.display()
            )));
            match sqlx::query("VACUUM INTO ?")
                .bind(tmp_path.to_string_lossy().as_ref())
                .execute(&db)
                .await
            {
                Ok(_) => match std::fs::rename(&tmp_path, &backup_path) {
                    Ok(_) => log::info!("Prae-0.4-Backup angelegt: {}", backup_path.display()),
                    Err(e) => {
                        let _ = std::fs::remove_file(&tmp_path);
                        log::error!(
                            "Prae-0.4-Backup nicht finalisierbar: {} -- Start wird fortgesetzt",
                            e
                        );
                    }
                },
                Err(e) => {
                    let _ = std::fs::remove_file(&tmp_path);
                    log::error!(
                        "Prae-0.4-Backup fehlgeschlagen ({}): {} -- Start wird fortgesetzt",
                        backup_path.display(),
                        e
                    );
                }
            }
        }
    }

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

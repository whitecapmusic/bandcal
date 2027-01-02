use crate::{
    commands::caldav::{
        log_account_change, normalize_stored_account_conn, reset_for_account_change_conn,
    },
    db::AppState,
    error::{AppError, Result},
    guards::{
        acquire_db_replace, lock_caldav_config, try_sync_guard, DbReplaceGuards,
        DB_REPLACE_LOCK_WAIT,
    },
    server_trust::{self, SmtpTarget},
};
use base64::{engine::general_purpose::STANDARD, Engine};
use tauri::State;

/// Data counts shown in the factory reset confirmation dialog.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResetCounts {
    pub members: i64,
    pub events: i64,
    pub blockers: i64,
    pub feeds: i64,
    pub icloud_events: i64,
    pub icloud_event_forwards: i64,
    pub event_send_log: i64,
}

/// Returns the count of all data records that will be deleted on factory reset.
/// Used by the confirmation dialog to show the user what will be lost.
#[tauri::command]
pub async fn get_reset_counts(state: State<'_, AppState>) -> Result<ResetCounts> {
    use sqlx::Row;
    let row = sqlx::query(
        "SELECT \
          (SELECT COUNT(*) FROM members) AS member_count, \
          (SELECT COUNT(*) FROM events) AS event_count, \
          (SELECT COUNT(*) FROM blockers) AS blocker_count, \
          (SELECT COUNT(*) FROM member_feeds) AS feed_count, \
          (SELECT COUNT(*) FROM icloud_events) AS icloud_event_count, \
          (SELECT COUNT(*) FROM icloud_event_forwards) AS icloud_forward_count, \
          (SELECT COUNT(*) FROM event_send_log) AS send_log_count",
    )
    .fetch_one(&state.db)
    .await?;

    Ok(ResetCounts {
        members: row.get("member_count"),
        events: row.get("event_count"),
        blockers: row.get("blocker_count"),
        feeds: row.get("feed_count"),
        icloud_events: row.get("icloud_event_count"),
        icloud_event_forwards: row.get("icloud_forward_count"),
        event_send_log: row.get("send_log_count"),
    })
}

/// D-16/D-20a: distinguishes "nothing was deleted yet" (the custom DB delete
/// failed -- safe to abort and return `Err` to the frontend) from "the pool
/// is already closed and deletion partially happened" (deleting
/// `app_data_dir` failed -- this must NEVER surface as `Err`; see
/// `classify_reset_result`, which forces a restart instead).
#[derive(Debug)]
pub(crate) enum FactoryResetFsError {
    CustomDbDeleteFailed {
        path: std::path::PathBuf,
        source: std::io::Error,
    },
    /// Der Ordner der eigenen Datenbank lässt sich nicht lesen; `path` ist der
    /// Ordner. Auch hier ist noch nichts gelöscht.
    CustomDbUnreachable {
        path: std::path::PathBuf,
        source: std::io::Error,
    },
    AppDataDirDeleteFailed {
        path: std::path::PathBuf,
        source: std::io::Error,
    },
}

/// Reine Hilfsfunktion (analog `is_self_copy`): `true`, wenn `db_path` NICHT
/// die Standard-Datenbank unter `data_dir` ist.
pub(crate) fn is_custom_db_path(db_path: &std::path::Path, data_dir: &std::path::Path) -> bool {
    db_path != data_dir.join("bandcal.sqlite")
}

/// D-15/D-16: performs the actual filesystem work of a factory reset,
/// separated from the Tauri command so it is testable without an
/// `AppHandle` and without a real process restart.
///
/// Order is the whole point of D-16: if `custom_db` is set, it is deleted
/// FIRST (+ best-effort `-wal`/`-shm` siblings); only if that succeeds is
/// `data_dir` removed. A failure deleting the custom DB aborts before
/// `data_dir` is touched at all -- "aborts, having deleted nothing".
///
/// Pitfall 4: `SqlitePool::close()` cannot itself fail, but does not
/// guarantee immediate handle release on Windows. A `PermissionDenied`/
/// `Other` error here is an EXPECTED outcome of a sharing violation, not a
/// bug -- deliberately no retry/sleep loop (that would mask a connection
/// that is genuinely still open).
/// WR-04: best-effort removal of `db_path`'s `-wal`/`-shm`/`-journal` siblings.
/// Only for callers that have just deleted or replaced the main file: a sibling
/// of the previous database would be applied to the new one. Used by
/// `perform_factory_reset_fs`, `close_backup_and_promote`,
/// `finish_db_path_change` and `reset_db_path`. Same
/// filename-suffix pattern as `import_database` (NOT `with_extension`: the
/// file ends in `.sqlite`, the correct sibling is `bandcal.sqlite-wal`).
/// `NotFound` is not a failure; any other error is logged only, never
/// propagated, because this must never block the caller's own (possibly
/// post-close, D-20a) flow.
pub(crate) fn remove_wal_shm_siblings(db_path: &std::path::Path) {
    for suffix in ["-wal", "-shm", "-journal"] {
        let sibling = {
            let mut p = db_path.to_path_buf();
            let file_name = p
                .file_name()
                .map(|n| format!("{}{}", n.to_string_lossy(), suffix))
                .unwrap_or_else(|| format!("bandcal.sqlite{}", suffix));
            p.set_file_name(file_name);
            p
        };
        if let Err(e) = std::fs::remove_file(&sibling) {
            if e.kind() != std::io::ErrorKind::NotFound {
                log::warn!(
                    "Nebendatei konnte nicht geloescht werden: {} ({})",
                    sibling.display(),
                    e
                );
            }
        }
    }
}

/// Vorschau für den Werksreset-Dialog (D-18).
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResetFiles {
    /// Eigene Datenbank, die gerade in Benutzung ist.
    pub custom_db_path: Option<String>,
    /// Namen der Sicherungen daneben, die das Häkchen mitlöscht.
    pub files: Vec<String>,
    /// Die eigene Datenbank liegt im App-Datenordner und verschwindet mit ihm
    /// auch ohne Häkchen.
    pub custom_db_in_data_dir: bool,
    /// Ausweichmodus (D-21): die konfigurierte, gerade unbenutzte Datenbank.
    pub fallback_db_path: Option<String>,
    /// CR-B1: Datenbank am Standardort, die gerade nicht in Benutzung ist und
    /// mit dem App-Datenordner verschwindet.
    pub previous_db_path: Option<String>,
    /// CR-B1: Namen der automatischen Sicherungen im App-Datenordner.
    pub data_dir_backups: Vec<String>,
}

/// Windows unterscheidet die Schreibweise von Dateinamen nicht.
fn fold_name(name: &str) -> String {
    if cfg!(windows) {
        name.to_lowercase()
    } else {
        name.to_string()
    }
}

/// D-18: `true` nur für Namen, die BandCal selbst neben die Datenbank
/// `db_name` legt. `pre04_name` ist der Name der Prä-0.4-Sicherung aus
/// `db.rs`. Alle drei Argumente sind durch `fold_name` gelaufen.
///
/// Diese Liste ist die Löschgrenze in einem Ordner, der auch fremde Dateien
/// enthalten kann: ganze Namen vergleichen, nie nur den Anfang.
fn is_managed_name(name: &str, db_name: &str, pre04_name: &str) -> bool {
    let timestamped = name
        .strip_prefix(db_name)
        .and_then(|rest| rest.strip_prefix(".bak-"))
        .is_some_and(is_backup_timestamp);
    // `.part` samt den Dateien, die SQLite daneben anlegt.
    let staged = [db_name, pre04_name].iter().any(|base| {
        name.strip_prefix(base)
            .and_then(|rest| rest.strip_prefix(".part"))
            .is_some_and(|rest| matches!(rest, "" | "-journal" | "-wal" | "-shm"))
    });
    timestamped || staged || name == pre04_name
}

/// D-18: die Sicherungen und Zwischendateien neben `db_path`, nach Namen
/// sortiert. Nur normale Dateien; Links und Ordner bleiben außen vor. Ein
/// nicht lesbarer Ordner ist ein Fehler, keine leere Liste.
pub(crate) fn managed_files_next_to_db(
    db_path: &std::path::Path,
) -> std::io::Result<Vec<std::path::PathBuf>> {
    // Wie in `db.rs`.
    let pre04 = db_path.with_extension("pre-0.4.bak.sqlite");
    let (Some(dir), Some(db_name), Some(pre04_name)) = (
        db_path.parent(),
        db_path.file_name().and_then(|n| n.to_str()),
        pre04.file_name().and_then(|n| n.to_str()),
    ) else {
        return Ok(Vec::new());
    };
    let (db_name, pre04_name) = (fold_name(db_name), fold_name(pre04_name));

    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        // `file_type` folgt keinem Link.
        if !entry.file_type()?.is_file() {
            continue;
        }
        let managed = entry
            .file_name()
            .to_str()
            .is_some_and(|name| is_managed_name(&fold_name(name), &db_name, &pre04_name));
        if managed {
            files.push(entry.path());
        }
    }
    files.sort();
    Ok(files)
}

/// `true`, wenn `path` dem Wortlaut nach unter `dir` liegt. Liest nichts.
fn lies_within(path: &std::path::Path, dir: &std::path::Path) -> bool {
    let fold = |c: std::path::Component| fold_name(&c.as_os_str().to_string_lossy());
    let mut parts = path.components();
    dir.components()
        .all(|d| parts.next().is_some_and(|p| fold(p) == fold(d)))
}

/// `true` für eine normale Datei. Einem Link wird nicht gefolgt: der Reset
/// entfernt nur ihn, nicht sein Ziel.
fn is_regular_file(path: &std::path::Path) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => Ok(meta.is_file()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// CR-B1: Namen der Sicherungen, die BandCal selbst in den App-Datenordner
/// legt: `bandcal.sqlite.bak-<ts>` und die Prä-0.4-Sicherung aus `db.rs`.
fn data_dir_backup_names(data_dir: &std::path::Path) -> std::io::Result<Vec<String>> {
    let mut paths: Vec<std::path::PathBuf> = collect_backup_files(data_dir)?
        .into_iter()
        .map(|(path, _, _)| path)
        .collect();
    let pre04 = data_dir
        .join("bandcal.sqlite")
        .with_extension("pre-0.4.bak.sqlite");
    if is_regular_file(&pre04)? {
        paths.push(pre04);
    }
    let mut names: Vec<String> = paths
        .iter()
        .filter_map(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    Ok(names)
}

/// Kern von `get_reset_files`, ohne `AppHandle`. Liest nur.
pub(crate) fn reset_files_preview(
    db_path: &std::path::Path,
    fallback_from: Option<&std::path::Path>,
    data_dir: &std::path::Path,
) -> Result<ResetFiles> {
    let unreadable = |e: std::io::Error| {
        AppError::Other(format!(
            "Der App-Datenordner konnte nicht gelesen werden: {}",
            e
        ))
    };

    // Im Ausweichmodus läuft BandCal auf der Standard-Datenbank. Aufgelöst
    // verglichen: eine andere Schreibweise ist keine frühere Datenbank.
    let default_db = data_dir.join("bandcal.sqlite");
    let default_in_use = fallback_from.is_some()
        || !is_custom_db_path(db_path, data_dir)
        || matches!(
            (
                std::fs::canonicalize(db_path),
                std::fs::canonicalize(&default_db)
            ),
            (Ok(used), Ok(default)) if used == default
        );
    let previous_db_path = (!default_in_use && is_regular_file(&default_db).map_err(unreadable)?)
        .then(|| default_db.to_string_lossy().into_owned());

    Ok(ResetFiles {
        previous_db_path,
        data_dir_backups: data_dir_backup_names(data_dir).map_err(unreadable)?,
        ..custom_db_preview(db_path, fallback_from, data_dir)?
    })
}

/// D-18/D-21: die Angaben zur eigenen Datenbank. Die Felder zum
/// App-Datenordner füllt `reset_files_preview`.
fn custom_db_preview(
    db_path: &std::path::Path,
    fallback_from: Option<&std::path::Path>,
    data_dir: &std::path::Path,
) -> Result<ResetFiles> {
    let text = |p: &std::path::Path| Some(p.to_string_lossy().into_owned());
    let nothing = ResetFiles {
        custom_db_path: None,
        files: Vec::new(),
        custom_db_in_data_dir: false,
        fallback_db_path: None,
        previous_db_path: None,
        data_dir_backups: Vec::new(),
    };

    // D-21: im Ausweichmodus läuft BandCal auf der Standard-Datenbank. Den
    // konfigurierten Pfad nicht anfassen, sein Laufwerk kann hängen.
    if let Some(configured) = fallback_from {
        return Ok(if lies_within(configured, data_dir) {
            ResetFiles {
                custom_db_path: text(configured),
                custom_db_in_data_dir: true,
                ..nothing
            }
        } else {
            ResetFiles {
                fallback_db_path: text(configured),
                ..nothing
            }
        });
    }
    if !is_custom_db_path(db_path, data_dir) {
        return Ok(nothing);
    }

    // Aufgelöst verglichen, damit Verknüpfungen und Kurznamen nicht täuschen.
    let in_data_dir = match (
        db_path.parent().map(std::fs::canonicalize),
        std::fs::canonicalize(data_dir),
    ) {
        (Some(Ok(parent)), Ok(dir)) => parent.starts_with(dir),
        _ => lies_within(db_path, data_dir),
    };
    if in_data_dir {
        return Ok(ResetFiles {
            custom_db_path: text(db_path),
            custom_db_in_data_dir: true,
            ..nothing
        });
    }

    let files = managed_files_next_to_db(db_path).map_err(|e| {
        AppError::Other(format!(
            "Der Ordner der Datenbank konnte nicht gelesen werden: {}",
            e
        ))
    })?;
    Ok(ResetFiles {
        custom_db_path: text(db_path),
        files: files
            .iter()
            .filter_map(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .collect(),
        ..nothing
    })
}

/// D-18: nennt vor dem Werksreset die Dateien, die das Häkchen mitlöscht. Die
/// Liste dient nur der Anzeige; `factory_reset` bildet sie selbst neu.
#[tauri::command]
pub async fn get_reset_files(
    app_handle: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<ResetFiles> {
    use tauri::Manager;

    let data_dir = app_handle
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Other(format!("Pfad konnte nicht aufgelöst werden: {}", e)))?;
    let db_path = state.db_path.clone();
    let fallback_from = state.startup_fallback_from.clone();

    // Netzlaufwerke können hängen.
    tauri::async_runtime::spawn_blocking(move || {
        reset_files_preview(&db_path, fallback_from.as_deref(), &data_dir)
    })
    .await
    .map_err(|e| AppError::Other(format!("Dateiliste konnte nicht ermittelt werden: {}", e)))?
}

/// Ergebnis eines gelungenen Werksresets.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FactoryResetReport {
    /// Was sich nicht löschen ließ; der Dialog nennt es vor dem Neustart.
    pub not_deleted: Vec<String>,
}

/// Abschluss eines gelungenen Werksresets: alte Logs neben der EXE (D-19, nach
/// Möglichkeit) und das Ergebnis für die Oberfläche. Der App-Datenordner ist
/// hier schon weg, `exe_dir` kann also nicht mehr der heutige Log-Ordner sein.
pub(crate) fn finish_factory_reset(
    not_deleted: Vec<String>,
    exe_dir: Option<&std::path::Path>,
) -> FactoryResetReport {
    if let Some(exe_dir) = exe_dir {
        crate::logging::remove_legacy_logs(exe_dir);
    }
    FactoryResetReport { not_deleted }
}

/// `true` nur, wenn nachweislich nichts mehr unter `path` liegt: der Elternordner
/// ist lesbar und `path` fehlt darin. `NotFound` allein genügt nicht, denn ein
/// weggefallenes Laufwerk oder eine unerreichbare Freigabe melden dasselbe.
fn confirmed_gone(path: &std::path::Path) -> bool {
    path.parent()
        .is_some_and(|folder| std::fs::read_dir(folder).is_ok())
        && matches!(
            std::fs::symlink_metadata(path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound
        )
}

pub(crate) fn perform_factory_reset_fs(
    data_dir: &std::path::Path,
    custom_db: Option<&std::path::Path>,
) -> std::result::Result<Vec<String>, FactoryResetFsError> {
    let mut not_deleted = Vec::new();

    if let Some(custom_db) = custom_db {
        match std::fs::remove_file(custom_db) {
            Ok(()) => {}
            // Already gone -- not a failure (D-16).
            Err(_) if confirmed_gone(custom_db) => {}
            Err(source) => {
                let folder = custom_db.parent().unwrap_or(custom_db);
                return Err(match std::fs::read_dir(folder) {
                    Err(source) => FactoryResetFsError::CustomDbUnreachable {
                        path: folder.to_path_buf(),
                        source,
                    },
                    Ok(_) => FactoryResetFsError::CustomDbDeleteFailed {
                        path: custom_db.to_path_buf(),
                        source,
                    },
                });
            }
        }

        // Best-effort WAL/SHM siblings -- failures here are logged only,
        // never propagated.
        remove_wal_shm_siblings(custom_db);
        // Was davon liegen blieb, enthält Daten der Datenbank.
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut sibling = custom_db.as_os_str().to_owned();
            sibling.push(suffix);
            let sibling = std::path::PathBuf::from(sibling);
            // Ist der Ordner weg, meldet ihn die Liste unten.
            if matches!(
                std::fs::symlink_metadata(&sibling),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound
            ) {
                continue;
            }
            not_deleted.push(sibling.display().to_string());
        }

        // D-18: die Liste entsteht hier neu, nie aus der Oberfläche.
        match managed_files_next_to_db(custom_db) {
            Ok(files) => {
                for file in files {
                    match std::fs::remove_file(&file) {
                        Ok(()) => {}
                        Err(_) if confirmed_gone(&file) => {}
                        Err(e) => {
                            log::warn!(
                                "Sicherung konnte nicht geloescht werden: {} ({})",
                                file.display(),
                                e
                            );
                            not_deleted.push(file.display().to_string());
                        }
                    }
                }
            }
            // Ohne Liste lässt sich nicht sagen, ob nichts liegen blieb.
            Err(e) => {
                let folder = custom_db.parent().unwrap_or(custom_db);
                log::warn!(
                    "Sicherungen konnten nicht ermittelt werden: {} ({})",
                    folder.display(),
                    e
                );
                not_deleted.push(format!(
                    "Sicherungen und Nebendateien im Ordner {} (Ordner ließ sich nicht lesen)",
                    folder.display()
                ));
            }
        }
    }

    // Kein `exists()` davor: es meldet auch bei Zugriffsfehlern `false`.
    match std::fs::remove_dir_all(data_dir) {
        Ok(()) => {}
        Err(_) if confirmed_gone(data_dir) => {}
        Err(source) => {
            // Die Reste dürfen mit dem Fehler nicht verloren gehen.
            let source = if not_deleted.is_empty() {
                source
            } else {
                std::io::Error::new(
                    source.kind(),
                    format!(
                        "{}. Auch nicht gelöscht: {}",
                        source,
                        not_deleted.join(", ")
                    ),
                )
            };
            return Err(FactoryResetFsError::AppDataDirDeleteFailed {
                path: data_dir.to_path_buf(),
                source,
            });
        }
    }

    Ok(not_deleted)
}

/// D-20a: pure classification of `perform_factory_reset_fs`'s result --
/// extracted so the restart-forcing branch is unit-testable without a real
/// `app_handle.restart()` (return type `!`, ends the process).
#[derive(Debug)]
pub(crate) enum ResetOutcome {
    Done,
    AbortNothingDeleted { message: String },
    MustRestart { message: String },
}

pub(crate) fn classify_reset_result(
    res: std::result::Result<(), FactoryResetFsError>,
) -> ResetOutcome {
    match res {
        Ok(()) => ResetOutcome::Done,
        Err(FactoryResetFsError::CustomDbDeleteFailed { path, source }) => {
            log::warn!(
                "Factory-Reset: Custom-DB-Loeschung fehlgeschlagen: {} ({})",
                path.display(),
                source
            );
            ResetOutcome::AbortNothingDeleted {
                message: format!(
                    "Zurücksetzen abgebrochen: Die Datenbank unter „{}\" konnte nicht gelöscht werden. Es wurden keine Daten gelöscht.",
                    path.display()
                ),
            }
        }
        Err(FactoryResetFsError::CustomDbUnreachable { path, source }) => {
            log::warn!(
                "Factory-Reset: Ordner der Custom-DB nicht erreichbar: {} ({})",
                path.display(),
                source
            );
            // Der Pool ist schon zu: beide Auswege gehen erst nach dem Neustart.
            ResetOutcome::AbortNothingDeleted {
                message: format!(
                    "Zurücksetzen abgebrochen: Der Ordner der Datenbank unter „{}“ ist nicht erreichbar. Es wurden keine Daten gelöscht. Verbinde das Laufwerk und starte BandCal neu, oder setze nach dem Neustart ohne Häkchen zurück. Fehlt das Laufwerk dann noch, wähle beim Start „Mit Standard-Datenbank arbeiten“.",
                    path.display()
                ),
            }
        }
        Err(FactoryResetFsError::AppDataDirDeleteFailed { path, source }) => {
            ResetOutcome::MustRestart {
                message: format!(
                    "Der App-Datenordner ({}) konnte nach dem Schließen des Datenbank-Pools nicht gelöscht werden: {}",
                    path.display(),
                    source
                ),
            }
        }
    }
}

/// CR-01/D-16/D-20a: structured error the frontend uses to decide whether it
/// may leave the reset dialog usable or MUST force a restart. Replaces the
/// previous approach of matching a substring of the German error text.
///
/// `pool_closed == true` means `state.db.close()` has already run -- the app
/// must not keep running, the frontend has to force a restart. `false` means
/// a clean abort BEFORE the pool was closed -- nothing happened, the dialog
/// stays usable and no restart is required.
#[derive(Debug, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FactoryResetError {
    pub message: String,
    pub pool_closed: bool,
}

impl FactoryResetError {
    pub(crate) fn pool_alive(message: impl Into<String>) -> Self {
        FactoryResetError {
            message: message.into(),
            pool_closed: false,
        }
    }

    pub(crate) fn pool_closed(message: impl Into<String>) -> Self {
        FactoryResetError {
            message: message.into(),
            pool_closed: true,
        }
    }
}

/// D-06: die Ablehnung (Sync oder Versand läuft) passiert, bevor irgendetwas
/// geändert ist -- sie muss daher `pool_closed: false` tragen, sonst erzwingt
/// das Frontend einen Neustart.
async fn factory_reset_guards(
    state: &AppState,
    wait: std::time::Duration,
) -> std::result::Result<DbReplaceGuards, FactoryResetError> {
    acquire_db_replace(state, wait)
        .await
        .map_err(|e| FactoryResetError::pool_alive(e.to_string()))
}

/// Performs a full factory reset: closes the DB pool, deletes the custom DB
/// and its backups (if `delete_custom_db` is set and applicable) and the entire
/// app data directory, and returns what could not be deleted -- the restart
/// itself lives in the
/// separate `restart_app` command (D-17), so the frontend can only clear
/// `localStorage` after a genuinely successful backend call (PERS-11/AUD-067).
///
/// CR-01: rather than have the frontend infer from a substring whether the
/// pool is still alive, every `Err` carries `FactoryResetError.pool_closed`.
/// `pool_closed: true` forces the frontend into a non-closable fatal state
/// with a restart button (Task 2 of this plan); `pool_closed: false` is a
/// consequence-free abort -- the dialog stays usable, no restart is forced.
#[tauri::command]
pub async fn factory_reset(
    app_handle: tauri::AppHandle,
    state: State<'_, AppState>,
    delete_custom_db: bool,
) -> std::result::Result<FactoryResetReport, FactoryResetError> {
    log::warn!(
        "Factory-Reset durchgefuehrt! (Custom-DB loeschen: {})",
        delete_custom_db
    );

    use tauri::Manager;

    // Runs BEFORE state.db.close() -- the pool is still alive if this fails.
    let data_dir = app_handle.path().app_data_dir().map_err(|e| {
        FactoryResetError::pool_alive(format!("Pfad konnte nicht aufgelöst werden: {}", e))
    })?;

    // D-15: without the checkbox, the custom DB stays untouched even if one
    // is configured -- both conditions must hold.
    let custom_db = if delete_custom_db && is_custom_db_path(&state.db_path, &data_dir) {
        Some(state.db_path.clone())
    } else {
        None
    };

    // D-01/D-03: nicht gegen einen laufenden Sync oder Versand zurücksetzen.
    let guards = factory_reset_guards(&state, DB_REPLACE_LOCK_WAIT).await?;

    // Close the SQLite pool FIRST -- releases WAL file locks on Windows.
    // Everything from here on runs with a dead pool (D-18).
    state.db.close().await;

    // D-05: der Command kehrt mit Ok zurück, den Neustart löst erst das
    // Frontend über `restart_app` aus. Bis dahin darf nichts gegen den toten
    // Pool starten, deshalb bleiben die Sperren bis zum Prozessende belegt.
    // Nur hier, nie in einem Helfer: Tests würden sonst dauerhaft blockieren.
    std::mem::forget(guards);

    let mut not_deleted = Vec::new();
    let result =
        perform_factory_reset_fs(&data_dir, custom_db.as_deref()).map(|left| not_deleted = left);
    match classify_reset_result(result) {
        ResetOutcome::Done => {
            let exe_dir = std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(std::path::Path::to_path_buf));
            Ok(finish_factory_reset(not_deleted, exe_dir.as_deref()))
        }
        ResetOutcome::AbortNothingDeleted { message } => {
            Err(FactoryResetError::pool_closed(message))
        }
        ResetOutcome::MustRestart { message } => {
            log::error!(
                "Factory-Reset: app_data_dir-Loeschung fehlgeschlagen nach close(): {}",
                message
            );
            crate::native_dialog::show_variant_d(&message, &crate::native_dialog::log_file_path());
            // Not-Neustart -- return type `!` coerces to the command's `Result`.
            app_handle.restart();
        }
    }
}

/// D-17: der Neustart wandert aus `factory_reset` heraus, damit das Frontend
/// `localStorage` erst nach einem erfolgreichen Backend-Call leeren kann
/// (PERS-11/AUD-067).
#[tauri::command]
pub async fn restart_app(app_handle: tauri::AppHandle) -> Result<()> {
    app_handle.restart()
}

/// Mirrors the `settings` table schema exactly.
/// All columns are present; nullable columns use `Option<String>`.
#[derive(Debug, serde::Serialize, serde::Deserialize, sqlx::FromRow)]
pub struct Settings {
    pub id: i64,
    pub theme: String,
    pub timezone: String,
    pub organizer_name: String,
    pub organizer_email: String,
    pub smtp_host: String,
    pub smtp_port: i64,
    pub smtp_user: String,
    pub smtp_password: String,
    pub smtp_encryption: String,
    pub smtp_last_test_at: Option<String>,
    pub smtp_last_test_ok: i64,
    pub sidebar_collapsed: i64,
    pub band_name: String,
    // CalDAV / iCloud fields (added in migration 20260224000005)
    pub caldav_url: String,
    pub caldav_username: String,
    pub caldav_password: String,
    pub caldav_calendar_path: String,
    pub caldav_calendar_name: String,
    pub caldav_server_url: String,
    pub caldav_principal_path: String,
    pub caldav_last_test_at: Option<String>,
    pub caldav_last_test_ok: i64,
    pub caldav_connected: i64,
    pub caldav_blocker_calendar_path: String,
    pub caldav_blocker_calendar_name: String,
    pub band_logo: String,
    pub enabled_event_types: String,
    pub auto_send_mail_on_sync: i64,
}

/// Renderer-facing settings DTO (M-15).
///
/// Mirrors `Settings` but NEVER carries the plaintext SMTP / CalDAV passwords to
/// the frontend. Instead it exposes `smtp_password_state` / `caldav_password_state`
/// so the UI can show whether a password is stored without ever holding the
/// secret. The actual value is fetched on demand via `reveal_password` (eye-click).
/// D-10: a raw ciphertext that cannot be decrypted on this machine (e.g. a
/// shared NAS database written by a different Windows user) is a THIRD state,
/// not a boolean -- `unset`/`set` alone cannot distinguish "no password" from
/// "a password exists but isn't readable here", and conflating the two would
/// let the UI silently gate a save/test action that is bound to fail.
/// Field names stay snake_case (no rename) to match the existing TS `Settings`.
#[derive(Debug, serde::Serialize)]
pub struct SettingsPublic {
    pub id: i64,
    pub theme: String,
    pub timezone: String,
    pub organizer_name: String,
    pub organizer_email: String,
    pub smtp_host: String,
    pub smtp_port: i64,
    pub smtp_user: String,
    pub smtp_password_state: crate::crypto::PasswordState,
    pub smtp_encryption: String,
    pub smtp_last_test_at: Option<String>,
    pub smtp_last_test_ok: i64,
    pub sidebar_collapsed: i64,
    pub band_name: String,
    pub caldav_url: String,
    pub caldav_username: String,
    pub caldav_password_state: crate::crypto::PasswordState,
    pub caldav_calendar_path: String,
    pub caldav_calendar_name: String,
    pub caldav_server_url: String,
    pub caldav_principal_path: String,
    pub caldav_last_test_at: Option<String>,
    pub caldav_last_test_ok: i64,
    pub caldav_connected: i64,
    pub caldav_blocker_calendar_path: String,
    pub caldav_blocker_calendar_name: String,
    pub band_logo: String,
    pub enabled_event_types: String,
    pub auto_send_mail_on_sync: i64,
    /// D-25: ob der Kalenderserver auf diesem Rechner bestätigt ist.
    pub caldav_server: crate::server_trust::CaldavServerStatus,
    /// D-25: dasselbe für den Mailserver.
    pub smtp_server: crate::server_trust::SmtpServerStatus,
}

impl From<Settings> for SettingsPublic {
    fn from(s: Settings) -> Self {
        let caldav_server = crate::server_trust::caldav_status(&s);
        let smtp_server = crate::server_trust::smtp_status(&s);
        SettingsPublic {
            caldav_server,
            smtp_server,
            smtp_password_state: crate::crypto::password_state(&s.smtp_password),
            caldav_password_state: crate::crypto::password_state(&s.caldav_password),
            id: s.id,
            theme: s.theme,
            timezone: s.timezone,
            organizer_name: s.organizer_name,
            organizer_email: s.organizer_email,
            smtp_host: s.smtp_host,
            smtp_port: s.smtp_port,
            smtp_user: s.smtp_user,
            smtp_encryption: s.smtp_encryption,
            smtp_last_test_at: s.smtp_last_test_at,
            smtp_last_test_ok: s.smtp_last_test_ok,
            sidebar_collapsed: s.sidebar_collapsed,
            band_name: s.band_name,
            caldav_url: s.caldav_url,
            caldav_username: s.caldav_username,
            caldav_calendar_path: s.caldav_calendar_path,
            caldav_calendar_name: s.caldav_calendar_name,
            caldav_server_url: s.caldav_server_url,
            caldav_principal_path: s.caldav_principal_path,
            caldav_last_test_at: s.caldav_last_test_at,
            caldav_last_test_ok: s.caldav_last_test_ok,
            caldav_connected: s.caldav_connected,
            caldav_blocker_calendar_path: s.caldav_blocker_calendar_path,
            caldav_blocker_calendar_name: s.caldav_blocker_calendar_name,
            band_logo: s.band_logo,
            enabled_event_types: s.enabled_event_types,
            auto_send_mail_on_sync: s.auto_send_mail_on_sync,
        }
    }
}

/// Internal helper: fetch settings without needing a Tauri State wrapper.
/// Used by `send_test_email` and `mail` commands to read SMTP credentials before sending.
pub async fn get_settings_inner(db: &sqlx::SqlitePool) -> Result<Settings> {
    let settings = sqlx::query_as::<_, Settings>(
        "SELECT id, theme, timezone, organizer_name, organizer_email, \
         smtp_host, smtp_port, smtp_user, smtp_password, smtp_encryption, \
         smtp_last_test_at, smtp_last_test_ok, sidebar_collapsed, band_name, \
         caldav_url, caldav_username, caldav_password, caldav_calendar_path, \
         caldav_calendar_name, caldav_server_url, caldav_principal_path, \
         caldav_last_test_at, caldav_last_test_ok, caldav_connected, \
         caldav_blocker_calendar_path, caldav_blocker_calendar_name, \
         band_logo, enabled_event_types, auto_send_mail_on_sync \
         FROM settings WHERE id = 1",
    )
    .fetch_one(db)
    .await?;

    Ok(settings)
}

/// Fetch the singleton settings row (id = 1) for the renderer.
///
/// M-15: returns a sanitized `SettingsPublic` — the plaintext SMTP / CalDAV
/// passwords are replaced by `*_password_set` booleans and never cross IPC here.
/// Use `reveal_password` to obtain a single secret on explicit user request. The
/// row is guaranteed to exist (migration seeds `INSERT OR IGNORE … VALUES (1)`).
#[tauri::command]
pub async fn get_settings(state: State<'_, AppState>) -> Result<SettingsPublic> {
    Ok(get_settings_inner(&state.db).await?.into())
}

/// Reveal a single stored secret on demand (M-15 eye-click).
///
/// Kept separate from `get_settings` so the plaintext only crosses IPC when the
/// user explicitly asks to see it, rather than on every settings load.
#[tauri::command]
pub async fn reveal_password(state: State<'_, AppState>, field: String) -> Result<String> {
    reveal_password_inner(&state.db, &field).await
}

/// `_inner` variant (project convention, see `update_setting_inner`) so the
/// CRED-03 access-logging line is exercised by a unit test without a Tauri
/// `State`. Logs the field name (never the value) BEFORE the lookup, so an
/// access that subsequently fails is still recorded.
pub(crate) async fn reveal_password_inner(db: &sqlx::SqlitePool, field: &str) -> Result<String> {
    log::info!("Passwort-Zugriff angefordert: {}", field);
    let settings = get_settings_inner(db).await?;
    select_password_field(&settings, field)
}

/// Allow-list mapping from a password field name to its stored secret (D-12).
/// Pure so the allow-list can be unit-tested without a Tauri `State`.
/// CRED-01/D-10: the raw column is a DPAPI ciphertext (`enc:v1:<base64>`) --
/// decrypt on the way out, and NEVER overwrite/clear a value that fails to
/// decrypt (it may belong to a different Windows user/machine, e.g. a shared
/// NAS database).
fn select_password_field(settings: &Settings, field: &str) -> Result<String> {
    match field {
        "smtp_password" => crate::crypto::decrypt_secret(&settings.smtp_password).map_err(|_| {
            AppError::Other(
                "Das gespeicherte Passwort ist auf diesem Rechner nicht lesbar — es wurde von einem anderen Windows-Benutzer oder auf einem anderen Rechner hinterlegt.".to_string(),
            )
        }),
        "caldav_password" => {
            crate::crypto::decrypt_secret(&settings.caldav_password).map_err(|_| {
                AppError::Other(
                    "Das gespeicherte Passwort ist auf diesem Rechner nicht lesbar — es wurde von einem anderen Windows-Benutzer oder auf einem anderen Rechner hinterlegt.".to_string(),
                )
            })
        }
        other => Err(AppError::Other(format!(
            "Unbekanntes Passwort-Feld: '{}'",
            other
        ))),
    }
}

/// Check whether a string looks like a valid email address.
///
/// Minimal validation: requires exactly one `@`, non-empty local and domain
/// parts, at least one `.` in the domain, and a TLD of at least 2 characters.
/// Rejects strings containing whitespace or control characters before structural validation.
pub(crate) fn is_valid_email(email: &str) -> bool {
    if email.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let parts: Vec<&str> = email.splitn(2, '@').collect();
    if parts.len() != 2 {
        return false;
    }
    let (local, domain) = (parts[0], parts[1]);
    if local.is_empty() || domain.is_empty() {
        return false;
    }
    if !domain.contains('.') {
        return false;
    }
    let domain_parts: Vec<&str> = domain.rsplitn(2, '.').collect();
    domain_parts.len() == 2 && domain_parts[0].len() >= 2
}

/// Update a single setting by key name.
///
/// Only known, safe column names are accepted. Unknown keys return an error
/// rather than allowing arbitrary SQL injection through the key parameter.
/// Numeric fields (smtp_port, sidebar_collapsed, smtp_last_test_ok) parse
/// the string value to the correct integer type.
/// Validated fields (theme, organizer_email, smtp_host, smtp_encryption)
/// are checked before persisting and return German error messages on failure.
#[tauri::command]
pub async fn update_setting(state: State<'_, AppState>, key: String, value: String) -> Result<i64> {
    update_setting_guarded(&state, &key, value).await
}

/// D-02: CalDAV-Einstellungen lassen sich nicht ändern, während ein Sync sie
/// benutzt. Alle anderen Schlüssel bleiben jederzeit speicherbar (D-15).
pub(crate) async fn update_setting_guarded(
    state: &AppState,
    key: &str,
    value: String,
) -> Result<i64> {
    let caldav = key.starts_with("caldav_");
    // Erst auf andere Speichervorgänge warten, dann den Sync prüfen. Zwei
    // getrennte Bindungen: so fällt der Sync-Guard vor der CalDAV-Sperre, und
    // der nächste Wartende sieht keinen vermeintlichen Sync.
    let _config = if caldav {
        Some(lock_caldav_config().await)
    } else {
        None
    };
    let _sync = if caldav {
        Some(try_sync_guard(state)?)
    } else {
        None
    };
    update_setting_inner(&state.db, key, value).await
}

/// D-12/D-36: schreibt einen Schlüssel, der das CalDAV-Konto kennzeichnet.
/// Ändert sich sein Wert bei bestehender Verbindung, wird diese in derselben
/// Transaktion zurückgesetzt, sonst liefe der nächste Sync mit den Adressen und
/// dem Push-Log des alten Kontos. `key` muss aus den Identitäts-Armen von
/// [`update_setting_inner`] stammen; Prüfungen wie HTTPS laufen davor. Liefert,
/// wie viele Termin-Kopien dabei im alten Konto bleiben (D-33), sonst 0.
async fn write_caldav_identity(db: &sqlx::SqlitePool, key: &str, value: String) -> Result<i64> {
    let mut tx = db.begin().await?;
    // Der erste Zugriff schreibt, damit die Transaktion nicht zwischen Lesen und
    // Schreiben an einem anderen Schreiber scheitert.
    sqlx::query("UPDATE settings SET id = id WHERE id = 1")
        .execute(&mut *tx)
        .await?;
    // AssertSqlSafe: `key` ist auf die Literale der Identitäts-Arme beschränkt.
    let (current, principal, connected): (String, String, i64) =
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {}, caldav_principal_path, caldav_connected FROM settings WHERE id = 1",
            key
        )))
        .fetch_one(&mut *tx)
        .await?;
    normalize_stored_account_conn(&mut tx, &principal).await?;

    let changed = current != value;
    let connected = connected == 1 || !principal.is_empty();
    let discarded = if changed && connected {
        Some(reset_for_account_change_conn(&mut tx).await?)
    } else {
        None
    };

    // AssertSqlSafe: wie oben; der Wert wird gebunden.
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE settings SET {} = ? WHERE id = 1",
        key
    )))
    .bind(&value)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let remaining_event_copies = discarded.map_or(0, |left| left.remaining_event_copies);
    if let Some(leftovers) = discarded {
        log_account_change(leftovers);
    }
    Ok(remaining_event_copies)
}

/// `_inner` variant (project convention, see `get_settings_inner`,
/// `sync_caldav_inner`, `full_sync_inner`) so the write path is testable
/// without a Tauri `State`.
pub(crate) async fn update_setting_inner(
    db: &sqlx::SqlitePool,
    key: &str,
    value: String,
) -> Result<i64> {
    log::info!("Einstellung geaendert: {}", key);

    match key {
        // D-12: Adressen und Kalendername setzen nur Verbinden und Auswählen,
        // sonst ließen sich Zugangsdaten an deren Prüfungen vorbei umleiten.
        "caldav_server_url"
        | "caldav_calendar_path"
        | "caldav_principal_path"
        | "caldav_calendar_name" => {
            return Err(AppError::Other(
                "Diese Einstellung wird beim Verbinden mit dem Kalender gesetzt und lässt sich \
                 nicht direkt ändern."
                    .to_string(),
            ));
        }
        // CRED-01/D-12: password fields MUST NOT go through the generic
        // unvalidated-text arm below -- every save on this key must write a
        // DPAPI ciphertext, never plaintext (RESEARCH.md Pitfall 6). D-11a:
        // an empty value is passed straight through -- encrypt_secret("")
        // returns "" unchanged, no caller-side special case needed.
        "smtp_password" | "caldav_password" => {
            let ciphertext = crate::crypto::encrypt_secret(&value).map_err(|e| {
                AppError::Other(format!("Passwort konnte nicht verschlüsselt werden: {}", e))
            })?;
            // AssertSqlSafe: `key` ist hier auf die Literale dieses match-Arms beschraenkt (unbekannte Keys landen im Fehler-Arm); der Wert wird gebunden.
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE settings SET {} = ? WHERE id = 1",
                key
            )))
            .bind(&ciphertext)
            .execute(db)
            .await?;
        }
        // Validated text fields — checked before persisting
        "theme" => {
            if value != "light" && value != "dark" {
                return Err(AppError::Other(format!(
                    "Ungültiger Theme-Wert: '{}'. Erlaubt: light, dark",
                    value
                )));
            }
            sqlx::query("UPDATE settings SET theme = ? WHERE id = 1")
                .bind(&value)
                .execute(db)
                .await?;
        }

        "organizer_email" => {
            if !value.is_empty() && !is_valid_email(&value) {
                return Err(AppError::Other(
                    "Ungültige E-Mail-Adresse -- bitte prüfe das Format".to_string(),
                ));
            }
            sqlx::query("UPDATE settings SET organizer_email = ? WHERE id = 1")
                .bind(&value)
                .execute(db)
                .await?;
        }

        "smtp_host" => {
            validate_smtp_host(&value)?;
            sqlx::query("UPDATE settings SET smtp_host = ? WHERE id = 1")
                .bind(&value)
                .execute(db)
                .await?;
        }

        "smtp_encryption" => {
            validate_smtp_encryption(&value)?;
            sqlx::query("UPDATE settings SET smtp_encryption = ? WHERE id = 1")
                .bind(&value)
                .execute(db)
                .await?;
        }

        // H-5: caldav_url receives Basic-Auth credentials during discovery, so it
        // must be HTTPS. Reject a non-HTTPS value at save time (defense-in-depth;
        // discover() also guards before the first credentialed request). Empty is
        // allowed so the field can be cleared.
        "caldav_url" => {
            if !value.is_empty() && !value.starts_with("https://") {
                return Err(AppError::Other(format!(
                    "Unsichere CalDAV-URL (nur HTTPS erlaubt): {}",
                    value
                )));
            }
            return write_caldav_identity(db, key, value).await;
        }

        // Der Benutzername kennzeichnet wie `caldav_url` das Konto.
        "caldav_username" => {
            return write_caldav_identity(db, key, value).await;
        }

        // Unvalidated text fields — value is stored as-is. The two SMTP/
        // CalDAV secret columns are handled in their own encrypting arm
        // above (CRED-01/D-12) and must NOT appear in this list.
        "timezone"
        | "organizer_name"
        | "band_name"
        | "band_logo"
        | "smtp_user"
        | "enabled_event_types" => {
            // AssertSqlSafe: `key` ist hier auf die Literale dieses match-Arms beschraenkt (unbekannte Keys landen im Fehler-Arm); der Wert wird gebunden.
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE settings SET {} = ? WHERE id = 1",
                key
            )))
            .bind(&value)
            .execute(db)
            .await?;
        }

        // Integer fields — parse and validate before storing
        "smtp_port" => {
            let port = parse_smtp_port(&value)?;
            sqlx::query("UPDATE settings SET smtp_port = ? WHERE id = 1")
                .bind(port)
                .execute(db)
                .await?;
        }

        "sidebar_collapsed" => {
            let collapsed: i64 = value.parse().map_err(|_| {
                AppError::Other(format!("Invalid sidebar_collapsed value: '{}'", value))
            })?;
            if collapsed != 0 && collapsed != 1 {
                return Err(AppError::Other(
                    "sidebar_collapsed must be 0 or 1".to_string(),
                ));
            }
            sqlx::query("UPDATE settings SET sidebar_collapsed = ? WHERE id = 1")
                .bind(collapsed)
                .execute(db)
                .await?;
        }

        "smtp_last_test_ok" => {
            let ok: i64 = value.parse().map_err(|_| {
                AppError::Other(format!("Invalid smtp_last_test_ok value: '{}'", value))
            })?;
            if ok != 0 && ok != 1 {
                return Err(AppError::Other(
                    "smtp_last_test_ok must be 0 or 1".to_string(),
                ));
            }
            sqlx::query("UPDATE settings SET smtp_last_test_ok = ? WHERE id = 1")
                .bind(ok)
                .execute(db)
                .await?;
        }

        "smtp_last_test_at" | "caldav_last_test_at" => {
            // Value is an ISO 8601 datetime string or empty string (to clear)
            let stored_value: Option<&str> = if value.is_empty() { None } else { Some(&value) };
            // AssertSqlSafe: `key` ist hier auf die Literale dieses match-Arms beschraenkt (unbekannte Keys landen im Fehler-Arm); der Wert wird gebunden.
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE settings SET {} = ? WHERE id = 1",
                key
            )))
            .bind(stored_value)
            .execute(db)
            .await?;
        }

        "caldav_last_test_ok" | "caldav_connected" | "auto_send_mail_on_sync" => {
            let val: i64 = value
                .parse()
                .map_err(|_| AppError::Other(format!("Invalid {} value: '{}'", key, value)))?;
            if val != 0 && val != 1 {
                return Err(AppError::Other(format!("{} must be 0 or 1", key)));
            }
            // AssertSqlSafe: `key` ist hier auf die Literale dieses match-Arms beschraenkt (unbekannte Keys landen im Fehler-Arm); der Wert wird gebunden.
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE settings SET {} = ? WHERE id = 1",
                key
            )))
            .bind(val)
            .execute(db)
            .await?;
        }

        unknown => {
            return Err(AppError::Other(format!(
                "Unknown settings key: '{}'. Valid keys: theme, timezone, organizer_name, \
                 organizer_email, band_name, smtp_host, smtp_port, smtp_user, smtp_password, \
                 smtp_encryption, smtp_last_test_at, smtp_last_test_ok, sidebar_collapsed, \
                 caldav_url, caldav_username, caldav_password, caldav_calendar_path, \
                 caldav_calendar_name, caldav_server_url, caldav_principal_path, \
                 caldav_last_test_at, caldav_last_test_ok, caldav_connected, \
                 enabled_event_types, auto_send_mail_on_sync",
                unknown
            )));
        }
    }

    Ok(0)
}

// ----- SMTP-Server (SEC-13 / D-25) -----

/// Prüfen, Schreiben und Bestätigen am Stück, damit schnelle Feldwechsel sich
/// nicht überholen.
static SMTP_SERVER_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const SMTP_HOST_NOT_BARE_MSG: &str = "Ungültiger SMTP-Host: Bitte nur den Servernamen oder \
     die IP-Adresse eintragen, ohne Port, Benutzernamen oder Pfad.";
const SMTP_CHANGED_MSG: &str = "Die Server-Einstellungen haben sich gerade geändert. \
     Bitte prüfe die Anzeige noch einmal.";

fn validate_smtp_host(value: &str) -> Result<()> {
    if value.contains(char::is_whitespace) {
        return Err(AppError::Other(
            "Ungültiger SMTP-Host -- darf keine Leerzeichen enthalten".to_string(),
        ));
    }
    Ok(())
}

fn validate_smtp_encryption(value: &str) -> Result<()> {
    if value != "SSL" && value != "STARTTLS" && value != "NONE" {
        return Err(AppError::Other(format!(
            "Ungültiger Verschlüsselungs-Typ: '{}'. Erlaubt: SSL, STARTTLS, NONE",
            value
        )));
    }
    Ok(())
}

/// Die Meldung nennt den Wert: Ein falscher Port verhindert auch das Speichern
/// des Hosts.
fn parse_smtp_port(value: &str) -> Result<i64> {
    let port: i64 = value.parse().map_err(|_| {
        AppError::Other(format!(
            "Ungültiger SMTP-Port: '{}' ist keine gültige Zahl",
            value
        ))
    })?;
    if !(1..=65535).contains(&port) {
        return Err(AppError::Other(format!(
            "Ungültiger SMTP-Port: '{}' muss zwischen 1 und 65535 liegen",
            value
        )));
    }
    Ok(port)
}

/// Speichert Host, Port und Verschlüsselung gemeinsam und bestätigt das Ziel,
/// wenn der Nutzer den Server gewählt hat oder der Host schon bestätigt ist.
/// NONE bestätigt nur [`confirm_smtp_server_inner`].
pub(crate) async fn save_smtp_server_inner(
    db: &sqlx::SqlitePool,
    host: &str,
    port: &str,
    encryption: &str,
    changed: &str,
) -> Result<()> {
    let _server = SMTP_SERVER_LOCK.lock().await;

    if !matches!(changed, "host" | "preset" | "port" | "encryption") {
        return Err(AppError::Other(format!(
            "Unbekannte Änderung am SMTP-Server: '{}'",
            changed
        )));
    }
    let port = parse_smtp_port(port)?;
    validate_smtp_encryption(encryption)?;
    validate_smtp_host(host)?;
    let target = if host.is_empty() {
        None
    } else {
        Some(
            SmtpTarget::new(host, port, encryption)
                .ok_or_else(|| AppError::Other(SMTP_HOST_NOT_BARE_MSG.to_string()))?,
        )
    };

    let before: String = sqlx::query_scalar("SELECT smtp_host FROM settings WHERE id = 1")
        .fetch_one(db)
        .await?;
    sqlx::query(
        "UPDATE settings SET smtp_host = ?, smtp_port = ?, smtp_encryption = ? WHERE id = 1",
    )
    .bind(host)
    .bind(port)
    .bind(encryption)
    .execute(db)
    .await?;
    log::info!("SMTP-Server gespeichert");

    let Some(target) = target else {
        server_trust::clear_smtp();
        return Ok(());
    };
    // Ein unveränderter Host ist keine Wahl, etwa beim Verlassen des Feldes.
    let chosen = changed == "preset"
        || (changed == "host"
            && server_trust::smtp_host(&before).as_deref() != Some(target.host()));
    let known = server_trust::confirmed_smtp_host().as_deref() == Some(target.host());
    if encryption != "NONE" && (chosen || known) {
        server_trust::confirm_smtp(target);
    }
    Ok(())
}

/// Bestätigt das angezeigte Ziel, wenn die Datenbank noch dasselbe nennt.
pub(crate) async fn confirm_smtp_server_inner(
    db: &sqlx::SqlitePool,
    host: &str,
    port: i64,
    encryption: &str,
) -> Result<()> {
    let _server = SMTP_SERVER_LOCK.lock().await;
    let (db_host, db_port, db_encryption): (String, i64, String) =
        sqlx::query_as("SELECT smtp_host, smtp_port, smtp_encryption FROM settings WHERE id = 1")
            .fetch_one(db)
            .await?;
    let stored = SmtpTarget::new(&db_host, db_port, &db_encryption);
    match (stored, SmtpTarget::new(host, port, encryption)) {
        (Some(stored), Some(shown)) if stored == shown => {
            server_trust::confirm_smtp(shown);
            Ok(())
        }
        _ => Err(AppError::Other(SMTP_CHANGED_MSG.to_string())),
    }
}

/// `changed`: `host`, `preset`, `port` oder `encryption`, je nachdem, was der
/// Nutzer gerade geändert hat.
#[tauri::command]
pub async fn save_smtp_server(
    state: State<'_, AppState>,
    host: String,
    port: String,
    encryption: String,
    changed: String,
) -> Result<()> {
    save_smtp_server_inner(&state.db, &host, &port, &encryption, &changed).await
}

/// Bestätigt den in den Einstellungen angezeigten Mailserver.
#[tauri::command]
pub async fn confirm_smtp_server(
    state: State<'_, AppState>,
    host: String,
    port: i64,
    encryption: String,
) -> Result<()> {
    confirm_smtp_server_inner(&state.db, &host, port, &encryption).await
}

/// CRED-01/D-12/D-10: decide empty/unreadable/ok for the stored (possibly
/// ciphertext) SMTP password. NEVER silently sends an empty password -- and
/// never writes back to the column. Used by `mail.rs::build_mailer`, the single
/// transport builder shared with `send_test_email` (MAIL-09). `raw` is the stored
/// column value.
pub(crate) fn smtp_password_for_send(raw: &str) -> Result<String> {
    match crate::crypto::password_state(raw) {
        crate::crypto::PasswordState::Unset => {
            Err(AppError::Other("SMTP-Passwort ist erforderlich".to_string()))
        }
        crate::crypto::PasswordState::Unreadable => Err(AppError::Other(
            "Das gespeicherte SMTP-Passwort ist auf diesem Rechner nicht lesbar. Bitte in den Einstellungen neu eingeben.".to_string(),
        )),
        crate::crypto::PasswordState::Set => crate::crypto::decrypt_secret(raw).map_err(|_| {
            AppError::Other(
                "Das gespeicherte SMTP-Passwort ist auf diesem Rechner nicht lesbar. Bitte in den Einstellungen neu eingeben.".to_string(),
            )
        }),
    }
}

/// Send a test email using the SMTP settings stored in the database.
///
/// Thin command wrapper; the logic lives in [`send_test_email_inner`] so it is
/// testable without a Tauri `State`.
///
/// On error, the AppError (Smtp/Address/Other variant) is serialized to a
/// human-readable string via IPC for display in the frontend.
#[tauri::command]
pub async fn send_test_email(state: State<'_, AppState>, recipient: String) -> Result<String> {
    send_test_email_inner(&state.db, &recipient).await
}

/// Builds the test message: From from the organizer settings (display name
/// optional), To from `recipient`. Separate from the send so the headers can be
/// checked without a transport.
fn build_test_mail(settings: &Settings, recipient: &str) -> Result<lettre::Message> {
    use lettre::{message::header::ContentType, Message};

    // From address with the organizer name as display name (D-14): built
    // structurally, never by parsing free text. CR/LF removal (header-injection
    // guard, ASVS V5) and the empty-name case are handled in build_mailbox.
    let from_addr =
        crate::commands::mail::build_mailbox(&settings.organizer_name, &settings.organizer_email)?;

    let email = Message::builder()
        .from(from_addr)
        .to(recipient.trim().parse()?)
        .subject("BandCal Test-E-Mail")
        .header(ContentType::TEXT_PLAIN)
        .body(
            "Dies ist eine Test-E-Mail von BandCal. Deine SMTP-Konfiguration funktioniert korrekt."
                .to_string(),
        )?;
    Ok(email)
}

/// MAIL-09: reads the settings row, validates required fields, builds the message
/// and sends it through `mail.rs::build_mailer` -- exactly the production
/// transport path (encryption match, H-6 unknown-encryption rejection, and the
/// Phase-4 D-10 credential handling via `smtp_password_for_send`). Read-only on
/// the settings table: an unreadable stored password yields an error and the row
/// stays byte-identical.
pub(crate) async fn send_test_email_inner(
    db: &sqlx::SqlitePool,
    recipient: &str,
) -> Result<String> {
    log::info!("Test-E-Mail senden");

    let settings = get_settings_inner(db).await?;

    // Validate required fields before attempting connection
    if settings.smtp_host.trim().is_empty() {
        return Err(AppError::Other("SMTP-Host ist erforderlich".to_string()));
    }
    if settings.smtp_user.trim().is_empty() {
        return Err(AppError::Other(
            "SMTP-Benutzername ist erforderlich".to_string(),
        ));
    }
    if recipient.trim().is_empty() {
        return Err(AppError::Other(
            "Empfänger-E-Mail ist erforderlich".to_string(),
        ));
    }
    if settings.organizer_email.trim().is_empty() {
        return Err(AppError::Other(
            "Absender-E-Mail ist erforderlich -- bitte unter Einstellungen > Allgemein konfigurieren".to_string(),
        ));
    }

    let email = build_test_mail(&settings, recipient)?;

    // MAIL-09 / D-12 / D-10: one transport builder for test and production mail.
    // build_mailer decrypts the stored password via smtp_password_for_send (or
    // fails with a speaking German error) -- never sends the ciphertext, never
    // writes the settings row.
    let mailer = crate::commands::mail::build_mailer(&settings)?;

    // SEC-13: derselbe Weg mit Zeitlimits wie beim Versand. Erst der Test, damit
    // ein stummer Server nie als "möglicherweise angekommen" gemeldet wird.
    mailer.test_connection().await?;
    mailer.deliver(email).await?;

    Ok(format!(
        "Test-E-Mail von {} an {} gesendet ({}://{}:{})",
        settings.organizer_email,
        recipient,
        settings.smtp_encryption,
        settings.smtp_host.trim(),
        settings.smtp_port as u16
    ))
}

/// CRED-02: maximum accepted logo size, checked server-side after Base64
/// decode (byte length of the actual image, not the ~33% inflated Base64
/// string) and before any filesystem write.
const MAX_LOGO_BYTES: usize = 5 * 1024 * 1024;

/// CRED-02: pure size guard, extracted so it is unit-testable without a
/// Tauri `AppHandle`/`State`.
pub(crate) fn check_logo_size(bytes: &[u8]) -> Result<()> {
    if bytes.len() > MAX_LOGO_BYTES {
        return Err(AppError::Other(
            "Logo zu groß (maximal 5 MB erlaubt)".to_string(),
        ));
    }
    Ok(())
}

/// Upload a band logo image (base64-encoded) and store it in the app data directory.
///
/// The decoded bytes are written to `{app_data_dir}/band_logo.png` and the
/// `band_logo` setting in the database is set to `"band_logo.png"`.
#[tauri::command]
pub async fn upload_band_logo(
    app_handle: tauri::AppHandle,
    state: State<'_, AppState>,
    data: String,
) -> Result<()> {
    use tauri::Manager;

    let bytes = STANDARD
        .decode(&data)
        .map_err(|e| AppError::Other(format!("Logo konnte nicht dekodiert werden: {}", e)))?;

    check_logo_size(&bytes)?;

    let data_dir = app_handle
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Other(format!("Pfad konnte nicht aufgelöst werden: {}", e)))?;

    std::fs::create_dir_all(&data_dir)
        .map_err(|e| AppError::Other(format!("Logo konnte nicht gespeichert werden: {}", e)))?;

    let logo_path = data_dir.join("band_logo.png");
    std::fs::write(&logo_path, &bytes)
        .map_err(|e| AppError::Other(format!("Logo konnte nicht gespeichert werden: {}", e)))?;

    sqlx::query("UPDATE settings SET band_logo = ? WHERE id = 1")
        .bind("band_logo.png")
        .execute(&state.db)
        .await?;

    Ok(())
}

/// Retrieve the band logo as a base64-encoded string, or None if no logo is set.
///
/// Reads the `band_logo` setting from the database. If non-empty and the file
/// exists on disk, returns the base64-encoded image data. Otherwise returns None.
#[tauri::command]
pub async fn get_band_logo(
    app_handle: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<String>> {
    use tauri::Manager;

    let band_logo: String = sqlx::query_scalar("SELECT band_logo FROM settings WHERE id = 1")
        .fetch_one(&state.db)
        .await?;

    if band_logo.is_empty() {
        return Ok(None);
    }

    let data_dir = app_handle
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Other(format!("Pfad konnte nicht aufgelöst werden: {}", e)))?;

    let logo_path = data_dir.join("band_logo.png");

    if !logo_path.exists() {
        return Ok(None);
    }

    let bytes = std::fs::read(&logo_path)
        .map_err(|e| AppError::Other(format!("Logo konnte nicht gelesen werden: {}", e)))?;

    Ok(Some(STANDARD.encode(&bytes)))
}

/// Remove the band logo: clears the database setting and deletes the file from disk.
#[tauri::command]
pub async fn remove_band_logo(
    app_handle: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<()> {
    use tauri::Manager;

    sqlx::query("UPDATE settings SET band_logo = '' WHERE id = 1")
        .execute(&state.db)
        .await?;

    let data_dir = app_handle
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Other(format!("Pfad konnte nicht aufgelöst werden: {}", e)))?;

    let logo_path = data_dir.join("band_logo.png");

    if logo_path.exists() {
        let _ = std::fs::remove_file(&logo_path);
    }

    Ok(())
}

/// Export the SQLite database to a user-chosen location via native save dialog.
///
/// PERS-01: uses `VACUUM INTO` against the running pool (which already points
/// at `state.db_path`, the actually configured DB -- default or custom) to
/// produce a transactionally consistent snapshot, instead of a raw file copy
/// that can tear under concurrent writes.
/// Returns the destination path on success.
#[tauri::command]
pub async fn export_database(
    app_handle: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<String> {
    use tauri_plugin_dialog::DialogExt;

    // Open native save dialog
    let dest = app_handle
        .dialog()
        .file()
        .set_title("Sicherung speichern")
        .set_file_name("bandcal-backup.sqlite")
        .add_filter("SQLite Datenbank", &["sqlite"])
        .blocking_save_file();

    let dest = match dest {
        Some(path) => path
            .as_path()
            .ok_or_else(|| AppError::Other("Ungültiger Speicherpfad".to_string()))?
            .to_path_buf(),
        None => return Err(AppError::Other("Abgebrochen".to_string())),
    };

    // VACUUM INTO fails if the destination file already exists (Landmine
    // L-5): the native save dialog can return an existing path (overwrite
    // confirmed by the OS dialog itself), so remove it first.
    if dest.exists() {
        std::fs::remove_file(&dest).map_err(|e| {
            AppError::Other(format!(
                "Vorhandene Zieldatei konnte nicht entfernt werden: {}",
                e
            ))
        })?;
    }

    // Transactionally consistent snapshot -- respects state.db_path (the path
    // of the running pool) automatically, and stays consistent even under
    // concurrent writes.
    sqlx::query("VACUUM INTO ?")
        .bind(dest.to_string_lossy().to_string())
        .execute(&state.db)
        .await
        .map_err(|e| AppError::Other(format!("Sicherung fehlgeschlagen: {}", e)))?;

    log::info!("Datenbank-Sicherung erstellt: {}", dest.display());

    Ok(dest.to_string_lossy().to_string())
}

/// PERS-10/D-23/D-24: filename prefix for automatic import backups. Also the
/// allow-list anchor for `backup_timestamp_suffix` -- the rotation logic in
/// `rotate_import_backups` must NEVER delete anything that doesn't match
/// this exact scheme.
pub(crate) const BACKUP_PREFIX: &str = "bandcal.sqlite.bak-";

/// PERS-10/D-24: number of automatic import backups kept in `app_data_dir`.
pub(crate) const BACKUP_KEEP: usize = 3;

/// D-24/T-04-28: returns the timestamp suffix of `file_name` ONLY if it
/// starts with `BACKUP_PREFIX` and the remainder is EXACTLY the generated
/// shape `%Y%m%d-%H%M%S` (15 bytes: 8 ASCII digits, `-`, 6 ASCII digits).
/// This strictness is the actual security boundary of the rotation: it is
/// the allow-list that guarantees `rotate_import_backups` can never match
/// (and therefore never delete) `bandcal.sqlite`, `bandcal.sqlite-wal`,
/// `bandcal-config.json`, or any other unrelated file in `app_data_dir`.
pub(crate) fn backup_timestamp_suffix(file_name: &str) -> Option<&str> {
    file_name
        .strip_prefix(BACKUP_PREFIX)
        .filter(|suffix| is_backup_timestamp(suffix))
}

/// `true` nur für genau `%Y%m%d-%H%M%S`.
fn is_backup_timestamp(suffix: &str) -> bool {
    let bytes = suffix.as_bytes();
    let all_digits = |s: &[u8]| s.iter().all(|b| b.is_ascii_digit());
    bytes.len() == 15 && all_digits(&bytes[0..8]) && bytes[8] == b'-' && all_digits(&bytes[9..15])
}

/// D-24: scans `data_dir` for automatic import backups, sorted DESCENDING by
/// timestamp suffix (newest first). The suffix format is fixed-width, so
/// lexicographic sorting is identical to chronological sorting and does not
/// depend on filesystem timestamps. A missing `data_dir` is not an error --
/// returns an empty vector (nothing to rotate yet).
pub(crate) fn collect_backup_files(
    data_dir: &std::path::Path,
) -> std::io::Result<Vec<(std::path::PathBuf, String, u64)>> {
    let entries = match std::fs::read_dir(data_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };

    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let file_name = entry.file_name();
        let file_name = file_name.to_string_lossy();
        if let Some(suffix) = backup_timestamp_suffix(&file_name) {
            let len = entry.metadata()?.len();
            files.push((entry.path(), suffix.to_string(), len));
        }
    }

    files.sort_by(|a, b| b.1.cmp(&a.1));
    Ok(files)
}

/// D-24: keeps the newest `keep` automatic backups in `data_dir`, deletes the
/// rest. A failed deletion of an OLD backup is logged only, never propagated
/// -- a leftover stale backup is harmless (the data is intact at both
/// places), whereas aborting the import over an undeletable old file would
/// block the user for no reason. The hard-abort from D-24 applies to
/// CREATING the backup, not to this cleanup step.
pub(crate) fn rotate_import_backups(
    data_dir: &std::path::Path,
    keep: usize,
) -> std::io::Result<()> {
    let files = collect_backup_files(data_dir)?;
    for (path, _, _) in files.into_iter().skip(keep) {
        if let Err(e) = std::fs::remove_file(&path) {
            log::warn!(
                "Alte Sicherung konnte nicht geloescht werden: {} ({})",
                path.display(),
                e
            );
        }
    }
    Ok(())
}

/// Import a SQLite database backup from a user-chosen file, replacing the current database.
///
/// Validates the import file is a valid BandCal database and stages a copy of it.
/// `close_backup_and_promote` then closes the pool, backs up the current DB with
/// a timestamp suffix, moves the staged copy over it and removes WAL/SHM files;
/// the app restarts afterwards. BackupSection.tsx promises the user that backup:
/// if it cannot be created, the import does not happen (D-33).
#[tauri::command]
pub async fn import_database(
    app_handle: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<()> {
    use tauri::Manager;
    use tauri_plugin_dialog::DialogExt;

    let data_dir = app_handle
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Other(format!("Pfad konnte nicht aufgelöst werden: {}", e)))?;
    // PERS-01: derive the primary db_path from state.db_path (the actually
    // configured DB -- default or custom via change_db_path), not a
    // hardcoded data_dir.join("bandcal.sqlite"). The automatic backup still
    // lives in data_dir (D-23), see `close_backup_and_promote`.
    let db_path = state.db_path.clone();

    // Open native file picker
    let source = app_handle
        .dialog()
        .file()
        .set_title("Sicherung auswählen")
        .add_filter("SQLite Datenbank", &["sqlite", "db"])
        .blocking_pick_file();

    let source = match source {
        Some(path) => path
            .as_path()
            .ok_or_else(|| AppError::Other("Ungültiger Dateipfad".to_string()))?
            .to_path_buf(),
        None => return Err(AppError::Other("Abgebrochen".to_string())),
    };

    // D-05: erst nach dem Dialog, sonst hingen Versand und Löschen, solange er
    // offen ist. Ab hier bis zum Neustart gehalten.
    let _guards = acquire_db_replace(&state, DB_REPLACE_LOCK_WAIT).await?;

    if !source.exists() {
        return Err(AppError::Other("Datei nicht gefunden".to_string()));
    }

    // H-7: read the running DB's migration version BEFORE closing it, so we can
    // fingerprint the imported DB against the schema this build expects.
    let expected_version: i64 =
        sqlx::query_scalar::<_, Option<i64>>("SELECT MAX(version) FROM _sqlx_migrations")
            .fetch_one(&state.db)
            .await
            .ok()
            .flatten()
            .unwrap_or(0);

    // T-04-32/WR-01/SEC-07: copy the EXTERNAL import source into a `.part`
    // sibling of db_path and check it while the pool is still open -- this does
    // not need it closed, so a failure here still returns a clean `Err`
    // (nothing has been changed at db_path itself). Staging first also keeps
    // the source safe from the rotation inside `close_backup_and_promote`, in
    // case the user picked exactly the 4th-newest managed backup (mirrors
    // `restore_backup`).
    let import_part =
        stage_and_check_import(&source, &db_path, &data_dir, expected_version).await?;

    // Ab hier ist der Pool zu: jeder Fehler führt in den Neustart (D-08).
    let outcome = close_backup_and_promote(&state.db, &db_path, &import_part, &data_dir).await;
    if let PathChangeOutcome::MustRestart { message } = classify_path_change_result(outcome) {
        restart_after_post_close_failure(&app_handle, &message);
    }

    log::info!("Datenbank importiert von: {}", source.display());

    // Restart app
    app_handle.restart();
}

/// D-22/D-23 (Plan 04-08): `get_db_path`'s return value -- carries
/// `is_network` alongside the path so the frontend no longer guesses via
/// string heuristics (`DatabasePathSection.tsx` previously used
/// `startsWith('\\\\')`). `is_custom` was added in Plan 04-08 so
/// `list_backups`/D-23's "why do backups live in app_data_dir, not next to
/// my custom DB" explanation can reuse the exact same derivation
/// (`is_custom_db_path`) that this struct already carries. The TS contract
/// for `getDbPath` is intentionally left unchanged here -- it is updated
/// together with its single consumer in Plan 04-10.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DbPathInfo {
    pub path: String,
    pub is_network: bool,
    pub is_custom: bool,
}

/// D-22: pure derivation, extracted so it is testable without
/// `AppHandle`/`State`. `is_network_path` is applied to the PARENT
/// directory, exactly like `db.rs`'s journal-mode selection -- so the
/// backend's own decision and this UI-facing flag are guaranteed to come
/// from the same source. `data_dir` was added (Plan 04-08) purely to derive
/// `is_custom` via the existing `is_custom_db_path` helper.
pub(crate) fn build_db_path_info(
    db_path: &std::path::Path,
    data_dir: &std::path::Path,
) -> DbPathInfo {
    DbPathInfo {
        path: db_path.to_string_lossy().to_string(),
        is_network: crate::config::is_network_path(db_path.parent().unwrap_or(db_path)),
        is_custom: is_custom_db_path(db_path, data_dir),
    }
}

/// Returns the current database file path and whether it lives on a
/// network location (D-22) / at a custom location (Plan 04-08).
#[tauri::command]
pub async fn get_db_path(
    app_handle: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<DbPathInfo> {
    use tauri::Manager;

    let data_dir = app_handle
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Other(format!("Pfad konnte nicht aufgelöst werden: {}", e)))?;

    Ok(build_db_path_info(&state.db_path, &data_dir))
}

/// PERS-06 (D-03): returned by `change_db_path` when the chosen target folder
/// already contains a `bandcal.sqlite` -- the frontend must ask the user to
/// explicitly "adopt" (NAS-sharing) or "overwrite" (with backup) via
/// `apply_db_path_change`, instead of a silent copy-over.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DbPathConflict {
    pub folder: String,
}

/// D-05: pure self-copy check -- `new_db_path == current_db_path` is a no-op,
/// never a conflict or a mutation. Extracted so it is independently testable.
fn is_self_copy(new_path: &std::path::Path, current_path: &std::path::Path) -> bool {
    new_path == current_path
}

/// D-18/D-20a: shared error type for any fallible step in `finish_db_path_change`
/// / `import_database` / `reset_db_path` (WR-04: it gained a post-close
/// promote+write_config branch of its own) that must run AFTER
/// `state.db.close()`. There is structurally no path from a `PostCloseError`
/// back to an `Err` return value of the command -- see
/// `classify_path_change_result`, which forces a restart instead.
#[derive(Debug)]
// Jede Variante benennt den Schritt, der nach `close()` gescheitert ist.
#[allow(clippy::enum_variant_names)]
pub(crate) enum PostCloseError {
    RenameFailed {
        path: std::path::PathBuf,
        source: std::io::Error,
    },
    ConfigWriteFailed {
        message: String,
    },
    CopyFailed {
        path: std::path::PathBuf,
        message: String,
    },
    BackupFailed {
        message: String,
    },
}

/// D-20a: pure classification of a `PostCloseError`, extracted so the
/// restart-forcing branch is unit-testable without a real
/// `app_handle.restart()` (return type `!`, ends the process). Mirrors
/// `ResetOutcome`/`classify_reset_result` from `factory_reset` (Plan 04-05)
/// -- same pattern, not a second one invented.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PathChangeOutcome {
    Done,
    MustRestart { message: String },
}

pub(crate) fn classify_path_change_result(
    res: std::result::Result<(), PostCloseError>,
) -> PathChangeOutcome {
    match res {
        Ok(()) => PathChangeOutcome::Done,
        Err(PostCloseError::RenameFailed { path, source }) => PathChangeOutcome::MustRestart {
            message: format!(
                "Die Datenbank konnte nach dem Schließen des Datenbank-Pools nicht an ihren endgültigen Ort verschoben werden ({}). Die bisherigen Daten sind unverändert. {}",
                path.display(),
                source
            ),
        },
        Err(PostCloseError::ConfigWriteFailed { message }) => PathChangeOutcome::MustRestart {
            message: format!(
                "Die Konfiguration konnte nach dem Schließen des Datenbank-Pools nicht gespeichert werden: {}",
                message
            ),
        },
        Err(PostCloseError::CopyFailed { path, message }) => PathChangeOutcome::MustRestart {
            message: format!(
                "Die Datenbank konnte nicht an den neuen Ort kopiert werden ({}): {}\nDie bisherige Datenbank ist unverändert.",
                path.display(),
                message
            ),
        },
        Err(PostCloseError::BackupFailed { message }) => PathChangeOutcome::MustRestart {
            message: format!(
                "Die automatische Sicherung der aktuellen Datenbank ist fehlgeschlagen: {}\nDer Import bzw. die Wiederherstellung hat nicht stattgefunden, die bisherigen Daten sind unverändert.",
                message
            ),
        },
    }
}

/// D-19: shows the blocking Variant-D dialog (same infrastructure as D-01,
/// no new marker mechanism), then force-restarts the process. Never
/// returns -- once a `PostCloseError` occurs, the caller's normal
/// `Err`-returning path is structurally unreachable (D-18/D-20a): the app
/// must never keep running with a dead pool.
pub(crate) fn restart_after_post_close_failure(app_handle: &tauri::AppHandle, message: &str) -> ! {
    log::error!("{}", message);
    crate::native_dialog::show_variant_d(message, &crate::native_dialog::log_file_path());
    app_handle.restart();
}

/// D-18: appends `.part` to the file NAME, not the extension --
/// `with_extension` would turn `bandcal.sqlite` into `bandcal.part`
/// (dropping `.sqlite` entirely); the correct sibling is
/// `bandcal.sqlite.part`. Same technique as the WAL/SHM sibling-path
/// construction in `import_database`/`perform_factory_reset_fs`.
pub(crate) fn part_path_for(target: &std::path::Path) -> std::path::PathBuf {
    let mut p = target.to_path_buf();
    let file_name = p
        .file_name()
        .map(|n| format!("{}.part", n.to_string_lossy()))
        .unwrap_or_else(|| "bandcal.sqlite.part".to_string());
    p.set_file_name(file_name);
    p
}

/// T-04-32/WR-01: copies `source` into the `.part` sibling of `db_path`,
/// removing any stale `.part` leftover first. Shared by `import_database`
/// and `restore_backup` so both stage their external source file BEFORE
/// `close_backup_and_promote` runs -- its rotation could otherwise delete
/// the source itself if it happens to be exactly the 4th-newest managed
/// backup. Returns `Result<_, sqlx::Error>` (not the crate
/// `Result`) so each call site keeps its own German error wording. A source
/// with a hot WAL is taken over completely (BEFUND-02,
/// `copy_db_file_with_wal`); the source itself stays unchanged.
pub(crate) async fn stage_import_source(
    source: &std::path::Path,
    db_path: &std::path::Path,
) -> std::result::Result<std::path::PathBuf, sqlx::Error> {
    let part = part_path_for(db_path);
    let _ = std::fs::remove_file(&part);
    copy_db_file_with_wal(source, &part).await?;
    Ok(part)
}

/// SEC-07/D-09: bereitet `source` als `<db_path>.part` vor und prüft diese Kopie
/// an einer Wegwerfkopie unter `probe_root`. Bei jeder Ablehnung ist die `.part`
/// wieder weg; `db_path` wird nicht angefasst. H-7: einer Verknüpfung wird nicht
/// gefolgt, und Pfade gehen über `filename()` an SQLite, nie als `sqlite:`-URI.
pub(crate) async fn stage_and_check_import(
    source: &std::path::Path,
    db_path: &std::path::Path,
    probe_root: &std::path::Path,
    expected_version: i64,
) -> Result<std::path::PathBuf> {
    crate::import_check::reject_symlink(source)?;
    crate::import_check::reject_hot_journal(source)?;

    let checked = async {
        let part = stage_import_source(source, db_path)
            .await
            .map_err(|e| AppError::Other(format!("Datei konnte nicht kopiert werden: {}", e)))?;
        // Sonst wäre die übernommene Datenbank schreibgeschützt.
        crate::import_check::make_writable(&part)?;
        crate::import_check::check_staged_part(&part, probe_root, expected_version).await?;
        Ok(part)
    }
    .await;

    if checked.is_err() {
        let _ = std::fs::remove_file(part_path_for(db_path));
    }
    checked
}

/// BEFUND-02: sichert eine SQLite-Datei `source` nach `dest` -- einschliesslich
/// eines noch nicht gecheckpointeten WAL.
///
/// Ein reines `std::fs::copy` kopiert nur die `.sqlite`-Hauptdatei. Steht
/// daneben ein heisses `-wal` (im Live-Test: 19 gegen 12 Migrationen), fehlen
/// diese Daten in der Sicherung, und die Aufrufer loeschen das `-wal`
/// anschliessend (`remove_wal_shm_siblings`) -- Datenverlust trotz "vorher
/// automatisch gesichert".
///
/// - Ohne nichtleeres `-wal` ist die Hauptdatei vollstaendig: schneller Pfad
///   per `std::fs::copy`, byte-identisch zum bisherigen Verhalten (auch fuer
///   Nicht-SQLite-Inhalt und fehlende Dateien -> `NotFound`).
/// - Mit nichtleerem `-wal` wird `source` kurz ueber eine EIGENE read-only-
///   Verbindung geoeffnet und per `VACUUM INTO` als konsistenter Snapshot
///   geschrieben. Read-only, damit die Quelle unveraendert bleibt (kein
///   Checkpoint in eine fremde oder Import-Datei). Der Pool wird auf JEDEM
///   Pfad geschlossen, sonst haelt Windows das Handle und ein spaeteres
///   `rename`/`remove` scheitert. Bei einem Fehler wird `dest` entfernt: keine
///   Teil-Sicherung.
pub(crate) async fn copy_db_file_with_wal(
    source: &std::path::Path,
    dest: &std::path::Path,
) -> std::result::Result<(), sqlx::Error> {
    let mut wal_name = source
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    wal_name.push("-wal");
    let wal_path = source.with_file_name(wal_name);
    let wal_hot = std::fs::metadata(&wal_path)
        .map(|m| m.len() > 0)
        .unwrap_or(false);

    if !wal_hot {
        return std::fs::copy(source, dest)
            .map(|_| ())
            .map_err(sqlx::Error::Io);
    }

    // L-5: VACUUM INTO scheitert an einem vorhandenen Ziel; fs::copy hat bisher
    // ebenfalls ueberschrieben.
    let _ = std::fs::remove_file(dest);

    // filename() statt URI: keine Parameter-Injektion ueber `?`/`#` im Pfad.
    let opts = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(source)
        .read_only(true)
        .create_if_missing(false);
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await?;
    let result: std::result::Result<(), sqlx::Error> = async {
        sqlx::query("VACUUM INTO ?")
            .bind(dest.to_string_lossy().to_string())
            .execute(&pool)
            .await?;
        Ok(())
    }
    .await;
    pool.close().await;
    if result.is_err() {
        let _ = std::fs::remove_file(dest);
    }
    result
}

/// D-18: promotes an already-written `.part` snapshot to `target` via an
/// atomic rename. On failure, best-effort removes the `.part` leftover
/// (same cleanup pattern as `db.rs`'s pre-0.4 backup block) and returns a
/// `PostCloseError` -- deliberately no retry/sleep loop: per Pitfall 4, a
/// sharing violation here is an EXPECTED outcome of Windows not releasing
/// the pool's file handle immediately, not a bug to be masked.
pub(crate) fn promote_part_file(
    part_path: &std::path::Path,
    target: &std::path::Path,
) -> std::result::Result<(), PostCloseError> {
    std::fs::rename(part_path, target).map_err(|source| {
        let _ = std::fs::remove_file(part_path);
        PostCloseError::RenameFailed {
            path: target.to_path_buf(),
            source,
        }
    })
}

/// Wie `promote_part_file`, räumt nach einem Fehler aber auch die gerade
/// angelegte Sicherung `backup` von `target` weg. Ist `target` unverändert, ist
/// sie überflüssig, und jeder Fehlversuch verdrängte sonst eine ältere.
///
/// Nur wenn `part` nach dem Fehler noch da ist: sonst kann der Austausch auf
/// einem Netzlaufwerk trotz Fehlermeldung stattgefunden haben, und `backup`
/// wäre die einzige Kopie des alten Stands.
fn promote_or_drop_backup(
    part: &std::path::Path,
    target: &std::path::Path,
    backup: Option<&std::path::Path>,
) -> std::result::Result<(), PostCloseError> {
    std::fs::rename(part, target).map_err(|source| {
        if let Some(backup) = backup.filter(|_| part.exists() && target.exists()) {
            let _ = std::fs::remove_file(backup);
        }
        let _ = std::fs::remove_file(part);
        PostCloseError::RenameFailed {
            path: target.to_path_buf(),
            source,
        }
    })
}

/// D-07: schreibt den Stand der GESCHLOSSENEN Datenbank `source` per
/// `VACUUM INTO` in die `.part` neben `target` und gibt deren Pfad zurück.
///
/// Eigene Verbindung, nicht schreibgeschützt (ein übrig gebliebenes WAL muss
/// eingespielt werden können) und ohne gesetzten journal_mode. Nie
/// `copy_db_file_with_wal`: dessen Rohkopie kann Pager-Zustände zerreißen.
/// Bei einem Fehler bleiben weder die `.part` noch deren `-journal` zurück.
pub(crate) async fn snapshot_closed_db_to_part(
    source: &std::path::Path,
    target: &std::path::Path,
) -> std::result::Result<std::path::PathBuf, sqlx::Error> {
    // VACUUM INTO scheitert an einem vorhandenen Ziel (L-5).
    let part = part_path_for(target);
    let _ = std::fs::remove_file(&part);

    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(source)
        .create_if_missing(false);
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await?;
    let result = sqlx::query("VACUUM INTO ?")
        .bind(part.to_string_lossy().to_string())
        .execute(&pool)
        .await;
    // Vor jedem Löschen und Umbenennen schließen, sonst hält Windows die Datei.
    pool.close().await;

    if let Err(e) = result {
        let mut journal = part.clone().into_os_string();
        journal.push("-journal");
        let _ = std::fs::remove_file(&part);
        let _ = std::fs::remove_file(journal);
        return Err(e);
    }
    Ok(part)
}

/// D-07: erst den App-Pool schließen, dann kopieren.
///
/// `close()` wartet auf alle ausgeliehenen Verbindungen, eine offene
/// Transaktion wird also noch abgeschlossen; jeder spätere Schreibversuch
/// bekommt einen Fehler. Danach ist der Pool tot: ein Fehler kommt als
/// `PostCloseError` zurück und endet beim Aufrufer im Neustart (D-08).
pub(crate) async fn close_and_copy_db(
    pool: &sqlx::SqlitePool,
    source: &std::path::Path,
    target: &std::path::Path,
) -> std::result::Result<std::path::PathBuf, PostCloseError> {
    pool.close().await;
    snapshot_closed_db_to_part(source, target)
        .await
        .map_err(|e| PostCloseError::CopyFailed {
            path: target.to_path_buf(),
            message: e.to_string(),
        })
}

/// D-09/D-33: gemeinsamer Kern von `import_database` und `restore_backup`.
///
/// Erst den App-Pool schließen, dann die geschlossene Datenbank sichern: die
/// Sicherung enthält so auch alles, was bis zum Schließen gespeichert wurde.
/// Danach Umbenennen der vorbereiteten Kopie `staged_part` auf `db_path`,
/// Aufräumen von WAL/SHM und zuletzt die Rotation. Scheitert die Sicherung oder
/// das Umbenennen, bleibt `db_path` unberührt und `staged_part` verschwindet;
/// rotiert wird dann nicht.
/// Jeder Fehler endet beim Aufrufer im Neustart (D-08).
pub(crate) async fn close_backup_and_promote(
    pool: &sqlx::SqlitePool,
    db_path: &std::path::Path,
    staged_part: &std::path::Path,
    data_dir: &std::path::Path,
) -> std::result::Result<(), PostCloseError> {
    pool.close().await;

    // D-23: immer im Datenordner, nie neben einem eigenen `db_path`: lokal
    // erreichbar, und der geteilte Bandordner füllt sich nicht mit Kopien
    // samt Mitgliederadressen und Zugangsdaten.
    let backup_path = data_dir.join(format!(
        "{}{}",
        BACKUP_PREFIX,
        chrono::Local::now().format("%Y%m%d-%H%M%S")
    ));
    // Erst die fertige Kopie bekommt den endgültigen Namen. Eine Sicherung aus
    // derselben Sekunde ersetzt das Umbenennen, also nie vor dem Erfolg.
    let backup = match snapshot_closed_db_to_part(db_path, &backup_path).await {
        Ok(part) => std::fs::rename(&part, &backup_path).map_err(|e| {
            let _ = std::fs::remove_file(&part);
            e.to_string()
        }),
        Err(e) => Err(e.to_string()),
    };
    if let Err(message) = backup {
        let _ = std::fs::remove_file(staged_part);
        return Err(PostCloseError::BackupFailed { message });
    }
    log::info!("Aktuelle Datenbank gesichert: {}", backup_path.display());

    promote_or_drop_backup(staged_part, db_path, Some(&backup_path))?;
    remove_wal_shm_siblings(db_path);

    // D-24: nach der neuen Sicherung rotieren, so bleiben genau BACKUP_KEEP.
    // Erst nach dem Austausch: die Quelle kann selbst die älteste Sicherung sein.
    let _ = rotate_import_backups(data_dir, BACKUP_KEEP);
    Ok(())
}

/// Shared close/copy/rename/write_config/restart flow. Used by both the
/// non-conflict branch of `change_db_path` and the "overwrite" branch of
/// `apply_db_path_change`, so the flow is implemented exactly once.
///
/// D-07/D-08: nur `data_dir` wird vor dem Schließen aufgelöst (sauberes `Err`).
/// Danach schließt `close_and_copy_db` den Pool und kopiert erst dann. Ab dem
/// Schließen kommt nichts mehr als `Err` zurück: Kopie, Umbenennen oder Config
/// gescheitert heißt Variant-D-Dialog und Neustart (D-18/D-19/D-20a). Die
/// Config wird zuletzt geschrieben, bis dahin zeigt sie auf die alte,
/// unveränderte Datenbank.
async fn finish_db_path_change(
    app_handle: &tauri::AppHandle,
    state: &AppState,
    new_db_path: std::path::PathBuf,
) -> Result<()> {
    use tauri::Manager;

    // Fehlbar, pool still open -- clean Err on failure.
    let data_dir = app_handle
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Other(format!("Pfad konnte nicht aufgelöst werden: {}", e)))?;

    let part = match close_and_copy_db(&state.db, &state.db_path, &new_db_path).await {
        Ok(part) => part,
        Err(post_close_err) => {
            let message = match classify_path_change_result(Err(post_close_err)) {
                PathChangeOutcome::MustRestart { message } => message,
                PathChangeOutcome::Done => unreachable!("Err(..) must never classify as Done"),
            };
            restart_after_post_close_failure(app_handle, &message);
        }
    };

    // The config is NOT written yet at this point -- a rename failure here
    // means the app restarts with the OLD config, still pointing at the
    // intact old database. No orphaned copy exists yet (the `.part` file is
    // removed by `promote_part_file` itself on failure).
    if let Err(post_close_err) = promote_part_file(&part, &new_db_path) {
        let message = match classify_path_change_result(Err(post_close_err)) {
            PathChangeOutcome::MustRestart { message } => message,
            PathChangeOutcome::Done => unreachable!("Err(..) must never classify as Done"),
        };
        restart_after_post_close_failure(app_handle, &message);
    }

    // Der Zielordner kann `-wal`/`-shm` einer FRUEHEREN, inhaltlich voellig
    // anderen Datenbank gleichen Namens tragen -- etwa aus einer unsauber
    // beendeten Sitzung (bei sauberem Close entfernt SQLite die Siblings
    // selbst). Die frisch promotete `VACUUM INTO`-Ausgabe hat kein eigenes
    // WAL; ein liegengebliebenes Fremd-WAL wird beim naechsten Oeffnen auf
    // sie angewendet und verdraengt die gerade mitgenommenen Daten still.
    // Empirisch verifiziert: der rollback/delete-Header der VACUUM-Ausgabe
    // schuetzt NICHT, sobald `PRAGMA journal_mode=WAL` gesetzt wird.
    // Dieselbe Zeile steht aus demselben Grund in `reset_db_path`; die
    // Konfliktpruefung in `change_db_path` deckt den Fall nicht ab, weil sie
    // nur `new_db_path.exists()` prueft und ein verwaistes Sibling ohne
    // Hauptdatei damit gar keinen Konfliktdialog ausloest.
    remove_wal_shm_siblings(&new_db_path);

    // Write config. The database is already at its new location (the
    // rename above succeeded) -- if this fails, best-effort remove the
    // just-promoted copy again before restarting: it is a pure copy of the
    // still-intact old database, and leaving it here would be exactly the
    // orphaned data copy on reported failure that this phase forbids
    // (T-04-27). No `Err` return: D-20a applies from the moment
    // `state.db.close()` ran above.
    if let Err(write_err) = crate::config::write_config(
        &data_dir,
        &crate::config::DbConfig {
            db_path: Some(new_db_path.to_string_lossy().to_string()),
            db_path_literal: true,
        },
    ) {
        let _ = std::fs::remove_file(&new_db_path);
        let message = match classify_path_change_result(Err(PostCloseError::ConfigWriteFailed {
            message: write_err.to_string(),
        })) {
            PathChangeOutcome::MustRestart { message } => message,
            PathChangeOutcome::Done => unreachable!("Err(..) must never classify as Done"),
        };
        restart_after_post_close_failure(app_handle, &message);
    }

    log::info!("Datenbank-Speicherort geändert: {}", new_db_path.display());

    // Restart
    app_handle.restart();
}

/// D-13: der Ordner, den der Nutzer zuletzt im nativen Dialog von
/// [`change_db_path`] gewählt hat. Die Oberfläche kann keinen Pfad vorgeben.
#[derive(Default)]
pub struct PendingDbFolder(std::sync::Mutex<Option<std::path::PathBuf>>);

impl PendingDbFolder {
    fn slot(&self) -> std::sync::MutexGuard<'_, Option<std::path::PathBuf>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn remember(&self, folder: std::path::PathBuf) {
        *self.slot() = Some(folder);
    }

    pub(crate) fn clear(&self) {
        *self.slot() = None;
    }
}

/// Entnimmt den gemerkten Ordner; er gilt genau einmal.
pub(crate) fn take_pending_db_folder(pending: &PendingDbFolder) -> Result<std::path::PathBuf> {
    pending
        .slot()
        .take()
        .ok_or_else(|| AppError::Other("Bitte wähle den Speicherort erneut aus.".to_string()))
}

/// Erst die Sperren, dann der Merker: lehnt `guard` ab (Sync oder Versand
/// läuft), bleibt der Ordner erhalten. `guard` kommt vom Aufrufer, damit der
/// Command seinen Guard sichtbar selbst nimmt.
pub(crate) async fn claim_pending_db_folder<G>(
    guard: impl std::future::Future<Output = Result<G>>,
    pending: &PendingDbFolder,
) -> Result<(G, std::path::PathBuf)> {
    let guards = guard.await?;
    let folder = take_pending_db_folder(pending)?;
    Ok((guards, folder))
}

/// Change the database storage location.
/// Opens a native folder picker, validates write access, then either applies
/// the change directly (no conflict) or returns a structured `DbPathConflict`
/// for the frontend to resolve via `apply_db_path_change` -- WITHOUT
/// re-opening the folder picker (Landmine L-4).
#[tauri::command]
pub async fn change_db_path(
    app_handle: tauri::AppHandle,
    state: State<'_, AppState>,
    pending: State<'_, PendingDbFolder>,
) -> Result<Option<DbPathConflict>> {
    use tauri_plugin_dialog::DialogExt;

    // D-13: eine neue Wahl verwirft die alte, auch wenn sie abgebrochen wird.
    pending.clear();

    // Open native folder picker (Rust-side, consistent with export/import pattern)
    let folder = app_handle
        .dialog()
        .file()
        .set_title("Datenbank-Speicherort auswählen")
        .blocking_pick_folder();

    let folder = match folder {
        Some(path) => path
            .as_path()
            .ok_or_else(|| AppError::Other("Ungültiger Ordnerpfad".to_string()))?
            .to_path_buf(),
        None => return Err(AppError::Other("Abgebrochen".to_string())),
    };

    let new_db_path = folder.join("bandcal.sqlite");

    // D-05: new_db_path == state.db_path (self-copy) is a no-op -- nothing to
    // do, no restart/copy needed.
    if is_self_copy(&new_db_path, &state.db_path) {
        return Ok(None);
    }

    // D-05: nach dem Dialog; bei einem Konflikt unten gibt die Rückkehr die
    // Sperren wieder frei, `apply_db_path_change` nimmt sie neu.
    let _guards = acquire_db_replace(&state, DB_REPLACE_LOCK_WAIT).await?;

    // D-03: an existing bandcal.sqlite at the target must never be silently
    // overwritten (NAS-sharing scenario). Return a structured conflict result
    // instead of mutating anything -- the frontend must re-call with an
    // explicit decision via apply_db_path_change.
    if new_db_path.exists() {
        pending.remember(folder.clone());
        return Ok(Some(DbPathConflict {
            folder: folder.to_string_lossy().to_string(),
        }));
    }

    // Validate: test-write a temp file to prove the directory is writable
    let test_file = folder.join(".bandcal-write-test");
    std::fs::write(&test_file, b"test")
        .map_err(|e| AppError::Other(format!("Ordner nicht beschreibbar: {}", e)))?;
    let _ = std::fs::remove_file(&test_file);

    finish_db_path_change(&app_handle, &state, new_db_path).await?;
    Ok(None)
}

/// Applies the user's explicit decision after `change_db_path` returned a
/// `DbPathConflict` (Landmine L-4: the folder picker already ran once in
/// `change_db_path` and must not be re-opened). D-13: the folder comes only
/// from [`PendingDbFolder`], never from the webview, and is used once.
///
/// - `"adopt"` (D-04): the existing target DB AND the current DB at the old
///   path are left untouched -- only the config is repointed at the existing
///   target DB, then the app restarts (NAS-sharing scenario). WR-02b: the
///   `adopt` branch was the real-world creation path for the WR-02a startup
///   dead end (config points at a file that turns out to be unopenable/
///   unmigratable on the next start) -- it therefore now runs through the
///   same validation as `import_database` before touching anything.
/// - `"overwrite"`: a timestamp-backup of the EXISTING target file is made
///   first (mirrors `import_database`'s backup pattern), then the shared
///   close/copy/rename/write_config/restart flow runs via
///   `finish_db_path_change`. Deliberately OUT of scope for the WR-02b
///   validation below: this branch copies the RUNNING db over the target, so
///   no foreign schema is ever adopted -- the import check would be moot here.
#[tauri::command]
pub async fn apply_db_path_change(
    app_handle: tauri::AppHandle,
    state: State<'_, AppState>,
    pending: State<'_, PendingDbFolder>,
    action: String,
) -> Result<()> {
    use tauri::Manager;

    // Eine unbekannte Aktion wird abgelehnt, ohne Sperren zu nehmen.
    if !matches!(action.as_str(), "adopt" | "overwrite") {
        return Err(AppError::Other("Ungültige Aktion".to_string()));
    }

    // D-01/D-05: vor beiden Zweigen, auch `adopt` startet ohne `close()` neu.
    // D-13: der Ordner wird erst unter den Sperren verbraucht.
    let (_guards, folder) =
        claim_pending_db_folder(acquire_db_replace(&state, DB_REPLACE_LOCK_WAIT), &pending).await?;
    let new_db_path = folder.join("bandcal.sqlite");

    match action.as_str() {
        "adopt" => {
            // WR-02b: `adopt` conceptually presumes an EXISTING target DB
            // (`change_db_path` only ever returns the conflict when the file
            // exists) -- a target that vanished in the meantime must not
            // result in a config pointer into the void.
            if !new_db_path.exists() {
                return Err(AppError::Other("Ziel-Datenbank nicht gefunden".to_string()));
            }

            // H-7/WR-02b: read the running DB's migration version BEFORE
            // touching anything, so we can fingerprint the adopted DB
            // against the schema this build expects -- literally the same
            // pattern as `import_database`.
            let expected_version: i64 =
                sqlx::query_scalar::<_, Option<i64>>("SELECT MAX(version) FROM _sqlx_migrations")
                    .fetch_one(&state.db)
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or(0);

            let data_dir = app_handle.path().app_data_dir().map_err(|e| {
                AppError::Other(format!("Pfad konnte nicht aufgelöst werden: {}", e))
            })?;

            // SEC-07: symlink rejection, then integrity, trial migration and
            // structure comparison on a throwaway copy. If this fails, the
            // config stays as it is and NO restart happens -- the AppError goes
            // to the frontend, which already displays it.
            crate::import_check::check_in_place(&new_db_path, &data_dir, expected_version).await?;

            // D-04: leave both the existing target DB and the current DB at
            // the old path untouched -- just repoint config at the existing DB.
            crate::config::write_config(
                &data_dir,
                &crate::config::DbConfig {
                    db_path: Some(new_db_path.to_string_lossy().to_string()),
                    db_path_literal: true,
                },
            )
            .map_err(|e| {
                AppError::Other(format!("Config konnte nicht gespeichert werden: {}", e))
            })?;

            log::info!(
                "Datenbank-Speicherort auf vorhandene Datenbank umgestellt: {}",
                new_db_path.display()
            );

            app_handle.restart();
        }
        "overwrite" => {
            // Timestamp-backup of the EXISTING target file (incl. a hot WAL,
            // BEFUND-02) before overwriting it. A failure returns BEFORE
            // finish_db_path_change: pool still open, nothing changed (D-08:
            // the target backup stays ahead of close()).
            backup_overwrite_target(&new_db_path).await?;

            finish_db_path_change(&app_handle, &state, new_db_path).await
        }
        _ => Err(AppError::Other("Ungültige Aktion".to_string())),
    }
}

/// Zeitstempel-Sicherung der VORHANDENEN Zieldatei vor dem Überschreiben im
/// `overwrite`-Zweig von `apply_db_path_change` (`{dateiname}.bak-{%Y%m%d-%H%M%S}`).
/// Herausgezogen, damit die Naht ohne `AppHandle` testbar ist. Die Sicherung
/// schließt ein heißes WAL der Zieldatei ein (BEFUND-02,
/// `copy_db_file_with_wal`). Gibt den Pfad der Sicherung zurück.
pub(crate) async fn backup_overwrite_target(
    target: &std::path::Path,
) -> Result<std::path::PathBuf> {
    let timestamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let backup_path = {
        let mut p = target.to_path_buf();
        let file_name = p
            .file_name()
            .map(|n| format!("{}.bak-{}", n.to_string_lossy(), timestamp))
            .unwrap_or_else(|| format!("bandcal.sqlite.bak-{}", timestamp));
        p.set_file_name(file_name);
        p
    };
    // Die Kopie nähme ein heißes Journal nicht mit, und der Austausch entfernt es.
    crate::import_check::reject_hot_journal(target)?;
    copy_db_file_with_wal(target, &backup_path)
        .await
        .map_err(|e| AppError::Other(format!("Backup der Zieldatei fehlgeschlagen: {}", e)))?;
    log::info!(
        "Vorhandene Zieldatenbank gesichert: {}",
        backup_path.display()
    );
    Ok(backup_path)
}

/// CR-01/D-08: sichert eine am Standardort liegende Datenbank als
/// `bandcal.sqlite.bak-<ts>`. Läuft in
/// `reset_db_path`, BEVOR der Pool schließt: ein Fehlschlag ist ein sauberes
/// `Err`, nichts wurde verändert.
///
/// Ohne diese Sicherung würde `promote_part_file` eine am Standardort
/// liegende, dem laufenden Prozess unbekannte Datenbank ersatzlos
/// überschreiben. Das `BACKUP_PREFIX`-Schema ist bewusst dasselbe wie bei
/// `import_database`: nur so ist die Sicherung über
/// `list_backups`/`restore_backup` wiederherstellbar und wird rotiert. Sie
/// schließt ein heißes WAL der Standard-DB ein (BEFUND-02,
/// `copy_db_file_with_wal`).
///
/// Gibt den Pfad der Sicherung zurück. Rotiert wird erst beim Aufrufer nach dem
/// Austausch, sonst kostete jeder Fehlversuch eine ältere Sicherung.
pub(crate) async fn backup_existing_default_db(
    data_dir: &std::path::Path,
) -> Result<Option<std::path::PathBuf>> {
    let default_db = data_dir.join("bandcal.sqlite");
    // Best-effort: der Datenordner kann in der Zwischenzeit verschwunden sein.
    let _ = std::fs::create_dir_all(data_dir);
    if !default_db.exists() {
        return Ok(None);
    }
    // Wie in `backup_overwrite_target`.
    crate::import_check::reject_hot_journal(&default_db)?;

    let backup_path = data_dir.join(format!(
        "{}{}",
        BACKUP_PREFIX,
        chrono::Local::now().format("%Y%m%d-%H%M%S")
    ));
    copy_db_file_with_wal(&default_db, &backup_path)
        .await
        .map_err(|e| {
            AppError::Other(format!(
                "Sicherung der vorhandenen Standard-Datenbank fehlgeschlagen: {} -- Zurücksetzen abgebrochen",
                e
            ))
        })?;
    log::info!(
        "Vorhandene Standard-Datenbank vor Zurücksetzen gesichert: {}",
        backup_path.display()
    );
    Ok(Some(backup_path))
}

/// Reset database path to default (app_data_dir).
///
/// WR-04: unlike the previous implementation, this now brings the CURRENT
/// data at the custom path back to the default location BEFORE the config
/// is repointed at `None` -- `finish_db_path_change`'s copy is one-way (it
/// never deletes the source), so without this the default-location file
/// would silently freeze on the day of the original move and the user would
/// land on stale data with no warning.
///
/// CR-01: eine bereits am Standardort liegende Datenbank wird dabei nicht
/// mehr stillschweigend überschrieben -- `backup_existing_default_db`
/// sichert sie zuerst als `bandcal.sqlite.bak-<ts>` (über `list_backups`
/// wiederherstellbar), bevor der zurückkopierte Stand promotet wird.
///
/// D-07/D-08: vor dem Schließen laufen nur die Auflösung von `data_dir` und
/// die Sicherung des Ziels, beides mit sauberem `Err`. Danach schließt
/// `close_and_copy_db` den Pool und kopiert erst dann. Ab dem Schließen kommt
/// nichts mehr als `Err` zurück: Kopie, Umbenennen oder Config gescheitert
/// heißt Variant-D-Dialog und Neustart. Die Config wird zuletzt geschrieben.
/// Der Zweig „liegt schon am Standardort“ kopiert nichts.
#[tauri::command]
pub async fn reset_db_path(app_handle: tauri::AppHandle, state: State<'_, AppState>) -> Result<()> {
    use tauri::Manager;

    let data_dir = app_handle
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Other(format!("Pfad konnte nicht aufgelöst werden: {}", e)))?;
    let default_db = data_dir.join("bandcal.sqlite");

    // D-01/D-03: gilt für beide Zweige, beide enden mit close() und Neustart.
    let _guards = acquire_db_replace(&state, DB_REPLACE_LOCK_WAIT).await?;

    if !is_custom_db_path(&state.db_path, &data_dir) {
        // Already at the default location -- nothing to copy back, same
        // behaviour as before this plan.
        crate::config::write_config(
            &data_dir,
            &crate::config::DbConfig {
                db_path: None,
                db_path_literal: true,
            },
        )
        .map_err(|e| AppError::Other(format!("Config konnte nicht gespeichert werden: {}", e)))?;

        state.db.close().await;

        log::info!("Datenbank-Speicherort zurückgesetzt auf Standard");

        app_handle.restart();
    }

    // Custom path -- bring the current data back to the default location.
    // CR-01/D-08: eine dort liegende Datenbank wird zuerst gesichert, noch vor
    // dem Schließen; scheitert das, ist nichts verändert.
    let default_backup = backup_existing_default_db(&data_dir).await?;

    // D-07: erst schließen, dann kopieren. Ab hier ist der Pool tot.
    let part = match close_and_copy_db(&state.db, &state.db_path, &default_db).await {
        Ok(part) => part,
        Err(post_close_err) => {
            // `default_db` ist noch unberührt, die Sicherung also überflüssig.
            if let Some(backup) = default_backup.filter(|_| default_db.exists()) {
                let _ = std::fs::remove_file(backup);
            }
            let message = match classify_path_change_result(Err(post_close_err)) {
                PathChangeOutcome::MustRestart { message } => message,
                PathChangeOutcome::Done => unreachable!("Err(..) must never classify as Done"),
            };
            restart_after_post_close_failure(&app_handle, &message);
        }
    };

    if let Err(post_close_err) =
        promote_or_drop_backup(&part, &default_db, default_backup.as_deref())
    {
        let message = match classify_path_change_result(Err(post_close_err)) {
            PathChangeOutcome::MustRestart { message } => message,
            PathChangeOutcome::Done => unreachable!("Err(..) must never classify as Done"),
        };
        // The config is NOT written yet -- a rename failure here means the
        // app restarts with the OLD config, still pointing at the intact
        // custom database.
        restart_after_post_close_failure(&app_handle, &message);
    }

    // WR-04: the default location can carry `-wal`/`-shm` siblings left over
    // from BEFORE the original move away from it -- the freshly promoted
    // `VACUUM INTO` output has no WAL of its own, and a leftover sibling of
    // the same DB file name must not get applied to the new file on the next
    // open.
    remove_wal_shm_siblings(&default_db);

    // D-24: erst nach dem Austausch rotieren, wie in `close_backup_and_promote`.
    let _ = rotate_import_backups(&data_dir, BACKUP_KEEP);

    if let Err(write_err) = crate::config::write_config(
        &data_dir,
        &crate::config::DbConfig {
            db_path: None,
            db_path_literal: true,
        },
    ) {
        // Anders als `finish_db_path_change`: die promotete Datei wird HIER
        // NICHT geloescht -- sie liegt am app-eigenen Standardort (kein
        // verwaister Fremdordner, T-04-27 zielt auf einen nutzergewaehlten
        // Zielordner), die Config zeigt weiterhin auf den intakten
        // Custom-Pfad, und der vorher dort liegende Stand ist seit CR-01
        // bereits als `bandcal.sqlite.bak-<ts>` gesichert und ueber
        // list_backups/restore_backup wiederherstellbar -- ein Loeschen der
        // promoteten Datei wuerde also nichts Einzigartiges retten.
        let message = match classify_path_change_result(Err(PostCloseError::ConfigWriteFailed {
            message: write_err.to_string(),
        })) {
            PathChangeOutcome::MustRestart { message } => message,
            PathChangeOutcome::Done => unreachable!("Err(..) must never classify as Done"),
        };
        restart_after_post_close_failure(&app_handle, &message);
    }

    log::info!("Datenbank-Speicherort zurückgesetzt auf Standard (Daten zurückkopiert)");

    app_handle.restart();
}

// ---------------------------------------------------------------------
// PERS-10/D-25 (Plan 04-08): backup listing + restore. The commands make
// the automatic import backups from Plan 04-07 (BACKUP_PREFIX/BACKUP_KEEP/
// collect_backup_files) abfragbar (list_backups) and wiederherstellbar
// (restore_backup).
// ---------------------------------------------------------------------

/// T-04-29: allow-list for `restore_backup`'s path parameter, which comes
/// from the WebView. `true` only if `candidate` is a DIRECT child of
/// `data_dir` (no subdirectory escape) AND its file name matches EXACTLY
/// the generated backup scheme via `backup_timestamp_suffix` -- the same
/// allow-list anchor the rotation logic uses. Runs on the RAW path, before
/// any canonicalization; symlink rejection remains `stage_and_check_import`'s
/// job (it uses `symlink_metadata`).
pub(crate) fn is_managed_backup_path(
    candidate: &std::path::Path,
    data_dir: &std::path::Path,
) -> bool {
    if candidate.parent() != Some(data_dir) {
        return false;
    }
    match candidate.file_name().and_then(|n| n.to_str()) {
        Some(name) => backup_timestamp_suffix(name).is_some(),
        None => false,
    }
}

/// D-25: derives a display timestamp for a backup entry from its
/// `backup_timestamp_suffix` (`%Y%m%d-%H%M%S`). The suffix was written via
/// `chrono::Local::now().format(...)` -- so it is parsed as LOCAL time here
/// and converted to UTC, returned as RFC3339 with a `Z` suffix (project
/// convention, see CLAUDE.md). During a DST fall-back the same wall-clock
/// time occurs twice; the EARLIEST interpretation (`LocalResult::Ambiguous`'s
/// first value) is used -- an hour's discrepancy is acceptable for a pure
/// display value.
pub(crate) fn backup_created_at_utc(suffix: &str) -> Option<String> {
    use chrono::{LocalResult, TimeZone};

    let naive = chrono::NaiveDateTime::parse_from_str(suffix, "%Y%m%d-%H%M%S").ok()?;
    let local = match chrono::Local.from_local_datetime(&naive) {
        LocalResult::Single(dt) => dt,
        LocalResult::Ambiguous(earliest, _latest) => earliest,
        LocalResult::None => return None,
    };
    Some(
        local
            .with_timezone(&chrono::Utc)
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    )
}

/// D-25: restores the running database from one of the automatic import
/// backups. Shares EVERY security-relevant property with `import_database`:
/// the source must pass `stage_and_check_import` (symlink rejection, version
/// `v <= expected`, structure comparison) -- PLUS an additional allow-list on the raw
/// path parameter itself, because it comes from the WebView
/// (`is_managed_backup_path`, T-04-29).
///
/// Before the current DB is overwritten, `close_backup_and_promote` backs it
/// up the same way as for `import_database` (D-24/D-33) -- a mistaken restore
/// is therefore reversible. The source is copied to a `.part` sibling BEFORE
/// that call (T-04-32): its rotation could otherwise delete the source file
/// itself if it happens to be exactly the 4th-newest backup.
#[tauri::command]
pub async fn restore_backup(
    app_handle: tauri::AppHandle,
    state: State<'_, AppState>,
    path: String,
) -> Result<()> {
    use tauri::Manager;

    let data_dir = app_handle
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Other(format!("Pfad konnte nicht aufgelöst werden: {}", e)))?;

    let source = std::path::PathBuf::from(&path);
    if !is_managed_backup_path(&source, &data_dir) {
        return Err(AppError::Other(
            "Ungültige Sicherungsdatei -- nur automatische Sicherungen im Anwendungsordner können wiederhergestellt werden"
                .to_string(),
        ));
    }

    if !source.exists() {
        return Err(AppError::Other("Sicherung nicht gefunden".to_string()));
    }

    // D-01/D-03: vor dem ersten schreibenden Schritt, bis zum Neustart.
    let _guards = acquire_db_replace(&state, DB_REPLACE_LOCK_WAIT).await?;

    // H-7 pattern (see import_database): read the running DB's migration
    // version BEFORE closing it, so the mandatory schema check below can
    // fingerprint the backup against the schema this build expects.
    let expected_version: i64 =
        sqlx::query_scalar::<_, Option<i64>>("SELECT MAX(version) FROM _sqlx_migrations")
            .fetch_one(&state.db)
            .await
            .ok()
            .flatten()
            .unwrap_or(0);

    // D-25: mandatory -- the restore goes THROUGH the same check as
    // import_database, not around it. T-04-32: the source is copied out to a
    // `.part` sibling BEFORE the snapshot/rotation below runs -- see the doc
    // comment above.
    let part = stage_and_check_import(&source, &state.db_path, &data_dir, expected_version).await?;

    // Ab hier ist der Pool zu: jeder Fehler führt in den Neustart (D-08).
    // D-25: der Kern sichert den aktuellen Stand, ein irrtümliches
    // Wiederherstellen lässt sich also zurücknehmen.
    let outcome = close_backup_and_promote(&state.db, &state.db_path, &part, &data_dir).await;
    if let PathChangeOutcome::MustRestart { message } = classify_path_change_result(outcome) {
        restart_after_post_close_failure(&app_handle, &message);
    }

    log::info!(
        "Datenbank aus Sicherung wiederhergestellt: {}",
        source.display()
    );

    app_handle.restart();
}

/// PERS-10/D-23/D-25: a single entry in the automatic-backup list shown to
/// the user.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupEntry {
    pub path: String,
    pub created_at: String,
    pub size_bytes: u64,
}

/// D-23: `directory`/`db_is_custom` travel alongside `entries` in the SAME
/// response so the UI's "why do backups live in app_data_dir, not next to
/// my custom DB" explanation (UI-SPEC S4) can never drift out of sync with
/// the list itself -- a second command correlating two responses could go
/// stale.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupList {
    pub directory: String,
    pub db_is_custom: bool,
    pub entries: Vec<BackupEntry>,
}

/// D-23/D-25: pure derivation of `list_backups`'s payload, extracted so it
/// is testable without an `AppHandle`. The `take(BACKUP_KEEP)` limit lives
/// HERE (not just in the frontend) so the UI and the rotation logic always
/// agree on the same number, from the same source.
pub(crate) fn build_backup_list(
    data_dir: &std::path::Path,
    db_is_custom: bool,
) -> Result<BackupList> {
    let files = collect_backup_files(data_dir)
        .map_err(|e| AppError::Other(format!("Sicherungen konnten nicht gelesen werden: {}", e)))?;

    let entries = files
        .into_iter()
        .take(BACKUP_KEEP)
        .map(|(path, suffix, len)| BackupEntry {
            path: path.to_string_lossy().to_string(),
            created_at: backup_created_at_utc(&suffix).unwrap_or_default(),
            size_bytes: len,
        })
        .collect();

    Ok(BackupList {
        directory: data_dir.to_string_lossy().to_string(),
        db_is_custom,
        entries,
    })
}

/// PERS-10/D-23/D-25: lists the newest automatic import backups (at most
/// `BACKUP_KEEP`), plus whether the running DB currently lives at a custom
/// path. Purely read-only -- never touches the pool.
#[tauri::command]
pub async fn list_backups(
    app_handle: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<BackupList> {
    use tauri::Manager;

    let data_dir = app_handle
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Other(format!("Pfad konnte nicht aufgelöst werden: {}", e)))?;

    let db_is_custom = is_custom_db_path(&state.db_path, &data_dir);
    build_backup_list(&data_dir, db_is_custom)
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- is_valid_email ---

    #[test]
    fn test_valid_email_standard() {
        assert!(is_valid_email("user@example.com"));
    }

    #[test]
    fn test_valid_email_short() {
        assert!(is_valid_email("a@b.de"));
    }

    #[test]
    fn test_valid_email_subdomain() {
        assert!(is_valid_email("first.last@mail.domain.co.uk"));
    }

    #[test]
    fn test_invalid_email_empty() {
        assert!(!is_valid_email(""));
    }

    #[test]
    fn test_invalid_email_no_at() {
        assert!(!is_valid_email("userexample.com"));
    }

    #[test]
    fn test_invalid_email_empty_local() {
        assert!(!is_valid_email("@domain.com"));
    }

    #[test]
    fn test_invalid_email_empty_domain() {
        assert!(!is_valid_email("user@"));
    }

    #[test]
    fn test_invalid_email_no_dot_in_domain() {
        assert!(!is_valid_email("user@localhost"));
    }

    #[test]
    fn test_invalid_email_short_tld() {
        assert!(!is_valid_email("user@example.x"));
    }

    #[test]
    fn test_invalid_email_contains_space() {
        assert!(!is_valid_email("foo bar@x.de"));
    }

    #[test]
    fn test_invalid_email_contains_crlf() {
        assert!(!is_valid_email("foo\r\nbar@x.de"));
    }

    #[test]
    fn test_invalid_email_leading_tab() {
        assert!(!is_valid_email("\tfoo@x.de"));
    }

    #[test]
    fn test_invalid_email_contains_nul() {
        assert!(!is_valid_email("foo\0@x.de"));
    }

    #[test]
    fn test_invalid_email_leading_cr() {
        assert!(!is_valid_email("\rfoo@x.de"));
    }

    // --- H-7: import-source validation (URI-safe open + schema fingerprint) ---

    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        tauri::async_runtime::block_on(fut)
    }

    /// Create a temp file path under the OS temp dir (not created yet).
    fn temp_db_path(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "bandcal_test_{}_{}.sqlite",
            tag,
            uuid::Uuid::new_v4()
        ))
    }

    /// Build a real migrated BandCal DB at `path`; return its migration version.
    async fn make_migrated_db(path: &std::path::Path) -> i64 {
        let opts = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true);
        let pool = sqlx::SqlitePool::connect_with(opts)
            .await
            .expect("create temp db");
        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .expect("migrations");
        let v: Option<i64> =
            sqlx::query_scalar::<_, Option<i64>>("SELECT MAX(version) FROM _sqlx_migrations")
                .fetch_one(&pool)
                .await
                .expect("version");
        pool.close().await;
        v.expect("at least one migration")
    }

    /// Prüfung wie bei Import und Wiederherstellen, mit eigenem Ordner je Aufruf.
    async fn check_import(source: &std::path::Path, expected_version: i64) -> Result<()> {
        let dir = int10_dir("import_pruefung");
        let result =
            stage_and_check_import(source, &dir.join("bandcal.sqlite"), &dir, expected_version)
                .await
                .map(|_| ());
        let _ = std::fs::remove_dir_all(&dir);
        result
    }

    #[test]
    fn validate_import_accepts_matching_bandcal_db() {
        block_on(async {
            let path = temp_db_path("import_ok");
            let v = make_migrated_db(&path).await;
            let r = check_import(&path, v).await;
            let _ = std::fs::remove_file(&path);
            assert!(
                r.is_ok(),
                "a real BandCal DB at the expected version must validate: {:?}",
                r.err()
            );
        });
    }

    #[test]
    fn validate_import_rejects_schema_version_mismatch() {
        block_on(async {
            let path = temp_db_path("import_mismatch");
            let v = make_migrated_db(&path).await;
            // H-7/PERS-07: a DB at a NEWER migration version than expected
            // (imported v > expected) must still be refused -- only v <=
            // expected (older/equal, migratable forward on restart) is
            // accepted. Previously this test passed `v + 100` as
            // expected_version, which under the PERS-07 loosening now models
            // the legitimate "import an older backup" case and would wrongly
            // pass; `v - 100` correctly models an imported file newer than
            // this build's schema (foreign/future schema), which must reject.
            let r = check_import(&path, v - 100).await;
            let _ = std::fs::remove_file(&path);
            assert!(
                r.is_err(),
                "version mismatch (imported newer than expected) must be rejected"
            );
        });
    }

    #[test]
    fn validate_import_accepts_older_compatible_version() {
        block_on(async {
            let path = temp_db_path("import_older");
            let v = make_migrated_db(&path).await;
            // PERS-07: an older, migrated-forward-compatible DB (v <= expected)
            // must be accepted -- the normal sqlx::migrate! startup path
            // migrates it forward after restart.
            let r = check_import(&path, v + 1).await;
            let _ = std::fs::remove_file(&path);
            assert!(
                r.is_ok(),
                "an older compatible DB (v <= expected) must validate: {:?}",
                r.err()
            );
        });
    }

    #[test]
    fn validate_import_rejects_non_database_file() {
        block_on(async {
            let path = temp_db_path("import_garbage");
            std::fs::write(&path, b"this is not a sqlite database").expect("write garbage");
            let r = check_import(&path, 1).await;
            let _ = std::fs::remove_file(&path);
            assert!(r.is_err(), "a non-BandCal/non-sqlite file must be rejected");
        });
    }

    #[test]
    fn validate_import_rejects_path_with_uri_chars_literally() {
        block_on(async {
            // H-7: a `?`-bearing path must be treated as a literal filename, not
            // a `sqlite:` URI with query params. On Windows `?` is illegal in
            // filenames, so we assert the URI is not parsed: the (nonexistent)
            // literal file is rejected with an error rather than silently
            // opening some other DB via injected URI parameters.
            let path =
                std::env::temp_dir().join("bandcal_test_q_param.sqlite?mode=memory&cache=shared");
            let r = check_import(&path, 1).await;
            assert!(
                r.is_err(),
                "path with ?-params must not be interpreted as a URI (no in-memory bypass)"
            );
        });
    }

    // --- SEC-07/D-09: Prüfung an einer Wegwerfkopie ---

    #[test]
    fn sec07_missing_table_is_rejected_before_replace() {
        block_on(async {
            let root = int10_dir("sec07_missing_table");
            let probe_root = root.join("daten");
            std::fs::create_dir_all(&probe_root).expect("create probe root");
            let db_path = root.join("bandcal.sqlite");
            let source = root.join("quelle.sqlite");
            let version = make_migrated_db(&db_path).await;
            make_migrated_db(&source).await;

            // Gegenprobe: eine unveränderte Datenbank wird vorbereitet.
            let part = stage_and_check_import(&source, &db_path, &probe_root, version)
                .await
                .expect("unveränderte Datenbank wird angenommen");
            assert_eq!(part, part_path_for(&db_path));
            std::fs::remove_file(&part).expect("remove part");

            let pool = raw_file_pool(&source).await;
            sqlx::query("DROP TABLE blockers")
                .execute(&pool)
                .await
                .expect("drop blockers");
            pool.close().await;
            let running = raw_file_pool(&db_path).await;
            let source_before = std::fs::read(&source).expect("read source");
            let db_before = std::fs::read(&db_path).expect("read db");

            let error = stage_and_check_import(&source, &db_path, &probe_root, version)
                .await
                .expect_err("Datenbank ohne `blockers` muss abgelehnt werden")
                .to_string();

            assert!(error.contains("passt nicht zu BandCal"), "Meldung: {error}");
            assert!(error.contains("blockers"), "Detail fehlt: {error}");
            assert!(
                std::fs::read(&source).expect("read source") == source_before,
                "Quelle verändert"
            );
            assert!(!part_path_for(&db_path).exists(), ".part muss weg sein");
            assert_eq!(
                std::fs::read_dir(&probe_root).expect("probe root").count(),
                0,
                "kein Probeordner darf liegen bleiben"
            );
            assert!(
                std::fs::read(&db_path).expect("read db") == db_before,
                "laufende Datenbank verändert"
            );
            sqlx::query("SELECT COUNT(*) FROM blockers")
                .fetch_one(&running)
                .await
                .expect("laufende Datenbank bleibt offen und vollständig");
            running.close().await;
            let _ = std::fs::remove_dir_all(&root);
        });
    }

    // ---------------------------------------------------------------------
    // M-15: passwords are never serialized to the renderer; a dedicated
    // allow-listed reveal command returns a single secret on demand.
    // ---------------------------------------------------------------------

    async fn mem_pool() -> sqlx::SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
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

    #[test]
    fn reveal_password_allow_list_only() {
        block_on(async {
            let pool = mem_pool().await;
            // CRED-01/D-12: after the write path encrypts, the raw column is a
            // DPAPI ciphertext -- this test now proves the full round-trip
            // (encrypt on write, decrypt on read) instead of a plaintext
            // passthrough (planned test regression, not a surprise finding).
            let smtp_ct = crate::crypto::encrypt_secret("smtp-secret").expect("encrypt smtp");
            let caldav_ct = crate::crypto::encrypt_secret("caldav-secret").expect("encrypt caldav");
            sqlx::query("UPDATE settings SET smtp_password = ?, caldav_password = ? WHERE id = 1")
                .bind(&smtp_ct)
                .bind(&caldav_ct)
                .execute(&pool)
                .await
                .expect("set passwords");
            let settings = get_settings_inner(&pool).await.expect("settings");

            assert_eq!(
                select_password_field(&settings, "smtp_password").unwrap(),
                "smtp-secret"
            );
            assert_eq!(
                select_password_field(&settings, "caldav_password").unwrap(),
                "caldav-secret"
            );
            // Any other field name (even a real settings column) is rejected.
            assert!(select_password_field(&settings, "organizer_email").is_err());
            assert!(select_password_field(&settings, "bogus").is_err());
        });
    }

    #[test]
    fn update_setting_rejects_invalid_organizer_email_in_du_form() {
        block_on(async {
            let pool = mem_pool().await;

            let result = update_setting_inner(&pool, "organizer_email", "ohne-at".into()).await;
            match result {
                Err(AppError::Other(msg)) => {
                    assert_eq!(msg, "Ungültige E-Mail-Adresse -- bitte prüfe das Format")
                }
                other => panic!("expected AppError::Other, got {other:?}"),
            }
        });
    }

    #[test]
    fn update_setting_encrypts_password_fields() {
        use sqlx::Row;
        block_on(async {
            let pool = mem_pool().await;

            update_setting_inner(&pool, "smtp_password", "geheim".into())
                .await
                .expect("update smtp_password");
            update_setting_inner(&pool, "caldav_password", "geheim".into())
                .await
                .expect("update caldav_password");
            // Gegenprobe: the generic text-field arm must NOT have started
            // encrypting non-password fields.
            update_setting_inner(&pool, "band_name", "Testband".into())
                .await
                .expect("update band_name");

            let row = sqlx::query(
                "SELECT smtp_password, caldav_password, band_name FROM settings WHERE id = 1",
            )
            .fetch_one(&pool)
            .await
            .expect("fetch raw row");
            let smtp_raw: String = row.get("smtp_password");
            let caldav_raw: String = row.get("caldav_password");
            let band_name_raw: String = row.get("band_name");

            assert!(
                smtp_raw.starts_with(crate::crypto::ENC_PREFIX),
                "smtp_password must be stored as ciphertext: {}",
                smtp_raw
            );
            assert_ne!(smtp_raw, "geheim");
            assert!(
                caldav_raw.starts_with(crate::crypto::ENC_PREFIX),
                "caldav_password must be stored as ciphertext: {}",
                caldav_raw
            );
            assert_ne!(caldav_raw, "geheim");
            assert_eq!(
                band_name_raw, "Testband",
                "band_name must remain plaintext -- the generic arm must not encrypt it"
            );
        });
    }

    #[test]
    fn update_setting_keeps_empty_password_empty() {
        block_on(async {
            let pool = mem_pool().await;

            update_setting_inner(&pool, "caldav_password", "".into())
                .await
                .expect("update caldav_password to empty");

            let raw: String =
                sqlx::query_scalar("SELECT caldav_password FROM settings WHERE id = 1")
                    .fetch_one(&pool)
                    .await
                    .expect("fetch raw column");

            assert_eq!(
                raw, "",
                "an empty password value must stay exactly empty, never enc:v1: (D-11a)"
            );
        });
    }

    #[test]
    fn select_password_field_reports_unreadable_value() {
        block_on(async {
            let pool = mem_pool().await;
            let corrupt = format!("{}not-valid-base64!!!", crate::crypto::ENC_PREFIX);
            sqlx::query("UPDATE settings SET smtp_password = ? WHERE id = 1")
                .bind(&corrupt)
                .execute(&pool)
                .await
                .expect("set corrupt smtp_password");

            let settings = get_settings_inner(&pool).await.expect("settings");
            let result = select_password_field(&settings, "smtp_password");
            assert!(result.is_err());
            let msg = result.unwrap_err().to_string();
            assert!(
                msg.contains("nicht lesbar"),
                "error message must explain unreadability: {}",
                msg
            );

            // D-10: the ciphertext column must never be overwritten by a
            // failed read.
            let raw: String = sqlx::query_scalar("SELECT smtp_password FROM settings WHERE id = 1")
                .fetch_one(&pool)
                .await
                .expect("fetch raw column");
            assert_eq!(
                raw, corrupt,
                "a failed decrypt must never mutate the stored ciphertext"
            );
        });
    }

    #[test]
    fn send_test_email_decrypts_stored_password() {
        let ciphertext = crate::crypto::encrypt_secret("smtp-geheim").expect("encrypt");
        assert_eq!(
            smtp_password_for_send(&ciphertext).expect("decrypt should succeed"),
            "smtp-geheim"
        );

        // An empty stored value is the "no password configured" case -- must
        // still be rejected, even though the production value is normally a
        // ciphertext.
        assert!(smtp_password_for_send("").is_err());

        // A corrupt ciphertext must report "nicht lesbar", never Ok("").
        let corrupt = format!("{}not-valid-base64!!!", crate::crypto::ENC_PREFIX);
        let result = smtp_password_for_send(&corrupt);
        assert!(result.is_err());
        let msg = result.unwrap_err().to_string();
        assert!(
            msg.contains("nicht lesbar"),
            "unreadable stored password must be reported, not silently emptied: {}",
            msg
        );
    }

    /// MAIL-09: Prepare a settings row that passes the field validation of
    /// `send_test_email_inner`, so the failure under test comes from build_mailer.
    async fn prepare_test_mail_row(pool: &sqlx::SqlitePool, password: &str, encryption: &str) {
        sqlx::query(
            "UPDATE settings SET smtp_host = 'smtp.example.com', smtp_user = 'user',              smtp_password = ?, smtp_encryption = ?, organizer_email = 'band@example.com',              organizer_name = 'Band' WHERE id = 1",
        )
        .bind(password)
        .bind(encryption)
        .execute(pool)
        .await
        .expect("prepare settings row");
    }

    #[test]
    fn mail09_test_email_unknown_encryption_uses_build_mailer_error() {
        // The old duplicated wording was identical to build_mailer's, so the
        // behavior alone cannot tell the two apart: pin the structure as well --
        // send_test_email_inner must delegate and must not build a transport itself.
        let src = include_str!("settings.rs");
        let start = src
            .find("pub(crate) async fn send_test_email_inner")
            .expect("inner fn present");
        let end = src
            .find("/// CRED-02: maximum accepted logo size")
            .expect("end marker present");
        let body = &src[start..end];
        assert!(
            body.contains("build_mailer("),
            "send_test_email_inner must delegate to build_mailer"
        );
        assert!(
            !body.contains("AsyncSmtpTransport"),
            "no SMTP transport may be constructed in settings.rs any more"
        );

        block_on(async {
            let pool = mem_pool().await;
            let pw = crate::crypto::encrypt_secret("smtp-geheim").expect("encrypt");
            prepare_test_mail_row(&pool, &pw, "garbage").await;

            let settings = get_settings_inner(&pool).await.expect("settings");
            let Err(err) = crate::commands::mail::build_mailer(&settings) else {
                panic!("build_mailer must reject unknown encryption");
            };
            let expected = err.to_string();
            assert!(expected.contains("Unbekannte SMTP-Verschlüsselung"));

            let err = send_test_email_inner(&pool, "empfaenger@example.com")
                .await
                .expect_err("unknown encryption must be rejected before any send");
            assert_eq!(err.to_string(), expected);
        });
    }

    /// Typed `From:` header of a built message as (display name, address).
    fn int06_from_mailbox(msg: &lettre::Message) -> Option<(Option<String>, String)> {
        let h = msg.headers().get::<lettre::message::header::From>()?;
        let boxes: lettre::message::Mailboxes = h.into();
        boxes
            .iter()
            .next()
            .map(|b| (b.name.clone(), b.email.to_string()))
    }

    /// Name classes that broke the free-text mailbox parse (see mail.rs INT-06).
    const INT06_NAMES: [&str; 7] = [
        "Müller, Hans",
        "Hans (Gitarre)",
        "A@B",
        "Re: Band",
        "a;b",
        "Say \"Hi\"",
        "Müller, Hans (Bass) \"Mü\": a;b@c",
    ];

    /// The test mail goes out with the organizer name as typed (INT-06, D-14).
    #[test]
    fn int06_test_mail_organizer_name_special_chars() {
        block_on(async {
            let pool = mem_pool().await;
            let mut settings = get_settings_inner(&pool).await.expect("settings");
            settings.organizer_email = "band@example.com".to_string();
            for name in INT06_NAMES {
                settings.organizer_name = name.to_string();

                let msg = build_test_mail(&settings, "empf@example.com")
                    .unwrap_or_else(|e| panic!("organizer name {name:?} must build: {e}"));

                assert_eq!(
                    int06_from_mailbox(&msg),
                    Some((Some(name.to_string()), "band@example.com".to_string())),
                    "typed From: header must carry the exact name {name:?}"
                );
                let to: Vec<String> = msg.envelope().to().iter().map(|a| a.to_string()).collect();
                assert_eq!(to, vec!["empf@example.com".to_string()]);
            }
        });
    }

    #[test]
    fn int06_test_mail_empty_organizer_name() {
        block_on(async {
            let pool = mem_pool().await;
            let mut settings = get_settings_inner(&pool).await.expect("settings");
            settings.organizer_email = "band@example.com".to_string();
            for name in ["", "   "] {
                settings.organizer_name = name.to_string();

                let msg = build_test_mail(&settings, "empf@example.com").expect("builds");

                assert_eq!(
                    int06_from_mailbox(&msg),
                    Some((None, "band@example.com".to_string())),
                    "blank organizer name {name:?} must give a From without display name"
                );
            }
        });
    }

    #[test]
    fn mail09_undecryptable_password_leaves_row_unchanged() {
        block_on(async {
            let pool = mem_pool().await;
            let corrupt = format!("{}not-valid-base64!!!", crate::crypto::ENC_PREFIX);
            prepare_test_mail_row(&pool, &corrupt, "SSL").await;

            let err = send_test_email_inner(&pool, "empfaenger@example.com")
                .await
                .expect_err("unreadable password must yield an error");
            assert!(
                err.to_string().contains("nicht lesbar"),
                "unreadable stored password must be reported: {}",
                err
            );

            // Phase-4 D-10: the failed test mail must not touch the settings row.
            let raw: String = sqlx::query_scalar("SELECT smtp_password FROM settings WHERE id = 1")
                .fetch_one(&pool)
                .await
                .expect("fetch raw column");
            assert_eq!(raw, corrupt, "settings row must stay byte-identical");
        });
    }

    #[test]
    fn settings_public_never_serializes_plaintext_passwords() {
        block_on(async {
            let pool = mem_pool().await;
            let smtp_ct = crate::crypto::encrypt_secret("smtp-secret").expect("encrypt");
            sqlx::query("UPDATE settings SET smtp_password = ?, caldav_password = '' WHERE id = 1")
                .bind(&smtp_ct)
                .execute(&pool)
                .await
                .expect("set smtp password");

            let public: SettingsPublic = get_settings_inner(&pool).await.expect("settings").into();
            assert_eq!(
                public.smtp_password_state,
                crate::crypto::PasswordState::Set,
                "non-empty smtp password -> set"
            );
            assert_eq!(
                public.caldav_password_state,
                crate::crypto::PasswordState::Unset,
                "empty caldav password -> unset"
            );

            let json = serde_json::to_string(&public).expect("serialize");
            assert!(
                !json.contains("smtp-secret"),
                "plaintext secret must never be serialized: {}",
                json
            );
            assert!(
                !json.contains("\"smtp_password\"") && !json.contains("\"caldav_password\""),
                "no plaintext password keys may be present: {}",
                json
            );
            assert!(json.contains("\"smtp_password_state\":\"set\""));
            assert!(json.contains("\"caldav_password_state\":\"unset\""));
        });
    }

    #[test]
    fn settings_public_reports_unreadable_state() {
        block_on(async {
            let pool = mem_pool().await;
            let corrupt = format!("{}not-valid-base64!!!", crate::crypto::ENC_PREFIX);
            sqlx::query("UPDATE settings SET smtp_password = ?, caldav_password = '' WHERE id = 1")
                .bind(&corrupt)
                .execute(&pool)
                .await
                .expect("set corrupt smtp_password");

            let public: SettingsPublic = get_settings_inner(&pool).await.expect("settings").into();
            let json = serde_json::to_string(&public).expect("serialize");

            assert!(json.contains("\"smtp_password_state\":\"unreadable\""));
            assert!(json.contains("\"caldav_password_state\":\"unset\""));
            assert!(
                !json.contains(&corrupt),
                "the raw ciphertext must never be serialized to the renderer: {}",
                json
            );
        });
    }

    // ---------------------------------------------------------------------
    // PERS-06 / D-05: change_db_path self-copy no-op guard.
    // ---------------------------------------------------------------------

    #[test]
    fn is_self_copy_same_path_is_true() {
        let path = std::path::PathBuf::from("C:/data/bandcal.sqlite");
        assert!(is_self_copy(&path, &path));
    }

    #[test]
    fn is_self_copy_different_paths_is_false() {
        let a = std::path::PathBuf::from("C:/data/bandcal.sqlite");
        let b = std::path::PathBuf::from("D:/other/bandcal.sqlite");
        assert!(!is_self_copy(&a, &b));
    }

    // ---------------------------------------------------------------------
    // PERS-04/D-18/D-20a: the three remaining db.close() sites
    // (finish_db_path_change/import_database/reset_db_path) -- post-close
    // failures must ALWAYS force a restart, never surface as Err.
    // ---------------------------------------------------------------------

    #[test]
    fn part_path_for_appends_to_file_name() {
        let target = std::path::PathBuf::from(r"C:\data\bandcal.sqlite");
        assert_eq!(
            part_path_for(&target),
            std::path::PathBuf::from(r"C:\data\bandcal.sqlite.part"),
            "must append .part to the file NAME, not replace the extension"
        );
    }

    #[test]
    fn promote_part_file_removes_leftover_on_rename_failure() {
        let dir = std::env::temp_dir().join(format!(
            "bandcal_test_promote_part_fail_{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("create dir");

        let part_path = dir.join("bandcal.sqlite.part");
        std::fs::write(&part_path, b"snapshot").expect("write part file");

        // A directory at the target path makes std::fs::rename fail
        // reliably on Windows -- models the Pitfall-4 sharing-violation
        // failure mode without a sleep/retry workaround.
        let target = dir.join("target-is-a-dir");
        std::fs::create_dir_all(&target).expect("create dir at target path");

        let result = promote_part_file(&part_path, &target);

        match result {
            Err(PostCloseError::RenameFailed { .. }) => {}
            other => panic!("expected RenameFailed, got {:?}", other),
        }
        assert!(
            !part_path.exists(),
            ".part leftover must be removed on rename failure"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finish_db_path_change_restarts_on_post_close_failure() {
        let rename_err = PostCloseError::RenameFailed {
            path: std::path::PathBuf::from(r"D:\band\bandcal.sqlite"),
            source: std::io::Error::new(std::io::ErrorKind::PermissionDenied, "locked"),
        };
        match classify_path_change_result(Err(rename_err)) {
            PathChangeOutcome::MustRestart { message } => {
                assert!(
                    message.contains(r"D:\band\bandcal.sqlite"),
                    "message must contain the path: {}",
                    message
                );
            }
            other => panic!("expected MustRestart, got {:?}", other),
        }

        let config_err = PostCloseError::ConfigWriteFailed {
            message: "Festplatte voll".to_string(),
        };
        match classify_path_change_result(Err(config_err)) {
            PathChangeOutcome::MustRestart { message } => {
                assert!(
                    message.contains("Festplatte voll"),
                    "message must contain the underlying error text: {}",
                    message
                );
            }
            other => panic!("expected MustRestart, got {:?}", other),
        }

        // Core assertion: there is no input that silently classifies as Done.
        let copy_err = PostCloseError::CopyFailed {
            path: std::path::PathBuf::from("C:/does/not/matter.sqlite"),
            message: "Platte voll".to_string(),
        };
        match classify_path_change_result(Err(copy_err)) {
            PathChangeOutcome::MustRestart { message } => {
                assert!(!message.is_empty(), "restart message must not be empty");
            }
            PathChangeOutcome::Done => panic!("Err must never classify as Done"),
        }

        match classify_path_change_result(Ok(())) {
            PathChangeOutcome::Done => {}
            other => panic!("Ok(()) must classify as Done, got {:?}", other),
        }
    }

    // ---------------------------------------------------------------------
    // PERS-02/PERS-04/PERS-11: factory reset filesystem seam (D-15/D-16/
    // D-17/D-18/D-20a).
    // ---------------------------------------------------------------------

    #[test]
    fn is_custom_db_path_recognises_default_location() {
        let data_dir = std::path::PathBuf::from(r"C:\Users\Test\AppData\Roaming\bandcal");
        let default_db = data_dir.join("bandcal.sqlite");
        assert!(
            !is_custom_db_path(&default_db, &data_dir),
            "the default location must not be classified as a custom DB"
        );

        let custom = std::path::PathBuf::from(r"\\nas\band\bandcal.sqlite");
        assert!(
            is_custom_db_path(&custom, &data_dir),
            "a UNC path must be classified as a custom DB"
        );
    }

    #[test]
    fn factory_reset_deletes_custom_db_before_app_data_dir() {
        let data_dir =
            std::env::temp_dir().join(format!("bandcal_test_reset_data_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&data_dir).expect("create data_dir");
        std::fs::write(data_dir.join("marker.txt"), b"x").expect("write marker");

        let custom_dir = std::env::temp_dir().join(format!(
            "bandcal_test_reset_custom_{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&custom_dir).expect("create custom dir");
        let custom_db = custom_dir.join("bandcal.sqlite");
        std::fs::write(&custom_db, b"db").expect("write custom db");
        let wal = custom_dir.join("bandcal.sqlite-wal");
        let shm = custom_dir.join("bandcal.sqlite-shm");
        std::fs::write(&wal, b"wal").expect("write wal");
        std::fs::write(&shm, b"shm").expect("write shm");

        let result = perform_factory_reset_fs(&data_dir, Some(&custom_db));

        assert!(result.is_ok(), "expected Ok, got {:?}", result.err());
        assert!(!custom_db.exists(), "custom DB must be deleted");
        assert!(!wal.exists(), "-wal sibling must be deleted");
        assert!(!shm.exists(), "-shm sibling must be deleted");
        assert!(!data_dir.exists(), "data_dir must be deleted");

        let _ = std::fs::remove_dir_all(&custom_dir);
    }

    #[test]
    fn factory_reset_aborts_on_custom_db_delete_failure() {
        let data_dir = std::env::temp_dir().join(format!(
            "bandcal_test_reset_abort_data_{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&data_dir).expect("create data_dir");
        std::fs::write(data_dir.join("marker.txt"), b"x").expect("write marker");

        let custom_dir = std::env::temp_dir().join(format!(
            "bandcal_test_reset_abort_custom_{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&custom_dir).expect("create custom dir");
        // A directory at the "custom db" path makes `remove_file` fail
        // reliably on Windows -- models the Pitfall-4 sharing-violation
        // failure mode without a sleep/retry workaround.
        let custom_db = custom_dir.join("bandcal.sqlite");
        std::fs::create_dir_all(&custom_db).expect("create dir at custom db path");

        let result = perform_factory_reset_fs(&data_dir, Some(&custom_db));

        match result {
            Err(FactoryResetFsError::CustomDbDeleteFailed { path, .. }) => {
                assert_eq!(path, custom_db);
            }
            other => panic!("expected CustomDbDeleteFailed, got {:?}", other),
        }

        // D-16 core assertion: nothing else was touched on abort.
        assert!(data_dir.exists(), "data_dir must be untouched on abort");
        assert!(data_dir.join("marker.txt").exists());
        assert!(custom_db.exists(), "custom db path must be untouched");

        let _ = std::fs::remove_dir_all(&data_dir);
        let _ = std::fs::remove_dir_all(&custom_dir);
    }

    #[test]
    fn factory_reset_without_custom_flag_keeps_custom_db() {
        let data_dir = std::env::temp_dir().join(format!(
            "bandcal_test_reset_nocustom_data_{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&data_dir).expect("create data_dir");
        std::fs::write(data_dir.join("marker.txt"), b"x").expect("write marker");

        let custom_dir = std::env::temp_dir().join(format!(
            "bandcal_test_reset_nocustom_custom_{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&custom_dir).expect("create custom dir");
        let custom_db = custom_dir.join("bandcal.sqlite");
        std::fs::write(&custom_db, b"db").expect("write custom db");

        let result = perform_factory_reset_fs(&data_dir, None);

        assert!(result.is_ok(), "expected Ok, got {:?}", result.err());
        assert!(!data_dir.exists(), "data_dir must still be deleted");
        assert!(
            custom_db.exists(),
            "D-15: without the flag, the custom DB stays untouched"
        );

        let _ = std::fs::remove_dir_all(&custom_dir);
    }

    // --- SEC-09: Werksreset mit Sicherungen ---

    /// Daten- und Datenbankordner in einem Temp-Ordner; die eigene Datenbank
    /// heißt bewusst nicht `bandcal.sqlite`.
    struct ResetDirs {
        _dir: crate::logging::log_scan::TempDir,
        data: std::path::PathBuf,
        shared: std::path::PathBuf,
        db: std::path::PathBuf,
    }

    impl ResetDirs {
        fn new() -> Self {
            let dir = crate::logging::log_scan::TempDir::new("sec09");
            let data = dir.path().join("daten");
            let shared = dir.path().join("band");
            std::fs::create_dir_all(&data).expect("data_dir");
            std::fs::create_dir_all(&shared).expect("shared");
            std::fs::write(data.join("marker.txt"), b"x").expect("marker");
            let db = shared.join("band.sqlite");
            std::fs::write(&db, b"db").expect("db");
            ResetDirs {
                _dir: dir,
                data,
                shared,
                db,
            }
        }

        fn write(&self, names: &[&str]) {
            for name in names {
                std::fs::write(self.shared.join(name), b"x").expect(name);
            }
        }

        fn entries(&self) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(&self.shared)
                .expect("read shared")
                .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    /// Jeder Name, den BandCal neben `band.sqlite` vergibt.
    const MANAGED: [&str; 10] = [
        "band.pre-0.4.bak.sqlite",
        "band.pre-0.4.bak.sqlite.part",
        "band.pre-0.4.bak.sqlite.part-journal",
        "band.pre-0.4.bak.sqlite.part-shm",
        "band.pre-0.4.bak.sqlite.part-wal",
        "band.sqlite.bak-20260101-120000",
        "band.sqlite.part",
        "band.sqlite.part-journal",
        "band.sqlite.part-shm",
        "band.sqlite.part-wal",
    ];

    /// Ähnlich benannt, aber nicht von BandCal für diese Datenbank.
    const FOREIGN: [&str; 10] = [
        "Band Fotos.zip",
        "band.sqlite.bak-20260101",
        "band.sqlite.bak-20260101-120000.txt",
        "band.sqlite.bak-2026010a-120000",
        "band.sqlite.part-alt",
        "band.sqlite.partial",
        "bandcal.sqlite.bak-20260101-120000",
        "bandcal.sqlite.part",
        "xband.sqlite.part",
        "band.pre-0.4.bak.sqlite.txt",
    ];

    /// Ein Ordner mit erlaubtem Namen.
    const MANAGED_NAME_DIR: &str = "band.sqlite.bak-20260101-130000";

    fn filled_dirs() -> ResetDirs {
        let dirs = ResetDirs::new();
        dirs.write(&MANAGED);
        dirs.write(&FOREIGN);
        std::fs::create_dir(dirs.shared.join(MANAGED_NAME_DIR)).expect("dir");
        dirs
    }

    fn sorted(names: &[&str]) -> Vec<String> {
        let mut names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
        names.sort();
        names
    }

    #[test]
    fn sec09_checkbox_deletes_managed_files() {
        let dirs = filled_dirs();
        perform_factory_reset_fs(&dirs.data, Some(&dirs.db)).expect("reset");
        let mut kept = FOREIGN.to_vec();
        kept.push(MANAGED_NAME_DIR);
        assert_eq!(dirs.entries(), sorted(&kept));
        assert!(!dirs.data.exists());

        let dirs = filled_dirs();
        let before = dirs.entries();
        perform_factory_reset_fs(&dirs.data, None).expect("reset");
        assert_eq!(dirs.entries(), before);
        assert!(dirs.db.exists());
        assert!(!dirs.data.exists());
    }

    /// Windows unterscheidet die Schreibweise von Dateinamen nicht.
    #[cfg(windows)]
    #[test]
    fn sec09_names_match_case_insensitively() {
        let dirs = ResetDirs::new();
        dirs.write(&["BAND.SQLITE.BAK-20260101-120000", "Band.Sqlite.Part"]);
        perform_factory_reset_fs(&dirs.data, Some(&dirs.db)).expect("reset");
        assert!(dirs.entries().is_empty(), "{:?}", dirs.entries());
    }

    #[test]
    fn sec09_preview_matches_deletion() {
        let dirs = filled_dirs();
        let preview = reset_files_preview(&dirs.db, None, &dirs.data).expect("preview");
        assert_eq!(
            preview.custom_db_path,
            Some(dirs.db.to_string_lossy().into_owned())
        );
        assert_eq!(preview.files, sorted(&MANAGED));

        let before = dirs.entries();
        perform_factory_reset_fs(&dirs.data, Some(&dirs.db)).expect("reset");
        let after = dirs.entries();
        let deleted: Vec<String> = before
            .into_iter()
            .filter(|name| !after.contains(name) && name != "band.sqlite")
            .collect();
        assert_eq!(deleted, preview.files);

        // Ohne eigene Datenbank gibt es kein Häkchen; die Sicherung im
        // App-Datenordner wird trotzdem genannt.
        let dirs = ResetDirs::new();
        std::fs::write(dirs.data.join("bandcal.sqlite.bak-20260101-120000"), b"x").expect("backup");
        let preview = reset_files_preview(&dirs.data.join("bandcal.sqlite"), None, &dirs.data)
            .expect("preview");
        assert_eq!(preview.custom_db_path, None);
        assert!(preview.files.is_empty());
        assert_eq!(
            preview.data_dir_backups,
            ["bandcal.sqlite.bak-20260101-120000"]
        );
    }

    /// Automatische Sicherungen, die BandCal im App-Datenordner anlegt.
    const DATA_DIR_BACKUPS: [&str; 3] = [
        "bandcal.pre-0.4.bak.sqlite",
        "bandcal.sqlite.bak-20260101-120000",
        "bandcal.sqlite.bak-20260201-120000",
    ];

    /// CR-B1: der App-Datenordner verschwindet immer. Die Vorschau nennt, was
    /// darin erhalten scheinen könnte, in jedem der vier Fälle.
    #[test]
    fn sec09_preview_names_data_dir_losses() {
        let dirs = ResetDirs::new();
        let default_db = dirs.data.join("bandcal.sqlite");
        let inner = dirs.data.join("eigene");
        std::fs::create_dir_all(&inner).expect("Ordner");
        let inner_db = inner.join("band.sqlite");
        for path in [&default_db, &inner_db] {
            std::fs::write(path, b"db").expect("db");
        }
        for name in DATA_DIR_BACKUPS.iter().chain(&[
            "config.json",
            "bandcal.sqlite.bak-alt",
            "bandcal.sqlite.part",
        ]) {
            std::fs::write(dirs.data.join(name), b"x").expect(name);
        }
        std::fs::create_dir(dirs.data.join("bandcal.sqlite.bak-20260301-120000")).expect("dir");

        let previous = Some(default_db.to_string_lossy().into_owned());
        // Dieselbe Datei, anders geschrieben.
        let respelled = inner.join("..").join("bandcal.sqlite");
        let cases = [
            ("eigene DB außerhalb", &dirs.db, None, &previous),
            ("eigene DB darin", &inner_db, None, &previous),
            ("Standard", &default_db, None, &None),
            ("Ausweichmodus", &default_db, Some(&dirs.db), &None),
            ("andere Schreibweise", &respelled, None, &None),
        ];
        for (case, used, fallback, expected) in cases {
            let preview =
                reset_files_preview(used, fallback.map(|p| p.as_path()), &dirs.data).expect(case);
            assert_eq!(&preview.previous_db_path, expected, "{case}");
            assert_eq!(preview.data_dir_backups, DATA_DIR_BACKUPS, "{case}");
        }

        let preview = reset_files_preview(&dirs.db, None, &dirs.data).expect("preview");
        let json = serde_json::to_value(&preview).expect("json");
        assert_eq!(json["previousDbPath"], serde_json::json!(previous));
        assert_eq!(json["dataDirBackups"], serde_json::json!(DATA_DIR_BACKUPS));

        // Alles Genannte entfernt der Reset auch ohne Häkchen, die Datenbank in
        // Benutzung bleibt.
        let mut named: Vec<std::path::PathBuf> = preview
            .data_dir_backups
            .iter()
            .map(|name| dirs.data.join(name))
            .collect();
        named.push(preview.previous_db_path.expect("previous").into());
        assert!(named.iter().all(|path| path.is_file()), "{named:?}");
        perform_factory_reset_fs(&dirs.data, None).expect("reset");
        assert!(named.iter().all(|path| !path.exists()), "{named:?}");
        assert!(dirs.db.exists());
    }

    /// Ohne alte Datenbank und Sicherungen wird nichts genannt.
    #[test]
    fn sec09_preview_of_clean_data_dir_names_nothing() {
        let dirs = ResetDirs::new();
        let preview = reset_files_preview(&dirs.db, None, &dirs.data).expect("preview");
        assert_eq!(preview.previous_db_path, None);
        assert!(preview.data_dir_backups.is_empty());
    }

    /// Offen ohne Löschfreigabe: `remove_file` scheitert, solange der Handle lebt.
    #[cfg(windows)]
    fn locked(path: &std::path::Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(path)
            .expect("Datei sperren")
    }

    #[cfg(windows)]
    #[test]
    fn sec09_open_log_does_not_block_reset() {
        use std::os::windows::fs::OpenOptionsExt;

        let dirs = ResetDirs::new();
        let exe_dir = dirs.shared.join("programm");
        std::fs::create_dir_all(&exe_dir).expect("exe_dir");
        let slot = std::sync::OnceLock::new();
        let (_, logger) = crate::logging::open_app_log(&dirs.data, &exe_dir, &slot)
            .expect("Log öffnen")
            .into_log();
        logger.log(
            &log::Record::builder()
                .level(log::Level::Error)
                .target("bandcal_lib")
                .args(format_args!("Zeile vor dem Reset"))
                .build(),
        );
        logger.flush();
        let log_file = dirs.data.join("logs").join("bandcal.log");
        let text = std::fs::read_to_string(&log_file).expect("Log lesen");
        assert!(text.contains("Zeile vor dem Reset"), "{text}");
        // Beleg, dass der Handle offen ist: ein exklusives Öffnen scheitert.
        assert!(std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&log_file)
            .is_err());

        let left = perform_factory_reset_fs(&dirs.data, None).expect("reset");
        assert!(left.is_empty(), "{left:?}");
        assert!(!dirs.data.exists());

        let _again =
            crate::logging::open_app_log(&dirs.data, &exe_dir, &std::sync::OnceLock::new())
                .expect("Log erneut öffnen");
        assert!(log_file.is_file());
        drop(logger);
    }

    #[cfg(windows)]
    #[test]
    fn sec09_locked_backup_is_reported() {
        let dirs = filled_dirs();
        let backup = dirs.shared.join("band.sqlite.bak-20260101-120000");
        let handle = locked(&backup);

        let left = perform_factory_reset_fs(&dirs.data, Some(&dirs.db)).expect("reset");

        assert_eq!(left, [backup.display().to_string()]);
        let mut kept = FOREIGN.to_vec();
        kept.extend([MANAGED_NAME_DIR, "band.sqlite.bak-20260101-120000"]);
        assert_eq!(dirs.entries(), sorted(&kept));
        assert!(!dirs.data.exists());
        drop(handle);
    }

    /// Ein liegen gebliebenes `-wal` enthält Daten der Datenbank.
    #[cfg(windows)]
    #[test]
    fn sec09_locked_wal_sibling_is_reported() {
        let dirs = ResetDirs::new();
        dirs.write(&["band.sqlite-wal"]);
        let wal = dirs.shared.join("band.sqlite-wal");
        let handle = locked(&wal);

        let left = perform_factory_reset_fs(&dirs.data, Some(&dirs.db)).expect("reset");

        assert_eq!(left, [wal.display().to_string()]);
        drop(handle);
    }

    /// Ein weggefallenes Laufwerk meldet dasselbe `NotFound` wie eine fehlende
    /// Datei. Dann darf nichts gelöscht werden.
    #[test]
    fn sec09_unreachable_folder_aborts_before_deleting() {
        let dirs = ResetDirs::new();
        let mut unreachable = vec![dirs.shared.join("fehlt").join("band.sqlite")];
        // Echte Fehlercodes: fehlende Freigabe und fehlendes Laufwerk.
        #[cfg(windows)]
        {
            let share = uuid::Uuid::new_v4();
            unreachable.push(format!(r"\\localhost\bandcal-{share}\band.sqlite").into());
            let letter = ('D'..='Z')
                .rev()
                .find(|l| std::fs::metadata(format!(r"{l}:\")).is_err())
                .expect("freier Laufwerksbuchstabe");
            unreachable.push(format!(r"{letter}:\band\band.sqlite").into());
        }
        let config = crate::config::config_path(&dirs.data);
        std::fs::write(&config, b"{\"db_path\":\"Z:/band.sqlite\"}").expect("config");
        let before = std::fs::read(&config).expect("config lesen");

        for db in &unreachable {
            let result = perform_factory_reset_fs(&dirs.data, Some(db)).map(|_| ());

            match classify_reset_result(result) {
                ResetOutcome::AbortNothingDeleted { message } => {
                    for needle in [
                        "nicht erreichbar",
                        "Es wurden keine Daten gelöscht",
                        "ohne Häkchen",
                        "Mit Standard-Datenbank arbeiten",
                    ] {
                        assert!(message.contains(needle), "{needle}: {message}");
                    }
                }
                other => panic!("{}: {other:?}", db.display()),
            }
            assert_eq!(std::fs::read(&config).expect("config bleibt"), before);
            assert!(dirs.data.join("marker.txt").exists());
        }
    }

    /// Gegenprobe: Ordner erreichbar, nur die Datenbankdatei fehlt.
    #[test]
    fn sec09_missing_database_in_reachable_folder_counts_as_gone() {
        let dirs = ResetDirs::new();
        std::fs::remove_file(&dirs.db).expect("db entfernen");
        dirs.write(&["band.sqlite.bak-20260101-120000"]);

        let left = perform_factory_reset_fs(&dirs.data, Some(&dirs.db)).expect("reset");

        assert!(left.is_empty(), "{left:?}");
        assert!(dirs.entries().is_empty(), "{:?}", dirs.entries());
        assert!(!dirs.data.exists());
    }

    /// Scheitert danach der App-Datenordner, gehen die Reste nicht verloren.
    #[cfg(windows)]
    #[test]
    fn sec09_leftovers_survive_data_dir_failure() {
        let dirs = filled_dirs();
        let backup = dirs.shared.join("band.sqlite.bak-20260101-120000");
        let backup_handle = locked(&backup);
        let marker_handle = locked(&dirs.data.join("marker.txt"));

        match perform_factory_reset_fs(&dirs.data, Some(&dirs.db)) {
            Err(FactoryResetFsError::AppDataDirDeleteFailed { source, .. }) => {
                let text = source.to_string();
                assert!(text.contains(&backup.display().to_string()), "{text}");
            }
            other => panic!("expected AppDataDirDeleteFailed, got {:?}", other),
        }
        drop((backup_handle, marker_handle));
    }

    #[test]
    fn sec09_custom_db_failure_deletes_nothing() {
        let dirs = filled_dirs();
        std::fs::remove_file(&dirs.db).expect("db entfernen");
        // Ein Ordner am Platz der Datenbank lässt `remove_file` scheitern.
        std::fs::create_dir(&dirs.db).expect("Ordner");
        let before = dirs.entries();

        let result = perform_factory_reset_fs(&dirs.data, Some(&dirs.db));

        assert!(matches!(
            result,
            Err(FactoryResetFsError::CustomDbDeleteFailed { .. })
        ));
        assert_eq!(dirs.entries(), before);
        assert!(dirs.data.join("marker.txt").exists());
    }

    #[test]
    fn sec09_confirmed_gone_needs_a_readable_folder() {
        let dirs = ResetDirs::new();
        assert!(confirmed_gone(&dirs.shared.join("fehlt.sqlite")));
        assert!(!confirmed_gone(
            &dirs.shared.join("fehlt").join("band.sqlite")
        ));
        assert!(!confirmed_gone(&dirs.db));
    }

    /// D-19: die alten Logs neben der EXE, sonst nichts.
    #[test]
    fn sec09_report_removes_legacy_logs() {
        let dirs = ResetDirs::new();
        dirs.write(&["bandcal.log", "bandcal.log.old", "anderes.log"]);

        let report = finish_factory_reset(vec!["rest".to_string()], Some(&dirs.shared));

        assert_eq!(report.not_deleted, ["rest"]);
        assert_eq!(dirs.entries(), sorted(&["anderes.log", "band.sqlite"]));
        assert_eq!(
            serde_json::to_value(&report).expect("json"),
            serde_json::json!({ "notDeleted": ["rest"] })
        );
    }

    #[test]
    fn sec09_fallback_mode_reports_configured_db() {
        let dirs = filled_dirs();
        let default_db = dirs.data.join("bandcal.sqlite");
        let text = |p: &std::path::Path| p.to_string_lossy().into_owned();

        let preview =
            reset_files_preview(&default_db, Some(&dirs.db), &dirs.data).expect("preview");
        assert_eq!(preview.fallback_db_path, Some(text(&dirs.db)));
        assert_eq!(preview.custom_db_path, None);
        assert!(preview.files.is_empty());
        assert!(!preview.custom_db_in_data_dir);

        // Eine eigene Datenbank außerhalb ist nicht gekennzeichnet.
        let preview = reset_files_preview(&dirs.db, None, &dirs.data).expect("preview");
        assert!(!preview.custom_db_in_data_dir);
        assert_eq!(preview.fallback_db_path, None);

        // Im App-Datenordner: gekennzeichnet, ohne Liste.
        let inner = dirs.data.join("eigene");
        std::fs::create_dir_all(&inner).expect("Ordner");
        let inner_db = inner.join("band.sqlite");
        std::fs::write(&inner_db, b"db").expect("db");
        std::fs::write(inner.join("band.sqlite.part"), b"x").expect("part");
        let preview = reset_files_preview(&inner_db, None, &dirs.data).expect("preview");
        assert_eq!(preview.custom_db_path, Some(text(&inner_db)));
        assert!(preview.custom_db_in_data_dir);
        assert!(preview.files.is_empty());

        // Auch die unbenutzte Datenbank dort bliebe nicht erhalten.
        let lost = dirs.data.join("fehlt").join("band.sqlite");
        let preview = reset_files_preview(&default_db, Some(&lost), &dirs.data).expect("preview");
        assert_eq!(preview.fallback_db_path, None);
        assert_eq!(preview.custom_db_path, Some(text(&lost)));
        assert!(preview.custom_db_in_data_dir);

        // Ein Nachbarordner mit gleichem Namensanfang liegt nicht darin.
        let neighbour = dirs.data.with_file_name("daten2").join("band.sqlite");
        let preview =
            reset_files_preview(&default_db, Some(&neighbour), &dirs.data).expect("preview");
        assert_eq!(preview.fallback_db_path, Some(text(&neighbour)));

        // Windows: andere Schreibweise, gleicher Ordner.
        #[cfg(windows)]
        {
            let shouted = std::path::PathBuf::from(text(&lost).to_uppercase());
            let preview =
                reset_files_preview(&default_db, Some(&shouted), &dirs.data).expect("preview");
            assert!(preview.custom_db_in_data_dir);
        }
    }

    #[test]
    fn factory_reset_classifies_post_close_failure_as_must_restart() {
        let custom_err = FactoryResetFsError::CustomDbDeleteFailed {
            path: std::path::PathBuf::from(r"Z:\band\bandcal.sqlite"),
            source: std::io::Error::new(std::io::ErrorKind::PermissionDenied, "locked"),
        };
        match classify_reset_result(Err(custom_err)) {
            ResetOutcome::AbortNothingDeleted { message } => {
                assert!(
                    message.contains("Es wurden keine Daten gelöscht"),
                    "message must state that nothing was deleted: {}",
                    message
                );
                assert!(
                    message.contains(r"Z:\band\bandcal.sqlite"),
                    "message must contain the path: {}",
                    message
                );
            }
            other => panic!("expected AbortNothingDeleted, got {:?}", other),
        }

        let data_dir_err = FactoryResetFsError::AppDataDirDeleteFailed {
            path: std::path::PathBuf::from(r"C:\Users\Test\AppData\Roaming\bandcal"),
            source: std::io::Error::new(std::io::ErrorKind::PermissionDenied, "locked"),
        };
        match classify_reset_result(Err(data_dir_err)) {
            ResetOutcome::MustRestart { .. } => {}
            other => panic!(
                "AppDataDirDeleteFailed must classify as MustRestart, never as Err/Done, got {:?}",
                other
            ),
        }

        match classify_reset_result(Ok(())) {
            ResetOutcome::Done => {}
            other => panic!("Ok(()) must classify as Done, got {:?}", other),
        }
    }

    #[test]
    fn factory_reset_error_serialises_pool_closed_flag() {
        let alive = FactoryResetError::pool_alive("x");
        let alive_json = serde_json::to_value(&alive).expect("serialise pool_alive");
        assert_eq!(
            alive_json.get("message").and_then(|v| v.as_str()),
            Some("x")
        );
        assert_eq!(
            alive_json.get("poolClosed").and_then(|v| v.as_bool()),
            Some(false)
        );
        assert!(
            alive_json.get("pool_closed").is_none(),
            "must not serialise a snake_case field alongside the camelCase one"
        );

        let closed = FactoryResetError::pool_closed("y");
        let closed_json = serde_json::to_value(&closed).expect("serialise pool_closed");
        assert_eq!(
            closed_json.get("message").and_then(|v| v.as_str()),
            Some("y")
        );
        assert_eq!(
            closed_json.get("poolClosed").and_then(|v| v.as_bool()),
            Some(true)
        );
        assert!(closed_json.get("pool_closed").is_none());
    }

    // ---------------------------------------------------------------------
    // WR-04/CR-01: Zurücksetzen auf den Standardort -- eine dort
    // liegende, dem Prozess unbekannte Datenbank ueberlebt den Reset als
    // Sicherung.
    // ---------------------------------------------------------------------

    /// CR-01/WR-04: die Kopier-Tests brauchen einen echten dateibasierten
    /// Quell-Pool -- `VACUUM INTO` gegen einen In-Memory-Pool (`mem_pool()`)
    /// erzeugt auf diesem SQLite-Build nachweislich KEINE Zieldatei
    /// (`execute()` liefert `Ok` mit veraltetem `changes`/`last_insert_rowid`,
    /// aber die Datei entsteht nie -- geprueft sowohl mit gebundenem als auch
    /// mit literalem Parameter und einem frischen, unbenutzten
    /// `:memory:`-Pool). Die App oeffnet immer eine Datei, dieser Helfer
    /// bildet also den echten Pfad ab.
    async fn file_backed_pool(path: &std::path::Path) -> sqlx::SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(path)
                    .create_if_missing(true),
            )
            .await
            .expect("create file-backed pool");
        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .expect("migrations");
        pool
    }

    #[test]
    fn reset_restore_empty_target_leaves_no_backup() {
        block_on(async {
            let data_dir = std::env::temp_dir().join(format!(
                "bandcal_test_reset_default_empty_{}",
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(&data_dir).expect("create data_dir");
            let default_db = data_dir.join("bandcal.sqlite");
            let source_db = data_dir.join("source.sqlite");
            let pool = file_backed_pool(&source_db).await;

            backup_existing_default_db(&data_dir)
                .await
                .expect("backup_existing_default_db must succeed");
            let part = close_and_copy_db(&pool, &source_db, &default_db)
                .await
                .expect("close_and_copy_db must succeed");
            assert!(part.exists(), ".part snapshot must exist");

            promote_part_file(&part, &default_db).expect("promote must succeed");
            assert!(
                default_db.exists(),
                "bandcal.sqlite must exist after promote"
            );
            let len = std::fs::metadata(&default_db).expect("metadata").len();
            assert!(len > 0, "promoted db must not be empty");

            let backups = collect_backup_files(&data_dir).expect("collect backups");
            assert!(
                backups.is_empty(),
                "no backup may be created when the target did not exist: {:?}",
                backups
            );

            pool.close().await;
            let _ = std::fs::remove_dir_all(&data_dir);
        });
    }

    #[test]
    fn reset_restore_occupied_target_backs_up_old_content() {
        block_on(async {
            let data_dir = std::env::temp_dir().join(format!(
                "bandcal_test_reset_default_occupied_{}",
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(&data_dir).expect("create data_dir");
            let default_db = data_dir.join("bandcal.sqlite");
            // Bewusst kein gueltiges SQLite -- die Datei wird nie geoeffnet,
            // nur kopiert und ueberschrieben; genau das macht die
            // Byte-Assertion unten aussagekraeftig.
            std::fs::write(&default_db, b"ALTBESTAND").expect("write old target content");

            let source_db = data_dir.join("source.sqlite");
            let pool = file_backed_pool(&source_db).await;

            backup_existing_default_db(&data_dir)
                .await
                .expect("backup_existing_default_db must succeed");
            let part = close_and_copy_db(&pool, &source_db, &default_db)
                .await
                .expect("close_and_copy_db must succeed");

            let backups = collect_backup_files(&data_dir).expect("collect backups");
            assert_eq!(
                backups.len(),
                1,
                "exactly one backup of the pre-existing target must exist: {:?}",
                backups
            );
            let (backup_path, _suffix, _len) = &backups[0];
            let backup_file_name = backup_path
                .file_name()
                .and_then(|n| n.to_str())
                .expect("file name");
            assert!(
                backup_timestamp_suffix(backup_file_name).is_some(),
                "backup file name must match the BACKUP_PREFIX scheme recognised by list_backups/restore_backup"
            );
            let backup_content = std::fs::read(backup_path).expect("read backup content");
            assert_eq!(
                backup_content, b"ALTBESTAND",
                "backup must carry the OLD content byte-for-byte"
            );

            // Negativkontrolle: der Promote hat tatsaechlich ueberschrieben --
            // die Sicherung ist das Einzige, was den alten Stand noch traegt.
            promote_part_file(&part, &default_db).expect("promote must succeed");
            let promoted_content = std::fs::read(&default_db).expect("read promoted content");
            assert_ne!(
                promoted_content, b"ALTBESTAND",
                "promote must have overwritten the old target content"
            );

            pool.close().await;
            let _ = std::fs::remove_dir_all(&data_dir);
        });
    }

    /// BEFUND-02: legt an `target` eine SQLite-Datei an, deren Marker
    /// AUSSCHLIESSLICH im `-wal` daneben steht (Hauptdatei ohne den Marker).
    /// Die Bytes werden gelesen, SOLANGE der Fixture-Pool offen ist -- ein
    /// sauberes `close()` wuerde das WAL checkpointen und entfernen.
    async fn write_hot_wal_fixture(target: &std::path::Path, marker: &str) {
        let src_dir = target
            .parent()
            .expect("target parent")
            .join(format!("fixture-src-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&src_dir).expect("create fixture-src");
        let fixture = src_dir.join("fixture.sqlite");
        let pool = raw_file_pool(&fixture).await;
        let _ = sqlx::query("PRAGMA journal_mode=WAL").execute(&pool).await;
        let _ = sqlx::query("PRAGMA wal_autocheckpoint=0")
            .execute(&pool)
            .await;
        sqlx::query("CREATE TABLE t (v TEXT)")
            .execute(&pool)
            .await
            .expect("create fixture table");
        sqlx::query("INSERT INTO t VALUES (?)")
            .bind(marker)
            .execute(&pool)
            .await
            .expect("insert marker");
        let main_bytes = std::fs::read(&fixture).expect("read fixture main");
        let wal_bytes = std::fs::read(src_dir.join("fixture.sqlite-wal"))
            .expect("read fixture wal (must be hot)");
        pool.close().await;
        assert!(
            !wal_bytes.is_empty(),
            "Testvoraussetzung: das WAL muss Daten tragen"
        );

        // Negativkontrolle: nur die Hauptdatei -- der Marker darf NICHT
        // sichtbar sein, sonst steht er nicht ausschliesslich im WAL und der
        // Test waere auch ohne den Fix gruen.
        let control = src_dir.join("kontrolle.sqlite");
        std::fs::write(&control, &main_bytes).expect("write control");
        assert_ne!(
            read_marker(&control).await.as_deref(),
            Some(marker),
            "Testvoraussetzung: der Marker darf nicht in der Hauptdatei stehen"
        );

        std::fs::write(target, &main_bytes).expect("write target main");
        let mut wal_name = target.file_name().expect("target file name").to_os_string();
        wal_name.push("-wal");
        std::fs::write(target.with_file_name(wal_name), &wal_bytes).expect("write target wal");
        let _ = std::fs::remove_dir_all(&src_dir);
    }

    /// Liest den Marker aus Tabelle `t`; ein Fehler (Tabelle/Datei fehlt)
    /// gilt als "nicht vorhanden". Schliesst den Pool immer.
    async fn read_marker(db: &std::path::Path) -> Option<String> {
        let pool = raw_file_pool(db).await;
        let marker: Option<String> = sqlx::query_scalar("SELECT v FROM t LIMIT 1")
            .fetch_optional(&pool)
            .await
            .ok()
            .flatten();
        pool.close().await;
        marker
    }

    /// Nichtleeres, aber ungueltiges `-wal` neben `db`: laesst jede echte
    /// SQLite-Sicherung scheitern, waehrend ein reines `fs::copy` es nicht merkt.
    fn write_garbage_wal(db: &std::path::Path) {
        let mut wal_name = db.file_name().expect("db file name").to_os_string();
        wal_name.push("-wal");
        std::fs::write(db.with_file_name(wal_name), b"kein gueltiges WAL").expect("write garbage");
    }

    #[test]
    fn copy_db_file_with_wal_captures_hot_wal() {
        block_on(async {
            let dir = std::env::temp_dir().join(format!(
                "bandcal_test_copy_hot_wal_{}",
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(&dir).expect("create dir");
            let target = dir.join("bandcal.sqlite");
            write_hot_wal_fixture(&target, "NUR-IM-WAL").await;
            let dest = dir.join("sicherung.sqlite");

            copy_db_file_with_wal(&target, &dest)
                .await
                .expect("copy_db_file_with_wal must succeed");

            assert_eq!(
                read_marker(&dest).await.as_deref(),
                Some("NUR-IM-WAL"),
                "die Sicherung muss die Daten aus dem heissen WAL enthalten"
            );
            // T-261126-02: kein offenes Windows-Handle des Helpers.
            std::fs::remove_file(&target).expect("source must not be locked by the helper");

            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    #[test]
    fn reset_restore_backup_captures_hot_wal() {
        block_on(async {
            let data_dir = std::env::temp_dir().join(format!(
                "bandcal_test_reset_default_hot_wal_{}",
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(&data_dir).expect("create data_dir");
            let default_db = data_dir.join("bandcal.sqlite");
            write_hot_wal_fixture(&default_db, "STANDARD-WAL").await;

            backup_existing_default_db(&data_dir)
                .await
                .expect("backup_existing_default_db must succeed");

            let backups = collect_backup_files(&data_dir).expect("collect backups");
            assert_eq!(backups.len(), 1, "exactly one backup: {:?}", backups);
            assert_eq!(
                read_marker(&backups[0].0).await.as_deref(),
                Some("STANDARD-WAL"),
                "die Sicherung der Standard-DB muss das heisse WAL enthalten"
            );

            let _ = std::fs::remove_dir_all(&data_dir);
        });
    }

    #[test]
    fn reset_restore_hot_wal_failure_aborts_cleanly() {
        block_on(async {
            let data_dir = std::env::temp_dir().join(format!(
                "bandcal_test_reset_default_hot_wal_fail_{}",
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(&data_dir).expect("create data_dir");
            let default_db = data_dir.join("bandcal.sqlite");
            std::fs::write(&default_db, b"ALTBESTAND").expect("write old target");
            write_garbage_wal(&default_db);

            let err = backup_existing_default_db(&data_dir)
                .await
                .expect_err("a failing WAL backup must abort");
            assert!(
                err.to_string().contains("Zurücksetzen abgebrochen"),
                "unexpected error: {}",
                err
            );
            assert!(
                collect_backup_files(&data_dir)
                    .expect("collect backups")
                    .is_empty(),
                "no partial backup may remain"
            );
            assert_eq!(
                std::fs::read(&default_db).expect("read default db"),
                b"ALTBESTAND",
                "the target must be untouched"
            );

            let _ = std::fs::remove_dir_all(&data_dir);
        });
    }

    #[test]
    fn remove_wal_shm_siblings_removes_only_siblings() {
        let dir = std::env::temp_dir().join(format!(
            "bandcal_test_wal_shm_siblings_{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("create dir");

        let db = dir.join("bandcal.sqlite");
        let wal = dir.join("bandcal.sqlite-wal");
        let shm = dir.join("bandcal.sqlite-shm");
        std::fs::write(&db, b"db").expect("write db");
        std::fs::write(&wal, b"wal").expect("write wal");
        std::fs::write(&shm, b"shm").expect("write shm");
        let journal = dir.join("bandcal.sqlite-journal");
        std::fs::write(&journal, b"journal").expect("write journal");

        remove_wal_shm_siblings(&db);
        assert!(!journal.exists(), "-journal sibling must be removed");

        assert!(!wal.exists(), "-wal sibling must be removed");
        assert!(!shm.exists(), "-shm sibling must be removed");
        assert!(db.exists(), "the main db file must be untouched");

        // Second call on a path with no siblings left must not fail (best
        // effort, NotFound is not an error).
        remove_wal_shm_siblings(&db);
        assert!(db.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Schlanker dateibasierter Pool OHNE Migrationen -- fuer Tests, die nur
    /// SQLite-Dateiverhalten pruefen und kein Projektschema brauchen.
    async fn raw_file_pool(path: &std::path::Path) -> sqlx::SqlitePool {
        sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(path)
                    .create_if_missing(true),
            )
            .await
            .expect("create raw file-backed pool")
    }

    /// Regression fuer den Live-Test-Befund aus Plan 04-11: bleibt am Zielort
    /// ein `-wal` einer FRUEHEREN, inhaltlich anderen Datenbank liegen, wendet
    /// SQLite es beim naechsten Oeffnen auf die frisch promotete Datei an und
    /// verdraengt die gerade mitgenommenen Daten still -- der rollback/delete-
    /// Header der `VACUUM INTO`-Ausgabe schuetzt NICHT.
    ///
    /// Der Test faehrt bewusst BEIDE Seiten: ohne `remove_wal_shm_siblings`
    /// gewinnt das Fremd-WAL (Negativkontrolle -- ohne sie wuerde der Test
    /// auch dann gruen bleiben, wenn SQLite das WAL von sich aus verwuerfe),
    /// mit dem Aufruf gewinnen die eigenen Daten.
    #[test]
    fn stale_target_wal_must_not_override_promoted_db() {
        block_on(async {
            let dir = std::env::temp_dir().join(format!(
                "bandcal_test_stale_target_wal_{}",
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(&dir).expect("create dir");

            // 1. Fremde Datenbank mit HEISSEM WAL: autocheckpoint aus, damit
            //    die Zeile nur im WAL steht und nicht in der Hauptdatei.
            let alien = dir.join("alien.sqlite");
            let alien_pool = raw_file_pool(&alien).await;
            let _ = sqlx::query("PRAGMA journal_mode=WAL")
                .execute(&alien_pool)
                .await;
            let _ = sqlx::query("PRAGMA wal_autocheckpoint=0")
                .execute(&alien_pool)
                .await;
            sqlx::query("CREATE TABLE fremd (v TEXT)")
                .execute(&alien_pool)
                .await
                .expect("create alien table");
            sqlx::query("INSERT INTO fremd VALUES ('FREMDDATEN')")
                .execute(&alien_pool)
                .await
                .expect("insert alien row");

            // Bytes sichern, SOLANGE der Pool offen ist -- ein sauberes
            // close() wuerde das WAL checkpointen und entfernen.
            let alien_main = std::fs::read(&alien).expect("read alien main");
            let alien_wal =
                std::fs::read(dir.join("alien.sqlite-wal")).expect("read alien wal (must be hot)");
            alien_pool.close().await;
            assert!(
                !alien_wal.is_empty(),
                "Testvoraussetzung: das Fremd-WAL muss Daten tragen"
            );

            // 2. Quelldatenbank, die per VACUUM INTO mitgenommen wird.
            let src = dir.join("src.sqlite");
            let src_pool = raw_file_pool(&src).await;
            sqlx::query("CREATE TABLE meine (v TEXT)")
                .execute(&src_pool)
                .await
                .expect("create source table");
            sqlx::query("INSERT INTO meine VALUES ('MEINE-DATEN')")
                .execute(&src_pool)
                .await
                .expect("insert source row");
            src_pool.close().await;

            for cleanup in [false, true] {
                let sub = dir.join(if cleanup { "mit" } else { "ohne" });
                std::fs::create_dir_all(&sub).expect("create subdir");
                let target = sub.join("bandcal.sqlite");

                // Zielordner traegt die alte Datenbank samt heissem WAL.
                std::fs::write(&target, &alien_main).expect("write target main");
                std::fs::write(sub.join("bandcal.sqlite-wal"), &alien_wal)
                    .expect("write target wal");

                let part = snapshot_closed_db_to_part(&src, &target)
                    .await
                    .expect("snapshot must succeed");
                promote_part_file(&part, &target).expect("promote must succeed");
                if cleanup {
                    remove_wal_shm_siblings(&target);
                }

                // Oeffnen wie die App beim Start (db.rs setzt WAL).
                let check = raw_file_pool(&target).await;
                let _ = sqlx::query("PRAGMA journal_mode=WAL").execute(&check).await;
                let tables: Vec<String> = sqlx::query_scalar(
                    "SELECT name FROM sqlite_master WHERE type='table' ORDER BY name",
                )
                .fetch_all(&check)
                .await
                .expect("read table list");
                check.close().await;

                let hat_eigene = tables.iter().any(|t| t == "meine");
                let hat_fremde = tables.iter().any(|t| t == "fremd");

                if cleanup {
                    assert!(
                        hat_eigene && !hat_fremde,
                        "mit remove_wal_shm_siblings muessen die mitgenommenen Daten gewinnen, \
                         Tabellen waren: {:?}",
                        tables
                    );
                } else {
                    assert!(
                        hat_fremde,
                        "Negativkontrolle: ohne remove_wal_shm_siblings muss das Fremd-WAL \
                         angewendet werden -- sonst prueft der Positivfall nichts. \
                         Tabellen waren: {:?}",
                        tables
                    );
                }
            }

            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    #[test]
    fn get_db_path_reports_network_flag_for_unc_path() {
        let data_dir = std::env::temp_dir();

        let unc = build_db_path_info(
            std::path::Path::new(r"\\nas\band\bandcal.sqlite"),
            &data_dir,
        );
        assert!(unc.is_network, "UNC path must report is_network == true");

        let local_path = std::env::temp_dir().join("bandcal_test_local_db.sqlite");
        let local = build_db_path_info(&local_path, &data_dir);
        assert!(
            !local.is_network,
            "a local temp path must report is_network == false"
        );
    }

    #[test]
    fn get_db_path_reports_custom_flag_relative_to_data_dir() {
        let data_dir = std::env::temp_dir().join("bandcal_test_get_db_path_custom");

        let default_path = data_dir.join("bandcal.sqlite");
        let default_info = build_db_path_info(&default_path, &data_dir);
        assert!(
            !default_info.is_custom,
            "the default location must report is_custom == false"
        );

        let custom_path = data_dir.join("custom-folder").join("bandcal.sqlite");
        let custom_info = build_db_path_info(&custom_path, &data_dir);
        assert!(
            custom_info.is_custom,
            "a path outside data_dir/bandcal.sqlite must report is_custom == true"
        );
    }

    // ---------------------------------------------------------------------
    // PERS-10/D-23/D-24: import backup naming scheme + rotation.
    // ---------------------------------------------------------------------

    #[test]
    fn backup_timestamp_suffix_accepts_only_the_generated_shape() {
        assert_eq!(
            backup_timestamp_suffix("bandcal.sqlite.bak-20260802-143700"),
            Some("20260802-143700")
        );

        assert_eq!(backup_timestamp_suffix("bandcal.sqlite"), None);
        assert_eq!(backup_timestamp_suffix("bandcal.sqlite-wal"), None);
        assert_eq!(backup_timestamp_suffix("bandcal.sqlite.bak-"), None);
        assert_eq!(
            backup_timestamp_suffix("bandcal.sqlite.bak-2026-08-02"),
            None
        );
        assert_eq!(
            backup_timestamp_suffix("bandcal.sqlite.bak-20260802-1437"),
            None,
            "too short must be rejected"
        );
        assert_eq!(
            backup_timestamp_suffix("bandcal.sqlite.bak-abcdefgh-143700"),
            None,
            "non-digit date part must be rejected"
        );
        assert_eq!(
            backup_timestamp_suffix("bandcal.sqlite.bak-20260802-143700.old"),
            None,
            "trailing extra suffix must be rejected"
        );
    }

    #[test]
    fn collect_backup_files_sorts_newest_first() {
        let dir = std::env::temp_dir().join(format!(
            "bandcal_test_collect_backups_{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("create dir");

        // Mixed creation order -- sorting must not depend on it.
        std::fs::write(dir.join(format!("{}20260801-100002", BACKUP_PREFIX)), b"b")
            .expect("write b");
        std::fs::write(dir.join(format!("{}20260801-100003", BACKUP_PREFIX)), b"c")
            .expect("write c");
        std::fs::write(dir.join(format!("{}20260801-100001", BACKUP_PREFIX)), b"a")
            .expect("write a");

        let files = collect_backup_files(&dir).expect("collect");
        assert_eq!(files.len(), 3);
        assert_eq!(files[0].1, "20260801-100003");
        assert_eq!(files[1].1, "20260801-100002");
        assert_eq!(files[2].1, "20260801-100001");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotate_import_backups_keeps_all_when_below_limit() {
        let dir = std::env::temp_dir().join(format!(
            "bandcal_test_rotate_below_limit_{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("create dir");

        let a = dir.join(format!("{}20260801-100001", BACKUP_PREFIX));
        let b = dir.join(format!("{}20260801-100002", BACKUP_PREFIX));
        std::fs::write(&a, b"a").expect("write a");
        std::fs::write(&b, b"b").expect("write b");

        rotate_import_backups(&dir, 3).expect("rotate");

        assert!(a.exists(), "below the limit, nothing must be deleted");
        assert!(b.exists(), "below the limit, nothing must be deleted");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_database_rotates_backups_keeps_last_three() {
        let dir = std::env::temp_dir().join(format!(
            "bandcal_test_rotate_keeps_three_{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("create dir");

        let backups: Vec<std::path::PathBuf> = (1..=5)
            .map(|n| dir.join(format!("{}20260801-10000{}", BACKUP_PREFIX, n)))
            .collect();
        for p in &backups {
            std::fs::write(p, b"backup").expect("write backup");
        }

        // Foreign files that must NEVER be touched by rotation -- the core
        // assertion (T-04-28): the strict allow-list in
        // backup_timestamp_suffix must keep the rotation from ever
        // operating on the live database or unrelated files.
        let live_db = dir.join("bandcal.sqlite");
        let live_wal = dir.join("bandcal.sqlite-wal");
        let config = dir.join("bandcal-config.json");
        std::fs::write(&live_db, b"live").expect("write live db");
        std::fs::write(&live_wal, b"wal").expect("write live wal");
        std::fs::write(&config, b"{}").expect("write config");

        rotate_import_backups(&dir, BACKUP_KEEP).expect("rotate");

        assert!(!backups[0].exists(), "-100001 must be rotated away");
        assert!(!backups[1].exists(), "-100002 must be rotated away");
        assert!(backups[2].exists(), "-100003 must remain");
        assert!(backups[3].exists(), "-100004 must remain");
        assert!(backups[4].exists(), "-100005 must remain");

        assert!(
            live_db.exists(),
            "rotation must never touch the live database"
        );
        assert!(
            live_wal.exists(),
            "rotation must never touch the live -wal file"
        );
        assert!(
            config.exists(),
            "rotation must never touch bandcal-config.json"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stage_import_source_survives_rotation_of_its_own_source() {
        // WR-01: the property that saves the import when the user picks a
        // rotation-managed backup as their source -- once staged, the
        // import no longer depends on whether rotation later deletes the
        // original source file.
        let dir = std::env::temp_dir().join(format!(
            "bandcal_test_stage_survives_rotation_{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("create dir");
        let db_path = dir.join("bandcal.sqlite");

        let backups: Vec<std::path::PathBuf> = (1..=5)
            .map(|n| dir.join(format!("{}20260801-10000{}", BACKUP_PREFIX, n)))
            .collect();
        for p in &backups {
            std::fs::write(p, b"backup").expect("write backup");
        }
        // The oldest backup is the chosen import source -- rotation with
        // BACKUP_KEEP=3 would delete it (only the newest 3 survive).
        let quelle = &backups[0];
        std::fs::write(quelle, b"quelle").expect("write quelle");

        let part = block_on(async { stage_import_source(quelle, &db_path).await }).expect("stage");
        rotate_import_backups(&dir, BACKUP_KEEP).expect("rotate");

        assert!(
            !quelle.exists(),
            "the source itself must have been rotated away"
        );
        assert!(part.exists(), "the staged .part file must survive rotation");
        assert_eq!(
            std::fs::read(&part).expect("read part"),
            b"quelle",
            "the staged .part file must carry the exact source content"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stage_import_source_overwrites_stale_part() {
        let dir = std::env::temp_dir().join(format!(
            "bandcal_test_stage_overwrites_stale_part_{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("create dir");
        let db_path = dir.join("bandcal.sqlite");
        let part = part_path_for(&db_path);
        std::fs::write(&part, b"stale leftover").expect("write stale part");

        let quelle = dir.join("quelle.sqlite");
        std::fs::write(&quelle, b"frisch").expect("write quelle");

        block_on(async { stage_import_source(&quelle, &db_path).await }).expect("stage");

        assert_eq!(
            std::fs::read(&part).expect("read part"),
            b"frisch",
            "stage_import_source must overwrite a stale .part leftover, not fail or keep it"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stage_import_source_captures_hot_wal() {
        block_on(async {
            let dir = std::env::temp_dir().join(format!(
                "bandcal_test_stage_hot_wal_{}",
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(&dir).expect("create dir");
            let quelle = dir.join("quelle.sqlite");
            write_hot_wal_fixture(&quelle, "IMPORT-WAL").await;
            let db_path = dir.join("bandcal.sqlite");

            let part = stage_import_source(&quelle, &db_path)
                .await
                .expect("stage must succeed");

            assert_eq!(
                read_marker(&part).await.as_deref(),
                Some("IMPORT-WAL"),
                "die gestagte .part-Datei muss das heisse WAL der Quelle enthalten"
            );
            assert!(
                dir.join("quelle.sqlite-wal").exists(),
                "das Quell-WAL darf nicht angefasst werden"
            );

            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    #[test]
    fn backup_overwrite_target_captures_hot_wal() {
        block_on(async {
            let dir = std::env::temp_dir().join(format!(
                "bandcal_test_overwrite_hot_wal_{}",
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(&dir).expect("create dir");
            let target = dir.join("bandcal.sqlite");
            write_hot_wal_fixture(&target, "ZIEL-WAL").await;

            let backup = backup_overwrite_target(&target)
                .await
                .expect("backup must succeed");

            let name = backup
                .file_name()
                .and_then(|n| n.to_str())
                .expect("backup file name");
            assert!(
                name.starts_with(BACKUP_PREFIX),
                "unexpected backup name: {}",
                name
            );
            assert_eq!(
                read_marker(&backup).await.as_deref(),
                Some("ZIEL-WAL"),
                "die Sicherung der Zieldatei muss das heisse WAL enthalten"
            );

            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    #[test]
    fn backup_overwrite_target_hot_wal_failure_leaves_no_backup() {
        block_on(async {
            let dir = std::env::temp_dir().join(format!(
                "bandcal_test_overwrite_hot_wal_fail_{}",
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(&dir).expect("create dir");
            let target = dir.join("bandcal.sqlite");
            std::fs::write(&target, b"ALTBESTAND").expect("write target");
            write_garbage_wal(&target);

            let err = backup_overwrite_target(&target)
                .await
                .expect_err("a failing WAL backup must abort");
            assert!(
                err.to_string()
                    .contains("Backup der Zieldatei fehlgeschlagen"),
                "unexpected error: {}",
                err
            );
            let leftovers: Vec<_> = std::fs::read_dir(&dir)
                .expect("read dir")
                .filter_map(|e| e.ok())
                .filter(|e| e.file_name().to_string_lossy().starts_with(BACKUP_PREFIX))
                .collect();
            assert!(
                leftovers.is_empty(),
                "no partial backup may remain: {:?}",
                leftovers
            );
            assert_eq!(
                std::fs::read(&target).expect("read target"),
                b"ALTBESTAND",
                "the target must be untouched"
            );

            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    // ---------------------------------------------------------------------
    // CRED-02: server-side logo size limit.
    // ---------------------------------------------------------------------

    #[test]
    fn upload_band_logo_rejects_oversized() {
        let oversized = vec![0u8; MAX_LOGO_BYTES + 1];
        let result = check_logo_size(&oversized);
        assert!(result.is_err());
        let msg = result.unwrap_err().to_string();
        assert!(
            msg.contains("5 MB"),
            "error message must mention the 5 MB limit: {}",
            msg
        );

        let at_limit = vec![0u8; MAX_LOGO_BYTES];
        assert!(
            check_logo_size(&at_limit).is_ok(),
            "exactly the limit must still be accepted"
        );
    }

    // ---------------------------------------------------------------------
    // CRED-03: reveal_password access logging (field name only, never the
    // value). No precedent exists in the repo for a log-capture test -- `log`
    // has no built-in test sink, so this installs a minimal process-wide
    // collecting logger. Because the logger is process-global, the test
    // clears the shared buffer at the start and asserts on presence rather
    // than exact count; the crate's test suite must run with
    // `--test-threads=1` for this test to be reliable against concurrent
    // logging from other tests.
    // ---------------------------------------------------------------------

    struct CapturingLogger {
        records: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl log::Log for CapturingLogger {
        fn enabled(&self, _metadata: &log::Metadata) -> bool {
            true
        }

        fn log(&self, record: &log::Record) {
            self.records
                .lock()
                .unwrap()
                .push(format!("{}", record.args()));
        }

        fn flush(&self) {}
    }

    static CAPTURED_LOGS: std::sync::OnceLock<std::sync::Arc<std::sync::Mutex<Vec<String>>>> =
        std::sync::OnceLock::new();

    fn install_capturing_logger() -> std::sync::Arc<std::sync::Mutex<Vec<String>>> {
        let records = CAPTURED_LOGS.get_or_init(|| {
            let records = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let logger = CapturingLogger {
                records: records.clone(),
            };
            // Ignore the error: a prior test in the same process may already
            // have installed the logger -- we only care about the shared
            // Arc<Mutex<Vec<String>>>, not which CapturingLogger instance
            // ended up registered (they all share the same `records`).
            let _ = log::set_boxed_logger(Box::new(logger));
            log::set_max_level(log::LevelFilter::Info);
            records
        });
        records.lock().unwrap().clear();
        records.clone()
    }

    #[test]
    fn reveal_password_logs_field_name_not_value() {
        let records = install_capturing_logger();

        block_on(async {
            let pool = mem_pool().await;
            let ciphertext = crate::crypto::encrypt_secret("streng-geheim-4711").expect("encrypt");
            sqlx::query("UPDATE settings SET smtp_password = ? WHERE id = 1")
                .bind(&ciphertext)
                .execute(&pool)
                .await
                .expect("set smtp_password");

            let result = reveal_password_inner(&pool, "smtp_password").await;
            assert_eq!(result.expect("reveal should succeed"), "streng-geheim-4711");
        });

        let logs = records.lock().unwrap();
        assert!(
            logs.iter().any(|l| l.contains("smtp_password")),
            "expected a log line naming the field: {:?}",
            *logs
        );
        assert!(
            !logs.iter().any(|l| l.contains("streng-geheim-4711")),
            "log must never contain the plaintext password value: {:?}",
            *logs
        );
        assert!(
            !logs.iter().any(|l| l.contains("enc:v1:")),
            "log must never contain the ciphertext: {:?}",
            *logs
        );
    }

    // ---------------------------------------------------------------------
    // PERS-10/D-25 (Plan 04-08): backup listing + restore path allow-list.
    // ---------------------------------------------------------------------

    #[test]
    fn restore_backup_rejects_paths_outside_app_data_dir() {
        let data_dir = std::path::Path::new(r"C:\Users\test\AppData\Roaming\bandcal");

        assert!(
            !is_managed_backup_path(
                std::path::Path::new(r"C:\Users\Public\evil.sqlite"),
                data_dir
            ),
            "a path entirely outside data_dir must be rejected"
        );

        let in_subdir = data_dir
            .join("subdir")
            .join(format!("{}20260801-100000", BACKUP_PREFIX));
        assert!(
            !is_managed_backup_path(&in_subdir, data_dir),
            "a path in a SUBDIRECTORY of data_dir must be rejected, not just outside it"
        );

        let wrong_name = data_dir.join("bandcal.sqlite");
        assert!(
            !is_managed_backup_path(&wrong_name, data_dir),
            "the right directory but the wrong file name must be rejected"
        );

        let valid = data_dir.join(format!("{}20260801-100000", BACKUP_PREFIX));
        assert!(
            is_managed_backup_path(&valid, data_dir),
            "a correctly-named backup directly under data_dir must be accepted"
        );
    }

    #[test]
    fn backup_created_at_utc_roundtrips_to_the_local_suffix() {
        let suffix = "20260802-143700";
        let result = backup_created_at_utc(suffix).expect("a well-formed suffix must parse");

        assert!(
            result.ends_with('Z'),
            "must be a UTC RFC3339 string with a Z suffix, got: {}",
            result
        );

        let parsed: chrono::DateTime<chrono::Utc> =
            result.parse().expect("result must parse as RFC3339");
        let local = parsed.with_timezone(&chrono::Local);
        assert_eq!(
            local.format("%Y%m%d-%H%M%S").to_string(),
            suffix,
            "round-tripping through chrono::Local must reproduce the original suffix, \
             independent of the test machine's time zone"
        );
    }

    #[test]
    fn backup_created_at_utc_rejects_malformed_suffix() {
        assert_eq!(backup_created_at_utc("2026-08-02"), None);
        assert_eq!(backup_created_at_utc("abcdefgh-143700"), None);
        assert_eq!(backup_created_at_utc(""), None);
    }

    // --- INT-10: DB-Wechsel und CalDAV-Einstellungen gegen Sync/Versand ---

    fn int10_state(pool: sqlx::SqlitePool) -> AppState {
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;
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
    fn int10_factory_reset_rejection_keeps_pool() {
        block_on(async {
            let state = int10_state(mem_pool().await);
            let _sync = state.try_begin_cancellable().expect("Sync-Lock frei");

            let err = factory_reset_guards(&state, std::time::Duration::from_millis(50))
                .await
                .expect_err("während eines Syncs muss abgelehnt werden");

            assert!(!err.pool_closed, "Ablehnung darf keinen Neustart erzwingen");
            assert!(err.message.contains("Sync"), "Meldung: {}", err.message);
            sqlx::query("SELECT 1")
                .execute(&state.db)
                .await
                .expect("der Pool muss nach der Ablehnung weiter arbeiten");
        });
    }

    async fn settings_text(state: &AppState, column: &'static str) -> String {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT COALESCE({column}, '') FROM settings WHERE id = 1"
        )))
        .fetch_one(&state.db)
        .await
        .expect("settings column")
    }

    fn ready<T>(poll: std::task::Poll<T>) -> Option<T> {
        match poll {
            std::task::Poll::Ready(value) => Some(value),
            std::task::Poll::Pending => None,
        }
    }

    /// Wie `tokio::join!` (das `macros`-Feature ist nicht aktiv): die drei
    /// Futures werden reihum in derselben Task gepollt.
    async fn join3<A, B, C>(a: A, b: B, c: C) -> (A::Output, B::Output, C::Output)
    where
        A: std::future::Future,
        B: std::future::Future,
        C: std::future::Future,
    {
        let mut a = std::pin::pin!(a);
        let mut b = std::pin::pin!(b);
        let mut c = std::pin::pin!(c);
        let (mut done_a, mut done_b, mut done_c) = (None, None, None);
        std::future::poll_fn(|cx| {
            if done_a.is_none() {
                done_a = ready(a.as_mut().poll(cx));
            }
            if done_b.is_none() {
                done_b = ready(b.as_mut().poll(cx));
            }
            if done_c.is_none() {
                done_c = ready(c.as_mut().poll(cx));
            }
            if done_a.is_some() && done_b.is_some() && done_c.is_some() {
                std::task::Poll::Ready(())
            } else {
                std::task::Poll::Pending
            }
        })
        .await;
        (
            done_a.expect("erste Future fertig"),
            done_b.expect("zweite Future fertig"),
            done_c.expect("dritte Future fertig"),
        )
    }

    #[test]
    fn int10_update_setting_caldav_rejected_during_sync() {
        block_on(async {
            let state = int10_state(mem_pool().await);
            let before = settings_text(&state, "caldav_username").await;
            let _sync = state.try_begin_cancellable().expect("Sync-Lock frei");

            let err =
                update_setting_guarded(&state, "caldav_username", "neu@example.com".to_string())
                    .await
                    .expect_err("während eines Syncs muss abgelehnt werden");

            assert!(err.to_string().contains("Sync"), "Meldung: {err}");
            assert_eq!(settings_text(&state, "caldav_username").await, before);
        });
    }

    #[test]
    fn int10_update_setting_other_keys_allowed_during_sync() {
        block_on(async {
            let state = int10_state(mem_pool().await);
            let wanted = if settings_text(&state, "theme").await == "dark" {
                "light"
            } else {
                "dark"
            };
            let _sync = state.try_begin_cancellable().expect("Sync-Lock frei");

            update_setting_guarded(&state, "theme", wanted.to_string())
                .await
                .expect("andere Schlüssel bleiben speicherbar");

            assert_eq!(settings_text(&state, "theme").await, wanted);
        });
    }

    #[test]
    fn int10_update_setting_caldav_ok_without_sync() {
        block_on(async {
            let state = int10_state(mem_pool().await);

            update_setting_guarded(&state, "caldav_username", "neu@example.com".to_string())
                .await
                .expect("ohne Sync speicherbar");

            assert_eq!(
                settings_text(&state, "caldav_username").await,
                "neu@example.com"
            );
            assert!(
                state.try_begin_cancellable().is_some(),
                "der Sync-Lock muss danach wieder frei sein"
            );
        });
    }

    #[test]
    fn int10_update_setting_parallel_caldav_fields_all_saved() {
        block_on(async {
            let state = int10_state(mem_pool().await);

            let (url, user, password) = join3(
                update_setting_guarded(&state, "caldav_url", "https://dav.example.com".to_string()),
                update_setting_guarded(&state, "caldav_username", "band@example.com".to_string()),
                update_setting_guarded(&state, "caldav_password", "geheim".to_string()),
            )
            .await;

            url.expect("caldav_url");
            user.expect("caldav_username");
            password.expect("caldav_password");
            assert_eq!(
                settings_text(&state, "caldav_url").await,
                "https://dav.example.com"
            );
            assert_eq!(
                settings_text(&state, "caldav_username").await,
                "band@example.com"
            );
            let stored = settings_text(&state, "caldav_password").await;
            assert_eq!(
                crate::crypto::decrypt_secret(&stored).expect("decrypt"),
                "geheim"
            );
        });
    }

    // --- INT-11 / D-12 / D-36: Kontowechsel über update_setting ---

    /// (Schlüssel, gespeicherter Wert, neuer Wert)
    const SC6_IDENTITY: [(&str, &str, &str); 2] = [
        ("caldav_username", "band@example.com", "neu@example.com"),
        (
            "caldav_url",
            "https://dav.example.com",
            "https://dav.example.org",
        ),
    ];

    async fn sc6_exec(pool: &sqlx::SqlitePool, sql: &'static str) {
        sqlx::query(sql).execute(pool).await.expect(sql);
    }

    /// Verbindung mit Kalenderwahl, einer Weiterleitung und einem gepushten Termin.
    async fn sc6_connection_pool() -> sqlx::SqlitePool {
        let pool = mem_pool().await;
        for sql in [
            "UPDATE settings SET caldav_connected = 1, \
             caldav_url = 'https://dav.example.com', caldav_username = 'band@example.com', \
             caldav_server_url = 'https://p01.example.com', \
             caldav_principal_path = '/1/principal/', caldav_calendar_path = '/cal/', \
             caldav_blocker_calendar_path = '/block/' WHERE id = 1",
            "INSERT INTO events (id, uid, title, start_at, end_at, status, sequence) \
             VALUES (10, 'uid-10', 'Gig', '2027-06-01T10:00:00.000Z', \
             '2027-06-01T11:00:00.000Z', 'CONFIRMED', 0)",
            "INSERT INTO icloud_events (id, uid, etag, title, start_at, end_at, all_day) \
             VALUES (1, 'ic-a', 'e1', 'Gig', '2027-06-01T10:00:00.000Z', \
             '2027-06-01T11:00:00.000Z', 0)",
            "INSERT INTO icloud_event_forwards (icloud_event_id, bandcal_event_id, \
             source_etag, source_title, source_start_at, source_end_at) \
             VALUES (1, 10, 'e1', 'Gig', '2027-06-01T10:00:00.000Z', \
             '2027-06-01T11:00:00.000Z')",
            "INSERT INTO caldav_push_log (item_type, item_id, caldav_uid, caldav_href) \
             VALUES ('event', 10, 'uid-10@bandcal.app', \
             'https://p01.example.com/cal/uid-10.ics')",
        ] {
            sc6_exec(&pool, sql).await;
        }
        pool
    }

    async fn sc6_column(pool: &sqlx::SqlitePool, column: &str) -> String {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT CAST({column} AS TEXT) FROM settings WHERE id = 1"
        )))
        .fetch_one(pool)
        .await
        .expect("settings column")
    }

    /// (aktive Weiterleitungen, Push-Log-Zeilen)
    async fn sc6_counts(pool: &sqlx::SqlitePool) -> (i64, i64) {
        sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM icloud_event_forwards), \
                    (SELECT COUNT(*) FROM caldav_push_log)",
        )
        .fetch_one(pool)
        .await
        .expect("counts")
    }

    async fn sc6_detached(pool: &sqlx::SqlitePool) -> Vec<(i64, Option<String>)> {
        sqlx::query_as(
            "SELECT bandcal_event_id, account FROM icloud_event_forwards_detached \
             ORDER BY bandcal_event_id",
        )
        .fetch_all(pool)
        .await
        .expect("detached rows")
    }

    async fn sc6_assert_kept(pool: &sqlx::SqlitePool, context: &str) {
        assert_eq!(sc6_column(pool, "caldav_connected").await, "1", "{context}");
        assert_eq!(sc6_column(pool, "caldav_calendar_path").await, "/cal/");
        assert_eq!(sc6_counts(pool).await, (1, 1), "{context}");
        assert_eq!(sc6_detached(pool).await, vec![], "{context}");
    }

    #[test]
    fn sc6_update_setting_identity_change_resets() {
        block_on(async {
            // "Verbunden" heisst Flag ODER gemerkter Principal.
            for half in [
                None,
                Some("UPDATE settings SET caldav_connected = 0 WHERE id = 1"),
                Some("UPDATE settings SET caldav_principal_path = '' WHERE id = 1"),
            ] {
                for (key, _, new) in SC6_IDENTITY {
                    let pool = sc6_connection_pool().await;
                    let mut account = Some("/1/principal/".to_string());
                    if let Some(sql) = half {
                        sc6_exec(&pool, sql).await;
                        if sql.contains("principal") {
                            account = None;
                        }
                    }

                    update_setting_inner(&pool, key, new.to_string())
                        .await
                        .expect(key);

                    assert_eq!(sc6_column(&pool, key).await, new, "{key} {half:?}");
                    assert_eq!(sc6_column(&pool, "caldav_connected").await, "0", "{key}");
                    assert_eq!(sc6_column(&pool, "caldav_calendar_path").await, "");
                    assert_eq!(sc6_column(&pool, "caldav_blocker_calendar_path").await, "");
                    assert_eq!(sc6_counts(&pool).await, (0, 0), "{key} {half:?}");
                    assert_eq!(sc6_detached(&pool).await, vec![(10, account)], "{key}");
                    assert_eq!(sc6_column(&pool, "caldav_principal_path").await, "");
                }
            }
        });
    }

    #[test]
    fn sc6_update_setting_same_value_is_noop() {
        block_on(async {
            for (key, old, _) in SC6_IDENTITY {
                let pool = sc6_connection_pool().await;
                update_setting_inner(&pool, key, old.to_string())
                    .await
                    .expect(key);
                sc6_assert_kept(&pool, key).await;
            }

            // Gemerkte Zeilen in alter Schreibweise des Principals werden beim
            // Speichern mit umgeschrieben, ohne dass das als Wechsel zaehlt.
            let pool = sc6_connection_pool().await;
            sc6_exec(
                &pool,
                "UPDATE settings SET caldav_principal_path = '/1/principal' WHERE id = 1",
            )
            .await;
            sc6_exec(
                &pool,
                "INSERT INTO icloud_event_forwards_detached \
                 (bandcal_event_id, icloud_uid, detached_at, account) \
                 VALUES (10, 'ic-alt', '2026-05-01T00:00:00.000Z', '/1/principal')",
            )
            .await;

            update_setting_inner(&pool, "caldav_username", "band@example.com".to_string())
                .await
                .expect("same username");

            assert_eq!(sc6_column(&pool, "caldav_connected").await, "1");
            assert_eq!(sc6_counts(&pool).await, (1, 1));
            assert_eq!(
                sc6_detached(&pool).await,
                vec![(10, Some("/1/principal/".to_string()))]
            );
        });
    }

    #[test]
    fn sc6_update_setting_password_is_no_account_change() {
        block_on(async {
            let pool = sc6_connection_pool().await;
            update_setting_inner(&pool, "caldav_password", "neues-pw".to_string())
                .await
                .expect("password");
            sc6_assert_kept(&pool, "caldav_password").await;
        });
    }

    #[test]
    fn sc6_update_setting_disconnected_only_writes() {
        block_on(async {
            for (key, _, new) in SC6_IDENTITY {
                let pool = sc6_connection_pool().await;
                sc6_exec(
                    &pool,
                    "UPDATE settings SET caldav_connected = 0, caldav_principal_path = '' \
                     WHERE id = 1",
                )
                .await;
                sc6_exec(
                    &pool,
                    "INSERT INTO icloud_event_forwards_detached \
                     (bandcal_event_id, icloud_uid, detached_at, account) \
                     VALUES (10, 'ic-alt', '2026-05-01T00:00:00.000Z', '/9/principal/')",
                )
                .await;

                update_setting_inner(&pool, key, new.to_string())
                    .await
                    .expect(key);

                assert_eq!(sc6_column(&pool, key).await, new, "{key}");
                assert_eq!(sc6_column(&pool, "caldav_calendar_path").await, "/cal/");
                assert_eq!(sc6_counts(&pool).await, (1, 1), "{key}");
                assert_eq!(
                    sc6_detached(&pool).await,
                    vec![(10, Some("/9/principal/".to_string()))],
                    "{key}"
                );
            }
        });
    }

    #[test]
    fn sc6_update_setting_insecure_url_rejected_without_reset() {
        block_on(async {
            let pool = sc6_connection_pool().await;
            update_setting_inner(&pool, "caldav_url", "http://dav.example.org".to_string())
                .await
                .expect_err("nur HTTPS");
            assert_eq!(
                sc6_column(&pool, "caldav_url").await,
                "https://dav.example.com"
            );
            sc6_assert_kept(&pool, "http url").await;
        });
    }

    // Die DB-Commands brauchen ein AppHandle und sind nicht direkt aufrufbar.
    // Reihenfolge und Vollständigkeit belegen zwei Quelltext-Scans.

    /// Commands, die die Datenbank ersetzen oder umziehen (D-01).
    const DB_REPLACE_COMMANDS: [&str; 6] = [
        "factory_reset",
        "import_database",
        "restore_backup",
        "change_db_path",
        "apply_db_path_change",
        "reset_db_path",
    ];
    /// Commands, die den App-Pool selbst schließen.
    const APP_POOL_COMMANDS: [&str; 2] = ["factory_reset", "reset_db_path"];
    /// Helfer, die den App-Pool schließen, selbst oder über einen anderen
    /// gelisteten Helfer.
    const APP_POOL_HELPERS: [&str; 3] = [
        "finish_db_path_change",
        "close_and_copy_db",
        "close_backup_and_promote",
    ];
    /// Funktionen, die nur einen selbst geöffneten Pool schließen.
    const OWN_POOL: [&str; 2] = ["copy_db_file_with_wal", "snapshot_closed_db_to_part"];

    /// Aufrufe, die etwas auf der Platte verändern: keiner vor dem Guard.
    const WRITE_STEPS: [&str; 6] = [
        "write_config(",
        "stage_import_source(",
        "stage_and_check_import(",
        "rotate_import_backups(",
        "backup_existing_default_db(",
        "backup_overwrite_target(",
    ];

    /// Produktionsteil von settings.rs ohne Kommentarzeilen.
    fn production_source() -> String {
        let src = include_str!("settings.rs").replace("\r\n", "\n");
        let end = src
            .find("\n#[cfg(test)]\nmod tests")
            .expect("test module marker");
        src[..end]
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .map(|l| format!("{l}\n"))
            .collect()
    }

    /// (Name, Text von der Kopfzeile bis zur schließenden Klammer in Spalte 0).
    fn functions(src: &str) -> Vec<(&str, &str)> {
        let mut out = Vec::new();
        let mut offset = 0;
        for line in src.split_inclusive('\n') {
            let header = line
                .strip_prefix("pub(crate) ")
                .or_else(|| line.strip_prefix("pub "))
                .unwrap_or(line);
            let header = header.strip_prefix("async ").unwrap_or(header);
            if let Some(rest) = header.strip_prefix("fn ") {
                let name = &rest[..rest.find(['(', '<']).expect("fn name")];
                let body = &src[offset..];
                let body = &body[..body.find("\n}\n").expect("end of function")];
                out.push((name, body));
            }
            offset += line.len();
        }
        out
    }

    fn body_of<'a>(fns: &[(&str, &'a str)], name: &str) -> &'a str {
        fns.iter()
            .find(|(n, _)| *n == name)
            .unwrap_or_else(|| panic!("{name}: Funktion nicht gefunden"))
            .1
    }

    /// Ohne Leerraum, damit rustfmt-Umbrüche die Suche nicht aushebeln.
    fn compact(s: &str) -> String {
        s.chars().filter(|c| !c.is_whitespace()).collect()
    }

    /// `factory_reset` geht über den Helfer, der `pool_closed = false` setzt.
    fn guard_call(command: &str) -> &'static str {
        if command == "factory_reset" {
            "factory_reset_guards("
        } else {
            "acquire_db_replace("
        }
    }

    #[test]
    fn int10_db_commands_take_guard_in_order() {
        let src = production_source();
        let fns = functions(&src);

        for command in DB_REPLACE_COMMANDS {
            let body = body_of(&fns, command);
            let call = guard_call(command);

            // Gebunden an einen Namen und auf oberster Ebene des Rumpfs, sonst
            // fällt der Guard sofort oder mit dem Block.
            let pos = body
                .find(call)
                .unwrap_or_else(|| panic!("{command}: Guard fehlt"));
            let start = body[..pos].rfind([';', '{', '}']).map_or(0, |i| i + 1);
            let statement = body[start..pos].trim_start_matches('\n');
            let binding = statement
                .strip_prefix("    let ")
                .and_then(|s| s.split_once('='))
                .map(|(name, _)| name.trim());
            assert!(
                binding.is_some_and(|name| !name.is_empty() && name != "_"),
                "{command}: Guard muss bis Funktionsende gebunden sein: {statement:?}"
            );

            let flat = compact(body);
            let guard = flat.find(call).expect("guard in compacted body");

            // D-05: Dialog vor dem Guard, keiner darunter.
            if matches!(command, "import_database" | "change_db_path") {
                assert!(
                    flat[..guard].contains("blocking_pick"),
                    "{command}: Dateidialog muss vor dem Guard liegen"
                );
            }
            assert!(
                !flat[guard..].contains("blocking_"),
                "{command}: kein Dialog unter dem Guard"
            );

            // D-03: nichts schließen oder schreiben, bevor der Guard steht.
            let mut closing = vec![".close().await".to_string()];
            closing.extend(APP_POOL_HELPERS.iter().map(|h| format!("{h}(")));
            assert!(
                closing.iter().any(|c| flat.contains(c.as_str())),
                "{command}: keine Schließstelle gefunden"
            );
            for site in closing.iter().map(String::as_str).chain(WRITE_STEPS) {
                assert!(
                    !flat[..guard].contains(site),
                    "{command}: {site} vor dem Guard"
                );
            }
        }

        // D-05: nach dem Schließen bleibt der Guard bis zum Prozessende belegt.
        let factory = compact(body_of(&fns, "factory_reset"));
        let close = factory.find(".close().await").expect("close");
        let forget = factory
            .find("std::mem::forget(")
            .expect("factory_reset muss die Guards belegt lassen");
        assert!(close < forget, "forget erst nach close()");

        // Der Helfer selbst muss wirklich sperren.
        assert!(body_of(&fns, "factory_reset_guards").contains("acquire_db_replace("));
    }

    /// SEC-07: alle drei Wege prüfen unter dem Guard, bevor etwas übernommen
    /// wird, und keiner bereitet an der Prüfung vorbei vor.
    #[test]
    fn sec07_all_three_paths_use_the_check() {
        let src = production_source();
        let fns = functions(&src);

        for (command, check, takes_over) in [
            (
                "import_database",
                "stage_and_check_import(",
                "close_backup_and_promote(",
            ),
            (
                "restore_backup",
                "stage_and_check_import(",
                "close_backup_and_promote(",
            ),
            (
                "apply_db_path_change",
                "import_check::check_in_place(",
                "write_config(",
            ),
        ] {
            let flat = compact(body_of(&fns, command));
            let position = |call: &str| {
                flat.find(call)
                    .unwrap_or_else(|| panic!("{command}: {call} fehlt"))
            };
            assert!(
                position(guard_call(command)) < position(check),
                "{command}: Prüfung vor dem Guard"
            );
            assert!(
                position(check) < position(takes_over),
                "{command}: übernimmt vor der Prüfung"
            );
            assert!(
                !flat.contains("stage_import_source("),
                "{command}: bereitet an der Prüfung vorbei vor"
            );
        }

        let helper = compact(body_of(&fns, "stage_and_check_import"));
        assert!(helper.contains("import_check::check_staged_part("));
    }

    #[test]
    fn int10_every_pool_close_is_classified() {
        let src = production_source();
        let fns = functions(&src);
        let mut listed: Vec<&str> = APP_POOL_COMMANDS
            .iter()
            .chain(&APP_POOL_HELPERS)
            .chain(&OWN_POOL)
            .copied()
            .collect();

        let mut found = Vec::new();
        let mut closes_in_functions = 0;
        for (name, body) in &fns {
            let flat = compact(body);
            let closes = flat.matches(".close().await").count();
            let indirect = APP_POOL_HELPERS.contains(name)
                && APP_POOL_HELPERS
                    .iter()
                    .any(|h| h != name && flat.contains(&format!("{h}(")));
            if closes == 0 && !indirect {
                continue;
            }
            closes_in_functions += closes;
            assert_eq!(
                listed.iter().filter(|l| *l == name).count(),
                1,
                "{name}: schließt einen Pool und muss in genau einer Liste stehen"
            );
            found.push(*name);
        }
        // Nichts darf an der Funktionserkennung vorbeilaufen, keine Liste veralten.
        assert_eq!(
            compact(&src).matches(".close().await").count(),
            closes_in_functions,
            "close() außerhalb der erkannten Funktionen"
        );
        found.sort_unstable();
        listed.sort_unstable();
        assert_eq!(found, listed);

        for command in APP_POOL_COMMANDS {
            assert!(
                DB_REPLACE_COMMANDS.contains(&command),
                "{command}: wird vom Reihenfolge-Scan nicht geprüft"
            );
        }

        // Jeder Aufruf eines Helfers liegt hinter einem Guard.
        for helper in APP_POOL_HELPERS {
            let call = format!("{helper}(");
            let mut calls_in_functions = 0;
            for (name, body) in &fns {
                let flat = compact(body);
                let own_header = usize::from(*name == helper);
                let calls = flat.matches(&call).count() - own_header;
                if calls == 0 {
                    continue;
                }
                calls_in_functions += calls;
                if APP_POOL_HELPERS.contains(name) {
                    continue;
                }
                assert!(
                    DB_REPLACE_COMMANDS.contains(name),
                    "{name}: ruft {helper} ohne gelisteter DB-Command zu sein"
                );
                assert!(
                    flat.find(guard_call(name))
                        .is_some_and(|guard| guard < flat.find(&call).expect("call")),
                    "{name}: ruft {helper} ohne Guard davor"
                );
            }
            let definitions = compact(&src).matches(&format!("fn{helper}(")).count();
            assert_eq!(
                compact(&src).matches(&call).count() - definitions,
                calls_in_functions,
                "{helper}: Aufruf außerhalb der erkannten Funktionen"
            );
        }

        // Eigene Pools: im selben Rumpf angelegt, nie der App-Pool.
        for name in OWN_POOL {
            let body = body_of(&fns, name);
            let flat = compact(body);
            for (at, _) in flat.match_indices(".close().await") {
                let receiver = flat[..at]
                    .rsplit(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.'))
                    .next()
                    .unwrap_or_default();
                assert_ne!(receiver, "state.db", "{name}: schließt den App-Pool");
                assert!(
                    body.contains(&format!("let {receiver} ")),
                    "{name}: {receiver} ist nicht im Rumpf angelegt"
                );
            }
        }
    }

    // --- INT-10: Umzug ohne verlorene Writes (D-07/D-08) ---

    fn int10_dir(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("bandcal_test_int10_{tag}_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create dir");
        dir
    }

    /// Datei-Pool mit den Einstellungen des App-Pools (`db.rs`: WAL,
    /// `foreign_keys`, mehrere Verbindungen) und dem Schema der Migrationen,
    /// dazu eine Nummerntabelle und rund 8 MB Ballast, damit eine Kopie
    /// messbar lange läuft.
    async fn wal_file_pool(path: &std::path::Path) -> sqlx::SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(path)
                    .create_if_missing(true)
                    .foreign_keys(true)
                    .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal),
            )
            .await
            .expect("create WAL file pool");
        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .expect("migrations");
        for statement in [
            "CREATE TABLE int10_writes (n INTEGER PRIMARY KEY)",
            "CREATE TABLE int10_ballast (data BLOB NOT NULL)",
            "WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM c WHERE i < 2048) \
             INSERT INTO int10_ballast (data) SELECT randomblob(4096) FROM c",
        ] {
            sqlx::query(statement)
                .execute(&pool)
                .await
                .expect("prepare int10 tables");
        }
        pool
    }

    struct ContinuousWriter {
        confirmed: std::sync::Arc<std::sync::Mutex<Vec<i64>>>,
        task: tauri::async_runtime::JoinHandle<sqlx::Error>,
    }

    impl ContinuousWriter {
        fn count(&self) -> usize {
            self.confirmed.lock().expect("writer log").len()
        }

        /// Wartet, bis mindestens `count` Nummern bestätigt sind.
        async fn wait_for(&self, count: usize) {
            for _ in 0..10_000 {
                if self.count() >= count {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            panic!(
                "Schreiber kommt nicht voran: {} bestätigte Nummern",
                self.count()
            );
        }

        /// Wartet auf das Ende des Schreibers: alle bestätigten Nummern und der
        /// Fehler, an dem er endete.
        async fn finish(self) -> (Vec<i64>, sqlx::Error) {
            let error = self.task.await.expect("writer task");
            let confirmed = self.confirmed.lock().expect("writer log").clone();
            (confirmed, error)
        }
    }

    /// Fügt Zeilen mit fortlaufender Nummer ein, merkt sich jede mit `Ok`
    /// bestätigte Nummer und endet beim ersten Fehler.
    fn spawn_continuous_writer(pool: &sqlx::SqlitePool) -> ContinuousWriter {
        let pool = pool.clone();
        let confirmed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = confirmed.clone();
        let task = tauri::async_runtime::spawn(async move {
            let mut n: i64 = 0;
            loop {
                n += 1;
                let insert = sqlx::query("INSERT INTO int10_writes (n) VALUES (?)")
                    .bind(n)
                    .execute(&pool)
                    .await;
                match insert {
                    Ok(_) => log.lock().expect("writer log").push(n),
                    Err(e) => break e,
                }
            }
        });
        ContinuousWriter { confirmed, task }
    }

    async fn numbers_in(db: &std::path::Path) -> Vec<i64> {
        let pool = raw_file_pool(db).await;
        let numbers: Vec<i64> = sqlx::query_scalar("SELECT n FROM int10_writes ORDER BY n")
            .fetch_all(&pool)
            .await
            .expect("read int10_writes");
        pool.close().await;
        numbers
    }

    /// Jede bestätigte Nummer steht in `db`.
    async fn assert_all_confirmed_in(db: &std::path::Path, confirmed: &[i64]) {
        let copied: std::collections::HashSet<i64> = numbers_in(db).await.into_iter().collect();
        let missing = confirmed.iter().filter(|n| !copied.contains(n)).count();
        assert_eq!(
            missing,
            0,
            "{missing} von {} bestätigten Nummern fehlen in der Kopie",
            confirmed.len()
        );
    }

    #[test]
    fn int10_move_keeps_write_committed_during_move() {
        block_on(async {
            let dir = int10_dir("move");

            let source = dir.join("alt.sqlite");
            let pool = wal_file_pool(&source).await;
            let writer = spawn_continuous_writer(&pool);
            writer.wait_for(20).await;

            let part = close_and_copy_db(&pool, &source, &dir.join("neu.sqlite"))
                .await
                .expect("Kopie");

            let (confirmed, error) = writer.finish().await;
            assert!(
                matches!(error, sqlx::Error::PoolClosed),
                "der Schreiber muss am geschlossenen Pool enden: {error}"
            );
            assert_all_confirmed_in(&part, &confirmed).await;

            // Zusatzfall: eine offene Transaktion wird noch abgeschlossen.
            let source = dir.join("offen.sqlite");
            let pool = wal_file_pool(&source).await;
            let mut tx = pool.begin().await.expect("begin");
            sqlx::query("INSERT INTO int10_writes (n) VALUES (-1)")
                .execute(&mut *tx)
                .await
                .expect("insert");
            let commit = tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                tx.commit().await
            });

            let part = close_and_copy_db(&pool, &source, &dir.join("offen-neu.sqlite"))
                .await
                .expect("Kopie");

            commit.await.expect("commit task").expect("commit");
            assert_eq!(numbers_in(&part).await, vec![-1]);

            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    #[test]
    fn int10_copy_failure_restarts_on_old_db() {
        block_on(async {
            let dir = int10_dir("copy_failure");
            let source = dir.join("alt.sqlite");
            let target = dir.join("gibt-es-nicht").join("bandcal.sqlite");
            let pool = wal_file_pool(&source).await;
            sqlx::query("INSERT INTO int10_writes (n) VALUES (7)")
                .execute(&pool)
                .await
                .expect("insert");

            let error = close_and_copy_db(&pool, &source, &target)
                .await
                .expect_err("Zielordner fehlt");

            let PostCloseError::CopyFailed {
                message: ref cause, ..
            } = error
            else {
                panic!("CopyFailed erwartet: {error:?}");
            };
            let cause = cause.clone();
            match classify_path_change_result(Err(error)) {
                PathChangeOutcome::MustRestart { message } => {
                    assert!(
                        message.contains(&target.display().to_string()),
                        "Meldung ohne Pfad: {message}"
                    );
                    assert!(
                        !cause.is_empty() && message.contains(&cause),
                        "Meldung ohne Fehlertext: {message}"
                    );
                    assert!(
                        message.contains("Die bisherige Datenbank ist unverändert."),
                        "Meldung: {message}"
                    );
                }
                PathChangeOutcome::Done => panic!("Err must never classify as Done"),
            }
            assert_eq!(numbers_in(&source).await, vec![7]);
            assert!(!part_path_for(&target).exists(), "keine .part übrig");

            // Scheitert VACUUM INTO mittendrin, ist die .part schon angelegt:
            // sie muss wieder verschwinden. Dafür Seiten in der Mitte zerstören.
            let broken = dir.join("kaputt.sqlite");
            wal_file_pool(&broken).await.close().await;
            let mut bytes = std::fs::read(&broken).expect("read db");
            let start = bytes.len() / 2 / 4096 * 4096;
            bytes[start..start + 16 * 4096].fill(0xAB);
            std::fs::write(&broken, bytes).expect("damage db");
            let target = dir.join("aus-kaputt.sqlite");

            snapshot_closed_db_to_part(&broken, &target)
                .await
                .expect_err("beschädigte Quelle");
            assert!(!part_path_for(&target).exists(), "angefangene .part übrig");

            pool.close().await;
            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    #[test]
    fn int10_reset_keeps_write_committed_during_move() {
        block_on(async {
            let data_dir = int10_dir("reset");
            let default_db = data_dir.join("bandcal.sqlite");
            // Kein gültiges SQLite: wird nur kopiert, so ist der Byte-Vergleich
            // aussagekräftig.
            std::fs::write(&default_db, b"ALTBESTAND").expect("write old target");
            let source = data_dir.join("eigener-ort.sqlite");
            let pool = wal_file_pool(&source).await;
            let writer = spawn_continuous_writer(&pool);
            writer.wait_for(20).await;

            backup_existing_default_db(&data_dir)
                .await
                .expect("Sicherung");
            // Die Sicherung braucht keinen geschlossenen Pool.
            assert!(!pool.is_closed());
            let backups = collect_backup_files(&data_dir).expect("collect backups");
            assert_eq!(backups.len(), 1, "genau eine Sicherung: {backups:?}");
            assert_eq!(
                std::fs::read(&backups[0].0).expect("read backup"),
                b"ALTBESTAND"
            );

            let part = close_and_copy_db(&pool, &source, &default_db)
                .await
                .expect("Kopie");

            let (confirmed, error) = writer.finish().await;
            assert!(
                matches!(error, sqlx::Error::PoolClosed),
                "der Schreiber muss am geschlossenen Pool enden: {error}"
            );
            assert_all_confirmed_in(&part, &confirmed).await;

            let _ = std::fs::remove_dir_all(&data_dir);
        });
    }

    // --- INT-10: Sicherung bei Import und Wiederherstellen (D-09/D-33) ---

    /// Geschlossene Datenbank mit Projektschema und genau der Nummer `n`.
    async fn int10_db_with_number(path: &std::path::Path, n: i64) {
        let pool = wal_file_pool(path).await;
        sqlx::query("INSERT INTO int10_writes (n) VALUES (?)")
            .bind(n)
            .execute(&pool)
            .await
            .expect("insert");
        pool.close().await;
    }

    #[test]
    fn int10_backup_contains_last_committed_write() {
        block_on(async {
            let data_dir = int10_dir("backup_last_write");
            let db_path = data_dir.join("bandcal.sqlite");
            let import = data_dir.join("import.sqlite");
            int10_db_with_number(&import, 42).await;
            let pool = wal_file_pool(&db_path).await;
            let part = stage_import_source(&import, &db_path).await.expect("stage");

            let mut tx = pool.begin().await.expect("begin");
            sqlx::query("INSERT INTO int10_writes (n) VALUES (-1)")
                .execute(&mut *tx)
                .await
                .expect("insert");
            let commit = tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                tx.commit().await
            });

            close_backup_and_promote(&pool, &db_path, &part, &data_dir)
                .await
                .expect("Import");
            commit.await.expect("commit task").expect("commit");

            let backups = collect_backup_files(&data_dir).expect("collect backups");
            assert_eq!(backups.len(), 1, "genau eine Sicherung: {backups:?}");
            assert_eq!(
                numbers_in(&backups[0].0).await,
                vec![-1],
                "Sicherung ohne den letzten gespeicherten Stand"
            );
            assert_eq!(numbers_in(&db_path).await, vec![42]);
            assert!(!part.exists(), "vorbereitete Kopie übrig");

            let _ = std::fs::remove_dir_all(&data_dir);
        });
    }

    #[test]
    fn int10_backup_failure_aborts_import() {
        block_on(async {
            let dir = int10_dir("backup_failure");
            let db_path = dir.join("bandcal.sqlite");
            let import = dir.join("import.sqlite");
            int10_db_with_number(&import, 42).await;

            // Aufbau 1: der Datenordner für die Sicherungen fehlt.
            int10_db_with_number(&db_path, 7).await;
            let pool = raw_file_pool(&db_path).await;
            let part = stage_import_source(&import, &db_path).await.expect("stage");

            let error =
                close_backup_and_promote(&pool, &db_path, &part, &dir.join("gibt-es-nicht"))
                    .await
                    .expect_err("Sicherung muss scheitern");

            assert!(
                matches!(error, PostCloseError::BackupFailed { .. }),
                "BackupFailed erwartet: {error:?}"
            );
            assert_eq!(numbers_in(&db_path).await, vec![7], "alter Stand ersetzt");
            assert!(!part.exists(), "vorbereitete Kopie übrig");

            // Aufbau 2: das Ziel der Sicherung ist blockiert, ältere Sicherungen
            // liegen vor, eine mehr als die Rotation behält.
            let data_dir = dir.join("daten");
            std::fs::create_dir_all(&data_dir).expect("create data dir");
            for n in 0..=BACKUP_KEEP {
                let old = data_dir.join(format!("{BACKUP_PREFIX}20200101-10000{n}"));
                std::fs::write(old, b"alt").expect("write old backup");
            }
            // Der Name trägt die Uhrzeit: jede Sekunde der nächsten zwei Minuten
            // mit einem nicht leeren Ordner belegen.
            let now = chrono::Local::now();
            for second in -1..=120 {
                let stamp = (now + chrono::Duration::seconds(second)).format("%Y%m%d-%H%M%S");
                let blocked = data_dir.join(format!("{BACKUP_PREFIX}{stamp}"));
                std::fs::create_dir_all(blocked.join("belegt")).expect("block target");
            }
            let pool = raw_file_pool(&db_path).await;
            let part = stage_import_source(&import, &db_path).await.expect("stage");

            let error = close_backup_and_promote(&pool, &db_path, &part, &data_dir)
                .await
                .expect_err("Sicherung muss scheitern");

            assert!(
                matches!(error, PostCloseError::BackupFailed { .. }),
                "BackupFailed erwartet: {error:?}"
            );
            assert_eq!(numbers_in(&db_path).await, vec![7], "alter Stand ersetzt");
            assert!(!part.exists(), "vorbereitete Kopie übrig");
            let kept = collect_backup_files(&data_dir).expect("collect backups");
            assert_eq!(
                kept.len(),
                BACKUP_KEEP + 1,
                "alte Sicherungen wegrotiert: {kept:?}"
            );
            let halves: Vec<_> = std::fs::read_dir(&data_dir)
                .expect("read data dir")
                .map(|e| e.expect("dir entry").file_name())
                .filter(|name| name.to_string_lossy().ends_with(".part"))
                .collect();
            assert!(halves.is_empty(), "halbe Sicherung übrig: {halves:?}");

            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    #[test]
    fn int10_backup_failed_classifies_as_restart() {
        let error = PostCloseError::BackupFailed {
            message: "Platte voll".to_string(),
        };
        match classify_path_change_result(Err(error)) {
            PathChangeOutcome::MustRestart { message } => {
                for expected in [
                    "Platte voll",
                    "hat nicht stattgefunden",
                    "die bisherigen Daten sind unverändert",
                ] {
                    assert!(message.contains(expected), "{expected:?} fehlt: {message}");
                }
            }
            PathChangeOutcome::Done => panic!("Err must never classify as Done"),
        }
    }

    #[test]
    fn int10_restore_source_survives_rotation() {
        block_on(async {
            let data_dir = int10_dir("restore_rotation");
            let db_path = data_dir.join("bandcal.sqlite");
            // BACKUP_KEEP ältere Sicherungen, die älteste ist die Quelle.
            let source = data_dir.join(format!("{BACKUP_PREFIX}20200101-100000"));
            int10_db_with_number(&source, 42).await;
            for n in 1..BACKUP_KEEP {
                let newer = data_dir.join(format!("{BACKUP_PREFIX}20200101-10000{n}"));
                std::fs::write(newer, b"alt").expect("write newer backup");
            }
            int10_db_with_number(&db_path, 7).await;
            let pool = raw_file_pool(&db_path).await;
            let part = stage_import_source(&source, &db_path).await.expect("stage");

            close_backup_and_promote(&pool, &db_path, &part, &data_dir)
                .await
                .expect("Wiederherstellung");

            assert!(!source.exists(), "die Quelle muss wegrotiert sein");
            assert_eq!(numbers_in(&db_path).await, vec![42]);
            // Der Stand davor lässt sich zurückholen.
            let backups = collect_backup_files(&data_dir).expect("collect backups");
            assert_eq!(backups.len(), BACKUP_KEEP, "Sicherungen: {backups:?}");
            assert_eq!(numbers_in(&backups[0].0).await, vec![7]);

            let _ = std::fs::remove_dir_all(&data_dir);
        });
    }

    /// Lesen und Schreiben bleiben erlaubt, Ersetzen nicht: so wie ein
    /// Virenscanner oder Sync-Client die Datei hält.
    #[cfg(windows)]
    fn lock_against_replace(path: &std::path::Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ_WRITE: u32 = 0x1 | 0x2;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ_WRITE)
            .open(path)
            .expect("lock file")
    }

    /// Scheitert erst der Austausch, darf keine Sicherung verloren sein, auch
    /// nicht die älteste, aus der gerade wiederhergestellt werden sollte.
    #[cfg(windows)]
    #[test]
    fn int10_failed_promote_keeps_all_backups() {
        block_on(async {
            let data_dir = int10_dir("failed_promote");
            let db_path = data_dir.join("bandcal.sqlite");
            let source = data_dir.join(format!("{BACKUP_PREFIX}20200101-100000"));
            int10_db_with_number(&source, 42).await;
            for n in 1..BACKUP_KEEP {
                let newer = data_dir.join(format!("{BACKUP_PREFIX}20200101-10000{n}"));
                std::fs::write(newer, b"alt").expect("write newer backup");
            }
            let before = collect_backup_files(&data_dir).expect("collect backups");
            int10_db_with_number(&db_path, 7).await;
            let pool = raw_file_pool(&db_path).await;
            let part = stage_import_source(&source, &db_path).await.expect("stage");
            let lock = lock_against_replace(&db_path);

            let error = close_backup_and_promote(&pool, &db_path, &part, &data_dir)
                .await
                .expect_err("Austausch muss scheitern");
            drop(lock);
            assert!(!part.exists(), "vorbereitete Kopie übrig");

            assert!(
                matches!(error, PostCloseError::RenameFailed { .. }),
                "RenameFailed erwartet: {error:?}"
            );
            assert_eq!(numbers_in(&db_path).await, vec![7], "alter Stand verändert");
            assert_eq!(numbers_in(&source).await, vec![42], "Quelle verloren");
            let after = collect_backup_files(&data_dir).expect("collect backups");
            assert_eq!(after.len(), before.len(), "Sicherungen: {after:?}");

            let _ = std::fs::remove_dir_all(&data_dir);
        });
    }

    /// War die vorbereitete Kopie nach dem Fehler schon weg, kann der Austausch
    /// trotzdem stattgefunden haben (Netzlaufwerk). Die Sicherung ist dann
    /// vielleicht die einzige Kopie des alten Stands.
    #[test]
    fn int10_unclear_promote_keeps_new_backup() {
        block_on(async {
            let data_dir = int10_dir("unclear_promote");
            let db_path = data_dir.join("bandcal.sqlite");
            int10_db_with_number(&db_path, 7).await;
            let pool = raw_file_pool(&db_path).await;

            close_backup_and_promote(&pool, &db_path, &data_dir.join("weg.part"), &data_dir)
                .await
                .expect_err("Austausch muss scheitern");

            let backups = collect_backup_files(&data_dir).expect("collect backups");
            assert_eq!(backups.len(), 1, "Sicherungen: {backups:?}");
            assert_eq!(numbers_in(&backups[0].0).await, vec![7]);

            let _ = std::fs::remove_dir_all(&data_dir);
        });
    }

    /// Zurücksetzen: vor dem Austausch wird nichts wegrotiert.
    #[test]
    fn int10_reset_backup_does_not_rotate_early() {
        block_on(async {
            let data_dir = int10_dir("reset_rotation");
            std::fs::write(data_dir.join("bandcal.sqlite"), b"ALTBESTAND").expect("write default");
            for n in 0..BACKUP_KEEP {
                let old = data_dir.join(format!("{BACKUP_PREFIX}20200101-10000{n}"));
                std::fs::write(old, b"alt").expect("write old backup");
            }

            backup_existing_default_db(&data_dir)
                .await
                .expect("Sicherung");

            let backups = collect_backup_files(&data_dir).expect("collect backups");
            assert_eq!(backups.len(), BACKUP_KEEP + 1, "Sicherungen: {backups:?}");

            let _ = std::fs::remove_dir_all(&data_dir);
        });
        let reset = compact(body_of(&functions(&production_source()), "reset_db_path"));
        let promote = reset.find("promote_or_drop_backup(").expect("Austausch");
        let rotate = reset.find("rotate_import_backups(").expect("Rotation");
        assert!(promote < rotate, "Rotation vor dem Austausch");
    }

    /// Rumpf des ersten Blocks hinter `head`, per Klammerzählung.
    fn block_after<'a>(flat: &'a str, head: &str) -> &'a str {
        let from = flat.find(head).unwrap_or_else(|| panic!("{head} fehlt"));
        let open = from + flat[from..].find('{').expect("block start");
        let mut depth = 0;
        for (i, c) in flat[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                return &flat[open..=open + i];
            }
        }
        panic!("{head}: Block ohne Ende");
    }

    /// E-1/D-03: jede Stelle, die die Config schreibt, setzt den Merker.
    #[test]
    fn e1_all_config_writers_set_marker() {
        let flat = compact(&production_source());
        let writers: Vec<&str> = flat.split("write_config(").skip(1).collect();
        assert_eq!(writers.len(), 4, "Zahl der Schreibstellen");
        for after in writers {
            let literal = after
                .strip_prefix("&data_dir,&crate::config::DbConfig{")
                .unwrap_or_else(|| panic!("kein DbConfig-Literal: {:.80}", after));
            let literal = &literal[..literal.find('}').expect("Ende des Literals")];
            assert!(literal.contains("db_path_literal:true"), "{literal}");
        }
        // Damit die Verneinung in `int10_no_err_after_close` nicht leer läuft.
        assert_eq!(
            flat.matches("write_config(&data_dir,&crate::config::DbConfig{db_path:Some")
                .count(),
            2
        );
    }

    #[test]
    fn int10_no_err_after_close() {
        let src = production_source();
        let fns = functions(&src);
        let no_err = |place: &str, section: &str| {
            assert!(!section.contains('?'), "{place}: `?` nach close()");
            assert!(
                !section.contains("returnErr"),
                "{place}: `return Err` nach close()"
            );
        };

        // Quelle der Kopie ist immer die Datei, die der App-Pool geöffnet hat.
        for (name, call) in [
            (
                "finish_db_path_change",
                "close_and_copy_db(&state.db,&state.db_path,&new_db_path)",
            ),
            (
                "reset_db_path",
                "close_and_copy_db(&state.db,&state.db_path,&default_db)",
            ),
        ] {
            let flat = compact(body_of(&fns, name));
            let at = flat
                .find(call)
                .unwrap_or_else(|| panic!("{name}: {call} fehlt"));
            let after = &flat[at..];
            no_err(name, after);

            // D-08: Config zuletzt.
            let promote = after
                .find("promote_part_file(")
                .or_else(|| after.find("promote_or_drop_backup("))
                .unwrap_or_else(|| panic!("{name}: Umbenennen fehlt"));
            let config = after
                .find("write_config(")
                .unwrap_or_else(|| panic!("{name}: write_config fehlt"));
            assert!(promote < config, "{name}: Config vor dem Umbenennen");
            assert!(
                !flat[..at]
                    .contains("write_config(&data_dir,&crate::config::DbConfig{db_path:Some"),
                "{name}: neue Config vor der Kopie"
            );
        }

        // Import und Wiederherstellen: nach dem Kern nur noch Neustart.
        for (name, call) in [
            (
                "import_database",
                "close_backup_and_promote(&state.db,&db_path,&import_part,&data_dir",
            ),
            (
                "restore_backup",
                "close_backup_and_promote(&state.db,&state.db_path,&part,&data_dir",
            ),
        ] {
            let flat = compact(body_of(&fns, name));
            let at = flat
                .find(call)
                .unwrap_or_else(|| panic!("{name}: {call} fehlt"));
            let after = &flat[at..];
            no_err(name, after);
            assert!(
                after.contains("restart_after_post_close_failure("),
                "{name}: Fehler des Kerns führt nicht in den Neustart"
            );
        }
        assert!(
            compact(body_of(&fns, "import_database")).contains("letdb_path=state.db_path.clone();"),
            "import_database: db_path ist nicht die Datei des App-Pools"
        );

        let reset = compact(body_of(&fns, "reset_db_path"));
        // D-08: die Sicherung des Ziels bricht sauber ab, bevor geschlossen wird.
        let backup = reset
            .find("backup_existing_default_db(&data_dir).await?;")
            .expect("reset_db_path: Sicherung mit Abbruch fehlt");
        assert!(
            backup < reset.find("close_and_copy_db(").expect("close_and_copy_db"),
            "Sicherung erst nach dem Schließen"
        );
        // Zweig „liegt schon am Standardort“: nur bis zum Ende dieses Zweigs.
        let branch = block_after(&reset, "if!is_custom_db_path(");
        let close = branch
            .find(".close().await")
            .expect("close im ersten Zweig");
        no_err("reset_db_path (Standardort)", &branch[close..]);
    }

    #[test]
    fn list_backups_returns_at_most_three_newest_first() {
        let dir = std::env::temp_dir().join(format!(
            "bandcal_test_list_backups_{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("create dir");

        let sizes = [10u64, 20, 30, 40, 50];
        for (n, size) in sizes.iter().enumerate() {
            let path = dir.join(format!("{}20260801-10000{}", BACKUP_PREFIX, n + 1));
            std::fs::write(&path, vec![0u8; *size as usize]).expect("write backup");
        }

        let list = build_backup_list(&dir, true).expect("build_backup_list");

        assert_eq!(list.directory, dir.to_string_lossy().to_string());
        assert!(list.db_is_custom, "db_is_custom must be passed through");
        assert_eq!(list.entries.len(), 3, "at most BACKUP_KEEP entries");

        // Newest first (matches collect_backup_files's sort order).
        assert_eq!(list.entries[0].size_bytes, 50);
        assert_eq!(list.entries[1].size_bytes, 40);
        assert_eq!(list.entries[2].size_bytes, 30);

        assert!(
            list.entries.iter().all(|e| !e.created_at.is_empty()),
            "every entry must carry a non-empty created_at derived from its suffix"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    // --- E-1/D-05: Naht von Start zu Start ---

    /// Start wie `setup_db`: Config auflösen, dann öffnen und migrieren.
    async fn e1_start(data_dir: &std::path::Path) -> (sqlx::SqlitePool, std::path::PathBuf) {
        let (db_path, is_network, _) =
            crate::db::resolve_db_target(data_dir, false).expect("Pfad auflösen");
        let (pool, _) = crate::db::open_and_migrate(&db_path, is_network)
            .await
            .expect("Datenbank öffnen");
        (pool, db_path)
    }

    /// Nummern, wie die geöffnete Verbindung sie sieht. Die Nummer ist die `id`
    /// eines Mitglieds: die Datenbank bleibt strukturgleich mit den Migrationen
    /// und besteht damit die Importprüfung.
    async fn e1_numbers(pool: &sqlx::SqlitePool) -> Vec<i64> {
        sqlx::query_scalar("SELECT id FROM members ORDER BY id")
            .fetch_all(pool)
            .await
            .expect("read members")
    }

    async fn e1_insert(pool: &sqlx::SqlitePool, n: i64) {
        sqlx::query("INSERT INTO members (id, name, email) VALUES (?, ?, ?)")
            .bind(n)
            .bind(format!("Mitglied {n}"))
            .bind(format!("m{n}@example.com"))
            .execute(pool)
            .await
            .expect("insert");
    }

    /// Nummern in der geschlossenen Datei `db`.
    async fn e1_numbers_in(db: &std::path::Path) -> Vec<i64> {
        let pool = raw_file_pool(db).await;
        let numbers = e1_numbers(&pool).await;
        pool.close().await;
        numbers
    }

    /// Datenbank mit Nummer `n` als `root/folder/bandcal.sqlite`.
    async fn e1_db(root: &std::path::Path, folder: &str, n: i64) -> std::path::PathBuf {
        let dir = root.join(folder);
        std::fs::create_dir_all(&dir).expect("create dir");
        let db = dir.join("bandcal.sqlite");
        make_migrated_db(&db).await;
        let pool = raw_file_pool(&db).await;
        sqlx::query("PRAGMA journal_mode = WAL")
            .execute(&pool)
            .await
            .expect("WAL wie im Betrieb");
        e1_insert(&pool, n).await;
        pool.close().await;
        db
    }

    #[test]
    fn e1_move_and_reset_follow_opened_file() {
        block_on(async {
            // „neu“: Config mit Merker, geöffnet wird `quelle%20a`.
            // „Bestand“: altes Format ohne Merker, geöffnet wird `quelle a`.
            for (run, marker) in [("neu", true), ("Bestand", false)] {
                let root = int10_dir("e1_naht_umzug");
                let data_dir = root.join("daten");
                std::fs::create_dir_all(&data_dir).expect("create data dir");
                let literal = e1_db(&root, "quelle%20a", 1).await;
                let decoded = e1_db(&root, "quelle a", 99).await;
                let ziel_decoy = e1_db(&root, "ziel b", 98).await;
                if marker {
                    crate::config::write_config(
                        &data_dir,
                        &crate::config::DbConfig {
                            db_path: Some(literal.to_string_lossy().to_string()),
                            db_path_literal: true,
                        },
                    )
                    .expect("write config");
                } else {
                    let old = serde_json::json!({ "db_path": literal.to_string_lossy() });
                    std::fs::write(crate::config::config_path(&data_dir), old.to_string())
                        .expect("write old config");
                }
                let (source, opened, unopened, unopened_number) = if marker {
                    (&literal, 1, &decoded, 99)
                } else {
                    (&decoded, 99, &literal, 1)
                };
                let unopened_before = std::fs::read(unopened).expect("read unopened");
                let decoy_before = std::fs::read(&ziel_decoy).expect("read decoy");

                let (pool, db_path) = e1_start(&data_dir).await;
                assert_eq!(&db_path, source, "{run}: erster Start, Pfad");
                assert_eq!(
                    e1_numbers(&pool).await,
                    vec![opened],
                    "{run}: erster Start, geöffnete Datei"
                );
                e1_insert(&pool, 2).await;

                // Umzug in der Reihenfolge von `finish_db_path_change`.
                let target = root.join("ziel%20b").join("bandcal.sqlite");
                std::fs::create_dir_all(root.join("ziel%20b")).expect("create target dir");
                let part = close_and_copy_db(&pool, &db_path, &target)
                    .await
                    .expect("Kopie");
                promote_part_file(&part, &target).expect("Umbenennen");
                remove_wal_shm_siblings(&target);
                crate::config::write_config(
                    &data_dir,
                    &crate::config::DbConfig {
                        db_path: Some(target.to_string_lossy().to_string()),
                        db_path_literal: true,
                    },
                )
                .expect("write config");

                let (pool, db_path) = e1_start(&data_dir).await;
                assert_eq!(db_path, target, "{run}: nach dem Umzug, Pfad");
                let mut expected = vec![opened, 2];
                expected.sort_unstable();
                assert_eq!(
                    e1_numbers(&pool).await,
                    expected,
                    "{run}: nach dem Umzug, Stand"
                );
                e1_insert(&pool, 3).await;

                // Zurücksetzen in der Reihenfolge von `reset_db_path`.
                let default_db = data_dir.join("bandcal.sqlite");
                assert!(
                    is_custom_db_path(&db_path, &data_dir),
                    "{run}: eigener Pfad"
                );
                let default_backup = backup_existing_default_db(&data_dir)
                    .await
                    .expect("Sicherung Standardort");
                let part = close_and_copy_db(&pool, &db_path, &default_db)
                    .await
                    .expect("Kopie");
                promote_or_drop_backup(&part, &default_db, default_backup.as_deref())
                    .expect("Umbenennen");
                remove_wal_shm_siblings(&default_db);
                let _ = rotate_import_backups(&data_dir, BACKUP_KEEP);
                crate::config::write_config(
                    &data_dir,
                    &crate::config::DbConfig {
                        db_path: None,
                        db_path_literal: true,
                    },
                )
                .expect("write config");

                let (pool, db_path) = e1_start(&data_dir).await;
                assert_eq!(db_path, default_db, "{run}: nach dem Zurücksetzen, Pfad");
                expected.push(3);
                expected.sort_unstable();
                assert_eq!(
                    e1_numbers(&pool).await,
                    expected,
                    "{run}: nach dem Zurücksetzen, Stand"
                );
                pool.close().await;

                assert_eq!(
                    e1_numbers_in(&default_db).await,
                    expected,
                    "{run}: Standardort"
                );
                assert!(
                    std::fs::read(unopened).expect("read unopened") == unopened_before,
                    "{run}: nicht geöffnete Quelle verändert"
                );
                assert!(
                    std::fs::read(&ziel_decoy).expect("read decoy") == decoy_before,
                    "{run}: Köder in `ziel b` verändert"
                );
                assert_eq!(
                    e1_numbers_in(unopened).await,
                    vec![unopened_number],
                    "{run}"
                );
                assert_eq!(e1_numbers_in(&ziel_decoy).await, vec![98], "{run}");

                let _ = std::fs::remove_dir_all(&root);
            }
        });
    }

    /// Migrationsstand der laufenden Datenbank, wie ihn `import_database` und
    /// `restore_backup` vor dem Schließen lesen.
    async fn e1_migration_version(pool: &sqlx::SqlitePool) -> i64 {
        sqlx::query_scalar::<_, Option<i64>>("SELECT MAX(version) FROM _sqlx_migrations")
            .fetch_one(pool)
            .await
            .expect("migration version")
            .expect("angewendete Migrationen")
    }

    /// Kern von `import_database` und `restore_backup` in deren Reihenfolge:
    /// prüfen, vorbereiten, schließen, sichern, austauschen.
    async fn e1_replace_db(
        pool: &sqlx::SqlitePool,
        db_path: &std::path::Path,
        source: &std::path::Path,
        data_dir: &std::path::Path,
    ) {
        let expected_version = e1_migration_version(pool).await;
        let part = stage_and_check_import(source, db_path, data_dir, expected_version)
            .await
            .expect("Quelle gültig");
        close_backup_and_promote(pool, db_path, &part, data_dir)
            .await
            .expect("Austausch");
    }

    #[test]
    fn e1_import_and_restore_hit_opened_file() {
        block_on(async {
            let root = int10_dir("e1_naht_import");
            let data_dir = root.join("daten");
            std::fs::create_dir_all(&data_dir).expect("create data dir");
            let opened = e1_db(&root, "quelle%20a", 1).await;
            let decoy = e1_db(&root, "quelle a", 99).await;
            let import = e1_db(&root, "import%20c", 42).await;
            let import_decoy = e1_db(&root, "import c", 97).await;
            crate::config::write_config(
                &data_dir,
                &crate::config::DbConfig {
                    db_path: Some(opened.to_string_lossy().to_string()),
                    db_path_literal: true,
                },
            )
            .expect("write config");
            let decoy_before = std::fs::read(&decoy).expect("read decoy");
            let import_decoy_before = std::fs::read(&import_decoy).expect("read decoy");

            let (pool, db_path) = e1_start(&data_dir).await;
            assert_eq!(db_path, opened, "erster Start, Pfad");
            assert_eq!(e1_numbers(&pool).await, vec![1], "erster Start");
            e1_insert(&pool, 2).await;

            e1_replace_db(&pool, &db_path, &import, &data_dir).await;

            let (pool, db_path) = e1_start(&data_dir).await;
            assert_eq!(db_path, opened, "nach dem Import, Pfad");
            assert_eq!(e1_numbers(&pool).await, vec![42], "nach dem Import, Stand");
            let backups = collect_backup_files(&data_dir).expect("collect backups");
            assert_eq!(backups.len(), 1, "genau eine Sicherung: {backups:?}");
            assert_eq!(
                e1_numbers_in(&backups[0].0).await,
                vec![1, 2],
                "Sicherung des Imports"
            );

            // Der Name trägt nur Sekunden: älter benennen statt warten, sonst
            // ersetzt die Sicherung beim Wiederherstellen ihre eigene Quelle.
            let older = data_dir.join(format!("{BACKUP_PREFIX}20200101-000000"));
            std::fs::rename(&backups[0].0, &older).expect("rename backup");
            let source = collect_backup_files(&data_dir).expect("collect backups")[0]
                .0
                .clone();
            assert_eq!(source, older);
            assert!(is_managed_backup_path(&source, &data_dir));

            e1_replace_db(&pool, &db_path, &source, &data_dir).await;

            let (pool, db_path) = e1_start(&data_dir).await;
            assert_eq!(db_path, opened, "nach dem Wiederherstellen, Pfad");
            assert_eq!(
                e1_numbers(&pool).await,
                vec![1, 2],
                "nach dem Wiederherstellen, Stand"
            );
            pool.close().await;

            assert_eq!(e1_numbers_in(&opened).await, vec![1, 2]);
            let backups = collect_backup_files(&data_dir).expect("collect backups");
            assert_eq!(backups.len(), 2, "zwei Sicherungen: {backups:?}");
            assert_eq!(
                e1_numbers_in(&backups[0].0).await,
                vec![42],
                "Sicherung des Wiederherstellens"
            );
            assert!(
                std::fs::read(&decoy).expect("read decoy") == decoy_before,
                "Köder in `quelle a` verändert"
            );
            assert!(
                std::fs::read(&import_decoy).expect("read decoy") == import_decoy_before,
                "Köder in `import c` verändert"
            );
            assert_eq!(e1_numbers_in(&decoy).await, vec![99]);
            assert_eq!(e1_numbers_in(&import_decoy).await, vec![97]);

            let _ = std::fs::remove_dir_all(&root);
        });
    }

    // --- SEC-10 / D-12: Verbindungsadressen nicht über `update_setting` ---

    /// Alle Zeilen einer Tabelle, jede Spalte als `quote()`, damit NULL mitzählt.
    async fn sec10_dump(pool: &sqlx::SqlitePool, table: &'static str) -> Vec<String> {
        let columns: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT name FROM pragma_table_info('{table}')"
        )))
        .fetch_all(pool)
        .await
        .expect("columns");
        assert!(!columns.is_empty(), "{table}");
        let row: Vec<String> = columns.iter().map(|c| format!("quote({c})")).collect();
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT {} FROM {table} ORDER BY rowid",
            row.join(" || ',' || ")
        )))
        .fetch_all(pool)
        .await
        .expect("rows")
    }

    async fn sec10_connection_state(pool: &sqlx::SqlitePool) -> Vec<Vec<String>> {
        let mut state = Vec::new();
        for table in [
            "settings",
            "icloud_event_forwards",
            "icloud_event_forwards_detached",
            "caldav_push_log",
        ] {
            state.push(sec10_dump(pool, table).await);
        }
        state
    }

    #[test]
    fn sec10_locked_caldav_keys_are_rejected() {
        const LOCKED: &str = "Diese Einstellung wird beim Verbinden mit dem Kalender gesetzt \
                              und lässt sich nicht direkt ändern.";
        block_on(async {
            let pool = sc6_connection_pool().await;
            sc6_exec(
                &pool,
                "UPDATE settings SET caldav_calendar_name = 'Band' WHERE id = 1",
            )
            .await;
            let state = int10_state(pool);
            let before = sec10_connection_state(&state.db).await;

            for (key, valid) in [
                ("caldav_server_url", "https://p02.example.com"),
                ("caldav_calendar_path", "/cal2/"),
                ("caldav_principal_path", "/2/principal/"),
                ("caldav_calendar_name", "Privat"),
                ("caldav_blocker_calendar_path", "/block2/"),
            ] {
                for value in [valid, "", "https://evil.example/x/"] {
                    let err = update_setting_guarded(&state, key, value.to_string())
                        .await
                        .expect_err(key);
                    // Der Blocker-Kalender war nie ein Schlüssel von `update_setting`.
                    if key != "caldav_blocker_calendar_path" {
                        assert_eq!(err.to_string(), LOCKED, "{key} = {value:?}");
                    }
                    assert_eq!(
                        sec10_connection_state(&state.db).await,
                        before,
                        "{key} = {value:?}"
                    );
                }
            }
        });
    }

    // --- SEC-10 / D-13: der Datenbankordner kommt nur aus dem nativen Dialog ---

    const SEC10_CHOOSE_AGAIN: &str = "Bitte wähle den Speicherort erneut aus.";

    fn sec10_taken(pending: &PendingDbFolder) -> Option<std::path::PathBuf> {
        match take_pending_db_folder(pending) {
            Ok(folder) => Some(folder),
            Err(e) => {
                assert_eq!(e.to_string(), SEC10_CHOOSE_AGAIN);
                None
            }
        }
    }

    #[test]
    fn sec10_pending_folder_is_used_once() {
        let pending = PendingDbFolder::default();
        assert_eq!(sec10_taken(&pending), None, "ohne Auswahl");

        let folder = std::path::PathBuf::from("D:/Geteilt/Band");
        pending.remember(folder.clone());
        assert_eq!(sec10_taken(&pending), Some(folder));
        assert_eq!(sec10_taken(&pending), None, "nur einmal");
    }

    #[test]
    fn sec10_busy_refusal_keeps_the_folder() {
        use std::time::Duration;
        block_on(async {
            let state = int10_state(mem_pool().await);
            let pending = PendingDbFolder::default();
            let folder = std::path::PathBuf::from("D:/Geteilt/Band");
            pending.remember(folder.clone());
            let short = Duration::from_millis(50);

            let sync = state.try_begin_cancellable().expect("Sync-Lock frei");
            let err = claim_pending_db_folder(acquire_db_replace(&state, short), &pending)
                .await
                .expect_err("während eines Syncs muss abgelehnt werden");
            assert!(err.to_string().contains("Sync"), "{err}");
            drop(sync);

            // Belegtes Gate: dieselbe Ablehnung wie bei einem laufenden Versand.
            let db_use = crate::guards::enter_db_use().await;
            claim_pending_db_folder(acquire_db_replace(&state, short), &pending)
                .await
                .expect_err("während eines Versands muss abgelehnt werden");
            drop(db_use);

            let (_guards, claimed) = claim_pending_db_folder(
                acquire_db_replace(&state, Duration::from_secs(30)),
                &pending,
            )
            .await
            .expect("der Ordner muss beide Ablehnungen überstehen");
            assert_eq!(claimed, folder);
            assert_eq!(sec10_taken(&pending), None, "danach verbraucht");
        });
    }

    #[test]
    fn sec10_new_choice_replaces_old() {
        let pending = PendingDbFolder::default();
        pending.remember("D:/alt".into());
        pending.remember("D:/neu".into());
        assert_eq!(sec10_taken(&pending), Some("D:/neu".into()));

        pending.remember("D:/alt".into());
        pending.clear();
        assert_eq!(sec10_taken(&pending), None);

        // Der Dialogweg braucht ein AppHandle: Reihenfolge per Quelltext.
        let src = production_source();
        let fns = functions(&src);
        let flat = compact(body_of(&fns, "change_db_path"));
        let at = |needle: &str| {
            flat.find(needle)
                .unwrap_or_else(|| panic!("change_db_path: {needle} fehlt"))
        };
        assert!(at("pending.clear();") < at("blocking_pick_folder()"));
        assert_eq!(flat.matches("pending.remember(").count(), 1);
        // Gemerkt wird nur im Konfliktfall.
        at("ifnew_db_path.exists(){pending.remember(folder.clone());returnOk(Some(");
    }

    /// D-13: der Command braucht ein `AppHandle`, deshalb am Quelltext. Ohne
    /// `remember` im Konfliktzweig fände `apply_db_path_change` nie einen Ordner.
    #[test]
    fn sec10_change_db_path_remembers_only_the_dialog_choice() {
        let src = production_source();
        let fns = functions(&src);
        let flat = compact(body_of(&fns, "change_db_path"));
        let at = |needle: &str| {
            flat.find(needle)
                .unwrap_or_else(|| panic!("change_db_path: {needle} fehlt"))
        };

        assert!(
            at("pending.clear();") < at(".blocking_pick_folder()"),
            "alte Wahl erst nach dem Dialog verworfen"
        );
        assert!(
            at(".blocking_pick_folder()")
                < at("ifnew_db_path.exists(){pending.remember(folder.clone());"),
            "Ordner nicht im Konfliktzweig gemerkt"
        );
        assert_eq!(flat.matches("pending.remember(").count(), 1);
    }

    #[test]
    fn sec10_apply_takes_no_path() {
        let src = production_source();
        let fns = functions(&src);
        let flat = compact(body_of(&fns, "apply_db_path_change"));
        let at = |needle: &str| {
            flat.find(needle)
                .unwrap_or_else(|| panic!("apply_db_path_change: {needle} fehlt"))
        };

        assert_eq!(
            &flat[at("(") + 1..at(")->Result<()>")],
            "app_handle:tauri::AppHandle,state:State<'_,AppState>,\
             pending:State<'_,PendingDbFolder>,action:String,"
        );

        // Unbekannte Aktion zuerst, dann Sperren, dann der Merker. `_guards`
        // hält die Sperren bis zum Funktionsende.
        let claim = at("let(_guards,folder)=claim_pending_db_folder(\
             acquire_db_replace(&state,DB_REPLACE_LOCK_WAIT),&pending");
        assert!(at("\"adopt\"|\"overwrite\"") < claim);
        assert!(
            !flat.contains("pending."),
            "Merker am Helfer vorbei angefasst"
        );
        assert!(!flat.contains("take_pending_db_folder("));

        let helper = compact(body_of(&fns, "claim_pending_db_folder"));
        let guard = helper.find("guard.await?").expect("Helfer wartet nicht");
        let take = helper
            .find("take_pending_db_folder(")
            .expect("Helfer nimmt nicht");
        assert!(guard < take, "erst die Sperren, dann der Merker");

        let lib = include_str!("../lib.rs");
        assert!(lib.contains("app.manage(commands::settings::PendingDbFolder::default());"));
    }

    // ----- D-25: Mailziel speichern und bestätigen (`trust_smtp_`) -----

    use crate::server_trust::testing::{current_smtp, with_smtp};
    use crate::server_trust::{require_smtp, ServerState, SmtpTarget};

    fn smtp_target(host: &str, port: i64, encryption: &str) -> SmtpTarget {
        SmtpTarget::new(host, port, encryption).expect("Ziel")
    }

    /// Ein fremdes Ziel, wie es eine geteilte Datenbank mitbringen kann.
    async fn smtp_row(pool: &sqlx::SqlitePool, host: &str, port: i64, encryption: &str) {
        sqlx::query(
            "UPDATE settings SET smtp_host = ?, smtp_port = ?, smtp_encryption = ? WHERE id = 1",
        )
        .bind(host)
        .bind(port)
        .bind(encryption)
        .execute(pool)
        .await
        .expect("smtp row");
    }

    async fn stored_smtp(pool: &sqlx::SqlitePool) -> (String, i64, String) {
        sqlx::query_as("SELECT smtp_host, smtp_port, smtp_encryption FROM settings WHERE id = 1")
            .fetch_one(pool)
            .await
            .expect("settings row")
    }

    /// Ob der Versand das Ziel aus der Datenbank annähme.
    async fn smtp_sendable(pool: &sqlx::SqlitePool) -> bool {
        let settings = get_settings_inner(pool).await.expect("settings");
        require_smtp(&settings).is_ok()
    }

    async fn smtp_state(pool: &sqlx::SqlitePool) -> ServerState {
        let settings = get_settings_inner(pool).await.expect("settings");
        SettingsPublic::from(settings).smtp_server.state
    }

    #[test]
    fn trust_smtp_save_confirms_shown_values() {
        block_on(async {
            let pool = mem_pool().await;
            smtp_row(&pool, "fremd.example", 25, "NONE").await;
            for sql in [
                "CREATE TABLE updates (n INTEGER)",
                "CREATE TRIGGER count_updates AFTER UPDATE ON settings \
                 BEGIN INSERT INTO updates VALUES (1); END",
            ] {
                sqlx::query(sql).execute(&pool).await.expect("trigger");
            }
            with_smtp(None, async {
                for (changed, host, port, encryption) in [
                    ("host", "smtp.example.org", 465, "SSL"),
                    ("preset", "smtp.gmail.com", 587, "STARTTLS"),
                    ("host", "Bücher.example", 2525, "STARTTLS"),
                ] {
                    save_smtp_server_inner(&pool, host, &port.to_string(), encryption, changed)
                        .await
                        .expect("save");
                    assert_eq!(
                        stored_smtp(&pool).await,
                        (host.to_string(), port, encryption.to_string())
                    );
                    assert_eq!(current_smtp(), Some(smtp_target(host, port, encryption)));
                    assert!(smtp_sendable(&pool).await, "{host}");
                    assert_eq!(smtp_state(&pool).await, ServerState::Confirmed);
                }
            })
            .await;
            let updates: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM updates")
                .fetch_one(&pool)
                .await
                .expect("count");
            assert_eq!(updates, 3, "ein UPDATE je Speichern");
        });
    }

    #[test]
    fn trust_smtp_save_port_keeps_foreign_host_blocked() {
        block_on(async {
            let pool = mem_pool().await;
            smtp_row(&pool, "fremd.example", 465, "SSL").await;
            let own = smtp_target("smtp.example.org", 465, "SSL");
            with_smtp(Some(own.clone()), async {
                for (port, encryption, changed) in [
                    ("587", "SSL", "port"),
                    ("587", "STARTTLS", "encryption"),
                    // Unveränderter Host, etwa beim Verlassen des Feldes.
                    ("587", "STARTTLS", "host"),
                ] {
                    save_smtp_server_inner(&pool, "fremd.example", port, encryption, changed)
                        .await
                        .expect("save");
                    assert_eq!(
                        stored_smtp(&pool).await,
                        ("fremd.example".to_string(), 587, encryption.to_string())
                    );
                    assert!(!smtp_sendable(&pool).await, "{changed}");
                    assert_eq!(current_smtp(), Some(own.clone()), "{changed}");
                }

                for (port, encryption, changed) in
                    [(587, "SSL", "port"), (587, "STARTTLS", "encryption")]
                {
                    save_smtp_server_inner(
                        &pool,
                        "smtp.example.org",
                        &port.to_string(),
                        encryption,
                        changed,
                    )
                    .await
                    .expect("save");
                    assert!(smtp_sendable(&pool).await, "bestätigter Host: {changed}");
                }
            })
            .await;
        });
    }

    #[test]
    fn trust_smtp_save_none_needs_click() {
        block_on(async {
            let pool = mem_pool().await;
            with_smtp(None, async {
                for changed in ["host", "preset", "port", "encryption"] {
                    save_smtp_server_inner(&pool, "mail.example", "25", "NONE", changed)
                        .await
                        .expect("save");
                    assert_eq!(
                        stored_smtp(&pool).await,
                        ("mail.example".to_string(), 25, "NONE".to_string())
                    );
                    assert!(!smtp_sendable(&pool).await, "{changed}");
                    assert_eq!(current_smtp(), None, "{changed}");
                }

                confirm_smtp_server_inner(&pool, "mail.example", 25, "NONE")
                    .await
                    .expect("Klick");
                assert!(smtp_sendable(&pool).await);

                // Der Host ist jetzt bestätigt, NONE braucht trotzdem den Klick.
                save_smtp_server_inner(&pool, "mail.example", "26", "NONE", "port")
                    .await
                    .expect("save");
                assert!(!smtp_sendable(&pool).await);
            })
            .await;
        });
    }

    #[test]
    fn trust_smtp_save_validates() {
        block_on(async {
            let pool = mem_pool().await;
            smtp_row(&pool, "smtp.example.org", 465, "SSL").await;
            let before = stored_smtp(&pool).await;
            let own = smtp_target("smtp.example.org", 465, "SSL");
            with_smtp(Some(own.clone()), async {
                for (host, port, encryption, changed) in [
                    ("mail.example:587", "587", "SSL", "host"),
                    ("user@mail.example", "587", "SSL", "host"),
                    ("mail example", "587", "SSL", "host"),
                    ("mail.example/x", "587", "SSL", "preset"),
                    ("smtp.example.org", "0", "SSL", "port"),
                    ("new.example.org", "587", "TLS", "host"),
                    ("new.example.org", "587", "SSL", "password"),
                ] {
                    let r = save_smtp_server_inner(&pool, host, port, encryption, changed).await;
                    assert!(r.is_err(), "{host} {port} {encryption} {changed}");
                    assert_eq!(stored_smtp(&pool).await, before, "{host} {port}");
                    assert_eq!(current_smtp(), Some(own.clone()));
                }
                // Nur der Port ist ungültig, der Host neu.
                for port in ["0", "65536", "-1", "abc"] {
                    let err = save_smtp_server_inner(&pool, "new.example.org", port, "SSL", "host")
                        .await
                        .expect_err(port)
                        .to_string();
                    assert!(
                        err.contains("Port") && err.contains(&format!("'{port}'")),
                        "{err}"
                    );
                    assert_eq!(stored_smtp(&pool).await, before);
                    assert_eq!(current_smtp(), Some(own.clone()));
                }

                // Leerer Host: gespeichert, nichts mehr bestätigt.
                save_smtp_server_inner(&pool, "", "465", "SSL", "host")
                    .await
                    .expect("leer");
                assert_eq!(stored_smtp(&pool).await.0, "");
                assert_eq!(current_smtp(), None);
            })
            .await;
        });
    }

    #[test]
    fn trust_smtp_confirm_exact_target() {
        block_on(async {
            let pool = mem_pool().await;
            smtp_row(&pool, "fremd.example", 587, "STARTTLS").await;
            with_smtp(None, async {
                for (host, port, encryption) in [
                    ("smtp.example.org", 587, "STARTTLS"),
                    ("fremd.example", 465, "STARTTLS"),
                    ("fremd.example", 587, "NONE"),
                    ("", 587, "STARTTLS"),
                ] {
                    let r = confirm_smtp_server_inner(&pool, host, port, encryption).await;
                    assert!(r.is_err(), "{host} {port} {encryption}");
                    assert_eq!(current_smtp(), None);
                }

                smtp_row(&pool, "Bücher.example", 587, "STARTTLS").await;
                let settings = get_settings_inner(&pool).await.expect("settings");
                let shown = SettingsPublic::from(settings).smtp_server;
                assert_eq!(shown.host, "xn--bcher-kva.example");
                confirm_smtp_server_inner(&pool, &shown.host, shown.port, &shown.encryption)
                    .await
                    .expect("angezeigte Werte");
                assert!(smtp_sendable(&pool).await);
            })
            .await;
        });
    }

    #[test]
    fn trust_smtp_single_fields_confirm_nothing() {
        block_on(async {
            let pool = mem_pool().await;
            let own = smtp_target("smtp.example.org", 465, "SSL");
            for confirmed in [Some(own), None] {
                with_smtp(confirmed.clone(), async {
                    for (key, value) in [
                        ("smtp_host", "fremd.example"),
                        ("smtp_port", "2525"),
                        ("smtp_encryption", "STARTTLS"),
                        ("smtp_user", "jemand"),
                        ("smtp_password", "geheim"),
                    ] {
                        update_setting_inner(&pool, key, value.to_string())
                            .await
                            .expect("update");
                        assert_eq!(current_smtp(), confirmed, "{key}");
                    }
                    assert!(!smtp_sendable(&pool).await);
                })
                .await;
            }
        });
    }
}

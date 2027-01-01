use crate::import_check::adapt_line_endings;
use sqlx::migrate::Migrator;
use sqlx::{sqlite::SqliteConnectOptions, Pool, Row, Sqlite, SqlitePool};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::{App, Manager};

/// WR-02: Grund des Startup-Fallbacks auf die Standard-Datenbank -- speist
/// zusammen mit `AppState::startup_fallback_from` das Fallback-Banner
/// (`commands::startup::get_startup_status`), damit der Banner-Text den
/// tatsaechlich durchlaufenen Dialog-Arm nennt statt immer denselben Text.
///
/// `Unreachable`: der Elternordner des Custom-Pfads war beim Start nicht
/// erreichbar (Variante B) -- deckt auch den TOCTOU-Fall auf Netzlaufwerken
/// ab (zwischen Pruefung und tatsaechlichem Zugriff kann die Freigabe wieder
/// verschwinden).
/// `Database`: der Elternordner war erreichbar, aber die Datei selbst nicht
/// oeffenbar/migrierbar (WR-02a, Variante-A-Ausweg).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FallbackReason {
    Unreachable,
    Database,
}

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
    /// D-05: Ist die App im Standard-Fallback gestartet (weil der in
    /// `bandcal-config.json` hinterlegte Custom-Pfad unerreichbar war und der
    /// Nutzer im Startdialog "Mit Standard-Datenbank arbeiten" gewaehlt hat),
    /// steht hier der urspruenglich gewuenschte Pfad -- Quelle fuer das
    /// Fallback-Banner (`commands::startup::get_startup_status`).
    pub startup_fallback_from: Option<PathBuf>,
    /// WR-02: der Grund des Fallbacks (siehe `FallbackReason`). Gilt nur in
    /// Verbindung mit `startup_fallback_from` -- ist der Fallback aktiv, aber
    /// dieses Feld `None` (sollte strukturell nicht vorkommen), behandelt das
    /// Frontend das wie `Unreachable` (konservative Formulierung).
    pub startup_fallback_reason: Option<FallbackReason>,
    /// Vorbereitung fuer D-14 (Plan 04-04): wird hier bereits angelegt und mit
    /// `false` initialisiert. `commands::startup::get_startup_status` liest es
    /// bereits; Plan 04-04 ist der erste Aufrufer, der es aktiv auf `true` setzt.
    pub credentials_unreadable: Arc<AtomicBool>,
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

/// PERS-03: Die drei unterscheidbaren Startfehlerarten, die `setup_db` an
/// `lib.rs::run()` zurueckgibt. Mappen 1:1 auf die Dialogvarianten A/B/C aus
/// `04-UI-SPEC.md` S1. Verlaesst nie die Prozessgrenze -- kein `thiserror`,
/// keine Serialisierung noetig.
#[derive(Debug)]
pub enum StartupError {
    /// Variante A: Datenbank-/Migrationsfehler.
    Database { message: String, db_path: PathBuf },
    /// Variante B: der in der Config hinterlegte Custom-Pfad ist nicht
    /// erreichbar (Verzeichnis existiert nicht/nicht gemountet).
    UnreachablePath { requested: PathBuf },
    /// Variante C: `bandcal-config.json` ist vorhanden, konnte aber nicht
    /// gelesen werden -- entweder unparsebar (WR-03: `problem` unterscheidet,
    /// ob das Beiseitelegen geklappt hat) oder ganz unlesbar. `path` ist
    /// immer der tatsaechliche Aufenthaltsort der Datei.
    ConfigProblem {
        path: PathBuf,
        reason: String,
        problem: crate::config::ConfigProblem,
    },
}

/// Erfolgreiches Ergebnis von `setup_db`.
pub struct SetupOutcome {
    pub pool: SqlitePool,
    pub db_path: PathBuf,
    /// D-04/D-05: `Some(gewuenschter_pfad)`, wenn die App auf Nutzerwunsch
    /// ("Mit Standard-Datenbank arbeiten") mit der Standard-Datenbank statt
    /// dem eigentlich konfigurierten Custom-Pfad laeuft.
    pub fallback_from: Option<PathBuf>,
    /// D-10/D-14: `true`, wenn der Startup-Sweep (`encrypt_plaintext_credentials`)
    /// mindestens einen `enc:v1:`-Wert gefunden hat, der auf diesem Rechner nicht
    /// entschluesselbar war (anderer Windows-Benutzer/Rechner). Speist
    /// `AppState.credentials_unreadable` fuer die einmalige Post-Import-Meldung.
    pub credentials_unreadable: bool,
}

/// D-11: Idempotenter, transaktionaler Startup-Sweep -- verschluesselt jeden
/// Klartext-Rest in `smtp_password`/`caldav_password` nach den sqlx-
/// Migrationen (nicht als SQL-Migration moeglich, da DPAPI kein `.sql` kennt).
/// Greift auch fuer importierte Alt-DBs, deren `_sqlx_migrations`-Stand
/// bereits aktuell ist -- eine reine Migration wuerde diese Alt-DBs uebersehen.
///
/// Laeuft in EINER Transaktion fuer beide Spalten (D-11: transaktional), damit
/// ein Absturz mittendrin nicht eine Spalte verschluesselt und die andere im
/// Klartext zurueck laesst. Leerstrings werden NIE verschluesselt (D-11a).
///
/// Rueckgabewert `true`, wenn mindestens ein bereits vorhandener `enc:v1:`-Wert
/// auf diesem Rechner NICHT entschluesselbar war (D-10/D-14-Signal). Dieser
/// Erkennungszweig schreibt UNTER KEINEN UMSTAENDEN -- kein `UPDATE`, kein
/// Leeren -- der Ciphertext bleibt unangetastet (D-10: auf einer geteilten
/// NAS-DB wuerde ein Ueberschreiben die Zugangsdaten des anderen
/// Bandmitglieds zerstoeren).
pub(crate) async fn encrypt_plaintext_credentials(db: &SqlitePool) -> Result<bool, sqlx::Error> {
    // EINE explizit gehaltene Verbindung: `PRAGMA secure_delete` und
    // `wal_checkpoint` gelten pro Verbindung, der Pool verteilt Statements
    // sonst auf beliebige Verbindungen.
    let mut conn = db.acquire().await?;
    let mut tx = sqlx::Connection::begin(&mut *conn).await?;

    let mut prev_secure_delete: Option<i64> = None;
    let mut encrypted_any = false;

    let body = async {
        let row = sqlx::query("SELECT smtp_password, caldav_password FROM settings WHERE id = 1")
            .fetch_one(&mut *tx)
            .await?;
        // `try_get`: eine importierte Datei kann in diesen Spalten einen
        // falschen Typ tragen, das ist ein Fehler und kein Absturz.
        let smtp: String = row.try_get("smtp_password")?;
        let caldav: String = row.try_get("caldav_password")?;

        // D-11: idempotent per Praefix-Check -- leer oder bereits "enc:v1:" -> skip.
        // D-11a: is_empty() ist Pflicht -- sonst meldet die UI nach einem
        // CalDAV-Disconnect faelschlich "Passwort hinterlegt", und der Sweep waere
        // gegenueber dem Disconnect-Pfad nicht mehr idempotent.
        let needs_smtp = !smtp.is_empty() && !smtp.starts_with(crate::crypto::ENC_PREFIX);
        let needs_caldav = !caldav.is_empty() && !caldav.starts_with(crate::crypto::ENC_PREFIX);

        if needs_smtp || needs_caldav {
            let new_smtp = if needs_smtp {
                crate::crypto::encrypt_secret(&smtp).map_err(|_e| {
                    sqlx::Error::Protocol("DPAPI-Verschlüsselung fehlgeschlagen".into())
                })?
            } else {
                smtp.clone()
            };
            let new_caldav = if needs_caldav {
                crate::crypto::encrypt_secret(&caldav).map_err(|_e| {
                    sqlx::Error::Protocol("DPAPI-Verschlüsselung fehlgeschlagen".into())
                })?
            } else {
                caldav.clone()
            };
            // T3: Der Klartext darf nach dem Sweep nirgends in der DB-Datei
            // zurueckbleiben. `secure_delete` ueberschreibt freigegebene
            // Bereiche mit Nullen (Gegenstueck: `plain_update_alone_leaves_
            // cleartext_in_file_bytes`, SEC-01). EHRLICHER STAND: fuer die
            // aktuelle `settings`-Seite war die Hauptdatei auch ohne diesen
            // Schritt sauber (empirisch, kein Test kippt ohne ihn) -- er ist
            // Absicherung gegen Seitenlayout-Aenderungen, die tragende Wirkung
            // gegen die `-wal`-Reste hat der Checkpoint unten.
            // Wert merken, damit er danach wiederhergestellt werden kann.
            prev_secure_delete = Some(
                sqlx::query_scalar::<_, i64>("PRAGMA secure_delete")
                    .fetch_one(&mut *tx)
                    .await?,
            );
            sqlx::query("PRAGMA secure_delete = ON")
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE settings SET smtp_password = ?, caldav_password = ? WHERE id = 1")
                .bind(new_smtp)
                .bind(new_caldav)
                .execute(&mut *tx)
                .await?;
            encrypted_any = true;
            log::info!("Zugangsdaten-Sweep: Klartext-Passwoerter nachverschluesselt");
        }

        // D-10/D-14-Erkennung, GETRENNT vom Schreibpfad: fuer jede Spalte, die
        // bereits mit dem Praefix beginnt (also NICHT im obigen Zweig behandelt
        // wurde), probeweise entschluesseln. Schlaegt das fehl, wird nur das
        // Rueckgabeflag gesetzt und geloggt -- niemals geschrieben.
        let mut unreadable = false;
        for (column, value) in [("smtp_password", &smtp), ("caldav_password", &caldav)] {
            if value.starts_with(crate::crypto::ENC_PREFIX)
                && crate::crypto::decrypt_secret(value).is_err()
            {
                unreadable = true;
                log::warn!(
                    "Zugangsdaten-Sweep: {} ist auf diesem Rechner nicht lesbar -- Wert bleibt unveraendert",
                    column
                );
            }
        }
        Ok::<bool, sqlx::Error>(unreadable)
    }
    .await;

    let outcome = match body {
        Ok(unreadable) => tx.commit().await.map(|_| unreadable),
        Err(e) => {
            let _ = tx.rollback().await;
            Err(e)
        }
    };

    // `secure_delete` zurueck auf den vorherigen Wert -- die Verbindung geht
    // in den Pool zurueck und soll sich danach nicht anders verhalten.
    if let Some(prev) = prev_secure_delete {
        if let Err(e) = sqlx::query(sqlx::AssertSqlSafe(format!(
            "PRAGMA secure_delete = {}",
            prev
        )))
        .execute(&mut *conn)
        .await
        {
            log::warn!(
                "Zugangsdaten-Sweep: secure_delete nicht zurueckgesetzt: {}",
                e
            );
        }
    }

    let unreadable = outcome?;

    // T3: Die alten Klartext-Frames stehen nach dem Commit weiter im `-wal`
    // (ein WAL-Reset kuerzt die Datei nicht, `pool.close()` loescht sie nicht
    // zuverlaessig). TRUNCATE checkpointet UND kuerzt das WAL auf 0 Bytes.
    // Nur wenn der Sweep tatsaechlich etwas verschluesselt hat -- der Normalfall
    // (alles bereits `enc:v1:`) bekommt keinen Mehraufwand. Ein gescheiterter
    // Checkpoint bricht den Start NICHT ab (Verfuegbarkeit vor Kosmetik),
    // wird aber laut geloggt.
    if encrypted_any {
        truncate_wal_after_sweep(&mut conn).await;
    }

    Ok(unreadable)
}

/// `PRAGMA wal_checkpoint(TRUNCATE)` auf der uebergebenen Verbindung; ein
/// einziger kurzer Wiederholungsversuch bei `busy != 0`. Im DELETE-Journal-
/// Modus (Netzwerk-DB) ist der Aufruf ein No-op und liefert `(0, -1, -1)`.
/// Scheitern wird nur geloggt, nie propagiert.
async fn truncate_wal_after_sweep(conn: &mut sqlx::SqliteConnection) {
    for attempt in 0..2 {
        match sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
            .fetch_one(&mut *conn)
            .await
        {
            Ok(row) => {
                let busy: i64 = row.try_get(0).unwrap_or(1);
                if busy == 0 {
                    return;
                }
                if attempt == 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            }
            Err(e) => {
                log::warn!(
                    "Zugangsdaten-Sweep: WAL-Checkpoint fehlgeschlagen, Klartext-Reste im -wal moeglich: {}",
                    e
                );
                return;
            }
        }
    }
    log::warn!(
        "Zugangsdaten-Sweep: WAL-Checkpoint blockiert (busy), Klartext-Reste im -wal moeglich"
    );
}

/// E-1/D-02: der Pfad, den Versionen ohne Merker tatsächlich geöffnet haben.
/// Sie haben ihn als `sqlite:`-URL gelesen, `%XX` also einmal aufgelöst.
/// `None`, wenn das nichts ändert oder so gar nicht zu öffnen war. Bewusst
/// sqlx selbst statt eines eigenen Decoders, damit das Ergebnis dem alten
/// Verhalten entspricht.
fn legacy_decoded_path(raw: &Path) -> Option<PathBuf> {
    let options = SqliteConnectOptions::from_str(&format!("sqlite:{}", raw.to_str()?)).ok()?;
    let decoded = options.get_filename();
    (decoded != raw).then(|| decoded.to_path_buf())
}

/// E-1: was `std::fs::metadata` über den dekodierten Pfad sagt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DecodedFile {
    Present,
    Absent,
    /// Weder ja noch nein, z. B. Zugriff verweigert.
    Unclear,
}

fn classify_decoded_file(meta: std::io::Result<std::fs::Metadata>) -> DecodedFile {
    use std::io::ErrorKind;
    match meta {
        Ok(m) if m.is_file() => DecodedFile::Present,
        Ok(_) => DecodedFile::Absent,
        Err(e) => match e.kind() {
            ErrorKind::NotFound
            | ErrorKind::InvalidInput
            | ErrorKind::InvalidFilename
            | ErrorKind::NotADirectory => DecodedFile::Absent,
            _ => DecodedFile::Unclear,
        },
    }
}

/// E-1/D-04: der Pfad für „Standard verwenden“. Ist unklar, ob am dekodierten
/// Standardpfad eine Datei liegt, wird nicht ersatzweise der wörtliche
/// geöffnet. Bewusst `Database` statt `UnreachablePath`: dessen Dialog böte die
/// bereits gewählte Standard-Datenbank erneut an.
fn forced_default_path(
    literal: PathBuf,
    decoded: Option<PathBuf>,
    state: DecodedFile,
) -> Result<PathBuf, StartupError> {
    match (decoded, state) {
        (Some(decoded), DecodedFile::Present) => Ok(decoded),
        (Some(decoded), DecodedFile::Unclear) => Err(StartupError::Database {
            message: "Auf die Datenbank am Standardort kann nicht zugegriffen werden.".to_string(),
            db_path: decoded,
        }),
        _ => Ok(literal),
    }
}

/// `App`-freie Pfad-/Config-Aufloesung (PERS-03/PERS-05/PERS-09).
///
/// Liefert `(db_path, is_network, fallback_from)` oder einen der drei
/// `StartupError`-Faelle. Die Datenbank wird hier nicht geoeffnet -- das
/// erledigt `open_and_migrate`. Die Trennung existiert ausschliesslich,
/// damit beide Funktionen ohne `tauri::App` unit-testbar sind.
///
/// E-1: Die Funktion schreibt die Config nur, wenn der Merker
/// `db_path_literal` fehlt und das Dekodieren den Pfad verändert: mit einer
/// Datei am dekodierten Pfad wird dieser samt Merker gespeichert (D-02), ohne
/// Datei bleibt `db_path` wie er war und nur der Merker kommt dazu (D-03).
/// Mit `force_default` und bei einem Fehler aus dieser Funktion wird nichts
/// geschrieben. Scheitert erst danach `open_and_migrate`, steht der Pfad schon drin.
pub(crate) fn resolve_db_target(
    app_data_dir: &Path,
    force_default: bool,
) -> Result<(PathBuf, bool, Option<PathBuf>), StartupError> {
    let cfg = match crate::config::read_config_checked(app_data_dir) {
        crate::config::ConfigReadResult::Parsed(c) => c,
        crate::config::ConfigReadResult::Missing => crate::config::DbConfig::default(),
        crate::config::ConfigReadResult::Problem {
            path,
            reason,
            problem,
        } => {
            // D-06: Hat der Nutzer im Dialog bereits "Standard verwenden"
            // gewaehlt (force_default), wird ein Config-Problem wie eine
            // fehlende Config behandelt -- kein zweiter Fehler fuer dieselbe
            // Ursache. Gilt unveraendert fuer ALLE drei ConfigProblem-
            // Auspraegungen.
            if force_default {
                log::warn!(
                    "Config-Problem wird nach Nutzerwahl 'Standard verwenden' ignoriert: {} ({:?})",
                    path.display(),
                    problem
                );
                crate::config::DbConfig::default()
            } else {
                return Err(StartupError::ConfigProblem {
                    path,
                    reason,
                    problem,
                });
            }
        }
    };

    if force_default {
        // D-04: der Custom-Pfad wird gar nicht erst geprueft; die Config
        // bleibt unangetastet, nur der laufende Prozess weicht ab.
        let fallback_from = cfg.db_path.map(PathBuf::from);
        let literal = app_data_dir.join("bandcal.sqlite");
        // E-1/D-02: auch den Standardpfad hat die alte Version dekodiert
        // geöffnet, außer er gilt laut Merker schon wörtlich.
        let decoded = if fallback_from.is_none() && cfg.db_path_literal {
            None
        } else {
            legacy_decoded_path(&literal)
        };
        let state = decoded.as_deref().map_or(DecodedFile::Absent, |path| {
            classify_decoded_file(std::fs::metadata(path))
        });
        let path = forced_default_path(literal, decoded, state)?;
        return Ok((path, false, fallback_from));
    }

    // E-1/D-02: liegt am bisher geöffneten, dekodierten Pfad eine Datei, ist
    // das die Datenbank dieser Installation. Die Prüfung steht vor der des
    // Elternordners: der wörtliche Ordner muss gar nicht existieren.
    let mut set_marker = false;
    if !cfg.db_path_literal {
        let raw = match cfg.db_path {
            Some(ref custom) => PathBuf::from(custom),
            None => app_data_dir.join("bandcal.sqlite"),
        };
        if let Some(decoded) = legacy_decoded_path(&raw) {
            match classify_decoded_file(std::fs::metadata(&decoded)) {
                DecodedFile::Present => return Ok(adopt_decoded_path(app_data_dir, decoded)),
                // Den wörtlichen Pfad zu öffnen könnte eine andere Datenbank
                // treffen.
                DecodedFile::Unclear => {
                    log::warn!(
                        "Bisheriger Datenbank-Pfad nicht prüfbar: {}",
                        decoded.display()
                    );
                    return Err(StartupError::UnreachablePath { requested: decoded });
                }
                // Gespeichert erst unten, wenn der wörtliche Pfad erreichbar ist.
                DecodedFile::Absent => set_marker = true,
            }
        }
    }

    let target = match cfg.db_path {
        Some(ref custom) => {
            let custom_path = PathBuf::from(custom);
            let custom_dir = custom_path.parent().unwrap_or_else(|| Path::new("."));

            if custom_dir.exists() {
                let network = crate::config::is_network_path(custom_dir);
                log::info!(
                    "Verwende benutzerdefinierten Datenbank-Pfad: {} (Netzwerk: {})",
                    custom_path.display(),
                    network
                );
                (custom_path, network, None)
            } else {
                log::warn!(
                    "Benutzerdefinierter Datenbank-Pfad nicht erreichbar: {}",
                    custom_path.display()
                );
                // D-03: KEIN Config-Reset mehr -- die Config bleibt exakt so,
                // wie sie war. Der Aufrufer (lib.rs) zeigt den Startdialog
                // (Variante B) und wiederholt die Pruefung bei "Erneut
                // versuchen".
                return Err(StartupError::UnreachablePath {
                    requested: custom_path,
                });
            }
        }
        None => (app_data_dir.join("bandcal.sqlite"), false, None),
    };

    if set_marker {
        remember_literal_path(app_data_dir, cfg.db_path);
    }
    Ok(target)
}

/// E-1: speichert `db_path` samt Merker. Ein Schreibfehler hält den Start nicht
/// auf, der nächste Start prüft erneut.
fn remember_literal_path(app_data_dir: &Path, db_path: Option<String>) {
    let config = crate::config::DbConfig {
        db_path,
        db_path_literal: true,
    };
    if let Err(e) = crate::config::write_config(app_data_dir, &config) {
        log::warn!("Datenbank-Pfad konnte nicht in der Konfiguration gespeichert werden: {e}");
    }
}

/// E-1/D-02: merkt sich den dekodierten Pfad. Scheitert das Schreiben, wird
/// trotzdem er geöffnet, nie der wörtliche; der nächste Start kommt zum selben
/// Ergebnis.
fn adopt_decoded_path(app_data_dir: &Path, decoded: PathBuf) -> (PathBuf, bool, Option<PathBuf>) {
    remember_literal_path(app_data_dir, decoded.to_str().map(str::to_string));
    let network =
        crate::config::is_network_path(decoded.parent().unwrap_or_else(|| Path::new(".")));
    log::info!(
        "Verwende den bisher geöffneten Datenbank-Pfad: {} (Netzwerk: {})",
        decoded.display(),
        network
    );
    (decoded, network, None)
}

/// WR-02a: reine Naht -- entscheidet, ob Variante A (`StartupError::Database`)
/// den Standard-DB-Ausweg ("Mit Standard-Datenbank arbeiten") anbieten darf.
///
/// Die Sackgasse, die dieser Ausweg schliesst, gilt praezise fuer den Fall
/// "Elternordner erreichbar, Datei aber nicht oeffenbar/migrierbar" -- ein
/// fehlender Elternordner erzeugt bereits `StartupError::UnreachablePath`
/// (Variante B), die den Ausweg schon hat.
///
/// Bei `force_default == true` liefert diese Funktion sofort `false`
/// (Schleifenschutz): laeuft die App bereits auf der Standard-DB, waere ein
/// erneutes Standard-DB-Angebot fuer denselben Fehler eine Endlosschleife.
///
/// Ansonsten wird die Config ein zweites Mal gelesen und `true` genau dann
/// geliefert, wenn sie `Parsed(cfg)` mit `cfg.db_path.is_some()` ergibt. Dieses
/// Zweitlesen ist nebenwirkungsfrei: es laeuft ausschliesslich im
/// `Database`-Arm von `lib.rs::run`, und dort ist die Config nachweislich
/// bereits einmal erfolgreich geparst worden (sonst waere der
/// `ConfigProblem`-Arm gelaufen, nicht der `Database`-Arm) -- das
/// `.corrupt-`-Rename in `read_config_checked` kann hier also nicht erneut
/// ausgeloest werden.
pub(crate) fn standard_db_escape_available(app_data_dir: &Path, force_default: bool) -> bool {
    if force_default {
        return false;
    }
    matches!(
        crate::config::read_config_checked(app_data_dir),
        crate::config::ConfigReadResult::Parsed(crate::config::DbConfig {
            db_path: Some(_),
            ..
        })
    )
}

/// SEC-01: Leert die beiden Passwortspalten IM PRAE-0.4-BACKUP.
///
/// Das Backup entsteht per `VACUUM INTO` VOR dem Credential-Sweep
/// (`encrypt_plaintext_credentials`) -- ohne diesen Schritt konservierte es
/// beim ersten v0.4-Start einer Bestands-DB dauerhaft KLARTEXT-Zugangsdaten
/// im `app_data_dir`. Der Sweep erreicht die Datei nie (er liest nur
/// `settings WHERE id = 1` der Live-DB), und die Backup-Rotation fasst sie
/// ebenfalls nicht an (anderes Namensschema).
///
/// Bewusst NICHT stattdessen den Sweep vorziehen: das Backup ist der
/// Downgrade-Pfad auf v0.3 (D-07), und ein v0.3-Build kann `enc:v1:`-Werte
/// nicht entschluesseln -- er wuerde den Envelope-String als Passwort an
/// SMTP/CalDAV schicken und stille Anmeldefehler produzieren. Ein leeres Feld
/// ist der ehrlichere Zustand: nach einem Downgrade sind die Zugangsdaten neu
/// einzugeben, alle uebrigen Daten bleiben erhalten. Der Verlust ist gering,
/// weil die Werte DPAPI-gebunden sind und auf einem anderen Windows-Benutzer
/// oder Rechner ohnehin nicht lesbar waeren.
///
/// Der Aufrufer verwirft das Backup, wenn dieser Schritt fehlschlaegt --
/// lieber kein Downgrade-Pfad als einer mit Klartext-Zugangsdaten.
///
/// `rename` mit wachsenden Wartezeiten, gehaertet gegen kurze Fremdsperren
/// (Virenscanner, Suchindex, ein spaet freigegebenes Handle).
///
/// INT-14 / D-34: echter Auslöser unbelegt. Der gelegentlich kippende Test
/// liess sich nicht reproduzieren; die kurze Fremdsperre ist eine Annahme.
///
/// `NotFound` kommt sofort zurueck (Warten hilft nicht), alle anderen Fehler
/// werden wiederholt. Bleibt die Datei gesperrt, liefert die Funktion nach
/// rund 2 s den letzten Fehler, und der Aufrufer verwirft das Backup.
fn rename_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut delays = RENAME_RETRY_DELAYS_MS.iter();
    let mut retries = 0usize;
    let mut last_os_error = None;
    loop {
        let error = match std::fs::rename(from, to) {
            Ok(()) => {
                if retries > 0 {
                    // Beleg fuer einen kuenftigen Fall -- bewusst ohne Pfade.
                    log::info!(
                        "Umbenennen gelang im {}. Versuch (letzter raw_os_error={:?})",
                        retries + 1,
                        last_os_error
                    );
                }
                return Ok(());
            }
            Err(e) => e,
        };
        if error.kind() == std::io::ErrorKind::NotFound {
            return Err(error);
        }
        let Some(&delay_ms) = delays.next() else {
            return Err(error);
        };
        last_os_error = error.raw_os_error();
        retries += 1;
        std::thread::sleep(std::time::Duration::from_millis(delay_ms));
    }
}

/// Wartezeiten zwischen den Versuchen von `rename_with_retry`, zusammen rund
/// 2 s -- so lange haelt eine dauerhaft gesperrte Datei den Start hoechstens auf.
const RENAME_RETRY_DELAYS_MS: [u64; 7] = [25, 50, 100, 200, 400, 600, 700];

async fn strip_credentials_from_backup(path: &Path) -> Result<(), sqlx::Error> {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(false),
        )
        .await?;
    // Ein blosses UPDATE genuegt NICHT: SQLite gibt die alte Zeilenversion als
    // freien Bereich frei, ohne sie zu ueberschreiben -- der Klartext bleibt
    // dann im Hex-Dump der Datei lesbar (empirisch verifiziert, der erste
    // Anlauf dieses Fixes war genau deshalb wirkungslos). `secure_delete`
    // ueberschreibt freigegebene Bereiche mit Nullen, das anschliessende
    // VACUUM schreibt die Datei zusaetzlich kompakt neu.
    let result = async {
        sqlx::query("PRAGMA secure_delete = ON")
            .execute(&pool)
            .await?;
        sqlx::query("UPDATE settings SET smtp_password = '', caldav_password = ''")
            .execute(&pool)
            .await?;
        sqlx::query("VACUUM").execute(&pool).await?;
        Ok::<(), sqlx::Error>(())
    }
    .await;
    // IMMER schliessen, auch im Fehlerfall -- unter Windows scheitert das
    // anschliessende `rename` sonst an einem offenen Handle.
    pool.close().await;
    result?;
    // Ein Rollback-Journal des UPDATE wuerde sonst neben der umbenannten
    // Datei zurueckbleiben.
    let _ = std::fs::remove_file(std::path::PathBuf::from(format!(
        "{}-journal",
        path.display()
    )));
    Ok(())
}

/// Oeffnet die SQLite-Datenbank am aufgeloesten Pfad, legt bei Bedarf das
/// Praee-0.4-Backup an und fuehrt die sqlx-Migrationen aus. `App`-frei,
/// asynchron -- separiert von `resolve_db_target`, damit beide Haelften
/// unabhaengig unit-testbar sind.
pub(crate) async fn open_and_migrate(
    db_path: &Path,
    is_network: bool,
) -> Result<(SqlitePool, bool), StartupError> {
    open_and_migrate_with(db_path, is_network, sqlx::migrate!("./migrations")).await
}

/// Rumpf von [`open_and_migrate`]. Der Migrator kommt von außen, damit Tests
/// einen Build mit anderen Zeilenenden nachstellen können.
async fn open_and_migrate_with(
    db_path: &Path,
    is_network: bool,
    mut migrator: Migrator,
) -> Result<(SqlitePool, bool), StartupError> {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| StartupError::Database {
            message: format!("Datenbank-Verzeichnis konnte nicht angelegt werden: {}", e),
            db_path: parent.to_path_buf(),
        })?;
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

    let db_path_str = db_path.to_str().ok_or_else(|| StartupError::Database {
        message: "Datenbankpfad enthält ungültige UTF-8-Zeichen".to_string(),
        db_path: db_path.to_path_buf(),
    })?;

    // E-1/D-01: `.filename()` nimmt den Pfad wörtlich, eine `sqlite:`-URL
    // würde `%XX` auflösen und `?` als Parameteranfang lesen.
    let options = SqliteConnectOptions::new()
        .filename(db_path_str)
        .create_if_missing(true)
        // Der sqlx-Default ist foreign_keys=ON; die Zeile macht die Abhaengigkeit
        // explizit. Die UI-02-Kaskaden (members.rs) und die ON-DELETE-CASCADE-
        // Beziehungen im Schema brauchen es, ein stilles Abschalten (andere
        // sqlx-Version/Default) wuerde Waisen statt Kaskaden erzeugen.
        .foreign_keys(true)
        .journal_mode(journal_mode);

    let db = SqlitePool::connect_with(options).await.map_err(|e| {
        log::error!("Datenbank-Verbindung fehlgeschlagen: {}", e);
        StartupError::Database {
            message: format!("Datenbank-Verbindung fehlgeschlagen: {}", e),
            db_path: db_path.to_path_buf(),
        }
    })?;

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
                // SEC-01: erst die Zugangsdaten aus der Kopie entfernen, dann
                // finalisieren. Solange die Datei noch `.part` heisst, ist sie
                // kein Fund fuer jemanden, der das Verzeichnis durchsieht.
                Ok(_) => match strip_credentials_from_backup(&tmp_path).await {
                    Ok(()) => match rename_with_retry(&tmp_path, &backup_path) {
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
                            "Prae-0.4-Backup konnte nicht von Klartext-Zugangsdaten befreit werden ({}): {} \
                             -- Backup VERWORFEN, Start wird fortgesetzt",
                            backup_path.display(),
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

    let migration_failed = |e: String| {
        log::error!("Datenbank-Migrationen fehlgeschlagen: {}", e);
        StartupError::Database {
            message: format!("Datenbank-Migrationen fehlgeschlagen: {}", e),
            db_path: db_path.to_path_buf(),
        }
    };
    // D-01: ein Build mit anderen Zeilenenden hat andere Prüfsummen gespeichert.
    adapt_line_endings(&mut migrator, &db)
        .await
        .map_err(|e| migration_failed(e.to_string()))?;
    migrator
        .run(&db)
        .await
        .map_err(|e| migration_failed(e.to_string()))?;

    log::info!("Migrationen ausgefuehrt");

    // D-11: Startup-Sweep NACH den Migrationen -- greift damit auch fuer eine
    // importierte Alt-DB, deren `_sqlx_migrations`-Stand bereits aktuell ist.
    let credentials_unreadable = encrypt_plaintext_credentials(&db).await.map_err(|e| {
        log::error!("Zugangsdaten-Sweep fehlgeschlagen: {}", e);
        StartupError::Database {
            message: format!("Zugangsdaten-Sweep fehlgeschlagen: {}", e),
            db_path: db_path.to_path_buf(),
        }
    })?;

    Ok((db, credentials_unreadable))
}

/// Initialize the SQLite database for the application.
///
/// - Reads `bandcal-config.json` from the app data directory for a custom DB path
/// - Ein unerreichbarer Custom-Pfad setzt die Config NIE zurueck (D-03) --
///   stattdessen liefert diese Funktion `Err(StartupError::UnreachablePath)`,
///   und der Aufrufer (`lib.rs`) zeigt den Startdialog.
/// - `force_default == true` (D-04): der Custom-Pfad wird nicht geprueft, die
///   Standard-DB wird direkt verwendet; `SetupOutcome::fallback_from` traegt
///   den eigentlich gewuenschten Pfad fuer das Fallback-Banner (D-05).
/// - Uses WAL journal mode by default; switches to DELETE for network/UNC paths
/// - Runs all pending sqlx migrations from `./migrations/`
///
/// Gibt bei jedem der drei Startfehlerfaelle `Err(StartupError)` zurueck,
/// statt zu paniken (PERS-03) -- kein einziger `expect`/`panic!` mehr in
/// dieser Funktion oder ihren beiden Haelften.
pub async fn setup_db(app: &App, force_default: bool) -> Result<SetupOutcome, StartupError> {
    let app_data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| StartupError::Database {
            message: format!("App-Datenverzeichnis konnte nicht aufgelöst werden: {}", e),
            db_path: PathBuf::new(),
        })?;

    std::fs::create_dir_all(&app_data_dir).map_err(|e| StartupError::Database {
        message: format!("App-Datenverzeichnis konnte nicht angelegt werden: {}", e),
        db_path: app_data_dir.clone(),
    })?;

    let (db_path, is_network, fallback_from) = resolve_db_target(&app_data_dir, force_default)?;
    let (pool, credentials_unreadable) = open_and_migrate(&db_path, is_network).await?;

    Ok(SetupOutcome {
        pool,
        db_path,
        fallback_from,
        credentials_unreadable,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import_check::line_ending_fixtures::{
        checksum_of, copy_with_hot_wal, flip_checksums, migrator, open, set_checksum,
        stored_checksums, with_sql,
    };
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
            startup_fallback_from: None,
            startup_fallback_reason: None,
            credentials_unreadable: Arc::new(AtomicBool::new(false)),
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

    fn temp_db_path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "bandcal_db_test_{}_{}.sqlite",
            tag,
            uuid::Uuid::new_v4()
        ))
    }

    /// SEC-01: das Prae-0.4-Backup entsteht VOR dem Credential-Sweep und
    /// konservierte ohne Bereinigung dauerhaft Klartext-Zugangsdaten im
    /// `app_data_dir`. Belegt war das nicht nur am Code, sondern an einer
    /// realen Datei auf der Maschine des Entwicklers.
    ///
    /// Der Test prueft die drei Eigenschaften, auf die es ankommt:
    /// 1. der Klartext ist vorher wirklich da (sonst prueft der Rest nichts),
    /// 2. nach dem Aufruf sind beide Spalten leer, die uebrigen Daten intakt,
    /// 3. die Datei ist danach umbenennbar -- unter Windows scheitert das
    ///    `rename` des Aufrufers an einem offen gebliebenen Pool-Handle.
    #[test]
    fn strip_credentials_from_backup_clears_plaintext_and_releases_file() {
        block_on(async {
            let path = temp_db_path("strip_creds");
            let pool = sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(
                    sqlx::sqlite::SqliteConnectOptions::new()
                        .filename(&path)
                        .create_if_missing(true),
                )
                .await
                .expect("create backup-like db");
            sqlx::query(
                "CREATE TABLE settings (id INTEGER PRIMARY KEY, band_name TEXT, \
                 smtp_password TEXT, caldav_password TEXT)",
            )
            .execute(&pool)
            .await
            .expect("create settings");
            sqlx::query(
                "INSERT INTO settings (id, band_name, smtp_password, caldav_password) \
                 VALUES (1, 'Testband', 'klartext-smtp', 'klartext-caldav')",
            )
            .execute(&pool)
            .await
            .expect("insert row");
            pool.close().await;

            // 1. Ausgangslage: der Klartext steht wirklich drin.
            let before: (String, String) = {
                let p = sqlx::SqlitePool::connect(&format!("sqlite://{}", path.display()))
                    .await
                    .expect("reopen");
                let row = sqlx::query_as("SELECT smtp_password, caldav_password FROM settings")
                    .fetch_one(&p)
                    .await
                    .expect("read before");
                p.close().await;
                row
            };
            assert_eq!(
                before,
                ("klartext-smtp".to_string(), "klartext-caldav".to_string()),
                "Testvoraussetzung: die Kopie muss vorher Klartext tragen"
            );

            strip_credentials_from_backup(&path)
                .await
                .expect("strip must succeed");

            // 2. Danach leer, Nutzdaten unangetastet.
            let (smtp, caldav, band): (String, String, String) = {
                let p = sqlx::SqlitePool::connect(&format!("sqlite://{}", path.display()))
                    .await
                    .expect("reopen after strip");
                let row = sqlx::query_as(
                    "SELECT smtp_password, caldav_password, band_name FROM settings",
                )
                .fetch_one(&p)
                .await
                .expect("read after");
                p.close().await;
                row
            };
            assert_eq!(smtp, "", "smtp_password muss im Backup geleert sein");
            assert_eq!(caldav, "", "caldav_password muss im Backup geleert sein");

            // Die eigentliche Sicherheitsaussage: der Klartext darf auch in den
            // ROHBYTES nicht mehr stehen. Ein blosses UPDATE erfuellt das NICHT
            // -- SQLite gibt die alte Zeilenversion frei, ohne sie zu
            // ueberschreiben, und ein Hex-Dump findet sie weiterhin. Ohne
            // `secure_delete`/VACUUM in `strip_credentials_from_backup` schlaegt
            // genau diese Assertion fehl; sie ist der Grund, warum der erste
            // Anlauf dieses Fixes verworfen wurde.
            let raw = std::fs::read(&path).expect("read backup bytes");
            let contains = |needle: &str| raw.windows(needle.len()).any(|w| w == needle.as_bytes());
            assert!(
                !contains("klartext-smtp"),
                "smtp-Klartext darf nicht mehr in den Rohbytes der Datei stehen"
            );
            assert!(
                !contains("klartext-caldav"),
                "caldav-Klartext darf nicht mehr in den Rohbytes der Datei stehen"
            );
            // Gegenprobe, dass der Rohbytes-Scan ueberhaupt etwas findet:
            // die unveraenderten Nutzdaten muessen weiterhin nachweisbar sein.
            assert!(
                contains("Testband"),
                "Kontrolle: der Rohbytes-Scan muss vorhandene Werte finden koennen"
            );

            // Das UPDATE erzeugt ein Rollback-Journal, das VACUUM zusaetzlich
            // temporaere Dateien. Keine davon darf mit Klartext zurueckbleiben --
            // sonst waere der Klartext nur aus der Hauptdatei verschwunden und
            // laege stattdessen daneben.
            for suffix in ["-journal", "-wal", "-shm"] {
                let sibling = std::path::PathBuf::from(format!("{}{}", path.display(), suffix));
                assert!(
                    !sibling.exists(),
                    "Nebendatei {} darf nach der Bereinigung nicht zurueckbleiben",
                    sibling.display()
                );
            }
            let dir = path.parent().expect("parent dir");
            let stem = path
                .file_name()
                .expect("file name")
                .to_string_lossy()
                .to_string();
            let leftovers: Vec<_> = std::fs::read_dir(dir)
                .expect("read temp dir")
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|n| n.starts_with(&stem) && *n != stem)
                .collect();
            assert!(
                leftovers.is_empty(),
                "keine Geschwisterdateien erlaubt, gefunden: {:?}",
                leftovers
            );
            assert_eq!(
                band, "Testband",
                "die uebrigen Daten muessen erhalten bleiben -- der Downgrade-Pfad lebt davon"
            );

            // 3. Handle freigegeben: der Aufrufer benennt die Datei anschliessend um.
            let renamed = path.with_extension("renamed.sqlite");
            rename_with_retry(&path, &renamed).unwrap_or_else(|e| {
                panic!(
                    "Datei muss nach dem Bereinigen umbenennbar sein (kein offenes Handle), \
                     raw_os_error={:?}: {}",
                    e.raw_os_error(),
                    e
                )
            });

            let _ = std::fs::remove_file(&renamed);
        });
    }

    /// Negativkontrolle zu `strip_credentials_from_backup_clears_plaintext_*`:
    /// belegt, dass ein blosses `UPDATE` den Klartext NICHT aus der Datei
    /// entfernt. Ohne diesen Test saehe die Rohbytes-Assertion oben wie eine
    /// Selbstverstaendlichkeit aus -- tatsaechlich war genau das der Grund,
    /// warum der erste Anlauf des SEC-01-Fixes wirkungslos war.
    ///
    /// Schlaegt dieser Test eines Tages fehl, weil SQLite sein Verhalten
    /// geaendert hat, ist das kein Sicherheitsproblem -- dann ist lediglich
    /// `secure_delete`/`VACUUM` nicht mehr noetig. Der Test dokumentiert also
    /// die Begruendung des Fixes, nicht den Fix selbst.
    #[test]
    fn plain_update_alone_leaves_cleartext_in_file_bytes() {
        block_on(async {
            let path = temp_db_path("plain_update_residue");
            let pool = sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(
                    sqlx::sqlite::SqliteConnectOptions::new()
                        .filename(&path)
                        .create_if_missing(true),
                )
                .await
                .expect("create db");
            sqlx::query(
                "CREATE TABLE settings (id INTEGER PRIMARY KEY, smtp_password TEXT, \
                 caldav_password TEXT)",
            )
            .execute(&pool)
            .await
            .expect("create settings");
            sqlx::query(
                "INSERT INTO settings (id, smtp_password, caldav_password) \
                 VALUES (1, 'rest-smtp-geheim', 'rest-caldav-geheim')",
            )
            .execute(&pool)
            .await
            .expect("insert");
            // NUR das UPDATE -- ohne secure_delete, ohne VACUUM.
            // (Live-Pfad analog: `encrypt_plaintext_credentials` setzt
            // secure_delete und checkpointet das WAL -- T3.)
            sqlx::query("UPDATE settings SET smtp_password = '', caldav_password = ''")
                .execute(&pool)
                .await
                .expect("update");
            pool.close().await;

            let raw = std::fs::read(&path).expect("read bytes");
            let residue = raw
                .windows("rest-smtp-geheim".len())
                .any(|w| w == b"rest-smtp-geheim");
            assert!(
                residue,
                "Begruendung des Fixes: ein blosses UPDATE laesst den Klartext als freigegebenen \
                 Bereich in der Datei stehen. Faellt diese Annahme weg, ist secure_delete/VACUUM \
                 in strip_credentials_from_backup nicht mehr noetig."
            );

            let _ = std::fs::remove_file(&path);
        });
    }

    /// Gegenstueck: schlaegt die Bereinigung fehl, MUSS ein Fehler kommen --
    /// der Aufrufer verwirft daraufhin das Backup, statt es mit Klartext
    /// liegen zu lassen. Ein `Ok` im Fehlerfall waere hier das gefaehrlichste
    /// Ergebnis.
    #[test]
    fn strip_credentials_from_backup_errors_when_settings_missing() {
        block_on(async {
            let path = temp_db_path("strip_creds_nosettings");
            let pool = sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(
                    sqlx::sqlite::SqliteConnectOptions::new()
                        .filename(&path)
                        .create_if_missing(true),
                )
                .await
                .expect("create db");
            sqlx::query("CREATE TABLE irgendwas (x INTEGER)")
                .execute(&pool)
                .await
                .expect("create table");
            pool.close().await;

            let result = strip_credentials_from_backup(&path).await;
            assert!(
                result.is_err(),
                "ohne settings-Tabelle muss ein Err kommen, damit der Aufrufer das Backup verwirft"
            );

            // Auch im Fehlerfall darf kein Handle offen bleiben.
            let renamed = path.with_extension("renamed.sqlite");
            rename_with_retry(&path, &renamed).unwrap_or_else(|e| {
                panic!(
                    "auch im Fehlerfall muss der Pool geschlossen sein, raw_os_error={:?}: {}",
                    e.raw_os_error(),
                    e
                )
            });
            let _ = std::fs::remove_file(&renamed);
        });
    }

    /// Oeffnet `path` ohne jede Freigabe -- so haelt ein fremder Prozess
    /// (Virenscanner, Suchindex) eine Datei, die sich dann nicht umbenennen laesst.
    #[cfg(windows)]
    fn open_exclusive(path: &Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(path)
            .expect("Datei exklusiv oeffnen")
    }

    /// INT-14 / D-34: eine 300 ms lange Fremdsperre darf das Umbenennen nicht
    /// verhindern.
    #[cfg(windows)]
    #[test]
    fn int14_rename_survives_short_exclusive_lock() {
        let from = temp_db_path("int14_short_lock");
        let to = from.with_extension("renamed.sqlite");
        std::fs::write(&from, b"x").expect("Quelle anlegen");

        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let locked = from.clone();
        let holder = std::thread::spawn(move || {
            let handle = open_exclusive(&locked);
            held_tx.send(()).expect("Sperre melden");
            std::thread::sleep(std::time::Duration::from_millis(300));
            drop(handle);
        });
        held_rx.recv().expect("Sperre wird gehalten");

        let result = rename_with_retry(&from, &to);
        holder.join().expect("Halter-Thread");
        let (to_exists, from_exists) = (to.exists(), from.exists());
        let _ = std::fs::remove_file(&from);
        let _ = std::fs::remove_file(&to);

        result.unwrap_or_else(|e| {
            panic!(
                "kurze Sperre nicht ueberstanden (raw_os_error={:?}): {}",
                e.raw_os_error(),
                e
            )
        });
        assert!(to_exists, "Ziel muss existieren");
        assert!(!from_exists, "Quelle darf nicht mehr existieren");
    }

    /// INT-14 / T-10-09: bleibt die Datei gesperrt, endet der Versuch mit dem
    /// Fehler -- der App-Start haengt nicht.
    #[cfg(windows)]
    #[test]
    fn int14_rename_gives_up_on_permanent_lock() {
        let from = temp_db_path("int14_permanent_lock");
        let to = from.with_extension("renamed.sqlite");
        std::fs::write(&from, b"x").expect("Quelle anlegen");
        let handle = open_exclusive(&from);

        let started = std::time::Instant::now();
        let result = rename_with_retry(&from, &to);
        let elapsed = started.elapsed();
        drop(handle);
        let from_exists = from.exists();
        let _ = std::fs::remove_file(&from);
        let _ = std::fs::remove_file(&to);

        let error = result.expect_err("dauerhaft gesperrte Datei muss einen Fehler liefern");
        assert!(
            matches!(error.raw_os_error(), Some(32) | Some(5)),
            "erwartet Sharing Violation (32) oder Access Denied (5), war {:?}",
            error.raw_os_error()
        );
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "Obergrenze ueberschritten: {:?}",
            elapsed
        );
        assert!(from_exists, "die Quelle muss erhalten bleiben");
    }

    /// INT-14: eine fehlende Quelle heilt durch Warten nicht -- sofort zurueck.
    #[test]
    fn int14_rename_missing_source_fails_fast() {
        let from = temp_db_path("int14_missing_source");
        let to = from.with_extension("renamed.sqlite");

        let started = std::time::Instant::now();
        let result = rename_with_retry(&from, &to);
        let elapsed = started.elapsed();

        let error = result.expect_err("fehlende Quelle muss einen Fehler liefern");
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
        assert!(
            elapsed < std::time::Duration::from_millis(500),
            "NotFound darf nicht wiederholt werden: {:?}",
            elapsed
        );
    }

    /// PERS-03: ein Migrationsfehler (hier: inkonsistente `_sqlx_migrations`-
    /// Historie -- eine applizierte Version, die im `migrations/`-Verzeichnis
    /// nicht existiert) darf `open_and_migrate` nicht paniken lassen, sondern
    /// muss als `StartupError::Database` zurueckkommen. Reine Garbage-Bytes
    /// (wie in `validate_import_rejects_non_database_file`) waeren hier
    /// ungeeignet, weil sie schon beim Oeffnen scheitern, nicht erst bei der
    /// Migration (04-PATTERNS.md "No Analog Found").
    #[test]
    fn setup_db_returns_err_on_corrupt_database() {
        block_on(async {
            let path = temp_db_path("corrupt_migrations");
            let opts = SqliteConnectOptions::new()
                .filename(&path)
                .create_if_missing(true);
            let pool = SqlitePool::connect_with(opts)
                .await
                .expect("create temp db");
            sqlx::migrate!("./migrations")
                .run(&pool)
                .await
                .expect("run real migrations once");

            // Applizierte Version, die es im migrations/-Verzeichnis nicht
            // gibt -- macht die Historie inkonsistent (MigrateError::VersionMissing).
            sqlx::query(
                "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
                 VALUES (?, 'bogus-test-migration', 1, x'00', 0)",
            )
            .bind(99999999999999i64)
            .execute(&pool)
            .await
            .expect("insert bogus migration row");
            pool.close().await;

            let result = open_and_migrate(&path, false).await;
            let _ = std::fs::remove_file(&path);
            let _ = std::fs::remove_file(format!("{}-wal", path.display()));
            let _ = std::fs::remove_file(format!("{}-shm", path.display()));

            assert!(
                matches!(result, Err(StartupError::Database { .. })),
                "erwartete StartupError::Database, bekam: {:?}",
                result
            );
        });
    }

    /// D-03: ein unerreichbarer Custom-Pfad darf die Config NIEMALS anfassen.
    #[test]
    fn setup_db_preserves_config_on_unreachable_custom_path() {
        let dir = std::env::temp_dir().join(format!(
            "bandcal-db-test-unreachable-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("create temp app_data_dir");

        let custom_path = "Z:\\bandcal-does-not-exist\\bandcal.sqlite";
        crate::config::write_config(
            &dir,
            &crate::config::DbConfig {
                db_path: Some(custom_path.to_string()),
                db_path_literal: false,
            },
        )
        .expect("write config");

        let before =
            std::fs::read_to_string(crate::config::config_path(&dir)).expect("read config before");

        let result = resolve_db_target(&dir, false);
        assert!(
            matches!(result, Err(StartupError::UnreachablePath { .. })),
            "erwartete UnreachablePath, bekam: {:?}",
            result
        );

        let after =
            std::fs::read_to_string(crate::config::config_path(&dir)).expect("read config after");
        assert_eq!(
            before, after,
            "Config darf durch einen unerreichbaren Pfad NIE veraendert werden (D-03)"
        );
        assert!(
            after.contains("bandcal-does-not-exist"),
            "Custom-Pfad muss weiterhin in der Config stehen"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// D-04/D-05: `force_default = true` liefert die Standard-DB und meldet
    /// den urspruenglich gewuenschten Pfad als `fallback_from`, ohne die
    /// Config anzufassen.
    #[test]
    fn resolve_db_target_with_force_default_reports_fallback_path() {
        let dir = std::env::temp_dir().join(format!(
            "bandcal-db-test-force-default-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("create temp app_data_dir");

        let custom_path = "Z:\\bandcal-does-not-exist\\bandcal.sqlite";
        crate::config::write_config(
            &dir,
            &crate::config::DbConfig {
                db_path: Some(custom_path.to_string()),
                db_path_literal: false,
            },
        )
        .expect("write config");

        let before =
            std::fs::read_to_string(crate::config::config_path(&dir)).expect("read config before");

        let result = resolve_db_target(&dir, true).expect("force_default muss Ok liefern");
        let (db_path, _is_network, fallback_from) = result;

        assert_eq!(db_path, dir.join("bandcal.sqlite"));
        assert_eq!(fallback_from, Some(PathBuf::from(custom_path)));

        let after =
            std::fs::read_to_string(crate::config::config_path(&dir)).expect("read config after");
        assert_eq!(
            before, after,
            "force_default darf die Config nicht veraendern"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    // ----- WR-02a: `standard_db_escape_available` -----

    /// Test A: bei hinterlegtem Custom-Pfad und `force_default == false` ist
    /// der Standard-DB-Ausweg verfuegbar.
    #[test]
    fn standard_db_escape_available_for_custom_path() {
        let dir = std::env::temp_dir().join(format!(
            "bandcal-db-test-escape-custom-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("create temp app_data_dir");

        crate::config::write_config(
            &dir,
            &crate::config::DbConfig {
                db_path: Some("Z:\\band\\bandcal.sqlite".to_string()),
                db_path_literal: false,
            },
        )
        .expect("write config");

        assert!(standard_db_escape_available(&dir, false));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Test B: bei Standard-DB (kein Custom-Pfad, auch komplett ohne Config)
    /// ist der Ausweg nicht verfuegbar -- der Speicherort ist dort nicht die
    /// Fehlerursache.
    #[test]
    fn standard_db_escape_unavailable_for_default_config() {
        let dir_with_none = std::env::temp_dir().join(format!(
            "bandcal-db-test-escape-none-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir_with_none).expect("create temp app_data_dir");
        crate::config::write_config(
            &dir_with_none,
            &crate::config::DbConfig {
                db_path: None,
                db_path_literal: false,
            },
        )
        .expect("write config");
        assert!(!standard_db_escape_available(&dir_with_none, false));
        let _ = std::fs::remove_dir_all(&dir_with_none);

        let dir_missing = std::env::temp_dir().join(format!(
            "bandcal-db-test-escape-missing-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir_missing).expect("create temp app_data_dir");
        assert!(!standard_db_escape_available(&dir_missing, false));
        let _ = std::fs::remove_dir_all(&dir_missing);
    }

    /// Test C (Schleifenschutz): laeuft die App bereits mit `force_default ==
    /// true`, wird der Ausweg nicht erneut angeboten, auch wenn ein
    /// Custom-Pfad in der Config steht.
    #[test]
    fn standard_db_escape_unavailable_when_force_default_already_set() {
        let dir = std::env::temp_dir().join(format!(
            "bandcal-db-test-escape-force-default-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("create temp app_data_dir");

        crate::config::write_config(
            &dir,
            &crate::config::DbConfig {
                db_path: Some("Z:\\band\\bandcal.sqlite".to_string()),
                db_path_literal: false,
            },
        )
        .expect("write config");

        assert!(!standard_db_escape_available(&dir, true));

        let _ = std::fs::remove_dir_all(&dir);
    }

    // ----- E-1: wörtlicher Datenbankpfad und einmalige Übernahme -----

    fn e1_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "bandcal-db-test-e1-{}-{}",
            tag,
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    /// Migrierte Datenbank mit genau einer Marke, über `.filename()` angelegt,
    /// also garantiert unter dem wörtlichen Pfad.
    fn e1_db_with_marker(path: &Path, marker: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("create db dir");
        block_on(async {
            let options = SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true);
            let pool = SqlitePool::connect_with(options).await.expect("open db");
            sqlx::migrate!("./migrations")
                .run(&pool)
                .await
                .expect("migrations");
            sqlx::query("CREATE TABLE e1_marker (name TEXT NOT NULL)")
                .execute(&pool)
                .await
                .expect("create marker table");
            sqlx::query("INSERT INTO e1_marker (name) VALUES (?)")
                .bind(marker)
                .execute(&pool)
                .await
                .expect("insert marker");
            pool.close().await;
        });
    }

    /// Öffnet über den Produktivweg `open_and_migrate` und liest die Marke.
    fn e1_open_marker(path: &Path) -> String {
        block_on(async {
            let (pool, _) = open_and_migrate(path, false)
                .await
                .expect("open_and_migrate");
            let name: String = sqlx::query_scalar("SELECT name FROM e1_marker")
                .fetch_one(&pool)
                .await
                .expect("read marker");
            pool.close().await;
            name
        })
    }

    /// Config im alten Format: nur `db_path`, ohne Merker.
    fn e1_write_old_config(app_data_dir: &Path, db_path: Option<&Path>) {
        let json = serde_json::json!({
            "db_path": db_path.map(|p| p.to_str().expect("utf-8 path"))
        });
        std::fs::write(crate::config::config_path(app_data_dir), json.to_string())
            .expect("write old config");
    }

    fn e1_config_bytes(app_data_dir: &Path) -> Vec<u8> {
        std::fs::read(crate::config::config_path(app_data_dir)).expect("read config")
    }

    fn e1_config(app_data_dir: &Path) -> crate::config::DbConfig {
        serde_json::from_slice(&e1_config_bytes(app_data_dir)).expect("parse config")
    }

    fn e1_target(app_data_dir: &Path) -> PathBuf {
        resolve_db_target(app_data_dir, false)
            .expect("resolve_db_target")
            .0
    }

    /// D-02: der erste Start übernimmt die Datei, die die alte Version
    /// geöffnet hat, der zweite ändert nichts mehr.
    #[test]
    fn e1_start_adopts_decoded_file_once() {
        let root = e1_dir("adopt");
        let literal = root.join("a%20b").join("bandcal.sqlite");
        let decoded = root.join("a b").join("bandcal.sqlite");
        e1_db_with_marker(&literal, "woertlich");
        e1_db_with_marker(&decoded, "dekodiert");
        let literal_before = std::fs::read(&literal).expect("read literal db");
        e1_write_old_config(&root, Some(&literal));

        let first = e1_target(&root);
        assert_eq!(first, decoded);
        assert_eq!(e1_open_marker(&first), "dekodiert");
        let cfg = e1_config(&root);
        assert_eq!(cfg.db_path.as_deref(), decoded.to_str());
        assert!(cfg.db_path_literal);

        let config_after_first = e1_config_bytes(&root);
        assert_eq!(e1_target(&root), decoded);
        assert_eq!(e1_config_bytes(&root), config_after_first);
        assert_eq!(
            std::fs::read(&literal).expect("read literal db"),
            literal_before,
            "die nicht übernommene Datei bleibt unverändert"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// D-01: geöffnet wird genau der übergebene Pfad.
    #[test]
    fn e1_open_is_literal() {
        let root = e1_dir("literal");
        let literal = root.join("a%20b").join("bandcal.sqlite");
        e1_db_with_marker(&literal, "woertlich");

        assert_eq!(e1_open_marker(&literal), "woertlich");

        e1_db_with_marker(&root.join("a b").join("bandcal.sqlite"), "dekodiert");
        assert_eq!(e1_open_marker(&literal), "woertlich");

        let _ = std::fs::remove_dir_all(&root);
    }

    /// D-03: ohne Datei am dekodierten Pfad gilt ab sofort der wörtliche, auch
    /// wenn dort später eine Datei auftaucht.
    #[test]
    fn e1_no_decoded_file_sets_marker() {
        let root = e1_dir("no-decoded");
        let literal = root.join("a%20b").join("bandcal.sqlite");
        let decoded = root.join("a b").join("bandcal.sqlite");
        e1_db_with_marker(&literal, "woertlich");
        e1_write_old_config(&root, Some(&literal));

        assert_eq!(e1_target(&root), literal);
        let cfg = e1_config(&root);
        assert_eq!(cfg.db_path.as_deref(), literal.to_str());
        assert!(cfg.db_path_literal);

        e1_db_with_marker(&decoded, "dekodiert");
        assert_eq!(e1_target(&root), literal);

        // Gegenprobe: dieselbe Lage ohne Merker übernimmt `a b`.
        e1_write_old_config(&root, Some(&literal));
        assert_eq!(e1_target(&root), decoded);

        let _ = std::fs::remove_dir_all(&root);
    }

    /// D-03: `%2520` wird genau einmal aufgelöst, auch wenn der Merker nicht
    /// gespeichert werden kann.
    #[test]
    fn e1_double_encoding_is_resolved_once() {
        for block_write in [false, true] {
            let root = e1_dir("double");
            let literal = root.join("a%2520b").join("bandcal.sqlite");
            let once = root.join("a%20b").join("bandcal.sqlite");
            e1_db_with_marker(&once, "einmal");
            e1_db_with_marker(&root.join("a b").join("bandcal.sqlite"), "zweimal");
            e1_write_old_config(&root, Some(&literal));
            if block_write {
                std::fs::create_dir(root.join("bandcal-config.json.part")).expect("block write");
            }

            assert_eq!(e1_target(&root), once, "block_write={block_write}");
            assert_eq!(e1_target(&root), once, "block_write={block_write}");

            let _ = std::fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn e1_decoded_file_wins_over_missing_parent() {
        let root = e1_dir("missing-parent");
        let literal = root.join("a%20b").join("bandcal.sqlite");
        let decoded = root.join("a b").join("bandcal.sqlite");
        e1_db_with_marker(&decoded, "dekodiert");
        e1_write_old_config(&root, Some(&literal));

        assert_eq!(e1_target(&root), decoded);

        let _ = std::fs::remove_dir_all(&root);
    }

    /// D-04: ist gar nichts erreichbar, bleibt die Config bytegleich.
    #[test]
    fn e1_unreachable_parent_writes_nothing() {
        let root = e1_dir("unreachable");
        let literal = root.join("weg%20da").join("bandcal.sqlite");
        e1_write_old_config(&root, Some(&literal));
        let before = e1_config_bytes(&root);

        match resolve_db_target(&root, false) {
            Err(StartupError::UnreachablePath { requested }) => assert_eq!(requested, literal),
            other => panic!("erwartete UnreachablePath, bekam: {:?}", other),
        }
        assert_eq!(e1_config_bytes(&root), before);

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Dekodiert unter Windows unmöglich (`?`) oder kein UTF-8: wörtlich.
    #[test]
    fn e1_impossible_decoded_name_uses_literal() {
        for folder in ["x%3Fy", "x%FFy"] {
            let root = e1_dir("impossible");
            let literal = root.join(folder).join("bandcal.sqlite");
            e1_db_with_marker(&literal, "woertlich");
            e1_write_old_config(&root, Some(&literal));

            assert_eq!(e1_target(&root), literal, "{folder}");

            let _ = std::fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn e1_write_failure_keeps_decoded() {
        let root = e1_dir("write-failure");
        let literal = root.join("a%20b").join("bandcal.sqlite");
        let decoded = root.join("a b").join("bandcal.sqlite");
        e1_db_with_marker(&literal, "woertlich");
        e1_db_with_marker(&decoded, "dekodiert");
        e1_write_old_config(&root, Some(&literal));
        // `write_config` schreibt über die `.part`-Datei; als Ordner blockiert.
        std::fs::create_dir(root.join("bandcal-config.json.part")).expect("block write");
        let before = e1_config_bytes(&root);

        assert_eq!(e1_target(&root), decoded);
        assert_eq!(e1_config_bytes(&root), before);
        assert_eq!(e1_target(&root), decoded);

        let _ = std::fs::remove_dir_all(&root);
    }

    /// D-04: „Standard verwenden“ und ein Config-Problem schreiben nie.
    #[test]
    fn e1_force_default_and_problem_write_nothing() {
        // (a) eigener Pfad in alter Config
        let root = e1_dir("force-a");
        let literal = root.join("a%20b").join("bandcal.sqlite");
        e1_db_with_marker(&literal, "woertlich");
        e1_write_old_config(&root, Some(&literal));
        let before = e1_config_bytes(&root);
        let (path, is_network, fallback) = resolve_db_target(&root, true).expect("force_default");
        assert_eq!(path, root.join("bandcal.sqlite"));
        assert!(!is_network);
        assert_eq!(fallback, Some(literal));
        assert_eq!(e1_config_bytes(&root), before);
        let _ = std::fs::remove_dir_all(&root);

        // (b) Standardpfad mit Prozentkodierung, Datei am dekodierten Ort
        let root = e1_dir("force-b");
        let app_dir = root.join("d%20x");
        std::fs::create_dir_all(&app_dir).expect("create app dir");
        let decoded = root.join("d x").join("bandcal.sqlite");
        e1_db_with_marker(&decoded, "dekodiert");
        let (path, _, fallback) = resolve_db_target(&app_dir, true).expect("force_default");
        assert_eq!(path, decoded);
        assert_eq!(fallback, None);
        assert!(!crate::config::config_path(&app_dir).exists());

        // (c) wie (b) mit unlesbarem JSON
        std::fs::write(crate::config::config_path(&app_dir), "{ kein json").expect("write");
        let result = resolve_db_target(&app_dir, false);
        assert!(
            matches!(result, Err(StartupError::ConfigProblem { .. })),
            "erwartete ConfigProblem, bekam: {:?}",
            result
        );
        assert!(!crate::config::config_path(&app_dir).exists());
        let (path, _, _) = resolve_db_target(&app_dir, true).expect("force_default");
        assert_eq!(path, decoded);
        assert!(!crate::config::config_path(&app_dir).exists());

        // (d) Merker gesetzt und kein eigener Pfad: der Standardpfad gilt wörtlich
        std::fs::write(
            crate::config::config_path(&app_dir),
            r#"{"db_path":null,"db_path_literal":true}"#,
        )
        .expect("write");
        let before = e1_config_bytes(&app_dir);
        let (path, _, _) = resolve_db_target(&app_dir, true).expect("force_default");
        assert_eq!(path, app_dir.join("bandcal.sqlite"));
        assert_eq!(e1_config_bytes(&app_dir), before);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn e1_default_path_without_percent_writes_no_config() {
        let root = e1_dir("plain");
        for _ in 0..2 {
            assert_eq!(e1_target(&root), root.join("bandcal.sqlite"));
            assert!(!crate::config::config_path(&root).exists());
        }

        e1_write_old_config(&root, None);
        let before = e1_config_bytes(&root);
        for _ in 0..2 {
            assert_eq!(e1_target(&root), root.join("bandcal.sqlite"));
            assert_eq!(e1_config_bytes(&root), before);
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn e1_default_path_with_percent() {
        // Mit Datei am dekodierten Standardpfad: übernommen.
        let root = e1_dir("default-file");
        let app_dir = root.join("d%20x");
        std::fs::create_dir_all(&app_dir).expect("create app dir");
        let decoded = root.join("d x").join("bandcal.sqlite");
        e1_db_with_marker(&decoded, "dekodiert");

        assert_eq!(e1_target(&app_dir), decoded);
        let cfg = e1_config(&app_dir);
        assert_eq!(cfg.db_path.as_deref(), decoded.to_str());
        assert!(cfg.db_path_literal);
        assert_eq!(e1_target(&app_dir), decoded);
        let _ = std::fs::remove_dir_all(&root);

        // Ohne Datei: nur der Merker, kein eigener Pfad.
        let root = e1_dir("default-empty");
        let app_dir = root.join("d%20x");
        std::fs::create_dir_all(&app_dir).expect("create app dir");

        assert_eq!(e1_target(&app_dir), app_dir.join("bandcal.sqlite"));
        let cfg = e1_config(&app_dir);
        assert_eq!(cfg.db_path, None);
        assert!(cfg.db_path_literal);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn e1_unclear_metadata_is_not_absence() {
        use std::io::ErrorKind;
        let of = |kind: ErrorKind| classify_decoded_file(Err(std::io::Error::from(kind)));

        assert_eq!(of(ErrorKind::PermissionDenied), DecodedFile::Unclear);
        for kind in [
            ErrorKind::NotFound,
            ErrorKind::InvalidInput,
            ErrorKind::InvalidFilename,
            ErrorKind::NotADirectory,
        ] {
            assert_eq!(of(kind), DecodedFile::Absent, "{kind:?}");
        }

        let root = e1_dir("classify");
        assert_eq!(
            classify_decoded_file(std::fs::metadata(&root)),
            DecodedFile::Absent
        );
        let file = root.join("f");
        std::fs::write(&file, b"x").expect("write");
        assert_eq!(
            classify_decoded_file(std::fs::metadata(&file)),
            DecodedFile::Present
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn e1_forced_default_unclear_is_error() {
        let literal = PathBuf::from("C:\\d%20x\\bandcal.sqlite");
        let decoded = PathBuf::from("C:\\d x\\bandcal.sqlite");
        let pick = |decoded_path: Option<&PathBuf>, state| {
            forced_default_path(literal.clone(), decoded_path.cloned(), state)
        };

        match pick(Some(&decoded), DecodedFile::Unclear) {
            Err(StartupError::Database { message, db_path }) => {
                assert_eq!(db_path, decoded);
                assert_eq!(
                    message,
                    "Auf die Datenbank am Standardort kann nicht zugegriffen werden."
                );
            }
            other => panic!("erwartete Database, bekam: {:?}", other),
        }
        assert_eq!(
            pick(Some(&decoded), DecodedFile::Present).expect("Datei"),
            decoded
        );
        assert_eq!(
            pick(Some(&decoded), DecodedFile::Absent).expect("keine Datei"),
            literal
        );
        assert_eq!(
            pick(None, DecodedFile::Absent).expect("nicht kodiert"),
            literal
        );

        // Kein weiteres Standard-Angebot im Dialog, also keine Schleife.
        let root = e1_dir("no-loop");
        e1_write_old_config(&root, Some(&literal));
        assert!(!standard_db_escape_available(&root, true));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Ordner-Verweis auf sich selbst: `metadata` darunter scheitert weder mit
    /// `NotFound` noch mit einem Namensfehler. Ohne Adminrechte anlegbar.
    fn e1_self_loop(link: &Path) {
        #[cfg(windows)]
        {
            let status = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(link)
                .stdout(std::process::Stdio::null())
                .status()
                .expect("mklink");
            assert!(status.success(), "mklink /J fehlgeschlagen");
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(link, link).expect("symlink");
    }

    fn e1_remove_link(link: &Path) {
        #[cfg(windows)]
        std::fs::remove_dir(link).expect("remove junction");
        #[cfg(unix)]
        std::fs::remove_file(link).expect("remove symlink");
    }

    /// D-02: ist unklar, ob am dekodierten Pfad eine Datei liegt, startet
    /// BandCal keine andere Datenbank und schreibt nichts.
    #[test]
    fn e1_unclear_decoded_path_stops_start() {
        let root = e1_dir("unclear");
        let literal = root.join("a%20b").join("bandcal.sqlite");
        let link = root.join("a b");
        let decoded = link.join("bandcal.sqlite");
        e1_db_with_marker(&literal, "woertlich");
        e1_self_loop(&link);
        e1_write_old_config(&root, Some(&literal));
        let before = e1_config_bytes(&root);

        assert_eq!(
            classify_decoded_file(std::fs::metadata(&decoded)),
            DecodedFile::Unclear
        );
        match resolve_db_target(&root, false) {
            Err(StartupError::UnreachablePath { requested }) => assert_eq!(requested, decoded),
            other => panic!("erwartete UnreachablePath, bekam: {:?}", other),
        }
        assert_eq!(e1_config_bytes(&root), before);

        e1_remove_link(&link);
        let _ = std::fs::remove_dir_all(&root);
    }

    // ----- CRED-01/D-11: Startup-Sweep `encrypt_plaintext_credentials` -----

    async fn mem_pool() -> SqlitePool {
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

    /// D-11: ein zweiter Sweep-Lauf aendert nichts an bereits verschluesselten
    /// Werten (kein Doppelverschluesseln) und meldet weiterhin `false`.
    #[test]
    fn credential_sweep_is_idempotent() {
        block_on(async {
            let pool = mem_pool().await;
            sqlx::query("UPDATE settings SET smtp_password = ?, caldav_password = ? WHERE id = 1")
                .bind("klartext-smtp")
                .bind("klartext-caldav")
                .execute(&pool)
                .await
                .expect("seed plaintext");

            let first = encrypt_plaintext_credentials(&pool)
                .await
                .expect("erster Sweep");
            assert!(
                !first,
                "erster Sweep darf keinen unreadable-Fund melden (frisch verschluesselt)"
            );

            let row =
                sqlx::query("SELECT smtp_password, caldav_password FROM settings WHERE id = 1")
                    .fetch_one(&pool)
                    .await
                    .expect("read after first sweep");
            let smtp_after_first: String = row.get("smtp_password");
            let caldav_after_first: String = row.get("caldav_password");
            assert!(smtp_after_first.starts_with(crate::crypto::ENC_PREFIX));
            assert!(caldav_after_first.starts_with(crate::crypto::ENC_PREFIX));

            let second = encrypt_plaintext_credentials(&pool)
                .await
                .expect("zweiter Sweep");
            assert!(!second);

            let row2 =
                sqlx::query("SELECT smtp_password, caldav_password FROM settings WHERE id = 1")
                    .fetch_one(&pool)
                    .await
                    .expect("read after second sweep");
            let smtp_after_second: String = row2.get("smtp_password");
            let caldav_after_second: String = row2.get("caldav_password");

            assert_eq!(
                smtp_after_first, smtp_after_second,
                "zweiter Sweep darf den Ciphertext nicht veraendern (keine Doppelverschluesselung)"
            );
            assert_eq!(
                caldav_after_first, caldav_after_second,
                "zweiter Sweep darf den Ciphertext nicht veraendern (keine Doppelverschluesselung)"
            );
        });
    }

    /// D-11a: ein Leerstring bleibt exakt `''` -- kein `enc:v1:`-Praefix,
    /// sonst wuerde die UI nach einem CalDAV-Disconnect faelschlich
    /// "Passwort hinterlegt" melden und der Sweep waere gegenueber dem
    /// Disconnect-Pfad nicht mehr idempotent.
    #[test]
    fn credential_sweep_skips_empty_strings() {
        block_on(async {
            let pool = mem_pool().await;
            sqlx::query("UPDATE settings SET smtp_password = '', caldav_password = ? WHERE id = 1")
                .bind("klartext")
                .execute(&pool)
                .await
                .expect("seed");

            encrypt_plaintext_credentials(&pool).await.expect("sweep");

            let row =
                sqlx::query("SELECT smtp_password, caldav_password FROM settings WHERE id = 1")
                    .fetch_one(&pool)
                    .await
                    .expect("read");
            let smtp: String = row.get("smtp_password");
            let caldav: String = row.get("caldav_password");
            assert_eq!(
                smtp, "",
                "Leerstring darf NIE verschluesselt werden (D-11a)"
            );
            assert!(caldav.starts_with(crate::crypto::ENC_PREFIX));
        });
    }

    /// D-10: ein nicht entschluesselbarer `enc:v1:`-Wert wird gemeldet
    /// (Rueckgabe `true`), der Ciphertext bleibt aber byteweise unveraendert
    /// -- niemals ueberschrieben oder geleert.
    #[test]
    fn credential_sweep_flags_unreadable_values() {
        block_on(async {
            let pool = mem_pool().await;
            let corrupt = format!("{}not-valid-base64!!!", crate::crypto::ENC_PREFIX);
            sqlx::query("UPDATE settings SET smtp_password = '', caldav_password = ? WHERE id = 1")
                .bind(&corrupt)
                .execute(&pool)
                .await
                .expect("seed corrupt ciphertext");

            let result = encrypt_plaintext_credentials(&pool).await.expect("sweep");
            assert!(
                result,
                "nicht entschluesselbarer Wert muss gemeldet werden (D-10/D-14)"
            );

            let row = sqlx::query("SELECT caldav_password FROM settings WHERE id = 1")
                .fetch_one(&pool)
                .await
                .expect("read");
            let caldav: String = row.get("caldav_password");
            assert_eq!(
                caldav, corrupt,
                "Ciphertext darf NIE angefasst werden, auch wenn er nicht lesbar ist (D-10)"
            );
        });
    }

    /// D-11: beide Spalten werden in EINER Transaktion verschluesselt -- nach
    /// dem Sweep tragen BEIDE den Praefix (Nachweis gegen einen Teilzustand).
    #[test]
    fn credential_sweep_encrypts_both_columns_in_one_transaction() {
        block_on(async {
            let pool = mem_pool().await;
            sqlx::query("UPDATE settings SET smtp_password = ?, caldav_password = ? WHERE id = 1")
                .bind("smtp-klartext")
                .bind("caldav-klartext")
                .execute(&pool)
                .await
                .expect("seed");

            encrypt_plaintext_credentials(&pool).await.expect("sweep");

            let row =
                sqlx::query("SELECT smtp_password, caldav_password FROM settings WHERE id = 1")
                    .fetch_one(&pool)
                    .await
                    .expect("read");
            let smtp: String = row.get("smtp_password");
            let caldav: String = row.get("caldav_password");
            assert!(smtp.starts_with(crate::crypto::ENC_PREFIX));
            assert!(caldav.starts_with(crate::crypto::ENC_PREFIX));
        });
    }

    /// UAT T3 (Phase 04): eine Vor-0.4-DB mit Klartext-Zugangsdaten durchlaeuft
    /// den echten Startpfad (`open_and_migrate`, z. B. Neustart nach Import).
    /// Danach darf der Klartext weder in der DB-Datei noch in `-wal`/`-shm`
    /// stehen.
    ///
    /// Deterministisch statt vom Zufall abhaengig (ob `close()` das WAL loescht):
    /// Die Quelle wird mit `wal_autocheckpoint=0` geseedet, ihre Hauptdatei- und
    /// WAL-Bytes werden bei NOCH OFFENEM Pool gelesen und als Ziel abgelegt
    /// (Technik wie `write_hot_wal_fixture` in commands/settings.rs). Das Ziel
    /// traegt den Klartext damit nachweislich NUR in einem heissen `-wal`.
    #[test]
    fn startup_sweep_leaves_no_cleartext_in_live_db_bytes() {
        const SMTP_PLAIN: &str = "T3-smtp-klartext-4711";
        const CALDAV_PLAIN: &str = "T3-caldav-klartext-4711";

        fn contains(raw: &[u8], needle: &str) -> bool {
            raw.windows(needle.len()).any(|w| w == needle.as_bytes())
        }

        block_on(async {
            // 1. Quelle: migrierte DB, Verbindung offen halten.
            let src = temp_db_path("t3_sweep_src");
            let (seed_pool, _) = open_and_migrate(&src, false)
                .await
                .expect("Quelle migrieren");
            seed_pool.close().await;

            let raw = SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(
                    SqliteConnectOptions::new()
                        .filename(&src)
                        .create_if_missing(false)
                        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal),
                )
                .await
                .expect("Rohverbindung");
            sqlx::query("PRAGMA wal_autocheckpoint=0")
                .execute(&raw)
                .await
                .expect("Autocheckpoint aus");
            sqlx::query("UPDATE settings SET smtp_password = ?, caldav_password = ? WHERE id = 1")
                .bind(SMTP_PLAIN)
                .bind(CALDAV_PLAIN)
                .execute(&raw)
                .await
                .expect("Klartext seeden");
            let src_wal = PathBuf::from(format!("{}-wal", src.display()));
            let main_bytes = std::fs::read(&src).expect("Hauptdatei lesen");
            let wal_bytes = std::fs::read(&src_wal).expect("heisses WAL lesen");
            raw.close().await;

            // 2. Ziel: Hauptdatei ohne Klartext + heisses -wal MIT Klartext.
            let target = temp_db_path("t3_sweep_target");
            let target_wal = PathBuf::from(format!("{}-wal", target.display()));
            let target_shm = PathBuf::from(format!("{}-shm", target.display()));
            std::fs::write(&target, &main_bytes).expect("Ziel-Hauptdatei");
            std::fs::write(&target_wal, &wal_bytes).expect("Ziel-WAL");

            // Negativkontrolle: ohne sie waere der Test auch ohne Fix gruen.
            assert!(
                !contains(&main_bytes, SMTP_PLAIN),
                "Testvoraussetzung: Klartext darf nicht in der Hauptdatei stehen"
            );
            assert!(
                contains(&wal_bytes, SMTP_PLAIN) && contains(&wal_bytes, CALDAV_PLAIN),
                "Testvoraussetzung: Klartext muss im heissen -wal stehen"
            );

            // 3. Echter Startpfad + sauberes Schliessen.
            let (pool, _) = open_and_migrate(&target, false).await.expect("Neustart");
            let row =
                sqlx::query("SELECT smtp_password, caldav_password FROM settings WHERE id = 1")
                    .fetch_one(&pool)
                    .await
                    .expect("lesen");
            let smtp: String = row.get("smtp_password");
            let caldav: String = row.get("caldav_password");
            let enc_ok = smtp.starts_with(crate::crypto::ENC_PREFIX)
                && caldav.starts_with(crate::crypto::ENC_PREFIX);

            // Zustand der App im LAUFENDEN Betrieb (Pool noch offen): hier
            // haengt der Klartext deterministisch in den alten WAL-Frames --
            // ob `close()` das WAL spaeter loescht, ist nicht garantiert
            // (Crash, zweiter Leser, Checkpoint busy).
            let mut hits = Vec::new();
            let scan = |phase: &str, hits: &mut Vec<String>| {
                for p in [&target, &target_wal, &target_shm] {
                    if let Ok(bytes) = std::fs::read(p) {
                        for needle in [SMTP_PLAIN, CALDAV_PLAIN] {
                            if contains(&bytes, needle) {
                                hits.push(format!("{} in {} ({})", needle, p.display(), phase));
                            }
                        }
                    }
                }
            };
            scan("Pool offen", &mut hits);
            pool.close().await;
            scan("nach close", &mut hits);
            for p in [&src, &src_wal, &target, &target_wal, &target_shm] {
                let _ = std::fs::remove_file(p);
            }
            let _ = std::fs::remove_file(PathBuf::from(format!("{}-shm", src.display())));

            assert!(enc_ok, "beide Werte muessen nach dem Sweep enc:v1: tragen");
            assert!(
                hits.is_empty(),
                "Klartext-Reste nach dem Start-Sweep: {:?}",
                hits
            );
        });
    }

    /// Q1-Punkt 2: der App-Pool erzwingt Fremdschluessel auf JEDER Verbindung.
    /// `PRAGMA foreign_keys` ist ein Per-Connection-Flag; deshalb werden zwei
    /// Verbindungen gleichzeitig gehalten und beide gelesen. Grenze (ehrlich):
    /// der Test kann die explizite `.foreign_keys(true)`-Zeile nicht vom
    /// sqlx-Default (ebenfalls AN) unterscheiden -- er pinnt das Ergebnis,
    /// nicht die Zeile. Rotlauf mit `.foreign_keys(false)` bricht ihn.
    #[test]
    fn q1hw_app_pool_enforces_foreign_keys() {
        block_on(async {
            let path = temp_db_path("q1hw_fk");
            let (pool, _existed) = open_and_migrate(&path, false)
                .await
                .expect("open_and_migrate");

            let mut c1 = pool.acquire().await.expect("conn 1");
            let mut c2 = pool.acquire().await.expect("conn 2");
            let fk1: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
                .fetch_one(&mut *c1)
                .await
                .expect("pragma 1");
            let fk2: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
                .fetch_one(&mut *c2)
                .await
                .expect("pragma 2");
            drop(c1);
            drop(c2);
            pool.close().await;
            let _ = std::fs::remove_file(&path);
            let _ = std::fs::remove_file(format!("{}-wal", path.display()));
            let _ = std::fs::remove_file(format!("{}-shm", path.display()));

            assert_eq!(fk1, 1, "foreign_keys muss auf Verbindung 1 AN sein");
            assert_eq!(fk2, 1, "foreign_keys muss auf Verbindung 2 AN sein");
        });
    }

    // ----- HYG-03: Indizes auf `blockers` -----

    #[test]
    fn hyg03_blocker_indexes_exist() {
        block_on(async {
            let pool = mem_pool().await;
            let index_sql = |name: &'static str| {
                sqlx::query_scalar::<_, String>(
                    "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = ?",
                )
                .bind(name)
                .fetch_optional(&pool)
            };

            let recurrence = index_sql("idx_blockers_recurrence_group_id")
                .await
                .expect("sqlite_master")
                .expect("Index auf recurrence_group_id fehlt");
            assert!(
                recurrence.contains("recurrence_group_id IS NOT NULL"),
                "Index ist nicht partiell: {recurrence}"
            );

            let end_at = index_sql("idx_blockers_end_at")
                .await
                .expect("sqlite_master")
                .expect("Index auf end_at fehlt");
            assert!(
                !end_at.to_uppercase().contains("WHERE"),
                "Index darf nicht partiell sein: {end_at}"
            );
        });
    }

    // ----- HYG-03: Migrationen auf der Kopie einer vorhandenen Datenbank -----

    /// Ordner mit der Kopie. Sie enthält echte Zugangsdaten, deshalb löscht
    /// `drop` den Ordner auch bei einer Panic.
    struct CopyDir(PathBuf);

    impl CopyDir {
        fn remove(&self) {
            // Nach einem fehlgeschlagenen Start kann das Datei-Handle noch kurz offen sein.
            for attempt in 1..=10 {
                if std::fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(20 * attempt));
            }
        }
    }

    impl Drop for CopyDir {
        fn drop(&mut self) {
            self.remove();
        }
    }

    /// Bytes der Datenbank und, falls vorhanden, ihrer `-wal`.
    type DbBytes = (Vec<u8>, Option<Vec<u8>>);

    fn wal_of(path: &Path) -> PathBuf {
        let mut name = path.as_os_str().to_owned();
        name.push("-wal");
        PathBuf::from(name)
    }

    /// Liest nur Bytes, ohne SQLite. Fehlertexte nennen keinen Pfad.
    fn read_db_bytes(path: &Path) -> Result<DbBytes, String> {
        let read = |p: &Path| std::fs::read(p).map_err(|e| format!("nicht lesbar: {}", e.kind()));
        let wal = wal_of(path);
        let wal = if wal.exists() {
            Some(read(&wal)?)
        } else {
            None
        };
        Ok((read(path)?, wal))
    }

    /// Höchste Version und Zeilen in `members`, `events`, `event_members`, `blockers`.
    async fn version_and_counts(pool: &SqlitePool) -> Result<(i64, [i64; 4]), String> {
        let number = |sql: &'static str| async move {
            sqlx::query_scalar::<_, i64>(sql)
                .fetch_one(pool)
                .await
                .map_err(|e| format!("{sql}: {e}"))
        };
        Ok((
            number("SELECT MAX(version) FROM _sqlx_migrations").await?,
            [
                number("SELECT COUNT(*) FROM members").await?,
                number("SELECT COUNT(*) FROM events").await?,
                number("SELECT COUNT(*) FROM event_members").await?,
                number("SELECT COUNT(*) FROM blockers").await?,
            ],
        ))
    }

    /// Derselbe Startpfad wie in der App. Gibt nur die Meldung weiter, nicht den Pfad.
    async fn start_on_copy(copy: &Path) -> Result<SqlitePool, String> {
        match open_and_migrate(copy, false).await {
            Ok((pool, _)) => Ok(pool),
            Err(StartupError::Database { message, .. }) => Err(message),
            Err(_) => Err("Startfehler".to_string()),
        }
    }

    async fn check_migrated_copy(
        pool: &SqlitePool,
        expected: (i64, [i64; 4]),
    ) -> Result<(), String> {
        let found = version_and_counts(pool).await?;
        println!("nachher: Version {}, Zählwerte {:?}", found.0, found.1);
        if found != expected {
            return Err("Version oder Zählwerte weichen ab".to_string());
        }
        let indexes: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' \
             AND name IN ('idx_blockers_recurrence_group_id', 'idx_blockers_end_at')",
        )
        .fetch_one(pool)
        .await
        .map_err(|e| e.to_string())?;
        if indexes != 2 {
            return Err(format!("{indexes} statt 2 Indizes"));
        }
        let integrity: Vec<String> = sqlx::query_scalar("PRAGMA integrity_check")
            .fetch_all(pool)
            .await
            .map_err(|e| e.to_string())?;
        if integrity != ["ok"] {
            return Err("integrity_check ist nicht ok".to_string());
        }
        println!("Indizes: {indexes}, integrity_check: ok");
        Ok(())
    }

    async fn migrate_copy(dir: &Path, original: &DbBytes) -> Result<(), String> {
        let io = |e: std::io::Error| format!("Kopie nicht möglich: {}", e.kind());
        std::fs::create_dir(dir).map_err(io)?;
        let copy = dir.join("bandcal.sqlite");
        std::fs::write(&copy, &original.0).map_err(io)?;
        if let Some(wal) = &original.1 {
            std::fs::write(wal_of(&copy), wal).map_err(io)?;
        }

        let latest = sqlx::migrate!("./migrations")
            .migrations
            .iter()
            .map(|migration| migration.version)
            .max()
            .ok_or("keine Migrationen")?;

        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().filename(&copy))
            .await
            .map_err(|e| e.to_string())?;
        let before = version_and_counts(&pool).await;
        pool.close().await;
        let (version, counts) = before?;
        println!("vorher: Version {version}, Zählwerte {counts:?}");
        if version >= latest {
            return Err("keine offene Migration, der Lauf beweist nichts".to_string());
        }

        let pool = start_on_copy(&copy).await?;
        let checked = check_migrated_copy(&pool, (latest, counts)).await;
        pool.close().await;
        checked?;

        // Neustart: sqlx vergleicht die gespeicherten Prüfsummen.
        start_on_copy(&copy).await?.close().await;
        println!("zweiter Start: ok");
        Ok(())
    }

    /// Von Hand vor jeder neuen Migration:
    /// `BANDCAL_MIGRATION_COPY=<datei> cargo test --lib -- --ignored --exact
    /// db::tests::hyg03_existing_database_copy --nocapture`
    #[test]
    #[ignore = "braucht eine vorhandene Datenbank über BANDCAL_MIGRATION_COPY"]
    fn hyg03_existing_database_copy() {
        let Some(path) = std::env::var_os("BANDCAL_MIGRATION_COPY").map(PathBuf::from) else {
            panic!("BANDCAL_MIGRATION_COPY ist nicht gesetzt");
        };
        block_on(async {
            let original = read_db_bytes(&path).expect("Original");
            let dir = CopyDir(
                std::env::temp_dir().join(format!("bandcal_hyg03_{}", uuid::Uuid::new_v4())),
            );
            let outcome = migrate_copy(&dir.0, &original).await;
            // Kein `assert_eq!`: es gäbe bei Abweichung die ganze Datenbank aus.
            let unchanged = read_db_bytes(&path).is_ok_and(|now| now == original);
            dir.remove();
            assert!(!dir.0.exists(), "Temp-Ordner mit der Kopie nicht gelöscht");
            assert!(unchanged, "Original verändert");
            if let Err(message) = outcome {
                panic!("{message}");
            }
            println!("Original unverändert, Kopie gelöscht");
        });
    }

    /// Eigener Ordner je Fall, damit `-wal`, `-shm` und Sicherungen mit ihm
    /// verschwinden.
    struct LineendDir(PathBuf);

    impl LineendDir {
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "bandcal_test_lineend_{tag}_{}",
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(&root).expect("create dir");
            Self(root)
        }

        fn db(&self) -> PathBuf {
            self.0.join("bandcal.sqlite")
        }
    }

    impl Drop for LineendDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Alle Spalten von `_sqlx_migrations`.
    async fn migration_table(path: &Path) -> Vec<(i64, String, String, bool, Vec<u8>, i64)> {
        let pool = open(path).await;
        let rows = sqlx::query_as(
            "SELECT version, description, CAST(installed_on AS TEXT), success, checksum, \
             execution_time FROM _sqlx_migrations ORDER BY version",
        )
        .fetch_all(&pool)
        .await
        .expect("_sqlx_migrations");
        pool.close().await;
        rows
    }

    /// D-01: Ein Build mit anderen Zeilenenden hat die Datenbank angelegt. Der
    /// Start gelingt und schreibt `_sqlx_migrations` nicht um.
    #[test]
    fn lineend_start_accepts_other_build() {
        block_on(async {
            let dir = LineendDir::new("start");
            let path = dir.db();
            let (pool, _) = open_and_migrate(&path, false).await.expect("Anlage");
            pool.close().await;
            flip_checksums(&path, 1).await;
            let before = migration_table(&path).await;

            let (pool, _) = open_and_migrate(&path, false)
                .await
                .unwrap_or_else(|e| panic!("Start: {e:?}"));
            pool.close().await;

            assert_eq!(migration_table(&path).await, before);
        });
    }

    /// Wie die Migrationsdateien beim Bauen ausgecheckt waren. `Mixed`: jede
    /// Datei ganz LF oder ganz CRLF, abwechselnd.
    #[derive(Clone, Copy, Debug)]
    enum Build {
        Lf,
        Crlf,
        Mixed,
    }

    const BUILDS: [Build; 3] = [Build::Lf, Build::Crlf, Build::Mixed];

    /// Migrator eines solchen Builds, unabhängig von den Zeilenenden des
    /// Checkouts, in dem die Tests laufen.
    fn build(kind: Build) -> Migrator {
        let migrations = migrator()
            .iter()
            .enumerate()
            .map(|(index, migration)| {
                let lf = migration.sql.as_str().replace("\r\n", "\n");
                let crlf = match kind {
                    Build::Lf => false,
                    Build::Crlf => true,
                    Build::Mixed => index % 2 == 1,
                };
                let sql = if crlf { lf.replace('\n', "\r\n") } else { lf };
                with_sql(migration, sql)
            })
            .collect();
        Migrator::with_migrations(migrations)
    }

    fn checksums(migrator: &Migrator) -> Vec<(i64, Vec<u8>)> {
        migrator
            .iter()
            .map(|m| (m.version, m.checksum.to_vec()))
            .collect()
    }

    /// Start mit diesem Build; der Pool wird gleich wieder geschlossen.
    async fn start(path: &Path, migrator: Migrator) -> Result<(), StartupError> {
        let (pool, _) = open_and_migrate_with(path, false, migrator).await?;
        pool.close().await;
        Ok(())
    }

    /// Der Start muss an den Migrationen scheitern, ohne Import-Texte im Dialog.
    async fn assert_migration_rejected(path: &Path, migrator: Migrator, label: &str) {
        match start(path, migrator).await {
            Err(StartupError::Database { message, .. }) => {
                assert!(
                    message.starts_with("Datenbank-Migrationen fehlgeschlagen: "),
                    "{label}: {message}"
                );
                assert!(!message.contains("übernommen"), "{label}: {message}");
                assert!(
                    !message.contains("Prüfsumme der Migration"),
                    "{label}: {message}"
                );
            }
            other => panic!("{label}: erwartet Migrationsfehler, bekam {other:?}"),
        }
    }

    async fn execute(path: &Path, statement: &'static str) {
        let pool = open(path).await;
        sqlx::query(statement)
            .execute(&pool)
            .await
            .expect(statement);
        pool.close().await;
    }

    async fn member_names(path: &Path) -> String {
        let pool = open(path).await;
        let names = sqlx::query_scalar("SELECT group_concat(name) FROM members")
            .fetch_one(&pool)
            .await
            .expect("members");
        pool.close().await;
        names
    }

    const ANNA: &str =
        "INSERT INTO members (id, name, email) VALUES (1, 'Anna', 'anna@example.com')";

    /// D-05: jede Paarung aus Build und Datenbank startet, auch ein zweites Mal.
    #[test]
    fn lineend_build_matrix() {
        block_on(async {
            for (lf, crlf) in checksums(&build(Build::Lf))
                .into_iter()
                .zip(checksums(&build(Build::Crlf)))
            {
                assert_ne!(lf, crlf, "die Fassungen müssen sich unterscheiden");
            }
            for database in BUILDS {
                for app in BUILDS {
                    let label = format!("Datenbank {database:?}, Build {app:?}");
                    let dir = LineendDir::new("matrix");
                    let path = dir.db();
                    start(&path, build(database))
                        .await
                        .unwrap_or_else(|e| panic!("{label}: Anlage: {e:?}"));
                    assert_eq!(
                        stored_checksums(&path).await,
                        checksums(&build(database)),
                        "{label}"
                    );
                    let before = migration_table(&path).await;

                    for run in 1..=2 {
                        start(&path, build(app))
                            .await
                            .unwrap_or_else(|e| panic!("{label}: Start {run}: {e:?}"));
                        assert_eq!(migration_table(&path).await, before, "{label}");
                    }
                }
            }
        });
    }

    /// D-05: Update von v0.4 mit anderen Zeilenenden, die offenen Migrationen
    /// laufen.
    #[test]
    fn lineend_from_v04_with_pending() {
        const V04: i64 = 20261126130000;
        block_on(async {
            for (database, app) in [
                (Build::Crlf, Build::Lf),
                (Build::Lf, Build::Crlf),
                (Build::Mixed, Build::Crlf),
            ] {
                let label = format!("Datenbank {database:?}, Build {app:?}");
                let dir = LineendDir::new("v04");
                let path = dir.db();
                let mut older = build(database);
                older.migrations = older
                    .iter()
                    .filter(|m| m.version <= V04)
                    .cloned()
                    .collect::<Vec<_>>()
                    .into();
                assert_eq!(older.migrations.last().map(|m| m.version), Some(V04));
                start(&path, older)
                    .await
                    .unwrap_or_else(|e| panic!("{label}: Anlage: {e:?}"));
                execute(&path, ANNA).await;
                let before = migration_table(&path).await;

                start(&path, build(app))
                    .await
                    .unwrap_or_else(|e| panic!("{label}: Start: {e:?}"));

                let after = migration_table(&path).await;
                assert!(after.len() > before.len(), "{label}: nichts war offen");
                assert_eq!(after.len(), build(app).migrations.len(), "{label}");
                assert_eq!(after[..before.len()], before[..], "{label}");
                assert_eq!(member_names(&path).await, "Anna", "{label}");
            }
        });
    }

    /// D-02: eine gefüllte `-wal` neben der Datenbank bleibt erhalten.
    #[test]
    fn lineend_hot_wal_survives() {
        block_on(async {
            let dir = LineendDir::new("wal");
            let origin = dir.0.join("ursprung.sqlite");
            start(&origin, build(Build::Crlf)).await.expect("Anlage");
            execute(&origin, ANNA).await;
            let path = dir.db();
            // Die Umbenennung in „Berta“ steht nur in der `-wal`.
            copy_with_hot_wal(&origin, &path).await;

            start(&path, build(Build::Lf))
                .await
                .unwrap_or_else(|e| panic!("Start: {e:?}"));

            assert_eq!(member_names(&path).await, "Berta");
        });
    }

    /// D-03: geänderter Inhalt bleibt draußen, auch wenn zusätzlich die
    /// Zeilenenden abweichen. Eine in sich gemischte Datei zählt dazu.
    #[test]
    fn lineend_start_rejects_changed_content() {
        block_on(async {
            let first = &build(Build::Lf).migrations[0];
            let lf = first.sql.as_str().to_string();
            let changed = format!("{lf}-- geändert");
            let mixed = lf.replacen('\n', "\r\n", 1);
            assert!(lf.matches('\n').count() > 1, "sonst wäre nichts gemischt");

            for (case, sql) in [
                ("geändert", changed.clone()),
                ("geändert, CRLF", changed.replace('\n', "\r\n")),
                ("in sich gemischt", mixed),
            ] {
                for app in [Build::Lf, Build::Crlf] {
                    let label = format!("{case}, Build {app:?}");
                    let dir = LineendDir::new("inhalt");
                    let path = dir.db();
                    start(&path, build(Build::Lf)).await.expect("Anlage");
                    set_checksum(&path, first.version, checksum_of(first, sql.clone())).await;

                    assert_migration_rejected(&path, build(app), &label).await;
                }
            }
        });
    }

    /// D-03: eine Datenbank aus einer neueren Fassung startet nicht.
    #[test]
    fn lineend_start_rejects_unknown_version() {
        block_on(async {
            let dir = LineendDir::new("version");
            let path = dir.db();
            start(&path, build(Build::Crlf)).await.expect("Anlage");
            execute(
                &path,
                "INSERT INTO _sqlx_migrations (version, description, success, checksum, \
                 execution_time) VALUES (99990101000000, 'neuer', 1, x'00', 0)",
            )
            .await;

            assert_migration_rejected(&path, build(Build::Lf), "unbekannte Version").await;
        });
    }

    /// D-03: ohne `_sqlx_migrations` wird nichts angepasst, jeder Build legt an
    /// und speichert seine eigenen Prüfsummen.
    #[test]
    fn lineend_fresh_database() {
        block_on(async {
            for kind in BUILDS {
                let dir = LineendDir::new("frisch");
                let path = dir.db();
                assert!(!path.exists());

                start(&path, build(kind))
                    .await
                    .unwrap_or_else(|e| panic!("Build {kind:?}: {e:?}"));

                assert_eq!(
                    stored_checksums(&path).await,
                    checksums(&build(kind)),
                    "Build {kind:?}"
                );
            }
        });
    }
}

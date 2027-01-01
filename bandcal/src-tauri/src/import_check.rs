//! SEC-07/D-09: prüft eine fremde Datenbank an einer Wegwerfkopie, bevor
//! BandCal sie übernimmt: Integrität, Probemigration und Vergleich der Struktur
//! mit einer frisch migrierten Datenbank. Die Quelle wird nie zum Schreiben
//! geöffnet.
//!
//! D-11: sqlx hasht die rohen Bytes jeder Migration, ein Build mit CRLF
//! speichert also andere Prüfsummen als einer mit LF. Gelöst wird das nicht über
//! die Migrationen oder `.gitattributes`: jede bestehende Installation hat die
//! Prüfsummen ihres Builds gespeichert, eine Änderung der Dateien sperrte sie
//! aus. Der Import gleicht deshalb die `.part` an. Start und „Übernehmen“ lassen
//! die gespeicherten Prüfsummen stehen und passen den Migrator im Speicher an
//! ([`adapt_line_endings`]).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use sqlx::migrate::{Migration, Migrator};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{AssertSqlSafe, SqlSafeStr, SqlitePool};

use crate::error::{AppError, Result};

/// Probeordner heißen `import-probe-<uuid>`.
const PROBE_PREFIX: &str = "import-probe-";

/// Meldung für jede Datei, die die Prüfung nicht besteht.
const REJECTED: &str = "Diese Datei passt nicht zu BandCal und wurde nicht übernommen. \
     Deine Daten sind unverändert.";

/// `detail` nennt Tabelle oder Objekt, nie Zeileninhalte.
fn rejected(detail: impl std::fmt::Display) -> AppError {
    AppError::Other(format!("{REJECTED} (Technisches Detail: {detail})"))
}

/// Fehler der Prüfung selbst (z. B. volle Platte), kein Urteil über die Datei.
fn probe_failed(error: impl std::fmt::Display) -> AppError {
    AppError::Other(format!("Die Datei konnte nicht geprüft werden: {error}"))
}

/// H-7: einer Verknüpfung wird nie gefolgt. Steht vor jeder Kopie.
pub(crate) fn reject_symlink(source: &Path) -> Result<()> {
    let meta = std::fs::symlink_metadata(source)
        .map_err(|e| AppError::Other(format!("Datei nicht lesbar: {}", e)))?;
    if meta.file_type().is_symlink() {
        return Err(AppError::Other(
            "Symbolische Links sind als Import-Quelle nicht erlaubt".to_string(),
        ));
    }
    Ok(())
}

/// Lehnt eine Datenbank mit heißem Rollback-Journal (`<datei>-journal`) ab.
/// `copy_db_file_with_wal` nimmt es nicht mit: geprüft oder gesichert würde nur
/// die halb geschriebene Hauptdatei, SQLite spielt das Journal aber beim
/// nächsten Öffnen ein. Heiß ist es wie bei SQLite, wenn das erste Byte nicht 0
/// ist; ein leeres (TRUNCATE) oder genulltes (PERSIST) Journal zählt nicht.
/// Gelesen wird nur.
pub(crate) fn reject_hot_journal(source: &Path) -> Result<()> {
    use std::io::Read;

    let mut name = source.file_name().unwrap_or_default().to_os_string();
    name.push("-journal");
    let mut first = [0u8; 1];
    let read = std::fs::File::open(source.with_file_name(&name))
        .and_then(|mut journal| journal.read(&mut first));
    match read {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(probe_failed(e)),
        Ok(_) if first[0] == 0 => Ok(()),
        Ok(_) => Err(AppError::Other(format!(
            "Die Datenbank wird gerade benutzt oder wurde nicht sauber geschlossen \
             (daneben liegt „{}“). Öffne sie einmal mit BandCal oder dem ursprünglichen \
             Programm, beende es sauber und versuche es erneut. Es wurde nichts verändert.",
            name.to_string_lossy()
        ))),
    }
}

/// Entfernt eine Schreibschutz-Markierung, die `fs::copy` von der Quelle
/// übernommen hat.
pub(crate) fn make_writable(path: &Path) -> Result<()> {
    let mut permissions = std::fs::metadata(path).map_err(probe_failed)?.permissions();
    if !permissions.readonly() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(permissions.mode() | 0o200);
    }
    // Unter Windows fällt nur das Attribut weg; die Warnung meint Unix.
    #[cfg(not(unix))]
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    std::fs::set_permissions(path, permissions).map_err(probe_failed)
}

/// Import und Wiederherstellen: prüft die schon vorbereitete `.part`. Geschrieben
/// wird in sie nur, wenn Prüfsummen allein wegen der Zeilenenden abweichen;
/// migriert wird sie erst beim nächsten Start.
pub(crate) async fn check_staged_part(
    part: &Path,
    probe_root: &Path,
    expected_version: i64,
) -> Result<()> {
    // Ein Ordner für beide Kopien: ein zweites `ProbeDir::create` räumte den
    // ersten als Rest weg.
    let probe = ProbeDir::create(probe_root)?;
    let mut db = probe.db();
    std::fs::copy(part, &db).map_err(probe_failed)?;

    // Erst lesen: in eine beschädigte, neuere oder fremde Datei wird nichts
    // geschrieben.
    let pool = open_probe(&db).await?;
    let outdated = async {
        check_readable(&pool, expected_version).await?;
        line_ending_differences(&pool).await
    }
    .await;
    pool.close().await;

    if !outdated?.is_empty() {
        normalize_line_ending_checksums(part).await?;
        // Neue Kopie: geprüft wird genau die Datei, die übernommen wird.
        db = db.with_file_name("angeglichen.sqlite");
        std::fs::copy(part, &db).map_err(probe_failed)?;
    }
    check_probe(&db, expected_version).await
}

/// Angewendete Migrationen, deren Prüfsumme nur wegen CRLF oder LF abweicht:
/// (Version, gespeicherte, eingebettete Prüfsumme). Jede andere Abweichung ist
/// eine Ablehnung (D-09). Unbekannte Versionen lehnt die Probemigration ab.
async fn line_ending_differences(pool: &SqlitePool) -> Result<Vec<(i64, Vec<u8>, Vec<u8>)>> {
    let applied: Vec<(i64, Vec<u8>)> =
        sqlx::query_as("SELECT version, checksum FROM _sqlx_migrations ORDER BY version")
            .fetch_all(pool)
            .await
            .map_err(|_| rejected("Prüfsummen nicht lesbar"))?;
    let migrator = sqlx::migrate!("./migrations");
    let mut differences = Vec::new();
    for (version, stored) in applied {
        let Some(migration) = migrator.iter().find(|m| m.version == version) else {
            continue;
        };
        if migration.checksum[..] == stored[..] {
            continue;
        }
        if !is_line_ending_variant(migration, &stored) {
            return Err(rejected(format!(
                "Prüfsumme der Migration {version} weicht ab"
            )));
        }
        differences.push((version, stored, migration.checksum.to_vec()));
    }
    Ok(differences)
}

/// Gehört `checksum` zur reinen LF- oder reinen CRLF-Fassung dieser Migration?
fn is_line_ending_variant(migration: &Migration, checksum: &[u8]) -> bool {
    let lf = migration.sql.as_str().replace("\r\n", "\n");
    let crlf = lf.replace('\n', "\r\n");
    [lf, crlf].into_iter().any(|text| {
        let variant = Migration::new(
            migration.version,
            migration.description.clone(),
            migration.migration_type,
            AssertSqlSafe(text).into_sql_str(),
            migration.no_tx,
        );
        variant.checksum[..] == checksum[..]
    })
}

/// D-01: passt `migrator` im Speicher an eine Datenbank an, die ein Build mit
/// anderen Zeilenenden migriert hat. Liest nur. Jede andere Abweichung bleibt
/// stehen und wird danach von sqlx abgelehnt (D-03). Der Fehler bleibt ein
/// `sqlx::Error`, damit keine Import-Meldung in den Startdialog gerät.
pub(crate) async fn adapt_line_endings(
    migrator: &mut Migrator,
    pool: &SqlitePool,
) -> sqlx::Result<()> {
    let tables: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = '_sqlx_migrations'",
    )
    .fetch_one(pool)
    .await?;
    if tables == 0 {
        return Ok(());
    }
    let applied: Vec<(i64, Vec<u8>)> =
        sqlx::query_as("SELECT version, checksum FROM _sqlx_migrations")
            .fetch_all(pool)
            .await?;
    for migration in migrator.migrations.to_mut() {
        let Some((_, stored)) = applied.iter().find(|(v, _)| *v == migration.version) else {
            continue;
        };
        if migration.checksum[..] != stored[..] && is_line_ending_variant(migration, stored) {
            migration.checksum = stored.clone().into();
        }
    }
    Ok(())
}

/// D-11: setzt in der `.part` die Prüfsummen, die nur wegen der Zeilenenden
/// abweichen, auf den Stand dieses Programms. Nie auf eine Quelldatei anwenden.
async fn normalize_line_ending_checksums(part: &Path) -> Result<()> {
    // Bis hierher hat SQLite die `.part` nie geöffnet. Nebendateien eines
    // abgebrochenen Laufs würden jetzt in sie eingespielt.
    crate::commands::settings::remove_wal_shm_siblings(part);
    let options = SqliteConnectOptions::new()
        .filename(part)
        .create_if_missing(false)
        .journal_mode(SqliteJournalMode::Delete);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .map_err(probe_failed)?;
    let result = rewrite_checksums(&pool).await;
    pool.close().await;
    crate::commands::settings::remove_wal_shm_siblings(part);
    result
}

/// Alle Zeilen in einer Transaktion. Trifft eine Änderung nicht genau eine Zeile,
/// gilt die Datei als fremd.
async fn rewrite_checksums(pool: &SqlitePool) -> Result<()> {
    let differences = line_ending_differences(pool).await?;
    if differences.is_empty() {
        return Ok(());
    }
    let unchangeable = |version| {
        rejected(format!(
            "Prüfsumme der Migration {version} lässt sich nicht angleichen"
        ))
    };
    let mut transaction = pool.begin().await.map_err(probe_failed)?;
    for (version, stored, embedded) in differences {
        let changed = sqlx::query(
            "UPDATE _sqlx_migrations SET checksum = ?1 WHERE version = ?2 AND checksum = ?3",
        )
        .bind(embedded)
        .bind(version)
        .bind(stored)
        .execute(&mut *transaction)
        .await
        .map_err(|_| unchangeable(version))?
        .rows_affected();
        if changed != 1 {
            return Err(unchangeable(version));
        }
    }
    transaction.commit().await.map_err(probe_failed)
}

/// „Vorhandene Datenbank übernehmen“: prüft eine Kopie von `source`
/// einschließlich eines noch nicht gecheckpointeten WAL.
pub(crate) async fn check_in_place(
    source: &Path,
    probe_root: &Path,
    expected_version: i64,
) -> Result<()> {
    reject_symlink(source)?;
    reject_hot_journal(source)?;
    let probe = ProbeDir::create(probe_root)?;
    let db = probe.db();
    crate::commands::settings::copy_db_file_with_wal(source, &db)
        .await
        .map_err(probe_failed)?;
    check_probe(&db, expected_version).await
}

/// Ordner für die Wegwerfkopie. Er verschwindet beim Droppen, auch im
/// Fehlerfall; die Pools darin müssen dann geschlossen sein.
struct ProbeDir(PathBuf);

impl ProbeDir {
    fn create(root: &Path) -> Result<Self> {
        remove_leftovers(root);
        let dir = root.join(format!("{PROBE_PREFIX}{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).map_err(probe_failed)?;
        Ok(Self(dir))
    }

    fn db(&self) -> PathBuf {
        self.0.join("bandcal.sqlite")
    }
}

impl Drop for ProbeDir {
    fn drop(&mut self) {
        remove_probe(&self.0);
    }
}

/// Windows gibt Datei-Handles manchmal erst kurz nach `close()` frei.
fn remove_probe(dir: &Path) {
    for attempt in 1..=5 {
        if std::fs::remove_dir_all(dir).is_ok() || !dir.exists() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20 * attempt));
    }
    log::warn!(
        "Probeordner {:?} konnte nicht entfernt werden",
        dir.file_name().unwrap_or_default()
    );
}

/// Reste eines abgebrochenen Laufs; nur Ordner mit genau unserem Namensmuster.
fn remove_leftovers(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
        if is_dir && entry.file_name().to_str().is_some_and(is_probe_name) {
            remove_probe(&entry.path());
        }
    }
}

fn is_probe_name(name: &str) -> bool {
    name.strip_prefix(PROBE_PREFIX)
        .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id))
}

async fn open_probe(db: &Path) -> Result<SqlitePool> {
    make_writable(db)?;
    let options = SqliteConnectOptions::new()
        .filename(db)
        .create_if_missing(false)
        .foreign_keys(true);
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .map_err(|_| rejected("keine lesbare Datenbank"))
}

async fn check_probe(db: &Path, expected_version: i64) -> Result<()> {
    let pool = open_probe(db).await?;
    let result = check_pool(&pool, expected_version).await;
    pool.close().await;
    result
}

async fn check_pool(pool: &SqlitePool, expected_version: i64) -> Result<()> {
    check_readable(pool, expected_version).await?;
    // Lehnt fremden Inhalt mit eigener Meldung ab. Reine Zeilenenden-Unterschiede
    // gehen durch: beim Import ist die `.part` hier schon angeglichen,
    // „Übernehmen“ ändert die Datei nicht und der Start kommt damit zurecht.
    line_ending_differences(pool).await?;
    check_migrated(pool).await
}

/// Integrität, die nötigen Tabellen, die Versionsgrenze und außer Tabellen und
/// Indizes keine Schema-Objekte. Liest nur.
async fn check_readable(pool: &SqlitePool, expected_version: i64) -> Result<()> {
    let findings: Vec<String> = sqlx::query_scalar("PRAGMA quick_check")
        .fetch_all(pool)
        .await
        .map_err(|_| rejected("keine lesbare Datenbank"))?;
    if findings != ["ok"] {
        return Err(rejected("Integritätsprüfung fehlgeschlagen"));
    }

    for table in ["settings", "_sqlx_migrations"] {
        let found: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?",
        )
        .bind(table)
        .fetch_one(pool)
        .await
        .map_err(|_| rejected("keine lesbare Datenbank"))?;
        if found != 1 {
            return Err(rejected(format!("Tabelle „{table}“ fehlt")));
        }
    }

    // Vor der Probemigration, damit ein neueres Schema seine eigene Meldung
    // bekommt (PERS-07: älter oder gleich wird angenommen).
    let found: Option<i64> =
        sqlx::query_scalar::<_, Option<i64>>("SELECT MAX(version) FROM _sqlx_migrations")
            .fetch_one(pool)
            .await
            .map_err(|_| rejected("Schema-Version nicht lesbar"))?;
    if !matches!(found, Some(version) if version <= expected_version) {
        return Err(AppError::Other(format!(
            "Inkompatibles Datenbank-Schema (erwartet Migrations-Version {}, gefunden {:?}) -- Import abgebrochen",
            expected_version, found
        )));
    }

    // IN-B1: Trigger liefen beim ersten Schreiben, lange vor dem
    // Strukturvergleich. Keine Migration legt Trigger oder Views an, jeder
    // Fund ist also fremd. Positivliste, weil SQLite auch `TRIGGER` in der
    // Spalte `type` als Trigger lädt. Nach der Versionsgrenze, damit eine
    // neuere Fassung ihre eigene Meldung behält.
    let shape = objects(pool)
        .await
        .map_err(|_| rejected("keine lesbare Datenbank"))?;
    if let Some((_, label)) = shape
        .keys()
        .find(|(rank, _)| !matches!(*rank, TABLE | INDEX))
    {
        return Err(rejected(format!("{label} ist nicht vorgesehen")));
    }
    Ok(())
}

/// Probemigration, Einstellungszeile, Zugangsdaten und Struktur.
async fn check_migrated(pool: &SqlitePool) -> Result<()> {
    let mut migrator = sqlx::migrate!("./migrations");
    let failed = |e: String| rejected(format!("Probemigration fehlgeschlagen: {e}"));
    // Wie beim Start, sonst lehnte sqlx andere Zeilenenden hier ab.
    adapt_line_endings(&mut migrator, pool)
        .await
        .map_err(|e| failed(e.to_string()))?;
    migrator
        .run(pool)
        .await
        .map_err(|e| failed(e.to_string()))?;

    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM settings WHERE id = 1")
        .fetch_one(pool)
        .await
        .map_err(|_| rejected("Tabelle „settings“ ist nicht lesbar"))?;
    if rows != 1 {
        return Err(rejected("Einstellungszeile fehlt in Tabelle „settings“"));
    }

    // Derselbe Schritt wie beim Start: scheitert er hier, scheitert er dort.
    // Nicht lesbare Werte eines anderen Windows-Kontos sind kein Fehler.
    crate::db::encrypt_plaintext_credentials(pool)
        .await
        .map_err(|e| rejected(format!("Zugangsdaten in Tabelle „settings“: {e}")))?;

    compare_structure(pool).await
}

/// Bezeichnung eines Teils der Struktur (mit Rang für die Reihenfolge der
/// Meldung) und sein Inhalt.
type Shape = BTreeMap<(u8, String), String>;

/// Ränge der einzigen Objekte, die eine BandCal-Datenbank enthält.
const TABLE: u8 = 0;
const INDEX: u8 = 3;

/// Das Soll kommt aus dem eingebetteten Migrator, nicht aus einer festen Liste.
async fn compare_structure(pool: &SqlitePool) -> Result<()> {
    // Eine einzige Verbindung, die nie abläuft: mit ihr verschwände die DB.
    let reference = SqlitePoolOptions::new()
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect_with(
            SqliteConnectOptions::new()
                .in_memory(true)
                .foreign_keys(true),
        )
        .await
        .map_err(probe_failed)?;
    let result = async {
        sqlx::migrate!("./migrations")
            .run(&reference)
            .await
            .map_err(probe_failed)?;
        match structure_difference(&reference, pool).await {
            Ok(None) => Ok(()),
            Ok(Some(detail)) => Err(rejected(detail)),
            Err(e) => Err(rejected(format!("Struktur nicht lesbar: {e}"))),
        }
    }
    .await;
    reference.close().await;
    result
}

async fn structure_difference(want: &SqlitePool, got: &SqlitePool) -> sqlx::Result<Option<String>> {
    // Erst die Objekte: eine fremde Tabelle wird gar nicht weiter untersucht.
    let wanted = objects(want).await?;
    if let Some(detail) = difference(&wanted, &objects(got).await?) {
        return Ok(Some(detail));
    }
    for ((rank, _), table) in &wanted {
        if *rank != 0 {
            continue;
        }
        let detail = difference(
            &table_shape(want, table).await?,
            &table_shape(got, table).await?,
        );
        if detail.is_some() {
            return Ok(detail);
        }
    }
    Ok(None)
}

fn difference(want: &Shape, got: &Shape) -> Option<String> {
    if let Some((_, label)) = want.keys().find(|key| !got.contains_key(*key)) {
        return Some(format!("{label} fehlt"));
    }
    if let Some((_, label)) = got.keys().find(|key| !want.contains_key(*key)) {
        return Some(format!("{label} ist nicht vorgesehen"));
    }
    want.iter()
        .find(|(key, value)| got.get(*key) != Some(*value))
        .map(|((_, label), _)| format!("abweichend: {label}"))
}

/// Alle Tabellen, Indizes, Trigger und Views. Ausgenommen sind nur interne
/// Tabellen, automatische Indizes und `_sqlx_migrations` selbst -- nie ein
/// Trigger oder eine View.
async fn objects(pool: &SqlitePool) -> sqlx::Result<Shape> {
    let rows: Vec<(String, String, String, Option<String>)> =
        sqlx::query_as("SELECT type, name, tbl_name, sql FROM sqlite_master")
            .fetch_all(pool)
            .await?;
    let mut shape = Shape::new();
    for (kind, name, table, sql) in rows {
        let internal = match kind.as_str() {
            "table" => name == "_sqlx_migrations" || name.starts_with("sqlite_"),
            "index" => sql.is_none(),
            _ => false,
        };
        if internal {
            continue;
        }
        let text = sql.unwrap_or_default().replace("\r\n", "\n");
        let (rank, label, value) = match kind.as_str() {
            "table" => (0, format!("Tabelle „{name}“"), name),
            "trigger" => (1, format!("Trigger „{name}“"), format!("{table}\n{text}")),
            "view" => (2, format!("View „{name}“"), text),
            "index" => (3, format!("Index „{name}“"), table),
            _ => (4, format!("Objekt „{name}“"), text),
        };
        shape.insert((rank, label), value);
    }
    Ok(shape)
}

/// Spalten, Fremdschlüssel, Indizes, Tabellenart und die Klauseln, für die es
/// kein PRAGMA gibt. Die Reihenfolge der Spalten zählt nicht.
async fn table_shape(pool: &SqlitePool, table: &str) -> sqlx::Result<Shape> {
    let columns = lines(
        pool,
        "SELECT quote(name) || ' ' || upper(type) || ' notnull=' || [notnull] \
         || ' default=' || quote(dflt_value) || ' pk=' || pk || ' hidden=' || hidden \
         FROM pragma_table_xinfo(?)",
        table,
    )
    .await?;
    let foreign_keys = lines(
        pool,
        "SELECT seq || ' ' || quote([table]) || ' ' || quote([from]) || ' ' || quote([to]) \
         || ' ' || on_update || ' ' || on_delete || ' ' || [match] \
         FROM pragma_foreign_key_list(?)",
        table,
    )
    .await?;
    let flags = lines(
        pool,
        "SELECT type || ' wr=' || wr || ' strict=' || strict \
         FROM pragma_table_list WHERE schema = 'main' AND name = ?",
        table,
    )
    .await?;

    let index_list: Vec<(String, i64, String, i64)> =
        sqlx::query_as("SELECT name, [unique], origin, partial FROM pragma_index_list(?)")
            .bind(table)
            .fetch_all(pool)
            .await?;
    let mut indexes = Vec::new();
    for (name, unique, origin, partial) in index_list {
        let parts: Vec<String> = sqlx::query_scalar(
            "SELECT CASE WHEN name IS NULL THEN cid ELSE quote(name) END \
             || ' ' || [desc] || ' ' || coll || ' ' || [key] \
             FROM pragma_index_xinfo(?) ORDER BY seqno",
        )
        .bind(&name)
        .fetch_all(pool)
        .await?;
        let expressions: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM pragma_index_xinfo(?) WHERE cid = -2")
                .bind(&name)
                .fetch_one(pool)
                .await?;
        // Bedingung eines Teilindex und Ausdrücke stehen nur im Text.
        let text = if partial != 0 || expressions != 0 {
            lines(
                pool,
                "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = ?",
                &name,
            )
            .await?
        } else {
            String::new()
        };
        // Automatische Indizes sind nur durchnummeriert.
        let label = if origin == "c" { name.as_str() } else { "" };
        indexes.push(format!(
            "{label} unique={unique} origin={origin} partial={partial} {} {text}",
            parts.join(",")
        ));
    }
    indexes.sort();

    let create = lines(
        pool,
        "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?",
        table,
    )
    .await?;

    Ok([
        ("Spalten", columns),
        ("Fremdschlüssel", foreign_keys),
        ("Indizes", indexes.join("\n")),
        ("Eigenschaften", flags),
        (
            "Prüfbedingungen und Klauseln",
            hidden_clauses(&create).join("\n"),
        ),
    ]
    .into_iter()
    .enumerate()
    .map(|(rank, (part, value))| ((rank as u8, format!("{part} der Tabelle „{table}“")), value))
    .collect())
}

/// Die Ergebniszeilen einer einspaltigen Abfrage, sortiert und mit LF.
async fn lines(pool: &SqlitePool, query: &'static str, name: &str) -> sqlx::Result<String> {
    let mut rows: Vec<String> = sqlx::query_scalar(query).bind(name).fetch_all(pool).await?;
    rows.sort();
    Ok(rows.join("\n").replace("\r\n", "\n"))
}

/// Klauseln eines `CREATE TABLE`, die kein PRAGMA liefert (CHECK, berechnete
/// Spalten, COLLATE, ON CONFLICT, DEFERRABLE, AUTOINCREMENT), jeweils mit der
/// Spalte oder Tabellenbedingung, an der sie stehen. Verglichen werden Wörter,
/// nicht der rohe Text.
fn hidden_clauses(sql: &str) -> Vec<String> {
    let tokens = sql_tokens(sql);
    let next = |at: usize| tokens.get(at + 1).map(String::as_str).unwrap_or_default();
    let mut clauses = Vec::new();
    let mut depth = 0i32;
    let mut owner = "";
    for (at, token) in tokens.iter().enumerate() {
        let word = token.to_ascii_lowercase();
        match word.as_str() {
            "(" => depth += 1,
            ")" => depth -= 1,
            _ => {}
        }
        if depth == 1 && (word == "(" || word == ",") {
            owner = next(at);
        }
        let clause = match word.as_str() {
            "check" | "as" if next(at) == "(" => {
                Some(format!("{word} {}", group(&tokens[at + 1..])))
            }
            "collate" | "conflict" | "initially" => {
                Some(format!("{word} {}", next(at).to_ascii_lowercase()))
            }
            "autoincrement" => Some(word.clone()),
            "deferrable" => {
                let negated = at > 0 && tokens[at - 1].eq_ignore_ascii_case("not");
                Some(format!("{word} negated={negated}"))
            }
            _ => None,
        };
        if let Some(clause) = clause {
            clauses.push(format!("{owner}: {clause}"));
        }
    }
    clauses.sort();
    clauses
}

/// Die Klammer ab `tokens[0]` bis zur passenden schließenden.
fn group(tokens: &[String]) -> String {
    let mut depth = 0i32;
    let mut end = tokens.len();
    for (at, token) in tokens.iter().enumerate() {
        match token.as_str() {
            "(" => depth += 1,
            ")" => depth -= 1,
            _ => continue,
        }
        if depth == 0 {
            end = at + 1;
            break;
        }
    }
    tokens[..end].join(" ")
}

/// Zerlegt SQL in Wörter, Literale und Zeichen; Kommentare und Leerraum
/// (also auch CRLF oder LF) entfallen.
fn sql_tokens(sql: &str) -> Vec<String> {
    let chars: Vec<char> = sql.replace("\r\n", "\n").chars().collect();
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let start = i;
        i += 1;
        if c.is_whitespace() {
            continue;
        }
        if c == '-' && chars.get(i) == Some(&'-') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && chars.get(i) == Some(&'*') {
            i += 1;
            while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) {
                i += 1;
            }
            i += 2;
            continue;
        }
        if matches!(c, '\'' | '"' | '`' | '[') {
            let close = if c == '[' { ']' } else { c };
            while i < chars.len() && chars[i] != close {
                i += 1;
            }
            i = (i + 1).min(chars.len());
        } else if is_word(c) {
            while i < chars.len() && is_word(chars[i]) {
                i += 1;
            }
        }
        tokens.push(chars[start..i].iter().collect());
    }
    tokens
}

/// Testhelfer rund um Zeilenenden und Prüfsummen, auch für die Tests in `db.rs`.
#[cfg(test)]
pub(crate) mod line_ending_fixtures {
    use std::path::{Path, PathBuf};

    use sqlx::migrate::{Migration, Migrator};
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use sqlx::{AssertSqlSafe, SqlSafeStr, SqlitePool};

    pub(crate) fn migrator() -> Migrator {
        sqlx::migrate!("./migrations")
    }

    pub(crate) async fn open(path: &Path) -> SqlitePool {
        SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(path)
                    .create_if_missing(true)
                    .foreign_keys(false),
            )
            .await
            .expect("open temp db")
    }

    /// Die jeweils andere Zeilenenden-Fassung eines SQL-Texts. Je nach Checkout
    /// ist das eingebettete SQL CRLF oder LF, die Richtung steht also nie fest.
    pub(crate) fn other_line_endings(sql: &str) -> String {
        let lf = sql.replace("\r\n", "\n");
        if sql == lf {
            lf.replace('\n', "\r\n")
        } else {
            lf
        }
    }

    /// Dieselbe Migration, wie sie ein Build mit diesem Text eingebettet hätte.
    pub(crate) fn with_sql(migration: &Migration, sql: String) -> Migration {
        Migration::new(
            migration.version,
            migration.description.clone(),
            migration.migration_type,
            AssertSqlSafe(sql).into_sql_str(),
            migration.no_tx,
        )
    }

    /// Prüfsumme, die ein Build mit genau diesem Text gespeichert hätte.
    pub(crate) fn checksum_of(migration: &Migration, sql: String) -> Vec<u8> {
        with_sql(migration, sql).checksum.into_owned()
    }

    pub(crate) async fn set_checksum(path: &Path, version: i64, checksum: Vec<u8>) {
        let pool = open(path).await;
        let changed = sqlx::query("UPDATE _sqlx_migrations SET checksum = ? WHERE version = ?")
            .bind(checksum)
            .bind(version)
            .execute(&pool)
            .await
            .expect("set checksum")
            .rows_affected();
        assert_eq!(changed, 1, "Version {version} nicht angewendet");
        pool.close().await;
    }

    pub(crate) async fn stored_checksums(path: &Path) -> Vec<(i64, Vec<u8>)> {
        let pool = open(path).await;
        let rows =
            sqlx::query_as("SELECT version, checksum FROM _sqlx_migrations ORDER BY version")
                .fetch_all(&pool)
                .await
                .expect("checksums");
        pool.close().await;
        rows
    }

    /// Wie von einem Build mit anderen Zeilenenden angelegt: jede `step`-te
    /// angewendete Migration trägt die Prüfsumme der anderen Fassung.
    pub(crate) async fn flip_checksums(path: &Path, step: usize) {
        let applied = stored_checksums(path).await;
        let migrator = migrator();
        for (version, checksum) in applied.into_iter().step_by(step) {
            let migration = migrator
                .iter()
                .find(|m| m.version == version)
                .expect("bekannte Version");
            let flipped = checksum_of(migration, other_line_endings(migration.sql.as_str()));
            assert_ne!(flipped, checksum, "Version {version}: nichts vertauscht");
            set_checksum(path, version, flipped).await;
        }
    }

    /// Kopiert `origin` samt nicht leerem WAL nach `target`; die letzte Änderung
    /// steht nur im WAL.
    pub(crate) async fn copy_with_hot_wal(origin: &Path, target: &Path) {
        let writer = open(origin).await;
        for statement in [
            "PRAGMA journal_mode = WAL",
            "PRAGMA wal_autocheckpoint = 0",
            "UPDATE members SET name = 'Berta' WHERE id = 1",
        ] {
            sqlx::query(statement)
                .execute(&writer)
                .await
                .expect(statement);
        }
        std::fs::copy(origin, target).expect("copy db");
        std::fs::copy(sibling(origin, "-wal"), sibling(target, "-wal")).expect("copy wal");
        writer.close().await;
        assert!(
            std::fs::metadata(sibling(target, "-wal"))
                .expect("wal")
                .len()
                > 0
        );
    }

    pub(crate) fn sibling(path: &Path, suffix: &str) -> PathBuf {
        let mut name = path.as_os_str().to_os_string();
        name.push(suffix);
        name.into()
    }
}

#[cfg(test)]
mod tests {
    use super::line_ending_fixtures::*;
    use super::*;

    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        tauri::async_runtime::block_on(fut)
    }

    /// Temp-Ordner je Test, darin `daten` als Ordner für die Probe. Nie ein
    /// gemeinsamer Ordner: das Aufräumen der Reste träfe parallele Tests.
    struct Dir {
        root: PathBuf,
        probe_root: PathBuf,
    }

    impl Dir {
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir()
                .join(format!("bandcal_test_sec07_{tag}_{}", uuid::Uuid::new_v4()));
            let probe_root = root.join("daten");
            std::fs::create_dir_all(&probe_root).expect("create dir");
            Self { root, probe_root }
        }

        fn file(&self, name: &str) -> PathBuf {
            self.root.join(name)
        }

        fn leftovers(&self) -> usize {
            std::fs::read_dir(&self.probe_root)
                .expect("probe root")
                .count()
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn latest() -> i64 {
        migrator()
            .migrations
            .iter()
            .map(|m| m.version)
            .max()
            .expect("migrations")
    }

    /// Datenbank mit den ersten `count` Migrationen.
    async fn database_at(path: &Path, count: usize) {
        let pool = open(path).await;
        let mut older = migrator();
        older.migrations = older.migrations[..count].to_vec().into();
        older.run(&pool).await.expect("migrations");
        pool.close().await;
    }

    /// Voll migrierte Datenbank, danach die Änderungen.
    async fn database(path: &Path, changes: &[&'static str]) {
        database_at(path, migrator().migrations.len()).await;
        let pool = open(path).await;
        for change in changes {
            sqlx::query(*change)
                .execute(&pool)
                .await
                .unwrap_or_else(|e| panic!("{change}: {e}"));
        }
        pool.close().await;
    }

    /// Ändert den Schematext von `name` direkt. Die Ersetzung muss greifen,
    /// sonst wäre der Fall wirkungslos.
    async fn rewrite_schema(path: &Path, name: &str, from: &str, to: &str) {
        let pool = open(path).await;
        sqlx::query("PRAGMA writable_schema = ON")
            .execute(&pool)
            .await
            .expect("writable_schema");
        let changed = sqlx::query(
            "UPDATE sqlite_master SET sql = replace(sql, ?1, ?2) \
             WHERE name = ?3 AND instr(sql, ?1) > 0",
        )
        .bind(from)
        .bind(to)
        .bind(name)
        .execute(&pool)
        .await
        .expect("rewrite schema")
        .rows_affected();
        assert_eq!(changed, 1, "{name}: „{from}“ nicht gefunden");
        pool.close().await;
    }

    async fn rejection(dir: &Dir, source: &Path) -> String {
        check_in_place(source, &dir.probe_root, latest())
            .await
            .expect_err("muss abgelehnt werden")
            .to_string()
    }

    async fn accepted(dir: &Dir, source: &Path) {
        check_in_place(source, &dir.probe_root, latest())
            .await
            .expect("muss angenommen werden");
    }

    async fn max_version(path: &Path) -> i64 {
        let pool = open(path).await;
        let version = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
            .fetch_one(&pool)
            .await
            .expect("version");
        pool.close().await;
        version
    }

    async fn add_version(path: &Path, version: i64) {
        let pool = open(path).await;
        sqlx::query(
            "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
             VALUES (?, 'neuer', 1, x'00', 0)",
        )
        .bind(version)
        .execute(&pool)
        .await
        .expect("insert version");
        pool.close().await;
    }

    #[test]
    fn sec07_version_boundary() {
        block_on(async {
            let dir = Dir::new("version");
            let count = migrator().migrations.len();

            let older = dir.file("aelter.sqlite");
            database_at(&older, count - 1).await;
            let before = max_version(&older).await;
            assert!(before < latest());
            accepted(&dir, &older).await;
            assert_eq!(max_version(&older).await, before, "Quelle migriert");

            let same = dir.file("gleich.sqlite");
            database(&same, &[]).await;
            accepted(&dir, &same).await;

            add_version(&same, latest() + 1).await;
            let error = rejection(&dir, &same).await;
            assert!(error.contains("Inkompatibles Datenbank-Schema"), "{error}");

            // Als Gleitkommazahl wären diese beiden Werte gleich.
            let huge = dir.file("gross.sqlite");
            database(&huge, &[]).await;
            add_version(&huge, i64::MAX).await;
            let error = check_in_place(&huge, &dir.probe_root, i64::MAX - 1)
                .await
                .expect_err("eins über der Grenze")
                .to_string();
            assert!(error.contains("Inkompatibles Datenbank-Schema"), "{error}");
            assert_eq!(dir.leftovers(), 0);
        });
    }

    /// D-10: jeder frühere Stand (also auch v0.3 und v0.4) ist nach der
    /// Probemigration strukturgleich.
    #[test]
    fn sec07_every_older_version_is_accepted() {
        block_on(async {
            let dir = Dir::new("alle_staende");
            for count in 1..=migrator().migrations.len() {
                let path = dir.file(&format!("stand_{count}.sqlite"));
                database_at(&path, count).await;
                check_in_place(&path, &dir.probe_root, latest())
                    .await
                    .unwrap_or_else(|e| panic!("Stand mit {count} Migrationen: {e}"));
            }
        });
    }

    #[test]
    fn sec07_line_endings_in_schema_text_are_accepted() {
        block_on(async {
            let dir = Dir::new("zeilenenden");
            let path = dir.file("quelle.sqlite");
            database(&path, &["PRAGMA writable_schema = ON"]).await;
            let pool = open(&path).await;
            let with_cr: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM sqlite_master WHERE instr(sql, char(13)) > 0",
            )
            .fetch_one(&pool)
            .await
            .expect("count");
            // Je nach Checkout die jeweils andere Form herstellen.
            let change = if with_cr > 0 {
                "UPDATE sqlite_master SET sql = replace(sql, char(13), '')"
            } else {
                "UPDATE sqlite_master SET sql = replace(sql, char(10), char(13) || char(10))"
            };
            sqlx::query("PRAGMA writable_schema = ON")
                .execute(&pool)
                .await
                .expect("writable_schema");
            let changed = sqlx::query(change)
                .execute(&pool)
                .await
                .expect("change line endings")
                .rows_affected();
            assert!(changed > 0);
            pool.close().await;

            accepted(&dir, &path).await;
        });
    }

    #[test]
    fn sec07_structure_rejections() {
        // (Fall, Änderungen, erwartetes Detail)
        let statements: [(&str, &[&'static str], &str); 9] = [
            (
                "fehlende Spalte",
                &["ALTER TABLE members DROP COLUMN instrument"],
                "Spalten der Tabelle „members“",
            ),
            (
                "zusätzliche Tabelle",
                &["CREATE TABLE fremd (x TEXT)"],
                "Tabelle „fremd“ ist nicht vorgesehen",
            ),
            (
                "Trigger",
                &["CREATE TRIGGER fremd_trigger AFTER INSERT ON members BEGIN SELECT 1; END"],
                "Trigger „fremd_trigger“",
            ),
            (
                "Trigger auf der Migrationstabelle",
                &["CREATE TRIGGER sqlx_trigger AFTER DELETE ON _sqlx_migrations BEGIN SELECT 1; END"],
                "Trigger „sqlx_trigger“",
            ),
            (
                "View",
                &["CREATE VIEW fremd_view AS SELECT id FROM members"],
                "View „fremd_view“",
            ),
            (
                "fehlender Index",
                &["DROP INDEX idx_members_role"],
                "Index „idx_members_role“ fehlt",
            ),
            (
                "Index mit anderen Spalten",
                &[
                    "DROP INDEX idx_members_role",
                    "CREATE INDEX idx_members_role ON members(name)",
                ],
                "Indizes der Tabelle „members“",
            ),
            (
                "geänderter Teilindex",
                &[
                    "DROP INDEX idx_icloud_forwards_suppressed",
                    "CREATE INDEX idx_icloud_forwards_suppressed \
                     ON icloud_event_forwards(suppressed_at) WHERE suppressed_at IS NULL",
                ],
                "Indizes der Tabelle „icloud_event_forwards“",
            ),
            (
                "fehlende Tabelle",
                &["DROP TABLE blockers"],
                "Tabelle „blockers“ fehlt",
            ),
        ];
        // (Fall, Tabelle, alter Text, neuer Text, erwartetes Detail)
        let rewrites = [
            (
                "Fremdschlüssel ohne CASCADE",
                "event_members",
                "ON DELETE CASCADE",
                "",
                "Fremdschlüssel der Tabelle „event_members“",
            ),
            (
                "anderer Spaltentyp",
                "members",
                "instrument TEXT",
                "instrument BLOB",
                "Spalten der Tabelle „members“",
            ),
            (
                "entfernte Prüfbedingung",
                "settings",
                "CHECK (id = 1)",
                "",
                "Prüfbedingungen und Klauseln der Tabelle „settings“",
            ),
            (
                "andere Sortierung",
                "members",
                "name TEXT NOT NULL",
                "name TEXT NOT NULL COLLATE NOCASE",
                "Prüfbedingungen und Klauseln der Tabelle „members“",
            ),
            (
                "Konfliktregel",
                "members",
                "email TEXT NOT NULL UNIQUE",
                "email TEXT NOT NULL UNIQUE ON CONFLICT REPLACE",
                "Prüfbedingungen und Klauseln der Tabelle „members“",
            ),
        ];

        block_on(async {
            let dir = Dir::new("struktur");
            let assert_rejected = |case: &str, error: &str, detail: &str| {
                assert!(error.contains("passt nicht zu BandCal"), "{case}: {error}");
                assert!(error.contains(detail), "{case}: {error}");
                assert_eq!(dir.leftovers(), 0, "{case}: Probeordner liegt noch");
            };
            for (i, (case, changes, detail)) in statements.iter().enumerate() {
                let path = dir.file(&format!("s{i}.sqlite"));
                database(&path, changes).await;
                assert_rejected(case, &rejection(&dir, &path).await, detail);
            }
            for (i, (case, table, from, to, detail)) in rewrites.iter().enumerate() {
                let path = dir.file(&format!("r{i}.sqlite"));
                database(&path, &[]).await;
                rewrite_schema(&path, table, from, to).await;
                assert_rejected(case, &rejection(&dir, &path).await, detail);
            }
        });
    }

    #[test]
    fn sec07_missing_settings_row_is_rejected() {
        block_on(async {
            let dir = Dir::new("einstellungszeile");
            let path = dir.file("quelle.sqlite");
            database(&path, &["DELETE FROM settings"]).await;
            let error = rejection(&dir, &path).await;
            assert!(error.contains("Einstellungszeile fehlt"), "{error}");
            assert_eq!(dir.leftovers(), 0);
        });
    }

    #[test]
    fn sec07_blob_password_is_rejected_without_panic() {
        block_on(async {
            let dir = Dir::new("blob");
            for (i, change) in [
                "UPDATE settings SET smtp_password = x'deadbeef' WHERE id = 1",
                "UPDATE settings SET caldav_password = x'deadbeef' WHERE id = 1",
            ]
            .into_iter()
            .enumerate()
            {
                let path = dir.file(&format!("quelle{i}.sqlite"));
                database(&path, &[change]).await;
                let error = rejection(&dir, &path).await;
                assert!(error.contains("Zugangsdaten"), "{error}");
                assert_eq!(dir.leftovers(), 0);
            }
        });
    }

    #[test]
    fn sec07_corrupt_page_is_rejected() {
        use std::io::{Seek, SeekFrom, Write};

        block_on(async {
            let dir = Dir::new("defekt");
            let path = dir.file("quelle.sqlite");
            database(&path, &[]).await;
            accepted(&dir, &path).await;

            // Die Wurzelseite von `members` liest nur die Integritätsprüfung.
            let pool = open(&path).await;
            let page: i64 = sqlx::query_scalar(
                "SELECT rootpage FROM sqlite_master WHERE type = 'table' AND name = 'members'",
            )
            .fetch_one(&pool)
            .await
            .expect("rootpage");
            let size: i64 = sqlx::query_scalar("PRAGMA page_size")
                .fetch_one(&pool)
                .await
                .expect("page_size");
            pool.close().await;
            assert!(page > 1);
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .expect("open");
            file.seek(SeekFrom::Start(((page - 1) * size) as u64))
                .expect("seek");
            file.write_all(&vec![0xAB; size as usize]).expect("write");
            drop(file);

            let error = rejection(&dir, &path).await;
            assert!(error.contains("passt nicht zu BandCal"), "{error}");
            assert_eq!(dir.leftovers(), 0);
        });
    }

    /// `quick_check` meldet hier Befundzeilen statt eines Fehlers: eine Zeile,
    /// die ihre CHECK-Bedingung verletzt.
    #[test]
    fn sec07_quick_check_findings_are_rejected() {
        block_on(async {
            let dir = Dir::new("befundzeilen");
            let path = dir.file("quelle.sqlite");
            database(
                &path,
                &[
                    "PRAGMA ignore_check_constraints = ON",
                    "INSERT INTO settings (id) VALUES (2)",
                ],
            )
            .await;
            let error = rejection(&dir, &path).await;
            assert!(
                error.contains("Integritätsprüfung fehlgeschlagen"),
                "{error}"
            );
            assert_eq!(dir.leftovers(), 0);
        });
    }

    /// Fremdes Windows-Konto: DPAPI kann die Werte nicht lesen.
    #[test]
    fn sec07_foreign_account_credentials_are_accepted() {
        block_on(async {
            let dir = Dir::new("fremdes_konto");
            let part = dir.file("quelle.sqlite.part");
            database(
                &part,
                &[
                    "UPDATE settings SET smtp_password = 'enc:v1:ZnJlbWRlcyBLb250bw==', \
                   caldav_password = 'enc:v1:ZnJlbWRlcyBLb250bw==' WHERE id = 1",
                ],
            )
            .await;
            let before = std::fs::read(&part).expect("read part");

            check_staged_part(&part, &dir.probe_root, latest())
                .await
                .expect("fremde Zugangsdaten sind kein Fehler");

            assert!(
                std::fs::read(&part).expect("read part") == before,
                ".part verändert"
            );
            assert_eq!(dir.leftovers(), 0);
        });
    }

    /// Alle Dateien unter `root`, deren Bytes `needle` enthalten.
    fn files_containing(root: &Path, needle: &[u8]) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for entry in std::fs::read_dir(root).expect("read dir").flatten() {
            let path = entry.path();
            if path.is_dir() {
                found.extend(files_containing(&path, needle));
            } else if std::fs::read(&path)
                .expect("read")
                .windows(needle.len())
                .any(|window| window == needle)
            {
                found.push(path);
            }
        }
        found
    }

    #[test]
    fn sec07_plaintext_password_stays_only_in_part() {
        block_on(async {
            let dir = Dir::new("klartext");
            let part = dir.file("quelle.sqlite.part");
            database(
                &part,
                &["UPDATE settings SET smtp_password = 'sec07-klartext-geheim' WHERE id = 1"],
            )
            .await;

            check_staged_part(&part, &dir.probe_root, latest())
                .await
                .expect("Klartext ist kein Fehler");

            assert_eq!(
                files_containing(&dir.root, b"sec07-klartext-geheim"),
                vec![part.clone()]
            );
            assert_eq!(dir.leftovers(), 0);
        });
    }

    #[test]
    fn sec07_adopt_leaves_target_untouched() {
        block_on(async {
            let dir = Dir::new("adopt_wal");
            // Stand mit heißem WAL erzeugen und ohne offene Verbindung ablegen,
            // damit ein schreibendes Öffnen ihn sichtbar checkpointen würde.
            let origin = dir.file("ursprung.sqlite");
            database(&origin, &[]).await;
            let writer = open(&origin).await;
            for statement in [
                "PRAGMA journal_mode = WAL",
                "PRAGMA wal_autocheckpoint = 0",
                "DROP TABLE blockers",
            ] {
                sqlx::query(statement)
                    .execute(&writer)
                    .await
                    .expect(statement);
            }
            let target = dir.file("bandcal.sqlite");
            let wal = dir.file("bandcal.sqlite-wal");
            std::fs::copy(&origin, &target).expect("copy db");
            std::fs::copy(dir.file("ursprung.sqlite-wal"), &wal).expect("copy wal");
            writer.close().await;

            // Ohne das WAL ist die Datei noch vollständig.
            let main_only = dir.file("ohne_wal.sqlite");
            std::fs::copy(&target, &main_only).expect("copy main");
            accepted(&dir, &main_only).await;

            let db_before = std::fs::read(&target).expect("read db");
            let wal_before = std::fs::read(&wal).expect("read wal");
            assert!(!wal_before.is_empty());

            let error = rejection(&dir, &target).await;

            assert!(error.contains("Tabelle „blockers“ fehlt"), "{error}");
            assert!(
                std::fs::read(&target).expect("read db") == db_before,
                "Datenbankdatei verändert"
            );
            assert!(
                std::fs::read(&wal).expect("read wal") == wal_before,
                "-wal verändert"
            );
            assert_eq!(dir.leftovers(), 0);
        });
    }

    fn journal_of(path: &Path) -> PathBuf {
        let mut name = path.as_os_str().to_os_string();
        name.push("-journal");
        name.into()
    }

    /// Anzahl der Mitglieder, deren Name so beginnt.
    async fn members_named(path: &Path, prefix: &str) -> sqlx::Result<i64> {
        let pool = open(path).await;
        let count = sqlx::query_scalar("SELECT COUNT(*) FROM members WHERE name LIKE ? || '%'")
            .bind(prefix)
            .fetch_one(&pool)
            .await;
        pool.close().await;
        count
    }

    /// Kopiert Datenbank und Journal gemeinsam; was beim Öffnen der Kopie
    /// passiert, zeigt, was SQLite mit dem Paar machen würde.
    fn copy_pair(dir: &Dir, database: &Path) -> PathBuf {
        let copy = dir.file(&format!("paar_{}.sqlite", uuid::Uuid::new_v4()));
        std::fs::copy(database, &copy).expect("copy db");
        std::fs::copy(journal_of(database), journal_of(&copy)).expect("copy journal");
        copy
    }

    /// Legt unter `target` eine Datenbank mit heißem Journal ab, wie ein Absturz
    /// im DELETE-Modus sie hinterlässt: die Hauptdatei trägt schon Teile von
    /// „neu“, bestätigt ist nur „alt“.
    async fn unclean_database(dir: &Dir, target: &Path) {
        let origin = dir.file(&format!("ursprung_{}.sqlite", uuid::Uuid::new_v4()));
        database(
            &origin,
            &[
                "WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM c WHERE i < 500) \
               INSERT INTO members (name, email) \
               SELECT printf('alt%0300d', i), 'm' || i || '@example.com' FROM c",
            ],
        )
        .await;
        let committed = std::fs::read(&origin).expect("read origin");

        let pool = open(&origin).await;
        let mut writer = pool.acquire().await.expect("connection");
        // Gleich lange Werte: auch halb geschrieben bleibt die Struktur gültig.
        for statement in [
            "PRAGMA journal_mode = DELETE",
            "PRAGMA cache_size = 1",
            "BEGIN",
            "UPDATE members SET name = 'neu' || substr(name, 4)",
        ] {
            sqlx::query(statement)
                .execute(&mut *writer)
                .await
                .expect(statement);
        }
        std::fs::copy(&origin, target).expect("copy db");
        std::fs::copy(journal_of(&origin), journal_of(target)).expect("copy journal");
        sqlx::query("ROLLBACK")
            .execute(&mut *writer)
            .await
            .expect("rollback");
        drop(writer);
        pool.close().await;

        assert!(
            std::fs::read(target).expect("read target") != committed,
            "Hauptdatei noch unberührt"
        );
        let journal = std::fs::read(journal_of(target)).expect("read journal");
        assert_ne!(journal.first(), Some(&0), "Journal ist nicht heiß");

        // Ohne Journal sieht man „neu“, mit Journal stellt SQLite „alt“ her.
        let main_only = dir.file(&format!("allein_{}.sqlite", uuid::Uuid::new_v4()));
        std::fs::copy(target, &main_only).expect("copy main");
        assert!(members_named(&main_only, "neu").await.expect("count") > 0);
        let pair = copy_pair(dir, target);
        assert_eq!(members_named(&pair, "neu").await.expect("count"), 0);
        assert_eq!(members_named(&pair, "alt").await.expect("count"), 500);
    }

    /// Bytes von Datenbank und Journal.
    fn pair_bytes(database: &Path) -> (Vec<u8>, Vec<u8>) {
        (
            std::fs::read(database).expect("read db"),
            std::fs::read(journal_of(database)).expect("read journal"),
        )
    }

    fn assert_unclean_message(error: &str) {
        assert!(error.contains("nicht sauber geschlossen"), "{error}");
        assert!(error.contains("Es wurde nichts verändert"), "{error}");
    }

    #[test]
    fn sec07_hot_journal_blocks_adopt() {
        block_on(async {
            let dir = Dir::new("journal_adopt");
            let target = dir.file("bandcal.sqlite");
            unclean_database(&dir, &target).await;
            let before = pair_bytes(&target);

            let error = rejection(&dir, &target).await;

            assert_unclean_message(&error);
            assert!(
                pair_bytes(&target) == before,
                "Quelle oder Journal verändert"
            );
            assert_eq!(dir.leftovers(), 0);
        });
    }

    #[test]
    fn sec07_hot_journal_blocks_import_and_restore() {
        block_on(async {
            let dir = Dir::new("journal_import");
            let source = dir.file("quelle.sqlite");
            unclean_database(&dir, &source).await;
            let before = pair_bytes(&source);

            let error = crate::commands::settings::stage_and_check_import(
                &source,
                &dir.file("bandcal.sqlite"),
                &dir.probe_root,
                latest(),
            )
            .await
            .expect_err("Quelle mit heißem Journal")
            .to_string();

            assert_unclean_message(&error);
            assert!(
                pair_bytes(&source) == before,
                "Quelle oder Journal verändert"
            );
            assert!(!dir.file("bandcal.sqlite.part").exists());
            assert_eq!(dir.leftovers(), 0);
        });
    }

    /// Ein leeres Journal (TRUNCATE) oder eines mit genulltem Kopf (PERSIST)
    /// ist nicht heiß.
    #[test]
    fn sec07_cold_journal_is_accepted() {
        block_on(async {
            let dir = Dir::new("journal_kalt");
            let empty = dir.file("leer.sqlite");
            database(&empty, &[]).await;
            std::fs::write(journal_of(&empty), b"").expect("empty journal");

            let persisted = dir.file("persist.sqlite");
            database(&persisted, &[]).await;
            let pool = open(&persisted).await;
            for statement in [
                "PRAGMA journal_mode = PERSIST",
                "INSERT INTO members (name, email) VALUES ('x', 'x@example.com')",
            ] {
                sqlx::query(statement)
                    .execute(&pool)
                    .await
                    .expect(statement);
            }
            pool.close().await;
            let journal = std::fs::read(journal_of(&persisted)).expect("persisted journal");
            assert_eq!(journal.first(), Some(&0), "Kopf ist nicht genullt");

            for (i, source) in [&empty, &persisted].into_iter().enumerate() {
                accepted(&dir, source).await;
                crate::commands::settings::stage_and_check_import(
                    source,
                    &dir.file(&format!("ziel{i}.sqlite")),
                    &dir.probe_root,
                    latest(),
                )
                .await
                .expect("kaltes Journal wird angenommen");
            }
        });
    }

    /// Die Sicherung vor dem Überschreiben kopiert ohne Journal. Sie wäre
    /// unbrauchbar, und das Journal verschwindet mit dem Austausch.
    #[test]
    fn sec07_unclean_overwrite_target_is_not_backed_up() {
        block_on(async {
            let dir = Dir::new("journal_overwrite");
            let target = dir.file("bandcal.sqlite");
            unclean_database(&dir, &target).await;
            let before = pair_bytes(&target);
            let files = std::fs::read_dir(&dir.root).expect("dir").count();

            let error = crate::commands::settings::backup_overwrite_target(&target)
                .await
                .expect_err("Ziel mit heißem Journal")
                .to_string();

            assert_unclean_message(&error);
            assert_eq!(std::fs::read_dir(&dir.root).expect("dir").count(), files);
            assert!(pair_bytes(&target) == before, "Ziel oder Journal verändert");
        });
    }

    #[test]
    fn sec07_unclean_default_database_is_not_backed_up() {
        block_on(async {
            let dir = Dir::new("journal_reset");
            let default_db = dir.probe_root.join("bandcal.sqlite");
            unclean_database(&dir, &default_db).await;
            let before = pair_bytes(&default_db);

            let error = crate::commands::settings::backup_existing_default_db(&dir.probe_root)
                .await
                .expect_err("Standard-Datenbank mit heißem Journal")
                .to_string();

            assert_unclean_message(&error);
            assert_eq!(dir.leftovers(), 2, "nur Datenbank und Journal");
            assert!(pair_bytes(&default_db) == before);
        });
    }

    /// Ein liegengebliebenes Journal würde auf die neu kopierte Datei wirken.
    #[test]
    fn sec07_replaced_database_loses_stale_journal() {
        block_on(async {
            let dir = Dir::new("journal_fremd");
            let target = dir.file("bandcal.sqlite");
            unclean_database(&dir, &target).await;
            let part = dir.file("bandcal.sqlite.part");
            // Gleich viele Seiten wie das alte Ziel, sonst träfe das Journal keine.
            database(
                &part,
                &["WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM c WHERE i < 500) \
                   INSERT INTO members (name, email) \
                   SELECT printf('fri%0300d', i), 'f' || i || '@example.com' FROM c"],
            )
            .await;
            crate::commands::settings::promote_part_file(&part, &target).expect("promote");

            // Negativkontrolle: mit dem alten Journal geht der neue Stand verloren.
            let damaged = members_named(&copy_pair(&dir, &target), "fri").await;
            assert!(
                !matches!(damaged, Ok(500)),
                "Journal wirkt nicht: {damaged:?}"
            );

            crate::commands::settings::remove_wal_shm_siblings(&target);

            assert!(!journal_of(&target).exists(), "-journal liegt noch");
            assert_eq!(members_named(&target, "fri").await.expect("count"), 500);
            assert_eq!(members_named(&target, "").await.expect("count"), 500);
        });
    }

    #[test]
    fn sec07_symlink_source_is_rejected() {
        use std::io::Write;

        block_on(async {
            let dir = Dir::new("symlink");
            let real = dir.file("echt.sqlite");
            database(&real, &[]).await;
            let link = dir.file("link.sqlite");
            #[cfg(windows)]
            let created = std::os::windows::fs::symlink_file(&real, &link);
            #[cfg(unix)]
            let created = std::os::unix::fs::symlink(&real, &link);
            if let Err(e) = created {
                // Direkt auf stderr, `eprintln!` würde vom Testlauf verschluckt.
                let _ = writeln!(
                    std::io::stderr(),
                    "ÜBERSPRUNGEN sec07_symlink_source_is_rejected: {e}"
                );
                return;
            }

            let adopt = rejection(&dir, &link).await;
            assert!(adopt.contains("Symbolische Links"), "{adopt}");
            let db_path = dir.file("bandcal.sqlite");
            let import = crate::commands::settings::stage_and_check_import(
                &link,
                &db_path,
                &dir.probe_root,
                latest(),
            )
            .await
            .expect_err("Verknüpfung als Import-Quelle")
            .to_string();
            assert!(import.contains("Symbolische Links"), "{import}");
            assert!(!dir.file("bandcal.sqlite.part").exists());
        });
    }

    #[test]
    fn sec07_readonly_source_yields_writable_part() {
        block_on(async {
            let dir = Dir::new("schreibschutz");
            let source = dir.file("quelle.sqlite");
            database(&source, &[]).await;
            let mut permissions = std::fs::metadata(&source).expect("meta").permissions();
            permissions.set_readonly(true);
            std::fs::set_permissions(&source, permissions).expect("set readonly");

            let part = crate::commands::settings::stage_and_check_import(
                &source,
                &dir.file("bandcal.sqlite"),
                &dir.probe_root,
                latest(),
            )
            .await
            .expect("schreibgeschützte Quelle wird angenommen");

            assert!(!std::fs::metadata(&part)
                .expect("meta")
                .permissions()
                .readonly());
            assert!(std::fs::metadata(&source)
                .expect("meta")
                .permissions()
                .readonly());
            assert_eq!(dir.leftovers(), 0);
            make_writable(&source).expect("cleanup");
        });
    }

    #[test]
    fn sec07_leftover_probe_dirs_are_removed() {
        block_on(async {
            let dir = Dir::new("reste");
            let source = dir.file("quelle.sqlite");
            database(&source, &[]).await;
            let stale = dir
                .probe_root
                .join(format!("{PROBE_PREFIX}{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&stale).expect("stale dir");
            std::fs::write(stale.join("bandcal.sqlite"), b"alt").expect("stale file");
            let foreign_dir = dir.probe_root.join("import-probe-meine-notizen");
            std::fs::create_dir(&foreign_dir).expect("foreign dir");
            let foreign_file = dir
                .probe_root
                .join(format!("{PROBE_PREFIX}{}", uuid::Uuid::new_v4()));
            std::fs::write(&foreign_file, b"Datei, kein Ordner").expect("foreign file");

            accepted(&dir, &source).await;

            assert!(!stale.exists(), "Rest muss weg sein");
            assert!(foreign_dir.exists(), "fremder Ordner bleibt");
            assert!(foreign_file.exists(), "Datei bleibt");
            assert_eq!(dir.leftovers(), 2);
        });
    }

    fn embedded_checksums() -> Vec<(i64, Vec<u8>)> {
        migrator()
            .iter()
            .map(|m| (m.version, m.checksum.to_vec()))
            .collect()
    }

    /// Journal-Modus der App. Sauber geschlossen liegt keine `-wal` daneben, der
    /// Dateikopf steht aber auf WAL.
    async fn use_wal(path: &Path) {
        let pool = open(path).await;
        sqlx::query("PRAGMA journal_mode = WAL")
            .execute(&pool)
            .await
            .expect("wal");
        pool.close().await;
    }

    async fn stage(dir: &Dir, source: &Path, target: &Path) -> Result<PathBuf> {
        crate::commands::settings::stage_and_check_import(source, target, &dir.probe_root, latest())
            .await
    }

    /// D-11: nur die Zeilenenden weichen ab. Die `.part` wird angeglichen und
    /// startet, die Quelle bleibt wie sie ist.
    #[test]
    fn sec07_line_ending_checksums_are_normalized() {
        block_on(async {
            // Alle Zeilen und nur jede zweite (gemischt, wie ein Build aus
            // einem Arbeitsbaum mit beiden Formen).
            for step in [1, 2] {
                let dir = Dir::new("pruefsummen");
                let source = dir.file("quelle.sqlite");
                database(&source, &[]).await;
                flip_checksums(&source, step).await;
                use_wal(&source).await;
                let before = std::fs::read(&source).expect("read source");

                let part = stage(&dir, &source, &dir.file("bandcal.sqlite"))
                    .await
                    .unwrap_or_else(|e| panic!("jede {step}. Zeile: {e}"));

                assert!(
                    std::fs::read(&source).expect("read source") == before,
                    "Quelle verändert"
                );
                assert_eq!(stored_checksums(&part).await, embedded_checksums());
                let (pool, _) = crate::db::open_and_migrate(&part, false)
                    .await
                    .unwrap_or_else(|e| panic!("Start: {e:?}"));
                pool.close().await;
                assert_eq!(dir.leftovers(), 0);
            }
        });
    }

    /// Führt Schema-Objekte aus `sqlite_master` auf, die beim Schreiben oder
    /// Lesen fremdes SQL ausführen.
    async fn triggers_and_views(pool: &SqlitePool) -> Vec<String> {
        sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type IN ('trigger', 'view')")
            .fetch_all(pool)
            .await
            .expect("sqlite_master")
    }

    /// IN-B1: Voraussetzung dafür, jeden Trigger und jede View abzulehnen. Nach
    /// jeder Migration geprüft, denn ältere Sicherungen stehen auf einem
    /// Zwischenstand.
    #[test]
    fn sec07_migrations_create_no_triggers_or_views() {
        block_on(async {
            let dir = Dir::new("ohne_trigger");
            for count in 1..=migrator().migrations.len() {
                let path = dir.file(&format!("stand{count}.sqlite"));
                database_at(&path, count).await;
                let pool = open(&path).await;
                assert!(
                    triggers_and_views(&pool).await.is_empty(),
                    "nach Migration {count}"
                );
                pool.close().await;
            }
        });
    }

    async fn traces(path: &Path) -> i64 {
        let pool = open(path).await;
        let rows = sqlx::query_scalar("SELECT COUNT(*) FROM spur")
            .fetch_one(&pool)
            .await
            .expect("spur");
        pool.close().await;
        rows
    }

    async fn execute(path: &Path, statement: &'static str) {
        let pool = open(path).await;
        sqlx::query(statement)
            .execute(&pool)
            .await
            .unwrap_or_else(|e| panic!("{statement}: {e}"));
        pool.close().await;
    }

    /// IN-B1: Import und Wiederherstellen. Die Prüfsummen weichen wegen der
    /// Zeilenenden ab, ohne Ablehnung würde also in die `.part` geschrieben.
    #[test]
    fn sec07_trigger_on_migration_table_never_runs() {
        block_on(async {
            let dir = Dir::new("trigger_migrationen");
            let part = dir.file("quelle.sqlite.part");
            database(&part, &["CREATE TABLE spur (x INTEGER)"]).await;
            flip_checksums(&part, 1).await;
            // Zuletzt angelegt, damit die Vorbereitung selbst keine Spur legt.
            execute(
                &part,
                "CREATE TRIGGER sqlx_spur AFTER UPDATE ON _sqlx_migrations \
                 BEGIN INSERT INTO spur VALUES (1); END",
            )
            .await;
            assert_eq!(traces(&part).await, 0);
            let before = std::fs::read(&part).expect("read part");

            let error = check_staged_part(&part, &dir.probe_root, latest())
                .await
                .expect_err("muss abgelehnt werden")
                .to_string();

            assert_eq!(traces(&part).await, 0, "Trigger ist gelaufen");
            assert!(
                std::fs::read(&part).expect("read part") == before,
                ".part verändert"
            );
            assert!(
                error.contains("Trigger „sqlx_spur“ ist nicht vorgesehen"),
                "{error}"
            );
            assert_eq!(dir.leftovers(), 0);
        });
    }

    /// IN-B1: der Trigger auf `settings` darf auch in der Prüfkopie nicht
    /// laufen. Die Verschlüsselung des Klartext-Passworts löste ihn aus.
    #[test]
    fn sec07_trigger_on_settings_never_runs() {
        const PASSWORD: &str = "UPDATE settings SET smtp_password = 'geheim' WHERE id = 1";
        block_on(async {
            let dir = Dir::new("trigger_einstellungen");
            let path = dir.file("quelle.sqlite");
            database(
                &path,
                &[
                    "CREATE TABLE spur (x INTEGER)",
                    PASSWORD,
                    "CREATE TRIGGER settings_spur AFTER UPDATE ON settings \
                     BEGIN INSERT INTO spur VALUES (1); END",
                ],
            )
            .await;
            assert_eq!(traces(&path).await, 0);

            // Am offenen Pool, weil die Prüfkopie danach verschwunden ist.
            let pool = open(&path).await;
            let result = check_pool(&pool, latest()).await;
            pool.close().await;

            assert_eq!(traces(&path).await, 0, "Trigger ist gelaufen");
            let error = result.expect_err("muss abgelehnt werden").to_string();
            assert!(
                error.contains("Trigger „settings_spur“ ist nicht vorgesehen"),
                "{error}"
            );

            // Die Wege von „Übernehmen“ und vom Import: liefe der Trigger,
            // stünde sein Fehlertext in der Meldung.
            let loud = dir.file("laut.sqlite");
            database(
                &loud,
                &[
                    PASSWORD,
                    "CREATE TRIGGER laut AFTER UPDATE ON settings \
                     BEGIN SELECT RAISE(ABORT, 'trigger-ist-gelaufen'); END",
                ],
            )
            .await;
            let adopt = rejection(&dir, &loud).await;
            let import = stage(&dir, &loud, &dir.file("bandcal.sqlite"))
                .await
                .expect_err("muss abgelehnt werden")
                .to_string();
            for error in [adopt, import] {
                assert!(!error.contains("trigger-ist-gelaufen"), "{error}");
                assert!(
                    error.contains("Trigger „laut“ ist nicht vorgesehen"),
                    "{error}"
                );
            }
            assert_eq!(dir.leftovers(), 0);
        });
    }

    /// IN-B1: eine View wird ebenfalls vor jedem Schreibzugriff abgelehnt.
    #[test]
    fn sec07_view_is_rejected_before_any_write() {
        block_on(async {
            let dir = Dir::new("view_frueh");
            let part = dir.file("quelle.sqlite.part");
            database(&part, &["CREATE VIEW fremd_view AS SELECT id FROM members"]).await;
            flip_checksums(&part, 1).await;
            let before = std::fs::read(&part).expect("read part");

            let error = check_staged_part(&part, &dir.probe_root, latest())
                .await
                .expect_err("muss abgelehnt werden")
                .to_string();

            assert!(
                std::fs::read(&part).expect("read part") == before,
                ".part verändert"
            );
            assert!(
                error.contains("View „fremd_view“ ist nicht vorgesehen"),
                "{error}"
            );
        });
    }

    /// IN-B1: SQLite vergleicht `type` beim Lesen des Schemas ohne
    /// Groß-/Kleinschreibung, ein so eingetragener Trigger läuft. Eine ganz
    /// andere Art liest SQLite dagegen gar nicht erst.
    #[test]
    fn sec07_disguised_trigger_never_runs() {
        block_on(async {
            for disguise in [
                "UPDATE sqlite_master SET type = 'TRIGGER' WHERE name = 'getarnt'",
                "UPDATE sqlite_master SET type = 'Trigger' WHERE name = 'getarnt'",
                "UPDATE sqlite_master SET type = 'index' WHERE name = 'getarnt'",
                "UPDATE sqlite_master SET type = 'table' WHERE name = 'getarnt'",
            ] {
                let dir = Dir::new("getarnt");
                let part = dir.file("quelle.sqlite.part");
                database(&part, &["CREATE TABLE spur (x INTEGER)"]).await;
                flip_checksums(&part, 1).await;
                execute(
                    &part,
                    "CREATE TRIGGER getarnt AFTER UPDATE ON _sqlx_migrations \
                     BEGIN INSERT INTO spur VALUES (1); END",
                )
                .await;
                let pool = open(&part).await;
                sqlx::query("PRAGMA writable_schema = ON")
                    .execute(&pool)
                    .await
                    .expect("writable_schema");
                sqlx::query(disguise).execute(&pool).await.expect("tarnen");
                pool.close().await;
                let before = std::fs::read(&part).expect("read part");

                check_staged_part(&part, &dir.probe_root, latest())
                    .await
                    .expect_err("muss abgelehnt werden");

                assert!(
                    std::fs::read(&part).expect("read part") == before,
                    "{disguise}: .part verändert"
                );
            }
        });
    }

    /// D-09/T-11-42: alles außer einer reinen LF- oder CRLF-Fassung desselben
    /// Texts wird abgelehnt, auch neben Zeilen, die angeglichen werden dürften.
    #[test]
    fn sec07_foreign_checksum_is_rejected() {
        block_on(async {
            let migrator = migrator();
            let middle = &migrator.migrations[2];
            let last = migrator.migrations.last().expect("migrations");
            for migration in [middle, last] {
                let sql = migration.sql.as_str();
                let lf = sql.replace("\r\n", "\n");
                let cases = [
                    ("anderer Inhalt", format!("{sql}-- geändert")),
                    (
                        "anderer Inhalt, andere Zeilenenden",
                        format!("{}-- geändert", other_line_endings(sql)),
                    ),
                    ("gemischte Zeilenenden", lf.replacen('\n', "\r\n", 1)),
                ];
                for (case, text) in cases {
                    assert!(text != lf && text != lf.replace('\n', "\r\n"), "{case}");
                    let dir = Dir::new("fremde_pruefsumme");
                    let source = dir.file("quelle.sqlite");
                    database(&source, &[]).await;
                    flip_checksums(&source, 1).await;
                    set_checksum(&source, migration.version, checksum_of(migration, text)).await;
                    let before = std::fs::read(&source).expect("read source");

                    let error = stage(&dir, &source, &dir.file("bandcal.sqlite"))
                        .await
                        .expect_err(case)
                        .to_string();

                    let expected =
                        format!("Prüfsumme der Migration {} weicht ab", migration.version);
                    assert!(error.contains(&expected), "{case}: {error}");
                    assert!(!dir.file("bandcal.sqlite.part").exists(), "{case}");
                    assert!(std::fs::read(&source).expect("read source") == before);
                    assert_eq!(dir.leftovers(), 0);
                }
            }
        });
    }

    /// Letzte Migration der Releases v0.3 und v0.4.
    const RELEASES: [(&str, i64); 2] = [("v0.3", 20260506000016), ("v0.4", 20261126130000)];

    /// Datenbank im Stand eines Releases, mit je einem Mitglied, Termin und Blocker.
    async fn release_database(path: &Path, version: i64) {
        let pool = open(path).await;
        let mut older = migrator();
        older.migrations = older
            .iter()
            .filter(|m| m.version <= version)
            .cloned()
            .collect::<Vec<_>>()
            .into();
        assert_eq!(older.migrations.last().map(|m| m.version), Some(version));
        older.run(&pool).await.expect("migrations");
        for statement in [
            "INSERT INTO members (id, name, email) VALUES (1, 'Anna', 'anna@example.com')",
            "INSERT INTO events (uid, title, start_at, end_at) \
             VALUES ('uid-1', 'Konzert', '2026-05-01T18:00:00Z', '2026-05-01T20:00:00Z')",
            "INSERT INTO blockers (member_id, start_at, end_at, title) \
             VALUES (1, '2026-05-02T10:00:00Z', '2026-05-02T12:00:00Z', 'Urlaub')",
        ] {
            sqlx::query(statement)
                .execute(&pool)
                .await
                .expect(statement);
        }
        pool.close().await;
    }

    fn file_names(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(folder)
            .expect("read dir")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }

    /// D-10: alte Sicherungen bleiben importierbar, gleich mit welchen
    /// Zeilenenden ihr Build die Prüfsummen gespeichert hat.
    #[test]
    fn sec07_v03_and_v04_backups_are_accepted() {
        block_on(async {
            for (release, version) in RELEASES {
                for case in ["eigene", "vertauscht", "vertauscht mit WAL"] {
                    let label = format!("{release}, {case}");
                    let dir = Dir::new("releases");
                    let origin = dir.file("ursprung.sqlite");
                    release_database(&origin, version).await;
                    if case != "eigene" {
                        flip_checksums(&origin, 1).await;
                    }
                    let mut source = origin.clone();
                    let mut name = "Anna";
                    if case == "vertauscht mit WAL" {
                        source = dir.file("quelle.sqlite");
                        copy_with_hot_wal(&origin, &source).await;
                        name = "Berta";
                    } else {
                        use_wal(&source).await;
                    }
                    let before = std::fs::read(&source).expect("read source");

                    let part = stage(&dir, &source, &dir.file("bandcal.sqlite"))
                        .await
                        .unwrap_or_else(|e| panic!("{label}: {e}"));

                    assert!(
                        std::fs::read(&source).expect("read source") == before,
                        "{label}: Quelle verändert"
                    );
                    let (pool, _) = crate::db::open_and_migrate(&part, false)
                        .await
                        .unwrap_or_else(|e| panic!("{label}: Start: {e:?}"));
                    let (reached, rows): (i64, String) = sqlx::query_as(
                        "SELECT (SELECT MAX(version) FROM _sqlx_migrations), \
                         (SELECT group_concat(name) FROM members) || '|' || \
                         (SELECT group_concat(title) FROM events) || '|' || \
                         (SELECT group_concat(title) FROM blockers)",
                    )
                    .fetch_one(&pool)
                    .await
                    .expect("rows");
                    pool.close().await;
                    assert_eq!(reached, latest(), "{label}");
                    assert_eq!(rows, format!("{name}|Konzert|Urlaub"), "{label}");
                    assert_eq!(dir.leftovers(), 0, "{label}");
                }
            }
        });
    }

    /// D-06: „Übernehmen“ nimmt andere Zeilenenden an und ändert die Datei
    /// dabei nicht; der Start danach kommt damit zurecht.
    #[test]
    fn sec07_adopt_accepts_other_line_endings() {
        block_on(async {
            for case in ["alle", "jede zweite", "mit WAL"] {
                let dir = Dir::new("adopt_zeilenenden");
                let folder = dir.file("geteilt");
                std::fs::create_dir(&folder).expect("create dir");
                let target = folder.join("bandcal.sqlite");
                let origin = dir.file("ursprung.sqlite");
                release_database(&origin, RELEASES[1].1).await;
                flip_checksums(&origin, if case == "jede zweite" { 2 } else { 1 }).await;
                if case == "mit WAL" {
                    copy_with_hot_wal(&origin, &target).await;
                } else {
                    use_wal(&origin).await;
                    std::fs::copy(&origin, &target).expect("copy db");
                }
                let names = file_names(&folder);
                let contents = |names: &[String]| -> Vec<Vec<u8>> {
                    names
                        .iter()
                        .map(|name| std::fs::read(folder.join(name)).expect("read"))
                        .collect()
                };
                let before = contents(&names);

                check_in_place(&target, &dir.probe_root, latest())
                    .await
                    .unwrap_or_else(|e| panic!("{case}: {e}"));

                assert!(contents(&names) == before, "{case}: Datei verändert");
                let added: Vec<String> = file_names(&folder)
                    .into_iter()
                    .filter(|name| !names.contains(name) && name != "bandcal.sqlite-shm")
                    .collect();
                assert!(added.is_empty(), "{case}: neue Dateien {added:?}");
                assert_eq!(dir.leftovers(), 0);

                // Dieselbe Datei öffnet danach der Start.
                let (pool, _) = crate::db::open_and_migrate(&target, false)
                    .await
                    .unwrap_or_else(|e| panic!("{case}: Start: {e:?}"));
                let member: String = sqlx::query_scalar("SELECT name FROM members WHERE id = 1")
                    .fetch_one(&pool)
                    .await
                    .expect("member");
                pool.close().await;
                let expected = if case == "mit WAL" { "Berta" } else { "Anna" };
                assert_eq!(member, expected, "{case}");
            }
        });
    }

    /// Eine wirklich andere Migration bekommt auch beim Übernehmen die normale
    /// Ablehnung und keinen Verweis auf die Wiederherstellung.
    #[test]
    fn sec07_adopt_rejects_foreign_checksum_as_foreign() {
        block_on(async {
            let dir = Dir::new("adopt_fremd");
            let path = dir.file("quelle.sqlite");
            database(&path, &[]).await;
            flip_checksums(&path, 1).await;
            let migrator = migrator();
            let last = migrator.migrations.last().expect("migrations");
            let changed = checksum_of(last, format!("{}-- geändert", last.sql.as_str()));
            set_checksum(&path, last.version, changed).await;

            let error = rejection(&dir, &path).await;

            assert!(error.contains("Prüfsumme der Migration"), "{error}");
            assert!(!error.contains("Programmfassung"), "{error}");
        });
    }

    /// Neben der angeglichenen `.part` bleibt nichts liegen, und Nebendateien
    /// eines abgebrochenen Laufs wirken nicht auf sie.
    #[test]
    fn sec07_normalization_leaves_no_sidecars() {
        block_on(async {
            for stale in [false, true] {
                let dir = Dir::new("nebendateien");
                let folder = dir.file("ziel");
                std::fs::create_dir(&folder).expect("create dir");
                let part = folder.join("bandcal.sqlite.part");
                let source = dir.file("quelle.sqlite");
                // Gleich viele Seiten wie die Datenbank zum liegenden Journal,
                // sonst träfe es keine.
                database(
                    &source,
                    &["WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM c WHERE i < 500) \
                       INSERT INTO members (name, email) \
                       SELECT printf('fri%0300d', i), 'f' || i || '@example.com' FROM c"],
                )
                .await;
                flip_checksums(&source, 1).await;
                use_wal(&source).await;
                if stale {
                    let other = dir.file("anderes.sqlite");
                    unclean_database(&dir, &other).await;
                    std::fs::copy(journal_of(&other), journal_of(&part)).expect("stale journal");
                    std::fs::write(sibling(&part, "-wal"), b"Rest").expect("stale wal");
                    std::fs::write(sibling(&part, "-shm"), b"Rest").expect("stale shm");
                }

                stage(&dir, &source, &folder.join("bandcal.sqlite"))
                    .await
                    .unwrap_or_else(|e| panic!("Reste={stale}: {e}"));

                assert_eq!(
                    file_names(&folder),
                    ["bandcal.sqlite.part"],
                    "Reste={stale}"
                );
                assert_eq!(members_named(&part, "fri").await.expect("count"), 500);
                assert_eq!(members_named(&part, "").await.expect("count"), 500);
            }
        });
    }

    /// Sicherung vor v0.4 (`bandcal.pre-0.4.bak.sqlite`) oder vor einem
    /// Überschreiben (`bandcal.sqlite.bak-<Zeit>`), ohne ihre Nebendateien und
    /// nie die laufende `bandcal.sqlite`.
    fn is_old_backup(name: &str) -> bool {
        (name.starts_with("bandcal.sqlite.bak-") || name.ends_with(".bak.sqlite"))
            && !["-wal", "-shm", "-journal"]
                .iter()
                .any(|suffix| name.ends_with(suffix))
    }

    /// Reine Dateikopie samt `-wal` und `-journal`; das Original wird nicht mit
    /// SQLite geöffnet.
    fn copy_backup(original: &Path, copy: &Path) -> std::io::Result<()> {
        std::fs::copy(original, copy)?;
        for suffix in ["-wal", "-journal"] {
            let source = sibling(original, suffix);
            if source.exists() {
                std::fs::copy(source, sibling(copy, suffix))?;
            }
        }
        Ok(())
    }

    /// Nur die Art der Ablehnung: die Meldung selbst könnte Namen aus der Datei
    /// enthalten.
    fn rejection_kind(message: &str) -> &'static str {
        [
            ("nicht sauber geschlossen", "heißes Journal"),
            ("Integritätsprüfung", "Integrität"),
            ("Inkompatibles Datenbank-Schema", "Schema-Version"),
            ("Prüfsumme", "Prüfsumme"),
            ("Probemigration", "Probemigration"),
            ("Einstellungszeile", "Einstellungszeile"),
            ("Zugangsdaten", "Zugangsdaten"),
            ("keine lesbare Datenbank", "nicht lesbar"),
            ("Technisches Detail", "Struktur"),
        ]
        .iter()
        .find(|(needle, _)| message.contains(needle))
        .map_or("sonstiger Fehler", |(_, kind)| *kind)
    }

    /// Was der Start nach einem Import ohne die Importprüfung täte: migrieren
    /// (andere Zeilenenden nimmt er selbst hin), Zugangsdaten nachverschlüsseln.
    async fn starts(copy: &Path, second: &Path) -> bool {
        if crate::commands::settings::copy_db_file_with_wal(copy, second)
            .await
            .is_err()
        {
            return false;
        }
        let Ok((pool, _)) = crate::db::open_and_migrate(second, false).await else {
            return false;
        };
        let swept = crate::db::encrypt_plaintext_credentials(&pool).await;
        pool.close().await;
        swept.is_ok()
    }

    /// Ergebniszeile für eine Sicherung, ohne Pfad und ohne Inhalte.
    async fn probe_backup(original: &Path, work: &Path) -> std::result::Result<String, String> {
        let folder_failed = |_| "FEHLER: Temp-Ordner nicht angelegt".to_string();
        let target = work.join("ziel");
        let probe_root = work.join("probe");
        std::fs::create_dir_all(&target).map_err(folder_failed)?;
        std::fs::create_dir_all(&probe_root).map_err(folder_failed)?;
        let copy = work.join("quelle.sqlite");
        copy_backup(original, &copy).map_err(|_| "FEHLER: Kopie nicht möglich".to_string())?;

        let checked = crate::commands::settings::stage_and_check_import(
            &copy,
            &target.join("bandcal.sqlite"),
            &probe_root,
            latest(),
        )
        .await;
        let Err(error) = checked else {
            return Ok("OK".to_string());
        };
        let kind = rejection_kind(&error.to_string());
        // Zweite Wegwerfkopie vom Original: `copy` hat die Prüfung schon gesehen.
        let again = work.join("nochmal.sqlite");
        copy_backup(original, &again).map_err(|_| "FEHLER: Kopie nicht möglich".to_string())?;
        if starts(&again, &work.join("start.sqlite")).await {
            Err(format!("FEHLER: zu streng ({kind})"))
        } else {
            Ok(format!("ABGELEHNT (Start scheitert ebenfalls): {kind}"))
        }
    }

    /// Abnahme an echten alten Sicherungen dieses Rechners, nicht Teil der CI.
    /// Weitere Ordner über `BANDCAL_PROBE_DBS`.
    #[test]
    #[ignore = "liest alte Sicherungen aus dem App-Datenordner"]
    fn sec07_local_backups() {
        block_on(async {
            let mut folders: Vec<PathBuf> = dirs::data_dir()
                .map(|dir| dir.join("com.bandcal.app"))
                .into_iter()
                .collect();
            if let Some(extra) = std::env::var_os("BANDCAL_PROBE_DBS") {
                folders.extend(std::env::split_paths(&extra));
            }
            let mut backups: Vec<PathBuf> = folders
                .iter()
                .filter_map(|folder| std::fs::read_dir(folder).ok())
                .flat_map(|entries| entries.flatten())
                .filter(|entry| entry.file_name().to_str().is_some_and(is_old_backup))
                .map(|entry| entry.path())
                .filter(|path| path.is_file())
                .collect();
            backups.sort();
            backups.dedup();
            if backups.is_empty() {
                println!("SKIP: keine alten Sicherungen gefunden");
                return;
            }

            // Die Kopien enthalten echte Zugangsdaten.
            let dir = Dir::new("lokal");
            let mut failures = Vec::new();
            for (number, original) in (1..).zip(&backups) {
                let before = std::fs::read(original).ok();
                let result = probe_backup(original, &dir.file(&number.to_string())).await;
                if std::fs::read(original).ok() != before {
                    failures.push(format!("{number}: FEHLER: Original verändert"));
                }
                match result {
                    Ok(line) => println!("{number}: {line}"),
                    Err(line) => {
                        println!("{number}: {line}");
                        failures.push(format!("{number}: {line}"));
                    }
                }
            }
            remove_probe(&dir.root);
            assert!(!dir.root.exists(), "Temp-Ordner mit Kopien nicht gelöscht");
            println!("{} Datei(en) geprüft", backups.len());
            assert!(failures.is_empty(), "{failures:?}");
        });
    }
}

//! SEC-07/D-09: prüft eine fremde Datenbank an einer Wegwerfkopie, bevor
//! BandCal sie übernimmt: Integrität, Probemigration und Vergleich der Struktur
//! mit einer frisch migrierten Datenbank. Die Quelle wird nie zum Schreiben
//! geöffnet.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::SqlitePool;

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

/// Import und Wiederherstellen: prüft die schon vorbereitete `.part`. Sie wird
/// nur gelesen, migriert wird sie erst beim nächsten Start.
pub(crate) async fn check_staged_part(
    part: &Path,
    probe_root: &Path,
    expected_version: i64,
) -> Result<()> {
    let probe = ProbeDir::create(probe_root)?;
    let db = probe.db();
    std::fs::copy(part, &db).map_err(probe_failed)?;
    check_probe(&db, expected_version).await
}

/// „Vorhandene Datenbank übernehmen“: prüft eine Kopie von `source`
/// einschließlich eines noch nicht gecheckpointeten WAL.
pub(crate) async fn check_in_place(
    source: &Path,
    probe_root: &Path,
    expected_version: i64,
) -> Result<()> {
    reject_symlink(source)?;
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

async fn check_probe(db: &Path, expected_version: i64) -> Result<()> {
    make_writable(db)?;
    let options = SqliteConnectOptions::new()
        .filename(db)
        .create_if_missing(false)
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .map_err(|_| rejected("keine lesbare Datenbank"))?;
    let result = check_pool(&pool, expected_version).await;
    pool.close().await;
    result
}

async fn check_pool(pool: &SqlitePool, expected_version: i64) -> Result<()> {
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

    sqlx::migrate!("./migrations")
        .run(pool)
        .await
        .map_err(|e| rejected(format!("Probemigration fehlgeschlagen: {e}")))?;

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
        ("Prüfbedingungen", hidden_clauses(&create).join("\n")),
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

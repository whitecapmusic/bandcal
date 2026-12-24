//! SEC-06 / D-25: Gespeicherte Passwörter gehen nur an Server, die auf diesem
//! Rechner bestätigt sind.
//!
//! Die bestätigten Ziele liegen in `confirmed-servers.json` im App-Datenordner,
//! nicht in der Datenbank: Eine geteilte Datenbank oder Sicherung kann die
//! Adresse ändern, den Vergleichswert dafür aber nicht mitbringen. Der Speicher
//! gilt prozessweit (wie `guards::DB_REPLACE_GATE`), weil die inneren
//! Funktionen nur den Pool kennen. Bis [`init`] gelaufen ist, ist alles gesperrt.
//!
//! Bestehende Verbindungen werden genau beim ersten Start übernommen. „Erster
//! Start“ heißt: Datei und Marker fehlen. Der inhaltslose Marker liegt außerhalb
//! des App-Datenordners, damit weder ein Werksreset noch eine gelöschte Datei
//! die Übernahme erneut auslöst.

use crate::caldav::client::{is_test_loopback_http, validate_discovered_url};
use crate::commands::settings::Settings;
use crate::crypto::{password_state, PasswordState};
use crate::error::{AppError, Result};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

const STORE_FILE: &str = "confirmed-servers.json";
/// Liegt in `app_local_data_dir`, ohne Inhalt.
const MARKER_FILE: &str = "confirmed-servers.initialized";
const SEAL_FAILED_MSG: &str = "Die bestätigten Server ließen sich nicht sichern. \
                               Es wurde nichts geändert.";

/// Bestätigtes Kalenderziel: die Origins (Schema, Host, Port) von `caldav_url`
/// und `caldav_server_url`, mit Punycode-Host, ohne Userinfo, Pfad und
/// Standardport.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CaldavTarget {
    entered: String,
    home: String,
}

impl CaldavTarget {
    /// `None`, wenn eine der Adressen kein https-Ziel mit Host ist.
    pub(crate) fn new(caldav_url: &str, caldav_server_url: &str) -> Option<Self> {
        Some(Self {
            entered: origin(caldav_url)?,
            home: origin(caldav_server_url)?,
        })
    }

    /// Geht das App-Passwort schon an diese Origin?
    fn knows(&self, origin: &str) -> bool {
        self.entered == origin || self.home == origin
    }
}

fn origin(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    if parsed.scheme() != "https" && !is_test_loopback_http(&parsed) {
        return None;
    }
    parsed.host_str()?;
    Some(parsed.origin().ascii_serialization())
}

/// Bestätigtes Mailziel. Ein einziger Konstruktor für Datenbankwert, Anzeige und
/// übergebenen Wert.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SmtpTarget {
    host: String,
    port: u16,
    encryption: String,
}

impl SmtpTarget {
    pub(crate) fn host(&self) -> &str {
        &self.host
    }

    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    /// `None`, wenn das Ziel unvollständig ist oder der Versand es ablehnt.
    pub(crate) fn new(host: &str, port: i64, encryption: &str) -> Option<Self> {
        // Derselbe Schnitt wie im Transport (`commands::mail`).
        let port = port as u16;
        if port == 0 || !is_smtp_encryption(encryption) {
            return None;
        }
        Some(Self {
            host: smtp_host(host)?,
            port,
            encryption: encryption.to_string(),
        })
    }
}

/// Getrimmt, klein und als Punycode. Nur ein reiner Hostname oder eine IP:
/// Sonst stünde hier ein anderer Host als der, den der Transport bekommt.
pub(crate) fn smtp_host(host: &str) -> Option<String> {
    let host = host.trim();
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return Some(ip.to_string());
    }
    let other_parts = |c: char| c.is_whitespace() || c.is_control() || "/\\?#@:%[]".contains(c);
    if host.is_empty() || host.contains(other_parts) {
        return None;
    }
    let parsed = reqwest::Url::parse(&format!("https://{host}")).ok()?;
    parsed.host_str().map(str::to_string)
}

/// Je Kanal höchstens ein Ziel; eine neue Bestätigung ersetzt es.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Confirmed {
    caldav: Option<CaldavTarget>,
    smtp: Option<SmtpTarget>,
}

#[derive(Debug)]
pub(crate) enum State {
    /// Startwert des Prozesses: nichts ist bestätigt.
    Uninitialized,
    Loaded(Store),
}

#[derive(Debug)]
pub(crate) struct Store {
    confirmed: Confirmed,
    file: PathBuf,
    /// `None`, wenn der lokale Datenordner nicht ermittelbar war: dann weder
    /// Marker noch Übernahme, und kein DB-Wechsel.
    marker: Option<PathBuf>,
    /// Der Stand, der in der Datei steht. Weicht ein Kanal davon ab, gilt seine
    /// Bestätigung nur bis zum Beenden. Die Datei enthält beide Kanäle, ein
    /// späteres Schreiben holt also alles nach.
    saved: Box<Confirmed>,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(not(test))]
static STORE: Mutex<State> = Mutex::new(State::Uninitialized);

#[cfg(not(test))]
fn with_store<T>(f: impl FnOnce(&mut State) -> T) -> T {
    f(&mut lock(&STORE))
}

#[cfg(test)]
tokio::task_local! {
    static TEST_STORE: testing::TestStore;
}

/// Testnaht: der Speicher der laufenden Task, sonst ein Wegwerfwert.
#[cfg(test)]
fn with_store<T>(f: impl FnOnce(&mut State) -> T) -> T {
    match TEST_STORE.try_with(std::sync::Arc::clone) {
        Ok(store) => f(&mut lock(&store)),
        Err(_) => f(&mut State::Uninitialized),
    }
}

/// Testnaht: Bestandstests setzen keinen Speicher und laufen unverändert.
#[cfg(test)]
fn without_test_store() -> bool {
    TEST_STORE.try_with(|_| ()).is_err()
}

fn require(is_confirmed: impl FnOnce(&Confirmed) -> bool) -> Result<()> {
    #[cfg(test)]
    if without_test_store() {
        return Ok(());
    }
    with_store(|state| match state {
        State::Loaded(store) if is_confirmed(&store.confirmed) => Ok(()),
        _ => Err(AppError::ServerNotConfirmed),
    })
}

/// Vor dem Verbindungstest, wenn der Nutzer die Adresse nicht gerade selbst
/// bestätigt hat: Sie muss eine Origin des bestätigten Ziels sein.
pub(crate) fn require_caldav_entered(caldav_url: &str) -> Result<()> {
    require(|confirmed| {
        confirmed
            .caldav
            .as_ref()
            .zip(origin(caldav_url))
            .is_some_and(|(target, url)| target.knows(&url))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ServerState {
    /// Keine Verbindung.
    Unset,
    Confirmed,
    Unconfirmed,
}

/// Was die Oberfläche über den Kalenderserver zeigt. `entered` und `home` sind
/// die Origins aus der Datenbank, `None` bei einer unlesbaren Adresse: Der
/// Rohtext könnte mit Userinfo einen anderen Host vortäuschen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CaldavServerStatus {
    pub state: ServerState,
    pub entered: Option<String>,
    pub home: Option<String>,
    /// Der Verbindungstest läuft ohne `server_confirmed`.
    pub entered_confirmed: bool,
    /// Die Bestätigung ließ sich nicht speichern und gilt bis zum Beenden.
    pub session_only: bool,
}

/// Was die Oberfläche über den Mailserver zeigt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SmtpServerStatus {
    /// `Unset` bei leerem Host.
    pub state: ServerState,
    /// Punycode; ein ungültiger Host erscheint maskiert.
    pub host: String,
    /// Der Port, den der Versand benutzt.
    pub port: i64,
    pub encryption: String,
    pub host_valid: bool,
    /// Die Bestätigung ließ sich nicht speichern und gilt bis zum Beenden.
    pub session_only: bool,
}

pub(crate) fn smtp_status(settings: &Settings) -> SmtpServerStatus {
    let host = smtp_host(&settings.smtp_host);
    // Dieselbe Regel wie `require_smtp`.
    let target = SmtpTarget::new(
        &settings.smtp_host,
        settings.smtp_port,
        &settings.smtp_encryption,
    );
    let (matches, session_only) = with_store(|state| match state {
        State::Loaded(store) => {
            let matches = target.is_some() && store.confirmed.smtp == target;
            (matches, matches && store.saved.smtp != store.confirmed.smtp)
        }
        State::Uninitialized => (false, false),
    });
    SmtpServerStatus {
        state: if settings.smtp_host.trim().is_empty() {
            ServerState::Unset
        } else if matches {
            ServerState::Confirmed
        } else {
            ServerState::Unconfirmed
        },
        host_valid: host.is_some(),
        host: host.unwrap_or_else(|| masked_host(&settings.smtp_host)),
        port: i64::from(settings.smtp_port as u16),
        encryption: settings.smtp_encryption.clone(),
        session_only,
    }
}

/// Ein ungültiger Host für die Anzeige: Zeichen, mit denen er einen anderen
/// vortäuschen könnte, sind ersetzt, die Länge ist begrenzt.
fn masked_host(host: &str) -> String {
    host.trim()
        .chars()
        .take(80)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '?'
            }
        })
        .collect()
}

/// Der Host des bestätigten Mailziels.
pub(crate) fn confirmed_smtp_host() -> Option<String> {
    with_store(|state| match state {
        State::Loaded(store) => store.confirmed.smtp.as_ref().map(|t| t.host.clone()),
        State::Uninitialized => None,
    })
}

/// Leert das bestätigte Mailziel (leerer Host).
pub(crate) fn clear_smtp() {
    if let Some(e) = change_store(|confirmed| confirmed.smtp = None) {
        log::warn!(
            "Bestätigte Server: Leeren nicht gespeichert ({:?}), das alte Mailziel gilt \
             nach einem Neustart wieder",
            e
        );
    }
}

pub(crate) fn caldav_status(settings: &Settings) -> CaldavServerStatus {
    let entered = origin(&settings.caldav_url);
    let home = origin(&settings.caldav_server_url);
    let target = CaldavTarget::new(&settings.caldav_url, &settings.caldav_server_url);
    with_store(|state| {
        let (confirmed, saved) = match state {
            State::Loaded(store) => (store.confirmed.caldav.as_ref(), store.saved.caldav.as_ref()),
            State::Uninitialized => (None, None),
        };
        // Dieselben Regeln wie `require_caldav` und `require_caldav_entered`.
        let matches = target.is_some() && confirmed == target.as_ref();
        let entered_confirmed = confirmed
            .zip(entered.as_deref())
            .is_some_and(|(known, url)| known.knows(url));
        CaldavServerStatus {
            state: match (settings.caldav_connected, matches) {
                (0, _) => ServerState::Unset,
                (_, true) => ServerState::Confirmed,
                (_, false) => ServerState::Unconfirmed,
            },
            entered,
            home,
            entered_confirmed,
            session_only: matches && saved != confirmed,
        }
    })
}

/// Leert das bestätigte Kalenderziel (Trennen).
pub(crate) fn clear_caldav() {
    if let Some(e) = change_store(|confirmed| confirmed.caldav = None) {
        log::warn!(
            "Bestätigte Server: Trennen nicht gespeichert ({:?}), das alte Ziel gilt nach \
             einem Neustart wieder",
            e
        );
    }
}

/// Vor jedem Weg mit dem gespeicherten App-Passwort: Beide Adressen aus der
/// Datenbank müssen dem bestätigten Ziel entsprechen.
pub(crate) fn require_caldav(caldav_url: &str, caldav_server_url: &str) -> Result<()> {
    require(|confirmed| {
        CaldavTarget::new(caldav_url, caldav_server_url)
            .is_some_and(|target| confirmed.caldav.as_ref() == Some(&target))
    })
}

/// Rückhalt beim Bau des Clients, der nur den calendar-home kennt.
pub(crate) fn require_caldav_home(caldav_server_url: &str) -> Result<()> {
    require(|confirmed| {
        confirmed
            .caldav
            .as_ref()
            .is_some_and(|target| origin(caldav_server_url).as_ref() == Some(&target.home))
    })
}

/// SEC-13 / D-25: Vor Passwort und Transport. Liefert das Ziel aus `settings`,
/// wenn es bestätigt ist; der Transport nimmt Host und Port daraus.
pub(crate) fn require_smtp(settings: &Settings) -> Result<SmtpTarget> {
    let encryption = settings.smtp_encryption.as_str();
    // Ein unbekannter Wert lässt sich nicht bestätigen, die Meldung nennt ihn.
    if !is_smtp_encryption(encryption) {
        return Err(unknown_smtp_encryption(encryption));
    }
    let target = SmtpTarget::new(&settings.smtp_host, settings.smtp_port, encryption)
        .ok_or(AppError::MailServerNotConfirmed)?;
    require(|confirmed| confirmed.smtp.as_ref() == Some(&target))
        .map_err(|_| AppError::MailServerNotConfirmed)?;
    Ok(target)
}

fn is_smtp_encryption(encryption: &str) -> bool {
    matches!(encryption, "SSL" | "STARTTLS" | "NONE")
}

pub(crate) fn unknown_smtp_encryption(encryption: &str) -> AppError {
    AppError::Other(format!(
        "Unbekannte SMTP-Verschlüsselung: '{}'. Erlaubt: SSL, STARTTLS, NONE",
        encryption
    ))
}

/// Fehlende, kaputte oder nicht lesbare Datei bestätigt nichts und bleibt, wie
/// sie ist.
fn load(data_dir: &Path, local_dir: Option<&Path>) -> Store {
    let file = data_dir.join(STORE_FILE);
    let confirmed = match std::fs::read_to_string(&file) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_else(|_| {
            log::warn!("Bestätigte Server: Datei ist beschädigt, nichts ist bestätigt");
            Confirmed::default()
        }),
        // Noch nichts bestätigt: der Normalfall ohne Verbindung.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Confirmed::default(),
        Err(e) => {
            log::warn!(
                "Bestätigte Server: Datei nicht gelesen ({:?}), nichts ist bestätigt",
                e.kind()
            );
            Confirmed::default()
        }
    };
    Store {
        saved: Box::new(confirmed.clone()),
        confirmed,
        file,
        marker: local_dir.map(|dir| dir.join(MARKER_FILE)),
    }
}

/// Lädt den Speicher. Muss vor dem ersten Command gelaufen sein.
pub(crate) fn init(data_dir: &Path, local_dir: Option<&Path>) {
    let store = load(data_dir, local_dir);
    with_store(|state| *state = State::Loaded(store));
}

/// Atomar wie `config::write_config`, aber ohne den App-Datenordner anzulegen:
/// Sonst entstünde er nach einem Werksreset neu.
fn save(file: &Path, confirmed: &Confirmed) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = file.with_extension("json.part");
    let json = serde_json::to_string_pretty(confirmed).map_err(std::io::Error::other)?;
    let _ = std::fs::remove_file(&tmp);
    {
        let mut out = std::fs::File::create(&tmp)?;
        out.write_all(json.as_bytes())?;
        out.sync_all()?;
    }
    std::fs::rename(&tmp, file).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Bestätigt das Kalenderziel. Scheitert das Schreiben, gilt es bis zum Beenden.
pub(crate) fn confirm_caldav(target: CaldavTarget) {
    confirm(|confirmed| confirmed.caldav = Some(target));
}

/// Wie [`confirm_caldav`] für das Mailziel.
pub(crate) fn confirm_smtp(target: SmtpTarget) {
    confirm(|confirmed| confirmed.smtp = Some(target));
}

fn confirm(change: impl FnOnce(&mut Confirmed)) {
    if let Some(e) = change_store(change) {
        log::warn!(
            "Bestätigte Server: nicht gespeichert ({:?}), gilt nur bis zum Beenden",
            e
        );
    }
}

/// Ändert den Speicher und schreibt die Datei. Liefert die Art des
/// Schreibfehlers.
fn change_store(change: impl FnOnce(&mut Confirmed)) -> Option<std::io::ErrorKind> {
    with_store(|state| {
        let State::Loaded(store) = state else {
            return None;
        };
        change(&mut store.confirmed);
        let error = save(&store.file, &store.confirmed).err().map(|e| e.kind());
        if error.is_none() {
            *store.saved = store.confirmed.clone();
        }
        error
    })
}

/// Nur „gibt es nicht“ zählt als fehlend: Ein Zugriffsfehler darf nie wie ein
/// erster Start aussehen.
fn is_missing(path: &Path) -> bool {
    matches!(
        std::fs::symlink_metadata(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound
    )
}

fn write_marker(marker: &Path) -> std::io::Result<()> {
    if let Some(folder) = marker.parent() {
        std::fs::create_dir_all(folder)?;
    }
    std::fs::File::create(marker).map(drop)
}

/// Verbraucht den ersten Start: legt den Marker an und meldet, ob übernommen
/// werden darf. Bei vorhandener Datei wird nur der Marker nachgeholt.
fn claim_first_start() -> bool {
    with_store(|state| {
        let State::Loaded(store) = state else {
            return false;
        };
        let Some(marker) = &store.marker else {
            return false;
        };
        if !is_missing(marker) {
            return false;
        }
        let first_start = is_missing(&store.file);
        if let Err(e) = write_marker(marker) {
            log::warn!(
                "Bestätigte Server: Marker nicht angelegt ({:?}), keine Übernahme",
                e.kind()
            );
            return false;
        }
        first_start
    })
}

/// Übernimmt die vorhandenen Ziele ohne Rückfrage, genau einmal. `fallback`:
/// Die App läuft ersatzweise mit der Standard-Datenbank, das ist nicht die des
/// Nutzers. Reihenfolge Marker, Übernahme, Datei: Ein Abbruch dazwischen kostet
/// höchstens eine Rückfrage.
pub(crate) async fn adopt_on_first_start(db: &sqlx::SqlitePool, fallback: bool) {
    if fallback || !claim_first_start() {
        return;
    }
    if let Err(e) = adopt(db).await {
        log::warn!(
            "Bestätigte Server: Übernahme fehlgeschlagen: {}",
            crate::logging::error_for_log(&e.into())
        );
    }
}

async fn adopt(db: &sqlx::SqlitePool) -> std::result::Result<(), sqlx::Error> {
    let row = sqlx::query(
        "SELECT caldav_url, caldav_server_url, caldav_password, smtp_host, smtp_port, \
         smtp_password, smtp_encryption FROM settings WHERE id = 1",
    )
    .fetch_one(db)
    .await?;
    let readable = |column: &str| {
        row.try_get::<String, _>(column)
            .map(|stored| password_state(&stored) == PasswordState::Set)
    };

    if readable("caldav_password")? {
        let url: String = row.try_get("caldav_url")?;
        let home: String = row.try_get("caldav_server_url")?;
        // Fremde Domains lehnt schon der Verbindungstest ab.
        if validate_discovered_url(&url, &home).is_ok() {
            if let Some(target) = CaldavTarget::new(&url, &home) {
                confirm_caldav(target);
            }
        }
    }
    if readable("smtp_password")? {
        let host: String = row.try_get("smtp_host")?;
        let encryption: String = row.try_get("smtp_encryption")?;
        if let Some(target) = SmtpTarget::new(&host, row.try_get("smtp_port")?, &encryption) {
            confirm_smtp(target);
        }
    }
    Ok(())
}

/// Vor jedem Austausch der Datenbank: Der Marker muss stehen, sonst übernähme der
/// nächste Start die neue Datenbank.
pub(crate) fn seal() -> Result<()> {
    #[cfg(test)]
    if without_test_store() {
        return Ok(());
    }
    let failed = || AppError::Other(SEAL_FAILED_MSG.to_string());
    with_store(|state| {
        let State::Loaded(Store {
            marker: Some(marker),
            ..
        }) = state
        else {
            return Err(failed());
        };
        if std::fs::symlink_metadata(&*marker).is_ok() {
            return Ok(());
        }
        write_marker(marker).map_err(|e| {
            log::warn!("Bestätigte Server: Marker nicht angelegt ({:?})", e.kind());
            failed()
        })
    })
}

/// Testwerkzeug: eigener Speicher je Test, nie der des Prozesses.
#[cfg(test)]
pub(crate) mod testing {
    use super::{State, TEST_STORE};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    pub(crate) type TestStore = Arc<Mutex<State>>;

    /// Ein Speicher wie beim Prozessstart.
    pub(crate) fn uninitialized() -> TestStore {
        Arc::new(Mutex::new(State::Uninitialized))
    }

    /// Lässt `future` mit diesem Speicher laufen. Gilt nicht in gespawnten Tasks.
    pub(crate) async fn scoped<F: std::future::Future>(store: TestStore, future: F) -> F::Output {
        TEST_STORE.scope(store, future).await
    }

    /// Das in `store` bestätigte Kalenderziel.
    pub(crate) fn confirmed_caldav(store: &TestStore) -> Option<super::CaldavTarget> {
        match &*super::lock(store) {
            State::Loaded(store) => store.confirmed.caldav.clone(),
            State::Uninitialized => None,
        }
    }

    /// Lässt `future` mit einem echten Speicher im Temp-Ordner laufen, in dem
    /// höchstens `smtp` bestätigt ist.
    pub(crate) async fn with_smtp<F: std::future::Future>(
        smtp: Option<super::SmtpTarget>,
        future: F,
    ) -> F::Output {
        let dir = temp_dir("smtp");
        std::fs::create_dir_all(&dir).expect("dir");
        let output = scoped(uninitialized(), async {
            super::init(&dir, None);
            if let Some(target) = smtp {
                super::confirm_smtp(target);
            }
            future.await
        })
        .await;
        let _ = std::fs::remove_dir_all(dir);
        output
    }

    /// Das im Speicher der laufenden Task bestätigte Mailziel.
    pub(crate) fn current_smtp() -> Option<super::SmtpTarget> {
        super::with_store(|state| match state {
            State::Loaded(store) => store.confirmed.smtp.clone(),
            State::Uninitialized => None,
        })
    }

    /// Noch nicht angelegter Ordner unter %TEMP%.
    pub(crate) fn temp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("bandcal-trust-{}-{}", tag, uuid::Uuid::new_v4()))
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{scoped, temp_dir, uninitialized};
    use super::*;

    const ENTERED: &str = "https://caldav.icloud.com";
    const HOME: &str = "https://p01-caldav.icloud.com/1/";

    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        tauri::async_runtime::block_on(fut)
    }

    fn target() -> CaldavTarget {
        CaldavTarget::new(ENTERED, HOME).expect("target")
    }

    /// Ein "Prozess": neuer Speicher, aus `dir` geladen.
    fn confirmed_after_load(dir: &Path) -> bool {
        block_on(scoped(uninitialized(), async {
            init(dir, None);
            require_caldav(ENTERED, HOME).is_ok()
        }))
    }

    #[test]
    fn trust_target_keeps_only_the_origin() {
        let plain = CaldavTarget::new("https://bücher.example", HOME).expect("plain");
        let noisy = CaldavTarget::new(
            "https://user:geheim@XN--BCHER-KVA.example:443/dav/?x=1#y",
            "https://P01-caldav.icloud.com:443/andere/",
        )
        .expect("noisy");
        assert_eq!(plain, noisy);
        for other in [
            "https://p01-caldav.icloud.com:8443/",
            "https://p02-caldav.icloud.com/",
        ] {
            assert_ne!(Some(target()), CaldavTarget::new(ENTERED, other), "{other}");
        }
        for invalid in [
            "",
            "caldav.icloud.com",
            "http://caldav.icloud.com",
            "ftp://x",
        ] {
            assert_eq!(CaldavTarget::new(invalid, HOME), None, "{invalid}");
            assert_eq!(CaldavTarget::new(ENTERED, invalid), None, "{invalid}");
        }
    }

    #[test]
    fn trust_store_missing_or_broken_is_closed() {
        let dir = temp_dir("broken");
        std::fs::create_dir_all(&dir).expect("dir");
        let file = dir.join(STORE_FILE);

        assert!(!confirmed_after_load(&dir), "fehlende Datei");
        assert!(!file.exists(), "Laden legt nichts an");

        for content in ["", "{", "[1]", r#"{"caldav":{"entered":1}}"#] {
            std::fs::write(&file, content).expect("write");
            assert!(!confirmed_after_load(&dir), "Inhalt {content:?}");
            assert_eq!(std::fs::read_to_string(&file).expect("read"), content);
        }

        std::fs::remove_file(&file).expect("remove");
        std::fs::create_dir(&file).expect("Ordner an der Stelle der Datei");
        assert!(!confirmed_after_load(&dir), "nicht lesbar");
        assert!(file.is_dir(), "unverändert");

        // Gegenprobe: eine gültige Datei bestätigt.
        std::fs::remove_dir(&file).expect("remove dir");
        block_on(scoped(uninitialized(), async {
            init(&dir, None);
            confirm_caldav(target());
        }));
        assert!(confirmed_after_load(&dir), "gespeichertes Ziel");
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn trust_unwritable_store_confirms_for_session() {
        // Den Ordner gibt es nicht, und der Speicher legt ihn nicht an.
        let dir = temp_dir("unwritable");
        block_on(scoped(uninitialized(), async {
            init(&dir, None);
            assert!(require_caldav(ENTERED, HOME).is_err(), "vorher");
            confirm_caldav(target());
            assert!(require_caldav(ENTERED, HOME).is_ok(), "in dieser Sitzung");
        }));
        assert!(!dir.exists(), "App-Datenordner nicht angelegt");
        assert!(!confirmed_after_load(&dir), "nach neuem Laden");
    }

    /// Die erlaubenden Zweige gibt es nur im Testbuild; sonst läuft jede Frage
    /// auf den Prozessspeicher.
    #[test]
    fn trust_permissive_branch_is_test_only() {
        // core.autocrlf=true: der Arbeitsbaum kann CRLF sein.
        let src = include_str!("server_trust.rs").replace("\r\n", "\n");
        let prod = src
            .split("#[cfg(test)]\nmod tests")
            .next()
            .expect("production part");

        assert!(prod.contains(
            "#[cfg(not(test))]\nfn with_store<T>(f: impl FnOnce(&mut State) -> T) -> T {\n    \
             f(&mut lock(&STORE))\n}"
        ));
        // `require` und `seal`: je ein Zweig, beide nur im Testbuild.
        let guarded =
            "    #[cfg(test)]\n    if without_test_store() {\n        return Ok(());\n    }\n";
        assert_eq!(prod.matches(guarded).count(), 2);
        assert_eq!(prod.matches("if without_test_store()").count(), 2);
        assert!(prod.contains("#[cfg(test)]\nfn without_test_store()"));
        // Nichts an der Prüfung hängt an Loopback oder Build-Art.
        assert!(!prod.contains("cfg!("));
        assert!(!prod.contains("is_loopback"));
    }

    // ----- Übernahme des Bestands -----

    /// Die Spalten, die die Übernahme liest.
    struct Stored {
        url: &'static str,
        home: &'static str,
        caldav_password: &'static str,
        smtp_host: &'static str,
        smtp_password: &'static str,
    }

    impl Default for Stored {
        fn default() -> Self {
            Stored {
                url: ENTERED,
                home: HOME,
                caldav_password: "secret",
                smtp_host: "Mail.Example.org ",
                smtp_password: "secret",
            }
        }
    }

    async fn migrated_pool() -> sqlx::SqlitePool {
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

    async fn database(stored: Stored) -> sqlx::SqlitePool {
        let pool = migrated_pool().await;
        sqlx::query(
            "UPDATE settings SET caldav_url = ?, caldav_server_url = ?, caldav_password = ?, \
             smtp_host = ?, smtp_port = 25, smtp_password = ?, smtp_encryption = 'NONE' \
             WHERE id = 1",
        )
        .bind(stored.url)
        .bind(stored.home)
        .bind(stored.caldav_password)
        .bind(stored.smtp_host)
        .bind(stored.smtp_password)
        .execute(&pool)
        .await
        .expect("seed");
        pool
    }

    /// Wie nach `setup_db`: Der App-Datenordner besteht, der lokale noch nicht.
    fn dirs(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
        let root = temp_dir(tag);
        let data = root.join("data");
        std::fs::create_dir_all(&data).expect("data dir");
        let local = root.join("local");
        (root, data, local)
    }

    type Targets = (Option<CaldavTarget>, Option<SmtpTarget>);

    fn confirmed_targets() -> Targets {
        with_store(|state| match state {
            State::Loaded(store) => (store.confirmed.caldav.clone(), store.confirmed.smtp.clone()),
            State::Uninitialized => (None, None),
        })
    }

    /// Ein Programmstart wie in `lib.rs`: laden, dann übernehmen.
    fn start(data: &Path, local: Option<&Path>, db: &sqlx::SqlitePool, fallback: bool) -> Targets {
        block_on(scoped(uninitialized(), async {
            init(data, local);
            adopt_on_first_start(db, fallback).await;
            confirmed_targets()
        }))
    }

    fn mail_target() -> SmtpTarget {
        SmtpTarget::new("mail.example.org", 25, "NONE").expect("smtp target")
    }

    fn both() -> Targets {
        (Some(target()), Some(mail_target()))
    }

    const NOTHING: Targets = (None, None);

    #[test]
    fn trust_smtp_target_normalizes_like_the_transport() {
        let plain = SmtpTarget::new("xn--bcher-kva.example", 587, "STARTTLS").expect("plain");
        assert_eq!(
            SmtpTarget::new("  BÜCHER.example ", 587 + 65_536, "STARTTLS"),
            Some(plain.clone())
        );
        assert_ne!(
            SmtpTarget::new("xn--bcher-kva.example", 465, "STARTTLS"),
            Some(plain.clone())
        );
        assert_ne!(
            SmtpTarget::new("xn--bcher-kva.example", 587, "SSL"),
            Some(plain)
        );
        assert!(SmtpTarget::new("192.168.0.5", 25, "NONE").is_some());
        assert!(SmtpTarget::new("::1", 25, "NONE").is_some());
        for host in ["", "  ", "a b", "host:25", "user@host", "host/x", "host%2e"] {
            assert_eq!(SmtpTarget::new(host, 25, "NONE"), None, "{host:?}");
        }
        for (port, encryption) in [(0, "NONE"), (65_536, "NONE"), (25, "ssl"), (25, "")] {
            assert_eq!(SmtpTarget::new("host", port, encryption), None);
        }
    }

    #[test]
    fn trust_adopt_once() {
        let (root, data, local) = dirs("once");
        let first = block_on(database(Stored::default()));
        assert_eq!(start(&data, Some(&local), &first, false), both());
        assert!(local.join(MARKER_FILE).exists(), "Marker");
        assert!(data.join(STORE_FILE).exists(), "Datei");

        let changed = block_on(database(Stored {
            home: "https://p99-caldav.icloud.com/",
            smtp_host: "other.example.org",
            ..Stored::default()
        }));
        assert_eq!(start(&data, Some(&local), &changed, false), both());

        // Datei da, Marker weg: nur der Marker wird nachgeholt.
        std::fs::remove_file(local.join(MARKER_FILE)).expect("remove marker");
        assert_eq!(start(&data, Some(&local), &changed, false), both());
        assert!(local.join(MARKER_FILE).exists(), "Marker nachgeholt");
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn trust_adopt_needs_readable_password() {
        let unreadable = "enc:v1:kaputt";
        for password in ["", unreadable] {
            for (stored, expected) in [
                (
                    Stored {
                        caldav_password: password,
                        ..Stored::default()
                    },
                    (None, Some(mail_target())),
                ),
                (
                    Stored {
                        smtp_password: password,
                        ..Stored::default()
                    },
                    (Some(target()), None),
                ),
            ] {
                let (root, data, local) = dirs("password");
                let db = block_on(database(stored));
                assert_eq!(start(&data, Some(&local), &db, false), expected);
                assert!(local.join(MARKER_FILE).exists(), "Marker");
                std::fs::remove_dir_all(root).expect("cleanup");
            }
        }
        // Leere Neuinstallation.
        let (root, data, local) = dirs("fresh");
        let db = block_on(migrated_pool());
        assert_eq!(start(&data, Some(&local), &db, false), NOTHING);
        assert!(local.join(MARKER_FILE).exists(), "Marker");
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn trust_adopt_rejects_mismatched_home() {
        for home in ["https://evil.example/", "http://p01-caldav.icloud.com/", ""] {
            let (root, data, local) = dirs("home");
            let db = block_on(database(Stored {
                home,
                ..Stored::default()
            }));
            let adopted = start(&data, Some(&local), &db, false);
            assert_eq!(adopted, (None, Some(mail_target())), "{home:?}");
            std::fs::remove_dir_all(root).expect("cleanup");
        }
    }

    #[test]
    fn trust_adopt_not_after_deleted_file() {
        let (root, data, local) = dirs("deleted");
        let db = block_on(database(Stored::default()));
        assert_eq!(start(&data, Some(&local), &db, false), both());
        std::fs::remove_file(data.join(STORE_FILE)).expect("delete");

        assert_eq!(start(&data, Some(&local), &db, false), NOTHING);
        assert!(!data.join(STORE_FILE).exists(), "nichts neu angelegt");
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn trust_adopt_not_after_reset() {
        let (root, data, local) = dirs("reset");
        let db = block_on(database(Stored::default()));
        assert_eq!(start(&data, Some(&local), &db, false), both());

        crate::commands::settings::perform_factory_reset_fs(&data, None).expect("reset");
        assert!(!data.join(STORE_FILE).exists(), "Datei weg");
        assert!(local.join(MARKER_FILE).exists(), "Marker bleibt");

        std::fs::create_dir_all(&data).expect("neuer Start legt den Ordner an");
        assert_eq!(start(&data, Some(&local), &db, false), NOTHING);
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn trust_adopt_marker_first() {
        let db = block_on(database(Stored::default()));

        // Marker nicht schreibbar: Sein Ordner läge unter einer Datei.
        let (root, data, _) = dirs("marker");
        let blocker = root.join("datei");
        std::fs::write(&blocker, b"x").expect("write");
        assert_eq!(
            start(&data, Some(&blocker.join("local")), &db, false),
            NOTHING
        );
        assert!(!data.join(STORE_FILE).exists(), "keine Übernahme");
        std::fs::remove_dir_all(root).expect("cleanup");

        // Datei nicht schreibbar (Ordner fehlt): gilt für die Sitzung.
        let (root, _, local) = dirs("file");
        let missing = root.join("fehlt");
        assert_eq!(start(&missing, Some(&local), &db, false), both());
        assert!(local.join(MARKER_FILE).exists(), "Marker");
        assert!(!missing.exists(), "App-Datenordner nicht angelegt");
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    fn app_state(pool: sqlx::SqlitePool) -> crate::db::AppState {
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;
        crate::db::AppState {
            db: pool,
            db_path: PathBuf::from("test.sqlite"),
            sync_cancel: Arc::new(AtomicBool::new(false)),
            sync_lock: Arc::new(tokio::sync::Mutex::new(())),
            startup_fallback_from: None,
            startup_fallback_reason: None,
            credentials_unreadable: Arc::new(AtomicBool::new(false)),
        }
    }

    async fn replace_database(state: &crate::db::AppState) -> Result<()> {
        crate::guards::acquire_db_replace(state, crate::guards::DB_REPLACE_LOCK_WAIT)
            .await
            .map(drop)
    }

    #[test]
    fn trust_adopt_without_local_dir() {
        let (root, data, local) = dirs("no-local");
        let db = block_on(database(Stored::default()));
        assert_eq!(start(&data, None, &db, false), NOTHING);
        assert!(!data.join(STORE_FILE).exists());

        // Eine vorhandene Datei gilt.
        assert_eq!(start(&data, Some(&local), &db, false), both());
        assert_eq!(start(&data, None, &db, false), both());

        let state = app_state(db.clone());
        block_on(scoped(uninitialized(), async {
            init(&data, None);
            assert!(seal().is_err());
            let err = replace_database(&state).await.expect_err("kein DB-Wechsel");
            assert_eq!(err.to_string(), SEAL_FAILED_MSG);
        }));
        assert!(
            state.try_begin_cancellable().is_some(),
            "Sperren wieder frei"
        );
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn trust_adopt_fallback() {
        let db = block_on(database(Stored::default()));
        let (root, data, local) = dirs("fallback");
        assert_eq!(start(&data, Some(&local), &db, true), NOTHING);
        assert!(!local.join(MARKER_FILE).exists(), "kein Marker");
        assert_eq!(start(&data, Some(&local), &db, false), both());
        std::fs::remove_dir_all(root).expect("cleanup");

        // Dazwischen wird die Datenbank ersetzt: danach keine Übernahme mehr.
        let (root, data, local) = dirs("fallback-replace");
        let state = app_state(db.clone());
        block_on(scoped(uninitialized(), async {
            init(&data, Some(&local));
            adopt_on_first_start(&db, true).await;
            replace_database(&state).await.expect("DB-Wechsel");
        }));
        assert!(local.join(MARKER_FILE).exists(), "versiegelt");
        assert_eq!(start(&data, Some(&local), &db, false), NOTHING);
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    /// Ohne App nicht ausführbar, deshalb am Quelltext: laden, übernehmen, erst
    /// dann sind Commands erreichbar.
    #[test]
    fn trust_setup_order() {
        let src = include_str!("lib.rs").replace("\r\n", "\n");
        let compact: String = src.split_whitespace().collect();
        let at = |needle: &str| {
            compact
                .find(needle)
                .unwrap_or_else(|| panic!("lib.rs: {needle} fehlt"))
        };
        assert!(at("breakoutcome") < at("server_trust::init("));
        assert!(at("server_trust::init(") < at("server_trust::adopt_on_first_start("));
        assert!(at("server_trust::adopt_on_first_start(") < at("app.manage(AppState{"));
        at("letfallback=force_default||outcome.fallback_from.is_some();");
        at("app_local_data_dir()");
    }

    // ----- D-25: Mailziel -----

    #[test]
    fn trust_smtp_host_forms() {
        use super::testing::with_smtp;
        use crate::commands::settings::get_settings_inner;
        let db = block_on(database(Stored::default()));
        // Vorab geladen: in `with_smtp` läuft schon ein `block_on`.
        let load = || block_on(get_settings_inner(&db)).expect("settings");
        let at = |host: &str| {
            let mut s = load();
            s.smtp_host = host.to_string();
            s
        };

        for host in ["::1", "2001:db8::1"] {
            let target = SmtpTarget::new(host, 25, "NONE").expect(host);
            assert_eq!(target.host(), host);
            let settings = at(host);
            block_on(with_smtp(Some(target), async {
                assert!(require_smtp(&settings).is_ok(), "{host}");
            }));
        }

        // Selbst wenn der nackte Name bestätigt ist.
        let confirmed = SmtpTarget::new("mail.example", 25, "NONE").expect("plain");
        let plain = at("mail.example");
        let others = ["mail.example:25", "user@mail.example", "mail.example/x"].map(|h| (h, at(h)));
        block_on(with_smtp(Some(confirmed), async {
            assert!(require_smtp(&plain).is_ok(), "Gegenprobe");
            for (host, settings) in &others {
                assert_eq!(SmtpTarget::new(host, 25, "NONE"), None, "{host}");
                assert!(
                    matches!(
                        require_smtp(settings),
                        Err(AppError::MailServerNotConfirmed)
                    ),
                    "{host}"
                );
            }
        }));
    }

    #[test]
    fn trust_smtp_status_in_settings() {
        use super::testing::with_smtp;
        use crate::commands::settings::{get_settings_inner, SettingsPublic};
        let db = block_on(database(Stored::default()));
        let status = |host: &str, port: i64, encryption: &str| {
            let mut s = block_on(get_settings_inner(&db)).expect("settings");
            s.smtp_host = host.to_string();
            s.smtp_port = port;
            s.smtp_encryption = encryption.to_string();
            s
        };
        let unset = status("  ", 587, "SSL");
        let masked = status("mail.example@evil example", 587, "SSL");
        let confirmed = status(" Bücher.example ", 587 + 65_536, "SSL");
        let other_port = status("bücher.example", 465, "SSL");
        let odd = status("bücher.example", 587, "TLS");
        let target = SmtpTarget::new("xn--bcher-kva.example", 587, "SSL").expect("target");

        block_on(with_smtp(Some(target), async {
            let got = |s: crate::commands::settings::Settings| SettingsPublic::from(s).smtp_server;

            let s = got(unset);
            assert_eq!(s.state, ServerState::Unset);
            assert!(!s.host_valid);
            assert_eq!(s.host, "");

            let s = got(masked);
            assert_eq!(s.state, ServerState::Unconfirmed);
            assert!(!s.host_valid);
            assert_eq!(s.host, "mail.example?evil?example");

            assert_eq!(
                got(confirmed),
                SmtpServerStatus {
                    state: ServerState::Confirmed,
                    host: "xn--bcher-kva.example".to_string(),
                    port: 587,
                    encryption: "SSL".to_string(),
                    host_valid: true,
                    session_only: false,
                }
            );
            assert_eq!(got(other_port).state, ServerState::Unconfirmed);
            // Ein gültiger Host bleibt gültig, auch wenn das Ziel es nicht ist.
            let s = got(odd);
            assert_eq!(s.state, ServerState::Unconfirmed);
            assert!(s.host_valid);
        }));
    }

    #[test]
    fn trust_smtp_session_only_per_channel() {
        use crate::commands::settings::get_settings_inner;
        let db = block_on(database(Stored::default()));
        let settings = || {
            let mut s = block_on(get_settings_inner(&db)).expect("settings");
            s.caldav_connected = 1;
            s
        };
        let (first, second) = (settings(), settings());
        let flags = |s: &Settings| (caldav_status(s).session_only, smtp_status(s).session_only);
        // Ein Ordner an der Stelle der Zwischendatei lässt jedes Schreiben scheitern.
        let blocked = |dir: &Path| dir.join(STORE_FILE).with_extension("json.part");

        for (fail_smtp, settings, expected) in
            [(true, first, (false, true)), (false, second, (true, false))]
        {
            let dir = temp_dir("per-channel");
            std::fs::create_dir_all(&dir).expect("dir");
            block_on(scoped(uninitialized(), async {
                init(&dir, None);
                if fail_smtp {
                    confirm_caldav(target());
                } else {
                    confirm_smtp(mail_target());
                }
                assert_eq!(flags(&settings), (false, false), "gespeichert");
                std::fs::create_dir(blocked(&dir)).expect("blocker");
                if fail_smtp {
                    confirm_smtp(mail_target());
                } else {
                    confirm_caldav(target());
                }
                assert_eq!(flags(&settings), expected, "fail_smtp={fail_smtp}");

                // Das nächste gelungene Schreiben holt beide Kanäle nach.
                std::fs::remove_dir(blocked(&dir)).expect("unblock");
                confirm_smtp(mail_target());
                assert_eq!(flags(&settings), (false, false), "nachgeholt");
            }));
            std::fs::remove_dir_all(dir).expect("cleanup");
        }
    }
}

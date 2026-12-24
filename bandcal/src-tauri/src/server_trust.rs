//! SEC-06 / D-25: Gespeicherte Passwörter gehen nur an Server, die auf diesem
//! Rechner bestätigt sind.
//!
//! Die bestätigten Ziele liegen in `confirmed-servers.json` im App-Datenordner,
//! nicht in der Datenbank: Eine geteilte Datenbank oder Sicherung kann die
//! Adresse ändern, den Vergleichswert dafür aber nicht mitbringen. Der Speicher
//! gilt prozessweit (wie `guards::DB_REPLACE_GATE`), weil die inneren
//! Funktionen nur den Pool kennen. Bis [`init`] gelaufen ist, ist alles gesperrt.

use crate::caldav::client::is_test_loopback_http;
use crate::error::{AppError, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

const STORE_FILE: &str = "confirmed-servers.json";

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
}

fn origin(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    if parsed.scheme() != "https" && !is_test_loopback_http(&parsed) {
        return None;
    }
    parsed.host_str()?;
    Some(parsed.origin().ascii_serialization())
}

/// Je Kanal höchstens ein Ziel; eine neue Bestätigung ersetzt es.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Confirmed {
    caldav: Option<CaldavTarget>,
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
    #[cfg(test)]
    file: std::path::PathBuf,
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

/// Fehlende, kaputte oder nicht lesbare Datei bestätigt nichts und bleibt, wie
/// sie ist.
fn load(data_dir: &Path) -> Store {
    let file = data_dir.join(STORE_FILE);
    let confirmed = match std::fs::read_to_string(&file) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_else(|_| {
            log::warn!("Bestätigte Server: Datei ist beschädigt, nichts ist bestätigt");
            Confirmed::default()
        }),
        Err(e) => {
            log::warn!(
                "Bestätigte Server: Datei nicht gelesen ({:?}), nichts ist bestätigt",
                e.kind()
            );
            Confirmed::default()
        }
    };
    Store {
        confirmed,
        #[cfg(test)]
        file,
    }
}

/// Lädt den Speicher. Muss vor dem ersten Command gelaufen sein.
pub(crate) fn init(data_dir: &Path) {
    let store = load(data_dir);
    with_store(|state| *state = State::Loaded(store));
}

/// Atomar wie `config::write_config`, aber ohne den App-Datenordner anzulegen:
/// Sonst entstünde er nach einem Werksreset neu.
#[cfg(test)]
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
#[cfg(test)]
pub(crate) fn confirm_caldav(target: CaldavTarget) {
    with_store(|state| {
        let State::Loaded(store) = state else { return };
        store.confirmed.caldav = Some(target);
        if let Err(e) = save(&store.file, &store.confirmed) {
            log::warn!(
                "Bestätigte Server: nicht gespeichert ({:?}), gilt nur bis zum Beenden",
                e.kind()
            );
        }
    });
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
            init(dir);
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
            init(&dir);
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
            init(&dir);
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
        assert!(prod.contains(
            "    #[cfg(test)]\n    if without_test_store() {\n        return Ok(());\n    }\n"
        ));
        assert_eq!(prod.matches("return Ok(())").count(), 1);
        assert_eq!(prod.matches("if without_test_store()").count(), 1);
        assert!(prod.contains("#[cfg(test)]\nfn without_test_store()"));
        // Nichts an der Prüfung hängt an Loopback oder Build-Art.
        assert!(!prod.contains("cfg!("));
        assert!(!prod.contains("is_loopback"));
    }
}

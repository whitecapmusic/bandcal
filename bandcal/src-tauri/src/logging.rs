//! File-based logging system for BandCal.
//!
//! Writes `bandcal.log` next to the installed executable.
//! Uses `fern` + `log` crates for structured, filtered output.
//! Implements basic log rotation: if the log exceeds 5 MB at startup,
//! it is renamed to `bandcal.log.old` and a fresh file is created.

use std::fs;
use std::path::PathBuf;

/// Maximum log file size before rotation (5 MB).
const MAX_LOG_SIZE: u64 = 5 * 1024 * 1024;

/// Determine the directory where the log file should be written.
///
/// Uses `std::env::current_exe()` to find the running executable,
/// then resolves its parent directory.  Falls back to the current
/// working directory if the exe path cannot be resolved (e.g. dev mode).
pub(crate) fn log_directory() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

/// Rotate the log file if it exceeds `MAX_LOG_SIZE`.
///
/// Renames `bandcal.log` to `bandcal.log.old` (overwriting any previous
/// `.old` file), keeping at most ~10 MB of logs on disk.
fn rotate_if_needed(log_path: &PathBuf) {
    if let Ok(meta) = fs::metadata(log_path) {
        if meta.len() > MAX_LOG_SIZE {
            let old_path = log_path.with_extension("log.old");
            let _ = fs::rename(log_path, old_path);
        }
    }
}

/// Stub (rot).
#[allow(dead_code)]
pub(crate) fn url_for_log(url: &str) -> String {
    url.to_string()
}

/// Stub (rot).
pub(crate) fn redact(text: &str) -> String {
    redact_with_home(text, None)
}

fn redact_with_home(text: &str, _home: Option<&str>) -> String {
    text.to_string()
}

/// Stub (rot).
pub(crate) fn app_level(_debug_build: bool) -> log::LevelFilter {
    log::LevelFilter::Debug
}

/// Der einzige Formatierer für Datei und stdout; die fertige Nachricht läuft
/// durch [`redact`].
pub(crate) fn log_dispatch(
    level: log::LevelFilter,
    ausgabe: impl Into<fern::Output>,
) -> fern::Dispatch {
    fern::Dispatch::new()
        .format(|out, message, record| {
            out.finish(format_args!(
                "[{}][{}][{}] {}",
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
                record.level(),
                record.target(),
                redact(&message.to_string())
            ));
        })
        .level(log::LevelFilter::Warn)
        .level_for("bandcal_lib", level)
        .chain(ausgabe)
}

/// Initialize the logging system.
///
/// - Writes to `bandcal.log` next to the executable (append mode).
/// - In debug builds, also writes to stdout.
/// - Filters: `bandcal_lib` crate at DEBUG, everything else at WARN.
/// - Format: `[YYYY-MM-DD HH:MM:SS][LEVEL][module] message`
///
/// Returns `Ok(())` on success.  On failure, returns an error string
/// so `lib.rs` can `eprintln!` it without crashing.
pub fn init_logging() -> Result<(), String> {
    let log_dir = log_directory();
    let log_path = log_dir.join("bandcal.log");

    // Rotate before opening
    rotate_if_needed(&log_path);

    // Open log file in append mode
    let log_file = fern::log_file(&log_path).map_err(|e| {
        format!(
            "Log-Datei konnte nicht geoeffnet werden: {} (Pfad: {})",
            e,
            log_path.display()
        )
    })?;

    #[cfg_attr(not(debug_assertions), allow(unused_mut))]
    let mut dispatch = log_dispatch(app_level(cfg!(debug_assertions)), log_file);

    // In debug builds, also log to stdout
    #[cfg(debug_assertions)]
    {
        dispatch = dispatch.chain(std::io::stdout());
    }

    dispatch
        .apply()
        .map_err(|e| format!("Logging konnte nicht initialisiert werden: {}", e))?;

    log::info!("BandCal gestartet -- Log-Datei: {}", log_path.display());

    Ok(())
}

/// Testhilfen für die Log-Bereinigung (auch für spätere Module).
#[cfg(test)]
pub(crate) mod log_scan {
    use std::path::{Path, PathBuf};

    /// Temp-Ordner, der beim Verlassen des Tests verschwindet.
    pub(crate) struct TempDir(PathBuf);

    impl TempDir {
        pub(crate) fn new(tag: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("bandcal-{}-{}", tag, uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).expect("Temp-Ordner");
            TempDir(dir)
        }

        pub(crate) fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Ein `log::…!`-Aufruf im Produktionsteil einer Quelldatei.
    #[derive(Debug)]
    pub(crate) struct LogCall {
        pub line: usize,
        pub level: &'static str,
        /// Argumente hinter dem Formattext, ohne Kommentare.
        pub args: Vec<String>,
        /// Im Formattext genannte Variablen (`{name}`, `{name:?}`).
        pub inline: Vec<String>,
    }

    /// Stub (rot).
    pub(crate) fn calls(_source: &str) -> Vec<LogCall> {
        Vec::new()
    }

    /// Stub (rot).
    pub(crate) fn child_logger() -> bool {
        false
    }

    /// Stub (rot).
    pub(crate) fn run_in_child(_testname: &str, _env: &[(&str, &str)]) -> String {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::log_scan::{self, TempDir};
    use super::*;

    const SECRET_URL: &str = "https://user:geheim@feeds.example/privat/token123.ics?key=abc";

    fn emit(logger: &dyn log::Log, level: log::Level, target: &str, message: &str) {
        logger.log(
            &log::Record::builder()
                .args(format_args!("{message}"))
                .level(level)
                .target(target)
                .build(),
        );
    }

    #[test]
    fn sec08_release_file_is_redacted() {
        let dir = TempDir::new("release");
        let logs = dir.path().join("logs");
        fs::create_dir_all(&logs).unwrap();
        let path = logs.join("bandcal.log");
        let (_, logger) = log_dispatch(app_level(false), fern::log_file(&path).unwrap()).into_log();

        for level in [
            log::Level::Error,
            log::Level::Warn,
            log::Level::Info,
            log::Level::Debug,
        ] {
            let message = format!("Feed {SECRET_URL} fehlgeschlagen");
            emit(&*logger, level, "bandcal_lib::test", &message);
        }
        logger.flush();

        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 3, "{text}");
        assert!(text.contains("feeds.example"), "{text}");
        for secret in ["geheim", "token123", "key=abc", "user:"] {
            assert!(!text.contains(secret), "{secret} steht im Log: {text}");
        }
    }

    #[test]
    fn sec08_debug_build_level_stays_debug() {
        for (debug_build, expected) in [
            (true, log::LevelFilter::Debug),
            (false, log::LevelFilter::Info),
        ] {
            assert_eq!(app_level(debug_build), expected);
            let sink: Box<dyn std::io::Write + Send> = Box::new(std::io::sink());
            let (_, logger) = log_dispatch(app_level(debug_build), sink).into_log();
            let enabled = |target: &str, level: log::Level| {
                logger.enabled(&log::Metadata::builder().target(target).level(level).build())
            };
            assert!(enabled("bandcal_lib::sync", log::Level::Info));
            assert_eq!(enabled("bandcal_lib::sync", log::Level::Debug), debug_build);
            assert!(enabled("reqwest::connect", log::Level::Warn));
            assert!(!enabled("reqwest::connect", log::Level::Info));
        }
    }

    #[test]
    fn sec08_redact_cases() {
        const HOME: &str = r"C:\Users\Müller";
        let cases: &[(&str, &str)] = &[
            // E-Mail-Adressen
            ("An jörg@müller-band.de gesendet", "An [E-Mail] gesendet"),
            ("Link mailto:a@b.de.", "Link [E-Mail]."),
            ("Von <a@b.de>,", "Von <[E-Mail]>,"),
            ("Konto caldav%40host fehlt", "Konto [E-Mail] fehlt"),
            // Profilpfad in allen Schreibweisen
            (
                r"DB c:\users\MÜLLER\AppData\x.sqlite",
                r"DB %USERPROFILE%\AppData\x.sqlite",
            ),
            (
                "DB C:/Users/Müller/AppData",
                "DB %USERPROFILE%/AppData",
            ),
            (
                r#"DB "C:\\Users\\Müller\\x.sqlite""#,
                r#"DB "%USERPROFILE%\\x.sqlite""#,
            ),
            (r"Profil C:\Users\Müller.", "Profil %USERPROFILE%."),
            (r"Ordner C:\Users\Müllerin\x", r"Ordner C:\Users\Müllerin\x"),
            // Adressen
            (
                "https://a.example/x und webcal://u:p@b.example:8443/y?z=1",
                "https://a.example/… und webcal://b.example:8443/…",
            ),
            (
                "error sending request for url (https://u:p@h.example/t): Timeout.",
                "error sending request for url (https://h.example/…): Timeout.",
            ),
            (
                "url=HTTPS://U:P@H.Example/t, weiter",
                "url=https://h.example/…, weiter",
            ),
            ("Ziel https://[::1]/t", "Ziel https://[::1]/…"),
            ("kaputt https://u:geheim@[x/t", "kaputt [Adresse]"),
            // serverrelative Pfade
            (
                "CalDAV DELETE /1234/calendars/privat/ fertig",
                "CalDAV DELETE [Pfad] fertig",
            ),
            (
                r#"href=Some("/1234/calendars/privat/")"#,
                r#"href=Some("[Pfad]")"#,
            ),
            // Servertext hinter dem Statuspräfix
            (
                "Push: CalDAV PUT-Fehler 412 Precondition Failed: <d:error>Zahnarzt</d:error>",
                "Push: CalDAV PUT-Fehler 412 Precondition Failed",
            ),
            ("CalDAV-Fehler 502: Zahnarzt", "CalDAV-Fehler 502"),
            (
                "CalDAV DELETE-Fehler nach Retry 412 Precondition Failed: Zahnarzt",
                "CalDAV DELETE-Fehler nach Retry 412 Precondition Failed",
            ),
            (
                "CalDAV PUT-Fehler nach Retry: 412 Precondition Failed",
                "CalDAV PUT-Fehler nach Retry: 412 Precondition Failed",
            ),
            (
                "SMTP: permanent error (550): 5.1.1 Zahnarzt",
                "SMTP: permanent error (550)",
            ),
            ("transient error (451): Zahnarzt", "transient error (451)"),
            ("response error: incomplete Zahnarzt", "response error"),
            // ohne Treffer unverändert
            ("CalDAV-Fehler beim Sync: 3", "CalDAV-Fehler beim Sync: 3"),
            (
                "Sync fertig: 3 Termine,  1/2 Feeds, Europe/Berlin, D:/Daten/bandcal.sqlite und/oder UTF-8.",
                "Sync fertig: 3 Termine,  1/2 Feeds, Europe/Berlin, D:/Daten/bandcal.sqlite und/oder UTF-8.",
            ),
        ];
        for (input, expected) in cases {
            let got = redact_with_home(input, Some(HOME));
            assert_eq!(got, *expected, "Eingabe: {input}");
            // Spätere Aufrufer geben bereits bereinigte Texte erneut durch.
            assert_eq!(
                redact_with_home(&got, Some(HOME)),
                got,
                "zweiter Lauf: {input}"
            );
        }

        // Das echte Profil ist angeschlossen.
        let home = dirs_home();
        let line = redact(&format!(r"Pfad {home}\bandcal.sqlite"));
        assert_eq!(line, r"Pfad %USERPROFILE%\bandcal.sqlite");
    }

    fn dirs_home() -> String {
        std::env::var("USERPROFILE").expect("USERPROFILE")
    }

    #[test]
    fn sec08_newlines_cannot_forge_entries() {
        let dir = TempDir::new("newlines");
        let path = dir.path().join("bandcal.log");
        let (_, logger) = log_dispatch(app_level(false), fern::log_file(&path).unwrap()).into_log();
        emit(
            &*logger,
            log::Level::Error,
            "bandcal_lib::test",
            "eins\r\n[2026-01-01 00:00:00][ERROR][x] gefälscht\nzwei\t\u{1b}[31m\u{2028}drei\u{0}",
        );
        logger.flush();

        let text = fs::read_to_string(&path).unwrap();
        let line = text.strip_suffix('\n').expect("Zeilenende");
        assert!(
            !line
                .chars()
                .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')),
            "{line:?}"
        );
        assert!(line.contains("eins") && line.contains("drei"), "{line}");
    }

    #[test]
    fn sec08_log_scan_finds_production_calls() {
        let source = r##"// log::error!("Kommentar {nein}");
/* log::warn!("Block {nein}") */
#[cfg(test)]
fn helper() {}

fn a() {
    log::info!("Mitglied {member_id} {{kein}} {title:?}: {} {}", url_for_log(&feed.url), x(1, "a,)\"b", ')'));
    log::warn!(
        target: "bandcal_lib::x",
        "mehrzeilig {}", // Kommentar mit )
        summary,
    );
    let s = "log::error!(\"im String\")";
    let r = r#"" } log::info!("im Rohtext") "#;
}

#[cfg(test)]
#[allow(dead_code)]
pub(crate) mod tests {
    fn t() {
        let s = "}";
        log::debug!("im Testmodul {}", geheim);
    }
}

fn b() {
    log::error!("nach dem Testmodul {}", raw);
}
"##;
        for text in [source.to_string(), source.replace('\n', "\r\n")] {
            let calls = log_scan::calls(&text);
            let found: Vec<_> = calls.iter().map(|c| (c.line, c.level)).collect();
            assert_eq!(found, [(7, "info"), (8, "warn"), (27, "error")]);
            assert_eq!(calls[0].inline, ["member_id", "title"]);
            assert_eq!(
                calls[0].args,
                ["url_for_log(&feed.url)", r#"x(1, "a,)\"b", ')')"#]
            );
            assert_eq!(calls[1].args, ["summary"]);
            assert!(calls[1].inline.is_empty());
            assert_eq!(calls[2].args, ["raw"]);
        }
    }

    /// Läuft zweimal: im Elternprozess startet der Test sich selbst, im Kind
    /// ist der globale Logger gesetzt.
    #[test]
    fn sec08_log_scan_child_writes_redacted_release_log() {
        if log_scan::child_logger() {
            let probe = std::env::var("SEC08_PROBE").unwrap_or_default();
            log::info!("Kind {probe} {SECRET_URL}");
            log::debug!("Debugzeile");
            return;
        }
        let text = log_scan::run_in_child(
            "logging::tests::sec08_log_scan_child_writes_redacted_release_log",
            &[("SEC08_PROBE", "probe42")],
        );
        assert!(text.contains("probe42"), "{text}");
        assert!(text.contains("feeds.example"), "{text}");
        assert!(!text.contains("geheim"), "{text}");
        assert!(!text.contains("Debugzeile"), "{text}");
    }

    #[test]
    #[should_panic(expected = "genau ein Test")]
    fn sec08_log_scan_child_fails_on_unknown_test() {
        log_scan::run_in_child("logging::tests::gibt_es_nicht", &[]);
    }
}

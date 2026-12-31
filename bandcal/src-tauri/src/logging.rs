//! File-based logging system for BandCal.
//!
//! Writes `bandcal.log` to `logs` inside the app data directory, which is
//! writable for every user, also with an installation for all users. Every line
//! passes through [`redact`]. Uses `fern` + `log` crates.
//! Implements basic log rotation: if the log exceeds 5 MB at startup,
//! it is renamed to `bandcal.log.old` and a fresh file is created.
//! Older versions wrote next to the executable; those two files are deleted as
//! soon as the new log is open.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Maximum log file size before rotation (5 MB).
const MAX_LOG_SIZE: u64 = 5 * 1024 * 1024;

const LOG_NAME: &str = "bandcal.log";
const OLD_LOG_NAME: &str = "bandcal.log.old";

/// Log-Ordner dieses Prozesses, gesetzt beim Start.
static LOG_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Der Ordner des Logs. Ließ er sich beim Start nicht ermitteln, der Ordner der
/// EXE bzw. das Arbeitsverzeichnis, nur damit die Dialoge einen Pfad nennen.
pub(crate) fn log_directory() -> PathBuf {
    LOG_DIR.get().cloned().unwrap_or_else(|| {
        exe_directory()
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
    })
}

fn exe_directory() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
}

/// Derselbe Ordner wie Tauris `app_data_dir()`, schon vor dem Builder.
fn data_directory(identifier: &str) -> Option<PathBuf> {
    dirs::data_dir().map(|dir| dir.join(identifier))
}

fn log_dir_in(data_dir: &Path) -> PathBuf {
    data_dir.join("logs")
}

/// Rotate the log file if it exceeds `MAX_LOG_SIZE`.
///
/// Renames `bandcal.log` to `bandcal.log.old` (overwriting any previous
/// `.old` file), keeping at most ~10 MB of logs on disk.
fn rotate_if_needed(log_path: &Path) {
    if let Ok(meta) = fs::metadata(log_path) {
        if meta.len() > MAX_LOG_SIZE {
            let _ = fs::rename(log_path, log_path.with_file_name(OLD_LOG_NAME));
        }
    }
}

/// Löscht die beiden Logs früherer Versionen neben der EXE (D-17), nur diese
/// Namen und nur normale Dateien. Fehlende Rechte sind kein Fehler.
///
/// Der Aufrufer muss ausschließen, dass `exe_dir` der heutige Log-Ordner ist.
pub(crate) fn remove_legacy_logs(exe_dir: &Path) {
    for name in [LOG_NAME, OLD_LOG_NAME] {
        let path = exe_dir.join(name);
        if fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file()) {
            let _ = fs::remove_file(path);
        }
    }
}

fn same_directory(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Nur Schema, Host und Port einer Adresse: `schema://host[:port]/…`.
/// Zugangsdaten, Pfad, Query und Fragment fallen weg. Was sich nicht lesen
/// lässt, wird zu `[Adresse]`.
pub(crate) fn url_for_log(url: &str) -> String {
    let unreadable = || "[Adresse]".to_string();
    if has_split_userinfo(url) {
        return unreadable();
    }
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return unreadable();
    };
    let Some(host) = parsed.host_str().filter(|host| !host.is_empty()) else {
        return unreadable();
    };
    match parsed.port() {
        Some(port) => format!("{}://{}:{}/…", parsed.scheme(), host, port),
        None => format!("{}://{}/…", parsed.scheme(), host),
    }
}

/// Ein unkodiertes `/`, `?` oder `#` im Passwort verschiebt die Grenze:
/// `user:12/34@host` liest sich als Host `user` mit Port 12. Erkennbar am `:`
/// ohne `@` vor dem ersten Trennzeichen und einem `@` dahinter. Geprüft am
/// Rohtext, denn ein Standardport wie `:443` fehlt im geparsten Ergebnis.
fn has_split_userinfo(url: &str) -> bool {
    let Some((_, rest)) = url.split_once("://") else {
        return false;
    };
    let end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    // Die Doppelpunkte einer IPv6-Adresse in Klammern zählen nicht.
    let after_host = authority.rsplit(']').next().unwrap_or(authority);
    !authority.contains('@') && after_host.contains(':') && tail.contains('@')
}

/// Netz für jede Log-Zeile (D-14, D-02): entfernt Steuerzeichen, ersetzt den
/// Profilpfad, schneidet Servertext hinter einem Statuspräfix ab und ersetzt
/// Adressen, E-Mail-Adressen und serverrelative Pfade. Titel und Namen erkennt
/// es nicht, die müssen an der Quelle wegbleiben.
pub(crate) fn redact(text: &str) -> String {
    static HOME: OnceLock<Option<PathBuf>> = OnceLock::new();
    let home = HOME.get_or_init(dirs::home_dir);
    redact_with_home(text, home.as_deref().and_then(Path::to_str))
}

fn redact_with_home(text: &str, home: Option<&str>) -> String {
    let mut line: String = text
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                c
            }
        })
        .collect();
    if let Some(home) = home {
        line = replace_profile(&line, home);
    }
    if let Some(end) = server_answer_start(&line) {
        line.truncate(end);
    }
    redact_words(&line)
}

/// Bereinigt die Zeile Wort für Wort. Ein unkodiertes Leerzeichen in einer
/// Adresse trennt Pfad und Token ab, deshalb fällt hinter einem Adresswort bis
/// zum Zeilenende jedes Wort weg, das nach Adresse aussieht. Ein Rest ohne
/// `/`, `?`, `&` und `=` bleibt stehen.
fn redact_words(line: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut behind_address = false;
    for word in line.split(' ') {
        if behind_address && continues_address(word) {
            // Mehrfache Leerzeichen gehörten zur Adresse.
            while out.last().is_some_and(String::is_empty) {
                out.pop();
            }
            // Klammer und Satzzeichen am Ende bleiben.
            if let Some(last) = out.last_mut() {
                last.push_str(split_word(word).2);
            }
            continue;
        }
        behind_address |= is_address(word);
        out.push(redact_word(word));
    }
    out.join(" ")
}

fn is_address(word: &str) -> bool {
    let core = split_word(word).1;
    core.contains("://") || server_path_start(core).is_some()
}

/// Gehört das Wort noch zur Adresse davor? Weitere Adressen, lokale Pfade und
/// Zähler wie `1/2` oder `12/2026` zählen nicht.
fn continues_address(word: &str) -> bool {
    let core = split_word(word).1;
    let drive = matches!(
        core.as_bytes(),
        [letter, b':', b'/' | b'\\', ..] if letter.is_ascii_alphabetic()
    );
    let counter = core.contains(|c: char| c.is_ascii_digit())
        && core
            .split('/')
            .all(|part| part.len() <= 4 && part.bytes().all(|b| b.is_ascii_digit()));
    !core.contains("://")
        && !drive
        && !counter
        && !core.starts_with("%USERPROFILE%")
        && word.contains(['/', '?', '&', '='])
}

/// Ersetzt den Profilordner ohne Groß-/Kleinschreibung, mit `\`, `/` oder
/// doppeltem Backslash (Debug-Ausgabe).
fn replace_profile(text: &str, home: &str) -> String {
    let parts: Vec<&str> = home
        .split(['\\', '/'])
        .filter(|part| !part.is_empty())
        .collect();
    // Ein Laufwerk allein ist kein Profilordner.
    if parts.len() < 2 {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if let Some(end) = profile_end(&chars, i, &parts) {
            out.push_str("%USERPROFILE%");
            i = end;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// Ende des Profilpfads, falls er bei `start` beginnt.
fn profile_end(chars: &[char], start: usize, parts: &[&str]) -> Option<usize> {
    let is_separator = |i: usize| matches!(chars.get(i), Some('\\' | '/'));
    let mut i = start;
    for (n, part) in parts.iter().enumerate() {
        if n > 0 {
            if !is_separator(i) {
                return None;
            }
            while is_separator(i) {
                i += 1;
            }
        }
        for expected in part.chars() {
            if !chars.get(i)?.to_lowercase().eq(expected.to_lowercase()) {
                return None;
            }
            i += 1;
        }
    }
    // `C:\Users\Ramon` darf `C:\Users\Ramona` nicht treffen.
    let continues = |c: &char| c.is_alphanumeric() || matches!(c, '_' | '-');
    let longer_name = match chars.get(i) {
        Some('.') => chars.get(i + 1).is_some_and(continues),
        Some(c) => continues(c),
        None => false,
    };
    (!longer_name).then_some(i)
}

/// Stelle, ab der fremder Servertext folgt. Präfix und Statuscode davor
/// bleiben stehen.
fn server_answer_start(line: &str) -> Option<usize> {
    let caldav = ["CalDAV-Fehler", "CalDAV PUT-Fehler", "CalDAV DELETE-Fehler"]
        .into_iter()
        .flat_map(|prefix| line.match_indices(prefix))
        .filter_map(|(at, prefix)| {
            let mut rest = &line[at + prefix.len()..];
            rest = rest.strip_prefix(" nach Retry").unwrap_or(rest);
            rest = rest.strip_prefix(':').unwrap_or(rest);
            let code = rest.strip_prefix(' ')?;
            if code.len() < 3 || !code.bytes().take(3).all(|b| b.is_ascii_digit()) {
                return None;
            }
            // Zwischen Code und Doppelpunkt steht nur der Standardtext zum Code.
            code.find(':').map(|colon| line.len() - code.len() + colon)
        });
    let smtp = ["permanent error (", "transient error ("]
        .into_iter()
        .flat_map(|prefix| line.match_indices(prefix))
        .filter_map(|(at, prefix)| {
            let from = at + prefix.len();
            line[from..].find(')').map(|close| from + close + 1)
        });
    let response = line
        .match_indices("response error")
        .map(|(at, prefix)| at + prefix.len());
    caldav.chain(smtp).chain(response).min()
}

/// Bereinigt ein Wort; umgebende Satzzeichen und Klammern bleiben stehen.
fn redact_word(word: &str) -> String {
    let (lead, core, tail) = split_word(word);
    format!("{lead}{}{tail}", redact_core(core))
}

/// Trennt Klammern und Satzzeichen vom Kern: `(vorn, Kern, hinten)`.
fn split_word(word: &str) -> (&str, &str, &str) {
    let core_and_tail =
        word.trim_start_matches(['(', '[', '{', '<', '"', '\'', '`', '„', '“', '»', '«']);
    let lead = &word[..word.len() - core_and_tail.len()];
    let mut end = core_and_tail.len();
    while let Some(c) = core_and_tail[..end].chars().next_back() {
        let head = &core_and_tail[..end];
        let punctuation = matches!(
            c,
            ')' | '}'
                | '>'
                | '"'
                | '\''
                | '`'
                | '“'
                | '”'
                | '«'
                | '»'
                | '.'
                | ','
                | ';'
                | ':'
                | '!'
                | '?'
        );
        // `]` gehört zum Kern, wenn es zu einer Klammer darin passt (IPv6).
        let closes = c == ']' && head.matches('[').count() < head.matches(']').count();
        if !punctuation && !closes {
            break;
        }
        end -= c.len_utf8();
    }
    let (core, tail) = core_and_tail.split_at(end);
    (lead, core, tail)
}

fn redact_core(core: &str) -> String {
    // Adressen zuerst: `user:pass@host` darin ist keine E-Mail-Adresse.
    if let Some(separator) = core.find("://") {
        let start = core[..separator]
            .char_indices()
            .rev()
            .find(|(_, c)| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
            .map_or(0, |(i, c)| i + c.len_utf8());
        return format!(
            "{}{}",
            redact_core(&core[..start]),
            url_for_log(&core[start..])
        );
    }
    if let Some(start) = server_path_start(core) {
        return format!("{}[Pfad]", redact_core(&core[..start]));
    }
    if core.contains('@') || core.to_ascii_lowercase().contains("%40") {
        return "[E-Mail]".to_string();
    }
    core.to_string()
}

/// Beginn eines serverrelativen Pfads (`/1234/calendars/…`) im Wort.
fn server_path_start(core: &str) -> Option<usize> {
    let (start, _) = core.char_indices().find(|&(i, c)| {
        if c != '/' {
            return false;
        }
        let mut before = core[..i].chars().rev();
        match before.next() {
            None | Some('=' | '"' | '\'' | '(' | '[' | '<' | '>' | '{' | ',') => true,
            // `D:/…` ist ein Windows-Pfad, kein Serverpfad.
            Some(':') => {
                !(before.next().is_some_and(|c| c.is_ascii_alphabetic())
                    && before.next().is_none_or(|c| !c.is_ascii_alphanumeric()))
            }
            _ => false,
        }
    })?;
    (core.len() - start > 1).then_some(start)
}

/// Fehler fürs Log (D-14, D-15): Fehlerart und Statuscode. Fremde und
/// zusammengesetzte Texte (Serverantwort, Parserzitat, Kürzel, Adresse) kommen
/// nicht hinein; die Meldung für die Oberfläche bleibt beim Aufrufer.
pub(crate) fn error_for_log(error: &crate::error::AppError) -> String {
    use crate::error::AppError;
    match error {
        // SQLite nennt Tabellen, Spalten und Codes; dazu feste eigene Texte.
        AppError::Db(_)
        | AppError::Email(_)
        | AppError::EventCancelled
        | AppError::EventGone
        | AppError::ServerNotConfirmed
        | AppError::MailServerNotConfirmed => error.to_string(),
        AppError::Address(_) => "Adressfehler".to_string(),
        AppError::Smtp(e) => error_text_for_log(&e.to_string()),
        AppError::Other(text) => error_text_for_log(text),
    }
}

/// Wie [`error_for_log`] für Fehler, die nur noch als Text vorliegen. Die
/// Ausgabe besteht allein aus festen Bezeichnungen und Ziffern. Die Zeile sollte
/// damit enden: der Redaktor schneidet hinter manchen davon ab.
pub(crate) fn error_text_for_log(text: &str) -> String {
    if let Some(status) = status_in(text) {
        return status;
    }
    // lettre stellt die Fehlerart an den Anfang.
    const SMTP_KINDS: [&str; 6] = [
        "response error",
        "internal client error",
        "network error",
        "Connection error",
        "tls error",
        "transport has been shut down",
    ];
    if let Some(kind) = SMTP_KINDS.iter().find(|kind| text.starts_with(**kind)) {
        return (*kind).to_string();
    }
    /// (Erkennungsmerkmal, Bezeichnung im Log)
    const KNOWN: &[(&str, &str)] = &[
        (
            "CalDAV-XML konnte nicht geparst werden",
            "CalDAV-XML konnte nicht geparst werden",
        ),
        (
            "XML-Fehler beim Parsen des Principal",
            "XML-Fehler beim Parsen des Principal",
        ),
        (
            "XML-Fehler beim Parsen der Calendar-Home",
            "XML-Fehler beim Parsen der Calendar-Home",
        ),
        (
            "CalDAV-Anfrage fehlgeschlagen",
            "CalDAV-Anfrage fehlgeschlagen",
        ),
        ("CalDAV PUT fehlgeschlagen", "CalDAV PUT fehlgeschlagen"),
        (
            "CalDAV PUT retry fehlgeschlagen",
            "CalDAV PUT fehlgeschlagen",
        ),
        (
            "CalDAV DELETE fehlgeschlagen",
            "CalDAV DELETE fehlgeschlagen",
        ),
        (
            "CalDAV DELETE retry fehlgeschlagen",
            "CalDAV DELETE fehlgeschlagen",
        ),
        ("HTTP-Client-Fehler", "HTTP-Client-Fehler"),
        ("DB-Fehler: ", "Datenbankfehler"),
        (
            "Antwort konnte nicht gelesen werden",
            "Antwort nicht lesbar",
        ),
        ("Antwort überschreitet das Größenlimit", "Antwort zu groß"),
        (
            "ICS-Parse-Task fehlgeschlagen",
            "ICS-Parse-Task fehlgeschlagen",
        ),
        ("App-Passwort ungültig", "App-Passwort ungültig (401)"),
        (
            "Passwort ist auf diesem Rechner nicht lesbar",
            "gespeichertes Passwort nicht lesbar",
        ),
        ("SMTP-Passwort ist erforderlich", "SMTP-Passwort fehlt"),
        ("SMTP-Host ist", "SMTP-Host fehlt"),
        (
            "Unbekannte SMTP-Verschlüsselung",
            "unbekannte SMTP-Verschlüsselung",
        ),
        (
            "Die Adresse gehört nicht zum verbundenen Kalenderserver",
            "Adresse außerhalb des Kalenderservers",
        ),
        ("Unsichere CalDAV-URL", "unsichere Adresse (kein HTTPS)"),
        (
            "Unsicheres Discovery-Ziel",
            "unsichere Adresse (kein HTTPS)",
        ),
        ("Ungültige CalDAV-URL", "ungültige CalDAV-Adresse"),
        ("Ungültige CalDAV-Adresse", "ungültige CalDAV-Adresse"),
        ("Address parse error", "Adressfehler"),
        ("Email build error", "Fehler beim E-Mail-Aufbau"),
        // Die Meldungen aus `mail::MailFailure`.
        (
            "Der Mailserver hat nicht innerhalb von",
            "Mailserver hat nicht rechtzeitig geantwortet",
        ),
        (
            "Zeitüberschreitung beim Senden",
            "Zeitüberschreitung beim Senden",
        ),
        (
            "Nicht gesendet, weil der Mailserver",
            "nicht gesendet, Mailserver antwortete zuvor nicht",
        ),
        (
            "Der Mailserver hat den Verbindungstest nicht bestätigt",
            "Verbindungstest nicht bestätigt",
        ),
    ];
    match KNOWN.iter().find(|(marker, _)| text.contains(marker)) {
        Some((_, label)) => (*label).to_string(),
        None => format!("Sonstiger Fehler ({} Zeichen)", text.chars().count()),
    }
}

/// HTTP- oder SMTP-Statuscode in einem Fehlertext, samt Fehlerart.
fn status_in(text: &str) -> Option<String> {
    let digits = |code: &&str| code.len() == 3 && code.bytes().all(|b| b.is_ascii_digit());
    for prefix in ["CalDAV-Fehler", "CalDAV PUT-Fehler", "CalDAV DELETE-Fehler"] {
        for (at, _) in text.match_indices(prefix) {
            let rest = &text[at + prefix.len()..];
            let rest = rest.strip_prefix(" nach Retry").unwrap_or(rest);
            let rest = rest.strip_prefix(':').unwrap_or(rest);
            let code = rest.strip_prefix(' ').and_then(|r| r.get(..3));
            if let Some(code) = code.filter(digits) {
                return Some(format!("{prefix} {code}"));
            }
        }
    }
    ["permanent error (", "transient error ("]
        .into_iter()
        .find_map(|prefix| {
            let (_, rest) = text.split_once(prefix)?;
            let code = rest.split_once(')').map(|(code, _)| code).filter(digits)?;
            Some(format!("{prefix}{code})"))
        })
}

/// Level für `bandcal_lib`: im Release Info, im Debug-Build Debug.
pub(crate) fn app_level(debug_build: bool) -> log::LevelFilter {
    if debug_build {
        log::LevelFilter::Debug
    } else {
        log::LevelFilter::Info
    }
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

/// Öffnet das Log unter `data_dir/logs` und räumt erst danach die alten Logs
/// in `exe_dir` weg. Der Ordner steht auch bei einem Fehler in `log_dir_slot`,
/// damit die Dialoge den richtigen Ort nennen (D-16).
///
/// Setzt keinen globalen Logger und fasst nur die übergebenen Ordner an.
pub(crate) fn open_app_log(
    data_dir: &Path,
    exe_dir: &Path,
    log_dir_slot: &OnceLock<PathBuf>,
) -> Result<fern::Dispatch, String> {
    let log_dir = log_dir_in(data_dir);
    // Nur der erste Aufruf zählt; im Betrieb gibt es genau einen.
    let _ = log_dir_slot.set(log_dir.clone());
    let log_path = log_dir.join(LOG_NAME);
    let failed = |e: std::io::Error| {
        format!(
            "Log-Datei konnte nicht geöffnet werden: {} (Pfad: {})",
            e,
            log_path.display()
        )
    };

    fs::create_dir_all(&log_dir).map_err(failed)?;
    rotate_if_needed(&log_path);
    let log_file = fern::log_file(&log_path).map_err(failed)?;

    if !same_directory(exe_dir, &log_dir) {
        remove_legacy_logs(exe_dir);
    }

    Ok(log_dispatch(app_level(cfg!(debug_assertions)), log_file))
}

/// Initialize the logging system.
///
/// - Writes to `logs/bandcal.log` in the app data directory of `identifier`
///   (append mode).
/// - In debug builds, also writes to stdout.
/// - Filters: `bandcal_lib` at INFO (debug builds: DEBUG), everything else WARN.
/// - Format: `[YYYY-MM-DD HH:MM:SS][LEVEL][module] message`
///
/// Returns `Ok(())` on success.  On failure, returns an error string
/// so `lib.rs` can `eprintln!` it without crashing.
pub fn init_logging(identifier: &str) -> Result<(), String> {
    let data_dir = data_directory(identifier)
        .ok_or_else(|| "App-Datenordner konnte nicht ermittelt werden".to_string())?;
    // Ohne EXE-Ordner nichts löschen: der Log-Ordner selbst zählt als „gleich“.
    let exe_dir = exe_directory().unwrap_or_else(|| log_dir_in(&data_dir));

    #[cfg_attr(not(debug_assertions), allow(unused_mut))]
    let mut dispatch = open_app_log(&data_dir, &exe_dir, &LOG_DIR)?;

    // In debug builds, also log to stdout
    #[cfg(debug_assertions)]
    {
        dispatch = dispatch.chain(std::io::stdout());
    }

    dispatch
        .apply()
        .map_err(|e| format!("Logging konnte nicht initialisiert werden: {}", e))?;

    log::info!(
        "BandCal gestartet -- Log-Datei: {}",
        log_directory().join(LOG_NAME).display()
    );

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
        /// Der Formattext mit Anführungszeichen, leer ohne Literal.
        pub format: String,
        /// Argumente hinter dem Formattext, ohne Kommentare.
        pub args: Vec<String>,
        /// Im Formattext genannte Variablen (`{name}`, `{name:?}`).
        pub inline: Vec<String>,
    }

    /// Alle Log-Aufrufe (`log::info!`, `info!`, `log!`, …) außerhalb von
    /// Testmodulen und Kommentaren.
    pub(crate) fn calls(source: &str) -> Vec<LogCall> {
        let source: Vec<char> = source.replace("\r\n", "\n").chars().collect();
        let (mut code, mut plain) = mask(&source);
        blank_test_modules(&mut code, &mut plain);

        let mut calls = Vec::new();
        for LogMacro {
            start,
            level,
            open,
            close,
        } in log_macros(&code)
        {
            // Argumente an den Kommas der obersten Ebene trennen.
            let mut parts = Vec::new();
            let mut depth = 0usize;
            let mut from = open + 1;
            for (i, c) in code.iter().enumerate().take(close).skip(open + 1) {
                match c {
                    '(' | '[' | '{' => depth += 1,
                    ')' | ']' | '}' => depth = depth.saturating_sub(1),
                    ',' if depth == 0 => {
                        parts.push((from, i));
                        from = i + 1;
                    }
                    _ => {}
                }
            }
            parts.push((from, close));
            let mut parts: Vec<String> = parts
                .into_iter()
                .map(|(from, to)| plain[from..to].iter().collect::<String>())
                .map(|part| part.trim().to_string())
                .filter(|part| !part.is_empty())
                .collect();
            if parts.first().is_some_and(|p| p.starts_with("target:")) {
                parts.remove(0);
            }
            // `log!` nennt vor dem Formattext das Level.
            if level == "log" && !parts.is_empty() {
                parts.remove(0);
            }
            // Ohne Formatliteral (`concat!` u. a.) zählt alles als Argument.
            let literal = parts
                .first()
                .is_some_and(|p| p.starts_with('"') || p.starts_with("r\"") || p.starts_with("r#"));
            let format = if literal {
                parts.remove(0)
            } else {
                String::new()
            };
            let inline = inline_names(&format);
            calls.push(LogCall {
                line: code[..start].iter().filter(|c| **c == '\n').count() + 1,
                level,
                format,
                args: parts,
                inline,
            });
        }
        calls
    }

    /// Fundstelle eines Log-Makros: Beginn samt `log::` und das Klammerpaar.
    struct LogMacro {
        start: usize,
        level: &'static str,
        open: usize,
        close: usize,
    }

    /// Alle Log-Makros in maskiertem Quelltext (siehe [`mask`]).
    fn log_macros(code: &[char]) -> Vec<LogMacro> {
        let mut found = Vec::new();
        for start in 0..code.len() {
            if start > 0 && is_ident(code[start - 1]) {
                continue;
            }
            // Mit Präfix `log::` oder nackt (nach `use log::…`). Hinter einem
            // anderen Pfad (`tracing::info!`) ist es ein anderes Makro.
            let name_at = if starts_at(code, start, "log::") {
                start + 5
            } else if start > 0 && code[start - 1] == ':' {
                continue;
            } else {
                start
            };
            let Some((level, after)) = ["error", "warn", "info", "debug", "trace", "log"]
                .into_iter()
                .find_map(|level| {
                    let bang = name_at + level.len();
                    (starts_at(code, name_at, level) && starts_at(code, bang, "!"))
                        .then_some((level, bang + 1))
                })
            else {
                continue;
            };
            let open = skip_space(code, after);
            if !matches!(code.get(open), Some('(' | '[' | '{')) {
                continue;
            }
            found.push(LogMacro {
                start,
                level,
                open,
                close: closing(code, open),
            });
        }
        found
    }

    /// Ein Zeichenkettenliteral im Produktionsteil, nicht in Log-Aufrufen.
    #[derive(Debug)]
    pub(crate) struct Literal {
        /// Zeile, in der das Literal beginnt.
        pub line: usize,
        /// Quelltext zwischen den Anführungszeichen, ohne `\`-Fortsetzungen.
        pub text: String,
    }

    /// Alle Literale außerhalb von Kommentaren, Testmodulen und Log-Aufrufen.
    pub(crate) fn literals(source: &str) -> Vec<Literal> {
        let source: Vec<char> = source.replace("\r\n", "\n").chars().collect();
        let (mut code, mut plain) = mask(&source);
        blank_test_modules(&mut code, &mut plain);
        let logs = log_macros(&code);

        // In `code` sind Kommentare und Literalinhalte leer: jedes übrige
        // Anführungszeichen öffnet oder schließt ein Literal.
        let mut quotes = (0..code.len()).filter(|&i| code[i] == '"');
        let mut found = Vec::new();
        let (mut line, mut counted) = (1, 0);
        while let (Some(open), Some(close)) = (quotes.next(), quotes.next()) {
            line += code[counted..open].iter().filter(|c| **c == '\n').count();
            counted = open;
            if logs.iter().any(|log| log.start < open && open < log.close) {
                continue;
            }
            let body = &plain[open + 1..close];
            let raw = code[..open].iter().rev().find(|c| **c != '#') == Some(&'r');
            let text = if raw {
                body.iter().collect()
            } else {
                join_continuations(body)
            };
            found.push(Literal { line, text });
        }
        found
    }

    /// `\` am Zeilenende schluckt wie in Rust den Umbruch und die Einrückung.
    fn join_continuations(body: &[char]) -> String {
        let mut text = String::new();
        let mut chars = body.iter().copied().peekable();
        while let Some(c) = chars.next() {
            if c != '\\' {
                text.push(c);
            } else if chars.next_if_eq(&'\n').is_some() {
                while chars.next_if(|c| c.is_whitespace()).is_some() {}
            } else {
                text.push(c);
                text.extend(chars.next());
            }
        }
        text
    }

    /// Umschreibungen und Wörter aus `umlaut-guard.json` je Literal (D-32).
    pub(crate) fn umlaut_hits(source: &str) -> Vec<(usize, String)> {
        let guard: serde_json::Value =
            serde_json::from_str(include_str!("../../umlaut-guard.json"))
                .expect("umlaut-guard.json");
        let list = |pointer: &str| -> Vec<&str> {
            guard
                .pointer(pointer)
                .and_then(|value| value.as_array())
                .expect("Liste in umlaut-guard.json")
                .iter()
                .map(|value| value.as_str().expect("Zeichenkette"))
                .collect()
        };
        let words = list("/words");
        let exact = list("/allow/exact");
        let prefix = list("/allow/prefix");

        let mut hits = Vec::new();
        for literal in literals(source) {
            // Escapes trennen Wörter: in `\nfur` steht „fur“, nicht „nfur“.
            let mut text = String::new();
            let mut chars = literal.text.chars();
            while let Some(c) = chars.next() {
                if c == '\\' {
                    chars.next();
                    text.push(' ');
                } else {
                    text.push(c);
                }
            }
            for word in text.split(|c: char| !(c.is_ascii_alphabetic() || "ÄÖÜäöüß".contains(c)))
            {
                let lower = word.to_lowercase();
                let allowed =
                    exact.contains(&lower.as_str()) || prefix.iter().any(|p| lower.starts_with(p));
                if words.contains(&word) || (!allowed && is_transcribed(&lower)) {
                    hits.push((literal.line, word.to_string()));
                }
            }
        }
        hits
    }

    /// `ae`, `oe` oder `ue`; `ue` nach Vokal oder q ist gewöhnliches Deutsch
    /// („neue“, „Quelle“).
    fn is_transcribed(lower: &str) -> bool {
        let chars: Vec<char> = lower.chars().collect();
        chars.windows(2).enumerate().any(|(at, pair)| match pair {
            ['a' | 'o', 'e'] => true,
            ['u', 'e'] => at == 0 || !"aeiouäöüq".contains(chars[at - 1]),
            _ => false,
        })
    }

    fn is_ident(c: char) -> bool {
        c.is_alphanumeric() || c == '_'
    }

    fn starts_at(code: &[char], at: usize, needle: &str) -> bool {
        needle
            .chars()
            .enumerate()
            .all(|(k, c)| code.get(at + k) == Some(&c))
    }

    fn skip_space(code: &[char], mut at: usize) -> usize {
        while code.get(at).is_some_and(|c| c.is_whitespace()) {
            at += 1;
        }
        at
    }

    /// Position der Klammer, die die Klammer bei `open` schließt.
    fn closing(code: &[char], open: usize) -> usize {
        let mut depth = 0usize;
        for (i, c) in code.iter().enumerate().skip(open) {
            match c {
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return i;
                    }
                }
                _ => {}
            }
        }
        code.len()
    }

    /// Liefert den Quelltext zweimal mit gleichen Positionen: einmal ohne
    /// Kommentare und Literalinhalte (zum Suchen), einmal nur ohne Kommentare.
    fn mask(src: &[char]) -> (Vec<char>, Vec<char>) {
        let mut code = src.to_vec();
        let mut plain = src.to_vec();
        let at = |i: usize| src.get(i).copied();
        let find = |from: usize, c: char| {
            (from..src.len())
                .find(|&i| src[i] == c)
                .unwrap_or(src.len())
        };
        let blank = |target: &mut [char], from: usize, to: usize| {
            let to = to.min(target.len());
            for c in &mut target[from.min(to)..to] {
                if *c != '\n' {
                    *c = ' ';
                }
            }
        };
        let mut i = 0;
        while i < src.len() {
            match src[i] {
                '/' if at(i + 1) == Some('/') => {
                    let end = find(i, '\n');
                    blank(&mut code, i, end);
                    blank(&mut plain, i, end);
                    i = end;
                }
                '/' if at(i + 1) == Some('*') => {
                    let mut depth = 1;
                    let mut end = i + 2;
                    while end < src.len() && depth > 0 {
                        if src[end] == '*' && at(end + 1) == Some('/') {
                            depth -= 1;
                            end += 2;
                        } else if src[end] == '/' && at(end + 1) == Some('*') {
                            depth += 1;
                            end += 2;
                        } else {
                            end += 1;
                        }
                    }
                    blank(&mut code, i, end);
                    blank(&mut plain, i, end);
                    i = end;
                }
                // Rohtext: r"…", r#"…"#, br"…"
                'r' if i == 0
                    || !is_ident(src[i - 1])
                    || (src[i - 1] == 'b' && (i < 2 || !is_ident(src[i - 2]))) =>
                {
                    let mut quote = i + 1;
                    while at(quote) == Some('#') {
                        quote += 1;
                    }
                    if at(quote) != Some('"') {
                        i += 1;
                        continue;
                    }
                    let hashes = quote - i - 1;
                    let end = (quote + 1..src.len())
                        .find(|&k| src[k] == '"' && (1..=hashes).all(|n| at(k + n) == Some('#')))
                        .unwrap_or(src.len());
                    blank(&mut code, quote + 1, end);
                    i = end + 1 + hashes;
                }
                '"' => {
                    let mut end = i + 1;
                    while end < src.len() && src[end] != '"' {
                        end += if src[end] == '\\' { 2 } else { 1 };
                    }
                    blank(&mut code, i + 1, end);
                    i = end + 1;
                }
                // Zeichenliteral; alles andere mit `'` ist eine Lifetime.
                '\'' if at(i + 1) == Some('\\') => {
                    let end = find(i + 3, '\'');
                    blank(&mut code, i + 1, end);
                    i = end + 1;
                }
                '\'' if at(i + 2) == Some('\'') => {
                    blank(&mut code, i + 1, i + 2);
                    i += 3;
                }
                _ => i += 1,
            }
        }
        (code, plain)
    }

    /// Entfernt `#[cfg(test)] mod … { … }`, wo immer es steht. Einzelne
    /// Test-Helfer mit `#[cfg(test)]` bleiben unberührt.
    fn blank_test_modules(code: &mut [char], plain: &mut [char]) {
        const MARKER: &str = "#[cfg(test)]";
        for start in 0..code.len() {
            if !starts_at(code, start, MARKER) {
                continue;
            }
            let mut at = skip_space(code, start + MARKER.len());
            while starts_at(code, at, "#[") {
                at = skip_space(code, closing(code, at + 1) + 1);
            }
            if starts_at(code, at, "pub") {
                at = skip_space(code, at + 3);
                if code.get(at) == Some(&'(') {
                    at = skip_space(code, closing(code, at) + 1);
                }
            }
            if !starts_at(code, at, "mod ") {
                continue;
            }
            at = skip_space(code, at + 4);
            while code.get(at).is_some_and(|c| is_ident(*c)) {
                at += 1;
            }
            at = skip_space(code, at);
            if code.get(at) != Some(&'{') {
                continue;
            }
            let end = (closing(code, at) + 1).min(code.len());
            for i in start..end {
                if code[i] != '\n' {
                    code[i] = ' ';
                    plain[i] = ' ';
                }
            }
        }
    }

    fn inline_names(literal: &str) -> Vec<String> {
        let mut names = Vec::new();
        let mut chars = literal.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '{' || chars.next_if_eq(&'{').is_some() {
                continue;
            }
            let mut name = String::new();
            while let Some(c) = chars.next_if(|c| is_ident(*c)) {
                name.push(c);
            }
            if name.starts_with(|c: char| c.is_alphabetic() || c == '_') {
                names.push(name);
            }
        }
        names
    }

    const CHILD_ENV: &str = "BANDCAL_LOG_SCAN_FILE";

    /// Im Kindprozess von [`run_in_child`]: setzt den globalen Logger mit dem
    /// Release-Dispatch auf dessen Temp-Datei und liefert `true`.
    pub(crate) fn child_logger() -> bool {
        let Some(path) = std::env::var_os(CHILD_ENV) else {
            return false;
        };
        let file = fern::log_file(path).expect("Log-Datei im Kindprozess");
        super::log_dispatch(super::app_level(false), file)
            .apply()
            .expect("globaler Logger im Kindprozess");
        true
    }

    /// Startet den Test `testname` (Pfad ohne Crate-Namen) allein in einem
    /// Kindprozess und liefert, was er dort ins Log geschrieben hat. Der Test
    /// muss mit `if child_logger() { …; return; }` beginnen.
    pub(crate) fn run_in_child(testname: &str, env: &[(&str, &str)]) -> String {
        assert!(
            std::env::var_os(CHILD_ENV).is_none(),
            "run_in_child im Kindprozess: child_logger() fehlt im Test"
        );
        let dir = TempDir::new("logscan");
        let log = dir.path().join("child.log");
        let output = std::process::Command::new(std::env::current_exe().expect("Test-EXE"))
            .args([testname, "--exact", "--test-threads=1"])
            .env(CHILD_ENV, &log)
            .envs(env.iter().copied())
            .output()
            .expect("Kindprozess");
        let stdout = String::from_utf8_lossy(&output.stdout);
        // Ein falscher Name liefert „0 tests“ mit Exit 0 und ein leeres Log.
        assert!(
            output.status.success() && stdout.contains("test result: ok. 1 passed"),
            "im Kindprozess muss genau ein Test bestehen ({testname}):\n{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        std::fs::read_to_string(&log).expect("der Kindprozess hat child_logger() nicht aufgerufen")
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
            // unkodiertes `/` im Passwort: sonst wären Name und Zahl Host und Port
            ("https://user:12/34@h.example/t", "[Adresse]"),
            ("https://user:443/x@h.example", "[Adresse]"),
            ("https://u:p@h.example/x@y", "https://h.example/…"),
            ("https://[::1]/x@y", "https://[::1]/…"),
            // serverrelative Pfade
            (
                "CalDAV DELETE /1234/calendars/privat/ fertig",
                "CalDAV DELETE [Pfad] fertig",
            ),
            (
                r#"href=Some("/1234/calendars/privat/")"#,
                r#"href=Some("[Pfad]")"#,
            ),
            (
                "<d:href>/1234/calendars/privat/</d:href>",
                "<d:href>[Pfad]>",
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

    /// Daten- und EXE-Ordner eines Starts in einem Temp-Ordner.
    struct Start {
        _dir: TempDir,
        data: PathBuf,
        exe: PathBuf,
        slot: OnceLock<PathBuf>,
    }

    impl Start {
        fn new() -> Self {
            let dir = TempDir::new("start");
            let data = dir.path().join("daten");
            let exe = dir.path().join("programm");
            fs::create_dir_all(&exe).unwrap();
            Start {
                _dir: dir,
                data,
                exe,
                slot: OnceLock::new(),
            }
        }

        fn open(&self) -> Result<fern::Dispatch, String> {
            open_app_log(&self.data, &self.exe, &self.slot)
        }

        fn logs(&self) -> PathBuf {
            self.data.join("logs")
        }

        fn write_legacy(&self, names: &[&str]) {
            for name in names {
                fs::write(self.exe.join(name), "alt").unwrap();
            }
        }

        fn exe_entries(&self) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(&self.exe)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    const LEGACY: [&str; 2] = ["bandcal.log", "bandcal.log.old"];

    #[test]
    fn sec08_log_goes_to_app_data_logs() {
        let start = Start::new();
        let (_, logger) = start.open().expect("Log öffnen").into_log();
        emit(
            &*logger,
            log::Level::Error,
            "bandcal_lib::test",
            "erste Zeile",
        );
        logger.flush();
        drop(logger);

        let log = start.logs().join("bandcal.log");
        assert_eq!(start.slot.get(), Some(&start.logs()));
        assert!(fs::read_to_string(&log).unwrap().contains("erste Zeile"));

        let size = MAX_LOG_SIZE as usize + 1;
        fs::write(&log, vec![b'x'; size]).unwrap();
        drop(start.open().expect("zweiter Start"));
        let old = start.logs().join("bandcal.log.old");
        assert_eq!(fs::metadata(old).unwrap().len(), size as u64);
        assert_eq!(fs::metadata(&log).unwrap().len(), 0);
    }

    #[test]
    fn sec08_legacy_logs_removed_after_open() {
        let start = Start::new();
        start.write_legacy(&LEGACY);
        start.write_legacy(&["bandcal.log.bak", "bandcal.sqlite"]);
        drop(start.open().expect("Log öffnen"));
        assert_eq!(start.exe_entries(), ["bandcal.log.bak", "bandcal.sqlite"]);

        // Ein Ordner mit dem alten Namen bleibt samt Inhalt.
        let start = Start::new();
        let folder = start.exe.join("bandcal.log");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("inhalt.txt"), "bleibt").unwrap();
        start.write_legacy(&["bandcal.log.old"]);
        drop(start.open().expect("Log öffnen"));
        assert_eq!(start.exe_entries(), ["bandcal.log"]);
        assert!(folder.join("inhalt.txt").is_file());

        // Alter und neuer Ordner gleich (auch anders geschrieben): nichts löschen.
        let start = Start::new();
        fs::create_dir_all(start.logs()).unwrap();
        fs::write(start.logs().join("bandcal.log.old"), "alt").unwrap();
        let same = start.logs().join("..").join("logs");
        drop(open_app_log(&start.data, &same, &start.slot).expect("Log öffnen"));
        for name in LEGACY {
            assert!(start.logs().join(name).is_file(), "{name} fehlt");
        }
    }

    #[test]
    fn sec08_legacy_logs_stay_when_new_log_fails() {
        // Der Ordner lässt sich nicht anlegen: an seiner Stelle liegt eine Datei.
        let start = Start::new();
        start.write_legacy(&LEGACY);
        fs::create_dir_all(&start.data).unwrap();
        fs::write(start.logs(), "keine Ordner").unwrap();
        assert!(start.open().is_err());
        assert_eq!(start.exe_entries(), LEGACY);
        assert_eq!(start.slot.get(), Some(&start.logs()));

        // Der Ordner steht, aber die Datei lässt sich nicht öffnen.
        let start = Start::new();
        start.write_legacy(&LEGACY);
        fs::create_dir_all(start.logs().join("bandcal.log")).unwrap();
        assert!(start.open().is_err());
        assert_eq!(start.exe_entries(), LEGACY);
        assert_eq!(start.slot.get(), Some(&start.logs()));
    }

    #[cfg(windows)]
    #[test]
    fn sec08_locked_legacy_log_is_no_error() {
        use std::os::windows::fs::OpenOptionsExt;
        const SHARE_READ_WRITE: u32 = 0x1 | 0x2; // ohne FILE_SHARE_DELETE

        let start = Start::new();
        start.write_legacy(&LEGACY);
        let _lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(SHARE_READ_WRITE)
            .open(start.exe.join("bandcal.log"))
            .unwrap();
        assert!(start.open().is_ok());
        // Das gesperrte bleibt, das andere verschwindet trotzdem.
        assert_eq!(start.exe_entries(), ["bandcal.log"]);
    }

    #[test]
    fn sec08_directory_matches_tauri() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let identifier = config["identifier"].as_str().expect("Kennung");
        assert_eq!(
            data_directory(identifier).map(|dir| log_dir_in(&dir)),
            dirs::data_dir().map(|dir| dir.join(identifier).join("logs"))
        );
    }

    /// Adressen mit Leerzeichen: Was hinter dem Leerzeichen noch nach Adresse
    /// aussieht, fällt weg. Lokale Pfade und Zähler bleiben.
    #[test]
    fn sec08_redact_address_with_spaces() {
        let cases: &[(&str, &str)] = &[
            (
                "https://h.example/privat kalender/token123.ics?key=abc",
                "https://h.example/…",
            ),
            (
                "Abruf https://h.example/privat kalender/token123.ics?key=abc fehlgeschlagen",
                "Abruf https://h.example/… fehlgeschlagen",
            ),
            (
                "Abruf https://h.example/a mein privat kalender/token123.ics",
                "Abruf https://h.example/… mein privat",
            ),
            (
                "(https://h.example/privat kalender/token123.ics): Timeout",
                "(https://h.example/…): Timeout",
            ),
            (
                "https://h.example/privat  kalender/token123.ics",
                "https://h.example/…",
            ),
            (
                "https://h.example/a ?key=abc x&y token123=1",
                "https://h.example/…",
            ),
            ("kaputt https://u:p@[x/ mein/token123", "kaputt [Adresse]"),
            (
                "DELETE /1234/calendars/mein privat/token123.ics fertig",
                "DELETE [Pfad] fertig",
            ),
            (
                "https://h.example/x nach D:/Daten/a.ics und (D:\\Daten\\b.ics) 12/2026 1/2",
                "https://h.example/… nach D:/Daten/a.ics und (D:\\Daten\\b.ics) 12/2026 1/2",
            ),
            (
                "https://h.example/x nach %USERPROFILE%/AppData",
                "https://h.example/… nach %USERPROFILE%/AppData",
            ),
            // Im Zweifel verdecken.
            ("https://h.example/x und/oder", "https://h.example/…"),
            // Ohne Adresse davor bleibt alles stehen.
            (
                "12/2026 und/oder a=b & c? D:\\x D:/y",
                "12/2026 und/oder a=b & c? D:\\x D:/y",
            ),
        ];
        for (input, expected) in cases {
            let got = redact_with_home(input, None);
            assert_eq!(got, *expected, "Eingabe: {input}");
            assert_eq!(redact_with_home(&got, None), got, "zweiter Lauf: {input}");
        }
    }

    #[test]
    fn sec08_log_scan_finds_bare_and_generic_macros() {
        let source = r##"use log::{info, warn};
fn a() {
    info!("eins {name}");
    warn!(target: "x", "zwei {}", start_url);
    log::log!(log::Level::Warn, "drei {location}");
    log::log!(target: "x", level, "vier {}", body);
    ::log::error!("fuenf {}", feed_url);
    my_info!("nicht {}", x);
    tracing::debug!("nicht {}", y);
    eprintln!("nicht {}", z);
}
"##;
        let calls = log_scan::calls(source);
        let found: Vec<_> = calls
            .iter()
            .map(|c| (c.line, c.level, c.args.join(","), c.inline.join(",")))
            .collect();
        let expected = [
            (3, "info", "", "name"),
            (4, "warn", "start_url", ""),
            (5, "log", "", "location"),
            (6, "log", "body", ""),
            (7, "error", "feed_url", ""),
        ]
        .map(|(line, level, args, inline)| (line, level, args.to_string(), inline.to_string()));
        assert_eq!(found, expected);
    }

    // ----- Übergreifende Prüfung aller Log-Aufrufe (D-14, D-15) -----

    /// Namen, deren Wert Persönliches oder Fremdes trägt: die Listen aus den
    /// Plänen 11-06 und 11-11, ergänzt um Versand und Einstellungen.
    const BANNED: &[&str] = &[
        "absolute_url",
        "address",
        "body",
        "calendar_home_url",
        "calendar_name",
        "calendar_path",
        "calendar_url",
        "caldav_url",
        "current_data",
        "current_href",
        "data",
        "description",
        "detail",
        "entity",
        "foreign_host",
        "html",
        "href",
        "href_val",
        "ics",
        "ics_body",
        "ics_data",
        "ident",
        "initials",
        "initials_map",
        "label",
        "location",
        "member_names",
        "members",
        "message",
        "msg",
        "name",
        "names",
        "normalized",
        "normalized_url",
        "password",
        "plain",
        "principal_path",
        "raw",
        "reason",
        "request",
        "resource_url",
        "response",
        "secret",
        "skipped",
        "subject",
        "summary",
        "text",
        "title",
        "to",
        "token",
        "url",
        "user",
        "username",
    ];
    /// Diese Wortteile verraten den Inhalt auch in zusammengesetzten Namen
    /// (`event_title`, `member_email`, `start_url`, `feed_url`).
    const BANNED_PARTS: &[&str] = &[
        "address",
        "body",
        "email",
        "emails",
        "errors",
        "href",
        "initials",
        "location",
        "name",
        "names",
        "password",
        "recipient",
        "request",
        "response",
        "summary",
        "title",
        "url",
        "urls",
        "user",
        "username",
    ];
    /// Ganze Datensätze, verboten nur als alleiniges Argument (`{member:?}`).
    const BANNED_RECORDS: &[&str] = &["config", "event", "feed", "member", "row", "settings"];

    fn is_word(c: char) -> bool {
        c.is_alphanumeric() || c == '_'
    }

    fn is_banned(name: &str) -> bool {
        let lower = name.to_ascii_lowercase();
        BANNED.contains(&lower.as_str()) || lower.split('_').any(|p| BANNED_PARTS.contains(&p))
    }

    /// Ein Argument ohne Zeichenketten; die darin per `{x}` genannten Variablen
    /// bleiben als Wörter stehen (`format!("{title}")`).
    fn without_literals(arg: &str) -> String {
        let mut code = String::new();
        let mut chars = arg.chars();
        while let Some(c) = chars.next() {
            if c != '"' {
                code.push(c);
                continue;
            }
            let mut literal = String::new();
            while let Some(inner) = chars.next() {
                match inner {
                    '\\' => {
                        chars.next();
                    }
                    '"' => break,
                    _ => literal.push(inner),
                }
            }
            code.push(' ');
            for piece in literal.replace("{{", " ").split('{').skip(1) {
                code.extend(piece.chars().take_while(|c| is_word(*c)));
                code.push(' ');
            }
        }
        code
    }

    /// Verbotene Namen eines Arguments. `x.len()` ist eine Zahl;
    /// `url_for_log(…)` erlaubt nur Adressvariablen.
    fn banned_in_arg(arg: &str) -> Vec<String> {
        let mut code = without_literals(arg);
        while let Some(at) = code.find(".len()") {
            let start = code[..at]
                .char_indices()
                .rev()
                .find(|(_, c)| !is_word(*c))
                .map_or(0, |(i, c)| i + c.len_utf8());
            code.replace_range(start..at + ".len()".len(), " ");
        }
        let mut found = Vec::new();
        while let Some(at) = code.find("url_for_log(") {
            let mut depth = 0usize;
            let mut end = code.len();
            for (i, c) in code[at..].char_indices() {
                if c == '(' {
                    depth += 1;
                } else if c == ')' {
                    depth -= 1;
                    if depth == 0 {
                        end = at + i + 1;
                        break;
                    }
                }
            }
            let inside = code[at + "url_for_log".len()..end].to_string();
            found.extend(
                inside
                    .split(|c: char| !is_word(c))
                    .filter(|word| is_banned(word))
                    .filter(|word| !(word.contains("url") || word.starts_with("normalized")))
                    .map(str::to_string),
            );
            code.replace_range(at..end, " ");
        }
        // `member.clone()` und `self.settings` sind derselbe ganze Datensatz.
        let mut bare = code.trim().trim_start_matches(['&', '*']);
        while let Some(rest) = [".clone()", ".as_ref()", ".to_owned()", ".as_deref()"]
            .into_iter()
            .find_map(|suffix| bare.strip_suffix(suffix))
        {
            bare = rest;
        }
        let bare = bare.rsplit('.').next().unwrap_or(bare);
        if BANNED_RECORDS.contains(&bare) {
            found.push(bare.to_string());
        }
        found.extend(
            code.split(|c: char| !is_word(c))
                .filter(|word| is_banned(word))
                .map(str::to_string),
        );
        found
    }

    /// `(Zeile, Name, Formattext)` je verbotenem Namen in einem Log-Aufruf.
    fn violations(source: &str) -> Vec<(usize, String, String)> {
        let mut found = Vec::new();
        for call in log_scan::calls(source) {
            let mut names: Vec<String> = call
                .inline
                .iter()
                .filter(|n| is_banned(n) || BANNED_RECORDS.contains(&n.as_str()))
                .cloned()
                .collect();
            for arg in &call.args {
                names.extend(banned_in_arg(arg));
            }
            names.sort();
            names.dedup();
            found.extend(
                names
                    .into_iter()
                    .map(|name| (call.line, name, call.format.clone())),
            );
        }
        found
    }

    /// Ausnahmen: Datei, Funktion, Name, Stück des Formattexts, Begründung. Jede
    /// gilt für genau eine Zeile und muss noch gebraucht werden.
    const EXCEPTIONS: &[(&str, &str, &str, &str, &str)] = &[
        (
            "caldav/client.rs",
            "caldav_request",
            "without_url",
            "CalDAV-Anfrage fehlgeschlagen",
            "Methode, die die Adresse aus dem reqwest-Fehler entfernt",
        ),
        (
            "commands/mail.rs",
            "partition_recipients",
            "msg",
            "Duplikat-Pruefung",
            "eigener Satz mit dem Datenbankfehler aus `guard_decision`",
        ),
        (
            "commands/mail.rs",
            "send_invitation_core",
            "msg",
            "Update-Pruefung",
            "eigener Satz mit dem Datenbankfehler",
        ),
        (
            "commands/mail.rs",
            "send_invitation_core",
            "skipped",
            "E-Mail-Einladung senden",
            "Anzahl",
        ),
        (
            "commands/settings.rs",
            "factory_reset",
            "message",
            "Factory-Reset",
            "eigene Meldung mit Ordnerpfad und Dateisystemfehler",
        ),
        (
            "commands/settings.rs",
            "restart_after_post_close_failure",
            "message",
            "\"{}\"",
            "eigene Meldung nach geschlossenem Pool (Pfade, Datei- und DB-Fehler)",
        ),
        (
            "commands/sync.rs",
            "full_sync_inner",
            "new_emails_sent",
            "full_sync abgeschlossen",
            "Anzahl",
        ),
        (
            "commands/sync.rs",
            "full_sync_inner",
            "update_emails_sent",
            "full_sync abgeschlossen",
            "Anzahl",
        ),
        (
            "commands/sync.rs",
            "full_sync_inner",
            "cancel_emails_sent",
            "full_sync abgeschlossen",
            "Anzahl",
        ),
        (
            "import_check.rs",
            "remove_probe",
            "file_name",
            "Probeordner",
            "Name des selbst angelegten Probeordners",
        ),
        (
            "lib.rs",
            "run",
            "message",
            "Datenbank-Fehler beim Start",
            "eigener Satz mit Datei- oder Datenbankfehler",
        ),
        (
            "lib.rs",
            "run",
            "reason",
            "Konfigurationsdatei beim Start",
            "Lese- oder JSON-Fehler der Konfiguration, die nur Datenbankpfade enthält",
        ),
        (
            "logging.rs",
            "init_logging",
            "LOG_NAME",
            "BandCal gestartet",
            "Konstante",
        ),
        (
            "net_safety.rs",
            "fetch_pinned_with_retry",
            "message",
            "Feed-Abruf-Timeout",
            "eigener Text bzw. reqwest-Fehler ohne Adresse",
        ),
    ];

    #[test]
    fn sec08_log_ban_flags_artificial_lines() {
        let missed = [
            r#"log::info!("{}", member.name);"#,
            r#"log::info!("{name}");"#,
            r#"log::warn!("{}", start_url);"#,
            r#"log::warn!("{:?}", event.location);"#,
            r#"log::debug!("{body}");"#,
            r#"log::error!("{}", feed_url);"#,
            r#"log::error!("{}", member_email);"#,
            r#"log::error!("{}", event_title);"#,
            r#"info!("{}", member_email);"#,
            r#"log::log!(log::Level::Info, "{name}");"#,
            r#"log::info!("{}", format!("{title}"));"#,
            r#"log::info!("{}", url_for_log(&title));"#,
            r#"log::info!("{:?}", member);"#,
            r#"log::info!("{settings:?}");"#,
            r#"log::info!("{}", url_for_log(&feed.url) + &request);"#,
            r#"log::info!("{}", settings.smtp_user);"#,
            r#"log::info!("{}", settings.caldav_username);"#,
            r#"log::info!("{}", sender_address);"#,
            r#"log::info!("{}", to_address);"#,
            r#"log::info!("{from_address}");"#,
            r#"log::warn!("{}", server_response);"#,
            r#"log::warn!("{response_text}");"#,
            r#"log::debug!("{}", request_xml);"#,
            r#"log::info!("{:?}", member.clone());"#,
            r#"log::warn!("{:?}", result.errors);"#,
        ]
        .into_iter()
        .filter(|line| violations(&format!("fn f() {{ {line} }}")).is_empty())
        .collect::<Vec<_>>();
        assert!(missed.is_empty(), "nicht erkannt:\n{}", missed.join("\n"));
        for line in [
            r#"log::info!("Mitglied {member_id} {} {}", event.id, members.len());"#,
            r#"log::info!("{}", url_for_log(&feed.url));"#,
            r#"log::info!("{}", if ok { "name" } else { "body" });"#,
            r#"log::warn!("{} ({} Bytes)", path.display(), ics_data.len());"#,
            r#"log::info!("{} {}", result.errors.len(), member.clone().id);"#,
        ] {
            assert_eq!(
                violations(&format!("fn f() {{ {line} }}")),
                Vec::new(),
                "{line}"
            );
        }
    }

    /// Name der Funktion, in der die Zeile (ab 1) steht: die letzte `fn`-Kopfzeile
    /// davor.
    fn enclosing_fn(source: &str, line: usize) -> &str {
        source
            .lines()
            .take(line)
            .filter_map(|text| {
                let mut rest = text.trim_start();
                if let Some(after) = rest.strip_prefix("pub") {
                    rest = after.trim_start();
                    if rest.starts_with('(') {
                        rest = rest.split_once(')').map_or(rest, |(_, r)| r).trim_start();
                    }
                }
                let rest = rest.strip_prefix("async ").unwrap_or(rest);
                rest.strip_prefix("fn ")?.split(|c| !is_word(c)).next()
            })
            .last()
            .unwrap_or("")
    }

    /// Treffer einer Datei ohne Ausnahme; `used` merkt, welche schon griff.
    fn unexcused(file: &str, source: &str, used: &mut [usize]) -> Vec<String> {
        let mut found = Vec::new();
        for (line, name, format) in violations(source) {
            let function = enclosing_fn(source, line);
            let exception = EXCEPTIONS.iter().position(|(f, inside, n, fragment, _)| {
                *f == file && *inside == function && *n == name && format.contains(fragment)
            });
            match exception.filter(|i| used[*i] == 0) {
                Some(i) => used[i] += 1,
                None => found.push(format!("{file}:{line} {name} {format}")),
            }
        }
        found
    }

    /// Die Ausnahme für `"{}"` in `settings.rs` darf nur die eine Zeile nach
    /// dem geschlossenen Pool treffen.
    #[test]
    fn sec08_log_exception_hits_one_line_only() {
        let hits = |source: &str| {
            let mut used = vec![0; EXCEPTIONS.len()];
            unexcused("commands/settings.rs", source, &mut used).len()
        };
        let known = "fn restart_after_post_close_failure() {\n    \
                     log::error!(\"{}\", message);\n}\n";
        assert_eq!(hits(known), 0);
        // Dieselbe Zeile in einer anderen Funktion.
        let other = "pub async fn send_test() {\n    log::info!(\"{}\", message);\n}\n";
        assert_eq!(hits(other), 1, "andere Funktion");
        // Eine zweite Zeile in derselben Funktion.
        let second = known.replace(
            "message);\n",
            "message);\n    log::warn!(\"{}\", message);\n",
        );
        assert_eq!(hits(&second), 1, "zweite Zeile");
        // Ein anderer Name in der bekannten Funktion.
        let name = known.replace("message);", "email);");
        assert_eq!(hits(&name), 1, "anderer Name");
    }

    fn rust_files(dir: &Path, into: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).expect("Quellordner") {
            let path = entry.expect("Eintrag").path();
            if path.is_dir() {
                rust_files(&path, into);
            } else if path.extension().is_some_and(|e| e == "rs") {
                into.push(path);
            }
        }
    }

    #[test]
    fn sec08_all_log_calls_are_clean() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        rust_files(&root, &mut files);
        files.sort();

        let mut calls = 0;
        let mut used = vec![0; EXCEPTIONS.len()];
        let mut found = Vec::new();
        for path in &files {
            let file = path
                .strip_prefix(&root)
                .expect("unter src")
                .to_string_lossy()
                .replace('\\', "/");
            let source = fs::read_to_string(path).expect("Quelltext");
            calls += log_scan::calls(&source).len();
            found.extend(unexcused(&file, &source, &mut used));
        }

        // Fällt der Scanner aus, soll das auffallen.
        assert!(files.len() >= 30, "nur {} Dateien gelesen", files.len());
        assert!(calls >= 320, "nur {calls} Aufrufe gefunden");
        assert!(
            found.is_empty(),
            "{} Treffer:\n{}",
            found.len(),
            found.join("\n")
        );
        for (exception, used) in EXCEPTIONS.iter().zip(used) {
            assert!(used > 0, "Ausnahme ohne Treffer: {exception:?}");
        }
    }

    fn words_of(source: &str) -> Vec<String> {
        log_scan::umlaut_hits(source)
            .into_iter()
            .map(|(_, word)| word)
            .collect()
    }

    /// Keines dieser Wörter steht in der Liste (D-32).
    #[test]
    fn umlaut_hits_unlisted_words() {
        let list = include_str!("../../umlaut-guard.json");
        for word in ["Zubehoer", "Tuer", "Raeume", "waehlbar"] {
            assert!(
                !list.contains(&format!("\"{word}\"")),
                "{word} ist gelistet"
            );
        }
        assert_eq!(words_of(r#"fn a() { x("Zubehoer fehlt"); }"#), ["Zubehoer"]);
        assert_eq!(words_of(r#"fn a() { x("Die Tuer ist zu"); }"#), ["Tuer"]);
        assert_eq!(
            words_of(r#"fn a() { x("Raeume waehlbar"); }"#),
            ["Raeume", "waehlbar"]
        );
        // Ein Escape vor dem Wort verklebt nicht mit ihm.
        assert_eq!(words_of(r#"fn a() { x("Fehler:\nfur"); }"#), ["fur"]);
    }

    #[test]
    fn umlaut_hits_listed_words() {
        assert_eq!(
            words_of(r#"fn a() { x("Ungultiges, gross und ausserhalb"); }"#),
            ["Ungultiges", "gross", "ausserhalb"]
        );
    }

    #[test]
    fn umlaut_ignores_valid_words() {
        let source =
            r#"fn a() { x("neue Quelle, Dauer, Treue, aktuell, Manuell, VALUES, value"); }"#;
        assert_eq!(log_scan::literals(source).len(), 1);
        assert_eq!(words_of(source), Vec::<String>::new());
    }

    #[test]
    fn umlaut_ignores_logs_comments_and_test_modules() {
        let source = r##"
fn a() {
    log::info!("Zubehoer fehlt");
    warn!("Die Tuer ist zu: {}", "Raeume waehlbar");
    log::error!("{}", format!("Zubehoer {}", "Tuer"));
    log::log!(level, "Raeume");
    // "Zubehoer fehlt"
    /* "Die Tuer ist zu" */
}
#[cfg(test)]
mod tests {
    const TEXT: &str = "Raeume waehlbar";
}
"##;
        assert_eq!(words_of(source), Vec::<String>::new());
    }

    #[test]
    fn umlaut_literals_keep_text_and_start_line() {
        let source = concat!(
            "fn a() {\r\n",
            "    x(\"erste \\\r\n",
            "        zweite\");\r\n",
            "    y(r#\"roh \"mit\" Zeichen\"#);\r\n",
            "    z(concat!(\"eins\", '\"', \"zwei\\\\\"));\r\n",
            "}\r\n",
        );
        let found: Vec<(usize, String)> = log_scan::literals(source)
            .into_iter()
            .map(|literal| (literal.line, literal.text))
            .collect();
        let expected = [
            (2, "erste zweite"),
            (4, "roh \"mit\" Zeichen"),
            (5, "eins"),
            (5, "zwei\\\\"),
        ]
        .map(|(line, text)| (line, text.to_string()));
        assert_eq!(found, expected);
    }

    /// Volllauf über `src` (D-32). Ein Treffer ist ein übersehener Text: den
    /// Text ändern, nicht die Ausnahmeliste.
    #[test]
    fn umlaut_no_transcriptions_in_user_texts() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        rust_files(&root, &mut files);
        files.sort();

        let (mut checked, mut literals) = (0, 0);
        let mut found = Vec::new();
        for path in &files {
            // Test-Attrappe, ihre Texte erreichen keine Nutzer.
            if path.file_name().is_some_and(|name| name == "smtp_fake.rs") {
                continue;
            }
            let file = path
                .strip_prefix(&root)
                .expect("unter src")
                .to_string_lossy()
                .replace('\\', "/");
            let source = fs::read_to_string(path).expect("Quelltext");
            checked += 1;
            literals += log_scan::literals(&source).len();
            for (line, word) in log_scan::umlaut_hits(&source) {
                found.push(format!("{file}:{line}: {word}"));
            }
        }

        // Fällt der Scanner aus, soll das auffallen.
        assert!(checked >= 32, "nur {checked} Dateien geprüft");
        assert!(literals >= 1750, "nur {literals} Literale geprüft");
        assert!(
            found.is_empty(),
            "{} Treffer:\n{}",
            found.len(),
            found.join("\n")
        );
    }

    /// Zahl der SQL-Literale und die Zeilen derer, die zwischen zwei Zeichen
    /// mehr als ein Leerzeichen enthalten (D-34).
    fn sql_space_runs(source: &str) -> (usize, Vec<usize>) {
        const VERBS: [&str; 6] = ["SELECT", "INSERT", "UPDATE", "DELETE", "WITH", "PRAGMA"];
        let sql: Vec<_> = log_scan::literals(source)
            .into_iter()
            .filter(|literal| {
                let first = literal.text.split_whitespace().next();
                first.is_some_and(|word| VERBS.contains(&word))
            })
            .collect();
        let runs = sql
            .iter()
            .filter(|literal| {
                let text = &literal.text;
                text.match_indices("  ").any(|(at, _)| {
                    let before = text[..at].chars().next_back();
                    let after = text[at..].trim_start_matches(' ').chars().next();
                    [before, after]
                        .iter()
                        .all(|c| c.is_some_and(|c| !c.is_whitespace()))
                })
            })
            .map(|literal| literal.line)
            .collect();
        (sql.len(), runs)
    }

    #[test]
    fn sql_literals_flags_artificial_source() {
        let run = "fn a() { q(\"SELECT a  FROM b\"); }";
        assert_eq!(sql_space_runs(run), (1, vec![1]));
        let continued = "fn a() {\n    q(\"SELECT a \\\n           FROM b\");\n}";
        assert_eq!(sql_space_runs(continued), (1, vec![]));
        let indented = "fn a() {\n    q(r#\"\n        SELECT a\n        FROM b\n    \"#);\n}";
        assert_eq!(sql_space_runs(indented), (1, vec![]));
        let xml = "fn a() { q(\"<d:prop>    <d:getetag/></d:prop>\"); }";
        assert_eq!(sql_space_runs(xml), (0, vec![]));
    }

    #[test]
    fn sql_literals_without_space_runs() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        rust_files(&root, &mut files);
        files.sort();

        let mut checked = 0;
        let mut found = Vec::new();
        for path in &files {
            let file = path
                .strip_prefix(&root)
                .expect("unter src")
                .to_string_lossy()
                .replace('\\', "/");
            let source = fs::read_to_string(path).expect("Quelltext");
            let (count, runs) = sql_space_runs(&source);
            checked += count;
            found.extend(runs.into_iter().map(|line| format!("{file}:{line}")));
        }

        // Fällt der Scanner aus, soll das auffallen.
        assert!(files.len() >= 30, "nur {} Dateien gelesen", files.len());
        assert!(checked >= 250, "nur {checked} SQL-Literale gefunden");
        assert!(found.is_empty(), "Leerzeichenläufe in SQL: {found:?}");
    }

    #[test]
    fn sec08_paths_hide_the_profile() {
        let home = dirs_home();
        let user = Path::new(&home)
            .file_name()
            .expect("Profilname")
            .to_string_lossy()
            .into_owned();
        for path in [
            format!(r"{home}\AppData\Roaming\com.bandcal.app\bandcal.sqlite"),
            format!("{}/Documents/band.sqlite", home.replace('\\', "/")),
        ] {
            let line = redact(&format!("Datenbank initialisiert: {path}"));
            assert!(!line.contains(&user), "{line}");
            assert!(line.contains("%USERPROFILE%"), "{line}");
        }
    }

    /// Fürs Log bleiben Fehlerart und Code, vom Originaltext nichts.
    #[test]
    fn sec08_error_for_log_keeps_kind_and_status() {
        use crate::error::AppError;
        let cases: &[(&str, &str)] = &[
            (
                "CalDAV-Fehler 502 Bad Gateway: Geheimnis",
                "CalDAV-Fehler 502",
            ),
            (
                "CalDAV PUT-Fehler nach Retry 412 Precondition Failed: Geheimnis",
                "CalDAV PUT-Fehler 412",
            ),
            (
                "CalDAV DELETE-Fehler 405 Method Not Allowed: Geheimnis",
                "CalDAV DELETE-Fehler 405",
            ),
            (
                "permanent error (550): 5.1.1 <geheim@band.de> Geheimnis",
                "permanent error (550)",
            ),
            ("transient error (451): Geheimnis", "transient error (451)"),
            ("response error: Geheimnis", "response error"),
            ("network error: Geheimnis", "network error"),
            ("Connection error: Geheimnis", "Connection error"),
            (
                "CalDAV-XML konnte nicht geparst werden: <Geheimnis>",
                "CalDAV-XML konnte nicht geparst werden",
            ),
            (
                "XML-Fehler beim Parsen des Principal: Geheimnis",
                "XML-Fehler beim Parsen des Principal",
            ),
            (
                "CalDAV-Anfrage fehlgeschlagen: error sending request (Geheimnis)",
                "CalDAV-Anfrage fehlgeschlagen",
            ),
            (
                "Das gespeicherte SMTP-Passwort ist auf diesem Rechner nicht lesbar. Geheimnis",
                "gespeichertes Passwort nicht lesbar",
            ),
            (
                "Unbekannte SMTP-Verschlüsselung: 'Geheimnis'",
                "unbekannte SMTP-Verschlüsselung",
            ),
            (
                "Die Adresse gehört nicht zum verbundenen Kalenderserver. (Host: Geheimnis)",
                "Adresse außerhalb des Kalenderservers",
            ),
            (
                "Zeitüberschreitung beim Senden nach 60 Sekunden. Geheimnis",
                "Zeitüberschreitung beim Senden",
            ),
            ("Address parse error: Geheimnis", "Adressfehler"),
            ("DB-Fehler: Geheimnis", "Datenbankfehler"),
            ("Segment Geheimnis: kaputt", "Sonstiger Fehler (25 Zeichen)"),
        ];
        for (input, expected) in cases {
            assert_eq!(error_text_for_log(input), *expected, "Eingabe: {input}");
            let error = AppError::Other(input.to_string());
            assert_eq!(error_for_log(&error), *expected, "Eingabe: {input}");
        }
        assert_eq!(
            error_for_log(&AppError::Db(sqlx::Error::PoolClosed)),
            format!("Database error: {}", sqlx::Error::PoolClosed)
        );
        let address = "x".parse::<lettre::Address>().expect_err("kaputt");
        assert_eq!(error_for_log(&AppError::Address(address)), "Adressfehler");
    }

    /// Naht D-31: der 401-Text kommt aus dem CalDAV-Client, nicht aus dem Test.
    #[test]
    fn caldav_unauthorized_text_is_recognized_for_log() {
        use crate::caldav::client::CaldavError;
        use crate::error::AppError;
        let message: String = CaldavError::Unauthorized.into();
        assert_eq!(
            error_for_log(&AppError::Other(message)),
            "App-Passwort ungültig (401)"
        );
    }

    /// Naht D-31: der Text zur unlesbaren Basisadresse kommt aus `resolve_url`.
    #[test]
    fn caldav_invalid_base_text_is_recognized_for_log() {
        use crate::caldav::client::resolve_url;
        use crate::error::AppError;
        let message = resolve_url("kein-url", "/dav/").expect_err("Basis ohne Schema");
        assert_eq!(
            error_for_log(&AppError::Other(message)),
            "ungültige CalDAV-Adresse"
        );
    }
}

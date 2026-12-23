use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Serialize, Deserialize, Default)]
pub struct DbConfig {
    pub db_path: Option<String>,
    /// true = `db_path` gilt wörtlich (bei None: der Standardpfad). Fehlt er,
    /// stammt die Config aus einer Version, die Prozentkodierung im Pfad
    /// aufgelöst hat.
    #[serde(default)]
    pub db_path_literal: bool,
}

const CONFIG_FILENAME: &str = "bandcal-config.json";

pub fn config_path(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join(CONFIG_FILENAME)
}

/// WR-03: die drei unterscheidbaren Auspraegungen eines Konfigurations-
/// Lesefehlers. Der gemeldete Pfad in `ConfigReadResult::Problem` ist immer
/// der Ort, an dem die Datei TATSAECHLICH liegt -- nicht der, an dem sie
/// liegen sollte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigProblem {
    /// Inhalt unparsebar, Datei erfolgreich als `.corrupt-<ts>` beiseitegelegt.
    UnparsableBackedUp,
    /// Inhalt unparsebar, Beiseitelegen (fs::rename) fehlgeschlagen -- die
    /// Datei liegt unveraendert unter dem Originalnamen.
    UnparsableInPlace,
    /// Datei konnte gar nicht gelesen werden (z.B. PermissionDenied durch
    /// Virenscanner/OneDrive-Lock) -- nichts wurde angefasst.
    Unreadable,
}

/// PERS-09/D-06/WR-03: unterscheidet "Datei fehlt" (stiller Normalfall beim
/// Erststart) von "Datei vorhanden, aber Problem beim Lesen" (Fehlerfall, der
/// einen Dialog ausloest -- siehe `db.rs::setup_db`/`StartupError::ConfigProblem`).
/// Das Feld heisst bewusst `path` und nicht `corrupt_path`: es benennt den
/// tatsaechlichen Aufenthaltsort der Datei, nicht den, an dem sie liegen sollte.
#[derive(Debug)]
pub enum ConfigReadResult {
    Missing,
    Parsed(DbConfig),
    Problem {
        path: PathBuf,
        reason: String,
        problem: ConfigProblem,
    },
}

/// Reine Naht (Testbarkeits-Konvention, analog `classify_reset_result`):
/// bildet aus dem Ergebnis eines Rename-Versuchs die passende
/// `ConfigReadResult::Problem`-Auspraegung. Bei `renamed == true` liegt die
/// Datei jetzt unter `corrupt_path` (UnparsableBackedUp); bei `renamed ==
/// false` ist das Rename gescheitert und die Datei liegt unveraendert unter
/// `original` (UnparsableInPlace).
pub(crate) fn classify_parse_failure(
    original: &Path,
    corrupt_path: &Path,
    renamed: bool,
    reason: String,
) -> ConfigReadResult {
    if renamed {
        ConfigReadResult::Problem {
            path: corrupt_path.to_path_buf(),
            reason,
            problem: ConfigProblem::UnparsableBackedUp,
        }
    } else {
        ConfigReadResult::Problem {
            path: original.to_path_buf(),
            reason,
            problem: ConfigProblem::UnparsableInPlace,
        }
    }
}

/// Liest `bandcal-config.json` und legt eine unparsebare Datei als
/// `bandcal-config.json.corrupt-<timestamp>` beiseite (D-06), statt sie
/// stillschweigend zu ignorieren oder zu ueberschreiben. WR-03: ein IO-Fehler
/// beim Lesen (z.B. `PermissionDenied`), der NICHT `NotFound` ist, wird als
/// `Unreadable` gemeldet -- die Datei wird dabei nicht angefasst, denn sie
/// ist nicht beschaedigt, sondern nur gerade nicht lesbar.
pub fn read_config_checked(app_data_dir: &Path) -> ConfigReadResult {
    let path = config_path(app_data_dir);
    match std::fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => ConfigReadResult::Missing,
        Err(e) => {
            log::warn!(
                "Konfigurationsdatei nicht lesbar: {} (Pfad: {})",
                e,
                path.display()
            );
            ConfigReadResult::Problem {
                path,
                reason: e.to_string(),
                problem: ConfigProblem::Unreadable,
            }
        }
        Ok(json) => match serde_json::from_str::<DbConfig>(&json) {
            Ok(cfg) => ConfigReadResult::Parsed(cfg),
            Err(parse_err) => {
                let ts = chrono::Local::now().format("%Y%m%d-%H%M%S");
                let corrupt_path = path.with_extension(format!("json.corrupt-{}", ts));
                let rename_result = std::fs::rename(&path, &corrupt_path);
                if let Err(ref rename_err) = rename_result {
                    log::error!(
                        "Kaputte Config konnte nicht umbenannt werden: {} (Pfad: {})",
                        rename_err,
                        path.display()
                    );
                }
                classify_parse_failure(
                    &path,
                    &corrupt_path,
                    rename_result.is_ok(),
                    parse_err.to_string(),
                )
            }
        },
    }
}

/// PERS-09/D-07: schreibt `bandcal-config.json` atomar (tmp + `sync_all()` +
/// `fs::rename`), damit ein Stromausfall/Prozessabbruch mitten im Schreiben
/// nie eine halb geschriebene Config hinterlaesst (folgt dem in `db.rs`
/// bereits etablierten Praeprae-0.4-Backup-Muster, geht mit `sync_all()`
/// bewusst darueber hinaus -- Pitfall 5 aus 04-RESEARCH.md).
pub fn write_config(app_data_dir: &Path, config: &DbConfig) -> std::io::Result<()> {
    std::fs::create_dir_all(app_data_dir)?;
    let final_path = config_path(app_data_dir);
    let tmp_path = final_path.with_extension("json.part");
    let json = serde_json::to_string_pretty(config).map_err(std::io::Error::other)?;

    // Eventuelle Leiche eines vorherigen abgebrochenen Schreibversuchs
    // entfernen, bevor neu geschrieben wird.
    let _ = std::fs::remove_file(&tmp_path);

    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp_path)?;
        f.write_all(json.as_bytes())?;
        f.sync_all()?;
    }

    if let Err(e) = std::fs::rename(&tmp_path, &final_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }

    Ok(())
}

/// Detect if a path is a network/UNC path or a mapped network drive letter.
///
/// Zwei Zweige (D-21):
/// 1. UNC-Fast-Path (`\\server\share` oder `//server/share`) -- unveraendert
///    seit Phase 1, bewusst nicht angefasst (produktiv erprobt).
/// 2. Gemappte Laufwerksbuchstaben (`Z:\...`) via `GetDriveTypeW`/`DRIVE_REMOTE`
///    -- die reine String-Heuristik erkennt diese nicht, weil ein gemapptes
///    Laufwerk syntaktisch wie ein lokales aussieht.
pub fn is_network_path(path: &Path) -> bool {
    let s = path.to_string_lossy();
    if s.starts_with("\\\\") || s.starts_with("//") {
        return true;
    }

    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows::Win32::System::WindowsProgramming::DRIVE_REMOTE;

    // Root-Form erzwingen: "Z:\Band\..." -> "Z:\" (dokumentierte, robusteste
    // Form fuer GetDriveTypeW -- siehe 04-RESEARCH.md Pattern 3, Assumptions
    // Log A2). Alles andere (relative Pfade, unbekanntes Format) gilt
    // konservativ als "kein Netzwerkpfad".
    let root = match s.chars().next() {
        Some(c) if c.is_ascii_alphabetic() && s.chars().nth(1) == Some(':') => {
            format!("{}:\\", c)
        }
        _ => return false,
    };
    let wide: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
    let drive_type = unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) };
    drive_type == DRIVE_REMOTE
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("bandcal-cfg-test-{}-{}", tag, uuid::Uuid::new_v4()))
    }

    #[test]
    fn write_config_is_atomic() {
        let dir = temp_dir("atomic");
        std::fs::create_dir_all(&dir).expect("create temp dir");

        let cfg1 = DbConfig {
            db_path: Some("C:\\first.sqlite".to_string()),
            db_path_literal: false,
        };
        write_config(&dir, &cfg1).expect("first write");

        let tmp_path = config_path(&dir).with_extension("json.part");
        assert!(
            !tmp_path.exists(),
            ".json.part darf nach dem Schreiben nicht mehr existieren"
        );

        let written = std::fs::read_to_string(config_path(&dir)).expect("read config");
        let parsed: DbConfig = serde_json::from_str(&written).expect("valid json");
        assert_eq!(parsed.db_path.as_deref(), Some("C:\\first.sqlite"));

        // Zweiter Schreibvorgang mit anderem Wert: Zieldatei darf danach
        // ausschliesslich den neuen Wert enthalten, kein Rest des alten.
        let cfg2 = DbConfig {
            db_path: Some("C:\\second.sqlite".to_string()),
            db_path_literal: false,
        };
        write_config(&dir, &cfg2).expect("second write");
        assert!(!tmp_path.exists());

        let written2 = std::fs::read_to_string(config_path(&dir)).expect("read config 2");
        assert!(!written2.contains("first.sqlite"));
        let parsed2: DbConfig = serde_json::from_str(&written2).expect("valid json 2");
        assert_eq!(parsed2.db_path.as_deref(), Some("C:\\second.sqlite"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_config_distinguishes_missing_from_corrupt() {
        // Missing: leeres Temp-Verzeichnis.
        let missing_dir = temp_dir("missing");
        std::fs::create_dir_all(&missing_dir).expect("create temp dir");
        assert!(matches!(
            read_config_checked(&missing_dir),
            ConfigReadResult::Missing
        ));
        let _ = std::fs::remove_dir_all(&missing_dir);

        // Corrupt (unparsebar, erfolgreich beiseitegelegt): Datei mit
        // unparsebarem Inhalt.
        let corrupt_dir = temp_dir("corrupt");
        std::fs::create_dir_all(&corrupt_dir).expect("create temp dir");
        std::fs::write(config_path(&corrupt_dir), "{ das ist kein json")
            .expect("write garbage config");
        match read_config_checked(&corrupt_dir) {
            ConfigReadResult::Problem { path, problem, .. } => {
                assert_eq!(problem, ConfigProblem::UnparsableBackedUp);
                assert!(path.exists(), "beiseitegelegte Datei muss existieren");
                assert!(
                    !config_path(&corrupt_dir).exists(),
                    "Originalname darf nicht mehr existieren"
                );

                let entries: Vec<_> = std::fs::read_dir(&corrupt_dir)
                    .expect("read dir")
                    .filter_map(|e| e.ok())
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .filter(|n| n.starts_with("bandcal-config.json.corrupt-"))
                    .collect();
                assert_eq!(
                    entries.len(),
                    1,
                    "genau eine .corrupt-Datei erwartet: {:?}",
                    entries
                );
            }
            other => panic!("erwartete Problem(UnparsableBackedUp), bekam: {:?}", other),
        }
        let _ = std::fs::remove_dir_all(&corrupt_dir);

        // Parsed: gueltige Config.
        let parsed_dir = temp_dir("parsed");
        std::fs::create_dir_all(&parsed_dir).expect("create temp dir");
        let cfg = DbConfig {
            db_path: Some("D:\\band.sqlite".to_string()),
            db_path_literal: false,
        };
        write_config(&parsed_dir, &cfg).expect("write config");
        match read_config_checked(&parsed_dir) {
            ConfigReadResult::Parsed(c) => {
                assert_eq!(c.db_path.as_deref(), Some("D:\\band.sqlite"));
            }
            other => panic!("erwartete Parsed, bekam: {:?}", other),
        }
        let _ = std::fs::remove_dir_all(&parsed_dir);
    }

    /// E-1/D-03: eine Config ohne Merker bleibt lesbar und gilt als alt.
    #[test]
    fn e1_old_config_without_marker_parses() {
        let dir = temp_dir("e1-marker");
        std::fs::create_dir_all(&dir).expect("create temp dir");

        for (json, expected) in [
            (r#"{"db_path":"X"}"#, false),
            (r#"{"db_path":"X","db_path_literal":true}"#, true),
        ] {
            std::fs::write(config_path(&dir), json).expect("write config");
            match read_config_checked(&dir) {
                ConfigReadResult::Parsed(c) => {
                    assert_eq!(c.db_path.as_deref(), Some("X"));
                    assert_eq!(c.db_path_literal, expected, "{json}");
                }
                other => panic!("erwartete Parsed, bekam: {:?}", other),
            }
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Test A: ein nicht lesbarer Config-PFAD (hier als Verzeichnis angelegt)
    /// erzeugt `ConfigProblem::Unreadable`, OHNE die Datei anzufassen -- kein
    /// Rename, keine `.corrupt-`-Datei. `read_to_string` gegen einen
    /// Verzeichnis-Pfad liefert unter Windows zuverlaessig einen echten
    /// IO-Fehler ungleich `NotFound`, ohne Rechtemanipulation/Admin.
    #[test]
    fn read_config_reports_unreadable_without_touching_file() {
        let dir = temp_dir("unreadable");
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let cfg_path = config_path(&dir);
        std::fs::create_dir_all(&cfg_path).expect("create config path as directory");

        match read_config_checked(&dir) {
            ConfigReadResult::Problem { path, problem, .. } => {
                assert_eq!(problem, ConfigProblem::Unreadable);
                assert_eq!(path, cfg_path);
            }
            other => panic!("erwartete Problem(Unreadable), bekam: {:?}", other),
        }

        assert!(
            cfg_path.exists(),
            "Verzeichnis muss unveraendert existieren"
        );
        let entries: Vec<_> = std::fs::read_dir(&dir)
            .expect("read dir")
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.starts_with("bandcal-config.json.corrupt-"))
            .collect();
        assert!(
            entries.is_empty(),
            "keine .corrupt-Datei erwartet: {:?}",
            entries
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Test B: reine Naht `classify_parse_failure` direkt getestet -- ein
    /// gescheitertes Rename faellt auf den Originalpfad zurueck
    /// (UnparsableInPlace), ein erfolgreiches meldet den neuen Pfad
    /// (UnparsableBackedUp). Ein echtes `fs::rename`-Scheitern ist auf
    /// Windows nicht deterministisch erzeugbar (Zielname traegt einen
    /// Laufzeit-Zeitstempel).
    #[test]
    fn classify_parse_failure_falls_back_to_original_path_when_rename_failed() {
        let original = Path::new("C:\\data\\bandcal-config.json");
        let corrupt = Path::new("C:\\data\\bandcal-config.json.corrupt-20260804-120000");

        match classify_parse_failure(original, corrupt, false, "kaputt".to_string()) {
            ConfigReadResult::Problem { path, problem, .. } => {
                assert_eq!(path, original);
                assert_eq!(problem, ConfigProblem::UnparsableInPlace);
            }
            other => panic!("erwartete Problem(UnparsableInPlace), bekam: {:?}", other),
        }

        match classify_parse_failure(original, corrupt, true, "kaputt".to_string()) {
            ConfigReadResult::Problem { path, problem, .. } => {
                assert_eq!(path, corrupt);
                assert_eq!(problem, ConfigProblem::UnparsableBackedUp);
            }
            other => panic!("erwartete Problem(UnparsableBackedUp), bekam: {:?}", other),
        }
    }

    #[test]
    fn is_network_path_detects_unc_prefix() {
        assert!(is_network_path(Path::new("\\\\nas\\band")));
        assert!(is_network_path(Path::new("//nas/band")));
    }

    #[test]
    fn is_network_path_rejects_relative_and_local_paths() {
        assert!(!is_network_path(Path::new(".\\daten")));
        // Sofern C: auf dem Testrechner kein Netzlaufwerk ist (dokumentierter
        // Normalfall in CI/Dev-Umgebungen).
        assert!(!is_network_path(Path::new("C:\\Users")));
    }

    /// IN-03: ein mehrbytiges erstes Zeichen (Offset 1 liegt nicht auf einer
    /// Char-Grenze) darf nicht mehr panicken, und ein nicht-alphabetisches
    /// erstes Zeichen vor einem Doppelpunkt ist kein Laufwerksbuchstabe.
    #[test]
    fn is_network_path_survives_multibyte_first_char() {
        assert!(!is_network_path(Path::new("Ω:\\band")));
        assert!(!is_network_path(Path::new("1:\\daten")));
    }
}

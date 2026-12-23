//! Blockierender nativer Startdialog, ohne `tauri_plugin_dialog`.
//!
//! `tauri_plugin_dialog::blocking_show*` darf hier **nicht** verwendet werden --
//! es dispatcht über `run_on_main_thread` und deadlockt im `setup()`-Kontext,
//! weil dort weder die Event-Loop läuft noch der aufrufende Main-Thread
//! die eingereihte Closure je selbst ausführen könnte (Belegkette in
//! `04-UI-SPEC.md` S1: `blocking_show_with_result` -> `sync_channel(0)` +
//! `rx.recv()`, `show_message_dialog` dispatcht per `run_on_main_thread`).
//! Für Datei-/Ordnerpicker in regulären Tauri-Commands bleibt
//! `tauri_plugin_dialog` unverändert korrekt -- dieses Modul ist
//! ausschließlich für blockierende, plugin-unabhängige Fehlerdialoge vor
//! bzw. unabhängig von der Plugin-Registrierung zuständig.

// show_variant_a/b/c + open_path_best_effort + log_file_path sind seit Plan
// 04-02 (Task T3, Startup-Fehlerschleife in lib.rs) an einer echten
// Aufrufstelle verdrahtet. show_variant_d/body_variant_d (D-19-Not-Neustart)
// sind seit Plan 04-05 (Task T2) ueber factory_resets Not-Neustart-Zweig
// (commands/settings.rs) verdrahtet -- kein Modul-weiter Allow mehr noetig.

use rfd::{MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};
use std::path::{Path, PathBuf};

const BTN_LOG_OEFFNEN: &str = "Log öffnen";
const BTN_ORDNER_OEFFNEN: &str = "Ordner öffnen";
const BTN_BEENDEN: &str = "Beenden";
const BTN_ERNEUT_VERSUCHEN: &str = "Erneut versuchen";
const BTN_STANDARD_DB: &str = "Mit Standard-Datenbank arbeiten";
const BTN_STANDARD_VERWENDEN: &str = "Standard verwenden";
const BTN_NEU_STARTEN: &str = "Neu starten";

/// Die vom Aufrufer auswertbare Entscheidung aus einem der vier Dialoge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupChoice {
    LogOeffnen,
    OrdnerOeffnen,
    ErneutVersuchen,
    StandardDb,
    StandardVerwenden,
    Beenden,
    NeuStarten,
}

/// Zeigt einen blockierenden, nativen Fehlerdialog und liefert das Ergebnis.
/// Titel ist immer `BandCal` (UI-SPEC S1). `.show()` blockiert den
/// aufrufenden Thread synchron -- im `setup()`-Kontext läuft das VOR der
/// Event-Loop, weshalb hier kein Deadlock-Risiko besteht (im Gegensatz zum
/// Plugin-Weg, s. Modul-Doc-Kommentar).
pub fn show_blocking_error(
    title: &str,
    body: &str,
    buttons: MessageButtons,
) -> MessageDialogResult {
    MessageDialog::new()
        .set_title(title)
        .set_description(body)
        .set_level(MessageLevel::Error)
        .set_buttons(buttons)
        .show()
}

/// Body für Variante A -- DB-/Migrationsfehler (D-02). `offer_standard_db ==
/// false` ist wörtlich der ursprüngliche Text aus `04-UI-SPEC.md` S1
/// (Standard-DB, unverändert). `offer_standard_db == true` (WR-02a: ein
/// hinterlegter Custom-DB-Pfad ist erreichbar, aber die Datei dort nicht
/// öffenbar/migrierbar) darf NICHT "BandCal wird beendet" behaupten -- es
/// gibt hier einen Ausweg, das wäre eine Falschaussage.
pub fn body_variant_a(log_path: &Path, db_path: &Path, offer_standard_db: bool) -> String {
    if offer_standard_db {
        format!(
            "Die Datenbank konnte nicht geöffnet werden:\n\
             {}\n\
             \n\
             BandCal kann stattdessen mit der Standard-Datenbank am üblichen Speicherort arbeiten.\n\
             Die Einstellung bleibt erhalten — beim nächsten Start wird der eingestellte Speicherort erneut versucht.\n\
             Log: {}",
            db_path.display(),
            log_path.display()
        )
    } else {
        format!(
            "Die Datenbank konnte nicht geöffnet werden.\n\
             BandCal wird beendet. Die Ursache steht in der Logdatei.\n\
             Log: {}\n\
             Datenbank: {}",
            log_path.display(),
            db_path.display()
        )
    }
}

/// Body für Variante B -- Custom-DB-Pfad unerreichbar (D-03, D-04).
pub fn body_variant_b(db_path: &Path, log_path: &Path) -> String {
    format!(
        "Der eingestellte Speicherort der Datenbank ist nicht erreichbar:\n\
         {}\n\
         \n\
         Die Einstellung bleibt erhalten — beim nächsten Start wird der Pfad erneut versucht.\n\
         Log: {}",
        db_path.display(),
        log_path.display()
    )
}

/// Body für Variante C -- Problem beim Lesen von `bandcal-config.json`
/// (D-06/WR-03). Drei Auspraegungen je nach `ConfigProblem`:
/// - `UnparsableBackedUp`: der bestehende Wortlaut bleibt woertlich erhalten
///   -- die Datei wurde tatsaechlich als `.corrupt-<ts>` beiseitegelegt.
/// - `UnparsableInPlace`: das Beiseitelegen ist fehlgeschlagen, die Datei
///   liegt unveraendert unter dem Originalpfad.
/// - `Unreadable`: die Datei konnte gar nicht gelesen werden (z.B.
///   Virenscanner-/OneDrive-Lock), nichts wurde angefasst.
///
/// In allen drei Faellen gilt der Standard-verwenden-Ausweg unveraendert.
pub fn body_variant_c(
    path: &Path,
    log_path: &Path,
    problem: crate::config::ConfigProblem,
    reason: &str,
) -> String {
    use crate::config::ConfigProblem;
    let intro = match problem {
        ConfigProblem::UnparsableBackedUp => format!(
            "Die Konfigurationsdatei ist beschädigt und konnte nicht gelesen werden.\n\
             Sie wurde gesichert als: {}",
            path.display()
        ),
        ConfigProblem::UnparsableInPlace => format!(
            "Die Konfigurationsdatei ist beschädigt und konnte nicht gelesen werden.\n\
             Sie konnte nicht beiseitegelegt werden und liegt unverändert unter: {}",
            path.display()
        ),
        ConfigProblem::Unreadable => format!(
            "Die Konfigurationsdatei konnte nicht gelesen werden:\n\
             {}\n\
             Die Datei wurde nicht verändert: {}",
            reason,
            path.display()
        ),
    };
    format!(
        "{}\n\
         \n\
         BandCal kann mit den Standardeinstellungen starten (Standard-Speicherort der Datenbank).\n\
         Log: {}",
        intro,
        log_path.display()
    )
}

/// Body für Variante D -- Not-Neustart nach `db.close()`-Fehler (D-19).
pub fn body_variant_d(error_text: &str, log_path: &Path) -> String {
    format!(
        "Ein Fehler ist aufgetreten, nachdem die Datenbankverbindung bereits geschlossen war:\n\
         {}\n\
         \n\
         BandCal wird jetzt neu gestartet, damit keine Daten verloren gehen.\n\
         Log: {}",
        error_text,
        log_path.display()
    )
}

/// Variante A -- DB-/Migrationsfehler. „Log öffnen"/„Ordner öffnen" sind
/// nicht-terminal; der Aufrufer (Plan 04-02) muss den Dialog danach erneut
/// zeigen. Jeder nicht eindeutig zuordenbare Rückgabewert (Fenster-X, ESC)
/// gilt als `Beenden` (UI-SPEC: „sichere Seite").
///
/// rfd 0.16 deckelt bei drei Buttons (`YesNoCancelCustom`) -- ein vierter
/// Button ist mit dem aktuellen Dialog-Backend nicht baubar (siehe PLAN
/// `<constraint_note>`). Deshalb ist der Button-Satz fallabhängig statt um
/// einen vierten Button erweitert:
/// - `offer_standard_db == false` (Standard-DB): unverändert
///   `Log öffnen` / `Ordner öffnen` / `Beenden`.
/// - `offer_standard_db == true` (WR-02a, hinterlegter Custom-Pfad):
///   `Mit Standard-Datenbank arbeiten` / `Log öffnen` / `Beenden` --
///   `Ordner öffnen` entfällt genau in diesem Fall, weil es gegenüber
///   `Log öffnen` fast redundant ist (öffnet nur den Eltern-Ordner der
///   Logdatei) und `Beenden` die terminale sichere Aktion bleiben muss.
pub fn show_variant_a(log_path: &Path, db_path: &Path, offer_standard_db: bool) -> StartupChoice {
    let body = body_variant_a(log_path, db_path, offer_standard_db);
    let buttons = if offer_standard_db {
        MessageButtons::YesNoCancelCustom(
            BTN_STANDARD_DB.to_string(),
            BTN_LOG_OEFFNEN.to_string(),
            BTN_BEENDEN.to_string(),
        )
    } else {
        MessageButtons::YesNoCancelCustom(
            BTN_LOG_OEFFNEN.to_string(),
            BTN_ORDNER_OEFFNEN.to_string(),
            BTN_BEENDEN.to_string(),
        )
    };
    let result = show_blocking_error("BandCal", &body, buttons);
    match result {
        MessageDialogResult::Custom(label) if label == BTN_STANDARD_DB => StartupChoice::StandardDb,
        MessageDialogResult::Custom(label) if label == BTN_LOG_OEFFNEN => StartupChoice::LogOeffnen,
        MessageDialogResult::Custom(label) if label == BTN_ORDNER_OEFFNEN => {
            StartupChoice::OrdnerOeffnen
        }
        _ => StartupChoice::Beenden,
    }
}

/// Variante B -- Custom-DB-Pfad unerreichbar. „Erneut versuchen" ist
/// nicht-terminal (Schleife im Aufrufer).
pub fn show_variant_b(db_path: &Path, log_path: &Path) -> StartupChoice {
    let body = body_variant_b(db_path, log_path);
    let result = show_blocking_error(
        "BandCal",
        &body,
        MessageButtons::YesNoCancelCustom(
            BTN_ERNEUT_VERSUCHEN.to_string(),
            BTN_STANDARD_DB.to_string(),
            BTN_BEENDEN.to_string(),
        ),
    );
    match result {
        MessageDialogResult::Custom(label) if label == BTN_ERNEUT_VERSUCHEN => {
            StartupChoice::ErneutVersuchen
        }
        MessageDialogResult::Custom(label) if label == BTN_STANDARD_DB => StartupChoice::StandardDb,
        _ => StartupChoice::Beenden,
    }
}

/// Variante C -- Problem beim Lesen von `bandcal-config.json`. Nur zwei
/// Buttons; Text variiert per `ConfigProblem`, Buttons/Rueckgabe-Mapping
/// bleiben fuer alle drei Auspraegungen gleich.
pub fn show_variant_c(
    path: &Path,
    log_path: &Path,
    problem: crate::config::ConfigProblem,
    reason: &str,
) -> StartupChoice {
    let body = body_variant_c(path, log_path, problem, reason);
    let result = show_blocking_error(
        "BandCal",
        &body,
        MessageButtons::OkCancelCustom(BTN_STANDARD_VERWENDEN.to_string(), BTN_BEENDEN.to_string()),
    );
    match result {
        MessageDialogResult::Custom(label) if label == BTN_STANDARD_VERWENDEN => {
            StartupChoice::StandardVerwenden
        }
        _ => StartupChoice::Beenden,
    }
}

/// Variante D -- Not-Neustart nach `db.close()`-Fehler. Ein einziger Button;
/// jeder Rückgabewert (auch Fenster-X/ESC) gilt als `NeuStarten` -- die
/// „sichere Seite" ist hier der Neustart, nie das stille Weiterlaufen mit
/// totem Pool (D-18/D-20a).
pub fn show_variant_d(error_text: &str, log_path: &Path) -> StartupChoice {
    let body = body_variant_d(error_text, log_path);
    show_blocking_error(
        "BandCal",
        &body,
        MessageButtons::OkCustom(BTN_NEU_STARTEN.to_string()),
    );
    StartupChoice::NeuStarten
}

/// Body für Variante E -- Startabbruch aus `tauri::Builder::run` (WR-05',
/// z.B. fehlende WebView2-Laufzeitumgebung oder gescheiterte Fenster-
/// Erstellung). Bewusst KEINE eigene Wiederverwendung von Variante D: D sagt
/// wörtlich einen Neustart zu ("BandCal wird jetzt neu gestartet") -- hier
/// wird aber beendet, denselben Body zu verwenden wäre exakt die Sorte
/// Falschaussage, die WR-03 in diesem Plan beseitigt.
pub fn body_variant_e(error_text: &str, log_path: &Path) -> String {
    format!(
        "BandCal konnte nicht gestartet werden.\n\
         {}\n\
         \n\
         Mögliche Ursache: die WebView2-Laufzeitumgebung fehlt, oder das Anwendungsfenster konnte nicht erstellt werden.\n\
         Log: {}",
        error_text,
        log_path.display()
    )
}

/// Variante E -- Startabbruch aus `run()`. Ein einziger Button; es gibt
/// hier nichts zu entscheiden -- der Dialog existiert ausschließlich, damit
/// der Nutzer im `windows_subsystem = "windows"`-Build überhaupt etwas
/// sieht (analog `show_variant_d`, dessen Rückgabewert ebenfalls konstant
/// ist).
pub fn show_variant_e(error_text: &str, log_path: &Path) -> StartupChoice {
    let body = body_variant_e(error_text, log_path);
    show_blocking_error(
        "BandCal",
        &body,
        MessageButtons::OkCustom(BTN_BEENDEN.to_string()),
    );
    StartupChoice::Beenden
}

/// Öffnet eine Datei bzw. einen Ordner für „Log öffnen"/„Ordner öffnen".
/// Plugin-frei, weil dieser Pfad vor der Plugin-Registrierung laufen kann
/// (04-RESEARCH.md Assumptions Log A5). Fehler werden nur geloggt, nie
/// propagiert -- ein fehlgeschlagenes Öffnen darf den Startup-Fehlerpfad
/// nicht selbst zum Absturz bringen.
pub fn open_path_best_effort(path: &Path) {
    if let Err(e) = std::process::Command::new("explorer").arg(path).spawn() {
        log::warn!(
            "Pfad konnte nicht geoeffnet werden: {} (Pfad: {})",
            e,
            path.display()
        );
    }
}

/// `logs/bandcal.log` im App-Datenordner (D-16). Dünner Wrapper auf
/// `crate::logging::log_directory()`, damit alle vier Dialogvarianten denselben
/// Log-Pfad nennen.
pub fn log_file_path() -> PathBuf {
    crate::logging::log_directory().join("bandcal.log")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialog_body_variant_a_contains_log_and_db_path() {
        let log_path = Path::new("C:\\ProgramData\\BandCal\\bandcal.log");
        let db_path = Path::new("C:\\ProgramData\\BandCal\\bandcal.sqlite");
        let body = body_variant_a(log_path, db_path, false);
        assert!(body.contains("Log: C:\\ProgramData\\BandCal\\bandcal.log"));
        assert!(body.contains("Datenbank: C:\\ProgramData\\BandCal\\bandcal.sqlite"));
    }

    /// Test D (WR-02a): der Standard-DB-Ausweg wird nur erwaehnt, wenn
    /// verfuegbar, und verspricht dann keine Beendigung.
    #[test]
    fn dialog_body_variant_a_offers_escape_only_when_available() {
        let log_path = Path::new("C:\\ProgramData\\BandCal\\bandcal.log");
        let db_path = Path::new("Z:\\band\\bandcal.sqlite");

        let with_escape = body_variant_a(log_path, db_path, true);
        assert!(with_escape.contains("Standard-Datenbank"));
        assert!(!with_escape.contains("wird beendet"));

        let without_escape = body_variant_a(log_path, db_path, false);
        assert_eq!(
            without_escape,
            "Die Datenbank konnte nicht geöffnet werden.\n\
             BandCal wird beendet. Die Ursache steht in der Logdatei.\n\
             Log: C:\\ProgramData\\BandCal\\bandcal.log\n\
             Datenbank: Z:\\band\\bandcal.sqlite"
        );
    }

    #[test]
    fn dialog_body_variant_b_states_config_is_preserved() {
        let db_path = Path::new("\\\\nas\\band\\bandcal.sqlite");
        let log_path = Path::new("C:\\ProgramData\\BandCal\\bandcal.log");
        let body = body_variant_b(db_path, log_path);
        assert!(body.contains("Die Einstellung bleibt erhalten"));
        assert!(!body.contains("zurückgesetzt"));
        assert!(!body.contains("zurueckgesetzt"));
    }

    #[test]
    fn dialog_body_variant_c_names_corrupt_backup_path() {
        let corrupt_path =
            Path::new("C:\\ProgramData\\BandCal\\bandcal-config.json.corrupt-20260803");
        let log_path = Path::new("C:\\ProgramData\\BandCal\\bandcal.log");
        let body = body_variant_c(
            corrupt_path,
            log_path,
            crate::config::ConfigProblem::UnparsableBackedUp,
            "kaputt",
        );
        assert!(body.contains("bandcal-config.json.corrupt-20260803"));
    }

    /// Test D: Dialog C behauptet eine Sicherung nur, wenn tatsaechlich eine
    /// angelegt wurde (WR-03/T-B1H-03).
    #[test]
    fn dialog_body_variant_c_only_claims_backup_when_backed_up() {
        use crate::config::ConfigProblem;
        let log_path = Path::new("C:\\ProgramData\\BandCal\\bandcal.log");

        let in_place_path = Path::new("C:\\ProgramData\\BandCal\\bandcal-config.json");
        let in_place_body = body_variant_c(
            in_place_path,
            log_path,
            ConfigProblem::UnparsableInPlace,
            "kaputt",
        );
        assert!(!in_place_body.contains("gesichert als"));

        let unreadable_path = Path::new("C:\\ProgramData\\BandCal\\bandcal-config.json");
        let unreadable_reason = "Zugriff verweigert (os error 5)";
        let unreadable_body = body_variant_c(
            unreadable_path,
            log_path,
            ConfigProblem::Unreadable,
            unreadable_reason,
        );
        assert!(!unreadable_body.contains("gesichert als"));
        assert!(unreadable_body.contains(unreadable_reason));

        let backed_up_path =
            Path::new("C:\\ProgramData\\BandCal\\bandcal-config.json.corrupt-20260804");
        let backed_up_body = body_variant_c(
            backed_up_path,
            log_path,
            ConfigProblem::UnparsableBackedUp,
            "kaputt",
        );
        assert!(backed_up_body.contains("gesichert als"));
    }

    #[test]
    fn dialog_body_variant_d_announces_restart() {
        let log_path = Path::new("C:\\ProgramData\\BandCal\\bandcal.log");
        let body = body_variant_d("Datei konnte nicht kopiert werden", log_path);
        assert!(body.contains("wird jetzt neu gestartet"));
        assert!(body.contains("Datei konnte nicht kopiert werden"));
    }

    /// Test A: `body_variant_e` enthaelt den freien Fehlertext und den
    /// Log-Pfad.
    #[test]
    fn dialog_body_variant_e_names_error_and_log() {
        let log_path = Path::new("C:\\ProgramData\\BandCal\\bandcal.log");
        let body = body_variant_e("WebView2 nicht gefunden", log_path);
        assert!(body.contains("WebView2 nicht gefunden"));
        assert!(body.contains("Log: C:\\ProgramData\\BandCal\\bandcal.log"));
    }

    /// Test B: der Body verspricht keinen Neustart -- Abgrenzung zu
    /// Variante D, die genau das zusagt.
    #[test]
    fn dialog_body_variant_e_does_not_promise_restart() {
        let log_path = Path::new("C:\\ProgramData\\BandCal\\bandcal.log");
        let body = body_variant_e("WebView2 nicht gefunden", log_path);
        assert!(!body.contains("neu gestartet"));
    }
}

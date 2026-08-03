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

/// Body für Variante A -- DB-/Migrationsfehler (D-02). Wörtlich aus
/// `04-UI-SPEC.md` S1 übernommen.
pub fn body_variant_a(log_path: &Path, db_path: &Path) -> String {
    format!(
        "Die Datenbank konnte nicht geöffnet werden.\n\
         BandCal wird beendet. Die Ursache steht in der Logdatei.\n\
         Log: {}\n\
         Datenbank: {}",
        log_path.display(),
        db_path.display()
    )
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

/// Body für Variante C -- `bandcal-config.json` unparsebar (D-06).
pub fn body_variant_c(corrupt_path: &Path, log_path: &Path) -> String {
    format!(
        "Die Konfigurationsdatei ist beschädigt und konnte nicht gelesen werden.\n\
         Sie wurde gesichert als: {}\n\
         \n\
         BandCal kann mit den Standardeinstellungen starten (Standard-Speicherort der Datenbank).\n\
         Log: {}",
        corrupt_path.display(),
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
pub fn show_variant_a(log_path: &Path, db_path: &Path) -> StartupChoice {
    let body = body_variant_a(log_path, db_path);
    let result = show_blocking_error(
        "BandCal",
        &body,
        MessageButtons::YesNoCancelCustom(
            BTN_LOG_OEFFNEN.to_string(),
            BTN_ORDNER_OEFFNEN.to_string(),
            BTN_BEENDEN.to_string(),
        ),
    );
    match result {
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

/// Variante C -- `bandcal-config.json` unparsebar. Nur zwei Buttons.
pub fn show_variant_c(corrupt_path: &Path, log_path: &Path) -> StartupChoice {
    let body = body_variant_c(corrupt_path, log_path);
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

/// Dünner Wrapper auf `crate::logging::log_directory().join("bandcal.log")`,
/// damit alle vier Dialogvarianten denselben Log-Pfad nennen.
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
        let body = body_variant_a(log_path, db_path);
        assert!(body.contains("Log: C:\\ProgramData\\BandCal\\bandcal.log"));
        assert!(body.contains("Datenbank: C:\\ProgramData\\BandCal\\bandcal.sqlite"));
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
        let body = body_variant_c(corrupt_path, log_path);
        assert!(body.contains("bandcal-config.json.corrupt-20260803"));
    }

    #[test]
    fn dialog_body_variant_d_announces_restart() {
        let log_path = Path::new("C:\\ProgramData\\BandCal\\bandcal.log");
        let body = body_variant_d("Datei konnte nicht kopiert werden", log_path);
        assert!(body.contains("wird jetzt neu gestartet"));
        assert!(body.contains("Datei konnte nicht kopiert werden"));
    }
}

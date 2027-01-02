pub mod caldav;
mod commands;
pub mod config;
mod crypto;
pub mod dateutil;
mod db;
mod error;
pub mod feed_url;
mod guards;
pub mod ics;
mod ics_guard;
mod import_check;
mod logging;
mod native_dialog;
mod net_safety;
pub mod recurrence;
mod send_activity;
mod server_trust;
mod window_position;

use db::{setup_db, AppState, StartupError};
use native_dialog::StartupChoice;
use send_activity::CloseDecision;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use tauri::Manager;
use tauri_plugin_window_state::{StateFlags, WindowExt};

/// D-07: Was das Window-State-Plugin speichert und wiederherstellt: alles außer
/// `VISIBLE`, sonst zeigte es das Fenster selbst. Gespeichert wird auch
/// `MAXIMIZED`, wiederhergestellt wird es in `reveal_main_window` ohne das
/// Plugin.
fn window_state_flags() -> StateFlags {
    StateFlags::all().difference(StateFlags::VISIBLE)
}

/// BEFUND-01: Zeigt das beim Start versteckte Hauptfenster `main`.
///
/// `reload`: Webview zuvor neu laden. Noetig, wenn ein Startdialog lief -- das
/// versteckte Webview hat dann schon geladen und seine ersten invoke()-Aufrufe
/// (Einstellungen, Termine, ...) mit `state not managed` verloren; ohne Reload
/// bliebe die UI leer bzw. voller Fehler-Toasts. Der Reload laeuft NACH
/// `app.manage`, daher sieht die neue Seite einen vollstaendigen State.
///
/// Fehlerpfad: `show()` wird einmal wiederholt; scheitert auch das (oder fehlt
/// das Fenster), kommt `Err` zurueck und der Aufrufer beendet die App mit
/// Dialog statt als unsichtbarer Prozess weiterzulaufen. Ein fehlgeschlagener
/// Reload ist dagegen nicht fatal (sichtbare App mit Toasts schlaegt Geisterprozess).
fn reveal_main_window(app: &tauri::AppHandle, reload: bool) -> Result<(), String> {
    let window = app
        .get_webview_window("main")
        .ok_or_else(|| "Hauptfenster `main` nicht gefunden".to_string())?;

    if reload {
        if let Err(e) = window.reload() {
            log::error!("Webview-Reload vor dem Anzeigen fehlgeschlagen: {}", e);
            if let Err(e2) = window.eval("window.location.reload()") {
                log::error!("Webview-Reload (eval-Fallback) fehlgeschlagen: {}", e2);
            }
        }
    }

    // D-08: Größe und Position erst jetzt, nach dem Datenbank-Setup. D-45: ohne
    // `MAXIMIZED`, denn `maximize()` zeigt ein verstecktes Fenster kurz und
    // versteckt es wieder. Das Plugin setzt dann die Position des normalen
    // Fensters, dahin führt „Wiederherstellen“.
    let maximized = window_position::saved_maximized(app);
    if let Err(e) = window.restore_state(window_state_flags().difference(StateFlags::MAXIMIZED)) {
        log::warn!("Fensterzustand nicht wiederhergestellt: {}", e);
    }

    // Zwischen `show_maximized` und `show()` darf kein Fensteraufruf stehen.
    if maximized {
        if let Err(e) = window_position::show_maximized(&window) {
            log::warn!("Hauptfenster nicht maximiert: {}", e);
        }
    }
    if let Err(e) = window.show() {
        log::error!("Hauptfenster show() fehlgeschlagen, zweiter Versuch: {}", e);
        window
            .show()
            .map_err(|e2| format!("Hauptfenster konnte nicht angezeigt werden: {}", e2))?;
    }
    if let Err(e) = window.set_focus() {
        log::warn!("Hauptfenster set_focus() fehlgeschlagen: {}", e);
    }
    Ok(())
}

/// D-11: Reaktion auf einen zweiten Start: nur das vorhandene Fenster nach vorn
/// holen. Sichtbar gemacht wird es hier nie, sonst erschiene es vor dem
/// Datenbank-Setup (BEFUND-01: `main` startet versteckt).
fn focus_running_window(app: &tauri::AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    if let Err(e) = window.unminimize() {
        log::warn!("Zweiter Start: unminimize() fehlgeschlagen: {}", e);
    }
    if let Err(e) = window.set_focus() {
        log::warn!("Zweiter Start: set_focus() fehlgeschlagen: {}", e);
    }
}

const KEEP_SENDING: &str = "Weiter senden";
const CLOSE_ANYWAY: &str = "Trotzdem schließen";

/// Nur der ausdrückliche Klick schließt; ESC, X und jeder Fehler nicht.
fn closes_window(answer: &rfd::MessageDialogResult) -> bool {
    matches!(answer, rfd::MessageDialogResult::Custom(label) if label == CLOSE_ANYWAY)
}

/// D-24 / SC6: Fragt nach, bevor das Fenster während eines Mailversands
/// schließt (X, Alt+F4). Läuft in der Ereignisschleife und darf deshalb nie
/// blockieren.
///
/// Windows wählt den ersten Knopf vor, Enter löst ihn aus. Deshalb steht
/// „Weiter senden“ vorn, und nur der Klick auf „Trotzdem schließen“ schließt.
/// ESC und X im Dialog liefern `Cancel`, senden also ebenfalls weiter. Über das
/// Dialog-Plugin geht das nicht: Es meldet nur Ja oder Nein und könnte ESC bei
/// dieser Reihenfolge nicht vom zweiten Knopf unterscheiden.
///
/// `destroy()` löst kein weiteres `CloseRequested` aus. Größe und Position
/// sichert das Window-State-Plugin trotzdem: Es merkt sie sich beim ersten
/// `CloseRequested` und schreibt sie beim Beenden.
fn on_window_event(window: &tauri::Window, event: &tauri::WindowEvent) {
    let tauri::WindowEvent::CloseRequested { api, .. } = event else {
        return;
    };
    let decision = send_activity::close_decision();
    if decision == CloseDecision::Close {
        return;
    }
    api.prevent_close();
    if decision == CloseDecision::Ignore {
        return;
    }
    let target = window.clone();
    let dialog = rfd::AsyncMessageDialog::new()
        .set_title("E-Mails werden noch versendet")
        .set_description(
            "BandCal verschickt gerade E-Mails. Wenn du jetzt schließt, bekommen manche \
             Mitglieder ihre Mail vielleicht nicht oder später doppelt.",
        )
        .set_level(rfd::MessageLevel::Warning)
        .set_buttons(rfd::MessageButtons::OkCancelCustom(
            KEEP_SENDING.into(),
            CLOSE_ANYWAY.into(),
        ))
        .set_parent(window)
        .show();
    tauri::async_runtime::spawn(async move {
        let answer = dialog.await;
        send_activity::dialog_closed();
        if !closes_window(&answer) {
            return;
        }
        if let Err(e) = target.destroy() {
            log::error!("Fenster konnte nicht geschlossen werden: {}", e);
            target.app_handle().exit(0);
        }
    });
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Der Kontext nur einmal: er liefert die Kennung für den Log-Ordner und geht
    // am Ende an `run`.
    let context: tauri::Context<tauri::Wry> = tauri::generate_context!();

    // Initialize logging as the very first thing -- before Tauri builder.
    // If logging init fails, print to stderr but do NOT prevent app startup.
    if let Err(e) = logging::init_logging(&context.config().identifier) {
        eprintln!("Logging konnte nicht initialisiert werden: {}", e);
    }

    // WR-05': `build(context)`-Fehler (z.B. fehlende WebView2-Laufzeitumgebung,
    // gescheiterte Fenster-/Webview-Erstellung) treten VOR der abgesicherten
    // DB-Startschleife auf. Die drei `app.handle().plugin(...)?`-Aufrufe im
    // `setup`-Closure unten bleiben unangetastet -- sie sind auf Windows-Desktop
    // nachweislich infallibel (kein `plugins`-Block in `tauri.conf.json`), und
    // ein Setup-Fehler erreicht diesen `run()`-Fehlerpfad ohnehin nie (Tauri
    // panikt bei einem Setup-Fehler vorher intern). Behandelt wird
    // ausschliesslich der `run()`-Rueckgabewert selbst: `main.rs` baut mit
    // `windows_subsystem = "windows"`, ein `.expect()` waere im Release ein
    // stiller Panic ohne sichtbare Konsole.
    if let Err(e) = tauri::Builder::default()
        // D-10: muss das erste Plugin sein, damit die Zweitinstanz endet, bevor
        // sie Datenbank oder Lösch-Flush berührt. D-12: gilt auch im Debug-Build.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            focus_running_window(app)
        }))
        // D-07: am Builder, damit das Plugin `main` schon beim Anlegen
        // beobachtet. D-08: wiederhergestellt wird erst in `reveal_main_window`.
        .plugin(
            tauri_plugin_window_state::Builder::default()
                .with_state_flags(window_state_flags())
                .skip_initial_state("main")
                .build(),
        )
        // D-45: direkt dahinter, berichtigt die Datei, die das Plugin beim
        // Beenden schreibt.
        .plugin(window_position::plugin())
        .setup(|app| {
            // PERS-03/D-01..D-06: setup_db liefert Result<SetupOutcome, StartupError>
            // statt zu paniken. Bei Err zeigt diese Schleife den blockierenden nativen
            // Startdialog (native_dialog::show_variant_a/b/c) -- EIN Dialog-Pfad bedient
            // alle drei Fehlerarten mit unterschiedlichem Text/Buttons (D-01). "Log
            // öffnen"/"Ordner öffnen"/"Erneut versuchen" sind nicht-terminal: die
            // Schleife läuft danach erneut, statt die App nach einem Blick ins Log
            // stumm zu beenden (Schleifenpflicht, 04-UI-SPEC.md S1).
            let mut force_default = false;
            // WR-02: begleitet force_default und haelt fest, WELCHER
            // Dialog-Arm den Fallback ausgeloest hat -- Quelle fuer den
            // ehrlichen Banner-Text (commands::startup::get_startup_status).
            let mut fallback_reason: Option<db::FallbackReason> = None;
            // BEFUND-01: `true`, sobald mindestens ein Startdialog lief. Nur dann hat
            // das (versteckte) Webview waehrend der Dialog-Nachrichtenschleife schon
            // geladen und seine ersten invoke()-Aufrufe gegen den noch nicht
            // verwalteten AppState abgesetzt -> es muss nach `app.manage` neu laden.
            // Ohne Dialog blockiert `block_on` die Nachrichtenschleife bis zum Ende
            // von `setup`, das Webview laedt dann erst nach `app.manage`.
            let mut dialog_shown = false;
            let outcome = loop {
                match tauri::async_runtime::block_on(setup_db(app, force_default)) {
                    Ok(outcome) => break outcome,
                    Err(StartupError::Database { message, db_path }) => {
                        dialog_shown = true;
                        log::error!(
                            "Datenbank-Fehler beim Start: {} (Pfad: {})",
                            message,
                            db_path.display()
                        );
                        let log_path = native_dialog::log_file_path();
                        // WR-02a: steht in der Config ein Custom-DB-Pfad, dessen
                        // Elternordner erreichbar, dessen Datei aber nicht
                        // oeffenbar/migrierbar ist, bietet Variante A einen
                        // Ausweg auf die Standard-DB (sonst waere die App bis zum
                        // manuellen Loeschen der Config unbenutzbar). Laesst sich
                        // das App-Datenverzeichnis nicht aufloesen, gibt es auch
                        // keine lesbare Config -> kein Angebot, konservativ.
                        let escape = app
                            .path()
                            .app_data_dir()
                            .ok()
                            .map(|dir| db::standard_db_escape_available(&dir, force_default))
                            .unwrap_or(false);
                        match native_dialog::show_variant_a(&log_path, &db_path, escape) {
                            StartupChoice::LogOeffnen => {
                                native_dialog::open_path_best_effort(&log_path);
                                continue;
                            }
                            StartupChoice::OrdnerOeffnen => {
                                // Datenbank und Sicherungen liegen im
                                // App-Datenordner, das Log eine Ebene tiefer.
                                let data_dir = app.path().app_data_dir().ok();
                                let log_dir = log_path.parent().unwrap_or(&log_path);
                                native_dialog::open_path_best_effort(
                                    data_dir.as_deref().unwrap_or(log_dir),
                                );
                                continue;
                            }
                            // D-04: gilt nur fuer diesen Prozess; die Config
                            // behaelt den Custom-Pfad (WR-02a).
                            StartupChoice::StandardDb => {
                                force_default = true;
                                fallback_reason = Some(db::FallbackReason::Database);
                                continue;
                            }
                            // "Beenden" oder Fenster-X/ESC -- D-02: der Dialog meldet
                            // und hilft, er repariert nicht. Bei Standard-DB (kein
                            // hinterlegter Custom-Pfad) bleibt force_default hier
                            // bewusst unveraendert: ein DB-/Migrationsfehler wird
                            // nicht durch einen anderen Speicherort behoben. Bei
                            // einem hinterlegten Custom-Pfad ist der Speicherort
                            // sehr wohl die Ursache -- dafuer existiert seit WR-02a
                            // der `StandardDb`-Zweig oben, nicht dieser Auffangfall.
                            _ => std::process::exit(1),
                        }
                    }
                    Err(StartupError::UnreachablePath { requested }) => {
                        dialog_shown = true;
                        log::error!(
                            "Benutzerdefinierter Datenbank-Pfad beim Start nicht erreichbar: {}",
                            requested.display()
                        );
                        let log_path = native_dialog::log_file_path();
                        match native_dialog::show_variant_b(&requested, &log_path) {
                            // D-03: "Erneut versuchen" wiederholt die Pfadpruefung --
                            // force_default bleibt false, die Config wurde nie
                            // angefasst.
                            StartupChoice::ErneutVersuchen => continue,
                            // D-04: gilt nur fuer diesen Prozess; die Config behaelt
                            // den Custom-Pfad.
                            StartupChoice::StandardDb => {
                                force_default = true;
                                fallback_reason = Some(db::FallbackReason::Unreachable);
                                continue;
                            }
                            _ => std::process::exit(1),
                        }
                    }
                    Err(StartupError::ConfigProblem {
                        path,
                        reason,
                        problem,
                    }) => {
                        dialog_shown = true;
                        log::error!(
                            "Konfigurationsdatei beim Start nicht verwendbar: {} ({:?}: {})",
                            path.display(),
                            problem,
                            reason
                        );
                        let log_path = native_dialog::log_file_path();
                        match native_dialog::show_variant_c(&path, &log_path, problem, &reason) {
                            StartupChoice::StandardVerwenden => {
                                force_default = true;
                                // WR-02: fallback_reason bleibt None -- ein
                                // Config-Problem, das ueber diesen Dialog mit
                                // force_default aufgeloest wird, bildet
                                // resolve_db_target ohnehin auf
                                // DbConfig::default() ab (siehe force_default-
                                // Zweig dort); fallback_from wird dadurch
                                // ebenfalls None, es entsteht also gar kein
                                // Banner, das einen Grund braeuchte.
                                continue;
                            }
                            _ => std::process::exit(1),
                        }
                    }
                }
            };

            // SEC-06 / D-25: bestätigte Server laden, bevor ein Command läuft.
            // Ohne App-Datenordner bleibt alles gesperrt.
            // Beim ersten Start nach dem Update übernimmt BandCal die vorhandenen
            // Ziele ohne Rückfrage.
            match app.path().app_data_dir() {
                Ok(data_dir) => {
                    let local_dir = app.path().app_local_data_dir().ok();
                    if local_dir.is_none() {
                        log::warn!("Bestätigte Server: kein lokaler Datenordner");
                    }
                    server_trust::init(&data_dir, local_dir.as_deref());
                    let fallback = force_default || outcome.fallback_from.is_some();
                    tauri::async_runtime::block_on(server_trust::adopt_on_first_start(
                        &outcome.pool,
                        fallback,
                    ));
                }
                Err(_) => log::warn!("Bestätigte Server: kein App-Datenordner"),
            }

            // Register the database pool in Tauri's managed state so all commands can access it
            app.manage(AppState {
                db: outcome.pool,
                db_path: outcome.db_path,
                sync_cancel: Arc::new(AtomicBool::new(false)),
                sync_lock: Arc::new(tokio::sync::Mutex::new(())),
                startup_fallback_from: outcome.fallback_from,
                startup_fallback_reason: fallback_reason,
                credentials_unreadable: Arc::new(AtomicBool::new(outcome.credentials_unreadable)),
            });
            // D-13: im Ordnerdialog gewählter Speicherort bei einem Konflikt.
            app.manage(commands::settings::PendingDbFolder::default());

            log::info!("Tauri-Setup abgeschlossen, Datenbank initialisiert");

            // Register the dialog plugin (for native file save/open dialogs)
            app.handle().plugin(tauri_plugin_dialog::init())?;

            // Register the opener plugin (for opening URLs/files)
            app.handle().plugin(tauri_plugin_opener::init())?;

            // Register the process plugin (for app restart after factory reset)
            app.handle().plugin(tauri_plugin_process::init())?;

            // BEFUND-01: Das Hauptfenster startet versteckt (`visible: false` in
            // tauri.conf.json) und wird erst hier -- nach erfolgreichem Setup und
            // vollstaendig registriertem State/Plugins -- gezeigt. Scheitert das, darf
            // die App nicht als unsichtbarer Geisterprozess weiterlaufen.
            if let Err(e) = reveal_main_window(app.handle(), dialog_shown) {
                log::error!("Hauptfenster konnte nicht angezeigt werden: {}", e);
                native_dialog::show_variant_e(&e, &native_dialog::log_file_path());
                std::process::exit(1);
            }

            Ok(())
        })
        .on_window_event(on_window_event)
        .invoke_handler(tauri::generate_handler![
            commands::settings::get_settings,
            commands::settings::reveal_password,
            commands::settings::update_setting,
            commands::settings::send_test_email,
            commands::settings::save_smtp_server,
            commands::settings::confirm_smtp_server,
            commands::members::list_members,
            commands::members::create_member,
            commands::members::update_member,
            commands::members::toggle_member_active,
            commands::members::delete_member,
            commands::feeds::validate_feed,
            commands::feeds::add_member_feed,
            commands::feeds::list_member_feeds,
            commands::feeds::toggle_member_feed,
            commands::feeds::delete_member_feed,
            commands::feeds::update_member_feed_filter,
            commands::events::create_event,
            commands::events::update_event,
            commands::events::update_event_status,
            commands::events::list_events,
            commands::events::get_event_members,
            commands::events::get_event_members_batch,
            commands::events::delete_event,
            commands::events::event_delete_removes_icloud_original,
            commands::events::cancel_and_delete_event,
            commands::blockers::sync_all_feeds,
            commands::blockers::sync_single_member_feed,
            commands::blockers::cancel_sync,
            commands::blockers::create_blocker,
            commands::blockers::list_blockers,
            commands::blockers::update_blocker,
            commands::blockers::delete_blocker,
            commands::blockers::restore_blockers,
            commands::blockers::get_blocker_series_scope,
            commands::mail::check_send_conflicts,
            commands::mail::get_event_send_status,
            commands::mail::get_send_statuses_batch,
            commands::mail::send_event_invitation,
            commands::mail::send_event_cancel,
            commands::conflicts::check_conflicts,
            commands::conflicts::get_dashboard_stats,
            commands::conflicts::get_conflicts_for_events,
            commands::settings::upload_band_logo,
            commands::settings::get_band_logo,
            commands::settings::remove_band_logo,
            commands::settings::get_reset_counts,
            commands::settings::get_reset_files,
            commands::settings::factory_reset,
            commands::settings::restart_app,
            commands::settings::export_database,
            commands::settings::import_database,
            commands::settings::get_db_path,
            commands::settings::change_db_path,
            commands::settings::apply_db_path_change,
            commands::settings::reset_db_path,
            commands::settings::list_backups,
            commands::settings::restore_backup,
            commands::caldav::test_caldav_connection,
            commands::caldav::confirm_caldav_server,
            commands::caldav::select_caldav_calendar,
            commands::caldav::select_caldav_blocker_calendar,
            commands::caldav::disconnect_caldav,
            commands::caldav::sync_caldav,
            commands::caldav::list_icloud_events,
            commands::caldav::forward_icloud_event,
            commands::caldav::create_event_from_icloud,
            commands::caldav::check_icloud_changes,
            commands::caldav::push_blockers_to_caldav,
            commands::caldav::push_events_to_caldav,
            commands::caldav::sync_caldav_blockers,
            commands::caldav::get_icloud_transfer_question,
            commands::caldav::answer_icloud_transfer,
            commands::sync::full_sync,
            commands::sync::get_caldav_repush_pending,
            commands::startup::get_startup_status,
            commands::startup::ack_credential_warning,
        ])
        .run(context)
    {
        log::error!("BandCal konnte nicht gestartet werden: {}", e);
        let log_path = native_dialog::log_file_path();
        native_dialog::show_variant_e(&e.to_string(), &log_path);
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    /// SC6 / D-24: Fensterereignis und nativer Dialog laufen ohne echte App
    /// nicht, deshalb ein Quelltext-Scan. Er sichert: nie blockieren, das
    /// Schließen wird vor dem Dialog verhindert (auch beim zweiten Wunsch), der
    /// Dialog wird immer abgemeldet, und „Weiter senden“ ist vorausgewählt.
    #[test]
    fn sc6_close_handler_never_blocks() {
        // core.autocrlf=true: der Arbeitsbaum kann CRLF sein.
        let src = include_str!("lib.rs").replace("\r\n", "\n");
        // Ohne die Testhälfte, sonst träfen die Suchmuster sich selbst.
        let prod = src
            .split("#[cfg(test)]\nmod tests")
            .next()
            .expect("production part");
        assert!(
            prod.contains(".on_window_event(on_window_event)"),
            "Handler ist am Builder registriert"
        );
        let start = prod.find("\nfn on_window_event(").expect("handler present");
        let body = &prod[start..];
        let body = &body[..body.find("\n}\n").expect("end of function")];
        let at = |needle: &str| {
            body.find(needle)
                .unwrap_or_else(|| panic!("handler must contain {needle}"))
        };

        assert!(at("send_activity::close_decision()") < at("api.prevent_close()"));
        assert!(
            at("api.prevent_close()") < at(".show("),
            "erst das Schließen verhindern, dann fragen"
        );
        assert!(!body.contains("blocking_"), "keine blockierende Variante");
        assert!(at(".show(") < at("send_activity::dialog_closed()"));
        assert!(at("api.prevent_close()") < at("CloseDecision::Ignore"));
        assert!(at("send_activity::dialog_closed()") < at("if !closes_window("));
        assert!(at("if !closes_window(") < at(".destroy()"));

        let compact: String = body.split_whitespace().collect();
        assert!(
            compact.contains("OkCancelCustom(KEEP_SENDING.into(),CLOSE_ANYWAY.into()"),
            "der vorausgewählte erste Knopf ist „Weiter senden“"
        );
        assert!(
            compact.contains("if!closes_window(&answer){return;}"),
            "ohne Bestätigung läuft der Versand weiter"
        );
    }

    /// SC6: Enter („Weiter senden“) und ESC (`Cancel`) lassen den Versand laufen.
    #[test]
    fn sc6_only_explicit_button_closes_window() {
        use rfd::MessageDialogResult as Answer;
        assert!(super::closes_window(&Answer::Custom(
            super::CLOSE_ANYWAY.into()
        )));
        for keep in [
            Answer::Custom(super::KEEP_SENDING.into()),
            Answer::Cancel,
            Answer::Ok,
            Answer::Yes,
            Answer::No,
        ] {
            assert!(!super::closes_window(&keep), "{keep:?}");
        }
    }

    /// Produktivteil einer Quelle ohne Kommentarzeilen, für die SC3-Scans.
    fn production_code(src: &str) -> String {
        // core.autocrlf=true: der Arbeitsbaum kann CRLF sein.
        let src = src.replace("\r\n", "\n");
        src.split("#[cfg(test)]\nmod tests")
            .next()
            .expect("production part")
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .map(|line| format!("{line}\n"))
            .collect()
    }

    /// SC3 / D-10 bis D-12: Ein zweiter Start lässt sich ohne echte App nicht
    /// auslösen, deshalb ein Quelltext-Scan. Er sichert: die Einzelinstanz ist
    /// das erste Plugin, ohne Ausnahme für Debug-Builds, und der Callback macht
    /// das Fenster nie sichtbar.
    #[test]
    fn sc3_single_instance_first_and_never_shows() {
        let prod = production_code(include_str!("lib.rs"));
        // Ab dem Builder: nur seine Kette zählt.
        let builder = &prod[prod.find("tauri::Builder::default()").expect("builder")..];
        let compact: String = builder.split_whitespace().collect();
        assert!(
            compact.starts_with(
                "tauri::Builder::default().plugin(tauri_plugin_single_instance::init(\
                 |app,_args,_cwd|{focus_running_window(app)}))"
            ),
            "die Einzelinstanz ist das erste Glied der Builder-Kette"
        );

        let start = prod
            .find("\nfn focus_running_window(")
            .expect("callback function");
        let body = &prod[start..];
        let body = &body[..body.find("\n}\n").expect("end of function")];
        assert!(body.contains(".unminimize()"));
        assert!(body.contains(".set_focus()"));
        assert!(!body.contains("show"), "D-11: das Fenster wird nie gezeigt");
        assert!(!body.contains("reveal_main_window"));
    }

    /// SC2 / D-07, D-08: Ob das echte Fenster Größe und Position wiederbekommt,
    /// zeigt erst der Live-Lauf. Der Scan sichert die Verdrahtung: das Plugin
    /// hängt am Builder (im `setup` wäre `main` schon gebaut), lässt `main` beim
    /// Anlegen in Ruhe, und wiederhergestellt wird erst vor dem Anzeigen.
    #[test]
    fn sc2_window_state_wiring() {
        fn at(code: &str, needle: &str) -> usize {
            code.find(needle)
                .unwrap_or_else(|| panic!("{needle} fehlt"))
        }
        let prod = production_code(include_str!("lib.rs"));
        // Ab dem Builder: nur seine Kette zählt.
        let builder = &prod[at(&prod, "tauri::Builder::default()")..];
        let chain: String = builder.split_whitespace().collect();

        let single = at(&chain, ".plugin(tauri_plugin_single_instance::init(");
        let state = at(
            &chain,
            ".plugin(tauri_plugin_window_state::Builder::default()",
        );
        let setup = at(&chain, ".setup(");
        assert!(
            single < state && state < setup,
            "window-state hängt zwischen Einzelinstanz und `setup` am Builder"
        );
        let registration = &chain[state..setup];
        assert!(registration.contains(".skip_initial_state(\"main\")"));
        assert!(registration.contains(".with_state_flags(window_state_flags())"));

        let setup_body = &chain[setup..at(&chain, ".on_window_event(on_window_event)")];
        assert!(!setup_body.contains("tauri_plugin_window_state"));
        assert!(
            at(setup_body, "app.manage(AppState{") < at(setup_body, "reveal_main_window("),
            "angezeigt wird erst nach dem Datenbank-Setup"
        );

        let reveal = &prod[at(&prod, "\nfn reveal_main_window(")..];
        let reveal: String = reveal[..at(reveal, "\n}\n")].split_whitespace().collect();
        // D-45: `MAXIMIZED` beim Wiederherstellen ließe das Fenster flackern.
        let restore = at(
            &reveal,
            ".restore_state(window_state_flags().difference(StateFlags::MAXIMIZED))",
        );
        let maximized = at(&reveal, "window_position::show_maximized(&window)");
        assert!(
            restore < maximized && maximized < at(&reveal, ".show()"),
            "erst Größe und Position setzen, dann anzeigen"
        );
        assert!(
            !reveal.contains(".maximize("),
            "zeigt ein verstecktes Fenster nur kurz"
        );
        assert!(
            state < at(&chain, ".plugin(window_position::plugin())"),
            "berichtigt wird die Datei, die window-state zuvor geschrieben hat"
        );
        assert_eq!(
            prod.matches("restore_state(").count(),
            1,
            "wiederhergestellt wird nur an dieser Stelle"
        );
    }

    /// SC2 / D-07: Mit `VISIBLE` zeigte das Plugin das Fenster selbst, also vor
    /// dem Datenbank-Setup (BEFUND-01).
    #[test]
    fn sc2_window_state_flags() {
        use tauri_plugin_window_state::StateFlags;
        let flags = super::window_state_flags();
        for wanted in [
            StateFlags::SIZE,
            StateFlags::POSITION,
            StateFlags::MAXIMIZED,
        ] {
            assert!(flags.contains(wanted), "{wanted:?} fehlt");
        }
        assert!(!flags.contains(StateFlags::VISIBLE), "VISIBLE ist verboten");
    }

    /// SC2 / BEFUND-01: `skip_initial_state` und `restore_state` vor dem Anzeigen
    /// helfen nur, wenn `main` versteckt startet.
    #[test]
    fn sc2_main_window_starts_hidden() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).expect("tauri.conf.json");
        let main = config["app"]["windows"]
            .as_array()
            .expect("windows")
            .iter()
            .find(|window| window["label"] == "main")
            .expect("window main");
        assert_eq!(main["visible"].as_bool(), Some(false));
    }

    /// SC3 / D-13: `restart()` gibt die Sperre der Einzelinstanz nur frei, wenn
    /// es abseits des Main-Threads läuft. Synchrone Funktionen laufen als
    /// Command auf dem Main-Thread.
    #[test]
    fn sc3_restart_only_from_async() {
        const HELPER: &str = "restart_after_post_close_failure";
        let restarts = |code: &str| code.contains(".restart()") || code.contains("::restart(");

        let lib = production_code(include_str!("lib.rs"));
        assert!(
            !restarts(&lib) && !lib.contains(HELPER),
            "lib.rs startet nie neu"
        );

        let settings = production_code(include_str!("commands/settings.rs"));
        assert!(!settings.contains("run_on_main_thread"));
        let (mut name, mut is_async) = ("", false);
        let (mut restart_calls, mut helper_calls) = (0, 0);
        for line in settings.lines() {
            let mut head = line.trim_start();
            for visibility in ["pub(crate) ", "pub(super) ", "pub "] {
                head = head.strip_prefix(visibility).unwrap_or(head);
            }
            let declared_async = head.starts_with("async ");
            head = head.strip_prefix("async ").unwrap_or(head);
            if let Some(rest) = head.strip_prefix("fn ") {
                name = rest.split(['(', '<']).next().unwrap_or(rest);
                is_async = declared_async;
                if name == HELPER {
                    continue;
                }
            }
            if restarts(line) {
                restart_calls += 1;
                assert!(
                    is_async || name == HELPER,
                    "restart() in synchroner fn {name}"
                );
            }
            if line.contains(HELPER) {
                helper_calls += 1;
                assert!(is_async, "{HELPER} aus synchroner fn {name}");
            }
        }
        assert!(restart_calls > 0 && helper_calls > 0, "der Scan greift");
    }
}

pub mod caldav;
mod commands;
pub mod config;
mod crypto;
pub mod dateutil;
mod db;
mod error;
pub mod feed_url;
pub mod ics;
mod logging;
mod native_dialog;
mod net_safety;
pub mod recurrence;

use db::{setup_db, AppState};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use tauri::Manager;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Initialize logging as the very first thing -- before Tauri builder.
    // If logging init fails, print to stderr but do NOT prevent app startup.
    if let Err(e) = logging::init_logging() {
        eprintln!("Logging konnte nicht initialisiert werden: {}", e);
    }

    tauri::Builder::default()
        .setup(|app| {
            // Initialize the SQLite database asynchronously within Tauri's async runtime.
            //
            // ZWISCHENSTAND (Task 04-02-T2): setup_db liefert jetzt Result<SetupOutcome,
            // StartupError> statt zu paniken (PERS-03) -- die eigentliche Startdialog-
            // Fehlerschleife (native_dialog::show_variant_a/b/c, D-01..D-06) wird erst in
            // Task 04-02-T3 verdrahtet. Bis dahin bleibt der Fehlerpfad ein kontrolliertes
            // log::error! + panic!, damit die Datenbank-Initialisierung selbst bereits
            // panic-frei ist (die sechs expect/panic!-Stellen aus db.rs sind restlos
            // entfernt), auch wenn der Produktionspfad zum Dialog noch fehlt.
            let outcome = match tauri::async_runtime::block_on(setup_db(app, false)) {
                Ok(outcome) => outcome,
                Err(e) => {
                    log::error!("Datenbank-Initialisierung fehlgeschlagen: {:?}", e);
                    panic!("Datenbank-Initialisierung fehlgeschlagen: {:?}", e);
                }
            };

            // Register the database pool in Tauri's managed state so all commands can access it
            app.manage(AppState {
                db: outcome.pool,
                db_path: outcome.db_path,
                sync_cancel: Arc::new(AtomicBool::new(false)),
                sync_lock: Arc::new(tokio::sync::Mutex::new(())),
                startup_fallback_from: outcome.fallback_from,
                credentials_unreadable: Arc::new(AtomicBool::new(false)),
            });

            log::info!("Tauri-Setup abgeschlossen, Datenbank initialisiert");

            // Register the dialog plugin (for native file save/open dialogs)
            app.handle().plugin(tauri_plugin_dialog::init())?;

            // Register the window-state plugin (desktop only)
            // This persists window size and position across restarts
            #[cfg(desktop)]
            app.handle()
                .plugin(tauri_plugin_window_state::Builder::default().build())?;

            // Register the opener plugin (for opening URLs/files)
            app.handle().plugin(tauri_plugin_opener::init())?;

            // Register the process plugin (for app restart after factory reset)
            app.handle().plugin(tauri_plugin_process::init())?;

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::settings::get_settings,
            commands::settings::reveal_password,
            commands::settings::update_setting,
            commands::settings::send_test_email,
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
            commands::events::cancel_and_delete_event,
            commands::blockers::sync_all_feeds,
            commands::blockers::sync_single_member_feed,
            commands::blockers::cancel_sync,
            commands::blockers::create_blocker,
            commands::blockers::list_blockers,
            commands::blockers::update_blocker,
            commands::blockers::delete_blocker,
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
            commands::settings::factory_reset,
            commands::settings::export_database,
            commands::settings::import_database,
            commands::settings::get_db_path,
            commands::settings::change_db_path,
            commands::settings::apply_db_path_change,
            commands::settings::reset_db_path,
            commands::caldav::test_caldav_connection,
            commands::caldav::select_caldav_calendar,
            commands::caldav::select_caldav_blocker_calendar,
            commands::caldav::disconnect_caldav,
            commands::caldav::sync_caldav,
            commands::caldav::list_icloud_events,
            commands::caldav::forward_icloud_event,
            commands::caldav::check_icloud_changes,
            commands::caldav::push_blockers_to_caldav,
            commands::caldav::push_events_to_caldav,
            commands::caldav::sync_caldav_blockers,
            commands::sync::full_sync,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

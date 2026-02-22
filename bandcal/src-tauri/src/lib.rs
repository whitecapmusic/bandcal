mod db;
mod error;
mod commands;

use db::{AppState, setup_db};
use tauri::Manager;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            // Initialize the SQLite database asynchronously within Tauri's async runtime
            let db = tauri::async_runtime::block_on(setup_db(app));

            // Register the database pool in Tauri's managed state so all commands can access it
            app.manage(AppState { db });

            // Register the window-state plugin (desktop only)
            // This persists window size and position across restarts
            #[cfg(desktop)]
            app.handle().plugin(
                tauri_plugin_window_state::Builder::default().build()
            )?;

            // Register the opener plugin (for opening URLs/files)
            app.handle().plugin(tauri_plugin_opener::init())?;

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::settings::get_settings,
            commands::settings::update_setting,
            commands::settings::send_test_email,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

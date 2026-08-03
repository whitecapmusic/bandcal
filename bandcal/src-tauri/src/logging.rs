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
    let mut dispatch = fern::Dispatch::new()
        .format(|out, message, record| {
            out.finish(format_args!(
                "[{}][{}][{}] {}",
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
                record.level(),
                record.target(),
                message
            ));
        })
        // bandcal_lib crate: DEBUG and above
        .level(log::LevelFilter::Warn)
        .level_for("bandcal_lib", log::LevelFilter::Debug)
        // File output (always)
        .chain(log_file);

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

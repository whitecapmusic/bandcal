use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Serialize, Deserialize, Default)]
pub struct DbConfig {
    pub db_path: Option<String>,
}

const CONFIG_FILENAME: &str = "bandcal-config.json";

pub fn config_path(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join(CONFIG_FILENAME)
}

pub fn read_config(app_data_dir: &Path) -> DbConfig {
    let path = config_path(app_data_dir);
    match std::fs::read_to_string(&path) {
        Ok(json) => serde_json::from_str(&json).unwrap_or_default(),
        Err(_) => DbConfig::default(),
    }
}

pub fn write_config(app_data_dir: &Path, config: &DbConfig) -> std::io::Result<()> {
    std::fs::create_dir_all(app_data_dir)?;
    let json = serde_json::to_string_pretty(config)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
    std::fs::write(config_path(app_data_dir), json)
}

/// Detect if a path is a network/UNC path.
/// On Windows: starts with `\\` (UNC) or `//`.
/// Conservative: only detect UNC paths (\\server\share).
pub fn is_network_path(path: &Path) -> bool {
    let s = path.to_string_lossy();
    s.starts_with("\\\\") || s.starts_with("//")
}

use tauri::State;
use crate::{db::AppState, error::{AppError, Result}};

/// Mirrors the `settings` table schema exactly.
/// All columns are present; nullable columns use `Option<String>`.
#[derive(Debug, serde::Serialize, serde::Deserialize, sqlx::FromRow)]
pub struct Settings {
    pub id: i64,
    pub theme: String,
    pub timezone: String,
    pub organizer_name: String,
    pub organizer_email: String,
    pub smtp_host: String,
    pub smtp_port: i64,
    pub smtp_user: String,
    pub smtp_password: String,
    pub smtp_encryption: String,
    pub smtp_last_test_at: Option<String>,
    pub smtp_last_test_ok: i64,
    pub sidebar_collapsed: i64,
}

/// Fetch the singleton settings row (id = 1).
///
/// Returns the full settings struct. The row is guaranteed to exist because
/// the migration inserts it with `INSERT OR IGNORE INTO settings (id) VALUES (1)`.
#[tauri::command]
pub async fn get_settings(state: State<'_, AppState>) -> Result<Settings> {
    let settings = sqlx::query_as::<_, Settings>(
        "SELECT id, theme, timezone, organizer_name, organizer_email, \
         smtp_host, smtp_port, smtp_user, smtp_password, smtp_encryption, \
         smtp_last_test_at, smtp_last_test_ok, sidebar_collapsed \
         FROM settings WHERE id = 1"
    )
    .fetch_one(&state.db)
    .await?;

    Ok(settings)
}

/// Update a single setting by key name.
///
/// Only known, safe column names are accepted. Unknown keys return an error
/// rather than allowing arbitrary SQL injection through the key parameter.
/// Numeric fields (smtp_port, sidebar_collapsed, smtp_last_test_ok) parse
/// the string value to the correct integer type.
#[tauri::command]
pub async fn update_setting(
    state: State<'_, AppState>,
    key: String,
    value: String,
) -> Result<()> {
    match key.as_str() {
        // Text fields — value is stored as-is
        "theme"
        | "timezone"
        | "organizer_name"
        | "organizer_email"
        | "smtp_host"
        | "smtp_user"
        | "smtp_password"
        | "smtp_encryption" => {
            sqlx::query(&format!(
                "UPDATE settings SET {} = ? WHERE id = 1",
                key
            ))
            .bind(&value)
            .execute(&state.db)
            .await?;
        }

        // Integer fields — parse and validate before storing
        "smtp_port" => {
            let port: i64 = value.parse().map_err(|_| {
                AppError::Other(format!("Invalid port value: '{}'", value))
            })?;
            if port < 1 || port > 65535 {
                return Err(AppError::Other(format!(
                    "Port must be between 1 and 65535, got {}",
                    port
                )));
            }
            sqlx::query("UPDATE settings SET smtp_port = ? WHERE id = 1")
                .bind(port)
                .execute(&state.db)
                .await?;
        }

        "sidebar_collapsed" => {
            let collapsed: i64 = value.parse().map_err(|_| {
                AppError::Other(format!("Invalid sidebar_collapsed value: '{}'", value))
            })?;
            if collapsed != 0 && collapsed != 1 {
                return Err(AppError::Other(
                    "sidebar_collapsed must be 0 or 1".to_string(),
                ));
            }
            sqlx::query("UPDATE settings SET sidebar_collapsed = ? WHERE id = 1")
                .bind(collapsed)
                .execute(&state.db)
                .await?;
        }

        "smtp_last_test_ok" => {
            let ok: i64 = value.parse().map_err(|_| {
                AppError::Other(format!("Invalid smtp_last_test_ok value: '{}'", value))
            })?;
            if ok != 0 && ok != 1 {
                return Err(AppError::Other(
                    "smtp_last_test_ok must be 0 or 1".to_string(),
                ));
            }
            sqlx::query("UPDATE settings SET smtp_last_test_ok = ? WHERE id = 1")
                .bind(ok)
                .execute(&state.db)
                .await?;
        }

        "smtp_last_test_at" => {
            // Value is an ISO 8601 datetime string or empty string (to clear)
            let stored_value: Option<&str> = if value.is_empty() {
                None
            } else {
                Some(&value)
            };
            sqlx::query("UPDATE settings SET smtp_last_test_at = ? WHERE id = 1")
                .bind(stored_value)
                .execute(&state.db)
                .await?;
        }

        unknown => {
            return Err(AppError::Other(format!(
                "Unknown settings key: '{}'. Valid keys: theme, timezone, organizer_name, \
                 organizer_email, smtp_host, smtp_port, smtp_user, smtp_password, \
                 smtp_encryption, smtp_last_test_at, smtp_last_test_ok, sidebar_collapsed",
                unknown
            )));
        }
    }

    Ok(())
}

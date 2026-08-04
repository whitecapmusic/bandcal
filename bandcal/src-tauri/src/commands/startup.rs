//! PERS-03/D-05: liefert dem Frontend den Startup-Fallback-Zustand.
//!
//! `get_startup_status` ist die einzige Datenquelle fuer das dauerhaft
//! sichtbare Fallback-Banner (D-05) -- bewusst ein Backend-Flag, kein
//! `localStorage` (04-UI-SPEC.md S2), weil der Zustand prozesslebensdauer-
//! gebunden ist und aus `AppState` stammt, das nur das Backend kennt.

use crate::db::AppState;
use crate::error::Result;
use std::path::Path;
use std::sync::atomic::Ordering;
use tauri::State;

/// Fallback-/Credential-Zustand fuer das Frontend (D-05, Vorbereitung D-14).
///
/// WR-02: `fallback_reason` speist den Banner-Text (`fallbackBannerText` im
/// Frontend) -- serialisiert als `fallbackReason` mit den Werten
/// `"database"`/`"unreachable"`/`null` (siehe `db::FallbackReason`).
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartupStatus {
    pub fallback_active: bool,
    pub requested_path: Option<String>,
    pub credentials_unreadable: bool,
    pub fallback_reason: Option<crate::db::FallbackReason>,
}

/// Reine Ableitungsfunktion, damit der Unit-Test ohne `State`-Wrapper bzw.
/// echten `tauri::App`-Kontext auskommt.
pub(crate) fn build_status(
    fallback_from: Option<&Path>,
    credentials_unreadable: bool,
    fallback_reason: Option<crate::db::FallbackReason>,
) -> StartupStatus {
    StartupStatus {
        fallback_active: fallback_from.is_some(),
        requested_path: fallback_from.map(|p| p.to_string_lossy().to_string()),
        credentials_unreadable,
        fallback_reason,
    }
}

#[tauri::command]
pub async fn get_startup_status(state: State<'_, AppState>) -> Result<StartupStatus> {
    Ok(build_status(
        state.startup_fallback_from.as_deref(),
        state.credentials_unreadable.load(Ordering::SeqCst),
        state.startup_fallback_reason,
    ))
}

/// D-14: quittiert die einmalige Post-Import-Meldung ueber nicht lesbare
/// Zugangsdaten. Setzt ausschliesslich das In-Memory-Flag zurueck -- KEIN
/// `localStorage`-Marker (04-UI-SPEC.md S5): ohne Quittung erscheint die
/// Meldung beim naechsten Start erneut (sichere Seite).
#[tauri::command]
pub async fn ack_credential_warning(state: State<'_, AppState>) -> Result<()> {
    state.credentials_unreadable.store(false, Ordering::SeqCst);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        tauri::async_runtime::block_on(fut)
    }

    async fn mem_pool() -> sqlx::SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite");
        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .expect("migrations");
        pool
    }

    /// Baut einen echten `AppState` (mem_pool()-Muster analog
    /// `settings.rs:1315-1326`) mit gesetztem `startup_fallback_from` und
    /// prueft, dass die Ableitung `fallback_active`/`requested_path` korrekt
    /// aus dem AppState-Feld herleitet.
    #[test]
    fn startup_status_reports_fallback_path() {
        block_on(async {
            let pool = mem_pool().await;
            let state = AppState {
                db: pool,
                db_path: PathBuf::from("test.sqlite"),
                sync_cancel: Arc::new(AtomicBool::new(false)),
                sync_lock: Arc::new(tokio::sync::Mutex::new(())),
                startup_fallback_from: Some(PathBuf::from("Z:\\band\\bandcal.sqlite")),
                startup_fallback_reason: Some(crate::db::FallbackReason::Unreachable),
                credentials_unreadable: Arc::new(AtomicBool::new(false)),
            };

            let status = build_status(
                state.startup_fallback_from.as_deref(),
                state.credentials_unreadable.load(Ordering::SeqCst),
                state.startup_fallback_reason,
            );

            assert!(status.fallback_active);
            assert_eq!(
                status.requested_path,
                Some("Z:\\band\\bandcal.sqlite".to_string())
            );
            assert!(!status.credentials_unreadable);
            assert_eq!(
                status.fallback_reason,
                Some(crate::db::FallbackReason::Unreachable)
            );
        });
    }

    #[test]
    fn build_status_reports_unset_when_no_fallback() {
        let status = build_status(None, false, None);
        assert!(!status.fallback_active);
        assert_eq!(status.requested_path, None);
        assert_eq!(status.fallback_reason, None);
    }

    // ----- WR-02: fallback_reason -----

    /// Test 1: `build_status` reicht `Database`/`Unreachable`/`None`
    /// unveraendert durch.
    #[test]
    fn build_status_carries_fallback_reason() {
        let db_status = build_status(
            Some(Path::new("Z:\\band\\bandcal.sqlite")),
            false,
            Some(crate::db::FallbackReason::Database),
        );
        assert_eq!(
            db_status.fallback_reason,
            Some(crate::db::FallbackReason::Database)
        );

        let unreachable_status = build_status(
            Some(Path::new("Z:\\band\\bandcal.sqlite")),
            false,
            Some(crate::db::FallbackReason::Unreachable),
        );
        assert_eq!(
            unreachable_status.fallback_reason,
            Some(crate::db::FallbackReason::Unreachable)
        );

        let none_status = build_status(Some(Path::new("Z:\\band\\bandcal.sqlite")), false, None);
        assert_eq!(none_status.fallback_reason, None);
    }

    /// Test 2 (Nahtbeleg WR-02/Task 4): fixiert die vier JSON-Schluesselnamen
    /// UND die Enum-Literale von `fallback_reason` -- der TS-Typ `StartupStatus`
    /// in `api.ts` wird gegen genau dieses Ergebnis Feld fuer Feld abgeglichen
    /// (siehe Plan-Task 4). Absichtlich strikte Gleichheit statt `contains`,
    /// damit eine abweichende Schluessel-/Wertform hier hart durchschlaegt.
    #[test]
    fn startup_status_json_shape_matches_frontend_type() {
        let status = build_status(
            Some(Path::new("Z:\\band\\bandcal.sqlite")),
            true,
            Some(crate::db::FallbackReason::Database),
        );
        let json = serde_json::to_value(&status).expect("serialise StartupStatus");
        let obj = json
            .as_object()
            .expect("StartupStatus must serialise to an object");

        let mut keys: Vec<&str> = obj.keys().map(|k| k.as_str()).collect();
        keys.sort();
        assert_eq!(
            keys,
            vec![
                "credentialsUnreadable",
                "fallbackActive",
                "fallbackReason",
                "requestedPath",
            ],
            "StartupStatus muss exakt diese vier camelCase-Schluessel liefern -- api.ts's \
             StartupStatus-Typ ist handgepflegt und muss dazu passen"
        );

        assert_eq!(
            obj.get("fallbackReason").and_then(|v| v.as_str()),
            Some("database")
        );

        let unreachable = build_status(
            Some(Path::new("Z:\\band\\bandcal.sqlite")),
            false,
            Some(crate::db::FallbackReason::Unreachable),
        );
        let unreachable_json = serde_json::to_value(&unreachable).expect("serialise StartupStatus");
        assert_eq!(
            unreachable_json
                .get("fallbackReason")
                .and_then(|v| v.as_str()),
            Some("unreachable")
        );

        let none_reason = build_status(Some(Path::new("Z:\\band\\bandcal.sqlite")), false, None);
        let none_json = serde_json::to_value(&none_reason).expect("serialise StartupStatus");
        assert_eq!(
            none_json.get("fallbackReason"),
            Some(&serde_json::Value::Null)
        );
    }
}

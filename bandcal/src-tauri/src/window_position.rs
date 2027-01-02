//! D-45: Ergänzt `tauri-plugin-window-state` um zwei Dinge, die es auf Windows
//! falsch macht, sobald das Fenster maximiert ist.
//!
//! - Das Plugin merkt sich bei jeder Bewegung die vorige Position, auch im
//!   maximierten Zustand. Nach Minimieren und Zurückholen ist die Position des
//!   normalen Fensters weg. Minimiert geschlossen speichert es außerdem „nicht
//!   maximiert“. [`plugin`] berichtigt die Datei nach dem Speichern.
//! - `maximize()` auf einem versteckten Fenster zeigt es kurz und versteckt es
//!   wieder. [`show_maximized`] zeigt es stattdessen gleich maximiert.

use std::path::PathBuf;
use std::sync::Mutex;

use serde_json::Value;
use tauri::plugin::TauriPlugin;
use tauri::{AppHandle, Manager, RunEvent, WebviewWindow, WindowEvent, Wry};
use tauri_plugin_window_state::AppHandleExt;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongW, GetWindowPlacement, ShowWindow, GWL_EXSTYLE, GWL_STYLE, SW_SHOWMAXIMIZED,
    SW_SHOWMINIMIZED, WINDOWPLACEMENT, WINDOW_EX_STYLE, WINDOW_STYLE, WPF_RESTORETOMAXIMIZED,
};

const MAIN: &str = "main";

/// Das normale Fenster, wie das Plugin es speichert: Position des Rahmens in
/// Bildschirmkoordinaten, Größe ohne Rahmen. Beides muss aus derselben Quelle
/// stammen: Nach Einrasten (Snap) und Maximieren kennt das Plugin die Größe des
/// eingerasteten Fensters, Windows die Position davor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Normal {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

/// `Some`, wenn das Fenster maximiert ist oder minimiert wurde, während es
/// maximiert war. Sonst `None`: dann stimmt, was das Plugin speichert, und die
/// Normalwerte von Windows weichen bei einem eingerasteten Fenster ab.
fn normal_if_maximized(
    placement: &WINDOWPLACEMENT,
    work_offset: (i32, i32),
    frame: (i32, i32),
) -> Option<Normal> {
    let show = placement.showCmd;
    let maximized = show == SW_SHOWMAXIMIZED.0 as u32
        || (show == SW_SHOWMINIMIZED.0 as u32 && placement.flags.contains(WPF_RESTORETOMAXIMIZED));
    // `rcNormalPosition` zählt ab der Arbeitsfläche, das Plugin ab dem Bildschirm.
    let rect = &placement.rcNormalPosition;
    let normal = Normal {
        x: rect.left + work_offset.0,
        y: rect.top + work_offset.1,
        width: rect.right - rect.left - frame.0,
        height: rect.bottom - rect.top - frame.1,
    };
    (maximized && normal.width > 0 && normal.height > 0).then_some(normal)
}

/// Abstand der Arbeitsfläche vom Rand des Monitors (Taskleiste oben oder links).
fn work_offset(info: &MONITORINFO) -> (i32, i32) {
    (
        info.rcWork.left - info.rcMonitor.left,
        info.rcWork.top - info.rcMonitor.top,
    )
}

/// `None`, wenn Windows nichts liefert, meist weil das Fenster weg ist. Sonst siehe [`normal_if_maximized`].
fn read_window(window: &WebviewWindow) -> Option<Option<Normal>> {
    let hwnd = window.hwnd().ok()?;
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let mut frame = RECT::default();
    // SAFETY: `hwnd` gehört unserem Fenster, ein totes Handle liefert nur einen
    // Fehler. Alle Strukturen sind vollständig angelegt und leben über den Aufruf hinaus.
    unsafe {
        GetWindowPlacement(hwnd, &mut placement).ok()?;
        let monitor = MonitorFromRect(&placement.rcNormalPosition, MONITOR_DEFAULTTONEAREST);
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        // Rahmen wie in tao gerechnet, das Plugin setzt die Größe über tao.
        AdjustWindowRectExForDpi(
            &mut frame,
            WINDOW_STYLE(GetWindowLongW(hwnd, GWL_STYLE) as u32),
            false,
            WINDOW_EX_STYLE(GetWindowLongW(hwnd, GWL_EXSTYLE) as u32),
            GetDpiForWindow(hwnd),
        )
        .ok()?;
    }
    let frame = (frame.right - frame.left, frame.bottom - frame.top);
    Some(normal_if_maximized(&placement, work_offset(&info), frame))
}

/// Die Datei des Plugins mit berichtigtem Normalfenster. `None`, wenn sie sich nicht
/// lesen lässt oder `main` fehlt: dann bleibt sie, wie sie ist.
fn corrected_state(json: &str, normal: Normal) -> Option<String> {
    let mut state: Value = serde_json::from_str(json).ok()?;
    let main = state.get_mut(MAIN)?.as_object_mut()?;
    for (key, value) in [
        ("x", normal.x),
        ("y", normal.y),
        ("prev_x", normal.x),
        ("prev_y", normal.y),
        ("width", normal.width),
        ("height", normal.height),
    ] {
        main.insert(key.into(), value.into());
    }
    main.insert("maximized".into(), true.into());
    serde_json::to_string_pretty(&state).ok()
}

fn maximized_in(json: &str) -> bool {
    serde_json::from_str::<Value>(json)
        .ok()
        .and_then(|state| state.get(MAIN)?.get("maximized")?.as_bool())
        .unwrap_or(false)
}

fn state_file(app: &AppHandle) -> Option<PathBuf> {
    Some(app.path().app_config_dir().ok()?.join(app.filename()))
}

/// War das Hauptfenster beim letzten Beenden maximiert?
pub(crate) fn saved_maximized(app: &AppHandle) -> bool {
    state_file(app)
        .and_then(|path| std::fs::read_to_string(path).ok())
        .is_some_and(|json| maximized_in(&json))
}

/// Zeigt das versteckte Fenster in einem Schritt maximiert. Direkt danach muss
/// `show()` folgen: Bis dahin hält tao das Fenster für versteckt, und jeder
/// andere Fensteraufruf dazwischen könnte es wieder verstecken.
pub(crate) fn show_maximized(window: &WebviewWindow) -> tauri::Result<()> {
    let hwnd = window.hwnd()?;
    // SAFETY: `hwnd` gehört unserem lebenden Fenster. Der Rückgabewert nennt nur
    // die vorige Sichtbarkeit.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWMAXIMIZED);
    }
    Ok(())
}

/// Muss hinter dem Fenster-Plugin registriert sein: Ereignisse laufen in der
/// Reihenfolge der Registrierung, und berichtigt wird die eben geschriebene Datei.
pub(crate) fn plugin() -> TauriPlugin<Wry> {
    // Beim normalen Schließen lebt das Fenster bei `Exit` nicht mehr, bei einem
    // Neustart gibt es kein `CloseRequested`. Deshalb beides.
    let at_close: Mutex<Option<Normal>> = Mutex::new(None);
    tauri::plugin::Builder::new("window-position")
        .on_event(move |app, event| {
            let live = || {
                app.get_webview_window(MAIN)
                    .and_then(|window| read_window(&window))
            };
            let mut at_close = at_close.lock().unwrap_or_else(|e| e.into_inner());
            match event {
                RunEvent::WindowEvent {
                    label,
                    event: WindowEvent::CloseRequested { .. },
                    ..
                } if label == MAIN => *at_close = live().flatten(),
                RunEvent::Exit => {
                    if let Some(normal) = live().unwrap_or(*at_close) {
                        correct_file(app, normal);
                    }
                }
                _ => {}
            }
        })
        .build()
}

fn correct_file(app: &AppHandle, normal: Normal) {
    let Some(path) = state_file(app) else {
        return;
    };
    let Some(json) = std::fs::read_to_string(&path)
        .ok()
        .and_then(|json| corrected_state(&json, normal))
    else {
        return;
    };
    if let Err(e) = std::fs::write(&path, json) {
        log::warn!("Fensterposition nicht gespeichert: {}", e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        SW_SHOWNORMAL, WINDOWPLACEMENT_FLAGS, WPF_SETMINPOSITION,
    };

    fn placement(show: i32, flags: WINDOWPLACEMENT_FLAGS) -> WINDOWPLACEMENT {
        WINDOWPLACEMENT {
            showCmd: show as u32,
            flags,
            rcNormalPosition: RECT {
                left: 300,
                top: 200,
                right: 2050,
                bottom: 1425,
            },
            ..Default::default()
        }
    }

    const FRAME: (i32, i32) = (24, 64);
    const NORMAL: Normal = Normal {
        x: 300,
        y: 200,
        width: 1726,
        height: 1161,
    };

    /// Was das Plugin nach Einrasten (links, 1920 breit), Maximieren, Minimieren und Zurückholen schreibt.
    const BROKEN: &str = r#"{"main":{"width":1920,"height":2000,"x":-12,"y":-12,"prev_x":-12,"prev_y":-12,"maximized":false,"visible":true,"decorated":true,"fullscreen":false},"other":{"x":5}}"#;

    #[test]
    fn sc2_normal_window_only_when_maximized() {
        let none = WINDOWPLACEMENT_FLAGS(0);
        let at = |show: i32, flags| normal_if_maximized(&placement(show, flags), (0, 0), FRAME);
        assert_eq!(at(SW_SHOWMAXIMIZED.0, none), Some(NORMAL));
        assert_eq!(
            at(
                SW_SHOWMINIMIZED.0,
                WPF_RESTORETOMAXIMIZED | WPF_SETMINPOSITION
            ),
            Some(NORMAL)
        );
        assert_eq!(at(SW_SHOWMINIMIZED.0, none), None, "minimiert aus normal");
        assert_eq!(at(SW_SHOWNORMAL.0, none), None, "normal oder eingerastet");
        assert_eq!(
            at(SW_SHOWNORMAL.0, WPF_RESTORETOMAXIMIZED),
            None,
            "die Kennung zählt nur minimiert"
        );
    }

    /// Zweiter Monitor rechts, Taskleiste oben (40) und links (60).
    #[test]
    fn sc2_normal_window_adds_taskbar_offset() {
        let info = MONITORINFO {
            rcMonitor: RECT {
                left: 1920,
                top: 100,
                right: 3840,
                bottom: 1180,
            },
            rcWork: RECT {
                left: 1980,
                top: 140,
                right: 3840,
                bottom: 1180,
            },
            ..Default::default()
        };
        assert_eq!(work_offset(&info), (60, 40));
        let max = placement(SW_SHOWMAXIMIZED.0, WINDOWPLACEMENT_FLAGS(0));
        assert_eq!(
            normal_if_maximized(&max, work_offset(&info), FRAME),
            Some(Normal {
                x: 360,
                y: 240,
                ..NORMAL
            })
        );
    }

    #[test]
    fn sc2_corrected_state_changes_only_normal_window_and_maximized() {
        let fixed = corrected_state(BROKEN, NORMAL).expect("lesbar");
        let fixed: Value = serde_json::from_str(&fixed).unwrap();
        let mut expected: Value = serde_json::from_str(BROKEN).unwrap();
        for (key, value) in [
            ("x", 300),
            ("y", 200),
            ("prev_x", 300),
            ("prev_y", 200),
            ("width", 1726),
            ("height", 1161),
        ] {
            expected["main"][key] = value.into();
        }
        expected["main"]["maximized"] = true.into();
        assert_eq!(fixed, expected);
    }

    #[test]
    fn sc2_unreadable_state_stays_untouched() {
        for json in ["", "{", "[]", "{}", r#"{"main":5}"#, r#"{"other":{"x":1}}"#] {
            assert_eq!(corrected_state(json, NORMAL), None, "{json}");
            assert!(!maximized_in(json), "{json}");
        }
        assert!(!maximized_in(BROKEN));
        assert!(maximized_in(r#"{"main":{"maximized":true}}"#));
    }
}

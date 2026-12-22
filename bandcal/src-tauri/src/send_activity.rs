//! D-24 / SC6: Weiß, ob gerade Mails verschickt werden, und entscheidet, was
//! beim Schließen des Fensters passiert.
//!
//! Endet der Prozess, während eine Mail schon beim Server, aber noch nicht
//! protokolliert ist, bekommt der Empfänger sie beim nächsten Lauf doppelt.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Was beim Wunsch, das Fenster zu schließen, zu tun ist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CloseDecision {
    /// Kein Versand aktiv: Fenster schließen wie bisher.
    Close,
    /// Versand aktiv und noch keine Rückfrage offen: nachfragen.
    Ask,
    /// Versand aktiv, die Rückfrage ist schon offen: nichts tun.
    Ignore,
}

/// Zähler laufender Versände plus Zustand der Rückfrage. Produktiv gibt es genau
/// eine Instanz (`SEND_ACTIVITY`); Tests erzeugen eigene, damit parallele Tests
/// einander nicht sehen.
pub(crate) struct SendActivity {
    running: AtomicUsize,
    dialog_open: AtomicBool,
}

/// Hält den Versand als aktiv, bis er fällt (auch bei Fehler, frühem `return`
/// oder Panik).
pub(crate) struct SendMarker<'a> {
    activity: &'a SendActivity,
}

impl Drop for SendMarker<'_> {
    fn drop(&mut self) {
        self.activity.running.fetch_sub(1, Ordering::SeqCst);
    }
}

impl SendActivity {
    pub(crate) const fn new() -> Self {
        Self {
            running: AtomicUsize::new(0),
            dialog_open: AtomicBool::new(false),
        }
    }

    /// Marker für `pending` ausstehende Mails; ohne ausstehende Mail keiner.
    #[must_use = "der Marker wirkt nur, solange er gebunden bleibt"]
    pub(crate) fn begin_if(&self, pending: usize) -> Option<SendMarker<'_>> {
        if pending == 0 {
            return None;
        }
        self.running.fetch_add(1, Ordering::SeqCst);
        Some(SendMarker { activity: self })
    }

    pub(crate) fn is_active(&self) -> bool {
        self.running.load(Ordering::SeqCst) > 0
    }

    /// Entscheidet über einen Schließwunsch. Bei `Ask` gilt die Rückfrage ab
    /// sofort als offen (atomar), bis `dialog_closed` gerufen wird.
    pub(crate) fn close_decision(&self) -> CloseDecision {
        if !self.is_active() {
            return CloseDecision::Close;
        }
        match self
            .dialog_open
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        {
            Ok(_) => CloseDecision::Ask,
            Err(_) => CloseDecision::Ignore,
        }
    }

    pub(crate) fn dialog_closed(&self) {
        self.dialog_open.store(false, Ordering::SeqCst);
    }
}

static SEND_ACTIVITY: SendActivity = SendActivity::new();

/// Kurzform von `SendActivity::begin_if` auf der globalen Instanz.
#[must_use = "der Marker wirkt nur, solange er gebunden bleibt"]
pub(crate) fn begin_if(pending: usize) -> Option<SendMarker<'static>> {
    SEND_ACTIVITY.begin_if(pending)
}

#[allow(dead_code)] // Aufrufer folgt mit dem Fensterereignis (Task 2)
pub(crate) fn close_decision() -> CloseDecision {
    SEND_ACTIVITY.close_decision()
}

#[allow(dead_code)] // Aufrufer folgt mit dem Fensterereignis (Task 2)
pub(crate) fn dialog_closed() {
    SEND_ACTIVITY.dialog_closed();
}

#[cfg(test)]
pub(crate) fn is_active() -> bool {
    SEND_ACTIVITY.is_active()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sc6_send_marker_counts_and_clears() {
        let activity = SendActivity::new();
        assert!(!activity.is_active());

        let first = activity.begin_if(1);
        let second = activity.begin_if(3);
        assert!(activity.is_active(), "zwei Marker: aktiv");

        drop(first);
        assert!(activity.is_active(), "einer fehlt noch: weiter aktiv");

        drop(second);
        assert!(!activity.is_active(), "beide weg: nicht aktiv");
    }

    #[test]
    fn sc6_send_marker_clears_on_panic() {
        let activity = SendActivity::new();
        // Ein `assert!` in der Closure würde von `catch_unwind` geschluckt,
        // deshalb wird der Zustand gemerkt und draußen geprüft.
        let was_active = AtomicBool::new(false);

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _marker = activity.begin_if(1);
            was_active.store(activity.is_active(), Ordering::SeqCst);
            panic!("Versand abgebrochen");
        }));

        assert!(result.is_err());
        assert!(
            was_active.load(Ordering::SeqCst),
            "vor der Panik war der Versand aktiv"
        );
        assert!(!activity.is_active(), "nach der Panik nicht mehr aktiv");
    }

    #[test]
    fn sc6_send_marker_needs_pending_mail() {
        let activity = SendActivity::new();

        let none = activity.begin_if(0);
        assert!(none.is_none(), "ohne ausstehende Mail kein Marker");
        assert!(!activity.is_active());

        let some = activity.begin_if(2);
        assert!(some.is_some());
        assert!(activity.is_active());
    }

    #[test]
    fn sc6_close_decision() {
        let activity = SendActivity::new();
        assert_eq!(activity.close_decision(), CloseDecision::Close);

        let marker = activity.begin_if(1);
        // Das `Close` oben darf die Rückfrage nicht als offen vorgemerkt haben.
        assert_eq!(activity.close_decision(), CloseDecision::Ask);
        assert_eq!(activity.close_decision(), CloseDecision::Ignore);

        activity.dialog_closed();
        assert_eq!(activity.close_decision(), CloseDecision::Ask);

        // Versand endet, während die Rückfrage offen ist: Schließen geht durch.
        drop(marker);
        assert_eq!(activity.close_decision(), CloseDecision::Close);
    }
}

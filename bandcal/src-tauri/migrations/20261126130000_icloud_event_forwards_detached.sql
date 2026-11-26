-- CAL-09: Forward-Links ueberleben einen Wechsel des iCloud-Event-Kalenders.
--
-- Hintergrund:
-- Beim Kalenderwechsel wurde bisher `DELETE FROM icloud_events` ausgefuehrt;
-- ueber ON DELETE CASCADE verschwanden dabei auch alle `icloud_event_forwards`.
-- Die bereits weitergeleiteten BandCal-Events galten danach als "nie
-- weitergeleitet": ein spaeterer Import legte Duplikate an, und die Events
-- wurden in den Push-Kalender gepusht.
--
-- Warum eine eigene Tabelle (statt icloud_event_id NULL in
-- icloud_event_forwards):
--   * `icloud_event_forwards.icloud_event_id` ist NOT NULL und referenziert
--     `icloud_events`; eine NULL-Variante wuerde jeden LEFT JOIN und jedes
--     NOT IN im Sync-Code (Zombie-Kaskade, apply_icloud_changes_inner,
--     check_icloud_changes) in die NULL-Falle laufen lassen und koennte
--     Events faelschlich als "auf iCloud geloescht" automatisch absagen
--     (CANCELLED ist final).
--   * Mit einer separaten Tabelle bleibt die gesamte Apply-/Zombie-Logik
--     unberuehrt: abgetrennte Forwards sind fuer sie schlicht unsichtbar.
--
-- Ablauf: Kalenderwechsel -> Forward-Zeilen werden hierher verschoben
-- (UID + Snapshot + suppressed_at). Taucht dieselbe UID im neuen Kalender
-- wieder auf, haengt der Sync den Forward wieder an und loescht die Zeile
-- hier. Wird das BandCal-Event geloescht, verschwindet die Zeile per CASCADE.
--
-- Rein additiv: neue Tabelle + Index, keine bestehende Tabelle wird veraendert.
CREATE TABLE IF NOT EXISTS icloud_event_forwards_detached (
    bandcal_event_id INTEGER PRIMARY KEY REFERENCES events(id) ON DELETE CASCADE,
    icloud_uid TEXT NOT NULL,
    suppressed_at TEXT,
    source_etag TEXT,
    source_title TEXT,
    source_start_at TEXT,
    source_end_at TEXT,
    source_location TEXT,
    source_description TEXT,
    detached_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_forwards_detached_uid
    ON icloud_event_forwards_detached(icloud_uid);

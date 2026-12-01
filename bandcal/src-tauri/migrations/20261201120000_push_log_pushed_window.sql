-- INT-01 / D-01 / D-03 / D-13 / D-17 (Phase 8): gepushte Lage im Push-Log,
-- Tombstone-Tabelle fuer die Quell-Kopie, Re-Push-Hinweis fuer Ganztags-Blocker.
--
-- Hintergrund: die Remote-Loesch-Erkennung (pull_and_reconcile_events) schloss
-- bisher aus "UID fehlt im REPORT" auf "auf iCloud geloescht" und sagte das
-- Event ab. Das Sync-Fenster haengt aber an der LAGE des Events. Wurde ein
-- Event lokal ins Fenster verschoben, ist es auf iCloud noch an der ALTEN Lage
-- (ausserhalb des Fensters) und fehlt deshalb im REPORT -- die Erkennung hielt
-- das faelschlich fuer eine Loeschung. Referenz muss die zuletzt GEPUSHTE Lage
-- sein, nicht die lokale.
--
-- Diese Migration ist rein ADDITIV und ab hier eingefroren.
--
-- 1) pushed_start_at / pushed_end_at: die Lage (Berlin-Pseudo-UTC wie
--    events.start_at/end_at), aus der das zuletzt gepushte ICS gebaut wurde.
--    Geschrieben von record_event_push. NULL = "Referenzlage unbekannt" und
--    wird von der Loesch-Erkennung fail-closed uebersprungen (nie eine Absage).
ALTER TABLE caldav_push_log ADD COLUMN pushed_start_at TEXT;
ALTER TABLE caldav_push_log ADD COLUMN pushed_end_at TEXT;

-- 2) Backfill (D-03) fuer Bestands-Eventzeilen aus der aktuellen Lage in
--    events. Grund: Bestandsevents werden wegen unveraendertem content_hash
--    nie neu gepusht, bekaemen die Spalten also sonst nie gefuellt und waeren
--    fuer die Loesch-Erkennung dauerhaft blind (fail-closed).
--    Akzeptiertes Restrisiko (vom Nutzer bestaetigt): ein Termin, der VOR dem
--    Update verschoben und noch nicht gepusht wurde, bekommt die lokale statt
--    der gepushten Lage als Referenz.
--    Waisen ohne events-Zeile bleiben NULL (= fail-closed).
--    Segmentzeilen (blocker_segment) bleiben NULL (D-18, fail-closed).
UPDATE caldav_push_log
SET pushed_start_at = (SELECT e.start_at FROM events e WHERE e.id = caldav_push_log.item_id),
    pushed_end_at   = (SELECT e.end_at   FROM events e WHERE e.id = caldav_push_log.item_id)
WHERE item_type = 'event';

-- 3) caldav_source_tombstones: Retry-Traeger fuer die Quell-Kopie eines
--    weitergeleiteten iCloud-Events (D-13, genutzt ab Plan 08-05). Eine Zeile
--    bleibt stehen, bis das DELETE der Quell-Kopie auf iCloud bestaetigt ist.
CREATE TABLE IF NOT EXISTS caldav_source_tombstones (
    icloud_uid TEXT PRIMARY KEY,
    href TEXT NOT NULL,
    etag TEXT,
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);

-- 4) repush_pending (D-17): nur Ganztags-Segmente bekommen neue Segment-IDs.
--    Das Flag ist ausschliesslich ein UI-Hinweis (get_caldav_repush_pending_inner);
--    Event-Hashes aendern sich nicht. Deshalb nur setzen, wenn Segmentzeilen
--    UND Ganztags-Blocker existieren.
UPDATE caldav_sync_state
SET repush_pending = 1
WHERE id = 1
  AND EXISTS (SELECT 1 FROM caldav_push_log WHERE item_type = 'blocker_segment')
  AND EXISTS (SELECT 1 FROM blockers WHERE all_day = 1);

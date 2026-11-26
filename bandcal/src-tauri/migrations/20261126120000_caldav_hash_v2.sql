-- CAL-04 / D-06 / D-14 (Phase 5): Schema fuer stabile Segment-IDs, Inhalts-Hash
-- und CTag-Zustand beider iCloud-Kalender.
--
-- Hintergrund: die Segment-ID ist ab jetzt ein stabiler FNV-1a-Hash (statt des
-- prozessabhaengigen DefaultHasher). Die bisherigen `blocker_segment`-Zeilen in
-- `caldav_push_log` tragen deshalb ALTE IDs.
--
-- Diese Migration ist bewusst NUR ADDITIV: sie entfernt keine einzige Zeile.
-- Die alten `blocker_segment`-Zeilen bleiben absichtlich stehen, weil
--   1. ihre `caldav_href` der einzige Weg ist, die alten Segmente spaeter per
--      HTTP DELETE aus iCloud zu entfernen (Orphan-Phase von run_segment_push,
--      erst NACH einem fehlerfreien Push der neuen IDs -- nie Luecke), und
--   2. ihre `caldav_uid` im Pull-Echo-Guard gebraucht wird: ohne die Zeilen
--      wuerde der Pull die alten Segmente als Fremd-Termine erkennen und als
--      Phantom-Blocker importieren.
-- Ein Loeschen hier waere fuer den Nutzer unsichtbarer Datenverlust auf der
-- Remote-Seite (verwaiste Segmente bleiben ewig in iCloud).
--
-- 1) content_hash: Inhalts-Hash des zuletzt gepushten Items (fuer 05-13).
--    NULL fuer Bestandszeilen = "unbekannt" -> wird beim naechsten Lauf gepusht.
ALTER TABLE caldav_push_log ADD COLUMN content_hash TEXT;

-- 2) caldav_sync_state: Singleton (id = 1) fuer Sync-Zustand ueber Laeufe hinweg.
--    repush_pending = 1: ein vollstaendiger Re-Push steht aus (D-06). Wird von
--    full_sync nach einem fehlerfreien Lauf zurueckgesetzt (05-14).
--    *_ctag*: CTag-Zustand je Kalender (Events und Blocker, D-14, genutzt von
--    05-16): letzter CTag, Kalender-URL, auf die er sich bezieht, und der Tag
--    (Datum) der letzten Pruefung.
CREATE TABLE IF NOT EXISTS caldav_sync_state (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    repush_pending INTEGER NOT NULL DEFAULT 0,
    events_ctag TEXT,
    events_ctag_calendar TEXT,
    events_ctag_day TEXT,
    blockers_ctag TEXT,
    blockers_ctag_calendar TEXT,
    blockers_ctag_day TEXT
);

-- 3) Startwert: Re-Push noetig, wenn die DB schon Event- oder Segment-Pushes
--    kennt (Bestandsinstallation). Frische Installation: 0.
INSERT INTO caldav_sync_state (id, repush_pending)
SELECT 1,
       CASE
           WHEN EXISTS (
               SELECT 1 FROM caldav_push_log
               WHERE item_type IN ('event', 'blocker_segment')
           ) THEN 1
           ELSE 0
       END;

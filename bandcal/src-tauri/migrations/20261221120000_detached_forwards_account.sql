-- INT-11 / D-22, D-32: Abgetrennte Weiterleitungen ueberleben auch das Trennen
-- und tragen das Konto, aus dem sie stammen.
--
-- account:
--   Principal-Pfad des iCloud-Kontos, aus dem die Weiterleitung stammt.
--   NULL = Herkunft unbekannt.
-- transfer_account:
--   Principal, fuer den die Antwort auf die Rueckfrage (D-32) gilt.
-- transfer_allowed:
--   NULL = offen, 0 = nein, 1 = ja.
--
-- Backfill: Vorhandene Zeilen gehoeren zum verbundenen Konto, weil das Trennen
-- die Tabelle bisher immer geleert hat. Ohne Verbindung oder ohne Principal
-- bleibt die Herkunft unbekannt.
--
-- Rein additiv: drei neue Spalten, keine vorhandene Spalte wird veraendert.
ALTER TABLE icloud_event_forwards_detached ADD COLUMN account TEXT;
ALTER TABLE icloud_event_forwards_detached ADD COLUMN transfer_account TEXT;
ALTER TABLE icloud_event_forwards_detached ADD COLUMN transfer_allowed INTEGER;

UPDATE icloud_event_forwards_detached
SET account = (
    SELECT NULLIF(caldav_principal_path, '')
    FROM settings
    WHERE id = 1 AND caldav_connected = 1
);

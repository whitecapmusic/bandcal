-- INT-11 / D-37: Import-Sperre fuer geloeschte weitergeleitete Termine.
--
-- Wird ein weitergeleiteter Termin ohne iCloud-Verbindung geloescht oder die
-- Verbindung getrennt, bevor seine Loeschung bestaetigt ist, merkt sich BandCal
-- die UID samt Konto. Der Auto-Import legt den Termin dann nicht neu an. Die
-- Tabelle loest nie einen Loesch-Request aus.
--
-- account:
--   Normalisierter Principal-Pfad. Der leere Text heisst "Konto unbekannt" und
--   sperrt fuer jedes Konto. NULL ist verboten, weil SQLite NULL-Werte im
--   Schluessel nie als gleich ansieht.
--
-- Rein additiv: eine neue Tabelle, keine vorhandene wird veraendert.
CREATE TABLE icloud_import_blocks (
    icloud_uid TEXT NOT NULL,
    account    TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (icloud_uid, account)
);

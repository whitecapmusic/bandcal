-- D-44: Offene Loeschungen von vor der Serienerkennung tragen ein etag, dessen
-- Inhalt nie geprueft wurde; dahinter kann eine Serie stehen. Ohne etag holt der
-- naechste Versuch die Ressource und loescht nur einen Einzeltermin.
-- Bestaetigte Zeilen sind nur noch Import-Sperren und bleiben, wie sie sind.
UPDATE caldav_source_tombstones SET etag = NULL WHERE confirmed_at IS NULL;

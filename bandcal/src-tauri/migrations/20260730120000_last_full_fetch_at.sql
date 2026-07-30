-- HI-02 A (Gegencheck 2026-07-30): eigener Zeitstempel fuer den letzten
-- VOLLABRUF eines Feeds.
--
-- Warum nicht `last_synced_at`: der 304-Pfad (`handle_not_modified`) setzt
-- `last_synced_at` bei JEDEM Kontakt auf jetzt. Eine Alters-Invalidierung des
-- Conditional-GET-Zustands, die dagegen misst, setzt damit genau die Uhr
-- zurueck, die sie beobachten will -- eine geschlossene Selbstbestaetigungs-
-- schleife. Empirisch belegt: 400 Tage taeglicher Sync eines byte-stabilen
-- Feeds erzwangen NULL Vollabrufe.
--
-- Folge ohne diese Spalte: das rollende Expansionsfenster (-7 Tage ... +12
-- Monate, D-02) friert bei einem inhaltlich stabilen RRULE-Feed dauerhaft ein.
-- Am rechten Rand werden nie neue Serien-Instanzen nachgezogen. Sichtbar wird
-- das bei Planung mit rund einem Jahr Vorlauf -- also genau dann, wenn es
-- zaehlt (Festival-/Gig-Vorlauf).
--
-- `last_synced_at` bleibt bewusst unveraendert: daran haengen die UI-Anzeige
-- "Letzter Sync" und die D-12-Semantik.
--
-- NULL fuer Bestandszeilen ist Absicht -- `conditional_headers_for` behandelt
-- NULL fail-open als "zu alt" und erzwingt damit genau einen Vollabruf pro
-- Feed nach dieser Migration. Danach traegt die Spalte sich selbst.
ALTER TABLE member_feeds ADD COLUMN last_full_fetch_at TEXT;

-- Bestandszeilen, die bereits einen Conditional-GET-Zustand tragen, bekommen
-- den bisherigen Sync-Zeitpunkt als Startwert. Das vermeidet einen unnoetigen
-- Vollabruf-Sturm ueber alle Feeds beim ersten Start nach dem Update: Feeds,
-- die gerade erst synchronisiert wurden, gelten weiterhin als frisch.
-- Feeds ohne etag/last_modified brauchen den Wert nicht (sie holen ohnehin
-- immer voll ab).
UPDATE member_feeds
SET last_full_fetch_at = last_synced_at
WHERE last_synced_at IS NOT NULL
  AND (etag IS NOT NULL OR last_modified IS NOT NULL);

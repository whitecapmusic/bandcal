-- Blocker owns its feed: feed_id + last_seen_sync on blockers, ohne Reset.
--
-- Background:
-- Ohne feed_id kollidieren die synthetischen Okkurrenz-Keys der RRULE-
-- Expansion (Plan 03-05) erneut, sobald ein Mitglied zwei Feeds mit
-- ueberschneidenden feed_uids hat -- der bestehende UNIQUE(member_id, feed_uid)
-- kennt keine Feed-Zugehoerigkeit. Diese Migration gibt jeder blockers-Zeile
-- eine feed_id und stellt den Sync-Upsert/-Delete auf (feed_id, feed_uid) um.
--
-- Vermerk (i) -- Korrektur zu Migration 20260222000003_fix_blocker_index.sql:
-- deren Kommentar "partial unique index cannot be used by ON CONFLICT" ist als
-- Pauschalaussage FALSCH. Partielle Indizes SIND ON-CONFLICT-tauglich, wenn
-- das Konfliktziel die WHERE-Klausel wortgleich mitfuehrt (genau das tut der
-- caldav.rs-Upsert ab jetzt gegen idx_blockers_caldav_member_uid, siehe unten).
-- Die damalige Lehre galt einem Konfliktziel OHNE WHERE-Klausel.
--
-- Vermerk (ii) -- sichtbare Verhaltensaenderung: source='feed'- und
-- source='caldav'-Zeilen mit gleichem (member_id, feed_uid) koennen nach dem
-- Index-Umbau KOEXISTIEREN (getrennte Lebenszyklen, beabsichtigt). Ist
-- derselbe iCloud-Kalender zugleich Blocker-Kalender UND als ICS-Feed eines
-- Mitglieds abonniert (Doppel-Abo), entstehen fuer Fremd-Events fortan ZWEI
-- Zeilen (caldav + feed) statt einer -> doppelte Balken in der Anzeige. Das
-- ist eine dokumentierte kosmetische Einschraenkung dieser pathologischen
-- Konfiguration; Push-seitige Folgen (Rueck-Push von Klonen) sind durch die
-- Guards in PUSH_BLOCKER_SELECT_SQL (caldav.rs) unterbunden.
--
-- Vermerk (iii) -- FK-Realitaet: PRAGMA foreign_keys ist in Produktion AN
-- (sqlx-sqlite-0.8.x-Default) -- der ON DELETE CASCADE auf blockers.feed_id
-- ist AKTIV. LASTTRAGENDE REIHENFOLGE-INVARIANTE: das Dedupe-DELETE (Schritt
-- 4) MUSS vor dem Backfill (Schritt 5) laufen -- bis dahin ist jedes
-- blockers.feed_id NULL, das Loeschen der Verlierer-Duplikate kann also nichts
-- kaskadieren. Stuende der Backfill davor, wuerden die Blocker der
-- Verlierer-Zeilen KASKADIEREND mitgeloescht (dieser Satz ist am Dedupe-
-- Statement unten wiederholt).
--
-- Vermerk (iv) -- Konservierungs-Entscheidung: diese Migration loescht außer
-- dem Zero-Feed-Catch-all (Schritt 6) NICHTS. Verbleibende feed_id IS NULL-
-- Zeilen werden zur LAUFZEIT ersatz-gedeckt abgebaut (siehe blockers.rs::
-- persist_feed_occurrences); UIDs, die nie wieder in einem Sync-Lauf
-- auftauchen, bleiben DAUERHAFT stehen (safe-side: "im Zweifel belegt" statt
-- faelschlich "frei"). Es gibt bewusst KEINEN Cleanup dafuer -- diese
-- Teilmenge SCHRUMPFT NICHT, sie IST der dauerhafte Rest.
--
-- Vermerk (v) -- Altlast: member_feeds.url ist nur NOT NULL ohne
-- Nicht-Leerheits-Check -- eine leere URL ueberlebt Normalisierung und Dedupe
-- (vorbestehend). add_member_feed schliesst das ab sofort fuer Neuzugaenge
-- (feed_url::https_host lehnt eine leere/hostlose URL ab); ein leerer
-- Bestands-Feed scheitert beim Sync ohnehin am "kein Host"-Check.
--
-- Diese Migration ersetzt den fruehen Plan, Multi-Feed-Mitglieder per Reset-
-- DELETE neu aufzubauen (siehe 03-01-PLAN.md Objective, Runde-4-Umplanung):
-- "enabled" bedeutet nicht "abrufbar" (http://-Bestand, LAN/SSRF-Block, 404,
-- Offline-Start, 7-Tage-Cutoff, filter_mode) -- ein Reset haette Blocker
-- teils permanent und still zerstoert.

-- Schritt 1: Spalten. Der FK ist per Vermerk (iii) AKTIV -- die Code-Pfade
-- verlassen sich trotzdem nicht auf den CASCADE, sondern loeschen explizit
-- (Determinismus + Robustheit gegen abweichendes PRAGMA).
ALTER TABLE blockers ADD COLUMN feed_id INTEGER REFERENCES member_feeds(id) ON DELETE CASCADE;
ALTER TABLE blockers ADD COLUMN last_seen_sync TEXT;

-- Schritt 2: URL-Normalisierung IN-PLACE, VOR dem Dedupe. Byte-/char-
-- aequivalent zu feed_url::normalize_feed_url (siehe dortige
-- Aequivalenz-Begruendung) -- beide muessen dasselbe Ergebnis liefern.
-- ENTSCHEIDUNG: keine Host-Lowercase-/Trailing-Slash-Normalisierung -- die
-- Laufzeit-Funktion normalisiert das ebenfalls nicht; strengere
-- Migrations-Regeln wuerden dauerhaft von der Laufzeit-Duplikatpruefung
-- (feeds.rs::add_member_feed) divergieren.
UPDATE member_feeds SET url = 'https://' || substr(url, 10) WHERE lower(substr(url, 1, 9)) = 'webcal://';
UPDATE member_feeds SET url = 'https://' || substr(url, 11) WHERE lower(substr(url, 1, 10)) = 'webcals://';

-- Schritt 3: Attribut-Merge VOR dem Dedupe -- verhindert stillen Verlust von
-- Nutzer-Konfiguration ueber Duplikatgruppen hinweg. REIHENFOLGE-INVARIANTE:
-- 3a MUSS vor 3b laufen (3b setzt voraus, dass filter_mode innerhalb jeder
-- Duplikatgruppe bereits uniform ist, damit sein Gewinner-Praedikat exakt den
-- Dedupe-Gewinner aus Schritt 4 trifft).
--
-- 3a: filter_mode wird gruppenweit auf die permissivere Form ('all') gehoben.
-- Ein stiller Downgrade auf 'all_day' wuerde getimte Events kuenftig aus dem
-- Import ausschliessen -- faelschlich "frei", die UNSICHERE Seite des
-- Leitmotivs.
UPDATE member_feeds SET filter_mode = 'all'
WHERE filter_mode <> 'all'
  AND EXISTS (
    SELECT 1 FROM member_feeds mf2
    WHERE mf2.member_id = member_feeds.member_id
      AND mf2.url = member_feeds.url
      AND mf2.id <> member_feeds.id
      AND mf2.filter_mode = 'all'
  );

-- 3b: Label-Verkettung NUR auf die kuenftige Gewinner-Zeile (nicht-leere
-- labels sind irreversibler Nutzer-Content; ein stilles Uebernehmen nur des
-- leeren Labels haette bei zwei VERSCHIEDENEN nicht-leeren Labels eines still
-- verloren). Bewusst NICHT gruppenweit (ein korreliertes group_concat-UPDATE
-- ueber dieselbe Tabelle koennte bereits aktualisierte Zeilen erneut einlesen
-- und Labels doppeln -- die Verlierer-Zeilen loescht Schritt 4 ohnehin).
UPDATE member_feeds SET label = (
    SELECT group_concat(l, ' + ' ORDER BY l) FROM (
        SELECT DISTINCT mf2.label AS l FROM member_feeds mf2
        WHERE mf2.member_id = member_feeds.member_id
          AND mf2.url = member_feeds.url
          AND mf2.label <> ''
    )
)
WHERE member_feeds.id = (
    SELECT mf3.id FROM member_feeds mf3
    WHERE mf3.member_id = member_feeds.member_id AND mf3.url = member_feeds.url
    ORDER BY mf3.enabled DESC, mf3.id DESC LIMIT 1
)
AND EXISTS (
    SELECT 1 FROM member_feeds mf2
    WHERE mf2.member_id = member_feeds.member_id
      AND mf2.url = member_feeds.url
      AND mf2.id <> member_feeds.id
      AND mf2.label <> ''
      AND mf2.label <> member_feeds.label
);

-- Schritt 4: Dedupe von member_feeds -- arbeitet auf den normalisierten URLs
-- aus Schritt 2. Deterministische Prioritaetsregel: enabled vor disabled,
-- dann filter_mode='all' vor 'all_day' (nach dem 3a-Merge innerhalb einer
-- Gruppe neutral, bleibt als selbstdokumentierende Angabe stehen), dann
-- HOECHSTE id als Tie-Break.
-- REIHENFOLGE-INVARIANTE (Vermerk iii, wiederholt): dieses DELETE MUSS vor dem
-- Backfill (Schritt 5) laufen -- bis hierher traegt jedes blockers.feed_id
-- NULL, das Loeschen der Verlierer-Zeilen kann also NICHTS kaskadieren.
DELETE FROM member_feeds WHERE id NOT IN (
    SELECT keep_id FROM (
        SELECT id AS keep_id,
               ROW_NUMBER() OVER (
                   PARTITION BY member_id, url
                   ORDER BY enabled DESC,
                            CASE WHEN filter_mode = 'all' THEN 0 ELSE 1 END,
                            id DESC
               ) AS rn
        FROM member_feeds
    ) WHERE rn = 1
);

-- Schritt 5: Backfill fuer Mitglieder mit EXAKT EINER member_feeds-Zeile (nach
-- Dedupe), UNABHAENGIG von enabled/members.active -- ein einzelner disabled
-- Feed ist trotzdem die EINDEUTIGE Herkunft (deterministisch, kein Raten).
-- Ein Kollisions-Guard ist hier NICHT noetig: zum Migrationszeitpunkt traegt
-- noch KEINE blockers-Zeile eine feed_id, der Unique-Index (feed_id, feed_uid)
-- kann also nicht verletzt werden.
UPDATE blockers SET feed_id = (
    SELECT mf.id FROM member_feeds mf WHERE mf.member_id = blockers.member_id
)
WHERE source = 'feed'
  AND feed_id IS NULL
  AND (SELECT COUNT(*) FROM member_feeds mf2 WHERE mf2.member_id = blockers.member_id) = 1;

-- Schritt 6: Catch-all-DELETE NUR fuer Zero-Feed-Mitglieder -- spiegelt exakt
-- den BESTEHENDEN member-scoped Orphan-Cleanup in sync_all_feeds_inner, der
-- diese Zeilen beim naechsten Bulk-Sync ohnehin loeschen wuerde (kein neuer
-- Datenverlust). KEIN weiterer DELETE auf blockers in dieser Migration --
-- insbesondere KEIN Multi-Feed-Reset. Keines der DELETEs dieser Migration
-- trifft source='manual'- oder source='caldav'-Zeilen (alle WHEREs tragen
-- source = 'feed').
DELETE FROM blockers
WHERE source = 'feed'
  AND feed_id IS NULL
  AND NOT EXISTS (SELECT 1 FROM member_feeds mf WHERE mf.member_id = blockers.member_id);

-- Schritt 7: der alte, NICHT-partielle Index wuerde legitime gleiche feed_uid
-- ueber zwei Feeds desselben Mitglieds weiterhin blockieren.
-- INVARIANTE: der ersatz-gedeckte Legacy-Cleanup in blockers.rs funktioniert
-- NUR wegen dieses Drops -- ohne ihn haette der frische INSERT
-- (feed_id=A, uid) neben der Legacy-Zeile (NULL, uid) desselben Mitglieds
-- einen UNIQUE-Fehler ausgeloest statt einen "Ersatz" zu ermoeglichen.
DROP INDEX IF EXISTS idx_blockers_member_feed_uid;

-- Schritt 8: der caldav-Upsert braucht nach dem Drop weiterhin ein
-- Konfliktziel. Der neue (feed_id, feed_uid)-Index (Schritt 9) deckt
-- caldav-Zeilen NICHT ab (feed_id IS NULL, NULLs sind in Unique-Indizes
-- distinct) -- siehe Vermerk (i)/(ii).
CREATE UNIQUE INDEX IF NOT EXISTS idx_blockers_caldav_member_uid
    ON blockers(member_id, feed_uid) WHERE source = 'caldav';

-- Schritt 9: bewusst NICHT-partiell -- der Feed-Upsert nutzt ein WHERE-loses
-- Konfliktziel; manuelle Blocker (feed_id/feed_uid NULL) kollidieren nie.
CREATE UNIQUE INDEX IF NOT EXISTS idx_blockers_feed_id_uid ON blockers(feed_id, feed_uid);

-- Schritt 10: FEED-07-Duplikatschutz auf dem ab Schritt 2 normalisierten
-- Bestand.
CREATE UNIQUE INDEX IF NOT EXISTS idx_member_feeds_member_url ON member_feeds(member_id, url);

-- Schritt 11: FEED-11/D-04-Vorbereitung (Conditional GET), genutzt erst in
-- Plan 03-06.
ALTER TABLE member_feeds ADD COLUMN etag TEXT;
ALTER TABLE member_feeds ADD COLUMN last_modified TEXT;

-- One-time cleanup of round-trip-accumulated suffixes in events.title and events.description.
--
-- Background: prior to this migration, apply_icloud_changes_inner overwrote events.title
-- and events.description with iCloud-pulled SUMMARY/DESCRIPTION values. Since BandCal's
-- push-side appends " [<event_type>]" to SUMMARY and "\n\nTeilnehmer: <names>" to DESCRIPTION
-- unconditionally, every push round-trip stacked another suffix.
--
-- Code fix: apply_icloud_changes_inner now skips title/description updates for events
-- whose iCloud UID ends with "@bandcal.app" (BandCal-owned). This migration cleans up
-- historical accumulation; future pushes will no longer re-corrupt.

-- ========== TITLE: collapse stacked event-type suffixes ==========
-- 3 passes per type covers up to ~8 stacked occurrences.
UPDATE events SET title = REPLACE(title, ' [Gig] [Gig]', ' [Gig]') WHERE title LIKE '% [Gig] [Gig]%';
UPDATE events SET title = REPLACE(title, ' [Gig] [Gig]', ' [Gig]') WHERE title LIKE '% [Gig] [Gig]%';
UPDATE events SET title = REPLACE(title, ' [Gig] [Gig]', ' [Gig]') WHERE title LIKE '% [Gig] [Gig]%';

UPDATE events SET title = REPLACE(title, ' [Probe] [Probe]', ' [Probe]') WHERE title LIKE '% [Probe] [Probe]%';
UPDATE events SET title = REPLACE(title, ' [Probe] [Probe]', ' [Probe]') WHERE title LIKE '% [Probe] [Probe]%';
UPDATE events SET title = REPLACE(title, ' [Probe] [Probe]', ' [Probe]') WHERE title LIKE '% [Probe] [Probe]%';

UPDATE events SET title = REPLACE(title, ' [Meeting] [Meeting]', ' [Meeting]') WHERE title LIKE '% [Meeting] [Meeting]%';
UPDATE events SET title = REPLACE(title, ' [Meeting] [Meeting]', ' [Meeting]') WHERE title LIKE '% [Meeting] [Meeting]%';
UPDATE events SET title = REPLACE(title, ' [Meeting] [Meeting]', ' [Meeting]') WHERE title LIKE '% [Meeting] [Meeting]%';

UPDATE events SET title = REPLACE(title, ' [Sonstiges] [Sonstiges]', ' [Sonstiges]') WHERE title LIKE '% [Sonstiges] [Sonstiges]%';
UPDATE events SET title = REPLACE(title, ' [Sonstiges] [Sonstiges]', ' [Sonstiges]') WHERE title LIKE '% [Sonstiges] [Sonstiges]%';
UPDATE events SET title = REPLACE(title, ' [Sonstiges] [Sonstiges]', ' [Sonstiges]') WHERE title LIKE '% [Sonstiges] [Sonstiges]%';

-- ========== DESCRIPTION: strip empty Teilnehmer trailers and prefixes ==========
-- Trailer pattern: "<existing>\n\nTeilnehmer: " (BandCal push appended empty members section).
-- Strip up to 3 stacked trailers.
UPDATE events SET description = SUBSTR(description, 1, LENGTH(description) - LENGTH(char(10) || char(10) || 'Teilnehmer: '))
  WHERE description LIKE '%' || char(10) || char(10) || 'Teilnehmer: ';
UPDATE events SET description = SUBSTR(description, 1, LENGTH(description) - LENGTH(char(10) || char(10) || 'Teilnehmer: '))
  WHERE description LIKE '%' || char(10) || char(10) || 'Teilnehmer: ';
UPDATE events SET description = SUBSTR(description, 1, LENGTH(description) - LENGTH(char(10) || char(10) || 'Teilnehmer: '))
  WHERE description LIKE '%' || char(10) || char(10) || 'Teilnehmer: ';

-- Leading "Teilnehmer: \n\n" prefix (a real description got prefixed by an earlier empty-push roundtrip).
UPDATE events SET description = SUBSTR(description, LENGTH('Teilnehmer: ' || char(10) || char(10)) + 1)
  WHERE description LIKE 'Teilnehmer: ' || char(10) || char(10) || '%';
UPDATE events SET description = SUBSTR(description, LENGTH('Teilnehmer: ' || char(10) || char(10)) + 1)
  WHERE description LIKE 'Teilnehmer: ' || char(10) || char(10) || '%';

-- Lone "Teilnehmer: " descriptions (originally empty, contaminated by BandCal push roundtrip).
UPDATE events SET description = '' WHERE description = 'Teilnehmer: ';

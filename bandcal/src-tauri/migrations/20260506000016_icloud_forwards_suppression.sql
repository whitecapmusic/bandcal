-- Add a soft-suppression marker to icloud_event_forwards.
--
-- Background:
-- When the user cancels-and-deletes a BandCal event that was originally
-- imported from an iCloud calendar, we DELETE the iCloud source via CalDAV.
-- However, the next CalDAV pull may briefly re-discover the same UID before
-- the propagation completes (or in race conditions during multiple devices).
-- Without a suppression marker, `auto_import_icloud_events` would re-import
-- the deleted UID as a brand-new "Gig" event and even send REQUEST mails.
--
-- This column flags the forward link as "deliberately suppressed by the
-- user". `auto_import_icloud_events` excludes any iCloud event whose UID
-- has at least one suppressed forward entry.
--
-- The column is nullable; existing rows remain NULL (= active).
ALTER TABLE icloud_event_forwards ADD COLUMN suppressed_at TEXT NULL;

CREATE INDEX IF NOT EXISTS idx_icloud_forwards_suppressed
    ON icloud_event_forwards(suppressed_at)
    WHERE suppressed_at IS NOT NULL;

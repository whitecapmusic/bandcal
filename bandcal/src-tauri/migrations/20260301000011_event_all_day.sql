-- Add all_day flag to events table
-- 0 = timed event (default for existing rows), 1 = all-day event
ALTER TABLE events ADD COLUMN all_day INTEGER NOT NULL DEFAULT 0;

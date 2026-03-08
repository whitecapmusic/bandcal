-- Normalize all +00:00 suffixes to .000Z in blockers table
UPDATE blockers SET start_at = REPLACE(start_at, '+00:00', '.000Z') WHERE start_at LIKE '%+00:00';
UPDATE blockers SET end_at = REPLACE(end_at, '+00:00', '.000Z') WHERE end_at LIKE '%+00:00';

-- Normalize all +00:00 suffixes to .000Z in events table
UPDATE events SET start_at = REPLACE(start_at, '+00:00', '.000Z') WHERE start_at LIKE '%+00:00';
UPDATE events SET end_at = REPLACE(end_at, '+00:00', '.000Z') WHERE end_at LIKE '%+00:00';

-- Normalize all +00:00 suffixes in icloud_events table
UPDATE icloud_events SET start_at = REPLACE(start_at, '+00:00', '.000Z') WHERE start_at LIKE '%+00:00';
UPDATE icloud_events SET end_at = REPLACE(end_at, '+00:00', '.000Z') WHERE end_at LIKE '%+00:00';

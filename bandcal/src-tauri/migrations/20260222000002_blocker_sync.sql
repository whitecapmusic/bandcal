-- BandCal v1 SQLite Schema
-- Migration: 20260222000002_blocker_sync

-- Add filter_mode to member_feeds (values: 'all_day' | 'all'; default 'all_day' = safer)
ALTER TABLE member_feeds ADD COLUMN filter_mode TEXT NOT NULL DEFAULT 'all_day';

-- Replace global unique index on feed_uid with a composite per-member index (Pitfall 3)
-- SQLite does not support ALTER INDEX, so we drop the old index and create a new one
DROP INDEX IF EXISTS idx_blockers_feed_uid;
CREATE UNIQUE INDEX IF NOT EXISTS idx_blockers_member_feed_uid
    ON blockers(member_id, feed_uid) WHERE feed_uid IS NOT NULL;

-- Add recurrence_group_id for grouping recurring manual blocker instances
-- NULL for non-recurring and feed-sourced blockers; UUID for each recurring series
ALTER TABLE blockers ADD COLUMN recurrence_group_id TEXT;

-- BandCal v1 SQLite Schema
-- Migration: 20260222000003_fix_blocker_index
-- Fix: partial unique index (WHERE feed_uid IS NOT NULL) cannot be used by ON CONFLICT.
-- SQLite treats NULLs as distinct in unique indexes, so removing the WHERE clause is safe.

DROP INDEX IF EXISTS idx_blockers_member_feed_uid;
CREATE UNIQUE INDEX idx_blockers_member_feed_uid ON blockers(member_id, feed_uid);

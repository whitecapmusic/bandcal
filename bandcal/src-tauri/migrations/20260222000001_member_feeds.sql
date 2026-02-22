-- BandCal v1 SQLite Schema
-- Migration: 20260222000001_member_feeds

CREATE TABLE IF NOT EXISTS member_feeds (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    member_id INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
    url TEXT NOT NULL,
    label TEXT NOT NULL DEFAULT '',
    enabled INTEGER NOT NULL DEFAULT 1,
    last_synced_at TEXT,
    event_count INTEGER,
    last_error TEXT,
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX IF NOT EXISTS idx_member_feeds_member_id ON member_feeds(member_id);

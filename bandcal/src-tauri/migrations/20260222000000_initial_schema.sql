-- BandCal v1 SQLite Schema
-- Migration: 20260222000000_initial_schema

-- Settings singleton table (id=1 constraint ensures only one row)
CREATE TABLE IF NOT EXISTS settings (
    id INTEGER PRIMARY KEY DEFAULT 1 CHECK (id = 1),
    theme TEXT NOT NULL DEFAULT 'dark',
    timezone TEXT NOT NULL DEFAULT 'Europe/Berlin',
    organizer_name TEXT NOT NULL DEFAULT '',
    organizer_email TEXT NOT NULL DEFAULT '',
    smtp_host TEXT NOT NULL DEFAULT '',
    smtp_port INTEGER NOT NULL DEFAULT 587,
    smtp_user TEXT NOT NULL DEFAULT '',
    smtp_password TEXT NOT NULL DEFAULT '',
    smtp_encryption TEXT NOT NULL DEFAULT 'STARTTLS',  -- STARTTLS | SSL | NONE
    smtp_last_test_at TEXT,                             -- ISO 8601 datetime, NULL = never tested
    smtp_last_test_ok INTEGER NOT NULL DEFAULT 0,       -- 0 = fail/untested, 1 = success
    sidebar_collapsed INTEGER NOT NULL DEFAULT 0        -- 0 = expanded, 1 = collapsed
);

-- Insert default settings row (INSERT OR IGNORE ensures idempotency on re-run)
INSERT OR IGNORE INTO settings (id) VALUES (1);

-- Members table
CREATE TABLE IF NOT EXISTS members (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    email TEXT NOT NULL UNIQUE,
    role TEXT NOT NULL DEFAULT 'Musiker',  -- Manager | Musiker | Crew
    instrument TEXT,
    tags TEXT,           -- JSON array of strings e.g. '["Gitarre","Backing Vocals"]'
    ics_feed_url TEXT,
    active INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX IF NOT EXISTS idx_members_active ON members(active);
CREATE INDEX IF NOT EXISTS idx_members_role ON members(role);

-- Events table
CREATE TABLE IF NOT EXISTS events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    uid TEXT NOT NULL UNIQUE,        -- generated once at INSERT (UUID), never changed
    title TEXT NOT NULL,
    start_at TEXT NOT NULL,          -- ISO 8601 datetime, stored as UTC
    end_at TEXT NOT NULL,            -- ISO 8601 datetime, stored as UTC
    location TEXT,
    description TEXT,
    event_type TEXT NOT NULL DEFAULT 'Sonstiges',  -- Gig | Probe | Meeting | Sonstiges
    status TEXT NOT NULL DEFAULT 'TENTATIVE',       -- TENTATIVE | CONFIRMED | CANCELLED
    sequence INTEGER NOT NULL DEFAULT 0,            -- increments on each update for iCal
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX IF NOT EXISTS idx_events_status ON events(status);
CREATE INDEX IF NOT EXISTS idx_events_start_at ON events(start_at);

-- Event-members junction table (many-to-many)
CREATE TABLE IF NOT EXISTS event_members (
    event_id INTEGER NOT NULL REFERENCES events(id) ON DELETE CASCADE,
    member_id INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
    PRIMARY KEY (event_id, member_id)
);

-- Blockers table (member unavailability periods)
CREATE TABLE IF NOT EXISTS blockers (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    member_id INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
    start_at TEXT NOT NULL,          -- ISO 8601 datetime
    end_at TEXT NOT NULL,            -- ISO 8601 datetime
    title TEXT NOT NULL,
    note TEXT,
    all_day INTEGER NOT NULL DEFAULT 0,   -- 0 = timed, 1 = all-day event
    feed_uid TEXT,                        -- NULL = manual entry; non-NULL = from ICS feed
    source TEXT NOT NULL DEFAULT 'manual',  -- manual | feed
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX IF NOT EXISTS idx_blockers_member_id ON blockers(member_id);
CREATE INDEX IF NOT EXISTS idx_blockers_start_at ON blockers(start_at);
-- Partial unique index: feed_uid must be unique among feed-sourced blockers only
CREATE UNIQUE INDEX IF NOT EXISTS idx_blockers_feed_uid ON blockers(feed_uid) WHERE feed_uid IS NOT NULL;

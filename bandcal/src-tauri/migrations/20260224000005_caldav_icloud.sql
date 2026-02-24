-- CalDAV connection settings (extend singleton settings table)
ALTER TABLE settings ADD COLUMN caldav_url TEXT NOT NULL DEFAULT 'https://caldav.icloud.com';
ALTER TABLE settings ADD COLUMN caldav_username TEXT NOT NULL DEFAULT '';
ALTER TABLE settings ADD COLUMN caldav_password TEXT NOT NULL DEFAULT '';
ALTER TABLE settings ADD COLUMN caldav_calendar_path TEXT NOT NULL DEFAULT '';
ALTER TABLE settings ADD COLUMN caldav_calendar_name TEXT NOT NULL DEFAULT '';
ALTER TABLE settings ADD COLUMN caldav_server_url TEXT NOT NULL DEFAULT '';
ALTER TABLE settings ADD COLUMN caldav_principal_path TEXT NOT NULL DEFAULT '';
ALTER TABLE settings ADD COLUMN caldav_last_test_at TEXT;
ALTER TABLE settings ADD COLUMN caldav_last_test_ok INTEGER NOT NULL DEFAULT 0;
ALTER TABLE settings ADD COLUMN caldav_connected INTEGER NOT NULL DEFAULT 0;

-- iCloud event cache
CREATE TABLE IF NOT EXISTS icloud_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    uid TEXT NOT NULL UNIQUE,
    etag TEXT,
    href TEXT,
    title TEXT NOT NULL,
    start_at TEXT NOT NULL,
    end_at TEXT NOT NULL,
    location TEXT,
    description TEXT,
    all_day INTEGER NOT NULL DEFAULT 0,
    raw_ics TEXT,
    last_synced_at TEXT NOT NULL DEFAULT (datetime('now')),
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX IF NOT EXISTS idx_icloud_events_start_at ON icloud_events(start_at);
CREATE INDEX IF NOT EXISTS idx_icloud_events_uid ON icloud_events(uid);

-- Track which iCloud events have been forwarded to BandCal events
CREATE TABLE IF NOT EXISTS icloud_event_forwards (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    icloud_event_id INTEGER NOT NULL REFERENCES icloud_events(id) ON DELETE CASCADE,
    bandcal_event_id INTEGER NOT NULL REFERENCES events(id) ON DELETE CASCADE,
    forwarded_at TEXT NOT NULL DEFAULT (datetime('now')),
    source_etag TEXT,
    source_title TEXT,
    source_start_at TEXT,
    source_end_at TEXT,
    source_location TEXT,
    source_description TEXT
);

CREATE INDEX IF NOT EXISTS idx_icloud_forwards_icloud ON icloud_event_forwards(icloud_event_id);
CREATE INDEX IF NOT EXISTS idx_icloud_forwards_bandcal ON icloud_event_forwards(bandcal_event_id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_icloud_forwards_pair ON icloud_event_forwards(icloud_event_id, bandcal_event_id);

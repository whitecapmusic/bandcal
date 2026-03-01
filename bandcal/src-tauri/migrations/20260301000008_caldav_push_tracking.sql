-- Track items pushed to CalDAV (blockers + events)
CREATE TABLE IF NOT EXISTS caldav_push_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    item_type TEXT NOT NULL,          -- 'blocker' | 'event'
    item_id INTEGER NOT NULL,         -- blockers.id or events.id
    caldav_uid TEXT NOT NULL,          -- UID used in the VEVENT
    caldav_href TEXT,                  -- full CalDAV resource URL after PUT
    caldav_etag TEXT,                  -- ETag returned by server
    pushed_at TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_caldav_push_item ON caldav_push_log(item_type, item_id);
CREATE INDEX IF NOT EXISTS idx_caldav_push_uid ON caldav_push_log(caldav_uid);

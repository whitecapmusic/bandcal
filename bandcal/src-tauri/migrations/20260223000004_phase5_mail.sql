-- Phase 5: ICS-Generierung + E-Mail-Versand — DB Migration
-- Adds band_name to settings and creates event_send_log for per-recipient tracking.

-- Add band_name to settings (Phase 5 branding — shown in email header)
ALTER TABLE settings ADD COLUMN band_name TEXT NOT NULL DEFAULT '';

-- Send log: one row per event per recipient per send action
CREATE TABLE IF NOT EXISTS event_send_log (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    event_id        INTEGER NOT NULL REFERENCES events(id) ON DELETE CASCADE,
    member_id       INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
    sent_at         TEXT NOT NULL DEFAULT (datetime('now')),   -- ISO 8601 UTC
    sequence_sent   INTEGER NOT NULL DEFAULT 0,                -- SEQUENCE value when sent
    method          TEXT NOT NULL DEFAULT 'REQUEST',           -- REQUEST | CANCEL
    status          TEXT NOT NULL DEFAULT 'sent',             -- sent | failed | pending
    error           TEXT                                       -- NULL on success
);

CREATE INDEX IF NOT EXISTS idx_send_log_event_id  ON event_send_log(event_id);
CREATE INDEX IF NOT EXISTS idx_send_log_member_id ON event_send_log(member_id);

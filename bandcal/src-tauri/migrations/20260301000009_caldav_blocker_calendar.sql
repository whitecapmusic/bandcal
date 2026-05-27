-- Add separate blocker calendar selection for CalDAV push.
-- Events go to the main calendar (caldav_calendar_path),
-- blockers go to a separate "Gesperrt" calendar.
ALTER TABLE settings ADD COLUMN caldav_blocker_calendar_path TEXT NOT NULL DEFAULT '';
ALTER TABLE settings ADD COLUMN caldav_blocker_calendar_name TEXT NOT NULL DEFAULT '';

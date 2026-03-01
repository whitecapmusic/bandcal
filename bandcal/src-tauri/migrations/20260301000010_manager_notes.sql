-- Add manager_notes column to events and blockers tables.
-- Private notes for the manager, synced to CalDAV but NOT included in email invitations.
ALTER TABLE events ADD COLUMN manager_notes TEXT;
ALTER TABLE blockers ADD COLUMN manager_notes TEXT;

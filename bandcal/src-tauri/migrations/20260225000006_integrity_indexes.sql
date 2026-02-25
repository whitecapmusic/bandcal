-- Migration: 20260225000006_integrity_indexes
-- Phase 8: Add missing indexes for query performance

-- event_members.member_id: used in JOIN queries for send status, conflict checks
CREATE INDEX IF NOT EXISTS idx_event_members_member_id ON event_members(member_id);

-- member_feeds.enabled: used in WHERE enabled = 1 for feed sync queries
CREATE INDEX IF NOT EXISTS idx_member_feeds_enabled ON member_feeds(enabled);

-- event_send_log.sent_at: used in ORDER BY sent_at DESC for status queries
CREATE INDEX IF NOT EXISTS idx_send_log_sent_at ON event_send_log(sent_at);

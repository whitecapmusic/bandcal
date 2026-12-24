-- SEC-13 / D-22: Die Einladung lief ins Sende-Zeitlimit und ist möglicherweise
-- angekommen. status bleibt failed; bestehende Zeilen gelten als nicht angekommen.
ALTER TABLE event_send_log ADD COLUMN maybe_delivered INTEGER NOT NULL DEFAULT 0;

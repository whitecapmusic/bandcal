-- HYG-03: Indizes auf blockers
CREATE INDEX IF NOT EXISTS idx_blockers_recurrence_group_id
    ON blockers(recurrence_group_id)
    WHERE recurrence_group_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_blockers_end_at
    ON blockers(end_at);

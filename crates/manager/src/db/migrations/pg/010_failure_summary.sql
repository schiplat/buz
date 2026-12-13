-- The failure cause a failed/timeout job carries, derived once at the
-- terminal transition from the step statuses and the stored log rows.
-- NULL/empty = no cause stored; the dashboard falls back to the first
-- failed step.
ALTER TABLE jobs ADD COLUMN IF NOT EXISTS failure_summary TEXT NOT NULL DEFAULT '';

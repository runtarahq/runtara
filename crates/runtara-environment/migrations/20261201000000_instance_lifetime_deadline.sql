-- A workflow's :max-lifetime: the time by which a run must have finished,
-- parks included. Set when the run starts (created_at + its lifetime); the
-- wake scheduler fails a run still going after it. NULL: no lifetime.
ALTER TABLE instance_images ADD COLUMN IF NOT EXISTS lifetime_deadline TIMESTAMPTZ;

CREATE INDEX IF NOT EXISTS instance_images_lifetime_deadline_idx
    ON instance_images (lifetime_deadline)
    WHERE lifetime_deadline IS NOT NULL;

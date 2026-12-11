-- Retire the per-version step-event switch: every run reports its steps
-- (docs/dry-run-same-artifact.md, "Step events, always"), so neither a
-- workflow's version nor a compilation records whether it does.
DROP INDEX IF EXISTS idx_definitions_track_events;
ALTER TABLE workflow_definitions
    DROP COLUMN IF EXISTS track_events;
ALTER TABLE workflow_compilations
    DROP COLUMN IF EXISTS track_events;

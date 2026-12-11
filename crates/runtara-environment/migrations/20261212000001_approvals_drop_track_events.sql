-- Retire the step-event switch from what the engine approved: every run
-- reports its steps, so an approval names a version by its source alone.
-- The key is (tenant_id, workflow_id, version), which never held the switch,
-- so no two rows become one.
ALTER TABLE workflow_approvals
    DROP COLUMN IF EXISTS track_events;

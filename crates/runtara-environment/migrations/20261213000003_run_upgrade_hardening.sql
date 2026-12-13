-- Verified upgrade checks that allow a move (`pass` or `warn`): `apply`
-- requires a matching record for the exact `(tenant_id, instance_id,
-- target_image_id, fingerprint, decisions_hash)` so an unchecked, failed, or
-- decision-pending check cannot be bypassed, and so `apply` knows whether the
-- target parks on different wakes than the baseline.
CREATE TABLE instance_upgrade_checks (
    tenant_id TEXT NOT NULL,
    instance_id TEXT NOT NULL REFERENCES instances(instance_id) ON DELETE CASCADE,
    target_image_id TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    decisions_hash TEXT NOT NULL,
    verdict TEXT NOT NULL CHECK (verdict IN ('pass', 'warn')),
    wakes_changed BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (instance_id, target_image_id, fingerprint, decisions_hash)
);

CREATE INDEX idx_instance_upgrade_checks_tenant
    ON instance_upgrade_checks(tenant_id);
CREATE INDEX idx_instance_upgrade_checks_created
    ON instance_upgrade_checks(created_at);

ALTER TABLE instance_upgrade_checks ENABLE ROW LEVEL SECURITY;
ALTER TABLE instance_upgrade_checks FORCE ROW LEVEL SECURITY;
CREATE POLICY runtara_tenant ON instance_upgrade_checks
    USING (tenant_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()))
    WITH CHECK (tenant_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()));

-- Lease columns let `RunUpgradeJobs::work` claim an active job in a short
-- transaction and release the row lock before running external shadow replays.
-- `next_wake_at` paces wakes relative to wall time instead of cumulative count.
ALTER TABLE upgrade_jobs
    ADD COLUMN lease_owner TEXT,
    ADD COLUMN leased_until TIMESTAMPTZ,
    ADD COLUMN next_wake_at TIMESTAMPTZ;

-- How often a job tried a run and failed for a reason that may pass (the
-- runner, the database): it is tried again a few times, then recorded as
-- staying, so one run that always fails so does not stop its job.
ALTER TABLE upgrade_job_runs ADD COLUMN attempts INTEGER NOT NULL DEFAULT 0;

-- Covering indexes for `RunUpgradeJobs::list` and `RunUpgradeJobs::get`.
CREATE INDEX idx_upgrade_jobs_workflow
    ON upgrade_jobs(tenant_id, workflow_id, created_at DESC, id);
CREATE INDEX idx_upgrade_job_runs_job_recent
    ON upgrade_job_runs(job_id, created_at DESC, instance_id);

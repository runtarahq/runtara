-- Moving a workflow's parked runs onto a newer version, in the background
-- (a bulk upgrade): one job per request, worked through by the engine a few
-- runs at a time, each checked and moved on its own (`run_upgrade`).
--
-- `on_upgrade` is what the target version's header says a run does at a step
-- that needs a decision (`:on-upgrade`): `skip` it where it may be skipped,
-- `run` it on wake; a run any other step needs a decision for stays.
-- `cursor` is the last run worked on: runs are taken in id order after it.
CREATE TABLE upgrade_jobs (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id TEXT NOT NULL,
    workflow_id TEXT NOT NULL,
    to_version INTEGER NOT NULL,
    to_image_id TEXT NOT NULL,
    on_upgrade TEXT CHECK (on_upgrade IN ('skip', 'run')),
    asked_by TEXT,
    state TEXT NOT NULL DEFAULT 'pending'
        CHECK (state IN ('pending', 'running', 'done', 'cancelled')),
    cursor TEXT,
    checked INTEGER NOT NULL DEFAULT 0,
    moved INTEGER NOT NULL DEFAULT 0,
    stayed INTEGER NOT NULL DEFAULT 0,
    woken INTEGER NOT NULL DEFAULT 0,
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    finished_at TIMESTAMPTZ
);

-- One job at a time works on a workflow's runs.
CREATE UNIQUE INDEX upgrade_jobs_one_active ON upgrade_jobs(tenant_id, workflow_id)
    WHERE state IN ('pending', 'running');
CREATE INDEX upgrade_jobs_active ON upgrade_jobs(tenant_id, created_at)
    WHERE state IN ('pending', 'running');

-- What a job did with each run it worked on.
CREATE TABLE upgrade_job_runs (
    job_id UUID NOT NULL REFERENCES upgrade_jobs(id) ON DELETE CASCADE,
    tenant_id TEXT NOT NULL,
    instance_id TEXT NOT NULL,
    verdict TEXT NOT NULL,
    moved BOOLEAN NOT NULL,
    reasons JSONB NOT NULL DEFAULT '[]'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (job_id, instance_id)
);

CREATE INDEX idx_upgrade_job_runs_tenant ON upgrade_job_runs(tenant_id);

ALTER TABLE upgrade_jobs ENABLE ROW LEVEL SECURITY;
ALTER TABLE upgrade_jobs FORCE ROW LEVEL SECURITY;
CREATE POLICY runtara_tenant ON upgrade_jobs
    USING (tenant_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()))
    WITH CHECK (tenant_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()));

ALTER TABLE upgrade_job_runs ENABLE ROW LEVEL SECURITY;
ALTER TABLE upgrade_job_runs FORCE ROW LEVEL SECURITY;
CREATE POLICY runtara_tenant ON upgrade_job_runs
    USING (tenant_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()))
    WITH CHECK (tenant_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()));

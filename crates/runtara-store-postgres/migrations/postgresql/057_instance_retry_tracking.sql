-- Retry-from-step metadata on instances and step attempt history archive.
-- Never modifies committed migrations 001..056.

ALTER TABLE instances
    ADD COLUMN IF NOT EXISTS retried_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS retried_from_step INTEGER;

ALTER TABLE instances
    DROP CONSTRAINT IF EXISTS instances_retried_from_step_valid;
ALTER TABLE instances
    ADD CONSTRAINT instances_retried_from_step_valid
    CHECK (retried_from_step IS NULL OR retried_from_step >= 1);

CREATE TABLE IF NOT EXISTS instance_step_attempts (
    id BIGSERIAL PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    instance_id TEXT NOT NULL REFERENCES instances(instance_id) ON DELETE CASCADE,
    step_id TEXT NOT NULL,
    scope_id TEXT,
    parent_scope_id TEXT,
    step_name TEXT,
    step_type TEXT NOT NULL,
    attempt INTEGER NOT NULL CHECK (attempt >= 1),
    status TEXT NOT NULL,
    started_at TIMESTAMPTZ NOT NULL,
    completed_at TIMESTAMPTZ,
    duration_ms BIGINT,
    waited_ms_before BIGINT,
    manual BOOLEAN NOT NULL DEFAULT TRUE,
    error TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()
);

CREATE INDEX IF NOT EXISTS idx_instance_step_attempts_instance_step
    ON instance_step_attempts (instance_id, step_id, attempt, id);
CREATE INDEX IF NOT EXISTS idx_instance_step_attempts_tenant_id
    ON instance_step_attempts (tenant_id);

DROP TRIGGER IF EXISTS instance_step_attempts_fill_tenant_id ON instance_step_attempts;
CREATE TRIGGER instance_step_attempts_fill_tenant_id
    BEFORE INSERT ON instance_step_attempts
    FOR EACH ROW EXECUTE FUNCTION runtara_fill_tenant_id('instances', 'instance_id', 'instance_id');

ALTER TABLE instance_step_attempts ENABLE ROW LEVEL SECURITY;
ALTER TABLE instance_step_attempts FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS runtara_tenant ON instance_step_attempts;
CREATE POLICY runtara_tenant ON instance_step_attempts
    USING (tenant_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()))
    WITH CHECK (tenant_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()));

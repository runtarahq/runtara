-- Immutable per-(instance, model) AI token usage ledger materialized on terminal
-- transitions and pre-sweep debug retention backstop.
CREATE TABLE instance_ai_usage (
    tenant_id TEXT NOT NULL,
    instance_id TEXT NOT NULL,
    workflow_id TEXT NOT NULL,
    model TEXT NOT NULL,
    calls BIGINT NOT NULL DEFAULT 0,
    prompt_tokens BIGINT NOT NULL DEFAULT 0,
    completion_tokens BIGINT NOT NULL DEFAULT 0,
    cache_read_tokens BIGINT NOT NULL DEFAULT 0,
    cache_write_tokens BIGINT NOT NULL DEFAULT 0,
    recorded_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (instance_id, model)
);

CREATE INDEX idx_instance_ai_usage_tenant_time
    ON instance_ai_usage (tenant_id, recorded_at DESC);
CREATE INDEX idx_instance_ai_usage_tenant_wf_time
    ON instance_ai_usage (tenant_id, workflow_id, recorded_at DESC);

ALTER TABLE instance_ai_usage ENABLE ROW LEVEL SECURITY;
ALTER TABLE instance_ai_usage FORCE ROW LEVEL SECURITY;
CREATE POLICY runtara_tenant ON instance_ai_usage
    USING (tenant_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()))
    WITH CHECK (tenant_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()));

-- M5: Persist decision submission notes, actor attribution, onTimeout='remind'
-- tracking, and batch submit idempotency receipts with fail-closed RLS.
-- Never modifies committed migrations 001..057.

ALTER TABLE instance_input_requests
    ADD COLUMN IF NOT EXISTS note TEXT,
    ADD COLUMN IF NOT EXISTS answered_by TEXT,
    ADD COLUMN IF NOT EXISTS on_timeout TEXT NOT NULL DEFAULT 'fail',
    ADD COLUMN IF NOT EXISTS reminded_at TIMESTAMPTZ;

ALTER TABLE instance_input_requests
    DROP CONSTRAINT IF EXISTS instance_input_requests_note_len;
ALTER TABLE instance_input_requests
    ADD CONSTRAINT instance_input_requests_note_len
    CHECK (note IS NULL OR char_length(note) <= 2000);

ALTER TABLE instance_input_requests
    DROP CONSTRAINT IF EXISTS instance_input_requests_on_timeout_valid;
ALTER TABLE instance_input_requests
    ADD CONSTRAINT instance_input_requests_on_timeout_valid
    CHECK (on_timeout IN ('fail', 'remind'));

CREATE INDEX IF NOT EXISTS idx_instance_input_requests_tenant_request
    ON instance_input_requests (tenant_id, request_id);

CREATE TABLE IF NOT EXISTS input_batch_receipts (
    tenant_id TEXT NOT NULL,
    operation_id TEXT NOT NULL,
    request_hash TEXT NOT NULL,
    response_json JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, operation_id)
);

ALTER TABLE input_batch_receipts ENABLE ROW LEVEL SECURITY;
ALTER TABLE input_batch_receipts FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS runtara_tenant ON input_batch_receipts;
CREATE POLICY runtara_tenant ON input_batch_receipts
    USING (tenant_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()))
    WITH CHECK (tenant_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()));

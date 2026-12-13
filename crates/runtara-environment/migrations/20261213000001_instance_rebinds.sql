-- A parked run moved onto another version of its workflow (an upgrade): one
-- row per move, written in the transaction that moves the run's image
-- binding. It keeps what the move was decided on, so a view of the run can
-- show where it came from and a later move can be undone through the same
-- check.
--
-- It names images by id and keeps their names, and has no foreign key to
-- `images`: removing an image a run left is not refused by this history.
CREATE TABLE instance_rebinds (
    id BIGSERIAL PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    instance_id TEXT NOT NULL REFERENCES instances(instance_id) ON DELETE CASCADE,
    from_image_id TEXT NOT NULL,
    from_image_name TEXT NOT NULL,
    to_image_id TEXT NOT NULL,
    to_image_name TEXT NOT NULL,
    -- Who asked for it, when someone did.
    asked_by TEXT,
    -- What was decided for each step the check named (`run`, `skip`, `map`),
    -- by record key.
    decisions JSONB NOT NULL DEFAULT '{}'::jsonb,
    -- The records a `map` moved: their old key, by their new one.
    moved_records JSONB NOT NULL DEFAULT '{}'::jsonb,
    -- The fingerprint of the run the check and the move saw.
    fingerprint TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()
);

CREATE INDEX idx_instance_rebinds_instance ON instance_rebinds(instance_id, id);
CREATE INDEX idx_instance_rebinds_tenant ON instance_rebinds(tenant_id);

ALTER TABLE instance_rebinds ENABLE ROW LEVEL SECURITY;
ALTER TABLE instance_rebinds FORCE ROW LEVEL SECURITY;
CREATE POLICY runtara_tenant ON instance_rebinds
    USING (tenant_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()))
    WITH CHECK (tenant_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()));

-- Workspace-level BlobRef storage configuration (Tier 1 platform scratch vs
-- Tier 2 enterprise BYO sealed storage connection; docs/blobref.md §3.2).
-- Read and mutated exclusively on the engine role so the API role never touches
-- connection references or storage configuration directly.

CREATE TABLE tenant_blob_config (
    tenant_id     TEXT PRIMARY KEY,
    storage_mode  TEXT NOT NULL DEFAULT 'platform_scratch'
                  CHECK (storage_mode IN ('platform_scratch', 'byo_connection')),
    connection_id TEXT,
    bucket        TEXT,
    prefix        TEXT,
    ttl_policy    TEXT NOT NULL DEFAULT 'retain'
                  CHECK (ttl_policy IN ('ephemeral', 'retain')),
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

ALTER TABLE tenant_blob_config ENABLE ROW LEVEL SECURITY;
ALTER TABLE tenant_blob_config FORCE ROW LEVEL SECURITY;
CREATE POLICY runtara_tenant ON tenant_blob_config
    USING (tenant_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()))
    WITH CHECK (tenant_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()));

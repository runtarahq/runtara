-- Durable metadata ledger, run-pinning join table, and atomic per-tenant quota
-- tracking for `BlobRef` binary objects (docs/blobref.md).
-- All three tables enforce fail-closed row-level security via runtara_all_tenants().

CREATE TABLE run_blobs (
    blob_id          TEXT PRIMARY KEY,              -- "blob_<uuidv7>"
    tenant_id        TEXT NOT NULL,
    instance_id      TEXT REFERENCES instances(instance_id) ON DELETE SET NULL,
    storage_kind     TEXT NOT NULL CHECK (storage_kind IN ('platform_scratch', 'byo_connection')),
    connection_id    TEXT,                          -- NULL for platform_scratch; sealed conn ID for BYO
    bucket           TEXT,                          -- NULL when implied by store URL; bucket/container for BYO
    object_key       TEXT NOT NULL,
    filename         TEXT,
    content_type     TEXT NOT NULL,
    size_bytes       BIGINT NOT NULL CHECK (size_bytes >= 0),
    sha256           TEXT,                          -- 64 lowercase hex once committed
    state            TEXT NOT NULL CHECK (state IN ('uploading', 'ready', 'pinned', 'expired', 'deleted')),
    source_kind      TEXT NOT NULL CHECK (source_kind IN (
                         'direct_upload', 'webhook_intake', 'http_download',
                         'sftp', 's3', 'agent_output', 'dry_run_fixture'
                     )),
    idempotency_key  TEXT,                          -- deterministic durability/site key or Idempotency-Key
    pinned_until     TIMESTAMPTZ,
    expires_at       TIMESTAMPTZ NOT NULL,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at       TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_run_blobs_gc
    ON run_blobs (tenant_id, state, expires_at);

CREATE INDEX idx_run_blobs_instance
    ON run_blobs (tenant_id, instance_id)
    WHERE instance_id IS NOT NULL;

CREATE UNIQUE INDEX idx_run_blobs_idempotency
    ON run_blobs (tenant_id, instance_id, idempotency_key)
    WHERE instance_id IS NOT NULL AND idempotency_key IS NOT NULL AND state <> 'deleted';

CREATE INDEX idx_run_blobs_sha256
    ON run_blobs (tenant_id, sha256)
    WHERE sha256 IS NOT NULL;

CREATE INDEX idx_run_blobs_object_key
    ON run_blobs (tenant_id, storage_kind, COALESCE(connection_id, ''), COALESCE(bucket, ''), object_key);

ALTER TABLE run_blobs ENABLE ROW LEVEL SECURITY;
ALTER TABLE run_blobs FORCE ROW LEVEL SECURITY;
CREATE POLICY run_blobs_tenant_policy ON run_blobs
    USING (tenant_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()))
    WITH CHECK (tenant_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()));

-- Join table pinning a blob to additional runs (child runs via control/start,
-- Engine::replay) without aliasing mutable run_blobs rows onto one object_key.
CREATE TABLE run_blob_pins (
    blob_id          TEXT NOT NULL REFERENCES run_blobs(blob_id) ON DELETE CASCADE,
    tenant_id        TEXT NOT NULL,
    instance_id      TEXT NOT NULL REFERENCES instances(instance_id) ON DELETE CASCADE,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (blob_id, instance_id)
);

CREATE INDEX idx_run_blob_pins_instance
    ON run_blob_pins (tenant_id, instance_id);

ALTER TABLE run_blob_pins ENABLE ROW LEVEL SECURITY;
ALTER TABLE run_blob_pins FORCE ROW LEVEL SECURITY;
CREATE POLICY run_blob_pins_tenant_policy ON run_blob_pins
    USING (tenant_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()))
    WITH CHECK (tenant_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()));

-- Atomic runtime-DB quota ledger: prevents split-brain drift vs server DB.
CREATE TABLE tenant_blob_usage (
    tenant_id     TEXT PRIMARY KEY,
    active_bytes  BIGINT NOT NULL DEFAULT 0 CHECK (active_bytes >= 0),
    active_count  BIGINT NOT NULL DEFAULT 0 CHECK (active_count >= 0),
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

ALTER TABLE tenant_blob_usage ENABLE ROW LEVEL SECURITY;
ALTER TABLE tenant_blob_usage FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_blob_usage_tenant_policy ON tenant_blob_usage
    USING (tenant_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()))
    WITH CHECK (tenant_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()));

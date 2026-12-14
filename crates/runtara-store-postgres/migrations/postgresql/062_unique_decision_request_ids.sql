-- Scope decision request_id values to (instance_id, signal_id) across all
-- tenants and enforce tenant-wide uniqueness of request_id.
SELECT set_config('runtara.all_tenants', 'on', true);

UPDATE instance_input_requests
SET request_id = encode(
    sha256(
        convert_to(instance_id, 'UTF8')
        || '\x00'::bytea
        || convert_to(signal_id, 'UTF8')
    ),
    'hex'
)
WHERE request_id <> encode(
    sha256(
        convert_to(instance_id, 'UTF8')
        || '\x00'::bytea
        || convert_to(signal_id, 'UTF8')
    ),
    'hex'
);

DROP INDEX IF EXISTS idx_instance_input_requests_tenant_request;
CREATE UNIQUE INDEX idx_instance_input_requests_tenant_request
    ON instance_input_requests (tenant_id, request_id);

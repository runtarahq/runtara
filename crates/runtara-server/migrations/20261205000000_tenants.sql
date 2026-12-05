-- The tenants this server serves. A tenant is served once it has a row here
-- (`runtara-server tenants add`), from the server's next start; on an empty
-- table the first start adds TENANT_ID's. It replaces RUNTARA_SERVED_TENANTS.
--
-- The table has no tenant column to police: it is the list of tenants, the
-- host's to keep.
CREATE TABLE IF NOT EXISTS tenants (
    id TEXT PRIMARY KEY CHECK (id ~ '^[A-Za-z0-9_-]{1,128}$'),
    created_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW()
);

-- Retire the tenant's default file storage: nothing outside a workflow works
-- with a tenant's storage, and nothing read the flag or its `object_storage`
-- default. A connection stays the default for an agent it serves.
DELETE FROM connection_defaults WHERE default_for = 'object_storage';
DROP INDEX IF EXISTS idx_connections_default_file_storage;
ALTER TABLE connection_data_entity
    DROP COLUMN IF EXISTS is_default_file_storage;

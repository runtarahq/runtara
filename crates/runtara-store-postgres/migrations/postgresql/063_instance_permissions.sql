-- Persist optional within-tenant permission sets on workflow instances
-- (docs/run-permissions.md). NULL means full tenant authority.
ALTER TABLE instances
    ADD COLUMN IF NOT EXISTS permissions JSONB;

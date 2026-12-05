-- Each tenant's operational limits, kept on its row (`runtara-server tenants
-- set`). A NULL limit is the server's default (`RUNTARA_DEFAULT_<LIMIT>`), and
-- without one, no limit. They replace the entitlements runtara read from its
-- environment, which it no longer reads.
--
-- `oauth_apps` names the platform OAuth apps (`platform_oauth_app`) the
-- tenant's connections may use: NULL for every one, a list for those only.
--
-- A change is announced on the channel `runtara_tenants` with the tenant's id,
-- so a running server applies it without a restart.
ALTER TABLE tenants
    ADD COLUMN max_concurrent_executions INTEGER CHECK (max_concurrent_executions > 0),
    ADD COLUMN api_requests_per_minute INTEGER CHECK (api_requests_per_minute > 0),
    ADD COLUMN compilations_per_hour INTEGER CHECK (compilations_per_hour > 0),
    ADD COLUMN workflow_calls_per_minute INTEGER CHECK (workflow_calls_per_minute > 0),
    ADD COLUMN object_model_bulk_request_limit INTEGER CHECK (object_model_bulk_request_limit > 0),
    ADD COLUMN max_workflows INTEGER CHECK (max_workflows >= 0),
    ADD COLUMN max_object_schemas INTEGER CHECK (max_object_schemas >= 0),
    ADD COLUMN max_api_keys INTEGER CHECK (max_api_keys >= 0),
    ADD COLUMN oauth_apps TEXT[],
    ADD COLUMN updated_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW();

CREATE OR REPLACE FUNCTION tenants_notify() RETURNS trigger AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        PERFORM pg_notify('runtara_tenants', OLD.id);
        RETURN OLD;
    END IF;
    PERFORM pg_notify('runtara_tenants', NEW.id);
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER tenants_notify
    AFTER INSERT OR UPDATE OR DELETE ON tenants
    FOR EACH ROW EXECUTE FUNCTION tenants_notify();

-- The process-state record the plan check kept, its only use.
DROP TABLE IF EXISTS metadata;

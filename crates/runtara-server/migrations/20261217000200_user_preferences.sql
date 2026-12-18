-- Per-user workspace UI preferences (SYN-988).
CREATE TABLE IF NOT EXISTS user_preferences (
    org_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    preferences JSONB NOT NULL DEFAULT '{}'::jsonb,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (org_id, user_id)
);

ALTER TABLE user_preferences ENABLE ROW LEVEL SECURITY;
ALTER TABLE user_preferences FORCE ROW LEVEL SECURITY;
CREATE POLICY runtara_tenant ON user_preferences
    USING (org_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()))
    WITH CHECK (org_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()));

-- Who belongs to a tenant, with which role, is the tenant's own record:
-- `workspace_members` is read on every request, and only the engine writes
-- it. A removed member keeps a row (`removed_at`) so what they did still
-- has a name.
--
-- Rows seated before this were seated for whoever signed in; they stay
-- members with the role they were seated with.
ALTER TABLE workspace_members
    ADD COLUMN IF NOT EXISTS invited_by TEXT,
    ADD COLUMN IF NOT EXISTS removed_at TIMESTAMPTZ;

CREATE INDEX IF NOT EXISTS idx_workspace_members_user
    ON workspace_members (user_id) WHERE removed_at IS NULL;

-- An invitation is a link: only the SHA-256 of its token is kept, and only
-- the verified email it was sent to may accept it.
CREATE TABLE workspace_invitations (
    id TEXT PRIMARY KEY,
    org_id TEXT NOT NULL,
    email TEXT NOT NULL,
    role TEXT NOT NULL CHECK (role IN ('owner', 'admin', 'member', 'viewer')),
    space_id TEXT REFERENCES spaces(id) ON DELETE SET NULL,
    token_sha256 TEXT NOT NULL UNIQUE,
    invited_by TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    expires_at TIMESTAMPTZ NOT NULL,
    accepted_at TIMESTAMPTZ,
    accepted_by TEXT
);
CREATE UNIQUE INDEX idx_workspace_invitations_open_email
    ON workspace_invitations (org_id, LOWER(email)) WHERE accepted_at IS NULL;

ALTER TABLE workspace_invitations ENABLE ROW LEVEL SECURITY;
ALTER TABLE workspace_invitations FORCE ROW LEVEL SECURITY;
CREATE POLICY runtara_tenant ON workspace_invitations
    USING (org_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()))
    WITH CHECK (org_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()));

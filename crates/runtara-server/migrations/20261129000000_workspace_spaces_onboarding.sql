-- Workspaces, spaces, dimensions, members, invitations, onboarding, grouping,
-- and space/tag placement columns for workflows, connections, tables, and triggers.
--
-- API-owned tables (`workspaces`, `dimensions`, `spaces`, `workspace_members`,
-- `workspace_invitations`, `onboarding_setup`, `space_grouping_dismissals`) use
-- `org_id` and are granted to `api_role`. `object_schema_placements` uses
-- `tenant_id` and is engine-owned (no `api_role` grant).

CREATE TABLE IF NOT EXISTS workspaces (
    org_id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    top_space_id TEXT NOT NULL,
    time_zone TEXT NOT NULL DEFAULT 'UTC',
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS dimensions (
    id TEXT PRIMARY KEY,
    org_id TEXT NOT NULL,
    key TEXT NOT NULL,
    name TEXT NOT NULL,
    noun TEXT NOT NULL,
    none_label TEXT NOT NULL,
    position INTEGER NOT NULL CHECK (position IN (0, 1)),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (org_id, key),
    UNIQUE (org_id, position)
);
CREATE INDEX IF NOT EXISTS idx_dimensions_org_pos
    ON dimensions (org_id, position);

CREATE TABLE IF NOT EXISTS spaces (
    id TEXT PRIMARY KEY,
    org_id TEXT NOT NULL,
    name TEXT NOT NULL,
    slug TEXT NOT NULL,
    parent_id TEXT REFERENCES spaces(id),
    dimension_id TEXT REFERENCES dimensions(id) ON DELETE SET NULL,
    icon TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_spaces_top_unique
    ON spaces (org_id) WHERE parent_id IS NULL;
CREATE UNIQUE INDEX IF NOT EXISTS idx_spaces_sibling_slug
    ON spaces (org_id, COALESCE(parent_id, ''), slug);
CREATE INDEX IF NOT EXISTS idx_spaces_org_parent
    ON spaces (org_id, parent_id, created_at);

CREATE TABLE IF NOT EXISTS workspace_members (
    org_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    email TEXT NOT NULL DEFAULT '',
    name TEXT,
    role TEXT NOT NULL DEFAULT 'member'
        CHECK (role IN ('owner', 'admin', 'member', 'viewer')),
    space_ids JSONB NOT NULL DEFAULT '[]'::jsonb,
    joined_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (org_id, user_id)
);

CREATE TABLE IF NOT EXISTS workspace_invitations (
    id TEXT PRIMARY KEY,
    org_id TEXT NOT NULL,
    email TEXT NOT NULL,
    role TEXT NOT NULL CHECK (role IN ('owner', 'admin', 'member', 'viewer')),
    space_id TEXT REFERENCES spaces(id),
    invited_by TEXT,
    invited_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    expires_at TIMESTAMPTZ NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_workspace_invitations_org_email
    ON workspace_invitations (org_id, LOWER(email));

CREATE TABLE IF NOT EXISTS onboarding_setup (
    org_id TEXT PRIMARY KEY,
    page INTEGER NOT NULL DEFAULT 1 CHECK (page BETWEEN 1 AND 7),
    areas JSONB NOT NULL DEFAULT '[]'::jsonb,
    something_else TEXT NOT NULL DEFAULT '',
    company_name TEXT NOT NULL DEFAULT '',
    company_description TEXT NOT NULL DEFAULT '',
    structure TEXT,
    staged_invitations JSONB NOT NULL DEFAULT '[]'::jsonb,
    finished BOOLEAN NOT NULL DEFAULT FALSE,
    getting_started_dismissed BOOLEAN NOT NULL DEFAULT FALSE,
    ai_tool TEXT,
    ai_tool_status TEXT NOT NULL DEFAULT 'none'
        CHECK (ai_tool_status IN ('none', 'waiting', 'connected')),
    ai_tool_connected_at TIMESTAMPTZ,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS space_grouping_dismissals (
    org_id TEXT NOT NULL,
    space_id TEXT NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
    dismissed_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (org_id, space_id)
);

-- Placement sidecar for ObjectStore (__schema) tables stored in tenant-owned
-- external Postgres. Engine-owned (not granted to api_role).
CREATE TABLE IF NOT EXISTS object_schema_placements (
    tenant_id TEXT NOT NULL,
    schema_id TEXT NOT NULL,
    space_id TEXT,
    tags JSONB NOT NULL DEFAULT '[]'::jsonb,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, schema_id)
);

ALTER TABLE workflows
    ADD COLUMN IF NOT EXISTS space_id TEXT,
    ADD COLUMN IF NOT EXISTS tags JSONB NOT NULL DEFAULT '[]'::jsonb;
CREATE INDEX IF NOT EXISTS idx_workflows_space_id
    ON workflows (tenant_id, space_id) WHERE deleted_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_workflows_tags_gin
    ON workflows USING GIN (tags);

ALTER TABLE connection_data_entity
    ADD COLUMN IF NOT EXISTS space_id TEXT,
    ADD COLUMN IF NOT EXISTS tags JSONB NOT NULL DEFAULT '[]'::jsonb;
CREATE INDEX IF NOT EXISTS idx_connection_data_entity_space_id
    ON connection_data_entity (tenant_id, space_id);

ALTER TABLE object_schema
    ADD COLUMN IF NOT EXISTS space_id TEXT,
    ADD COLUMN IF NOT EXISTS tags JSONB NOT NULL DEFAULT '[]'::jsonb;

ALTER TABLE invocation_trigger
    ALTER COLUMN workflow_id DROP NOT NULL,
    ADD COLUMN IF NOT EXISTS space_id TEXT,
    ADD COLUMN IF NOT EXISTS tags JSONB NOT NULL DEFAULT '[]'::jsonb,
    ADD COLUMN IF NOT EXISTS name TEXT,
    ADD COLUMN IF NOT EXISTS app TEXT,
    ADD COLUMN IF NOT EXISTS start_source TEXT,
    ADD COLUMN IF NOT EXISTS sample_status TEXT,
    ADD COLUMN IF NOT EXISTS sample_payload JSONB,
    ADD COLUMN IF NOT EXISTS received_via TEXT;

-- Fail-closed row-level security on every new tenant table.
DO $$
DECLARE
    entry TEXT[];
BEGIN
    FOREACH entry SLICE 1 IN ARRAY ARRAY[
        ARRAY['workspaces', 'org_id'],
        ARRAY['dimensions', 'org_id'],
        ARRAY['spaces', 'org_id'],
        ARRAY['workspace_members', 'org_id'],
        ARRAY['workspace_invitations', 'org_id'],
        ARRAY['onboarding_setup', 'org_id'],
        ARRAY['space_grouping_dismissals', 'org_id'],
        ARRAY['object_schema_placements', 'tenant_id']
    ]
    LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', entry[1]);
        EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', entry[1]);
        EXECUTE format(
            'CREATE POLICY runtara_tenant ON %I '
            'USING (%I = current_setting(''runtara.tenant_id'', true) OR (SELECT runtara_all_tenants())) '
            'WITH CHECK (%I = current_setting(''runtara.tenant_id'', true) OR (SELECT runtara_all_tenants()))',
            entry[1], entry[2], entry[2]
        );
    END LOOP;
END
$$;

//! Repository for workspaces, dimensions, spaces, members, invitations,
//! onboarding setup, and table grouping dismissals.
//!
//! All queries use runtime `sqlx::query*` so `SQLX_OFFLINE=true` builds cleanly.

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::api::dto::onboarding::{AiTool, AiToolStatus, HelpArea, SetupInvite, Structure};
use crate::api::dto::people::MemberRole;

/// Rows whose home or tags name the space `$2`.
pub(crate) const NAMES_SPACE: &str = "(space_id = $2 OR COALESCE(tags, '[]'::jsonb) ? $2)";

/// Moves a row out of the space `$2`: a home of `$2` becomes `$3`, and a tag
/// of `$2` becomes `$4` in its place, or is dropped when `$4` is null or the
/// row has that tag already. The `SET` list of an `UPDATE`, shared by the
/// API's tables and the engine's.
pub(crate) const VACATE_SPACE_SET: &str = "\
    space_id = CASE WHEN space_id = $2 THEN $3 ELSE space_id END, \
    tags = CASE \
        WHEN NOT (COALESCE(tags, '[]'::jsonb) ? $2) THEN tags \
        WHEN $4::text IS NULL OR tags ? $4::text THEN tags - $2 \
        ELSE (SELECT jsonb_agg( \
                CASE WHEN e = $2 THEN to_jsonb($4::text) ELSE to_jsonb(e) END \
                ORDER BY n) \
              FROM jsonb_array_elements_text(tags) WITH ORDINALITY AS a(e, n)) \
    END";

/// What the API's own records hold of a space.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SpaceHoldings {
    pub workflows: i64,
    pub invitations: i64,
    pub members: i64,
}

type DimensionTuple = (
    String,
    String,
    String,
    String,
    String,
    String,
    i32,
    DateTime<Utc>,
);
type SpaceTuple = (
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    DateTime<Utc>,
);
type MemberTuple = (
    String,
    String,
    String,
    Option<String>,
    String,
    Value,
    DateTime<Utc>,
    DateTime<Utc>,
);
type InvitationTuple = (
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    DateTime<Utc>,
    DateTime<Utc>,
);
type OnboardingSetupTuple = (
    String,
    i32,
    Value,
    String,
    String,
    String,
    Option<String>,
    Value,
    bool,
    bool,
    Option<String>,
    String,
    Option<DateTime<Utc>>,
    DateTime<Utc>,
);
type WorkflowRecordTuple = (
    String,
    String,
    Option<String>,
    Value,
    Option<String>,
    DateTime<Utc>,
    DateTime<Utc>,
    Option<Value>,
    Option<String>,
    i32,
);
type WorkflowTriggerTuple = (
    String,
    String,
    String,
    bool,
    Option<Value>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

#[derive(Debug, Clone)]
pub struct WorkspaceRow {
    pub org_id: String,
    pub name: String,
    pub description: String,
    pub top_space_id: String,
    pub time_zone: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct DimensionRow {
    pub id: String,
    pub org_id: String,
    pub key: String,
    pub name: String,
    pub noun: String,
    pub none_label: String,
    pub position: i32,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct SpaceRowRecord {
    pub id: String,
    pub org_id: String,
    pub name: String,
    pub slug: String,
    pub parent_id: Option<String>,
    pub dimension_id: Option<String>,
    pub icon: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct MemberRow {
    pub org_id: String,
    pub user_id: String,
    pub email: String,
    pub name: Option<String>,
    pub role: MemberRole,
    pub space_ids: Vec<String>,
    pub joined_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct InvitationRow {
    pub id: String,
    pub org_id: String,
    pub email: String,
    pub role: MemberRole,
    pub space_id: Option<String>,
    pub invited_by: Option<String>,
    pub invited_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct OnboardingSetupRow {
    pub org_id: String,
    pub page: i32,
    pub areas: Vec<HelpArea>,
    pub something_else: String,
    pub company_name: String,
    pub company_description: String,
    pub structure: Option<Structure>,
    pub staged_invitations: Vec<SetupInvite>,
    pub finished: bool,
    pub getting_started_dismissed: bool,
    pub ai_tool: Option<AiTool>,
    pub ai_tool_status: AiToolStatus,
    pub ai_tool_connected_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct WorkflowRecord {
    pub workflow_id: String,
    pub name: String,
    pub space_id: Option<String>,
    pub tags: Vec<String>,
    pub created_by: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub definition: Option<Value>,
    pub lisp_source: Option<String>,
    pub version: i32,
}

#[derive(Debug, Clone)]
pub struct WorkflowTriggerRecord {
    pub id: String,
    pub workflow_id: String,
    pub trigger_type: String,
    pub active: bool,
    pub configuration: Option<Value>,
    pub name: Option<String>,
    pub app: Option<String>,
    pub start_source: Option<String>,
    pub sample_status: Option<String>,
}

#[derive(Clone)]
pub struct SpaceRepository {
    pool: PgPool,
}

impl SpaceRepository {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Concurrency-safe auto-provisioning of the tenant's workspace, root top space,
    /// and onboarding setup row. Safe under simultaneous `Promise.all` on first load.
    pub async fn ensure_workspace_and_top_space(
        &self,
        org_id: &str,
    ) -> Result<WorkspaceRow, sqlx::Error> {
        let default_name = default_workspace_name(org_id);
        let candidate_top_id = format!("sp_{}", Uuid::new_v4().simple());

        sqlx::query(
            "INSERT INTO spaces (id, org_id, name, slug, parent_id, dimension_id, icon) \
             VALUES ($1, $2, $3, '', NULL, NULL, NULL) \
             ON CONFLICT DO NOTHING",
        )
        .bind(&candidate_top_id)
        .bind(org_id)
        .bind(&default_name)
        .execute(&self.pool)
        .await?;

        let top_space_id: String =
            sqlx::query_scalar("SELECT id FROM spaces WHERE org_id = $1 AND parent_id IS NULL")
                .bind(org_id)
                .fetch_one(&self.pool)
                .await?;

        sqlx::query(
            "INSERT INTO workspaces (org_id, name, description, top_space_id, time_zone) \
             VALUES ($1, $2, '', $3, 'UTC') \
             ON CONFLICT (org_id) DO NOTHING",
        )
        .bind(org_id)
        .bind(&default_name)
        .bind(&top_space_id)
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "INSERT INTO onboarding_setup (org_id) VALUES ($1) ON CONFLICT (org_id) DO NOTHING",
        )
        .bind(org_id)
        .execute(&self.pool)
        .await?;

        self.get_workspace(org_id).await
    }

    pub async fn get_workspace(&self, org_id: &str) -> Result<WorkspaceRow, sqlx::Error> {
        let row: (
            String,
            String,
            String,
            String,
            String,
            DateTime<Utc>,
            DateTime<Utc>,
        ) = sqlx::query_as(
            "SELECT org_id, name, description, top_space_id, time_zone, created_at, updated_at \
             FROM workspaces WHERE org_id = $1",
        )
        .bind(org_id)
        .fetch_one(&self.pool)
        .await?;

        Ok(WorkspaceRow {
            org_id: row.0,
            name: row.1,
            description: row.2,
            top_space_id: row.3,
            time_zone: row.4,
            created_at: row.5,
            updated_at: row.6,
        })
    }

    pub async fn update_workspace(
        &self,
        org_id: &str,
        name: Option<&str>,
        description: Option<&str>,
        time_zone: Option<&str>,
    ) -> Result<WorkspaceRow, sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        let current: (String, String, String, String) = sqlx::query_as(
            "SELECT name, description, top_space_id, time_zone \
             FROM workspaces WHERE org_id = $1 FOR UPDATE",
        )
        .bind(org_id)
        .fetch_one(&mut *tx)
        .await?;

        let next_name = name.unwrap_or(&current.0).to_string();
        let next_description = description.unwrap_or(&current.1).to_string();
        let next_time_zone = time_zone.unwrap_or(&current.3).to_string();

        sqlx::query(
            "UPDATE workspaces \
             SET name = $2, description = $3, time_zone = $4, updated_at = NOW() \
             WHERE org_id = $1",
        )
        .bind(org_id)
        .bind(&next_name)
        .bind(&next_description)
        .bind(&next_time_zone)
        .execute(&mut *tx)
        .await?;

        if name.is_some() {
            sqlx::query("UPDATE spaces SET name = $2 WHERE org_id = $1 AND id = $3")
                .bind(org_id)
                .bind(&next_name)
                .bind(&current.2)
                .execute(&mut *tx)
                .await?;
        }

        if name.is_some() || description.is_some() {
            sqlx::query(
                "UPDATE onboarding_setup \
                 SET company_name = CASE WHEN $2 THEN $4 ELSE company_name END, \
                     company_description = CASE WHEN $3 THEN $5 ELSE company_description END, \
                     updated_at = NOW() \
                 WHERE org_id = $1",
            )
            .bind(org_id)
            .bind(name.is_some())
            .bind(description.is_some())
            .bind(&next_name)
            .bind(&next_description)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        self.get_workspace(org_id).await
    }

    pub async fn list_dimensions(&self, org_id: &str) -> Result<Vec<DimensionRow>, sqlx::Error> {
        let rows: Vec<DimensionTuple> = sqlx::query_as(
            "SELECT id, org_id, key, name, noun, none_label, position, created_at \
             FROM dimensions WHERE org_id = $1 ORDER BY position ASC, created_at ASC",
        )
        .bind(org_id)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|r| DimensionRow {
                id: r.0,
                org_id: r.1,
                key: r.2,
                name: r.3,
                noun: r.4,
                none_label: r.5,
                position: r.6,
                created_at: r.7,
            })
            .collect())
    }

    pub async fn insert_dimension_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        dim: &DimensionRow,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO dimensions (id, org_id, key, name, noun, none_label, position, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(&dim.id)
        .bind(&dim.org_id)
        .bind(&dim.key)
        .bind(&dim.name)
        .bind(&dim.noun)
        .bind(&dim.none_label)
        .bind(dim.position)
        .bind(dim.created_at)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    pub async fn list_spaces(&self, org_id: &str) -> Result<Vec<SpaceRowRecord>, sqlx::Error> {
        let rows: Vec<SpaceTuple> = sqlx::query_as(LIST_SPACES)
            .bind(org_id)
            .fetch_all(&self.pool)
            .await?;
        Ok(space_records(rows))
    }

    /// The spaces, read in `tx`.
    pub async fn list_spaces_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        org_id: &str,
    ) -> Result<Vec<SpaceRowRecord>, sqlx::Error> {
        let rows: Vec<SpaceTuple> = sqlx::query_as(LIST_SPACES)
            .bind(org_id)
            .fetch_all(&mut **tx)
            .await?;
        Ok(space_records(rows))
    }

    /// Holds the tenant's space tree for the rest of `tx`, so that two moves,
    /// or a move and a removal, are checked and applied one after the other:
    /// two crossing moves cannot make a cycle.
    pub async fn lock_spaces_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        org_id: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtextextended('runtara.spaces' || chr(31) || $1, 0))",
        )
        .bind(org_id)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }
}

const LIST_SPACES: &str = "SELECT id, org_id, name, slug, parent_id, dimension_id, icon, created_at \
     FROM spaces WHERE org_id = $1 ORDER BY created_at ASC, id ASC";

fn space_records(rows: Vec<SpaceTuple>) -> Vec<SpaceRowRecord> {
    rows.into_iter()
        .map(|r| SpaceRowRecord {
            id: r.0,
            org_id: r.1,
            name: r.2,
            slug: r.3,
            parent_id: r.4,
            dimension_id: r.5,
            icon: r.6,
            created_at: r.7,
        })
        .collect()
}

impl SpaceRepository {
    pub async fn space_exists(&self, org_id: &str, space_id: &str) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM spaces WHERE org_id = $1 AND id = $2)")
            .bind(org_id)
            .bind(space_id)
            .fetch_one(&self.pool)
            .await
    }

    pub async fn insert_space_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        space: &SpaceRowRecord,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO spaces (id, org_id, name, slug, parent_id, dimension_id, icon, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(&space.id)
        .bind(&space.org_id)
        .bind(&space.name)
        .bind(&space.slug)
        .bind(&space.parent_id)
        .bind(&space.dimension_id)
        .bind(&space.icon)
        .bind(space.created_at)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// Writes a space's name, slug, parent and icon, in `tx`.
    #[allow(clippy::too_many_arguments)]
    pub async fn update_space_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        org_id: &str,
        space_id: &str,
        name: &str,
        slug: &str,
        parent_id: Option<&str>,
        icon: Option<&str>,
    ) -> Result<bool, sqlx::Error> {
        let res = sqlx::query(
            "UPDATE spaces SET name = $3, slug = $4, parent_id = $5, icon = $6 \
             WHERE org_id = $1 AND id = $2",
        )
        .bind(org_id)
        .bind(space_id)
        .bind(name)
        .bind(slug)
        .bind(parent_id)
        .bind(icon)
        .execute(&mut **tx)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Counts what the API's own records hold of a space: workflows placed in
    /// it or tagged with it, invitations to it, and members whose teams name it.
    pub async fn space_holdings(
        &self,
        org_id: &str,
        space_id: &str,
    ) -> Result<SpaceHoldings, sqlx::Error> {
        let (workflows, invitations, members): (i64, i64, i64) = sqlx::query_as(&format!(
            "SELECT \
                (SELECT count(*) FROM workflows \
                  WHERE tenant_id = $1 AND deleted_at IS NULL AND {NAMES_SPACE}), \
                (SELECT count(*) FROM workspace_invitations \
                  WHERE org_id = $1 AND space_id = $2), \
                (SELECT count(*) FROM workspace_members \
                  WHERE org_id = $1 AND space_ids ? $2)"
        ))
        .bind(org_id)
        .bind(space_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(SpaceHoldings {
            workflows,
            invitations,
            members,
        })
    }

    /// Removes a space from the API's own records, in one transaction:
    /// workflows move out of it as `VACATE_SPACE_SET` says, invitations to it
    /// go to `home_to`, members' teams lose it, and the space row goes. A child
    /// space added meanwhile makes the delete fail on its foreign key, and none
    /// of these rows change; what the engine moved before this stays moved, and
    /// removing the space again, once it is empty, finishes the removal.
    ///
    /// Answers the workflows that moved, as they were placed before, or `None`
    /// when the space was already gone.
    pub async fn remove_space(
        &self,
        org_id: &str,
        space_id: &str,
        home_to: &str,
        tag_to: Option<&str>,
    ) -> Result<Option<Vec<(String, Option<String>, Vec<String>)>>, sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        self.lock_spaces_tx(&mut tx, org_id).await?;
        let moved: Vec<(String, Option<String>, Value)> = sqlx::query_as(&format!(
            "SELECT workflow_id, space_id, COALESCE(tags, '[]'::jsonb) FROM workflows \
             WHERE tenant_id = $1 AND deleted_at IS NULL AND {NAMES_SPACE} \
             ORDER BY workflow_id FOR UPDATE"
        ))
        .bind(org_id)
        .bind(space_id)
        .fetch_all(&mut *tx)
        .await?;
        sqlx::query(&format!(
            "UPDATE workflows SET {VACATE_SPACE_SET} WHERE tenant_id = $1 AND {NAMES_SPACE}"
        ))
        .bind(org_id)
        .bind(space_id)
        .bind(home_to)
        .bind(tag_to)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE workspace_invitations SET space_id = $3 WHERE org_id = $1 AND space_id = $2",
        )
        .bind(org_id)
        .bind(space_id)
        .bind(home_to)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE workspace_members SET space_ids = space_ids - $2, updated_at = NOW() \
             WHERE org_id = $1 AND space_ids ? $2",
        )
        .bind(org_id)
        .bind(space_id)
        .execute(&mut *tx)
        .await?;
        let removed = sqlx::query("DELETE FROM spaces WHERE org_id = $1 AND id = $2")
            .bind(org_id)
            .bind(space_id)
            .execute(&mut *tx)
            .await?
            .rows_affected()
            > 0;
        if !removed {
            tx.rollback().await?;
            return Ok(None);
        }
        tx.commit().await?;
        Ok(Some(
            moved
                .into_iter()
                .map(|(id, space_id, tags)| {
                    (
                        id,
                        space_id,
                        serde_json::from_value(tags).unwrap_or_default(),
                    )
                })
                .collect(),
        ))
    }

    pub async fn delete_spaces_by_ids(
        &self,
        org_id: &str,
        ids: &[String],
    ) -> Result<(), sqlx::Error> {
        if ids.is_empty() {
            return Ok(());
        }
        sqlx::query("DELETE FROM spaces WHERE org_id = $1 AND id = ANY($2)")
            .bind(org_id)
            .bind(ids)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn delete_dimension_by_id(&self, org_id: &str, id: &str) -> Result<(), sqlx::Error> {
        sqlx::query("DELETE FROM dimensions WHERE org_id = $1 AND id = $2")
            .bind(org_id)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn upsert_member(
        &self,
        org_id: &str,
        user_id: &str,
        email: &str,
        name: Option<&str>,
        role: MemberRole,
    ) -> Result<MemberRow, sqlx::Error> {
        let row: MemberTuple = sqlx::query_as(
            "INSERT INTO workspace_members (org_id, user_id, email, name, role) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (org_id, user_id) DO UPDATE SET \
                 email = CASE WHEN EXCLUDED.email <> '' THEN EXCLUDED.email ELSE workspace_members.email END, \
                 name = COALESCE(EXCLUDED.name, workspace_members.name), \
                 role = EXCLUDED.role, \
                 updated_at = NOW() \
             RETURNING org_id, user_id, email, name, role, space_ids, joined_at, updated_at",
        )
        .bind(org_id)
        .bind(user_id)
        .bind(email)
        .bind(name)
        .bind(role.as_str())
        .fetch_one(&self.pool)
        .await?;

        Ok(MemberRow {
            org_id: row.0,
            user_id: row.1,
            email: row.2,
            name: row.3,
            role: MemberRole::parse(&row.4).unwrap_or(MemberRole::Member),
            space_ids: serde_json::from_value(row.5).unwrap_or_default(),
            joined_at: row.6,
            updated_at: row.7,
        })
    }

    pub async fn list_members(&self, org_id: &str) -> Result<Vec<MemberRow>, sqlx::Error> {
        let rows: Vec<MemberTuple> = sqlx::query_as(
            "SELECT org_id, user_id, email, name, role, space_ids, joined_at, updated_at \
             FROM workspace_members WHERE org_id = $1 ORDER BY joined_at ASC, user_id ASC",
        )
        .bind(org_id)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|r| MemberRow {
                org_id: r.0,
                user_id: r.1,
                email: r.2,
                name: r.3,
                role: MemberRole::parse(&r.4).unwrap_or(MemberRole::Member),
                space_ids: serde_json::from_value(r.5).unwrap_or_default(),
                joined_at: r.6,
                updated_at: r.7,
            })
            .collect())
    }

    pub async fn count_members(&self, org_id: &str) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar("SELECT COUNT(*) FROM workspace_members WHERE org_id = $1")
            .bind(org_id)
            .fetch_one(&self.pool)
            .await
    }

    pub async fn list_invitations(&self, org_id: &str) -> Result<Vec<InvitationRow>, sqlx::Error> {
        let rows: Vec<InvitationTuple> = sqlx::query_as(
            "SELECT id, org_id, email, role, space_id, invited_by, invited_at, expires_at \
             FROM workspace_invitations WHERE org_id = $1 ORDER BY invited_at DESC, id ASC",
        )
        .bind(org_id)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|r| InvitationRow {
                id: r.0,
                org_id: r.1,
                email: r.2,
                role: MemberRole::parse(&r.3).unwrap_or(MemberRole::Member),
                space_id: r.4,
                invited_by: r.5,
                invited_at: r.6,
                expires_at: r.7,
            })
            .collect())
    }

    pub async fn insert_invitation(&self, inv: &InvitationRow) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO workspace_invitations \
                 (id, org_id, email, role, space_id, invited_by, invited_at, expires_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(&inv.id)
        .bind(&inv.org_id)
        .bind(&inv.email)
        .bind(inv.role.as_str())
        .bind(&inv.space_id)
        .bind(&inv.invited_by)
        .bind(inv.invited_at)
        .bind(inv.expires_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn delete_invitation(&self, org_id: &str, id: &str) -> Result<bool, sqlx::Error> {
        let res = sqlx::query("DELETE FROM workspace_invitations WHERE org_id = $1 AND id = $2")
            .bind(org_id)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn get_onboarding_setup(
        &self,
        org_id: &str,
    ) -> Result<OnboardingSetupRow, sqlx::Error> {
        let row: OnboardingSetupTuple = sqlx::query_as(
            "SELECT org_id, page, areas, something_else, company_name, company_description, \
                    structure, staged_invitations, finished, getting_started_dismissed, \
                    ai_tool, ai_tool_status, ai_tool_connected_at, updated_at \
             FROM onboarding_setup WHERE org_id = $1",
        )
        .bind(org_id)
        .fetch_one(&self.pool)
        .await?;

        Ok(OnboardingSetupRow {
            org_id: row.0,
            page: row.1,
            areas: serde_json::from_value(row.2).unwrap_or_default(),
            something_else: row.3,
            company_name: row.4,
            company_description: row.5,
            structure: row.6.as_deref().and_then(Structure::parse),
            staged_invitations: serde_json::from_value(row.7).unwrap_or_default(),
            finished: row.8,
            getting_started_dismissed: row.9,
            ai_tool: row.10.as_deref().and_then(AiTool::parse),
            ai_tool_status: AiToolStatus::parse(&row.11).unwrap_or(AiToolStatus::None),
            ai_tool_connected_at: row.12,
            updated_at: row.13,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn save_onboarding_setup(
        &self,
        org_id: &str,
        page: i32,
        areas: &[HelpArea],
        something_else: &str,
        company_name: &str,
        company_description: &str,
        structure: Option<Structure>,
        staged_invitations: &[SetupInvite],
        finished: bool,
        getting_started_dismissed: bool,
        ai_tool: Option<AiTool>,
        ai_tool_status: AiToolStatus,
        ai_tool_connected_at: Option<DateTime<Utc>>,
    ) -> Result<OnboardingSetupRow, sqlx::Error> {
        let areas_val = serde_json::to_value(areas).unwrap_or_else(|_| Value::Array(vec![]));
        let invites_val =
            serde_json::to_value(staged_invitations).unwrap_or_else(|_| Value::Array(vec![]));
        sqlx::query(
            "UPDATE onboarding_setup \
             SET page = $2, areas = $3, something_else = $4, company_name = $5, \
                 company_description = $6, structure = $7, staged_invitations = $8, \
                 finished = $9, getting_started_dismissed = $10, ai_tool = $11, \
                 ai_tool_status = $12, ai_tool_connected_at = $13, updated_at = NOW() \
             WHERE org_id = $1",
        )
        .bind(org_id)
        .bind(page)
        .bind(areas_val)
        .bind(something_else)
        .bind(company_name)
        .bind(company_description)
        .bind(structure.map(|s| s.as_str()))
        .bind(invites_val)
        .bind(finished)
        .bind(getting_started_dismissed)
        .bind(ai_tool.map(|t| t.as_str()))
        .bind(ai_tool_status.as_str())
        .bind(ai_tool_connected_at)
        .execute(&self.pool)
        .await?;

        self.get_onboarding_setup(org_id).await
    }

    pub async fn dismiss_getting_started(
        &self,
        org_id: &str,
    ) -> Result<OnboardingSetupRow, sqlx::Error> {
        sqlx::query(
            "UPDATE onboarding_setup \
             SET getting_started_dismissed = TRUE, updated_at = NOW() \
             WHERE org_id = $1",
        )
        .bind(org_id)
        .execute(&self.pool)
        .await?;
        self.get_onboarding_setup(org_id).await
    }

    pub async fn set_ai_tool(
        &self,
        org_id: &str,
        tool: AiTool,
    ) -> Result<OnboardingSetupRow, sqlx::Error> {
        sqlx::query(
            "UPDATE onboarding_setup \
             SET ai_tool_status = CASE \
                     WHEN ai_tool = $2 AND ai_tool_status = 'connected' THEN 'connected' \
                     ELSE 'waiting' \
                 END, \
                 ai_tool_connected_at = CASE \
                     WHEN ai_tool = $2 AND ai_tool_status = 'connected' THEN ai_tool_connected_at \
                     ELSE NULL \
                 END, \
                 ai_tool = $2, \
                 updated_at = NOW() \
             WHERE org_id = $1",
        )
        .bind(org_id)
        .bind(tool.as_str())
        .execute(&self.pool)
        .await?;
        self.get_onboarding_setup(org_id).await
    }

    /// Transitions onboarding AI tool status to `"connected"` when an authenticated
    /// `/mcp` request arrives for the tenant. Returns `(newly_connected, updated_row)`.
    pub async fn mark_ai_tool_connected(
        &self,
        org_id: &str,
    ) -> Result<(bool, OnboardingSetupRow), sqlx::Error> {
        self.ensure_workspace_and_top_space(org_id).await?;
        let current = self.get_onboarding_setup(org_id).await?;
        if current.ai_tool_status == AiToolStatus::Connected {
            return Ok((false, current));
        }
        let tool = current.ai_tool.unwrap_or(AiTool::Other);
        sqlx::query(
            "UPDATE onboarding_setup \
             SET ai_tool = $2, ai_tool_status = 'connected', \
                 ai_tool_connected_at = NOW(), updated_at = NOW() \
             WHERE org_id = $1",
        )
        .bind(org_id)
        .bind(tool.as_str())
        .execute(&self.pool)
        .await?;
        let updated = self.get_onboarding_setup(org_id).await?;
        Ok((true, updated))
    }

    pub async fn set_setup_structure_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        org_id: &str,
        structure: Structure,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE onboarding_setup SET structure = $2, updated_at = NOW() WHERE org_id = $1",
        )
        .bind(org_id)
        .bind(structure.as_str())
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    pub async fn is_grouping_dismissed(
        &self,
        org_id: &str,
        space_id: &str,
    ) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM space_grouping_dismissals WHERE org_id = $1 AND space_id = $2)",
        )
        .bind(org_id)
        .bind(space_id)
        .fetch_one(&self.pool)
        .await
    }

    pub async fn dismiss_grouping(&self, org_id: &str, space_id: &str) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO space_grouping_dismissals (org_id, space_id) \
             VALUES ($1, $2) ON CONFLICT (org_id, space_id) DO NOTHING",
        )
        .bind(org_id)
        .bind(space_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn list_workflow_records(
        &self,
        tenant_id: &str,
    ) -> Result<Vec<WorkflowRecord>, sqlx::Error> {
        let rows: Vec<WorkflowRecordTuple> = sqlx::query_as(
            "SELECT w.workflow_id, \
                    COALESCE(NULLIF(wd.definition->>'name', ''), w.workflow_id) AS name, \
                    w.space_id, \
                    COALESCE(w.tags, '[]'::jsonb) AS tags, \
                    w.created_by, \
                    w.created_at, \
                    w.updated_at, \
                    wd.definition, \
                    wd.lisp_source, \
                    COALESCE(w.current_version, w.latest_version, 0) AS version \
             FROM workflows w \
             LEFT JOIN workflow_definitions wd \
               ON wd.tenant_id = w.tenant_id \
              AND wd.workflow_id = w.workflow_id \
              AND wd.version = COALESCE(w.current_version, w.latest_version) \
              AND wd.deleted_at IS NULL \
             WHERE w.tenant_id = $1 AND w.deleted_at IS NULL \
             ORDER BY w.created_at ASC, w.workflow_id ASC",
        )
        .bind(tenant_id)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|r| WorkflowRecord {
                workflow_id: r.0,
                name: r.1,
                space_id: r.2,
                tags: serde_json::from_value(r.3).unwrap_or_default(),
                created_by: r.4,
                created_at: r.5,
                updated_at: r.6,
                definition: r.7,
                lisp_source: r.8,
                version: r.9,
            })
            .collect())
    }

    pub async fn upsert_object_schema_placement(
        &self,
        tenant_id: &str,
        schema_id: &str,
        space_id: Option<&str>,
        tags: &[String],
    ) -> Result<(), sqlx::Error> {
        let tags_json = serde_json::to_value(tags).unwrap_or_else(|_| serde_json::json!([]));
        sqlx::query(
            "INSERT INTO object_schema_placements (tenant_id, schema_id, space_id, tags, updated_at) \
             VALUES ($1, $2, $3, $4, NOW()) \
             ON CONFLICT (tenant_id, schema_id) DO UPDATE \
             SET space_id = EXCLUDED.space_id, tags = EXCLUDED.tags, updated_at = NOW()",
        )
        .bind(tenant_id)
        .bind(schema_id)
        .bind(space_id)
        .bind(tags_json)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn delete_object_schema_placement(
        &self,
        tenant_id: &str,
        schema_id: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query("DELETE FROM object_schema_placements WHERE tenant_id = $1 AND schema_id = $2")
            .bind(tenant_id)
            .bind(schema_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn list_workflow_triggers(
        &self,
        tenant_id: &str,
    ) -> Result<Vec<WorkflowTriggerRecord>, sqlx::Error> {
        let rows: Vec<WorkflowTriggerTuple> = sqlx::query_as(
            "SELECT id, workflow_id, trigger_type, active, configuration, \
                    name, app, start_source, sample_status \
             FROM invocation_trigger \
             WHERE tenant_id = $1 AND workflow_id IS NOT NULL \
             ORDER BY created_at ASC, id ASC",
        )
        .bind(tenant_id)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|r| WorkflowTriggerRecord {
                id: r.0,
                workflow_id: r.1,
                trigger_type: r.2,
                active: r.3,
                configuration: r.4,
                name: r.5,
                app: r.6,
                start_source: r.7,
                sample_status: r.8,
            })
            .collect())
    }
}

pub fn default_workspace_name(org_id: &str) -> String {
    let trimmed = org_id.trim();
    if trimmed.is_empty() || trimmed == "default" || trimmed == "local" {
        "Workspace".to_string()
    } else {
        trimmed.to_string()
    }
}

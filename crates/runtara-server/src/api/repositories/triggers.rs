/// Triggers repository - handles all database operations for invocation triggers
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use dashmap::DashMap;
use sqlx::PgPool;

use crate::api::dto::triggers::*;

/// TTL for the in-process webhook trigger lookup cache (SYN-993).
const TRIGGER_CACHE_TTL: Duration = Duration::from_secs(5);
/// Soft upper bound on cached triggers before expired entries are pruned.
const TRIGGER_CACHE_MAX_ENTRIES: usize = 4096;

fn trigger_cache() -> &'static DashMap<String, (Instant, InvocationTrigger)> {
    static CACHE: OnceLock<DashMap<String, (Instant, InvocationTrigger)>> = OnceLock::new();
    CACHE.get_or_init(DashMap::new)
}

const TRIGGER_SELECT: &str = "id, tenant_id, workflow_id, created_by, trigger_type, active, configuration, \
    created_at, last_run, updated_at, remote_tenant_id, single_instance, \
    space_id, COALESCE(tags, '[]'::jsonb) AS tags, name, app, start_source, \
    sample_status, sample_payload, received_via, suggestion_id";

/// Repository for invocation trigger data access
pub struct TriggerRepository {
    pool: PgPool,
}

impl TriggerRepository {
    /// Create a new TriggerRepository
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Remove a single trigger from the in-process webhook lookup cache.
    pub fn invalidate_cached(id: &str) {
        trigger_cache().remove(id);
    }

    /// Clear the entire in-process webhook lookup cache.
    pub fn clear_cached() {
        trigger_cache().clear();
    }

    fn get_cached_entry(
        cache: &DashMap<String, (Instant, InvocationTrigger)>,
        id: &str,
        now: Instant,
        ttl: Duration,
    ) -> Option<InvocationTrigger> {
        if let Some(entry) = cache.get(id) {
            if now.saturating_duration_since(entry.0) < ttl {
                return Some(entry.1.clone());
            }
            drop(entry);
            cache.remove(id);
        }
        None
    }

    fn put_cached_entry(
        cache: &DashMap<String, (Instant, InvocationTrigger)>,
        trigger: &InvocationTrigger,
        now: Instant,
        ttl: Duration,
    ) {
        // Only cache active triggers attached to a workflow: pending triggers
        // (`workflow_id = None`) are recording samples and inactive triggers
        // should re-check promptly when re-enabled.
        if !trigger.active || trigger.workflow_id.is_none() {
            cache.remove(&trigger.id);
            return;
        }
        if cache.len() > TRIGGER_CACHE_MAX_ENTRIES {
            cache.retain(|_, (inserted_at, _)| now.saturating_duration_since(*inserted_at) < ttl);
        }
        cache.insert(trigger.id.clone(), (now, trigger.clone()));
    }

    /// Look up an invocation trigger by ID with a short-TTL in-process cache
    /// for high-RPS webhook intake.
    pub async fn get_by_id_cached(
        &self,
        id: &str,
    ) -> Result<Option<InvocationTrigger>, sqlx::Error> {
        let cache = trigger_cache();
        let now = Instant::now();
        if let Some(hit) = Self::get_cached_entry(cache, id, now, TRIGGER_CACHE_TTL) {
            return Ok(Some(hit));
        }

        let trigger = self.get_by_id(id, None).await?;
        if let Some(ref t) = trigger {
            Self::put_cached_entry(cache, t, Instant::now(), TRIGGER_CACHE_TTL);
        }
        Ok(trigger)
    }

    /// Gives every trigger that names no tenant to `tenant_id` (the primary
    /// tenant, which they ran as), returning how many. Runs on the system
    /// path: row-level security hides such rows from every tenant.
    pub async fn claim_untenanted(&self, tenant_id: &str) -> Result<u64, sqlx::Error> {
        let affected = sqlx::query(
            "UPDATE public.invocation_trigger SET tenant_id = $1 WHERE tenant_id IS NULL",
        )
        .bind(tenant_id)
        .execute(&self.pool)
        .await
        .map(|done| done.rows_affected())?;
        if affected > 0 {
            Self::clear_cached();
        }
        Ok(affected)
    }

    /// Create a new invocation trigger
    pub async fn create(
        &self,
        request: &CreateInvocationTriggerRequest,
        tenant_id: Option<&str>,
        created_by: Option<&str>,
    ) -> Result<InvocationTrigger, sqlx::Error> {
        let tags_json = serde_json::to_value(request.tags.as_deref().unwrap_or(&[]))
            .unwrap_or_else(|_| serde_json::json!([]));
        let query = format!(
            r#"
            INSERT INTO public.invocation_trigger
                (tenant_id, workflow_id, trigger_type, active, configuration, remote_tenant_id, single_instance, created_by, name, app, space_id, tags)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
            RETURNING {TRIGGER_SELECT}
            "#,
        );
        let trigger = sqlx::query_as::<_, InvocationTrigger>(&query)
            .bind(tenant_id)
            .bind(&request.workflow_id)
            .bind(&request.trigger_type)
            .bind(request.active)
            .bind(&request.configuration)
            .bind(&request.remote_tenant_id)
            .bind(request.single_instance)
            .bind(created_by)
            .bind(&request.name)
            .bind(&request.app)
            .bind(&request.space_id)
            .bind(tags_json)
            .fetch_one(&self.pool)
            .await?;

        Ok(trigger)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_pending(
        &self,
        tenant_id: &str,
        created_by: Option<&str>,
        trigger_type: &TriggerType,
        configuration: Option<&serde_json::Value>,
        space_id: &str,
        tags: &[String],
        name: Option<&str>,
        app: Option<&str>,
        start_source: &str,
        suggestion_id: Option<&str>,
    ) -> Result<InvocationTrigger, sqlx::Error> {
        let tags_json = serde_json::to_value(tags).unwrap_or_else(|_| serde_json::json!([]));
        let query = format!(
            r#"
            INSERT INTO public.invocation_trigger
                (tenant_id, workflow_id, trigger_type, active, configuration, remote_tenant_id, single_instance, created_by,
                 space_id, tags, name, app, start_source, sample_status, suggestion_id)
            VALUES ($1, NULL, $2, true, $3, NULL, false, $4, $5, $6, $7, $8, $9, 'listening', $10)
            RETURNING {TRIGGER_SELECT}
            "#,
        );
        sqlx::query_as::<_, InvocationTrigger>(&query)
            .bind(tenant_id)
            .bind(trigger_type)
            .bind(configuration)
            .bind(created_by)
            .bind(space_id)
            .bind(tags_json)
            .bind(name)
            .bind(app)
            .bind(start_source)
            .bind(suggestion_id)
            .fetch_one(&self.pool)
            .await
    }

    pub async fn record_sample(
        &self,
        id: &str,
        tenant_id: &str,
        payload: &serde_json::Value,
        received_via: &str,
    ) -> Result<Option<InvocationTrigger>, sqlx::Error> {
        let query = format!(
            r#"
            UPDATE public.invocation_trigger
            SET sample_status = 'received',
                sample_payload = $3,
                received_via = $4,
                updated_at = NOW()
            WHERE id = $1 AND tenant_id = $2
            RETURNING {TRIGGER_SELECT}
            "#,
        );
        let res = sqlx::query_as::<_, InvocationTrigger>(&query)
            .bind(id)
            .bind(tenant_id)
            .bind(payload)
            .bind(received_via)
            .fetch_optional(&self.pool)
            .await?;
        Self::invalidate_cached(id);
        Ok(res)
    }

    pub async fn attach_workflow(
        &self,
        id: &str,
        tenant_id: &str,
        workflow_id: &str,
        sample_run_id: &str,
        sample_run_at: &str,
        sample_payload: Option<&serde_json::Value>,
    ) -> Result<Option<InvocationTrigger>, sqlx::Error> {
        let patch = serde_json::json!({
            "sample_run_id": sample_run_id,
            "sample_run_at": sample_run_at,
            "sample_payload": sample_payload,
        });
        let query = format!(
            r#"
            UPDATE public.invocation_trigger
            SET workflow_id = $3,
                configuration = COALESCE(configuration, '{{}}'::jsonb) || $4,
                updated_at = NOW()
            WHERE id = $1 AND tenant_id = $2
            RETURNING {TRIGGER_SELECT}
            "#,
        );
        let res = sqlx::query_as::<_, InvocationTrigger>(&query)
            .bind(id)
            .bind(tenant_id)
            .bind(workflow_id)
            .bind(patch)
            .fetch_optional(&self.pool)
            .await?;
        Self::invalidate_cached(id);
        Ok(res)
    }

    /// The `created_by` (owner) of a trigger, for `Own`-scoped authorization. `None` when the
    /// trigger does not exist or predates ownership tracking (NULL `created_by`).
    pub async fn owner(&self, id: &str) -> Result<Option<String>, sqlx::Error> {
        let owner: Option<Option<String>> =
            sqlx::query_scalar("SELECT created_by FROM invocation_trigger WHERE id = $1")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(owner.flatten())
    }

    /// List all invocation triggers with optional tenant filtering
    pub async fn list(
        &self,
        tenant_id: Option<&str>,
    ) -> Result<Vec<InvocationTrigger>, sqlx::Error> {
        let triggers = if let Some(tid) = tenant_id {
            let query = format!(
                r#"
                SELECT {TRIGGER_SELECT}
                FROM public.invocation_trigger
                WHERE tenant_id = $1
                ORDER BY created_at DESC
                "#,
            );
            sqlx::query_as::<_, InvocationTrigger>(&query)
                .bind(tid)
                .fetch_all(&self.pool)
                .await?
        } else {
            let query = format!(
                r#"
                SELECT {TRIGGER_SELECT}
                FROM public.invocation_trigger
                ORDER BY created_at DESC
                "#,
            );
            sqlx::query_as::<_, InvocationTrigger>(&query)
                .fetch_all(&self.pool)
                .await?
        };

        Ok(triggers)
    }

    /// Get a single invocation trigger by ID with optional tenant filtering
    pub async fn get_by_id(
        &self,
        id: &str,
        tenant_id: Option<&str>,
    ) -> Result<Option<InvocationTrigger>, sqlx::Error> {
        let trigger = if let Some(tid) = tenant_id {
            let query = format!(
                r#"
                SELECT {TRIGGER_SELECT}
                FROM public.invocation_trigger
                WHERE id = $1 AND tenant_id = $2
                "#,
            );
            sqlx::query_as::<_, InvocationTrigger>(&query)
                .bind(id)
                .bind(tid)
                .fetch_optional(&self.pool)
                .await?
        } else {
            let query = format!(
                r#"
                SELECT {TRIGGER_SELECT}
                FROM public.invocation_trigger
                WHERE id = $1
                "#,
            );
            sqlx::query_as::<_, InvocationTrigger>(&query)
                .bind(id)
                .fetch_optional(&self.pool)
                .await?
        };

        Ok(trigger)
    }

    /// Update an invocation trigger by ID with optional tenant filtering.
    ///
    /// Preserves `webhook_secret` and `platform` keys managed by webhook registration.
    pub async fn update(
        &self,
        id: &str,
        request: &UpdateInvocationTriggerRequest,
        tenant_id: Option<&str>,
    ) -> Result<Option<InvocationTrigger>, sqlx::Error> {
        let tags_json = request
            .tags
            .as_ref()
            .map(|t| serde_json::to_value(t).unwrap_or_else(|_| serde_json::json!([])));
        let query = format!(
            r#"
            UPDATE public.invocation_trigger
            SET workflow_id = COALESCE($2, workflow_id),
                trigger_type = COALESCE($3, trigger_type),
                active = COALESCE($4, active),
                configuration = CASE
                    WHEN $5::jsonb IS NULL THEN configuration
                    WHEN jsonb_typeof($5) = 'object' AND jsonb_typeof(configuration) = 'object'
                        THEN $5
                            || CASE
                                WHEN configuration ? 'platform'
                                    AND configuration->'connection_id' IS NOT DISTINCT FROM $5->'connection_id'
                                    THEN jsonb_build_object('platform', configuration->'platform')
                                ELSE '{{}}'::jsonb
                            END
                            || CASE
                                WHEN configuration ? 'webhook_secret'
                                    THEN jsonb_build_object('webhook_secret', configuration->'webhook_secret')
                                ELSE '{{}}'::jsonb
                            END
                    ELSE $5
                END,
                remote_tenant_id = COALESCE($6, remote_tenant_id),
                single_instance = COALESCE($7, single_instance),
                name = COALESCE($9, name),
                app = COALESCE($10, app),
                space_id = COALESCE($11, space_id),
                tags = COALESCE($12, tags),
                updated_at = NOW()
            WHERE id = $1 AND ($8::text IS NULL OR tenant_id = $8)
            RETURNING {TRIGGER_SELECT}
            "#,
        );
        let res = sqlx::query_as::<_, InvocationTrigger>(&query)
            .bind(id)
            .bind(&request.workflow_id)
            .bind(&request.trigger_type)
            .bind(request.active)
            .bind(&request.configuration)
            .bind(&request.remote_tenant_id)
            .bind(request.single_instance)
            .bind(tenant_id)
            .bind(&request.name)
            .bind(&request.app)
            .bind(&request.space_id)
            .bind(tags_json)
            .fetch_optional(&self.pool)
            .await?;
        Self::invalidate_cached(id);
        Ok(res)
    }

    /// Gives a request start a new id, and with it a new address: the old
    /// address stops working as this commits. Only an HTTP trigger has an
    /// address; any other kind, or one of another tenant, is `None`. What is
    /// kept with the trigger (its webhook check included) moves with the row.
    pub async fn replace_id(
        &self,
        id: &str,
        tenant_id: &str,
    ) -> Result<Option<InvocationTrigger>, sqlx::Error> {
        let query = format!(
            r#"
            UPDATE public.invocation_trigger
            SET id = gen_random_uuid()::TEXT,
                updated_at = NOW()
            WHERE id = $1 AND tenant_id = $2 AND trigger_type = 'HTTP'
            RETURNING {TRIGGER_SELECT}
            "#,
        );
        let res = sqlx::query_as::<_, InvocationTrigger>(&query)
            .bind(id)
            .bind(tenant_id)
            .fetch_optional(&self.pool)
            .await?;
        Self::invalidate_cached(id);
        Ok(res)
    }

    /// Delete an invocation trigger by ID with optional tenant filtering
    pub async fn delete(&self, id: &str, tenant_id: Option<&str>) -> Result<bool, sqlx::Error> {
        let result = if let Some(tid) = tenant_id {
            sqlx::query(
                r#"
                DELETE FROM public.invocation_trigger
                WHERE id = $1 AND tenant_id = $2
                "#,
            )
            .bind(id)
            .bind(tid)
            .execute(&self.pool)
            .await?
        } else {
            sqlx::query(
                r#"
                DELETE FROM public.invocation_trigger
                WHERE id = $1
                "#,
            )
            .bind(id)
            .execute(&self.pool)
            .await?
        };

        let deleted = result.rows_affected() > 0;
        if deleted {
            Self::invalidate_cached(id);
        }
        Ok(deleted)
    }

    /// What checking `id`'s webhook needs, as the engine last wrote it from
    /// the trigger's connection. See
    /// [`crate::api::services::webhook_verification`].
    pub async fn webhook_verification(
        &self,
        id: &str,
    ) -> Result<Option<serde_json::Value>, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT webhook_verification FROM public.invocation_trigger WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map(Option::flatten)
    }

    /// The triggers of `tenant_id` that are bound to a connection: each one's
    /// id, the connection, and what is kept for checking its webhook.
    pub async fn bound_to_connections(
        &self,
        tenant_id: &str,
    ) -> Result<Vec<(String, String, Option<serde_json::Value>)>, sqlx::Error> {
        sqlx::query_as(
            r#"
            SELECT id, configuration->>'connection_id', webhook_verification
            FROM public.invocation_trigger
            WHERE tenant_id = $1 AND configuration->>'connection_id' IS NOT NULL
            "#,
        )
        .bind(tenant_id)
        .fetch_all(&self.pool)
        .await
    }

    /// Keeps `material` for checking `id`'s webhook, while the trigger is
    /// still bound to `connection_id`.
    pub async fn set_webhook_verification(
        &self,
        id: &str,
        connection_id: &str,
        material: &serde_json::Value,
    ) -> Result<bool, sqlx::Error> {
        let result = sqlx::query(
            r#"
            UPDATE public.invocation_trigger
            SET webhook_verification = $3
            WHERE id = $1 AND configuration->>'connection_id' = $2
            "#,
        )
        .bind(id)
        .bind(connection_id)
        .bind(material)
        .execute(&self.pool)
        .await?;
        let updated = result.rows_affected() > 0;
        if updated {
            Self::invalidate_cached(id);
        }
        Ok(updated)
    }

    /// Deactivate every active trigger of `tenant_id` whose workflow is
    /// deleted or missing, returning the deactivated rows.
    ///
    /// Triggers have no foreign key to `workflows`, so a trigger whose
    /// workflow was deleted without deactivating it would otherwise keep
    /// firing indefinitely. Workflow ids are only unique per tenant, so a
    /// trigger needs a live workflow in its own tenant.
    pub async fn deactivate_orphaned(
        &self,
        tenant_id: &str,
    ) -> Result<Vec<InvocationTrigger>, sqlx::Error> {
        let deactivated = sqlx::query_as::<_, InvocationTrigger>(
            r#"
            UPDATE public.invocation_trigger t
            SET active = false, updated_at = NOW()
            WHERE t.active = true
              AND t.tenant_id = $1
              AND t.workflow_id IS NOT NULL
              AND NOT EXISTS (
                  SELECT 1 FROM workflows w
                  WHERE w.workflow_id = t.workflow_id
                    AND w.deleted_at IS NULL
                    AND w.tenant_id = t.tenant_id
              )
            RETURNING t.id, t.tenant_id, t.workflow_id, t.created_by, t.trigger_type, t.active, t.configuration,
                      t.created_at, t.last_run, t.updated_at, t.remote_tenant_id, t.single_instance,
                      t.space_id, COALESCE(t.tags, '[]'::jsonb) AS tags, t.name, t.app,
                      t.start_source, t.sample_status, t.sample_payload, t.received_via,
                      t.suggestion_id
            "#,
        )
        .bind(tenant_id)
        .fetch_all(&self.pool)
        .await?;
        for trigger in &deactivated {
            Self::invalidate_cached(&trigger.id);
        }
        Ok(deactivated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn sample_trigger(id: &str, active: bool, workflow_id: Option<&str>) -> InvocationTrigger {
        let now = Utc::now();
        InvocationTrigger {
            id: id.to_string(),
            tenant_id: Some("tenant-1".to_string()),
            workflow_id: workflow_id.map(str::to_owned),
            created_by: None,
            trigger_type: TriggerType::Http,
            active,
            configuration: None,
            created_at: now,
            last_run: None,
            updated_at: now,
            remote_tenant_id: None,
            single_instance: false,
            space_id: None,
            tags: Vec::new(),
            name: Some("Webhook".to_string()),
            app: None,
            start_source: None,
            sample_status: None,
            sample_payload: None,
            received_via: None,
            suggestion_id: None,
            address: None,
        }
    }

    #[test]
    fn trigger_cache_hits_expires_and_skips_inactive_or_pending() {
        let cache: DashMap<String, (Instant, InvocationTrigger)> = DashMap::new();
        let t0 = Instant::now();
        let ttl = Duration::from_secs(5);

        // Active attached trigger is cached and returned within TTL.
        let active = sample_trigger("trig-active", true, Some("wf-1"));
        TriggerRepository::put_cached_entry(&cache, &active, t0, ttl);
        assert_eq!(
            TriggerRepository::get_cached_entry(
                &cache,
                "trig-active",
                t0 + Duration::from_secs(4),
                ttl,
            )
            .map(|t| t.id),
            Some("trig-active".to_string())
        );

        // Expired entry is evicted on read.
        assert!(
            TriggerRepository::get_cached_entry(
                &cache,
                "trig-active",
                t0 + Duration::from_secs(5),
                ttl,
            )
            .is_none()
        );
        assert!(cache.get("trig-active").is_none());

        // Inactive or pending (workflow_id = None) triggers are not cached.
        let inactive = sample_trigger("trig-inactive", false, Some("wf-1"));
        TriggerRepository::put_cached_entry(&cache, &inactive, t0, ttl);
        assert!(cache.get("trig-inactive").is_none());

        let pending = sample_trigger("trig-pending", true, None);
        TriggerRepository::put_cached_entry(&cache, &pending, t0, ttl);
        assert!(cache.get("trig-pending").is_none());

        // Explicit invalidation removes a live entry immediately.
        TriggerRepository::put_cached_entry(&cache, &active, t0, ttl);
        cache.remove("trig-active");
        assert!(TriggerRepository::get_cached_entry(&cache, "trig-active", t0, ttl).is_none());
    }

    #[test]
    fn invocation_trigger_serializes_created_by_when_present_and_omits_when_none() {
        let mut without_creator = sample_trigger("trig-1", true, Some("wf-1"));
        without_creator.created_by = None;
        let json_none = serde_json::to_value(&without_creator).unwrap();
        assert!(
            json_none.get("created_by").is_none(),
            "created_by should be omitted when None: {json_none}"
        );

        let mut with_creator = sample_trigger("trig-2", true, Some("wf-1"));
        with_creator.created_by = Some("usr_alice".to_string());
        let json_some = serde_json::to_value(&with_creator).unwrap();
        assert_eq!(json_some["created_by"], "usr_alice");
    }
}

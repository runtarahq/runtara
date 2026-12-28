//! Cron Scheduler Worker
//!
//! Polls the invocation_trigger table for active CRON triggers and durably
//! enqueues events when their schedules match the current time. Each poll
//! first deactivates triggers whose workflow no longer exists.

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use croner::Cron;
use serde_json::json;
use sqlx::PgPool;
use tracing::{debug, error, info, instrument, warn};
use uuid::Uuid;

use crate::api::dto::trigger_event::TriggerEvent;
use crate::api::dto::triggers::InvocationTrigger;
use crate::api::repositories::triggers::TriggerRepository;
use crate::shutdown::ShutdownSignal;
use crate::workers::execution_engine::ExecutionEngine;
use crate::workers::execution_outbox::source_idempotency_key;

/// Configuration for the cron scheduler
#[derive(Debug, Clone)]
pub struct CronSchedulerConfig {
    /// Tenant ID (from TENANT_ID env var)
    pub tenant_id: String,
    /// How often to check for due cron triggers (in seconds)
    pub check_interval_secs: u64,
}

impl Default for CronSchedulerConfig {
    fn default() -> Self {
        Self {
            tenant_id: std::env::var("TENANT_ID").unwrap_or_else(|_| "default".to_string()),
            check_interval_secs: 60, // Check every minute
        }
    }
}

/// Background worker that schedules cron-triggered workflow executions
#[instrument(skip(pool, engine, shutdown))]
pub async fn run(
    pool: PgPool,
    engine: Arc<ExecutionEngine>,
    config: CronSchedulerConfig,
    shutdown: ShutdownSignal,
) {
    let scheduler_id = format!("cron-scheduler-{}", Uuid::new_v4());
    let tenant_id = config.tenant_id.clone();

    info!(
        scheduler_id = %scheduler_id,
        tenant_id = %tenant_id,
        check_interval_secs = config.check_interval_secs,
        "Starting cron scheduler"
    );

    // Main scheduling loop
    let mut interval = tokio::time::interval(Duration::from_secs(config.check_interval_secs));

    loop {
        // Exit promptly on shutdown without waiting out the next full tick
        // (which would otherwise be up to config.check_interval_secs).
        tokio::select! {
            _ = interval.tick() => {}
            _ = async {
                // Poll the shutdown flag until set. Use a short cadence so we
                // don't add noticeable wake-up latency but avoid a tight spin.
                loop {
                    if shutdown.is_shutting_down() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            } => {
                info!(scheduler_id = %scheduler_id, "Cron scheduler exiting on shutdown signal");
                return;
            }
        }

        if shutdown.is_shutting_down() {
            info!(scheduler_id = %scheduler_id, "Cron scheduler exiting on shutdown signal");
            return;
        }

        debug!(scheduler_id = %scheduler_id, "Checking for due cron triggers");

        // Switch off triggers whose workflow no longer exists before reading
        // the active set, so they stop firing. A failure here must not hold
        // back live triggers, so it is logged and the tick carries on.
        deactivate_orphaned_triggers(&pool, &tenant_id).await;

        // Get all active CRON triggers for this tenant
        let triggers = match get_active_cron_triggers(&pool, &tenant_id).await {
            Ok(triggers) => triggers,
            Err(e) => {
                error!(error = %e, "Failed to fetch cron triggers");
                continue;
            }
        };

        let now = Utc::now();

        for trigger in triggers {
            // Calculate the exact due occurrence, not only a boolean. That
            // timestamp is the stable identity for an at-least-once cron tick:
            // a restart after DB commit but before `last_run` update enqueues
            // the same durable request instead of a second execution.
            match due_occurrence(&trigger, now) {
                Ok(Some(scheduled_at)) => {
                    let Some(workflow_id) = trigger.workflow_id.as_deref() else {
                        continue;
                    };
                    info!(
                        trigger_id = %trigger.id,
                        workflow_id = %workflow_id,
                        "Cron trigger is due, publishing event"
                    );

                    // Build and durably enqueue the trigger event.
                    if let Err(e) =
                        enqueue_cron_trigger(&engine, &trigger, &tenant_id, scheduled_at).await
                    {
                        error!(
                            trigger_id = %trigger.id,
                            error = %e,
                            "Failed to enqueue cron trigger event"
                        );
                        continue;
                    }

                    // Update last_run timestamp
                    if let Err(e) = update_last_run(&pool, &trigger.id, scheduled_at).await {
                        warn!(
                            trigger_id = %trigger.id,
                            error = %e,
                            "Failed to update last_run timestamp"
                        );
                    }
                }
                Ok(None) => {
                    // Not due yet, skip
                    debug!(
                        trigger_id = %trigger.id,
                        "Cron trigger not due yet"
                    );
                }
                Err(e) => {
                    warn!(
                        trigger_id = %trigger.id,
                        error = %e,
                        "Failed to evaluate cron expression"
                    );
                }
            }
        }
    }
}

/// Deactivate this tenant's triggers whose workflow is deleted or missing.
///
/// Covers every trigger type, not only CRON: an orphaned trigger of any type
/// points at a workflow that can never run. This is the scheduler's job only
/// because it is the existing per-tenant poll loop. Each deactivation is
/// logged at warn level because it changes user-visible state without any
/// user action.
async fn deactivate_orphaned_triggers(pool: &PgPool, tenant_id: &str) {
    match TriggerRepository::new(pool.clone())
        .deactivate_orphaned(tenant_id)
        .await
    {
        Ok(deactivated) => {
            for trigger in deactivated {
                warn!(
                    trigger_id = %trigger.id,
                    workflow_id = ?trigger.workflow_id,
                    trigger_type = ?trigger.trigger_type,
                    "Deactivated trigger whose workflow no longer exists"
                );
            }
        }
        Err(e) => {
            error!(error = %e, "Failed to deactivate orphaned triggers");
        }
    }
}

/// Get all active CRON triggers for a tenant
async fn get_active_cron_triggers(
    pool: &PgPool,
    tenant_id: &str,
) -> Result<Vec<InvocationTrigger>, sqlx::Error> {
    sqlx::query_as::<_, InvocationTrigger>(
        r#"
        SELECT id, tenant_id, workflow_id, created_by, trigger_type, active, configuration,
               created_at, last_run, updated_at, remote_tenant_id, single_instance,
               space_id, COALESCE(tags, '[]'::jsonb) AS tags, name, app, start_source,
               sample_status, sample_payload, received_via, suggestion_id
        FROM invocation_trigger
        WHERE tenant_id = $1
          AND trigger_type = 'CRON'
          AND active = true
          AND workflow_id IS NOT NULL
        "#,
    )
    .bind(tenant_id)
    .fetch_all(pool)
    .await
}

/// Check if a cron trigger should run based on its schedule and last_run time
fn due_occurrence(
    trigger: &InvocationTrigger,
    now: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, String> {
    // Get cron expression from configuration
    let cron_expr = trigger
        .configuration
        .as_ref()
        .and_then(|c| c.get("expression"))
        .and_then(|e| e.as_str())
        .ok_or_else(|| "Missing 'expression' in trigger configuration".to_string())?;

    let normalized_cron_expr = normalize_cron_expression(cron_expr)?;

    // Parse cron expression
    let cron = Cron::new(&normalized_cron_expr).parse().map_err(|e| {
        if normalized_cron_expr == cron_expr {
            format!("Invalid cron expression '{}': {}", cron_expr, e)
        } else {
            format!(
                "Invalid cron expression '{}' (normalized to '{}'): {}",
                cron_expr, normalized_cron_expr, e
            )
        }
    })?;

    // Determine the reference time for finding next occurrence
    let reference_time = trigger.last_run.unwrap_or(trigger.created_at);

    // Find the next occurrence after the reference time
    let next_occurrence = cron
        .find_next_occurrence(&reference_time, false)
        .map_err(|e| format!("Failed to calculate next occurrence: {}", e))?;

    // Trigger should run if the next occurrence is at or before now.
    Ok((next_occurrence <= now).then_some(next_occurrence))
}

/// Compatibility helper retained for the scheduling parser tests.
#[cfg(test)]
fn should_trigger_run(trigger: &InvocationTrigger, now: DateTime<Utc>) -> Result<bool, String> {
    Ok(due_occurrence(trigger, now)?.is_some())
}

fn normalize_cron_expression(cron_expr: &str) -> Result<String, String> {
    let fields: Vec<&str> = cron_expr.split_whitespace().collect();

    match fields.len() {
        5 => Ok(fields.join(" ")),
        6 if fields[0] == "0" => Ok(fields[1..].join(" ")),
        6 => Err(format!(
            "Invalid cron expression '{}': seconds field '{}' is not supported; only leading zero seconds can be normalized",
            cron_expr, fields[0]
        )),
        _ => Ok(cron_expr.trim().to_string()),
    }
}

/// Commit a cron tick to the source outbox. The subsequent relay, rather than
/// the scheduler, owns Valkey availability and retry.
async fn enqueue_cron_trigger(
    engine: &ExecutionEngine,
    trigger: &InvocationTrigger,
    tenant_id: &str,
    scheduled_at: DateTime<Utc>,
) -> Result<(), String> {
    let cron_expr = trigger
        .configuration
        .as_ref()
        .and_then(|c| c.get("expression"))
        .and_then(|e| e.as_str())
        .unwrap_or("unknown");

    // Get inputs from configuration (if any)
    let inputs = trigger
        .configuration
        .as_ref()
        .and_then(|c| c.get("inputs"))
        .cloned()
        .unwrap_or_else(|| json!({}));

    // Read debug flag from trigger configuration
    let debug = trigger
        .configuration
        .as_ref()
        .and_then(|c| c.get("debug"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let tick_identity = format!("{}:{}", trigger.id, scheduled_at.timestamp_millis());
    let idempotency_key = source_idempotency_key("cron", &tick_identity);
    let instance_id = Uuid::new_v5(
        &Uuid::NAMESPACE_URL,
        format!("{tenant_id}:{idempotency_key}").as_bytes(),
    );

    let Some(workflow_id) = trigger.workflow_id.clone() else {
        return Err("Cron trigger has no attached workflow".to_string());
    };

    let permissions =
        crate::api::services::triggers::trigger_permissions(trigger.configuration.as_ref())
            .map_err(|e| format!("Cron trigger has invalid permissions: {e}"))?;

    // Build TriggerEvent
    let event = TriggerEvent::cron_at(
        instance_id.to_string(),
        tenant_id.to_string(),
        workflow_id.clone(),
        None, // use current version
        inputs,
        trigger.id.clone(),
        cron_expr.to_string(),
        debug,
        scheduled_at.timestamp_millis(),
    )
    .with_permissions(permissions);

    let enqueued = engine
        .enqueue_trigger_event(tenant_id, event, idempotency_key)
        .await
        .map_err(|e| format!("Failed to enqueue durable cron request: {e}"))?;

    info!(
        instance_id = %instance_id,
        trigger_id = %trigger.id,
        workflow_id = %workflow_id,
        cron_expr = %cron_expr,
        request_id = %enqueued.request_id,
        duplicate = enqueued.duplicate,
        "Queued durable cron trigger event"
    );

    Ok(())
}

/// Update the last_run timestamp on a trigger
async fn update_last_run(
    pool: &PgPool,
    trigger_id: &str,
    scheduled_at: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE invocation_trigger SET last_run = $2 WHERE id = $1")
        .bind(trigger_id)
        .bind(scheduled_at)
        .execute(pool)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Timelike};

    #[test]
    fn test_cron_parsing() {
        // Test basic cron expression
        let cron = Cron::new("0 * * * *").parse().unwrap();
        let now = Utc.with_ymd_and_hms(2025, 1, 15, 10, 30, 0).unwrap();
        let next = cron.find_next_occurrence(&now, false).unwrap();

        // Should be 11:00
        assert_eq!(next.hour(), 11);
        assert_eq!(next.minute(), 0);
    }

    #[test]
    fn test_every_minute_cron() {
        let cron = Cron::new("* * * * *").parse().unwrap();
        let now = Utc.with_ymd_and_hms(2025, 1, 15, 10, 30, 0).unwrap();
        let next = cron.find_next_occurrence(&now, false).unwrap();

        // Should be 10:31
        assert_eq!(next.hour(), 10);
        assert_eq!(next.minute(), 31);
    }

    #[test]
    fn normalizes_zero_seconds_six_field_cron() {
        assert_eq!(
            normalize_cron_expression("0 0 6 * * *").unwrap(),
            "0 6 * * *"
        );
    }

    #[test]
    fn leaves_five_field_cron_unchanged() {
        assert_eq!(normalize_cron_expression("0 6 * * *").unwrap(), "0 6 * * *");
    }

    #[test]
    fn rejects_non_zero_seconds_six_field_cron() {
        let error = normalize_cron_expression("30 0 6 * * *").unwrap_err();
        assert!(error.contains("seconds field '30' is not supported"));
    }

    #[test]
    fn should_trigger_run_accepts_zero_seconds_six_field_cron() {
        let created_at = Utc.with_ymd_and_hms(2026, 5, 28, 5, 59, 0).unwrap();
        let now = Utc.with_ymd_and_hms(2026, 5, 28, 6, 0, 0).unwrap();
        let trigger = InvocationTrigger {
            id: "trigger-1".to_string(),
            tenant_id: Some("tenant-1".to_string()),
            workflow_id: Some("workflow-1".to_string()),
            created_by: None,
            trigger_type: crate::api::dto::triggers::TriggerType::Cron,
            active: true,
            configuration: Some(json!({"expression": "0 0 6 * * *"})),
            created_at,
            last_run: None,
            updated_at: created_at,
            remote_tenant_id: None,
            single_instance: false,
            space_id: None,
            tags: Vec::new(),
            name: None,
            app: None,
            start_source: None,
            sample_status: None,
            sample_payload: None,
            received_via: None,
            suggestion_id: None,
            address: None,
        };

        assert!(should_trigger_run(&trigger, now).unwrap());
    }
}

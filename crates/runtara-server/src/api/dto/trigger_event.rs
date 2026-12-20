//! Trigger event types for stream-based workflow execution
//!
//! These types define the event schema for all workflow triggers:
//! HTTP API, HTTP webhooks, cron schedules, email triggers, and application webhooks.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

/// Event published to Valkey stream to trigger workflow execution
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TriggerEvent {
    /// Immutable optional execution reference, validated at start.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "runLabel")]
    pub run_label: Option<String>,

    /// The run that started this one through `control:start`; `None` for
    /// every other source.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "parentInstanceId"
    )]
    pub parent_instance_id: Option<String>,

    /// What happens to a `control:start` child when its parent ends:
    /// `cancel` or `leave_running`. Set exactly when `parent_instance_id` is.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "parentClosePolicy"
    )]
    pub parent_close_policy: Option<String>,

    /// Durable source-request identity, set by the execution-outbox relay.
    ///
    /// It remains optional only so the worker can deserialize and terminally
    /// acknowledge pre-outbox stream entries. Such entries are never allowed
    /// to launch: a current execution must carry this identity through the
    /// durable admission and handoff boundary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<Uuid>,

    /// Pre-generated instance ID (UUID string)
    pub instance_id: String,

    /// Tenant identifier
    pub tenant_id: String,

    /// Target workflow ID
    pub workflow_id: String,

    /// Specific version to execute (None = use current/latest)
    pub version: Option<i32>,

    /// Workflow input data (JSON)
    pub inputs: Value,

    /// Source of this trigger
    pub trigger: TriggerSource,

    /// Unix timestamp in milliseconds when the trigger was requested
    pub requested_at: i64,

    /// Whether debug mode is enabled (pause at breakpoints)
    #[serde(default)]
    pub debug: bool,

    /// The person who asked for the run (their subject), when one did: a run
    /// started from a schedule, a webhook or another run has none.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "startedByUser"
    )]
    pub started_by_user: Option<String>,

    /// A child's own execution limit, in milliseconds of active time, from
    /// the `control:start` that admitted it: the lower of it and the
    /// workflow's own limit applies at launch.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "executionTimeoutMs"
    )]
    pub execution_timeout_ms: Option<u64>,

    /// Optional within-tenant permission set attached to this run
    /// (`docs/run-permissions.md`). Copied immutably onto the instance row at
    /// launch. `None` means full tenant authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<runtara_dsl::run_permissions::RunPermissions>,
}

/// Source/type of trigger that initiated the execution
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TriggerSource {
    /// Direct HTTP API call to /execute endpoint
    HttpApi {
        /// Optional correlation ID for request tracing
        correlation_id: Option<String>,
    },

    /// HTTP event/webhook trigger via /events/http/{trigger_id}/{action}
    HttpEvent {
        /// Trigger ID from invocation_trigger table
        trigger_id: String,
        /// Action name from URL path
        action: String,
        /// HTTP method (GET, POST, etc.)
        method: String,
        /// HTTP headers as key-value pairs
        headers: Vec<(String, String)>,
    },

    /// Cron-scheduled trigger
    Cron {
        /// Trigger ID from invocation_trigger table
        trigger_id: String,
        /// Cron expression (e.g., "0 * * * *")
        schedule: String,
        /// Unix timestamp when this execution was scheduled
        scheduled_at: i64,
    },

    /// Email-triggered execution
    Email {
        /// Trigger ID from invocation_trigger table
        trigger_id: String,
        /// Sender email address
        from: String,
        /// Email subject (if available)
        subject: Option<String>,
    },

    /// Application webhook trigger (e.g., Shopify, external systems)
    Application {
        /// Trigger ID from invocation_trigger table
        trigger_id: String,
        /// Connection ID for the external application
        connection_id: String,
        /// Event type from the application (e.g., "orders/create")
        event_type: String,
    },

    /// Replay of a previous execution
    Replay {
        /// Original instance ID being replayed
        original_instance_id: String,
    },

    /// Recovery of a failed/interrupted execution with checkpoints
    Recovery {
        /// Number of checkpoints available for replay
        checkpoint_count: u64,
    },

    /// A child admitted by a workflow's `control:start` step. The parent is
    /// the event's `parent_instance_id`.
    Control {
        /// The calling step's operation (`op_hash`).
        operation: String,
    },
}

impl TriggerEvent {
    /// Create a new HTTP API trigger event
    #[allow(clippy::too_many_arguments)]
    pub fn http_api(
        instance_id: String,
        tenant_id: String,
        workflow_id: String,
        version: Option<i32>,
        inputs: Value,
        correlation_id: Option<String>,
        debug: bool,
    ) -> Self {
        Self {
            run_label: None,
            started_by_user: None,
            execution_timeout_ms: None,
            permissions: None,
            parent_instance_id: None,
            parent_close_policy: None,
            request_id: None,
            instance_id,
            tenant_id,
            workflow_id,
            version,
            inputs,
            trigger: TriggerSource::HttpApi { correlation_id },
            requested_at: chrono::Utc::now().timestamp_millis(),
            debug,
        }
    }

    /// Create a new HTTP event trigger
    #[allow(clippy::too_many_arguments)]
    pub fn http_event(
        instance_id: String,
        tenant_id: String,
        workflow_id: String,
        version: Option<i32>,
        inputs: Value,
        trigger_id: String,
        action: String,
        method: String,
        headers: Vec<(String, String)>,
        debug: bool,
        run_label: Option<String>,
    ) -> Self {
        Self {
            run_label,
            started_by_user: None,
            execution_timeout_ms: None,
            permissions: None,
            parent_instance_id: None,
            parent_close_policy: None,
            request_id: None,
            instance_id,
            tenant_id,
            workflow_id,
            version,
            inputs,
            trigger: TriggerSource::HttpEvent {
                trigger_id,
                action,
                method,
                headers,
            },
            requested_at: chrono::Utc::now().timestamp_millis(),
            debug,
        }
    }

    /// Create a new cron trigger event
    #[allow(clippy::too_many_arguments)]
    pub fn cron(
        instance_id: String,
        tenant_id: String,
        workflow_id: String,
        version: Option<i32>,
        inputs: Value,
        trigger_id: String,
        schedule: String,
        debug: bool,
    ) -> Self {
        let now = chrono::Utc::now().timestamp_millis();
        Self::cron_at(
            instance_id,
            tenant_id,
            workflow_id,
            version,
            inputs,
            trigger_id,
            schedule,
            debug,
            now,
        )
    }

    /// Create a cron trigger with the scheduler's exact due occurrence.
    ///
    /// Keeping this explicit lets a retry/restart retain the same source
    /// identity instead of turning an already-due cron tick into a fresh,
    /// duplicate execution merely because wall-clock time advanced.
    #[allow(clippy::too_many_arguments)]
    pub fn cron_at(
        instance_id: String,
        tenant_id: String,
        workflow_id: String,
        version: Option<i32>,
        inputs: Value,
        trigger_id: String,
        schedule: String,
        debug: bool,
        scheduled_at: i64,
    ) -> Self {
        Self {
            run_label: None,
            started_by_user: None,
            execution_timeout_ms: None,
            permissions: None,
            parent_instance_id: None,
            parent_close_policy: None,
            request_id: None,
            instance_id,
            tenant_id,
            workflow_id,
            version,
            inputs,
            trigger: TriggerSource::Cron {
                trigger_id,
                schedule,
                scheduled_at,
            },
            requested_at: scheduled_at,
            debug,
        }
    }

    /// Create a new email trigger event.
    #[allow(clippy::too_many_arguments)]
    pub fn email(
        instance_id: String,
        tenant_id: String,
        workflow_id: String,
        version: Option<i32>,
        inputs: Value,
        trigger_id: String,
        from: String,
        subject: Option<String>,
        debug: bool,
    ) -> Self {
        Self {
            run_label: None,
            started_by_user: None,
            execution_timeout_ms: None,
            permissions: None,
            parent_instance_id: None,
            parent_close_policy: None,
            request_id: None,
            instance_id,
            tenant_id,
            workflow_id,
            version,
            inputs,
            trigger: TriggerSource::Email {
                trigger_id,
                from,
                subject,
            },
            requested_at: chrono::Utc::now().timestamp_millis(),
            debug,
        }
    }

    /// Create a new application webhook trigger event.
    #[allow(clippy::too_many_arguments)]
    pub fn application(
        instance_id: String,
        tenant_id: String,
        workflow_id: String,
        version: Option<i32>,
        inputs: Value,
        trigger_id: String,
        connection_id: String,
        event_type: String,
        debug: bool,
    ) -> Self {
        Self {
            run_label: None,
            started_by_user: None,
            execution_timeout_ms: None,
            permissions: None,
            parent_instance_id: None,
            parent_close_policy: None,
            request_id: None,
            instance_id,
            tenant_id,
            workflow_id,
            version,
            inputs,
            trigger: TriggerSource::Application {
                trigger_id,
                connection_id,
                event_type,
            },
            requested_at: chrono::Utc::now().timestamp_millis(),
            debug,
        }
    }

    /// Get the trigger ID if this event came from a registered trigger
    pub fn trigger_id(&self) -> Option<&str> {
        match &self.trigger {
            TriggerSource::HttpApi { .. } => None,
            TriggerSource::HttpEvent { trigger_id, .. } => Some(trigger_id),
            TriggerSource::Cron { trigger_id, .. } => Some(trigger_id),
            TriggerSource::Email { trigger_id, .. } => Some(trigger_id),
            TriggerSource::Application { trigger_id, .. } => Some(trigger_id),
            TriggerSource::Replay { .. } => None,
            TriggerSource::Recovery { .. } => None,
            TriggerSource::Control { .. } => None,
        }
    }

    /// Get the trigger type as a string for logging/metrics
    pub fn trigger_type(&self) -> &'static str {
        match &self.trigger {
            TriggerSource::HttpApi { .. } => "http_api",
            TriggerSource::HttpEvent { .. } => "http_event",
            TriggerSource::Cron { .. } => "cron",
            TriggerSource::Email { .. } => "email",
            TriggerSource::Application { .. } => "application",
            TriggerSource::Replay { .. } => "replay",
            TriggerSource::Recovery { .. } => "recovery",
            TriggerSource::Control { .. } => "control",
        }
    }

    /// Check if this is a recovery trigger (execution record already exists)
    pub fn is_recovery(&self) -> bool {
        matches!(&self.trigger, TriggerSource::Recovery { .. })
    }

    /// Create the event of a child admitted by `control:start`.
    #[allow(clippy::too_many_arguments)]
    pub fn control(
        instance_id: String,
        tenant_id: String,
        workflow_id: String,
        version: i32,
        inputs: Value,
        parent_instance_id: String,
        parent_close_policy: String,
        operation: String,
        run_label: Option<String>,
        admitted_at_ms: i64,
    ) -> Self {
        Self {
            run_label,
            started_by_user: None,
            execution_timeout_ms: None,
            permissions: None,
            parent_instance_id: Some(parent_instance_id),
            parent_close_policy: Some(parent_close_policy),
            request_id: None,
            instance_id,
            tenant_id,
            workflow_id,
            version: Some(version),
            inputs,
            trigger: TriggerSource::Control { operation },
            requested_at: admitted_at_ms,
            debug: false,
        }
    }

    /// The event with a child's own execution limit.
    pub fn with_execution_timeout_ms(mut self, execution_timeout_ms: Option<u64>) -> Self {
        self.execution_timeout_ms = execution_timeout_ms;
        self
    }

    /// The event with a within-tenant permission set.
    pub fn with_permissions(
        mut self,
        permissions: Option<runtara_dsl::run_permissions::RunPermissions>,
    ) -> Self {
        self.permissions = permissions.and_then(|p| p.into_narrowed());
        self
    }

    /// Parse and attach optional `permissions` from a trigger's stored
    /// `configuration` JSON, failing closed if the stored permission set is
    /// invalid.
    pub fn with_trigger_permissions(self, config: Option<&Value>) -> Result<Self, String> {
        let permissions = crate::api::services::triggers::trigger_permissions(config)?;
        Ok(self.with_permissions(permissions))
    }

    /// The parent link a `control:start` child launches with: its parent,
    /// policy and admission time (`requested_at`). `None` for other events.
    pub fn parent_link(&self) -> Option<runtara_core::persistence::ParentLink> {
        let parent_instance_id = self.parent_instance_id.clone()?;
        Some(runtara_core::persistence::ParentLink {
            parent_instance_id,
            parent_close_policy: self.parent_close_policy.clone().unwrap_or_default(),
            admitted_at: chrono::DateTime::from_timestamp_millis(self.requested_at)
                .unwrap_or_else(chrono::Utc::now),
        })
    }

    /// Create a recovery trigger event
    pub fn recovery(
        instance_id: String,
        tenant_id: String,
        workflow_id: String,
        version: Option<i32>,
        inputs: Value,
        checkpoint_count: u64,
    ) -> Self {
        Self {
            run_label: None,
            started_by_user: None,
            execution_timeout_ms: None,
            permissions: None,
            parent_instance_id: None,
            parent_close_policy: None,
            request_id: None,
            instance_id,
            tenant_id,
            workflow_id,
            version,
            inputs,
            trigger: TriggerSource::Recovery { checkpoint_count },
            requested_at: chrono::Utc::now().timestamp_millis(),
            debug: false,
        }
    }

    /// Create a replay trigger event.
    #[allow(clippy::too_many_arguments)]
    pub fn replay(
        instance_id: String,
        tenant_id: String,
        workflow_id: String,
        version: Option<i32>,
        inputs: Value,
        original_instance_id: String,
        debug: bool,
    ) -> Self {
        Self {
            run_label: None,
            started_by_user: None,
            execution_timeout_ms: None,
            permissions: None,
            parent_instance_id: None,
            parent_close_policy: None,
            request_id: None,
            instance_id,
            tenant_id,
            workflow_id,
            version,
            inputs,
            trigger: TriggerSource::Replay {
                original_instance_id,
            },
            requested_at: chrono::Utc::now().timestamp_millis(),
            debug,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_trigger_event_serialization() {
        let event = TriggerEvent::http_api(
            "test-instance-id".to_string(),
            "test-tenant".to_string(),
            "test-workflow".to_string(),
            Some(1),
            json!({"key": "value"}),
            Some("correlation-123".to_string()),
            false,
        );

        let json = serde_json::to_string(&event).unwrap();
        let parsed: TriggerEvent = serde_json::from_str(&json).unwrap();

        assert_eq!(parsed.instance_id, "test-instance-id");
        assert_eq!(parsed.workflow_id, "test-workflow");
        assert!(matches!(parsed.trigger, TriggerSource::HttpApi { .. }));
    }

    #[test]
    fn test_trigger_source_serialization() {
        let source = TriggerSource::Cron {
            trigger_id: "trigger-1".to_string(),
            schedule: "0 * * * *".to_string(),
            scheduled_at: 1234567890,
        };

        let json = serde_json::to_string(&source).unwrap();
        assert!(json.contains("\"type\":\"cron\""));

        let parsed: TriggerSource = serde_json::from_str(&json).unwrap();
        assert!(matches!(parsed, TriggerSource::Cron { .. }));
    }

    #[test]
    fn test_replay_event_serialization() {
        let event = TriggerEvent::replay(
            "new-instance-id".to_string(),
            "test-tenant".to_string(),
            "test-workflow".to_string(),
            Some(3),
            json!({"data": {"key": "value"}, "variables": {}}),
            "original-instance-id".to_string(),
            false,
        );

        let json = serde_json::to_string(&event).unwrap();
        let parsed: TriggerEvent = serde_json::from_str(&json).unwrap();

        assert_eq!(parsed.instance_id, "new-instance-id");
        assert_eq!(parsed.workflow_id, "test-workflow");
        assert_eq!(parsed.version, Some(3));
        assert_eq!(parsed.trigger_type(), "replay");
        assert!(matches!(
            parsed.trigger,
            TriggerSource::Replay {
                original_instance_id
            } if original_instance_id == "original-instance-id"
        ));
    }

    #[test]
    fn test_http_event_carries_run_label() {
        let event = TriggerEvent::http_event(
            "inst-1".to_string(),
            "tenant-1".to_string(),
            "wf-1".to_string(),
            None,
            json!({"data": {}, "variables": {}}),
            "trig-1".to_string(),
            "hook".to_string(),
            "POST".to_string(),
            vec![],
            false,
            Some("order-42".to_string()),
        );
        assert_eq!(event.run_label.as_deref(), Some("order-42"));
        let parsed: TriggerEvent =
            serde_json::from_str(&serde_json::to_string(&event).unwrap()).unwrap();
        assert_eq!(parsed.run_label.as_deref(), Some("order-42"));
    }

    #[test]
    fn email_and_application_events_attach_and_roundtrip_trigger_permissions() {
        let config = json!({
            "permissions": {
                "connections": "declared",
                "publicHttp": "none",
                "reads": "lineage"
            }
        });

        let email = TriggerEvent::email(
            "inst-email".to_string(),
            "tenant-1".to_string(),
            "wf-email".to_string(),
            Some(2),
            json!({"data": {"from": "a@b.com"}, "variables": {}}),
            "trig-email".to_string(),
            "a@b.com".to_string(),
            Some("Invoice".to_string()),
            false,
        )
        .with_trigger_permissions(Some(&config))
        .expect("valid email trigger permissions");

        assert_eq!(email.trigger_id(), Some("trig-email"));
        assert_eq!(email.trigger_type(), "email");
        assert!(email.permissions.is_some());
        let email_roundtrip: TriggerEvent =
            serde_json::from_str(&serde_json::to_string(&email).unwrap()).unwrap();
        assert_eq!(email_roundtrip.permissions, email.permissions);

        let app = TriggerEvent::application(
            "inst-app".to_string(),
            "tenant-1".to_string(),
            "wf-app".to_string(),
            None,
            json!({"data": {}, "variables": {}}),
            "trig-app".to_string(),
            "conn-1".to_string(),
            "orders/create".to_string(),
            true,
        )
        .with_trigger_permissions(Some(&config))
        .expect("valid application trigger permissions");

        assert_eq!(app.trigger_id(), Some("trig-app"));
        assert_eq!(app.trigger_type(), "application");
        assert!(app.permissions.is_some());
        let app_roundtrip: TriggerEvent =
            serde_json::from_str(&serde_json::to_string(&app).unwrap()).unwrap();
        assert_eq!(app_roundtrip.permissions, app.permissions);

        let bad_config = json!({
            "permissions": {
                "publicHttp": { "allowHosts": ["https://bad-host/path"] }
            }
        });
        assert!(
            TriggerEvent::email(
                "inst-bad".to_string(),
                "tenant-1".to_string(),
                "wf-email".to_string(),
                None,
                json!({}),
                "trig-bad".to_string(),
                "a@b.com".to_string(),
                None,
                false,
            )
            .with_trigger_permissions(Some(&bad_config))
            .is_err()
        );
        assert!(
            TriggerEvent::application(
                "inst-bad-app".to_string(),
                "tenant-1".to_string(),
                "wf-app".to_string(),
                None,
                json!({}),
                "trig-bad-app".to_string(),
                "conn-1".to_string(),
                "orders/create".to_string(),
                false,
            )
            .with_trigger_permissions(Some(&bad_config))
            .is_err()
        );
    }
}

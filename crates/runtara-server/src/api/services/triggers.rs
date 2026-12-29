/// Triggers service - business logic and validation for invocation triggers
use std::sync::Arc;

use crate::api::dto::triggers::*;
use crate::api::repositories::triggers::TriggerRepository;

/// Parse and validate an optional `permissions` object from a trigger's
/// `configuration` JSON.
pub(crate) fn trigger_permissions(
    configuration: Option<&serde_json::Value>,
) -> Result<Option<runtara_dsl::run_permissions::RunPermissions>, String> {
    let Some(value) = configuration.and_then(|c| c.get("permissions")) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let parsed: runtara_dsl::run_permissions::RunPermissions =
        serde_json::from_value(value.clone())
            .map_err(|e| format!("Trigger 'permissions' is invalid: {e}"))?;
    parsed
        .validate()
        .map_err(|e| format!("Trigger 'permissions' is invalid: {e}"))?;
    Ok(Some(parsed))
}

/// Service for invocation trigger business logic
pub struct TriggerService {
    repository: Arc<TriggerRepository>,
}

impl TriggerService {
    /// Create a new TriggerService
    pub fn new(repository: Arc<TriggerRepository>) -> Self {
        Self { repository }
    }

    /// Create a new invocation trigger. A `webhook_secret` or `platform` in
    /// the request's configuration is ignored: webhook registration manages
    /// them.
    pub async fn create_trigger(
        &self,
        request: CreateInvocationTriggerRequest,
        tenant_id: Option<&str>,
        created_by: &str,
    ) -> Result<InvocationTrigger, ServiceError> {
        // Validation: workflow_id should not be empty
        if request.workflow_id.trim().is_empty() {
            return Err(ServiceError::ValidationError(
                "Workflow ID cannot be empty".to_string(),
            ));
        }

        // Validation: configuration should be valid for trigger type
        if let Err(e) = self.validate_configuration(&request.trigger_type, &request.configuration) {
            return Err(ServiceError::ValidationError(e));
        }

        // Delegate to repository
        self.repository
            .create(&request, tenant_id, Some(created_by))
            .await
            .map_err(|e| ServiceError::DatabaseError(e.to_string()))
    }

    /// List all invocation triggers
    pub async fn list_triggers(
        &self,
        tenant_id: Option<&str>,
    ) -> Result<Vec<InvocationTrigger>, ServiceError> {
        self.repository
            .list(tenant_id)
            .await
            .map_err(|e| ServiceError::DatabaseError(e.to_string()))
    }

    /// Get a trigger by ID
    pub async fn get_trigger(
        &self,
        id: &str,
        tenant_id: Option<&str>,
    ) -> Result<Option<InvocationTrigger>, ServiceError> {
        self.repository
            .get_by_id(id, tenant_id)
            .await
            .map_err(|e| ServiceError::DatabaseError(e.to_string()))
    }

    /// Update an invocation trigger. A `webhook_secret` or `platform` in the
    /// request's configuration is ignored: webhook registration manages them,
    /// and the stored ones are kept (see [`TriggerRepository::update`]).
    pub async fn update_trigger(
        &self,
        id: &str,
        request: UpdateInvocationTriggerRequest,
        tenant_id: Option<&str>,
    ) -> Result<Option<InvocationTrigger>, ServiceError> {
        if let Some(ref wf_id) = request.workflow_id
            && wf_id.trim().is_empty()
        {
            return Err(ServiceError::ValidationError(
                "Workflow ID cannot be empty".to_string(),
            ));
        }

        if request.trigger_type.is_some() || request.configuration.is_some() {
            let effective_type = match request.trigger_type.clone() {
                Some(trigger_type) => trigger_type,
                None => match self
                    .repository
                    .get_by_id(id, tenant_id)
                    .await
                    .map_err(|e| ServiceError::DatabaseError(e.to_string()))?
                {
                    Some(existing) => existing.trigger_type,
                    None => return Ok(None),
                },
            };
            if let Err(e) = self.validate_configuration(&effective_type, &request.configuration) {
                return Err(ServiceError::ValidationError(e));
            }
        }

        self.repository
            .update(id, &request, tenant_id)
            .await
            .map_err(|e| ServiceError::DatabaseError(e.to_string()))
    }

    /// Delete an invocation trigger
    pub async fn delete_trigger(
        &self,
        id: &str,
        tenant_id: Option<&str>,
    ) -> Result<bool, ServiceError> {
        self.repository
            .delete(id, tenant_id)
            .await
            .map_err(|e| ServiceError::DatabaseError(e.to_string()))
    }

    /// Validate trigger configuration based on trigger type
    fn validate_configuration(
        &self,
        trigger_type: &TriggerType,
        configuration: &Option<serde_json::Value>,
    ) -> Result<(), String> {
        match trigger_type {
            TriggerType::Cron => {
                // CRON triggers should have an expression
                if let Some(config) = configuration {
                    if config.get("expression").is_none() {
                        return Err(
                            "CRON trigger requires 'expression' in configuration".to_string()
                        );
                    }
                } else {
                    return Err("CRON trigger requires configuration with 'expression'".to_string());
                }
            }
            TriggerType::Http => {
                // `synchronous`: the webhook is answered by the workflow's run.
                if let Some(synchronous) = configuration.as_ref().and_then(|c| c.get("synchronous"))
                    && !synchronous.is_boolean()
                {
                    return Err("HTTP trigger's 'synchronous' must be true or false".to_string());
                }
                if let Some(template) = configuration
                    .as_ref()
                    .and_then(|c| c.get("run_label_template"))
                    && !template.is_null()
                {
                    let Some(template) = template.as_str() else {
                        return Err(
                            "HTTP trigger's 'run_label_template' must be a string".to_string()
                        );
                    };
                    runtara_connections::webhooks::validate_label_template(template)?;
                }
            }
            TriggerType::Email => {
                if let Some(config) = configuration {
                    for key in ["sender", "subject"] {
                        if let Some(val) = config.get(key)
                            && !val.is_null()
                            && !val.is_string()
                        {
                            return Err(format!("EMAIL trigger's '{key}' must be a string"));
                        }
                    }
                }
            }
            TriggerType::Application => {
                if let Some(config) = configuration {
                    for key in ["app", "connection_id", "event"] {
                        if let Some(val) = config.get(key)
                            && !val.is_null()
                            && !val.is_string()
                        {
                            return Err(format!("APPLICATION trigger's '{key}' must be a string"));
                        }
                    }
                }
            }
        }
        trigger_permissions(configuration.as_ref())?;
        Ok(())
    }
}

/// Service-layer errors
#[derive(Debug)]
pub enum ServiceError {
    ValidationError(String),
    NotFound(String),
    DatabaseError(String),
}

impl std::fmt::Display for ServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ServiceError::ValidationError(msg) => write!(f, "Validation error: {}", msg),
            ServiceError::NotFound(msg) => write!(f, "Not found: {}", msg),
            ServiceError::DatabaseError(msg) => write!(f, "Database error: {}", msg),
        }
    }
}

impl std::error::Error for ServiceError {}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use sqlx::postgres::PgPoolOptions;

    fn test_service() -> TriggerService {
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://postgres@localhost/unused")
            .expect("lazy pool");
        TriggerService::new(Arc::new(TriggerRepository::new(pool)))
    }

    #[tokio::test]
    async fn http_trigger_validates_run_label_template() {
        let service = test_service();
        assert!(
            service
                .validate_configuration(&TriggerType::Http, &None)
                .is_ok()
        );
        assert!(
            service
                .validate_configuration(
                    &TriggerType::Http,
                    &Some(json!({"run_label_template": "order-{field:/id}"})),
                )
                .is_ok()
        );
        assert!(
            service
                .validate_configuration(
                    &TriggerType::Http,
                    &Some(json!({"run_label_template": null})),
                )
                .is_ok()
        );
        assert!(
            service
                .validate_configuration(
                    &TriggerType::Http,
                    &Some(json!({"run_label_template": 123})),
                )
                .is_err()
        );
        assert!(
            service
                .validate_configuration(
                    &TriggerType::Http,
                    &Some(json!({"run_label_template": "{body}"})),
                )
                .is_err()
        );
        assert!(
            service
                .validate_configuration(
                    &TriggerType::Http,
                    &Some(json!({"run_label_template": "{field:no-slash}"})),
                )
                .is_err()
        );
        assert!(
            service
                .validate_configuration(
                    &TriggerType::Http,
                    &Some(json!({"run_label_template": ""})),
                )
                .is_err()
        );
    }

    #[tokio::test]
    async fn email_and_application_triggers_validate_filter_types() {
        let service = test_service();
        assert!(
            service
                .validate_configuration(
                    &TriggerType::Email,
                    &Some(json!({"sender": "invoices@acme.com", "subject": "Invoice"})),
                )
                .is_ok()
        );
        assert!(
            service
                .validate_configuration(&TriggerType::Email, &Some(json!({"sender": 42})))
                .is_err()
        );
        assert!(
            service
                .validate_configuration(
                    &TriggerType::Application,
                    &Some(json!({"app": "Shopify", "event": "order.created"})),
                )
                .is_ok()
        );
        assert!(
            service
                .validate_configuration(&TriggerType::Application, &Some(json!({"app": 123})))
                .is_err()
        );
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn update_trigger_validates_configuration_without_trigger_type() {
        let db = crate::test_db::server_db().await;
        let repo = Arc::new(TriggerRepository::new(db.pool.clone()));
        let service = TriggerService::new(repo);
        let tenant = format!("t-{}", uuid::Uuid::new_v4());

        runtara_store_postgres::tenant_scope::scoped(tenant.clone(), async {
            let created = service
                .create_trigger(
                    CreateInvocationTriggerRequest {
                        workflow_id: "wf-1".to_string(),
                        trigger_type: TriggerType::Http,
                        active: true,
                        configuration: Some(json!({"run_label_template": "order-{field:/id}"})),
                        remote_tenant_id: None,
                        single_instance: false,
                        name: None,
                        app: None,
                        space_id: None,
                        tags: None,
                    },
                    Some(&tenant),
                    "user-1",
                )
                .await
                .expect("create http trigger");

            let invalid = service
                .update_trigger(
                    &created.id,
                    UpdateInvocationTriggerRequest {
                        workflow_id: None,
                        trigger_type: None,
                        active: None,
                        configuration: Some(json!({"run_label_template": "{body}"})),
                        remote_tenant_id: None,
                        single_instance: None,
                        name: None,
                        app: None,
                        space_id: None,
                        tags: None,
                    },
                    Some(&tenant),
                )
                .await;
            assert!(matches!(invalid, Err(ServiceError::ValidationError(_))));

            let updated = service
                .update_trigger(
                    &created.id,
                    UpdateInvocationTriggerRequest {
                        workflow_id: None,
                        trigger_type: None,
                        active: None,
                        configuration: Some(json!({"run_label_template": "hdr-{header:x-event}"})),
                        remote_tenant_id: None,
                        single_instance: None,
                        name: None,
                        app: None,
                        space_id: None,
                        tags: None,
                    },
                    Some(&tenant),
                )
                .await
                .expect("valid configuration update")
                .expect("trigger exists");
            assert_eq!(
                updated.configuration,
                Some(json!({"run_label_template": "hdr-{header:x-event}"}))
            );

            let missing = service
                .update_trigger(
                    &uuid::Uuid::new_v4().to_string(),
                    UpdateInvocationTriggerRequest {
                        workflow_id: None,
                        trigger_type: None,
                        active: None,
                        configuration: Some(json!({"run_label_template": "ok"})),
                        remote_tenant_id: None,
                        single_instance: None,
                        name: None,
                        app: None,
                        space_id: None,
                        tags: None,
                    },
                    Some(&tenant),
                )
                .await
                .expect("missing trigger returns Ok(None)");
            assert!(missing.is_none());
        })
        .await;
    }

    #[tokio::test]
    async fn triggers_validate_optional_run_permissions() {
        let service = test_service();
        let valid_http = json!({
            "permissions": {
                "connections": "declared",
                "publicHttp": "none",
                "reads": "lineage"
            }
        });
        assert!(
            service
                .validate_configuration(&TriggerType::Http, &Some(valid_http.clone()))
                .is_ok()
        );
        let parsed = trigger_permissions(Some(&valid_http))
            .expect("valid permissions")
            .expect("present");
        assert!(!parsed.is_unrestricted());

        let valid_cron = json!({
            "expression": "0 9 * * *",
            "permissions": {
                "start": { "allow": { "tags": ["nightly"] } },
                "signal": "lineage"
            }
        });
        assert!(
            service
                .validate_configuration(&TriggerType::Cron, &Some(valid_cron))
                .is_ok()
        );

        let invalid_host = json!({
            "permissions": {
                "publicHttp": { "allowHosts": ["https://bad-host/path"] }
            }
        });
        assert!(
            service
                .validate_configuration(&TriggerType::Http, &Some(invalid_host))
                .is_err()
        );
    }

    #[tokio::test]
    async fn email_and_application_triggers_validate_and_reject_run_permissions() {
        let service = test_service();
        let valid_email = json!({
            "sender": "invoices@acme.com",
            "subject": "Invoice",
            "permissions": {
                "start": { "allow": { "tags": ["billing"] } },
                "connections": "declared",
                "publicHttp": "none",
                "signal": "lineage",
                "control": "children",
                "reads": "lineage"
            }
        });
        assert!(
            service
                .validate_configuration(&TriggerType::Email, &Some(valid_email.clone()))
                .is_ok()
        );
        let parsed_email = trigger_permissions(Some(&valid_email))
            .expect("valid email permissions")
            .expect("present");
        assert!(!parsed_email.is_unrestricted());

        let valid_app = json!({
            "app": "Shopify",
            "connection_id": "conn-shopify-1",
            "event": "orders/create",
            "permissions": {
                "connections": { "allow": { "ids": ["conn-shopify-1"] } },
                "publicHttp": "none"
            }
        });
        assert!(
            service
                .validate_configuration(&TriggerType::Application, &Some(valid_app.clone()))
                .is_ok()
        );
        let parsed_app = trigger_permissions(Some(&valid_app))
            .expect("valid application permissions")
            .expect("present");
        assert!(!parsed_app.is_unrestricted());

        let malformed_permissions = json!({
            "permissions": {
                "unknownDomain": "none"
            }
        });
        assert!(
            service
                .validate_configuration(&TriggerType::Email, &Some(malformed_permissions.clone()))
                .is_err()
        );
        assert!(
            service
                .validate_configuration(
                    &TriggerType::Application,
                    &Some(malformed_permissions.clone()),
                )
                .is_err()
        );
        assert!(trigger_permissions(Some(&malformed_permissions)).is_err());

        let invalid_rule = json!({
            "permissions": {
                "publicHttp": { "allowHosts": ["https://bad-host/path"] }
            }
        });
        assert!(
            service
                .validate_configuration(&TriggerType::Email, &Some(invalid_rule.clone()))
                .is_err()
        );
        assert!(
            service
                .validate_configuration(&TriggerType::Application, &Some(invalid_rule.clone()))
                .is_err()
        );
        assert!(trigger_permissions(Some(&invalid_rule)).is_err());
    }
}

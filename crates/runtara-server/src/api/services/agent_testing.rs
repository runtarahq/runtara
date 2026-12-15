//! Agent Testing Service
//!
//! Business logic for testing agents. Every call is placed on a runner, as a
//! guest with no run behind it ([`crate::agent_test_placed`]); no agent's
//! code runs in this process.

use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tracing::info;

use opentelemetry::KeyValue;

use crate::observability::metrics;

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub enum ServiceError {
    NotEnabled,
    RateLimitExceeded(Duration),
    AgentNotFound(String),
    ExecutionError(String),
    ConnectionNotFound(String),
    DatabaseError(String),
}

impl std::fmt::Display for ServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ServiceError::NotEnabled => write!(f, "Agent testing is not enabled"),
            ServiceError::RateLimitExceeded(wait_time) => {
                write!(
                    f,
                    "Rate limit exceeded. Wait {:.2}s",
                    wait_time.as_secs_f64()
                )
            }
            ServiceError::AgentNotFound(msg) => write!(f, "Agent not found: {}", msg),
            ServiceError::ExecutionError(msg) => write!(f, "Execution error: {}", msg),
            ServiceError::ConnectionNotFound(msg) => write!(f, "Connection not found: {}", msg),
            ServiceError::DatabaseError(msg) => write!(f, "Database error: {}", msg),
        }
    }
}

/// Rate limiter that enforces 1 request per second per agent
#[derive(Clone)]
struct RateLimiter {
    last_calls: Arc<Mutex<HashMap<String, Instant>>>,
}

impl RateLimiter {
    fn new() -> Self {
        Self {
            last_calls: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Check if the rate limit allows this request
    /// Returns Ok(()) if allowed, Err(Duration) with wait time if not
    fn check_rate_limit(&self, agent: &str, capability: &str) -> Result<(), Duration> {
        let key = format!("{}:{}", agent, capability);
        let mut calls = self.last_calls.lock().unwrap();

        if let Some(last_call) = calls.get(&key) {
            let elapsed = last_call.elapsed();
            if elapsed < Duration::from_secs(1) {
                let wait_time = Duration::from_secs(1) - elapsed;
                return Err(wait_time);
            }
        }

        calls.insert(key, Instant::now());
        Ok(())
    }
}

/// Response from agent test execution
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct TestResult {
    pub success: bool,
    pub output: Option<Value>,
    pub error: Option<String>,
    pub execution_time_ms: f64,
    pub max_memory_mb: Option<f64>,
    /// Which engine actually executed this call. Surfaces in the response so
    /// CI A/B harnesses can confirm routing.
    pub engine: ActiveEngine,
}

/// The engine actually used for a given call. Only one exists: a runner;
/// kept as an enum so the surfaces and telemetry stay stable.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, utoipa::ToSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum ActiveEngine {
    /// On a runner, as a guest with no run behind it.
    Executor,
}

/// Agent testing service. Places every call on a runner.
#[derive(Clone)]
pub struct AgentTestingService {
    enabled: bool,
    rate_limiter: RateLimiter,
    /// The agents there are, for a test that is placed on an executor: what
    /// its call is compiled against.
    agent_catalog: Option<Arc<runtara_dsl::agent_meta::AgentCatalog>>,
}

impl AgentTestingService {
    /// Create a new agent testing service.
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            rate_limiter: RateLimiter::new(),
            agent_catalog: None,
        }
    }

    /// With the agents there are.
    pub fn with_agent_catalog(
        mut self,
        catalog: Arc<runtara_dsl::agent_meta::AgentCatalog>,
    ) -> Self {
        self.agent_catalog = Some(catalog);
        self
    }

    /// Check if agent testing is enabled
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Execute an agent with the given input.
    ///
    /// # Arguments
    /// * `tenant_id` - The tenant identifier
    /// * `agent_name` - The agent module name (e.g., "utils", "http")
    /// * `capability_id` - The capability ID (e.g., "http-request", "hash")
    /// * `input` - The agent-specific input as JSON
    /// * `connection_id` - Optional connection ID for agents requiring credentials
    pub async fn test_agent(
        &self,
        tenant_id: &str,
        agent_name: &str,
        capability_id: &str,
        input: Value,
        connection_id: Option<String>,
        permissions: Option<runtara_dsl::run_permissions::RunPermissions>,
    ) -> Result<TestResult, ServiceError> {
        if !self.enabled {
            return Err(ServiceError::NotEnabled);
        }

        if let Err(wait_time) = self
            .rate_limiter
            .check_rate_limit(agent_name, capability_id)
        {
            return Err(ServiceError::RateLimitExceeded(wait_time));
        }

        let active = ActiveEngine::Executor;
        info!(
            tenant_id = %tenant_id,
            agent = %agent_name,
            capability = %capability_id,
            engine = ?active,
            "Executing agent test"
        );

        let result = self
            .run_on_an_executor(
                tenant_id,
                agent_name,
                capability_id,
                input,
                connection_id,
                permissions,
            )
            .await;

        // Telemetry: count + duration histogram, labeled by
        // engine/agent/capability.
        if let Some(m) = metrics() {
            let engine_label = match active {
                ActiveEngine::Executor => "executor",
            };
            let attrs = [
                KeyValue::new("engine", engine_label),
                KeyValue::new("agent", agent_name.to_string()),
                KeyValue::new("capability", capability_id.to_string()),
                KeyValue::new("tenant_id", tenant_id.to_string()),
            ];
            m.agent_test_total.add(1, &attrs);
            match &result {
                Ok(r) => {
                    m.agent_test_duration
                        .record(r.execution_time_ms / 1000.0, &attrs);
                    if !r.success {
                        m.agent_test_failed.add(1, &attrs);
                    }
                }
                Err(_) => {
                    m.agent_test_failed.add(1, &attrs);
                }
            }
        }

        result
    }

    /// The call on an executor, as a guest with no run behind it
    /// ([`crate::agent_test_placed`]).
    async fn run_on_an_executor(
        &self,
        tenant_id: &str,
        agent_name: &str,
        capability_id: &str,
        input: Value,
        connection_id: Option<String>,
        permissions: Option<runtara_dsl::run_permissions::RunPermissions>,
    ) -> Result<TestResult, ServiceError> {
        // The tenant's published workflow-agents are agents it may test.
        let base = self.agent_catalog.clone().unwrap_or_default();
        let catalog = crate::workflow_agents::catalog_with_workflow_agents(&base, tenant_id);
        if catalog.capability(agent_name, capability_id).is_none() {
            return Err(ServiceError::AgentNotFound(format!(
                "agent `{agent_name}` has no capability `{capability_id}`"
            )));
        }
        let started = Instant::now();
        let tested = crate::agent_test_placed::test(
            tenant_id,
            agent_name,
            capability_id,
            input,
            connection_id,
            catalog,
            permissions,
        )
        .await
        .map_err(|error| ServiceError::ExecutionError(format!("Executor: {error}")))?;
        let (success, output, error) = match tested {
            crate::agent_test_placed::Tested::Returned(output) => (true, Some(output), None),
            crate::agent_test_placed::Tested::Failed(error) => (false, None, Some(error)),
        };
        Ok(TestResult {
            success,
            output,
            error,
            execution_time_ms: started.elapsed().as_secs_f64() * 1000.0,
            max_memory_mb: None,
            engine: ActiveEngine::Executor,
        })
    }
}

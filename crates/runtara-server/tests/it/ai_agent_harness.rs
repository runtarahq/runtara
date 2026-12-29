// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Black-box integration tests for AI Agent Harness Items 1–6:
//! 1. Workflow `slug` & `publishedAgent` DTO enrichment + `409 WORKFLOW_AGENT_PUBLISHED` guard
//! 2. `GET .../steps` with `expandScopes=true` vs `false`, nested `parentScopeId`, filtered
//!    queries, and `workflow_log` merging
//! 3. `ApiDoc` + `GET /api/runtime/metadata/llm-models` plain JSON contract
//! 4. `EMAIL` & `APPLICATION` triggers propagating `configuration.permissions` and failing closed
//! 5. `GET /api/runtime/templates` authz (`WorkflowRead`) + `StarterTemplatesResponse`
//! 6. `GET /api/runtime/spaces/{spaceId}/ai-usage` authz (`InvocationHistoryRead`), cut/workflow
//!    filtering, and `instance_ai_usage` integration against `runtime_db`
//!
//! Requires `--features db-integration-tests`, `TEST_RUNTARA_SERVER_DATABASE_URL`, and
//! `TEST_RUNTARA_DATABASE_URL`.

use std::sync::Arc;

use async_trait::async_trait;
use axum::{
    Router,
    body::Body,
    extract::FromRef,
    http::{Method, Request, StatusCode},
    middleware::{Next, from_fn},
    response::Response,
    routing::{get, post, put},
};
use chrono::Utc;
use futures::{FutureExt, future::BoxFuture};
use runtara_dsl::agent_meta::{
    AgentCatalog, AgentInfo, CapabilityInfo, FieldTypeInfo, WorkflowRunTarget,
};
use runtara_environment::ai_usage::materialize_instance_ai_usage;
use runtara_environment::{handlers::EnvironmentHandlerState, runner::MockRunner};
use runtara_server::api::dto::spaces::{CreateDimensionRequest, CreateSpaceRequest};
use runtara_server::api::dto::triggers::{
    CreateInvocationTriggerRequest, InvocationTrigger, TriggerType,
};
use runtara_server::api::repositories::spaces::SpaceRepository;
use runtara_server::api::repositories::triggers::TriggerRepository;
use runtara_server::api::repositories::workflows::WorkflowRepository;
use runtara_server::api::services::spaces::SpaceService;
use runtara_server::api::services::webhook_verification::{Received, WebhookCheck};
use runtara_server::api::services::workflows::WorkflowService;
use runtara_server::auth::{AuthContext, AuthMethod};
use runtara_server::authz::{ApiKeyScope, Permission, PermissionSet, Role};
use runtara_server::engine::{Engine, LocalEngine};
use runtara_server::middleware::authorization::authorize;
use runtara_server::product_events::ProductEventSink;
use runtara_server::runtime_client::{RuntimeClient, RuntimeClientConfig};
use runtara_server::server::ApiDoc;
use runtara_server::valkey::live_bus::LiveEventBus;
use runtara_server::workers::execution_engine::ExecutionEngine;
use runtara_server::workflow_agents;
use runtara_store_postgres::PostgresPersistence;
use runtara_store_postgres::tenant_scope::scoped;
use runtara_store_postgres::test_db::TestDatabase;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use utoipa::OpenApi;
use uuid::Uuid;

use crate::support::init_config;

#[derive(Clone)]
struct TestAppState {
    pool: PgPool,
    engine: Arc<dyn Engine>,
    agent_catalog: Arc<AgentCatalog>,
    live_bus: Arc<LiveEventBus>,
    webhook_check: Arc<dyn WebhookCheck>,
}

impl FromRef<TestAppState> for PgPool {
    fn from_ref(s: &TestAppState) -> Self {
        s.pool.clone()
    }
}

impl FromRef<TestAppState> for Arc<dyn Engine> {
    fn from_ref(s: &TestAppState) -> Self {
        s.engine.clone()
    }
}

impl FromRef<TestAppState> for Arc<AgentCatalog> {
    fn from_ref(s: &TestAppState) -> Self {
        s.agent_catalog.clone()
    }
}

impl FromRef<TestAppState> for Arc<LiveEventBus> {
    fn from_ref(s: &TestAppState) -> Self {
        s.live_bus.clone()
    }
}

impl FromRef<TestAppState> for Arc<dyn WebhookCheck> {
    fn from_ref(s: &TestAppState) -> Self {
        s.webhook_check.clone()
    }
}

struct NoopWebhookCheck;

#[async_trait]
impl WebhookCheck for NoopWebhookCheck {
    async fn check(
        &self,
        _trigger: &InvocationTrigger,
        _tenant_id: &str,
        _received: Received<'_>,
    ) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
}

struct Harness {
    server_pool: PgPool,
    runtime_pool: PgPool,
    engine: Arc<dyn Engine>,
    _server_db: TestDatabase,
    _runtime_db: TestDatabase,
}

impl Harness {
    async fn new() -> Self {
        init_config();
        let server_db = runtara_server::test_db::server_db().await;
        let runtime_db = runtara_server::test_db::runtime_db().await;
        let server_pool = server_db.pool.clone();
        let runtime_pool = runtime_db.pool.clone();

        let persistence = Arc::new(PostgresPersistence::new(runtime_pool.clone()));
        let env_state = Arc::new(EnvironmentHandlerState::new(
            runtime_pool.clone(),
            persistence,
            Arc::new(MockRunner::new()),
            std::env::temp_dir(),
        ));
        let runtime_client = Arc::new(RuntimeClient::new(
            env_state,
            RuntimeClientConfig::new(Default::default()),
        ));
        let (tx, _rx) = tokio::sync::mpsc::channel(32);
        let executions = Arc::new(ExecutionEngine::new(
            server_pool.clone(),
            Arc::new(WorkflowRepository::new(server_pool.clone())),
            Some(runtime_client.clone()),
            None,
            ProductEventSink::new(tx),
        ));
        let engine: Arc<dyn Engine> = Arc::new(LocalEngine::new(
            Some(runtime_client),
            executions,
            server_pool.clone(),
        ));

        Self {
            server_pool,
            runtime_pool,
            engine,
            _server_db: server_db,
            _runtime_db: runtime_db,
        }
    }

    fn state(&self) -> TestAppState {
        TestAppState {
            pool: self.server_pool.clone(),
            engine: self.engine.clone(),
            agent_catalog: Arc::new(AgentCatalog::from_agents(Vec::new())),
            live_bus: LiveEventBus::new(None),
            webhook_check: Arc::new(NoopWebhookCheck),
        }
    }
}

fn inject_auth(
    tenant: String,
    role: Option<Role>,
    scope: ApiKeyScope,
) -> impl Clone + Send + Sync + 'static + Fn(axum::extract::Request, Next) -> BoxFuture<'static, Response>
{
    move |mut req: axum::extract::Request, next: Next| {
        let mut ctx = AuthContext::new(tenant.clone(), "u_it_tester".into(), AuthMethod::ApiKey);
        ctx.name = Some("IT Tester".into());
        ctx.role = role;
        ctx.api_key_scope = scope;
        async move {
            req.extensions_mut().insert(ctx);
            next.run(req).await
        }
        .boxed()
    }
}

async fn send_json(
    app: &Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let builder = Request::builder().method(method).uri(uri);
    let req = match body {
        Some(v) => builder
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&v).unwrap()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let parsed = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, parsed)
}

fn owner_auth(tenant: &str) -> AuthContext {
    let mut auth = AuthContext::new(tenant.to_string(), "u_owner".to_string(), AuthMethod::Jwt);
    auth.name = Some("Ada Lovelace".to_string());
    auth.role = Some(Role::Owner);
    auth
}

fn make_published_agent_info(slug: &str, workflow_id: &str, version: u32) -> AgentInfo {
    let obj_type = FieldTypeInfo {
        type_name: "object".to_string(),
        format: None,
        display_name: None,
        description: None,
        fields: None,
        items: None,
        nullable: false,
        type_ref: None,
        definitions: None,
    };
    AgentInfo {
        id: slug.to_string(),
        name: format!("Agent {slug}"),
        description: "Test published agent".to_string(),
        has_side_effects: true,
        supports_connections: false,
        integration_ids: Vec::new(),
        capabilities: vec![CapabilityInfo {
            id: "run".to_string(),
            name: "Run".to_string(),
            display_name: None,
            description: None,
            summary: None,
            input_type: "object".to_string(),
            inputs: Vec::new(),
            output: obj_type,
            has_side_effects: true,
            is_idempotent: false,
            rate_limited: false,
            // Tenant workflow-agents cannot set host-enforced `suspends: true`
            suspends: false,
            known_errors: Vec::new(),
            tags: vec!["workflow-agent".to_string()],
            workflow_run: Some(WorkflowRunTarget {
                workflow_id: workflow_id.to_string(),
                version,
                parks: true,
            }),
        }],
    }
}

#[tokio::test]
async fn item1_published_agent_dto_and_slug_mutation_guard() {
    let h = Harness::new().await;
    let tenant = format!("it-item1-{}", Uuid::new_v4().simple());
    let auth = owner_auth(&tenant);

    let space_svc = SpaceService::new(SpaceRepository::new(h.server_pool.clone()));
    let ws = scoped(tenant.clone(), space_svc.get_workspace(&tenant, &auth))
        .await
        .expect("provision workspace");

    let wf_svc = WorkflowService::new(
        Arc::new(WorkflowRepository::new(h.server_pool.clone())),
        h.engine.clone(),
        Arc::new(AgentCatalog::from_agents(Vec::new())),
    );
    let slug = "order-triage";
    let created_wf = wf_svc
        .create_workflow(
            &tenant,
            "Order Triage".to_string(),
            "Triage incoming orders".to_string(),
            None,
            "u_owner",
            Some(slug.to_string()),
            Some(ws.top_space_id.clone()),
            Vec::new(),
            None,
            None,
        )
        .await
        .expect("create workflow");
    let wf_id = created_wf.id;

    // Stage a workflow-agent targeting `wf_id` at version 2.
    let tmp = tempfile::tempdir().unwrap();
    let wasm_path = tmp.path().join("agent.wasm");
    std::fs::write(&wasm_path, b"\0asm\x01\0\0\0").unwrap();
    let info = make_published_agent_info(slug, &wf_id, 2);
    workflow_agents::stage(&tenant, slug, &wasm_path, &info)
        .await
        .expect("stage agent");
    let staged_now = workflow_agents::staged_tenant_agents(&tenant);
    assert_eq!(
        staged_now.len(),
        1,
        "staged_tenant_agents must see the staged agent in {:?}",
        workflow_agents::staging_dir(&tenant)
    );

    let app = Router::new()
        .route(
            "/api/runtime/workflows",
            get(runtara_server::api::handlers::workflows::list_workflows_handler),
        )
        .route(
            "/api/runtime/workflows/{id}",
            get(runtara_server::api::handlers::workflows::get_workflow_handler),
        )
        .route(
            "/api/runtime/workflows/{id}/slug",
            put(runtara_server::api::handlers::workflows::update_workflow_slug_handler),
        )
        .route(
            "/api/runtime/spaces/{spaceId}/overview",
            get(runtara_server::api::handlers::spaces::get_space_overview),
        )
        .route_layer(from_fn(authorize()))
        .route_layer(from_fn(inject_auth(
            tenant.clone(),
            Some(Role::Owner),
            ApiKeyScope::Full,
        )))
        .with_state(h.state());

    // 1. WorkflowDto (get + list) and WorkflowSummary (overview) carry slug & publishedAgent.
    let (st, get_body) = send_json(
        &app,
        Method::GET,
        &format!("/api/runtime/workflows/{wf_id}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{get_body}");
    assert_eq!(get_body["data"]["slug"], json!(slug));
    assert_eq!(
        get_body["data"]["publishedAgent"],
        json!({ "slug": slug, "version": 2 })
    );

    let (st, list_body) = send_json(&app, Method::GET, "/api/runtime/workflows", None).await;
    assert_eq!(st, StatusCode::OK, "{list_body}");
    assert_eq!(
        list_body["data"]["content"][0]["publishedAgent"],
        json!({ "slug": slug, "version": 2 })
    );

    let (st, ov_body) = send_json(
        &app,
        Method::GET,
        &format!("/api/runtime/spaces/{}/overview", ws.top_space_id),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{ov_body}");
    let summary = &ov_body["data"]["workflows"][0];
    assert_eq!(summary["slug"], json!(slug));
    assert_eq!(
        summary["publishedAgent"],
        json!({ "slug": slug, "version": 2 })
    );

    // 2. Changing slug to a different value while published fails with 409 WORKFLOW_AGENT_PUBLISHED.
    let (st, conflict_body) = send_json(
        &app,
        Method::PUT,
        &format!("/api/runtime/workflows/{wf_id}/slug"),
        Some(json!({ "slug": "renamed-triage" })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{conflict_body}");
    assert_eq!(conflict_body["code"], json!("WORKFLOW_AGENT_PUBLISHED"));

    // Updating slug to the current slug is a no-op (200 OK).
    let (st, noop_body) = send_json(
        &app,
        Method::PUT,
        &format!("/api/runtime/workflows/{wf_id}/slug"),
        Some(json!({ "slug": slug })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{noop_body}");

    // 3. After unstaging, publishedAgent becomes null and slug update succeeds.
    workflow_agents::unstage(&tenant, slug).await.unwrap();
    let _ = std::fs::remove_dir_all(workflow_agents::staging_dir(&tenant));

    let (st, after_unstage) = send_json(
        &app,
        Method::GET,
        &format!("/api/runtime/workflows/{wf_id}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{after_unstage}");
    assert_eq!(after_unstage["data"]["publishedAgent"], Value::Null);

    let (st, renamed_body) = send_json(
        &app,
        Method::PUT,
        &format!("/api/runtime/workflows/{wf_id}/slug"),
        Some(json!({ "slug": "renamed-triage" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{renamed_body}");
    assert_eq!(renamed_body["data"]["slug"], json!("renamed-triage"));
}

#[tokio::test]
async fn item2_expanded_loop_steps_and_filtered_queries() {
    let h = Harness::new().await;
    let tenant = format!("it-item2-{}", Uuid::new_v4().simple());
    let wf_id = Uuid::new_v4().to_string();
    let inst_id = Uuid::new_v4().to_string();
    let image_id = Uuid::new_v4().to_string();

    // Seed workflow row in server_db.
    let wf_repo = WorkflowRepository::new(h.server_pool.clone());
    wf_repo
        .create(&tenant, &wf_id, Some("u_owner"), "loop-agent", "/")
        .await
        .expect("create workflow");

    // Seed compiled lispModule image, instance, scope_enter, step_debug_start/end, and workflow_log in runtime_db.
    let image_meta = json!({
        "workflow": {
            "lispModule": {
                "steps": [
                    {
                        "stepId": "turns",
                        "kind": "Loop",
                        "name": "Agent loop",
                        "path": [],
                        "named": true,
                        "effect": null
                    },
                    {
                        "stepId": "turn",
                        "kind": "Agent",
                        "name": "Chat turn",
                        "path": ["turns"],
                        "parent": 0,
                        "named": true,
                        "effect": "ai-tools/chat-turn"
                    },
                    {
                        "stepId": "dispatch",
                        "kind": "Each",
                        "name": "Dispatch tools",
                        "path": ["turns"],
                        "parent": 0,
                        "named": true,
                        "effect": null
                    },
                    {
                        "stepId": "tool-start",
                        "kind": "Agent",
                        "name": "Run tool",
                        "path": ["turns", "dispatch"],
                        "parent": 2,
                        "named": true,
                        "effect": "mcp/call-tool"
                    },
                    {
                        "stepId": "progress",
                        "kind": "Log",
                        "name": "Log progress",
                        "path": ["turns"],
                        "parent": 0,
                        "named": true,
                        "effect": null
                    },
                    {
                        "stepId": "unused_branch",
                        "kind": "Agent",
                        "name": "Unused branch",
                        "path": ["turns"],
                        "parent": 0,
                        "named": true,
                        "effect": "http/http-request"
                    }
                ],
                "sites": []
            }
        }
    });
    sqlx::query(
        "INSERT INTO images (image_id, tenant_id, name, description, binary_path, metadata) \
         VALUES ($1, $2, $3, 'Loop agent', '/bin/true', $4)",
    )
    .bind(&image_id)
    .bind(&tenant)
    .bind(format!("{wf_id}:1"))
    .bind(&image_meta)
    .execute(&h.runtime_pool)
    .await
    .unwrap();

    let base = Utc::now() - chrono::Duration::seconds(30);
    let ts = |s: i64| base + chrono::Duration::seconds(s);
    sqlx::query(
        "INSERT INTO instances (instance_id, tenant_id, status, created_at, started_at, finished_at) \
         VALUES ($1, $2, 'completed'::instance_status, $3, $3, $4)",
    )
    .bind(&inst_id)
    .bind(&tenant)
    .bind(ts(0))
    .bind(ts(10))
    .execute(&h.runtime_pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO instance_images (instance_id, image_id, tenant_id) VALUES ($1, $2, $3)",
    )
    .bind(&inst_id)
    .bind(&image_id)
    .bind(&tenant)
    .execute(&h.runtime_pool)
    .await
    .unwrap();

    let insert_ev = |subtype: &'static str, payload: Value, at_s: i64| {
        let pool = h.runtime_pool.clone();
        let iid = inst_id.clone();
        async move {
            sqlx::query(
                "INSERT INTO instance_events (instance_id, event_type, subtype, payload, created_at) \
                 VALUES ($1, 'custom', $2, $3, $4)",
            )
            .bind(&iid)
            .bind(subtype)
            .bind(serde_json::to_vec(&payload).unwrap())
            .bind(ts(at_s))
            .execute(&pool)
            .await
            .unwrap();
        }
    };

    // Scope enter events for turns~0, turns~0.dispatch~0, turns~1
    insert_ev("scope_enter", json!({"scope_id": "turns~0", "parent_scope_id": null, "step_id": "turns", "step_type": "While", "index": 0}), 1).await;
    insert_ev("scope_enter", json!({"scope_id": "turns~0.dispatch~0", "parent_scope_id": "turns~0", "step_id": "dispatch", "step_type": "Split", "index": 0}), 3).await;
    insert_ev("scope_enter", json!({"scope_id": "turns~1", "parent_scope_id": null, "step_id": "turns", "step_type": "While", "index": 1}), 6).await;

    // Root While "turns"
    insert_ev("step_debug_start", json!({"step_id": "turns", "step_name": "Agent loop", "step_type": "While", "launched_at_ms": ts(0).timestamp_millis()}), 0).await;
    insert_ev("step_debug_end", json!({"step_id": "turns", "step_name": "Agent loop", "step_type": "While", "outputs": {"done": true}, "launched_at_ms": ts(0).timestamp_millis(), "settled_at_ms": ts(9).timestamp_millis()}), 9).await;

    // Iteration 0: turn, dispatch, tool-start, workflow_log
    insert_ev("step_debug_start", json!({"step_id": "turn", "step_name": "Chat turn", "step_type": "Agent", "scope_id": "turns~0", "inputs": {"turn": 0}, "launched_at_ms": ts(1).timestamp_millis()}), 1).await;
    insert_ev("step_debug_end", json!({"step_id": "turn", "step_name": "Chat turn", "step_type": "Agent", "scope_id": "turns~0", "outputs": {"usage": {"prompt_tokens": 100}}, "launched_at_ms": ts(1).timestamp_millis(), "settled_at_ms": ts(2).timestamp_millis()}), 2).await;
    insert_ev("step_debug_start", json!({"step_id": "dispatch", "step_name": "Dispatch tools", "step_type": "Split", "scope_id": "turns~0", "launched_at_ms": ts(3).timestamp_millis()}), 3).await;
    insert_ev("step_debug_start", json!({"step_id": "tool-start", "step_name": "Run tool", "step_type": "Agent", "scope_id": "turns~0.dispatch~0", "parent_scope_id": "turns~0", "launched_at_ms": ts(4).timestamp_millis()}), 4).await;
    insert_ev("step_debug_end", json!({"step_id": "tool-start", "step_name": "Run tool", "step_type": "Agent", "scope_id": "turns~0.dispatch~0", "parent_scope_id": "turns~0", "outputs": {"ok": true}, "launched_at_ms": ts(4).timestamp_millis(), "settled_at_ms": ts(5).timestamp_millis()}), 5).await;
    insert_ev("step_debug_end", json!({"step_id": "dispatch", "step_name": "Dispatch tools", "step_type": "Split", "scope_id": "turns~0", "outputs": ["ok"], "launched_at_ms": ts(3).timestamp_millis(), "settled_at_ms": ts(5).timestamp_millis()}), 5).await;
    insert_ev("workflow_log", json!({"step_id": "progress", "step_name": "Log progress", "scope_id": "turns~0", "level": "info", "message": "turn 0 done"}), 5).await;

    // Iteration 1: turn
    insert_ev("step_debug_start", json!({"step_id": "turn", "step_name": "Chat turn", "step_type": "Agent", "scope_id": "turns~1", "inputs": {"turn": 1}, "launched_at_ms": ts(6).timestamp_millis()}), 6).await;
    insert_ev("step_debug_end", json!({"step_id": "turn", "step_name": "Chat turn", "step_type": "Agent", "scope_id": "turns~1", "outputs": {"usage": {"prompt_tokens": 200}}, "launched_at_ms": ts(6).timestamp_millis(), "settled_at_ms": ts(8).timestamp_millis()}), 8).await;

    let app = Router::new()
        .route(
            "/api/runtime/workflows/{workflowId}/instances/{instanceId}/steps",
            get(runtara_server::api::handlers::step_summaries::get_step_summaries),
        )
        .route_layer(from_fn(authorize()))
        .route_layer(from_fn(inject_auth(
            tenant.clone(),
            Some(Role::Viewer),
            ApiKeyScope::ReadOnly,
        )))
        .with_state(h.state());

    // 1. Default collapsed view (`expandScopes` omitted): unique static stepIds + childScopeIds on `turns`.
    let (st, collapsed) = send_json(
        &app,
        Method::GET,
        &format!("/api/runtime/workflows/{wf_id}/instances/{inst_id}/steps"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{collapsed}");
    let collapsed_steps = collapsed["data"]["steps"].as_array().unwrap();
    let turns_row = collapsed_steps
        .iter()
        .find(|s| s["stepId"] == "turns")
        .expect("turns row");
    assert_eq!(turns_row["childScopeIds"], json!(["turns~0", "turns~1"]));
    assert_eq!(
        collapsed_steps
            .iter()
            .filter(|s| s["stepId"] == "turn")
            .count(),
        1,
        "collapsed mode keeps one row per static stepId"
    );

    // 2. Expanded view (`expandScopes=true`): per-iteration steps + parentScopeId + merged workflow_log, omits unused_branch.
    let (st, expanded) = send_json(
        &app,
        Method::GET,
        &format!("/api/runtime/workflows/{wf_id}/instances/{inst_id}/steps?expandScopes=true"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{expanded}");
    let exp_steps = expanded["data"]["steps"].as_array().unwrap();
    assert!(
        !exp_steps.iter().any(|s| s["stepId"] == "unused_branch"),
        "unexecuted inner branches must be omitted in expanded iterations"
    );

    let turn_rows: Vec<&Value> = exp_steps.iter().filter(|s| s["stepId"] == "turn").collect();
    assert_eq!(turn_rows.len(), 2);
    assert_eq!(turn_rows[0]["scopeId"], json!("turns~0"));
    assert_eq!(turn_rows[0]["iterationIndex"], json!(0));
    assert_eq!(turn_rows[0]["effect"], json!("ai-tools/chat-turn"));
    assert_eq!(turn_rows[0]["named"], json!(true));
    assert!(turn_rows[0]["launchedAtMs"].is_i64());
    assert!(turn_rows[0]["settledAtMs"].is_i64());
    assert_eq!(turn_rows[1]["scopeId"], json!("turns~1"));
    assert_eq!(turn_rows[1]["iterationIndex"], json!(1));

    let nested_tool = exp_steps
        .iter()
        .find(|s| s["stepId"] == "tool-start")
        .expect("nested tool-start row");
    assert_eq!(nested_tool["scopeId"], json!("turns~0.dispatch~0"));
    assert_eq!(nested_tool["parentScopeId"], json!("turns~0"));

    let log_row = exp_steps
        .iter()
        .find(|s| s["stepId"] == "progress" && s["scopeId"] == "turns~0")
        .expect("merged workflow_log row");
    assert_eq!(log_row["status"], json!("completed"));

    // 3. Filtered queries: `scopeId` triggers expansion automatically, `status=completed` excludes `not_run`, `sortOrder` honored.
    let (st, scoped_res) = send_json(
        &app,
        Method::GET,
        &format!(
            "/api/runtime/workflows/{wf_id}/instances/{inst_id}/steps?scopeId=turns~0&status=completed&sortOrder=asc"
        ),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{scoped_res}");
    let filtered = scoped_res["data"]["steps"].as_array().unwrap();
    assert_eq!(filtered.len(), 3, "turn, dispatch, progress in turns~0");
    assert_eq!(scoped_res["data"]["totalCount"], json!(3));
    assert!(
        filtered
            .iter()
            .all(|s| s["scopeId"] == "turns~0" && s["status"] == "completed")
    );

    let (st, desc_res) = send_json(
        &app,
        Method::GET,
        &format!(
            "/api/runtime/workflows/{wf_id}/instances/{inst_id}/steps?scopeId=turns~0&status=completed&sortOrder=desc"
        ),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{desc_res}");
    let desc_ids: Vec<&str> = desc_res["data"]["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["stepId"].as_str().unwrap())
        .collect();
    let asc_ids: Vec<&str> = filtered
        .iter()
        .map(|s| s["stepId"].as_str().unwrap())
        .collect();
    let mut rev = asc_ids.clone();
    rev.reverse();
    assert_eq!(desc_ids, rev);
}

#[tokio::test]
async fn item3_llm_models_openapi_and_plain_json_contract() {
    let spec = ApiDoc::openapi();
    let paths = serde_json::to_value(&spec.paths).unwrap();
    assert!(
        paths.get("/api/runtime/metadata/llm-models").is_some(),
        "OpenAPI must register /api/runtime/metadata/llm-models"
    );
    let schemas = spec
        .components
        .as_ref()
        .expect("components")
        .schemas
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    for expected in [
        "LlmModelInfo",
        "LlmModelsCatalogResponse",
        "LlmModelsErrorResponse",
    ] {
        assert!(
            schemas.iter().any(|s| s == expected),
            "missing schema {expected} in {schemas:?}"
        );
    }

    let app = Router::new().route(
        "/api/runtime/metadata/llm-models",
        get(runtara_server::api::metadata::get_llm_models_handler),
    );

    let (st, ok_body) = send_json(
        &app,
        Method::GET,
        "/api/runtime/metadata/llm-models?provider=anthropic",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{ok_body}");
    // Plain JSON contract (not wrapped in ApiResponse { success, data }).
    assert!(ok_body.get("success").is_none());
    assert!(ok_body.get("data").is_none());
    assert!(ok_body["models"].is_array());
    assert!(!ok_body["models"].as_array().unwrap().is_empty());
    assert!(ok_body["source"].is_string());

    let (st, err_body) = send_json(
        &app,
        Method::GET,
        "/api/runtime/metadata/llm-models?provider=unknown-provider",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{err_body}");
    assert!(err_body["error"].is_string());
    assert_eq!(err_body["models"], json!([]));
}

#[tokio::test]
async fn item4_email_and_application_trigger_permissions_outbox() {
    let h = Harness::new().await;
    // capture_http_event checks `config::is_served_tenant(...)`, which is "test-tenant" from support::init_config().
    let tenant = "test-tenant";
    let wf_id = Uuid::new_v4().to_string();
    WorkflowRepository::new(h.server_pool.clone())
        .create(
            tenant,
            &wf_id,
            Some("u_owner"),
            &format!("trig-perm-{}", Uuid::new_v4().simple()),
            "/",
        )
        .await
        .expect("create workflow");

    let trig_repo = TriggerRepository::new(h.server_pool.clone());
    let valid_perms = json!({
        "connections": "declared",
        "publicHttp": "none",
        "reads": "lineage"
    });
    let invalid_perms = json!({
        "publicHttp": { "allowHosts": ["https://bad-host/path"] }
    });

    let mut created_ids = Vec::new();
    for (ttype, perms) in [
        (TriggerType::Email, valid_perms.clone()),
        (TriggerType::Application, valid_perms.clone()),
        (TriggerType::Email, invalid_perms.clone()),
        (TriggerType::Application, invalid_perms.clone()),
    ] {
        let row = trig_repo
            .create(
                &CreateInvocationTriggerRequest {
                    workflow_id: wf_id.clone(),
                    trigger_type: ttype,
                    active: true,
                    configuration: Some(json!({ "permissions": perms })),
                    remote_tenant_id: None,
                    single_instance: false,
                    name: Some("perm test".to_string()),
                    app: None,
                    space_id: None,
                    tags: None,
                },
                Some(tenant),
                Some("u_owner"),
            )
            .await
            .expect("seed trigger");
        created_ids.push(row.id);
    }
    let [email_ok, app_ok, email_bad, app_bad] = created_ids.as_slice() else {
        unreachable!();
    };

    let app = Router::new()
        .route(
            "/api/events/{trigger_id}/{action}",
            post(runtara_server::api::handlers::events::capture_http_event),
        )
        .with_state(h.state());

    // Valid EMAIL and APPLICATION triggers enqueue execution_outbox rows with TriggerEvent.permissions set.
    for (tid, label) in [(email_ok, "email"), (app_ok, "application")] {
        let (st, body) = send_json(
            &app,
            Method::POST,
            &format!("/api/events/{tid}/receive"),
            Some(json!({ "source": label })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{label}: {body}");
        let instance_id = body["instance_id"].as_str().expect("instance_id");
        let payload: Value = sqlx::query_scalar(
            "SELECT r.trigger_event \
             FROM execution_requests r \
             JOIN execution_outbox o ON o.request_id = r.request_id \
             WHERE r.tenant_id = $1 AND r.instance_id = $2",
        )
        .bind(tenant)
        .bind(instance_id)
        .fetch_one(&h.server_pool)
        .await
        .expect("outbox row exists");
        assert!(
            payload.get("permissions").is_some() && !payload["permissions"].is_null(),
            "{label} outbox TriggerEvent must propagate permissions: {payload}"
        );
    }

    // Invalid permissions on EMAIL and APPLICATION triggers fail closed (500 INVALID_TRIGGER_PERMISSIONS) with 0 outbox rows.
    for (tid, label) in [(email_bad, "email"), (app_bad, "application")] {
        let before: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) \
             FROM execution_requests r \
             JOIN execution_outbox o ON o.request_id = r.request_id \
             WHERE r.tenant_id = $1 AND r.workflow_id = $2",
        )
        .bind(tenant)
        .bind(&wf_id)
        .fetch_one(&h.server_pool)
        .await
        .unwrap();

        let (st, body) = send_json(
            &app,
            Method::POST,
            &format!("/api/events/{tid}/receive"),
            Some(json!({ "source": label })),
        )
        .await;
        assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{label}: {body}");
        assert_eq!(
            body["error"],
            json!("INVALID_TRIGGER_PERMISSIONS"),
            "{body}"
        );

        let after: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) \
             FROM execution_requests r \
             JOIN execution_outbox o ON o.request_id = r.request_id \
             WHERE r.tenant_id = $1 AND r.workflow_id = $2",
        )
        .bind(tenant)
        .bind(&wf_id)
        .fetch_one(&h.server_pool)
        .await
        .unwrap();
        assert_eq!(
            after, before,
            "{label} invalid permissions must write 0 outbox rows"
        );
    }

    // Clean up test triggers from shared `test-tenant`.
    for tid in &created_ids {
        let _ = sqlx::query("DELETE FROM invocation_trigger WHERE id = $1")
            .bind(tid)
            .execute(&h.server_pool)
            .await;
    }
}

#[tokio::test]
async fn item5_starter_templates_endpoint_and_authz() {
    let spec = ApiDoc::openapi();
    let paths = serde_json::to_value(&spec.paths).unwrap();
    assert!(
        paths.get("/api/runtime/templates").is_some(),
        "OpenAPI must register /api/runtime/templates"
    );

    let tenant = format!("it-item5-{}", Uuid::new_v4().simple());
    let base_router = || {
        Router::new()
            .route(
                "/api/runtime/templates",
                get(runtara_server::api::handlers::onboarding::list_templates_handler),
            )
            .route_layer(from_fn(authorize()))
    };

    // Viewer has WorkflowRead -> 200 OK with canonical templates.
    let viewer_app = base_router().route_layer(from_fn(inject_auth(
        tenant.clone(),
        Some(Role::Viewer),
        ApiKeyScope::Full,
    )));
    let (st, body) = send_json(&viewer_app, Method::GET, "/api/runtime/templates", None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["success"], json!(true));
    let templates = body["data"]["templates"]
        .as_array()
        .expect("templates array");
    for required_id in ["ai-agent", "document-extraction-eval", "approval-tool"] {
        let t = templates
            .iter()
            .find(|t| t["id"] == required_id)
            .unwrap_or_else(|| panic!("missing starter template {required_id}"));
        assert!(
            !t["lispSource"].as_str().unwrap_or("").trim().is_empty(),
            "{required_id} must carry lispSource"
        );
    }

    // Restricted API key without WorkflowRead -> 403 API_KEY_SCOPE_DENIED.
    let only_exec = PermissionSet::from_permissions([Permission::WorkflowExecute]);
    let denied_app = base_router().route_layer(from_fn(inject_auth(
        tenant,
        Some(Role::Owner),
        ApiKeyScope::Restricted(only_exec),
    )));
    let (st, denied_body) =
        send_json(&denied_app, Method::GET, "/api/runtime/templates", None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{denied_body}");
    assert_eq!(denied_body["code"], json!("API_KEY_SCOPE_DENIED"));
}

#[tokio::test]
async fn item6_space_ai_usage_endpoint_and_authz() {
    let h = Harness::new().await;
    let tenant = format!("it-item6-{}", Uuid::new_v4().simple());
    let auth = owner_auth(&tenant);

    // Provision workspace + child space + cut dimension/value + 2 workflows.
    let space_svc = SpaceService::new(SpaceRepository::new(h.server_pool.clone()));
    let ws = scoped(tenant.clone(), space_svc.get_workspace(&tenant, &auth))
        .await
        .expect("workspace");
    let ops_space = scoped(
        tenant.clone(),
        space_svc.create_space(
            &tenant,
            CreateSpaceRequest {
                parent_id: ws.top_space_id.clone(),
                name: "Operations".into(),
                dimension_id: None,
                icon: None,
            },
        ),
    )
    .await
    .expect("ops space");
    let region_dim = scoped(
        tenant.clone(),
        space_svc.create_dimension(
            &tenant,
            CreateDimensionRequest {
                key: "region".into(),
                name: "Region".into(),
                noun: "region".into(),
                none_label: "Global".into(),
            },
        ),
    )
    .await
    .expect("region dimension");
    let eu_space = scoped(
        tenant.clone(),
        space_svc.create_space(
            &tenant,
            CreateSpaceRequest {
                parent_id: ws.top_space_id.clone(),
                name: "EU".into(),
                dimension_id: Some(region_dim.id.clone()),
                icon: None,
            },
        ),
    )
    .await
    .expect("EU cut space");

    let wf_repo = WorkflowRepository::new(h.server_pool.clone());
    let wf_eu = Uuid::new_v4().to_string();
    let wf_us = Uuid::new_v4().to_string();
    wf_repo
        .create_with_placement(
            &tenant,
            &wf_eu,
            Some("u_owner"),
            "ops-eu-agent",
            "/",
            Some(&ops_space.id),
            std::slice::from_ref(&eu_space.id),
        )
        .await
        .unwrap();
    wf_repo
        .create_with_placement(
            &tenant,
            &wf_us,
            Some("u_owner"),
            "ops-us-agent",
            "/",
            Some(&ops_space.id),
            &[],
        )
        .await
        .unwrap();

    // Seed runtime_db instances + step_debug_end events and materialize instance_ai_usage.
    let now = Utc::now();
    for (wf_id, model, prompt_t, comp_t) in [
        (&wf_eu, "claude-sonnet-5-5", 1000_u64, 200_u64),
        (&wf_us, "gpt-5.4", 500_u64, 100_u64),
    ] {
        let img_id = Uuid::new_v4().to_string();
        let inst_id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO images (image_id, tenant_id, name, description, binary_path) \
             VALUES ($1, $2, $3, 'AI wf', '/bin/true')",
        )
        .bind(&img_id)
        .bind(&tenant)
        .bind(format!("{wf_id}:1"))
        .execute(&h.runtime_pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO instances (instance_id, tenant_id, status, created_at, started_at, finished_at) \
             VALUES ($1, $2, 'completed'::instance_status, $3, $3, $3)",
        )
        .bind(&inst_id)
        .bind(&tenant)
        .bind(now)
        .execute(&h.runtime_pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO instance_images (instance_id, image_id, tenant_id) VALUES ($1, $2, $3)",
        )
        .bind(&inst_id)
        .bind(&img_id)
        .bind(&tenant)
        .execute(&h.runtime_pool)
        .await
        .unwrap();
        let ev = json!({
            "step_id": "turn-1",
            "outputs": {
                "model": model,
                "usage": {
                    "prompt_tokens": prompt_t,
                    "completion_tokens": comp_t,
                    "cache_read_tokens": 0,
                    "cache_write_tokens": 0
                }
            }
        });
        sqlx::query(
            "INSERT INTO instance_events (instance_id, event_type, subtype, payload, created_at) \
             VALUES ($1, 'custom', 'step_debug_end', $2, $3)",
        )
        .bind(&inst_id)
        .bind(serde_json::to_vec(&ev).unwrap())
        .bind(now)
        .execute(&h.runtime_pool)
        .await
        .unwrap();

        materialize_instance_ai_usage(&h.runtime_pool, &tenant, &inst_id)
            .await
            .unwrap();
    }

    let make_app = |scope: ApiKeyScope| {
        Router::new()
            .route(
                "/api/runtime/spaces/{spaceId}/ai-usage",
                get(runtara_server::api::handlers::ai_usage::get_space_ai_usage),
            )
            .route_layer(from_fn(authorize()))
            .route_layer(from_fn(inject_auth(
                tenant.clone(),
                Some(Role::Viewer),
                scope,
            )))
            .with_state(h.state())
    };

    let viewer_app = make_app(ApiKeyScope::Full);

    // 1. Space-wide rollup covers both workflows.
    let (st, all_body) = send_json(
        &viewer_app,
        Method::GET,
        &format!("/api/runtime/spaces/{}/ai-usage", ops_space.id),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{all_body}");
    assert_eq!(all_body["data"]["totals"]["runsCount"], json!(2));
    assert_eq!(all_body["data"]["totals"]["calls"], json!(2));
    assert_eq!(all_body["data"]["totals"]["promptTokens"], json!(1500));
    assert_eq!(all_body["data"]["totals"]["completionTokens"], json!(300));
    assert_eq!(all_body["data"]["totals"]["totalTokens"], json!(1800));
    assert!(all_body["data"]["totals"]["estimatedCostUsd"].is_f64());

    // 2. Cut filter narrows to wf_eu only.
    let (st, eu_body) = send_json(
        &viewer_app,
        Method::GET,
        &format!(
            "/api/runtime/spaces/{}/ai-usage?cut={}",
            ops_space.id, eu_space.id
        ),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{eu_body}");
    assert_eq!(eu_body["data"]["totals"]["runsCount"], json!(1));
    assert_eq!(eu_body["data"]["totals"]["promptTokens"], json!(1000));
    assert_eq!(eu_body["data"]["byWorkflow"].as_array().unwrap().len(), 1);
    assert_eq!(eu_body["data"]["byWorkflow"][0]["workflowId"], json!(wf_eu));

    // 3. Unknown space returns 404.
    let (st, _) = send_json(
        &viewer_app,
        Method::GET,
        "/api/runtime/spaces/sp_does_not_exist/ai-usage",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // 4. Restricted API key without InvocationHistoryRead is denied 403.
    let only_wf_read = PermissionSet::from_permissions([Permission::WorkflowRead]);
    let denied_app = make_app(ApiKeyScope::Restricted(only_wf_read));
    let (st, denied_body) = send_json(
        &denied_app,
        Method::GET,
        &format!("/api/runtime/spaces/{}/ai-usage", ops_space.id),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{denied_body}");
    assert_eq!(denied_body["code"], json!("API_KEY_SCOPE_DENIED"));
}

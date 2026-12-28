//! HTTP handlers for Live SSE Stream & Topic Subscriptions (§3.8).

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    extract::{Extension, Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{
        IntoResponse, Json, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use chrono::Utc;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use tokio::sync::broadcast::error::RecvError;
use uuid::Uuid;

use crate::api::dto::common::{ApiResponse, ErrorResponse};
use crate::api::dto::live::{LiveStreamQuery, SetTopicsRequest, TopicsResponse};
use crate::api::repositories::spaces::SpaceRepository;
use crate::api::repositories::triggers::TriggerRepository;
use crate::api::services::spaces::SpaceService;
use crate::auth::{AuthContext, AuthMethod};
use crate::authz::{self, Access, Permission};
use crate::engine::Engine;
use crate::middleware::live_cursor::{format_cursor, set_live_cursor};
use crate::middleware::tenant_auth::OrgId;
use crate::shutdown::ShutdownSignal;
use crate::valkey::live_bus::{
    LiveBusError, LiveEventBus, ParsedTopic, parse_cursor, parse_topic,
    render_event_for_subscriber, scope_key,
};

struct StreamDisconnectGuard {
    bus: Arc<LiveEventBus>,
    tenant_id: String,
    owner_key: String,
    client_id: String,
    gen_id: Uuid,
}

/// Bounded sequence-number deduplication window for SSE delivery.
///
/// Tracks a contiguous delivered `watermark` plus a bounded `BTreeSet` of
/// out-of-order sequences received above `watermark`. Genuinely already-seen
/// sequences are dropped while out-of-order arrivals above `watermark` (e.g.
/// cross-process Valkey Pub/Sub racing local publish, or replay-vs-live overlap)
/// are never dropped.
#[derive(Debug, Clone)]
struct SeenSeqWindow {
    watermark: u64,
    ahead: BTreeSet<u64>,
    max_ahead: usize,
}

impl SeenSeqWindow {
    const DEFAULT_MAX_AHEAD: usize = 4096;

    fn new(initial_watermark: u64) -> Self {
        Self::with_max_ahead(initial_watermark, Self::DEFAULT_MAX_AHEAD)
    }

    fn with_max_ahead(initial_watermark: u64, max_ahead: usize) -> Self {
        Self {
            watermark: initial_watermark,
            ahead: BTreeSet::new(),
            max_ahead: max_ahead.max(1),
        }
    }

    fn mark_seen(&mut self, seq: u64) -> bool {
        if seq <= self.watermark || self.ahead.contains(&seq) {
            return false;
        }
        if seq == self.watermark + 1 {
            self.watermark = seq;
            while self.ahead.remove(&(self.watermark + 1)) {
                self.watermark += 1;
            }
            return true;
        }
        self.ahead.insert(seq);
        while self.ahead.len() > self.max_ahead {
            if let Some(oldest) = self.ahead.pop_first() {
                if oldest > self.watermark {
                    self.watermark = oldest;
                }
                while self.ahead.remove(&(self.watermark + 1)) {
                    self.watermark += 1;
                }
            }
        }
        true
    }

    fn highest_seq(&self) -> u64 {
        self.ahead
            .last()
            .copied()
            .unwrap_or(self.watermark)
            .max(self.watermark)
    }

    fn advance_to_highest_on_lag(&mut self) -> u64 {
        let hi = self.highest_seq();
        self.watermark = hi;
        self.ahead.clear();
        hi
    }
}

impl Drop for StreamDisconnectGuard {
    fn drop(&mut self) {
        self.bus.disconnect_stream(
            &self.tenant_id,
            &self.owner_key,
            &self.client_id,
            self.gen_id,
        );
    }
}

/// Derive a stable, collision-resistant stream ownership key per credential/principal.
///
/// - API keys are isolated per key (`jti`) so distinct keys issued by the same user
///   (including `read_only` vs `full` keys under `LocalProvider`) cannot overwrite or
///   detach each other's SSE streams.
/// - JWT and `Unauthenticated` interactive sessions bind to `user_id` so OIDC silent
///   token refreshes (`jti` rotation) preserve `Last-Event-ID` resume and topic state
///   while distinct users remain strictly isolated.
pub(crate) fn stream_owner_key(auth: &AuthContext) -> String {
    let raw = match auth.auth_method {
        AuthMethod::ApiKey => match auth.jti.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(jti) => format!("api_key:{}:{jti}", auth.user_id),
            None => {
                let scope = auth
                    .api_key_scope
                    .to_column()
                    .unwrap_or_else(|| "full".to_string());
                format!("api_key_legacy:{}:{scope}", auth.user_id)
            }
        },
        AuthMethod::Jwt | AuthMethod::Unauthenticated => format!("user:{}", auth.user_id),
    };
    hex::encode(Sha256::digest(raw.as_bytes()))
}

fn live_error(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({
            "success": false,
            "error": code,
            "code": code,
            "message": message,
        })),
    )
        .into_response()
}

fn canonical_topic(parsed: &ParsedTopic) -> String {
    match parsed {
        ParsedTopic::Rollup(scope) => format!("rollup:{}", scope_key(scope)),
        ParsedTopic::Contents(scope) => format!("contents:{}", scope_key(scope)),
        ParsedTopic::ContentsDeep(scope) => format!("contents-deep:{}", scope_key(scope)),
        ParsedTopic::Activity(scope) => format!("activity:{}", scope_key(scope)),
        ParsedTopic::Run(id) => format!("run:{id}"),
        ParsedTopic::DecisionsMe => "decisions:me".to_string(),
        ParsedTopic::DecisionsTeam => "decisions:team".to_string(),
        ParsedTopic::DecisionsAll => "decisions:all".to_string(),
        ParsedTopic::WaitingCount => "waiting-count".to_string(),
        ParsedTopic::OnboardingAiTool => "onboarding:ai-tool".to_string(),
        ParsedTopic::Start(id) => format!("start:{id}"),
    }
}

fn caller_has_permission(auth: &AuthContext, perm: Permission) -> bool {
    auth.api_key_scope
        .permits(Some(perm), &axum::http::Method::GET)
        && auth
            .role
            .is_none_or(|role| authz::access_for(role, perm) == Access::Allow)
}

async fn load_member_team_ids(pool: &PgPool, tenant_id: &str, user_id: &str) -> Vec<String> {
    let repo = SpaceRepository::new(pool.clone());
    repo.list_members(tenant_id)
        .await
        .unwrap_or_default()
        .into_iter()
        .find(|m| m.user_id == user_id)
        .map(|m| m.space_ids)
        .unwrap_or_default()
}

fn triggers_contain_sample_run(
    triggers: &[crate::api::dto::triggers::InvocationTrigger],
    run_id: &str,
) -> bool {
    triggers.iter().any(|t| {
        t.configuration
            .as_ref()
            .and_then(|c| c.get("sample_run_id"))
            .and_then(Value::as_str)
            == Some(run_id)
    })
}

async fn run_exists_in_tenant(
    pool: &PgPool,
    engine: &dyn Engine,
    tenant_id: &str,
    run_id: &str,
) -> bool {
    if engine.available() && engine.get_instance_info(tenant_id, run_id).await.is_ok() {
        return true;
    }
    // A run still queued (or refused before it launched) has no runtime
    // instance yet, but it is this tenant's run: keep its topic, so a page
    // that subscribes the moment it starts the run gets its first steps.
    if engine.available() && engine.get_execution(tenant_id, run_id).await.is_ok() {
        return true;
    }
    // Also allow sample runs attached to triggers in this tenant.
    let triggers = TriggerRepository::new(pool.clone())
        .list(Some(tenant_id))
        .await
        .unwrap_or_default();
    triggers_contain_sample_run(&triggers, run_id)
}

/// Open an SSE live event stream (`GET /api/live/stream`).
#[utoipa::path(
    get,
    path = "/api/live/stream",
    params(LiveStreamQuery),
    responses(
        (status = 200, description = "Server-Sent Events live stream", content_type = "text/event-stream"),
        (status = 400, description = "Missing clientId", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse)
    ),
    tag = "live-controller",
    security(("bearer_auth" = []))
)]
pub async fn get_live_stream(
    OrgId(tenant_id): OrgId,
    Extension(auth): Extension<AuthContext>,
    State(pool): State<PgPool>,
    State(bus): State<Arc<LiveEventBus>>,
    State(shutdown): State<ShutdownSignal>,
    headers: HeaderMap,
    Query(query): Query<LiveStreamQuery>,
) -> Response {
    if shutdown.is_shutting_down() {
        return live_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "server_shutting_down",
            "Server is shutting down.",
        );
    }

    let client_id = query
        .client_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let Some(client_id) = client_id else {
        return live_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "clientId is required.",
        );
    };

    // `Last-Event-ID` header takes precedence over `lastEventId` query parameter.
    let last_event_id = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            query
                .last_event_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        });

    let user_id = auth.user_id.clone();
    let owner_key = stream_owner_key(&auth);
    let team_ids = load_member_team_ids(&pool, &tenant_id, &user_id).await;
    let last_seq = last_event_id.as_deref().and_then(parse_cursor).unwrap_or(0);

    let open = bus
        .open_stream(&tenant_id, &owner_key, &client_id, last_event_id.as_deref())
        .await;
    let ready_seq = parse_cursor(&open.cursor).unwrap_or(0);
    let ready_cursor = open.cursor.clone();
    let resumed = open.resumed;
    let initial_topics = open.topics.clone();
    let gen_id = open.gen_id;
    let replay_events = open.replay_events;
    let mut rx = open.rx;
    let mut detach_rx = open.detach_rx;
    let active_topics = open.active_topics;

    let bus_for_guard = bus.clone();
    let tenant_for_stream = tenant_id.clone();
    let owner_for_stream = owner_key;
    let client_for_stream = client_id.clone();

    let stream = async_stream::stream! {
        let _guard = StreamDisconnectGuard {
            bus: bus_for_guard,
            tenant_id: tenant_for_stream.clone(),
            owner_key: owner_for_stream,
            client_id: client_for_stream.clone(),
            gen_id,
        };

        // 1. Immediately emit `retry: 2000\n\n` before/with the initial event.
        yield Ok::<_, Infallible>(Event::default().retry(Duration::from_millis(2000)));

        // 2. Immediately emit `ready` event.
        let ready_envelope = json!({
            "cursor": ready_cursor,
            "type": "ready",
            "at": Utc::now().to_rfc3339(),
            "topics": [],
            "data": {
                "clientId": client_for_stream,
                "cursor": ready_cursor,
                "resumed": resumed,
                "topics": initial_topics,
            }
        });
        yield Ok(Event::default()
            .id(ready_cursor.clone())
            .event("ready")
            .data(serde_json::to_string(&ready_envelope).unwrap_or_default()));

        // 3. Replay buffered events when `resumed == true`.
        let mut seen = SeenSeqWindow::new(if resumed { last_seq } else { ready_seq });
        if resumed {
            for ev in replay_events {
                if !seen.mark_seen(ev.seq) {
                    continue;
                }
                if let Some(rendered) =
                    render_event_for_subscriber(&ev, &initial_topics, &user_id, &team_ids)
                {
                    yield Ok(Event::default()
                        .id(rendered.cursor)
                        .event(rendered.event_type)
                        .data(rendered.data_json));
                }
            }
        }

        // 4. Stream live events until detached, shutting down, or dropped.
        let shutdown_fut = shutdown.wait();
        tokio::pin!(shutdown_fut);
        loop {
            tokio::select! {
                biased;
                _ = &mut shutdown_fut => break,
                _ = &mut detach_rx => break,
                recv = rx.recv() => {
                    match recv {
                        Ok(msg) => {
                            if msg.tenant_id != tenant_for_stream {
                                continue;
                            }
                            if !seen.mark_seen(msg.event.seq) {
                                continue;
                            }
                            let topics_now = active_topics.read().await.clone();
                            if let Some(rendered) = render_event_for_subscriber(
                                &msg.event,
                                &topics_now,
                                &user_id,
                                &team_ids,
                            ) {
                                yield Ok(Event::default()
                                    .id(rendered.cursor)
                                    .event(rendered.event_type)
                                    .data(rendered.data_json));
                            }
                        }
                        Err(RecvError::Lagged(_)) => {
                            let topics_now = active_topics.read().await.clone();
                            let resync_cursor = format_cursor(seen.advance_to_highest_on_lag());
                            if !topics_now.is_empty() {
                                let envelope = json!({
                                    "cursor": resync_cursor,
                                    "type": "resync",
                                    "at": Utc::now().to_rfc3339(),
                                    "topics": topics_now,
                                    "data": { "topics": topics_now },
                                });
                                yield Ok(Event::default()
                                    .id(resync_cursor)
                                    .event("resync")
                                    .data(serde_json::to_string(&envelope).unwrap_or_default()));
                            }
                        }
                        Err(RecvError::Closed) => break,
                    }
                }
            }
        }
    };

    let sse = Sse::new(crate::auth::presented::kept(stream)).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("ping"),
    );

    let mut response = sse.into_response();
    let headers_mut = response.headers_mut();
    headers_mut.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-cache"),
    );
    headers_mut.insert(
        header::CONNECTION,
        header::HeaderValue::from_static("keep-alive"),
    );
    headers_mut.insert(
        header::HeaderName::from_static("x-accel-buffering"),
        header::HeaderValue::from_static("no"),
    );
    response
}

/// Maximum number of topics a single SSE client may subscribe to.
pub const MAX_CLIENT_TOPICS: usize = 256;

/// Replace the active topic subscription set for an open SSE client (`PUT /api/live/clients/{clientId}/topics`).
#[utoipa::path(
    put,
    path = "/api/live/clients/{clientId}/topics",
    params(
        ("clientId" = String, Path, description = "Client SSE connection identifier")
    ),
    request_body = SetTopicsRequest,
    responses(
        (status = 200, description = "Topics updated", body = ApiResponse<TopicsResponse>),
        (status = 400, description = "Too many topics", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 404, description = "No open stream for this client", body = ErrorResponse)
    ),
    tag = "live-controller",
    security(("bearer_auth" = []))
)]
#[allow(clippy::too_many_arguments)]
pub async fn put_client_topics(
    OrgId(tenant_id): OrgId,
    Extension(auth): Extension<AuthContext>,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    State(bus): State<Arc<LiveEventBus>>,
    Path(client_id): Path<String>,
    Json(req): Json<SetTopicsRequest>,
) -> Response {
    if req.topics.len() > MAX_CLIENT_TOPICS {
        return live_error(
            StatusCode::BAD_REQUEST,
            "too_many_topics",
            &format!("At most {MAX_CLIENT_TOPICS} topics may be subscribed per client."),
        );
    }

    let mut parsed_topics = Vec::new();
    let mut needs_space_tree = false;
    for raw in &req.topics {
        if let Some(parsed) = parse_topic(raw) {
            if matches!(
                parsed,
                ParsedTopic::Rollup(_)
                    | ParsedTopic::Contents(_)
                    | ParsedTopic::ContentsDeep(_)
                    | ParsedTopic::Activity(_)
            ) {
                needs_space_tree = true;
            }
            parsed_topics.push(parsed);
        }
    }

    let space_tree = if needs_space_tree {
        let space_service = SpaceService::new(SpaceRepository::new(pool.clone()));
        space_service.load_tree(&tenant_id).await.ok()
    } else {
        None
    };

    let mut filtered = BTreeSet::new();
    for parsed in parsed_topics {
        let allowed = match &parsed {
            ParsedTopic::Rollup(scope)
            | ParsedTopic::Contents(scope)
            | ParsedTopic::ContentsDeep(scope) => {
                caller_has_permission(&auth, Permission::WorkflowRead)
                    && space_tree.as_ref().is_some_and(|tree| {
                        tree.get(&scope.space_id).is_some()
                            && scope.cut.as_deref().is_none_or(|c| tree.get(c).is_some())
                    })
            }
            ParsedTopic::Activity(scope) => {
                caller_has_permission(&auth, Permission::InvocationHistoryRead)
                    && space_tree.as_ref().is_some_and(|tree| {
                        tree.get(&scope.space_id).is_some()
                            && scope.cut.as_deref().is_none_or(|c| tree.get(c).is_some())
                    })
            }
            ParsedTopic::Run(run_id) => {
                caller_has_permission(&auth, Permission::InvocationHistoryRead)
                    && run_exists_in_tenant(&pool, engine.as_ref(), &tenant_id, run_id).await
            }
            ParsedTopic::DecisionsMe
            | ParsedTopic::DecisionsTeam
            | ParsedTopic::DecisionsAll
            | ParsedTopic::WaitingCount => {
                caller_has_permission(&auth, Permission::InvocationHistoryRead)
            }
            ParsedTopic::OnboardingAiTool => caller_has_permission(&auth, Permission::WorkflowRead),
            ParsedTopic::Start(start_id) => {
                caller_has_permission(&auth, Permission::TriggerRead)
                    && TriggerRepository::new(pool.clone())
                        .get_by_id(start_id, Some(&tenant_id))
                        .await
                        .ok()
                        .flatten()
                        .is_some()
            }
        };

        if allowed {
            filtered.insert(canonical_topic(&parsed));
        }
    }

    let owner_key = stream_owner_key(&auth);
    let sorted_topics: Vec<String> = filtered.into_iter().collect();
    match bus
        .set_topics(&tenant_id, &owner_key, client_id.trim(), sorted_topics)
        .await
    {
        Ok(res) => {
            let cursor = res.cursor.clone();
            let mut response = (
                StatusCode::OK,
                Json(ApiResponse::success_with_message("Success", res)),
            )
                .into_response();
            set_live_cursor(response.headers_mut(), &cursor);
            response
        }
        Err(LiveBusError::UnknownClient) => live_error(
            StatusCode::NOT_FOUND,
            "unknown_client",
            "No open stream for this client.",
        ),
        Err(LiveBusError::Valkey(msg)) => {
            live_error(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &msg)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        body::Body,
        extract::FromRef,
        http::{Method, Request},
        middleware::{Next, from_fn, from_fn_with_state},
        routing::{get, put},
    };
    use futures::StreamExt;
    use tower::ServiceExt;

    use crate::api::dto::onboarding::{AiTool, AiToolState, AiToolStatus};
    use crate::authz::{ApiKeyScope, PermissionSet, Role};
    use crate::middleware::live_cursor::live_cursor_middleware_with_bus;
    use crate::valkey::live_bus::LiveBusEventPayload;

    #[derive(Clone)]
    struct TestLiveState {
        pool: PgPool,
        engine: Arc<dyn Engine>,
        bus: Arc<LiveEventBus>,
        shutdown: ShutdownSignal,
    }

    impl FromRef<TestLiveState> for PgPool {
        fn from_ref(s: &TestLiveState) -> Self {
            s.pool.clone()
        }
    }
    impl FromRef<TestLiveState> for Arc<dyn Engine> {
        fn from_ref(s: &TestLiveState) -> Self {
            s.engine.clone()
        }
    }
    impl FromRef<TestLiveState> for Arc<LiveEventBus> {
        fn from_ref(s: &TestLiveState) -> Self {
            s.bus.clone()
        }
    }
    impl FromRef<TestLiveState> for ShutdownSignal {
        fn from_ref(s: &TestLiveState) -> Self {
            s.shutdown.clone()
        }
    }

    fn test_router_with_auth_and_shutdown(
        bus: Arc<LiveEventBus>,
        auth: AuthContext,
        shutdown: ShutdownSignal,
    ) -> Router {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused/unused")
            .expect("lazy pool");
        let state = TestLiveState {
            pool,
            engine: crate::engine::without_runtime(),
            bus: bus.clone(),
            shutdown,
        };
        let tenant = auth.org_id.clone();
        let inject_auth = move |mut req: axum::extract::Request, next: Next| {
            let ctx = auth.clone();
            let tenant_for_scope = tenant.clone();
            req.extensions_mut().insert(ctx);
            async move {
                runtara_store_postgres::tenant_scope::scoped(&tenant_for_scope, next.run(req)).await
            }
        };
        Router::new()
            .route("/api/live/stream", get(get_live_stream))
            .route(
                "/api/live/clients/{clientId}/topics",
                put(put_client_topics),
            )
            .with_state(state)
            .route_layer(from_fn_with_state(bus, live_cursor_middleware_with_bus))
            .route_layer(from_fn(inject_auth))
    }

    fn test_router_with_auth(bus: Arc<LiveEventBus>, auth: AuthContext) -> Router {
        test_router_with_auth_and_shutdown(bus, auth, ShutdownSignal::new())
    }

    fn test_router_with_shutdown(
        bus: Arc<LiveEventBus>,
        role: Role,
        shutdown: ShutdownSignal,
    ) -> Router {
        let mut ctx = AuthContext::new(
            "tenant-1".to_string(),
            "user-1".to_string(),
            AuthMethod::Jwt,
        );
        ctx.role = Some(role);
        test_router_with_auth_and_shutdown(bus, ctx, shutdown)
    }

    fn test_router(bus: Arc<LiveEventBus>, role: Role) -> Router {
        let mut ctx = AuthContext::new(
            "tenant-1".to_string(),
            "user-1".to_string(),
            AuthMethod::Jwt,
        );
        ctx.role = Some(role);
        test_router_with_auth(bus, ctx)
    }

    async fn read_sse_prefix(body: Body, min_bytes: usize) -> String {
        let mut stream = body.into_data_stream();
        let mut collected = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while collected.len() < min_bytes && tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(250), stream.next()).await {
                Ok(Some(Ok(chunk))) => {
                    collected.extend_from_slice(&chunk);
                    let text = String::from_utf8_lossy(&collected);
                    if text.contains("event: ready") && collected.len() >= min_bytes {
                        break;
                    }
                }
                _ => break,
            }
        }
        String::from_utf8_lossy(&collected).into_owned()
    }

    async fn read_sse_until(body: Body, needle: &str) -> String {
        let mut stream = body.into_data_stream();
        let mut collected = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(remaining, stream.next()).await {
                Ok(Some(Ok(chunk))) => {
                    collected.extend_from_slice(&chunk);
                    let text = String::from_utf8_lossy(&collected);
                    if text.contains(needle) {
                        return text.into_owned();
                    }
                }
                _ => break,
            }
        }
        String::from_utf8_lossy(&collected).into_owned()
    }

    #[tokio::test]
    async fn stream_requires_client_id_400_and_emits_headers_retry_and_ready() {
        let bus = LiveEventBus::new(None);
        let app = test_router(bus, Role::Viewer);

        let missing = app
            .clone()
            .oneshot(
                Request::get("/api/live/stream")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::BAD_REQUEST);
        let body_bytes = axum::body::to_bytes(missing.into_body(), 1024 * 64)
            .await
            .unwrap();
        let err_json: Value = serde_json::from_slice(&body_bytes).unwrap();
        assert_eq!(err_json["error"], "invalid_request");
        assert_eq!(err_json["code"], "invalid_request");

        let blank = app
            .clone()
            .oneshot(
                Request::get("/api/live/stream?clientId=%20%20")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(blank.status(), StatusCode::BAD_REQUEST);

        let res = app
            .oneshot(
                Request::get("/api/live/stream?clientId=tab-1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert!(
            res.headers()
                .get(header::CONTENT_TYPE)
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("text/event-stream")
        );
        assert_eq!(
            res.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-cache"
        );
        assert_eq!(res.headers().get(header::CONNECTION).unwrap(), "keep-alive");
        assert_eq!(res.headers().get("x-accel-buffering").unwrap(), "no");

        let text = read_sse_prefix(res.into_body(), 120).await;
        assert!(text.contains("retry: 2000\n\n"), "missing retry: {text}");
        assert!(
            text.contains("id: 000000000000\n"),
            "missing ready id: {text}"
        );
        assert!(
            text.contains("event: ready\n"),
            "missing ready event: {text}"
        );
        assert!(
            text.contains("\"type\":\"ready\""),
            "missing ready envelope type: {text}"
        );
        assert!(
            text.contains("\"clientId\":\"tab-1\""),
            "missing clientId in ready data: {text}"
        );
    }

    #[tokio::test]
    async fn last_event_id_header_takes_precedence_and_replays_events() {
        let bus = LiveEventBus::new(None);
        let app = test_router(bus.clone(), Role::Member);

        // Open initial stream and subscribe to onboarding:ai-tool, then drop body to close.
        let res1 = app
            .clone()
            .oneshot(
                Request::get("/api/live/stream?clientId=tab-replay")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res1.status(), StatusCode::OK);
        let _prefix1 = read_sse_prefix(res1.into_body(), 80).await;
        // Wait for stream guard disconnect OR hold open briefly while setting topics:
        // Re-open and hold stream open while setting topics:
        let res_open = app
            .clone()
            .oneshot(
                Request::get("/api/live/stream?clientId=tab-replay")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let _keep_open_body = res_open.into_body();

        let put_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/live/clients/tab-replay/topics")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"topics":["onboarding:ai-tool"]}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(put_res.status(), StatusCode::OK);
        assert_eq!(
            put_res.headers().get("Live-Cursor").unwrap(),
            "000000000000"
        );

        drop(_keep_open_body);
        tokio::task::yield_now().await;

        let c1 = bus
            .publish(
                "tenant-1",
                LiveBusEventPayload::AiToolConnected {
                    state: AiToolState {
                        tool: Some(AiTool::Claude),
                        mcp_address: "https://example.test/mcp".to_string(),
                        status: AiToolStatus::Connected,
                        connected_at: None,
                    },
                },
            )
            .await;
        let c2 = bus
            .publish(
                "tenant-1",
                LiveBusEventPayload::AiToolConnected {
                    state: AiToolState {
                        tool: Some(AiTool::Chatgpt),
                        mcp_address: "https://example.test/mcp".to_string(),
                        status: AiToolStatus::Connected,
                        connected_at: None,
                    },
                },
            )
            .await;
        assert_eq!(c1, "000000000001");
        assert_eq!(c2, "000000000002");

        // Send BOTH Last-Event-ID header (=000000000001) and lastEventId query (=000000000000).
        // Header must take precedence -> replays ONLY 000000000002 (chatgpt tool), NOT 000000000001.
        let res2 = app
            .oneshot(
                Request::get("/api/live/stream?clientId=tab-replay&lastEventId=000000000000")
                    .header("Last-Event-ID", "000000000001")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res2.status(), StatusCode::OK);
        let text2 = read_sse_prefix(res2.into_body(), 280).await;
        assert!(
            text2.contains("\"resumed\":true"),
            "expected resumed: {text2}"
        );
        assert!(
            text2.contains("event: onboarding.ai_tool.connected"),
            "expected replayed event: {text2}"
        );
        assert!(text2.contains("000000000002"), "expected cursor 2: {text2}");
        assert!(
            !text2.contains("\"tool\":\"claude\""),
            "should NOT replay event 000000000001 when header Last-Event-ID=000000000001: {text2}"
        );
        assert!(
            text2.contains("\"tool\":\"chatgpt\""),
            "should replay event 000000000002: {text2}"
        );
    }

    #[tokio::test]
    async fn put_topics_returns_404_unknown_client_and_silently_filters_unpermitted_or_malformed() {
        let bus = LiveEventBus::new(None);
        let app = test_router(bus.clone(), Role::Viewer);

        let missing = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/live/clients/missing-tab/topics")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"topics":["onboarding:ai-tool"]}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        let bytes = axum::body::to_bytes(missing.into_body(), 64 * 1024)
            .await
            .unwrap();
        let err_json: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(err_json["error"], "unknown_client");
        assert_eq!(err_json["code"], "unknown_client");

        let stream_res = app
            .clone()
            .oneshot(
                Request::get("/api/live/stream?clientId=tab-filter")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let _keep_open = stream_res.into_body();

        let put_res = app
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/live/clients/tab-filter/topics")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"topics":["onboarding:ai-tool","bad:topic","decisions:me","onboarding:ai-tool","waiting-count","rollup:"]}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(put_res.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(put_res.into_body(), 64 * 1024)
            .await
            .unwrap();
        let ok_json: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            ok_json["data"]["topics"],
            json!(["decisions:me", "onboarding:ai-tool", "waiting-count"])
        );
    }

    #[tokio::test]
    async fn live_cursor_get_reads_before_handler_and_mutation_reads_after_handler() {
        let bus = LiveEventBus::new(None);
        let bus_get = bus.clone();
        let bus_mut = bus.clone();

        let app = Router::new()
            .route(
                "/api/runtime/spaces",
                get(move || {
                    let b = bus_get.clone();
                    async move {
                        // Simulate a concurrent mutation occurring while GET runs.
                        let _ = b
                            .publish(
                                "tenant-1",
                                LiveBusEventPayload::AiToolConnected {
                                    state: AiToolState {
                                        tool: Some(AiTool::Claude),
                                        mcp_address: "https://example.test/mcp".to_string(),
                                        status: AiToolStatus::Connected,
                                        connected_at: None,
                                    },
                                },
                            )
                            .await;
                        StatusCode::OK
                    }
                })
                .post(move || {
                    let b = bus_mut.clone();
                    async move {
                        let _ = b
                            .publish(
                                "tenant-1",
                                LiveBusEventPayload::AiToolConnected {
                                    state: AiToolState {
                                        tool: Some(AiTool::Chatgpt),
                                        mcp_address: "https://example.test/mcp".to_string(),
                                        status: AiToolStatus::Connected,
                                        connected_at: None,
                                    },
                                },
                            )
                            .await;
                        StatusCode::CREATED
                    }
                }),
            )
            .layer(from_fn_with_state(
                bus.clone(),
                live_cursor_middleware_with_bus,
            ))
            .layer(from_fn(
                |req: axum::extract::Request, next: Next| async move {
                    runtara_store_postgres::tenant_scope::scoped("tenant-1", next.run(req)).await
                },
            ));

        // GET started when cursor was 000000000000; handler bumped it to 000000000001,
        // but Live-Cursor MUST be the pre-handler snapshot 000000000000.
        let get_res = app
            .clone()
            .oneshot(
                Request::get("/api/runtime/spaces")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            get_res.headers().get("Live-Cursor").unwrap(),
            "000000000000"
        );

        // POST bumps cursor from 1 -> 2; Live-Cursor MUST be >= emitted cursor (000000000002).
        let post_res = app
            .oneshot(
                Request::post("/api/runtime/spaces")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            post_res.headers().get("Live-Cursor").unwrap(),
            "000000000002"
        );
    }

    #[test]
    fn live_routes_use_workflow_read_and_keep_permission_all_at_22() {
        assert_eq!(Permission::ALL.len(), 22);
        assert_eq!(
            crate::middleware::authorization::permission_for(&Method::GET, "/api/live/stream"),
            Some(Permission::WorkflowRead)
        );
        assert_eq!(
            crate::middleware::authorization::permission_for(
                &Method::PUT,
                "/api/live/clients/{clientId}/topics"
            ),
            Some(Permission::WorkflowRead)
        );
        for role in Role::ALL {
            assert_eq!(
                crate::authz::access_for(role, Permission::WorkflowRead),
                Access::Allow
            );
        }
        assert!(
            crate::authz::ApiKeyScope::ReadOnly
                .permits(Some(Permission::WorkflowRead), &Method::GET)
        );
        assert!(
            crate::authz::ApiKeyScope::ReadOnly
                .permits(Some(Permission::WorkflowRead), &Method::PUT)
        );
    }

    #[tokio::test]
    async fn read_only_api_key_cannot_overwrite_owners_stream_and_can_use_own_stream() {
        let bus = LiveEventBus::new(None);

        // Simulate LocalProvider where both full and read_only API keys share user_id = "local".
        let mut owner_ctx = AuthContext::new(
            "tenant-1".to_string(),
            "local".to_string(),
            AuthMethod::ApiKey,
        );
        owner_ctx.role = Some(Role::Owner);
        owner_ctx.jti = Some("k-owner".to_string());
        owner_ctx.api_key_scope = ApiKeyScope::Full;

        let mut ro_ctx = AuthContext::new(
            "tenant-1".to_string(),
            "local".to_string(),
            AuthMethod::ApiKey,
        );
        ro_ctx.role = Some(Role::Owner);
        ro_ctx.jti = Some("k-ro".to_string());
        ro_ctx.api_key_scope = ApiKeyScope::ReadOnly;

        let owner_app = test_router_with_auth(bus.clone(), owner_ctx);
        let ro_app = test_router_with_auth(bus.clone(), ro_ctx);

        let owner_res = owner_app
            .clone()
            .oneshot(
                Request::get("/api/live/stream?clientId=owner-tab")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(owner_res.status(), StatusCode::OK);
        let owner_body = owner_res.into_body();

        let owner_put = owner_app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/live/clients/owner-tab/topics")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"topics":["onboarding:ai-tool"]}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(owner_put.status(), StatusCode::OK);

        // Read-only key cannot overwrite owner's stream topics (must get 404 unknown_client).
        let ro_overwrite = ro_app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/live/clients/owner-tab/topics")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"topics":[]}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ro_overwrite.status(), StatusCode::NOT_FOUND);
        let err_bytes = axum::body::to_bytes(ro_overwrite.into_body(), 64 * 1024)
            .await
            .unwrap();
        let err_json: Value = serde_json::from_slice(&err_bytes).unwrap();
        assert_eq!(err_json["error"], "unknown_client");
        assert_eq!(err_json["code"], "unknown_client");

        // Read-only key opening GET /api/live/stream?clientId=owner-tab must NOT detach owner's stream!
        let ro_same_cid = ro_app
            .clone()
            .oneshot(
                Request::get("/api/live/stream?clientId=owner-tab")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ro_same_cid.status(), StatusCode::OK);
        let _ro_same_prefix = read_sse_prefix(ro_same_cid.into_body(), 80).await;

        let _cursor = bus
            .publish(
                "tenant-1",
                LiveBusEventPayload::AiToolConnected {
                    state: AiToolState {
                        tool: Some(AiTool::Claude),
                        mcp_address: "https://example.test/mcp".to_string(),
                        status: AiToolStatus::Connected,
                        connected_at: None,
                    },
                },
            )
            .await;

        let owner_text = read_sse_until(owner_body, "event: onboarding.ai_tool.connected").await;
        assert!(
            owner_text.contains("event: onboarding.ai_tool.connected"),
            "owner stream must remain attached and subscribed: {owner_text}"
        );

        // Read-only key CAN open and manage its own SSE stream.
        let ro_own = ro_app
            .clone()
            .oneshot(
                Request::get("/api/live/stream?clientId=ro-tab")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ro_own.status(), StatusCode::OK);
        let _keep_ro_open = ro_own.into_body();

        let ro_put_own = ro_app
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/live/clients/ro-tab/topics")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"topics":["waiting-count"]}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ro_put_own.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn jwt_refresh_preserves_stream_while_other_user_is_isolated() {
        let bus = LiveEventBus::new(None);

        let mut u1_j1 = AuthContext::new(
            "tenant-1".to_string(),
            "user-1".to_string(),
            AuthMethod::Jwt,
        );
        u1_j1.role = Some(Role::Viewer);
        u1_j1.jti = Some("j1".to_string());

        let mut u1_j2 = AuthContext::new(
            "tenant-1".to_string(),
            "user-1".to_string(),
            AuthMethod::Jwt,
        );
        u1_j2.role = Some(Role::Viewer);
        u1_j2.jti = Some("j2".to_string());

        let mut u2_ctx = AuthContext::new(
            "tenant-1".to_string(),
            "user-2".to_string(),
            AuthMethod::Jwt,
        );
        u2_ctx.role = Some(Role::Owner);
        u2_ctx.jti = Some("j3".to_string());

        let app_u1_j1 = test_router_with_auth(bus.clone(), u1_j1);
        let app_u1_j2 = test_router_with_auth(bus.clone(), u1_j2);
        let app_u2 = test_router_with_auth(bus.clone(), u2_ctx);

        let res1 = app_u1_j1
            .clone()
            .oneshot(
                Request::get("/api/live/stream?clientId=tab-1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res1.status(), StatusCode::OK);
        let keep_open = res1.into_body();

        let put1 = app_u1_j1
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/live/clients/tab-1/topics")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"topics":["onboarding:ai-tool"]}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(put1.status(), StatusCode::OK);

        // User 2 cannot mutate user-1's stream.
        let put_u2 = app_u2
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/live/clients/tab-1/topics")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"topics":[]}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(put_u2.status(), StatusCode::NOT_FOUND);

        // Drop user-1's first stream, then reconnect with refreshed JWT (jti = j2).
        drop(keep_open);
        tokio::task::yield_now().await;

        let res2 = app_u1_j2
            .clone()
            .oneshot(
                Request::get("/api/live/stream?clientId=tab-1")
                    .header("Last-Event-ID", "000000000000")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res2.status(), StatusCode::OK);
        let text2 = read_sse_prefix(res2.into_body(), 140).await;
        assert!(
            text2.contains("\"resumed\":true"),
            "expected resumed: {text2}"
        );
        assert!(
            text2.contains("\"topics\":[\"onboarding:ai-tool\"]"),
            "expected preserved topics across JWT refresh: {text2}"
        );
    }

    #[tokio::test]
    async fn restricted_api_key_silently_filters_unpermitted_topics() {
        let bus = LiveEventBus::new(None);

        let mut ctx = AuthContext::new(
            "tenant-1".to_string(),
            "local".to_string(),
            AuthMethod::ApiKey,
        );
        ctx.role = Some(Role::Owner);
        ctx.jti = Some("k-restricted".to_string());
        ctx.api_key_scope =
            ApiKeyScope::Restricted(PermissionSet::from_permissions([Permission::WorkflowRead]));

        let app = test_router_with_auth(bus, ctx);

        let stream_res = app
            .clone()
            .oneshot(
                Request::get("/api/live/stream?clientId=tab-restricted")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(stream_res.status(), StatusCode::OK);
        let _keep_open = stream_res.into_body();

        let put_res = app
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/live/clients/tab-restricted/topics")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"topics":["onboarding:ai-tool","waiting-count","decisions:me"]}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(put_res.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(put_res.into_body(), 64 * 1024)
            .await
            .unwrap();
        let ok_json: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(ok_json["data"]["topics"], json!(["onboarding:ai-tool"]));
    }

    #[test]
    fn sample_run_id_topic_matching_and_authorization() {
        use crate::api::dto::triggers::{InvocationTrigger, TriggerType};

        let sample_run_id = "11111111-2222-3333-4444-555555555555";
        let now = Utc::now();
        let make_trigger = |cfg: Option<Value>| InvocationTrigger {
            id: "trig-1".into(),
            tenant_id: Some("tenant-1".into()),
            workflow_id: Some("wf-1".into()),
            created_by: None,
            trigger_type: TriggerType::Http,
            active: true,
            configuration: cfg,
            created_at: now,
            last_run: None,
            updated_at: now,
            remote_tenant_id: None,
            single_instance: false,
            space_id: None,
            tags: vec![],
            name: None,
            app: None,
            start_source: None,
            sample_status: Some("received".into()),
            sample_payload: None,
            received_via: Some("real".into()),
            suggestion_id: None,
            address: None,
        };

        let snake_case_trigger = make_trigger(Some(json!({ "sample_run_id": sample_run_id })));
        let camel_case_trigger = make_trigger(Some(json!({ "sampleRunId": sample_run_id })));

        assert!(triggers_contain_sample_run(
            &[snake_case_trigger],
            sample_run_id
        ));
        assert!(!triggers_contain_sample_run(
            &[camel_case_trigger],
            sample_run_id
        ));
        assert!(!triggers_contain_sample_run(&[], sample_run_id));

        let topic = format!("run:{sample_run_id}");
        let parsed = parse_topic(&topic).expect("valid run:<sample_run_id> topic");
        assert_eq!(canonical_topic(&parsed), topic);
        assert!(matches!(parsed, ParsedTopic::Run(ref id) if id == sample_run_id));

        let mut allowed_ctx = AuthContext::new(
            "tenant-1".to_string(),
            "user-1".to_string(),
            AuthMethod::ApiKey,
        );
        allowed_ctx.role = Some(Role::Viewer);
        allowed_ctx.api_key_scope = ApiKeyScope::Full;
        assert!(caller_has_permission(
            &allowed_ctx,
            Permission::InvocationHistoryRead
        ));

        let mut denied_ctx = allowed_ctx.clone();
        denied_ctx.api_key_scope =
            ApiKeyScope::Restricted(PermissionSet::from_permissions([Permission::WorkflowRead]));
        assert!(!caller_has_permission(
            &denied_ctx,
            Permission::InvocationHistoryRead
        ));
    }

    #[test]
    fn seen_seq_window_handles_out_of_order_and_bounds_ahead_set() {
        let mut w = SeenSeqWindow::with_max_ahead(10, 3);
        assert!(!w.mark_seen(10));
        assert!(!w.mark_seen(5));

        // Out-of-order 12 arrives before 11: neither dropped nor duplicated.
        assert!(w.mark_seen(12));
        assert!(!w.mark_seen(12));
        assert_eq!(w.highest_seq(), 12);

        // Missing 11 arrives and advances contiguous watermark through 12.
        assert!(w.mark_seen(11));
        assert!(!w.mark_seen(11));
        assert!(!w.mark_seen(12));
        assert_eq!(w.highest_seq(), 12);

        // Exceeding max_ahead=3 with non-contiguous seqs advances watermark past oldest gap.
        assert!(w.mark_seen(14));
        assert!(w.mark_seen(16));
        assert!(w.mark_seen(18));
        assert!(w.mark_seen(20));
        assert_eq!(w.ahead.len(), 3);
        assert_eq!(w.highest_seq(), 20);
        // 14 was collapsed into watermark.
        assert!(!w.mark_seen(14));
        // 13 was below the collapsed watermark 14.
        assert!(!w.mark_seen(13));
        // 16 is still tracked in ahead.
        assert!(!w.mark_seen(16));
    }

    fn parse_sse_frame_seqs(raw: &str) -> (Vec<u64>, bool) {
        let mut seqs = Vec::new();
        let mut resync_seen = false;
        for block in raw.split("\n\n") {
            let mut event_name: Option<&str> = None;
            let mut id_val: Option<u64> = None;
            for line in block.lines() {
                if let Some(ev) = line.strip_prefix("event:") {
                    event_name = Some(ev.trim());
                } else if let Some(id) = line.strip_prefix("id:") {
                    id_val = id.trim().parse::<u64>().ok();
                }
            }
            match event_name {
                Some("resync") => resync_seen = true,
                Some("onboarding.ai_tool.connected") => {
                    if let Some(seq) = id_val {
                        seqs.push(seq);
                    }
                }
                _ => {}
            }
        }
        (seqs, resync_seen)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_publish_stress_delivers_all_events_without_drops() {
        for round in 0..8usize {
            let bus = LiveEventBus::new(None);
            let app = test_router(bus.clone(), Role::Member);

            let res = app
                .clone()
                .oneshot(
                    Request::get(format!("/api/live/stream?clientId=stress-{round}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::OK);
            let body = res.into_body();

            let put_res = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(Method::PUT)
                        .uri(format!("/api/live/clients/stress-{round}/topics"))
                        .header("content-type", "application/json")
                        .body(Body::from(r#"{"topics":["onboarding:ai-tool"]}"#))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(put_res.status(), StatusCode::OK);

            let reader = tokio::spawn(async move {
                let mut stream = body.into_data_stream();
                let mut buf = Vec::new();
                let mut total_events = 0usize;
                let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
                while total_events < 1200 && tokio::time::Instant::now() < deadline {
                    match tokio::time::timeout(Duration::from_secs(3), stream.next()).await {
                        Ok(Some(Ok(chunk))) => {
                            buf.extend_from_slice(&chunk);
                            let text = String::from_utf8_lossy(&buf);
                            total_events =
                                text.matches("event: onboarding.ai_tool.connected").count();
                        }
                        _ => break,
                    }
                }
                String::from_utf8_lossy(&buf).into_owned()
            });

            let mut tasks = Vec::with_capacity(8);
            for _ in 0..8 {
                let b = bus.clone();
                tasks.push(tokio::spawn(async move {
                    for _ in 0..150 {
                        let _ = b
                            .publish(
                                "tenant-1",
                                LiveBusEventPayload::AiToolConnected {
                                    state: AiToolState {
                                        tool: Some(AiTool::Claude),
                                        mcp_address: "https://example.test/mcp".to_string(),
                                        status: AiToolStatus::Connected,
                                        connected_at: None,
                                    },
                                },
                            )
                            .await;
                    }
                }));
            }
            for t in tasks {
                t.await.unwrap();
            }

            let raw = reader.await.unwrap();
            let (seqs, resync_seen) = parse_sse_frame_seqs(&raw);
            assert!(!resync_seen, "round {round} unexpectedly hit resync");
            let expected: Vec<u64> = (1..=1200).collect();
            let mut sorted = seqs.clone();
            sorted.sort_unstable();
            assert_eq!(
                sorted.len(),
                expected.len(),
                "round {round} dropped or duplicated events (got {}, expected 1200)",
                sorted.len()
            );
            assert_eq!(sorted, expected, "round {round} missing seqs");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn reconnect_snapshot_race_delivers_all_events_without_drops() {
        let bus = LiveEventBus::new(None);
        let app = test_router(bus.clone(), Role::Member);

        // Initial stream + topic registration, then disconnect cleanly so client enters grace.
        let init_res = app
            .clone()
            .oneshot(
                Request::get("/api/live/stream?clientId=race-client")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(init_res.status(), StatusCode::OK);
        let _keep_init_open = init_res.into_body();
        let put_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/live/clients/race-client/topics")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"topics":["onboarding:ai-tool"]}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(put_res.status(), StatusCode::OK);
        drop(_keep_init_open);
        tokio::task::yield_now().await;

        let mut last_seq = 0u64;
        for round in 0..25usize {
            let start_seq = last_seq + 1;
            let count = 20u64;
            let bus_pub = bus.clone();
            let pub_handle = tokio::spawn(async move {
                for _ in 0..count {
                    let _ = bus_pub
                        .publish(
                            "tenant-1",
                            LiveBusEventPayload::AiToolConnected {
                                state: AiToolState {
                                    tool: Some(AiTool::Claude),
                                    mcp_address: "https://example.test/mcp".to_string(),
                                    status: AiToolStatus::Connected,
                                    connected_at: None,
                                },
                            },
                        )
                        .await;
                    tokio::task::yield_now().await;
                }
            });

            // Reconnect concurrently with the burst using Last-Event-ID = last_seq.
            let res = app
                .clone()
                .oneshot(
                    Request::get("/api/live/stream?clientId=race-client")
                        .header("Last-Event-ID", format_cursor(last_seq))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::OK);
            let body = res.into_body();

            let reader = tokio::spawn(async move {
                let mut stream = body.into_data_stream();
                let mut buf = Vec::new();
                let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
                while tokio::time::Instant::now() < deadline {
                    let text_now = String::from_utf8_lossy(&buf);
                    if text_now
                        .matches("event: onboarding.ai_tool.connected")
                        .count()
                        >= count as usize
                    {
                        break;
                    }
                    match tokio::time::timeout(Duration::from_millis(500), stream.next()).await {
                        Ok(Some(Ok(chunk))) => buf.extend_from_slice(&chunk),
                        _ => break,
                    }
                }
                String::from_utf8_lossy(&buf).into_owned()
            });

            pub_handle.await.unwrap();
            let raw = reader.await.unwrap();
            assert!(
                raw.contains("\"resumed\":true"),
                "round {round} did not resume: {raw}"
            );
            let (mut seqs, resync_seen) = parse_sse_frame_seqs(&raw);
            assert!(!resync_seen, "round {round} hit resync");
            seqs.sort_unstable();
            let expected: Vec<u64> = (start_seq..start_seq + count).collect();
            assert_eq!(
                seqs, expected,
                "round {round} dropped or duplicated events across reconnect snapshot"
            );
            last_seq += count;
        }
    }

    #[tokio::test]
    async fn sse_stream_returns_503_when_already_shutting_down() {
        let bus = LiveEventBus::new(None);
        let shutdown = ShutdownSignal::new();
        shutdown.trigger();
        let app = test_router_with_shutdown(bus, Role::Member, shutdown);

        let res = app
            .oneshot(
                Request::get("/api/live/stream?clientId=tab-after-shutdown")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn sse_stream_closes_promptly_on_shutdown_and_cleans_up() {
        let bus = LiveEventBus::new(None);
        let shutdown = ShutdownSignal::new();
        let app = test_router_with_shutdown(bus, Role::Member, shutdown.clone());

        let res = app
            .clone()
            .oneshot(
                Request::get("/api/live/stream?clientId=tab-shutdown")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        let mut stream = res.into_body().into_data_stream();
        let mut buf = Vec::new();
        while let Ok(Some(Ok(chunk))) =
            tokio::time::timeout(Duration::from_secs(2), stream.next()).await
        {
            buf.extend_from_slice(&chunk);
            if String::from_utf8_lossy(&buf).contains("event: ready") {
                break;
            }
        }
        assert!(
            String::from_utf8_lossy(&buf).contains("event: ready"),
            "stream never emitted ready event"
        );

        let put_open = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/live/clients/tab-shutdown/topics")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"topics":["onboarding:ai-tool"]}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(put_open.status(), StatusCode::OK);

        let started = std::time::Instant::now();
        shutdown.trigger();

        let next = tokio::time::timeout(Duration::from_millis(200), stream.next())
            .await
            .expect("SSE stream did not close within 200ms after ShutdownSignal");
        assert!(
            next.is_none(),
            "expected SSE stream to close with EOF after ShutdownSignal, got {next:?}"
        );
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "SSE stream took too long to close: {:?}",
            started.elapsed()
        );

        let put_closed = app
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/live/clients/tab-shutdown/topics")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"topics":["onboarding:ai-tool"]}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            put_closed.status(),
            StatusCode::NOT_FOUND,
            "StreamDisconnectGuard should have removed the active stream on close"
        );
    }

    #[tokio::test]
    async fn put_client_topics_enforces_max_client_topics_cap() {
        let bus = LiveEventBus::new(None);
        let app = test_router(bus, Role::Member);

        let stream_res = app
            .clone()
            .oneshot(
                Request::get("/api/live/stream?clientId=cap-client")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(stream_res.status(), StatusCode::OK);
        let _keep_open = stream_res.into_body();

        let over_cap: Vec<String> = (0..=MAX_CLIENT_TOPICS)
            .map(|i| format!("unknown:topic:{i}"))
            .collect();
        let over_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/live/clients/cap-client/topics")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::to_string(&json!({ "topics": over_cap })).unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(over_res.status(), StatusCode::BAD_REQUEST);
        let over_bytes = axum::body::to_bytes(over_res.into_body(), 64 * 1024)
            .await
            .unwrap();
        let over_json: Value = serde_json::from_slice(&over_bytes).unwrap();
        assert_eq!(over_json["error"], "too_many_topics");
        assert_eq!(over_json["code"], "too_many_topics");

        let at_cap: Vec<String> = std::iter::once("onboarding:ai-tool".to_string())
            .chain((1..MAX_CLIENT_TOPICS).map(|i| format!("unknown:topic:{i}")))
            .collect();
        assert_eq!(at_cap.len(), MAX_CLIENT_TOPICS);
        let ok_res = app
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/live/clients/cap-client/topics")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::to_string(&json!({ "topics": at_cap })).unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok_res.status(), StatusCode::OK);
    }
}

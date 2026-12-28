//! `Live-Cursor` response header helpers and middleware.
//!
//! Every live `GET` response carries a 12-digit zero-padded monotonic cursor
//! (`Live-Cursor: 000000000000`, e.g. `000000000042`) so the frontend can
//! reconcile snapshots against SSE events (`event.cursor <= response.Live-Cursor`).
//!
//! Snapshot consistency invariant:
//! - For `GET` requests and non-mutating `POST` read/prepare snapshot routes, the
//!   baseline cursor is read **before** `next.run(request)` executes, so `Live-Cursor`
//!   is never ahead of the handler's DB snapshot.
//! - For live mutations (`POST`, `PUT`, `PATCH`, `DELETE` under `/api/runtime/*`,
//!   `/api/onboarding/*`, `/api/live/*`, excluding snapshot `POST`s), the cursor is
//!   read **after** `next.run(request)` completes (after DB commit + event publish),
//!   so the mutation's `Live-Cursor` is `>=` any event cursor it emitted.

use std::sync::Arc;

use axum::{
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, header::CONTENT_TYPE},
    middleware::Next,
    response::Response,
};

use crate::valkey::live_bus::LiveEventBus;

/// Canonical HTTP header name for the live cursor (`Live-Cursor`).
pub const LIVE_CURSOR_HEADER: HeaderName = HeaderName::from_static("live-cursor");

/// Format a numeric sequence number as a 12-digit zero-padded cursor string.
pub fn format_cursor(seq: u64) -> String {
    format!("{seq:012}")
}

/// Set `Live-Cursor` unconditionally on a header map.
pub fn set_live_cursor(headers: &mut HeaderMap, cursor: &str) {
    if let Ok(value) = HeaderValue::from_str(cursor) {
        headers.insert(LIVE_CURSOR_HEADER, value);
    }
}

/// Set `Live-Cursor` only if the response does not already carry one.
pub fn set_if_missing_live_cursor(headers: &mut HeaderMap, cursor: &str) {
    if let Ok(value) = HeaderValue::from_str(cursor) {
        headers.entry(LIVE_CURSOR_HEADER).or_insert(value);
    }
}

/// Resolve the current cursor for `tenant` (returns `"000000000000"` if no bus is wired).
pub async fn current_cursor_for_tenant(bus: Option<&LiveEventBus>, tenant: &str) -> String {
    match bus {
        Some(bus) => bus.current_cursor(tenant).await,
        None => format_cursor(0),
    }
}

fn is_sse_response(response: &Response<Body>) -> bool {
    response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("text/event-stream"))
}

fn is_live_mutation_path(path: &str) -> bool {
    (path.starts_with("/api/runtime/")
        || path.starts_with("/api/onboarding/")
        || path.starts_with("/api/live/"))
        && !path.starts_with("/api/runtime/events/http/")
}

/// Non-mutating read/prepare/validate `POST` endpoints that must capture
/// `Live-Cursor` before handler execution rather than after.
pub fn is_live_snapshot_post(method: &Method, path: &str) -> bool {
    *method == Method::POST
        && matches!(
            path,
            "/api/runtime/operations/requests/query"
                | "/api/runtime/executions/query"
                | "/api/runtime/executions/summary"
                | "/api/runtime/runs/query"
                | "/api/runtime/capabilities/schemas"
                | "/api/runtime/workflows/dry-run/prepare"
                | "/api/runtime/workflows/graph/validate"
        )
}

fn emits_live_cursor_for_mutation(method: &Method, path: &str) -> bool {
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    ) && is_live_mutation_path(path)
        && !is_live_snapshot_post(method, path)
}

async fn run_live_cursor(
    bus: Option<Arc<LiveEventBus>>,
    request: Request,
    next: Next,
) -> Response<Body> {
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let is_snapshot = method == Method::GET || is_live_snapshot_post(&method, &path);
    let is_mutation = emits_live_cursor_for_mutation(&method, &path);
    let tenant = runtara_store_postgres::tenant_scope::current();

    // Snapshot consistency: for GETs and non-mutating POST snapshots, read the cursor
    // BEFORE the DB read runs so any concurrent mutation cannot make Live-Cursor jump
    // ahead of the snapshot.
    let pre_cursor = if is_snapshot && let Some(ref tenant) = tenant {
        Some(current_cursor_for_tenant(bus.as_deref(), tenant).await)
    } else {
        None
    };

    let mut response = next.run(request).await;

    if response.status().is_success()
        && !is_sse_response(&response)
        && let Some(tenant) = tenant
    {
        if let Some(cursor) = pre_cursor {
            set_if_missing_live_cursor(response.headers_mut(), &cursor);
        } else if is_mutation {
            let post_cursor = current_cursor_for_tenant(bus.as_deref(), &tenant).await;
            set_if_missing_live_cursor(response.headers_mut(), &post_cursor);
        }
    }

    response
}

/// Middleware wired with an explicit [`LiveEventBus`] instance.
pub async fn live_cursor_middleware_with_bus(
    State(bus): State<Arc<LiveEventBus>>,
    request: Request,
    next: Next,
) -> Response<Body> {
    run_live_cursor(Some(bus), request, next).await
}

/// Middleware variant that looks up an optional `Extension<Arc<LiveEventBus>>`
/// on the request, defaulting to `"000000000000"` when absent.
pub async fn live_cursor_middleware(request: Request, next: Next) -> Response<Body> {
    let bus = request.extensions().get::<Arc<LiveEventBus>>().cloned();
    run_live_cursor(bus, request, next).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::valkey::live_bus::LiveBusEventPayload;
    use axum::{
        Router,
        http::StatusCode,
        middleware::{from_fn, from_fn_with_state},
        response::IntoResponse,
        routing::{delete, get, post, put},
    };
    use tower::ServiceExt;

    #[test]
    fn formats_12_digit_zero_padded_cursors() {
        assert_eq!(format_cursor(0), "000000000000");
        assert_eq!(format_cursor(42), "000000000042");
        assert_eq!(format_cursor(999_999_999_999), "999999999999");
    }

    #[test]
    fn set_if_missing_preserves_existing_cursor_while_set_overwrites() {
        let mut headers = HeaderMap::new();
        set_if_missing_live_cursor(&mut headers, "000000000000");
        assert_eq!(headers.get(&LIVE_CURSOR_HEADER).unwrap(), "000000000000");

        set_if_missing_live_cursor(&mut headers, "000000000006");
        assert_eq!(headers.get(&LIVE_CURSOR_HEADER).unwrap(), "000000000000");

        set_live_cursor(&mut headers, "000000000007");
        assert_eq!(headers.get(&LIVE_CURSOR_HEADER).unwrap(), "000000000007");
    }

    fn test_router() -> Router {
        Router::new()
            .route("/ok", get(|| async { "ok" }))
            .route(
                "/custom",
                get(|| async {
                    let mut resp = "ok".into_response();
                    set_live_cursor(resp.headers_mut(), "000000000099");
                    resp
                }),
            )
            .route("/err", get(|| async { StatusCode::NOT_FOUND }))
            .route(
                "/sse",
                get(|| async {
                    ([(CONTENT_TYPE, "text/event-stream")], "data: {}\n\n").into_response()
                }),
            )
            .route("/mutate", post(|| async { "ok" }))
            .route("/api/runtime/connections/offer", post(|| async { "ok" }))
            .route("/api/runtime/triggers", post(|| async { "ok" }))
            .route(
                "/api/runtime/triggers/trig_1/workflow",
                post(|| async { "ok" }),
            )
            .layer(from_fn(live_cursor_middleware))
    }

    #[tokio::test]
    async fn middleware_sets_cursor_only_on_scoped_non_sse_2xx_get_and_live_mutations() {
        let app = test_router();

        // Unscoped GET does not emit a cursor.
        let res = app
            .clone()
            .oneshot(Request::get("/ok").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert!(res.headers().get(&LIVE_CURSOR_HEADER).is_none());

        // Scoped GET emits 12-digit zero-padded baseline cursor.
        let res = runtara_store_postgres::tenant_scope::scoped(
            "acme",
            app.clone()
                .oneshot(Request::get("/ok").body(Body::empty()).unwrap()),
        )
        .await
        .unwrap();
        assert_eq!(
            res.headers().get(&LIVE_CURSOR_HEADER).unwrap(),
            "000000000000"
        );

        // Live POST endpoints emit Live-Cursor inside a tenant scope.
        for uri in [
            "/api/runtime/connections/offer",
            "/api/runtime/triggers",
            "/api/runtime/triggers/trig_1/workflow",
        ] {
            let res = runtara_store_postgres::tenant_scope::scoped(
                "acme",
                app.clone().oneshot(
                    Request::builder()
                        .method(Method::POST)
                        .uri(uri)
                        .body(Body::empty())
                        .unwrap(),
                ),
            )
            .await
            .unwrap();
            assert_eq!(
                res.headers().get(&LIVE_CURSOR_HEADER).unwrap(),
                "000000000000",
                "missing Live-Cursor for POST {uri}"
            );
        }

        // Handler-provided Live-Cursor is preserved.
        let res = runtara_store_postgres::tenant_scope::scoped(
            "acme",
            app.clone()
                .oneshot(Request::get("/custom").body(Body::empty()).unwrap()),
        )
        .await
        .unwrap();
        assert_eq!(
            res.headers().get(&LIVE_CURSOR_HEADER).unwrap(),
            "000000000099"
        );

        // Non-2xx GET, SSE GET, and non-live POST are skipped.
        for (method, uri) in [
            (Method::GET, "/err"),
            (Method::GET, "/sse"),
            (Method::POST, "/mutate"),
        ] {
            let res = runtara_store_postgres::tenant_scope::scoped(
                "acme",
                app.clone().oneshot(
                    Request::builder()
                        .method(method)
                        .uri(uri)
                        .body(Body::empty())
                        .unwrap(),
                ),
            )
            .await
            .unwrap();
            assert!(
                res.headers().get(&LIVE_CURSOR_HEADER).is_none(),
                "unexpected Live-Cursor for {uri}"
            );
        }
    }

    #[tokio::test]
    async fn snapshot_get_reads_pre_cursor_while_mutations_emit_post_cursor() {
        let bus = LiveEventBus::new(None);
        // Seed cursor to 1.
        assert_eq!(
            bus.publish("acme", LiveBusEventPayload::Resync).await,
            "000000000001"
        );

        let bus_for_get = bus.clone();
        let bus_for_mut = bus.clone();

        let app = Router::new()
            .route(
                "/api/runtime/workspace",
                get(move || {
                    let bus = bus_for_get.clone();
                    async move {
                        // Simulate a concurrent mutation committing after GET started.
                        let _ = bus.publish("acme", LiveBusEventPayload::Resync).await;
                        "snapshot"
                    }
                })
                .patch(move || {
                    let bus = bus_for_mut.clone();
                    async move {
                        let _ = bus.publish("acme", LiveBusEventPayload::Resync).await;
                        "updated"
                    }
                }),
            )
            .route("/api/live/clients/c1/topics", put(|| async { "ok" }))
            .route("/api/onboarding/organisation", post(|| async { "ok" }))
            .route("/api/runtime/spaces/sp_1", delete(|| async { "ok" }))
            .layer(from_fn_with_state(
                bus.clone(),
                live_cursor_middleware_with_bus,
            ));

        // GET must return pre-handler cursor (000000000001), NOT 000000000002!
        let get_res = runtara_store_postgres::tenant_scope::scoped(
            "acme",
            app.clone().oneshot(
                Request::get("/api/runtime/workspace")
                    .body(Body::empty())
                    .unwrap(),
            ),
        )
        .await
        .unwrap();
        assert_eq!(
            get_res.headers().get(&LIVE_CURSOR_HEADER).unwrap(),
            "000000000001"
        );

        // PATCH mutation must return post-handler cursor (000000000003)!
        let patch_res = runtara_store_postgres::tenant_scope::scoped(
            "acme",
            app.clone().oneshot(
                Request::builder()
                    .method(Method::PATCH)
                    .uri("/api/runtime/workspace")
                    .body(Body::empty())
                    .unwrap(),
            ),
        )
        .await
        .unwrap();
        assert_eq!(
            patch_res.headers().get(&LIVE_CURSOR_HEADER).unwrap(),
            "000000000003"
        );

        // PUT /api/live/clients/c1/topics, POST /api/onboarding/organisation, DELETE also emit Live-Cursor.
        for (method, uri) in [
            (Method::PUT, "/api/live/clients/c1/topics"),
            (Method::POST, "/api/onboarding/organisation"),
            (Method::DELETE, "/api/runtime/spaces/sp_1"),
        ] {
            let res = runtara_store_postgres::tenant_scope::scoped(
                "acme",
                app.clone().oneshot(
                    Request::builder()
                        .method(method)
                        .uri(uri)
                        .body(Body::empty())
                        .unwrap(),
                ),
            )
            .await
            .unwrap();
            assert_eq!(
                res.headers().get(&LIVE_CURSOR_HEADER).unwrap(),
                "000000000003"
            );
        }
    }

    #[test]
    fn snapshot_posts_are_excluded_from_mutation_cursor_path() {
        for path in [
            "/api/runtime/operations/requests/query",
            "/api/runtime/executions/query",
            "/api/runtime/executions/summary",
            "/api/runtime/runs/query",
            "/api/runtime/capabilities/schemas",
            "/api/runtime/workflows/dry-run/prepare",
            "/api/runtime/workflows/graph/validate",
        ] {
            assert!(is_live_snapshot_post(&Method::POST, path), "POST {path}");
            assert!(!is_live_snapshot_post(&Method::GET, path), "GET {path}");
            assert!(
                !emits_live_cursor_for_mutation(&Method::POST, path),
                "snapshot POST {path} must not emit post-handler cursor"
            );
        }

        assert!(emits_live_cursor_for_mutation(
            &Method::POST,
            "/api/runtime/operations/requests/submit-batch"
        ));
        assert!(emits_live_cursor_for_mutation(
            &Method::POST,
            "/api/runtime/workflows/create"
        ));
        assert!(emits_live_cursor_for_mutation(
            &Method::PUT,
            "/api/live/clients/c1/topics"
        ));
        assert!(emits_live_cursor_for_mutation(
            &Method::PATCH,
            "/api/runtime/spaces/sp_1"
        ));
        assert!(!emits_live_cursor_for_mutation(
            &Method::POST,
            "/api/runtime/events/http/trig_1/run"
        ));
    }

    #[tokio::test]
    async fn snapshot_post_reads_pre_cursor_while_post_mutations_emit_post_cursor() {
        let bus = LiveEventBus::new(None);
        // Seed baseline cursor to 1.
        assert_eq!(
            bus.publish("acme", LiveBusEventPayload::Resync).await,
            "000000000001"
        );

        let snapshot_paths = [
            "/api/runtime/operations/requests/query",
            "/api/runtime/executions/query",
            "/api/runtime/executions/summary",
            "/api/runtime/runs/query",
            "/api/runtime/capabilities/schemas",
            "/api/runtime/workflows/dry-run/prepare",
            "/api/runtime/workflows/graph/validate",
        ];

        let mut app = Router::new();
        for path in snapshot_paths {
            let bus_for_snap = bus.clone();
            app = app.route(
                path,
                post(move || {
                    let bus = bus_for_snap.clone();
                    async move {
                        // Concurrent event published while snapshot POST query runs.
                        let _ = bus.publish("acme", LiveBusEventPayload::Resync).await;
                        "snapshot"
                    }
                }),
            );
        }

        for mut_path in [
            "/api/runtime/operations/requests/submit-batch",
            "/api/runtime/workflows/create",
        ] {
            let bus_for_mut = bus.clone();
            app = app.route(
                mut_path,
                post(move || {
                    let bus = bus_for_mut.clone();
                    async move {
                        let _ = bus.publish("acme", LiveBusEventPayload::Resync).await;
                        "mutated"
                    }
                }),
            );
        }

        let app = app.layer(from_fn_with_state(
            bus.clone(),
            live_cursor_middleware_with_bus,
        ));

        // Each snapshot POST must emit the cursor captured BEFORE its handler ran,
        // even though a concurrent bus.publish() incremented the bus inside the handler.
        for (idx, path) in snapshot_paths.iter().enumerate() {
            let expected_pre = format_cursor((idx + 1) as u64);
            let res = runtara_store_postgres::tenant_scope::scoped(
                "acme",
                app.clone().oneshot(
                    Request::builder()
                        .method(Method::POST)
                        .uri(*path)
                        .body(Body::empty())
                        .unwrap(),
                ),
            )
            .await
            .unwrap();
            assert_eq!(res.status(), StatusCode::OK, "POST {path}");
            assert_eq!(
                res.headers()
                    .get(&LIVE_CURSOR_HEADER)
                    .and_then(|v| v.to_str().ok()),
                Some(expected_pre.as_str()),
                "snapshot POST {path} must emit pre_cursor {expected_pre}"
            );
        }

        // After 7 snapshot handler publishes (from initial 1 -> 8), real POST mutations
        // must still emit post_cursor (9, then 10).
        for (mut_path, expected_post) in [
            (
                "/api/runtime/operations/requests/submit-batch",
                "000000000009",
            ),
            ("/api/runtime/workflows/create", "000000000010"),
        ] {
            let res = runtara_store_postgres::tenant_scope::scoped(
                "acme",
                app.clone().oneshot(
                    Request::builder()
                        .method(Method::POST)
                        .uri(mut_path)
                        .body(Body::empty())
                        .unwrap(),
                ),
            )
            .await
            .unwrap();
            assert_eq!(res.status(), StatusCode::OK, "POST {mut_path}");
            assert_eq!(
                res.headers()
                    .get(&LIVE_CURSOR_HEADER)
                    .and_then(|v| v.to_str().ok()),
                Some(expected_post),
                "mutation POST {mut_path} must emit post_cursor {expected_post}"
            );
        }
    }

    #[tokio::test]
    async fn nested_engine_forwarded_routes_and_tenant_paths_emit_live_cursor() {
        use axum::routing::{any, patch};
        use tower::{Layer, ServiceExt};

        let bus = LiveEventBus::new(None);
        // Seed baseline cursor to 000000000001.
        assert_eq!(
            bus.publish("acme", LiveBusEventPayload::Resync).await,
            "000000000001"
        );

        let make_nested = |prefix: &str, bus: Arc<LiveEventBus>| {
            let bus_for_handler = bus.clone();
            let inner = Router::new().fallback(any(move |req: Request| {
                let bus = bus_for_handler.clone();
                async move {
                    if matches!(
                        *req.method(),
                        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
                    ) {
                        let _ = bus.publish("acme", LiveBusEventPayload::Resync).await;
                        (StatusCode::ACCEPTED, "mutated")
                    } else {
                        // Simulate concurrent mutation starting after GET enters handler.
                        let _ = bus.publish("acme", LiveBusEventPayload::Resync).await;
                        (StatusCode::OK, "read")
                    }
                }
            }));
            Router::new()
                .nest(prefix, inner)
                .layer(from_fn_with_state(bus, live_cursor_middleware_with_bus))
        };

        let trigger_routes = make_nested("/api/runtime/triggers", bus.clone());
        let connections_tenant_routes = make_nested("/api/runtime", bus.clone());
        let tenant_routes = Router::new()
            .route(
                "/api/runtime/spaces/{spaceId}",
                patch(|| async { (StatusCode::ACCEPTED, "patched") }),
            )
            .route_layer(from_fn_with_state(
                bus.clone(),
                live_cursor_middleware_with_bus,
            ));

        let router = Router::new()
            .merge(tenant_routes)
            .merge(connections_tenant_routes)
            .merge(trigger_routes)
            .layer(from_fn(|req: Request, next: Next| async move {
                let tenant = req
                    .extensions()
                    .get::<crate::middleware::tenant_path::RequestedTenant>()
                    .map(|t| t.0.clone())
                    .unwrap_or_else(|| "acme".to_string());
                runtara_store_postgres::tenant_scope::scoped(tenant, next.run(req)).await
            }));

        let app = tower::util::MapRequestLayer::new(|req| {
            crate::middleware::tenant_path::strip_tenant_segment_with(req, |t| t == "acme")
        })
        .layer(router);

        // 1. Pre-GET cursor ordering across all 3 nested routers (GET increments bus during handler,
        //    so Live-Cursor MUST still be the pre-handler cursor!).
        for (uri, expected_pre) in [
            ("/api/runtime/acme/triggers/trig-1", "000000000001"),
            ("/api/runtime/connections", "000000000002"),
        ] {
            let get_res = app
                .clone()
                .oneshot(Request::get(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(get_res.status(), StatusCode::OK, "GET {uri}");
            assert_eq!(
                get_res.headers().get(&LIVE_CURSOR_HEADER).unwrap(),
                expected_pre,
                "pre-GET cursor ordering failed for {uri}"
            );
        }

        // 2. All mutation HTTP verbs across nested routes (both plain and tenant-prefixed)
        //    must emit post-mutation Live-Cursor.
        let cases = [
            (
                Method::POST,
                "/api/runtime/triggers/trig-1/sample",
                "000000000004",
            ),
            (
                Method::POST,
                "/api/runtime/acme/triggers/trig-1/sample",
                "000000000005",
            ),
            (Method::PUT, "/api/runtime/triggers/trig-1", "000000000006"),
            (
                Method::DELETE,
                "/api/runtime/acme/triggers/trig-1",
                "000000000007",
            ),
            (
                Method::POST,
                "/api/runtime/connections/offer",
                "000000000008",
            ),
            (
                Method::PATCH,
                "/api/runtime/acme/connections/c1",
                "000000000009",
            ),
            (
                Method::DELETE,
                "/api/runtime/connections/c1",
                "000000000010",
            ),
        ];

        for (method, uri, expected_cursor) in cases {
            let res = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method.clone())
                        .uri(uri)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::ACCEPTED, "{method} {uri}");
            assert_eq!(
                res.headers()
                    .get(&LIVE_CURSOR_HEADER)
                    .and_then(|v| v.to_str().ok()),
                Some(expected_cursor),
                "missing or wrong Live-Cursor for {method} {uri}"
            );
        }

        // Also check tenant_routes PATCH merged alongside connections_tenant_routes.
        let patch_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PATCH)
                    .uri("/api/runtime/acme/spaces/sp_1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(patch_res.status(), StatusCode::ACCEPTED);
        assert_eq!(
            patch_res.headers().get(&LIVE_CURSOR_HEADER).unwrap(),
            "000000000010"
        );
    }
}

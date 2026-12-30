// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Integration test for `NativeOutboundHttp` with sealed query-mode `http_api_key`.
//!
//! Runs in its own test binary so loopback private/HTTP test allowlists do not
//! collide with the unit test suite's private-IP refusal tests.

use std::sync::Arc;

use axum::{Router, extract::RawQuery, http::HeaderMap as AxumHeaderMap, routing::get};
use runtara_component_host::outbound_http::{ConnectionDestination, Destination, RequestOptions};
use runtara_connections::integration_compatibility::IntegrationCompatibility;
use runtara_connections::repository::connections::ConnectionWithParameters;
use runtara_connections::sealed::{Allowances, MemoryKeySource, SealedCredentials};
use runtara_connections::{ConnectionsFacade, ConnectionsState};
use runtara_environment::outbound_http::NativeOutboundHttp;
use serde_json::json;

#[tokio::test]
async fn native_outbound_http_injects_sealed_query_api_key_and_maps_conflict() {
    // SAFETY: single test in this integration binary, called before any worker
    // reads `RUNTARA_PROXY_ALLOW_HTTP_HOSTS`.
    unsafe { std::env::set_var("RUNTARA_PROXY_ALLOW_HTTP_HOSTS", "127.0.0.1") };
    runtara_connections::net::allow_loopback_for_tests();

    let recorded = Arc::new(std::sync::Mutex::new(Vec::<(String, bool)>::new()));
    let recorded_clone = Arc::clone(&recorded);
    let app = Router::new().route(
        "/v1/items",
        get(move |RawQuery(query): RawQuery, headers: AxumHeaderMap| {
            let recorded = Arc::clone(&recorded_clone);
            async move {
                let has_api_key_header = headers.contains_key("x-api-key");
                recorded
                    .lock()
                    .unwrap()
                    .push((query.unwrap_or_default(), has_api_key_header));
                "ok"
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let sealed = Arc::new(
        SealedCredentials::in_process(
            Arc::new(MemoryKeySource::default()),
            &[9_u8; 32],
            Allowances {
                private_hosts: vec![addr.to_string()],
                plain_http_hosts: vec![addr.ip().to_string()],
                ..Default::default()
            },
        )
        .unwrap(),
    );
    let secret = "sk+env&a=b";
    let base_url = format!("http://{addr}/v1");
    let stored_params = sealed
        .seal_parameters(
            "acme",
            "conn-query",
            "http_api_key",
            &json!({
                "api_key": secret,
                "send_in": "query",
                "query_param": "api_key",
                "base_url": base_url,
            }),
            None,
        )
        .await
        .unwrap()
        .expect("query-mode http_api_key seals");

    let catalog = Arc::new(runtara_dsl::agent_meta::AgentCatalog::from_agents(vec![]));
    let facade = Arc::new(ConnectionsFacade::new(ConnectionsState {
        db_pool: sqlx::PgPool::connect_lazy("postgres://unused@127.0.0.1:1/unused").unwrap(),
        redis_manager: None,
        public_base_url: String::new(),
        oauth_complete_url: None,
        http_client: reqwest::Client::new(),
        compatibility: Arc::new(IntegrationCompatibility::from_catalog(&catalog)),
        agent_catalog: catalog,
        connection_events: None,
        oauth: Default::default(),
        sealed,
        host_hooks: Arc::new(runtara_connections::config::NoOpConnectionHostHooks),
    }));
    let outbound = NativeOutboundHttp {
        facade,
        client: reqwest::Client::new(),
        stand_in_api_bases: Default::default(),
        adaptive_rate_limiting: false,
    };
    let make_connection = || ConnectionWithParameters {
        id: "conn-query".into(),
        tenant_id: Some("acme".into()),
        integration_id: Some("http_api_key".into()),
        connection_subtype: None,
        connection_parameters: Some(stored_params.clone()),
        rate_limit_config: None,
        sealed: true,
    };

    // 1. Injects sealed query param and preserves caller query params.
    let ok = outbound
        .request_unsaved(
            "acme",
            make_connection(),
            RequestOptions {
                method: "GET".into(),
                destination: Destination::Connection(ConnectionDestination {
                    connection_id: "conn-query".into(),
                    url: format!("{base_url}/items?limit=10"),
                    ai_provider: None,
                    aws_service: None,
                    endpoint: None,
                }),
                headers: vec![],
                body: None,
                timeout_ms: Some(10_000),
                max_response_bytes: None,
            },
        )
        .await
        .expect("query-mode sealed request succeeds");
    assert_eq!(ok.status, 200);
    assert_eq!(ok.body, b"ok");
    {
        let seen = recorded.lock().unwrap();
        assert_eq!(seen.len(), 1);
        let (query, has_api_key_header) = &seen[0];
        assert!(query.contains("limit=10"), "{query}");
        assert!(query.contains("api_key=sk%2Benv%26a%3Db"), "{query}");
        assert!(!has_api_key_header);
    }

    // 2. Caller sending the same query param is rejected as HTTP 400 SEAL_CONFLICT.
    let conflict = outbound
        .request_unsaved(
            "acme",
            make_connection(),
            RequestOptions {
                method: "GET".into(),
                destination: Destination::Connection(ConnectionDestination {
                    connection_id: "conn-query".into(),
                    url: format!("{base_url}/items?limit=10&api_key=caller"),
                    ai_provider: None,
                    aws_service: None,
                    endpoint: None,
                }),
                headers: vec![],
                body: None,
                timeout_ms: Some(10_000),
                max_response_bytes: None,
            },
        )
        .await
        .expect_err("conflicting query parameter must fail closed");
    assert_eq!(conflict.status, Some(400), "{conflict:?}");
    assert_eq!(conflict.code, "SEAL_CONFLICT", "{conflict:?}");
    assert_eq!(
        conflict.message,
        "Outbound request conflicts with a header, query parameter, or field managed by the connection's credentials",
        "{conflict:?}"
    );
    assert_eq!(recorded.lock().unwrap().len(), 1);

    server.abort();
}

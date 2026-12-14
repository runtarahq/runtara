// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! A connection's request, end to end without a server: the real
//! `runtara-agent-http` on the runner calls a provider through the host's
//! own outbound service (`runtara_environment::outbound_http`), which pins
//! the request to the connection's base URL and has seal send it with the
//! sealed secret. Nothing here is the server's. Needs the components
//! (`scripts/build-agent-components.sh`), `cargo build -p runtara-run`, and a
//! PostgreSQL database (`TEST_DATABASE_URL`), where the connection and seal's
//! tenant key are kept.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use runtara_component_host::{ConnectionResolverHost, OutboundHttpHost};
use runtara_connections::repository::connections::ConnectionRepository;
use runtara_connections::sealed::keys::PgKeySource;
use runtara_connections::sealed::{Allowances, SealedCredentials};
use runtara_connections::service::connections::ConnectionService;
use runtara_connections::{
    ConnectionsConfig, ConnectionsFacade, ConnectionsState, IntegrationCompatibility,
};
use runtara_environment::outbound_http::{NativeConnectionResolver, NativeOutboundHttp};
use runtara_test_runner::capability::{Call, Tested};
use runtara_test_runner::{HostServices, Settings, TestRunner};
use serde_json::json;
use sqlx::PgPool;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TENANT: &str = "runner-tenant";
const SECRET: &str = "sealed-CANARY-token";

const SCHEMA: &[&str] = &[
    "CREATE TABLE connection_data_entity (
        id VARCHAR(255) PRIMARY KEY,
        tenant_id VARCHAR(255) NOT NULL,
        title VARCHAR(255),
        connection_subtype VARCHAR(255),
        connection_parameters JSONB,
        credential_format TEXT NOT NULL DEFAULT 'cipher',
        integration_id VARCHAR(255),
        valid_until TIMESTAMPTZ,
        status VARCHAR(64),
        rate_limit_config JSONB,
        refresh_token_hash TEXT DEFAULT NULL,
        created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
        updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
        space_id TEXT,
        tags JSONB NOT NULL DEFAULT '[]'::jsonb
    )",
    "CREATE TABLE connection_defaults (
        tenant_id VARCHAR(255) NOT NULL,
        default_for VARCHAR(255) NOT NULL,
        connection_id VARCHAR(255) NOT NULL,
        created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
        updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
        PRIMARY KEY (tenant_id, default_for)
    )",
    "CREATE TABLE seal_wrapped_key (
        keyset TEXT NOT NULL,
        kid TEXT NOT NULL,
        tenant_id TEXT NOT NULL,
        public_key TEXT NOT NULL,
        created BIGINT NOT NULL,
        wrap_id TEXT NOT NULL,
        wrapped TEXT NOT NULL,
        stored_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
        PRIMARY KEY (keyset, kid)
    )",
];

/// A database of this test's own on `TEST_DATABASE_URL`'s server.
async fn database() -> PgPool {
    let url = url::Url::parse(&std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL"))
        .expect("TEST_DATABASE_URL is a URL");
    let name = format!("runner_outbound_{}", uuid::Uuid::new_v4().simple());
    let admin = PgPool::connect(url.as_str()).await.expect("the database");
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&admin)
        .await
        .expect("a database of the test's own");
    let mut own = url.clone();
    own.set_path(&name);
    let pool = PgPool::connect(own.as_str()).await.expect("its database");
    for statement in SCHEMA {
        sqlx::query(statement).execute(&pool).await.expect("schema");
    }
    pool
}

/// A provider on loopback: answers every request with JSON, and keeps the
/// head of each it got.
async fn provider() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let heads = Arc::new(Mutex::new(Vec::new()));
    let kept = heads.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let kept = kept.clone();
            tokio::spawn(async move {
                let mut read = Vec::new();
                let mut buffer = [0_u8; 4096];
                while !read.windows(4).any(|w| w == b"\r\n\r\n") {
                    match socket.read(&mut buffer).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => read.extend_from_slice(&buffer[..n]),
                    }
                }
                kept.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&read).into_owned());
                let body = br#"{"ok":true}"#;
                let answer = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(answer.as_bytes()).await;
                let _ = socket.write_all(body).await;
            });
        }
    });
    (format!("http://{address}"), heads)
}

fn components() -> PathBuf {
    std::env::var_os("RUNTARA_AGENT_COMPONENTS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/wasm32-wasip2/release")
        })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sealed_connections_request_goes_through_seal_without_a_server() {
    // The provider is on loopback, over plain HTTP.
    runtara_connections::net::allow_loopback_for_tests();
    runtara_environment::outbound_http::allow_proxy_http_loopback_for_tests();
    let pool = database().await;
    let (base_url, heads) = provider().await;
    let port = base_url.rsplit(':').next().unwrap().to_owned();
    // seal in this process, allowed to reach the provider on loopback.
    let sealed = Arc::new(
        SealedCredentials::in_process(
            Arc::new(PgKeySource::new(pool.clone())),
            &[7_u8; 32],
            Allowances {
                private_hosts: vec![format!("127.0.0.1:{port}")],
                plain_http_hosts: vec!["127.0.0.1".into()],
                ..Default::default()
            },
        )
        .unwrap(),
    );
    let compatibility = Arc::new(IntegrationCompatibility::new(HashMap::new()));
    // The connection is saved as the server saves one: its token sealed.
    let connection = ConnectionService::new(
        Arc::new(ConnectionRepository::new(pool.clone())),
        compatibility.clone(),
        sealed.clone(),
    )
    .create_connection_entering(
        serde_json::from_value(json!({
            "title": "Provider",
            "integrationId": "http_bearer",
            "connectionParameters": {"token": SECRET, "base_url": base_url},
        }))
        .unwrap(),
        TENANT,
    )
    .await
    .unwrap_or_else(|error| panic!("the connection is not saved: {error:?}"));
    let (stored,): (serde_json::Value,) =
        sqlx::query_as("SELECT connection_parameters FROM connection_data_entity WHERE id = $1")
            .bind(&connection)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(!stored.to_string().contains(SECRET), "the token is sealed");

    let facade = Arc::new(ConnectionsFacade::new(ConnectionsState::from_config(
        ConnectionsConfig {
            sealed,
            db_pool: pool,
            redis_manager: None,
            public_base_url: "http://localhost".into(),
            oauth_complete_url: None,
            http_client: runtara_connections::net::build_hardened_client(),
            compatibility,
            agent_catalog: Arc::new(runtara_dsl::agent_meta::AgentCatalog::from_agents(
                Vec::new(),
            )),
            connection_events: None,
            oauth: Default::default(),
            host_hooks: None,
        },
    )));
    let runner = TestRunner::start_with(
        Settings::default(),
        HostServices {
            outbound_http: Some(Arc::new(NativeOutboundHttp::new(
                facade.clone(),
                runtara_connections::net::build_hardened_client(),
            )) as Arc<dyn OutboundHttpHost>),
            connections: Some(
                Arc::new(NativeConnectionResolver(facade)) as Arc<dyn ConnectionResolverHost>
            ),
            ..HostServices::default()
        },
        None,
    )
    .await;

    let tested = runner
        .test_capability(
            &components(),
            TENANT,
            Call::new(
                "http",
                "http-request",
                json!({
                    "url": "/v1/ping",
                    "headers": {"Authorization": "Bearer forged-by-the-agent"}
                }),
            )
            .with_connection(&connection),
        )
        .await;
    let Tested::Returned(output) = &tested else {
        panic!("the request failed: {tested:?}");
    };
    assert_eq!(output["status_code"], 200, "{output}");

    let heads = heads.lock().unwrap().clone();
    assert_eq!(heads.len(), 1, "{heads:?}");
    let head = heads[0].to_ascii_lowercase();
    assert!(head.starts_with("get /v1/ping "), "{head}");
    // seal attached the sealed token; the agent's own header went nowhere.
    assert!(
        head.contains(&format!(
            "authorization: bearer {}",
            SECRET.to_ascii_lowercase()
        )),
        "{head}"
    );
    assert!(!head.contains("forged-by-the-agent"), "{head}");
}

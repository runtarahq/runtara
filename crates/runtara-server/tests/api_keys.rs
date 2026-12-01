// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Creating API keys against a real database: a key lists its real leading characters, and a
//! caller's live keys have names of their own.
//!
//! Requires `db-integration-tests` and `TEST_RUNTARA_SERVER_DATABASE_URL`.

use axum::extract::{Extension, State};
use axum::http::StatusCode;
use axum::response::Json;
use runtara_server::api::handlers::api_keys::{CreateApiKeyRequest, create_api_key};
use runtara_server::auth::{AuthContext, AuthMethod};
use runtara_server::authz::Role;
use runtara_server::middleware::tenant_auth::{CallerId, OrgId, Source};
use runtara_server::product_events::{EventSource, ProductEventSink};
use sqlx::PgPool;
use uuid::Uuid;

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

static CONFIG: std::sync::Once = std::sync::Once::new();

fn init_config() {
    CONFIG.call_once(|| {
        for (key, value) in [("TENANT_ID", "test-tenant"), ("VALKEY_HOST", "127.0.0.1")] {
            if std::env::var(key).is_err() {
                unsafe { std::env::set_var(key, value) };
            }
        }
        runtara_server::config::init(
            runtara_server::config::Config::from_env().expect("test configuration must load"),
        );
    });
}

async fn setup_pool() -> PgPool {
    init_config();
    let url = std::env::var("TEST_RUNTARA_SERVER_DATABASE_URL")
        .expect("db-integration-tests requires TEST_RUNTARA_SERVER_DATABASE_URL");
    let pool = PgPool::connect(&url).await.expect("connect");
    MIGRATOR.run(&pool).await.expect("migrate");
    pool
}

#[tokio::test]
async fn a_key_lists_its_real_prefix_and_its_name_is_its_own() {
    let pool = setup_pool().await;
    let tenant = format!("keys-{}", Uuid::new_v4().simple());
    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    let events = ProductEventSink::new(tx);
    let mut auth = AuthContext::new(tenant.clone(), "u_1".into(), AuthMethod::Jwt);
    auth.role = Some(Role::Owner);
    let create = |name: &str| {
        create_api_key(
            OrgId(tenant.clone()),
            CallerId("u_1".into()),
            State(pool.clone()),
            State(events.clone()),
            Extension(auth.clone()),
            Source(EventSource::Api),
            Json(CreateApiKeyRequest {
                name: name.into(),
                expires_at: None,
                scope: None,
            }),
        )
    };

    let (status, Json(made)) = create("CI deploys").await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let key = made["key"].as_str().unwrap();
    let prefix = made["key_prefix"]
        .as_str()
        .or_else(|| made["keyPrefix"].as_str())
        .unwrap();
    assert!(
        key.starts_with(prefix),
        "{prefix} is not the start of the key"
    );
    assert!(prefix.starts_with(&format!("rt_{tenant}_")), "{prefix}");

    let (status, Json(refused)) = create(" ci DEPLOYS ").await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["code"], "name_taken");

    let (status, _) = create("Nightly sync").await;
    assert_eq!(status, StatusCode::CREATED);
}

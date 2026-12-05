//! Integration test: `create_connection` assigns the correct initial status for
//! interactive-OAuth (authorization-code) connection types, driven through the
//! real `ConnectionService` against a live Postgres.
//!
//! An authorization-code connection (QuickBooks, or the generic
//! `http_oauth2_authorization_code`) created WITHOUT tokens must start
//! `REQUIRES_RECONNECTION`, so the UI surfaces the reconnect affordance instead of
//! a misleading "Connected". Provider state and status are server-managed:
//! public create rejects them, while the dedicated internal OAuth persistence
//! operation can atomically install captured tokens and activate the row.

use std::collections::HashMap;
use std::sync::Arc;

use runtara_connections::integration_compatibility::IntegrationCompatibility;
use runtara_connections::repository::connections::ConnectionRepository;
use runtara_connections::sealed::testing::without_sealed;
use runtara_connections::service::connections::ConnectionService;
use runtara_connections::types::CreateConnectionRequest;
use serde_json::json;
use sqlx::PgPool;
use testcontainers::ContainerAsync;
use testcontainers::runners::AsyncRunner;
use testcontainers_modules::postgres::Postgres;

struct PgFixture {
    pool: PgPool,
    _container: ContainerAsync<Postgres>,
}

impl PgFixture {
    async fn start() -> Self {
        let container = Postgres::default()
            .start()
            .await
            .expect("required Docker Postgres container must start");
        let host = container
            .get_host()
            .await
            .expect("required Docker Postgres host must resolve");
        let port = container
            .get_host_port_ipv4(5432)
            .await
            .expect("required Docker Postgres port must resolve");
        let url = format!("postgres://postgres:postgres@{host}:{port}/postgres");
        let pool = PgPool::connect(&url)
            .await
            .expect("required Docker Postgres must accept connections");
        // Full column set that ConnectionRepository::create writes.
        sqlx::query(
            r#"
            CREATE TABLE connection_data_entity (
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
                is_default_file_storage BOOLEAN DEFAULT FALSE,
                refresh_token_hash TEXT DEFAULT NULL,
                created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
                updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
                space_id TEXT,
                tags JSONB NOT NULL DEFAULT '[]'::jsonb
            )
            "#,
        )
        .execute(&pool)
        .await
        .expect("create required connection table");
        sqlx::query(
            r#"
            CREATE TABLE connection_defaults (
                tenant_id VARCHAR(255) NOT NULL,
                default_for VARCHAR(255) NOT NULL,
                connection_id VARCHAR(255) NOT NULL,
                PRIMARY KEY (tenant_id, default_for)
            )
            "#,
        )
        .execute(&pool)
        .await
        .expect("create required defaults table");
        Self {
            pool,
            _container: container,
        }
    }
}

fn service(pool: &PgPool) -> ConnectionService {
    let repo = Arc::new(ConnectionRepository::new(pool.clone()));
    let compat = Arc::new(IntegrationCompatibility::new(HashMap::new()));
    ConnectionService::new(
        repo,
        compat,
        runtara_connections::sealed::SealedCredentials::for_tests(),
    )
}

async fn create(svc: &ConnectionService, tenant: &str, body: serde_json::Value) -> String {
    let req: CreateConnectionRequest = serde_json::from_value(body).expect("valid request");
    svc.create_connection_entering(req, tenant)
        .await
        .expect("create connection")
}

async fn status_of(pool: &PgPool, id: &str) -> String {
    sqlx::query_scalar::<_, String>("SELECT status FROM connection_data_entity WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("fetch status")
}

/// Raw stored connection_parameters JSON, as the repository stores it.
async fn params_of(pool: &PgPool, id: &str) -> serde_json::Value {
    sqlx::query_scalar::<_, serde_json::Value>(
        "SELECT connection_parameters FROM connection_data_entity WHERE id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .expect("fetch params")
}

/// Store `parameters` as an earlier release left a connection holding them
/// after its authorization: readable. The repository refuses to store a
/// secret readable now, so they are written directly; the service seals
/// what such a connection holds readable when it is next saved.
async fn seed_provider_state(
    pool: &PgPool,
    id: &str,
    tenant: &str,
    parameters: &serde_json::Value,
) {
    let updated = sqlx::query(
        "UPDATE connection_data_entity SET connection_parameters = $3, status = 'ACTIVE', \
         credential_format = 'cipher', updated_at = NOW() WHERE id = $1 AND tenant_id = $2",
    )
    .bind(id)
    .bind(tenant)
    .bind(parameters)
    .execute(pool)
    .await
    .expect("the provider state is stored");
    assert_eq!(updated.rows_affected(), 1);
}

async fn update(svc: &ConnectionService, id: &str, tenant: &str, mut body: serde_json::Value) {
    if body.get("version").is_none() {
        let version = svc
            .get_connection(id, tenant)
            .await
            .expect("fetch update version")
            .updated_at;
        body["version"] = json!(version);
    }
    let req: runtara_connections::types::UpdateConnectionRequest =
        serde_json::from_value(body).expect("valid update request");
    svc.update_connection_entering(id, tenant, req)
        .await
        .expect("update connection");
}

#[tokio::test]
async fn create_assigns_reconnection_status_for_unauthorized_oauth() {
    let fx = PgFixture::start().await;
    let svc = service(&fx.pool);

    // A. QuickBooks, no tokens → REQUIRES_RECONNECTION (the reported bug: was ACTIVE).
    let a = create(
        &svc,
        "t",
        json!({
            "title": "qb-noauth", "integrationId": "quickbooks_online",
            "connectionParameters": {"client_id": "C", "client_secret": "S", "environment": "sandbox"}
        }),
    )
    .await;
    assert_eq!(status_of(&fx.pool, &a).await, "REQUIRES_RECONNECTION");

    // B. Provider state and caller-forged lifecycle status are not part of the
    // public create contract.
    for unsafe_body in [
        json!({
            "title": "qb-seeded", "integrationId": "quickbooks_online",
            "connectionParameters": {
                "client_id": "C", "client_secret": "S",
                "access_token": "at", "refresh_token": "rt"
            }
        }),
        json!({
            "title": "qb-explicit", "integrationId": "quickbooks_online",
            "status": "ACTIVE",
            "connectionParameters": {"client_id": "C", "client_secret": "S"}
        }),
    ] {
        let request = serde_json::from_value::<CreateConnectionRequest>(unsafe_body);
        match request {
            Err(_) => {}
            Ok(request) => assert!(svc.create_connection_entering(request, "t").await.is_err()),
        }
    }

    // C. Generic authorization-code type, no tokens → REQUIRES_RECONNECTION
    //    (params-driven: static auth_url is empty, so oauth_config presence gates it).
    let c = create(
        &svc,
        "t",
        json!({
            "title": "authcode-noauth", "integrationId": "http_oauth2_authorization_code",
            "connectionParameters": {
                "auth_url": "https://p.example.com/authorize", "token_url": "https://p.example.com/token",
                "client_id": "c", "client_secret": "s", "base_url": "https://api.example.com"
            }
        }),
    )
    .await;
    assert_eq!(status_of(&fx.pool, &c).await, "REQUIRES_RECONNECTION");

    // D. Client-credentials OAuth (no interactive consent) → ACTIVE.
    let d = create(
        &svc,
        "t",
        json!({
            "title": "clientcreds", "integrationId": "http_oauth2_client_credentials",
            "connectionParameters": {
                "token_url": "https://p.example.com/token", "client_id": "c",
                "client_secret": "s", "base_url": "https://api.example.com"
            }
        }),
    )
    .await;
    assert_eq!(status_of(&fx.pool, &d).await, "ACTIVE");
}

/// Authorization-sensitive fields are descriptor-owned. Editing one atomically
/// strips captured tokens and transitions health to REQUIRES_RECONNECTION;
/// unrelated edits keep the grant.
#[tokio::test]
async fn editing_params_applies_descriptor_owned_reauthorization() {
    let fx = PgFixture::start().await;
    let svc = service(&fx.pool);

    // --- QuickBooks (curated): environment selects a different API host and
    // therefore invalidates the captured grant. ---
    let id = create(
        &svc,
        "t",
        json!({
            "title": "qb-prod", "integrationId": "quickbooks_online",
            "connectionParameters": {
                "client_id": "QBCID", "client_secret": "QBSEC", "environment": "production"
            }
        }),
    )
    .await;
    seed_provider_state(
        &fx.pool,
        &id,
        "t",
        &json!({
            "client_id": "QBCID", "client_secret": "QBSEC", "environment": "production",
            "realm_id": "123456789", "access_token": "at-live", "refresh_token": "rt-live"
        }),
    )
    .await;

    let projection = svc
        .get_connection(&id, "t")
        .await
        .expect("safe edit projection")
        .edit_projection
        .expect("projection present");
    assert_eq!(projection.values["client_id"], "QBCID");
    assert_eq!(projection.values["realm_id"], "123456789");
    assert!(projection.values.get("client_secret").is_none());
    assert!(projection.secret_state["client_secret"].configured);
    let stale_version = projection.version.clone();

    // The canonical editor sends only changed ordinary fields. Untouched secrets
    // and provider-captured OAuth values are absent rather than blank placeholders.
    update(
        &svc,
        &id,
        "t",
        json!({
            "version": projection.version,
            "connectionParameterPatch": {
                "set": {"environment": "sandbox"},
                "write": {},
                "clear": []
            }
        }),
    )
    .await;

    let after = params_of(&fx.pool, &id).await;
    assert_eq!(
        after["environment"], "sandbox",
        "environment edit must persist"
    );
    assert!(after.get("access_token").is_none());
    assert!(after.get("refresh_token").is_none());
    assert_eq!(after["realm_id"], "123456789");
    // The untouched secret is kept, and sealed with the save.
    assert!(
        runtara_connections::sealed::is_sealed(&after["client_secret"]),
        "untouched secret is kept, sealed"
    );
    assert!(!without_sealed(&after).to_string().contains("QBSEC"));
    assert_eq!(status_of(&fx.pool, &id).await, "REQUIRES_RECONNECTION");

    let stale_request = serde_json::from_value(json!({
        "version": stale_version,
        "connectionParameterPatch": {
            "set": {"environment": "production"}
        }
    }))
    .expect("valid stale update");
    assert!(matches!(
        svc.update_connection_entering(&id, "t", stale_request)
            .await,
        Err(runtara_connections::service::connections::ServiceError::Conflict(_))
    ));

    // --- Generic params-driven authcode: an ENDPOINT change strips tokens ---
    let g = create(
        &svc,
        "t",
        json!({
            "title": "authcode", "integrationId": "http_oauth2_authorization_code",
            "connectionParameters": {
                "auth_url": "https://a.example.com/authorize", "token_url": "https://a.example.com/token",
                "client_id": "c", "client_secret": "s", "base_url": "https://api.example.com"
            }
        }),
    )
    .await;
    seed_provider_state(
        &fx.pool,
        &g,
        "t",
        &json!({
            "auth_url": "https://a.example.com/authorize", "token_url": "https://a.example.com/token",
            "client_id": "c", "client_secret": "s", "base_url": "https://api.example.com",
            "access_token": "at-g", "refresh_token": "rt-g"
        }),
    )
    .await;

    // Editing an unmarked operational preference keeps the tokens.
    update(
        &svc,
        &g,
        "t",
        json!({ "connectionParameterPatch": { "set": { "pkce": false } } }),
    )
    .await;
    let g1 = params_of(&fx.pool, &g).await;
    assert!(
        runtara_connections::sealed::is_sealed(&g1["access_token"]),
        "unmarked edit keeps tokens, sealed"
    );
    assert_eq!(g1["pkce"], false);

    // The client secret is sealed for the token endpoint it was saved with:
    // moving that endpoint needs the secret entered again.
    let moved_alone: runtara_connections::types::UpdateConnectionRequest =
        serde_json::from_value(json!({
            "version": svc.get_connection(&g, "t").await.unwrap().updated_at,
            "connectionParameterPatch": {
                "set": { "token_url": "https://other.example.com/token" }
            }
        }))
        .unwrap();
    assert!(matches!(
        svc.update_connection_entering(&g, "t", moved_alone).await,
        Err(runtara_connections::service::connections::ServiceError::ValidationError(_))
    ));
    assert_eq!(params_of(&fx.pool, &g).await, g1);

    // Changing the token_url (an endpoint) strips the captured tokens (rule E).
    update(
        &svc,
        &g,
        "t",
        json!({ "connectionParameterPatch": {
            "set": { "token_url": "https://other.example.com/token" },
            "write": { "client_secret": "s" }
        } }),
    )
    .await;
    let g2 = params_of(&fx.pool, &g).await;
    assert!(
        g2.get("access_token").is_none(),
        "endpoint change must strip tokens: {g2}"
    );
    assert!(g2.get("refresh_token").is_none());
    assert_eq!(
        status_of(&fx.pool, &g).await,
        "REQUIRES_RECONNECTION",
        "endpoint change forces reconnect"
    );
}

#[tokio::test]
async fn title_only_update_preserves_absent_defaults_tokens_and_rejects_stale_versions() {
    let fx = PgFixture::start().await;
    let svc = service(&fx.pool);
    let id = create(
        &svc,
        "t",
        json!({
            "title": "legacy-qb", "integrationId": "quickbooks_online",
            "connectionParameters": {
                "client_id": "client", "client_secret": "secret"
            }
        }),
    )
    .await;
    seed_provider_state(
        &fx.pool,
        &id,
        "t",
        &json!({
            "client_id": "client", "client_secret": "secret", "realm_id": "realm",
            "access_token": "access", "refresh_token": "refresh"
        }),
    )
    .await;
    let before = params_of(&fx.pool, &id).await;
    assert!(before.get("environment").is_none());
    assert!(before.get("scopes").is_none());
    let opened_version = svc
        .get_connection(&id, "t")
        .await
        .expect("load legacy connection")
        .updated_at;

    update(&svc, &id, "t", json!({ "title": "renamed-only" })).await;
    assert_eq!(params_of(&fx.pool, &id).await, before);
    assert_eq!(status_of(&fx.pool, &id).await, "ACTIVE");

    let stale: runtara_connections::types::UpdateConnectionRequest =
        serde_json::from_value(json!({
            "version": opened_version,
            "title": "stale-title"
        }))
        .expect("valid stale title update");
    assert!(matches!(
        svc.update_connection_entering(&id, "t", stale).await,
        Err(runtara_connections::service::connections::ServiceError::Conflict(_))
    ));
    assert_eq!(
        svc.get_connection(&id, "t").await.unwrap().title,
        "renamed-only"
    );
}

#[tokio::test]
async fn explicit_secret_replace_clear_and_forbidden_clear_are_enforced() {
    let fx = PgFixture::start().await;
    let svc = service(&fx.pool);

    let id = create(
        &svc,
        "t",
        json!({
            "title": "mcp", "integrationId": "mcp",
            "connectionParameters": {
                "url": "https://mcp.example.com",
                "auth_mode": "bearer", "bearer_token": "old-password"
            }
        }),
    )
    .await;
    let projection = svc
        .get_connection(&id, "t")
        .await
        .unwrap()
        .edit_projection
        .unwrap();
    assert!(projection.secret_state["bearer_token"].configured);
    assert!(projection.secret_state["bearer_token"].clearable);
    let before_replace = params_of(&fx.pool, &id).await;
    assert!(runtara_connections::sealed::is_sealed(
        &before_replace["bearer_token"]
    ));

    update(
        &svc,
        &id,
        "t",
        json!({
            "version": projection.version,
            "connectionParameterPatch": {
                "write": {"bearer_token": "new-password"}
            }
        }),
    )
    .await;
    // The replacement is stored sealed, and is not the secret it replaced.
    let replaced = params_of(&fx.pool, &id).await;
    assert!(runtara_connections::sealed::is_sealed(
        &replaced["bearer_token"]
    ));
    assert_ne!(replaced["bearer_token"], before_replace["bearer_token"]);
    assert!(
        !without_sealed(&replaced)
            .to_string()
            .contains("new-password")
    );

    let projection = svc
        .get_connection(&id, "t")
        .await
        .unwrap()
        .edit_projection
        .unwrap();
    update(
        &svc,
        &id,
        "t",
        json!({
            "version": projection.version,
            "connectionParameterPatch": {
                "set": {"auth_mode": "api_key"},
                "write": {"api_key_value": "key-material"},
                "clear": ["bearer_token"]
            }
        }),
    )
    .await;
    let switched = params_of(&fx.pool, &id).await;
    assert!(switched.get("bearer_token").is_none());
    assert!(runtara_connections::sealed::is_sealed(
        &switched["api_key_value"]
    ));
    assert_eq!(status_of(&fx.pool, &id).await, "ACTIVE");

    let qb = create(
        &svc,
        "t",
        json!({
            "title": "qb", "integrationId": "quickbooks_online",
            "connectionParameters": {
                "client_id": "client", "client_secret": "required-secret",
                "environment": "sandbox", "scopes": "com.intuit.quickbooks.accounting"
            }
        }),
    )
    .await;
    let version = svc
        .get_connection(&qb, "t")
        .await
        .unwrap()
        .edit_projection
        .unwrap()
        .version;
    let forbidden: runtara_connections::types::UpdateConnectionRequest =
        serde_json::from_value(json!({
            "version": version,
            "connectionParameterPatch": {
                "clear": ["client_secret"]
            }
        }))
        .unwrap();
    let before_forbidden = params_of(&fx.pool, &qb).await;
    assert!(runtara_connections::sealed::is_sealed(
        &before_forbidden["client_secret"]
    ));
    assert!(matches!(
        svc.update_connection_entering(&qb, "t", forbidden).await,
        Err(runtara_connections::service::connections::ServiceError::ValidationError(_))
    ));
    assert_eq!(params_of(&fx.pool, &qb).await, before_forbidden);
}

#[tokio::test]
async fn legacy_sftp_connection_remains_redacted_listable_and_deletable() {
    let fx = PgFixture::start().await;
    let svc = service(&fx.pool);
    let id = create(
        &svc,
        "legacy-tenant",
        json!({
            "title": "Removed integration",
            "integrationId": "mcp",
            "connectionParameters": {"url": "https://mcp.example.com", "auth_mode": "none"}
        }),
    )
    .await;
    // Simulate a row retained across the upgrade; public creation no longer
    // accepts this descriptor. Never restore an SFTP schema just to read it.
    sqlx::query("UPDATE connection_data_entity SET integration_id = 'sftp', connection_parameters = $1 WHERE id = $2")
        .bind(json!({"password": "legacy-secret-sentinel"}))
        .bind(&id)
        .execute(&fx.pool).await.unwrap();
    let connection = svc.get_connection(&id, "legacy-tenant").await.unwrap();
    assert!(
        !serde_json::to_string(&connection)
            .unwrap()
            .contains("legacy-secret-sentinel")
    );
    let listed = svc
        .list_connections("legacy-tenant", None, None)
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert!(
        !serde_json::to_string(&listed)
            .unwrap()
            .contains("legacy-secret-sentinel")
    );
    svc.delete_connection(&id, "legacy-tenant").await.unwrap();
    assert!(
        svc.list_connections("legacy-tenant", None, None)
            .await
            .unwrap()
            .is_empty()
    );
}

/// A client id held from before it was trimmed, with whitespace around it, is
/// the same client when it is pasted again without it: the grant is kept. A
/// different client id still needs a new authorization.
#[tokio::test]
async fn a_held_client_id_pasted_again_trimmed_keeps_the_grant() {
    let fx = PgFixture::start().await;
    let svc = service(&fx.pool);
    let id = create(
        &svc,
        "t",
        json!({
            "title": "qb", "integrationId": "quickbooks_online",
            "connectionParameters": {
                "client_id": "QBCID", "client_secret": "QBSEC", "environment": "production"
            }
        }),
    )
    .await;
    seed_provider_state(
        &fx.pool,
        &id,
        "t",
        &json!({
            "client_id": "QBCID \n", "client_secret": "QBSEC", "environment": "production",
            "realm_id": "123456789", "access_token": "at-live", "refresh_token": "rt-live"
        }),
    )
    .await;

    update(
        &svc,
        &id,
        "t",
        json!({"connectionParameterPatch": {"set": {"client_id": "QBCID"}, "write": {}, "clear": []}}),
    )
    .await;
    let after = params_of(&fx.pool, &id).await;
    assert_eq!(after["client_id"], "QBCID", "{after}");
    assert!(after.get("access_token").is_some(), "{after}");
    assert!(after.get("refresh_token").is_some(), "{after}");
    assert_eq!(status_of(&fx.pool, &id).await, "ACTIVE");

    update(
        &svc,
        &id,
        "t",
        // The secret is sent with the client's id, so a new client takes it again.
        json!({"connectionParameterPatch": {
            "set": {"client_id": "OTHER"}, "write": {"client_secret": "OTHERSEC"}, "clear": []
        }}),
    )
    .await;
    let after = params_of(&fx.pool, &id).await;
    assert!(after.get("access_token").is_none(), "{after}");
    assert_eq!(status_of(&fx.pool, &id).await, "REQUIRES_RECONNECTION");
}

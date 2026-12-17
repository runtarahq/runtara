//! A client-credentials connection that a refused token request flagged
//! `INVALID_CREDENTIALS` is `ACTIVE` again once a token is minted for it.
//!
//! The flag comes from the token endpoint refusing the credentials (a wrong
//! secret: `401 invalid_client`). There is no grant behind the connection and
//! no consent to go through again: the remedy is correcting the credentials,
//! or the provider accepting them again. Nothing cleared the flag, so it stayed
//! after the credentials were fixed and every call worked. An
//! authorization-code connection is the other case: its flag asks for a new
//! consent, and a refresh does not stand in for one.
//!
//! Drives `ConnectionsFacade::resolve_connection_auth`, and an edit through
//! `ConnectionService`, against a real Postgres, seal, and a wiremock token endpoint.
//!
//! Own binary: sets the loopback egress allowlist (read-once env).

use std::collections::HashMap;
use std::sync::Arc;

use runtara_connections::auth::provider_auth::ResolvedConnectionAuth;
use runtara_connections::config::OAuthOptions;
use runtara_connections::repository::connections::{ConnectionRepository, refresh_token_guard};
use runtara_connections::sealed::{Allowances, MemoryKeySource, SealedCredentials};
use runtara_connections::service::connections::ConnectionService;
use runtara_connections::types::{
    ConnectionStatus, CreateConnectionRequest, UpdateConnectionRequest,
};
use runtara_connections::{
    ConnectionsConfig, ConnectionsError, ConnectionsFacade, ConnectionsState,
    IntegrationCompatibility,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

mod pg_support;
use pg_support::TestPostgresDb;

const TENANT: &str = "acme";
const CLIENT_CREDENTIALS: &str = "http_oauth2_client_credentials";
const AUTHORIZATION_CODE: &str = "http_oauth2_authorization_code";
const RIGHT_SECRET: &str = "right-secret";
const WRONG_SECRET: &str = "wrong-secret";

fn allow_loopback() {
    runtara_connections::net::allow_loopback_for_tests();
}

struct Fixture {
    pool: PgPool,
    sealed: Arc<SealedCredentials>,
    _pg: TestPostgresDb,
}

impl Fixture {
    async fn start(provider: &MockServer) -> Self {
        let db = TestPostgresDb::with_sql(&[
            r#"CREATE TABLE connection_data_entity (
                id VARCHAR(255) PRIMARY KEY,
                tenant_id VARCHAR(255) NOT NULL,
                title VARCHAR(255) NOT NULL DEFAULT 'conn',
                integration_id VARCHAR(255),
                connection_subtype VARCHAR(255),
                connection_parameters JSONB,
                credential_format TEXT NOT NULL DEFAULT 'cipher',
                rate_limit_config JSONB,
                status VARCHAR(64) DEFAULT 'UNKNOWN'
                    -- As the server's schema allows (its migrations).
                    CHECK (status IN ('UNKNOWN', 'ACTIVE', 'REQUIRES_RECONNECTION',
                        'INVALID_CREDENTIALS', 'PENDING_CONFIRMATION')),
                refresh_token_hash TEXT DEFAULT NULL,
                created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
                valid_until TIMESTAMPTZ DEFAULT NULL,
                updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
                space_id TEXT,
                tags JSONB NOT NULL DEFAULT '[]'::jsonb
            )"#,
            // An edit through the service reads a connection's defaults.
            r#"CREATE TABLE connection_defaults (
                tenant_id VARCHAR(255) NOT NULL,
                default_for VARCHAR(255) NOT NULL,
                connection_id VARCHAR(255) NOT NULL,
                created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
                updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
                PRIMARY KEY (tenant_id, default_for)
            )"#,
        ])
        .await;
        let pool = db.pool.clone();
        let pg = db;
        let address = provider.address();
        let sealed = Arc::new(
            SealedCredentials::in_process(
                Arc::new(MemoryKeySource::default()),
                &[7_u8; 32],
                Allowances {
                    private_hosts: vec![format!("{}:{}", address.ip(), address.port())],
                    plain_http_hosts: vec![address.ip().to_string()],
                    ..Default::default()
                },
            )
            .unwrap(),
        );
        Self {
            pool,
            sealed,
            _pg: pg,
        }
    }

    fn repo(&self) -> ConnectionRepository {
        ConnectionRepository::new(self.pool.clone())
    }

    fn service(&self) -> ConnectionService {
        ConnectionService::new(
            Arc::new(self.repo()),
            Arc::new(IntegrationCompatibility::new(HashMap::new())),
            self.sealed.clone(),
        )
    }

    /// Edit a connection's parameters as a member does, through the service.
    /// Returns the parameters as a request reads them.
    async fn patch(&self, id: &str, patch: Value) -> Value {
        let service = self.service();
        let version = service
            .get_connection(id, TENANT)
            .await
            .expect("read the connection")
            .edit_projection
            .expect("a connection has an edit projection")
            .version;
        let request: UpdateConnectionRequest = serde_json::from_value(json!({
            "version": version,
            "connectionParameterPatch": patch,
        }))
        .unwrap();
        service
            .update_connection_entering(id, TENANT, request)
            .await
            .expect("edit the connection");
        self.read(id).await
    }

    fn facade(&self) -> ConnectionsFacade {
        let catalog = Arc::new(runtara_dsl::agent_meta::AgentCatalog::from_agents(vec![]));
        ConnectionsFacade::new(ConnectionsState::from_config(ConnectionsConfig {
            sealed: self.sealed.clone(),
            db_pool: self.pool.clone(),
            redis_manager: None,
            public_base_url: "https://platform.example.com".to_string(),
            oauth_complete_url: None,
            http_client: reqwest::Client::new(),
            compatibility: Arc::new(IntegrationCompatibility::from_catalog(&catalog)),
            agent_catalog: catalog,
            connection_events: None,
            oauth: OAuthOptions::default(),
            host_hooks: None,
        }))
    }

    /// Save a connection as create does: its secrets sealed. Returns the parameters as a request reads them.
    async fn create(
        &self,
        id: &str,
        integration_id: &str,
        plain: Value,
        status: ConnectionStatus,
    ) -> Value {
        let parameters = self.seal(id, integration_id, &plain).await;
        let request: CreateConnectionRequest = serde_json::from_value(json!({
            "title": id,
            "integrationId": integration_id,
            "connectionParameters": parameters,
        }))
        .unwrap();
        self.repo()
            .create(&request, TENANT, id, &status, &[])
            .await
            .expect("create the connection");
        self.read(id).await
    }

    /// Replace a connection's parameters, as an edit of its credentials does
    /// for a client-credentials type: the status is left as it is. Returns the
    /// parameters as a request reads them.
    async fn edit(&self, id: &str, integration_id: &str, plain: Value) -> Value {
        let parameters = self.seal(id, integration_id, &plain).await;
        sqlx::query(
            "UPDATE connection_data_entity \
             SET connection_parameters = $2, credential_format = 'seal', updated_at = NOW() \
             WHERE id = $1",
        )
        .bind(id)
        .bind(parameters)
        .execute(&self.pool)
        .await
        .expect("edit the connection");
        self.read(id).await
    }

    async fn seal(&self, id: &str, integration_id: &str, plain: &Value) -> Value {
        self.sealed
            .seal_parameters(TENANT, id, integration_id, plain, None)
            .await
            .expect("the connection's secrets are sealed")
            .expect("the connection has secrets to seal")
    }

    async fn read(&self, id: &str) -> Value {
        self.repo()
            .get_with_parameters(id, TENANT)
            .await
            .expect("read the connection")
            .and_then(|connection| connection.connection_parameters)
            .expect("the connection has parameters")
    }

    async fn status(&self, id: &str) -> String {
        sqlx::query_scalar("SELECT status FROM connection_data_entity WHERE id = $1")
            .bind(id)
            .fetch_one(&self.pool)
            .await
            .expect("read the connection status")
    }

    async fn set_status(&self, id: &str, status: ConnectionStatus) {
        sqlx::query("UPDATE connection_data_entity SET status = $2 WHERE id = $1")
            .bind(id)
            .bind(status.as_str())
            .execute(&self.pool)
            .await
            .expect("set the connection status");
    }

    async fn resolve(
        &self,
        id: &str,
        integration_id: &str,
        parameters: &Value,
    ) -> Result<ResolvedConnectionAuth, ConnectionsError> {
        self.facade()
            .resolve_connection_auth(id, TENANT, integration_id, parameters, &mut HashMap::new())
            .await
    }
}

/// A token endpoint that refuses the wrong secret and grants the right one.
async fn token_endpoint(provider: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains(format!(
            "client_secret={WRONG_SECRET}"
        )))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({
            "error": "invalid_client", "error_description": "Client authentication failed"
        })))
        .mount(provider)
        .await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains(format!(
            "client_secret={RIGHT_SECRET}"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "minted", "token_type": "Bearer", "expires_in": 3600
        })))
        .mount(provider)
        .await;
}

fn client_credentials(provider: &MockServer, secret: &str) -> Value {
    json!({
        "token_url": format!("{}/token", provider.uri()),
        "base_url": format!("{}/api", provider.uri()),
        "client_id": "cid",
        "client_secret": secret,
        "scope": "read",
    })
}

async fn mint_count(provider: &MockServer) -> usize {
    provider
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|request| request.url.path() == "/token")
        .count()
}

#[tokio::test]
async fn corrected_credentials_make_the_connection_active_on_its_next_mint() {
    allow_loopback();
    let provider = MockServer::start().await;
    token_endpoint(&provider).await;
    let fixture = Fixture::start(&provider).await;
    let id = "conn-cc-corrected";

    let wrong = fixture
        .create(
            id,
            CLIENT_CREDENTIALS,
            client_credentials(&provider, WRONG_SECRET),
            ConnectionStatus::Active,
        )
        .await;
    let Err(error) = fixture.resolve(id, CLIENT_CREDENTIALS, &wrong).await else {
        panic!("a wrong secret must not get a token");
    };
    assert!(error.to_string().contains("invalid_client"), "{error}");
    assert_eq!(
        fixture.status(id).await,
        "INVALID_CREDENTIALS",
        "a refused secret flags the connection"
    );

    // The secret is corrected behind the service's back; the flag stays.
    let right = fixture
        .edit(
            id,
            CLIENT_CREDENTIALS,
            client_credentials(&provider, RIGHT_SECRET),
        )
        .await;
    assert_eq!(fixture.status(id).await, "INVALID_CREDENTIALS");

    let resolved = fixture
        .resolve(id, CLIENT_CREDENTIALS, &right)
        .await
        .expect("the corrected secret gets a token");
    assert!(resolved.token_minted);
    assert_eq!(
        fixture.status(id).await,
        "ACTIVE",
        "a token minted for the connection's credentials clears the flag"
    );
}

#[tokio::test]
async fn a_mint_for_parameters_the_connection_no_longer_holds_leaves_it_flagged() {
    // A request that read the parameters before an edit can mint after it:
    // that says nothing about the credentials the connection holds now.
    allow_loopback();
    let provider = MockServer::start().await;
    token_endpoint(&provider).await;
    let fixture = Fixture::start(&provider).await;
    let id = "conn-cc-stale-read";

    let read_before_the_edit = fixture
        .create(
            id,
            CLIENT_CREDENTIALS,
            client_credentials(&provider, RIGHT_SECRET),
            ConnectionStatus::RequiresReconnection,
        )
        .await;
    fixture
        .edit(
            id,
            CLIENT_CREDENTIALS,
            client_credentials(&provider, WRONG_SECRET),
        )
        .await;

    let resolved = fixture
        .resolve(id, CLIENT_CREDENTIALS, &read_before_the_edit)
        .await
        .expect("the secret read before the edit gets a token");
    assert!(resolved.token_minted);
    assert_eq!(fixture.status(id).await, "REQUIRES_RECONNECTION");
}

#[tokio::test]
async fn a_kept_token_leaves_the_status_alone() {
    // Only a token the endpoint issues now says the credentials work; a kept
    // one was minted earlier. It also keeps requests free of status writes.
    allow_loopback();
    let provider = MockServer::start().await;
    token_endpoint(&provider).await;
    let fixture = Fixture::start(&provider).await;
    let id = "conn-cc-kept-token";

    let parameters = fixture
        .create(
            id,
            CLIENT_CREDENTIALS,
            client_credentials(&provider, RIGHT_SECRET),
            ConnectionStatus::Active,
        )
        .await;
    let first = fixture
        .resolve(id, CLIENT_CREDENTIALS, &parameters)
        .await
        .expect("the first request mints");
    assert!(first.token_minted);

    fixture
        .set_status(id, ConnectionStatus::RequiresReconnection)
        .await;
    let second = fixture
        .resolve(id, CLIENT_CREDENTIALS, &parameters)
        .await
        .expect("the second request uses the kept token");
    assert!(!second.token_minted);
    assert_eq!(mint_count(&provider).await, 1);
    assert_eq!(fixture.status(id).await, "REQUIRES_RECONNECTION");
}

#[tokio::test]
async fn an_authorization_code_connection_stays_flagged_after_a_refresh() {
    allow_loopback();
    let provider = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .and(body_string_contains("grant_type=refresh_token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "at-2", "refresh_token": "rt-2", "expires_in": 3600
        })))
        .expect(1)
        .mount(&provider)
        .await;
    let fixture = Fixture::start(&provider).await;
    let id = "conn-ac-flagged";

    let parameters = fixture
        .create(
            id,
            AUTHORIZATION_CODE,
            json!({
                "auth_url": format!("{}/oauth/authorize", provider.uri()),
                "token_url": format!("{}/oauth/token", provider.uri()),
                "client_id": "cid",
                "client_secret": "csec",
                "base_url": format!("{}/api", provider.uri()),
                "access_token": "at-1",
                "refresh_token": "rt-1",
                "token_expires_at": "2020-01-01T00:00:00Z",
            }),
            ConnectionStatus::RequiresReconnection,
        )
        .await;
    // The rotation guard a stored refresh token carries.
    sqlx::query("UPDATE connection_data_entity SET refresh_token_hash = $2 WHERE id = $1")
        .bind(id)
        .bind(refresh_token_guard(&parameters["refresh_token"]))
        .execute(&fixture.pool)
        .await
        .unwrap();

    let resolved = fixture
        .resolve(id, AUTHORIZATION_CODE, &parameters)
        .await
        .expect("the refresh succeeds");
    assert!(
        resolved.rotated_sealed.is_some(),
        "the token endpoint must have been asked for this test to mean anything"
    );
    assert!(!resolved.token_minted);
    assert_eq!(
        fixture.status(id).await,
        "REQUIRES_RECONNECTION",
        "only a new consent clears an authorization-code connection's flag"
    );
}

#[tokio::test]
async fn a_refusal_of_parameters_the_connection_no_longer_holds_leaves_it_alone() {
    // A request that read the parameters before an edit can be refused after
    // it: that says nothing about the credentials the connection holds now,
    // and must not flag a connection a corrected secret made active.
    allow_loopback();
    let provider = MockServer::start().await;
    token_endpoint(&provider).await;
    let fixture = Fixture::start(&provider).await;
    let id = "conn-cc-stale-refusal";

    let read_before_the_edit = fixture
        .create(
            id,
            CLIENT_CREDENTIALS,
            client_credentials(&provider, WRONG_SECRET),
            ConnectionStatus::Active,
        )
        .await;
    fixture
        .edit(
            id,
            CLIENT_CREDENTIALS,
            client_credentials(&provider, RIGHT_SECRET),
        )
        .await;

    let Err(error) = fixture
        .resolve(id, CLIENT_CREDENTIALS, &read_before_the_edit)
        .await
    else {
        panic!("the secret read before the edit must not get a token");
    };
    assert!(error.to_string().contains("invalid_client"), "{error}");
    assert_eq!(fixture.status(id).await, "ACTIVE");
}

#[tokio::test]
async fn an_edited_secret_is_tried_on_the_next_request() {
    // The kept token is filed under a key that leaves the secret out. Kept
    // past an edit, it would stand in for the edited secret until it expired,
    // and the status would say nothing about that secret meanwhile.
    allow_loopback();
    let provider = MockServer::start().await;
    token_endpoint(&provider).await;
    let fixture = Fixture::start(&provider).await;
    let id = "conn-cc-edited";

    let right = fixture
        .create(
            id,
            CLIENT_CREDENTIALS,
            client_credentials(&provider, RIGHT_SECRET),
            ConnectionStatus::Active,
        )
        .await;
    fixture
        .resolve(id, CLIENT_CREDENTIALS, &right)
        .await
        .expect("the right secret gets a token");

    let wrong = fixture
        .patch(id, json!({"write": {"client_secret": WRONG_SECRET}}))
        .await;
    let Err(error) = fixture.resolve(id, CLIENT_CREDENTIALS, &wrong).await else {
        panic!("the edited secret is tried, not the token the old one got");
    };
    assert!(error.to_string().contains("invalid_client"), "{error}");
    assert_eq!(mint_count(&provider).await, 2);
    assert_eq!(fixture.status(id).await, "INVALID_CREDENTIALS");
}

#[tokio::test]
async fn a_patch_that_changes_nothing_keeps_the_token() {
    // Only a change of the parameters can make the kept token wrong.
    allow_loopback();
    let provider = MockServer::start().await;
    token_endpoint(&provider).await;
    let fixture = Fixture::start(&provider).await;
    let id = "conn-cc-no-op-edit";

    let parameters = fixture
        .create(
            id,
            CLIENT_CREDENTIALS,
            client_credentials(&provider, RIGHT_SECRET),
            ConnectionStatus::Active,
        )
        .await;
    fixture
        .resolve(id, CLIENT_CREDENTIALS, &parameters)
        .await
        .expect("the right secret gets a token");

    for patch in [json!({}), json!({"set": {"scope": "read"}})] {
        let unchanged = fixture.patch(id, patch).await;
        let resolved = fixture
            .resolve(id, CLIENT_CREDENTIALS, &unchanged)
            .await
            .expect("the kept token is used");
        assert!(!resolved.token_minted);
    }
    assert_eq!(mint_count(&provider).await, 1);
}

#[tokio::test]
async fn a_secret_entered_again_gets_a_new_token() {
    // Sealed again, a secret is a change even when it is the same one: the
    // member says to use it, so it is tried.
    allow_loopback();
    let provider = MockServer::start().await;
    token_endpoint(&provider).await;
    let fixture = Fixture::start(&provider).await;
    let id = "conn-cc-secret-again";

    let parameters = fixture
        .create(
            id,
            CLIENT_CREDENTIALS,
            client_credentials(&provider, RIGHT_SECRET),
            ConnectionStatus::Active,
        )
        .await;
    fixture
        .resolve(id, CLIENT_CREDENTIALS, &parameters)
        .await
        .expect("the right secret gets a token");

    let entered_again = fixture
        .patch(id, json!({"write": {"client_secret": RIGHT_SECRET}}))
        .await;
    let resolved = fixture
        .resolve(id, CLIENT_CREDENTIALS, &entered_again)
        .await
        .expect("the secret entered again gets a token");
    assert!(resolved.token_minted);
    assert_eq!(mint_count(&provider).await, 2);
}

#[tokio::test]
async fn a_flag_that_lands_while_the_restore_checks_wins() {
    // The restore reads the row, compares its parameters, then writes. A
    // refusal flagging the row again in between leaves the same status and
    // parameters, only a new version: the restore must not undo it.
    allow_loopback();
    let provider = MockServer::start().await;
    token_endpoint(&provider).await;
    let fixture = Fixture::start(&provider).await;
    let id = "conn-cc-flag-meanwhile";

    let parameters = fixture
        .create(
            id,
            CLIENT_CREDENTIALS,
            client_credentials(&provider, RIGHT_SECRET),
            ConnectionStatus::RequiresReconnection,
        )
        .await;

    // The flag, held uncommitted: the restore's read sees the row as it was,
    // and its write waits for this one.
    let mut flag = fixture.pool.begin().await.unwrap();
    sqlx::query(
        "UPDATE connection_data_entity \
         SET status = 'REQUIRES_RECONNECTION', updated_at = clock_timestamp() WHERE id = $1",
    )
    .bind(id)
    .execute(&mut *flag)
    .await
    .unwrap();

    let repo = fixture.repo();
    let restore = tokio::spawn(async move {
        repo.mark_accepted(
            id,
            TENANT,
            &parameters,
            &[ConnectionStatus::RequiresReconnection],
        )
        .await
    });
    wait_for_a_blocked_update(&fixture.pool).await;
    flag.commit().await.unwrap();

    assert_eq!(restore.await.unwrap().unwrap(), 0);
    assert_eq!(fixture.status(id).await, "REQUIRES_RECONNECTION");
}

#[tokio::test]
async fn a_mint_makes_a_new_or_refused_connection_active() {
    // A token minted now is the proof a new or refused secret lacked.
    allow_loopback();
    let provider = MockServer::start().await;
    token_endpoint(&provider).await;
    let fixture = Fixture::start(&provider).await;

    for status in [
        ConnectionStatus::Unknown,
        ConnectionStatus::InvalidCredentials,
    ] {
        let id = format!("conn-cc-{}", status.as_str().to_lowercase());
        let parameters = fixture
            .create(
                &id,
                CLIENT_CREDENTIALS,
                client_credentials(&provider, RIGHT_SECRET),
                status.clone(),
            )
            .await;
        let resolved = fixture
            .resolve(&id, CLIENT_CREDENTIALS, &parameters)
            .await
            .expect("the right secret gets a token");
        assert!(resolved.token_minted);
        assert_eq!(fixture.status(&id).await, "ACTIVE", "{}", status.as_str());
    }
}

#[tokio::test]
async fn a_mint_leaves_a_connection_awaiting_confirmation_alone() {
    // A confirmation is a member's to give; a token says nothing about it.
    allow_loopback();
    let provider = MockServer::start().await;
    token_endpoint(&provider).await;
    let fixture = Fixture::start(&provider).await;
    let id = "conn-cc-pending";

    let parameters = fixture
        .create(
            id,
            CLIENT_CREDENTIALS,
            client_credentials(&provider, RIGHT_SECRET),
            ConnectionStatus::PendingConfirmation,
        )
        .await;
    let resolved = fixture
        .resolve(id, CLIENT_CREDENTIALS, &parameters)
        .await
        .expect("the right secret gets a token");
    assert!(resolved.token_minted);
    assert_eq!(fixture.status(id).await, "PENDING_CONFIRMATION");
}

#[tokio::test]
async fn a_status_flip_leaves_the_edit_version_alone() {
    // `updated_at` is the version an open edit is checked against: a status
    // the provider's answer set is no edit, and must not turn that save into
    // a conflict.
    allow_loopback();
    let provider = MockServer::start().await;
    token_endpoint(&provider).await;
    let fixture = Fixture::start(&provider).await;
    let id = "conn-cc-version";

    let parameters = fixture
        .create(
            id,
            CLIENT_CREDENTIALS,
            client_credentials(&provider, RIGHT_SECRET),
            ConnectionStatus::Unknown,
        )
        .await;
    let version = || async {
        sqlx::query_scalar::<_, chrono::DateTime<chrono::Utc>>(
            "SELECT updated_at FROM connection_data_entity WHERE id = $1",
        )
        .bind(id)
        .fetch_one(&fixture.pool)
        .await
        .unwrap()
    };
    let before = version().await;

    let repo = fixture.repo();
    assert_eq!(repo.mark_refused(id, TENANT, &parameters).await.unwrap(), 1);
    assert_eq!(fixture.status(id).await, "INVALID_CREDENTIALS");
    assert_eq!(
        repo.mark_accepted(
            id,
            TENANT,
            &parameters,
            &[ConnectionStatus::InvalidCredentials]
        )
        .await
        .unwrap(),
        1
    );
    assert_eq!(fixture.status(id).await, "ACTIVE");
    assert_eq!(version().await, before);
}

/// Wait until an update of a connection waits on a row lock.
async fn wait_for_a_blocked_update(pool: &PgPool) {
    for _ in 0..200 {
        let blocked: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE wait_event_type = 'Lock' AND query LIKE '%UPDATE connection_data_entity%'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        if blocked > 0 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("the restore never reached its write");
}

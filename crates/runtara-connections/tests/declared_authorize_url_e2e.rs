//! Integration test: a declared authorization-code type drives its authorize
//! URL through the real `OAuthService::start`, against a live Postgres and
//! Valkey. The endpoint, scopes, PKCE, the parameters appended to the
//! authorize URL, and a field sent as `redirect_uri` all come from the
//! declaration, with no provider-specific code in the flow.

use redis::AsyncCommands;
use runtara_connections::conformance::examples;
use runtara_connections::service::oauth::{OAuthError, OAuthService, StartBinding};
use runtara_connections::service::oauth_flow::FlowStore;
use sqlx::PgPool;

mod pg_support;
mod valkey_support;
use pg_support::TestPostgresDb;

const CRM: &str = examples::CRM;
const REDIRECT_NAME: &str = "Example_App-Redirect-abcdefgh";

struct PgFixture {
    pool: PgPool,
    _db: TestPostgresDb,
}

impl PgFixture {
    async fn start() -> Self {
        // Minimal schema for starting a flow: the columns get_with_parameters reads.
        let db = TestPostgresDb::with_sql(&[r#"
            CREATE TABLE connection_data_entity (
                id VARCHAR(255) PRIMARY KEY,
                tenant_id VARCHAR(255) NOT NULL,
                integration_id VARCHAR(255),
                connection_subtype VARCHAR(255),
                connection_parameters JSONB,
                credential_format TEXT NOT NULL DEFAULT 'cipher',
                status VARCHAR(50) NOT NULL DEFAULT 'UNKNOWN',
                rate_limit_config JSONB
            )
            "#])
        .await;
        let pool = db.pool.clone();
        Self { pool, _db: db }
    }

    async fn insert(
        &self,
        id: &str,
        tenant: &str,
        integration_id: &str,
        params: serde_json::Value,
    ) {
        sqlx::query(
            "INSERT INTO connection_data_entity (id, tenant_id, integration_id, connection_parameters) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(id)
        .bind(tenant)
        .bind(integration_id)
        .bind(params)
        .execute(&self.pool)
        .await
        .expect("insert connection");
    }
}

#[tokio::test]
async fn a_declared_types_authorize_url_is_descriptor_driven() {
    examples::register();
    let fixture = PgFixture::start().await;
    let valkey = valkey_support::ValkeyFixture::start().await;
    let tenant = format!("tenant_books_{}", uuid::Uuid::new_v4().simple());
    fixture
        .insert(
            "conn_books",
            &tenant,
            examples::BOOKS,
            serde_json::json!({ "client_id": "BOOKSCID", "client_secret": "BOOKSSEC" }),
        )
        .await;

    let service = OAuthService::new(
        fixture.pool.clone(),
        "https://platform.example.com".to_string(),
        runtara_connections::sealed::SealedCredentials::for_tests(),
    )
    .with_flows(valkey.manager.clone());

    let flow = service
        .start("conn_books", &tenant, StartBinding::Browser)
        .await
        .expect("generate the authorize url");
    let url = flow.authorization_url.clone();

    // The authorization endpoint comes from the declaration.
    assert!(
        url.starts_with("https://auth.example.com/oauth2/authorize?"),
        "unexpected authorize URL: {url}"
    );
    // response_type=code is mandatory for the auth-code grant (RFC 6749 §4.1.1).
    assert!(url.contains("response_type=code"), "url: {url}");
    assert!(url.contains("client_id=BOOKSCID"), "url: {url}");
    // Default scopes from the declaration.
    assert!(url.contains("scope=accounting"), "url: {url}");
    // Tenant-scoped callback built from public_base_url + tenant id.
    let expected_redirect = format!(
        "redirect_uri=https%3A%2F%2Fplatform.example.com%2Fapi%2Foauth%2F{tenant}%2Fcallback"
    );
    assert!(url.contains(&expected_redirect), "url: {url}");
    assert!(url.contains("state="), "url: {url}");
    // PKCE (RFC 7636): the declaration requires it, so the authorize URL
    // carries an S256 code_challenge.
    assert!(url.contains("code_challenge="), "url: {url}");
    assert!(url.contains("code_challenge_method=S256"), "url: {url}");

    // The flow was stored, under the tenant, with a PKCE verifier for the
    // callback to send.
    let mut valkey = valkey.manager.clone();
    let records: Vec<String> = valkey
        .keys(format!("{tenant}:oauth_state:*"))
        .await
        .expect("list flow records");
    let [record_key] = records.as_slice() else {
        panic!("one flow record under {tenant}: {records:?}");
    };
    let record: String = valkey.get(record_key).await.expect("read flow record");
    let record: serde_json::Value = serde_json::from_str(&record).expect("flow record");
    assert_eq!(record["connection_id"], "conn_books");
    assert!(
        record["code_verifier"]
            .as_str()
            .is_some_and(|v| v.len() == 43),
        "a PKCE verifier must be kept with the flow"
    );
}

#[tokio::test]
async fn a_declared_type_authorizes_in_its_region_and_sends_its_redirect_name() {
    examples::register();
    let fixture = PgFixture::start().await;
    let valkey = valkey_support::ValkeyFixture::start().await;
    let tenant = "tenant_crm";
    let service = OAuthService::new(
        fixture.pool.clone(),
        "https://platform.example.com".to_string(),
        runtara_connections::sealed::SealedCredentials::for_tests(),
    )
    .with_flows(valkey.manager.clone());

    for (id, region, auth_url) in [
        (
            "conn_crm_us",
            "us",
            "https://accounts.crm.example.com/oauth/authorize?",
        ),
        (
            "conn_crm_eu",
            "eu",
            "https://accounts.crm.example.eu/oauth/authorize?",
        ),
    ] {
        fixture
            .insert(
                id,
                tenant,
                CRM,
                serde_json::json!({
                    "client_id": "CRMCID",
                    "client_secret": "CRMSEC",
                    "redirect_name": format!(" {REDIRECT_NAME} "),
                    "region": region,
                }),
            )
            .await;
        let started = service
            .start(id, tenant, StartBinding::Browser)
            .await
            .expect("generate the authorize url");
        let url = &started.authorization_url;
        assert!(url.starts_with(auth_url), "{region}: {url}");
        assert!(url.contains("client_id=CRMCID"), "url: {url}");
        assert!(url.contains("scope=crm.read%20crm.write"), "url: {url}");
        // The declaration's own parameters go last, as written.
        assert!(
            url.ends_with("&access_type=offline&prompt=consent"),
            "url: {url}"
        );
        assert_eq!(url.matches('?').count(), 1, "url: {url}");
        // The redirect's name goes as `redirect_uri`; the user still comes
        // back to runtara's callback, the URL registered under that name.
        assert!(
            url.contains(&format!("&redirect_uri={REDIRECT_NAME}&")),
            "url: {url}"
        );
        assert!(!url.contains("platform.example.com"), "url: {url}");
        assert_eq!(
            started.redirect_uri,
            format!("https://platform.example.com/api/oauth/{tenant}/callback")
        );
        // The code exchange sends what the authorize URL sent.
        let flow = FlowStore::new(valkey.manager.clone())
            .take(tenant, &started.state)
            .await
            .expect("read the flow")
            .expect("the flow is stored");
        assert_eq!(flow.redirect_uri, REDIRECT_NAME);
    }

    // Without the redirect's name, the provider would refuse the
    // authorization: nothing starts.
    for (id, params) in [
        (
            "conn_crm_no_name",
            serde_json::json!({ "client_id": "App", "region": "us" }),
        ),
        (
            "conn_crm_blank_name",
            serde_json::json!({ "client_id": "App", "region": "us", "redirect_name": "  " }),
        ),
    ] {
        fixture.insert(id, tenant, CRM, params).await;
        let err = service
            .start(id, tenant, StartBinding::Browser)
            .await
            .expect_err("no redirect name");
        assert!(
            matches!(&err, OAuthError::MissingParameter(field) if field == "redirect_name"),
            "{id}: {err:?}"
        );
    }
}

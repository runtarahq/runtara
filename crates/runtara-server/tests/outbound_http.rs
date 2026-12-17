//! Native outbound service coverage with persisted connections and loopback providers.
//!
//! This starts a real Rustls server that refuses unauthenticated clients, then
//! calls the native outbound service with a persisted connection. A 200 proves all of the
//! security-critical seams: form/save validation, PEM parsing, custom CA trust,
//! client-certificate presentation, and selection of the mTLS reqwest client.

use std::collections::HashMap;
use std::sync::{Arc, Once};
use std::time::Duration;

use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, ExtendedKeyUsagePurpose, IsCa, KeyPair,
    KeyUsagePurpose,
};
use runtara_component_host::outbound_http::{
    ConnectionDestination, Destination, OutboundContext, OutboundHttpHost, RequestOptions,
};
use runtara_connections::repository::connections::ConnectionRepository;
use runtara_connections::sealed::testing::without_sealed;
use runtara_connections::service::connections::{ConnectionService, ServiceError};
use runtara_connections::{
    ConnectionsConfig, ConnectionsFacade, ConnectionsState, CreateConnectionRequest,
    IntegrationCompatibility,
};
use runtara_environment::outbound_http::NativeOutboundHttp;
use serde_json::json;
use sqlx::PgPool;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::{
    RootCertStore, ServerConfig, pki_types::PrivateKeyDer, server::WebPkiClientVerifier,
};
use uuid::Uuid;

async fn test_db() -> runtara_store_postgres::test_db::TestDatabase {
    runtara_server::test_db::server_db().await
}

/// A declared object store whose account key seal signs with (Shared Key).
const BLOBS: &str = "server_blobs";
fn allow_local_egress_for_this_test_binary() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // Allow loopback egress and plain HTTP on loopback without mutating
        // process environment variables.
        runtara_connections::net::allow_loopback_for_tests();
        runtara_environment::outbound_http::allow_proxy_http_loopback_for_tests();
        runtara_server::config::init_with_overrides(&[
            ("TENANT_ID", "native_outbound_test"),
            // Databases a test reaches are its own, on loopback.
            ("RUNTARA_DATABASE_CONNECTION_GUARD", "off"),
            ("RUNTARA_MCP_SESSION_STORE", "local"),
            ("ADAPTIVE_RATE_LIMITING", "true"),
        ]);
    });
}

fn init_server_config() {
    allow_local_egress_for_this_test_binary();
}

fn compatibility() -> Arc<IntegrationCompatibility> {
    Arc::new(IntegrationCompatibility::new(HashMap::new()))
}

fn facade(pool: PgPool, compatibility: Arc<IntegrationCompatibility>) -> ConnectionsFacade {
    facade_with_redis(pool, compatibility, None)
}

fn facade_with_redis(
    pool: PgPool,
    compatibility: Arc<IntegrationCompatibility>,
    redis_manager: Option<redis::aio::ConnectionManager>,
) -> ConnectionsFacade {
    ConnectionsFacade::new(ConnectionsState::from_config(ConnectionsConfig {
        sealed: runtara_connections::sealed::SealedCredentials::for_tests(),
        db_pool: pool,
        redis_manager,
        public_base_url: "http://localhost".to_string(),
        oauth_complete_url: None,
        http_client: runtara_connections::net::build_hardened_client(),
        compatibility,
        agent_catalog: Arc::new(runtara_dsl::agent_meta::AgentCatalog::from_agents(
            Vec::new(),
        )),
        connection_events: None,
        oauth: Default::default(),
        host_hooks: None,
    }))
}

struct MtlsFixture {
    base_url: String,
    client_certificate_pem: String,
    client_private_key_pem: String,
    server_ca_pem: String,
    server: tokio::task::JoinHandle<()>,
}

async fn mtls_fixture() -> MtlsFixture {
    let _ = tokio_rustls::rustls::crypto::ring::default_provider().install_default();

    let mut ca_params = CertificateParams::new(Vec::<String>::new()).expect("CA params");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::KeyCertSign,
    ];
    let ca = CertifiedIssuer::self_signed(ca_params, KeyPair::generate().expect("CA key"))
        .expect("self-signed CA");

    let mut server_params =
        CertificateParams::new(vec!["127.0.0.1".to_string()]).expect("server params");
    server_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let server_key = KeyPair::generate().expect("server key");
    let server_cert = server_params
        .signed_by(&server_key, &ca)
        .expect("server certificate");

    let mut client_params = CertificateParams::new(Vec::<String>::new()).expect("client params");
    client_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    let client_key = KeyPair::generate().expect("client key");
    let client_cert = client_params
        .signed_by(&client_key, &ca)
        .expect("client certificate");

    let mut roots = RootCertStore::empty();
    roots.add(ca.der().clone()).expect("add test CA");
    let verifier = WebPkiClientVerifier::builder(Arc::new(roots))
        .build()
        .expect("require a client certificate");
    let server_config = ServerConfig::builder()
        .with_client_cert_verifier(verifier)
        .with_single_cert(
            vec![server_cert.der().clone()],
            PrivateKeyDer::Pkcs8(server_key.serialize_der().into()),
        )
        .expect("server TLS configuration");
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind TLS server");
    let address = listener.local_addr().expect("TLS server address");
    let acceptor = TlsAcceptor::from(Arc::new(server_config));
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept TLS connection");
        let mut stream = acceptor.accept(stream).await.expect("mTLS handshake");
        let mut request = [0_u8; 4096];
        let bytes = stream.read(&mut request).await.expect("read HTTP request");
        assert!(
            std::str::from_utf8(&request[..bytes])
                .expect("HTTP request text")
                .starts_with("GET /whoami HTTP/1.1"),
            "proxy should pin the relative request under the configured base URL"
        );
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 13\r\nconnection: close\r\n\r\n{\"mtls\":true}",
            )
            .await
            .expect("write HTTP response");
        stream.flush().await.expect("flush HTTP response");
    });

    MtlsFixture {
        base_url: format!("https://127.0.0.1:{}", address.port()),
        client_certificate_pem: client_cert.pem(),
        client_private_key_pem: client_key.serialize_pem(),
        server_ca_pem: ca.pem(),
        server,
    }
}

#[tokio::test]
async fn an_mtls_connections_certificates_are_checked_at_save_and_its_key_is_sealed() {
    allow_local_egress_for_this_test_binary();
    init_server_config();
    let _db = test_db().await;
    let pool = _db.pool.clone();
    let tenant_id = format!("mtls-{}", Uuid::new_v4());
    let MtlsFixture {
        base_url,
        client_certificate_pem,
        client_private_key_pem: _,
        server_ca_pem,
        server,
    } = mtls_fixture().await;
    let compatibility = compatibility();
    let service = ConnectionService::new(
        Arc::new(ConnectionRepository::new(pool.clone())),
        compatibility.clone(),
        runtara_connections::sealed::SealedCredentials::for_tests(),
    );

    let request = |title: &str, certificate: String, key: String| CreateConnectionRequest {
        title: format!("{title} {}", &Uuid::new_v4().to_string()[..8]),
        connection_subtype: None,
        connection_parameters: Some(json!({
            "base_url": base_url.clone(),
            "client_certificate_pem": certificate,
            "client_private_key_pem": key,
            "server_ca_pem": server_ca_pem.clone(),
        })),
        integration_id: Some("http_mtls".to_string()),
        rate_limit_config: None,
        valid_until: None,
        default_for: None,
        connection_id: None,
        sealed_secrets: None,
        space_id: None,
        tags: None,
    };
    let another_key = || {
        KeyPair::generate()
            .expect("different client key")
            .serialize_pem()
    };

    // The certificates are not secret, and are still checked as the
    // connection is saved: one that is no certificate is refused.
    let unreadable = service
        .create_connection_entering(
            request(
                "mTLS no certificate",
                "-----BEGIN CERTIFICATE-----\nnot a certificate\n-----END CERTIFICATE-----\n"
                    .to_string(),
                another_key(),
            ),
            &tenant_id,
        )
        .await;
    assert!(
        matches!(unreadable, Err(ServiceError::ValidationError(_))),
        "a certificate that does not parse must be refused: {unreadable:?}"
    );

    // The private key arrives sealed, so the engine cannot check it against
    // the certificate: a key that does not match is stored, sealed, and seal
    // refuses it when it is first used.
    let mismatched = service
        .create_connection_entering(
            request(
                "mTLS mismatch",
                client_certificate_pem.clone(),
                another_key(),
            ),
            &tenant_id,
        )
        .await
        .expect("a sealed key is not checked against its certificate at save");
    let stored: serde_json::Value = sqlx::query_scalar(
        "SELECT connection_parameters FROM connection_data_entity WHERE id = $1",
    )
    .bind(&mismatched)
    .fetch_one(&pool)
    .await
    .expect("the connection is stored");
    assert!(runtara_connections::sealed::is_sealed(
        &stored["client_private_key_pem"]
    ));
    // A valid pair is saved sealed, and seal presents it: see
    // `native_outbound_has_seal_present_a_sealed_client_certificate`.
    server.abort();
}

/// Only the mock provider listens on HTTP. The agent runs on a runner.
#[cfg(feature = "component-integration-tests")]
#[tokio::test(flavor = "multi_thread")]
async fn real_http_component_uses_stored_credentials_without_internal_listener()
-> anyhow::Result<()> {
    use axum::{
        Router,
        body::Bytes,
        http::{HeaderMap, StatusCode},
        routing::post,
    };
    use runtara_test_runner::capability::{Call, Tested};
    use runtara_test_runner::{HostServices, Settings, TestRunner};
    use std::sync::atomic::{AtomicUsize, Ordering};
    allow_local_egress_for_this_test_binary();
    init_server_config();
    let _db = test_db().await;
    let pool = _db.pool.clone();
    let tenant = format!("outbound-{}", Uuid::new_v4());
    let seen = Arc::new(AtomicUsize::new(0));
    let app = Router::new().route(
        "/api/echo",
        post({
            let seen = seen.clone();
            move |headers: HeaderMap, body: Bytes| {
                let seen = seen.clone();
                async move {
                    assert_eq!(
                        headers.get("authorization").unwrap(),
                        "Bearer synthetic-outbound-fixture"
                    );
                    assert!(headers.get("x-runtara-connection-id").is_none());
                    assert_eq!(body.as_ref(), br#"{"hello":"world"}"#);
                    seen.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::CREATED,
                        [
                            ("content-type", "application/octet-stream"),
                            ("x-provider", "fixture"),
                        ],
                        vec![0u8, 255, 1, 128],
                    )
                }
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base_url = format!("http://{}/api", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let compatibility = compatibility();
    let connections = ConnectionService::new(
        Arc::new(ConnectionRepository::new(pool.clone())),
        compatibility.clone(),
        runtara_connections::sealed::SealedCredentials::for_tests(),
    );
    let connection_id = connections
        .create_connection_entering(
            CreateConnectionRequest {
                title: format!("Synthetic outbound {}", &Uuid::new_v4().to_string()[..8]),
                connection_subtype: None,
                connection_parameters: Some(
                    json!({"base_url":base_url, "token":"synthetic-outbound-fixture"}),
                ),
                integration_id: Some("http_bearer".into()),
                rate_limit_config: None,
                valid_until: None,
                default_for: None,
                connection_id: None,
                sealed_secrets: None,
                space_id: None,
                tags: None,
            },
            &tenant,
        )
        .await
        .expect("create synthetic bearer connection");
    let facade = Arc::new(facade(pool.clone(), compatibility));
    let outbound = Arc::new(NativeOutboundHttp {
        facade: facade.clone(),
        client: runtara_connections::net::build_hardened_client(),
        stand_in_api_bases: Default::default(),
        adaptive_rate_limiting: true,
    });
    // The agent runs on a runner, as every agent does: its calls reach the
    // server's outbound service and connection resolver over the workflow API.
    let runner = TestRunner::start_with(
        Settings::default(),
        HostServices {
            outbound_http: Some(outbound),
            connections: Some(Arc::new(
                runtara_environment::outbound_http::NativeConnectionResolver(facade),
            )),
            ..HostServices::default()
        },
        None,
    )
    .await;
    let components = std::env::var_os("RUNTARA_AGENT_COMPONENTS_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/wasm32-wasip2/release")
        });
    let call = || {
        Call::new(
            "http",
            "http-request",
            json!({"url":"/echo", "method":"POST", "body":{"hello":"world"}, "response_type":"binary", "headers":{"authorization":"guest-value", "AUTHORIZATION":"guest-case-variant", "X-Org-Id":tenant, "X-Runtara-Connection-Id":"forged-connection"}}),
        )
        .with_connection(&connection_id)
    };
    // Another tenant's connection is not this one's: the call fails, and
    // never reaches the provider.
    let other = runner
        .test_capability(&components, "different-tenant", call())
        .await;
    assert!(matches!(other, Tested::Failed { .. }), "{other:?}");
    assert_eq!(
        seen.load(Ordering::SeqCst),
        0,
        "wrong tenant must not reach the provider"
    );
    let output = runner
        .test_capability(&components, &tenant, call())
        .await
        .output();
    assert_eq!(output["status_code"], 201);
    assert_eq!(output["headers"]["x-provider"], "fixture");
    assert_eq!(output["body"]["base64"], "AP8BgA==");
    assert_eq!(seen.load(Ordering::SeqCst), 1);
    server.abort();
    Ok(())
}

fn public_request(url: String, timeout_ms: u64) -> RequestOptions {
    RequestOptions {
        destination: Destination::Public(url),
        method: "GET".into(),
        headers: vec![],
        body: None,
        timeout_ms: Some(timeout_ms),
        max_response_bytes: None,
    }
}

#[tokio::test]
async fn public_signed_urls_statuses_body_deadlines_and_client_reuse() -> anyhow::Result<()> {
    use axum::{
        Router,
        body::Body,
        http::{HeaderMap, StatusCode, Uri},
        routing::get,
    };
    allow_local_egress_for_this_test_binary();
    init_server_config();
    let app = Router::new()
        .route(
            "/signed",
            get(|uri: Uri, headers: HeaderMap| async move {
                assert_eq!(uri.query(), Some("signature=a%2Fb%2Bc&x=1&x=2"));
                assert!(headers.get("authorization").is_none());
                (
                    StatusCode::TOO_MANY_REQUESTS,
                    [("retry-after", "2")],
                    vec![0u8, 255, 1],
                )
            }),
        )
        .route(
            "/slow-body",
            get(|| async {
                Body::from_stream(futures::stream::unfold(0, |index| async move {
                    if index == 0 {
                        Some((Ok::<_, std::io::Error>("first"), 1))
                    } else if index == 1 {
                        tokio::time::sleep(Duration::from_secs(5)).await;
                        Some((Ok("last"), 2))
                    } else {
                        None
                    }
                }))
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let _db = test_db().await;
    let outbound = NativeOutboundHttp {
        facade: Arc::new(facade(_db.pool.clone(), compatibility())),
        client: runtara_connections::net::build_hardened_client(),
        stand_in_api_bases: Default::default(),
        adaptive_rate_limiting: true,
    };
    let context = OutboundContext {
        tenant_id: "public-fixture".into(),
        instance_id: Some("instance-fixture".into()),
    };
    let error = outbound
        .request(&context, public_request(format!("{base}/slow-body"), 50))
        .await
        .unwrap_err();
    assert_eq!(error.code, "HTTP_DEADLINE_EXCEEDED");
    let response = outbound
        .request(
            &context,
            public_request(format!("{base}/signed?signature=a%2Fb%2Bc&x=1&x=2"), 1_000),
        )
        .await
        .unwrap();
    assert_eq!(response.status, 429);
    assert_eq!(response.body, [0, 255, 1]);
    assert!(
        response
            .headers
            .contains(&("retry-after".into(), "2".into()))
    );
    server.abort();
    Ok(())
}

#[tokio::test]
async fn request_deadline_includes_waiting_for_connection_lookup() -> anyhow::Result<()> {
    allow_local_egress_for_this_test_binary();
    let db = runtara_server::test_db::server_db_with_max_connections(1).await;
    let pool = db.pool.clone();
    let held_connection = pool.acquire().await?;
    let outbound = NativeOutboundHttp {
        facade: Arc::new(facade(pool.clone(), compatibility())),
        client: runtara_connections::net::build_hardened_client(),
        stand_in_api_bases: Default::default(),
        adaptive_rate_limiting: true,
    };
    let context = OutboundContext {
        tenant_id: "lookup-fixture".into(),
        instance_id: None,
    };
    let request = || RequestOptions {
        destination: Destination::Connection(ConnectionDestination {
            connection_id: "absent-fixture".into(),
            url: "/unused".into(),
            endpoint: None,
            ai_provider: None,
            aws_service: None,
        }),
        method: "GET".into(),
        headers: vec![],
        body: None,
        timeout_ms: Some(50),
        max_response_bytes: None,
    };
    let error = outbound.request(&context, request()).await.unwrap_err();
    assert_eq!(error.code, "HTTP_DEADLINE_EXCEEDED");
    drop(held_connection);
    let error = outbound.request(&context, request()).await.unwrap_err();
    assert_eq!(
        error.code, "CONNECTION_NOT_FOUND",
        "cancelled lookup must release its pool wait"
    );
    Ok(())
}

async fn synthetic_connection(
    pool: &PgPool,
    tenant: &str,
    integration: &str,
    parameters: serde_json::Value,
) -> anyhow::Result<String> {
    ConnectionService::new(
        Arc::new(ConnectionRepository::new(pool.clone())),
        compatibility(),
        runtara_connections::sealed::SealedCredentials::for_tests(),
    )
    .create_connection_entering(
        CreateConnectionRequest {
            title: format!(
                "Outbound {integration} {}",
                &Uuid::new_v4().to_string()[..8]
            ),
            integration_id: Some(integration.into()),
            connection_subtype: None,
            connection_parameters: Some(parameters),
            rate_limit_config: None,
            valid_until: None,
            default_for: None,
            connection_id: None,
            sealed_secrets: None,
            space_id: None,
            tags: None,
        },
        tenant,
    )
    .await
    .map_err(|e| anyhow::anyhow!("synthetic connection creation failed ({integration}): {e:?}"))
}

fn connection_request(connection: &str, path: &str) -> RequestOptions {
    RequestOptions {
        destination: Destination::Connection(ConnectionDestination {
            connection_id: connection.into(),
            url: path.into(),
            endpoint: None,
            ai_provider: None,
            aws_service: None,
        }),
        method: "GET".into(),
        headers: vec![],
        body: None,
        timeout_ms: Some(5_000),
        max_response_bytes: None,
    }
}

#[tokio::test]
async fn native_destination_controls_pin_urls() -> anyhow::Result<()> {
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    allow_local_egress_for_this_test_binary();
    init_server_config();
    let _db = test_db().await;
    let pool = _db.pool.clone();
    let provider = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/bound/resource"))
        .and(header("authorization", "Bearer synthetic-pin-token"))
        .respond_with(ResponseTemplate::new(200).set_body_string("bound"))
        .expect(1)
        .mount(&provider)
        .await;
    let tenant = format!("pin-outbound-{}", Uuid::new_v4());
    let connection = synthetic_connection(
        &pool,
        &tenant,
        "http_bearer",
        // The token is sealed for this base: a request may narrow where it
        // goes, never move it outside.
        json!({"base_url":format!("{}/bound", provider.uri()), "token":"synthetic-pin-token"}),
    )
    .await?;
    let outbound = NativeOutboundHttp {
        facade: Arc::new(facade(pool.clone(), compatibility())),
        client: runtara_connections::net::build_hardened_client(),
        stand_in_api_bases: Default::default(),
        adaptive_rate_limiting: true,
    };
    let context = OutboundContext {
        tenant_id: tenant.clone(),
        instance_id: None,
    };
    // An absolute URL outside the connection's base path must not reach even
    // an otherwise allowed provider. An undeclared endpoint must not fall back.
    let denied = outbound
        .request(
            &context,
            connection_request(&connection, &format!("{}/outside", provider.uri())),
        )
        .await
        .unwrap_err();
    assert_eq!(denied.status, Some(403));
    let mut named = connection_request(&connection, "/resource");
    if let Destination::Connection(ref mut target) = named.destination {
        target.endpoint = Some("undeclared".into());
    }
    assert_eq!(
        outbound.request(&context, named).await.unwrap_err().code,
        "NAMED_ENDPOINT_REJECTED"
    );

    let response = outbound
        .request(&context, connection_request(&connection, "/resource"))
        .await
        .unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"bound");
    assert_eq!(provider.received_requests().await.unwrap().len(), 1);
    provider.verify().await;
    Ok(())
}

#[tokio::test]
async fn native_outbound_refreshes_oauth_and_persists_rotation_before_reuse() -> anyhow::Result<()>
{
    use wiremock::matchers::{body_string_contains, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    allow_local_egress_for_this_test_binary();
    init_server_config();
    let _db = test_db().await;
    let pool = _db.pool.clone();
    let provider = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .and(body_string_contains("grant_type=refresh_token"))
        .and(body_string_contains("refresh_token=synthetic-old-refresh"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token":"synthetic-new-access", "refresh_token":"synthetic-new-refresh",
            "token_type":"Bearer", "expires_in":3600
        })))
        .expect(1)
        .mount(&provider)
        .await;
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(200)
            .set_delay(Duration::from_secs(2))
            .set_body_json(json!({"access_token":"synthetic-unused", "token_type":"Bearer", "expires_in":3600})))
        .with_priority(1).up_to_n_times(1).expect(1).mount(&provider).await;
    Mock::given(method("GET"))
        .and(path("/api/resource"))
        .and(header("authorization", "Bearer synthetic-new-access"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"authorized".to_vec()))
        .expect(2)
        .mount(&provider)
        .await;
    let tenant = format!("oauth-outbound-{}", Uuid::new_v4());
    // A connection as an authorization leaves it: its secrets and tokens
    // sealed, with the guard of the refresh token.
    let connection = Uuid::new_v4().to_string();
    let parameters = runtara_connections::sealed::SealedCredentials::for_tests()
        .seal_parameters(
            &tenant,
            &connection,
            "http_oauth2_authorization_code",
            &json!({
                "base_url":format!("{}/api", provider.uri()),
                "auth_url":format!("{}/oauth/authorize", provider.uri()),
                "token_url":format!("{}/oauth/token", provider.uri()),
                "client_id":"synthetic-client", "client_secret":"synthetic-client-secret",
                "token_auth":"basic",
                "access_token":"synthetic-expired-access", "refresh_token":"synthetic-old-refresh",
                "token_expires_at":"2020-01-01T00:00:00Z"
            }),
            None,
        )
        .await?
        .expect("the connection has secrets to seal");
    sqlx::query(
        "INSERT INTO connection_data_entity \
         (id, tenant_id, title, integration_id, connection_parameters, status, \
          credential_format, refresh_token_hash) \
         VALUES ($1, $2, $1, 'http_oauth2_authorization_code', $3, 'ACTIVE', 'seal', $4)",
    )
    .bind(&connection)
    .bind(&tenant)
    .bind(&parameters)
    .bind(
        runtara_connections::repository::connections::refresh_token_guard(
            &parameters["refresh_token"],
        ),
    )
    .execute(&pool)
    .await?;
    let before: serde_json::Value =
        sqlx::query_scalar("SELECT connection_parameters FROM connection_data_entity WHERE id=$1")
            .bind(&connection)
            .fetch_one(&pool)
            .await?;
    for token in ["access_token", "refresh_token"] {
        assert!(runtara_connections::sealed::is_sealed(&before[token]));
    }
    let outbound = NativeOutboundHttp {
        facade: Arc::new(facade(pool.clone(), compatibility())),
        client: runtara_connections::net::build_hardened_client(),
        stand_in_api_bases: Default::default(),
        adaptive_rate_limiting: true,
    };
    let context = OutboundContext {
        tenant_id: tenant,
        instance_id: Some("oauth-fixture".into()),
    };
    let mut timed = connection_request(&connection, "/resource");
    timed.timeout_ms = Some(50);
    let failed = outbound.request(&context, timed).await.unwrap_err();
    assert_eq!(failed.code, "HTTP_DEADLINE_EXCEEDED");
    let after_cancel: serde_json::Value =
        sqlx::query_scalar("SELECT connection_parameters FROM connection_data_entity WHERE id=$1")
            .bind(&connection)
            .fetch_one(&pool)
            .await?;
    assert!(after_cancel == before);
    for _ in 0..2 {
        let response = outbound
            .request(&context, connection_request(&connection, "/resource"))
            .await
            .unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"authorized");
    }
    // Only synthetic values created above are read; never print stored parameters.
    let stored: serde_json::Value =
        sqlx::query_scalar("SELECT connection_parameters FROM connection_data_entity WHERE id=$1")
            .bind(connection)
            .fetch_one(&pool)
            .await?;
    // The pair came back sealed, and replaced the one before.
    for token in ["access_token", "refresh_token"] {
        assert!(runtara_connections::sealed::is_sealed(&stored[token]));
        assert!(stored[token] != before[token]);
    }
    assert!(stored["token_expires_at"] != "2020-01-01T00:00:00Z");
    provider.verify().await;
    Ok(())
}

#[tokio::test]
async fn native_outbound_signs_exact_binary_payload_for_aws_and_a_storage_account()
-> anyhow::Result<()> {
    runtara_connections::sealed::testing::register_blob_storage(BLOBS);
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use sha2::{Digest, Sha256};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    allow_local_egress_for_this_test_binary();
    init_server_config();
    let _db = test_db().await;
    let pool = _db.pool.clone();
    let provider = MockServer::start().await;
    let payload = vec![0, 255, 1, 128, 10];
    let tenant = format!("signing-outbound-{}", Uuid::new_v4());
    let context = OutboundContext {
        tenant_id: tenant.clone(),
        instance_id: None,
    };
    let outbound = NativeOutboundHttp {
        facade: Arc::new(facade(pool.clone(), compatibility())),
        client: runtara_connections::net::build_hardened_client(),
        stand_in_api_bases: Default::default(),
        adaptive_rate_limiting: true,
    };
    let aws = synthetic_connection(
        &pool,
        &tenant,
        "s3_compatible",
        json!({
            "endpoint":provider.uri(), "access_key_id":"synthetic-access",
            "secret_access_key":"synthetic-secret", "region":"us-east-1"
        }),
    )
    .await?;
    let blobs = synthetic_connection(&pool, &tenant, BLOBS, json!({
        "endpoint":format!("{}/fixture", provider.uri()), "account_name":"fixture", "account_key":STANDARD.encode(b"synthetic-account-key")
    })).await?;
    for (connection, destination) in [(&aws, "/bucket/file.bin"), (&blobs, "/container/file.bin")] {
        let expected_path = if connection == &aws {
            destination.into()
        } else {
            format!("/fixture{destination}")
        };
        Mock::given(method("PUT"))
            .and(path(expected_path))
            .respond_with(ResponseTemplate::new(201))
            .expect(1)
            .mount(&provider)
            .await;
        let mut request = connection_request(connection, destination);
        request.method = "PUT".into();
        request.body = Some(payload.clone());
        request.headers = vec![
            ("content-type".into(), "application/octet-stream".into()),
            ("Authorization".into(), "guest-forged".into()),
            ("X-Amz-Date".into(), "guest-forged".into()),
            ("X-Ms-Date".into(), "guest-forged".into()),
        ];
        let response = outbound.request(&context, request).await.unwrap();
        assert_eq!(response.status, 201);
    }
    let received = provider.received_requests().await.unwrap();
    assert_eq!(received.len(), 2);
    for request in &received {
        assert_eq!(request.body, payload);
        assert_eq!(request.headers.get_all("authorization").iter().count(), 1);
    }
    let aws_request = &received[0];
    let authorization = aws_request.headers["authorization"].to_str()?;
    assert!(authorization.starts_with("AWS4-HMAC-SHA256 Credential=synthetic-access/"));
    assert!(authorization.contains("/us-east-1/s3/aws4_request"));
    assert_eq!(
        aws_request.headers["x-amz-content-sha256"],
        hex::encode(Sha256::digest(&payload))
    );
    assert!(aws_request.headers.get("x-amz-security-token").is_none());
    assert_ne!(aws_request.headers["x-amz-date"], "guest-forged");
    let blob_request = &received[1];
    assert_ne!(blob_request.headers["x-ms-date"], "guest-forged");
    // Independently verify Shared Key against the actual bytes/headers on the wire.
    use hmac::{Hmac, Mac};
    let mut ms_headers = blob_request
        .headers
        .iter()
        .filter(|(name, _)| name.as_str().starts_with("x-ms-"))
        .map(|(name, value)| (name.as_str(), value.to_str().unwrap().trim()))
        .collect::<Vec<_>>();
    ms_headers.sort_unstable();
    let canonical_headers = ms_headers
        .iter()
        .map(|(name, value)| format!("{name}:{value}\n"))
        .collect::<String>();
    let string_to_sign = format!(
        "PUT\n\n\n{}\n\napplication/octet-stream\n\n\n\n\n\n\n{canonical_headers}/fixture/fixture/container/file.bin",
        payload.len()
    );
    let mut mac = Hmac::<Sha256>::new_from_slice(b"synthetic-account-key").unwrap();
    mac.update(string_to_sign.as_bytes());
    let expected = format!(
        "SharedKey fixture:{}",
        STANDARD.encode(mac.finalize().into_bytes())
    );
    assert!(blob_request.headers["authorization"] == expected);
    provider.verify().await;
    Ok(())
}

#[tokio::test]
async fn native_public_egress_rejects_oversize_stream_and_does_not_follow_redirects()
-> anyhow::Result<()> {
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};
    allow_local_egress_for_this_test_binary();
    let provider = MockServer::start().await;
    Mock::given(path("/redirect"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", "/forbidden-follow"))
        .expect(1)
        .mount(&provider)
        .await;
    Mock::given(path("/forbidden-follow"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&provider)
        .await;
    Mock::given(path("/oversize"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![0; 2048]))
        .expect(1)
        .mount(&provider)
        .await;
    let _db = test_db().await;
    let outbound = NativeOutboundHttp {
        facade: Arc::new(facade(_db.pool.clone(), compatibility())),
        client: runtara_connections::net::build_hardened_client(),
        stand_in_api_bases: Default::default(),
        adaptive_rate_limiting: true,
    };
    let context = OutboundContext {
        tenant_id: "egress-fixture".into(),
        instance_id: None,
    };
    let redirect = outbound
        .request(
            &context,
            public_request(format!("{}/redirect", provider.uri()), 1_000),
        )
        .await
        .unwrap();
    assert_eq!(redirect.status, 302);
    let mut request = public_request(format!("{}/oversize", provider.uri()), 1_000);
    request.max_response_bytes = Some(1024);
    let failure = outbound.request(&context, request).await.unwrap_err();
    assert_eq!(failure.code, "RESPONSE_TOO_LARGE");
    provider.verify().await;
    Ok(())
}

#[cfg(feature = "valkey-integration-tests")]
#[tokio::test]
async fn native_preflight_rate_limit_returns_retry_headers_without_provider_io()
-> anyhow::Result<()> {
    use redis::AsyncCommands;
    use wiremock::matchers::any;
    use wiremock::{Mock, MockServer, ResponseTemplate};
    allow_local_egress_for_this_test_binary();
    init_server_config();
    let config = runtara_server::valkey::ValkeyConfig::from_env()
        .expect("valkey-integration-tests requires VALKEY_HOST");
    let mut manager =
        redis::aio::ConnectionManager::new(redis::Client::open(config.connection_url())?).await?;
    let _db = test_db().await;
    let pool = _db.pool.clone();
    let provider = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&provider)
        .await;
    let tenant = format!("preflight-{}", Uuid::new_v4());
    let connection = synthetic_connection(
        &pool,
        &tenant,
        "http_bearer",
        json!({"base_url":provider.uri(),"token":"synthetic-preflight"}),
    )
    .await?;
    sqlx::query("UPDATE connection_data_entity SET rate_limit_config=$1 WHERE id=$2")
        .bind(json!({"requestsPerSecond":1,"burstSize":1,"retryOnLimit":true,"maxRetries":1,"maxWaitMs":1000}))
        .bind(&connection).execute(&pool).await?;
    let key = runtara_connections::service::rate_limits::rate_limit_key(&tenant, &connection);
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis() as u64;
    let _: () = manager
        .hset_multiple(&key, &[("tokens", 0u64), ("last_refill", now_ms + 60_000)])
        .await?;
    let _: () = manager.expire(&key, 120).await?;
    let outbound = NativeOutboundHttp {
        facade: Arc::new(facade_with_redis(
            pool,
            compatibility(),
            Some(manager.clone()),
        )),
        client: runtara_connections::net::build_hardened_client(),
        stand_in_api_bases: Default::default(),
        adaptive_rate_limiting: true,
    };
    let response = outbound
        .request(
            &OutboundContext {
                tenant_id: tenant,
                instance_id: None,
            },
            connection_request(&connection, "/resource"),
        )
        .await
        .unwrap();
    assert_eq!(response.status, 429);
    assert!(
        response
            .headers
            .iter()
            .any(|(name, value)| name == "retry-after-ms" && value.parse::<u64>().unwrap() > 0)
    );
    assert!(
        response
            .headers
            .iter()
            .any(|(name, _)| name == "retry-after")
    );
    let _: () = manager.del(key).await?;
    provider.verify().await;
    Ok(())
}

/// A sealed connection's request goes out through seal: the row holds no
/// secret, seal attaches it, and the proxy's own pin still applies. Without
/// seal, a sealed connection is refused rather than sent without credentials.
#[tokio::test]
async fn native_outbound_sends_a_sealed_connections_request_through_seal() -> anyhow::Result<()> {
    use runtara_connections::sealed::keys::PgKeySource;
    use runtara_connections::sealed::{Allowances, SealedCredentials, is_sealed};
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    allow_local_egress_for_this_test_binary();
    init_server_config();
    let _db = test_db().await;
    let pool = _db.pool.clone();
    let provider = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/sealed/orders"))
        .and(header("authorization", "Bearer synthetic-sealed-token"))
        .respond_with(ResponseTemplate::new(200).set_body_string("sealed"))
        .expect(2)
        .mount(&provider)
        .await;

    let sealed = Arc::new(
        SealedCredentials::in_process(
            Arc::new(PgKeySource::new(pool.clone())),
            &[7_u8; 32],
            Allowances {
                private_hosts: vec!["127.0.0.1".into()],
                plain_http_hosts: vec!["127.0.0.1".into()],
                ..Default::default()
            },
        )
        .map_err(|error| anyhow::anyhow!(error))?,
    );
    let tenant = format!("sealed-outbound-{}", Uuid::new_v4());
    let connection = ConnectionService::new(
        Arc::new(ConnectionRepository::new(pool.clone())),
        compatibility(),
        sealed.clone(),
    )
    .create_connection_entering(
        CreateConnectionRequest {
            title: format!("Sealed outbound {}", Uuid::new_v4()),
            integration_id: Some("http_bearer".into()),
            connection_subtype: None,
            connection_parameters: Some(json!({
                "base_url": format!("{}/sealed", provider.uri()),
                "token": "synthetic-sealed-token",
            })),
            rate_limit_config: None,
            valid_until: None,
            default_for: None,
            connection_id: None,
            sealed_secrets: None,
            space_id: None,
            tags: None,
        },
        &tenant,
    )
    .await
    .map_err(|_| anyhow::anyhow!("sealed connection creation failed"))?;

    // The row is sealed, and holds no secret readable.
    let (format, stored): (String, serde_json::Value) = sqlx::query_as(
        "SELECT credential_format, connection_parameters FROM connection_data_entity WHERE id = $1",
    )
    .bind(&connection)
    .fetch_one(&pool)
    .await?;
    assert_eq!(format, "seal");
    assert!(is_sealed(&stored["token"]));
    assert!(
        !without_sealed(&stored)
            .to_string()
            .contains("synthetic-sealed-token")
    );

    let facade_with = |sealed| {
        ConnectionsFacade::new(ConnectionsState::from_config(ConnectionsConfig {
            sealed,
            db_pool: pool.clone(),
            redis_manager: None,
            public_base_url: "http://localhost".to_string(),
            oauth_complete_url: None,
            http_client: runtara_connections::net::build_hardened_client(),
            compatibility: compatibility(),
            agent_catalog: Arc::new(runtara_dsl::agent_meta::AgentCatalog::from_agents(
                Vec::new(),
            )),
            connection_events: None,
            oauth: Default::default(),
            host_hooks: None,
        }))
    };
    let outbound = NativeOutboundHttp {
        facade: Arc::new(facade_with(sealed)),
        client: runtara_connections::net::build_hardened_client(),
        stand_in_api_bases: Default::default(),
        adaptive_rate_limiting: true,
    };
    let context = OutboundContext {
        tenant_id: tenant.clone(),
        instance_id: None,
    };

    let response = outbound
        .request(&context, connection_request(&connection, "/orders"))
        .await
        .map_err(|error| anyhow::anyhow!("sealed request failed: {}", error.code))?;
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"sealed");

    // A credential the agent sends itself never replaces the connection's.
    let mut own = connection_request(&connection, "/orders");
    own.headers = vec![("Authorization".into(), "Bearer agent-supplied".into())];
    let response = outbound
        .request(&context, own)
        .await
        .map_err(|error| anyhow::anyhow!("sealed request failed: {}", error.code))?;
    assert_eq!(response.status, 200);

    // Outside the connection's base path: refused, and nothing is sent.
    let denied = outbound
        .request(
            &context,
            connection_request(&connection, &format!("{}/outside", provider.uri())),
        )
        .await
        .unwrap_err();
    assert_eq!(denied.status, Some(403));

    Ok(())
}

/// A provider's answers to a sealed connection's requests say whether its
/// credentials work: a 401 marks it `INVALID_CREDENTIALS`, a success
/// `ACTIVE`, and anything else (a 403 here) says nothing. A new connection is
/// `UNKNOWN` until one of them.
#[tokio::test]
async fn native_outbound_marks_a_connection_by_its_providers_answers() -> anyhow::Result<()> {
    use runtara_connections::sealed::keys::PgKeySource;
    use runtara_connections::sealed::{Allowances, SealedCredentials};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    allow_local_egress_for_this_test_binary();
    init_server_config();
    let _db = test_db().await;
    let pool = _db.pool.clone();
    let provider = MockServer::start().await;
    for (route, status) in [
        ("/api/ok", 200),
        ("/api/refused", 401),
        ("/api/forbidden", 403),
    ] {
        Mock::given(method("GET"))
            .and(path(route))
            .respond_with(ResponseTemplate::new(status))
            .mount(&provider)
            .await;
    }

    let sealed = Arc::new(
        SealedCredentials::in_process(
            Arc::new(PgKeySource::new(pool.clone())),
            &[7_u8; 32],
            Allowances {
                private_hosts: vec!["127.0.0.1".into()],
                plain_http_hosts: vec!["127.0.0.1".into()],
                ..Default::default()
            },
        )
        .map_err(|error| anyhow::anyhow!(error))?,
    );
    let tenant = format!("answers-{}", Uuid::new_v4());
    let connection = ConnectionService::new(
        Arc::new(ConnectionRepository::new(pool.clone())),
        compatibility(),
        sealed.clone(),
    )
    .create_connection_entering(
        CreateConnectionRequest {
            title: format!("Answers {}", Uuid::new_v4()),
            integration_id: Some("http_bearer".into()),
            connection_subtype: None,
            connection_parameters: Some(json!({
                "base_url": format!("{}/api", provider.uri()),
                "token": "synthetic-answers-token",
            })),
            rate_limit_config: None,
            valid_until: None,
            default_for: None,
            connection_id: None,
            sealed_secrets: None,
            space_id: None,
            tags: None,
        },
        &tenant,
    )
    .await
    .map_err(|_| anyhow::anyhow!("sealed connection creation failed"))?;

    let status = || async {
        sqlx::query_scalar::<_, String>("SELECT status FROM connection_data_entity WHERE id = $1")
            .bind(&connection)
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    // The answer is written off the request path.
    let settles_at = |expected: &'static str| {
        let status = &status;
        async move {
            for _ in 0..100 {
                if status().await == expected {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("the connection never became {expected}: {}", status().await);
        }
    };
    assert_eq!(status().await, "UNKNOWN", "a new connection is untried");

    let outbound = NativeOutboundHttp {
        facade: Arc::new(ConnectionsFacade::new(ConnectionsState::from_config(
            ConnectionsConfig {
                sealed,
                db_pool: pool.clone(),
                redis_manager: None,
                public_base_url: "http://localhost".to_string(),
                oauth_complete_url: None,
                http_client: runtara_connections::net::build_hardened_client(),
                compatibility: compatibility(),
                agent_catalog: Arc::new(runtara_dsl::agent_meta::AgentCatalog::from_agents(
                    Vec::new(),
                )),
                connection_events: None,
                oauth: Default::default(),
                host_hooks: None,
            },
        ))),
        client: runtara_connections::net::build_hardened_client(),
        stand_in_api_bases: Default::default(),
        adaptive_rate_limiting: false,
    };
    let context = OutboundContext {
        tenant_id: tenant.clone(),
        instance_id: None,
    };
    let answered = |route: &'static str| {
        let outbound = &outbound;
        let context = &context;
        let connection = &connection;
        async move {
            outbound
                .request(context, connection_request(connection, route))
                .await
                .map_err(|error| anyhow::anyhow!("request failed: {}", error.code))
                .unwrap()
                .status
        }
    };

    // A 403 is a permission, not the key: nothing changes.
    assert_eq!(answered("/forbidden").await, 403);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(status().await, "UNKNOWN");

    assert_eq!(answered("/refused").await, 401);
    settles_at("INVALID_CREDENTIALS").await;

    assert_eq!(answered("/ok").await, 200);
    settles_at("ACTIVE").await;

    // The key stops working.
    assert_eq!(answered("/refused").await, 401);
    settles_at("INVALID_CREDENTIALS").await;

    Ok(())
}

/// A sealed storage key signs nothing in the proxy: seal signs the request it
/// sends, and the agent's own signing headers are dropped.
#[tokio::test]
async fn native_outbound_has_seal_sign_a_sealed_storage_connections_request() -> anyhow::Result<()>
{
    runtara_connections::sealed::testing::register_blob_storage(BLOBS);
    use base64::Engine;
    use runtara_connections::sealed::keys::PgKeySource;
    use runtara_connections::sealed::{Allowances, SealedCredentials, is_sealed, testing};
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};
    allow_local_egress_for_this_test_binary();
    init_server_config();
    let _db = test_db().await;
    let pool = _db.pool.clone();
    let provider = MockServer::start().await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(201))
        .expect(1)
        .mount(&provider)
        .await;
    let account_key = base64::engine::general_purpose::STANDARD.encode("synthetic-account-key");

    let sealed = Arc::new(
        SealedCredentials::in_process(
            Arc::new(PgKeySource::new(pool.clone())),
            &[7_u8; 32],
            Allowances {
                private_hosts: vec!["127.0.0.1".into()],
                plain_http_hosts: vec!["127.0.0.1".into()],
                ..Default::default()
            },
        )
        .map_err(|error| anyhow::anyhow!(error))?,
    );
    let tenant = format!("sealed-storage-{}", Uuid::new_v4());
    let connection = ConnectionService::new(
        Arc::new(ConnectionRepository::new(pool.clone())),
        compatibility(),
        sealed.clone(),
    )
    .create_connection_entering(
        CreateConnectionRequest {
            title: format!("Sealed storage {}", Uuid::new_v4()),
            integration_id: Some(BLOBS.into()),
            connection_subtype: None,
            // An endpoint addressed by path, as Azurite's is.
            connection_parameters: Some(json!({
                "account_name": "devstore",
                "account_key": account_key,
                "endpoint": format!("{}/devstore", provider.uri()),
            })),
            rate_limit_config: None,
            valid_until: None,
            default_for: None,
            connection_id: None,
            sealed_secrets: None,
            space_id: None,
            tags: None,
        },
        &tenant,
    )
    .await
    .map_err(|_| anyhow::anyhow!("sealed connection creation failed"))?;
    let (format, stored): (String, serde_json::Value) = sqlx::query_as(
        "SELECT credential_format, connection_parameters FROM connection_data_entity WHERE id = $1",
    )
    .bind(&connection)
    .fetch_one(&pool)
    .await?;
    assert_eq!(format, "seal");
    assert!(is_sealed(&stored["account_key"]));
    assert!(!without_sealed(&stored).to_string().contains(&account_key));

    let outbound = NativeOutboundHttp {
        facade: Arc::new(ConnectionsFacade::new(ConnectionsState::from_config(
            ConnectionsConfig {
                sealed,
                db_pool: pool.clone(),
                redis_manager: None,
                public_base_url: "http://localhost".to_string(),
                oauth_complete_url: None,
                http_client: runtara_connections::net::build_hardened_client(),
                compatibility: compatibility(),
                agent_catalog: Arc::new(runtara_dsl::agent_meta::AgentCatalog::from_agents(
                    Vec::new(),
                )),
                connection_events: None,
                oauth: Default::default(),
                host_hooks: None,
            },
        ))),
        client: runtara_connections::net::build_hardened_client(),
        stand_in_api_bases: Default::default(),
        adaptive_rate_limiting: true,
    };
    let mut put = connection_request(&connection, "/container/blob.txt");
    put.method = "PUT".into();
    put.body = Some(b"hello".to_vec());
    put.headers = vec![
        ("Content-Type".into(), "text/plain".into()),
        ("x-ms-blob-type".into(), "BlockBlob".into()),
        (
            "Authorization".into(),
            "SharedKey devstore:agent-supplied".into(),
        ),
    ];
    let response = outbound
        .request(
            &OutboundContext {
                tenant_id: tenant,
                instance_id: None,
            },
            put,
        )
        .await
        .map_err(|error| anyhow::anyhow!("sealed request failed: {}", error.code))?;
    assert_eq!(response.status, 201);

    let received = &provider.received_requests().await.unwrap()[0];
    let headers: Vec<(String, String)> = received
        .headers
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_owned()))
        .collect();
    assert_eq!(received.url.path(), "/devstore/container/blob.txt");
    testing::check_shared_key(
        "PUT",
        &received.url,
        &headers,
        b"hello",
        "devstore",
        &account_key,
    )
    .map_err(|error| anyhow::anyhow!(error))?;
    assert!(!format!("{headers:?}").contains("agent-supplied"));
    Ok(())
}

/// A sealed storage key is never handed to any guest: the host's
/// `PresignService` has seal presign the URL directly.
#[tokio::test]
async fn a_sealed_storage_connections_presigned_url_comes_from_seal() -> anyhow::Result<()> {
    runtara_connections::sealed::testing::register_blob_storage(BLOBS);
    use base64::Engine;
    use runtara_component_host::{PresignErrorKind, PresignHost};
    use runtara_connections::sealed::keys::PgKeySource;
    use runtara_connections::sealed::{Allowances, SealedCredentials};
    use runtara_environment::outbound_http::PresignService;
    use runtara_workflow_api::PresignRequest;
    allow_local_egress_for_this_test_binary();
    init_server_config();
    let _db = test_db().await;
    let pool = _db.pool.clone();
    let account_key = base64::engine::general_purpose::STANDARD.encode("synthetic-account-key");
    let sealed = Arc::new(
        SealedCredentials::in_process(
            Arc::new(PgKeySource::new(pool.clone())),
            &[7_u8; 32],
            Allowances::default(),
        )
        .map_err(|error| anyhow::anyhow!(error))?,
    );
    let tenant = format!("sealed-presign-{}", Uuid::new_v4());
    let parameters = json!({"account_name": "acme", "account_key": account_key});
    let sealed_connection = ConnectionService::new(
        Arc::new(ConnectionRepository::new(pool.clone())),
        compatibility(),
        sealed.clone(),
    )
    .create_connection_entering(
        CreateConnectionRequest {
            title: format!("Presign {}", Uuid::new_v4()),
            integration_id: Some(BLOBS.into()),
            connection_subtype: None,
            connection_parameters: Some(parameters),
            rate_limit_config: None,
            valid_until: None,
            default_for: None,
            connection_id: None,
            sealed_secrets: None,
            space_id: None,
            tags: None,
        },
        &tenant,
    )
    .await
    .map_err(|_| anyhow::anyhow!("connection creation failed"))?;

    let service = PresignService(Arc::new(ConnectionsFacade::new(
        ConnectionsState::from_config(ConnectionsConfig {
            sealed,
            db_pool: pool.clone(),
            redis_manager: None,
            public_base_url: "http://localhost".to_string(),
            oauth_complete_url: None,
            http_client: runtara_connections::net::build_hardened_client(),
            compatibility: compatibility(),
            agent_catalog: Arc::new(runtara_dsl::agent_meta::AgentCatalog::from_agents(
                Vec::new(),
            )),
            connection_events: None,
            oauth: Default::default(),
            host_hooks: None,
        }),
    )));

    let output = service
        .presign(
            &tenant,
            &sealed_connection,
            PresignRequest {
                method: "GET".into(),
                path: "/exports/reports/q1 summary.csv".into(),
                expires_in_seconds: 900,
                content_type: Some("text/csv".into()),
            },
        )
        .await
        .map_err(|error| anyhow::anyhow!("{error:?}"))?;
    assert_eq!(output.expires_in_seconds, 900);
    let url = url::Url::parse(&output.url)?;
    assert_eq!(url.host_str(), Some("acme.blob.core.windows.net"));
    assert_eq!(url.path(), "/exports/reports/q1%20summary.csv");
    let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
    // Read only, one blob, with the content type asked for, and signed.
    assert_eq!(query.get("sp").map(String::as_str), Some("r"));
    assert_eq!(query.get("sr").map(String::as_str), Some("b"));
    assert_eq!(query.get("rsct").map(String::as_str), Some("text/csv"));
    assert!(
        query
            .get("sig")
            .is_some_and(|signature| !signature.is_empty())
    );
    assert!(!url.as_str().contains(&account_key));

    let unsupported = service
        .presign(
            &tenant,
            &sealed_connection,
            PresignRequest {
                method: "PATCH".into(),
                path: "/exports/reports/q1.csv".into(),
                expires_in_seconds: 900,
                content_type: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(unsupported.kind, PresignErrorKind::Invalid);

    let escaping = service
        .presign(
            &tenant,
            &sealed_connection,
            PresignRequest {
                method: "GET".into(),
                path: "/exports/a?comp=list".into(),
                expires_in_seconds: 900,
                content_type: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(escaping.kind, PresignErrorKind::Invalid);

    Ok(())
}

/// A sealed client certificate key makes no TLS client in the proxy: seal
/// presents the certificate on the connection it opens, checks the server
/// against the connection's CA, and the proxy's pin still applies.
#[tokio::test]
async fn native_outbound_has_seal_present_a_sealed_client_certificate() -> anyhow::Result<()> {
    use runtara_connections::sealed::keys::PgKeySource;
    use runtara_connections::sealed::{Allowances, SealedCredentials, is_sealed};
    allow_local_egress_for_this_test_binary();
    init_server_config();
    let _db = test_db().await;
    let pool = _db.pool.clone();
    let tenant_id = format!("sealed-mtls-{}", Uuid::new_v4());
    let MtlsFixture {
        base_url,
        client_certificate_pem,
        client_private_key_pem,
        server_ca_pem,
        server,
    } = mtls_fixture().await;
    let sealed = Arc::new(
        SealedCredentials::in_process(
            Arc::new(PgKeySource::new(pool.clone())),
            &[7_u8; 32],
            Allowances {
                private_hosts: vec!["127.0.0.1".into()],
                ..Default::default()
            },
        )
        .map_err(|error| anyhow::anyhow!(error))?,
    );
    let service = ConnectionService::new(
        Arc::new(ConnectionRepository::new(pool.clone())),
        compatibility(),
        sealed.clone(),
    );
    let connection_id = service
        .create_connection_entering(
            CreateConnectionRequest {
                title: format!("Sealed mTLS {tenant_id}"),
                connection_subtype: None,
                connection_parameters: Some(json!({
                    "base_url": base_url,
                    "client_certificate_pem": client_certificate_pem,
                    "client_private_key_pem": client_private_key_pem,
                    "server_ca_pem": server_ca_pem,
                })),
                integration_id: Some("http_mtls".to_string()),
                rate_limit_config: None,
                valid_until: None,
                default_for: None,
                connection_id: None,
                sealed_secrets: None,
                space_id: None,
                tags: None,
            },
            &tenant_id,
        )
        .await
        .map_err(|_| anyhow::anyhow!("sealed mTLS connection creation failed"))?;
    let (format, stored): (String, serde_json::Value) = sqlx::query_as(
        "SELECT credential_format, connection_parameters FROM connection_data_entity WHERE id = $1",
    )
    .bind(&connection_id)
    .fetch_one(&pool)
    .await?;
    assert_eq!(format, "seal");
    assert!(is_sealed(&stored["client_private_key_pem"]));
    assert!(!without_sealed(&stored).to_string().contains("PRIVATE KEY"));
    // The certificate is public, and stays readable.
    assert_eq!(stored["client_certificate_pem"], client_certificate_pem);

    // An edit that keeps the sealed key is checked without it.
    let version = service
        .get_connection(&connection_id, &tenant_id)
        .await
        .map_err(|_| anyhow::anyhow!("reading the sealed mTLS connection failed"))?
        .edit_projection
        .expect("a connection has an edit projection")
        .version;
    service
        .update_connection_entering(
            &connection_id,
            &tenant_id,
            serde_json::from_value(json!({
                "version": version,
                "connectionParameterPatch": {"set": {"base_url": stored["base_url"]}},
            }))?,
        )
        .await
        .map_err(|error| {
            anyhow::anyhow!("saving a sealed mTLS connection again failed: {error:?}")
        })?;

    let outbound = NativeOutboundHttp {
        facade: Arc::new(ConnectionsFacade::new(ConnectionsState::from_config(
            ConnectionsConfig {
                sealed,
                db_pool: pool.clone(),
                redis_manager: None,
                public_base_url: "http://localhost".to_string(),
                oauth_complete_url: None,
                http_client: runtara_connections::net::build_hardened_client(),
                compatibility: compatibility(),
                agent_catalog: Arc::new(runtara_dsl::agent_meta::AgentCatalog::from_agents(
                    Vec::new(),
                )),
                connection_events: None,
                oauth: Default::default(),
                host_hooks: None,
            },
        ))),
        client: runtara_connections::net::build_hardened_client(),
        stand_in_api_bases: Default::default(),
        adaptive_rate_limiting: true,
    };
    let response = outbound
        .request(
            &OutboundContext {
                tenant_id: tenant_id.clone(),
                instance_id: None,
            },
            connection_request(&connection_id, "/whoami"),
        )
        .await
        .map_err(|error| anyhow::anyhow!("sealed mTLS request failed: {}", error.code))?;
    assert_eq!(response.status, 200);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&response.body)?,
        json!({"mtls": true})
    );
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("TLS server should receive one request")
        .expect("TLS server task should succeed");
    Ok(())
}

/// A connection whose OAuth client secret is sealed: the proxy gets its
/// access token through seal, already sealed, and seal attaches it.
#[tokio::test]
async fn native_outbound_presents_a_token_got_with_a_sealed_client_secret() -> anyhow::Result<()> {
    use runtara_connections::sealed::keys::PgKeySource;
    use runtara_connections::sealed::{Allowances, SealedCredentials, is_sealed};
    use wiremock::matchers::{body_string_contains, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    allow_local_egress_for_this_test_binary();
    init_server_config();
    let _db = test_db().await;
    let pool = _db.pool.clone();
    let provider = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .and(body_string_contains("grant_type=client_credentials"))
        .and(body_string_contains(
            "client_secret=synthetic-client-secret",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "synthetic-access-token", "expires_in": 3600,
        })))
        .expect(1)
        .mount(&provider)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/orders"))
        .and(header("authorization", "Bearer synthetic-access-token"))
        .respond_with(ResponseTemplate::new(200).set_body_string("orders"))
        .expect(2)
        .mount(&provider)
        .await;

    let sealed = Arc::new(
        SealedCredentials::in_process(
            Arc::new(PgKeySource::new(pool.clone())),
            &[7_u8; 32],
            Allowances {
                private_hosts: vec!["127.0.0.1".into()],
                plain_http_hosts: vec!["127.0.0.1".into()],
                ..Default::default()
            },
        )
        .map_err(|error| anyhow::anyhow!(error))?,
    );
    let tenant = format!("sealed-client-{}", Uuid::new_v4());
    let connection = ConnectionService::new(
        Arc::new(ConnectionRepository::new(pool.clone())),
        compatibility(),
        sealed.clone(),
    )
    .create_connection_entering(
        CreateConnectionRequest {
            title: format!("Sealed client {}", Uuid::new_v4()),
            integration_id: Some("http_oauth2_client_credentials".into()),
            connection_subtype: None,
            connection_parameters: Some(json!({
                "token_url": format!("{}/oauth/token", provider.uri()),
                "base_url": format!("{}/api", provider.uri()),
                "client_id": "synthetic-client",
                "client_secret": "synthetic-client-secret",
            })),
            rate_limit_config: None,
            valid_until: None,
            default_for: None,
            connection_id: None,
            sealed_secrets: None,
            space_id: None,
            tags: None,
        },
        &tenant,
    )
    .await
    .map_err(|error| anyhow::anyhow!("sealed connection creation failed: {error:?}"))?;
    let (format, stored): (String, serde_json::Value) = sqlx::query_as(
        "SELECT credential_format, connection_parameters FROM connection_data_entity WHERE id = $1",
    )
    .bind(&connection)
    .fetch_one(&pool)
    .await?;
    assert_eq!(format, "seal");
    assert!(is_sealed(&stored["client_secret"]));
    // The token is never stored, sealed or not.
    assert!(stored.get("access_token").is_none());

    let outbound = NativeOutboundHttp {
        facade: Arc::new(ConnectionsFacade::new(ConnectionsState::from_config(
            ConnectionsConfig {
                sealed,
                db_pool: pool.clone(),
                redis_manager: None,
                public_base_url: "http://localhost".to_string(),
                oauth_complete_url: None,
                http_client: runtara_connections::net::build_hardened_client(),
                compatibility: compatibility(),
                agent_catalog: Arc::new(runtara_dsl::agent_meta::AgentCatalog::from_agents(
                    Vec::new(),
                )),
                connection_events: None,
                oauth: Default::default(),
                host_hooks: None,
            },
        ))),
        client: runtara_connections::net::build_hardened_client(),
        stand_in_api_bases: Default::default(),
        adaptive_rate_limiting: true,
    };
    let context = OutboundContext {
        tenant_id: tenant,
        instance_id: None,
    };
    // Twice: the token is got once.
    for _ in 0..2 {
        let mut request = connection_request(&connection, "/orders");
        request.headers = vec![("Authorization".into(), "Bearer agent-supplied".into())];
        let response = outbound
            .request(&context, request)
            .await
            .map_err(|error| anyhow::anyhow!("sealed request failed: {}", error.code))?;
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"orders");
    }
    Ok(())
}

/// A provider on this machine that answers each request with three pieces,
/// 400 ms apart, as HTTP/1.1 chunks; it answers `count` requests, and hands
/// back what each asked.
async fn slow_provider(count: usize) -> (u16, tokio::task::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let served = tokio::spawn(async move {
        let mut asked = Vec::new();
        for _ in 0..count {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            let mut buffer = [0u8; 4096];
            while !String::from_utf8_lossy(&head).contains("\r\n\r\n") {
                let read = socket.read(&mut buffer).await.unwrap();
                if read == 0 {
                    break;
                }
                head.extend_from_slice(&buffer[..read]);
            }
            asked.push(String::from_utf8_lossy(&head).into_owned());
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                      transfer-encoding: chunked\r\nconnection: close\r\n\r\n",
                )
                .await
                .unwrap();
            for piece in ["data: one\n\n", "data: two\n\n", "data: three\n\n"] {
                let chunk = format!("{:x}\r\n{piece}\r\n", piece.len());
                socket.write_all(chunk.as_bytes()).await.unwrap();
                socket.flush().await.unwrap();
                tokio::time::sleep(Duration::from_millis(400)).await;
            }
            socket.write_all(b"0\r\n\r\n").await.unwrap();
        }
        asked
    });
    (port, served)
}

/// The pieces of a streamed answer, with when each came.
async fn pieces_of(
    response: runtara_component_host::outbound_http::StreamedResponse,
) -> Vec<(Duration, String)> {
    use http_body_util::BodyExt;
    let started = std::time::Instant::now();
    let mut body = response.body;
    let mut pieces = Vec::new();
    while let Some(frame) = body.frame().await {
        if let Ok(data) = frame.expect("a body frame").into_data() {
            pieces.push((
                started.elapsed(),
                String::from_utf8_lossy(&data).into_owned(),
            ));
        }
    }
    pieces
}

/// An answer asked for as it arrives comes a piece at a time, as the
/// provider sends it: through seal for a sealed connection, which attaches
/// its token, and straight for a public URL.
#[tokio::test]
async fn native_outbound_hands_on_a_streamed_answer_as_it_arrives() -> anyhow::Result<()> {
    use runtara_connections::sealed::keys::PgKeySource;
    use runtara_connections::sealed::{Allowances, SealedCredentials};
    allow_local_egress_for_this_test_binary();
    init_server_config();
    let _db = test_db().await;
    let pool = _db.pool.clone();
    let (port, served) = slow_provider(2).await;
    let base = format!("http://127.0.0.1:{port}");
    let sealed = Arc::new(
        SealedCredentials::in_process(
            Arc::new(PgKeySource::new(pool.clone())),
            &[7_u8; 32],
            Allowances {
                private_hosts: vec!["127.0.0.1".into()],
                plain_http_hosts: vec!["127.0.0.1".into()],
                ..Default::default()
            },
        )
        .map_err(|error| anyhow::anyhow!(error))?,
    );
    let tenant = format!("streamed-outbound-{}", Uuid::new_v4());
    let connection = ConnectionService::new(
        Arc::new(ConnectionRepository::new(pool.clone())),
        compatibility(),
        sealed.clone(),
    )
    .create_connection_entering(
        CreateConnectionRequest {
            title: format!("Streamed {}", Uuid::new_v4()),
            integration_id: Some("http_bearer".into()),
            connection_subtype: None,
            connection_parameters: Some(json!({
                "base_url": format!("{base}/v1"),
                "token": "synthetic-model-token",
            })),
            rate_limit_config: None,
            valid_until: None,
            default_for: None,
            connection_id: None,
            sealed_secrets: None,
            space_id: None,
            tags: None,
        },
        &tenant,
    )
    .await
    .map_err(|_| anyhow::anyhow!("sealed connection creation failed"))?;
    let outbound = NativeOutboundHttp {
        facade: Arc::new(ConnectionsFacade::new(ConnectionsState::from_config(
            ConnectionsConfig {
                sealed,
                db_pool: pool.clone(),
                redis_manager: None,
                public_base_url: "http://localhost".to_string(),
                oauth_complete_url: None,
                http_client: runtara_connections::net::build_hardened_client(),
                compatibility: compatibility(),
                agent_catalog: Arc::new(runtara_dsl::agent_meta::AgentCatalog::from_agents(
                    Vec::new(),
                )),
                connection_events: None,
                oauth: Default::default(),
                host_hooks: None,
            },
        ))),
        client: runtara_connections::net::build_hardened_client(),
        stand_in_api_bases: Default::default(),
        adaptive_rate_limiting: true,
    };
    let context = OutboundContext {
        tenant_id: tenant.clone(),
        instance_id: None,
    };

    let mut sealed_request = connection_request(&connection, "/chat");
    sealed_request.method = "POST".into();
    let public_request = RequestOptions {
        destination: Destination::Public(format!("{base}/public")),
        ..connection_request(&connection, "/chat")
    };
    for (what, request) in [("sealed", sealed_request), ("public", public_request)] {
        let response = outbound
            .request_streamed(&context, request)
            .await
            .map_err(|error| anyhow::anyhow!("{what}: {} {}", error.code, error.message))?;
        assert_eq!(response.status, 200, "{what}");
        let pieces = pieces_of(response).await;
        let whole: String = pieces.iter().map(|(_, piece)| piece.as_str()).collect();
        assert_eq!(whole, "data: one\n\ndata: two\n\ndata: three\n\n", "{what}");
        let at: Vec<u128> = pieces.iter().map(|(at, _)| at.as_millis()).collect();
        eprintln!("{what}: the pieces came at {at:?} ms");
        assert!(pieces.len() >= 3, "{what}: {at:?}");
        assert!(
            pieces.last().unwrap().0 - pieces[0].0 >= Duration::from_millis(700),
            "{what}: the pieces came together: {at:?}"
        );
    }
    let asked = served.await?;
    assert!(
        asked[0]
            .to_ascii_lowercase()
            .contains("authorization: bearer synthetic-model-token"),
        "seal attached the token: {}",
        asked[0]
    );
    assert!(!asked[1].to_ascii_lowercase().contains("authorization"));
    Ok(())
}

//! Testing a connection: one cheap request whose answer says whether its
//! credentials work, sent the way a run's would be.
//!
//! What a type's test asks is `runtara_connections::probe`'s to say. Here it
//! is sent: a request through the host's outbound HTTP (seal, the base-URL
//! pin, the egress policy, the address guard: the agent's path), `SELECT 1`
//! through the database boundary, or the SFTP server's root inspected, all
//! for the connection as a run would use it. A saved connection's status
//! follows the answer: `ACTIVE` when it accepted the credentials,
//! `INVALID_CREDENTIALS` when it refused them, unchanged when the provider
//! could not be reached or answered otherwise. The answer says which in one
//! plain sentence, and never carries a secret or the provider's body.

use std::sync::Arc;
use std::time::{Duration, Instant};

use runtara_component_host::outbound_http::{
    ConnectionDestination, Destination, OutboundContext, OutboundError, OutboundHttpHost,
    RequestOptions, Response,
};
use runtara_connections::probe::{Probe, ProbeRequest};
use runtara_connections::types::ConnectionStatus;
use serde::Serialize;
use utoipa::ToSchema;

/// How long a test waits for its answer.
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
/// The most of an answer a test reads.
const PROBE_MAX_RESPONSE_BYTES: u64 = 64 * 1024;
/// A connection is tested at most once in this long.
pub const TEST_INTERVAL: Duration = Duration::from_secs(5);

/// What a test found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum TestResult {
    /// The provider accepted the credentials.
    Ok,
    /// The provider refused the credentials.
    Refused,
    /// The provider could not be reached: DNS, TCP, TLS or a timeout. It
    /// says nothing about the credentials.
    Unreachable,
    /// Any other answer, such as a server error.
    Failed,
}

/// The answer of `POST /connections/{id}/test` and `POST /connections/test`.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionTestResult {
    pub result: TestResult,
    /// The connection's status after the test; absent for a connection not
    /// saved yet.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>)]
    pub status: Option<ConnectionStatus>,
    /// One plain sentence to show: no secret, nothing of the provider's body.
    pub message: String,
    /// The HTTP status the provider answered with, where it answered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_status: Option<u16>,
    pub checked_at: chrono::DateTime<chrono::Utc>,
    pub duration_ms: u64,
}

/// What a probe found, before the connection's status follows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub result: TestResult,
    pub message: &'static str,
    pub provider_status: Option<u16>,
}

impl Verdict {
    fn new(result: TestResult, message: &'static str, provider_status: Option<u16>) -> Self {
        Self {
            result,
            message,
            provider_status,
        }
    }
}

/// What a test of a connection is sent through.
pub struct ConnectionTester {
    pub facade: Arc<runtara_connections::ConnectionsFacade>,
    pub outbound: Arc<runtara_environment::outbound_http::NativeOutboundHttp>,
    pub database: Arc<dyn runtara_component_host::DatabaseHost>,
    pub sftp: Arc<dyn runtara_component_host::SftpHost>,
    pub connections: runtara_connections::config::ConnectionsState,
}

/// Why a connection cannot be tested.
#[derive(Debug)]
pub enum TestRefusal {
    NotFound,
    NotTestable(String),
    TooSoon,
    Invalid(String),
    Internal(String),
}

impl ConnectionTester {
    /// Test the saved connection `connection_id` of `tenant_id`.
    pub async fn test_saved(
        &self,
        tenant_id: &str,
        connection_id: &str,
    ) -> Result<ConnectionTestResult, TestRefusal> {
        let connection = self
            .facade
            .get_with_parameters(connection_id, tenant_id)
            .await
            .map_err(|e| TestRefusal::Internal(e.to_string()))?
            .ok_or(TestRefusal::NotFound)?;
        let integration_id = connection.integration_id.clone().unwrap_or_default();
        let params = connection
            .connection_parameters
            .clone()
            .unwrap_or_else(|| serde_json::json!({}));
        let probe = runtara_connections::probe::probe_for(&integration_id, &params)
            .map_err(|reason| TestRefusal::NotTestable(reason.to_owned()))?;
        self.claim(tenant_id, connection_id).await?;

        let started = Instant::now();
        let verdict = match probe {
            Probe::Request(request) => classify_http(
                &request,
                self.outbound
                    .request(
                        &OutboundContext {
                            tenant_id: tenant_id.to_owned(),
                            instance_id: None,
                        },
                        request_options(connection_id, &request),
                    )
                    .await,
            ),
            Probe::Token => {
                self.token(tenant_id, connection_id, &integration_id, &params)
                    .await
            }
            Probe::Database => self.database(tenant_id, connection_id).await,
            Probe::Sftp => self.sftp(tenant_id, connection_id).await,
        };
        let status = match verdict.result {
            TestResult::Ok | TestResult::Refused => self
                .facade
                .note_tested(connection_id, tenant_id, verdict.result == TestResult::Ok)
                .await
                .map_err(|e| TestRefusal::Internal(e.to_string()))?,
            TestResult::Unreachable | TestResult::Failed => Some(
                self.facade
                    .get_connection(connection_id, tenant_id)
                    .await
                    .ok()
                    .flatten()
                    .map(|c| c.status)
                    .unwrap_or(ConnectionStatus::Unknown),
            ),
        };
        Ok(answer(verdict, status, started))
    }

    /// Test a connection not saved yet: `request` as `POST /connections`
    /// would save it, its secrets sealed under an offer. Nothing is stored.
    pub async fn test_unsaved(
        &self,
        tenant_id: &str,
        request: runtara_connections::types::CreateConnectionRequest,
    ) -> Result<ConnectionTestResult, TestRefusal> {
        let service = runtara_connections::service::connections::ConnectionService::new(
            Arc::new(
                runtara_connections::repository::connections::ConnectionRepository::new(
                    self.connections.db_pool.clone(),
                ),
            ),
            self.connections.compatibility.clone(),
            self.connections.sealed.clone(),
        )
        .with_oauth(&self.connections.oauth)
        .with_host_hooks(self.connections.host_hooks.clone());
        let (connection_id, integration_id, params) = service
            .admit_for_test(request, tenant_id)
            .await
            .map_err(|error| {
                use runtara_connections::service::connections::ServiceError as E;
                match error {
                    // The store, not the request: nothing to show.
                    E::DatabaseError(message) => TestRefusal::Internal(message),
                    E::ValidationError(message)
                    | E::InvalidTitle(message)
                    | E::UnknownType(message)
                    | E::MissingField(message)
                    | E::SecretNotSealed(message)
                    | E::DuplicateTitle(message)
                    | E::NotFound(message)
                    | E::Conflict(message)
                    | E::StaleOffer(message) => TestRefusal::Invalid(message),
                }
            })?;
        let probe = runtara_connections::probe::probe_for(&integration_id, &params)
            .map_err(|reason| TestRefusal::NotTestable(reason.to_owned()))?;
        if !runtara_connections::probe::testable_unsaved(&integration_id, &probe) {
            return Err(TestRefusal::NotTestable(
                "a connection of this type is tested once it is saved".to_owned(),
            ));
        }
        let Probe::Request(request) = probe else {
            unreachable!("only a request is tested unsaved")
        };
        self.claim(tenant_id, &connection_id).await?;
        let started = Instant::now();
        let connection = runtara_connections::repository::connections::ConnectionWithParameters {
            id: connection_id.clone(),
            tenant_id: Some(tenant_id.to_owned()),
            integration_id: Some(integration_id),
            connection_subtype: None,
            connection_parameters: Some(params),
            rate_limit_config: None,
            sealed: true,
        };
        let verdict = classify_http(
            &request,
            self.outbound
                .request_unsaved(
                    tenant_id,
                    connection,
                    request_options(&connection_id, &request),
                )
                .await,
        );
        Ok(answer(verdict, None, started))
    }

    /// One test of a connection per [`TEST_INTERVAL`], across the engine's
    /// processes where Valkey is configured.
    async fn claim(&self, tenant_id: &str, connection_id: &str) -> Result<(), TestRefusal> {
        let key = format!("{tenant_id}:connection-test:{connection_id}");
        if let Some(manager) = &self.connections.redis_manager {
            let mut conn = manager.clone();
            let claimed: Option<String> = redis::cmd("SET")
                .arg(&key)
                .arg("1")
                .arg("NX")
                .arg("PX")
                .arg(TEST_INTERVAL.as_millis() as u64)
                .query_async(&mut conn)
                .await
                .map_err(|e| TestRefusal::Internal(e.to_string()))?;
            return claimed.map(|_| ()).ok_or(TestRefusal::TooSoon);
        }
        let mut last = recent_tests()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();
        last.retain(|_, at| now.duration_since(*at) < TEST_INTERVAL);
        if last.contains_key(&key) {
            return Err(TestRefusal::TooSoon);
        }
        last.insert(key, now);
        Ok(())
    }

    async fn token(
        &self,
        tenant_id: &str,
        connection_id: &str,
        integration_id: &str,
        params: &serde_json::Value,
    ) -> Verdict {
        let mut headers = std::collections::HashMap::new();
        match self
            .facade
            .resolve_connection_auth(
                connection_id,
                tenant_id,
                integration_id,
                params,
                &mut headers,
            )
            .await
        {
            Ok(_) => Verdict::new(TestResult::Ok, "The sign-in server gave a token.", None),
            Err(runtara_connections::ConnectionsError::AuthResolution(error))
                if error.permanent =>
            {
                Verdict::new(
                    TestResult::Refused,
                    "The sign-in server refused the credentials.",
                    None,
                )
            }
            Err(_) => Verdict::new(
                TestResult::Unreachable,
                "The sign-in server could not be reached.",
                None,
            ),
        }
    }

    async fn database(&self, tenant_id: &str, connection_id: &str) -> Verdict {
        let request = runtara_database_contract::QueryRequest {
            sql: "SELECT 1".to_owned(),
            params: Vec::new(),
            result_schema: Default::default(),
        };
        match tokio::time::timeout(
            PROBE_TIMEOUT,
            self.database.query(tenant_id, connection_id, request),
        )
        .await
        {
            Err(_) => Verdict::new(
                TestResult::Unreachable,
                "The database did not answer in time.",
                None,
            ),
            Ok(Ok(_)) => Verdict::new(TestResult::Ok, "The database accepted the login.", None),
            // The relay a run's pool connects through drops a session seal
            // could not open, whatever the reason: ask seal itself, for a
            // database the address guard let the pool try.
            Ok(Err(error)) if error.code == "DATABASE_CONNECTION_UNAVAILABLE" => {
                self.why_no_database_session(tenant_id, connection_id).await
            }
            Ok(Err(error)) => classify_database(&error),
        }
    }

    async fn why_no_database_session(&self, tenant_id: &str, connection_id: &str) -> Verdict {
        let unreachable = Verdict::new(
            TestResult::Unreachable,
            "The database could not be reached.",
            None,
        );
        let Ok(Some(connection)) = self
            .facade
            .get_with_parameters(connection_id, tenant_id)
            .await
        else {
            return unreachable;
        };
        let params = connection.connection_parameters.unwrap_or_default();
        let Some(target) = runtara_connections::sealed::policy::postgres_target(&params) else {
            return unreachable;
        };
        let sealed = self.facade.sealed().clone();
        let login = async {
            let mut session = sealed
                .connect_pg(tenant_id, connection_id, &params)
                .await
                .map_err(|error| error.code.as_str().to_owned())?;
            pg_login(&mut session, &target.user, &target.database)
                .await
                .map_err(|_| "IO".to_owned())
        };
        match tokio::time::timeout(PROBE_TIMEOUT, login).await {
            Ok(Ok(None)) => Verdict::new(
                TestResult::Failed,
                "The database accepted the login, but a session could not be used.",
                None,
            ),
            Ok(Ok(Some(sqlstate))) if sqlstate.starts_with("28") => Verdict::new(
                TestResult::Refused,
                "The database refused the user name or password.",
                None,
            ),
            Ok(Err(code)) if code == "PG_AUTH_FAILED" => Verdict::new(
                TestResult::Refused,
                "The database refused the user name or password.",
                None,
            ),
            _ => unreachable,
        }
    }

    async fn sftp(&self, tenant_id: &str, connection_id: &str) -> Verdict {
        let request =
            runtara_sftp_contract::SftpRequest::Stat(runtara_sftp_contract::StatRequest {
                path: "/".to_owned(),
            });
        match tokio::time::timeout(
            PROBE_TIMEOUT,
            self.sftp.call(tenant_id, connection_id, request),
        )
        .await
        {
            Err(_) => Verdict::new(
                TestResult::Unreachable,
                "The SFTP server did not answer in time.",
                None,
            ),
            Ok(Ok(_)) => Verdict::new(TestResult::Ok, "The SFTP server accepted the login.", None),
            Ok(Err(error)) => classify_sftp(error.code),
        }
    }
}

/// A PostgreSQL login over `session`, a session seal opened: the startup
/// message as a client sends it (seal logs in with the sealed password when
/// it reads it), and the first answer. `None` when the login was accepted,
/// the SQLSTATE of the error when it was not.
async fn pg_login<S>(session: &mut S, user: &str, database: &str) -> std::io::Result<Option<String>>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut body = Vec::new();
    body.extend_from_slice(&196_608_i32.to_be_bytes()); // protocol 3.0
    for (key, value) in [("user", user), ("database", database)] {
        body.extend_from_slice(key.as_bytes());
        body.push(0);
        body.extend_from_slice(value.as_bytes());
        body.push(0);
    }
    body.push(0);
    let mut startup = ((body.len() + 4) as i32).to_be_bytes().to_vec();
    startup.extend_from_slice(&body);
    session.write_all(&startup).await?;
    session.flush().await?;

    let kind = session.read_u8().await?;
    let length = session.read_i32().await?;
    let mut rest = vec![
        0;
        usize::try_from(length.saturating_sub(4))
            .unwrap_or(0)
            .min(8192)
    ];
    session.read_exact(&mut rest).await?;
    Ok(match kind {
        // AuthenticationOk.
        b'R' if rest.starts_with(&0_i32.to_be_bytes()) => None,
        // An ErrorResponse: its fields, each a code byte and a C string.
        b'E' => Some(
            rest.split(|byte| *byte == 0)
                .find_map(|field| field.strip_prefix(b"C"))
                .map(|code| String::from_utf8_lossy(code).into_owned())
                .unwrap_or_default(),
        ),
        _ => Some(String::new()),
    })
}

fn recent_tests() -> &'static std::sync::Mutex<std::collections::HashMap<String, Instant>> {
    static RECENT: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, Instant>>,
    > = std::sync::OnceLock::new();
    RECENT.get_or_init(Default::default)
}

fn request_options(connection_id: &str, request: &ProbeRequest) -> RequestOptions {
    RequestOptions {
        destination: Destination::Connection(ConnectionDestination {
            connection_id: connection_id.to_owned(),
            url: request.path.clone(),
            endpoint: request.endpoint.clone(),
            ai_provider: None,
            aws_service: None,
        }),
        method: request.method.to_owned(),
        headers: request
            .headers
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
        body: request.body.map(|body| body.as_bytes().to_vec()),
        timeout_ms: Some(PROBE_TIMEOUT.as_millis() as u64),
        max_response_bytes: Some(PROBE_MAX_RESPONSE_BYTES),
    }
}

fn answer(
    verdict: Verdict,
    status: Option<ConnectionStatus>,
    started: Instant,
) -> ConnectionTestResult {
    ConnectionTestResult {
        result: verdict.result,
        status,
        message: verdict.message.to_owned(),
        provider_status: verdict.provider_status,
        checked_at: chrono::Utc::now(),
        duration_ms: started.elapsed().as_millis() as u64,
    }
}

/// What a request's answer says of the credentials. A `401` (or what the
/// probe reads as a refusal in a `200`'s body) refuses them; any other `2xx`
/// accepts them.
pub fn classify_http(request: &ProbeRequest, answer: Result<Response, OutboundError>) -> Verdict {
    match answer {
        Ok(response) => {
            let status = Some(response.status);
            if response.status == 401
                || request
                    .refused_in_body
                    .is_some_and(|refused| refused(&response.body))
            {
                Verdict::new(
                    TestResult::Refused,
                    "The service refused the credentials.",
                    status,
                )
            } else if (200..300).contains(&response.status) {
                Verdict::new(
                    TestResult::Ok,
                    "The service accepted the credentials.",
                    status,
                )
            } else {
                Verdict::new(
                    TestResult::Failed,
                    "The service answered, but not as a working connection would.",
                    status,
                )
            }
        }
        Err(error) => classify_outbound_error(&error),
    }
}

fn classify_outbound_error(error: &OutboundError) -> Verdict {
    let permanent = serde_json::from_slice::<serde_json::Value>(&error.body)
        .ok()
        .and_then(|body| body["permanent"].as_bool())
        .unwrap_or(false);
    match (error.code.as_str(), error.status) {
        ("CREDENTIAL_RESOLUTION_FAILED", _) if permanent => Verdict::new(
            TestResult::Refused,
            "The sign-in server refused the credentials.",
            None,
        ),
        ("HTTP_DEADLINE_EXCEEDED", _) | (_, Some(504)) => Verdict::new(
            TestResult::Unreachable,
            "The service did not answer in time.",
            None,
        ),
        (_, Some(502))
            if [
                "connect",
                "TLS",
                "closed the connection",
                "Credential resolution",
            ]
            .iter()
            .any(|part| error.message.contains(part)) =>
        {
            Verdict::new(
                TestResult::Unreachable,
                "The service could not be reached.",
                None,
            )
        }
        (_, Some(403)) => Verdict::new(
            TestResult::Failed,
            "This deployment does not let the connection reach that address.",
            None,
        ),
        _ => Verdict::new(TestResult::Failed, "The request could not be made.", None),
    }
}

/// A refused login is SQLSTATE class 28; a connection that never opened,
/// unreachable.
pub fn classify_database(error: &runtara_database_contract::DatabaseError) -> Verdict {
    if error
        .sqlstate
        .as_deref()
        .is_some_and(|state| state.starts_with("28"))
    {
        return Verdict::new(
            TestResult::Refused,
            "The database refused the user name or password.",
            None,
        );
    }
    match error.code.as_str() {
        "DATABASE_CONNECTION_REFUSED" => Verdict::new(
            TestResult::Failed,
            "This deployment does not let the connection reach that database.",
            None,
        ),
        "DATABASE_CONNECTION_UNAVAILABLE" | "DATABASE_DEADLINE_EXCEEDED" => Verdict::new(
            TestResult::Unreachable,
            "The database could not be reached.",
            None,
        ),
        _ => Verdict::new(
            TestResult::Failed,
            "The database answered, but not as a working connection would.",
            None,
        ),
    }
}

pub fn classify_sftp(code: runtara_sftp_contract::SftpErrorCode) -> Verdict {
    use runtara_sftp_contract::SftpErrorCode as C;
    match code {
        C::AuthFailed => Verdict::new(
            TestResult::Refused,
            "The SFTP server refused the login.",
            None,
        ),
        C::Timeout | C::ConnectionDenied | C::IoError => Verdict::new(
            TestResult::Unreachable,
            "The SFTP server could not be reached.",
            None,
        ),
        C::HostKeyMismatch => Verdict::new(
            TestResult::Failed,
            "The SFTP server's host key is not one the connection trusts.",
            None,
        ),
        // Logged in: the root is only not readable.
        C::NotFound | C::PermissionDenied => {
            Verdict::new(TestResult::Ok, "The SFTP server accepted the login.", None)
        }
        _ => Verdict::new(
            TestResult::Failed,
            "The SFTP server answered, but not as a working connection would.",
            None,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe() -> ProbeRequest {
        match runtara_connections::probe::probe_for("openai_api_key", &serde_json::Value::Null) {
            Ok(Probe::Request(request)) => request,
            other => panic!("a request: {other:?}"),
        }
    }

    fn response(status: u16, body: &str) -> Result<Response, OutboundError> {
        Ok(Response {
            status,
            headers: Vec::new(),
            body: body.as_bytes().to_vec(),
        })
    }

    fn error(
        code: &str,
        status: u16,
        message: &str,
        body: &str,
    ) -> Result<Response, OutboundError> {
        Err(OutboundError {
            code: code.to_owned(),
            message: message.to_owned(),
            status: Some(status),
            body: body.as_bytes().to_vec(),
            retry_after_ms: None,
        })
    }

    #[test]
    fn a_2xx_accepts_a_401_refuses_and_anything_else_fails() {
        assert_eq!(
            classify_http(&probe(), response(200, "{}")).result,
            TestResult::Ok
        );
        let refused = classify_http(&probe(), response(401, "{\"error\":\"bad key sk-123\"}"));
        assert_eq!(refused.result, TestResult::Refused);
        assert_eq!(refused.provider_status, Some(401));
        assert!(
            !refused.message.contains("sk-123"),
            "the provider's body is not shown"
        );
        assert_eq!(
            classify_http(&probe(), response(500, "")).result,
            TestResult::Failed
        );
    }

    #[test]
    fn a_refusal_in_a_200_body_refuses() {
        let slack =
            match runtara_connections::probe::probe_for("slack_bot", &serde_json::Value::Null) {
                Ok(Probe::Request(request)) => request,
                other => panic!("a request: {other:?}"),
            };
        assert_eq!(
            classify_http(
                &slack,
                response(200, r#"{"ok":false,"error":"invalid_auth"}"#)
            )
            .result,
            TestResult::Refused
        );
        assert_eq!(
            classify_http(&slack, response(200, r#"{"ok":true}"#)).result,
            TestResult::Ok
        );
    }

    #[test]
    fn a_host_that_cannot_be_reached_is_unreachable() {
        for answer in [
            error(
                "HTTP_UPSTREAM_ERROR",
                502,
                "Could not connect to upstream service",
                "{}",
            ),
            error(
                "HTTP_UPSTREAM_ERROR",
                502,
                "TLS handshake with upstream service failed",
                "{}",
            ),
            error(
                "HTTP_SERVICE_ERROR",
                504,
                "Upstream service timed out",
                "{}",
            ),
            error("HTTP_DEADLINE_EXCEEDED", 0, "deadline", "{}"),
        ] {
            assert_eq!(
                classify_http(&probe(), answer).result,
                TestResult::Unreachable
            );
        }
    }

    #[test]
    fn a_refused_token_refuses_and_a_denied_address_fails() {
        assert_eq!(
            classify_http(
                &probe(),
                error(
                    "CREDENTIAL_RESOLUTION_FAILED",
                    401,
                    "x",
                    r#"{"permanent":true}"#
                )
            )
            .result,
            TestResult::Refused
        );
        assert_eq!(
            classify_http(&probe(), error("HTTP_DESTINATION_DENIED", 403, "x", "{}")).result,
            TestResult::Failed
        );
    }

    #[test]
    fn a_database_login_refused_is_class_28() {
        let error = |code: &str, sqlstate: Option<&str>| runtara_database_contract::DatabaseError {
            code: code.to_owned(),
            message: String::new(),
            outcome: runtara_database_contract::Outcome::NotStarted,
            retryable: false,
            sqlstate: sqlstate.map(str::to_owned),
            statement_index: None,
        };
        assert_eq!(
            classify_database(&error("DATABASE_EXECUTION_FAILED", Some("28P01"))).result,
            TestResult::Refused
        );
        assert_eq!(
            classify_database(&error("DATABASE_CONNECTION_UNAVAILABLE", None)).result,
            TestResult::Unreachable
        );
    }

    #[tokio::test]
    async fn a_postgres_login_reads_ok_or_the_sqlstate() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for (answer, expected) in [
            (b"R\0\0\0\x08\0\0\0\0".to_vec(), None),
            (
                [b"E\0\0\0\x17SFATAL\0C28P01\0Mno\0\0".as_slice()].concat(),
                Some("28P01".to_owned()),
            ),
        ] {
            let (mut ours, mut theirs) = tokio::io::duplex(1024);
            let server = tokio::spawn(async move {
                let length = theirs.read_i32().await.unwrap();
                let mut startup = vec![0; length as usize - 4];
                theirs.read_exact(&mut startup).await.unwrap();
                assert!(startup.windows(5).any(|w| w == b"user\0"));
                theirs.write_all(&answer).await.unwrap();
            });
            assert_eq!(pg_login(&mut ours, "app", "db").await.unwrap(), expected);
            server.await.unwrap();
        }
    }

    #[test]
    fn an_sftp_login_refused_or_unreachable() {
        use runtara_sftp_contract::SftpErrorCode as C;
        assert_eq!(classify_sftp(C::AuthFailed).result, TestResult::Refused);
        assert_eq!(classify_sftp(C::Timeout).result, TestResult::Unreachable);
        assert_eq!(classify_sftp(C::PermissionDenied).result, TestResult::Ok);
        assert_eq!(classify_sftp(C::HostKeyMismatch).result, TestResult::Failed);
    }
}

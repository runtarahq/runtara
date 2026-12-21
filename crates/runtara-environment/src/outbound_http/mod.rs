//! Native outbound HTTP service shared by host invocations: what a guest's
//! request through the workflow API becomes. A connection's request is
//! pinned to its base URL (declared or compiled), rate-limited, and sent by
//! seal with the secret attached or the request signed; a public one is
//! guarded against private addresses. The server builds one for its runner,
//! and a test runner can build its own (`NativeOutboundHttp::new`).
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use runtara_connections::{ConnectionsFacade, RateLimitEventType, ResolvedConnectionAuth};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::OnceLock;

pub mod connection_resolver;
pub mod presign;
pub mod proxy_url;

pub use connection_resolver::NativeConnectionResolver;
pub use presign::PresignService;

use proxy_url::ProxyReject;
use runtara_component_host::outbound_http::{
    self, Destination, OutboundContext, OutboundError, OutboundHttpHost, RequestOptions, Response,
};

/// Rollout posture for the base-URL pin (`RUNTARA_PROXY_STRICT_BASE_URL`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyStrictMode {
    /// Reject a request whose URL cannot be pinned to the connection base
    /// (default, fail-closed).
    Enforce,
    /// Forward with the legacy host-only rewrite but log `proxy.pin.violation`.
    Warn,
    /// Forward with the legacy host-only rewrite, no logging.
    Off,
}

/// Read `RUNTARA_PROXY_STRICT_BASE_URL` once. Default = enforce (fail-closed).
pub fn proxy_strict_mode() -> ProxyStrictMode {
    static MODE: OnceLock<ProxyStrictMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        match std::env::var("RUNTARA_PROXY_STRICT_BASE_URL")
            .ok()
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("warn") => ProxyStrictMode::Warn,
            Some("off") => ProxyStrictMode::Off,
            _ => ProxyStrictMode::Enforce,
        }
    })
}

#[cfg(any(test, feature = "outbound-test-support"))]
static TEST_ALLOW_PROXY_HTTP_LOOPBACK: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Test-only escape hatch allowing `http://127.0.0.1` / `http://localhost`
/// proxy base URLs without mutating `RUNTARA_PROXY_ALLOW_HTTP_HOSTS`.
#[cfg(any(test, feature = "outbound-test-support"))]
pub fn allow_proxy_http_loopback_for_tests() {
    TEST_ALLOW_PROXY_HTTP_LOOPBACK.store(true, std::sync::atomic::Ordering::Release);
}

/// Hosts allowed to use an `http://` (non-TLS) base URL
/// (`RUNTARA_PROXY_ALLOW_HTTP_HOSTS`). Empty = https-only.
pub fn proxy_allow_http_hosts() -> Vec<String> {
    #[cfg(any(test, feature = "outbound-test-support"))]
    if TEST_ALLOW_PROXY_HTTP_LOOPBACK.load(std::sync::atomic::Ordering::Acquire) {
        return vec!["127.0.0.1".to_string(), "localhost".to_string()];
    }
    static HOSTS: OnceLock<Vec<String>> = OnceLock::new();
    HOSTS
        .get_or_init(|| {
            std::env::var("RUNTARA_PROXY_ALLOW_HTTP_HOSTS")
                .unwrap_or_default()
                .split(',')
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .clone()
}

/// The pre-WP1 host-only rewrite, kept for warn/off rollout modes so behavior
/// is byte-for-byte identical to before enforcement. Does NOT enforce the base
/// path. New deployments default to enforce and never reach this.
fn apply_legacy_pin(final_url: &str, base: Option<&str>) -> Result<String, (u16, Value)> {
    match base {
        Some(base) => {
            if final_url.starts_with('/') {
                Ok(format!("{}{}", base.trim_end_matches('/'), final_url))
            } else {
                let mut out = final_url.to_string();
                if let (Ok(mut parsed), Ok(base_parsed)) =
                    (url::Url::parse(final_url), url::Url::parse(base))
                {
                    let _ = parsed.set_host(base_parsed.host_str());
                    let _ = parsed.set_scheme(base_parsed.scheme());
                    match base_parsed.port() {
                        Some(port) => {
                            let _ = parsed.set_port(Some(port));
                        }
                        None => {
                            let _ = parsed.set_port(None);
                        }
                    }
                    out = parsed.to_string();
                }
                Ok(out)
            }
        }
        None if final_url.starts_with('/') => Err((
            400,
            json!({"error": "Relative URL requires a connection with a base URL"}),
        )),
        None => Ok(final_url.to_string()),
    }
}

/// Map a [`ProxyReject`] to the proxy's HTTP error contract.
fn map_proxy_reject(reject: &ProxyReject, connection_id: &str) -> (u16, Value) {
    match reject {
        ProxyReject::NoBaseUrl | ProxyReject::EmptyBaseUrl => (
            502,
            json!({
                "error": "CONNECTION_BASE_URL_REQUIRED",
                "message": format!(
                    "Connection '{connection_id}' has no base URL; the proxy refuses to forward \
                     injected credentials to an unpinned host. Set an https base URL on the connection."
                ),
                "connection_id": connection_id,
            }),
        ),
        ProxyReject::UnparseableBaseUrl(_) => (
            502,
            json!({
                "error": "CONNECTION_BASE_URL_INVALID",
                "message": "Connection base URL is not a valid URL",
                "connection_id": connection_id,
            }),
        ),
        ProxyReject::NonHttpsBaseUrl(_) => (
            400,
            json!({
                "error": "CONNECTION_BASE_URL_NOT_HTTPS",
                "message": "Connection base URL must use HTTPS",
                "connection_id": connection_id,
            }),
        ),
        ProxyReject::UnparseableAgentUrl(_) => (
            400,
            json!({
                "error": "INVALID_REQUEST_URL",
                "message": "Request URL is not valid",
            }),
        ),
        ProxyReject::PathEscape { .. } => (
            403,
            json!({
                "error": "PATH_OUTSIDE_BASE",
                "message": "Request path is outside the connection base path",
                "connection_id": connection_id,
            }),
        ),
    }
}

/// Select the URL-pinning policy for one connection-scoped proxy request.
///
/// An mTLS client certificate is an authentication credential in its own
/// right, so it cannot inherit the generic HTTP development or warn/off
/// rollout exceptions. The Rustls client enforces the same HTTPS-only policy
/// at dispatch time; this function rejects the request earlier and makes the
/// proxy's decision auditable.
fn connection_pin_policy(
    uses_mtls: bool,
    uses_aws_signing: bool,
    signs_requests: bool,
    relax_path: bool,
) -> (ProxyStrictMode, proxy_url::PinOptions) {
    let effective_mode = if uses_mtls || uses_aws_signing || signs_requests {
        ProxyStrictMode::Enforce
    } else {
        proxy_strict_mode()
    };
    let pin_opts = proxy_url::PinOptions {
        enforce_path_prefix: !relax_path,
        allow_http_base_hosts: if uses_mtls {
            Vec::new()
        } else {
            proxy_allow_http_hosts()
        },
    };
    (effective_mode, pin_opts)
}

/// The host's outbound HTTP for guests ([`OutboundHttpHost`]).
pub struct NativeOutboundHttp {
    /// The connections a request names, their secrets sealed.
    pub facade: Arc<ConnectionsFacade>,
    /// What sends a public request; seal sends a connection's.
    pub client: reqwest::Client,
    /// A stand-in for the API of a connection type whose API is otherwise
    /// fixed, by type, for end-to-end tests (the server's
    /// `RUNTARA_STAND_IN_API_BASES`): its requests go there. seal's policy
    /// must name the same stand-in.
    pub stand_in_api_bases: std::collections::BTreeMap<String, String>,
    /// Whether a connection's token bucket is checked before each request
    /// (the server's `ADAPTIVE_RATE_LIMITING`, on by default).
    pub adaptive_rate_limiting: bool,
}

impl NativeOutboundHttp {
    /// Requests through `facade`'s connections, sent by `client`
    /// (`runtara_connections::net::build_hardened_client`), rate-limited,
    /// with no stand-in APIs.
    pub fn new(facade: Arc<ConnectionsFacade>, client: reqwest::Client) -> Self {
        Self {
            facade,
            client,
            stand_in_api_bases: Default::default(),
            adaptive_rate_limiting: true,
        }
    }
}

// Flatten only inside the existing provider implementation. The guest contract
// distinguishes connection and public requests and carries no caller identity.
struct OutboundRequest {
    method: String,
    url: String,
    headers: HashMap<String, String>,
    body: Option<Vec<u8>>,
    connection_id: Option<String>,
    ai_provider: Option<String>,
    aws_service: Option<String>,
    endpoint: Option<String>,
    max_response_bytes: Option<usize>,
    /// The connection itself, for one not saved yet (a test of it): used in
    /// place of the stored one `connection_id` would name. Nothing is
    /// recorded against it, since there is no connection to record against.
    unsaved: Option<runtara_connections::repository::connections::ConnectionWithParameters>,
}

impl NativeOutboundHttp {
    /// The request as this process sends it, for the run `context` is of.
    fn prepared(
        context: &OutboundContext,
        request: RequestOptions,
    ) -> Result<OutboundRequest, OutboundError> {
        if context.tenant_id.trim().is_empty() {
            return Err(outbound_http::error(
                "HTTP_UNAVAILABLE",
                "Authoritative tenant is not configured",
            ));
        }
        let limit = outbound_http::response_limit(request.max_response_bytes)?;
        let mut internal = OutboundRequest {
            method: request.method,
            url: String::new(),
            headers: guest_headers(request.headers),
            body: request.body,
            connection_id: None,
            ai_provider: None,
            aws_service: None,
            endpoint: None,
            max_response_bytes: Some(limit),
            unsaved: None,
        };
        match request.destination {
            Destination::Public(url) => internal.url = url,
            Destination::Connection(connection) => {
                if connection.connection_id.trim().is_empty() {
                    return Err(outbound_http::error(
                        "HTTP_INVALID_REQUEST",
                        "Connection ID must not be empty",
                    ));
                }
                internal.url = connection.url;
                internal.connection_id = Some(connection.connection_id);
                internal.ai_provider = connection.ai_provider;
                internal.aws_service = connection.aws_service;
                internal.endpoint = connection.endpoint;
            }
        }
        Ok(internal)
    }
}

impl NativeOutboundHttp {
    /// A request through `connection`, a connection not saved yet, as a run's
    /// request through a saved one is sent: its secrets are the ones seal
    /// made for the id the offer gave, and seal, the base-URL pin, the egress
    /// policy and the address guard apply as they do for any. Nothing is
    /// recorded against it. A test of a connection before it is saved.
    pub async fn request_unsaved(
        &self,
        tenant_id: &str,
        connection: runtara_connections::repository::connections::ConnectionWithParameters,
        request: RequestOptions,
    ) -> Result<Response, OutboundError> {
        let timeout = outbound_http::timeout(request.timeout_ms)?;
        let context = OutboundContext {
            tenant_id: tenant_id.to_owned(),
            instance_id: None,
        };
        let mut internal = Self::prepared(&context, request)?;
        if internal.connection_id.as_deref() != Some(connection.id.as_str()) {
            return Err(outbound_http::error(
                "HTTP_INVALID_REQUEST",
                "The request names another connection",
            ));
        }
        internal.unsaved = Some(connection);
        let answered = tokio::time::timeout(
            timeout,
            execute_request(tenant_id, self, internal, Reading::Whole),
        )
        .await
        .map_err(|_| {
            outbound_http::error(
                "HTTP_DEADLINE_EXCEEDED",
                "HTTP request timeout: deadline elapsed",
            )
        })?
        .map_err(|(status, body)| service_error(status, body))?;
        match answered {
            Answered::Whole(response) => Ok(response),
            Answered::Streamed(_) => unreachable!("a whole answer was asked for"),
        }
    }
}

#[async_trait::async_trait]
impl OutboundHttpHost for NativeOutboundHttp {
    #[tracing::instrument(skip_all, fields(tenant_id = %context.tenant_id, instance_id = context.instance_id.as_deref()))]
    async fn request(
        &self,
        context: &OutboundContext,
        request: RequestOptions,
    ) -> Result<Response, OutboundError> {
        let timeout = outbound_http::timeout(request.timeout_ms)?;
        let internal = Self::prepared(context, request)?;
        let answered = tokio::time::timeout(
            timeout,
            execute_request(&context.tenant_id, self, internal, Reading::Whole),
        )
        .await
        .map_err(|_| {
            outbound_http::error(
                "HTTP_DEADLINE_EXCEEDED",
                "HTTP request timeout: deadline elapsed",
            )
        })?
        .map_err(|(status, body)| service_error(status, body))?;
        match answered {
            Answered::Whole(response) => Ok(response),
            Answered::Streamed(_) => unreachable!("a whole answer was asked for"),
        }
    }

    /// The answer's body is handed over as it arrives. Its head is the
    /// caller's to wait for and its body the caller's to bound
    /// (`outbound_http::send_streamed`).
    #[tracing::instrument(skip_all, fields(tenant_id = %context.tenant_id, instance_id = context.instance_id.as_deref()))]
    async fn request_streamed(
        &self,
        context: &OutboundContext,
        request: RequestOptions,
    ) -> Result<outbound_http::StreamedResponse, OutboundError> {
        let internal = Self::prepared(context, request)?;
        match execute_request(&context.tenant_id, self, internal, Reading::Streamed)
            .await
            .map_err(|(status, body)| service_error(status, body))?
        {
            Answered::Whole(response) => Ok(response.into()),
            Answered::Streamed(response) => Ok(response),
        }
    }
}

/// How an upstream answer is read.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reading {
    /// Whole, within the request's byte limit.
    Whole,
    /// As it arrives: the body is handed on.
    Streamed,
}

/// An upstream answer, as it was asked to be read. An answer this process
/// makes itself (a refusal, a 429 of its own) is whole either way.
enum Answered {
    Whole(Response),
    Streamed(outbound_http::StreamedResponse),
}

impl From<Response> for Answered {
    fn from(response: Response) -> Self {
        Self::Whole(response)
    }
}

fn service_error(status: u16, body: Value) -> OutboundError {
    let code = body
        .get("code")
        .and_then(Value::as_str)
        .or_else(|| {
            body.get("error")
                .and_then(Value::as_str)
                .filter(|code| code.bytes().all(|b| b.is_ascii_uppercase() || b == b'_'))
        })
        .unwrap_or(match status {
            400 => "HTTP_INVALID_REQUEST",
            401 => "HTTP_AUTH_FAILED",
            403 => "HTTP_DESTINATION_DENIED",
            404 => "CONNECTION_NOT_FOUND",
            413 => "HTTP_TOO_LARGE",
            502 => "HTTP_UPSTREAM_ERROR",
            _ => "HTTP_SERVICE_ERROR",
        });
    OutboundError {
        code: code.to_owned(),
        message: body
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("Outbound HTTP request failed")
            .to_owned(),
        status: Some(status),
        retry_after_ms: body.get("retry_after_ms").and_then(Value::as_u64),
        body: serde_json::to_vec(&body).expect("JSON error body serializes"),
    }
}

/// Apply an agent-declared AWS service to a resolved connection descriptor.
///
/// AWS credentials are service-agnostic — the calling agent names the service
/// it is signing for via the explicit `aws-service` field. This overrides the
/// resolved SigV4 signing service and, when the connection pinned no explicit
/// endpoint, synthesizes the default regional endpoint
/// (`https://{service}.{region}.amazonaws.com`). The net effect: one generic
/// `aws_credentials` connection can serve SQS, DynamoDB, SNS, … without a
/// per-service connection type. No-op unless the connection actually resolved
/// AWS SigV4 signing (so the field on a non-AWS connection does nothing).
fn apply_aws_service_override(aws_service: Option<&str>, resolved: &mut ResolvedConnectionAuth) {
    if let Some(service) = aws_service
        && let Some(aws) = resolved.aws_signing.as_mut()
    {
        aws.service = service.to_string();
        if resolved.base_url.is_none() {
            resolved.base_url = Some(
                runtara_connections::auth::provider_auth::aws_default_endpoint(
                    service,
                    &aws.region,
                ),
            );
        }
    }
}

/// Point a request at a descriptor-declared alternate endpoint of its connection.
///
/// Providers routinely split one credential across more than one host — the same
/// Intuit OAuth token authenticates both the Accounting API and the GraphQL API
/// where dimension/custom-field labels live. The base-URL pin (correctly) makes
/// the second host unreachable, so the connection type declares it up front in
/// `named_endpoints` and the caller selects it **by name**. The caller never
/// supplies a URL: the reachable set is `&'static` in the descriptor and cannot be
/// influenced by connection parameters, so this widens egress only to hosts a
/// descriptor author vetted.
///
/// Runs before the pin, so `pin_url_to_base` then enforces host, scheme and path
/// containment against the *selected* endpoint — nothing is relaxed.
///
/// Any failure is a hard reject (403). In particular an undeclared name must NOT
/// fall through to the connection's default base URL: a typo'd selector would
/// otherwise quietly send the credential to the wrong API and look like a
/// provider-side 404.
fn apply_named_endpoint_override(
    endpoint: Option<&str>,
    connection_id: &str,
    integration_id: &str,
    params: &Value,
    final_headers: &mut HashMap<String, String>,
    resolved: &mut ResolvedConnectionAuth,
) -> Result<(), (u16, Value)> {
    let Some(name) = endpoint.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };

    let selected = runtara_connections::auth::provider_auth::resolve_named_endpoint_for(
        integration_id,
        name,
        params,
    )
    .map_err(|e| {
        tracing::warn!(
            target: "proxy",
            connection_id,
            integration_id,
            endpoint = name,
            reason = %e,
            "proxy.named_endpoint.rejected"
        );
        (
            403,
            json!({
                "error": format!("Named endpoint rejected: {e}"),
                "code": "NAMED_ENDPOINT_REJECTED",
            }),
        )
    })?;

    // Declared headers never overwrite an existing one — most importantly the
    // `Authorization` the credential resolution just injected. The macro also
    // refuses to compile a descriptor that declares `Authorization`, so this is
    // belt-and-braces rather than the only guard.
    for (header_name, header_value) in selected.headers {
        if !final_headers
            .keys()
            .any(|key| key.eq_ignore_ascii_case(&header_name))
        {
            final_headers.insert(header_name, header_value);
        }
    }
    resolved.base_url = Some(selected.base_url);
    Ok(())
}

/// Map a credential-resolution failure onto the proxy's HTTP error contract.
///
/// A PERMANENT failure (the identity provider rejected the credentials/grant —
/// wrong client secret, dead refresh token) becomes **401** with
/// `{"code": "CREDENTIAL_RESOLUTION_FAILED", "permanent": true}` so agents
/// classify it permanent and stop durable-retrying; a transient failure
/// (transport, provider 5xx/429) keeps the legacy **502**. The `error` string
/// shape is preserved for compatibility with existing consumers.
fn map_credential_resolution_error(e: &runtara_connections::ConnectionsError) -> (u16, Value) {
    let permanent = matches!(
        e,
        runtara_connections::ConnectionsError::AuthResolution(err) if err.permanent
    );
    let status = if permanent { 401 } else { 502 };
    (
        status,
        json!({
            "error": "Credential resolution failed",
            "code": "CREDENTIAL_RESOLUTION_FAILED",
            "permanent": permanent,
        }),
    )
}

/// The request's content. A POST, PUT or PATCH with none still says so with
/// `Content-Length: 0`: hyper writes no length for an empty body, and some
/// servers refuse such a request with 411 Length Required (eBay's edge, for
/// `publishOffer`). The guest cannot set the header itself; framing headers
/// are the host's (see [`guest_headers`]).
fn with_content(
    builder: reqwest::RequestBuilder,
    method: &str,
    body: Option<Vec<u8>>,
) -> reqwest::RequestBuilder {
    let has_content = body.as_ref().is_some_and(|bytes| !bytes.is_empty());
    match body {
        Some(bytes) if has_content => builder.body(bytes),
        _ if matches!(method, "POST" | "PUT" | "PATCH") => {
            builder.header(reqwest::header::CONTENT_LENGTH, "0")
        }
        _ => builder,
    }
}

/// Native outbound execution, shared by all injected component hosts.
async fn execute_request(
    tenant_id: &str,
    host: &NativeOutboundHttp,
    mut request: OutboundRequest,
    reading: Reading,
) -> Result<Answered, (u16, Value)> {
    let facade: &ConnectionsFacade = &host.facade;
    let client = &host.client;
    // Mutable copies we'll enrich with connection data
    let response_limit = proxy_response_limit(request.max_response_bytes)?;
    let mut final_headers = request.headers.clone();
    let mut final_url = request.url.clone();
    // A connection's type and parameters, where a request presents a
    // credential. Its secrets are markers, not values: seal attaches them
    // (a token, a signature, a client certificate) and sends the request.
    let mut sealed_connection: Option<(String, Value)> = None;
    // The connection's parameters and status as read, for what the
    // provider's answer says of its credentials.
    let mut judged: Option<(Value, runtara_connections::types::ConnectionStatus)> = None;

    // ── Connection credential injection ──────────────────────────────────
    // A connection not saved yet records nothing: there is none to record against.
    let unsaved = request.unsaved.take();
    let records = unsaved.is_none();
    if let Some(ref connection_id) = request.connection_id {
        let conn = match unsaved {
            Some(conn) => conn,
            None => facade
                .get_with_parameters(connection_id, tenant_id)
                .await
                .map_err(|_e| (500, json!({"error": "Connection lookup failed"})))?
                .ok_or_else(|| {
                    (
                        404,
                        json!({
                            "error": format!("Connection '{}' not found", connection_id),
                            "code": "CONNECTION_NOT_FOUND",
                        }),
                    )
                })?,
        };

        let integration_id = conn.integration_id.as_deref().unwrap_or("");
        ensure_ai_provider_connection_compatible(
            request.ai_provider.as_deref(),
            connection_id,
            integration_id,
        )?;
        let params = conn
            .connection_parameters
            .as_ref()
            .cloned()
            .unwrap_or(json!({}));

        let mut credential_headers = HashMap::new();
        let mut resolved = facade
            .resolve_connection_auth(
                connection_id,
                tenant_id,
                integration_id,
                &params,
                &mut credential_headers,
            )
            .await
            .map_err(|e| map_credential_resolution_error(&e))?;
        merge_authoritative_headers(&mut final_headers, credential_headers);

        // Agent-declared AWS service (generic AWS credentials) — see
        // `apply_aws_service_override`.
        apply_aws_service_override(request.aws_service.as_deref(), &mut resolved);

        // Agent-selected alternate endpoint of this connection type — see
        // `apply_named_endpoint_override`. Runs before the pin so the selected
        // endpoint becomes the pin base and is still fully enforced.
        apply_named_endpoint_override(
            request.endpoint.as_deref(),
            connection_id,
            integration_id,
            &params,
            &mut final_headers,
            &mut resolved,
        )?;

        // A stand-in for the type's API, in end-to-end tests
        // (`RUNTARA_STAND_IN_API_BASES`): seal's policy names it too.
        if let Some(base) = host.stand_in_api_bases.get(integration_id) {
            resolved.base_url = Some(base.clone());
        }

        // Unlike generic HTTP connections, mTLS has no development HTTP
        // escape hatch. A manually-created or legacy record must not gain a
        // warn/off-mode path around that invariant. seal presents the
        // certificate on the connection it opens, over TLS only.
        let uses_mtls = integration_id == "http_mtls";

        // Record analytics off the request path. This can hit Redis and
        // PostgreSQL, and should not delay the upstream call.
        if records {
            record_credential_request_async(
                facade,
                connection_id,
                tenant_id,
                RateLimitEventType::Request,
                None,
            );
        }

        // ── Pin the request URL to the connection base URL (fail-closed) ─────
        // A connection-scoped request must never forward the injected
        // credential to a host the connection did not declare, nor escape its
        // base path. `pin_url_to_base` (proxy_url.rs) is the single decision
        // point. Path enforcement is relaxed where the path is the payload
        // (object stores, MCP single endpoint, signed requests). Signed
        // integrations always enforce — warn mode would sign+send a request
        // bound to an unpinned URL.
        let relax_path =
            integration_id == "mcp" || resolved.aws_signing.is_some() || resolved.signs_requests;
        let (effective_mode, pin_opts) = connection_pin_policy(
            uses_mtls,
            resolved.aws_signing.is_some(),
            resolved.signs_requests,
            relax_path,
        );
        match proxy_url::pin_url_to_base(&final_url, resolved.base_url.as_deref(), true, &pin_opts)
        {
            Ok(pinned) => final_url = pinned,
            Err(reject) => match effective_mode {
                ProxyStrictMode::Enforce => {
                    return Err(map_proxy_reject(&reject, connection_id));
                }
                ProxyStrictMode::Warn => {
                    tracing::warn!(
                        target: "proxy",
                        connection_id = connection_id.as_str(),
                        "proxy.pin.violation (warn mode — forwarding legacy-pinned; will be REJECTED under enforce)"
                    );
                    final_url = apply_legacy_pin(&final_url, resolved.base_url.as_deref())?;
                }
                ProxyStrictMode::Off => {
                    final_url = apply_legacy_pin(&final_url, resolved.base_url.as_deref())?;
                }
            },
        }

        let aws_signing = resolved.aws_signing;
        // What the request presents to seal: the connection's parameters,
        // with the access token got for it if its OAuth secrets are sealed.
        let mut presenting = resolved.sealed_parameters.unwrap_or_else(|| params.clone());
        // A sealed AWS key signs for the service this request is for: the
        // one the agent named, or the connection's own.
        if let Some(aws) = &aws_signing {
            presenting[runtara_connections::sealed::policy::AWS_SERVICE_FIELD] =
                Value::String(aws.service.clone());
        }
        // A sealed connection whose settings use no credential (an MCP server
        // with no auth) presents nothing, and is sent like any other.
        if conn.sealed
            && !runtara_connections::sealed::request_fields(integration_id, &presenting).is_empty()
        {
            sealed_connection = Some((integration_id.to_string(), presenting));
            judged = Some((params.clone(), conn.status.clone()));
        }

        // ── Pre-flight rate limit check ────────────────────────────────────
        // If adaptive rate limiting is enabled, check the token bucket before
        // dispatching upstream. When tokens are exhausted, return a synthetic
        // 429 with Retry-After so the agent's #[resilient] retry loop can use
        // durable_sleep() (suspendable/resumable) to wait.
        if host.adaptive_rate_limiting
            && records
            && let Err(retry_after_ms) = facade
                .check_rate_limit(tenant_id, connection_id, &conn.rate_limit_config)
                .await
        {
            record_credential_request_async(
                facade,
                connection_id,
                tenant_id,
                RateLimitEventType::RateLimited,
                Some(json!({
                    "source": "preflight",
                    "retry_after_ms": retry_after_ms
                })),
            );

            tracing::info!(
                target: "proxy",
                connection_id = connection_id,
                retry_after_ms = retry_after_ms,
                "Pre-flight rate limit: returning 429 for durable retry"
            );

            // Return synthetic 429 with precise Retry-After in milliseconds.
            let retry_after_secs = (retry_after_ms / 1000).max(1);
            let mut headers = HashMap::new();
            headers.insert("retry-after".to_string(), retry_after_secs.to_string());
            headers.insert("retry-after-ms".to_string(), retry_after_ms.to_string());
            return Ok(Answered::Whole(Response {
                status: 429,
                headers: headers.into_iter().collect(),
                body: serde_json::to_vec(&json!({
                    "error": "Rate limited (pre-flight)",
                    "retry_after_ms": retry_after_ms
                }))
                .expect("rate limit JSON serializes"),
            }));
        }
    }

    // ── SSRF protection: block private/internal IP ranges ─────────────────
    reject_private_url(&final_url).await?;

    tracing::info!(
        target: "proxy",
        method = %request.method,
        connection_id = ?request.connection_id,
        header_count = final_headers.len(),
        "Proxy forwarding request"
    );

    // ── Build outbound request ───────────────────────────────────────────
    let method = request.method.to_uppercase();
    let reqwest_method = method.parse::<reqwest::Method>().map_err(|_| {
        (
            400,
            json!({"error": format!("Invalid HTTP method: {}", method)}),
        )
    })?;

    let body_bytes = request.body;

    // A key that signs requests signs nothing here: seal signs the request
    // it sends, with the body's hash.

    // ── Sealed credentials: seal sends the request ───────────────────────
    // Everything above still applies: the URL is pinned to the connection's
    // base, rate limits are checked, and headers the connection type adds are
    // set. seal then attaches the secret, and refuses any destination the
    // secret's own policy does not allow.
    if let (Some((integration_id, params)), Some(connection_id)) =
        (&sealed_connection, request.connection_id.as_deref())
    {
        let sealed = facade.sealed();
        if reading == Reading::Streamed {
            let upstream = sealed
                .send_for_proxy(
                    tenant_id,
                    connection_id,
                    integration_id,
                    params,
                    &method,
                    &final_url,
                    final_headers,
                    body_bytes,
                )
                .await
                .map_err(|error| map_sealed_send_error(&error, connection_id))?;
            let status = upstream.status().as_u16();
            let headers = header_pairs(upstream.headers());
            track_upstream_429(
                facade,
                tenant_id,
                records.then_some(connection_id),
                status,
                retry_after(&headers),
            );
            note_answer_async(
                facade,
                tenant_id,
                connection_id,
                integration_id,
                judged.as_ref(),
                status,
            );
            return Ok(Answered::Streamed(outbound_http::StreamedResponse {
                status,
                headers,
                body: axum::body::Body::new(upstream.into_body()),
            }));
        }
        let upstream = sealed
            .send_bounded(
                tenant_id,
                connection_id,
                integration_id,
                params,
                &method,
                &final_url,
                final_headers,
                body_bytes,
                response_limit,
            )
            .await
            .map_err(|error| map_sealed_send_error(&error, connection_id))?;
        track_upstream_429(
            facade,
            tenant_id,
            records.then_some(connection_id),
            upstream.status,
            upstream
                .headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("retry-after"))
                .map(|(_, value)| value.as_str()),
        );
        note_answer_async(
            facade,
            tenant_id,
            connection_id,
            integration_id,
            judged.as_ref(),
            upstream.status,
        );
        return Ok(Answered::Whole(Response {
            status: upstream.status,
            headers: upstream.headers,
            body: upstream.body,
        }));
    }

    // A request that presents no credential is this process's to send.
    let mut req_builder = client.request(reqwest_method, &final_url);

    // Set headers
    let mut header_map = HeaderMap::new();
    for (k, v) in &final_headers {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            header_map.insert(name, val);
        }
    }
    req_builder = req_builder.headers(header_map);

    req_builder = with_content(req_builder, &method, body_bytes);

    // ── Execute request ──────────────────────────────────────────────────
    let response = req_builder
        .send()
        .await
        .map_err(|_e| (502, json!({"error": "Upstream request failed"})))?;

    let status = response.status().as_u16();

    // Handed on as it arrives: the caller holds it to its limits.
    if reading == Reading::Streamed {
        let headers = header_pairs(response.headers());
        track_upstream_429(
            facade,
            tenant_id,
            request.connection_id.as_deref().filter(|_| records),
            status,
            retry_after(&headers),
        );
        let pieces = futures_util::stream::unfold(Some(response), |response| async move {
            let mut response = response?;
            match response.chunk().await {
                Ok(Some(piece)) => Some((Ok(piece), Some(response))),
                Ok(None) => None,
                Err(error) => Some((Err(error), None)),
            }
        });
        return Ok(Answered::Streamed(outbound_http::StreamedResponse {
            status,
            headers,
            body: axum::body::Body::from_stream(pieces),
        }));
    }

    // Collect response headers
    let mut resp_headers = HashMap::new();
    for (name, value) in response.headers().iter() {
        if let Ok(v) = value.to_str() {
            resp_headers.insert(name.to_string(), v.to_string());
        }
    }

    // Read response body
    let header_bytes = resp_headers.iter().fold(2usize, |size, (name, value)| {
        size.saturating_add(name.len())
            .saturating_add(value.len())
            .saturating_add(16)
    });
    let body_limit = response_limit.checked_sub(header_bytes).ok_or_else(||
        (413, json!({"error": "Upstream response headers exceed byte limit", "code": "RESPONSE_TOO_LARGE"})))?;
    let resp_body_bytes = read_bounded_response(response, body_limit).await?;

    track_upstream_429(
        facade,
        tenant_id,
        request.connection_id.as_deref().filter(|_| records),
        status,
        resp_headers
            .get("retry-after")
            .or_else(|| resp_headers.get("Retry-After"))
            .map(String::as_str),
    );

    Ok(Answered::Whole(Response {
        status,
        headers: resp_headers.into_iter().collect(),
        body: resp_body_bytes,
    }))
}

/// A response's headers that are text, as pairs.
fn header_pairs(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .filter_map(|(name, value)| Some((name.to_string(), value.to_str().ok()?.to_owned())))
        .collect()
}

/// Its `Retry-After`, if it says one.
fn retry_after(headers: &[(String, String)]) -> Option<&str> {
    headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("retry-after"))
        .map(|(_, value)| value.as_str())
}

// ============================================================================
// Helpers
// ============================================================================

/// Record an upstream 429 on a connection's request, for analytics.
fn track_upstream_429(
    facade: &ConnectionsFacade,
    tenant_id: &str,
    connection_id: Option<&str>,
    status: u16,
    retry_after: Option<&str>,
) {
    let Some(connection_id) = connection_id.filter(|_| status == 429) else {
        return;
    };
    let retry_after = retry_after.and_then(|v| v.parse::<u64>().ok());

    record_credential_request_async(
        facade,
        connection_id,
        tenant_id,
        RateLimitEventType::RateLimited,
        Some(json!({
            "source": "upstream_429",
            "retry_after_secs": retry_after
        })),
    );

    tracing::warn!(
        target: "proxy",
        connection_id,
        retry_after_secs = ?retry_after,
        "Upstream returned 429 — rate limited"
    );
}

/// What the agent is told when a request with sealed credentials got no
/// response. seal's detail has identifiers and static text only; it is logged,
/// and the agent gets seal's code.
fn map_sealed_send_error(
    error: &runtara_connections::sealed::SendError,
    connection_id: &str,
) -> (u16, Value) {
    use runtara_connections::sealed::{SealErrorCode, SendError};
    match error {
        SendError::InvalidRequest => (400, json!({"error": "Invalid outbound request"})),
        SendError::TooLarge => (
            413,
            json!({"error": "Upstream response exceeds byte limit", "code": "RESPONSE_TOO_LARGE"}),
        ),
        SendError::BodyFailed => (
            502,
            json!({"error": "Failed to read upstream response body"}),
        ),
        SendError::Seal(error) => {
            tracing::warn!(
                target: "proxy",
                connection_id,
                code = error.code.as_str(),
                detail = %error.detail,
                "seal did not send the request"
            );
            let (status, message) = match error.code {
                SealErrorCode::UpstreamConnect => (502, "Could not connect to upstream service"),
                SealErrorCode::UpstreamTls => (502, "TLS handshake with upstream service failed"),
                SealErrorCode::UpstreamTimeout => (504, "Upstream service timed out"),
                SealErrorCode::UpstreamReset => {
                    (502, "Upstream service closed the connection unexpectedly")
                }
                SealErrorCode::ResponseTooLarge => (502, "Upstream response exceeds byte limit"),
                SealErrorCode::ResponseUnparseable => {
                    (502, "Upstream returned an unparseable HTTP response")
                }
                SealErrorCode::BodyTooLarge => (413, "Request body exceeds maximum allowed size"),
                SealErrorCode::LimitExceeded => (429, "Connection request rate limit exceeded"),
                SealErrorCode::PolicyDenied | SealErrorCode::DestinationRefused => (
                    403,
                    "Request destination is not permitted by the connection's credential policy",
                ),
                SealErrorCode::OpenFailed
                | SealErrorCode::KeysetUnknown
                | SealErrorCode::KeysUnavailable => {
                    (502, "Could not open the connection's sealed credentials")
                }
                SealErrorCode::CallerDenied => (
                    403,
                    "Caller is not authorized to use the connection's credentials",
                ),
                SealErrorCode::BadRequest | SealErrorCode::Conflict => {
                    (400, "Outbound request was rejected before sending")
                }
                SealErrorCode::Transport | SealErrorCode::Internal | _ => {
                    (502, "Credential proxy failed to send the request")
                }
            };
            (
                status,
                json!({
                    "error": message,
                    "code": format!("SEAL_{}", error.code.as_str()),
                    "connection_id": connection_id,
                }),
            )
        }
    }
}

fn remove_headers(headers: &mut HashMap<String, String>, names: &[&str]) {
    headers.retain(|key, _| !names.iter().any(|name| key.eq_ignore_ascii_case(name)));
}

fn merge_authoritative_headers(
    headers: &mut HashMap<String, String>,
    injected: HashMap<String, String>,
) {
    for (name, value) in injected {
        remove_headers(headers, &[&name]);
        headers.insert(name.to_ascii_lowercase(), value);
    }
}

const MAX_PROXY_RESPONSE_BYTES: usize = outbound_http::MAX_RESPONSE_BYTES;

fn proxy_response_limit(requested: Option<usize>) -> Result<usize, (u16, Value)> {
    match requested {
        Some(0) => Err((
            400,
            json!({"error": "Response byte limit must be positive"}),
        )),
        Some(limit) => Ok(limit.min(MAX_PROXY_RESPONSE_BYTES)),
        None => Ok(MAX_PROXY_RESPONSE_BYTES),
    }
}

async fn read_bounded_response(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, (u16, Value)> {
    let too_large = || {
        (
            413,
            json!({
                "error": "Upstream response exceeds byte limit", "code": "RESPONSE_TOO_LARGE", "limit": limit
            }),
        )
    };
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(too_large());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_e| {
        (
            502,
            json!({"error": "Failed to read upstream response body"}),
        )
    })? {
        if chunk.len() > limit.saturating_sub(body.len()) {
            return Err(too_large());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn ensure_ai_provider_connection_compatible(
    provider: Option<&str>,
    connection_id: &str,
    integration_id: &str,
) -> Result<(), (u16, Value)> {
    let Some(provider) = provider else {
        return Ok(());
    };
    if runtara_ai::provider::provider_supports_integration(provider, integration_id) {
        return Ok(());
    }
    Err((
        400,
        json!({
            "error": "AI_PROVIDER_CONNECTION_MISMATCH",
            "message": format!(
                "AI provider '{}' is not compatible with connection '{}' integration '{}'",
                provider, connection_id, integration_id
            ),
            "provider": provider,
            "connection_id": connection_id,
            "integration_id": integration_id
        }),
    ))
}

/// What the provider's answer says of the connection's credentials, written
/// off the request path ([`ConnectionsFacade::note_answer`]): nothing unless
/// it changes the connection's status.
fn note_answer_async(
    facade: &ConnectionsFacade,
    tenant_id: &str,
    connection_id: &str,
    integration_id: &str,
    judged: Option<&(Value, runtara_connections::types::ConnectionStatus)>,
    status: u16,
) {
    let Some((params, held)) = judged else {
        return;
    };
    // Most answers change nothing: those cost no task and no write.
    if runtara_connections::answers::status_after(integration_id, status, held).is_none() {
        return;
    }
    let facade = facade.clone();
    let tenant_id = tenant_id.to_string();
    let connection_id = connection_id.to_string();
    let integration_id = integration_id.to_string();
    let params = params.clone();
    let held = held.clone();
    runtara_store_postgres::tenant_scope::spawn(async move {
        facade
            .note_answer(
                &connection_id,
                &tenant_id,
                &integration_id,
                &params,
                &held,
                status,
            )
            .await;
    });
}

fn record_credential_request_async(
    facade: &ConnectionsFacade,
    connection_id: &str,
    tenant_id: &str,
    event_type: RateLimitEventType,
    metadata: Option<Value>,
) {
    let facade = facade.clone();
    let connection_id = connection_id.to_string();
    let tenant_id = tenant_id.to_string();

    runtara_store_postgres::tenant_scope::spawn(async move {
        if let Err(e) = facade
            .record_credential_request(&connection_id, &tenant_id, &event_type, metadata)
            .await
        {
            tracing::warn!(
                connection_id = %connection_id,
                event_type = %event_type,
                error = ?e,
                "Failed to record rate limit event"
            );
        }
    });
}

/// SSRF protection: reject URLs targeting private/internal IP ranges.
///
/// Blocks: loopback (127.0.0.0/8), private (10/8, 172.16/12, 192.168/16),
/// link-local (169.254/16), and IPv6 equivalents (::1, fc00::/7, fe80::/10).
///
/// **Escape hatch for dev/test environments only:** the
/// `RUNTARA_PROXY_ALLOWED_HOSTS` env var accepts a comma-separated list of
/// `host` or `host:port` entries that bypass the SSRF guard. The list is read
/// once at process start and is intended for local Azurite/MinIO-style
/// emulators reachable on loopback. **Do not set this in production** — it
/// re-opens the SSRF surface for every connection routed through the proxy.
/// The headers a guest's outbound request keeps: not the host's own
/// (`x-runtara-*`), and not the ones that frame or route the request, which
/// are the client's to set. A guest-chosen `Host` would otherwise reach
/// another virtual host behind the pinned address with the connection's
/// credentials.
fn guest_headers<H: IntoIterator<Item = (String, String)>>(headers: H) -> HashMap<String, String> {
    const FRAMING: &[&str] = &[
        "host",
        "content-length",
        "transfer-encoding",
        "connection",
        "keep-alive",
        "proxy-authorization",
        "proxy-connection",
        "te",
        "trailer",
        "upgrade",
    ];
    headers
        .into_iter()
        .map(|(name, value)| (name.to_ascii_lowercase(), value))
        .filter(|(name, _)| !name.starts_with("x-runtara-") && !FRAMING.contains(&name.as_str()))
        .collect()
}

async fn reject_private_url(url: &str) -> Result<(), (u16, Value)> {
    let parsed = url::Url::parse(url).map_err(|_| (400, json!({"error": "Invalid URL"})))?;

    if is_explicitly_allowed_host(&parsed) {
        tracing::warn!(
            target: "proxy",
            "SSRF guard bypassed by RUNTARA_PROXY_ALLOWED_HOSTS — dev/test only"
        );
        return Ok(());
    }

    let private = |ip: std::net::IpAddr| {
        (
            403,
            json!({"error": format!("Requests to private/internal addresses are not allowed: {}", ip)}),
        )
    };
    let host = match parsed.host() {
        // An IP literal is connected to as is, without the resolver that
        // guards hostnames at connect time, so it is classified here.
        Some(url::Host::Ipv4(ip)) => {
            return match proxy_url::is_private_ip(&ip.into()) {
                true => Err(private(ip.into())),
                false => Ok(()),
            };
        }
        Some(url::Host::Ipv6(ip)) => {
            return match proxy_url::is_private_ip(&ip.into()) {
                true => Err(private(ip.into())),
                false => Ok(()),
            };
        }
        Some(url::Host::Domain(host)) => host,
        None => return Err((400, json!({"error": "URL must include a host"}))),
    };

    // Block localhost by name
    if host == "localhost" || host.ends_with(".localhost") {
        return Err((
            403,
            json!({"error": "Requests to localhost are not allowed"}),
        ));
    }

    // Resolve the hostname and check every address. A name that does not
    // resolve here is refused rather than let through unchecked.
    let addrs = tokio::net::lookup_host((host, parsed.port_or_known_default().unwrap_or(80)))
        .await
        .map_err(|_| (502, json!({"error": format!("Could not resolve {host}")})))?;
    for addr in addrs {
        if proxy_url::is_private_ip(&addr.ip()) {
            return Err(private(addr.ip()));
        }
    }

    Ok(())
}

// The egress allowlist + host check moved to `runtara_connections::net` so the
// OAuth token/refresh/revoke egress can share them (the egress client now uses
// them from there directly).
pub(crate) use runtara_connections::net::allowed_private_hosts;

fn is_explicitly_allowed_host(url: &url::Url) -> bool {
    let allowed = allowed_private_hosts();
    if allowed.is_empty() {
        return false;
    }
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    if host.is_empty() {
        return false;
    }
    let host_with_port = match url.port_or_known_default() {
        Some(p) => format!("{}:{}", host, p),
        None => host.clone(),
    };
    allowed
        .iter()
        .any(|entry| entry == &host || entry == &host_with_port)
}

// `is_private_ip` now lives in `proxy_url` (hardened to decode IPv4-mapped /
// IPv4-compatible IPv6) and is shared by the pre-flight check here and the
// egress client's DNS resolver.

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_connections::AwsSigningParams;

    #[test]
    fn a_write_without_content_says_its_length_is_zero() {
        let client = reqwest::Client::new();
        let build = |method: &str, body: Option<Vec<u8>>| {
            with_content(
                client.request(method.parse().unwrap(), "https://api.example.com/x"),
                method,
                body,
            )
            .build()
            .unwrap()
        };
        let length = |request: &reqwest::Request| {
            request
                .headers()
                .get(reqwest::header::CONTENT_LENGTH)
                .map(|value| value.to_str().unwrap().to_string())
        };
        for method in ["POST", "PUT", "PATCH"] {
            for body in [None, Some(Vec::new())] {
                let request = build(method, body.clone());
                assert_eq!(length(&request).as_deref(), Some("0"), "{method} {body:?}");
                assert!(request.body().is_none(), "{method} {body:?}");
            }
        }
        // A read sends no content and no length; content goes as it is.
        let read = build("GET", None);
        assert_eq!(length(&read), None);
        assert!(read.body().is_none());
        let posted = build("POST", Some(b"{}".to_vec()));
        assert_eq!(
            posted.body().and_then(|body| body.as_bytes()),
            Some(&b"{}"[..])
        );
        assert_eq!(length(&posted), None, "hyper sets it from the body");
    }

    #[test]
    fn a_guest_sets_neither_the_host_nor_the_framing() {
        let kept = guest_headers([
            ("Host".to_string(), "other-vhost.example".to_string()),
            ("Content-Length".into(), "1".into()),
            ("Transfer-Encoding".into(), "chunked".into()),
            ("Connection".into(), "upgrade".into()),
            ("X-Runtara-Connection".into(), "forged".into()),
            ("Accept".into(), "application/json".into()),
        ]);
        assert_eq!(
            kept,
            HashMap::from([("accept".to_string(), "application/json".to_string())])
        );
    }

    #[tokio::test]
    async fn private_ip_literals_are_refused_in_every_form() {
        for url in [
            "http://127.0.0.1:6379/",
            "http://10.1.2.3/",
            "http://169.254.169.254/latest/meta-data/",
            "http://[::1]:7001/",
            "http://[::ffff:127.0.0.1]:6379/",
            "http://[::ffff:169.254.169.254]/",
            "http://[fd00::1]/",
            "http://[fe80::1]/",
            "http://[::]/",
            "http://localhost:7001/",
        ] {
            let refused = reject_private_url(url).await;
            assert_eq!(refused.map_err(|(status, _)| status), Err(403), "{url}");
        }
        for url in ["http://93.184.216.34/", "http://[2606:4700:4700::1111]/"] {
            assert!(reject_private_url(url).await.is_ok(), "{url}");
        }
        // A name that does not resolve is refused, not let through unchecked.
        assert!(
            reject_private_url("http://no-such-host.invalid/")
                .await
                .is_err()
        );
    }

    #[test]
    fn credential_headers_override_guest_case_variants() {
        let mut headers = HashMap::from([
            ("authorization".into(), "guest".into()),
            ("AUTHORIZATION".into(), "guest-2".into()),
            ("accept".into(), "application/json".into()),
        ]);
        merge_authoritative_headers(
            &mut headers,
            HashMap::from([("Authorization".into(), "host-fixture".into())]),
        );
        assert_eq!(headers.len(), 2);
        assert_eq!(headers["authorization"], "host-fixture");
    }

    #[test]
    fn guest_errors_do_not_expose_provider_diagnostics_or_connection_urls() {
        let (_, body) = map_credential_resolution_error(
            &runtara_connections::ConnectionsError::Validation("synthetic-private-detail".into()),
        );
        assert!(!body.to_string().contains("synthetic-private-detail"));
        let (_, body) = map_proxy_reject(
            &ProxyReject::NonHttpsBaseUrl("http://synthetic-private-detail".into()),
            "connection",
        );
        assert!(!body.to_string().contains("synthetic-private-detail"));
        assert_eq!(
            service_error(400, body).code,
            "CONNECTION_BASE_URL_NOT_HTTPS"
        );
    }

    #[test]
    fn openai_requests_follow_the_connection_base_url() {
        let base = runtara_connections::auth::provider_auth::openai_proxy_base_url(
            &json!({"api_key": "sk-x", "base_url": "https://llm.example/v1"}),
        );
        // A relative URL and an agent component's absolute one both land on
        // the saved host, never on api.openai.com.
        for agent_url in [
            "/v1/chat/completions",
            "https://api.openai.com/v1/chat/completions",
        ] {
            let url = proxy_url::pin_url_to_base(
                agent_url,
                Some(&base),
                true,
                &proxy_url::PinOptions::strict(),
            )
            .unwrap();
            assert_eq!(url, "https://llm.example/v1/chat/completions");
        }
    }

    #[test]
    fn attachment_endpoints_pin_host_and_mailgun_domain() {
        let params = json!({"domain": "inbound.example"});
        for (integration, endpoint, expected) in [
            ("slack_bot", "files", "https://files.slack.com/files-pri"),
            (
                "mailgun",
                "storage-us-west1",
                "https://storage-us-west1.api.mailgun.net/v3/domains/inbound.example/messages",
            ),
            (
                "mailgun",
                "storage-us-east4",
                "https://storage-us-east4.api.mailgun.net/v3/domains/inbound.example/messages",
            ),
            (
                "mailgun",
                "storage-europe-west1",
                "https://storage-europe-west1.api.mailgun.net/v3/domains/inbound.example/messages",
            ),
        ] {
            let mut resolved = books_resolved();
            let mut headers = HashMap::new();
            apply_named_endpoint_override(
                Some(endpoint),
                "connection",
                integration,
                &params,
                &mut headers,
                &mut resolved,
            )
            .unwrap();
            assert_eq!(resolved.base_url.as_deref(), Some(expected));
            let url = proxy_url::pin_url_to_base(
                "/object",
                resolved.base_url.as_deref(),
                true,
                &proxy_url::PinOptions::strict(),
            )
            .unwrap();
            assert_eq!(url, format!("{expected}/object"));
            assert!(
                proxy_url::pin_url_to_base(
                    "https://evil.example/unrelated",
                    resolved.base_url.as_deref(),
                    true,
                    &proxy_url::PinOptions::strict()
                )
                .is_err()
            );
        }
        assert!(
            runtara_connections::auth::provider_auth::resolve_named_endpoint_for(
                "mailgun", "files", &params
            )
            .is_err()
        );
    }

    #[test]
    fn response_limit_is_positive_and_capped() {
        assert!(proxy_response_limit(Some(0)).is_err());
        assert_eq!(proxy_response_limit(Some(42)).unwrap(), 42);
        assert_eq!(
            proxy_response_limit(Some(usize::MAX)).unwrap(),
            MAX_PROXY_RESPONSE_BYTES
        );
    }

    #[tokio::test]
    async fn upstream_response_limit_covers_known_and_chunked_lengths() {
        use axum::{Router, body::Body, routing::get};
        let app = Router::new()
            .route("/known", get(|| async { "123456" }))
            .route(
                "/chunked",
                get(|| async {
                    Body::from_stream(futures_util::stream::iter([
                        Ok::<_, std::io::Error>("123"),
                        Ok("456"),
                    ]))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::new();
        for path in ["known", "chunked"] {
            for limit in [5, 6] {
                let response = client
                    .get(format!("http://{address}/{path}"))
                    .send()
                    .await
                    .unwrap();
                let result = read_bounded_response(response, limit).await;
                if limit == 5 {
                    let (status, body) = result.unwrap_err();
                    assert_eq!(status, 413);
                    assert_eq!(body["code"], "RESPONSE_TOO_LARGE");
                } else {
                    assert_eq!(result.unwrap(), b"123456");
                }
            }
        }
        server.abort();
    }

    #[test]
    fn ai_provider_connection_mismatch_is_rejected_before_proxying() {
        let err = ensure_ai_provider_connection_compatible(
            Some(runtara_ai::provider::PROVIDER_OPENAI),
            "conn-aws",
            "aws_credentials",
        )
        .expect_err("provider mismatch should fail");

        assert_eq!(err.0, 400);
        let body = err.1;
        assert_eq!(
            body.get("error").and_then(Value::as_str),
            Some("AI_PROVIDER_CONNECTION_MISMATCH")
        );
        assert_eq!(
            body.get("provider").and_then(Value::as_str),
            Some(runtara_ai::provider::PROVIDER_OPENAI)
        );
        assert_eq!(
            body.get("integration_id").and_then(Value::as_str),
            Some("aws_credentials")
        );
    }

    #[test]
    fn ai_provider_connection_match_is_allowed() {
        ensure_ai_provider_connection_compatible(
            Some(runtara_ai::provider::PROVIDER_BEDROCK),
            "conn-aws",
            "aws_credentials",
        )
        .expect("provider match should pass");
    }

    #[test]
    fn mtls_pin_policy_is_always_strict_and_https_only() {
        let (mode, options) = connection_pin_policy(true, false, false, false);

        assert_eq!(mode, ProxyStrictMode::Enforce);
        assert!(options.enforce_path_prefix);
        assert!(options.allow_http_base_hosts.is_empty());
    }

    fn aws_resolved(base_url: Option<&str>, region: &str, service: &str) -> ResolvedConnectionAuth {
        ResolvedConnectionAuth {
            base_url: base_url.map(str::to_string),
            aws_signing: Some(AwsSigningParams {
                region: region.into(),
                service: service.into(),
            }),
            signs_requests: false,
            sealed_parameters: None,
            rotated_sealed: None,
            token_minted: false,
        }
    }

    #[test]
    fn aws_default_endpoint_uses_uniform_regional_host() {
        use runtara_connections::auth::provider_auth::aws_default_endpoint;
        assert_eq!(
            aws_default_endpoint("sqs", "us-east-1"),
            "https://sqs.us-east-1.amazonaws.com"
        );
        assert_eq!(
            aws_default_endpoint("dynamodb", "eu-west-1"),
            "https://dynamodb.eu-west-1.amazonaws.com"
        );
    }

    #[test]
    fn aws_service_override_sets_service_and_default_endpoint() {
        // Generic aws_credentials connection: no explicit endpoint, service
        // defaulted to "bedrock" during resolution. The SQS agent's header
        // must flip both the signing service and the regional endpoint.
        let mut resolved = aws_resolved(None, "us-east-1", "bedrock");
        apply_aws_service_override(Some("sqs"), &mut resolved);

        assert_eq!(resolved.aws_signing.as_ref().unwrap().service, "sqs");
        assert_eq!(
            resolved.base_url.as_deref(),
            Some("https://sqs.us-east-1.amazonaws.com")
        );
    }

    #[test]
    fn aws_service_override_preserves_explicit_endpoint() {
        // A LocalStack / VPC / GovCloud endpoint on the connection must win over
        // the synthesized default, but the signing service is still overridden.
        let mut resolved = aws_resolved(Some("https://localhost:4566"), "eu-west-1", "bedrock");
        apply_aws_service_override(Some("sqs"), &mut resolved);

        assert_eq!(resolved.aws_signing.as_ref().unwrap().service, "sqs");
        assert_eq!(resolved.base_url.as_deref(), Some("https://localhost:4566"));
    }

    #[test]
    fn aws_service_override_noop_without_header() {
        // No agent-declared service → nothing changes (Bedrock/S3 path).
        let mut resolved = aws_resolved(None, "us-east-1", "bedrock");
        apply_aws_service_override(None, &mut resolved);

        assert_eq!(resolved.aws_signing.as_ref().unwrap().service, "bedrock");
        assert_eq!(resolved.base_url, None);
    }

    #[test]
    fn aws_service_override_noop_on_non_aws_connection() {
        // A stray header on a connection that resolved no SigV4 signing must not
        // invent an endpoint or otherwise mutate the descriptor.
        let mut resolved = ResolvedConnectionAuth {
            base_url: Some("https://api.example.com".into()),
            aws_signing: None,
            signs_requests: false,
            sealed_parameters: None,
            rotated_sealed: None,
            token_minted: false,
        };
        apply_aws_service_override(Some("sqs"), &mut resolved);

        assert!(resolved.aws_signing.is_none());
        assert_eq!(
            resolved.base_url.as_deref(),
            Some("https://api.example.com")
        );
    }

    // ── Named-endpoint override ──────────────────────────────────────────
    //
    // Exercised against a declared type (`example_books`), whose `graphql`
    // named endpoint is a second host its token may reach.

    const BOOKS_BASE: &str = "https://books.example.com/v3/company/9130000";

    fn books_resolved() -> ResolvedConnectionAuth {
        ResolvedConnectionAuth {
            base_url: Some(BOOKS_BASE.into()),
            aws_signing: None,
            signs_requests: false,
            sealed_parameters: None,
            rotated_sealed: None,
            token_minted: false,
        }
    }

    fn books_params() -> Value {
        runtara_connections::conformance::examples::register();
        json!({ "environment": "production", "realm_id": "9130000", "client_id": "abc" })
    }

    fn apply_named(
        endpoint: Option<&str>,
        params: &Value,
        headers: &mut HashMap<String, String>,
        resolved: &mut ResolvedConnectionAuth,
    ) -> Result<(), (u16, Value)> {
        runtara_connections::conformance::examples::register();
        apply_named_endpoint_override(
            endpoint,
            "conn-1",
            runtara_connections::conformance::examples::BOOKS,
            params,
            headers,
            resolved,
        )
    }

    #[test]
    fn named_endpoint_noop_without_a_selector() {
        for selector in [None, Some(""), Some("   ")] {
            let mut headers = HashMap::new();
            let mut resolved = books_resolved();
            apply_named(selector, &books_params(), &mut headers, &mut resolved).unwrap();
            assert_eq!(resolved.base_url.as_deref(), Some(BOOKS_BASE));
            assert!(headers.is_empty(), "selector={selector:?}");
        }
    }

    #[test]
    fn named_endpoint_swaps_base_url_to_the_declared_host() {
        let mut headers = HashMap::new();
        let mut resolved = books_resolved();
        apply_named(
            Some("graphql"),
            &books_params(),
            &mut headers,
            &mut resolved,
        )
        .unwrap();

        assert_eq!(
            resolved.base_url.as_deref(),
            Some("https://graph.example.com/graphql")
        );
    }

    /// The `graphql` endpoint declares no headers. A connection that never
    /// completed OAuth — hence no `realm_id` — must therefore still reach it,
    /// rather than fail closed on a guessed requirement.
    #[test]
    fn named_endpoint_resolves_without_a_realm() {
        let mut headers = HashMap::new();
        let mut resolved = books_resolved();
        apply_named(
            Some("graphql"),
            &json!({ "environment": "production", "client_id": "abc" }),
            &mut headers,
            &mut resolved,
        )
        .unwrap();

        assert_eq!(
            resolved.base_url.as_deref(),
            Some("https://graph.example.com/graphql")
        );
        assert!(headers.is_empty(), "got {headers:?}");
    }

    #[test]
    fn named_endpoint_never_overwrites_the_injected_credential() {
        let mut headers =
            HashMap::from([("Authorization".to_string(), "Bearer injected".to_string())]);
        let mut resolved = books_resolved();
        apply_named(
            Some("graphql"),
            &books_params(),
            &mut headers,
            &mut resolved,
        )
        .unwrap();

        assert_eq!(
            headers.get("Authorization").map(String::as_str),
            Some("Bearer injected")
        );
    }

    #[test]
    fn named_endpoint_unknown_name_rejects_and_leaves_base_url_intact() {
        let mut headers = HashMap::new();
        let mut resolved = books_resolved();
        let err = apply_named(
            Some("graphqll"), // typo
            &books_params(),
            &mut headers,
            &mut resolved,
        )
        .unwrap_err();

        assert_eq!(err.0, 403);
        // The critical property: NO fall-through to the default base. A typo must
        // not quietly send the token to the default API and read as a 404.
        assert_eq!(resolved.base_url.as_deref(), Some(BOOKS_BASE));
        assert!(headers.is_empty());
    }

    #[test]
    fn named_endpoint_rejects_when_the_integration_declares_none() {
        let mut headers = HashMap::new();
        let mut resolved = books_resolved();
        let err = apply_named_endpoint_override(
            Some("graphql"),
            "conn-1",
            "openai_api_key",
            &json!({}),
            &mut headers,
            &mut resolved,
        )
        .unwrap_err();

        assert_eq!(err.0, 403);
        assert_eq!(resolved.base_url.as_deref(), Some(BOOKS_BASE));
    }

    /// The end-to-end decision the fix turns on: the pin is what blocks the
    /// GraphQL host today, and the selector is what unblocks it — without
    /// relaxing the pin for anything else.
    #[test]
    fn named_endpoint_round_trips_through_the_pin() {
        let agent_url = "https://graph.example.com/graphql";

        // Without the selector: re-rooted onto the Accounting API host, then
        // rejected because /graphql escapes /v3/company/{realm}. This is exactly
        // the failure the bug report hit.
        assert!(matches!(
            proxy_url::pin_url_to_base(
                agent_url,
                Some(BOOKS_BASE),
                true,
                &proxy_url::PinOptions::strict(),
            ),
            Err(ProxyReject::PathEscape { .. })
        ));

        // With the selector: the base becomes the declared endpoint and the same
        // request pins cleanly (path equality), credentials still host-pinned.
        let mut headers = HashMap::new();
        let mut resolved = books_resolved();
        apply_named(
            Some("graphql"),
            &books_params(),
            &mut headers,
            &mut resolved,
        )
        .unwrap();

        let pinned = proxy_url::pin_url_to_base(
            agent_url,
            resolved.base_url.as_deref(),
            true,
            &proxy_url::PinOptions::strict(),
        )
        .expect("selected endpoint should pin");
        assert_eq!(pinned, "https://graph.example.com/graphql");

        // And the selector does NOT become a general escape hatch: a third host
        // is still re-rooted onto the selected endpoint, never reached.
        let elsewhere = proxy_url::pin_url_to_base(
            "https://attacker.example/graphql",
            resolved.base_url.as_deref(),
            true,
            &proxy_url::PinOptions::strict(),
        )
        .unwrap();
        assert!(!elsewhere.contains("attacker.example"), "got {elsewhere}");
    }

    #[test]
    fn sealed_send_error_maps_each_code_accurately_and_hides_detail() {
        use runtara_connections::sealed::{SealError, SealErrorCode, SendError};

        let cases = [
            (
                SealErrorCode::UpstreamConnect,
                502,
                "SEAL_UPSTREAM_CONNECT",
                "Could not connect to upstream service",
            ),
            (
                SealErrorCode::UpstreamTls,
                502,
                "SEAL_UPSTREAM_TLS",
                "TLS handshake with upstream service failed",
            ),
            (
                SealErrorCode::UpstreamTimeout,
                504,
                "SEAL_UPSTREAM_TIMEOUT",
                "Upstream service timed out",
            ),
            (
                SealErrorCode::UpstreamReset,
                502,
                "SEAL_UPSTREAM_RESET",
                "Upstream service closed the connection unexpectedly",
            ),
            (
                SealErrorCode::PolicyDenied,
                403,
                "SEAL_POLICY_DENIED",
                "Request destination is not permitted by the connection's credential policy",
            ),
            (
                SealErrorCode::DestinationRefused,
                403,
                "SEAL_DESTINATION_REFUSED",
                "Request destination is not permitted by the connection's credential policy",
            ),
            (
                SealErrorCode::OpenFailed,
                502,
                "SEAL_OPEN_FAILED",
                "Could not open the connection's sealed credentials",
            ),
            (
                SealErrorCode::KeysetUnknown,
                502,
                "SEAL_KEYSET_UNKNOWN",
                "Could not open the connection's sealed credentials",
            ),
            (
                SealErrorCode::KeysUnavailable,
                502,
                "SEAL_KEYS_UNAVAILABLE",
                "Could not open the connection's sealed credentials",
            ),
            (
                SealErrorCode::CallerDenied,
                403,
                "SEAL_CALLER_DENIED",
                "Caller is not authorized to use the connection's credentials",
            ),
            (
                SealErrorCode::LimitExceeded,
                429,
                "SEAL_LIMIT_EXCEEDED",
                "Connection request rate limit exceeded",
            ),
            (
                SealErrorCode::BodyTooLarge,
                413,
                "SEAL_BODY_TOO_LARGE",
                "Request body exceeds maximum allowed size",
            ),
            (
                SealErrorCode::ResponseTooLarge,
                502,
                "SEAL_RESPONSE_TOO_LARGE",
                "Upstream response exceeds byte limit",
            ),
            (
                SealErrorCode::ResponseUnparseable,
                502,
                "SEAL_RESPONSE_UNPARSEABLE",
                "Upstream returned an unparseable HTTP response",
            ),
            (
                SealErrorCode::BadRequest,
                400,
                "SEAL_BAD_REQUEST",
                "Outbound request was rejected before sending",
            ),
            (
                SealErrorCode::Conflict,
                400,
                "SEAL_CONFLICT",
                "Outbound request was rejected before sending",
            ),
            (
                SealErrorCode::Transport,
                502,
                "SEAL_TRANSPORT",
                "Credential proxy failed to send the request",
            ),
            (
                SealErrorCode::Internal,
                502,
                "SEAL_INTERNAL",
                "Credential proxy failed to send the request",
            ),
        ];

        for (code, expected_status, expected_code, expected_message) in cases {
            let err = SendError::Seal(SealError {
                code,
                detail: "internal-host-detail-never-for-guests".to_owned(),
            });
            let (status, body) = map_sealed_send_error(&err, "conn-42");
            assert_eq!(status, expected_status, "code={code:?}");
            assert_eq!(body["code"], expected_code, "code={code:?}");
            assert_eq!(body["error"], expected_message, "code={code:?}");
            assert_eq!(body["connection_id"], "conn-42", "code={code:?}");
            assert!(
                !body
                    .to_string()
                    .contains("internal-host-detail-never-for-guests"),
                "detail leaked for {code:?}: {body}"
            );
        }
    }
}

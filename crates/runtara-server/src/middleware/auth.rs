use axum::{
    extract::{Request, State},
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Json, Response},
};
use serde_json::json;
use tracing::Instrument;

use crate::api::handlers::api_keys::ApiKey;
use crate::auth::presented::Presented;
use crate::auth::{AuthContext, AuthMethod, AuthProviderKind, AuthState};
use crate::authz::{ApiKeyScope, Role};
use crate::tenant_quota;
use crate::valkey::auth::tenant_is_ready;

/// Authentication middleware. Defers to the configured `AuthProvider` for everything
/// except the in-process bypass and the RUNTARA-issued API-key fast path.
///
/// For every request:
/// 1. If an `AuthContext` is already in extensions, pass through (trusted in-process
///    call, e.g. from MCP tools via `Router::oneshot`).
/// 2. If `Authorization: Bearer rt_*|smo_*`, validate via the local API-key table.
///    API keys work regardless of `AUTH_PROVIDER` — they are an operator escape hatch.
/// 3. Otherwise, call `auth_state.provider.authenticate(headers)` and use its result.
///
/// The tenant-mismatch check that used to live here now sits inside `OidcProvider`;
/// `LocalProvider` and `TrustProxyProvider` set `org_id` from the configured tenant by
/// construction, so there is nothing to mismatch.
pub async fn authenticate(
    State(auth_state): State<AuthState>,
    request: Request,
    next: Next,
) -> Response {
    authenticate_with(auth_state, request, next, true, false).await
}

/// Authentication for the MCP transport, which marks the request with how it
/// is bound to a tenant ([`crate::mcp::McpTenancy`]).
///
/// A request is fixed to one tenant, and authenticated as [`authenticate`]
/// does, when its path names one (`/mcp/{tenant}`), or when bare `/mcp` can
/// mean only one: the provider has no members (`local`, `trust_proxy`) or the
/// process serves one tenant. Otherwise (bare `/mcp`, an identity provider,
/// several tenants) each workspace tool names its tenant, and the transport
/// verifies only who the caller is: what they may do in a tenant is verified
/// on every call that names it (`SmoMcpServer::call_tool`). Decided from the
/// path and the deployment, never from the caller's memberships.
pub async fn authenticate_mcp(
    State(auth_state): State<AuthState>,
    request: Request,
    next: Next,
) -> Response {
    let names_its_tenant = request.extensions().get::<AuthContext>().is_some()
        || request
            .extensions()
            .get::<crate::middleware::tenant_path::RequestedTenant>()
            .is_some();
    if mcp_names_tenant_per_call(
        names_its_tenant,
        auth_state.provider.kind(),
        crate::config::serves_several_tenants(),
    ) {
        authenticate_mcp_per_call(auth_state, request, next).await
    } else {
        authenticate_with(auth_state, request, next, true, true).await
    }
}

/// Whether an MCP request names its tenant per call: only bare `/mcp`, with
/// an identity provider, where several tenants are served.
fn mcp_names_tenant_per_call(
    request_names_its_tenant: bool,
    provider: AuthProviderKind,
    serves_several_tenants: bool,
) -> bool {
    !request_names_its_tenant && provider == AuthProviderKind::Oidc && serves_several_tenants
}

/// Bare `/mcp` where each call names its tenant: who the caller is, and
/// nothing of any tenant. The request is bound to no tenant (row level
/// security then refuses it every tenant's rows), and never to the process's
/// primary, which `OidcProvider` falls back to when no tenant is named.
async fn authenticate_mcp_per_call(
    auth_state: AuthState,
    mut request: Request,
    next: Next,
) -> Response {
    let presented = Presented::of(
        auth_state.door,
        request.headers(),
        &auth_state.provider.also_reads(),
        None,
        false,
    );
    let caller = match verify(&auth_state, &presented).await {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    // A caller with no subject is no one: nothing of theirs to name.
    if caller.user_id.trim().is_empty() {
        return attach_mcp_www_authenticate(
            auth_state.door,
            None,
            unauthorized("The token names no subject"),
        );
    }
    // What is not a tool call (initialize, tools/list, a stream) counts
    // against no tenant: it counts against the caller.
    let bucket = mcp_caller_key(&caller);
    if let Err(retry_after_ms) = tenant_quota::take(&bucket, tenant_quota::Quota::Api).await {
        return tenant_quota::refusal(&bucket, tenant_quota::Quota::Api, retry_after_ms)
            .into_response();
    }

    let span = tracing::info_span!(
        "request_auth",
        user_id = %caller.user_id,
        auth_method = caller.auth_method.as_str(),
        mcp = "per_call",
    );
    request.extensions_mut().insert(caller);
    request.extensions_mut().insert(presented.clone());
    request
        .extensions_mut()
        .insert(crate::mcp::McpTenancy::PerCall);
    crate::auth::presented::presenting(presented, next.run(request))
        .instrument(span)
        .await
}

/// The name an MCP caller that names its tenant per call is kept under (its
/// sessions, its request limit): a digest of who they are, never a tenant.
pub(crate) fn mcp_caller_key(caller: &AuthContext) -> String {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(caller.user_id.as_bytes());
    format!("mcp-caller-{}", hex::encode(digest))
}

/// Authenticate the caller without checking membership in the tenant the request
/// resolves to. Only for routes that answer about the caller across tenants
/// (`GET /api/runtime/me/tenants`) and check membership themselves.
pub async fn authenticate_identity(
    State(auth_state): State<AuthState>,
    request: Request,
    next: Next,
) -> Response {
    authenticate_with(auth_state, request, next, false, false).await
}

async fn authenticate_with(
    auth_state: AuthState,
    mut request: Request,
    next: Next,
    enforce_membership_here: bool,
    mcp: bool,
) -> Response {
    if let Some(ctx) = request.extensions().get::<AuthContext>().cloned() {
        let span = auth_span(&ctx);
        return crate::engine::approvals::asked_by(
            ctx.user_id.clone(),
            as_tenant(enforce_membership_here, &ctx.org_id, next.run(request)),
        )
        .instrument(span)
        .await;
    }

    let requested_tenant = request
        .extensions()
        .get::<crate::middleware::tenant_path::RequestedTenant>()
        .map(|requested| requested.0.clone());

    let presented = Presented::of(
        auth_state.door,
        request.headers(),
        &auth_state.provider.also_reads(),
        requested_tenant,
        enforce_membership_here,
    );
    let auth_context = match verify(&auth_state, &presented).await {
        Ok(ctx) => ctx,
        Err(response) => return response,
    };
    // A conversation token reaches its conversation's routes and no other,
    // whichever group of routes this is.
    if let Some(grant) = &auth_context.conversation
        && !grant.admits(request.method(), request.uri().path())
    {
        return forbidden(
            "CONVERSATION_TOKEN_NOT_HERE",
            "a conversation token is taken by its conversation's routes only",
        );
    }

    // Counted once the caller is known, so nobody else spends the tenant's.
    if enforce_membership_here
        && let Err(retry_after_ms) =
            tenant_quota::take(&auth_context.org_id, tenant_quota::Quota::Api).await
    {
        return tenant_quota::refusal(
            &auth_context.org_id,
            tenant_quota::Quota::Api,
            retry_after_ms,
        )
        .into_response();
    }

    let span = auth_span(&auth_context);
    let tenant = auth_context.org_id.clone();
    let asker = auth_context.user_id.clone();
    crate::middleware::http_metrics::note_tenant(request.extensions(), &tenant);
    request.extensions_mut().insert(auth_context);
    if mcp {
        request
            .extensions_mut()
            .insert(crate::mcp::McpTenancy::Fixed(tenant.clone()));
    }
    // What the caller presented goes with the request, for what it asks of
    // an engine in another process, which verifies it again itself.
    request.extensions_mut().insert(presented.clone());
    crate::auth::presented::presenting(
        presented,
        // What the caller asks to have compiled or run, the engine in this
        // process approves as theirs.
        crate::engine::approvals::asked_by(
            asker,
            as_tenant(enforce_membership_here, &tenant, next.run(request)),
        ),
    )
    .instrument(span)
    .await
}

/// Who presented `presented`, and the tenant they act for: an API key by its
/// row, anything else by the configured provider, then the tenant's status
/// and the caller's membership of it.
///
/// It counts nothing against the tenant and enters no scope. The API's
/// middleware uses it for a request, and the engine for what an API in
/// another process asks on a caller's behalf.
pub(crate) async fn verify(
    auth_state: &AuthState,
    presented: &Presented,
) -> Result<AuthContext, Response> {
    verify_inner(auth_state, presented)
        .await
        .map_err(|response| {
            attach_mcp_www_authenticate(
                presented.door,
                presented.requested_tenant.as_deref(),
                response,
            )
        })
}

/// Attach `WWW-Authenticate: Bearer resource_metadata="…"` (RFC 9728 §5.1,
/// MCP Authorization 2025-06-18) to 401 responses on the MCP door when
/// protected-resource metadata is configured.
fn attach_mcp_www_authenticate(
    door: crate::auth::presented::Door,
    requested_tenant: Option<&str>,
    mut response: Response,
) -> Response {
    if door == crate::auth::presented::Door::Mcp
        && response.status() == StatusCode::UNAUTHORIZED
        && let Some(value) =
            crate::api::handlers::oidc_discovery::www_authenticate_header(requested_tenant)
    {
        response
            .headers_mut()
            .insert(axum::http::header::WWW_AUTHENTICATE, value);
    }
    response
}

async fn verify_inner(
    auth_state: &AuthState,
    presented: &Presented,
) -> Result<AuthContext, Response> {
    let headers = presented.headers();
    let requested_tenant = presented.requested_tenant.clone();
    let enforce_membership_here = presented.as_a_member;

    // A conversation token: one conversation, for a page's end user. It is
    // not taken at MCP's door, nor where a caller is answered about across
    // tenants: it is held to its conversation's routes.
    if let Some(token) = conversation_token(&headers) {
        if presented.door == crate::auth::presented::Door::Mcp || !enforce_membership_here {
            return Err(forbidden(
                "CONVERSATION_TOKEN_NOT_HERE",
                "a conversation token is taken by its conversation's routes only",
            ));
        }
        let grant = validate_conversation_token(token, auth_state).await?;
        if !crate::config::is_served_tenant(&grant.tenant_id) {
            return Err(
                crate::auth::provider::AuthError::TenantMismatch(grant.tenant_id)
                    .into_http_response(),
            );
        }
        if let Some(requested) = requested_tenant.filter(|t| *t != grant.tenant_id) {
            return Err(
                crate::auth::provider::AuthError::TenantMismatch(requested).into_http_response()
            );
        }
        enforce_tenant_status(auth_state, &grant.tenant_id).await?;
        return Ok(conversation_token_context(grant));
    }

    // Fast path: RUNTARA-issued API key. Works in every provider mode.
    if let Some(token) = api_key_token(&headers) {
        let api_key = validate_api_key(token, auth_state).await?;
        return authenticate_api_key_row(
            auth_state,
            &api_key,
            requested_tenant.as_deref(),
            enforce_membership_here,
        )
        .await;
    }

    // Delegate everything else to the configured provider.
    let mut auth_context = auth_state
        .provider
        .authenticate(&headers, requested_tenant.as_deref())
        .await
        .map_err(|e| e.into_http_response())?;

    // A request that names its tenant is served only while that tenant is
    // ready, a caller who is not a member yet (accepting an invitation)
    // included: a tenant that is not served gains nobody.
    if enforce_membership_here || presented.requested_tenant.is_some() {
        enforce_tenant_status(auth_state, &auth_context.org_id).await?;
    }
    if enforce_membership_here {
        // Attach the caller's role from the tenant's members. Fails the
        // request closed.
        enforce_membership(auth_state, &mut auth_context).await?;
    }
    Ok(auth_context)
}

/// Runs the rest of a request for `tenant` on the runtime and server
/// databases, where row level security then confines it to that tenant's rows
/// (C11, M7.11), holding one of the tenant's request slots in this process
/// (M7.16) whichever way it authenticated. A request that answers across
/// tenants (`scoped` false) is the platform's own work, and runs as such.
async fn as_tenant(
    scoped: bool,
    tenant: &str,
    rest: impl std::future::Future<Output = Response>,
) -> Response {
    if scoped {
        // One of the tenant's slots in this process, held while the request
        // runs, so no tenant holds them all (M7.16).
        let _slot = match crate::tenant_concurrency::enter(tenant) {
            Ok(slot) => slot,
            Err(response) => return *response,
        };
        runtara_store_postgres::tenant_scope::scoped(tenant, rest).await
    } else {
        runtara_store_postgres::tenant_scope::system(rest).await
    }
}

/// Span carrying the resolved auth identity, used to wrap the rest of the
/// request future so any downstream `tracing` event inherits `user_id` and
/// `auth_method` fields. Subscribers that flatten parent-span fields onto
/// each emitted event (JSON formatter, OTLP exporter) surface these
/// alongside refusal warns, so refusal logs identify the caller
/// without per-line plumbing through every gate.
fn auth_span(ctx: &AuthContext) -> tracing::Span {
    tracing::info_span!(
        "request_auth",
        tenant_id = %ctx.org_id,
        user_id = %ctx.user_id,
        auth_method = ctx.auth_method.as_str(),
        role = ctx.role.map(|r| r.as_str()),
        jti = ctx.jti.as_deref(),
    )
}

/// Extract a Bearer token from the `Authorization` header if and only if it looks like
/// a RUNTARA-issued API key. Returns `None` for JWTs, missing headers, or empty tokens
/// so the provider path handles them.
fn api_key_token(headers: &axum::http::HeaderMap) -> Option<&str> {
    let value = headers.get("Authorization")?.to_str().ok()?;
    let token = value.strip_prefix("Bearer ").unwrap_or(value);
    if token.is_empty() {
        return None;
    }
    if token.starts_with("rt_") || token.starts_with("smo_") {
        Some(token)
    } else {
        None
    }
}

/// The bearer credential, if it is a conversation token.
fn conversation_token(headers: &axum::http::HeaderMap) -> Option<&str> {
    let value = headers.get("Authorization")?.to_str().ok()?;
    let token = value.strip_prefix("Bearer ").unwrap_or(value);
    token
        .starts_with(crate::api::services::conversation_tokens::PREFIX)
        .then_some(token)
}

/// What a conversation token grants, by its row, which only the engine may
/// look for across tenants: an API that is a process of its own asks it.
async fn validate_conversation_token(
    token: &str,
    auth_state: &AuthState,
) -> Result<crate::api::services::conversation_tokens::TokenGrant, Response> {
    let token_hash = crate::api::services::conversation_tokens::hash_of(token);
    let found = match KEYS_ELSEWHERE.get() {
        Some(engine) => engine.conversation_token_by_hash(&token_hash).await,
        None => {
            runtara_store_postgres::tenant_scope::locating(
                crate::api::services::conversation_tokens::by_hash(&auth_state.pool, &token_hash),
            )
            .await
        }
    };
    found.map_err(|error| {
        tracing::debug!(%error, "A conversation token was not taken");
        unauthorized("Invalid or expired conversation token")
    })
}

/// The caller a conversation token is: the member who made it, held to
/// running and reading, in its one conversation.
fn conversation_token_context(
    grant: crate::api::services::conversation_tokens::TokenGrant,
) -> AuthContext {
    use crate::authz::{Permission, PermissionSet};
    let mut ctx = AuthContext::new(
        grant.tenant_id,
        grant.issued_by,
        AuthMethod::ConversationToken,
    );
    ctx.role = Some(crate::authz::Role::Member);
    ctx.api_key_scope = ApiKeyScope::Restricted(PermissionSet::from_permissions([
        Permission::WorkflowExecute,
        Permission::InvocationHistoryRead,
    ]));
    ctx.jti = Some(format!("conversation-token:{}", grant.token_id));
    ctx.conversation = Some(crate::auth::ConversationGrant {
        workflow_id: grant.workflow_id,
        key: grant.key,
        sender: grant.sender,
    });
    ctx
}

fn forbidden(code: &str, message: &str) -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({"error": "Forbidden", "code": code, "message": message})),
    )
        .into_response()
}

/// Validate an API key token via the local database, returning the key row.
async fn validate_api_key(token: &str, auth_state: &AuthState) -> Result<ApiKey, Response> {
    use sha2::Digest;
    // A plain SHA-256 is right here: the token is a server-generated key with
    // 192 random bits (`api_keys::create_api_key`), not a chosen password, so a
    // slow KDF adds nothing and would break the indexed hash lookup.
    let key_hash = hex::encode(sha2::Sha256::digest(token.as_bytes()));

    // The key is all the caller presented: its row says whose it is. Within
    // a tenant named in the path only that tenant's keys are found. Looking
    // across tenants is the engine's to do: an API that is a process of its
    // own asks it.
    let found = match KEYS_ELSEWHERE.get() {
        Some(engine) => engine.api_key_by_hash(&key_hash).await,
        None => {
            runtara_store_postgres::tenant_scope::locating(
                crate::api::handlers::api_keys::validate_api_key_by_hash(
                    &auth_state.pool,
                    &key_hash,
                ),
            )
            .await
        }
    };
    found.map_err(|e| {
        tracing::warn!(error = %e, "API key validation failed");
        unauthorized("Invalid or expired API key")
    })
}

/// The engine in another process, for a process whose database role may not
/// look across tenants: the API role.
static KEYS_ELSEWHERE: std::sync::OnceLock<std::sync::Arc<dyn crate::engine::Engine>> =
    std::sync::OnceLock::new();

/// Have this process ask `engine` whose an API key is, instead of looking for
/// it across tenants itself.
pub fn ask_engine_elsewhere(engine: std::sync::Arc<dyn crate::engine::Engine>) {
    let _ = KEYS_ELSEWHERE.set(engine);
}

async fn authenticate_api_key_row(
    auth_state: &AuthState,
    api_key: &ApiKey,
    requested_tenant: Option<&str>,
    enforce_membership_here: bool,
) -> Result<AuthContext, Response> {
    authenticate_api_key_row_with(
        auth_state,
        api_key,
        requested_tenant,
        enforce_membership_here,
        crate::config::is_served_tenant,
    )
    .await
}

async fn authenticate_api_key_row_with(
    auth_state: &AuthState,
    api_key: &ApiKey,
    requested_tenant: Option<&str>,
    enforce_membership_here: bool,
    is_served: impl Fn(&str) -> bool,
) -> Result<AuthContext, Response> {
    // A key is its tenant's: one issued for a tenant this process does not
    // serve authenticates nobody here.
    if !is_served(&api_key.org_id) {
        return Err(
            crate::auth::provider::AuthError::TenantMismatch(api_key.org_id.clone())
                .into_http_response(),
        );
    }
    // …and acts only there, whatever tenant the path names.
    if let Some(requested) = requested_tenant.filter(|t| *t != api_key.org_id) {
        return Err(
            crate::auth::provider::AuthError::TenantMismatch(requested.to_owned())
                .into_http_response(),
        );
    }
    let mut auth_context = api_key_context(api_key);
    if enforce_membership_here {
        enforce_tenant_status(auth_state, &auth_context.org_id).await?;
        // The key inherits the issuing user's current role from the tenant's
        // member records.
        enforce_api_key_membership(auth_state, api_key, &mut auth_context).await?;
    }
    Ok(auth_context)
}

/// Build the `AuthContext` for an API-key request. The key acts as its issuing user — role
/// and resource ownership inherit from them — so `user_id` is the issuing user's `sub`.
///
/// The key's `scope` rides along as the ceiling on that inherited role. Unlike the role, it
/// comes off the key row rather than the tenant Valkey, so it applies in every auth mode and
/// on every request — including the in-process calls MCP tools make under a clone of this
/// context.
fn api_key_context(key: &ApiKey) -> AuthContext {
    let mut ctx = AuthContext::new(
        key.org_id.clone(),
        key.issuing_user_id.clone(),
        AuthMethod::ApiKey,
    );
    ctx.jti = key.jti.clone();
    ctx.api_key_scope = ApiKeyScope::from_column(key.scope.as_deref());
    ctx
}

/// Attach an API key's role: its issuing user's current role in the key's
/// tenant, so a key follows its owner when they are demoted or removed.
///
/// Without an identity provider (`local`, `trust_proxy`) there are no members
/// to inherit from: a key acts as the tenant operator, as its caller does.
async fn enforce_api_key_membership(
    auth_state: &AuthState,
    api_key: &ApiKey,
    ctx: &mut AuthContext,
) -> Result<(), Response> {
    if auth_state.provider.kind() != AuthProviderKind::Oidc {
        ctx.role = Some(Role::Owner);
        return Ok(());
    }
    let membership = member_record(auth_state, ctx, &api_key.issuing_user_id).await?;
    take_membership(ctx, membership);
    Ok(())
}

/// The caller's role from their member record, and the name and email they
/// accepted their invitation with: a token rarely carries those, and the record
/// holds the ones the identity provider verified. What the record lacks, the
/// token's claims still say.
fn take_membership(ctx: &mut AuthContext, membership: crate::members::Membership) {
    ctx.role = Some(membership.role);
    if membership.name.is_some() {
        ctx.name = membership.name;
    }
    if membership.email.is_some() {
        ctx.email = membership.email;
    }
}

/// `user_id`'s member record in the caller's tenant, or the response refusing them.
async fn member_record(
    auth_state: &AuthState,
    ctx: &AuthContext,
    user_id: &str,
) -> Result<crate::members::Membership, Response> {
    let started = std::time::Instant::now();
    let found = crate::members::member_of(&auth_state.pool, &ctx.org_id, user_id).await;
    crate::observability::record_membership_lookup(
        started.elapsed().as_secs_f64(),
        ctx.auth_method.as_str(),
        if matches!(found, Ok(Some(_))) {
            "allow"
        } else {
            "deny"
        },
    );
    let denial = match found {
        Ok(Some(membership)) => return Ok(membership),
        Ok(None) => MembershipDenial::NotAMember,
        Err(error) => MembershipDenial::Unavailable(error.to_string()),
    };
    denial.log(ctx);
    Err(denial.into_response())
}

fn unauthorized(message: &str) -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({
            "error": "Unauthorized",
            "message": message
        })),
    )
        .into_response()
}

/// Why a caller is not let into a tenant.
#[derive(Debug)]
enum MembershipDenial {
    /// The token names no subject: there is nobody to look up.
    MissingSubject,
    /// The caller is not a member of the tenant, or no longer one.
    NotAMember,
    /// The members could not be read: fail closed.
    Unavailable(String),
}

impl MembershipDenial {
    fn code(&self) -> &'static str {
        match self {
            MembershipDenial::MissingSubject => "MISSING_SUBJECT",
            MembershipDenial::NotAMember => "NOT_A_MEMBER",
            MembershipDenial::Unavailable(_) => "AUTH_MEMBERSHIP_UNAVAILABLE",
        }
    }

    fn into_response(self) -> Response {
        let (status, message) = match self {
            MembershipDenial::MissingSubject => {
                (StatusCode::UNAUTHORIZED, "Token has no subject claim")
            }
            MembershipDenial::NotAMember => (StatusCode::FORBIDDEN, "Not a member of this tenant"),
            MembershipDenial::Unavailable(_) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "Membership store unavailable",
            ),
        };
        (
            status,
            Json(json!({ "error": self.code(), "message": message })),
        )
            .into_response()
    }

    fn log(&self, ctx: &AuthContext) {
        let auth_method = ctx.auth_method.as_str();
        match self {
            MembershipDenial::Unavailable(detail) => tracing::error!(
                tenant_id = %ctx.org_id,
                user_id = %ctx.user_id,
                auth_method,
                code = self.code(),
                detail = %detail,
                "membership lookup failed"
            ),
            _ => tracing::warn!(
                tenant_id = %ctx.org_id,
                user_id = %ctx.user_id,
                auth_method,
                code = self.code(),
                "membership check denied"
            ),
        }
        crate::observability::record_membership_denial(self.code(), auth_method, true);
    }
}

/// With `RUNTARA_AUTH_TENANT_STATUS=required`, serves `tenant` only while
/// its status record says it is `ready`; an unreadable record fails closed.
async fn enforce_tenant_status(auth_state: &AuthState, tenant: &str) -> Result<(), Response> {
    if !crate::config::tenant_status_required() {
        return Ok(());
    }
    let refuse = |status: StatusCode, code: &str, message: &str| {
        (status, Json(json!({ "error": code, "message": message }))).into_response()
    };
    let Some(manager) = auth_state.valkey.as_ref() else {
        tracing::error!(tenant_id = %tenant, "tenant status required but Valkey is not configured");
        return Err(refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "TENANT_STATUS_UNAVAILABLE",
            "the tenant's status cannot be read",
        ));
    };
    match tenant_is_ready(manager, tenant).await {
        Ok(true) => Ok(()),
        Ok(false) => {
            tracing::warn!(tenant_id = %tenant, code = "TENANT_NOT_READY", "tenant is not ready");
            Err(refuse(
                StatusCode::FORBIDDEN,
                "TENANT_NOT_READY",
                "this tenant is not ready to be served",
            ))
        }
        Err(error) => {
            tracing::error!(tenant_id = %tenant, detail = %error, "tenant status lookup failed");
            Err(refuse(
                StatusCode::SERVICE_UNAVAILABLE,
                "TENANT_STATUS_UNAVAILABLE",
                "the tenant's status cannot be read",
            ))
        }
    }
}

/// Attach the caller's role in their tenant. A caller signed in through the
/// identity provider must be a member; the other modes set the role
/// themselves.
async fn enforce_membership(auth_state: &AuthState, ctx: &mut AuthContext) -> Result<(), Response> {
    if ctx.auth_method != AuthMethod::Jwt {
        return Ok(());
    }
    if ctx.user_id.is_empty() {
        let denial = MembershipDenial::MissingSubject;
        denial.log(ctx);
        return Err(denial.into_response());
    }
    let user_id = ctx.user_id.clone();
    let membership = member_record(auth_state, ctx, &user_id).await?;
    take_membership(ctx, membership);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::auth::providers::LocalProvider;
    use crate::auth::{AuthError, AuthProvider};

    /// An `AuthProviderKind::Oidc` stub: membership enforcement keys the self-hosted
    /// bypass off the provider kind, so tests exercising the Valkey contract need an
    /// OIDC-kind provider. `authenticate` is never reached in these tests.
    struct OidcKindStub;

    #[async_trait::async_trait]
    impl AuthProvider for OidcKindStub {
        async fn authenticate(
            &self,
            _headers: &axum::http::HeaderMap,
            _requested_tenant: Option<&str>,
        ) -> Result<AuthContext, AuthError> {
            Err(AuthError::InvalidToken)
        }

        fn kind(&self) -> AuthProviderKind {
            AuthProviderKind::Oidc
        }
    }

    fn state_with_provider(
        provider: Arc<dyn AuthProvider>,
        valkey: Option<redis::aio::ConnectionManager>,
    ) -> AuthState {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(200))
            .connect_lazy("postgres://127.0.0.1:1/runtara_test_unused")
            .expect("lazy pool never connects in these tests");
        AuthState {
            door: crate::auth::presented::Door::Api,
            provider,
            pool,
            valkey,
        }
    }

    fn state(valkey: Option<redis::aio::ConnectionManager>) -> AuthState {
        state_with_provider(Arc::new(OidcKindStub), valkey)
    }

    fn jwt_ctx(user_id: &str, jti: Option<&str>) -> AuthContext {
        let mut ctx = AuthContext::new("org".to_string(), user_id.to_string(), AuthMethod::Jwt);
        ctx.jti = jti.map(|s| s.to_string());
        ctx
    }

    fn api_key_row(issuing_user_id: &str, jti: Option<&str>) -> ApiKey {
        ApiKey {
            id: uuid::Uuid::new_v4(),
            org_id: "org".to_string(),
            name: "k".to_string(),
            key_prefix: "rt_000000000".to_string(),
            key_hash: "hash".to_string(),
            created_by: Some(issuing_user_id.to_string()),
            issuing_user_id: issuing_user_id.to_string(),
            jti: jti.map(|s| s.to_string()),
            scope: None,
            created_at: chrono::Utc::now(),
            expires_at: None,
            last_used_at: None,
            is_revoked: false,
        }
    }

    fn api_key_row_scoped(issuing_user_id: &str, scope: Option<&str>) -> ApiKey {
        ApiKey {
            scope: scope.map(|s| s.to_string()),
            ..api_key_row(issuing_user_id, Some("jti-scoped"))
        }
    }

    #[test]
    fn denial_mapping_matches_contract() {
        let cases: &[(MembershipDenial, StatusCode, &str)] = &[
            (
                MembershipDenial::MissingSubject,
                StatusCode::UNAUTHORIZED,
                "MISSING_SUBJECT",
            ),
            (
                MembershipDenial::NotAMember,
                StatusCode::FORBIDDEN,
                "NOT_A_MEMBER",
            ),
            (
                MembershipDenial::Unavailable("x".into()),
                StatusCode::SERVICE_UNAVAILABLE,
                "AUTH_MEMBERSHIP_UNAVAILABLE",
            ),
        ];
        for (denial, status, code) in cases {
            assert_eq!(denial.code(), *code);
            let denial = match denial {
                MembershipDenial::MissingSubject => MembershipDenial::MissingSubject,
                MembershipDenial::NotAMember => MembershipDenial::NotAMember,
                MembershipDenial::Unavailable(d) => MembershipDenial::Unavailable(d.clone()),
            };
            assert_eq!(
                denial.into_response().status(),
                *status,
                "status for {code}"
            );
        }
    }

    #[tokio::test]
    async fn non_jwt_requests_are_skipped() {
        let mut ctx = AuthContext::new("org".into(), "local".into(), AuthMethod::Unauthenticated);
        let st = state(None);
        assert!(enforce_membership(&st, &mut ctx).await.is_ok());
    }

    #[tokio::test]
    async fn a_member_store_that_cannot_be_read_fails_closed_503() {
        let mut ctx = jwt_ctx("auth0|u", None);
        let st = state(None);
        let resp = enforce_membership(&st, &mut ctx).await.unwrap_err();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn a_token_without_a_subject_is_401() {
        let mut ctx = jwt_ctx("", None);
        let st = state(None);
        let resp = enforce_membership(&st, &mut ctx).await.unwrap_err();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn the_member_record_names_the_caller_where_it_can() {
        let mut ctx = jwt_ctx("mock|25292b", None);
        ctx.email = Some("token@acme.test".into());
        take_membership(
            &mut ctx,
            crate::members::Membership {
                role: Role::Viewer,
                email: None,
                name: Some("Lena Fischer".into()),
            },
        );
        assert_eq!(ctx.role, Some(Role::Viewer));
        assert_eq!(ctx.name.as_deref(), Some("Lena Fischer"));
        // What the record lacks, the token still says.
        assert_eq!(ctx.email.as_deref(), Some("token@acme.test"));
    }

    // --- API-key enforcement (no I/O) ---

    #[tokio::test]
    async fn api_key_context_inherits_issuing_user() {
        let key = api_key_row("auth0|owner", Some("jti-9"));
        let ctx = api_key_context(&key);
        assert_eq!(ctx.user_id, "auth0|owner");
        assert_eq!(ctx.jti.as_deref(), Some("jti-9"));
        assert_eq!(ctx.auth_method, AuthMethod::ApiKey);
        // A key with no stored scope exercises its issuing user's role in full — the behavior
        // every key had before scopes existed.
        assert_eq!(ctx.api_key_scope, ApiKeyScope::Full);
    }

    #[tokio::test]
    async fn api_key_context_carries_the_stored_scope() {
        let ctx = api_key_context(&api_key_row_scoped("auth0|owner", Some("read_only")));
        assert_eq!(ctx.api_key_scope, ApiKeyScope::ReadOnly);
        // The scope is independent of the role: it rides on the context even before the
        // membership lookup runs, and the role gate still applies on top of it.
        assert_eq!(ctx.role, None);
    }

    #[tokio::test]
    async fn api_key_context_fails_closed_on_an_unknown_scope() {
        // A row written by a newer server, read after a rollback: deny rather than widen.
        let ctx = api_key_context(&api_key_row_scoped("auth0|owner", Some("execute")));
        assert_eq!(ctx.api_key_scope, ApiKeyScope::Unrecognized);
    }

    #[tokio::test]
    async fn self_hosted_owner_role_does_not_clear_the_scope() {
        // `local`/`trust_proxy` hand every key `Role::Owner`, so the scope is the only thing
        // narrowing it there — the membership shortcut must leave it intact.
        let key = api_key_row_scoped("operator", Some("read_only"));
        let mut ctx = api_key_context(&key);
        let local = Arc::new(LocalProvider::new("tenant".to_string())) as Arc<dyn AuthProvider>;
        let st = state_with_provider(local, None);
        enforce_api_key_membership(&st, &key, &mut ctx)
            .await
            .expect("self-hosted keys authenticate");
        assert_eq!(ctx.role, Some(Role::Owner));
        assert_eq!(ctx.api_key_scope, ApiKeyScope::ReadOnly);
    }

    #[tokio::test]
    async fn api_key_member_store_that_cannot_be_read_fails_closed_503() {
        let key = api_key_row("auth0|u", Some("jti-1"));
        let mut ctx = api_key_context(&key);
        let st = state(None);
        let resp = enforce_api_key_membership(&st, &key, &mut ctx)
            .await
            .unwrap_err();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn api_key_self_hosted_mode_acts_as_owner_even_under_required() {
        // `local`/`trust_proxy` deployments have no control plane writing the Valkey
        // membership contract; keys must keep working under `required` (no Valkey
        // configured here — the lookup must not even be attempted) and act as Owner.
        let key = api_key_row("operator", Some("jti-1"));
        let mut ctx = api_key_context(&key);
        let local = Arc::new(LocalProvider::new("tenant".to_string())) as Arc<dyn AuthProvider>;
        let st = state_with_provider(local, None);
        assert!(
            enforce_api_key_membership(&st, &key, &mut ctx)
                .await
                .is_ok()
        );
        assert_eq!(ctx.role, Some(Role::Owner));
    }

    // --- MCP WWW-Authenticate header (RFC 9728 §5.1) ---

    fn state_for_door(
        door: crate::auth::presented::Door,
        provider: Arc<dyn AuthProvider>,
    ) -> AuthState {
        let mut st = state_with_provider(provider, None);
        st.door = door;
        st
    }

    struct RejectingProvider(AuthError);

    #[async_trait::async_trait]
    impl AuthProvider for RejectingProvider {
        async fn authenticate(
            &self,
            _headers: &axum::http::HeaderMap,
            _requested_tenant: Option<&str>,
        ) -> Result<AuthContext, AuthError> {
            Err(match &self.0 {
                AuthError::MissingToken => AuthError::MissingToken,
                AuthError::EmptyToken => AuthError::EmptyToken,
                AuthError::InvalidToken => AuthError::InvalidToken,
                AuthError::TenantMismatch(t) => AuthError::TenantMismatch(t.clone()),
            })
        }

        fn kind(&self) -> AuthProviderKind {
            AuthProviderKind::Oidc
        }
    }

    #[tokio::test]
    async fn mcp_401_carries_www_authenticate_when_configured() {
        use axum::{Router, body::Body, middleware::from_fn_with_state, routing::post};
        use tower::ServiceExt;

        let _lock = crate::test_env::ENV_MUTEX.lock().await;
        let mut guard = crate::test_env::EnvGuard::new();
        guard.set("MCP_RESOURCE_BASE_URL", "https://mcp.example.com");
        guard.set("OAUTH2_ISSUER", "https://idp.example.com/");

        let mcp_state = state_for_door(
            crate::auth::presented::Door::Mcp,
            Arc::new(RejectingProvider(AuthError::MissingToken)),
        );
        let api_state = state_for_door(
            crate::auth::presented::Door::Api,
            Arc::new(RejectingProvider(AuthError::MissingToken)),
        );

        let mcp_router = Router::new()
            .route("/", post(|| async { "ok" }))
            .layer(from_fn_with_state(mcp_state, authenticate));
        let api_router = Router::new()
            .route("/api/runtime/workflows", post(|| async { "ok" }))
            .route_layer(from_fn_with_state(api_state, authenticate));
        let app = Router::new().merge(api_router).nest("/mcp", mcp_router);
        let app = tower::Layer::layer(
            &tower::util::MapRequestLayer::new(|req: axum::http::Request<Body>| {
                crate::middleware::tenant_path::strip_tenant_segment_with(req, |t| t == "acme")
            }),
            app,
        );

        // /mcp/{tenant} without credentials → 401 with WWW-Authenticate.
        let mcp_resp = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/mcp/acme")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(mcp_resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            mcp_resp
                .headers()
                .get(axum::http::header::WWW_AUTHENTICATE)
                .and_then(|v| v.to_str().ok()),
            Some(
                r#"Bearer resource_metadata="https://mcp.example.com/.well-known/oauth-protected-resource/mcp/acme""#
            )
        );

        // /api/runtime/{tenant}/workflows without credentials → 401 WITHOUT WWW-Authenticate.
        let api_resp = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/api/runtime/acme/workflows")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(api_resp.status(), StatusCode::UNAUTHORIZED);
        assert!(
            api_resp
                .headers()
                .get(axum::http::header::WWW_AUTHENTICATE)
                .is_none(),
            "API routes must not carry MCP WWW-Authenticate"
        );

        // Unconfigured (MCP_RESOURCE_BASE_URL unset) → 401 WITHOUT WWW-Authenticate.
        guard.remove("MCP_RESOURCE_BASE_URL");
        let unconfigured_resp = app
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/mcp/acme")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unconfigured_resp.status(), StatusCode::UNAUTHORIZED);
        assert!(
            unconfigured_resp
                .headers()
                .get(axum::http::header::WWW_AUTHENTICATE)
                .is_none()
        );
    }

    /// What `McpTenancy` an MCP request was marked with, as the handler saw it.
    async fn tenancy_seen(app: axum::Router, uri: &str) -> (StatusCode, String) {
        use tower::ServiceExt;
        let resp = app
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri(uri)
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    fn mcp_app(state: AuthState) -> axum::Router {
        use axum::{Router, middleware::from_fn_with_state, routing::post};
        Router::new().nest(
            "/mcp",
            Router::new()
                .route(
                    "/",
                    post(
                        |tenancy: Option<axum::Extension<crate::mcp::McpTenancy>>| async move {
                            format!("{:?}", tenancy.map(|t| t.0))
                        },
                    ),
                )
                .layer(from_fn_with_state(state, authenticate_mcp)),
        )
    }

    #[tokio::test]
    async fn mcp_without_members_is_fixed_to_the_configured_tenant() {
        let local = Arc::new(LocalProvider::new("acme".to_string())) as Arc<dyn AuthProvider>;
        let st = state_for_door(crate::auth::presented::Door::Mcp, local);
        let (status, seen) = tenancy_seen(mcp_app(st), "/mcp").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(seen, r#"Some(Fixed("acme"))"#);
    }

    #[test]
    fn only_bare_mcp_with_members_among_several_tenants_names_its_tenant_per_call() {
        use AuthProviderKind::*;
        assert!(mcp_names_tenant_per_call(false, Oidc, true));
        // `/mcp/{tenant}`, one served tenant, or no members: fixed.
        assert!(!mcp_names_tenant_per_call(true, Oidc, true));
        assert!(!mcp_names_tenant_per_call(false, Oidc, false));
        assert!(!mcp_names_tenant_per_call(false, Local, true));
        assert!(!mcp_names_tenant_per_call(false, TrustProxy, true));
    }

    /// An identity provider that knows one caller, as `OidcProvider` would
    /// answer for a bare request: the process's primary, which the caller need
    /// not belong to.
    struct SignedIn(&'static str);

    #[async_trait::async_trait]
    impl AuthProvider for SignedIn {
        async fn authenticate(
            &self,
            headers: &axum::http::HeaderMap,
            requested_tenant: Option<&str>,
        ) -> Result<AuthContext, AuthError> {
            if !headers.contains_key("authorization") {
                return Err(AuthError::MissingToken);
            }
            Ok(AuthContext::new(
                requested_tenant.unwrap_or("primary").to_owned(),
                self.0.to_owned(),
                AuthMethod::Jwt,
            ))
        }

        fn kind(&self) -> AuthProviderKind {
            AuthProviderKind::Oidc
        }
    }

    fn per_call_app(state: AuthState) -> axum::Router {
        use axum::{Router, middleware::from_fn_with_state, routing::post};
        Router::new().route(
            "/mcp",
            post(
                |tenancy: Option<axum::Extension<crate::mcp::McpTenancy>>,
                 caller: Option<axum::Extension<AuthContext>>| async move {
                    format!("{:?} {:?}", tenancy.map(|t| t.0), caller.map(|c| c.0.role))
                },
            )
            .layer(from_fn_with_state(
                state,
                |State(state): State<AuthState>, request: Request, next: Next| {
                    authenticate_mcp_per_call(state, request, next)
                },
            )),
        )
    }

    async fn post_mcp(app: axum::Router, bearer: Option<&str>) -> Response {
        use tower::ServiceExt;
        let mut request = axum::http::Request::builder().method("POST").uri("/mcp");
        if let Some(bearer) = bearer {
            request = request.header("authorization", format!("Bearer {bearer}"));
        }
        app.oneshot(request.body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn per_call_mcp_verifies_only_who_the_caller_is() {
        let st = state_for_door(
            crate::auth::presented::Door::Mcp,
            Arc::new(SignedIn("auth0|not-in-primary")),
        );
        // No membership is checked here, of the primary or any tenant: a
        // caller who belongs to none still connects, and holds no role.
        let resp = post_mcp(per_call_app(st), Some("a-token")).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        assert_eq!(String::from_utf8_lossy(&body), "Some(PerCall) Some(None)");
    }

    #[tokio::test]
    async fn per_call_mcp_without_credentials_points_at_the_bare_resource() {
        let _lock = crate::test_env::ENV_MUTEX.lock().await;
        let mut guard = crate::test_env::EnvGuard::new();
        guard.remove("MCP_RESOURCE_URI");
        guard.set("MCP_RESOURCE_BASE_URL", "https://mcp.example.com");
        guard.set("OAUTH2_ISSUER", "https://idp.example.com/");

        let st = state_for_door(
            crate::auth::presented::Door::Mcp,
            Arc::new(SignedIn("auth0|u")),
        );
        let resp = post_mcp(per_call_app(st), None).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            resp.headers()
                .get(axum::http::header::WWW_AUTHENTICATE)
                .and_then(|v| v.to_str().ok()),
            Some(
                r#"Bearer resource_metadata="https://mcp.example.com/.well-known/oauth-protected-resource/mcp""#
            )
        );
    }

    #[tokio::test]
    async fn per_call_mcp_refuses_a_token_that_names_no_subject() {
        let st = state_for_door(crate::auth::presented::Door::Mcp, Arc::new(SignedIn("  ")));
        let resp = post_mcp(per_call_app(st), Some("a-token")).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn an_mcp_caller_is_kept_under_a_digest_of_who_they_are() {
        let alice = AuthContext::new("primary".into(), "auth0|alice".into(), AuthMethod::Jwt);
        let key = mcp_caller_key(&alice);
        assert!(key.starts_with("mcp-caller-"));
        assert!(!key.contains(':') && !key.contains("alice"));
        let elsewhere = AuthContext::new("acme".into(), "auth0|alice".into(), AuthMethod::ApiKey);
        assert_eq!(mcp_caller_key(&elsewhere), key);
    }

    #[tokio::test]
    async fn mcp_403_omits_www_authenticate() {
        let _lock = crate::test_env::ENV_MUTEX.lock().await;
        let mut guard = crate::test_env::EnvGuard::new();
        guard.set("MCP_RESOURCE_BASE_URL", "https://mcp.example.com");
        guard.set("OAUTH2_ISSUER", "https://idp.example.com/");

        let st = state_for_door(
            crate::auth::presented::Door::Mcp,
            Arc::new(RejectingProvider(AuthError::TenantMismatch("other".into()))),
        );
        let presented = Presented::of(
            crate::auth::presented::Door::Mcp,
            &axum::http::HeaderMap::new(),
            &[],
            Some("acme".into()),
            true,
        );
        let resp = verify(&st, &presented).await.unwrap_err();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert!(
            resp.headers()
                .get(axum::http::header::WWW_AUTHENTICATE)
                .is_none()
        );
    }

    #[tokio::test]
    async fn api_key_on_mcp_tenant_path_still_authenticates_and_checks_tenant() {
        let mut key = api_key_row("operator", Some("jti-mcp"));
        key.org_id = "acme".to_string();
        let local = Arc::new(LocalProvider::new("acme".to_string())) as Arc<dyn AuthProvider>;
        let st = state_for_door(crate::auth::presented::Door::Mcp, local);

        // Matching tenant in /mcp/acme → authenticates as ApiKey.
        let ctx = authenticate_api_key_row_with(&st, &key, Some("acme"), true, |t| {
            t == "acme" || t == "beta"
        })
        .await
        .expect("API key for /mcp/acme must authenticate");
        assert_eq!(ctx.org_id, "acme");
        assert_eq!(ctx.auth_method, AuthMethod::ApiKey);
        assert_eq!(ctx.role, Some(Role::Owner));

        // Same key presented on /mcp/beta → 403 TenantMismatch.
        let err = authenticate_api_key_row_with(&st, &key, Some("beta"), true, |t| {
            t == "acme" || t == "beta"
        })
        .await
        .unwrap_err();
        assert_eq!(err.status(), StatusCode::FORBIDDEN);

        // Key for an unserved tenant → 403 TenantMismatch.
        let err = authenticate_api_key_row_with(&st, &key, Some("acme"), true, |t| t == "beta")
            .await
            .unwrap_err();
        assert_eq!(err.status(), StatusCode::FORBIDDEN);
    }
}

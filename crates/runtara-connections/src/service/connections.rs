//! Connection Service
//!
//! Business logic for connection management
//! Handles validation and error mapping

use crate::integration_compatibility::IntegrationCompatibility;
use crate::repository::connections::ConnectionRepository;
use crate::types::*;
use crate::util::rate_limit_defaults::get_default_rate_limit_config;
use std::collections::BTreeSet;
use std::sync::Arc;
use uuid::Uuid;

/// Validate a rate-limit config before it is persisted.
///
/// The token-bucket limiter treats `requests_per_second == 0` as "no limit"
/// (a silent bypass), so a config with 0 looks enabled in the UI but enforces
/// nothing — harder to diagnose than having no config at all. Reject the
/// degenerate values here (the authoritative gate, since the HTTP API and MCP
/// bypass the frontend) so the only ways to be unlimited are an explicit "no
/// config" or an opt-out integration type.
fn validate_rate_limit_config(cfg: &RateLimitConfigDto) -> Result<(), ServiceError> {
    if cfg.requests_per_second < 1 {
        return Err(ServiceError::ValidationError(
            "rate_limit_config.requests_per_second must be at least 1 (0 would silently \
             disable enforcement — clear the rate limit instead to leave the connection \
             unlimited)"
                .to_string(),
        ));
    }
    if cfg.burst_size < 1 {
        return Err(ServiceError::ValidationError(
            "rate_limit_config.burst_size must be at least 1".to_string(),
        ));
    }
    if cfg.burst_size < cfg.requests_per_second {
        return Err(ServiceError::ValidationError(format!(
            "rate_limit_config.burst_size ({}) must be >= requests_per_second ({})",
            cfg.burst_size, cfg.requests_per_second
        )));
    }
    const MAX_RETRIES: u32 = 100;
    if cfg.max_retries > MAX_RETRIES {
        return Err(ServiceError::ValidationError(format!(
            "rate_limit_config.max_retries ({}) must be <= {MAX_RETRIES}",
            cfg.max_retries
        )));
    }
    const MAX_WAIT_MS: u64 = 3_600_000; // 1 hour
    if cfg.max_wait_ms > MAX_WAIT_MS {
        return Err(ServiceError::ValidationError(format!(
            "rate_limit_config.max_wait_ms ({}) must be <= {MAX_WAIT_MS} (1 hour)",
            cfg.max_wait_ms
        )));
    }
    Ok(())
}

/// Validate connection parameters against the connection type's field schema.
///
/// For every field flagged `is_required` / `is_url`, enforce presence and https
/// URL format. This is the authoritative creation-time gate — the HTTP API and
/// MCP both flow through here — and pairs with the proxy's runtime base-URL pin:
/// a credential-bearing generic HTTP connection cannot be persisted without a
/// valid https base URL to pin its egress to. Unknown types (no meta) and types
/// with no flagged fields (openai/anthropic/etc., whose base URL is derived) are
/// unaffected.
fn validate_connection_parameters(
    integration_id: &str,
    params: Option<&serde_json::Value>,
) -> Result<(), ServiceError> {
    let Some(meta) = crate::registry::find_connection_type(integration_id) else {
        return Ok(());
    };
    // A connection type an agent declared: every template value must match
    // its pattern, so the base URL it renders stays on the vendor's host.
    if let Some(derived) = crate::derived::find(integration_id) {
        let empty = serde_json::Value::Object(Default::default());
        let base_params = derived
            .declaration
            .to_base_parameters(params.unwrap_or(&empty))
            .map_err(ServiceError::ValidationError)?;
        if derived.base.integration_id == "http_api_key" {
            validate_http_api_key_parameters(Some(&base_params))?;
        }
    }
    // A type declared whole: each value a given field computes must compute,
    // so what it renders stays where the declaration says.
    if let Some(declared) = crate::declared::find(integration_id) {
        let empty = serde_json::Value::Object(Default::default());
        declared
            .validate_parameters(params.unwrap_or(&empty))
            .map_err(ServiceError::ValidationError)?;
    }
    // Apply the stricter mTLS base-URL and redacted PEM checks before generic
    // URL validation, whose legacy diagnostics may echo a supplied URL.
    if integration_id == "http_mtls" {
        validate_http_mtls_parameters(params)?;
    }
    if integration_id == "http_api_key" {
        validate_http_api_key_parameters(params)?;
    }
    for field in meta.fields {
        if !(field.is_required || field.is_url) {
            continue;
        }
        let raw = params
            .and_then(|p| p.get(field.name))
            .and_then(|v| v.as_str());
        let display = field.display_name.unwrap_or(field.name);
        validate_url_field(display, raw, field.is_required, field.is_url)?;
    }
    Ok(())
}

/// Validate `http_api_key` placement (`send_in`) and the active mode's
/// companion field (`value_format` for `"header"`, `query_param` for `"query"`).
fn validate_http_api_key_parameters(
    params: Option<&serde_json::Value>,
) -> Result<(), ServiceError> {
    use runtara_dsl::derived_connection::{
        ApiKeySendIn, QUERY_PARAM_FIELD, SEND_IN_FIELD, VALUE_FORMAT_FIELD, api_key_send_in,
        header_value_format, query_param_name,
    };
    let empty = serde_json::Value::Object(Default::default());
    let params = params.unwrap_or(&empty);
    let send_in = api_key_send_in(params)
        .map_err(|problem| ServiceError::ValidationError(format!("`{SEND_IN_FIELD}` {problem}")))?;
    match send_in {
        ApiKeySendIn::Header => {
            header_value_format(params).map_err(|problem| {
                ServiceError::ValidationError(format!("`{VALUE_FORMAT_FIELD}` {problem}"))
            })?;
        }
        ApiKeySendIn::Query => {
            let missing = match params.get(QUERY_PARAM_FIELD) {
                None | Some(serde_json::Value::Null) => true,
                Some(serde_json::Value::String(s)) => s.trim().is_empty(),
                Some(_) => false,
            };
            if missing {
                return Err(ServiceError::MissingField(
                    "Query Parameter is required when sending API key in a query parameter"
                        .to_string(),
                ));
            }
            query_param_name(params).map_err(|problem| {
                ServiceError::ValidationError(format!("`{QUERY_PARAM_FIELD}` {problem}"))
            })?;
        }
    }
    Ok(())
}

/// `http_mtls` deliberately cannot use the normal local-development HTTP
/// exception: a client certificate must never be offered over cleartext.
/// Parse the PEM material at save time as well, so a connection cannot be
/// stored successfully only to fail on its first proxied request.
fn validate_http_mtls_parameters(params: Option<&serde_json::Value>) -> Result<(), ServiceError> {
    let params = params.ok_or_else(|| {
        ServiceError::ValidationError("HTTP mTLS connection parameters are required".to_string())
    })?;
    let base_url = params
        .get("base_url")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            ServiceError::ValidationError(
                "HTTP mTLS Base URL is required and must use https://".to_string(),
            )
        })?;
    let parsed = url::Url::parse(base_url).map_err(|_| {
        ServiceError::ValidationError("HTTP mTLS Base URL must be a valid absolute URL".to_string())
    })?;
    if parsed.scheme() != "https" || parsed.host_str().is_none_or(str::is_empty) {
        return Err(ServiceError::ValidationError(
            "HTTP mTLS Base URL must use https:// and include a host".to_string(),
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(ServiceError::ValidationError(
            "HTTP mTLS Base URL must not include user credentials".to_string(),
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(ServiceError::ValidationError(
            "HTTP mTLS Base URL must not include a query or fragment".to_string(),
        ));
    }
    // A private key that stays sealed is a stand-in here: only the
    // certificates can be checked.
    let key_is_sealed = params
        .get("client_private_key_pem")
        .and_then(|key| key.as_str())
        == Some(SEALED_STAND_IN);
    let checked = if key_is_sealed {
        crate::net::validate_mtls_certificates(params)
    } else {
        crate::net::validate_mtls_client_parameters(params)
    };
    checked.map_err(|error| {
        ServiceError::ValidationError(format!("Invalid HTTP mTLS configuration: {error}"))
    })
}

/// Validate the complete public create payload against the canonical descriptor.
/// Unlike updates, creates have no pre-existing internal provider state to preserve:
/// every supplied key must be a declared writable field and the complete form must
/// satisfy the same Rust rules used by the browser WASM renderer.
fn validate_create_connection_parameters(
    integration_id: &str,
    params: Option<&serde_json::Value>,
) -> Result<(), ServiceError> {
    let meta = crate::registry::find_connection_type(integration_id).ok_or_else(|| {
        ServiceError::UnknownType(format!("Unknown connection type '{integration_id}'"))
    })?;
    let supplied = match params {
        None => serde_json::Map::new(),
        Some(serde_json::Value::Object(values)) => values.clone(),
        Some(_) => {
            return Err(ServiceError::ValidationError(
                "connectionParameters must be a JSON object".to_string(),
            ));
        }
    };
    let fields: std::collections::HashMap<_, _> = meta
        .fields
        .iter()
        .map(|field| (field.name, field))
        .collect();
    for name in supplied.keys() {
        let field = fields.get(name.as_str()).ok_or_else(|| {
            ServiceError::ValidationError(format!("Unknown connection field '{name}'"))
        })?;
        if field.access == runtara_dsl::form::FieldAccessMode::Read {
            return Err(ServiceError::ValidationError(format!(
                "Connection field '{name}' is managed by the server and cannot be supplied"
            )));
        }
    }

    let definition = runtara_dsl::form::connection_form_definition(meta);
    let analysis =
        runtara_dsl::form::analyze_form(&definition, &serde_json::Value::Object(supplied));
    if !analysis.valid {
        let is_missing = analysis
            .issues
            .iter()
            .any(|issue| issue.message.to_ascii_lowercase().contains("required"));
        let msg = analysis
            .issues
            .into_iter()
            .map(|issue| format!("{}: {}", issue.path, issue.message))
            .collect::<Vec<_>>()
            .join("; ");
        if is_missing {
            return Err(ServiceError::MissingField(msg));
        }
        return Err(ServiceError::ValidationError(msg));
    }
    validate_connection_parameters(integration_id, params)
}

/// True when the connection type is an *interactive* OAuth authorization-code
/// type — one that requires the user to complete a consent popup before it is
/// usable. Only authorization-code types declare an `oauth_config` (via the
/// `oauth_auth_url`/`oauth_token_url` descriptor attrs); the static `auth_url` is
/// empty for the params-driven generic type, so `oauth_config` *presence* is the
/// discriminator, matching the frontend's `isOAuthAuthCode = !!oauthConfig`.
/// Client-credentials OAuth types declare no `oauth_config` — they mint their own
/// token on demand and are usable immediately — so they are excluded.
fn requires_interactive_oauth(integration_id: &str) -> bool {
    crate::registry::find_connection_type(integration_id).is_some_and(|m| m.oauth_config.is_some())
}

/// Derive non-sensitive OAuth grant health from stored parameters. Reports
/// only token presence and timestamps — never the token values themselves.
fn build_grant_state(params: Option<&serde_json::Value>) -> ConnectionGrantState {
    let obj = params.and_then(serde_json::Value::as_object);
    let non_empty_str = |key: &str| {
        obj.and_then(|o| o.get(key))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    ConnectionGrantState {
        has_access_token: non_empty_str("access_token").is_some(),
        has_refresh_token: non_empty_str("refresh_token").is_some(),
        token_expires_at: non_empty_str("token_expires_at").map(str::to_string),
        authorized_at: non_empty_str("authorized_at").map(str::to_string),
    }
}

fn build_edit_projection(
    integration_id: &str,
    params: Option<&serde_json::Value>,
    version: String,
) -> ConnectionEditProjection {
    let mut values = serde_json::Map::new();
    let mut secret_state = std::collections::HashMap::new();
    let params = params.and_then(serde_json::Value::as_object);

    if let Some(meta) = crate::registry::find_connection_type(integration_id) {
        for field in meta.fields {
            let current = params.and_then(|params| params.get(field.name));
            if field.is_secret {
                let configured = current.is_some_and(|value| {
                    !value.is_null() && !value.as_str().is_some_and(|value| value.is_empty())
                });
                secret_state.insert(
                    field.name.to_string(),
                    ConnectionSecretState {
                        configured,
                        clearable: field.behavior.clearable,
                    },
                );
            } else if field.access != runtara_dsl::form::FieldAccessMode::Write
                && let Some(value) = current
            {
                values.insert(field.name.to_string(), shown(value));
            }
        }
    }

    // A PostgreSQL connection's target is stored as one URL: the form shows
    // it as the fields it is entered as.
    if integration_id == "postgres"
        && let Some(target) = params
            .map(|params| serde_json::Value::Object(params.clone()))
            .as_ref()
            .and_then(crate::sealed::policy::postgres_target)
    {
        values.extend(postgres_parts_of(&target));
    }

    // A legacy `http_api_key` connection stored before `send_in` existed sends
    // its key in a header; project the default explicitly so the Edit dialog
    // shows Header with no spurious diff.
    if integration_id == "http_api_key" {
        let needs_default = match values.get(runtara_dsl::derived_connection::SEND_IN_FIELD) {
            None | Some(serde_json::Value::Null) => true,
            Some(serde_json::Value::String(s)) => s.trim().is_empty(),
            Some(_) => false,
        };
        if needs_default {
            values.insert(
                runtara_dsl::derived_connection::SEND_IN_FIELD.to_string(),
                serde_json::Value::String("header".to_string()),
            );
        }
    }

    // A connection on a platform OAuth app names it, for the console to say
    // the client credentials are the platform's.
    if let Some(app) = params.and_then(|params| params.get(crate::oauth_apps::OAUTH_APP_PARAM)) {
        values.insert(crate::oauth_apps::OAUTH_APP_PARAM.to_string(), app.clone());
    }

    ConnectionEditProjection {
        values: serde_json::Value::Object(values),
        secret_state,
        version,
    }
}

fn apply_connection_parameter_patch(
    integration_id: &str,
    existing: &serde_json::Value,
    patch: &ConnectionParameterPatch,
) -> Result<serde_json::Value, ServiceError> {
    let meta = crate::registry::find_connection_type(integration_id).ok_or_else(|| {
        ServiceError::ValidationError(format!(
            "Unknown connection type '{integration_id}' cannot accept a parameter patch"
        ))
    })?;
    apply_connection_parameter_patch_to_meta(meta, existing, patch)
}

fn apply_connection_parameter_patch_to_meta(
    meta: &runtara_dsl::agent_meta::ConnectionTypeMeta,
    existing: &serde_json::Value,
    patch: &ConnectionParameterPatch,
) -> Result<serde_json::Value, ServiceError> {
    let fields: std::collections::HashMap<_, _> = meta
        .fields
        .iter()
        .map(|field| (field.name, field))
        .collect();
    let mut values = existing.as_object().cloned().unwrap_or_default();
    let mut touched = std::collections::HashSet::new();

    for (name, value) in &patch.set {
        let field = fields.get(name.as_str()).ok_or_else(|| {
            ServiceError::ValidationError(format!("Unknown connection field '{name}'"))
        })?;
        if !touched.insert(name.as_str()) {
            return Err(ServiceError::ValidationError(format!(
                "Connection field '{name}' appears in multiple patch operations"
            )));
        }
        if field.is_secret || field.access != runtara_dsl::form::FieldAccessMode::ReadWrite {
            return Err(ServiceError::ValidationError(format!(
                "Connection field '{name}' cannot be set"
            )));
        }
        values.insert(name.clone(), value.clone());
    }

    for (name, value) in &patch.write {
        let field = fields.get(name.as_str()).ok_or_else(|| {
            ServiceError::ValidationError(format!("Unknown connection field '{name}'"))
        })?;
        if !touched.insert(name.as_str()) {
            return Err(ServiceError::ValidationError(format!(
                "Connection field '{name}' appears in multiple patch operations"
            )));
        }
        if field.access != runtara_dsl::form::FieldAccessMode::Write {
            return Err(ServiceError::ValidationError(format!(
                "Connection field '{name}' is not write-only"
            )));
        }
        if field.is_secret
            && !crate::sealed::is_entered(value)
            && value.as_str().is_none_or(|value| value.trim().is_empty())
        {
            return Err(ServiceError::ValidationError(format!(
                "Replacement secret '{name}' must be a non-blank string"
            )));
        }
        values.insert(name.clone(), value.clone());
    }

    for name in &patch.clear {
        let field = fields.get(name.as_str()).ok_or_else(|| {
            ServiceError::ValidationError(format!("Unknown connection field '{name}'"))
        })?;
        if !touched.insert(name.as_str()) {
            return Err(ServiceError::ValidationError(format!(
                "Connection field '{name}' appears in multiple patch operations"
            )));
        }
        let can_clear = if field.is_secret {
            field.access == runtara_dsl::form::FieldAccessMode::Write && field.behavior.clearable
        } else {
            field.access == runtara_dsl::form::FieldAccessMode::ReadWrite
        };
        if !can_clear {
            return Err(ServiceError::ValidationError(format!(
                "Connection field '{name}' cannot be cleared"
            )));
        }
        values.remove(name);
    }

    let merged = serde_json::Value::Object(values);
    let definition = runtara_dsl::form::connection_form_definition(meta);
    // The form sees a secret that stays sealed as the text it stands for.
    let with_stand_ins = with_sealed_stand_ins(&merged);
    let form_values = serde_json::Value::Object(
        meta.fields
            .iter()
            .filter_map(|field| {
                with_stand_ins
                    .get(field.name)
                    .cloned()
                    .map(|value| (field.name.to_string(), value))
            })
            .collect(),
    );
    let analysis = runtara_dsl::form::analyze_form(&definition, &form_values);
    if !analysis.valid {
        return Err(ServiceError::ValidationError(
            analysis
                .issues
                .into_iter()
                .map(|issue| format!("{}: {}", issue.path, issue.message))
                .collect::<Vec<_>>()
                .join("; "),
        ));
    }
    Ok(merged)
}

/// Validate a single `is_url` / `is_required` field value.
fn validate_url_field(
    field_display: &str,
    raw: Option<&str>,
    is_required: bool,
    is_url: bool,
) -> Result<(), ServiceError> {
    let trimmed = raw.map(str::trim).filter(|s| !s.is_empty());
    let Some(value) = trimmed else {
        if is_required {
            return Err(ServiceError::MissingField(format!(
                "{field_display} is required and must be a non-empty https URL \
                 (e.g. https://api.example.com)"
            )));
        }
        return Ok(());
    };
    if !is_url {
        return Ok(());
    }
    let parsed = url::Url::parse(value).map_err(|_| {
        ServiceError::ValidationError(format!(
            "{field_display} must be a valid absolute URL (got '{value}')"
        ))
    })?;
    let host = parsed.host_str().filter(|h| !h.is_empty()).ok_or_else(|| {
        ServiceError::ValidationError(format!("{field_display} must include a host"))
    })?;
    match parsed.scheme() {
        "https" => {}
        "http" if crate::net::connection_http_allowed(host) => {}
        _ => {
            return Err(ServiceError::ValidationError(format!(
                "{field_display} must use https:// ({value})"
            )));
        }
    }
    // SSRF rule B: a literal private/internal IP host is rejected outright even
    // over https (hostnames are enforced at connect time by the guarded DNS
    // resolver — see crate::net). The dev http-allowlist doubles as the escape
    // hatch for loopback test endpoints.
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<std::net::IpAddr>()
        && crate::net::is_private_ip(&ip)
        && !crate::net::connection_http_allowed(host)
    {
        return Err(ServiceError::ValidationError(format!(
            "{field_display} host {host} is a private/internal address"
        )));
    }
    Ok(())
}

pub struct ConnectionService {
    repository: Arc<ConnectionRepository>,
    compatibility: Arc<IntegrationCompatibility>,
    tenantless_oauth_callback: bool,
    oauth_apps: Option<Arc<dyn crate::oauth_apps::OAuthApps>>,
    sealed: Arc<crate::sealed::SealedCredentials>,
    host_hooks: Arc<dyn crate::config::ConnectionHostHooks>,
}

/// A parameter that is no secret field, as an edit shows it. A map may still
/// hold sealed values (an MCP connection's extra headers): each is shown
/// blank, and an edit that leaves it blank keeps it.
fn shown(value: &serde_json::Value) -> serde_json::Value {
    let mut value = value.clone();
    if let Some(entries) = value.as_object_mut() {
        for entry in entries.values_mut() {
            if crate::sealed::is_sealed(entry) {
                *entry = serde_json::Value::String(String::new());
            }
        }
    }
    value
}

/// An edit shows a sealed extra header blank ([`shown`]): one sent back blank
/// is the one the connection holds, not a header with no value.
fn keep_sealed_extra_headers(merged: &mut serde_json::Value, stored: &serde_json::Value) {
    let field = crate::sealed::policy::EXTRA_HEADERS_FIELD;
    let Some(held) = stored[field].as_object() else {
        return;
    };
    for (header, value) in merged[field].as_object_mut().into_iter().flatten() {
        if value.as_str() == Some("")
            && let Some(kept) = held
                .get(header)
                .filter(|kept| crate::sealed::is_sealed(kept))
        {
            *value = kept.clone();
        }
    }
}

/// What stands in for a sealed secret while a connection is checked against
/// its type's form, which asks for a value. Never stored.
const SEALED_STAND_IN: &str = "(sealed)";

/// `params` with a stand-in for each sealed secret.
fn with_sealed_stand_ins(params: &serde_json::Value) -> serde_json::Value {
    let mut params = params.clone();
    if let Some(fields) = params.as_object_mut() {
        for value in fields.values_mut() {
            if crate::sealed::is_sealed(value) || crate::sealed::is_entered(value) {
                *value = serde_json::Value::String(SEALED_STAND_IN.into());
            }
            // A map of secrets holds a sealed value under each name.
            for entry in value
                .as_object_mut()
                .into_iter()
                .flatten()
                .map(|(_, entry)| entry)
            {
                if crate::sealed::is_sealed(entry) || crate::sealed::is_entered(entry) {
                    *entry = serde_json::Value::String(SEALED_STAND_IN.into());
                }
            }
        }
    }
    params
}

/// A request's parameters as its type's form is asked about them: a stand-in
/// for each secret that is sealed, and without what is no field of the form.
fn for_the_form(integration_id: &str, params: &serde_json::Value) -> serde_json::Value {
    let mut params = with_sealed_stand_ins(params);
    if integration_id == "postgres" {
        // Where a sealed database password may go is the form's fields: as
        // they were entered, or as the URL a caller sent in their place.
        let parts = crate::sealed::policy::postgres_target(&params);
        if let Some(fields) = params.as_object_mut() {
            fields.remove(crate::sealed::policy::PG_TARGET_FIELD);
            if let Some(target) = parts {
                fields.extend(postgres_parts_of(&target));
            }
        }
    }
    params
}

/// The fields a PostgreSQL connection's target is entered as.
const PG_TARGET_PARTS: [&str; 5] = ["host", "port", "database", "username", "sslmode"];

/// A stored PostgreSQL target as the form's fields.
fn postgres_parts_of(
    target: &crate::sealed::policy::PgTarget,
) -> serde_json::Map<String, serde_json::Value> {
    serde_json::Map::from_iter([
        ("host".to_owned(), serde_json::json!(target.host)),
        ("port".to_owned(), serde_json::json!(target.port)),
        ("database".to_owned(), serde_json::json!(target.database)),
        ("username".to_owned(), serde_json::json!(target.user)),
        (
            "sslmode".to_owned(),
            serde_json::json!(target.tls.sslmode()),
        ),
    ])
}

/// Where a PostgreSQL connection logs in, from its fields as entered: the
/// URL without its password, as it is stored (`database_target`). A field
/// not given is taken from `held`, the target the connection has, if any.
/// Each error names its field.
fn postgres_target_from_parts(
    parts: &serde_json::Map<String, serde_json::Value>,
    held: Option<&crate::sealed::policy::PgTarget>,
) -> Result<String, ServiceError> {
    fn refused(field: &str, message: &str) -> ServiceError {
        ServiceError::ValidationError(format!("{field}: {message}"))
    }
    let text = |field: &str| -> Result<Option<String>, ServiceError> {
        match parts.get(field) {
            None | Some(serde_json::Value::Null) => Ok(None),
            Some(serde_json::Value::String(value)) => {
                Ok(Some(value.trim().to_owned()).filter(|value| !value.is_empty()))
            }
            Some(_) => Err(refused(field, "must be text")),
        }
    };
    let required = |field: &str, held: Option<String>| -> Result<String, ServiceError> {
        text(field)?
            .or(held)
            .ok_or_else(|| refused(field, "is required"))
    };
    let host = required("host", held.map(|t| t.host.clone()))?;
    let database = required("database", held.map(|t| t.database.clone()))?;
    let username = required("username", held.map(|t| t.user.clone()))?;
    let port = match parts.get("port") {
        None | Some(serde_json::Value::Null) => held.map_or(5432, |t| t.port),
        Some(serde_json::Value::Number(n)) => n
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .filter(|n| *n > 0)
            .ok_or_else(|| refused("port", "must be a port number, 1 to 65535"))?,
        Some(serde_json::Value::String(n)) => n
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| refused("port", "must be a port number, 1 to 65535"))?,
        Some(_) => return Err(refused("port", "must be a port number, 1 to 65535")),
    };
    let sslmode = text("sslmode")?
        .or_else(|| held.map(|t| t.tls.sslmode().to_owned()))
        .unwrap_or_else(|| "verify-full".to_owned());
    if !["verify-full", "require", "disable"].contains(&sslmode.as_str()) {
        return Err(refused(
            "sslmode",
            "must be verify-full, require or disable",
        ));
    }
    if database.contains('/') {
        return Err(refused("database", "must be a database name"));
    }

    let mut url = url::Url::parse("postgres://localhost").expect("a URL");
    url.set_host(Some(&host))
        .map_err(|_| refused("host", "must be a hostname or an IP address"))?;
    url.set_port(Some(port))
        .map_err(|_| refused("port", "must be a port number, 1 to 65535"))?;
    url.set_username(&username)
        .map_err(|_| refused("username", "must be a user name"))?;
    url.set_path(&format!("/{}", urlencoding::encode(&database)));
    // Always named: a URL that names no mode gets `prefer`, which seal has no
    // mode for. The stored target leaves `verify-full` out.
    url.set_query(Some(&format!("sslmode={sslmode}")));
    crate::sealed::policy::target_as_entered(url.as_str()).map_err(|_| {
        ServiceError::ValidationError(format!(
            "this connection's credentials cannot be stored: {}",
            crate::sealed::policy::postgres_url_rules()
        ))
    })
}

/// A PostgreSQL connection's request with its target entered as fields: the
/// fields become `database_target`, which a request may send instead of
/// them but not as well. `held` is the target the connection has, for an
/// edit that changes some fields only.
fn fold_postgres_parts(
    params: &mut serde_json::Map<String, serde_json::Value>,
    held: Option<&crate::sealed::policy::PgTarget>,
) -> Result<(), ServiceError> {
    let parts: serde_json::Map<String, serde_json::Value> = PG_TARGET_PARTS
        .iter()
        .filter_map(|field| {
            params
                .remove(*field)
                .map(|value| ((*field).to_owned(), value))
        })
        .collect();
    if parts.is_empty() {
        return Ok(());
    }
    let target_field = crate::sealed::policy::PG_TARGET_FIELD;
    if params.contains_key(target_field) {
        return Err(ServiceError::ValidationError(format!(
            "send either `{target_field}` or the fields host, port, database, username and \
             sslmode, not both"
        )));
    }
    let target = postgres_target_from_parts(&parts, held)?;
    params.insert(target_field.to_owned(), serde_json::Value::String(target));
    Ok(())
}

/// A secret is never sent readable: one in a request is refused.
fn refuse_readable_secrets(
    integration_id: &str,
    params: &serde_json::Value,
) -> Result<(), ServiceError> {
    match crate::sealed::policy::readable_secrets(integration_id, params)
        .into_iter()
        .next()
    {
        Some(field) => Err(ServiceError::SecretNotSealed(
            crate::sealed::SealingError::MustBeSealed { field }.to_string(),
        )),
        None => Ok(()),
    }
}

/// Trims each readable value a request supplies for a field its type trims
/// (`ConnectionFieldMeta::trims`): the readable half of a credential, such as
/// a client id or an account's email, which a paste often leaves a newline or
/// a space on. A secret arrives sealed: only a caller that reads the type's
/// `trimmedFields` trims it before sealing. Only what the request supplies is
/// trimmed: a stored value stays as it is, so the policies its sealed secrets
/// were sealed under stay the same.
fn trim_supplied<'a>(
    integration_id: &str,
    supplied: impl IntoIterator<Item = (&'a String, &'a mut serde_json::Value)>,
) {
    let Some(meta) = crate::registry::find_connection_type(integration_id) else {
        return;
    };
    for (name, value) in supplied {
        let trims = meta
            .fields
            .iter()
            .any(|field| field.trims && field.name == name.as_str());
        if let (true, serde_json::Value::String(text)) = (trims, value) {
            let trimmed = text.trim();
            if trimmed.len() != text.len() {
                *text = trimmed.to_owned();
            }
        }
    }
}

/// Whether an edit leaves a field's value as the connection held it. For a
/// field that trims, whitespace around the value is no difference: a value
/// held from before it was trimmed, pasted again, names the same client.
fn holds_the_same(
    field: &runtara_dsl::agent_meta::ConnectionFieldMeta,
    held: Option<&serde_json::Value>,
    now: Option<&serde_json::Value>,
) -> bool {
    match (held, now) {
        (Some(serde_json::Value::String(held)), Some(serde_json::Value::String(now)))
            if field.trims =>
        {
            held.trim() == now.trim()
        }
        _ => held == now,
    }
}

/// What an update's merged parameters have that the connection does not
/// hold already: what the request supplied.
fn supplied(merged: &serde_json::Value, held: &serde_json::Value) -> serde_json::Value {
    let mut supplied = merged.clone();
    if let Some(fields) = supplied.as_object_mut() {
        fields.retain(|name, value| held.get(name) != Some(value));
        // A map of secrets, entry by entry.
        let extras = crate::sealed::policy::EXTRA_HEADERS_FIELD;
        if let (Some(entries), Some(kept)) = (
            fields
                .get_mut(extras)
                .and_then(serde_json::Value::as_object_mut),
            held[extras].as_object(),
        ) {
            entries.retain(|name, value| kept.get(name) != Some(value));
        }
    }
    supplied
}

/// Where a database password sealed where it was entered may go: the URL as
/// it was typed, without the password, held to the rules of a whole URL and
/// stored as the engine stores one.
fn entered_database_target(value: &serde_json::Value) -> Result<serde_json::Value, ServiceError> {
    use crate::sealed::policy::{PG_TARGET_FIELD, TargetRefused, target_as_entered};
    match value.as_str().map(target_as_entered) {
        Some(Ok(target)) => Ok(serde_json::Value::String(target)),
        Some(Err(TargetRefused::HoldsThePassword)) => Err(ServiceError::ValidationError(format!(
            "`{PG_TARGET_FIELD}` is the URL without its password: the password is sealed where \
             it is entered"
        ))),
        _ => Err(ServiceError::ValidationError(format!(
            "this connection's credentials cannot be stored: {}",
            crate::sealed::policy::postgres_url_rules()
        ))),
    }
}

/// The id a new connection is saved with: the one its offer gave.
fn offered_id(id: &str) -> Result<String, ServiceError> {
    Uuid::parse_str(id)
        .map(|id| id.to_string())
        .map_err(|_| ServiceError::ValidationError("connectionId is not one an offer gave".into()))
}

/// A request may not supply a sealed value's marker: only what the connection
/// already holds may stay as one.
fn reject_supplied_markers(
    params: &serde_json::Value,
    stored: Option<&serde_json::Value>,
) -> Result<(), ServiceError> {
    for (name, value) in params.as_object().into_iter().flatten() {
        let held = stored.and_then(|stored| stored.get(name));
        if crate::sealed::is_sealed(value) && held != Some(value) {
            return Err(ServiceError::ValidationError(format!(
                "Connection field '{name}' has a reserved form"
            )));
        }
        // Nor inside a map of secrets.
        for (entry, value) in value.as_object().into_iter().flatten() {
            if crate::sealed::is_sealed(value)
                && held.and_then(|held| held.get(entry)) != Some(value)
            {
                return Err(ServiceError::ValidationError(format!(
                    "Connection field '{name}.{entry}' has a reserved form"
                )));
            }
        }
    }
    Ok(())
}

fn sealing_error(error: crate::sealed::SealingError) -> ServiceError {
    match error {
        crate::sealed::SealingError::SecretRequired { .. }
        | crate::sealed::SealingError::CannotSeal { .. }
        | crate::sealed::SealingError::MustBeSealed { .. }
        | crate::sealed::SealingError::Intake(_) => {
            ServiceError::ValidationError(error.to_string())
        }
        crate::sealed::SealingError::Stale => ServiceError::StaleOffer(error.to_string()),
        crate::sealed::SealingError::Seal(_) => {
            tracing::error!(%error, "could not seal connection credentials");
            ServiceError::DatabaseError("Could not seal the connection's credentials".to_string())
        }
    }
}

/// What stands in for a platform app's client credentials while a connection
/// on one is checked against its type's form, which asks for its own. Never
/// stored.
const PLATFORM_APP_STAND_IN: &str = "(platform app)";

/// `params` with stand-ins for the client credentials a platform app provides.
fn with_platform_app_stand_ins(params: Option<&serde_json::Value>) -> serde_json::Value {
    let mut params = params.cloned().unwrap_or_else(|| serde_json::json!({}));
    if let Some(obj) = params.as_object_mut() {
        for field in ["client_id", "client_secret"] {
            obj.entry(field)
                .or_insert_with(|| serde_json::Value::String(PLATFORM_APP_STAND_IN.into()));
        }
    }
    params
}

fn offer_response(
    connection_id: String,
    offered: Option<crate::sealed::Offered>,
) -> Result<ConnectionOfferResponse, ServiceError> {
    let Some(offered) = offered else {
        return Ok(ConnectionOfferResponse {
            success: true,
            connection_id,
            offer: None,
            fields: Default::default(),
            not_after: None,
        });
    };
    let offer = serde_json::to_value(&offered.offer)
        .map_err(|error| ServiceError::DatabaseError(error.to_string()))?;
    Ok(ConnectionOfferResponse {
        success: true,
        connection_id,
        offer: Some(offer),
        fields: offered.fields,
        not_after: Some(offered.not_after),
    })
}

/// The platform app a request's `oauth_app` names: a non-empty string.
fn requested_app(value: &serde_json::Value) -> Result<String, ServiceError> {
    value
        .as_str()
        .map(str::trim)
        .filter(|app| !app.is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            ServiceError::ValidationError("oauth_app must name a platform OAuth app".to_string())
        })
}

impl ConnectionService {
    /// A service that seals every connection's secrets with `sealed` as the
    /// connection is saved.
    pub fn new(
        repository: Arc<ConnectionRepository>,
        compatibility: Arc<IntegrationCompatibility>,
        sealed: Arc<crate::sealed::SealedCredentials>,
    ) -> Self {
        Self {
            repository,
            compatibility,
            tenantless_oauth_callback: false,
            oauth_apps: None,
            sealed,
            host_hooks: Arc::new(crate::config::NoOpConnectionHostHooks),
        }
    }

    pub fn with_host_hooks(
        mut self,
        host_hooks: Arc<dyn crate::config::ConnectionHostHooks>,
    ) -> Self {
        self.host_hooks = host_hooks;
        self
    }

    /// Run as `oauth` configures OAuth: the redirect URI new connections get,
    /// and the platform apps connections may use.
    pub fn with_oauth(mut self, oauth: &crate::config::OAuthOptions) -> Self {
        self.tenantless_oauth_callback = oauth.tenantless_callback;
        self.oauth_apps = oauth.apps.clone();
        self
    }

    /// Whether a connection of `integration_id` with `params` may use the
    /// platform app `app_id` in `tenant_id`, including the scopes it asks for.
    fn check_platform_app(
        &self,
        tenant_id: &str,
        integration_id: &str,
        app_id: &str,
        params: &serde_json::Value,
    ) -> Result<(), ServiceError> {
        if !self.tenantless_oauth_callback {
            return Err(ServiceError::ValidationError(
                "Platform OAuth apps need the OAuth callback that names no tenant".to_string(),
            ));
        }
        let app = crate::oauth_apps::app_for(
            self.oauth_apps.as_deref(),
            tenant_id,
            integration_id,
            &serde_json::json!({ crate::oauth_apps::OAUTH_APP_PARAM: app_id }),
        )
        .map_err(ServiceError::ValidationError)?
        .ok_or_else(|| {
            ServiceError::ValidationError(format!(
                "the platform OAuth app '{app_id}' is not available"
            ))
        })?;
        let default_scopes = crate::registry::find_connection_type(integration_id)
            .and_then(|meta| meta.oauth_config)
            .map(|oauth_config| oauth_config.default_scopes)
            .unwrap_or_default();
        crate::oauth_apps::scopes_for(
            &app,
            params.get("scopes").and_then(serde_json::Value::as_str),
            default_scopes,
        )
        .map(|_| ())
        .map_err(ServiceError::ValidationError)
    }

    fn normalize_default_for(default_for: Option<Vec<String>>) -> Vec<String> {
        let mut values = BTreeSet::new();
        for value in default_for.unwrap_or_default() {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                values.insert(trimmed.to_string());
            }
        }
        values.into_iter().collect()
    }

    fn validate_default_for(
        &self,
        integration_id: &str,
        default_for: &[String],
    ) -> Result<(), ServiceError> {
        for operator_id in default_for {
            if !self
                .compatibility
                .is_compatible(integration_id, operator_id)
            {
                return Err(ServiceError::ValidationError(format!(
                    "Connection type '{}' is not compatible with default '{}'",
                    integration_id, operator_id
                )));
            }
        }
        Ok(())
    }

    /// Create a new connection. Its secrets come sealed
    /// (`request.sealed_secrets`), under the offer [`Self::offer_for_create`]
    /// made for this same request.
    /// A connection as [`Self::create_connection`] would save it, to test
    /// before it is saved: the same checks, and the parameters seal makes of
    /// the request and its envelope, under the id the offer gave. Nothing is
    /// stored. The id, the type, and the parameters, their secrets sealed.
    pub async fn admit_for_test(
        &self,
        request: CreateConnectionRequest,
        tenant_id: &str,
    ) -> Result<(String, String, serde_json::Value), ServiceError> {
        let PreparedCreate {
            mut request,
            integration_id,
            ..
        } = self.prepare_create(request, tenant_id).await?;
        let connection_id = match request.connection_id.take() {
            Some(id) => offered_id(&id)?,
            None => Uuid::new_v4().to_string(),
        };
        let intake = request.sealed_secrets.take();
        let params = request
            .connection_parameters
            .unwrap_or_else(|| serde_json::json!({}));
        let params = self
            .sealed
            .admit_parameters(
                tenant_id,
                &connection_id,
                &integration_id,
                &params,
                None,
                intake.as_ref(),
            )
            .await
            .map_err(sealing_error)?
            .unwrap_or(params);
        Ok((connection_id, integration_id, params))
    }

    pub async fn create_connection(
        &self,
        request: CreateConnectionRequest,
        tenant_id: &str,
    ) -> Result<String, ServiceError> {
        let PreparedCreate {
            mut request,
            integration_id,
            initial_status,
            default_for,
        } = self.prepare_create(request, tenant_id).await?;

        if self
            .repository
            .title_exists(tenant_id, &request.title)
            .await
            .map_err(|e| ServiceError::DatabaseError(e.to_string()))?
        {
            return Err(ServiceError::DuplicateTitle(
                "Connection with this title already exists".to_string(),
            ));
        }

        // Secrets sealed where they were entered are sealed for a connection:
        // the one the offer named. Without any, the id is made here.
        let enters = request
            .connection_parameters
            .as_ref()
            .is_some_and(crate::sealed::has_entered_values);
        let connection_id = match request.connection_id.take() {
            Some(id) => {
                let id = offered_id(&id)?;
                if self
                    .repository
                    .get_by_id(&id, tenant_id)
                    .await
                    .map_err(|e| ServiceError::DatabaseError(e.to_string()))?
                    .is_some()
                {
                    return Err(ServiceError::Conflict(
                        "A connection with this id already exists".to_string(),
                    ));
                }
                id
            }
            None if enters => {
                return Err(ServiceError::ValidationError(
                    "connectionId is required with secrets: the id the offer gave".to_string(),
                ));
            }
            None => Uuid::new_v4().to_string(),
        };

        // seal makes the stored value of each secret, now that the
        // connection they are bound to has an id. One seal cannot hold is
        // refused: none is stored readable.
        let intake = request.sealed_secrets.take();
        if let Some(params) = request.connection_parameters.as_ref()
            && let Some(stored) = self
                .sealed
                .admit_parameters(
                    tenant_id,
                    &connection_id,
                    &integration_id,
                    params,
                    None,
                    intake.as_ref(),
                )
                .await
                .map_err(sealing_error)?
        {
            request.connection_parameters = Some(stored);
        } else if intake.is_some() {
            return Err(ServiceError::ValidationError(
                "the request has an intake envelope and marks no secret as entered".to_string(),
            ));
        }

        // Delegate to repository
        self.repository
            .create(
                &request,
                tenant_id,
                &connection_id,
                &initial_status,
                &default_for,
            )
            .await
            .map_err(|e| {
                let error = e.to_string();
                // Check for unique constraint violation on title
                if error.contains("uc_connection_data_entity_title") {
                    ServiceError::DuplicateTitle(
                        "Connection with this title already exists".to_string(),
                    )
                } else if error.contains("duplicate key") {
                    // An id another tenant's connection has.
                    ServiceError::Conflict("A connection with this id already exists".to_string())
                } else {
                    ServiceError::DatabaseError(error)
                }
            })?;

        if let Err(err) = self
            .host_hooks
            .on_connection_changed(
                tenant_id,
                &connection_id,
                crate::config::ConnectionChangeKind::Upserted {
                    prev_space_id: None,
                    prev_tags: Vec::new(),
                },
            )
            .await
        {
            tracing::warn!(connection_id, tenant_id, error = ?err, "on_connection_changed hook failed after create");
        }

        Ok(connection_id)
    }

    /// What to seal the secrets of a connection about to be created under,
    /// and the id to create it with. `request` is the request that will be
    /// saved, without its `sealedSecrets`.
    pub async fn offer_for_create(
        &self,
        request: CreateConnectionRequest,
        tenant_id: &str,
    ) -> Result<ConnectionOfferResponse, ServiceError> {
        let PreparedCreate {
            mut request,
            integration_id,
            ..
        } = self.prepare_create(request, tenant_id).await?;
        if self
            .repository
            .title_exists(tenant_id, request.title.trim())
            .await
            .map_err(|e| ServiceError::DatabaseError(e.to_string()))?
        {
            return Err(ServiceError::DuplicateTitle(
                "Connection with this title already exists".to_string(),
            ));
        }
        let connection_id = match request.connection_id.take() {
            Some(id) => offered_id(&id)?,
            None => Uuid::new_v4().to_string(),
        };
        let empty = serde_json::json!({});
        let offer = self
            .sealed
            .offer(
                tenant_id,
                &connection_id,
                &integration_id,
                request.connection_parameters.as_ref().unwrap_or(&empty),
            )
            .await
            .map_err(sealing_error)?;
        offer_response(connection_id, offer)
    }

    /// What to seal the secrets an update enters under. `request` is the
    /// request that will be saved, without its `sealedSecrets`.
    pub async fn offer_for_update(
        &self,
        id: &str,
        tenant_id: &str,
        request: UpdateConnectionRequest,
    ) -> Result<ConnectionOfferResponse, ServiceError> {
        let prepared = self.prepare_update(id, tenant_id, request).await?;
        let empty = serde_json::json!({});
        let offer = self
            .sealed
            .offer(
                tenant_id,
                id,
                &prepared.integration_id,
                prepared.effective_parameters.as_ref().unwrap_or(&empty),
            )
            .await
            .map_err(sealing_error)?;
        offer_response(id.to_string(), offer)
    }

    /// [`Self::create_connection`] as a caller makes it, for a test that has
    /// the secrets readable: asks for an offer, seals them under it, and
    /// saves.
    #[cfg(any(test, feature = "test-util"))]
    pub async fn create_connection_entering(
        &self,
        mut request: CreateConnectionRequest,
        tenant_id: &str,
    ) -> Result<String, ServiceError> {
        let integration_id = request.integration_id.clone().unwrap_or_default();
        let (parameters, secrets) = match request.connection_parameters.as_ref() {
            Some(parameters) => crate::sealed::testing::enter(&integration_id, parameters),
            None => return self.create_connection(request, tenant_id).await,
        };
        request.connection_parameters = Some(parameters);
        if secrets.is_empty() {
            return self.create_connection(request, tenant_id).await;
        }
        let asked: CreateConnectionRequest =
            serde_json::from_value(serde_json::to_value(&request).expect("a request is JSON"))
                .expect("a request reads back");
        let offered = self.offer_for_create(asked, tenant_id).await?;
        let offer = offered.offer.expect("secrets were entered");
        request.connection_id = Some(offered.connection_id);
        request.sealed_secrets = Some(crate::sealed::testing::seal_under(
            &offer,
            &offered.fields,
            &secrets,
        ));
        self.create_connection(request, tenant_id).await
    }

    /// [`Self::update_connection`] as a caller makes it, for a test that has
    /// the secrets readable: asks for an offer, seals them under it, and
    /// saves.
    #[cfg(any(test, feature = "test-util"))]
    pub async fn update_connection_entering(
        &self,
        id: &str,
        tenant_id: &str,
        mut request: UpdateConnectionRequest,
    ) -> Result<ConnectionDto, ServiceError> {
        let integration_id = self
            .get_connection(id, tenant_id)
            .await?
            .integration_id
            .unwrap_or_default();
        let mut secrets = std::collections::BTreeMap::new();
        if let Some(patch) = request.connection_parameter_patch.as_mut() {
            // What the patch writes and sets, entered as one set of
            // parameters, and put back where each came from.
            let written: serde_json::Map<String, serde_json::Value> = patch
                .write
                .iter()
                .chain(patch.set.iter())
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect();
            let (entered, found) =
                crate::sealed::testing::enter(&integration_id, &serde_json::Value::Object(written));
            secrets = found;
            for (name, value) in entered.as_object().into_iter().flatten() {
                if patch.write.contains_key(name) {
                    patch.write.insert(name.clone(), value.clone());
                } else {
                    patch.set.insert(name.clone(), value.clone());
                }
            }
        }
        if secrets.is_empty() {
            return self.update_connection(id, tenant_id, request).await;
        }
        let asked: UpdateConnectionRequest =
            serde_json::from_value(serde_json::to_value(&request).expect("a request is JSON"))
                .expect("a request reads back");
        let offered = self.offer_for_update(id, tenant_id, asked).await?;
        let offer = offered.offer.expect("secrets were entered");
        request.sealed_secrets = Some(crate::sealed::testing::seal_under(
            &offer,
            &offered.fields,
            &secrets,
        ));
        self.update_connection(id, tenant_id, request).await
    }

    /// Checks a request to create a connection, and settles everything about
    /// it but its id and its secrets. An offer and the save it is for both
    /// start here, so that they derive the same from the same request.
    async fn prepare_create(
        &self,
        mut request: CreateConnectionRequest,
        tenant_id: &str,
    ) -> Result<PreparedCreate, ServiceError> {
        let trimmed_title = request.title.trim();
        if trimmed_title.is_empty() {
            return Err(ServiceError::InvalidTitle(
                "Connection title cannot be empty".to_string(),
            ));
        }
        if trimmed_title.chars().count() > 60 {
            return Err(ServiceError::InvalidTitle(
                "Connection title cannot exceed 60 characters".to_string(),
            ));
        }
        request.title = trimmed_title.to_string();

        // Validation: integration_id is required
        if request.integration_id.is_none()
            || request
                .integration_id
                .as_ref()
                .map(|s| s.trim().is_empty())
                .unwrap_or(true)
        {
            return Err(ServiceError::MissingField(
                "integrationId (connection type) is required".to_string(),
            ));
        }

        let (resolved_space, resolved_tags) = self
            .host_hooks
            .resolve_space_and_tags(
                tenant_id,
                request.space_id.as_deref(),
                request.tags.as_deref(),
                true,
            )
            .await
            .map_err(host_hook_error)?;
        request.space_id = resolved_space;
        request.tags = Some(resolved_tags);

        // Validation: valid_until should be a valid RFC3339 datetime if provided
        if let Some(ref valid_until) = request.valid_until
            && chrono::DateTime::parse_from_rfc3339(valid_until).is_err()
        {
            return Err(ServiceError::ValidationError(
                "valid_until must be a valid RFC3339 datetime".to_string(),
            ));
        }

        // Apply default rate limit config if none provided
        if request.rate_limit_config.is_none()
            && let Some(ref integration_id) = request.integration_id
        {
            request.rate_limit_config = get_default_rate_limit_config(integration_id);
        }

        // Validate the effective rate-limit config (user-supplied or default).
        if let Some(ref cfg) = request.rate_limit_config {
            validate_rate_limit_config(cfg)?;
        }

        if let Some(params) = request.connection_parameters.as_mut() {
            if let Some(fields) = params.as_object_mut() {
                trim_supplied(
                    request.integration_id.as_deref().unwrap_or_default(),
                    fields.iter_mut(),
                );
            }
            reject_supplied_markers(params, None)?;
            refuse_readable_secrets(
                request.integration_id.as_deref().unwrap_or_default(),
                params,
            )?;
            if request.integration_id.as_deref() == Some("postgres")
                && let Some(target) = params.get_mut(crate::sealed::policy::PG_TARGET_FIELD)
            {
                *target = entered_database_target(target)?;
            }
            if request.integration_id.as_deref() == Some("postgres")
                && let Some(fields) = params.as_object_mut()
            {
                fold_postgres_parts(fields, None)?;
            }
        }

        // A platform OAuth app, named in the reserved `oauth_app`, stands in for
        // the client credentials: the connection then has none of its own.
        let platform_app = match request
            .connection_parameters
            .as_mut()
            .and_then(serde_json::Value::as_object_mut)
            .and_then(|params| params.remove(crate::oauth_apps::OAUTH_APP_PARAM))
        {
            Some(app) => Some(requested_app(&app)?),
            None => None,
        };
        if let Some(app_id) = &platform_app {
            let params = request
                .connection_parameters
                .clone()
                .unwrap_or_else(|| serde_json::json!({}));
            if params.get("client_id").is_some() || params.get("client_secret").is_some() {
                return Err(ServiceError::ValidationError(
                    "A connection on a platform OAuth app takes no client ID or secret".to_string(),
                ));
            }
            self.check_platform_app(
                tenant_id,
                request.integration_id.as_deref().unwrap_or_default(),
                app_id,
                &params,
            )?;
        }

        // Public creation accepts only descriptor-declared writable fields and
        // runs the complete canonical Rust form analysis. Provider-captured OAuth
        // state is stored later through the dedicated internal repository path.
        if let Some(ref integration_id) = request.integration_id {
            let checked = match platform_app {
                Some(_) => Some(with_platform_app_stand_ins(
                    request.connection_parameters.as_ref(),
                )),
                None => request.connection_parameters.clone(),
            }
            .map(|params| for_the_form(integration_id, &params));
            validate_create_connection_parameters(integration_id, checked.as_ref())?;
        }
        if let Some(app_id) = platform_app
            && let Some(params) = request
                .connection_parameters
                .get_or_insert_with(|| serde_json::json!({}))
                .as_object_mut()
        {
            params.insert(
                crate::oauth_apps::OAUTH_APP_PARAM.to_string(),
                serde_json::Value::String(app_id),
            );
        }

        let default_for = Self::normalize_default_for(request.default_for.clone());
        let integration_id = request.integration_id.clone().unwrap_or_default();
        self.validate_default_for(&integration_id, &default_for)?;

        // An interactive OAuth (authorization-code) connection is not usable until
        // the consent popup completes and the callback stores tokens + flips it to
        // ACTIVE. Public create cannot seed provider tokens or forge status;
        // client-credentials and non-interactive types start ACTIVE.
        let initial_status = if requires_interactive_oauth(&integration_id) {
            ConnectionStatus::RequiresReconnection
        } else {
            ConnectionStatus::Active
        };

        // A new authorization-code connection is registered with the callback
        // that names no tenant; the redirect URI is recorded on it so later
        // reconnects keep sending the one registered.
        if self.tenantless_oauth_callback && requires_interactive_oauth(&integration_id) {
            let params = request
                .connection_parameters
                .get_or_insert_with(|| serde_json::json!({}));
            if let Some(params) = params.as_object_mut() {
                params.insert(
                    crate::service::oauth::OAUTH_CALLBACK_PARAM.to_string(),
                    serde_json::Value::String(
                        crate::service::oauth::OAUTH_CALLBACK_TENANTLESS.to_string(),
                    ),
                );
            }
        }

        Ok(PreparedCreate {
            request,
            integration_id,
            initial_status,
            default_for,
        })
    }

    /// List connections with optional filters
    pub async fn list_connections(
        &self,
        tenant_id: &str,
        integration_id: Option<String>,
        status: Option<String>,
    ) -> Result<Vec<ConnectionDto>, ServiceError> {
        self.repository
            .list(tenant_id, integration_id.as_deref(), status.as_deref())
            .await
            .map_err(|e| ServiceError::DatabaseError(e.to_string()))
    }

    /// Get a connection by ID
    pub async fn get_connection(
        &self,
        id: &str,
        tenant_id: &str,
    ) -> Result<ConnectionDto, ServiceError> {
        let mut connection = self
            .repository
            .get_by_id(id, tenant_id)
            .await
            .map_err(|e| ServiceError::DatabaseError(e.to_string()))?
            .ok_or_else(|| ServiceError::NotFound("Connection not found".to_string()))?;
        let parameters = self
            .repository
            .get_with_parameters(id, tenant_id)
            .await
            .map_err(|e| ServiceError::DatabaseError(e.to_string()))?
            .and_then(|connection| connection.connection_parameters);
        if let Some(integration_id) = connection.integration_id.as_deref() {
            connection.edit_projection = Some(build_edit_projection(
                integration_id,
                parameters.as_ref(),
                connection.updated_at.clone(),
            ));
            // Grant health is meaningful only for interactive-OAuth types; other
            // types carry no provider authorization to report on.
            if requires_interactive_oauth(integration_id) {
                connection.grant_state = Some(build_grant_state(parameters.as_ref()));
            }
        }
        Ok(connection)
    }

    /// Update a connection. Secrets it enters come sealed
    /// (`request.sealed_secrets`), under the offer [`Self::offer_for_update`]
    /// made for this same request.
    pub async fn update_connection(
        &self,
        id: &str,
        tenant_id: &str,
        request: UpdateConnectionRequest,
    ) -> Result<ConnectionDto, ServiceError> {
        let PreparedUpdate {
            mut request,
            expected_version,
            integration_id,
            old_params,
            mut effective_parameters,
            effective_status,
            default_for,
            authorization_change_requires_reconnect,
            prev_space_id,
            prev_tags,
        } = self.prepare_update(id, tenant_id, request).await?;

        // seal makes the stored value of each secret entered now. One left
        // sealed stays as it is, unless the edit changes where it is sent or
        // how: then it must be entered again.
        let intake = request.sealed_secrets.take();
        if let Some(merged) = effective_parameters.as_ref()
            && let Some(stored) = self
                .sealed
                .admit_parameters(
                    tenant_id,
                    id,
                    &integration_id,
                    merged,
                    Some(&old_params),
                    intake.as_ref(),
                )
                .await
                .map_err(sealing_error)?
        {
            effective_parameters = Some(stored);
        } else if intake.is_some() {
            return Err(ServiceError::ValidationError(
                "the request has an intake envelope and marks no secret as entered".to_string(),
            ));
        }

        // Execute update
        let rows_affected = self
            .repository
            .update(
                id,
                tenant_id,
                &request,
                crate::repository::connections::ConnectionUpdateValues {
                    parameters: effective_parameters.as_ref(),
                    status: effective_status.as_ref(),
                    default_for: default_for.as_deref(),
                },
                &expected_version,
            )
            .await
            .map_err(|e| {
                // Check for unique constraint violation on title
                if e.to_string().contains("uc_connection_data_entity_title") {
                    ServiceError::DuplicateTitle(
                        "Connection with this title already exists".to_string(),
                    )
                } else {
                    ServiceError::DatabaseError(e.to_string())
                }
            })?;

        if rows_affected == 0 {
            return Err(ServiceError::Conflict(
                "Connection changed since it was opened; review the latest version before saving"
                    .to_string(),
            ));
        }

        if authorization_change_requires_reconnect {
            crate::auth::provider_auth::invalidate_connection_token_caches(
                id,
                &integration_id,
                &old_params,
            );
        }
        // A client-credentials token is kept under a key that leaves the
        // secret out, so one minted with the old credentials would outlive
        // the edit. Dropped, the next request mints with the edited ones. A
        // patch that leaves the parameters as they were (compared sealed, so
        // a secret entered again counts as a change) keeps the token.
        if effective_parameters
            .as_ref()
            .is_some_and(|merged| merged != &old_params)
            && crate::auth::provider_auth::is_client_credentials(
                crate::registry::find_connection_type(&integration_id),
            )
        {
            crate::auth::provider_auth::evict_connection_token_caches(id);
        }

        // Fetch and return updated connection
        let updated = self.get_connection(id, tenant_id).await?;
        if let Err(err) = self
            .host_hooks
            .on_connection_changed(
                tenant_id,
                id,
                crate::config::ConnectionChangeKind::Upserted {
                    prev_space_id,
                    prev_tags,
                },
            )
            .await
        {
            tracing::warn!(connection_id = id, tenant_id, error = ?err, "on_connection_changed hook failed after update");
        }
        Ok(updated)
    }

    /// Checks a request to update a connection and merges it with what the
    /// connection holds: everything about the update but its secrets. An
    /// offer and the save it is for both start here, so that they derive the
    /// same from the same request.
    async fn prepare_update(
        &self,
        id: &str,
        tenant_id: &str,
        mut request: UpdateConnectionRequest,
    ) -> Result<PreparedUpdate, ServiceError> {
        // Validation: if title is provided, it should be 1..=60 characters
        if let Some(ref mut title) = request.title {
            let trimmed = title.trim();
            if trimmed.is_empty() {
                return Err(ServiceError::InvalidTitle(
                    "Connection title cannot be empty".to_string(),
                ));
            }
            if trimmed.chars().count() > 60 {
                return Err(ServiceError::InvalidTitle(
                    "Connection title cannot exceed 60 characters".to_string(),
                ));
            }
            *title = trimmed.to_string();
        }

        // Validation: valid_until should be a valid RFC3339 datetime if provided
        if let Some(ref valid_until) = request.valid_until
            && chrono::DateTime::parse_from_rfc3339(valid_until).is_err()
        {
            return Err(ServiceError::ValidationError(
                "valid_until must be a valid RFC3339 datetime".to_string(),
            ));
        }

        // Validation: rate-limit config if one is being set.
        if let Some(ref cfg) = request.rate_limit_config {
            validate_rate_limit_config(cfg)?;
        }

        let default_for = request
            .default_for
            .clone()
            .map(|default_for| Self::normalize_default_for(Some(default_for)));

        // Every public update is optimistic, including title-only updates. Load
        // the current row before any side effect so stale requests fail closed.
        let current_connection = self.get_connection(id, tenant_id).await?;
        if request.version != current_connection.updated_at {
            return Err(ServiceError::Conflict(
                "Connection changed since it was opened; review the latest version before saving"
                    .to_string(),
            ));
        }
        let prev_space_id = current_connection.space_id.clone();
        let prev_tags = current_connection.tags.clone();

        let mut request = request;
        if request.space_id.is_some() || request.tags.is_some() {
            let (resolved_space, resolved_tags) = self
                .host_hooks
                .resolve_space_and_tags(
                    tenant_id,
                    request.space_id.as_deref(),
                    request.tags.as_deref(),
                    false,
                )
                .await
                .map_err(host_hook_error)?;
            if request.space_id.is_some() {
                request.space_id = resolved_space;
            }
            if request.tags.is_some() {
                request.tags = Some(resolved_tags);
            }
        }

        let integration_id = current_connection
            .integration_id
            .clone()
            .unwrap_or_default();

        let expected_version = request.version.clone();

        let old_params = if request.connection_parameter_patch.is_some() {
            self.repository
                .get_with_parameters(id, tenant_id)
                .await
                .map_err(|e| ServiceError::DatabaseError(e.to_string()))?
                .and_then(|c| c.connection_parameters)
                .unwrap_or(serde_json::Value::Null)
        } else {
            serde_json::Value::Null
        };
        // Moving to a platform OAuth app (`set`) or off one (`clear`) is a
        // change of client, handled here rather than as a descriptor field.
        let app_change: Option<Option<String>> = match request.connection_parameter_patch.as_mut() {
            Some(patch) => {
                let set = patch.set.remove(crate::oauth_apps::OAUTH_APP_PARAM);
                let cleared = patch
                    .clear
                    .iter()
                    .position(|name| name == crate::oauth_apps::OAUTH_APP_PARAM)
                    .map(|position| patch.clear.remove(position))
                    .is_some();
                match (set, cleared) {
                    (Some(_), true) => {
                        return Err(ServiceError::ValidationError(
                            "Connection field 'oauth_app' appears in multiple patch operations"
                                .to_string(),
                        ));
                    }
                    (Some(app), false) => Some(Some(requested_app(&app)?)),
                    (None, true) => Some(None),
                    (None, false) => None,
                }
            }
            None => None,
        };
        let old_app = old_params
            .get(crate::oauth_apps::OAUTH_APP_PARAM)
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        let patch_base = if old_app.is_some() {
            with_platform_app_stand_ins(Some(&old_params))
        } else {
            old_params.clone()
        };
        // Where a database password sealed where it was entered may go comes
        // beside it, and is no field of the type's form.
        let mut entered_target = match request.connection_parameter_patch.as_mut() {
            Some(patch) if integration_id == "postgres" => patch
                .set
                .remove(crate::sealed::policy::PG_TARGET_FIELD)
                .map(|target| entered_database_target(&target))
                .transpose()?,
            _ => None,
        };
        // Or the fields it is entered as, over the target the connection has.
        if integration_id == "postgres"
            && let Some(patch) = request.connection_parameter_patch.as_mut()
        {
            let mut entered = serde_json::Map::new();
            if let Some(target) = entered_target.take() {
                entered.insert(crate::sealed::policy::PG_TARGET_FIELD.to_owned(), target);
            }
            for field in PG_TARGET_PARTS {
                if let Some(value) = patch.set.remove(field) {
                    entered.insert(field.to_owned(), value);
                }
            }
            let held = crate::sealed::policy::postgres_target(&old_params);
            fold_postgres_parts(&mut entered, held.as_ref())?;
            entered_target = entered.remove(crate::sealed::policy::PG_TARGET_FIELD);
        }
        if let Some(patch) = request.connection_parameter_patch.as_mut() {
            trim_supplied(
                &integration_id,
                patch.set.iter_mut().chain(patch.write.iter_mut()),
            );
        }
        let touched_parameter_fields: std::collections::HashSet<String> = request
            .connection_parameter_patch
            .as_ref()
            .map(|patch| {
                patch
                    .set
                    .keys()
                    .chain(patch.write.keys())
                    .chain(patch.clear.iter())
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let mut effective_parameters = request
            .connection_parameter_patch
            .as_ref()
            .map(|patch| apply_connection_parameter_patch(&integration_id, &patch_base, patch))
            .transpose()?;

        // Validate the EFFECTIVE (merged) parameters against the type schema — a
        // partial edit (e.g. only `environment`) must still satisfy required fields
        // that live in the preserved existing params.
        if let Some(merged) = effective_parameters.as_mut() {
            keep_sealed_extra_headers(merged, &old_params);
            if let (Some(target), Some(fields)) = (entered_target, merged.as_object_mut()) {
                fields.insert(crate::sealed::policy::PG_TARGET_FIELD.to_string(), target);
            }
        }
        if let Some(merged) = effective_parameters.as_ref() {
            // A secret that stays sealed is the marker the connection holds.
            reject_supplied_markers(merged, Some(&old_params))?;
            validate_connection_parameters(&integration_id, Some(&with_sealed_stand_ins(merged)))?;
        }

        let mut new_app = old_app.clone();
        if let Some(merged) = effective_parameters
            .as_mut()
            .and_then(serde_json::Value::as_object_mut)
        {
            match &app_change {
                Some(Some(app_id)) => {
                    merged.insert(
                        crate::oauth_apps::OAUTH_APP_PARAM.to_string(),
                        serde_json::Value::String(app_id.clone()),
                    );
                    new_app = Some(app_id.clone());
                }
                Some(None) => {
                    merged.remove(crate::oauth_apps::OAUTH_APP_PARAM);
                    new_app = None;
                }
                None => {}
            }
            if new_app.is_some() {
                if touched_parameter_fields.contains("client_id")
                    || touched_parameter_fields.contains("client_secret")
                {
                    return Err(ServiceError::ValidationError(
                        "A connection on a platform OAuth app takes no client ID or secret"
                            .to_string(),
                    ));
                }
                merged.remove("client_id");
                merged.remove("client_secret");
            } else if old_app.is_some()
                && ["client_id", "client_secret"].iter().any(|field| {
                    merged.get(*field).is_none_or(|value| {
                        !crate::sealed::is_entered(value)
                            && value
                                .as_str()
                                .is_none_or(|value| value == PLATFORM_APP_STAND_IN)
                    })
                })
            {
                return Err(ServiceError::ValidationError(
                    "Using your own OAuth app needs its client ID and secret".to_string(),
                ));
            }
        }
        if let (Some(app_id), Some(merged)) = (&new_app, effective_parameters.as_ref()) {
            self.check_platform_app(tenant_id, &integration_id, app_id, merged)?;
        }
        // What the request supplies readable is refused; what the connection
        // already holds is not the request's.
        if let Some(merged) = effective_parameters.as_ref() {
            refuse_readable_secrets(&integration_id, &supplied(merged, &old_params))?;
        }

        if let Some(ref default_for) = default_for {
            self.validate_default_for(&integration_id, default_for)?;
        }

        // Authorization lifecycle is descriptor-owned. Any changed field marked
        // `requires_reauthorization` invalidates captured grants. The token removal
        // and REQUIRES_RECONNECTION status are written atomically with the edit;
        // cache eviction happens only after that guarded write succeeds.
        let authorization_change_requires_reconnect = effective_parameters
            .as_ref()
            .and_then(|merged_params| {
                crate::registry::find_connection_type(&integration_id).map(|meta| {
                    // A different client, platform app or own, cannot refresh
                    // the old one's tokens.
                    old_app != new_app
                        || meta.fields.iter().any(|field| {
                            touched_parameter_fields.contains(field.name)
                                && field.behavior.requires_reauthorization
                                && !holds_the_same(
                                    field,
                                    old_params.get(field.name),
                                    merged_params.get(field.name),
                                )
                        })
                })
            })
            .unwrap_or(false);
        // Sealed tokens the edit leaves sealed for somewhere else are no use
        // either: they go, and the connection needs a new authorization.
        let authorization_change_requires_reconnect = authorization_change_requires_reconnect
            || effective_parameters
                .as_ref()
                .is_some_and(|merged| self.sealed.holds_stale_tokens(&integration_id, merged));
        let effective_status = authorization_change_requires_reconnect
            .then_some(ConnectionStatus::RequiresReconnection);
        if authorization_change_requires_reconnect
            && let Some(obj) = effective_parameters
                .as_mut()
                .and_then(serde_json::Value::as_object_mut)
        {
            obj.remove("access_token");
            obj.remove("refresh_token");
            obj.remove("token_expires_at");
            obj.remove("authorized_at");
            // An authorization waiting for confirmation was for the client
            // being replaced; it goes with the tokens.
            obj.remove(crate::service::oauth::PENDING_OAUTH_PARAM);
        }

        Ok(PreparedUpdate {
            request,
            expected_version,
            integration_id,
            old_params,
            effective_parameters,
            effective_status,
            default_for,
            authorization_change_requires_reconnect,
            prev_space_id,
            prev_tags,
        })
    }

    /// Delete a connection
    pub async fn delete_connection(&self, id: &str, tenant_id: &str) -> Result<(), ServiceError> {
        let prev_placement = self
            .repository
            .get_by_id(id, tenant_id)
            .await
            .ok()
            .flatten()
            .map(|c| (c.space_id, c.tags));

        // Best-effort: revoke the provider-side token before dropping the row so a
        // deleted connection's grant is invalidated upstream, not just forgotten.
        self.try_revoke_oauth(id, tenant_id).await;

        let rows_affected = self
            .repository
            .delete(id, tenant_id)
            .await
            .map_err(|e| ServiceError::DatabaseError(e.to_string()))?;

        if rows_affected == 0 {
            return Err(ServiceError::NotFound("Connection not found".to_string()));
        }

        // The row is gone, so nothing may still resolve auth from its cached tokens.
        // Evicting only after the guarded delete succeeds keeps a failed delete from
        // discarding credentials for a connection that is still live.
        crate::auth::provider_auth::evict_connection_token_caches(id);

        let (space_id, tags) = prev_placement.unwrap_or((None, Vec::new()));
        if let Err(err) = self
            .host_hooks
            .on_connection_changed(
                tenant_id,
                id,
                crate::config::ConnectionChangeKind::Deleted { space_id, tags },
            )
            .await
        {
            tracing::warn!(connection_id = id, tenant_id, error = ?err, "on_connection_changed hook failed after delete");
        }

        Ok(())
    }

    /// Revoke the connection's OAuth token at the provider, if the descriptor declares
    /// a revocation endpoint. Best-effort — failures are logged and never block the
    /// delete (the row is removed regardless).
    async fn try_revoke_oauth(&self, id: &str, tenant_id: &str) {
        let Ok(Some(conn)) = self.repository.get_with_parameters(id, tenant_id).await else {
            return;
        };
        let Some(integration_id) = conn.integration_id.as_deref() else {
            return;
        };
        if crate::registry::find_connection_type(integration_id)
            .and_then(|meta| meta.oauth_config)
            .is_none()
        {
            return;
        }
        // No static-descriptor pre-check here: for params-driven types the
        // revocation endpoint lives in the connection params, and seal's
        // revocation resolves the EFFECTIVE endpoint: a no-op when there is
        // none.
        let params = conn
            .connection_parameters
            .unwrap_or(serde_json::Value::Null);
        // A platform app's sealed client secret, for this request only.
        let params = match crate::oauth_apps::app_for(
            self.oauth_apps.as_deref(),
            tenant_id,
            integration_id,
            &params,
        ) {
            Ok(Some(app)) => self
                .sealed
                .with_app(integration_id, &params, &app)
                .unwrap_or(params),
            _ => params,
        };
        // The tokens are sealed, and seal names one to the provider. A
        // connection that holds none has nothing to revoke.
        if let Err(e) = self
            .sealed
            .revoke_token(tenant_id, id, integration_id, &params)
            .await
        {
            tracing::warn!(connection_id = id, error = %e, "provider token revocation failed on disconnect (continuing)");
        }
    }

    /// List connections whose `integration_id` falls within the given set.
    ///
    /// Callers (typically API handlers) translate an agent id into the
    /// allowed integration ids using the runtime [`AgentCatalog`]; this
    /// service stays agent-agnostic and only filters by integration ids.
    pub async fn list_connections_by_integration_ids(
        &self,
        tenant_id: &str,
        integration_ids: &[String],
        status: Option<String>,
    ) -> Result<Vec<ConnectionDto>, ServiceError> {
        self.repository
            .list_by_operator(tenant_id, integration_ids, status.as_deref())
            .await
            .map_err(|e| ServiceError::DatabaseError(e.to_string()))
    }
}

fn host_hook_error(error: crate::config::ConnectionHostError) -> ServiceError {
    match error {
        crate::config::ConnectionHostError::NotFound(msg) => ServiceError::NotFound(msg),
        crate::config::ConnectionHostError::Invalid(msg) => ServiceError::ValidationError(msg),
        crate::config::ConnectionHostError::Internal(msg) => ServiceError::DatabaseError(msg),
    }
}

#[derive(Debug)]
pub enum ServiceError {
    ValidationError(String),
    InvalidTitle(String),
    UnknownType(String),
    MissingField(String),
    SecretNotSealed(String),
    DuplicateTitle(String),
    NotFound(String),
    Conflict(String),
    /// The offer a request's secrets were sealed under no longer stands. The
    /// caller asks for a new one and seals again.
    StaleOffer(String),
    DatabaseError(String),
}

/// A request to create a connection, checked: everything but its id and its
/// secrets.
struct PreparedCreate {
    request: CreateConnectionRequest,
    integration_id: String,
    initial_status: ConnectionStatus,
    default_for: Vec<String>,
}

/// A request to update a connection, checked and merged with what the
/// connection holds: everything but its secrets.
struct PreparedUpdate {
    request: UpdateConnectionRequest,
    expected_version: String,
    integration_id: String,
    old_params: serde_json::Value,
    effective_parameters: Option<serde_json::Value>,
    effective_status: Option<ConnectionStatus>,
    default_for: Option<Vec<String>>,
    authorization_change_requires_reconnect: bool,
    prev_space_id: Option<String>,
    prev_tags: Vec<String>,
}

#[cfg(test)]
mod tests {
    mod postgres_fields {
        use super::super::*;
        use serde_json::json;

        fn folded(params: serde_json::Value) -> Result<serde_json::Value, ServiceError> {
            let mut params = params.as_object().cloned().unwrap();
            fold_postgres_parts(&mut params, None)?;
            Ok(serde_json::Value::Object(params))
        }

        #[test]
        fn the_fields_become_the_stored_target_and_round_trip() {
            let params = folded(json!({
                "host": "DB.Example.com",
                "port": 6543,
                "database": "sales data",
                "username": "app@acme",
                "sslmode": "require",
                "database_url": "<sealed password>",
            }))
            .unwrap();
            assert_eq!(
                params[crate::sealed::policy::PG_TARGET_FIELD],
                "postgres://app%40acme@db.example.com:6543/sales%20data?sslmode=require"
            );
            assert_eq!(params["database_url"], "<sealed password>");
            for part in PG_TARGET_PARTS {
                assert!(params.get(part).is_none(), "{part} is stored as the target");
            }
            let target = crate::sealed::policy::postgres_target(&params).unwrap();
            assert_eq!(
                serde_json::Value::Object(postgres_parts_of(&target)),
                json!({
                    "host": "db.example.com",
                    "port": 6543,
                    "database": "sales data",
                    "username": "app@acme",
                    "sslmode": "require",
                })
            );
        }

        #[test]
        fn port_and_tls_have_defaults() {
            let params = folded(json!({"host": "db", "database": "app", "username": "u"})).unwrap();
            assert_eq!(
                params[crate::sealed::policy::PG_TARGET_FIELD],
                "postgres://u@db:5432/app"
            );
        }

        #[test]
        fn the_url_and_the_fields_are_not_both_taken() {
            let error = folded(json!({
                "host": "db",
                "database": "app",
                "username": "u",
                "database_target": "postgres://u@db:5432/app",
            }))
            .unwrap_err();
            assert!(matches!(error, ServiceError::ValidationError(m) if m.contains("not both")));
        }

        #[test]
        fn each_error_names_its_field() {
            for (params, field) in [
                (json!({"database": "app", "username": "u"}), "host"),
                (json!({"host": "db", "username": "u"}), "database"),
                (json!({"host": "db", "database": "app"}), "username"),
                (
                    json!({"host": "db", "database": "app", "username": "u", "port": 70000}),
                    "port",
                ),
                (
                    json!({"host": "db", "database": "app", "username": "u", "sslmode": "prefer"}),
                    "sslmode",
                ),
                (
                    json!({"host": "db/x", "database": "app", "username": "u"}),
                    "host",
                ),
            ] {
                let error = folded(params).unwrap_err();
                assert!(
                    matches!(&error, ServiceError::ValidationError(m) if m.starts_with(&format!("{field}: "))),
                    "{field}: {error:?}"
                );
            }
        }

        #[test]
        fn an_edit_of_some_fields_keeps_the_others() {
            let held = crate::sealed::policy::postgres_target(&json!({
                "database_target": "postgres://u@db:5433/app?sslmode=disable"
            }))
            .unwrap();
            let mut params = serde_json::Map::from_iter([("host".to_owned(), json!("db2"))]);
            fold_postgres_parts(&mut params, Some(&held)).unwrap();
            assert_eq!(
                params[crate::sealed::policy::PG_TARGET_FIELD],
                "postgres://u@db2:5433/app?sslmode=disable"
            );
        }

        #[test]
        fn a_connection_made_with_a_url_reads_back_as_fields() {
            let projection = build_edit_projection(
                "postgres",
                Some(&json!({
                    "database_url": "<sealed>",
                    "database_target": "postgres://u@db:5432/app",
                })),
                "v1".into(),
            );
            assert_eq!(projection.values["host"], "db");
            assert_eq!(projection.values["port"], 5432);
            assert_eq!(projection.values["database"], "app");
            assert_eq!(projection.values["username"], "u");
            assert_eq!(projection.values["sslmode"], "verify-full");
            assert!(projection.secret_state["database_url"].configured);
        }

        #[test]
        fn a_url_is_checked_as_the_form_s_fields() {
            let checked = for_the_form(
                "postgres",
                &json!({
                    "database_url": "<sealed>",
                    "database_target": "postgres://u@db:5432/app",
                }),
            );
            assert!(checked.get("database_target").is_none());
            assert_eq!(checked["host"], "db");
        }
    }

    use super::{
        ServiceError, apply_connection_parameter_patch, apply_connection_parameter_patch_to_meta,
        build_edit_projection, build_grant_state, requires_interactive_oauth,
        validate_connection_parameters, validate_create_connection_parameters,
        validate_rate_limit_config, validate_url_field,
    };
    use crate::types::{ConnectionParameterPatch, RateLimitConfigDto, UpdateConnectionRequest};
    use serde_json::json;
    use std::collections::HashMap;

    // ── base-URL validation (F1 creation side) ───────────────────────────────

    fn is_validation_err(r: Result<(), ServiceError>) -> bool {
        matches!(
            r,
            Err(ServiceError::ValidationError(_) | ServiceError::MissingField(_))
        )
    }

    #[test]
    fn public_updates_require_version_and_reject_legacy_parameters() {
        assert!(
            serde_json::from_value::<UpdateConnectionRequest>(json!({ "title": "renamed" }))
                .is_err()
        );
        assert!(
            serde_json::from_value::<UpdateConnectionRequest>(json!({
                "version": "2026-07-12T08:00:00Z",
                "connectionParameters": { "realm_id": "forbidden" }
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<UpdateConnectionRequest>(json!({
                "version": "2026-07-12T08:00:00Z",
                "connectionParameterPatch": {
                    "set": {},
                    "write": {},
                    "clear": []
                }
            }))
            .is_ok()
        );
    }

    #[test]
    fn public_create_enforces_descriptor_access_unknown_fields_and_rust_validation() {
        crate::conformance::examples::register();
        let books = crate::conformance::examples::BOOKS;
        assert!(
            validate_create_connection_parameters(
                books,
                Some(&json!({
                    "client_id": "client",
                    "client_secret": "secret",
                    "environment": "sandbox",
                    "scopes": "accounting"
                }))
            )
            .is_ok()
        );
        for forbidden in [
            json!({
                "client_id": "client", "client_secret": "secret",
                "environment": "sandbox", "scopes": "scope",
                "realm_id": "server-managed"
            }),
            json!({
                "client_id": "client", "client_secret": "secret",
                "environment": "sandbox", "scopes": "scope",
                "access_token": "provider-state"
            }),
        ] {
            assert!(matches!(
                validate_create_connection_parameters(books, Some(&forbidden)),
                Err(ServiceError::ValidationError(_))
            ));
        }
        assert!(matches!(
            validate_create_connection_parameters(
                books,
                Some(&json!({
                    "client_id": "client",
                    "client_secret": "",
                    "environment": "not-an-environment",
                    "scopes": "scope"
                }))
            ),
            Err(ServiceError::ValidationError(_) | ServiceError::MissingField(_))
        ));
        assert!(matches!(
            validate_create_connection_parameters("not_registered", Some(&json!({}))),
            Err(ServiceError::UnknownType(_))
        ));
    }

    #[test]
    fn edit_projection_returns_readable_values_without_secrets() {
        crate::conformance::examples::register();
        let books = crate::conformance::examples::BOOKS;
        let projection = build_edit_projection(
            books,
            Some(&json!({
                "client_id": "client-id",
                "client_secret": "never-return-me",
                "environment": "production",
                "realm_id": "12345",
                "access_token": "server-only-token"
            })),
            "2026-07-12T08:00:00Z".to_string(),
        );

        assert_eq!(projection.values["client_id"], "client-id");
        assert_eq!(projection.values["environment"], "production");
        assert_eq!(projection.values["realm_id"], "12345");
        assert!(projection.values.get("client_secret").is_none());
        assert!(projection.values.get("access_token").is_none());
        assert!(projection.secret_state["client_secret"].configured);
        assert_eq!(projection.version, "2026-07-12T08:00:00Z");
    }

    #[test]
    fn grant_state_reports_token_health_without_values() {
        let authorized = build_grant_state(Some(&json!({
            "access_token": "server-only-token",
            "refresh_token": "server-only-refresh",
            "token_expires_at": "2026-07-12T09:00:00Z",
            "authorized_at": "2026-07-12T08:00:00Z"
        })));
        assert!(authorized.has_access_token);
        assert!(authorized.has_refresh_token);
        assert_eq!(
            authorized.token_expires_at.as_deref(),
            Some("2026-07-12T09:00:00Z")
        );
        assert_eq!(
            authorized.authorized_at.as_deref(),
            Some("2026-07-12T08:00:00Z")
        );

        // A never-authorized (or reset) connection carries no tokens.
        let never = build_grant_state(Some(&json!({
            "client_id": "id",
            "access_token": ""
        })));
        assert!(!never.has_access_token);
        assert!(!never.has_refresh_token);
        assert!(never.token_expires_at.is_none());
        assert!(never.authorized_at.is_none());
    }

    #[test]
    fn removed_legacy_connections_cannot_be_created_or_patched() {
        assert!(crate::registry::find_connection_type("removed_legacy_type").is_none());
        let error = validate_create_connection_parameters("removed_legacy_type", Some(&json!({})))
            .expect_err("removed connection type must reject creation");
        assert!(
            matches!(error, ServiceError::UnknownType(message) if message.contains("Unknown connection type"))
        );
        let projection = build_edit_projection(
            "removed_legacy_type",
            Some(&json!({"password": "legacy"})),
            "v1".into(),
        );
        assert_eq!(projection.values, json!({}));
        assert!(projection.secret_state.is_empty());
        let patch = serde_json::from_value(json!({"set": {"host": "example.com"}})).unwrap();
        let error = apply_connection_parameter_patch("removed_legacy_type", &json!({}), &patch)
            .expect_err("removed type must reject parameter patches");
        assert!(
            matches!(error, ServiceError::ValidationError(message) if message.contains("Unknown connection type"))
        );
    }

    #[test]
    fn every_registered_connection_descriptor_produces_a_valid_form() {
        for meta in crate::registry::get_all_connection_types() {
            let definition = runtara_dsl::form::connection_form_definition(meta);
            let issues = runtara_dsl::form::validate_form_definition(&definition);
            assert!(issues.is_empty(), "{}: {issues:?}", meta.integration_id);
        }
    }

    #[test]
    fn connection_forms_preserve_declaration_order_and_authored_sections() {
        let generic = crate::registry::find_connection_type("http_oauth2_authorization_code")
            .expect("generic authorization-code descriptor");
        let generic_form = runtara_dsl::form::connection_form_definition(generic);
        assert!(
            generic_form.fields["client_id"].schema.order
                < generic_form.fields["client_secret"].schema.order
        );

        let mcp = crate::registry::find_connection_type("mcp").expect("MCP descriptor");
        let mcp_form = runtara_dsl::form::connection_form_definition(mcp);
        let advanced = mcp_form
            .sections
            .iter()
            .find(|section| section.id == "advanced")
            .expect("authored advanced section");
        assert_eq!(advanced.label, "Advanced settings");
        assert!(advanced.advanced);
        assert_eq!(
            mcp_form.fields["extra_headers"].section.as_deref(),
            Some("advanced")
        );
        assert_eq!(
            mcp_form.fields["tool_hints"].section.as_deref(),
            Some("advanced")
        );
    }

    #[test]
    fn generic_oauth_token_auth_renders_as_select() {
        for integration in [
            "http_oauth2_authorization_code",
            "http_oauth2_client_credentials",
        ] {
            let meta = crate::registry::find_connection_type(integration)
                .unwrap_or_else(|| panic!("{integration} descriptor"));
            let form = runtara_dsl::form::connection_form_definition(meta);
            let token_auth = &form.fields["token_auth"];
            // enum_values drive both the select control and value validation.
            let values: Vec<&str> = token_auth
                .schema
                .enum_values
                .as_ref()
                .unwrap_or_else(|| panic!("{integration} token_auth enum_values missing"))
                .iter()
                .filter_map(|v| v.as_str())
                .collect();
            assert_eq!(values, ["form_body", "basic"], "{integration}");
            assert!(
                matches!(
                    token_auth.control.as_ref().map(|c| &c.kind),
                    Some(runtara_dsl::form::ControlKind::Select)
                ),
                "{integration} token_auth should render as a Select"
            );
        }
    }

    #[test]
    fn explicit_patch_preserves_untouched_secrets_and_rejects_read_fields() {
        crate::conformance::examples::register();
        let books = crate::conformance::examples::BOOKS;
        let existing = json!({
            "client_id": "client",
            "client_secret": "old-secret",
            "environment": "production",
            "realm_id": "managed",
            "scopes": "accounting",
            "access_token": "server-captured"
        });
        let patch = ConnectionParameterPatch {
            set: HashMap::from([("environment".to_string(), json!("sandbox"))]),
            write: HashMap::new(),
            clear: Vec::new(),
        };
        let merged = apply_connection_parameter_patch(books, &existing, &patch).unwrap();
        assert_eq!(merged["environment"], "sandbox");
        assert_eq!(merged["client_secret"], "old-secret");
        assert_eq!(merged["access_token"], "server-captured");

        let read_patch = ConnectionParameterPatch {
            set: HashMap::from([("realm_id".to_string(), json!("hijack"))]),
            write: HashMap::new(),
            clear: Vec::new(),
        };
        assert!(matches!(
            apply_connection_parameter_patch(books, &existing, &read_patch),
            Err(ServiceError::ValidationError(_))
        ));
    }

    #[test]
    fn explicit_patch_replaces_and_clears_only_authorized_secrets() {
        crate::conformance::examples::register();
        let books = crate::conformance::examples::BOOKS;
        let replaced = apply_connection_parameter_patch(
            "mcp",
            &json!({
                "url": "https://mcp.example.com",
                "auth_mode": "bearer",
                "bearer_token": "old"
            }),
            &ConnectionParameterPatch {
                set: HashMap::new(),
                write: HashMap::from([("bearer_token".to_string(), json!("new"))]),
                clear: Vec::new(),
            },
        )
        .unwrap();
        assert_eq!(replaced["bearer_token"], "new");

        let cleared = apply_connection_parameter_patch(
            "mcp",
            &json!({
                "url": "https://mcp.example.com",
                "auth_mode": "none",
                "bearer_token": "old"
            }),
            &ConnectionParameterPatch {
                set: HashMap::new(),
                write: HashMap::new(),
                clear: vec!["bearer_token".to_string()],
            },
        )
        .unwrap();
        assert!(cleared.get("bearer_token").is_none());

        let forbidden = apply_connection_parameter_patch(
            books,
            &json!({
                "client_id": "client",
                "client_secret": "secret",
                "environment": "sandbox",
                "scopes": "accounting"
            }),
            &ConnectionParameterPatch {
                set: HashMap::new(),
                write: HashMap::new(),
                clear: vec!["client_secret".to_string()],
            },
        );
        assert!(matches!(forbidden, Err(ServiceError::ValidationError(_))));
    }

    #[test]
    fn write_only_non_secret_values_remain_typed_and_are_never_set_as_secrets() {
        use runtara_dsl::agent_meta::{
            ConnectionFieldBehavior, ConnectionFieldConditions, ConnectionFieldMeta,
            ConnectionTypeMeta,
        };
        static FIELDS: &[ConnectionFieldMeta] = &[ConnectionFieldMeta {
            name: "one_time_number",
            type_name: "u32",
            is_optional: false,
            display_name: Some("One-time number"),
            summary: None,
            description: None,
            placeholder: None,
            order: 0,
            default_value: None,
            is_secret: false,
            trims: false,
            enum_values: None,
            is_url: false,
            is_required: false,
            control: None,
            section: None,
            access: runtara_dsl::form::FieldAccessMode::Write,
            conditions: ConnectionFieldConditions {
                visible: None,
                enabled: None,
                required: None,
            },
            behavior: ConnectionFieldBehavior {
                clearable: false,
                requires_reauthorization: false,
            },
        }];
        static META: ConnectionTypeMeta = ConnectionTypeMeta {
            integration_id: "write_only_fixture",
            display_name: "Write-only fixture",
            summary: None,
            description: None,
            category: None,
            service_id: None,
            auth_type: None,
            fields: FIELDS,
            sections: &[],
            oauth_config: None,
            named_endpoints: &[],
        };
        let patch = ConnectionParameterPatch {
            set: HashMap::new(),
            write: HashMap::from([("one_time_number".to_string(), json!(42))]),
            clear: Vec::new(),
        };
        let merged = apply_connection_parameter_patch_to_meta(&META, &json!({}), &patch).unwrap();
        assert_eq!(merged["one_time_number"], 42);

        let invalid_set = ConnectionParameterPatch {
            set: HashMap::from([("one_time_number".to_string(), json!(7))]),
            write: HashMap::new(),
            clear: Vec::new(),
        };
        assert!(matches!(
            apply_connection_parameter_patch_to_meta(&META, &json!({}), &invalid_set),
            Err(ServiceError::ValidationError(_))
        ));
    }

    #[test]
    fn connection_field_behaviors_have_valid_domain_combinations() {
        for meta in crate::registry::get_all_connection_types() {
            for field in meta.fields {
                if field.behavior.clearable {
                    assert!(field.is_secret, "{}.{}", meta.integration_id, field.name);
                    assert_eq!(
                        field.access,
                        runtara_dsl::form::FieldAccessMode::Write,
                        "{}.{}",
                        meta.integration_id,
                        field.name
                    );
                }
                if field.behavior.requires_reauthorization {
                    assert!(
                        requires_interactive_oauth(meta.integration_id),
                        "{}.{}",
                        meta.integration_id,
                        field.name
                    );
                    assert_ne!(
                        field.access,
                        runtara_dsl::form::FieldAccessMode::Read,
                        "{}.{}",
                        meta.integration_id,
                        field.name
                    );
                }
            }
        }
    }

    #[test]
    fn url_field_rejects_private_literal_ip_hosts() {
        // SSRF rule B: private/internal IP literals rejected even over https.
        for bad in [
            "https://169.254.169.254/latest",
            "https://10.0.0.5/token",
            "https://127.0.0.1/token",
            "https://[::1]/token",
        ] {
            assert!(
                validate_url_field("Token URL", Some(bad), true, true).is_err(),
                "{bad} must be rejected"
            );
        }
        // Public literals + hostnames pass (hostname privacy enforced at connect time).
        assert!(
            validate_url_field("Token URL", Some("https://93.184.216.34/t"), true, true).is_ok()
        );
        assert!(
            validate_url_field("Token URL", Some("https://auth.example.com/t"), true, true).is_ok()
        );
    }

    #[test]
    fn url_field_requires_present_https() {
        assert!(is_validation_err(validate_url_field(
            "Base URL", None, true, true
        )));
        assert!(is_validation_err(validate_url_field(
            "Base URL",
            Some("   "),
            true,
            true
        )));
        assert!(is_validation_err(validate_url_field(
            "Base URL",
            Some(""),
            true,
            true
        )));
        assert!(is_validation_err(validate_url_field(
            "Base URL",
            Some("http://api.example.com"),
            true,
            true
        )));
        assert!(is_validation_err(validate_url_field(
            "Base URL",
            Some("ftp://x"),
            true,
            true
        )));
        assert!(is_validation_err(validate_url_field(
            "Base URL",
            Some("not a url"),
            true,
            true
        )));
        assert!(is_validation_err(validate_url_field(
            "Base URL",
            Some("/v2/foo"),
            true,
            true
        )));
        assert!(is_validation_err(validate_url_field(
            "Base URL",
            Some("https://"),
            true,
            true
        )));
        // Valid https passes.
        assert!(
            validate_url_field("Base URL", Some("https://api.example.com/v2"), true, true).is_ok()
        );
        // Optional + absent is fine; is_url only validates format when present.
        assert!(validate_url_field("Base URL", None, false, true).is_ok());
    }

    #[test]
    fn connection_params_enforce_http_type_base_url() {
        // Real meta drives this: proves the schema flag is emitted for http_bearer.
        assert!(is_validation_err(validate_connection_parameters(
            "http_bearer",
            Some(&json!({"token": "secret"}))
        )));
        assert!(
            validate_connection_parameters(
                "http_bearer",
                Some(&json!({"token": "secret", "base_url": "https://api.example.com"}))
            )
            .is_ok()
        );
        // http_api_key too.
        assert!(is_validation_err(validate_connection_parameters(
            "http_api_key",
            Some(&json!({"api_key": "k", "base_url": ""}))
        )));
        assert!(
            validate_connection_parameters(
                "http_api_key",
                Some(&json!({"api_key": "k", "base_url": "https://api.example.com"}))
            )
            .is_ok()
        );
    }

    #[test]
    fn http_mtls_requires_strict_https_and_redacts_invalid_pem() {
        let invalid_pem = json!({
            "base_url": "https://api.example.com",
            "client_certificate_pem": "certificate-sentinel",
            "client_private_key_pem": "private-key-sentinel",
        });
        let error = validate_connection_parameters("http_mtls", Some(&invalid_pem))
            .expect_err("malformed mTLS PEM must be rejected at save time");
        let ServiceError::ValidationError(message) = error else {
            panic!("expected parameter validation error");
        };
        assert!(message.contains("Invalid HTTP mTLS configuration"));
        assert!(!message.contains("certificate-sentinel"));
        assert!(!message.contains("private-key-sentinel"));

        for invalid_base in [
            "http://api.example.com",
            "https://user:password@api.example.com",
            "https://api.example.com?token=not-allowed",
        ] {
            let params = json!({
                "base_url": invalid_base,
                "client_certificate_pem": "certificate-sentinel",
                "client_private_key_pem": "private-key-sentinel",
            });
            assert!(
                is_validation_err(validate_connection_parameters("http_mtls", Some(&params))),
                "{invalid_base} must be rejected"
            );
        }
    }

    #[test]
    fn http_mtls_edit_projection_never_returns_pem_values() {
        let projection = build_edit_projection(
            "http_mtls",
            Some(&json!({
                "base_url": "https://api.example.com",
                "client_certificate_pem": "certificate-sentinel",
                "client_private_key_pem": "private-key-sentinel",
                "server_ca_pem": "ca-sentinel",
            })),
            "version".to_string(),
        );

        assert_eq!(
            projection.values,
            json!({"base_url": "https://api.example.com"})
        );
        assert!(projection.secret_state["client_certificate_pem"].configured);
        assert!(!projection.secret_state["client_certificate_pem"].clearable);
        assert!(projection.secret_state["client_private_key_pem"].configured);
        assert!(!projection.secret_state["client_private_key_pem"].clearable);
        assert!(projection.secret_state["server_ca_pem"].configured);
        assert!(projection.secret_state["server_ca_pem"].clearable);
        let projection_text = serde_json::to_string(&projection.values).expect("projection JSON");
        assert!(!projection_text.contains("sentinel"));
    }

    #[test]
    fn connection_params_enforce_microsoft_entra_urls() {
        // Regression: microsoft_entra_client_credentials.base_url / authority_host
        // must be is_url-validated at save time (https + rule-B private-literal
        // rejection), matching the generic http_oauth2 types — an IP-literal host
        // slips past the connect-time DNS guard, so it must be caught here.
        let ok = json!({
            "client_id": "c", "client_secret": "s",
            "scope": "https://graph.microsoft.com/.default",
            "base_url": "https://graph.microsoft.com/v1.0",
            "authority_host": "https://login.microsoftonline.com"
        });
        assert!(
            validate_connection_parameters("microsoft_entra_client_credentials", Some(&ok)).is_ok()
        );

        // base_url required + must be https.
        let mut bad = ok.clone();
        bad["base_url"] = json!("");
        assert!(is_validation_err(validate_connection_parameters(
            "microsoft_entra_client_credentials",
            Some(&bad)
        )));

        // authority_host pointed at a private/loopback IP literal → SSRF vector, rejected.
        let mut ssrf = ok.clone();
        ssrf["authority_host"] = json!("http://127.0.0.1:9999");
        assert!(is_validation_err(validate_connection_parameters(
            "microsoft_entra_client_credentials",
            Some(&ssrf)
        )));

        // link-local (IMDS) authority_host → rejected.
        let mut imds = ok.clone();
        imds["authority_host"] = json!("http://169.254.169.254");
        assert!(is_validation_err(validate_connection_parameters(
            "microsoft_entra_client_credentials",
            Some(&imds)
        )));
    }

    #[test]
    fn interactive_oauth_detection_gates_on_oauth_config() {
        // Authorization-code types (interactive consent) → true.
        crate::conformance::examples::register();
        assert!(requires_interactive_oauth(
            crate::conformance::examples::BOOKS
        ));
        assert!(requires_interactive_oauth("http_oauth2_authorization_code"));
        // Client-credentials OAuth (empty auth_url, mints its own token) → false.
        assert!(!requires_interactive_oauth(
            "http_oauth2_client_credentials"
        ));
        // Non-OAuth types (no oauth_config) → false.
        assert!(!requires_interactive_oauth("http_bearer"));
        assert!(!requires_interactive_oauth("totally_unknown"));
    }

    #[test]
    fn connection_params_noop_for_unflagged_and_unknown_types() {
        // Types with a derived base URL (not flagged) are unaffected even w/o base_url.
        assert!(
            validate_connection_parameters("openai_api_key", Some(&json!({"api_key": "sk-x"})))
                .is_ok()
        );
        // Unknown integration_id → no meta → no-op.
        assert!(validate_connection_parameters("totally_unknown", Some(&json!({}))).is_ok());
    }

    #[test]
    fn declared_connection_params_validate_their_values() {
        crate::conformance::examples::register();
        let helpdesk = crate::conformance::examples::HELPDESK;
        assert!(
            validate_connection_parameters(
                helpdesk,
                Some(&json!({"subdomain": "acme", "api_key": "placeholder"}))
            )
            .is_ok()
        );
        assert!(is_validation_err(validate_connection_parameters(
            helpdesk,
            Some(&json!({"subdomain": "acme.elsewhere.example", "api_key": "placeholder"}))
        )));
    }

    fn valid() -> RateLimitConfigDto {
        RateLimitConfigDto {
            requests_per_second: 5,
            burst_size: 10,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60_000,
        }
    }

    fn assert_rejected(cfg: &RateLimitConfigDto) {
        assert!(
            matches!(
                validate_rate_limit_config(cfg),
                Err(ServiceError::ValidationError(_))
            ),
            "expected a ValidationError"
        );
    }

    #[test]
    fn accepts_a_sane_config() {
        assert!(validate_rate_limit_config(&valid()).is_ok());
    }

    #[test]
    fn accepts_burst_equal_to_rate() {
        let mut cfg = valid();
        cfg.requests_per_second = 10;
        cfg.burst_size = 10;
        assert!(validate_rate_limit_config(&cfg).is_ok());
    }

    #[test]
    fn rejects_zero_requests_per_second() {
        let mut cfg = valid();
        cfg.requests_per_second = 0;
        assert_rejected(&cfg);
    }

    #[test]
    fn rejects_zero_burst_size() {
        let mut cfg = valid();
        cfg.burst_size = 0;
        assert_rejected(&cfg);
    }

    #[test]
    fn rejects_burst_smaller_than_rate() {
        let mut cfg = valid();
        cfg.requests_per_second = 10;
        cfg.burst_size = 5;
        assert_rejected(&cfg);
    }

    #[test]
    fn rejects_absurd_max_retries() {
        let mut cfg = valid();
        cfg.max_retries = 1_000;
        assert_rejected(&cfg);
    }

    #[test]
    fn rejects_absurd_max_wait_ms() {
        let mut cfg = valid();
        cfg.max_wait_ms = 7_200_000;
        assert_rejected(&cfg);
    }

    #[tokio::test]
    async fn prepare_create_trims_title_and_enforces_trimmed_bounds() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://user:pass@127.0.0.1:5432/nonexistent")
            .unwrap();
        let repo = std::sync::Arc::new(crate::repository::connections::ConnectionRepository::new(
            pool,
        ));
        let compat = std::sync::Arc::new(
            crate::integration_compatibility::IntegrationCompatibility::new(HashMap::new()),
        );
        let seal_client = crate::sealed::mode::SealMode::Unix {
            sockets: vec![std::path::PathBuf::from("/tmp/seal-unused-test.sock")],
        }
        .client()
        .unwrap()
        .unwrap();
        let sealed = std::sync::Arc::new(crate::sealed::SealedCredentials::remote(
            seal_client,
            crate::sealed::Allowances::default(),
        ));
        let svc = super::ConnectionService::new(repo, compat, sealed);

        let req = crate::types::CreateConnectionRequest {
            title: "  Orders API  ".to_string(),
            connection_subtype: None,
            connection_parameters: Some(json!({ "api_key": { "$entered": true } })),
            integration_id: Some("openai_api_key".to_string()),
            rate_limit_config: None,
            valid_until: None,
            default_for: None,
            connection_id: None,
            sealed_secrets: None,
            space_id: None,
            tags: None,
        };
        let prepared = svc.prepare_create(req, "acme").await.unwrap();
        assert_eq!(prepared.request.title, "Orders API");

        let req_60 = crate::types::CreateConnectionRequest {
            title: format!("  {}  ", "a".repeat(60)),
            connection_subtype: None,
            connection_parameters: Some(json!({ "api_key": { "$entered": true } })),
            integration_id: Some("openai_api_key".to_string()),
            rate_limit_config: None,
            valid_until: None,
            default_for: None,
            connection_id: None,
            sealed_secrets: None,
            space_id: None,
            tags: None,
        };
        let prepared_60 = svc.prepare_create(req_60, "acme").await.unwrap();
        assert_eq!(prepared_60.request.title.len(), 60);
    }

    #[test]
    fn http_api_key_create_validation_edit_projection_and_mode_switching() {
        // Legacy header payload (send_in omitted) passes create validation.
        assert!(
            validate_create_connection_parameters(
                "http_api_key",
                Some(&json!({
                    "api_key": "secret",
                    "base_url": "https://api.example.com"
                }))
            )
            .is_ok()
        );

        // Explicit header mode passes.
        assert!(
            validate_create_connection_parameters(
                "http_api_key",
                Some(&json!({
                    "api_key": "secret",
                    "send_in": "header",
                    "header_name": "X-Custom",
                    "base_url": "https://api.example.com"
                }))
            )
            .is_ok()
        );

        // Query mode with valid query_param passes.
        assert!(
            validate_create_connection_parameters(
                "http_api_key",
                Some(&json!({
                    "api_key": "secret",
                    "send_in": "query",
                    "query_param": "api_key",
                    "base_url": "https://api.example.com"
                }))
            )
            .is_ok()
        );

        // Query mode missing query_param returns MissingField.
        let missing = validate_create_connection_parameters(
            "http_api_key",
            Some(&json!({
                "api_key": "secret",
                "send_in": "query",
                "base_url": "https://api.example.com"
            })),
        )
        .unwrap_err();
        assert!(
            matches!(missing, ServiceError::MissingField(_)),
            "expected MissingField, got {missing:?}"
        );

        // Direct validate_connection_parameters also returns MissingField for missing query_param.
        let missing_direct = validate_connection_parameters(
            "http_api_key",
            Some(&json!({
                "api_key": "secret",
                "send_in": "query",
                "base_url": "https://api.example.com"
            })),
        )
        .unwrap_err();
        assert!(
            matches!(missing_direct, ServiceError::MissingField(_)),
            "expected MissingField, got {missing_direct:?}"
        );

        // Query mode invalid query_param returns ValidationError.
        let invalid_param = validate_create_connection_parameters(
            "http_api_key",
            Some(&json!({
                "api_key": "secret",
                "send_in": "query",
                "query_param": "bad=name",
                "base_url": "https://api.example.com"
            })),
        )
        .unwrap_err();
        assert!(
            matches!(invalid_param, ServiceError::ValidationError(_)),
            "expected ValidationError, got {invalid_param:?}"
        );

        // Legacy row without send_in projects send_in: "header".
        let legacy_projection = build_edit_projection(
            "http_api_key",
            Some(&json!({
                "api_key": "secret",
                "header_name": "X-API-Key",
                "base_url": "https://api.example.com"
            })),
            "v1".to_string(),
        );
        assert_eq!(legacy_projection.values["send_in"], "header");
        assert_eq!(legacy_projection.values["header_name"], "X-API-Key");

        // Query row preserves send_in: "query" and query_param.
        let query_projection = build_edit_projection(
            "http_api_key",
            Some(&json!({
                "api_key": "secret",
                "send_in": "query",
                "query_param": "appid",
                "base_url": "https://api.example.com"
            })),
            "v2".to_string(),
        );
        assert_eq!(query_projection.values["send_in"], "query");
        assert_eq!(query_projection.values["query_param"], "appid");

        // Switching header -> query via parameter patch succeeds even with
        // leftover header_name / value_format in the stored row.
        let existing_header = json!({
            "api_key": "secret",
            "header_name": "X-API-Key",
            "value_format": "Token {}",
            "base_url": "https://api.example.com"
        });
        let patch_to_query = ConnectionParameterPatch {
            set: [
                ("send_in".to_string(), json!("query")),
                ("query_param".to_string(), json!("token")),
            ]
            .into_iter()
            .collect(),
            write: [("api_key".to_string(), json!("new-secret"))]
                .into_iter()
                .collect(),
            clear: Vec::new(),
        };
        let patched_query =
            apply_connection_parameter_patch("http_api_key", &existing_header, &patch_to_query)
                .expect("header -> query patch succeeds");
        assert_eq!(patched_query["send_in"], "query");
        assert_eq!(patched_query["query_param"], "token");
        validate_connection_parameters("http_api_key", Some(&patched_query)).unwrap();

        // Switching query -> header via parameter patch succeeds even with
        // leftover query_param in the stored row.
        let patch_to_header = ConnectionParameterPatch {
            set: [("send_in".to_string(), json!("header"))]
                .into_iter()
                .collect(),
            write: [("api_key".to_string(), json!("newer-secret"))]
                .into_iter()
                .collect(),
            clear: Vec::new(),
        };
        let patched_header =
            apply_connection_parameter_patch("http_api_key", &patched_query, &patch_to_header)
                .expect("query -> header patch succeeds");
        assert_eq!(patched_header["send_in"], "header");
        validate_connection_parameters("http_api_key", Some(&patched_header)).unwrap();
    }
}

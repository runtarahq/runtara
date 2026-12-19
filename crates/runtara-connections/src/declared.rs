// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Connection types declared whole, registered at boot.
//!
//! A [`DeclaredConnectionType`] arrives with the server's component release
//! (`runtara_connection_<id>.meta.json`). [`register`] checks and keeps the
//! release's declarations; from then on [`crate::registry`] finds them as it
//! finds compiled types, and the places that hold a compiled type's own code
//! (its base URL and headers, its token request, its seal policy, its
//! request allow-list, its rate limit, its webhook check) read the
//! declaration instead.
//!
//! The registry is process-wide, like the compiled one: the release is fixed
//! for the life of a server process.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use runtara_dsl::agent_meta::{
    ConnectionAuthType, ConnectionCategory, ConnectionFieldMeta, ConnectionSectionMeta,
    ConnectionTypeMeta, ExtraCallbackParam, NamedEndpoint, OAuthConfig, TokenEndpointAuth,
};
use runtara_dsl::declared_connection::{
    DeclaredConnectionType, DeclaredTokenAuth, Env, TokenBodyKind,
};
use serde_json::Value;

use crate::auth::provider_auth::{NamedEndpointError, NamedEndpointResolution};
use crate::auth::token_cache::{self, DeferredAuth, TokenRequestBody};
use crate::types::RateLimitConfigDto;
use crate::webhooks::WebhookCheck;

/// A registered declared type.
#[derive(Debug)]
pub struct DeclaredType {
    pub declaration: &'static DeclaredConnectionType,
    /// Its descriptor, as a compiled type has one.
    pub meta: &'static ConnectionTypeMeta,
    pub webhook: Option<WebhookCheck>,
    /// Its synthetic secrets, as [`crate::sealed::policy::synthetic_secrets`]
    /// gives them.
    pub synthetic: &'static [(&'static str, &'static str, &'static str)],
    /// The component holding its hooks, if it has any: its digest in the
    /// artifact store (the engine's), or its file (a process that only
    /// describes types).
    pub component: Option<String>,
}

static REGISTRY: RwLock<Vec<Arc<DeclaredType>>> = RwLock::new(Vec::new());

/// A declaration to register, with the component its hooks are in.
#[derive(Debug, Clone)]
pub struct Registration {
    pub declaration: DeclaredConnectionType,
    pub component: Option<String>,
}

/// Replace the registered declared types. All or nothing: on any invalid
/// declaration nothing changes and the error names it. Refused: a
/// declaration that does not validate; an id a compiled type or an agent's
/// derived type already has; one id declared twice; a type with hooks and no
/// component, or a component and no hooks.
pub fn register(registrations: Vec<Registration>) -> Result<usize, String> {
    let mut built: Vec<DeclaredType> = Vec::new();
    for Registration {
        declaration,
        component,
    } in registrations
    {
        declaration.validate()?;
        let id = declaration.integration_id.clone();
        if crate::registry::find_compiled_connection_type(&id).is_some() {
            return Err(format!(
                "connection type `{id}` is already a built-in connection type"
            ));
        }
        if crate::derived::find(&id).is_some() {
            return Err(format!(
                "connection type `{id}` is already declared by an agent"
            ));
        }
        if built.iter().any(|t| t.declaration.integration_id == id) {
            return Err(format!("connection type `{id}` is declared twice"));
        }
        let hooked = declaration
            .hooks
            .as_ref()
            .is_some_and(|hooks| hooks.after_authorization || hooks.check_callback);
        match (hooked, &component) {
            (true, None) => {
                return Err(format!(
                    "connection type `{id}` declares hooks and ships no component"
                ));
            }
            (false, Some(_)) => {
                return Err(format!(
                    "connection type `{id}` ships a component and declares no hooks"
                ));
            }
            _ => {}
        }
        let webhook = match &declaration.webhook {
            Some(check) => Some(
                serde_json::from_value::<WebhookCheck>(check.clone())
                    .map_err(|e| format!("connection type `{id}`: webhook: {e}"))?,
            ),
            None => None,
        };
        if let Some(check) = &webhook
            && !declaration.secrets.iter().any(|secret| {
                secret.field == check.secret_field
                    && matches!(
                        secret.usage,
                        runtara_dsl::declared_connection::SecretUsage::Verify
                            | runtara_dsl::declared_connection::SecretUsage::VerifyToken
                    )
            })
        {
            return Err(format!(
                "connection type `{id}`: its webhook check's secret `{}` is not one that verifies",
                check.secret_field
            ));
        }
        let declaration: &'static DeclaredConnectionType = Box::leak(Box::new(declaration));
        let synthetic: Vec<(&'static str, &'static str, &'static str)> = declaration
            .secrets
            .iter()
            .filter_map(|secret| {
                let synthetic = secret.synthetic.as_ref()?;
                Some((
                    secret.field.as_str(),
                    synthetic.with.as_str(),
                    synthetic.value.as_str(),
                ))
            })
            .collect();
        built.push(DeclaredType {
            meta: materialize(declaration),
            declaration,
            webhook,
            synthetic: Box::leak(synthetic.into_boxed_slice()),
            component,
        });
    }
    let count = built.len();
    *REGISTRY.write().unwrap_or_else(|e| e.into_inner()) =
        built.into_iter().map(Arc::new).collect();
    Ok(count)
}

/// Every registered declared type.
pub fn all() -> Vec<Arc<DeclaredType>> {
    REGISTRY.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The declared type `integration_id`, if one is registered.
pub fn find(integration_id: &str) -> Option<Arc<DeclaredType>> {
    REGISTRY
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|t| t.declaration.integration_id == integration_id)
        .cloned()
}

/// The descriptor of `declaration`. Leaked once per registration:
/// descriptors are `&'static` throughout.
fn materialize(declaration: &'static DeclaredConnectionType) -> &'static ConnectionTypeMeta {
    let fields: Vec<ConnectionFieldMeta> = declaration
        .fields
        .iter()
        .enumerate()
        .map(|(order, field)| ConnectionFieldMeta {
            name: field.name.as_str(),
            type_name: field.type_name.as_str(),
            is_optional: field.optional,
            display_name: field.display_name.as_deref(),
            summary: field.summary.as_deref(),
            description: field.description.as_deref(),
            placeholder: field.placeholder.as_deref(),
            order: order as i32,
            default_value: field.default.as_deref(),
            is_secret: field.secret,
            trims: field.trim,
            enum_values: field.enum_values.as_ref().map(|values| {
                let values: Vec<&'static str> = values.iter().map(String::as_str).collect();
                &*Box::leak(values.into_boxed_slice())
            }),
            is_url: field.url,
            is_required: field.required,
            control: None,
            section: field.section.as_deref(),
            access: field.access.unwrap_or_default(),
            conditions: Default::default(),
            behavior: runtara_dsl::agent_meta::ConnectionFieldBehavior {
                clearable: field.clearable,
                requires_reauthorization: field.requires_reauthorization,
            },
        })
        .collect();
    let sections: Vec<ConnectionSectionMeta> = declaration
        .sections
        .iter()
        .map(|section| ConnectionSectionMeta {
            id: section.id.as_str(),
            label: section.label.as_deref(),
            description: section.description.as_deref(),
            order: section.order,
            advanced: section.advanced,
        })
        .collect();
    let oauth_config = declaration.oauth.as_ref().map(|oauth| {
        let callback: Vec<ExtraCallbackParam> = oauth
            .extra_callback_params
            .iter()
            .map(|param| ExtraCallbackParam {
                query_name: param.query_name.as_str(),
                param_name: param.field.as_str(),
                required: param.required,
            })
            .collect();
        let reauth: Vec<&'static str> = oauth
            .reauth_on_error_codes
            .iter()
            .map(String::as_str)
            .collect();
        // The URLs are templates, read through `declared`. Each is also
        // shown as a connection with no parameters renders it (its
        // defaults), as a compiled type shows its own.
        let defaults = declaration.evaluate(&Value::Object(Default::default()));
        let literal = |template: &'static str| -> &'static str {
            if !template.contains('{') {
                return template;
            }
            match declaration.render_url(template, &defaults) {
                Ok(url) => Box::leak(url.into_boxed_str()),
                Err(_) => "",
            }
        };
        &*Box::leak(Box::new(OAuthConfig {
            auth_url: literal(oauth.auth_url.as_str()),
            token_url: literal(oauth.token_url.as_str()),
            default_scopes: oauth.default_scopes.as_str(),
            token_endpoint_auth: match oauth.token_endpoint_auth {
                DeclaredTokenAuth::FormBody => TokenEndpointAuth::FormBody,
                DeclaredTokenAuth::HttpBasic => TokenEndpointAuth::HttpBasic,
            },
            refresh_token_rotates: oauth.refresh_token_rotates,
            base_url: "",
            sandbox_base_url: "",
            base_url_path_template: "",
            extra_callback_params: Box::leak(callback.into_boxed_slice()),
            reauth_on_error_codes: Box::leak(reauth.into_boxed_slice()),
            revocation_endpoint: "",
            pkce_required: oauth.pkce_required,
            params_driven: false,
            authorize_params: oauth.authorize_params.as_str(),
            token_header_prefix: oauth.token_header_prefix.as_str(),
            redirect_uri_param: oauth.redirect_uri_field.as_str(),
            default_token_ttl_seconds: oauth
                .default_token_ttl_seconds
                .and_then(|secs| i64::try_from(secs).ok()),
            declared: Some(declaration),
        }))
    });
    let named_endpoints: Vec<NamedEndpoint> = declaration
        .named_endpoints
        .iter()
        .map(|endpoint| NamedEndpoint {
            name: endpoint.name.as_str(),
            // A template over the type's values, read through the
            // declaration ([`DeclaredType::named_endpoint`]).
            url: endpoint.url.as_str(),
            sandbox_url: "",
            headers: Box::leak(
                endpoint
                    .headers
                    .iter()
                    .map(|header| (header.name.as_str(), header.value.as_str()))
                    .collect::<Vec<_>>()
                    .into_boxed_slice(),
            ),
        })
        .collect();
    Box::leak(Box::new(ConnectionTypeMeta {
        integration_id: declaration.integration_id.as_str(),
        display_name: declaration.display_name.as_str(),
        summary: declaration.summary.as_deref(),
        description: declaration.description.as_deref(),
        category: declaration
            .category
            .as_deref()
            .and_then(ConnectionCategory::parse),
        service_id: Some(declaration.integration_id.as_str()),
        auth_type: declaration
            .auth_type
            .as_deref()
            .and_then(ConnectionAuthType::parse),
        fields: Box::leak(fields.into_boxed_slice()),
        sections: Box::leak(sections.into_boxed_slice()),
        oauth_config,
        named_endpoints: Box::leak(named_endpoints.into_boxed_slice()),
    }))
}

impl DeclaredType {
    pub fn id(&self) -> &'static str {
        self.declaration.integration_id.as_str()
    }

    /// The values of a connection stored with `params`.
    pub fn env(&self, params: &Value) -> Env {
        self.declaration.evaluate(params)
    }

    /// Where its requests go: the base URL, or for an OAuth type its API
    /// URL. `None` (no request is sent) when it does not render.
    pub fn base_url(&self, params: &Value) -> Option<String> {
        // Nothing is sent until every field it requires is filled: a secret,
        // sealed.
        for name in &self.declaration.requires {
            let value = &params[name.as_str()];
            let filled = match self.declaration.field(name) {
                Some(field) if field.secret => crate::sealed::is_sealed(value),
                _ => value.as_str().is_some_and(|text| !text.trim().is_empty()),
            };
            if !filled {
                return None;
            }
        }
        if self
            .declaration
            .requires_present
            .iter()
            .any(|name| !params[name.as_str()].is_string())
        {
            return None;
        }
        let env = self.env(params);
        let template = self.declaration.base_url.as_deref().or_else(|| {
            self.declaration
                .oauth
                .as_ref()
                .and_then(|oauth| oauth.api_url.as_deref())
        })?;
        self.declaration.render_url(template, &env).ok()
    }

    /// Where an OAuth access token is sealed for: the API URL the OAuth
    /// section names, or the base URL.
    fn oauth_api_url(&self, params: &Value) -> Option<String> {
        let oauth = self.declaration.oauth.as_ref()?;
        match &oauth.api_url {
            Some(template) => self
                .declaration
                .render_url(template, &self.env(params))
                .ok()
                .map(|url| url.trim_end_matches('/').to_owned()),
            None => self.base_url(params),
        }
    }

    /// The headers its requests carry that are no secret. One that does not
    /// render leaves no base URL either ([`Self::describes`]).
    pub fn headers(&self, params: &Value) -> Result<Vec<(String, String)>, String> {
        let env = self.env(params);
        self.declaration
            .headers
            .iter()
            .map(|header| {
                let value = if header.value.contains("{uuid}") {
                    let mut with_uuid = env.clone();
                    with_uuid_value(&mut with_uuid);
                    self.declaration.render(&header.value, &with_uuid)?
                } else {
                    self.declaration.render(&header.value, &env)?
                };
                Ok((header.name.clone(), value))
            })
            .collect()
    }

    /// Its base URL, headers and token request for a connection stored with
    /// `params`: a base URL only when every header renders too.
    pub(crate) fn describes(
        &self,
        connection_id: &str,
        params: &Value,
        headers: &mut HashMap<String, String>,
    ) -> (Option<String>, Option<DeferredAuth>) {
        let base_url = self.base_url(params);
        match self.headers(params) {
            Ok(rendered) => headers.extend(rendered),
            Err(_) => return (None, None),
        }
        // Without a token request (no client id yet), requests go nowhere
        // with a credential: seal has none for them.
        let deferred = self.deferred_auth(connection_id, params);
        (base_url, deferred)
    }

    /// The client-credentials token request, the secret as it is stored
    /// (a stand-in while a policy is worked out).
    pub(crate) fn deferred_auth(
        &self,
        connection_id: &str,
        params: &Value,
    ) -> Option<DeferredAuth> {
        let cc = self.declaration.client_credentials.as_ref()?;
        let mut secret = params[&cc.secret_field].as_str()?;
        if cc.trim_secret {
            secret = secret.trim();
            if secret.is_empty() {
                return None;
            }
        }
        let env = self.env(params);
        let token_url = self.declaration.render_url(&cc.token_url, &env).ok()?;
        let mut with_secret = env.clone();
        set_value(&mut with_secret, "secret", secret);
        let render = |template: &str| self.declaration.render_text(template, &with_secret).ok();
        let request_body = match cc.body {
            TokenBodyKind::Form => {
                let mut fields = Vec::new();
                for field in &cc.body_fields {
                    let Value::String(template) = &field.value else {
                        return None;
                    };
                    match render(template) {
                        Some(value) => fields.push((field.name.clone(), value)),
                        None if field.optional => {}
                        None => return None,
                    }
                }
                TokenRequestBody::FormUrlEncoded(fields)
            }
            TokenBodyKind::Json => {
                let mut body = serde_json::Map::new();
                for field in &cc.body_fields {
                    let value = match &field.value {
                        Value::String(template) => match render(template) {
                            Some(value) => Value::String(value),
                            None if field.optional => continue,
                            None => return None,
                        },
                        other => other.clone(),
                    };
                    body.insert(field.name.clone(), value);
                }
                TokenRequestBody::Json(Value::Object(body))
            }
        };
        let basic_auth = match &cc.basic_username {
            Some(username) => Some((render(username)?, secret.to_owned())),
            None => None,
        };
        let mut parts: Vec<String> = vec![self.id().to_owned()];
        for part in &cc.cache_key {
            parts.push(render(part).unwrap_or_default());
        }
        let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
        Some(DeferredAuth::OAuth2ClientCredentials {
            cache_key: token_cache::build_token_cache_key(connection_id, &parts),
            token_url,
            header_name: cc.header_name.clone(),
            header_value_prefix: cc.header_prefix.clone(),
            request_body,
            basic_auth,
            default_ttl_seconds: cc
                .default_ttl_seconds
                .map_or(token_cache::DEFAULT_CLIENT_CREDENTIALS_TTL_SECONDS, |s| {
                    s as i64
                }),
        })
    }

    /// The OAuth authorize, token and revocation URLs of a connection
    /// stored with `params`: empty where one does not render, so nothing is
    /// authorized against or refreshed from a guessed host.
    pub fn oauth_urls(&self, params: &Value) -> (String, String, String) {
        let Some(oauth) = &self.declaration.oauth else {
            return Default::default();
        };
        let env = self.env(params);
        let url = |template: &str| {
            self.declaration
                .render_url(template, &env)
                .unwrap_or_default()
        };
        (
            url(&oauth.auth_url),
            url(&oauth.token_url),
            oauth.revocation_url.as_deref().map(url).unwrap_or_default(),
        )
    }

    /// The URLs an OAuth access token may go to, each with whether it may go
    /// anywhere on the host.
    pub fn oauth_api(&self, params: &Value, api_base: Option<&str>) -> Option<Vec<(String, bool)>> {
        let oauth = self.declaration.oauth.as_ref()?;
        let base = match api_base {
            Some(base) => base.trim_end_matches('/').to_owned(),
            None => self.oauth_api_url(params)?,
        };
        let mut api: Vec<(String, bool)> = if oauth.api_targets.is_empty() {
            vec![(base.clone(), oauth.api_any_path || api_base.is_some())]
        } else {
            oauth
                .api_targets
                .iter()
                .map(|target| (format!("{base}{}", target.path), false))
                .collect()
        };
        if api_base.is_none() {
            let env = self.env(params);
            for template in &oauth.also_api_urls {
                if let Ok(url) = self.declaration.render_url(template, &env) {
                    let entry = (url.trim_end_matches('/').to_owned(), false);
                    if !api.contains(&entry) {
                        api.push(entry);
                    }
                }
            }
        }
        Some(api)
    }

    /// The named endpoint `name` of a connection stored with `params`.
    pub fn named_endpoint(
        &self,
        name: &str,
        params: &Value,
    ) -> Result<NamedEndpointResolution, NamedEndpointError> {
        let endpoint = self
            .declaration
            .named_endpoints
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| NamedEndpointError::NotDeclared {
                name: name.to_owned(),
                declared: self
                    .declaration
                    .named_endpoints
                    .iter()
                    .map(|e| e.name.clone())
                    .collect(),
            })?;
        let env = self.env(params);
        let unresolved = |param: String| NamedEndpointError::UnresolvedTemplate {
            name: endpoint.name.clone(),
            param,
        };
        let base_url = self
            .declaration
            .render_url(&endpoint.url, &env)
            .map_err(unresolved)?
            .trim_end_matches('/')
            .to_owned();
        let mut headers = Vec::with_capacity(endpoint.headers.len());
        for header in &endpoint.headers {
            headers.push((
                header.name.clone(),
                self.declaration
                    .render(&header.value, &env)
                    .map_err(unresolved)?,
            ));
        }
        Ok(NamedEndpointResolution { base_url, headers })
    }

    /// Whether the credential may be used for `method` on `path`.
    pub fn request_allowed(&self, method: &str, path: &str) -> bool {
        self.declaration.allowed_requests.is_empty()
            || self.declaration.allowed_requests.iter().any(|allowed| {
                runtara_dsl::declared_connection::path_allowed(allowed, method, path)
            })
    }

    /// The default rate limit.
    pub fn rate_limit(&self) -> Option<RateLimitConfigDto> {
        self.declaration.rate_limit.map(|limit| RateLimitConfigDto {
            requests_per_second: limit.requests_per_second,
            burst_size: limit.burst_size,
            retry_on_limit: limit.retry_on_limit,
            max_retries: limit.max_retries,
            max_wait_ms: limit.max_wait_ms,
        })
    }

    /// Check a connection's parameters as they are saved: every value the
    /// parameters give a field for computes.
    pub fn validate_parameters(&self, params: &Value) -> Result<(), String> {
        use runtara_dsl::declared_connection::ValueExpr;
        let env = self.env(params);
        let given = |name: &str| params.get(name).is_some_and(|v| !v.is_null());
        for named in &self.declaration.values {
            let from = match &named.expr {
                ValueExpr::Field(field) => Some(field.from.as_str()),
                ValueExpr::Choose(choose) => Some(choose.from.as_str()),
                _ => None,
            };
            // A value of a field the caller left out is the type's to
            // default, or the request's to fail closed on.
            if from.is_some_and(|from| self.declaration.field(from).is_some() && !given(from)) {
                continue;
            }
            if let Some(error) = env.error(&named.name) {
                return Err(error.to_owned());
            }
        }
        Ok(())
    }
}

fn set_value(env: &mut Env, name: &str, value: &str) {
    env.set(name, value);
}

fn with_uuid_value(env: &mut Env) {
    set_value(env, "uuid", &uuid::Uuid::new_v4().simple().to_string());
}

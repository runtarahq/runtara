// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! What a connection type does, observed: for proving that a declared type
//! ([`crate::declared`]) does exactly what the compiled type it replaces did.
//!
//! [`describe`] runs a type through every place that holds its behaviour
//! (its seal policies and their fingerprints, its base URL and headers, its
//! token request, its OAuth endpoints, its named endpoints, its request
//! allow-list, its rate limit, its webhook check, its form) for each of a
//! set of sample parameters, and returns it as one JSON document. A stored
//! sealed secret stays valid only while its policy's fingerprint is the
//! same, so a type moves out of runtara only once the document its
//! declaration gives is the compiled type's, sample for sample. Kept as a
//! fixture beside the declaration, the same document holds the declaration
//! to it after the compiled type is gone.
//!
//! Test support only (`test-util`).

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::auth::token_cache::{DeferredAuth, TokenRequestBody};
use crate::sealed::policy::Allowances;

/// One request to check against a type's allow-list.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Probe {
    pub method: String,
    /// A URL below the type's base URL, or a path appended to it.
    pub path: String,
}

/// What `integration_id` does for each of `samples`, with `probes` checked
/// against its allow-list. The type's own id is replaced by `{id}`, so a
/// declaration registered under another id describes the same.
pub fn describe(integration_id: &str, samples: &[Value], probes: &[Probe]) -> Value {
    let meta = crate::registry::find_connection_type(integration_id);
    let type_doc = json!({
        "dto": meta.map(|meta| serde_json::to_value(crate::handler::connections::meta_to_dto(meta)).unwrap_or(Value::Null)),
        "form": meta.map(|meta| serde_json::to_value(runtara_dsl::form::connection_form_definition(meta)).unwrap_or(Value::Null)),
        "rateLimit": crate::util::rate_limit_defaults::get_default_rate_limit_config(integration_id),
        "webhook": crate::webhooks::declared(integration_id),
        "synthetic": crate::sealed::policy::synthetic_secrets(integration_id),
        "sealable": crate::sealed::policy::is_sealable_type(integration_id),
        "clientSecretField": crate::sealed::policy::client_secret_field(integration_id),
        "oauth": meta.and_then(|meta| meta.oauth_config).map(|config| {
            let mut oauth = json!({
                "defaultScopes": config.default_scopes,
                "tokenEndpointAuth": format!("{:?}", config.token_endpoint_auth),
                "refreshTokenRotates": config.refresh_token_rotates,
                "extraCallbackParams": config.extra_callback_params.iter().map(|p| json!([p.query_name, p.param_name, p.required])).collect::<Vec<_>>(),
                "reauthOnErrorCodes": config.reauth_on_error_codes,
                "pkceRequired": config.pkce_required,
                "authorizeParams": config.authorize_params,
                "tokenHeaderPrefix": config.token_header_prefix,
                "redirectUriParam": config.redirect_uri_param,
            });
            if let Some(ttl) = config.default_token_ttl_seconds {
                oauth["defaultTokenTtlSeconds"] = json!(ttl);
            }
            oauth
        }),
        "namedEndpoints": meta.map(|meta| meta.named_endpoints.iter().map(|e| e.name).collect::<Vec<_>>()),
    });
    let mut per_sample = Vec::new();
    for params in samples {
        per_sample.push(describe_sample(integration_id, params, probes));
    }
    let doc = json!({"type": type_doc, "samples": per_sample});
    replace_id(doc, integration_id)
}

fn describe_sample(integration_id: &str, params: &Value, probes: &[Probe]) -> Value {
    let mut headers = HashMap::new();
    let described = crate::auth::provider_auth::describe_connection_auth(
        "conformance",
        integration_id,
        params,
        &mut headers,
    );
    // A fresh per-request value is the same in kind, not in value.
    let mut headers: Vec<(String, String)> = headers
        .into_iter()
        .map(|(name, value)| {
            let value = if uuid::Uuid::parse_str(&value).is_ok() && value.len() == 32 {
                "<uuid>".to_owned()
            } else {
                value
            };
            (name, value)
        })
        .collect();
    headers.sort();
    let deferred = described.deferred_auth.map(|deferred| match deferred {
        DeferredAuth::OAuth2ClientCredentials {
            token_url,
            header_name,
            header_value_prefix,
            request_body,
            basic_auth,
            default_ttl_seconds,
            ..
        } => json!({
            "tokenUrl": token_url,
            "headerName": header_name,
            "headerValuePrefix": header_value_prefix,
            "body": match request_body {
                TokenRequestBody::Json(body) => json!({"json": body}),
                TokenRequestBody::FormUrlEncoded(fields) => json!({"form": fields}),
            },
            "basicAuth": basic_auth,
            "defaultTtlSeconds": default_ttl_seconds,
        }),
    });
    let oauth = crate::registry::find_connection_type(integration_id)
        .and_then(|meta| meta.oauth_config)
        .map(|config| {
            let effective =
                crate::auth::provider_auth::resolve_effective_oauth_config(config, params);
            json!({
                "authUrl": effective.auth_url,
                "tokenUrl": effective.token_url,
                "revocation": effective.revocation_endpoint,
            })
        });
    let named: Vec<Value> = crate::registry::find_connection_type(integration_id)
        .map(|meta| {
            meta.named_endpoints
                .iter()
                .map(|endpoint| {
                    match crate::auth::provider_auth::resolve_named_endpoint(
                        meta,
                        endpoint.name,
                        params,
                    ) {
                        Ok(resolved) => json!({"name": endpoint.name, "baseUrl": resolved.base_url, "headers": resolved.headers}),
                        Err(_) => json!({"name": endpoint.name, "unresolved": true}),
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let policies = crate::sealed::policy::policies(integration_id, params, &Allowances::default())
        .map(|policies| {
            policies
                .into_iter()
                .map(|(field, policy)| {
                    let canonical = policy.canonical_json().map(|bytes| {
                        serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null)
                    });
                    (field, canonical.unwrap_or(Value::Null))
                })
                .collect::<serde_json::Map<_, _>>()
        });
    let base = described.base_url.clone().unwrap_or_default();
    let probes: Vec<Value> = probes
        .iter()
        .map(|probe| {
            let url = if probe.path.starts_with("http") {
                probe.path.clone()
            } else {
                format!("{base}{}", probe.path)
            };
            let path = url::Url::parse(&url)
                .map(|u| u.path().to_owned())
                .unwrap_or_default();
            let allowed = crate::sealed::policy::check_request_for_conformance(
                integration_id,
                &probe.method,
                &url,
                &path,
            );
            json!({"method": probe.method, "path": probe.path, "allowed": allowed})
        })
        .collect();
    let mut sample = json!({
        "params": params,
        "baseUrl": described.base_url,
        "headers": headers,
        "deferred": deferred,
        "oauth": oauth,
        "namedEndpoints": named,
        "policies": policies,
        "readable": crate::sealed::policy::readable_secrets(integration_id, params),
        "probes": probes,
    });
    // Only a type whose key signs each request says so: the documents of
    // the others stay as they were.
    if described.signs_requests {
        sample["signsRequests"] = json!(true);
    }
    sample
}

/// `doc` with every string that is `id` replaced by `{id}`.
fn replace_id(doc: Value, id: &str) -> Value {
    match doc {
        Value::String(text) if text == id => Value::String("{id}".to_owned()),
        Value::Array(items) => Value::Array(items.into_iter().map(|v| replace_id(v, id)).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| (k, replace_id(v, id)))
                .collect(),
        ),
        other => other,
    }
}

/// Register `declaration` beside whatever is registered, for a test.
pub fn add_declared(
    declaration: runtara_dsl::declared_connection::DeclaredConnectionType,
) -> Result<(), String> {
    // Read, change and write the registry as one: tests add types from
    // several threads at once.
    static ADDING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _adding = ADDING.lock().unwrap_or_else(|e| e.into_inner());
    let mut registrations: Vec<crate::declared::Registration> = crate::declared::all()
        .iter()
        .filter(|t| t.declaration.integration_id != declaration.integration_id)
        .map(|t| crate::declared::Registration {
            declaration: t.declaration.clone(),
            component: t.component.clone(),
        })
        .collect();
    let hooked = declaration
        .hooks
        .as_ref()
        .is_some_and(|hooks| hooks.after_authorization || hooks.check_callback);
    registrations.push(crate::declared::Registration {
        declaration,
        component: hooked.then(|| "conformance.wasm".to_owned()),
    });
    crate::declared::register(registrations).map(|_| ())
}

/// The differences between two descriptions, as JSON pointers with both
/// sides: empty when they are the same.
pub fn differences(expected: &Value, actual: &Value) -> Vec<String> {
    let mut out = Vec::new();
    diff("", expected, actual, &mut out);
    out
}

fn diff(path: &str, expected: &Value, actual: &Value, out: &mut Vec<String>) {
    match (expected, actual) {
        (Value::Object(a), Value::Object(b)) => {
            let keys: std::collections::BTreeSet<&String> = a.keys().chain(b.keys()).collect();
            for key in keys {
                diff(
                    &format!("{path}/{key}"),
                    a.get(key).unwrap_or(&Value::Null),
                    b.get(key).unwrap_or(&Value::Null),
                    out,
                );
            }
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                diff(&format!("{path}/{i}"), x, y, out);
            }
        }
        _ if expected == actual => {}
        _ => out.push(format!("{path}: expected {expected}, got {actual}")),
    }
}

/// Small declared types, under example names, that tests register to drive
/// what a declaration does: an authorization-code flow, an API key with a
/// synthetic secret and a request allow-list, and a client-credentials grant
/// with a JSON body and allowed API paths.
pub mod examples {
    use runtara_dsl::declared_connection::DeclaredConnectionType;
    use serde_json::json;

    /// Authorization code: HTTP Basic at the token endpoint, a sandbox host,
    /// the company from the callback in the base URL's path, revocation, a
    /// named endpoint, and a claim of the access token exposed.
    pub const BOOKS: &str = "example_books";
    /// An API key sent as the username of HTTP Basic, with a synthetic
    /// password, to an allow-list of paths and requests.
    pub const HELPDESK: &str = "example_helpdesk";
    /// Client credentials exchanged in a JSON body; the token goes in a
    /// header of the provider's own, to a few paths only.
    pub const M2M: &str = "example_m2m";
    /// Authorization code per region: the authorize and token endpoints are
    /// the region's, the authorize URL asks for offline access, and the name
    /// the provider gave the app's redirect is sent as `redirect_uri`.
    pub const CRM: &str = "example_regional_crm";

    pub fn books() -> DeclaredConnectionType {
        serde_json::from_value(json!({
            "integrationId": BOOKS,
            "displayName": "Example Books",
            "category": "erp",
            "authType": "oauth2_authorization_code",
            "fields": [
                {"name": "client_id", "displayName": "Client ID", "trim": true,
                 "requiresReauthorization": true},
                {"name": "client_secret", "displayName": "Client Secret", "secret": true,
                 "trim": true, "access": "write", "requiresReauthorization": true},
                {"name": "environment", "displayName": "Environment", "optional": true,
                 "default": "production", "enumValues": ["sandbox", "production"],
                 "requiresReauthorization": true},
                {"name": "realm_id", "displayName": "Company ID", "optional": true,
                 "access": "read"},
                {"name": "scopes", "displayName": "Scopes", "optional": true,
                 "default": "accounting", "requiresReauthorization": true}
            ],
            "values": [
                {"name": "host", "choose": {"from": "environment", "default": "production",
                    "cases": {
                        "production": "https://books.example.com",
                        "sandbox": "https://sandbox-books.example.com"
                    },
                    "error": "Invalid environment: use `production` or `sandbox`"}},
                {"name": "company_url", "template": "{host}/v3/company/{realm_id}"},
                {"name": "no_company_url", "template": "{host}/v3/company/"},
                {"name": "api_url", "firstOf": ["company_url", "no_company_url"]}
            ],
            "baseUrl": "{api_url}",
            "secrets": [{"field": "client_secret", "clientSecret": null}],
            "oauth": {
                "authUrl": "https://auth.example.com/oauth2/authorize",
                "tokenUrl": "https://auth.example.com/oauth2/token",
                "defaultScopes": "accounting",
                "tokenEndpointAuth": "http_basic",
                "refreshTokenRotates": true,
                "apiUrl": "{host}",
                "apiAnyPath": true,
                "extraCallbackParams": [
                    {"queryName": "realmId", "field": "realm_id", "required": true}
                ],
                "reauthOnErrorCodes": ["invalid_grant"],
                "revocationUrl": "https://auth.example.com/oauth2/revoke",
                "pkceRequired": true,
                "exposeClaims": ["authentication_event_id"]
            },
            "namedEndpoints": [
                {"name": "graphql", "url": "https://graph.example.com/graphql"}
            ],
            "rateLimit": {"requestsPerSecond": 8, "burstSize": 15}
        }))
        .expect("example_books declaration")
    }

    pub fn helpdesk() -> DeclaredConnectionType {
        let to = |inject: serde_json::Value| {
            json!([
                {"paths": ["/api/v2/tickets"], "inject": inject,
                 "methods": ["GET", "POST", "PUT", "DELETE"]},
                {"paths": ["/api/v2/agents/me"], "inject": inject, "exactPath": true,
                 "methods": ["GET"]}
            ])
        };
        serde_json::from_value(json!({
            "integrationId": HELPDESK,
            "displayName": "Example Helpdesk",
            "category": "crm",
            "authType": "api_key",
            "fields": [
                {"name": "subdomain", "displayName": "Subdomain", "required": true,
                 "trim": true},
                {"name": "api_key", "displayName": "API Key", "secret": true,
                 "required": true, "trim": true, "access": "write"}
            ],
            "values": [
                {"name": "account", "field": {
                    "from": "subdomain", "steps": ["trim", "lowercase"],
                    "matches": "^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$",
                    "error": "Invalid subdomain", "required": true
                }}
            ],
            "baseUrl": "https://{account}.helpdesk.example.com",
            "secrets": [
                {"field": "api_key", "targets": to(json!("companion"))},
                {"field": "basic_password",
                 "targets": to(json!({"basicWithField": {"usernameField": "api_key"}})),
                 "synthetic": {"value": "X", "with": "api_key"}}
            ],
            "allowedRequests": [
                {"methods": ["GET", "POST"], "path": "/api/v2/tickets"},
                {"methods": ["GET", "PUT", "DELETE"], "path": "/api/v2/tickets/{id}",
                 "segments": {"id": "^[0-9]+$"}},
                {"methods": ["GET"], "path": "/api/v2/agents/me"}
            ],
            "rateLimit": {"requestsPerSecond": 1, "burstSize": 5}
        }))
        .expect("example_helpdesk declaration")
    }

    pub fn m2m() -> DeclaredConnectionType {
        serde_json::from_value(json!({
            "integrationId": M2M,
            "displayName": "Example M2M",
            "category": "api",
            "authType": "oauth2_client_credentials",
            "fields": [
                {"name": "client_id", "displayName": "Client ID", "required": true,
                 "trim": true},
                {"name": "client_secret", "displayName": "Client Secret", "secret": true,
                 "required": true, "trim": true, "access": "write"},
                {"name": "note", "displayName": "Note", "optional": true}
            ],
            "values": [
                {"name": "client", "field": {"from": "client_id", "steps": ["trim"]}}
            ],
            "baseUrl": "https://api.m2m.example.com",
            "secrets": [{"field": "client_secret", "clientSecret": null}],
            "clientCredentials": {
                "secretField": "client_secret",
                "tokenUrl": "https://auth.m2m.example.com/oauth/token",
                "body": "json",
                "bodyFields": [
                    {"name": "grant_type", "value": "client_credentials"},
                    {"name": "client_id", "value": "{client}"},
                    {"name": "client_secret", "value": "{secret}"}
                ],
                "headerName": "X-Example-Token",
                "cacheKey": ["{client}"],
                "apiPaths": ["/v1/orders", "/v1/items"],
                "trimSecret": true
            },
            "rateLimit": {"requestsPerSecond": 5, "burstSize": 10},
            "requires": ["client_id"]
        }))
        .expect("example_m2m declaration")
    }

    pub fn crm() -> DeclaredConnectionType {
        serde_json::from_value(json!({
            "integrationId": CRM,
            "displayName": "Example CRM",
            "rateLimitOptOut": "a test type",
            "category": "crm",
            "authType": "oauth2_authorization_code",
            "fields": [
                {"name": "client_id", "displayName": "Client ID", "trim": true,
                 "requiresReauthorization": true},
                {"name": "client_secret", "displayName": "Client Secret", "secret": true,
                 "trim": true, "access": "write", "requiresReauthorization": true},
                {"name": "redirect_name", "displayName": "Redirect name", "trim": true},
                {"name": "region", "displayName": "Region", "optional": true,
                 "default": "us", "enumValues": ["us", "eu"],
                 "requiresReauthorization": true},
                {"name": "scopes", "displayName": "Scopes", "optional": true}
            ],
            "values": [
                {"name": "accounts", "choose": {"from": "region", "default": "us", "cases": {
                    "us": "https://accounts.crm.example.com",
                    "eu": "https://accounts.crm.example.eu"
                }, "error": "the connection names no region"}},
                {"name": "api", "choose": {"from": "region", "default": "us", "cases": {
                    "us": "https://api.crm.example.com",
                    "eu": "https://api.crm.example.eu"
                }, "error": "the connection names no region"}}
            ],
            "baseUrl": "{api}",
            "secrets": [{"field": "client_secret", "clientSecret": null}],
            "oauth": {
                "authUrl": "{accounts}/oauth/authorize",
                "tokenUrl": "{accounts}/oauth/token",
                "defaultScopes": "crm.read crm.write",
                "apiUrl": "{api}",
                "authorizeParams": "access_type=offline&prompt=consent",
                "redirectUriField": "redirect_name"
            }
        }))
        .expect("example_crm declaration")
    }

    /// Registers every example, once in this process, beside whatever else
    /// is registered.
    pub fn register() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            for declaration in [books(), helpdesk(), m2m(), crm()] {
                super::add_declared(declaration).expect("an example declaration registers");
            }
        });
    }
}

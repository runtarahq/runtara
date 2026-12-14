// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! A declared connection type's hooks: its own code, for what a declaration
//! cannot say (which account a fresh authorization is for).
//!
//! A hook is a WASI command in the type's component
//! (`runtara_connection_<id>.wasm`). The engine places it on a runner as a
//! guest of its own (the host's [`crate::config::ConnectionHostHooks::run_connection_hook`]),
//! gives it [`HookInput`], answers its requests for its connection with
//! [`SealedHookHttp`] (through seal, with the authorization just granted,
//! which is held for the hook and never stored), and reads [`HookOutput`]
//! back. What it hands back is input: [`checked_output`] keeps only fields
//! the declaration says the hook writes, each matching its pattern, and
//! plain text no longer than it may be.
//!
//! Hook API version 1 ([`runtara_dsl::declared_connection::HOOK_API_VERSION`]).

use std::sync::Arc;

use runtara_dsl::declared_connection::{DeclaredConnectionType, HOOK_API_VERSION};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// When a hook runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HookPhase {
    /// The provider sent the user back, before the code is exchanged: the
    /// hook checks the callback and makes no request.
    Callback,
    /// The code was exchanged: the hook may ask the provider which account
    /// the authorization is for.
    Authorized,
}

/// What a hook is given to read.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookInput {
    pub hook_api: u32,
    pub phase: HookPhase,
    pub integration_id: String,
    /// The connection its requests name.
    pub connection_id: String,
    /// The connection's fields that are no secret, as stored.
    pub params: Map<String, Value>,
    /// The callback's query parameters, but its code and state.
    pub callback: Map<String, Value>,
    /// Claims of the access token seal read out, as the declaration names
    /// them (`authorized` only).
    pub claims: Map<String, Value>,
    /// Whether a member confirms the authorization afterwards.
    pub confirmed_later: bool,
}

/// What a hook hands back.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HookOutput {
    /// Fields the hook writes, by name.
    #[serde(default)]
    pub fields: Map<String, Value>,
    /// The account the authorization is for, shown to whoever confirms it.
    #[serde(default)]
    pub account: Option<HookAccount>,
    /// Why the authorization cannot be used.
    #[serde(default)]
    pub error: Option<HookError>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HookAccount {
    #[serde(default)]
    pub id: Option<String>,
    pub display: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HookError {
    pub message: String,
}

/// The most a message or display a hook gives may hold.
pub const MAX_HOOK_TEXT: usize = 500;

/// One request a hook asks to make.
#[derive(Debug, Clone)]
pub struct HookHttpRequest {
    pub method: String,
    /// Absolute, or a path below the connection's base URL.
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

/// Its answer.
#[derive(Debug, Clone)]
pub struct HookHttpReply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// A future [`HookHttp`] returns.
pub type HookFuture<'a, T> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<T, String>> + Send + 'a>>;

/// What answers a hook's requests.
pub trait HookHttp: Send + Sync {
    fn send(&self, request: HookHttpRequest) -> HookFuture<'_, HookHttpReply>;
}

/// The hook to run, for [`crate::config::ConnectionHostHooks::run_connection_hook`].
#[derive(Debug, Clone)]
pub struct HookRequest {
    pub tenant_id: String,
    pub connection_id: String,
    pub integration_id: String,
    /// The hook's component: its digest in the artifact store.
    pub component: String,
    /// [`HookInput`], serialized.
    pub input: Vec<u8>,
    pub max_requests: u32,
}

/// The most a hook's answer may be.
const HOOK_RESPONSE_LIMIT: usize = 1024 * 1024;

/// A hook's requests, sent through seal as the connection with `params`:
/// its stored parameters and the tokens just granted, sealed. A path is
/// below the base URL the type declares; seal sends a credential only where
/// its policy says.
pub struct SealedHookHttp {
    pub sealed: Arc<crate::sealed::SealedCredentials>,
    pub tenant_id: String,
    pub connection_id: String,
    pub integration_id: String,
    pub params: Value,
}

impl HookHttp for SealedHookHttp {
    fn send(&self, request: HookHttpRequest) -> HookFuture<'_, HookHttpReply> {
        Box::pin(async move {
            let url = if request.url.starts_with("https://") {
                request.url
            } else {
                let base = crate::declared::find(&self.integration_id)
                    .and_then(|declared| declared.base_url(&self.params))
                    .ok_or("the connection has no base URL")?;
                if !request.url.starts_with('/') {
                    return Err("a hook's request names a URL or a path".to_owned());
                }
                format!("{base}{}", request.url)
            };
            // A stand-in for the provider (in end-to-end tests) answers for
            // every host of it the hook asks.
            let url = self.sealed.stood_in(&self.integration_id, &url);
            let response = self
                .sealed
                .send_bounded(
                    &self.tenant_id,
                    &self.connection_id,
                    &self.integration_id,
                    &self.params,
                    &request.method,
                    &url,
                    request.headers,
                    request.body,
                    HOOK_RESPONSE_LIMIT,
                )
                .await
                .map_err(|error| match error {
                    crate::sealed::SendError::Seal(error) => error.to_string(),
                    other => format!("{other:?}"),
                })?;
            Ok(HookHttpReply {
                status: response.status,
                headers: response.headers,
                body: response.body,
            })
        })
    }
}

/// The input of `declaration`'s hook in `phase`.
#[allow(clippy::too_many_arguments)]
pub fn input(
    declaration: &DeclaredConnectionType,
    phase: HookPhase,
    connection_id: &str,
    params: &Value,
    callback: &std::collections::HashMap<String, String>,
    claims: Option<&Value>,
    confirmed_later: bool,
) -> HookInput {
    let params = declaration
        .fields
        .iter()
        .filter(|field| !field.secret)
        .filter_map(|field| {
            params
                .get(&field.name)
                .filter(|value| !value.is_null())
                .map(|value| (field.name.clone(), value.clone()))
        })
        .collect();
    let callback = callback
        .iter()
        .filter(|(name, _)| !matches!(name.as_str(), "code" | "state"))
        .map(|(name, value)| (name.clone(), Value::String(value.clone())))
        .collect();
    let declared_claims: Vec<&String> = declaration
        .oauth
        .as_ref()
        .map(|oauth| oauth.expose_claims.iter().collect())
        .unwrap_or_default();
    let claims = claims
        .and_then(Value::as_object)
        .map(|claims| {
            claims
                .iter()
                .filter(|(name, _)| declared_claims.contains(name))
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect()
        })
        .unwrap_or_default();
    HookInput {
        hook_api: HOOK_API_VERSION,
        phase,
        integration_id: declaration.integration_id.clone(),
        connection_id: connection_id.to_owned(),
        params,
        callback,
        claims,
        confirmed_later,
    }
}

/// Why a hook's output is not taken.
#[derive(Debug, Clone, PartialEq)]
pub enum HookRefusal {
    /// The hook said the authorization cannot be used: its words.
    Said(String),
    /// What it handed back is not what a hook may.
    Invalid(String),
}

/// A hook's output, held to `declaration`: its fields, each one the hook
/// writes and matching its pattern; its account, plain text.
pub fn checked_output(
    declaration: &DeclaredConnectionType,
    phase: HookPhase,
    bytes: &[u8],
) -> Result<HookOutput, HookRefusal> {
    let output: HookOutput = serde_json::from_slice(bytes)
        .map_err(|error| HookRefusal::Invalid(format!("not a hook's output: {error}")))?;
    if let Some(error) = &output.error {
        return Err(HookRefusal::Said(plain(&error.message)));
    }
    if phase == HookPhase::Callback && (!output.fields.is_empty() || output.account.is_some()) {
        return Err(HookRefusal::Invalid(
            "a callback check writes nothing".into(),
        ));
    }
    let mut fields = Map::new();
    for (name, value) in output.fields {
        let field = declaration
            .field(&name)
            .filter(|field| field.written_by_hook)
            .ok_or_else(|| HookRefusal::Invalid(format!("`{name}` is no field the hook writes")))?;
        let checked = match &value {
            Value::Null => Value::Null,
            Value::String(text) => {
                let pattern = field.pattern.as_deref().unwrap_or("^$");
                let matches = runtara_dsl::declared_connection::matches_pattern(pattern, text);
                if !matches || text.len() > MAX_HOOK_TEXT {
                    return Err(HookRefusal::Invalid(format!(
                        "`{name}` is not a value the hook may write"
                    )));
                }
                value
            }
            _ => {
                return Err(HookRefusal::Invalid(format!("`{name}` must be text")));
            }
        };
        fields.insert(name, checked);
    }
    let account = output.account.map(|account| HookAccount {
        id: account.id.map(|id| plain(&id)),
        display: plain(&account.display),
    });
    Ok(HookOutput {
        fields,
        account,
        error: None,
    })
}

/// `text` without control characters, at most [`MAX_HOOK_TEXT`] bytes.
fn plain(text: &str) -> String {
    let mut out: String = text.chars().filter(|c| !c.is_control()).collect();
    if out.len() > MAX_HOOK_TEXT {
        let mut end = MAX_HOOK_TEXT;
        while !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn declaration() -> DeclaredConnectionType {
        serde_json::from_value(json!({
            "integrationId": "books",
            "displayName": "Books",
            "rateLimitOptOut": "a test type",
            "fields": [
                {"name": "client_id"},
                {"name": "client_secret", "secret": true},
                {"name": "account_id", "writtenByHook": true, "pattern": "^[A-Za-z0-9]{1,16}$"},
                {"name": "business_name", "writtenByHook": true, "pattern": "^.{0,200}$"},
                {"name": "region"}
            ],
            "baseUrl": "https://api.books.example",
            "secrets": [{"field": "client_secret", "clientSecret": null}],
            "oauth": {
                "authUrl": "https://auth.books.example/authorize",
                "tokenUrl": "https://api.books.example/token",
                "exposeClaims": ["event"]
            },
            "hooks": {"api": 1, "afterAuthorization": true}
        }))
        .unwrap()
    }

    #[test]
    fn a_hook_is_given_no_secret_and_no_code() {
        let declared = declaration();
        declared.validate().unwrap();
        let callback = std::collections::HashMap::from([
            ("code".to_owned(), "c".to_owned()),
            ("state".to_owned(), "s".to_owned()),
            ("accounts-server".to_owned(), "https://x".to_owned()),
        ]);
        let input = input(
            &declared,
            HookPhase::Authorized,
            "conn",
            &json!({"client_id": "id", "client_secret": "s3cret", "region": "eu", "access_token": "t"}),
            &callback,
            Some(&json!({"event": "e1", "sub": "user"})),
            true,
        );
        let text = serde_json::to_string(&input).unwrap();
        assert!(
            !text.contains("s3cret") && !text.contains("\"t\""),
            "{text}"
        );
        assert_eq!(
            input.callback.keys().collect::<Vec<_>>(),
            ["accounts-server"]
        );
        assert_eq!(
            input.claims,
            json!({"event": "e1"}).as_object().unwrap().clone()
        );
    }

    #[test]
    fn a_hooks_output_is_held_to_its_declaration() {
        let declared = declaration();
        let out = checked_output(
            &declared,
            HookPhase::Authorized,
            br#"{"fields": {"account_id": "abc123", "business_name": "Acme"}, "account": {"id": "abc123", "display": "Acme\u0007 (abc123)"}}"#,
        )
        .unwrap();
        assert_eq!(out.fields["account_id"], "abc123");
        assert_eq!(out.account.unwrap().display, "Acme (abc123)");
        for refused in [
            r#"{"fields": {"region": "us"}}"#,
            r#"{"fields": {"client_secret": "x"}}"#,
            r#"{"fields": {"account_id": "../../x"}}"#,
            r#"{"fields": {"account_id": 7}}"#,
            r#"{"other": 1}"#,
        ] {
            assert!(
                matches!(
                    checked_output(&declared, HookPhase::Authorized, refused.as_bytes()),
                    Err(HookRefusal::Invalid(_))
                ),
                "{refused}"
            );
        }
        assert_eq!(
            checked_output(
                &declared,
                HookPhase::Authorized,
                br#"{"error": {"message": "two businesses"}}"#
            )
            .unwrap_err(),
            HookRefusal::Said("two businesses".into())
        );
        assert!(
            checked_output(
                &declared,
                HookPhase::Callback,
                br#"{"fields": {"account_id": "a"}}"#
            )
            .is_err()
        );
    }
}

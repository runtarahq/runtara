// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! What a test of a connection asks: one cheap request whose answer says
//! whether the connection's credentials work.
//!
//! The request goes the way a run's would (seal, the base-URL pin, the egress
//! policy and the address guard): the host sends it, not this crate. This
//! crate says, per connection type, what it is. Every compiled type has a
//! probe or a reason it has none ([`tests`] hold it to that); a declared type
//! has one where its declaration names one of its named endpoints as its
//! `probe`.

use serde_json::Value;

/// What a test of a connection asks.
#[derive(Debug, Clone)]
pub enum Probe {
    /// One request through the connection.
    Request(ProbeRequest),
    /// The connection's token: fetched, or refreshed when it has expired.
    Token,
    /// `SELECT 1`, through the database boundary.
    Database,
    /// The SFTP server's root directory, inspected.
    Sftp,
}

/// One request a test makes through a connection.
#[derive(Debug, Clone)]
pub struct ProbeRequest {
    pub method: &'static str,
    /// Under the connection's base URL; empty for the base URL itself.
    pub path: String,
    pub headers: Vec<(&'static str, &'static str)>,
    pub body: Option<&'static str>,
    /// A named endpoint of the type, which becomes the base URL.
    pub endpoint: Option<String>,
    /// For an API that answers a refused credential with `200` and says so
    /// in its body: whether the body says so.
    pub refused_in_body: Option<fn(&[u8]) -> bool>,
}

impl ProbeRequest {
    fn get(path: impl Into<String>) -> Self {
        Self {
            method: "GET",
            path: path.into(),
            headers: Vec::new(),
            body: None,
            endpoint: None,
            refused_in_body: None,
        }
    }
}

/// Why a connection of a type cannot be tested, or `None` when it can be.
/// Independent of a connection's parameters.
pub fn not_testable(integration_id: &str) -> Option<&'static str> {
    match compiled(integration_id) {
        Some(Ok(_)) => None,
        Some(Err(reason)) => Some(reason),
        None => match crate::declared::find(integration_id) {
            Some(declared) if declared.declaration.probe.is_some() => None,
            Some(_) => Some("its declaration names no probe"),
            None => Some("no test is known for this type"),
        },
    }
}

/// Whether a connection of `integration_id` can be tested.
pub fn testable(integration_id: &str) -> bool {
    not_testable(integration_id).is_none()
}

/// What a test of a connection of `integration_id` with `params` asks, or
/// why it cannot be tested.
pub fn probe_for(integration_id: &str, params: &Value) -> Result<Probe, &'static str> {
    if let Some(compiled) = compiled(integration_id) {
        let probe = compiled?;
        return match (integration_id, probe) {
            // The domain is the connection's: the probe asks about it.
            ("mailgun", Probe::Request(mut request)) => {
                let domain = params["domain"]
                    .as_str()
                    .map(str::trim)
                    .filter(|domain| !domain.is_empty())
                    .ok_or("it has no domain")?;
                request.path = format!("/v3/domains/{}", urlencoding::encode(domain));
                Ok(Probe::Request(request))
            }
            (_, probe) => Ok(probe),
        };
    }
    let declared = crate::declared::find(integration_id).ok_or("no test is known for this type")?;
    let endpoint = declared
        .declaration
        .probe
        .clone()
        .ok_or("its declaration names no probe")?;
    Ok(Probe::Request(ProbeRequest {
        endpoint: Some(endpoint),
        ..ProbeRequest::get("")
    }))
}

/// The probe of a compiled type: `Err` with why it has none, `None` for a
/// type that is not compiled.
fn compiled(integration_id: &str) -> Option<Result<Probe, &'static str>> {
    Some(match integration_id {
        // The model lists: read-only, and refused without a working key.
        "openai_api_key" | "openai_compatible" | "mistral_api_key" | "anthropic_api_key" => {
            Ok(Probe::Request(ProbeRequest::get("/v1/models")))
        }
        // Its base URL is `/v1beta`.
        "gemini_api_key" => Ok(Probe::Request(ProbeRequest::get("/models"))),
        "slack_bot" => Ok(Probe::Request(ProbeRequest {
            method: "POST",
            refused_in_body: Some(slack_refused),
            ..ProbeRequest::get("/api/auth.test")
        })),
        "mailgun" => Ok(Probe::Request(ProbeRequest::get("/v3/domains"))),
        // List the buckets: no bucket is named in the connection.
        "s3_compatible" | "gcs" => Ok(Probe::Request(ProbeRequest::get("/"))),
        "mcp" => Ok(Probe::Request(ProbeRequest {
            method: "POST",
            headers: vec![
                ("content-type", "application/json"),
                ("accept", "application/json, text/event-stream"),
            ],
            body: Some(MCP_INITIALIZE),
            ..ProbeRequest::get("")
        })),
        "microsoft_entra_client_credentials"
        | "http_oauth2_client_credentials"
        | "http_oauth2_authorization_code" => Ok(Probe::Token),
        "postgres" => Ok(Probe::Database),
        "sftp" => Ok(Probe::Sftp),
        "bedrock_api_key" => Err(
            "a Bedrock API key reaches only the model runtime, which has no request that reads nothing",
        ),
        "aws_credentials" => Err(
            "the credentials reach only the AWS service they name, which may have no request that reads nothing",
        ),
        "telegram_bot" => Err("a Telegram bot's requests are not made through its connection"),
        "http_api_key" | "http_basic" | "http_bearer" | "http_mtls" => {
            Err("the API is yours: no request is known to read nothing from it")
        }
        _ => return None,
    })
}

/// An MCP `initialize`: the first request of every session.
const MCP_INITIALIZE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"runtara-connection-test","version":"1"}}}"#;

/// Slack answers `200` to a refused token, with `"ok": false` and why.
fn slack_refused(body: &[u8]) -> bool {
    let Ok(body) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    body["ok"] == Value::Bool(false)
        && matches!(
            body["error"].as_str(),
            Some(
                "invalid_auth"
                    | "not_authed"
                    | "account_inactive"
                    | "token_revoked"
                    | "token_expired"
            )
        )
}

/// Whether a connection of `integration_id` can be tested before it is
/// saved, whatever its parameters: what `POST /connections/test` would try.
pub fn testable_before_save(integration_id: &str) -> bool {
    let probe = match compiled(integration_id) {
        Some(Ok(probe)) => probe,
        Some(Err(_)) => return false,
        // A declared type's probe is a request to one of its endpoints.
        None => match probe_for(integration_id, &Value::Null) {
            Ok(probe) => probe,
            Err(_) => return false,
        },
    };
    testable_unsaved(integration_id, &probe)
}

/// Whether a connection of `integration_id` can be tested before it is
/// saved: a request whose credential is the connection's own, with no token
/// to fetch or keep for it first.
pub fn testable_unsaved(integration_id: &str, probe: &Probe) -> bool {
    if !matches!(probe, Probe::Request(_)) {
        return false;
    }
    match crate::declared::find(integration_id) {
        Some(declared) => {
            declared.declaration.client_credentials.is_none()
                && declared.declaration.oauth.is_none()
        }
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every compiled type has a probe, or says why it has none.
    #[test]
    fn every_compiled_type_has_a_probe_or_a_reason() {
        for meta in crate::static_registry::CONNECTION_TYPES {
            assert!(
                compiled(meta.integration_id).is_some(),
                "{} has neither a probe nor a reason it has none",
                meta.integration_id
            );
        }
    }

    #[test]
    fn mailgun_asks_about_the_connection_s_domain() {
        let probe = probe_for("mailgun", &serde_json::json!({"domain": "mg.example.com"})).unwrap();
        let Probe::Request(request) = probe else {
            panic!("a request")
        };
        assert_eq!(request.path, "/v3/domains/mg.example.com");
        assert!(probe_for("mailgun", &serde_json::json!({})).is_err());
    }

    #[test]
    fn slack_says_a_token_was_refused_in_its_body() {
        assert!(slack_refused(br#"{"ok":false,"error":"invalid_auth"}"#));
        assert!(!slack_refused(br#"{"ok":true}"#));
        assert!(!slack_refused(br#"{"ok":false,"error":"ratelimited"}"#));
    }

    #[test]
    fn only_a_request_with_the_connection_s_own_credential_is_tested_unsaved() {
        assert!(testable_unsaved(
            "openai_api_key",
            &probe_for("openai_api_key", &Value::Null).unwrap()
        ));
        assert!(!testable_unsaved("postgres", &Probe::Database));
        assert!(testable_before_save("openai_api_key"));
        // Its domain is a parameter; the probe is a request whatever it is.
        assert!(testable_before_save("mailgun"));
        assert!(!testable_before_save("postgres"));
        assert!(!testable_before_save("sftp"));
        assert!(!testable_before_save("http_oauth2_client_credentials"));
        assert!(!testable_before_save("bedrock_api_key"));
        assert!(!testable_unsaved(
            "http_oauth2_client_credentials",
            &Probe::Token
        ));
    }
}

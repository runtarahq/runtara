// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The request builder and error envelope generated capabilities call.
//!
//! Requests go through `runtara-http` with the step's connection id, so the
//! host resolves credentials and the destination; the component never sees a
//! secret. The error envelope and `RawConnection` mirror the shims hand-written
//! agents carry. Trimmed from `runtara-agent-pipedrive`'s copy to what GraphQL
//! operations use, with Shopify's GraphQL answers added:
//!
//! - Shopify answers most failures with HTTP 200: `errors` for a request it
//!   refused or could not run (`THROTTLED` among them), and the mutation's
//!   `userErrors` for input it refused. Both fail the step; see
//!   [`decode_graphql`].
//! - A query can be sent again. A mutation that got no answer, a 5xx or an
//!   answer that cannot be read may have been carried out (a product created),
//!   so it fails as `SHOPIFY_OUTCOME_UNKNOWN` and is not retried; see
//!   [`outcome_unknown`]. A throttled mutation was not run, so it is retried.

pub use runtara_agent_kit::{
    AgentError, Body, ERROR_BODY_LIMIT, Graphql, Protocol, RawConnection, header, nullable,
    require_connection, retry_after_ms_float as retry_after_ms,
};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::HashMap;
use std::time::Duration;

/// How long [`Request::send_paced`] waits for one request, in all, and for a
/// rate limit that names no wait.
const PACED_WAIT_LIMIT_MS: u64 = 60_000;
const PACED_WAIT_DEFAULT_MS: u64 = 1_000;
const PACED_WAIT_MIN_MS: u64 = 50;

/// The field of a mutation's payload that lists the input Shopify refused.
const USER_ERRORS: &str = "userErrors";

/// Some payloads list refused input under a name of their own as well, such
/// as `orderCancelUserErrors`, which carries the error codes and replaces the
/// deprecated `userErrors`.
const OWN_USER_ERRORS: &str = "UserErrors";

pub struct Shopify;
pub type Request = runtara_agent_kit::Request<Shopify>;

impl Protocol for Shopify {
    const TIMEOUT_MS: u64 = 60_000;

    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (an order, a refund, a fulfillment, a stock change); check before sending it again"
    }

    fn can_resend(
        method: &str,
        _path: &str,
        _headers: &[(String, String)],
        graphql: Option<Graphql>,
    ) -> bool {
        match graphql {
            Some(graphql) => graphql.read,
            None => method.eq_ignore_ascii_case("GET"),
        }
    }

    fn retry_after_ms(headers: &HashMap<String, String>) -> Option<u64> {
        retry_after_ms(headers)
    }

    fn decode<T: DeserializeOwned>(
        response: &runtara_http::HttpResponse,
        _method: &str,
        path: &str,
        prefix: &str,
        resendable: bool,
    ) -> Result<T, AgentError> {
        decode(response, resendable, path, prefix)
    }

    fn decode_graphql<T: DeserializeOwned>(
        response: &runtara_http::HttpResponse,
        graphql: Graphql,
        path: &str,
        prefix: &str,
    ) -> Result<T, AgentError> {
        decode_graphql(response, graphql, path, prefix)
    }
}

/// Extension adding Shopify's rate-limit-aware [`SendPaced::send_paced`].
pub trait SendPaced {
    fn send_paced<T: DeserializeOwned>(
        self,
        connection: &RawConnection,
        prefix: &str,
    ) -> impl std::future::Future<Output = Result<T, AgentError>>;
}

impl SendPaced for Request {
    async fn send_paced<T: DeserializeOwned>(
        self,
        connection: &RawConnection,
        prefix: &str,
    ) -> Result<T, AgentError> {
        let rate_limited = format!("{prefix}_RATE_LIMITED");
        let mut waited = 0;
        loop {
            match self.clone().send(connection, prefix).await {
                Err(error) if error.code == rate_limited && waited < PACED_WAIT_LIMIT_MS => {
                    let wait = error
                        .retry_after_ms
                        .unwrap_or(PACED_WAIT_DEFAULT_MS)
                        .max(PACED_WAIT_MIN_MS)
                        .min(PACED_WAIT_LIMIT_MS - waited);
                    std::thread::sleep(Duration::from_millis(wait));
                    waited += wait;
                }
                answer => return answer,
            }
        }
    }
}

/// A request that got no response (a network error or the timeout). Retried
/// only if `repeatable`; anything else may have been carried out.
pub fn network_error(
    repeatable: bool,
    method: &str,
    path: &str,
    prefix: &str,
    cause: &str,
) -> AgentError {
    let message = format!("{prefix} {method} {path} failed: {cause}");
    if repeatable {
        AgentError::transient(format!("{prefix}_NETWORK_ERROR"), message)
    } else {
        outcome_unknown(prefix, message)
    }
}

/// A write that got no answer, a 5xx, or an answer that cannot be read:
/// Shopify may or may not have carried it out. Permanent, so the step is not
/// sent again; the workflow decides (look the product up) before retrying.
pub fn outcome_unknown(prefix: &str, message: String) -> AgentError {
    AgentError::permanent(
        format!("{prefix}_OUTCOME_UNKNOWN"),
        format!(
            "{message}. It may have been carried out (a product created or changed); \
             check before sending it again"
        ),
    )
}

/// Turns a response into JSON, or the error its status means.
///
/// - A non-2xx status is an error: 429 is transient (Shopify refused the
///   request), a 5xx is transient if the request is `repeatable` and
///   [`outcome_unknown`] otherwise, and the rest are permanent.
/// - An empty 2xx body decodes as JSON `null`.
pub fn decode<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    repeatable: bool,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    let status = response.status;
    if !(200..300).contains(&status) {
        let body: String = String::from_utf8_lossy(&response.body)
            .chars()
            .take(ERROR_BODY_LIMIT)
            .collect();
        let message = format!("{prefix} HTTP {status} at {path}: {body}");
        let err = match status {
            429 => AgentError::transient(format!("{prefix}_RATE_LIMITED"), message)
                .with_retry_after_ms(retry_after_ms(&response.headers)),
            500..=599 if repeatable => {
                AgentError::transient(format!("{prefix}_UPSTREAM_ERROR"), message)
            }
            500..=599 => outcome_unknown(prefix, message),
            401 | 403 => AgentError::permanent(format!("{prefix}_UNAUTHORIZED"), message),
            _ => AgentError::permanent(format!("{prefix}_REQUEST_FAILED"), message),
        };
        return Err(err
            .with_attr("status_code", status.to_string())
            .with_attr("path", path));
    }

    let invalid = |e: serde_json::Error| {
        let message = format!("{prefix} {path}: {e}");
        if repeatable {
            AgentError::permanent(format!("{prefix}_INVALID_RESPONSE"), message)
        } else {
            outcome_unknown(prefix, message)
        }
    };
    if response.body.iter().all(u8::is_ascii_whitespace) {
        return serde_json::from_value(Value::Null).map_err(invalid);
    }
    serde_json::from_slice(&response.body).map_err(invalid)
}

/// Reads a GraphQL answer: the value of `data.<field>`.
///
/// - `errors` fail the step. With a mutation that answered its field as well,
///   it ran, so the outcome is unknown ([`outcome_unknown`]). Otherwise
///   Shopify did not run it: `THROTTLED` is transient, with the wait Shopify's
///   cost report gives (Shopify did not run the operation); `ACCESS_DENIED`
///   is `<PREFIX>_UNAUTHORIZED`; `INTERNAL_SERVER_ERROR` is transient for a
///   query and [`outcome_unknown`] for a mutation; the rest are
///   `<PREFIX>_GRAPHQL_ERROR`.
/// - A non-empty `userErrors` in the field's value, or a list named like
///   `orderCancelUserErrors`, is `<PREFIX>_VALIDATION_ERROR`: Shopify refused
///   the input and changed nothing.
/// - A `null` field is `<PREFIX>_NOT_FOUND` for a query (`product(id:)` of an
///   unknown id), and [`outcome_unknown`] for a mutation.
pub fn decode_graphql<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    graphql: Graphql,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    let envelope: Value = decode(response, graphql.read, path, prefix)?;
    let unreadable = |message: String| {
        if graphql.read {
            AgentError::permanent(format!("{prefix}_INVALID_RESPONSE"), message)
        } else {
            outcome_unknown(prefix, message)
        }
    };
    let Value::Object(envelope) = envelope else {
        return Err(unreadable(format!(
            "{prefix} {path}: the answer is no GraphQL response"
        )));
    };

    if let Some(errors) = envelope.get("errors").filter(|errors| match errors {
        Value::Array(list) => !list.is_empty(),
        Value::Null => false,
        _ => true,
    }) {
        // A mutation that answered its field as well ran: the errors are of
        // a part of the answer (a field the app may not read), not a refusal.
        let ran = !graphql.read
            && envelope
                .get("data")
                .and_then(|data| data.get(graphql.field))
                .is_some_and(|value| !value.is_null());
        if ran {
            return Err(outcome_unknown(
                prefix,
                format!(
                    "{prefix} `{}` answered with errors as well: {}",
                    graphql.field,
                    graphql_messages(errors)
                ),
            )
            .with_attr_value("errors", errors.clone()));
        }
        return Err(graphql_error(
            errors,
            envelope.get("extensions"),
            graphql.read,
            prefix,
        ));
    }

    let value = envelope
        .get("data")
        .and_then(|data| data.get(graphql.field))
        .cloned()
        .unwrap_or(Value::Null);
    if value.is_null() {
        let message = format!("{prefix}: `{}` is null in the answer", graphql.field);
        return Err(if graphql.read {
            AgentError::permanent(
                format!("{prefix}_NOT_FOUND"),
                format!("{message}: nothing was found"),
            )
            .with_attr("field", graphql.field)
        } else {
            outcome_unknown(prefix, message)
        });
    }

    if let Some(user_errors) = refused_input(&value) {
        let messages: Vec<&str> = user_errors
            .iter()
            .filter_map(|error| error.get("message").and_then(Value::as_str))
            .collect();
        return Err(AgentError::permanent(
            format!("{prefix}_VALIDATION_ERROR"),
            format!(
                "{prefix} refused the input of `{}`: {}",
                graphql.field,
                messages.join("; ")
            ),
        )
        .with_attr_value("user_errors", Value::Array(user_errors.clone())));
    }

    serde_json::from_value(value)
        .map_err(|e| unreadable(format!("{prefix} `{}`: {e}", graphql.field)))
}

/// The input a mutation's payload says Shopify refused: a non-empty list under
/// `userErrors` or under a name ending in `UserErrors`. A list of the
/// payload's own name is preferred, since it carries codes and Shopify fills
/// both with the same errors.
fn refused_input(value: &Value) -> Option<&Vec<Value>> {
    let payload = value.as_object()?;
    let listed = |key: &String| {
        payload
            .get(key)
            .and_then(Value::as_array)
            .filter(|list| !list.is_empty())
    };
    payload
        .keys()
        .filter(|key| key.as_str() != USER_ERRORS && key.ends_with(OWN_USER_ERRORS))
        .find_map(listed)
        .or_else(|| listed(&USER_ERRORS.to_string()))
}

/// The messages of a GraphQL `errors` list, joined; the list itself when it
/// has none.
fn graphql_messages(errors: &Value) -> String {
    let list = errors.as_array().map(Vec::as_slice).unwrap_or_default();
    let messages: Vec<&str> = list
        .iter()
        .filter_map(|error| error.get("message").and_then(Value::as_str))
        .collect();
    if messages.is_empty() {
        errors.to_string()
    } else {
        messages.join("; ")
    }
}

/// The error a GraphQL `errors` list means.
fn graphql_error(
    errors: &Value,
    extensions: Option<&Value>,
    read: bool,
    prefix: &str,
) -> AgentError {
    let list = errors.as_array().map(Vec::as_slice).unwrap_or_default();
    let codes: Vec<&str> = list
        .iter()
        .filter_map(|error| error.pointer("/extensions/code").and_then(Value::as_str))
        .collect();
    let message: String = format!("{prefix} GraphQL error: {}", graphql_messages(errors))
        .chars()
        .take(ERROR_BODY_LIMIT)
        .collect();
    let has = |code: &str| codes.contains(&code);
    let err = if has("THROTTLED") {
        AgentError::transient(format!("{prefix}_RATE_LIMITED"), message)
            .with_retry_after_ms(extensions.and_then(throttle_wait_ms))
    } else if has("ACCESS_DENIED") {
        AgentError::permanent(format!("{prefix}_UNAUTHORIZED"), message)
    } else if has("INTERNAL_SERVER_ERROR") && read {
        AgentError::transient(format!("{prefix}_UPSTREAM_ERROR"), message)
    } else if has("INTERNAL_SERVER_ERROR") {
        outcome_unknown(prefix, message)
    } else {
        AgentError::permanent(format!("{prefix}_GRAPHQL_ERROR"), message)
    };
    err.with_attr_value("errors", errors.clone())
}

/// How long until Shopify's bucket holds the points the operation asked for:
/// `(requestedQueryCost - currentlyAvailable) / restoreRate` seconds, from the
/// cost report Shopify sends with a throttled answer.
fn throttle_wait_ms(extensions: &Value) -> Option<u64> {
    let cost = extensions.get("cost")?;
    let requested = cost.get("requestedQueryCost")?.as_f64()?;
    let status = cost.get("throttleStatus")?;
    let available = status.get("currentlyAvailable")?.as_f64()?;
    let rate = status.get("restoreRate")?.as_f64()?;
    if rate <= 0.0 {
        return None;
    }
    let seconds = ((requested - available) / rate).max(0.0);
    Some((seconds * 1000.0).ceil() as u64)
}

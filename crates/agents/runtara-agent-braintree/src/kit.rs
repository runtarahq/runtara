// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The request builder and error envelope generated capabilities call.
//!
//! Requests go through `runtara-http` with the step's connection id, so the
//! host resolves credentials and the destination; the component never sees a
//! secret. The error envelope and `RawConnection` mirror the shims hand-written
//! agents carry. Adapted from `runtara-agent-shopify`'s GraphQL copy to
//! Braintree's answers:
//!
//! - Every request names the API version the generated types describe
//!   ([`BRAINTREE_VERSION`]), which Braintree requires.
//! - Braintree answers a failure with HTTP 200 and an `errors` list, each
//!   error classed by `extensions.errorClass`; see [`decode_graphql`].
//! - A declined charge is no error to Braintree: it answers the transaction,
//!   with a status that says so. The step fails all the same
//!   (`<PREFIX>_PAYMENT_DECLINED`), so a workflow never reads it as paid.
//! - A query can be sent again. A mutation that got no answer, a 5xx or an
//!   answer that cannot be read may have been carried out (a card charged),
//!   so it fails as `<PREFIX>_OUTCOME_UNKNOWN` and is not retried; see
//!   [`outcome_unknown`].

pub use runtara_agent_kit::{
    AgentError, Body, ERROR_BODY_LIMIT, Graphql, Protocol, RawConnection, header, nullable,
    require_connection, retry_after_ms_float as retry_after_ms,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::HashMap;

/// The `Braintree-Version` every request sends: the date of the schema the
/// generated types are read from, so the API answers in that shape.
pub const BRAINTREE_VERSION: &str = "2026-11-10";

/// The statuses that say a payment, refund, settlement or card verification
/// was refused: the processor declined it, the gateway rejected it, it
/// failed, or (in the sandbox's settle) settlement was declined.
const DECLINED_STATUSES: &[&str] = &[
    "PROCESSOR_DECLINED",
    "GATEWAY_REJECTED",
    "FAILED",
    "SETTLEMENT_DECLINED",
];

/// The mutations whose answer is a payment they made or settled, or the card
/// verification they ran, which a declined status fails. Another mutation
/// may answer a transaction too (`createTransactionPackageTracking` answers
/// the one it tracks), whose status says nothing of what the mutation did.
const PAYMENT_MUTATIONS: &[&str] = &[
    "chargePaymentMethod",
    "authorizePaymentMethod",
    "captureTransaction",
    "refundTransaction",
    "reverseTransaction",
    "sandboxSettleTransaction",
    "vaultPaymentMethod",
];

/// The fields of a payment mutation's payload that hold what it made: a
/// transaction, a refund, a reversal (either of the two), or the
/// verification `vaultPaymentMethod` runs before it stores a card.
const PAYMENT_FIELDS: &[&str] = &["transaction", "refund", "reversal", "verification"];

/// The `legacyCode` of a request sent again with an idempotency key while the
/// first request with that key is still being processed
/// (`ApiRequestKeyIsInFlight` in Braintree's SDKs). The first request may
/// still complete: sent again once it has, the same key answers its result.
const API_REQUEST_KEY_IN_FLIGHT: &str = "915233";

/// How long to wait before sending a request again whose key is in flight.
const IN_FLIGHT_RETRY_MS: u64 = 2_000;

pub struct Braintree;
pub type Request = runtara_agent_kit::Request<Braintree>;

impl Protocol for Braintree {
    const TIMEOUT_MS: u64 = 60_000;
    const EXTRA_HEADERS: &'static [(&'static str, &'static str)] =
        &[("Braintree-Version", BRAINTREE_VERSION)];

    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (a charge, a refund, a vault write); check before sending it again"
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
/// Braintree may or may not have carried it out. Permanent, so the step is
/// not sent again; the workflow decides (look it up first) before retrying.
/// Only the payment operations take an idempotency key, which makes sending
/// them again safe.
pub fn outcome_unknown(prefix: &str, message: String) -> AgentError {
    AgentError::permanent(
        format!("{prefix}_OUTCOME_UNKNOWN"),
        format!(
            "{}. It may have been carried out (a payment made or refunded, a record \
             created or changed); look it up before retrying. A charge, authorization, \
             capture, refund or reversal sent again with the same idempotency key answers \
             the first request's result instead of running again",
            message.trim_end_matches('.')
        ),
    )
}

/// Turns a response into JSON, or the error its status means.
///
/// - A non-2xx status is an error: 429 is transient (Braintree refused the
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
/// - A payment mutation (one of [`PAYMENT_MUTATIONS`]) whose transaction,
///   refund, reversal or card verification has a declined status
///   (`PROCESSOR_DECLINED`, `GATEWAY_REJECTED`, `FAILED`,
///   `SETTLEMENT_DECLINED`) is `<PREFIX>_PAYMENT_DECLINED`: Braintree made
///   the transaction or ran the verification, and it was refused. Its ID,
///   status and the processor's response are attributes. This holds whether
///   or not the answer has `errors` as well: a declined payment is a known
///   outcome (a vault whose verification failed stores nothing).
/// - Otherwise `errors` fail the step. With a mutation that answered its
///   field as well, it ran, so the outcome is unknown ([`outcome_unknown`]),
///   unless every error is a `VALIDATION` error at a field the answer holds
///   as `null`: Braintree refused what that field would have been, and made
///   nothing. Otherwise Braintree did not run it, and the error is what its
///   `errorClass` says ([`graphql_error`]).
/// - A `null` field is `<PREFIX>_NOT_FOUND` for a query (`node(id:)` of an
///   unknown id), and [`outcome_unknown`] for a mutation. So is an empty
///   object for a query: `node(id:)` of an object of another type than the
///   operation asks for (a customer's ID given for a transaction) answers
///   none of its fields.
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

    let value = envelope
        .get("data")
        .and_then(|data| data.get(graphql.field))
        .cloned()
        .unwrap_or(Value::Null);
    let errors = envelope.get("errors").filter(|errors| match errors {
        Value::Array(list) => !list.is_empty(),
        Value::Null => false,
        _ => true,
    });

    // A declined payment is a known outcome, errors or not.
    if !graphql.read
        && PAYMENT_MUTATIONS.contains(&graphql.field)
        && let Some(declined) = declined_payment(&value, graphql.field, prefix)
    {
        return Err(match errors {
            Some(errors) => declined.with_attr_value("errors", errors.clone()),
            None => declined,
        });
    }

    if let Some(errors) = errors {
        // A mutation that answered its field as well ran: the errors are of a
        // part of the answer, not a refusal. Unless each error refuses a part
        // the answer holds as null, which was then never made.
        if !graphql.read && !value.is_null() && !refused_in_place(errors, &envelope) {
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
        return Err(graphql_error(errors, graphql, prefix));
    }

    let nothing = value.is_null()
        || (graphql.read && value.as_object().is_some_and(serde_json::Map::is_empty));
    if nothing {
        let message = if value.is_null() {
            format!("{prefix}: `{}` is null in the answer", graphql.field)
        } else {
            format!(
                "{prefix}: `{}` names an object of another type than the one asked for",
                graphql.field
            )
        };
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

    serde_json::from_value(value)
        .map_err(|e| unreadable(format!("{prefix} `{}`: {e}", graphql.field)))
}

/// Whether every error of a mutation's answer is a `VALIDATION` error whose
/// `path` names a field the answer holds as `null` (`vaultPaymentMethod`'s
/// `paymentMethod` when Braintree refused to store it): what Braintree
/// refused was not made. An error without a path, of another class, or at a
/// field with a value says nothing of that.
fn refused_in_place(errors: &Value, envelope: &serde_json::Map<String, Value>) -> bool {
    let Some(list) = errors.as_array().filter(|list| !list.is_empty()) else {
        return false;
    };
    let Some(data) = envelope.get("data") else {
        return false;
    };
    list.iter().all(|error| {
        let validation = error
            .pointer("/extensions/errorClass")
            .and_then(Value::as_str)
            == Some("VALIDATION");
        let Some(path) = error.get("path").and_then(Value::as_array) else {
            return false;
        };
        let mut at = data;
        for step in path {
            let next = match step {
                Value::String(key) => at.get(key),
                Value::Number(index) => index.as_u64().and_then(|i| at.get(i as usize)),
                _ => None,
            };
            match next {
                Some(value) => at = value,
                None => return false,
            }
        }
        validation && !path.is_empty() && at.is_null()
    })
}

/// The error a mutation's payload means when what it made was refused: a
/// transaction, refund, reversal or card verification in one of
/// [`DECLINED_STATUSES`].
fn declined_payment(payload: &Value, field: &str, prefix: &str) -> Option<AgentError> {
    let (key, payment, status) = PAYMENT_FIELDS.iter().find_map(|key| {
        let payment = payload.get(*key)?;
        let status = payment.get("status")?.as_str()?;
        DECLINED_STATUSES
            .contains(&status)
            .then_some((*key, payment, status))
    })?;
    // A verification's response is `processorResponse`; a payment's,
    // `processorAuthorizationResponse`.
    let response = payment
        .get("processorAuthorizationResponse")
        .or_else(|| payment.get("processorResponse"))
        .filter(|response| !response.is_null());
    let code = response
        .and_then(|r| r.get("legacyCode"))
        .and_then(Value::as_str);
    let reason = response
        .and_then(|r| r.get("message"))
        .and_then(Value::as_str);
    let detail = match (code, reason) {
        (Some(code), Some(reason)) => format!(" ({code} {reason})"),
        (None, Some(reason)) => format!(" ({reason})"),
        (Some(code), None) => format!(" ({code})"),
        (None, None) => String::new(),
    };
    let mut err = AgentError::permanent(
        format!("{prefix}_PAYMENT_DECLINED"),
        format!("{prefix} refused `{field}`: {status}{detail}"),
    )
    .with_attr("status", status);
    if let Some(id) = payment.get("id").and_then(Value::as_str) {
        let name = if key == "verification" {
            "verification_id"
        } else {
            "transaction_id"
        };
        err = err.with_attr(name, id);
    }
    if let Some(reason) = payment
        .get("gatewayRejectionReason")
        .and_then(Value::as_str)
    {
        err = err.with_attr("gateway_rejection_reason", reason);
    }
    if let Some(code) = code {
        err = err.with_attr("processor_response_code", code);
    }
    if let Some(reason) = reason {
        err = err.with_attr("processor_response_message", reason);
    }
    Some(err)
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

/// The error a GraphQL `errors` list means, by the `extensions.errorClass`
/// Braintree gives each error:
///
/// - `RESOURCE_LIMIT`: transient `<PREFIX>_RATE_LIMITED`. Braintree did not
///   run the request (it does not even count an idempotency key so refused).
/// - `AUTHENTICATION`, `AUTHORIZATION` (or a bare `UNAUTHORIZED` code):
///   `<PREFIX>_UNAUTHORIZED`.
/// - `INTERNAL`, `SERVICE_AVAILABILITY`: transient `<PREFIX>_UPSTREAM_ERROR`
///   for a query, [`outcome_unknown`] for a mutation.
/// - `NOT_FOUND`: `<PREFIX>_NOT_FOUND`.
/// - `VALIDATION` with the code of an idempotency key whose first request is
///   still in flight ([`API_REQUEST_KEY_IN_FLIGHT`]): transient
///   `<PREFIX>_REQUEST_IN_FLIGHT`, sent again after a wait. The same key with
///   other input is a validation error like any other.
/// - `VALIDATION`: `<PREFIX>_VALIDATION_ERROR`, Braintree refused the input
///   and changed nothing; each error's `inputPath` and `legacyCode` are kept.
/// - Anything else (`UNSUPPORTED_CLIENT`, `NOT_IMPLEMENTED`):
///   `<PREFIX>_GRAPHQL_ERROR`.
fn graphql_error(errors: &Value, graphql: Graphql, prefix: &str) -> AgentError {
    let list = errors.as_array().map(Vec::as_slice).unwrap_or_default();
    let classes: Vec<&str> = list
        .iter()
        .filter_map(|error| {
            error
                .pointer("/extensions/errorClass")
                .or_else(|| error.pointer("/extensions/code"))
                .and_then(Value::as_str)
        })
        .collect();
    let message: String = format!("{prefix} GraphQL error: {}", graphql_messages(errors))
        .chars()
        .take(ERROR_BODY_LIMIT)
        .collect();
    let has = |class: &str| classes.contains(&class);
    let in_flight = list
        .iter()
        .any(|error| match error.pointer("/extensions/legacyCode") {
            Some(Value::String(code)) => code == API_REQUEST_KEY_IN_FLIGHT,
            Some(Value::Number(code)) => code.to_string() == API_REQUEST_KEY_IN_FLIGHT,
            _ => false,
        });
    let err = if has("RESOURCE_LIMIT") {
        AgentError::transient(format!("{prefix}_RATE_LIMITED"), message)
    } else if has("AUTHENTICATION") || has("AUTHORIZATION") || has("UNAUTHORIZED") {
        AgentError::permanent(format!("{prefix}_UNAUTHORIZED"), message)
    } else if has("INTERNAL") || has("SERVICE_AVAILABILITY") {
        if graphql.read {
            AgentError::transient(format!("{prefix}_UPSTREAM_ERROR"), message)
        } else {
            outcome_unknown(prefix, message)
        }
    } else if has("NOT_FOUND") {
        AgentError::permanent(format!("{prefix}_NOT_FOUND"), message)
            .with_attr("field", graphql.field)
    } else if in_flight {
        AgentError::transient(format!("{prefix}_REQUEST_IN_FLIGHT"), message)
            .with_retry_after_ms(Some(IN_FLIGHT_RETRY_MS))
    } else if has("VALIDATION") {
        let refused: Vec<Value> = list
            .iter()
            .filter_map(|error| {
                let extensions = error.get("extensions")?;
                Some(json!({
                    "message": error.get("message").cloned().unwrap_or(Value::Null),
                    "inputPath": extensions.get("inputPath").cloned().unwrap_or(Value::Null),
                    "legacyCode": extensions.get("legacyCode").cloned().unwrap_or(Value::Null),
                }))
            })
            .collect();
        AgentError::permanent(format!("{prefix}_VALIDATION_ERROR"), message)
            .with_attr_value("validation_errors", Value::Array(refused))
    } else {
        AgentError::permanent(format!("{prefix}_GRAPHQL_ERROR"), message)
    };
    err.with_attr_value("errors", errors.clone())
}

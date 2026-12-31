// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Google Sheets HTTP request builder and response decoding.
//!
//! Requests go through the google_oauth connection: the Sheets API on its
//! `sheets` endpoint (`sheets.googleapis.com`), listing spreadsheets through
//! Drive on its base URL (`www.googleapis.com`).
//!
//! Google answers errors as `{"error": {"code", "message", "status",
//! "errors": [{"reason"}], "details": [{"reason"}]}}`. Sheets allows 60 reads
//! and 60 writes a minute per user: a 429 (or a 403 `rateLimitExceeded`) is
//! transient. A range Sheets cannot read, most often a sheet name that is not
//! in the spreadsheet, is a 400 "Unable to parse range".
//!
//! Sent again after an unknown outcome: reads, and writes that give the same
//! result twice (values set or cleared). Never: an append (it would add the
//! rows twice), a structural batch update (a sheet added or rows deleted
//! twice), a new spreadsheet.

pub use runtara_agent_kit::{
    AgentError, Body, ParamValue, Protocol, RawConnection,
    default_retry_after_ms as retry_after_ms, encode_path, header, is_json, nullable,
    require_connection,
};
use runtara_agent_kit::{
    ProxyErrorHints, decode_proxy_error, default_decode_error, format_http_message,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

pub const PREFIX: &str = "GOOGLE_SHEETS";

/// The google_oauth connection's endpoint for the Sheets API.
pub const ENDPOINT: &str = "sheets";

const PROXY_HINTS: ProxyErrorHints = ProxyErrorHints {
    ignore_if_keys: &[],
    auth_permanent: "Google rejected the connection's authorization — authorize the connection again (an app left in Testing on Google's consent screen has its authorization expire after 7 days)",
    auth_transient: "No access token could be obtained, so nothing was sent to Google",
};

pub struct Sheets;
pub type Request = runtara_agent_kit::Request<Sheets>;

/// A request to the Sheets API, through the connection's `sheets` endpoint.
pub fn sheets(method: &'static str, path: impl Into<String>) -> Request {
    Request::new(method, path.into()).endpoint(ENDPOINT)
}

/// A request to the Drive API, on the connection's base URL.
pub fn drive(method: &'static str, path: impl Into<String>) -> Request {
    Request::new(method, path.into())
}

/// Whether sending `method` to `path` again gives the same result.
pub fn is_repeatable(method: &str, path: &str) -> bool {
    if method.eq_ignore_ascii_case("GET") || method.eq_ignore_ascii_case("PUT") {
        return true;
    }
    method.eq_ignore_ascii_case("POST")
        && (path.ends_with(":clear")
            || path.ends_with("/values:batchClear")
            || path.ends_with("/values:batchUpdate")
            || path.ends_with("/values:batchGet"))
}

/// What Google's error body says.
#[derive(Debug, Default, PartialEq)]
pub struct GoogleError {
    pub message: Option<String>,
    pub status: Option<String>,
    /// `errors[].reason` and `details[].reason`.
    pub reasons: Vec<String>,
}

pub fn parse_google_error(body: &[u8]) -> Option<GoogleError> {
    let parsed: Value = serde_json::from_slice(body).ok()?;
    let error = parsed.get("error")?.as_object()?;
    let text = |key: &str| error.get(key).and_then(Value::as_str).map(str::to_string);
    let mut reasons = Vec::new();
    for list in ["errors", "details"] {
        for item in error
            .get(list)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(reason) = item.get("reason").and_then(Value::as_str) {
                reasons.push(reason.to_string());
            }
        }
    }
    Some(GoogleError {
        message: text("message"),
        status: text("status"),
        reasons,
    })
}

/// The API a path is of, as the Google Cloud Console names it.
fn api_name(path: &str) -> &'static str {
    if path.starts_with("/drive/") {
        "Google Drive API"
    } else {
        "Google Sheets API"
    }
}

impl Protocol for Sheets {
    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (rows appended or deleted, a sheet added, a spreadsheet created); check the spreadsheet before sending it again"
    }

    fn can_resend(
        method: &str,
        path: &str,
        _headers: &[(String, String)],
        _graphql: Option<runtara_agent_kit::Graphql>,
    ) -> bool {
        is_repeatable(method, path)
    }

    fn write_record_id(body: &[u8]) -> Option<(&'static str, String)> {
        let parsed: Value = serde_json::from_slice(body).ok()?;
        let id = parsed.get("spreadsheetId")?.as_str()?;
        Some(("spreadsheet_id", id.to_string()))
    }

    fn format_error_body(_status: u16, body: &[u8]) -> String {
        match parse_google_error(body).and_then(|e| e.message) {
            Some(message) => message,
            None => runtara_agent_kit::truncate_body(body),
        }
    }

    fn decode_error(
        response: &runtara_http::HttpResponse,
        method: &str,
        path: &str,
        prefix: &str,
        resendable: bool,
    ) -> AgentError {
        if let Some(err) =
            decode_proxy_error::<Self>(response, path, prefix, resendable, &PROXY_HINTS)
        {
            return err;
        }
        let status = response.status;
        let google = parse_google_error(&response.body).unwrap_or_default();
        let has = |reason: &str| google.reasons.iter().any(|r| r == reason);
        let said = google.message.clone().unwrap_or_default();
        // Google's message ends in a period; a hint after it adds its own.
        let message = || {
            format_http_message(
                prefix,
                status,
                path,
                Self::format_error_body(status, &response.body).trim_end_matches('.'),
            )
        };
        let err = match status {
            403 if has("accessNotConfigured") || has("SERVICE_DISABLED") => AgentError::permanent(
                format!("{prefix}_API_DISABLED"),
                format!(
                    "{}. Enable the {} in the Google Cloud project of the connection's OAuth client (APIs & Services → Library)",
                    message(),
                    api_name(path)
                ),
            ),
            403 | 429
                if has("rateLimitExceeded")
                    || has("userRateLimitExceeded")
                    || has("RATE_LIMIT_EXCEEDED")
                    || status == 429 =>
            {
                AgentError::transient(format!("{prefix}_RATE_LIMITED"), message())
                    .with_retry_after_ms(retry_after_ms(&response.headers))
            }
            403 if has("ACCESS_TOKEN_SCOPE_INSUFFICIENT") || has("insufficientPermissions") => {
                AgentError::permanent(
                    format!("{prefix}_FORBIDDEN"),
                    format!(
                        "{}. The connection's scopes do not allow this — add https://www.googleapis.com/auth/spreadsheets (and, to list spreadsheets, https://www.googleapis.com/auth/drive.metadata.readonly) to the connection's Scopes and authorize it again",
                        message()
                    ),
                )
            }
            403 => AgentError::permanent(
                format!("{prefix}_FORBIDDEN"),
                format!(
                    "{}. The connected Google account cannot open this spreadsheet: share it with that account",
                    message()
                ),
            ),
            404 => AgentError::permanent(
                format!("{prefix}_NOT_FOUND"),
                format!(
                    "{}. No spreadsheet with this ID, or it is not shared with the connected account",
                    message()
                ),
            ),
            400 if said.starts_with("Unable to parse range") => AgentError::permanent(
                format!("{prefix}_INVALID_RANGE"),
                format!(
                    "{}. Check that the sheet (tab) name is in the spreadsheet, spelled as it is there",
                    message()
                ),
            ),
            _ => {
                return with_status(
                    default_decode_error::<Self>(response, method, path, prefix, resendable),
                    &google,
                );
            }
        };
        with_status(
            err.with_attr("status_code", status.to_string())
                .with_attr("path", path),
            &google,
        )
    }
}

fn with_status(err: AgentError, google: &GoogleError) -> AgentError {
    match &google.status {
        Some(status) => err.with_attr("google_status", status.clone()),
        None => err,
    }
}

pub fn network_error(method: &str, path: &str, prefix: &str, cause: &str) -> AgentError {
    runtara_agent_kit::network_error::<Sheets>(
        method,
        path,
        prefix,
        cause,
        is_repeatable(method, path),
    )
}

pub fn decode<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    Sheets::decode(response, method, path, prefix, is_repeatable(method, path))
}

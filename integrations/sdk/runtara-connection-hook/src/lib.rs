// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! A connection type's hook (hook API 1), as runtara runs it.
//!
//! A hook is a WASI command (`wasm32-wasip2`) shipped beside its type's
//! declaration as `runtara_connection_<id>.wasm`. The engine places it on a
//! runner as a guest of its own, where it has no files, no sockets and no
//! secret: only the workflow API its runner serves it.
//!
//! 1. It reads its [`HookInput`] (`GET /v1/run/input`).
//! 2. It may ask the provider, as its connection, through [`Connection`]
//!    (`POST /v1/http`): seal attaches the authorization just granted, which
//!    the hook never sees, and sends it only where the type's declaration
//!    says.
//! 3. It posts its [`HookOutput`] (`POST /v1/run/outcome`): the fields it
//!    writes (each one the declaration says the hook writes, matching its
//!    pattern), the account to show whoever confirms the authorization, or
//!    why the authorization cannot be used.
//!
//! Write a hook as a function of the input and the connection, and call
//! [`main`] from the command's `main`; test the function natively with a
//! [`Connection`] of your own.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The hook API this crate speaks.
pub const HOOK_API: u32 = 1;

/// When a hook runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    /// Before the code is exchanged: check the callback, ask nothing.
    Callback,
    /// After: find the account the authorization is for.
    Authorized,
}

/// What a hook is given.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookInput {
    pub hook_api: u32,
    pub phase: Phase,
    pub integration_id: String,
    pub connection_id: String,
    /// The connection's fields that are no secret.
    pub params: Map<String, Value>,
    /// The callback's query parameters but its code and state.
    pub callback: Map<String, Value>,
    /// Claims of the access token, as the declaration names them.
    pub claims: Map<String, Value>,
    /// Whether a member confirms the authorization afterwards.
    pub confirmed_later: bool,
}

impl HookInput {
    /// The field `name`, as text.
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params.get(name).and_then(Value::as_str)
    }
}

/// What a hook hands back.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookOutput {
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub fields: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<Account>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<Refusal>,
}

impl HookOutput {
    /// The authorization cannot be used, for `message`.
    pub fn refused(message: impl Into<String>) -> Self {
        Self {
            error: Some(Refusal {
                message: message.into(),
            }),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub display: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Refusal {
    pub message: String,
}

/// A provider's answer.
#[derive(Debug, Clone)]
pub struct Reply {
    pub status: u16,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn json(&self) -> Result<Value, String> {
        serde_json::from_slice(&self.body).map_err(|error| error.to_string())
    }
}

/// The hook's connection: requests to its provider, as it.
pub trait Connection {
    /// GETs `url` (absolute, or a path below the type's base URL), asking
    /// for JSON.
    fn get(&self, url: &str) -> Result<Reply, String>;
}

/// Runs `hook` as the guest's command: reads its input, gives it the
/// connection, posts what it hands back. A hook that fails (an `Err`) fails
/// the authorization as one that could not be finished.
#[cfg(target_os = "wasi")]
pub fn main(
    hook: impl FnOnce(&HookInput, &dyn Connection) -> Result<HookOutput, String>,
) -> std::process::ExitCode {
    let run = || -> Result<(), String> {
        let input: HookInput =
            serde_json::from_slice(&api::call("GET", "/v1/run/input", &[], None)?.1)
                .map_err(|error| format!("the hook's input: {error}"))?;
        if input.hook_api != HOOK_API {
            return Err(format!("hook API {} is not {HOOK_API}", input.hook_api));
        }
        let output = hook(
            &input,
            &api::Workflow {
                connection_id: input.connection_id.clone(),
            },
        )?;
        let body = serde_json::to_vec(&output).map_err(|error| error.to_string())?;
        api::call(
            "POST",
            "/v1/run/outcome",
            &[("Runtara-Outcome", "completed".to_owned())],
            Some(body),
        )
        .map(|_| ())
    };
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("connection hook: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "wasi")]
mod api {
    //! Blocking workflow API calls over `wasi:http` 0.2.
    use wasi::http::outgoing_handler;
    use wasi::http::types::{Fields, Method, OutgoingBody, OutgoingRequest, Scheme};

    const HOST: &str = "api.runtara.internal";

    static NEXT_KEY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

    pub(crate) struct Workflow {
        pub(crate) connection_id: String,
    }

    impl super::Connection for Workflow {
        fn get(&self, url: &str) -> Result<super::Reply, String> {
            let meta = serde_json::json!({
                "method": "GET",
                "destination": {"connection": {"connectionId": self.connection_id, "url": url}},
                "headers": [["accept", "application/json"]],
            });
            let (headers, body) = call(
                "POST",
                "/v1/http",
                &[("Runtara-Outbound", meta.to_string())],
                None,
            )?;
            let status = headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("runtara-upstream-status"))
                .and_then(|(_, value)| value.parse().ok())
                .ok_or("the provider's status is missing")?;
            Ok(super::Reply { status, body })
        }
    }

    /// `method` `path` on the workflow API: the response's headers and body,
    /// or why the call failed (a status other than 2xx among them).
    pub(crate) fn call(
        method: &str,
        path: &str,
        extra: &[(&str, String)],
        body: Option<Vec<u8>>,
    ) -> Result<(Vec<(String, String)>, Vec<u8>), String> {
        let headers = Fields::new();
        let append = |name: &str, value: &[u8]| {
            headers
                .append(name, &value.to_vec())
                .map_err(|error| format!("{error:?}"))
        };
        if method != "GET" {
            let key = format!(
                "hook-{}",
                NEXT_KEY.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            );
            append("idempotency-key", key.as_bytes())?;
        }
        for (name, value) in extra {
            append(name, value.as_bytes())?;
        }
        if let Some(body) = &body {
            append("Content-Length", body.len().to_string().as_bytes())?;
        }
        let request = OutgoingRequest::new(headers);
        let method = if method == "GET" {
            Method::Get
        } else {
            Method::Post
        };
        request
            .set_method(&method)
            .and_then(|()| request.set_scheme(Some(&Scheme::Http)))
            .and_then(|()| request.set_authority(Some(HOST)))
            .and_then(|()| request.set_path_with_query(Some(path)))
            .map_err(|()| format!("{path}: an invalid request"))?;
        let outgoing = request.body().map_err(|()| "request body".to_owned())?;
        let future = outgoing_handler::handle(request, None)
            .map_err(|error| format!("{path}: {error:?}"))?;
        if let Some(body) = body {
            let stream = outgoing.write().map_err(|()| "request stream".to_owned())?;
            for chunk in body.chunks(4096) {
                stream
                    .blocking_write_and_flush(chunk)
                    .map_err(|error| format!("{path}: writing: {error:?}"))?;
            }
            drop(stream);
        }
        OutgoingBody::finish(outgoing, None).map_err(|error| format!("{path}: {error:?}"))?;
        future.subscribe().block();
        let response = future
            .get()
            .ok_or_else(|| format!("{path}: no response"))?
            .map_err(|()| format!("{path}: no response"))?
            .map_err(|error| format!("{path}: {error:?}"))?;
        let status = response.status();
        let headers: Vec<(String, String)> = response
            .headers()
            .entries()
            .into_iter()
            .map(|(name, value)| (name, String::from_utf8_lossy(&value).into_owned()))
            .collect();
        let incoming = response
            .consume()
            .map_err(|()| format!("{path}: no body"))?;
        let stream = incoming.stream().map_err(|()| format!("{path}: no body"))?;
        let mut bytes = Vec::new();
        loop {
            match stream.blocking_read(64 * 1024) {
                Ok(chunk) => bytes.extend_from_slice(&chunk),
                Err(wasi::io::streams::StreamError::Closed) => break,
                Err(error) => return Err(format!("{path}: reading: {error:?}")),
            }
        }
        if !(200..300).contains(&status) {
            return Err(format!(
                "{path}: {status}: {}",
                String::from_utf8_lossy(&bytes[..bytes.len().min(300)])
            ));
        }
        Ok((headers, bytes))
    }
}

/// A [`Connection`] answering from a table, for testing a hook natively.
#[derive(Default)]
pub struct Recorded {
    answers: Vec<(String, Reply)>,
    asked: std::cell::RefCell<Vec<String>>,
}

impl Recorded {
    /// Answers `url` with `status` and `body`.
    pub fn answer(mut self, url: &str, status: u16, body: Value) -> Self {
        self.answers.push((
            url.to_owned(),
            Reply {
                status,
                body: serde_json::to_vec(&body).unwrap_or_default(),
            },
        ));
        self
    }

    /// The URLs asked for, in order.
    pub fn asked(&self) -> Vec<String> {
        self.asked.borrow().clone()
    }
}

impl Connection for Recorded {
    fn get(&self, url: &str) -> Result<Reply, String> {
        self.asked.borrow_mut().push(url.to_owned());
        self.answers
            .iter()
            .find(|(known, _)| known == url)
            .map(|(_, reply)| reply.clone())
            .ok_or_else(|| format!("nothing recorded for {url}"))
    }
}

/// An input for testing a hook natively.
pub fn input(phase: Phase, params: Value, callback: Value, claims: Value) -> HookInput {
    let object = |value: Value| value.as_object().cloned().unwrap_or_default();
    HookInput {
        hook_api: HOOK_API,
        phase,
        integration_id: String::new(),
        connection_id: "conn".to_owned(),
        params: object(params),
        callback: object(callback),
        claims: object(claims),
        confirmed_later: false,
    }
}

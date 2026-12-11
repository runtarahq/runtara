// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Real agents on the runner make typed outbound calls through the server's
//! outbound service, with no direct network: typed fields, the tenant's
//! identity, a connection by its opaque id, public URLs, deadlines and host
//! errors. Needs the components (`scripts/build-agent-components.sh`) and
//! `cargo build -p runtara-run`.

use runtara_component_host::outbound_http::{
    self, Destination, OutboundContext, OutboundError, OutboundHttpHost, RequestOptions, Response,
};
use runtara_test_runner::capability::{Call, Tested};
use runtara_test_runner::{HostServices, Settings, TestRunner};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Service {
    calls: Mutex<Vec<(OutboundContext, RequestOptions)>>,
}

#[async_trait::async_trait]
impl OutboundHttpHost for Service {
    async fn request(
        &self,
        context: &OutboundContext,
        request: RequestOptions,
    ) -> Result<Response, OutboundError> {
        self.calls
            .lock()
            .unwrap()
            .push((context.clone(), request.clone()));
        let url = match &request.destination {
            Destination::Public(url) => url,
            Destination::Connection(connection) => &connection.url,
        };
        if url.ends_with("/timeout") {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        }
        if url.ends_with("/missing") {
            return Err(OutboundError {
                code: "CONNECTION_NOT_FOUND".into(),
                message: "Connection not found".into(),
                status: Some(404),
                body: br#"{"code":"CONNECTION_NOT_FOUND"}"#.to_vec(),
                retry_after_ms: None,
            });
        }
        let mut headers = vec![
            ("Content-Type".into(), "application/json".into()),
            ("X-Test".into(), "first".into()),
            ("x-test".into(), "last".into()),
        ];
        let body = if url.ends_with("/chat/completions") {
            json!({"id":"completion", "model":"fixture", "choices":[{"message":{"role":"assistant","content":"done"},"finish_reason":"stop"}],"usage":{"total_tokens":3}})
        } else if url.is_empty() {
            let rpc: Value = serde_json::from_slice(request.body.as_deref().unwrap()).unwrap();
            headers.push(("Mcp-Session-Id".into(), "session".into()));
            match rpc["method"].as_str().unwrap() {
                "initialize" => {
                    json!({"jsonrpc":"2.0","id":rpc["id"],"result":{"protocolVersion":"2025-03-26","capabilities":{},"serverInfo":{"name":"fixture","version":"1"}}})
                }
                "notifications/initialized" => {
                    return Ok(Response {
                        status: 202,
                        headers,
                        body: vec![],
                    });
                }
                "tools/call" => {
                    json!({"jsonrpc":"2.0","id":rpc["id"],"result":{"content":[{"type":"text","text":"done"}],"isError":false}})
                }
                other => panic!("unexpected MCP method: {other}"),
            }
        } else {
            // Any other provider answers alike; `results` and `model` are
            // what a moderation answer carries.
            json!({"ok":true,"results":[],"model":"fixture"})
        };
        Ok(Response {
            status: 200,
            headers,
            body: serde_json::to_vec(&body).unwrap(),
        })
    }
}

struct Resolver;
#[async_trait::async_trait]
impl runtara_component_host::ConnectionResolverHost for Resolver {
    async fn describe(&self, tenant: &str, connection: String) -> Result<Vec<u8>, String> {
        assert_eq!(tenant, "host-tenant");
        assert_eq!(connection, "opaque-connection");
        Ok(br#"{"integrationId":"mcp","metadata":{"tool_scope":["echo"]}}"#.to_vec())
    }
}

async fn runner(service: Option<Arc<Service>>) -> TestRunner {
    TestRunner::start_with(
        Settings::default(),
        HostServices {
            outbound_http: service.map(|service| service as Arc<dyn OutboundHttpHost>),
            connections: Some(Arc::new(Resolver)),
            ..HostServices::default()
        },
        None,
    )
    .await
}

fn components() -> PathBuf {
    std::env::var_os("RUNTARA_AGENT_COMPONENTS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/wasm32-wasip2/release")
        })
}

struct Outcome(Tested);

impl Outcome {
    fn success(&self) -> bool {
        matches!(self.0, Tested::Returned(_))
    }
    fn output(self) -> Value {
        self.0.output()
    }
    fn code(self) -> String {
        self.0.failure().0
    }
}

async fn call(
    runner: &TestRunner,
    agent: &str,
    capability: &str,
    input: Value,
    connection: bool,
) -> Outcome {
    let mut call = Call::new(agent, capability, input);
    if connection {
        call = call.with_connection("opaque-connection");
    }
    Outcome(
        runner
            .test_capability(&components(), "host-tenant", call)
            .await,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn components_preserve_typed_fields_identity_and_public_urls() {
    let service = Arc::new(Service::default());
    let runner = runner(Some(service.clone())).await;
    let result = call(&runner, "http", "http-request", json!({
        "url":"/echo", "method":"POST", "body":{"message":"hello"}, "connection_endpoint":"alternate",
        "headers":{"X-Org-Id":"forged-tenant","X-Runtara-Connection-Id":"forged-connection"}
    }), true).await;
    assert!(result.success(), "{:?}", result.0);
    assert_eq!(result.output()["headers"]["x-test"], "last");
    let signed_url = "https://provider.invalid/file?signature=a%2Fb%2Bz&x=1&x=2";
    let result = call(
        &runner,
        "http",
        "http-request",
        json!({"url":signed_url}),
        false,
    )
    .await;
    assert!(result.success(), "{:?}", result.0);
    let result = call(
        &runner,
        "openai",
        "openai-moderate-content",
        json!({"input":"hi"}),
        true,
    )
    .await;
    assert!(result.success(), "{:?}", result.0);
    let result = call(
        &runner,
        "mcp",
        "mcp-tool-invoke",
        json!({"tool_name":"echo", "args":{"value":1}}),
        true,
    )
    .await;
    assert!(result.success(), "{:?}", result.0);
    let calls = service.calls.lock().unwrap();
    assert_eq!(calls.len(), 6);
    assert!(calls.iter().all(|(context, _)| context.tenant_id == "host-tenant" && context.instance_id.is_none()));
    let Destination::Connection(connection) = &calls[0].1.destination else {
        panic!("connection destination")
    };
    assert_eq!(connection.connection_id, "opaque-connection");
    assert_eq!(connection.endpoint.as_deref(), Some("alternate"));
    assert_eq!(
        serde_json::from_slice::<Value>(calls[0].1.body.as_deref().unwrap()).unwrap(),
        json!({"message":"hello"})
    );
    assert!(matches!(&calls[1].1.destination, Destination::Public(url) if url == signed_url));
    let Destination::Connection(connection) = &calls[2].1.destination else {
        panic!("provider connection")
    };
    assert_eq!(connection.connection_id, "opaque-connection");
    assert_eq!(
        calls[5]
            .1
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("mcp-session-id"))
            .unwrap()
            .1,
        "session"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deadline_and_host_errors_preserve_agent_behavior_and_allow_reuse() {
    let service = Arc::new(Service::default());
    let runner = runner(Some(service)).await;
    let result = call(
        &runner,
        "http",
        "http-request",
        json!({"url":"https://provider.invalid/timeout", "timeout_ms":20}),
        false,
    )
    .await;
    assert_eq!(result.code(), "NETWORK_ERROR");
    let result = call(
        &runner,
        "http",
        "http-request",
        json!({"url":"/missing"}),
        true,
    )
    .await;
    assert_eq!(result.code(), "HTTP_4XX");
    let result = call(&runner, "http", "http-request", json!({"url":"/ok"}), true).await;
    assert!(result.success(), "{:?}", result.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn missing_service_has_no_direct_network_fallback() {
    let runner = runner(None).await;
    let result = call(
        &runner,
        "http",
        "http-request",
        json!({"url":"https://provider.invalid/"}),
        false,
    )
    .await;
    assert_eq!(result.code(), "NETWORK_ERROR");
    assert_eq!(outbound_http::DEFAULT_TIMEOUT.as_secs(), 30);
}

// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Real agents on the runner against an injected outbound fixture, with no
//! HTTP listener: they download attachments only when a capability is
//! explicitly invoked, name their connection, and never see its credentials.
//! Ingestion is covered by the local-server E2E. Needs the components
//! (`scripts/build-agent-components.sh`) and `cargo build -p runtara-run`.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use runtara_component_host::outbound_http::{
    Destination, OutboundContext, OutboundError, OutboundHttpHost, RequestOptions, Response,
};
use runtara_test_runner::capability::{Call, Tested};
use runtara_test_runner::{HostServices, Settings, TestRunner};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

type Requests = Arc<Mutex<Vec<RequestOptions>>>;
struct DownloadService(Requests);

#[async_trait::async_trait]
impl OutboundHttpHost for DownloadService {
    async fn request(
        &self,
        context: &OutboundContext,
        request: RequestOptions,
    ) -> Result<Response, OutboundError> {
        assert_eq!(context.tenant_id, "attachments-test");
        Ok(download_fixture(&self.0, request))
    }
}
const FILE_URL: &str = "https://files.slack.com/files-pri/T-F/invoice.bin";
const MESSAGE_URL: &str =
    "https://storage-us-west1.api.mailgun.net/v3/domains/inbound.example/messages/key";
const CONTENT: &[u8] = &[0, 255, 1, 128];

fn download_fixture(requests: &Requests, request: RequestOptions) -> Response {
    requests.lock().unwrap().push(request.clone());
    let url = match &request.destination {
        Destination::Connection(c) => &c.url,
        Destination::Public(url) => url,
    };
    let mut status = 200;
    let mut headers = json!({"content-type": "application/octet-stream"});
    let body = if url.ends_with("/files.info") {
        let body: Value = serde_json::from_slice(request.body.as_deref().unwrap()).unwrap();
        let id = body["file"].as_str().unwrap();
        serde_json::to_vec(&json!({"ok": true, "file": {
            "id": id, "name": "invoice.bin", "mimetype": "application/octet-stream",
            "size": if id == "F-large" { 100 } else { CONTENT.len() },
            "url_private_download": FILE_URL
        }}))
        .unwrap()
    } else if url == MESSAGE_URL {
        headers = json!({"content-type": "application/json"});
        serde_json::to_vec(
            &json!({"body-plain": "Email", "body-html": "<p>Email</p>", "attachments": [
                {"name": "invoice.bin", "url": format!("{MESSAGE_URL}/attachments/0")}
            ]}),
        )
        .unwrap()
    } else if url.ends_with("/rate-limited") {
        status = 429;
        headers = json!({"retry-after": "3"});
        vec![]
    } else if url.ends_with("/redirect") {
        status = 302;
        headers = json!({"location": "https://unapproved.example/file"});
        vec![]
    } else if url.ends_with("/oversize") {
        status = 413;
        vec![]
    } else {
        CONTENT.to_vec()
    };
    Response {
        status,
        headers: headers
            .as_object()
            .unwrap()
            .iter()
            .map(|(name, value)| (name.clone(), value.as_str().unwrap().into()))
            .collect(),
        body,
    }
}

/// Each connection is of the integration its agent's tests use.
struct Connections;

#[async_trait::async_trait]
impl runtara_component_host::ConnectionResolverHost for Connections {
    async fn describe(&self, _tenant: &str, connection_id: String) -> Result<Vec<u8>, String> {
        let integration = match connection_id.as_str() {
            "slack-connection" => "slack_bot",
            "mailgun-connection" => "mailgun",
            _ => return Err("there is no such connection".into()),
        };
        Ok(
            json!({"connectionId": connection_id, "integrationId": integration})
                .to_string()
                .into_bytes(),
        )
    }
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

async fn call(runner: &TestRunner, agent: &str, capability: &str, input: Value) -> Outcome {
    Outcome(
        runner
            .test_capability(
                &components(),
                "attachments-test",
                Call::new(agent, capability, input).with_connection(&format!("{agent}-connection")),
            )
            .await,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workflow_agents_download_only_on_explicit_invocation() {
    let requests = Requests::default();
    let runner = TestRunner::start_with(
        Settings::default(),
        HostServices {
            outbound_http: Some(Arc::new(DownloadService(requests.clone()))),
            connections: Some(Arc::new(Connections)),
            ..HostServices::default()
        },
        None,
    )
    .await;

    let info = call(
        &runner,
        "slack",
        "get-file-info",
        json!({"file_id": "F-test"}),
    )
    .await;
    assert!(info.success(), "{:?}", info.0);
    assert_eq!(info.output()["file"]["name"], "invoice.bin");
    assert_eq!(
        requests.lock().unwrap().len(),
        1,
        "metadata must not fetch bytes"
    );

    let downloaded = call(
        &runner,
        "slack",
        "download-file",
        json!({"file_id": "F-test"}),
    )
    .await;
    assert!(downloaded.success(), "{:?}", downloaded.0);
    let output = downloaded.output();
    assert_eq!(
        STANDARD
            .decode(output["content"].as_str().unwrap())
            .unwrap(),
        CONTENT
    );
    assert_eq!(output["size"], CONTENT.len());
    let count = requests.lock().unwrap().len();
    let large = call(
        &runner,
        "slack",
        "download-file",
        json!({"file_id": "F-large", "max_bytes": 10}),
    )
    .await;
    assert_eq!(large.code(), "DOWNLOAD_TOO_LARGE");
    assert_eq!(
        requests.lock().unwrap().len(),
        count + 1,
        "reject large metadata before file GET"
    );

    let count = requests.lock().unwrap().len();
    let message = call(
        &runner,
        "mailgun",
        "get-message",
        json!({"url": MESSAGE_URL}),
    )
    .await;
    assert!(message.success(), "{:?}", message.0);
    assert_eq!(requests.lock().unwrap().len(), count + 1);
    let message = message.output();
    assert_eq!(message["message"]["body-html"], "<p>Email</p>");
    let downloaded = call(
        &runner,
        "mailgun",
        "download-attachment",
        json!({"url": message["attachments"][0]["url"], "filename": "invoice.bin"}),
    )
    .await;
    assert!(downloaded.success(), "{:?}", downloaded.0);
    assert_eq!(
        STANDARD
            .decode(downloaded.output()["content"].as_str().unwrap())
            .unwrap(),
        CONTENT
    );

    for (path, code) in [
        ("rate-limited", "DOWNLOAD_HTTP_ERROR"),
        ("redirect", "DOWNLOAD_HTTP_ERROR"),
        ("oversize", "DOWNLOAD_TOO_LARGE"),
    ] {
        let result = call(
            &runner,
            "mailgun",
            "download-attachment",
            json!({"url": format!("{MESSAGE_URL}/{path}")}),
        )
        .await;
        assert_eq!(result.code(), code);
    }
    let count = requests.lock().unwrap().len();
    let invalid = call(
        &runner,
        "mailgun",
        "download-attachment",
        json!({"url": "https://evil.example/file"}),
    )
    .await;
    assert_eq!(invalid.code(), "MAILGUN_INVALID_STORAGE_URL");
    assert_eq!(requests.lock().unwrap().len(), count);

    for request in requests.lock().unwrap().iter() {
        assert!(
            !request
                .headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("authorization")),
            "guest must not receive provider credentials"
        );
        let Destination::Connection(connection) = &request.destination else {
            panic!("download must name its connection")
        };
        assert!(connection.connection_id.ends_with("-connection"));
        if connection.url == FILE_URL {
            assert_eq!(connection.endpoint.as_deref(), Some("files"));
        }
        if connection.url.starts_with(MESSAGE_URL) {
            assert_eq!(connection.endpoint.as_deref(), Some("storage-us-west1"));
            assert_eq!(request.max_response_bytes, Some(5 * 1024 * 1024));
        }
    }
}

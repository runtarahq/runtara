// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! This repository's OAuth connection types, each authorized with no server
//! against a mock of its provider (a stand-in: the provider's hosts, its
//! authorization page, token endpoint and API, all answered on loopback):
//! the connection saved with its client secret sealed, the browser sent to
//! the type's authorization URL and back to the callback, the code exchanged
//! through seal as the type exchanges it, the type's hooks run on the runner
//! (Xero's and Zoho's ask the provider which organisation it is), and the
//! fields stored.
//!
//! Needs Docker, runtara's `runtara-run` (`cargo build -p runtara-run` in
//! ../runtara) and the components (`scripts/dev-components.sh`):
//! `cargo test -p runtara-dev -- --ignored`.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use runtara_dev::postgres::Postgres;
use runtara_dev::{Harness, Options, Tested};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const CLIENT_SECRET: &str = "client-secret-CANARY";

struct Received {
    head: String,
    body: String,
}

/// A provider's mock: its authorization page sends the browser to the
/// callback (`fallback` when the type's redirect URI is no URL, as eBay's
/// RuName is) with a code and `extra` parameters; anything POSTed is its
/// token endpoint; Xero's organisations and Zoho's organisation are listed.
struct Mock {
    base: String,
    requests: Arc<Mutex<Vec<Received>>>,
    fallback: Arc<Mutex<String>>,
}

async fn read_request(socket: &mut TcpStream) -> Option<Received> {
    let mut read = Vec::new();
    let mut buffer = [0_u8; 4096];
    let end = loop {
        if let Some(end) = read.windows(4).position(|w| w == b"\r\n\r\n") {
            break end + 4;
        }
        match socket.read(&mut buffer).await {
            Ok(0) | Err(_) => return None,
            Ok(n) => read.extend_from_slice(&buffer[..n]),
        }
    };
    let head = String::from_utf8_lossy(&read[..end]).into_owned();
    let length = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())?
        })
        .unwrap_or(0);
    while read.len() < end + length {
        match socket.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(n) => read.extend_from_slice(&buffer[..n]),
        }
    }
    Some(Received {
        head,
        body: String::from_utf8_lossy(&read[end..]).into_owned(),
    })
}

fn decode(text: &str) -> String {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if text.get(i + 1..i + 3).is_some() => {
                out.push(u8::from_str_radix(&text[i + 1..i + 3], 16).unwrap());
                i += 2;
            }
            b'+' => out.push(b' '),
            byte => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8(out).unwrap()
}

fn query(target: &str) -> HashMap<String, String> {
    target
        .split_once('?')
        .map_or("", |(_, query)| query)
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(name, value)| (name.to_owned(), decode(value)))
        .collect()
}

async fn mock(extra: &'static str) -> Mock {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let fallback = Arc::new(Mutex::new(String::new()));
    let (kept, back) = (requests.clone(), fallback.clone());
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let (kept, back) = (kept.clone(), back.clone());
            tokio::spawn(async move {
                let Some(received) = read_request(&mut socket).await else {
                    return;
                };
                let target = received
                    .head
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or_default()
                    .to_owned();
                let asked = query(&target);
                let json_answer = |body: Value| {
                    let body = body.to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    )
                };
                let answer = if received.head.starts_with("GET ")
                    && asked.get("response_type").map(String::as_str) == Some("code")
                {
                    let redirect = match asked.get("redirect_uri") {
                        Some(uri) if uri.starts_with("http") => uri.clone(),
                        _ => back.lock().unwrap().clone(),
                    };
                    format!(
                        "HTTP/1.1 302 Found\r\nlocation: {redirect}?code=vendor-code&state={}{extra}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                        asked["state"]
                    )
                } else if received.head.starts_with("GET /v4/spreadsheets/") {
                    json_answer(json!({"values": [["SKU", "Qty"]]}))
                } else if received.head.starts_with("POST /v4/spreadsheets/")
                    && target.contains(":append")
                {
                    json_answer(
                        json!({"updates": {"updatedRange": "'Orders'!A2:B2", "updatedRows": 1}}),
                    )
                } else if received
                    .head
                    .starts_with("POST /gmail/v1/users/me/messages/send")
                {
                    json_answer(json!({"id": "m-sent", "threadId": "t-1", "labelIds": ["SENT"]}))
                } else if received.head.starts_with("POST ") {
                    json_answer(json!({
                        "access_token": "access-token-CANARY",
                        "refresh_token": "refresh-token-CANARY",
                        "expires_in": 3600,
                        "token_type": "Bearer",
                    }))
                } else if target.starts_with("/connections") {
                    json_answer(json!([{
                        "id": "connection-1",
                        "tenantId": "3f2b6d1e-9c4a-4e8b-a1d2-5c6e7f809a1b",
                        "tenantName": "Demo Organisation",
                        "tenantType": "ORGANISATION",
                        "authEventId": "event-1",
                    }]))
                } else if target.starts_with("/crm/v3/objects/contacts") {
                    json_answer(json!({"results": []}))
                } else if target.starts_with("/crm/v8/org") {
                    json_answer(json!({"org": [{
                        "id": "111",
                        "company_name": "Demo Company",
                        "type": "production",
                    }]}))
                } else {
                    json_answer(json!({"ok": true}))
                };
                kept.lock().unwrap().push(received);
                let _ = socket.write_all(answer.as_bytes()).await;
            });
        }
    });
    Mock {
        base,
        requests,
        fallback,
    }
}

/// What a browser does with `url`: the `location` it is sent on to.
async fn browse(url: &str) -> Option<String> {
    let rest = url.strip_prefix("http://").unwrap();
    let (authority, path) = rest.split_once('/').unwrap();
    let mut socket = TcpStream::connect(authority).await.unwrap();
    socket
        .write_all(
            format!("GET /{path} HTTP/1.1\r\nhost: {authority}\r\nconnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    let mut answer = String::new();
    socket.read_to_string(&mut answer).await.unwrap();
    answer.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("location")
            .then(|| value.trim().to_owned())
    })
}

/// One type's case: its fields, the callback's extra parameters, and what
/// its hook says of the account.
struct Case {
    integration_id: &'static str,
    parameters: Value,
    extra: &'static str,
    /// The token endpoint takes the client as HTTP Basic (else in the form).
    basic: bool,
    pkce: bool,
    account: Option<&'static str>,
    stored: &'static [(&'static str, &'static str)],
}

fn cases() -> Vec<Case> {
    vec![
        Case {
            integration_id: "xero_oauth",
            parameters: json!({"client_id": "xero-client", "client_secret": CLIENT_SECRET}),
            extra: "",
            basic: true,
            pkce: false,
            account: Some("Xero organisation Demo Organisation"),
            stored: &[
                ("tenant_id", "3f2b6d1e-9c4a-4e8b-a1d2-5c6e7f809a1b"),
                ("tenant_name", "Demo Organisation"),
            ],
        },
        Case {
            integration_id: "quickbooks_online",
            parameters: json!({
                "client_id": "intuit-client",
                "client_secret": CLIENT_SECRET,
                "environment": "sandbox",
            }),
            extra: "&realmId=4620816365",
            basic: true,
            pkce: true,
            account: None,
            stored: &[("realm_id", "4620816365")],
        },
        Case {
            integration_id: "zoho_crm_oauth",
            parameters: json!({
                "client_id": "zoho-client",
                "client_secret": CLIENT_SECRET,
                "data_center": "eu",
            }),
            extra: "&location=eu&accounts-server=https%3A%2F%2Faccounts.zoho.eu",
            basic: false,
            pkce: false,
            account: Some("Zoho CRM organisation Demo Company (production)"),
            stored: &[("org_id", "111"), ("org_name", "Demo Company")],
        },
        Case {
            integration_id: "hubspot_oauth",
            parameters: json!({"client_id": "hubspot-client", "client_secret": CLIENT_SECRET}),
            extra: "",
            basic: false,
            pkce: false,
            account: None,
            stored: &[],
        },
        Case {
            integration_id: "dropbox_oauth",
            parameters: json!({"client_id": "dropbox-client", "client_secret": CLIENT_SECRET}),
            extra: "",
            basic: true,
            pkce: false,
            account: None,
            stored: &[],
        },
        Case {
            integration_id: "google_oauth",
            parameters: json!({"client_id": "google-client", "client_secret": CLIENT_SECRET}),
            extra: "&scope=https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fgmail.modify",
            basic: false,
            pkce: false,
            account: None,
            stored: &[],
        },
        Case {
            integration_id: "ebay_oauth",
            parameters: json!({
                "client_id": "ebay-client",
                "client_secret": CLIENT_SECRET,
                "ru_name": "Example-RuName",
                "environment": "sandbox",
            }),
            extra: "",
            basic: true,
            pkce: false,
            account: None,
            stored: &[],
        },
    ]
}

#[test]
#[ignore = "needs Docker, runtara-run and the components (scripts/dev-components.sh)"]
fn each_oauth_type_is_authorized_against_a_mock_of_its_provider() {
    let components =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.runtara-dev/components");
    assert!(
        components.is_dir(),
        "no components in {}: run scripts/dev-components.sh",
        components.display()
    );
    let run = runtara_dev::run_binary();
    assert!(
        run.exists(),
        "missing {}: cargo build -p runtara-run in ../runtara",
        run.display()
    );
    // SAFETY: set before the runtime starts, while this test is the only thread
    // that reads it.
    unsafe { std::env::set_var("RUNTARA_EXECUTOR_RUN_BIN", &run) };

    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let postgres = Postgres::throwaway().await.unwrap();
        let cases = cases();
        let mut mocks = Vec::new();
        for case in &cases {
            mocks.push(mock(case.extra).await);
        }
        let harness = Harness::start(Options {
            database_url: postgres.url.clone(),
            seal_key: [7; 32],
            components,
            stand_ins: cases
                .iter()
                .zip(&mocks)
                .map(|(case, mock)| (case.integration_id.to_owned(), mock.base.clone()))
                .collect::<BTreeMap<_, _>>(),
            local: Vec::new(),
        })
        .await
        .unwrap();

        let mut connections = HashMap::new();
        for (case, mock) in cases.iter().zip(&mocks) {
            let id = case.integration_id;
            let callback = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let redirect_uri =
                runtara_dev::callback::redirect_uri(callback.local_addr().unwrap().port());
            *mock.fallback.lock().unwrap() = redirect_uri.clone();
            let authorization = harness
                .begin_authorization(id, id, case.parameters.clone(), &redirect_uri)
                .await
                .unwrap_or_else(|error| panic!("{id}: {error:#}"));
            assert!(
                authorization.url.starts_with(&mock.base),
                "{id}: the browser goes to the stand-in: {}",
                authorization.url
            );
            if id == "google_oauth" {
                // Without these Google gives no refresh token, or only the
                // first time an account consents.
                assert!(
                    authorization
                        .url
                        .contains("access_type=offline&prompt=consent"),
                    "{id}: offline access asked for: {}",
                    authorization.url
                );
            }
            let received = tokio::spawn(runtara_dev::callback::receive(
                callback,
                Duration::from_secs(30),
            ));
            let back = browse(&authorization.url)
                .await
                .unwrap_or_else(|| panic!("{id}: the provider redirects"));
            browse(&back).await;
            let params = received.await.unwrap().unwrap();

            let account = harness
                .finish_authorization(&authorization, &params)
                .await
                .unwrap_or_else(|error| panic!("{id}: {error:#}"));
            assert_eq!(account.as_deref(), case.account, "{id}: the hook's account");

            // The code was exchanged, with the client seal attached.
            let exchange = {
                let requests = mock.requests.lock().unwrap();
                let exchange = requests
                    .iter()
                    .find(|r| r.head.starts_with("POST ") && r.body.contains("code=vendor-code"))
                    .unwrap_or_else(|| panic!("{id}: the code exchange"));
                (exchange.head.to_ascii_lowercase(), exchange.body.clone())
            };
            if case.basic {
                assert!(
                    exchange.0.contains("authorization: basic "),
                    "{id}: the client as HTTP Basic: {}",
                    exchange.0
                );
            } else {
                assert!(
                    exchange.1.contains(CLIENT_SECRET),
                    "{id}: the client secret in the form: {}",
                    exchange.1
                );
            }
            assert_eq!(
                exchange.1.contains("code_verifier="),
                case.pkce,
                "{id}: PKCE: {}",
                exchange.1
            );

            // The tokens stored sealed, beside the fields the callback and
            // the hook gave.
            let stored = harness
                .parameters(&authorization.connection_id)
                .await
                .unwrap();
            assert!(
                !stored.to_string().contains("access-token-CANARY")
                    && !stored.to_string().contains(CLIENT_SECRET),
                "{id}: nothing secret is stored readable"
            );
            assert!(
                stored["access_token"].is_object(),
                "{id}: the access token is sealed"
            );
            for (field, value) in case.stored {
                assert_eq!(stored[*field], *value, "{id}: {field}");
            }
            connections.insert(id, authorization.connection_id.clone());
        }

        // The HubSpot agent works with an OAuth connection: its request to
        // HubSpot's API carries the access token seal attaches.
        let listed = harness
            .call(
                "hubspot",
                "list-contacts",
                json!({}),
                Some(&connections["hubspot_oauth"]),
            )
            .await;
        assert!(matches!(listed, Tested::Returned(_)), "{listed:?}");
        let hubspot = &mocks[cases
            .iter()
            .position(|case| case.integration_id == "hubspot_oauth")
            .unwrap()];
        {
            let requests = hubspot.requests.lock().unwrap();
            let api = requests
                .iter()
                .find(|r| r.head.starts_with("GET /crm/v3/objects/contacts"))
                .expect("the contacts request");
            assert!(
                api.head
                    .to_ascii_lowercase()
                    .contains("authorization: bearer access-token-canary"),
                "{}",
                api.head
            );
        }

        // The Gmail agent sends through an OAuth connection: the message goes
        // to Gmail's API as `raw`, with the access token seal attaches.
        let sent = harness
            .call(
                "gmail",
                "send-email",
                json!({"to": "ada@example.com", "subject": "Hello", "text": "Hi"}),
                Some(&connections["google_oauth"]),
            )
            .await;
        match &sent {
            Tested::Returned(output) => assert_eq!(output["id"], "m-sent", "{output}"),
            other => panic!("{other:?}"),
        }
        let gmail = &mocks[cases
            .iter()
            .position(|case| case.integration_id == "google_oauth")
            .unwrap()];
        {
            let requests = gmail.requests.lock().unwrap();
            let send = requests
                .iter()
                .find(|r| r.head.starts_with("POST /gmail/v1/users/me/messages/send"))
                .expect("the send request");
            assert!(
                send.head
                    .to_ascii_lowercase()
                    .contains("authorization: bearer access-token-canary"),
                "{}",
                send.head
            );
            let body: Value = serde_json::from_str(&send.body).unwrap();
            assert!(
                body["raw"].as_str().is_some_and(|raw| raw.len() > 40),
                "{body}"
            );
        }

        // The Sheets agent uses the same connection, on its `sheets` endpoint:
        // the token reaches Sheets' host too.
        let appended = harness
            .call(
                "google-sheets",
                "append-rows",
                json!({"spreadsheet_id": "abc", "sheet": "Orders", "rows": [{"SKU": "A-1", "Qty": 3}]}),
                Some(&connections["google_oauth"]),
            )
            .await;
        match &appended {
            Tested::Returned(output) => assert_eq!(output["first_row"], 2, "{output}"),
            other => panic!("{other:?}"),
        }
        let requests = gmail.requests.lock().unwrap();
        let append = requests
            .iter()
            .find(|r| r.head.starts_with("POST /v4/spreadsheets/abc/values/"))
            .expect("the append request");
        assert!(
            append
                .head
                .to_ascii_lowercase()
                .contains("authorization: bearer access-token-canary"),
            "{}",
            append.head
        );
    });
}

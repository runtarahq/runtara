// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! An OAuth connection, end to end with no server, against a mock provider
//! on loopback: the harness begins the authorization (the connection saved,
//! its client secret sealed), the "browser" follows the provider's redirect
//! to the callback on localhost, the code is exchanged through seal (which
//! attaches the client secret), the tokens are stored sealed, and the http
//! agent on the runner then reaches the provider's API with the access
//! token seal attaches.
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
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const CLIENT_SECRET: &str = "client-secret-CANARY";
const ACCESS_TOKEN: &str = "access-token-CANARY";

/// One request as the mock got it: its head and body.
struct Received {
    head: String,
    body: String,
}

/// Reads one request (head and a `content-length` body) from `socket`.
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
    let body = String::from_utf8_lossy(&read[end..]).into_owned();
    Some(Received { head, body })
}

fn query(target: &str) -> HashMap<String, String> {
    let query = target.split_once('?').map_or("", |(_, query)| query);
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(name, value)| (name.to_owned(), decode(value)))
        .collect()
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

/// A mock OAuth provider and its API: `/oauth/authorize` sends the browser
/// back with a code, `/oauth/token` grants the tokens, `/api/*` answers.
/// Every request is kept.
async fn provider() -> (String, Arc<Mutex<Vec<Received>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let kept = Arc::new(Mutex::new(Vec::new()));
    let requests = kept.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let requests = requests.clone();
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
                let answer = if target.starts_with("/oauth/authorize") {
                    let asked = query(&target);
                    format!(
                        "HTTP/1.1 302 Found\r\nlocation: {}?code=mock-code&state={}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                        asked["redirect_uri"], asked["state"]
                    )
                } else {
                    let body = if target.starts_with("/oauth/token") {
                        json!({
                            "access_token": ACCESS_TOKEN,
                            "refresh_token": "refresh-token-CANARY",
                            "expires_in": 3600,
                            "token_type": "Bearer",
                        })
                    } else {
                        json!({"me": "ok"})
                    }
                    .to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    )
                };
                requests.lock().unwrap().push(received);
                let _ = socket.write_all(answer.as_bytes()).await;
            });
        }
    });
    (base, kept)
}

/// What a browser does with `url`: the request, and the `location` it is
/// sent on to, if any.
async fn browse(url: &str) -> Option<String> {
    let rest = url.strip_prefix("http://").unwrap();
    let (authority, path) = rest.split_once('/').unwrap();
    let mut socket = TcpStream::connect(authority).await.unwrap();
    let request = format!("GET /{path} HTTP/1.1\r\nhost: {authority}\r\nconnection: close\r\n\r\n");
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    socket.read_to_string(&mut answer).await.unwrap();
    answer.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("location")
            .then(|| value.trim().to_owned())
    })
}

#[test]
#[ignore = "needs Docker, runtara-run and the components (scripts/dev-components.sh)"]
fn an_oauth_connection_is_authorized_and_used_through_seal() {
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
        let (base, requests) = provider().await;
        let harness = Harness::start(Options {
            database_url: postgres.url.clone(),
            seal_key: [7; 32],
            components,
            stand_ins: BTreeMap::new(),
            local: vec![base.clone()],
        })
        .await
        .unwrap();

        // The callback on localhost, listening before the browser goes.
        let callback = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let redirect_uri =
            runtara_dev::callback::redirect_uri(callback.local_addr().unwrap().port());
        let authorization = harness
            .begin_authorization(
                "http_oauth2_authorization_code",
                "Mock provider",
                json!({
                    "auth_url": format!("{base}/oauth/authorize"),
                    "token_url": format!("{base}/oauth/token"),
                    "base_url": format!("{base}/api"),
                    "client_id": "client-id",
                    "client_secret": CLIENT_SECRET,
                    "scopes": "read",
                }),
                &redirect_uri,
            )
            .await
            .unwrap();
        let received = tokio::spawn(runtara_dev::callback::receive(
            callback,
            Duration::from_secs(30),
        ));

        // The browser: to the provider, and back to the callback.
        let back = browse(&authorization.url)
            .await
            .expect("the provider redirects");
        assert!(back.starts_with(&redirect_uri), "{back}");
        browse(&back).await;
        let params = received.await.unwrap().unwrap();
        assert_eq!(params["code"], "mock-code");

        harness
            .finish_authorization(&authorization, &params)
            .await
            .unwrap();

        // The code was exchanged with the client secret seal attached.
        {
            let requests = requests.lock().unwrap();
            let exchange = requests
                .iter()
                .find(|r| r.head.starts_with("POST /oauth/token"))
                .expect("the code exchange");
            assert!(
                exchange.body.contains("code=mock-code"),
                "{}",
                exchange.body
            );
            let head = exchange.head.to_ascii_lowercase();
            assert!(
                exchange.body.contains(CLIENT_SECRET) || head.contains("authorization: basic "),
                "the client secret goes with the exchange: {head}{}",
                exchange.body
            );
        }

        // The tokens are stored sealed, and the connection is usable: the
        // http agent's request carries the access token seal attaches.
        let called = harness
            .call(
                "http",
                "http-request",
                json!({"url": "/me"}),
                Some(&authorization.connection_id),
            )
            .await;
        let Tested::Returned(output) = &called else {
            panic!("the call failed: {called:?}");
        };
        assert_eq!(output["status_code"], 200, "{output}");
        let requests = requests.lock().unwrap();
        let api = requests
            .iter()
            .find(|r| r.head.starts_with("GET /api/me"))
            .expect("the API call");
        assert!(
            api.head.to_ascii_lowercase().contains(&format!(
                "authorization: bearer {}",
                ACCESS_TOKEN.to_ascii_lowercase()
            )),
            "{}",
            api.head
        );
    });
}

// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! This repository's Stripe agent and its declared connection type, end to
//! end with no server: the connection is saved with its key sealed, the
//! agent runs on a runner, and a stand-in for Stripe's API on loopback gets
//! the request seal sent, with the key seal attached.
//!
//! Needs Docker, runtara's `runtara-run` (`cargo build -p runtara-run` in
//! ../runtara) and the components (`scripts/dev-components.sh`):
//! `cargo test -p runtara-dev -- --ignored`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use runtara_dev::postgres::Postgres;
use runtara_dev::{Harness, Options, Tested};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const KEY: &str = "sk_test_dev-CANARY";

/// A stand-in for Stripe on loopback: answers an empty list, and keeps the
/// head of each request.
async fn stand_in() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let heads = Arc::new(Mutex::new(Vec::new()));
    let kept = heads.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let kept = kept.clone();
            tokio::spawn(async move {
                let mut read = Vec::new();
                let mut buffer = [0_u8; 4096];
                while !read.windows(4).any(|w| w == b"\r\n\r\n") {
                    match socket.read(&mut buffer).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => read.extend_from_slice(&buffer[..n]),
                    }
                }
                kept.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&read).into_owned());
                let body = br#"{"object":"list","data":[],"has_more":false,"url":"/v1/customers"}"#;
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(body).await;
            });
        }
    });
    (format!("http://{address}"), heads)
}

#[test]
#[ignore = "needs Docker, runtara-run and the components (scripts/dev-components.sh)"]
fn stripes_agent_reaches_a_stand_in_with_the_key_seal_attached() {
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
        let (base, heads) = stand_in().await;
        let harness = Harness::start(Options {
            database_url: postgres.url.clone(),
            seal_key: [7; 32],
            components,
            stand_ins: BTreeMap::from([("stripe_api_key".to_owned(), base)]),
            local: Vec::new(),
        })
        .await
        .unwrap();

        let connection = harness
            .connect("stripe_api_key", "Stripe", json!({"secret_key": KEY}))
            .await
            .unwrap();
        let listed = harness
            .call("stripe", "list-customers", json!({}), Some(&connection))
            .await;
        let Tested::Returned(output) = &listed else {
            panic!("the call failed: {listed:?}");
        };
        assert!(output.to_string().contains("[]"), "{output}");

        let heads = heads.lock().unwrap().clone();
        assert_eq!(heads.len(), 1, "{heads:?}");
        let head = heads[0].to_ascii_lowercase();
        assert!(head.starts_with("get /v1/customers"), "{head}");
        assert!(
            head.contains(&format!(
                "authorization: bearer {}",
                KEY.to_ascii_lowercase()
            )),
            "seal attached the key: {head}"
        );
    });
}

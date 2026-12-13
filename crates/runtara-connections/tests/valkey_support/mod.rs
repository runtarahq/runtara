//! A Valkey endpoint for tests that start OAuth flows, which are held there.
//!
//! Uses `TEST_CONNECTIONS_VALKEY_URL` when set (e.g. CI `services: valkey`);
//! otherwise starts one `valkey/valkey:8-alpine` container per test binary on a
//! dedicated background thread. Each test opens its own `ConnectionManager` on
//! its own Tokio runtime so runtime shutdown never breaks sibling tests.
#![allow(dead_code)]

use std::sync::{OnceLock, mpsc};

use testcontainers::GenericImage;
use testcontainers::core::{IntoContainerPort, WaitFor};
use testcontainers::runners::AsyncRunner;

static SHARED_VALKEY_URL: OnceLock<String> = OnceLock::new();

fn shared_valkey_url() -> &'static str {
    SHARED_VALKEY_URL.get_or_init(|| {
        if let Ok(url) = std::env::var("TEST_CONNECTIONS_VALKEY_URL") {
            return url;
        }
        let (tx, rx) = mpsc::channel::<String>();
        std::thread::Builder::new()
            .name("conn-test-valkey-owner".to_string())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("build background tokio runtime for test Valkey");
                rt.block_on(async move {
                    let container = GenericImage::new("valkey/valkey", "8-alpine")
                        .with_exposed_port(6379.tcp())
                        .with_wait_for(WaitFor::message_on_stdout("Ready to accept connections"))
                        .start()
                        .await
                        .expect("required Docker Valkey container must start");
                    let host = container.get_host().await.expect("Valkey host");
                    let port = container
                        .get_host_port_ipv4(6379)
                        .await
                        .expect("Valkey port");
                    let url = format!("redis://{host}:{port}");
                    tx.send(url).expect("send Valkey URL");
                    // Keep container alive until test binary exits (Ryuk cleans up).
                    std::future::pending::<()>().await;
                    drop(container);
                });
            })
            .expect("spawn Valkey test owner thread");
        rx.recv()
            .expect("background Valkey test owner failed before becoming ready")
    })
}

pub struct ValkeyFixture {
    pub manager: redis::aio::ConnectionManager,
}

impl ValkeyFixture {
    pub async fn start() -> Self {
        let url = tokio::task::spawn_blocking(shared_valkey_url)
            .await
            .expect("join shared_valkey_url init");
        let client = redis::Client::open(url).expect("Valkey URL");
        let manager = redis::aio::ConnectionManager::new(client)
            .await
            .expect("Valkey connection");
        Self { manager }
    }
}

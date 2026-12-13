// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Round-trip tests for the API role's Valkey access (the live bus under its ACL).
//!
//! These need a live Valkey/Redis. They use `VALKEY_HOST` (and friends) in the same shape
//! as the server boot path and fail closed when it is unset. Run with the
//! explicit `valkey-integration-tests` feature.

use redis::AsyncCommands;
use runtara_server::valkey::ValkeyConfig;

/// A FRESH `ConnectionManager` bound to the calling test's runtime.
///
/// Do NOT use the process-wide `valkey::get_or_create_manager` cache here: it is a
/// `OnceCell<ConnectionManager>`, and a `ConnectionManager`'s background driver lives on the
/// tokio runtime that first created it. Each `#[tokio::test]` runs on its own throwaway runtime,
/// so a manager cached by an earlier test is driven by a now-dropped runtime and every later op
/// fails with "broken pipe". A per-test manager is bound to the current runtime and works.
async fn fresh_manager(url: &str) -> redis::aio::ConnectionManager {
    let client = runtara_server::valkey::open_client(url).expect("open valkey client");
    redis::aio::ConnectionManager::new(client)
        .await
        .expect("connect valkey")
}

/// Unique id per test run so concurrent runs / leftover state don't collide.
fn unique(prefix: &str) -> String {
    format!("{}-{}", prefix, uuid::Uuid::new_v4())
}

#[tokio::test]
async fn live_bus_psubscribe_noperm_fails_immediately_and_api_acl_delivers_events() {
    use std::time::Duration;

    use runtara_server::shutdown::ShutdownSignal;
    use runtara_server::valkey::live_bus::{LiveBusEventPayload, LiveEventBus};

    let base_cfg = ValkeyConfig::from_env().expect("valkey-integration-tests requires VALKEY_HOST");
    let admin_url = base_cfg.connection_url();
    let mut admin_conn = fresh_manager(&admin_url).await;

    let noperm_user = unique("livebus-noperm");
    let noperm_pass = "noperm-secret-123";
    let _: () = redis::cmd("ACL")
        .arg("SETUSER")
        .arg(&noperm_user)
        .arg("on")
        .arg(format!(">{noperm_pass}"))
        .arg("resetkeys")
        .arg("resetchannels")
        .arg("+@all")
        .arg("-@admin")
        .arg("-@dangerous")
        .arg("&*:live:other")
        .query_async(&mut admin_conn)
        .await
        .expect("create noperm ACL user");

    let noperm_url = ValkeyConfig {
        user: Some(noperm_user.clone()),
        password: Some(noperm_pass.to_string()),
        ..base_cfg.clone()
    }
    .connection_url();

    let bus_noperm = LiveEventBus::new(None);
    let noperm_res = tokio::time::timeout(
        Duration::from_secs(3),
        bus_noperm.run_valkey_subscriber_once(&noperm_url, &[]),
    )
    .await
    .expect("PSUBSCRIBE NOPERM must fail immediately instead of hanging");
    let err = noperm_res.expect_err("PSUBSCRIBE without &*:live:events must return Err");
    assert!(
        err.to_string().contains("NOPERM"),
        "expected NOPERM error from run_valkey_subscriber_once, got: {err}"
    );

    // Now verify the exact scripts/roles/api-valkey-user.acl rules allow
    // PSUBSCRIBE *:live:events and cross-process LiveEventBus delivery.
    let api_acl_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../scripts/roles/api-valkey-user.acl"
    );
    let acl_raw = std::fs::read_to_string(api_acl_path).expect("read api-valkey-user.acl");
    let acl_tokens: Vec<&str> = acl_raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .flat_map(str::split_whitespace)
        .collect();

    let api_user = unique("livebus-api");
    let api_pass = "api-secret-123";
    let mut acl_cmd = redis::cmd("ACL");
    acl_cmd
        .arg("SETUSER")
        .arg(&api_user)
        .arg("on")
        .arg(format!(">{api_pass}"));
    for tok in acl_tokens {
        acl_cmd.arg(tok);
    }
    let _: () = acl_cmd
        .query_async(&mut admin_conn)
        .await
        .expect("create api ACL user");

    let api_url = ValkeyConfig {
        user: Some(api_user.clone()),
        password: Some(api_pass.to_string()),
        ..base_cfg
    }
    .connection_url();
    let api_manager = fresh_manager(&api_url).await;
    let bus_api = LiveEventBus::new(Some(api_manager));
    let tenant = unique("t-acl");
    let mut open = bus_api.open_stream(&tenant, "owner-1", "c-acl", None).await;
    let shutdown = ShutdownSignal::new();
    bus_api.spawn_valkey_subscriber(api_url, Vec::new(), shutdown.clone());

    // Give the subscriber a brief moment to complete HELLO 3 + PSUBSCRIBE *:live:events,
    // then publish from an independent engine LiveEventBus and verify delivery.
    let bus_engine = LiveEventBus::new(Some(admin_conn.clone()));
    let mut delivered = false;
    for _ in 0..30 {
        bus_engine
            .publish(&tenant, LiveBusEventPayload::Resync)
            .await;
        if let Ok(Ok(msg)) = tokio::time::timeout(Duration::from_millis(150), open.rx.recv()).await
            && msg.tenant_id == tenant
        {
            delivered = true;
            break;
        }
    }
    assert!(
        delivered,
        "API LiveEventBus subscriber under api-valkey-user.acl must receive engine Valkey Pub/Sub events"
    );

    shutdown.trigger();
    bus_api
        .disconnect_stream_async(&tenant, "owner-1", "c-acl", open.gen_id)
        .await;
    let _: () = admin_conn
        .del(format!("{tenant}:live:cursor"))
        .await
        .unwrap_or(());
    let _: () = admin_conn
        .del(format!("{tenant}:live:replay"))
        .await
        .unwrap_or(());
    let _: () = admin_conn
        .del(format!("{tenant}:live:client:owner-1:c-acl"))
        .await
        .unwrap_or(());
    let _: () = redis::cmd("ACL")
        .arg("DELUSER")
        .arg(&noperm_user)
        .arg(&api_user)
        .query_async(&mut admin_conn)
        .await
        .expect("cleanup ACL users");
}

/// A platform's process may hear only its own tenants' live channels: its Valkey user is allowed
/// `{tenant}:live:events` by name, not every tenant's. Subscribed for its served tenants, it
/// receives their events and no other tenant's; the every-tenant pattern is refused.
#[tokio::test]
async fn live_bus_subscribes_to_served_tenants_channels_by_name() {
    use std::time::Duration;

    use runtara_server::shutdown::ShutdownSignal;
    use runtara_server::valkey::live_bus::{LiveBusEventPayload, LiveEventBus};

    let base_cfg = ValkeyConfig::from_env().expect("valkey-integration-tests requires VALKEY_HOST");
    let admin_url = base_cfg.connection_url();
    let mut admin_conn = fresh_manager(&admin_url).await;
    let own = unique("t-own");
    let other = unique("t-other");

    let user = unique("livebus-served");
    let pass = "served-secret-123";
    let _: () = redis::cmd("ACL")
        .arg("SETUSER")
        .arg(&user)
        .arg("on")
        .arg(format!(">{pass}"))
        .arg("resetkeys")
        .arg("resetchannels")
        .arg("+@all")
        .arg("-@admin")
        .arg("-@dangerous")
        .arg(format!("~{own}:*"))
        .arg(format!("&{own}:live:events"))
        .query_async(&mut admin_conn)
        .await
        .expect("create served-tenant ACL user");
    let url = ValkeyConfig {
        user: Some(user.clone()),
        password: Some(pass.to_string()),
        ..base_cfg
    }
    .connection_url();

    // Every tenant's channels: refused.
    let refused = tokio::time::timeout(
        Duration::from_secs(3),
        LiveEventBus::new(None).run_valkey_subscriber_once(&url, &[]),
    )
    .await
    .expect("PSUBSCRIBE NOPERM must fail immediately")
    .expect_err("PSUBSCRIBE *:live:events must be refused");
    assert!(refused.to_string().contains("NOPERM"), "{refused}");

    // Its own tenant's, by name: its events arrive, another tenant's do not.
    let bus = LiveEventBus::new(Some(fresh_manager(&url).await));
    // Every message the bus hears reaches each open stream's receiver, which
    // the stream filters by tenant: so the other tenant's would show here.
    let mut own_stream = bus.open_stream(&own, "owner-1", "c-own", None).await;
    let shutdown = ShutdownSignal::new();
    bus.spawn_valkey_subscriber(url, vec![own.clone()], shutdown.clone());
    let engine = LiveEventBus::new(Some(admin_conn.clone()));
    let mut delivered = false;
    for _ in 0..30 {
        engine.publish(&own, LiveBusEventPayload::Resync).await;
        engine.publish(&other, LiveBusEventPayload::Resync).await;
        while let Ok(Ok(msg)) =
            tokio::time::timeout(Duration::from_millis(150), own_stream.rx.recv()).await
        {
            assert_ne!(msg.tenant_id, other, "another tenant's event arrived");
            delivered |= msg.tenant_id == own;
        }
        if delivered {
            break;
        }
    }
    assert!(delivered, "the served tenant's events must arrive");

    shutdown.trigger();
    let _: () = admin_conn
        .del(format!("{own}:live:client:owner-1:c-own"))
        .await
        .unwrap_or(());
    for tenant in [&own, &other] {
        for key in ["live:cursor", "live:replay"] {
            let _: () = admin_conn
                .del(format!("{tenant}:{key}"))
                .await
                .unwrap_or(());
        }
    }
    let _: () = redis::cmd("ACL")
        .arg("DELUSER")
        .arg(&user)
        .query_async(&mut admin_conn)
        .await
        .expect("cleanup ACL user");
}

// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Round-trip tests for the Valkey auth-contract client
//! (`valkey::auth::{get_member_role, token_is_revoked}`).
//!
//! These need a live Valkey/Redis. They use `VALKEY_HOST` (and friends) in the same shape
//! as the server boot path and fail closed when it is unset. Run with the
//! explicit `valkey-integration-tests` feature.

use redis::AsyncCommands;
use runtara_server::authz::Role;
use runtara_server::valkey::ValkeyConfig;
use runtara_server::valkey::auth::{get_member_role, revoke_token, token_is_revoked};

/// Resolve the required Valkey URL or fail the explicit integration suite.
macro_rules! redis_url_or_skip {
    () => {
        ValkeyConfig::from_env()
            .expect("valkey-integration-tests requires VALKEY_HOST")
            .connection_url()
    };
}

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
async fn get_member_role_reads_each_role() {
    let url = redis_url_or_skip!();
    let manager = fresh_manager(&url).await;

    for (wire, role) in [
        ("owner", Role::Owner),
        ("admin", Role::Admin),
        ("member", Role::Member),
        ("viewer", Role::Viewer),
    ] {
        let uid = unique("auth0|test");
        let key = format!("primary:member:{uid}");
        let value = format!(r#"{{"role":"{wire}","updated_at":"2026-05-28T12:00:00Z"}}"#);
        let mut conn = manager.clone();
        let _: () = conn.set(&key, &value).await.expect("set member");

        let got = get_member_role(&manager, "primary", &uid)
            .await
            .expect("read role");
        assert_eq!(got, Some(role));

        let _: () = conn.del(&key).await.expect("cleanup");
    }
}

#[tokio::test]
async fn get_member_role_absent_is_none() {
    let url = redis_url_or_skip!();
    let manager = fresh_manager(&url).await;

    let uid = unique("auth0|missing");
    let got = get_member_role(&manager, "primary", &uid)
        .await
        .expect("read role");
    assert_eq!(got, None, "absent member key must read as not-a-member");
}

#[tokio::test]
async fn get_member_role_malformed_fails_closed() {
    let url = redis_url_or_skip!();
    let manager = fresh_manager(&url).await;

    let uid = unique("auth0|bad");
    let key = format!("primary:member:{uid}");
    let mut conn = manager.clone();
    let _: () = conn
        .set(&key, r#"{"role":"superuser"}"#)
        .await
        .expect("set");

    assert!(
        get_member_role(&manager, "primary", &uid).await.is_err(),
        "unknown role must surface an error, not a default"
    );

    let _: () = conn.del(&key).await.expect("cleanup");
}

#[tokio::test]
async fn another_tenants_member_record_does_not_answer() {
    let url = redis_url_or_skip!();
    let manager = fresh_manager(&url).await;

    let uid = unique("auth0|other");
    let key = format!("other:member:{uid}");
    let mut conn = manager.clone();
    let _: () = conn.set(&key, r#"{"role":"owner"}"#).await.expect("set");

    let got = get_member_role(&manager, "primary", &uid)
        .await
        .expect("read role");
    assert_eq!(
        got, None,
        "a record in another tenant is not membership here"
    );

    let _: () = conn.del(&key).await.expect("cleanup");
}

#[tokio::test]
async fn version_1_member_record_still_answers_for_the_primary() {
    let url = redis_url_or_skip!();
    let manager = fresh_manager(&url).await;

    let uid = unique("auth0|v1");
    let key = format!("member:{uid}");
    let mut conn = manager.clone();
    let _: () = conn.set(&key, r#"{"role":"viewer"}"#).await.expect("set");

    let got = get_member_role(&manager, "primary", &uid)
        .await
        .expect("read role");
    assert_eq!(got, Some(Role::Viewer));

    let _: () = conn.del(&key).await.expect("cleanup");
}

#[tokio::test]
async fn token_is_revoked_reflects_presence() {
    let url = redis_url_or_skip!();
    let manager = fresh_manager(&url).await;

    let jti = unique("jti");
    assert!(
        !token_is_revoked(&manager, "primary", &jti)
            .await
            .expect("check"),
        "absent denylist key means not revoked"
    );

    for key in [
        format!("primary:token:revoked:{jti}"),
        format!("token:revoked:{jti}"),
    ] {
        let mut conn = manager.clone();
        let _: () = conn
            .set(&key, r#"{"revoked_at":"2026-05-28T12:00:00Z"}"#)
            .await
            .expect("set");
        assert!(
            token_is_revoked(&manager, "primary", &jti)
                .await
                .expect("check"),
            "a present denylist key ({key}) means revoked"
        );
        let _: () = conn.del(&key).await.expect("cleanup");
    }

    let key = format!("other:token:revoked:{jti}");
    let mut conn = manager.clone();
    let _: () = conn
        .set(&key, r#"{"revoked_at":"2026-05-28T12:00:00Z"}"#)
        .await
        .expect("set");

    assert!(
        !token_is_revoked(&manager, "primary", &jti)
            .await
            .expect("check"),
        "another tenant's denylist does not revoke here"
    );

    let _: () = conn.del(&key).await.expect("cleanup");
}

#[tokio::test]
async fn revoke_token_then_seen_as_revoked() {
    let url = redis_url_or_skip!();
    let manager = fresh_manager(&url).await;

    let jti = unique("jti");
    assert!(
        !token_is_revoked(&manager, "primary", &jti)
            .await
            .expect("check"),
        "not revoked before write"
    );

    revoke_token(&manager, "primary", &jti, Some(60))
        .await
        .expect("revoke");
    assert!(
        token_is_revoked(&manager, "primary", &jti)
            .await
            .expect("check"),
        "revoked after write"
    );

    let mut conn = manager.clone();
    let _: () = conn
        .del(format!("primary:token:revoked:{jti}"))
        .await
        .expect("cleanup");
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
        bus_noperm.run_valkey_subscriber_once(&noperm_url),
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
    let mut open = bus_api.open_stream("t-acl", "owner-1", "c-acl", None).await;
    let shutdown = ShutdownSignal::new();
    bus_api.spawn_valkey_subscriber(api_url, shutdown.clone());

    // Give the subscriber a brief moment to complete HELLO 3 + PSUBSCRIBE *:live:events,
    // then publish from an independent engine LiveEventBus and verify delivery.
    let bus_engine = LiveEventBus::new(Some(admin_conn.clone()));
    let mut delivered = false;
    for _ in 0..30 {
        bus_engine
            .publish("t-acl", LiveBusEventPayload::Resync)
            .await;
        if let Ok(Ok(msg)) = tokio::time::timeout(Duration::from_millis(150), open.rx.recv()).await
            && msg.tenant_id == "t-acl"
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
        .disconnect_stream_async("t-acl", "owner-1", "c-acl", open.gen_id)
        .await;
    let _: () = admin_conn.del("t-acl:live:cursor").await.unwrap_or(());
    let _: () = admin_conn.del("t-acl:live:replay").await.unwrap_or(());
    let _: () = admin_conn
        .del("t-acl:live:client:owner-1:c-acl")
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

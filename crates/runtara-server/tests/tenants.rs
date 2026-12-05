// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The tenants a server serves, kept in its database: added, listed, set and
//! removed, and read as the server starts; and their limits, which a running
//! server's cache follows as they change. Each test works in a database of
//! its own, as the table is the whole server's.
//!
//! Requires `db-integration-tests` and `TEST_RUNTARA_SERVER_DATABASE_URL`.

use runtara_server::tenants;
use sqlx::{Connection, PgConnection, PgPool};
use uuid::Uuid;

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// A new, migrated database next to the test database.
async fn fresh_pool() -> PgPool {
    let url = std::env::var("TEST_RUNTARA_SERVER_DATABASE_URL")
        .expect("db-integration-tests requires TEST_RUNTARA_SERVER_DATABASE_URL");
    let name = format!("tenants_{}", Uuid::new_v4().simple());
    let mut admin = PgConnection::connect(&url).await.expect("connect");
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&mut admin)
        .await
        .expect("create database");
    let (base, _) = url.rsplit_once('/').expect("a database in the URL");
    let pool = PgPool::connect(&format!("{base}/{name}"))
        .await
        .expect("connect to the new database");
    MIGRATOR.run(&pool).await.expect("migrate");
    pool
}

#[tokio::test]
async fn an_empty_table_is_given_the_primary_tenant_on_the_first_start() {
    let pool = fresh_pool().await;
    assert!(tenants::list(&pool).await.unwrap().is_empty());
    assert_eq!(tenants::served(&pool, "first").await.unwrap(), ["first"]);
    assert_eq!(tenants::list(&pool).await.unwrap(), ["first"]);
    // The next start finds it.
    assert_eq!(tenants::served(&pool, "first").await.unwrap(), ["first"]);
}

#[tokio::test]
async fn the_primary_comes_first_then_the_others_as_they_were_added() {
    let pool = fresh_pool().await;
    for tenant in ["b", "a", "primary", "c"] {
        assert!(tenants::add(&pool, tenant).await.unwrap(), "{tenant}");
    }
    assert_eq!(
        tenants::served(&pool, "primary").await.unwrap(),
        ["primary", "b", "a", "c"]
    );
}

#[tokio::test]
async fn adding_twice_or_removing_what_is_not_there_changes_nothing() {
    let pool = fresh_pool().await;
    assert!(tenants::add(&pool, "t1").await.unwrap());
    assert!(!tenants::add(&pool, "t1").await.unwrap());
    assert!(!tenants::remove(&pool, "t2").await.unwrap());
    assert!(tenants::remove(&pool, "t1").await.unwrap());
    assert!(tenants::list(&pool).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_primary_the_table_does_not_hold_stops_the_start() {
    let pool = fresh_pool().await;
    tenants::add(&pool, "other").await.unwrap();
    let error = tenants::served(&pool, "primary").await.unwrap_err();
    assert!(error.contains("tenants add primary"), "{error}");
    // Nothing was added for it.
    assert_eq!(tenants::list(&pool).await.unwrap(), ["other"]);
}

#[tokio::test]
async fn a_name_that_cannot_be_a_tenant_is_refused_by_the_code_and_the_table() {
    let pool = fresh_pool().await;
    for bad in ["a:b", "", "a b"] {
        assert!(tenants::add(&pool, bad).await.is_err(), "{bad:?}");
        assert!(tenants::served(&pool, bad).await.is_err(), "{bad:?}");
    }
    let direct = sqlx::query("INSERT INTO tenants (id) VALUES ('a:b')")
        .execute(&pool)
        .await;
    assert!(direct.is_err(), "the table takes a name the code refuses");
    assert!(tenants::list(&pool).await.unwrap().is_empty());
}

#[tokio::test]
async fn set_writes_and_clears_a_tenants_limits_and_oauth_apps() {
    use runtara_server::limits::{Limit, TenantLimits};
    use runtara_server::tenants::Changes;

    let pool = fresh_pool().await;
    tenants::add(&pool, "t1").await.unwrap();
    tenants::add(&pool, "t2").await.unwrap();
    let changes = Changes {
        limits: vec![
            (Limit::MaxWorkflows, Some(5)),
            (Limit::ApiRequestsPerMinute, Some(120)),
            (Limit::MaxApiKeys, Some(0)),
        ],
        oauth_apps: Some(Some(vec!["hubspot".into()])),
    };
    assert!(tenants::set(&pool, "t1", &changes).await.unwrap());
    let listed = tenants::list_with_limits(&pool).await.unwrap();
    assert_eq!(
        listed,
        [
            (
                "t1".to_string(),
                TenantLimits {
                    max_workflows: Some(5),
                    api_requests_per_minute: Some(120),
                    max_api_keys: Some(0),
                    oauth_apps: Some(vec!["hubspot".into()]),
                    ..Default::default()
                }
            ),
            ("t2".to_string(), TenantLimits::default()),
        ]
    );

    // NULL again: the server's default; the rest stays.
    let cleared = Changes {
        limits: vec![(Limit::ApiRequestsPerMinute, None)],
        oauth_apps: Some(None),
    };
    assert!(tenants::set(&pool, "t1", &cleared).await.unwrap());
    let rows = tenants::rows(&pool, &["t1".to_string(), "absent".to_string()])
        .await
        .unwrap();
    assert_eq!(
        rows["t1"],
        TenantLimits {
            max_workflows: Some(5),
            max_api_keys: Some(0),
            ..Default::default()
        }
    );
    assert!(!rows.contains_key("absent"));

    // An empty list is no app at all, not every one.
    let none = Changes {
        oauth_apps: Some(Some(Vec::new())),
        ..Default::default()
    };
    tenants::set(&pool, "t2", &none).await.unwrap();
    let rows = tenants::rows(&pool, &["t2".to_string()]).await.unwrap();
    assert_eq!(rows["t2"].oauth_apps, Some(Vec::new()));

    // No such tenant; and the table refuses a rate of 0.
    assert!(!tenants::set(&pool, "absent", &changes).await.unwrap());
    let zero = Changes {
        limits: vec![(Limit::CompilationsPerHour, Some(0))],
        ..Default::default()
    };
    assert!(tenants::set(&pool, "t1", &zero).await.is_err());
}

/// Whether `check` holds of the watched tenant's limits within seconds.
async fn until(
    cache: &runtara_server::limits::LimitsCache,
    check: impl Fn(&runtara_server::limits::TenantLimits) -> bool,
) -> bool {
    let started = std::time::Instant::now();
    while started.elapsed() < std::time::Duration::from_secs(5) {
        if check(&cache.get("watched")) {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    false
}

/// What a second process holds: a cache of its own, kept by the table's
/// notices, sees a change within seconds, without being asked to read again.
#[tokio::test]
async fn a_change_reaches_a_running_cache_within_seconds() {
    use runtara_server::limits::{Limit, LimitsCache, TenantLimits};
    use runtara_server::tenants::Changes;
    use std::sync::Arc;

    let pool = fresh_pool().await;
    tenants::add(&pool, "watched").await.unwrap();
    let defaults = TenantLimits {
        max_api_keys: Some(3),
        ..Default::default()
    };
    let cache = Arc::new(LimitsCache::new(defaults));
    let served = vec!["watched".to_string()];
    cache.load(&pool, &served).await.unwrap();
    assert_eq!(
        cache.get("watched").max_workflows,
        None,
        "no default: unlimited"
    );
    assert_eq!(
        cache.get("watched").max_api_keys,
        Some(3),
        "NULL: the default"
    );
    let following = cache.follow(pool.clone(), served);

    // Whether it is heard, or made before the cache listens (which reads
    // every row as it starts listening), the change arrives.
    let set = Changes {
        limits: vec![(Limit::MaxWorkflows, Some(2)), (Limit::MaxApiKeys, Some(7))],
        ..Default::default()
    };
    tenants::set(&pool, "watched", &set).await.unwrap();
    assert!(
        until(&cache, |limits| {
            limits.max_workflows == Some(2) && limits.max_api_keys == Some(7)
        })
        .await,
        "the change was not heard within seconds: {:?}",
        cache.get("watched")
    );

    // Cleared, it is the default again.
    let cleared = Changes {
        limits: vec![(Limit::MaxApiKeys, None)],
        ..Default::default()
    };
    tenants::set(&pool, "watched", &cleared).await.unwrap();
    assert!(until(&cache, |limits| limits.max_api_keys == Some(3)).await);

    // Removed, it has the defaults alone.
    tenants::remove(&pool, "watched").await.unwrap();
    assert!(until(&cache, |limits| limits.max_workflows.is_none()).await);
    following.abort();
}

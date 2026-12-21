// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The tenants a server serves, kept in its database: added, listed, set and
//! removed, read as the server starts and followed while it runs; and their
//! limits, which a running server's cache follows as they change. Each test works in a database of
//! its own, as the table is the whole server's.
//!
//! Requires `db-integration-tests` and `TEST_RUNTARA_SERVER_DATABASE_URL`.

use runtara_server::tenants;
use runtara_store_postgres::test_db::TestDatabase;

/// A fresh, migrated database cloned from the shared server template.
async fn fresh_db() -> TestDatabase {
    runtara_server::test_db::server_db().await
}

#[tokio::test]
async fn an_empty_table_is_given_the_primary_tenant_on_the_first_start() {
    let db = fresh_db().await;
    let pool = db.pool.clone();
    assert!(tenants::list(&pool).await.unwrap().is_empty());
    assert_eq!(
        tenants::served(&pool, Some("first")).await.unwrap(),
        ["first"]
    );
    assert_eq!(tenants::list(&pool).await.unwrap(), ["first"]);
    // The next start finds it.
    assert_eq!(
        tenants::served(&pool, Some("first")).await.unwrap(),
        ["first"]
    );
}

#[tokio::test]
async fn the_primary_comes_first_then_the_others_as_they_were_added() {
    let db = fresh_db().await;
    let pool = db.pool.clone();
    for tenant in ["b", "a", "primary", "c"] {
        assert!(tenants::add(&pool, tenant).await.unwrap(), "{tenant}");
    }
    assert_eq!(
        tenants::served(&pool, Some("primary")).await.unwrap(),
        ["primary", "b", "a", "c"]
    );
}

#[tokio::test]
async fn adding_twice_or_removing_what_is_not_there_changes_nothing() {
    let db = fresh_db().await;
    let pool = db.pool.clone();
    assert!(tenants::add(&pool, "t1").await.unwrap());
    assert!(!tenants::add(&pool, "t1").await.unwrap());
    assert!(!tenants::remove(&pool, "t2", Some("primary")).await.unwrap());
    assert!(tenants::remove(&pool, "t1", Some("primary")).await.unwrap());
    assert!(tenants::list(&pool).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_primary_the_table_does_not_hold_stops_the_start() {
    let db = fresh_db().await;
    let pool = db.pool.clone();
    tenants::add(&pool, "other").await.unwrap();
    let error = tenants::served(&pool, Some("primary")).await.unwrap_err();
    assert!(error.contains("tenants add primary"), "{error}");
    // Nothing was added for it.
    assert_eq!(tenants::list(&pool).await.unwrap(), ["other"]);
}

#[tokio::test]
async fn a_name_that_cannot_be_a_tenant_is_refused_by_the_code_and_the_table() {
    let db = fresh_db().await;
    let pool = db.pool.clone();
    for bad in ["a:b", "", "a b"] {
        assert!(tenants::add(&pool, bad).await.is_err(), "{bad:?}");
        assert!(tenants::served(&pool, Some(bad)).await.is_err(), "{bad:?}");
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

    let db = fresh_db().await;
    let pool = db.pool.clone();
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

    let db = fresh_db().await;
    let pool = db.pool.clone();
    tenants::add(&pool, "watched").await.unwrap();
    let defaults = TenantLimits {
        max_api_keys: Some(3),
        ..Default::default()
    };
    let cache = Arc::new(LimitsCache::new(defaults));
    let served = vec!["watched".to_string()];
    cache.load(&pool, &served).await.unwrap();
    let live = tenants::LiveTenants::new(Some("primary".to_owned()), served);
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
    let following = live.follow(pool.clone(), cache.clone());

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
    tenants::remove(&pool, "watched", Some("primary"))
        .await
        .unwrap();
    assert!(until(&cache, |limits| limits.max_workflows.is_none()).await);
    following.abort();
}

/// Whether `check` holds within seconds.
async fn eventually(check: impl Fn() -> bool) -> bool {
    let started = std::time::Instant::now();
    while started.elapsed() < std::time::Duration::from_secs(5) {
        if check() {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    false
}

/// Whether `check` holds of what `live` serves within seconds.
async fn until_served(live: &tenants::LiveTenants, check: impl Fn(&[String]) -> bool) -> bool {
    eventually(|| check(&live.current())).await
}

/// A running server follows the table: a tenant added is served within
/// seconds, with its limits, and one removed is no longer; the primary stays
/// first throughout.
#[tokio::test]
async fn a_running_server_serves_a_tenant_added_and_stops_serving_one_removed() {
    use runtara_server::limits::{Limit, LimitsCache, TenantLimits};
    use runtara_server::tenants::Changes;
    use std::sync::Arc;

    let db = fresh_db().await;
    let pool = db.pool.clone();
    tenants::add(&pool, "primary").await.unwrap();
    let live = tenants::LiveTenants::new(
        Some("primary".to_owned()),
        tenants::served(&pool, Some("primary")).await.unwrap(),
    );
    assert_eq!(&*live.current(), ["primary"]);
    let cache = Arc::new(LimitsCache::new(TenantLimits::default()));
    let mut told = live.subscribe();
    let following = live.follow(pool.clone(), cache.clone());

    tenants::add(&pool, "joined").await.unwrap();
    let set = Changes {
        limits: vec![(Limit::MaxWorkflows, Some(3))],
        ..Default::default()
    };
    tenants::set(&pool, "joined", &set).await.unwrap();
    assert!(
        until_served(&live, |served| served == ["primary", "joined"]).await,
        "the tenant added was not served within seconds: {:?}",
        live.current()
    );
    assert!(live.serves("joined"));
    assert!(
        eventually(|| cache.get("joined").max_workflows == Some(3)).await,
        "its limits came with it"
    );
    // Whoever follows the set is told.
    tokio::time::timeout(std::time::Duration::from_secs(5), told.changed())
        .await
        .expect("a change is told")
        .unwrap();

    tenants::add(&pool, "later").await.unwrap();
    assert!(until_served(&live, |served| served == ["primary", "joined", "later"]).await);

    assert!(
        tenants::remove(&pool, "joined", Some("primary"))
            .await
            .unwrap()
    );
    assert!(
        until_served(&live, |served| served == ["primary", "later"]).await,
        "the tenant removed was still served: {:?}",
        live.current()
    );
    assert!(!live.serves("joined"));
    assert_eq!(cache.get("joined").max_workflows, None, "its row is gone");

    // Its data stays: added again, it is served again.
    tenants::add(&pool, "joined").await.unwrap();
    assert!(until_served(&live, |served| served.contains(&"joined".to_string())).await);
    following.abort();
}

/// The primary tenant cannot be removed: the server's single-tenant
/// surfaces answer for it. Were its row gone all the same, a running server
/// would keep serving it, first.
#[tokio::test]
async fn the_primary_tenant_cannot_be_removed() {
    use runtara_server::limits::{LimitsCache, TenantLimits};

    let db = fresh_db().await;
    let pool = db.pool.clone();
    tenants::add(&pool, "primary").await.unwrap();
    tenants::add(&pool, "other").await.unwrap();
    let error = tenants::remove(&pool, "primary", Some("primary"))
        .await
        .unwrap_err();
    assert!(error.contains("primary tenant"), "{error}");
    assert_eq!(tenants::list(&pool).await.unwrap(), ["primary", "other"]);

    let live = tenants::LiveTenants::new(
        Some("primary".to_owned()),
        tenants::served(&pool, Some("primary")).await.unwrap(),
    );
    sqlx::query("DELETE FROM tenants WHERE id = 'primary'")
        .execute(&pool)
        .await
        .unwrap();
    let cache = LimitsCache::new(TenantLimits::default());
    live.reload(&pool, &cache).await.unwrap();
    assert_eq!(&*live.current(), ["primary", "other"]);
}

/// Primary-less multi-tenant mode (`TENANT_ID` unset, `RUNTARA_MULTI_TENANT=true`):
/// an empty table boots with 0 served tenants and zero writes, follows live
/// `tenants::add` + limits via `NOTIFY`, and allows removing every tenant
/// (including the first) back down to 0 without a restart.
#[tokio::test]
async fn primary_less_mode_boots_empty_follows_add_and_removes_back_to_empty() {
    use runtara_server::limits::{Limit, LimitsCache, TenantLimits};
    use runtara_server::tenants::Changes;
    use std::sync::Arc;

    let db = fresh_db().await;
    let pool = db.pool.clone();

    // Boots cleanly on an empty table without inserting any row.
    let initial = tenants::served(&pool, None).await.unwrap();
    assert!(initial.is_empty());
    assert!(tenants::list(&pool).await.unwrap().is_empty());

    let live = tenants::LiveTenants::new(None, initial);
    assert_eq!(live.primary(), None);
    assert!(live.current().is_empty());
    assert!(!live.serves("first"));

    let cache = Arc::new(LimitsCache::new(TenantLimits::default()));
    let following = live.follow(pool.clone(), cache.clone());

    // Add first tenant and set a limit: picked up live via NOTIFY.
    assert!(tenants::add(&pool, "first").await.unwrap());
    let set = Changes {
        limits: vec![(Limit::MaxWorkflows, Some(9))],
        ..Default::default()
    };
    assert!(tenants::set(&pool, "first", &set).await.unwrap());
    assert!(until_served(&live, |served| served == ["first"]).await);
    assert!(live.serves("first"));
    assert!(eventually(|| cache.get("first").max_workflows == Some(9)).await);

    // Removing the only / first tenant succeeds and returns served set to empty.
    assert!(tenants::remove(&pool, "first", None).await.unwrap());
    assert!(until_served(&live, |served| served.is_empty()).await);
    assert!(!live.serves("first"));
    assert_eq!(cache.get("first").max_workflows, None);

    following.abort();
}

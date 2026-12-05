// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The tenants a server serves, kept in its database: added, listed and
//! removed, and read as the server starts. Each test works in a database of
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

// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Postgres-backed tests for the tenant-metrics aggregation.
//!
//! These live beside the query instead of in `tests/` because they exercise it
//! below the handler that guards it. `handle_get_tenant_metrics` refuses more
//! than [`crate::handlers::MAX_METRIC_BUCKETS`] buckets, and the finest-width
//! case here deliberately asks for 1441 — the width most likely to expose a
//! misalignment between the empty-bucket spine and the aggregate. They also
//! assert on `MetricsBucketRow`'s `Option<f64>` memory figures, which the
//! handler narrows to `Option<i64>`. Routing them through the public API would
//! mean rewriting the assertions to fit the refactor.

use runtara_core::persistence::Persistence;
use runtara_store_postgres::PostgresPersistence;
use uuid::Uuid;

use super::*;

#[tokio::test]
async fn run_label_search_filters_before_pagination_and_counts_duplicates() {
    use runtara_core::{domain::InstanceStatus, persistence::CompleteInstanceParams};
    let _db = crate::test_support::db().await;
    let pool = _db.pool.clone();
    let persistence = PostgresPersistence::new(pool.clone());
    let tenant = format!("run-label-{}", Uuid::new_v4());
    let other_tenant = format!("run-label-other-{}", Uuid::new_v4());
    for index in 0..28 {
        let id = format!("{tenant}-{index:02}");
        persistence
            .try_register_instance_with_label(
                &id,
                if index == 27 { &other_tenant } else { &tenant },
                None,
                if index % 3 == 0 {
                    Some("Order/12 [done] (v1.2)")
                } else {
                    None
                },
            )
            .await
            .unwrap();
        let params = CompleteInstanceParams::new(&id, InstanceStatus::Completed).with_output(b"{}");
        persistence.complete_instance(params).await.unwrap();
        // Identical timestamps exercise the ordering tie-breaker.
        sqlx::query(
            "UPDATE instances SET created_at = $2, finished_at = $2 WHERE instance_id = $1",
        )
        .bind(&id)
        .bind(epoch(1_000))
        .execute(&pool)
        .await
        .unwrap();
    }
    let mut options = ListInstancesOptions {
        tenant_id: Some(tenant.clone()),
        search: Some("ORDER/12 [done]".into()),
        limit: 4,
        ..Default::default()
    };
    let mut ids = Vec::new();
    for page in 0..3 {
        options.offset = page * 4;
        assert_eq!(count_instances(&pool, &options).await.unwrap(), 9);
        ids.extend(
            list_instances(&pool, &options)
                .await
                .unwrap()
                .into_iter()
                .map(|i| i.instance_id),
        );
    }
    assert_eq!(ids.len(), 9);
    assert_eq!(
        ids.iter().collect::<std::collections::HashSet<_>>().len(),
        9
    );
    options.offset = 100;
    assert!(list_instances(&pool, &options).await.unwrap().is_empty());
    assert_eq!(count_instances(&pool, &options).await.unwrap(), 9);
    options.offset = 0;
    options.search = None;
    options.run_label = Some("Order/12 [done] (v1.2)".into());
    assert_eq!(count_instances(&pool, &options).await.unwrap(), 9);
    options.statuses = Some(vec!["failed".into()]);
    assert_eq!(count_instances(&pool, &options).await.unwrap(), 0);
    options.statuses = None;
    options.created_after = Some(epoch(1_001));
    assert_eq!(count_instances(&pool, &options).await.unwrap(), 0);
    options.created_after = None;
    options.run_label = None;
    for term in ["%", "_", "\\"] {
        options.search = Some(term.into());
        assert_eq!(count_instances(&pool, &options).await.unwrap(), 0);
    }
    // A workflow filter must intersect the label predicate before pagination.
    let image_id = format!("{tenant}-image");
    sqlx::query("INSERT INTO images (image_id, tenant_id, name, binary_path) VALUES ($1, $2, 'invoice:1', '/test-only')")
        .bind(&image_id).bind(&tenant).execute(&pool).await.unwrap();
    sqlx::query(
        "INSERT INTO instance_images (instance_id, image_id, tenant_id) VALUES ($1, $2, $3)",
    )
    .bind(format!("{tenant}-00"))
    .bind(&image_id)
    .bind(&tenant)
    .execute(&pool)
    .await
    .unwrap();
    options.search = Some("Order/12".into());
    options.image_name_prefix = Some("invoice:".into());
    assert_eq!(count_instances(&pool, &options).await.unwrap(), 1);
    assert_eq!(list_instances(&pool, &options).await.unwrap().len(), 1);
    options.search = Some("search by workflow name".into());
    options.search_workflow_ids = vec!["invoice".into()];
    assert_eq!(count_instances(&pool, &options).await.unwrap(), 1);
    assert_eq!(list_instances(&pool, &options).await.unwrap().len(), 1);
    // The database enforces the same constraints even outside application code.
    let id = format!("{tenant}-00");
    for invalid in [
        "bad\nlabel".to_owned(),
        "   ".to_owned(),
        "\u{200b}".to_owned(),
        "x\u{a0}y".to_owned(),
        "x".repeat(1025),
        "".into(),
    ] {
        assert!(
            sqlx::query("UPDATE instances SET run_label = $2 WHERE instance_id = $1")
                .bind(&id)
                .bind(invalid)
                .execute(&pool)
                .await
                .is_err()
        );
    }
    // The widened column and constraint accept, and filter on, the maximum length.
    let longest = "x".repeat(1024);
    sqlx::query("UPDATE instances SET run_label = $2 WHERE instance_id = $1")
        .bind(&id)
        .bind(&longest)
        .execute(&pool)
        .await
        .unwrap();
    let options = ListInstancesOptions {
        tenant_id: Some(tenant.clone()),
        run_label: Some(longest),
        limit: 4,
        ..Default::default()
    };
    assert_eq!(count_instances(&pool, &options).await.unwrap(), 1);
    let listed = list_instances(&pool, &options).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].instance_id, id);
}

// ============================================================================
// Tenant metrics aggregation
//
// The aggregation buckets by flooring the Unix epoch to a multiple of the
// requested width. These tests pin the two properties that flooring has to
// hold on to - the empty-bucket spine and the join alignment between spine and
// aggregate - because when either breaks the query still returns rows, just
// wrong ones.
// ============================================================================

/// A fixed, aligned instant so bucket boundaries are arithmetic, not clock luck.
fn epoch(seconds: i64) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::from_timestamp(seconds, 0).expect("timestamp in range")
}

#[tokio::test]
async fn start_labels_find_ten_unfinished_runs_beyond_the_first_thousand_row_page() {
    let _db = crate::test_support::db().await;
    let pool = _db.pool.clone();
    let tenant = format!("label-pages-{}", Uuid::new_v4());
    let image = format!("{tenant}-image");
    let label = " Order_123:/?% ";
    sqlx::query("INSERT INTO images (image_id, tenant_id, name, binary_path) VALUES ($1, $2, 'labels-workflow:1', '/test-only')")
        .bind(&image).bind(&tenant).execute(&pool).await.unwrap();
    // The ten matches are the oldest, unfinished runs. A first-page post-filter
    // would see only completed non-matches, even with a page size of 500.
    sqlx::query("INSERT INTO instances (instance_id, tenant_id, status, created_at, run_label) SELECT $1 || '-' || n, $1, CASE WHEN n < 10 THEN 'suspended' ELSE 'completed' END::instance_status, to_timestamp(1000 + n), CASE WHEN n < 10 THEN $2 ELSE NULL END FROM generate_series(0, 999) n")
        .bind(&tenant).bind(label).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO instance_images (instance_id, tenant_id, image_id) SELECT instance_id, tenant_id, $2 FROM instances WHERE tenant_id = $1")
        .bind(&tenant).bind(&image).execute(&pool).await.unwrap();
    let mut options = ListInstancesOptions {
        tenant_id: Some(tenant.clone()),
        image_name_prefix: Some("labels-workflow:".into()),
        run_label: Some(label.into()),
        statuses: Some(vec!["suspended".into(), "running".into()]),
        created_after: Some(epoch(1_000)),
        created_before: Some(epoch(1_010)),
        limit: 3,
        ..Default::default()
    };
    let mut ids = std::collections::HashSet::new();
    for offset in [0, 3, 6, 9] {
        options.offset = offset;
        assert_eq!(count_instances(&pool, &options).await.unwrap(), 10);
        for instance in list_instances(&pool, &options).await.unwrap() {
            assert_eq!(instance.run_label.as_deref(), Some(label));
            assert_eq!(instance.status, "suspended");
            assert!(
                ids.insert(instance.instance_id),
                "pagination must not repeat rows"
            );
        }
    }
    assert_eq!(ids.len(), 10);
    options.offset = 0;
    options.created_after = Some(epoch(1_001));
    options.created_before = Some(epoch(1_009));
    assert_eq!(count_instances(&pool, &options).await.unwrap(), 8);
    options.finished_after = Some(epoch(0));
    assert_eq!(count_instances(&pool, &options).await.unwrap(), 0);
    options.finished_after = None;
    options.run_label = Some(label.trim().into());
    assert_eq!(count_instances(&pool, &options).await.unwrap(), 0);
    options.run_label = Some(label.into());
    options.tenant_id = Some(format!("{tenant}-other"));
    assert_eq!(count_instances(&pool, &options).await.unwrap(), 0);
    options.tenant_id = Some(tenant);
    options.image_name_prefix = Some("another-workflow:".into());
    assert_eq!(count_instances(&pool, &options).await.unwrap(), 0);
}

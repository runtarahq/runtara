// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The validation gate, diagnostics and concurrency of Lisp source writes.
//!
//! Requires the explicit `db-integration-tests` feature and a live Postgres.

use std::sync::Arc;

use runtara_server::api::repositories::workflows::{SourceBase, WorkflowRepository};
use runtara_server::api::services::workflows::{ServiceError, WorkflowService};
use sqlx::PgPool;
use uuid::Uuid;

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

const VALID: &str = "(ns demo.gate\n  (:require [runtara.core :as wf]))\n\n(defn run [data]\n  (let [pause (wf/delay 10)]\n    {:ok true}))\n";
const INVALID: &str = "(ns demo.gate\n  (:require [runtara.core :as wf]))\n\n(defn run [data]\n  (let [pause (wf/delay 10)]\n    {:ok unknownVar}))\n";

static CONFIG: std::sync::Once = std::sync::Once::new();

fn init_config() {
    CONFIG.call_once(|| {
        for (key, value) in [("TENANT_ID", "test-tenant"), ("VALKEY_HOST", "127.0.0.1")] {
            if std::env::var(key).is_err() {
                unsafe { std::env::set_var(key, value) };
            }
        }
        runtara_server::config::init(
            runtara_server::config::Config::from_env().expect("test configuration must load"),
        );
    });
}

async fn pool() -> PgPool {
    init_config();
    let url = std::env::var("TEST_RUNTARA_SERVER_DATABASE_URL")
        .or_else(|_| std::env::var("RUNTARA_SERVER_DATABASE_URL"))
        .expect("db-integration-tests requires a server database URL");
    let pool = PgPool::connect(&url)
        .await
        .expect("required server test database must accept connections");
    MIGRATOR
        .run(&pool)
        .await
        .expect("required server migrations must succeed");
    pool
}

async fn workflow(pool: &PgPool) -> (String, String, WorkflowService, Arc<WorkflowRepository>) {
    let tenant = format!("t-{}", Uuid::new_v4());
    let workflow_id = format!("wf-{}", Uuid::new_v4().simple());
    sqlx::query(
        "INSERT INTO workflows (tenant_id, workflow_id, version_count, latest_version)
         VALUES ($1, $2, 0, 0)",
    )
    .bind(&tenant)
    .bind(&workflow_id)
    .execute(pool)
    .await
    .expect("seeding a workflow must succeed");
    let repository = Arc::new(WorkflowRepository::new(pool.clone()));
    // The server validates on a runner; with no runner here, the test
    // validates natively, as the validator placed there does.
    let service = WorkflowService::without_engine(
        repository.clone(),
        Arc::new(runtara_dsl::agent_meta::AgentCatalog::from_agents(
            Vec::new(),
        )),
    )
    .validating_with(Arc::new(|root, lisp, catalog| {
        runtara_workflows::validate_lisp_workflow_closure(
            root,
            &lisp.root_source,
            catalog,
            &lisp.children,
        )
    }));
    (tenant, workflow_id, service, repository)
}

#[tokio::test]
async fn the_in_place_patch_refuses_what_a_new_version_would() {
    let pool = pool().await;
    let (tenant, id, service, _) = workflow(&pool).await;
    let (version, _) = service
        .update_lisp_workflow(&tenant, &id, VALID.into(), None, None, None)
        .await
        .expect("a valid source saves");

    let refused = service
        .patch_version_lisp(&tenant, &id, version, INVALID.into(), None, None)
        .await
        .expect_err("an unbound symbol is refused in place too");
    let ServiceError::WorkflowValidationError { errors, .. } = refused else {
        panic!("expected a validation error, got {refused:?}");
    };
    let error = errors
        .iter()
        .find(|e| e.code == "L031")
        .unwrap_or_else(|| panic!("expected L031 in {errors:?}"));
    assert_eq!(error.line, Some(6), "{error:?}");
    assert!(error.col.is_some() && error.end_col.is_some(), "{error:?}");
    let excerpt = error.excerpt.as_deref().expect("an excerpt");
    assert!(
        excerpt.contains("     6\t    {:ok unknownVar}))"),
        "{excerpt}"
    );
    assert!(excerpt.contains('^'), "{excerpt}");

    let stored = service
        .read_lisp_source(&tenant, &id, Some(version))
        .await
        .expect("the version reads");
    assert_eq!(stored.source, VALID, "nothing was written");
}

#[tokio::test]
async fn a_parse_error_carries_its_position() {
    let pool = pool().await;
    let (tenant, id, service, _) = workflow(&pool).await;
    let refused = service
        .update_lisp_workflow(
            &tenant,
            &id,
            "(ns demo.gate)\n(defn run [data]\n  (let [a 1]\n".into(),
            None,
            None,
            None,
        )
        .await
        .expect_err("unbalanced source is refused");
    let ServiceError::WorkflowValidationError { errors, .. } = refused else {
        panic!("expected a validation error, got {refused:?}");
    };
    assert!(errors[0].line.is_some(), "{errors:?}");
    assert!(errors[0].excerpt.is_some(), "{errors:?}");
}

#[tokio::test]
async fn a_stale_base_is_a_conflict_with_the_current_source() {
    let pool = pool().await;
    let (tenant, id, service, _) = workflow(&pool).await;
    let saved = service
        .save_lisp_source(&tenant, &id, VALID, None, None, false)
        .await
        .expect("the first source saves without a base");
    assert_eq!(saved.version, 1);
    assert!(saved.created_version);

    let edited = VALID.replace("10", "20");
    let stale = SourceBase {
        version: 1,
        checksum: "not-the-checksum".into(),
    };
    let refused = service
        .save_lisp_source(&tenant, &id, &edited, Some(stale.clone()), None, false)
        .await
        .expect_err("a stale checksum is refused");
    let ServiceError::SourceConflict(conflict) = refused else {
        panic!("expected a conflict, got {refused:?}");
    };
    assert_eq!(conflict.version, 1);
    assert_eq!(conflict.checksum, saved.checksum);
    assert_eq!(conflict.source, VALID);

    // The REST patch route's base is checked the same way, under the row lock.
    let refused = service
        .patch_version_lisp(&tenant, &id, 1, edited.clone(), None, Some(stale))
        .await
        .expect_err("the patch route checks base too");
    assert!(
        matches!(refused, ServiceError::SourceConflict(_)),
        "{refused:?}"
    );

    let missing = service
        .save_lisp_source(&tenant, &id, &edited, None, None, false)
        .await
        .expect_err("base is required once there is a version");
    assert!(
        matches!(missing, ServiceError::ValidationError(_)),
        "{missing:?}"
    );
}

#[tokio::test]
async fn edits_follow_the_version_rule() {
    let pool = pool().await;
    let (tenant, id, service, repository) = workflow(&pool).await;
    let v1 = service
        .save_lisp_source(&tenant, &id, VALID, None, None, false)
        .await
        .expect("v1 saves");
    let base = SourceBase {
        version: v1.version,
        checksum: v1.checksum.clone(),
    };

    // The latest version is the current one: an edit makes a new version.
    let second = VALID.replace("10", "20");
    let v2 = service
        .save_lisp_source(&tenant, &id, &second, Some(base), None, false)
        .await
        .expect("an edit of the current version saves");
    assert_eq!(v2.version, 2);
    assert!(v2.created_version);

    // v1 is chosen as current: v2 is a draft, edited in place.
    repository
        .set_current_version(&tenant, &id, 1)
        .await
        .expect("v1 becomes current");
    let third = VALID.replace("10", "30");
    let in_place = service
        .save_lisp_source(
            &tenant,
            &id,
            &third,
            Some(SourceBase {
                version: 2,
                checksum: v2.checksum.clone(),
            }),
            None,
            false,
        )
        .await
        .expect("the draft is edited in place");
    assert_eq!(in_place.version, 2);
    assert!(!in_place.created_version);

    // check_only writes nothing.
    let checked = service
        .save_lisp_source(
            &tenant,
            &id,
            &VALID.replace("10", "40"),
            Some(SourceBase {
                version: 2,
                checksum: in_place.checksum.clone(),
            }),
            None,
            true,
        )
        .await
        .expect("check_only validates");
    assert!(!checked.saved);
    let stored = service
        .read_lisp_source(&tenant, &id, None)
        .await
        .expect("latest reads");
    assert_eq!(stored.version, 2);
    assert_eq!(stored.source, third);
    assert_eq!(stored.checksum, in_place.checksum);
    assert!(stored.is_latest && !stored.is_current);

    // CRLF is stored as LF.
    let crlf = VALID.replace("10", "50").replace('\n', "\r\n");
    let saved = service
        .save_lisp_source(
            &tenant,
            &id,
            &crlf,
            Some(SourceBase {
                version: 2,
                checksum: stored.checksum,
            }),
            None,
            false,
        )
        .await
        .expect("a CRLF source saves");
    let stored = service
        .read_lisp_source(&tenant, &id, Some(saved.version))
        .await
        .expect("reads");
    assert!(!stored.source.contains('\r'));
}

#[tokio::test]
async fn create_saves_its_source_as_the_first_version_or_creates_nothing() {
    let pool = pool().await;
    let (tenant, _, service, _) = workflow(&pool).await;
    let created = service
        .create_workflow(
            &tenant,
            "Gate".into(),
            String::new(),
            None,
            "u_1",
            None,
            None,
            None,
            Vec::new(),
            Some(VALID.into()),
            None,
        )
        .await
        .expect("a valid source creates the workflow");
    assert_eq!(created.last_version_number, 1);
    let stored = service
        .read_lisp_source(&tenant, &created.id, Some(1))
        .await
        .expect("the first version reads");
    assert_eq!(stored.source, VALID);

    let count = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM workflows WHERE tenant_id = $1")
            .bind(&tenant)
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    let before = count().await;
    let refused = service
        .create_workflow(
            &tenant,
            "Broken".into(),
            String::new(),
            None,
            "u_1",
            None,
            None,
            None,
            Vec::new(),
            Some(INVALID.into()),
            None,
        )
        .await;
    assert!(
        matches!(refused, Err(ServiceError::WorkflowValidationError { .. })),
        "an invalid source is refused"
    );
    assert_eq!(
        count().await,
        before,
        "a refused source creates no workflow"
    );
}

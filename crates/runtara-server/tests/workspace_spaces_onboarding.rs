//! DB integration tests for Milestone M2:
//! Workspace, Spaces, Dimensions & Cuts, Rollup/Overview/Groups, People & Invitations,
//! Onboarding, AI Tool, and Table Auto-Grouping.
//!
//! Requires `db-integration-tests` and `TEST_RUNTARA_SERVER_DATABASE_URL`.

use std::sync::Arc;

use chrono::Utc;
use runtara_server::api::dto::onboarding::*;
use runtara_server::api::dto::people::*;
use runtara_server::api::dto::spaces::*;
use runtara_server::api::dto::workspace::*;
use runtara_server::api::repositories::spaces::SpaceRepository;
use runtara_server::api::services::onboarding::OnboardingService;
use runtara_server::api::services::people::PeopleService;
use runtara_server::api::services::spaces::{
    Placed, SpaceError, SpaceRemoved, SpaceService, SpaceUpdated,
};
use runtara_server::auth::{AuthContext, AuthMethod, MembershipPolicy};
use runtara_server::authz::Role;
use runtara_server::engine::Engine;
use runtara_server::runtime_client::RuntimeClient;
use runtara_server::workers::execution_engine::ExecutionEngine;
use runtara_store_postgres::tenant_scope::scoped;
use sqlx::PgPool;
use uuid::Uuid;

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

fn server_db_url() -> String {
    std::env::var("TEST_RUNTARA_SERVER_DATABASE_URL")
        .or_else(|_| std::env::var("RUNTARA_SERVER_DATABASE_URL"))
        .expect("db-integration-tests requires TEST_RUNTARA_SERVER_DATABASE_URL")
}

async fn setup_pool() -> PgPool {
    let pool = PgPool::connect(&server_db_url()).await.expect("connect");
    MIGRATOR.run(&pool).await.expect("migrate");
    pool
}

fn owner_auth(tenant: &str) -> AuthContext {
    let mut auth = AuthContext::new(tenant.to_string(), "u_owner".to_string(), AuthMethod::Jwt);
    auth.name = Some("Ada Lovelace".to_string());
    auth.email = Some("ada@acme.test".to_string());
    auth.role = Some(Role::Owner);
    auth
}

#[tokio::test]
async fn concurrent_auto_provisioning_and_workspace_sync() {
    let pool = setup_pool().await;
    let tenant = format!("m2-ws-{}", Uuid::new_v4().simple());
    let auth = owner_auth(&tenant);

    let service = SpaceService::new(SpaceRepository::new(pool.clone()));
    let onboarding_svc = OnboardingService::new(SpaceRepository::new(pool.clone()));

    // Concurrent first load (mimicking Promise.all([workspace(), setup(), spaces()]))
    let (r1, r2, r3) = tokio::join!(
        scoped(tenant.clone(), service.get_workspace(&tenant, &auth)),
        scoped(tenant.clone(), service.list_spaces(&tenant)),
        scoped(tenant.clone(), onboarding_svc.get_setup(&tenant, &auth)),
    );
    let ws = r1.unwrap();
    let spaces = r2.unwrap();
    let setup = r3.unwrap();

    assert_eq!(ws.tenant_id, tenant);
    assert_eq!(ws.time_zone, "UTC");
    assert_eq!(ws.me.initials, "AL");
    assert_eq!(spaces.spaces.len(), 1);
    assert_eq!(spaces.spaces[0].id, ws.top_space_id);
    assert_eq!(setup.page, 1);

    // PATCH workspace updates top space name and onboarding company
    let updated = scoped(
        tenant.clone(),
        service.update_workspace(
            &tenant,
            &auth,
            UpdateWorkspaceRequest {
                name: Some("  Acme Corp  ".to_string()),
                description: Some("  Automation HQ  ".to_string()),
                time_zone: Some("Europe/Berlin".to_string()),
            },
        ),
    )
    .await
    .unwrap();
    assert_eq!(updated.name, "Acme Corp");
    assert_eq!(updated.description, "Automation HQ");
    assert_eq!(updated.time_zone, "Europe/Berlin");

    let spaces_after = scoped(tenant.clone(), service.list_spaces(&tenant))
        .await
        .unwrap();
    assert_eq!(spaces_after.spaces[0].name, "Acme Corp");
}

#[tokio::test]
async fn spaces_organisation_people_and_grouping_flow() {
    let pool = setup_pool().await;
    let tenant = format!("m2-org-{}", Uuid::new_v4().simple());
    let auth = owner_auth(&tenant);

    let repo = SpaceRepository::new(pool.clone());
    let space_svc = SpaceService::new(repo.clone());
    let people_svc = PeopleService::new(repo.clone());
    let onboarding_svc = OnboardingService::new(repo.clone());

    let workflow_repo = Arc::new(
        runtara_server::api::repositories::workflows::WorkflowRepository::new(pool.clone()),
    );
    let (event_tx, _event_rx) = tokio::sync::mpsc::channel(1);
    let exec_engine = Arc::new(ExecutionEngine::new(
        pool.clone(),
        workflow_repo,
        None::<Arc<RuntimeClient>>,
        None,
        runtara_server::product_events::ProductEventSink::new(event_tx),
    ));
    let engine: Arc<dyn Engine> = Arc::new(runtara_server::engine::LocalEngine::new(
        None,
        exec_engine,
        pool.clone(),
    ));

    // 1. Create organisation from suggestion
    let sug = OnboardingService::organisation_suggestion("team_region").unwrap();
    let org_res = scoped(
        tenant.clone(),
        onboarding_svc.create_organisation(
            &tenant,
            &auth,
            CreateOrganisationRequest {
                structure: Structure::TeamRegion,
                dimensions: sug
                    .dimensions
                    .into_iter()
                    .map(|d| CreateOrganisationDimension {
                        key: d.key,
                        name: d.name,
                        noun: d.noun,
                        none_label: d.none_label,
                        values: d.values,
                    })
                    .collect(),
            },
        ),
    )
    .await
    .unwrap();
    assert_eq!(org_res.dimensions.len(), 2);
    assert_eq!(org_res.spaces.len(), 8);

    // Re-running organisation fails with already_organised
    let err = scoped(
        tenant.clone(),
        onboarding_svc.create_organisation(
            &tenant,
            &auth,
            CreateOrganisationRequest {
                structure: Structure::Clean,
                dimensions: vec![],
            },
        ),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        err,
        runtara_server::api::services::onboarding::OnboardingError::Space(SpaceError::Conflict {
            code: "already_organised",
            ..
        })
    ));

    // 2. Patch setup + finish dispatches staged invitations
    let setup = scoped(
        tenant.clone(),
        onboarding_svc.patch_setup(
            &tenant,
            &auth,
            MembershipPolicy::Required,
            SetupPatch {
                page: Some(5),
                areas: Some(vec![HelpArea::Orders, HelpArea::Approvals]),
                invitations: Some(vec![
                    SetupInvitePatch {
                        email: Some("bob@acme.test".to_string()),
                        role: Some("admin".to_string()),
                        space_id: None,
                    },
                    SetupInvitePatch {
                        email: Some("ada@acme.test".to_string()),
                        role: Some("member".to_string()),
                        space_id: None,
                    },
                ]),
                ..Default::default()
            },
        ),
    )
    .await
    .unwrap();
    assert_eq!(setup.page, 5);
    assert_eq!(setup.invitations.len(), 2);

    let finished = scoped(
        tenant.clone(),
        onboarding_svc.finish_setup(&tenant, &auth, MembershipPolicy::Required),
    )
    .await
    .unwrap();
    assert!(finished.finished);
    assert_eq!(finished.invited, Some(1));
    assert_eq!(finished.skipped.as_ref().map(|s| s.len()), Some(1));
    assert_eq!(
        finished.skipped.as_ref().unwrap()[0].reason,
        SkippedReason::Member
    );

    let people = scoped(tenant.clone(), people_svc.get_people(&tenant, &auth))
        .await
        .unwrap();
    assert_eq!(people.members.len(), 1);
    assert!(people.members[0].you);
    assert_eq!(people.invitations.len(), 1);

    // 3. Space overview, rollup, groups
    let ws = scoped(tenant.clone(), space_svc.get_workspace(&tenant, &auth))
        .await
        .unwrap();
    let overview = scoped(
        tenant.clone(),
        space_svc.compute_space_overview(&tenant, engine.as_ref(), &ws.top_space_id, None),
    )
    .await
    .unwrap();
    assert_eq!(overview.children.len(), 4); // 4 teams, not 4 regions

    let groups = scoped(
        tenant.clone(),
        space_svc.compute_groups(
            &tenant,
            engine.as_ref(),
            &ws.top_space_id,
            Some(&org_res.dimensions[1].id),
        ),
    )
    .await
    .unwrap();
    assert_eq!(groups.rows.len(), 5); // 4 regions + None row last
    assert!(groups.rows.last().unwrap().value.is_none());

    // 4. Table grouping suggestion & apply on 20 legacy object_schema rows
    for i in 0..20 {
        let name = if i < 12 {
            format!("orders_item_{i}")
        } else {
            format!("invoices_row_{i}")
        };
        scoped(tenant.clone(), async {
            sqlx::query(
                "INSERT INTO object_schema (id, tenant_id, name, table_name, columns, updated_at) \
                 VALUES ($1, $2, $3, $3, '[]'::jsonb, $4)",
            )
            .bind(format!("tbl_{i}_{}", Uuid::new_v4().simple()))
            .bind(&tenant)
            .bind(&name)
            .bind(Utc::now())
            .execute(&pool)
            .await
            .unwrap();
        })
        .await;
    }

    let gs = scoped(
        tenant.clone(),
        space_svc.grouping_suggestion(&tenant, engine.as_ref(), &ws.top_space_id),
    )
    .await
    .unwrap()
    .expect("should suggest groups for 20 direct tables");
    assert_eq!(gs.direct_count, 20);
    assert_eq!(gs.groups.len(), 2);

    let applied = scoped(
        tenant.clone(),
        space_svc.apply_grouping(
            &tenant,
            engine.as_ref(),
            &ws.top_space_id,
            ApplyGroupingRequest {
                groups: gs
                    .groups
                    .into_iter()
                    .map(|g| ApplyGroupingGroupRequest {
                        name: g.name,
                        table_ids: g.tables.into_iter().map(|t| t.id).collect(),
                    })
                    .collect(),
            },
        ),
    )
    .await
    .unwrap();
    assert_eq!(applied.spaces.len(), 2);
    assert_eq!(applied.moved, 20);

    // Dismissed after apply -> None
    let after = scoped(
        tenant.clone(),
        space_svc.grouping_suggestion(&tenant, engine.as_ref(), &ws.top_space_id),
    )
    .await
    .unwrap();
    assert!(after.is_none());
}

#[tokio::test]
async fn viewer_member_onboarding_rbac_and_grouping_cleanup() {
    let pool = setup_pool().await;
    let tenant = format!("m2-rbac-{}", Uuid::new_v4().simple());
    let repo = SpaceRepository::new(pool.clone());
    let space_svc = SpaceService::new(repo.clone());
    let people_svc = PeopleService::new(repo.clone());
    let onboarding_svc = OnboardingService::new(repo.clone());

    let mut viewer = AuthContext::new(tenant.clone(), "u_viewer".into(), AuthMethod::Jwt);
    viewer.role = Some(Role::Viewer);
    let mut member = AuthContext::new(tenant.clone(), "u_member".into(), AuthMethod::Jwt);
    member.role = Some(Role::Member);

    // 1. Viewer can advance page and finish onboarding with empty staged invitations.
    let patched = scoped(
        tenant.clone(),
        onboarding_svc.patch_setup(
            &tenant,
            &viewer,
            MembershipPolicy::Required,
            SetupPatch {
                page: Some(2),
                ..Default::default()
            },
        ),
    )
    .await
    .unwrap();
    assert_eq!(patched.page, 2);

    let finished = scoped(
        tenant.clone(),
        onboarding_svc.finish_setup(&tenant, &viewer, MembershipPolicy::Required),
    )
    .await
    .unwrap();
    assert!(finished.finished);

    // 2. Member cannot stage invitations via patch_setup or call PeopleService::invite directly.
    let err = scoped(
        tenant.clone(),
        onboarding_svc.patch_setup(
            &tenant,
            &member,
            MembershipPolicy::Required,
            SetupPatch {
                invitations: Some(vec![SetupInvitePatch {
                    email: Some("attacker@evil.test".to_string()),
                    role: Some("owner".to_string()),
                    space_id: None,
                }]),
                ..Default::default()
            },
        ),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        err,
        runtara_server::api::services::onboarding::OnboardingError::PermissionDenied(_)
    ));

    let err = scoped(
        tenant.clone(),
        people_svc.invite(
            &tenant,
            &member,
            MembershipPolicy::Required,
            InviteRequest {
                emails: vec!["attacker@evil.test".to_string()],
                role: "owner".to_string(),
                space_id: None,
            },
        ),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        err,
        runtara_server::api::services::people::PeopleError::PermissionDenied(_)
    ));

    // 3. apply_grouping compensating cleanup removes auto-created dimension when assign fails.
    let ws = scoped(tenant.clone(), space_svc.get_workspace(&tenant, &viewer))
        .await
        .unwrap();
    let workflow_repo = Arc::new(
        runtara_server::api::repositories::workflows::WorkflowRepository::new(pool.clone()),
    );
    let (event_tx, _event_rx) = tokio::sync::mpsc::channel(1);
    let exec_engine = Arc::new(ExecutionEngine::new(
        pool.clone(),
        workflow_repo,
        None::<Arc<RuntimeClient>>,
        None,
        runtara_server::product_events::ProductEventSink::new(event_tx),
    ));
    let engine: Arc<dyn Engine> = Arc::new(runtara_server::engine::LocalEngine::new(
        None,
        exec_engine,
        pool.clone(),
    ));

    let err = scoped(
        tenant.clone(),
        space_svc.apply_grouping(
            &tenant,
            engine.as_ref(),
            &ws.top_space_id,
            ApplyGroupingRequest {
                groups: vec![ApplyGroupingGroupRequest {
                    name: "Invoices".to_string(),
                    table_ids: vec!["nonexistent_tbl".to_string()],
                }],
            },
        ),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        err,
        SpaceError::Validation {
            code: "empty_group",
            ..
        }
    ));

    let dims = scoped(tenant.clone(), repo.list_dimensions(&tenant))
        .await
        .unwrap();
    assert!(
        dims.is_empty(),
        "auto-created dimension must be removed after assign_tables_space failure"
    );

    // Subsequent create_organisation succeeds (does not fail with already_organised).
    let org_res = scoped(
        tenant.clone(),
        onboarding_svc.create_organisation(
            &tenant,
            &owner_auth(&tenant),
            CreateOrganisationRequest {
                structure: Structure::Clean,
                dimensions: vec![],
            },
        ),
    )
    .await
    .unwrap();
    assert!(org_res.dimensions.is_empty());
}

fn local_engine(pool: &PgPool) -> Arc<dyn Engine> {
    let workflow_repo = Arc::new(
        runtara_server::api::repositories::workflows::WorkflowRepository::new(pool.clone()),
    );
    let (event_tx, _event_rx) = tokio::sync::mpsc::channel(1);
    let exec_engine = Arc::new(ExecutionEngine::new(
        pool.clone(),
        workflow_repo,
        None::<Arc<RuntimeClient>>,
        None,
        runtara_server::product_events::ProductEventSink::new(event_tx),
    ));
    Arc::new(runtara_server::engine::LocalEngine::new(
        None,
        exec_engine,
        pool.clone(),
    ))
}

fn update(
    name: Option<&str>,
    parent_id: Option<&str>,
    icon: Option<Option<&str>>,
) -> UpdateSpaceRequest {
    UpdateSpaceRequest {
        name: name.map(str::to_string),
        parent_id: parent_id.map(str::to_string),
        icon: icon.map(|icon| icon.map(str::to_string)),
    }
}

/// `(space_id, tags)` of one row of `table`.
async fn placement(pool: &PgPool, table: &str, id_column: &str, id: &str) -> (String, Vec<String>) {
    let (space_id, tags): (Option<String>, serde_json::Value) = sqlx::query_as(&format!(
        "SELECT space_id, tags FROM {table} WHERE {id_column} = $1"
    ))
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap();
    (
        space_id.unwrap_or_default(),
        serde_json::from_value(tags).unwrap(),
    )
}

#[tokio::test]
async fn spaces_are_renamed_moved_and_removed_with_what_they_hold() {
    let pool = setup_pool().await;
    let tenant = format!("m2-rm-{}", Uuid::new_v4().simple());
    let auth = owner_auth(&tenant);
    let svc = SpaceService::new(SpaceRepository::new(pool.clone()));
    let engine = local_engine(&pool);

    let ws = scoped(tenant.clone(), svc.get_workspace(&tenant, &auth))
        .await
        .unwrap();
    let top = ws.top_space_id.clone();
    let create = |name: &str, parent: &str, dimension: Option<&str>| CreateSpaceRequest {
        name: name.to_string(),
        parent_id: parent.to_string(),
        dimension_id: dimension.map(str::to_string),
        icon: None,
    };
    // Teams: Sales > Sales EU, and Support. Regions: EMEA > Germany.
    let sales = scoped(
        tenant.clone(),
        svc.create_space(&tenant, create("Sales", &top, None)),
    )
    .await
    .unwrap();
    let sales_eu = scoped(
        tenant.clone(),
        svc.create_space(&tenant, create("Sales EU", &sales.id, None)),
    )
    .await
    .unwrap();
    let support = scoped(
        tenant.clone(),
        svc.create_space(&tenant, create("Support", &top, None)),
    )
    .await
    .unwrap();
    let region = scoped(
        tenant.clone(),
        svc.create_dimension(
            &tenant,
            CreateDimensionRequest {
                key: "region".to_string(),
                name: "Region".to_string(),
                noun: "region".to_string(),
                none_label: "No region".to_string(),
            },
        ),
    )
    .await
    .unwrap();
    let emea = scoped(
        tenant.clone(),
        svc.create_space(&tenant, create("EMEA", &top, Some(&region.id))),
    )
    .await
    .unwrap();
    let germany = scoped(
        tenant.clone(),
        svc.create_space(&tenant, create("Germany", &emea.id, None)),
    )
    .await
    .unwrap();

    // What is placed in them.
    let workflows =
        runtara_server::api::repositories::workflows::WorkflowRepository::new(pool.clone());
    let (w1, w2) = (format!("w1-{tenant}"), format!("w2-{tenant}"));
    workflows
        .create_with_placement(
            &tenant,
            &w1,
            None,
            "w1",
            "/",
            Some(&sales_eu.id),
            std::slice::from_ref(&germany.id),
        )
        .await
        .unwrap();
    workflows
        .create_with_placement(
            &tenant,
            &w2,
            None,
            "w2",
            "/",
            Some(&sales.id),
            &[emea.id.clone(), germany.id.clone()],
        )
        .await
        .unwrap();
    let (conn, trigger, table) = (
        format!("c-{tenant}"),
        format!("t-{tenant}"),
        format!("s-{tenant}"),
    );
    sqlx::query(
        "INSERT INTO connection_data_entity \
            (id, tenant_id, title, connection_subtype, integration_id, space_id, tags) \
         VALUES ($1, $2, 'Store', 'default', 'http', $3, $4)",
    )
    .bind(&conn)
    .bind(&tenant)
    .bind(&sales_eu.id)
    .bind(serde_json::json!([germany.id]))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO invocation_trigger (id, tenant_id, trigger_type, space_id, tags) \
         VALUES ($1, $2, 'HTTP', $3, '[]'::jsonb)",
    )
    .bind(&trigger)
    .bind(&tenant)
    .bind(&sales_eu.id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO object_schema_placements (tenant_id, schema_id, space_id, tags) \
         VALUES ($1, $2, $3, $4)",
    )
    .bind(&tenant)
    .bind(&table)
    .bind(&sales_eu.id)
    .bind(serde_json::json!([germany.id]))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO workspace_members (org_id, user_id, email, space_ids) \
         VALUES ($1, 'u_sam', 'sam@acme.test', $2)",
    )
    .bind(&tenant)
    .bind(serde_json::json!([sales_eu.id, support.id]))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO workspace_invitations (id, org_id, email, role, space_id, expires_at) \
         VALUES ($1, $2, 'kim@acme.test', 'member', $3, NOW() + interval '1 day')",
    )
    .bind(format!("inv-{tenant}"))
    .bind(&tenant)
    .bind(&sales_eu.id)
    .execute(&pool)
    .await
    .unwrap();

    // ── Update ──
    let conflict = |result: Result<SpaceUpdated, SpaceError>, expected: &str| match result {
        Err(SpaceError::Conflict { code, .. }) => assert_eq!(code, expected),
        other => panic!("expected {expected}, got {other:?}"),
    };
    conflict(
        scoped(
            tenant.clone(),
            svc.update_space(&tenant, &top, update(Some("Acme"), None, None)),
        )
        .await,
        "top_space",
    );
    conflict(
        scoped(
            tenant.clone(),
            svc.update_space(&tenant, &sales.id, update(None, Some(&sales_eu.id), None)),
        )
        .await,
        "move_into_itself",
    );
    conflict(
        scoped(
            tenant.clone(),
            svc.update_space(&tenant, &germany.id, update(None, Some(&sales.id), None)),
        )
        .await,
        "other_dimension",
    );
    conflict(
        scoped(
            tenant.clone(),
            svc.update_space(&tenant, &support.id, update(Some("sales"), None, None)),
        )
        .await,
        "duplicate_name",
    );

    let SpaceUpdated {
        space: renamed,
        paths_changed,
        moved_from,
        ..
    } = scoped(
        tenant.clone(),
        svc.update_space(
            &tenant,
            &sales_eu.id,
            update(Some("Sales Europe"), None, Some(Some("🇪🇺"))),
        ),
    )
    .await
    .unwrap();
    assert!(paths_changed);
    assert_eq!(moved_from, None);
    assert_eq!(renamed.name, "Sales Europe");
    assert_eq!(renamed.slug, "sales-europe");
    assert_eq!(renamed.icon.as_deref(), Some("🇪🇺"));

    // Its own name again is no clash; an absent icon stays.
    let SpaceUpdated {
        space: same,
        paths_changed,
        ..
    } = scoped(
        tenant.clone(),
        svc.update_space(
            &tenant,
            &sales_eu.id,
            update(Some("Sales Europe"), Some(&sales.id), None),
        ),
    )
    .await
    .unwrap();
    assert!(!paths_changed);
    assert_eq!(same.icon.as_deref(), Some("🇪🇺"));

    // A move to the top and back, with what it holds.
    let SpaceUpdated {
        space: moved,
        paths_changed,
        moved_from,
        ..
    } = scoped(
        tenant.clone(),
        svc.update_space(&tenant, &sales_eu.id, update(None, Some(&top), None)),
    )
    .await
    .unwrap();
    assert!(paths_changed);
    assert_eq!(moved.parent_id.as_deref(), Some(top.as_str()));
    // Where it was, for the views it left.
    assert_eq!(
        moved_from,
        Some((sales.id.clone(), vec![sales.id.clone(), top.clone()]))
    );
    // What is below it, whose shown paths changed.
    let below = scoped(
        tenant.clone(),
        svc.items_below(&tenant, engine.as_ref(), &sales_eu.id),
    )
    .await
    .unwrap();
    assert_eq!(
        below
            .workflows
            .iter()
            .map(|w| w.id.as_str())
            .collect::<Vec<_>>(),
        vec![w1.as_str()]
    );
    assert_eq!(below.connections.len(), 1);
    assert_eq!(
        placement(&pool, "workflows", "workflow_id", &w1).await.0,
        sales_eu.id
    );
    let SpaceUpdated { space: back, .. } = scoped(
        tenant.clone(),
        svc.update_space(
            &tenant,
            &sales_eu.id,
            update(None, Some(&sales.id), Some(None)),
        ),
    )
    .await
    .unwrap();
    assert_eq!(back.parent_id.as_deref(), Some(sales.id.as_str()));
    assert_eq!(back.icon, None);

    // Two crossing moves at once: one waits for the other, and is refused.
    let x = scoped(
        tenant.clone(),
        svc.create_space(&tenant, create("X", &support.id, None)),
    )
    .await
    .unwrap();
    let y = scoped(
        tenant.clone(),
        svc.create_space(&tenant, create("Y", &support.id, None)),
    )
    .await
    .unwrap();
    let (x_under_y, y_under_x) = tokio::join!(
        scoped(
            tenant.clone(),
            svc.update_space(&tenant, &x.id, update(None, Some(&y.id), None)),
        ),
        scoped(
            tenant.clone(),
            svc.update_space(&tenant, &y.id, update(None, Some(&x.id), None)),
        ),
    );
    let refusals = [&x_under_y, &y_under_x]
        .iter()
        .filter(|r| {
            matches!(
                r,
                Err(SpaceError::Conflict {
                    code: "move_into_itself",
                    ..
                })
            )
        })
        .count();
    assert_eq!(refusals, 1, "{x_under_y:?} / {y_under_x:?}");
    assert_eq!(
        [&x_under_y, &y_under_x]
            .iter()
            .filter(|r| r.is_ok())
            .count(),
        1
    );

    // ── Delete ──
    // A deleted workflow is not counted, nor reported as moved.
    let gone = format!("w-gone-{tenant}");
    workflows
        .create_with_placement(&tenant, &gone, None, "gone", "/", Some(&sales_eu.id), &[])
        .await
        .unwrap();
    sqlx::query(
        "UPDATE workflows SET deleted_at = NOW() WHERE tenant_id = $1 AND workflow_id = $2",
    )
    .bind(&tenant)
    .bind(&gone)
    .execute(&pool)
    .await
    .unwrap();
    let refused = |result: Result<SpaceRemoved, SpaceError>, expected: &str| match result {
        Err(SpaceError::Conflict { code, .. }) => assert_eq!(code, expected),
        other => panic!("expected {expected}, got {other:?}"),
    };
    refused(
        scoped(
            tenant.clone(),
            svc.delete_space(&tenant, engine.as_ref(), &top, false),
        )
        .await,
        "top_space",
    );
    refused(
        scoped(
            tenant.clone(),
            svc.delete_space(&tenant, engine.as_ref(), &sales.id, false),
        )
        .await,
        "has_children",
    );

    let preview = scoped(
        tenant.clone(),
        svc.delete_space(&tenant, engine.as_ref(), &sales_eu.id, true),
    )
    .await
    .unwrap();
    assert!(preview.items.is_empty(), "a dry run reports no moves");
    assert_eq!(
        preview.removal,
        SpaceRemoval {
            space_id: sales_eu.id.clone(),
            moved_to: sales.id.clone(),
            tag_moved_to: Some(sales.id.clone()),
            dry_run: true,
            workflows: 1,
            triggers: 1,
            connections: 1,
            tables: 1,
            invitations: 1,
            members: 1,
        }
    );
    assert!(
        scoped(tenant.clone(), svc.load_tree(&tenant))
            .await
            .unwrap()
            .get(&sales_eu.id)
            .is_some(),
        "a dry run changes nothing"
    );

    // A team: what is placed in it moves to its parent.
    let removed = scoped(
        tenant.clone(),
        svc.delete_space(&tenant, engine.as_ref(), &sales_eu.id, false),
    )
    .await
    .unwrap();
    assert!(!removed.removal.dry_run);
    // What moved, as it was placed before: one event each.
    assert_eq!(
        removed.items.workflows,
        vec![Placed {
            id: w1.clone(),
            space_id: Some(sales_eu.id.clone()),
            tags: vec![germany.id.clone()],
        }]
    );
    assert_eq!(
        removed.items.connections,
        vec![Placed {
            id: conn.clone(),
            space_id: Some(sales_eu.id.clone()),
            tags: vec![germany.id.clone()],
        }]
    );
    assert_eq!(
        removed.items.tables,
        vec![Placed {
            id: table.clone(),
            space_id: Some(sales_eu.id.clone()),
            tags: vec![germany.id.clone()],
        }]
    );
    assert_eq!(
        removed.parent_ancestors,
        vec![sales.id.clone(), top.clone()]
    );
    assert!(
        removed.before.get(&sales_eu.id).is_some(),
        "the tree as it was"
    );
    // Removed already: no such space.
    assert!(matches!(
        scoped(
            tenant.clone(),
            svc.delete_space(&tenant, engine.as_ref(), &sales_eu.id, false),
        )
        .await,
        Err(SpaceError::NotFound(_))
    ));
    let tree = scoped(tenant.clone(), svc.load_tree(&tenant))
        .await
        .unwrap();
    assert!(tree.get(&sales_eu.id).is_none());
    let germany_only = vec![germany.id.clone()];
    assert_eq!(
        placement(&pool, "workflows", "workflow_id", &w1).await,
        (sales.id.clone(), germany_only.clone())
    );
    assert_eq!(
        placement(&pool, "connection_data_entity", "id", &conn).await,
        (sales.id.clone(), germany_only.clone())
    );
    assert_eq!(
        placement(&pool, "invocation_trigger", "id", &trigger).await,
        (sales.id.clone(), vec![])
    );
    assert_eq!(
        placement(&pool, "object_schema_placements", "schema_id", &table).await,
        (sales.id.clone(), germany_only.clone())
    );
    let (invited_to,): (Option<String>,) =
        sqlx::query_as("SELECT space_id FROM workspace_invitations WHERE org_id = $1")
            .bind(&tenant)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(invited_to.as_deref(), Some(sales.id.as_str()));
    let (teams,): (serde_json::Value,) = sqlx::query_as(
        "SELECT space_ids FROM workspace_members WHERE org_id = $1 AND user_id = 'u_sam'",
    )
    .bind(&tenant)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(teams, serde_json::json!([support.id]));

    // A region below another: its tag becomes its parent, once.
    let removed = scoped(
        tenant.clone(),
        svc.delete_space(&tenant, engine.as_ref(), &germany.id, false),
    )
    .await
    .unwrap();
    let removed = removed.removal;
    assert_eq!(removed.tag_moved_to.as_deref(), Some(emea.id.as_str()));
    assert_eq!(
        (removed.workflows, removed.connections, removed.tables),
        (2, 1, 1)
    );
    let emea_only = vec![emea.id.clone()];
    assert_eq!(
        placement(&pool, "workflows", "workflow_id", &w1).await.1,
        emea_only
    );
    assert_eq!(
        placement(&pool, "workflows", "workflow_id", &w2).await.1,
        emea_only
    );
    assert_eq!(
        placement(&pool, "connection_data_entity", "id", &conn)
            .await
            .1,
        emea_only
    );
    assert_eq!(
        placement(&pool, "object_schema_placements", "schema_id", &table)
            .await
            .1,
        emea_only
    );

    // A region at the top: the top space is no tag, so the tag goes.
    let removed = scoped(
        tenant.clone(),
        svc.delete_space(&tenant, engine.as_ref(), &emea.id, false),
    )
    .await
    .unwrap();
    assert_eq!(removed.removal.tag_moved_to, None);
    assert!(
        placement(&pool, "workflows", "workflow_id", &w2)
            .await
            .1
            .is_empty()
    );

    let tree = scoped(tenant.clone(), svc.load_tree(&tenant))
        .await
        .unwrap();
    assert!(tree.get(&emea.id).is_none());
    assert!(tree.get(&sales.id).is_some());
}

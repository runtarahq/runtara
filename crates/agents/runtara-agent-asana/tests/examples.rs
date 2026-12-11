// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Response round-trip tests, metadata verification, request builder
//! assertions, and Asana error-envelope mapping tests.

use std::collections::HashMap;

use runtara_agent_asana::{
    AddProjectForTaskInput, AddTagForTaskInput, AddTaskForSectionInput, CreateProject201Response,
    CreateProjectInput, CreateSectionForProject201Response, CreateSectionForProjectInput,
    CreateStoryForTask201Response, CreateStoryForTaskInput, CreateSubtaskForTaskInput,
    CreateTagForWorkspace201Response, CreateTagForWorkspaceInput, CreateTask201Response,
    CreateTaskInput, DeleteProject200Response, DeleteProjectInput, DeleteTaskInput,
    GetProjects200Response, GetSectionsForProject200Response, GetStoriesForTask200Response,
    GetTagsForWorkspace200Response, GetTaskInput, GetTasksForProject200Response,
    GetTeamsForWorkspace200Response, GetUser200Response, GetUserInput,
    GetUsersForWorkspace200Response, GetWorkspace200Response, GetWorkspaces200Response,
    RemoveProjectForTaskInput, RemoveTagForTaskInput, SearchTasksForWorkspace200Response,
    SearchTasksForWorkspaceInput, UpdateProjectInput, UpdateTaskInput, kit,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

fn lost_paths(original: &Value, round_tripped: &Value, at: &str, lost: &mut Vec<String>) {
    match (original, round_tripped) {
        (Value::Object(a), Value::Object(b)) => {
            for (key, value) in a {
                let path = format!("{at}.{key}");
                match b.get(key) {
                    Some(other) => lost_paths(value, other, &path, lost),
                    None if !value.is_null() => lost.push(path),
                    None => {}
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            if a.len() != b.len() {
                lost.push(format!("{at}: {} items became {}", a.len(), b.len()));
            }
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                lost_paths(x, y, &format!("{at}[{i}]"), lost);
            }
        }
        _ => {}
    }
}

fn changed_values(original: &Value, round_tripped: &Value, at: &str, changed: &mut Vec<String>) {
    match (original, round_tripped) {
        (Value::Object(a), Value::Object(b)) => {
            for (key, value) in a {
                if let Some(other) = b.get(key) {
                    changed_values(value, other, &format!("{at}.{key}"), changed);
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                changed_values(x, y, &format!("{at}[{i}]"), changed);
            }
        }
        (a, b) if a != b => changed.push(format!("{at}: {a} became {b}")),
        _ => {}
    }
}

fn check_round_trip<T: DeserializeOwned + Serialize>(name: &str, original: Value) {
    let typed: T = serde_json::from_value(original.clone())
        .unwrap_or_else(|e| panic!("{name}: does not decode: {e}"));
    let round_tripped = serde_json::to_value(&typed).unwrap();
    let mut problems = Vec::new();
    lost_paths(&original, &round_tripped, name, &mut problems);
    changed_values(&original, &round_tripped, name, &mut problems);
    assert!(problems.is_empty(), "{name}:\n{}", problems.join("\n"));
}

#[test]
fn representative_asana_responses_round_trip_without_losing_fields() {
    check_round_trip::<GetWorkspaces200Response>(
        "getWorkspaces",
        json!({
            "data": [
                { "gid": "12345", "resource_type": "workspace", "name": "My Workspace" }
            ],
            "next_page": {
                "offset": "eyJ0eXAiOJiKV1iQLCJhbGciOiJIUzI1NiJ9",
                "path": "/workspaces?limit=50&offset=eyJ0eXAiOJiKV1iQLCJhbGciOiJIUzI1NiJ9",
                "uri": "https://app.asana.com/api/1.0/workspaces?limit=50&offset=eyJ0eXAiOJiKV1iQLCJhbGciOiJIUzI1NiJ9"
            }
        }),
    );

    check_round_trip::<GetWorkspace200Response>(
        "getWorkspace",
        json!({
            "data": {
                "gid": "12345",
                "resource_type": "workspace",
                "name": "My Workspace",
                "email_domains": ["example.com"],
                "is_organization": true
            }
        }),
    );

    check_round_trip::<GetUser200Response>(
        "getUser",
        json!({
            "data": {
                "gid": "67890",
                "resource_type": "user",
                "name": "Ada Lovelace",
                "email": "ada@example.com",
                "workspaces": [
                    { "gid": "12345", "resource_type": "workspace", "name": "My Workspace" }
                ]
            }
        }),
    );

    check_round_trip::<GetUsersForWorkspace200Response>(
        "getUsersForWorkspace",
        json!({
            "data": [
                { "gid": "67890", "resource_type": "user", "name": "Ada Lovelace" }
            ]
        }),
    );

    check_round_trip::<GetTeamsForWorkspace200Response>(
        "getTeamsForWorkspace",
        json!({
            "data": [
                { "gid": "22222", "resource_type": "team", "name": "Engineering" }
            ],
            "next_page": null
        }),
    );

    check_round_trip::<GetProjects200Response>(
        "getProjects",
        json!({
            "data": [
                { "gid": "33333", "resource_type": "project", "name": "Launch Plan" }
            ],
            "next_page": null
        }),
    );

    check_round_trip::<CreateProject201Response>(
        "createProject",
        json!({
            "data": {
                "gid": "33333",
                "resource_type": "project",
                "name": "Launch Plan",
                "archived": false,
                "color": "light-green",
                "notes": "Quarterly launch milestones.",
                "permalink_url": "https://app.asana.com/0/33333/33333",
                "workspace": { "gid": "12345", "resource_type": "workspace", "name": "My Workspace" }
            }
        }),
    );

    check_round_trip::<GetSectionsForProject200Response>(
        "getSectionsForProject",
        json!({
            "data": [
                { "gid": "44444", "resource_type": "section", "name": "In Progress" }
            ],
            "next_page": null
        }),
    );

    check_round_trip::<CreateSectionForProject201Response>(
        "createSectionForProject",
        json!({
            "data": {
                "gid": "44444",
                "resource_type": "section",
                "name": "In Progress",
                "created_at": "2026-01-15T10:30:00.000Z",
                "project": { "gid": "33333", "resource_type": "project", "name": "Launch Plan" }
            }
        }),
    );

    check_round_trip::<GetTasksForProject200Response>(
        "getTasksForProject",
        json!({
            "data": [
                {
                    "gid": "55555",
                    "resource_type": "task",
                    "resource_subtype": "default_task",
                    "name": "Ship integration",
                    "undocumented_extra_field": "kept_via_flatten"
                }
            ],
            "next_page": null
        }),
    );

    check_round_trip::<CreateTask201Response>(
        "createTask",
        json!({
            "data": {
                "gid": "55555",
                "resource_type": "task",
                "resource_subtype": "default_task",
                "name": "Ship integration",
                "notes": "Verify live API.",
                "completed": false,
                "due_on": "2026-02-01",
                "permalink_url": "https://app.asana.com/0/33333/55555",
                "projects": [
                    { "gid": "33333", "resource_type": "project", "name": "Launch Plan" }
                ],
                "workspace": { "gid": "12345", "resource_type": "workspace", "name": "My Workspace" }
            }
        }),
    );

    check_round_trip::<SearchTasksForWorkspace200Response>(
        "searchTasksForWorkspace",
        json!({
            "data": [
                { "gid": "55555", "resource_type": "task", "name": "Ship integration" }
            ]
        }),
    );

    check_round_trip::<GetStoriesForTask200Response>(
        "getStoriesForTask",
        json!({
            "data": [
                {
                    "gid": "77777",
                    "resource_type": "story",
                    "resource_subtype": "comment_added",
                    "text": "Looks good to ship.",
                    "created_at": "2026-01-16T09:00:00.000Z"
                }
            ],
            "next_page": null
        }),
    );

    check_round_trip::<CreateStoryForTask201Response>(
        "createStoryForTask",
        json!({
            "data": {
                "gid": "77777",
                "resource_type": "story",
                "resource_subtype": "comment_added",
                "text": "Looks good to ship.",
                "is_pinned": false
            }
        }),
    );

    check_round_trip::<GetTagsForWorkspace200Response>(
        "getTagsForWorkspace",
        json!({
            "data": [
                { "gid": "88888", "resource_type": "tag", "name": "priority" }
            ],
            "next_page": null
        }),
    );

    check_round_trip::<CreateTagForWorkspace201Response>(
        "createTagForWorkspace",
        json!({
            "data": {
                "gid": "88888",
                "resource_type": "tag",
                "name": "priority",
                "color": "dark-orange",
                "workspace": { "gid": "12345", "resource_type": "workspace", "name": "My Workspace" }
            }
        }),
    );

    check_round_trip::<DeleteProject200Response>("deleteTask", json!({ "data": {} }));
}

#[test]
fn metadata_lists_both_auth_types_all_30_capabilities_and_side_effect_flags() {
    let info = runtara_agent_asana::agent_info();
    assert_eq!(info.id, "asana");
    assert_eq!(info.integration_ids, ["asana_access_token", "asana_oauth"]);

    let mut ids: Vec<&str> = info.capabilities.iter().map(|c| c.id.as_str()).collect();
    ids.sort_unstable();
    let mut expected = vec![
        "add-project-for-task",
        "add-tag-for-task",
        "add-task-for-section",
        "create-project",
        "create-section-for-project",
        "create-story-for-task",
        "create-subtask-for-task",
        "create-tag-for-workspace",
        "create-task",
        "delete-project",
        "delete-task",
        "get-project",
        "get-projects",
        "get-sections-for-project",
        "get-stories-for-task",
        "get-subtasks-for-task",
        "get-tags-for-workspace",
        "get-task",
        "get-tasks",
        "get-tasks-for-project",
        "get-teams-for-workspace",
        "get-user",
        "get-users-for-workspace",
        "get-workspace",
        "get-workspaces",
        "remove-project-for-task",
        "remove-tag-for-task",
        "search-tasks-for-workspace",
        "update-project",
        "update-task",
    ];
    expected.sort_unstable();
    assert_eq!(ids, expected);

    for capability in &info.capabilities {
        let is_write = ["create-", "update-", "delete-", "add-", "remove-"]
            .iter()
            .any(|prefix| capability.id.starts_with(prefix));
        assert_eq!(capability.has_side_effects, is_write, "{}", capability.id);
        assert!(capability.rate_limited, "{}", capability.id);
        assert!(
            !capability.inputs.iter().any(|f| f.name == "opt_pretty"),
            "{} should omit opt_pretty",
            capability.id
        );
    }
}

fn input<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).unwrap()
}

#[test]
fn task_and_project_requests_wrap_flattened_fields_in_data_envelope_and_preserve_nulls() {
    let create_task = input::<CreateTaskInput>(json!({
        "name": "Prepare release checklist",
        "notes": "Verify all checks pass.",
        "workspace": "12345",
        "projects": ["33333"],
        "due_on": "2026-03-01",
        "opt_fields": ["gid", "name", "permalink_url"],
    }))
    .request()
    .unwrap();
    assert_eq!(create_task.method(), "POST");
    assert_eq!(create_task.path(), "/api/1.0/tasks");
    assert_eq!(
        create_task.query_pairs(),
        &[(
            "opt_fields".to_string(),
            "gid,name,permalink_url".to_string()
        )]
    );
    assert_eq!(
        create_task.body_json().unwrap(),
        json!({
            "data": {
                "name": "Prepare release checklist",
                "notes": "Verify all checks pass.",
                "workspace": "12345",
                "projects": ["33333"],
                "due_on": "2026-03-01",
            }
        })
    );

    // Explicit `null` clears nullable fields (`assignee`, `due_on`), while omitted fields stay absent.
    let update_task = input::<UpdateTaskInput>(json!({
        "task_gid": "55555",
        "completed": true,
        "assignee": null,
        "due_on": null,
    }))
    .request()
    .unwrap();
    assert_eq!(update_task.method(), "PUT");
    assert_eq!(update_task.path(), "/api/1.0/tasks/55555");
    assert_eq!(
        update_task.body_json().unwrap(),
        json!({
            "data": {
                "completed": true,
                "assignee": null,
                "due_on": null,
            }
        })
    );

    let subtask = input::<CreateSubtaskForTaskInput>(json!({
        "task_gid": "55555",
        "name": "Run live smoke test",
    }))
    .request()
    .unwrap();
    assert_eq!(subtask.method(), "POST");
    assert_eq!(subtask.path(), "/api/1.0/tasks/55555/subtasks");
    assert_eq!(
        subtask.body_json().unwrap(),
        json!({ "data": { "name": "Run live smoke test" } })
    );

    let create_project = input::<CreateProjectInput>(json!({
        "name": "Q1 Roadmap",
        "workspace": "12345",
        "color": "light-blue",
    }))
    .request()
    .unwrap();
    assert_eq!(create_project.method(), "POST");
    assert_eq!(create_project.path(), "/api/1.0/projects");
    assert_eq!(
        create_project.body_json().unwrap(),
        json!({
            "data": {
                "name": "Q1 Roadmap",
                "workspace": "12345",
                "color": "light-blue",
            }
        })
    );

    let update_project = input::<UpdateProjectInput>(json!({
        "project_gid": "33333",
        "archived": true,
    }))
    .request()
    .unwrap();
    assert_eq!(update_project.method(), "PUT");
    assert_eq!(update_project.path(), "/api/1.0/projects/33333");
    assert_eq!(
        update_project.body_json().unwrap(),
        json!({ "data": { "archived": true } })
    );
}

#[test]
fn sections_associations_stories_tags_search_and_path_encoding_build_expected_requests() {
    let section = input::<CreateSectionForProjectInput>(json!({
        "project_gid": "33333",
        "name": "Done",
    }))
    .request()
    .unwrap();
    assert_eq!(section.method(), "POST");
    assert_eq!(section.path(), "/api/1.0/projects/33333/sections");
    assert_eq!(
        section.body_json().unwrap(),
        json!({ "data": { "name": "Done" } })
    );

    let add_to_section = input::<AddTaskForSectionInput>(json!({
        "section_gid": "44444",
        "task": "55555",
    }))
    .request()
    .unwrap();
    assert_eq!(add_to_section.method(), "POST");
    assert_eq!(add_to_section.path(), "/api/1.0/sections/44444/addTask");
    assert_eq!(
        add_to_section.body_json().unwrap(),
        json!({ "data": { "task": "55555" } })
    );

    let add_project = input::<AddProjectForTaskInput>(json!({
        "task_gid": "55555",
        "project": "33333",
        "section": "44444",
    }))
    .request()
    .unwrap();
    assert_eq!(add_project.path(), "/api/1.0/tasks/55555/addProject");
    assert_eq!(
        add_project.body_json().unwrap(),
        json!({ "data": { "project": "33333", "section": "44444" } })
    );

    let remove_project = input::<RemoveProjectForTaskInput>(json!({
        "task_gid": "55555",
        "project": "33333",
    }))
    .request()
    .unwrap();
    assert_eq!(remove_project.path(), "/api/1.0/tasks/55555/removeProject");
    assert_eq!(
        remove_project.body_json().unwrap(),
        json!({ "data": { "project": "33333" } })
    );

    let add_tag = input::<AddTagForTaskInput>(json!({
        "task_gid": "55555",
        "tag": "88888",
    }))
    .request()
    .unwrap();
    assert_eq!(add_tag.path(), "/api/1.0/tasks/55555/addTag");
    assert_eq!(
        add_tag.body_json().unwrap(),
        json!({ "data": { "tag": "88888" } })
    );

    let remove_tag = input::<RemoveTagForTaskInput>(json!({
        "task_gid": "55555",
        "tag": "88888",
    }))
    .request()
    .unwrap();
    assert_eq!(remove_tag.path(), "/api/1.0/tasks/55555/removeTag");
    assert_eq!(
        remove_tag.body_json().unwrap(),
        json!({ "data": { "tag": "88888" } })
    );

    let story = input::<CreateStoryForTaskInput>(json!({
        "task_gid": "55555",
        "text": "Smoke test comment",
        "is_pinned": true,
    }))
    .request()
    .unwrap();
    assert_eq!(story.method(), "POST");
    assert_eq!(story.path(), "/api/1.0/tasks/55555/stories");
    assert_eq!(
        story.body_json().unwrap(),
        json!({ "data": { "text": "Smoke test comment", "is_pinned": true } })
    );

    let tag = input::<CreateTagForWorkspaceInput>(json!({
        "workspace_gid": "12345",
        "name": "urgent",
        "color": "dark-red",
    }))
    .request()
    .unwrap();
    assert_eq!(tag.method(), "POST");
    assert_eq!(tag.path(), "/api/1.0/workspaces/12345/tags");
    assert_eq!(
        tag.body_json().unwrap(),
        json!({ "data": { "name": "urgent", "color": "dark-red" } })
    );

    // Dotted query params on workspace task search + comma-separated opt_fields.
    let search = input::<SearchTasksForWorkspaceInput>(json!({
        "workspace_gid": "12345",
        "text": "release",
        "assignee.any": "me",
        "completed": false,
        "sort_by": "modified_at",
        "opt_fields": ["name", "completed"],
    }))
    .request()
    .unwrap();
    assert_eq!(search.method(), "GET");
    assert_eq!(search.path(), "/api/1.0/workspaces/12345/tasks/search");
    assert!(
        search
            .query_pairs()
            .contains(&("text".to_string(), "release".to_string()))
    );
    assert!(
        search
            .query_pairs()
            .contains(&("assignee.any".to_string(), "me".to_string()))
    );
    assert!(
        search
            .query_pairs()
            .contains(&("completed".to_string(), "false".to_string()))
    );
    assert!(
        search
            .query_pairs()
            .contains(&("sort_by".to_string(), "modified_at".to_string()))
    );
    assert!(
        search
            .query_pairs()
            .contains(&("opt_fields".to_string(), "name,completed".to_string()))
    );

    // Path encoding prevents traversal and encodes reserved characters; `"me"` passes through cleanly.
    let me = input::<GetUserInput>(json!({ "user_gid": "me" }))
        .request()
        .unwrap();
    assert_eq!(me.path(), "/api/1.0/users/me");

    let encoded_task = input::<GetTaskInput>(json!({ "task_gid": "../admin/1" }))
        .request()
        .unwrap();
    assert_eq!(encoded_task.path(), "/api/1.0/tasks/..%2Fadmin%2F1");

    let dotdot = input::<GetTaskInput>(json!({ "task_gid": ".." }))
        .request()
        .unwrap();
    assert_eq!(dotdot.path(), "/api/1.0/tasks/%2E%2E");

    assert_eq!(
        input::<DeleteTaskInput>(json!({ "task_gid": "55555" }))
            .request()
            .unwrap()
            .path(),
        "/api/1.0/tasks/55555"
    );
    assert_eq!(
        input::<DeleteProjectInput>(json!({ "project_gid": "33333" }))
            .request()
            .unwrap()
            .path(),
        "/api/1.0/projects/33333"
    );
}

fn response(status: u16, headers: &[(&str, &str)], body: &str) -> runtara_http::HttpResponse {
    runtara_http::HttpResponse {
        status,
        headers: headers
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect::<HashMap<_, _>>(),
        body: body.as_bytes().to_vec(),
    }
}

#[test]
fn kit_maps_asana_errors_rate_limits_write_safety_and_proxy_errors() {
    // 200 empty data object & 204 empty body decode cleanly into generated delete response.
    let ok_delete = response(
        200,
        &[("content-type", "application/json")],
        r#"{"data":{}}"#,
    );
    let decoded_ok: DeleteProject200Response =
        kit::decode(&ok_delete, "DELETE", "/api/1.0/tasks/55555", "ASANA").unwrap();
    assert!(decoded_ok.data.is_some());

    let empty_delete = response(204, &[], "");
    let decoded_empty: DeleteProject200Response =
        kit::decode(&empty_delete, "DELETE", "/api/1.0/tasks/55555", "ASANA").unwrap();
    assert!(decoded_empty.data.is_none());

    // 400 validation error with Asana `errors` array.
    let bad_request = response(
        400,
        &[("content-type", "application/json")],
        r#"{"errors":[{"message":"projects: Not a recognized ID: 999","help":"For more information see https://developers.asana.com/docs/errors"}]}"#,
    );
    let err = kit::decode_error(&bad_request, "POST", "/api/1.0/tasks", "ASANA");
    assert_eq!(err.code, "ASANA_REQUEST_FAILED");
    assert_eq!(err.category, "permanent");
    assert!(err.message.contains("projects: Not a recognized ID: 999"));
    assert_eq!(err.attributes["status_code"], json!("400"));

    // 401 unauthorized.
    let unauth = response(
        401,
        &[("content-type", "application/json")],
        r#"{"errors":[{"message":"Not Authorized"}]}"#,
    );
    let err = kit::decode_error(&unauth, "GET", "/api/1.0/workspaces", "ASANA");
    assert_eq!(err.code, "ASANA_UNAUTHORIZED");
    assert_eq!(err.category, "permanent");

    // 402 payment required (e.g. searchTasksForWorkspace on a Free workspace).
    let paid_only = response(
        402,
        &[("content-type", "application/json")],
        r#"{"errors":[{"message":"Task search is only available to Asana Premium users."}]}"#,
    );
    let err = kit::decode_error(
        &paid_only,
        "GET",
        "/api/1.0/workspaces/12345/tasks/search",
        "ASANA",
    );
    assert_eq!(err.code, "ASANA_PAYMENT_REQUIRED");
    assert_eq!(err.category, "permanent");
    assert!(err.message.contains("paid Asana plan"));

    // 403 forbidden.
    let forbidden = response(
        403,
        &[("content-type", "application/json")],
        r#"{"errors":[{"message":"You do not have access to this project."}]}"#,
    );
    let err = kit::decode_error(&forbidden, "GET", "/api/1.0/projects/33333", "ASANA");
    assert_eq!(err.code, "ASANA_FORBIDDEN");
    assert_eq!(err.category, "permanent");

    // 404 with empty body omits trailing colon.
    let not_found = response(404, &[], "");
    let err = kit::decode_error(&not_found, "GET", "/api/1.0/tasks/0", "ASANA");
    assert_eq!(err.code, "ASANA_NOT_FOUND");
    assert_eq!(err.message, "ASANA HTTP 404 at /api/1.0/tasks/0");

    // 409 conflict.
    let conflict = response(
        409,
        &[("content-type", "application/json")],
        r#"{"errors":[{"message":"Conflict"}]}"#,
    );
    assert_eq!(
        kit::decode_error(&conflict, "PUT", "/api/1.0/tasks/55555", "ASANA").code,
        "ASANA_CONFLICT"
    );

    // 429 rate limit: header `Retry-After` (with overflow saturation), `retry-after-ms`, and JSON `retry_after`.
    let rate_limited_header = response(
        429,
        &[("Retry-After", "45")],
        r#"{"errors":[{"message":"Rate Limit Enforced"}]}"#,
    );
    let err = kit::decode_error(&rate_limited_header, "GET", "/api/1.0/tasks", "ASANA");
    assert_eq!(err.code, "ASANA_RATE_LIMITED");
    assert_eq!(err.category, "transient");
    assert_eq!(err.retry_after_ms, Some(45_000));

    let rate_limited_ms = response(429, &[("retry-after-ms", "1500")], "");
    assert_eq!(
        kit::decode_error(&rate_limited_ms, "GET", "/api/1.0/tasks", "ASANA").retry_after_ms,
        Some(1_500)
    );

    let rate_limited_body = response(
        429,
        &[("content-type", "application/json")],
        r#"{"errors":[{"message":"Rate Limit Enforced"}],"retry_after":12}"#,
    );
    assert_eq!(
        kit::decode_error(&rate_limited_body, "GET", "/api/1.0/tasks", "ASANA").retry_after_ms,
        Some(12_000)
    );

    let overflow_retry = response(429, &[("Retry-After", "18446744073709551615")], "");
    assert_eq!(
        kit::decode_error(&overflow_retry, "GET", "/api/1.0/tasks", "ASANA").retry_after_ms,
        Some(u64::MAX)
    );

    // 500 with Asana `phrase`: GET is transient UPSTREAM_ERROR with `asana_phrase`, POST is permanent OUTCOME_UNKNOWN.
    let server_err = response(
        500,
        &[("content-type", "application/json")],
        r#"{"errors":[{"message":"Server Error","phrase":"6 sad squid snuggle softly"}]}"#,
    );
    let read_5xx = kit::decode_error(&server_err, "GET", "/api/1.0/tasks/55555", "ASANA");
    assert_eq!(read_5xx.code, "ASANA_UPSTREAM_ERROR");
    assert_eq!(read_5xx.category, "transient");
    assert_eq!(
        read_5xx.attributes["asana_phrase"],
        json!("6 sad squid snuggle softly")
    );

    for write_method in ["POST", "PUT", "DELETE"] {
        let write_5xx =
            kit::decode_error(&server_err, write_method, "/api/1.0/tasks/55555", "ASANA");
        assert_eq!(write_5xx.code, "ASANA_OUTCOME_UNKNOWN", "{write_method}");
        assert_eq!(write_5xx.category, "permanent", "{write_method}");
        assert_eq!(
            write_5xx.attributes["asana_phrase"],
            json!("6 sad squid snuggle softly")
        );
    }

    // Unreadable 2xx JSON body: GET is INVALID_RESPONSE, writes are OUTCOME_UNKNOWN.
    let broken_200 = response(200, &[("content-type", "application/json")], "{not-json");
    assert_eq!(
        kit::decode::<CreateTask201Response>(&broken_200, "GET", "/api/1.0/tasks/55555", "ASANA")
            .unwrap_err()
            .code,
        "ASANA_INVALID_RESPONSE"
    );
    for write_method in ["POST", "PUT", "DELETE"] {
        assert_eq!(
            kit::decode::<CreateTask201Response>(
                &broken_200,
                write_method,
                "/api/1.0/tasks/55555",
                "ASANA"
            )
            .unwrap_err()
            .code,
            "ASANA_OUTCOME_UNKNOWN",
            "{write_method}"
        );
    }

    // Network errors: GET retries, writes are OUTCOME_UNKNOWN, HTTP_TOO_LARGE on GET is permanent.
    assert_eq!(
        kit::network_error("GET", "/api/1.0/tasks", "ASANA", "timeout").category,
        "transient"
    );
    assert_eq!(
        kit::network_error("GET", "/api/1.0/tasks", "ASANA", "HTTP_TOO_LARGE").code,
        "ASANA_RESPONSE_TOO_LARGE"
    );
    for write_method in ["POST", "PUT", "DELETE"] {
        assert_eq!(
            kit::network_error(write_method, "/api/1.0/tasks/55555", "ASANA", "timeout").code,
            "ASANA_OUTCOME_UNKNOWN",
            "{write_method}"
        );
        assert_eq!(
            kit::network_error(
                write_method,
                "/api/1.0/tasks/55555",
                "ASANA",
                "HTTP_TOO_LARGE"
            )
            .code,
            "ASANA_OUTCOME_UNKNOWN",
            "{write_method}"
        );
    }

    // Host proxy errors are separated from upstream Asana errors.
    let proxy_missing = response(
        404,
        &[("content-type", "application/json")],
        r#"{"error":"connection missing","code":"CONNECTION_NOT_FOUND"}"#,
    );
    assert_eq!(
        kit::decode_error(&proxy_missing, "GET", "/api/1.0/workspaces", "ASANA").code,
        "ASANA_MISSING_CONNECTION"
    );

    let proxy_perm_auth = response(
        401,
        &[("content-type", "application/json")],
        r#"{"error":"refresh rejected","code":"CREDENTIAL_RESOLUTION_FAILED","permanent":true}"#,
    );
    let err = kit::decode_error(&proxy_perm_auth, "POST", "/api/1.0/tasks", "ASANA");
    assert_eq!(err.code, "ASANA_UNAUTHORIZED");
    assert_eq!(err.category, "permanent");

    let proxy_transient_auth = response(
        503,
        &[("content-type", "application/json")],
        r#"{"error":"seal unavailable","code":"CREDENTIAL_RESOLUTION_FAILED","permanent":false}"#,
    );
    let err = kit::decode_error(&proxy_transient_auth, "POST", "/api/1.0/tasks", "ASANA");
    assert_eq!(err.code, "ASANA_AUTH_UNAVAILABLE");
    assert_eq!(err.category, "transient");

    let proxy_too_large = response(
        502,
        &[("content-type", "application/json")],
        r#"{"error":"body exceeded cap","code":"RESPONSE_TOO_LARGE"}"#,
    );
    assert_eq!(
        kit::decode_error(&proxy_too_large, "GET", "/api/1.0/tasks", "ASANA").code,
        "ASANA_RESPONSE_TOO_LARGE"
    );
    assert_eq!(
        kit::decode_error(&proxy_too_large, "POST", "/api/1.0/tasks", "ASANA").code,
        "ASANA_OUTCOME_UNKNOWN"
    );
}

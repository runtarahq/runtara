// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Request builder, retry-safety, Workday error parsing, custom WQL query,
//! metadata, and response decoding tests for the Workday agent.
#![allow(clippy::result_large_err)]

use runtara_agent_kit::testing::response;
use runtara_agent_workday::{
    AbsenceBalanceView, ApproveBusinessProcessStepInput, CancelRequisitionInput,
    DenyBusinessProcessStepInput, EligibleAbsenceTypeView, ExecuteWqlQueryInput, GetWorkerInput,
    ListAbsenceBalancesInput, ListBusinessProcessEventsInput, ListCustomerInvoicesInput,
    ListExpenseReportsInput, ListPurchaseOrdersInput, ListSupervisoryOrganizationMembersInput,
    ListSupplierInvoiceRequestsInput, ListWorkers200Response, ListWorkersInput,
    ListWqlDataSourcesInput, TimeOffDetailsView, WorkerData, WqlQueryResult, agent_info, kit,
};
use serde_json::{Value, json};

#[test]
fn is_read_distinguishes_gets_and_wql_post_data_from_writes() {
    assert!(kit::is_read("GET", "/staffing/v7/workers"));
    assert!(kit::is_read("get", "/procurement/v5/requisitions"));
    assert!(kit::is_read("POST", "/wql/v1/data"));
    assert!(kit::is_read("post", "/wql/v1/data"));

    for (method, path) in [
        ("POST", "/wql/v1/data/extra"),
        ("POST", "/expense/v1/reports"),
        ("POST", "/procurement/v5/requisitions"),
        ("POST", "/procurement/v5/requisitions/req-1/cancel"),
        ("POST", "/businessProcess/v1/eventSteps/step-1/approve"),
        ("POST", "/businessProcess/v1/eventSteps/step-1/deny"),
        ("PATCH", "/procurement/v5/requisitions/req-1"),
        ("DELETE", "/expense/v1/entries/entry-1"),
    ] {
        assert!(!kit::is_read(method, path), "{method} {path}");
    }
}

#[test]
fn network_error_retries_reads_only_and_marks_writes_outcome_unknown() {
    use runtara_agent_kit::Protocol;

    let read_err = runtara_agent_kit::network_error::<kit::Workday>(
        "GET",
        "/staffing/v7/workers",
        "WORKDAY",
        "timed out",
        kit::Workday::can_resend("GET", "/staffing/v7/workers", &[], None),
    );
    assert_eq!(
        (read_err.code.as_str(), read_err.category),
        ("WORKDAY_NETWORK_ERROR", "transient")
    );

    let wql_err = runtara_agent_kit::network_error::<kit::Workday>(
        "POST",
        "/wql/v1/data",
        "WORKDAY",
        "connection reset",
        kit::Workday::can_resend("POST", "/wql/v1/data", &[], None),
    );
    assert_eq!(
        (wql_err.code.as_str(), wql_err.category),
        ("WORKDAY_NETWORK_ERROR", "transient")
    );

    let write_err = runtara_agent_kit::network_error::<kit::Workday>(
        "POST",
        "/businessProcess/v1/eventSteps/step-1/approve",
        "WORKDAY",
        "timed out",
        kit::Workday::can_resend(
            "POST",
            "/businessProcess/v1/eventSteps/step-1/approve",
            &[],
            None,
        ),
    );
    assert_eq!(
        (write_err.code.as_str(), write_err.category),
        ("WORKDAY_OUTCOME_UNKNOWN", "permanent")
    );
}

#[test]
fn parse_workday_errors_handles_nested_errors_and_single_error_envelopes() {
    let nested = json!({
        "error": "invalid request",
        "errors": [
            {
                "error": "The requested resource was not found.",
                "code": "S21",
                "field": "ID",
                "severity": "Critical"
            }
        ]
    })
    .to_string();
    let parsed = kit::parse_workday_errors(nested.as_bytes()).expect("parsed");
    assert_eq!(parsed.first_code.as_deref(), Some("S21"));
    assert_eq!(parsed.first_field.as_deref(), Some("ID"));
    assert!(
        parsed
            .summary
            .contains("[S21] ID: The requested resource was not found.")
    );

    let single = json!({
        "error": "Post Update Transaction Timeout",
        "code": "S38"
    })
    .to_string();
    let parsed = kit::parse_workday_errors(single.as_bytes()).expect("parsed");
    assert_eq!(parsed.first_code.as_deref(), Some("S38"));
    assert_eq!(parsed.summary, "[S38] Post Update Transaction Timeout");

    let oauth = json!({
        "error": "invalid_token",
        "error_description": "The access token expired"
    })
    .to_string();
    let parsed = kit::parse_workday_errors(oauth.as_bytes()).expect("parsed");
    assert_eq!(parsed.first_code.as_deref(), Some("invalid_token"));
    assert_eq!(parsed.summary, "invalid_token: The access token expired");

    // Non-OAuth error+message envelopes must not promote the human-readable error sentence to vendor_code.
    let non_oauth = json!({
        "error": "Request failed",
        "message": "Invalid filter combination"
    })
    .to_string();
    let parsed = kit::parse_workday_errors(non_oauth.as_bytes()).expect("parsed");
    assert_eq!(parsed.first_code, None);
    assert_eq!(parsed.summary, "Request failed: Invalid filter combination");

    assert!(kit::parse_workday_errors(b"not json").is_none());
}

#[test]
fn decode_error_maps_workday_statuses_s38_and_proxy_errors() {
    // 401 Unauthorized (S19)
    let resp = response(
        401,
        &json!({"error": "Invalid credentials", "errors": [{"error": "Token expired", "code": "S19"}]})
            .to_string(),
        &[],
    );
    let err = kit::decode_error(&resp, "GET", "/staffing/v7/workers", "WORKDAY");
    assert_eq!(
        (err.code.as_str(), err.category),
        ("WORKDAY_UNAUTHORIZED", "permanent")
    );
    assert_eq!(
        err.attributes.get("vendor_code").and_then(Value::as_str),
        Some("S19")
    );

    // 403 Forbidden (S22)
    let resp = response(
        403,
        &json!({"error": "Insufficient scope", "code": "S22"}).to_string(),
        &[],
    );
    let err = kit::decode_error(&resp, "GET", "/wql/v1/dataSources", "WORKDAY");
    assert_eq!(
        (err.code.as_str(), err.category),
        ("WORKDAY_FORBIDDEN", "permanent")
    );

    // 404 Not Found (S21)
    let resp = response(
        404,
        &json!({"error": "Not found", "code": "S21"}).to_string(),
        &[],
    );
    let err = kit::decode_error(&resp, "GET", "/staffing/v7/workers/bad-id", "WORKDAY");
    assert_eq!(
        (err.code.as_str(), err.category),
        ("WORKDAY_NOT_FOUND", "permanent")
    );

    // 429 Rate Limited with Retry-After
    let resp = response(
        429,
        &json!({"error": "Too many requests"}).to_string(),
        &[("retry-after", "12")],
    );
    let err = kit::decode_error(&resp, "GET", "/staffing/v7/workers", "WORKDAY");
    assert_eq!(
        (err.code.as_str(), err.category),
        ("WORKDAY_RATE_LIMITED", "transient")
    );
    assert_eq!(err.retry_after_ms, Some(12_000));

    // 504 with S38 (Post Update Transaction Timeout) is ALWAYS permanent OUTCOME_UNKNOWN.
    let resp = response(
        504,
        &json!({"error": "Post Update Transaction Timeout", "errors": [{"error": "Transaction committed before timeout", "code": "S38"}]})
            .to_string(),
        &[],
    );
    let err = kit::decode_error(&resp, "POST", "/expense/v1/reports", "WORKDAY");
    assert_eq!(
        (err.code.as_str(), err.category),
        ("WORKDAY_OUTCOME_UNKNOWN", "permanent")
    );
    assert_eq!(
        err.attributes.get("vendor_code").and_then(Value::as_str),
        Some("S38")
    );

    // 504 with S38 appearing as a later entry in `errors[]` is ALSO permanent OUTCOME_UNKNOWN.
    let resp = response(
        504,
        &json!({
            "error": "Request timed out",
            "errors": [
                {"error": "Warning detail", "code": "S10"},
                {"error": "Transaction committed before timeout", "code": "S38"}
            ]
        })
        .to_string(),
        &[],
    );
    let err = kit::decode_error(&resp, "GET", "/staffing/v7/workers", "WORKDAY");
    assert_eq!(
        (err.code.as_str(), err.category),
        ("WORKDAY_OUTCOME_UNKNOWN", "permanent")
    );

    // Regular 503 on read (including POST /wql/v1/data) is transient UPSTREAM_ERROR
    let resp = response(503, r#"{"error":"Service unavailable"}"#, &[]);
    let err = kit::decode_error(&resp, "POST", "/wql/v1/data", "WORKDAY");
    assert_eq!(
        (err.code.as_str(), err.category),
        ("WORKDAY_UPSTREAM_ERROR", "transient")
    );

    // Regular 500 on write is permanent OUTCOME_UNKNOWN
    let resp = response(500, r#"{"error":"Internal error"}"#, &[]);
    let err = kit::decode_error(&resp, "POST", "/procurement/v5/requisitions", "WORKDAY");
    assert_eq!(
        (err.code.as_str(), err.category),
        ("WORKDAY_OUTCOME_UNKNOWN", "permanent")
    );

    // Proxy errors
    let resp = response(
        401,
        &json!({"error": "refresh failed", "code": "CREDENTIAL_RESOLUTION_FAILED", "permanent": true})
            .to_string(),
        &[],
    );
    let err = kit::decode_error(&resp, "GET", "/staffing/v7/workers", "WORKDAY");
    assert_eq!(
        (err.code.as_str(), err.category),
        ("WORKDAY_UNAUTHORIZED", "permanent")
    );

    let resp = response(
        502,
        &json!({"error": "seal unreachable", "code": "CREDENTIAL_RESOLUTION_FAILED", "permanent": false})
            .to_string(),
        &[],
    );
    let err = kit::decode_error(&resp, "POST", "/expense/v1/reports", "WORKDAY");
    assert_eq!(
        (err.code.as_str(), err.category),
        ("WORKDAY_AUTH_UNAVAILABLE", "transient")
    );

    let resp = response(
        404,
        &json!({"error": "missing", "code": "CONNECTION_NOT_FOUND"}).to_string(),
        &[],
    );
    let err = kit::decode_error(&resp, "GET", "/staffing/v7/workers", "WORKDAY");
    assert_eq!(
        (err.code.as_str(), err.category),
        ("WORKDAY_MISSING_CONNECTION", "permanent")
    );

    // Proxy RESPONSE_TOO_LARGE: permanent RESPONSE_TOO_LARGE on reads, OUTCOME_UNKNOWN on writes.
    let resp = response(
        413,
        &json!({"error": "body exceeded cap", "code": "RESPONSE_TOO_LARGE"}).to_string(),
        &[],
    );
    let err = kit::decode_error(&resp, "GET", "/staffing/v7/workers", "WORKDAY");
    assert_eq!(
        (err.code.as_str(), err.category),
        ("WORKDAY_RESPONSE_TOO_LARGE", "permanent")
    );
    let err = kit::decode_error(&resp, "POST", "/wql/v1/data", "WORKDAY");
    assert_eq!(
        (err.code.as_str(), err.category),
        ("WORKDAY_RESPONSE_TOO_LARGE", "permanent")
    );
    let err = kit::decode_error(&resp, "POST", "/procurement/v5/requisitions", "WORKDAY");
    assert_eq!(
        (err.code.as_str(), err.category),
        ("WORKDAY_OUTCOME_UNKNOWN", "permanent")
    );
}

#[test]
fn execute_wql_query_builds_post_data_request_and_validates_inputs() {
    let input = ExecuteWqlQueryInput {
        _connection: None,
        query: "  SELECT worker FROM allActiveEmployees  ".to_string(),
        limit: Some(50),
        offset: Some(10),
        effective_as_of_day: Some("2026-06-01".to_string()),
        effective_as_of_moment: None,
    };
    let req = input.request().expect("valid WQL request");
    assert_eq!(req.method(), "POST");
    assert_eq!(req.path(), "/wql/v1/data");
    assert!(req.resendable());
    assert_eq!(
        req.body_json(),
        Some(json!({"query": "SELECT worker FROM allActiveEmployees"}))
    );
    assert_eq!(
        req.query_pairs(),
        &[
            ("limit".to_string(), "50".to_string()),
            ("offset".to_string(), "10".to_string()),
            ("effectiveAsOfDay".to_string(), "2026-06-01".to_string()),
        ]
    );

    // Empty query, non-positive limit, and negative offset are rejected before sending.
    for bad in [
        ExecuteWqlQueryInput {
            _connection: None,
            query: "   ".to_string(),
            limit: None,
            offset: None,
            effective_as_of_day: None,
            effective_as_of_moment: None,
        },
        ExecuteWqlQueryInput {
            _connection: None,
            query: "SELECT worker FROM allActiveEmployees".to_string(),
            limit: Some(0),
            offset: None,
            effective_as_of_day: None,
            effective_as_of_moment: None,
        },
        ExecuteWqlQueryInput {
            _connection: None,
            query: "SELECT worker FROM allActiveEmployees".to_string(),
            limit: None,
            offset: Some(-1),
            effective_as_of_day: None,
            effective_as_of_moment: None,
        },
    ] {
        let err = bad.request().unwrap_err();
        assert_eq!(
            (err.code.as_str(), err.category),
            ("WORKDAY_INVALID_INPUT", "permanent")
        );
    }

    // Decodes a realistic Workday WQL response envelope.
    let resp = response(
        200,
        &json!({
            "total": 2,
            "data": [
                {"worker": {"id": "3aa5550b7fe348b98d7b5741afc65534", "descriptor": "Logan McNeil"}},
                {"worker": {"id": "3aa5550b7fe348b98d7b5741afc65535", "descriptor": "Steve Morgan"}}
            ]
        })
        .to_string(),
        &[("content-type", "application/json")],
    );
    let decoded: WqlQueryResult = kit::decode(&resp, "POST", "/wql/v1/data", "WORKDAY").unwrap();
    assert_eq!(decoded.total, Some(2));
    assert_eq!(decoded.data.len(), 2);

    // Explicit `"data": null` decodes cleanly as an empty list.
    let null_resp = response(
        200,
        &json!({"total": 0, "data": null}).to_string(),
        &[("content-type", "application/json")],
    );
    let decoded_null: WqlQueryResult =
        kit::decode(&null_resp, "POST", "/wql/v1/data", "WORKDAY").unwrap();
    assert_eq!(decoded_null.total, Some(0));
    assert!(decoded_null.data.is_empty());
}

#[test]
fn generated_request_builders_preserve_service_prefixes_and_path_parameters() {
    let list_req = serde_json::from_value::<ListWorkersInput>(json!({
        "search": "Logan",
        "limit": 10
    }))
    .unwrap()
    .request()
    .unwrap();
    assert_eq!(list_req.method(), "GET");
    assert_eq!(list_req.path(), "/staffing/v7/workers");
    assert!(list_req.resendable());

    let get_req = serde_json::from_value::<GetWorkerInput>(json!({
        "id": "Employee_ID=21001"
    }))
    .unwrap()
    .request()
    .unwrap();
    assert_eq!(get_req.method(), "GET");
    assert_eq!(get_req.path(), "/staffing/v7/workers/Employee_ID%3D21001");

    // Path ID wins and is not duplicated into the POST body.
    let approve_req = serde_json::from_value::<ApproveBusinessProcessStepInput>(json!({
        "id": "step-123",
        "comment": "Approved via workflow"
    }))
    .unwrap()
    .request()
    .unwrap();
    assert_eq!(approve_req.method(), "POST");
    assert_eq!(
        approve_req.path(),
        "/businessProcess/v1/eventSteps/step-123/approve"
    );
    assert!(!approve_req.resendable());
    assert_eq!(
        approve_req.body_json(),
        Some(json!({"comment": "Approved via workflow"}))
    );

    let cancel_req = serde_json::from_value::<CancelRequisitionInput>(json!({
        "id": "req-456",
        "comments": "No longer needed"
    }))
    .unwrap()
    .request()
    .unwrap();
    assert_eq!(cancel_req.method(), "POST");
    assert_eq!(
        cancel_req.path(),
        "/procurement/v5/requisitions/req-456/cancel"
    );
    assert_eq!(
        cancel_req.body_json(),
        Some(json!({"comments": "No longer needed"}))
    );

    let deny_req = serde_json::from_value::<DenyBusinessProcessStepInput>(json!({
        "id": "../escape/step",
        "comment": "Rejected"
    }))
    .unwrap()
    .request()
    .unwrap();
    assert_eq!(deny_req.method(), "POST");
    assert_eq!(
        deny_req.path(),
        "/businessProcess/v1/eventSteps/..%2Fescape%2Fstep/deny"
    );
    assert_eq!(deny_req.body_json(), Some(json!({"comment": "Rejected"})));

    let dot_segment_req = serde_json::from_value::<GetWorkerInput>(json!({
        "id": ".."
    }))
    .unwrap()
    .request()
    .unwrap();
    assert_eq!(dot_segment_req.path(), "/staffing/v7/workers/%2E%2E");

    // Smoke-check all 8 Workday service prefixes generated from multi-spec connector.yaml.
    let cases = [
        (
            serde_json::from_value::<ListSupervisoryOrganizationMembersInput>(json!({
                "id": "org/1"
            }))
            .unwrap()
            .request()
            .unwrap(),
            "/staffing/v7/supervisoryOrganizations/org%2F1/members",
        ),
        (
            serde_json::from_value::<ListWqlDataSourcesInput>(json!({}))
                .unwrap()
                .request()
                .unwrap(),
            "/wql/v1/dataSources",
        ),
        (
            serde_json::from_value::<ListAbsenceBalancesInput>(json!({}))
                .unwrap()
                .request()
                .unwrap(),
            "/absenceManagement/v5/balances",
        ),
        (
            serde_json::from_value::<ListBusinessProcessEventsInput>(json!({}))
                .unwrap()
                .request()
                .unwrap(),
            "/businessProcess/v1/events",
        ),
        (
            serde_json::from_value::<ListExpenseReportsInput>(json!({}))
                .unwrap()
                .request()
                .unwrap(),
            "/expense/v1/reports",
        ),
        (
            serde_json::from_value::<ListSupplierInvoiceRequestsInput>(json!({}))
                .unwrap()
                .request()
                .unwrap(),
            "/accountsPayable/v1/supplierInvoiceRequests",
        ),
        (
            serde_json::from_value::<ListCustomerInvoicesInput>(json!({}))
                .unwrap()
                .request()
                .unwrap(),
            "/customerAccounts/v1/invoices",
        ),
        (
            serde_json::from_value::<ListPurchaseOrdersInput>(json!({}))
                .unwrap()
                .request()
                .unwrap(),
            "/procurement/v5/purchaseOrders",
        ),
    ];
    for (req, expected_path) in cases {
        assert_eq!(req.method(), "GET");
        assert_eq!(req.path(), expected_path);
        assert!(req.resendable());
    }
}

#[test]
fn check_path_rejects_empty_and_dot_segments() {
    use kit::Protocol;

    assert!(kit::Workday::check_path("GET", "/staffing/v7/workers", "WORKDAY").is_ok());
    for bad in [
        "/",
        "/staffing/v7//workers",
        "/staffing/v7/workers/",
        "/staffing/v7/./workers",
        "/staffing/v7/../externalAuthCredStore/v1/secrets",
        "/staffing/v7/workers/%2E%2E",
        "/staffing/v7/workers/.%2e",
    ] {
        let err = kit::Workday::check_path("GET", bad, "WORKDAY")
            .expect_err(&format!("expected `{bad}` to be rejected"));
        assert_eq!(err.code, "WORKDAY_INVALID_INPUT");
        assert_eq!(err.category, "permanent");
    }
}

#[test]
fn workdays_array_query_params_explode_and_models_decode_realistic_payloads() {
    let req = kit::Request::new("GET", "/businessProcess/v1/events".to_string()).query(
        "status",
        &vec![
            "In Progress".to_string(),
            "Successfully Completed".to_string(),
        ],
    );
    assert_eq!(
        req.query_pairs(),
        &[
            ("status".to_string(), "In Progress".to_string()),
            ("status".to_string(), "Successfully Completed".to_string()),
        ]
    );

    let workers_resp = response(
        200,
        &json!({
            "total": 1,
            "data": [{
                "id": "3aa5550b7fe348b98d7b5741afc65534",
                "descriptor": "Logan McNeil",
                "workerId": "21001",
                "workerType": {
                    "id": "d588c41a446c11de98360015c5e6daf6",
                    "descriptor": "Employee"
                },
                "primaryJob": {
                    "id": "8e10c54d2b4e10001234567890abcdef",
                    "businessTitle": "VP of Engineering",
                    "supervisoryOrganization": {
                        "id": "75e5c6b0123410001234567890abcdef",
                        "descriptor": "Engineering"
                    }
                }
            }]
        })
        .to_string(),
        &[("content-type", "application/json")],
    );
    let decoded: ListWorkers200Response =
        kit::decode(&workers_resp, "GET", "/staffing/v7/workers", "WORKDAY").unwrap();
    assert_eq!(decoded.total, Some(1));
    let data = decoded.data.expect("data array");
    assert_eq!(data.len(), 1);
    let worker: &WorkerData = &data[0];
    assert_eq!(worker.worker_id.as_deref(), Some("21001"));
    assert_eq!(
        worker
            .worker_type
            .as_ref()
            .and_then(|r| r.descriptor.as_deref()),
        Some("Employee")
    );

    // Workday's live gateway serializes `x-workday-type: Numeric` fields as decimal
    // strings (`"8"`, `"16"`) even when the OAS declares `type: number`.
    let balance: AbsenceBalanceView =
        serde_json::from_value(json!({"quantity": "16"})).expect("string quantity");
    assert_eq!(balance.quantity, Some(Some(json!("16"))));
    let eligible: EligibleAbsenceTypeView =
        serde_json::from_value(json!({"dailyDefaultQuantity": "8"})).expect("string default qty");
    assert_eq!(eligible.daily_default_quantity, Some(Some(json!("8"))));
    let detail: TimeOffDetailsView =
        serde_json::from_value(json!({"quantity": 8.5})).expect("numeric quantity");
    assert_eq!(detail.quantity, Some(Some(json!(8.5))));
}

#[test]
fn agent_metadata_registers_all_workday_capabilities_and_connection_type() {
    let info = agent_info();
    assert_eq!(info.id, "workday");
    assert_eq!(info.name, "Workday");
    assert!(info.supports_connections);
    assert_eq!(info.integration_ids, vec!["workday_oauth"]);

    let mut ids: Vec<&str> = info.capabilities.iter().map(|c| c.id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        [
            "approve-business-process-step",
            "cancel-requisition",
            "create-expense-report",
            "create-requisition",
            "deny-business-process-step",
            "execute-wql-query",
            "get-business-process-event",
            "get-customer-invoice",
            "get-expense-report",
            "get-job-profile",
            "get-requisition",
            "get-supervisory-organization",
            "get-supplier-invoice-request",
            "get-worker",
            "list-absence-balances",
            "list-business-process-event-steps",
            "list-business-process-events",
            "list-customer-invoices",
            "list-customers",
            "list-expense-reports",
            "list-job-profiles",
            "list-purchase-orders",
            "list-requisitions",
            "list-supervisory-organization-members",
            "list-supervisory-organizations",
            "list-supplier-invoice-requests",
            "list-worker-eligible-absence-types",
            "list-worker-time-off-details",
            "list-workers",
            "list-wql-data-source-fields",
            "list-wql-data-sources",
        ]
    );

    let mut writes: Vec<&str> = info
        .capabilities
        .iter()
        .filter(|c| c.has_side_effects)
        .map(|c| c.id.as_str())
        .collect();
    writes.sort_unstable();
    assert_eq!(
        writes,
        [
            "approve-business-process-step",
            "cancel-requisition",
            "create-expense-report",
            "create-requisition",
            "deny-business-process-step",
        ]
    );

    let wql = info
        .capabilities
        .iter()
        .find(|c| c.id == "execute-wql-query")
        .expect("execute-wql-query registered");
    assert_eq!(wql.name, "execute_wql_query");
    assert!(!wql.has_side_effects);
    assert!(wql.is_idempotent);

    for cap in &info.capabilities {
        assert!(cap.rate_limited, "`{}` should be rate_limited", cap.id);
        for input in &cap.inputs {
            assert!(
                !input.name.eq_ignore_ascii_case("Authorization"),
                "{}: exposes Authorization input",
                cap.id
            );
            assert_ne!(
                input.name, "connection_id",
                "{}: exposes platform-reserved connection_id input",
                cap.id
            );
        }
        let texts = std::iter::once(&cap.description)
            .chain(cap.inputs.iter().map(|input| &input.description));
        for text in texts.flatten() {
            for tag in ["<code", "<br", "<li", "<td", "<a ", "<p>", "</p>"] {
                assert!(
                    !text.contains(tag),
                    "{}: raw HTML `{tag}` in {text}",
                    cap.id
                );
            }
        }
    }
}

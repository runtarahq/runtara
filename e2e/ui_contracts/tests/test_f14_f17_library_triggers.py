"""E2E UI Contract Tests for Features F14–F17 (Connections, Tables, Workflows, Triggers & Events)."""

from __future__ import annotations

import uuid
from typing import Any

from ui_contracts.runner import TestContext, test
from ui_contracts.tests._helpers_m2 import edn, workflow_source
from ui_contracts.tests._helpers_m3 import (
    assert_scope_denied,
    build_error_source,
    build_finish_source,
    build_http_conn_source,
    build_template_d1_choice_decision_source,
    create_compile_execute_workflow,
    create_sealed_http_bearer_connection,
    create_sealed_api_key_connection,
    create_workflow,
    ensure_org_dimensions_and_spaces,
    execute_workflow,
    get_workspace,
    poll_instance_status,
    require_readonly_client,
    safe_delete_connection,
    safe_delete_trigger,
    safe_delete_workflow,
    safe_stop_instance,
    uid,
    update_and_compile_workflow,
)

CONNECTION_SUMMARY_KEYS = (
    "id",
    "title",
    "app",
    "spaceId",
    "spacePath",
    "tags",
    "shares",
    "owner",
    "usedBy",
    "credentials",
    "health",
    "needsAttention",
    "status",
    "validUntil",
)

TABLE_SUMMARY_KEYS = (
    "id",
    "name",
    "spaceId",
    "spacePath",
    "tags",
    "shares",
    "owner",
    "usedBy",
    "rows",
    "size",
    "lastWrittenAt",
    "unused",
    "writtenByFailing",
)

WORKFLOW_SUMMARY_KEYS = (
    "id",
    "name",
    "spaceId",
    "spacePath",
    "tags",
    "shares",
    "owner",
    "start",
    "stepCount",
    "needsConnection",
    "samplesReceived",
    "lastRun",
    "latestFailedRunId",
    "status",
    "needsAttention",
    "runsToday",
    "updated",
)


# ===========================================================================
# F14 — Connections + /connections/{id}/overview compat (6 T1 + 6 T2)
# ===========================================================================


@test(
    id="F14-T1-01",
    tier=1,
    feature="F14",
    description="Offer + create sealed connection with spaceId and tags persists fields and emits Live-Cursor",
)
def test_f14_t1_01_offer_create_with_space_and_tags(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    tags = [setup.tag_space_id] if setup.tag_space_id else []
    title = f"ApiKey Offer {uid()}"
    req: dict[str, Any] = {
        "title": title,
        "integrationId": "http_api_key",
        "connectionParameters": {"api_key": f"key_test_{uid()}", "base_url": "https://api.example.com"},
        "spaceId": setup.primary_space_id,
        "tags": tags,
    }

    offer_res = ctx.seal_helper.offer_only(req, enter_secrets=True)
    offer_res.assert_status(200)
    offer_res.assert_live_cursor()
    offer_body = offer_res.json_body
    assert isinstance(offer_body, dict) and offer_body.get("offer") is not None, (
        f"Expected offer in response, got {offer_body!r}"
    )
    assert offer_body.get("connectionId"), f"Expected connectionId in offer response: {offer_body!r}"

    conn_id, _ = create_sealed_api_key_connection(
        ctx,
        title=title,
        space_id=setup.primary_space_id,
        tags=tags,
    )

    get_res = ctx.client.get(ctx.client.runtime_path(f"/connections/{conn_id}"))
    get_res.assert_status(200)
    get_res.assert_live_cursor()
    body = get_res.json_body
    assert isinstance(body, dict), f"Expected JSON object, got {get_res.text[:300]}"
    conn_obj = body.get("data") if "data" in body and isinstance(body["data"], dict) else body.get("connection", body)
    assert conn_obj.get("spaceId") == setup.primary_space_id
    assert conn_obj.get("tags") == tags
    # Entered, not yet tried: a new connection is UNKNOWN until a request uses it.
    assert conn_obj.get("status") == "UNKNOWN"


@test(
    id="F14-T1-02",
    tier=1,
    feature="F14",
    description="Omitted spaceId defaults to workspace.topSpaceId with empty tags and spacePath",
)
def test_f14_t1_02_default_top_space_when_omitted(ctx: TestContext) -> None:
    ws = get_workspace(ctx.client)
    top_space_id = str(ws["topSpaceId"])
    title = f"ApiKey Top {uid()}"
    conn_id, _ = create_sealed_api_key_connection(ctx, title=title)

    sum_res = ctx.client.get(
        ctx.client.runtime_path("/connections"),
        query={"view": "summary", "q": title},
    )
    sum_res.assert_live_cursor()
    page = sum_res.assert_page_shape()
    matches = [c for c in page["content"] if c.get("id") == conn_id]
    assert len(matches) == 1, f"Expected connection {conn_id} in summary list, got {page['content']!r}"
    item = matches[0]
    assert item["spaceId"] == top_space_id
    assert item["tags"] == []
    assert item["spacePath"] == ""


@test(
    id="F14-T1-03",
    tier=1,
    feature="F14",
    description="GET /connections?view=summary supports spaceId, deep, cut, q, flag=attention, sort=health|name",
)
def test_f14_t1_03_summary_filters_and_sorting(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    tags = [setup.tag_space_id] if setup.tag_space_id else []
    prefix = f"f14flt-{uid()}"

    c_parent, _ = create_sealed_api_key_connection(
        ctx,
        title=f"{prefix}-Alpha",
        space_id=setup.primary_space_id,
        tags=tags,
    )
    c_child, _ = create_sealed_http_bearer_connection(
        ctx,
        title=f"{prefix}-Zulu",
        space_id=setup.child_space_id,
        tags=[],
    )
    # Create an app pending-start trigger to seed a PENDING_CONFIRMATION connection in primary_space_id.
    trig_res = ctx.client.post(
        ctx.client.runtime_path("/triggers"),
        json_body={
            "spaceId": setup.primary_space_id,
            "tags": tags,
            "source": "app",
            "app": "OpenAI",
            "name": f"{prefix}-App",
        },
    )
    trig_data = trig_res.assert_envelope_ok((200, 201))
    trig_id = str(trig_data["id"])
    ctx.add_cleanup(lambda: safe_delete_trigger(ctx.client, trig_id))

    # deep=false excludes child connection
    shallow_res = ctx.client.get(
        ctx.client.runtime_path("/connections"),
        query={"view": "summary", "spaceId": setup.primary_space_id, "deep": False, "q": prefix},
    )
    shallow_res.assert_live_cursor()
    shallow_page = shallow_res.assert_page_shape()
    shallow_ids = {c["id"] for c in shallow_page["content"]}
    assert c_parent in shallow_ids
    assert c_child not in shallow_ids

    # deep=true includes child connection and verifies all 14 ConnectionSummary keys
    deep_res = ctx.client.get(
        ctx.client.runtime_path("/connections"),
        query={
            "view": "summary",
            "spaceId": setup.primary_space_id,
            "deep": True,
            "q": prefix,
            "sort": "name",
        },
    )
    deep_page = deep_res.assert_page_shape()
    deep_ids = [c["id"] for c in deep_page["content"]]
    assert c_parent in deep_ids and c_child in deep_ids
    for item in deep_page["content"]:
        for key in CONNECTION_SUMMARY_KEYS:
            assert key in item, f"ConnectionSummary missing {key!r}: {item!r}"
        if item["id"] == c_child:
            assert item["spacePath"], f"Expected non-empty spacePath for child connection: {item!r}"

    # Verify cut filter if a second dimension exists
    if setup.tag_space_id:
        cut_res = ctx.client.get(
            ctx.client.runtime_path("/connections"),
            query={
                "view": "summary",
                "spaceId": setup.primary_space_id,
                "cut": setup.tag_space_id,
                "q": prefix,
            },
        )
        cut_page = cut_res.assert_page_shape()
        cut_ids = {c["id"] for c in cut_page["content"]}
        assert c_parent in cut_ids
        assert c_child not in cut_ids

    # Unfiltered sort=health places PENDING_CONFIRMATION (needsAttention=True) before new connections,
    # which are UNKNOWN (not tried yet) and need no attention
    health_res = ctx.client.get(
        ctx.client.runtime_path("/connections"),
        query={
            "view": "summary",
            "spaceId": setup.primary_space_id,
            "deep": True,
            "sort": "health",
        },
    )
    health_res.assert_live_cursor()
    health_page = health_res.assert_page_shape()
    health_items = health_page["content"]
    pending_indices = [
        idx for idx, item in enumerate(health_items)
        if item.get("status") == "PENDING_CONFIRMATION" and item.get("needsAttention") is True
    ]
    active_indices = [
        idx for idx, item in enumerate(health_items)
        if item.get("id") in (c_parent, c_child)
        and item.get("status") == "UNKNOWN"
        and item.get("needsAttention") is False
    ]
    assert pending_indices, f"Expected PENDING_CONFIRMATION connection in sort=health results: {health_items!r}"
    assert active_indices, f"Expected new (UNKNOWN) connections in sort=health results: {health_items!r}"
    assert max(pending_indices) < min(active_indices), (
        f"Expected PENDING_CONFIRMATION (needsAttention=True) before new connections in sort=health: {health_items!r}"
    )

    # flag=attention & sort=health prioritize non-ACTIVE connections
    att_res = ctx.client.get(
        ctx.client.runtime_path("/connections"),
        query={
            "view": "summary",
            "spaceId": setup.primary_space_id,
            "deep": True,
            "flag": "attention",
            "sort": "health",
        },
    )
    att_page = att_res.assert_page_shape()
    assert len(att_page["content"]) >= 1, "Expected at least the PENDING_CONFIRMATION connection"
    for item in att_page["content"]:
        assert item["needsAttention"] is True
        if item.get("status") == "PENDING_CONFIRMATION":
            ctx.add_cleanup(lambda cid=str(item["id"]): safe_delete_connection(ctx.client, cid))


@test(
    id="F14-T1-04",
    tier=1,
    feature="F14",
    description="GET /connections/{id} includes usedBy WorkflowSummary[] for referencing workflows",
)
def test_f14_t1_04_get_connection_includes_used_by(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    conn_id, _ = create_sealed_http_bearer_connection(ctx, space_id=setup.primary_space_id)

    empty_res = ctx.client.get(ctx.client.runtime_path(f"/connections/{conn_id}"))
    empty_res.assert_status(200)
    empty_res.assert_live_cursor()
    empty_body = empty_res.json_body or {}
    empty_obj = (
        empty_body.get("data")
        if isinstance(empty_body.get("data"), dict)
        else empty_body.get("connection", empty_body)
    )
    assert empty_obj.get("usedBy") == []

    wf = create_workflow(ctx, ctx.client, name=f"wf-conn-{uid()}", space_id=setup.primary_space_id)
    wf_id = str(wf["id"])
    update_and_compile_workflow(ctx.client, wf_id, build_http_conn_source(wf["name"], conn_id))

    used_res = ctx.client.get(
        ctx.client.runtime_path(f"/connections/{conn_id}"),
        query={"include": "usedBy"},
    )
    used_res.assert_status(200)
    used_res.assert_live_cursor()
    used_body = used_res.json_body or {}
    used_obj = (
        used_body.get("data")
        if isinstance(used_body.get("data"), dict)
        else used_body.get("connection", used_body)
    )
    used_by = used_obj.get("usedBy") or []
    assert any(w.get("id") == wf_id for w in used_by), f"Expected {wf_id} in usedBy: {used_by!r}"


@test(
    id="F14-T1-05",
    tier=1,
    feature="F14",
    description="GET /connections/{id}/overview compat endpoint returns ConnectionOverview with usedBy",
)
def test_f14_t1_05_connection_overview_compat(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    conn_id, _ = create_sealed_http_bearer_connection(ctx, space_id=setup.primary_space_id)
    wf = create_workflow(ctx, ctx.client, name=f"wf-ov-{uid()}", space_id=setup.primary_space_id)
    wf_id = str(wf["id"])
    update_and_compile_workflow(ctx.client, wf_id, build_http_conn_source(wf["name"], conn_id))

    res = ctx.client.get(ctx.client.runtime_path(f"/connections/{conn_id}/overview"))
    res.assert_live_cursor()
    data = res.assert_envelope_ok(200)
    assert isinstance(data, dict)
    conn = data.get("connection")
    assert isinstance(conn, dict) and conn.get("id") == conn_id
    for key in CONNECTION_SUMMARY_KEYS:
        assert key in conn, f"ConnectionSummary missing {key!r}: {conn!r}"
    used_by = data.get("usedBy")
    assert isinstance(used_by, list) and any(w.get("id") == wf_id for w in used_by)


@test(
    id="F14-T1-06",
    tier=1,
    feature="F14",
    description="Legacy GET /connections without view=summary preserves plain {success, connections, count} shape",
)
def test_f14_t1_06_legacy_connections_list_preserved(ctx: TestContext) -> None:
    conn_id, _ = create_sealed_api_key_connection(ctx)
    res = ctx.client.get(ctx.client.runtime_path("/connections"))
    res.assert_status(200)
    body = res.json_body
    assert isinstance(body, dict)
    assert body.get("success") is True
    assert isinstance(body.get("connections"), list)
    assert isinstance(body.get("count"), int)
    assert any(c.get("id") == conn_id for c in body["connections"])


@test(
    id="F14-T2-01",
    tier=2,
    feature="F14",
    description="GET /connections?view=summary&size=1000 clamps page size to 200 (never 400)",
)
def test_f14_t2_01_size_1000_clamped_to_200(ctx: TestContext) -> None:
    res = ctx.client.get(
        ctx.client.runtime_path("/connections"),
        query={"view": "summary", "size": 1000},
    )
    res.assert_live_cursor()
    page = res.assert_page_shape(max_size=200)
    assert page["size"] == 200


@test(
    id="F14-T2-02",
    tier=2,
    feature="F14",
    description="POST /connections/offer and POST /connections return 422 with dual error+code for invalid payloads",
)
def test_f14_t2_02_validation_errors_422(ctx: TestContext) -> None:
    cases: list[tuple[str, dict[str, Any]]] = [
        (
            "unknown_type",
            {
                "title": f"BadType {uid()}",
                "integrationId": "nonexistent_app_e2e",
                "connectionParameters": {"token": {"$entered": True}},
            },
        ),
        (
            "invalid_title",
            {
                "title": "",
                "integrationId": "http_api_key",
                "connectionParameters": {"api_key": {"$entered": True}, "base_url": "https://api.example.com"},
            },
        ),
        (
            "invalid_title",
            {
                "title": "x" * 61,
                "integrationId": "http_api_key",
                "connectionParameters": {"api_key": {"$entered": True}, "base_url": "https://api.example.com"},
            },
        ),
        (
            "missing_field",
            {
                "title": f"MissingBase {uid()}",
                "integrationId": "http_bearer",
                "connectionParameters": {"token": {"$entered": True}},
            },
        ),
        (
            "secret_not_sealed",
            {
                "title": f"PlainSecret {uid()}",
                "integrationId": "http_api_key",
                "connectionParameters": {"api_key": "plain_readable_key", "base_url": "https://api.example.com"},
            },
        ),
    ]
    for expected_code, payload in cases:
        offer_res = ctx.client.post(ctx.client.runtime_path("/connections/offer"), json_body=payload)
        offer_res.assert_error_shape(
            422,
            expected_code=expected_code,
            enveloped=False,
            check_both_error_and_code=True,
        )
        create_res = ctx.client.post(ctx.client.runtime_path("/connections"), json_body=payload)
        create_res.assert_error_shape(
            422,
            expected_code=expected_code,
            enveloped=False,
            check_both_error_and_code=True,
        )

    # Boundary: title length == 60 must be accepted on offer
    boundary_title = "t" * 60
    ok_offer = ctx.client.post(
        ctx.client.runtime_path("/connections/offer"),
        json_body={
            "title": boundary_title,
            "integrationId": "http_api_key",
            "connectionParameters": {"api_key": {"$entered": True}, "base_url": "https://api.example.com"},
        },
    )
    ok_offer.assert_status(200)


@test(
    id="F14-T2-03",
    tier=2,
    feature="F14",
    description="Duplicate connection title returns 409 duplicate_title; malformed JSON returns 400",
)
def test_f14_t2_03_duplicate_title_409_and_malformed_json_400(ctx: TestContext) -> None:
    dup_title = f"DupConn-{uid()}"
    create_sealed_api_key_connection(ctx, title=dup_title)

    dup_offer = ctx.client.post(
        ctx.client.runtime_path("/connections/offer"),
        json_body={
            "title": dup_title,
            "integrationId": "http_api_key",
            "connectionParameters": {"api_key": {"$entered": True}, "base_url": "https://api.example.com"},
        },
    )
    dup_offer.assert_error_shape(
        409,
        expected_code="duplicate_title",
        enveloped=False,
        check_both_error_and_code=True,
    )

    bad_json = ctx.client.post(
        ctx.client.runtime_path("/connections"),
        raw_body="{not valid json",
        headers={"Content-Type": "application/json"},
    )
    bad_json.assert_status(400)


@test(
    id="F14-T2-04",
    tier=2,
    feature="F14",
    description="Unknown connection ID returns 404 not_found on GET /connections/{id} and /overview",
)
def test_f14_t2_04_missing_connection_404(ctx: TestContext) -> None:
    missing = str(uuid.uuid4())
    for path in (f"/connections/{missing}", f"/connections/{missing}/overview"):
        res = ctx.client.get(ctx.client.runtime_path(path))
        res.assert_error_shape(404, expected_code="not_found", enveloped=False)


@test(
    id="F14-T2-05",
    tier=2,
    feature="F14",
    description="read_only API key cannot mutate connections (403 API_KEY_SCOPE_DENIED) but can read summary",
)
def test_f14_t2_05_readonly_key_scope_enforced(ctx: TestContext) -> None:
    ro = require_readonly_client(ctx)
    conn_id, _ = create_sealed_api_key_connection(ctx)

    r_get = ro.get(ro.runtime_path("/connections"), query={"view": "summary"})
    r_get.assert_status(200)

    r_offer = ro.post(
        ro.runtime_path("/connections/offer"),
        json_body={
            "title": f"RO-{uid()}",
            "integrationId": "http_api_key",
            "connectionParameters": {"api_key": {"$entered": True}, "base_url": "https://api.example.com"},
        },
    )
    assert_scope_denied(r_offer)

    r_create = ro.post(
        ro.runtime_path("/connections"),
        json_body={
            "title": f"RO-{uid()}",
            "integrationId": "http_api_key",
            "connectionParameters": {"api_key": {"$entered": True}, "base_url": "https://api.example.com"},
        },
    )
    assert_scope_denied(r_create)

    r_del = ro.delete(ro.runtime_path(f"/connections/{conn_id}"))
    assert_scope_denied(r_del)


@test(
    id="F14-T2-06",
    tier=2,
    feature="F14",
    description="Cross-tenant isolation hides primary connections from other_tenant_client",
)
def test_f14_t2_06_cross_tenant_isolation(ctx: TestContext) -> None:
    title = f"TenantIso-{uid()}"
    conn_id, _ = create_sealed_api_key_connection(ctx, title=title)
    other = ctx.other_tenant_client

    list_res = other.get(other.runtime_path("/connections"), query={"view": "summary", "q": title})
    page = list_res.assert_page_shape()
    assert not any(c.get("id") == conn_id for c in page["content"])

    for path in (f"/connections/{conn_id}", f"/connections/{conn_id}/overview"):
        r = other.get(other.runtime_path(path))
        r.assert_status((403, 404))

    r_del = other.delete(other.runtime_path(f"/connections/{conn_id}"))
    r_del.assert_status((403, 404))


# ===========================================================================
# F16 — Workflows + /workflows/{id}/overview compat (6 T1 + 6 T2)
# ===========================================================================


@test(
    id="F16-T1-01",
    tier=1,
    feature="F16",
    description="POST /workflows/create accepts optional description, spaceId, and tags and persists them",
)
def test_f16_t1_01_create_optional_desc_space_tags(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    tags = [setup.tag_space_id] if setup.tag_space_id else []
    wf_name = f"wf-opt-{uid()}"
    wf = create_workflow(ctx, ctx.client, name=wf_name, space_id=setup.primary_space_id, tags=tags)
    wf_id = str(wf["id"])

    page = ctx.client.get(
        ctx.client.runtime_path("/workflows"),
        query={"view": "summary", "q": wf_name},
    ).assert_page_shape()
    matches = [w for w in page["content"] if w.get("id") == wf_id]
    assert len(matches) == 1
    assert matches[0]["spaceId"] == setup.primary_space_id
    assert matches[0]["tags"] == tags


@test(
    id="F16-T1-02",
    tier=1,
    feature="F16",
    description="GET /workflows?view=summary supports q, spaceId, deep, cut, sort=name|lastRun and returns WorkflowSummary",
)
def test_f16_t1_02_summary_filters_and_sorting(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    tags = [setup.tag_space_id] if setup.tag_space_id else []
    prefix = f"f16wf-{uid()}"

    wf_a = create_workflow(
        ctx, ctx.client, name=f"{prefix}-Alpha", space_id=setup.primary_space_id, tags=tags
    )
    wf_b = create_workflow(
        ctx, ctx.client, name=f"{prefix}-Beta", space_id=setup.child_space_id, tags=[]
    )
    wf_a_id = str(wf_a["id"])
    wf_b_id = str(wf_b["id"])

    # Run wf_b so sort=lastRun places wf_b before never-run wf_a
    update_and_compile_workflow(ctx.client, wf_b_id, build_finish_source(wf_b["name"]))
    run_id, _ = execute_workflow(ctx, ctx.client, wf_b_id)
    poll_instance_status(ctx.client, run_id, "completed")

    shallow = ctx.client.get(
        ctx.client.runtime_path("/workflows"),
        query={"view": "summary", "spaceId": setup.primary_space_id, "deep": False, "q": prefix},
    ).assert_page_shape()
    shallow_ids = {w["id"] for w in shallow["content"]}
    assert wf_a_id in shallow_ids and wf_b_id not in shallow_ids

    deep_res = ctx.client.get(
        ctx.client.runtime_path("/workflows"),
        query={
            "view": "summary",
            "spaceId": setup.primary_space_id,
            "deep": True,
            "q": prefix,
            "sort": "name",
        },
    )
    deep_res.assert_live_cursor()
    deep_name = deep_res.assert_page_shape()
    assert [w["id"] for w in deep_name["content"]][:2] == [wf_a_id, wf_b_id]
    for item in deep_name["content"]:
        for key in WORKFLOW_SUMMARY_KEYS:
            assert key in item, f"WorkflowSummary missing {key!r}: {item!r}"

    deep_run = ctx.client.get(
        ctx.client.runtime_path("/workflows"),
        query={
            "view": "summary",
            "spaceId": setup.primary_space_id,
            "deep": True,
            "q": prefix,
            "sort": "lastRun",
        },
    ).assert_page_shape()
    assert [w["id"] for w in deep_run["content"]][:2] == [wf_b_id, wf_a_id]

    if setup.tag_space_id:
        cut_page = ctx.client.get(
            ctx.client.runtime_path("/workflows"),
            query={
                "view": "summary",
                "spaceId": setup.primary_space_id,
                "cut": setup.tag_space_id,
                "q": prefix,
            },
        ).assert_page_shape()
        cut_ids = {w["id"] for w in cut_page["content"]}
        assert wf_a_id in cut_ids and wf_b_id not in cut_ids


@test(
    id="F16-T1-03",
    tier=1,
    feature="F16",
    description="WorkflowSummary.status precedence (No steps yet, Healthy, Waiting on a person, Failing) & flag=attention",
)
def test_f16_t1_03_status_precedence_and_attention_flag(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    prefix = f"f16st-{uid()}"

    # 1. No steps yet
    wf_empty = create_workflow(ctx, ctx.client, name=f"{prefix}-empty", space_id=setup.primary_space_id)
    wf_empty_id = str(wf_empty["id"])

    # 2. Healthy (compiled Finish executed to completion)
    wf_ok_id, _, _, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"{prefix}-ok",
        source=build_finish_source(f"{prefix}-ok"),
        space_id=setup.primary_space_id,
        wait_for_status="completed",
    )

    # 3. Waiting on a person
    wf_wait_id, _, _, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"{prefix}-wait",
        source=build_template_d1_choice_decision_source(f"{prefix}-wait"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-1", "amount": 50},
        wait_for_status="suspended",
    )

    # 4. Failing
    wf_fail_id, _, fail_run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"{prefix}-fail",
        source=build_error_source(f"{prefix}-fail"),
        space_id=setup.primary_space_id,
        wait_for_status="failed",
    )

    all_page = ctx.client.get(
        ctx.client.runtime_path("/workflows"),
        query={"view": "summary", "spaceId": setup.primary_space_id, "q": prefix},
    ).assert_page_shape()
    by_id = {w["id"]: w for w in all_page["content"]}

    assert by_id[wf_empty_id]["status"] == {"tone": "muted", "text": "No steps yet"}
    assert by_id[wf_ok_id]["status"] == {"tone": "ok", "text": "Healthy"}
    assert by_id[wf_wait_id]["status"] == {"tone": "waiting", "text": "Waiting on a person"}
    assert by_id[wf_wait_id]["needsAttention"] is True
    assert by_id[wf_fail_id]["status"] == {"tone": "failed", "text": "Failing"}
    assert by_id[wf_fail_id]["needsAttention"] is True
    assert by_id[wf_fail_id]["latestFailedRunId"] == fail_run_id

    att_page = ctx.client.get(
        ctx.client.runtime_path("/workflows"),
        query={
            "view": "summary",
            "spaceId": setup.primary_space_id,
            "flag": "attention",
            "q": prefix,
        },
    ).assert_page_shape()
    att_ids = {w["id"] for w in att_page["content"]}
    assert wf_wait_id in att_ids and wf_fail_id in att_ids
    assert wf_ok_id not in att_ids and wf_empty_id not in att_ids


@test(
    id="F16-T1-04",
    tier=1,
    feature="F16",
    description="GET /workflows/{id}/overview compat route returns steps, connections, attention",
)
def test_f16_t1_04_workflow_overview_compat(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    conn_id, _ = create_sealed_http_bearer_connection(ctx, space_id=setup.primary_space_id)

    wf_name = f"wf-ov-full-{uid()}"
    conn = edn(str(conn_id))
    source = workflow_source(
        wf_name,
        f"""(let [call_api ^{{:connection {conn} :name "Fetch Supplier"}} (http/http-request {{:url "https://api.example.com/ok" :method "GET"}})
        done ^{{:name "Done"}} (wf/set-state {{:ok true}})]
    {{:ok true}})""",
        config=":state {:ok {:type :boolean}}",
        requires=("http :as http",),
    )
    wf = create_workflow(ctx, ctx.client, name=wf_name, space_id=setup.primary_space_id)
    wf_id = str(wf["id"])
    version = update_and_compile_workflow(ctx.client, wf_id, source)

    res = ctx.client.get(ctx.client.runtime_path(f"/workflows/{wf_id}/overview"))
    res.assert_live_cursor()
    data = res.assert_envelope_ok(200)
    assert isinstance(data, dict)
    for key in (
        "workflow",
        "version",
        "steps",
        "attention",
        "connections",
        "handsWorkTo",
        "startedFrom",
    ):
        assert key in data, f"WorkflowOverview missing {key!r}: {data!r}"
    assert data["workflow"]["id"] == wf_id
    assert data["version"] == version
    assert len(data["steps"]) == 2
    assert any(c.get("id") == conn_id for c in data["connections"])


@test(
    id="F16-T1-05",
    tier=1,
    feature="F16",
    description="WorkflowSummary.runsToday increments accurately and tracks lastRun.status",
)
def test_f16_t1_05_runs_today_and_last_run(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_name = f"wf-runs-today-{uid()}"
    wf = create_workflow(ctx, ctx.client, name=wf_name, space_id=setup.primary_space_id)
    wf_id = str(wf["id"])
    update_and_compile_workflow(ctx.client, wf_id, build_finish_source(wf_name))

    r1, _ = execute_workflow(ctx, ctx.client, wf_id)
    poll_instance_status(ctx.client, r1, "completed")
    r2, _ = execute_workflow(ctx, ctx.client, wf_id)
    poll_instance_status(ctx.client, r2, "completed")

    page = ctx.client.get(
        ctx.client.runtime_path("/workflows"),
        query={"view": "summary", "spaceId": setup.primary_space_id, "q": wf_name},
    ).assert_page_shape()
    item = next(w for w in page["content"] if w["id"] == wf_id)
    assert item["runsToday"] == 2
    assert isinstance(item["lastRun"], dict)
    assert item["lastRun"]["id"] == r2
    assert item["lastRun"]["status"] == "completed"


@test(
    id="F16-T1-06",
    tier=1,
    feature="F16",
    description="Legacy GET /workflows without view=summary preserves ApiResponse<Page<WorkflowDto>>",
)
def test_f16_t1_06_legacy_workflows_list_preserved(ctx: TestContext) -> None:
    wf = create_workflow(ctx, ctx.client, name=f"wf-legacy-{uid()}")
    res = ctx.client.get(
        ctx.client.runtime_path("/workflows"),
        query={"page": 0, "pageSize": 50},
    )
    page = res.assert_page_shape()
    assert any(w.get("id") == wf["id"] for w in page["content"])


@test(
    id="F16-T2-01",
    tier=2,
    feature="F16",
    description="GET /workflows?view=summary&size=1000 clamps page size to 200",
)
def test_f16_t2_01_size_1000_clamped_to_200(ctx: TestContext) -> None:
    res = ctx.client.get(
        ctx.client.runtime_path("/workflows"),
        query={"view": "summary", "size": 1000},
    )
    res.assert_live_cursor()
    page = res.assert_page_shape(max_size=200)
    assert page["size"] == 200


@test(
    id="F16-T2-02",
    tier=2,
    feature="F16",
    description="POST /workflows/create validates blank/long name, unknown spaceId, and invalid tags",
)
def test_f16_t2_02_create_validation_errors(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)

    ctx.client.post(
        ctx.client.runtime_path("/workflows/create"),
        json_body={"name": "   "},
    ).assert_error_shape((400, 422), enveloped=True)

    ctx.client.post(
        ctx.client.runtime_path("/workflows/create"),
        json_body={"name": "w" * 256},
    ).assert_error_shape((400, 422), enveloped=True)

    ctx.client.post(
        ctx.client.runtime_path("/workflows/create"),
        json_body={"name": f"wf-badsp-{uid()}", "spaceId": f"sp-missing-{uid()}"},
    ).assert_error_shape(404, expected_code="not_found", enveloped=True)

    ctx.client.post(
        ctx.client.runtime_path("/workflows/create"),
        json_body={"name": f"wf-badtag-{uid()}", "tags": [f"tag-missing-{uid()}"]},
    ).assert_error_shape((404, 422), enveloped=True)

    # Dimension-0 space cannot be used as a tag
    ctx.client.post(
        ctx.client.runtime_path("/workflows/create"),
        json_body={
            "name": f"wf-dim0tag-{uid()}",
            "spaceId": setup.primary_space_id,
            "tags": [setup.other_primary_space_id],
        },
    ).assert_error_shape((400, 404, 422), enveloped=True)


@test(
    id="F16-T2-03",
    tier=2,
    feature="F16",
    description="GET /workflows/{unknown}/overview returns 404 not_found",
)
def test_f16_t2_03_missing_workflow_overview_404(ctx: TestContext) -> None:
    missing = str(uuid.uuid4())
    res = ctx.client.get(ctx.client.runtime_path(f"/workflows/{missing}/overview"))
    res.assert_error_shape(404, expected_code="not_found", enveloped=True)


@test(
    id="F16-T2-04",
    tier=2,
    feature="F16",
    description="Workflow status recovers from Failing to Running after new compiled version succeeds",
)
def test_f16_t2_04_status_recovery_failing_to_running(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_name = f"wf-rec-{uid()}"
    wf_id, _, _, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=wf_name,
        source=build_error_source(wf_name),
        space_id=setup.primary_space_id,
        wait_for_status="failed",
    )

    ov_fail = ctx.client.get(ctx.client.runtime_path(f"/workflows/{wf_id}/overview")).assert_envelope_ok(200)
    assert ov_fail["workflow"]["status"]["tone"] == "failed"

    update_and_compile_workflow(ctx.client, wf_id, build_finish_source(wf_name))
    run2, _ = execute_workflow(ctx, ctx.client, wf_id)
    poll_instance_status(ctx.client, run2, "completed")

    ov_ok = ctx.client.get(ctx.client.runtime_path(f"/workflows/{wf_id}/overview")).assert_envelope_ok(200)
    assert ov_ok["workflow"]["status"] == {"tone": "ok", "text": "Healthy"}
    assert ov_ok["workflow"]["needsAttention"] is False


@test(
    id="F16-T2-05",
    tier=2,
    feature="F16",
    description="read_only API key is denied workflow create/update/delete (403) and allowed summary/overview GET",
)
def test_f16_t2_05_readonly_key_scope_enforced(ctx: TestContext) -> None:
    ro = require_readonly_client(ctx)
    wf = create_workflow(ctx, ctx.client, name=f"wf-ro-{uid()}")
    wf_id = str(wf["id"])

    ro.get(ro.runtime_path("/workflows"), query={"view": "summary"}).assert_status(200)
    ro.get(ro.runtime_path(f"/workflows/{wf_id}/overview")).assert_status(200)

    assert_scope_denied(
        ro.post(ro.runtime_path("/workflows/create"), json_body={"name": f"ro-new-{uid()}"})
    )
    assert_scope_denied(
        ro.post(
            ro.runtime_path(f"/workflows/{wf_id}/update"),
            json_body={"lispSource": build_finish_source("ro")},
        )
    )
    assert_scope_denied(
        ro.post(ro.runtime_path(f"/workflows/{wf_id}/delete"), json_body={})
    )


@test(
    id="F16-T2-06",
    tier=2,
    feature="F16",
    description="Cross-tenant isolation hides primary workflows from other_tenant_client",
)
def test_f16_t2_06_cross_tenant_isolation(ctx: TestContext) -> None:
    wf_name = f"wf-iso-{uid()}"
    wf = create_workflow(ctx, ctx.client, name=wf_name)
    wf_id = str(wf["id"])
    other = ctx.other_tenant_client

    page = other.get(
        other.runtime_path("/workflows"),
        query={"view": "summary", "q": wf_name},
    ).assert_page_shape()
    assert not any(w.get("id") == wf_id for w in page["content"])

    other.get(other.runtime_path(f"/workflows/{wf_id}/overview")).assert_status((403, 404))
    other.post(other.runtime_path(f"/workflows/{wf_id}/delete"), json_body={}).assert_status((403, 404))


# ===========================================================================
# F17 — Triggers & Events + /triggers/{id}/workflow compat (6 T1 + 6 T2)
# ===========================================================================


@test(
    id="F17-T1-01",
    tier=1,
    feature="F17",
    description="Pending start lifecycle: POST /triggers (request), GET /triggers/{id}, DELETE -> 204",
)
def test_f17_t1_01_pending_start_lifecycle_delete_204(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    tags = [setup.tag_space_id] if setup.tag_space_id else []
    res = ctx.client.post(
        ctx.client.runtime_path("/triggers"),
        json_body={
            "spaceId": setup.primary_space_id,
            "tags": tags,
            "source": "request",
            "name": f"Order Hook {uid()}",
        },
    )
    res.assert_live_cursor()
    start = res.assert_envelope_ok(201)
    trig_id = str(start["id"])
    ctx.add_cleanup(lambda: safe_delete_trigger(ctx.client, trig_id))

    assert start["spaceId"] == setup.primary_space_id
    assert start["tags"] == tags
    assert start["source"] == "request"
    assert start["valueAction"] == "copy"
    assert start["status"] == "listening"
    assert start["payload"] is None
    assert start["receivedVia"] is None
    assert f"/events/http/{trig_id}/" in str(start["value"]) or f"/http/{trig_id}/" in str(start["value"])

    get_res = ctx.client.get(ctx.client.runtime_path(f"/triggers/{trig_id}"))
    get_res.assert_live_cursor()
    got = get_res.assert_envelope_ok(200)
    assert got["id"] == trig_id
    assert got["status"] == "listening"

    del_res = ctx.client.delete(ctx.client.runtime_path(f"/triggers/{trig_id}"))
    del_res.assert_status(204)

    ctx.client.get(ctx.client.runtime_path(f"/triggers/{trig_id}")).assert_status(404)


@test(
    id="F17-T1-02",
    tier=1,
    feature="F17",
    description="Real unauthenticated HTTP event capture on pending trigger + POST /triggers/{id}/workflow",
)
def test_f17_t1_02_real_http_event_capture_and_create_workflow(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    tags = [setup.tag_space_id] if setup.tag_space_id else []
    start = ctx.client.post(
        ctx.client.runtime_path("/triggers"),
        json_body={
            "spaceId": setup.primary_space_id,
            "tags": tags,
            "source": "request",
            "name": f"Orders {uid()}",
        },
    ).assert_envelope_ok(201)
    trig_id = str(start["id"])
    ctx.add_cleanup(lambda: safe_delete_trigger(ctx.client, trig_id))

    # Public intake endpoint (no auth header)
    ev_res = ctx.client.post(
        ctx.client.runtime_path(f"/events/http/{trig_id}/orders"),
        json_body={"orderId": "ORD-1", "total": 99},
        include_auth=False,
    )
    ev_res.assert_status((200, 202))

    after = ctx.client.get(ctx.client.runtime_path(f"/triggers/{trig_id}")).assert_envelope_ok(200)
    assert after["status"] == "received"
    assert after["receivedVia"] == "real"
    assert isinstance(after["payload"], dict) and after["payload"].get("orderId") == "ORD-1"

    wf_name = f"Captured Orders {uid()}"
    wf_res = ctx.client.post(
        ctx.client.runtime_path(f"/triggers/{trig_id}/workflow"),
        json_body={"name": wf_name, "open": True},
    )
    wf_res.assert_live_cursor()
    created = wf_res.assert_envelope_ok(201)
    wf_summary = created["workflow"]
    wf_id = str(wf_summary["id"])
    run_id = str(created["runId"])
    ctx.add_cleanup(lambda: safe_delete_workflow(ctx.client, wf_id))
    ctx.add_cleanup(lambda: safe_stop_instance(ctx.client, run_id))

    assert wf_summary["name"] == wf_name
    assert wf_summary["spaceId"] == setup.primary_space_id
    assert wf_summary.get("start") and wf_summary["start"]["id"] == trig_id


@test(
    id="F17-T1-03",
    tier=1,
    feature="F17",
    description="POST /triggers/{id}/sample returns 202 across schedule and email sources and enables workflow creation",
)
def test_f17_t1_03_sample_injection_schedule_and_email(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    for source in ("schedule", "email"):
        start = ctx.client.post(
            ctx.client.runtime_path("/triggers"),
            json_body={
                "spaceId": setup.primary_space_id,
                "source": source,
                "name": f"Sample-{source}-{uid()}",
            },
        ).assert_envelope_ok(201)
        trig_id = str(start["id"])
        ctx.add_cleanup(lambda tid=trig_id: safe_delete_trigger(ctx.client, tid))

        samp = ctx.client.post(ctx.client.runtime_path(f"/triggers/{trig_id}/sample"), json_body={})
        samp.assert_status(202)

        got = ctx.client.get(ctx.client.runtime_path(f"/triggers/{trig_id}")).assert_envelope_ok(200)
        assert got["status"] == "received"
        assert got["receivedVia"] == "sample"
        assert got["payload"] is not None

        created = ctx.client.post(
            ctx.client.runtime_path(f"/triggers/{trig_id}/workflow"),
            json_body={"name": f"WF-{source}-{uid()}", "open": False},
        ).assert_envelope_ok(201)
        wf_id = str(created["workflow"]["id"])
        run_id = str(created["runId"])
        ctx.add_cleanup(lambda wid=wf_id: safe_delete_workflow(ctx.client, wid))
        ctx.add_cleanup(lambda rid=run_id: safe_stop_instance(ctx.client, rid))


@test(
    id="F17-T1-04",
    tier=1,
    feature="F17",
    description="App trigger creates PENDING_CONFIRMATION connection; sealing app connection resolves needsConnection",
)
def test_f17_t1_04_app_trigger_pending_connection_and_resolution(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    start = ctx.client.post(
        ctx.client.runtime_path("/triggers"),
        json_body={
            "spaceId": setup.primary_space_id,
            "source": "app",
            "app": "HTTP",
            "name": f"Http Events {uid()}",
        },
    ).assert_envelope_ok(201)
    trig_id = str(start["id"])
    ctx.add_cleanup(lambda: safe_delete_trigger(ctx.client, trig_id))
    assert start["valueAction"] == "connect"

    # A PENDING_CONFIRMATION connection exists in primary_space_id
    page = ctx.client.get(
        ctx.client.runtime_path("/connections"),
        query={"view": "summary", "spaceId": setup.primary_space_id, "flag": "attention"},
    ).assert_page_shape()
    pending_conns = [c for c in page["content"] if c.get("status") == "PENDING_CONFIRMATION"]
    assert pending_conns, f"Expected PENDING_CONFIRMATION connection in {setup.primary_space_id}"
    for pc in pending_conns:
        ctx.add_cleanup(lambda cid=str(pc["id"]): safe_delete_connection(ctx.client, cid))

    # Create a real sealed API-key connection in the same space
    create_sealed_api_key_connection(ctx, space_id=setup.primary_space_id)

    ctx.client.post(ctx.client.runtime_path(f"/triggers/{trig_id}/sample"), json_body={}).assert_status(202)
    created = ctx.client.post(
        ctx.client.runtime_path(f"/triggers/{trig_id}/workflow"),
        json_body={"name": f"Http Flow {uid()}", "open": True},
    ).assert_envelope_ok(201)
    wf_id = str(created["workflow"]["id"])
    run_id = str(created["runId"])
    ctx.add_cleanup(lambda: safe_delete_workflow(ctx.client, wf_id))
    ctx.add_cleanup(lambda: safe_stop_instance(ctx.client, run_id))
    assert created["workflow"]["needsConnection"] is None


@test(
    id="F17-T1-05",
    tier=1,
    feature="F17",
    description="Legacy CreateInvocationTriggerRequest + attached HTTP event queues and completes workflow run",
)
def test_f17_t1_05_legacy_attached_http_trigger_executes(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_name = f"wf-trig-exec-{uid()}"
    wf = create_workflow(ctx, ctx.client, name=wf_name, space_id=setup.primary_space_id)
    wf_id = str(wf["id"])
    update_and_compile_workflow(ctx.client, wf_id, build_finish_source(wf_name))

    trig_res = ctx.client.post(
        ctx.client.runtime_path("/triggers"),
        json_body={"workflow_id": wf_id, "trigger_type": "HTTP", "active": True},
    )
    trig = trig_res.assert_envelope_ok(201)
    trig_id = str(trig["id"])
    ctx.add_cleanup(lambda: safe_delete_trigger(ctx.client, trig_id))

    ev_res = ctx.client.post(
        ctx.client.runtime_path(f"/events/http/{trig_id}/hook"),
        json_body={"hello": "world"},
        include_auth=False,
    )
    ev_res.assert_status(200)
    ev_body = ev_res.json_body
    assert isinstance(ev_body, dict) and ev_body.get("status") == "queued"
    assert ev_body.get("workflow_id") == wf_id
    run_id = str(ev_body["instance_id"])
    ctx.add_cleanup(lambda: safe_stop_instance(ctx.client, run_id))
    poll_instance_status(ctx.client, run_id, "completed")


@test(
    id="F17-T1-06",
    tier=1,
    feature="F17",
    description="GET /triggers/{id} persists state across reads with monotonic Live-Cursor",
)
def test_f17_t1_06_trigger_persistence_and_live_cursor_monotonic(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    tags = [setup.tag_space_id] if setup.tag_space_id else []
    c_res = ctx.client.post(
        ctx.client.runtime_path("/triggers"),
        json_body={
            "spaceId": setup.primary_space_id,
            "tags": tags,
            "source": "request",
            "name": f"Persist {uid()}",
        },
    )
    c1 = c_res.assert_live_cursor()
    trig_id = str(c_res.assert_envelope_ok(201)["id"])
    ctx.add_cleanup(lambda: safe_delete_trigger(ctx.client, trig_id))

    ctx.client.post(ctx.client.runtime_path(f"/triggers/{trig_id}/sample"), json_body={}).assert_status(202)
    g_res = ctx.client.get(ctx.client.runtime_path(f"/triggers/{trig_id}"))
    g_res.assert_live_cursor(previous_cursor=c1)
    got = g_res.assert_envelope_ok(200)
    assert got["spaceId"] == setup.primary_space_id
    assert got["tags"] == tags
    assert got["status"] == "received"
    assert got["payload"] is not None


@test(
    id="F17-T2-01",
    tier=2,
    feature="F17",
    description="POST /triggers/{id}/workflow while listening returns 409 not_received",
)
def test_f17_t2_01_workflow_from_unreceived_trigger_409(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    start = ctx.client.post(
        ctx.client.runtime_path("/triggers"),
        json_body={"spaceId": setup.primary_space_id, "source": "request", "name": f"Early {uid()}"},
    ).assert_envelope_ok(201)
    trig_id = str(start["id"])
    ctx.add_cleanup(lambda: safe_delete_trigger(ctx.client, trig_id))

    res = ctx.client.post(
        ctx.client.runtime_path(f"/triggers/{trig_id}/workflow"),
        json_body={"name": "Too Early", "open": True},
    )
    res.assert_error_shape(409, expected_code="not_received", enveloped=True)


@test(
    id="F17-T2-02",
    tier=2,
    feature="F17",
    description="Nonexistent trigger ID returns 404 across GET, DELETE, /sample, /workflow, and /events/http",
)
def test_f17_t2_02_missing_trigger_404_all_endpoints(ctx: TestContext) -> None:
    missing = str(uuid.uuid4())
    ctx.client.get(ctx.client.runtime_path(f"/triggers/{missing}")).assert_error_shape(404)
    ctx.client.delete(ctx.client.runtime_path(f"/triggers/{missing}")).assert_status(404)
    ctx.client.post(ctx.client.runtime_path(f"/triggers/{missing}/sample"), json_body={}).assert_error_shape(404)
    ctx.client.post(
        ctx.client.runtime_path(f"/triggers/{missing}/workflow"),
        json_body={"name": "Nope", "open": True},
    ).assert_error_shape(404)
    ctx.client.post(
        ctx.client.runtime_path(f"/events/http/{missing}/act"),
        json_body={"ok": True},
        include_auth=False,
    ).assert_status(404)


@test(
    id="F17-T2-03",
    tier=2,
    feature="F17",
    description="POST /triggers rejects unknown spaceId (404 not_found) and invalid source (400/422)",
)
def test_f17_t2_03_invalid_space_and_source(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)

    ctx.client.post(
        ctx.client.runtime_path("/triggers"),
        json_body={"spaceId": f"sp-missing-{uid()}", "source": "request", "name": "Bad Space"},
    ).assert_error_shape(404, expected_code="not_found", enveloped=True)

    bad_src = ctx.client.post(
        ctx.client.runtime_path("/triggers"),
        json_body={"spaceId": setup.primary_space_id, "source": "ftp", "name": "Bad Source"},
    )
    bad_src.assert_status((400, 422))


@test(
    id="F17-T2-04",
    tier=2,
    feature="F17",
    description="Public HTTP event rejects runLabel query param (400) and inactive attached trigger (400)",
)
def test_f17_t2_04_public_http_event_rejects_run_label_and_inactive_trigger(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf = create_workflow(ctx, ctx.client, name=f"wf-inact-{uid()}", space_id=setup.primary_space_id)
    wf_id = str(wf["id"])
    update_and_compile_workflow(ctx.client, wf_id, build_finish_source(wf["name"]))

    trig = ctx.client.post(
        ctx.client.runtime_path("/triggers"),
        json_body={"workflow_id": wf_id, "trigger_type": "HTTP", "active": False},
    ).assert_envelope_ok(201)
    trig_id = str(trig["id"])
    ctx.add_cleanup(lambda: safe_delete_trigger(ctx.client, trig_id))

    # runLabel query param must be rejected with 400
    r_label = ctx.client.post(
        ctx.client.runtime_path(f"/events/http/{trig_id}/act"),
        query={"runLabel": "forged"},
        json_body={"x": 1},
        include_auth=False,
    )
    r_label.assert_status(400)

    # Inactive attached trigger must reject event with 400
    r_inact = ctx.client.post(
        ctx.client.runtime_path(f"/events/http/{trig_id}/act"),
        json_body={"x": 1},
        include_auth=False,
    )
    r_inact.assert_status(400)


@test(
    id="F17-T2-05",
    tier=2,
    feature="F17",
    description="read_only API key cannot create, sample, convert, or delete triggers (403 API_KEY_SCOPE_DENIED)",
)
def test_f17_t2_05_readonly_key_scope_enforced(ctx: TestContext) -> None:
    ro = require_readonly_client(ctx)
    setup = ensure_org_dimensions_and_spaces(ctx)
    start = ctx.client.post(
        ctx.client.runtime_path("/triggers"),
        json_body={"spaceId": setup.primary_space_id, "source": "request", "name": f"RO-{uid()}"},
    ).assert_envelope_ok(201)
    trig_id = str(start["id"])
    ctx.add_cleanup(lambda: safe_delete_trigger(ctx.client, trig_id))

    ro.get(ro.runtime_path(f"/triggers/{trig_id}")).assert_status(200)

    assert_scope_denied(
        ro.post(
            ro.runtime_path("/triggers"),
            json_body={"spaceId": setup.primary_space_id, "source": "request", "name": "Nope"},
        )
    )
    assert_scope_denied(ro.post(ro.runtime_path(f"/triggers/{trig_id}/sample"), json_body={}))
    assert_scope_denied(
        ro.post(
            ro.runtime_path(f"/triggers/{trig_id}/workflow"),
            json_body={"name": "Nope", "open": True},
        )
    )
    assert_scope_denied(ro.delete(ro.runtime_path(f"/triggers/{trig_id}")))


@test(
    id="F17-T2-06",
    tier=2,
    feature="F17",
    description="Cross-tenant isolation blocks access to primary triggers from other_tenant_client",
)
def test_f17_t2_06_cross_tenant_isolation(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    start = ctx.client.post(
        ctx.client.runtime_path("/triggers"),
        json_body={"spaceId": setup.primary_space_id, "source": "request", "name": f"Iso-{uid()}"},
    ).assert_envelope_ok(201)
    trig_id = str(start["id"])
    ctx.add_cleanup(lambda: safe_delete_trigger(ctx.client, trig_id))

    other = ctx.other_tenant_client
    other.get(other.runtime_path(f"/triggers/{trig_id}")).assert_status((403, 404))
    other.post(other.runtime_path(f"/triggers/{trig_id}/sample"), json_body={}).assert_status((403, 404))
    other.post(
        other.runtime_path(f"/triggers/{trig_id}/workflow"),
        json_body={"name": "Hijack", "open": True},
    ).assert_status((403, 404))
    other.delete(other.runtime_path(f"/triggers/{trig_id}")).assert_status((403, 404))

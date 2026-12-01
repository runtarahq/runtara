"""Tier 3 pairwise cross-feature combination contract tests (`T3-01`–`T3-29`)."""

from __future__ import annotations

import uuid
from typing import Any

from ui_contracts.runner import TestContext, test
from ui_contracts.tests._helpers_m4 import (
    LocalStepServer,
    build_embed_handoff_source,
    build_error_source,
    build_finish_source,
    build_http_conn_source,
    build_obm_rw_input_source,
    build_template_a_multistep_source,
    build_template_b1_delay_source,
    build_template_c_retry_step2_source,
    build_template_d1_choice_decision_source,
    build_template_d2_form_decision_source,
    cleanup_invitations_by_emails,
    collect_sse_until,
    create_app_workflow_needing_connection,
    create_child_space,
    create_compile_execute_workflow,
    create_obm_schema,
    create_pending_start,
    create_sealed_http_bearer_connection,
    create_sealed_stripe_connection,
    create_temp_schemas,
    create_workflow,
    ensure_org_dimensions_and_spaces,
    ev_cursor,
    ev_payload,
    ev_topics,
    ev_type,
    execute_workflow,
    get_decision_for_run,
    get_workspace,
    is_mcp_enabled,
    mcp_call,
    mcp_initialize,
    open_sse,
    parse_mcp_payload,
    poll_instance,
    poll_instance_status,
    resolve_object_model_connection_id,
    safe_delete_workflow,
    safe_stop_instance,
    set_sse_topics,
    snapshot_and_restore_setup,
    snapshot_and_restore_workspace,
    submit_decision,
    uid,
    unique_name,
    update_and_compile_workflow,
    validate_source,
)


@test(
    id="T3-01",
    tier=3,
    feature="T3",
    description="Tenant-prefixed CORS preflight & actual responses across runtime, onboarding, live, and mcp [F01, F02]",
)
def test_t3_01_tenant_prefixed_cors_across_surfaces(ctx: TestContext) -> None:
    origin = ctx.config.origin or "http://localhost:3000"

    for path, method in (
        (ctx.client.runtime_path("/workspace", tenant_prefix=True), "GET"),
        (ctx.client.onboarding_path("/setup", tenant_prefix=True), "GET"),
        (ctx.client.live_path("/stream", tenant_prefix=True), "GET"),
        (ctx.client.mcp_path("", tenant_prefix=True), "POST"),
    ):
        pre = ctx.client.options_cors(
            path,
            method=method,
            request_headers=["authorization", "last-event-id", "content-type"],
            origin=origin,
        )
        pre.assert_status((200, 204))
        pre.assert_cors_preflight(
            expected_origin=origin,
            require_allow_headers=("authorization", "last-event-id", "content-type"),
        )

    for get_path in (
        ctx.client.runtime_path("/workspace", tenant_prefix=True),
        ctx.client.onboarding_path("/setup", tenant_prefix=True),
    ):
        res = ctx.client.get(get_path, headers={"Origin": origin})
        res.assert_envelope_ok(200)
        res.assert_live_cursor()
        res.assert_cors_exposed(expected_origin=origin, require_expose_headers=("live-cursor",))

    sse, cid, _ = open_sse(ctx, tenant_prefix=True)
    assert sse.header("access-control-allow-origin") == origin
    put_res = ctx.client.put(
        ctx.client.live_path(f"/clients/{cid}/topics", tenant_prefix=True),
        json_body={"topics": ["waiting-count"]},
        headers={"Origin": origin},
    )
    put_res.assert_envelope_ok(200)
    put_res.assert_live_cursor()
    put_res.assert_cors_exposed(expected_origin=origin, require_expose_headers=("live-cursor",))

    if is_mcp_enabled(ctx.client):
        mcp_res = mcp_initialize(ctx.client, tenant_prefix=True, headers={"Origin": origin})
        mcp_res.assert_status(200)
        assert mcp_res.header("access-control-allow-origin") == origin


@test(
    id="T3-02",
    tier=3,
    feature="T3",
    description="Tenant-stripped 2xx routes emit monotonic Live-Cursor while 404/409 emit uniform error==code without Live-Cursor [F01, F03]",
)
def test_t3_02_tenant_stripped_live_cursor_and_uniform_errors(ctx: TestContext) -> None:
    r1 = ctx.client.get(ctx.client.runtime_path("/spaces", tenant_prefix=True))
    r1.assert_envelope_ok(200)
    c1 = r1.assert_live_cursor()

    r2 = ctx.client.get(ctx.client.onboarding_path("/setup", tenant_prefix=True))
    r2.assert_envelope_ok(200)
    c2 = r2.assert_live_cursor(previous_cursor=c1)

    _, cid, _ = open_sse(ctx, tenant_prefix=True)
    _, r3 = set_sse_topics(ctx.client, cid, ["waiting-count"], tenant_prefix=True)
    r3.assert_live_cursor(previous_cursor=c2)

    err_space = ctx.client.get(
        ctx.client.runtime_path(f"/spaces/sp-missing-{uid()}/overview", tenant_prefix=True)
    )
    err_space.assert_error_shape(404, expected_code="not_found", enveloped=True, check_both_error_and_code=True)
    assert err_space.live_cursor is None

    err_client = ctx.client.put(
        ctx.client.live_path(f"/clients/unknown-{uid()}/topics", tenant_prefix=True),
        json_body={"topics": []},
    )
    err_client.assert_error_shape(
        404, expected_code="unknown_client", enveloped=True, check_both_error_and_code=True
    )
    assert err_client.live_cursor is None


@test(
    id="T3-03",
    tier=3,
    feature="T3",
    description="Cross-origin SSE + CORS Live-Cursor snapshot deduplication across Last-Event-ID reconnect [F02, F03, F25]",
)
def test_t3_03_cors_live_cursor_and_sse_reconnect_dedup(ctx: TestContext) -> None:
    origin = ctx.config.origin or "http://localhost:3000"
    setup = ensure_org_dimensions_and_spaces(ctx)

    sse1, cid, _ = open_sse(ctx, tenant_prefix=True)
    _, put_res = set_sse_topics(ctx.client, cid, [f"contents:{setup.primary_space_id}"], tenant_prefix=True)
    c_topics = put_res.assert_live_cursor()

    ov_res = ctx.client.get(
        ctx.client.runtime_path(f"/spaces/{setup.primary_space_id}/overview", tenant_prefix=True),
        headers={"Origin": origin},
    )
    ov_res.assert_envelope_ok(200)
    ov_res.assert_cors_exposed(expected_origin=origin, require_expose_headers=("live-cursor",))
    c_snap = ov_res.assert_live_cursor(previous_cursor=c_topics)
    sse1.close()

    wf = create_workflow(ctx, ctx.client, name=f"wf-t303-{uid()}", space_id=setup.primary_space_id)
    wf_id = str(wf["id"])

    sse2, _, ready2 = open_sse(ctx, client_id=cid, last_event_id=c_snap, tenant_prefix=True)
    assert ev_payload(ready2).get("resumed") is True
    matched = collect_sse_until(
        sse2,
        {
            "wf": lambda e: ev_type(e) == "workflow.changed"
            and (ev_payload(e).get("workflow") or {}).get("id") == wf_id
        },
        timeout_s=10.0,
    )
    assert ev_cursor(matched["wf"]) > c_snap


@test(
    id="T3-04",
    tier=3,
    feature="T3",
    description="OpenAPI schema definitions for F05/F06/F07 align with live graph validation and summary payloads [F04, F05, F06, F07]",
)
def test_t3_04_openapi_dsl_and_hard_breakages_alignment(ctx: TestContext) -> None:
    doc = ctx.client.get(ctx.client.raw_path(ctx.config.openapi_path), include_auth=False).assert_status(200).json_body
    schemas = doc["components"]["schemas"]

    assert "enumOptions" in schemas["SchemaField"]["properties"]
    for prop in ("value", "label", "description"):
        assert prop in schemas["EnumOption"]["properties"]
    for prop in ("warning", "assignee", "onTimeout"):
        assert prop in schemas["WaitForSignalActionConfig"]["properties"]
    for prop in ("spaceId", "tags"):
        assert prop in schemas["CreateConnectionRequest"]["properties"]
    for prop in ("spaceId", "cut", "range"):
        assert prop in schemas["ExecutionSummaryRequest"]["properties"]
    assert "note" in schemas["SubmitWorkflowActionRequest"]["properties"]
    assert "decision" in schemas["WorkflowActionReceipt"]["properties"]

    source = build_template_d1_choice_decision_source(f"wf-t304-{uid()}")
    val_res = validate_source(ctx.client, source)
    val_res.assert_status(200)
    assert val_res.json_body.get("valid") is True

    setup = ensure_org_dimensions_and_spaces(ctx)
    tags = [setup.tag_space_id] if setup.tag_space_id else []
    sum_body: dict[str, Any] = {"spaceId": setup.primary_space_id, "range": "today"}
    if tags:
        sum_body["cut"] = tags[0]
    sum_res = ctx.client.post(ctx.client.runtime_path("/executions/summary"), json_body=sum_body)
    sum_res.assert_live_cursor()
    sum_data = sum_res.assert_envelope_ok(200)
    assert "byDisplayStatus" in sum_data


@test(
    id="T3-05",
    tier=3,
    feature="T3",
    description="PATCH /workspace renames topSpaceId across GET /spaces, overview, and SSE space.changed [F08, F09, F25]",
)
def test_t3_05_workspace_rename_syncs_top_space_and_sse(ctx: TestContext) -> None:
    ws_orig = snapshot_and_restore_workspace(ctx)
    top_id = str(ws_orig["topSpaceId"])

    sse, cid, _ = open_sse(ctx)
    t_dir = f"contents:{top_id}"
    t_deep = f"contents-deep:{top_id}"
    set_sse_topics(ctx.client, cid, [t_dir, t_deep])

    new_name = unique_name("AcmeRenamed")[:60]
    patch_res = ctx.client.patch(
        ctx.client.runtime_path("/workspace"),
        json_body={"name": new_name, "description": "T3-05 desc"},
    )
    patch_res.assert_live_cursor()
    patched = patch_res.assert_envelope_ok(200)
    assert patched["name"] == new_name

    spaces = ctx.client.get(ctx.client.runtime_path("/spaces")).assert_envelope_ok(200)["spaces"]
    top_space = next(s for s in spaces if s["id"] == top_id)
    assert top_space["name"] == new_name

    matched = collect_sse_until(
        sse,
        {
            "space_changed": lambda e: ev_type(e) == "space.changed"
            and (ev_payload(e).get("space") or {}).get("id") == top_id
            and (ev_payload(e).get("space") or {}).get("name") == new_name
        },
        timeout_s=10.0,
    )
    topics = set(ev_topics(matched["space_changed"]))
    assert t_dir in topics and t_deep in topics


@test(
    id="T3-06",
    tier=3,
    feature="T3",
    description="Workspace timeZone drives consistent today/series24h counts across executions, summary, and space overview [F08, F09, F18]",
)
def test_t3_06_workspace_timezone_execution_and_rollup_parity(ctx: TestContext) -> None:
    snapshot_and_restore_workspace(ctx)
    setup = ensure_org_dimensions_and_spaces(ctx)
    isolated_sp = create_child_space(
        ctx.client,
        name=f"tz-sp-{uid()}",
        parent_id=setup.primary_space_id,
    )
    sp_id = str(isolated_sp["id"])

    tz_res = ctx.client.patch(
        ctx.client.runtime_path("/workspace"),
        json_body={"timeZone": "Pacific/Auckland"},
    )
    tz_res.assert_live_cursor()
    assert tz_res.assert_envelope_ok(200)["timeZone"] == "Pacific/Auckland"

    create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-tzok-{uid()}",
        source=build_finish_source(f"wf-tzok-{uid()}"),
        space_id=sp_id,
        wait_for_status="completed",
    )
    create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-tzfail-{uid()}",
        source=build_error_source(f"wf-tzfail-{uid()}"),
        space_id=sp_id,
        wait_for_status="failed",
    )

    list_page = ctx.client.get(
        ctx.client.runtime_path("/executions"),
        query={"view": "summary", "spaceId": sp_id, "range": "today", "size": 200},
    ).assert_page_shape()
    sum_data = ctx.client.post(
        ctx.client.runtime_path("/executions/summary"),
        json_body={"spaceId": sp_id, "range": "today"},
    ).assert_envelope_ok(200)
    ov = ctx.client.get(ctx.client.runtime_path(f"/spaces/{sp_id}/overview")).assert_envelope_ok(200)

    assert list_page["totalElements"] == 2
    assert sum_data["total"] == 2
    assert sum_data["byDisplayStatus"]["completed"] == 1
    assert sum_data["byDisplayStatus"]["failed"] == 1
    assert ov["rollup"]["runsToday"] == 2
    assert ov["rollup"]["failing"] == 1
    assert len(ov["rollup"]["series24h"]) == 24
    assert ov["rollup"]["series24h"][-1] >= 2


@test(
    id="T3-07",
    tier=3,
    feature="T3",
    description="Onboarding structure suggestion & organisation align with /spaces, /groups?by=, and /rollup [F09, F11]",
)
def test_t3_07_onboarding_structure_spaces_groups_and_rollup(ctx: TestContext) -> None:
    sug_res = ctx.client.get(ctx.client.onboarding_path("/structures/team_region/suggestion"))
    sug_res.assert_live_cursor()
    sug = sug_res.assert_envelope_ok(200)
    assert len(sug["dimensions"]) == 2

    spaces_before = ctx.client.get(ctx.client.runtime_path("/spaces")).assert_envelope_ok(200)
    if not spaces_before["dimensions"]:
        org_payload = {
            "structure": "team_region",
            "dimensions": [
                {
                    "key": d["key"],
                    "name": d["name"],
                    "noun": d["noun"],
                    "noneLabel": d["noneLabel"],
                    "values": d["values"],
                }
                for d in sug["dimensions"]
            ],
        }
        ctx.client.post(ctx.client.onboarding_path("/organisation"), json_body=org_payload).assert_envelope_ok(201)
    else:
        ctx.client.post(
            ctx.client.onboarding_path("/organisation"),
            json_body={"structure": "clean", "dimensions": []},
        ).assert_error_shape(409, expected_code="already_organised", enveloped=True)

    setup = ensure_org_dimensions_and_spaces(ctx)
    assert setup.dim0_id and setup.dim1_id

    grp_res = ctx.client.get(
        ctx.client.runtime_path(f"/spaces/{setup.primary_space_id}/groups"),
        query={"by": setup.dim1_id},
    )
    grp_res.assert_live_cursor()
    grp = grp_res.assert_envelope_ok(200)
    assert grp["dimension"]["id"] == setup.dim1_id
    assert grp["rows"][-1]["value"] is None

    ro = ctx.client.get(
        ctx.client.runtime_path(f"/spaces/{setup.primary_space_id}/rollup"),
        query={"cut": setup.tag_space_id} if setup.tag_space_id else None,
    ).assert_envelope_ok(200)
    ov = ctx.client.get(
        ctx.client.runtime_path(f"/spaces/{setup.primary_space_id}/overview"),
        query={"cut": setup.tag_space_id} if setup.tag_space_id else None,
    ).assert_envelope_ok(200)
    assert ro["self"] == ov["rollup"]


@test(
    id="T3-08",
    tier=3,
    feature="T3",
    description="Onboarding setup staged invitations dispatch into /people on setup/finish with skipped existing invite [F10, F11]",
)
def test_t3_08_onboarding_staged_invitations_dispatch_to_people(ctx: TestContext) -> None:
    snapshot_and_restore_setup(ctx)
    setup = ensure_org_dimensions_and_spaces(ctx)

    pre_email = f"{unique_name('t308-pre')}@example.com".lower()
    new_email = f"{unique_name('t308-new')}@example.com".lower()
    cleanup_invitations_by_emails(ctx, [pre_email, new_email])

    pre_res = ctx.client.post(
        ctx.client.runtime_path("/people/invitations"),
        json_body={"emails": [pre_email], "role": "member", "spaceId": setup.primary_space_id},
    )
    pre_res.assert_status((200, 201))

    ctx.client.patch(
        ctx.client.onboarding_path("/setup"),
        json_body={
            "invitations": [
                {"email": new_email, "role": "member", "spaceId": setup.primary_space_id},
                {"email": pre_email, "role": "member", "spaceId": setup.primary_space_id},
            ]
        },
    ).assert_envelope_ok(200)

    fin_res = ctx.client.post(ctx.client.onboarding_path("/setup/finish"), json_body={})
    fin_res.assert_live_cursor()
    fin = fin_res.assert_envelope_ok(200)
    assert fin["finished"] is True
    assert fin["invited"] == 1
    assert fin["invitations"] == []
    assert any(s.get("email") == pre_email and s.get("reason") == "invited" for s in fin["skipped"])

    people = ctx.client.get(ctx.client.runtime_path("/people")).assert_status(200).json_body
    inv_emails = {i["email"] for i in people.get("invitations", [])}
    assert new_email in inv_emails and pre_email in inv_emails


@test(
    id="T3-09",
    tier=3,
    feature="T3",
    description="Workspace me.id + /people identity; unassigned Lisp waits land in queues?for=team, not for=me [F06, F10, F22]",
)
def test_t3_09_people_identity_assignee_queues_partition(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    people = ctx.client.get(ctx.client.runtime_path("/people")).assert_status(200).json_body
    you_member = next((m for m in people.get("members", []) if m.get("you") is True), None)
    assert you_member is not None, f"Expected current member with you=True in {people!r}"
    assert str(you_member["id"]) == setup.me_id

    wf_me_id, _, r_me, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-t309me-{uid()}",
        source=build_template_d1_choice_decision_source(
            f"wf-t309me-{uid()}", action_key="t309_me"
        ),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-309M", "amount": 100},
        wait_for_status="suspended",
    )
    req_me, _ = get_decision_for_run(ctx.client, r_me)

    wf_team_id, _, r_team, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-t309tm-{uid()}",
        source=build_template_d1_choice_decision_source(
            f"wf-t309tm-{uid()}", action_key="t309_team"
        ),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-309T", "amount": 100},
        wait_for_status="suspended",
    )
    req_team, _ = get_decision_for_run(ctx.client, r_team)

    # A Lisp `:action` has no assignee, so neither decision is the caller's own.
    me_q = ctx.client.get(ctx.client.runtime_path("/operations/queues"), query={"for": "me"}).assert_envelope_ok(200)
    me_keys = {q["key"] for q in me_q["items"]}
    assert f"{wf_me_id}/t309_me" not in me_keys
    assert f"{wf_team_id}/t309_team" not in me_keys

    team_q = ctx.client.get(ctx.client.runtime_path("/operations/queues"), query={"for": "team"}).assert_envelope_ok(200)
    team_keys = {q["key"] for q in team_q["items"]}
    assert f"{wf_me_id}/t309_me" in team_keys
    assert f"{wf_team_id}/t309_team" in team_keys

    q_me = ctx.client.post(
        ctx.client.runtime_path("/operations/requests/query"),
        json_body={"for": "me", "status": "open"},
    ).assert_envelope_ok(200)
    assert not any(d["id"] in (req_me, req_team) for d in q_me["items"])

    q_team = ctx.client.post(
        ctx.client.runtime_path("/operations/requests/query"),
        json_body={"for": "team", "status": "open"},
    ).assert_envelope_ok(200)
    assert {req_me, req_team} <= {d["id"] for d in q_team["items"]}
    assert q_team["counts"]["team"] >= 2 and isinstance(q_team["counts"]["me"], int)


@test(
    id="T3-10",
    tier=3,
    feature="T3",
    description="Onboarding suggestions + tenant-prefixed PUT /ai-tool + SSE + POST /mcp/{t} connection flow [F01, F11, F12, F25]",
)
def test_t3_10_ai_tool_mcp_sse_and_onboarding_suggestions(ctx: TestContext) -> None:
    sug = ctx.client.get(ctx.client.onboarding_path("/suggestions", tenant_prefix=True)).assert_envelope_ok(200)
    assert "suggestions" in sug and "aiTool" in sug

    if not is_mcp_enabled(ctx.client):
        ctx.client.put(
            ctx.client.onboarding_path("/ai-tool", tenant_prefix=True),
            json_body={"tool": "claude"},
        ).assert_error_shape(
            403, expected_code="ENTITLEMENT_REQUIRED", enveloped=False, check_both_error_and_code=False
        )
        return

    before = ctx.client.get(ctx.client.onboarding_path("/ai-tool", tenant_prefix=True)).assert_envelope_ok(200)
    target_tool = "mistral" if before.get("tool") == "claude" else "claude"

    put_res = ctx.client.put(
        ctx.client.onboarding_path("/ai-tool", tenant_prefix=True),
        json_body={"tool": target_tool},
    )
    put_data = put_res.assert_envelope_ok(200)
    assert put_data["status"] == "suspended"

    sse, cid, _ = open_sse(ctx, tenant_prefix=True)
    _, topic_res = set_sse_topics(ctx.client, cid, ["onboarding:ai-tool"], tenant_prefix=True)
    c0 = topic_res.assert_live_cursor()

    mcp_res = mcp_initialize(ctx.client, tenant_prefix=True)
    mcp_res.assert_status(200)
    assert mcp_res.header("mcp-session-id")

    matched = collect_sse_until(
        sse,
        {
            "connected": lambda e: ev_type(e) == "onboarding.ai_tool.connected"
            and (ev_payload(e).get("state") or {}).get("tool") == target_tool
        },
        timeout_s=10.0,
        min_cursor=c0,
    )
    ev = matched["connected"]
    assert ev_cursor(ev) > c0
    assert "onboarding:ai-tool" in ev_topics(ev)
    assert ev_payload(ev)["state"]["status"] == "connected"

    after = ctx.client.get(ctx.client.onboarding_path("/ai-tool", tenant_prefix=True)).assert_envelope_ok(200)
    assert after["status"] == "connected"
    assert after["tool"] == target_tool


@test(
    id="T3-11",
    tier=3,
    feature="T3",
    description="Table auto-grouping: 20 schemas + grouping:apply emits space.created, table.changed, rollup.changed [F09, F13, F15, F25]",
)
def test_t3_11_grouping_apply_moves_tables_and_emits_sse(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    sp = create_child_space(ctx.client, name=f"grp-app-{uid()}", parent_id=setup.top_space_id, dimension_id=setup.dim0_id)
    sp_id = str(sp["id"])
    create_temp_schemas(ctx, sp_id, [("orders", 10), ("billing", 10)])

    sug = ctx.client.get(ctx.client.runtime_path(f"/spaces/{sp_id}/grouping-suggestion")).assert_envelope_ok(200)
    assert sug is not None and sug["directCount"] == 20

    sse, cid, _ = open_sse(ctx)
    _, topic_res = set_sse_topics(
        ctx.client,
        cid,
        [f"contents:{sp_id}", f"contents-deep:{sp_id}", f"rollup:{sp_id}"],
    )
    c0 = topic_res.assert_live_cursor()

    groups = [{"name": g["name"], "tableIds": [t["id"] for t in g["tables"]]} for g in sug["groups"]]
    app_res = ctx.client.post(
        ctx.client.runtime_path(f"/spaces/{sp_id}/grouping:apply"),
        json_body={"groups": groups},
    )
    app_res.assert_live_cursor()
    applied = app_res.assert_envelope_ok(200)
    assert applied["moved"] == 20

    matched = collect_sse_until(
        sse,
        {
            "space_created": lambda e: ev_type(e) == "space.created"
            and (ev_payload(e).get("space") or {}).get("parentId") == sp_id,
            "table_changed": lambda e: ev_type(e) == "table.changed",
            "rollup_changed": lambda e: ev_type(e) == "rollup.changed"
            and (ev_payload(e).get("rollup") or {}).get("scope", {}).get("spaceId") == sp_id,
        },
        timeout_s=12.0,
        min_cursor=c0,
    )
    assert ev_cursor(matched["space_created"]) > c0

    shallow = ctx.client.get(
        ctx.client.runtime_path("/object-model/schemas"),
        query={"view": "summary", "spaceId": sp_id, "deep": False, "size": 50},
    ).assert_page_shape()
    assert shallow["totalElements"] == 0

    deep = ctx.client.get(
        ctx.client.runtime_path("/object-model/schemas"),
        query={"view": "summary", "spaceId": sp_id, "deep": True, "size": 50},
    ).assert_page_shape()
    assert deep["totalElements"] == 20
    assert all(t["spacePath"] for t in deep["content"])


@test(
    id="T3-12",
    tier=3,
    feature="T3",
    description="Table auto-grouping: grouping:dismiss suppresses suggestion while tables remain in space overview & unused list [F09, F13, F15]",
)
def test_t3_12_grouping_dismiss_preserves_tables(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    sp = create_child_space(ctx.client, name=f"grp-dis-{uid()}", parent_id=setup.top_space_id, dimension_id=setup.dim0_id)
    sp_id = str(sp["id"])
    create_temp_schemas(ctx, sp_id, [("inv", 10), ("ship", 10)])

    before = ctx.client.get(ctx.client.runtime_path(f"/spaces/{sp_id}/grouping-suggestion")).assert_envelope_ok(200)
    assert before is not None and before["directCount"] == 20

    ctx.client.post(ctx.client.runtime_path(f"/spaces/{sp_id}/grouping:dismiss"), json_body={}).assert_status(204)
    assert (
        ctx.client.get(ctx.client.runtime_path(f"/spaces/{sp_id}/grouping-suggestion")).assert_envelope_ok(200)
        is None
    )

    ov = ctx.client.get(ctx.client.runtime_path(f"/spaces/{sp_id}/overview")).assert_envelope_ok(200)
    assert len(ov["tables"]) == 20
    unused_page = ctx.client.get(
        ctx.client.runtime_path("/object-model/schemas"),
        query={"view": "summary", "spaceId": sp_id, "flag": "unused", "size": 50},
    ).assert_page_shape()
    assert unused_page["totalElements"] == 20


@test(
    id="T3-13",
    tier=3,
    feature="T3",
    description="Sealed connection with spaceId+tags + referencing workflow cross-link in summary, cut, and overviews [F07, F09, F14, F16]",
)
def test_t3_13_connection_and_workflow_space_cut_and_overviews(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    tags = [setup.tag_space_id] if setup.tag_space_id else []
    conn_title = f"HTTP-T313-{uid()}"
    conn_id, _ = create_sealed_http_bearer_connection(
        ctx, title=conn_title, space_id=setup.primary_space_id, tags=tags
    )
    wf_name = f"wf-t313-{uid()}"
    wf = create_workflow(ctx, ctx.client, name=wf_name, space_id=setup.primary_space_id, tags=tags)
    wf_id = str(wf["id"])
    update_and_compile_workflow(ctx.client, wf_id, build_http_conn_source(wf_name, conn_id))

    conn_query: dict[str, Any] = {"view": "summary", "spaceId": setup.primary_space_id, "q": conn_title}
    wf_query: dict[str, Any] = {"view": "summary", "spaceId": setup.primary_space_id, "q": wf_name}
    if setup.tag_space_id:
        conn_query["cut"] = setup.tag_space_id
        wf_query["cut"] = setup.tag_space_id

    c_page = ctx.client.get(ctx.client.runtime_path("/connections"), query=conn_query).assert_page_shape()
    assert any(c["id"] == conn_id and c["usedBy"] >= 1 for c in c_page["content"])

    w_page = ctx.client.get(ctx.client.runtime_path("/workflows"), query=wf_query).assert_page_shape()
    assert any(w["id"] == wf_id for w in w_page["content"])

    c_ov = ctx.client.get(ctx.client.runtime_path(f"/connections/{conn_id}/overview")).assert_envelope_ok(200)
    assert any(w["id"] == wf_id for w in c_ov["usedBy"])

    w_ov = ctx.client.get(ctx.client.runtime_path(f"/workflows/{wf_id}/overview")).assert_envelope_ok(200)
    assert any(c["id"] == conn_id for c in w_ov["connections"])


@test(
    id="T3-14",
    tier=3,
    feature="T3",
    description="Missing Stripe connection surfaces needsConnection in cut/overview and resolves to null once sealed [F09, F14, F16]",
)
def test_t3_14_needs_connection_flag_and_resolution(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    tags = [setup.tag_space_id] if setup.tag_space_id else []
    wf_name = f"wf-t314-{uid()}"
    wf_id, _, _, created = create_app_workflow_needing_connection(
        ctx,
        space_id=setup.primary_space_id,
        tags=tags,
        app="Stripe",
        wf_name=wf_name,
    )
    assert created["workflow"]["needsConnection"], (
        f"Expected non-empty needsConnection before sealing: {created!r}"
    )

    wf_q: dict[str, Any] = {"view": "summary", "spaceId": setup.primary_space_id, "q": wf_name}
    ov_q: dict[str, Any] | None = {"cut": setup.tag_space_id} if setup.tag_space_id else None
    if setup.tag_space_id:
        wf_q["cut"] = setup.tag_space_id

    page_before = ctx.client.get(ctx.client.runtime_path("/workflows"), query=wf_q).assert_page_shape()
    wf_item = next(w for w in page_before["content"] if w["id"] == wf_id)
    assert wf_item["needsConnection"]
    if wf_item.get("needsAttention") is True:
        att_page = ctx.client.get(
            ctx.client.runtime_path("/workflows"),
            query={**wf_q, "flag": "attention"},
        ).assert_page_shape()
        assert any(w["id"] == wf_id for w in att_page["content"])

    ov_before = ctx.client.get(
        ctx.client.runtime_path(f"/spaces/{setup.primary_space_id}/overview"), query=ov_q
    ).assert_envelope_ok(200)
    assert any(c.get("status") == "PENDING_CONFIRMATION" for c in ov_before["connections"])

    create_sealed_stripe_connection(ctx, space_id=setup.primary_space_id, tags=tags)

    wf_ov = ctx.client.get(ctx.client.runtime_path(f"/workflows/{wf_id}/overview")).assert_envelope_ok(200)
    assert wf_ov["workflow"]["needsConnection"] is None


@test(
    id="T3-15",
    tier=3,
    feature="T3",
    description="Table writer failing run sets TableSummary.writtenByFailing=True and recovery clears it [F09, F15, F16, F18]",
)
def test_t3_15_table_writer_failing_and_recovery_parity(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    tags = [setup.tag_space_id] if setup.tag_space_id else []
    pg_conn_id = resolve_object_model_connection_id(ctx.client)
    schema_id, schema_name = create_obm_schema(
        ctx, ctx.client, space_id=setup.primary_space_id, tags=tags
    )
    sku_fail = f"SKU-{uid()}"
    sku_ok = f"SKU-{uid()}"
    assert sku_ok != sku_fail

    wf_id, _, fail_run, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-t315-{uid()}",
        source=build_obm_rw_input_source(
            f"wf-t315-{uid()}", schema_name, connection_id=pg_conn_id, fail_after_write=True
        ),
        space_id=setup.primary_space_id,
        tags=tags,
        inputs_data={"sku": sku_fail, "succeed": False},
        wait_for_status="failed",
    )

    tbl_q: dict[str, Any] = {"view": "summary", "spaceId": setup.primary_space_id, "q": schema_name}
    if setup.tag_space_id:
        tbl_q["cut"] = setup.tag_space_id
    tbl_page = ctx.client.get(ctx.client.runtime_path("/object-model/schemas"), query=tbl_q).assert_page_shape()
    tbl_row = next(t for t in tbl_page["content"] if t["id"] == schema_id)
    assert tbl_row["writtenByFailing"] is True
    assert tbl_row["rows"] >= 1

    tbl_ov = ctx.client.get(ctx.client.runtime_path(f"/object-model/schemas/{schema_id}/overview")).assert_envelope_ok(200)
    assert any(w["id"] == wf_id for w in tbl_ov["writtenBy"])

    run2, _ = execute_workflow(ctx, ctx.client, wf_id, inputs_data={"sku": sku_ok, "succeed": True})
    poll_instance_status(ctx.client, run2, "completed")

    tbl_page2 = ctx.client.get(ctx.client.runtime_path("/object-model/schemas"), query=tbl_q).assert_page_shape()
    tbl_row2 = next(t for t in tbl_page2["content"] if t["id"] == schema_id)
    assert tbl_row2["writtenByFailing"] is False
    assert tbl_row2["rows"] >= 2

    runs_page = ctx.client.get(
        ctx.client.runtime_path("/executions"),
        query={"view": "summary", "workflowId": wf_id, "size": 20},
    ).assert_page_shape()
    statuses = {r["id"]: r["status"] for r in runs_page["content"]}
    assert statuses.get(fail_run) == "failed" and statuses.get(run2) == "completed"


@test(
    id="T3-16",
    tier=3,
    feature="T3",
    description="App pending start -> sample -> workflow -> sealed Stripe connection emits start/workflow/connection SSE [F09, F14, F16, F17, F25]",
)
def test_t3_16_app_trigger_sample_workflow_and_connection_sse(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    tags = [setup.tag_space_id] if setup.tag_space_id else []
    trig_id, start, _ = create_pending_start(
        ctx, space_id=setup.primary_space_id, tags=tags, source="app", app="Stripe", name=f"Stripe-{uid()}"
    )
    assert start["valueAction"] == "connect"

    # Track any PENDING_CONFIRMATION connections created for cleanup
    page = ctx.client.get(
        ctx.client.runtime_path("/connections"),
        query={"view": "summary", "spaceId": setup.primary_space_id, "flag": "attention", "size": 200},
    ).assert_page_shape()
    for item in page["content"]:
        if item.get("status") == "PENDING_CONFIRMATION":
            cid_p = str(item["id"])
            ctx.add_cleanup(lambda cid=cid_p: ctx.client.delete(ctx.client.runtime_path(f"/connections/{cid}")))

    sse, cid, _ = open_sse(ctx)
    _, topic_res = set_sse_topics(
        ctx.client,
        cid,
        [f"start:{trig_id}", f"contents:{setup.primary_space_id}", f"contents-deep:{setup.primary_space_id}"],
    )
    c0 = topic_res.assert_live_cursor()

    ctx.client.post(ctx.client.runtime_path(f"/triggers/{trig_id}/sample"), json_body={}).assert_status(202)
    s_ev = collect_sse_until(
        sse,
        {
            "start_received": lambda e: ev_type(e) == "start.received"
            and (ev_payload(e).get("start") or {}).get("id") == trig_id
        },
        timeout_s=10.0,
        min_cursor=c0,
    )["start_received"]
    assert ev_payload(s_ev)["start"]["receivedVia"] == "sample"

    created = ctx.client.post(
        ctx.client.runtime_path(f"/triggers/{trig_id}/workflow"),
        json_body={"name": f"StripeT316-{uid()}", "open": True},
    ).assert_envelope_ok(201)
    wf_id = str(created["workflow"]["id"])
    run_id = str(created["runId"])
    ctx.add_cleanup(lambda: safe_delete_workflow(ctx.client, wf_id))
    ctx.add_cleanup(lambda: safe_stop_instance(ctx.client, run_id))
    assert created["workflow"]["needsConnection"]

    collect_sse_until(
        sse,
        {
            "wf_changed": lambda e: ev_type(e) == "workflow.changed"
            and (ev_payload(e).get("workflow") or {}).get("id") == wf_id
        },
        timeout_s=10.0,
        min_cursor=c0,
    )

    conn_id, _ = create_sealed_stripe_connection(ctx, space_id=setup.primary_space_id, tags=tags)
    c_ev = collect_sse_until(
        sse,
        {
            "conn_changed": lambda e: ev_type(e) == "connection.changed"
            and (ev_payload(e).get("connection") or {}).get("id") == conn_id
        },
        timeout_s=10.0,
        min_cursor=c0,
    )["conn_changed"]
    assert ev_payload(c_ev)["connection"]["status"] == "ACTIVE"

    ov = ctx.client.get(ctx.client.runtime_path(f"/workflows/{wf_id}/overview")).assert_envelope_ok(200)
    assert ov["workflow"]["needsConnection"] is None


@test(
    id="T3-17",
    tier=3,
    feature="T3",
    description="Request pending start captures real HTTP event -> workflow -> sample run visible in executions & summary [F16, F17, F18, F25]",
)
def test_t3_17_request_trigger_real_event_to_sample_run_summary(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    trig_id, start, _ = create_pending_start(
        ctx, space_id=setup.primary_space_id, source="request", name=f"Req-{uid()}"
    )
    assert start["valueAction"] == "copy"

    sse, cid, _ = open_sse(ctx)
    _, topic_res = set_sse_topics(ctx.client, cid, [f"start:{trig_id}"])
    c0 = topic_res.assert_live_cursor()

    ctx.client.post(
        ctx.client.runtime_path(f"/events/http/{trig_id}/orders", tenant_prefix=True),
        json_body={"orderId": "ORD-T317", "amount": 77},
        include_auth=False,
    ).assert_status((200, 202))

    ev = collect_sse_until(
        sse,
        {
            "start_received": lambda e: ev_type(e) == "start.received"
            and (ev_payload(e).get("start") or {}).get("id") == trig_id
        },
        timeout_s=10.0,
        min_cursor=c0,
    )["start_received"]
    assert ev_payload(ev)["start"]["receivedVia"] == "real"

    created = ctx.client.post(
        ctx.client.runtime_path(f"/triggers/{trig_id}/workflow"),
        json_body={"name": f"WF-T317-{uid()}", "open": True},
    ).assert_envelope_ok(201)
    wf_id = str(created["workflow"]["id"])
    run_id = str(created["runId"])
    ctx.add_cleanup(lambda: safe_delete_workflow(ctx.client, wf_id))
    ctx.add_cleanup(lambda: safe_stop_instance(ctx.client, run_id))

    ex_page = ctx.client.get(
        ctx.client.runtime_path("/executions"),
        query={"view": "summary", "workflowId": wf_id, "size": 20},
    ).assert_page_shape()
    assert any(r["id"] == run_id and r["status"] == "sample" for r in ex_page["content"])

    sum_data = ctx.client.post(
        ctx.client.runtime_path("/executions/summary"),
        json_body={"workflowId": wf_id, "range": "today"},
    ).assert_envelope_ok(200)
    assert sum_data["byDisplayStatus"]["sample"] >= 1


@test(
    id="T3-18",
    tier=3,
    feature="T3",
    description="Multistep run in child space+cut agrees across executions, summary, search, instance detail, and ascending steps [F09, F18, F19]",
)
def test_t3_18_multistep_child_space_executions_search_detail_steps(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    tags = [setup.tag_space_id] if setup.tag_space_id else []
    wf_name = f"wf-t318-{uid()}"
    wf_id, _, run_id, detail = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=wf_name,
        source=build_template_a_multistep_source(wf_name),
        space_id=setup.child_space_id,
        tags=tags,
        inputs_data={"order": "ORD-318", "takeMain": True},
        run_label="LBL-318",
        wait_for_status="completed",
    )
    assert detail is not None
    assert detail["inputs"]["data"] == {"order": "ORD-318", "takeMain": True}
    assert detail["spacePath"]

    ex_q: dict[str, Any] = {"view": "summary", "spaceId": setup.primary_space_id, "workflowId": wf_id}
    sum_b: dict[str, Any] = {"spaceId": setup.primary_space_id, "workflowId": wf_id, "range": "today"}
    if setup.tag_space_id:
        ex_q["cut"] = setup.tag_space_id
        sum_b["cut"] = setup.tag_space_id

    ex_page = ctx.client.get(ctx.client.runtime_path("/executions"), query=ex_q).assert_page_shape()
    assert ex_page["totalElements"] == 1 and ex_page["content"][0]["id"] == run_id

    sum_data = ctx.client.post(ctx.client.runtime_path("/executions/summary"), json_body=sum_b).assert_envelope_ok(200)
    assert sum_data["total"] == 1 and sum_data["byDisplayStatus"]["completed"] == 1

    search = ctx.client.get(ctx.client.runtime_path("/search"), query={"q": run_id}).assert_envelope_ok(200)
    assert any(r["id"] == run_id for r in search["runs"])

    steps_data = ctx.client.get(
        ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/steps")
    ).assert_envelope_ok(200)
    steps = steps_data["steps"]
    numbers = [s["number"] for s in steps]
    assert numbers == sorted(numbers)
    by_id = {s["stepId"]: s for s in steps}
    assert by_id["main_finish"]["status"] == "completed"
    assert by_id["alt_log"]["status"] == "not_run"
    assert by_id["alt_finish"]["status"] == "not_run"


@test(
    id="T3-19",
    tier=3,
    feature="T3",
    description="Cross-space EmbedWorkflow handoff populates workflow overviews, space handoffsToday, and child execution [F09, F16, F18]",
)
def test_t3_19_cross_space_embed_workflow_handoff(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)

    child_wf = create_workflow(
        ctx, ctx.client, name=f"wf-child-{uid()}", space_id=setup.other_primary_space_id
    )
    child_wf_id = str(child_wf["id"])
    update_and_compile_workflow(ctx.client, child_wf_id, build_finish_source(child_wf["name"]))

    parent_name = f"wf-parent-{uid()}"
    parent_wf_id, _, parent_run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=parent_name,
        source=build_embed_handoff_source(parent_name, child_wf_id),
        space_id=setup.primary_space_id,
        wait_for_status="completed",
    )
    assert parent_run_id

    parent_ov = ctx.client.get(ctx.client.runtime_path(f"/workflows/{parent_wf_id}/overview")).assert_envelope_ok(200)
    assert parent_ov["handsWorkTo"] is not None
    assert parent_ov["handsWorkTo"]["id"] == child_wf_id

    child_ov = ctx.client.get(ctx.client.runtime_path(f"/workflows/{child_wf_id}/overview")).assert_envelope_ok(200)
    assert any(w["id"] == parent_wf_id for w in child_ov["startedFrom"])

    sp_ov = ctx.client.get(ctx.client.runtime_path(f"/spaces/{setup.primary_space_id}/overview")).assert_envelope_ok(200)
    assert sp_ov["rollup"]["handoffsToday"] >= 1
    assert any(h["toSpaceId"] == setup.other_primary_space_id for h in sp_ov["rollup"]["handsWorkTo"])

    ex_page = ctx.client.get(
        ctx.client.runtime_path("/executions"),
        query={"view": "summary", "spaceId": setup.primary_space_id, "workflowId": parent_wf_id},
    ).assert_page_shape()
    assert any(r["id"] == parent_run_id for r in ex_page["content"])


@test(
    id="T3-20",
    tier=3,
    feature="T3",
    description="Retry from step 2 preserves step 1 checkpoint, emits run.changed/run.step SSE, finishes, and rejects pause/stop 409 [F19, F20, F21, F25]",
)
def test_t3_20_retry_from_step2_sse_steps_and_terminal_409(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    srv = LocalStepServer(fail_step2=True).start(ctx)
    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-t320-{uid()}",
        source=build_template_c_retry_step2_source(f"wf-t320-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"step1Url": srv.url("/step1"), "step2Url": srv.url("/step2")},
        wait_for_status="failed",
    )
    assert srv.step1_hits == 1 and srv.step2_hits == 1

    steps_fail = ctx.client.get(
        ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/steps")
    ).assert_envelope_ok(200)["steps"]
    assert [s["status"] for s in steps_fail] == ["completed", "failed", "not_run"]

    sse, cid, _ = open_sse(ctx)
    _, topic_res = set_sse_topics(ctx.client, cid, [f"run:{run_id}", f"activity:{setup.primary_space_id}"])
    c0 = topic_res.assert_live_cursor()

    srv.fail_step2 = False
    retry_res = ctx.client.post(
        ctx.client.runtime_path(f"/workflows/instances/{run_id}/retry"),
        json_body={"fromStep": 2},
    )
    retry_res.assert_live_cursor()
    retry_data = retry_res.assert_envelope_ok(202)
    assert retry_data["status"] == "retrying"

    poll_instance_status(ctx.client, run_id, "completed")
    assert srv.step1_hits == 1 and srv.step2_hits == 2

    collect_sse_until(
        sse,
        {
            "step": lambda e: ev_type(e) == "run.step" and ev_payload(e).get("runId") == run_id,
            "finished": lambda e: ev_type(e) == "run.changed"
            and (ev_payload(e).get("run") or {}).get("id") == run_id
            and (ev_payload(e).get("run") or {}).get("status") == "completed",
        },
        timeout_s=12.0,
        min_cursor=c0,
    )

    for action in ("pause", "stop"):
        ctx.client.post(
            ctx.client.runtime_path(f"/workflows/instances/{run_id}/{action}"), json_body={}
        ).assert_error_shape(409, expected_code="not_live", enveloped=True)


@test(
    id="T3-21",
    tier=3,
    feature="T3",
    description="Durable Delay pause/resume/409 not_paused/replay emits run.changed and run.started SSE [F19, F20, F25]",
)
def test_t3_21_delay_pause_resume_replay_sse(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    sse, cid, _ = open_sse(ctx)
    set_sse_topics(ctx.client, cid, [f"activity:{setup.primary_space_id}", f"rollup:{setup.primary_space_id}"])

    _, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-t321-{uid()}",
        source=build_template_b1_delay_source(f"wf-t321-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="running",
    )
    poll_instance(
        ctx.client,
        run_id,
        lambda d: d.get("executionPhase") == "suspended" or d.get("suspensionReason") == "sleeping",
    )
    _, topic_res = set_sse_topics(
        ctx.client,
        cid,
        [f"run:{run_id}", f"activity:{setup.primary_space_id}", f"rollup:{setup.primary_space_id}"],
    )
    c0 = topic_res.assert_live_cursor()

    ctx.client.post(ctx.client.runtime_path(f"/workflows/instances/{run_id}/pause"), json_body={}).assert_envelope_ok(200)
    poll_instance_status(ctx.client, run_id, "paused")
    collect_sse_until(
        sse,
        {
            "paused": lambda e: ev_type(e) == "run.changed"
            and (ev_payload(e).get("run") or {}).get("id") == run_id
            and (ev_payload(e).get("run") or {}).get("status") == "paused"
        },
        timeout_s=10.0,
        min_cursor=c0,
    )

    ctx.client.post(ctx.client.runtime_path(f"/workflows/instances/{run_id}/resume"), json_body={}).assert_envelope_ok(200)
    poll_instance(ctx.client, run_id, lambda d: d.get("status") != "paused")

    ctx.client.post(
        ctx.client.runtime_path(f"/workflows/instances/{run_id}/resume"), json_body={}
    ).assert_error_shape(409, expected_code="not_paused", enveloped=True, check_both_error_and_code=True)

    rep = ctx.client.post(ctx.client.runtime_path(f"/workflows/instances/{run_id}/replay"), json_body={}).assert_envelope_ok(200)
    new_run_id = str(rep["instanceId"])
    ctx.add_cleanup(lambda rid=new_run_id: safe_stop_instance(ctx.client, rid))
    collect_sse_until(
        sse,
        {
            "replayed": lambda e: ev_type(e) == "run.started"
            and (ev_payload(e).get("run") or {}).get("id") == new_run_id
        },
        timeout_s=10.0,
        min_cursor=c0,
    )


@test(
    id="T3-22",
    tier=3,
    feature="T3",
    description="Lisp wait-for-signal choice decision (unassigned, onTimeout=fail) flows through lookup, submit, and team SSE [F05, F06, F22, F23, F24, F25]",
)
def test_t3_22_wait_for_signal_full_decision_and_sse_flow(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    sse, cid, _ = open_sse(ctx)
    _, topic_res = set_sse_topics(ctx.client, cid, ["decisions:team", "waiting-count"])
    c0 = topic_res.assert_live_cursor()

    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-t322-{uid()}",
        source=build_template_d1_choice_decision_source(
            f"wf-t322-{uid()}", action_key="t322_key"
        ),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-T322", "amount": 1500},
        wait_for_status="suspended",
    )
    req_id, dec = get_decision_for_run(ctx.client, run_id)
    assert dec["warning"] is None
    assert dec["assignee"] is None
    assert dec["deadline"]["onTimeout"] == "fail"
    assert [o["value"] for o in dec["answer"]["options"]] == ["approve", "send_replacement", "reject"]

    collect_sse_until(
        sse,
        {
            "created": lambda e: ev_type(e) == "decision.created"
            and (ev_payload(e).get("decision") or {}).get("id") == req_id,
            "wc": lambda e: ev_type(e) == "waiting.count" and int(ev_payload(e).get("team", 0)) >= 1,
        },
        timeout_s=10.0,
        min_cursor=c0,
    )

    _, topic_res2 = set_sse_topics(ctx.client, cid, ["decisions:team", "waiting-count", f"run:{run_id}"])
    c1 = topic_res2.assert_live_cursor()

    sub_data, _ = submit_decision(
        ctx.client,
        wf_id=wf_id,
        run_id=run_id,
        req_id=req_id,
        payload={"decision": "send_replacement"},
        note="Approved in T3-22",
    )
    assert sub_data["decision"]["answered"]["label"] == "Send replacement"
    assert sub_data["decision"]["answered"]["note"] == "Approved in T3-22"

    collect_sse_until(
        sse,
        {
            "answered": lambda e: ev_type(e) == "decision.answered"
            and (ev_payload(e).get("decision") or {}).get("id") == req_id,
            "wc_after": lambda e: ev_type(e) == "waiting.count",
            "run_changed": lambda e: ev_type(e) == "run.changed"
            and (ev_payload(e).get("run") or {}).get("id") == run_id,
        },
        timeout_s=10.0,
        min_cursor=c1,
    )
    poll_instance_status(ctx.client, run_id, "completed")


@test(
    id="T3-23",
    tier=3,
    feature="T3",
    description="Duplicate submit returns 409 INPUT_ALREADY_ANSWERED (error==code) and submit-batch partitions mixed outcomes [F07, F22, F23, F24]",
)
def test_t3_23_duplicate_submit_and_submit_batch_partition(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, r_done, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-t323-{uid()}",
        source=build_template_d1_choice_decision_source(
            f"wf-t323-{uid()}", action_key="t323_c"
        ),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-323A", "amount": 25},
        wait_for_status="suspended",
    )
    req_done, _ = get_decision_for_run(ctx.client, r_done)
    submit_decision(ctx.client, wf_id=wf_id, run_id=r_done, req_id=req_done, payload={"decision": "approve"})

    dup = ctx.client.post(
        ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{r_done}/actions/{req_done}/submit"),
        json_body={
            "operationId": str(uuid.uuid4()),
            "requestId": req_done,
            "payload": {"decision": "reject"},
        },
    )
    dup.assert_error_shape(
        409, expected_code="INPUT_ALREADY_ANSWERED", enveloped=True, check_both_error_and_code=True
    )

    r_open, _ = execute_workflow(ctx, ctx.client, wf_id, inputs_data={"orderId": "ORD-323B", "amount": 35})
    req_open, _ = get_decision_for_run(ctx.client, r_open)

    _, _, r_form, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-t323f-{uid()}",
        source=build_template_d2_form_decision_source(f"wf-t323f-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-323F", "amount": 45},
        wait_for_status="suspended",
    )
    req_form, _ = get_decision_for_run(ctx.client, r_form)

    batch = ctx.client.post(
        ctx.client.runtime_path("/operations/requests/submit-batch"),
        json_body={
            "operationId": str(uuid.uuid4()),
            "answers": [
                {"decisionId": req_open, "value": "approve"},
                {"decisionId": req_done, "value": "reject"},
                {"decisionId": req_form, "value": "approve"},
            ],
            "note": "Batch T3-23",
        },
    ).assert_envelope_ok(200)
    assert [d["id"] for d in batch["answered"]] == [req_open]
    assert [d["id"] for d in batch["alreadyAnswered"]] == [req_done]
    assert [i["decisionId"] for i in batch["invalid"]] == [req_form]

    got_open = ctx.client.get(ctx.client.runtime_path(f"/operations/requests/{req_open}")).assert_envelope_ok(200)
    assert got_open["status"] == "answered" and got_open["answered"]["note"] == "Batch T3-23"


@test(
    id="T3-24",
    tier=3,
    feature="T3",
    description="POST .../stop on waiting run cancels open decision, removes it from queues/open query, and emits SSE [F20, F22, F23, F24, F25]",
)
def test_t3_24_stop_waiting_run_cancels_decision_and_emits_sse(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    sse, cid, _ = open_sse(ctx)
    set_sse_topics(ctx.client, cid, ["decisions:team", "waiting-count"])

    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-t324-{uid()}",
        source=build_template_d1_choice_decision_source(
            f"wf-t324-{uid()}", action_key="t324_key"
        ),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-T324", "amount": 50},
        wait_for_status="suspended",
    )
    req_id, _ = get_decision_for_run(ctx.client, run_id)
    wc_before = collect_sse_until(
        sse,
        {"wc": lambda e: ev_type(e) == "waiting.count" and int(ev_payload(e).get("team", 0)) >= 1},
        timeout_s=10.0,
    )["wc"]
    team_before = int(ev_payload(wc_before)["team"])

    _, topic_res = set_sse_topics(ctx.client, cid, ["decisions:team", "waiting-count", f"run:{run_id}"])
    c0 = topic_res.assert_live_cursor()

    ctx.client.post(ctx.client.runtime_path(f"/workflows/instances/{run_id}/stop"), json_body={}).assert_envelope_ok(200)
    poll_instance_status(ctx.client, run_id, "cancelled")

    collect_sse_until(
        sse,
        {
            "dec_ans": lambda e: ev_type(e) == "decision.answered"
            and (ev_payload(e).get("decision") or {}).get("id") == req_id,
            "wc_dec": lambda e: ev_type(e) == "waiting.count"
            and int(ev_payload(e).get("team", 999999)) < team_before,
            "run_stop": lambda e: ev_type(e) == "run.changed"
            and (ev_payload(e).get("run") or {}).get("id") == run_id
            and (ev_payload(e).get("run") or {}).get("status") == "cancelled",
        },
        timeout_s=10.0,
        min_cursor=c0,
    )

    q_items = ctx.client.get(ctx.client.runtime_path("/operations/queues"), query={"for": "team"}).assert_envelope_ok(200)["items"]
    assert not any(q.get("workflowId") == wf_id for q in q_items)
    open_q = ctx.client.post(
        ctx.client.runtime_path("/operations/requests/query"),
        json_body={"for": "team", "status": "open"},
    ).assert_envelope_ok(200)["items"]
    assert not any(d.get("id") == req_id for d in open_q)


@test(
    id="T3-25",
    tier=3,
    feature="T3",
    description="Uniform dual error==code and non-empty message across connections, OBM schemas, and decision submit [F03, F14, F15, F24]",
)
def test_t3_25_uniform_errors_across_connections_schemas_and_submit(ctx: TestContext) -> None:
    dup_title = f"Dup-T325-{uid()}"
    create_sealed_stripe_connection(ctx, title=dup_title)
    ctx.client.post(
        ctx.client.runtime_path("/connections/offer"),
        json_body={
            "title": dup_title,
            "integrationId": "stripe_api_key",
            "connectionParameters": {"secret_key": {"$entered": True}},
        },
    ).assert_error_shape(409, expected_code="duplicate_title", enveloped=False, check_both_error_and_code=True)

    ctx.client.get(
        ctx.client.runtime_path(f"/object-model/schemas/{uuid.uuid4()}")
    ).assert_error_shape(404, expected_code="not_found", enveloped=False, check_both_error_and_code=True)

    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-t325-{uid()}",
        source=build_template_d1_choice_decision_source(f"wf-t325-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-325", "amount": 10},
        wait_for_status="suspended",
    )
    req_id, _ = get_decision_for_run(ctx.client, run_id)

    ctx.client.post(
        ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/actions/{req_id}/submit"),
        json_body={
            "operationId": str(uuid.uuid4()),
            "requestId": req_id,
            "payload": {"decision": "approve"},
            "note": "n" * 2001,
        },
    ).assert_error_shape(
        (400, 422), expected_code="INPUT_INVALID_REQUEST", enveloped=True, check_both_error_and_code=True
    )


@test(
    id="T3-26",
    tier=3,
    feature="T3",
    description="Cross-dimension cut SSE fan-out deduplicates workflow.changed and run.started per client [F09, F16, F25]",
)
def test_t3_26_cross_dimension_cut_sse_fanout_dedup(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    tags = [setup.tag_space_id] if setup.tag_space_id else []

    t_c_child = f"contents:{setup.child_space_id}"
    t_c_deep = f"contents-deep:{setup.top_space_id}"
    t_a_deep = f"activity:{setup.primary_space_id}"
    topics = [t_c_child, t_c_deep, t_a_deep]
    if setup.tag_space_id:
        topics.append(f"contents-deep:{setup.top_space_id}~{setup.tag_space_id}")
        topics.append(f"activity:{setup.top_space_id}~{setup.tag_space_id}")

    sse, cid, _ = open_sse(ctx)
    _, topic_res = set_sse_topics(ctx.client, cid, topics)
    c0 = topic_res.assert_live_cursor()

    wf_name = f"wf-t326-{uid()}"
    wf = create_workflow(ctx, ctx.client, name=wf_name, space_id=setup.child_space_id, tags=tags)
    wf_id = str(wf["id"])
    wf_ev = collect_sse_until(
        sse,
        {
            "wf": lambda e: ev_type(e) == "workflow.changed"
            and (ev_payload(e).get("workflow") or {}).get("id") == wf_id
        },
        timeout_s=10.0,
        min_cursor=c0,
    )["wf"]
    assert t_c_child in ev_topics(wf_ev) and t_c_deep in ev_topics(wf_ev)
    if setup.tag_space_id:
        assert f"contents-deep:{setup.top_space_id}~{setup.tag_space_id}" in ev_topics(wf_ev)

    update_and_compile_workflow(ctx.client, wf_id, build_finish_source(wf_name))
    run_id, _ = execute_workflow(ctx, ctx.client, wf_id)
    run_ev = collect_sse_until(
        sse,
        {
            "run": lambda e: ev_type(e) == "run.started"
            and (ev_payload(e).get("run") or {}).get("id") == run_id
        },
        timeout_s=10.0,
        min_cursor=c0,
    )["run"]
    assert t_a_deep in ev_topics(run_ev)
    if setup.tag_space_id:
        assert f"activity:{setup.top_space_id}~{setup.tag_space_id}" in ev_topics(run_ev)

    # Confirm no duplicate second run.started frame for the same run
    try:
        dup = sse.wait_for_event(
            lambda e: ev_type(e) == "run.started" and (ev_payload(e).get("run") or {}).get("id") == run_id,
            timeout=1.0,
        )
        raise AssertionError(f"Expected single deduplicated run.started frame, got second: {dup!r}")
    except TimeoutError:
        pass


@test(
    id="T3-27",
    tier=3,
    feature="T3",
    description="Tenant-prefixed CORS & monotonic Live-Cursor across executions, decision lookup, and run retry [F01, F02, F18, F21, F23]",
)
def test_t3_27_tenant_prefixed_cors_executions_lookup_and_retry(ctx: TestContext) -> None:
    origin = ctx.config.origin or "http://localhost:3000"
    setup = ensure_org_dimensions_and_spaces(ctx)

    # Decision lookup via tenant-prefixed CORS
    _, _, w_run, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-t327d-{uid()}",
        source=build_template_d1_choice_decision_source(f"wf-t327d-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-327", "amount": 20},
        wait_for_status="suspended",
    )
    req_id, _ = get_decision_for_run(ctx.client, w_run)

    ex_res = ctx.client.get(
        ctx.client.runtime_path("/executions", tenant_prefix=True),
        query={"view": "summary", "spaceId": setup.primary_space_id},
        headers={"Origin": origin},
    )
    ex_res.assert_page_shape()
    c1 = ex_res.assert_live_cursor()
    ex_res.assert_cors_exposed(expected_origin=origin, require_expose_headers=("live-cursor",))

    dec_res = ctx.client.get(
        ctx.client.runtime_path(f"/operations/requests/{req_id}", tenant_prefix=True),
        headers={"Origin": origin},
    )
    dec_res.assert_envelope_ok(200)
    c2 = dec_res.assert_live_cursor(previous_cursor=c1)
    dec_res.assert_cors_exposed(expected_origin=origin, require_expose_headers=("live-cursor",))

    # Retry via tenant-prefixed CORS
    srv = LocalStepServer(fail_step2=True).start(ctx)
    _, _, f_run, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-t327r-{uid()}",
        source=build_template_c_retry_step2_source(f"wf-t327r-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"step1Url": srv.url("/step1"), "step2Url": srv.url("/step2")},
        wait_for_status="failed",
    )
    srv.fail_step2 = False
    ret_res = ctx.client.post(
        ctx.client.runtime_path(f"/workflows/instances/{f_run}/retry", tenant_prefix=True),
        json_body={"fromStep": 2},
        headers={"Origin": origin},
    )
    ret_data = ret_res.assert_envelope_ok(202)
    ret_res.assert_live_cursor(previous_cursor=c2)
    ret_res.assert_cors_exposed(expected_origin=origin, require_expose_headers=("live-cursor",))
    assert ret_data["status"] == "retrying"
    poll_instance_status(ctx.client, f_run, "completed")


@test(
    id="T3-28",
    tier=3,
    feature="T3",
    description="MCP create_workflow flips ai-tool to connected and registers workflow in GET /workflows?view=summary [F11, F12, F16]",
)
def test_t3_28_mcp_create_workflow_connects_ai_tool_and_lists_summary(ctx: TestContext) -> None:
    if not is_mcp_enabled(ctx.client):
        ctx.client.put(
            ctx.client.onboarding_path("/ai-tool"),
            json_body={"tool": "claude"},
        ).assert_error_shape(
            403, expected_code="ENTITLEMENT_REQUIRED", enveloped=False, check_both_error_and_code=False
        )
        return

    before = ctx.client.get(ctx.client.onboarding_path("/ai-tool")).assert_envelope_ok(200)
    target_tool = "gemini" if before.get("tool") == "claude" else "claude"
    ctx.client.put(ctx.client.onboarding_path("/ai-tool"), json_body={"tool": target_tool}).assert_envelope_ok(200)

    init = mcp_initialize(ctx.client, tenant_prefix=True)
    init.assert_status(200)
    sess = init.header("mcp-session-id")
    assert sess
    mcp_call(ctx.client, sess, {"jsonrpc": "2.0", "method": "notifications/initialized"}).assert_status((200, 202, 204))

    wf_name = f"mcp-wf-t328-{uid()}"
    call_res = mcp_call(
        ctx.client,
        sess,
        {
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "create_workflow",
                "arguments": {"name": wf_name, "description": "Created via MCP in T3-28"},
            },
        },
    )
    call_res.assert_status(200)
    parsed = parse_mcp_payload(call_res)
    assert not parsed.get("error") and not parsed.get("result", {}).get("isError"), f"MCP error: {parsed!r}"

    page = ctx.client.get(
        ctx.client.runtime_path("/workflows"),
        query={"view": "summary", "q": wf_name},
    ).assert_page_shape()
    matches = [w for w in page["content"] if w.get("name") == wf_name]
    assert len(matches) == 1, f"Expected MCP-created workflow {wf_name!r} in summary: {page['content']!r}"
    wf_id = str(matches[0]["id"])
    ctx.add_cleanup(lambda wid=wf_id: safe_delete_workflow(ctx.client, wid))

    ai_state = ctx.client.get(ctx.client.onboarding_path("/ai-tool")).assert_envelope_ok(200)
    assert ai_state["tool"] == target_tool and ai_state["status"] == "connected"
    sug = ctx.client.get(ctx.client.onboarding_path("/suggestions")).assert_envelope_ok(200)
    assert sug.get("aiTool") == target_tool


@test(
    id="T3-29",
    tier=3,
    feature="T3",
    description="Legacy attached HTTP trigger executes workflow in space+cut and updates executions, overview, and rollup [F09, F16, F17, F18]",
)
def test_t3_29_legacy_http_trigger_execution_across_space_cut_and_overviews(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    tags = [setup.tag_space_id] if setup.tag_space_id else []
    sp = create_child_space(ctx.client, name=f"t329-{uid()}", parent_id=setup.top_space_id, dimension_id=setup.dim0_id)
    sp_id = str(sp["id"])

    wf_name = f"wf-t329-{uid()}"
    wf = create_workflow(ctx, ctx.client, name=wf_name, space_id=sp_id, tags=tags)
    wf_id = str(wf["id"])
    update_and_compile_workflow(ctx.client, wf_id, build_finish_source(wf_name))

    trig = ctx.client.post(
        ctx.client.runtime_path("/triggers"),
        json_body={"workflow_id": wf_id, "trigger_type": "HTTP", "active": True},
    ).assert_envelope_ok(201)
    trig_id = str(trig["id"])
    ctx.add_cleanup(lambda tid=trig_id: ctx.client.delete(ctx.client.runtime_path(f"/triggers/{tid}")))

    ev_res = ctx.client.post(
        ctx.client.runtime_path(f"/events/http/{trig_id}/run", tenant_prefix=True),
        json_body={"event": "t329"},
        include_auth=False,
    )
    ev_res.assert_status(200)
    run_id = str(ev_res.json_body["instance_id"])
    ctx.add_cleanup(lambda rid=run_id: safe_stop_instance(ctx.client, rid))
    poll_instance_status(ctx.client, run_id, "completed")

    ex_q: dict[str, Any] = {"view": "summary", "spaceId": sp_id, "size": 50}
    ov_q: dict[str, Any] | None = {"cut": setup.tag_space_id} if setup.tag_space_id else None
    if setup.tag_space_id:
        ex_q["cut"] = setup.tag_space_id

    ex_page = ctx.client.get(ctx.client.runtime_path("/executions"), query=ex_q).assert_page_shape()
    assert any(r["id"] == run_id and r["status"] == "completed" for r in ex_page["content"])

    wf_ov = ctx.client.get(ctx.client.runtime_path(f"/workflows/{wf_id}/overview")).assert_envelope_ok(200)
    assert wf_ov["workflow"]["runsToday"] >= 1

    sp_ov = ctx.client.get(ctx.client.runtime_path(f"/spaces/{sp_id}/overview"), query=ov_q).assert_envelope_ok(200)
    assert sp_ov["rollup"]["runsToday"] >= 1

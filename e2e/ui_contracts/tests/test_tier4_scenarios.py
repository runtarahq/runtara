"""Tier 4 real-world multi-feature E2E scenarios (`T4-01`–`T4-13`)."""

from __future__ import annotations

import uuid
from typing import Any

from ui_contracts.runner import TestContext, test
from ui_contracts.tests._helpers_m4 import (
    LocalStepServer,
    assert_scope_denied,
    build_error_source,
    build_finish_source,
    build_template_b1_delay_source,
    build_template_c_retry_step2_source,
    build_template_d1_choice_decision_source,
    cleanup_invitations_by_emails,
    cleanup_pending_app_connections,
    collect_sse_until,
    create_child_space,
    create_compile_execute_workflow,
    create_obm_schema,
    create_pending_start,
    create_sealed_http_bearer_connection,
    create_sealed_stripe_connection,
    create_space,
    create_temp_schemas,
    create_workflow,
    ensure_org_dimensions_and_spaces,
    ev_cursor,
    ev_payload,
    ev_topics,
    ev_type,
    execute_workflow,
    get_decision_for_run,
    is_mcp_enabled,
    mcp_call,
    mcp_initialize,
    open_sse,
    poll_instance,
    poll_instance_status,
    require_readonly_client,
    safe_delete_invitation,
    safe_delete_workflow,
    safe_stop_instance,
    set_sse_topics,
    snapshot_and_restore_setup,
    snapshot_and_restore_workspace,
    submit_decision,
    uid,
    unique_name,
    update_and_compile_workflow,
)


@test(
    id="T4-01",
    tier=4,
    feature="T4",
    description="Full First-Time Onboarding Journey: setup, company sync, structure suggestion, organisation, staged invites, getting-started [F01, F03, F08, F09, F10, F11]",
)
def test_t4_01_full_first_time_onboarding_journey(ctx: TestContext) -> None:
    snapshot_and_restore_workspace(ctx)
    snapshot_and_restore_setup(ctx)

    setup_res = ctx.client.get(ctx.client.onboarding_path("/setup"))
    setup_res.assert_live_cursor()
    setup_data = setup_res.assert_envelope_ok(200)
    for key in ("page", "areas", "somethingElse", "company", "structure", "invitations", "finished"):
        assert key in setup_data, f"SetupState missing {key!r}"

    co_name = unique_name("OnboardCo")[:60]
    patch_res = ctx.client.patch(
        ctx.client.onboarding_path("/setup"),
        json_body={
            "page": 3,
            "areas": ["orders", "approvals"],
            "somethingElse": "ERP",
            "company": {"name": co_name, "description": "Onboarded T4-01"},
        },
    )
    patch_res.assert_live_cursor()
    patched = patch_res.assert_envelope_ok(200)
    assert patched["company"]["name"] == co_name

    ws = ctx.client.get(ctx.client.runtime_path("/workspace")).assert_envelope_ok(200)
    top_space_id = str(ws["topSpaceId"])
    assert ws["name"] == co_name
    spaces_pre = ctx.client.get(ctx.client.runtime_path("/spaces")).assert_envelope_ok(200)
    top_space = next(s for s in spaces_pre["spaces"] if s["id"] == top_space_id)
    assert top_space["name"] == co_name

    sug_res = ctx.client.get(ctx.client.onboarding_path("/structures/team_region/suggestion"))
    sug_res.assert_live_cursor()
    sug = sug_res.assert_envelope_ok(200)
    assert len(sug["dimensions"]) == 2

    if not spaces_pre["dimensions"]:
        org_res = ctx.client.post(
            ctx.client.onboarding_path("/organisation"),
            json_body={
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
            },
        )
        org_res.assert_live_cursor()
        org = org_res.assert_envelope_ok(201)
        assert len(org["dimensions"]) == 2
        assert len(org["spaces"]) >= 4
    else:
        assert len(spaces_pre["dimensions"]) == 2
        ctx.client.post(
            ctx.client.onboarding_path("/organisation"),
            json_body={"structure": "clean", "dimensions": []},
        ).assert_error_shape(409, expected_code="already_organised", enveloped=True)

    staged_email = f"{unique_name('t401-inv')}@example.com".lower()
    cleanup_invitations_by_emails(ctx, [staged_email])
    ctx.client.patch(
        ctx.client.onboarding_path("/setup"),
        json_body={
            "invitations": [{"email": staged_email, "role": "member", "spaceId": top_space_id}]
        },
    ).assert_envelope_ok(200)

    fin_res = ctx.client.post(ctx.client.onboarding_path("/setup/finish"), json_body={})
    fin_res.assert_live_cursor()
    fin = fin_res.assert_envelope_ok(200)
    assert fin["finished"] is True
    assert fin["invited"] >= 1
    assert fin["invitations"] == []

    people = ctx.client.get(ctx.client.runtime_path("/people")).assert_status(200).json_body
    assert any(i["email"] == staged_email for i in people.get("invitations", []))

    spaces_post = ctx.client.get(ctx.client.runtime_path("/spaces")).assert_envelope_ok(200)
    assert len(spaces_post["dimensions"]) == 2
    ws_post = ctx.client.get(ctx.client.runtime_path("/workspace")).assert_envelope_ok(200)
    assert ws_post["name"] == co_name

    gs_res = ctx.client.get(ctx.client.onboarding_path("/getting-started"))
    gs_res.assert_live_cursor()
    gs = gs_res.assert_envelope_ok(200)
    assert "dismissed" in gs and isinstance(gs.get("items"), list)

    dis_res = ctx.client.post(ctx.client.onboarding_path("/getting-started/dismiss"), json_body={})
    dis_res.assert_live_cursor()
    dis = dis_res.assert_envelope_ok(200)
    assert dis["dismissed"] is True


@test(
    id="T4-02",
    tier=4,
    feature="T4",
    description="AI Tool Onboarding & Live MCP Connection: waiting -> /mcp/{tenant} initialize -> onboarding.ai_tool.connected SSE [F01, F03, F12, F25]",
)
def test_t4_02_ai_tool_onboarding_and_live_mcp_connection(ctx: TestContext) -> None:
    if not is_mcp_enabled(ctx.client):
        deny_res = ctx.client.put(
            ctx.client.onboarding_path("/ai-tool"),
            json_body={"tool": "claude"},
        )
        deny_body = deny_res.assert_error_shape(
            403, expected_code="ENTITLEMENT_REQUIRED", enveloped=False, check_both_error_and_code=False
        )
        assert deny_body.get("feature") == "mcp"
        return

    before_res = ctx.client.get(ctx.client.onboarding_path("/ai-tool"))
    before_res.assert_live_cursor()
    before = before_res.assert_envelope_ok(200)
    assert isinstance(before.get("mcpAddress"), str) and before["mcpAddress"]
    assert before["status"] in ("none", "waiting", "connected")

    target_tool = "mistral" if before.get("tool") == "claude" else "claude"
    put_res = ctx.client.put(
        ctx.client.onboarding_path("/ai-tool"),
        json_body={"tool": target_tool},
    )
    put_res.assert_live_cursor()
    put_data = put_res.assert_envelope_ok(200)
    assert put_data["tool"] == target_tool
    assert put_data["status"] == "suspended"

    sse, cid, _ = open_sse(ctx)
    _, topic_res = set_sse_topics(ctx.client, cid, ["onboarding:ai-tool"])
    c0 = topic_res.assert_live_cursor()

    mcp_res = mcp_initialize(ctx.client, tenant_prefix=True)
    mcp_res.assert_status(200)
    sess_id = mcp_res.header("mcp-session-id")
    assert sess_id, "Expected Mcp-Session-Id header on MCP initialize"
    mcp_call(ctx.client, sess_id, {"jsonrpc": "2.0", "method": "notifications/initialized"}).assert_status(
        (200, 202, 204)
    )
    mcp_call(ctx.client, sess_id, {"jsonrpc": "2.0", "id": 2, "method": "tools/list"}).assert_status(200)

    ev = collect_sse_until(
        sse,
        {
            "connected": lambda e: ev_type(e) == "onboarding.ai_tool.connected"
            and (ev_payload(e).get("state") or {}).get("tool") == target_tool
        },
        timeout_s=10.0,
        min_cursor=c0,
    )["connected"]
    assert ev_cursor(ev) > c0
    assert "onboarding:ai-tool" in ev_topics(ev)
    state = ev_payload(ev)["state"]
    assert state["tool"] == target_tool
    assert state["status"] == "connected"
    assert isinstance(state.get("connectedAt"), str) and state["connectedAt"]

    after = ctx.client.get(ctx.client.onboarding_path("/ai-tool")).assert_envelope_ok(200)
    assert after["status"] == "connected"
    assert after["tool"] == target_tool
    assert after["connectedAt"] == state["connectedAt"]


@test(
    id="T4-03",
    tier=4,
    feature="T4",
    description="New Workflow from Real HTTP Trigger Capture: pending start -> unauthenticated HTTP event -> start.received -> workflow.changed [F01, F03, F16, F17, F25]",
)
def test_t4_03_new_workflow_from_real_http_trigger_capture(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    tags = [setup.tag_space_id] if setup.tag_space_id else []
    trig_id, start, _ = create_pending_start(
        ctx,
        space_id=setup.primary_space_id,
        tags=tags,
        source="request",
        name=f"Orders-{uid()}",
    )
    assert start["status"] == "listening"
    assert start["valueAction"] == "copy"

    sse, cid, _ = open_sse(ctx)
    _, topic_res = set_sse_topics(
        ctx.client,
        cid,
        [f"start:{trig_id}", f"contents:{setup.primary_space_id}", f"contents-deep:{setup.primary_space_id}"],
    )
    c0 = topic_res.assert_live_cursor()

    ev_post = ctx.client.post(
        ctx.client.runtime_path(f"/events/http/{trig_id}/orders", tenant_prefix=True),
        json_body={"orderId": "ORD-T403", "total": 149},
        include_auth=False,
    )
    ev_post.assert_status((200, 202))

    s_ev = collect_sse_until(
        sse,
        {
            "start_received": lambda e: ev_type(e) == "start.received"
            and (ev_payload(e).get("start") or {}).get("id") == trig_id
        },
        timeout_s=10.0,
        min_cursor=c0,
    )["start_received"]
    assert ev_cursor(s_ev) > c0
    assert f"start:{trig_id}" in ev_topics(s_ev)
    s_data = ev_payload(s_ev)["start"]
    assert s_data["status"] == "received"
    assert s_data["receivedVia"] == "real"
    assert s_data["payload"]["orderId"] == "ORD-T403"

    wf_name = f"OrdersT403-{uid()}"
    wf_res = ctx.client.post(
        ctx.client.runtime_path(f"/triggers/{trig_id}/workflow", tenant_prefix=True),
        json_body={"name": wf_name, "open": True},
    )
    wf_res.assert_live_cursor()
    created = wf_res.assert_envelope_ok(201)
    wf_summary = created["workflow"]
    wf_id = str(wf_summary["id"])
    run_id = str(created["runId"])
    ctx.add_cleanup(lambda: safe_delete_workflow(ctx.client, wf_id))
    ctx.add_cleanup(lambda: safe_stop_instance(ctx.client, run_id))

    assert wf_summary["spaceId"] == setup.primary_space_id
    assert wf_summary["start"]["id"] == trig_id
    assert run_id

    wf_ev = collect_sse_until(
        sse,
        {
            "wf_changed": lambda e: ev_type(e) == "workflow.changed"
            and (ev_payload(e).get("workflow") or {}).get("id") == wf_id
        },
        timeout_s=10.0,
        min_cursor=c0,
    )["wf_changed"]
    assert any(
        t in ev_topics(wf_ev)
        for t in (f"contents:{setup.primary_space_id}", f"contents-deep:{setup.primary_space_id}")
    )

    list_page = ctx.client.get(
        ctx.client.runtime_path("/workflows"),
        query={"view": "summary", "spaceId": setup.primary_space_id, "q": wf_name},
    ).assert_page_shape()
    item = next(w for w in list_page["content"] if w["id"] == wf_id)
    assert item["samplesReceived"] >= 1


@test(
    id="T4-04",
    tier=4,
    feature="T4",
    description="New Workflow from Sample Injection & App Trigger Connection: PENDING_CONFIRMATION -> needsConnection -> sealed Stripe -> null [F14, F16, F17, F25]",
)
def test_t4_04_new_workflow_from_sample_and_app_trigger_connection(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    sse, cid, _ = open_sse(ctx)
    _, topic_res = set_sse_topics(
        ctx.client,
        cid,
        [f"contents:{setup.primary_space_id}", f"rollup:{setup.primary_space_id}"],
    )
    c0 = topic_res.assert_live_cursor()

    trig_id, start, _ = create_pending_start(
        ctx,
        space_id=setup.primary_space_id,
        source="app",
        app="Stripe",
        name=f"Stripe-{uid()}",
    )
    assert start["valueAction"] == "connect"

    pending_ids = cleanup_pending_app_connections(ctx, setup.primary_space_id)
    assert pending_ids, f"Expected PENDING_CONFIRMATION connection in {setup.primary_space_id}"

    ctx.client.post(ctx.client.runtime_path(f"/triggers/{trig_id}/sample"), json_body={}).assert_status(202)
    wf_name = f"StripeT404-{uid()}"
    created = ctx.client.post(
        ctx.client.runtime_path(f"/triggers/{trig_id}/workflow"),
        json_body={"name": wf_name, "open": True},
    ).assert_envelope_ok(201)
    wf_id = str(created["workflow"]["id"])
    run_id = str(created["runId"])
    ctx.add_cleanup(lambda: safe_delete_workflow(ctx.client, wf_id))
    ctx.add_cleanup(lambda: safe_stop_instance(ctx.client, run_id))
    assert isinstance(created["workflow"]["needsConnection"], str) and created["workflow"]["needsConnection"]

    conn_id, _ = create_sealed_stripe_connection(ctx, space_id=setup.primary_space_id)
    conn_ev = collect_sse_until(
        sse,
        {
            "conn": lambda e: ev_type(e) == "connection.changed"
            and (ev_payload(e).get("connection") or {}).get("id") == conn_id
        },
        timeout_s=10.0,
        min_cursor=c0,
    )["conn"]
    assert ev_payload(conn_ev)["connection"]["status"] == "ACTIVE"

    ov = ctx.client.get(ctx.client.runtime_path(f"/workflows/{wf_id}/overview")).assert_envelope_ok(200)
    assert ov["workflow"]["needsConnection"] is None


@test(
    id="T4-05",
    tier=4,
    feature="T4",
    description="Matrix Space Cuts, Grouping & Rollup Consistency: 2-dim cuts, groups?by=, rollup parity, ancestor/cut SSE fan-out [F09, F14, F15, F16, F18, F25]",
)
def test_t4_05_matrix_space_cuts_grouping_and_rollup_consistency(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    assert setup.dim1_id and setup.tag_space_id
    create_child_space(
        ctx.client,
        name=f"altreg-{uid()}",
        parent_id=setup.top_space_id,
        dimension_id=setup.dim1_id,
    )

    sse, cid, _ = open_sse(ctx)
    _, topic_res = set_sse_topics(
        ctx.client,
        cid,
        [
            f"rollup:{setup.top_space_id}",
            f"rollup:{setup.primary_space_id}",
            f"rollup:{setup.child_space_id}",
            f"rollup:{setup.primary_space_id}~{setup.tag_space_id}",
            f"contents-deep:{setup.primary_space_id}~{setup.tag_space_id}",
        ],
    )
    c0 = topic_res.assert_live_cursor()

    tags = [setup.tag_space_id]
    wf_tagged_id, _, _, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-cut-in-{uid()}",
        source=build_finish_source(f"wf-cut-in-{uid()}"),
        space_id=setup.child_space_id,
        tags=tags,
        wait_for_status="completed",
    )
    conn_id, _ = create_sealed_http_bearer_connection(
        ctx, space_id=setup.child_space_id, tags=tags
    )
    schema_id, _ = create_obm_schema(
        ctx, ctx.client, space_id=setup.child_space_id, tags=tags
    )
    wf_untagged = create_workflow(
        ctx, ctx.client, name=f"wf-cut-none-{uid()}", space_id=setup.primary_space_id, tags=[]
    )
    wf_untagged_id = str(wf_untagged["id"])

    ov_res = ctx.client.get(
        ctx.client.runtime_path(f"/spaces/{setup.primary_space_id}/overview"),
        query={"cut": setup.tag_space_id},
    )
    ov_res.assert_live_cursor()
    ov = ov_res.assert_envelope_ok(200)
    assert ov["scope"]["spaceId"] == setup.primary_space_id
    assert ov["scope"].get("cut") == setup.tag_space_id
    assert ov["children"] == []
    assert ov["rollup"]["spaces"] == 0
    assert ov["rollup"]["workflows"] >= 1
    assert ov["rollup"]["connections"] >= 1
    assert ov["rollup"]["tables"] >= 1
    assert ov["rollup"]["runsToday"] >= 1
    assert any(w["id"] == wf_tagged_id for w in ov["workflows"])
    assert not any(w["id"] == wf_untagged_id for w in ov["workflows"])
    assert any(c["id"] == conn_id for c in ov["connections"])
    assert any(t["id"] == schema_id for t in ov["tables"])

    grp_res = ctx.client.get(
        ctx.client.runtime_path(f"/spaces/{setup.primary_space_id}/groups"),
        query={"by": setup.dim1_id},
    )
    grp_res.assert_live_cursor()
    grp = grp_res.assert_envelope_ok(200)
    assert grp["dimension"]["id"] == setup.dim1_id
    assert grp["rows"][-1]["value"] is None
    assert grp["rows"][-1]["rollup"]["workflows"] >= 1
    tag_row = next(
        (r for r in grp["rows"] if (r.get("value") or {}).get("id") == setup.tag_space_id),
        None,
    )
    assert tag_row is not None
    assert tag_row["rollup"] == ov["rollup"]

    ro = ctx.client.get(
        ctx.client.runtime_path(f"/spaces/{setup.primary_space_id}/rollup"),
        query={"cut": setup.tag_space_id},
    ).assert_envelope_ok(200)
    assert ro["self"] == ov["rollup"]

    def _is_rollup_for(ev: Any, space_id: str, cut: str | None = None) -> bool:
        if ev_type(ev) != "rollup.changed":
            return False
        sc = (ev_payload(ev).get("rollup") or {}).get("scope") or {}
        if sc.get("spaceId") != space_id:
            return False
        if cut is None:
            return sc.get("cut") in (None, "")
        return sc.get("cut") == cut

    collect_sse_until(
        sse,
        {
            "r_child": lambda e: _is_rollup_for(e, setup.child_space_id),
            "r_primary": lambda e: _is_rollup_for(e, setup.primary_space_id),
            "r_top": lambda e: _is_rollup_for(e, setup.top_space_id),
            "r_cut": lambda e: _is_rollup_for(e, setup.primary_space_id, setup.tag_space_id),
        },
        timeout_s=12.0,
        min_cursor=c0,
    )


@test(
    id="T4-06",
    tier=4,
    feature="T4",
    description="Table Auto-Grouping Heuristic & Atomic Move: 20 tables -> suggestion -> apply -> SSE -> dismiss [F09, F13, F15, F25]",
)
def test_t4_06_table_auto_grouping_heuristic_and_atomic_move(ctx: TestContext) -> None:
    ensure_org_dimensions_and_spaces(ctx)
    sp_apply = create_space(ctx.client, unique_name("t406-apply"))
    sp_dismiss = create_space(ctx.client, unique_name("t406-dismiss"))
    sp_apply_id = str(sp_apply["id"])
    sp_dismiss_id = str(sp_dismiss["id"])

    sse, cid, _ = open_sse(ctx)
    _, topic_res = set_sse_topics(
        ctx.client,
        cid,
        [f"contents:{sp_apply_id}", f"contents-deep:{sp_apply_id}", f"rollup:{sp_apply_id}"],
    )
    c0 = topic_res.assert_live_cursor()

    create_temp_schemas(ctx, sp_apply_id, [("orders", 10), ("billing", 10)])
    sug = ctx.client.get(ctx.client.runtime_path(f"/spaces/{sp_apply_id}/grouping-suggestion")).assert_envelope_ok(200)
    assert sug is not None and sug["kind"] == "tables" and sug["directCount"] == 20 and len(sug["groups"]) >= 1

    apply_groups = [{"name": g["name"], "tableIds": [t["id"] for t in g["tables"]]} for g in sug["groups"]]
    app_res = ctx.client.post(
        ctx.client.runtime_path(f"/spaces/{sp_apply_id}/grouping:apply"),
        json_body={"groups": apply_groups},
    )
    app_res.assert_live_cursor()
    applied = app_res.assert_envelope_ok(200)
    assert applied["moved"] == 20
    assert len(applied["spaces"]) == len(apply_groups)

    collect_sse_until(
        sse,
        {
            "space_created": lambda e: ev_type(e) == "space.created"
            and (ev_payload(e).get("space") or {}).get("parentId") == sp_apply_id,
            "table_changed": lambda e: ev_type(e) == "table.changed",
            "rollup_changed": lambda e: ev_type(e) == "rollup.changed"
            and (ev_payload(e).get("rollup") or {}).get("scope", {}).get("spaceId") == sp_apply_id,
        },
        timeout_s=12.0,
        min_cursor=c0,
    )

    assert (
        ctx.client.get(ctx.client.runtime_path(f"/spaces/{sp_apply_id}/grouping-suggestion")).assert_envelope_ok(200)
        is None
    )
    shallow = ctx.client.get(
        ctx.client.runtime_path("/object-model/schemas"),
        query={"view": "summary", "spaceId": sp_apply_id, "deep": False, "size": 50},
    ).assert_page_shape()
    assert shallow["totalElements"] == 0
    deep = ctx.client.get(
        ctx.client.runtime_path("/object-model/schemas"),
        query={"view": "summary", "spaceId": sp_apply_id, "deep": True, "size": 50},
    ).assert_page_shape()
    assert deep["totalElements"] == 20
    assert all(t["spacePath"] for t in deep["content"])

    create_temp_schemas(ctx, sp_dismiss_id, [("inv", 10), ("ship", 10)])
    assert (
        ctx.client.get(ctx.client.runtime_path(f"/spaces/{sp_dismiss_id}/grouping-suggestion")).assert_envelope_ok(200)
        is not None
    )
    ctx.client.post(ctx.client.runtime_path(f"/spaces/{sp_dismiss_id}/grouping:dismiss"), json_body={}).assert_status(204)
    assert (
        ctx.client.get(ctx.client.runtime_path(f"/spaces/{sp_dismiss_id}/grouping-suggestion")).assert_envelope_ok(200)
        is None
    )


@test(
    id="T4-07",
    tier=4,
    feature="T4",
    description="Human-in-the-Loop Decision Inbox & Batch Resolution: team queues, query, lookup, submit, submit-batch, SSE [F05, F06, F07, F22, F23, F24, F25]",
)
def test_t4_07_human_in_the_loop_decision_inbox_warning_and_batch(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    sse, cid, _ = open_sse(ctx)
    _, topic_res = set_sse_topics(ctx.client, cid, ["decisions:me", "decisions:team", "waiting-count"])
    c0 = topic_res.assert_live_cursor()

    wf_me_id, _, run_me, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-t407me-{uid()}",
        source=build_template_d1_choice_decision_source(
            f"wf-t407me-{uid()}", action_key="t407_me"
        ),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-T407-ME", "amount": 1500},
        wait_for_status="suspended",
    )
    dec_me, _ = get_decision_for_run(ctx.client, run_me)
    # A Lisp `:action` has no assignee: every decision here waits on the team.

    phase1 = collect_sse_until(
        sse,
        {
            "dec_me": lambda e: ev_type(e) == "decision.created"
            and (ev_payload(e).get("decision") or {}).get("id") == dec_me,
            "wc": lambda e: ev_type(e) == "waiting.count" and int(ev_payload(e).get("team", 0)) >= 1,
        },
        timeout_s=10.0,
        min_cursor=c0,
    )
    assert "decisions:team" in ev_topics(phase1["dec_me"])

    wf_team_id, _, run_t1, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-t407tm-{uid()}",
        source=build_template_d1_choice_decision_source(
            f"wf-t407tm-{uid()}", action_key="t407_team"
        ),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-T407-T1", "amount": 200},
        wait_for_status="suspended",
    )
    dec_t1, _ = get_decision_for_run(ctx.client, run_t1)
    run_t2, _ = execute_workflow(
        ctx, ctx.client, wf_team_id, inputs_data={"orderId": "ORD-T407-T2", "amount": 400}
    )
    dec_t2, _ = get_decision_for_run(ctx.client, run_t2)

    q_me = ctx.client.get(ctx.client.runtime_path("/operations/queues"), query={"for": "me"}).assert_envelope_ok(200)["items"]
    assert not any(q["key"] == f"{wf_me_id}/t407_me" for q in q_me)

    q_team = ctx.client.get(ctx.client.runtime_path("/operations/queues"), query={"for": "team"}).assert_envelope_ok(200)["items"]
    me_entry = next(q for q in q_team if q["key"] == f"{wf_me_id}/t407_me")
    assert [a["label"] for a in me_entry["answers"]] == ["Approve", "Send replacement", "Reject"]
    team_entry = next(q for q in q_team if q["key"] == f"{wf_team_id}/t407_team")
    assert team_entry["open"] >= 2

    inbox = ctx.client.post(
        ctx.client.runtime_path("/operations/requests/query"),
        json_body={"for": "team", "status": "open"},
    ).assert_envelope_ok(200)
    assert any(d["id"] == dec_me for d in inbox["items"])
    assert inbox["counts"]["team"] >= 3

    detail = ctx.client.get(ctx.client.runtime_path(f"/operations/requests/{dec_me}")).assert_envelope_ok(200)
    assert detail["warning"] is None
    assert detail["assignee"] is None
    assert detail["deadline"]["onTimeout"] == "fail"
    assert detail["bulk"] is True

    _, topic_res2 = set_sse_topics(ctx.client, cid, ["decisions:me", "decisions:team", "waiting-count"])
    c1 = topic_res2.assert_live_cursor()

    sub_data, _ = submit_decision(
        ctx.client,
        wf_id=wf_me_id,
        run_id=run_me,
        req_id=dec_me,
        payload={"decision": "send_replacement"},
        note="T4-07 note",
    )
    assert sub_data["decision"]["answered"]["label"] == "Send replacement"
    assert sub_data["decision"]["answered"]["note"] == "T4-07 note"
    poll_instance_status(ctx.client, run_me, "completed")

    # Two more team decisions (t1, t2) opened since phase 1; answering dec_me leaves one of them.
    wc_before_me = int(ev_payload(phase1["wc"])["team"]) + 2
    collect_sse_until(
        sse,
        {
            "dec_ans": lambda e: ev_type(e) == "decision.answered"
            and (ev_payload(e).get("decision") or {}).get("id") == dec_me,
            "wc_dec": lambda e: ev_type(e) == "waiting.count"
            and ev_cursor(e) >= c1
            and int(ev_payload(e).get("team", 999999)) < wc_before_me,
        },
        timeout_s=10.0,
        min_cursor=c1,
    )

    batch = ctx.client.post(
        ctx.client.runtime_path("/operations/requests/submit-batch"),
        json_body={
            "operationId": str(uuid.uuid4()),
            "answers": [
                {"decisionId": dec_t1, "value": "approve"},
                {"decisionId": dec_me, "value": "reject"},
                {"decisionId": dec_t2, "value": "bogus"},
            ],
            "note": "Batch T4-07",
        },
    ).assert_envelope_ok(200)
    assert [d["id"] for d in batch["answered"]] == [dec_t1]
    assert batch["answered"][0]["answered"]["note"] == "Batch T4-07"
    assert [d["id"] for d in batch["alreadyAnswered"]] == [dec_me]
    assert [i["decisionId"] for i in batch["invalid"]] == [dec_t2]
    poll_instance_status(ctx.client, run_t1, "completed")


@test(
    id="T4-08",
    tier=4,
    feature="T4",
    description="Failed Run Inspection & Retry-from-Step Recovery: executions, summary, detail, ascending steps, retry, SSE [F18, F19, F21, F25]",
)
def test_t4_08_failed_run_inspection_and_retry_from_step_recovery(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    srv = LocalStepServer(fail_step2=True).start(ctx)
    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-t408-{uid()}",
        source=build_template_c_retry_step2_source(f"wf-t408-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"step1Url": srv.url("/step1"), "step2Url": srv.url("/step2")},
        wait_for_status="failed",
    )
    assert srv.step1_hits == 1 and srv.step2_hits == 1

    fail_page = ctx.client.get(
        ctx.client.runtime_path("/executions"),
        query={"view": "summary", "spaceId": setup.primary_space_id, "workflowId": wf_id, "show": "failed"},
    ).assert_page_shape()
    assert any(r["id"] == run_id for r in fail_page["content"])

    sum_fail = ctx.client.post(
        ctx.client.runtime_path("/executions/summary"),
        json_body={"spaceId": setup.primary_space_id, "workflowId": wf_id, "range": "today"},
    ).assert_envelope_ok(200)
    assert sum_fail["total"] == 1 and sum_fail["byDisplayStatus"]["failed"] == 1

    detail = ctx.client.get(ctx.client.runtime_path(f"/workflows/instances/{run_id}")).assert_envelope_ok(200)
    assert detail["failedStep"] == 2
    assert detail["inputs"]["data"]["step1Url"] == srv.url("/step1")

    steps_fail = ctx.client.get(
        ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/steps")
    ).assert_envelope_ok(200)["steps"]
    assert [s["number"] for s in steps_fail] == [1, 2, 3]
    assert [s["status"] for s in steps_fail] == ["completed", "failed", "not_run"]
    assert steps_fail[1]["attempts"][0]["outcome"] == "failed"

    sse, cid, _ = open_sse(ctx)
    _, topic_res = set_sse_topics(
        ctx.client,
        cid,
        [f"run:{run_id}", f"activity:{setup.primary_space_id}", f"rollup:{setup.primary_space_id}"],
    )
    c0 = topic_res.assert_live_cursor()

    srv.fail_step2 = False
    ret_res = ctx.client.post(
        ctx.client.runtime_path(f"/workflows/instances/{run_id}/retry"),
        json_body={"fromStep": 2},
    )
    ret_res.assert_live_cursor()
    ret_data = ret_res.assert_envelope_ok(202)
    assert ret_data["id"] == run_id
    assert ret_data["status"] == "retrying"
    assert ret_data["retriedFromStep"] == 2

    poll_instance_status(ctx.client, run_id, "completed")
    assert srv.step1_hits == 1 and srv.step2_hits == 2

    collect_sse_until(
        sse,
        {
            "step": lambda e: ev_type(e) == "run.step" and ev_payload(e).get("runId") == run_id,
            "run_fin": lambda e: ev_type(e) == "run.changed"
            and (ev_payload(e).get("run") or {}).get("id") == run_id
            and (ev_payload(e).get("run") or {}).get("status") == "completed",
            "rollup": lambda e: ev_type(e) == "rollup.changed"
            and (ev_payload(e).get("rollup") or {}).get("scope", {}).get("spaceId") == setup.primary_space_id,
        },
        timeout_s=12.0,
        min_cursor=c0,
    )

    steps_ok = ctx.client.get(
        ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/steps")
    ).assert_envelope_ok(200)["steps"]
    assert [s["status"] for s in steps_ok] == ["completed", "completed", "completed"]
    assert len(steps_ok[1]["attempts"]) >= 2

    fin_page = ctx.client.get(
        ctx.client.runtime_path("/executions"),
        query={"view": "summary", "workflowId": wf_id, "show": "completed"},
    ).assert_page_shape()
    assert any(r["id"] == run_id for r in fin_page["content"])


@test(
    id="T4-09",
    tier=4,
    feature="T4",
    description="Live Run Pause, Resume & Stop with Open Decision Cleanup & 409 not_live [F20, F22, F23, F25]",
)
def test_t4_09_live_run_pause_resume_stop_and_decision_cleanup(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    sse, cid, _ = open_sse(ctx)
    set_sse_topics(ctx.client, cid, ["decisions:team", "waiting-count", f"activity:{setup.primary_space_id}"])

    _, _, delay_run, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-t409d-{uid()}",
        source=build_template_b1_delay_source(f"wf-t409d-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="running",
    )
    poll_instance(
        ctx.client,
        delay_run,
        lambda d: d.get("executionPhase") == "suspended" or d.get("suspensionReason") == "sleeping",
    )
    _, topic_res = set_sse_topics(
        ctx.client,
        cid,
        ["decisions:team", "waiting-count", f"activity:{setup.primary_space_id}", f"run:{delay_run}"],
    )
    c0 = topic_res.assert_live_cursor()

    p_res = ctx.client.post(ctx.client.runtime_path(f"/workflows/instances/{delay_run}/pause"), json_body={})
    p_res.assert_live_cursor()
    assert p_res.assert_envelope_ok(200)["outcome"] == "applied"
    poll_instance_status(ctx.client, delay_run, "paused")
    collect_sse_until(
        sse,
        {
            "paused": lambda e: ev_type(e) == "run.changed"
            and (ev_payload(e).get("run") or {}).get("id") == delay_run
            and (ev_payload(e).get("run") or {}).get("status") == "paused"
        },
        timeout_s=10.0,
        min_cursor=c0,
    )

    r_res = ctx.client.post(ctx.client.runtime_path(f"/workflows/instances/{delay_run}/resume"), json_body={})
    r_res.assert_live_cursor()
    assert r_res.assert_envelope_ok(200)["outcome"] == "applied"
    poll_instance(ctx.client, delay_run, lambda d: d.get("status") != "paused")
    collect_sse_until(
        sse,
        {
            "resumed": lambda e: ev_type(e) == "run.changed"
            and (ev_payload(e).get("run") or {}).get("id") == delay_run
            and (ev_payload(e).get("run") or {}).get("status") != "paused"
        },
        timeout_s=10.0,
        min_cursor=c0,
    )

    ctx.client.post(ctx.client.runtime_path(f"/workflows/instances/{delay_run}/stop"), json_body={}).assert_envelope_ok(200)
    poll_instance_status(ctx.client, delay_run, "cancelled")
    for action in ("pause", "stop"):
        ctx.client.post(
            ctx.client.runtime_path(f"/workflows/instances/{delay_run}/{action}"), json_body={}
        ).assert_error_shape(409, expected_code="not_live", enveloped=True)

    wf_wait_id, _, wait_run, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-t409w-{uid()}",
        source=build_template_d1_choice_decision_source(f"wf-t409w-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-T409W", "amount": 60},
        wait_for_status="suspended",
    )
    req_id, _ = get_decision_for_run(ctx.client, wait_run)
    wc_ev = collect_sse_until(
        sse,
        {"wc": lambda e: ev_type(e) == "waiting.count" and int(ev_payload(e).get("team", 0)) >= 1},
        timeout_s=10.0,
    )["wc"]
    team_before = int(ev_payload(wc_ev)["team"])

    _, topic_res2 = set_sse_topics(
        ctx.client,
        cid,
        ["decisions:team", "waiting-count", f"activity:{setup.primary_space_id}", f"run:{wait_run}"],
    )
    c1 = topic_res2.assert_live_cursor()

    stop_w = ctx.client.post(ctx.client.runtime_path(f"/workflows/instances/{wait_run}/stop"), json_body={})
    stop_w.assert_live_cursor()
    stop_w.assert_envelope_ok(200)
    poll_instance_status(ctx.client, wait_run, "cancelled")

    collect_sse_until(
        sse,
        {
            "dec_ans": lambda e: ev_type(e) == "decision.answered"
            and (ev_payload(e).get("decision") or {}).get("id") == req_id,
            "wc_dec": lambda e: ev_type(e) == "waiting.count"
            and int(ev_payload(e).get("team", 999999)) < team_before,
        },
        timeout_s=10.0,
        min_cursor=c1,
    )

    q_items = ctx.client.get(ctx.client.runtime_path("/operations/queues"), query={"for": "team"}).assert_envelope_ok(200)["items"]
    assert not any(q.get("workflowId") == wf_wait_id for q in q_items)
    for action in ("pause", "stop"):
        ctx.client.post(
            ctx.client.runtime_path(f"/workflows/instances/{wait_run}/{action}"), json_body={}
        ).assert_error_shape(409, expected_code="not_live", enveloped=True)


@test(
    id="T4-10",
    tier=4,
    feature="T4",
    description="Live SSE Reconnect Grace & Snapshot Cursor Deduplication within 60s window [F02, F03, F25]",
)
def test_t4_10_live_sse_reconnect_grace_and_snapshot_cursor_dedup(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    sse1, cid, ready1 = open_sse(ctx)
    assert ev_payload(ready1).get("resumed") is False

    topics = [f"contents:{setup.primary_space_id}", f"rollup:{setup.primary_space_id}"]
    set_sse_topics(ctx.client, cid, topics)

    ov_res = ctx.client.get(ctx.client.runtime_path(f"/spaces/{setup.primary_space_id}/overview"))
    ov_res.assert_envelope_ok(200)
    c_snap = ov_res.assert_live_cursor()
    sse1.close()

    wf1 = create_workflow(ctx, ctx.client, name=f"wf-t410a-{uid()}", space_id=setup.primary_space_id)
    wf1_id = str(wf1["id"])

    sse2, _, ready2 = open_sse(ctx, client_id=cid, last_event_id=c_snap)
    r2_payload = ev_payload(ready2)
    assert r2_payload.get("resumed") is True
    assert set(r2_payload.get("topics") or []) == set(topics)

    ev1 = collect_sse_until(
        sse2,
        {
            "wf1": lambda e: ev_type(e) == "workflow.changed"
            and (ev_payload(e).get("workflow") or {}).get("id") == wf1_id
        },
        timeout_s=10.0,
    )["wf1"]
    c1 = ev_cursor(ev1)
    assert c1 > c_snap

    wf2 = create_workflow(ctx, ctx.client, name=f"wf-t410b-{uid()}", space_id=setup.primary_space_id)
    wf2_id = str(wf2["id"])
    ev2 = collect_sse_until(
        sse2,
        {
            "wf2": lambda e: ev_type(e) == "workflow.changed"
            and (ev_payload(e).get("workflow") or {}).get("id") == wf2_id
        },
        timeout_s=10.0,
    )["wf2"]
    c2 = ev_cursor(ev2)
    assert c2 > c1


@test(
    id="T4-11",
    tier=4,
    feature="T4",
    description="Cross-Origin Browser Simulation (runtara-ui Tenant-Prefixed Routes) across runtime, onboarding, and live [F01, F02, F03]",
)
def test_t4_11_cross_origin_browser_simulation_tenant_prefixed(ctx: TestContext) -> None:
    origin = ctx.config.origin or "http://localhost:3000"

    for path in (
        ctx.client.runtime_path("/workspace", tenant_prefix=True),
        ctx.client.runtime_path("/spaces", tenant_prefix=True),
        ctx.client.onboarding_path("/setup", tenant_prefix=True),
        ctx.client.live_path("/stream", tenant_prefix=True),
        ctx.client.live_path("/clients/c1/topics", tenant_prefix=True),
    ):
        pre = ctx.client.options_cors(
            path,
            method="GET",
            request_headers=["authorization", "last-event-id", "content-type"],
            origin=origin,
        )
        pre.assert_status((200, 204))
        pre.assert_cors_preflight(
            expected_origin=origin,
            require_allow_headers=("last-event-id", "authorization"),
        )

    for path in (
        ctx.client.runtime_path("/workspace", tenant_prefix=True),
        ctx.client.runtime_path("/spaces", tenant_prefix=True),
        ctx.client.onboarding_path("/setup", tenant_prefix=True),
    ):
        res = ctx.client.get(path, headers={"Origin": origin})
        res.assert_envelope_ok(200)
        res.assert_live_cursor()
        res.assert_cors_exposed(expected_origin=origin, require_expose_headers=("live-cursor",))
        assert res.header("access-control-allow-credentials") == "true"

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

    evil = "https://evil.example.com"
    evil_res = ctx.client.get(
        ctx.client.runtime_path("/workspace", tenant_prefix=True),
        headers={"Origin": evil},
    )
    evil_res.assert_status(200)
    assert evil_res.header("access-control-allow-origin") is None


@test(
    id="T4-12",
    tier=4,
    feature="T4",
    description="Workspace Timezone Day-Boundary Rollup & Activity Summary Parity across negative/positive UTC offsets [F08, F09, F18]",
)
def test_t4_12_workspace_timezone_day_boundary_rollup_parity(ctx: TestContext) -> None:
    snapshot_and_restore_workspace(ctx)
    setup = ensure_org_dimensions_and_spaces(ctx)

    for tz in ("America/Los_Angeles", "Asia/Tokyo"):
        sp = create_child_space(
            ctx.client,
            name=f"tz-{tz.split('/')[-1]}-{uid()}",
            parent_id=setup.primary_space_id,
        )
        sp_id = str(sp["id"])

        patch_res = ctx.client.patch(
            ctx.client.runtime_path("/workspace"),
            json_body={"timeZone": tz},
        )
        patch_res.assert_live_cursor()
        assert patch_res.assert_envelope_ok(200)["timeZone"] == tz

        create_compile_execute_workflow(
            ctx,
            ctx.client,
            name=f"wf-t412ok-{uid()}",
            source=build_finish_source(f"wf-t412ok-{uid()}"),
            space_id=sp_id,
            wait_for_status="completed",
        )
        create_compile_execute_workflow(
            ctx,
            ctx.client,
            name=f"wf-t412fl-{uid()}",
            source=build_error_source(f"wf-t412fl-{uid()}"),
            space_id=sp_id,
            wait_for_status="failed",
        )

        list_today = ctx.client.get(
            ctx.client.runtime_path("/executions"),
            query={"view": "summary", "spaceId": sp_id, "range": "today", "size": 200},
        ).assert_page_shape()
        assert list_today["totalElements"] == 2

        summary = ctx.client.post(
            ctx.client.runtime_path("/executions/summary"),
            json_body={"spaceId": sp_id, "range": "today"},
        ).assert_envelope_ok(200)
        assert summary["total"] == 2
        assert summary["byDisplayStatus"]["completed"] == 1
        assert summary["byDisplayStatus"]["failed"] == 1

        sp_ov = ctx.client.get(ctx.client.runtime_path(f"/spaces/{sp_id}/overview")).assert_envelope_ok(200)
        assert sp_ov["rollup"]["runsToday"] == 2
        assert sp_ov["rollup"]["failing"] == 1
        assert len(sp_ov["rollup"]["series24h"]) == 24
        assert sp_ov["rollup"]["series24h"][-1] >= 2

        list_yest = ctx.client.get(
            ctx.client.runtime_path("/executions"),
            query={"view": "summary", "spaceId": sp_id, "range": "yesterday", "size": 200},
        ).assert_page_shape()
        assert list_yest["totalElements"] == 0

        top_ov = ctx.client.get(
            ctx.client.runtime_path(f"/spaces/{setup.top_space_id}/overview")
        ).assert_envelope_ok(200)
        assert top_ov["rollup"]["runsToday"] >= 2
        assert len(top_ov["rollup"]["series24h"]) == 24


@test(
    id="T4-13",
    tier=4,
    feature="T4",
    description="Multi-Tenant Isolation & Scoped API Key Enforcement Sweep across all surfaces [F01, F02, F03, F08, F09, F10, F11, F12, F13, F14, F15, F16, F17, F18, F19, F20, F21, F22, F23, F24, F25]",
)
def test_t4_13_multi_tenant_isolation_and_readonly_scope_sweep(ctx: TestContext) -> None:
    ro = require_readonly_client(ctx)
    other = ctx.other_tenant_client
    setup = ensure_org_dimensions_and_spaces(ctx)

    # Create primary fixtures with LIFO cleanup
    conn_title = f"IsoConn-{uid()}"
    conn_id, _ = create_sealed_stripe_connection(ctx, title=conn_title, space_id=setup.primary_space_id)
    schema_id, schema_name = create_obm_schema(ctx, ctx.client, space_id=setup.primary_space_id)
    trig_id, _, _ = create_pending_start(
        ctx, space_id=setup.primary_space_id, source="request", name=f"IsoTrig-{uid()}"
    )
    wf_fail_id, _, fail_run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-iso-fail-{uid()}",
        source=build_error_source(f"wf-iso-fail-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="failed",
    )
    wf_wait_id, _, wait_run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-iso-wait-{uid()}",
        source=build_template_d1_choice_decision_source(f"wf-iso-wait-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-ISO-413", "amount": 50},
        wait_for_status="suspended",
    )
    req_id, _ = get_decision_for_run(ctx.client, wait_run_id)

    inv_email = f"{unique_name('iso-inv')}@example.com".lower()
    inv_res = ctx.client.post(
        ctx.client.runtime_path("/people/invitations"),
        json_body={"emails": [inv_email], "role": "member", "spaceId": setup.primary_space_id},
    )
    inv_res.assert_status((200, 201))
    inv_id = str(inv_res.json_body["invitations"][0]["id"])
    ctx.add_cleanup(lambda iid=inv_id: safe_delete_invitation(ctx.client, iid))

    _, prim_cid, _ = open_sse(ctx)

    # 1. Read-only key: allowed GETs
    for path, q in (
        (ro.runtime_path("/workspace"), None),
        (ro.runtime_path("/spaces"), None),
        (ro.runtime_path("/people"), None),
        (ro.onboarding_path("/setup"), None),
        (ro.onboarding_path("/ai-tool"), None),
        (ro.runtime_path("/connections"), {"view": "summary"}),
        (ro.runtime_path("/object-model/schemas"), {"view": "summary"}),
        (ro.runtime_path("/workflows"), {"view": "summary"}),
        (ro.runtime_path("/executions"), {"view": "summary"}),
        (ro.runtime_path("/operations/queues"), {"for": "team"}),
        (ro.runtime_path(f"/operations/requests/{req_id}"), None),
    ):
        ro.get(path, query=q).assert_status(200)

    # 2. Read-only key: denied mutations (403 API_KEY_SCOPE_DENIED)
    ro_mutations: list[tuple[str, str, dict[str, Any] | None]] = [
        ("PATCH", ro.runtime_path("/workspace"), {"name": "Blocked"}),
        ("POST", ro.runtime_path("/spaces"), {"name": "Blocked", "parentId": setup.top_space_id}),
        ("POST", ro.runtime_path("/people/invitations"), {"emails": ["ro@example.com"], "role": "member"}),
        ("PATCH", ro.onboarding_path("/setup"), {"page": 2}),
        ("PUT", ro.onboarding_path("/ai-tool"), {"tool": "claude"}),
        (
            "POST",
            ro.runtime_path("/connections/offer"),
            {
                "title": f"RO-{uid()}",
                "integrationId": "stripe_api_key",
                "connectionParameters": {"secret_key": {"$entered": True}},
            },
        ),
        ("DELETE", ro.runtime_path(f"/connections/{conn_id}"), None),
        ("POST", ro.runtime_path("/workflows/create"), {"name": f"ro-wf-{uid()}"}),
        ("POST", ro.runtime_path("/triggers"), {"spaceId": setup.primary_space_id, "source": "request"}),
        ("POST", ro.runtime_path(f"/workflows/instances/{wait_run_id}/stop"), {}),
        ("POST", ro.runtime_path(f"/workflows/instances/{fail_run_id}/retry"), {"fromStep": 1}),
        (
            "POST",
            ro.runtime_path(f"/workflows/{wf_wait_id}/instances/{wait_run_id}/actions/{req_id}/submit"),
            {"operationId": str(uuid.uuid4()), "requestId": req_id, "payload": {"decision": "approve"}},
        ),
        (
            "POST",
            ro.runtime_path("/operations/requests/submit-batch"),
            {"operationId": str(uuid.uuid4()), "answers": [{"decisionId": req_id, "value": "approve"}]},
        ),
    ]
    for method, path, body in ro_mutations:
        assert_scope_denied(ro.request(method, path, json_body=body))

    # 3. Cross-tenant sweep (strictly read/denied-only on `other`; zero mutations to `other` onboarding/dims)
    c_page = other.get(other.runtime_path("/connections"), query={"view": "summary", "q": conn_title}).assert_page_shape()
    assert not any(c.get("id") == conn_id for c in c_page["content"])

    t_page = other.get(other.runtime_path("/object-model/schemas"), query={"view": "summary", "q": schema_name}).assert_page_shape()
    assert not any(t.get("id") == schema_id for t in t_page["content"])

    w_page = other.get(other.runtime_path("/workflows"), query={"view": "summary"}).assert_page_shape()
    assert not any(w.get("id") in (wf_fail_id, wf_wait_id) for w in w_page["content"])

    e_page = other.get(other.runtime_path("/executions"), query={"view": "summary", "size": 200}).assert_page_shape()
    assert not any(r.get("id") in (fail_run_id, wait_run_id) for r in e_page["content"])

    other_people = other.get(other.runtime_path("/people")).assert_status(200).json_body
    assert not any(i.get("id") == inv_id or i.get("email") == inv_email for i in other_people.get("invitations", []))

    other_q = other.get(other.runtime_path("/operations/queues"), query={"for": "team"}).assert_envelope_ok(200)["items"]
    assert not any(q.get("workflowId") == wf_wait_id for q in other_q)

    other_inbox = other.post(
        other.runtime_path("/operations/requests/query"),
        json_body={"for": "team", "status": "all"},
    ).assert_envelope_ok(200)["items"]
    assert not any(d.get("id") == req_id for d in other_inbox)

    other_search = other.get(other.runtime_path("/search"), query={"q": fail_run_id}).assert_envelope_ok(200)
    assert not any(r.get("id") == fail_run_id for r in other_search.get("runs", []))

    for path in (
        other.runtime_path(f"/spaces/{setup.primary_space_id}/overview"),
        other.runtime_path(f"/connections/{conn_id}/overview"),
        other.runtime_path(f"/object-model/schemas/{schema_id}/overview"),
        other.runtime_path(f"/workflows/{wf_fail_id}/overview"),
        other.runtime_path(f"/triggers/{trig_id}"),
        other.runtime_path(f"/workflows/instances/{wait_run_id}"),
        other.runtime_path(f"/operations/requests/{req_id}"),
    ):
        other.get(path).assert_status((403, 404))

    other.delete(other.runtime_path(f"/people/invitations/{inv_id}")).assert_status((403, 404))
    other.post(
        other.runtime_path(f"/workflows/instances/{fail_run_id}/retry"), json_body={"fromStep": 1}
    ).assert_status((403, 404))
    other.post(
        other.runtime_path(f"/workflows/{wf_wait_id}/instances/{wait_run_id}/actions/{req_id}/submit"),
        json_body={"operationId": str(uuid.uuid4()), "requestId": req_id, "payload": {"decision": "approve"}},
    ).assert_status((403, 404))
    other.put(
        other.live_path(f"/clients/{prim_cid}/topics", tenant_prefix=True),
        json_body={"topics": ["waiting-count"]},
    ).assert_error_shape(404, expected_code="unknown_client", enveloped=True)

    # Mismatched local-auth (unauthenticated primary-bound request to secondary tenant path) -> 403 Tenant mismatch
    local_mismatch = ctx.client.with_token(None, tenant_id=ctx.other_tenant_id)
    for resp in (
        local_mismatch.get(local_mismatch.runtime_path("/workspace", tenant_prefix=True), include_auth=False),
        local_mismatch.get(local_mismatch.onboarding_path("/setup", tenant_prefix=True), include_auth=False),
        mcp_initialize(local_mismatch, include_auth=False, tenant_prefix=True),
    ):
        resp.assert_status(403)
        assert isinstance(resp.json_body, dict)
        assert resp.json_body.get("error") == "Tenant mismatch", f"Unexpected body: {resp.json_body!r}"

    # Mismatched token (primary rt_* API key against secondary tenant path) -> 401 (RLS) or 403 (Tenant mismatch)
    mismatch = ctx.client.with_token(ctx.auth_token, tenant_id=ctx.other_tenant_id)
    mismatch.get(mismatch.runtime_path("/workspace", tenant_prefix=True)).assert_status((401, 403))
    mismatch.get(mismatch.onboarding_path("/setup", tenant_prefix=True)).assert_status((401, 403))
    mcp_initialize(mismatch, tenant_prefix=True).assert_status((401, 403))

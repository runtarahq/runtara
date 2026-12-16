"""E2E UI Contract Tests for Features F22–F24 (Operations Queues, Query, Lookup, Action Submit & Batch)."""

from __future__ import annotations

import uuid
from typing import Any

from ui_contracts.runner import TestContext, test
from ui_contracts.tests._helpers_m3 import (
    assert_scope_denied,
    build_finish_source,
    build_template_d1_choice_decision_source,
    build_template_d2_form_decision_source,
    create_compile_execute_workflow,
    ensure_org_dimensions_and_spaces,
    execute_workflow,
    get_decision_for_run,
    poll_instance_status,
    require_readonly_client,
    uid,
)

DECISION_KEYS = (
    "id",
    "requestId",
    "runId",
    "workflowId",
    "workflowName",
    "spaceId",
    "spacePath",
    "question",
    "why",
    "facts",
    "questionKey",
    "factValues",
    "warning",
    "answer",
    "bulk",
    "assignee",
    "deadline",
    "askedAt",
    "status",
    "answered",
)


# ===========================================================================
# F22 — Operations Queues & Inbox Query (6 T1 + 6 T2)
# ===========================================================================


@test(
    id="F22-T1-01",
    tier=1,
    feature="F22",
    description="GET /operations/queues?for=team lists an unassigned DecisionQuestion and for=me omits it",
)
def test_f22_t1_01_queues_for_me_vs_team(ctx: TestContext) -> None:
    # A Lisp `wf/wait-for-signal` `:action` has no assignee: its decision waits on the team.
    setup = ensure_org_dimensions_and_spaces(ctx)

    wf_team_id, _, run_team, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-qteam-{uid()}",
        source=build_template_d1_choice_decision_source(
            f"wf-qteam-{uid()}", action_key="team_approval"
        ),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-TEAM", "amount": 300},
        wait_for_status="suspended",
    )
    get_decision_for_run(ctx.client, run_team)

    me_res = ctx.client.get(ctx.client.runtime_path("/operations/queues"), query={"for": "me"})
    me_res.assert_live_cursor()
    me_keys = {q["key"] for q in me_res.assert_envelope_ok(200)["items"]}
    assert f"{wf_team_id}/team_approval" not in me_keys

    team_res = ctx.client.get(ctx.client.runtime_path("/operations/queues"), query={"for": "team"})
    team_res.assert_live_cursor()
    team_keys = {q["key"]: q for q in team_res.assert_envelope_ok(200)["items"]}
    assert f"{wf_team_id}/team_approval" in team_keys

    q_team = team_keys[f"{wf_team_id}/team_approval"]
    for key in (
        "key",
        "question",
        "workflowId",
        "workflowName",
        "spacePath",
        "open",
        "oldestAt",
        "facts",
        "answers",
        "canEdit",
    ):
        assert key in q_team, f"DecisionQuestion missing {key!r}: {q_team!r}"
    assert q_team["open"] >= 1
    assert q_team["canEdit"] is True
    assert [a["value"] for a in q_team["answers"]] == ["approve", "send_replacement", "reject"]


@test(
    id="F22-T1-02",
    tier=1,
    feature="F22",
    description="GET /operations/queues?for=team omits 0-open workflows and sorts by open DESC, oldestAt ASC",
)
def test_f22_t1_02_queues_omit_zero_open_and_sort(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)

    # wfA: 2 open unassigned decisions
    wf_a_id, _, r_a1, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-qa-{uid()}",
        source=build_template_d1_choice_decision_source(
            f"wf-qa-{uid()}", action_key="qa_key"
        ),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-A1", "amount": 10},
        wait_for_status="suspended",
    )
    get_decision_for_run(ctx.client, r_a1)
    r_a2, _ = execute_workflow(
        ctx, ctx.client, wf_a_id, inputs_data={"orderId": "ORD-A2", "amount": 20}
    )
    get_decision_for_run(ctx.client, r_a2)

    # wfB: 1 open unassigned decision
    wf_b_id, _, r_b1, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-qb-{uid()}",
        source=build_template_d1_choice_decision_source(
            f"wf-qb-{uid()}", action_key="qb_key"
        ),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-B1", "amount": 30},
        wait_for_status="suspended",
    )
    get_decision_for_run(ctx.client, r_b1)

    # wfC: 0 open decisions (finished workflow)
    wf_c_id, _, _, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-qc-{uid()}",
        source=build_finish_source(f"wf-qc-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="completed",
    )

    items = ctx.client.get(
        ctx.client.runtime_path("/operations/queues"), query={"for": "team"}
    ).assert_envelope_ok(200)["items"]
    keys = [q["key"] for q in items]
    assert not any(q.get("workflowId") == wf_c_id for q in items)
    idx_a = keys.index(f"{wf_a_id}/qa_key")
    idx_b = keys.index(f"{wf_b_id}/qb_key")
    assert idx_a < idx_b, f"Expected wfA (2 open) before wfB (1 open), got {keys!r}"


@test(
    id="F22-T1-03",
    tier=1,
    feature="F22",
    description="POST /operations/requests/query returns cross-workflow Decisions and counts without workflowId",
)
def test_f22_t1_03_cross_workflow_inbox_query(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)

    wf1_id, _, r1, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-iq1-{uid()}",
        source=build_template_d1_choice_decision_source(
            f"wf-iq1-{uid()}", action_key="iq1"
        ),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-IQ1", "amount": 100},
        wait_for_status="suspended",
    )
    req1, _ = get_decision_for_run(ctx.client, r1)

    wf2_id, _, r2, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-iq2-{uid()}",
        source=build_template_d1_choice_decision_source(
            f"wf-iq2-{uid()}", action_key="iq2"
        ),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-IQ2", "amount": 200},
        wait_for_status="suspended",
    )
    req2, _ = get_decision_for_run(ctx.client, r2)

    res = ctx.client.post(
        ctx.client.runtime_path("/operations/requests/query"),
        json_body={"for": "team", "status": "open"},
    )
    res.assert_live_cursor()
    data = res.assert_envelope_ok(200)
    ids = {d["id"] for d in data["items"]}
    assert req1 in ids and req2 in ids
    assert {d["workflowId"] for d in data["items"] if d["id"] in (req1, req2)} == {wf1_id, wf2_id}
    counts = data["counts"]
    assert isinstance(counts["team"], int) and counts["team"] >= 2
    assert isinstance(counts["me"], int)


@test(
    id="F22-T1-04",
    tier=1,
    feature="F22",
    description="POST /operations/requests/query status=open vs status=all reflects answered decisions",
)
def test_f22_t1_04_inbox_query_status_open_vs_all(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, r1, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-st22-{uid()}",
        source=build_template_d1_choice_decision_source(
            f"wf-st22-{uid()}", action_key="st_key"
        ),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-ST", "amount": 50},
        wait_for_status="suspended",
    )
    req1, _ = get_decision_for_run(ctx.client, r1)

    r2, _ = execute_workflow(
        ctx,
        ctx.client,
        wf_id,
        inputs_data={"orderId": "ORD-ST2", "amount": 60},
    )
    req2, _ = get_decision_for_run(ctx.client, r2)

    ctx.client.post(
        ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{r1}/actions/{req1}/submit"),
        json_body={
            "operationId": str(uuid.uuid4()),
            "requestId": req1,
            "payload": {"decision": "approve"},
        },
    ).assert_status(200)

    q_key = f"{wf_id}/st_key"
    open_items = ctx.client.post(
        ctx.client.runtime_path("/operations/requests/query"),
        json_body={"for": "team", "status": "open", "question": q_key},
    ).assert_envelope_ok(200)["items"]
    open_ids = {d["id"] for d in open_items}
    assert req1 not in open_ids and req2 in open_ids

    all_items = ctx.client.post(
        ctx.client.runtime_path("/operations/requests/query"),
        json_body={"for": "team", "status": "all", "question": q_key},
    ).assert_envelope_ok(200)["items"]
    by_id = {d["id"]: d for d in all_items}
    assert req1 in by_id and req2 in by_id
    assert by_id[req1]["status"] == "answered"
    assert isinstance(by_id[req1]["answered"], dict)
    assert by_id[req2]["status"] == "open"


@test(
    id="F22-T1-05",
    tier=1,
    feature="F22",
    description="POST /operations/requests/query supports question, fact filters (exact/min/max), and sort",
)
def test_f22_t1_05_fact_filters_and_sorting(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, r_low, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-flt22-{uid()}",
        source=build_template_d1_choice_decision_source(
            f"wf-flt22-{uid()}", action_key="flt_key"
        ),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-50", "amount": 50},
        wait_for_status="suspended",
    )
    req_low, _ = get_decision_for_run(ctx.client, r_low)

    r_mid, _ = execute_workflow(ctx, ctx.client, wf_id, inputs_data={"orderId": "ORD-200", "amount": 200})
    req_mid, _ = get_decision_for_run(ctx.client, r_mid)

    r_high, _ = execute_workflow(ctx, ctx.client, wf_id, inputs_data={"orderId": "ORD-450", "amount": 450})
    req_high, _ = get_decision_for_run(ctx.client, r_high)

    r_over, _ = execute_workflow(ctx, ctx.client, wf_id, inputs_data={"orderId": "ORD-900", "amount": 900})
    req_over, _ = get_decision_for_run(ctx.client, r_over)

    q_key = f"{wf_id}/flt_key"
    filtered = ctx.client.post(
        ctx.client.runtime_path("/operations/requests/query"),
        json_body={
            "for": "team",
            "status": "open",
            "question": q_key,
            "filters": {"f.amount.min": 100, "f.amount.max": 500},
            "sort": "-f.amount",
        },
    ).assert_envelope_ok(200)["items"]
    assert [d["id"] for d in filtered] == [req_high, req_mid]
    assert req_low not in {d["id"] for d in filtered}
    assert req_over not in {d["id"] for d in filtered}

    exact = ctx.client.post(
        ctx.client.runtime_path("/operations/requests/query"),
        json_body={
            "for": "team",
            "question": q_key,
            "filters": {"f.orderId": "ORD-50"},
        },
    ).assert_envelope_ok(200)["items"]
    assert [d["id"] for d in exact] == [req_low]

    desc_asked = ctx.client.post(
        ctx.client.runtime_path("/operations/requests/query"),
        json_body={"for": "team", "question": q_key, "sort": "-asked"},
    ).assert_envelope_ok(200)["items"]
    assert desc_asked[0]["askedAt"] >= desc_asked[-1]["askedAt"]


@test(
    id="F22-T1-06",
    tier=1,
    feature="F22",
    description="Legacy POST /operations/requests/query with workflowId+actionKey+query preserves OperationRequestPage",
)
def test_f22_t1_06_legacy_requests_query_preserved(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-leg22-{uid()}",
        source=build_template_d1_choice_decision_source(
            f"wf-leg22-{uid()}", action_key="leg_key"
        ),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-LEG", "amount": 75},
        wait_for_status="suspended",
    )
    get_decision_for_run(ctx.client, run_id)

    res = ctx.client.post(
        ctx.client.runtime_path("/operations/requests/query"),
        json_body={
            "workflowId": wf_id,
            "actionKey": "leg_key",
            "query": {"stateFields": ["orderId"], "size": 10},
        },
    )
    page = res.assert_page_shape()
    assert page["totalElements"] >= 1
    assert any(
        item.get("instanceId") == run_id
        and isinstance(item.get("state"), dict)
        and item["state"].get("orderId") == "ORD-LEG"
        for item in page["content"]
    )


@test(
    id="F22-T2-01",
    tier=2,
    feature="F22",
    description="Invalid for/status parameters on queues and inbox query return 400 or 422",
)
def test_f22_t2_01_invalid_for_and_status(ctx: TestContext) -> None:
    ctx.client.get(
        ctx.client.runtime_path("/operations/queues"), query={"for": "nobody"}
    ).assert_error_shape((400, 422), enveloped=True)

    ctx.client.post(
        ctx.client.runtime_path("/operations/requests/query"),
        json_body={"for": "nobody"},
    ).assert_error_shape((400, 422), enveloped=True)

    ctx.client.post(
        ctx.client.runtime_path("/operations/requests/query"),
        json_body={"for": "me", "status": "bogus"},
    ).assert_error_shape((400, 422), enveloped=True)


@test(
    id="F22-T2-02",
    tier=2,
    feature="F22",
    description="Invalid sort and filter keys on POST /operations/requests/query return 400 or 422",
)
def test_f22_t2_02_invalid_sort_and_filters(ctx: TestContext) -> None:
    for body in (
        {"for": "me", "sort": "f.bad\nkey"},
        {"for": "me", "sort": "unknown_sort"},
        {"for": "me", "filters": {"bad_prefix": "1"}},
    ):
        ctx.client.post(
            ctx.client.runtime_path("/operations/requests/query"),
            json_body=body,
        ).assert_error_shape((400, 422), enveloped=True)


@test(
    id="F22-T2-03",
    tier=2,
    feature="F22",
    description="Cross-tenant isolation hides primary tenant queues and decisions from other_tenant_client",
)
def test_f22_t2_03_cross_tenant_isolation(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-iso22-{uid()}",
        source=build_template_d1_choice_decision_source(
            f"wf-iso22-{uid()}", action_key="iso22"
        ),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-ISO22", "amount": 55},
        wait_for_status="suspended",
    )
    req_id, _ = get_decision_for_run(ctx.client, run_id)

    other = ctx.other_tenant_client
    q_items = other.get(
        other.runtime_path("/operations/queues"), query={"for": "team"}
    ).assert_envelope_ok(200)["items"]
    assert not any(q.get("workflowId") == wf_id for q in q_items)

    inb = other.post(
        other.runtime_path("/operations/requests/query"),
        json_body={"for": "team", "status": "all"},
    ).assert_envelope_ok(200)
    assert not any(d.get("id") == req_id for d in inb["items"])


@test(
    id="F22-T2-04",
    tier=2,
    feature="F22",
    description="read_only API key is permitted GET /operations/queues and POST /operations/requests/query (200)",
)
def test_f22_t2_04_readonly_key_allowed(ctx: TestContext) -> None:
    ro = require_readonly_client(ctx)
    ro.get(ro.runtime_path("/operations/queues"), query={"for": "me"}).assert_status(200)
    ro.post(ro.runtime_path("/operations/requests/query"), json_body={"for": "me"}).assert_status(200)


@test(
    id="F22-T2-05",
    tier=2,
    feature="F22",
    description="Boundary fact filtering handles inverted min>max range and non-numeric bounds without 500",
)
def test_f22_t2_05_boundary_fact_filters(ctx: TestContext) -> None:
    inv = ctx.client.post(
        ctx.client.runtime_path("/operations/requests/query"),
        json_body={"for": "team", "filters": {"f.amount.min": 500, "f.amount.max": 100}},
    )
    assert inv.status == 200
    assert inv.assert_envelope_ok(200)["items"] == []

    bad_num = ctx.client.post(
        ctx.client.runtime_path("/operations/requests/query"),
        json_body={"for": "team", "filters": {"f.amount.min": "not_a_number"}},
    )
    assert bad_num.status != 500
    if bad_num.status == 200:
        assert bad_num.assert_envelope_ok(200)["items"] == []
    else:
        bad_num.assert_error_shape((400, 422), enveloped=True)


@test(
    id="F22-T2-06",
    tier=2,
    feature="F22",
    description="POST /operations/requests/query with unknown question key returns 200 empty items",
)
def test_f22_t2_06_unknown_question_returns_empty(ctx: TestContext) -> None:
    data = ctx.client.post(
        ctx.client.runtime_path("/operations/requests/query"),
        json_body={"for": "team", "question": f"{uuid.uuid4()}/unknown_key"},
    ).assert_envelope_ok(200)
    assert data["items"] == []


# ===========================================================================
# F23 — Single Decision Lookup: GET /operations/requests/{requestId} (5 T1 + 5 T2)
# ===========================================================================


@test(
    id="F23-T1-01",
    tier=1,
    feature="F23",
    description="GET /operations/requests/{requestId} returns full open Choice Decision with options, facts, deadline",
)
def test_f23_t1_01_lookup_open_choice_decision(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-d23c-{uid()}",
        source=build_template_d1_choice_decision_source(
            f"wf-d23c-{uid()}"
        ),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-2301", "amount": 2500},
        wait_for_status="suspended",
    )
    req_id, dec = get_decision_for_run(ctx.client, run_id)

    for key in DECISION_KEYS:
        assert key in dec, f"Decision missing {key!r}: {dec!r}"
    assert dec["id"] == req_id
    assert dec["requestId"] == req_id
    assert dec["runId"] == run_id
    assert dec["workflowId"] == wf_id
    assert dec["spaceId"] == setup.primary_space_id
    assert dec["question"] == "Approve refund for order?"
    assert dec["answer"]["kind"] == "choice"
    assert [o["value"] for o in dec["answer"]["options"]] == ["approve", "send_replacement", "reject"]
    assert dec["answer"]["default"] == "approve"
    assert dec["bulk"] is True
    assert isinstance(dec["deadline"], dict) and isinstance(dec["deadline"]["at"], str)
    assert dec["status"] == "open"
    assert dec["answered"] is None
    assert [f["label"] for f in dec["facts"]] == ["Order id", "Amount"] or len(dec["facts"]) == 2


@test(
    id="F23-T1-02",
    tier=1,
    feature="F23",
    description="GET /operations/requests/{requestId} returns Form Decision (kind=form, bulk=False) for multi-field schema",
)
def test_f23_t1_02_lookup_open_form_decision(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    _, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-d23f-{uid()}",
        source=build_template_d2_form_decision_source(f"wf-d23f-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-2302", "amount": 100},
        wait_for_status="suspended",
    )
    req_id, dec = get_decision_for_run(ctx.client, run_id)
    assert dec["id"] == req_id
    assert dec["answer"]["kind"] == "form"
    assert "decision" in dec["answer"]["schema"] and "reason" in dec["answer"]["schema"]
    assert dec["bulk"] is False
    assert dec["status"] == "open"


@test(
    id="F23-T1-03",
    tier=1,
    feature="F23",
    description="GET /operations/requests/{requestId} returns answered metadata and note after submit",
)
def test_f23_t1_03_lookup_answered_decision_after_submit(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-d23a-{uid()}",
        source=build_template_d1_choice_decision_source(f"wf-d23a-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-2303", "amount": 100},
        wait_for_status="suspended",
    )
    req_id, _ = get_decision_for_run(ctx.client, run_id)

    ctx.client.post(
        ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/actions/{req_id}/submit"),
        json_body={
            "operationId": str(uuid.uuid4()),
            "requestId": req_id,
            "payload": {"decision": "approve"},
            "note": "Approved via API",
        },
    ).assert_status(200)

    res = ctx.client.get(ctx.client.runtime_path(f"/operations/requests/{req_id}"))
    res.assert_live_cursor()
    dec = res.assert_envelope_ok(200)
    assert dec["status"] == "answered"
    ans = dec["answered"]
    assert isinstance(ans, dict)
    assert ans["value"] == "approve"
    assert ans["label"] == "Approve"
    assert ans["note"] == "Approved via API"
    assert isinstance(ans["by"], str) and ans["by"]
    assert isinstance(ans["at"], str) and ans["at"]


@test(
    id="F23-T1-04",
    tier=1,
    feature="F23",
    description="A Lisp wait (no warning, no assignee, no onTimeout) projects null warning/assignee and onTimeout=fail",
)
def test_f23_t1_04_untriggered_warning_null_assignee_fail_timeout(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    _, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-d23u-{uid()}",
        source=build_template_d1_choice_decision_source(
            f"wf-d23u-{uid()}"
        ),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-2304", "amount": 50},
        wait_for_status="suspended",
    )
    _, dec = get_decision_for_run(ctx.client, run_id)
    assert dec["warning"] is None
    assert dec["assignee"] is None
    assert isinstance(dec["deadline"], dict) and dec["deadline"]["onTimeout"] == "fail"


@test(
    id="F23-T2-01",
    tier=2,
    feature="F23",
    description="GET /operations/requests/{unknown_id} returns 404 not_found",
)
def test_f23_t2_01_unknown_request_id_404(ctx: TestContext) -> None:
    ctx.client.get(
        ctx.client.runtime_path(f"/operations/requests/{uuid.uuid4()}")
    ).assert_error_shape(404, expected_code="not_found", enveloped=True)


@test(
    id="F23-T2-02",
    tier=2,
    feature="F23",
    description="Cross-tenant isolation hides primary open and answered Decisions from other_tenant_client (404)",
)
def test_f23_t2_02_cross_tenant_isolation_open_and_answered(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-iso23-{uid()}",
        source=build_template_d1_choice_decision_source(f"wf-iso23-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-ISO23", "amount": 25},
        wait_for_status="suspended",
    )
    req_id, _ = get_decision_for_run(ctx.client, run_id)

    other = ctx.other_tenant_client
    other.get(other.runtime_path(f"/operations/requests/{req_id}")).assert_error_shape(
        404, expected_code="not_found", enveloped=True
    )

    ctx.client.post(
        ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/actions/{req_id}/submit"),
        json_body={
            "operationId": str(uuid.uuid4()),
            "requestId": req_id,
            "payload": {"decision": "approve"},
        },
    ).assert_status(200)

    other.get(other.runtime_path(f"/operations/requests/{req_id}")).assert_error_shape(
        404, expected_code="not_found", enveloped=True
    )


@test(
    id="F23-T2-03",
    tier=2,
    feature="F23",
    description="read_only API key is permitted GET /operations/requests/{requestId} (200)",
)
def test_f23_t2_03_readonly_key_allowed(ctx: TestContext) -> None:
    ro = require_readonly_client(ctx)
    setup = ensure_org_dimensions_and_spaces(ctx)
    _, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-ro23-{uid()}",
        source=build_template_d1_choice_decision_source(f"wf-ro23-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-RO23", "amount": 15},
        wait_for_status="suspended",
    )
    req_id, _ = get_decision_for_run(ctx.client, run_id)

    res = ro.get(ro.runtime_path(f"/operations/requests/{req_id}"))
    res.assert_live_cursor()
    assert res.assert_envelope_ok(200)["id"] == req_id


@test(
    id="F23-T2-04",
    tier=2,
    feature="F23",
    description="GET /operations/requests/{requestId} after owning run stopped never returns status=open",
)
def test_f23_t2_04_lookup_after_run_stopped_not_open(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    _, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-st23-{uid()}",
        source=build_template_d1_choice_decision_source(f"wf-st23-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-ST23", "amount": 15},
        wait_for_status="suspended",
    )
    req_id, _ = get_decision_for_run(ctx.client, run_id)

    ctx.client.post(ctx.client.runtime_path(f"/workflows/instances/{run_id}/stop"), json_body={}).assert_status(200)
    poll_instance_status(ctx.client, run_id, "cancelled")

    res = ctx.client.get(ctx.client.runtime_path(f"/operations/requests/{req_id}"))
    if res.status == 200:
        assert res.assert_envelope_ok(200)["status"] != "open"
    else:
        res.assert_error_shape(404, expected_code="not_found", enveloped=True)


@test(
    id="F23-T2-05",
    tier=2,
    feature="F23",
    description="Unauthenticated GET /operations/requests/{requestId} returns 401",
)
def test_f23_t2_05_unauthenticated_401(ctx: TestContext) -> None:
    ctx.client.get(
        ctx.client.runtime_path(f"/operations/requests/{uuid.uuid4()}"),
        headers={"Authorization": "Bearer rt_invalid_e2e_token"},
        include_auth=False,
    ).assert_status(401)


# ===========================================================================
# F24 — Action Submit & Batch Submit (6 T1 + 6 T2)
# ===========================================================================


@test(
    id="F24-T1-01",
    tier=1,
    feature="F24",
    description="POST .../actions/{actionId}/submit stores note, returns decision, and resumes run to finished",
)
def test_f24_t1_01_submit_choice_returns_decision_and_finishes_run(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-sub1-{uid()}",
        source=build_template_d1_choice_decision_source(f"wf-sub1-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-SUB1", "amount": 120},
        wait_for_status="suspended",
    )
    req_id, _ = get_decision_for_run(ctx.client, run_id)

    res = ctx.client.post(
        ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/actions/{req_id}/submit"),
        json_body={
            "requestId": req_id,
            "operationId": str(uuid.uuid4()),
            "payload": {"decision": "send_replacement"},
            "note": "Ship ASAP",
        },
    )
    res.assert_live_cursor()
    data = res.assert_envelope_ok(200)
    assert data["receiptId"]
    assert data["requestId"] == req_id
    assert data["acceptedAt"]
    dec = data["decision"]
    assert dec["status"] == "answered"
    assert dec["answered"]["value"] == "send_replacement"
    assert dec["answered"]["label"] == "Send replacement"
    assert dec["answered"]["note"] == "Ship ASAP"

    poll_instance_status(ctx.client, run_id, "completed")


@test(
    id="F24-T1-02",
    tier=1,
    feature="F24",
    description="Idempotent replay with identical operationId and payload returns identical receiptId",
)
def test_f24_t1_02_submit_idempotent_replay(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-idem-{uid()}",
        source=build_template_d1_choice_decision_source(f"wf-idem-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-IDEM", "amount": 50},
        wait_for_status="suspended",
    )
    req_id, _ = get_decision_for_run(ctx.client, run_id)
    op_id = str(uuid.uuid4())
    body = {
        "requestId": req_id,
        "operationId": op_id,
        "payload": {"decision": "approve"},
        "note": "Idem note",
    }
    path = ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/actions/{req_id}/submit")

    first = ctx.client.post(path, json_body=body).assert_envelope_ok(200)
    second = ctx.client.post(path, json_body=body).assert_envelope_ok(200)
    assert second["receiptId"] == first["receiptId"]
    assert second["decision"]["status"] == "answered"


@test(
    id="F24-T1-03",
    tier=1,
    feature="F24",
    description="submit accepts note at exact boundaries: empty string (0 chars) and 2000 chars",
)
def test_f24_t1_03_submit_note_boundaries_0_and_2000(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)

    for note_val in ("", "x" * 2000):
        wf_id, _, run_id, _ = create_compile_execute_workflow(
            ctx,
            ctx.client,
            name=f"wf-nbnd-{uid()}",
            source=build_template_d1_choice_decision_source(f"wf-nbnd-{uid()}"),
            space_id=setup.primary_space_id,
            inputs_data={"orderId": f"ORD-{len(note_val)}", "amount": 10},
            wait_for_status="suspended",
        )
        req_id, _ = get_decision_for_run(ctx.client, run_id)
        data = ctx.client.post(
            ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/actions/{req_id}/submit"),
            json_body={
                "requestId": req_id,
                "operationId": str(uuid.uuid4()),
                "payload": {"decision": "approve"},
                "note": note_val,
            },
        ).assert_envelope_ok(200)
        assert data["decision"]["status"] == "answered"
        if note_val:
            assert data["decision"]["answered"]["note"] == note_val


@test(
    id="F24-T1-04",
    tier=1,
    feature="F24",
    description="submit on multi-field Form Decision persists structured payload, labelled by its decision field",
)
def test_f24_t1_04_submit_form_decision(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-subf-{uid()}",
        source=build_template_d2_form_decision_source(f"wf-subf-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-FORM", "amount": 80},
        wait_for_status="suspended",
    )
    req_id, _ = get_decision_for_run(ctx.client, run_id)

    payload = {"decision": "reject", "reason": "Damaged box"}
    data = ctx.client.post(
        ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/actions/{req_id}/submit"),
        json_body={
            "requestId": req_id,
            "operationId": str(uuid.uuid4()),
            "payload": payload,
        },
    ).assert_envelope_ok(200)
    dec = data["decision"]
    assert dec["answer"]["kind"] == "form"
    assert dec["bulk"] is False
    assert dec["answered"]["value"] == payload
    # A form is labelled by what its `decision` field chose.
    assert dec["answered"]["label"] == "Reject"


@test(
    id="F24-T1-05",
    tier=1,
    feature="F24",
    description="POST /operations/requests/submit-batch answers multiple choice decisions and persists note",
)
def test_f24_t1_05_submit_batch_all_answered(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, r1, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-bat-{uid()}",
        source=build_template_d1_choice_decision_source(f"wf-bat-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-B1", "amount": 10},
        wait_for_status="suspended",
    )
    req1, _ = get_decision_for_run(ctx.client, r1)
    r2, _ = execute_workflow(ctx, ctx.client, wf_id, inputs_data={"orderId": "ORD-B2", "amount": 20})
    req2, _ = get_decision_for_run(ctx.client, r2)

    res = ctx.client.post(
        ctx.client.runtime_path("/operations/requests/submit-batch"),
        json_body={
            "operationId": str(uuid.uuid4()),
            "answers": [
                {"decisionId": req1, "value": "approve"},
                {"decisionId": req2, "value": "send_replacement"},
            ],
            "note": "Batch OK",
        },
    )
    res.assert_live_cursor()
    data = res.assert_envelope_ok(200)
    assert len(data["answered"]) == 2
    assert data["alreadyAnswered"] == []
    assert data["invalid"] == []
    assert all(d["status"] == "answered" and d["answered"]["note"] == "Batch OK" for d in data["answered"])


@test(
    id="F24-T1-06",
    tier=1,
    feature="F24",
    description="POST /operations/requests/submit-batch partitions answered, alreadyAnswered, and invalid items",
)
def test_f24_t1_06_submit_batch_mixed_outcomes(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)

    wf_c_id, _, r_open, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-bmix-{uid()}",
        source=build_template_d1_choice_decision_source(f"wf-bmix-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-M1", "amount": 10},
        wait_for_status="suspended",
    )
    req_open, _ = get_decision_for_run(ctx.client, r_open)

    r_done, _ = execute_workflow(ctx, ctx.client, wf_c_id, inputs_data={"orderId": "ORD-M2", "amount": 20})
    req_done, _ = get_decision_for_run(ctx.client, r_done)
    ctx.client.post(
        ctx.client.runtime_path(f"/workflows/{wf_c_id}/instances/{r_done}/actions/{req_done}/submit"),
        json_body={
            "operationId": str(uuid.uuid4()),
            "requestId": req_done,
            "payload": {"decision": "approve"},
        },
    ).assert_status(200)

    r_bad, _ = execute_workflow(ctx, ctx.client, wf_c_id, inputs_data={"orderId": "ORD-M3", "amount": 30})
    req_bad, _ = get_decision_for_run(ctx.client, r_bad)

    _, _, r_form, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-bmixf-{uid()}",
        source=build_template_d2_form_decision_source(f"wf-bmixf-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-MF", "amount": 40},
        wait_for_status="suspended",
    )
    req_form, _ = get_decision_for_run(ctx.client, r_form)
    missing_id = str(uuid.uuid4())

    data = ctx.client.post(
        ctx.client.runtime_path("/operations/requests/submit-batch"),
        json_body={
            "operationId": str(uuid.uuid4()),
            "answers": [
                {"decisionId": req_open, "value": "approve"},
                {"decisionId": req_done, "value": "reject"},
                {"decisionId": req_bad, "value": "bogus_option"},
                {"decisionId": missing_id, "value": "approve"},
                {"decisionId": req_form, "value": "approve"},
            ],
        },
    ).assert_envelope_ok(200)

    assert [d["id"] for d in data["answered"]] == [req_open]
    assert [d["id"] for d in data["alreadyAnswered"]] == [req_done]
    assert data["alreadyAnswered"][0]["status"] == "answered"
    inv_map = {item["decisionId"]: item["code"] for item in data["invalid"]}
    assert set(inv_map.keys()) == {req_bad, missing_id, req_form}
    assert all(isinstance(code, str) and code for code in inv_map.values())


@test(
    id="F24-T2-01",
    tier=2,
    feature="F24",
    description="Duplicate submit with new operationId returns 409 with dual error=code=INPUT_ALREADY_ANSWERED",
)
def test_f24_t2_01_duplicate_submit_409_input_already_answered(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-dup24-{uid()}",
        source=build_template_d1_choice_decision_source(f"wf-dup24-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-DUP", "amount": 10},
        wait_for_status="suspended",
    )
    req_id, _ = get_decision_for_run(ctx.client, run_id)
    path = ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/actions/{req_id}/submit")

    ctx.client.post(
        path,
        json_body={
            "requestId": req_id,
            "operationId": str(uuid.uuid4()),
            "payload": {"decision": "approve"},
        },
    ).assert_status(200)

    dup = ctx.client.post(
        path,
        json_body={
            "requestId": req_id,
            "operationId": str(uuid.uuid4()),
            "payload": {"decision": "reject"},
        },
    )
    dup.assert_error_shape(
        409,
        expected_code="INPUT_ALREADY_ANSWERED",
        enveloped=True,
        check_both_error_and_code=True,
    )


@test(
    id="F24-T2-02",
    tier=2,
    feature="F24",
    description="Reusing same operationId with different payload returns 409 INPUT_OPERATION_CONFLICT",
)
def test_f24_t2_02_operation_conflict_409(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-conf24-{uid()}",
        source=build_template_d1_choice_decision_source(f"wf-conf24-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-CONF", "amount": 10},
        wait_for_status="suspended",
    )
    req_id, _ = get_decision_for_run(ctx.client, run_id)
    op_id = str(uuid.uuid4())
    path = ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/actions/{req_id}/submit")

    ctx.client.post(
        path,
        json_body={"requestId": req_id, "operationId": op_id, "payload": {"decision": "approve"}},
    ).assert_status(200)

    conflict = ctx.client.post(
        path,
        json_body={"requestId": req_id, "operationId": op_id, "payload": {"decision": "reject"}},
    )
    conflict.assert_error_shape(
        409,
        expected_code="INPUT_OPERATION_CONFLICT",
        enveloped=True,
        check_both_error_and_code=True,
    )


@test(
    id="F24-T2-03",
    tier=2,
    feature="F24",
    description="note exceeding 2000 chars (2001) returns INPUT_INVALID_REQUEST on single submit and submit-batch",
)
def test_f24_t2_03_note_over_2000_rejected(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-nover-{uid()}",
        source=build_template_d1_choice_decision_source(f"wf-nover-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-NOVER", "amount": 10},
        wait_for_status="suspended",
    )
    req_id, _ = get_decision_for_run(ctx.client, run_id)
    long_note = "n" * 2001

    r_single = ctx.client.post(
        ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/actions/{req_id}/submit"),
        json_body={
            "requestId": req_id,
            "operationId": str(uuid.uuid4()),
            "payload": {"decision": "approve"},
            "note": long_note,
        },
    )
    r_single.assert_error_shape(
        (400, 422),
        expected_code="INPUT_INVALID_REQUEST",
        enveloped=True,
        check_both_error_and_code=True,
    )

    r_batch = ctx.client.post(
        ctx.client.runtime_path("/operations/requests/submit-batch"),
        json_body={
            "operationId": str(uuid.uuid4()),
            "answers": [{"decisionId": req_id, "value": "approve"}],
            "note": long_note,
        },
    )
    r_batch.assert_error_shape(
        (400, 422),
        expected_code="INPUT_INVALID_REQUEST",
        enveloped=True,
        check_both_error_and_code=True,
    )

    still = ctx.client.get(ctx.client.runtime_path(f"/operations/requests/{req_id}")).assert_envelope_ok(200)
    assert still["status"] == "open"


@test(
    id="F24-T2-04",
    tier=2,
    feature="F24",
    description="submit rejects invalid enum/form payload (INPUT_INVALID_PAYLOAD) and mismatched requestId (INPUT_INVALID_REQUEST)",
)
def test_f24_t2_04_invalid_payload_and_mismatched_request_id(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-badp-{uid()}",
        source=build_template_d2_form_decision_source(f"wf-badp-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-BADP", "amount": 10},
        wait_for_status="suspended",
    )
    req_id, _ = get_decision_for_run(ctx.client, run_id)
    path = ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/actions/{req_id}/submit")

    # Missing required `reason` field
    ctx.client.post(
        path,
        json_body={
            "requestId": req_id,
            "operationId": str(uuid.uuid4()),
            "payload": {"decision": "approve"},
        },
    ).assert_error_shape(
        (400, 422),
        expected_code="INPUT_INVALID_PAYLOAD",
        enveloped=True,
        check_both_error_and_code=True,
    )

    # Mismatched requestId vs path actionId
    ctx.client.post(
        path,
        json_body={
            "requestId": str(uuid.uuid4()),
            "operationId": str(uuid.uuid4()),
            "payload": {"decision": "approve", "reason": "Valid reason"},
        },
    ).assert_error_shape(
        (400, 422),
        expected_code="INPUT_INVALID_REQUEST",
        enveloped=True,
        check_both_error_and_code=True,
    )


@test(
    id="F24-T2-05",
    tier=2,
    feature="F24",
    description="POST /operations/requests/submit-batch with 201 answers (> 200) is rejected with 400/422",
)
def test_f24_t2_05_submit_batch_over_200_rejected(ctx: TestContext) -> None:
    answers = [{"decisionId": str(uuid.uuid4()), "value": "approve"} for _ in range(201)]
    res = ctx.client.post(
        ctx.client.runtime_path("/operations/requests/submit-batch"),
        json_body={"operationId": str(uuid.uuid4()), "answers": answers},
    )
    res.assert_error_shape((400, 422), enveloped=True, check_both_error_and_code=True)


@test(
    id="F24-T2-06",
    tier=2,
    feature="F24",
    description="read_only key (403) and other_tenant_client (404/invalid) are blocked on single submit and submit-batch",
)
def test_f24_t2_06_readonly_and_cross_tenant_isolation(ctx: TestContext) -> None:
    ro = require_readonly_client(ctx)
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-iso24-{uid()}",
        source=build_template_d1_choice_decision_source(f"wf-iso24-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-ISO24", "amount": 10},
        wait_for_status="suspended",
    )
    req_id, _ = get_decision_for_run(ctx.client, run_id)

    assert_scope_denied(
        ro.post(
            ro.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/actions/{req_id}/submit"),
            json_body={
                "requestId": req_id,
                "operationId": str(uuid.uuid4()),
                "payload": {"decision": "approve"},
            },
        )
    )
    assert_scope_denied(
        ro.post(
            ro.runtime_path("/operations/requests/submit-batch"),
            json_body={
                "operationId": str(uuid.uuid4()),
                "answers": [{"decisionId": req_id, "value": "approve"}],
            },
        )
    )

    other = ctx.other_tenant_client
    other.post(
        other.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/actions/{req_id}/submit"),
        json_body={
            "requestId": req_id,
            "operationId": str(uuid.uuid4()),
            "payload": {"decision": "approve"},
        },
    ).assert_status(404)

    batch_other = other.post(
        other.runtime_path("/operations/requests/submit-batch"),
        json_body={
            "operationId": str(uuid.uuid4()),
            "answers": [{"decisionId": req_id, "value": "approve"}],
        },
    ).assert_envelope_ok(200)
    assert batch_other["answered"] == []
    assert any(item["decisionId"] == req_id for item in batch_other["invalid"])

"""E2E UI Contract Tests for Features F18–F21 (Executions, Run Detail/Steps, Lifecycle Controls, Retry)."""

from __future__ import annotations

import uuid
from datetime import datetime, timedelta, timezone
from typing import Any

from ui_contracts.runner import TestContext, test
from ui_contracts.tests._helpers_m3 import (
    LocalStepServer,
    assert_scope_denied,
    build_error_source,
    build_finish_source,
    build_template_a_multistep_source,
    build_template_b1_delay_source,
    build_template_b2_inflight_http_source,
    build_template_c_retry_step2_source,
    build_template_d1_choice_decision_source,
    create_compile_execute_workflow,
    create_workflow,
    ensure_org_dimensions_and_spaces,
    execute_workflow,
    get_decision_for_run,
    poll_instance,
    poll_instance_status,
    require_readonly_client,
    uid,
    update_and_compile_workflow,
)

RUN_SUMMARY_KEYS = (
    "id",
    "workflowId",
    "workflowName",
    "spaceId",
    "spacePath",
    "startedBy",
    "startedAt",
    "durationMs",
    "status",
    "statusText",
    "decisionId",
    "runLabel",
)

BY_DISPLAY_STATUS_KEYS = (
    "running",
    "paused",
    "suspended",
    "failed",
    "completed",
    "cancelled",
    "retrying",
    "sample",
)


# ===========================================================================
# F18 — Executions, Summary & /search compat (6 T1 + 6 T2)
# ===========================================================================


@test(
    id="F18-T1-01",
    tier=1,
    feature="F18",
    description="GET /executions?view=summary defaults range=today, newest first, RunSummary shape & Live-Cursor",
)
def test_f18_t1_01_executions_summary_defaults_and_shape(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_name = f"wf-f18-{uid()}"
    wf = create_workflow(ctx, ctx.client, name=wf_name, space_id=setup.primary_space_id)
    wf_id = str(wf["id"])
    update_and_compile_workflow(ctx.client, wf_id, build_finish_source(wf_name))

    r1, _ = execute_workflow(ctx, ctx.client, wf_id, run_label="RUN-1")
    poll_instance_status(ctx.client, r1, "completed")
    r2, _ = execute_workflow(ctx, ctx.client, wf_id, run_label="RUN-2")
    poll_instance_status(ctx.client, r2, "completed")

    res = ctx.client.get(
        ctx.client.runtime_path("/executions"),
        query={"view": "summary", "spaceId": setup.primary_space_id, "workflowId": wf_id},
    )
    res.assert_live_cursor()
    page = res.assert_page_shape()
    assert page["totalElements"] == 2
    rows = page["content"]
    assert len(rows) == 2
    for row in rows:
        for key in RUN_SUMMARY_KEYS:
            assert key in row, f"RunSummary missing {key!r}: {row!r}"
    # Newest first
    assert rows[0]["id"] == r2 and rows[1]["id"] == r1
    assert rows[0]["startedAt"] >= rows[1]["startedAt"]


@test(
    id="F18-T1-02",
    tier=1,
    feature="F18",
    description="GET /executions?view=summary show filter covers all/finished/failed/waiting/running/stopped",
)
def test_f18_t1_02_executions_show_filter(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    srv = LocalStepServer().start(ctx)

    _, _, r_fin, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-fin-{uid()}",
        source=build_finish_source(f"wf-fin-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="completed",
    )
    _, _, r_fail, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-fail-{uid()}",
        source=build_error_source(f"wf-fail-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="failed",
    )
    _, _, r_wait, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-wait-{uid()}",
        source=build_template_d1_choice_decision_source(f"wf-wait-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-SHOW", "amount": 25},
        wait_for_status="suspended",
    )
    _, _, r_paused, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-pause-{uid()}",
        source=build_template_b1_delay_source(f"wf-pause-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="running",
    )
    # A queued run also reads as running; pause the run once its delay parks it.
    poll_instance(
        ctx.client,
        r_paused,
        lambda d: d.get("executionPhase") == "suspended" or d.get("suspensionReason") == "sleeping",
    )
    ctx.client.post(ctx.client.runtime_path(f"/workflows/instances/{r_paused}/pause"), json_body={}).assert_status(200)
    poll_instance_status(ctx.client, r_paused, "paused")

    _, _, r_stopped, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-stop-{uid()}",
        source=build_template_b1_delay_source(f"wf-stop-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="running",
    )
    ctx.client.post(ctx.client.runtime_path(f"/workflows/instances/{r_stopped}/stop"), json_body={}).assert_status(200)
    poll_instance_status(ctx.client, r_stopped, "cancelled")

    _, _, r_run, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-run-{uid()}",
        source=build_template_b2_inflight_http_source(f"wf-run-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"url": srv.url("/hang")},
    )
    assert srv.hang_entered.wait(timeout=15.0), "In-flight HTTP step did not start"

    def _ids(show: str) -> set[str]:
        page = ctx.client.get(
            ctx.client.runtime_path("/executions"),
            query={"view": "summary", "spaceId": setup.primary_space_id, "show": show, "size": 200},
        ).assert_page_shape()
        return {r["id"] for r in page["content"]}

    assert {r_fin, r_fail, r_wait, r_paused, r_stopped, r_run}.issubset(_ids("all"))
    assert r_fin in _ids("completed") and r_fail not in _ids("completed")
    assert r_fail in _ids("failed") and r_fin not in _ids("failed")
    waiting_ids = _ids("suspended")
    assert r_wait in waiting_ids and r_paused in waiting_ids
    assert r_run in _ids("running")
    assert r_stopped in _ids("cancelled")


@test(
    id="F18-T1-03",
    tier=1,
    feature="F18",
    description="POST /executions/summary 8-key byDisplayStatus matches GET /executions?view=summary totals",
)
def test_f18_t1_03_summary_by_display_status_matches_list(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)

    create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-sfin-{uid()}",
        source=build_finish_source(f"wf-sfin-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="completed",
    )
    create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-sfail-{uid()}",
        source=build_error_source(f"wf-sfail-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="failed",
    )
    create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-swait-{uid()}",
        source=build_template_d1_choice_decision_source(f"wf-swait-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-SUM", "amount": 10},
        wait_for_status="suspended",
    )

    list_page = ctx.client.get(
        ctx.client.runtime_path("/executions"),
        query={"view": "summary", "spaceId": setup.primary_space_id, "range": "today", "size": 200},
    ).assert_page_shape()

    sum_res = ctx.client.post(
        ctx.client.runtime_path("/executions/summary"),
        json_body={"spaceId": setup.primary_space_id, "range": "today"},
    )
    sum_res.assert_live_cursor()
    sum_data = sum_res.assert_envelope_ok(200)
    by_disp = sum_data["byDisplayStatus"]
    for key in BY_DISPLAY_STATUS_KEYS:
        assert key in by_disp and isinstance(by_disp[key], int), f"Missing {key} in {by_disp!r}"
    assert sum(by_disp.values()) == sum_data["total"] == list_page["totalElements"]
    assert by_disp["completed"] >= 1
    assert by_disp["failed"] >= 1
    assert by_disp["suspended"] >= 1


@test(
    id="F18-T1-04",
    tier=1,
    feature="F18",
    description="spaceId and cut scoping matches identically between GET /executions?view=summary and POST /executions/summary",
)
def test_f18_t1_04_space_and_cut_parity(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    tags = [setup.tag_space_id] if setup.tag_space_id else []

    _, _, r_in, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-in-{uid()}",
        source=build_finish_source(f"wf-in-{uid()}"),
        space_id=setup.child_space_id,
        tags=tags,
        wait_for_status="completed",
    )
    _, _, r_out, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-out-{uid()}",
        source=build_finish_source(f"wf-out-{uid()}"),
        space_id=setup.other_primary_space_id,
        tags=[],
        wait_for_status="completed",
    )

    q_params: dict[str, Any] = {"view": "summary", "spaceId": setup.primary_space_id, "size": 200}
    s_body: dict[str, Any] = {"spaceId": setup.primary_space_id, "range": "today"}
    if setup.tag_space_id:
        q_params["cut"] = setup.tag_space_id
        s_body["cut"] = setup.tag_space_id

    page = ctx.client.get(ctx.client.runtime_path("/executions"), query=q_params).assert_page_shape()
    summary = ctx.client.post(ctx.client.runtime_path("/executions/summary"), json_body=s_body).assert_envelope_ok(200)

    ids = {r["id"] for r in page["content"]}
    assert r_in in ids and r_out not in ids
    assert summary["total"] == page["totalElements"]


@test(
    id="F18-T1-05",
    tier=1,
    feature="F18",
    description="GET /executions?view=summary supports range=yesterday, 7d, and custom",
)
def test_f18_t1_05_range_yesterday_7d_custom(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, run_id, detail = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-rng-{uid()}",
        source=build_finish_source(f"wf-rng-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="completed",
    )
    assert detail is not None

    yest = ctx.client.get(
        ctx.client.runtime_path("/executions"),
        query={"view": "summary", "workflowId": wf_id, "range": "yesterday"},
    ).assert_page_shape()
    assert yest["totalElements"] == 0

    week = ctx.client.get(
        ctx.client.runtime_path("/executions"),
        query={"view": "summary", "workflowId": wf_id, "range": "7d"},
    ).assert_page_shape()
    assert any(r["id"] == run_id for r in week["content"])

    now = datetime.now(timezone.utc)
    custom = ctx.client.get(
        ctx.client.runtime_path("/executions"),
        query={
            "view": "summary",
            "workflowId": wf_id,
            "range": "custom",
            "createdFrom": (now - timedelta(hours=1)).isoformat(),
            "createdTo": (now + timedelta(hours=1)).isoformat(),
        },
    ).assert_page_shape()
    assert any(r["id"] == run_id for r in custom["content"])


@test(
    id="F18-T1-06",
    tier=1,
    feature="F18",
    description="GET /api/runtime/search?q= returns spaces, workflows, runs (<= 8 each) and matches exact run ID",
)
def test_f18_t1_06_search_compat_buckets_and_exact_run_id(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    prefix = f"srch{uid()}"
    # Create a uniquely named space under primary_space_id
    sp_res = ctx.client.post(
        ctx.client.runtime_path("/spaces"),
        json_body={"name": f"{prefix}-Space", "parentId": setup.primary_space_id},
    )
    sp_id = str(sp_res.assert_envelope_ok(201)["id"])

    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"{prefix}-Workflow",
        source=build_finish_source(f"{prefix}-Workflow"),
        space_id=sp_id,
        run_label=f"{prefix}-Run",
        wait_for_status="completed",
    )

    by_prefix_res = ctx.client.get(ctx.client.runtime_path("/search"), query={"q": prefix})
    by_prefix_res.assert_live_cursor()
    by_prefix = by_prefix_res.assert_envelope_ok(200)
    assert len(by_prefix["spaces"]) <= 8 and any(s["id"] == sp_id for s in by_prefix["spaces"])
    assert len(by_prefix["workflows"]) <= 8 and any(w["id"] == wf_id for w in by_prefix["workflows"])
    assert len(by_prefix["runs"]) <= 8 and any(r["id"] == run_id for r in by_prefix["runs"])

    by_id_res = ctx.client.get(ctx.client.runtime_path("/search"), query={"q": run_id})
    by_id_res.assert_live_cursor()
    by_id = by_id_res.assert_envelope_ok(200)
    assert any(r["id"] == run_id for r in by_id["runs"])


@test(
    id="F18-T2-01",
    tier=2,
    feature="F18",
    description="GET /executions?view=summary&size=1000 clamps size to 200; omitting view=summary keeps legacy shape",
)
def test_f18_t2_01_size_clamp_vs_legacy_executions(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-leg-{uid()}",
        source=build_finish_source(f"wf-leg-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="completed",
    )

    sum_res = ctx.client.get(
        ctx.client.runtime_path("/executions"),
        query={"view": "summary", "size": 1000},
    )
    sum_res.assert_live_cursor()
    page = sum_res.assert_page_shape(max_size=200)
    assert page["size"] == 200

    legacy_res = ctx.client.get(
        ctx.client.runtime_path("/executions"),
        query={"workflowId": wf_id},
    )
    legacy_page = legacy_res.assert_page_shape()
    assert any(r.get("id") == run_id for r in legacy_page["content"])


@test(
    id="F18-T2-02",
    tier=2,
    feature="F18",
    description="POST /executions/summary rejects status, page, size, sortBy, and unknown keys with 422",
)
def test_f18_t2_02_summary_rejects_unknown_fields_422(ctx: TestContext) -> None:
    for bad_key, bad_val in (
        ("status", "completed"),
        ("page", 0),
        ("size", 50),
        ("sortBy", "createdAt"),
        ("unexpectedField", "x"),
    ):
        res = ctx.client.post(
            ctx.client.runtime_path("/executions/summary"),
            json_body={bad_key: bad_val},
        )
        res.assert_status((400, 422))


@test(
    id="F18-T2-03",
    tier=2,
    feature="F18",
    description="GET /search caps each bucket at 8 and returns empty buckets on non-matching query",
)
def test_f18_t2_03_search_caps_at_8_and_empty_match(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    prefix = f"cap8_{uid()}"
    for i in range(9):
        create_workflow(ctx, ctx.client, name=f"{prefix}_{i}", space_id=setup.primary_space_id)

    res = ctx.client.get(ctx.client.runtime_path("/search"), query={"q": prefix})
    res.assert_live_cursor()
    data = res.assert_envelope_ok(200)
    assert len(data["workflows"]) == 8
    assert len(data["spaces"]) <= 8
    assert len(data["runs"]) <= 8

    empty = ctx.client.get(
        ctx.client.runtime_path("/search"),
        query={"q": f"__no_match_{uid()}__"},
    ).assert_envelope_ok(200)
    assert empty == {"spaces": [], "workflows": [], "connections": [], "runs": []}


@test(
    id="F18-T2-04",
    tier=2,
    feature="F18",
    description="Invalid show/range/status params on GET /executions return 400/422 (never 500)",
)
def test_f18_t2_04_invalid_query_params(ctx: TestContext) -> None:
    for query in (
        {"view": "summary", "show": "bogus_status"},
        {"view": "summary", "range": "last_decade"},
        {"status": "bogus_legacy_status"},
    ):
        res = ctx.client.get(ctx.client.runtime_path("/executions"), query=query)
        res.assert_status((400, 422))


@test(
    id="F18-T2-05",
    tier=2,
    feature="F18",
    description="read_only API key can read GET /executions, POST /executions/summary, and GET /search (200)",
)
def test_f18_t2_05_readonly_key_allowed_all_reads(ctx: TestContext) -> None:
    ro = require_readonly_client(ctx)
    ro.get(ro.runtime_path("/executions"), query={"view": "summary"}).assert_status(200)
    ro.post(ro.runtime_path("/executions/summary"), json_body={"range": "today"}).assert_status(200)
    ro.get(ro.runtime_path("/search"), query={"q": "test"}).assert_status(200)


@test(
    id="F18-T2-06",
    tier=2,
    feature="F18",
    description="Cross-tenant isolation hides primary runs from other_tenant_client across executions, summary, and search",
)
def test_f18_t2_06_cross_tenant_isolation(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    label = f"ISO-{uid()}"
    _, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-tiso-{uid()}",
        source=build_finish_source(f"wf-tiso-{uid()}"),
        space_id=setup.primary_space_id,
        run_label=label,
        wait_for_status="completed",
    )
    other = ctx.other_tenant_client

    page = other.get(
        other.runtime_path("/executions"),
        query={"view": "summary", "search": label},
    ).assert_page_shape()
    assert not any(r.get("id") == run_id for r in page["content"])

    summary = other.post(
        other.runtime_path("/executions/summary"),
        json_body={"runLabel": label},
    ).assert_envelope_ok(200)
    assert summary["total"] == 0

    srch = other.get(other.runtime_path("/search"), query={"q": run_id}).assert_envelope_ok(200)
    assert not any(r.get("id") == run_id for r in srch["runs"])


# ===========================================================================
# F19 — Run Detail & Steps (6 T1 + 6 T2)
# ===========================================================================


@test(
    id="F19-T1-01",
    tier=1,
    feature="F19",
    description="GET /workflows/instances/{id} returns full RunDetail with inputs included by default",
)
def test_f19_t1_01_run_detail_includes_inputs_by_default(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, version, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-f19-{uid()}",
        source=build_template_a_multistep_source(f"wf-f19-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"order": "ORD-F19-1", "takeMain": True},
        run_label="ORD-F19-1",
        wait_for_status="completed",
    )

    res = ctx.client.get(ctx.client.runtime_path(f"/workflows/instances/{run_id}"))
    res.assert_live_cursor()
    detail = res.assert_envelope_ok(200)

    assert detail["id"] == run_id
    assert detail["workflowId"] == wf_id
    assert detail["spaceId"] == setup.primary_space_id
    assert detail["status"] == "completed"
    assert detail["version"] == version
    assert isinstance(detail["durationMs"], int) and detail["durationMs"] >= 0
    assert detail["terminationType"] == "normal_completion"
    assert detail["executionPhase"] is None
    assert detail["failedStep"] is None
    assert detail["runLabel"] == "ORD-F19-1"
    assert isinstance(detail.get("inputs"), dict), f"inputs must not be elided: {detail!r}"
    assert detail["inputs"]["data"]["order"] == "ORD-F19-1"


@test(
    id="F19-T1-02",
    tier=1,
    feature="F19",
    description="GET /workflows/{wfId}/instances/{id}/steps defaults to ascending order by step number",
)
def test_f19_t1_02_steps_default_ascending(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-steps-asc-{uid()}",
        source=build_template_a_multistep_source(f"wf-steps-asc-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"order": "ORD-ASC", "takeMain": True},
        wait_for_status="completed",
    )

    res = ctx.client.get(ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/steps"))
    res.assert_live_cursor()
    data = res.assert_envelope_ok(200)
    steps = data["steps"]
    # `init-state`, `main-finish`, then the untaken branch's `alt-log` and
    # `alt-finish`: a conditional is no step of its own.
    assert [s["number"] for s in steps] == [1, 2, 3, 4]
    for step in steps[:2]:
        assert step["status"] == "completed"
        assert step["startedAt"] is not None
        assert isinstance(step["durationMs"], int) and step["durationMs"] >= 0
        assert isinstance(step["attempts"], list)
        assert step["kindLabel"]


@test(
    id="F19-T1-03",
    tier=1,
    feature="F19",
    description="GET .../steps includes unreached graph branch steps with status not_run and null/empty fields",
)
def test_f19_t1_03_steps_include_unreached_not_run(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-unreach-{uid()}",
        source=build_template_a_multistep_source(f"wf-unreach-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"order": "ORD-NR", "takeMain": True},
        wait_for_status="completed",
    )

    data = ctx.client.get(
        ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/steps")
    ).assert_envelope_ok(200)
    by_id = {s["stepId"]: s for s in data["steps"]}
    for unreached_id in ("alt-log", "alt-finish"):
        step = by_id[unreached_id]
        assert step["status"] == "not_run"
        assert step["startedAt"] is None
        assert step["durationMs"] is None
        assert step["inputs"] is None
        assert step["outputs"] is None
        assert step["error"] is None
        assert step["attempts"] == []


@test(
    id="F19-T1-04",
    tier=1,
    feature="F19",
    description="GET .../steps?sortOrder=desc explicitly returns steps in descending step number order",
)
def test_f19_t1_04_steps_explicit_sort_desc(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-desc-{uid()}",
        source=build_template_a_multistep_source(f"wf-desc-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"order": "ORD-DESC", "takeMain": True},
        wait_for_status="completed",
    )

    res = ctx.client.get(
        ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/steps"),
        query={"sortOrder": "desc"},
    )
    res.assert_live_cursor()
    steps = res.assert_envelope_ok(200)["steps"]
    assert [s["number"] for s in steps] == [4, 3, 2, 1]


@test(
    id="F19-T1-05",
    tier=1,
    feature="F19",
    description="Failed step-2 RunDetail & RunStep report failedStep=2, error, attempts, kindLabel, and not_run step 3",
)
def test_f19_t1_05_failed_step2_detail_and_steps(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    srv = LocalStepServer(fail_step2=True).start(ctx)
    wf_id, _, run_id, detail = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-fail2-{uid()}",
        source=build_template_c_retry_step2_source(f"wf-fail2-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"step1Url": srv.url("/step1"), "step2Url": srv.url("/step2")},
        wait_for_status="failed",
    )
    assert detail is not None
    assert detail["status"] == "failed"
    assert detail["failedStep"] == 2
    assert "2" in str(detail["statusText"]) or "fail" in str(detail["statusText"]).lower()

    steps = ctx.client.get(
        ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/steps")
    ).assert_envelope_ok(200)["steps"]
    assert [s["status"] for s in steps] == ["completed", "failed", "not_run"]
    assert steps[1]["error"] is not None
    assert steps[1]["kindLabel"]
    assert "connection" in steps[1]
    assert isinstance(steps[1]["attempts"], list) and len(steps[1]["attempts"]) >= 1
    assert steps[1]["attempts"][0]["outcome"] == "failed"


@test(
    id="F19-T1-06",
    tier=1,
    feature="F19",
    description="Parked WaitForSignal RunDetail exposes waiting status, decisionId, suspended phase, waiting_signal reason",
)
def test_f19_t1_06_waiting_run_detail(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    _, _, run_id, detail = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-wdet-{uid()}",
        source=build_template_d1_choice_decision_source(f"wf-wdet-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-WAIT", "amount": 50},
        wait_for_status="suspended",
    )
    assert detail is not None
    assert detail["status"] == "suspended"
    assert detail["durationMs"] is None
    assert isinstance(detail["decisionId"], str) and detail["decisionId"]
    assert detail["executionPhase"] == "suspended"
    assert detail["suspensionReason"] == "waiting_signal"


@test(
    id="F19-T2-01",
    tier=2,
    feature="F19",
    description="Unknown instance UUID returns 404 not_found on RunDetail and steps",
)
def test_f19_t2_01_unknown_uuid_404(ctx: TestContext) -> None:
    wf = create_workflow(ctx, ctx.client, name=f"wf-404-{uid()}")
    unknown = str(uuid.uuid4())
    ctx.client.get(ctx.client.runtime_path(f"/workflows/instances/{unknown}")).assert_error_shape(
        404, expected_code="not_found", enveloped=True
    )
    ctx.client.get(
        ctx.client.runtime_path(f"/workflows/{wf['id']}/instances/{unknown}/steps")
    ).assert_error_shape(404, expected_code="not_found", enveloped=True)


@test(
    id="F19-T2-02",
    tier=2,
    feature="F19",
    description="Malformed instance UUID returns 400 on RunDetail and steps",
)
def test_f19_t2_02_malformed_uuid_400(ctx: TestContext) -> None:
    wf = create_workflow(ctx, ctx.client, name=f"wf-400-{uid()}")
    ctx.client.get(ctx.client.runtime_path("/workflows/instances/not-a-uuid")).assert_error_shape(
        400, enveloped=True
    )
    ctx.client.get(
        ctx.client.runtime_path(f"/workflows/{wf['id']}/instances/not-a-uuid/steps")
    ).assert_error_shape(400, enveloped=True)


@test(
    id="F19-T2-03",
    tier=2,
    feature="F19",
    description="Cross-tenant isolation hides primary RunDetail and steps from other_tenant_client (404)",
)
def test_f19_t2_03_cross_tenant_isolation(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-iso19-{uid()}",
        source=build_finish_source(f"wf-iso19-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="completed",
    )
    other = ctx.other_tenant_client
    other.get(other.runtime_path(f"/workflows/instances/{run_id}")).assert_error_shape(
        404, expected_code="not_found", enveloped=True
    )
    other.get(other.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/steps")).assert_error_shape(
        404, expected_code="not_found", enveloped=True
    )


@test(
    id="F19-T2-04",
    tier=2,
    feature="F19",
    description="read_only API key is permitted GET /workflows/instances/{id} and GET .../steps (200)",
)
def test_f19_t2_04_readonly_key_allowed(ctx: TestContext) -> None:
    ro = require_readonly_client(ctx)
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-ro19-{uid()}",
        source=build_finish_source(f"wf-ro19-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="completed",
    )

    r1 = ro.get(ro.runtime_path(f"/workflows/instances/{run_id}"))
    r1.assert_status(200)
    r1.assert_live_cursor()
    r2 = ro.get(ro.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/steps"))
    r2.assert_status(200)
    r2.assert_live_cursor()


@test(
    id="F19-T2-05",
    tier=2,
    feature="F19",
    description="GET .../steps?limit=2&offset=1 paginates ascending step list accurately",
)
def test_f19_t2_05_steps_pagination_limit_offset(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-pg19-{uid()}",
        source=build_template_a_multistep_source(f"wf-pg19-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"order": "ORD-PG", "takeMain": True},
        wait_for_status="completed",
    )

    data = ctx.client.get(
        ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/steps"),
        query={"limit": 2, "offset": 1},
    ).assert_envelope_ok(200)
    assert data["limit"] == 2
    assert data["offset"] == 1
    assert data["count"] == 2
    assert data["totalCount"] == 4
    assert [s["number"] for s in data["steps"]] == [2, 3]


@test(
    id="F19-T2-06",
    tier=2,
    feature="F19",
    description="Unauthenticated GET /workflows/instances/{id} returns 401",
)
def test_f19_t2_06_unauthenticated_401(ctx: TestContext) -> None:
    res = ctx.client.get(
        ctx.client.runtime_path(f"/workflows/instances/{uuid.uuid4()}"),
        headers={"Authorization": "Bearer rt_invalid_e2e_token"},
        include_auth=False,
    )
    res.assert_status(401)


# ===========================================================================
# F20 — Run Lifecycle Controls: pause, resume, stop, replay (6 T1 + 6 T2)
# ===========================================================================


@test(
    id="F20-T1-01",
    tier=1,
    feature="F20",
    description="POST /workflows/instances/{id}/pause pauses parked durable Delay run (outcome=applied)",
)
def test_f20_t1_01_pause_durable_delay_run(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    _, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-pause-{uid()}",
        source=build_template_b1_delay_source(f"wf-pause-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="running",
    )
    # Allow Delay step to park in suspended state before pausing
    poll_instance(
        ctx.client,
        run_id,
        lambda d: d.get("executionPhase") == "suspended" or d.get("suspensionReason") == "sleeping",
    )

    res = ctx.client.post(ctx.client.runtime_path(f"/workflows/instances/{run_id}/pause"), json_body={})
    res.assert_live_cursor()
    data = res.assert_envelope_ok(200)
    assert data["outcome"] == "applied"

    detail = poll_instance_status(ctx.client, run_id, "paused")
    assert detail["suspensionReason"] == "paused"
    assert detail["executionPhase"] == "paused"


@test(
    id="F20-T1-02",
    tier=1,
    feature="F20",
    description="POST /workflows/instances/{id}/resume resumes a paused run (outcome=applied)",
)
def test_f20_t1_02_resume_paused_run(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    _, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-res-{uid()}",
        source=build_template_b1_delay_source(f"wf-res-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="running",
    )
    poll_instance(
        ctx.client,
        run_id,
        lambda d: d.get("executionPhase") == "suspended" or d.get("suspensionReason") == "sleeping",
    )
    ctx.client.post(ctx.client.runtime_path(f"/workflows/instances/{run_id}/pause"), json_body={}).assert_status(200)
    poll_instance_status(ctx.client, run_id, "paused")

    res = ctx.client.post(ctx.client.runtime_path(f"/workflows/instances/{run_id}/resume"), json_body={})
    res.assert_live_cursor()
    data = res.assert_envelope_ok(200)
    assert data["outcome"] == "applied"
    detail = poll_instance(ctx.client, run_id, lambda d: d.get("status") != "paused")
    assert detail["status"] != "paused"


@test(
    id="F20-T1-03",
    tier=1,
    feature="F20",
    description="POST /workflows/instances/{id}/stop cancels an in-flight HTTP run (status=stopped, user_initiated)",
)
def test_f20_t1_03_stop_inflight_http_run(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    srv = LocalStepServer().start(ctx)
    _, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-stoph-{uid()}",
        source=build_template_b2_inflight_http_source(f"wf-stoph-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"url": srv.url("/hang")},
    )
    assert srv.hang_entered.wait(timeout=15.0), "In-flight HTTP step did not enter /hang"

    res = ctx.client.post(ctx.client.runtime_path(f"/workflows/instances/{run_id}/stop"), json_body={})
    res.assert_live_cursor()
    data = res.assert_envelope_ok(200)
    assert data["outcome"] in ("applied", "requested")

    detail = poll_instance_status(ctx.client, run_id, "cancelled")
    assert detail["terminationType"] == "user_initiated"


@test(
    id="F20-T1-04",
    tier=1,
    feature="F20",
    description="POST /workflows/instances/{id}/replay creates new instanceId inheriting runLabel and inputs",
)
def test_f20_t1_04_replay_completed_run(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, orig_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-rep-{uid()}",
        source=build_template_a_multistep_source(f"wf-rep-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"order": "ORD-REPLAY", "takeMain": True},
        run_label="REPLAY-LBL",
        wait_for_status="completed",
    )

    res = ctx.client.post(ctx.client.runtime_path(f"/workflows/instances/{orig_id}/replay"), json_body={})
    res.assert_live_cursor()
    data = res.assert_envelope_ok(200)
    new_id = str(data["instanceId"])
    assert new_id != orig_id
    assert data["workflowId"] == wf_id

    new_detail = poll_instance_status(ctx.client, new_id, "completed")
    assert new_detail["runLabel"] == "REPLAY-LBL"
    assert new_detail["inputs"]["data"] == {"order": "ORD-REPLAY", "takeMain": True}


@test(
    id="F20-T1-05",
    tier=1,
    feature="F20",
    description="POST /workflows/instances/{id}/pause is idempotent (outcome=unchanged) when already paused",
)
def test_f20_t1_05_pause_idempotent_when_already_paused(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    _, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-pidem-{uid()}",
        source=build_template_b1_delay_source(f"wf-pidem-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="running",
    )
    poll_instance(
        ctx.client,
        run_id,
        lambda d: d.get("executionPhase") == "suspended" or d.get("suspensionReason") == "sleeping",
    )
    ctx.client.post(ctx.client.runtime_path(f"/workflows/instances/{run_id}/pause"), json_body={}).assert_status(200)
    poll_instance_status(ctx.client, run_id, "paused")

    res2 = ctx.client.post(ctx.client.runtime_path(f"/workflows/instances/{run_id}/pause"), json_body={})
    res2.assert_live_cursor()
    data2 = res2.assert_envelope_ok(200)
    assert data2["outcome"] == "unchanged"


@test(
    id="F20-T1-06",
    tier=1,
    feature="F20",
    description="POST .../stop on waiting WaitForSignal run cleans up open decision and removes it from queues",
)
def test_f20_t1_06_stop_waiting_run_cleans_up_decision(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-stopw-{uid()}",
        source=build_template_d1_choice_decision_source(f"wf-stopw-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-STOPW", "amount": 40},
        wait_for_status="suspended",
    )
    req_id, _ = get_decision_for_run(ctx.client, run_id)

    stop_res = ctx.client.post(ctx.client.runtime_path(f"/workflows/instances/{run_id}/stop"), json_body={})
    stop_res.assert_live_cursor()
    assert stop_res.assert_envelope_ok(200)["outcome"] == "applied"
    poll_instance_status(ctx.client, run_id, "cancelled")

    dec_after = ctx.client.get(ctx.client.runtime_path(f"/operations/requests/{req_id}"))
    if dec_after.status == 200:
        assert dec_after.assert_envelope_ok(200)["status"] != "open"
    else:
        dec_after.assert_status(404)

    sub_after = ctx.client.post(
        ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/actions/{req_id}/submit"),
        json_body={
            "operationId": str(uuid.uuid4()),
            "requestId": req_id,
            "payload": {"decision": "approve"},
        },
    )
    sub_after.assert_status((404, 409))

    q_items = ctx.client.get(
        ctx.client.runtime_path("/operations/queues"),
        query={"for": "team"},
    ).assert_envelope_ok(200)["items"]
    assert not any(q.get("workflowId") == wf_id for q in q_items)


@test(
    id="F20-T2-01",
    tier=2,
    feature="F20",
    description="POST .../pause and POST .../stop on terminal (finished/stopped) runs return 409 not_live",
)
def test_f20_t2_01_pause_and_stop_on_terminal_409_not_live(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    _, _, fin_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-term-{uid()}",
        source=build_finish_source(f"wf-term-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="completed",
    )
    for action in ("pause", "stop"):
        ctx.client.post(
            ctx.client.runtime_path(f"/workflows/instances/{fin_id}/{action}"), json_body={}
        ).assert_error_shape(409, expected_code="not_live", enveloped=True)

    _, _, stop_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-term2-{uid()}",
        source=build_template_b1_delay_source(f"wf-term2-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="running",
    )
    ctx.client.post(ctx.client.runtime_path(f"/workflows/instances/{stop_id}/stop"), json_body={}).assert_status(200)
    poll_instance_status(ctx.client, stop_id, "cancelled")

    for action in ("pause", "stop"):
        ctx.client.post(
            ctx.client.runtime_path(f"/workflows/instances/{stop_id}/{action}"), json_body={}
        ).assert_error_shape(409, expected_code="not_live", enveloped=True)


@test(
    id="F20-T2-02",
    tier=2,
    feature="F20",
    description="POST .../resume on running/sleeping, waiting, and finished runs returns 409 not_paused",
)
def test_f20_t2_02_resume_non_paused_409_not_paused(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    _, _, r_fin, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-npf-{uid()}",
        source=build_finish_source(f"wf-npf-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="completed",
    )
    _, _, r_sleep, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-nps-{uid()}",
        source=build_template_b1_delay_source(f"wf-nps-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="running",
    )
    _, _, r_wait, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-npw-{uid()}",
        source=build_template_d1_choice_decision_source(f"wf-npw-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-NP", "amount": 10},
        wait_for_status="suspended",
    )

    for rid in (r_fin, r_sleep, r_wait):
        ctx.client.post(
            ctx.client.runtime_path(f"/workflows/instances/{rid}/resume"), json_body={}
        ).assert_error_shape(409, expected_code="not_paused", enveloped=True)


@test(
    id="F20-T2-03",
    tier=2,
    feature="F20",
    description="read_only API key is denied pause, resume, stop, and replay (403 API_KEY_SCOPE_DENIED)",
)
def test_f20_t2_03_readonly_key_scope_enforced(ctx: TestContext) -> None:
    ro = require_readonly_client(ctx)
    setup = ensure_org_dimensions_and_spaces(ctx)
    _, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-ro20-{uid()}",
        source=build_template_b1_delay_source(f"wf-ro20-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="running",
    )
    for action in ("pause", "resume", "stop", "replay"):
        res = ro.post(ro.runtime_path(f"/workflows/instances/{run_id}/{action}"), json_body={})
        assert_scope_denied(res)


@test(
    id="F20-T2-04",
    tier=2,
    feature="F20",
    description="Cross-tenant isolation blocks pause/resume/stop/replay from other_tenant_client (404)",
)
def test_f20_t2_04_cross_tenant_isolation(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    _, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-iso20-{uid()}",
        source=build_template_b1_delay_source(f"wf-iso20-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="running",
    )
    other = ctx.other_tenant_client
    for action in ("pause", "resume", "stop", "replay"):
        other.post(
            other.runtime_path(f"/workflows/instances/{run_id}/{action}"), json_body={}
        ).assert_error_shape(404, expected_code="not_found", enveloped=True)


@test(
    id="F20-T2-05",
    tier=2,
    feature="F20",
    description="Unknown UUID returns 404 not_found and malformed UUID returns 400 on lifecycle controls",
)
def test_f20_t2_05_unknown_and_malformed_uuid(ctx: TestContext) -> None:
    unknown = str(uuid.uuid4())
    for action in ("pause", "resume", "stop", "replay"):
        ctx.client.post(
            ctx.client.runtime_path(f"/workflows/instances/{unknown}/{action}"), json_body={}
        ).assert_error_shape(404, expected_code="not_found", enveloped=True)
        ctx.client.post(
            ctx.client.runtime_path(f"/workflows/instances/not-a-uuid/{action}"), json_body={}
        ).assert_error_shape(400, enveloped=True)


@test(
    id="F20-T2-06",
    tier=2,
    feature="F20",
    description="POST .../replay uses latest compiled workflow version (v2) while retaining original inputs and runLabel",
)
def test_f20_t2_06_replay_uses_latest_compiled_version(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_name = f"wf-repv2-{uid()}"
    wf_id, v1, orig_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=wf_name,
        source=build_template_a_multistep_source(wf_name),
        space_id=setup.primary_space_id,
        inputs_data={"order": "ORD-V2", "takeMain": True},
        run_label="LBL-V2",
        wait_for_status="completed",
    )
    assert v1 >= 1

    # Save and compile v2
    v1_source = build_template_a_multistep_source(wf_name)
    v2_source = v1_source.replace('"Initialize Order State"', '"Initialize Order State V2"')
    assert v2_source != v1_source
    v2 = update_and_compile_workflow(ctx.client, wf_id, v2_source)
    assert v2 == v1 + 1

    rep = ctx.client.post(
        ctx.client.runtime_path(f"/workflows/instances/{orig_id}/replay"), json_body={}
    ).assert_envelope_ok(200)
    new_id = str(rep["instanceId"])
    detail = poll_instance_status(ctx.client, new_id, "completed")
    assert detail["version"] == v2
    assert detail["runLabel"] == "LBL-V2"
    assert detail["inputs"]["data"] == {"order": "ORD-V2", "takeMain": True}


# ===========================================================================
# F21 — Run Retry from Step: POST .../instances/{id}/retry (6 T1 + 6 T2)
# ===========================================================================


@test(
    id="F21-T1-01",
    tier=1,
    feature="F21",
    description="POST .../retry {fromStep: 2} returns 202 RunDetail with same id, status=retrying, retriedFromStep=2",
)
def test_f21_t1_01_retry_from_step2_returns_202_retrying(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    srv = LocalStepServer(fail_step2=True).start(ctx)
    _, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-r202-{uid()}",
        source=build_template_c_retry_step2_source(f"wf-r202-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"step1Url": srv.url("/step1"), "step2Url": srv.url("/step2")},
        wait_for_status="failed",
    )
    assert srv.step1_hits == 1 and srv.step2_hits == 1

    srv.fail_step2 = False
    res = ctx.client.post(
        ctx.client.runtime_path(f"/workflows/instances/{run_id}/retry"),
        json_body={"fromStep": 2},
    )
    res.assert_live_cursor()
    data = res.assert_envelope_ok(202)
    assert data["id"] == run_id
    assert data["status"] == "retrying"
    assert data["retriedFromStep"] == 2
    assert isinstance(data["retriedAt"], str) and data["retriedAt"]
    poll_instance_status(ctx.client, run_id, "completed")


@test(
    id="F21-T1-02",
    tier=1,
    feature="F21",
    description="Retry from step 2 preserves step 1 checkpoint (step1_hits==1) and finishes step 2 & 3",
)
def test_f21_t1_02_retry_from_step2_preserves_step1_checkpoint(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    srv = LocalStepServer(fail_step2=True).start(ctx)
    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-rckpt-{uid()}",
        source=build_template_c_retry_step2_source(f"wf-rckpt-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"step1Url": srv.url("/step1"), "step2Url": srv.url("/step2")},
        wait_for_status="failed",
    )
    assert srv.step1_hits == 1 and srv.step2_hits == 1

    srv.fail_step2 = False
    ctx.client.post(
        ctx.client.runtime_path(f"/workflows/instances/{run_id}/retry"),
        json_body={"fromStep": 2},
    ).assert_status(202)

    detail = poll_instance_status(ctx.client, run_id, "completed")
    assert detail["failedStep"] is None
    assert srv.step1_hits == 1, f"Step 1 should NOT re-execute on retry fromStep=2; hits={srv.step1_hits}"
    assert srv.step2_hits == 2

    steps = ctx.client.get(
        ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/steps")
    ).assert_envelope_ok(200)["steps"]
    assert [s["status"] for s in steps] == ["completed", "completed", "completed"]


@test(
    id="F21-T1-03",
    tier=1,
    feature="F21",
    description="Retry from step 1 truncates step 1 checkpoint and re-executes step 1 and step 2",
)
def test_f21_t1_03_retry_from_step1_truncates_checkpoints(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    srv = LocalStepServer(fail_step2=True).start(ctx)
    _, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-rstep1-{uid()}",
        source=build_template_c_retry_step2_source(f"wf-rstep1-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"step1Url": srv.url("/step1"), "step2Url": srv.url("/step2")},
        wait_for_status="failed",
    )
    assert srv.step1_hits == 1 and srv.step2_hits == 1

    srv.fail_step2 = False
    res = ctx.client.post(
        ctx.client.runtime_path(f"/workflows/instances/{run_id}/retry"),
        json_body={"fromStep": 1},
    )
    data = res.assert_envelope_ok(202)
    assert data["retriedFromStep"] == 1
    poll_instance_status(ctx.client, run_id, "completed")
    assert srv.step1_hits == 2
    assert srv.step2_hits == 2


@test(
    id="F21-T1-04",
    tier=1,
    feature="F21",
    description="Run that fails again after first retry can be retried a second time and completes",
)
def test_f21_t1_04_re_retry_after_second_failure(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    srv = LocalStepServer(fail_step2=True).start(ctx)
    _, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-r2x-{uid()}",
        source=build_template_c_retry_step2_source(f"wf-r2x-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"step1Url": srv.url("/step1"), "step2Url": srv.url("/step2")},
        wait_for_status="failed",
    )

    # First retry while step2 still fails
    r1 = ctx.client.post(
        ctx.client.runtime_path(f"/workflows/instances/{run_id}/retry"),
        json_body={"fromStep": 2},
    ).assert_envelope_ok(202)
    first_retried_at = r1["retriedAt"]
    poll_instance_status(ctx.client, run_id, "failed")

    # Second retry after fixing step2
    srv.fail_step2 = False
    r2 = ctx.client.post(
        ctx.client.runtime_path(f"/workflows/instances/{run_id}/retry"),
        json_body={"fromStep": 2},
    ).assert_envelope_ok(202)
    assert r2["retriedAt"] >= first_retried_at
    poll_instance_status(ctx.client, run_id, "completed")
    assert srv.step1_hits == 1
    assert srv.step2_hits == 3


@test(
    id="F21-T1-05",
    tier=1,
    feature="F21",
    description="GET /workflows/instances/{id} after retry completion preserves retriedAt, retriedFromStep, and inputs",
)
def test_f21_t1_05_run_detail_preserves_retry_metadata(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    srv = LocalStepServer(fail_step2=True).start(ctx)
    _, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-rmeta-{uid()}",
        source=build_template_c_retry_step2_source(f"wf-rmeta-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"step1Url": srv.url("/step1"), "step2Url": srv.url("/step2")},
        wait_for_status="failed",
    )
    srv.fail_step2 = False
    ctx.client.post(
        ctx.client.runtime_path(f"/workflows/instances/{run_id}/retry"),
        json_body={"fromStep": 2},
    ).assert_status(202)
    poll_instance_status(ctx.client, run_id, "completed")

    detail = ctx.client.get(
        ctx.client.runtime_path(f"/workflows/instances/{run_id}")
    ).assert_envelope_ok(200)
    assert detail["retriedFromStep"] == 2
    assert isinstance(detail["retriedAt"], str) and detail["retriedAt"]
    assert detail["inputs"]["data"]["step1Url"] == srv.url("/step1")


@test(
    id="F21-T1-06",
    tier=1,
    feature="F21",
    description="GET .../steps on retried run records >= 2 attempts on step 2 (failed then finished)",
)
def test_f21_t1_06_step_attempts_record_failed_and_finished(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    srv = LocalStepServer(fail_step2=True).start(ctx)
    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-ratt-{uid()}",
        source=build_template_c_retry_step2_source(f"wf-ratt-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"step1Url": srv.url("/step1"), "step2Url": srv.url("/step2")},
        wait_for_status="failed",
    )
    srv.fail_step2 = False
    ctx.client.post(
        ctx.client.runtime_path(f"/workflows/instances/{run_id}/retry"),
        json_body={"fromStep": 2},
    ).assert_status(202)
    poll_instance_status(ctx.client, run_id, "completed")

    steps = ctx.client.get(
        ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/steps")
    ).assert_envelope_ok(200)["steps"]
    attempts = steps[1]["attempts"]
    assert len(attempts) >= 2, f"Expected >= 2 attempts on retried step 2, got {attempts!r}"
    assert attempts[0]["outcome"] == "failed"
    assert attempts[-1]["outcome"] == "completed"


@test(
    id="F21-T2-01",
    tier=2,
    feature="F21",
    description="POST .../retry on non-failed runs (finished, sleeping, waiting, stopped) returns 409 not_failed",
)
def test_f21_t2_01_retry_non_failed_409_not_failed(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    _, _, r_fin, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-nff-{uid()}",
        source=build_finish_source(f"wf-nff-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="completed",
    )
    _, _, r_sleep, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-nfs-{uid()}",
        source=build_template_b1_delay_source(f"wf-nfs-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="running",
    )
    _, _, r_wait, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-nfw-{uid()}",
        source=build_template_d1_choice_decision_source(f"wf-nfw-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-NF", "amount": 10},
        wait_for_status="suspended",
    )
    _, _, r_stop, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-nfst-{uid()}",
        source=build_template_b1_delay_source(f"wf-nfst-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="running",
    )
    ctx.client.post(ctx.client.runtime_path(f"/workflows/instances/{r_stop}/stop"), json_body={}).assert_status(200)
    poll_instance_status(ctx.client, r_stop, "cancelled")

    for rid in (r_fin, r_sleep, r_wait, r_stop):
        ctx.client.post(
            ctx.client.runtime_path(f"/workflows/instances/{rid}/retry"),
            json_body={"fromStep": 1},
        ).assert_error_shape(409, expected_code="not_failed", enveloped=True)


@test(
    id="F21-T2-02",
    tier=2,
    feature="F21",
    description="POST .../retry with out-of-range fromStep (0, -1, failedStep+1, 99) returns 422 invalid_step",
)
def test_f21_t2_02_retry_invalid_step_bounds_422(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    srv = LocalStepServer(fail_step2=True).start(ctx)
    _, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-bnd-{uid()}",
        source=build_template_c_retry_step2_source(f"wf-bnd-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"step1Url": srv.url("/step1"), "step2Url": srv.url("/step2")},
        wait_for_status="failed",
    )

    for bad_step in (0, -1, 3, 99):
        ctx.client.post(
            ctx.client.runtime_path(f"/workflows/instances/{run_id}/retry"),
            json_body={"fromStep": bad_step},
        ).assert_error_shape(422, expected_code="invalid_step", enveloped=True)


@test(
    id="F21-T2-03",
    tier=2,
    feature="F21",
    description="POST .../retry with missing or non-integer fromStep returns 400 or 422",
)
def test_f21_t2_03_retry_malformed_from_step(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    _, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-badst-{uid()}",
        source=build_error_source(f"wf-badst-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="failed",
    )

    for payload in ({}, {"fromStep": "two"}):
        ctx.client.post(
            ctx.client.runtime_path(f"/workflows/instances/{run_id}/retry"),
            json_body=payload,
        ).assert_status((400, 422))


@test(
    id="F21-T2-04",
    tier=2,
    feature="F21",
    description="POST /workflows/instances/{unknown_uuid}/retry returns 404 not_found",
)
def test_f21_t2_04_retry_unknown_uuid_404(ctx: TestContext) -> None:
    unknown = str(uuid.uuid4())
    ctx.client.post(
        ctx.client.runtime_path(f"/workflows/instances/{unknown}/retry"),
        json_body={"fromStep": 1},
    ).assert_error_shape(404, expected_code="not_found", enveloped=True)


@test(
    id="F21-T2-05",
    tier=2,
    feature="F21",
    description="Cross-tenant isolation blocks POST .../retry from other_tenant_client (404)",
)
def test_f21_t2_05_cross_tenant_isolation(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    _, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-iso21-{uid()}",
        source=build_error_source(f"wf-iso21-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="failed",
    )
    ctx.other_tenant_client.post(
        ctx.other_tenant_client.runtime_path(f"/workflows/instances/{run_id}/retry"),
        json_body={"fromStep": 1},
    ).assert_error_shape(404, expected_code="not_found", enveloped=True)


@test(
    id="F21-T2-06",
    tier=2,
    feature="F21",
    description="read_only API key is denied POST .../retry (403 API_KEY_SCOPE_DENIED)",
)
def test_f21_t2_06_readonly_key_scope_enforced(ctx: TestContext) -> None:
    ro = require_readonly_client(ctx)
    setup = ensure_org_dimensions_and_spaces(ctx)
    _, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-ro21-{uid()}",
        source=build_error_source(f"wf-ro21-{uid()}"),
        space_id=setup.primary_space_id,
        wait_for_status="failed",
    )
    res = ro.post(
        ro.runtime_path(f"/workflows/instances/{run_id}/retry"),
        json_body={"fromStep": 1},
    )
    assert_scope_denied(res)

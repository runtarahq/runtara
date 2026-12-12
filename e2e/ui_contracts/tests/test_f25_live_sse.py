"""E2E UI Contract Tests for Feature F25 (Live SSE Stream, Topics, Replay, Fan-Out & Isolation)."""

from __future__ import annotations

import re
import time
import uuid
from typing import Any

from ui_contracts.runner import TestContext, test
from ui_contracts.sse import SseEvent
from ui_contracts.tests._helpers_m2 import workflow_source
from ui_contracts.tests._helpers_m3 import (
    LocalStepServer,
    build_template_d1_choice_decision_source,
    create_compile_execute_workflow,
    create_workflow,
    ensure_org_dimensions_and_spaces,
    get_decision_for_run,
    get_workspace,
    open_sse,
    poll_instance_status,
    require_readonly_client,
    set_sse_topics,
    uid,
)

_CURSOR_RE = re.compile(r"^[0-9]{12}$")


def _ev_type(ev: SseEvent) -> str:
    if isinstance(ev.json_data, dict) and isinstance(ev.json_data.get("type"), str):
        return ev.json_data["type"]
    return ev.event


def _ev_payload(ev: SseEvent) -> dict[str, Any]:
    if isinstance(ev.json_data, dict) and isinstance(ev.json_data.get("data"), dict):
        return ev.json_data["data"]
    return {}


def _ev_topics(ev: SseEvent) -> list[str]:
    if isinstance(ev.json_data, dict) and isinstance(ev.json_data.get("topics"), list):
        return [str(t) for t in ev.json_data["topics"]]
    return []


def _await_events(sse: Any, wanted: dict[str, Any], timeout_s: float) -> tuple[dict[str, SseEvent], list[str]]:
    """Read events until each predicate in `wanted` matched one, or the time is up."""
    found: dict[str, SseEvent] = {}
    seen: list[str] = []
    deadline = time.monotonic() + timeout_s
    while len(found) < len(wanted):
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            break
        try:
            ev = sse.read_event(timeout=remaining)
        except TimeoutError:
            break
        if ev is None:
            break
        seen.append(f"{_ev_type(ev)}:{ev.id}")
        for key, matches in wanted.items():
            if key not in found and matches(ev):
                found[key] = ev
    return found, seen


def _decision_event(etype: str, run_id: str) -> Any:
    return lambda ev: (
        _ev_type(ev) == etype and (_ev_payload(ev).get("decision") or {}).get("runId") == run_id
    )


def _ev_cursor(ev: SseEvent) -> str:
    if isinstance(ev.json_data, dict) and isinstance(ev.json_data.get("cursor"), str):
        return ev.json_data["cursor"]
    return str(ev.id or "")


# ===========================================================================
# F25 — Live SSE Stream & Topics (9 Tier 1 + 7 Tier 2 = 16 Tests)
# ===========================================================================


@test(
    id="F25-T1-01",
    tier=1,
    feature="F25",
    description="GET /api/live/{tenant}/stream and /api/live/stream emit SSE headers, retry: 2000, and ready frame",
)
def test_f25_t1_01_stream_connect_headers_retry_and_ready(ctx: TestContext) -> None:
    for tenant_prefix in (True, False):
        sse, cid, ready = open_sse(ctx, tenant_prefix=tenant_prefix)
        assert sse.status == 200
        ctype = (sse.header("content-type") or "").lower()
        assert ctype.startswith("text/event-stream"), f"Unexpected content-type: {ctype!r}"
        ccontrol = (sse.header("cache-control") or "").lower()
        assert "no-cache" in ccontrol, f"Expected no-cache in Cache-Control, got {ccontrol!r}"
        assert sse.retry_ms == 2000, f"Expected retry: 2000, got {sse.retry_ms!r}"

        assert _ev_type(ready) == "ready"
        cursor = _ev_cursor(ready)
        assert _CURSOR_RE.fullmatch(cursor), f"Expected 12-digit cursor in ready event, got {cursor!r}"
        payload = _ev_payload(ready)
        assert payload.get("clientId") == cid
        assert payload.get("resumed") is False
        assert payload.get("topics") == []
        assert payload.get("cursor") == cursor
        sse.close()


@test(
    id="F25-T1-02",
    tier=1,
    feature="F25",
    description="PUT /api/live/{tenant}/clients/{cid}/topics deduplicates, sorts, and atomically replaces topics",
)
def test_f25_t1_02_put_topics_dedup_sort_and_atomic_replace(ctx: TestContext) -> None:
    ws = get_workspace(ctx.client)
    top_sp = str(ws["topSpaceId"])
    _, cid, _ = open_sse(ctx)

    t_contents = f"contents:{top_sp}"
    data1, res1 = set_sse_topics(ctx.client, cid, [t_contents, "waiting-count", t_contents])
    c1 = res1.assert_live_cursor()
    assert data1["topics"] == sorted([t_contents, "waiting-count"])
    assert data1["cursor"] == c1

    data2, res2 = set_sse_topics(ctx.client, cid, ["waiting-count"])
    c2 = res2.assert_live_cursor(previous_cursor=c1)
    assert data2["topics"] == ["waiting-count"]
    assert data2["cursor"] == c2


@test(
    id="F25-T1-03",
    tier=1,
    feature="F25",
    description="Reconnect within 60s retention grace with Last-Event-ID resumes topics and replays missed events",
)
def test_f25_t1_03_reconnect_grace_window_replays_missed_events(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    sse1, cid, ready1 = open_sse(ctx)
    ready_cursor = _ev_cursor(ready1)
    set_sse_topics(ctx.client, cid, [f"contents:{setup.primary_space_id}"])
    sse1.close()

    wf_name = f"wf-replay-sse-{uid()}"
    wf = create_workflow(ctx, ctx.client, name=wf_name, space_id=setup.primary_space_id)
    wf_id = str(wf["id"])

    sse2, _, ready2 = open_sse(ctx, client_id=cid, last_event_id=ready_cursor)
    assert _ev_payload(ready2).get("resumed") is True
    assert _ev_payload(ready2).get("topics") == [f"contents:{setup.primary_space_id}"]

    replayed = sse2.wait_for_event(
        lambda ev: _ev_type(ev) == "workflow.changed"
        and (_ev_payload(ev).get("workflow") or {}).get("id") == wf_id,
        timeout=10.0,
    )
    assert _ev_cursor(replayed) > ready_cursor


@test(
    id="F25-T1-04",
    tier=1,
    feature="F25",
    description="Run execution emits run.started, run.step, deduplicated run.changed, and rollup.changed",
)
def test_f25_t1_04_run_lifecycle_and_step_sse_events(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    srv = LocalStepServer().start(ctx)
    source = workflow_source(
        f"wf-sse-run-{uid()}",
        """(let [gate_step (http/http-request {:method "GET" :url (:url data) :timeout_ms 15000}
                                     {:name "Gated HTTP Step" :max-retries 0})]
    {:ok true})""",
        config=":inputs {:url {:type :string :required true}}",
        requires=("http :as http",),
    )

    sse, cid, _ = open_sse(ctx)
    t_act = f"activity:{setup.primary_space_id}"
    t_rol = f"rollup:{setup.primary_space_id}"
    set_sse_topics(ctx.client, cid, [t_act, t_rol])

    _, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=source.name,
        source=source,
        space_id=setup.primary_space_id,
        inputs_data={"url": srv.url("/gate")},
    )
    assert srv.gate_entered.wait(timeout=15.0), "Gated step never reached /gate"

    started_ev = sse.wait_for_event(
        lambda ev: _ev_type(ev) == "run.started"
        and (_ev_payload(ev).get("run") or {}).get("id") == run_id,
        timeout=10.0,
    )
    c_prev = _ev_cursor(started_ev)
    assert t_act in _ev_topics(started_ev)

    # Now subscribe to run:<runId> BEFORE releasing the HTTP gate so step & completion events are captured
    t_run = f"run:{run_id}"
    set_sse_topics(ctx.client, cid, [t_act, t_rol, t_run])
    srv.gate_release.set()

    seen_step = False
    seen_dedup_run_changed = False
    seen_rollup = False
    for _ in range(30):
        ev = sse.read_event(timeout=10.0)
        if ev is None:
            break
        cur = _ev_cursor(ev)
        assert cur >= c_prev, f"Cursor went backwards: {cur!r} < {c_prev!r}"
        c_prev = cur
        etype = _ev_type(ev)
        topics = _ev_topics(ev)
        payload = _ev_payload(ev)
        if etype == "run.step" and payload.get("runId") == run_id:
            seen_step = True
            assert t_run in topics
        elif etype == "run.changed" and (payload.get("run") or {}).get("id") == run_id:
            if t_run in topics and t_act in topics:
                seen_dedup_run_changed = True
        elif etype == "rollup.changed" and (payload.get("rollup") or {}).get("scope", {}).get("spaceId") == setup.primary_space_id:
            seen_rollup = True
        if seen_step and seen_dedup_run_changed and seen_rollup:
            break

    assert seen_step, "Expected run.step SSE event on run:<runId>"
    assert seen_dedup_run_changed, "Expected deduplicated run.changed SSE frame listing both run:<id> and activity:<space>"
    assert seen_rollup, "Expected rollup.changed SSE event on rollup:<space>"


@test(
    id="F25-T1-05",
    tier=1,
    feature="F25",
    description="WaitForSignal + submit emit decision.created, decision.answered, and waiting.count SSE events",
)
def test_f25_t1_05_decision_and_waiting_count_sse_events(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    sse, cid, _ = open_sse(ctx)
    set_sse_topics(ctx.client, cid, ["decisions:me", "decisions:team", "waiting-count"])

    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-sse-dec-{uid()}",
        source=build_template_d1_choice_decision_source(
            f"wf-sse-dec-{uid()}", action_key="sse_dec"
        ),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-SSE-DEC", "amount": 90},
        wait_for_status="suspended",
    )
    req_id, _ = get_decision_for_run(ctx.client, run_id)
    # A Lisp `:action` has no assignee: the decision and its count are the team's.

    dec_created: SseEvent | None = None
    wc_inc: SseEvent | None = None
    seen_phase1: list[str] = []
    phase1_deadline = time.monotonic() + 10.0
    while dec_created is None or wc_inc is None:
        remaining = phase1_deadline - time.monotonic()
        if remaining <= 0:
            break
        try:
            ev = sse.read_event(timeout=remaining)
        except TimeoutError:
            break
        if ev is None:
            break
        etype = _ev_type(ev)
        seen_phase1.append(f"{etype}:{ev.id}")
        payload = _ev_payload(ev)
        if etype == "decision.created" and (payload.get("decision") or {}).get("id") == req_id:
            dec_created = ev
        elif etype == "waiting.count" and int(payload.get("team", 0)) >= 1:
            wc_inc = ev

    assert dec_created is not None, f"Expected decision.created SSE event for {req_id}; seen={seen_phase1}"
    assert "decisions:team" in _ev_topics(dec_created)
    assert wc_inc is not None, f"Expected waiting.count (>=1) SSE event; seen={seen_phase1}"
    me_count_before = int(_ev_payload(wc_inc)["team"])
    assert me_count_before >= 1

    ctx.client.post(
        ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/actions/{req_id}/submit"),
        json_body={
            "requestId": req_id,
            "operationId": str(uuid.uuid4()),
            "payload": {"decision": "approve"},
        },
    ).assert_status(200)

    dec_answered: SseEvent | None = None
    wc_dec: SseEvent | None = None
    seen_phase2: list[str] = []
    phase2_deadline = time.monotonic() + 10.0
    while dec_answered is None or wc_dec is None:
        remaining = phase2_deadline - time.monotonic()
        if remaining <= 0:
            break
        try:
            ev = sse.read_event(timeout=remaining)
        except TimeoutError:
            break
        if ev is None:
            break
        etype = _ev_type(ev)
        seen_phase2.append(f"{etype}:{ev.id}")
        payload = _ev_payload(ev)
        if etype == "decision.answered" and (payload.get("decision") or {}).get("id") == req_id:
            dec_answered = ev
        elif etype == "waiting.count" and int(payload.get("team", 999999)) < me_count_before:
            wc_dec = ev

    assert dec_answered is not None, f"Expected decision.answered SSE event for {req_id}; seen={seen_phase2}"
    assert (_ev_payload(dec_answered).get("decision") or {}).get("status") == "answered"
    assert wc_dec is not None, (
        f"Expected decremented waiting.count (<{me_count_before}) SSE event; seen={seen_phase2}"
    )
    assert int(_ev_payload(wc_dec)["team"]) == me_count_before - 1


@test(
    id="F25-T1-06",
    tier=1,
    feature="F25",
    description="Ancestor and cut fan-out deduplicates matched topics into one workflow.changed frame + rollup.changed",
)
def test_f25_t1_06_ancestor_cut_fanout_and_deduplication(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    tags = [setup.tag_space_id] if setup.tag_space_id else []

    t_child = f"contents:{setup.child_space_id}"
    t_deep = f"contents-deep:{setup.primary_space_id}"
    t_rollup = f"rollup:{setup.primary_space_id}"
    topics = [t_child, t_deep, t_rollup]
    t_cut: str | None = None
    if setup.tag_space_id:
        t_cut = f"contents-deep:{setup.primary_space_id}~{setup.tag_space_id}"
        topics.append(t_cut)

    sse, cid, _ = open_sse(ctx)
    set_sse_topics(ctx.client, cid, topics)

    wf = create_workflow(
        ctx,
        ctx.client,
        name=f"wf-fan-{uid()}",
        space_id=setup.child_space_id,
        tags=tags,
    )
    wf_id = str(wf["id"])

    ev = sse.wait_for_event(
        lambda e: _ev_type(e) == "workflow.changed"
        and (_ev_payload(e).get("workflow") or {}).get("id") == wf_id,
        timeout=10.0,
    )
    matched = set(_ev_topics(ev))
    assert t_child in matched and t_deep in matched
    if t_cut is not None:
        assert t_cut in matched

    # Ensure no duplicate second workflow.changed frame for the same creation
    try:
        extra = sse.wait_for_event(
            lambda e: _ev_type(e) == "workflow.changed"
            and (_ev_payload(e).get("workflow") or {}).get("id") == wf_id,
            timeout=1.0,
        )
        raise AssertionError(f"Expected deduplicated single workflow.changed event, got second frame: {extra!r}")
    except TimeoutError:
        pass


@test(
    id="F25-T1-07",
    tier=1,
    feature="F25",
    description="Snapshot Live-Cursor invariant: SSE events after GET /spaces/{id}/overview have cursor > Live-Cursor",
)
def test_f25_t1_07_snapshot_live_cursor_monotonicity(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    sse, cid, _ = open_sse(ctx)
    set_sse_topics(ctx.client, cid, [f"contents:{setup.primary_space_id}"])

    ov_res = ctx.client.get(ctx.client.runtime_path(f"/spaces/{setup.primary_space_id}/overview"))
    ov_res.assert_envelope_ok(200)
    c0 = ov_res.assert_live_cursor()

    wf = create_workflow(ctx, ctx.client, name=f"wf-snap-{uid()}", space_id=setup.primary_space_id)
    wf_id = str(wf["id"])

    ev = sse.wait_for_event(
        lambda e: _ev_type(e) == "workflow.changed"
        and (_ev_payload(e).get("workflow") or {}).get("id") == wf_id,
        timeout=10.0,
    )
    ev_cursor = _ev_cursor(ev)
    assert _CURSOR_RE.fullmatch(ev_cursor)
    assert ev_cursor > c0, f"Expected SSE cursor {ev_cursor!r} > snapshot Live-Cursor {c0!r}"


@test(
    id="F25-T1-08",
    tier=1,
    feature="F25",
    description="A WaitForSignal past its deadline emits decision.closed (expired) and a lower waiting.count",
)
def test_f25_t1_08_expired_decision_emits_closed_and_waiting_count(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    sse, cid, _ = open_sse(ctx)
    set_sse_topics(ctx.client, cid, ["decisions:me", "decisions:team", "waiting-count"])

    _, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-sse-exp-{uid()}",
        source=build_template_d1_choice_decision_source(
            f"wf-sse-exp-{uid()}", action_key="sse_exp", timeout_ms=5000
        ),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-SSE-EXP", "amount": 90},
    )

    opened, seen_open = _await_events(
        sse,
        {
            "created": _decision_event("decision.created", run_id),
            "count": lambda ev: _ev_type(ev) == "waiting.count" and int(_ev_payload(ev).get("team", 0)) >= 1,
        },
        timeout_s=15.0,
    )
    assert "created" in opened, f"Expected decision.created for run {run_id}; seen={seen_open}"
    assert "count" in opened, f"Expected waiting.count (>=1); seen={seen_open}"
    count_before = int(_ev_payload(opened["count"])["team"])

    closed, seen_closed = _await_events(
        sse,
        {
            "closed": _decision_event("decision.closed", run_id),
            "count": lambda ev: _ev_type(ev) == "waiting.count"
            and int(_ev_payload(ev).get("team", 999999)) < count_before,
        },
        timeout_s=30.0,
    )
    assert "closed" in closed, f"Expected decision.closed for run {run_id}; seen={seen_closed}"
    decision = _ev_payload(closed["closed"])["decision"]
    assert decision["status"] == "closed"
    assert decision["closureReason"] == "expired"
    assert "decisions:team" in _ev_topics(closed["closed"])
    assert "count" in closed, f"Expected waiting.count (<{count_before}); seen={seen_closed}"


@test(
    id="F25-T1-09",
    tier=1,
    feature="F25",
    description="Stopping a run waiting on a WaitForSignal emits decision.closed (instance_terminated) and a lower waiting.count",
)
def test_f25_t1_09_stopped_run_emits_closed_decision_and_waiting_count(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    sse, cid, _ = open_sse(ctx)
    set_sse_topics(ctx.client, cid, ["decisions:me", "decisions:team", "waiting-count"])

    _, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-sse-stop-{uid()}",
        source=build_template_d1_choice_decision_source(f"wf-sse-stop-{uid()}", action_key="sse_stop"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-SSE-STOP", "amount": 90},
        wait_for_status="suspended",
    )
    opened, seen_open = _await_events(
        sse,
        {
            "created": _decision_event("decision.created", run_id),
            "count": lambda ev: _ev_type(ev) == "waiting.count" and int(_ev_payload(ev).get("team", 0)) >= 1,
        },
        timeout_s=15.0,
    )
    assert "created" in opened, f"Expected decision.created for run {run_id}; seen={seen_open}"
    assert "count" in opened, f"Expected waiting.count (>=1); seen={seen_open}"
    count_before = int(_ev_payload(opened["count"])["team"])

    ctx.client.post(ctx.client.runtime_path(f"/workflows/instances/{run_id}/stop"), json_body={}).assert_status(200)
    poll_instance_status(ctx.client, run_id, "cancelled")

    closed, seen_closed = _await_events(
        sse,
        {
            "closed": _decision_event("decision.closed", run_id),
            "count": lambda ev: _ev_type(ev) == "waiting.count"
            and int(_ev_payload(ev).get("team", 999999)) < count_before,
        },
        timeout_s=20.0,
    )
    assert "closed" in closed, f"Expected decision.closed for run {run_id}; seen={seen_closed}"
    decision = _ev_payload(closed["closed"])["decision"]
    assert decision["status"] == "closed"
    assert decision["closureReason"] == "instance_terminated"
    assert "count" in closed, f"Expected waiting.count (<{count_before}); seen={seen_closed}"


@test(
    id="F25-T2-01",
    tier=2,
    feature="F25",
    description="GET /api/live/{tenant}/stream rejects missing or empty clientId with 400 invalid_request",
)
def test_f25_t2_01_missing_or_empty_client_id_400(ctx: TestContext) -> None:
    for query in (None, {"clientId": ""}):
        res = ctx.client.get(ctx.client.live_path("/stream"), query=query)
        res.assert_error_shape(400, expected_code="invalid_request", enveloped=True)


@test(
    id="F25-T2-02",
    tier=2,
    feature="F25",
    description="PUT /api/live/{tenant}/clients/{unknown}/topics returns 404 with mandatory error=unknown_client",
)
def test_f25_t2_02_put_topics_unknown_client_404(ctx: TestContext) -> None:
    res = ctx.client.put(
        ctx.client.live_path(f"/clients/unknown-{uid()}/topics"),
        json_body={"topics": ["waiting-count"]},
    )
    body = res.assert_error_shape(
        404,
        expected_code="unknown_client",
        enveloped=True,
        check_both_error_and_code=True,
    )
    assert body["error"] == "unknown_client"


@test(
    id="F25-T2-03",
    tier=2,
    feature="F25",
    description="Last-Event-ID header takes precedence over lastEventId query parameter on reconnect",
)
def test_f25_t2_03_last_event_id_header_wins_over_query_param(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    sse1, cid, ready1 = open_sse(ctx)
    c_before = _ev_cursor(ready1)
    set_sse_topics(ctx.client, cid, [f"contents:{setup.primary_space_id}"])

    wf1 = create_workflow(ctx, ctx.client, name=f"wf-h1-{uid()}", space_id=setup.primary_space_id)
    wf1_id = str(wf1["id"])
    ev1 = sse1.wait_for_event(
        lambda e: _ev_type(e) == "workflow.changed"
        and (_ev_payload(e).get("workflow") or {}).get("id") == wf1_id,
        timeout=10.0,
    )
    c_after_wf1 = _ev_cursor(ev1)
    sse1.close()

    wf2 = create_workflow(ctx, ctx.client, name=f"wf-h2-{uid()}", space_id=setup.primary_space_id)
    wf2_id = str(wf2["id"])

    # Send header=c_after_wf1 (must skip wf1) and query=c_before (would include wf1 if query won)
    sse2, _, ready2 = open_sse(
        ctx,
        client_id=cid,
        last_event_id=c_after_wf1,
        last_event_id_query=c_before,
    )
    assert _ev_payload(ready2).get("resumed") is True

    saw_wf1 = False
    saw_wf2 = False
    for _ in range(10):
        try:
            ev = sse2.read_event(timeout=2.0)
        except TimeoutError:
            break
        if ev is None:
            break
        if _ev_type(ev) == "workflow.changed":
            wid = (_ev_payload(ev).get("workflow") or {}).get("id")
            if wid == wf1_id:
                saw_wf1 = True
            elif wid == wf2_id:
                saw_wf2 = True
                break

    assert saw_wf2, "Expected wf2 event replayed after Last-Event-ID header cursor"
    assert not saw_wf1, "wf1 event must NOT replay when Last-Event-ID header supersedes query param"


@test(
    id="F25-T2-04",
    tier=2,
    feature="F25",
    description="Unretained clientId or stale/zero Last-Event-ID resets resumed=false and topics=[]",
)
def test_f25_t2_04_stale_or_unretained_cursor_not_resumed(ctx: TestContext) -> None:
    fresh_cid = f"fresh-{uid()}"
    _, _, ready = open_sse(ctx, client_id=fresh_cid, last_event_id="000000000000")
    payload = _ev_payload(ready)
    assert payload.get("resumed") is False
    assert payload.get("topics") == []


@test(
    id="F25-T2-05",
    tier=2,
    feature="F25",
    description="Cross-tenant and same-tenant credential isolation prevent mutating or leaking another caller's SSE stream",
)
def test_f25_t2_05_cross_tenant_sse_isolation(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    sse_primary, primary_cid, _ = open_sse(ctx)
    set_sse_topics(ctx.client, primary_cid, [f"contents:{setup.primary_space_id}"])

    other = ctx.other_tenant_client
    sse_other, other_cid, _ = open_sse(ctx, client=other)
    set_sse_topics(other, other_cid, ["waiting-count", f"contents:{setup.primary_space_id}"])

    # Cross-tenant PUT topics on primary clientId must return 404 unknown_client
    res_put = other.put(
        other.live_path(f"/clients/{primary_cid}/topics"),
        json_body={"topics": ["waiting-count"]},
    )
    res_put.assert_error_shape(404, expected_code="unknown_client", enveloped=True)

    # Same-tenant read_only API key calling PUT topics on owner's clientId must return
    # 404 unknown_client and leave the owner's stream & subscribed topics intact.
    ro = require_readonly_client(ctx)
    res_ro_put = ro.put(
        ro.live_path(f"/clients/{primary_cid}/topics", tenant_prefix=True),
        json_body={"topics": []},
    )
    res_ro_put.assert_error_shape(404, expected_code="unknown_client", enveloped=True)

    # Same-tenant read_only API key CAN open its own stream and manage its own topics.
    ro_sse, ro_cid, _ = open_sse(ctx, client=ro, tenant_prefix=True)
    ro_topics, _ = set_sse_topics(ro, ro_cid, ["waiting-count"], tenant_prefix=True)
    assert ro_topics["topics"] == ["waiting-count"]

    # Mutate primary tenant (create workflow + waiting decision)
    wf = create_workflow(ctx, ctx.client, name=f"wf-sse-iso-{uid()}", space_id=setup.primary_space_id)
    create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-sse-isow-{uid()}",
        source=build_template_d1_choice_decision_source(f"wf-sse-isow-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-SSE-ISO", "amount": 10},
        wait_for_status="suspended",
    )

    # Owner's stream must still receive workflow.changed (not cleared by ro's PUT {"topics": []}).
    ev_primary = sse_primary.wait_for_event(
        lambda ev: _ev_type(ev) == "workflow.changed"
        and (_ev_payload(ev).get("workflow") or {}).get("id") == wf["id"],
        timeout=10.0,
    )
    assert (_ev_payload(ev_primary).get("workflow") or {}).get("id") == wf["id"]

    # Read-only key's own stream receives its subscribed waiting.count event.
    ev_ro = ro_sse.wait_for_event(
        lambda ev: _ev_type(ev) == "waiting.count" and int(_ev_payload(ev).get("team", 0)) >= 1,
        timeout=10.0,
    )
    assert int(_ev_payload(ev_ro).get("team", 0)) >= 1

    try:
        leaked = sse_other.wait_for_event(
            lambda ev: _ev_type(ev) in ("workflow.changed", "decision.created", "waiting.count")
            and ((_ev_payload(ev).get("workflow") or {}).get("id") == wf["id"] or _ev_type(ev) == "waiting.count"),
            timeout=1.5,
        )
        raise AssertionError(f"Cross-tenant SSE leak observed: {leaked!r}")
    except TimeoutError:
        pass


@test(
    id="F25-T2-06",
    tier=2,
    feature="F25",
    description="Connecting second SSE stream with same clientId replaces first stream cleanly",
)
def test_f25_t2_06_duplicate_client_id_replacement(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    shared_cid = f"dup-cid-{uid()}"

    sse1, _, _ = open_sse(ctx, client_id=shared_cid)
    set_sse_topics(ctx.client, shared_cid, [f"contents:{setup.primary_space_id}"])

    # Open replacement stream with the exact same clientId while sse1 is still open
    sse2, _, ready2 = open_sse(ctx, client_id=shared_cid)
    assert _ev_payload(ready2).get("clientId") == shared_cid
    set_sse_topics(ctx.client, shared_cid, [f"contents:{setup.primary_space_id}"])

    wf = create_workflow(ctx, ctx.client, name=f"wf-dup-cid-{uid()}", space_id=setup.primary_space_id)
    ev = sse2.wait_for_event(
        lambda e: _ev_type(e) == "workflow.changed"
        and (_ev_payload(e).get("workflow") or {}).get("id") == wf["id"],
        timeout=10.0,
    )
    assert (_ev_payload(ev).get("workflow") or {}).get("id") == wf["id"]

    # Displaced sse1 stream must close on the server (EOF)
    eof_deadline = time.monotonic() + 5.0
    sse1_closed = False
    while time.monotonic() < eof_deadline:
        remaining = eof_deadline - time.monotonic()
        if remaining <= 0:
            break
        try:
            ev1 = sse1.read_event(timeout=remaining, include_comments=False)
        except TimeoutError:
            break
        if ev1 is None:
            sse1_closed = True
            break
    assert sse1_closed, "Expected displaced sse1 stream to receive server EOF after duplicate clientId replacement"
    sse1.close()


@test(
    id="F25-T2-07",
    tier=2,
    feature="F25",
    description="CORS preflight allows Last-Event-ID, PUT topics exposes live-cursor, and unauthenticated stream returns 401",
)
def test_f25_t2_07_cors_preflight_expose_headers_and_unauth_401(ctx: TestContext) -> None:
    origin = ctx.config.origin or "http://localhost:3000"

    preflight = ctx.client.options_cors(
        ctx.client.live_path("/stream"),
        method="GET",
        request_headers=["authorization", "last-event-id"],
        origin=origin,
    )
    preflight.assert_status((200, 204))
    preflight.assert_cors_preflight(expected_origin=origin, require_allow_headers=("last-event-id",))

    _, cid, _ = open_sse(ctx)
    put_res = ctx.client.put(
        ctx.client.live_path(f"/clients/{cid}/topics"),
        json_body={"topics": ["waiting-count"]},
        headers={"Origin": origin},
    )
    put_res.assert_status(200)
    put_res.assert_live_cursor()
    put_res.assert_cors_exposed(expected_origin=origin, require_expose_headers=("live-cursor",))

    unauth = ctx.client.get(
        ctx.client.live_path("/stream"),
        query={"clientId": "unauth-test"},
        headers={"Authorization": "Bearer rt_invalid_e2e_token"},
        include_auth=False,
    )
    unauth.assert_status(401)

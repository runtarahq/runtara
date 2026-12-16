"""Tier 5 Adversarial Hardening E2E Tests (SSE races, subgraph duplicate steps, uniform errors, triggers)."""

from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
from typing import Any

from ui_contracts.runner import TestContext, test
from ui_contracts.tests._helpers_m2 import (
    WorkflowSource,
    create_workflow_with_cleanup,
    diagnostic_codes,
    update_workflow_source,
    workflow_source,
)
from ui_contracts.tests._helpers_m3 import (
    LocalStepServer,
    build_template_d1_choice_decision_source,
    create_compile_execute_workflow,
    create_sealed_http_bearer_connection,
    create_workflow,
    ensure_org_dimensions_and_spaces,
    get_decision_for_run,
    open_sse,
    poll_instance_status,
    safe_delete_connection,
    safe_delete_trigger,
    safe_delete_workflow,
    set_sse_topics,
    uid,
)
from ui_contracts.tests._helpers_m4 import (
    collect_sse_until,
    ev_cursor,
    ev_payload,
    ev_topics,
    ev_type,
)


def _build_duplicate_subgraph_step_source(name: str, inner: str = "dup") -> WorkflowSource:
    """Workflow whose root step is `dup` and whose split body's step is `inner`: by default
    `dup` as well, which is refused (E152)."""
    return workflow_source(
        name,
        """(let [dup ^{:name "Root Dup HTTP" :max-retries 0} (http/http-request {:method "GET" :url (:step1Url data) :timeout_ms 5000})
        split_1 ^{:name "Split Dup Container" :parallelism 1} (map-indexed (fn [idx item] (let [INNER ^{:name "Subgraph Dup HTTP" :max-retries 0} (http/http-request {:method "GET" :url item :timeout_ms 5000})]
                      (:body INNER))) (:items data))
        done ^{:name "Final Output"} (wf/set-state {:done true})]
    {:rootDup (:body dup) :splitDup split_1})""".replace("INNER", inner),
        config=""":inputs {:step1Url {:type :string :required true}
            :items {:type :array :required true}}
   :state {:done {:type :boolean}}""",
        requires=("http :as http",),
    )


@test(
    id="T5-01",
    tier=2,
    feature="F25",
    description="DELETE /api/runtime/connections/{id} invokes host_hooks and emits rollup.changed SSE",
)
def test_t5_01_delete_connection_emits_rollup_sse(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    t_rollup = f"rollup:{setup.primary_space_id}"
    sse, cid, _ = open_sse(ctx)
    set_sse_topics(ctx.client, cid, [t_rollup])

    conn_id, _ = create_sealed_http_bearer_connection(
        ctx,
        title=f"t5-conn-{uid()}",
        space_id=setup.primary_space_id,
    )
    ctx.add_cleanup(lambda: safe_delete_connection(ctx.client, conn_id))
    created_ev = sse.wait_for_event(
        lambda ev: ev_type(ev) == "rollup.changed"
        and ((ev_payload(ev).get("rollup") or {}).get("scope") or {}).get("spaceId")
        == setup.primary_space_id
        and ((ev_payload(ev).get("rollup") or {}).get("connections") or 0) >= 1,
        timeout=12.0,
    )
    after_create_cursor = ev_cursor(created_ev)

    ctx.client.delete(ctx.client.runtime_path(f"/connections/{conn_id}")).assert_status((200, 204))
    deleted_ev = sse.wait_for_event(
        lambda ev: ev_type(ev) == "rollup.changed"
        and ev_cursor(ev) > after_create_cursor
        and ((ev_payload(ev).get("rollup") or {}).get("scope") or {}).get("spaceId")
        == setup.primary_space_id
        and ((ev_payload(ev).get("rollup") or {}).get("connections") == 0),
        timeout=12.0,
    )
    assert t_rollup in ev_topics(deleted_ev)


@test(
    id="T5-02",
    tier=2,
    feature="F25",
    description="Attached-trigger CRUD (POST/PUT/DELETE /triggers) emits workflow.changed SSE",
)
def test_t5_02_attached_trigger_crud_emits_workflow_changed_sse(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf = create_workflow(
        ctx,
        ctx.client,
        name=f"wf-trig-sse-{uid()}",
        space_id=setup.primary_space_id,
    )
    wf_id = str(wf["id"])
    t_contents = f"contents:{setup.primary_space_id}"

    sse, cid, _ = open_sse(ctx)
    set_sse_topics(ctx.client, cid, [t_contents])

    create_res = ctx.client.post(
        ctx.client.runtime_path("/triggers"),
        json_body={"workflow_id": wf_id, "trigger_type": "HTTP", "active": False},
    )
    trig = create_res.assert_envelope_ok(201)
    trig_id = str(trig["id"])
    ctx.add_cleanup(lambda: safe_delete_trigger(ctx.client, trig_id))

    ev_create = sse.wait_for_event(
        lambda ev: ev_type(ev) == "workflow.changed"
        and (ev_payload(ev).get("workflow") or {}).get("id") == wf_id,
        timeout=12.0,
    )
    c1 = ev_cursor(ev_create)

    ctx.client.put(
        ctx.client.runtime_path(f"/triggers/{trig_id}"),
        json_body={"active": True},
    ).assert_status(200)
    ev_update = sse.wait_for_event(
        lambda ev: ev_type(ev) == "workflow.changed"
        and ev_cursor(ev) > c1
        and (ev_payload(ev).get("workflow") or {}).get("id") == wf_id,
        timeout=12.0,
    )
    c2 = ev_cursor(ev_update)

    ctx.client.delete(ctx.client.runtime_path(f"/triggers/{trig_id}")).assert_status(204)
    ev_delete = sse.wait_for_event(
        lambda ev: ev_type(ev) == "workflow.changed"
        and ev_cursor(ev) > c2
        and (ev_payload(ev).get("workflow") or {}).get("id") == wf_id,
        timeout=12.0,
    )
    assert t_contents in ev_topics(ev_delete)


@test(
    id="T5-03",
    tier=3,
    feature="F21",
    description="A step id reused in a Split body is refused (E152); with its own id the body's step keeps its summary, failedStep and retry truncation apart from the root's",
)
def test_t5_03_duplicate_step_id_subgraph_retry_and_summaries(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    refused = update_workflow_source(
        ctx.client,
        create_workflow_with_cleanup(ctx, name=f"wf-dupref-{uid()}")["id"],
        _build_duplicate_subgraph_step_source(f"wf-dupref-{uid()}"),
        expected_status=400,
    )
    assert "E152" in diagnostic_codes(refused.json_body), refused.text[:400]

    srv = LocalStepServer(fail_step2=True).start(ctx)
    wf_id, _, run_id, detail = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-dupsub-{uid()}",
        source=_build_duplicate_subgraph_step_source(f"wf-dupsub-{uid()}", inner="item_dup"),
        space_id=setup.primary_space_id,
        inputs_data={"step1Url": srv.url("/step1"), "items": [srv.url("/step2")]},
        wait_for_status="failed",
    )
    assert (
        srv.step1_hits == 1 and srv.step2_hits == 1
    ), f"expected hits=(1, 1), got ({srv.step1_hits}, {srv.step2_hits}); detail={detail}"
    assert detail.get("failedStep") == 3, f"expected failedStep=3 (the body's step), got {detail.get('failedStep')}"

    steps = ctx.client.get(
        ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/steps")
    ).assert_envelope_ok(200)["steps"]
    assert len(steps) == 4, f"expected 4 steps, got {len(steps)}: {steps}"
    assert steps[0]["stepId"] == "dup"
    assert steps[0]["status"] == "completed"
    assert steps[0].get("iterationStats") is None, f"root step 0 must not inherit loop iterationStats: {steps[0]}"
    # A step's id is its binding's, in kebab case.
    assert steps[1]["stepId"] == "split-1"
    assert steps[1]["status"] == "failed"
    assert steps[2]["stepId"] == "item-dup"
    assert steps[2]["status"] == "failed"
    assert steps[2].get("iterationStats") == {"total": 1, "completed": 0, "failed": 1}
    assert steps[3]["stepId"] == "done"
    assert steps[3]["status"] == "not_run"

    # Fix subgraph failure and retry from step 2 (split-1): root 'dup' must stay checkpointed!
    srv.fail_step2 = False
    ctx.client.post(
        ctx.client.runtime_path(f"/workflows/instances/{run_id}/retry"),
        json_body={"fromStep": 2},
    ).assert_status(202)

    finished = poll_instance_status(ctx.client, run_id, "completed")
    assert finished["failedStep"] is None
    assert srv.step1_hits == 1, f"root step 'dup' must NOT re-execute on retry fromStep=2; hits={srv.step1_hits}"
    assert srv.step2_hits == 2, f"the body's step should re-execute cleanly; hits={srv.step2_hits}"

    steps_after = ctx.client.get(
        ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/steps")
    ).assert_envelope_ok(200)["steps"]
    assert [s["status"] for s in steps_after] == ["completed", "completed", "completed", "completed"]


@test(
    id="T5-04",
    tier=2,
    feature="F24",
    description="POST /operations/requests/submit-batch rejects duplicate decisionId in same payload cleanly",
)
def test_t5_04_submit_batch_duplicate_decision_id_goes_to_invalid(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf_id, _, run_id, _ = create_compile_execute_workflow(
        ctx,
        ctx.client,
        name=f"wf-batch-dup-{uid()}",
        source=build_template_d1_choice_decision_source(f"wf-batch-dup-{uid()}"),
        space_id=setup.primary_space_id,
        inputs_data={"orderId": "ORD-BATCH-DUP", "amount": 90},
        wait_for_status="suspended",
    )
    req_id, _ = get_decision_for_run(ctx.client, run_id)

    res = ctx.client.post(
        ctx.client.runtime_path("/operations/requests/submit-batch"),
        json_body={
            "answers": [
                {"decisionId": req_id, "value": "approve"},
                {"decisionId": req_id, "value": "reject"},
            ]
        },
    )
    data = res.assert_envelope_ok(200)
    assert len(data["answered"]) == 1
    assert data["answered"][0]["id"] == req_id
    assert data["alreadyAnswered"] == [], f"duplicate in same batch must not be alreadyAnswered: {data}"
    assert len(data["invalid"]) == 1
    assert data["invalid"][0]["decisionId"] == req_id
    assert data["invalid"][0]["code"] == "duplicate_decision_id"


@test(
    id="T5-05",
    tier=2,
    feature="F18",
    description="Runtime error responses include uniform error + code + message fields",
)
def test_t5_05_uniform_error_envelopes(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    wf = create_workflow(ctx, ctx.client, name=f"wf-err-{uid()}", space_id=setup.primary_space_id)
    wf_id = str(wf["id"])
    missing_uuid = "00000000-0000-0000-0000-000000000001"

    r1 = ctx.client.post(
        ctx.client.runtime_path("/executions/query"),
        json_body={"status": "BOGUS_STATUS"},
    )
    r1.assert_error_shape(400, expected_code="invalid_query", check_both_error_and_code=True)

    r2 = ctx.client.get(
        ctx.client.runtime_path(f"/workflows/{wf_id}/instances/not-a-uuid/step-events")
    )
    r2.assert_error_shape(400, expected_code="invalid_request", check_both_error_and_code=True)

    r3 = ctx.client.get(
        ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{missing_uuid}/actions")
    )
    r3.assert_error_shape(404, check_both_error_and_code=True)

    r4 = ctx.client.get(
        ctx.client.runtime_path(f"/workflows/{wf_id}/instances/not-a-uuid/checkpoints")
    )
    r4.assert_error_shape(400, expected_code="invalid_request", check_both_error_and_code=True)


@test(
    id="T5-06",
    tier=3,
    feature="F25",
    description="Concurrent SSE workflow publishes arrive with monotonic cursors and 0 drops across live + Last-Event-ID replay",
)
def test_t5_06_concurrent_sse_burst_and_reconnect_zero_drops(ctx: TestContext) -> None:
    setup = ensure_org_dimensions_and_spaces(ctx)
    t_contents = f"contents:{setup.primary_space_id}"
    sse1, cid, ready1 = open_sse(ctx)
    set_sse_topics(ctx.client, cid, [t_contents])
    ready_cursor = ev_cursor(ready1)

    total_workflows = 18

    def _create_one(idx: int) -> str:
        wf = create_workflow(
            ctx,
            ctx.client,
            name=f"wf-burst-{idx}-{uid()}",
            space_id=setup.primary_space_id,
            register_cleanup=False,
        )
        return str(wf["id"])

    with ThreadPoolExecutor(max_workers=6) as pool:
        created_ids = list(pool.map(_create_one, range(total_workflows)))
    for wid in created_ids:
        ctx.add_cleanup(lambda wid=wid: safe_delete_workflow(ctx.client, wid))
    expected_ids = set(created_ids)

    seen_live: set[str] = set()
    last_c_box = [ready_cursor]
    collect_sse_until(
        sse1,
        {
            "all_live": lambda ev: (
                ev_type(ev) == "workflow.changed"
                and (ev_payload(ev).get("workflow") or {}).get("id") in expected_ids
                and _record_and_check(
                    seen_live,
                    str(ev_payload(ev)["workflow"]["id"]),
                    ev,
                    last_c_box,
                )
                and len(seen_live) == total_workflows
            ),
        },
        timeout_s=20.0,
    )
    assert seen_live == expected_ids
    sse1.close()

    # Reconnect with same client_id and Last-Event-ID = ready_cursor: all 18 events must replay cleanly.
    sse2, _, ready2 = open_sse(ctx, client_id=cid, last_event_id=ready_cursor)
    assert ev_payload(ready2).get("resumed") is True

    replayed: set[str] = set()
    collect_sse_until(
        sse2,
        {
            "all_replayed": lambda ev: (
                ev_type(ev) == "workflow.changed"
                and (wf_id := (ev_payload(ev).get("workflow") or {}).get("id")) in expected_ids
                and (replayed.add(str(wf_id)) or True)
                and len(replayed) == total_workflows
            ),
        },
        timeout_s=20.0,
    )
    assert replayed == expected_ids


def _record_and_check(seen: set[str], wf_id: str, ev: Any, last_c_box: list[str]) -> bool:
    c = ev_cursor(ev)
    assert c > last_c_box[0], f"cursor must advance strictly monotonically: {c} <= {last_c_box[0]}"
    last_c_box[0] = c
    seen.add(wf_id)
    return True

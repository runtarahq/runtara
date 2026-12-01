"""Shared opaque-box helpers for E2E-M4 Tier 3 & Tier 4 contract tests."""

from __future__ import annotations

import copy
import re
import time
import uuid
from typing import Any, Callable

from ui_contracts.client import ApiClient, ApiResult
from ui_contracts.runner import TestContext
from ui_contracts.sse import SseClient, SseEvent
from ui_contracts.tests._helpers_m2 import (
    create_space,
    create_temp_schemas,
    mcp_call,
    mcp_initialize,
    parse_mcp_payload,
    snapshot_and_restore_workspace,
    unique_ident,
    unique_name,
    validate_source,
    workflow_source,
    WorkflowSource,
)
from ui_contracts.tests._helpers_m3 import (
    LocalStepServer,
    SpaceSetup,
    assert_scope_denied,
    build_error_source,
    build_finish_source,
    build_http_conn_source,
    build_obm_rw_source,
    build_template_a_multistep_source,
    build_template_b1_delay_source,
    build_template_b2_inflight_http_source,
    build_template_c_retry_step2_source,
    build_template_d1_choice_decision_source,
    build_template_d2_form_decision_source,
    create_compile_execute_workflow,
    create_obm_row,
    create_obm_schema,
    create_sealed_http_bearer_connection,
    create_sealed_stripe_connection,
    create_workflow,
    ensure_org_dimensions_and_spaces,
    execute_workflow,
    get_decision_for_run,
    get_workspace,
    open_sse,
    poll_instance,
    poll_instance_status,
    require_readonly_client,
    resolve_object_model_connection_id,
    safe_delete_connection,
    safe_delete_schema,
    safe_delete_trigger,
    safe_delete_workflow,
    safe_stop_instance,
    set_sse_topics,
    uid,
    update_and_compile_workflow,
)

__all__ = [
    "LocalStepServer",
    "SpaceSetup",
    "assert_scope_denied",
    "build_embed_handoff_source",
    "build_error_source",
    "build_finish_source",
    "build_http_conn_source",
    "build_obm_rw_source",
    "build_obm_rw_input_source",
    "build_template_a_multistep_source",
    "build_template_b1_delay_source",
    "build_template_b2_inflight_http_source",
    "build_template_c_retry_step2_source",
    "build_template_d1_choice_decision_source",
    "build_template_d2_form_decision_source",
    "cleanup_invitations_by_emails",
    "cleanup_pending_app_connections",
    "collect_sse_until",
    "create_app_workflow_needing_connection",
    "create_child_space",
    "create_compile_execute_workflow",
    "create_obm_row",
    "create_obm_schema",
    "create_pending_start",
    "create_sealed_http_bearer_connection",
    "create_sealed_stripe_connection",
    "create_space",
    "create_temp_schemas",
    "create_workflow",
    "ensure_org_dimensions_and_spaces",
    "ev_cursor",
    "ev_payload",
    "ev_topics",
    "ev_type",
    "execute_workflow",
    "get_decision_for_run",
    "get_workspace",
    "is_mcp_enabled",
    "mcp_call",
    "mcp_initialize",
    "open_sse",
    "parse_mcp_payload",
    "poll_instance",
    "poll_instance_status",
    "require_readonly_client",
    "resolve_object_model_connection_id",
    "safe_delete_connection",
    "safe_delete_invitation",
    "safe_delete_schema",
    "safe_delete_trigger",
    "safe_delete_workflow",
    "safe_stop_instance",
    "set_sse_topics",
    "snapshot_and_restore_setup",
    "snapshot_and_restore_workspace",
    "submit_decision",
    "uid",
    "unique_ident",
    "unique_name",
    "update_and_compile_workflow",
    "validate_source",
]

_CURSOR_RE = re.compile(r"^[0-9]{12}$")


def ev_type(ev: SseEvent) -> str:
    """Return the logical SSE event type from JSON envelope `type` or frame `event`."""
    if isinstance(ev.json_data, dict) and isinstance(ev.json_data.get("type"), str):
        return ev.json_data["type"]
    return ev.event


def ev_payload(ev: SseEvent) -> dict[str, Any]:
    """Return the `data` object from an SSE event JSON envelope."""
    if isinstance(ev.json_data, dict) and isinstance(ev.json_data.get("data"), dict):
        return ev.json_data["data"]
    return {}


def ev_topics(ev: SseEvent) -> list[str]:
    """Return matched topic strings from an SSE event JSON envelope."""
    if isinstance(ev.json_data, dict) and isinstance(ev.json_data.get("topics"), list):
        return [str(t) for t in ev.json_data["topics"]]
    return []


def ev_cursor(ev: SseEvent) -> str:
    """Return and validate the 12-digit monotonic cursor from an SSE event."""
    cursor = (
        ev.json_data["cursor"]
        if isinstance(ev.json_data, dict) and isinstance(ev.json_data.get("cursor"), str)
        else str(ev.id or "")
    )
    assert _CURSOR_RE.fullmatch(cursor), f"Expected 12-digit SSE cursor, got {cursor!r} on {ev!r}"
    return cursor


def collect_sse_until(
    sse: SseClient,
    predicates: dict[str, Callable[[SseEvent], bool]],
    *,
    timeout_s: float = 12.0,
    min_cursor: str | None = None,
) -> dict[str, SseEvent]:
    """Collect SSE events in a single `timeout=remaining` loop until all predicates match.

    Never invokes `read_event` again after a `TimeoutError` on the underlying SocketIO
    stream. Verifies cursor format and monotonic progression across received events.
    """
    if not predicates:
        return {}
    matched: dict[str, SseEvent] = {}
    seen: list[str] = []
    prev_cursor: str | None = None
    deadline = time.monotonic() + timeout_s

    while len(matched) < len(predicates):
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            break
        try:
            ev = sse.read_event(timeout=remaining)
        except TimeoutError:
            break
        if ev is None:
            break

        cur = ev_cursor(ev)
        if prev_cursor is not None:
            assert cur >= prev_cursor, f"SSE cursor regressed: {cur!r} < {prev_cursor!r}"
        prev_cursor = cur

        seen.append(f"{ev_type(ev)}:{cur}")
        for key, pred in predicates.items():
            if key not in matched and pred(ev):
                if min_cursor is not None:
                    assert cur >= min_cursor, (
                        f"Matched {key!r} cursor {cur!r} < min_cursor {min_cursor!r}"
                    )
                matched[key] = ev

    missing = [k for k in predicates if k not in matched]
    assert not missing, (
        f"Timed out after {timeout_s:.1f}s waiting for SSE predicates {missing}; seen={seen}"
    )
    return matched


def snapshot_and_restore_setup(
    ctx: TestContext,
    client: ApiClient | None = None,
) -> dict[str, Any]:
    """Snapshot `GET /api/onboarding/setup` and restore mutable wizard fields on cleanup."""
    active_client = client or ctx.client
    res = active_client.get(active_client.onboarding_path("/setup"))
    res.assert_live_cursor()
    orig = res.assert_envelope_ok(200)
    assert isinstance(orig, dict), f"Expected setup dict, got {orig!r}"

    snap_page = orig.get("page", 1)
    snap_areas = copy.deepcopy(orig.get("areas", []))
    snap_other = orig.get("somethingElse", "")
    snap_invs = copy.deepcopy(orig.get("invitations", []))

    def _restore() -> None:
        patch_res = active_client.patch(
            active_client.onboarding_path("/setup"),
            json_body={
                "page": snap_page,
                "areas": snap_areas,
                "somethingElse": snap_other,
                "invitations": snap_invs,
            },
        )
        patch_res.assert_status(200)

    ctx.add_cleanup(_restore)
    return copy.deepcopy(orig)


def safe_delete_invitation(client: ApiClient, invite_id: str) -> None:
    """Best-effort revoke of a workspace invitation (`DELETE /people/invitations/{id}`)."""
    try:
        client.delete(client.runtime_path(f"/people/invitations/{invite_id}"))
    except Exception:  # noqa: BLE001
        pass


def cleanup_invitations_by_emails(
    ctx: TestContext,
    emails: list[str],
    client: ApiClient | None = None,
) -> None:
    """Register LIFO cleanup that revokes any invitations matching `emails`."""
    active_client = client or ctx.client
    wanted = {e.strip().lower() for e in emails if e and e.strip()}

    def _cleanup() -> None:
        if not wanted:
            return
        res = active_client.get(active_client.runtime_path("/people"))
        if res.status != 200 or not isinstance(res.json_body, dict):
            return
        for inv in res.json_body.get("invitations") or []:
            if isinstance(inv, dict) and str(inv.get("email") or "").strip().lower() in wanted:
                inv_id = str(inv.get("id") or "")
                if inv_id:
                    safe_delete_invitation(active_client, inv_id)

    ctx.add_cleanup(_cleanup)


def is_mcp_enabled(client: ApiClient) -> bool:
    """Return True if the tenant's `GET /api/runtime/entitlements` enables `features.mcp`."""
    res = client.get(client.runtime_path("/entitlements"))
    res.assert_status(200)
    body = res.json_body
    if not isinstance(body, dict):
        return False
    features = body.get("features") or {}
    return bool(isinstance(features, dict) and features.get("mcp"))


def create_child_space(
    client: ApiClient,
    *,
    name: str,
    parent_id: str,
    dimension_id: str | None = None,
    icon: str | None = None,
) -> dict[str, Any]:
    """Create a space via `POST /api/runtime/spaces`, asserting `201` and `Live-Cursor`."""
    body: dict[str, Any] = {"name": name[:60], "parentId": parent_id}
    if dimension_id is not None:
        body["dimensionId"] = dimension_id
    if icon is not None:
        body["icon"] = icon
    res = client.post(client.runtime_path("/spaces"), json_body=body)
    res.assert_live_cursor()
    space = res.assert_envelope_ok(201)
    assert isinstance(space, dict) and space.get("id"), f"Expected Space dict, got {space!r}"
    return space


def create_pending_start(
    ctx: TestContext,
    *,
    space_id: str,
    source: str,
    tags: list[str] | None = None,
    name: str | None = None,
    app: str | None = None,
    client: ApiClient | None = None,
) -> tuple[str, dict[str, Any], ApiResult]:
    """Create a pending start trigger via `POST /triggers` and register LIFO cleanup."""
    active_client = client or ctx.client
    body: dict[str, Any] = {
        "spaceId": space_id,
        "source": source,
        "name": name or f"Start-{source}-{uid()}",
    }
    if tags is not None:
        body["tags"] = tags
    if app is not None:
        body["app"] = app

    res = active_client.post(active_client.runtime_path("/triggers"), json_body=body)
    res.assert_live_cursor()
    start = res.assert_envelope_ok(201)
    assert isinstance(start, dict) and start.get("id"), f"Expected PendingStart, got {start!r}"
    trig_id = str(start["id"])
    ctx.add_cleanup(lambda tid=trig_id: safe_delete_trigger(active_client, tid))
    return trig_id, start, res


def submit_decision(
    client: ApiClient,
    *,
    wf_id: str,
    run_id: str,
    req_id: str,
    payload: dict[str, Any],
    note: str | None = None,
    operation_id: str | None = None,
) -> tuple[dict[str, Any], ApiResult]:
    """Submit a single workflow decision via `POST .../actions/{req_id}/submit`."""
    body: dict[str, Any] = {
        "operationId": operation_id or str(uuid.uuid4()),
        "requestId": req_id,
        "payload": payload,
    }
    if note is not None:
        body["note"] = note
    res = client.post(
        client.runtime_path(f"/workflows/{wf_id}/instances/{run_id}/actions/{req_id}/submit"),
        json_body=body,
    )
    res.assert_live_cursor()
    data = res.assert_envelope_ok(200)
    assert isinstance(data, dict), f"Expected submit receipt dict, got {data!r}"
    return data, res


def build_obm_rw_input_source(
    name: str,
    schema_name: str,
    connection_id: str,
    *,
    fail_after_write: bool = True,
) -> WorkflowSource:
    """Build an object-model writer workflow whose `sku` comes from workflow input `:sku`.

    Unlike `build_obm_rw_source` (which embeds a static literal `sku`), this builder allows
    multiple runs of the same compiled workflow to insert distinct `sku` values against
    `create_obm_schema`'s `unique: True` partial unique index.
    """
    return build_obm_rw_source(
        name,
        schema_name,
        connection_id,
        fail_after_write=fail_after_write,
        sku_from_input=True,
    )


def build_embed_handoff_source(
    name: str,
    child_workflow_id: str,
    *,
    child_version: str | int = "latest",
) -> WorkflowSource:
    """Build a parent workflow whose `handoff` step runs `child_workflow_id` as a child workflow."""
    version = ":latest" if child_version == "latest" else str(int(child_version))
    return workflow_source(
        name,
        f"""(let [handoff (child/run {{}} {{:name "Handoff to Child Workflow" :version {version}}})]
    {{:ok true}})""",
        requires=(f"workflow.{child_workflow_id} :as child",),
    )


def cleanup_pending_app_connections(
    ctx: TestContext,
    space_id: str,
    client: ApiClient | None = None,
) -> list[str]:
    """Register LIFO cleanup for all `PENDING_CONFIRMATION` connections in `space_id`."""
    active_client = client or ctx.client
    res = active_client.get(
        active_client.runtime_path("/connections"),
        query={"view": "summary", "spaceId": space_id, "flag": "attention", "size": 200},
    )
    if res.status != 200:
        return []
    page = res.assert_page_shape(max_size=200)
    pending_ids: list[str] = []
    for item in page["content"]:
        if isinstance(item, dict) and item.get("status") == "PENDING_CONFIRMATION":
            conn_id = str(item.get("id") or "")
            if conn_id:
                pending_ids.append(conn_id)
                ctx.add_cleanup(lambda cid=conn_id: safe_delete_connection(active_client, cid))
    return pending_ids


def create_app_workflow_needing_connection(
    ctx: TestContext,
    *,
    space_id: str,
    tags: list[str] | None = None,
    app: str = "Stripe",
    wf_name: str | None = None,
    client: ApiClient | None = None,
) -> tuple[str, str, str, dict[str, Any]]:
    """Create a workflow from a `source='app'` trigger before sealing its connection.

    Uses the F17-T1-04-verified flow (`POST /triggers` -> `POST /sample` -> `POST /workflow`)
    so `needsConnection` is populated without triggering `E026 AgentMissingConnection`.
    Registers LIFO cleanups for the trigger, pending connection(s), workflow, and sample run.
    """
    active_client = client or ctx.client
    trig_id, _, _ = create_pending_start(
        ctx,
        space_id=space_id,
        tags=tags,
        source="app",
        app=app,
        name=f"{app}-{uid()}",
        client=active_client,
    )
    cleanup_pending_app_connections(ctx, space_id, client=active_client)

    samp = active_client.post(
        active_client.runtime_path(f"/triggers/{trig_id}/sample"),
        json_body={},
    )
    samp.assert_status(202)

    wf_res = active_client.post(
        active_client.runtime_path(f"/triggers/{trig_id}/workflow"),
        json_body={"name": wf_name or f"{app} Flow {uid()}", "open": True},
    )
    wf_res.assert_live_cursor()
    created = wf_res.assert_envelope_ok(201)
    assert isinstance(created, dict), f"Expected CreateFromStartResponse, got {created!r}"
    wf_id = str(created["workflow"]["id"])
    run_id = str(created["runId"])
    ctx.add_cleanup(lambda wid=wf_id: safe_delete_workflow(active_client, wid))
    ctx.add_cleanup(lambda rid=run_id: safe_stop_instance(active_client, rid))
    return wf_id, trig_id, run_id, created

"""Shared opaque-box helpers for E2E-M2 contract tests (`F01`–`F13`)."""

from __future__ import annotations

import copy
import json
import time
import uuid
from typing import Any

from ui_contracts import ApiClient, ApiResult, TestContext


def unique_name(prefix: str) -> str:
    """Return a unique human-readable identifier for test resources."""
    return f"{prefix}-{uuid.uuid4().hex[:8]}"


def unique_ident(prefix: str) -> str:
    """Return a valid lowercase PostgreSQL table identifier (`<= 63` chars)."""
    clean = "".join(ch if ch.isalnum() or ch == "_" else "_" for ch in prefix.lower()).strip("_")
    if not clean or not clean[0].isalpha():
        clean = "t_" + clean
    suffix = uuid.uuid4().hex[:8]
    max_prefix = 63 - len(suffix) - 1
    return f"{clean[:max_prefix]}_{suffix}"


class WorkflowSource(str):
    """Lisp workflow source text (DSL 4.0) that remembers its `(def config {:name ...})`.

    Saving a source sets the workflow's name to its `:name`, so helpers that create a
    workflow by name use `renamed` to keep the two in step.
    """

    name: str

    def __new__(cls, text: str, name: str) -> "WorkflowSource":
        obj = super().__new__(cls, text)
        obj.name = name
        return obj

    def renamed(self, name: str) -> "WorkflowSource":
        if name == self.name:
            return self
        old, new = f":name {edn(self.name)}", f":name {edn(name)}"
        assert old in self, f"config :name not found in source: {self[:200]!r}"
        return WorkflowSource(self.replace(old, new, 1), name)


def edn(value: Any) -> str:
    """Render a JSON-like Python value as an EDN literal (map keys become keywords)."""
    if value is None:
        return "nil"
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, (int, float)):
        return json.dumps(value)
    if isinstance(value, str):
        return json.dumps(value, ensure_ascii=False)
    if isinstance(value, dict):
        return "{" + " ".join(f":{k} {edn(v)}" for k, v in value.items()) + "}"
    if isinstance(value, (list, tuple)):
        return "[" + " ".join(edn(v) for v in value) + "]"
    raise TypeError(f"Cannot render {value!r} as EDN")


def workflow_source(
    name: str,
    body: str,
    *,
    config: str = "",
    requires: tuple[str, ...] | list[str] = (),
    run_params: str = "[data]",
    durable: bool = True,
) -> WorkflowSource:
    """Build a workflow file: `body` is the `run` body, `config` extra `(def config ...)` entries,
    `requires` extra `:require` vectors such as `"http :as http"`."""
    ns = "".join(ch if ch.isalnum() else "-" for ch in name.lower()).strip("-") or "e2e"
    if ns[0].isdigit():
        ns = "wf-" + ns
    require_lines = "".join(f"\n            [{r}]" for r in requires)
    entries = f":name {edn(name)}\n   :durable {'true' if durable else 'false'}"
    if config.strip():
        entries += "\n   " + config.strip()
    text = (
        f"(ns workflow.{ns}\n  (:require [runtara.core :as wf]{require_lines}))\n\n"
        f"(def config\n  {{{entries}}})\n\n"
        f"(defn run {run_params}\n  {body.strip()})\n"
    )
    return WorkflowSource(text, name)


DEFAULT_WAIT_RESPONSE_SCHEMA = (
    '{:decision {:type :string :required true :enum ["approve" "reject"] '
    ':label "Decision" :description "Release order"}}'
)
DEFAULT_WAIT_ACTION = '{:key "e2e_approval" :correlation {:orderId "ord-e2e-1"}}'


def build_wait_for_signal_source(
    *,
    name: str | None = None,
    inputs: str | None = None,
    response_schema: str | None = None,
    action: str | None = DEFAULT_WAIT_ACTION,
    timeout_ms: int = 60_000,
    run_params: str = "[data]",
) -> WorkflowSource:
    """Build a minimal valid workflow: one `wf/wait-for-signal` step (id `wait`) whose answer is
    the output. `inputs`, `response_schema` and `action` are EDN text."""
    opts = [f":timeout-ms {timeout_ms}"]
    if action is not None:
        opts.append(f":action {action}")
    opts.append(f":response-schema {response_schema or DEFAULT_WAIT_RESPONSE_SCHEMA}")
    joined = "\n                ".join(opts)
    body = (
        "(let [wait (wf/wait-for-signal\n"
        "              {:name \"Wait for decision\"\n"
        f"                {joined}}})]\n"
        "    {:answer wait})"
    )
    return workflow_source(
        name or unique_name("e2e-wait-wf"),
        body,
        config=f":inputs {inputs}" if inputs else "",
        run_params=run_params,
    )


def validate_source(client: ApiClient, source: str) -> ApiResult:
    """Validate Lisp workflow source via `POST /api/runtime/{tenant}/workflows/graph/validate`."""
    return client.post(
        client.runtime_path("/workflows/graph/validate"), json_body={"lispSource": source}
    )


def diagnostic_codes(body: Any) -> set[str]:
    """Codes (`L021`, `E042`, ...) in a validate answer's diagnostics/errors, or a save's refusal."""
    found: set[str] = set()
    if not isinstance(body, dict):
        return found
    for d in body.get("diagnostics") or []:
        if isinstance(d, dict) and d.get("code"):
            found.add(str(d["code"]))
    for e in body.get("validationErrors") or []:
        if isinstance(e, dict) and e.get("code"):
            found.add(str(e["code"]))
    for e in body.get("errors") or []:
        text = str(e)
        if text.startswith("[") and "]" in text:
            found.add(text[1 : text.index("]")])
    return found


def create_workflow_with_cleanup(
    ctx: TestContext,
    *,
    name: str | None = None,
    description: str | None = "E2E contract test",
    client: ApiClient | None = None,
    extra_body: dict[str, Any] | None = None,
) -> dict[str, Any]:
    """Create a workflow and register LIFO `POST .../delete` cleanup."""
    active_client = client or ctx.client
    body: dict[str, Any] = {"name": name or unique_name("e2e-wf")}
    if description is not None:
        body["description"] = description
    if extra_body:
        body.update(extra_body)

    resp = active_client.post(active_client.runtime_path("/workflows/create"), json_body=body)
    wf = resp.assert_envelope_ok((200, 201))
    assert isinstance(wf, dict) and isinstance(wf.get("id"), str) and wf["id"], (
        f"Expected workflow DTO with id, got {wf!r}"
    )
    wf_id = wf["id"]

    def _delete_wf() -> None:
        del_resp = active_client.post(active_client.runtime_path(f"/workflows/{wf_id}/delete"))
        if del_resp.status not in (200, 204, 404):
            raise AssertionError(
                f"Cleanup delete workflow {wf_id} failed with {del_resp.status}: {del_resp.text[:300]}"
            )

    ctx.add_cleanup(_delete_wf)
    return wf


def update_workflow_source(
    client: ApiClient,
    workflow_id: str,
    source: str,
    *,
    expected_status: int | tuple[int, ...] = 200,
) -> ApiResult:
    """Save Lisp workflow source as a new version via `POST /workflows/{id}/update` (`lispSource`)."""
    resp = client.post(
        client.runtime_path(f"/workflows/{workflow_id}/update"),
        json_body={"lispSource": source},
    )
    resp.assert_status(expected_status)
    return resp


def compile_and_execute_wait_workflow(
    ctx: TestContext,
    source: str,
    *,
    inputs_data: dict[str, Any] | None = None,
    run_label: str | None = None,
    timeout_s: float = 30.0,
) -> tuple[str, str, dict[str, Any]]:
    """Create, update, compile, execute a `WaitForSignal` workflow and wait for its open action."""
    wf = create_workflow_with_cleanup(ctx, name=unique_name("e2e-wait-wf"))
    wf_id = wf["id"]

    upd = update_workflow_source(ctx.client, wf_id, source, expected_status=200)
    assert isinstance(upd.json_body, dict) and upd.json_body.get("success") is True, (
        f"Unexpected update response: {upd.json_body!r}"
    )
    version = upd.json_body.get("version")
    assert version is not None, f"Missing version in update response: {upd.json_body!r}"

    compile_resp = ctx.client.post(
        ctx.client.runtime_path(f"/workflows/{wf_id}/versions/{version}/compile"),
        json_body={},
        timeout=max(ctx.client.timeout, 60.0),
    )
    compile_resp.assert_status(200)
    assert isinstance(compile_resp.json_body, dict) and compile_resp.json_body.get("success") is True, (
        f"Compile failed: {compile_resp.json_body!r}"
    )

    exec_resp = ctx.client.post(
        ctx.client.runtime_path(f"/workflows/{wf_id}/execute"),
        json_body={
            "runLabel": run_label or unique_name("e2e-run"),
            "inputs": {"data": inputs_data or {}, "variables": {}},
        },
    )
    exec_data = exec_resp.assert_envelope_ok(200)
    instance_id = exec_data["instanceId"]

    def _stop_instance() -> None:
        stop_resp = ctx.client.post(
            ctx.client.runtime_path(f"/workflows/instances/{instance_id}/stop"),
            json_body={},
        )
        # 200 if live, 400/404/409 if already completed/stopped/deleted
        if stop_resp.status not in (200, 400, 404, 409):
            raise AssertionError(
                f"Cleanup stop instance {instance_id} returned {stop_resp.status}: {stop_resp.text[:300]}"
            )

    ctx.add_cleanup(_stop_instance)

    deadline = time.monotonic() + timeout_s
    last_status: str | None = None
    while time.monotonic() < deadline:
        inst_resp = ctx.client.get(ctx.client.runtime_path(f"/workflows/instances/{instance_id}"))
        if inst_resp.status == 200 and isinstance(inst_resp.json_body, dict):
            data = inst_resp.json_body.get("data")
            if isinstance(data, dict):
                last_status = data.get("status")
                if last_status in ("suspended", "waiting"):
                    act_resp = ctx.client.get(
                        ctx.client.runtime_path(f"/workflows/{wf_id}/instances/{instance_id}/actions")
                    )
                    if act_resp.status == 200:
                        act_data = act_resp.assert_envelope_ok(200)
                        actions = act_data.get("actions") if isinstance(act_data, dict) else None
                        if isinstance(actions, list) and actions:
                            return wf_id, instance_id, actions[0]
                elif last_status in ("failed", "completed", "finished", "cancelled", "stopped", "timeout"):
                    raise AssertionError(
                        f"Instance {instance_id} reached terminal status {last_status!r} before suspending: {data!r}"
                    )
        time.sleep(0.25)

    raise AssertionError(
        f"Timed out after {timeout_s}s waiting for instance {instance_id} to suspend with open action (last_status={last_status!r})"
    )


def snapshot_and_restore_workspace(
    ctx: TestContext,
    client: ApiClient | None = None,
) -> dict[str, Any]:
    """Fetch current workspace settings and register LIFO cleanup to restore them."""
    active_client = client or ctx.client
    resp = active_client.get(active_client.runtime_path("/workspace"))
    ws = resp.assert_envelope_ok(200)
    orig_name = ws["name"]
    orig_desc = ws.get("description", "")
    orig_tz = ws["timeZone"]

    def _restore() -> None:
        patch_resp = active_client.patch(
            active_client.runtime_path("/workspace"),
            json_body={
                "name": orig_name,
                "description": orig_desc,
                "timeZone": orig_tz,
            },
        )
        patch_resp.assert_status(200)

    ctx.add_cleanup(_restore)
    return copy.deepcopy(ws)


def ensure_two_dimensions(client: ApiClient) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    """Idempotently ensure the tenant has 2 dimensions (`function` + `region`)."""
    spaces_resp = client.get(client.runtime_path("/spaces"))
    data = spaces_resp.assert_envelope_ok(200)
    dimensions = data.get("dimensions", [])
    if not dimensions:
        org_payload = {
            "structure": "team_region",
            "dimensions": [
                {
                    "key": "function",
                    "name": "Function",
                    "noun": "team",
                    "noneLabel": "No function",
                    "values": ["Finance", "Operations"],
                },
                {
                    "key": "region",
                    "name": "Region",
                    "noun": "region",
                    "noneLabel": "No region",
                    "values": ["EMEA", "NA"],
                },
            ],
        }
        org_resp = client.post(client.onboarding_path("/organisation"), json_body=org_payload)
        if org_resp.status not in (201, 409):
            org_resp.assert_status((201, 409))
        spaces_resp = client.get(client.runtime_path("/spaces"))
        data = spaces_resp.assert_envelope_ok(200)
        dimensions = data.get("dimensions", [])
    if len(dimensions) == 1:
        dim_payload = (
            {
                "key": "function",
                "name": "Function",
                "noun": "team",
                "noneLabel": "No function",
            }
            if dimensions[0].get("key") == "region"
            else {
                "key": "region",
                "name": "Region",
                "noun": "region",
                "noneLabel": "No region",
            }
        )
        dim_resp = client.post(client.runtime_path("/dimensions"), json_body=dim_payload)
        if dim_resp.status not in (200, 201, 409):
            dim_resp.assert_status((200, 201, 409))
        spaces_resp = client.get(client.runtime_path("/spaces"))
        data = spaces_resp.assert_envelope_ok(200)
        dimensions = data.get("dimensions", [])
    spaces = list(data["spaces"])
    if len(dimensions) >= 2:
        ws = client.get(client.runtime_path("/workspace")).assert_envelope_ok(200)
        top_id = ws["topSpaceId"]
        for idx, dim in enumerate(dimensions[:2]):
            if not any(s.get("dimensionId") == dim["id"] for s in spaces):
                default_sp_name = f"EnsureDim{idx}-Space"
                sp_resp = client.post(
                    client.runtime_path("/spaces"),
                    json_body={"name": default_sp_name, "parentId": top_id, "dimensionId": dim["id"]},
                )
                if sp_resp.status in (200, 201):
                    spaces.append(sp_resp.assert_envelope_ok(sp_resp.status))
        spaces_resp = client.get(client.runtime_path("/spaces"))
        data = spaces_resp.assert_envelope_ok(200)
    return list(data["spaces"]), list(data["dimensions"])


def get_real_space_and_tag(client: ApiClient) -> tuple[str, str, str]:
    """Return `(top_space_id, dim0_space_id, dim1_tag_id)` using real workspace/dimension IDs."""
    ws_resp = client.get(client.runtime_path("/workspace"))
    ws = ws_resp.assert_envelope_ok(200)
    top_space_id = ws["topSpaceId"]

    spaces, dimensions = ensure_two_dimensions(client)
    assert len(dimensions) >= 2, f"Expected 2 dimensions, got {dimensions!r}"
    dim0_id = dimensions[0]["id"]
    dim1_id = dimensions[1]["id"]

    dim0_space = next((s for s in spaces if s.get("dimensionId") == dim0_id), None)
    dim1_space = next((s for s in spaces if s.get("dimensionId") == dim1_id), None)
    assert dim0_space is not None, f"No space found for dim0={dim0_id} in {spaces!r}"
    assert dim1_space is not None, f"No space found for dim1={dim1_id} in {spaces!r}"
    return top_space_id, dim0_space["id"], dim1_space["id"]


def create_space(
    client: ApiClient,
    name: str,
    *,
    parent_id: str | None = None,
    dimension_id: str | None = None,
    icon: str | None = None,
) -> dict[str, Any]:
    """Create a space, automatically supplying `topSpaceId` and `dimensionId` when needed."""
    ws_resp = client.get(client.runtime_path("/workspace"))
    top_space_id = ws_resp.assert_envelope_ok(200)["topSpaceId"]
    resolved_parent = parent_id or top_space_id

    resolved_dim = dimension_id
    if resolved_dim is None and resolved_parent == top_space_id:
        spaces_data = client.get(client.runtime_path("/spaces")).assert_envelope_ok(200)
        dims = spaces_data.get("dimensions", [])
        if dims:
            resolved_dim = dims[0]["id"]

    payload: dict[str, Any] = {"name": name, "parentId": resolved_parent}
    if resolved_dim is not None:
        payload["dimensionId"] = resolved_dim
    if icon is not None:
        payload["icon"] = icon

    resp = client.post(client.runtime_path("/spaces"), json_body=payload)
    return resp.assert_envelope_ok(201)


def create_temp_schemas(
    ctx: TestContext,
    space_id: str,
    prefixes_counts: list[tuple[str, int]],
    *,
    client: ApiClient | None = None,
) -> list[dict[str, Any]]:
    """Create unique object-model schemas in `space_id` and register LIFO `DELETE` cleanup."""
    active_client = client or ctx.client
    created: list[dict[str, Any]] = []
    for prefix, count in prefixes_counts:
        for idx in range(1, count + 1):
            ident = unique_ident(f"{prefix}_{idx:02d}")
            body = {
                "name": ident,
                "description": f"E2E temp schema {ident}",
                "tableName": ident,
                "columns": [{"name": "sku", "type": "string"}],
                "spaceId": space_id,
            }
            resp = active_client.post(
                active_client.runtime_path("/object-model/schemas"),
                json_body=body,
            )
            resp.assert_status((200, 201))
            assert isinstance(resp.json_body, dict) and resp.json_body.get("schemaId"), (
                f"Expected schemaId in create_schema response: {resp.json_body!r}"
            )
            schema_id = resp.json_body["schemaId"]

            def _delete_schema(sid: str = schema_id) -> None:
                del_resp = active_client.delete(
                    active_client.runtime_path(f"/object-model/schemas/{sid}")
                )
                if del_resp.status not in (200, 204, 404):
                    raise AssertionError(
                        f"Cleanup delete schema {sid} returned {del_resp.status}: {del_resp.text[:300]}"
                    )

            ctx.add_cleanup(_delete_schema)
            created.append({"id": schema_id, "name": ident, "tableName": ident})
    return created


def parse_mcp_payload(resp: ApiResult) -> dict[str, Any]:
    """Parse JSON-RPC payload from either plain JSON or SSE `data:` frames returned by MCP."""
    if isinstance(resp.json_body, dict):
        return resp.json_body
    for line in resp.text.splitlines():
        if line.startswith("data:"):
            raw = line[5:].strip()
            if raw:
                parsed = json.loads(raw)
                if isinstance(parsed, dict):
                    return parsed
    raise AssertionError(f"Could not parse MCP JSON-RPC response from body: {resp.text[:400]!r}")


def mcp_initialize(
    client: ApiClient,
    *,
    include_auth: bool = True,
    headers: dict[str, str] | None = None,
    tenant_prefix: bool = True,
) -> ApiResult:
    """Send an MCP `initialize` JSON-RPC request to `/mcp/{tenant}` or `/mcp`."""
    req_headers: dict[str, str] = {
        "Accept": "application/json, text/event-stream",
        "Content-Type": "application/json",
    }
    if headers:
        req_headers.update(headers)
    payload = {
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "ui-contracts-e2e", "version": "1.0"},
        },
    }
    return client.post(
        client.mcp_path("", tenant_prefix=tenant_prefix),
        json_body=payload,
        headers=req_headers,
        include_auth=include_auth,
    )


def mcp_call(
    client: ApiClient,
    session_id: str | None,
    payload: dict[str, Any],
    *,
    tenant_prefix: bool = True,
    include_auth: bool = True,
) -> ApiResult:
    """Send a JSON-RPC request inside an MCP session."""
    req_headers: dict[str, str] = {
        "Accept": "application/json, text/event-stream",
        "Content-Type": "application/json",
    }
    if session_id:
        req_headers["Mcp-Session-Id"] = session_id
    return client.post(
        client.mcp_path("", tenant_prefix=tenant_prefix),
        json_body=payload,
        headers=req_headers,
        include_auth=include_auth,
    )

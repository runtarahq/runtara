"""Shared helpers, workflow source builders, and local HTTP fixtures for E2E-M3 tests (F14–F25)."""

from __future__ import annotations

import http.server
import json
import socketserver
import threading
import time
import uuid
from dataclasses import dataclass
from typing import Any, Callable

from ui_contracts.client import ApiClient, ApiResult
from ui_contracts.runner import TestContext
from ui_contracts.sse import SseClient, SseEvent
from ui_contracts.tests._helpers_m2 import WorkflowSource, edn, workflow_source


def uid(prefix: str = "") -> str:
    """Return a short unique identifier safe for names, slugs, and run labels."""
    token = uuid.uuid4().hex[:10]
    return f"{prefix}{token}" if prefix else token


def assert_scope_denied(res: ApiResult) -> dict[str, Any]:
    """Assert `403 API_KEY_SCOPE_DENIED` matching `ScopeDenial::json_body` (`code` + `message`)."""
    return res.assert_error_shape(
        403,
        expected_code="API_KEY_SCOPE_DENIED",
        enveloped=False,
        check_both_error_and_code=False,
    )


def require_readonly_client(ctx: TestContext) -> ApiClient:
    """Return `ctx.readonly_client`, failing loudly if harness did not configure it."""
    assert ctx.readonly_client is not None, "readonly_client must be configured in TestContext"
    return ctx.readonly_client


def get_workspace(client: ApiClient, *, tenant_prefix: bool = True) -> dict[str, Any]:
    """Fetch `GET /api/runtime/workspace` and assert envelope + `Live-Cursor`."""
    res = client.get(client.runtime_path("/workspace", tenant_prefix=tenant_prefix))
    res.assert_live_cursor()
    data = res.assert_envelope_ok(200)
    assert isinstance(data, dict), f"Expected workspace dict, got {data!r}"
    return data


@dataclass
class SpaceSetup:
    """Reusable space and dimension handles for a test."""

    top_space_id: str
    me_id: str
    dim0_id: str | None
    dim1_id: str | None
    primary_space_id: str
    child_space_id: str
    tag_space_id: str | None
    other_primary_space_id: str


def ensure_org_dimensions_and_spaces(
    ctx: TestContext,
    client: ApiClient | None = None,
) -> SpaceSetup:
    """Ensure workspace has dimensions (idempotently) and allocate unique test spaces.

    Reads `GET /spaces` first and reuses existing dimensions if already organised
    (never crashing on `409 already_organised`). Always creates unique space names
    (`<= 60` chars) so repeated/parallel runs never collide.
    """
    api = client or ctx.client
    ws = get_workspace(api)
    top_space_id = str(ws["topSpaceId"])
    me = ws.get("me") or {}
    me_id = str(me.get("id") or "")

    spaces_res = api.get(api.runtime_path("/spaces"))
    spaces_res.assert_live_cursor()
    spaces_data = spaces_res.assert_envelope_ok(200)
    dimensions: list[dict[str, Any]] = list(spaces_data.get("dimensions") or [])

    if not dimensions:
        org_payload = {
            "structure": "team_region",
            "dimensions": [
                {
                    "key": "function",
                    "name": "Function",
                    "noun": "team",
                    "noneLabel": "No function",
                    "values": [f"TeamA-{uid()}", f"TeamB-{uid()}"],
                },
                {
                    "key": "region",
                    "name": "Region",
                    "noun": "region",
                    "noneLabel": "No region",
                    "values": [f"RegA-{uid()}", f"RegB-{uid()}"],
                },
            ],
        }
        org_res = api.post(api.onboarding_path("/organisation"), json_body=org_payload)
        if org_res.status not in (200, 201, 409):
            org_res.assert_status((200, 201))
        spaces_res = api.get(api.runtime_path("/spaces"))
        spaces_data = spaces_res.assert_envelope_ok(200)
        dimensions = sorted(
            list(spaces_data.get("dimensions") or []),
            key=lambda d: int(d.get("position", 0)),
        )
    else:
        dimensions = sorted(dimensions, key=lambda d: int(d.get("position", 0)))

    dim0_id = str(dimensions[0]["id"]) if len(dimensions) >= 1 else None
    dim1_id = str(dimensions[1]["id"]) if len(dimensions) >= 2 else None

    def _create_space(name: str, parent_id: str, dimension_id: str | None) -> str:
        body: dict[str, Any] = {"name": name[:60], "parentId": parent_id}
        if dimension_id is not None and parent_id == top_space_id:
            body["dimensionId"] = dimension_id
        res = api.post(api.runtime_path("/spaces"), json_body=body)
        data = res.assert_envelope_ok((200, 201))
        return str(data["id"])

    primary_space_id = _create_space(f"sp-{uid()}", top_space_id, dim0_id)
    child_space_id = _create_space(f"child-{uid()}", primary_space_id, None)
    other_primary_space_id = _create_space(f"alt-{uid()}", top_space_id, dim0_id)
    tag_space_id = _create_space(f"reg-{uid()}", top_space_id, dim1_id) if dim1_id else None

    return SpaceSetup(
        top_space_id=top_space_id,
        me_id=me_id,
        dim0_id=dim0_id,
        dim1_id=dim1_id,
        primary_space_id=primary_space_id,
        child_space_id=child_space_id,
        tag_space_id=tag_space_id,
        other_primary_space_id=other_primary_space_id,
    )


# ---------------------------------------------------------------------------
# Best-effort cleanup wrappers (never mask test errors or fail on already-gone)
# ---------------------------------------------------------------------------


def safe_delete_connection(client: ApiClient, conn_id: str) -> None:
    try:
        res = client.delete(client.runtime_path(f"/connections/{conn_id}"))
        if res.status not in (200, 204, 404):
            pass
    except Exception:  # noqa: BLE001
        pass


def safe_delete_schema(client: ApiClient, schema_id: str) -> None:
    try:
        client.delete(client.runtime_path(f"/object-model/schemas/{schema_id}"))
    except Exception:  # noqa: BLE001
        pass


def safe_delete_workflow(client: ApiClient, workflow_id: str) -> None:
    try:
        client.post(client.runtime_path(f"/workflows/{workflow_id}/delete"), json_body={})
    except Exception:  # noqa: BLE001
        pass


def safe_stop_instance(client: ApiClient, instance_id: str) -> None:
    try:
        client.post(client.runtime_path(f"/workflows/instances/{instance_id}/stop"), json_body={})
    except Exception:  # noqa: BLE001
        pass


def safe_delete_trigger(client: ApiClient, trigger_id: str) -> None:
    try:
        client.delete(client.runtime_path(f"/triggers/{trigger_id}"))
    except Exception:  # noqa: BLE001
        pass


# ---------------------------------------------------------------------------
# Connection & Object Model helpers
# ---------------------------------------------------------------------------


def create_sealed_stripe_connection(
    ctx: TestContext,
    *,
    title: str | None = None,
    space_id: str | None = None,
    tags: list[str] | None = None,
    secret_key: str | None = None,
    register_cleanup: bool = True,
) -> tuple[str, dict[str, Any]]:
    """Create a `stripe_api_key` connection via `ctx.seal_helper.create`."""
    req: dict[str, Any] = {
        "title": title or f"Stripe {uid()}",
        "integrationId": "stripe_api_key",
        "connectionParameters": {"secret_key": secret_key or f"sk_test_{uid()}"},
    }
    if space_id is not None:
        req["spaceId"] = space_id
    if tags is not None:
        req["tags"] = tags
    res = ctx.seal_helper.create(req)
    res.assert_status((200, 201))
    assert isinstance(res.json_body, dict) and res.json_body.get("success") is True, (
        f"Expected connection create success, got {res.status} {res.text[:300]}"
    )
    conn_id = str(res.json_body["connectionId"])
    if register_cleanup:
        ctx.add_cleanup(lambda cid=conn_id: safe_delete_connection(ctx.client, cid))
    return conn_id, req


def create_sealed_http_bearer_connection(
    ctx: TestContext,
    *,
    title: str | None = None,
    base_url: str = "https://api.example.com",
    token: str | None = None,
    space_id: str | None = None,
    tags: list[str] | None = None,
    register_cleanup: bool = True,
) -> tuple[str, dict[str, Any]]:
    """Create an `http_bearer` connection via `ctx.seal_helper.create`."""
    req: dict[str, Any] = {
        "title": title or f"HTTP {uid()}",
        "integrationId": "http_bearer",
        "connectionParameters": {
            "base_url": base_url,
            "token": token or f"tok_{uid()}",
        },
    }
    if space_id is not None:
        req["spaceId"] = space_id
    if tags is not None:
        req["tags"] = tags
    res = ctx.seal_helper.create(req)
    res.assert_status((200, 201))
    assert isinstance(res.json_body, dict) and res.json_body.get("success") is True, (
        f"Expected http_bearer create success, got {res.status} {res.text[:300]}"
    )
    conn_id = str(res.json_body["connectionId"])
    if register_cleanup:
        ctx.add_cleanup(lambda cid=conn_id: safe_delete_connection(ctx.client, cid))
    return conn_id, req


def resolve_object_model_connection_id(client: ApiClient) -> str:
    """Resolve the tenant's active `postgres` connection ID for `object_model` steps."""

    def _extract_items(body: Any) -> list[dict[str, Any]]:
        if not isinstance(body, dict):
            return []
        if isinstance(body.get("connections"), list):
            return [c for c in body["connections"] if isinstance(c, dict)]
        data = body.get("data")
        if isinstance(data, dict) and isinstance(data.get("content"), list):
            return [c for c in data["content"] if isinstance(c, dict)]
        if isinstance(body.get("content"), list):
            return [c for c in body["content"] if isinstance(c, dict)]
        return []

    def _pick_postgres_conn(items: list[dict[str, Any]], *, allow_implicit: bool) -> str | None:
        candidates: list[dict[str, Any]] = []
        for item in items:
            if not item.get("id"):
                continue
            status = str(item.get("status") or "").upper()
            if status and status != "ACTIVE":
                continue
            integ = str(item.get("integrationId") or "").lower()
            app = str(item.get("app") or "").lower()
            title = str(item.get("title") or "")
            if (
                integ == "postgres"
                or app in ("postgres", "postgresql")
                or title == "Object Model Database"
                or (allow_implicit and not integ and not app)
            ):
                candidates.append(item)
        if not candidates:
            return None
        for item in candidates:
            if item.get("title") == "Object Model Database":
                return str(item["id"])
        return str(candidates[0]["id"])

    legacy_res = client.get(
        client.runtime_path("/connections"),
        query={"integrationId": "postgres"},
    )
    if legacy_res.status == 200:
        found = _pick_postgres_conn(_extract_items(legacy_res.json_body), allow_implicit=True)
        if found:
            return found

    summary_res = client.get(
        client.runtime_path("/connections"),
        query={"view": "summary", "size": 200},
    )
    if summary_res.status == 200:
        found = _pick_postgres_conn(_extract_items(summary_res.json_body), allow_implicit=False)
        if found:
            return found

    raise AssertionError(
        "Expected an ACTIVE postgres connection (e.g. 'Object Model Database') for object_model steps; "
        f"legacy=({legacy_res.status}) {legacy_res.text[:250]} | "
        f"summary=({summary_res.status}) {summary_res.text[:250]}"
    )


def create_obm_schema(
    ctx: TestContext,
    client: ApiClient,
    *,
    name: str | None = None,
    space_id: str | None = None,
    tags: list[str] | None = None,
    register_cleanup: bool = True,
) -> tuple[str, str]:
    """Create an object-model schema and return `(schema_id, schema_name)`."""
    schema_name = name or f"tbl_{uid()}"
    body: dict[str, Any] = {
        "name": schema_name,
        "description": "E2E contract test schema",
        "tableName": schema_name,
        "columns": [
            {"name": "sku", "type": "string", "nullable": False, "unique": True},
            {"name": "total", "type": "integer", "nullable": True, "unique": False},
        ],
    }
    if space_id is not None:
        body["spaceId"] = space_id
    if tags is not None:
        body["tags"] = tags
    res = client.post(client.runtime_path("/object-model/schemas"), json_body=body)
    res.assert_status((200, 201))
    assert isinstance(res.json_body, dict) and res.json_body.get("success") is True, (
        f"Expected schema create success, got {res.status} {res.text[:300]}"
    )
    schema_id = str(res.json_body["schemaId"])
    if register_cleanup:
        ctx.add_cleanup(lambda sid=schema_id: safe_delete_schema(client, sid))
    return schema_id, schema_name


def create_obm_row(
    client: ApiClient,
    schema_id: str,
    *,
    sku: str | None = None,
    total: int = 42,
) -> str:
    """Insert a row into an object-model schema and return `instanceId`."""
    res = client.post(
        client.runtime_path("/object-model/instances"),
        json_body={
            "schemaId": schema_id,
            "properties": {"sku": sku or f"SKU-{uid()}", "total": total},
        },
    )
    res.assert_status((200, 201))
    assert isinstance(res.json_body, dict) and res.json_body.get("success") is True, (
        f"Expected instance create success, got {res.status} {res.text[:300]}"
    )
    return str(res.json_body["instanceId"])


# ---------------------------------------------------------------------------
# Workflow source builders (Lisp, DSL 4.0)
# ---------------------------------------------------------------------------


def build_finish_source(name: str = "wf-finish") -> WorkflowSource:
    """A workflow with one recorded step (`finish`, a set-state) that finishes with `{:ok true}`."""
    return workflow_source(
        name,
        """(let [finish (wf/set-state {:ok true} {:name "Finish"})]
    {:ok true})""",
        config=":state {:ok {:type :boolean}}",
    )


def build_error_source(name: str = "wf-error", code: str = "E2E_FAILURE") -> WorkflowSource:
    """A workflow whose only step (`fail`) fails with a transient error."""
    return workflow_source(
        name,
        f"""(wf/fail {{:id "fail" :name "Fail Step" :code {edn(code)}
            :message "Intentional E2E failure" :category :transient :severity :warning}})""",
    )


def build_template_a_multistep_source(name: str = "wf-multistep") -> WorkflowSource:
    """Template A: `init_state` -> `if :takeMain` (step `cond_1`) -> `main_finish` (true) /
    `alt_log` -> `alt_finish` (false): five steps, three on the main path."""
    return workflow_source(
        name,
        """(let [init_state (wf/set-state {:order (:order data) :stage "checked"}
                                {:name "Initialize Order State"})]
    (if (= (:takeMain data) true)
      (let [main_finish (wf/set-state {:stage "main"} {:name "Complete Main Path"})]
        {:order (:order data) :path "main"})
      (let [alt_log (wf/log :info "Alternate branch executed" {:name "Log Alternate Path"})
            alt_finish (wf/set-state {:stage "alt"} {:name "Complete Alternate Path"})]
        {:order (:order data) :path "alt"})))""",
        config=""":inputs {:order {:type :string :required true}
            :takeMain {:type :boolean :required true}}
   :state {:order {:type :string :label "Order"}
           :stage {:type :string :label "Stage"}}""",
    )


def build_template_b1_delay_source(
    name: str = "wf-delay",
    duration_ms: int = 45000,
) -> WorkflowSource:
    """Template B1: `mark` (set-state) -> durable `sleep_step` delay (>= 30s) -> output."""
    return workflow_source(
        name,
        f"""(let [mark (wf/set-state {{:phase "sleeping"}} {{:name "Mark Started"}})
        sleep_step (wf/delay {int(duration_ms)} {{:name "Wait 45 Seconds"}})]
    {{:waited true}})""",
        config=':state {:phase {:type :string :label "Phase"}}',
    )


def build_template_b2_inflight_http_source(name: str = "wf-inflight-http") -> WorkflowSource:
    """Template B2: connectionless HTTP agent step `call_hang` -> output."""
    return workflow_source(
        name,
        """(let [call_hang (http/http-request {:method "GET" :url (:url data) :timeout_ms 30000}
                                     {:name "Slow HTTP Call" :max-retries 0})]
    {:ok true})""",
        config=":inputs {:url {:type :string :required true}}",
        requires=("http :as http",),
    )


def build_template_c_retry_step2_source(name: str = "wf-retry-step2") -> WorkflowSource:
    """Template C: `step_one` (HTTP) -> `step_two` (HTTP, no retries) -> `step_three_finish`."""
    return workflow_source(
        name,
        """(let [step_one (http/http-request {:method "GET" :url (:step1Url data) :timeout_ms 5000}
                                    {:name "Step One HTTP" :max-retries 0})
        step_two (http/http-request {:method "GET" :url (:step2Url data) :timeout_ms 5000}
                                    {:name "Step Two HTTP" :max-retries 0})
        step_three_finish (wf/set-state {:done true} {:name "Final Output"})]
    {:step1 (:body step_one) :step2 (:body step_two)})""",
        config=""":inputs {:step1Url {:type :string :required true}
            :step2Url {:type :string :required true}}
   :state {:done {:type :boolean}}""",
        requires=("http :as http",),
    )


CHOICE_DECISION_RESPONSE_SCHEMA = """{:decision {:type :string :required true :default "approve"
                                               :enum ["approve" "send_replacement" "reject"]}}"""
FORM_DECISION_RESPONSE_SCHEMA = """{:decision {:type :string :required true :enum ["approve" "reject"]}
                                    :reason {:type :string :label "Reason" :min 3 :required true}}"""


def build_template_d1_choice_decision_source(
    name: str = "wf-wait-choice",
    *,
    action_key: str = "refund_approval",
    timeout_ms: int = 600000,
    question: str = "Approve refund for order?",
    response_schema: str = CHOICE_DECISION_RESPONSE_SCHEMA,
) -> WorkflowSource:
    """Template D1: `prepare` (set-state) -> `review` (wait-for-signal, choice) -> `record` -> output.

    The Lisp `:action` carries `:key`, `:correlation` and `:context` only: a decision it raises has
    no assignee and no warning, and its deadline falls back to `onTimeout: fail`.
    """
    return workflow_source(
        name,
        f"""(let [prepare (wf/set-state {{:orderId (:orderId data) :amount (:amount data) :outcome "pending"}}
                             {{:name "Prepare Order"}})
        review (wf/wait-for-signal
                 {{:name {edn(question)}
                  :timeout-ms {int(timeout_ms)}
                  :action {{:key {edn(action_key)}
                           :correlation {{:orderId (:orderId data)}}
                           :context {{:orderId (:orderId data) :amount (:amount data)}}}}
                  :response-schema {response_schema}}})
        record (wf/set-state {{:outcome (:decision review)}} {{:name "Record Decision"}})]
    {{:decision (:decision review)}})""",
        config=""":inputs {:orderId {:type :string :required true}
            :amount {:type :number :required true}}
   :state {:orderId {:type :string :label "Order"}
           :amount {:type :number :label "Amount"}
           :outcome {:type :string :label "Outcome"}}""",
    )


def build_template_d2_form_decision_source(
    name: str = "wf-wait-form",
    *,
    action_key: str = "manual_review",
) -> WorkflowSource:
    """Template D2: wait-for-signal with a multi-field form (`bulk: false`)."""
    return build_template_d1_choice_decision_source(
        name,
        action_key=action_key,
        question="Provide manual review details",
        response_schema=FORM_DECISION_RESPONSE_SCHEMA,
    )


def build_obm_rw_source(
    name: str,
    schema_name: str,
    connection_id: str,
    *,
    fail_after_write: bool = False,
    sku_from_input: bool = False,
) -> WorkflowSource:
    """Workflow writing (`write_row`) and reading (`read_rows`) an object-model schema, or, with
    `fail_after_write`, writing then failing unless `:succeed` is true. With `sku_from_input` the
    row's `sku` is the `:sku` input, so runs of one compiled version insert distinct rows."""
    assert connection_id and str(connection_id).strip(), "connection_id is required for object_model steps"
    sku = "(:sku data)" if sku_from_input else edn(f"SKU-{uid()}")
    conn = edn(str(connection_id))
    write = (
        f"(om/create-instance {{:schema_name {edn(schema_name)} :data {{:sku {sku} :total 10}}}}\n"
        f"                                      {{:connection {conn} :name \"Write Table Row\"}})"
    )
    inputs: list[str] = []
    if sku_from_input:
        inputs.append(":sku {:type :string :required true}")
    if fail_after_write:
        inputs.append(":succeed {:type :boolean :required false}")
        body = f"""(let [write_row {write}]
    (if (= (:succeed data) true)
      {{:ok true}}
      (wf/fail {{:id "fail" :name "Fail" :code "OBM_WRITER_FAIL"
                :message "Simulated failure after write" :category :transient :severity :warning}})))"""
    else:
        body = f"""(let [write_row {write}
        read_rows (om/query-instances {{:schema_name {edn(schema_name)}}}
                                      {{:connection {conn} :name "Read Table Rows"}})]
    {{:ok true}})"""
    return workflow_source(
        name,
        body,
        config=(":inputs {" + "\n            ".join(inputs) + "}") if inputs else "",
        requires=("object_model :as om",),
    )


def build_http_conn_source(name: str, connection_id: str) -> WorkflowSource:
    """Workflow with one `http` agent step (`call`) using `connection_id`."""
    return workflow_source(
        name,
        f"""(let [call (http/http-request {{:url "https://api.example.com/probe" :method "GET"}}
                               {{:connection {edn(str(connection_id))} :name "HTTP Request"}})]
    {{:ok true}})""",
        requires=("http :as http",),
    )


# ---------------------------------------------------------------------------
# Workflow lifecycle & polling helpers
# ---------------------------------------------------------------------------


def create_workflow(
    ctx: TestContext,
    client: ApiClient,
    *,
    name: str | None = None,
    space_id: str | None = None,
    tags: list[str] | None = None,
    description: str | None = None,
    track_events: bool = True,
    register_cleanup: bool = True,
) -> dict[str, Any]:
    """Create a workflow via `POST /workflows/create` and return its DTO dict."""
    wf_name = name or f"wf-{uid()}"
    body: dict[str, Any] = {"name": wf_name, "trackEvents": track_events}
    if description is not None:
        body["description"] = description
    if space_id is not None:
        body["spaceId"] = space_id
    if tags is not None:
        body["tags"] = tags
    res = client.post(client.runtime_path("/workflows/create"), json_body=body)
    data = res.assert_envelope_ok((200, 201))
    assert isinstance(data, dict) and data.get("id"), f"Missing id in workflow create: {data!r}"
    wf_id = str(data["id"])
    if register_cleanup:
        ctx.add_cleanup(lambda wid=wf_id: safe_delete_workflow(client, wid))
    return data


def update_and_compile_workflow(
    client: ApiClient,
    wf_id: str,
    source: str,
    *,
    track_events: bool = True,
) -> int:
    """Save Lisp workflow source (`lispSource`) and compile the resulting version, returning version int."""
    upd_res = client.post(
        client.runtime_path(f"/workflows/{wf_id}/update"),
        json_body={"lispSource": source, "trackEvents": track_events},
    )
    upd_res.assert_status(200)
    upd_json = upd_res.json_body or {}
    version_raw = upd_json.get("version")
    if version_raw is None and isinstance(upd_json.get("data"), dict):
        version_raw = upd_json["data"].get("version")
    if version_raw is None:
        vers_res = client.get(client.runtime_path(f"/workflows/{wf_id}/versions"))
        vers = vers_res.assert_envelope_ok(200)
        assert isinstance(vers, list) and vers, f"No versions found for {wf_id}"
        version_raw = vers[0].get("versionNumber") or vers[0].get("version")
    version = int(version_raw)

    comp_res = client.post(
        client.runtime_path(f"/workflows/{wf_id}/versions/{version}/compile"),
        json_body={},
    )
    comp_res.assert_status(200)
    assert isinstance(comp_res.json_body, dict) and comp_res.json_body.get("success") is True, (
        f"Compile failed for {wf_id} v{version}: {comp_res.text[:400]}"
    )
    return version


def execute_workflow(
    ctx: TestContext,
    client: ApiClient,
    wf_id: str,
    *,
    inputs_data: dict[str, Any] | None = None,
    variables: dict[str, Any] | None = None,
    run_label: str | None = None,
    register_stop_cleanup: bool = True,
) -> tuple[str, dict[str, Any]]:
    """Execute a compiled workflow and return `(instance_id, data)`."""
    body: dict[str, Any] = {
        "inputs": {"data": inputs_data or {}, "variables": variables or {}},
    }
    if run_label is not None:
        body["runLabel"] = run_label
    res = client.post(client.runtime_path(f"/workflows/{wf_id}/execute"), json_body=body)
    data = res.assert_envelope_ok((200, 201))
    assert isinstance(data, dict) and data.get("instanceId"), f"Missing instanceId: {data!r}"
    run_id = str(data["instanceId"])
    if register_stop_cleanup:
        ctx.add_cleanup(lambda rid=run_id: safe_stop_instance(client, rid))
    return run_id, data


def create_compile_execute_workflow(
    ctx: TestContext,
    client: ApiClient,
    *,
    source: WorkflowSource,
    name: str | None = None,
    space_id: str | None = None,
    tags: list[str] | None = None,
    inputs_data: dict[str, Any] | None = None,
    run_label: str | None = None,
    track_events: bool = True,
    wait_for_status: str | tuple[str, ...] | None = None,
    timeout_s: float = 20.0,
) -> tuple[str, int, str, dict[str, Any] | None]:
    """Create, update, compile, and execute a workflow with LIFO cleanup registered.

    Returns `(wf_id, version, run_id, detail_or_none)`.
    """
    if name is not None:
        # Saving a source names the workflow after its `:name`: keep the created name.
        source = source.renamed(name)
    wf_dto = create_workflow(
        ctx,
        client,
        name=source.name,
        space_id=space_id,
        tags=tags,
        track_events=track_events,
    )
    wf_id = str(wf_dto["id"])
    version = update_and_compile_workflow(client, wf_id, source, track_events=track_events)
    run_id, _ = execute_workflow(
        ctx,
        client,
        wf_id,
        inputs_data=inputs_data,
        run_label=run_label,
    )
    detail: dict[str, Any] | None = None
    if wait_for_status is not None:
        detail = poll_instance_status(client, run_id, wait_for_status, timeout_s=timeout_s)
    return wf_id, version, run_id, detail


def poll_instance(
    client: ApiClient,
    instance_id: str,
    predicate: Callable[[dict[str, Any]], bool],
    *,
    timeout_s: float = 20.0,
    interval_s: float = 0.25,
) -> dict[str, Any]:
    """Poll `GET /workflows/instances/{instance_id}` until `predicate(data)` holds."""
    deadline = time.monotonic() + timeout_s
    last_detail: dict[str, Any] | None = None
    while True:
        res = client.get(client.runtime_path(f"/workflows/instances/{instance_id}"))
        if res.status == 200 and isinstance(res.json_body, dict) and res.json_body.get("success") is True:
            detail = res.json_body.get("data")
            if isinstance(detail, dict):
                last_detail = detail
                if predicate(detail):
                    return detail
        if time.monotonic() >= deadline:
            raise AssertionError(
                f"Timed out after {timeout_s:.1f}s polling instance {instance_id}; "
                f"last_status={res.status}, last_detail={last_detail!r}"
            )
        time.sleep(interval_s)


def poll_instance_status(
    client: ApiClient,
    instance_id: str,
    target_statuses: str | tuple[str, ...],
    *,
    timeout_s: float = 20.0,
    interval_s: float = 0.25,
) -> dict[str, Any]:
    """Poll instance detail until `status` is in `target_statuses`."""
    allowed = (target_statuses,) if isinstance(target_statuses, str) else tuple(target_statuses)
    return poll_instance(
        client,
        instance_id,
        lambda d: d.get("status") in allowed,
        timeout_s=timeout_s,
        interval_s=interval_s,
    )


def get_decision_for_run(client: ApiClient, instance_id: str, *, timeout_s: float = 20.0) -> tuple[str, dict[str, Any]]:
    """Wait until a run reaches `waiting` with `decisionId` and fetch `GET /operations/requests/{id}`."""
    detail = poll_instance(
        client,
        instance_id,
        lambda d: d.get("status") == "suspended" and bool(d.get("decisionId")),
        timeout_s=timeout_s,
    )
    req_id = str(detail["decisionId"])
    dec_res = client.get(client.runtime_path(f"/operations/requests/{req_id}"))
    dec_res.assert_live_cursor()
    decision = dec_res.assert_envelope_ok(200)
    assert isinstance(decision, dict), f"Expected Decision dict, got {decision!r}"
    return req_id, decision


# ---------------------------------------------------------------------------
# SSE helpers
# ---------------------------------------------------------------------------


def open_sse(
    ctx: TestContext,
    *,
    client_id: str | None = None,
    client: ApiClient | None = None,
    last_event_id: str | None = None,
    last_event_id_query: str | None = None,
    tenant_prefix: bool = True,
    timeout: float | None = None,
) -> tuple[SseClient, str, SseEvent]:
    """Open an SSE stream, register cleanup, and wait for `event: ready`."""
    cid = client_id or f"sse-{uid()}"
    api = client or ctx.client
    kwargs: dict[str, Any] = {
        "client_id": cid,
        "tenant_id": api.tenant_id,
        "token": api.token,
        "origin": api.origin,
        "tenant_prefix": tenant_prefix,
    }
    if last_event_id is not None:
        kwargs["last_event_id"] = last_event_id
    if last_event_id_query is not None:
        kwargs["last_event_id_query"] = last_event_id_query
    if timeout is not None:
        kwargs["timeout"] = timeout

    sse = ctx.sse_factory(**kwargs)
    ctx.add_cleanup(sse.close)
    sse.connect()
    assert sse.status == 200, f"Expected SSE 200, got {sse.status}: {sse.read_error_body()!r}"
    ready = sse.read_until_ready()
    return sse, cid, ready


def set_sse_topics(
    client: ApiClient,
    client_id: str,
    topics: list[str],
    *,
    tenant_prefix: bool = True,
) -> tuple[dict[str, Any], ApiResult]:
    """Set client SSE topics via `PUT /api/live/.../clients/{id}/topics`."""
    res = client.put(
        client.live_path(f"/clients/{client_id}/topics", tenant_prefix=tenant_prefix),
        json_body={"topics": topics},
    )
    res.assert_live_cursor()
    data = res.assert_envelope_ok(200)
    assert isinstance(data, dict), f"Expected topic response dict, got {data!r}"
    return data, res


# ---------------------------------------------------------------------------
# Local ThreadingHTTPServer fixture for deterministic F20/F21/F25 steps
# ---------------------------------------------------------------------------


class _ReusableThreadingHTTPServer(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True


class LocalStepServer:
    """Test-local HTTP server for deterministic step failure/recovery and in-flight gating.

    Routes:
    - `GET /step1`: always 200, increments `step1_hits`.
    - `GET /step2`: 500 while `fail_step2=True`, else 200; increments `step2_hits`.
    - `GET /hang`: blocks on `hang_release` (or `hang_timeout_s`), then 200.
    - `GET /gate`: increments `gate_hits`, notifies `gate_entered`, blocks on `gate_release`, then 200.
    """

    def __init__(self, *, fail_step2: bool = True, hang_timeout_s: float = 30.0) -> None:
        self.fail_step2 = fail_step2
        self.hang_timeout_s = hang_timeout_s
        self.step1_hits = 0
        self.step2_hits = 0
        self.hang_hits = 0
        self.gate_hits = 0
        self.lock = threading.Lock()
        self.hang_entered = threading.Event()
        self.hang_release = threading.Event()
        self.gate_entered = threading.Event()
        self.gate_release = threading.Event()
        self._server: _ReusableThreadingHTTPServer | None = None
        self._thread: threading.Thread | None = None
        self.port: int = 0

    @property
    def base_url(self) -> str:
        return f"http://127.0.0.1:{self.port}"

    def url(self, path: str) -> str:
        tail = path if path.startswith("/") else "/" + path
        return f"{self.base_url}{tail}"

    def start(self, ctx: TestContext | None = None) -> "LocalStepServer":
        owner = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, format: str, *args: object) -> None:  # noqa: A002
                return

            def _write_json(self, status: int, body: dict[str, Any]) -> None:
                raw = json.dumps(body).encode("utf-8")
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                try:
                    self.wfile.write(raw)
                except BrokenPipeError:
                    pass

            def do_GET(self) -> None:  # noqa: N802
                path = self.path.split("?", 1)[0]
                if path == "/step1":
                    with owner.lock:
                        owner.step1_hits += 1
                        hits = owner.step1_hits
                    self._write_json(200, {"step": 1, "hits": hits})
                elif path == "/step2":
                    with owner.lock:
                        owner.step2_hits += 1
                        hits = owner.step2_hits
                        should_fail = owner.fail_step2
                    if should_fail:
                        self._write_json(500, {"error": "transient", "hits": hits})
                    else:
                        self._write_json(200, {"step": 2, "hits": hits})
                elif path == "/hang":
                    with owner.lock:
                        owner.hang_hits += 1
                    owner.hang_entered.set()
                    owner.hang_release.wait(timeout=owner.hang_timeout_s)
                    self._write_json(200, {"ok": True})
                elif path == "/gate":
                    with owner.lock:
                        owner.gate_hits += 1
                    owner.gate_entered.set()
                    owner.gate_release.wait(timeout=owner.hang_timeout_s)
                    self._write_json(200, {"ok": True})
                else:
                    self._write_json(404, {"error": "not_found"})

        srv = _ReusableThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self._server = srv
        self.port = int(srv.server_address[1])
        thread = threading.Thread(target=srv.serve_forever, kwargs={"poll_interval": 0.1}, daemon=True)
        thread.start()
        self._thread = thread
        if ctx is not None:
            ctx.add_cleanup(self.close)
        return self

    def close(self) -> None:
        self.hang_release.set()
        self.gate_release.set()
        if self._server is not None:
            try:
                self._server.shutdown()
            except Exception:  # noqa: BLE001
                pass
            try:
                self._server.server_close()
            except Exception:  # noqa: BLE001
                pass
            self._server = None
        if self._thread is not None:
            self._thread.join(timeout=2.0)
            self._thread = None

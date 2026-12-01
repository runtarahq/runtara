"""Tier 1 & Tier 2 opaque-box contract tests for R1 Infrastructure & DSL (`F01`–`F07`, 84 tests)."""

from __future__ import annotations

import re
import uuid
from typing import Any

from ui_contracts import TestContext, test
from ui_contracts.tests._helpers_m2 import (
    build_wait_for_signal_source,
    compile_and_execute_wait_workflow,
    create_workflow_with_cleanup,
    diagnostic_codes,
    edn,
    get_real_space_and_tag,
    mcp_initialize,
    parse_mcp_payload,
    unique_name,
    update_workflow_source,
    validate_source,
)


def _norm_openapi_path(path: str) -> str:
    return re.sub(r"\{[^}]+\}", "{param}", path)


def _collect_schema_refs(node: Any, out: set[str]) -> None:
    if isinstance(node, dict):
        ref = node.get("$ref")
        if isinstance(ref, str):
            out.add(ref)
        for val in node.values():
            _collect_schema_refs(val, out)
    elif isinstance(node, list):
        for item in node:
            _collect_schema_refs(item, out)


# ============================================================================
# F01 — Tenant Path Stripping (`/api/runtime`, `/api/onboarding`, `/api/live`, `/mcp`)
# ============================================================================


@test(
    id="F01-T1-01",
    tier=1,
    feature="F01",
    description="Primary tenant /api/runtime/{tenant}/workflows and /me strip tenant prefix",
)
def test_f01_t1_01_primary_runtime_stripping(ctx: TestContext) -> None:
    wf_resp = ctx.client.get(ctx.client.runtime_path("/workflows", tenant_prefix=True))
    wf_resp.assert_envelope_ok(200)
    wf_resp.assert_page_shape()

    me_resp = ctx.client.get(ctx.client.runtime_path("/me", tenant_prefix=True))
    me_resp.assert_status(200)
    assert isinstance(me_resp.json_body, dict), f"Expected JSON dict from /me: {me_resp.text!r}"
    assert me_resp.json_body.get("org_id") == ctx.tenant_id


@test(
    id="F01-T1-02",
    tier=1,
    feature="F01",
    description="Secondary served tenant /api/runtime/{other_tenant}/me and /workflows strip tenant prefix",
)
def test_f01_t1_02_secondary_runtime_stripping(ctx: TestContext) -> None:
    me_resp = ctx.other_tenant_client.get(
        ctx.other_tenant_client.runtime_path("/me", tenant_prefix=True)
    )
    me_resp.assert_status(200)
    assert isinstance(me_resp.json_body, dict)
    assert me_resp.json_body.get("org_id") == ctx.other_tenant_id

    wf_resp = ctx.other_tenant_client.get(
        ctx.other_tenant_client.runtime_path("/workflows", tenant_prefix=True)
    )
    wf_resp.assert_envelope_ok(200)
    wf_resp.assert_page_shape()


@test(
    id="F01-T1-03",
    tier=1,
    feature="F01",
    description="Onboarding tenant-prefixed /api/onboarding/{tenant}/setup strips tenant for both served tenants",
)
def test_f01_t1_03_onboarding_stripping(ctx: TestContext) -> None:
    for client in (ctx.client, ctx.other_tenant_client):
        resp = client.get(client.onboarding_path("/setup", tenant_prefix=True))
        data = resp.assert_envelope_ok(200)
        assert isinstance(data, dict)
        for key in ("page", "areas", "finished"):
            assert key in data, f"SetupState missing {key!r}: {data!r}"


@test(
    id="F01-T1-04",
    tier=1,
    feature="F01",
    description="Live SSE /api/live/{tenant}/stream and PUT /clients/{id}/topics strip tenant prefix",
)
def test_f01_t1_04_live_stripping(ctx: TestContext) -> None:
    cid = unique_name("f01-sse")
    with ctx.sse_factory(client_id=cid, tenant_prefix=True) as sse:
        ready = sse.read_until_ready(timeout=ctx.config.sse_timeout)
        assert isinstance(ready.json_data, dict)
        assert ready.json_data["data"]["clientId"] == cid

        put_resp = ctx.client.put(
            ctx.client.live_path(f"/clients/{cid}/topics", tenant_prefix=True),
            json_body={"topics": ["waiting-count"]},
        )
        put_data = put_resp.assert_envelope_ok(200)
        assert "waiting-count" in put_data.get("topics", [])
        put_resp.assert_live_cursor()


@test(
    id="F01-T1-05",
    tier=1,
    feature="F01",
    description="MCP tenant-prefixed /mcp/{tenant} handles JSON-RPC initialize",
)
def test_f01_t1_05_mcp_stripping(ctx: TestContext) -> None:
    resp = mcp_initialize(ctx.client, tenant_prefix=True)
    resp.assert_status(200)
    body = parse_mcp_payload(resp)
    server_info = body.get("result", {}).get("serverInfo", {})
    assert server_info.get("name") == "runtara-server", f"Unexpected MCP init payload: {body!r}"


@test(
    id="F01-T1-06",
    tier=1,
    feature="F01",
    description="Excluded unprefixed routes (/health, /api/runtime/me/tenants) work without tenant prefix",
)
def test_f01_t1_06_excluded_routes(ctx: TestContext) -> None:
    health = ctx.client.get(ctx.client.raw_path("/health"), include_auth=False)
    health.assert_status(200)
    assert isinstance(health.json_body, dict)
    assert health.json_body.get("status") == "healthy"

    tenants_resp = ctx.client.get(ctx.client.raw_path("/api/runtime/me/tenants"))
    tenants_resp.assert_status(200)
    assert isinstance(tenants_resp.json_body, dict)
    tenants = tenants_resp.json_body.get("tenants", [])
    assert any(t.get("id") == ctx.tenant_id for t in tenants), (
        f"Expected {ctx.tenant_id!r} in /me/tenants: {tenants!r}"
    )


@test(
    id="F01-T2-01",
    tier=2,
    feature="F01",
    description="Unserved tenant segment is not stripped on /api/runtime, /api/onboarding, /api/live (404)",
)
def test_f01_t2_01_unserved_tenant_404(ctx: TestContext) -> None:
    bad_tenant = "unserved_tenant_xyz"
    for path in (
        f"/api/runtime/{bad_tenant}/workflows",
        f"/api/onboarding/{bad_tenant}/setup",
        f"/api/live/{bad_tenant}/stream?clientId=c1",
    ):
        resp = ctx.client.get(path)
        resp.assert_status(404)


@test(
    id="F01-T2-02",
    tier=2,
    feature="F01",
    description="Invalid-syntax and path-traversal tenant segments are rejected (400 or 404)",
)
def test_f01_t2_02_invalid_syntax_and_traversal_tenant(ctx: TestContext) -> None:
    for path in (
        "/api/runtime/bad$tenant/workflows",
        "/api/runtime/..%2Fetc/workflows",
        "/api/onboarding/bad$tenant/setup",
        "/api/live/bad$tenant/stream?clientId=c1",
    ):
        resp = ctx.client.get(path)
        resp.assert_status((400, 404))


@test(
    id="F01-T2-03",
    tier=2,
    feature="F01",
    description="Primary bearer / local-auth caller targeting secondary tenant path is rejected across all stripped prefixes",
)
def test_f01_t2_03_primary_token_secondary_path_mismatch(ctx: TestContext) -> None:
    # 1. Under AUTH_PROVIDER=local, unauthenticated primary-bound requests to secondary tenant paths
    # hit LocalProvider::authenticate -> 403 Tenant mismatch across all 4 stripped prefixes.
    local_mismatch = ctx.client.with_token(None, tenant_id=ctx.other_tenant_id)
    local_calls = [
        local_mismatch.get(local_mismatch.runtime_path("/workflows", tenant_prefix=True), include_auth=False),
        local_mismatch.get(local_mismatch.onboarding_path("/setup", tenant_prefix=True), include_auth=False),
        local_mismatch.get(
            local_mismatch.live_path("/stream", tenant_prefix=True),
            query={"clientId": "c1"},
            include_auth=False,
        ),
        mcp_initialize(local_mismatch, include_auth=False, tenant_prefix=True),
    ]
    for resp in local_calls:
        resp.assert_status(403)
        assert isinstance(resp.json_body, dict)
        assert resp.json_body.get("error") == "Tenant mismatch", f"Unexpected body: {resp.json_body!r}"
        assert ctx.other_tenant_id in str(resp.json_body.get("message", ""))

    # 2. Primary rt_* API key targeting secondary tenant path is rejected:
    # - 401 Unauthorized under single-process fail-closed RLS (`scope_requested_tenant` scopes api_keys lookup)
    # - 403 Tenant mismatch under remote engine / OIDC
    mismatch = ctx.client.with_token(ctx.auth_token, tenant_id=ctx.other_tenant_id)
    calls = [
        mismatch.get(mismatch.runtime_path("/workflows", tenant_prefix=True)),
        mismatch.get(mismatch.onboarding_path("/setup", tenant_prefix=True)),
        mismatch.get(
            mismatch.live_path("/stream", tenant_prefix=True),
            query={"clientId": "c1"},
        ),
        mcp_initialize(mismatch, tenant_prefix=True),
    ]
    for resp in calls:
        resp.assert_status((401, 403))
        assert isinstance(resp.json_body, dict)
        if resp.status == 401:
            assert resp.json_body.get("error") == "Unauthorized", f"Unexpected body: {resp.json_body!r}"
        else:
            assert resp.json_body.get("error") == "Tenant mismatch", f"Unexpected body: {resp.json_body!r}"
            assert ctx.other_tenant_id in str(resp.json_body.get("message", ""))


@test(
    id="F01-T2-04",
    tier=2,
    feature="F01",
    description="Secondary bearer token targeting primary tenant path is rejected (401 RLS / 403 Tenant mismatch)",
)
def test_f01_t2_04_secondary_token_primary_path_mismatch(ctx: TestContext) -> None:
    rev_mismatch = ctx.other_tenant_client.with_token(
        ctx.config.other_tenant_token, tenant_id=ctx.tenant_id
    )
    for subpath in ("/me", "/workflows"):
        resp = rev_mismatch.get(rev_mismatch.runtime_path(subpath, tenant_prefix=True))
        resp.assert_status((401, 403))
        assert isinstance(resp.json_body, dict)
        if resp.status == 401:
            assert resp.json_body.get("error") == "Unauthorized", f"Unexpected body: {resp.json_body!r}"
        else:
            assert resp.json_body.get("error") == "Tenant mismatch"


@test(
    id="F01-T2-05",
    tier=2,
    feature="F01",
    description="Empty tenant segment returns 404 and query params survive tenant stripping",
)
def test_f01_t2_05_empty_segment_and_query_preservation(ctx: TestContext) -> None:
    empty_seg = ctx.client.get("/api/runtime//workflows")
    empty_seg.assert_status(404)

    q_resp = ctx.client.get(
        ctx.client.runtime_path("/workflows", tenant_prefix=True),
        query={"page": 0, "search": unique_name("nonexistent_f01_q")},
    )
    q_resp.assert_envelope_ok(200)
    page = q_resp.assert_page_shape()
    assert page["content"] == []


@test(
    id="F01-T2-06",
    tier=2,
    feature="F01",
    description="Cross-tenant workflow resource isolation via stripped paths returns 404",
)
def test_f01_t2_06_cross_tenant_workflow_isolation(ctx: TestContext) -> None:
    wf = create_workflow_with_cleanup(ctx, name=unique_name("f01-iso"))
    wf_id = wf["id"]

    other_resp = ctx.other_tenant_client.get(
        ctx.other_tenant_client.runtime_path(f"/workflows/{wf_id}", tenant_prefix=True)
    )
    other_resp.assert_status(404)


# ============================================================================
# F02 — CORS Headers (`last-event-id` Allow, `live-cursor` Expose)
# ============================================================================


@test(
    id="F02-T1-01",
    tier=1,
    feature="F02",
    description="OPTIONS preflight on /api/live/{tenant}/stream allows Last-Event-ID",
)
def test_f02_t1_01_live_stream_preflight(ctx: TestContext) -> None:
    resp = ctx.client.options_cors(
        ctx.client.live_path("/stream"),
        method="GET",
        request_headers=["authorization", "last-event-id"],
    )
    resp.assert_status((200, 204))
    resp.assert_cors_preflight(
        expected_origin=ctx.config.origin,
        require_allow_headers=("authorization", "last-event-id"),
    )


@test(
    id="F02-T1-02",
    tier=1,
    feature="F02",
    description="OPTIONS preflight on unprefixed /api/live/stream and PUT /clients/{id}/topics",
)
def test_f02_t1_02_live_topics_and_unprefixed_preflight(ctx: TestContext) -> None:
    r1 = ctx.client.options_cors(
        ctx.client.live_path("/stream", tenant_prefix=False),
        method="GET",
        request_headers="last-event-id",
    )
    r1.assert_status((200, 204))
    r1.assert_cors_preflight(
        expected_origin=ctx.config.origin,
        require_allow_headers=("last-event-id",),
        require_methods=("GET", "PUT", "OPTIONS"),
    )
    assert r1.header("access-control-allow-credentials") == "true"

    r2 = ctx.client.options_cors(
        ctx.client.live_path("/clients/c1/topics"),
        method="PUT",
        request_headers=["authorization", "content-type"],
    )
    r2.assert_status((200, 204))
    r2.assert_cors_preflight(
        expected_origin=ctx.config.origin,
        require_allow_headers=("authorization", "content-type", "last-event-id"),
    )


@test(
    id="F02-T1-03",
    tier=1,
    feature="F02",
    description="OPTIONS preflight on /api/runtime/{tenant}/workflows and /api/onboarding/{tenant}/setup",
)
def test_f02_t1_03_runtime_and_onboarding_preflight(ctx: TestContext) -> None:
    r_rt = ctx.client.options_cors(
        ctx.client.runtime_path("/workflows"),
        method="POST",
        request_headers=["authorization", "content-type", "idempotency-key"],
    )
    r_rt.assert_status((200, 204))
    r_rt.assert_cors_preflight(
        expected_origin=ctx.config.origin,
        require_allow_headers=("authorization", "content-type", "idempotency-key", "last-event-id"),
    )

    r_onb = ctx.client.options_cors(
        ctx.client.onboarding_path("/setup"),
        method="PATCH",
        request_headers=["authorization", "content-type"],
    )
    r_onb.assert_status((200, 204))
    r_onb.assert_cors_preflight(
        expected_origin=ctx.config.origin,
        require_allow_headers=("authorization", "content-type", "last-event-id"),
    )


@test(
    id="F02-T1-04",
    tier=1,
    feature="F02",
    description="Cross-origin GET /api/runtime/{tenant}/workflows exposes live-cursor",
)
def test_f02_t1_04_runtime_get_exposes_live_cursor(ctx: TestContext) -> None:
    resp = ctx.client.get(
        ctx.client.runtime_path("/workflows"),
        headers={"Origin": ctx.config.origin},
    )
    resp.assert_status(200)
    resp.assert_cors_exposed(expected_origin=ctx.config.origin, require_expose_headers=("live-cursor",))
    resp.assert_live_cursor()


@test(
    id="F02-T1-05",
    tier=1,
    feature="F02",
    description="Cross-origin onboarding GET and live PUT topics expose live-cursor",
)
def test_f02_t1_05_onboarding_and_live_expose_live_cursor(ctx: TestContext) -> None:
    onb = ctx.client.get(
        ctx.client.onboarding_path("/setup"),
        headers={"Origin": ctx.config.origin},
    )
    onb.assert_envelope_ok(200)
    onb.assert_cors_exposed(expected_origin=ctx.config.origin, require_expose_headers=("live-cursor",))
    onb.assert_live_cursor()

    cid = unique_name("f02-cors")
    with ctx.sse_factory(client_id=cid, tenant_prefix=True) as sse:
        sse.read_until_ready(timeout=ctx.config.sse_timeout)
        put_resp = ctx.client.put(
            ctx.client.live_path(f"/clients/{cid}/topics"),
            json_body={"topics": ["waiting-count"]},
            headers={"Origin": ctx.config.origin},
        )
        put_resp.assert_envelope_ok(200)
        put_resp.assert_cors_exposed(
            expected_origin=ctx.config.origin, require_expose_headers=("live-cursor",)
        )
        put_resp.assert_live_cursor()


@test(
    id="F02-T1-06",
    tier=1,
    feature="F02",
    description="Alternate allowed origin (http://127.0.0.1:8081) echoes exact origin and max-age",
)
def test_f02_t1_06_alternate_origin_echo_and_max_age(ctx: TestContext) -> None:
    alt_origin = "http://127.0.0.1:8081"
    resp = ctx.client.options_cors(
        ctx.client.runtime_path("/executions"),
        method="GET",
        request_headers=["last-event-id"],
        origin=alt_origin,
    )
    resp.assert_status((200, 204))
    assert resp.header("access-control-allow-origin") == alt_origin
    assert resp.header("access-control-allow-credentials") == "true"
    assert resp.header("access-control-max-age") == "86400"


@test(
    id="F02-T2-01",
    tier=2,
    feature="F02",
    description="Disallowed Origin is omitted from Access-Control-Allow-Origin on preflight and GET",
)
def test_f02_t2_01_disallowed_origin_rejected(ctx: TestContext) -> None:
    evil = "https://evil.example.com"
    pre = ctx.client.options_cors(ctx.client.runtime_path("/workflows"), origin=evil)
    assert pre.header("access-control-allow-origin") is None

    actual = ctx.client.get(ctx.client.runtime_path("/workflows"), headers={"Origin": evil})
    actual.assert_status(200)
    assert actual.header("access-control-allow-origin") is None


@test(
    id="F02-T2-02",
    tier=2,
    feature="F02",
    description="Credentialed Access-Control-Allow-Origin is never wildcard '*'",
)
def test_f02_t2_02_never_wildcard_with_credentials(ctx: TestContext) -> None:
    resp = ctx.client.get(
        ctx.client.runtime_path("/workflows"),
        headers={"Origin": ctx.config.origin},
    )
    resp.assert_status(200)
    allow_origin = resp.header("access-control-allow-origin")
    assert allow_origin == ctx.config.origin and allow_origin != "*"
    assert resp.header("access-control-allow-credentials") == "true"


@test(
    id="F02-T2-03",
    tier=2,
    feature="F02",
    description="Unknown requested header x-evil-header is NOT granted in Access-Control-Allow-Headers",
)
def test_f02_t2_03_unknown_request_header_excluded(ctx: TestContext) -> None:
    resp = ctx.client.options_cors(
        ctx.client.runtime_path("/workflows"),
        method="GET",
        request_headers=["last-event-id", "x-evil-header"],
    )
    resp.assert_status((200, 204))
    allow_hdrs = {
        h.strip().lower()
        for h in (resp.header("access-control-allow-headers") or "").split(",")
        if h.strip()
    }
    assert "last-event-id" in allow_hdrs
    assert "x-evil-header" not in allow_hdrs


@test(
    id="F02-T2-04",
    tier=2,
    feature="F02",
    description="Case-insensitive Access-Control-Request-Headers: Last-Event-ID, Authorization",
)
def test_f02_t2_04_case_insensitive_request_headers(ctx: TestContext) -> None:
    resp = ctx.client.options_cors(
        ctx.client.live_path("/stream"),
        method="GET",
        request_headers="Last-Event-ID, Authorization",
    )
    resp.assert_status((200, 204))
    resp.assert_cors_preflight(
        expected_origin=ctx.config.origin,
        require_allow_headers=("last-event-id", "authorization"),
    )


@test(
    id="F02-T2-05",
    tier=2,
    feature="F02",
    description="Cross-origin 404 error response still carries CORS origin and expose headers",
)
def test_f02_t2_05_cors_headers_on_404_error(ctx: TestContext) -> None:
    resp = ctx.client.get(
        ctx.client.runtime_path("/workflows/00000000-0000-0000-0000-000000000000"),
        headers={"Origin": ctx.config.origin},
    )
    resp.assert_status(404)
    resp.assert_cors_exposed(expected_origin=ctx.config.origin, require_expose_headers=("live-cursor",))


@test(
    id="F02-T2-06",
    tier=2,
    feature="F02",
    description="CORS preflight on /mcp/{tenant} and actual GET on /connections expose expected headers",
)
def test_f02_t2_06_mcp_preflight_and_connections_cors(ctx: TestContext) -> None:
    pre = ctx.client.options_cors(
        ctx.client.mcp_path(""),
        method="POST",
        request_headers=["authorization", "content-type", "mcp-session-id"],
    )
    pre.assert_status((200, 204))
    assert pre.header("access-control-allow-origin") == ctx.config.origin

    conns = ctx.client.get(
        ctx.client.runtime_path("/connections"),
        headers={"Origin": ctx.config.origin},
    )
    conns.assert_status(200)
    conns.assert_cors_exposed(expected_origin=ctx.config.origin, require_expose_headers=("live-cursor",))


# ============================================================================
# F03 — Uniform Error Shape (`error` + `code` + `message`) & 12-Digit `Live-Cursor`
# ============================================================================


@test(
    id="F03-T1-01",
    tier=1,
    feature="F03",
    description="12-digit Live-Cursor header emitted on all 2xx tenant-scoped runtime GET routes",
)
def test_f03_t1_01_live_cursor_on_runtime_gets(ctx: TestContext) -> None:
    for subpath in (
        "/workflows",
        "/executions",
        "/connections",
        "/object-model/schemas",
        "/triggers",
        "/runs/state",
        "/operations/queues",
    ):
        resp = ctx.client.get(ctx.client.runtime_path(subpath))
        resp.assert_status(200)
        resp.assert_live_cursor()


@test(
    id="F03-T1-02",
    tier=1,
    feature="F03",
    description="Live-Cursor is 12-digit monotonic across sequential GETs and live mutation",
)
def test_f03_t1_02_live_cursor_monotonicity(ctx: TestContext) -> None:
    r1 = ctx.client.get(ctx.client.runtime_path("/workflows"))
    r1.assert_status(200)
    c1 = r1.assert_live_cursor()

    create_workflow_with_cleanup(ctx, name=unique_name("f03-cursor"))

    r2 = ctx.client.get(ctx.client.runtime_path("/workflows"))
    r2.assert_status(200)
    c2 = r2.assert_live_cursor(previous_cursor=c1)
    assert c2 >= c1


@test(
    id="F03-T1-03",
    tier=1,
    feature="F03",
    description="Live-Cursor emitted on GET /api/onboarding/setup and PUT /api/live/clients/{id}/topics",
)
def test_f03_t1_03_live_cursor_on_onboarding_and_topics(ctx: TestContext) -> None:
    onb = ctx.client.get(ctx.client.onboarding_path("/setup"))
    onb.assert_envelope_ok(200)
    c1 = onb.assert_live_cursor()

    cid = unique_name("f03-topics")
    with ctx.sse_factory(client_id=cid, tenant_prefix=True) as sse:
        sse.read_until_ready(timeout=ctx.config.sse_timeout)
        put_resp = ctx.client.put(
            ctx.client.live_path(f"/clients/{cid}/topics"),
            json_body={"topics": ["waiting-count"]},
        )
        put_resp.assert_envelope_ok(200)
        put_resp.assert_live_cursor(previous_cursor=c1)


@test(
    id="F03-T1-04",
    tier=1,
    feature="F03",
    description="Uniform enveloped error shape (success=false, error==code, non-empty message) on runtime 400/404",
)
def test_f03_t1_04_uniform_runtime_error_shape(ctx: TestContext) -> None:
    r_bad_uuid = ctx.client.get(ctx.client.runtime_path("/workflows/instances/not-a-uuid"))
    r_bad_uuid.assert_error_shape((400, 404), enveloped=True, check_both_error_and_code=True)

    r_missing_inst = ctx.client.get(
        ctx.client.runtime_path("/workflows/instances/00000000-0000-0000-0000-000000000000")
    )
    r_missing_inst.assert_error_shape(404, enveloped=True, check_both_error_and_code=True)

    r_query = ctx.client.post(
        ctx.client.runtime_path("/runs/query"),
        json_body={"workflow": "nonexistent_f03", "query": {}},
    )
    r_query.assert_error_shape(404, enveloped=True, check_both_error_and_code=True)


@test(
    id="F03-T1-05",
    tier=1,
    feature="F03",
    description="Uniform error shape on connection 404 endpoints",
)
def test_f03_t1_05_uniform_connection_error_shape(ctx: TestContext) -> None:
    r_conn = ctx.client.get(
        ctx.client.runtime_path("/connections/00000000-0000-0000-0000-000000000000")
    )
    r_conn.assert_error_shape(404, enveloped=True, check_both_error_and_code=True)

    r_type = ctx.client.get(
        ctx.client.runtime_path("/connections/types/nonexistent_type_f03")
    )
    r_type.assert_error_shape(
        404, expected_code="CONNECTION_TYPE_NOT_FOUND", enveloped=True, check_both_error_and_code=True
    )


@test(
    id="F03-T1-06",
    tier=1,
    feature="F03",
    description="Uniform error shape on POST .../actions/{id}/submit and POST /signals/{id}",
)
def test_f03_t1_06_uniform_submit_error_shape(ctx: TestContext) -> None:
    wf_uuid = str(uuid.uuid4())
    inst_uuid = str(uuid.uuid4())
    act_uuid = str(uuid.uuid4())
    body = {"operationId": str(uuid.uuid4()), "requestId": act_uuid, "payload": {}}

    r_act = ctx.client.post(
        ctx.client.runtime_path(f"/workflows/{wf_uuid}/instances/{inst_uuid}/actions/{act_uuid}/submit"),
        json_body=body,
    )
    r_act.assert_error_shape(
        404, expected_code="INPUT_NOT_FOUND", enveloped=True, check_both_error_and_code=True
    )

    r_sig = ctx.client.post(ctx.client.runtime_path(f"/signals/{inst_uuid}"), json_body=body)
    r_sig.assert_error_shape(
        404, expected_code="INPUT_NOT_FOUND", enveloped=True, check_both_error_and_code=True
    )


@test(
    id="F03-T2-01",
    tier=2,
    feature="F03",
    description="Non-2xx GET responses do NOT emit Live-Cursor",
)
def test_f03_t2_01_non_2xx_get_omits_live_cursor(ctx: TestContext) -> None:
    for subpath in (
        "/workflows/00000000-0000-0000-0000-000000000000",
        "/connections/00000000-0000-0000-0000-000000000000",
    ):
        resp = ctx.client.get(ctx.client.runtime_path(subpath))
        resp.assert_status(404)
        assert resp.live_cursor is None, f"Expected no Live-Cursor on 404 {subpath}, got {resp.live_cursor!r}"


@test(
    id="F03-T2-02",
    tier=2,
    feature="F03",
    description="GET /api/live/stream omits Live-Cursor and missing clientId returns 400 invalid_request",
)
def test_f03_t2_02_live_stream_no_cursor_and_missing_client_id(ctx: TestContext) -> None:
    missing_cid = ctx.client.get(ctx.client.live_path("/stream"))
    missing_cid.assert_error_shape(
        400, expected_code="invalid_request", enveloped=True, check_both_error_and_code=True
    )

    cid = unique_name("f03-sse")
    with ctx.sse_factory(client_id=cid, tenant_prefix=True) as sse:
        sse.read_until_ready(timeout=ctx.config.sse_timeout)
        assert sse.header("live-cursor") is None


@test(
    id="F03-T2-03",
    tier=2,
    feature="F03",
    description="PUT /api/live/clients/{unknown}/topics returns 404 unknown_client with error==code",
)
def test_f03_t2_03_unknown_live_client_error_shape(ctx: TestContext) -> None:
    resp = ctx.client.put(
        ctx.client.live_path("/clients/unknown_client_f03/topics"),
        json_body={"topics": []},
    )
    resp.assert_error_shape(
        404, expected_code="unknown_client", enveloped=True, check_both_error_and_code=True
    )


@test(
    id="F03-T2-04",
    tier=2,
    feature="F03",
    description="POST /runs/query invalid query returns 400/404 with uniform error==code and message",
)
def test_f03_t2_04_runs_query_error_shape(ctx: TestContext) -> None:
    resp = ctx.client.post(
        ctx.client.runtime_path("/runs/query"),
        json_body={"workflow": "nonexistent_f03", "query": {"limit": 0}},
    )
    resp.assert_error_shape((400, 404), enveloped=True, check_both_error_and_code=True)


@test(
    id="F03-T2-05",
    tier=2,
    feature="F03",
    description="read_only API key mutation returns 403 API_KEY_SCOPE_DENIED",
)
def test_f03_t2_05_readonly_scope_denial(ctx: TestContext) -> None:
    assert ctx.readonly_client is not None, "readonly_client must be configured"
    resp = ctx.readonly_client.post(
        ctx.readonly_client.runtime_path("/workflows/create"),
        json_body={"name": unique_name("ro-test"), "description": "ro"},
    )
    resp.assert_error_shape(
        403, expected_code="API_KEY_SCOPE_DENIED", enveloped=False, check_both_error_and_code=False
    )


@test(
    id="F03-T2-06",
    tier=2,
    feature="F03",
    description="Unscoped /health omits Live-Cursor and workflow create succeeds without Live-Cursor",
)
def test_f03_t2_06_health_omits_cursor_and_create_ok(ctx: TestContext) -> None:
    health = ctx.client.get(ctx.client.raw_path("/health"), include_auth=False)
    health.assert_status(200)
    assert health.live_cursor is None

    wf = create_workflow_with_cleanup(ctx, name=unique_name("f03-post"))
    assert wf["id"]


# ============================================================================
# F04 — OpenAPI `ApiDoc` Cleanup (`/api/runtime/openapi/docs.json`)
# ============================================================================


@test(
    id="F04-T1-01",
    tier=1,
    feature="F04",
    description="OpenAPI docs.json fetches 200 on unprefixed and tenant-prefixed paths",
)
def test_f04_t1_01_openapi_fetch(ctx: TestContext) -> None:
    r1 = ctx.client.get(ctx.client.raw_path(ctx.config.openapi_path), include_auth=False)
    r1.assert_status(200)
    r2 = ctx.client.get(ctx.client.runtime_path("/openapi/docs.json", tenant_prefix=True))
    r2.assert_status(200)

    for resp in (r1, r2):
        doc = resp.json_body
        assert isinstance(doc, dict)
        assert str(doc.get("openapi", "")).startswith("3.")
        assert isinstance(doc.get("paths"), dict)
        assert isinstance(doc.get("components", {}).get("schemas"), dict)


@test(
    id="F04-T1-02",
    tier=1,
    feature="F04",
    description="GET /workflows/instances/{instance_id} and POST .../replay use ApiResponse wrappers",
)
def test_f04_t1_02_instance_and_replay_wrappers(ctx: TestContext) -> None:
    doc = ctx.client.get(ctx.client.raw_path(ctx.config.openapi_path), include_auth=False).json_body
    paths = doc["paths"]

    inst_ref = paths["/api/runtime/workflows/instances/{instance_id}"]["get"]["responses"]["200"][
        "content"
    ]["application/json"]["schema"]["$ref"]
    assert inst_ref == "#/components/schemas/ApiResponse_WorkflowInstanceDto", f"Got {inst_ref!r}"

    replay_ref = paths["/api/runtime/workflows/instances/{instance_id}/replay"]["post"]["responses"][
        "200"
    ]["content"]["application/json"]["schema"]["$ref"]
    assert replay_ref == "#/components/schemas/ApiResponse_ReplayInstanceResponse", (
        f"Got {replay_ref!r}"
    )


@test(
    id="F04-T1-03",
    tier=1,
    feature="F04",
    description="POST .../stop, .../pause, .../resume use ApiResponse_InstanceCommandOutcomeDto",
)
def test_f04_t1_03_lifecycle_command_wrappers(ctx: TestContext) -> None:
    doc = ctx.client.get(ctx.client.raw_path(ctx.config.openapi_path), include_auth=False).json_body
    paths = doc["paths"]
    for action in ("stop", "pause", "resume"):
        p = f"/api/runtime/workflows/instances/{{instance_id}}/{action}"
        ref = paths[p]["post"]["responses"]["200"]["content"]["application/json"]["schema"]["$ref"]
        assert ref == "#/components/schemas/ApiResponse_InstanceCommandOutcomeDto", (
            f"Unexpected ref on {p}: {ref!r}"
        )


@test(
    id="F04-T1-04",
    tier=1,
    feature="F04",
    description="GET /runs/state and POST /runs/query declare typed request/response & ErrorResponse",
)
def test_f04_t1_04_runs_state_and_query_schemas(ctx: TestContext) -> None:
    doc = ctx.client.get(ctx.client.raw_path(ctx.config.openapi_path), include_auth=False).json_body
    paths = doc["paths"]

    runs_state = paths["/api/runtime/runs/state"]["get"]["responses"]
    assert (
        runs_state["200"]["content"]["application/json"]["schema"]["$ref"]
        == "#/components/schemas/ApiResponse_Vec_WorkflowState"
    )
    assert (
        runs_state["500"]["content"]["application/json"]["schema"]["$ref"]
        == "#/components/schemas/ErrorResponse"
    )

    runs_query = paths["/api/runtime/runs/query"]["post"]
    req_ref = runs_query["requestBody"]["content"]["application/json"]["schema"]["$ref"]
    assert req_ref == "#/components/schemas/RunQueryRequest"
    assert (
        runs_query["responses"]["200"]["content"]["application/json"]["schema"]["$ref"]
        == "#/components/schemas/ApiResponse_RunQueryResultDto"
    )
    assert (
        runs_query["responses"]["400"]["content"]["application/json"]["schema"]["$ref"]
        == "#/components/schemas/ErrorResponse"
    )


@test(
    id="F04-T1-05",
    tier=1,
    feature="F04",
    description="DSL F05/F06 schemas (SchemaField.enumOptions, EnumOption, WaitForSignalActionConfig) present",
)
def test_f04_t1_05_dsl_schemas_present(ctx: TestContext) -> None:
    doc = ctx.client.get(ctx.client.raw_path(ctx.config.openapi_path), include_auth=False).json_body
    schemas = doc["components"]["schemas"]

    assert "enumOptions" in schemas["SchemaField"]["properties"]
    enum_opt_props = schemas["EnumOption"]["properties"]
    for prop in ("value", "label", "description"):
        assert prop in enum_opt_props, f"EnumOption missing {prop!r}"

    action_props = schemas["WaitForSignalActionConfig"]["properties"]
    for prop in ("warning", "assignee", "onTimeout"):
        assert prop in action_props, f"WaitForSignalActionConfig missing {prop!r}"


@test(
    id="F04-T1-06",
    tier=1,
    feature="F04",
    description="F07 hard-breakage DTO schemas updated in OpenAPI components.schemas",
)
def test_f04_t1_06_hard_breakage_dtos_present(ctx: TestContext) -> None:
    doc = ctx.client.get(ctx.client.raw_path(ctx.config.openapi_path), include_auth=False).json_body
    schemas = doc["components"]["schemas"]

    for prop in ("spaceId", "tags"):
        assert prop in schemas["CreateConnectionRequest"]["properties"]
    for prop in ("spaceId", "cut", "range"):
        assert prop in schemas["ExecutionSummaryRequest"]["properties"]
    assert "note" in schemas["SubmitWorkflowActionRequest"]["properties"]
    assert "decision" in schemas["WorkflowActionReceipt"]["properties"]
    for prop in ("success", "error", "code", "message"):
        assert prop in schemas["ErrorResponse"]["properties"]


@test(
    id="F04-T2-01",
    tier=2,
    feature="F04",
    description="Every $ref under OpenAPI paths resolves to an existing schema in components.schemas",
)
def test_f04_t2_01_no_dangling_schema_refs(ctx: TestContext) -> None:
    doc = ctx.client.get(ctx.client.raw_path(ctx.config.openapi_path), include_auth=False).json_body
    schemas = doc["components"]["schemas"]
    refs: set[str] = set()
    _collect_schema_refs(doc["paths"], refs)
    _collect_schema_refs(schemas, refs)

    prefix = "#/components/schemas/"
    dangling = [r for r in sorted(refs) if r.startswith(prefix) and r[len(prefix) :] not in schemas]
    assert not dangling, f"Dangling OpenAPI $ref pointers: {dangling!r}"


@test(
    id="F04-T2-02",
    tier=2,
    feature="F04",
    description="All fixed ApiResponse_* wrapper schemas declare success, message, data properties",
)
def test_f04_t2_02_api_response_wrapper_properties(ctx: TestContext) -> None:
    doc = ctx.client.get(ctx.client.raw_path(ctx.config.openapi_path), include_auth=False).json_body
    schemas = doc["components"]["schemas"]
    for name in (
        "ApiResponse_WorkflowInstanceDto",
        "ApiResponse_ReplayInstanceResponse",
        "ApiResponse_InstanceCommandOutcomeDto",
        "ApiResponse_Vec_WorkflowState",
        "ApiResponse_RunQueryResultDto",
    ):
        props = schemas[name]["properties"]
        for field_name in ("success", "message", "data"):
            assert field_name in props, f"{name} missing property {field_name!r}"


@test(
    id="F04-T2-03",
    tier=2,
    feature="F04",
    description="RunRange and ActionTimeoutBehavior enums match exact allowed wire values",
)
def test_f04_t2_03_enum_wire_values(ctx: TestContext) -> None:
    doc = ctx.client.get(ctx.client.raw_path(ctx.config.openapi_path), include_auth=False).json_body
    schemas = doc["components"]["schemas"]

    assert set(schemas["RunRange"]["enum"]) == {"today", "yesterday", "7d", "custom"}
    assert set(schemas["ActionTimeoutBehavior"]["enum"]) == {"fail", "remind"}


@test(
    id="F04-T2-04",
    tier=2,
    feature="F04",
    description="OpenAPI endpoint rejects POST and DELETE with 405 Method Not Allowed",
)
def test_f04_t2_04_openapi_rejects_mutating_methods(ctx: TestContext) -> None:
    path = ctx.client.raw_path(ctx.config.openapi_path)
    ctx.client.post(path, json_body={}, include_auth=False).assert_status(405)
    ctx.client.delete(path, include_auth=False).assert_status(405)


@test(
    id="F04-T2-05",
    tier=2,
    feature="F04",
    description="DecisionDto and InputSubmissionErrorResponse OpenAPI schemas match runtime submit contract",
)
def test_f04_t2_05_decision_and_submission_error_schemas(ctx: TestContext) -> None:
    doc = ctx.client.get(ctx.client.raw_path(ctx.config.openapi_path), include_auth=False).json_body
    schemas = doc["components"]["schemas"]

    err_props = schemas["InputSubmissionErrorResponse"]["properties"]
    for prop in ("success", "error", "code", "message", "data"):
        assert prop in err_props, f"InputSubmissionErrorResponse missing {prop!r}"

    dec_props = schemas["DecisionDto"]["properties"]
    for prop in ("id", "requestId", "runId", "status", "answered", "warning", "assignee", "deadline"):
        assert prop in dec_props, f"DecisionDto missing {prop!r}"


@test(
    id="F04-T2-06",
    tier=2,
    feature="F04",
    description="All §2/§3 core routes are registered in OpenAPI doc.paths",
)
def test_f04_t2_06_core_paths_registered(ctx: TestContext) -> None:
    doc = ctx.client.get(ctx.client.raw_path(ctx.config.openapi_path), include_auth=False).json_body
    normalized_paths = {_norm_openapi_path(p) for p in doc["paths"].keys()}

    expected = [
        "/api/runtime/workspace",
        "/api/runtime/spaces",
        "/api/runtime/spaces/{param}",
        "/api/runtime/spaces/{param}/overview",
        "/api/runtime/spaces/{param}/groups",
        "/api/runtime/people",
        "/api/runtime/people/invitations",
        "/api/runtime/operations/requests/{param}",
        "/api/runtime/triggers/{param}/sample",
        "/api/runtime/workflows/instances/{param}/retry",
        "/api/onboarding/setup",
        "/api/onboarding/organisation",
        "/api/onboarding/ai-tool",
        "/api/live/stream",
        "/api/live/clients/{param}/topics",
    ]
    missing = [p for p in expected if p not in normalized_paths]
    assert not missing, f"Missing core paths from OpenAPI docs: {missing!r}"


# ============================================================================
# F05 — DSL schema-field choices (`:enum` + `:label` / `:description`)
#
# DSL 4.0 sources have no `enumOptions`: a field's choices are its `:enum`, and
# the decision UI labels them from the values. These tests check the Lisp
# counterpart of each original `enumOptions` contract.
# ============================================================================


def _get_workflow(ctx: TestContext, wf_id: str) -> dict[str, Any]:
    return ctx.client.get(ctx.client.runtime_path(f"/workflows/{wf_id}")).assert_envelope_ok(200)


def _get_source(ctx: TestContext, wf_id: str) -> dict[str, Any]:
    return ctx.client.get(ctx.client.runtime_path(f"/workflows/{wf_id}/source")).assert_envelope_ok(200)


@test(
    id="F05-T1-01",
    tier=1,
    feature="F05",
    description="Validate wait-for-signal source whose response field has :enum, :label and :description",
)
def test_f05_t1_01_validate_string_enum_options(ctx: TestContext) -> None:
    source = build_wait_for_signal_source(
        response_schema='{:decision {:type :string :required true :enum ["approve" "reject"] '
        ':label "Decision" :description "Pays invoice"}}'
    )
    resp = validate_source(ctx.client, source)
    resp.assert_status(200)
    assert resp.json_body["success"] is True
    assert resp.json_body["valid"] is True
    assert resp.json_body["errors"] == []


@test(
    id="F05-T1-02",
    tier=1,
    feature="F05",
    description="Round-trip of a response field's :enum via create + update + GET /workflows/{id} and /source",
)
def test_f05_t1_02_roundtrip_enum_options(ctx: TestContext) -> None:
    source = build_wait_for_signal_source(
        response_schema='{:decision {:type :string :required true :enum ["approve" "reject"] '
        ':label "Decision" :description "Release funds"}}'
    )
    wf = create_workflow_with_cleanup(ctx, name=unique_name("f05-rt"))
    update_workflow_source(ctx.client, wf["id"], source, expected_status=200)

    got = _get_workflow(ctx, wf["id"])
    assert got["lispSource"] == source
    saved = _get_source(ctx, wf["id"])
    assert saved["source"] == source
    assert ':enum ["approve" "reject"]' in saved["source"]
    assert isinstance(saved.get("checksum"), str) and saved["checksum"]


@test(
    id="F05-T1-03",
    tier=1,
    feature="F05",
    description="Validate boolean response field with :label and :description (no enum needed)",
)
def test_f05_t1_03_boolean_enum_options(ctx: TestContext) -> None:
    source = build_wait_for_signal_source(
        response_schema='{:approved {:type :boolean :required true :label "Pay?" :description "Yes pays, no holds"}}'
    )
    resp = validate_source(ctx.client, source)
    resp.assert_status(200)
    assert resp.json_body["valid"] is True
    assert resp.json_body["errors"] == []


@test(
    id="F05-T1-04",
    tier=1,
    feature="F05",
    description="Top-level workflow :inputs field :enum and :label round-trip into GET /workflows/{id} inputSchema",
)
def test_f05_t1_04_input_schema_enum_options_roundtrip(ctx: TestContext) -> None:
    source = build_wait_for_signal_source(
        inputs='{:priority {:type :string :enum ["low" "high"] :label "Low or high"}}'
    )
    wf = create_workflow_with_cleanup(ctx, name=unique_name("f05-in"))
    update_workflow_source(ctx.client, wf["id"], source, expected_status=200)

    got = _get_workflow(ctx, wf["id"])
    assert got["inputSchema"]["priority"]["enum"] == ["low", "high"]
    assert got["inputSchema"]["priority"]["label"] == "Low or high"


@test(
    id="F05-T1-05",
    tier=1,
    feature="F05",
    description="Input field without :enum omits enum and enumOptions keys when serialized",
)
def test_f05_t1_05_backward_compat_omits_enum_options(ctx: TestContext) -> None:
    source = build_wait_for_signal_source(inputs="{:approved {:type :boolean :required true}}")
    wf = create_workflow_with_cleanup(ctx, name=unique_name("f05-omit"))
    update_workflow_source(ctx.client, wf["id"], source, expected_status=200)

    got = _get_workflow(ctx, wf["id"])
    field = got["inputSchema"]["approved"]
    assert "enum" not in field and "enumOptions" not in field, f"Unexpected choice keys: {field!r}"


@test(
    id="F05-T1-06",
    tier=1,
    feature="F05",
    description="Runtime GET .../actions exposes the authored :enum, :label and :description in inputSchema",
)
def test_f05_t1_06_runtime_actions_expose_enum_options(ctx: TestContext) -> None:
    source = build_wait_for_signal_source(
        response_schema='{:decision {:type :string :required true :enum ["approve" "reject"] '
        ':label "Approve invoice" :description "Release payment"}}'
    )
    _, _, action = compile_and_execute_wait_workflow(ctx, source)
    field = action["inputSchema"]["decision"]
    assert field["enum"] == ["approve", "reject"], f"Unexpected runtime field: {field!r}"
    assert field["label"] == "Approve invoice"
    assert field["description"] == "Release payment"


@test(
    id="F05-T2-01",
    tier=2,
    feature="F05",
    description="A JSON-era :enum-options key on a schema field is refused by name (L021)",
)
def test_f05_t2_01_missing_label_rejected(ctx: TestContext) -> None:
    source = build_wait_for_signal_source(
        response_schema='{:decision {:type :string :required true :enum ["approve"] '
        ':enum-options [{:value "approve"}]}}'
    )
    resp = validate_source(ctx.client, source)
    resp.assert_status(200)
    assert resp.json_body["valid"] is False
    assert "L021" in diagnostic_codes(resp.json_body), resp.json_body
    assert any("enum-options" in str(e) for e in resp.json_body.get("errors", []))


@test(
    id="F05-T2-02",
    tier=2,
    feature="F05",
    description="Non-vector :enum value rejected on validate and update",
)
def test_f05_t2_02_non_array_enum_options_rejected(ctx: TestContext) -> None:
    source = build_wait_for_signal_source(
        response_schema='{:decision {:type :string :required true :enum "bad"}}'
    )
    val_resp = validate_source(ctx.client, source)
    val_resp.assert_status(200)
    assert val_resp.json_body["valid"] is False
    assert "L023" in diagnostic_codes(val_resp.json_body), val_resp.json_body

    wf = create_workflow_with_cleanup(ctx, name=unique_name("f05-bad"))
    upd_resp = update_workflow_source(ctx.client, wf["id"], source, expected_status=400)
    assert isinstance(upd_resp.json_body, dict) and upd_resp.json_body.get("success") is False


@test(
    id="F05-T2-03",
    tier=2,
    feature="F05",
    description="Single-value :enum list is accepted cleanly by DSL",
)
def test_f05_t2_03_empty_enum_options_accepted(ctx: TestContext) -> None:
    source = build_wait_for_signal_source(
        response_schema='{:decision {:type :string :required true :enum ["approve"]}}'
    )
    resp = validate_source(ctx.client, source)
    resp.assert_status(200)
    assert resp.json_body["valid"] is True


@test(
    id="F05-T2-04",
    tier=2,
    feature="F05",
    description="Unicode and long :label/:description on an input field round-trip intact",
)
def test_f05_t2_04_unicode_and_long_enum_options(ctx: TestContext) -> None:
    long_desc = "x" * 500
    unicode_label = "Approve ✅ — 承認"
    source = build_wait_for_signal_source(
        inputs=f'{{:decision {{:type :string :enum ["approve"] :label {edn(unicode_label)} '
        f":description {edn(long_desc)}}}}}"
    )
    wf = create_workflow_with_cleanup(ctx, name=unique_name("f05-uni"))
    update_workflow_source(ctx.client, wf["id"], source, expected_status=200)

    got = _get_workflow(ctx, wf["id"])
    saved = got["inputSchema"]["decision"]
    assert saved["label"] == unicode_label
    assert saved["description"] == long_desc
    assert _get_source(ctx, wf["id"])["source"] == source


@test(
    id="F05-T2-05",
    tier=2,
    feature="F05",
    description="Nested object field :properties.<field> :enum and :label round-trip",
)
def test_f05_t2_05_nested_object_enum_options(ctx: TestContext) -> None:
    source = build_wait_for_signal_source(
        inputs='{:nested {:type :object :required true '
        ':properties {:choice {:type :string :enum ["a"] :label "Option A"}}}}'
    )
    val_resp = validate_source(ctx.client, source)
    val_resp.assert_status(200)
    assert val_resp.json_body["valid"] is True

    wf = create_workflow_with_cleanup(ctx, name=unique_name("f05-nest"))
    update_workflow_source(ctx.client, wf["id"], source, expected_status=200)
    got = _get_workflow(ctx, wf["id"])
    choice = got["inputSchema"]["nested"]["properties"]["choice"]
    assert choice["enum"] == ["a"]
    assert choice["label"] == "Option A"


@test(
    id="F05-T2-06",
    tier=2,
    feature="F05",
    description="read_only API key cannot save workflow source (403 API_KEY_SCOPE_DENIED)",
)
def test_f05_t2_06_readonly_cannot_update_enum_options(ctx: TestContext) -> None:
    assert ctx.readonly_client is not None
    wf = create_workflow_with_cleanup(ctx, name=unique_name("f05-ro"))
    source = build_wait_for_signal_source()
    resp = ctx.readonly_client.post(
        ctx.readonly_client.runtime_path(f"/workflows/{wf['id']}/update"),
        json_body={"lispSource": source},
    )
    resp.assert_error_shape(
        403, expected_code="API_KEY_SCOPE_DENIED", enveloped=False, check_both_error_and_code=False
    )


# ============================================================================
# F06 — DSL wait-for-signal `:action` (`:key`, `:correlation`, `:context`)
#
# DSL 4.0 `:action` maps carry only `:key`, `:correlation` and `:context`; the
# JSON-era `warning`, `assignee` and `onTimeout` have no source form and are
# refused by name. These tests check the Lisp action contract instead.
# ============================================================================


@test(
    id="F06-T1-01",
    tier=1,
    feature="F06",
    description="Action with :key, :correlation and :context validates and round-trips through /source",
)
def test_f06_t1_01_rule_warning_static_team_fail(ctx: TestContext) -> None:
    source = build_wait_for_signal_source(
        action='{:key "rev" :correlation {:orderId "ord-1"} :context {:amount 1500 :note "High"}}'
    )
    val_resp = validate_source(ctx.client, source)
    val_resp.assert_status(200)
    assert val_resp.json_body["valid"] is True

    wf = create_workflow_with_cleanup(ctx, name=unique_name("f06-t1"))
    update_workflow_source(ctx.client, wf["id"], source, expected_status=200)
    saved = _get_source(ctx, wf["id"])["source"]
    assert saved == source
    assert ':key "rev"' in saved and ":correlation {:orderId" in saved and ":context {:amount" in saved


@test(
    id="F06-T1-02",
    tier=1,
    feature="F06",
    description="Action :correlation/:context read from inputs evaluate on the open runtime action",
)
def test_f06_t1_02_template_warning_dynamic_person_remind(ctx: TestContext) -> None:
    source = build_wait_for_signal_source(
        inputs="{:limit {:type :number} :ownerId {:type :string}}",
        action='{:key "rev_dyn" :correlation {:ownerId (:ownerId data)} '
        ':context {:limit (:limit data) :label (str "Over " (:limit data))}}',
    )
    val_resp = validate_source(ctx.client, source)
    val_resp.assert_status(200)
    assert val_resp.json_body["valid"] is True

    _, _, action = compile_and_execute_wait_workflow(
        ctx, source, inputs_data={"limit": 250, "ownerId": "u_owner"}
    )
    assert action["actionKey"] == "rev_dyn"
    assert action["correlation"] == {"ownerId": "u_owner"}
    assert action["context"]["label"] == "Over 250"


@test(
    id="F06-T1-03",
    tier=1,
    feature="F06",
    description="Action with only :key (no :correlation / :context) validates cleanly",
)
def test_f06_t1_03_static_person_and_immediate_warning(ctx: TestContext) -> None:
    source = build_wait_for_signal_source(action='{:key "k_imm"}')
    resp = validate_source(ctx.client, source)
    resp.assert_status(200)
    assert resp.json_body["valid"] is True


@test(
    id="F06-T1-05",
    tier=1,
    feature="F06",
    description="Saved Lisp wait projects no warning, assignee or onTimeout into the workflow DTO",
)
def test_f06_t1_05_null_action_fields_omit_cleanly(ctx: TestContext) -> None:
    source = build_wait_for_signal_source(action='{:key "k_null"}')
    wf = create_workflow_with_cleanup(ctx, name=unique_name("f06-null"))
    update_workflow_source(ctx.client, wf["id"], source, expected_status=200)
    got = _get_workflow(ctx, wf["id"])
    graph_text = str(got.get("executionGraph"))
    for field_name in ("warning", "assignee", "onTimeout"):
        assert field_name not in graph_text, f"Expected {field_name!r} omitted, got {got['executionGraph']!r}"


@test(
    id="F06-T2-01",
    tier=2,
    feature="F06",
    description="JSON-era :on-timeout on an :action is refused (L021) on validate and update",
)
def test_f06_t2_01_invalid_on_timeout_rejected(ctx: TestContext) -> None:
    source = build_wait_for_signal_source(action='{:key "k_bad" :on-timeout :fail}')
    val_resp = validate_source(ctx.client, source)
    val_resp.assert_status(200)
    assert val_resp.json_body["valid"] is False
    assert "L021" in diagnostic_codes(val_resp.json_body), val_resp.json_body

    wf = create_workflow_with_cleanup(ctx, name=unique_name("f06-badt"))
    upd = update_workflow_source(ctx.client, wf["id"], source, expected_status=400)
    assert isinstance(upd.json_body, dict) and upd.json_body.get("success") is False


@test(
    id="F06-T2-02",
    tier=2,
    feature="F06",
    description="Unknown key on a wait-for-signal :action is refused by name (L021)",
)
def test_f06_t2_02_unknown_field_on_action_rejected(ctx: TestContext) -> None:
    source = build_wait_for_signal_source(action='{:key "k_unk" :unknown-field true}')
    resp = validate_source(ctx.client, source)
    resp.assert_status(200)
    assert resp.json_body["valid"] is False
    assert resp.json_body.get("errors"), f"Expected validation error, got {resp.json_body!r}"
    assert any("unknown-field" in str(e) for e in resp.json_body["errors"])


@test(
    id="F06-T2-03",
    tier=2,
    feature="F06",
    description="JSON-era :warning and :assignee on an :action are refused by name (L021)",
)
def test_f06_t2_03_unknown_nested_fields_rejected(ctx: TestContext) -> None:
    r1 = validate_source(
        ctx.client, build_wait_for_signal_source(action='{:key "k1" :warning "High"}')
    )
    r1.assert_status(200)
    assert r1.json_body["valid"] is False
    assert "L021" in diagnostic_codes(r1.json_body), r1.json_body

    r2 = validate_source(
        ctx.client,
        build_wait_for_signal_source(action='{:key "k2" :assignee {:kind "person" :personId "u1"}}'),
    )
    r2.assert_status(200)
    assert r2.json_body["valid"] is False
    assert "L021" in diagnostic_codes(r2.json_body), r2.json_body


@test(
    id="F06-T2-04",
    tier=2,
    feature="F06",
    description="An :action that is not a map is refused (L023)",
)
def test_f06_t2_04_invalid_assignee_kind_rejected(ctx: TestContext) -> None:
    source = build_wait_for_signal_source(action='"k_kind"')
    resp = validate_source(ctx.client, source)
    resp.assert_status(200)
    assert resp.json_body["valid"] is False
    assert "L023" in diagnostic_codes(resp.json_body), resp.json_body


@test(
    id="F06-T2-05",
    tier=2,
    feature="F06",
    description="Unbound symbols inside :action :correlation or :context are rejected",
)
def test_f06_t2_05_dangling_step_reference_rejected(ctx: TestContext) -> None:
    r1 = validate_source(
        ctx.client,
        build_wait_for_signal_source(action='{:key "k_w" :context {:text (:text nonexistent_step)}}'),
    )
    r1.assert_status(200)
    assert r1.json_body["valid"] is False
    assert any("nonexistent_step" in str(e) for e in r1.json_body.get("errors", []))

    r2 = validate_source(
        ctx.client,
        build_wait_for_signal_source(action='{:key "k_a" :correlation {:id (:id nonexistent_step)}}'),
    )
    r2.assert_status(200)
    assert r2.json_body["valid"] is False
    assert any("nonexistent_step" in str(e) for e in r2.json_body.get("errors", []))


@test(
    id="F06-T2-06",
    tier=2,
    feature="F06",
    description="An :action referencing the wait's own (not yet bound) result is rejected",
)
def test_f06_t2_06_forward_step_reference_rejected(ctx: TestContext) -> None:
    source = build_wait_for_signal_source(action='{:key "k_fwd" :context {:decision (:decision wait)}}')
    resp = validate_source(ctx.client, source)
    resp.assert_status(200)
    assert resp.json_body["valid"] is False
    assert resp.json_body.get("errors"), f"Expected forward-ref error: {resp.json_body!r}"


# ============================================================================
# F07 — Hard Breakage Deserialization & Submit Error Shape
# ============================================================================


@test(
    id="F07-T1-01",
    tier=1,
    feature="F07",
    description="CreateConnectionRequest accepts real spaceId and tags on POST /connections/offer",
)
def test_f07_t1_01_connection_offer_accepts_space_and_tags(ctx: TestContext) -> None:
    _, dim0_space_id, dim1_tag_id = get_real_space_and_tag(ctx.client)
    resp = ctx.seal_helper.offer_only(
        {
            "title": unique_name("f07-offer"),
            "integrationId": "http_bearer",
            "connectionParameters": {"base_url": "https://api.example.com", "token": "tok_123"},
            "spaceId": dim0_space_id,
            "tags": [dim1_tag_id],
        },
        enter_secrets=True,
    )
    resp.assert_status(200)
    assert isinstance(resp.json_body, dict)
    assert resp.json_body.get("success") is True
    assert resp.json_body.get("connectionId")
    assert "token" in resp.json_body.get("fields", {})
    assert isinstance(resp.json_body.get("offer"), dict)


@test(
    id="F07-T1-02",
    tier=1,
    feature="F07",
    description="CreateConnectionRequest accepts real spaceId and tags on POST /connections (mcp auth_mode=none)",
)
def test_f07_t1_02_connection_create_accepts_space_and_tags(ctx: TestContext) -> None:
    _, dim0_space_id, dim1_tag_id = get_real_space_and_tag(ctx.client)
    resp = ctx.seal_helper.create(
        {
            "title": unique_name("f07-mcp"),
            "integrationId": "mcp",
            "connectionParameters": {
                "url": "https://mcp.example.com/jsonrpc",
                "auth_mode": "none",
            },
            "spaceId": dim0_space_id,
            "tags": [dim1_tag_id],
        }
    )
    resp.assert_status(201)
    assert isinstance(resp.json_body, dict) and resp.json_body.get("success") is True
    conn_id = resp.json_body.get("connectionId")
    assert isinstance(conn_id, str) and conn_id

    def _del_conn() -> None:
        del_r = ctx.client.delete(ctx.client.runtime_path(f"/connections/{conn_id}"))
        if del_r.status not in (200, 204, 404):
            raise AssertionError(f"Cleanup delete connection {conn_id} failed: {del_r.status}")

    ctx.add_cleanup(_del_conn)


@test(
    id="F07-T1-03",
    tier=1,
    feature="F07",
    description="ExecutionSummaryRequest accepts real spaceId, cut, and all 4 range values",
)
def test_f07_t1_03_execution_summary_accepts_space_cut_range(ctx: TestContext) -> None:
    _, dim0_space_id, dim1_tag_id = get_real_space_and_tag(ctx.client)
    for range_val in ("today", "yesterday", "7d", "custom"):
        resp = ctx.client.post(
            ctx.client.runtime_path("/executions/summary"),
            json_body={"spaceId": dim0_space_id, "cut": dim1_tag_id, "range": range_val},
        )
        data = resp.assert_envelope_ok(200)
        assert isinstance(data.get("total"), int) and data["total"] >= 0
        assert isinstance(data.get("counts"), dict)
        if "byDisplayStatus" in data:
            assert isinstance(data["byDisplayStatus"], dict)


@test(
    id="F07-T1-04",
    tier=1,
    feature="F07",
    description="CreateWorkflowRequest accepts empty description and optional description/spaceId/tags",
)
def test_f07_t1_04_create_workflow_request_compat(ctx: TestContext) -> None:
    wf1 = create_workflow_with_cleanup(ctx, name=unique_name("f07-wf-desc"), description="")
    assert wf1["id"]

    _, dim0_space_id, dim1_tag_id = get_real_space_and_tag(ctx.client)
    wf2 = create_workflow_with_cleanup(
        ctx,
        name=unique_name("f07-wf-space"),
        description=None,
        extra_body={"spaceId": dim0_space_id, "tags": [dim1_tag_id]},
    )
    assert wf2["id"]
    if "spaceId" in wf2:
        assert wf2["spaceId"] == dim0_space_id
    if "tags" in wf2:
        assert wf2["tags"] == [dim1_tag_id]


@test(
    id="F07-T1-05",
    tier=1,
    feature="F07",
    description="POST .../actions/{actionId}/submit with note returns decision (status=answered, answered.note)",
)
def test_f07_t1_05_submit_with_note_returns_decision(ctx: TestContext) -> None:
    source = build_wait_for_signal_source()
    wf_id, instance_id, action = compile_and_execute_wait_workflow(ctx, source)
    action_id = action["requestId"]

    resp = ctx.client.post(
        ctx.client.runtime_path(
            f"/workflows/{wf_id}/instances/{instance_id}/actions/{action_id}/submit"
        ),
        json_body={
            "operationId": str(uuid.uuid4()),
            "requestId": action_id,
            "payload": {"decision": "approve"},
            "note": "Approved by E2E",
        },
    )
    data = resp.assert_envelope_ok(200)
    assert data.get("receiptId")
    assert data.get("requestId") == action_id
    decision = data.get("decision")
    assert isinstance(decision, dict), f"Expected decision object in submit receipt: {data!r}"
    assert decision.get("status") == "answered"
    assert decision.get("answered", {}).get("note") == "Approved by E2E"


@test(
    id="F07-T1-06",
    tier=1,
    feature="F07",
    description="POST .../actions/{actionId}/submit idempotent retry with same operationId + payload replays receipt",
)
def test_f07_t1_06_submit_idempotent_replay(ctx: TestContext) -> None:
    source = build_wait_for_signal_source()
    wf_id, instance_id, action = compile_and_execute_wait_workflow(ctx, source)
    action_id = action["requestId"]
    op_id = str(uuid.uuid4())
    body = {
        "operationId": op_id,
        "requestId": action_id,
        "payload": {"decision": "approve"},
        "note": "First submit",
    }

    r1 = ctx.client.post(
        ctx.client.runtime_path(
            f"/workflows/{wf_id}/instances/{instance_id}/actions/{action_id}/submit"
        ),
        json_body=body,
    ).assert_envelope_ok(200)
    r2 = ctx.client.post(
        ctx.client.runtime_path(
            f"/workflows/{wf_id}/instances/{instance_id}/actions/{action_id}/submit"
        ),
        json_body=body,
    ).assert_envelope_ok(200)
    assert r2["receiptId"] == r1["receiptId"]


@test(
    id="F07-T2-01",
    tier=2,
    feature="F07",
    description="CreateConnectionRequest rejects unknown fields (422) and readable secret (400/422)",
)
def test_f07_t2_01_connection_offer_rejects_unknown_and_plaintext(ctx: TestContext) -> None:
    unk = ctx.client.post(
        ctx.client.runtime_path("/connections/offer"),
        json_body={
            "title": unique_name("f07-unk"),
            "integrationId": "mcp",
            "connectionParameters": {"url": "https://mcp.example.com/jsonrpc", "auth_mode": "none"},
            "bogus": 1,
        },
    )
    unk.assert_status(422)

    plain = ctx.client.post(
        ctx.client.runtime_path("/connections/offer"),
        json_body={
            "title": unique_name("f07-plain"),
            "integrationId": "http_bearer",
            "connectionParameters": {"base_url": "https://api.example.com", "token": "plaintext"},
        },
    )
    plain.assert_error_shape((400, 422), enveloped=True, check_both_error_and_code=True)


@test(
    id="F07-T2-02",
    tier=2,
    feature="F07",
    description="ExecutionSummaryRequest rejects status, page, size, sortBy, invalid range, and unknown keys (422)",
)
def test_f07_t2_02_execution_summary_rejects_unknown_fields(ctx: TestContext) -> None:
    for bad_body in (
        {"status": "failed"},
        {"page": 0},
        {"size": 10},
        {"sortBy": "createdAt"},
        {"range": "last_year"},
        {"unexpected": True},
    ):
        resp = ctx.client.post(
            ctx.client.runtime_path("/executions/summary"),
            json_body=bad_body,
        )
        resp.assert_status(422)


@test(
    id="F07-T2-03",
    tier=2,
    feature="F07",
    description="POST .../actions/{actionId}/submit note BVA: 2000 chars allowed vs 2001 chars rejected",
)
def test_f07_t2_03_submit_note_length_boundary(ctx: TestContext) -> None:
    source = build_wait_for_signal_source()
    wf_id, instance_id, action = compile_and_execute_wait_workflow(ctx, source)
    action_id = action["requestId"]
    submit_path = ctx.client.runtime_path(
        f"/workflows/{wf_id}/instances/{instance_id}/actions/{action_id}/submit"
    )

    too_long = ctx.client.post(
        submit_path,
        json_body={
            "operationId": str(uuid.uuid4()),
            "requestId": action_id,
            "payload": {"decision": "approve"},
            "note": "a" * 2001,
        },
    )
    too_long.assert_error_shape(
        (400, 422),
        expected_code="INPUT_INVALID_REQUEST",
        enveloped=True,
        check_both_error_and_code=True,
    )

    ok_2000 = ctx.client.post(
        submit_path,
        json_body={
            "operationId": str(uuid.uuid4()),
            "requestId": action_id,
            "payload": {"decision": "approve"},
            "note": "a" * 2000,
        },
    )
    data = ok_2000.assert_envelope_ok(200)
    assert len(data["decision"]["answered"]["note"]) == 2000


@test(
    id="F07-T2-04",
    tier=2,
    feature="F07",
    description="Duplicate submit with new operationId returns 409 INPUT_ALREADY_ANSWERED (error==code)",
)
def test_f07_t2_04_submit_already_answered_409(ctx: TestContext) -> None:
    source = build_wait_for_signal_source()
    wf_id, instance_id, action = compile_and_execute_wait_workflow(ctx, source)
    action_id = action["requestId"]
    submit_path = ctx.client.runtime_path(
        f"/workflows/{wf_id}/instances/{instance_id}/actions/{action_id}/submit"
    )

    ctx.client.post(
        submit_path,
        json_body={
            "operationId": str(uuid.uuid4()),
            "requestId": action_id,
            "payload": {"decision": "approve"},
        },
    ).assert_envelope_ok(200)

    second = ctx.client.post(
        submit_path,
        json_body={
            "operationId": str(uuid.uuid4()),
            "requestId": action_id,
            "payload": {"decision": "reject"},
        },
    )
    second.assert_error_shape(
        409,
        expected_code="INPUT_ALREADY_ANSWERED",
        enveloped=True,
        check_both_error_and_code=True,
    )


@test(
    id="F07-T2-05",
    tier=2,
    feature="F07",
    description="Submit rejects invalid schema payload (INPUT_INVALID_PAYLOAD) and mismatched requestId (INPUT_INVALID_REQUEST)",
)
def test_f07_t2_05_submit_invalid_payload_and_request_id(ctx: TestContext) -> None:
    source = build_wait_for_signal_source()
    wf_id, instance_id, action = compile_and_execute_wait_workflow(ctx, source)
    action_id = action["requestId"]
    submit_path = ctx.client.runtime_path(
        f"/workflows/{wf_id}/instances/{instance_id}/actions/{action_id}/submit"
    )

    bad_payload = ctx.client.post(
        submit_path,
        json_body={
            "operationId": str(uuid.uuid4()),
            "requestId": action_id,
            "payload": {"decision": "bogus"},
        },
    )
    bad_payload.assert_error_shape(
        (400, 422),
        expected_code="INPUT_INVALID_PAYLOAD",
        enveloped=True,
        check_both_error_and_code=True,
    )

    bad_req = ctx.client.post(
        submit_path,
        json_body={
            "operationId": str(uuid.uuid4()),
            "requestId": str(uuid.uuid4()),
            "payload": {"decision": "approve"},
        },
    )
    bad_req.assert_error_shape(
        (400, 422),
        expected_code="INPUT_INVALID_REQUEST",
        enveloped=True,
        check_both_error_and_code=True,
    )


@test(
    id="F07-T2-06",
    tier=2,
    feature="F07",
    description="Submit on nonexistent UUIDs returns 404 INPUT_NOT_FOUND and malformed JSON returns 400 INPUT_INVALID_REQUEST",
)
def test_f07_t2_06_submit_not_found_and_malformed_json(ctx: TestContext) -> None:
    wf_uuid = str(uuid.uuid4())
    inst_uuid = str(uuid.uuid4())
    act_uuid = str(uuid.uuid4())
    submit_path = ctx.client.runtime_path(
        f"/workflows/{wf_uuid}/instances/{inst_uuid}/actions/{act_uuid}/submit"
    )

    not_found = ctx.client.post(
        submit_path,
        json_body={"operationId": str(uuid.uuid4()), "requestId": act_uuid, "payload": {}},
    )
    not_found.assert_error_shape(
        404, expected_code="INPUT_NOT_FOUND", enveloped=True, check_both_error_and_code=True
    )

    malformed = ctx.client.post(
        submit_path,
        raw_body="{bad",
        headers={"Content-Type": "application/json"},
    )
    malformed.assert_error_shape(
        400,
        expected_code="INPUT_INVALID_REQUEST",
        enveloped=True,
        check_both_error_and_code=True,
    )

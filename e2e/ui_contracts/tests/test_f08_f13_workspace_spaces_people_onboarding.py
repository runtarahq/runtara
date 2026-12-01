"""Tier 1 & Tier 2 opaque-box contract tests for Workspace, Spaces, People, Onboarding, AI Tool & Auto-Grouping (`F08`–`F13`, 60 tests)."""

from __future__ import annotations

import uuid
from typing import Any

from ui_contracts import TestContext, test
from ui_contracts.tests._helpers_m2 import (
    create_space,
    create_temp_schemas,
    ensure_two_dimensions,
    mcp_call,
    mcp_initialize,
    parse_mcp_payload,
    snapshot_and_restore_workspace,
    unique_name,
)


def _mcp_enabled(ctx: TestContext) -> bool:
    resp = ctx.client.get(ctx.client.runtime_path("/entitlements"))
    resp.assert_status(200)
    assert isinstance(resp.json_body, dict)
    return bool(resp.json_body.get("features", {}).get("mcp", False))


# ============================================================================
# F08 — Workspace (`GET/PATCH /api/runtime/workspace`)
# ============================================================================


@test(
    id="F08-T1-01",
    tier=1,
    feature="F08",
    description="GET /api/runtime/workspace returns Workspace envelope with Live-Cursor",
)
def test_f08_t1_01_get_workspace(ctx: TestContext) -> None:
    resp = ctx.client.get(ctx.client.runtime_path("/workspace"))
    data = resp.assert_envelope_ok(200)
    resp.assert_live_cursor()

    assert data["tenantId"] == ctx.tenant_id
    for key in ("name", "description", "topSpaceId", "timeZone", "host", "me"):
        assert key in data, f"Workspace missing key {key!r}: {data!r}"
    assert isinstance(data["topSpaceId"], str) and data["topSpaceId"]
    me = data["me"]
    assert isinstance(me, dict)
    for key in ("id", "name", "initials", "teamIds"):
        assert key in me, f"Workspace.me missing key {key!r}: {me!r}"
    assert isinstance(me["teamIds"], list)


@test(
    id="F08-T1-02",
    tier=1,
    feature="F08",
    description="PATCH /api/runtime/workspace trims name/description and syncs top space name",
)
def test_f08_t1_02_patch_workspace_trims_and_syncs_top_space(ctx: TestContext) -> None:
    snapshot_and_restore_workspace(ctx)
    new_name = unique_name("Acme Ops")

    patch_resp = ctx.client.patch(
        ctx.client.runtime_path("/workspace"),
        json_body={"name": f"  {new_name}  ", "description": "  Main ops  "},
    )
    ws = patch_resp.assert_envelope_ok(200)
    patch_resp.assert_live_cursor()
    assert ws["name"] == new_name
    assert ws["description"] == "Main ops"

    spaces = ctx.client.get(ctx.client.runtime_path("/spaces")).assert_envelope_ok(200)["spaces"]
    top = next(s for s in spaces if s["id"] == ws["topSpaceId"])
    assert top["name"] == new_name


@test(
    id="F08-T1-03",
    tier=1,
    feature="F08",
    description="PATCH /api/runtime/workspace updates valid IANA timeZone and persists it",
)
def test_f08_t1_03_patch_workspace_timezone(ctx: TestContext) -> None:
    snapshot_and_restore_workspace(ctx)

    patch_resp = ctx.client.patch(
        ctx.client.runtime_path("/workspace"),
        json_body={"timeZone": "Europe/Berlin"},
    )
    ws = patch_resp.assert_envelope_ok(200)
    patch_resp.assert_live_cursor()
    assert ws["timeZone"] == "Europe/Berlin"

    got = ctx.client.get(ctx.client.runtime_path("/workspace")).assert_envelope_ok(200)
    assert got["timeZone"] == "Europe/Berlin"


@test(
    id="F08-T1-04",
    tier=1,
    feature="F08",
    description="Partial PATCH /api/runtime/workspace preserves omitted fields",
)
def test_f08_t1_04_patch_workspace_partial_preserves_fields(ctx: TestContext) -> None:
    orig = snapshot_and_restore_workspace(ctx)

    r1 = ctx.client.patch(
        ctx.client.runtime_path("/workspace"),
        json_body={"description": ""},
    )
    d1 = r1.assert_envelope_ok(200)
    assert d1["description"] == ""
    assert d1["name"] == orig["name"]
    assert d1["timeZone"] == orig["timeZone"]

    r2 = ctx.client.patch(
        ctx.client.runtime_path("/workspace"),
        json_body={"description": "Reset"},
    )
    d2 = r2.assert_envelope_ok(200)
    assert d2["description"] == "Reset"
    assert d2["name"] == orig["name"]


@test(
    id="F08-T1-05",
    tier=1,
    feature="F08",
    description="Tenant-prefixed GET and PATCH /api/runtime/{tenant}/workspace expose CORS and Live-Cursor",
)
def test_f08_t1_05_workspace_cors_and_tenant_prefix(ctx: TestContext) -> None:
    snapshot_and_restore_workspace(ctx)

    get_resp = ctx.client.get(
        ctx.client.runtime_path("/workspace", tenant_prefix=True),
        headers={"Origin": ctx.config.origin},
    )
    get_resp.assert_envelope_ok(200)
    get_resp.assert_cors_exposed(expected_origin=ctx.config.origin)
    get_resp.assert_live_cursor()

    patch_resp = ctx.client.patch(
        ctx.client.runtime_path("/workspace", tenant_prefix=True),
        json_body={"description": "CorsUpdate"},
        headers={"Origin": ctx.config.origin},
    )
    patch_resp.assert_envelope_ok(200)
    patch_resp.assert_cors_exposed(expected_origin=ctx.config.origin)
    patch_resp.assert_live_cursor()


@test(
    id="F08-T2-01",
    tier=2,
    feature="F08",
    description="PATCH /api/runtime/workspace rejects empty or whitespace-only name (422 invalid_name)",
)
def test_f08_t2_01_workspace_empty_name_422(ctx: TestContext) -> None:
    for bad in ("", "   "):
        resp = ctx.client.patch(
            ctx.client.runtime_path("/workspace"),
            json_body={"name": bad},
        )
        resp.assert_error_shape(
            422, expected_code="invalid_name", enveloped=True, check_both_error_and_code=True
        )


@test(
    id="F08-T2-02",
    tier=2,
    feature="F08",
    description="PATCH /api/runtime/workspace name length BVA: 60 chars accepted vs 61 chars rejected",
)
def test_f08_t2_02_workspace_name_length_bva(ctx: TestContext) -> None:
    snapshot_and_restore_workspace(ctx)

    ok_60 = "a" * 60
    r_ok = ctx.client.patch(
        ctx.client.runtime_path("/workspace"),
        json_body={"name": f"  {ok_60}  "},
    )
    assert r_ok.assert_envelope_ok(200)["name"] == ok_60

    r_bad = ctx.client.patch(
        ctx.client.runtime_path("/workspace"),
        json_body={"name": "a" * 61},
    )
    r_bad.assert_error_shape(
        422, expected_code="invalid_name", enveloped=True, check_both_error_and_code=True
    )


@test(
    id="F08-T2-03",
    tier=2,
    feature="F08",
    description="PATCH /api/runtime/workspace rejects invalid IANA timeZone values (422 invalid_time_zone)",
)
def test_f08_t2_03_workspace_invalid_timezone_422(ctx: TestContext) -> None:
    for bad_tz in ("Mars/Olympus", "UTC+99", ""):
        resp = ctx.client.patch(
            ctx.client.runtime_path("/workspace"),
            json_body={"timeZone": bad_tz},
        )
        resp.assert_error_shape(
            422,
            expected_code="invalid_time_zone",
            enveloped=True,
            check_both_error_and_code=True,
        )


@test(
    id="F08-T2-04",
    tier=2,
    feature="F08",
    description="Workspace auth/scope enforcement: readonly 403 API_KEY_SCOPE_DENIED, invalid bearer 401, other_tenant unauth 403",
)
def test_f08_t2_04_workspace_auth_and_scope(ctx: TestContext) -> None:
    assert ctx.readonly_client is not None
    ctx.readonly_client.get(ctx.readonly_client.runtime_path("/workspace")).assert_envelope_ok(200)

    ro_patch = ctx.readonly_client.patch(
        ctx.readonly_client.runtime_path("/workspace"),
        json_body={"name": "Denied"},
    )
    ro_patch.assert_error_shape(
        403, expected_code="API_KEY_SCOPE_DENIED", enveloped=False, check_both_error_and_code=False
    )

    unauth_get = ctx.client.get(
        ctx.client.runtime_path("/workspace"),
        headers={"Authorization": "Bearer rt_invalid_e2e_token"},
    )
    unauth_get.assert_status(401)
    unauth_patch = ctx.client.patch(
        ctx.client.runtime_path("/workspace"),
        json_body={"name": "Denied"},
        headers={"Authorization": "Bearer rt_invalid_e2e_token"},
    )
    unauth_patch.assert_status(401)

    other_no_auth = ctx.other_tenant_client.get(
        ctx.other_tenant_client.runtime_path("/workspace", tenant_prefix=True),
        include_auth=False,
    )
    other_no_auth.assert_status(403)

    if ctx.member_client is not None:
        m_resp = ctx.member_client.patch(
            ctx.member_client.runtime_path("/workspace"),
            json_body={"name": "MemberDenied"},
        )
        m_resp.assert_error_shape(
            403, expected_code="PERMISSION_DENIED", enveloped=False, check_both_error_and_code=False
        )
    if ctx.viewer_client is not None:
        v_resp = ctx.viewer_client.patch(
            ctx.viewer_client.runtime_path("/workspace"),
            json_body={"name": "ViewerDenied"},
        )
        v_resp.assert_error_shape(
            403, expected_code="PERMISSION_DENIED", enveloped=False, check_both_error_and_code=False
        )


@test(
    id="F08-T2-05",
    tier=2,
    feature="F08",
    description="Workspace cross-tenant isolation between primary and secondary tenants",
)
def test_f08_t2_05_workspace_tenant_isolation(ctx: TestContext) -> None:
    snapshot_and_restore_workspace(ctx)

    other_before = ctx.other_tenant_client.get(
        ctx.other_tenant_client.runtime_path("/workspace")
    ).assert_envelope_ok(200)
    assert other_before["tenantId"] == ctx.other_tenant_id

    primary_new_name = unique_name("PrimaryOnly")
    ctx.client.patch(
        ctx.client.runtime_path("/workspace"),
        json_body={"name": primary_new_name},
    ).assert_envelope_ok(200)

    other_after = ctx.other_tenant_client.get(
        ctx.other_tenant_client.runtime_path("/workspace")
    ).assert_envelope_ok(200)
    assert other_after["name"] == other_before["name"]
    assert other_after["name"] != primary_new_name

    mismatch = ctx.client.with_token(ctx.auth_token, tenant_id=ctx.other_tenant_id)
    mismatch.get(mismatch.runtime_path("/workspace", tenant_prefix=True)).assert_status((401, 403))
    ctx.other_tenant_client.get(
        ctx.other_tenant_client.runtime_path("/workspace", tenant_prefix=True),
        include_auth=False,
    ).assert_status(403)


# ============================================================================
# F09 — Spaces, Dimensions, Cuts & `/spaces/{id}/rollup` Compat
# ============================================================================


@test(
    id="F09-T1-01",
    tier=1,
    feature="F09",
    description="GET /api/runtime/spaces returns tree-ordered spaces and dimensions with Live-Cursor",
)
def test_f09_t1_01_list_spaces(ctx: TestContext) -> None:
    resp = ctx.client.get(ctx.client.runtime_path("/spaces"))
    data = resp.assert_envelope_ok(200)
    resp.assert_live_cursor()

    spaces = data["spaces"]
    dimensions = data["dimensions"]
    assert isinstance(spaces, list) and len(spaces) >= 1
    assert isinstance(dimensions, list)

    top = spaces[0]
    assert top["parentId"] is None
    assert top["dimensionId"] is None
    assert top["path"] == []

    seen_ids: set[str] = set()
    for sp in spaces:
        if sp["parentId"] is not None:
            assert sp["parentId"] in seen_ids, f"Parent must precede child in tree order: {sp!r}"
        seen_ids.add(sp["id"])


@test(
    id="F09-T1-02",
    tier=1,
    feature="F09",
    description="POST /api/runtime/spaces creates child with emoji icon and grandchild inheriting dimensionId",
)
def test_f09_t1_02_create_child_and_grandchild_spaces(ctx: TestContext) -> None:
    ws = ctx.client.get(ctx.client.runtime_path("/workspace")).assert_envelope_ok(200)
    top_id = ws["topSpaceId"]

    child = create_space(ctx.client, unique_name("Child Ops"), parent_id=top_id, icon="🚀")
    assert child["parentId"] == top_id
    assert child["icon"] == "🚀"
    assert child["slug"] == child["slug"].lower()
    assert len(child["path"]) == 1 and child["path"][0]["id"] == top_id

    grand = create_space(ctx.client, unique_name("Grand Ops"), parent_id=child["id"])
    assert grand["parentId"] == child["id"]
    assert grand["dimensionId"] == child["dimensionId"]
    assert [p["id"] for p in grand["path"]] == [top_id, child["id"]]


@test(
    id="F09-T1-03",
    tier=1,
    feature="F09",
    description="PATCH /api/runtime/spaces/{spaceId} updates and clears icon ('' and null)",
)
def test_f09_t1_03_patch_space_icon(ctx: TestContext) -> None:
    sp = create_space(ctx.client, unique_name("sp-icon"))
    sp_id = sp["id"]

    r1 = ctx.client.patch(ctx.client.runtime_path(f"/spaces/{sp_id}"), json_body={"icon": "📦"})
    d1 = r1.assert_envelope_ok(200)
    r1.assert_live_cursor()
    assert d1["icon"] == "📦"

    r2 = ctx.client.patch(ctx.client.runtime_path(f"/spaces/{sp_id}"), json_body={"icon": ""})
    d2 = r2.assert_envelope_ok(200)
    assert d2["icon"] is None

    r3 = ctx.client.patch(ctx.client.runtime_path(f"/spaces/{sp_id}"), json_body={"icon": "🎯"})
    assert r3.assert_envelope_ok(200)["icon"] == "🎯"

    r4 = ctx.client.patch(ctx.client.runtime_path(f"/spaces/{sp_id}"), json_body={"icon": None})
    assert r4.assert_envelope_ok(200)["icon"] is None


@test(
    id="F09-T1-04",
    tier=1,
    feature="F09",
    description="GET /spaces/{id}/overview and /spaces/{id}/rollup compat return matching Rollup shapes",
)
def test_f09_t1_04_space_overview_and_rollup_compat(ctx: TestContext) -> None:
    ws = ctx.client.get(ctx.client.runtime_path("/workspace")).assert_envelope_ok(200)
    top_id = ws["topSpaceId"]
    child = create_space(ctx.client, unique_name("sp-ov"), parent_id=top_id)

    for sp_id in (top_id, child["id"]):
        ov_resp = ctx.client.get(ctx.client.runtime_path(f"/spaces/{sp_id}/overview"))
        ov = ov_resp.assert_envelope_ok(200)
        ov_resp.assert_live_cursor()
        for key in ("scope", "rollup", "children", "attention", "workflows", "connections", "tables"):
            assert key in ov, f"SpaceOverview missing {key!r}: {ov!r}"
        assert len(ov["rollup"]["series24h"]) == 24
        assert set(ov["rollup"]["status"].keys()) >= {"tone", "text"}

        ro_resp = ctx.client.get(ctx.client.runtime_path(f"/spaces/{sp_id}/rollup"))
        ro = ro_resp.assert_envelope_ok(200)
        ro_resp.assert_live_cursor()
        assert "self" in ro and "children" in ro
        assert ro["self"] == ov["rollup"]


@test(
    id="F09-T1-05",
    tier=1,
    feature="F09",
    description="GET /spaces/{id}/overview?cut=... and /spaces/{id}/groups?by=... support 2-dimension matrix",
)
def test_f09_t1_05_space_cut_and_groups(ctx: TestContext) -> None:
    spaces, dimensions = ensure_two_dimensions(ctx.client)
    assert len(dimensions) == 2
    dim0_id = dimensions[0]["id"]
    dim1_id = dimensions[1]["id"]
    dim0_sp = next(s for s in spaces if s.get("dimensionId") == dim0_id)
    dim1_sp = next(s for s in spaces if s.get("dimensionId") == dim1_id)

    cut_resp = ctx.client.get(
        ctx.client.runtime_path(f"/spaces/{dim0_sp['id']}/overview"),
        query={"cut": dim1_sp["id"]},
    )
    cut_ov = cut_resp.assert_envelope_ok(200)
    cut_resp.assert_live_cursor()
    assert cut_ov["scope"].get("cut") == dim1_sp["id"]
    assert cut_ov["children"] == []
    assert cut_ov["rollup"]["spaces"] == 0

    grp_resp = ctx.client.get(
        ctx.client.runtime_path(f"/spaces/{dim0_sp['id']}/groups"),
        query={"by": dim1_id},
    )
    grp = grp_resp.assert_envelope_ok(200)
    grp_resp.assert_live_cursor()
    assert grp["dimension"]["id"] == dim1_id
    rows = grp["rows"]
    assert isinstance(rows, list) and len(rows) >= 2
    assert rows[-1]["value"] is None, f"Expected None row last in groups: {rows!r}"


@test(
    id="F09-T2-01",
    tier=2,
    feature="F09",
    description="POST /api/runtime/spaces name BVA: empty/whitespace/61 rejected (422) vs 1/60 accepted (201)",
)
def test_f09_t2_01_space_name_bva(ctx: TestContext) -> None:
    ws = ctx.client.get(ctx.client.runtime_path("/workspace")).assert_envelope_ok(200)
    top_id = ws["topSpaceId"]
    spaces_data = ctx.client.get(ctx.client.runtime_path("/spaces")).assert_envelope_ok(200)
    dim0_id = spaces_data["dimensions"][0]["id"] if spaces_data["dimensions"] else None

    for bad in ("", "   ", "x" * 61):
        body: dict[str, Any] = {"name": bad, "parentId": top_id}
        if dim0_id:
            body["dimensionId"] = dim0_id
        resp = ctx.client.post(ctx.client.runtime_path("/spaces"), json_body=body)
        resp.assert_error_shape(
            422, expected_code="invalid_name", enveloped=True, check_both_error_and_code=True
        )

    # Use a fresh child space as parent so 1-char "a" never collides across runs.
    parent_sp = create_space(ctx.client, unique_name("sp-bva-parent"), parent_id=top_id)
    one_char = create_space(ctx.client, "a", parent_id=parent_sp["id"])
    assert one_char["name"] == "a"
    sixty_char_name = ("b" * 51) + "-" + uuid.uuid4().hex[:8]
    assert len(sixty_char_name) == 60
    sixty_sp = create_space(ctx.client, sixty_char_name, parent_id=parent_sp["id"])
    assert sixty_sp["name"] == sixty_char_name


@test(
    id="F09-T2-02",
    tier=2,
    feature="F09",
    description="POST and PATCH /api/runtime/spaces reject invalid icons (422 invalid_icon) and accept flag grapheme",
)
def test_f09_t2_02_space_icon_validation(ctx: TestContext) -> None:
    sp = create_space(ctx.client, unique_name("sp-ic-val"))
    sp_id = sp["id"]

    for bad_icon in ("AB", "🚀🔥", "★"):
        p_resp = ctx.client.patch(
            ctx.client.runtime_path(f"/spaces/{sp_id}"),
            json_body={"icon": bad_icon},
        )
        p_resp.assert_error_shape(
            422, expected_code="invalid_icon", enveloped=True, check_both_error_and_code=True
        )

    ws = ctx.client.get(ctx.client.runtime_path("/workspace")).assert_envelope_ok(200)
    top_id = ws["topSpaceId"]
    spaces_data = ctx.client.get(ctx.client.runtime_path("/spaces")).assert_envelope_ok(200)
    dim0_id = spaces_data["dimensions"][0]["id"] if spaces_data["dimensions"] else None
    post_bad_body: dict[str, Any] = {
        "name": unique_name("sp-bad-ic"),
        "parentId": top_id,
        "icon": "AB",
    }
    if dim0_id:
        post_bad_body["dimensionId"] = dim0_id
    ctx.client.post(ctx.client.runtime_path("/spaces"), json_body=post_bad_body).assert_error_shape(
        422, expected_code="invalid_icon", enveloped=True, check_both_error_and_code=True
    )

    flag_resp = ctx.client.patch(
        ctx.client.runtime_path(f"/spaces/{sp_id}"),
        json_body={"icon": "🇵🇱"},
    )
    assert flag_resp.assert_envelope_ok(200)["icon"] == "🇵🇱"


@test(
    id="F09-T2-03",
    tier=2,
    feature="F09",
    description="POST /api/runtime/spaces conflicts: duplicate_name, not_found, name_is_other_space, region_not_top_level, and allowed dim0=dim1",
)
def test_f09_t2_03_space_creation_conflicts(ctx: TestContext) -> None:
    ws = ctx.client.get(ctx.client.runtime_path("/workspace")).assert_envelope_ok(200)
    top_id = ws["topSpaceId"]
    _, dimensions = ensure_two_dimensions(ctx.client)
    dim0_id = dimensions[0]["id"]
    dim1_id = dimensions[1]["id"]

    dup_name = unique_name("DupSpace")
    dim0_sp = create_space(ctx.client, dup_name, parent_id=top_id, dimension_id=dim0_id)

    # Case-insensitive duplicate sibling
    ctx.client.post(
        ctx.client.runtime_path("/spaces"),
        json_body={"name": dup_name.lower(), "parentId": top_id, "dimensionId": dim0_id},
    ).assert_error_shape(
        409, expected_code="duplicate_name", enveloped=True, check_both_error_and_code=True
    )

    # Unknown parentId / dimensionId -> 404 not_found
    ctx.client.post(
        ctx.client.runtime_path("/spaces"),
        json_body={"name": unique_name("nop"), "parentId": "sp_nonexistent_f09"},
    ).assert_error_shape(
        404, expected_code="not_found", enveloped=True, check_both_error_and_code=True
    )
    ctx.client.post(
        ctx.client.runtime_path("/spaces"),
        json_body={
            "name": unique_name("nod"),
            "parentId": top_id,
            "dimensionId": "dim_nonexistent_f09",
        },
    ).assert_error_shape(
        404, expected_code="not_found", enveloped=True, check_both_error_and_code=True
    )

    # Dim-1 space matching existing dim-0 space name -> 409 name_is_other_space
    ctx.client.post(
        ctx.client.runtime_path("/spaces"),
        json_body={"name": dup_name, "parentId": top_id, "dimensionId": dim1_id},
    ).assert_error_shape(
        409, expected_code="name_is_other_space", enveloped=True, check_both_error_and_code=True
    )

    # Non-top parent with mismatched dimensionId -> 409 region_not_top_level
    ctx.client.post(
        ctx.client.runtime_path("/spaces"),
        json_body={"name": unique_name("reg"), "parentId": dim0_sp["id"], "dimensionId": dim1_id},
    ).assert_error_shape(
        409, expected_code="region_not_top_level", enveloped=True, check_both_error_and_code=True
    )

    # Dim-0 space matching existing dim-1 space name -> allowed (201)
    reg_name = unique_name("SharedReg")
    create_space(ctx.client, reg_name, parent_id=top_id, dimension_id=dim1_id)
    dim0_shared = create_space(ctx.client, reg_name, parent_id=top_id, dimension_id=dim0_id)
    assert dim0_shared["name"] == reg_name


@test(
    id="F09-T2-04",
    tier=2,
    feature="F09",
    description="Space groups/overview/rollup reject missing by (400), unknown ids (404), and same_dimension (422)",
)
def test_f09_t2_04_groups_overview_rollup_errors(ctx: TestContext) -> None:
    spaces, dimensions = ensure_two_dimensions(ctx.client)
    dim0_id = dimensions[0]["id"]
    dim0_sp = next(s for s in spaces if s.get("dimensionId") == dim0_id)

    ctx.client.get(ctx.client.runtime_path(f"/spaces/{dim0_sp['id']}/groups")).assert_error_shape(
        400, expected_code="invalid_request", enveloped=True, check_both_error_and_code=True
    )
    ctx.client.get(
        ctx.client.runtime_path("/spaces/sp_missing_f09/groups"),
        query={"by": dim0_id},
    ).assert_error_shape(
        404, expected_code="not_found", enveloped=True, check_both_error_and_code=True
    )
    ctx.client.get(
        ctx.client.runtime_path(f"/spaces/{dim0_sp['id']}/groups"),
        query={"by": "dim_missing_f09"},
    ).assert_error_shape(
        404, expected_code="not_found", enveloped=True, check_both_error_and_code=True
    )
    ctx.client.get(
        ctx.client.runtime_path(f"/spaces/{dim0_sp['id']}/groups"),
        query={"by": dim0_id},
    ).assert_error_shape(
        422, expected_code="same_dimension", enveloped=True, check_both_error_and_code=True
    )

    ctx.client.get(ctx.client.runtime_path("/spaces/sp_missing_f09/overview")).assert_error_shape(
        404, expected_code="not_found", enveloped=True, check_both_error_and_code=True
    )
    ctx.client.get(
        ctx.client.runtime_path(f"/spaces/{dim0_sp['id']}/overview"),
        query={"cut": "sp_missing_cut"},
    ).assert_error_shape(
        404, expected_code="not_found", enveloped=True, check_both_error_and_code=True
    )
    ctx.client.get(ctx.client.runtime_path("/spaces/sp_missing_f09/rollup")).assert_error_shape(
        404, expected_code="not_found", enveloped=True, check_both_error_and_code=True
    )


@test(
    id="F09-T2-05",
    tier=2,
    feature="F09",
    description="Spaces scope denial for readonly key (403) and cross-tenant isolation (404)",
)
def test_f09_t2_05_spaces_scope_and_tenant_isolation(ctx: TestContext) -> None:
    assert ctx.readonly_client is not None
    ws = ctx.client.get(ctx.client.runtime_path("/workspace")).assert_envelope_ok(200)
    top_id = ws["topSpaceId"]

    ctx.readonly_client.get(ctx.readonly_client.runtime_path("/spaces")).assert_envelope_ok(200)
    ctx.readonly_client.post(
        ctx.readonly_client.runtime_path("/spaces"),
        json_body={"name": unique_name("ro-sp"), "parentId": top_id},
    ).assert_error_shape(
        403, expected_code="API_KEY_SCOPE_DENIED", enveloped=False, check_both_error_and_code=False
    )
    ctx.readonly_client.patch(
        ctx.readonly_client.runtime_path(f"/spaces/{top_id}"),
        json_body={"icon": "🚀"},
    ).assert_error_shape(
        403, expected_code="API_KEY_SCOPE_DENIED", enveloped=False, check_both_error_and_code=False
    )

    # Secondary tenant cannot access primary tenant's space
    for method_call in (
        ctx.other_tenant_client.get(
            ctx.other_tenant_client.runtime_path(f"/spaces/{top_id}/overview")
        ),
        ctx.other_tenant_client.get(
            ctx.other_tenant_client.runtime_path(f"/spaces/{top_id}/rollup")
        ),
        ctx.other_tenant_client.patch(
            ctx.other_tenant_client.runtime_path(f"/spaces/{top_id}"),
            json_body={"icon": "🚀"},
        ),
        ctx.other_tenant_client.post(
            ctx.other_tenant_client.runtime_path("/spaces"),
            json_body={"name": unique_name("iso-sp"), "parentId": top_id},
        ),
    ):
        method_call.assert_error_shape(
            404, expected_code="not_found", enveloped=True, check_both_error_and_code=True
        )


# ============================================================================
# F10 — People & Invitations (`GET /people`, `POST/DELETE /people/invitations`)
# ============================================================================


def _add_invite_cleanup(ctx: TestContext, invite_id: str) -> None:
    def _cleanup() -> None:
        resp = ctx.client.delete(ctx.client.runtime_path(f"/people/invitations/{invite_id}"))
        if resp.status not in (200, 204, 404):
            raise AssertionError(
                f"Cleanup delete invitation {invite_id} failed: {resp.status} {resp.text[:200]}"
            )

    ctx.add_cleanup(_cleanup)


@test(
    id="F10-T1-01",
    tier=1,
    feature="F10",
    description="GET /api/runtime/people returns plain JSON members and invitations",
)
def test_f10_t1_01_get_people_plain_json(ctx: TestContext) -> None:
    resp = ctx.client.get(ctx.client.runtime_path("/people"))
    resp.assert_status(200)
    body = resp.json_body
    assert isinstance(body, dict)
    assert "success" not in body, f"GET /people must be plain JSON, not enveloped: {body!r}"
    assert isinstance(body.get("members"), list) and len(body["members"]) >= 1
    assert isinstance(body.get("invitations"), list)

    you_members = [m for m in body["members"] if m.get("you") is True]
    assert len(you_members) == 1, f"Expected exactly one member with you=True: {body['members']!r}"
    for key in ("id", "email", "role", "joinedAt", "you"):
        assert key in you_members[0]


@test(
    id="F10-T1-02",
    tier=1,
    feature="F10",
    description="POST /api/runtime/people/invitations creates invitations for all 4 roles and valid spaceId",
)
def test_f10_t1_02_create_invitations_all_roles(ctx: TestContext) -> None:
    ws = ctx.client.get(ctx.client.runtime_path("/workspace")).assert_envelope_ok(200)
    top_id = ws["topSpaceId"]

    for idx, role in enumerate(("owner", "admin", "member", "viewer")):
        email = f"{unique_name('inv-' + role)}@example.com"
        payload: dict[str, Any] = {"emails": [email], "role": role}
        if idx == 0:
            payload["spaceId"] = top_id
        resp = ctx.client.post(ctx.client.runtime_path("/people/invitations"), json_body=payload)
        resp.assert_status((200, 201))
        body = resp.json_body
        assert isinstance(body, dict) and "success" not in body
        assert body.get("skipped") == []
        invs = body.get("invitations", [])
        assert len(invs) == 1
        inv = invs[0]
        _add_invite_cleanup(ctx, inv["id"])
        assert inv["email"] == email.lower()
        assert inv["role"] == role
        if idx == 0:
            assert inv.get("spaceId") == top_id
        for key in ("id", "email", "role", "invitedAt", "expiresAt"):
            assert key in inv


@test(
    id="F10-T1-03",
    tier=1,
    feature="F10",
    description="Invitation lifecycle: POST -> visible in GET /people -> DELETE 204 -> absent in GET /people",
)
def test_f10_t1_03_invitation_create_list_revoke(ctx: TestContext) -> None:
    email = f"{unique_name('inv-life')}@example.com"
    created = ctx.client.post(
        ctx.client.runtime_path("/people/invitations"),
        json_body={"emails": [email], "role": "member"},
    )
    created.assert_status((200, 201))
    inv_id = created.json_body["invitations"][0]["id"]
    _add_invite_cleanup(ctx, inv_id)

    listed = ctx.client.get(ctx.client.runtime_path("/people")).assert_status(200).json_body
    assert any(i["id"] == inv_id for i in listed["invitations"])

    revoked = ctx.client.delete(ctx.client.runtime_path(f"/people/invitations/{inv_id}"))
    revoked.assert_status(204)

    listed_after = ctx.client.get(ctx.client.runtime_path("/people")).assert_status(200).json_body
    assert all(i["id"] != inv_id for i in listed_after["invitations"])


@test(
    id="F10-T1-04",
    tier=1,
    feature="F10",
    description="POST /api/runtime/people/invitations trims and lowercases email addresses",
)
def test_f10_t1_04_invitation_email_normalization(ctx: TestContext) -> None:
    tag = uuid.uuid4().hex[:8]
    raw_email = f"  Upper.Case+{tag}@Example.COM  "
    resp = ctx.client.post(
        ctx.client.runtime_path("/people/invitations"),
        json_body={"emails": [raw_email], "role": "viewer"},
    )
    resp.assert_status((200, 201))
    inv = resp.json_body["invitations"][0]
    _add_invite_cleanup(ctx, inv["id"])
    assert inv["email"] == f"upper.case+{tag}@example.com"


@test(
    id="F10-T1-05",
    tier=1,
    feature="F10",
    description="Tenant-prefixed /api/runtime/{tenant}/people* routes work with CORS headers",
)
def test_f10_t1_05_people_tenant_prefix_and_cors(ctx: TestContext) -> None:
    get_resp = ctx.client.get(
        ctx.client.runtime_path("/people", tenant_prefix=True),
        headers={"Origin": ctx.config.origin},
    )
    get_resp.assert_status(200)
    get_resp.assert_cors_exposed(expected_origin=ctx.config.origin)

    email = f"{unique_name('inv-cors')}@example.com"
    post_resp = ctx.client.post(
        ctx.client.runtime_path("/people/invitations", tenant_prefix=True),
        json_body={"emails": [email], "role": "member"},
        headers={"Origin": ctx.config.origin},
    )
    post_resp.assert_status((200, 201))
    inv_id = post_resp.json_body["invitations"][0]["id"]
    _add_invite_cleanup(ctx, inv_id)

    del_resp = ctx.client.delete(
        ctx.client.runtime_path(f"/people/invitations/{inv_id}", tenant_prefix=True),
        headers={"Origin": ctx.config.origin},
    )
    del_resp.assert_status(204)


@test(
    id="F10-T2-01",
    tier=2,
    feature="F10",
    description="POST /api/runtime/people/invitations mixed batch reports invalid, invited, and member skips",
)
def test_f10_t2_01_invitation_mixed_batch_skips(ctx: TestContext) -> None:
    people = ctx.client.get(ctx.client.runtime_path("/people")).assert_status(200).json_body
    member_email = people["members"][0]["email"]

    tag = uuid.uuid4().hex[:8]
    e1 = f"batch_{tag}@example.com"
    e1_upper = f"BATCH_{tag}@EXAMPLE.COM"
    emails = [e1, "bad-email", e1_upper]
    if isinstance(member_email, str) and "@" in member_email:
        emails.append(member_email)

    r1 = ctx.client.post(
        ctx.client.runtime_path("/people/invitations"),
        json_body={"emails": emails, "role": "member"},
    )
    r1.assert_status((200, 201))
    body1 = r1.json_body
    assert len(body1["invitations"]) == 1
    _add_invite_cleanup(ctx, body1["invitations"][0]["id"])

    skipped_map = {s["email"].lower(): s["reason"] for s in body1["skipped"]}
    assert skipped_map.get("bad-email") == "invalid"
    assert skipped_map.get(e1.lower()) == "invited"
    if isinstance(member_email, str) and "@" in member_email:
        assert skipped_map.get(member_email.lower()) == "member"

    # Re-inviting e1 skips as already invited
    r2 = ctx.client.post(
        ctx.client.runtime_path("/people/invitations"),
        json_body={"emails": [e1], "role": "member"},
    )
    r2.assert_status((200, 201))
    assert r2.json_body["invitations"] == []
    assert r2.json_body["skipped"] == [{"email": e1, "reason": "invited"}]


@test(
    id="F10-T2-02",
    tier=2,
    feature="F10",
    description="POST /api/runtime/people/invitations rejects invalid_role (422) and unknown spaceId (404)",
)
def test_f10_t2_02_invitation_invalid_role_and_unknown_space(ctx: TestContext) -> None:
    for bad_role in ("superadmin", ""):
        resp = ctx.client.post(
            ctx.client.runtime_path("/people/invitations"),
            json_body={"emails": [f"{unique_name('r')}@example.com"], "role": bad_role},
        )
        resp.assert_error_shape(
            422, expected_code="invalid_role", enveloped=False, check_both_error_and_code=True
        )

    bad_space = ctx.client.post(
        ctx.client.runtime_path("/people/invitations"),
        json_body={
            "emails": [f"{unique_name('s')}@example.com"],
            "role": "member",
            "spaceId": "sp_nonexistent_f10",
        },
    )
    bad_space.assert_error_shape(
        404, expected_code="not_found", enveloped=False, check_both_error_and_code=True
    )


@test(
    id="F10-T2-03",
    tier=2,
    feature="F10",
    description="DELETE /api/runtime/people/invitations/{id} returns 404 not_found for missing or already-deleted id",
)
def test_f10_t2_03_revoke_missing_invitation_404(ctx: TestContext) -> None:
    ctx.client.delete(
        ctx.client.runtime_path(f"/people/invitations/{uuid.uuid4()}")
    ).assert_error_shape(
        404, expected_code="not_found", enveloped=False, check_both_error_and_code=True
    )

    email = f"{unique_name('inv-del2')}@example.com"
    inv_id = ctx.client.post(
        ctx.client.runtime_path("/people/invitations"),
        json_body={"emails": [email], "role": "member"},
    ).json_body["invitations"][0]["id"]
    ctx.client.delete(ctx.client.runtime_path(f"/people/invitations/{inv_id}")).assert_status(204)
    ctx.client.delete(
        ctx.client.runtime_path(f"/people/invitations/{inv_id}")
    ).assert_error_shape(
        404, expected_code="not_found", enveloped=False, check_both_error_and_code=True
    )


@test(
    id="F10-T2-04",
    tier=2,
    feature="F10",
    description="People auth/scope enforcement: readonly key 403 API_KEY_SCOPE_DENIED on mutations",
)
def test_f10_t2_04_people_scope_and_role_enforcement(ctx: TestContext) -> None:
    assert ctx.readonly_client is not None
    ctx.readonly_client.get(ctx.readonly_client.runtime_path("/people")).assert_status(200)

    ctx.readonly_client.post(
        ctx.readonly_client.runtime_path("/people/invitations"),
        json_body={"emails": [f"{unique_name('ro')}@example.com"], "role": "member"},
    ).assert_error_shape(
        403, expected_code="API_KEY_SCOPE_DENIED", enveloped=False, check_both_error_and_code=False
    )
    ctx.readonly_client.delete(
        ctx.readonly_client.runtime_path(f"/people/invitations/{uuid.uuid4()}")
    ).assert_error_shape(
        403, expected_code="API_KEY_SCOPE_DENIED", enveloped=False, check_both_error_and_code=False
    )

    for role_client in (ctx.member_client, ctx.viewer_client):
        if role_client is not None:
            role_client.post(
                role_client.runtime_path("/people/invitations"),
                json_body={"emails": [f"{unique_name('rc')}@example.com"], "role": "member"},
            ).assert_error_shape(
                403,
                expected_code="PERMISSION_DENIED",
                enveloped=False,
                check_both_error_and_code=False,
            )


@test(
    id="F10-T2-05",
    tier=2,
    feature="F10",
    description="People invitations are strictly tenant-isolated",
)
def test_f10_t2_05_people_tenant_isolation(ctx: TestContext) -> None:
    email = f"{unique_name('inv-iso')}@example.com"
    inv_id = ctx.client.post(
        ctx.client.runtime_path("/people/invitations"),
        json_body={"emails": [email], "role": "member"},
    ).json_body["invitations"][0]["id"]
    _add_invite_cleanup(ctx, inv_id)

    other_people = ctx.other_tenant_client.get(
        ctx.other_tenant_client.runtime_path("/people")
    ).assert_status(200).json_body
    assert all(i["id"] != inv_id for i in other_people["invitations"])

    ctx.other_tenant_client.delete(
        ctx.other_tenant_client.runtime_path(f"/people/invitations/{inv_id}")
    ).assert_error_shape(
        404, expected_code="not_found", enveloped=False, check_both_error_and_code=True
    )

    other_ws = ctx.other_tenant_client.get(
        ctx.other_tenant_client.runtime_path("/workspace")
    ).assert_envelope_ok(200)
    ctx.client.post(
        ctx.client.runtime_path("/people/invitations"),
        json_body={
            "emails": [f"{unique_name('xsp')}@example.com"],
            "role": "member",
            "spaceId": other_ws["topSpaceId"],
        },
    ).assert_error_shape(
        404, expected_code="not_found", enveloped=False, check_both_error_and_code=True
    )


# ============================================================================
# F11 — Onboarding + Compat Routes (`setup`, `finish`, `organisation`, `getting-started`, `suggestions`)
# ============================================================================


@test(
    id="F11-T1-01",
    tier=1,
    feature="F11",
    description="GET /api/onboarding/setup returns initial defaults on untouched secondary tenant and Live-Cursor on primary",
)
def test_f11_t1_01_get_onboarding_setup(ctx: TestContext) -> None:
    other_resp = ctx.other_tenant_client.get(
        ctx.other_tenant_client.onboarding_path("/setup", tenant_prefix=True)
    )
    other_data = other_resp.assert_envelope_ok(200)
    other_resp.assert_live_cursor()
    assert other_data["page"] == 1
    assert other_data["areas"] == []
    assert other_data["somethingElse"] == ""
    assert other_data["invitations"] == []
    assert other_data["finished"] is False

    prim_resp = ctx.client.get(ctx.client.onboarding_path("/setup", tenant_prefix=False))
    prim_data = prim_resp.assert_envelope_ok(200)
    prim_resp.assert_live_cursor()
    for key in ("page", "areas", "somethingElse", "company", "structure", "invitations", "finished"):
        assert key in prim_data


@test(
    id="F11-T1-02",
    tier=1,
    feature="F11",
    description="PATCH /api/onboarding/setup updates wizard fields, staged invitations, and syncs company to workspace/topSpace",
)
def test_f11_t1_02_patch_onboarding_setup(ctx: TestContext) -> None:
    snapshot_and_restore_workspace(ctx)
    orig_setup = ctx.client.get(ctx.client.onboarding_path("/setup")).assert_envelope_ok(200)

    def _restore_setup() -> None:
        ctx.client.patch(
            ctx.client.onboarding_path("/setup"),
            json_body={
                "page": orig_setup.get("page", 1),
                "areas": orig_setup.get("areas", []),
                "somethingElse": orig_setup.get("somethingElse", ""),
                "invitations": orig_setup.get("invitations", []),
            },
        ).assert_status(200)

    ctx.add_cleanup(_restore_setup)

    company_name = unique_name("OnbCo")
    staged_email = f"{unique_name('staged')}@example.com"
    patch_resp = ctx.client.patch(
        ctx.client.onboarding_path("/setup"),
        json_body={
            "page": 3,
            "areas": ["orders", "approvals"],
            "somethingElse": "ERP",
            "structure": "team_region",
            "invitations": [{"email": staged_email, "role": "member", "spaceId": None}],
            "company": {"name": company_name, "description": "OnbDesc"},
        },
    )
    updated = patch_resp.assert_envelope_ok(200)
    patch_resp.assert_live_cursor()
    assert updated["page"] == 3
    assert updated["areas"] == ["orders", "approvals"]
    assert updated["somethingElse"] == "ERP"
    assert updated["company"]["name"] == company_name
    assert len(updated["invitations"]) == 1

    ws = ctx.client.get(ctx.client.runtime_path("/workspace")).assert_envelope_ok(200)
    assert ws["name"] == company_name
    spaces = ctx.client.get(ctx.client.runtime_path("/spaces")).assert_envelope_ok(200)["spaces"]
    top = next(s for s in spaces if s["id"] == ws["topSpaceId"])
    assert top["name"] == company_name


@test(
    id="F11-T1-03",
    tier=1,
    feature="F11",
    description="POST /api/onboarding/setup/finish dispatches staged invitations and marks finished=True",
)
def test_f11_t1_03_finish_onboarding_setup(ctx: TestContext) -> None:
    email = f"{unique_name('fin-inv')}@example.com"

    def _cleanup_dispatched() -> None:
        people = ctx.client.get(ctx.client.runtime_path("/people")).assert_status(200).json_body
        for inv in people.get("invitations", []):
            if inv.get("email") == email.lower():
                ctx.client.delete(
                    ctx.client.runtime_path(f"/people/invitations/{inv['id']}")
                ).assert_status((200, 204, 404))

    ctx.add_cleanup(_cleanup_dispatched)

    ctx.client.patch(
        ctx.client.onboarding_path("/setup"),
        json_body={"invitations": [{"email": email, "role": "member", "spaceId": None}]},
    ).assert_envelope_ok(200)

    fin_resp = ctx.client.post(ctx.client.onboarding_path("/setup/finish"), json_body={})
    fin = fin_resp.assert_envelope_ok(200)
    fin_resp.assert_live_cursor()
    assert fin["finished"] is True
    assert fin["invited"] >= 1
    assert fin["invitations"] == []

    people = ctx.client.get(ctx.client.runtime_path("/people")).assert_status(200).json_body
    assert any(inv["email"] == email.lower() for inv in people["invitations"])


@test(
    id="F11-T1-04",
    tier=1,
    feature="F11",
    description="POST /api/onboarding/organisation supports clean (0 dims on other_tenant) and team_region (2 dims on primary)",
)
def test_f11_t1_04_create_organisation(ctx: TestContext) -> None:
    # (a) Clean structure on secondary tenant leaves it permanently at 0 dimensions
    clean_resp = ctx.other_tenant_client.post(
        ctx.other_tenant_client.onboarding_path("/organisation"),
        json_body={"structure": "clean", "dimensions": []},
    )
    clean_data = clean_resp.assert_envelope_ok(201)
    clean_resp.assert_live_cursor()
    assert clean_data["dimensions"] == []
    assert clean_data["spaces"] == []

    # (b) Two-dimension organisation on primary tenant (or verify 2 dims if already created by F07)
    existing = ctx.client.get(ctx.client.runtime_path("/spaces")).assert_envelope_ok(200)
    if not existing["dimensions"]:
        org_resp = ctx.client.post(
            ctx.client.onboarding_path("/organisation"),
            json_body={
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
            },
        )
        org_data = org_resp.assert_envelope_ok(201)
        org_resp.assert_live_cursor()
        assert len(org_data["dimensions"]) == 2
        assert [d["position"] for d in org_data["dimensions"]] == [0, 1]
        assert len(org_data["spaces"]) >= 4
    else:
        assert len(existing["dimensions"]) == 2
        assert [d["position"] for d in existing["dimensions"]] == [0, 1]


@test(
    id="F11-T1-05",
    tier=1,
    feature="F11",
    description="Onboarding compat routes: structures/{s}/suggestion, suggestions, getting-started, getting-started/dismiss",
)
def test_f11_t1_05_onboarding_compat_routes(ctx: TestContext) -> None:
    st_resp = ctx.client.get(ctx.client.onboarding_path("/structures/team_region/suggestion"))
    st = st_resp.assert_envelope_ok(200)
    st_resp.assert_live_cursor()
    assert isinstance(st.get("dimensions"), list) and len(st["dimensions"]) == 2

    sug_resp = ctx.client.get(ctx.client.onboarding_path("/suggestions"))
    sug = sug_resp.assert_envelope_ok(200)
    sug_resp.assert_live_cursor()
    assert "suggestions" in sug and "aiTool" in sug

    gs_resp = ctx.other_tenant_client.get(
        ctx.other_tenant_client.onboarding_path("/getting-started")
    )
    gs = gs_resp.assert_envelope_ok(200)
    gs_resp.assert_live_cursor()
    assert "dismissed" in gs and isinstance(gs.get("items"), list)

    dis_resp = ctx.other_tenant_client.post(
        ctx.other_tenant_client.onboarding_path("/getting-started/dismiss"),
        json_body={},
    )
    dis = dis_resp.assert_envelope_ok(200)
    dis_resp.assert_live_cursor()
    assert dis["dismissed"] is True


@test(
    id="F11-T2-01",
    tier=2,
    feature="F11",
    description="POST /api/onboarding/organisation returns 409 already_organised once dimensions exist",
)
def test_f11_t2_01_organisation_already_organised_409(ctx: TestContext) -> None:
    ensure_two_dimensions(ctx.client)

    for body in (
        {"structure": "clean", "dimensions": []},
        {
            "structure": "team_region",
            "dimensions": [
                {
                    "key": "function",
                    "name": "Function",
                    "noun": "team",
                    "noneLabel": "No function",
                    "values": ["Sales"],
                }
            ],
        },
    ):
        resp = ctx.client.post(ctx.client.onboarding_path("/organisation"), json_body=body)
        resp.assert_error_shape(
            409, expected_code="already_organised", enveloped=True, check_both_error_and_code=True
        )


@test(
    id="F11-T2-02",
    tier=2,
    feature="F11",
    description="POST /api/onboarding/organisation rejects empty_value, duplicate_value, and >2 dimensions (422) on 0-dim tenant",
)
def test_f11_t2_02_organisation_validation_422(ctx: TestContext) -> None:
    empty_val = ctx.other_tenant_client.post(
        ctx.other_tenant_client.onboarding_path("/organisation"),
        json_body={
            "structure": "team",
            "dimensions": [
                {
                    "key": "function",
                    "name": "Function",
                    "noun": "team",
                    "noneLabel": "No function",
                    "values": [""],
                }
            ],
        },
    )
    empty_val.assert_error_shape(
        422, expected_code="empty_value", enveloped=True, check_both_error_and_code=True
    )

    dup_val = ctx.other_tenant_client.post(
        ctx.other_tenant_client.onboarding_path("/organisation"),
        json_body={
            "structure": "team",
            "dimensions": [
                {
                    "key": "function",
                    "name": "Function",
                    "noun": "team",
                    "noneLabel": "No function",
                    "values": ["Sales", "sales"],
                }
            ],
        },
    )
    dup_val.assert_error_shape(
        422, expected_code="duplicate_value", enveloped=True, check_both_error_and_code=True
    )

    too_many = ctx.other_tenant_client.post(
        ctx.other_tenant_client.onboarding_path("/organisation"),
        json_body={
            "structure": "team_region",
            "dimensions": [
                {"key": "d1", "name": "D1", "noun": "d1", "noneLabel": "No d1", "values": ["A"]},
                {"key": "d2", "name": "D2", "noun": "d2", "noneLabel": "No d2", "values": ["B"]},
                {"key": "d3", "name": "D3", "noun": "d3", "noneLabel": "No d3", "values": ["C"]},
            ],
        },
    )
    too_many.assert_error_shape(422, enveloped=True, check_both_error_and_code=True)


@test(
    id="F11-T2-03",
    tier=2,
    feature="F11",
    description="PATCH /api/onboarding/setup validates company.name and staged invitations",
)
def test_f11_t2_03_patch_setup_validation(ctx: TestContext) -> None:
    for bad_name in ("", "x" * 61):
        ctx.client.patch(
            ctx.client.onboarding_path("/setup"),
            json_body={"company": {"name": bad_name, "description": ""}},
        ).assert_error_shape(
            422, expected_code="invalid_name", enveloped=True, check_both_error_and_code=True
        )

    ctx.client.patch(
        ctx.client.onboarding_path("/setup"),
        json_body={"invitations": [{"email": "bad-email", "role": "member", "spaceId": None}]},
    ).assert_error_shape(
        422, expected_code="invalid_email", enveloped=True, check_both_error_and_code=True
    )

    ctx.client.patch(
        ctx.client.onboarding_path("/setup"),
        json_body={
            "invitations": [
                {"email": "Dup@Example.com", "role": "member", "spaceId": None},
                {"email": "dup@example.com", "role": "member", "spaceId": None},
            ]
        },
    ).assert_error_shape(
        422, expected_code="duplicate_email", enveloped=True, check_both_error_and_code=True
    )

    ctx.client.patch(
        ctx.client.onboarding_path("/setup"),
        json_body={"invitations": [{"email": "a@example.com", "role": "bogus", "spaceId": None}]},
    ).assert_error_shape(
        422, expected_code="invalid_role", enveloped=True, check_both_error_and_code=True
    )

    ctx.client.patch(
        ctx.client.onboarding_path("/setup"),
        json_body={
            "invitations": [
                {"email": "a@example.com", "role": "member", "spaceId": "sp_missing_f11"}
            ]
        },
    ).assert_error_shape(
        404, expected_code="not_found", enveloped=True, check_both_error_and_code=True
    )


@test(
    id="F11-T2-04",
    tier=2,
    feature="F11",
    description="POST /onboarding/setup/finish handles partial skips and structures/{clean,unknown}/suggestion return 404",
)
def test_f11_t2_04_finish_partial_skips_and_structure_404(ctx: TestContext) -> None:
    existing_email = f"{unique_name('pre-inv')}@example.com"
    new_email = f"{unique_name('new-inv')}@example.com"

    pre_inv_id = ctx.client.post(
        ctx.client.runtime_path("/people/invitations"),
        json_body={"emails": [existing_email], "role": "member"},
    ).json_body["invitations"][0]["id"]

    def _cleanup() -> None:
        ctx.client.delete(
            ctx.client.runtime_path(f"/people/invitations/{pre_inv_id}")
        ).assert_status((200, 204, 404))
        people = ctx.client.get(ctx.client.runtime_path("/people")).assert_status(200).json_body
        for inv in people.get("invitations", []):
            if inv.get("email") in (existing_email.lower(), new_email.lower()):
                ctx.client.delete(
                    ctx.client.runtime_path(f"/people/invitations/{inv['id']}")
                ).assert_status((200, 204, 404))

    ctx.add_cleanup(_cleanup)

    ctx.client.patch(
        ctx.client.onboarding_path("/setup"),
        json_body={
            "invitations": [
                {"email": new_email, "role": "member", "spaceId": None},
                {"email": existing_email, "role": "member", "spaceId": None},
            ]
        },
    ).assert_envelope_ok(200)

    fin = ctx.client.post(ctx.client.onboarding_path("/setup/finish"), json_body={}).assert_envelope_ok(200)
    assert fin["finished"] is True
    assert fin["invited"] == 1
    assert len(fin["skipped"]) >= 1

    for struct_name in ("clean", "unknown_structure_f11"):
        ctx.client.get(
            ctx.client.onboarding_path(f"/structures/{struct_name}/suggestion")
        ).assert_error_shape(404, enveloped=True, check_both_error_and_code=True)


@test(
    id="F11-T2-05",
    tier=2,
    feature="F11",
    description="Onboarding readonly API key scope denials (403) and cross-tenant mismatch (403)",
)
def test_f11_t2_05_onboarding_scope_and_cross_tenant(ctx: TestContext) -> None:
    assert ctx.readonly_client is not None
    ctx.readonly_client.get(ctx.readonly_client.onboarding_path("/setup")).assert_envelope_ok(200)

    for method, sub, body in (
        ("PATCH", "/setup", {"page": 2}),
        ("POST", "/setup/finish", {}),
        ("POST", "/organisation", {"structure": "clean", "dimensions": []}),
        ("POST", "/getting-started/dismiss", {}),
    ):
        resp = ctx.readonly_client.request(
            method, ctx.readonly_client.onboarding_path(sub), json_body=body
        )
        resp.assert_error_shape(
            403,
            expected_code="API_KEY_SCOPE_DENIED",
            enveloped=False,
            check_both_error_and_code=False,
        )

    mismatch = ctx.client.with_token(ctx.auth_token, tenant_id=ctx.other_tenant_id)
    mismatch.get(mismatch.onboarding_path("/setup", tenant_prefix=True)).assert_status((401, 403))
    ctx.other_tenant_client.get(
        ctx.other_tenant_client.onboarding_path("/setup", tenant_prefix=True),
        include_auth=False,
    ).assert_status(403)


# ============================================================================
# F12 — Onboarding AI Tool (`GET/PUT /api/onboarding/ai-tool`, entitlement, `/mcp`)
# ============================================================================


@test(
    id="F12-T1-01",
    tier=1,
    feature="F12",
    description="GET /api/onboarding/ai-tool returns initial none state and non-empty mcpAddress on fresh tenant",
)
def test_f12_t1_01_get_ai_tool_initial(ctx: TestContext) -> None:
    resp = ctx.other_tenant_client.get(ctx.other_tenant_client.onboarding_path("/ai-tool"))
    data = resp.assert_envelope_ok(200)
    resp.assert_live_cursor()
    assert data["tool"] is None
    assert data["status"] == "none"
    assert data["connectedAt"] is None
    assert isinstance(data["mcpAddress"], str) and data["mcpAddress"]


@test(
    id="F12-T1-02",
    tier=1,
    feature="F12",
    description="PUT /api/onboarding/ai-tool selects tool when mcp entitled or returns 403 ENTITLEMENT_REQUIRED",
)
def test_f12_t1_02_put_ai_tool_entitled_or_denied(ctx: TestContext) -> None:
    mcp_on = _mcp_enabled(ctx)
    resp = ctx.client.put(
        ctx.client.onboarding_path("/ai-tool"),
        json_body={"tool": "claude"},
    )
    if mcp_on:
        data = resp.assert_envelope_ok(200)
        resp.assert_live_cursor()
        assert data["tool"] == "claude"
        assert data["status"] in ("waiting", "connected")
        got = ctx.client.get(ctx.client.onboarding_path("/ai-tool")).assert_envelope_ok(200)
        assert got["tool"] == "claude"
    else:
        body = resp.assert_error_shape(
            403,
            expected_code="ENTITLEMENT_REQUIRED",
            enveloped=False,
            check_both_error_and_code=False,
        )
        assert body.get("feature") == "mcp"


@test(
    id="F12-T1-03",
    tier=1,
    feature="F12",
    description="Authenticated POST /mcp/{tenant} transitions ai-tool from waiting to connected with connectedAt",
)
def test_f12_t1_03_mcp_connect_flips_ai_tool_status(ctx: TestContext) -> None:
    if not _mcp_enabled(ctx):
        return
    ctx.client.put(
        ctx.client.onboarding_path("/ai-tool"),
        json_body={"tool": "chatgpt"},
    ).assert_envelope_ok(200)

    mcp_resp = mcp_initialize(ctx.client, tenant_prefix=True)
    mcp_resp.assert_status(200)
    assert mcp_resp.header("mcp-session-id"), "Expected Mcp-Session-Id header from MCP initialize"

    got = ctx.client.get(ctx.client.onboarding_path("/ai-tool")).assert_envelope_ok(200)
    assert got["tool"] == "chatgpt"
    assert got["status"] == "connected"
    assert isinstance(got["connectedAt"], str) and got["connectedAt"]


@test(
    id="F12-T1-04",
    tier=1,
    feature="F12",
    description="PUT /api/onboarding/ai-tool keeps connected for same tool and resets to waiting on tool switch",
)
def test_f12_t1_04_put_ai_tool_same_vs_switch(ctx: TestContext) -> None:
    if not _mcp_enabled(ctx):
        return
    ctx.client.put(
        ctx.client.onboarding_path("/ai-tool"),
        json_body={"tool": "chatgpt"},
    ).assert_envelope_ok(200)
    mcp_initialize(ctx.client, tenant_prefix=True).assert_status(200)
    connected = ctx.client.get(ctx.client.onboarding_path("/ai-tool")).assert_envelope_ok(200)
    assert connected["status"] == "connected"
    first_ts = connected["connectedAt"]

    same = ctx.client.put(
        ctx.client.onboarding_path("/ai-tool"),
        json_body={"tool": "chatgpt"},
    ).assert_envelope_ok(200)
    assert same["status"] == "connected"
    assert same["connectedAt"] == first_ts

    switched = ctx.client.put(
        ctx.client.onboarding_path("/ai-tool"),
        json_body={"tool": "gemini"},
    ).assert_envelope_ok(200)
    assert switched["tool"] == "gemini"
    assert switched["status"] == "suspended"


@test(
    id="F12-T1-05",
    tier=1,
    feature="F12",
    description="All 6 valid ai-tool enum values work with tenant prefix, CORS, and Live-Cursor",
)
def test_f12_t1_05_ai_tool_all_enum_values_and_cors(ctx: TestContext) -> None:
    if not _mcp_enabled(ctx):
        return
    for tool_name in ("claude", "chatgpt", "grok", "mistral", "gemini", "other"):
        put_resp = ctx.client.put(
            ctx.client.onboarding_path("/ai-tool", tenant_prefix=True),
            json_body={"tool": tool_name},
            headers={"Origin": ctx.config.origin},
        )
        data = put_resp.assert_envelope_ok(200)
        put_resp.assert_cors_exposed(expected_origin=ctx.config.origin)
        put_resp.assert_live_cursor()
        assert data["tool"] == tool_name

    get_resp = ctx.client.get(
        ctx.client.onboarding_path("/ai-tool", tenant_prefix=True),
        headers={"Origin": ctx.config.origin},
    )
    get_resp.assert_envelope_ok(200)
    get_resp.assert_cors_exposed(expected_origin=ctx.config.origin)
    get_resp.assert_live_cursor()


@test(
    id="F12-T2-01",
    tier=2,
    feature="F12",
    description="PUT /api/onboarding/ai-tool rejects invalid tool values and empty body (400/422)",
)
def test_f12_t2_01_ai_tool_invalid_payloads(ctx: TestContext) -> None:
    for bad in ({"tool": "copilot"}, {"tool": ""}, {}):
        resp = ctx.client.put(ctx.client.onboarding_path("/ai-tool"), json_body=bad)
        resp.assert_status((400, 422))
        if isinstance(resp.json_body, dict):
            resp.assert_error_shape(
                (400, 422), enveloped=True, check_both_error_and_code=False
            )


@test(
    id="F12-T2-02",
    tier=2,
    feature="F12",
    description="Entitlement consistency and MCP Accept header negotiation",
)
def test_f12_t2_02_entitlement_and_mcp_accept_contract(ctx: TestContext) -> None:
    if not _mcp_enabled(ctx):
        put_resp = ctx.client.put(
            ctx.client.onboarding_path("/ai-tool"),
            json_body={"tool": "claude"},
        )
        body = put_resp.assert_error_shape(
            403,
            expected_code="ENTITLEMENT_REQUIRED",
            enveloped=False,
            check_both_error_and_code=False,
        )
        assert body.get("feature") == "mcp"
        mcp_resp = mcp_initialize(ctx.client, tenant_prefix=True)
        mcp_resp.assert_status(403)
    else:
        # Missing text/event-stream in Accept header is rejected (406) by rmcp StreamableHttpService
        bad_accept = ctx.client.post(
            ctx.client.mcp_path("", tenant_prefix=True),
            json_body={
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": {"name": "ui-contracts-e2e", "version": "1.0"},
                },
            },
            headers={"Accept": "application/json", "Content-Type": "application/json"},
        )
        bad_accept.assert_status(406)


@test(
    id="F12-T2-03",
    tier=2,
    feature="F12",
    description="Unauthenticated / invalid-bearer POST /mcp/{tenant} returns 401 and does not flip ai-tool status",
)
def test_f12_t2_03_unauthenticated_mcp_does_not_connect(ctx: TestContext) -> None:
    if not _mcp_enabled(ctx):
        return
    ctx.client.put(
        ctx.client.onboarding_path("/ai-tool"),
        json_body={"tool": "grok"},
    ).assert_envelope_ok(200)

    bad_auth = mcp_initialize(
        ctx.client,
        include_auth=False,
        headers={"Authorization": "Bearer rt_invalid_e2e_token"},
        tenant_prefix=True,
    )
    bad_auth.assert_status(401)

    state = ctx.client.get(ctx.client.onboarding_path("/ai-tool")).assert_envelope_ok(200)
    assert state["tool"] == "grok"
    assert state["status"] == "suspended"

    # Also verify unauthenticated request (no Authorization header) on secondary tenant path fails 403
    other_no_auth = mcp_initialize(ctx.other_tenant_client, include_auth=False, tenant_prefix=True)
    other_no_auth.assert_status(403)


@test(
    id="F12-T2-04",
    tier=2,
    feature="F12",
    description="read_only API key cannot PUT /ai-tool or invoke mutating MCP tools (403 API_KEY_SCOPE_DENIED)",
)
def test_f12_t2_04_readonly_ai_tool_and_mcp_mutation_denied(ctx: TestContext) -> None:
    assert ctx.readonly_client is not None
    ctx.readonly_client.get(ctx.readonly_client.onboarding_path("/ai-tool")).assert_envelope_ok(200)

    ctx.readonly_client.put(
        ctx.readonly_client.onboarding_path("/ai-tool"),
        json_body={"tool": "claude"},
    ).assert_error_shape(
        403, expected_code="API_KEY_SCOPE_DENIED", enveloped=False, check_both_error_and_code=False
    )

    if _mcp_enabled(ctx):
        init = mcp_initialize(ctx.readonly_client, tenant_prefix=True)
        init.assert_status(200)
        sess = init.header("mcp-session-id")
        mcp_call(
            ctx.readonly_client,
            sess,
            {"jsonrpc": "2.0", "method": "notifications/initialized"},
        )
        call_resp = mcp_call(
            ctx.readonly_client,
            sess,
            {
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "create_workflow",
                    "arguments": {"name": unique_name("ro-mcp"), "description": "denied"},
                },
            },
        )
        if call_resp.status == 403:
            call_resp.assert_error_shape(
                403,
                expected_code="API_KEY_SCOPE_DENIED",
                enveloped=False,
                check_both_error_and_code=False,
            )
        else:
            parsed = parse_mcp_payload(call_resp)
            is_err = bool(parsed.get("error")) or bool(parsed.get("result", {}).get("isError"))
            assert is_err, f"Expected readonly MCP create_workflow denial, got {parsed!r}"
            assert "API_KEY_SCOPE_DENIED" in call_resp.text or "read_only" in call_resp.text


@test(
    id="F12-T2-05",
    tier=2,
    feature="F12",
    description="AI tool state and /mcp endpoints are strictly isolated across tenants",
)
def test_f12_t2_05_ai_tool_cross_tenant_isolation(ctx: TestContext) -> None:
    if _mcp_enabled(ctx):
        ctx.client.put(
            ctx.client.onboarding_path("/ai-tool"),
            json_body={"tool": "mistral"},
        ).assert_envelope_ok(200)

    other_state = ctx.other_tenant_client.get(
        ctx.other_tenant_client.onboarding_path("/ai-tool")
    ).assert_envelope_ok(200)
    assert other_state["tool"] is None
    assert other_state["status"] == "none"

    mismatch = ctx.client.with_token(ctx.auth_token, tenant_id=ctx.other_tenant_id)
    mismatch.get(mismatch.onboarding_path("/ai-tool", tenant_prefix=True)).assert_status((401, 403))
    mcp_initialize(mismatch, tenant_prefix=True).assert_status((401, 403))
    ctx.other_tenant_client.get(
        ctx.other_tenant_client.onboarding_path("/ai-tool", tenant_prefix=True),
        include_auth=False,
    ).assert_status(403)


# ============================================================================
# F13 — Table Auto-Grouping (`grouping-suggestion`, `grouping:apply`, `grouping:dismiss`)
# ============================================================================


@test(
    id="F13-T1-01",
    tier=1,
    feature="F13",
    description="GET /spaces/{id}/grouping-suggestion returns null for 0 and 5 direct tables",
)
def test_f13_t1_01_grouping_suggestion_below_threshold_is_null(ctx: TestContext) -> None:
    sp_0 = create_space(ctx.client, unique_name("sp-grp-0"))
    r0 = ctx.client.get(ctx.client.runtime_path(f"/spaces/{sp_0['id']}/grouping-suggestion"))
    assert r0.assert_envelope_ok(200) is None
    r0.assert_live_cursor()

    sp_5 = create_space(ctx.client, unique_name("sp-grp-5"))
    create_temp_schemas(ctx, sp_5["id"], [("orders", 5)])
    r5 = ctx.client.get(ctx.client.runtime_path(f"/spaces/{sp_5['id']}/grouping-suggestion"))
    assert r5.assert_envelope_ok(200) is None
    r5.assert_live_cursor()


@test(
    id="F13-T1-02",
    tier=1,
    feature="F13",
    description="GET /spaces/{id}/grouping-suggestion returns grouped table clusters at >= 20 tables",
)
def test_f13_t1_02_grouping_suggestion_at_20_tables(ctx: TestContext) -> None:
    sp = create_space(ctx.client, unique_name("sp-grp-20"))
    create_temp_schemas(ctx, sp["id"], [("orders", 10), ("billing", 10)])

    resp = ctx.client.get(ctx.client.runtime_path(f"/spaces/{sp['id']}/grouping-suggestion"))
    sug = resp.assert_envelope_ok(200)
    resp.assert_live_cursor()

    assert isinstance(sug, dict)
    assert sug["spaceId"] == sp["id"]
    assert sug["kind"] == "tables"
    assert sug["directCount"] == 20
    assert isinstance(sug["groups"], list) and len(sug["groups"]) >= 1
    for grp in sug["groups"]:
        assert isinstance(grp["name"], str) and grp["name"]
        assert grp["count"] == len(grp["tables"])
        for tbl in grp["tables"]:
            assert "id" in tbl and "name" in tbl


@test(
    id="F13-T1-03",
    tier=1,
    feature="F13",
    description="POST /spaces/{id}/grouping:apply creates child spaces, moves tables, and clears suggestion",
)
def test_f13_t1_03_grouping_apply(ctx: TestContext) -> None:
    sp = create_space(ctx.client, unique_name("sp-apply"))
    create_temp_schemas(ctx, sp["id"], [("orders", 10), ("billing", 10)])

    sug = ctx.client.get(
        ctx.client.runtime_path(f"/spaces/{sp['id']}/grouping-suggestion")
    ).assert_envelope_ok(200)
    assert sug is not None

    apply_groups = [
        {"name": g["name"], "tableIds": [t["id"] for t in g["tables"]]} for g in sug["groups"]
    ]
    apply_resp = ctx.client.post(
        ctx.client.runtime_path(f"/spaces/{sp['id']}/grouping:apply"),
        json_body={"groups": apply_groups},
    )
    applied = apply_resp.assert_envelope_ok(200)
    apply_resp.assert_live_cursor()
    assert applied["moved"] == sum(len(g["tableIds"]) for g in apply_groups)
    assert len(applied["spaces"]) == len(apply_groups)

    all_spaces = ctx.client.get(ctx.client.runtime_path("/spaces")).assert_envelope_ok(200)["spaces"]
    created_ids = {s["id"] for s in applied["spaces"]}
    assert all(
        any(s["id"] == cid and s["parentId"] == sp["id"] for s in all_spaces)
        for cid in created_ids
    )

    after_sug = ctx.client.get(
        ctx.client.runtime_path(f"/spaces/{sp['id']}/grouping-suggestion")
    ).assert_envelope_ok(200)
    assert after_sug is None


@test(
    id="F13-T1-04",
    tier=1,
    feature="F13",
    description="POST /spaces/{id}/grouping:dismiss returns 204 and suppresses subsequent suggestions",
)
def test_f13_t1_04_grouping_dismiss(ctx: TestContext) -> None:
    sp = create_space(ctx.client, unique_name("sp-dismiss"))
    create_temp_schemas(ctx, sp["id"], [("orders", 10), ("billing", 10)])

    before = ctx.client.get(
        ctx.client.runtime_path(f"/spaces/{sp['id']}/grouping-suggestion")
    ).assert_envelope_ok(200)
    assert before is not None

    dis_resp = ctx.client.post(
        ctx.client.runtime_path(f"/spaces/{sp['id']}/grouping:dismiss"),
        json_body={},
    )
    dis_resp.assert_status(204)

    after = ctx.client.get(
        ctx.client.runtime_path(f"/spaces/{sp['id']}/grouping-suggestion")
    ).assert_envelope_ok(200)
    assert after is None


@test(
    id="F13-T1-05",
    tier=1,
    feature="F13",
    description="Tenant-prefixed grouping-suggestion and grouping:apply expose CORS and Live-Cursor",
)
def test_f13_t1_05_grouping_tenant_prefix_and_cors(ctx: TestContext) -> None:
    sp = create_space(ctx.client, unique_name("sp-grp-cors"))
    create_temp_schemas(ctx, sp["id"], [("orders", 10), ("billing", 10)])

    sug_resp = ctx.client.get(
        ctx.client.runtime_path(f"/spaces/{sp['id']}/grouping-suggestion", tenant_prefix=True),
        headers={"Origin": ctx.config.origin},
    )
    sug = sug_resp.assert_envelope_ok(200)
    sug_resp.assert_cors_exposed(expected_origin=ctx.config.origin)
    sug_resp.assert_live_cursor()
    assert sug is not None

    apply_groups = [
        {"name": g["name"], "tableIds": [t["id"] for t in g["tables"]]} for g in sug["groups"]
    ]
    app_resp = ctx.client.post(
        ctx.client.runtime_path(f"/spaces/{sp['id']}/grouping:apply", tenant_prefix=True),
        json_body={"groups": apply_groups},
        headers={"Origin": ctx.config.origin},
    )
    applied = app_resp.assert_envelope_ok(200)
    app_resp.assert_cors_exposed(expected_origin=ctx.config.origin)
    app_resp.assert_live_cursor()
    assert applied["moved"] == sum(len(g["tableIds"]) for g in apply_groups)


@test(
    id="F13-T2-01",
    tier=2,
    feature="F13",
    description="Table auto-grouping BVA: 19 tables returns null vs 20th table triggers suggestion",
)
def test_f13_t2_01_grouping_threshold_bva_19_vs_20(ctx: TestContext) -> None:
    sp = create_space(ctx.client, unique_name("sp-bva-20"))
    create_temp_schemas(ctx, sp["id"], [("orders", 10), ("billing", 9)])

    r19 = ctx.client.get(ctx.client.runtime_path(f"/spaces/{sp['id']}/grouping-suggestion"))
    assert r19.assert_envelope_ok(200) is None

    create_temp_schemas(ctx, sp["id"], [("billing", 1)])
    r20 = ctx.client.get(ctx.client.runtime_path(f"/spaces/{sp['id']}/grouping-suggestion"))
    sug = r20.assert_envelope_ok(200)
    assert sug is not None
    assert sug["directCount"] == 20
    assert len(sug["groups"]) >= 1


@test(
    id="F13-T2-02",
    tier=2,
    feature="F13",
    description="POST /spaces/{id}/grouping:apply rejects nothing_chosen, invalid_name, and empty_group (422)",
)
def test_f13_t2_02_grouping_apply_validation_422(ctx: TestContext) -> None:
    sp = create_space(ctx.client, unique_name("sp-grp-val"))
    t1 = create_temp_schemas(ctx, sp["id"], [("item", 1)])[0]["id"]

    ctx.client.post(
        ctx.client.runtime_path(f"/spaces/{sp['id']}/grouping:apply"),
        json_body={"groups": []},
    ).assert_error_shape(
        422, expected_code="nothing_chosen", enveloped=True, check_both_error_and_code=True
    )

    for bad_name in ("", "x" * 61):
        ctx.client.post(
            ctx.client.runtime_path(f"/spaces/{sp['id']}/grouping:apply"),
            json_body={"groups": [{"name": bad_name, "tableIds": [t1]}]},
        ).assert_error_shape(
            422, expected_code="invalid_name", enveloped=True, check_both_error_and_code=True
        )

    ctx.client.post(
        ctx.client.runtime_path(f"/spaces/{sp['id']}/grouping:apply"),
        json_body={"groups": [{"name": "ValidGroup", "tableIds": []}]},
    ).assert_error_shape(
        422, expected_code="empty_group", enveloped=True, check_both_error_and_code=True
    )


@test(
    id="F13-T2-03",
    tier=2,
    feature="F13",
    description="POST /spaces/{id}/grouping:apply rejects duplicate_name (409) atomically without partial child spaces",
)
def test_f13_t2_03_grouping_apply_duplicate_name_and_atomicity(ctx: TestContext) -> None:
    sp = create_space(ctx.client, unique_name("sp-grp-dup"))
    existing_child = create_space(ctx.client, unique_name("ExistingChild"), parent_id=sp["id"])
    schemas = create_temp_schemas(ctx, sp["id"], [("dup", 2)])
    t1, t2 = schemas[0]["id"], schemas[1]["id"]

    # (a) Case-insensitive duplicate within payload
    ctx.client.post(
        ctx.client.runtime_path(f"/spaces/{sp['id']}/grouping:apply"),
        json_body={
            "groups": [
                {"name": "Grp", "tableIds": [t1]},
                {"name": "grp", "tableIds": [t2]},
            ]
        },
    ).assert_error_shape(
        409, expected_code="duplicate_name", enveloped=True, check_both_error_and_code=True
    )

    # (b) Conflicts with existing child space (first group is valid, second conflicts -> atomic rollback)
    ctx.client.post(
        ctx.client.runtime_path(f"/spaces/{sp['id']}/grouping:apply"),
        json_body={
            "groups": [
                {"name": unique_name("ShouldRollback"), "tableIds": [t1]},
                {"name": existing_child["name"], "tableIds": [t2]},
            ]
        },
    ).assert_error_shape(
        409, expected_code="duplicate_name", enveloped=True, check_both_error_and_code=True
    )

    all_spaces = ctx.client.get(ctx.client.runtime_path("/spaces")).assert_envelope_ok(200)["spaces"]
    children = [s for s in all_spaces if s.get("parentId") == sp["id"]]
    assert [c["id"] for c in children] == [existing_child["id"]], (
        f"Expected atomic rollback of child spaces, found {children!r}"
    )


@test(
    id="F13-T2-04",
    tier=2,
    feature="F13",
    description="Unknown spaceId returns 404 not_found on grouping endpoints and grouping:dismiss is idempotent",
)
def test_f13_t2_04_grouping_404_and_dismiss_idempotency(ctx: TestContext) -> None:
    missing = "sp_missing_f13"
    ctx.client.get(
        ctx.client.runtime_path(f"/spaces/{missing}/grouping-suggestion")
    ).assert_error_shape(
        404, expected_code="not_found", enveloped=True, check_both_error_and_code=True
    )
    ctx.client.post(
        ctx.client.runtime_path(f"/spaces/{missing}/grouping:apply"),
        json_body={"groups": []},
    ).assert_error_shape(
        404, expected_code="not_found", enveloped=True, check_both_error_and_code=True
    )
    ctx.client.post(
        ctx.client.runtime_path(f"/spaces/{missing}/grouping:dismiss"),
        json_body={},
    ).assert_error_shape(
        404, expected_code="not_found", enveloped=True, check_both_error_and_code=True
    )

    sp_idem = create_space(ctx.client, unique_name("sp-idem"))
    ctx.client.post(
        ctx.client.runtime_path(f"/spaces/{sp_idem['id']}/grouping:dismiss"),
        json_body={},
    ).assert_status(204)
    ctx.client.post(
        ctx.client.runtime_path(f"/spaces/{sp_idem['id']}/grouping:dismiss"),
        json_body={},
    ).assert_status(204)
    assert (
        ctx.client.get(
            ctx.client.runtime_path(f"/spaces/{sp_idem['id']}/grouping-suggestion")
        ).assert_envelope_ok(200)
        is None
    )


@test(
    id="F13-T2-05",
    tier=2,
    feature="F13",
    description="Table auto-grouping enforces readonly API key scope (403) and cross-tenant isolation (404)",
)
def test_f13_t2_05_grouping_scope_and_tenant_isolation(ctx: TestContext) -> None:
    assert ctx.readonly_client is not None
    sp = create_space(ctx.client, unique_name("sp-grp-iso"))

    ctx.readonly_client.get(
        ctx.readonly_client.runtime_path(f"/spaces/{sp['id']}/grouping-suggestion")
    ).assert_envelope_ok(200)

    ctx.readonly_client.post(
        ctx.readonly_client.runtime_path(f"/spaces/{sp['id']}/grouping:apply"),
        json_body={"groups": []},
    ).assert_error_shape(
        403, expected_code="API_KEY_SCOPE_DENIED", enveloped=False, check_both_error_and_code=False
    )
    ctx.readonly_client.post(
        ctx.readonly_client.runtime_path(f"/spaces/{sp['id']}/grouping:dismiss"),
        json_body={},
    ).assert_error_shape(
        403, expected_code="API_KEY_SCOPE_DENIED", enveloped=False, check_both_error_and_code=False
    )

    ctx.other_tenant_client.get(
        ctx.other_tenant_client.runtime_path(f"/spaces/{sp['id']}/grouping-suggestion")
    ).assert_error_shape(
        404, expected_code="not_found", enveloped=True, check_both_error_and_code=True
    )
    ctx.other_tenant_client.post(
        ctx.other_tenant_client.runtime_path(f"/spaces/{sp['id']}/grouping:apply"),
        json_body={"groups": []},
    ).assert_error_shape(
        404, expected_code="not_found", enveloped=True, check_both_error_and_code=True
    )
    ctx.other_tenant_client.post(
        ctx.other_tenant_client.runtime_path(f"/spaces/{sp['id']}/grouping:dismiss"),
        json_body={},
    ).assert_error_shape(
        404, expected_code="not_found", enveloped=True, check_both_error_and_code=True
    )

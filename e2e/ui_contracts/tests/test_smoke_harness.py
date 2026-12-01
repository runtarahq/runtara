"""Minimal live harness smoke test (verifies `/health` and harness wiring)."""

from __future__ import annotations

from ui_contracts.runner import TestContext, test


@test(
    id="HARNESS-01",
    tier=1,
    feature="HARNESS",
    description="Live server /health responds 200 healthy and config tenant_id is non-empty",
)
def test_harness_health_smoke(ctx: TestContext) -> None:
    assert ctx.tenant_id, "tenant_id must be configured"
    assert ctx.other_tenant_id, "other_tenant_id must be configured"
    assert ctx.other_tenant_id != ctx.tenant_id, "primary and secondary tenants must differ"

    resp = ctx.client.get(ctx.client.raw_path("/health"), include_auth=False)
    resp.assert_status(200)
    assert isinstance(resp.json_body, dict), f"Expected JSON dict from /health, got {resp.raw_body!r}"
    assert resp.json_body.get("status") == "healthy", f"Unexpected /health payload: {resp.json_body!r}"

"""Configuration for the `e2e.ui_contracts` HTTP/CORS/SSE contract test harness."""

from __future__ import annotations

import os
from dataclasses import dataclass
from typing import Mapping


@dataclass
class HarnessConfig:
    """Runtime configuration for live and offline contract tests."""

    base_url: str = "http://127.0.0.1:7001"
    tenant_id: str = "ui_contracts_primary"
    other_tenant_id: str = "ui_contracts_secondary"
    owner_token: str | None = None
    admin_token: str | None = None
    member_token: str | None = None
    viewer_token: str | None = None
    other_tenant_token: str | None = None
    api_key_read_only: str | None = None
    api_key_read_write: str | None = None
    origin: str = "http://localhost:3000"
    pg_host: str = "127.0.0.1"
    pg_port: int = 5432
    valkey_host: str = "127.0.0.1"
    valkey_port: int = 6379
    request_timeout: float = 30.0
    sse_timeout: float = 10.0
    openapi_path: str = "/api/runtime/openapi/docs.json"

    def __post_init__(self) -> None:
        self.base_url = self.base_url.rstrip("/")
        if not self.openapi_path.startswith("/"):
            self.openapi_path = "/" + self.openapi_path
        if self.admin_token is None and self.owner_token is not None:
            self.admin_token = self.owner_token
        if self.request_timeout <= 0:
            raise ValueError(f"request_timeout must be > 0, got {self.request_timeout}")
        if self.sse_timeout <= 0:
            raise ValueError(f"sse_timeout must be > 0, got {self.sse_timeout}")

    @classmethod
    def from_env(
        cls,
        env: Mapping[str, str] | None = None,
        **overrides: object,
    ) -> "HarnessConfig":
        """Build a `HarnessConfig` from environment variables and explicit overrides."""
        source = os.environ if env is None else env

        def _get(*keys: str, default: str | None = None) -> str | None:
            for key in keys:
                val = source.get(key)
                if val is not None and val != "":
                    return val
            return default

        kwargs: dict[str, object] = {
            "base_url": _get("RUNTARA_E2E_BASE_URL", "RUNTARA_BASE_URL", default="http://127.0.0.1:7001"),
            "tenant_id": _get("RUNTARA_E2E_TENANT", "RUNTARA_TEST_TENANT", default="ui_contracts_primary"),
            "other_tenant_id": _get(
                "RUNTARA_E2E_OTHER_TENANT",
                "RUNTARA_TEST_SECOND_TENANT",
                default="ui_contracts_secondary",
            ),
            "owner_token": _get("RUNTARA_E2E_OWNER_TOKEN", "RUNTARA_TEST_PRIMARY_TOKEN"),
            "admin_token": _get("RUNTARA_E2E_ADMIN_TOKEN"),
            "member_token": _get("RUNTARA_E2E_MEMBER_TOKEN"),
            "viewer_token": _get("RUNTARA_E2E_VIEWER_TOKEN"),
            "other_tenant_token": _get("RUNTARA_E2E_OTHER_TENANT_TOKEN", "RUNTARA_TEST_SECOND_TOKEN"),
            "api_key_read_only": _get("RUNTARA_E2E_READONLY_KEY"),
            "api_key_read_write": _get("RUNTARA_E2E_READWRITE_KEY"),
            "origin": _get("RUNTARA_E2E_ORIGIN", "RUNTARA_TEST_ORIGIN", default="http://localhost:3000"),
            "pg_host": _get("RUNTARA_E2E_PG_HOST", default="127.0.0.1"),
            "pg_port": int(_get("RUNTARA_E2E_PG_PORT", default="5432") or "5432"),
            "valkey_host": _get("RUNTARA_E2E_VALKEY_HOST", default="127.0.0.1"),
            "valkey_port": int(_get("RUNTARA_E2E_VALKEY_PORT", default="6379") or "6379"),
            "request_timeout": float(_get("RUNTARA_E2E_REQUEST_TIMEOUT", "RUNTARA_REQUEST_TIMEOUT", default="30.0") or "30.0"),
            "sse_timeout": float(_get("RUNTARA_E2E_SSE_TIMEOUT", "RUNTARA_SSE_TIMEOUT", default="10.0") or "10.0"),
            "openapi_path": _get("RUNTARA_E2E_OPENAPI_PATH", default="/api/runtime/openapi/docs.json"),
        }
        kwargs.update({k: v for k, v in overrides.items() if v is not None})
        return cls(**kwargs)  # type: ignore[arg-type]


ContractConfig = HarnessConfig

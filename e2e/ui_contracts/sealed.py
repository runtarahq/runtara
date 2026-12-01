"""Sealed connection helper wrapping `e2e/sealed_connection.py`."""

from __future__ import annotations

import copy
import json
import sys
from pathlib import Path
from typing import Any

from ui_contracts.client import ApiClient, ApiResult

_E2E_DIR = str(Path(__file__).resolve().parent.parent)
if _E2E_DIR not in sys.path:
    sys.path.insert(0, _E2E_DIR)

import sealed_connection  # noqa: E402


class SealedConnectionHelper:
    """Thin adapter around `e2e/sealed_connection.py` returning `ApiResult`.

    Note: `create()` and `update()` delegate to `e2e/sealed_connection.py:save()`,
    which returns `(status, body_text)` without response headers, so the returned
    `ApiResult` has `headers={}` and `live_cursor=None`. By contrast, `offer_only()`
    uses `ApiClient` directly and preserves response headers and `Live-Cursor`.
    """

    def __init__(self, api_client: ApiClient, tenant_prefix: bool = True) -> None:
        self.api_client = api_client
        self.tenant_prefix = tenant_prefix

    def _make_api(self) -> sealed_connection.Api:
        merged: dict[str, tuple[str, str]] = {}
        for name, value in self.api_client.default_headers.items():
            merged[name.lower()] = (name, value)
        if self.api_client.token and "authorization" not in merged:
            merged["authorization"] = ("Authorization", f"Bearer {self.api_client.token}")
        if self.api_client.origin and "origin" not in merged:
            merged["origin"] = ("Origin", self.api_client.origin)
        headers = [f"{name}: {value}" for name, value in merged.values()]
        return sealed_connection.Api(
            base=self.api_client.runtime_base(tenant_prefix=self.tenant_prefix),
            headers=headers,
            timeout=self.api_client.timeout,
        )

    @staticmethod
    def _wrap_result(status: int, body_text: str) -> ApiResult:
        raw = body_text.encode("utf-8")
        parsed: Any | None = None
        if body_text:
            try:
                parsed = json.loads(body_text)
            except json.JSONDecodeError:
                parsed = None
        return ApiResult(
            status=status,
            headers={},
            raw_body=raw,
            json_body=parsed,
            live_cursor=None,
        )

    def create(self, request_dict: dict[str, Any]) -> ApiResult:
        """Create a connection via `POST /connections/offer` + `seal-sealer` + `POST /connections`.

        Delegates to `sealed_connection.save()`, so returned `ApiResult` has
        `headers={}` and `live_cursor=None`.
        """
        payload = copy.deepcopy(request_dict)
        status, body_text = sealed_connection.save(self._make_api(), payload)
        return self._wrap_result(status, body_text)

    def update(self, connection_id: str, patch_dict: dict[str, Any]) -> ApiResult:
        """Update an existing connection via `POST /connections/{id}/offer` + `seal-sealer` + `PUT`.

        Delegates to `sealed_connection.save()`, so returned `ApiResult` has
        `headers={}` and `live_cursor=None`.
        """
        payload = copy.deepcopy(patch_dict)
        status, body_text = sealed_connection.save(self._make_api(), payload, update=connection_id)
        return self._wrap_result(status, body_text)

    def offer_only(
        self,
        request_dict: dict[str, Any],
        *,
        enter_secrets: bool = False,
    ) -> ApiResult:
        """Send `POST /connections/offer` directly via `ApiClient` (preserving response headers and `Live-Cursor`)."""
        payload = copy.deepcopy(request_dict)
        if (
            enter_secrets
            and isinstance(payload.get("connectionParameters"), dict)
            and payload.get("integrationId")
        ):
            api = self._make_api()
            secret, trimmed = sealed_connection.secret_fields(api, str(payload["integrationId"]))
            _, beside = sealed_connection.enter(
                str(payload["integrationId"]),
                secret,
                payload["connectionParameters"],
                trimmed,
            )
            payload["connectionParameters"].update(beside)
        path = self.api_client.runtime_path("/connections/offer", tenant_prefix=self.tenant_prefix)
        return self.api_client.post(path, json_body=payload)

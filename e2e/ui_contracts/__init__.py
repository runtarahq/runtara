"""Opaque-box HTTP/CORS/SSE contract test harness for `runtara-server`."""

from __future__ import annotations

import importlib
from typing import Any

__all__ = [
    "ApiClient",
    "ApiResponseWrapper",
    "ApiResult",
    "ContractConfig",
    "HarnessConfig",
    "SealedConnectionHelper",
    "SseClient",
    "SseEvent",
    "SseParser",
    "TestCase",
    "TestContext",
    "discover_tests",
    "test",
]

_EXPORTS = {
    "ApiClient": ("ui_contracts.client", "ApiClient"),
    "ApiResponseWrapper": ("ui_contracts.client", "ApiResponseWrapper"),
    "ApiResult": ("ui_contracts.client", "ApiResult"),
    "ContractConfig": ("ui_contracts.config", "ContractConfig"),
    "HarnessConfig": ("ui_contracts.config", "HarnessConfig"),
    "SealedConnectionHelper": ("ui_contracts.sealed", "SealedConnectionHelper"),
    "SseClient": ("ui_contracts.sse", "SseClient"),
    "SseEvent": ("ui_contracts.sse", "SseEvent"),
    "SseParser": ("ui_contracts.sse", "SseParser"),
    "TestCase": ("ui_contracts.runner", "TestCase"),
    "TestContext": ("ui_contracts.runner", "TestContext"),
    "discover_tests": ("ui_contracts.runner", "discover_tests"),
    "test": ("ui_contracts.runner", "test"),
}


def __getattr__(name: str) -> Any:
    if name in _EXPORTS:
        mod_name, attr_name = _EXPORTS[name]
        mod = importlib.import_module(mod_name)
        return getattr(mod, attr_name)
    raise AttributeError(f"module {__name__!r} has no attribute {name!r}")

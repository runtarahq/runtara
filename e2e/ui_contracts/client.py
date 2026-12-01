"""HTTP client, response wrapper, CORS helpers, and contract assertions (stdlib only)."""

from __future__ import annotations

import http.client
import json
import re
import urllib.parse
from dataclasses import dataclass, field
from typing import Any, Iterable

_LIVE_CURSOR_RE = re.compile(r"^[0-9]{12}$")


def _is_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def _split_header_tokens(value: str | None) -> set[str]:
    if not value:
        return set()
    return {part.strip().lower() for part in value.split(",") if part.strip()}


@dataclass
class ApiResult:
    """Captured HTTP response with case-insensitive headers and contract assertions."""

    status: int
    headers: dict[str, str]
    raw_body: bytes
    json_body: Any | None = None
    live_cursor: str | None = None
    _headers_lower: dict[str, str] = field(init=False, repr=False)

    def __post_init__(self) -> None:
        self._headers_lower = {k.lower(): v for k, v in self.headers.items()}
        if self.live_cursor is None:
            self.live_cursor = self._headers_lower.get("live-cursor")

    @property
    def headers_lower(self) -> dict[str, str]:
        """Return headers keyed by lowercase header name."""
        return dict(self._headers_lower)

    @property
    def text(self) -> str:
        """Decode raw body as UTF-8."""
        return self.raw_body.decode("utf-8", errors="replace")

    def header(self, name: str, default: str | None = None) -> str | None:
        """Case-insensitive HTTP header lookup."""
        return self._headers_lower.get(name.lower(), default)

    def assert_status(self, expected: int | Iterable[int]) -> "ApiResult":
        """Assert HTTP status equals `expected` (int or iterable of ints)."""
        if isinstance(expected, int):
            allowed = (expected,)
        else:
            allowed = tuple(expected)
        if self.status not in allowed:
            preview = self.text[:400]
            raise AssertionError(
                f"Expected HTTP status in {allowed}, got {self.status}. Body: {preview}"
            )
        return self

    def assert_envelope_ok(self, expected_status: int | Iterable[int] | None = None) -> Any:
        """Assert 2xx status and `{success: true, data: ...}` envelope, returning `data`."""
        if expected_status is not None:
            self.assert_status(expected_status)
        elif not (200 <= self.status < 300):
            raise AssertionError(
                f"Expected 2xx HTTP status, got {self.status}. Body: {self.text[:400]}"
            )
        if not isinstance(self.json_body, dict):
            raise AssertionError(
                f"Expected JSON object envelope, got {type(self.json_body).__name__}: {self.text[:300]}"
            )
        if self.json_body.get("success") is not True:
            raise AssertionError(
                f"Expected envelope success=True, got {self.json_body!r}"
            )
        if "data" not in self.json_body:
            raise AssertionError(
                f"Expected envelope 'data' key, got keys {list(self.json_body.keys())}"
            )
        return self.json_body["data"]

    def assert_error_shape(
        self,
        expected_status: int | Iterable[int],
        expected_code: str | None = None,
        enveloped: bool = True,
        check_both_error_and_code: bool = True,
    ) -> dict[str, Any]:
        """Assert HTTP error status, machine `error`+`code` parity, and non-empty `message`."""
        self.assert_status(expected_status)
        if not isinstance(self.json_body, dict):
            raise AssertionError(
                f"Expected JSON error object, got {type(self.json_body).__name__}: {self.text[:300]}"
            )
        body = self.json_body
        if enveloped and body.get("success") is not False:
            raise AssertionError(f"Expected success=False on enveloped error, got {body!r}")

        err_val = body.get("error")
        code_val = body.get("code")

        if check_both_error_and_code:
            if not isinstance(err_val, str) or not err_val.strip():
                raise AssertionError(f"Expected non-empty string 'error' in error body: {body!r}")
            if not isinstance(code_val, str) or not code_val.strip():
                raise AssertionError(f"Expected non-empty string 'code' in error body: {body!r}")
            if err_val != code_val:
                raise AssertionError(
                    f"Expected 'error' ({err_val!r}) to equal 'code' ({code_val!r}) in {body!r}"
                )
            if expected_code is not None and code_val != expected_code:
                raise AssertionError(
                    f"Expected error/code={expected_code!r}, got {code_val!r} in {body!r}"
                )
        else:
            machine = code_val if isinstance(code_val, str) and code_val.strip() else err_val
            if not isinstance(machine, str) or not machine.strip():
                raise AssertionError(f"Expected non-empty 'code' or 'error' in error body: {body!r}")
            if expected_code is not None and machine != expected_code:
                raise AssertionError(
                    f"Expected error/code={expected_code!r}, got {machine!r} in {body!r}"
                )

        msg = body.get("message")
        if not isinstance(msg, str) or not msg.strip():
            raise AssertionError(f"Expected non-empty string 'message' in error body: {body!r}")
        return body

    def assert_page_shape(
        self,
        max_size: int = 200,
        check_status: bool = True,
    ) -> dict[str, Any]:
        """Assert `Page<T>` contract fields and numeric/boolean invariants."""
        if check_status and not (200 <= self.status < 300):
            raise AssertionError(
                f"Expected 2xx HTTP status for Page response, got {self.status}. Body: {self.text[:400]}"
            )
        if (
            isinstance(self.json_body, dict)
            and self.json_body.get("success") is True
            and "data" in self.json_body
        ):
            page = self.json_body["data"]
        else:
            page = self.json_body

        if not isinstance(page, dict):
            raise AssertionError(f"Expected Page dict, got {type(page).__name__}: {page!r}")

        required = (
            "content",
            "number",
            "size",
            "totalElements",
            "totalPages",
            "first",
            "last",
            "numberOfElements",
        )
        missing = [k for k in required if k not in page]
        if missing:
            raise AssertionError(f"Page object missing keys {missing}: {list(page.keys())}")

        content = page["content"]
        number = page["number"]
        size = page["size"]
        total_elements = page["totalElements"]
        total_pages = page["totalPages"]
        first = page["first"]
        last = page["last"]
        number_of_elements = page["numberOfElements"]

        if not isinstance(content, list):
            raise AssertionError(f"Page.content must be list, got {type(content).__name__}")
        if not _is_int(number) or number < 0:
            raise AssertionError(f"Page.number must be int >= 0, got {number!r}")
        if not _is_int(size) or not (0 < size <= max_size):
            raise AssertionError(f"Page.size must be int in 1..={max_size}, got {size!r}")
        if not _is_int(total_elements) or total_elements < 0:
            raise AssertionError(f"Page.totalElements must be int >= 0, got {total_elements!r}")
        if not _is_int(total_pages) or total_pages < 0:
            raise AssertionError(f"Page.totalPages must be int >= 0, got {total_pages!r}")
        if not isinstance(first, bool):
            raise AssertionError(f"Page.first must be bool, got {first!r}")
        if not isinstance(last, bool):
            raise AssertionError(f"Page.last must be bool, got {last!r}")
        if not _is_int(number_of_elements) or number_of_elements != len(content):
            raise AssertionError(
                f"Page.numberOfElements ({number_of_elements!r}) must equal len(content) ({len(content)})"
            )
        if number_of_elements > size:
            raise AssertionError(
                f"Page.numberOfElements ({number_of_elements}) exceeds Page.size ({size})"
            )
        if number_of_elements > total_elements:
            raise AssertionError(
                f"Page.numberOfElements ({number_of_elements}) exceeds Page.totalElements ({total_elements})"
            )
        return page

    def assert_live_cursor(self, previous_cursor: str | None = None) -> str:
        """Assert `Live-Cursor` header is a 12-digit zero-padded string and monotonic."""
        cursor = self.live_cursor
        if not isinstance(cursor, str) or not _LIVE_CURSOR_RE.fullmatch(cursor):
            raise AssertionError(
                f"Expected 12-digit Live-Cursor header (^[0-9]{{12}}$), got {cursor!r}"
            )
        if previous_cursor is not None:
            if not _LIVE_CURSOR_RE.fullmatch(previous_cursor):
                raise ValueError(f"previous_cursor must match ^[0-9]{{12}}$, got {previous_cursor!r}")
            if cursor < previous_cursor:
                raise AssertionError(
                    f"Expected Live-Cursor {cursor!r} >= previous {previous_cursor!r}"
                )
        return cursor

    def assert_cors_preflight(
        self,
        expected_origin: str | None = None,
        require_allow_headers: Iterable[str] = ("last-event-id",),
        require_methods: Iterable[str] = ("GET", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"),
    ) -> "ApiResult":
        """Assert CORS preflight `OPTIONS` response headers."""
        if expected_origin is not None:
            actual_origin = self.header("access-control-allow-origin")
            if actual_origin != expected_origin:
                raise AssertionError(
                    f"Expected Access-Control-Allow-Origin={expected_origin!r}, got {actual_origin!r}"
                )
        allow_headers = _split_header_tokens(self.header("access-control-allow-headers"))
        missing_headers = [h for h in require_allow_headers if h.lower() not in allow_headers]
        if missing_headers:
            raise AssertionError(
                f"Access-Control-Allow-Headers missing {missing_headers}; got {sorted(allow_headers)}"
            )
        allow_methods = _split_header_tokens(self.header("access-control-allow-methods"))
        missing_methods = [m for m in require_methods if m.lower() not in allow_methods]
        if missing_methods:
            raise AssertionError(
                f"Access-Control-Allow-Methods missing {missing_methods}; got {sorted(allow_methods)}"
            )
        return self

    def assert_cors_exposed(
        self,
        expected_origin: str | None = None,
        require_expose_headers: Iterable[str] = ("live-cursor",),
    ) -> "ApiResult":
        """Assert CORS actual response `Access-Control-Expose-Headers` and origin."""
        if expected_origin is not None:
            actual_origin = self.header("access-control-allow-origin")
            if actual_origin != expected_origin:
                raise AssertionError(
                    f"Expected Access-Control-Allow-Origin={expected_origin!r}, got {actual_origin!r}"
                )
        expose_headers = _split_header_tokens(self.header("access-control-expose-headers"))
        missing = [h for h in require_expose_headers if h.lower() not in expose_headers]
        if missing:
            raise AssertionError(
                f"Access-Control-Expose-Headers missing {missing}; got {sorted(expose_headers)}"
            )
        return self


ApiResponseWrapper = ApiResult


class ApiClient:
    """Stdlib HTTP client for `runtara-server` API contract testing."""

    def __init__(
        self,
        base_url: str,
        tenant_id: str,
        token: str | None = None,
        default_headers: dict[str, str] | None = None,
        timeout: float = 30.0,
        origin: str | None = None,
    ) -> None:
        self.base_url = base_url.rstrip("/")
        self.tenant_id = tenant_id
        self.token = token
        self.default_headers = dict(default_headers or {})
        self.timeout = timeout
        self.origin = origin
        parsed = urllib.parse.urlsplit(self.base_url)
        if parsed.scheme not in ("http", "https") or not parsed.netloc:
            raise ValueError(f"Invalid base_url: {base_url!r}")
        self._scheme = parsed.scheme
        self._host = parsed.hostname or "127.0.0.1"
        self._port = parsed.port or (443 if self._scheme == "https" else 80)
        self._base_path = parsed.path.rstrip("/")

    def with_token(self, token: str | None, tenant_id: str | None = None) -> "ApiClient":
        """Return a clone of this client with a different bearer token and/or tenant."""
        return ApiClient(
            base_url=self.base_url,
            tenant_id=tenant_id if tenant_id is not None else self.tenant_id,
            token=token,
            default_headers=self.default_headers,
            timeout=self.timeout,
            origin=self.origin,
        )

    @staticmethod
    def _normalize_subpath(subpath: str) -> str:
        if not subpath or subpath == "/":
            return ""
        return subpath if subpath.startswith("/") else "/" + subpath

    def runtime_path(self, subpath: str, tenant_prefix: bool = True) -> str:
        """Build `/api/runtime/{tenant}/...` or `/api/runtime/...`."""
        tail = self._normalize_subpath(subpath)
        if tenant_prefix:
            return f"/api/runtime/{urllib.parse.quote(self.tenant_id, safe='')}{tail}"
        return f"/api/runtime{tail}"

    def onboarding_path(self, subpath: str, tenant_prefix: bool = True) -> str:
        """Build `/api/onboarding/{tenant}/...` or `/api/onboarding/...`."""
        tail = self._normalize_subpath(subpath)
        if tenant_prefix:
            return f"/api/onboarding/{urllib.parse.quote(self.tenant_id, safe='')}{tail}"
        return f"/api/onboarding{tail}"

    def live_path(self, subpath: str, tenant_prefix: bool = True) -> str:
        """Build `/api/live/{tenant}/...` or `/api/live/...`."""
        tail = self._normalize_subpath(subpath)
        if tenant_prefix:
            return f"/api/live/{urllib.parse.quote(self.tenant_id, safe='')}{tail}"
        return f"/api/live{tail}"

    def mcp_path(self, subpath: str = "", tenant_prefix: bool = True) -> str:
        """Build `/mcp/{tenant}...` or `/mcp...`."""
        tail = self._normalize_subpath(subpath)
        if tenant_prefix:
            return f"/mcp/{urllib.parse.quote(self.tenant_id, safe='')}{tail}"
        return f"/mcp{tail}" if tail else "/mcp"

    def raw_path(self, path: str) -> str:
        """Normalize a non-tenant path (`/health`, `/api/runtime/me/tenants`, etc.)."""
        return path if path.startswith("/") else "/" + path

    def runtime_base(self, tenant_prefix: bool = True) -> str:
        """Return full URL base for `/api/runtime` (useful for `sealed_connection.py`)."""
        return f"{self.base_url}{self.runtime_path('', tenant_prefix=tenant_prefix)}"

    def _build_target(self, path: str, query: dict[str, Any] | None = None) -> str:
        normalized = path if path.startswith("/") else "/" + path
        full_path = f"{self._base_path}{normalized}"
        if not query:
            return full_path
        pairs: list[tuple[str, str]] = []
        for k, v in query.items():
            if v is None:
                continue
            if isinstance(v, bool):
                pairs.append((k, "true" if v else "false"))
            elif isinstance(v, (list, tuple)):
                for item in v:
                    if item is not None:
                        pairs.append((k, str(item)))
            else:
                pairs.append((k, str(v)))
        if not pairs:
            return full_path
        sep = "&" if "?" in full_path else "?"
        return f"{full_path}{sep}{urllib.parse.urlencode(pairs)}"

    @staticmethod
    def _merge_headers_ci(
        target: dict[str, str],
        incoming: dict[str, str] | None,
    ) -> None:
        if not incoming:
            return
        lower_to_key = {k.lower(): k for k in target}
        for key, value in incoming.items():
            existing = lower_to_key.get(key.lower())
            if existing is not None and existing != key:
                del target[existing]
            target[key] = value
            lower_to_key[key.lower()] = key

    def request(
        self,
        method: str,
        path: str,
        *,
        query: dict[str, Any] | None = None,
        json_body: Any | None = None,
        raw_body: bytes | str | None = None,
        headers: dict[str, str] | None = None,
        timeout: float | None = None,
        include_auth: bool = True,
    ) -> ApiResult:
        """Execute an HTTP request and return an `ApiResult`."""
        target = self._build_target(path, query=query)
        req_headers: dict[str, str] = {}
        self._merge_headers_ci(req_headers, self.default_headers)
        self._merge_headers_ci(req_headers, headers)
        if include_auth and self.token and not any(
            k.lower() == "authorization" for k in req_headers
        ):
            req_headers["Authorization"] = f"Bearer {self.token}"

        payload: bytes | None = None
        if json_body is not None and raw_body is not None:
            raise ValueError("Provide at most one of json_body or raw_body")
        if json_body is not None:
            payload = json.dumps(json_body).encode("utf-8")
            if not any(k.lower() == "content-type" for k in req_headers):
                req_headers["Content-Type"] = "application/json"
        elif raw_body is not None:
            payload = raw_body.encode("utf-8") if isinstance(raw_body, str) else raw_body

        conn_cls = (
            http.client.HTTPSConnection
            if self._scheme == "https"
            else http.client.HTTPConnection
        )
        req_timeout = timeout if timeout is not None else self.timeout
        conn = conn_cls(self._host, self._port, timeout=req_timeout)
        try:
            conn.request(method.upper(), target, body=payload, headers=req_headers)
            resp = conn.getresponse()
            body_bytes = resp.read()
            resp_headers: dict[str, str] = {}
            for key in resp.headers.keys():
                if key.lower() not in {k.lower() for k in resp_headers}:
                    values = resp.headers.get_all(key) or []
                    resp_headers[key] = ", ".join(values)
            parsed_json: Any | None = None
            if body_bytes:
                try:
                    parsed_json = json.loads(body_bytes.decode("utf-8"))
                except (UnicodeDecodeError, json.JSONDecodeError):
                    parsed_json = None
            return ApiResult(
                status=resp.status,
                headers=resp_headers,
                raw_body=body_bytes,
                json_body=parsed_json,
            )
        finally:
            conn.close()

    def get(
        self,
        path: str,
        *,
        query: dict[str, Any] | None = None,
        headers: dict[str, str] | None = None,
        timeout: float | None = None,
        include_auth: bool = True,
    ) -> ApiResult:
        return self.request(
            "GET", path, query=query, headers=headers, timeout=timeout, include_auth=include_auth
        )

    def post(
        self,
        path: str,
        *,
        json_body: Any | None = None,
        raw_body: bytes | str | None = None,
        query: dict[str, Any] | None = None,
        headers: dict[str, str] | None = None,
        timeout: float | None = None,
        include_auth: bool = True,
    ) -> ApiResult:
        return self.request(
            "POST",
            path,
            query=query,
            json_body=json_body,
            raw_body=raw_body,
            headers=headers,
            timeout=timeout,
            include_auth=include_auth,
        )

    def put(
        self,
        path: str,
        *,
        json_body: Any | None = None,
        raw_body: bytes | str | None = None,
        query: dict[str, Any] | None = None,
        headers: dict[str, str] | None = None,
        timeout: float | None = None,
        include_auth: bool = True,
    ) -> ApiResult:
        return self.request(
            "PUT",
            path,
            query=query,
            json_body=json_body,
            raw_body=raw_body,
            headers=headers,
            timeout=timeout,
            include_auth=include_auth,
        )

    def patch(
        self,
        path: str,
        *,
        json_body: Any | None = None,
        raw_body: bytes | str | None = None,
        query: dict[str, Any] | None = None,
        headers: dict[str, str] | None = None,
        timeout: float | None = None,
        include_auth: bool = True,
    ) -> ApiResult:
        return self.request(
            "PATCH",
            path,
            query=query,
            json_body=json_body,
            raw_body=raw_body,
            headers=headers,
            timeout=timeout,
            include_auth=include_auth,
        )

    def delete(
        self,
        path: str,
        *,
        query: dict[str, Any] | None = None,
        headers: dict[str, str] | None = None,
        timeout: float | None = None,
        include_auth: bool = True,
    ) -> ApiResult:
        return self.request(
            "DELETE", path, query=query, headers=headers, timeout=timeout, include_auth=include_auth
        )

    def options_cors(
        self,
        path: str,
        *,
        method: str = "GET",
        request_headers: Iterable[str] | str | None = None,
        origin: str | None = None,
    ) -> ApiResult:
        """Send a CORS preflight `OPTIONS` request without auth headers."""
        req_origin = origin or self.origin or "http://localhost:3000"
        cors_headers = {
            "Origin": req_origin,
            "Access-Control-Request-Method": method.upper(),
        }
        if request_headers is not None:
            if isinstance(request_headers, str):
                cors_headers["Access-Control-Request-Headers"] = request_headers
            else:
                cors_headers["Access-Control-Request-Headers"] = ", ".join(request_headers)
        return self.request("OPTIONS", path, headers=cors_headers, include_auth=False)

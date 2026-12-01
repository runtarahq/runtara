"""Comprehensive offline unit tests for `e2e.ui_contracts` helpers (stdlib `unittest`)."""

from __future__ import annotations

import email.parser
import http.client
import io
import json
import tempfile
import unittest
import xml.etree.ElementTree as ET
from pathlib import Path
from unittest import mock

from ui_contracts import sealed as sealed_mod
from ui_contracts.client import ApiClient, ApiResponseWrapper, ApiResult
from ui_contracts.config import ContractConfig, HarnessConfig
from ui_contracts.runner import (
    TestCase,
    TestContext,
    clear_registry,
    discover_tests,
    filter_tests,
    format_test_list,
    get_registry,
    run_tests,
    test,
    write_junit_xml,
)
from ui_contracts.sealed import SealedConnectionHelper
from ui_contracts.sse import SseClient, SseParser


class ApiResultAssertionTests(unittest.TestCase):
    def test_alias_and_case_insensitive_headers(self) -> None:
        self.assertIs(ApiResponseWrapper, ApiResult)
        res = ApiResult(
            status=200,
            headers={
                "Live-Cursor": "000000000042",
                "Access-Control-Expose-Headers": "content-length, live-cursor",
                "X-Custom": "abc",
            },
            raw_body=b'{"success":true,"data":{"ok":1}}',
            json_body={"success": True, "data": {"ok": 1}},
        )
        self.assertEqual(res.live_cursor, "000000000042")
        self.assertEqual(res.header("LIVE-CURSOR"), "000000000042")
        self.assertEqual(res.header("x-custom"), "abc")
        self.assertIsNone(res.header("missing"))
        self.assertEqual(res.header("missing", "fallback"), "fallback")
        self.assertEqual(res.headers_lower["x-custom"], "abc")

    def test_assert_status_and_envelope_ok(self) -> None:
        res = ApiResult(
            status=201,
            headers={},
            raw_body=b'{"success":true,"data":{"id":"sp_1"}}',
            json_body={"success": True, "data": {"id": "sp_1"}},
        )
        self.assertIs(res.assert_status(201), res)
        self.assertIs(res.assert_status((200, 201)), res)
        self.assertEqual(res.assert_envelope_ok(201), {"id": "sp_1"})

        with self.assertRaises(AssertionError):
            res.assert_status(200)

        bad_env = ApiResult(
            status=200,
            headers={},
            raw_body=b'{"success":false,"data":{}}',
            json_body={"success": False, "data": {}},
        )
        with self.assertRaises(AssertionError):
            bad_env.assert_envelope_ok()

        missing_data = ApiResult(
            status=200,
            headers={},
            raw_body=b'{"success":true}',
            json_body={"success": True},
        )
        with self.assertRaises(AssertionError):
            missing_data.assert_envelope_ok()

    def test_assert_error_shape_positive_and_negative(self) -> None:
        ok_err = ApiResult(
            status=409,
            headers={},
            raw_body=b"{}",
            json_body={
                "success": False,
                "error": "INPUT_ALREADY_ANSWERED",
                "code": "INPUT_ALREADY_ANSWERED",
                "message": "Decision was already answered.",
            },
        )
        body = ok_err.assert_error_shape(409, "INPUT_ALREADY_ANSWERED", enveloped=True)
        self.assertEqual(body["code"], "INPUT_ALREADY_ANSWERED")

        # Auto-matching when expected_code=None requires error == code
        ok_err.assert_error_shape(409)

        # Plain error (enveloped=False)
        plain_err = ApiResult(
            status=422,
            headers={},
            raw_body=b"{}",
            json_body={
                "error": "invalid_title",
                "code": "invalid_title",
                "message": "Title must be 1..=60 characters.",
            },
        )
        plain_err.assert_error_shape(422, "invalid_title", enveloped=False)

        # Missing `error` fails strict dual check
        missing_error = ApiResult(
            status=409,
            headers={},
            raw_body=b"{}",
            json_body={"success": False, "code": "not_live", "message": "Not live"},
        )
        with self.assertRaises(AssertionError):
            missing_error.assert_error_shape(409, "not_live")

        # Missing `code` fails strict dual check
        missing_code = ApiResult(
            status=409,
            headers={},
            raw_body=b"{}",
            json_body={"success": False, "error": "not_live", "message": "Not live"},
        )
        with self.assertRaises(AssertionError):
            missing_code.assert_error_shape(409, "not_live")

        # Mismatched `error` != `code` fails
        mismatched = ApiResult(
            status=409,
            headers={},
            raw_body=b"{}",
            json_body={"success": False, "error": "not_live", "code": "other", "message": "x"},
        )
        with self.assertRaises(AssertionError):
            mismatched.assert_error_shape(409)

        # Missing/empty `message` fails
        empty_msg = ApiResult(
            status=400,
            headers={},
            raw_body=b"{}",
            json_body={"success": False, "error": "bad", "code": "bad", "message": "   "},
        )
        with self.assertRaises(AssertionError):
            empty_msg.assert_error_shape(400, "bad")

    def test_assert_page_shape_and_failures(self) -> None:
        enveloped_page = ApiResult(
            status=200,
            headers={},
            raw_body=b"{}",
            json_body={
                "success": True,
                "data": {
                    "content": [{"id": "1"}, {"id": "2"}],
                    "number": 0,
                    "size": 200,
                    "totalElements": 2,
                    "totalPages": 1,
                    "first": True,
                    "last": True,
                    "numberOfElements": 2,
                },
            },
        )
        page = enveloped_page.assert_page_shape(max_size=200)
        self.assertEqual(page["size"], 200)

        # Exceeding max_size fails
        over_max = ApiResult(
            status=200,
            headers={},
            raw_body=b"{}",
            json_body={
                "content": [],
                "number": 0,
                "size": 1000,
                "totalElements": 0,
                "totalPages": 0,
                "first": True,
                "last": True,
                "numberOfElements": 0,
            },
        )
        with self.assertRaises(AssertionError):
            over_max.assert_page_shape(max_size=200)

        # numberOfElements mismatch fails
        bad_count = ApiResult(
            status=200,
            headers={},
            raw_body=b"{}",
            json_body={
                "content": [{"id": "1"}],
                "number": 0,
                "size": 50,
                "totalElements": 1,
                "totalPages": 1,
                "first": True,
                "last": True,
                "numberOfElements": 0,
            },
        )
        with self.assertRaises(AssertionError):
            bad_count.assert_page_shape()

        # Boolean masquerading as int fails
        bool_size = ApiResult(
            status=200,
            headers={},
            raw_body=b"{}",
            json_body={
                "content": [],
                "number": 0,
                "size": True,
                "totalElements": 0,
                "totalPages": 0,
                "first": True,
                "last": True,
                "numberOfElements": 0,
            },
        )
        with self.assertRaises(AssertionError):
            bool_size.assert_page_shape()

        # numberOfElements > totalElements fails
        exceeds_total = ApiResult(
            status=200,
            headers={},
            raw_body=b"{}",
            json_body={
                "content": [{"id": "1"}, {"id": "2"}],
                "number": 0,
                "size": 50,
                "totalElements": 1,
                "totalPages": 1,
                "first": True,
                "last": True,
                "numberOfElements": 2,
            },
        )
        with self.assertRaises(AssertionError):
            exceeds_total.assert_page_shape()

        # Non-2xx status fails by default, passes only with check_status=False
        non_2xx_page = ApiResult(
            status=500,
            headers={},
            raw_body=b"{}",
            json_body={
                "content": [],
                "number": 0,
                "size": 50,
                "totalElements": 0,
                "totalPages": 0,
                "first": True,
                "last": True,
                "numberOfElements": 0,
            },
        )
        with self.assertRaises(AssertionError):
            non_2xx_page.assert_page_shape()
        non_2xx_page.assert_page_shape(check_status=False)

    def test_assert_live_cursor_format_and_monotonicity(self) -> None:
        r1 = ApiResult(status=200, headers={"Live-Cursor": "000000000007"}, raw_body=b"")
        r2 = ApiResult(status=200, headers={"live-cursor": "000000000012"}, raw_body=b"")
        c1 = r1.assert_live_cursor()
        self.assertEqual(c1, "000000000007")
        c2 = r2.assert_live_cursor(previous_cursor=c1)
        self.assertEqual(c2, "000000000012")
        # Equal cursor is valid (>=)
        r1.assert_live_cursor(previous_cursor=c1)

        # Regression fails
        with self.assertRaises(AssertionError):
            r1.assert_live_cursor(previous_cursor=c2)

        # Invalid widths/characters fail
        for bad in ("42", "00000000004a", "", None):
            headers = {"Live-Cursor": bad} if bad is not None else {}
            with self.assertRaises(AssertionError):
                ApiResult(status=200, headers=headers, raw_body=b"").assert_live_cursor()

    def test_cors_header_assertions(self) -> None:
        preflight = ApiResult(
            status=204,
            headers={
                "Access-Control-Allow-Origin": "http://localhost:3000",
                "Access-Control-Allow-Methods": "GET, POST, PUT, PATCH, DELETE, OPTIONS, HEAD",
                "Access-Control-Allow-Headers": "authorization, content-type, last-event-id",
            },
            raw_body=b"",
        )
        preflight.assert_cors_preflight(expected_origin="http://localhost:3000")

        missing_last_event_id = ApiResult(
            status=204,
            headers={
                "Access-Control-Allow-Origin": "http://localhost:3000",
                "Access-Control-Allow-Methods": "GET, POST, PUT, PATCH, DELETE, OPTIONS",
                "Access-Control-Allow-Headers": "authorization, content-type",
            },
            raw_body=b"",
        )
        with self.assertRaises(AssertionError):
            missing_last_event_id.assert_cors_preflight(expected_origin="http://localhost:3000")

        actual = ApiResult(
            status=200,
            headers={
                "Access-Control-Allow-Origin": "http://localhost:3000",
                "Access-Control-Expose-Headers": "content-length, content-type, live-cursor",
            },
            raw_body=b"",
        )
        actual.assert_cors_exposed(expected_origin="http://localhost:3000")

        missing_expose = ApiResult(
            status=200,
            headers={
                "Access-Control-Allow-Origin": "http://localhost:3000",
                "Access-Control-Expose-Headers": "content-length, content-type",
            },
            raw_body=b"",
        )
        with self.assertRaises(AssertionError):
            missing_expose.assert_cors_exposed(expected_origin="http://localhost:3000")


class ApiClientPathAndHttpTests(unittest.TestCase):
    def test_tenant_and_non_tenant_path_builders(self) -> None:
        client = ApiClient("http://127.0.0.1:7001", tenant_id="acme_1", token="rt_tok")
        self.assertEqual(client.runtime_path("/workflows"), "/api/runtime/acme_1/workflows")
        self.assertEqual(client.runtime_path("spaces/sp_1"), "/api/runtime/acme_1/spaces/sp_1")
        self.assertEqual(
            client.runtime_path("/me/tenants", tenant_prefix=False),
            "/api/runtime/me/tenants",
        )
        self.assertEqual(client.onboarding_path("/setup"), "/api/onboarding/acme_1/setup")
        self.assertEqual(
            client.onboarding_path("/setup", tenant_prefix=False),
            "/api/onboarding/setup",
        )
        self.assertEqual(client.live_path("/stream"), "/api/live/acme_1/stream")
        self.assertEqual(
            client.live_path("/clients/c1/topics", tenant_prefix=False),
            "/api/live/clients/c1/topics",
        )
        self.assertEqual(client.mcp_path(), "/mcp/acme_1")
        self.assertEqual(client.mcp_path("/sse"), "/mcp/acme_1/sse")
        self.assertEqual(client.mcp_path(tenant_prefix=False), "/mcp")
        self.assertEqual(client.raw_path("/health"), "/health")
        self.assertEqual(
            client.raw_path("/api/runtime/openapi/docs.json"),
            "/api/runtime/openapi/docs.json",
        )
        self.assertEqual(
            client._build_target("/api/runtime/acme_1/executions", {"view": "summary", "deep": True, "size": 50}),
            "/api/runtime/acme_1/executions?view=summary&deep=true&size=50",
        )

    def test_http_client_against_mock_connection(self) -> None:
        recorded: list[dict[str, object]] = []

        def _make_message(pairs: list[tuple[str, str]]) -> http.client.HTTPMessage:
            msg = http.client.HTTPMessage()
            for k, v in pairs:
                msg.add_header(k, v)
            return msg

        class FakeConn:
            def __init__(self, host: str, port: int, timeout: float | None = None) -> None:
                self.host = host
                self.port = port
                self.timeout = timeout
                self.sock = None

            def request(
                self,
                method: str,
                url: str,
                body: bytes | None = None,
                headers: dict[str, str] | None = None,
            ) -> None:
                recorded.append(
                    {
                        "method": method,
                        "path": url,
                        "body": body,
                        "headers": dict(headers or {}),
                    }
                )

            def getresponse(self) -> mock.MagicMock:
                last = recorded[-1]
                resp = mock.MagicMock()
                if last["method"] == "OPTIONS":
                    resp.status = 204
                    resp.headers = _make_message(
                        [
                            ("Access-Control-Allow-Origin", "http://localhost:3000"),
                            (
                                "Access-Control-Allow-Methods",
                                "GET, POST, PUT, PATCH, DELETE, OPTIONS",
                            ),
                            (
                                "Access-Control-Allow-Headers",
                                "authorization, content-type, last-event-id",
                            ),
                        ]
                    )
                    resp.read.return_value = b""
                else:
                    resp.status = 200
                    resp.headers = _make_message(
                        [
                            ("Content-Type", "application/json"),
                            ("Live-Cursor", "000000000099"),
                            ("Access-Control-Allow-Origin", "http://localhost:3000"),
                            ("Access-Control-Expose-Headers", "content-type"),
                            ("Access-Control-Expose-Headers", "live-cursor"),
                        ]
                    )
                    resp.read.return_value = json.dumps(
                        {"success": True, "data": {"ok": True}}
                    ).encode("utf-8")
                return resp

            def close(self) -> None:
                pass

        with mock.patch("http.client.HTTPConnection", side_effect=FakeConn):
            client = ApiClient(
                "http://127.0.0.1:7001",
                tenant_id="tenant_a",
                token="rt_secret_token",
                origin="http://localhost:3000",
            )
            opt = client.options_cors(
                client.live_path("/stream"),
                method="GET",
                request_headers=["Last-Event-ID", "Authorization"],
            )
            opt.assert_status(204).assert_cors_preflight(expected_origin="http://localhost:3000")

            res = client.get(
                client.runtime_path("/workspace"),
                headers={"Origin": "http://localhost:3000"},
            )
            data = res.assert_envelope_ok(200)
            self.assertEqual(data, {"ok": True})
            self.assertEqual(res.assert_live_cursor(), "000000000099")
            res.assert_cors_exposed(expected_origin="http://localhost:3000")
            self.assertEqual(recorded[0]["method"], "OPTIONS")
            self.assertNotIn("Authorization", recorded[0]["headers"])  # type: ignore[operator]
            self.assertEqual(recorded[1]["headers"]["Authorization"], "Bearer rt_secret_token")  # type: ignore[index]

    def test_http_client_header_dedup_and_zero_timeout(self) -> None:
        recorded_conns: list[dict[str, object]] = []

        class FakeConn:
            def __init__(self, host: str, port: int, timeout: float | None = None) -> None:
                self._timeout = timeout

            def request(
                self,
                method: str,
                url: str,
                body: bytes | None = None,
                headers: dict[str, str] | None = None,
            ) -> None:
                recorded_conns.append({"timeout": self._timeout, "headers": dict(headers or {})})

            def getresponse(self) -> mock.MagicMock:
                resp = mock.MagicMock()
                resp.status = 200
                resp.headers = http.client.HTTPMessage()
                resp.read.return_value = b"{}"
                return resp

            def close(self) -> None:
                pass

        with mock.patch("http.client.HTTPConnection", side_effect=FakeConn):
            # Lowercase default authorization must prevent duplicate Authorization header
            c1 = ApiClient(
                "http://127.0.0.1:7001",
                tenant_id="tenant_a",
                token="rt_tok",
                default_headers={"authorization": "Bearer custom_default", "X-Trace": "t1"},
            )
            c1.get("/health", timeout=0.0)
            self.assertEqual(recorded_conns[-1]["timeout"], 0.0)
            hdrs1 = recorded_conns[-1]["headers"]
            assert isinstance(hdrs1, dict)
            self.assertEqual(
                [k for k in hdrs1 if k.lower() == "authorization"],
                ["authorization"],
            )
            self.assertEqual(hdrs1["authorization"], "Bearer custom_default")
            self.assertEqual(hdrs1["X-Trace"], "t1")

            # Per-call lowercase authorization overrides Title-Case Authorization cleanly
            c2 = ApiClient(
                "http://127.0.0.1:7001",
                tenant_id="tenant_a",
                token="rt_tok",
                default_headers={"Authorization": "Bearer default_title"},
            )
            c2.get("/health", headers={"authorization": "Bearer per_call"})
            hdrs2 = recorded_conns[-1]["headers"]
            assert isinstance(hdrs2, dict)
            self.assertEqual(
                [k for k in hdrs2 if k.lower() == "authorization"],
                ["authorization"],
            )
            self.assertEqual(hdrs2["authorization"], "Bearer per_call")


class SseParserAndClientTests(unittest.TestCase):
    def test_sse_parser_framing_retry_ping_multiline_json(self) -> None:
        stream = (
            b"retry: 2000\n"
            b"\n"
            b": ping\n"
            b"\n"
            b"id: 000000000001\n"
            b"event: ready\n"
            b'data: {"cursor":"000000000001","type":"ready",\n'
            b'data: "data":{"clientId":"c1","resumed":false,"topics":[]}}\n'
            b"\n"
            b"id: 000000000002\n"
            b"event: run.changed\n"
            b'data: {"cursor":"000000000002","type":"run.changed"}\r\n'
            b"\r\n"
        )
        parser = SseParser(include_comments=True, include_retry_events=True)
        events = parser.feed_chunk(stream)

        self.assertEqual(parser.retry_ms, 2000)
        self.assertEqual(parser.comments, ["ping"])
        self.assertEqual(len(events), 4)

        self.assertEqual(events[0].event, ":retry")
        self.assertEqual(events[0].retry, 2000)
        self.assertEqual(events[1].event, ":comment")
        self.assertEqual(events[1].comment, "ping")

        ready = events[2]
        self.assertEqual(ready.id, "000000000001")
        self.assertEqual(ready.event, "ready")
        self.assertEqual(ready.json_data["data"]["clientId"], "c1")
        self.assertIn("\n", ready.raw_data)

        run_ev = events[3]
        self.assertEqual(run_ev.id, "000000000002")
        self.assertEqual(run_ev.event, "run.changed")
        self.assertEqual(run_ev.json_data["type"], "run.changed")

    def test_sse_parser_feed_chunk_split_boundaries(self) -> None:
        # (a) Partial JSON line split across two feed_chunk calls
        p1 = SseParser()
        self.assertEqual(p1.feed_chunk(b'id: 000000000001\nevent: workflow.changed\ndata: {"hello": '), [])
        evs1 = p1.feed_chunk(b'"world"}\n\n')
        self.assertEqual(len(evs1), 1)
        self.assertEqual(evs1[0].event, "workflow.changed")
        self.assertEqual(evs1[0].json_data, {"hello": "world"})

        # (b) CRLF (\r + \n) split across chunk boundary must not create a blank line
        p2 = SseParser()
        self.assertEqual(p2.feed_chunk(b"event: ready\r"), [])
        evs2 = p2.feed_chunk(b'\ndata: {"ok":true}\r\n\r\n')
        self.assertEqual(len(evs2), 1)
        self.assertEqual(evs2[0].event, "ready")
        self.assertEqual(evs2[0].json_data, {"ok": True})

        # (c) Multi-byte UTF-8 emoji (`🚀` = \xf0\x9f\x9a\x80) split mid-codepoint
        p3 = SseParser()
        self.assertEqual(p3.feed_chunk(b'data: {"emoji":"\xf0\x9f'), [])
        evs3 = p3.feed_chunk(b'\x9a\x80"}\n\n')
        self.assertEqual(len(evs3), 1)
        self.assertEqual(evs3[0].json_data, {"emoji": "🚀"})

    def test_sse_client_target_headers_and_stream_reading(self) -> None:
        recorded_requests: list[dict[str, object]] = []
        sse_payload = (
            b"retry: 2000\n\n"
            b": ping\n\n"
            b'id: 000000000005\nevent: ready\ndata: {"type":"ready","data":{"resumed":true}}\n\n'
            b'id: 000000000006\nevent: workflow.changed\ndata: {"type":"workflow.changed","data":{"id":"wf_1"}}\n\n'
        )

        class FakeSseConn:
            def __init__(self, host: str, port: int, timeout: float | None = None) -> None:
                self.sock = mock.MagicMock()
                self.closed = False

            def request(
                self,
                method: str,
                url: str,
                headers: dict[str, str] | None = None,
            ) -> None:
                recorded_requests.append(
                    {
                        "method": method,
                        "path": url,
                        "headers": {k.lower(): v for k, v in (headers or {}).items()},
                    }
                )

            def getresponse(self) -> mock.MagicMock:
                msg = http.client.HTTPMessage()
                msg.add_header("Content-Type", "text/event-stream")
                msg.add_header("Cache-Control", "no-cache")
                msg.add_header("Live-Cursor", "000000000005")
                resp = mock.MagicMock()
                resp.status = 200
                resp.headers = msg
                resp.readline = io.BytesIO(sse_payload).readline
                return resp

            def close(self) -> None:
                self.closed = True

        with mock.patch("http.client.HTTPConnection", side_effect=FakeSseConn):
            with SseClient(
                "http://127.0.0.1:7001",
                tenant_id="acme",
                client_id="client_1",
                token="rt_tok",
                origin="http://localhost:3000",
                last_event_id="000000000003",
                last_event_id_query="000000000001",
                timeout=3.0,
            ) as sse:
                self.assertEqual(sse.status, 200)
                self.assertEqual(sse.header("live-cursor"), "000000000005")
                ready = sse.read_until_ready(timeout=2.0)
                self.assertEqual(ready.id, "000000000005")
                self.assertTrue(ready.json_data["data"]["resumed"])
                self.assertEqual(sse.retry_ms, 2000)
                self.assertEqual(sse.comments, ["ping"])

                ev = sse.wait_for_event(lambda e: e.event == "workflow.changed", timeout=2.0)
                self.assertEqual(ev.json_data["data"]["id"], "wf_1")

            req = recorded_requests[0]
            self.assertEqual(
                req["path"],
                "/api/live/acme/stream?clientId=client_1&lastEventId=000000000001",
            )
            self.assertEqual(req["headers"]["last-event-id"], "000000000003")  # type: ignore[index]
            self.assertEqual(req["headers"]["authorization"], "Bearer rt_tok")  # type: ignore[index]

    def test_sse_client_real_chunked_http_response(self) -> None:
        def _chunk(payload: bytes) -> bytes:
            return f"{len(payload):x}\r\n".encode("ascii") + payload + b"\r\n"

        # Intentionally split frames across multiple HTTP/1.1 chunks as hyper/Axum does
        raw_http = (
            b"HTTP/1.1 200 OK\r\n"
            b"Content-Type: text/event-stream\r\n"
            b"Cache-Control: no-cache\r\n"
            b"Live-Cursor: 000000000010\r\n"
            b"Transfer-Encoding: chunked\r\n"
            b"\r\n"
            + _chunk(b"retry: 2000\n")
            + _chunk(b"\n")
            + _chunk(b": ping\n\n")
            + _chunk(b"id: 000000000010\nevent: ready\n")
            + _chunk(b'data: {"type":"ready","data":{"resumed":false}}\n\n')
            + _chunk(b'id: 000000000011\nevent: workflow.changed\n')
            + _chunk(b'data: {"type":"workflow.changed","data":{"id":"wf_chunked"}}\n\n')
            + b"0\r\n\r\n"
        )

        class FakeSocket:
            def __init__(self, data: bytes) -> None:
                self._buf = io.BufferedReader(io.BytesIO(data))
                self.timeout: float | None = None

            def makefile(self, mode: str, buffering: int = -1) -> io.BufferedReader:
                return self._buf

            def settimeout(self, timeout: float | None) -> None:
                self.timeout = timeout

            def close(self) -> None:
                self._buf.close()

        class ChunkedFakeConn:
            def __init__(self, host: str, port: int, timeout: float | None = None) -> None:
                self.sock = FakeSocket(raw_http)

            def request(
                self,
                method: str,
                url: str,
                headers: dict[str, str] | None = None,
            ) -> None:
                pass

            def getresponse(self) -> http.client.HTTPResponse:
                resp = http.client.HTTPResponse(self.sock)  # type: ignore[arg-type]
                resp.begin()
                return resp

            def close(self) -> None:
                self.sock.close()

        with mock.patch("http.client.HTTPConnection", side_effect=ChunkedFakeConn):
            with SseClient("http://127.0.0.1:7001", tenant_id="acme", timeout=2.0) as sse:
                self.assertEqual(sse.status, 200)
                self.assertEqual(sse.header("live-cursor"), "000000000010")
                ready = sse.read_until_ready(timeout=2.0)
                self.assertEqual(ready.id, "000000000010")
                self.assertEqual(ready.event, "ready")
                self.assertEqual(ready.json_data, {"type": "ready", "data": {"resumed": False}})
                self.assertEqual(sse.retry_ms, 2000)
                self.assertEqual(sse.comments, ["ping"])

                ev = sse.wait_for_event(lambda e: e.event == "workflow.changed", timeout=2.0)
                self.assertEqual(ev.id, "000000000011")
                self.assertEqual(ev.json_data["data"]["id"], "wf_chunked")
                self.assertIsNone(sse.read_event(timeout=1.0))

    def test_sse_client_connect_and_socket_timeout_propagation(self) -> None:
        recorded_connect_timeouts: list[float | None] = []
        recorded_sock_timeouts: list[float | None] = []

        class TimeoutFakeConn:
            def __init__(self, host: str, port: int, timeout: float | None = None) -> None:
                recorded_connect_timeouts.append(timeout)
                self.sock = mock.MagicMock()
                self.sock.settimeout.side_effect = recorded_sock_timeouts.append

            def request(
                self,
                method: str,
                url: str,
                headers: dict[str, str] | None = None,
            ) -> None:
                pass

            def getresponse(self) -> mock.MagicMock:
                msg = http.client.HTTPMessage()
                msg.add_header("Content-Type", "text/event-stream")
                resp = mock.MagicMock()
                resp.status = 200
                resp.headers = msg
                resp.readline = io.BytesIO(
                    b'event: ready\ndata: {"ok":true}\n\n'
                ).readline
                return resp

            def close(self) -> None:
                pass

        with mock.patch("http.client.HTTPConnection", side_effect=TimeoutFakeConn):
            sse = SseClient("http://127.0.0.1:7001", tenant_id="acme", timeout=10.0)
            ev = sse.wait_for_event(lambda e: e.event == "ready", timeout=0.02)
            self.assertEqual(ev.event, "ready")
            sse.close()

        self.assertEqual(len(recorded_connect_timeouts), 1)
        self.assertIsNotNone(recorded_connect_timeouts[0])
        assert recorded_connect_timeouts[0] is not None
        self.assertLessEqual(recorded_connect_timeouts[0], 0.02)
        self.assertTrue(recorded_sock_timeouts)
        self.assertLessEqual(recorded_sock_timeouts[0], 0.02)
        self.assertGreaterEqual(recorded_sock_timeouts[0], 0.01)


class SealedHelperTests(unittest.TestCase):
    def test_sealed_helper_create_update_and_offer_only(self) -> None:
        client = ApiClient("http://127.0.0.1:7001", tenant_id="acme", token="rt_tok")
        helper = SealedConnectionHelper(client)

        with mock.patch.object(
            sealed_mod.sealed_connection,
            "save",
            return_value=(201, '{"connectionId":"conn_1","success":true,"message":"Created"}'),
        ) as mock_save:
            original = {"title": "Stripe", "integrationId": "http_bearer", "connectionParameters": {"token": "sk_1"}}
            res = helper.create(original)
            res.assert_status(201)
            self.assertEqual(res.json_body["connectionId"], "conn_1")
            # Caller dict was not mutated
            self.assertEqual(original["connectionParameters"]["token"], "sk_1")
            mock_save.assert_called_once()

        with mock.patch.object(
            sealed_mod.sealed_connection,
            "save",
            return_value=(200, '{"success":true,"message":"Updated"}'),
        ) as mock_update:
            res_upd = helper.update("conn_1", {"version": 1, "connectionParameterPatch": {"write": {"token": "sk_2"}}})
            res_upd.assert_status(200)
            self.assertEqual(mock_update.call_args.kwargs["update"], "conn_1")

        with mock.patch.object(
            client,
            "post",
            return_value=ApiResult(
                status=422,
                headers={"Live-Cursor": "000000000010"},
                raw_body=b'{"success":false,"error":"secret_not_sealed","code":"secret_not_sealed","message":"Must seal"}',
                json_body={
                    "success": False,
                    "error": "secret_not_sealed",
                    "code": "secret_not_sealed",
                    "message": "Must seal",
                },
            ),
        ) as mock_post:
            res_offer = helper.offer_only({"title": "Bad", "integrationId": "http_bearer"})
            res_offer.assert_error_shape(422, "secret_not_sealed")
            mock_post.assert_called_once_with(
                "/api/runtime/acme/connections/offer",
                json_body={"title": "Bad", "integrationId": "http_bearer"},
            )

    def test_sealed_helper_forwards_default_headers_case_insensitively(self) -> None:
        client = ApiClient(
            "http://127.0.0.1:7001",
            tenant_id="acme",
            token="rt_tok",
            origin="http://localhost:3000",
            default_headers={
                "X-Trace-Id": "trace-42",
                "authorization": "Bearer custom_hdr",
                "origin": "http://override:3000",
            },
        )
        helper = SealedConnectionHelper(client)
        api = helper._make_api()
        self.assertEqual(api.headers.get("X-Trace-Id"), "trace-42")
        self.assertEqual(
            [k for k in api.headers if k.lower() == "authorization"],
            ["authorization"],
        )
        self.assertEqual(api.headers["authorization"], "Bearer custom_hdr")
        self.assertEqual(
            [k for k in api.headers if k.lower() == "origin"],
            ["origin"],
        )
        self.assertEqual(api.headers["origin"], "http://override:3000")

        # Without authorization/origin overrides in default_headers, token and origin are added
        client2 = ApiClient(
            "http://127.0.0.1:7001",
            tenant_id="acme",
            token="rt_tok",
            origin="http://localhost:3000",
            default_headers={"X-Env": "e2e"},
        )
        api2 = SealedConnectionHelper(client2)._make_api()
        self.assertEqual(api2.headers["X-Env"], "e2e")
        self.assertEqual(api2.headers["Authorization"], "Bearer rt_tok")
        self.assertEqual(api2.headers["Origin"], "http://localhost:3000")


class ConfigAndRunnerTests(unittest.TestCase):
    def test_config_from_env_and_defaults(self) -> None:
        cfg = HarnessConfig.from_env(
            env={
                "RUNTARA_E2E_BASE_URL": "http://127.0.0.1:18080/",
                "RUNTARA_E2E_TENANT": "tenant_x",
                "RUNTARA_E2E_OTHER_TENANT": "tenant_y",
                "RUNTARA_E2E_OWNER_TOKEN": "rt_owner",
                "RUNTARA_E2E_READONLY_KEY": "rt_ro",
            }
        )
        self.assertIs(ContractConfig, HarnessConfig)
        self.assertEqual(cfg.base_url, "http://127.0.0.1:18080")
        self.assertEqual(cfg.admin_token, "rt_owner")
        self.assertEqual(cfg.openapi_path, "/api/runtime/openapi/docs.json")
        self.assertEqual(cfg.api_key_read_only, "rt_ro")

    def test_runner_discovery_filtering_cleanup_lifo_and_junit(self) -> None:
        discovered = discover_tests()
        self.assertTrue(any(tc.id == "HARNESS-01" for tc in discovered))

        saved_registry = list(get_registry())
        try:
            clear_registry()
            events: list[str] = []

            @test(id="T-F01-1", tier=1, feature="F01", description="Strip onboarding path")
            def t1(ctx: TestContext) -> None:
                ctx.add_cleanup(lambda: events.append("first"))
                ctx.add_cleanup(lambda: events.append("second"))

            @test(id="T-F02-1", tier=2, feature="F02", description="CORS failure check")
            def t2(ctx: TestContext) -> None:
                raise AssertionError("simulated contract mismatch")

            reg = get_registry()
            self.assertEqual(len(reg), 2)
            self.assertEqual([t.id for t in filter_tests(reg, tier="1")], ["T-F01-1"])
            self.assertEqual([t.id for t in filter_tests(reg, feature="f02")], ["T-F02-1"])
            self.assertEqual([t.id for t in filter_tests(reg, pattern="*onboarding*")], ["T-F01-1"])

            listed = format_test_list(reg)
            self.assertIn("T-F01-1", listed)
            self.assertIn("total=2", listed)

            outcomes = run_tests(reg, HarnessConfig())
            self.assertEqual([o.status for o in outcomes], ["passed", "failed"])
            # LIFO cleanup order verified
            self.assertEqual(events, ["second", "first"])

            with tempfile.TemporaryDirectory() as tmpdir:
                xml_path = Path(tmpdir) / "junit.xml"
                write_junit_xml(xml_path, outcomes)
                tree = ET.parse(xml_path)
                root = tree.getroot()
                self.assertEqual(root.attrib["tests"], "2")
                self.assertEqual(root.attrib["failures"], "1")
                self.assertEqual(root.attrib["errors"], "0")
        finally:
            clear_registry()
            for tc in saved_registry:
                test(id=tc.id, tier=tc.tier, feature=tc.feature, description=tc.description)(tc.fn)

    def test_write_junit_xml_strips_disallowed_control_chars(self) -> None:
        from ui_contracts.runner import TestOutcome

        tc = TestCase("T-ANSI-1", 1, "F01", "ANSI test", lambda ctx: None)
        outcomes = [
            TestOutcome(
                test_case=tc,
                status="failed",
                duration_s=0.05,
                error_message="boom \x1b[31mANSI\x1b[0m\x00\x07",
                traceback_text="Traceback:\n  \x1b[31mANSI\x1b[0m\x0b\x0c",
            ),
            TestOutcome(
                test_case=TestCase("T-ANSI-2", 2, "F02", "ANSI err", lambda ctx: None),
                status="error",
                duration_s=0.02,
                error_message="err \x1b[33mWARN\x1b[0m",
                traceback_text="tb \x1b[0m",
            ),
        ]
        with tempfile.TemporaryDirectory() as tmpdir:
            xml_path = Path(tmpdir) / "ansi_junit.xml"
            write_junit_xml(xml_path, outcomes)
            tree = ET.parse(xml_path)
            root = tree.getroot()
            self.assertEqual(root.attrib["tests"], "2")
            self.assertEqual(root.attrib["failures"], "1")
            self.assertEqual(root.attrib["errors"], "1")
            fail_el = root.find("./testcase/failure")
            self.assertIsNotNone(fail_el)
            assert fail_el is not None
            self.assertIn("ANSI", fail_el.attrib["message"])
            self.assertNotIn("\x1b", fail_el.attrib["message"])
            self.assertNotIn("\x1b", fail_el.text or "")


if __name__ == "__main__":
    unittest.main()

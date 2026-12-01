"""Streaming Server-Sent Events (SSE) client & incremental parser (stdlib only)."""

from __future__ import annotations

import http.client
import json
import socket
import time
import urllib.parse
from dataclasses import dataclass
from typing import Any, Callable, Iterable


@dataclass
class SseEvent:
    """Parsed SSE event, comment heartbeat, or retry directive."""

    id: str | None = None
    event: str = "message"
    data: Any = None
    raw_data: str = ""
    json_data: Any | None = None
    retry: int | None = None
    comment: str | None = None


class SseParser:
    """Incremental line-by-line SSE framing parser (`retry:`, `: comment`, `id:`, `event:`, `data:`)."""

    def __init__(self, include_comments: bool = False, include_retry_events: bool = False) -> None:
        self.include_comments = include_comments
        self.include_retry_events = include_retry_events
        self.last_event_id: str | None = None
        self.retry_ms: int | None = None
        self.comments: list[str] = []

        self._event_name: str | None = None
        self._event_id: str | None = None
        self._data_lines: list[str] = []
        self._pending_retry: int | None = None
        self._byte_buffer = bytearray()

    def feed_line(self, line: str | bytes) -> list[SseEvent]:
        """Feed one raw line (with or without trailing CR/LF) and return dispatched events."""
        if isinstance(line, bytes):
            text = line.decode("utf-8", errors="replace")
        else:
            text = line
        text = text.rstrip("\r\n")

        if text == "":
            return self._dispatch()

        if text.startswith(":"):
            comment_text = text[1:]
            if comment_text.startswith(" "):
                comment_text = comment_text[1:]
            self.comments.append(comment_text)
            if self.include_comments:
                return [
                    SseEvent(
                        id=None,
                        event=":comment",
                        data=None,
                        raw_data="",
                        json_data=None,
                        retry=self.retry_ms,
                        comment=comment_text,
                    )
                ]
            return []

        field_name, sep, value = text.partition(":")
        if sep and value.startswith(" "):
            value = value[1:]

        if field_name == "event":
            self._event_name = value
        elif field_name == "data":
            self._data_lines.append(value)
        elif field_name == "id":
            if "\x00" not in value:
                self._event_id = value
                self.last_event_id = value
        elif field_name == "retry":
            if value.isdigit():
                self.retry_ms = int(value)
                self._pending_retry = self.retry_ms
                if self.include_retry_events:
                    return [
                        SseEvent(
                            id=None,
                            event=":retry",
                            data=None,
                            raw_data="",
                            json_data=None,
                            retry=self.retry_ms,
                            comment=None,
                        )
                    ]
        return []

    def feed_lines(self, lines: Iterable[str | bytes]) -> list[SseEvent]:
        """Feed multiple lines and return all dispatched events in order."""
        events: list[SseEvent] = []
        for line in lines:
            events.extend(self.feed_line(line))
        return events

    def feed_chunk(self, chunk: str | bytes) -> list[SseEvent]:
        """Feed an arbitrary text/byte chunk, buffering partial lines and multi-byte UTF-8."""
        if not chunk:
            return []
        raw = chunk.encode("utf-8") if isinstance(chunk, str) else bytes(chunk)
        self._byte_buffer.extend(raw)
        events: list[SseEvent] = []
        while True:
            nl_idx = self._byte_buffer.find(b"\n")
            if nl_idx == -1:
                break
            line_bytes = bytes(self._byte_buffer[: nl_idx + 1])
            del self._byte_buffer[: nl_idx + 1]
            events.extend(self.feed_line(line_bytes))
        return events

    def _dispatch(self) -> list[SseEvent]:
        if not self._data_lines and self._event_name is None and self._event_id is None:
            return []

        raw_data = "\n".join(self._data_lines)
        parsed_json: Any | None = None
        data_value: Any = raw_data
        if raw_data:
            try:
                parsed_json = json.loads(raw_data)
                data_value = parsed_json
            except json.JSONDecodeError:
                parsed_json = None

        event = SseEvent(
            id=self._event_id if self._event_id is not None else self.last_event_id,
            event=self._event_name if self._event_name is not None else "message",
            data=data_value,
            raw_data=raw_data,
            json_data=parsed_json,
            retry=self._pending_retry if self._pending_retry is not None else self.retry_ms,
            comment=None,
        )
        self._event_name = None
        self._event_id = None
        self._data_lines = []
        self._pending_retry = None
        return [event]


class SseClient:
    """Streaming HTTP SSE client over stdlib `http.client` + `socket`."""

    def __init__(
        self,
        base_url: str,
        tenant_id: str | None = None,
        *,
        client_id: str | None = None,
        token: str | None = None,
        origin: str | None = None,
        last_event_id: str | None = None,
        last_event_id_query: str | None = None,
        tenant_prefix: bool = True,
        path: str | None = None,
        extra_headers: dict[str, str] | None = None,
        timeout: float = 10.0,
    ) -> None:
        self.base_url = base_url.rstrip("/")
        self.tenant_id = tenant_id
        self.client_id = client_id
        self.token = token
        self.origin = origin
        self.last_event_id = last_event_id
        self.last_event_id_query = last_event_id_query
        self.tenant_prefix = tenant_prefix
        self.path = path
        self.extra_headers = dict(extra_headers or {})
        self.timeout = timeout

        parsed = urllib.parse.urlsplit(self.base_url)
        if parsed.scheme not in ("http", "https") or not parsed.netloc:
            raise ValueError(f"Invalid base_url: {base_url!r}")
        self._scheme = parsed.scheme
        self._host = parsed.hostname or "127.0.0.1"
        self._port = parsed.port or (443 if self._scheme == "https" else 80)
        self._base_path = parsed.path.rstrip("/")

        self._conn: http.client.HTTPConnection | None = None
        self._resp: http.client.HTTPResponse | None = None
        self.status: int | None = None
        self.headers: dict[str, str] = {}
        self._headers_lower: dict[str, str] = {}
        self._parser = SseParser()
        self._pending: list[SseEvent] = []
        self._closed = False

    def build_target(self) -> str:
        """Construct the request path + query string."""
        if self.path is not None:
            route = self.path if self.path.startswith("/") else "/" + self.path
        elif self.tenant_prefix and self.tenant_id:
            route = f"/api/live/{urllib.parse.quote(self.tenant_id, safe='')}/stream"
        else:
            route = "/api/live/stream"

        params: list[tuple[str, str]] = []
        if self.client_id is not None:
            params.append(("clientId", self.client_id))
        if self.last_event_id_query is not None:
            params.append(("lastEventId", self.last_event_id_query))
        full = f"{self._base_path}{route}"
        if params:
            sep = "&" if "?" in full else "?"
            full = f"{full}{sep}{urllib.parse.urlencode(params)}"
        return full

    def header(self, name: str, default: str | None = None) -> str | None:
        """Case-insensitive response header lookup."""
        return self._headers_lower.get(name.lower(), default)

    @property
    def retry_ms(self) -> int | None:
        return self._parser.retry_ms

    @property
    def comments(self) -> list[str]:
        return list(self._parser.comments)

    def connect(self, timeout: float | None = None) -> "SseClient":
        """Open the streaming HTTP connection and read response status/headers."""
        if self._conn is not None:
            return self
        conn_cls = (
            http.client.HTTPSConnection
            if self._scheme == "https"
            else http.client.HTTPConnection
        )
        conn_timeout = timeout if timeout is not None else self.timeout
        conn = conn_cls(self._host, self._port, timeout=conn_timeout)
        headers: dict[str, str] = {
            "Accept": "text/event-stream",
            "Cache-Control": "no-cache",
        }
        if self.token:
            headers["Authorization"] = f"Bearer {self.token}"
        if self.origin:
            headers["Origin"] = self.origin
        if self.last_event_id is not None:
            headers["Last-Event-ID"] = self.last_event_id
        headers.update(self.extra_headers)

        conn.request("GET", self.build_target(), headers=headers)
        resp = conn.getresponse()
        self._conn = conn
        self._resp = resp
        self.status = resp.status
        self.headers = {}
        for k in resp.headers.keys():
            if k.lower() not in {x.lower() for x in self.headers}:
                self.headers[k] = ", ".join(resp.headers.get_all(k) or [])
        self._headers_lower = {k.lower(): v for k, v in self.headers.items()}
        return self

    def read_error_body(self) -> Any:
        """Read and parse non-streaming response body when status != 200."""
        if self._resp is None:
            raise RuntimeError("SseClient is not connected")
        raw = self._resp.read()
        try:
            return json.loads(raw.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError):
            return raw.decode("utf-8", errors="replace")

    def _set_socket_timeout(self, remaining: float) -> None:
        if self._conn is not None and self._conn.sock is not None:
            self._conn.sock.settimeout(max(0.01, remaining))

    def read_event(
        self,
        timeout: float | None = None,
        *,
        include_comments: bool = False,
        include_retry: bool = False,
    ) -> SseEvent | None:
        """Read the next SSE event within `timeout` seconds.

        Returns `None` on clean EOF. Raises `TimeoutError` if no event completes before `timeout`.
        """
        effective_timeout = self.timeout if timeout is None else timeout
        deadline = time.monotonic() + effective_timeout

        if self._resp is None:
            self.connect(timeout=max(0.01, effective_timeout))
        assert self._resp is not None

        if self.status != 200:
            raise AssertionError(
                f"Expected SSE HTTP 200, got {self.status}: {self.read_error_body()!r}"
            )

        self._parser.include_comments = include_comments
        self._parser.include_retry_events = include_retry

        if self._pending:
            return self._pending.pop(0)

        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError(f"Timed out after {effective_timeout:.2f}s waiting for SSE event")
            self._set_socket_timeout(remaining)
            try:
                line = self._resp.readline()
            except (socket.timeout, TimeoutError) as exc:
                raise TimeoutError(
                    f"Timed out after {effective_timeout:.2f}s waiting for SSE event"
                ) from exc

            if not line:
                return None

            events = self._parser.feed_line(line)
            if events:
                self._pending.extend(events[1:])
                return events[0]

    def read_until_ready(self, timeout: float | None = None) -> SseEvent:
        """Wait for the initial `event: ready` SSE frame and return it."""
        return self.wait_for_event(lambda ev: ev.event == "ready", timeout=timeout)

    def wait_for_event(
        self,
        predicate: Callable[[SseEvent], bool],
        timeout: float | None = None,
        *,
        include_comments: bool = False,
    ) -> SseEvent:
        """Read events until `predicate(event)` returns True or timeout expires."""
        effective_timeout = self.timeout if timeout is None else timeout
        deadline = time.monotonic() + effective_timeout
        seen: list[str] = []
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError(
                    f"Timed out after {effective_timeout:.2f}s waiting for matching SSE event; seen={seen}"
                )
            ev = self.read_event(timeout=remaining, include_comments=include_comments)
            if ev is None:
                raise EOFError(f"SSE stream closed before matching event arrived; seen={seen}")
            seen.append(f"{ev.event}:{ev.id}")
            if predicate(ev):
                return ev

    def close(self) -> None:
        """Close the SSE stream and underlying TCP socket."""
        if self._closed:
            return
        self._closed = True
        try:
            if self._resp is not None:
                self._resp.close()
        finally:
            self._resp = None
            if self._conn is not None:
                self._conn.close()
                self._conn = None

    def __enter__(self) -> "SseClient":
        self.connect()
        return self

    def __exit__(self, exc_type: object, exc_val: object, exc_tb: object) -> None:
        self.close()

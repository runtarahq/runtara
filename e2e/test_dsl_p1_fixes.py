#!/usr/bin/env python3
"""DSL audit P1 fixes, end to end against a running local server, with the
workflows written as Lisp source (DSL 4.0).

Covers B5/N3 (parent variables in bodies), N2 (rate-limited retry default),
A12 (the error context in a `wf/try` handler), D-typos (an unknown schema
option is refused), A9 (input defaults and nullable), A11 (AI-agent
tool-loop retries), N4 (provider 429s are rate-limited) and B1 (one
condition semantics; `:required-when` enforced on an answer), as recorded in
docs/dsl-audit-2026-10-14.md.

RUNTARA_API_URL defaults to http://127.0.0.1:7041/api/runtime. The server must
be a test instance started with RUNTARA_PROXY_ALLOWED_HOSTS=127.0.0.1 and
RUNTARA_PROXY_ALLOW_HTTP_HOSTS=127.0.0.1, so connections can reach the
in-process stubs this script starts. Creates uniquely named workflows and two
connections with made-up test credentials, deleted at the end; never reads
credentials.
"""
import json
import os
import socket
import sys
import threading
import time
import urllib.error
import urllib.request
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import sealed_connection  # noqa: E402

BASE = os.environ.get("RUNTARA_API_URL", "http://127.0.0.1:7041/api/runtime").rstrip("/")
RUN = uuid.uuid4().hex[:8]


# --------------------------------------------------------------------- API


def call(method, path, body=None, timeout=180):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(BASE + path, data=data, method=method,
                                 headers={"Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=timeout) as response:
            raw = response.read()
            return response.status, json.loads(raw) if raw else None
    except urllib.error.HTTPError as error:
        raw = error.read()
        try:
            return error.code, json.loads(raw)
        except ValueError:
            return error.code, raw.decode(errors="replace")


def create_connection(body, timeout=180):
    """Creates a connection as an API client must: its secrets sealed first."""
    status, raw = sealed_connection.save(sealed_connection.Api(BASE, [], timeout), body)
    try:
        return status, json.loads(raw)
    except ValueError:
        return status, raw


def workflow_source(name, body, config=None, requires=(), run_params="[data]"):
    """A workflow's source: `body` is the `run` body; `config` the extra
    `(def config ...)` entries."""
    require_lines = "".join(f"\n            [{r}]" for r in requires)
    config_entries = f"\n   {config}" if config else ""
    return (f"(ns workflow.{name}\n  (:require [runtara.core :as wf]{require_lines}))\n\n"
            f"(def config\n  {{:name \"{name}-{RUN}\"{config_entries}}})\n\n"
            f"(defn run {run_params}\n  {body})\n")


def validate(source):
    status, body = call("POST", "/workflows/graph/validate", {"lispSource": source})
    assert status == 200, (status, body)
    return body


def save(name, source):
    """Create a workflow and save `source` as its version; return the
    workflow id, the save status and body."""
    status, body = call("POST", "/workflows/create", {"name": f"{name}-{RUN}", "description": "DSL e2e"})
    assert status < 300, (status, body)
    workflow = (body.get("data") or body)["id"]
    request = {"source": source}
    status, current = call("GET", f"/workflows/{workflow}/source")
    if status == 200:
        request["base"] = {"version": current["data"]["version"], "checksum": current["data"]["checksum"]}
    status, body = call("PUT", f"/workflows/{workflow}/source", request)
    return workflow, status, body


def saved(name, source):
    workflow, status, body = save(name, source)
    assert status < 300, (name, status, body)
    return workflow


def compile_latest(workflow):
    _, body = call("GET", f"/workflows/{workflow}/source")
    version = body["data"]["version"]
    call("POST", f"/workflows/{workflow}/versions/{version}/compile?forceRecompile=true", {}, timeout=600)
    deadline = time.monotonic() + 600
    while time.monotonic() < deadline:
        _, progress = call("GET", f"/workflows/{workflow}/versions/{version}/compilation-progress")
        state = ((progress or {}).get("data") or progress or {}).get("status")
        if state == "success":
            return
        assert state != "failed", progress
        time.sleep(1)
    raise AssertionError(("compile deadline", workflow))


def execute(workflow, data=None):
    status, body = call("POST", f"/workflows/{workflow}/execute",
                        {"inputs": {"data": data or {}, "variables": {}}})
    if status >= 300:
        return {"execute_http": status, "body": body}
    instance = body["data"]["instanceId"]
    deadline = time.monotonic() + 180
    while time.monotonic() < deadline:
        _, inst = call("GET", f"/workflows/instances/{instance}")
        d = (inst or {}).get("data") or {}
        if d.get("status") in ("completed", "failed", "cancelled"):
            return {"instance": instance, "status": d["status"], "outputs": d.get("outputs"),
                    "error": d.get("error")}
        time.sleep(0.5)
    raise AssertionError(("run deadline", instance))


def run(name, source, data=None):
    workflow = saved(name, source)
    compile_latest(workflow)
    return execute(workflow, data)


def diagnostic_codes(body):
    """The codes of a validate answer's diagnostics, or a save's refusal."""
    found = [d.get("code") for d in (body or {}).get("diagnostics") or []]
    found += [e.get("code") for e in (body or {}).get("validationErrors") or []]
    found += [str(e)[1:5] for e in (body or {}).get("errors") or [] if str(e).startswith("[")]
    return sorted(set(c for c in found if c))


# ------------------------------------------------------------------- stubs


COUNTS = {}
COUNT_LOCK = threading.Lock()


def bump(key):
    with COUNT_LOCK:
        COUNTS[key] = COUNTS.get(key, 0) + 1
        return COUNTS[key]


class ConverseStub(BaseHTTPRequestHandler):
    """Bedrock Converse. Model `flakyN-x`: 500 for the first N calls, then an
    answer; `throttleN-x`: 429 (retry-after-ms 1) for the first N calls, then
    an answer; `fail-x`: always 500."""

    def log_message(self, *args):
        pass

    def do_POST(self):
        self.rfile.read(int(self.headers.get("Content-Length") or 0))
        parts = self.path.strip("/").split("/")
        if len(parts) < 3 or parts[0] != "model" or parts[-1] != "converse":
            return self.reply(404, {"message": "unknown"})
        model = parts[1]
        mode = model.partition("-")[0]
        n = bump("converse/" + model)
        if mode.startswith("throttle"):
            if n <= int(mode[len("throttle"):] or 0):
                return self.reply(429, {"message": "Too many requests", "n": n}, {"retry-after-ms": "1"})
        else:
            failures = 10**9 if mode == "fail" else int(mode[len("flaky"):] or 0)
            if n <= failures:
                return self.reply(500, {"message": "stub provider outage", "n": n})
        return self.reply(200, {
            "output": {"message": {"role": "assistant", "content": [{"text": f"recovered after {n - 1}"}]}},
            "stopReason": "end_turn", "usage": {"inputTokens": 1, "outputTokens": 1, "totalTokens": 2}})

    def reply(self, status, body, headers=None):
        raw = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        for key, value in (headers or {}).items():
            self.send_header(key, value)
        self.end_headers()
        self.wfile.write(raw)


def start_converse_stub():
    server = ThreadingHTTPServer(("127.0.0.1", 0), ConverseStub)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server.server_address[1]


def start_refusing_endpoint():
    """Accept and drop every connection, counting them: each TLS attempt fails
    as a transient network error."""
    listener = socket.socket()
    listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    listener.bind(("127.0.0.1", 0))
    listener.listen(64)

    def serve():
        while True:
            connection, _ = listener.accept()
            bump("refused")
            connection.close()

    threading.Thread(target=serve, daemon=True).start()
    return listener.getsockname()[1]


# ------------------------------------------------------------------ checks

RESULTS = []


def check(name, ok, detail):
    ok = bool(ok)
    RESULTS.append(ok)
    print(("PASS " if ok else "FAIL ") + name + " :: " + json.dumps(detail, default=str)[:500], flush=True)


COLOR = ':variables {:color {:type :string :value "red"}}'


def check_parent_variables():
    source = workflow_source("p1-b5-parent-vars", """(let [split (map-indexed (fn [idx item] {:v (:color variables)}) [1 2])
        loop (loop [prev nil idx 0] (if (and (< idx 3) (< idx 1)) (recur {:v (:color variables)} (inc idx)) prev))]
    {:split split :loop loop})""", COLOR, run_params="[data {:keys [variables]}]")
    v = validate(source)
    out = run("p1-b5-parent-vars", source).get("outputs") or {}
    check("B5 Split and While bodies read a parent variable",
          v["valid"] and out.get("split") == [{"v": "red"}, {"v": "red"}] and out.get("loop") == {"v": "red"},
          {"validate": v, "outputs": out})

    waiting = workflow_source("p1-n3-onwait-parent-var", """(wf/try
    (fn []
      (let [answer (wf/wait-for-signal
                     {:timeout-ms 1000
                      :on-wait (fn [signal] (wf/log :info (str "waiting, color " (:color variables))))})]
        {:ok true}))
    (fn [err] {:timedOut (:code err)}))""", COLOR + " :durable true",
                              run_params="[data {:keys [variables]}]")
    v = validate(waiting)
    r = run("p1-n3-onwait-parent-var", waiting)
    check("N3 an :on-wait body reading a parent variable validates and runs",
          v["valid"] and r.get("status") == "completed" and (r.get("outputs") or {}).get("timedOut") == "WAIT_TIMEOUT",
          {"validate": v, "run": r})

    v = validate(source.replace(COLOR, ""))
    check("B5 an undeclared variable is rejected (L043)",
          not v["valid"] and "L043" in diagnostic_codes(v), v.get("errors"))


def check_error_context():
    source = workflow_source("p1-a12-error-context", """(wf/try
    (fn [] (transform/from-json-string {:value "{not json"} {:max-retries 0 :id "parse"}))
    (fn [err] {:code (:code err) :message (:message err) :step (:stepId err) :typo (:mesage err)}))""",
                             requires=["transform :as transform"])
    out = run("p1-a12-error-context", source).get("outputs") or {}
    check("A12 a wf/try handler reads the failed step's error; a misspelt field is nil",
          out.get("code") and out.get("message") and out.get("step") == "parse" and out.get("typo") is None,
          {"outputs": out})


def check_unknown_schema_options():
    source = workflow_source("p1-d-typos", "{:n (:name data)}",
                             ':inputs {:name {:type :string :requird true}}')
    v = validate(source)
    _, status, body = save("p1-d-typos", source)
    text = json.dumps(body)
    check("D-typos an unknown schema option is refused on validate and save, by name (L021)",
          not v["valid"] and "L021" in diagnostic_codes(v) and status == 400 and ":requird" in text
          and "L021" in diagnostic_codes(body), {"validate": v.get("errors"), "save": status})


def check_input_defaults():
    source = workflow_source("p1-a9-defaults", "{:name (:name data) :greeting (:greeting data) :note (:note data)}",
                             """:inputs {:name {:type :string :required true :default "anon"}
            :greeting {:type :string :default "hi"}
            :note {:type :string :nullable true}}""")
    workflow = saved("p1-a9-defaults", source)
    compile_latest(workflow)
    omitted = execute(workflow, {}).get("outputs")
    null_note = execute(workflow, {"name": "Ann", "note": None}).get("outputs")
    bad = execute(workflow, {"note": 5})
    check("A9 defaults fill omitted fields, nullable admits null, types still checked",
          omitted == {"name": "anon", "greeting": "hi", "note": None}
          and null_note == {"name": "Ann", "greeting": "hi", "note": None} and bad.get("execute_http") == 400,
          {"omitted": omitted, "null_note": null_note, "bad": bad})


CONDITIONS = """{:eqStrNum (= "5" 5)
   :eqParsed (= (parse-long "5") 5)
   :gtNum (> 10 9)
   :count (= (count "é") 1)
   :float (= 0.30000000000000004 0.3)
   :intFloat (= 5 5.0)
   :includes (str/includes? "abc" "b")}"""


def check_conditions():
    out = run("p1-b1-conditions", workflow_source("p1-b1-conditions", CONDITIONS,
                                                   requires=["runtara.string :as str"])).get("outputs") or {}
    status, repl = call("POST", "/repl/eval", {"source": CONDITIONS})
    expected = {"eqStrNum": False, "eqParsed": True, "gtNum": True, "count": True, "float": True,
                "intFloat": True, "includes": True}
    check("B1 a compiled run and the REPL give the same condition answers",
          out == expected and status == 200 and (repl or {}).get("value") == expected,
          {"run": out, "repl": (repl or {}).get("value")})

    source = workflow_source("p1-b1-required-when", """(let [answer (wf/wait-for-signal
                 {:timeout-ms 120000
                  :response-schema {:amount {:type :number :required true}
                                    :note {:type :string
                                           :required-when (fn [r] (= (:amount r) 5))}}})]
    {:note (:note answer)})""", ":durable true")
    workflow = saved("p1-b1-required-when", source)
    compile_latest(workflow)
    _, body = call("POST", f"/workflows/{workflow}/execute", {"inputs": {"data": {}, "variables": {}}})
    instance = body["data"]["instanceId"]
    request = None
    for _ in range(60):
        _, pending = call("GET", f"/workflows/{workflow}/instances/{instance}/pending-input")
        items = (pending or {}).get("data") if isinstance(pending, dict) else None
        if isinstance(items, dict):
            items = items.get("items") or items.get("content") or items.get("pendingInputs") or [items]
        if items and (items[0].get("requestId") or items[0].get("signalId")):
            request = items[0].get("requestId") or items[0].get("signalId")
            break
        time.sleep(1)
    answer = lambda payload: call("POST", f"/signals/{instance}",
                                  {"requestId": request, "operationId": uuid.uuid4().hex, "payload": payload})[0]
    without_note, with_note = answer({"amount": 5.0}), answer({"amount": 5.0, "note": "checked"})
    final = None
    for _ in range(60):
        _, inst = call("GET", f"/workflows/instances/{instance}")
        d = (inst or {}).get("data") or {}
        if d.get("status") in ("completed", "failed"):
            final = d
            break
        time.sleep(0.5)
    check(":required-when rejects {amount: 5.0} without the note the form requires",
          without_note == 400 and with_note < 300 and final and final.get("outputs", {}).get("note") == "checked",
          {"without_note": without_note, "with_note": with_note, "status": (final or {}).get("status")})


def check_rate_limited_default(refusing_port):
    status, body = create_connection({
        "title": f"p1-n2-refusing-{RUN}", "integrationId": "shopify_access_token",
        "connectionParameters": {"shop_domain": f"127.0.0.1:{refusing_port}",
                                 "access_token": "test-token-not-real"}})
    assert status == 201, (status, body)
    connection = body["connectionId"]
    try:
        attempts = {}
        # Spaced past the connection's own proxy limiter (burst 4).
        for label, extra in [("default", ""), ("maxRetries 3", " :max-retries 3")]:
            source = workflow_source("p1-n2", f"""(wf/try
    (fn [] (shopify/list-products {{}} {{:connection "{connection}" :retry-delay-ms 700 :id "call"{extra}}}))
    (fn [err] {{:code (:code err)}}))""", ":durable false", requires=["shopify :as shopify"])
            before = COUNTS.get("refused", 0)
            run("p1-n2-" + label.replace(" ", "-"), source)
            attempts[label] = COUNTS.get("refused", 0) - before
        check("N2 a rate-limited capability gets 5 default retries (control: :max-retries 3)",
              attempts == {"default": 6, "maxRetries 3": 4}, attempts)
    finally:
        call("DELETE", f"/connections/{connection}")


def check_tool_loop_retries(converse_port):
    status, body = create_connection({
        "title": f"p1-a11-converse-{RUN}", "integrationId": "aws_credentials",
        "connectionParameters": {"aws_access_key_id": "AKIATESTONLY", "aws_secret_access_key": "test-not-real",
                                 "aws_region": "us-east-1", "endpoint": f"http://127.0.0.1:{converse_port}"}})
    assert status == 201, (status, body)
    connection = body["connectionId"]

    def tool_loop(model, retries, durable):
        retry = f" :max-retries {retries} :retry-delay-ms 10" if retries is not None else ""
        return workflow_source("p1-a11-tool-loop", f"""(wf/try
    (fn []
      (let [ai (wf/ai-agent {{:connection "{connection}"
                             :system "You call tools"
                             :user "Use the echo tool if needed"
                             :model "{model}"{retry}
                             :tools {{:echo {{:tool-type :agent :agent-id "testkit"
                                             :capability-id "return-input"
                                             :fixed-inputs {{:value "echo"}}}}}}}})]
        {{:answer (:response ai)}}))
    (fn [err] {{:handled true :code (:code err)}}))""", f":durable {'true' if durable else 'false'}")

    try:
        for label, model, retries, durable, recovers, calls in [
            ("durable, :max-retries 2, one failure: recovers", "flaky1-a", 2, True, True, 2),
            ("non-durable, :max-retries 2, one failure: recovers", "flaky1-b", 2, False, True, 2),
            (":max-retries unset, one failure: the handler runs", "flaky1-c", None, False, False, 1),
            (":max-retries 1, always failing: the handler runs", "fail-d", 1, False, False, 2),
            # N4: a provider 429 is rate-limited, so it retries within the
            # rate-limit budget past :max-retries.
            ("N4 :max-retries 1, two provider 429s: recovers", "throttle2-e", 1, False, True, 3),
        ]:
            model = f"{model}{RUN}"
            out = run("p1-a11-tool-loop", tool_loop(model, retries, durable)).get("outputs") or {}
            made = COUNTS.get("converse/" + model, 0)
            ok = made == calls and (bool(out.get("answer")) if recovers else out.get("handled") is True)
            check(label if label.startswith("N4") else "A11 " + label, ok,
                  {"provider_calls": made, "outputs": out})
    finally:
        call("DELETE", f"/connections/{connection}")


def main():
    converse_port = start_converse_stub()
    refusing_port = start_refusing_endpoint()
    check_parent_variables()
    check_error_context()
    check_unknown_schema_options()
    check_input_defaults()
    check_conditions()
    check_rate_limited_default(refusing_port)
    check_tool_loop_retries(converse_port)
    print(f"SUMMARY {sum(RESULTS)}/{len(RESULTS)}")
    return 0 if all(RESULTS) else 1


if __name__ == "__main__":
    sys.exit(main())

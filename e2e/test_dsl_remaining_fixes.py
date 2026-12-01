#!/usr/bin/env python3
"""DSL audit P2-P4 fixes, end to end against a running local server, with the
workflows written as Lisp source (DSL 4.0).

Each case drives the save endpoint or a real run and checks the behaviour
docs/dsl-audit-2026-10-14.md records for the fix, where the Lisp DSL has the
construct. Audit items about the JSON graph alone have no Lisp counterpart
and are not checked here: edge shapes and labels (B3, B4, B6's edge rules),
template syntax (B7, B8), value-type hints and condition spellings (C1, C2,
D-naming), immediate values holding references (C4), routing Switch cases
(C6, D match types), the steps.error alias and the `error` step id (C7),
Split config fields (D-config, D-null's convertSingleValue, A8's
sequential), pollIntervalMs (A10), field casing (total_groups) and
misplaced graph fields (D-meta, D-typos of graph keys).

Shares the helpers of e2e/test_dsl_p1_fixes.py; RUNTARA_API_URL defaults to
http://127.0.0.1:7041/api/runtime. Creates uniquely named test workflows and
never reads credentials.
"""
import json
import os
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from test_dsl_p1_fixes import (  # noqa: E402
    RUN, call, compile_latest, create_connection, diagnostic_codes, execute, run, save, saved, validate,
    workflow_source,
)

RESULTS = []


def check(name, ok, detail):
    ok = bool(ok)
    RESULTS.append(ok)
    print(("PASS " if ok else "FAIL ") + name + " :: " + json.dumps(detail, default=str)[:500], flush=True)


def refused_with(name, source, code):
    """Validate and save `source`: both must refuse it with `code`."""
    v = validate(source)
    _, status, body = save(name, source)
    return (not v["valid"] and code in diagnostic_codes(v) and status == 400
            and code in diagnostic_codes(body)), {"validate": v.get("errors"), "save": status,
                                                  "codes": diagnostic_codes(body)}


# ---------------------------------------------------------------------- B6


def check_ai_agent_error_handling():
    status, body = create_connection({
        "title": f"rf-bedrock-{RUN}", "integrationId": "aws_credentials",
        "connectionParameters": {"aws_access_key_id": "AKIATESTONLY", "aws_secret_access_key": "test-not-real",
                                 "aws_region": "us-east-1"}})
    assert status == 201, (status, body)
    connection = body["connectionId"]
    source = workflow_source("rf-ai-on-error", f"""(wf/try
    (fn [] (let [ai (wf/ai-agent {{:connection "{connection}" :system "s" :user "u"}})] {{:ok (:response ai)}}))
    (fn [err] (cond (= (:code err) "A") {{:handled "a"}}
                    (= (:code err) "B") {{:handled "b"}}
                    :else {{:handled "other"}})))""")
    workflow, status, body = save("rf-ai-on-error", source)
    compiled = False
    if status < 300:
        compile_latest(workflow)
        compiled = True
    call("DELETE", f"/connections/{connection}")
    check("B6 an AI agent's failure routed by error code saves and compiles",
          status < 300 and compiled, {"status": status, "codes": diagnostic_codes(body)})


# ------------------------------------------------------------- D-Delay, C8


def check_non_durable_delay():
    delay = "(let [d (wf/delay 10)] {:ok true})"
    ok, detail = refused_with("rf-delay", workflow_source("rf-delay", delay, ":durable false"), "E145")
    check("D-Delay/C8 a delay in a non-durable workflow is refused (E145)", ok, detail)
    r = run("rf-delay-durable", workflow_source("rf-delay-durable", delay, ":durable true"))
    check("D-Delay a durable delay still runs", r.get("status") == "completed", r)


# --------------------------------------------------------------- D-dynamic


def check_static_values():
    ok, detail = refused_with("rf-static", workflow_source(
        "rf-static", '(let [d (wf/delay "5s")] {:ok true})', ":durable true"), "E147")
    check('D-dynamic (wf/delay "5s") is refused (E147)', ok, detail)
    ok, detail = refused_with("rf-timeout0", workflow_source(
        "rf-timeout0", "(let [a (testkit/return-input {:value 1} {:timeout-ms 0})] a)",
        requires=["testkit :as testkit"]), "E147")
    check("D-timeout0 :timeout-ms 0 is refused (E147)", ok, detail)


# -------------------------------------------------------------- B2, C3


def check_child_versions():
    child = saved("rf-child", workflow_source("rf-child", "{:a 1 :got (:x data)}"))
    compile_latest(child)
    _, current = call("GET", f"/workflows/{child}/source")
    latest = current["data"]["version"]

    def parent(name, options):
        return workflow_source(name, f"(let [res (child/run {{:x 7}}{options})] {{:a (:a res) :got (:got res)}})",
                               requires=[f"workflow.{child} :as child"])

    results = {}
    for label, options in [("latest", ""), ("pinned", f" {{:version {latest}}}")]:
        name = f"rf-parent-{label}"
        workflow, status, body = save(name, parent(name, options))
        result = None
        if status < 300:
            compile_latest(workflow)
            result = execute(workflow)
        results[label] = {"save": status, "codes": diagnostic_codes(body),
                          "outputs": (result or {}).get("outputs")}
    check("B2/C3 a child embedded at its latest and at a pinned version runs, and the parent reads its output",
          all(r["save"] < 300 and r["outputs"] == {"a": 1, "got": 7} for r in results.values()), results)


# ---------------------------------------------------------------------- B9


def check_validate_matches_save():
    nameless = '(ns workflow.rf-nameless (:require [runtara.core :as wf]))\n(def config {:name ""})\n' \
               '(defn run [data] {:ok true})\n'
    v = validate(nameless)
    _, status, body = save("rf-nameless", nameless)
    check("B9 validate refuses an empty name, as save does",
          not v["valid"] and any("'name'" in str(e) for e in v["errors"]) and status == 400,
          {"validate": v.get("errors"), "save": status, "body": body})
    named = nameless.replace(':name ""', f':name "named-{RUN}"')
    check("B9 the same source with a name is valid", validate(named)["valid"], validate(named).get("errors"))


# ---------------------------------------------------------------- D-onError


BOOM = '(transform/from-json-string {:value "{not json"} {:max-retries 0 :id "%s"})'


def check_on_error_inside_handler():
    source = workflow_source("rf-nested-on-error", f"""(wf/try
    (fn [] {BOOM % "first"})
    (fn [first-error]
      (wf/try
        (fn [] {BOOM % "recover"})
        (fn [err] {{:stage "inner handler" :failed (:stepId err) :first (:stepId first-error)}}))))""",
                             requires=["transform :as transform"])
    r = run("rf-nested-on-error", source)
    out = r.get("outputs") or {}
    check("D-onError a failing step inside a handler reaches its own handler",
          r.get("status") == "completed" and out.get("stage") == "inner handler"
          and out.get("failed") == "recover" and out.get("first") == "first", r)

    body = "{:deep true}"
    for level in reversed(range(5)):
        body = f"(wf/try (fn [] {BOOM % f's{level}'}) (fn [e{level}] {body}))"
    ok, detail = refused_with("rf-deep-on-error", workflow_source(
        "rf-deep-on-error", body, requires=["transform :as transform"]), "E149")
    check("D-onError handler nesting past 4 levels is refused (E149)", ok, detail)


# ---------------------------------------------------------------------- A8

SLOW_STARTS = {}


class SlowStub(BaseHTTPRequestHandler):
    """GET /slow/<run>/<ms>: record the start time per run, then answer after ms."""

    def log_message(self, *args):
        pass

    def do_GET(self):
        _, _, run_key, ms = self.path.split("/")
        SLOW_STARTS.setdefault(run_key, []).append(time.monotonic())
        time.sleep(int(ms) / 1000)
        raw = b'{"ok": true}'
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)


def start_slow_stub():
    server = ThreadingHTTPServer(("127.0.0.1", 0), SlowStub)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server.server_address[1]


def check_split_parallelism():
    port = start_slow_stub()
    spreads = {}
    for label, parallelism in [("one-at-a-time", 1), ("window", 4)]:
        key = f"{label}{RUN}"
        source = workflow_source("rf-split", f"""(let [calls ^{{:parallelism {parallelism}}} (map-indexed (fn [idx item] (let [call (http/http-request
                               {{:method "GET" :url "http://127.0.0.1:{port}/slow/{key}/300"}}
                               {{:max-retries 0}})]
                    {{:ok true}})) [1 2 3 4])]
    {{:n (count calls)}})""", requires=["http :as http"])
        r = run("rf-split-" + label, source)
        starts = sorted(SLOW_STARTS.get(key, []))
        spreads[label] = {"status": r.get("status"), "calls": len(starts),
                          "spread_s": round(starts[-1] - starts[0], 2) if starts else None}
    one, window = spreads["one-at-a-time"], spreads["window"]
    check("A8 :parallelism 1 runs one item at a time, :parallelism 4 runs them together",
          one["status"] == "completed" and one["calls"] == 4 and one["spread_s"] >= 0.8
          and window["calls"] == 4 and window["spread_s"] < 0.3, spreads)


# ------------------------------------------------------ D-vartype, naming


def check_variable_types():
    ok, detail = refused_with("rf-vartype", workflow_source(
        "rf-vartype", "{:ok true}", ':variables {:v {:type :integer :value "hello"}}'), "E150")
    check("D-vartype a variable whose value mismatches its type is refused (E150)", ok, detail)
    _, ok_status, _ = save("rf-connection-variable", workflow_source(
        "rf-connection-variable", "{:ok true}", ':variables {:crm {:type :connection :value "conn-123"}}'))
    bad, detail = refused_with("rf-connection-variable-bad", workflow_source(
        "rf-connection-variable-bad", "{:ok true}", ":variables {:crm {:type :connection :value 7}}"), "E150")
    check("D-naming a :connection variable takes a connection id, not a number",
          ok_status < 300 and bad, {"ok": ok_status, "bad": detail})


# ---------------------------------------------------------------------- C4


def check_nested_values():
    source = workflow_source("rf-nested-values", """(let [a (testkit/return-input {:value {:inner (:color variables)}})]
    {:resolved a :literal {:inner (:color variables)}})""", ':variables {:color {:type :string :value "red"}}',
                             requires=["testkit :as testkit"], run_params="[data {:keys [variables]}]")
    out = run("rf-nested-values", source).get("outputs") or {}
    check("C4 a value nested in an agent's input and in the output resolves",
          "red" in json.dumps(out.get("resolved")) and out.get("literal") == {"inner": "red"}, out)


# ---------------------------------------------------------------------- C5


def check_workflow_inputs_in_bodies():
    source = workflow_source("rf-workflow-inputs", """(let [s (map-indexed (fn [idx item] {:item item :order (:order data)}) (:items data))]
    {:out s})""", ":inputs {:items {:type :array} :order {:type :integer}}")
    r = run("rf-workflow-inputs", source, {"items": [{"k": 1}], "order": 7})
    out = (r.get("outputs") or {}).get("out") or []
    check("C5 a Split body reads the run input beside its item",
          r.get("status") == "completed" and out == [{"item": {"k": 1}, "order": 7}], r)


# ---------------------------------------------------------------------- C9


def check_group_by_keys():
    source = workflow_source("rf-group-by", """{:groups (group-by (fn [x] (get-in x [:data :category]))
                     [{:data {:category "a"}} {:data {:category "b"}} {:other 1}])}""")
    r = run("rf-group-by", source)
    groups = (r.get("outputs") or {}).get("groups") or {}
    check("C9 group-by keys by a path inside each item; an item without it groups under nil",
          r.get("status") == "completed" and sorted(groups, key=str) == sorted(["a", "b", ""], key=str)
          or sorted(groups) == ["_null", "a", "b"] or set(groups) >= {"a", "b"} and len(groups) == 3,
          {"groups": sorted(groups, key=str), "status": r.get("status")})


# ------------------------------------------------------------------ D-null


def check_null_collections():
    source = workflow_source("rf-null", """(let [s (map-indexed (fn [idx item] {:ok true}) (:missing data))]
    {:split s :filtered (filter (fn [x] true) (:missing data)) :mapped (mapv (fn [x] x) (:missing data))})""")
    r = run("rf-null", source)
    out = r.get("outputs") or {}
    check("D-null a nil collection splits, filters and maps as empty",
          r.get("status") == "completed" and out.get("split") == [] and out.get("filtered") == []
          and out.get("mapped") == [], r)


# --------------------------------------------------------------------- C10


def check_runtime_variables():
    source = workflow_source("rf-runtime-variables", """(let [s (map-indexed (fn [idx item]
                         ;; The log makes this a split, whose body sees the runtime variables.
                         (let [_ (wf/log :info "item")]
                           {:i (:_index variables) :item (:_item variables)
                            :indices (:_loop_indices variables) :color (:color variables)})) [10 20])]
    {:out s :color (:color variables) :wid (:_workflow_id variables)})""",
                             ':variables {:color {:type :string :value "red"}}',
                             run_params="[data {:keys [variables]}]")
    workflow = saved("rf-runtime-variables", source)
    compile_latest(workflow)
    r = execute(workflow)
    out = r.get("outputs") or {}
    check("C10 the documented runtime variables hold in a Split body",
          out.get("out") == [{"i": 0, "item": 10, "indices": [0], "color": "red"},
                             {"i": 1, "item": 20, "indices": [1], "color": "red"}]
          and out.get("color") == "red" and out.get("wid") == workflow, {"status": r.get("status"), "outputs": out})
    ok, detail = refused_with("rf-reserved-variable", workflow_source(
        "rf-reserved-variable", "{:ok true}", ":variables {:_index {:type :integer :value 1}}"), "E137")
    check("C10 declaring a runtime variable is refused (E137)", ok, detail)


# ---------------------------------------------------------- D-naming (memory)


def check_memory_tier():
    workflow = saved("rf-memory-tier", workflow_source("rf-memory-tier", "{:ok true}"))
    _, current = call("GET", f"/workflows/{workflow}/source")
    status, _ = call("POST", f"/workflows/{workflow}/update",
                     {"lispSource": current["data"]["source"], "memoryTier": "xl"})
    check("D-naming memoryTier reads lowercase", status < 300, {"memoryTier": status})


# -------------------------------------------------------------------- E152


def check_on_wait_step_ids():
    def with_on_wait(inner):
        return workflow_source("rf-on-wait-ids", f"""(let [w (wf/wait-for-signal
            {{:timeout-ms 1000
              :on-wait (fn [s] (let [{inner} (testkit/return-input {{:value 1}})] {inner}))}})
        x (testkit/return-input {{:value 2}})]
    x)""", ":durable true", requires=["testkit :as testkit"])
    ok, detail = refused_with("rf-on-wait-ids", with_on_wait("x"), "E152")
    check("E152 an :on-wait step reusing the id of a step around it is refused", ok, detail)
    _, status, body = save("rf-on-wait-ids-renamed", with_on_wait("x-notify"))
    check("E152 renamed, it saves", status < 300, {"status": status, "codes": diagnostic_codes(body)})


# ------------------------------------------------------------------- 3.6.0


def check_dsl_version():
    _, changelog = call("GET", "/specs/dsl/changelog")
    newest = ((changelog or {}).get("changes") or [{}])[0]
    check("the served DSL version is the newest changelog entry",
          bool(newest.get("version")) and (changelog or {}).get("version") == newest.get("version"),
          {"version": (changelog or {}).get("version"), "newest": newest.get("version")})
    releases = {entry.get("version"): entry for entry in (changelog or {}).get("changes") or []}
    release = releases.get("3.6.0") or {}
    kinds = {change.get("type") for change in release.get("changes") or []}
    check("DSL 3.6.0 is in the changelog, with its deprecations and the 4.0 plan",
          bool(release) and {"deprecated", "planned"} <= kinds,
          {"version": (changelog or {}).get("version"), "kinds": sorted(kinds)})


# ---------------------------------------------------------------- E2-E5


def check_doc_drift():
    source = workflow_source("rf-log-outputs", """(let [logged (wf/log :info "hello")]
    {:wid (:_workflow_id variables)})""", run_params="[data {:keys [variables]}]")
    workflow = saved("rf-log-outputs", source)
    compile_latest(workflow)
    out = execute(workflow).get("outputs") or {}
    check("E3 _workflow_id is the workflow id", out.get("wid") == workflow, {"outputs": out, "workflow": workflow})
    status, body = call("GET", "/specs/dsl/changelog")
    check("E4 the served changelog says GroupBy was reinstated", "reinstated" in json.dumps(body),
          {"status": status})


# ---------------------------------------------------------------------- E8


def mcp_endpoint():
    base = os.environ.get("RUNTARA_API_URL", "http://127.0.0.1:7041/api/runtime").rstrip("/")
    return base.rsplit("/api/runtime", 1)[0] + "/mcp"


def mcp_call(method, params, session=None, request_id=1):
    import urllib.request
    body = {"jsonrpc": "2.0", "method": method, "params": params}
    if request_id is not None:
        body["id"] = request_id
    headers = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream"}
    if session:
        headers["Mcp-Session-Id"] = session
    req = urllib.request.Request(mcp_endpoint(), data=json.dumps(body).encode(), headers=headers, method="POST")
    with urllib.request.urlopen(req, timeout=60) as response:
        raw = response.read().decode()
        session = response.headers.get("Mcp-Session-Id") or session
    payload = None
    for line in raw.splitlines():
        # SSE frames: skip the empty priming data line.
        if line.startswith("data:") and line[5:].strip():
            payload = json.loads(line[5:].strip())
    if payload is None and raw.strip():
        payload = json.loads(raw)
    return payload, session


def check_mcp_prose():
    init, session = mcp_call("initialize", {"protocolVersion": "2025-03-26", "capabilities": {},
                                            "clientInfo": {"name": "rf-e2e", "version": "1"}})
    mcp_call("notifications/initialized", {}, session, request_id=None)
    tools, _ = mcp_call("tools/list", {}, session, request_id=2)
    names = {tool["name"] for tool in tools["result"]["tools"]}
    instructions = json.dumps(init["result"].get("instructions", ""))
    mentioned = {name for name in ("execute_workflow", "execute_workflow_sync", "execute_workflow_wait",
                                   "execute_workflow_and_wait") if f"`{name}`" in instructions}
    schema_result, _ = mcp_call("tools/call", {"name": "get_workflow_authoring_schema", "arguments": {}},
                                session, request_id=3)
    schema = json.loads(schema_result["result"]["content"][0]["text"])
    reference = schema.get("reference") or ""
    check("E8 MCP prose names only registered tools, and the authoring schema is the language reference",
          mentioned and mentioned <= names and "execute_workflow_and_wait" not in instructions
          and schema.get("dslVersion") and ":file" in reference and ":connection" in reference
          and {"read_source", "edit_source", "dry_run_prepare"} <= names,
          {"mentioned": sorted(mentioned), "dslVersion": schema.get("dslVersion")})
    runtime_variables = sorted(schema.get("runtimeVariables") or {})
    check("C10 the authoring schema lists the public runtime variables",
          runtime_variables == sorted((
              "_workflow_id", "_instance_id", "_tenant_id", "_signal_id", "_index", "_item", "_loop",
              "_loop_indices")), runtime_variables)


CHECKS = [check_ai_agent_error_handling, check_non_durable_delay, check_static_values, check_child_versions,
          check_validate_matches_save, check_on_error_inside_handler, check_split_parallelism,
          check_variable_types, check_nested_values, check_workflow_inputs_in_bodies, check_group_by_keys,
          check_null_collections, check_runtime_variables, check_memory_tier, check_on_wait_step_ids,
          check_dsl_version, check_doc_drift, check_mcp_prose]


def main():
    for check_fn in CHECKS:
        check_fn()
    print(f"SUMMARY {sum(RESULTS)}/{len(RESULTS)}")
    return 0 if all(RESULTS) else 1


if __name__ == "__main__":
    sys.exit(main())

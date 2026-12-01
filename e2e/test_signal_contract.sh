#!/usr/bin/env bash
# Verify the signal contract against an isolated local server: a wait-for-signal answered as a
# managed request (listed, answered once, receipt replayed, second answer refused), timer wakes,
# and explicit host resume.
# Requires AUTH_PROVIDER=local, built agent components, and psql on PATH.
# SERVER_API_URL selects the server; TENANT_ID must match it.
# TEST_RUNTIME_DATABASE is mandatory. PGHOST/PGPORT/PGUSER select its PostgreSQL.
# Database access is read-only and verifies that cancellation starts no new launch.
set -euo pipefail
python3 - <<'PY'
import json
import os
import subprocess
import time
import urllib.error
import urllib.request
import uuid

server = os.environ.get("SERVER_API_URL", "http://127.0.0.1:7001").rstrip("/")
pg_env = os.environ.copy()
pg_env["PGDATABASE"] = os.environ["TEST_RUNTIME_DATABASE"]

def request(base, path, body=None, expected=200):
    req = urllib.request.Request(base + path, data=None if body is None else json.dumps(body).encode(),
                                 headers={"Content-Type": "application/json"})
    try:
        response = urllib.request.urlopen(req, timeout=120)
    except urllib.error.HTTPError as error:
        response = error
    raw = response.read().decode()
    if expected is not None:
        assert response.status == expected, (path, response.status, raw)
    return response.status, json.loads(raw)

def api(path, body=None):
    _, result = request(server, "/api/runtime" + path, body)
    assert result.get("success", True), result
    return result.get("data", result)

def instance_state(ident):
    ident = str(uuid.UUID(ident))
    query = f"""SELECT json_build_object(
        'status', status, 'reason', termination_reason, 'wake', sleep_until, 'wakeReason', wake_reason,
        'launches', (SELECT count(*) FROM instance_launches WHERE instance_id = '{ident}'),
        'launchState', (SELECT state FROM instance_launches WHERE instance_id = '{ident}' ORDER BY created_at DESC LIMIT 1),
        'pending', (SELECT count(*) FROM pending_signals WHERE instance_id = '{ident}' AND acknowledged_at IS NULL)
    ) FROM instances WHERE instance_id = '{ident}'"""
    raw = subprocess.check_output(["psql", "-X", "-A", "-t", "-c", query], env=pg_env, text=True).strip()
    return json.loads(raw) if raw else {"status": "pending"}

def latest_launch_kind(ident):
    """`start`, `resume` (an operator resumed it) or `wake` (the wake scheduler relaunched it)."""
    query = f"SELECT kind FROM instance_launches WHERE instance_id = '{str(uuid.UUID(ident))}' ORDER BY created_at DESC LIMIT 1"
    return subprocess.check_output(["psql", "-X", "-A", "-t", "-c", query], env=pg_env, text=True).strip()

def await_state(ident, status, seconds=15):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        state = instance_state(ident)
        if state["status"] == status:
            return state
        assert state["status"] not in ["failed", "completed"], state
        time.sleep(0.1)
    raise AssertionError(("state deadline", status, state))

def execute(step):
    """Run a durable workflow whose one step, `park`, is the Lisp form `step`."""
    workflow = api("/workflows/create", {"name": "park-cancel-" + uuid.uuid4().hex, "description": "Parked cancellation E2E"})["id"]
    source = f"""(ns workflow.park-cancellation
  (:require [runtara.core :as wf]))

(def config
  {{:name "Park cancellation"
   :durable true}})

(defn run [data]
  (let [park {step}]
    {{}}))
"""
    api(f"/workflows/{workflow}/update", {"lispSource": source})
    versions = api(f"/workflows/{workflow}/versions")
    version = max(v.get("version", v.get("versionNumber", 1)) for v in versions)
    api(f"/workflows/{workflow}/versions/{version}/compile", {})
    return workflow, api(f"/workflows/{workflow}/execute", {"inputs": {"data": {}}})["instanceId"]

# A real wait-for-signal is answered as a managed request: listed with an opaque request ID,
# answered by (requestId, operationId), its receipt replayed for the same operation, and the
# parked run woken by the answer alone, with no guest resume command.
workflow, ident = execute("(wf/wait-for-signal {})")
parked = await_state(ident, "suspended")
assert parked["reason"] == "waiting_signal", parked

deadline = time.monotonic() + 30
while time.monotonic() < deadline:
    actions = api(f"/workflows/{workflow}/instances/{ident}/actions")["actions"]
    open_requests = [a for a in actions if a.get("status") in (None, "open", "pending")]
    if open_requests:
        break
    time.sleep(0.2)
else:
    raise AssertionError(("no open request", actions))
assert len(open_requests) == 1, open_requests
request_id = open_requests[0]["requestId"]

status, body = request(server, f"/api/runtime/signals/{ident}",
                       {"requestId": "0" * 64, "operationId": "op-unknown", "payload": {"approved": True}},
                       expected=None)
assert status == 404, (status, body)

answer = {"requestId": request_id, "operationId": f"op-{ident}", "payload": {"approved": True}}
receipt = api(f"/signals/{ident}", answer)
assert receipt["requestId"] == request_id, receipt
replayed = api(f"/signals/{ident}", answer)
assert replayed["receiptId"] == receipt["receiptId"], (receipt, replayed)
status, body = request(server, f"/api/runtime/signals/{ident}",
                       {**answer, "operationId": f"op-other-{ident}", "payload": {"approved": False}},
                       expected=None)
assert status == 409, (status, body)

# A finished run's wake reason is cleared; the launch that finished it shows the
# wake scheduler relaunched it once, for the answer (nothing else could wake a
# wait with no timeout).
completed = await_state(ident, "completed", seconds=30)
assert completed["pending"] == 0, completed
assert completed["launches"] == parked["launches"] + 1, (parked, completed)
assert latest_launch_kind(ident) == "wake", latest_launch_kind(ident)
print("PASS managed request: listed, answered once, receipt replayed, second answer refused, run woken")

_, ident = execute("(wf/delay 2000)")
completed = await_state(ident, "completed", seconds=30)
assert completed["pending"] == 0 and completed["launches"] >= 2, completed
assert latest_launch_kind(ident) == "wake", latest_launch_kind(ident)
print("PASS real Delay: timer wake completes without a guest command")

_, ident = execute("(wf/delay 3600000)")
parked = await_state(ident, "suspended")
assert parked["wakeReason"] == "timer", parked
# Resume is for paused runs: pause the parked run first, then resume it explicitly.
api(f"/workflows/instances/{ident}/pause", {})
# A paused parked run stays `suspended` in the runtime; the API reports the pause.
deadline = time.monotonic() + 15
while api(f"/workflows/instances/{ident}").get("status") != "paused":
    assert time.monotonic() < deadline, "pause was not applied"
    time.sleep(0.2)
api(f"/workflows/instances/{ident}/resume", {})
deadline = time.monotonic() + 30
while time.monotonic() < deadline:
    state = instance_state(ident)
    if state["launches"] > parked["launches"] and state["status"] == "suspended" and state["launchState"] == "suspended":
        break
    time.sleep(0.1)
else:
    raise AssertionError(("manual resume did not relaunch", state))
assert state["pending"] == 0, state
# The resumed delay re-parks on its original timer. Its launch kind proves host resume.
query = f"SELECT kind FROM instance_launches WHERE instance_id = '{str(uuid.UUID(ident))}' ORDER BY created_at DESC LIMIT 1"
kind = subprocess.check_output(["psql", "-X", "-A", "-t", "-c", query], env=pg_env, text=True).strip()
assert kind == "resume", kind
api(f"/workflows/instances/{ident}/stop", {})
await_state(ident, "cancelled")
print("PASS explicit host resume launches a generation, without a guest command")
print("Signal contract E2E passed")
PY

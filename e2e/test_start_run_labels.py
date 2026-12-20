#!/usr/bin/env python3
"""Start-label HTTP E2E against a running local server and built components.

RUNTARA_API_URL defaults to http://127.0.0.1:17760/api/runtime.
Creates uniquely named test workflows and executions; never reads credentials.
"""
import json
import os
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid

BASE = os.environ.get("RUNTARA_API_URL", "http://127.0.0.1:17760/api/runtime").rstrip("/")


def request(path, body=None, expected=200, headers=None):
    raw = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(BASE + path, data=raw, headers={"Content-Type": "application/json", **(headers or {})})
    try:
        response = urllib.request.urlopen(req, timeout=180)
    except urllib.error.HTTPError as error:
        response = error
    result = json.loads(response.read() or b"{}")
    assert response.status == expected, (path, response.status, result)
    return result


def api(path, body=None, **kwargs):
    result = request(path, body, **kwargs)
    assert result.get("success", True), result
    return result.get("data", result)


def query(workflow, label=None, **filters):
    params = {"workflowId": workflow, "size": 100, **filters}
    if label is not None:
        params["runLabel"] = label
    return api("/executions?" + urllib.parse.urlencode(params))


def create_workflow(wait=False):
    """A workflow that returns {ok: true}, after a signal named `wait` if asked."""
    name = "start-label-e2e-" + uuid.uuid4().hex
    workflow = api("/workflows/create", {"name": name, "description": "Start label E2E"})["id"]
    body = "(let [wait (wf/wait-for-signal)]\n    {:ok true})" if wait else "{:ok true}"
    source = f"""(ns workflow.start-label-e2e
  (:require [runtara.core :as wf]))

(def config
  {{:name {json.dumps(name)}
   :durable true}})

(defn run [data]
  {body})
"""
    api(f"/workflows/{workflow}/update", {"lispSource": source})
    versions = api(f"/workflows/{workflow}/versions")
    version = max(v.get("version", v.get("versionNumber", 1)) for v in versions)
    api(f"/workflows/{workflow}/versions/{version}/compile", {})
    return workflow


def execute(workflow, label=None, key=None):
    body = {"inputs": {"data": {}, "variables": {}}}
    if label is not None:
        body["runLabel"] = label
    return api(f"/workflows/{workflow}/execute", body,
               headers={"Idempotency-Key": key} if key else None)["instanceId"]


def await_status(workflow, instance_id, expected, label, seconds=180):
    deadline = time.monotonic() + seconds
    last = None
    while time.monotonic() < deadline:
        page = query(workflow)
        last = next((row for row in page["content"] if row["id"] == instance_id), None)
        if last:
            assert last.get("runLabel") == label, last
            if last["status"] == expected:
                return last
            assert last["status"] not in {"completed", "failed", "cancelled", "timeout"}, last
        time.sleep(0.2)
    raise AssertionError(("status deadline", expected, last))


def main():
    label = " Order_123:/?% "
    workflow = create_workflow(wait=True)
    first = execute(workflow, label, "label-e2e-first")
    parked = await_status(workflow, first, "suspended", label)
    page = query(workflow, label, status="suspended,running")
    assert page["totalElements"] == 1 and page["content"][0]["id"] == first, page
    assert query(workflow, label.strip())["totalElements"] == 0
    assert query(workflow, label.lower())["totalElements"] == 0
    # Both endpoints expose metadata before completion, including while waiting.
    detail = api(f"/workflows/{workflow}/instances/{first}")
    assert detail["instance"]["runLabel"] == label
    assert execute(workflow, label, "label-e2e-first") == first
    for conflicting in [None, "another-label"]:
        body = {"inputs": {"data": {}, "variables": {}}, "runLabel": conflicting}
        request(f"/workflows/{workflow}/execute", body, expected=409, headers={"Idempotency-Key": "label-e2e-first"})
    second = execute(workflow, label)
    assert second != first
    await_status(workflow, second, "suspended", label)
    pages = [query(workflow, label, page=n, size=1, status="suspended") for n in range(2)]
    assert all(p["totalElements"] == 2 for p in pages), pages
    assert {p["content"][0]["id"] for p in pages} == {first, second}
    # Public upper/lower date bounds are inclusive at the exact creation instant.
    exact_date = query(workflow, label, createdFrom=parked["created"], createdTo=parked["created"])
    assert exact_date["totalElements"] == 1 and exact_date["content"][0]["id"] == first, exact_date
    pending = api(f"/workflows/{workflow}/instances/{first}/pending-input")["pendingInputs"]
    assert pending, "WaitForSignal must publish its exact checkpoint address"
    api(f"/signals/{first}", {"requestId": pending[0]["requestId"], "operationId": str(uuid.uuid4()), "payload": {"approved": True}})
    completed = await_status(workflow, first, "completed", label)
    exact_completion = query(workflow, label, completedFrom=completed["completedAt"], completedTo=completed["completedAt"])
    assert exact_completion["totalElements"] == 1 and exact_completion["content"][0]["id"] == first, exact_completion
    api(f"/workflows/instances/{second}/stop", {})
    await_status(workflow, second, "cancelled", label)
    assert query(workflow, label, status="completed,cancelled")["totalElements"] == 2
    for invalid in ["", " ", "bad\nlabel", "é", "x" * 1025]:
        request(f"/workflows/{workflow}/execute", {"inputs": {"data": {}}, "runLabel": invalid}, expected=400)
        request("/executions?" + urllib.parse.urlencode({"runLabel": invalid}), expected=400)
    plain = create_workflow()
    plain_id = execute(plain)
    await_status(plain, plain_id, "completed", None)
    assert query(plain, label)["totalElements"] == 0
    # The longest label spans the printable alphabet and round-trips exactly.
    longest = "".join(chr(32 + i % 95) for i in range(1024))
    longest_id = execute(plain, longest)
    await_status(plain, longest_id, "completed", longest)
    longest_page = query(plain, longest)
    assert longest_page["totalElements"] == 1 and longest_page["content"][0]["id"] == longest_id, longest_page
    assert api(f"/workflows/{plain}/instances/{longest_id}")["instance"]["runLabel"] == longest
    # Authenticated http-sync accepts valid run labels and rejects invalid ones.
    sync_label = "sync-" + uuid.uuid4().hex
    sync_path = f"/events/http-sync/{plain}?" + urllib.parse.urlencode({"runLabel": sync_label})
    sync_res = request(sync_path, {"rawInput": "caller label"}, expected=200)
    assert sync_res.get("success") is True, sync_res
    assert query(plain, sync_label)["totalElements"] == 1
    request(f"/events/http-sync/{plain}?runLabel=", {}, expected=400)
    # Public webhook endpoints take no run label: anyone may send to them, and a
    # label names a record. The run does not start.
    trigger = api("/triggers", {"workflow_id": plain, "trigger_type": "HTTP", "active": True}, expected=201)
    trigger_id = trigger["id"]
    webhook_path = f"/events/http/{trigger_id}/run?" + urllib.parse.urlencode({"runLabel": label})
    refused = request(webhook_path, {"rawInput": "a sender's label"}, expected=400)
    assert "run label" in refused.get("error", ""), refused
    request(f"/events/http/{trigger_id}/run?runLabel=", {}, expected=400)
    assert query(plain, label)["totalElements"] == 0
    print("PASS: exact start labels, waiting/resume/completion/cancellation, duplicate labels, idempotency conflicts, pagination/date bounds, invalid labels, 1024-byte labels, authenticated sync and public webhook refusal")


if __name__ == "__main__":
    main()

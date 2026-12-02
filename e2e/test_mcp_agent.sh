#!/bin/bash
# E2E Test: MCP agent registration + AI Agent integration
#
# Verifies the MCP agent (runtara-agent-mcp) is correctly registered with the
# runtime catalog, that the McpConnection type is discoverable, and that a
# workflow whose AI Agent names an MCP toolset (`:mcp {:<toolset> ...}`)
# validates.
#
# This is an API-level smoke test — it does NOT execute a workflow end-to-end
# against a real MCP server (that requires a stub server + OpenAI connection).
# What it covers:
#   1. /api/runtime/agents/mcp returns the agent with two capabilities.
#   2. /api/runtime/connections/types/mcp returns the new connection type.
#   3. A Lisp source whose AI Agent has an `:mcp {:linear ...}` toolset
#      validates (no E12x errors).
#
# The JSON graph's mcp.<toolset> edge could point at a step that was not the
# mcp agent (E121), or name one toolset twice (E123). A Lisp `:mcp` toolset is
# a connection only, always served by the mcp agent, so neither can be written.
#
# Prerequisites:
#   - runtara-server running on :7001 with the WASM agents directory configured
#     (RUNTARA_AGENT_COMPONENTS_DIR pointing at the wasm32-wasip1/release dir,
#     built via scripts/build-agent-components.sh).
#   - TENANT_ID env var set (typically org_p0IkAFnrVqVOvQw9 in local dev).

set -e

TENANT_ID="${TENANT_ID:-org_p0IkAFnrVqVOvQw9}"
API_BASE="${API_BASE:-http://127.0.0.1:7001}"

RED='\033[0;31m'
GREEN='\033[0;32m'
NC='\033[0m'

ok() { echo -e "${GREEN}[OK]${NC} $1"; }
fail() { echo -e "${RED}[FAIL]${NC} $1"; exit 1; }

# ── 0. Server reachable ───────────────────────────────────────────────────────
echo "0. GET ${API_BASE}/health"
curl -fsS "${API_BASE}/health" > /dev/null || fail "server not reachable on ${API_BASE}"
ok "server reachable"

# ── 1. Agent registration ─────────────────────────────────────────────────────
echo "1. GET /api/runtime/agents/mcp"
AGENT_JSON=$(curl -fsS -H "X-Org-Id: ${TENANT_ID}" "${API_BASE}/api/runtime/agents/mcp")
echo "${AGENT_JSON}" | python3 -c "
import sys, json
d = json.load(sys.stdin)
assert d['id'] == 'mcp', f\"id mismatch: {d['id']}\"
cap_ids = sorted(c['id'] for c in d['capabilities'])
assert cap_ids == ['mcp-tool-invoke', 'mcp-tool-search'], f\"caps mismatch: {cap_ids}\"
"
ok "mcp agent registered with mcp-tool-search + mcp-tool-invoke"

# ── 2. Connection type ────────────────────────────────────────────────────────
echo "2. GET /api/runtime/connections/types/mcp"
CONN_JSON=$(curl -fsS -H "X-Org-Id: ${TENANT_ID}" "${API_BASE}/api/runtime/connections/types/mcp")
echo "${CONN_JSON}" | python3 -c "
import sys, json
d = json.load(sys.stdin)
ct = d['connectionType']
assert ct['integrationId'] == 'mcp'
field_names = set(ct['formDefinition']['fields'])
expected = {'url', 'auth_mode', 'bearer_token', 'api_key_header', 'api_key_value',
            'extra_headers', 'tool_hints', 'tool_scope'}
missing = expected - field_names
assert not missing, f\"missing fields: {missing}\"
"
ok "McpConnection type registered with url + auth_mode + ..."

# ── 3. Valid :mcp toolset ─────────────────────────────────────────────────────
echo "3. validate: an AI Agent with an :mcp {:linear ...} toolset"
SOURCE=$(cat <<'LISP'
(ns workflow.valid-mcp
  (:require [runtara.core :as wf]))

(def config
  {:name "Valid MCP"})

(defn run [data]
  (let [ai_agent (wf/ai-agent {:connection "conn-openai"
                               :system "x"
                               :user "y"
                               :model "gpt-4o-mini"
                               :max-iterations 3
                               :temperature 0.7
                               :mcp {:linear {:connection "conn-mcp"}}})]
    {:result ai_agent}))
LISP
)
RESP=$(curl -fsS -X POST -H "Content-Type: application/json" -H "X-Org-Id: ${TENANT_ID}" \
  -d "$(jq -nc --arg src "${SOURCE}" '{lispSource: $src}')" \
  "${API_BASE}/api/runtime/workflows/graph/validate")
echo "${RESP}" | python3 -c "
import sys, json
d = json.load(sys.stdin)
mcp_errors = [e for e in d['errors'] if 'E12' in e]
assert not mcp_errors, f\"unexpected MCP errors: {mcp_errors}\"
"
ok "A valid :mcp toolset passes validation"

echo
echo "All MCP agent e2e checks passed."

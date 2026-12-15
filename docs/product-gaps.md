# Product Gaps Fix Plan (P0 & P1)

Status: done. All 11 items landed in `runtara` in `b7a57f3c2` (#568, 2026-12-14),
as one PR rather than the 10 planned below, and the console's part in
`runtarahq/runtara-frontend` `7bcd6f17` (#36, 2026-12-14). Two cross-repo follow-ups
are still open: see "Release & Cross-Repo Checklist". The plan was written against
`main` at `c5aa36e3f`; the problems and designs below are kept as the record of what
was changed and why, and their line numbers refer to that revision.

| Item | Gaps | Status |
|---|---|---|
| 1 | 1, 25, 3 | Fixed in `b7a57f3c2` (#568) |
| 2 | 6, 20 (part 1), 27 | Fixed in `b7a57f3c2` (#568) |
| 3 | 26 | Fixed in `b7a57f3c2` (#568) |
| 4 | 28 | Fixed in `b7a57f3c2` (#568) |
| 5 | 15 | Fixed in `b7a57f3c2` (#568) |
| 6 | 14 | Fixed in `b7a57f3c2` (#568) |
| 7 | 5 | Fixed in `b7a57f3c2` (#568) |
| 8 | 7 | Fixed in `b7a57f3c2` (#568); console copy in frontend #36 |
| 9 | 8 | Fixed in `b7a57f3c2` (#568) |
| 10 | 9 | Fixed in `b7a57f3c2` (#568) |
| 11 | 19 (part 2), 21 | Fixed in `b7a57f3c2` (#568); step inputs and AI step view in frontend #36 |

This plan covers the 11 P0 and P1 items from `runtara-mock-data/docs/runtara-gaps.md`
that belong in `runtara` (plus the exact contract boundaries for follow-up UI work in
`runtarahq/runtara-frontend`). Gap numbers match `runtara-gaps.md`.

## Goal

Close every correctness, operator-experience, and observability gap identified while
building realistic end-to-end workflows, without weakening any of Runtara's security or
architectural boundaries:

- **P0 (items 1–5):** Fix broken decision addressing across concurrent runs (and unlock
  `:on-wait` decision links), fix dropped step `:name` labels on run pages, fix
  nullable required fields in structured AI outputs, stop misreporting unreachable
  upstreams as credential failures, and stop `runtara-server --help` from booting a
  server.
- **P1 (items 6–11):** Eliminate multi-minute recreate stalls from open SSE streams and
  hard startup exits, preserve human-authored fact ordering in decisions, show accurate
  `:on-timeout` fallback semantics, expose decision notes and actor metadata to
  workflows, allow trigger-configured run labels on webhooks, and capture step inputs
  plus complete AI step metadata (`effect`, `connection`, `model`, `usage`).

## Architectural Invariants

Every change in this plan preserves the rules in `AGENTS.md`:

1. **No credentials in guests or run records.** Step inputs, webhook label templates,
   and proxy error messages never carry connection secrets, withheld auth headers, or
   raw `InputAcceptanceContext` blobs.
2. **Static step identity stays static.** Wait `:id` remains a compile-time literal
   (Gap 2 is solved by making decision IDs unique per `(instance_id, signal_id)`, not by
   making `:id` dynamic).
3. **Intake stays isolated.** Trigger-configured run labels require no new database
   grants, no Valkey ACL changes, and no new `ASKED_BY_INTAKE` wire operations.
4. **No `runtara-compiler` changes required.** Every item below is implementable within
   `runtara` against the pinned compiler revision (`d0bb497`).
5. **Forward migrations only & wire compatibility.** Committed SQL migrations are never
   edited. Existing compiled `.wasm` artifacts already stored in the artifact store keep
   working across every additive workflow API change.

---

## Execution Order & PR Slicing

Items are grouped into 10 PRs so quick P0 wins land immediately and shared build
surfaces (`runtara-lisp-component`, `runtara-dsl` / `runtara-validation-wasm`,
`runtara-agent-*`) are touched cleanly without unnecessary rebases.

| PR | Priority | Gaps | Summary | Touches WASM / OpenAPI / Migration |
|---|---|---|---|---|
| **PR 1** | P0 | 6, 20 (p1), 27 | Preserve explicit `:name` on run pages (`lisp_module_steps.rs:305`) | None |
| **PR 2** | P0 | 15 | Handle `--help`, `--version`, and unknown args in `runtara-server` `boot.rs` | None |
| **PR 3** | P0 | 28 | Accurate `SealErrorCode` mapping in `outbound_http` + clean agent error unwrapping | Agent WASM (`http`), `runtara-agent-kit` |
| **PR 4** | P0 | 26 | Support nullable required fields & union `"type"` in `schema_validate.rs` + unify OpenAI path | `runtara-validation-wasm`, Agent WASM (`ai-tools`) |
| **PR 5** | P0 | 1, 25, 3 | Scope `request_id` to `(instance_id, signal_id)`, fix 3 server lookup bugs, expose `decisionId` in `:on-wait` | Postgres migration `062`, `runtara-lisp-component` |
| **PR 6** | P1 | 14 | Close SSE streams on `ShutdownSignal`, bound HTTP drain, wait for expiring engine lease on startup | None |
| **PR 7** | P1 | 5, 7 | Auto-preserve decision fact order (+ `:context-order`) and propagate `:on-timeout` `"fallback"` hint | `runtara-validation-wasm`, `runtara-lisp-component`, OpenAPI (doc) + frontend copy |
| **PR 8** | P1 | 8 | Plumb decision `note`, safe `answeredBy`, and `acceptedAt` via opt-in `:include-meta true` | WIT `runtara-api.wit`, `runtara-api-component`, `runtara-lisp-component`, `runtara-validation-wasm` |
| **PR 9** | P1 | 9 | Trigger-configured `run_label_template` for HTTP webhooks + fix non-child `execution_requests.run_label` | None (JSON `configuration`, OpenAPI docs) |
| **PR 10** | P1 | 19 (p2), 21 | Record bounded step `inputs` in `runtara-lisp-component`, expose `effect` & `connection` on run steps, add `model`/`usage` to AI chat/turn outputs | `runtara-lisp-component`, Agent WASM (`ai-tools`), OpenAPI + frontend AI view |

*Parallelism:* PRs 1, 2, 3, 4, 6, and 9 are completely independent and can land in any
order. PRs 5, 7, 8, and 10 all modify `crates/runtara-lisp-component/src/lib.rs` and are
cleanest when merged sequentially (PR 5 → PR 7 → PR 8 → PR 10).

*Note on Gap 10 (WooCommerce webhook verification):* Already supported in `runtara`
(`crates/runtara-connections/src/webhooks.rs` handles declared `hmacSha256` + `base64`
over `{body}` + `{header:x-wc-webhook-signature}` via `SecretUsage::Verify`). Only
requires adding `webhook_secret` and a `"webhook"` block to
`connections/woocommerce/connection.json` in `runtarahq/runtara-integrations` and
bumping the `INTEGRATIONS` pin.

---

## P0 — Fix Immediately

### 1. Gaps 1 & 25 (+ Gap 3): Unique decision IDs across runs & `:on-wait` `decisionId`

#### Problem

`request_id(signal_id)` in `crates/runtara-core/src/persistence/inputs.rs:188-190`
hashes only `signal_id`:

```rust
pub fn request_id(signal_id: &str) -> String {
    format!("{:x}", Sha256::digest(signal_id.as_bytes()))
}
```

With Lisp durability keys (`<frames>_w`, e.g. `accept-web-order_w`), every run of a
workflow reaching the same wait produces the exact same `request_id`. That causes:

1. **Gap 1 (waiting queue):** `POST /api/runtime/operations/requests/query` sorts
   `asked_at ASC`, returning multiple rows with identical `id`; `/waiting?d=<id>` opens
   the oldest run's decision.
2. **Gap 25 (record page):** `GET /api/runtime/operations/requests/{requestId}` calls
   `get_decision_source` (`crates/runtara-environment/src/operations.rs:294-319`), which
   queries `WHERE r.request_id = $2 ORDER BY r.created_at DESC LIMIT 1`, returning the
   **newest** run's decision instead of the record's own.
3. **Collateral bug — batch submit:** `submit_decisions_batch`
   (`crates/runtara-server/src/api/services/operations.rs:513-525`) deduplicates by
   `item.decision_id`, rejecting two runs of the same wait in one batch as
   `duplicate_decision_id`.
4. **Collateral bug — single submit return DTO:**
   `crates/runtara-server/src/api/services/workflow_runtime.rs:484-490` answers
   `(instance_id, request_id)` correctly, then re-fetches `get_decision_source` without
   `instance_id`, potentially returning another run's decision.
5. **Collateral bug — live SSE observer (`c5b8142b4`):** `LiveInstanceObserver`
   (`crates/runtara-server/src/workers/live_observer.rs:35-43, 95-112, 178-197`) drops
   `instance_id` from `ObservedInput`, and `publish_closed_decision`
   (`crates/runtara-server/src/api/services/live_events.rs:828-887`) looks up only
   `request_id`. If an older wait closes while a newer run is open on the same wait,
   `publish_closed_decision` sees `row.state == "open"` and silently drops
   `decision.closed`.
6. **Gap 3 (`:on-wait`):** `open_wait`
   (`crates/runtara-lisp-component/src/lib.rs:1362-1372`) only returns
   `{ signalId, instanceId, deadlineMs }`, so chat posts cannot link to `/waiting?d=<id>`.

#### Design

1. **Single shared deterministic ID formula (host + guest):**
   - Define `pub fn decision_request_id(instance_id: &str, signal_id: &str) -> String`
     computing lowercase hex `SHA-256(instance_id.as_bytes() || b"\0" || signal_id.as_bytes())`.
   - Using `\0` as separator is unambiguous because `InputRequestSpec::validate()`
     already forbids `\0` in `signal_id` and `instance_id` is a non-NUL UUID/identifier.
   - Keeping it 64-character lowercase hex satisfies the existing DB constraint
     `CHECK (length(request_id) = 64)` (`030_instance_input_requests.sql`), keeps
     `DecisionDto.id == request_id`, stays deterministic across replays, and avoids
     changing WIT/HTTP `register` for Gap 3.
   - Place the pure helper in `runtara-dsl` behind an optional feature
     `decision-id = ["dep:sha2"]` (`sha2 = { workspace = true, optional = true }`),
     enabled by `runtara-core` and `runtara-lisp-component` (both already depend on
     `runtara-dsl`), while staying off for agent WASM crates and
     `runtara-validation-wasm`. Re-export as
     `runtara_core::persistence::inputs::request_id(instance_id: &str, signal_id: &str) -> String`,
     and update `InputRequestSpec::request_id(&self, instance_id: &str) -> String`.

2. **Update all production call sites (6 sites):**
   - `crates/runtara-core/src/persistence/memory/inputs.rs:160` (`register_input`) and
     `:292` (`accept_input`).
   - `crates/runtara-store-postgres/src/inputs.rs:329` (`register_input`) and `:534`
     (`accept_input`).
   - `crates/runtara-environment/src/runner/lifecycle.rs:100`
     (`reconcile_signal_deadlines`).
   - `crates/runtara-environment/src/runtime_host/inputs.rs:107, 124`
     (`poll_managed_input`, `close_managed_input`).

3. **Propagate `instance_id` through decision lookup & live observer paths:**
   - Add `get_decision_source_for_instance(tenant, instance_id, request_id)` in
     `crates/runtara-environment/src/operations.rs` (plus wrappers in
     `environment_client.rs` and `runtime_client.rs`), and use it in:
     - `crates/runtara-server/src/api/services/workflow_runtime.rs:485` (post-answer
       projection).
     - `crates/runtara-server/src/workers/live_observer.rs:35-43, 95-112, 178-197`
       (retain `instance_id` in `LiveInstanceSignal::InputOpened` and `InputClosed`).
     - `crates/runtara-server/src/api/services/live_events.rs:828-887`
       (`publish_decision_by_id`, `publish_closed_decision`) and
       `crates/runtara-server/src/workers/execution_engine.rs:3069-3078`.
   - Keep `get_decision_source(tenant, request_id)` for direct `/operations/requests/{id}`
     and batch submit; once `request_id` is unique per `(instance_id, signal_id)`, it
     resolves uniquely to one row.

4. **Forward PostgreSQL migration (`062_unique_decision_request_ids.sql`):**
   - Location: `crates/runtara-store-postgres/migrations/postgresql/062_unique_decision_request_ids.sql`.
   - Backfill existing rows in `instance_input_requests` using pure PostgreSQL `bytea`
     concatenation (note: `convert_to(..., 'UTF8')` rejects NUL bytes in `text`, so the
     `\0` separator **must** be concatenated as `'\x00'::bytea`; Postgres 11+ built-in
     `sha256(bytea)` requires no `pgcrypto` extension):
     ```sql
     UPDATE instance_input_requests
     SET request_id = encode(
         sha256(
             convert_to(instance_id, 'UTF8')
             || '\x00'::bytea
             || convert_to(signal_id, 'UTF8')
         ),
         'hex'
     )
     WHERE request_id <> encode(
         sha256(
             convert_to(instance_id, 'UTF8')
             || '\x00'::bytea
             || convert_to(signal_id, 'UTF8')
         ),
         'hex'
     );

     DROP INDEX IF EXISTS idx_instance_input_requests_tenant_request;
     CREATE UNIQUE INDEX idx_instance_input_requests_tenant_request
         ON instance_input_requests (tenant_id, request_id);
     ```
   - Verified: no other table has a foreign key referencing `instance_input_requests.request_id`
     (`input_batch_receipts` stores only `response_json`; `instance_input_parks` stores
     `signal_ids TEXT[]`). No `sqlx::query!` macro touches `instance_input_requests`, so
     `.sqlx` offline metadata is unaffected.

5. **Expose `decisionId` in `:on-wait` (Gap 3):**
   - In `crates/runtara-lisp-component/src/lib.rs:1362-1372` (`open_wait`):
     ```rust
     fn open_wait(call: &Call) -> Answer {
         let (signal_id, deadline) = wait_request(call)?;
         let instance_id = INSTANCE.with(|id| id.borrow().clone());
         let decision_id = runtara_dsl::decision_request_id(&instance_id, &signal_id);
         Ok(json!({
             "decisionId": decision_id,
             "signalId": signal_id,
             "instanceId": instance_id,
             "deadlineMs": deadline,
         }))
     }
     ```
   - Works identically on first execution, replay (`first == false`), dry runs, and
     upgrade checks without touching WIT or `/v1/inputs`.

#### Verification

- Update existing `request_id(...)` test callers in `runtara-core`, `runtara-store-postgres`,
  `runtara-environment`, `runtara-workflows`, and `runtara-server`.
- Add regression tests:
  - Two instances registering the same `signal_id` produce distinct `request_id`s; both
    appear in queue query, can be answered together in one `submit_decisions_batch`,
    and closing the older while the newer stays open emits `decision.closed`.
  - Migration `062` test: existing pre-migration rows with duplicate `request_id` across
    two instances migrate cleanly and satisfy the new unique index.
  - Extend `a_wait_tells_someone_it_is_waiting_and_gives_its_timeout_s_value`
    (`crates/runtara-workflows/tests/lisp_component/mod.rs:1276`) to assert
    `decisionId` is present, 64 hex chars, and equals
    `decision_request_id(&instance_id, &signal_id)`.
- Commands:
  - `scripts/build-agent-components.sh`
  - `cargo test -p runtara-dsl -p runtara-core -p runtara-environment -p runtara-server`
  - `cargo test -p runtara-store-postgres --features postgres` (against test DB)
  - `cargo test -p runtara-workflows --test lisp_component`

---

### 2. Gaps 6, 20 (part 1), and 27: Step `:name` dropped on run pages

#### Problem

`crates/runtara-server/src/api/services/lisp_module_steps.rs:290-307` builds
`OrderedWorkflowStep` for the run page. It reads `step.name` into `step_name`, but sets
`named: step.named` verbatim at line 305. In `runtara-compiler`, `step.named` only means
the step's **ID** came from `:id` or a direct `let` binding (used by durability lint
W083). Any step with `{:name "..."}` inside `:on-wait`, inside `when`/`if`, or as the
tail of an inner `let` gets `named: false`, so the console ignores `stepName` and shows
`kindLabel` (`"Http"` / `"Ai Tools"`). The workflow step list already fixed this in
`crates/runtara-dsl/src/lisp_steps/flow_projection.rs:1670-1676`.

#### Design

In `crates/runtara-server/src/api/services/lisp_module_steps.rs:290-307`:

```rust
let explicit_name = step.name.clone().filter(|name| !name.trim().is_empty());
OrderedWorkflowStep {
    ...
    named: step.named || explicit_name.is_some(),
    step_name: explicit_name.unwrap_or_else(|| step.step_id.clone()),
    ...
}
```

- Preserves existing behavior for steps with neither `:name` nor a named ID (`named` stays
  `false`, `step_name` stays `step.step_id`, so existing tests at
  `lisp_module_steps.rs:395-429` and `step_summaries.rs:1765-1768, 2336-2344` stay
  green).
- Blank/whitespace-only `:name` (e.g. `"   "`) does not flip `named` to `true`.

#### Verification

- Add unit tests in `crates/runtara-server/src/api/services/lisp_module_steps.rs` and
  `crates/runtara-server/src/api/handlers/step_summaries.rs` covering:
  - A step with `"named": false, "name": "Ask #order-desk"` (simulating `:on-wait`,
    `when`/`if`, or inner `let` tail) produces `named: true` and
    `stepName: "Ask #order-desk"` for both executed and `not_run` rows.
  - A step with `"named": false, "name": "   "` stays `named: false`.
- Commands: `cargo test -p runtara-server lisp_module_steps step_summaries`

---

### 3. Gap 26: Structured output rejects `null` on required nullable fields

#### Problem

`crates/runtara-dsl/src/schema_validate.rs`:
1. Lines 68–80 reject `Some(Value::Null)` for every key in `required` without checking
   whether the property's schema permits `null`.
2. Line 38 (`schema.get("type").and_then(Value::as_str)`) ignores array-valued `"type"`
   (e.g. `["number", "null"]`), silently skipping type validation for union types.
3. `type_matches` (lines 107–122) has no `"null"` arm.
4. `crates/agents/runtara-agent-ai-tools/src/lib.rs:556-603`
   (`text_completion_openai_structured`) parses raw JSON directly and bypasses
   `structured_response`, while Anthropic, Bedrock, Gemini, `chat_completion`,
   `chat_turn`, and all 4 `vision_to_text` paths call `structured_response`.

This conflicts directly with JSON Schema and with OpenAI strict structured output mode,
which requires every property (including nullable `["<T>", "null"]` fields) to be listed
in `required` (`crates/runtara-ai/src/provider.rs:137-166`).

#### Design

1. **`crates/runtara-dsl/src/schema_validate.rs`:**
   - Add `fn schema_allows_null(schema: &Value) -> bool`:
     - `schema.get("nullable").and_then(Value::as_bool) == Some(true)` → `true`
     - `schema.get("type")`:
       - `Some(Value::String(t))` → `t == "null"`
       - `Some(Value::Array(ts))` → `ts.iter().any(|t| t.as_str() == Some("null"))`
     - `schema.get("anyOf")` / `schema.get("oneOf")` array → any branch satisfies
       `schema_allows_null(branch)`
     - `schema.get("enum")` array → contains `Value::Null`
   - Add `"null" => value.is_null()` to `type_matches` (lines 107–122).
   - Update type checking at lines 38–49 to handle both `Value::String(expected)` and
     `Value::Array(expected_list)` (where `expected_list` contains strings: pass if any
     `type_matches(value, expected)`, else report `expected <a | b>, got <actual>`).
   - For `anyOf` / `oneOf` (when `type` is absent): if a value is non-null, check if at
     least one branch passes `validate_value` with zero errors (for `oneOf`, still keep
     validation lightweight: pass if any branch matches, or report a clear mismatch).
   - In the `required` loop (lines 68–80):
     - `None` → still error `"required property \`{name}\` is missing"`.
     - `Some(Value::Null)` → look up `properties.get(*name)`. Only report
       `"required property \`{name}\` is null"` when the property schema is missing or
       `!schema_allows_null(prop_schema)`.
   - Keep existing `optional_property_may_be_absent_or_null` behavior (lines 89–91) so
     optional properties may still be `null` or omitted without breaking existing callers.

2. **`crates/agents/runtara-agent-ai-tools/src/lib.rs:556-603`:**
   - Route `text_completion_openai_structured` through `structured_response(&content, schema)?`
     instead of ad-hoc `serde_json::from_str`, so all providers share identical
     structured-output validation and error codes (`AI_STRUCTURED_OUTPUT_INVALID` /
     `AI_STRUCTURED_OUTPUT_SCHEMA_MISMATCH`). Verify existing test at line 3478
     (`OPENAI_INVALID_RESPONSE`)—it tests `openai_extract_content`, not structured JSON
     parsing; update if needed.

#### Verification

- Add unit tests in `crates/runtara-dsl/src/schema_validate.rs`:
  - Required property with `"type": ["number", "null"]` accepts both `null` and `42`,
    and rejects `"not-a-number"` (verifying array-type enforcement too).
  - Required property with `"nullable": true`, `"type": "null"`, `"anyOf": [{"type": "string"}, {"type": "null"}]`, or `"oneOf"` accepts `null`.
  - Required property with `"type": "number"` still rejects `null` (preserves
    `required_null_property_is_reported_once`).
- Add test in `crates/agents/runtara-agent-ai-tools/src/lib.rs` for nullable required
  fields through `structured_response` and OpenAI structured output.
- Commands:
  - `cargo test -p runtara-dsl schema_validate`
  - `cargo test -p runtara-agent-ai-tools`
  - `wasm-pack build crates/runtara-validation-wasm --target web`
  - `scripts/build-agent-components.sh`

---

### 4. Gap 28: Unreachable upstream reported as a credentials failure

#### Problem

`map_sealed_send_error` (`crates/runtara-environment/src/outbound_http/mod.rs:959-999`)
returns `"error": "The request was not sent with the connection's credentials"` for
**every** `SealErrorCode` (including `UpstreamConnect`, `UpstreamTls`,
`UpstreamTimeout`, `UpstreamReset`). Then `runtara-agent-http`
(`crates/agents/runtara-agent-http/src/lib.rs:541-561`) formats the raw 502 JSON body
verbatim as `HTTP 502: {"code":"SEAL_UPSTREAM_CONNECT",...}`, and
`runtara-agent-kit::http::decode_proxy_error`
(`crates/runtara-agent-kit/src/http.rs:339-391`) ignores all `SEAL_*` codes.

#### Design

1. **Accurate status & message mapping in `crates/runtara-environment/src/outbound_http/mod.rs:959-999`:**
   Map all `SealErrorCode` variants (with `_` catch-all since `ErrorCode` is
   `#[non_exhaustive]`) to accurate, secret-free messages and HTTP statuses:

   | `SealErrorCode` | HTTP Status | `"error"` message | Retryable |
   |---|---|---|---|
   | `UpstreamConnect` | `502` | `"Could not connect to upstream service"` | Yes |
   | `UpstreamTls` | `502` | `"TLS handshake with upstream service failed"` | Yes |
   | `UpstreamTimeout` | `504` | `"Upstream service timed out"` | Yes |
   | `UpstreamReset` | `502` | `"Upstream service closed the connection unexpectedly"` | Yes |
   | `ResponseTooLarge` | `502` | `"Upstream response exceeds byte limit"` | No |
   | `ResponseUnparseable` | `502` | `"Upstream returned an unparseable HTTP response"` | No |
   | `BodyTooLarge` | `413` | `"Request body exceeds maximum allowed size"` | No |
   | `LimitExceeded` | `429` | `"Connection request rate limit exceeded"` | Yes |
   | `PolicyDenied` \| `DestinationRefused` | `403` | `"Request destination is not permitted by the connection's credential policy"` | No |
   | `OpenFailed` \| `KeysetUnknown` \| `KeysUnavailable` | `502` | `"Could not open the connection's sealed credentials"` | `KeysUnavailable` only |
   | `CallerDenied` | `403` | `"Caller is not authorized to use the connection's credentials"` | No |
   | `BadRequest` \| `Conflict` | `400` | `"Outbound request was rejected before sending"` | No |
   | `Transport` \| `Internal` \| `_` | `502` | `"Credential proxy failed to send the request"` | `Transport` only |

   Keep `"code": format!("SEAL_{}", error.code.as_str())` and `"connection_id"` in the
   JSON body, and keep full `error.detail` in host `tracing::warn!` only (never sent to
   guests).

2. **Clean proxy error unwrapping in `crates/agents/runtara-agent-http/src/lib.rs:541-579`:**
   - Parse JSON response body for `{"code": "SEAL_*", "error": "..."}` (and
     `CREDENTIAL_RESOLUTION_FAILED`, `CONNECTION_NOT_FOUND`, `RESPONSE_TOO_LARGE`).
   - When a proxy error envelope is detected (even before `HTTP {status_code}: {raw_json}`):
     - Use the proxy's `"code"` directly as `AgentError.code` (e.g.
       `SEAL_UPSTREAM_CONNECT`, `SEAL_UPSTREAM_TIMEOUT`, `SEAL_POLICY_DENIED`).
     - Use the clean human `"error"` string as `AgentError.message` (no raw JSON dump!).
     - Classify transient vs permanent accurately: `SEAL_UPSTREAM_CONNECT`,
       `SEAL_UPSTREAM_TLS`, `SEAL_UPSTREAM_TIMEOUT`, `SEAL_UPSTREAM_RESET`,
       `SEAL_LIMIT_EXCEEDED`, `SEAL_KEYS_UNAVAILABLE`, `SEAL_TRANSPORT` →
       `AgentError::transient(...)`; policy/auth/bad-request/size errors →
       `AgentError::permanent(...)`.
   - Note: proxy-originated errors (`SEAL_*`, `CONNECTION_NOT_FOUND`,
     `CREDENTIAL_RESOLUTION_FAILED`) mean no HTTP response arrived from the upstream at
     all; consider whether `fail_on_error: false` should still fail on proxy transport
     errors (consistent with `NETWORK_ERROR` at line 528, which already returns `Err`
     regardless of `fail_on_error`).

3. **Unwrap `SEAL_*` in `crates/runtara-agent-kit/src/http.rs:339-391` (`decode_proxy_error`):**
   - Handle `"SEAL_*"` codes alongside `"CREDENTIAL_RESOLUTION_FAILED"`,
     `"CONNECTION_NOT_FOUND"`, and `"RESPONSE_TOO_LARGE"` so all vendor connectors in
     `runtara-integrations` also surface clean messages and accurate retryability.

#### Verification

- Add unit tests in:
  - `crates/runtara-environment/src/outbound_http/mod.rs` covering every `SealErrorCode`
    category (`UpstreamConnect`, `UpstreamTimeout`, `PolicyDenied`, `OpenFailed`,
    `LimitExceeded`, `BodyTooLarge`).
  - `crates/agents/runtara-agent-http/src/lib.rs` asserting `SEAL_UPSTREAM_CONNECT`
    produces transient error code `SEAL_UPSTREAM_CONNECT` and clean message without raw
    JSON.
  - `crates/runtara-agent-kit/src/lib.rs` extending `http_too_large_and_proxy_error_decoding`.
- Commands:
  - `cargo test -p runtara-environment outbound_http`
  - `cargo test -p runtara-agent-http -p runtara-agent-kit`
  - `scripts/build-agent-components.sh`

---

### 5. Gap 15: `runtara-server --help` boots a server

#### Problem

`crates/runtara-server/src/boot.rs:21-112` sequentially checks 7 subcommand parsers
(covering 8 verbs: `publish-release`, `migrate-tenant`, `seal-keys`,
`destroy-seal-keys`, `invite`, `members`, `tenants`, `oauth-apps`). When none match,
all CLI arguments (`--help`, `-h`, `--version`, `-V`, typos) are silently ignored and
the process connects to `RUNTARA_SERVER_DATABASE_URL`, runs migrations, and boots the
server.

#### Design

1. Extract a pure, unit-testable `enum TopLevelArg` and
   `fn parse_top_level(args: impl IntoIterator<Item = OsString>) -> Result<TopLevelArg, String>`
   in `crates/runtara-server/src/boot.rs`, evaluated **before** any DB or environment
   variable access:
   - `argv[1]` absent → `TopLevelArg::Serve` (current default behavior, preserving zero-arg
     `exec runtara-server` across `start.sh`, `docker-compose*.yml`, and `scripts/`).
   - `"-h" | "--help" | "help"` → `TopLevelArg::Help` → print concise usage listing all
     8 subcommands (`publish-release`, `migrate-tenant`, `seal-keys`,
     `destroy-seal-keys`, `invite`, `members`, `tenants`, `oauth-apps`), `--help`,
     `--version`, and key role env var (`RUNTARA_ROLE`) to stdout; return `Ok(())`
     (exit 0).
   - `"-V" | "--version"` → `TopLevelArg::Version` → print
     `runtara-server <crate::release_version::version()>` to stdout; return `Ok(())`
     (exit 0).
   - Any of the 8 known subcommand verbs → `TopLevelArg::Subcommand` → dispatch to the
     existing subcommand parsers (unchanged).
   - Anything else → `Err(format!("unknown command or flag: {arg}\n\n{USAGE}"))` →
     print to stderr and `std::process::exit(2)` (matching `runtara-executor` and
     `runtara-run`).
2. Keep `ServerOptions` host-binary support intact (if `boot::run` is called directly
   from a host binary, it still runs `parse_top_level(std::env::args_os())`).

#### Verification

- Unit tests in `crates/runtara-server/src/boot.rs` for: no args (`Serve`), `-h`,
  `--help`, `help`, `-V`, `--version`, each of the 8 subcommands, and unknown flags
  (`--bogus`, `start`).
- Smoke check: `cargo run -p runtara-server -- --help` and `--version` exit 0 without
  `RUNTARA_SERVER_DATABASE_URL` set; `--unknown` exits 2.
- Commands: `cargo test -p runtara-server boot`

---

## P1 — High-Value Product & Operational Improvements

### 6. Gap 14: Clean SSE shutdown & bounded startup engine lease wait

#### Problem

`engine_members` lease TTL is `30s` (`crates/runtara-server/src/peers/members.rs:20-22`)
and graceful `SIGTERM` *does* call `leave()`. Recreating the server still stalls for
~1–2 minutes because of two issues:

1. `get_live_stream` (`crates/runtara-server/src/api/handlers/live.rs:243-408`) never
   observes `ShutdownSignal`. With any console tab open, `axum::serve(...).with_graceful_shutdown(...)`
   (`crates/runtara-server/src/server.rs:2045-2049`) blocks until Docker's
   `stop_grace_period: 40s` sends `SIGKILL`, which prevents `members::leave()` from
   running.
2. On startup (`crates/runtara-server/src/server.rs:3455-3467`), `may_join` calls
   `std::process::exit(1)` immediately on the first conflict instead of waiting out an
   expiring 30s lease after a crash or `SIGKILL`.

#### Design

1. **Close SSE streams on shutdown (`live.rs` + `server.rs`):**
   - Add `pub shutdown: ShutdownSignal` to `AppState` (`server.rs:467-510`, with
     `FromRef<AppState> for ShutdownSignal`) and `ApiParts` (`server.rs:751-790`),
     populated in both `start_as_api` (`server.rs:2602-2617`) and `start_as_platform`
     (`server.rs:4229-4245`), plus `TestLiveState` (`live.rs:574-619`).
   - In `get_live_stream` (`live.rs:243-408`):
     - Extract `State(shutdown): State<ShutdownSignal>`.
     - Return `503 Service Unavailable` (or close stream immediately) if
       `shutdown.is_shutting_down()` before opening the stream.
     - Pin `let shutdown_fut = shutdown.wait(); tokio::pin!(shutdown_fut);` once before
       the `loop` (`live.rs:354`), and add `_ = &mut shutdown_fut => break,` as a
       `biased` arm in `tokio::select!`. (Pinning once avoids reallocating `Notified` per
       event and closes any missed-wakeup race.)
   - In `serve_public` (`server.rs:2045-2054`), wrap post-signal draining of
     `public_server` with a bounded timeout (e.g. `10s`) after `shutdown_signal` fires,
     so a hung non-SSE HTTP client can never starve `drain_intake()` / `members::leave()`.

2. **Bounded startup lease wait (`peers/members.rs` + `server.rs`):**
   - Extract `pub async fn wait_to_join(pool: &PgPool, me: &Me, sharing: Sharing, max_wait: Duration, poll_interval: Duration, shutdown: ShutdownSignal) -> Result<(), String>` in
     `crates/runtara-server/src/peers/members.rs`:
     - Calls `live_peers(pool, &me.id)` and `may_join(me, &peers, sharing)`.
     - On `Ok(())`, calls `join(pool, me)` and returns `Ok(())`.
     - On `Err(why)`, logs once (`tracing::warn!("waiting up to {}s for previous engine lease to expire: {why}", max_wait.as_secs())`), then loops with `tokio::select!` on `tokio::time::sleep(poll_interval)` (e.g. `1s`) and `shutdown.clone().wait()` until `max_wait` (`LEASE + Duration::from_secs(5)` = `35s`) elapses, then returns `Err(why)`.
     - Also runs `forget_the_dead` once expired peers age out.
   - Wire `server.rs:3455-3467` to call `wait_to_join` (passing a `ShutdownSignal` wired
     to `wait_for_shutdown_signal()` so `SIGTERM` during the startup wait exits cleanly
     instead of hanging).

#### Verification

- Unit test in `crates/runtara-server/src/api/handlers/live.rs`: open an SSE stream,
  trigger `ShutdownSignal`, assert the stream closes promptly (<200ms) and
  `StreamDisconnectGuard` cleans up.
- Unit/integration test in `crates/runtara-server/src/peers/members.rs`: `wait_to_join`
  succeeds as soon as a conflicting peer leaves or expires within `max_wait`, fails
  after `max_wait` if peer keeps renewing, and aborts immediately when `ShutdownSignal`
  triggers.
- Commands: `cargo test -p runtara-server live members`

---

### 7. Gap 5: Preserve decision fact order automatically + optional `:context-order`

#### Problem

The server already respects `metadata["context_order"]`
(`crates/runtara-server/src/api/services/workflow_runtime.rs:869-899`,
`crates/runtara-server/src/api/services/operations.rs:167-173`), falling back to
alphabetical sorting when absent. However:
1. `crates/runtara-dsl/src/lisp_steps/read.rs:396-423` (`wait_action`) rejects any key
   outside `["key", "correlation", "context"]`.
2. `crates/runtara-workflows/src/lisp_forms.rs:408-419` skips `self.wait(call)` whenever
   `:on-wait` and `:on-timeout` are absent, and never extracts source order from
   `action.context`.
3. `crates/runtara-lisp-component/src/lib.rs:792, 1328-1360` decodes `action.context`
   into a `BTreeMap` (`serde_json::Map` without `preserve_order`) and never emits
   `"context_order"` in the wait descriptor.

#### Design

1. **Automatic source-order extraction in `crates/runtara-workflows/src/lisp_forms.rs`:**
   - Verified in `runtara-lisp` / `runtara-lisp-forms` (`d0bb497`): map literals lower to
     `GExpr::Entries { entries: Vec<(GExpr, GExpr)> }` in **exact source order**.
   - In `RuntaraForms::expand` (`lisp_forms.rs:408-419`), route **all**
     `runtara.core/wait-for-signal` calls through `self.wait(call)` (when `:on-wait` and
     `:on-timeout` are both absent, `self.wait` produces the exact same step group as
     before).
   - In `self.wait(call)`, inspect `wait.input` → `"action"` entry. If `"action"` is a
     `GExpr::Entries`:
     - If `"context-order"` is already explicitly present, leave it untouched.
     - Else if `"context"` is a `GExpr::Entries { entries }`, extract each static key
       (`GExpr::Kw { name }` or `GExpr::Lit { value: Value::String(s) }`, deduplicating
       while preserving order) into a `GExpr::Lit { value: Value::Array(...) }` and
       insert `("context-order", ...)` into the `"action"` `GExpr::Entries`.
     - If `"context"` or `"action"` is a dynamic expression, skip auto-extraction (the
       author can still pass explicit `:context-order`).

2. **Explicit `:context-order` in DSL (`crates/runtara-dsl/src/lisp_steps/`):**
   - Add `pub context_order: Option<Box<Spanned<E>>>` (accepting a vector literal or
     expression of strings/keywords, e.g. `[:customer :total :po-url]` or
     `["Customer" "Total"]`) to `LispWaitForSignalAction` (`model.rs:172-177`).
   - Accept `"context-order"` in `wait_action` (`read.rs:396-423`).
   - Update all exhaustive constructors/matchers of `LispWaitForSignalAction`:
     - `crates/runtara-dsl/src/lisp_steps/read.rs:402`
     - `crates/runtara-dsl/src/lisp_steps/kernel.rs:247, 1038`
     - `crates/runtara-dsl/src/lisp_steps/ui_edits.rs:3758, 3766, 3775, 3786`
     - `crates/runtara-dsl/src/lisp_steps/write.rs:347-373` (round-trip `:context-order`)
     - `crates/runtara-dsl/src/lisp_steps/flow_projection.rs:2573` (if projected)

3. **Forward in runtime module (`crates/runtara-lisp-component/src/lib.rs:1328-1360`):**
   - In `wait_request`, include `"context_order": action["context-order"]` (falling back
     to `action["context_order"]` if passed dynamically) in the descriptor JSON whenever
     it is an array.

#### Verification

- Unit tests in `crates/runtara-dsl` (parse + round-trip `:context-order`),
  `crates/runtara-workflows` (auto-extracted order from `:context {:z 1 :a 2 :m 3}` on
  both plain waits and waits with `:on-wait`, plus explicit `:context-order` override),
  and `crates/runtara-server` (decision DTO renders facts in `["z", "a", "m"]` order).
- Commands:
  - `cargo test -p runtara-dsl -p runtara-validation-wasm -p runtara-workflows`
  - `wasm-pack build crates/runtara-validation-wasm --target web`
  - `scripts/build-agent-components.sh`
  - `cargo test -p runtara-workflows --test lisp_component`

---

### 8. Gap 7: Accurate `:on-timeout` fallback indicator on decision page

#### Problem

`crates/runtara-workflows/src/lisp_forms.rs:301-365` strips `:on-timeout` before
lowering, `crates/runtara-lisp-component/src/lib.rs:1351` hardcodes
`"on_timeout": "fail"`, and `project_decision_dto`
(`crates/runtara-server/src/api/services/workflow_runtime.rs:935-944`) emits `"fail"` on
`DecisionDeadlineDto.on_timeout`, causing the console to display *"this step fails and
the run stops"* even when the workflow handles timeout gracefully.

#### Design

**Key persistence invariant:** In `runtara-core` / `runtara-store-postgres`, only
`ActionTimeoutBehavior::Remind` stays open past deadline; anything else expires and
delivers `Closed("expired")` → `WAIT_TIMEOUT` so the Lisp `:on-timeout` handler runs.
Keeping the DB column `on_timeout = 'fail'` preserves expiry semantics with **zero DB
migration**, while carrying `"fallback"` in `spec.metadata["on_timeout"]`.

1. **Compiler lowering (`crates/runtara-workflows/src/lisp_forms.rs:295-366`):**
   - Compute `on_timeout: Option<GExpr>` (lines 344–349) **before** cloning `waited`
     into `body` (line 308) and before cloning `wait.input` into `wait-request` (line
     323).
   - When `on_timeout.is_some()`, inject `"__on_timeout": "fallback"` into `wait.input`
     (pushing onto `GExpr::Entries`, inserting into `GExpr::Lit(Object)`, or wrapping a
     dynamic expression with `PureExprOp::Assoc`). Because this happens before cloning,
     both `:on-wait` registrations (`wait-request`) and direct `wait-for-signal`
     registrations carry the hint.

2. **Runtime descriptor (`crates/runtara-lisp-component/src/lib.rs:1328-1360`):**
   - Read `call.input["__on_timeout"].as_str()`: emit `"on_timeout": "fallback"` when
     `"fallback"`, else `"fail"`.
   - Verified in `crates/runtara-core/src/persistence/inputs.rs:130-133`:
     `InputRequestSpec::from_descriptor` maps `Some("fallback")` → `ActionTimeoutBehavior::Fail`
     (passes Postgres `CHECK (on_timeout IN ('fail', 'remind'))` and expires normally at
     deadline), while preserving `"on_timeout": "fallback"` verbatim inside
     `spec.metadata`.

3. **Server projection (`crates/runtara-server/src/api/services/workflow_runtime.rs:935-944`):**
   - `DecisionDeadlineDto.on_timeout` is already a `String` (`workflow_runtime.rs:200-205`).
   - In `project_decision_dto`:
     - If `on_timeout_str == "remind"` or `metadata["on_timeout"] == "remind"` → `"remind"`.
     - Else if `metadata["on_timeout"] == "fallback"` → `"fallback"`.
     - Else → `"fail"`.
   - Update OpenAPI doc comment on `DecisionDeadlineDto.on_timeout` to list
     `"fail" | "remind" | "fallback"`.

4. **Cross-repo follow-up (`runtarahq/runtara-frontend`):**
   - When `decision.deadline.onTimeout === "fallback"`, render copy explaining that at
     deadline the wait times out and the workflow continues with its fallback value
     instead of failing the run.

#### Verification

- Unit test in `crates/runtara-workflows` confirming descriptor has
  `"on_timeout": "fallback"` both with and without `:on-wait`, and that the wait still
  expires and evaluates the `:on-timeout` fallback at deadline.
- Unit test in `crates/runtara-server/src/api/services/workflow_runtime.rs` asserting
  `DecisionDeadlineDto.on_timeout == "fallback"` when metadata has
  `"on_timeout": "fallback"`, and `"fail"` otherwise.
- Commands:
  - `scripts/build-agent-components.sh`
  - `cargo test -p runtara-workflows --test lisp_component`
  - `cargo test -p runtara-server workflow_runtime`

---

### 9. Gap 8: Pass decision `note`, safe `answeredBy`, and `acceptedAt` to workflows

#### Problem

`InputReceipt` (`crates/runtara-core/src/persistence/inputs.rs:217-237`) already stores
`note: Option<String>`, `answered_by: Option<String>`, `accepted_at: DateTime<Utc>`, and
`acceptance_context` (which for user answers holds
`{"source": "user", "principal": user_id, "scope": {"tenantId", "userId", "name", "email"}}`,
`crates/runtara-server/src/runtime_client.rs:553-563`). However,
`crates/runtara-environment/src/runtime_host/inputs.rs:10-16` drops everything except
`receipt.payload`.

#### Design

1. **Safe host-side actor extraction (never expose raw `acceptance_context`):**
   - Define `pub struct InputActor { pub id: String, pub name: Option<String>, pub email: Option<String> }` (camelCase JSON: `{ id, name?, email? }`).
   - Extract on the host (`crates/runtara-environment/src/runtime_host/inputs.rs` and
     `run_upgrade.rs`) from `receipt.answered_by` and `receipt.acceptance_context` (only
     when `source == "user"`, reading `scope.userId`, `scope.name`, `scope.email`—never
     passing `tenantId`, `caller_payload`, or raw context bytes to guests). If
     `answered_by` is set without `acceptance_context`, emit `InputActor { id, name: None, email: None }`.

2. **Backwards-compatible workflow API (`:include-meta true`):**
   - Existing workflows destructure `(wf/wait-for-signal ...)` directly against
     `:response-schema` fields (e.g. `(:decision answer)`), so the default return value
     **must stay unchanged**.
   - Add an opt-in boolean option `:include-meta` on `wf/wait-for-signal` (accepted in
     either the 1-map input or 2-map options, matching `options_with_map` in
     `crates/runtara-dsl/src/lisp_steps/read.rs:448`).
   - When `:include-meta true`, `wait_for_signal` returns:
     ```json
     {
       "value": <original payload>,
       "note": "<optional string or null>",
       "answeredBy": { "id": "...", "name": "...", "email": "..." },
       "acceptedAt": "2026-12-14T13:00:00Z"
     }
     ```
     (CamelCase keys match `open_wait`'s `signalId`, `instanceId`, `deadlineMs`.)
   - When omitted or `false`, returns `<original payload>` unchanged.

3. **Full data path across layers (strictly additive on HTTP `/v1/inputs`):**

   | Layer | File | Change |
   |---|---|---|
   | Workflow API wire | `crates/runtara-workflow-api/src/signals.rs:36-45` | Add `#[serde(default, skip_serializing_if = "Option::is_none")]` fields `note`, `answered_by` (`InputActor`), `accepted_at` (`String` RFC3339) to `InputRead::Accepted`. Because `InputRead` has no `deny_unknown_fields`, already-compiled deployed `.wasm` artifacts ignore the new fields safely. |
   | Runtime host enum | `crates/runtara-component-host/src/runtime_host.rs:25-39` | Replace `Accepted(Vec<u8>)` with `Accepted(AcceptedInput)` containing `payload: Vec<u8>`, `note: Option<String>`, `answered_by: Option<InputActor>`, `accepted_at: Option<String>`. |
   | Environment host | `crates/runtara-environment/src/runtime_host/inputs.rs:10-16` | Populate `AcceptedInput` from `InputReceipt` using safe actor extraction. |
   | Run upgrade snapshot | `crates/runtara-environment/src/run_upgrade.rs:696-715, 1322-1342` & `crates/runtara-component-host/src/upgrade_check.rs:49-58, 559-580` | Select `note, answered_by, accepted_at, acceptance_context` in `run_upgrade.rs:1323`; add `#[serde(default)]` optional metadata fields to `SeededInput::Accepted`. |
   | Workflow API backend | `crates/runtara-component-host/src/api_launches.rs:1224-1235` | Map `AcceptedInput` → `InputRead::Accepted { value, note, answered_by, accepted_at }`. |
   | WIT contract | `crates/runtara-wit/wit-p3/api/runtara-api.wit:168-186` | Add `record input-actor { id: string, name: option<string>, email: option<string> }` and `record input-accepted { value: list<u8>, note: option<string>, answered-by: option<input-actor>, accepted-at: option<string> }`; change `accepted(list<u8>)` → `accepted(input-accepted)`. (Internal between composed `runtara-api-component` and `runtara-lisp-component`; old deployed artifacts already embed their matching `runtara-api-component`.) |
   | API component | `crates/runtara-api-component/src/lib.rs:284-297` | Forward `wire::InputRead::Accepted` fields into `inputs::InputAccepted`. |
   | Lisp runtime component | `crates/runtara-lisp-component/src/lib.rs:1377-1420` | Update **both** `inputs::poll` (L1398) and `inputs::close` (L1414) `Accepted` arms: check `include-meta` in `call.input` / `call.options`; wrap in `{ value, note, answeredBy, acceptedAt }` when `true`, else return `outcome_json(&accepted.value)`. |
   | DSL + Validation WASM | `crates/runtara-dsl/src/lisp_steps/{read.rs:640-709, model.rs:186-199, write.rs:635-678, kernel.rs, ui_edits.rs}` | Allow `:include-meta` boolean option on `wf/wait-for-signal` and round-trip it. |
   | Dry run host | `crates/runtara-component-host/src/dry_run/mod.rs:590-680` | Keep plain value mocks returning `note: None, answered_by: None, accepted_at: Some(virtual_clock)`. Optionally recognize an explicit envelope `{"__meta": {"note": ..., "answeredBy": ...}, "value": ...}` (or dedicated signal mock fields) stripped **before** `schema::check(schema, &value)` so dry runs can test `:include-meta true` workflows cleanly without colliding with user schema keys. |

#### Verification

- Update test doubles (`managed_inputs.rs`, `direct_wasm_execute.rs`,
  `runtime_host/inputs.rs`, `dry_run/mod.rs`, `workflow-api/src/server/tests.rs`).
- Add end-to-end tests:
  - Wait without `:include-meta` returns raw payload unchanged (backwards compatibility).
  - Wait with `:include-meta true` returns `{ value, note, answeredBy: { id, name, email }, acceptedAt }`, including when answered just before deadline (`inputs::close` race path) and across parked run upgrade (`run_upgrade`).
  - Verify `tenantId` / raw `acceptance_context` never leaks to the guest.
- Commands:
  - `scripts/build-agent-components.sh` (rebuilds both `runtara-api-component` and `runtara-lisp-component`)
  - `wasm-pack build crates/runtara-validation-wasm --target web`
  - `cargo test -p runtara-dsl -p runtara-workflow-api -p runtara-component-host -p runtara-environment`
  - `cargo test -p runtara-workflows --test lisp_component --test direct_wasm_execute`

---

### 10. Gap 9: Trigger-configured `run_label_template` for webhook runs

#### Problem

Public `?runLabel=` is intentionally refused in
`crates/runtara-server/src/api/handlers/events.rs:76-85` to prevent unauthenticated
callers from spoofing or colliding with workflow records. However, authenticated authors
cannot configure a static or payload-derived run label on an HTTP trigger either, forcing
wrapper receiver workflows (`control/start`) or leaving webhook runs unlabelled.

Additionally, an audit of `crates/runtara-server/src/workers/execution_outbox.rs:986`
found a latent bug: `.bind(child.and(event.run_label.as_deref()))` stores `NULL` in
`execution_requests.run_label` for **all** non-child runs, hiding labels on queued,
expired, or `label_refused` top-level runs.

#### Design

1. **Label template helpers in `crates/runtara-connections/src/webhooks.rs`:**
   - Reuse the existing `Request` + brace-placeholder parser (`{field:/json/pointer}`,
     `{header:NAME}`, `|` fallbacks) in `webhooks.rs:204-289` (`runtara-server`,
     including the `intake` role, already depends on `runtara_connections::webhooks`).
   - Expose two public helpers:
     - `pub fn validate_label_template(template: &str) -> Result<(), String>`: checks
       non-empty, balanced braces, valid `{field:/...}` (pointer starts with `/`) and
       `{header:...}` placeholders, **rejects `{body}`** (prevents megabyte/binary
       bodies from entering `run_label`), and checks static literal segments are
       printable ASCII (matching `runtara_dsl::run_label`).
     - `pub fn render_label_template(template: &str, request: &Request<'_>) -> Result<String, String>`:
       renders into a UTF-8 `String` bounded to `MAX_RUN_LABEL_LENGTH` (1024 bytes).

2. **Trigger configuration validation (`crates/runtara-server/src/api/services/triggers.rs`):**
   - Support optional `configuration.run_label_template: String` (stored in existing
     `invocation_trigger.configuration` JSONB—**no DB migration needed**).
   - Validate in `validate_configuration` (`services/triggers.rs:111-147`) for
     `TriggerType::Http` using `validate_label_template`.
   - **Fix latent validation bypass in `update_trigger` (`services/triggers.rs:86-90`):**
     Currently `validate_configuration` is skipped when `request.trigger_type` is `None`
     even if `request.configuration` is `Some(...)`. Resolve the effective trigger type
     (from existing trigger when `request.trigger_type.is_none()`) whenever
     `request.configuration.is_some()`.

3. **Render safely in `capture_http_event` (`crates/runtara-server/src/api/handlers/events.rs`):**
   - Keep `RunLabelQuery::refused_publicly()` at lines 83–85 intact.
   - Evaluate `trigger.configuration["run_label_template"]` **only after** webhook
     verification (`check.check(...)`, lines 185–209) succeeds.
   - Build a sanitized header map for `webhooks::Request` with `WITHHELD_HEADERS`
     (`authorization`, `cookie`, `proxy-authorization`, `events.rs:515`) and `withheld`
     (returned by `check.check`) **removed**, so a template can never copy a secret
     header into `instances.run_label`. Pass `with_fields(parsed_body["fields"].clone())`
     for `multipart/form-data` (matching `webhook_verification.rs:37-39`), or
     `with_fields(parsed_body.clone())` for JSON bodies.
   - Normalize the rendered string with `runtara_dsl::run_label::normalize_run_label`.
   - **Missing/invalid rendered value policy:** Return `400 Bad Request`
     (`invalid_run_label`) when a configured `run_label_template` fails to render or
     normalizes invalidly (prevents silently enqueuing an unlabelled run that would
     bypass record dedup or fail asynchronously with `label_refused`).
   - Pass `run_label` into:
     - `SyncRequest { run_label, ... }` (`events.rs:320-326`)—`wire::RunSyncForAnyone`
       already carries `run_label: Option<String>` (`wire.rs:293`, in `ASKED_BY_INTAKE`).
     - `TriggerEvent::http_event(..., run_label)` (`events.rs:350-361`,
       `trigger_event.rs:193-226`).

4. **Fix non-child `execution_requests.run_label` (`crates/runtara-server/src/workers/execution_outbox.rs:986`):**
   - Change `.bind(child.and(event.run_label.as_deref()))` to
     `.bind(event.run_label.as_deref())`.
   - Verified safe against existing constraints: `20260927000100_execution_request_parent.sql`
     only checks `octet_length(run_label) BETWEEN 1 AND 1024`, and
     `20260927000101_execution_request_parent_indexes.sql`'s unique index is partial
     (`WHERE parent_instance_id IS NOT NULL AND run_label IS NOT NULL`).

5. **`intake` role verification:**
   - Zero changes needed to `scripts/roles/intake-database-role.sql`,
     `scripts/roles/intake-valkey-user.acl`, `docker-compose.roles.yml`, or
     `wire::ASKED_BY_INTAKE`.

#### Verification

- Unit tests in `crates/runtara-connections/src/webhooks.rs` (`validate_label_template`,
  `render_label_template`: static labels, `{field:/id}`, `{header:x-event}`, `|`
  fallback, rejecting `{body}` and unclosed braces).
- Integration tests in `crates/runtara-server`:
  - Trigger create/update validates `run_label_template` (including PATCH updating
    `configuration` without `trigger_type`).
  - HTTP webhook (both async and `synchronous: true`) sets `instances.run_label`,
    `execution_requests.run_label`, and `run_keys`.
  - Withheld auth/verification headers cannot be extracted by `{header:authorization}`.
  - Public `?runLabel=...` is still rejected with `400`.
  - Run `e2e/test_intake.sh` when testing against isolated intake role.
- Commands: `cargo test -p runtara-connections webhooks` and `cargo test -p runtara-server triggers events execution_outbox`

---

### 11. Gaps 19 (remaining half) & 21: Step inputs & AI step metadata

#### Problem

Step outputs are already plain JSON (`813a7d3ad` / #563), but three backend/runtime gaps
block step-input inspection and an AI step view:
1. **Step `inputs` are always `null`:** `runtara-store-postgres` (`vocabulary.rs:69`,
   `dialect/postgres.rs:239-258`) and `step_summaries.rs:404` already read `"inputs"`
   from `step_debug_start`, but `runtara-lisp-component` emits `step_debug_start` inside
   `group_enter` with `None` (before `before_effect` receives `arguments: &[u8]`).
2. **Run-step API drops `effect` and `connection`:** `LispModuleStep` already stores
   `effect: Option<String>` (`lisp_module_steps.rs:54`), and `step_summaries.rs:955-961`
   already loads `conn_titles`, but `ordered_module_steps` drops `effect` and hardcodes
   `connection_id: None`.
3. **AI chat/turn outputs omit `model` and/or `usage`:** `runtara_ai::CompletionResponse`
   (`crates/runtara-ai/src/completion.rs:209-215`) has no `model` field, so
   `ChatCompletionOutput` drops `model` and `ChatTurnOutput` drops both `model` and
   `usage`.

#### Design

1. **Capture bounded step inputs in `crates/runtara-lisp-component/src/lib.rs:415-610`:**
   - **Important persistence constraint:** `crates/runtara-store-postgres/src/dialect/postgres.rs:239-258`
     selects the **first** `step_debug_start` (`SELECT DISTINCT ON ... ORDER BY s1.id`),
     so `step_debug_start` for an effect-calling step must be emitted in `before_effect`
     (when `arguments: &[u8]` is available), not prematurely in `group_enter`.
   - Verified in `runtara-lisp-rt/src/abi.rs:910-921`: `before_effect`'s `arguments` is
     already plain JSON (`{"input": ..., "options"?: ...}`), and guests never receive
     connection secrets (`options["connection"]` is only the opaque `connection_id`).
   - Add `pending_starts: HashMap<(u32, Vec<u32>), u64>` on `Steps` (keyed by
     `(group.id, group.path)`, value = `started_at_ms`):
     - `group_enter(group)`:
       - First flush any ancestor in `pending_starts` (walking `step.parent`) so parent
         starts always precede child starts.
       - If `matches!(entered, GroupEnter::Run)` and `step.effect.is_some()`, insert
         `(group.id, group.path.to_vec()) -> event_time()` into `pending_starts`.
       - If `step.effect.is_none()` (composite `Each`/`Loop`), emit `step_debug_start`
         immediately as today.
     - `before_effect(site, _expiry, args)`:
       - Look up `site_info = tables::site(site.id)` → `group_id = site_info.group` →
         `step = tables::group(group_id)`.
       - Derive `group_path = &site.path[..site.path.len().min(step.path.len())]`.
       - If `pending_starts.remove(&(group_id, group_path.to_vec()))` hits, parse `args`,
         build a bounded `inputs` JSON value (preserving `input` fields plus
         `connectionId` if `options["connection"]` is a string), and emit
         `step_debug_start` with the captured `started_at_ms` and `"inputs"`.
     - `group_exit(group, outcome)`:
       - If `pending_starts.remove(&(group.id, group.path.to_vec()))` is still present
         (e.g. an argument expression threw before reaching `before_effect`), flush
         `step_debug_start` with `inputs: None` before emitting `step_debug_end`.
   - **Deterministic size cap (`MAX_STEP_INPUT_BYTES = 32 * 1024`, per-string cap `4 * 1024`):**
     - Truncate oversized strings (e.g. base64 images/PDFs) into
       `{"_truncated": true, "originalBytes": N, "preview": "<first 256 chars>"}` while
       preserving top-level scalar fields (`connectionId`, `model`, `url`, `method`,
       `prompt` preview). If the total serialized JSON still exceeds `MAX_STEP_INPUT_BYTES`,
       emit a compact summary object `{"_truncated": true, "originalBytes": N, "keys": [...], "connectionId"?: "..."}`.

2. **Expose `effect` & `connection` in Run Steps API:**
   - Add `pub effect: Option<String>` to `OrderedWorkflowStep`
     (`crates/runtara-server/src/api/services/spaces.rs:3706-3725`), populated from
     `step.effect.clone()` in `ordered_module_steps`
     (`crates/runtara-server/src/api/services/lisp_module_steps.rs:290-307`).
   - Emit `"effect": effect` in `build_run_step_json`
     (`crates/runtara-server/src/api/handlers/step_summaries.rs:371-421`).
   - Resolve `connection` for executed Lisp steps (`step_summaries.rs:1086, 1249, 1332`):
     fall back from `meta.connection_id` to `connection_id_from_inputs(rec.inputs.as_ref())`
     and look up its title in the already-loaded `conn_titles` map (`step_summaries.rs:955-961`)
     → `{ "id": cid, "title": title }`. Zero additional DB queries.

3. **Add `model` & `usage` to `runtara-ai` and `runtara-agent-ai-tools`:**
   - `crates/runtara-ai/src/completion.rs:209-215`: add `pub model: Option<String>` to
     `CompletionResponse`.
   - Populate `model` across all 4 providers:
     - `providers/openai.rs`: capture `model` on `ApiCompletionResponse` (`L481-485`)
       and streaming `Gathered` (`L185-255`), falling back to `Some(self.model.clone())`.
     - `providers/anthropic.rs`: extract `resp["model"]` at `L275`, falling back to
       `Some(self.model.clone())`.
     - `providers/gemini.rs`: extract `resp["modelVersion"]` at `L410` (already merged
       in streaming at `L165`), falling back to `Some(self.model.clone())`.
     - `providers/bedrock.rs`: set `Some(self.model.clone())` at `L449`.
   - `crates/agents/runtara-agent-ai-tools/src/lib.rs`:
     - `ChatCompletionOutput` (`L727-749`): add optional `model: Option<String>`,
       populated from `response.model` (`L826-830`).
     - `ChatTurnOutput` (`L924-953`): add optional `model: Option<String>` and
       `usage: Option<Value>`, populated in **both** `action: "complete"` (`L1098-1105`)
       and `action: "tools"` (`L1107-1114`).

4. **Cross-repo follow-up (`runtarahq/runtara-frontend`):**
   - Render step `inputs` JSON for all steps, and render a dedicated AI step view when
     `effect` starts with `"ai-tools/"` showing `connection`, `outputs.model`,
     `outputs.usage` (`promptTokens` / `completionTokens` / `totalTokens`), prompt /
     messages from `inputs`, and structured or text output from `outputs`.

#### Verification

- Unit tests in `crates/runtara-lisp-component` (via `runtara-workflows --test lisp_component`)
  verifying `step_debug_start` carries plain JSON `inputs`, handles arg-eval error
  before `before_effect`, handles nested loops/parallel waves, and enforces the 32 KiB
  truncation cap.
- Unit tests in `crates/runtara-server/src/api/handlers/step_summaries.rs` verifying
  `effect` and resolved `connection: { id, title }` appear on run steps.
- Unit tests in `crates/runtara-ai` (all 4 providers) and `crates/agents/runtara-agent-ai-tools`
  verifying `model` and `usage` on `ChatCompletionOutput` and `ChatTurnOutput`.
- Commands:
  - `scripts/build-agent-components.sh`
  - `cargo test -p runtara-ai -p runtara-agent-ai-tools -p runtara-server`
  - `cargo test -p runtara-workflows --test lisp_component`

---

## Release & Cross-Repo Checklist

State on 2026-12-15: item 3 is done; items 4 and 5 are open. Items 1 and 2 are build
steps, not tracked here.

1. **Component artifacts:** Run `scripts/build-agent-components.sh` for PRs 3, 4, 5, 7,
   8, and 10, followed by `runtara-test-runner` and `runtara-workflows` integration
   suites. (A checkout built before `b7a57f3c2` still needs this before its execution
   tests see the fixes.)
2. **Validation WASM:** Run `wasm-pack build crates/runtara-validation-wasm --target web`
   for PRs 4, 7, and 8.
3. **Done** in `runtarahq/runtara-frontend` `7bcd6f17` (#36): AI step view, fallback
   timeout copy, fact links, collapsed not-run steps, trigger run labels.
   **OpenAPI & Console (`runtarahq/runtara-frontend`):** Regenerate `openapi.json` via
   `dump_openapi` (or CI's `frontend-inputs.yml`) and land follow-up console PRs for:
   - Gap 7: fallback timeout copy for `deadline.onTimeout === "fallback"`.
   - Gap 19 & 21: step `inputs` viewer and AI step view (`effect`, `connection`, `model`,
     `usage`, prompt).
   - (Optional) Verify Gap 1 & 25 fixes work automatically once `decisionId` is unique
     per `(instance_id, signal_id)`.
4. **Open.** **Integrations (`runtarahq/runtara-integrations`):** For Gap 10
   (WooCommerce), add `webhook_secret` (`SecretUsage::Verify`) + `"webhook"`
   (`hmacSha256`, `base64`, `{body}`, `{header:x-wc-webhook-signature}`) to
   `connections/woocommerce_api_key/connection.json` (the connection type's directory is
   `woocommerce_api_key`; it has no webhook block yet), validate with
   `connection_conformance`, and bump `INTEGRATIONS`.
5. **Open.** **Update `runtara-mock-data/docs/runtara-gaps.md`:** Mark each fixed gap with
   `**Fixed in** <commit> (#<pr>)` (including already-fixed Gaps 17 create-validation
   and 19 `~m` outputs).

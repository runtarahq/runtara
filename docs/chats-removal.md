# Removing the chat (`conversations`) feature

This plan removes the native chat subsystem (`conversations`, conversation
tokens, AI-to-conversation token streaming, the `conversation` agent, MCP
conversation tools, `supportsChat`, runtime run-notices, and the Slack chatbot
adapter example) from Runtara.

## Why

Runtara does not aim to be a chatbot platform. The target integration model for
Slack, Email, Microsoft Teams, and Telegram is **human-in-the-loop (HITL)** on
top of primitives Runtara already has:

- `wf/wait-for-signal` with `:response-schema`, `:timeout-ms`, `:on-timeout`,
  `:action {:key ... :correlation ...}`, and `:on-wait (fn [request] ...)` to
  notify an external channel with `{:instanceId :signalId :deadlineMs}`.
- Declared sealed webhook verification at intake
  (`crates/runtara-connections/src/webhooks.rs`) and synchronous
  `{:httpResponse ...}` trigger replies.
- `control/send-signal` to resume the exact waiting run with replay-safe
  receipts, schema validation, and audit logging.

The `conversations` subsystem (~9,160 LOC across server, agents, tests, and
E2E scripts) models single-threaded chatbot threads (one active run per key,
FIFO queue, end-user `rtc_` browser tokens, 50 ms LLM delta streaming over
Valkey, and a separate PG/Valkey push stack). It has the wrong cardinality for
HITL (many concurrent waiting runs sharing one `#approvals` channel or mailbox)
and carries significant security, scaling, and maintenance liabilities:

- `rtc_` conversation tokens allow `GET .../events` unfiltered, exposing raw
  `StepEnd` outputs written by `run_activity.rs` when `track_events: true`;
  tokens have no revocation, no FK cascade on conversation delete, and bypass
  live membership checks.
- `run_activity.rs` still parses pre-Lisp `AiAgent*` sub-step types that are no
  longer emitted and looks for nested `payload.outputs.outputs` that the Lisp
  component runtime does not produce.
- Split API/Engine `reply_delta` streaming executes ~20 unary mTLS auth RPCs,
  ~60 Postgres queries, and ~20 full Valkey `XRANGE - +` scans per second per
  streaming viewer; every non-chat `wf/ai-agent` step probes Postgres via
  `ConversationHistory` to detect whether its run carries a conversation.
- `NativeControl::conversation_send` bypasses `mutation_identity`, operation
  receipts, audit logging, and recursion guards.

## Scope boundaries: what stays

Do **not** remove the following — they are shared infrastructure or needed for
HITL and non-chat workflows:

1. **Phase 5 webhook & trigger infrastructure:**
   - `crates/runtara-connections/src/webhooks.rs` (`slack_bot`, `mailgun`,
     `telegram_bot` declared webhook checks) and
     `crates/runtara-server/src/api/services/webhook_verification.rs`.
   - Webhook `headers` in HTTP trigger inputs
     (`crates/runtara-server/src/api/handlers/events.rs`).
   - Synchronous `{:httpResponse ...}` workflow answers
     (`crates/runtara-server/src/api/handlers/workflows_sync.rs`), covered by
     `e2e/test_intake.sh`.
2. **Messaging & email connector agents:**
   - `runtara-agent-slack`, `runtara-agent-slack-web-api`,
     `runtara-agent-mailgun`, `runtara-agent-teams`, `runtara-agent-twilio`.
3. **Teams `endpoint_ref` plumbing:**
   - `crates/runtara-server/src/api/services/endpoint_ref.rs`,
     `outbound_http.rs` `apply_endpoint_ref_override`, and `endpoint_ref`
     fields in `runtara-http`, `runtara-workflow-api`, `runtara-api-component`,
     `runtara-component-host`, and `runtara-agent-teams` (covered by
     `e2e/test_teams_send_message.sh`). Keep for future Teams HITL replies.
4. **AI Agent step `:memory`:**
   - `wf/ai-agent`'s `:memory {:agent-id ... :conversation-id ...}` in
     `runtara-dsl`, `runtara-workflows/src/lisp_forms/ai_agent.rs`, and
     `runtara-agent-object-model` (`load-memory`/`save-memory`). This is
     standalone LLM memory storage, not the `conversations` subsystem.
5. **Shared SSE / scope helpers:**
   - `crate::auth::presented::kept`, `runtara_tenant_scope::held()`, and the
     `async-stream` dependency in `crates/runtara-server/Cargo.toml` — all are
     used by `crates/runtara-server/src/api/handlers/live.rs`.
6. **Historical runtime DTO mapping:**
   - Keep `"chat"` in `crates/runtara-server/src/workers/runtara_dto.rs:164`
     (`Some("http_api" | "session" | "chat" | "replay") | None => "manual"`) so
     existing runtime database rows created by past chat runs still map cleanly.
7. **AI Agent tool-schema E2E coverage:**
   - Step 4 of `e2e/test_ai_streaming.sh` (lines 338–386) tests AI Agent tool
     argument schema advertising (`calculate` and `country_code` with
     `:fixed-inputs`), which is unrelated to chat/streaming. Relocate it into
     its own non-streaming E2E test before deleting `e2e/test_ai_streaming.sh`.
8. **Low-level outbound HTTP streaming plumbing (keep for now; optional follow-up):**
   - PR #441 (`a5385a62e`) added generic streaming HTTP responses across
     `runtara-http`, `runtara-connections/src/sealed/mod.rs`,
     `runtara-component-host`, `runtara-api-component`, `runtara-workflow-api`
     (`/v1/connections` streaming), `runtara-workflow-sdk`, `runtara-run`,
     `runtara-executor`, and `runtara-ai` (`run_completion_streamed`, `Pieces`,
     `providers/{sse,eventstream}.rs`).
   - This plan disconnects chat from it by deleting
     `crates/agents/runtara-agent-ai-tools/src/streaming.rs`, removing the
     `stream` input field in `runtara-agent-ai-tools`, and removing auto
     `stream: true` in `lisp_forms/ai_agent.rs`. Leaving the underlying
     streaming HTTP/LLM layer intact keeps the diff focused and avoids churn in
     `runtara-run`, `runtara-executor`, and `seal`. It can be removed in a
     separate cleanup PR if nothing else adopts it.

## Rollout order & cross-repository coordination

`runtarahq/runtara-frontend` builds its API client from the `openapi.json`
attached to Runtara releases (`.github/workflows/frontend-inputs.yml`) and uses
the conversation routes and `WorkflowDto.supportsChat` for the console chat UI.

Follow the order below (mirroring PR #424):

1. **Audit live tenants (if any production deployments exist):**
   - Check `workflow_definitions` for workflows referencing the `conversation`
     agent (`conversation/reply`, `conversation/send`, `conversation/history`)
     and migrate or retire them before rollout.
2. **Console (`runtarahq/runtara-frontend`):**
   - Remove the console chat view, conversation API client calls, and
     `supportsChat` references.
   - If the console is deployed independently of the server, ship the console
     change before dropping the backend routes; if promoted together via Runtara
     Cloud's Promote workflow, land backend + frontend on their respective
     `main` branches and regenerate the frontend OpenAPI client against the new
     `openapi.json`.
3. **Backend code removal (Phases A–D and F below):**
   - Land the code, agent, control-plane, runtime-notices, and test removals in
     `runtara`.
   - Note: do **not** run the Phase E `DROP TABLE` migration against a database
     that still has an older `runtara-server` engine instance actively running
     its `conversations` background worker (`carry` / `unsettled`). Either stop
     older engine instances before applying migrations (standard release cutover)
     or ship the `DROP TABLE` migration in a follow-up release after all engines
     are running the worker-free binary.
4. **Database forward migration (Phase E):**
   - Add a new forward migration dropping the conversation tables, trigger, and
     trigger function. Never modify already committed migrations.

---

## Execution plan

The phases below are ordered bottom-up so each layer compiles cleanly once the
preceding layer is updated. They can be executed as commits in one PR (with
Phase E split out only if zero-downtime rolling upgrades require a two-step
schema drop).

### Phase A: Remove `runtara-agent-conversation` and AI-to-conversation streaming

1. **Delete the `conversation` agent crate:**
   - Remove directory `crates/agents/runtara-agent-conversation/`
     (`Cargo.toml`, `README.md`, `src/lib.rs`).
   - Workspace glob `crates/agents/*` and `scripts/build-agent-components.sh`
     auto-discover crates under `crates/agents/`, so no root `Cargo.toml` or
     build script list edit is needed (but delete any stale
     `target/wasm32-wasip2/release/runtara_agent_conversation.{wasm,meta.json}`
     from local target dirs when rebuilding).
2. **Unregister from the bundle emitter:**
   - `crates/runtara-agent-bundle-emit/Cargo.toml`: remove
     `runtara-agent-conversation = { path = "../agents/runtara-agent-conversation" }`.
   - `crates/runtara-agent-bundle-emit/src/main.rs`: remove
     `("conversation", runtara_agent_conversation::agent_info()),`.
3. **Remove AI-to-conversation streaming in `runtara-agent-ai-tools`:**
   - Delete `crates/agents/runtara-agent-ai-tools/src/streaming.rs`.
   - `crates/agents/runtara-agent-ai-tools/src/lib.rs`:
     - Remove `mod streaming;`.
     - Remove the `stream: Option<bool>` field from `ChatCompletionInput`
       (~line 775) and `ChatTurnInput` (~line 995).
     - Remove `ToConversation::of_this_run()` and the `run_completion_streamed`
       branches in `chat_completion` (~lines 851–865) and `chat_turn`
       (~lines 1114–1122, 1177–1180, 1194–1197); always call
       `runtara_ai::run_completion_async(req)`.
   - `crates/agents/runtara-agent-ai-tools/Cargo.toml`: remove the wasm-only
     `runtara-workflow-sdk` and `runtara-workflow-api` dependencies
     (lines 31–33), which were only used by `streaming.rs`.
4. **Remove implicit streaming injection in the AI Agent compiler form:**
   - `crates/runtara-workflows/src/lisp_forms/ai_agent.rs`: remove the `else`
     branch (lines 629–643) that checks for a leading `_` on the step name and
     pushes `("stream", true)` onto `base`.
   - `crates/runtara-workflows/tests/lisp_module/mod.rs`: remove the streaming
     suppression test (~lines 1150–1173) and remove `assert_eq!(asked["stream"], true)`
     in `the_ai_agent_asks_a_model_once_and_a_relaunch_does_not_ask_it_again`
     (line 1207).
5. **Refresh agent schema digests & lockfile:**
   - Run `UPDATE_SCHEMA_DIGESTS=1 cargo test -p runtara-agent-bundle-emit` to
     drop the `conversation` line and update `ai-tools`'s digest in
     `crates/runtara-agent-bundle-emit/tests/expanded_schema_digests.txt`.
   - Update `Cargo.lock` via Cargo.

### Phase B: Remove conversation endpoints from Workflow API, Control Host, and SDK

1. **`crates/runtara-workflow-api`:**
   - `src/control.rs`: remove `ControlCall::ConversationSend`,
     `ControlCall::ConversationHistory`, `ControlCall::ConversationDelta`, and
     their `path_segment` match arms (`"conversation-send"`,
     `"conversation-history"`, `"conversation-delta"`).
   - `src/server.rs`: remove the `/v1/conversations/send`,
     `/v1/conversations/history`, and `/v1/conversations/delta` routes
     (lines 891–903).
   - `src/server/control.rs`: remove `post_conversation_send`,
     `post_conversation_delta`, `post_conversation_history`.
   - `src/server/tests.rs`: remove the conversation match arms and route test
     cases (~lines 1309–1311, 1385–1387).
2. **`crates/runtara-workflow-sdk`:**
   - `src/lib.rs`: remove the `ControlCall::ConversationSend`,
     `ConversationHistory`, and `ConversationDelta` arms (~lines 1142–1150).
3. **`crates/runtara-component-host`:**
   - `src/control_host.rs`: remove `conversation_send`, `conversation_history`,
     and `conversation_delta` from `trait ControlHost` (~lines 59–85).
   - `src/control_host/json.rs`: remove the three `ControlCall::Conversation*`
     dispatch arms (~lines 396–403).
4. **`crates/runtara-server/src/api/services/control.rs`:**
   - Remove the `conversations` `watch::Sender` field from `NativeControl`, its
     initialization in `with_install_wait`, `install_conversations()`,
     `conversations()`, `conversation_error()`, and the `ControlHost`
     implementations of `conversation_send`, `conversation_delta`, and
     `conversation_history`.

### Phase C: Remove conversation services, routes, engine wire, auth, MCP, and `supportsChat`

1. **Delete server conversation modules & tests:**
   - `crates/runtara-server/src/api/services/conversations.rs`
   - `crates/runtara-server/src/api/services/conversation_tokens.rs`
   - `crates/runtara-server/src/api/services/run_activity.rs`
   - `crates/runtara-server/src/api/handlers/conversations.rs`
   - `crates/runtara-server/src/mcp/tools/conversations.rs`
   - `crates/runtara-server/tests/conversations.rs`
   - Remove module exports in `api/services/mod.rs`, `api/handlers/mod.rs`,
     `mcp/tools/mod.rs`, and the `[[test]] name = "conversations"` entry in
     `crates/runtara-server/Cargo.toml` (lines 65–69).
2. **Engine trait, `LocalEngine`, wire protocol, and `RemoteEngine`:**
   - `crates/runtara-server/src/engine.rs`:
     - Remove `conversations` imports, `LocalEngine.conversations` field,
       initialization in `LocalEngine::new`, `conversations()`, and
       `with_valkey()`.
     - Remove the 9 `Engine` trait methods and `LocalEngine` impls:
       `open_conversation`, `conversation`, `send_conversation_message`,
       `conversation_events`, `conversations_of`, `stop_conversation`,
       `delete_conversation`, `conversation_token_by_hash`,
       `issue_conversation_token`.
   - `crates/runtara-server/src/engine/wire.rs`:
     - Remove `ASKED_WITH_A_CONVERSATION_TOKEN`, `held_to`, and the
       `caller.conversation` check in `answer`.
     - Remove the 9 wire operations: `OpenConversationWith`, `ConversationOf`,
       `SendConversationMessage`, `ConversationEvents`, `ConversationsOf`,
       `StopConversation`, `IssueConversationToken`, `DeleteConversation`,
       `ConversationTokenByHash`.
     - Remove `mod conversation_token_tests`.
   - `crates/runtara-server/src/engine/remote.rs`:
     - Remove `impl From<Away> for ConversationError`.
     - Remove the 9 `RemoteEngine` method implementations.
     - Remove conversation operations from the wire-permission and
       open-operations tests (including `"ConversationTokenByHash"` in `open`
       and the `/conversations*` entries in the permission parity test).
3. **Auth, middleware, and authorization:**
   - `crates/runtara-server/src/auth/mod.rs`:
     - Remove `AuthContext.conversation: Option<ConversationGrant>`,
       `struct ConversationGrant` + `admits()` + unit tests, and
       `AuthMethod::ConversationToken` (+ its `as_str()` arm).
   - `crates/runtara-server/src/middleware/auth.rs`:
     - Remove `conversation_token()`, `validate_conversation_token()`,
       `conversation_token_context()`, the `conversation_token(&headers)`
       branch in `authenticate_request` (~lines 176–200), and the
       `auth_context.conversation` `admits()` check (~lines 81–90).
   - `crates/runtara-server/src/middleware/authorization.rs`:
     - Remove the 7 route mappings for
       `/api/runtime/workflows/{id}/conversations*` (~lines 323–328, 369–372).
   - Update all exhaustive `AuthMethod` matches and `AuthContext` struct
     literals:
     - `crates/runtara-server/src/middleware/tenant_auth.rs` (~line 41)
     - `crates/runtara-server/src/product_events.rs` (~line 186)
     - `crates/runtara-server/src/api/handlers/live.rs` (~line 148)
     - `crates/runtara-server/src/auth/providers/oidc.rs` (~line 86)
     - `crates/runtara-server/src/api/handlers/api_keys.rs` (test literal)
     - `crates/runtara-server/src/api/handlers/executions.rs` (test literal)
     - `crates/runtara-server/src/api/handlers/step_events.rs` (test literal)
     - `crates/runtara-server/src/api/services/operations.rs` (test literals)
     - `crates/runtara-server/src/auth/presented.rs`: update the comment on
       `kept()` (~line 237) to reference live SSE streams instead of
       conversations.
4. **HTTP router, OpenAPI, and Engine workers (`crates/runtara-server/src/server.rs`):**
   - Remove the 8 conversation handlers from `ApiDoc` `paths(...)` (lines
     194–201).
   - Remove the conversation schemas from `ApiDoc` `components(schemas(...))`
     (lines 419–444) and the `Conversations` tag (line 654).
   - Remove the 6 `/api/runtime/workflows/{id}/conversations*` routes from the
     router (lines 1210–1236).
   - Remove `.with_valkey(redis_manager.clone())` on `LocalEngine` (line 4357).
   - Remove `native_control.install_conversations(...)` (line 4377).
   - Remove the 4 background worker tasks (lines 4390–4446):
     `conversation-run-notices`, `conversation-notices`, `conversation-pieces`,
     and `conversations`.
5. **MCP tools:**
   - `crates/runtara-server/src/mcp/server.rs`: remove `conversation_send`,
     `conversation_read`, `conversation_list`, and `conversation_stop`
     (lines 697–735).
   - `crates/runtara-server/src/mcp/tool_permissions.rs`: remove all four tools
     from permission matching (~lines 90–91, 104–105) and the tool list test
     (~lines 177–180).
6. **Execution engine & tenant migration:**
   - `crates/runtara-server/src/workers/execution_engine.rs`: remove
     `TriggerSource::Chat` and its match arms (~lines 1132, 1140).
   - `crates/runtara-server/src/migrate_tenant.rs`: remove `conversations`,
     `conversation_messages`, and `conversation_events` from the table list
     (lines 179–184).
7. **Remove `supportsChat` / `supports_chat` / `graph_supports_chat`:**
   - `crates/runtara-dsl/src/lisp_steps/summary.rs`: remove `pub fn supports_chat`
     (lines 320–332) and its tests (~lines 638–648).
   - `crates/runtara-server/src/api/dto/workflows.rs`: remove
     `pub fn graph_supports_chat` (lines 969–1009), `WorkflowDto.supports_chat`
     (lines 1084–1089), and the `graph_supports_chat` unit tests (lines
     2455–2542).
   - `crates/runtara-server/src/api/repositories/workflows.rs`: remove
     `supports_chat` population in `list` (lines 1163–1170) and `get`
     (lines 1298–1305); also drop `sd.lisp_source` from `list`'s `main_query`
     (line 1056) and row tuple (line 1092), which was only fetched to compute
     `supports_chat`.
   - `crates/runtara-server/src/api/services/workflows.rs`: remove
     `supports_chat: false` (line 465).
8. **Role SQL files & `docker-compose.roles.yml` (must stay in sync):**
   - Update comments mentioning `conversations`, `conversation_messages`,
     `conversation_events` in `scripts/roles/api-database-role.sql`
     (lines 68–69) and `scripts/roles/intake-database-role.sql` (line 57), and
     mirror the exact same edits in `docker-compose.roles.yml`
     (lines 399–400, 462) so the parity test in `roles.rs` continues to pass.

### Phase D: Remove Postgres runtime run-notices (`runtara-store-postgres`)

`runtara_store_postgres::notices` (`pg_notify('runtara_run', instance_id)`) was
added in PR #436 exclusively for `conversations::hear_runs` and has no other
listeners. Removing it eliminates an extra `pg_notify` on every runtime event
insert and status transition.

1. Delete `crates/runtara-store-postgres/src/notices.rs`.
2. `crates/runtara-store-postgres/src/lib.rs`: remove `pub mod notices;`.
3. `crates/runtara-store-postgres/src/backend.rs`:
   - Simplify `insert_event` (lines 354–382) back to a plain
     `INSERT INTO instance_events (...) VALUES (...)` without the CTE and
     `pg_notify('runtara_run', instance_id)`.
   - Remove the notices test around line 2298.
4. `crates/runtara-store-postgres/src/lifecycle.rs`:
   - Remove the `pg_notify(crate::notices::RUN, ...)` block in
     `apply_transition` (lines 127–135).
   - Remove the `crate::notices::tell(...)` block in `complete_instance`
     (lines 239–244).

### Phase E: Database forward migration

Add a new forward migration (never edit committed migrations
`20261118300000`–`20261119600000`):

File: `crates/runtara-server/migrations/<YYYYMMDDHHMMSS>_remove_conversations.sql`

```sql
-- The native chat (conversations) subsystem is removed: external messaging
-- platforms integrate with Runtara for HITL through wait-for-signal, intake
-- webhook triggers, and control/send-signal instead.
DROP TRIGGER IF EXISTS conversation_said ON conversation_events;
DROP FUNCTION IF EXISTS runtara_conversation_said();
DROP TABLE IF EXISTS conversation_tokens;
DROP TABLE IF EXISTS conversation_events;
DROP TABLE IF EXISTS conversation_messages;
DROP TABLE IF EXISTS conversations;
```

Notes:
- **Valkey:** `{tenant}:conversation:{id}:pieces*` keys expire automatically via
  their 1-hour `PEXPIRE`; no cleanup script is required.
- **SQLx offline metadata:** No conversation queries use compile-time checked
  `sqlx::query!` macros (`crates/runtara-server/.sqlx/` has zero conversation
  entries). Re-run `cargo sqlx prepare` only if a checked query in another file
  is modified.
- **Retired env vars:** `RUNTARA_CONVERSATION_QUEUE_BOUND`,
  `RUNTARA_CONVERSATION_STREAMS`, `RUNTARA_CONVERSATION_RETENTION_DAYS`, and
  `RUNTARA_CONVERSATION_ACTIVITY_DAYS` become no-ops; note in `CHANGELOG.md`.

### Phase F: Remove examples, update E2E suite, and update docs

1. **Examples:**
   - Delete `examples/integrations/slack/` (`README.md`, `inbound.rt`,
     `outbound.rt`, `install.sh`).
   - Update `examples/README.md` to remove the `integrations/slack` section
     (lines 20–21).
2. **Dedicated chat E2E scripts:**
   - Delete `e2e/test_conversations.sh`.
   - Delete `e2e/test_slack_adapter.sh` and `e2e/stand_in_slack.py` (Slack
     signed synchronous triggers remain covered by `e2e/test_intake.sh`).
   - **Preserve AI Agent tool-schema E2E coverage:** extract step 4 of
     `e2e/test_ai_streaming.sh` (lines 338–386, testing `calculate` and
     `country_code` `:fixed-inputs` schema advertising against
     `e2e/stand_in_model_provider.py`) into `e2e/test_ai_tools.sh`, then delete
     `e2e/test_ai_streaming.sh`.
   - Update `e2e/run_all.sh`: remove `test_conversations.sh`,
     `test_ai_streaming.sh`, and `test_slack_adapter.sh` (and add
     `test_ai_tools.sh`).
3. **Shared E2E scripts (strip conversation blocks only):**
   - `e2e/test_two_roles.sh`: remove the conversation + `conversation/history`
     block (lines ~584–652) and step `4b` streamed AI answer block
     (lines ~777–865; remove `PROVIDER_PORT` / `stand_in_model_provider.py`
     cleanup if no longer referenced in that script).
   - `e2e/test_two_engines.sh`: remove workflow `WRITER` (lines ~176–194) and
     section 3 "A reply in pieces, across engines" (lines ~210–251).
   - `e2e/test_served_tenants.sh`: remove the dual-tenant conversation block
     (lines ~638–658), remove `"conversations tenant_id"`,
     `"conversation_messages tenant_id"`, and `"conversation_events tenant_id"`
     from the RLS table check loop (line 823), remove step `10b` conversation
     token test (lines ~947–966), and remove the engine wire conversation token
     check (lines ~1011–1025).
   - `e2e/test_migrate_tenant.sh`: remove the conversation creation/assertion
     blocks (lines ~191–194 and ~240–249).
4. **Documentation:**
   - `AGENTS.md`: remove the Architecture bullet describing native chat and
     `docs/native-chat.md`.
   - Update `CHANGELOG.md` with the breaking removals (HTTP routes, MCP tools,
     `conversation` agent, `WorkflowDto.supportsChat`, retired env vars, and
     dropped tables).

---

## Breaking changes summary

| Surface | Breaking change |
| --- | --- |
| HTTP API | Removes 7 routes under `/api/runtime/workflows/{id}/conversations*` and removes `WorkflowDto.supportsChat`. |
| Auth | Removes `rtc_*` conversation tokens (`AuthMethod::ConversationToken`). |
| MCP | Removes `conversation_send`, `conversation_read`, `conversation_list`, `conversation_stop`. |
| Agents | Removes built-in `conversation` agent (`reply`, `send`, `history`) and `stream` input on `ai-tools` (`chat-completion`, `chat-turn`). |
| Engine wire | Removes 9 internal wire operations (`OpenConversationWith`, `ConversationOf`, `SendConversationMessage`, `ConversationEvents`, `ConversationsOf`, `StopConversation`, `IssueConversationToken`, `DeleteConversation`, `ConversationTokenByHash`). |
| Database | Forward migration drops `conversations`, `conversation_messages`, `conversation_events`, `conversation_tokens`, trigger `conversation_said`, and function `runtara_conversation_said()`. |

---

## Verification checklist

Run in order from narrow to wide after executing the plan:

```bash
# 1. Formatting and bundle schema digests
cargo fmt --all -- --check
cargo test -p runtara-agent-bundle-emit

# 2. Focused unit tests and clippy across every touched crate
for crate in \
  runtara-dsl \
  runtara-workflows \
  runtara-workflow-api \
  runtara-workflow-sdk \
  runtara-component-host \
  runtara-store-postgres \
  runtara-agent-ai-tools \
  runtara-server
do
  cargo clippy -p "$crate" --all-targets -- -D warnings
  cargo test -p "$crate"
done

# 3. Rebuild WASM agent components (ensure stale conversation wasm is gone)
rm -f target/wasm32-wasip2/release/runtara_agent_conversation.{wasm,meta.json}
scripts/build-agent-components.sh

# 4. Browser validation WASM package (consumed by runtara-frontend)
wasm-pack build crates/runtara-validation-wasm --target web

# 5. OpenAPI dump (verify zero conversation paths/schemas and no supportsChat)
cargo run -q -p runtara-server --bin dump_openapi | jq -e '
  ([.paths | keys[] | select(contains("conversation"))] | length == 0)
  and (.components.schemas.WorkflowDto.properties | has("supportsChat") | not)
'

# 6. Feature-gated DB integration tests (against isolated test Postgres)
cargo test -p runtara-store-postgres --features db-integration-tests
cargo test -p runtara-server --features db-integration-tests

# 7. Relevant E2E scripts (after building runtara-server + components)
./e2e/test_intake.sh
./e2e/test_served_tenants.sh
./e2e/test_two_roles.sh
./e2e/test_migrate_tenant.sh
./e2e/test_teams_send_message.sh
./e2e/test_ai_tools.sh
```

Final grep sanity check (should return only unrelated connector/memory/Teams
occurrences, e.g. Slack/Freshdesk/Zendesk APIs, `wf/ai-agent` `:memory`, and
Teams Bot Connector `conversations/{id}`):

```bash
git grep -n 'ConversationToken\|ConversationGrant\|ConversationError\|ConversationSend\|ConversationHistory\|ConversationDelta\|conversation_reply\|runtara_conversation\|supports_chat\|supportsChat\|graph_supports_chat\|run_activity\|TriggerSource::Chat' crates/ scripts/ e2e/ examples/
```

---

## Follow-up (separate work, out of scope here): HITL channel integrations

Once chats are removed, the targeted pieces to enable HITL over Slack, Email,
Teams, and Telegram on top of `wf/wait-for-signal` + `:on-wait` +
`control/send-signal` are:

1. Parse `application/x-www-form-urlencoded` bodies in HTTP triggers
   (`crates/runtara-server/src/api/handlers/events.rs`) while preserving raw
   bytes for HMAC verification (needed for Slack Block Kit interactive buttons).
2. Correlation from external replies (Slack `thread_ts`, email `In-Reply-To` /
   `Reply-To`, Telegram `reply_to_message`) to open waits via `action.key` +
   `action.correlation` (or signed callback links for 1-click email approvals).
3. Add `crates/agents/runtara-agent-telegram` (connection and webhook check
   already exist).
4. Add Teams Bot Framework inbound verification and `endpoint_ref` minting for
   Teams HITL replies, and verify Mailgun multipart inbound signature checks.

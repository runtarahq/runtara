# Improved AI: interchangeable models, and the AI agent as a workflow

Status: plan. Nothing here is implemented. It builds on a spike in this
worktree (`spikes/ai-agent-workflow/`) and on research into how Runtara runs,
waits on, and authorizes child runs (summarized under [Findings](#findings)).

## Goals

1. **Interchangeable models.** A workflow written against one AI interface
   runs on OpenAI, any OpenAI-compatible API, Anthropic, Mistral, Amazon
   Bedrock or Google Gemini, chosen by the connection (and a model id), with
   no other change. Where a provider cannot do something, every provider
   answers it the same way.
2. **The AI agent is an ordinary workflow.** The agent loop is Runtara Lisp
   that anyone can read, copy and change. Its tools are only:
   - MCP toolsets, searched and invoked by name at run time;
   - tenant workflows, started as child runs and waited on passively, and
     chosen by a scope rule.
   A caller sees it as one step.
3. **Simpler to support.** One path for tool calls (a child run), one shape
   for the agent, no tool kinds in the DSL, and one place where providers
   differ (`runtara-ai`).

## Decisions taken

- **No built-in, platform-provided workflow.** The agent workflow is shared in
  the docs as a template (`docs/ai-agent-workflow.md`, Phase 3) that a tenant
  copies into a workflow of its own and publishes as a workflow agent.
  Distribution, upgrades and system-owned workflows are out of scope.
- **`ai-tools` is the one AI interface.** Provider-specific agents keep only
  what is provider-only (see Phase 1.5).
- **Tools are curated by a scope rule, enforced where the call is dispatched.**
  The rule is the author's code and may be an expression; the model's
  arguments cannot change it. It is curation, not a security boundary: any
  run can already `control/start` any approved workflow of its tenant, so the
  boundary is run permissions (Phase 5).
- **Waiting is passive at every depth.** A tool that waits parks its run, and
  the agent parks on it. Nothing holds a process or a concurrency slot while
  it waits.
- **A missing feature is an error, not best effort.** When a provider cannot
  do what a capability asks (embeddings, image generation, vision with a
  given model), the call fails with `AI_TOOLS_UNSUPPORTED_FEATURE`. Nothing
  is emulated.
- **Model ids stay provider-specific strings** (`gpt-5.5`,
  `claude-sonnet-5-5`, `global.anthropic.claude-sonnet-4-6`, `mistral-large-latest`).
  There are no aliases. Switching providers means changing the connection and
  the model id together.
- **A tool's time limit counts its active time:** by default 1 hour,
  configurable. Time a tool spends parked (on a person, a signal, or its own
  children) does not count (2.2).
- **An agent call's input stays a map literal** (L023; see Decided
  questions).
- **No compatibility with the current form.** In line with the repository's
  stance on compiled workflow formats, `wf/ai-agent` is removed once the
  workflow template covers its uses. Nothing is migrated.

---

## Phase 1: Interchangeable models

### Where it stands

- `ai-tools` (`crates/agents/runtara-agent-ai-tools`) offers `text-completion`,
  `chat-completion`, `chat-turn`, `summarize-memory`, `image-generation`,
  `vision-to-text`, `vision-to-image` and `embed-text`. It picks the provider
  from the connection's integration id
  (`require_provider_for_connection` → `runtara_ai::provider::provider_for_integration`).
- `runtara-ai` (`crates/runtara-ai/src/provider.rs`) has one `CompletionModel`
  trait and three implementations:
  - `openai_api_key` → OpenAI chat completions, with a configurable **Base
    URL**, so OpenAI-compatible APIs work today through an "OpenAI"
    connection;
  - `aws_credentials` → Bedrock Converse;
  - `gemini_api_key` → Gemini `generateContent`.

  Structured output is mapped per provider (`structured_output_params`).
- **Missing:**
  - native Anthropic;
  - Mistral, or any OpenAI-compatible API, as a connection of its own;
  - a test that holds the providers to one behaviour;
  - a uniform answer for a feature a provider lacks.
- **Overlap:** `runtara-agent-openai` and `runtara-agent-bedrock` repeat
  `ai-tools` features (`text-completion`, `structured-output`,
  `image-generation`, `vision-*`).

### 1.1 Provider conformance suite (first)

Write the contract before adding providers, so the new ones are built against
it and the existing three show where they already differ.

- **Where:** `crates/runtara-ai/tests/conformance/`, one fixture per
  provider. The suite should run fast and offline, so the fixtures are
  recorded request/response pairs or a fake HTTP host, as the
  `runtara-workflows` lisp-component harness's `Provider` does.
- **Cases**, each run against every provider:

| Case | What must hold |
|---|---|
| Plain answer | Text answer; `usage` tokens reported |
| System prompt | Sent in the provider's own way (OpenAI message, Anthropic `system`, Gemini `systemInstruction`, Bedrock `system`) |
| One tool call | Parsed into the uniform `{tool_call_id, name, arguments}`; arguments are an object even when the provider sends a string |
| Parallel tool calls | All parsed, order kept |
| Tool results sent back | Each matched by id in the provider's own shape; a turn continues correctly |
| Tool-call ids | Ids the provider requires are kept or generated (some compatible APIs omit them) |
| Structured output | Native where the provider supports it; otherwise prompt-guided plus validation against the schema; the result is parsed JSON |
| Open-object schema | Not sent strict where the provider refuses it (OpenAI rule in `openai_strict_compatible`) |
| Max tokens / stop | `finish_reason` normalized (`stop`, `length`, `tool_calls`, `content_filter`) |
| Rate limit (429) | Retryable error with `retry_after_ms` when given |
| 5xx / overload (529) | Retryable error |
| 4xx auth / bad request | Permanent error, provider message kept, no secret echoed |
| Timeout | The turn's `timeout_ms` honoured; error is `AI_TIMEOUT` |
| Unsupported feature | `AI_TOOLS_UNSUPPORTED_FEATURE` with `provider` and `feature` attributes (1.4) |

- **Done** (`runtara-ai/src/conformance.rs`, 13 cases × every provider).
  It found and fixed two differences:
  - An OpenAI-compatible answer whose tool call had no id failed to parse.
    Such a call now gets `call_<n>`.
  - Every non-throttle error was retryable. A 4xx other than 408, 409 and 429
    is now `CompletionError::Rejected`, and `ai-tools` makes it a permanent
    agent error.

  Deviations:
  - **No normalized `finish_reason`.** `CompletionResponse` carries no stop
    reason, and adding one is not needed by any caller yet; the case is left
    out.
  - **Turn timeouts are not checked here.** They are enforced by the
    outbound proxy (`set_timeout` → the request's `timeout_ms`), which is not
    in this crate.
- **Acceptance:** `cargo test -p runtara-ai` runs the suite for `openai`,
  `bedrock` and `gemini`. Each current difference is either fixed or written
  down as an expected skip that points to the feature matrix (1.4).

### 1.2 Native Anthropic provider

- **`runtara-ai`:**
  - `providers/anthropic.rs`, a `CompletionModel` over the Messages API
    (`POST /v1/messages`);
  - tool use (`tool_use` and `tool_result` content blocks), a top-level
    `system`, required `max_tokens` (with a default), and `stop_reason`
    mapping;
  - structured output via tool-forcing (a single tool whose input schema is
    the output schema, with `tool_choice` set to it), parsed and validated;
  - `anthropic_models.rs` with a default model;
  - `PROVIDER_ANTHROPIC`, `ANTHROPIC_COMPATIBLE_INTEGRATIONS = ["anthropic_api_key"]`,
    and arms in `provider_for_integration`, `compatible_integration_ids_for_provider`,
    `structured_output_params` and `create_completion_model_with_connection`.
- **Connection type `anthropic_api_key`.** Every place AGENTS.md requires:
  - `AnthropicApiKeyParams` in `runtara-connections/src/extractors/connection_types.rs`
    (`api_key` secret, optional `base_url` defaulting to `https://api.anthropic.com`),
    in `HTTP_INTEGRATION_IDS` and the static registry;
  - base URL and the headers that are not secret in `auth/provider_auth.rs`:
    `anthropic-version: 2023-06-01`, `content-type`;
  - the secret's one destination in `sealed::policy`: the `x-api-key`
    header, and the type added to `SEALABLE_TYPES`;
  - a rate-limit default in `util/rate_limit_defaults.rs`;
  - form snapshots refreshed:
    `UPDATE_CONNECTION_FORM_SNAPSHOTS=1 cargo test -p runtara-connections --test form_definition_snapshots`.
- **`ai-tools`:** vision (image content blocks) and `summarize-memory`
  through the trait. No embeddings or image generation: they fail with the
  1.4 error.
- **Done.** `providers/anthropic.rs`, the `anthropic_api_key` connection
  type, `ai-tools` dispatch (`text-completion` and `vision-to-text` through
  the Messages API, `chat-*` through the completion model), and the model
  catalog (`GET /api/runtime/metadata/llm-models?provider=anthropic`).
  Deviations:
  - **The connection has no `base_url` field.** The host is pinned, like
    Gemini's, so the seal policy has one fixed destination.
  - **`image-generation`, `vision-to-image` and `embed-text` fail with
    `AI_TOOLS_UNSUPPORTED_FEATURE`.** The error was added here rather than
    waiting for 1.4.
  - **No live model listing** (a connection resource like Gemini's
    `models`); the static catalog serves the model picker.
- **Acceptance:** Anthropic passes the conformance suite, and
  `cargo test -p runtara-connections` passes, including the tests that fail a
  secret with no policy or a type with no rate limit.

### 1.3 Mistral and OpenAI-compatible connections

The OpenAI implementation already speaks the protocol. What is missing is a
connection users would pick, plus the edge cases.

- **New connection types**, all served by the OpenAI implementation through
  `OPENAI_COMPATIBLE_INTEGRATIONS`:
  - `mistral_api_key`, with Base URL `https://api.mistral.ai/v1` by default;
  - `openai_compatible`, a generic type for vLLM, Ollama, OpenRouter and
    others. The Base URL is required and the API key optional, because some
    local servers take none.
- Each type comes with the same AGENTS.md checklist as 1.2: params, registry,
  `provider_auth.rs`, a seal policy (the `Authorization: Bearer` header, if a
  key is given), a rate-limit default, or `RATE_LIMIT_OPT_OUT` for the
  generic type whose limits are unknowable, and form snapshots.
- **Dialect flags.** The OpenAI implementation takes a small dialect per
  integration for the known differences:
  - whether strict `json_schema` output is supported (fall back to
    `json_object` plus validation);
  - whether parallel tool calls are supported;
  - whether tool-call ids are present.

  Dialects are code keyed by integration id, never user settings.
- **Unverified:** the exact differences of Mistral's API from OpenAI's.
  The conformance suite's Mistral fixture is where they get pinned down.
- **Done.** `mistral_api_key` (host pinned to `https://api.mistral.ai`) and
  `openai_compatible` (Base URL required, reduced to its origin and path
  without `/v1`, as `openai_proxy_base_url` already did for OpenAI), with
  every AGENTS.md wiring point. Both are served by the OpenAI implementation
  and run the conformance suite.
  - **Dialect.** A strict `json_schema` is asked only of OpenAI and Mistral;
    `openai_compatible` gets it non-strict, and the answer is checked.
    Missing tool-call ids were already fixed for all in 1.1. Parallel tool
    calls need no flag: nothing asks for or forbids them.
  - **Models.** `default_model_for_integration` gives each connection its
    default (Mistral: `mistral-large-latest`). `openai_compatible` has none,
    and a call that names no model fails with `MissingModel` /
    `AI_TOOLS_MISSING_MODEL`.
  - **`ai-tools` passes the connection's integration id** into completions
    (not the provider's), so the dialect follows the connection.
  - **Deviation:** `openai_compatible`'s API key is required, not optional.
    A server that takes none ignores the bearer token, and one required
    secret keeps the seal policy a single rule. Its form says so.
- **Acceptance:** `mistral_api_key` and `openai_compatible` pass the
  conformance suite with their dialects.

### 1.4 One answer for a missing feature

- **A feature matrix in `runtara-ai`** (`features.rs`): for each provider, and
  where needed each model family, whether it supports chat, tools, parallel
  tools, structured output (native or guided), vision, embeddings and image
  generation. Known today: Bedrock vision is Claude-only, Bedrock embeddings
  exclude Anthropic models, and Gemini and Anthropic image generation is not
  offered.
- **Nothing is emulated.** A feature a provider lacks is not approximated
  (no prompt-built embeddings, no fallback provider).
- **Every `ai-tools` capability checks the matrix first** and fails with
  `AI_TOOLS_UNSUPPORTED_FEATURE` (permanent; attributes `provider`,
  `feature`, `model`). The existing provider-specific checks in
  `runtara-agent-ai-tools/src/lib.rs` move into the matrix: vision at
  `:1651`, embeddings at `:2117`, and the Claude check at `:2315`.
- **The matrix is exposed in the agent's metadata**, so the console and the
  authoring schema can say which connections a capability takes.
- **Done.** `runtara-ai/src/features.rs`: one table of AI integration ×
  feature (`Chat`, `VisionToText`, `Embeddings`, `ImageGeneration`,
  `ImageEditing`), per model where Bedrock needs it. Inference-profile ids
  such as `us.anthropic.claude-…` count as Claude. Every `ai-tools`
  capability calls `require_feature` before any provider is asked. The old
  Bedrock checks (vision and embeddings, `AI_TOOLS_UNSUPPORTED_MODEL`) are
  folded in and now answer `AI_TOOLS_UNSUPPORTED_FEATURE`. Each connection
  has its own default embedding model (`default_embedding_model`): Mistral
  uses `mistral-embed`, and `openai_compatible` must name one. The catalog
  gives each capability a `connection:<integration>` tag per connection it
  takes, and the known error `AI_TOOLS_UNSUPPORTED_FEATURE`.
  - **Deviation:** a generic `openai_compatible` API is ruled out of
    nothing, since only its operator knows what it offers; it answers for
    itself (a refusal is `Rejected`, a permanent error). The unsupported
    cases are unit-tested in `features.rs` and `ai-tools` rather than as a
    conformance case, because they never reach a provider's wire.
- **Acceptance:** the conformance case "unsupported feature" passes for every
  provider and feature that is not supported.

### 1.5 Overlapping agents

- **Keep `ai-tools`** as the one interface.
- **In `runtara-agent-openai`, keep only what is OpenAI-only:**
  `openai-moderate-content`, plus the raw `openai-chat-completion` and
  `openai-create-embedding` only if a use needs the raw API. Remove
  `text-completion`, `structured-output`, `image-generation` and `vision-*`.
- **In `runtara-agent-bedrock`, keep only** `bedrock-invoke-model` and
  `bedrock-list-models`, and remove the same overlaps.
- **Nothing is migrated.** No workflow calls the removed capabilities today,
  so they are removed outright. Still update this repository's e2e scripts,
  docs and examples that mention them.
- **Done.** `openai` keeps `openai-moderate-content`; `bedrock` keeps
  `bedrock-invoke-model` and `bedrock-list-models`. Everything else they
  offered is `ai-tools`' for every provider. Neither depends on `runtara-ai`
  any longer.
  - `bedrock-invoke-model` now sends the 429 retry hint the removed helper
    used to send.
  - The component-host tests that drove the removed capabilities now drive
    the kept ones (`real_ai.rs`, `outbound_http.rs`).
  - Each commit updates the catalog digests `runtara-agent-bundle-emit` pins
    (`expanded_schemas_are_what_they_were`) for the agents it changes. The
    first three provider commits originally did not; with the user's leave,
    the branch was rewritten so that each carries its own.
- **Acceptance:** `runtara-agent-bundle-emit` still registers every crate,
  the server boots, and the e2e suites that call AI agents pass.

---

## Phase 2: The AI agent as an ordinary workflow

### What the spike proved

`spikes/ai-agent-workflow/agent.rt` is the agent loop as a plain workflow. Run
on the lisp-component harness
(`crates/runtara-workflows/tests/lisp_component/spike_ai_agent_workflow.rs`),
it showed:

- the model is offered MCP toolsets (`<toolset>_search`, `<toolset>_invoke`)
  and workflow tools;
- in one turn, an MCP search answers at once, and the workflows asked for
  start as child runs and are joined by one `wf/wait-for-instances`, so the
  children run in parallel while the agent parks;
- a relaunch while children run stays parked and repeats nothing: no model
  call, no child start, no MCP call;
- the next turn receives every tool's answer, a failed child's error and an
  unknown tool's error included;
- a relaunch after the end repeats nothing.

Everything it needed exists: `loop`/`recur`, `mapv` over effects, `try`,
`control/start` with a workflow id chosen at run time, `wf/wait-for-instances`,
and connections passed as values. One language constraint showed up: **an
agent call's input must be a map literal** (L023). It costs the loop nothing
(chat-turn and MCP have fixed shapes), and it is kept (see Decided questions).

### 2.1 Discovering workflow tools by scope

The spike's workflow list comes from the caller. The engine needs to answer
"which workflows may this agent call" from inside a run.

- **Scope rule.** A map the agent workflow takes as input:

  ```clojure
  {:allow {:spaces ["support"] :tags ["ai-tool"] :ids [...]}
   :deny  {:ids ["refund-over-limit"] :tags [...]}}
  ```

  Deny wins over allow. An empty allow matches nothing. Matching uses the
  existing space tree (`SpaceTree::in_scope`, `api/services/spaces.rs:360-372`);
  workflows carry `space_id` and `tags`
  (`migrations/20261129000000_workspace_spaces_onboarding.sql:113-119`).
- **Opt-in marker.** A workflow is offered as a tool only if it carries the
  tag the rule names, by convention an `ai-tool` dimension. Do not use
  publish-as-agent as the marker: it pins one version and needs republishing
  after each save.
- **New run-facing control call** `list-workflows`
  (`control/list-workflows {:scope ...}` → `[{workflowId, name, description,
  inputSchema, outputSchema, version}]`). Add it the way `runs/query` was
  added; no `wire.rs` message, `RemoteEngine` method, `needs` entry or role
  grant is needed:
  1. a `ControlCall` variant and a `/v1` route in `runtara-workflow-api`;
  2. the mapping in `runtara_workflow_sdk::control`;
  3. a dispatch arm in `runtara-component-host/src/control_host/json.rs`;
  4. a `ControlHost` method that defaults to unsupported;
  5. the `NativeControl` implementation, scoped to the tenant: it reads
     `workflows`, the current definitions and the space tree, and applies the
     rule;
  6. a capability on `runtara-agent-control`.

  Executor-mode runs reach it over the run channel, as they do every control
  call.
- **Schemas** come from each version's definition, as `control/start` already
  reads `input_schema` (`control_start.rs:270-277`). Workflows without an
  input schema are offered with an empty object schema.
- **Done.** `control/list-workflows` (`{scope}` →
  `{workflows, total, truncated}`, by name, at most 100) on every layer:
  `ControlCall::ListWorkflows` and `POST /v1/workflows/list`, the SDK
  mapping, the `json.rs` dispatch arm, `ControlHost::list_workflows`,
  `NativeControl` (needs a calling run), and the control agent's
  `list-workflows` capability, documented in the authoring schema. The rule
  is `ExecutionEngine::workflow_tools`
  (`workers/execution_engine/workflow_tools.rs`) over
  `SpaceService::load_run_scope_data` and each workflow's current version.
  - `spaces` admit a workflow placed or tagged in the space or below it;
    `tags` admit only a tag; `ids` are workflow ids (not slugs).
  - Tests: unit tests of the rule over a real `SpaceTree`; a dispatch test
    in component-host; `control_service.rs`
    `list_workflows_answers_the_workflows_a_scope_admits` against Postgres.
  - The acceptance's "two tagged workflows found, an untagged one ignored, a
    deny honoured" runs against the real engine and a real tag dimension in
    `control_service.rs` rather than the lisp-component harness, whose
    control host is a fake: there it would only test the fake. The template
    test checks the agent's side, that it passes its scope and never starts
    a workflow it was not offered.
- **Acceptance:**
  - a component-host test for the new call;
  - a lisp-component test in which the agent discovers two tagged
    workflows, ignores an untagged one, and honours a deny;
  - the authoring schema documents the call.

### 2.2 Calling a workflow tool

- **Keep the spike's shape:** `control/start` for each workflow tool the turn
  asks for, then one `wf/wait-for-instances` (mode `all`).
- **Before starting, check the requested name against the scope.** A model
  can name a tool it was not offered.
- **Run labels:** `turn-<n>-<tool_call_id>`. They are unique per parent, and
  a retried child needs a new label.
- **Per-tool time limit: 1 hour of active time by default, configurable.**
  - "Active" is the time the tool's run spends working. Time it spends parked
    (waiting for a person, a signal, its own children, or a delay) does not
    count. This is exactly what a run's `:execution-timeout-ms` already
    measures, so the engine enforces the limit on the tool's own run. The
    agent does not count time itself.
  - **New:** `control/start` takes an optional `executionTimeoutMs` for the
    child. It is capped by the server's limit and by the child workflow's own
    setting, whichever is lower. Today `StartInput`
    (`runtara-agent-control/src/lib.rs:713`) has no such field, and a child
    runs under its own workflow's setting (1 hour by default).
  - The agent template takes `toolActiveTimeoutMs` (default 3600000) and
    passes it on each start. A tool workflow may set a lower limit for
    itself.
  - A tool run that exceeds its limit ends as failed (execution timeout). The
    agent answers the model with `{"error": "The tool ran out of time"}` and
    does not fail.
  - **Optional, unset by default: a wall-clock limit** `toolDeadlineMs`, for
    callers that need an answer by a time whatever the tool is doing. It is
    the wait's `:deadline-ms` plus a wake of its own, since a wait's deadline
    is only evaluated by the periodic reconcile pass. When it passes, the
    agent cancels the children still running (`control/cancel`; the wait
    does not cancel them) and answers the model as above.
  - What bounds a tool that parks for a long time is its own `:max-lifetime`,
    and the agent's (2.4).
- **Done (platform part).** `control/start` takes `executionTimeoutMs`.
  - It is validated (1 ms up to the server maximum) and carried on the
    child's `TriggerEvent` (`executionTimeoutMs`, JSONB), so it needs no
    migration.
  - At launch the lower of it and the workflow's own limit applies, rounded
    up to whole seconds.
  - It is fingerprinted only when given, so existing starts replay
    unchanged.
  - Tests: `a_child_s_own_execution_limit_rides_its_request`
    (`control_service.rs`), and unit tests for the launch rule and the
    validation.
  - The rest of 2.2 (scope check before a start, run labels, deadline and
    cancelling, capacity, output size) is the template's (Phase 3).
- **Capacity.** `control/start` with `:max-retries` raised (the spike uses
  5). After the retries are used up, the tool's answer to the model is the
  capacity error, not a failed run.
- **Output size.** A wait inlines at most 256 KiB of output and 16 KiB of
  error per child. When a result is omitted, read it with `control/get` (up
  to 1 MiB) or tell the model that it was too large.

### 2.3 Memory with long-parked runs

- **Keep the form's behaviour:** load at the start through any agent with
  `load-memory` and `save-memory`, compact (sliding window or
  `ai-tools/summarize-memory`), and save at the end.
- **New: saves carry the version they loaded** (an optimistic check). Two
  runs sharing a `conversation_id`, one parked for hours, must not overwrite
  each other silently. On a conflict, reload, append this run's new messages
  and save again, once. This is a change to the memory agents' contract
  (`save-memory` takes `expectedVersion`); list the agents that implement it
  before changing it.

- **Done, differently** (in the template, Phase 3). #526 retired the object
  model, which was the only implementation of `load-memory`/`save-memory`,
  so there was no memory agent contract left to change. The template keeps
  the conversation in an `ai_agent_memory` table of the tenant's own Postgres
  through the `postgres` agent. It saves with `… WHERE version = $loaded`,
  and on a conflict reloads and appends its own messages once. No platform
  code was needed.

### 2.4 Timeouts of the agent itself

- **Settings in the template:**
  - a turn's time limit, passed to `chat-turn` as now (`timeout_ms` plus a
    grace on the step);
  - the agent's whole lifetime, as `:max-lifetime`. Parked time counts there,
    and does not count in `:execution-timeout-ms`.
- **Document:** a run that waits days on an approval needs a long
  `:max-lifetime` and has no execution timeout to worry about.

### 2.5 Removing the `wf/ai-agent` form

Once the template in Phase 3 covers what the form did (tools, MCP, memory,
compaction, structured output, timeouts), remove the form. Nothing is kept
for compatibility.

- `crates/runtara-workflows/src/lisp_forms/ai_agent.rs`, and its arm in
  `lisp_forms.rs` (`RuntaraForms::expand`).
- `AiAgentExpr` and `LispAiTool` in `runtara-dsl/src/lisp_steps/model.rs`,
  and their handling in `read.rs`, `write.rs`, `ui_edits.rs` (with its
  tests), `summary.rs`, `flow_projection.rs`, `kernel.rs` and `dry_run.rs`.
- The AI-tool and AI-memory contexts in `runtara-dsl/src/step_context_rules.rs`
  (E131 and E132 for `AiAgentTool` and `AiAgentMemory`), and in
  `runtara-workflows/src/lisp_step_rules.rs` (`fn ai_agent`).
- The server's handling: `api/services/spaces.rs` (step kinds),
  `pending_inputs.rs`, `lisp_module_steps.rs` (`<agent>-tool-<name>` step
  ids), `mcp/tools/workflows.rs` and `dry_run_placed.rs`; and the
  validation-wasm bindings.
- `wf/ai-agent` in the language reference served by
  `get_workflow_authoring_schema`.
- **The console (runtara-frontend) drops its AI-agent step editor.** A call
  of the published agent workflow is an ordinary agent step there.
- **Done.** The form and its handling are removed from `runtara-dsl`,
  `runtara-workflows`, the server, `runtara-validation-wasm` and
  `component-host` (about 4,500 lines). Calling `(wf/ai-agent …)` is now
  refused like any unknown `runtara.core` member (`L015`, test
  `the_ai_agent_is_no_step_of_the_engine_s`). Removed from the API:
  `updateAiAgentStep`, the `AiAgent` canvas node and its detail, and
  `aiAgentStepId` on pending inputs (CHANGELOG, Unreleased).
  - Fourteen lisp-component tests, and three in `read.rs` and
    `lisp_step_rules.rs`, exercised only the form and are removed. The
    template's tests cover what an agent does now.
  - The e2e checks of the form are removed too: `e2e/test_ai_tools.sh`, the
    `:mcp` step of `test_mcp_agent.sh`, and two checks in the `test_dsl_*`
    scripts. They need a server and were syntax-checked only.
- **Acceptance:**
  - `cargo test -p runtara-dsl -p runtara-workflows`;
  - the lisp-component suite (`direct-wasm-integration-tests`);
  - `cargo clippy --workspace --all-targets` with CI's features;
  - the validation WASM build;
  - `dump_openapi`, unchanged except where the form showed through.

---

- **Done** in the template: `turnTimeoutMs` (default 5 minutes, plus 5 s of
  grace on the step), `:max-lifetime "30d"`, and `toolActiveTimeoutMs`
  through 2.2's `executionTimeoutMs`.

## Phase 3: The template in the docs

`docs/ai-agent-workflow.md`: the agent workflow to copy, publish and call.

- **The source**, grown from `spikes/ai-agent-workflow/agent.rt` with 2.1–2.4:
  scope discovery, per-tool timeouts with cancellation, memory with a version
  check, structured output, and turn and lifetime limits.
- **Its inputs:**
  - `system`, `user`;
  - `llm` (connection), `model`;
  - `scope`;
  - `mcp` (`[{toolset, connection, allow?, deny?}]`; the MCP allow/deny
    lists are passed to `mcp-tool-search` and `mcp-tool-invoke` as fixed
    inputs and enforced in both);
  - `memory` (`{agent, connection, conversationId, maxMessages, strategy}`);
  - `outputSchema`;
  - `maxIterations`, `toolActiveTimeoutMs` (default 1 hour),
    `toolDeadlineMs` (optional), `turnTimeoutMs`.
- **How to publish it** as a workflow agent and call it from another
  workflow, and what the caller's run view shows: one step, and the agent's
  own run with its turns and tool runs.
- **Recipes:**
  - an approval tool: a workflow that waits for a signal, tagged
    `ai-tool`;
  - a read-only tool set;
  - switching providers by connection;
  - a planner and critic variant of the loop.
- **Kept as a tested file in this repository,** for example
  `docs/examples/ai-agent.rt`, compiled and run by a lisp-component test
  (the spike test, grown), so the documented source cannot rot.
- **Done.** `docs/examples/ai-agent.rt` and `docs/ai-agent-workflow.md`.
  `tests/lisp_component/ai_agent_template.rs` compiles and runs the file as
  written, over the harness's fakes and an in-memory `DatabaseHost` behind
  the real `postgres` agent. It covers:
  - the tools offered, including a workflow the scope did not admit, which
    is never started;
  - parking on the started tools, with nothing repeated on relaunch;
  - the tools' answers, a failed tool's included;
  - a save conflict, where the run appends its messages once;
  - a deadline, where the running tools are cancelled;
  - a run with no tools at all.

  The harness's `Children` answers `list-workflows`, and its wait host can
  pass a wait's deadline (`OtherRuns::expire`). `spikes/` and the spike test
  are removed.
  - **Deviation: no per-toolset MCP allow/deny inputs.** An MCP connection
    already has `tool_scope`, an allowlist checked on both search and
    invoke; the template relies on it.

---

## Phase 4: Fixes found along the way

Small and independent; each can be its own change.

| Fix | Where |
|---|---|
| Hosted dry run rejects every artifact that calls an agent ("the node rejected the workflow artifact"); pure workflows and `wf/now` run | Runtara Cloud deployment of the dry-run node: compare its component set and versions with the server's |
| Stale authoring note: a workflow with control or suspending steps "cannot be published as a workflow-agent"; `publish_workflow_agent` has no such check | `runtara-server/src/mcp/tools/workflows.rs:518` |
| `usableAsAiTool` is `!parks` with `parks` hard-coded true; nothing reads or enforces it | remove from `api/services/compilation.rs:1524-1572` |
| The harness's fake wait host reports every ended child as completed, so `Children::fail` reads as a completion with null output | `OtherRuns::end` in `runtara-workflows/tests/lisp_component/mod.rs` takes a status and an error |
| WIT says a task "is cancelled and reaped when the launch ends", and lists embedded child workflows as tasks; neither is so | `runtara-wit/wit-p3/api/runtara-api.wit:357-359` |
| `query-workflow-runs` and `get-latest-run` read any workflow's records without the `InvocationHistoryRead` check `docs/workflow-records.md:81` describes | decide: document that runs read across the tenant, or check it |

**Status of the in-repository fixes:**

- **Done:** the publishing note and `usableAsAiTool`; the harness wait host
  (`end_as`); the WIT `tasks` comment.
- **Decided, documented:** a run's cross-workflow reads need no
  `InvocationHistoryRead`. A run carries no user whose permission could be
  checked, so `docs/workflow-records.md` now says so and points to the
  run-permissions note (Phase 5).
- **Not here:** the hosted dry run, a deployment outside this repository
  (see Follow-ups).

Related behaviour, to decide on rather than fix blindly:

- **Capacity retries poll.** A child run refused for capacity re-suspends on
  a 3–8 s timer with no end unless the call has a timeout
  (`runtara-lisp-component/src/lib.rs:2468-2481`). Waking waiters when a
  slot frees would make it passive.
- **The tenant limit can be overshot.** The wake scheduler relaunches woken
  runs without an admission check (`wake_scheduler.rs:61-129`).
- **Pausing a parent leaves its children running.** Cancel cascades only
  once the parent has ended. For agents, pausing the agent should pause its
  in-flight tool runs.

---

## Phase 5: Run permissions (before offering agents broadly)

Today a run carries tenant, instance and launch, nothing narrower
(`binding.rs:10-19`). Any run may `control/start` any approved workflow of
its tenant (`control.rs:127`). The API's permission checks
(`WorkflowExecute`, `InvocationHistoryRead`, restricted API keys, spaces)
never apply to runs. So nothing limits what an agent, or a workflow it calls,
can reach beyond curation.

- **A run carries a permission set:** allowed workflows by scope, allowed
  control operations, and optionally allowed connections. It is set when the
  run is started (by a trigger, a caller, or a parent) and stored with the
  run.
- **Children inherit it and may only narrow it.** `start_child` (with every
  `control/start` and published-agent start) refuses what the parent's set
  does not allow, and stores the child's set as the intersection.
- **Enforced in the engine** (`NativeControl::start`, `start_child`), not in
  the guest. A tool workflow that uses `control/start` is then bounded too.
- **The agent template passes its scope** as the narrowing for the tools it
  starts, so "this agent can reach only these workflows" becomes true at any
  depth.
- **Done as a design note:** `docs/run-permissions.md`. It covers what a run
  may do today, the permission set a run would carry (`start` as a scope
  rule, `signal`, `control`, `connections`, `reads`), intersection for
  children, where the engine enforces each, storage on the child's admitted
  request (as `executionTimeoutMs` already rides), how approvals interact,
  open questions, and an order of work. No code.
- **Its own design note before any code:** storage, how a trigger and an API
  call set the initial set, the default (the full tenant, as today), and how
  approvals interact. Today any `WorkflowExecute` caller who queues a version
  approves it (`execution_engine.rs:1056-1062`).

---

## Use case: an agent that builds and tests workflows

Not a phase of its own: it is the template from Phase 3 pointed at Runtara's
own MCP server.

- **Tools:** an MCP toolset whose connection is the tenant's own `/mcp`, with
  a Runtara API key, sealed. The authoring loop is already there:
  `get_workflow_authoring_schema`, `create_workflow`, `edit_source`
  (`check_only`), `dry_run_prepare`, `dry_run`, `deploy_latest`,
  `execute_workflow_wait`, `why_execution_failed`. The agent lists and
  describes connections and refers to them by id. It never sees a secret.
- **Gates:**
  - **Deploy needs a person.** The key's scope must not deploy or execute.
    The agent proposes a diff and dry-run results through a signal-waiting
    tool, and a person deploys. An approved version is runnable by any run of
    the tenant, so a deploy is where an agent would gain authority.
  - **Live tests** (`test_capability`, real executions) are allowed only for
    read-only capabilities, or after approval.
  - **The builder cannot edit itself** or other agent workflows: exclude
    them from its key or scope.
  - **Turn limit.** Raise `maxIterations`; authoring takes many turns.
- **To check before relying on it:**
  - whether a workflow's MCP agent can reach the tenant's own `/mcp` (the
    loopback through seal; in split deployments, engine to public API);
  - whether MCP tools can be scoped per key finely enough (write and dry-run
    without deploy).

---

## Order of work

1. **Phase 1.1**, the conformance suite over the three providers that exist.
2. **Phase 1.2**, Anthropic; and **1.3**, Mistral and OpenAI-compatible. These
   can run in parallel once 1.1 exists.
3. **Phase 1.4**, the feature matrix; and **1.5**, the overlap cleanup.
4. **Phase 4** fixes, any time. The hosted dry run first, since authors
   depend on it.
5. **Phase 2.1–2.4** and **Phase 3**: discovery, tool calls, memory, timeouts,
   and the documented template with its test.
6. **Phase 2.5**, removing `wf/ai-agent`, once the template covers its uses.
7. **Phase 5**, run permissions: design note first, before agents are offered
   to non-engineers or a workflow-building agent is enabled.

## Verification, per phase

| Phase | Checks |
|---|---|
| 1 | `cargo test -p runtara-ai`; `cargo test -p runtara-agent-ai-tools`; `cargo test -p runtara-connections` (with snapshots refreshed); `scripts/build-agent-components.sh`, then the `runtara-component-host` and `runtara-workflows` integration tests from CI |
| 2, 3 | `cargo test -p runtara-workflows --features direct-wasm-integration-tests` (the template's test included); `cargo test -p runtara-component-host --features component-integration-tests` for `list-workflows`; the server's control tests with `db-integration-tests` |
| 2.5 | Everything above, plus `cargo test -p runtara-dsl`, the validation WASM build (`wasm-pack build crates/runtara-validation-wasm --target web`) and `dump_openapi` |
| 4 | Per fix, the owning crate's tests |
| 5 | Engine tests for narrowing at `start_child`; `e2e/test_served_tenants.sh` (row-level security as a plain role) |

## Decided questions

- **Map-literal inputs (L023): kept.** The rule is Runtara's, not the
  compiler's: `expr_map` in `runtara-dsl/src/lisp_steps/read.rs:268-280`
  requires the *keys* of an agent call's input to be written out. Every
  *value* may be any expression, so dynamic content passes through
  (`{:inputs {:data args}}`, `{:args (:args args)}`, as the spike does). The
  step model keeps an agent's input per field (`AgentExpr.input`), which the
  console's field editing, step summaries, dry-run preparation and per-field
  schema checks rely on. Only a capability whose top-level keys are known
  only at run time would need more, and none does; such a capability takes
  its dynamic part as one object field.
- **Per-tool timeout: 1 hour of active time, configurable** (2.2), enforced
  on the tool's run as its execution timeout. A wall-clock limit is optional
  and unset by default.
- **Embeddings, images and other features a provider lacks:** unsupported
  means an `AI_TOOLS_UNSUPPORTED_FEATURE` error (1.4), not best effort.
- **Model ids:** provider-specific strings. No aliases.
- **Callers of `openai/*` and `bedrock/*`:** none, so 1.5 removes the
  overlapping capabilities outright.

## Findings

From the research and the spike (December 2026), for reference.

- **A parent waiting on a child holds nothing.** The published-agent call
  (`runtara_effect.child-run`, `runtara-lisp-component/src/lib.rs:2419-2581`)
  and `wf/wait-for-instances` both park the run, release its process and its
  admission reservation, and are woken when the child ends. A relaunch finds
  the same child (`child_operation`, `api_launches.rs:1271-1282`;
  `control_start.rs:82-84`). A suspended run holds no slot, so parents
  waiting on children cannot deadlock the tenant limit.
- **There is no default timeout.** A call without `:timeout-ms` waits as long
  as the child does, and a suspended parent keeps the child alive
  (`wake_scheduler.rs:519`).
- **Runs carry no narrower authority than their tenant.** See Phase 5.
- **Discovery does not exist yet.** Only the REST list filters workflows by
  space; MCP's `list_workflows` filters by folder. See 2.1.
- **Suspension inside the AI loop already works** for the form's
  `:wait-for-signal` tool (lisp-component test
  `a_wait_for_a_signal_is_a_tool_of_the_ai_agent_and_its_turn_is_not_asked_again`).
  E131 and E132 still refuse a suspending or control capability as a form
  tool.
- **The spike** (`spikes/ai-agent-workflow/`, with `FINDINGS.md`) passes on
  the lisp-component harness, as described in Phase 2.

## E2E run

The AI-related e2e scripts were run against an isolated server built from
this branch (throwaway Postgres and Valkey, local auth), and against one
built from `origin/main` (#527) as a baseline:

| Script | This branch | `origin/main` |
| --- | --- | --- |
| `test_mcp_agent.sh` | pass | pass |
| `test_dsl_p1_fixes.py` | 6 pass; B1 fails | 6 pass; B1 fails |
| `test_dsl_remaining_fixes.py` | 21/24 | 22/25 (its extra check, B6, is the removed form's) |

The failures are the same on both: B1 (a `fn` in a signal's response
schema), E149 (handler nesting), C10 and E3 (runtime variables). None is
about AI; all predate this work.

## Follow-ups outside this repository

- **runtara-frontend.** Its AI-agent step editor and the `AiAgent` canvas
  node, `updateAiAgentStep` and `aiAgentStepId` are gone from the API (2.5).
  A call of a published agent workflow is an ordinary agent step. The console
  could also:
  - show the new `connection:<integration>` tags of `ai-tools` capabilities;
  - list the Anthropic, Mistral and OpenAI-compatible connection forms
    (served by the API, so they appear without changes);
  - stop reading `usableAsAiTool`, which publishing no longer answers.
- **Runtara Cloud's dry-run node.** It rejects every artifact that calls an
  agent ("the node rejected the workflow artifact"), while pure workflows
  run. Compare its component set and versions with the server's; since #521,
  a dry run runs the artifact a real run runs.
- **runtara-compiler.** No change needed: the map-literal rule (L023) is
  Runtara's own (`runtara-dsl`).


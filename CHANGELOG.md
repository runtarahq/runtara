# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

> This file tracks release notes starting at **1.7.0**. Earlier tagged releases
> (`v1.0.21` through `v1.6.18`) are available as git tags; their history lives
> in `git log`.

## [Unreleased]

**16.0.0: breaking.** A run's durable records are kept under one key scheme,
the durability keys of the Runtara Lisp compiler's `runtara-durable-keys`
crate, and step IDs are lowercase letters, digits and `-`. Nothing
migrates: migration 060 empties the tables whose rows are keyed by an old
key, and a run in flight when this lands fails at its first record (its
artifact writes keys the workflow API now refuses) and can be started
again. Recompile every workflow.

**15.0.0: breaking.** Tenants are rows of the server database (`runtara-server
tenants`), with their operational limits; entitlements (tiers, feature gates,
agent allow-lists) are gone; connection credentials are protected by seal
alone. Nothing migrates: see Removed for what is no longer read, and enter
again any connection stored before this release.

**15.1.0** adds the agent catalog's summaries, search and schema batches
(additive: every existing answer is unchanged), and a partial catalog for the
browser's validator.

### Changed

- **runtara-compiler at `f636135`: a call's options are written before it
  (breaking).** `^{:id "x" :max-retries 2} (http/http-request {..})` is the
  one way a call takes options; a map after its arguments is one more
  argument, and every source, test, example and e2e workflow here is
  written so (runtara-compiler#13). The language now refuses clashing step
  IDs (E152) rather than numbering them, a future whose failure nothing reads
  fails its `let` (W098 warns of one), and metadata on a loop or mapping form
  with no effect in it (L010). Runtara's kernel and canvas read the new forms
  of the tree (`when`, `if-let`, `and`, a pattern wherever a name is bound)
  and expand a `defn-` call with the workflow's helpers; a UI edit gives a
  future that is a step of its own an `:id` where its binding's name is
  taken. Whether an effect may suspend is Runtara's to say
  (`lisp_declarations::may_suspend`), no longer the declaration's. The
  durable record envelope is version 2, an effect's outcome in the
  runtime's exact encoding: a record kept before does not read, and a run
  in flight fails at it. `RunStep.continuationOf` is gone (no step ever had
  one). Recompile every workflow, and rewrite trailing options maps.
- **runtara-compiler at `cdc28da`: a step's description says where its ID
  came from.** The compiler's description says `idFrom` (`name` for an ID
  made from an `:id` or a binding, `derived` for one made from what the
  step does) in place of `named`, which read as "has a name to show"
  (runtara-compiler#12). The component host's reader of a description and
  the server's record of a module's steps read it, and a description or
  record kept before still reads as `named` (`id_from_name`); W083 warns of a step whose
  ID is derived. `RunStep.named` is unchanged: whether the author gave the
  step a name to show.
- **A stand-in for a type's API stands in for its provider.** In end-to-end
  tests (`RUNTARA_STAND_IN_API_BASES`, seal's `Allowances::api_bases`), a
  stand-in's origin also answers for the type's token and revocation
  endpoints and for every host its hooks ask (`Allowances::stood_in`), so
  an OAuth type, hooks included, can be authorized against a mock of its
  provider.
- **A guest's outbound request is the environment's, not the server's.**
  `NativeOutboundHttp`, the connection resolver and the presign service move
  from `runtara-server` to `runtara-environment` (`outbound_http`), with the
  server's settings (`RUNTARA_STAND_IN_API_BASES`, `ADAPTIVE_RATE_LIMITING`)
  handed to it: a test runner calls a provider with a sealed connection,
  through seal, with no server (`runtara-test-runner`'s `sealed_outbound`).
- **A declared connection type can have seal sign each request.** Its
  secret's injection may be `azureSharedKey` (`account`, `service`, and
  `presign` for a blob's shared access signature), as a compiled type's
  could, and a store address step may keep its whole path
  (`{"storeOrigin": {}}`). A URL is presigned for any connection whose
  sealed key may presign one.
- **A compile placed on an executor names its agent catalog instead of
  carrying it.** The request held the whole catalog inline (about 6.8 MB
  of JSON with the bundled agents), which every compile sent and its
  compiler parsed again; on a node that meters fuel, the parse alone ran
  out of it. The placed compiler now hands the catalog as a file its
  compile may fetch by SHA-256 (`agent_catalog_sha256`, as #371 made
  possible), kept for the 16 catalogs in use, and a warm compiler fetches
  each once for all its compiles. Compiles in this process are unchanged.

- **One durability key scheme.** Every record of a run (a step's result, an
  effect's outcome, a retry attempt, a delay, a wait, a state write, an
  agent's operation and deadline) is keyed `frame(.frame)*[_record]`: the
  steps around the record, outermost first, each with its pass
  (`each-order~3.charge_e7`), built and read only by `runtara-durable-keys`
  (pinned with the compiler, rev `4f457dd`). The plug's own keys (by group
  and site number), the runtime module's (with their module addresses and
  `lisp/<what>/…` records) and the version-2 JSON keys are gone, with their
  attempt, retry-sleep and retry suffixes: a retry record is `X_r<n>`. A wait's signal id, a state write's key and a wait's
  key are durability keys too (`<frames>_w`, `<frames>_s`), and name no
  run.
- **The store collapses by prefix ranges.** A checkpoint's `scope` is its
  key's frame path; recording a step's result deletes the rows at that
  frame path and in the ranges `X.` and `X~` inside it, under the "C"
  collation. A state write's and a wait's records are kept with no scope,
  and a retry from a step finds by them what it clears.
  `RetryRecordTarget` is a step's frame path (`frame_path`);
  `RETRY_RECORD_PASS`, `checkpoint_scope::loop_closure`, `child_closure`,
  `module_key` and `MODULE_ADDRESS` are gone.
- **Keys travel unencoded.** The workflow API takes a key as one raw path
  segment (`/v1/checkpoints/{id}`, `/v1/signals/custom/{id}`,
  `/v1/state/{key}`, `/v1/inputs/{signal}`, `/v1/waits/{key}`) and answers
  `400 invalid`, with the error envelope, for a segment that is not one,
  an encoded one included. `encode_path_key` and `decode_path_key` are gone
  (`runtara_workflow_api::validate_key` checks a key); the SDK sends keys as
  they are and never sends a text that is not one.
- **Step IDs are `[a-z0-9-]`, 1 to 64 characters.** A graph's step id
  outside the rule is refused (`E154`, beside `E136`; `error` stays
  reserved). The steps a child workflow brings in are `<call>-<step>`, the
  AI agent's `<agent>-turn`, `<agent>-tool-<name>` and
  `<agent>-memory-load|compact|save` (`runtara_dsl::lisp_steps::inner_step_id`).
- **A step view's scope id is a frame path** (`rows~0.while-1~2`), and the
  `/steps` view's `RunStep` gains `named` and `continuationOf`, from the
  compiler's description.

- **The tenants a server serves are kept in its database.** The server
  database's `tenants` table lists them, and `runtara-server tenants
  list|add|remove` keeps it. A running server follows the table (see
  below); removing a tenant keeps its data. On an empty table the first
  start adds `TENANT_ID`, which stays the primary tenant and must be among
  them.
  `RUNTARA_SERVED_TENANTS` is no longer read. One server database is one
  set of tenants: every process on it serves them all. `migrate-tenant`
  adds the tenant it copies to the target's. The API and intake database
  roles (`scripts/roles/`) may read `tenants`.

- **The served tenants follow the table while the server runs.** A tenant
  added with `runtara-server tenants add` is served within seconds, without a
  restart: its requests, webhooks, triggers, cron, compilations and live
  events are taken up as they are for a tenant served from the start. A
  tenant removed is no longer served within seconds: its requests are
  refused as any unserved tenant's, and the work kept for it (trigger
  consumers, cron, admission-counter leases, live-event subscriptions) stops;
  its data stays. Every process hears the change on the table's channel
  (`runtara_tenants`) and reads the table again each minute in case it missed
  one. `tenants remove` refuses the primary tenant (`TENANT_ID`, which it
  reads as the server does): the server answers for it wherever a request
  names no tenant. `runtara_environment::claim_scope::set_claim_tenants` may
  be called again, and `claim_tenants` returns an `Arc<[String]>`.

- **A tenant's limits are on its row in `tenants`.** `runtara-server tenants
  set TENANT --max-workflows 5 --api-requests-per-minute null ...` sets
  `max-concurrent-executions`, `api-requests-per-minute`,
  `compilations-per-hour`, `workflow-calls-per-minute`,
  `object-model-bulk-request-limit`, `max-workflows`, `max-object-schemas`
  and `max-api-keys`, and `--oauth-apps a,b` (or `'*'`) the platform OAuth
  apps the tenant's connections may use; `tenants add` takes the same, and
  `tenants list` prints each tenant's settings (`--json` for JSON). A limit a
  row leaves NULL is the server's default, `RUNTARA_DEFAULT_<LIMIT>` (for
  example `RUNTARA_DEFAULT_MAX_WORKFLOWS`), and without one there is no
  limit. Every process keeps the served tenants' limits in memory and applies
  a change within seconds, as the table announces it (`runtara_tenants`). A
  request over a limit is refused with the one code `LIMIT_EXCEEDED`, naming
  the limit and its value: `429` with `Retry-After` for a rate or the runs in
  flight (the API rate limit's refusal was `TENANT_RATE_LIMITED`), `403` for a
  count or a bulk request's size.

- **Agent output schemas are compact (R-A5).** A capability's `output`
  (`FieldTypeInfo`) no longer writes a nested object type out in full
  wherever it is used: a type used in more than one place, or inside itself,
  is defined once in the output's new `definitions` map and referred to by
  the new `typeRef` property; every nested object type carries `typeRef`
  (its name). Each capability's output stays self-contained. Xero's
  catalog entry goes from 9.7 MB to 0.78 MB (its `get-invoices` capability
  from 1.2 MB to 74 KB), PayPal's from 1.7 MB to 0.84 MB; an output without
  nested object types is unchanged. `FieldTypeInfo::expanded()` (and
  `CapabilityInfo`/`AgentInfo::expanded()`) gives the inline form, exactly
  what was answered before; `capability_to_api_expanded` builds it
  directly. A client reading nested `fields` below an output's top level
  resolves `typeRef` against `definitions`.

### Removed

- **Runtime variables.** The runtime binds no variables of its own: `_index`,
  `_item`, `_workflow_id` and the graph DSL's other runtime variables are
  gone, with `runtara-dsl`'s `PUBLIC_RUNTIME_VARIABLES`, the validator's
  `getPublicRuntimeVariablesJson`, the MCP authoring schema's
  `runtimeVariables`, and the `_workflow_id` the engine added to a run's
  input. Reading one is reading an undeclared variable (L043); a workflow may
  declare a variable of such a name. The rule that refused `try` handlers
  nested past four levels (E149) is gone too.
- **Microsoft Teams.** The `teams` agent, the `teams_bot` connection type,
  and the per-request endpoint reference (`endpoint_ref`: a signed binding
  that moved a request's base URL to a Bot Connector conversation) are
  gone, with `RUNTARA_ENDPOINT_REF_SECRET`. A `teams_bot` connection no
  longer loads.
- **What the workflow language does, as agents.** `text` keeps only
  `hash-text`, `from-base64`, `to-base64`, `detect-encoding` and the
  `regex-*` capabilities, and `transform` only `from-json-string` and
  `to-json-string`; the rest (case, trim, split, pad, truncate, wrap,
  slugify, compare, count, extract numbers, emails or URLs; and extract,
  paths, filter, sort, group, map fields, coalesce, append, flat-map,
  lengths) is written in Runtara Lisp (`runtara.string`, `get-in`,
  `assoc-in`, `filter`, `sort-by`, `group-by`, …). So is
  `render-template`: a Jinja template is a language inside the language,
  and a workflow builds its text with `str` and `str/join`.
  `as-byte-array` is gone too: the language has no bytes, and a file
  travels as base64. A workflow that calls one fails to compile.
- **Agents in runtara.** `slack`, `mailgun`, `sqs`, `openai`, `crypto`,
  `compression`, `csv`, `xlsx`, `xml`, `text`, `transform` and
  `azure-blob-storage` are built in runtara-integrations and staged from its
  archive, with their ids unchanged.
- **A tenant's default file storage.** Nothing outside a workflow works
  with a tenant's storage, and nothing read the `object_storage` default or
  the connection's `isDefaultFileStorage` flag: both are gone from the API
  (a create or update that still sends `isDefaultFileStorage` is refused, as
  any unknown field is), and a migration drops
  the column and the defaults that named it. A connection is still the
  default for an agent (`defaultFor`).
- **Azure Blob Storage in the platform.** `azure_blob_storage` is a
  connection type declared in runtara-integrations, not compiled here: the
  server no longer rewrites an Azure copy source (the agent names it
  whole), and runtara keeps no Azure signer of its own. Its
  `endpoint_suffix` and `endpoint_override` fields are gone: a sovereign
  cloud, Azure Stack or Azurite is the one `endpoint` field, the account's
  blob endpoint whole (Azurite's with the account,
  `http://127.0.0.1:10000/devstoreaccount1`). A connection that set either
  old field is saved again with `endpoint`; one in the public cloud keeps
  its sealed key as it is.
- **The `wf/ai-agent` form.** An AI agent is an ordinary workflow
  (`docs/examples/ai-agent.rt`, `docs/ai-agent-workflow.md`), so the form,
  its step kind (`AiAgent` on the canvas, `updateAiAgentStep`, its
  connection, child-workflow and dry-run entries, `aiAgentStepId` of a
  pending input) and the E131/E132 contexts of its tools and memory are
  gone. A source calling `wf/ai-agent` is refused as any member of
  `runtara.core` there is none of (`L015`). Nothing migrates.

- **Orphaned `runtara-text-parser` crate, unused DSL deps/features, and
  obsolete CLI/scripts.** Removed `crates/runtara-text-parser` (left over from
  native chat removal), dropped 5 unused dependencies from `runtara-dsl`
  (including `jiff` with `tzdb-bundle-always`, `indexmap`, and `num-*`),
  removed the dead `lisp-poc` Cargo feature chain and unused
  `runtara-environment` → `runtara-agent-suspension` dependency, and deleted
  the obsolete `runtara-compile` binary, broken `runtara-workflow-stdlib`
  measurement scripts, `opencode.json`, and completed planning docs.

- **Parallel bare-module Lisp harness and PoC crates (`runtara-lisp-module`,
  `runtara-runner-delegate`, `runtara-lisp-cli`).** Migrated all unique AI
  agent, durable-boundary, truthiness, hierarchical agent discovery, and
  lost-executor fencing tests onto `runtara-lisp-component` and
  `runtara-environment`, then removed the parallel bare-module runtime and
  retired the early delegating-runner and Lisp CLI/REPL PoC crates.

- **Object Model CSV import/export HTTP endpoints.** Removed
  `POST /api/runtime/object-model/instances/schema/{name}/export-csv`,
  `.../import-csv/preview`, and `.../import-csv` along with
  `csv_import_export` handlers/services/DTOs and `runtara-server`'s `csv`
  dependency. Workflows use `runtara-agent-csv` with
  `runtara-agent-object-model` instead.

- **Legacy JSON `ExecutionGraph` DSL and `/specs` endpoints.** Removed the
  pre-Lisp JSON `ExecutionGraph` / `Step` schema structs, `runtara-dsl::spec`
  and `build.rs` spec generation, `StepMeta` derive macro, legacy JSON graph
  validation (~20k LOC in `runtara-workflows`), `validateExecutionGraphJson` /
  `getStepTypesJson` / `getStepTypeSchemaJson` browser WASM exports, and the
  `/api/runtime/specs/*`, `/api/runtime/steps`,
  `/api/runtime/metadata/workflow/step-types`, and
  `/api/runtime/workflows/{workflowId}/validate-mappings` routes.
  `POST /api/runtime/workflows/graph/validate` now accepts Runtara Lisp
  `lispSource` only.

- **Native chat (`conversations`).** The `/api/runtime/workflows/{id}/conversations*`
  HTTP routes, `rtc_*` conversation tokens (`AuthMethod::ConversationToken`),
  MCP tools (`conversation_send`, `conversation_read`, `conversation_list`,
  `conversation_stop`), the built-in `conversation` agent (`reply`, `send`,
  `history`), AI-to-conversation streaming (`stream` on `ai-tools`),
  `WorkflowDto.supportsChat`, the nine internal engine wire operations, and
  `runtara_store_postgres::notices` are gone. Forward migration
  `20261210000000_remove_conversations.sql` drops `conversations`,
  `conversation_messages`, `conversation_events`, `conversation_tokens`,
  trigger `conversation_said`, and function `runtara_conversation_said()`.
  `RUNTARA_CONVERSATION_QUEUE_BOUND`, `RUNTARA_CONVERSATION_STREAMS`,
  `RUNTARA_CONVERSATION_RETENTION_DAYS`, and
  `RUNTARA_CONVERSATION_ACTIVITY_DAYS` are no longer read. External messaging
  platforms integrate for HITL through `wf/wait-for-signal`, intake webhook
  triggers, and `control/send-signal`.

- **The old key formats and their fixtures**, the `*-key` functions of the
  workflow stdlib's WIT (nothing implements them), the internal variable
  `_durable_key_version`, and `runtara-workflows`'
  `tests/fixtures/checkpoint-keys/`.

- **Entitlements.** Pricing tiers, feature gates (database, API and MCP are
  always on), the per-tenant agent allowlist (every installed agent is
  available), `GET /api/runtime/entitlements`, the codes
  `ENTITLEMENT_REQUIRED`, `ENTITLEMENT_LIMIT_EXCEEDED` and
  `AGENT_NOT_ENABLED`, the product events `plan.changed` and
  `quota.exceeded`, the plan-check record (the `metadata` table), and the
  host hooks `ServerOptions::entitlements` and `ServerOptions::oauth_apps` are
  gone, as is `runtara_connections::AgentAccess`. `RUNTARA_PRICING_TIER`,
  `RUNTARA_ENTITLEMENTS_JSON`, `RUNTARA_ENTITLEMENT_OVERRIDES_JSON`,
  `RUNTARA_TENANT_ENTITLEMENTS_JSON`, `RUNTARA_TENANT_ENTITLEMENTS_FILE` and
  `RUNTARA_TENANT_ENTITLEMENTS_FILE_POLL_SECONDS` are no longer read: set
  limits with `runtara-server tenants set` and `RUNTARA_DEFAULT_*` instead.
  Nothing is migrated.

### Fixed

- **A cancelled run stops its calls under way, cleanly.** A run waiting on
  an agent's call (an HTTP request) did not hear of a cancel until the call
  returned, and was aborted once the cancel's grace ran out, recorded as an
  unclean cancellation. The runtime now waits for its cancel beside its
  calls (`runtara:api/signals.await-cancel`, a long poll of
  `POST /v1/signals/lifecycle/cancelled?waitMs=`): on a cancel it asks every
  call under way to stop, which closes its request, acknowledges the cancel
  and stops, so the run ends cancelled within about a second. The calls are
  given up, not failed: no `try` handler runs for them.
- **A step's schema refuses what it does not read.** A wait's
  `:response-schema` field with an option a schema field has no use for
  (`:enum-options`) is refused (L021), and an `:enum` that is not a vector
  (L023), as the language refuses them in a workflow's own schemas; both were
  ignored.
- **A space counts the calls of another workflow it hands work to.** A call
  of `workflow.<id>/run` runs in the caller's run, and its step's kind is the
  call: `handoffsToday` counted steps of the retired `EmbedWorkflow` kind,
  and so none.
- **A Lisp step's reported outputs are plain JSON.** The runtime hands a
  step's outcome to the plug in its exact encoding, and since
  runtara-compiler `d0bb497` its error too. `step_debug_end` reported those
  bytes as they were, so a failed step's `error.code` read as null and a map
  in a step's outputs read as `{"~m": [...]}`. The plug now decodes the
  outcome and reports its plain JSON.
- **An S3-compatible connection's URLs are presigned.** The host's presign
  service named the S3 type `s3_storage`, which is no connection type, and
  refused every S3 connection; it now asks the connection's sealed policy.
- **The AI Tools capabilities take their provider from the connection.**
  `text-completion`, `image-generation`, `vision-to-text`, `vision-to-image`
  and `embed-text` no longer need `provider`: a Mistral connection is served
  without one, and with the connection's default model. A `provider` that is
  not the connection's own is refused (`AI_TOOLS_PROVIDER_MISMATCH`) instead
  of being sent to the wrong API. An answer whose content is a list of chunks
  (Mistral's, among other OpenAI-compatible APIs) is read as its text chunks,
  in the AI Tools agent and in `runtara-ai`, streamed or not; an answer with
  no text says what came instead of "Missing content".
  A provider's 501 (a server that cannot do what was asked: an
  OpenAI-compatible server started without embeddings) is no longer retried,
  and a 408 or 409 now is, in the AI Tools agent as in `runtara-ai`.
- **Every Bedrock model through one API.** `text-completion` and
  `vision-to-text` on Bedrock called each model's own InvokeModel format,
  for Claude and Titan ids alone, so an inference profile
  (`global.anthropic...`, which current Claude models need) and Amazon Nova
  were refused; they now use Converse, as `chat-turn` does. Tools are no
  longer declared `strict`, which Nova refuses the call for, and Nova but
  Micro may read images. Image generation and editing on Bedrock are
  refused as unsupported (`AI_TOOLS_UNSUPPORTED_FEATURE`), before any call:
  they were written for Stability's retired models, and every call failed
  with "The provided model identifier is invalid". Nova Canvas, Bedrock's
  image model now, takes a request of its own and is not yet served.
- **Current models as defaults.** OpenAI's default is `gpt-5.5` (and
  `gpt-5.4-mini` for structured output), Anthropic's `claude-sonnet-5-5`;
  they were `gpt-4o`, `gpt-4o-mini` and `claude-sonnet-4-6`. The
  recommended models follow (OpenAI `gpt-5.5`, `gpt-5.4`, `gpt-5.4-mini`;
  Anthropic `claude-sonnet-5-5`, `claude-haiku-5-5`; Bedrock adds Nova 2
  Lite). Gemini's and Mistral's are unchanged.
- **What a call asks of a model is sent as asked.** OpenAI's reasoning
  models were told apart by name (`o1`, `o3`, `o4`), so GPT-5 calls failed:
  a token limit goes in `max_completion_tokens` on an OpenAI connection,
  which every OpenAI model takes. `chat-turn`, `chat-completion` and
  `summarize-memory` no longer send a temperature of their own (0.7, 0.3),
  which reasoning models refuse; and a temperature, `top_p` or `stop` that
  a call does give is sent, where an o-series model dropped it silently: a
  model that does not take it says so.
- **Anthropic's structured output is native** (`output_config.format`):
  current Claude models refuse the forced tool it was asked through.
- **Bedrock's default model is one Bedrock serves.** It was
  `anthropic.claude-sonnet-4-6`, which Bedrock refuses on demand (current
  Claude models are served through an inference profile): a Bedrock call
  that named no model failed. It is now
  `global.anthropic.claude-sonnet-4-6`, the global inference profile.
- **OpenAI images on current models.** `image-generation` defaulted to
  DALL·E 3 and sent `response_format`, which OpenAI now refuses; it
  defaults to `gpt-image-2`, with DALL·E's parameters sent only to a DALL·E
  model. `vision-to-image` never sent its image (a JSON body where OpenAI
  takes a multipart upload): it now sends the image, and the mask if any,
  as files to `/v1/images/edits`, also with `gpt-image-2`.

- **A run that waits for its workflow's compile starts when the compile
  finishes.** A trigger that finds its workflow not yet compiled queues the
  compile and, as before, leaves its event for the retry after
  `TRIGGER_PENDING_RETRY_DELAY_MS` (10 seconds by default). It now also
  waits for that compile, for up to half that delay, and retries the event
  the moment it finishes: a first run after an edit or a deploy no longer
  pays 10 seconds for a compile of well under one. Each delivery is retried
  early at most once; a compile that takes longer is left to the ordinary
  retry.
- **An SMTP relay that cannot be reached no longer holds up an invitation.**
  Sending one invitation through `RUNTARA_SMTP_URL` gives up after 10
  seconds, connect included. Before, a relay that could not be reached held
  the caller for lettre's minute (longer than an operator's agent waits), and
  one that took the connection and never answered held it for good. Once the
  relay itself fails, the remaining invitations of the request are not tried. The invitations stand and their links are answered
  as before, marked as not emailed.

### Added

- **AI model catalogs from the providers' own lists.**
  `scripts/update-ai-model-catalogs.py` lists each provider's models, keeps
  the chat models, and asks each a chat call as runtara makes it: the
  catalogs `GET /api/runtime/metadata/llm-models` serves (OpenAI, Anthropic,
  Gemini, Mistral, Bedrock) list the models that answer, where they listed
  a hand-kept few (Anthropic's stopped at Claude Sonnet 4.6, now through
  Claude 5.5). Bedrock's says which models take tools and a schema, and
  which the account could not yet call.

- **Amazon Bedrock API key connections** (`bedrock_api_key`): a Bedrock API
  key and its region, sent by seal as a bearer token to that region's
  Bedrock runtime alone, instead of an AWS access key that signs. Every AI
  Tools capability serves it as it serves `aws_credentials`.

- **Pull mode for executors.** An executor started with
  `RUNTARA_EXECUTOR_PULL=true` listens for nothing. It asks each server for
  the placement API calls meant for it
  (`GET /executor/v1/executors/{boot}/requests?wait_ms=`), answers them
  through its own placement routes and posts the answers back (`POST .../replies`),
  over the mutual TLS it registers on (`Registration.pull`). Placing,
  following, stopping and prewarming are the same calls, carried the other
  way, so a server reaches an executor behind NAT or a firewall that admits
  nothing in. A call the executor never took counts as never sent, and the
  server tries the next executor. The server's half is
  `runtara_runner_sdk::tunnel::Tunnel`, for any placer.
- **A run's guest output, after the run.** `GET /v1/runs/{id}/stderr?from=`
  answers what the guest wrote to standard error once the run ended, for as
  long as its state is kept (capability `stderr`). `runtara-executor` keeps
  up to 64 KiB of it.
- **A runner SDK: `runtara-runner-sdk`.** What every runner is built on, out
  of `runtara-executor`. It covers telling servers it is here (placement
  groups included), the placement API over mutual TLS, and the deployment's
  certificates. It also covers seeing each run through: the workflow fetched
  over the run's channel as that run, the guest's workflow API calls relayed
  there with the launch's credential, and a failed outcome posted for a guest
  that posted none. A runner supplies a `Launcher` (how it holds a workflow
  ready and starts one guest) and a `main` around `Node::bind`.
  `runtara-executor` is now that SDK with a `ProcessLauncher` (`runtara-run`
  per run). Its public paths (`tls`, `pki`, `protocol`, `registration`,
  `runs`, `Executor`, `Config`) are unchanged, and `Config::runner` and
  `selftest` are public for runners built elsewhere.
- **`runtara-run` on its own.** The bundle build also writes
  `runtara-run-<version>-<os>-<arch>.tar.gz` (the binary, its license,
  VERSION), which release uploads beside the bundle, for runners that start it
  per run.
- **`e2e/test_executor_runner.sh` takes `EXECUTOR_BIN`:** another runner
  built on the SDK runs runtara's executor suites in the executor's place.
- **Placement groups for executors.** `RUNTARA_PLACEMENT_GROUPS` (a JSON
  list of `{"name", "tenants", "runners"}`) gives tenants executors of
  their own. An executor in a group serves that group's tenants alone; a
  tenant in a group runs on that group's executors alone and waits when
  none is here, never running on a shared one; every other tenant runs on
  the executors in no group. A guest kept under another tenant (a compile)
  is placed for the tenant it works for. An executor is placed in a group
  by its name (`RUNTARA_EXECUTOR_NAME`), and is told the tenants it serves
  in every answer to its registration (`Registered.tenants`, or
  `except_tenants` for a shared one), so moving it between groups takes
  effect at its next call while its runs go on. It refuses a placement or a
  prewarm for any other tenant (`403 tenant_not_served`), and any at all
  before its server's first answer; a server that sees that tries the next
  executor. Unset, nothing changes: every executor
  serves every tenant. Metrics: `runtara.executor.group.live_runners` and
  `runtara.executor.group.unplaced`, by `group` (`shared` for executors in
  none).
- **An executor says what it is.** `Registration.runner`: its kind, version,
  isolation (`process`, `container`, `vm`), optional memory and CPU, and
  its capabilities. Optional; an executor that sends none is a `process`
  executor.
- **Limits for the server's own guests.** A compile or validation placed on
  an executor carries `Place.limits` (an 8 MiB WebAssembly stack, fuel
  refilled at each yield), for runners that meter instructions or size
  stacks below that. `runtara-run` already gives more and ignores it.
- **One MCP URL for every workspace.** Where a process serves several tenants
  through an identity provider, bare `/mcp` verifies only who the caller is,
  and every workspace tool takes a required `workspace_id`, verified on each
  call as a REST request naming that tenant is (an API key acts in its own
  tenant only). A missing id answers `WORKSPACE_REQUIRED`, a workspace the
  caller may not use `WORKSPACE_NOT_FOUND`, both as tool errors; a result's
  `_meta` names the workspace it acted in. The new `list_workspaces` tool
  answers as `GET /api/runtime/me/tenants` does. Nothing is kept between
  calls. `/mcp/{tenant}`, and bare `/mcp` with one tenant or no identity
  provider, are unchanged.
- **Protected-resource metadata for bare `/mcp`** at
  `/.well-known/oauth-protected-resource/mcp` (RFC 9728 §3.1), whose resource
  is `{MCP_RESOURCE_BASE_URL}/mcp` unless `MCP_RESOURCE_URI` says otherwise;
  a `401` on bare `/mcp` points at it.

- **PrestaShop 9 workflow agent (`prestashop`) and `prestashop_client_credentials`
  connection type.** Generated via `scripts/connector_gen` from PrestaShop
  9.2.1's Admin API OpenAPI 3.1 spec with 40 capabilities covering products and
  combinations, categories, customers and addresses (including hand-written
  `search-customers` for PrestaShop's `phrases[i]` query format and polymorphic
  result shape), order returns and order messages, and catalog lookups
  (languages, carriers, countries, tax rules groups, manufacturers, and
  suppliers). Uses sealed OAuth 2.0 `client_credentials` against
  `/admin-api/access_token`, with `seal` scoping the client secret strictly to
  the token endpoint and the minted Bearer token to the 13 commerce API path
  prefixes (blocking admin, employee, module-upload, and credential-minting
  endpoints on the same host).

- **Per-tenant MCP OAuth protected-resource discovery (RFC 9728).**
  `GET /.well-known/oauth-protected-resource/mcp/{tenant}` serves protected
  resource metadata for each served tenant when `MCP_RESOURCE_BASE_URL` and
  `OAUTH2_ISSUER` are set (`resource: <base>/mcp/{tenant}`,
  `authorization_servers: [<issuer>]`, `bearer_methods_supported: ["header"]`,
  `scopes_supported: ["openid", "profile", "email"]`), answering 404 for
  unserved tenants or when unconfigured. Unauthenticated requests to MCP
  routes (401) carry `WWW-Authenticate: Bearer resource_metadata="…"` pointing
  at the tenant's metadata URL (or the root metadata URL when `MCP_RESOURCE_URI`
  is set on a tenant-less route), omitted on non-MCP routes, non-401 responses
  and unconfigured deployments. The host of `MCP_RESOURCE_BASE_URL` and
  `MCP_RESOURCE_URI` is also added to MCP's allowed hosts automatically.

- **Freshdesk workflow agent (`freshdesk`) and `freshdesk_api_key` connection
  type.** Generated via `scripts/connector_gen` with 24 capabilities covering
  Freshdesk API v2 tickets, ticket conversations (list, reply, private/public
  notes), contacts, companies, groups, ticket fields, search, and current agent
  lookup. Authenticates over HTTP Basic (`<api_key>:X`) via `seal` with a
  server-managed companion password sentinel, exact-path and prefix scoping on
  `<subdomain>.freshdesk.com`, and route/method allowlisting keeping API keys
  off admin, role, automation, contact-to-agent promotion (`make_agent`), and
  mutating metadata routes, with a default rate limit of 1 req/s (burst 5).

- **Zapier workflow agent (`zapier`) and `zapier_client_credentials` connection
  type.** Generated from Zapier's official OpenAPI 3.1 specifications (Tables,
  Stored Actions, and Trigger Inbox APIs) with 34 capabilities covering Zapier
  Tables (tables, fields, records CRUD and querying), Stored Actions and action
  run polling, and Trigger Inboxes and message lease/ack/release workflows.
  Authenticates via form-encoded OAuth2 client credentials (`scope=external`,
  `audience=zapier.com`) at `zapier.com/oauth/token` with `seal` path-prefix
  allowlisting on `api.zapier.com` keeping tokens off credential-minting and
  connection-management routes, plus a default rate limit of 1 req/s (burst 3).

- **The agent catalog is browsed and searched as summaries; schemas come on
  demand** (R-A1–R-A3). `GET /api/runtime/agents` with `q`, `limit` or
  `cursor` answers a page of agent summaries (`{ agents, nextCursor }`: id,
  name, description, connection types, side effects, capability count,
  whether the tenant published it) and, without them, the full list as
  before. `GET /api/runtime/agents/{name}/capabilities` pages one agent's
  capability summaries (id, name, display name, description, tags, side
  effects); `GET /api/runtime/capabilities/search?q=&per_agent=` searches
  every agent's, grouped by agent, each group with its best `per_agent`
  (default 5, at most 50) and a cursor for more of that agent's; `POST
  /api/runtime/capabilities/schemas` answers up to 100 capabilities' full
  schemas at once, under their agents, and lists those not found. Pages are
  cut by an opaque cursor over a stable order (best match, then id; `limit`
  default 50, at most 200), so an agent published while a client pages
  neither repeats nor skips one. Matching ignores case and diacritics and
  ranks an exact id or name, a prefix, a word prefix, a substring of a name,
  then of a description. The listing, search and capability answers carry an
  `ETag` (the server's build and a digest of the tenant's agents' metadata)
  and `Cache-Control: private, max-age=60`, and answer `304` to a matching
  `If-None-Match`; CORS allows `If-None-Match` and exposes `ETag`. The engine
  answers the summaries in one operation (`AgentCatalogOf`), so a separate
  API process does not fetch every agent's schemas to list them. MCP follows:
  `list_agents` answers pages of summaries (`q`, `limit`, `cursor`), the new
  `search_capabilities` the grouped search, and `get_capability` one schema.

- **The browser's validator works with a partial catalog** (R-A4).
  `addAgentCapabilities(json)` merges agents and capabilities (an `AgentInfo`
  array, or the schema batch's answer as it is) into the loaded catalog,
  making a partial one if none is loaded; `agentCatalogComplete()` tells the
  two apart. Against a partial catalog an agent or capability not loaded is
  unknown yet, not missing: no `E020`/`E021` (graph or Lisp), and nothing of
  a step using one is checked against a schema; what is loaded is checked as
  before. A catalog pushed whole by `initAgentCatalog`, and the server's
  validation, are unchanged.

- **An agent can declare a connection type for a service that takes OAuth2
  client credentials.** A declared connection type may now be based on
  `http_oauth2_client_credentials`, beside `http_basic`, `http_api_key` and
  `http_bearer`. Its declaration fixes `token_url`, written out in full, so
  the client secret goes to the endpoint the agent names and the token to
  the declared base URL, whatever a connection's stored parameters say; the
  user enters the client id and secret and neither URL. The secret is
  sealed, and the token got and kept, as the base type's are.

- **SendGrid agent, generated from Twilio SendGrid's OpenAPI 3.1 specs.**
  Twenty-seven capabilities: transactional plain-text/HTML email sending
  (`send-email`) and dynamic/legacy template email sending
  (`send-template-email`, returning `X-Message-Id`, supporting `sandbox_mode`,
  attachments, categories, custom args, scheduling, and connection
  `default_from`/`default_from_name` fallback via `describe_connection` guest
  metadata); transactional template and version management (`list-templates`,
  `get-template`, `create-template`, `update-template`, `delete-template`,
  `create-template-version`, `activate-template-version`); verified sender
  listing (`list-verified-senders`); bounce and global suppression management
  (`list-bounces`, `get-bounce`, `delete-bounce`, `list-global-suppressions`,
  `add-global-suppressions`, `get-global-suppression`,
  `delete-global-suppression`); and Marketing Campaigns contacts and lists
  (`upsert-contacts`, `search-contacts`, `get-contacts-by-email`,
  `get-contact`, `delete-contacts`, `list-lists`, `create-list`, `get-list`,
  `update-list`, `delete-list`). The new `sendgrid_api_key` connection type
  pins sealed Bearer API keys strictly to the configured region host
  (`https://api.sendgrid.com` for `global`, `https://api.eu.sendgrid.com` for
  `eu`) and allowlists only the required mail, template, sender, suppression,
  and marketing API paths (refusing credential-management and admin endpoints
  such as `/v3/api_keys`), trims API keys as entered, and supports optional
  `default_from` and `default_from_name`. Limited by default to 5 requests/s
  with a burst of 10. SendGrid `errors` array and singular `error` payloads
  are extracted into error messages, HTTP 401 (`SENDGRID_UNAUTHORIZED`) is
  separated from HTTP 403 (`SENDGRID_FORBIDDEN`), 429 honors `Retry-After`,
  and reads (including `search-contacts` and `get-contacts-by-email`) retry
  on network errors and 5xx while ambiguous writes fail with
  `SENDGRID_OUTCOME_UNKNOWN`.

- **Twilio agent, generated from Twilio's OpenAPI specifications (`twilio/twilio-oai`).**
  Twenty-one capabilities across three Twilio services: SMS/MMS/WhatsApp
  messages (`send-message`, `get-message`, `list-messages`, `update-message`,
  `delete-message`), voice calls (`create-call`, `get-call`, `list-calls`,
  `update-call`, `delete-call`), incoming phone numbers
  (`list-incoming-phone-numbers`, `get-incoming-phone-number`), Lookup v2
  phone validation (`lookup-phone-number` on `lookups.twilio.com`), and
  Verify v2 OTP workflows (`list-verify-services`, `create-verify-service`,
  `get-verify-service`, `delete-verify-service`, `create-verification`,
  `get-verification`, `update-verification`, `check-verification` on
  `verify.twilio.com`). The new `twilio_credentials` connection type accepts
  an Account SID (`AC…`), an optional scoped API Key SID (`SK…`), and a sealed
  Auth Token / API Key Secret sent as HTTP Basic; seal pins requests to
  messaging, voice, and phone-number sub-paths under the account on
  `api.twilio.com` (refusing the bare account resource and `/Keys.json`) plus
  the `lookups` and `verify` named endpoints, limited by default to 10
  requests/s with a burst of 20. `scripts/connector_gen` now supports
  `application/x-www-form-urlencoded` request bodies and per-spec named
  endpoints (`endpoint:` / `connection_path_prefix:` on `specs:` entries).

- **Dropbox agent, generated from an OpenAPI document of its API v2.** Twenty-one
  capabilities: list folders (`list-folder`, `list-folder-continue`, and
  `list-all-files` paging up to a configurable cap), read metadata
  (`get-metadata`), create folders (`create-folder`), delete, move and copy
  files or folders (`delete-item`, `move-item`, `copy-item`), search files
  (`search-files`, `search-files-continue`), list file revisions
  (`list-revisions`), get 4-hour temporary download links
  (`get-temporary-link`), save a public URL into Dropbox (`save-url`,
  `check-save-url-status`), create, list and revoke shared links
  (`create-shared-link`, `list-shared-links`, `revoke-shared-link`), inspect
  the connected account and quota (`get-current-account`, `get-space-usage`),
  and upload or download files (`upload-file` and `download-file` on
  `content.dropboxapi.com`, with base64 or UTF-8 text and strict-ASCII
  `Dropbox-API-Arg` encoding). The new `dropbox_oauth` connection type
  authorizes a Dropbox scoped app (App key and App secret trimmed as saved,
  HTTP Basic token exchange, `token_access_type=offline` for permanent
  non-rotating refresh tokens) and declares the `content` named endpoint so
  seal attaches Bearer tokens to both `api.dropboxapi.com` and
  `content.dropboxapi.com`. Limited by default to 5 requests/s with a burst of
  10. HTTP 409 responses map to `DROPBOX_NOT_FOUND`, `DROPBOX_CONFLICT`,
  `DROPBOX_INSUFFICIENT_SPACE`, `DROPBOX_INVALID_PATH`, or transient
  `DROPBOX_RATE_LIMITED` (for `too_many_write_operations`); 429s honor
  `Retry-After` or Dropbox's JSON `retry_after`; reads retry on network errors
  and 5xx while ambiguous writes fail with `DROPBOX_OUTCOME_UNKNOWN`. Not
  covered: Dropbox Business / Team endpoints, chunked upload sessions, and
  longpoll notifications.

- **FreshBooks agent, generated from an OpenAPI document of the FreshBooks
  accounting API.** Forty-two capabilities: list, read, create, update and
  delete clients, invoices, payments, items, taxes, expenses, estimates and
  credit notes, and list and read expense categories. An update marks an
  invoice or an estimate sent (or emails it) and records an estimate's
  acceptance; an invoice created with `estimateid` is linked to the estimate
  it is made from; a list takes FreshBooks' own filters (`search`, lists sent as
  `search[ids][]=…`), its order and paging, and an invoice's, an estimate's
  or a credit note's lines with `include`. FreshBooks publishes no OpenAPI
  document, so the agent's is written from its API reference and its
  answers on a test account, and keeps them as response examples. A record is
  deleted as FreshBooks deletes it, by setting its visibility, which keeps it
  restorable; a tax by `DELETE`. FreshBooks' errors are read from its
  envelope: an unknown record, or a deleted one used in a request, is
  `FRESHBOOKS_NOT_FOUND` (getting a deleted record answers it, with
  `vis_state` 1), a missing or invalid field `FRESHBOOKS_VALIDATION_FAILED`
  naming the field, a request that collided with another change
  `FRESHBOOKS_CONFLICT` (retried). A request runtara refused to send (a
  connection with no business account yet) says that nothing was sent. The new
  `freshbooks_oauth` connection type authorizes a FreshBooks app with OAuth
  2.0 and rotates its refresh token on every refresh. A login can belong to
  several businesses: after authorization the host asks FreshBooks' identity
  API which, and keeps the connection's requests under the one business
  account it names (`/accounting/account/<id>`), the only one there is or
  the one entered in the connection, never a business it is only a client
  of; reconnecting never moves it to another. FreshBooks keeps one
  authorization per login and app, so a connection per business takes an
  app per business. It is limited by default to 4 requests/s with a burst
  of 8, which keeps one connection under FreshBooks' 250 writes a minute.

- **Braintree agent, generated from Braintree's GraphQL schema.** Sixteen
  capabilities: charge or authorize a payment method (a vaulted one's ID or a
  client nonce), capture an authorization (in part too), refund a
  transaction (in part too), and reverse one (a void before settlement, a
  full refund after); read a transaction (its status history and refunds)
  and search them by order ID, creation time and status, a page at a time;
  add a shipment's tracking to a PayPal transaction; create and search
  customers, vault a payment method for one and delete it; search and accept
  disputes; check the connection (`ping`); and settle a transaction at once
  in the sandbox. The schema is the one Braintree publishes with its
  changelog (braintree/graphql-api), pinned to a commit, and every request
  names that schema's date as its `Braintree-Version`. The new
  `braintree_api_keys` connection type takes the environment (production or
  sandbox) and an API key pair, both keys trimmed as they are saved; seal
  sends them as HTTP Basic to that environment's host only. It is limited by
  default to 5 requests/s with a burst of 10. A charge, authorization,
  refund or reversal Braintree declines or rejects is no result but
  `BRAINTREE_PAYMENT_DECLINED`, with the transaction's ID, status and the
  processor's response, so a workflow never reads it as paid; reading a
  declined transaction is no error. So is a card whose verification fails
  when it is vaulted (it is not stored), with the verification's ID.
  Payments take an idempotency key, which answers the first request's result
  when sent again; one sent while that first request is still being
  processed is `BRAINTREE_REQUEST_IN_FLIGHT`, retried after a wait. A refused
  input is `BRAINTREE_VALIDATION_ERROR` (naming the input),
  an unknown ID `BRAINTREE_NOT_FOUND`, and Braintree's limit a retried
  `BRAINTREE_RATE_LIMITED`; a write that gets no answer, a 5xx or an
  internal error fails with `BRAINTREE_OUTCOME_UNKNOWN` instead of being sent
  again. Not covered: webhooks, client tokens and Drop-in, subscriptions,
  in-store readers, and the legacy XML gateway API.

- **Shopware agent, generated from Shopware's Admin API spec.** Seventeen
  capabilities: search and read orders, update them and their deliveries
  (tracking codes), and move an order, a delivery or a payment to another
  state (process, complete, ship, paid, cancel, …); search, read, create
  (variants too), update and delete products; search, read, create and update
  customers; and Search Entities, a search of any of Shopware's records, which
  finds the IDs a create needs (a tax, a currency, a sales channel, a country).
  The agent is generated from the spec Shopware publishes for its 6.7.16.1
  release (shopware/admin-api-reference), which is OpenAPI 3.2. What a record
  refers to (an order's line items, deliveries and payments) comes back as
  JSON when a search asks for it with `associations`. The new
  `shopware_client_credentials` connection type takes the store's address
  (the Administration's, `…/admin`, works too) and an integration's access key
  ID and secret access key, both trimmed as they are saved (Shopware shows the
  secret once, to be copied); the token is requested from
  `<store>/api/oauth/token` and lasts ten minutes. It is limited by default to
  5 requests/s with a burst of 10. Every request asks for plain JSON, and every create and update asks
  for the record back. A request that is not a read (a GET or a search) and
  gets no answer, a 5xx or an answer it cannot read fails with
  `SHOPWARE_OUTCOME_UNKNOWN` instead of being sent again; a create given an
  `id` of its own can then be looked up. Only a read is retried, and a
  request that never reached the store: one refused with a 429, or one the
  host could not get a token for while the store could not be asked. An
  unknown id is `SHOPWARE_NOT_FOUND`, an update of one too, and an error
  names each field Shopware refused (`/0/taxId`).
  Not covered: the JSON:API format, the Store API, bulk writes
  (`_action/sync`), media uploads, documents, and webhooks.

- **`connector_gen` takes OpenAPI 3.2 specs, records that refer to one
  another, and update bodies that repeat a path parameter.** A 3.2 spec is
  rendered as 3.1 where the listed operations use nothing 3.2 added (`fetch`
  names what they use otherwise). `opaque_records: true` makes a property
  that refers to another record (a schema with an `id` of its own) any JSON,
  so records that refer to one another and back are no infinite types.
  `path_parameters_win: true` leaves out of a request body a field named like
  a path parameter of the same operation (Shopware's `PATCH /product/{id}`),
  giving the operation a copy of the body schema of its own. An
  `operation_names` entry may give the step's `label`, which wins over the
  vendor's summary. A `number` of `format: float` is an `f64`, not an `f32`
  that would change a vendor's amounts. The existing generated agents are
  unchanged.

- **WooCommerce agent, generated from the REST schema a store serves.**
  Twenty-four capabilities: list, read, create, update and delete orders
  (status changes cover holding, cancelling and completing them), list and add
  their notes, and list, read and create their refunds (by amount and by line
  item, through the payment gateway or recorded only, restocking or not);
  list, read, create, update and delete products, list, read, create and
  update their variations, and list product categories; list, read, create and
  update customers. WooCommerce publishes no spec: the agent is generated from
  what a stock WooCommerce 11.3.1 store answers at
  `/wp-json/wc/v3?context=help`, kept in the crate with one addition (a
  refund's `line_items`, which the endpoint takes though its schema marks them
  read-only). The new `woocommerce_api_key` connection type takes the site's
  address (with the path WordPress lives under, if any), a REST API key's
  consumer key and its secret, sent as HTTP Basic under that address to
  `<store>/wp-json/wc/v3`; WooCommerce reads a key over HTTPS only. It is
  limited by default to 5 requests/s with a burst of 10. A request that is
  not a read and gets no answer, a 5xx or an answer it cannot read fails with
  `WOOCOMMERCE_OUTCOME_UNKNOWN` instead of being sent again: WooCommerce has
  no idempotency key, and an update sent twice adds its new line items again.
  That includes a refund answered with a 500: WooCommerce gives the same
  answer to one the payment gateway cannot make and to one whose gateway call
  failed after the money may have been returned. Only a GET, or a request
  refused with a 429, is retried. A list in the query is sent as PHP reads one
  (`status[0]=…`). An unknown id is `WOOCOMMERCE_NOT_FOUND`, and an error
  says which argument WooCommerce refused and why. Lists answer the page's
  records: a page of fewer than `per_page` is the last.
  Not covered: OAuth 1.0a signed requests (WooCommerce over plain HTTP), a key
  sent in the query string for hosts that drop the `Authorization` header,
  batch endpoints, coupons, webhooks, and filtering variations by attribute.

- **`connector_gen` reads a WordPress site's REST index.** A spec with
  `format: wordpress` is the index a site serves of a REST namespace
  (`/wp-json/<namespace>?context=help`), turned into OpenAPI 3.1 by
  `wordpress_source.py`: route patterns become typed path parameters, a
  GET's or DELETE's arguments the query and a POST's or PUT's a JSON body,
  WordPress's own types JSON Schema's, and each operation is named after its
  path (`listOrderRefunds`). A request body takes no defaults, since some are
  the site's own settings. `field_types` also reaches a schema written inside
  another, by the path to it (`shop_order.line_items.items.image`). The
  existing generated agents are unchanged.

- **Magento / Adobe Commerce agent, generated from Magento's REST schema.**
  Twenty-nine capabilities: search and read orders, comment on, hold, unhold
  and cancel them, invoice, ship (with tracking), add a track to a shipment
  and refund them, and search invoices, shipments and credit memos; search,
  read, save, update and delete products and read the category tree; search
  and save source items, search sources and read a stock item; search, read,
  create and update customers; and read the store views and their
  configuration. Magento publishes no spec of its own, so the agent is
  generated from the schema a stock Magento Open Source 2.4.9 install serves,
  kept in the crate. Every search takes Magento's search criteria as one
  `searchCriteria` object (filter groups, filters, sort orders, page size and
  page), where the schema allows one filter. The new `magento_access_token`
  connection type takes the store's address (with the path it lives under,
  if any) and an integration's access token, sent as a Bearer token under
  that address to `<store>/rest/all/V1`, Magento's global scope; the store
  must allow integration tokens as standalone Bearer tokens (Stores →
  Configuration → Services → OAuth). It is limited by default to 5
  requests/s with a burst of 10. A request that is not a read (an invoice, a
  shipment, a refund, an update) and gets no answer, a 5xx or an answer it
  cannot read fails with `MAGENTO_OUTCOME_UNKNOWN` instead of being sent
  again: Magento has no idempotency key, and an update sent twice adds its new
  images or options twice. Only a GET is retried. A list in the query is sent
  as PHP reads one (`storeCodes[0]=…`). An unknown id or SKU is
  `MAGENTO_NOT_FOUND`, and Magento's error messages are filled in, without
  the trace a store in developer mode adds.
  Not covered: requests signed with OAuth 1.0a, Adobe Commerce as a Cloud
  Service (Adobe IMS) and the endpoints only Adobe Commerce has.

- **`connector_gen` takes Magento's schema.** `operation_names` names an
  operation whose vendor id is not a name (`GetV1OrdersId` is generated as
  `getOrder`), and may describe it where the vendor's description misleads,
  and `query_objects` makes the query parameters a spec declares
  one per key of one object, at fixed indices, one free-form object input,
  required where the API needs it. A Swagger 2.0 parameter keeps its vendor
  extensions (`x-runtara-input-name`), and an operation that declares no 2xx
  response answers with no declared body instead of its `default` error's
  shape. The existing generated agents are unchanged.

- **Chat platforms reach a workflow with no code of theirs in the server**
  (`docs/native-chat-phase-5.md`). A webhook's run reads the request's
  headers (`data.headers`), without the caller's `authorization`, `cookie`
  and `proxy-authorization`. A connection type declares how its webhooks
  are signed (`runtara_connections::webhooks`), and a trigger bound to a
  connection checks every webhook that way with seal, in the engine and in
  intake: Mailgun's signature as before, Slack's (signed timestamp and
  body, refused after five minutes), and Telegram's secret token, which a
  Telegram Bot connection now takes as `webhook_secret`, is only checked,
  and is not handed to the run. An HTTP trigger with `synchronous: true`
  runs its workflow and waits, and a run whose output has `httpResponse`
  (`status`, `headers`, `body`) is answered with exactly that, there and
  on `http-sync`. The first adapter, Slack's, is two workflows and an
  install script in `examples/integrations/slack`. For end-to-end tests,
  `RUNTARA_STAND_IN_API_BASES` points a connection type's fixed API at a
  stand-in.

- **An AI Agent step's answer reaches its conversation as it is written.**
  In a run that carries a conversation, an AI Agent step asks its model
  to stream (OpenAI and compatible APIs, Gemini, Bedrock) and says the
  text as `reply_delta` pieces, gathered about every 50 ms, then the whole
  answer as the `reply` under the same `replyId`; the run is not answered
  for again from its output. A step whose name begins with `_` (its id,
  when it has no name) is not shown, nor one with an output schema.
  Nothing in the DSL changes. A run with no conversation calls its model
  as before. A streamed model call is held to bytes arriving, not to the
  120 s bound on an outbound call: no first byte in 60 s, or none for 30 s
  after, or 10 minutes in all, ends it (`RUNTARA_STREAM_FIRST_BYTE_SECS`,
  `RUNTARA_STREAM_STALL_SECS`, `RUNTARA_STREAM_TOTAL_SECS`), and the run is
  told the answer was cut. The workflow SDK reads an outbound answer a
  piece at a time (`http_streamed`), and so does `runtara-http`
  (`call_streamed_async`).

- **A generated agent can carry hand-written capabilities.** A generated
  capability is one API call; one that takes several in one step (read every
  page, look up and then change, send a file in parts) is written by hand in
  the crate's `src/custom.rs` and listed under `custom_capabilities` in
  `connector.yaml`. `generate` adds it to the agent's metadata and component
  export beside the generated ones, and refuses one whose id a generated
  operation already has, or whose input or output struct is named like a
  generated type (its fields would replace that type's). The existing
  generated agents are unchanged. `agent_component!` now also refuses, at
  compile time, two capabilities of one agent with the same id, which left
  all but the first unreachable; that holds for hand-written agents too.

- **With executors, a test of an agent's capability runs on one.** The
  call is compiled into a workflow of one step and run on an executor as a
  guest with no run behind it: no instance, nothing recorded. The server no
  longer runs it in its own process, and the answer's `engine` is
  `executor`. With no executor a test fails. Without executors nothing
  changes.
- **With executors, workflows are validated on one.** Saving a workflow
  validates it, and a server whose runner is executors places the
  validator as a guest there, as it places the compiler. The API asks the
  engine to validate (in a split deployment it validated itself), and the
  engine validates against the agents it has. There is no validating in
  the server instead: with no executor a workflow is not saved (E138),
  after a wait of up to ten seconds for one to say it is here, which a
  compile now waits too. The bundle carries the validator to place
  (`runtara-validate-placed.wasm`; `RUNTARA_VALIDATE_GUEST_WASM` names
  another), and a server with executors does not start without it. Without
  executors nothing changes.
- **Replies as they are written.** `conversation.reply` with `partial:
  true` says a piece of the reply its `replyId` names; without it, the
  whole reply. A conversation stream sends each piece as it is said
  (`reply_delta`: `replyId`, `offset`, `text`, with no event id), then the
  `reply`. Pieces are not kept.
- **A credential for one conversation.** `POST
  …/conversations/{key}/token` makes a token (`rtc_…`, an hour unless
  `ttlSeconds`, a day at most) for a page that talks to the workflow for
  its end user, in place of a tenant's credential. It reads and sends in
  that conversation (its state, messages, events and stop) and is refused
  everywhere else, MCP included; every message sent with it is from the
  `sender` it was made with. It acts as the member who made it, held to
  that conversation, and is verified again by an engine in another process.
- **A conversation for a model, and for an adapter.** Four MCP tools:
  `conversation_send` (send a message and be answered with its turn, so
  talking to a workflow is one tool call), `conversation_read`,
  `conversation_list` and `conversation_stop`. The built-in `conversation`
  agent gains `history`, what was said in the run's own conversation as a
  transcript (`{role, text, data, sender, at}`), and `send`, a message into
  a conversation with another workflow of the tenant, opening it with a
  reply workflow and `metadata` as it goes: how an adapter's inbound
  workflow hands a platform's message over. A conversation's `metadata` and
  `title` reach every run it starts and its reply workflow, as
  `data.conversation`, and `replyEvents` says what the reply workflow is
  started for (`reply` and `waiting_for_input` unless set; `run_ended` and
  `message_failed` may be added). An AI Agent step remembers by
  conversation when its memory's `conversationId` is mapped to
  `data.conversation.id`.
- **What a person and a UI need of a conversation.** `POST
  …/conversations/{key}/stop` stops the run that carries it (`run_ended`
  with `status: stopped`); the messages waiting keep their turn unless
  `clearQueue`. `GET /api/runtime/workflows/{id}/conversations` lists a
  workflow's conversations, most recently active first, a page at a time,
  each with the last thing said in it. A conversation has a `title` and
  `metadata` (an object of its client's, up to 4 KB), set when it is
  opened. Its events are read back from the newest (`order=desc`,
  `before=<seq>`) and by kind (`kinds=message,reply`), on a stream too. A
  conversation untouched for `RUNTARA_CONVERSATION_RETENTION_DAYS` (90) is
  removed, a run's working (`activity`) after
  `RUNTARA_CONVERSATION_ACTIVITY_DAYS` (7), and a deleted workflow's
  conversations with it; `0` keeps for ever. `migrate-tenant` copies a
  tenant's conversations.
- **A conversation is pushed, not polled.** A run says when it has
  something new (a Postgres notice in the runtime database, in the
  transaction that makes it so), its conversation is read then, and
  whoever reads the conversation is answered then: a reply reaches an open
  stream in tens of milliseconds, where it took up to a second. The stream
  (`Accept: text/event-stream`) says when everything kept has been sent
  (`caught_up`), tells the client when to connect again, and a tenant holds
  a bounded number open (`RUNTARA_CONVERSATION_STREAMS`, 64; one past it
  is `429 CONVERSATION_STREAMS_FULL`). For a client that makes one request
  at a time, reading takes `wait=<seconds>` (25 at most), and sending
  takes `wait=<seconds>` (120 at most) and answers with the message's
  whole turn. Conversations are still looked at every five seconds, for a
  notice that was missed.
- **A conversation's events have a contract.** Each event is one envelope,
  `{seq, turn, kind, body, createdAt}`, and every kind's body is a type in
  `openapi.json` (`ConversationEventKind`), so a client's types are
  generated. `turn` is the id of the message an event is for. What is said
  to a workflow is its own event, `message`, logged when it is sent. A
  reply (`conversation.reply`) may carry `data` beside its text, says what
  its text is written in (`format`: `markdown` unless `plain`), and with a
  `replyId` is said once in its run however often its step is run. A
  message may name the request it answers (`inReplyTo`) and then answers
  that one or fails. `run_started` and `message_delivered` still carry the
  message's text and sender, for clients written before `message`; read
  `message` for them.
- **A listener of intake's own.** With `RUNTARA_INTAKE_PUBLIC_LISTEN`,
  intake receives what anyone may send itself: a trigger's webhooks, the
  synchronous trigger and a provider's OAuth redirect, at the paths the API
  serves them at, and `404` for everything else. A deployment routes those
  paths to it at its edge, so that none of it passes through the API.
  `RUNTARA_INTAKE_LISTEN`, where the API hands it the same, is no longer
  required: intake needs one of the two. See `docs/roles.md`.
- **With executors, workflows are compiled on one.** A server whose
  runner is executors (`RUNTARA_RUNNER=executor`) places the compiler as a
  guest there, like a run: in a `runtara-run` that can open no file and
  make no socket, on a host with no database. It is served the compile's
  request and the components it names, and the server checks what it hands
  back as it does a sandboxed compile. The server no longer loads the
  compiler, and compiles nowhere else instead: a compile no executor takes
  fails, and a server with executors does not start without the compiler
  to place, `runtara-compile-guest.wasm`, which the bundle carries beside
  the components (`RUNTARA_COMPILE_GUEST_WASM` names another). Without
  executors nothing changes. `runtara-run` runs a WASI 0.2 command as well
  as a workflow, and gives it `wasi:http` 0.2 to the workflow API origin
  and nothing else; a workflow is given what it was
  (`docs/compiler-on-an-executor.md`).
- **A conversation with a workflow.** A conversation is a workflow, a key
  its client chose, and what has been said: found by `(tenant, workflow,
  key)`, kept until it is deleted, and carried by one run after another. A
  message can be sent at any time: it starts a run when none is active,
  answers what a run waits for, and otherwise waits its turn, in order, in
  a queue of 32 (`RUNTARA_CONVERSATION_QUEUE_BOUND`), past which it is
  refused with `429 CONVERSATION_QUEUE_FULL`. A message carries its
  sender's id for it and is sent once, and may carry who is speaking and
  attachments. Routes: `PUT`, `GET` and `DELETE
  /api/runtime/workflows/{id}/conversations/{key}`, `POST …/messages`, and
  `GET …/events`, a page of numbered events or, asked for as an event
  stream, a stream a client reads on from the last event it saw. A
  conversation may name a reply workflow, started with each reply and each
  "waiting for input". Nothing in it names a chat platform
  (`docs/native-chat.md`).
- **The `conversation` agent.** `reply` tells the user of a run's
  conversation something from any step of the run: text, and attachments
  by where to fetch them. A run that never calls it still answers with what
  it returns. Available on every tier.
- **The API and the engine as two processes.** `RUNTARA_ROLE=api` runs what
  takes requests from outside, and `RUNTARA_ROLE=engine` what runs
  workflows, keeps their state and uses connections' secrets; `all`, the
  default, is one process as before. The API role opens no runtime
  database, loads no key and no component, reaches no seal, and refuses to
  start if it is given the way to any of them. It asks the engine over
  mutual TLS (`RUNTARA_ENGINE_URL`, `RUNTARA_ENGINE_LISTEN`,
  `RUNTARA_ENGINE_TLS_DIR`) with a certificate of its own, which
  `runtara-executor init-pki --api-dir` issues and which the engine's
  listener alone accepts. The engine role binds no public listener and
  starts only with a seal of its own. Runs do not depend on the API: they
  outlive it, and an engine that is away is a `503` that says so, with
  nothing started. More than one API may stand in front of one engine. See
  `docs/roles.md`.
- **The engine decides, not the API.** An engine in a process of its own
  verifies for itself who each call is for: the API sends what the caller
  presented, and the engine answers an operation only for a caller who
  acts for its tenant, and only as far as the caller's role and API key
  scope allow, for reading as for changing something. `scripts/roles/` holds a database
  role for the API (its own records, nothing that starts or admits a run,
  no working across tenants: `runtara_system` is the engine's) and a
  Valkey user that cannot write the trigger, compilation or control
  streams.
- **Intake as a process of its own.** `RUNTARA_ROLE=intake` receives a
  trigger's webhooks and the synchronous trigger, where the API is given
  `RUNTARA_INTAKE_URL`. It holds no runtime database and no key, refuses to
  start if given either, and is a database role, a Valkey user and a seal
  caller of its own (`scripts/roles/intake-*`). A webhook is still accepted
  with the engine away. What checks a trigger's webhook is now kept with
  the trigger (`invocation_trigger.webhook_verification`, sealed), written
  by the engine. `runtara-executor init-pki --intake-dir` issues its
  certificate. Chat channel webhooks and OAuth redirects still go to the
  engine.
- **Workflows compiled in a sandbox.** With `RUNTARA_COMPILER_WASM` naming
  the compiler's WASI command (`runtara-compile-sandboxed.wasm`, which now
  ships beside the components), a workflow is compiled in a Wasmtime store
  of its own: no network, no environment, a bound on memory and time, and
  only the component files to read. It is given no database, key or way to
  seal, and what it hands back is checked. An engine in a process of its
  own (`RUNTARA_ROLE=engine`) requires it and refuses to start without it;
  a single process compiles as before unless given it. A compile in the
  sandbox makes the same bytes.
- **The split in the evaluation stack.** `docker-compose.roles.yml` is an
  overlay that runs seal, the engine and the API as three services, with
  the certificates, the API's database role and the Valkey users made for
  it. An engine says it is up on `RUNTARA_ENGINE_HEALTH_LISTEN` (`/health`
  and nothing else), since it binds no public listener.
- **seal as a process of its own.** seal, which holds connection secrets
  and sends their requests, ran in the server's process, which could
  therefore open every credential. `RUNTARA_SEAL_MODE=unix` or `mtls` has
  the server use a seal that runs beside it, on a Unix socket, or on another
  host over mutual TLS (`RUNTARA_SEAL_SOCKET`, or `RUNTARA_SEAL_ADDRESS` and
  `RUNTARA_SEAL_TLS_DIR`). That seal alone holds tenants' keys and the key
  that wraps them: a broken server can ask it to use a credential, toward
  the destination sealed into it and with each use in seal's audit log, and
  cannot read one. `in_process` stays the default. A server told of a seal
  of its own is refused a wrapping key (`RUNTARA_SEAL_WRAPPING_KEY`), and
  does not start if seal does not answer or lacks the keys the server's
  database still holds. `runtara-server seal-keys export` hands those keys,
  and the key that wraps them, over to seal, and `seal-keys forget` deletes
  the database's copy once seal answers for each. `docker-compose.seal.yml`
  adds seal to the evaluation stack. See `docs/seal.md`.

- **Workflows on an executor, each in a sandboxed process of its own.** With
  `RUNTARA_RUNNER=executor` the server runs no workflow itself: it places each
  run with a `runtara-executor`, a service on a host of its own that holds no
  database connection and none of the server's keys. Every run there is a
  `runtara-run` process that gives up files, sockets, new programs and other
  processes (seccomp and Landlock) before it loads the workflow, and whose
  guest reaches only the workflow API, over a socket pair to the executor.
  The server and the executor authenticate each other with certificates of a
  CA made by `runtara-executor init-pki`. The release bundle and the image
  carry the two new binaries; `docker-compose.executor.yml` adds the executor
  to the evaluation stack. Linux only; see `docs/executor.md` for what it
  isolates and what differs from the embedded runner (no debug mode).

- **Any number of executors, none of them configured.** An executor tells
  the server it is here (`RUNTARA_EXECUTOR_SERVER_URL`) and keeps telling it;
  the server places each run with the executor that has the most room and
  passes over one that is full, away or gone. Adding one is starting it, and
  a server that started again learns its executors from their next call. An
  executor fetches a workflow it does not hold from the server that placed
  the run, as that run, so nothing has to be sent to an executor beforehand
  and one that lost its cache recovers by itself. In the evaluation stack:
  `RUNTARA_EXECUTORS=3`, or `--scale executor=3`.

- **An API key sent with text around it.** `http_api_key` connections take
  a `value_format`, with `{}` where the key goes: `Token {}` sends
  `Authorization: Token <key>`. Empty means the key alone, as before, and
  existing connections are unchanged. A connection type an agent declares on
  `http_api_key` can fix the format, so its users enter the key alone
  (`docs/adding-an-agent.md`).

- **`connector_gen` generates agents for GraphQL APIs.** A `connector.yaml`
  with `graphql:` names the vendor's schema (an introspection endpoint, an
  SDL file or one in the crate), pinned by the sha256 of its sorted SDL, and
  each capability is an operation of ours in `operations/<name>.graphql`,
  checked against the schema. Its variables are the step's inputs, and its
  output is what its one top-level field returns, typed from the fields it
  selects; a list whose items may be null is a `Vec<Option<T>>`, which the
  step editor's metadata reads as a list of `T`. An input that may be null is
  an `Option<Option<T>>`, so an explicit `null` (which overrides a default or
  clears a value) stays apart from leaving the input out. Queries are reads and
  mutations side effects; the vendor's own scalars are typed in
  `graphql.scalars`. `check` also fails when an operation or the endpoint
  was edited without `fetch`. The OpenAPI path and the existing generated
  agents are unchanged.

- **BigCommerce agent, generated from BigCommerce's OpenAPI files.**
  Twenty-seven capabilities: list, read, create and update orders, read their
  products and shipping addresses, read the order statuses, create, list and
  update shipments (with tracking), read transactions, quote, issue and list
  refunds; list, read, create and update products, list their variants and
  update variants in a batch; set or adjust stock per location, list
  inventory and locations; and list, create and update customers. The new
  `bigcommerce_api_token` connection type takes a store-level API account's
  access token and the store hash (or the API path it is shown with), sends
  every request under that store's path on `api.bigcommerce.com`, and is
  limited by default to 4 requests/s with a burst of 10, as the store's quota
  is shared with its other apps; a 429 waits the quota's reset time. A request
  that is not a read and gets no answer, a 5xx or an answer it cannot read
  fails with `BIGCOMMERCE_OUTCOME_UNKNOWN` instead of being retried:
  BigCommerce documents no idempotency key, and an order, a refund or a stock
  adjustment sent again is made twice. A refund quote only calculates, so it
  is retried like a read. A V2 list with no matches, which BigCommerce answers
  with 204, is an empty list.

- **`connector_gen` takes BigCommerce's specs.** `connection_path_prefix`
  cuts the start every path shares (`/stores/{store_hash}`) and its
  parameters, which the connection's base URL carries. `title_types` gives a
  string schema the type its title names (BigCommerce's numbers are strings
  titled `float`), and `comma_separated_query_arrays` sends array query
  parameters as `id:in=4,5,6`.

- **A nullable field inside a generated agent's model keeps an explicit
  `null`.** A field of a record sent in a batch, or of an object input, was
  an `Option<T>`, so `null` was dropped and the vendor kept the old value:
  BigCommerce kept a variant's price override, Zoho CRM a record field a
  workflow meant to clear. It is now told apart from an absent field, as a
  top-level body field already was, and a `null` read from a response is
  kept. Specs in OpenAPI 3.1 (BigCommerce, Shippo, Zoho CRM) had their
  nullable fields ignored altogether, top-level ones included; they now
  render too. This regenerates the BigCommerce, Jira, PayPal, Pipedrive,
  Shippo, Slack, Zendesk and Zoho CRM agents (a template change).

- **PayPal agent, generated from PayPal's REST API OpenAPI files.** Twenty-one
  capabilities: create, read, update, authorize and capture orders and add or
  update their shipment tracking; read, capture, reauthorize and void
  authorizations; read and refund captures, and read refunds; add trackers in
  a batch, read and update them; search transactions and read balances; and
  list and read disputes. A failed step carries PayPal's `issue` and
  `debug_id`, a POST sent with a `PayPal-Request-Id` is retried after a timeout
  (PayPal carries it out once) while any other is not, and a tracker batch
  PayPal adds only in part fails with `PAYPAL_VALIDATION_FAILED`, naming the
  trackers it added. A capture PayPal declines or a refund that fails is an
  error, though PayPal answers it with 201; an order capture always asks for
  the whole order (`Prefer: return=representation`), as only that shows its
  captures. The new `paypal_client_credentials` connection type
  takes a REST app's Client ID and Secret, in production or the sandbox.

- **`connector_gen` takes PayPal's specs.** `server` gives specs that list
  different servers the one their paths are relative to. A field that is an
  `allOf` of a scalar schema and parts that only describe it is that scalar,
  schema keywords written on a parameter go into its schema, and an array body
  of models is a `Vec` of their structs (a template change).

- **eBay agent, generated from eBay's Sell API OpenAPI files.** Twenty-five
  capabilities for a seller: list and read orders, ship them (with tracking)
  and refund them; create, replace, list and delete inventory items, update
  prices and quantities in bulk; create, update, publish, withdraw and delete
  offers; manage inventory locations; and read the business policies and
  selling privileges. A bulk update eBay carries out only in part fails with
  `EBAY_VALIDATION_FAILED`, naming the entries it carried out (`saved`) and
  each one it refused, and eBay's error envelope gives a failed step its
  message and `errors`. The new `ebay_oauth` connection type authorizes the
  tenant's own eBay application (App ID, Cert ID and RuName) in production or
  the Sandbox. Production keysets also need eBay's Marketplace Account
  Deletion notifications handled, which this does not do.

- **An OAuth descriptor can send a connection field as `redirect_uri`.**
  `oauth_redirect_uri_param` names it (eBay's `ru_name`): it goes in the
  authorize URL and the code exchange, while the user still comes back to
  runtara's callback URL, registered with the provider under that name.

- **`connector_gen` merges specs served from one host under different base
  paths** (eBay's `https://api.ebay.com{basePath}`, one per API): each spec's
  path goes in front of its own paths. `html_descriptions` turns a spec's HTML
  descriptions into plain text, and a 204 answer no longer makes the schema a
  spec wrongly gives it the operation's output.

- **Sealed credentials.** A connection's secrets are sealed by
  [seal](https://github.com/runtarahq/seal) when the connection is saved, and
  seal is the only thing that uses them. A sealed secret is stored with the
  one place it may go, and seal uses it there: this process keeps a value it
  cannot send anywhere else. seal runs in the server process, so the server
  can still open every credential. `connection_data_entity.credential_format`
  says how a row's secrets are held (`seal`, or `cipher` for a row with no
  secret or one not sealed yet). Tenants' seal keys are kept in
  `seal_wrapped_key`, wrapped by `RUNTARA_SEAL_WRAPPING_KEY` (base64, 32
  bytes) or, without it, a key derived from
  `RUNTARA_CONNECTIONS_ENCRYPTION_KEY`; in that case they follow a rotation
  of the encryption key, wrapped again under the new one when the server
  starts or `reencrypt-connections` runs with the old key listed in
  `RUNTARA_CONNECTIONS_RETIRED_KEYS`. Editing a connection's base URL, or
  anything else that changes where its secret goes, needs the secret
  entered again. What is sealed, by kind of connection:
  - **A key or token sent with each request** (`shopify_access_token`,
    `hubspot_access_token`, `stripe_api_key`, `pipedrive_api_token`,
    `shippo_api_token`, `jira_api_token`, `openai_api_key`, `gemini_api_key`,
    `slack_bot`, `mailgun`, `mcp`, `http_bearer`, `http_basic`,
    `http_api_key`, and the types agents declare on the last three): seal
    attaches it and sends the request, whether an agent's, a model listing
    or a channel's reply. A `telegram_bot` token goes in the URL's path,
    where seal puts it.
  - **A webhook signing secret** (Slack, Mailgun) can be sent nowhere: seal
    checks a signature against it and answers yes or no.
  - **A webhook's secret token**, which a Channel trigger holds, is sealed
    too. seal sends Telegram's beside the bot token to register the
    connection's own webhook URL and no other, and checks the token of each
    inbound call against it. One this runtime does not register (no
    `WEBHOOK_BASE_URL`, or another platform) can be sent nowhere and is only
    checked. Secrets earlier releases stored readable in triggers are sealed
    when the server starts, as the same tokens.
  - **A key that signs requests** (`azure_blob_storage`, `aws_credentials`,
    `s3_compatible`): seal signs the request it sends, and a session token
    goes only with its key. A presigned URL or shared access signature for a
    sealed key is made by seal, for at most seven days as before; the key is
    not given to the presigning capability. A sealed AWS key signs for
    whatever service each request names, on AWS's hosts or on the
    connection's own endpoint; its IAM permissions are what limit it.
  - **A client certificate's private key** (`http_mtls`): seal presents the
    certificate on the connection it opens. Changing the certificate or the
    server CA needs the key again.
  - **An OAuth client secret used for client credentials**
    (`shopify_client_credentials`, `microsoft_entra_client_credentials`,
    `http_oauth2_client_credentials`, `zendesk_client_credentials`,
    `ups_client_credentials`, `teams_bot`): seal sends it to the token
    endpoint, and the access token comes back already sealed for the API.
    A sealed `teams_bot` reaches the Bot Connector hosts a service URL may
    name: `smba.trafficmanager.net`, `botframework.com`, and the names under
    them. A host in `RUNTARA_PROXY_ALLOWED_HOSTS` may stand for one (an
    emulator); seal matches the port, so list it as `host:port`.
  - **The tokens of an authorization-code connection**
    (`hubspot_private_app`, `quickbooks_online`, `xero_oauth`,
    `zoho_crm_oauth`, `http_oauth2_authorization_code`), and the client secret the connection
    holds: seal sends the secret with the authorization code, and the pair
    comes back already sealed. A refresh and a revocation go through seal
    too. A platform OAuth app's client secret is the deployment's own, not
    a connection's: it is sealed once, as it is entered, to a key of the
    platform's, to be sent only to the app's token endpoint for a code
    exchange or a refresh (and to its revocation endpoint), with any
    tenant's connection on the app; a connection on the app gets its tokens
    sealed too, to its tenant's key. The apps are kept in the database
    (`platform_oauth_app`), and `runtara-server oauth-apps put|list|remove`
    manages them: `put` reads the client secret from standard input, and
    nothing can read it back. `RUNTARA_OAUTH_APPS_FILE`, a file of apps with
    readable secrets, is no longer read. An app for a type with several
    token endpoints says which is its own in `--parameters` (a Zoho app's
    `data_center`), and a connection elsewhere cannot use it. The HubSpot account is not named
    to whoever confirms a flow started without a browser, since a sealed
    token is shown to no one.
  - **A Postgres password** (`postgres`): seal logs in and relays the
    session, through a Unix socket this process owns. seal is held to the
    protection the URL's `sslmode` asks for: `verify-full` verifies the
    server; `require` encrypts without verifying it; `disable` uses no TLS,
    and is sealed only for a host in `RUNTARA_PROXY_ALLOW_HTTP_HOSTS`. To a
    server that is not verified, seal logs in with SCRAM only, so the
    password is never sent: such a server must offer SCRAM. A URL with
    `prefer`, `allow`, `verify-ca` or no `sslmode`, or with anything else in
    its query, cannot be sealed and is refused. Where
    `RUNTARA_DATABASE_CONNECTION_GUARD` is off, seal may reach private
    database addresses too.

  **A secret is stored sealed or not at all, and is used only sealed.** A
  save whose secret seal cannot hold is refused, with the reason: a URL that
  carries a query, a fragment or credentials, plain HTTP for a host not in
  `RUNTARA_PROXY_ALLOW_HTTP_HOSTS`, a Postgres URL as above, an `http_basic`
  username with a colon, an MCP header of the connection's own in the
  credential's place, or a connection type this build does not know.

  An MCP connection's `extra_headers` may carry a credential under any name,
  so each value is sealed too, for the connection's server, and seal sets
  the headers on its requests. The API shows the header names with blank
  values: in an edit, a value left blank is kept, one entered replaces it,
  and a header left out is removed. Changing the server's URL needs the
  header values entered again.

  The platform supplies no object model database. `OBJECT_MODEL_DATABASE_URL`
  is no longer read, and the server makes no default connection: a tenant's
  object model database is a Postgres connection of the tenant's, which an
  operator enters once with `runtara-server object-model set --tenant-id <id>
  [--if-unset]`. The URL is read from standard input and stored sealed, so
  seal logs in with it and nothing can read it back; it must name its
  `sslmode`. A tenant with no default is told that one is needed. Tenant
  database connections are refused private addresses unless allowlisted
  (`RUNTARA_DATABASE_CONNECTION_GUARD` is `enforce` by default, always). The
  Docker Compose evaluation stack enters its own database for its tenant at
  start; `install.sh` and `bootstrap-install.sh` configure none, and say how
  to. The boot-time warning about the object-model role's privileges is gone
  with the database it checked.

  Connections an earlier release stored readable are sealed when the server
  starts, or by `runtara-server seal-connections [--tenant-id <id>]
  [--dry-run]`, which also counts the ones seal cannot hold
  (`unsealable`) and names each in a warning. Those are left as they are
  and cannot be used until their secrets are entered again in a form seal
  can hold. Sealing is one-way: a sealed secret is not stored readable
  again. When a tenant leaves, `runtara-server destroy-seal-keys
  --tenant-id <id> --confirm <id>` destroys its seal keys: everything
  sealed for it, in the database and in every copy of its rows, can then no
  longer be opened.

- **Zoho CRM agent, generated from Zoho's own OpenAPI files.** Fifteen
  capabilities over records of any module (leads, contacts, deals, …): list,
  read, create, update, upsert and delete them, list deleted ones, search them
  and run COQL queries; and read users, modules and the organisation. The new
  `zoho_crm_oauth` connection type authorizes a Zoho API Console app (the
  tenant's own, or a platform OAuth app) with OAuth 2.0. Zoho runs its login
  server and API per data centre, so the connection takes a `data_center` (us,
  eu, in, au, jp, ca, sa, uk, cn), and a callback from another data centre's
  login server fails with `account_unresolved`, naming the data centre to
  choose. The API host also names the environment (production, a Developer
  Edition, a sandbox), and a Zoho token works only on the environment of the
  organisation chosen on Zoho's consent screen, so after the code exchange the
  host asks Zoho which organisation that is and stores its environment, ID and
  name; the lookup goes through seal, and the tokens are sealed for the data
  centre's API hosts, whichever environment that turns out to be. Zoho issues
  a refresh
  token only for offline access, which the connection asks for, and keeps at
  most 20 per user and app: the oldest stops working, so a user who authorizes
  more than 20 connections with one app loses the first. It is limited by
  default to 2 requests/s with a burst of 5, the fewest calls at once Zoho
  allows. A batch Zoho writes only in part (207) fails with
  `ZOHO_VALIDATION_FAILED`, naming the records it wrote (`saved_ids`) and each
  one it refused; an empty search or list answer (204) is an empty output.

- **An OAuth connection type can run per region.** A descriptor's `oauth_hosts`
  function resolves the authorize URL, token URL and API host from the
  connection's own fields, from a table in code, so the parameters still cannot
  name a host and an unknown region fails closed. `oauth_authorize_params` adds
  fixed parameters to the authorize URL, and `oauth_token_header_prefix`
  replaces `Bearer` before the access token.

- **`connector_gen` takes APIs published as one spec per resource.** Specs whose
  `servers` differ only in their descriptions merge, and a parameter two of them
  define differently under one name gets each spec's name, as schemas already
  did. `omit_parameters` leaves out parameters no step input can carry,
  `read_operations` marks an operation that only reads though its method is not
  GET, and `field_types` retypes a property of a schema the spec types wrongly
  (Zoho's `$append_values`, an object its spec calls a string). An inline schema of an operation whose name has an acronym
  (`executeCOQLQuery`) is now generated under the name its uses refer to, and a
  property such as `status_reason__s` becomes a snake-case field. A
  `model_names` rename now renames the schema itself, so its struct and every
  use of it take the new name; before, its uses kept the old one.

- **`connector_gen` generates from a spec you write, and takes more of an API.**
  `spec: {path: openapi.yaml, sha256: …}` reads a spec kept in the crate, for a
  vendor that publishes none. `x-runtara-input-name` on a parameter or body field
  names the step input apart from the wire name. A `deepObject` query parameter
  with `additionalProperties` stays one object input, sent as `filter[key]=value`.
  `fetch` now refuses an input named `connection_id` or `_connection`: the
  platform sets those on every call, which would overwrite the value.

- **A per-tenant keyring needs no default key.**
  `TenantKeyedCipher::without_default()` seals and opens only the tenants
  given a cipher of their own and refuses any other, instead of sealing it
  under a shared default. A server boots with it, since everything it seals
  is encrypted, so a host that keys every tenant it serves no longer needs
  `RUNTARA_CONNECTIONS_ENCRYPTION_KEY` (or a placeholder cipher) for a
  default nothing should use.

- **Connection types declared by agents.** An agent can declare, in its
  `meta.json` under `connectionTypes`, a branded connection type that is a
  preset of a generic one (`http_basic`, `http_api_key` or `http_bearer`):
  its own name, category, icon URL and field labels, and a base URL template
  such as `https://{account}.vendor.example/api`. Users then connect the
  vendor, not a generic HTTP connection. The server registers the
  declarations of the agents it loads at boot, and refuses to start on an
  invalid one. A declared connection authenticates exactly as its base type,
  with the base URL rendered from the template. The template's host must end
  in literal labels and every substituted value must match its pattern, so a
  connection can choose the vendor's tenant but never another host. A
  declared type is listed, fetched and creatable only for tenants entitled to
  an agent that declares it. The connection-type API returns its `iconUrl`.
  Agents built outside this repository can now ship with their own connection
  type ([docs/adding-an-agent.md](docs/adding-an-agent.md#declared-connection-type)).
- **`http_basic` connection type.** HTTP Basic authentication with a username,
  a password and a required https base URL, for any API that takes Basic
  credentials. It has no default rate limit, like the other generic types.

- **Xero agent, generated from Xero's Accounting API spec.** Twenty
  capabilities: read the organisation, accounts and tax rates; list, read,
  create and update contacts, items and invoices; list and create credit notes;
  and list, read and create payments. The new `xero_oauth` connection type
  authorizes a Xero web app (the tenant's own, or a platform OAuth app) with
  OAuth 2.0 and Xero's granular scopes, and rotates its refresh token on every
  refresh. Xero names the authorized organisation only through its connections
  endpoint, so after the code exchange the host looks it up and stores it as
  `tenant_id`, and every request sends it as `xero-tenant-id`. Reconnecting
  keeps the organisation the connection had, which Xero's consent screen
  shows as already connected, and fails once Xero no longer lists it rather
  than moving to another organisation. A consent that authorizes several new
  organisations fails with `account_unresolved`, as a connection works with
  one, and a connection without an organisation sends no request and no
  credentials. It is limited by default to 1 request/s with a burst of 5: Xero
  allows 60 a minute and 5 at once per organisation. A request that is not a
  read and gets no answer, a 5xx or an answer it cannot read fails with
  `XERO_OUTCOME_UNKNOWN` instead of being retried; a workflow that sets the
  step's `Idempotency-Key` can send it again safely. A create sent with
  `summarizeErrors=false` that Xero answers with 200 but whose records it
  refused, all or some, fails with `XERO_VALIDATION_FAILED` and is not
  retried; the error names the IDs of the records Xero saved and each refused
  record's messages. A step whose ID input is empty, `.` or `..` fails with
  `XERO_INVALID_INPUT` before anything is sent: Xero answers `/Contacts/`
  (and `/Contacts/.`) as the list, and a POST to it creates a contact, so such
  an update would create a record.
- **Jira agent, generated from Atlassian's API spec.** Thirty-two capabilities
  for Jira Cloud: create, read, edit, assign, transition and delete issues,
  search with JQL, manage comments, log work, link issues, watch them, and read
  projects, fields, statuses, priorities and users. The agent uses REST API v2,
  so descriptions and comments are plain text rather than Atlassian Document
  Format. The new `jira_api_token` connection type sends an Atlassian account's
  email and API token, to the site or, for a token with scopes, through
  Atlassian's API gateway when the connection has a Cloud ID. It is limited by
  default to 5 requests/s with a burst of 10, which stays within Jira's limit of
  20 writes to one issue in 2 seconds. API tokens last at most a year.
  A request that is not a read and gets no answer, a 5xx or an answer it cannot
  read fails with `JIRA_OUTCOME_UNKNOWN` instead of being retried: Jira has no
  idempotency key, so sending it again could create a second issue or comment.
  Credentials Jira rejects fail with `JIRA_UNAUTHORIZED` even on a 200, which is
  how Jira answers a bad token wherever anonymous access is allowed.
  Attachments are not included: they need a multipart request, which generated
  agents cannot send yet.
- **Shippo agent, generated from Shippo's API spec.** Nineteen capabilities:
  validate addresses, create shipments and read their rates, buy labels, track
  packages, refund labels, manage orders and list carrier accounts. The new
  `shippo_api_token` connection type sends a Shippo API token (a test token
  buys free test labels, a live token real ones), pins the API version the
  capabilities describe, and is limited by default to 5 requests/s with a burst
  of 10. A request that is not a read and gets no answer, a 5xx or an answer it
  cannot read fails with `SHIPPO_OUTCOME_UNKNOWN` instead of being retried:
  Shippo documents no
  idempotency key, and sending a label purchase again could buy a second label.
  Shippo answers a label it could not buy with a success and `status: ERROR`,
  so a workflow should branch on the step's `status`. Its spec also defaults
  `async` to true on a label purchase, which leaves the label queued: set
  `async` to false to wait for the result, or read it with `get-transaction`.

- **The connector generator flattens composed request bodies.** A body built
  with `allOf` is merged into one object, and a `oneOf` or `anyOf` of objects
  offers the fields of every shape, optional unless every shape requires them,
  so each field is a step input instead of one JSON `body`. Shapes beside
  declared fields add theirs to those, where they used to be lost. A body whose
  shapes cannot be flattened stays one `body` input.

- **Google Gemini is a new AI provider.** A `gemini_api_key` connection (an API
  key from Google AI Studio) works with the AI Agent step and with every
  `ai_tools` capability: text completion with structured output, image
  generation and editing, vision and embeddings. The AI Agent model picker lists
  the models the key can use. Gemini's temperature and top-p inputs are not sent,
  because Gemini ignores them from 3.6 on. Google's terms require a billed
  project for apps used in the EEA, Switzerland or the UK. An AI step now returns
  every text item of an answer, not just the first or last, which also applies
  to a Bedrock answer split over several text blocks.

- **Per-tenant metrics in a shared process.** With
  `RUNTARA_METRICS_TENANT_LABEL=1`, HTTP request, admission, trigger and
  launch metrics carry a `tenant_id` attribute (the name the workflow metrics use): the served tenant the request or
  run resolved, never a user, and none when it is unknown. Off by default, so
  a single-tenant install keeps its series count. See
  `docs/pipeline-monitoring.md`.

- **Slack Web API agent, generated from Slack's spec.** Thirty-four
  capabilities on the existing `slack_bot` connection: messages (post, post
  ephemeral, update, delete, schedule, list and delete scheduled messages,
  permalink), conversations (list, info, history, replies, members, create,
  invite, kick, join, open, rename, set topic and purpose, archive), users
  (list, info, look up by email), reactions (add, remove, get), files (info,
  list, delete), pins (add, remove) and `auth.test`. Slack answers a failed
  call with `200 OK` and `"ok": false`; such an answer is an error carrying
  Slack's code (`channel_not_found`, …) and its explanation (which block of
  `invalid_blocks` is wrong), transient for `ratelimited` and Slack being
  unavailable, `SLACK_UNAUTHORIZED` for a bad token or a missing scope, and
  `SLACK_OUTCOME_UNKNOWN`, not retried, for a write Slack may have carried
  out (`internal_error`, `fatal_error`, an HTTP 5xx, or no answer before a
  network error or the timeout), so a message is not posted twice; a read is
  retried. Block Kit `blocks` and `attachments` are JSON arrays, as in the
  hand-written `slack` agent (send a message, react, upload and download
  files), which is unchanged.

- **The connector generator reads Swagger 2.0 specs**, as Slack publishes its
  only one: `fetch` converts them to OpenAPI 3 (form parameters become a body
  sent as JSON when the operation also takes JSON) and rewrites JSON Schema
  forms OpenAPI 3.0 lacks (`items: [A, B]`, a list of types, `type: "null"`).
  A `connector.yaml` can list `connection_parameters` (a credential the spec
  takes as a header or query parameter, such as Slack's `token`) and
  `input_types` (inputs the spec types wrongly, such as Slack's message
  timestamps). Error responses coded `default` are now sliced with their
  schemas, an inline object named by a phrase with runs of capitals compiles,
  an array query parameter in a style the templates cannot send is refused,
  and a field that refers to a schema (`$ref`) gets a humanized label instead
  of its raw name (`bot_id` is "Bot ID"; the UPS agent's labels change so).

- **UPS agent, generated from UPS's Tracking and Shipping specs.** Four
  capabilities: track a package, create a shipment and its label, void a
  shipment, and recover a label. The new `ups_client_credentials` connection
  type mints a Bearer token from the Client ID and Secret of a UPS Developer
  Portal app, in `production` or `sandbox` (UPS's test environment, on
  `wwwcie.ups.com`), refuses any other environment, sends the `transId`
  (fresh per request) and `transactionSrc` headers UPS asks for, and is
  limited by default to 5 requests/s with a burst of 10, as UPS does not
  publish its limits. A request that is not a read and gets no answer, a 5xx
  or an answer it cannot read fails with `UPS_OUTCOME_UNKNOWN` instead of being
  retried: UPS has no
  idempotency key, and sending a shipment again could buy a second label.

- **The connector generator takes an API the vendor splits into several
  specs.** A `connector.yaml` can list `specs:`, each with its own pin and
  operations, merged into one agent (a schema two specs define differently
  gets the spec's name in front). It can also name `connection_headers` (sent
  by the connection type, so not step inputs), `pinned_path_parameters` (the
  spec's default written into the path, such as UPS's API version) and
  `optional_fields` (fields the spec requires but the API does not). `fetch`
  now reads tabs after a value, a `required` written on a field, and inline
  objects named by a one-word title with runs of capitals (`POD`).

- **Zendesk agent, generated from Zendesk's Support API spec.** Nineteen
  capabilities over tickets (list, show, create, update — which also adds
  comments — delete), ticket comments and fields, search and search export,
  users (show, search, create, update, create-or-update, current user),
  organizations and groups. The new `zendesk_client_credentials` connection
  type mints a Bearer token from a confidential OAuth client on the account's
  own host (Zendesk retires API tokens on April 30, 2027, so there is no
  API-token type), pins requests to `https://{subdomain}.zendesk.com`, refuses
  a subdomain that would leave zendesk.com, and is limited by default to
  3 requests/s with a burst of 10, under the 200 requests/minute of Zendesk's
  Team plan.

- **The connector generator handles more of a vendor spec.** A
  `connector.yaml` can list `body_envelopes` (Zendesk's
  `{"ticket": {...}}`), whose fields then become the step's inputs and are
  wrapped back when sending; object query parameters become one input per
  field (`page[size]`/`page[after]` for `deepObject`, unprefixed for `form`),
  and a page-number alternative stays a `page` input; `integration_id` can name
  several connection types. `fetch` also reads specs it used to fail on: a
  bare `=` in YAML, examples given as `$ref`s, `oneOf` query parameters,
  objects that declare fields and allow more, and schema names with runs of
  capitals such as `EmailCCObject`. It sends its own User-Agent, which
  Zendesk's CDN requires.

- **Pipedrive agent, generated from Pipedrive's OpenAPI spec.** Five deal
  capabilities (list, get, create, update, delete) bound to a new
  `pipedrive_api_token` connection type: a personal API token sent as
  `x-api-token` to `https://api.pipedrive.com`, limited by default to
  5 requests/s with a burst of 10. Each field of a request body is its own step
  input (an explicit `null` clears a nullable field), field labels are
  humanized from the spec, and response fields and enum values the spec does
  not declare are passed through.

- **`scripts/connector_gen` generates an agent's capabilities from an
  OpenAPI 3 spec** into one `src/generated.rs` per agent crate, using
  openapi-generator (the pinned pip package bundles its own JDK) with
  runtara's templates. A crate's `connector.yaml` pins the spec by sha256 and
  lists the operations to generate; CI fails when `generated.rs` or the test
  fixtures no longer match the trimmed spec, or `connector.yaml` changed
  without re-fetching. Spec shapes the templates cannot send yet (form and
  multipart bodies, object query parameters, required cookies) are refused
  when fetching. `docs/adding-an-agent.md` covers the whole cycle.

- **`#[field(skip)]` on `CapabilityOutput` fields** leaves a field out of the
  output metadata, e.g. a flattened passthrough map. Capability inputs typed
  `Option<Option<T>>` are described as optional `T`.

- **Workflow images live in a content-addressed artifact store.** A new
  `runtara-artifact-store` crate defines `ArtifactStore` (put, get, exists,
  local path and delete by SHA-256 digest), with a filesystem store at
  `<DATA_DIR>/artifacts/blobs/sha256/<digest>` as the default. An image row
  records `binary_digest` instead of a path (environment migration
  `20261027000200`, backfilled from the checksum every image recorded), and
  `LaunchOptions` carries `workflow_digest`, which the runner resolves through
  its own store (`RunnerParts::artifacts`; a host supplies its own through
  `ServerOptions::artifacts`). Images with the same bytes share one artifact,
  released when the last image naming it is deleted. On boot, images stored
  the old way (`images/<id>/binary`) are moved into the store, except a file
  whose bytes no longer match the checksum its image recorded.
  `e2e/test_image_artifact_store.sh` covers both.

- **Platform agents load from a release in the artifact store.** Each
  agent's `.wasm` and `.meta.json` are one record in the store, a manifest of
  the content digest and the metadata's exact bytes, written after the
  content (`agents/<id>/<record>.json`; shared components under
  `components/`), so the two can no longer drift. A release index
  (`agents/index/<release>.json`) pins every record by digest. At boot the
  components directory is published as the server's release
  (`RUNTARA_AGENT_RELEASE`, default the server version), and the component
  dispatcher, agent catalog and entitlement allowlist load from that index
  instead of a directory listing. Without `RUNTARA_AGENT_COMPONENTS_DIR`, the
  server runs the release the store already holds. A record whose content is
  missing or does not match its digest is refused.

- **Workflows compile against the release.** The release is materialized for
  composition under `<DATA_DIR>/releases/<index digest>`, every component
  verified against the index, and the compiler reads its agents and shared
  components there unless `RUNTARA_DIRECT_WASM_COMPONENTS_DIR` overrides it.
  An image records `workflow.componentRelease` (the release and the digest of
  its index) beside the digest of every component it was composed from, and
  the release is part of the compile cache identity, so a new release
  recompiles a workflow instead of reusing an artifact built from other
  agent bytes.

- **Published workflow-agents are records in the artifact store.** Publishing
  records the composed `.wasm` and its `.meta.json` (byte for byte, with the
  lowering it was built with) under
  `tenants/<hex tenant>/workflow-agents/<slug>.json`, then writes the staging
  dir, which is now a cache: at boot it is rebuilt from the records, so a
  lost `DATA_DIR/workflow-agents` loses nothing, and agents staged before the
  store are recorded from their files. Unpublishing removes the record first.

- **Artifacts can live in object storage.** `RUNTARA_ARTIFACT_STORE_URL`
  (`s3://bucket/prefix`, `gs://…`, `az://…`, `file://…`) puts every artifact
  (workflow images, the release and its agent records, published
  workflow-agents) in a bucket through the `object_store` crate, configured
  from the provider's standard environment variables (`AWS_ENDPOINT`,
  `AWS_ACCESS_KEY_ID`, …). The layout is the filesystem store's, content is
  verified against its digest on every read, and local readers (the runner,
  the compile view) get files from a verified cache under
  `<DATA_DIR>/artifact-cache`. A server with an empty data dir and no
  components directory loads its agents from the bucket, and compiles and
  runs workflows there (`e2e/test_object_store.sh`, against MinIO). TLS is
  rustls on ring, so no C crypto build is added.
  `ArtifactStore::presigned_get` signs a credential-free GET URL for an
  artifact's content on S3, GCS and Azure stores (the filesystem store
  returns none), for readers such as fleet nodes that must not hold the
  store's credentials.

- **A server serves an explicit set of tenants.** `TENANT_ID` is the primary
  tenant and `RUNTARA_SERVED_TENANTS` (comma-separated) adds more; one by
  default. Requests and work for any other tenant are refused: an OIDC token
  or an API key whose org is not served gets 403 (an API key's org was not
  checked before), and an HTTP trigger webhook runs under its trigger's own
  tenant only when that tenant is served (404 otherwise); the sync webhook
  finds the workflow among the served tenants. Product events from
  background work carry the work's tenant, and a run's `RUNTARA_TENANT_ID`
  is its own tenant, not the process's. Each served tenant gets its own
  trigger-stream consumers, cron scheduler (triggers no tenant owns run once,
  as the primary tenant), session delivery, default object-model connection
  and workflow-agent restage. Membership roles are read per tenant: the
  primary tenant keeps `member:{user}`, another served tenant uses
  `member:{tenant}:{user}`. MCP tools act for the calling request's tenant,
  not the one the server was built for. Channel webhooks and the intake
  worker take the tenant from the channel connection, which must be served,
  and Teams reply refs carry it. Control and instance waits accept any served
  tenant. `e2e/test_served_tenants.sh` serves two tenants from one process
  and checks neither reads the other's workflows, versions or runs.

- **Credentials can be sealed with each tenant's own keys.**
  `ServerOptions::credential_cipher` lets a host supply the credential cipher
  (boot and `reencrypt-connections` both use it; unset, the environment
  keyring is built as before). `runtara_connections::TenantKeyedCipher` routes
  each tenant to its own keyring and others to a default, so rotating one
  tenant's key and running `reencrypt-connections --tenant-id` rewrites only
  that tenant's rows (`tests/tenant_key_rotation.rs`, M7.4).

- **A workspace the user does not belong to says so.** Signed in with a
  token that names no tenant, opening `/ui/{tenant}/` for a workspace the
  user is not a member of shows "No access" with the workspaces they do
  belong to, instead of the app with every request refused. A failed
  `/me/tenants` lookup is no longer read as membership of nothing.

- **MCP sessions belong to their tenant.** The Valkey session-recovery
  record is kept under the tenant of the request that made the session
  (`runtara:mcp:sessions:{tenant}:{session}`), so after a restart a request
  authenticated for another tenant cannot restore it. A layer inside MCP auth
  binds the request's tenant for the store (SYN-781).

- **A missing connection is named by its id.** The guest-facing connection
  resolver answers `CONNECTION_NOT_FOUND` with "Connection '<id>' not found",
  echoing the id the workflow asked for and still nothing else
  (`e2e/test_connection_ref_workflow.sh` passes again; SYN-780).

- **S3 tests run on RustFS.** MinIO no longer publishes open images, so
  the artifact store's S3 test (now `tests/object_store_s3.rs`), the trusted
  signing roundtrip and `e2e/test_object_store.sh` use a pinned
  `rustfs/rustfs:1.0.4`, which verifies SigV4. Buckets are created with a
  signed request from the image's own `curl`, and the MinIO source-build
  Dockerfile is gone.

- **The UI switches tenants.** Where the UI is served at the bare mount, each
  served tenant also has its own copy at `/ui/{tenant}/`, with that tenant's
  base href, id and entitlements, so one server's SPA works for any of its
  tenants without a gateway. The SPA takes its tenant from that path. A user
  signed in with a token that names no tenant is sent to their only workspace or
  picks one, and the sidebar offers a workspace switcher when they belong to
  several (`GET /api/runtime/me/tenants`). `RUNTARA_UI_OIDC_ORGANIZATIONS=false`
  stops the login from sending Auth0's `organization` parameter. A served tenant
  that inherits the primary's entitlements now reports its own `tenantId`.

- **The request names the tenant; membership authorizes it.** A path
  `/api/runtime/{tenant}/…` or `/mcp/{tenant}` naming a served tenant is routed
  as the tenant-less path, for that tenant (the SPA's org-prefixed URLs now work
  without a gateway stripping them). With `RUNTARA_AUTH_MEMBERSHIP_POLICY=required`,
  an OIDC token no longer needs an `org_id` claim: it acts for the tenant the
  request names (else the primary), authorized by `{tenant}:member:{sub}` there.
  A token or API key bound to one tenant is refused under another's path. New
  `GET /api/runtime/me/tenants` lists where the caller may act, with the role.
  Under any other policy `org_id` is still required, so existing deployments
  behave as before. The JWT issuer is recorded on the auth context.

- **One Valkey can serve many tenants.** Every key a server uses names its
  tenant: membership `{tenant}:member:{uid}`, revocation
  `{tenant}:token:revoked:{jti}`, connection rate limits
  `{tenant}:rate_limit:{connection}`, the compilation queue
  `{tenant}:compilation:*` (a server consumes only its served tenants' queues)
  and the admission counter `{tenant}:admission:reserved` (seeded and
  reconciled only for served tenants; previously a server reseeding or
  reconciling would reset every tenant's counter on the same Valkey). The
  user-management contract is now version 2 (`docs/security/user-management-contracts.md` §3,
  including every runtara key). Version 1 keys still work: `member:{uid}` answers
  for the primary tenant unless `RUNTARA_AUTH_LEGACY_MEMBER_KEYS=false`, which a
  shared Valkey must set, and `token:revoked:{jti}` still revokes; the old
  compilation queue is drained into the new one at boot. Tenant ids may not
  contain `:`. `e2e/test_shared_valkey.sh`.

- **OAuth callbacks and connection events belong to the connection's tenant.**
  An OAuth state is redeemed only at the callback URL of the tenant it was
  issued for (`/api/oauth/{tenant}/callback`); one presented at another
  tenant's URL is refused and spent. Connection lifecycle product events
  (created, deleted, OAuth started/completed/failed, token refreshed) carry
  the connection's tenant instead of the process's primary tenant:
  `ConnectionEventSink::emit` now receives it (`None` for a callback that
  failed before its state matched, which the server files under its primary
  tenant rather than trust the URL), and
  `provider_auth::resolve_connection_auth` takes it.

- **Connection credentials are bound to their tenant and connection.** New
  writes store a version 2 envelope whose AES-256-GCM associated data is the
  tenant and connection id, so a ciphertext copied to another connection or
  tenant does not decrypt; version 1 envelopes still decrypt, unbound, until
  `runtara-server reencrypt-connections` rewrites them. The cipher is a
  keyring: the current key (`RUNTARA_CONNECTIONS_ENCRYPTION_KEY`, `_KEY_ID`)
  encrypts, and retired keys (`RUNTARA_CONNECTIONS_RETIRED_KEYS`,
  `kid:base64,…`) still decrypt the envelopes that name them, so a key is
  rotated by adding the new one, re-encrypting, then dropping the old.
  `e2e/test_credential_binding.sh`.

- **Every instance-scoped table records its tenant.** Store migration 053
  adds `tenant_id` to checkpoints, events, signals, state, waits, leases,
  attempts, continuations and control receipts, and environment migration
  `20261028000000` to workflow API receipts. Existing rows are backfilled
  from their instance (or launch), and a `BEFORE INSERT` trigger fills new
  rows the same way, so no write path changes. Store migration 054 and
  environment migration `20261028000100` then enable and force row-level
  security on every tenant-bearing table: a connection that names a tenant
  (`runtara.tenant_id`, set by `PostgresPersistence::for_tenant`) reads and
  writes only that tenant's rows, so a read of another tenant's fails closed,
  while a connection that names none is the system path (today's pools and
  the cross-tenant workers) and is unchanged. Row-level security does not
  bind a superuser or a `BYPASSRLS` role, so a tenant-scoped pool must log in
  as a plain role.

- **Entitlements are per tenant.** Every entitlement check (features,
  agents, limits, API keys, SQL, trusted calls, concurrent executions, bulk
  sizes) reads the tenant it acts for through
  `config::entitlements_for(tenant)`. The default source is the environment:
  the primary tenant's `RUNTARA_PRICING_TIER` / `RUNTARA_ENTITLEMENTS_JSON` /
  `RUNTARA_ENTITLEMENT_OVERRIDES_JSON` as before, and for another served
  tenant its entry in `RUNTARA_TENANT_ENTITLEMENTS_JSON`
  (`{"<tenant>": {"pricingTier", "entitlements", "overrides"}}`), else the
  primary's. A host supplies its own through `ServerOptions::entitlements`
  (`config::EntitlementSource`). `GET /entitlements` answers for the caller's
  tenant.

- **The platform object-model database is optional.** Without
  `OBJECT_MODEL_DATABASE_URL` the server has no default database and creates
  no default `object_model` connection. The object model, SQL steps, CSV
  import/export and the MCP database tools then work through a tenant's own
  Postgres connection, and a request for the default answers that one is
  needed. Tenant database connections pass an address guard, enforced by
  default without a platform database (`RUNTARA_DATABASE_CONNECTION_GUARD`):
  loopback, private, metadata and local-socket addresses are refused before
  anything connects (allowlist: `RUNTARA_PROXY_ALLOWED_HOSTS`), a URL that
  names its target in a `host` or `hostaddr` parameter is refused, and the
  connection is pinned to the vetted address, checked by re-parsing it the
  way the connector does. `OBJECT_MODEL_TENANT_POOL_MAX`
  (default 16) caps the pools one tenant's connections hold open. With the
  variable set, behaviour is unchanged. `e2e/test_optional_platform_db.sh`.

- **A runner can report an executor lost.** `RunExitReport::Lost` (for a
  node or link that went away) hands the run to recovery instead of failing
  it: recovery suspends it (`termination_reason = executor_lost`, a new value
  added by store migration 052), which revokes its root lease, and relaunches
  it from its checkpoints, under the crash-loop cap. A lost executor that
  keeps running is stopped at its next durable write, and its workflow API
  calls answer `fenced` (not a retryable `unavailable`) from then on.
  `e2e/test_lost_executor_fenced.sh` loses a launch mid-run and checks the
  run finishes once.

- **A stale executor cannot acknowledge a command or post an outcome.**
  Lifecycle acks (pause, cancel, shutdown) are admitted by the run's root
  lease like every other guest write (`Persistence::apply_owned_lifecycle_command`,
  with a conformance case), so a superseded launch leaves the command pending
  for the launch that holds the run. `POST /v1/run/outcome` reads the lease
  first and answers `fenced` to a launch that lost it.

- **The workflow runner is pluggable.** A host binary can boot the stock
  server with its own runner: `runtara_server::boot::run(ServerOptions {
  runner_factory })`, where the factory builds a `Runner` from the parts the
  embedded one is built from (`runtara_environment::runner::RunnerParts`;
  `build_embedded_runner` is the default). `runtara-runner-delegate` is an
  out-of-tree runner delegating to the embedded one, with a
  `runtara-server-delegating` binary the e2e suites run against.
  `RUNTARA_RUNNER` is no longer read (it was ignored already).

- **DSL 3.7.0: a step id an `onWait` graph shares with the graph around it is
  rejected (E152).** An `onWait` graph runs at its WaitForSignal step's
  position, so a step there with the id of a step around it, or of a step in
  another `onWait` graph at that position, shared that step's checkpoints:
  one could return the other's result, read the other's child rows, or
  delete its saved work. E152 names the id and where it is used. It counts
  only steps that keep checkpoints: every step but Finish, Log, Error,
  Conditional, Switch, Filter and GroupBy, which count too when they have a
  breakpoint. So a `finish` in the workflow and one in its `onWait` stay
  valid. A Split or While body is a position of its own, and the `onWait` of
  a WaitForSignal that only an AiAgent tool reaches never runs, so neither
  is compared with the graph around it. The editor never produced such ids,
  so this reaches only graphs written through MCP or the API:
  - saving a workflow (`PUT`/`POST …/update`, MCP `deploy_workflow`),
    `validate_graph` and MCP `deploy_latest` fail with E152;
  - an MCP graph edit still saves, with E152 as a warning like every other
    error, since a sequence of edits may pass through a reused id;
  - compiling (`compile_workflow`, `set_current_version`) does not validate,
    so a workflow saved before keeps compiling and running.

  Validation covers a workflow's embedded children, so a parent whose child
  reuses such an id fails to save until the child is renamed and saved.

- **DSL 3.6.0: fixes from the DSL audit** (`docs/dsl-audit-2026-10-14.md`).
  Graphs the compiler cannot build, non-durable Delays, missing Split or
  Switch config and mistyped variables are rejected at save (E138–E151)
  instead of failing at compile or run time, step ids and variables that
  shadow runtime bindings are rejected (E136, E137), and W084–W092 flag keys,
  settings and references that are ignored or do something unexpected. `workflow.inputs` is the run's input in every scope, onError
  handlers route their own failures, a value condition can carry a type hint,
  and AiAgent turns retry and report provider throttling as `AI_RATE_LIMITED`.
  Millisecond fields are now `timeoutMs`, `retryDelayMs` and `turnTimeoutMs`;
  the old `timeout`, `retryDelay` and `turnTimeout` still read and warn
  (W093), and the editor rewrites them to the new names the next time a
  workflow is saved. Type hints gain `object` and `array` (`json` is
  deprecated), variables gain `connection`, and GroupBy outputs `totalGroups`
  beside the deprecated `total_groups`. The changelog at
  `/api/runtime/specs/dsl/changelog` lists the deprecated spellings that DSL
  4.0 is to remove.

- **Workflows can declare `stateSchema`**, the typed state a run exposes,
  next to `inputSchema` and `outputSchema`: a map of schema fields with
  labels, formats and enums (DSL 3.4.0). It is stored with each version,
  returned by the workflow and version-schemas endpoints, editable in the
  workflow settings and through the MCP `get_state_schema`/`set_state_schema`
  tools and the `set_state_schema` graph mutation. Number fields accept the
  `currency` format hint. W081 warns when a state field sets `required`,
  `default` or `visibleWhen`, which have no effect for state.
- **Runs keep queryable state** (DSL 3.5.0). A `SetState` step merges values
  into the run's state (shallow; `null` clears a field), each checked against
  `stateSchema` (E134 without one, E135 for an undeclared field, E023/E024
  for literal values, `STATE_INVALID_VALUE` at run time; date-times are
  stored in UTC). A `GetState` step reads it; its output is the state object.
  A write applies once per step and a read is checkpointed, so replays change
  nothing and read-modify-write loops take the same path. Only the outer
  durable run publishes its state: an embedded child, a published
  workflow-agent and a non-durable workflow keep local state that readers
  never see (W082, W083); a durable Split carries the local state its body
  wrote in its cached result. Readers never wake the run: the control agent
  gains `get-state` and a `state` filter on `query`
  (`[{field, op, value}]`, op `eq`, `ne`, `in`, `lt`, `lte`, `gt`, `gte` or
  `exists`), the single-run executions endpoint returns `state` and
  `stateUpdatedAt`, and `POST /api/runtime/executions/query` (and MCP
  `list_executions` with `state`) lists executions by state without
  returning it. Compiled workflows import the new `runtara:workflow/state`
  interface only when they publish state. **Upgrade note:** the first boot
  migrates the runtime database (`043_instance_state`: `instance_state` and
  `instance_state_writes`, deleted with their run; pruning a finished child
  keeps its state).
- **The `control` agent reads runs of the tenant from a workflow**, on every
  pricing tier and whatever the agent allowlist says. `get` returns one run's
  state with its output inlined up to 1 MiB and its error up to 64 KiB
  (larger values are flagged omitted, with their size); `query` pages runs by
  creation or finish time (page size 1-100); `list-pending-signals` lists open
  WaitForSignal requests of a run or a workflow. Failures carry `CONTROL_*`
  codes; a control call is bounded by the step's deadline and 90 s
  (`CONTROL_TIMEOUT`), and `CONTROL_UNAVAILABLE` is retryable. Control is an
  ordinary composed agent: it calls the host's control service from the run's
  own store, and only the built-in control agent may import `runtara:control`,
  which the compiler enforces. A run parked across an upgrade keeps the control
  version composed into it; a new version reaches existing workflows when they
  recompile. The runtime table `approved_builtin_artifacts` (migration
  `20260927000000`) holds the approved history of trusted built-ins.

- **The `control` agent answers signals and pauses, resumes and cancels
  runs from a workflow.** `send-signal` answers the one open request of a
  WaitForSignal step, validated against its response schema, for a child, an
  ancestor, or any run whose request opted in with `action.key` when the step
  passes the same `actionKey`; `cancel` (reason, grace 0-3600 s, default 5 s),
  `pause` and `resume` reach direct children only, and nothing targets the
  calling run. Each mutation step runs in a
  compiler-emitted operation scope (`runtara:workflow-operation`), durable or
  not, so a retried or replayed step never applies twice: its receipt is kept
  per calling run and step operation (runtime migration
  `034_instance_control_receipts`, deleted with the caller), a replay returns
  `replayed: true`, and different arguments are `CONTROL_REPLAY_CONFLICT`.
  Signals it sends carry `control:` operation ids, a prefix now refused on
  every public submission path (signals, report actions, sessions,
  channels). Every attempt is recorded in `audit_events`
  (`control.send_signal`, `control.cancel`, …) without payloads. Workflows
  without control or suspending steps compile to the same bytes as before.

- **The `control` agent starts child runs.** `start` durably admits a run
  of another workflow as a child of the calling run and returns
  `{instanceId, workflowId, version, runLabel, replayed}` once it is
  accepted, without waiting for it. The author must choose a
  `parentClosePolicy` (`cancel`, which the step editor preselects, or
  `leave_running`); the editor now pre-fills every required enum input
  without a default with its first value. Admission is replay-safe per step
  operation: the same step replays the same child (`replayed: true`) and
  other arguments are `CONTROL_REPLAY_CONFLICT`. A run label names one child
  per parent for the parent's lifetime (`CONTROL_LABEL_CONFLICT`); lineage
  stops at depth 16 (`CONTROL_INVALID`); a missing workflow or version is
  `CONTROL_NOT_FOUND` and a permanently failed compilation
  `CONTROL_NOT_RUNNABLE`, while a workflow not compiled yet is admitted and
  retried until the request deadline (then `launch_deadline_not_compiled`).
  Children count against the concurrency limit, and control's children may
  hold at most `max(1, floor(0.8 x limit))` slots: beyond that `start` fails
  with retryable `CONTROL_CAPACITY_RATE_LIMITED` (3-8 s hint); a limit of at
  most 1 is `CONTROL_CAPACITY_UNSATISFIABLE`, with a boot warning. The parent
  link now decides which runs are children and ancestors for `send-signal`,
  `cancel`, `pause` and `resume`; a child still in admission reads as
  `queued` and cannot pause or resume yet. `get` reports `parentInstanceId`,
  `query` filters by `parentInstanceId` or the caller's children (merging
  children still in admission, paged by admission time), and
  `list-pending-signals` covers the caller's children. The executions API
  (`WorkflowInstanceDto.parentInstanceId`, `GET /api/runtime/executions
  ?parentInstanceId=`) and MCP `list_executions` (`parent_instance_id`) expose
  the link. **Upgrade note:** the first boot migrates the runtime database
  (`035`-`037`: parent columns on `instances`, briefly locked, and
  `idx_instances_parent_admitted`) and the server database
  (`20260927000100`/`000101`: child columns, checks and the unique per-parent
  label index on `execution_requests`). Migrations are forward-only; do not
  downgrade past this release.

- **Control's children are owned by their parent.** A finished child stays
  readable until its parent is terminal: instance cleanup keeps it until both
  are past `RUNTARA_DB_CLEANUP_MAX_AGE_DAYS` (one level deep; a missing
  parent counts as terminal) and logs `pinned_terminal_children` per pass.
  With `parentClosePolicy: cancel`, a child is cancelled whenever its parent
  ends (completed, failed, cancelled, or gone; a suspended parent has not
  ended), with a 5 s grace and the reason `parent <id> terminated
  (<status>)`, even when the parent crashed or was stopped from outside;
  `leave_running` children are left alone. `cancel` works in every
  admission state: a child not launched yet is cancelled before it ever
  runs and frees its slot, one mid-launch is stopped as soon as its launch
  is accepted. A child that never launched gets exactly one fenced outcome,
  `not-started` or `cancelled` with its reason, which `get` and
  `query(parent)` report and the public executions list does not; a launch
  and that outcome exclude each other, so no running child ever reads
  `not-started`. Image cleanup no longer stalls on images a launch still
  references. **Upgrade note:** the first boot migrates the runtime database
  (`038`: `instance_external_outcomes` and two partial indexes on
  `instances`) and the server database (`20260927000200`: a partial index on
  `execution_requests`).

- **Parallel approvals: the `WaitForInstances` step.** A new step type,
  displayed as "Wait for Instances", parks the run until its direct children
  finish: `instanceIds` (at most 1000 distinct), `mode` `all` (default) or
  `any`, and an optional `timeoutMs` business deadline. It outputs `{mode,
  resolution: satisfied|deadline|empty, finished[], remaining[], deadlineMs}`,
  each finished child with its status and its output or error (inlined up to
  256 KiB of output and 16 KiB of error per child, 3 MiB per wait; larger
  values are omitted and flagged). The run parks without holding a runner or
  a concurrency slot and is woken in the same commit as the child that
  satisfies it, by any writer including raw SQL; a wake that could not be
  stamped at once is recovered by the wake scheduler, and a paused run is
  never woken. The wait registers once per step and loop position, so a
  replayed `any` keeps its choice and the first deadline stands; a deadline
  settles the step with what finished and never cancels children. An empty
  list settles at once as `empty`; the run itself, ancestors, other runs,
  unknown ids and too many ids fail with `INSTANCE_WAIT_*` codes and register
  nothing. The workflow must be durable (E028), the step cannot sit in
  onError, onWait or AiAgent tools or memory (E131), and a bad literal
  `instanceIds` or `timeoutMs` is E133. Compiled workflows call the new
  `runtara:workflow-wait@0.1.0` host interface; the workflow editor and the
  MCP authoring schema author the step. **Upgrade note:** the first
  boot migrates the runtime database (`039`: termination reason
  `waiting_instances`; `040`: `instance_waits`, `instance_wait_targets`,
  `instance_input_parks.wait_ids`, three triggers on finishing runs, and a
  named wake-reason CHECK replacing the unnamed one from `024`; `041`
  validates it).
- **Typed agent suspension.** A capability declared `suspends` may return
  `suspended {wakes, state}`: the host keeps `state` (at most 64 KiB) per
  step operation and attempt, parks the run at the earliest wake bounded by
  the step timeout, and re-invokes the capability with its state on wake. It
  is an extension point for long-polling agents; no built-in agent uses it.
  A suspension may wake only on a timer (`at`): an instance wake is refused
  with `AGENT_INVALID_SUSPENSION`. Such steps compile in branch arms, Split
  and While bodies (a parallel Split runs them sequentially), embedded
  workflows and retrying steps (each attempt keeps its own state). A
  suspension within one second of the step timeout fails with
  `AGENT_TIMEOUT`; one the host refuses fails with `AGENT_INVALID_SUSPENSION`;
  a failed step discards its state, so a retry starts afresh
  (`AGENT_CONTINUATION_REJECTED` when a capability refuses its saved state).
  **Upgrade note:** the first boot migrates the runtime database
  (`042_agent_continuations`: `instance_agent_continuations`, deleted with
  its run).

- **Parked and pinned runs survive cleanup and upgrades.** Image cleanup
  keeps the compiled package of a parked run and of a child its parent still
  pins, and a parent parked on a WaitForInstances step resumes after the
  server binary or the control agent bundle is upgraded, its later control
  calls running on the control agent composed into it: every shipped host
  interface version stays linked (the released `runtara:control`,
  `runtara:workflow-operation`, `runtara:workflow-wait` and
  `runtara:agent-suspension` 0.1.0 interfaces are frozen and tested).
- **Control and suspension across the surfaces.** The executions API reports
  `WorkflowInstanceDto.suspensionReason` (`paused`, `waiting_signal`,
  `waiting_instances` for a WaitForInstances step, `sleeping` or `shutdown`)
  for a suspended run, and the
  step summaries endpoint (`GET /api/runtime/workflows/{id}/instances/{iid}/steps`,
  MCP `get_step_summaries`) reports an unfinished step of a suspended run as
  `suspended` and accepts `status=suspended`. The invocation history gains a
  Parent column and filter, the execution detail shows who started a run and
  its child runs, Resume is offered only for an explicitly paused run, the
  step editor marks suspending capabilities and asks for their timeout and
  durability, and a capability that only works inside a run cannot be tested
  from the editor. MCP `test_capability` answers `CONTROL_REQUIRES_INSTANCE`
  for such capabilities without running them, `add_agent_step` takes
  `timeout` and `durable` and hints what a suspending capability needs, and
  `get_workflow_authoring_schema` carries the control agent reference
  (`controlAgent`), also in `docs/control-agent.md`.

- TLS support for the Valkey connection: `VALKEY_TLS=1` switches every server
  connection to `rediss://`; `VALKEY_TLS_CA_CERT=/path/cert.pem` trusts a
  self-signed or private-CA certificate with full verification;
  `VALKEY_TLS_INSECURE=1` (strict opt-in — only `1/true/yes/on`) skips
  verification for local testing, and a configured CA always wins over
  insecure mode. Connection credentials are now percent-encoded in the URL so
  passwords containing `@ / : # %` work, IPv6 hosts are bracketed, a CA file
  without a PEM certificate block is rejected at client build with an error
  naming `VALKEY_TLS_CA_CERT`, and debug-logging `ValkeyConfig` or the
  compilation worker config redacts credentials instead of printing them.
- Two new `object-model` agent capabilities give workflows raw SQL against the
  tenant object-model database: `query-sql` (reads, DB-enforced `READ ONLY`
  transaction, optional `result_schema` for typed decoding of columns generic
  decoding rejects) and `execute-sql` (one write statement per call — DML,
  `TRUNCATE`, `INSERT...SELECT`, DDL if the connection role permits). Both use
  typed positional params (`$1..$n`), wire-compatible with the MCP
  `query_sql`/`execute_sql` tools, and run server-side guard rails: a
  statement timeout (`RUNTARA_RAW_SQL_STATEMENT_TIMEOUT_MS`, default 60 s) and
  streaming row/byte caps on reads (`RUNTARA_RAW_SQL_MAX_ROWS` /
  `RUNTARA_RAW_SQL_MAX_RESPONSE_BYTES`) that error rather than truncate.
  `execute-sql` never auto-retries server errors (at-least-once semantics —
  write idempotent SQL); `query-sql` retries transient failures including
  transport blips. **Note for operators:** there is no dedicated feature flag —
  the capabilities are live for every `database`-entitled tenant on upgrade
  (the same tenants can already run identical SQL via MCP `execute_sql`). Raw
  SQL bypasses per-schema authorization and soft-delete; scope the Postgres
  connection role accordingly. Each request emits an audit line at target
  `runtara::raw_sql_audit`.
- New `runtara-agent-encoding` crate: a single, WASM-safe character-encoding
  vocabulary shared by the text, csv, and xml agents. It wraps `encoding_rs`
  (the WHATWG label/alias table and decoder) and `chardetng` (statistical
  detection), so a *detected* encoding name and a *requested* encoding name are
  guaranteed to be the same set. Exposes an `Encoding` input type that accepts
  any standard label (e.g. `UTF-8`, `windows-1252`, `Shift_JIS`, plus aliases
  like `utf8`/`latin-1`/`iso-8859-1`/`cp1252`) or `Auto`, and advertises a
  curated dropdown of common names to the Step Picker.
- New `text` agent capability `detect-encoding`: detects the character encoding
  of bytes via BOM sniffing then chardetng, returning the canonical encoding
  name plus `confident` and `bom` flags. The returned name can be fed directly
  into any encoding-sensitive capability (csv `from-csv`/`get-header`, xml
  `from-xml`, text `from-base64`).
- `runtara-environment` HTTP error responses now additively include
  structured fields (`category`, `severity`, `retry_hint`,
  `retry_after_ms`, `attributes`) when the underlying error carries them
  (typically `CoreError` → `StructuredError`). Existing `{error, code}`
  fields are preserved verbatim; clients that read only those two keep
  working unchanged.
- `InvocationCleanupWorker` (runtara-server) deletes terminal
  `workflow_executions` older than `RUNTARA_INVOCATION_CLEANUP_MAX_AGE_DAYS`
  (default 3) and `workflow_metrics_hourly` rows older than
  `RUNTARA_INVOCATION_CLEANUP_METRICS_MAX_AGE_DAYS` (default 365). Events
  and side-effect usage rows cascade with their parent execution. Tune via
  `RUNTARA_INVOCATION_CLEANUP_ENABLED`, `_POLL_INTERVAL_SECS`,
  `_MAX_AGE_DAYS`, `_METRICS_MAX_AGE_DAYS`, `_BATCH_SIZE`.
- `CleanupWorker` (runtara-environment) now reads configuration from env:
  `RUNTARA_RUN_DIR_CLEANUP_ENABLED`, `_POLL_INTERVAL_SECS`, `_MAX_AGE_DAYS`.
- All four cleanup workers (`InvocationCleanupWorker`, `DbCleanupWorker`,
  `ImageCleanupWorker`, run-dir `CleanupWorker`) now perform an **eager
  first cleanup pass on startup**, before entering the poll loop.
  Previously, each worker waited a full `poll_interval` (default 1 hour)
  before its first run, so frequent server restarts could prevent cleanup
  from ever happening.
- `runtara-server` integration tests in CI now run against a real Postgres
  service (previously skipped via `skip_if_no_db!()` because the CI
  workflow had no DB). New regression test
  `test_run_performs_eager_cleanup_on_startup` (in
  `crates/runtara-server/tests/invocation_cleanup_test.rs`) seeds an old
  terminal execution and asserts it is swept within seconds — guarding
  the eager-pass behavior described above.

### Changed

- **Generated agents follow their vendors' current specs.** Seven vendors
  changed the specs the agents are pinned to; the pins are updated and the
  agents regenerated. For a step:
  - Jira: `create-issue` and `do-transition` take
    `preferFieldAssociatedErrors`, which Atlassian marks experimental.
  - Pipedrive: `add-deal` takes `channel`, `channel_id` and `origin_id`, and
    no longer `is_deleted`; `update-deal` takes `channel` and `channel_id`,
    and its `is_deleted` only restores a deleted deal (`false`).
  - Zendesk: `list-ticket-fields` takes `include_anonymous_availability`, and
    a ticket field it returns has `relationship_target_publicly_listable`.
  - UPS: `shipment` no longer lists `VerifiedDelivery` under the shipment's
    service options, which UPS removed from its Shipping spec. A value a
    workflow sets there is still sent, as any undeclared field is.
  - Shopify: descriptions only. Shippo: descriptions, and the customs fields
    `connector_gen` now types (see Fixed). BigCommerce: the changes are
    outside the operations the agent uses, so it is unchanged.
  - Zoho CRM's slice is fetched again, writing its `const`s as enums; the
    agent is unchanged.

- **BREAKING: the Shopify agent is generated from Shopify's Admin GraphQL
  schema, version 2026-10.** It keeps its id (`shopify`) and both connection
  types and replaces the hand-written agent: whatever that one did, this one
  does, under new capability ids and inputs. **Workflows with Shopify steps
  need those steps updated.**
  - 32 capabilities are one GraphQL operation each, named and shaped as
    Shopify's own fields and GIDs: products, variants, inventory items and
    levels, locations, orders, fulfillment, draft orders, customers,
    collections, metafields, tags and files.
  - 11 more are written by hand: every product or order page after page, a
    variant by SKU and a location by name, setting and adjusting inventory,
    replacing a product's images, fulfilling an order by SKU, and three bulk
    capabilities that report each item.
  - The ten `commerce-*` capabilities are removed; the ones above do what
    they did.
  - Six capabilities that failed on every call work again: creating and
    deleting variants, cancelling an order, adding and removing a
    collection's products, and renaming an option. Inventory updates send
    `changeFromQuantity` and an idempotency key (one of the workflow's, or a
    new one per call), both of which Shopify requires from 2026-04.
  - Shopify's `THROTTLED` answers are retried after the wait Shopify gives.
    A write that gets a 5xx or no answer is not sent again
    (`SHOPIFY_OUTCOME_UNKNOWN`): it may have been carried out.
  - Every capability is rate limited, as before, so a step is retried 5
    times by default. A generated agent says so with `rate_limited: true`
    under `agent:` in its `connector.yaml`, which `connector_gen` now takes.
  - Fulfilling by SKU fails when a fulfillment fails, instead of reporting it
    done, and fulfills each location separately. When a location was
    fulfilled before another failed, the step fails with
    `SHOPIFY_PARTIALLY_FULFILLED` and is not retried, since a retry would
    fulfill the first location's units again. It reads every fulfillment
    order, and refuses one with more lines than it reads instead of
    reporting those SKUs missing. Replacing a product's images takes the old
    ones off the product instead of deleting the files from the store.
  - The connections' `api_version` now defaults to 2026-10 (it was 2025-01,
    which Shopify no longer serves). The Shopify agent always sends the
    version it was built for.

- **seal 0.2.0, and what a deployment names for it.** Three things change
  with it.
  - **Private destinations are named by range.** seal no longer honours a
    rule that allows a private destination everywhere once any is allowed:
    it reaches one only inside the internal ranges the deployment names. A
    host in `RUNTARA_PROXY_ALLOWED_HOSTS` given by its address (or
    `localhost`) is that address, as before. **A host given by name, and a
    private database reached because `RUNTARA_DATABASE_CONNECTION_GUARD` is
    off, now need their range in `RUNTARA_SEAL_PRIVATE_CIDRS`**
    (comma-separated, like `10.20.0.0/16`); the evaluation stack sets it. A
    seal that is a process of its own takes `private_rule_cidrs` in its
    `[network]` settings, in place of `honour_private_rules`, **which it no
    longer reads: such a seal does not start until its configuration is
    changed.**
  - **A secret for one endpoint goes to that path only.** A client secret, a
    refresh token and a token to revoke are sealed for the token or
    revocation endpoint's whole path, and a Telegram webhook's secret for
    `setWebhook`, where they were sealed for the path and anything below it.
    A connection sealed before keeps the rule it has until its secret is
    entered again.
  - **Intake's seal caller may only verify** (`operations = ["verify"]`, in
    `docker-compose.roles.yml` and `docs/roles.md`).
- **An engine of its own receives nothing anyone may send.** A provider's
  OAuth redirect is received by intake, as a trigger's webhooks are: intake
  hands the engine the path and query asked and the browser's cookie, and
  the engine finishes the flow. The engine's listener refuses a webhook or
  a redirect handed to it as it arrived (`403 NOT_FOR_THE_ENGINE`). **A
  deployment with `RUNTARA_ROLE=api` and `RUNTARA_ROLE=engine` now needs
  intake** (`RUNTARA_ROLE=intake`, `RUNTARA_INTAKE_URL`) for webhooks, the
  synchronous trigger and OAuth redirects: without it the API answers them
  `503 NO_INTAKE`. `docker-compose.roles.yml` runs one. A single process is
  unchanged.
- **The agent routes are the API's own.** Listing agents, reading one and
  its capabilities, and the component status ask the engine what it loaded
  through operations of its interface, as running an agent on request
  already did; the engine no longer serves them as a router. Answers are
  unchanged, except that with the engine away they are `503` and not an
  error handed back from it.
- **The session delivery routes need a permission.** `GET
  /api/runtime/sessions/{sessionId}/deliveries` and
  `/deliveries/{messageId}` need `invocation_history:read`, and `POST
  …/deliveries/{messageId}/resolve` needs `workflow:execute`. They were
  open to any role and, for reading, any API key scope.
- **A workflow runs only as the engine approved it.** The engine records,
  in the runtime database, each version someone who may run it asked to
  have compiled or run, the image it compiled from that, and the version
  chosen to run. A run nobody asked for (a schedule, a webhook) is refused
  with `this version's definition is not the one that was approved to run`
  if the definition was changed in the database since, until a caller
  compiles or runs it; editing through the API and compiling, as before,
  approves it. What was compiled and chosen before is carried over at the
  first start. Applies to a single process too.

- **seal is at its current revision, which leaves what a credential may do
  to the credential.** seal no longer holds a request to a method, a SigV4
  request to a list of `X-Amz-*` headers, or a copy to a source: where a
  secret may go is still sealed with it, and what it may do there is for its
  own permissions at the provider. Values sealed with those options still
  open. Likewise a Postgres password is sealed for a server and no longer
  for one database on it: which databases a role may use is for its own
  privileges, so give a tenant's role only the database it is to reach.
  A session token is part of a presigned URL only where its own rule
  says so, which a storage connection's now does; one sealed before this
  presigns without its token until its secrets are entered again.
  Tenants' seal keys are wrapped again, after an encryption key rotation,
  by seal's own re-wrapping.

- **Row-level security refuses a connection that names no scope.** A
  connection that named no tenant was the system path and saw every tenant's
  rows, so work that forgot its scope read and wrote across tenants without a
  sign. Reaching every tenant is now asked for by name: the server's own
  work runs in a scope of its own and sets `runtara.all_tenants` on its
  connections, a request works as its tenant, and a connection that names
  neither is refused with `runtara: no tenant scope`. Once a role named
  `runtara_system` exists, only its members may ask for every tenant.
  **Upgrading:** a forward migration in each database rewrites the policies,
  and an older release still running on them as a plain role has its own
  cross-tenant work (its workers) refused until it is stopped. A `psql`
  session of a plain role sets `runtara.all_tenants = on` or a tenant before
  it reads a policed table. `RUNTARA_ROW_SECURITY_UNSCOPED=system` gives work
  in no scope every tenant's rows with a warning that says where it ran, to
  find such a path before refusing it. A superuser or `BYPASSRLS` role is
  bound by none of this, as before. See `docs/install.md`.

- **The evaluation stack's server is not its database's administrator.**
  `docker-compose.yml` connected the server as the Postgres image's own
  user, a superuser that row-level security does not bind. A `db-setup`
  step now makes a plain role, `runtara_server`, gives it the server's two
  databases and what is in them, and makes the extensions the migrations
  ask for; the server connects as that role with
  `RUNTARA_REQUIRE_ROW_SECURITY=true`. The step runs on every `up` and
  repeats nothing, so an existing volume is brought over by the next `up`.

- **BREAKING: connection credentials are always encrypted at rest.**
  `runtara-server` (and `reencrypt-connections`) refuse to start unless
  `RUNTARA_CONNECTIONS_ENCRYPTION_KEY` holds a valid base64 32-byte key; a
  missing or invalid key used to fall back to storing credentials as plaintext
  with only a log line. A cipher supplied through
  `ServerOptions::credential_cipher` must encrypt too, for every tenant.
  `NoOpCipher` is now test-only (the `test-util` feature of
  `runtara-connections`). Stored plaintext is no longer read as it is: the
  AES-GCM cipher refuses a value that is not an envelope, so a credential
  written straight into `connection_data_entity` is not trusted. Instead the
  server encrypts any rows left as plaintext by earlier releases when it
  starts (`ConnectionRepository::encrypt_plaintext`), and
  `reencrypt-connections` converts them too. To upgrade a deployment that ran
  without a key: set one (`openssl rand -base64 32`), back it up (credentials
  stored under a lost key cannot be recovered) and restart. During a rolling
  upgrade, a connection an old replica writes as plaintext fails on the new
  ones until the next start or `reencrypt-connections`. `start.sh`, the
  evaluation `docker-compose.yml`, the installers and the e2e scripts
  provision a key on their own.

- A warm compiler told to deflate deflates what it posts with its outcome (`compressed=deflate`), which the host inflates, bounded, before reading it: the workflow's code and its outcome shrink to about a fifth, so the call takes fewer round trips on a fresh connection.

- A warm compiler whose host says `together` posts a splice it hands back with its outcome, in one call (`POST /v1/compiles/{id}/outcome?artifact=&encoding=splice`, the outcome's length, the outcome, then the splice), rather than as a call of its own: over a link to its host each call is a connection and a handshake.

- A compile elsewhere moves less. A warm compiler checks each file it fetches against its SHA-256 once, when fetched, not on every compile (`compile_request::compile_verified`). Its host may serve the agent catalog as a file named by its SHA-256 (`CompileRequest::agent_catalog_sha256`, `compile_request::catalog_by_digest`), which a warm compiler fetches once rather than with every request, of which it was most. The outcome may name a file the composed component holds as it is (the workflow's logic) by where it lies (`CompileRequest::files_in_artifact`, `CompileOutcome::files_in_artifact`), which `apply` takes from the component, bounds-checked. And a warm compiler whose host says `splice` hands back a splice (`runtara_workflow_api::splice`): the composed component's own bytes, and where each component it was given lies in it, which the host rebuilds from the files it served that compile, copying bytes, then checks against the SHA-256 as before. A composed workflow holds the shared components byte for byte, so about 2 % of it crosses. Registering an image hashes it once on its way in (`handlers::handle_store_image_digested`, `ImageRegistry::register_digested`) rather than in each layer.

- **Workflows compile in the stdlib mode their runner runs.** A runner says
  whether it links the workflow stdlib into a run
  (`Runner::links_workflow_stdlib`, false unless overridden). The embedded
  runner does, and the server compiles workflows linked, or as
  `RUNTARA_DIRECT_STDLIB` says. For a runner that does not, such as one
  running workflows in VMs that provide only WASI, the server compiles them
  with the stdlib composed in. The mode is per compile
  (`DirectWorkflowCompileOptions::stdlib`, `DirectStdlibMode::scope`), and a
  compile elsewhere takes it from its request, so one compiler serves both.
  The server's lowering tag names its runner's mode, so a workflow compiled
  in the other mode reads as stale and is rebuilt, and a workflow-agent
  staged in it is republished.
  `CompileExecutor::compile_published_agent` takes the mode, and
  `DirectStdlibMode::install` is gone. A fused compile refuses a
  workflow-agent published linked ("republish it"), which it used to compose
  into an artifact such a runner could not run.

- **The reason a token endpoint refused an OAuth client** (`invalid_scope`,
  `invalid_client`, …) is now in the warning logged when a connection is
  marked as requiring reconnection; it was only in a debug log.

- **Breaking: workflows and agents reach the platform only through the
  workflow API, so every workflow must be recompiled.** A compiled workflow
  now carries the `runtara:api` component and calls the server's `/v1`
  workflow API for its run services: checkpoints, signals, events, sleeps,
  operations, instance waits, state, connections, HTTP, SQL, control and the
  child runs of isolated and scoped agents (`/v1/tasks`).
  Agents do the same through the agent SDK. The host interfaces they
  imported before are no longer linked: `runtara:workflow/*` (`runtime`,
  `operation`, `waits`, `state` and `tasks`), `runtara:host/*`,
  `runtara:control/*`, `runtara:trusted/executor` and
  `runtara:agent/continuation`.
  - Recompile every workflow after upgrading (compile it, or set its current
    version again). An artifact built before is refused at load: "built for
    the removed host ABI … recompile the workflow".
  - Runs are not carried over. A run parked, paused or waiting on an old
    artifact cannot wake on an upgraded server; let such runs finish, or
    cancel them, before upgrading.
  - Third-party agents built against the old WIT must be rebuilt with the
    agent SDK. A component that imports any of the interfaces above is
    refused when a workflow is compiled against it, and at load.

- **Wasmtime 50 (from 46).** The WASI 0.3 interfaces are unchanged, so agents
  need no rebuild. Wasmtime 50 drops the `cancellable` waits
  (component-model #716): only the event loop of a callback-lifted export
  delivers a caller's cancel.
  - Published workflow-agents are now lifted async with a callback. The
    emitted body is unchanged; the compiler instruments it so that each wait
    returns to the event loop and resumes where it stopped. Workflow-agents
    published before this release are republished from their versions when
    the server boots: their artifacts use `cancellable` waits that Wasmtime
    50 refuses to load. One that cannot be republished is logged, and
    compiling a workflow that calls it asks for a republish.
  - Raw `wasi:http@0.2` stays denied; `wasi:http@0.3` reaches only the
    workflow API.
  - A workflow API request is now served on a task of its own, so it makes
    progress while the guest runs CPU-bound code. A cleanup alarm armed just
    before such code starts its clock at once rather than at the guest's
    next yield.

- **A workflow-agent that can park runs as a child run of its own.** Before,
  a sleeping or waiting workflow-agent parked its whole calling tree; now its
  caller parks on a wait for it, and the caller's other children keep going.
  - Publishing records whether the version parks. Agents published before
    this release stay composed into their caller until republished.
  - The step's `timeoutMs` is the child's deadline: past it the caller
    wakes, cancels the child and fails the step with `AGENT_TIMEOUT`.
  - A parallel Split starts up to 100 such children per window (its
    `parallelism`), then parks on one wait over all of them.
    Parallel branches headed by such calls start all their children before
    the first branch parks.
  - Each call is a run with its own instance row, costing a launch instead
    of an in-process call.
  - A start refused because the tenant's limit (or control's share of it)
    is full is not an error: the caller parks for the refusal's retry hint
    and starts the child again.

- **Breaking: a workflow's memory now limits its runs, and it is a number.**
  A workflow version has a memory in MiB (`memoryMb`, 1 to 65536, 256 by
  default), which caps the sum of a run's linear memories; each child Store
  of an isolated or scoped agent gets the same cap. The S/M/L/XL tiers were
  stored but never applied; they are now presets (8, 64, 128, 256 MiB) that
  fill in the number, and existing versions keep their tier's value. A run
  that grows past its memory fails with "workflow trapped: guest memory limit
  exceeded".
  - Compiling records the workflow's memory floor, what it allocates when it
    starts, and refuses a memory below it ("below this workflow's memory
    floor of N MiB"). The editor shows a MiB field with the presets, the
    floor, and disables presets below it.
  - API: create and update take `memoryMb`; `memoryTier` is still accepted
    as a preset (deprecated), and workflows report `memoryMb` instead of
    `memoryTier`. MCP `update_workflow` takes `memory_mb` (or `memory_tier`).
  - `RUNTARA_INSTANCE_MEMORY_MAX_BYTES` stays the operator ceiling (1 GiB by
    default), now for the sum of a run's memories rather than for each
    memory. A workflow's memory never raises it.
  - A workflow that needs more than its memory fails where it ran before:
    raise its memory. A version compiled before this release runs under the
    ceiling alone until it is recompiled.
- **BREAKING: a Telegram Channel trigger that holds no webhook secret
  rejects inbound calls (401) instead of accepting them unauthenticated.**
  Since 9.0.0 runtara stores a webhook's secret before it calls Telegram, so
  a trigger it registers holds the secret Telegram was sent. **A bot that
  worked only because such calls were accepted goes silent on upgrade:**
  - a Telegram webhook set up by hand, outside runtara;
  - a trigger that lost its secret to a failed registration racing another
    one;
  - from releases before 9.0.0, which stored the secret only after Telegram
    answered, a trigger whose registration timed out, or whose follow-up
    write failed, after Telegram had applied the secret.

  Before upgrading, list the affected triggers on the server database:

  ```sql
  SELECT t.id FROM invocation_trigger t
  JOIN connection_data_entity c ON c.id = t.configuration->>'connection_id'
  WHERE t.trigger_type = 'CHANNEL' AND t.active
    AND c.integration_id = 'telegram_bot'
    AND COALESCE(t.configuration->>'webhook_secret', '') = '';
  ```

  To repair one, set `WEBHOOK_BASE_URL` and switch the trigger off and on, so
  runtara registers its webhook with a new secret.
- **A Switch step's case outputs and `default` get the reference checks
  every other mapping gets.** Validation read only the value a Switch
  switches on, so a reference in a case `output` or the `default`, at any
  depth and inside a `composite`, saved and deployed unchecked. Since Switch
  outputs resolve through the shared resolver, such a mistake fails the run
  or gives a surprising value instead. These are now rejected at save, in
  dotted and bracket spelling alike:
  - a step that does not exist (E010) or has not run yet (E012);
  - a malformed path, such as `steps.` or `steps['a` (E011);
  - a reference whose `value` is not a string, which fails the step when the
    runtime resolves it (E011);
  - a named field on a Split's array output, such as
    `steps.split.outputs.result` (E059), and the other output-shape checks;
  - an unknown root (E126), and a `data.*`, `variables.*` or `workflow.*`
    path the input schema or variables do not declare (E051–E053, E058).

  The self-reference and error-context warnings apply there too. These checks
  skip a reference inside an `immediate`, which the runtime returns as
  written; the check of an embedded workflow's outputs (E058) still reads one
  there, as it does in every field. Saving a workflow (`PUT`/`POST …/update`,
  MCP `deploy_workflow`), `validate_graph` and MCP `deploy_latest` fail on
  these; an MCP graph edit still saves, with them as warnings; compiling does
  not validate, so a workflow saved before keeps compiling and running until
  it is next saved.
- **A reference with an empty path is rejected in every field, as E011
  ("empty reference path").** This is the `""` the editor stores until a path
  is picked. Most fields rejected it already, as E126 naming a root `''`.
  Three did not, and now fail to save with it:
  - a Switch case output or `default`, where it runs as its `default` or
    null;
  - a Split's `config.variables`, where the variable got the whole scope;
  - an Agent or AiAgent `connectionRef`, where the step failed because the
    whole scope is not a connection id.
- **A finished EmbedWorkflow or workflow-agent call keeps its result, not
  its child's rows.** Recording a durable EmbedWorkflow's result, or the
  result of an Agent step calling a workflow published as an agent, now
  deletes in the same transaction the checkpoints its child wrote, nested
  children included, and the step's own attempt, retry and retry-sleep rows:
  replay reads the result first and never runs the child again. An
  EmbedWorkflow's deadline rows go too; an Agent's deadline row stays, since
  it cannot be matched to the Agent's result. `A → EmbedWorkflow → B` and
  `A → workflow-agent → B` keep 3 rows whatever the child does, or 4 when the
  Agent has a timeout. The same goes for an isolated
  workflow-agent child, and for an EmbedWorkflow called as an AiAgent tool.
  Because a checkpoint key does not say whether an agent is a workflow, every
  durable Agent that retried and then succeeded drops its `::attempt::N`,
  `::retry_sleep::N` and `::retry::N` rows too, so the checkpoints listing
  (`GET …/instances/{id}/checkpoints`) no longer shows those retry records or
  their error messages once the step succeeds. A run killed or parked inside
  the child keeps the child's rows until the step finishes. As with Split,
  this applies to workflows already compiled with structured checkpoint keys,
  from runs started on this release; a `durable: false` step saves no result
  and collapses nothing. A step in an `onWait` graph that reuses the id of an
  Agent or EmbedWorkflow around it shares that step's child namespace, so
  such namespaces are never collapsed: Environment reads, when it starts a
  run, the step ids that occur inside `onWait` graphs anywhere in the
  workflow, its embedded children and the workflow-agents it calls, from the
  manifests compiled into the artifact, and keeps their child namespaces (the
  steps' own retry rows still go). This covers workflows compiled before this
  release. When the artifact's manifests cannot all be read, the run keeps
  every child namespace. **Upgrade note:** the first boot migrates the
  runtime database (`051_instance_shared_child_steps`, a nullable
  `instances.shared_child_steps` column, catalog-only); runs started before
  it keep every child namespace. Postgres now runs the delete in the statement
  that points the instance at the new result, as two ranges over the
  `checkpoints.scope` index, so it adds no round trip and never scans the
  run's other rows, even before the table has statistics (a Split's result
  could do that before). `A → Split[10000]{Agent} → B` takes as long as it
  did without the new rules.
- **An AiAgent keeps its latest turn, then one checkpoint row.** A durable
  AiAgent tool loop no longer keeps a snapshot and a model response per turn,
  each holding the whole conversation. It saves each turn whose tools ran in
  one of two alternating slots, and recording one deletes, in the same
  transaction, the other slot, the turn's model responses and its tool calls'
  checkpoints, so the stored bytes no longer grow with the square of the
  turns. A resume reads the two slots instead of every turn. Once the loop
  and the memory save finish, the step saves its result (its output's fields,
  not the conversation) and deletes its last slot, responses and memory
  calls' rows: `A → AiAgent → B` keeps 3 rows. A replay of a finished AiAgent
  now calls no model, loads and saves no memory, and no longer bills the
  memory summary again; a summarize compaction also saves its output, so a
  resume before the step's result does not repeat it either. Where a store
  cannot collapse the slots (an address over 2 KB), the loop also saves the
  turns under their per-turn keys and replays them as before. This applies
  to workflows compiled on this release; an older artifact keeps and replays
  every turn as before until it is recompiled. A run that started on an
  older artifact and resumes after the workflow is recompiled replays the
  per-turn snapshots it saved, and keeps them and the model responses it
  saved before this release until retention: a row keeps the address it was
  written with, so the new rules do not match it.
- **A finished While keeps one checkpoint row, and a resume skips it.** A
  While in a durable graph now checkpoints its result, `{iterations,
  outputs}`, once its loop exits, and deletes in the same transaction the
  checkpoints of its iterations and its loop-deadline rows. A replay takes the
  result from that row instead of running every iteration again, so a resume
  after a long loop no longer gets slower with each iteration, and
  `A → While[1000] → B` keeps 3 rows instead of one per step per iteration.
  A loop that fails, times out, is handled by `onError` or is suspended saves
  no result, and a run parked inside an iteration resumes from its rows as
  before. A loop body that writes local state (in an embedded child or a
  workflow-agent) carries a snapshot of it in the result. This applies to
  workflows compiled on this release; an older artifact replays every
  iteration as before until it is recompiled.
- **A finished Split keeps one checkpoint row.** Recording a durable Split's
  result now deletes, in the same transaction, the checkpoints of its
  iterations and its own attempt, retry and loop-deadline rows: replay reads
  the result first and never needs them. `A → Split[10000] → B` keeps 3 rows
  instead of 10,003. A run killed or parked inside an iteration keeps the
  Split's rows until the Split finishes. Once it has, the checkpoints
  listing (`GET …/instances/{id}/checkpoints`) no longer shows the
  iterations' rows, including the `::retry::N` records (with their error
  messages) of items that retried. This applies to workflows already
  compiled with structured checkpoint keys, from runs started on this release
  (rows written before migration 049 are not collapsed); a `durable: false`
  Split saves no result and collapses nothing.
- **Checkpoints record where they sit in their run.** Migrations 049 and 050
  add an indexed `checkpoints.scope`: an address derived from a structured
  (version 2) checkpoint key when the row is written, NULL for any other key.
  The rows inside one composite step share a prefix of it, so recording the
  step's result can delete them in the same transaction. No step collapses
  its rows yet; that lands per composite step. Building the index reads the
  whole `checkpoints` table once, and checkpoint writes wait while it does.
  Crash-loop recovery now measures a run's progress with
  `Persistence::checkpoint_progress` (the highest checkpoint row id) instead
  of the row count, which falls once rows are collapsed. Recovery markers are
  now stored as `id:<n>`. A marker in another form is not comparable and
  counts as progress, so an instance's first recovery after the upgrade, or
  after a rollback to an earlier release (which cannot read the new form),
  never counts against `RUNTARA_MAX_AUTO_RESTARTS`.
- **Core's HTTP instance API is off by default.** The loopback listener on
  `RUNTARA_CORE_HTTP_PORT` (8003) starts only with
  `RUNTARA_CORE_INSTANCE_API=true`. Workflows never used it; they reach Core
  in-process. An instance registered through its `register` route has no launch
  or registration in the Environment, so the heartbeat monitor recovered it as
  orphaned two minutes after it started, however healthy. Enable it for tests
  and debugging only. `RUNTARA_MAX_CONCURRENT_INSTANCES` and
  `RUNTARA_CORE_SHUTDOWN_GRACE_MS` only ever applied to this API, so they now
  have no effect unless it is enabled; the server warns when they are set
  without it.
- **Raw SQL read routes are read-only and bounded.** `sql/query`,
  `sql/query-one`, `sql/query-raw` and the MCP `query_sql*` tools run in a
  `READ ONLY` transaction under the raw SQL statement timeout and row/byte caps,
  so a write or DDL sent through them (including a data-modifying CTE) now fails
  with 400 instead of running with a read-scoped key. `sql/execute` gets the
  statement timeout too, and a timeout is a 400.
- **The object-model database gets its own non-superuser role.** Raw SQL runs as
  the role in `OBJECT_MODEL_DATABASE_URL`; the Compose files and
  `bootstrap-install.sh` now create `runtara_objects`, which owns only
  `runtara_objects` and cannot connect to the server or runtime databases. The
  server warns at boot when that role is a superuser or shares the server's
  database. Existing installs keep their role until migrated; the SQL is in
  [docs/install.md](docs/install.md#object-model-database-role).
- **OAuth token, code-exchange and revocation endpoints are re-checked for https
  just before credentials are sent**, with the same allow-list as when a
  connection is saved. An `http` or private-address endpoint that is not
  allow-listed is now refused without sending anything.
- **Pausing a waiting run pauses it immediately** (public API, MCP and
  control). A run parked on a timer, a WaitForSignal, a restart or (with
  WaitForInstances) its children used to report `already paused` and resume on its own
  when its wait ended; it now
  becomes explicitly paused at once, loses its wake, and only an explicit
  resume relaunches it. Answers to its signals are kept and seen after the
  resume. The stop, pause and resume responses now carry `data.outcome`
  (`requested`, `applied`, `unchanged` or `already_terminal`), and each is
  scoped to the caller's tenant. Resuming a failed or cancelled run returns
  400 `Instance not resumable` (`code: NotResumable`) instead of trying to
  relaunch it; replay it instead. When a pause and a resume race, the latest
  one wins.

- **Run labels accept up to 1024 bytes** (was 250), still printable ASCII with
  at least one non-space character, on start, the `runLabel` filter, reports
  and MCP. The first boot after upgrading runs core migrations 032 and 033:
  they drop the unused trigram index `idx_instances_run_label_search`, widen
  `instances.run_label`, which rebuilds the exact-match btree
  `idx_instances_tenant_label_created` while `instances` is locked, then
  validate the label constraint and refresh its statistics. The substring
  `search` filter keeps its 250-character limit.
- **Every workflow recompiles once after upgrading.** The direct-WASM lowering
  tag now adds `on-signal-remap=v1` and `wide-result-errors=v1` (the latter
  fixes error messages from clock and delay host calls being read from the
  wrong offset), so cached artifacts built by an older server no longer match and each workflow is rebuilt on its next compile or
  launch. Expect a one-off burst of compilation work after the upgrade; nothing
  needs to be done by hand.
- **Validation checks where suspending, WaitForInstances and control-agent
  steps may appear.** A WaitForInstances step or a step whose capability
  suspends needs a durable workflow (E028), and may not run in an onError
  handler, a WaitForSignal `onWait` or as an AiAgent tool or memory provider
  (E131); a suspending step must also set a timeout above zero (E029); a control-agent
  step is refused in `onWait` and AiAgent tools and memory (E132). Embed call
  sites are judged against what their workflows call. New warnings: a literal
  `runLabel` on a control `start` in a loop (W074), such steps in a parallel
  Split or branch group, which now run serialized (W075), under a retrying
  Split or EmbedWorkflow (W076), a non-literal `start` target (W077) and a
  suspending step timeout within the 1 s deadline margin (W078). The rules
  are listed in the workflow authoring schema. Workflows containing such steps
  cannot be published as workflow-agents, and **the `composed` runtime binding
  (`RUNTARA_DIRECT_RUNTIME_BINDING=composed`) cannot compile them**; compile
  them with the default host-imported runtime.
- **Trusted agent pins are checked at the call, not at load.** A trusted
  agent upgrade no longer stops workflows that pin the previous version from
  loading; their trusted calls fail with `TRUSTED_VERSION_REQUIRED` before any
  credential lookup. Compiles record their trusted pins (server migration
  `20260926000100_compiled_trusted_pins`), and a workflow whose recorded pin is
  no longer installed recompiles when it next becomes ready. A parent built on
  a stale published workflow-agent recovers once the agent is republished.
- **Runs parked on an older trusted agent version keep working after an
  upgrade.** Boot now records the installed S3 and Azure trusted versions in
  the approved history (`approved_builtin_artifacts`, environment migration
  `20260927000300_approved_trusted_artifacts`). When a run parked under an
  older, still approved version is woken or resumed (paused waits included),
  its trusted calls run the installed bytes instead of failing with
  `TRUSTED_VERSION_REQUIRED`. A new start under an older pin still fails (and
  readiness still recompiles it), as does any launch under a revoked or never
  approved pin, always before any credential lookup. Revoking the installed
  version itself denies every call to that agent until a new version is
  installed. The launch kind comes
  from the durable launch queue, never from the workflow; the pin never
  chooses which bytes run, and credentials are still resolved per tenant,
  connection and type. To cut off runs parked on a version, revoke its pin
  (`revoked_at`); it takes effect at the next boot.
- **Finished children kept for a live parent are pruned.** Each cleanup pass,
  after deleting, strips a finished child that retention keeps only because
  its parent is still running or parked, once it is past
  `RUNTARA_DB_CLEANUP_MAX_AGE_DAYS` by its own finish: its checkpoints,
  signals, closed input requests, invocation state, input and stderr are
  removed. Its row and outcome (status, output, error, parent link, run label),
  events and accepted input receipts stay, so `get`, WaitForInstances and replayed
  `send-signal` calls answer as before. No new setting; the pass logs
  `pruned_children`. A pruned child's checkpoints and input can no longer be
  inspected.
- **Upgrading is one-way.** This release migrates the runtime database
  (`032`-`042`) and the environment and server databases (`20260926000100`,
  `20260926000200`, `20260927000000`-`20260927000300`), adds
  `termination_reason` labels (`start_gate_failed`, `waiting_instances`) and
  stores control state (parent links, admission outcomes, command receipts,
  instance waits, agent continuations) that older servers do not read.
  Migrations are forward-only: do not downgrade past this release. A
  downgraded server would not decode those labels, would strand runs parked
  on a WaitForInstances step, and would re-run the compile burst below.
- **Agent components are now held to an import allowlist at composition.** A
  bundled or third-party agent component may import only `wasi:*`,
  `runtara:agent/types@*` and the host interfaces the component host links
  (host-io timers, outbound HTTP, the trusted executor, the connection
  resolver, and the object-model database). Any other import fails composition
  with an error naming the agent and the import. Published workflow-agents
  staged by the server for a tenant skip the list, but may never import
  `runtara:control/*` or `runtara:workflow-operation/*`; a `workflow-agent`
  tag in the sidecar of a component in the primary components dir does not
  count. **Operators shipping custom agent components should check their
  imports (`wasm-tools component wit`) before upgrading.**
- **A parent calling a published workflow-agent needs that agent in a staging
  or extra components dir.** The parent re-raises a workflow-agent's reserved
  park and suspend codes, so an agent the catalog calls a workflow-agent but
  whose component sits in the primary components dir now fails composition.
  The server already stages published workflow-agents per tenant. With
  `runtara-compile`, move the agent's `.wasm` and `.meta.json` out of
  `--components-dir` and pass their dir with the new repeatable
  `--extra-components-dir` flag.
- **`RUNTARA_REQUEST_TIMEOUT_MS` is deprecated as a runtara-server setting; use
  `RUNTARA_DEFAULT_EXECUTION_TIMEOUT_SECS`.** One name was read by two unrelated
  components meaning two different things in two different units: in runtara-sdk
  it is the per-request HTTP client timeout, in milliseconds; in runtara-server
  it was divided by 1000 and used as the default execution timeout for a workflow
  instance that names no `executionTimeoutSeconds` of its own — a kill deadline,
  enforced by stopping the instance and recording it `failed` with
  `termination_reason: timeout`. Setting it for one silently moved the other, and
  neither site said so. The SDK keeps the name; the server's timeout is now named
  in the unit it is kept in, with no division. **The old name is still read when
  the new one is unset, so no deployment changes behavior on upgrade**, but the
  server logs a deprecation warning quoting both the milliseconds found and the
  seconds derived. Note the old conversion truncates: a value under `1000`
  becomes a zero-second timeout, under which every workflow is killed the instant
  it starts. The resolved timeout is now logged at startup regardless of which
  name supplied it, and `RUNTARA_DEFAULT_EXECUTION_TIMEOUT_SECS=0` is refused
  rather than honored.

- **BREAKING: `GET /api/runtime/workflows` now takes a 0-based `page`**, matching
  every other paginated endpoint in the runtime API (`/executions`,
  `/workflows/{id}/instances`, `/checkpoints`, `/actions`). It was the only
  1-based one, while still reporting a 0-based `number` in the response — so
  `number + 1` re-requested the page just read and never reached page 2, and
  `?page=0` and `?page=1` both returned the first page. `number` now echoes the
  page that was asked for. **Callers passing `page=1` for the first page must
  change it to `page=0`, or they will silently skip the first page.** The MCP
  `list_workflows` tool takes the same 0-based `page`.
- **Encoding-sensitive agents (text, csv, xml) now share one encoding
  vocabulary** via the new `runtara-agent-encoding` crate. Their `encoding`
  inputs become a curated dropdown of standard names plus `Auto` (detect),
  while still accepting any standard label or alias. Notable behavior changes:
  - The `text` agent now decodes `ISO-8859-1` / `LATIN-1` as **windows-1252**
    (WHATWG aliasing). This matches the `csv` agent's pre-existing behavior and
    correctly handles bytes `0x80`–`0x9F`; the previous text-agent path mapped
    them as raw code points.
  - The `csv` agent no longer silently falls back to lossy UTF-8 when given an
    unrecognized encoding label — unknown labels are now rejected at input
    validation. It also strips a leading BOM (previously left in the first
    field).
  - The `xml` agent now supports non-UTF-8 encodings (previously UTF-8 only,
    with a TODO) and BOM stripping.
  - Decoding is lossy across all three (malformed bytes become U+FFFD) rather
    than erroring; `Auto` enables automatic detection (BOM + chardetng).
- **Retention defaults are now on and aligned at 3 days.** Previously
  `DbCleanupWorker` and `ImageCleanupWorker` were off-by-default and the
  `CleanupWorker` ran at a 24-hour retention. All four workers now default
  to enabled, 3-day retention. Operators who relied on long retention (or
  silent cleanup) must opt out before upgrading:
  - `RUNTARA_DB_CLEANUP_ENABLED=false` / `RUNTARA_DB_CLEANUP_MAX_AGE_DAYS=<n>`
  - `RUNTARA_IMAGE_CLEANUP_ENABLED=false` / `RUNTARA_IMAGE_CLEANUP_MAX_AGE_DAYS=<n>`
  - `RUNTARA_RUN_DIR_CLEANUP_ENABLED=false` / `RUNTARA_RUN_DIR_CLEANUP_MAX_AGE_DAYS=<n>`
  - `RUNTARA_INVOCATION_CLEANUP_ENABLED=false` / `RUNTARA_INVOCATION_CLEANUP_MAX_AGE_DAYS=<n>`
  On first run after upgrade, existing data older than 3 days in terminal
  states will be deleted.

### Removed

- **BREAKING: the credential cipher. Connection credentials are protected by
  seal alone.** Every secret of a connection was already sealed; the
  AES-GCM layer that also encrypted the parameters around them is gone, and
  the parameters are stored as they are: the fields that are not secret
  readable, each secret as seal's marker. The repository refuses to store
  parameters holding a secret in any other form (a type's secret fields,
  the OAuth tokens, and the tokens a pending OAuth confirmation holds). Gone
  with it: `RUNTARA_CONNECTIONS_ENCRYPTION_KEY`,
  `RUNTARA_CONNECTIONS_ENCRYPTION_KEY_ID`, `RUNTARA_CONNECTIONS_RETIRED_KEYS`
  and `RUNTARA_CONNECTIONS_TENANT_KEYS_FILE`; `CredentialCipher`,
  `AesGcmCipher`, `TenantKeyedCipher`, `NoOpCipher`, `cipher_from_env` and
  `ServerOptions::credential_cipher` (`ConnectionRepository::new` and
  `OAuthService::new` lose their cipher argument); the start-up steps that
  encrypted plaintext credentials and sealed readable ones; and the commands
  `runtara-server reencrypt-connections` and `runtara-server
  seal-connections`. With seal in the server's process (`RUNTARA_SEAL_MODE`
  unset or `in_process`), `RUNTARA_SEAL_WRAPPING_KEY` is now required: the
  wrapping key is no longer derived from the encryption key.
  `scripts/credential-key.sh` is `scripts/seal-wrapping-key.sh`, and the
  compose files and installers make that key instead. **No migration:** a
  connection stored before this release, in the cipher's envelope, fails to
  open with an error saying so, and its credentials are entered again; seal
  keys wrapped under the derived key do not open under a new wrapping key,
  so what was sealed under them is entered again too. The object model's
  database URL was already sealed in its connection, and is entered again
  the same way (`runtara-server object-model set`).
- **BREAKING: the `chat` and `sessions` routes.** `POST
  /api/runtime/workflows/{id}/chat`, `…/chat/start`, `…/sessions`, and
  everything under `/api/runtime/sessions/{sessionId}` (events, pending
  input, deliveries) are gone, with the managed session queue in Valkey and
  its delivery worker. A chat with a workflow is a conversation: `PUT
  /api/runtime/workflows/{id}/conversations/{key}`, `POST …/messages`, `GET
  …/events`. A session was one run and took a message only while that run
  waited; a conversation takes one at any time. A client that started a
  chat with no message sends a first message with an empty `payload`. An
  API key held to `workflow:execute` alone no longer reads a run it
  started: reading a conversation's events needs
  `invocation_history:read`. The API role's Valkey user loses the session
  queue's keys. Needs a console release that uses conversations.
- **BREAKING: the platform chat channels and the Channel trigger type.**
  The server no longer receives Telegram, Slack, Teams or Mailgun
  conversations itself: the `/api/runtime/events/webhook/{platform}/…`
  routes, the `CHANNEL` trigger type, Telegram's webhook registration, and
  the `channel_intake` table are gone. A migration deletes existing Channel
  triggers; nothing reads them. A trigger's response no longer carries
  `webhookUrl`. Sending a message with the Slack, Teams and Mailgun agents
  is unchanged, and so are HTTP triggers. A chat platform is to reach a
  workflow as an integration built on the native conversation
  (`docs/native-chat.md`), which is not built yet: until it is, no chat
  platform starts or continues a conversation. The console's Channel
  trigger option needs removing in runtara-frontend.

- **The isolated-agent experiment.** Agent steps were once compiled, behind
  an operator policy, as children run in Wasmtime stores of their own. New
  compiles stopped producing them, and the runtime kept the path only for
  artifacts already compiled that way. It is removed: the isolation policy
  (`RUNTARA_EXPERIMENTAL_ISOLATION_POLICY`, now ignored), the scoped runtime
  and its in-process child tasks, the compiler's isolation adapter, the
  `runtara-invocation-contract` crate and the `artifact-inventory` tool. An
  artifact compiled under the experiment no longer runs; recompile the
  workflow. `workflow:` child runs, which use the same `/v1/tasks` calls,
  are unchanged. The `scoped-workflow-integration-tests` feature of
  `runtara-environment` is renamed `composed-workflow-integration-tests`.
  With it go the persistence operations only those children used: the
  invocation attempts behind `InvocationFences` (which keeps the root
  lease), child ownership of a managed wait (`InputAuthority::Invocation`,
  a request's `invocation_path` and `fence`, and the `invocation_cancelled`
  and `invocation_settled` closures, and the `WAIT_CANCELLED` error a wait
  closed that way raised). A migration drops the `invocation_attempts` table
  and the `invocation_path` and `fence` columns of `instance_input_requests`;
  a wait closed by a child's end reads as abandoned.

- **`RUNTARA_REQUIRE_CREDENTIAL_ENCRYPTION` and the `RUNTARA_ENV=production`
  encryption check.** Encryption is no longer optional, so neither variable
  has an effect.

- **`encryption_enabled` in `GET /health`.** The endpoint is public and
  unauthenticated, so it no longer reports how the deployment is configured;
  with encryption mandatory the field would always be `true`.

- **The internal API listener (`INTERNAL_PORT`, default `7002`) is gone.**
  Running workflows stopped calling it when agent, object-model and proxy calls
  moved to in-process host imports; all it still served was connection
  re-encryption plus duplicates of `/health` and `/ready`. `runtara-server` now
  binds only the public port. `INTERNAL_PORT`, `INTERNAL_HOST` and
  `RUNTARA_INTERNAL_SHARED_SECRET` are ignored. Point any health check that
  targeted `7002` at the public port's `/health` instead.
- `POST /api/internal/connections-admin/reencrypt` is replaced by a CLI
  subcommand that uses the same database and key configuration as the server:
  `runtara-server reencrypt-connections [--tenant-id <id>]`. It prints the
  scanned/re-encrypted/unchanged/failed counts and exits non-zero if encryption
  is off or any row fails.

### Fixed

- **An error a caller is shown no longer names the server's files.** A save
  whose validator could not be loaded answered E138 with the validator's
  path and the cause read from it; it now answers "the workflow could not be
  validated right now", and a closure beyond the validator's bounds "the
  workflow could not be validated within its limits", each with no cause.
  A compile that failed for a reason not the workflow's (the compiler, its
  sandbox, a missing component file) answers "the workflow could not be
  compiled right now", in a compile, a publish as an agent, a capability's
  test, a REPL evaluation and a dry run; what the author can fix is still
  said as it is. Publishing a workflow as an agent no longer answers
  `stagedWasm` and `stagedMeta`, the paths it was staged at. `GET /api/runtime/analytics/system`
  no longer answers `disk.path`, the server's data directory. Each cause is
  logged.
- **The bundle carries `runtara-validate-guest.wasm`**, the save-time
  validator `RUNTARA_VALIDATOR_WASM` names for a sandbox in the server's own
  process, beside `runtara-validate-placed.wasm`.
- **`connector_gen` fetches the Jira and Shippo agents again.** `fetch`
  counted a request body's read-only fields as inputs, so Jira's
  `updateComment`, whose comment `id` is read-only beside the `{id}` in its
  path, stopped with "two inputs are named `id`". And an enum written as an
  `allOf` of a scalar and its values (Shippo's customs `incoterm`,
  `contents_type`, `eel_pfc`, `b13a_filing_option`, `non_delivery_option`)
  was inlined nowhere, so its fields rendered as a type the generated code
  does not declare; they are now strings that list their values. Both rules
  postdate the agents, and `check` does not fetch, so no committed agent was
  affected.

- **A server on a seal of its own keeps it when its certificate is
  renewed.** With `RUNTARA_SEAL_MODE=mtls` the server read `ca.pem`,
  `tls.pem` and `tls.key` from `RUNTARA_SEAL_TLS_DIR` once, at its start.
  seal checks the certificate each connection is made with, and ends a
  connection after an hour, so where certificates last hours and are
  renewed in place the server lost seal, and every credential with it, when
  the certificate it started with expired. It now looks at the files every
  few seconds and makes its next connections with the new ones; files that
  do not load, as when a renewal is half written, are logged once and the
  certificates in use are kept.

- **A tenant moved with `migrate-tenant` could run none of its workflows.**
  The engine's record of what it approved to run, and of the version of
  each workflow that runs when none is named, was not copied with the
  tenant, so the target refused every run of it until each version was
  compiled again. Both are copied now.
- **A workflow that calls a published agent which sleeps or waits compiles
  where compiles are checked.** Such an agent runs as a child run and is
  composed into nobody, so a build does not record it; a server that
  compiles outside its own process (in the compiler's sandbox, or on an
  executor) refused the build for leaving it out. The server now tells
  those agents by its own catalog.
- **`connector_gen` takes a spec that writes `const`, and `check` finds the
  fixture `fetch` saved.** JSON Schema's `const` is not OpenAPI 3.0's, and
  openapi-generator refused a 3.0 spec that has it; `fetch` now writes
  `const: X` as the enum `[X]` (a boolean's `const` is dropped). Where a
  response has several named examples, `fetch` saved the first as the vendor
  wrote them and `check` looked for the first in `spec.slice.json`, which is
  saved with sorted keys, so `check` failed right after `fetch`. Both now
  take the first by name. The generated agents are unchanged.

- **A restart no longer revokes every API key where membership is not
  enforced.** At start the server revokes the keys of users who are no
  longer members of their tenant, and took a missing membership record for
  that. Nothing writes those records in `local` and `trust_proxy` auth, and
  under `oidc` the request gate ignores them unless
  `RUNTARA_AUTH_MEMBERSHIP_POLICY=required`, so every key a user had made was
  revoked each time the server started. The sweep now follows the gate: it
  revokes under `oidc` with `required`, reports what it would revoke under
  `logging`, and otherwise does nothing.

- **A client-credentials connection is active again once its credentials
  work.** A token endpoint that refuses the stored credentials (a wrong
  secret: `401 invalid_client`) flags the connection
  `REQUIRES_RECONNECTION`, and nothing cleared the flag: there is no consent
  to go through again, and a later successful token request left it, so the
  console kept asking for a reconnect after the credentials were corrected
  and every call worked. A token minted for the parameters the connection
  holds now makes it `ACTIVE` again, on the first request after the fix (not
  when the edit is saved). An edit that changes the connection's parameters
  drops the token kept for it, which was otherwise used until it expired, so
  the edited secret is tried on the next request. A refusal of parameters the connection
  no longer holds (a request that read them before an edit) no longer flags
  it. A token kept from an earlier request changes nothing, and an
  authorization-code connection is still cleared only by authorizing it
  again.

- **A run that could not be placed is offered again instead of failing.**
  When a runner that places runs elsewhere (a fleet, an executor) was refused
  a placement, the run was reported lost, but nothing read the report: the
  launch waited out its start gate and ended `start_gate_failed`. The runner
  now declines the start, and the launch is recovered at once like any run
  whose executor was lost.

- **A POST, PUT or PATCH without content now says `Content-Length: 0`.** The
  host's outbound HTTP sent such a request (an agent's bodyless POST, such as
  eBay's `publishOffer`) with no length at all, and some servers refuse that
  with 411 Length Required, as eBay's edge does. Agents cannot set the header
  themselves; framing headers are the host's.

- **A token endpoint that refuses a refresh with 200 no longer looks like an
  outage.** Some providers (Zoho) answer a dead refresh token or a bad code with
  HTTP 200 and an OAuth `error` body. A refresh read that as a missing token,
  a passing problem retried for ever, so the connection never asked to be
  reconnected; it is now a refusal like a 4xx, and a descriptor's reauth codes
  match its `error`. A client-credentials mint is still judged by its status
  alone. A code exchange reports the provider's `error` instead of "missing
  access_token".

- **A reconnected OAuth connection keeps its rotated refresh tokens.** A
  provider that rotates refresh tokens (QuickBooks Online, Xero) issues a new
  one on every refresh, and the guard against two processes rotating at once
  compared it with the last rotated token. Authorizing the connection again
  started a new chain without moving that guard, so every later rotation was
  dropped and the connection needed reconnecting once its stored refresh token
  ran out. A new authorization now moves the guard to its own refresh token,
  so a refresh still running on the old chain cannot overwrite it either.
- **The Pipedrive and Zendesk agents no longer repeat a write that may have
  gone through.** A network error, a timeout or a 5xx was retried for every
  HTTP method, so a deal, ticket or user whose answer was lost could be created
  twice. Such a write now fails with `PIPEDRIVE_OUTCOME_UNKNOWN` or
  `ZENDESK_OUTCOME_UNKNOWN` instead of being retried, and a workflow should
  check before sending it again. Any write whose answer cannot be read fails
  the same way, with the record's `id` as an attribute when the answer has one.
  Reads, a 429 on any request, and writes that are safe to send twice are still
  retried: Pipedrive's deal update and delete, and Zendesk's ticket delete.
  Zendesk's updates are not retried, because updating a ticket adds its comment
  again, and that includes the user and organization updates.

- **An OAuth token whose `expires_in` is a string expires on time.** The
  token cache read only a number, so a provider sending `"14399"` (UPS) had
  its token cached for the 24-hour default, past its real lifetime. A numeric
  string is now read as the lifetime.

- **A resume right after a pause no longer leaves the run paused.** A pause
  that arrived while a waiting run was parking stayed pending: the run was
  not yet suspended, or was locked by its park. A resume then launched the
  run, and the resumed launch applied that stale pause at its first
  checkpoint and paused the run again. Its suspension was refused because
  the pause had revoked its own lease ("Execution no longer holds the run"),
  and nothing woke the run when its signal arrived. A resume now spends a
  pause still pending (a pause after the resume still wins, and a cancel is
  never touched), and a pause that missed a park is applied as soon as the
  park commits, not at the scheduler's next recovery pass.
  A launch that pauses its run itself, acknowledging a pause at a
  checkpoint, may still post the suspension the pause asks for (one that
  waits only for resume) until another launch claims the run. That
  acknowledgement releases its lease, and its suspension used to be refused
  as from a superseded launch, which logged the run as failed. The workflow
  API serves such a launch (`LaunchState::Released`) its outcome post and
  nothing else.

- **A Switch case output or `default` that references a value now gets that
  value.** These references were resolved by a walker of their own that split
  the path on every `.`, so the bracket form the editor's reference picker
  writes (`steps['fetch'].outputs.q`), and a quoted key holding a dot
  (`data['a.b']`), resolved to null. So did a plain dotted reference into a
  step output large enough to be held out of line (over 16 KiB). The step
  still took its route and reported success. A declared `default` and `type`
  were ignored too. Switch outputs now resolve through the same resolver as
  every other mapping reference, so both spellings agree, `default` and
  `type` apply, and a reference that names a field on an array (such as
  `steps.split.outputs.result`) fails the step unless it declares a
  `default`, instead of routing a null. So do a reference whose `value` is
  not a string and a `type` hint that cannot coerce the value. A reference
  with an empty path, which the editor stores until a path is picked, still
  gives its `default` or null. A workflow picks this up when it is next
  compiled. The Switch editor now keeps a reference output's `type` and
  `default` when the output, or another field beside it, is edited, and
  shows the fallback field for a reference output. In any Build value
  (Switch outputs and Agent inputs alike), clearing or replacing the path
  of a nested reference keeps its `type` and `default` too.
- **The step editor shows an object or list stored as a plain value as that
  value.** An Agent input saved through MCP or the API as
  `{valueType: "immediate", value: {...}}`, such as an Object Model query
  `condition`, opened in the step panel as a Build with "Unknown type" on
  every key, and a list on an array input opened as an empty Build. One edit
  there rewrote the input as `composite`, which validation rejects for a
  condition input (E025), so the step could not be saved until the edit was
  discarded. Such a value now opens in Value mode as JSON. Left alone it is
  saved unchanged, and edited it stays an immediate, including when it holds
  `{{`; JSON that does not parse is reported under the row and blocks saving
  the step, and an emptied box leaves the input out of the save. Picking
  another mode and then Value again returns to the JSON box. A condition held
  this way reads as a sentence in its collapsed row and, while being edited,
  on its canvas card. Clicking the mode that is already selected no longer
  clears the value.
- **The session delivery worker handles only its own tenant's queues.** It
  scanned every session queue in Valkey, so a server sharing Valkey with
  other tenants tried to deliver their queued responses through its own
  runtime, and warned about their corrupt queues. It now skips queues another
  tenant owns, and corrupt owner metadata it cannot trace to its own tenant.
  A corrupt queue of its own is still reported, but the same warning for the
  same queue now repeats at most once an hour instead of on every scan pass;
  the passes in between log at debug. A session that recovers warns again
  the next time it fails.
- **A Channel trigger whose workflow was deleted no longer takes over its
  bot's inbound messages.** Inbound calls were checked against, and routed
  to, the newest active Channel trigger on the connection, even when its
  workflow was deleted, while webhook registration skips such a trigger and
  sends the secret of the newest live one. A bot whose newest trigger
  belonged to a deleted workflow then rejected every Telegram update with
  401, and on other platforms its messages were acknowledged and dropped,
  since the deleted workflow has no version to run. Validation and routing
  now use the same newest live trigger as registration, so these messages
  reach that trigger's workflow.
- **A published workflow-agent that carries a built-in agent's id no longer
  lifts the allowlist for that built-in.** Saving (`/update`, MCP
  `deploy_workflow`), the graph patch (`PUT …/versions/{version}/graph`),
  compiling through `POST …/versions/{version}/compile` and
  `graph/validate` exempted every id the tenant had published as a
  workflow-agent, including one a built-in agent shipped with after the
  publication. A step with that id runs the built-in, so a tenant whose
  allowlist leaves the built-in out could save and compile a graph that
  calls it. These checks now exempt a published id only when no built-in
  agent has it, as agent lookup and the MCP step tools already did.

  A saved workflow, or an embedded child, with a step that calls such an id
  now fails to save, validate and compile with `AGENT_NOT_ENABLED`, even
  when it is already compiled. To keep it, enable the built-in for the
  tenant, or republish the workflow-agent under another slug and point the
  step at it.
- **Graph validation applies the checks saving applies.**
  `POST /api/runtime/workflows/graph/validate`, and so the MCP
  `validate_graph` and `preflight_compile` tools, could call a graph valid
  that `/update` then rejected. Validation now also:
  - checks every agent in the graph and its embedded children against the
    tenant's allowlist (`AGENT_NOT_ENABLED`), with published
    workflow-agents exempt as on save;
  - checks that every connection a step pins exists;
  - rejects a description over 1000 characters;
  - takes an optional `workflowId` and validates the graph under that id.
    A child that embeds the workflow is then checked against this graph,
    not its stored version, so a cycle the graph would close is found.

  The MCP `validate_graph` tool takes the id as `workflow_id`. The MCP
  deploy tools pass it.
- **Compiling checks the agent allowlist on every path, and refuses what it
  cannot check.** The MCP `compile_workflow` tool did not check the stored
  graph against the tenant's allowlist: a version saved before an agent left
  the allowlist still compiled, and its cached image was still returned as
  compiled. It now runs the check the REST compile runs, over the graph and
  its embedded children, before the cached image can answer
  (`AGENT_NOT_ENABLED`). The REST compile checked only the root graph when
  the embedded children failed to load, and skipped a child whose graph did
  not parse. Both compiles now refuse in those cases, and when the version's
  own graph fails to load or parse, as saving does. They also refuse when an
  embedded child no longer resolves (deleted, or its pinned version gone):
  the cached image still carries that child's agents, which the check can no
  longer see. And a compile of a version that embeds other workflows hands
  back its cached image only when the image records the children just
  checked (the same child versions and manifests); otherwise it rebuilds it.
  The image keeps the children it was built with, which may have changed
  since ("latest" or "current" moved, or a version edited in place). A
  rebuild that finishes after an MCP compile timed out is reused by the
  retry.
- **Running a workflow checks the agent allowlist.** Nothing between a run's
  request and its launch checked it: a version compiled before an agent left
  the allowlist kept running from its cached image, and one not compiled yet
  was compiled on the first run. Every launch (HTTP, MCP, cron, webhooks,
  events, sessions, chat, replay and `control` children) now runs the
  compile's check before the image starts or a compile is queued. A refused
  run never starts: its execution reads "The run never started" with the
  `AGENT_NOT_ENABLED` message. Starting a run over HTTP or MCP, and
  `control:start`, refuse it up front instead (`AGENT_NOT_ENABLED`, HTTP
  403). An image that passed is remembered for the life of the process, so
  later runs of it do not repeat the check. A compiled image is judged by
  the agents it recorded when it was registered, since it keeps the
  children it was built with, whatever the stored ones say now: an agent in
  it that the allowlist leaves out refuses the run, unless it is a
  workflow-agent the tenant publishes and no built-in has its id. The
  `ai-tools` agent every AiAgent step brings is not gated there. An image
  registered without that record is rebuilt once, before it runs; without
  Valkey, where nothing can rebuild it, it is left in place and its runs
  wait until the workflow is compiled with `forceRecompile`. A version not
  compiled yet is checked as stored and refused only for a forbidden agent
  the check finds; a graph it cannot read is left to the compile, which
  reports it as before.
- **`preflight_compile` checks the mappings of the right version.** It read
  its version from fields the workflow response does not have, so it
  reported version 0, and its mapping check of version 0 failed unseen. It
  now uses the requested or latest version, as `deploy_latest` does. Both
  tools now return an error when the mapping check fails to run, instead of
  reading it as no mapping errors.
- **`deploy_latest` and `preflight_compile` validate the graph of the
  version they work on.** Without a `version` they validated the graph of
  the deployed version while compiling and deploying a newer draft. A draft
  that fixed an error in the deployed version could not be deployed: the
  error in the deployed graph stopped it. They now fetch and validate the
  draft.
- **Agent lookup sees the tenant's published workflow-agents.**
  `GET /api/runtime/agents` did not list them, and
  `GET /api/runtime/agents/{name}` and `…/capabilities/{capability_id}`
  answered `AGENT_NOT_ENABLED` for them. The MCP `get_agent`,
  `get_capability` and `add_agent_step` tools failed the same way, and
  `list_unmapped_inputs` failed on a step that calls one. So a parent of a
  workflow-agent could be deployed through MCP as a whole graph but not
  built one step at a time. The editor's validator, which loads its agents
  from the same list, reported `E020 unknown agent` for such a step. The
  endpoints now serve a tenant's published workflow-agents to that tenant,
  exempt from the agent allowlist as on save. A built-in agent's id still
  wins, and other tenants do not see them.
- **The MCP deploy tools stop when graph validation fails to run.**
  `deploy_workflow`, `deploy_latest` and `preflight_compile` read a failed
  `graph/validate` call as a graph with no errors. Such a call fails, for
  example, with a 500 when embedded children cannot be loaded. The deploy
  tools then went on to save and compile the graph, and `preflight_compile`
  reported it ready. They now return the error.
- **Step-debug events show large step outputs.** With step events on, a
  step with a large output (a stored step result of about 16 KiB or more)
  recorded an internal reference such as `{"$wfref":1,"$wfnonce":…}` as its
  `step_debug_end` outputs, so the debug view showed nothing usable for it.
  The event now holds the step's result with each large field, such as
  `outputs`, replaced by the same `_truncated` summary as other large
  values: its type and its keys, length or size. This applies to workflows
  compiled on this release; recompile a workflow to pick it up.
- **Breakpoint events no longer show internal references for large
  values.** When a debug run stopped at a breakpoint, any earlier step
  result, input field or variable of about 16 KiB or more appeared in the
  breakpoint event as an internal reference such as
  `{"$wfref":1,"$wfnonce":…}`. The debug view then showed no outputs for
  that step, and a Conditional or EmbedWorkflow step paused at the
  breakpoint showed the references in its inputs. These parts of the event
  now use the same limits as step-debug events: each field of a step
  result, and each entry of `data` or `variables`, that is over 8 KiB or is
  an array of more than 50 items is replaced by a `_truncated` summary of
  its type and its keys, length or size. Other values appear in full. This
  applies to workflows compiled on this release; recompile a workflow to
  pick it up.
- **Numbers no longer change as they pass between workflow steps.** A value
  is re-read from JSON at every step, and the JSON parser could round a float
  to the neighbouring value, so `0.9093910740085555` reached the next step as
  `0.9093910740085556`. About one random value in ten could change this way,
  which matters for amounts, IDs and equality checks. Floats are now parsed
  exactly everywhere: in the server, the workflow runtime and every agent.
  The workflow runtime and agents are built into each compiled workflow, and
  an unchanged workflow keeps its compiled copy after an upgrade, so an
  already-deployed workflow keeps the old behaviour until it is recompiled:
  `POST /api/runtime/workflows/{id}/versions/{version}/compile?forceRecompile=true`
  or MCP `compile_workflow` with `force: true`. A workflow whose definition
  has changed gets the fix the next time it is compiled.
- **A workflow-agent whose slug has a word starting with a digit can be
  called.** A workflow named like `Q3 2024 sync` gets the slug
  `q3-2024-sync` and publishes as an agent, but every parent that called it
  failed to compile with `failed to parse direct workflow wac document:
  unexpected token was encountered`: the document that composes the parent
  requires every word of a name to start with a letter. It now writes such a
  word in a form it accepts, and the agent keeps its slug. Recompile a parent
  that failed this way; already-published workflow-agents need no change.
- **Graph validation sees the tenant's published workflow-agents.**
  `POST /api/runtime/workflows/graph/validate` checked a graph against the
  built-in agents only, so a parent whose Agent step calls a published
  workflow-agent failed with `E020 unknown agent`. That stopped the MCP
  `deploy_workflow` and `deploy_latest` tools before they saved or compiled
  the graph, and the MCP `validate_graph` and `preflight_compile` tools
  reported the same error, although `/update` accepts the graph. Validation
  now uses the same tenant-scoped catalog as saving.
- **An EmbedWorkflow inside an embedded child no longer breaks the child
  around it.** Running the inner child overwrote the enclosing child's
  variables, and nothing put them back. With step events on, the run failed
  with `unknown direct step '<id>'`. With them off, the enclosing child's
  later steps and its `onError` handler read the inner child's `variables.*`,
  and its durable steps checkpointed under the inner child's namespace. An
  AiAgent inside an embedded child that called an EmbedWorkflow tool also
  lost the child's variables and data to the tool's. A run resumed after the
  inner EmbedWorkflow had recorded its result replayed it from its
  checkpoint, but the enclosing child's later steps read the inner child's
  input as `data.*`. The enclosing context is now restored after each inner
  run, whether it ran or replayed. This applies to workflows compiled on this
  release; recompile a workflow to pick it up.
- **Step summaries list each step once.** A resumed run replays its
  completed steps and re-enters a parked one, which emitted their start and
  end events again, so `GET .../instances/{iid}/steps` repeated those steps
  (up to four rows for one step). Each step and scope is now one row, from
  its first start to the first end after it; a step parked in a Delay or
  WaitForInstances keeps its original start time.
- **A guest error carrying the reserved `__rt_on_signal__` code no longer
  parks its parent.** Like the other reserved codes it is remapped so the
  step fails, and agent guests no longer receive `RUNTARA_HTTP_URL` in their
  environment.
- **A run whose start gate fails now fails promptly** instead of later as
  `launch_queue_timeout`. The instance row records termination reason
  `start_gate_failed`. That label was written without ever existing in the
  `termination_reason` enum, so the update failed and the run waited for the
  launch queue to time it out; a forward migration adds the label.
- **`GET /workflows/{id}/instances/{instanceId}/checkpoints` now honors
  `page`.** The handler normalized the page number and then dropped it, asking
  the store for a limit and no offset — so every page re-read the first `size`
  rows and `?page=1` returned page 0 again, however large the instance's
  checkpoint history. The page now also keeps the store's documented order —
  `(created_at, checkpoint_id)` descending, newest first — instead of being
  re-sorted by checkpoint id under a comment calling that chronological: ids
  are step-derived (with `::retry::{n}` / `::attempt::{n}` suffixes), so that
  sort was neither a time order nor one the pages themselves followed.
  **`seq` changes meaning**: it now numbers the row within the full
  ordered list (page 2 of size 20 starts at 40) rather than restarting at 0 on
  every page — and it is no longer stamped before a re-sort that then scrambled
  it against the order the rows it was attached to came back in.

- `*_CLEANUP_ENABLED` env-var parsing across all four cleanup workers
  previously treated **any** value other than `"true"` or `"1"` as
  disabled — including misconfigurations like `"yes"`, `"on"`, `"True"`,
  or a typo, all of which silently turned cleanup off. The parse is now
  inverted: cleanup is enabled by default and only an explicit false-like
  value (`"false"`, `"0"`, `"no"`, `"off"`, `"disabled"`,
  case-insensitive) disables it. Anything else — unset, malformed, or
  truthy in any common spelling — leaves cleanup running.

## [3.0.0]

### Changed (BREAKING)

- Renamed the core primitive `Scenario` → `Workflow` across the whole
  codebase — Rust types, REST endpoints, database schema, MCP tools,
  frontend routes, and generated API clients.
- Renamed the nested-workflow DSL step `StartScenario` → `EmbedWorkflow`.
  Serde discriminator `"stepType": "StartScenario"` becomes
  `"EmbedWorkflow"`; struct fields `childScenarioId` / `childScenarioVersion`
  become `childWorkflowId` / `childWorkflowVersion`.
- REST API: every `/api/runtime/scenarios/*` path moves to
  `/api/runtime/workflows/*`; path param `:scenarioId` becomes `:workflowId`.
- MCP tool names: `scenarios.*` → `workflows.*`.
- Error codes: `CHILD_SCENARIO_FAILED` → `CHILD_WORKFLOW_FAILED`.
- Telemetry env var: `SCENARIO_ID` → `WORKFLOW_ID` (OTel resource attribute).
- Database schema: tables `scenarios`, `scenario_definitions`,
  `scenario_executions`, `scenario_execution_events`,
  `scenario_compilations`, `scenario_metrics_hourly`, and
  `scenario_dependencies` are renamed to their `workflow*` equivalents,
  along with every `scenario_id` column. Forward migration
  `20260419000000_rename_scenarios_to_workflows.sql` performs the rename
  idempotently with `ALTER TABLE ... RENAME`.

### Migration notes

- No backward-compat shims. SDK consumers, REST clients, frontends, and
  operators must update together. If you have operators exporting
  `SCENARIO_ID=...` for OTel, switch to `WORKFLOW_ID`.
- Historical rows in `error_history.error_code = 'CHILD_SCENARIO_FAILED'`
  are left as-is; only new errors use the new code.
  **Correction:** `error_history` was dropped in
  `crates/runtara-store-postgres/migrations/postgresql/017_drop_structured_errors_and_schedules.sql`.
  Nothing ever wrote to the table, so there were no historical rows to leave
  as-is and nothing to migrate. Comments elsewhere that plan a rewrite of
  those rows — including one in
  `crates/runtara-server/migrations/20260419000000_rename_scenarios_to_workflows.sql`,
  which is applied and checksummed and so cannot be corrected in place —
  describe work that does not exist.

## [1.8.0] - 2026-04-13

### Added

- Compilation queue for serialized scenario compilation.

### Changed

- Internal API default port moved from `7001` to `7002`. `7001` remains the
  public `runtara-server` HTTP API port; `7002` is the internal service port.

### Fixed

- Agent testing dispatcher routing.
- `Default` impl for `ExecutionGraph` so downstream tests compile.
- sqlx offline cache miss in CI by switching `sqlx::query!` → `sqlx::query_as`.

## [1.7.0] - 2026-04-10

### Added

- Automatic rate-limit honoring for integrations: 429 responses (and equivalent
  provider codes) trigger durable sleep until the indicated `retry_after`
  without consuming the normal retry budget. Configurable via
  `AUTO_RETRY_ON_429`, `MAX_429_RETRIES`, and `MAX_RETRY_DELAY_MS`.

## Earlier releases

Tagged releases `v1.0.21` (2026-04-15) through `v1.6.18` predate this
changelog. Notable platform-level changes during that period — reconstructed
from the workspace crates and configuration — include:

- **New crates:** `runtara-server` (HTTP API server embedding environment +
  core), `runtara-connections` (connection/credential management),
  `runtara-object-store` (schema-driven dynamic PostgreSQL object model),
  `runtara-http` (portable HTTP client for native/WASI/browser-wasm),
  `runtara-ai` (WASM-first LLM completion client), `runtara-text-parser`
  (Slack/SMS/CLI text-channel adapter).
- **Scenario compilation targets WASM by default.** The default
  `RUNTARA_COMPILE_TARGET` is `wasm32-wasip2`; the native-musl path is
  retained as a fallback and flagged for cleanup.
- **Valkey/Redis is now a required runtime dependency** for
  `runtara-server` scenario execution (`VALKEY_HOST` env var).
- **Wasm is the default runner** in `runtara-environment`; OCI, Native, and
  Mock runners remain available.
- **Removed:** `runtara-protocol` crate (never existed on main; the reference
  in earlier documentation was stale).

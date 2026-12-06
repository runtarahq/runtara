# Durability keys: one scheme across the compiler, runtara and the console

A run's durable records (step results, effect outcomes, retry attempts, waits,
state writes, agent operations) are stored under keys. Today there are three
formats, built in several places with different separators. They also hold
user step IDs that may contain any character. This plan replaces all of them
with one small grammar. It is built in one place, never needs encoding, and
can be cut into prefix ranges by the store.

There is no backward compatibility: runs in flight when it lands are not
resumed (D6).

## Why

- **Workflow runs fail on dev.** The SDK sends keys in URL paths,
  percent-encoded (`encode_path_key`). Lisp keys always hold `/`, so every
  checkpoint read carries `%2F`. fenders' run-channel relay refuses any path
  with `%2F` and answers a bare 400, which the guest reports as `a checkpoint
  could not be read: workflow API answered 400 without an error envelope`.
  The refusal is deliberate in fenders, and v0.1.3 had it too.
- **Three formats, each with its own separators:**
  - **runtara-compiler's durable plug** (`runtara-plug-durable` `key()`):
    `e/<site>/<pass>…` and `g/<group>/<pass>…`.
  - **runtara's Lisp component** (`runtara-lisp-component` `plug_key`,
    `address`, `segment`, `place_key`) adds `@m:`, `/`, `.` and `=` on top of
    those, plus `lisp/<what>/<site>/…`.
  - **v2 JSON keys** (`runtara:v2:[kind, workflow, namespace, loop_path,
    parts]`), still built for state, waits and agents by the Lisp component,
    `component-host/lisp_effects.rs` and `lisp_module.rs`, and rebuilt in
    `server/api/services/spaces.rs`. Parsing them requires re-serialising the
    JSON byte for byte, in four places. The `::attempt::N`, `::retry_sleep::N`
    and `::retry::N` suffixes are still parsed, though nothing builds them.
- **Step IDs are free strings.** runtara validates uniqueness only (E152,
  E136, E130, E125). The compiler accepts any `:id` string. Binding-derived
  IDs may hold `: = * ! ? < > + - %` and Unicode, and synthetic IDs are
  `Call:N`, `if:N`, `name:N`. Tests use `a/::[]"λ`.
- **The console guesses from ID shapes.** `_N` at the end of an ID means "an
  unnamed step" (`domain/run.ts` `stepTitle`), and `__N` means "a continuation
  clone" (`studio/repl/run-overlay.svelte.ts`). The compiler's synthetic IDs
  are `Call:N`, so the guesses don't hold.

## The grammar

```text
key     = [path] ["_" record]        ; at least one of the two
path    = frame *("." frame)          ; outermost step first
frame   = step-id *("~" pass)         ; a step, and the pass it is on, per loop level
pass    = 1*DIGIT
record  = kind [1*DIGIT]              ; which record of the frame's step (table below)
kind    = 1*2(%x61-7A)                ; one or two lowercase letters
step-id = 1*64 ( %x61-7A / %x30-39 / "-" )         ; D1
```

Characters used: `a–z`, `0–9` and `-` in step IDs, and the separators `.`
(frames), `~` (passes) and `_` (records). That is exactly RFC 3986's
unreserved set, lowercase. Nothing needs percent-encoding in a URL path
segment, a query string, a header, a Valkey key, a file name or a log. fenders'
relay passes them unchanged, including its canonicalization.

Examples:

| Record | Key |
|---|---|
| Step `charge`'s result, at the root | `charge` |
| Its retry attempt 2 | `charge_a2` |
| Its durable sleep before retry 1 | `charge_z1` |
| Step `charge` in pass 3 of loop `each-order` | `each-order~3.charge` |
| The same, inside a nested loop's pass 0 | `each-order~3.lines~0.charge` |
| Effect site 7 of step `charge` on that pass | `each-order~3.lines~0.charge_e7` |
| Effect site 4 at the root, outside any step | `_e4` |
| A child workflow's step `send`, embedded by step `notify` | `notify.send` |
| Loop `each-order`'s deadline row | `each-order_d` |
| Wait step `approve`, and its wait for instance 2 | `approve_w`, `approve_w2` |
| State write by step `save` | `save_s` |
| AI agent `assistant`'s turn 4 snapshot, model response, memory summary | `assistant_t4`, `assistant_p4`, `assistant_m` |

### Record kinds

| Kind | Record | Replaces |
|---|---|---|
| (none) | the step's result | `g/<group>/…=`, v2 `agent` base keys |
| `e<site>` | an effect's outcome at site `<site>` | `e/<site>/…` |
| `a<n>` | retry attempt `n`'s result | `::attempt::n` |
| `z<n>` | durable sleep before retry `n` | `::retry_sleep::n` |
| `r<n>` | retry record `n` | `::retry::n`, `retried_records` |
| `d` | a composite step's deadline row | `split-deadline`, `while-complete`, `agent-deadline` |
| `w`, `w<n>` | a wait, and a wait for instance `n` | v2 `wait`, `wait-instances`, `lisp/wait/…` |
| `s` | a state write | v2 `state`, `lisp/state/…` |
| `l` | a delay | `lisp/delay/…` |
| `t<n>`, `p<n>`, `m` | an AI agent's turn slot, model response, memory summary | v2 agent turn kinds |

New kinds take letters that are not yet used. The table is the only list, in
the grammar crate (K1).

### What the store reads from a key

Everything a step leaves is a byte prefix of the key, under the "C" collation.
`checkpoint_scope`'s parser becomes two prefix rules:

- **A step's own records:** when step `X`'s result is recorded, the range
  `X_` (its attempts, sleeps, retry records, deadline rows, effects) is dead.
- **Everything inside a composite step:** when `each-order`'s result is
  recorded, every pass's range `each-order~` is dead. When a pass of a
  mapping or loop finishes, its range `each-order~3.` is dead.

The trailing separator in each range (`_`, `~` or `.`) keeps `each-order` from
matching `each-order-2`: step IDs never hold a separator. The `scope` column (049, 050) becomes the key without
its record: the frame path. The collapse keeps its range scans.

A step view's scope ID (`sc_<step>_<idx>…`, `<id>:<n>`) is the frame path,
e.g. `each-order~3`. `scope_id_matches_loop_path` and
`scope_id_passes_through_target` become prefix tests.

Hash-derived IDs keep their mechanism: SHA-256 of the key's bytes. That covers
`op_hash`, `wait_id`, `instance_state_writes.operation_id` and
`instance_input_requests.request_id`.

## Decisions

- **D1. Step IDs are `[a-z0-9-]`, 1–64 characters**: lowercase only, so keys,
  URLs and logs never differ by case alone, and no `_`, which separates a
  key's record.
  - **An explicit `:id` outside the rule is an error.** The compiler reports a
    new E-code with a fix-it that names the nearest valid ID.
  - **A binding-derived ID is normalized,** not refused. It is lowercased,
    each run of characters outside the rule becomes one `-`, and a leading or
    trailing `-` is dropped, so `valid?` becomes `valid` and `order_total`
    becomes `order-total`. The existing collision suffix then applies.
  - **Synthetic and collision IDs** become `<kind>-<n>` and `<name>-<n>`
    (`call-1`, `if-2`, `order-2`), in place of `Call:1`, `if:2`, `order:2`.
  - `start`, `finish` and `error` stay reserved (`__error` can no longer be
    written), and E152 still refuses duplicates.
- **D2. One implementation of the grammar**, in runtara-compiler: a new
  dependency-free crate `runtara-durable-keys`. It builds keys from a `Place`
  and the tables, parses them back, and gives the prefix ranges and the
  `encode`/`validate` checks. `runtara-plug-durable` builds its keys with it.
  runtara (the Lisp component, the component host, `runtara-core` and the
  server) uses the same crate through its existing pin on runtara-compiler. No
  other code joins or splits a key.
- **D3. Keys travel unencoded.** The workflow API (`/v1/checkpoints/{id}`,
  `/v1/signals/custom/{id}`, `/v1/state/{key}`, `/v1/inputs/{signal}`,
  `/v1/waits/{key}`) takes the key as one raw path segment. The server
  validates it with the grammar and answers `400 invalid` with an error
  envelope otherwise. `encode_path_key` and `decode_path_key` go.
  `docs/workflow-api-v1.md` in runtara-cloud changes "percent-encoded" to "a
  durability key as written, never encoded".
- **D4. The console stops guessing from ID shapes.**
  - The `/steps` view (`RunStep`) gains `named: bool` and `continuationOf:
    stepId | null`. The WASM projection gives the same two fields.
  - `stepTitle` reads `named` in place of `/_\d+$/`.
  - The run overlay reads `continuationOf` in place of `CONTINUATION_CLONE_RE`.
  - Continuation clones keep their own step ID; the console never derives one
    ID from another.
- **D5. Cross-version stability stays.** A key names steps by ID, never by
  group or site number, except the effect record `e<site>`, as today. So a new
  version with the same step at the same place has the same keys.
- **D6. No migration.** Durable rows written under the old formats are
  dropped when K2 deploys: `checkpoints`, `wake_queue`,
  `pending_checkpoint_signals`, `instance_waits`, `agent_continuations`,
  `instance_state` writes, `instance_input_requests` and
  `instance_step_attempts`. Runs in flight on dev fail and can be started
  again. Deleting dev's data needs the user's go at deploy time. prod has none.
- **D7. Settled by the user:** step IDs are lowercase only, and `_` separates
  a key's record, so step IDs allow `-` and not `_` (D1).

## Work

Order: K1, then K2 (which pins K1's commit), then K3, then K4. Each is one PR
per repository unless noted.

### K1. runtara-compiler

- New crate `crates/runtara-durable-keys`: the grammar, the record kinds,
  `build(place, tables, record)`, `parse`, `frame_path`, the prefix ranges
  (`own_records`, `inside`, `pass`), `validate_step_id` and `normalize`. It
  has property tests: build and parse round-trip, prefix ranges never
  overlap a sibling, and no key needs encoding.
- `crates/runtara-lisp/src/node_ids.rs` (`alloc_id`, `step_prefix`), and
  `crates/runtara-lisp-forms/src/lower.rs` (`Lower::step_id`): D1's synthetic,
  collision and normalized IDs. The 13 pinned IDs in `node_ids.rs` tests are
  updated.
- `crates/runtara-lisp/src/parse.rs` (the `:id` options at about L5437, L5636
  and L5717) and `crates/runtara-lisp-analysis/src/validate.rs`: the new
  E-code for an `:id` outside D1, beside E152.
- `crates/runtara-plug-durable/src/lib.rs` `key()`: builds keys with the
  crate. Updated: its tests (`a_key_names_the_kind_the_id_and_the_path`) and
  `crates/runtara-compiler/tests/workflow.rs` (store keys at L236, L405,
  L437; steps JSON at L94–96).
- `crates/runtara-test-host/src/forms.rs`: test IDs without `/`
  (`x-attempt`, `parent.child` → nested frames).
- `crates/runtara-lisp-rt/src/tables.rs`: `Group` gains `named` and
  `continuation_of`, for D4.
- Docs: `docs/embedding.md` (L211–218, L351, L476–500), `README.md` and
  `AGENTS.md`.
- Verify: `cargo fmt`, clippy, `cargo test --workspace`, and the differential
  and property tests (`durable_replay_with_start_waves_never_double_puts_store_keys`).

### K2. runtara (pins K1's commit)

- **Producers.** These build keys only through `runtara-durable-keys`, and
  `DURABLE_KEY_PREFIX` goes:
  - `runtara-lisp-component` (`plug_key`, `address`, `segment`, `place_key`,
    `state_key`, `wait_key`, `agent_key`);
  - `runtara-component-host` `lisp_effects.rs` (`state_key`, `wait_key`,
    `EffectCall::key`);
  - `lisp_module.rs` (`retried_records`, `RECORD_PASS`, `scope_id`);
  - `runtara-server/src/api/services/spaces.rs`
    (`set_state_operation_id(s)_for_loop`, `scope_json`).
- **Parsers become prefix rules from the crate:**
  - `runtara-core/src/persistence/checkpoint_scope.rs` (`Key::parse`, `scope`,
    `closure`, `loop_closure`, `child_closure`, `root_step_id`,
    `step_id_and_loop_path`, `checkpoint_matches_targets`,
    `module_address`/`module_key`, and the `sc_` and `<id>:<n>` scope-ID
    matchers);
  - `persistence/mod.rs` (`RetryRecordTarget::pass_of`, `RETRY_RECORD_PASS`);
  - `operation_scope_host.rs`, `run_state_host.rs` and
    `instance_wait_host.rs`. Their canonical-JSON checks become grammar
    validation.
- **Stores:** `runtara-store-postgres` (`backend.rs` around L303, 822, 1310
  and 1600–1820; `checkpoints.rs` `closure`/`inner_bounds`;
  `ops_common/ops/checkpoints.rs`; `dialect/mod.rs`) and
  `runtara-core/src/persistence/memory.rs`. These write `scope` as the frame
  path and range-scan with the crate's ranges. Migration 058 empties the
  durable tables (D6) and keeps the columns and the "C" collation.
- **Workflow API (D3):** `runtara-workflow-api` `keys.rs` (encoding removed;
  validation added), `server.rs` and `server/runtime.rs`, and
  `runtara-workflow-sdk` `key_path`.
- **Server views:**
  - `step_summaries.rs` and `step_events.rs`: scope IDs are frame paths, and
    `checkpoint_id` is the new key;
  - `lisp_module_steps.rs` (`ModuleRetry`);
  - `pending_inputs.rs` (`signal_id`, now without JSON quotes);
  - `execution_engine.rs` (around L1939, 3250, 3269, 3286);
  - `mcp/tools/executions.rs`; `handlers/workflows.rs` L4078 (its doc on key
    order);
  - the `/steps` adapter's `RunStep`, which gains `named` and
    `continuationOf` (D4).

  The OpenAPI types change through utoipa.
- **Validation:** `runtara-workflows/src/validation.rs` adds D1's step-ID
  rule beside E152, E136, E130 and E125.
- **Removed:** the v2 format, the `::attempt::`-style suffix parsing, the
  `*-key` functions in `runtara-wit/.../runtara-workflow-stdlib.wit`,
  `_durable_key_version` (`runtara-dsl`, MCP), and the 22 unreferenced
  fixtures in `runtara-workflows/tests/fixtures/checkpoint-keys/`.
- **Tests:** the about 45 files that pin keys are rewritten against the
  grammar. The two persistence conformance suites (`retry_records.rs`,
  `scope_collapse.rs`) and the Postgres integration tests
  (`db-integration-tests`) gain cases for the new prefix ranges. So do the
  e2e scripts `test_recovery_environment_restart.sh` and
  `test_workflow_agent_parity.sh`.
- **Docs:** `docs/lisp-module.md` (L315, L371, L565–575, L690–701),
  `checkpoint_scope.rs`'s module docs, migration 049's comments, and
  `CHANGELOG.md`. Version 16.0.0.

### K3. runtara-frontend

- `domain/run.ts` `stepTitle`: reads `named`.
- `studio/repl/run-overlay.svelte.ts`: `continuationOf` replaces
  `CONTINUATION_CLONE_RE`.
- `RunDetailView.svelte` and the studio's exact `runtimeStepId` lookups are
  unchanged: step IDs stay opaque.
- **Step-ID rule in the editor:**
  - `StepPickerDialog.svelte` L735 checks the binding name against D1, with
    the compiler's message.
  - `domain/editor/ask-person.ts` generates `${base}-${n}` in place of
    `${base}_${n}`, which D1 refuses.
- Generated API types and `api/types.ts` `RunStep`: `named` and
  `continuationOf`. `scopeId` and `checkpointId` stay unread.
- Tests and mocks:
  - `run-overlay.svelte.spec.ts` (`b__2`) and `RunDetailView.svelte.spec.ts`;
  - `src/mocks/engine.ts`, which gives mock `RunStep`s the new fields;
  - the e2e `studio-repl.e2e.ts` (F13) and `studio-e2e-flows.e2e.ts` (T4-S07),
    whose IDs must satisfy D1.
- Version and validation WASM follow runtara 16.0.0.

### K4. runtara-cloud

- `docs/workflow-api-v1.md`, Conventions, "Keys in paths": D3's wording.
- Pin runtara 16.0.0. On dev, empty the durable tables with the user's go
  (D6). Deploy.
- Check on dev: a workflow with a loop, a retry and a wait runs from the
  console's Test run to its end. Its steps show in the run view with their
  passes and attempts. A retry after a failure skips the steps that finished.

## Checks for the whole change

- The guest's checkpoint reads pass fenders' relay (the dev failure).
- No code outside `runtara-durable-keys` joins or splits a key: `git grep`
  for `@m:`, `runtara:v2`, `::attempt` and `"/{"` builders finds none.
- Every key the e2e suites write matches the grammar. Each suite asserts this
  on its run's rows.

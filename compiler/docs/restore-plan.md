# Resuming from branch pairs (Event Horizon)

A program under a plug persists each open branch's state when it
suspends (or when `Hook::checkpoint` triggers), and resumes each branch
directly to its saved state via O(1) `br_table` dispatch (`docs/event-horizon.md`,
`docs/replay.md`). Every branch carries its own pair under kind `c`
(`_c`, `x_c`, `each~i_c`) at any nesting depth of parallel and
overlapping forms, replaying only what was recorded after its pair and
falling back to `pc = 0` replay wherever a pair is missing, malformed,
for another build, or stale.

This replaces the earlier Stage 1 (form-start captures via
`Description::forms`) and Stage 2 (outermost-body rewind frames via
`Description::frames` and double-emission `emit.rs`), which left nested
parallel branches to replay in `O(N)` and waves to scan `tickets` in
`O(N^2)`. The Lean 4 formalization of the Event Horizon model, keys,
deferred-error propagation, waves, and stackless CFG invariants lives in
`proofs/event-horizon/`.

Four parts make up the implementation:

1. **Keys and ordering (`runtara-durable-keys`)**: uniform kind-`c` branch
   pairs (`pair_key`) and program-derived partial order (`compare` over
   `OrderTables`).
2. **Stackless branch IR & verifier (`crates/runtara-compiler/src/sm.rs`)**:
   single-pass lowering (`lower_to_branches`) to `CompiledBranch` and
   total static verification (`verify_program`).
3. **Single-emission `br_table` Wasm codegen (`emit_sm.rs`, `emit_pure.rs`)**:
   one Wasm function per branch shared by wave lookahead (`mode = 1`)
   and ordered execution (`mode = 0`).
4. **Runtime pair ABI, snapshot codec & durable plug (`runtara-lisp-rt`,
   `runtara-plug-durable`)**: pair lifecycle exports, cross-branch
   `Deferred.id` + `"raised"` propagation, static `open_groups`
   staleness checks, periodic checkpoints, and bounded wave lookahead.

## Part 1: Keys and program-derived order

- **Uniform kind `c` (`pair_key`).** `runtara_durable_keys::places::pair_key`
  produces `_c` for the root branch (`group == None, item == None`),
  `x_c` (or `outer~3.x_c`) for a `Parallel` body step (`group == Some(g),
  item == None`), and `each~i_c` (or `outer~1.each~i_c`) for an item of
  an overlapping mapping form (`group == Some(g), item == Some(i)`).
  When a step completes, its `ScopeClosure` (`own_records` / `inside`)
  naturally prunes child `x_c` and `each~i_c` pairs without extra store
  markers.
- **Partial order (`compare`, `OrderTables`, `PassMode`).** Each group
  and site carries a unified `seq_rank`, and each pass level carries a
  `PassMode` (`Sequential`, `Concurrent`, or `Chunked(limit)` for
  `:parallelism L`, where chunk `p / L` orders across chunks and passes
  within a chunk are `Concurrent`). `Tables::to_order_tables()` feeds
  `runtara_durable_keys::compare(a, b, &tables)` to classify any pair of
  keys as `Equal`, `Ancestor`, `Descendant`, `Before`, `After`, or
  `Concurrent`.

## Part 2: Stackless branch state machine (`sm.rs`)

### Lowering (`lower_to_branches`)

`lower_to_branches` traverses the settled `GExpr` once in deterministic
order (no `Ids::Noting` / `Ids::Again` double-numbering). Each
`CompiledProgram` contains `branches: Vec<CompiledBranch>`, where branch
`0` is `run` and branches `1..` are extracted from:

- every `GExpr::Parallel` body (`is_each_item = false`, capturing free
  outer `SlotId`s as branch parameters and carrying `defer_error`);
- every overlapping `GExpr::Each` (`overlap: true`) body
  (`is_each_item = true`, taking `[item, index?, captures...]`).

Each `CompiledBranch` is a flat array of coarse basic blocks (`Block`)
with static per-block metadata:

- `ops: Vec<PureOp>`: pure sub-expressions (`EvalPure` evaluated inside
  a short-lived scratch scope), infallible `Assign` (in join/`Recur`
  tail blocks), `BindKeyField` (`rt_field` yielding `0` on missing key),
  vector destructuring, and sequential `Each` buffer ops
  (`InitEachBuffer`, `EachBindItem`, `EachStoreResult`, `EachFinish`),
  plus `BuildParMap`.
- `term: Term`: `Jump`, `Branch`, `BranchIfZero` (allowing effectful
  `:keys` defaults to execute in explicit, capturable CFG blocks),
  `LoopInit` / `LoopNext` / `LoopExit` / `LoopExitErr`, `EachInit` /
  `EachNext` / `EachExitErr`, `Effect`, `EnterGroup` / `ExitGroupOk` /
  `ExitGroupErr`, `EnterDeadline` / `LeaveDeadlineOk` /
  `LeaveDeadlineErr`, `Catch`, `ForkPar`, `ForkEach`, `Fail`, `Return`.
- Static per-block context: `err_pc`, `open_groups` (innermost first),
  branch-local `path_entries`, `deadline_depth`, sorted/deduplicated
  `live_in: Vec<SlotId>`, and active sequential `Each` buffers
  `live_buffers_in: Vec<BufferLive>`.

### Total static verifier (`verify_program`)

Before any Wasm is emitted, `verify_program` checks every `CompiledBranch`
against the CFG invariants proved in `proofs/event-horizon/EventHorizon/StacklessCFG.lean`:

- entry block `0` has empty `open_groups`, `deadline_depth == 0`,
  `path_entries.is_empty()`, `live_buffers_in.is_empty()`, and
  `live_in ⊆ 0..num_params`;
- every `PureOp` and `Term` reads only slots definitely available on entry
  or written earlier in the block;
- **error-safety**: if `err_pc.is_some()`, no failable op or term writes
  any slot in `blocks[err_pc].live_in` before failing;
- **`BindKeyField` safety**: the nullable temporary slot (`0` when key
  is missing) is dead at `zero_pc` and never live at any capturable
  state (`Effect`, `ForkPar`, `ForkEach`);
- every normal, skip, and `err_pc` edge preserves balanced `open_groups`,
  `deadline_depth`, `path_entries`, and active `live_buffers_in`, with
  target `live_in ⊆ available`;
- `Return` blocks have empty `open_groups`, `deadline_depth == 0`,
  `path_entries.is_empty()`, and `live_buffers_in.is_empty()`;
- `Tables::check_keys()` passes and `tables.branches` matches every
  capturable `pc` (`Effect`, post-effect `checkpoint` `pc`, `ForkPar`,
  `ForkEach`).

## Part 3: Single-emission `br_table` codegen (`emit_sm.rs`, `emit_pure.rs`)

- **`emit_pure.rs`** holds the shared pure-expression, literal, pattern,
  collection, pure-loop, `try`, and `fail` Wasm emitter used by both
  `pure.rs` and `PureOp::EvalPure`.
- **`emit_sm.rs`** emits each `CompiledBranch` **once** as a Wasm
  function with signature `(input, path_ptr, path_base, mode,
  cap_0..cap_{P-1}) -> i32`:
  - **Prologue**: opens one `branch_scope`, initializes non-param slot
    locals to `0`, and calls `rt_branch_enter(branch_id, path_ptr,
    path_base, mode)` (or `rt_wave_enter` when there is no plug). On
    `-2`, returns `rt_branch_ended_value()`. On `pc >= 0`, dispatches
    through a small restore `br_table` over the branch's capturable
    `pc`s to load `live_in[pc] \ params`, restore `live_buffers_in[pc]`
    via `rt_buffer_alloc` + `rt_branch_restore_items`, write branch-local
    `path` entries (`rt_branch_restore_pass`), restore `deadlines`
    (`rt_branch_restore_deadlines`), call `rt_branch_restore_done()`, and
    enter the main loop at `$pc = pc`. On `-1`, starts at `$pc = 0`.
  - **Main dispatch loop**: `loop $dispatch` with one `br_table` over
    `0..blocks.len()`. Every `EvalPure` runs inside a short-lived inner
    scratch scope (`rt_scope_enter` / `rt_scope_leave_replace`), and
    every transition releases and zeroes dead non-param slots
    (`rt_release`), keeping linear memory flat at `1.50 MB` over
    40,000+ passes.
  - **Unified wave & ordered execution**: `Term::ForkPar` and
    `Term::ForkEach` open a fork epoch via `rt_ahead_fork_enter()`,
    invoke child branch functions in `mode = 1` during wave lookahead,
    then invoke the **same** child branch functions with the enclosing
    `$mode` during the ordered pass (keeping nested parallelism inside
    waves in `mode = 1`), and finish with `rt_ahead_clear(mode, suspend)`
    (or `rt_wave_ahead_clear(mode, suspend)` without a plug) so each
    nested fork cleans up only its own epoch without leaking memory or
    clobbering enclosing siblings.
  - **Periodic checkpoints**: after an ordered `Term::Effect` completes
    and `rt_checkpoint() == 1`, the emitter captures the branch's state at
    the successor `next` `pc` without suspending.

### Description and tables (`workflow.rs`, `tables.rs`)

- `Tables::to_json()` keeps the public JSON schema unchanged (`sites`,
  `groups`, `fails`, `carried`), so `Description::to_json()` keeps its
  exact output. `Tables::to_runtime_json()` adds `seqRank`, `passModes`,
  and `branches` (`BranchMeta`: `group`, `isEachItem`, `numStates`,
  sparse `states` mapping `pc -> {openGroups, deadlineDepth}`) for the
  embedded runtime tables.
- `Description::branches: Vec<BTreeMap<u32, Vec<Live>>>` replaces
  `Description::forms` and `Description::frames`. `Description::live` is
  populated for every site across all branches. `Description::build`
  hashes `program.defined()`, `tables.to_runtime_json()`, `live`, and
  `branches`.

## Part 4: Runtime ABI, snapshots, waves, and the durable plug

### Pair wire format & cross-branch `Deferred.id`

- **Paused pair** (written under `_c`, `x_c`, or `each~i_c` via
  `encode_capture`):
  ```json
  {
    "build": "<sha256>",
    "branch": 2,
    "pc": 14,
    "path": [40000],
    "deadlines": [1735000000000],
    "values": { "values": [...], "deferred": [...] },
    "raised": ["f_c"],
    "raisedGroups": [true]
  }
  ```
  (`"deadlines"` holds only deadlines entered within this branch via
  `prev_deadline_len..`; `"raised"` is omitted when empty;
  `"raisedGroups"` is omitted when all `false` and records per-open-group
  `raised_ancestor_deferred` flags across restore.)
- **Ended child pair** (for `branch > 0`, buffered in the parent's
  `pending_ended_pairs` in `mode == 0` and flushed via `Hook::put_pair`
  only if a sibling suspends, so non-suspending parallel runs write zero
  child pairs):
  ```json
  {
    "build": "<sha256>",
    "ended": { "values": [<val>], "deferred": [...] },
    "raised": ["f_c"]
  }
  ```
- **Cross-branch `DeferredError` (`value.rs`, `snapshot.rs`)**:
  `rt_defer_error` (and `rt_wave_defer_error` in no-plug wave builds)
  attaches the failing branch's key (`_c` / `x_c`) as `Deferred.id` and
  registers it in `deferred_by_id` (or `wave_deferred_by_id` during
  lookahead). `encode_with_ancestors` encodes payloads once in the
  creating branch (`{"id", "error", "raised"}`) and writes `{"~d":
  "<id>"}` in descendant pairs without duplication. `"raised"` IDs are
  unioned monotonically (`snapshot::apply_raised`) on restore, and
  `rt_group_exit` omits recording a group whose body raised an ancestor
  `DeferredError` (`raised_ancestor_deferred`, persisted across pauses via
  `"raisedGroups"`), ensuring `raise-unread` matches replay.

### Runtime exports & wave bounds (`abi.rs`)

- **Branch & wave ABI**: `rt_branch_enter`, `rt_branch_ended_value`,
  `rt_branch_restore_{slot,items,pass,deadlines,done}`,
  `rt_branch_capture_{slot,items,end}`, `rt_branch_end`,
  `rt_branch_leave`, `rt_checkpoint`, `rt_ahead_fork_enter`,
  `rt_ahead_clear`, `rt_buffer_{alloc,free}` (plus
  `rt_wave_{enter,capture_end,end,leave,ahead_clear,defer_error}` for
  no-plug builds).
- **Wave bounds (S7)**: `started_by_ticket` provides `O(1)` ticket
  lookup (eliminating `O(N^2)` scans of `runtime.tickets`); wave probing
  exits early when `runtime.tickets.len() >= MAX_WAVE_TICKETS` (`512`)
  or when `<= 1` branch has pending calls for
  `CONSECUTIVE_SINGLE_BRANCH_LIMIT` (`2`) consecutive waves, and
  `rt_ahead_fork_enter` + `rt_ahead_clear(mode, suspend)` scope wave
  entries by fork epoch so nested parallel loops stay flat at `1.50 MB`.

### Hook & Durable plug (`hook.rs`, `runtara-plug-durable`)

- `Hook` provides `put_pair(&mut self, key: &[u8], pair: &[u8])`,
  `get_pair(&mut self, key: &[u8], branch_path: &[u32]) -> Option<Vec<u8>>`,
  and `checkpoint(&mut self) -> bool` (all with safe defaults).
- `Store` adds optional `get_prefix(&mut self, prefix: &[u8]) -> Option<Vec<(Vec<u8>, Vec<u8>)>>`
  and `put_batch(&mut self, entries: &[(&[u8], &[u8])])` (defaulting to
  `None` and sequential `put`).
- `Durable::get_pair` checks `tables::branch(branch)` -> `states.get(&pc)`
  for static `open_groups` plus the enclosing ancestor group chain
  (proper ancestors when `!is_each_item`; including `branch_meta.group`
  when `is_each_item`), calling `store.get` on each `group_key` over
  `branch_path ++ local_path` and returning `None` if any has a recorded
  outcome.
- `Durable::with_checkpoint_every(store, every)` (and
  `"checkpoint_every=<N>"` via `tables::carried()` in `runtara-rt-durable`)
  triggers `Hook::checkpoint()` every `N` completed ordered effect calls.

## Measured results & test coverage

- **`waves_measure`** (`cargo run --release -p runtara-compiler --example waves_measure`):
  - Two-branch dependent chains stay linear from `k = 100` to `k = 10,000`
    (`9.13 µs/call` at `k = 100`, `4.72 µs/call` at `k = 1,000`,
    `3.51 µs/call` at `k = 10,000`).
  - `LONG_BRANCH` at `N = 40,000` under `Durable` finishes to suspension
    in `276.65 ms`, `1.50 MB` linear memory, and `2` waves (`275.72 ms`,
    `1.50 MB`, `0` waves with `waves=false`).
  - Linked Wasm module sizes stay within `710.5–731.9 KB` (Plain) and
    `781.1–795.1 KB` (Durable).
- **`replay_measure`** (`cargo run --release -p runtara-compiler --example replay_measure`):
  - `NESTED` (outer `future` -> `loop` -> inner `future`s) at
    `N = 40,000` resumes in `18` `get`s, `~0.20 ms` (`0.23 ms` median),
    and `1.50 MB` linear memory (vs `320,017` `get`s, `1,240.95 ms`, and
    `1.50 MB` flat memory with `REPLAY_ONLY=1`).
  - 100k-call checkpoint benchmark (`checkpoint_every=1000`): `< 1%`
    live-run overhead (`1.50 MB` linear memory), `4` `get`s on crash at
    checkpoint boundary (`90,000`), and `1,003` `get`s at worst-case
    mid-interval (`89,999`).
- **Verification suites**:
  - `sm_verify_props.rs`: `lower_to_branches` + `verify_program` pass
    across the corpus, all recovery workflows, `effect_cases.txt`, and
    500 proptest-generated nested programs.
  - `s1_order_props.rs`: `compare` over `OrderTables` passes with 0
    ordering violations across recovery workflows and 200 fuzz programs.
  - `capture.rs`, `restore.rs` (2-level and 3-level nested `future`/`pmap`,
    cross-branch `DeferredError` + `raise-unread`, and nested/chunked
    fuzz), `recovery.rs` (`01..07` plus `08_nested_branches.rt` and
    `09_pmap_fanout_10.rt`, crashing after every call and every pair
    `put`), `effect_cases.rs`, and `proofs/event-horizon/` (`lake build`).

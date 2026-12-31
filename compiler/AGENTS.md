# Runtara Compiler Agent Guide

This file is the shared source of truth for coding assistants working in this
repository. When documentation and the code disagree, the code is what exists;
update the documentation in the same change.

## Layout

- A Cargo workspace. Every directory under `crates/` is a member.
- `crates/repo-checks` holds no product code. Its tests check the
  conventions below that can be checked mechanically.
- `crates/runtara-lisp-rt` is the runtime: values, one function per
  operator (`ops.rs`), JSON, handle scopes, the hook trait (`hook.rs`:
  `before_effect`, `after_effect`, `group_enter`, `group_exit`, `fail`,
  `checkpoint`, `put_pair`, `get_pair`), and the functions a wasm runtime
  module exports (`abi.rs`), the plug slot, the site, group, fail and
  branch tables (`tables.rs`: `Tables::to_json()` for the public schema
  and `Tables::to_runtime_json()` with `seqRank`, `passModes`, and
  `branches` for the runtime), the required-input check, and the encoding
  of the values a snapshot holds (`snapshot.rs`): the exact encoding, with
  a deferred error (`Deferred.id`) carried once, ancestor references
  encoded as `{"~d": "<id>"}`, per-branch `"raised"` union via
  `apply_raised`, and NaN and the infinities refused rather than written as
  `null`. It reads no clock, no random source and no environment, and must
  stay so: the plain runtime module has no imports, and a plug's are its
  own crate's.
- `crates/runtara-rt-plain` is that runtime as a wasm module with no plug.
  Its tests build it for `wasm32-unknown-unknown` and run it in wasmtime, so
  `cargo test` needs that target installed (`rust-toolchain.toml` names it).
- `runtara-durable-keys` (`https://github.com/runtarahq/runtara-durable-keys`)
  is the one implementation of durability keys: the grammar, the record kinds,
  keys built from a place and the tables (including `pair_key` for uniform
  kind-`c` branch pairs `_c`, `x_c`, `each~i_c`), program-derived partial
  order (`compare`, `OrderTables`, `PassMode`), parsing and the prefix
  ranges, and the step ID rule (`[a-z0-9-]`, 1 to 64 characters) with its
  normalization. It has no dependencies: this workspace, Runtara's store
  and server all use it as it is. No other code joins or splits a key.
- `crates/runtara-plug-durable` is the durable plug, a `Hook` over a store
  (`Store::get`, `Store::put`, and optional `Store::get_prefix` and
  `Store::put_batch`). It keeps each branch pair under kind `c` (`_c`,
  `x_c`, `each~i_c`) via `put_pair`/`get_pair`, checks static
  `open_groups` and ancestor group staleness, and optionally triggers
  periodic checkpoints via `Hook::checkpoint` (`with_checkpoint_every`).
  `crates/runtara-rt-durable` is the runtime with that plug as a wasm
  module; its store is two imports (and supports `"checkpoint_every=<N>"`
  via `tables::carried()`).
- `crates/runtara-lisp-forms` holds the general kernel (`GExpr`), which is
  all the compiler compiles, and the lowering of a workflow into it
  (`lower.rs`). `forms.rs` is the way in for an embedder's forms: calls that
  are more than one call of an effect. No such form lives outside tests and
  examples; `crates/runtara-test-host/src/forms.rs` has the ones the effect
  cases use.
- **The language knows no effect by name.** A call `(ns/member ...)` is
  one kind of node, and what it means is the embedder's declaration. Do not
  add a form, a node, a parse function or a validation rule for one
  effect, and do not name one outside tests and examples. `try` and `fail`
  are the language's; `runtara.core` is an embedder's namespace.
- `crates/runtara-test-host` is the fake host: it runs a compiled workflow
  in wasmtime with scripted effects and an in-memory store.
- `crates/runtara-lisp-run` is a binary for working on the language itself:
  it compiles a workflow or a pure expression with the plain runtime module
  and no effects declared, and runs it in wasmtime
  (`cargo run -p runtara-lisp-run -- -e '(+ 1 (:a data))' --data '{"a": 41}'`,
  or a `.rt` file in place of `-e`). It builds the runtime module from the
  checkout on each run. `examples/plain/*.rt` are workflows it runs: each
  calls no effect, and its header gives the command and the result.
  `examples/plain/cases.json` holds inputs and results for each, and the
  crate's test runs them: a new example comes with its cases there.
- `examples/embedder` is an embedder as a project of its own, outside the
  workspace, with its own lock file. `docs/embedding.md` is the interface
  it uses; change the two together. A test in `repo-checks` builds and runs
  it.
- `crates/runtara-compiler` is the compiler. `workflow.rs` compiles a
  workflow and describes the module; `settle.rs` binds every effect that is
  an argument, and the arguments before it, in a `let`, so that nothing is
  held on the stack of handles while an effect runs or suspends; `sm.rs`
  lowers each branch (`run`, each `Parallel` body, each overlapping `Each`
  body) in a single pass into a verified, stackless, coarse-grained
  state-machine IR (`CompiledBranch`, `Block`, `PureOp`, `Term`), computes
  slot and buffer liveness, lowers effectful `:keys` defaults into
  explicit blocks, and validates all invariants via `verify_program`;
  `emit_pure.rs` emits pure sub-expressions, patterns, literals, collection
  forms, pure loops, `try`, and `fail`; `emit_sm.rs` emits each
  `CompiledBranch` once as a single `br_table` Wasm function shared by wave
  lookahead (`mode = 1`) and ordered execution (`mode = 0`); when a
  sequential `Each` step's return value is provably discarded
  (`Group::result_used == false`), `sm.rs` elides its `EachResults` buffer
  so snapshots remain O(1), and `narrow_live_fields` automatically hoists
  1–4 hop static keyword projections (`(:id (:customer x))`,
  `(get-in x [:customer :id])`) off effect results and pure map bindings so
  unused fields are omitted from snapshots. `horizon.rs` runs Event-Horizon
  and snapshot diagnostics (`W101`, `W103`, `W104`, `W106`, `W108`, `W109`)
  and builds `HorizonPlan` (including `SnapshotBudget`) directly over the
  verified `CompiledProgram` IR without a Wasm runtime module; `upgrade.rs` diffs two `Description`s, `Tables`, or
  workflow sources (`diff_descriptions`, `diff_tables`, `diff_workflows`)
  against durability key templates, provenance, `OrderTables`, and
  `Description::build`. The description gives each site its live map
  (`Description::live`), and
  gives each branch a map from capturable `pc` to its live values
  (`Description::branches`). Under a plug, at a suspension (or when
  `Hook::checkpoint` triggers in ordered execution), each open branch takes
  its live slots, active sequential `Each` buffers, local path, and
  deadlines (`rt_branch_capture_end`), writes its durable pair under kind
  `c` (`_c`, `x_c`, `each~i_c`) via `Hook::put_pair` (with ended child
  pairs buffered on the parent and flushed when a sibling suspends), and
  keeps the root `_c` capture for `rt_snapshot_taken`. On resume, each
  branch asks `Hook::get_pair` (`rt_branch_enter`), verifies
  `Description::build` (the emitted code and constants,
  `Tables::to_runtime_json()`, `live`, and `branches`, where `fingerprint`
  is the inputs; a source laid out otherwise has the same build) and
  static `open_groups` staleness, restores its live state, and jumps
  directly to `pc` via `br_table` (`docs/restore-plan.md`); an ended
  child branch returns its value without re-running, and a missing,
  refused, wrong-build, or stale pair starts that branch at `pc = 0` to
  replay its records. Cross-branch `DeferredError`s share one `Deferred.id`
  via ancestor `{"~d": "<id>"}` references and per-branch `"raised"` union.
  Wave lookahead (`mode = 1`) runs the same `CompiledBranch` Wasm functions
  using in-memory `wave_pairs`, O(1) `started_by_ticket` lookups, and
  bounded early wave exit (`MAX_WAVE_TICKETS`,
  `CONSECUTIVE_SINGLE_BRANCH_LIMIT`). `tests/capture.rs` checks what is
  taken; `tests/restore.rs` checks a restored run against a replay across
  nesting depths and cross-branch deferred errors, with a fuzz;
  `tests/recovery.rs` runs the workflows in `tests/recovery/` through a
  crash at each call and at each pair `put`; `tests/sm_verify_props.rs`
  and `tests/s1_order_props.rs` check state-machine verification and S1
  key ordering; and `proofs/event-horizon/` holds the Lean 4 specification
  and proofs. `pure.rs` compiles pure expressions (`PureExprIr`) on their
  own (sharing `emit_pure.rs`); `link.rs` makes one module of a runtime
  module and emitted functions, and joins the two where one gives what the
  other would import (an effect the runtime module answers, a runtime
  module's own entry) and where the runtime module is to call an import it
  was not built with (a function an effect's call is handed, by its place
  in the function table). An effect's declaration says which
  (`EffectImports`); no effect is named for it. `docs/linking.md` has the
  linking method and its measurements; the examples `linking_measure` and
  `pure_measure` (`cargo run --release -p runtara-compiler --example ...`)
  repeat the measurements. `docs/replay.md` has what a resume costs under
  the durable plug as a run's history grows (`replay_measure`) and what
  wave lookahead costs (`waves_measure`).
- `crates/runtara-compiler/tests/language_cases.rs` runs every row of
  `cases.tsv` and of `cases_with_input.tsv` through compiled wasm. That is
  the one place a pure expression is evaluated: there is no interpreter, and
  nothing in `runtara-lisp` or `runtara-lisp-analysis` evaluates. Validation
  folds a constant of scalars and no more.
- `crates/runtara-lisp/tests/language_cases/effect_cases.txt` holds the
  effect cases; its header gives the format.
  `crates/runtara-compiler/tests/effect_cases.rs` runs each with no plug,
  with the durable plug, and replayed, over the fake host (`runtara-test-host`).
- A new operator is a variant in `PureExprOp` (`runtara-lisp`), a line in
  `for_each_operator!` and a function in `ops.rs` (`runtara-lisp-rt`), and
  rows in `cases.tsv`.
- A vector, a map and a set share what they hold with their copies
  (`RVector`, `RMap` and `RSet` in `value.rs`). An operator may change one
  it was given only through its own methods, which keep every other value
  that shares with it as it was.
- `crates/runtara-lisp` is the language: lexer, parser, surface tree,
  kernel, the pure IR the compiler compiles, and the effect
  declaration type. It was derived from Runtara's `crates/runtara-dsl`.
- `crates/runtara-lisp/tests/language_cases/cases.tsv` is the language's
  specification for pure expressions, all against one input;
  `cases_with_input.tsv` beside it holds the cases that need an input of
  their own. After a deliberate change of behaviour,
  `UPDATE_LANGUAGE_CASES=1 cargo test -p runtara-compiler --test
  language_cases` rewrites the changed results; review the diff.
- `crates/runtara-lisp-analysis` is what an editor and an embedder need
  beyond the language: the formatter, comments as notes, splice, validation
  against effect declarations (including fuzzy `didYouMean` suggestions in
  `suggest.rs`, cross-step occurrence/refinement typing over
  `EffectSignature::output` and `:inputs`/`:outputs` schemas in `types.rs`,
  and opt-in Event-Horizon/snapshot lints in `horizon_lints.rs`), data flow,
  lints and the reference text.
  It checks what is the language's. A setting of the embedder's, in the
  header or in a call's options, is the embedder's to check. Its
  `parse_workflow` attaches comments as notes; `runtara-lisp`'s does not.
- The test corpus is `crates/runtara-lisp/tests/corpus/*.rt`.
- The source the language is drawn from is the sibling checkout `../runtara`.
  Do not change it from a session in this repository unless asked.

## Checks

Run all of them before saying a change is done. CI runs the same commands.

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
```

## Conventions

- Rust edition 2024, on the toolchain pinned in `rust-toolchain.toml`. Its
  channel matches Runtara's; change both together.
- Licence `AGPL-3.0-or-later`. Every Rust source file starts with these two
  lines, with the year the file was written:

  ```rust
  // Copyright (C) 2026 SyncMyOrders Sp. z o.o.
  // SPDX-License-Identifier: AGPL-3.0-or-later
  ```

- A crate takes `edition`, `rust-version`, `version` and `license` from the
  workspace (`edition.workspace = true`, and so on).
- Describe the language in its own terms: Runtara Lisp, `.rt` files,
  `runtara.*` namespaces. Do not describe it by comparison with another
  language or its libraries.
- Examples are generic. No vendor or product names.
- No committed generated bindings. No external build tools beyond Cargo.
- The compiler stays pure Rust with no subprocesses: it runs in a sandbox.
- No WIT lives here. Runtara keeps all of it.
- A new or changed pure function or form comes with its rows in
  `cases.tsv`; a new or changed effectful form, with its effect cases.
- Make the smallest correct change. Do not claim a check that was not run.
- Commit, tag or push only when asked. Commit messages carry no tool
  attribution lines.

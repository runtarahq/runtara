# Workflow Upgrade Scenarios Demo

A standalone Cargo workspace demonstrating in-flight workflow upgrades (`v1.rt` → `v2.rt`) over a shared durable store, a host-signaled shadow-replay plug, and a mock effects provider.

Like [`examples/embedder`](../embedder), this workspace lives outside the repository root workspace with its own `Cargo.toml` and `Cargo.lock`.

## Architecture

- [`runtime-module/src/lib.rs`](runtime-module/src/lib.rs) (`upgrade-runtime-module`, `wasm32-unknown-unknown`): wraps `runtara_plug_durable::Durable` in `ShadowableDurable`. In live mode (`host.shadow() == 0`) it records and replays outcomes normally; in shadow mode (`host.shadow() != 0`) it replays recorded steps from a read-only snapshot, lets parkable waits (`runtara.core/delay`, `runtara.core/wait-for-signal`) report their wake set, and aborts uncatchably (run status `3`) with `SHADOW_UNRECORDED_EFFECT` (carrying `stepId`, `groupKey`, `effect`, `resultUsed`, `caught`) on any unrecorded side effect.
- [`host/src/main.rs`](host/src/main.rs) (`upgrade-scenarios-host`): provides mock effects (`store`, `billing`, `mail`, `crm`, `support`, `shipping`, `runtara.core`), a shadow upgrade checker (`Pass`, `WarnWakeChanged`, `WarnOrphanedEffects`, `Decision`, `Refused`), and decision appliers (`skip`, `map`, `run`).
- [`cases/`](cases/): 12 real Runtara Lisp `v1.rt` / `v2.rt` workflow pairs.

## Scenarios Covered

| Case | Change in `v2.rt` | Shadow Verdict | Verified Behaviour |
|---|---|---|---|
| `01_post_wait_change` | Post-wait steps edited & extended | **PASS** | Pre-wait replays untouched; wake executes v2 post-wait steps |
| `02_finished_step_inputs_and_pure_edit` | Finished step inputs changed + new pure `let` before wait | **PASS** | Two-pass step IDs stay stable; finished email is not resent |
| `03_parallel_reordered_in_loop` | `future` branches swapped inside `mapv` | **PASS** | Branch-less parallel keys (`rows~0.a`, `rows~0.b`) replay cleanly |
| `04a_new_pure_branch_matching_arm` | New pure `if` (`fraud?`) before wait; matching arm | **PASS** | Replays matching arm and parks on the same wake |
| `04b_pure_branch_flipped_orphaned_effect` | Pure threshold flips arm, skipping v1 `add-vip-tag` | **WARN** | Parks on same wake and reports orphaned v1 side-effect key |
| `05_new_side_effect_unused_result` | New `crm/notify-sales` bound to `_` (`resultUsed: false`) | **DECISION** | Demonstrates both `skip` (v1 `Skipped` record → PASS, never called) and `run` |
| `06_new_side_effect_used_result` | New `support/create-ticket` read post-wait (`resultUsed: true`) | **DECISION** | `skip` forbidden; resolves via `run` and passes `ticketId` post-wait |
| `07_step_renamed_map_record` | `send-welcome` renamed to `welcome-email` (same `mail/send`) | **DECISION** | Detects matching provenance candidate; `map` moves record → PASS, zero resends |
| `08_capability_changed_same_id` | Same `:id` switched `billing/charge` → `billing/charge-full` inside `try` | **REFUSED** | Status `3` `RECORD_PROVENANCE_MISMATCH` bypasses `try` |
| `09_legacy_or_corrupt_record` | Legacy v0 unversioned store record inside `try` | **REFUSED** | Status `3` `RECORD_FORMAT_INCOMPATIBLE` bypasses `try` |
| `10_different_wake_point` | New `wf/wait-for-signal` inserted before `wf/delay` | **WARN** | Suspends cleanly on a different wake set |
| `11_in_progress_step_and_required_input` | Untaken branch effect added before in-progress multi-effect step + newly required `region` input | **PASS** | Per-group `_e0`/`_e1` ordinals + `before_effect` before `required::check` replay cleanly |

## Running

From `examples/upgrade-scenarios`:

```sh
cd examples/upgrade-scenarios
cargo build --locked -p upgrade-runtime-module --target wasm32-unknown-unknown --profile wasm-release
cargo run --locked -p upgrade-scenarios-host -- target/wasm32-unknown-unknown/wasm-release/upgrade_runtime_module.wasm
```

Pass an optional substring filter to run a single scenario (for example `05` or `07`):

```sh
cargo run --locked -p upgrade-scenarios-host -- target/wasm32-unknown-unknown/wasm-release/upgrade_runtime_module.wasm 07
```

Verified automatically by `cargo test -p repo-checks --test example_upgrades` from the repository root.

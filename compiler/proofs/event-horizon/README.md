# Event Horizon — Lean 4 Model

A standalone, zero-dependency Lean 4 model of the **Event Horizon** design
([docs/event-horizon.md](../../docs/event-horizon.md)), built to verify the
core durability invariants before implementing them in `runtara-compiler` and
`runtara-plug-durable`.

No Mathlib or Aeneas is required; `lake build` compiles the entire model in a
few seconds with zero `sorry` and Lean's standard axioms only.

## Building

```sh
cd proofs/event-horizon
lake build
```

## Modules

| File | Contents |
|---|---|
| `EventHorizon/Syntax.lean` | Minimal deterministic fork-join calculus (`val`, `var`, `op`, `letIn`, `ite`, `effect`, `group`, `loop`, `tryCatch`, `fail`, nested `par`) and static ordering `Tables`. |
| `EventHorizon/Keys.lean` | Hierarchical `PathFrame` (`step`, `pass`, `branch`), `RecordKind` (`pair`, `effect`, `outcome`), `compareKey`, plus extended Runtara key ordering (`PassMode`: `sequential`/`concurrent`/`chunked`, unified `seqRank`, `each~i_c` mapping-item pair laws). |
| `EventHorizon/Machine.lean` | Sequential CEK branch machine (`pureStep`), open group path tracking (`openGroupPaths`), pure reference semantics (`RefRun`), determinism (`RefRun.det`), and group framing (`RefRun.frameGroup`). |
| `EventHorizon/Store.lean` | Write-once durable history (`effects`, `outcomes`), optional build-pinned branch pairs (`pairs`), staleness (`isStale`), pruning operations, and history monotonicity (`HistLe`, `SameHist`). |
| `EventHorizon/Eval.lean` | Classic top-down replay (`ReplayRun`), zero-write cached replay/prefix (`CachedRun`, `CachedPrefix`), recursive Event Horizon restore (`HorizonRun` / `HorizonCfgRun`), pair validity (`PairValid`, `HorizonSound`), partial live execution (`LivePrefix`), and oracle consistency (`StoreOracleOk`). |
| `EventHorizon/Theorems.lean` | Core Event Horizon soundness and equivalence proofs (Restore ≡ Replay ≡ Reference, record-before-pair, branch independence, pruning, deferred errors). |
| `EventHorizon/Deferred.lean` | Cross-branch shared `DeferredError.raised` + `raise-unread` (Spike S3): counterexample showing naive pairs break `raise-unread`, monotone join-semilattice `RaisedSet`, and arbitrary-depth equivalence + branch independence when branch pairs carry `raised`. |
| `EventHorizon/Waves.lean` | Speculative parallel waves (Spike S4): `WaveStore`, `WaveSound`, multi-wave lookahead steps (`WaveStep`, `WaveTrace`, `WaveTraceSpec`), ticket-assisted ordered commit (`WaveCommitRun`), crash safety, and pair promotion. |
| `EventHorizon/StateMachine.lean` | Flat branch state-machine IR (`SMInstr`, `CompiledBranch`), append-only compiler (`compileExpr`), total computable static verifier (`verifyBranch`), serializable AST-free runtime state (`SMState`), and compiled Event Horizon execution (`SMHorizonRun`, `SMCfgRun`). |
| `EventHorizon/Refinement.lean` | Full compiler refinement: `CompilesTo`, `SimKont`, `SimCfg`, `SimStore`, exact staleness agreement, forward simulation (`horizon_to_sm` / `horizonCfg_to_smCfg`), compiled determinism (`smHorizon_det` / `smCfg_det`), direct termination-preserving refinement, and end-to-end equivalence (`compiled_horizon_equiv_replay_and_ref`). |
| `EventHorizon/StacklessCFG.lean` | Option 2 stackless coarse-grained `StacklessBranch` CFG (zero dynamic `SMFrame` stack; static `openGroups`, `deadlineDepth`, `errPc`, and `liveIn` per `StateId`), total computable `verifyStacklessCFG`, O(1) `br_table` resume safety, exact static staleness agreement, and clean return discipline. |

## Verified Theorems

| Property | Theorems |
|---|---|
| **Key partial order (Spike S1)** | `compareKey_self`, `compareKey_flip`, `compareKey_before_irrefl`, `compareKey_before_asymm`, `compareKey_before_trans`, `comparePath_ancestor_iff`, `compareKey_diff_branch_concurrent`, `compareKey_earlier_pass_before`, `pair_key_disjoint`, `comparePass_flip`, `comparePass_before_trans`, `comparePass_chunked_laws`, `compareRank_before_trans`, `parallel_seq_forms_order`, `each_item_pair_laws`. |
| **Restore ≡ Replay** (exact `Outcome`, external-call `Trace`, and resulting `Store`, at arbitrary `par` nesting depth) | `horizon_to_replay`, `replay_to_horizon`, `horizon_eq_replay_results`, `horizon_det`. |
| **Replay ≡ Reference & Restore ≡ Reference** | `replayN_to_ref`, `horizon_to_ref`. |
| **Record-before-pair & crash-recovery closure** | `replay_implies_cachedRun`, `livePrefix_implies_cachedPrefix`, `putPair_ended_sound`, `putPair_paused_sound`, `putPair_otherBuild_sound`, `HorizonSound.dropPair`, `HorizonSound.putEffect`, `HorizonSound.putOutcome`. |
| **No inner overwrite of enclosing open groups** | `ReplayRun.preserves_short_outcomes`. |
| **Branch independence (no domino effect)** | `branch_independence_drop`. |
| **Safe pruning behind the horizon** | `horizon_prune_effect`, `pruning_behind_ended_branch`. |
| **Deferred errors raised once & cross-branch `raise-unread` (Spike S3)** | `deferred_error_caught_once`, `naive_eh_breaks_raiseUnread`, `eh_raised_tree_equiv_replay`, `eh_raised_branch_drop_independent`. |
| **Speculative waves & bounded wave exit (Spikes S4 & S7)** | `WaveSound.init`, `WaveSound.resolveTicket`, `waveStep_preserves_waveSound`, `waveTrace_preserves_waveSound`, `waveTraceSpec_preserves_invariants`, `wave_promote_pair_preserves_durable_sound`, `wave_early_stop_sound`. |
| **Mid-wave crash safety & ordered commit ≡ Replay** | `WaveSound.crash`, `wave_effective_eq_durable_outcome`, `waveCommit_no_duplicate_host_call`, `waveCommit_to_replay_store`, `WaveCommitRun.histLe`. |
| **Branch state-machine IR verification** | `emitExpr_extends_and_lt`, `emitExpr_verify`, `compileExpr_verified`. |
| **Compiled state-machine refinement (`SMCfgRun` / `SMHorizonRun` ⊑ `HorizonCfgRun` / `HorizonRun`)** | `SimCfg.staleness_eq`, `SimStore.putPair_paused`, `SimStore.putPair_ended`, `SimStore.dropPair`, `horizon_to_sm`, `horizonCfg_to_smCfg`, `smHorizon_det`, `smCfg_det`, `smHorizon_refines_horizon_direct`, `smCfg_refines_horizonCfg_direct`, `sm_refines_horizon`, `smCfg_refines_horizonCfg`, `compiled_horizon_equiv_replay_and_ref`. |
| **Stackless coarse-block CFG & static verifier (Option 2)** | `verifyStacklessCFG_entry_ok`, `verifyStacklessCFG_o1_resume_ok`, `verifyStacklessCFG_staleness_exact`, `verifyStacklessCFG_return_clean`, `verifyStacklessCFG_enterGroup_body`, `verifyStacklessCFG_exitGroupOk`, `verifyStacklessCFG_enterDeadline`, `verifyStacklessCFG_leaveDeadlineOk`, `verifyStacklessCFG_errPc`. |

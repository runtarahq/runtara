-- Copyright (C) 2026 SyncMyOrders Sp. z o.o.
-- SPDX-License-Identifier: AGPL-3.0-or-later

import EventHorizon.StateMachine
import EventHorizon.Theorems

/-!
# Branch State-Machine Refinement Theorems

This module proves that the compiled flat state-machine IR (`StateMachine.lean`)
is an **exact bisimulation refinement** of `HorizonCfgRun` and `HorizonRun`
(with zero `sorry` and Lean 4 core axioms only):

1. **`CompilesTo`, `SimKont`, `SimCfg`, `SimStore`**:
   Relates every AST CEK configuration `cfg` to its compiled `SMState` (which
   contains zero `Expr` ASTs — only flat `StateId`s, values, paths, and frames),
   and relates durable stores `S` to compiled stores `SM`.
2. **Theorem R0 (`SimCfg.staleness_eq`)**:
   Open group paths and staleness checks agree identically between `Cfg` and
   compiled `SMState`.
3. **Theorem R1 (`horizonCfg_to_smCfg` & `horizon_to_sm`)**:
   Every source-level `HorizonCfgRun` / `HorizonRun` is faithfully executed by
   the compiled branch state machine `SMCfgRun` / `SMHorizonRun` with the
   **exact same `Outcome`, external-call `Trace`, and resulting durable history**.
4. **Theorem R2 (`smCfg_refines_horizonCfg` & `sm_refines_horizon`)**:
   Every execution of a compiled branch state machine `SMCfgRun` / `SMHorizonRun`
   refines `HorizonCfgRun` / `HorizonRun` with the **exact same `Outcome`,
   external-call `Trace`, and resulting durable history**.
5. **Theorem R3 (`compiled_horizon_refines_replay` & `compiled_horizon_refines_ref`)**:
   End-to-end compiler correctness: executing a compiled workflow (`compileExpr e`)
   with direct O(1) `SMState` Event Horizon pairs matches `ReplayRun` (same
   `Outcome`, `Trace`, and history) and `RefRun` (same `Outcome`).
-/

namespace EventHorizon

/-! ### 1. Compilation Relation (`CompilesTo`) and Inversion Lemmas -/

/-- `CompilesTo bs e entry cont`: `bs` contains the compiled blocks produced by
    `emitExpr e cont bs₀` for some prefix `bs₀`, with entry state `entry`. -/
def CompilesTo (bs : List (SMInstr CompiledBranch)) (e : Expr) (entry cont : StateId) : Prop :=
  ∃ bs₀, (emitExpr e cont bs₀).1 = entry ∧ Extends (emitExpr e cont bs₀).2 bs

theorem CompilesTo.of_compileExpr (e : Expr) :
    CompilesTo (compileExpr e).blocks e (compileExpr e).entry 0 :=
  ⟨[.done], rfl, Extends.refl _⟩

theorem CompilesTo.inv_val {bs v pc cont} (h : CompilesTo bs (.val v) pc cont) :
    bs[pc]? = some (.pushVal v cont) := by
  rcases h with ⟨bs₀, hEnt, hExt⟩
  simp only [emitExpr] at hEnt hExt
  rw [← hEnt]
  exact hExt _ _ (addBlock_self _ _)

theorem CompilesTo.inv_var {bs x pc cont} (h : CompilesTo bs (.var x) pc cont) :
    bs[pc]? = some (.pushVar x cont) := by
  rcases h with ⟨bs₀, hEnt, hExt⟩
  simp only [emitExpr] at hEnt hExt
  rw [← hEnt]
  exact hExt _ _ (addBlock_self _ _)

theorem CompilesTo.inv_op {bs f a b pc cont} (h : CompilesTo bs (.op f a b) pc cont) :
    ∃ opId bId opLId,
      bs[opId]? = some (.applyOp f cont) ∧
      CompilesTo bs b bId opId ∧
      bs[opLId]? = some (.opLeft bId) ∧
      CompilesTo bs a pc opLId := by
  rcases h with ⟨bs₀, hEnt, hExt⟩
  simp only [emitExpr] at hEnt hExt
  let p1 := addBlock (.applyOp f cont) bs₀
  let p2 := emitExpr b p1.1 p1.2
  let p3 := addBlock (.opLeft p2.1) p2.2
  have h12 := (emitExpr_extends_and_lt b p1.1 p1.2).1
  have h23 := addBlock_extends (.opLeft p2.1) p2.2
  have h34 := (emitExpr_extends_and_lt a p3.1 p3.2).1
  refine ⟨p1.1, p2.1, p3.1, ?_, ?_, ?_, ?_⟩
  · exact hExt _ _ (h34 _ _ (h23 _ _ (h12 _ _ (addBlock_self _ _))))
  · exact ⟨p1.2, rfl, h23.trans (h34.trans hExt)⟩
  · exact hExt _ _ (h34 _ _ (addBlock_self _ _))
  · exact ⟨p3.2, hEnt, hExt⟩

theorem CompilesTo.inv_letIn {bs x rhs body pc cont} (h : CompilesTo bs (.letIn x rhs body) pc cont) :
    ∃ exitId bodyId enterId,
      bs[exitId]? = some (.exitLet cont) ∧
      CompilesTo bs body bodyId exitId ∧
      bs[enterId]? = some (.enterLet x bodyId) ∧
      CompilesTo bs rhs pc enterId := by
  rcases h with ⟨bs₀, hEnt, hExt⟩
  simp only [emitExpr] at hEnt hExt
  let p1 := addBlock (.exitLet cont) bs₀
  let p2 := emitExpr body p1.1 p1.2
  let p3 := addBlock (.enterLet x p2.1) p2.2
  have h12 := (emitExpr_extends_and_lt body p1.1 p1.2).1
  have h23 := addBlock_extends (.enterLet x p2.1) p2.2
  have h34 := (emitExpr_extends_and_lt rhs p3.1 p3.2).1
  refine ⟨p1.1, p2.1, p3.1, ?_, ?_, ?_, ?_⟩
  · exact hExt _ _ (h34 _ _ (h23 _ _ (h12 _ _ (addBlock_self _ _))))
  · exact ⟨p1.2, rfl, h23.trans (h34.trans hExt)⟩
  · exact hExt _ _ (h34 _ _ (addBlock_self _ _))
  · exact ⟨p3.2, hEnt, hExt⟩

theorem CompilesTo.inv_ite {bs c thn els pc cont} (h : CompilesTo bs (.ite c thn els) pc cont) :
    ∃ thnId elsId brId,
      CompilesTo bs thn thnId cont ∧
      CompilesTo bs els elsId cont ∧
      bs[brId]? = some (.branch thnId elsId) ∧
      CompilesTo bs c pc brId := by
  rcases h with ⟨bs₀, hEnt, hExt⟩
  simp only [emitExpr] at hEnt hExt
  let p1 := emitExpr thn cont bs₀
  let p2 := emitExpr els cont p1.2
  let p3 := addBlock (.branch p1.1 p2.1) p2.2
  have h12 := (emitExpr_extends_and_lt els cont p1.2).1
  have h23 := addBlock_extends (.branch p1.1 p2.1) p2.2
  have h34 := (emitExpr_extends_and_lt c p3.1 p3.2).1
  refine ⟨p1.1, p2.1, p3.1, ?_, ?_, ?_, ?_⟩
  · exact ⟨bs₀, rfl, h12.trans (h23.trans (h34.trans hExt))⟩
  · exact ⟨p1.2, rfl, h23.trans (h34.trans hExt)⟩
  · exact hExt _ _ (h34 _ _ (addBlock_self _ _))
  · exact ⟨p3.2, hEnt, hExt⟩

theorem CompilesTo.inv_effect {bs site arg pc cont} (h : CompilesTo bs (.effect site arg) pc cont) :
    ∃ effId,
      bs[effId]? = some (.callEffect site cont) ∧
      CompilesTo bs arg pc effId := by
  rcases h with ⟨bs₀, hEnt, hExt⟩
  simp only [emitExpr] at hEnt hExt
  let p1 := addBlock (.callEffect site cont) bs₀
  have h12 := (emitExpr_extends_and_lt arg p1.1 p1.2).1
  exact ⟨p1.1, hExt _ _ (h12 _ _ (addBlock_self _ _)), ⟨p1.2, hEnt, hExt⟩⟩

theorem CompilesTo.inv_group {bs step body pc cont} (h : CompilesTo bs (.group step body) pc cont) :
    ∃ exitId bodyId,
      bs[exitId]? = some .exitGroup ∧
      CompilesTo bs body bodyId exitId ∧
      bs[pc]? = some (.enterGroup step bodyId cont) := by
  rcases h with ⟨bs₀, hEnt, hExt⟩
  simp only [emitExpr] at hEnt hExt
  let p1 := addBlock .exitGroup bs₀
  let p2 := emitExpr body p1.1 p1.2
  have h12 := (emitExpr_extends_and_lt body p1.1 p1.2).1
  have h23 := addBlock_extends (.enterGroup step p2.1 cont) p2.2
  refine ⟨p1.1, p2.1, ?_, ?_, ?_⟩
  · exact hExt _ _ (h23 _ _ (h12 _ _ (addBlock_self _ _)))
  · exact ⟨p1.2, rfl, h23.trans hExt⟩
  · rw [← hEnt]; exact hExt _ _ (addBlock_self _ _)

theorem CompilesTo.inv_loop {bs x init cond step after pc cont}
    (h : CompilesTo bs (.loop x init cond step after) pc cont) :
    ∃ afterExitId afterId nextId stepId checkId condId initId,
      bs[afterExitId]? = some (.exitLet cont) ∧
      CompilesTo bs after afterId afterExitId ∧
      bs[nextId]? = some (.loopNext x) ∧
      CompilesTo bs step stepId nextId ∧
      bs[checkId]? = some (.loopCheck x stepId afterId) ∧
      CompilesTo bs cond condId checkId ∧
      bs[initId]? = some (.loopInit x condId) ∧
      CompilesTo bs init pc initId := by
  rcases h with ⟨bs₀, hEnt, hExt⟩
  simp only [emitExpr] at hEnt hExt
  let p1 := addBlock (.exitLet cont) bs₀
  let p2 := emitExpr after p1.1 p1.2
  let p3 := addBlock (.loopNext x) p2.2
  let p4 := emitExpr step p3.1 p3.2
  let p5 := addBlock (.loopCheck x p4.1 p2.1) p4.2
  let p6 := emitExpr cond p5.1 p5.2
  let p7 := addBlock (.loopInit x p6.1) p6.2
  have h12 := (emitExpr_extends_and_lt after p1.1 p1.2).1
  have h23 := addBlock_extends (.loopNext x) p2.2
  have h34 := (emitExpr_extends_and_lt step p3.1 p3.2).1
  have h45 := addBlock_extends (.loopCheck x p4.1 p2.1) p4.2
  have h56 := (emitExpr_extends_and_lt cond p5.1 p5.2).1
  have h67 := addBlock_extends (.loopInit x p6.1) p6.2
  have h78 := (emitExpr_extends_and_lt init p7.1 p7.2).1
  have h2_end : Extends p2.2 bs := h23.trans (h34.trans (h45.trans (h56.trans (h67.trans (h78.trans hExt)))))
  have h4_end : Extends p4.2 bs := h45.trans (h56.trans (h67.trans (h78.trans hExt)))
  have h6_end : Extends p6.2 bs := h67.trans (h78.trans hExt)
  refine ⟨p1.1, p2.1, p3.1, p4.1, p5.1, p6.1, p7.1, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
  · exact h2_end _ _ (h12 _ _ (addBlock_self _ _))
  · exact ⟨p1.2, rfl, h2_end⟩
  · exact h4_end _ _ (h34 _ _ (addBlock_self _ _))
  · exact ⟨p3.2, rfl, h4_end⟩
  · exact h6_end _ _ (h56 _ _ (addBlock_self _ _))
  · exact ⟨p5.2, rfl, h6_end⟩
  · exact hExt _ _ (h78 _ _ (addBlock_self _ _))
  · exact ⟨p7.2, hEnt, hExt⟩

theorem CompilesTo.inv_tryCatch {bs body errVar handler pc cont}
    (h : CompilesTo bs (.tryCatch body errVar handler) pc cont) :
    ∃ hExitId hId tryExitId bodyId,
      bs[hExitId]? = some (.exitLet cont) ∧
      CompilesTo bs handler hId hExitId ∧
      bs[tryExitId]? = some (.exitTry cont) ∧
      CompilesTo bs body bodyId tryExitId ∧
      bs[pc]? = some (.enterTry errVar hId bodyId) := by
  rcases h with ⟨bs₀, hEnt, hExt⟩
  simp only [emitExpr] at hEnt hExt
  let p1 := addBlock (.exitLet cont) bs₀
  let p2 := emitExpr handler p1.1 p1.2
  let p3 := addBlock (.exitTry cont) p2.2
  let p4 := emitExpr body p3.1 p3.2
  have h12 := (emitExpr_extends_and_lt handler p1.1 p1.2).1
  have h23 := addBlock_extends (.exitTry cont) p2.2
  have h34 := (emitExpr_extends_and_lt body p3.1 p3.2).1
  have h45 := addBlock_extends (.enterTry errVar p2.1 p4.1) p4.2
  have h2_end : Extends p2.2 bs := h23.trans (h34.trans (h45.trans hExt))
  have h4_end : Extends p4.2 bs := h45.trans hExt
  refine ⟨p1.1, p2.1, p3.1, p4.1, ?_, ?_, ?_, ?_, ?_⟩
  · exact h2_end _ _ (h12 _ _ (addBlock_self _ _))
  · exact ⟨p1.2, rfl, h2_end⟩
  · exact h4_end _ _ (h34 _ _ (addBlock_self _ _))
  · exact ⟨p3.2, rfl, h4_end⟩
  · rw [← hEnt]; exact hExt _ _ (addBlock_self _ _)

theorem CompilesTo.inv_fail {bs errId pc cont} (h : CompilesTo bs (.fail errId) pc cont) :
    bs[pc]? = some (.raiseFail errId) := by
  rcases h with ⟨bs₀, hEnt, hExt⟩
  simp only [emitExpr] at hEnt hExt
  rw [← hEnt]
  exact hExt _ _ (addBlock_self _ _)

theorem CompilesTo.inv_par {bs step left right pc cont}
    (h : CompilesTo bs (.par step left right) pc cont) :
    bs[pc]? = some (.forkPar step (compileExpr left) (compileExpr right) cont) := by
  rcases h with ⟨bs₀, hEnt, hExt⟩
  simp only [emitExpr, compileExpr] at hEnt hExt ⊢
  rw [← hEnt]
  exact hExt _ _ (addBlock_self _ _)

/-! ### 2. Continuation, Configuration, and Store Simulation Relations -/

/-- Structural simulation between a CEK continuation `k` and a compiled state
    machine's return `pc`, environment `env`, and frame stack `fs`. -/
inductive SimKont (bs : List (SMInstr CompiledBranch)) :
    Kont → StateId → Env → List SMFrame → Prop where
  | nil {pc : StateId} {env : Env} :
      bs[pc]? = some .done →
      SimKont bs [] pc env []
  | letScope {k : Kont} {pc next : StateId} {env savedEnv : Env} {fs : List SMFrame} :
      bs[pc]? = some (.exitLet next) →
      SimKont bs k next savedEnv fs →
      SimKont bs k pc env (.letScope savedEnv :: fs)
  | opL {f : Op} {rhs : Expr} {env : Env} {k : Kont} {pc rhsId opId next : StateId}
        {fs : List SMFrame} :
      bs[pc]? = some (.opLeft rhsId) →
      CompilesTo bs rhs rhsId opId →
      bs[opId]? = some (.applyOp f next) →
      SimKont bs k next env fs →
      SimKont bs (.opL f rhs env :: k) pc env fs
  | opR {f : Op} {vL : Val} {env : Env} {k : Kont} {pc next : StateId} {fs : List SMFrame} :
      bs[pc]? = some (.applyOp f next) →
      SimKont bs k next env fs →
      SimKont bs (.opR f vL :: k) pc env (.opR vL :: fs)
  | letBody {x : Var} {body : Expr} {env : Env} {k : Kont} {pc bodyId exitId next : StateId}
            {fs : List SMFrame} :
      bs[pc]? = some (.enterLet x bodyId) →
      CompilesTo bs body bodyId exitId →
      bs[exitId]? = some (.exitLet next) →
      SimKont bs k next env fs →
      SimKont bs (.letBody x body env :: k) pc env fs
  | iteBody {thn els : Expr} {env : Env} {k : Kont} {pc thnId elsId next : StateId}
            {fs : List SMFrame} :
      bs[pc]? = some (.branch thnId elsId) →
      CompilesTo bs thn thnId next →
      CompilesTo bs els elsId next →
      SimKont bs k next env fs →
      SimKont bs (.iteBody thn els env :: k) pc env fs
  | effArg {site : SiteId} {env : Env} {k : Kont} {pc next : StateId} {fs : List SMFrame} :
      bs[pc]? = some (.callEffect site next) →
      SimKont bs k next env fs →
      SimKont bs (.effArg site :: k) pc env fs
  | groupEnd {step : StepId} {outerRp : Path} {env : Env} {k : Kont}
             {pc next : StateId} {fs : List SMFrame} :
      bs[pc]? = some .exitGroup →
      SimKont bs k next env fs →
      SimKont bs (.groupEnd step outerRp :: k) pc env (.group step outerRp next :: fs)
  | loopInit {x : Var} {cond step after : Expr} {env : Env} {k : Kont}
             {pc condId checkId stepId nextId afterId afterExitId next : StateId}
             {fs : List SMFrame} :
      bs[pc]? = some (.loopInit x condId) →
      CompilesTo bs cond condId checkId →
      bs[checkId]? = some (.loopCheck x stepId afterId) →
      CompilesTo bs step stepId nextId →
      bs[nextId]? = some (.loopNext x) →
      CompilesTo bs after afterId afterExitId →
      bs[afterExitId]? = some (.exitLet next) →
      SimKont bs k next env fs →
      SimKont bs (.loopInit x cond step after env :: k) pc env fs
  | loopCond {x : Var} {v : Val} {pass : Nat} {cond step after : Expr}
             {envCurr savedEnv : Env} {outerRp : Path} {k : Kont}
             {pc condId stepId nextId afterId afterExitId next : StateId}
             {fs : List SMFrame} :
      bs[pc]? = some (.loopCheck x stepId afterId) →
      CompilesTo bs cond condId pc →
      CompilesTo bs step stepId nextId →
      bs[nextId]? = some (.loopNext x) →
      CompilesTo bs after afterId afterExitId →
      bs[afterExitId]? = some (.exitLet next) →
      SimKont bs k next savedEnv fs →
      SimKont bs (.loopCond x v pass cond step after savedEnv outerRp :: k) pc envCurr
        (.loopCond x v pass condId savedEnv outerRp :: fs)
  | loopStep {x : Var} {pass : Nat} {cond step after : Expr}
             {envCurr savedEnv : Env} {outerRp : Path} {k : Kont}
             {pc condId checkId stepId afterId afterExitId next : StateId}
             {fs : List SMFrame} :
      bs[pc]? = some (.loopNext x) →
      CompilesTo bs cond condId checkId →
      bs[checkId]? = some (.loopCheck x stepId afterId) →
      CompilesTo bs step stepId pc →
      CompilesTo bs after afterId afterExitId →
      bs[afterExitId]? = some (.exitLet next) →
      SimKont bs k next savedEnv fs →
      SimKont bs (.loopStep x pass cond step after savedEnv outerRp :: k) pc envCurr
        (.loopStep x pass condId savedEnv outerRp :: fs)
  | tryBody {errVar : Var} {handler : Expr} {envCurr savedEnv : Env} {k : Kont}
            {pc hId hExitId next : StateId} {fs : List SMFrame} :
      bs[pc]? = some (.exitTry next) →
      CompilesTo bs handler hId hExitId →
      bs[hExitId]? = some (.exitLet next) →
      SimKont bs k next savedEnv fs →
      SimKont bs (.tryBody errVar handler savedEnv :: k) pc envCurr
        (.tryCatch errVar hId savedEnv :: fs)

/-- Simulation between a source CEK configuration `cfg` and a compiled `SMState`. -/
inductive SimCfg (b : CompiledBranch) : Cfg → SMState → Prop where
  | eval {e : Expr} {env : Env} {rp : Path} {k : Kont} {pc cont : StateId} {fs : List SMFrame} :
      CompilesTo b.blocks e pc cont →
      SimKont b.blocks k cont env fs →
      SimCfg b (.eval e env rp k) ⟨.run pc, env, rp, fs⟩
  | ret {v : Val} {env : Env} {rp : Path} {k : Kont} {pc : StateId} {fs : List SMFrame} :
      SimKont b.blocks k pc env fs →
      SimCfg b (.apply (.ok v) rp k) ⟨.ret pc v, env, rp, fs⟩
  | unwind {e : ErrId} {env envSM : Env} {rp : Path} {k : Kont} {pc : StateId} {fs : List SMFrame} :
      SimKont b.blocks k pc env fs →
      SimCfg b (.apply (.err e) rp k) ⟨.unwind e, envSM, rp, fs⟩

/-- Initial states of `e` and `compileExpr e` are always simulated. -/
theorem SimCfg.start (e : Expr) (env : Env) :
    SimCfg (compileExpr e) (.start e env) (.start (compileExpr e) env) :=
  SimCfg.eval (CompilesTo.of_compileExpr e) (SimKont.nil (compileExpr_done e))

/-- Lift `SimCfg.ret` / `SimCfg.unwind` through `smApplyOutcome`. -/
theorem SimCfg.of_outcome {b : CompiledBranch} {o : Outcome} {env : Env} {rp : Path}
    {k : Kont} {next : StateId} {fs : List SMFrame} {mode0 : SMMode}
    (hK : SimKont b.blocks k next env fs) :
    SimCfg b (.apply o rp k) (smApplyOutcome next ⟨mode0, env, rp, fs⟩ o) := by
  cases o with
  | ok v => exact SimCfg.ret hK
  | err e => exact SimCfg.unwind hK

/-- Open group paths agree identically between CEK `k` and compiled `fs`. -/
theorem SimKont.openGroups_eq {bs k pc env fs} (h : SimKont bs k pc env fs) (bp : Path) :
    smOpenGroupPaths bp fs = openGroupPaths bp k := by
  induction h with
  | nil _ => rfl
  | letScope _ _ ih => exact ih
  | opL _ _ _ _ ih => exact ih
  | opR _ _ ih => exact ih
  | letBody _ _ _ _ ih => exact ih
  | iteBody _ _ _ _ ih => exact ih
  | effArg _ _ ih => exact ih
  | groupEnd _ _ ih => simp [smOpenGroupPaths, openGroupPaths, ih]
  | loopInit _ _ _ _ _ _ _ _ ih => exact ih
  | loopCond _ _ _ _ _ _ _ ih => exact ih
  | loopStep _ _ _ _ _ _ _ ih => exact ih
  | tryBody _ _ _ _ ih => exact ih

/-- **Theorem R0 (Exact Staleness Agreement)**:
    The compiled state machine's staleness check (`smPairIsStale`) agrees
    identically with the AST machine's staleness check (`isStale`). -/
theorem SimCfg.staleness_eq {b : CompiledBranch} {cfg : Cfg} {st : SMState}
    (hSim : SimCfg b cfg st) {S : Store} {SM : SMStore}
    (hOut : SM.outcomes = S.outcomes) (bp : Path) :
    smPairIsStale SM bp (.paused st) = isStale S bp (.paused cfg) := by
  cases hSim with
  | eval _ hK => simp [smPairIsStale, isStale, Cfg.kont, hK.openGroups_eq bp, hOut]
  | ret hK => simp [smPairIsStale, isStale, Cfg.kont, hK.openGroups_eq bp, hOut]
  | unwind hK => simp [smPairIsStale, isStale, Cfg.kont, hK.openGroups_eq bp, hOut]

/-- Store simulation between source `Store` (AST pairs) and compiled `SMStore`
    (compiled `SMState` pairs): identical `effects` and `outcomes`, and matching
    pairs at every branch registered in `B`. -/
structure SimStore (B : BranchSpecs) (S : Store) (SM : SMStore) : Prop where
  effects_eq  : SM.effects = S.effects
  outcomes_eq : SM.outcomes = S.outcomes
  pairs_sim   : ∀ bp e env, B bp = some (e, env) →
    (S.pairs bp = none ↔ SM.pairs bp = none) ∧
    (∀ build o, S.pairs bp = some ⟨build, .ended o⟩ ↔ SM.pairs bp = some ⟨build, .ended o⟩) ∧
    (∀ build cfg, S.pairs bp = some ⟨build, .paused cfg⟩ →
      ∃ st, SM.pairs bp = some ⟨build, .paused st⟩ ∧ SimCfg (compileExpr e) cfg st) ∧
    (∀ build st, SM.pairs bp = some ⟨build, .paused st⟩ →
      ∃ cfg, S.pairs bp = some ⟨build, .paused cfg⟩ ∧ SimCfg (compileExpr e) cfg st)

theorem SimStore.putEffect {B : BranchSpecs} {S : Store} {SM : SMStore}
    (h : SimStore B S SM) (p : Path) (s : SiteId) (o : Outcome) :
    SimStore B (S.putEffect p s o) (SM.putEffect p s o) where
  effects_eq := by
    funext p' s'
    simp only [SMStore.putEffect, Store.putEffect, h.effects_eq]
    rfl
  outcomes_eq := h.outcomes_eq
  pairs_sim := h.pairs_sim

theorem SimStore.putOutcome {B : BranchSpecs} {S : Store} {SM : SMStore}
    (h : SimStore B S SM) (p : Path) (o : Outcome) :
    SimStore B (S.putOutcome p o) (SM.putOutcome p o) where
  effects_eq := h.effects_eq
  outcomes_eq := by
    funext p'
    simp only [SMStore.putOutcome, Store.putOutcome, h.outcomes_eq]
    rfl
  pairs_sim := h.pairs_sim

/-- Storing an `.ended o` Event Horizon pair on both sides preserves `SimStore`. -/
theorem SimStore.putPair_ended {B : BranchSpecs} {S : Store} {SM : SMStore}
    (h : SimStore B S SM) (bp : Path) (build : BuildId) (o : Outcome) :
    SimStore B (S.putPair bp ⟨build, .ended o⟩) (SM.putPair bp ⟨build, .ended o⟩) where
  effects_eq := h.effects_eq
  outcomes_eq := h.outcomes_eq
  pairs_sim bp' e env hB := by
    by_cases heq : bp' = bp
    · subst heq
      simp [Store.putPair, SMStore.putPair]
    · simp only [Store.putPair, SMStore.putPair, heq, ite_false]
      exact h.pairs_sim bp' e env hB

/-- Storing a simulated paused compiled `SMState` pair preserves `SimStore`. -/
theorem SimStore.putPair_paused {B : BranchSpecs} {S : Store} {SM : SMStore}
    {bp : Path} {e : Expr} {env : Env} {build : BuildId} {cfg : Cfg} {st : SMState}
    (h : SimStore B S SM) (hB : B bp = some (e, env))
    (hSimC : SimCfg (compileExpr e) cfg st) :
    SimStore B (S.putPair bp ⟨build, .paused cfg⟩) (SM.putPair bp ⟨build, .paused st⟩) where
  effects_eq := h.effects_eq
  outcomes_eq := h.outcomes_eq
  pairs_sim bp' e' env' hB' := by
    by_cases heq : bp' = bp
    · subst heq
      rw [hB] at hB'; cases hB'
      refine ⟨?_, ?_, ?_, ?_⟩
      · simp [Store.putPair, SMStore.putPair]
      · intro b' o'; simp [Store.putPair, SMStore.putPair]
      · intro b' cfg' hS
        simp only [Store.putPair, ite_true, Option.some.injEq, BranchPair.mk.injEq,
          PairState.paused.injEq] at hS
        rcases hS with ⟨rfl, rfl⟩
        exact ⟨st, by simp [SMStore.putPair], hSimC⟩
      · intro b' st' hM
        simp only [SMStore.putPair, ite_true, Option.some.injEq, SMBranchPair.mk.injEq,
          SMPairState.paused.injEq] at hM
        rcases hM with ⟨rfl, rfl⟩
        exact ⟨cfg, by simp [Store.putPair], hSimC⟩
    · simp only [Store.putPair, SMStore.putPair, heq, ite_false]
      exact h.pairs_sim bp' e' env' hB'

/-- Dropping a pair for branch `bp` on both sides preserves `SimStore`. -/
theorem SimStore.dropPair {B : BranchSpecs} {S : Store} {SM : SMStore}
    (h : SimStore B S SM) (bp : Path) :
    SimStore B (S.dropPair bp) (SM.dropPair bp) where
  effects_eq := h.effects_eq
  outcomes_eq := h.outcomes_eq
  pairs_sim bp' e env hB := by
    by_cases heq : bp' = bp
    · subst heq
      simp [Store.dropPair, SMStore.dropPair]
    · simp only [Store.dropPair, SMStore.dropPair, heq, ite_false]
      exact h.pairs_sim bp' e env hB

theorem SimStore.usablePair_none {B : BranchSpecs} {curBuild : BuildId}
    {S : Store} {SM : SMStore} {bp : Path} {e : Expr} {env : Env}
    (hSim : SimStore B S SM) (hB : B bp = some (e, env)) :
    usablePair curBuild S bp = none ↔ smUsablePair curBuild SM bp = none := by
  have ⟨hNone, hEnd, hPS, _⟩ := hSim.pairs_sim bp e env hB
  simp only [usablePair, smUsablePair]
  cases hS : S.pairs bp with
  | none =>
    rw [hNone.mp hS]; simp
  | some pS =>
    cases hSt : pS.state with
    | ended o =>
      have hM : SM.pairs bp = some ⟨pS.build, .ended o⟩ := (hEnd pS.build o).mp (by rwa [← hSt])
      rw [hM]; dsimp only; rw [hSt]; simp [isStale, smPairIsStale]
    | paused cfg =>
      rcases hPS pS.build cfg (by rwa [← hSt]) with ⟨st, hM, hSimC⟩
      rw [hM]; dsimp only; rw [hSt]
      have hStale := hSimC.staleness_eq hSim.outcomes_eq bp
      simp [hStale]

theorem SimStore.usablePair_ended {B : BranchSpecs} {curBuild : BuildId}
    {S : Store} {SM : SMStore} {bp : Path} {e : Expr} {env : Env} {o : Outcome}
    (hSim : SimStore B S SM) (hB : B bp = some (e, env)) :
    usablePair curBuild S bp = some (.ended o) ↔ smUsablePair curBuild SM bp = some (.ended o) := by
  have ⟨hNone, hEnd, hPS, _⟩ := hSim.pairs_sim bp e env hB
  simp only [usablePair, smUsablePair]
  cases hS : S.pairs bp with
  | none =>
    rw [hNone.mp hS]; simp
  | some pS =>
    cases hSt : pS.state with
    | ended o' =>
      have hM : SM.pairs bp = some ⟨pS.build, .ended o'⟩ := (hEnd pS.build o').mp (by rwa [← hSt])
      rw [hM]; dsimp only; rw [hSt]; simp [isStale, smPairIsStale]
    | paused cfg =>
      rcases hPS pS.build cfg (by rwa [← hSt]) with ⟨st, hM, _⟩
      rw [hM]; dsimp only; rw [hSt]; simp

theorem SimStore.usablePair_paused_to_sm {B : BranchSpecs} {curBuild : BuildId}
    {S : Store} {SM : SMStore} {bp : Path} {e : Expr} {env : Env} {cfg : Cfg}
    (hSim : SimStore B S SM) (hB : B bp = some (e, env))
    (hUse : usablePair curBuild S bp = some (.paused cfg)) :
    ∃ st, smUsablePair curBuild SM bp = some (.paused st) ∧ SimCfg (compileExpr e) cfg st := by
  have ⟨_, _, hPS, _⟩ := hSim.pairs_sim bp e env hB
  simp only [usablePair] at hUse
  cases hS : S.pairs bp with
  | none => rw [hS] at hUse; contradiction
  | some pS =>
    rw [hS] at hUse
    by_cases hCond : pS.build = curBuild ∧ isStale S bp pS.state = false
    · simp only [hCond, and_self, ite_true, Option.some.injEq] at hUse
      rcases hPS pS.build cfg (by rw [← hUse]; exact hS) with ⟨st, hM, hSimC⟩
      refine ⟨st, ?_, hSimC⟩
      have hStale := hSimC.staleness_eq hSim.outcomes_eq bp
      have hStaleM : smPairIsStale SM bp (.paused st) = false := by
        rw [hStale, ← hUse]; exact hCond.2
      simp [smUsablePair, hM, hCond.1, hStaleM]
    · simp only [hCond, ite_false] at hUse; contradiction

theorem SimStore.usablePair_paused_to_ast {B : BranchSpecs} {curBuild : BuildId}
    {S : Store} {SM : SMStore} {bp : Path} {e : Expr} {env : Env} {st : SMState}
    (hSim : SimStore B S SM) (hB : B bp = some (e, env))
    (hUse : smUsablePair curBuild SM bp = some (.paused st)) :
    ∃ cfg, usablePair curBuild S bp = some (.paused cfg) ∧ SimCfg (compileExpr e) cfg st := by
  have ⟨_, _, _, hPM⟩ := hSim.pairs_sim bp e env hB
  simp only [smUsablePair] at hUse
  cases hM : SM.pairs bp with
  | none => rw [hM] at hUse; contradiction
  | some pM =>
    rw [hM] at hUse
    by_cases hCond : pM.build = curBuild ∧ smPairIsStale SM bp pM.state = false
    · simp only [hCond, and_self, ite_true, Option.some.injEq] at hUse
      rcases hPM pM.build st (by rw [← hUse]; exact hM) with ⟨cfg, hS, hSimC⟩
      refine ⟨cfg, ?_, hSimC⟩
      have hStale := hSimC.staleness_eq hSim.outcomes_eq bp
      have hStaleS : isStale S bp (.paused cfg) = false := by
        rw [← hStale, ← hUse]; exact hCond.2
      simp [usablePair, hS, hCond.1, hStaleS]
    · simp only [hCond, ite_false] at hUse; contradiction

/-! ### 3. Backward Refinement (`HorizonRun` / `HorizonCfgRun` ⇒ `SMHorizonRun` / `SMCfgRun`) -/

/-- Peel all leading `SimKont.letScope` frames in `.ret` mode, lifting an
    `SMCfgRun` from the underlying non-`letScope` continuation. -/
theorem peel_letScope_ret {Ω : Oracle} {curBuild : BuildId} {B : BranchSpecs}
    {S' : Store} {SM : SMStore} {bp : Path} {b : CompiledBranch}
    {v : Val} {rp : Path} {k : Kont} {pc : StateId} {env : Env} {fs : List SMFrame}
    {o : Outcome} {tr : Trace}
    (hK : SimKont b.blocks k pc env fs)
    (hBase : ∀ pc' env' fs',
      SimKont b.blocks k pc' env' fs' →
      (∀ next savedEnv fs'', b.blocks[pc']? = some (.exitLet next) → fs' = .letScope savedEnv :: fs'' → False) →
      ∃ SM', Nonempty (SMCfgRun Ω curBuild SM bp b ⟨.ret pc' v, env', rp, fs'⟩ o tr SM') ∧
        SimStore B S' SM') :
    ∃ SM', Nonempty (SMCfgRun Ω curBuild SM bp b ⟨.ret pc v, env, rp, fs⟩ o tr SM') ∧
      SimStore B S' SM' := by
  induction hK with
  | letScope hExit _ ih =>
    rcases ih hBase with ⟨SM', ⟨hSM⟩, hSim'⟩
    exact ⟨SM', ⟨SMCfgRun.pure (by simp [smPureStep, hExit]) hSM⟩, hSim'⟩
  | nil hD => exact hBase _ _ _ (SimKont.nil hD) (fun _ _ _ h _ => by rw [hD] at h; cases h)
  | opL h1 h2 h3 h4 => exact hBase _ _ _ (SimKont.opL h1 h2 h3 h4) (fun _ _ _ h _ => by rw [h1] at h; cases h)
  | opR h1 h2 => exact hBase _ _ _ (SimKont.opR h1 h2) (fun _ _ _ h _ => by rw [h1] at h; cases h)
  | letBody h1 h2 h3 h4 => exact hBase _ _ _ (SimKont.letBody h1 h2 h3 h4) (fun _ _ _ h _ => by rw [h1] at h; cases h)
  | iteBody h1 h2 h3 h4 => exact hBase _ _ _ (SimKont.iteBody h1 h2 h3 h4) (fun _ _ _ h _ => by rw [h1] at h; cases h)
  | effArg h1 h2 => exact hBase _ _ _ (SimKont.effArg h1 h2) (fun _ _ _ h _ => by rw [h1] at h; cases h)
  | groupEnd h1 h2 => exact hBase _ _ _ (SimKont.groupEnd h1 h2) (fun _ _ _ h _ => by rw [h1] at h; cases h)
  | loopInit h1 h2 h3 h4 h5 h6 h7 h8 => exact hBase _ _ _ (SimKont.loopInit h1 h2 h3 h4 h5 h6 h7 h8) (fun _ _ _ h _ => by rw [h1] at h; cases h)
  | loopCond h1 h2 h3 h4 h5 h6 h7 => exact hBase _ _ _ (SimKont.loopCond h1 h2 h3 h4 h5 h6 h7) (fun _ _ _ h _ => by rw [h1] at h; cases h)
  | loopStep h1 h2 h3 h4 h5 h6 h7 => exact hBase _ _ _ (SimKont.loopStep h1 h2 h3 h4 h5 h6 h7) (fun _ _ _ h _ => by rw [h1] at h; cases h)
  | tryBody h1 h2 h3 h4 => exact hBase _ _ _ (SimKont.tryBody h1 h2 h3 h4) (fun _ _ _ h _ => by rw [h1] at h; cases h)

/-- Peel all leading `SimKont.letScope` frames in `.unwind` mode. -/
theorem peel_letScope_unwind {Ω : Oracle} {curBuild : BuildId} {B : BranchSpecs}
    {S' : Store} {SM : SMStore} {bp : Path} {b : CompiledBranch}
    {e : ErrId} {rp : Path} {k : Kont} {pc : StateId} {env envSM : Env} {fs : List SMFrame}
    {o : Outcome} {tr : Trace}
    (hK : SimKont b.blocks k pc env fs)
    (hBase : ∀ pc' env' envSM' fs',
      SimKont b.blocks k pc' env' fs' →
      (∀ next savedEnv fs'', b.blocks[pc']? = some (.exitLet next) → fs' = .letScope savedEnv :: fs'' → False) →
      ∃ SM', Nonempty (SMCfgRun Ω curBuild SM bp b ⟨.unwind e, envSM', rp, fs'⟩ o tr SM') ∧
        SimStore B S' SM') :
    ∃ SM', Nonempty (SMCfgRun Ω curBuild SM bp b ⟨.unwind e, envSM, rp, fs⟩ o tr SM') ∧
      SimStore B S' SM' := by
  induction hK generalizing envSM with
  | @letScope _ _ _ _ savedEnv _ _ _ ih =>
    rcases ih (envSM := savedEnv) hBase with ⟨SM', ⟨hSM⟩, hSim'⟩
    exact ⟨SM', ⟨SMCfgRun.pure (by simp [smPureStep]) hSM⟩, hSim'⟩
  | nil hD => exact hBase _ [] envSM _ (SimKont.nil hD) (fun _ _ _ h _ => by rw [hD] at h; cases h)
  | opL h1 h2 h3 h4 => exact hBase _ _ _ _ (SimKont.opL h1 h2 h3 h4) (fun _ _ _ h _ => by rw [h1] at h; cases h)
  | opR h1 h2 => exact hBase _ _ _ _ (SimKont.opR h1 h2) (fun _ _ _ h _ => by rw [h1] at h; cases h)
  | letBody h1 h2 h3 h4 => exact hBase _ _ _ _ (SimKont.letBody h1 h2 h3 h4) (fun _ _ _ h _ => by rw [h1] at h; cases h)
  | iteBody h1 h2 h3 h4 => exact hBase _ _ _ _ (SimKont.iteBody h1 h2 h3 h4) (fun _ _ _ h _ => by rw [h1] at h; cases h)
  | effArg h1 h2 => exact hBase _ _ _ _ (SimKont.effArg h1 h2) (fun _ _ _ h _ => by rw [h1] at h; cases h)
  | groupEnd h1 h2 => exact hBase _ _ _ _ (SimKont.groupEnd h1 h2) (fun _ _ _ h _ => by rw [h1] at h; cases h)
  | loopInit h1 h2 h3 h4 h5 h6 h7 h8 => exact hBase _ _ _ _ (SimKont.loopInit h1 h2 h3 h4 h5 h6 h7 h8) (fun _ _ _ h _ => by rw [h1] at h; cases h)
  | loopCond h1 h2 h3 h4 h5 h6 h7 => exact hBase _ [] envSM _ (SimKont.loopCond h1 h2 h3 h4 h5 h6 h7) (fun _ _ _ h _ => by rw [h1] at h; cases h)
  | loopStep h1 h2 h3 h4 h5 h6 h7 => exact hBase _ [] envSM _ (SimKont.loopStep h1 h2 h3 h4 h5 h6 h7) (fun _ _ _ h _ => by rw [h1] at h; cases h)
  | tryBody h1 h2 h3 h4 => exact hBase _ [] envSM _ (SimKont.tryBody h1 h2 h3 h4) (fun _ _ _ h _ => by rw [h1] at h; cases h)

mutual
  def HorizonRun.depth {Ω : Oracle} {curBuild : BuildId}
      {S S' : Store} {bp : Path} {e : Expr} {env : Env} {o : Outcome} {tr : Trace} :
      HorizonRun Ω curBuild S bp e env o tr S' → Nat
    | .restoreEnded _ => 1
    | .restorePaused _ h => h.depth + 1
    | .fallback _ h => h.depth + 1

  def HorizonCfgRun.depth {Ω : Oracle} {curBuild : BuildId}
      {S S' : Store} {bp : Path} {cfg : Cfg} {o : Outcome} {tr : Trace} :
      HorizonCfgRun Ω curBuild S bp cfg o tr S' → Nat
    | .done _ _ _ _ => 1
    | .pure _ h => h.depth + 1
    | .effHit _ h => h.depth + 1
    | .effMiss _ h => h.depth + 1
    | .groupSkip _ h => h.depth + 1
    | .groupEnter _ h => h.depth + 1
    | .groupExit h => h.depth + 1
    | .par hL hR hK => hL.depth + hR.depth + hK.depth + 1
end

mutual
  theorem horizon_to_sm_aux {Ω : Oracle} {curBuild : BuildId} {B : BranchSpecs}
      {S S' : Store} {SM : SMStore} {bp : Path} {e : Expr} {env : Env}
      {o : Outcome} {tr : Trace}
      (n : Nat)
      (hHor : HorizonRun Ω curBuild S bp e env o tr S')
      (hD : hHor.depth ≤ n)
      (hCov : CoversHorizon B hHor)
      (hSimS : SimStore B S SM) :
      ∃ SM', Nonempty (SMHorizonRun Ω curBuild SM bp (compileExpr e) env o tr SM') ∧
        SimStore B S' SM' := by
    match hHor with
    | .restoreEnded hUse =>
      have hUseM := (hSimS.usablePair_ended hCov).mp hUse
      exact ⟨SM, ⟨SMHorizonRun.restoreEnded hUseM⟩, hSimS⟩
    | .restorePaused hUse hCfg =>
      have hDn : hCfg.depth ≤ n - 1 := by simp [HorizonRun.depth] at hD; omega
      have hLt : n - 1 < n := by simp [HorizonRun.depth] at hD; omega
      rcases hSimS.usablePair_paused_to_sm hCov.1 hUse with ⟨st, hUseM, hSimC⟩
      rcases horizonCfg_to_smCfg_aux (n - 1) hCfg hDn hCov.2 hSimS hSimC with ⟨SM', ⟨hSM⟩, hSimS'⟩
      exact ⟨SM', ⟨SMHorizonRun.restorePaused hUseM hSM⟩, hSimS'⟩
    | .fallback hUse hCfg =>
      have hDn : hCfg.depth ≤ n - 1 := by simp [HorizonRun.depth] at hD; omega
      have hLt : n - 1 < n := by simp [HorizonRun.depth] at hD; omega
      have hUseM := (hSimS.usablePair_none hCov.1).mp hUse
      rcases horizonCfg_to_smCfg_aux (n - 1) hCfg hDn hCov.2 hSimS (SimCfg.start e env) with ⟨SM', ⟨hSM⟩, hSimS'⟩
      exact ⟨SM', ⟨SMHorizonRun.fallback hUseM hSM⟩, hSimS'⟩
  termination_by n

  theorem horizonCfg_to_smCfg_aux {Ω : Oracle} {curBuild : BuildId} {B : BranchSpecs}
      {S S' : Store} {SM : SMStore} {bp : Path} {b : CompiledBranch}
      {cfg : Cfg} {st : SMState} {o : Outcome} {tr : Trace}
      (n : Nat)
      (hHor : HorizonCfgRun Ω curBuild S bp cfg o tr S')
      (hD : hHor.depth ≤ n)
      (hCov : CoversHorizonCfg B hHor)
      (hSimS : SimStore B S SM)
      (hSimC : SimCfg b cfg st) :
      ∃ SM', Nonempty (SMCfgRun Ω curBuild SM bp b st o tr SM') ∧ SimStore B S' SM' := by
    match hHor with
    | .done S bp rp o =>
      cases hSimC with
      | ret hK =>
        exact peel_letScope_ret hK fun pc' env' fs' hK' hNotLet => by
          cases hK' with
          | nil hDone => exact ⟨SM, ⟨SMCfgRun.doneOk hDone⟩, hSimS⟩
          | letScope hExit _ => exact absurd rfl (hNotLet _ _ _ hExit)
      | unwind hK =>
        exact peel_letScope_unwind hK fun pc' env' envSM' fs' hK' hNotLet => by
          cases hK' with
          | nil _ => exact ⟨SM, ⟨SMCfgRun.doneErr⟩, hSimS⟩
          | letScope hExit _ => exact absurd rfl (hNotLet _ _ _ hExit)
    | .pure hp hRest =>
      have hDn : hRest.depth ≤ n - 1 := by simp [HorizonCfgRun.depth] at hD; omega
      have hLt : n - 1 < n := by simp [HorizonCfgRun.depth] at hD; omega
      cases hSimC with
      | @eval e env rp k pc cont fs hComp hK =>
        cases e with
        | val v =>
          simp only [pureStep, Option.some.injEq] at hp; subst hp
          have hIns := hComp.inv_val
          rcases horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS (SimCfg.ret hK) with ⟨SM', ⟨hSM⟩, hSimS'⟩
          exact ⟨SM', ⟨SMCfgRun.pure (by simp [smPureStep, hIns]) hSM⟩, hSimS'⟩
        | var x =>
          simp only [pureStep, Option.some.injEq] at hp; subst hp
          have hIns := hComp.inv_var
          rcases horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS (SimCfg.ret hK) with ⟨SM', ⟨hSM⟩, hSimS'⟩
          exact ⟨SM', ⟨SMCfgRun.pure (by simp [smPureStep, hIns]) hSM⟩, hSimS'⟩
        | op f a bExpr =>
          simp only [pureStep, Option.some.injEq] at hp; subst hp
          rcases hComp.inv_op with ⟨opId, bId, opLId, hOp, hCompB, hOpL, hCompA⟩
          exact horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS
            (SimCfg.eval hCompA (SimKont.opL hOpL hCompB hOp hK))
        | letIn x rhs body =>
          simp only [pureStep, Option.some.injEq] at hp; subst hp
          rcases hComp.inv_letIn with ⟨exitId, bodyId, enterId, hExit, hCompBody, hEnter, hCompRhs⟩
          exact horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS
            (SimCfg.eval hCompRhs (SimKont.letBody hEnter hCompBody hExit hK))
        | ite c thn els =>
          simp only [pureStep, Option.some.injEq] at hp; subst hp
          rcases hComp.inv_ite with ⟨thnId, elsId, brId, hCompT, hCompE, hBr, hCompC⟩
          exact horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS
            (SimCfg.eval hCompC (SimKont.iteBody hBr hCompT hCompE hK))
        | effect site arg =>
          simp only [pureStep, Option.some.injEq] at hp; subst hp
          rcases hComp.inv_effect with ⟨effId, hEff, hCompArg⟩
          exact horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS
            (SimCfg.eval hCompArg (SimKont.effArg hEff hK))
        | group _ _ => simp [pureStep] at hp
        | loop x init cond step after =>
          simp only [pureStep, Option.some.injEq] at hp; subst hp
          rcases hComp.inv_loop with
            ⟨afterExitId, afterId, nextId, stepId, checkId, condId, initId,
             hAfterExit, hCompAfter, hNext, hCompStep, hCheck, hCompCond, hInit, hCompInit⟩
          exact horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS
            (SimCfg.eval hCompInit
              (SimKont.loopInit hInit hCompCond hCheck hCompStep hNext hCompAfter hAfterExit hK))
        | tryCatch body errVar handler =>
          simp only [pureStep, Option.some.injEq] at hp; subst hp
          rcases hComp.inv_tryCatch with ⟨hExitId, hId, tryExitId, bodyId, hExit, hCompH, hTryExit, hCompBody, hEnter⟩
          rcases horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS
            (SimCfg.eval hCompBody (SimKont.tryBody hTryExit hCompH hExit hK)) with
            ⟨SM', ⟨hSM⟩, hSimS'⟩
          exact ⟨SM', ⟨SMCfgRun.pure (by simp [smPureStep, hEnter]) hSM⟩, hSimS'⟩
        | fail errId =>
          simp only [pureStep, Option.some.injEq] at hp; subst hp
          have hIns := hComp.inv_fail
          rcases horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS (SimCfg.unwind (envSM := env) hK) with ⟨SM', ⟨hSM⟩, hSimS'⟩
          exact ⟨SM', ⟨SMCfgRun.pure (by simp [smPureStep, hIns]) hSM⟩, hSimS'⟩
        | par _ _ _ => simp [pureStep] at hp
      | @ret v env rp k pc fs hK =>
        exact peel_letScope_ret hK fun pc' env' fs' hK' hNotLet => by
          cases hK' with
          | nil _ => simp [pureStep] at hp
          | letScope hExit _ => exact absurd rfl (hNotLet _ _ _ hExit)
          | opL hOpL hCompB hOp hKOuter =>
            simp only [pureStep, Option.some.injEq] at hp; subst hp
            rcases horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS
              (SimCfg.eval hCompB (SimKont.opR hOp hKOuter)) with ⟨SM', ⟨hSM⟩, hSimS'⟩
            exact ⟨SM', ⟨SMCfgRun.pure (by simp [smPureStep, hOpL]) hSM⟩, hSimS'⟩
          | opR hOp hKOuter =>
            simp only [pureStep, Option.some.injEq] at hp; subst hp
            rcases horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS (SimCfg.ret hKOuter) with ⟨SM', ⟨hSM⟩, hSimS'⟩
            exact ⟨SM', ⟨SMCfgRun.pure (by simp [smPureStep, hOp]) hSM⟩, hSimS'⟩
          | letBody hEnter hCompBody hExit hKOuter =>
            simp only [pureStep, Option.some.injEq] at hp; subst hp
            rcases horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS
              (SimCfg.eval hCompBody (SimKont.letScope hExit hKOuter)) with ⟨SM', ⟨hSM⟩, hSimS'⟩
            exact ⟨SM', ⟨SMCfgRun.pure (by simp [smPureStep, hEnter]) hSM⟩, hSimS'⟩
          | iteBody hBr hCompT hCompE hKOuter =>
            simp only [pureStep] at hp
            cases ht : isTruthy v
            · simp only [ht, Bool.false_eq_true, ite_false, Option.some.injEq] at hp
              subst hp
              rcases horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS (SimCfg.eval hCompE hKOuter) with
                ⟨SM', ⟨hSM⟩, hSimS'⟩
              exact ⟨SM', ⟨SMCfgRun.pure (by simp [smPureStep, hBr, ht]) hSM⟩, hSimS'⟩
            · simp only [ht, ite_true, Option.some.injEq] at hp
              subst hp
              rcases horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS (SimCfg.eval hCompT hKOuter) with
                ⟨SM', ⟨hSM⟩, hSimS'⟩
              exact ⟨SM', ⟨SMCfgRun.pure (by simp [smPureStep, hBr, ht]) hSM⟩, hSimS'⟩
          | effArg _ _ => simp [pureStep] at hp
          | groupEnd _ _ => simp [pureStep] at hp
          | loopInit hInit hCompC hCheck hCompS hNext hCompA hAfterExit hKOuter =>
            simp only [pureStep, Option.some.injEq] at hp; subst hp
            rcases horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS
              (SimCfg.eval hCompC
                (SimKont.loopCond hCheck hCompC hCompS hNext hCompA hAfterExit hKOuter)) with
              ⟨SM', ⟨hSM⟩, hSimS'⟩
            exact ⟨SM', ⟨SMCfgRun.pure (by simp [smPureStep, hInit]) hSM⟩, hSimS'⟩
          | loopCond hCheck hCompC hCompS hNext hCompA hAfterExit hKOuter =>
            simp only [pureStep] at hp
            cases ht : isTruthy v
            · simp only [ht, Bool.false_eq_true, ite_false, Option.some.injEq] at hp
              subst hp
              rcases horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS
                (SimCfg.eval hCompA (SimKont.letScope hAfterExit hKOuter)) with
                ⟨SM', ⟨hSM⟩, hSimS'⟩
              exact ⟨SM', ⟨SMCfgRun.pure (by simp [smPureStep, hCheck, ht]) hSM⟩, hSimS'⟩
            · simp only [ht, ite_true, Option.some.injEq] at hp
              subst hp
              rcases horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS
                (SimCfg.eval hCompS
                  (SimKont.loopStep hNext hCompC hCheck hCompS hCompA hAfterExit hKOuter)) with
                ⟨SM', ⟨hSM⟩, hSimS'⟩
              exact ⟨SM', ⟨SMCfgRun.pure (by simp [smPureStep, hCheck, ht]) hSM⟩, hSimS'⟩
          | loopStep hNext hCompC hCheck hCompS hCompA hAfterExit hKOuter =>
            simp only [pureStep, Option.some.injEq] at hp; subst hp
            rcases horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS
              (SimCfg.eval hCompC
                (SimKont.loopCond hCheck hCompC hCompS hNext hCompA hAfterExit hKOuter)) with
              ⟨SM', ⟨hSM⟩, hSimS'⟩
            exact ⟨SM', ⟨SMCfgRun.pure (by simp [smPureStep, hNext]) hSM⟩, hSimS'⟩
          | tryBody hTryExit _ _ hKOuter =>
            simp only [pureStep, Option.some.injEq] at hp; subst hp
            rcases horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS (SimCfg.ret hKOuter) with ⟨SM', ⟨hSM⟩, hSimS'⟩
            exact ⟨SM', ⟨SMCfgRun.pure (by simp [smPureStep, hTryExit]) hSM⟩, hSimS'⟩
      | @unwind errId env envSM rp k pc fs hK =>
        exact peel_letScope_unwind hK fun pc' env' envSM' fs' hK' hNotLet => by
          cases hK' with
          | nil _ => simp [pureStep] at hp
          | letScope hExit _ => exact absurd rfl (hNotLet _ _ _ hExit)
          | opL _ _ _ hKOuter =>
            simp only [pureStep, Option.some.injEq] at hp; subst hp
            exact horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS (SimCfg.unwind hKOuter)
          | opR _ hKOuter =>
            simp only [pureStep, Option.some.injEq] at hp; subst hp
            rcases horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS (SimCfg.unwind (envSM := envSM') hKOuter) with ⟨SM', ⟨hSM⟩, hSimS'⟩
            exact ⟨SM', ⟨SMCfgRun.pure (by simp [smPureStep]) hSM⟩, hSimS'⟩
          | letBody _ _ _ hKOuter =>
            simp only [pureStep, Option.some.injEq] at hp; subst hp
            exact horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS (SimCfg.unwind (envSM := envSM') hKOuter)
          | iteBody _ _ _ hKOuter =>
            simp only [pureStep, Option.some.injEq] at hp; subst hp
            exact horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS (SimCfg.unwind (envSM := envSM') hKOuter)
          | effArg _ hKOuter =>
            simp only [pureStep, Option.some.injEq] at hp; subst hp
            exact horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS (SimCfg.unwind (envSM := envSM') hKOuter)
          | groupEnd _ _ => simp [pureStep] at hp
          | loopInit _ _ _ _ _ _ _ hKOuter =>
            simp only [pureStep, Option.some.injEq] at hp; subst hp
            exact horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS (SimCfg.unwind (envSM := envSM') hKOuter)
          | loopCond _ _ _ _ _ _ hKOuter =>
            simp only [pureStep, Option.some.injEq] at hp; subst hp
            rename_i _ _ _ _ _ _ savedEnv _ _ _ _ _ _ _ _ _ _ _ _ _ _ _
            rcases horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS (SimCfg.unwind (envSM := savedEnv) hKOuter) with ⟨SM', ⟨hSM⟩, hSimS'⟩
            exact ⟨SM', ⟨SMCfgRun.pure (by simp [smPureStep]) hSM⟩, hSimS'⟩
          | loopStep _ _ _ _ _ _ hKOuter =>
            simp only [pureStep, Option.some.injEq] at hp; subst hp
            rename_i _ _ _ _ _ _ savedEnv _ _ _ _ _ _ _ _ _ _ _ _ _ _ _
            rcases horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS (SimCfg.unwind (envSM := savedEnv) hKOuter) with ⟨SM', ⟨hSM⟩, hSimS'⟩
            exact ⟨SM', ⟨SMCfgRun.pure (by simp [smPureStep]) hSM⟩, hSimS'⟩
          | tryBody _ hCompH hExit hKOuter =>
            simp only [pureStep, Option.some.injEq] at hp; subst hp
            rcases horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS
              (SimCfg.eval hCompH (SimKont.letScope hExit hKOuter)) with ⟨SM', ⟨hSM⟩, hSimS'⟩
            exact ⟨SM', ⟨SMCfgRun.pure (by simp [smPureStep]) hSM⟩, hSimS'⟩
    | .effHit hHit hRest =>
      have hDn : hRest.depth ≤ n - 1 := by simp [HorizonCfgRun.depth] at hD; omega
      have hLt : n - 1 < n := by simp [HorizonCfgRun.depth] at hD; omega
      cases hSimC with
      | ret hK =>
        exact peel_letScope_ret hK fun pc' env' fs' hK' hNotLet => by
          cases hK' with
          | letScope hExit _ => exact absurd rfl (hNotLet _ _ _ hExit)
          | effArg hEff hKOuter =>
            rcases horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS (SimCfg.of_outcome hKOuter) with
              ⟨SM', ⟨hSM⟩, hSimS'⟩
            exact ⟨SM', ⟨SMCfgRun.effHit hEff (by rw [hSimS.effects_eq]; exact hHit) hSM⟩, hSimS'⟩
    | .effMiss hMiss hRest =>
      have hDn : hRest.depth ≤ n - 1 := by simp [HorizonCfgRun.depth] at hD; omega
      have hLt : n - 1 < n := by simp [HorizonCfgRun.depth] at hD; omega
      cases hSimC with
      | ret hK =>
        exact peel_letScope_ret hK fun pc' env' fs' hK' hNotLet => by
          cases hK' with
          | letScope hExit _ => exact absurd rfl (hNotLet _ _ _ hExit)
          | effArg hEff hKOuter =>
            rcases horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov (hSimS.putEffect _ _ _) (SimCfg.of_outcome hKOuter) with
              ⟨SM', ⟨hSM⟩, hSimS'⟩
            exact ⟨SM', ⟨SMCfgRun.effMiss hEff (by rw [hSimS.effects_eq]; exact hMiss) hSM⟩, hSimS'⟩
    | .groupSkip hSkip hRest =>
      have hDn : hRest.depth ≤ n - 1 := by simp [HorizonCfgRun.depth] at hD; omega
      have hLt : n - 1 < n := by simp [HorizonCfgRun.depth] at hD; omega
      cases hSimC with
      | eval hComp hK =>
        rcases hComp.inv_group with ⟨_, bodyId, _, _, hEnter⟩
        rcases horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS (SimCfg.of_outcome hK) with
          ⟨SM', ⟨hSM⟩, hSimS'⟩
        exact ⟨SM', ⟨SMCfgRun.groupSkip hEnter (by rw [hSimS.outcomes_eq]; exact hSkip) hSM⟩, hSimS'⟩
    | .groupEnter hNone hRest =>
      have hDn : hRest.depth ≤ n - 1 := by simp [HorizonCfgRun.depth] at hD; omega
      have hLt : n - 1 < n := by simp [HorizonCfgRun.depth] at hD; omega
      cases hSimC with
      | eval hComp hK =>
        rcases hComp.inv_group with ⟨exitId, bodyId, hExit, hCompBody, hEnter⟩
        rcases horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov hSimS
          (SimCfg.eval hCompBody (SimKont.groupEnd hExit hK)) with
          ⟨SM', ⟨hSM⟩, hSimS'⟩
        exact ⟨SM', ⟨SMCfgRun.groupEnter hEnter (by rw [hSimS.outcomes_eq]; exact hNone) hSM⟩, hSimS'⟩
    | .groupExit hRest =>
      have hDn : hRest.depth ≤ n - 1 := by simp [HorizonCfgRun.depth] at hD; omega
      have hLt : n - 1 < n := by simp [HorizonCfgRun.depth] at hD; omega
      cases hSimC with
      | ret hK =>
        exact peel_letScope_ret hK fun pc' env' fs' hK' hNotLet => by
          cases hK' with
          | letScope hExit _ => exact absurd rfl (hNotLet _ _ _ hExit)
          | groupEnd hExitG hKOuter =>
            rcases horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov (hSimS.putOutcome _ _) (SimCfg.ret hKOuter) with
              ⟨SM', ⟨hSM⟩, hSimS'⟩
            exact ⟨SM', ⟨SMCfgRun.groupExitOk hExitG hSM⟩, hSimS'⟩
      | unwind hK =>
        exact peel_letScope_unwind hK fun pc' env' envSM' fs' hK' hNotLet => by
          cases hK' with
          | letScope hExit _ => exact absurd rfl (hNotLet _ _ _ hExit)
          | groupEnd _ hKOuter =>
            rcases horizonCfg_to_smCfg_aux (n - 1) hRest hDn hCov (hSimS.putOutcome _ _) (SimCfg.unwind hKOuter) with
              ⟨SM', ⟨hSM⟩, hSimS'⟩
            exact ⟨SM', ⟨SMCfgRun.groupExitErr hSM⟩, hSimS'⟩
    | .par hL hR hKRest =>
      have hDL : hL.depth ≤ n - 1 := by simp [HorizonCfgRun.depth] at hD; omega
      have hDR : hR.depth ≤ n - 1 := by simp [HorizonCfgRun.depth] at hD; omega
      have hDK : hKRest.depth ≤ n - 1 := by simp [HorizonCfgRun.depth] at hD; omega
      have hLt : n - 1 < n := by simp [HorizonCfgRun.depth] at hD; omega
      cases hSimC with
      | eval hComp hK =>
        have hFork := hComp.inv_par
        rcases horizon_to_sm_aux (n - 1) hL hDL hCov.1 hSimS with ⟨SM₁, ⟨hSML⟩, hSimS₁⟩
        rcases horizon_to_sm_aux (n - 1) hR hDR hCov.2.1 hSimS₁ with ⟨SM₂, ⟨hSMR⟩, hSimS₂⟩
        rcases horizonCfg_to_smCfg_aux (n - 1) hKRest hDK hCov.2.2 hSimS₂ (SimCfg.of_outcome hK) with
          ⟨SM₃, ⟨hSMK⟩, hSimS₃⟩
        exact ⟨SM₃, ⟨SMCfgRun.par hFork hSML hSMR hSMK⟩, hSimS₃⟩
  termination_by n
end

/-- **Theorem R1a (Source `HorizonRun` ⇒ Compiled `SMHorizonRun`)**:
    Every recursive Event Horizon execution is faithfully implemented by the
    compiled state machine with the exact same `(Outcome, Trace)` and
    simulated final store. -/
theorem horizon_to_sm {Ω : Oracle} {curBuild : BuildId} {B : BranchSpecs}
    {S S' : Store} {SM : SMStore} {bp : Path} {e : Expr} {env : Env}
    {o : Outcome} {tr : Trace}
    (hHor : HorizonRun Ω curBuild S bp e env o tr S')
    (hCov : CoversHorizon B hHor)
    (hSimS : SimStore B S SM) :
    ∃ SM', Nonempty (SMHorizonRun Ω curBuild SM bp (compileExpr e) env o tr SM') ∧
      SimStore B S' SM' :=
  horizon_to_sm_aux hHor.depth hHor (Nat.le_refl _) hCov hSimS

/-- **Theorem R1b (Source `HorizonCfgRun` ⇒ Compiled `SMCfgRun`)**:
    Any branch execution from `cfg` lifts to `SMCfgRun` from any simulated
    compiled state `st` (including direct O(1) resumed states). -/
theorem horizonCfg_to_smCfg {Ω : Oracle} {curBuild : BuildId} {B : BranchSpecs}
    {S S' : Store} {SM : SMStore} {bp : Path} {b : CompiledBranch}
    {cfg : Cfg} {st : SMState} {o : Outcome} {tr : Trace}
    (hHor : HorizonCfgRun Ω curBuild S bp cfg o tr S')
    (hCov : CoversHorizonCfg B hHor)
    (hSimS : SimStore B S SM)
    (hSimC : SimCfg b cfg st) :
    ∃ SM', Nonempty (SMCfgRun Ω curBuild SM bp b st o tr SM') ∧ SimStore B S' SM' :=
  horizonCfg_to_smCfg_aux hHor.depth hHor (Nat.le_refl _) hCov hSimS hSimC

/-! ### 4. Exact Determinism of the Compiled State Machine (`smHorizon_det`, `smCfg_det`) -/

mutual
  /-- **Theorem R2a (Determinism of `SMHorizonRun`)**:
      The compiled branch state machine is completely deterministic in
      `(Outcome, Trace, SMStore)`. -/
  theorem smHorizon_det {Ω : Oracle} {curBuild : BuildId}
      {SM SM₁ SM₂ : SMStore} {bp : Path} {b : CompiledBranch} {env : Env}
      {o₁ o₂ : Outcome} {tr₁ tr₂ : Trace}
      (h₁ : SMHorizonRun Ω curBuild SM bp b env o₁ tr₁ SM₁)
      (h₂ : SMHorizonRun Ω curBuild SM bp b env o₂ tr₂ SM₂) :
      o₁ = o₂ ∧ tr₁ = tr₂ ∧ SM₁ = SM₂ := by
    match h₁, h₂ with
    | .restoreEnded hU₁, .restoreEnded hU₂ =>
      rw [hU₁] at hU₂; cases hU₂; exact ⟨rfl, rfl, rfl⟩
    | .restoreEnded hU₁, .restorePaused hU₂ _ => rw [hU₁] at hU₂; cases hU₂
    | .restoreEnded hU₁, .fallback hU₂ _ => rw [hU₁] at hU₂; cases hU₂
    | .restorePaused hU₁ _, .restoreEnded hU₂ => rw [hU₁] at hU₂; cases hU₂
    | .restorePaused hU₁ hC₁, .restorePaused hU₂ hC₂ =>
      rw [hU₁] at hU₂; cases hU₂
      exact smCfg_det hC₁ hC₂
    | .restorePaused hU₁ _, .fallback hU₂ _ => rw [hU₁] at hU₂; cases hU₂
    | .fallback hU₁ _, .restoreEnded hU₂ => rw [hU₁] at hU₂; cases hU₂
    | .fallback hU₁ _, .restorePaused hU₂ _ => rw [hU₁] at hU₂; cases hU₂
    | .fallback _ hC₁, .fallback _ hC₂ => exact smCfg_det hC₁ hC₂

  /-- **Theorem R2b (Determinism of `SMCfgRun`)**. -/
  theorem smCfg_det {Ω : Oracle} {curBuild : BuildId}
      {SM SM₁ SM₂ : SMStore} {bp : Path} {b : CompiledBranch} {st : SMState}
      {o₁ o₂ : Outcome} {tr₁ tr₂ : Trace}
      (h₁ : SMCfgRun Ω curBuild SM bp b st o₁ tr₁ SM₁)
      (h₂ : SMCfgRun Ω curBuild SM bp b st o₂ tr₂ SM₂) :
      o₁ = o₂ ∧ tr₁ = tr₂ ∧ SM₁ = SM₂ := by
    match h₁, h₂ with
    | .doneOk _, .doneOk _ => exact ⟨rfl, rfl, rfl⟩
    | .doneOk hD, .pure hp _ => simp [smPureStep, hD] at hp
    | .doneOk hD, .effHit hE _ _ => rw [hD] at hE; cases hE
    | .doneOk hD, .effMiss hE _ _ => rw [hD] at hE; cases hE
    | .doneErr, .doneErr => exact ⟨rfl, rfl, rfl⟩
    | .doneErr, .pure hp _ => simp [smPureStep] at hp
    | .pure hp _, .doneOk hD => simp [smPureStep, hD] at hp
    | .pure hp _, .doneErr => simp [smPureStep] at hp
    | .pure hp₁ hR₁, .pure hp₂ hR₂ =>
      rw [hp₁] at hp₂; cases hp₂
      exact smCfg_det hR₁ hR₂
    | .pure hp _, .effHit hE _ _ => simp [smPureStep, hE] at hp
    | .pure hp _, .effMiss hE _ _ => simp [smPureStep, hE] at hp
    | .pure hp _, .groupSkip hG _ _ => simp [smPureStep, hG] at hp
    | .pure hp _, .groupEnter hG _ _ => simp [smPureStep, hG] at hp
    | .pure hp _, .groupExitOk hG _ => simp [smPureStep, hG] at hp
    | .pure hp _, .groupExitErr _ => simp [smPureStep] at hp
    | .pure hp _, .par hP _ _ _ => simp [smPureStep, hP] at hp
    | .effHit hE _ _, .doneOk hD => rw [hD] at hE; cases hE
    | .effHit hE _ _, .pure hp _ => simp [smPureStep, hE] at hp
    | .effHit hE₁ hH₁ hR₁, .effHit hE₂ hH₂ hR₂ =>
      rw [hE₁] at hE₂; cases hE₂
      rw [hH₁] at hH₂; cases hH₂
      exact smCfg_det hR₁ hR₂
    | .effHit hE₁ hH _, .effMiss hE₂ hM _ =>
      rw [hE₁] at hE₂; cases hE₂
      rw [hH] at hM; cases hM
    | .effHit hE _ _, .groupExitOk hG _ => rw [hE] at hG; cases hG
    | .effMiss hE _ _, .doneOk hD => rw [hD] at hE; cases hE
    | .effMiss hE _ _, .pure hp _ => simp [smPureStep, hE] at hp
    | .effMiss hE₁ hM _, .effHit hE₂ hH _ =>
      rw [hE₁] at hE₂; cases hE₂
      rw [hM] at hH; cases hH
    | .effMiss hE₁ _ hR₁, .effMiss hE₂ _ hR₂ =>
      rw [hE₁] at hE₂; cases hE₂
      rcases smCfg_det hR₁ hR₂ with ⟨rfl, rfl, rfl⟩
      exact ⟨rfl, rfl, rfl⟩
    | .effMiss hE _ _, .groupExitOk hG _ => rw [hE] at hG; cases hG
    | .groupSkip hG _ _, .pure hp _ => simp [smPureStep, hG] at hp
    | .groupSkip hG₁ hS₁ hR₁, .groupSkip hG₂ hS₂ hR₂ =>
      rw [hG₁] at hG₂; cases hG₂
      rw [hS₁] at hS₂; cases hS₂
      exact smCfg_det hR₁ hR₂
    | .groupSkip hG₁ hS _, .groupEnter hG₂ hN _ =>
      rw [hG₁] at hG₂; cases hG₂
      rw [hS] at hN; cases hN
    | .groupSkip hG _ _, .par hP _ _ _ => rw [hG] at hP; cases hP
    | .groupEnter hG _ _, .pure hp _ => simp [smPureStep, hG] at hp
    | .groupEnter hG₁ hN _, .groupSkip hG₂ hS _ =>
      rw [hG₁] at hG₂; cases hG₂
      rw [hN] at hS; cases hS
    | .groupEnter hG₁ _ hR₁, .groupEnter hG₂ _ hR₂ =>
      rw [hG₁] at hG₂; cases hG₂
      exact smCfg_det hR₁ hR₂
    | .groupEnter hG _ _, .par hP _ _ _ => rw [hG] at hP; cases hP
    | .groupExitOk hG _, .pure hp _ => simp [smPureStep, hG] at hp
    | .groupExitOk hG _, .effHit hE _ _ => rw [hG] at hE; cases hE
    | .groupExitOk hG _, .effMiss hE _ _ => rw [hG] at hE; cases hE
    | .groupExitOk _ hR₁, .groupExitOk _ hR₂ => exact smCfg_det hR₁ hR₂
    | .groupExitErr _, .pure hp _ => simp [smPureStep] at hp
    | .groupExitErr hR₁, .groupExitErr hR₂ => exact smCfg_det hR₁ hR₂
    | .par hP _ _ _, .pure hp _ => simp [smPureStep, hP] at hp
    | .par hP _ _ _, .groupSkip hG _ _ => rw [hP] at hG; cases hG
    | .par hP _ _ _, .groupEnter hG _ _ => rw [hP] at hG; cases hG
    | .par hP₁ hL₁ hR₁ hK₁, .par hP₂ hL₂ hR₂ hK₂ =>
      rw [hP₁] at hP₂; cases hP₂
      rcases smHorizon_det hL₁ hL₂ with ⟨rfl, rfl, rfl⟩
      rcases smHorizon_det hR₁ hR₂ with ⟨rfl, rfl, rfl⟩
      rcases smCfg_det hK₁ hK₂ with ⟨rfl, rfl, rfl⟩
      exact ⟨rfl, rfl, rfl⟩
end

/-! ### 6. Direct Termination-Preserving Refinement (Base / No-Pairs Replay Store) -/

/-- Store with no pairs (`pairs _ = none`), used for direct termination-preserving
    refinement of compiled state-machine execution without assuming source termination. -/
def SMStore.noPairs (SM : SMStore) : Prop :=
  ∀ bp, SM.pairs bp = none

theorem SMStore.noPairs_putEffect {SM : SMStore} (h : SM.noPairs) (p : Path) (s : SiteId) (o : Outcome) :
    (SM.putEffect p s o).noPairs := h

theorem SMStore.noPairs_putOutcome {SM : SMStore} (h : SM.noPairs) (p : Path) (o : Outcome) :
    (SM.putOutcome p o).noPairs := h

theorem SMStore.noPairs_usable {curBuild : BuildId} {SM : SMStore} (h : SM.noPairs) (bp : Path) :
    smUsablePair curBuild SM bp = none := by
  simp [smUsablePair, h bp]

/-- Helper: `SimStore` holds trivially for any store with no pairs and matching
    `effects` / `outcomes`. -/
theorem SimStore.of_noPairs (B : BranchSpecs) (SM : SMStore) (hNo : SM.noPairs) :
    SimStore B SM.toBaseStore SM where
  effects_eq := rfl
  outcomes_eq := rfl
  pairs_sim bp _ _ _ := by
    refine ⟨?_, ?_, ?_, ?_⟩
    · simp [SMStore.toBaseStore, hNo bp]
    · intro _ _; simp [SMStore.toBaseStore, hNo bp]
    · intro _ _ h; simp [SMStore.toBaseStore] at h
    · intro _ _ h; rw [hNo bp] at h; cases h

/- Explicit derivation depth for well-founded termination of direct refinement. -/
mutual
  def SMHorizonRun.depth {Ω : Oracle} {curBuild : BuildId}
      {SM SM' : SMStore} {bp : Path} {b : CompiledBranch} {env : Env} {o : Outcome} {tr : Trace} :
      SMHorizonRun Ω curBuild SM bp b env o tr SM' → Nat
    | .restoreEnded _ => 1
    | .restorePaused _ h => h.depth + 1
    | .fallback _ h => h.depth + 1

  def SMCfgRun.depth {Ω : Oracle} {curBuild : BuildId}
      {SM SM' : SMStore} {bp : Path} {b : CompiledBranch} {st : SMState} {o : Outcome} {tr : Trace} :
      SMCfgRun Ω curBuild SM bp b st o tr SM' → Nat
    | .doneOk _ => 1
    | .doneErr => 1
    | .pure _ h => h.depth + 1
    | .effHit _ _ h => h.depth + 1
    | .effMiss _ _ h => h.depth + 1
    | .groupSkip _ _ h => h.depth + 1
    | .groupEnter _ _ h => h.depth + 1
    | .groupExitOk _ h => h.depth + 1
    | .groupExitErr h => h.depth + 1
    | .par _ hL hR hK => hL.depth + hR.depth + hK.depth + 1
end

mutual
  theorem smHorizon_refines_horizon_direct_aux {Ω : Oracle} {curBuild : BuildId}
      {SM SM' : SMStore} {bp : Path} {e : Expr} {env : Env} {o : Outcome} {tr : Trace}
      (n : Nat)
      (hNo : SM.noPairs)
      (hSM : SMHorizonRun Ω curBuild SM bp (compileExpr e) env o tr SM')
      (hD : hSM.depth ≤ n) :
      Nonempty (HorizonRun Ω curBuild SM.toBaseStore bp e env o tr SM'.toBaseStore) ∧
      SM'.noPairs := by
    match hSM with
    | .restoreEnded hUse => rw [SMStore.noPairs_usable hNo] at hUse; cases hUse
    | .restorePaused hUse _ => rw [SMStore.noPairs_usable hNo] at hUse; cases hUse
    | .fallback _ hCfg =>
      have hDn : hCfg.depth ≤ n - 1 := by simp [SMHorizonRun.depth] at hD; omega
      have hLt : n - 1 < n := by simp [SMHorizonRun.depth] at hD; omega
      rcases smCfg_refines_horizonCfg_direct_aux (n - 1) hNo (SimCfg.start e env) hCfg hDn with ⟨⟨hHor⟩, hNo'⟩
      have hNoneS : usablePair curBuild SM.toBaseStore bp = none := by
        simp [usablePair, SMStore.toBaseStore]
      exact ⟨⟨HorizonRun.fallback hNoneS hHor⟩, hNo'⟩
  termination_by (n, 0)
  decreasing_by apply Prod.Lex.left; omega

  theorem smCfg_refines_horizonCfg_direct_aux {Ω : Oracle} {curBuild : BuildId}
      {SM SM' : SMStore} {bp : Path} {b : CompiledBranch}
      {cfg : Cfg} {st : SMState} {o : Outcome} {tr : Trace}
      (n : Nat)
      (hNo : SM.noPairs)
      (hSimC : SimCfg b cfg st)
      (hSM : SMCfgRun Ω curBuild SM bp b st o tr SM')
      (hD : hSM.depth ≤ n) :
      Nonempty (HorizonCfgRun Ω curBuild SM.toBaseStore bp cfg o tr SM'.toBaseStore) ∧
      SM'.noPairs := by
    match hSimC with
    | @SimCfg.eval _ e env rp k pc cont fs hComp hK =>
      have hBase : ∀ (e' : Expr) (cont' : StateId) (k' : Kont),
          CompilesTo b.blocks e' pc cont' →
          SimKont b.blocks k' cont' env fs →
          (match e' with
           | .val _ | .var _ | .group _ _ | .tryCatch _ _ _ | .fail _ | .par _ _ _ => True
           | _ => False) →
          Nonempty (HorizonCfgRun Ω curBuild SM.toBaseStore bp (.eval e' env rp k') o tr SM'.toBaseStore) ∧
          SM'.noPairs := by
        intro e' cont' k' hComp' hK' hAt
        cases e' with
        | val v =>
          have hIns := hComp'.inv_val
          match hSM with
          | .pure hp hRest =>
            have hDn : hRest.depth ≤ n - 1 := by simp [SMCfgRun.depth] at hD; omega
            have hLt : n - 1 < n := by simp [SMCfgRun.depth] at hD; omega
            simp only [smPureStep, hIns, Option.some.injEq] at hp; subst hp
            rcases smCfg_refines_horizonCfg_direct_aux (n - 1) hNo (SimCfg.ret hK') hRest hDn with ⟨⟨hH⟩, hNo'⟩
            exact ⟨⟨HorizonCfgRun.pure rfl hH⟩, hNo'⟩
          | .groupSkip hG _ _ => rw [hIns] at hG; cases hG
          | .groupEnter hG _ _ => rw [hIns] at hG; cases hG
          | .par hP _ _ _ => rw [hIns] at hP; cases hP
        | var x =>
          have hIns := hComp'.inv_var
          match hSM with
          | .pure hp hRest =>
            have hDn : hRest.depth ≤ n - 1 := by simp [SMCfgRun.depth] at hD; omega
            have hLt : n - 1 < n := by simp [SMCfgRun.depth] at hD; omega
            simp only [smPureStep, hIns, Option.some.injEq] at hp; subst hp
            rcases smCfg_refines_horizonCfg_direct_aux (n - 1) hNo (SimCfg.ret hK') hRest hDn with ⟨⟨hH⟩, hNo'⟩
            exact ⟨⟨HorizonCfgRun.pure rfl hH⟩, hNo'⟩
          | .groupSkip hG _ _ => rw [hIns] at hG; cases hG
          | .groupEnter hG _ _ => rw [hIns] at hG; cases hG
          | .par hP _ _ _ => rw [hIns] at hP; cases hP
        | group step body =>
          rcases hComp'.inv_group with ⟨exitId, bodyId, hExit, hCompBody, hEnter⟩
          match hSM with
          | .pure hp _ => simp [smPureStep, hEnter] at hp
          | .groupSkip hG hSkip hRest =>
            have hDn : hRest.depth ≤ n - 1 := by simp [SMCfgRun.depth] at hD; omega
            have hLt : n - 1 < n := by simp [SMCfgRun.depth] at hD; omega
            rw [hEnter] at hG; cases hG
            rcases smCfg_refines_horizonCfg_direct_aux (n - 1) hNo (SimCfg.of_outcome hK') hRest hDn with ⟨⟨hH⟩, hNo'⟩
            exact ⟨⟨HorizonCfgRun.groupSkip hSkip hH⟩, hNo'⟩
          | .groupEnter hG hNone hRest =>
            have hDn : hRest.depth ≤ n - 1 := by simp [SMCfgRun.depth] at hD; omega
            have hLt : n - 1 < n := by simp [SMCfgRun.depth] at hD; omega
            rw [hEnter] at hG; cases hG
            rcases smCfg_refines_horizonCfg_direct_aux (n - 1) hNo
              (SimCfg.eval hCompBody (SimKont.groupEnd hExit hK')) hRest hDn with ⟨⟨hH⟩, hNo'⟩
            exact ⟨⟨HorizonCfgRun.groupEnter hNone hH⟩, hNo'⟩
          | .par hP _ _ _ => rw [hEnter] at hP; cases hP
        | tryCatch body errVar handler =>
          rcases hComp'.inv_tryCatch with ⟨hExitId, hId, tryExitId, bodyId, hExit, hCompH, hTryExit, hCompBody, hEnter⟩
          match hSM with
          | .pure hp hRest =>
            have hDn : hRest.depth ≤ n - 1 := by simp [SMCfgRun.depth] at hD; omega
            have hLt : n - 1 < n := by simp [SMCfgRun.depth] at hD; omega
            simp only [smPureStep, hEnter, Option.some.injEq] at hp; subst hp
            rcases smCfg_refines_horizonCfg_direct_aux (n - 1) hNo
              (SimCfg.eval hCompBody (SimKont.tryBody hTryExit hCompH hExit hK')) hRest hDn with ⟨⟨hH⟩, hNo'⟩
            exact ⟨⟨HorizonCfgRun.pure rfl hH⟩, hNo'⟩
          | .groupSkip hG _ _ => rw [hEnter] at hG; cases hG
          | .groupEnter hG _ _ => rw [hEnter] at hG; cases hG
          | .par hP _ _ _ => rw [hEnter] at hP; cases hP
        | fail errId =>
          have hIns := hComp'.inv_fail
          match hSM with
          | .pure hp hRest =>
            have hDn : hRest.depth ≤ n - 1 := by simp [SMCfgRun.depth] at hD; omega
            have hLt : n - 1 < n := by simp [SMCfgRun.depth] at hD; omega
            simp only [smPureStep, hIns, Option.some.injEq] at hp; subst hp
            rcases smCfg_refines_horizonCfg_direct_aux (n - 1) hNo (SimCfg.unwind hK') hRest hDn with ⟨⟨hH⟩, hNo'⟩
            exact ⟨⟨HorizonCfgRun.pure rfl hH⟩, hNo'⟩
          | .groupSkip hG _ _ => rw [hIns] at hG; cases hG
          | .groupEnter hG _ _ => rw [hIns] at hG; cases hG
          | .par hP _ _ _ => rw [hIns] at hP; cases hP
        | par step left right =>
          have hFork := hComp'.inv_par
          match hSM with
          | .pure hp _ => simp [smPureStep, hFork] at hp
          | .groupSkip hG _ _ => rw [hFork] at hG; cases hG
          | .groupEnter hG _ _ => rw [hFork] at hG; cases hG
          | .par hP hSML hSMR hSMK =>
            have hDL : hSML.depth ≤ n - 1 := by simp [SMCfgRun.depth] at hD; omega
            have hDR : hSMR.depth ≤ n - 1 := by simp [SMCfgRun.depth] at hD; omega
            have hDK : hSMK.depth ≤ n - 1 := by simp [SMCfgRun.depth] at hD; omega
            have hLt : n - 1 < n := by simp [SMCfgRun.depth] at hD; omega
            rw [hFork] at hP; cases hP
            rcases smHorizon_refines_horizon_direct_aux (n - 1) hNo hSML hDL with ⟨⟨hHL⟩, hNo₁⟩
            rcases smHorizon_refines_horizon_direct_aux (n - 1) hNo₁ hSMR hDR with ⟨⟨hHR⟩, hNo₂⟩
            rcases smCfg_refines_horizonCfg_direct_aux (n - 1) hNo₂ (SimCfg.of_outcome hK') hSMK hDK with ⟨⟨hHK⟩, hNo₃⟩
            exact ⟨⟨HorizonCfgRun.par hHL hHR hHK⟩, hNo₃⟩
        | op _ _ _ => exact False.elim hAt
        | letIn _ _ _ => exact False.elim hAt
        | ite _ _ _ => exact False.elim hAt
        | effect _ _ => exact False.elim hAt
        | loop _ _ _ _ _ => exact False.elim hAt
      have hPeel : ∀ (e0 : Expr) (cont0 : StateId) (k0 : Kont),
          CompilesTo b.blocks e0 pc cont0 →
          SimKont b.blocks k0 cont0 env fs →
          Nonempty (HorizonCfgRun Ω curBuild SM.toBaseStore bp (.eval e0 env rp k0) o tr SM'.toBaseStore) ∧
          SM'.noPairs := by
        intro e0
        induction e0 with
        | val v => intro c0 k0 hc hk; exact hBase (.val v) c0 k0 hc hk trivial
        | var x => intro c0 k0 hc hk; exact hBase (.var x) c0 k0 hc hk trivial
        | op f a bExpr iha _ =>
          intro c0 k0 hc hk
          rcases hc.inv_op with ⟨opId, bId, opLId, hOp, hCompB, hOpL, hCompA⟩
          rcases iha opLId (.opL f bExpr env :: k0) hCompA (SimKont.opL hOpL hCompB hOp hk) with ⟨⟨hH⟩, hN⟩
          exact ⟨⟨HorizonCfgRun.pure rfl hH⟩, hN⟩
        | letIn x rhs body ihr _ =>
          intro c0 k0 hc hk
          rcases hc.inv_letIn with ⟨exitId, bodyId, enterId, hExit, hCompBody, hEnter, hCompRhs⟩
          rcases ihr enterId (.letBody x body env :: k0) hCompRhs (SimKont.letBody hEnter hCompBody hExit hk) with ⟨⟨hH⟩, hN⟩
          exact ⟨⟨HorizonCfgRun.pure rfl hH⟩, hN⟩
        | ite c thn els ihc _ _ =>
          intro c0 k0 hc hk
          rcases hc.inv_ite with ⟨thnId, elsId, brId, hCompT, hCompE, hBr, hCompC⟩
          rcases ihc brId (.iteBody thn els env :: k0) hCompC (SimKont.iteBody hBr hCompT hCompE hk) with ⟨⟨hH⟩, hN⟩
          exact ⟨⟨HorizonCfgRun.pure rfl hH⟩, hN⟩
        | effect site arg iha =>
          intro c0 k0 hc hk
          rcases hc.inv_effect with ⟨effId, hEff, hCompArg⟩
          rcases iha effId (.effArg site :: k0) hCompArg (SimKont.effArg hEff hk) with ⟨⟨hH⟩, hN⟩
          exact ⟨⟨HorizonCfgRun.pure rfl hH⟩, hN⟩
        | group step body _ => intro c0 k0 hc hk; exact hBase (.group step body) c0 k0 hc hk trivial
        | loop x init cond step after ihi _ _ _ =>
          intro c0 k0 hc hk
          rcases hc.inv_loop with
            ⟨afterExitId, afterId, nextId, stepId, checkId, condId, initId,
             hAfterExit, hCompAfter, hNext, hCompStep, hCheck, hCompCond, hInit, hCompInit⟩
          rcases ihi initId (.loopInit x cond step after env :: k0) hCompInit
            (SimKont.loopInit hInit hCompCond hCheck hCompStep hNext hCompAfter hAfterExit hk) with ⟨⟨hH⟩, hN⟩
          exact ⟨⟨HorizonCfgRun.pure rfl hH⟩, hN⟩
        | tryCatch body errVar handler _ _ =>
          intro c0 k0 hc hk; exact hBase (.tryCatch body errVar handler) c0 k0 hc hk trivial
        | fail errId => intro c0 k0 hc hk; exact hBase (.fail errId) c0 k0 hc hk trivial
        | par step left right _ _ => intro c0 k0 hc hk; exact hBase (.par step left right) c0 k0 hc hk trivial
      exact hPeel e cont k hComp hK
    | @SimCfg.ret _ v env rp k pc fs hK =>
      match hK with
      | .nil hDone =>
        match hSM with
        | .doneOk _ => exact ⟨⟨HorizonCfgRun.done SM.toBaseStore bp rp (.ok v)⟩, hNo⟩
        | .pure hp _ => simp [smPureStep, hDone] at hp
        | .effHit hE _ _ => rw [hDone] at hE; cases hE
        | .effMiss hE _ _ => rw [hDone] at hE; cases hE
      | .letScope hExit hKOuter =>
        match hSM with
        | .pure hp hRest =>
          have hDn : hRest.depth ≤ n - 1 := by simp [SMCfgRun.depth] at hD; omega
          have hLt : n - 1 < n := by simp [SMCfgRun.depth] at hD; omega
          simp only [smPureStep, hExit, Option.some.injEq] at hp; subst hp
          exact smCfg_refines_horizonCfg_direct_aux (n - 1) hNo (SimCfg.ret hKOuter) hRest hDn
        | .effHit hE _ _ => rw [hExit] at hE; cases hE
        | .effMiss hE _ _ => rw [hExit] at hE; cases hE
      | .opL hOpL hCompB hOp hKOuter =>
        match hSM with
        | .doneOk hD => rw [hOpL] at hD; cases hD
        | .pure hp hRest =>
          have hDn : hRest.depth ≤ n - 1 := by simp [SMCfgRun.depth] at hD; omega
          have hLt : n - 1 < n := by simp [SMCfgRun.depth] at hD; omega
          simp only [smPureStep, hOpL, Option.some.injEq] at hp; subst hp
          rcases smCfg_refines_horizonCfg_direct_aux (n - 1) hNo (SimCfg.eval hCompB (SimKont.opR hOp hKOuter)) hRest hDn with ⟨⟨hH⟩, hNo'⟩
          exact ⟨⟨HorizonCfgRun.pure rfl hH⟩, hNo'⟩
        | .effHit hE _ _ => rw [hOpL] at hE; cases hE
        | .effMiss hE _ _ => rw [hOpL] at hE; cases hE
        | .groupExitOk hG _ => rw [hOpL] at hG; cases hG
      | .opR hOp hKOuter =>
        match hSM with
        | .pure hp hRest =>
          have hDn : hRest.depth ≤ n - 1 := by simp [SMCfgRun.depth] at hD; omega
          have hLt : n - 1 < n := by simp [SMCfgRun.depth] at hD; omega
          simp only [smPureStep, hOp, Option.some.injEq] at hp; subst hp
          rcases smCfg_refines_horizonCfg_direct_aux (n - 1) hNo (SimCfg.ret hKOuter) hRest hDn with ⟨⟨hH⟩, hNo'⟩
          exact ⟨⟨HorizonCfgRun.pure rfl hH⟩, hNo'⟩
        | .effHit hE _ _ => rw [hOp] at hE; cases hE
        | .effMiss hE _ _ => rw [hOp] at hE; cases hE
      | .letBody hEnter hCompBody hExit hKOuter =>
        match hSM with
        | .doneOk hD => rw [hEnter] at hD; cases hD
        | .pure hp hRest =>
          have hDn : hRest.depth ≤ n - 1 := by simp [SMCfgRun.depth] at hD; omega
          have hLt : n - 1 < n := by simp [SMCfgRun.depth] at hD; omega
          simp only [smPureStep, hEnter, Option.some.injEq] at hp; subst hp
          rcases smCfg_refines_horizonCfg_direct_aux (n - 1) hNo
            (SimCfg.eval hCompBody (SimKont.letScope hExit hKOuter)) hRest hDn with ⟨⟨hH⟩, hNo'⟩
          exact ⟨⟨HorizonCfgRun.pure rfl hH⟩, hNo'⟩
        | .effHit hE _ _ => rw [hEnter] at hE; cases hE
        | .effMiss hE _ _ => rw [hEnter] at hE; cases hE
        | .groupExitOk hG _ => rw [hEnter] at hG; cases hG
      | .iteBody hBr hCompT hCompE hKOuter =>
        match hSM with
        | .doneOk hD => rw [hBr] at hD; cases hD
        | .pure hp hRest =>
          have hDn : hRest.depth ≤ n - 1 := by simp [SMCfgRun.depth] at hD; omega
          have hLt : n - 1 < n := by simp [SMCfgRun.depth] at hD; omega
          simp only [smPureStep, hBr] at hp
          cases ht : isTruthy v
          · simp only [ht, Bool.false_eq_true, ite_false, Option.some.injEq] at hp; subst hp
            rcases smCfg_refines_horizonCfg_direct_aux (n - 1) hNo (SimCfg.eval hCompE hKOuter) hRest hDn with ⟨⟨hH⟩, hNo'⟩
            exact ⟨⟨HorizonCfgRun.pure (by simp [pureStep, ht]) hH⟩, hNo'⟩
          · simp only [ht, ite_true, Option.some.injEq] at hp; subst hp
            rcases smCfg_refines_horizonCfg_direct_aux (n - 1) hNo (SimCfg.eval hCompT hKOuter) hRest hDn with ⟨⟨hH⟩, hNo'⟩
            exact ⟨⟨HorizonCfgRun.pure (by simp [pureStep, ht]) hH⟩, hNo'⟩
        | .effHit hE _ _ => rw [hBr] at hE; cases hE
        | .effMiss hE _ _ => rw [hBr] at hE; cases hE
        | .groupExitOk hG _ => rw [hBr] at hG; cases hG
      | .effArg (site := site) hEff hKOuter =>
        match hSM with
        | .doneOk hD => rw [hEff] at hD; cases hD
        | .pure hp _ => simp [smPureStep, hEff] at hp
        | .effHit hE hHit hRest =>
          have hDn : hRest.depth ≤ n - 1 := by simp [SMCfgRun.depth] at hD; omega
          have hLt : n - 1 < n := by simp [SMCfgRun.depth] at hD; omega
          rw [hEff] at hE; cases hE
          rcases smCfg_refines_horizonCfg_direct_aux (n - 1) hNo (SimCfg.of_outcome hKOuter) hRest hDn with ⟨⟨hH⟩, hNo'⟩
          exact ⟨⟨HorizonCfgRun.effHit hHit hH⟩, hNo'⟩
        | .effMiss hE hMiss hRest =>
          have hDn : hRest.depth ≤ n - 1 := by simp [SMCfgRun.depth] at hD; omega
          have hLt : n - 1 < n := by simp [SMCfgRun.depth] at hD; omega
          rw [hEff] at hE; cases hE
          have hNo1 := SMStore.noPairs_putEffect hNo (bp ++ rp) site (Ω (bp ++ rp) site v)
          rcases smCfg_refines_horizonCfg_direct_aux (n - 1) hNo1 (SimCfg.of_outcome hKOuter) hRest hDn with ⟨⟨hH⟩, hNo'⟩
          exact ⟨⟨HorizonCfgRun.effMiss hMiss hH⟩, hNo'⟩
        | .groupExitOk hG _ => rw [hEff] at hG; cases hG
      | .groupEnd (step := step) (outerRp := outerRp) hExitG hKOuter =>
        match hSM with
        | .pure hp _ => simp [smPureStep, hExitG] at hp
        | .effHit hE _ _ => rw [hExitG] at hE; cases hE
        | .effMiss hE _ _ => rw [hExitG] at hE; cases hE
        | .groupExitOk _ hRest =>
          have hDn : hRest.depth ≤ n - 1 := by simp [SMCfgRun.depth] at hD; omega
          have hLt : n - 1 < n := by simp [SMCfgRun.depth] at hD; omega
          have hNo1 := SMStore.noPairs_putOutcome hNo (groupPath bp outerRp step) (.ok v)
          rcases smCfg_refines_horizonCfg_direct_aux (n - 1) hNo1 (SimCfg.ret hKOuter) hRest hDn with ⟨⟨hH⟩, hNo'⟩
          exact ⟨⟨HorizonCfgRun.groupExit hH⟩, hNo'⟩
      | .loopInit hInit hCompC hCheck hCompS hNext hCompA hAfterExit hKOuter =>
        match hSM with
        | .doneOk hD => rw [hInit] at hD; cases hD
        | .pure hp hRest =>
          have hDn : hRest.depth ≤ n - 1 := by simp [SMCfgRun.depth] at hD; omega
          have hLt : n - 1 < n := by simp [SMCfgRun.depth] at hD; omega
          simp only [smPureStep, hInit, Option.some.injEq] at hp; subst hp
          rcases smCfg_refines_horizonCfg_direct_aux (n - 1) hNo
            (SimCfg.eval hCompC (SimKont.loopCond hCheck hCompC hCompS hNext hCompA hAfterExit hKOuter))
            hRest hDn with ⟨⟨hH⟩, hNo'⟩
          exact ⟨⟨HorizonCfgRun.pure rfl hH⟩, hNo'⟩
        | .effHit hE _ _ => rw [hInit] at hE; cases hE
        | .effMiss hE _ _ => rw [hInit] at hE; cases hE
        | .groupExitOk hG _ => rw [hInit] at hG; cases hG
      | .loopCond hCheck hCompC hCompS hNext hCompA hAfterExit hKOuter =>
        match hSM with
        | .pure hp hRest =>
          have hDn : hRest.depth ≤ n - 1 := by simp [SMCfgRun.depth] at hD; omega
          have hLt : n - 1 < n := by simp [SMCfgRun.depth] at hD; omega
          simp only [smPureStep, hCheck] at hp
          cases ht : isTruthy v
          · simp only [ht, Bool.false_eq_true, ite_false, Option.some.injEq] at hp; subst hp
            rcases smCfg_refines_horizonCfg_direct_aux (n - 1) hNo
              (SimCfg.eval hCompA (SimKont.letScope hAfterExit hKOuter)) hRest hDn with ⟨⟨hH⟩, hNo'⟩
            exact ⟨⟨HorizonCfgRun.pure (by simp [pureStep, ht]) hH⟩, hNo'⟩
          · simp only [ht, ite_true, Option.some.injEq] at hp; subst hp
            rcases smCfg_refines_horizonCfg_direct_aux (n - 1) hNo
              (SimCfg.eval hCompS (SimKont.loopStep hNext hCompC hCheck hCompS hCompA hAfterExit hKOuter))
              hRest hDn with ⟨⟨hH⟩, hNo'⟩
            exact ⟨⟨HorizonCfgRun.pure (by simp [pureStep, ht]) hH⟩, hNo'⟩
        | .effHit hE _ _ => rw [hCheck] at hE; cases hE
        | .effMiss hE _ _ => rw [hCheck] at hE; cases hE
      | .loopStep hNext hCompC hCheck hCompS hCompA hAfterExit hKOuter =>
        match hSM with
        | .pure hp hRest =>
          have hDn : hRest.depth ≤ n - 1 := by simp [SMCfgRun.depth] at hD; omega
          have hLt : n - 1 < n := by simp [SMCfgRun.depth] at hD; omega
          simp only [smPureStep, hNext, Option.some.injEq] at hp; subst hp
          rcases smCfg_refines_horizonCfg_direct_aux (n - 1) hNo
            (SimCfg.eval hCompC (SimKont.loopCond hCheck hCompC hCompS hNext hCompA hAfterExit hKOuter))
            hRest hDn with ⟨⟨hH⟩, hNo'⟩
          exact ⟨⟨HorizonCfgRun.pure rfl hH⟩, hNo'⟩
        | .effHit hE _ _ => rw [hNext] at hE; cases hE
        | .effMiss hE _ _ => rw [hNext] at hE; cases hE
      | .tryBody hTryExit _ _ hKOuter =>
        match hSM with
        | .pure hp hRest =>
          have hDn : hRest.depth ≤ n - 1 := by simp [SMCfgRun.depth] at hD; omega
          have hLt : n - 1 < n := by simp [SMCfgRun.depth] at hD; omega
          simp only [smPureStep, hTryExit, Option.some.injEq] at hp; subst hp
          rcases smCfg_refines_horizonCfg_direct_aux (n - 1) hNo (SimCfg.ret hKOuter) hRest hDn with ⟨⟨hH⟩, hNo'⟩
          exact ⟨⟨HorizonCfgRun.pure rfl hH⟩, hNo'⟩
        | .effHit hE _ _ => rw [hTryExit] at hE; cases hE
        | .effMiss hE _ _ => rw [hTryExit] at hE; cases hE
    | @SimCfg.unwind _ errId env envSM rp k pc fs hK =>
      match hK with
      | .nil _ =>
        match hSM with
        | .doneErr => exact ⟨⟨HorizonCfgRun.done SM.toBaseStore bp rp (.err errId)⟩, hNo⟩
        | .pure hp _ => simp [smPureStep] at hp
      | .letScope _ hKOuter =>
        match hSM with
        | .pure hp hRest =>
          have hDn : hRest.depth ≤ n - 1 := by simp [SMCfgRun.depth] at hD; omega
          have hLt : n - 1 < n := by simp [SMCfgRun.depth] at hD; omega
          simp only [smPureStep, Option.some.injEq] at hp; subst hp
          exact smCfg_refines_horizonCfg_direct_aux (n - 1) hNo (SimCfg.unwind hKOuter) hRest hDn
      | .opL _ _ _ hKOuter =>
        rcases smCfg_refines_horizonCfg_direct_aux n hNo (SimCfg.unwind hKOuter) hSM hD with ⟨⟨hH⟩, hNo'⟩
        exact ⟨⟨HorizonCfgRun.pure rfl hH⟩, hNo'⟩
      | .opR _ hKOuter =>
        match hSM with
        | .pure hp hRest =>
          have hDn : hRest.depth ≤ n - 1 := by simp [SMCfgRun.depth] at hD; omega
          have hLt : n - 1 < n := by simp [SMCfgRun.depth] at hD; omega
          simp only [smPureStep, Option.some.injEq] at hp; subst hp
          rcases smCfg_refines_horizonCfg_direct_aux (n - 1) hNo (SimCfg.unwind hKOuter) hRest hDn with ⟨⟨hH⟩, hNo'⟩
          exact ⟨⟨HorizonCfgRun.pure rfl hH⟩, hNo'⟩
      | .letBody _ _ _ hKOuter =>
        rcases smCfg_refines_horizonCfg_direct_aux n hNo (SimCfg.unwind hKOuter) hSM hD with ⟨⟨hH⟩, hNo'⟩
        exact ⟨⟨HorizonCfgRun.pure rfl hH⟩, hNo'⟩
      | .iteBody _ _ _ hKOuter =>
        rcases smCfg_refines_horizonCfg_direct_aux n hNo (SimCfg.unwind hKOuter) hSM hD with ⟨⟨hH⟩, hNo'⟩
        exact ⟨⟨HorizonCfgRun.pure rfl hH⟩, hNo'⟩
      | .effArg _ hKOuter =>
        rcases smCfg_refines_horizonCfg_direct_aux n hNo (SimCfg.unwind hKOuter) hSM hD with ⟨⟨hH⟩, hNo'⟩
        exact ⟨⟨HorizonCfgRun.pure rfl hH⟩, hNo'⟩
      | .groupEnd (step := step) (outerRp := outerRp) _ hKOuter =>
        match hSM with
        | .pure hp _ => simp [smPureStep] at hp
        | .groupExitErr hRest =>
          have hDn : hRest.depth ≤ n - 1 := by simp [SMCfgRun.depth] at hD; omega
          have hLt : n - 1 < n := by simp [SMCfgRun.depth] at hD; omega
          have hNo1 := SMStore.noPairs_putOutcome hNo (groupPath bp outerRp step) (.err errId)
          rcases smCfg_refines_horizonCfg_direct_aux (n - 1) hNo1 (SimCfg.unwind hKOuter) hRest hDn with ⟨⟨hH⟩, hNo'⟩
          exact ⟨⟨HorizonCfgRun.groupExit hH⟩, hNo'⟩
      | .loopInit _ _ _ _ _ _ _ hKOuter =>
        rcases smCfg_refines_horizonCfg_direct_aux n hNo (SimCfg.unwind hKOuter) hSM hD with ⟨⟨hH⟩, hNo'⟩
        exact ⟨⟨HorizonCfgRun.pure rfl hH⟩, hNo'⟩
      | .loopCond _ _ _ _ _ _ hKOuter =>
        match hSM with
        | .pure hp hRest =>
          have hDn : hRest.depth ≤ n - 1 := by simp [SMCfgRun.depth] at hD; omega
          have hLt : n - 1 < n := by simp [SMCfgRun.depth] at hD; omega
          simp only [smPureStep, Option.some.injEq] at hp; subst hp
          rcases smCfg_refines_horizonCfg_direct_aux (n - 1) hNo (SimCfg.unwind hKOuter) hRest hDn with ⟨⟨hH⟩, hNo'⟩
          exact ⟨⟨HorizonCfgRun.pure rfl hH⟩, hNo'⟩
      | .loopStep _ _ _ _ _ _ hKOuter =>
        match hSM with
        | .pure hp hRest =>
          have hDn : hRest.depth ≤ n - 1 := by simp [SMCfgRun.depth] at hD; omega
          have hLt : n - 1 < n := by simp [SMCfgRun.depth] at hD; omega
          simp only [smPureStep, Option.some.injEq] at hp; subst hp
          rcases smCfg_refines_horizonCfg_direct_aux (n - 1) hNo (SimCfg.unwind hKOuter) hRest hDn with ⟨⟨hH⟩, hNo'⟩
          exact ⟨⟨HorizonCfgRun.pure rfl hH⟩, hNo'⟩
      | .tryBody _ hCompH hExit hKOuter =>
        match hSM with
        | .pure hp hRest =>
          have hDn : hRest.depth ≤ n - 1 := by simp [SMCfgRun.depth] at hD; omega
          have hLt : n - 1 < n := by simp [SMCfgRun.depth] at hD; omega
          simp only [smPureStep, Option.some.injEq] at hp; subst hp
          rcases smCfg_refines_horizonCfg_direct_aux (n - 1) hNo
            (SimCfg.eval hCompH (SimKont.letScope hExit hKOuter)) hRest hDn with ⟨⟨hH⟩, hNo'⟩
          exact ⟨⟨HorizonCfgRun.pure rfl hH⟩, hNo'⟩
  termination_by (n, cfg.kont.length)
  decreasing_by
    all_goals (first | (apply Prod.Lex.left; omega) | (apply Prod.Lex.right; simp [Cfg.kont]; try omega))
end

/-- **Theorem R3a (Direct Termination-Preserving Refinement: `SMHorizonRun` ⇒ `HorizonRun`)**:
    For a compiled state machine running over a durable store with no pairs,
    termination of `SMHorizonRun` directly constructs a `HorizonRun` (without
    assuming source termination!) producing the exact same `(Outcome, Trace)`
    and durable history! -/
theorem smHorizon_refines_horizon_direct {Ω : Oracle} {curBuild : BuildId}
    {SM SM' : SMStore} {bp : Path} {e : Expr} {env : Env} {o : Outcome} {tr : Trace}
    (hNo : SM.noPairs)
    (hSM : SMHorizonRun Ω curBuild SM bp (compileExpr e) env o tr SM') :
    Nonempty (HorizonRun Ω curBuild SM.toBaseStore bp e env o tr SM'.toBaseStore) ∧
    SM'.noPairs :=
  smHorizon_refines_horizon_direct_aux hSM.depth hNo hSM (Nat.le_refl _)

/-- **Theorem R3b (Direct Termination-Preserving Refinement: `SMCfgRun` ⇒ `HorizonCfgRun`)**:
    Directly translates any compiled `SMCfgRun` from a simulated state `st`
    into a source `HorizonCfgRun` from `cfg` with identical `(Outcome, Trace, history)`. -/
theorem smCfg_refines_horizonCfg_direct {Ω : Oracle} {curBuild : BuildId}
    {SM SM' : SMStore} {bp : Path} {b : CompiledBranch}
    {cfg : Cfg} {st : SMState} {o : Outcome} {tr : Trace}
    (hNo : SM.noPairs)
    (hSimC : SimCfg b cfg st)
    (hSM : SMCfgRun Ω curBuild SM bp b st o tr SM') :
    Nonempty (HorizonCfgRun Ω curBuild SM.toBaseStore bp cfg o tr SM'.toBaseStore) ∧
    SM'.noPairs :=
  smCfg_refines_horizonCfg_direct_aux hSM.depth hNo hSimC hSM (Nat.le_refl _)

/-! ### 7. End-to-End Compiled Event Horizon Refinement Corollaries -/

/-- **Theorem R4a (Compiled State Machine with Event Horizon Pairs Refines `HorizonRun`)**:
    Whenever `S` and `SM` are simulated stores (`SimStore B S SM`, including
    arbitrary nested `SMState` Event Horizon pairs!) and the source workflow
    executes via `HorizonRun`, any execution of the compiled branch state machine
    `SMHorizonRun` yields the **exact same `Outcome`, external-call `Trace`, and
    final durable history (`effects` and `outcomes`)**. -/
theorem sm_refines_horizon {Ω : Oracle} {curBuild : BuildId} {B : BranchSpecs}
    {S S' : Store} {SM SM' : SMStore} {bp : Path} {e : Expr} {env : Env}
    {o₁ o₂ : Outcome} {tr₁ tr₂ : Trace}
    (hSimS : SimStore B S SM)
    (hHor : HorizonRun Ω curBuild S bp e env o₁ tr₁ S')
    (hCov : CoversHorizon B hHor)
    (hSM : SMHorizonRun Ω curBuild SM bp (compileExpr e) env o₂ tr₂ SM') :
    o₂ = o₁ ∧ tr₂ = tr₁ ∧ SimStore B S' SM' := by
  rcases horizon_to_sm hHor hCov hSimS with ⟨SM₁, ⟨hSM₁⟩, hSimS'⟩
  rcases smHorizon_det hSM hSM₁ with ⟨rfl, rfl, rfl⟩
  exact ⟨rfl, rfl, hSimS'⟩

/-- **Theorem R4b (Compiled State Machine with Event Horizon Pairs Refines `HorizonCfgRun`)**:
    Configuration-level refinement from any directly resumed compiled `SMState` `st`
    simulating `cfg`. -/
theorem smCfg_refines_horizonCfg {Ω : Oracle} {curBuild : BuildId} {B : BranchSpecs}
    {S S' : Store} {SM SM' : SMStore} {bp : Path} {b : CompiledBranch}
    {cfg : Cfg} {st : SMState} {o₁ o₂ : Outcome} {tr₁ tr₂ : Trace}
    (hSimS : SimStore B S SM)
    (hSimC : SimCfg b cfg st)
    (hHor : HorizonCfgRun Ω curBuild S bp cfg o₁ tr₁ S')
    (hCov : CoversHorizonCfg B hHor)
    (hSM : SMCfgRun Ω curBuild SM bp b st o₂ tr₂ SM') :
    o₂ = o₁ ∧ tr₂ = tr₁ ∧ SimStore B S' SM' := by
  rcases horizonCfg_to_smCfg hHor hCov hSimS hSimC with ⟨SM₁, ⟨hSM₁⟩, hSimS'⟩
  rcases smCfg_det hSM hSM₁ with ⟨rfl, rfl, rfl⟩
  exact ⟨rfl, rfl, hSimS'⟩

/-- **Theorem R5 (End-to-End Compiler Correctness: Compiled SM + Event Horizon ≡ Replay & Ref)**:
    Given a horizon-sound, oracle-consistent store `S` simulated by compiled
    store `SM` (holding `SMState` pairs), if `ReplayRun` computes `(o, tr, S')`:
    1. `compileExpr e` passes the static IR verifier (`verifyBranch = true`);
    2. `SMHorizonRun` executes directly from `SM` (jumping O(1) to saved `StateId`s)
       to the **exact same `Outcome` `o`, exact same external-call `Trace` `tr`**,
       and simulated final store `SM'`;
    3. Every `SMHorizonRun` agrees deterministically with `ReplayRun` and `RefRun`. -/
theorem compiled_horizon_equiv_replay_and_ref {Ω : Oracle} {curBuild : BuildId}
    {B : BranchSpecs} {spec : ExecSpec}
    {S S' : Store} {SM : SMStore} {bp : Path} {e : Expr} {env : Env}
    {o : Outcome} {tr : Trace}
    (hSound : HorizonSound curBuild B S)
    (hOk : StoreOracleOk Ω spec S)
    (hSimS : SimStore B S SM)
    (hB : B bp = some (e, env))
    (hRep : ReplayRun Ω S bp (.start e env) o tr S')
    (hCov : CoversReplay B hRep)
    (hSpec : ∀ n (hN : ReplayRunN Ω n S bp (.start e env) o tr S'), ReplayMatchesSpecFull spec hN) :
    verifyBranch (compileExpr e) = true ∧
    (∃ SM', Nonempty (SMHorizonRun Ω curBuild SM bp (compileExpr e) env o tr SM') ∧
      SimStore B S' SM') ∧
    RefRun Ω bp (.start e env) o := by
  rcases replay_to_horizon hSound hB hRep hCov with ⟨hHor, hCovH⟩
  have hRef := (horizon_to_ref hSound hOk hHor hCovH hSpec).1
  exact ⟨compileExpr_verified e, horizon_to_sm hHor hCovH hSimS, hRef⟩

end EventHorizon

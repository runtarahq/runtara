-- Copyright (C) 2026 SyncMyOrders Sp. z o.o.
-- SPDX-License-Identifier: AGPL-3.0-or-later

import EventHorizon.Eval

/-!
# Core Event Horizon Theorems

This module proves the main soundness and equivalence theorems of the Event
Horizon model (zero `sorry`, Lean 4 core only):

1. **Restore ≡ Replay (Outcome, External Call Trace, and Resulting Store)**:
   `horizon_to_replay`, `replay_to_horizon`, `horizon_eq_replay_results`, and
   `horizon_det`.
2. **Replay ≡ Reference & Restore ≡ Reference**:
   `replayN_to_ref` and `horizon_to_ref`.
3. **Record-Before-Pair & Multi-Crash Soundness**:
   `replay_implies_cachedRun`, `livePrefix_implies_cachedPrefix`,
   `putPair_ended_sound`, `putPair_paused_sound`, plus preservation under
   adversarial pair drops, stale pairs, and wrong-build pairs.
4. **Branch Independence (No Domino Effect)**:
   `branch_independence_drop`.
5. **Safe Pruning Behind the Horizon**:
   `horizon_prune_effect` and `pruning_behind_ended_branch`.
6. **Deferred Errors Raised Once (Spike S3)**:
   `deferred_error_caught_once`.
-/

namespace EventHorizon

/-! ### 1. Restore ≡ Replay (Exact Outcome, External Call Trace, and Store) -/

/-- Extract `PairValid` and non-staleness from `HorizonSound` and `usablePair`. -/
theorem usablePair_valid {curBuild : BuildId} {B : BranchSpecs} {S : Store}
    {bp : Path} {e : Expr} {env : Env} {ps : PairState}
    (hSound : HorizonSound curBuild B S)
    (hB : B bp = some (e, env))
    (hUse : usablePair curBuild S bp = some ps) :
    PairValid S bp e env ps ∧ isStale S bp ps = false := by
  simp only [usablePair] at hUse
  cases hP : S.pairs bp with
  | none => rw [hP] at hUse; contradiction
  | some pair =>
    rw [hP] at hUse
    by_cases hCond : pair.build = curBuild ∧ isStale S bp pair.state = false
    · simp only [hCond, and_self, ite_true, Option.some.injEq] at hUse
      subst hUse
      exact ⟨hSound bp e env pair hB hP hCond.1, hCond.2⟩
    · simp only [hCond, ite_false] at hUse
      contradiction

mutual
  /-- `HorizonRun` grows history monotonically and never mutates `pairs`. -/
  theorem horizonRun_histLe {Ω : Oracle} {curBuild : BuildId}
      {S S' : Store} {bp : Path} {e : Expr} {env : Env} {o : Outcome} {tr : Trace}
      (h : HorizonRun Ω curBuild S bp e env o tr S') :
      HistLe S S' ∧ S'.pairs = S.pairs :=
    match h with
    | .restoreEnded _ => ⟨HistLe.refl _, rfl⟩
    | .restorePaused _ hCfg => horizonCfgRun_histLe hCfg
    | .fallback _ hCfg => horizonCfgRun_histLe hCfg

  /-- `HorizonCfgRun` grows history monotonically and never mutates `pairs`. -/
  theorem horizonCfgRun_histLe {Ω : Oracle} {curBuild : BuildId}
      {S S' : Store} {bp : Path} {cfg : Cfg} {o : Outcome} {tr : Trace}
      (h : HorizonCfgRun Ω curBuild S bp cfg o tr S') :
      HistLe S S' ∧ S'.pairs = S.pairs :=
    match h with
    | .done _ _ _ _ => ⟨HistLe.refl _, rfl⟩
    | .pure _ hRest => horizonCfgRun_histLe hRest
    | .effHit _ hRest => horizonCfgRun_histLe hRest
    | .effMiss _ hRest =>
      let ih := horizonCfgRun_histLe hRest
      ⟨(HistLe.putEffect _ _ _ _).trans ih.1, ih.2⟩
    | .groupSkip _ hRest => horizonCfgRun_histLe hRest
    | .groupEnter _ hRest => horizonCfgRun_histLe hRest
    | .groupExit hRest =>
      let ih := horizonCfgRun_histLe hRest
      ⟨(HistLe.putOutcome _ _ _).trans ih.1, ih.2⟩
    | .par hL hR hK =>
      let ihL := horizonRun_histLe hL
      let ihR := horizonRun_histLe hR
      let ihK := horizonCfgRun_histLe hK
      ⟨ihL.1.trans (ihR.1.trans ihK.1), ihK.2.trans (ihR.2.trans ihL.2)⟩
end

mutual
  /-- **Theorem 1a (Restore ⇒ Replay)**:
      Under a horizon-sound store `S`, any recursive Event Horizon run at arbitrary
      nesting depth of `par` yields a classic top-down `ReplayRun` with the **exact
      same `Outcome`, external-call `Trace`, and final `Store`**. -/
  theorem horizon_to_replay {Ω : Oracle} {curBuild : BuildId} {B : BranchSpecs}
      {S S' : Store} {bp : Path} {e : Expr} {env : Env} {o : Outcome} {tr : Trace}
      (hSound : HorizonSound curBuild B S)
      (hHor : HorizonRun Ω curBuild S bp e env o tr S')
      (hCov : CoversHorizon B hHor) :
      Nonempty (ReplayRun Ω S bp (.start e env) o tr S') := by
    match hHor with
    | .restoreEnded hUse =>
      have ⟨hValid, _⟩ := usablePair_valid hSound hCov hUse
      rcases hValid with ⟨hCached⟩
      exact ⟨hCached.toReplay⟩
    | .restorePaused hUse hCfg =>
      have ⟨hValid, hNotStale⟩ := usablePair_valid hSound hCov.1 hUse
      rcases hValid hNotStale with ⟨hPfx⟩
      rcases horizonCfg_to_replay hSound hCfg hCov.2 with ⟨hRep⟩
      exact ⟨hPfx.prependReplay hRep⟩
    | .fallback _ hCfg =>
      exact horizonCfg_to_replay hSound hCfg hCov.2

  /-- Configuration-level companion to `horizon_to_replay`. -/
  theorem horizonCfg_to_replay {Ω : Oracle} {curBuild : BuildId} {B : BranchSpecs}
      {S S' : Store} {bp : Path} {cfg : Cfg} {o : Outcome} {tr : Trace}
      (hSound : HorizonSound curBuild B S)
      (hHor : HorizonCfgRun Ω curBuild S bp cfg o tr S')
      (hCov : CoversHorizonCfg B hHor) :
      Nonempty (ReplayRun Ω S bp cfg o tr S') := by
    match hHor with
    | .done S bp rp o => exact ⟨ReplayRun.done S bp rp o⟩
    | .pure hp hRest =>
      rcases horizonCfg_to_replay hSound hRest hCov with ⟨hR⟩
      exact ⟨ReplayRun.pure hp hR⟩
    | .effHit hHit hRest =>
      rcases horizonCfg_to_replay hSound hRest hCov with ⟨hR⟩
      exact ⟨ReplayRun.effHit hHit hR⟩
    | .effMiss hMiss hRest =>
      rcases horizonCfg_to_replay (hSound.putEffect _ _ _) hRest hCov with ⟨hR⟩
      exact ⟨ReplayRun.effMiss hMiss hR⟩
    | .groupSkip hSkip hRest =>
      rcases horizonCfg_to_replay hSound hRest hCov with ⟨hR⟩
      exact ⟨ReplayRun.groupSkip hSkip hR⟩
    | .groupEnter hNone hRest =>
      rcases horizonCfg_to_replay hSound hRest hCov with ⟨hR⟩
      exact ⟨ReplayRun.groupEnter hNone hR⟩
    | .groupExit hRest =>
      rcases horizonCfg_to_replay (hSound.putOutcome _ _) hRest hCov with ⟨hR⟩
      exact ⟨ReplayRun.groupExit hR⟩
    | .par hL hR hK =>
      rcases horizon_to_replay hSound hL hCov.1 with ⟨hRL⟩
      have hLeL := horizonRun_histLe hL
      have hS₁ : HorizonSound curBuild B _ :=
        hSound.mono hLeL.1 (fun _ _ hp _ => by rwa [← hLeL.2])
      rcases horizon_to_replay hS₁ hR hCov.2.1 with ⟨hRR⟩
      have hLeR := horizonRun_histLe hR
      have hS₂ : HorizonSound curBuild B _ :=
        hS₁.mono hLeR.1 (fun _ _ hp _ => by rwa [← hLeR.2])
      rcases horizonCfg_to_replay hS₂ hK hCov.2.2 with ⟨hRK⟩
      exact ⟨ReplayRun.par hRL hRR hRK⟩
end

/-- Stripping a `CachedPrefix` from the front of a `HorizonCfgRun` preserves
    `(o, tr, S')` and `CoversHorizonCfg`. -/
theorem CachedPrefix.stripHorizonCfg {Ω : Oracle} {curBuild : BuildId} {B : BranchSpecs}
    {S S' : Store} {bp : Path} {cfg₁ cfg₂ : Cfg} {o : Outcome} {tr : Trace}
    (hSound : HorizonSound curBuild B S)
    (hPfx : CachedPrefix S bp cfg₁ cfg₂)
    (hHor : HorizonCfgRun Ω curBuild S bp cfg₁ o tr S')
    (hCov : CoversHorizonCfg B hHor) :
    ∃ hHor' : HorizonCfgRun Ω curBuild S bp cfg₂ o tr S', CoversHorizonCfg B hHor' := by
  induction hPfx with
  | refl => exact ⟨hHor, hCov⟩
  | pure hp _ ih =>
    cases hHor with
    | done => simp [pureStep] at hp
    | pure hp' hHor' =>
      rw [hp] at hp'; cases hp'
      exact ih hHor' hCov
    | effHit => simp [pureStep] at hp
    | effMiss => simp [pureStep] at hp
    | groupSkip => simp [pureStep] at hp
    | groupEnter => simp [pureStep] at hp
    | groupExit => simp [pureStep] at hp
    | par => simp [pureStep] at hp
  | effHit hHit _ ih =>
    cases hHor with
    | pure hp _ => simp [pureStep] at hp
    | effHit hHit' hHor' =>
      rw [hHit] at hHit'; cases hHit'
      exact ih hHor' hCov
    | effMiss hMiss _ => rw [hHit] at hMiss; contradiction
  | groupSkip hSkip _ ih =>
    cases hHor with
    | pure hp _ => simp [pureStep] at hp
    | groupSkip hSkip' hHor' =>
      rw [hSkip] at hSkip'; cases hSkip'
      exact ih hHor' hCov
    | groupEnter hNone _ => rw [hSkip] at hNone; contradiction
  | groupEnter hNone _ ih =>
    cases hHor with
    | pure hp _ => simp [pureStep] at hp
    | groupSkip hSkip _ => rw [hNone] at hSkip; contradiction
    | groupEnter _ hHor' => exact ih hHor' hCov
  | par hL hR _ ih =>
    cases hHor with
    | pure hp _ => simp [pureStep] at hp
    | par hHL hHR hHK =>
      rcases horizon_to_replay hSound hHL hCov.1 with ⟨hRL⟩
      have hDetL := ReplayRun.det (hL.toReplay (Ω := Ω)) hRL
      rcases hDetL with ⟨rfl, rfl, rfl⟩
      rcases horizon_to_replay hSound hHR hCov.2.1 with ⟨hRR⟩
      have hDetR := ReplayRun.det (hR.toReplay (Ω := Ω)) hRR
      rcases hDetR with ⟨rfl, rfl, rfl⟩
      exact ih hHK hCov.2.2

/-- Lift a branch-level `HorizonCfgRun` from `Cfg.start e env` to `HorizonRun`. -/
theorem horizonCfg_to_horizonRun {Ω : Oracle} {curBuild : BuildId} {B : BranchSpecs}
    {S S' : Store} {bp : Path} {e : Expr} {env : Env} {o : Outcome} {tr : Trace}
    (hSound : HorizonSound curBuild B S)
    (hB : B bp = some (e, env))
    (hRep : ReplayRun Ω S bp (.start e env) o tr S')
    (hCfg : HorizonCfgRun Ω curBuild S bp (.start e env) o tr S')
    (hCov : CoversHorizonCfg B hCfg) :
    ∃ hHor : HorizonRun Ω curBuild S bp e env o tr S', CoversHorizon B hHor := by
  cases hUse : usablePair curBuild S bp with
  | none =>
    exact ⟨HorizonRun.fallback hUse hCfg, ⟨hB, hCov⟩⟩
  | some ps =>
    have ⟨hValid, hNotStale⟩ := usablePair_valid hSound hB hUse
    cases ps with
    | ended oE =>
      rcases hValid with ⟨hC⟩
      have hDet := ReplayRun.det (hC.toReplay (Ω := Ω)) hRep
      rcases hDet with ⟨rfl, rfl, rfl⟩
      exact ⟨HorizonRun.restoreEnded hUse, hB⟩
    | paused cfgP =>
      rcases hValid hNotStale with ⟨hPfx⟩
      rcases hPfx.stripHorizonCfg hSound hCfg hCov with ⟨hCfg', hCov'⟩
      exact ⟨HorizonRun.restorePaused hUse hCfg', ⟨hB, hCov'⟩⟩

/-- Lift any `ReplayRun` from `cfg` to `HorizonCfgRun` under a horizon-sound store. -/
theorem replay_to_horizonCfg {Ω : Oracle} {curBuild : BuildId} {B : BranchSpecs}
    {S S' : Store} {bp : Path} {cfg : Cfg} {o : Outcome} {tr : Trace}
    (hSound : HorizonSound curBuild B S)
    (hRep : ReplayRun Ω S bp cfg o tr S')
    (hCov : CoversReplay B hRep) :
    ∃ hHor : HorizonCfgRun Ω curBuild S bp cfg o tr S', CoversHorizonCfg B hHor := by
  induction hRep with
  | done S bp rp o =>
    exact ⟨HorizonCfgRun.done S bp rp o, trivial⟩
  | pure hp _ ih =>
    rcases ih hSound hCov with ⟨hH, hC⟩
    exact ⟨HorizonCfgRun.pure hp hH, hC⟩
  | effHit hHit _ ih =>
    rcases ih hSound hCov with ⟨hH, hC⟩
    exact ⟨HorizonCfgRun.effHit hHit hH, hC⟩
  | effMiss hMiss _ ih =>
    rcases ih (hSound.putEffect _ _ _) hCov with ⟨hH, hC⟩
    exact ⟨HorizonCfgRun.effMiss hMiss hH, hC⟩
  | groupSkip hSkip _ ih =>
    rcases ih hSound hCov with ⟨hH, hC⟩
    exact ⟨HorizonCfgRun.groupSkip hSkip hH, hC⟩
  | groupEnter hNone _ ih =>
    rcases ih hSound hCov with ⟨hH, hC⟩
    exact ⟨HorizonCfgRun.groupEnter hNone hH, hC⟩
  | groupExit _ ih =>
    rcases ih (hSound.putOutcome _ _) hCov with ⟨hH, hC⟩
    exact ⟨HorizonCfgRun.groupExit hH, hC⟩
  | @par S S₁ S₂ S₃ bp rp step left right env k oL oR o trL trR trK hL hR _ ihL ihR ihK =>
    rcases hCov with ⟨hBL, hBR, hCovL, hCovR, hCovK⟩
    rcases ihL hSound hCovL with ⟨hCfgL, hCCfgL⟩
    rcases horizonCfg_to_horizonRun hSound hBL hL hCfgL hCCfgL with ⟨hHL, hCHL⟩
    have hLeL := hL.histLe
    have hS₁ : HorizonSound curBuild B S₁ :=
      hSound.mono hLeL.1 (fun _ _ hp _ => by rwa [← hLeL.2])
    rcases ihR hS₁ hCovR with ⟨hCfgR, hCCfgR⟩
    rcases horizonCfg_to_horizonRun hS₁ hBR hR hCfgR hCCfgR with ⟨hHR, hCHR⟩
    have hLeR := hR.histLe
    have hS₂ : HorizonSound curBuild B S₂ :=
      hS₁.mono hLeR.1 (fun _ _ hp _ => by rwa [← hLeR.2])
    rcases ihK hS₂ hCovK with ⟨hHK, hCHK⟩
    exact ⟨HorizonCfgRun.par hHL hHR hHK, ⟨hCHL, hCHR, hCHK⟩⟩

/-- **Theorem 1b (Replay ⇒ Restore)**:
    Under a horizon-sound store `S`, any top-down `ReplayRun` lifts to a
    recursive `HorizonRun` producing the **exact same `Outcome`, external-call
    `Trace`, and final `Store`**. -/
theorem replay_to_horizon {Ω : Oracle} {curBuild : BuildId} {B : BranchSpecs}
    {S S' : Store} {bp : Path} {e : Expr} {env : Env} {o : Outcome} {tr : Trace}
    (hSound : HorizonSound curBuild B S)
    (hB : B bp = some (e, env))
    (hRep : ReplayRun Ω S bp (.start e env) o tr S')
    (hCov : CoversReplay B hRep) :
    ∃ hHor : HorizonRun Ω curBuild S bp e env o tr S', CoversHorizon B hHor := by
  rcases replay_to_horizonCfg hSound hRep hCov with ⟨hCfg, hCCfg⟩
  exact horizonCfg_to_horizonRun hSound hB hRep hCfg hCCfg

/-- **Theorem 1c (Exact Result & Trace Equality)**:
    Whenever both `HorizonRun` and `ReplayRun` execute from a horizon-sound store,
    they agree identically on `(Outcome, Trace, Store)`. -/
theorem horizon_eq_replay_results {Ω : Oracle} {curBuild : BuildId} {B : BranchSpecs}
    {S S₁ S₂ : Store} {bp : Path} {e : Expr} {env : Env}
    {o₁ o₂ : Outcome} {tr₁ tr₂ : Trace}
    (hSound : HorizonSound curBuild B S)
    (hHor : HorizonRun Ω curBuild S bp e env o₁ tr₁ S₁)
    (hCov : CoversHorizon B hHor)
    (hRep : ReplayRun Ω S bp (.start e env) o₂ tr₂ S₂) :
    o₁ = o₂ ∧ tr₁ = tr₂ ∧ S₁ = S₂ := by
  rcases horizon_to_replay hSound hHor hCov with ⟨hR₁⟩
  exact ReplayRun.det hR₁ hRep

/-- Determinism of `HorizonRun` under a horizon-sound store. -/
theorem horizon_det {Ω : Oracle} {curBuild : BuildId} {B : BranchSpecs}
    {S S₁ S₂ : Store} {bp : Path} {e : Expr} {env : Env}
    {o₁ o₂ : Outcome} {tr₁ tr₂ : Trace}
    (hSound : HorizonSound curBuild B S)
    (h₁ : HorizonRun Ω curBuild S bp e env o₁ tr₁ S₁)
    (hCov₁ : CoversHorizon B h₁)
    (h₂ : HorizonRun Ω curBuild S bp e env o₂ tr₂ S₂)
    (hCov₂ : CoversHorizon B h₂) :
    o₁ = o₂ ∧ tr₁ = tr₂ ∧ S₁ = S₂ := by
  rcases horizon_to_replay hSound h₁ hCov₁ with ⟨hR₁⟩
  rcases horizon_to_replay hSound h₂ hCov₂ with ⟨hR₂⟩
  exact ReplayRun.det hR₁ hR₂

/-! ### 2. Structural Path-Length Invariant and Group Splitting -/

/-- Relative path of a configuration. -/
@[simp] def Cfg.rp : Cfg → Path
  | .eval _ _ rp _ => rp
  | .apply _ rp _  => rp

/-- Path-length lower bound: every frame on `k` (and `rp` itself) has path
    length at least `L`, so no inner group or parallel branch can ever write an
    outcome at a path of length `≤ bp.length + L`. -/
def KontAtLeast (L : Nat) : Kont → Prop
  | [] => True
  | .groupEnd _ outerRp :: k => L ≤ outerRp.length ∧ KontAtLeast L k
  | .loopCond _ _ _ _ _ _ _ outerRp :: k => L ≤ outerRp.length ∧ KontAtLeast L k
  | .loopStep _ _ _ _ _ _ outerRp :: k => L ≤ outerRp.length ∧ KontAtLeast L k
  | _ :: k => KontAtLeast L k

def CfgAtLeast (L : Nat) (cfg : Cfg) : Prop :=
  L ≤ cfg.rp.length ∧ KontAtLeast L cfg.kont

theorem pureStep_preserves_atLeast {L : Nat} {cfg cfg' : Cfg}
    (hL : CfgAtLeast L cfg) (hp : pureStep cfg = some cfg') :
    CfgAtLeast L cfg' := by
  rcases hL with ⟨hRp, hK⟩
  cases cfg with
  | eval e env rp k =>
    cases e <;> simp [pureStep] at hp <;> subst hp <;> exact ⟨hRp, hK⟩
  | apply o rp k =>
    simp only [Cfg.rp, Cfg.kont] at hRp hK
    cases k with
    | nil => simp [pureStep] at hp
    | cons f rest =>
      cases o with
      | ok v =>
        cases f <;> simp [pureStep] at hp
        · subst hp; exact ⟨hRp, hK⟩
        · subst hp; exact ⟨hRp, hK⟩
        · subst hp; exact ⟨hRp, hK⟩
        · subst hp; exact ⟨hRp, hK⟩
        · subst hp
          refine ⟨?_, ⟨hRp, hK⟩⟩
          simp [List.length_append]; omega
        · cases ht : isTruthy v <;> simp only [ht, Bool.false_eq_true, ite_true, ite_false, Option.some.injEq] at hp
          · subst hp; exact ⟨hK.1, hK.2⟩
          · subst hp
            refine ⟨?_, ⟨hK.1, hK.2⟩⟩
            simp [List.length_append]; have := hK.1; omega
        · subst hp
          refine ⟨?_, ⟨hK.1, hK.2⟩⟩
          simp [List.length_append]; have := hK.1; omega
        · subst hp; exact ⟨hRp, hK⟩
      | err e =>
        cases f <;> simp [pureStep] at hp <;> subst hp
        all_goals
          first
          | exact ⟨hRp, hK⟩
          | exact ⟨hK.1, hK.2⟩

/-- Any `ReplayRun` whose relative paths stay of length `≥ L` never modifies
    `S.outcomes p` for any `p` of length `≤ bp.length + L`. -/
theorem ReplayRun.preserves_short_outcomes {Ω : Oracle} {S S' : Store}
    {bp : Path} {cfg : Cfg} {o : Outcome} {tr : Trace} {L : Nat}
    (hRun : ReplayRun Ω S bp cfg o tr S')
    (hL : CfgAtLeast L cfg)
    {p : Path} (hShort : p.length ≤ bp.length + L) :
    S'.outcomes p = S.outcomes p := by
  induction hRun generalizing L with
  | done _ _ _ _ => rfl
  | pure hp _ ih =>
    exact ih (pureStep_preserves_atLeast hL hp) hShort
  | effHit _ _ ih =>
    exact ih hL hShort
  | effMiss _ _ ih =>
    exact ih hL hShort
  | groupSkip _ _ ih =>
    exact ih hL hShort
  | @groupEnter S S' bp rp step body env k o tr _ _ ih =>
    have hRp : L ≤ rp.length := hL.1
    apply ih _ hShort
    refine ⟨?_, ⟨hRp, hL.2⟩⟩
    simp [List.length_append]; omega
  | @groupExit S S' bp rp outerRp step oG o k tr _ ih =>
    have hOuter : L ≤ outerRp.length := hL.2.1
    have hRest := ih ⟨hOuter, hL.2.2⟩ hShort
    rw [hRest]
    simp only [Store.putOutcome, groupPath]
    have hNe : p ≠ bp ++ outerRp ++ [.step step] := by
      intro hEq
      have hLen := congrArg List.length hEq
      simp [List.length_append] at hLen
      omega
    simp only [hNe, ite_false]
  | @par S S₁ S₂ S₃ bp rp step left right env k oL oR o trL trR trK _ _ _ ihL ihR ihK =>
    have hRp : L ≤ rp.length := hL.1
    have hShortL : p.length ≤ (branchPath bp rp step 0).length + 0 := by
      simp [branchPath, List.length_append]; omega
    have hShortR : p.length ≤ (branchPath bp rp step 1).length + 0 := by
      simp [branchPath, List.length_append]; omega
    have h1 := ihL ⟨Nat.zero_le _, trivial⟩ hShortL
    have h2 := ihR ⟨Nat.zero_le _, trivial⟩ hShortR
    have h3 := ihK hL hShort
    rw [h3, h2, h1]

/-! ### 3. Step-Indexed Replay Helper (for Group Splitting) -/

/-- Step-indexed version of `ReplayRun` (proof aid for strong induction when
    splitting a `groupEnter` derivation at its matching `groupExit`). -/
inductive ReplayRunN (Ω : Oracle) : Nat → Store → Path → Cfg → Outcome → Trace → Store → Type where
  | done (S : Store) (bp rp : Path) (o : Outcome) :
      ReplayRunN Ω 0 S bp (.apply o rp []) o [] S
  | pure {n : Nat} {S S' : Store} {bp : Path} {cfg cfg' : Cfg} {o : Outcome} {tr : Trace} :
      pureStep cfg = some cfg' →
      ReplayRunN Ω n S bp cfg' o tr S' →
      ReplayRunN Ω (n + 1) S bp cfg o tr S'
  | effHit {n : Nat} {S S' : Store} {bp rp : Path} {site : SiteId} {arg : Val} {k : Kont}
           {oE o : Outcome} {tr : Trace} :
      S.effects (bp ++ rp) site = some oE →
      ReplayRunN Ω n S bp (.apply oE rp k) o tr S' →
      ReplayRunN Ω (n + 1) S bp (.apply (.ok arg) rp (.effArg site :: k)) o tr S'
  | effMiss {n : Nat} {S S' : Store} {bp rp : Path} {site : SiteId} {arg : Val} {k : Kont}
            {o : Outcome} {tr : Trace} :
      S.effects (bp ++ rp) site = none →
      ReplayRunN Ω n (S.putEffect (bp ++ rp) site (Ω (bp ++ rp) site arg))
        bp (.apply (Ω (bp ++ rp) site arg) rp k) o tr S' →
      ReplayRunN Ω (n + 1) S bp (.apply (.ok arg) rp (.effArg site :: k)) o
        (⟨bp ++ rp, site, arg⟩ :: tr) S'
  | groupSkip {n : Nat} {S S' : Store} {bp rp : Path} {step : StepId} {body : Expr} {env : Env}
              {k : Kont} {oG o : Outcome} {tr : Trace} :
      S.outcomes (groupPath bp rp step) = some oG →
      ReplayRunN Ω n S bp (.apply oG rp k) o tr S' →
      ReplayRunN Ω (n + 1) S bp (.eval (.group step body) env rp k) o tr S'
  | groupEnter {n : Nat} {S S' : Store} {bp rp : Path} {step : StepId} {body : Expr} {env : Env}
               {k : Kont} {o : Outcome} {tr : Trace} :
      S.outcomes (groupPath bp rp step) = none →
      ReplayRunN Ω n S bp (.eval body env (rp ++ [.step step]) (.groupEnd step rp :: k)) o tr S' →
      ReplayRunN Ω (n + 1) S bp (.eval (.group step body) env rp k) o tr S'
  | groupExit {n : Nat} {S S' : Store} {bp rp outerRp : Path} {step : StepId}
              {oG o : Outcome} {k : Kont} {tr : Trace} :
      ReplayRunN Ω n (S.putOutcome (groupPath bp outerRp step) oG)
        bp (.apply oG outerRp k) o tr S' →
      ReplayRunN Ω (n + 1) S bp (.apply oG rp (.groupEnd step outerRp :: k)) o tr S'
  | par {nL nR nK : Nat} {S S₁ S₂ S₃ : Store} {bp rp : Path} {step : StepId} {left right : Expr}
        {env : Env} {k : Kont} {oL oR o : Outcome} {trL trR trK : Trace} :
      ReplayRunN Ω nL S (branchPath bp rp step 0) (.start left env) oL trL S₁ →
      ReplayRunN Ω nR S₁ (branchPath bp rp step 1) (.start right env) oR trR S₂ →
      ReplayRunN Ω nK S₂ bp (.apply (combinePar oL oR) rp k) o trK S₃ →
      ReplayRunN Ω (nL + nR + nK + 1) S bp (.eval (.par step left right) env rp k) o
        (trL ++ trR ++ trK) S₃

theorem ReplayRun.toN {Ω : Oracle} {S S' : Store} {bp : Path} {cfg : Cfg}
    {o : Outcome} {tr : Trace} (h : ReplayRun Ω S bp cfg o tr S') :
    ∃ n, Nonempty (ReplayRunN Ω n S bp cfg o tr S') := by
  induction h with
  | done S bp rp o => exact ⟨0, ⟨ReplayRunN.done S bp rp o⟩⟩
  | pure hp _ ih => rcases ih with ⟨n, ⟨h⟩⟩; exact ⟨n + 1, ⟨ReplayRunN.pure hp h⟩⟩
  | effHit hHit _ ih => rcases ih with ⟨n, ⟨h⟩⟩; exact ⟨n + 1, ⟨ReplayRunN.effHit hHit h⟩⟩
  | effMiss hMiss _ ih => rcases ih with ⟨n, ⟨h⟩⟩; exact ⟨n + 1, ⟨ReplayRunN.effMiss hMiss h⟩⟩
  | groupSkip hSkip _ ih => rcases ih with ⟨n, ⟨h⟩⟩; exact ⟨n + 1, ⟨ReplayRunN.groupSkip hSkip h⟩⟩
  | groupEnter hNone _ ih => rcases ih with ⟨n, ⟨h⟩⟩; exact ⟨n + 1, ⟨ReplayRunN.groupEnter hNone h⟩⟩
  | groupExit _ ih => rcases ih with ⟨n, ⟨h⟩⟩; exact ⟨n + 1, ⟨ReplayRunN.groupExit h⟩⟩
  | par _ _ _ ihL ihR ihK =>
    rcases ihL with ⟨nL, ⟨hL⟩⟩; rcases ihR with ⟨nR, ⟨hR⟩⟩; rcases ihK with ⟨nK, ⟨hK⟩⟩
    exact ⟨nL + nR + nK + 1, ⟨ReplayRunN.par hL hR hK⟩⟩

def ReplayRunN.toReplay {Ω : Oracle} {n : Nat} {S S' : Store} {bp : Path} {cfg : Cfg}
    {o : Outcome} {tr : Trace} (h : ReplayRunN Ω n S bp cfg o tr S') :
    ReplayRun Ω S bp cfg o tr S' :=
  match h with
  | .done S bp rp o => .done S bp rp o
  | .pure hp rest => .pure hp rest.toReplay
  | .effHit hHit rest => .effHit hHit rest.toReplay
  | .effMiss hMiss rest => .effMiss hMiss rest.toReplay
  | .groupSkip hSkip rest => .groupSkip hSkip rest.toReplay
  | .groupEnter hNone rest => .groupEnter hNone rest.toReplay
  | .groupExit rest => .groupExit rest.toReplay
  | .par hL hR hK => .par hL.toReplay hR.toReplay hK.toReplay

/-- Inverting `pureStep (cfg.appendKont kOuter) = some cfg'` when `cfg` is not terminal. -/
theorem pureStep_appendKont_inv {cfg : Cfg} {kOuter : Kont} {cfg' : Cfg}
    (hNotTerm : ∀ o rp, cfg ≠ .apply o rp [])
    (hp : pureStep (cfg.appendKont kOuter) = some cfg') :
    ∃ cfg₁, pureStep cfg = some cfg₁ ∧ cfg' = cfg₁.appendKont kOuter := by
  cases cfg with
  | eval e env rp k =>
    cases e <;> simp [Cfg.appendKont, pureStep] at hp
    all_goals
      subst hp
      refine ⟨_, rfl, rfl⟩
  | apply o rp k =>
    cases k with
    | nil => exact absurd rfl (hNotTerm o rp)
    | cons f rest =>
      cases o with
      | ok v =>
        cases f <;> simp only [Cfg.appendKont, List.cons_append, pureStep] at hp
        · cases hp; exact ⟨_, rfl, rfl⟩
        · cases hp; exact ⟨_, rfl, rfl⟩
        · cases hp; exact ⟨_, rfl, rfl⟩
        · cases hp; exact ⟨_, rfl, rfl⟩
        · cases hp
        · cases hp
        · cases hp; exact ⟨_, rfl, rfl⟩
        · rename_i x v0 pass cond step after env outerRp
          cases ht : isTruthy v
          · simp only [ht, Bool.false_eq_true, ite_false, Option.some.injEq] at hp
            subst hp
            exact ⟨.eval after (env.extend x v0) outerRp rest, by simp [pureStep, ht], rfl⟩
          · simp only [ht, ite_true, Option.some.injEq] at hp
            subst hp
            exact ⟨.eval step (env.extend x v0) (outerRp ++ [.pass pass])
              (.loopStep x pass cond step after env outerRp :: rest),
              by simp [pureStep, ht], rfl⟩
        · cases hp; exact ⟨_, rfl, rfl⟩
        · cases hp; exact ⟨_, rfl, rfl⟩
      | err e =>
        cases f <;> simp only [Cfg.appendKont, List.cons_append, pureStep] at hp
        all_goals
          cases hp
          try exact ⟨_, rfl, rfl⟩

/-- Splitting a step-indexed `ReplayRunN` at a `groupEnd` frame on the stack
    into strictly smaller body and continuation runs. -/
theorem ReplayRunN.splitGroup {Ω : Oracle} {n : Nat} {S S' : Store}
    {bp outerRp : Path} {step : StepId} {kOuter : Kont}
    {cfgInner : Cfg} {o : Outcome} {tr : Trace}
    (h : ReplayRunN Ω n S bp (cfgInner.appendKont (.groupEnd step outerRp :: kOuter)) o tr S') :
    ∃ n₁ n₂ oG trG trK S₁,
      n₁ + n₂ < n ∧
      Nonempty (ReplayRunN Ω n₁ S bp cfgInner oG trG S₁) ∧
      Nonempty (ReplayRunN Ω n₂ (S₁.putOutcome (groupPath bp outerRp step) oG)
        bp (.apply oG outerRp kOuter) o trK S') ∧
      tr = trG ++ trK := by
  induction n using Nat.strongRecOn generalizing S cfgInner tr with
  | ind n ih =>
    cases cfgInner with
    | apply oG rpInner kInner =>
      cases kInner with
      | nil =>
        simp only [Cfg.appendKont, List.nil_append] at h
        cases h with
        | pure hp _ => simp [pureStep] at hp
        | groupExit hRest =>
          rename_i m
          exact ⟨0, m, oG, [], tr, S, by omega,
            ⟨ReplayRunN.done S bp rpInner oG⟩, ⟨hRest⟩, rfl⟩
      | cons f rest =>
        simp only [Cfg.appendKont, List.cons_append] at h
        cases h with
        | pure hp hRest =>
          rename_i m cfg'
          have hInv := pureStep_appendKont_inv
            (cfg := .apply oG rpInner (f :: rest))
            (kOuter := .groupEnd step outerRp :: kOuter)
            (fun _ _ hEq => by cases hEq) hp
          rcases hInv with ⟨cfg₁, hp₁, rfl⟩
          rcases ih m (by omega) hRest with ⟨n₁, n₂, oG', trG, trK, S₁, hLt, ⟨hB⟩, ⟨hK⟩, hTr⟩
          exact ⟨n₁ + 1, n₂, oG', trG, trK, S₁, by omega,
            ⟨ReplayRunN.pure hp₁ hB⟩, ⟨hK⟩, hTr⟩
        | @effHit m _ _ _ _ _ _ _ oE _ _ hHit hRest =>
          rcases ih m (by omega) (cfgInner := .apply oE rpInner rest) hRest with
            ⟨n₁, n₂, oG', trG, trK, S₁, hLt, ⟨hB⟩, ⟨hK⟩, hTr⟩
          exact ⟨n₁ + 1, n₂, oG', trG, trK, S₁, by omega,
            ⟨ReplayRunN.effHit hHit hB⟩, ⟨hK⟩, hTr⟩
        | @effMiss m _ _ _ _ site arg _ _ tr' hMiss hRest =>
          rcases ih m (by omega)
            (cfgInner := .apply (Ω (bp ++ rpInner) site arg) rpInner rest) hRest with
            ⟨n₁, n₂, oG', trG, trK, S₁, hLt, ⟨hB⟩, ⟨hK⟩, hTr⟩
          exact ⟨n₁ + 1, n₂, oG', ⟨bp ++ rpInner, site, arg⟩ :: trG, trK, S₁, by omega,
            ⟨ReplayRunN.effMiss hMiss hB⟩, ⟨hK⟩, by simp [hTr]⟩
        | @groupExit m _ _ _ _ outerRp' step' _ _ _ _ hRest =>
          rcases ih m (by omega) (cfgInner := .apply oG outerRp' rest) hRest with
            ⟨n₁, n₂, oG', trG, trK, S₁, hLt, ⟨hB⟩, ⟨hK⟩, hTr⟩
          exact ⟨n₁ + 1, n₂, oG', trG, trK, S₁, by omega,
            ⟨ReplayRunN.groupExit hB⟩, ⟨hK⟩, hTr⟩
    | eval e env rpInner kInner =>
      simp only [Cfg.appendKont] at h
      cases h with
      | @pure m _ _ _ _ cfg' _ _ hp hRest =>
        have hInv := pureStep_appendKont_inv
          (cfg := .eval e env rpInner kInner)
          (kOuter := .groupEnd step outerRp :: kOuter)
          (fun _ _ hEq => by cases hEq) hp
        rcases hInv with ⟨cfg₁, hp₁, rfl⟩
        rcases ih m (by omega) hRest with ⟨n₁, n₂, oG', trG, trK, S₁, hLt, ⟨hB⟩, ⟨hK⟩, hTr⟩
        exact ⟨n₁ + 1, n₂, oG', trG, trK, S₁, by omega,
          ⟨ReplayRunN.pure hp₁ hB⟩, ⟨hK⟩, hTr⟩
      | @groupSkip m _ _ _ _ _ _ _ _ oG' _ _ hSkip hRest =>
        rcases ih m (by omega) (cfgInner := .apply oG' rpInner kInner) hRest with
          ⟨n₁, n₂, oG'', trG, trK, S₁, hLt, ⟨hB⟩, ⟨hK⟩, hTr⟩
        exact ⟨n₁ + 1, n₂, oG'', trG, trK, S₁, by omega,
          ⟨ReplayRunN.groupSkip hSkip hB⟩, ⟨hK⟩, hTr⟩
      | @groupEnter m _ _ _ _ step' body' _ _ _ _ hNone hRest =>
        rcases ih m (by omega)
          (cfgInner := .eval body' env (rpInner ++ [.step step']) (.groupEnd step' rpInner :: kInner))
          hRest with
          ⟨n₁, n₂, oG'', trG, trK, S₁, hLt, ⟨hB⟩, ⟨hK⟩, hTr⟩
        exact ⟨n₁ + 1, n₂, oG'', trG, trK, S₁, by omega,
          ⟨ReplayRunN.groupEnter hNone hB⟩, ⟨hK⟩, hTr⟩
      | @par nL nR nK _ S₁ S₂ _ _ _ step' left right _ _ oL oR _ trL trR trK hL hR hRest =>
        rcases ih nK (by omega) (cfgInner := .apply (combinePar oL oR) rpInner kInner) hRest with
          ⟨n₁, n₂, oG'', trG, trK', S₃, hLt, ⟨hB⟩, ⟨hK⟩, hTr⟩
        exact ⟨nL + nR + n₁ + 1, n₂, oG'', trL ++ trR ++ trG, trK', S₃, by omega,
          ⟨ReplayRunN.par hL hR hB⟩, ⟨hK⟩, by simp [hTr, List.append_assoc]⟩

/-! ### 4. Record-Before-Pair & Crash-Recovery Soundness -/

/-- `cfg` has no `groupEnd` frames on its continuation stack. -/
def NoOpenGroups (cfg : Cfg) : Prop :=
  openGroupPaths [] cfg.kont = []

theorem pureStep_preserves_noOpenGroups {cfg cfg' : Cfg}
    (hNo : NoOpenGroups cfg) (hp : pureStep cfg = some cfg') :
    NoOpenGroups cfg' := by
  unfold NoOpenGroups at hNo ⊢
  rw [pureStep_preserves_openGroups hp, hNo]

/-- **Theorem 3a (Finished Branch ⇒ CachedRun)**:
    Whenever a branch finishes via `ReplayRunN` (with no pre-existing open groups),
    the resulting store `S'` holds a complete `CachedRun` for that branch. -/
theorem replayN_implies_cachedRun {Ω : Oracle} {n : Nat} {S S' : Store}
    {bp : Path} {cfg : Cfg} {o : Outcome} {tr : Trace}
    (hRun : ReplayRunN Ω n S bp cfg o tr S')
    (hNoOpen : NoOpenGroups cfg) :
    Nonempty (CachedRun S' bp cfg o) := by
  induction n using Nat.strongRecOn generalizing S S' bp cfg o tr with
  | ind n ih =>
    cases hRun with
    | done _ bp rp o =>
      exact ⟨CachedRun.done bp rp o⟩
    | pure hp hRest =>
      rename_i m cfg'
      rcases ih m (by omega) hRest (pureStep_preserves_noOpenGroups hNoOpen hp) with ⟨hC⟩
      exact ⟨CachedRun.pure hp hC⟩
    | effHit hHit hRest =>
      rename_i m rp site arg k oE
      have hLe := hRest.toReplay.histLe.1
      have hHit' := hLe.effects_mono _ _ _ hHit
      have hNo' : NoOpenGroups (.apply oE rp k) := hNoOpen
      rcases ih m (by omega) hRest hNo' with ⟨hC⟩
      exact ⟨CachedRun.effHit hHit' hC⟩
    | effMiss hMiss hRest =>
      rename_i m rp site arg k tr'
      have hLe := hRest.toReplay.histLe.1
      have hPut := Store.putEffect_self_of_none (o := Ω (bp ++ rp) site arg) hMiss
      have hHit' := hLe.effects_mono _ _ _ hPut
      have hNo' : NoOpenGroups (.apply (Ω (bp ++ rp) site arg) rp k) := hNoOpen
      rcases ih m (by omega) hRest hNo' with ⟨hC⟩
      exact ⟨CachedRun.effHit hHit' hC⟩
    | groupSkip hSkip hRest =>
      rename_i m rp step body env k oG
      have hLe := hRest.toReplay.histLe.1
      have hSkip' := hLe.outcomes_mono _ _ hSkip
      rcases ih m (by omega) hRest hNoOpen with ⟨hC⟩
      exact ⟨CachedRun.groupSkip hSkip' hC⟩
    | groupEnter hNone hRest =>
      rename_i m rp step body env k
      rcases hRest.splitGroup (cfgInner := .eval body env (rp ++ [.step step]) []) with
        ⟨n₁, n₂, oG, trG, trK, S₁, hLt, ⟨hBody⟩, ⟨hAfter⟩, _⟩
      have hStillNone : S₁.outcomes (groupPath bp rp step) = none := by
        have hPres := hBody.toReplay.preserves_short_outcomes (L := rp.length + 1)
          ⟨by simp [List.length_append], trivial⟩
          (p := groupPath bp rp step)
          (by simp [groupPath, List.length_append])
        rw [hPres, hNone]
      have hPut := Store.putOutcome_self_of_none (o := oG) hStillNone
      have hLe := hAfter.toReplay.histLe.1
      have hOut' := hLe.outcomes_mono _ _ hPut
      rcases ih n₂ (by omega) hAfter hNoOpen with ⟨hC⟩
      exact ⟨CachedRun.groupSkip hOut' hC⟩
    | groupExit _ =>
      simp [NoOpenGroups, Cfg.kont, openGroupPaths] at hNoOpen
    | par hL hR hK =>
      rename_i nL nR nK S₁ S₂ rp step left right env k oL oR trL trR trK
      rcases ih nL (by omega) hL rfl with ⟨hCL⟩
      rcases ih nR (by omega) hR rfl with ⟨hCR⟩
      rcases ih nK (by omega) hK hNoOpen with ⟨hCK⟩
      have hLeR := hR.toReplay.histLe.1
      have hLeK := hK.toReplay.histLe.1
      exact ⟨CachedRun.par (hCL.mono (hLeR.trans hLeK)) (hCR.mono hLeK) hCK⟩

/-- Public corollary: any completed `ReplayRun` from `Cfg.start e env` yields a
    `CachedRun` in the resulting store `S'`. -/
theorem replay_implies_cachedRun {Ω : Oracle} {S S' : Store}
    {bp : Path} {e : Expr} {env : Env} {o : Outcome} {tr : Trace}
    (hRep : ReplayRun Ω S bp (.start e env) o tr S') :
    Nonempty (CachedRun S' bp (.start e env) o) := by
  rcases hRep.toN with ⟨n, ⟨hN⟩⟩
  exact replayN_implies_cachedRun hN rfl

/-- Public corollary: writing a branch's `.ended o` pair after a completed
    `HorizonRun` ALWAYS preserves `HorizonSound`. -/
theorem putPair_ended_sound {Ω : Oracle} {curBuild : BuildId} {B : BranchSpecs}
    {S S' : Store} {bp : Path} {e : Expr} {env : Env} {o : Outcome} {tr : Trace}
    (hSound : HorizonSound curBuild B S)
    (hHor : HorizonRun Ω curBuild S bp e env o tr S')
    (hCov : CoversHorizon B hHor) :
    HorizonSound curBuild B (S'.putPair bp ⟨curBuild, .ended o⟩) := by
  rcases horizon_to_replay hSound hHor hCov with ⟨hRep⟩
  have hCached := replay_implies_cachedRun hRep
  have hLe := hRep.histLe
  have hSound' : HorizonSound curBuild B S' :=
    hSound.mono hLe.1 (fun _ _ hp _ => by rwa [← hLe.2])
  apply hSound'.putPair
  intro _ e' env' hB'
  have hB : B bp = some (e, env) := by
    cases hHor <;> first | exact hCov | exact hCov.1
  rw [hB] at hB'
  cases hB'
  exact hCached

/-- Open groups on `cfg₁.kont` remain open on `cfg₂.kont` along `LivePrefix`. -/
theorem LivePrefix.openGroups_subset {Ω : Oracle} {S S' : Store} {bp : Path} {cfg₁ cfg₂ : Cfg}
    (h : LivePrefix Ω S bp cfg₁ cfg₂ S') :
    ∀ gp ∈ openGroupPaths bp cfg₁.kont, gp ∈ openGroupPaths bp cfg₂.kont := by
  induction h with
  | refl => intro gp hm; exact hm
  | pure hp _ ih =>
    intro gp hm
    apply ih
    rwa [pureStep_preserves_openGroups hp]
  | effHit _ _ ih => exact ih
  | effMiss _ _ ih => exact ih
  | groupSkip _ _ ih => exact ih
  | groupDone _ _ _ ih => exact ih
  | groupEnter _ _ ih =>
    intro gp hm
    exact ih gp (List.mem_cons_of_mem _ hm)
  | par _ _ _ ih => exact ih

/-- **Theorem 3b (Partial Live Execution ⇒ CachedPrefix)**:
    Running a branch partway via `LivePrefix` up to a suspension or crash point
    `cfg₂` establishes `CachedPrefix S' bp cfg₁ cfg₂` whenever `cfg₂` is not stale. -/
theorem livePrefix_implies_cachedPrefix {Ω : Oracle} {S S' : Store}
    {bp : Path} {cfg₁ cfg₂ : Cfg}
    (hLive : LivePrefix Ω S bp cfg₁ cfg₂ S')
    (hNotStale : isStale S' bp (.paused cfg₂) = false) :
    Nonempty (CachedPrefix S' bp cfg₁ cfg₂) := by
  induction hLive with
  | refl _ bp cfg => exact ⟨CachedPrefix.refl bp cfg⟩
  | pure hp _ ih =>
    rcases ih hNotStale with ⟨hP⟩
    exact ⟨CachedPrefix.pure hp hP⟩
  | effHit hHit hRest ih =>
    have hHit' := hRest.histLe.1.effects_mono _ _ _ hHit
    rcases ih hNotStale with ⟨hP⟩
    exact ⟨CachedPrefix.effHit hHit' hP⟩
  | effMiss hMiss hRest ih =>
    rename_i S₀ S₁ bp₀ rp₀ site₀ arg₀ k₀ cfg₃₀
    have hPut := Store.putEffect_self_of_none (o := Ω (bp₀ ++ rp₀) site₀ arg₀) hMiss
    have hHit' := hRest.histLe.1.effects_mono _ _ _ hPut
    rcases ih hNotStale with ⟨hP⟩
    exact ⟨CachedPrefix.effHit hHit' hP⟩
  | groupSkip hSkip hRest ih =>
    have hSkip' := hRest.histLe.1.outcomes_mono _ _ hSkip
    rcases ih hNotStale with ⟨hP⟩
    exact ⟨CachedPrefix.groupSkip hSkip' hP⟩
  | groupDone hNone hBody hRest ih =>
    rename_i S₀ S₁ S₂ bp₀ rp₀ step₀ body₀ env₀ k₀ oG₀ trG₀ cfg₃₀
    have hStillNone : S₁.outcomes (groupPath bp₀ rp₀ step₀) = none := by
      have hPres := hBody.preserves_short_outcomes (L := rp₀.length + 1)
        ⟨by simp [List.length_append], trivial⟩
        (p := groupPath bp₀ rp₀ step₀)
        (by simp [groupPath, List.length_append])
      rw [hPres, hNone]
    have hPut := Store.putOutcome_self_of_none (o := oG₀) hStillNone
    have hSkip' := hRest.histLe.1.outcomes_mono _ _ hPut
    rcases ih hNotStale with ⟨hP⟩
    exact ⟨CachedPrefix.groupSkip hSkip' hP⟩
  | @groupEnter S₀ S₁ bp₀ rp₀ step₀ body₀ env₀ k₀ cfg₃₀ _ hRest ih =>
    have hInEnd : groupPath bp₀ rp₀ step₀ ∈ openGroupPaths bp₀ cfg₃₀.kont :=
      hRest.openGroups_subset _ List.mem_cons_self
    have hNone' : S₁.outcomes (groupPath bp₀ rp₀ step₀) = none :=
      (not_isStale_paused_iff S₁ bp₀ cfg₃₀).mp hNotStale _ hInEnd
    rcases ih hNotStale with ⟨hP⟩
    exact ⟨CachedPrefix.groupEnter hNone' hP⟩
  | par hL hR hRest ih =>
    rcases replay_implies_cachedRun hL with ⟨hCL⟩
    rcases replay_implies_cachedRun hR with ⟨hCR⟩
    rcases ih hNotStale with ⟨hP⟩
    have hLeR := hR.histLe.1
    have hLeK := hRest.histLe.1
    exact ⟨CachedPrefix.par (hCL.mono (hLeR.trans hLeK)) (hCR.mono hLeK) hP⟩

/-- Public corollary: writing a `.paused cfg` pair after a `LivePrefix` ALWAYS
    preserves `HorizonSound`. -/
theorem putPair_paused_sound {Ω : Oracle} {curBuild : BuildId} {B : BranchSpecs}
    {S S' : Store} {bp : Path} {e : Expr} {env : Env} {cfg : Cfg}
    (hSound : HorizonSound curBuild B S)
    (hB : B bp = some (e, env))
    (hLive : LivePrefix Ω S bp (.start e env) cfg S') :
    HorizonSound curBuild B (S'.putPair bp ⟨curBuild, .paused cfg⟩) := by
  have hLe := hLive.histLe
  have hSound' : HorizonSound curBuild B S' :=
    hSound.mono hLe.1 (fun _ _ hp _ => by rwa [← hLe.2])
  apply hSound'.putPair
  intro _ e' env' hB'
  rw [hB] at hB'; cases hB'
  intro hNotStale
  exact livePrefix_implies_cachedPrefix hLive hNotStale

/-- Writing a pair for another build (`otherBuild ≠ curBuild`) never
    invalidates `HorizonSound curBuild B S`. -/
theorem putPair_otherBuild_sound {curBuild otherBuild : BuildId} {B : BranchSpecs}
    {S : Store} {bp : Path} {ps : PairState}
    (hNe : otherBuild ≠ curBuild)
    (hSound : HorizonSound curBuild B S) :
    HorizonSound curBuild B (S.putPair bp ⟨otherBuild, ps⟩) := by
  apply hSound.putPair
  intro hEq
  exact absurd hEq hNe

/-! ### 5. Branch Independence (No Domino Effect) -/

/-- **Theorem 4 (Branch Independence — Pair Drop)**:
    Dropping branch `bp₁`'s pair leaves every other branch `bp₂ ≠ bp₁`'s
    `usablePair` untouched, preserves `HorizonSound`, and yields the exact same
    `Outcome`, external `Trace`, and resulting history (`SameHist`) on `HorizonRun`. -/
theorem branch_independence_drop {Ω : Oracle} {curBuild : BuildId} {B : BranchSpecs}
    {S S' : Store} {bpRoot bp₁ bp₂ : Path} {e : Expr} {env : Env}
    {o : Outcome} {tr : Trace}
    (hNe : bp₂ ≠ bp₁)
    (hSound : HorizonSound curBuild B S)
    (hB : B bpRoot = some (e, env))
    (hRep : ReplayRun Ω S bpRoot (.start e env) o tr S')
    (hCov : CoversReplay B hRep) :
    usablePair curBuild (S.dropPair bp₁) bp₂ = usablePair curBuild S bp₂ ∧
    HorizonSound curBuild B (S.dropPair bp₁) ∧
    (∃ S₂', ∃ hHor : HorizonRun Ω curBuild (S.dropPair bp₁) bpRoot e env o tr S₂',
      CoversHorizon B hHor ∧ SameHist S' S₂') := by
  refine ⟨?_, hSound.dropPair bp₁, ?_⟩
  · simp only [usablePair, Store.dropPair, hNe, ite_false]
    cases hP : S.pairs bp₂ with
    | none => rfl
    | some pair =>
      cases pair.state <;> rfl
  · have hSame : SameHist S (S.dropPair bp₁) := ⟨fun _ _ => rfl, fun _ => rfl⟩
    rcases hRep.sameHist hSame with ⟨S₂', hRep₂, hSame'⟩
    have hCov₂ : CoversReplay B hRep₂ := coversReplay_sameHist hRep hRep₂ hSame hCov
    rcases replay_to_horizon (hSound.dropPair bp₁) hB hRep₂ hCov₂ with ⟨hHor, hCovH⟩
    exact ⟨S₂', hHor, hCovH, hSame'⟩
where
  coversReplay_sameHist {Ω : Oracle} {B : BranchSpecs}
      {S₁ S₂ S₁' S₂' : Store} {bp : Path} {cfg : Cfg} {o₁ o₂ : Outcome} {tr₁ tr₂ : Trace}
      (h₁ : ReplayRun Ω S₁ bp cfg o₁ tr₁ S₁')
      (h₂ : ReplayRun Ω S₂ bp cfg o₂ tr₂ S₂')
      (hSame : SameHist S₁ S₂)
      (hCov : CoversReplay B h₁) :
      CoversReplay B h₂ := by
    induction h₁ generalizing S₂ S₂' o₂ tr₂ with
    | done _ _ _ _ =>
      cases h₂ with
      | done => trivial
      | pure hp _ => simp [pureStep] at hp
    | pure hp _ ih =>
      cases h₂ with
      | done => simp [pureStep] at hp
      | pure hp' h₂' =>
        rw [hp] at hp'; cases hp'
        exact ih h₂' hSame hCov
      | effHit => simp [pureStep] at hp
      | effMiss => simp [pureStep] at hp
      | groupSkip => simp [pureStep] at hp
      | groupEnter => simp [pureStep] at hp
      | groupExit => simp [pureStep] at hp
      | par => simp [pureStep] at hp
    | effHit hHit _ ih =>
      cases h₂ with
      | pure hp _ => simp [pureStep] at hp
      | effHit hHit' h₂' =>
        rw [hSame.effects_eq] at hHit
        rw [hHit] at hHit'; cases hHit'
        exact ih h₂' hSame hCov
      | effMiss hMiss _ =>
        rw [hSame.effects_eq] at hHit
        rw [hHit] at hMiss; contradiction
    | effMiss hMiss _ ih =>
      cases h₂ with
      | pure hp _ => simp [pureStep] at hp
      | effHit hHit _ =>
        rw [hSame.effects_eq] at hMiss
        rw [hMiss] at hHit; contradiction
      | effMiss _ h₂' =>
        exact ih h₂' (hSame.putEffect _ _ _) hCov
    | groupSkip hSkip _ ih =>
      cases h₂ with
      | pure hp _ => simp [pureStep] at hp
      | groupSkip hSkip' h₂' =>
        rw [hSame.outcomes_eq] at hSkip
        rw [hSkip] at hSkip'; cases hSkip'
        exact ih h₂' hSame hCov
      | groupEnter hNone _ =>
        rw [hSame.outcomes_eq] at hSkip
        rw [hSkip] at hNone; contradiction
    | groupEnter hNone _ ih =>
      cases h₂ with
      | pure hp _ => simp [pureStep] at hp
      | groupSkip hSkip _ =>
        rw [hSame.outcomes_eq] at hNone
        rw [hNone] at hSkip; contradiction
      | groupEnter _ h₂' =>
        exact ih h₂' hSame hCov
    | groupExit _ ih =>
      cases h₂ with
      | pure hp _ => simp [pureStep] at hp
      | groupExit h₂' =>
        exact ih h₂' (hSame.putOutcome _ _) hCov
    | par hL hR _ ihL ihR ihK =>
      cases h₂ with
      | pure hp _ => simp [pureStep] at hp
      | par hL₂ hR₂ hK₂ =>
        rcases hCov with ⟨hBL, hBR, hCovL, hCovR, hCovK⟩
        rcases hL.sameHist hSame with ⟨S₁L, hL', hSameL⟩
        rcases ReplayRun.det hL' hL₂ with ⟨rfl, rfl, rfl⟩
        rcases hR.sameHist hSameL with ⟨S₁R, hR', hSameR⟩
        rcases ReplayRun.det hR' hR₂ with ⟨rfl, rfl, rfl⟩
        exact ⟨hBL, hBR, ihL hL₂ hSame hCovL, ihR hR₂ hSameL hCovR, ihK hK₂ hSameR hCovK⟩

/-! ### 6. Safe Pruning Behind the Horizon -/

mutual
  /-- Predicate asserting that an effect key `(p, s)` is never read by `h`
      (in particular, any key strictly behind the active horizon). -/
  def EffectUnused {Ω : Oracle} {curBuild : BuildId} (p : Path) (s : SiteId) :
      ∀ {S bp e env o tr S'}, HorizonRun Ω curBuild S bp e env o tr S' → Prop
    | _, _, _, _, _, _, _, .restoreEnded _ => True
    | _, _, _, _, _, _, _, .restorePaused _ h => EffectUnusedCfg p s h
    | _, _, _, _, _, _, _, .fallback _ h => EffectUnusedCfg p s h

  def EffectUnusedCfg {Ω : Oracle} {curBuild : BuildId} (p : Path) (s : SiteId) :
      ∀ {S bp cfg o tr S'}, HorizonCfgRun Ω curBuild S bp cfg o tr S' → Prop
    | _, _, _, _, _, _, .done _ _ _ _ => True
    | _, _, _, _, _, _, .pure _ h => EffectUnusedCfg p s h
    | _, _, _, _, _, _, @HorizonCfgRun.effHit _ _ _ _ bp rp site _ _ _ _ _ _ h =>
        (bp ++ rp ≠ p ∨ site ≠ s) ∧ EffectUnusedCfg p s h
    | _, _, _, _, _, _, @HorizonCfgRun.effMiss _ _ _ _ bp rp site _ _ _ _ _ h =>
        (bp ++ rp ≠ p ∨ site ≠ s) ∧ EffectUnusedCfg p s h
    | _, _, _, _, _, _, .groupSkip _ h => EffectUnusedCfg p s h
    | _, _, _, _, _, _, .groupEnter _ h => EffectUnusedCfg p s h
    | _, _, _, _, _, _, .groupExit h => EffectUnusedCfg p s h
    | _, _, _, _, _, _, .par hL hR hK =>
        EffectUnused p s hL ∧ EffectUnused p s hR ∧ EffectUnusedCfg p s hK
end

/-- Commutation of `pruneEffect` with `putEffect` on a different key. -/
theorem pruneEffect_putEffect_comm (S : Store) {p p' : Path} {s s' : SiteId} {o : Outcome}
    (hNe : p' ≠ p ∨ s' ≠ s) :
    (S.pruneEffect p s).putEffect p' s' o = (S.putEffect p' s' o).pruneEffect p s := by
  cases S with | mk eff out pairs =>
  simp only [Store.pruneEffect, Store.putEffect, Store.mk.injEq, and_true]
  funext x y
  by_cases h1 : x = p' ∧ y = s'
  · rcases h1 with ⟨rfl, rfl⟩
    have h2 : ¬ (x = p ∧ y = s) := by rintro ⟨rfl, rfl⟩; rcases hNe with h | h <;> exact h rfl
    simp [h2]
  · simp [h1]

theorem usablePair_pruneEffect (curBuild : BuildId) (S : Store) (bp p : Path) (s : SiteId) :
    usablePair curBuild (S.pruneEffect p s) bp = usablePair curBuild S bp := by
  simp only [usablePair, Store.pruneEffect]
  cases S.pairs bp with
  | none => rfl
  | some pair => cases pair.state <;> rfl

mutual
  /-- **Theorem 5a (Safe Pruning of Effect Records Behind the Horizon)**:
      Deleting any effect record `(p, s)` behind the horizon (never read by
      `HorizonRun`) leaves `HorizonRun` producing the **exact same `Outcome` and
      external call `Trace`** on the pruned store. -/
  theorem horizon_prune_effect {Ω : Oracle} {curBuild : BuildId}
      {S S' : Store} {bp : Path} {e : Expr} {env : Env} {o : Outcome} {tr : Trace}
      {p : Path} {s : SiteId}
      (hHor : HorizonRun Ω curBuild S bp e env o tr S')
      (hUnused : EffectUnused p s hHor) :
      Nonempty (HorizonRun Ω curBuild (S.pruneEffect p s) bp e env o tr (S'.pruneEffect p s)) := by
    match hHor with
    | .restoreEnded hUse =>
      exact ⟨HorizonRun.restoreEnded (by rwa [usablePair_pruneEffect])⟩
    | .restorePaused hUse hCfg =>
      rcases horizonCfg_prune_effect hCfg hUnused with ⟨hC⟩
      exact ⟨HorizonRun.restorePaused (by rwa [usablePair_pruneEffect]) hC⟩
    | .fallback hUse hCfg =>
      rcases horizonCfg_prune_effect hCfg hUnused with ⟨hC⟩
      exact ⟨HorizonRun.fallback (by rwa [usablePair_pruneEffect]) hC⟩

  /-- Configuration-level companion to `horizon_prune_effect`. -/
  theorem horizonCfg_prune_effect {Ω : Oracle} {curBuild : BuildId}
      {S S' : Store} {bp : Path} {cfg : Cfg} {o : Outcome} {tr : Trace}
      {p : Path} {s : SiteId}
      (hHor : HorizonCfgRun Ω curBuild S bp cfg o tr S')
      (hUnused : EffectUnusedCfg p s hHor) :
      Nonempty (HorizonCfgRun Ω curBuild (S.pruneEffect p s) bp cfg o tr (S'.pruneEffect p s)) := by
    match hHor with
    | .done S bp rp o =>
      exact ⟨HorizonCfgRun.done (S.pruneEffect p s) bp rp o⟩
    | .pure hp hRest =>
      rcases horizonCfg_prune_effect hRest hUnused with ⟨hC⟩
      exact ⟨HorizonCfgRun.pure hp hC⟩
    | @HorizonCfgRun.effHit _ _ S₀ _ bp₀ rp₀ site₀ _ _ oE₀ _ _ hHit hRest =>
      have hNe : ¬ (bp₀ ++ rp₀ = p ∧ site₀ = s) := by
        rintro ⟨h1, h2⟩; rcases hUnused.1 with h | h <;> exact h (by assumption)
      have hHit' : (S₀.pruneEffect p s).effects (bp₀ ++ rp₀) site₀ = some oE₀ := by
        simp [Store.pruneEffect, hNe, hHit]
      rcases horizonCfg_prune_effect hRest hUnused.2 with ⟨hC⟩
      exact ⟨HorizonCfgRun.effHit hHit' hC⟩
    | @HorizonCfgRun.effMiss _ _ S₀ _ bp₀ rp₀ site₀ _ _ _ _ hMiss hRest =>
      have hNe : ¬ (bp₀ ++ rp₀ = p ∧ site₀ = s) := by
        rintro ⟨h1, h2⟩; rcases hUnused.1 with h | h <;> exact h (by assumption)
      have hMiss' : (S₀.pruneEffect p s).effects (bp₀ ++ rp₀) site₀ = none := by
        simp [Store.pruneEffect, hNe, hMiss]
      rcases horizonCfg_prune_effect hRest hUnused.2 with ⟨hStep⟩
      rw [← pruneEffect_putEffect_comm _ hUnused.1] at hStep
      exact ⟨HorizonCfgRun.effMiss hMiss' hStep⟩
    | .groupSkip hSkip hRest =>
      rcases horizonCfg_prune_effect hRest hUnused with ⟨hC⟩
      exact ⟨HorizonCfgRun.groupSkip hSkip hC⟩
    | .groupEnter hNone hRest =>
      rcases horizonCfg_prune_effect hRest hUnused with ⟨hC⟩
      exact ⟨HorizonCfgRun.groupEnter hNone hC⟩
    | .groupExit hRest =>
      rcases horizonCfg_prune_effect hRest hUnused with ⟨hC⟩
      exact ⟨HorizonCfgRun.groupExit hC⟩
    | .par hL hR hK =>
      rcases horizon_prune_effect hL hUnused.1 with ⟨hL'⟩
      rcases horizon_prune_effect hR hUnused.2.1 with ⟨hR'⟩
      rcases horizonCfg_prune_effect hK hUnused.2.2 with ⟨hK'⟩
      exact ⟨HorizonCfgRun.par hL' hR' hK'⟩
end

/-- **Theorem 5b (Pruning Behind an Ended Branch)**:
    When a branch has a valid `.ended o` pair, pruning *any* effect record
    anywhere in `S` leaves `HorizonRun` returning `(o, [])` with zero store reads. -/
theorem pruning_behind_ended_branch {Ω : Oracle} {curBuild : BuildId}
    {S : Store} {bp p : Path} {s : SiteId} {e : Expr} {env : Env} {o : Outcome}
    (hUse : usablePair curBuild S bp = some (.ended o)) :
    Nonempty (HorizonRun Ω curBuild (S.pruneEffect p s) bp e env o [] (S.pruneEffect p s)) :=
  horizon_prune_effect (HorizonRun.restoreEnded hUse) trivial

/-! ### 7. Deferred Errors Raised Once (Spike S3) -/

/-- **Theorem 6 (Deferred Error Caught Once)**:
    When the left branch of `par step left right` fails with `.err errId` and
    is restored directly from its Event Horizon pair `.ended (.err errId)`,
    an enclosing `tryCatch` catches `errId` **once**, runs `handler` with
    `errVar := .nat errId`, and matches `ReplayRun` identically. -/
theorem deferred_error_caught_once {Ω : Oracle} {curBuild : BuildId} {B : BranchSpecs}
    {S S₁ S₂ : Store} {bp : Path} {step : StepId} {left right handler : Expr}
    {errVar : Var} {env : Env} {errId : ErrId} {oR o : Outcome} {trR trH : Trace}
    (hSound : HorizonSound curBuild B S)
    (hBRoot : B bp = some (.tryCatch (.par step left right) errVar handler, env))
    (hBL : B (branchPath bp [] step 0) = some (left, env))
    (hNoRootPair : usablePair curBuild S bp = none)
    (hLeftEnded : usablePair curBuild S (branchPath bp [] step 0) = some (.ended (.err errId)))
    (hRight : HorizonRun Ω curBuild S (branchPath bp [] step 1) right env oR trR S₁)
    (hCovR : CoversHorizon B hRight)
    (hHandler : HorizonCfgRun Ω curBuild S₁ bp (.eval handler (env.extend errVar (.nat errId)) [] []) o trH S₂)
    (hCovH : CoversHorizonCfg B hHandler) :
    Nonempty (ReplayRun Ω S bp (.start (.tryCatch (.par step left right) errVar handler) env)
      o (trR ++ trH) S₂) := by
  let hPar : HorizonCfgRun Ω curBuild S bp
      (.eval (.par step left right) env [] [.tryBody errVar handler env]) o
      ([] ++ trR ++ trH) S₂ :=
    HorizonCfgRun.par (HorizonRun.restoreEnded hLeftEnded) hRight
      (HorizonCfgRun.pure rfl hHandler)
  let hHor : HorizonRun Ω curBuild S bp
      (.tryCatch (.par step left right) errVar handler) env o ([] ++ trR ++ trH) S₂ :=
    HorizonRun.fallback hNoRootPair (HorizonCfgRun.pure rfl hPar)
  have hCov : CoversHorizon B hHor := by
    dsimp only [hHor, hPar, CoversHorizon, CoversHorizonCfg]
    exact ⟨hBRoot, hBL, hCovR, hCovH⟩
  simpa using horizon_to_replay hSound hHor hCov

/-! ### 8. Replay ≡ Reference and Restore ≡ Reference -/

/-- `ReplayRunN` agrees with `spec` at every effect and group step. -/
def ReplayMatchesSpecFull {Ω : Oracle} (spec : ExecSpec) :
    ∀ {n S bp cfg o tr S'}, ReplayRunN Ω n S bp cfg o tr S' → Prop
  | _, _, _, _, _, _, _, .done _ _ _ _ => True
  | _, _, _, _, _, _, _, .pure _ h => ReplayMatchesSpecFull spec h
  | _, _, _, _, _, _, _, @ReplayRunN.effHit _ _ _ _ bp rp site arg _ _ _ _ _ h =>
      spec.effArgs (bp ++ rp) site = some arg ∧ ReplayMatchesSpecFull spec h
  | _, _, _, _, _, _, _, @ReplayRunN.effMiss _ _ _ _ bp rp site arg _ _ _ _ h =>
      spec.effArgs (bp ++ rp) site = some arg ∧ ReplayMatchesSpecFull spec h
  | _, _, _, _, _, _, _, @ReplayRunN.groupSkip _ _ _ _ bp rp step body env _ _ _ _ _ h =>
      spec.groups (groupPath bp rp step) = some (bp, rp, step, body, env) ∧
      ReplayMatchesSpecFull spec h
  | _, _, _, _, _, _, _, @ReplayRunN.groupEnter _ _ _ _ bp rp step body env _ _ _ _ h =>
      spec.groups (groupPath bp rp step) = some (bp, rp, step, body, env) ∧
      ReplayMatchesSpecFull spec h
  | _, _, _, _, _, _, _, .groupExit h => ReplayMatchesSpecFull spec h
  | _, _, _, _, _, _, _, .par hL hR hK =>
      ReplayMatchesSpecFull spec hL ∧ ReplayMatchesSpecFull spec hR ∧ ReplayMatchesSpecFull spec hK

/-- Helper: `appendKont` with a non-empty outer continuation is never terminal. -/
theorem appendKont_ne_done (cfg : Cfg) (f : KontFrame) (kOuter : Kont) (o : Outcome) (rp : Path) :
    cfg.appendKont (f :: kOuter) ≠ .apply o rp [] := by
  cases cfg with
  | eval _ _ _ _ => intro h; cases h
  | apply _ _ k =>
    cases k <;> intro h <;> cases h

/-- Determinism of `ReplayMatchesSpecFull` between any two `ReplayRunN` derivations
    from the same `(S, bp, cfg)`. -/
theorem matchesSpec_det {Ω : Oracle} {spec : ExecSpec} {n₁ n₂ : Nat}
    {S S₁ S₂ : Store} {bp : Path} {cfg : Cfg} {o₁ o₂ : Outcome} {tr₁ tr₂ : Trace}
    (h₁ : ReplayRunN Ω n₁ S bp cfg o₁ tr₁ S₁)
    (h₂ : ReplayRunN Ω n₂ S bp cfg o₂ tr₂ S₂)
    (hM : ReplayMatchesSpecFull spec h₁) :
    ReplayMatchesSpecFull spec h₂ := by
  induction h₁ generalizing n₂ o₂ tr₂ S₂ with
  | done =>
    cases h₂ with
    | done => trivial
    | pure hp _ => simp [pureStep] at hp
  | pure hp _ ih =>
    cases h₂ with
    | done => simp [pureStep] at hp
    | pure hp' h₂' => rw [hp] at hp'; cases hp'; exact ih h₂' hM
    | effHit => simp [pureStep] at hp
    | effMiss => simp [pureStep] at hp
    | groupSkip => simp [pureStep] at hp
    | groupEnter => simp [pureStep] at hp
    | groupExit => simp [pureStep] at hp
    | par => simp [pureStep] at hp
  | effHit hHit _ ih =>
    cases h₂ with
    | pure hp _ => simp [pureStep] at hp
    | effHit hHit' h₂' =>
      rw [hHit] at hHit'; cases hHit'
      exact ⟨hM.1, ih h₂' hM.2⟩
    | effMiss hMiss _ => rw [hHit] at hMiss; contradiction
  | effMiss hMiss _ ih =>
    cases h₂ with
    | pure hp _ => simp [pureStep] at hp
    | effHit hHit _ => rw [hMiss] at hHit; contradiction
    | effMiss _ h₂' => exact ⟨hM.1, ih h₂' hM.2⟩
  | groupSkip hSkip _ ih =>
    cases h₂ with
    | pure hp _ => simp [pureStep] at hp
    | groupSkip hSkip' h₂' =>
      rw [hSkip] at hSkip'; cases hSkip'
      exact ⟨hM.1, ih h₂' hM.2⟩
    | groupEnter hNone _ => rw [hSkip] at hNone; contradiction
  | groupEnter hNone _ ih =>
    cases h₂ with
    | pure hp _ => simp [pureStep] at hp
    | groupSkip hSkip _ => rw [hNone] at hSkip; contradiction
    | groupEnter _ h₂' => exact ⟨hM.1, ih h₂' hM.2⟩
  | groupExit _ ih =>
    cases h₂ with
    | pure hp _ => simp [pureStep] at hp
    | groupExit h₂' => exact ih h₂' hM
  | par hL hR _ ihL ihR ihK =>
    cases h₂ with
    | pure hp _ => simp [pureStep] at hp
    | par hL' hR' hK' =>
      rcases ReplayRun.det hL.toReplay hL'.toReplay with ⟨rfl, rfl, rfl⟩
      rcases ReplayRun.det hR.toReplay hR'.toReplay with ⟨rfl, rfl, rfl⟩
      exact ⟨ihL hL' hM.1, ihR hR' hM.2.1, ihK hK' hM.2.2⟩

/-- Splitting a `ReplayRunN` at a `groupEnd` frame preserves `ReplayMatchesSpecFull`. -/
theorem splitGroup_matchesSpec {Ω : Oracle} {spec : ExecSpec} {n n₁ n₂ : Nat}
    {S S₁ S' : Store} {bp outerRp : Path} {step : StepId} {kOuter : Kont}
    {cfgInner : Cfg} {oG o : Outcome} {tr trG trK : Trace}
    (hBody : ReplayRunN Ω n₁ S bp cfgInner oG trG S₁)
    (h : ReplayRunN Ω n S bp (cfgInner.appendKont (.groupEnd step outerRp :: kOuter)) o tr S')
    (hAfter : ReplayRunN Ω n₂ (S₁.putOutcome (groupPath bp outerRp step) oG)
      bp (.apply oG outerRp kOuter) o trK S')
    (hMatch : ReplayMatchesSpecFull spec h) :
    ReplayMatchesSpecFull spec hBody ∧ ReplayMatchesSpecFull spec hAfter := by
  induction hBody generalizing n S' tr with
  | done _ bp rpInner oG =>
    simp only [Cfg.appendKont, List.nil_append] at h
    cases h with
    | pure hp _ => simp [pureStep] at hp
    | groupExit hRest =>
      exact ⟨trivial, matchesSpec_det hRest hAfter hMatch⟩
  | pure hp _ ih =>
    generalize hCfgEq : Cfg.appendKont (.groupEnd step outerRp :: kOuter) _ = cfgFull at h
    cases h with
    | done _ _ _ _ =>
      exact absurd hCfgEq (appendKont_ne_done _ _ _ _ _)
    | pure hp' hRest =>
      subst hCfgEq
      have hpA := pureStep_appendKont (.groupEnd step outerRp :: kOuter) hp
      rw [hpA] at hp'; cases hp'
      exact ih hRest hAfter hMatch
    | effHit =>
      have hP := pureStep_appendKont (.groupEnd step outerRp :: kOuter) hp
      rw [hCfgEq] at hP; simp [pureStep] at hP
    | effMiss =>
      have hP := pureStep_appendKont (.groupEnd step outerRp :: kOuter) hp
      rw [hCfgEq] at hP; simp [pureStep] at hP
    | groupSkip =>
      have hP := pureStep_appendKont (.groupEnd step outerRp :: kOuter) hp
      rw [hCfgEq] at hP; simp [pureStep] at hP
    | groupEnter =>
      have hP := pureStep_appendKont (.groupEnd step outerRp :: kOuter) hp
      rw [hCfgEq] at hP; simp [pureStep] at hP
    | groupExit =>
      have hP := pureStep_appendKont (.groupEnd step outerRp :: kOuter) hp
      rw [hCfgEq] at hP; simp [pureStep] at hP
    | par =>
      have hP := pureStep_appendKont (.groupEnd step outerRp :: kOuter) hp
      rw [hCfgEq] at hP; simp [pureStep] at hP
  | effHit hHit _ ih =>
    cases h with
    | pure hp _ => simp [Cfg.appendKont, pureStep] at hp
    | effHit hHit' hRest =>
      rw [hHit] at hHit'; cases hHit'
      rcases hMatch with ⟨hArg, hM⟩
      rcases ih hRest hAfter hM with ⟨hMB, hMA⟩
      exact ⟨⟨hArg, hMB⟩, hMA⟩
    | effMiss hMiss _ => rw [hHit] at hMiss; contradiction
  | effMiss hMiss _ ih =>
    cases h with
    | pure hp _ => simp [Cfg.appendKont, pureStep] at hp
    | effHit hHit _ => rw [hMiss] at hHit; contradiction
    | effMiss _ hRest =>
      rcases hMatch with ⟨hArg, hM⟩
      rcases ih hRest hAfter hM with ⟨hMB, hMA⟩
      exact ⟨⟨hArg, hMB⟩, hMA⟩
  | groupSkip hSkip _ ih =>
    cases h with
    | pure hp _ => simp [Cfg.appendKont, pureStep] at hp
    | groupSkip hSkip' hRest =>
      rw [hSkip] at hSkip'; cases hSkip'
      rcases hMatch with ⟨hGrp, hM⟩
      rcases ih hRest hAfter hM with ⟨hMB, hMA⟩
      exact ⟨⟨hGrp, hMB⟩, hMA⟩
    | groupEnter hNone _ => rw [hSkip] at hNone; contradiction
  | groupEnter hNone _ ih =>
    cases h with
    | pure hp _ => simp [Cfg.appendKont, pureStep] at hp
    | groupSkip hSkip _ => rw [hNone] at hSkip; contradiction
    | groupEnter _ hRest =>
      rcases hMatch with ⟨hGrp, hM⟩
      rcases ih hRest hAfter hM with ⟨hMB, hMA⟩
      exact ⟨⟨hGrp, hMB⟩, hMA⟩
  | groupExit _ ih =>
    cases h with
    | pure hp _ => simp [Cfg.appendKont, pureStep] at hp
    | groupExit hRest => exact ih hRest hAfter hMatch
  | par hL hR _ _ _ ihK =>
    cases h with
    | pure hp _ => simp [Cfg.appendKont, pureStep] at hp
    | par hL' hR' hK' =>
      rcases hMatch with ⟨hML', hMR', hMK'⟩
      rcases ReplayRun.det hL'.toReplay hL.toReplay with ⟨rfl, rfl, rfl⟩
      rcases ReplayRun.det hR'.toReplay hR.toReplay with ⟨rfl, rfl, rfl⟩
      rcases ihK hK' hAfter hMK' with ⟨hMK, hMA⟩
      exact ⟨⟨matchesSpec_det hL' hL hML', matchesSpec_det hR' hR hMR', hMK⟩, hMA⟩

/-- **Theorem 2a (Replay ⇒ Reference)**:
    Under an oracle-consistent store `S`, every `ReplayRunN` evaluates to the
    exact pure reference `Outcome` (`RefRun Ω`) and preserves `StoreOracleOk`. -/
theorem replayN_to_ref {Ω : Oracle} {spec : ExecSpec} {n : Nat}
    {S S' : Store} {bp : Path} {cfg : Cfg} {o : Outcome} {tr : Trace}
    (hOk : StoreOracleOk Ω spec S)
    (hNoOpen : NoOpenGroups cfg)
    (hRep : ReplayRunN Ω n S bp cfg o tr S')
    (hMatch : ReplayMatchesSpecFull spec hRep) :
    RefRun Ω bp cfg o ∧ StoreOracleOk Ω spec S' := by
  induction n using Nat.strongRecOn generalizing S S' bp cfg o tr with
  | ind n ih =>
    cases hRep with
    | done _ bp rp o =>
      exact ⟨RefRun.done bp rp o, hOk⟩
    | pure hp hRest =>
      rename_i m cfg'
      rcases ih m (by omega) hOk (pureStep_preserves_noOpenGroups hNoOpen hp) hRest hMatch with
        ⟨hRef, hOk'⟩
      exact ⟨RefRun.pure hp hRef, hOk'⟩
    | effHit hHit hRest =>
      rename_i m rp site arg k oE
      rcases hMatch with ⟨hArg, hMatchRest⟩
      have hEq : oE = Ω (bp ++ rp) site arg := hOk.effects_ok _ _ _ _ hArg hHit
      subst hEq
      have hNo' : NoOpenGroups (.apply (Ω (bp ++ rp) site arg) rp k) := hNoOpen
      rcases ih m (by omega) hOk hNo' hRest hMatchRest with ⟨hRef, hOk'⟩
      exact ⟨RefRun.eff hRef, hOk'⟩
    | effMiss hMiss hRest =>
      rename_i m rp site arg k tr'
      rcases hMatch with ⟨hArg, hMatchRest⟩
      have hOk1 : StoreOracleOk Ω spec (S.putEffect (bp ++ rp) site (Ω (bp ++ rp) site arg)) := by
        refine ⟨?_, hOk.outcomes_ok⟩
        intro p s arg' o' hArg' hEff
        simp only [Store.putEffect] at hEff
        by_cases heq : p = bp ++ rp ∧ s = site
        · rcases heq with ⟨rfl, rfl⟩
          simp only [hMiss] at hEff
          cases hEff
          rw [hArg] at hArg'; cases hArg'
          rfl
        · simp only [heq, ite_false] at hEff
          exact hOk.effects_ok p s arg' o' hArg' hEff
      have hNo' : NoOpenGroups (.apply (Ω (bp ++ rp) site arg) rp k) := hNoOpen
      rcases ih m (by omega) hOk1 hNo' hRest hMatchRest with ⟨hRef, hOk'⟩
      exact ⟨RefRun.eff hRef, hOk'⟩
    | groupSkip hSkip hRest =>
      rename_i m rp step body env k oG
      rcases hMatch with ⟨hGrp, hMatchRest⟩
      have hBodyRef := hOk.outcomes_ok _ _ _ _ _ _ _ hGrp hSkip
      have hNo' : NoOpenGroups (.apply oG rp k) := hNoOpen
      rcases ih m (by omega) hOk hNo' hRest hMatchRest with ⟨hRestRef, hOk'⟩
      exact ⟨RefRun.groupEnter (RefRun.frameGroup hBodyRef hRestRef), hOk'⟩
    | groupEnter hNone hRest =>
      rename_i m rp step body env k
      rcases hMatch with ⟨hGrp, hMatchRest⟩
      rcases hRest.splitGroup (cfgInner := .eval body env (rp ++ [.step step]) []) with
        ⟨n₁, n₂, oG, trG, trK, S₁, hLt, ⟨hBody⟩, ⟨hAfter⟩, _⟩
      have ⟨hMatchB, hMatchA⟩ :=
        splitGroup_matchesSpec hBody hRest hAfter hMatchRest
      have hNoBody : NoOpenGroups (.eval body env (rp ++ [.step step]) []) := rfl
      rcases ih n₁ (by omega) hOk hNoBody hBody hMatchB with ⟨hBodyRef, hOk1⟩
      have hStillNone : S₁.outcomes (groupPath bp rp step) = none := by
        have hPres := hBody.toReplay.preserves_short_outcomes (L := rp.length + 1)
          ⟨by simp [List.length_append], trivial⟩
          (p := groupPath bp rp step)
          (by simp [groupPath, List.length_append])
        rw [hPres, hNone]
      have hOk2 : StoreOracleOk Ω spec (S₁.putOutcome (groupPath bp rp step) oG) := by
        refine ⟨hOk1.effects_ok, ?_⟩
        intro gp bp' rp' step' body' env' oG' hGrp' hOut
        simp only [Store.putOutcome] at hOut
        by_cases heq : gp = groupPath bp rp step
        · subst heq
          simp only [hStillNone] at hOut
          cases hOut
          rw [hGrp] at hGrp'
          cases hGrp'
          exact hBodyRef
        · simp only [heq, ite_false] at hOut
          exact hOk1.outcomes_ok gp bp' rp' step' body' env' oG' hGrp' hOut
      have hNo' : NoOpenGroups (.apply oG rp k) := hNoOpen
      rcases ih n₂ (by omega) hOk2 hNo' hAfter hMatchA with ⟨hRestRef, hOk'⟩
      exact ⟨RefRun.groupEnter (RefRun.frameGroup hBodyRef hRestRef), hOk'⟩
    | groupExit _ =>
      simp [NoOpenGroups, Cfg.kont, openGroupPaths] at hNoOpen
    | par hL hR hK =>
      rename_i nL nR nK S₁ S₂ rp step left right env k oL oR trL trR trK
      rcases hMatch with ⟨hML, hMR, hMK⟩
      have hNoL : NoOpenGroups (.start left env) := rfl
      have hNoR : NoOpenGroups (.start right env) := rfl
      rcases ih nL (by omega) hOk hNoL hL hML with ⟨hRefL, hOk1⟩
      rcases ih nR (by omega) hOk1 hNoR hR hMR with ⟨hRefR, hOk2⟩
      have hNo' : NoOpenGroups (.apply (combinePar oL oR) rp k) := hNoOpen
      rcases ih nK (by omega) hOk2 hNo' hK hMK with ⟨hRefK, hOk3⟩
      exact ⟨RefRun.par hRefL hRefR hRefK, hOk3⟩

/-- **Theorem 2b (Restore ⇒ Reference)**:
    Under a horizon-sound, oracle-consistent store `S`, any recursive Event
    Horizon run computes the exact pure reference `Outcome` (`RefRun Ω`) and
    preserves `StoreOracleOk`. -/
theorem horizon_to_ref {Ω : Oracle} {curBuild : BuildId} {B : BranchSpecs} {spec : ExecSpec}
    {S S' : Store} {bp : Path} {e : Expr} {env : Env} {o : Outcome} {tr : Trace}
    (hSound : HorizonSound curBuild B S)
    (hOk : StoreOracleOk Ω spec S)
    (hHor : HorizonRun Ω curBuild S bp e env o tr S')
    (hCov : CoversHorizon B hHor)
    (hSpec : ∀ n (hN : ReplayRunN Ω n S bp (.start e env) o tr S'), ReplayMatchesSpecFull spec hN) :
    RefRun Ω bp (.start e env) o ∧ StoreOracleOk Ω spec S' := by
  rcases horizon_to_replay hSound hHor hCov with ⟨hRep⟩
  rcases hRep.toN with ⟨n, ⟨hN⟩⟩
  exact replayN_to_ref hOk rfl hN (hSpec n hN)

end EventHorizon

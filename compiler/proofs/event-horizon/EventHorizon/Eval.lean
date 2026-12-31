-- Copyright (C) 2026 SyncMyOrders Sp. z o.o.
-- SPDX-License-Identifier: AGPL-3.0-or-later

import EventHorizon.Store

/-!
# Replay, Cached Prefixes, Event Horizon Restore, and Live Execution

This module defines:
1. `ReplayRun` — classic durable replay from the start of every branch.
2. `CachedRun` and `CachedPrefix` — zero-write, zero-trace replay derivations
   that characterize exactly what a valid Event Horizon pair summarizes.
3. `HorizonRun` / `HorizonCfgRun` — recursive Event Horizon restore + execution
   at arbitrary parallel nesting depth.
4. `PairValid` and `HorizonSound` — the Event Horizon store invariant and its
   closure under history growth, pair writes, pair drops, and staleness.
5. `LivePrefix` — partial durable execution up to a suspension or crash point,
   which produces valid pairs.
6. `ExecSpec` / `StoreOracleOk` — oracle soundness of recorded effects and group
   outcomes.

Execution derivations (`ReplayRun`, `CachedRun`, `CachedPrefix`, `HorizonRun`,
`HorizonCfgRun`) live in `Type` so that predicates over derivations (such as
`CoversReplay`, `CoversHorizon`, and `EffectUnused`) can inspect them directly,
while all semantic properties and theorems live in `Prop`.
-/

namespace EventHorizon

/-! ### 1. Classic Durable Replay (`ReplayRun`) -/

/-- Classic durable replay derivation from configuration `cfg` on branch `bp`:
    ignores `S.pairs`, serves cached effects/outcomes from `S`, calls `Ω` on
    misses (emitting `CallEvent`s in `trace`), and records new outcomes in `S'`. -/
inductive ReplayRun (Ω : Oracle) : Store → Path → Cfg → Outcome → Trace → Store → Type where
  | done (S : Store) (bp rp : Path) (o : Outcome) :
      ReplayRun Ω S bp (.apply o rp []) o [] S
  | pure {S S' : Store} {bp : Path} {cfg cfg' : Cfg} {o : Outcome} {tr : Trace} :
      pureStep cfg = some cfg' →
      ReplayRun Ω S bp cfg' o tr S' →
      ReplayRun Ω S bp cfg o tr S'
  | effHit {S S' : Store} {bp rp : Path} {site : SiteId} {arg : Val} {k : Kont}
           {oE o : Outcome} {tr : Trace} :
      S.effects (bp ++ rp) site = some oE →
      ReplayRun Ω S bp (.apply oE rp k) o tr S' →
      ReplayRun Ω S bp (.apply (.ok arg) rp (.effArg site :: k)) o tr S'
  | effMiss {S S' : Store} {bp rp : Path} {site : SiteId} {arg : Val} {k : Kont}
            {o : Outcome} {tr : Trace} :
      S.effects (bp ++ rp) site = none →
      ReplayRun Ω (S.putEffect (bp ++ rp) site (Ω (bp ++ rp) site arg))
        bp (.apply (Ω (bp ++ rp) site arg) rp k) o tr S' →
      ReplayRun Ω S bp (.apply (.ok arg) rp (.effArg site :: k)) o
        (⟨bp ++ rp, site, arg⟩ :: tr) S'
  | groupSkip {S S' : Store} {bp rp : Path} {step : StepId} {body : Expr} {env : Env}
              {k : Kont} {oG o : Outcome} {tr : Trace} :
      S.outcomes (groupPath bp rp step) = some oG →
      ReplayRun Ω S bp (.apply oG rp k) o tr S' →
      ReplayRun Ω S bp (.eval (.group step body) env rp k) o tr S'
  | groupEnter {S S' : Store} {bp rp : Path} {step : StepId} {body : Expr} {env : Env}
               {k : Kont} {o : Outcome} {tr : Trace} :
      S.outcomes (groupPath bp rp step) = none →
      ReplayRun Ω S bp (.eval body env (rp ++ [.step step]) (.groupEnd step rp :: k)) o tr S' →
      ReplayRun Ω S bp (.eval (.group step body) env rp k) o tr S'
  | groupExit {S S' : Store} {bp rp outerRp : Path} {step : StepId}
              {oG o : Outcome} {k : Kont} {tr : Trace} :
      ReplayRun Ω (S.putOutcome (groupPath bp outerRp step) oG)
        bp (.apply oG outerRp k) o tr S' →
      ReplayRun Ω S bp (.apply oG rp (.groupEnd step outerRp :: k)) o tr S'
  | par {S S₁ S₂ S₃ : Store} {bp rp : Path} {step : StepId} {left right : Expr}
        {env : Env} {k : Kont} {oL oR o : Outcome} {trL trR trK : Trace} :
      ReplayRun Ω S (branchPath bp rp step 0) (.start left env) oL trL S₁ →
      ReplayRun Ω S₁ (branchPath bp rp step 1) (.start right env) oR trR S₂ →
      ReplayRun Ω S₂ bp (.apply (combinePar oL oR) rp k) o trK S₃ →
      ReplayRun Ω S bp (.eval (.par step left right) env rp k) o (trL ++ trR ++ trK) S₃

/-- `ReplayRun` only grows history monotonically and never changes `pairs`. -/
theorem ReplayRun.histLe {Ω : Oracle} {S S' : Store} {bp : Path} {cfg : Cfg}
    {o : Outcome} {tr : Trace}
    (h : ReplayRun Ω S bp cfg o tr S') :
    HistLe S S' ∧ S'.pairs = S.pairs := by
  induction h with
  | done S _ _ _ => exact ⟨HistLe.refl S, rfl⟩
  | pure _ _ ih => exact ih
  | effHit _ _ ih => exact ih
  | effMiss _ _ ih =>
    exact ⟨(HistLe.putEffect _ _ _ _).trans ih.1, ih.2⟩
  | groupSkip _ _ ih => exact ih
  | groupEnter _ _ ih => exact ih
  | groupExit _ ih =>
    exact ⟨(HistLe.putOutcome _ _ _).trans ih.1, ih.2⟩
  | par _ _ _ ihL ihR ihK =>
    exact ⟨ihL.1.trans (ihR.1.trans ihK.1), ihK.2.trans (ihR.2.trans ihL.2)⟩

/-- `ReplayRun` depends only on `effects` and `outcomes`, never on `pairs`. -/
theorem ReplayRun.sameHist {Ω : Oracle} {S₁ S₂ S₁' : Store} {bp : Path} {cfg : Cfg}
    {o : Outcome} {tr : Trace}
    (hRun : ReplayRun Ω S₁ bp cfg o tr S₁')
    (hSame : SameHist S₁ S₂) :
    ∃ S₂', ∃ _ : ReplayRun Ω S₂ bp cfg o tr S₂', SameHist S₁' S₂' := by
  induction hRun generalizing S₂ with
  | done _ bp rp o =>
    exact ⟨S₂, ReplayRun.done S₂ bp rp o, hSame⟩
  | pure hp _ ih =>
    rcases ih hSame with ⟨S₂', hR, hS⟩
    exact ⟨S₂', ReplayRun.pure hp hR, hS⟩
  | effHit hHit _ ih =>
    rw [hSame.effects_eq] at hHit
    rcases ih hSame with ⟨S₂', hR, hS⟩
    exact ⟨S₂', ReplayRun.effHit hHit hR, hS⟩
  | effMiss hMiss _ ih =>
    rw [hSame.effects_eq] at hMiss
    rcases ih (hSame.putEffect _ _ _) with ⟨S₂', hR, hS⟩
    exact ⟨S₂', ReplayRun.effMiss hMiss hR, hS⟩
  | groupSkip hSkip _ ih =>
    rw [hSame.outcomes_eq] at hSkip
    rcases ih hSame with ⟨S₂', hR, hS⟩
    exact ⟨S₂', ReplayRun.groupSkip hSkip hR, hS⟩
  | groupEnter hNone _ ih =>
    rw [hSame.outcomes_eq] at hNone
    rcases ih hSame with ⟨S₂', hR, hS⟩
    exact ⟨S₂', ReplayRun.groupEnter hNone hR, hS⟩
  | groupExit _ ih =>
    rcases ih (hSame.putOutcome _ _) with ⟨S₂', hR, hS⟩
    exact ⟨S₂', ReplayRun.groupExit hR, hS⟩
  | par _ _ _ ihL ihR ihK =>
    rcases ihL hSame with ⟨S₂L, hRL, hSL⟩
    rcases ihR hSL with ⟨S₂R, hRR, hSR⟩
    rcases ihK hSR with ⟨S₂K, hRK, hSK⟩
    exact ⟨S₂K, ReplayRun.par hRL hRR hRK, hSK⟩

/-- `ReplayRun` is deterministic in `(o, tr, S')`. -/
theorem ReplayRun.det {Ω : Oracle} {S S₁ S₂ : Store} {bp : Path} {cfg : Cfg}
    {o₁ o₂ : Outcome} {tr₁ tr₂ : Trace}
    (h₁ : ReplayRun Ω S bp cfg o₁ tr₁ S₁)
    (h₂ : ReplayRun Ω S bp cfg o₂ tr₂ S₂) :
    o₁ = o₂ ∧ tr₁ = tr₂ ∧ S₁ = S₂ := by
  induction h₁ generalizing o₂ tr₂ S₂ with
  | done _ _ _ _ =>
    cases h₂ with
    | done => exact ⟨rfl, rfl, rfl⟩
    | pure hp _ => simp [pureStep] at hp
  | pure hp _ ih =>
    cases h₂ with
    | done => simp [pureStep] at hp
    | pure hp' h₂' =>
      rw [hp] at hp'; cases hp'
      exact ih h₂'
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
      exact ih h₂'
    | effMiss hMiss _ => rw [hHit] at hMiss; contradiction
  | effMiss hMiss _ ih =>
    cases h₂ with
    | pure hp _ => simp [pureStep] at hp
    | effHit hHit _ => rw [hMiss] at hHit; contradiction
    | effMiss _ h₂' =>
      rcases ih h₂' with ⟨rfl, rfl, rfl⟩
      exact ⟨rfl, rfl, rfl⟩
  | groupSkip hSkip _ ih =>
    cases h₂ with
    | pure hp _ => simp [pureStep] at hp
    | groupSkip hSkip' h₂' =>
      rw [hSkip] at hSkip'; cases hSkip'
      exact ih h₂'
    | groupEnter hNone _ => rw [hSkip] at hNone; contradiction
  | groupEnter hNone _ ih =>
    cases h₂ with
    | pure hp _ => simp [pureStep] at hp
    | groupSkip hSkip _ => rw [hNone] at hSkip; contradiction
    | groupEnter _ h₂' => exact ih h₂'
  | groupExit _ ih =>
    cases h₂ with
    | pure hp _ => simp [pureStep] at hp
    | groupExit h₂' => exact ih h₂'
  | par _ _ _ ihL ihR ihK =>
    cases h₂ with
    | pure hp _ => simp [pureStep] at hp
    | par hL' hR' hK' =>
      rcases ihL hL' with ⟨rfl, rfl, rfl⟩
      rcases ihR hR' with ⟨rfl, rfl, rfl⟩
      rcases ihK hK' with ⟨rfl, rfl, rfl⟩
      exact ⟨rfl, rfl, rfl⟩

/-! ### 2. Zero-Write Cached Replay (`CachedRun` & `CachedPrefix`) -/

/-- A branch configuration that completes purely from records already in `S`
    (zero external calls, zero store writes, never reads a `none`). -/
inductive CachedRun (S : Store) : Path → Cfg → Outcome → Type where
  | done (bp rp : Path) (o : Outcome) :
      CachedRun S bp (.apply o rp []) o
  | pure {bp : Path} {cfg cfg' : Cfg} {o : Outcome} :
      pureStep cfg = some cfg' →
      CachedRun S bp cfg' o →
      CachedRun S bp cfg o
  | effHit {bp rp : Path} {site : SiteId} {arg : Val} {k : Kont} {oE o : Outcome} :
      S.effects (bp ++ rp) site = some oE →
      CachedRun S bp (.apply oE rp k) o →
      CachedRun S bp (.apply (.ok arg) rp (.effArg site :: k)) o
  | groupSkip {bp rp : Path} {step : StepId} {body : Expr} {env : Env}
              {k : Kont} {oG o : Outcome} :
      S.outcomes (groupPath bp rp step) = some oG →
      CachedRun S bp (.apply oG rp k) o →
      CachedRun S bp (.eval (.group step body) env rp k) o
  | par {bp rp : Path} {step : StepId} {left right : Expr} {env : Env} {k : Kont}
        {oL oR o : Outcome} :
      CachedRun S (branchPath bp rp step 0) (.start left env) oL →
      CachedRun S (branchPath bp rp step 1) (.start right env) oR →
      CachedRun S bp (.apply (combinePar oL oR) rp k) o →
      CachedRun S bp (.eval (.par step left right) env rp k) o

/-- A zero-write, zero-trace replay prefix from `cfg₁` to `cfg₂` in store `S`.
    Every completed group along the prefix is skipped via `S.outcomes`, while
    every still-open group is entered via `groupEnter` and remains on `cfg₂.kont`. -/
inductive CachedPrefix (S : Store) : Path → Cfg → Cfg → Type where
  | refl (bp : Path) (cfg : Cfg) :
      CachedPrefix S bp cfg cfg
  | pure {bp : Path} {cfg₁ cfg₂ cfg₃ : Cfg} :
      pureStep cfg₁ = some cfg₂ →
      CachedPrefix S bp cfg₂ cfg₃ →
      CachedPrefix S bp cfg₁ cfg₃
  | effHit {bp rp : Path} {site : SiteId} {arg : Val} {k : Kont}
           {oE : Outcome} {cfg₃ : Cfg} :
      S.effects (bp ++ rp) site = some oE →
      CachedPrefix S bp (.apply oE rp k) cfg₃ →
      CachedPrefix S bp (.apply (.ok arg) rp (.effArg site :: k)) cfg₃
  | groupSkip {bp rp : Path} {step : StepId} {body : Expr} {env : Env}
              {k : Kont} {oG : Outcome} {cfg₃ : Cfg} :
      S.outcomes (groupPath bp rp step) = some oG →
      CachedPrefix S bp (.apply oG rp k) cfg₃ →
      CachedPrefix S bp (.eval (.group step body) env rp k) cfg₃
  | groupEnter {bp rp : Path} {step : StepId} {body : Expr} {env : Env}
               {k : Kont} {cfg₃ : Cfg} :
      S.outcomes (groupPath bp rp step) = none →
      CachedPrefix S bp (.eval body env (rp ++ [.step step]) (.groupEnd step rp :: k)) cfg₃ →
      CachedPrefix S bp (.eval (.group step body) env rp k) cfg₃
  | par {bp rp : Path} {step : StepId} {left right : Expr} {env : Env} {k : Kont}
        {oL oR : Outcome} {cfg₃ : Cfg} :
      CachedRun S (branchPath bp rp step 0) (.start left env) oL →
      CachedRun S (branchPath bp rp step 1) (.start right env) oR →
      CachedPrefix S bp (.apply (combinePar oL oR) rp k) cfg₃ →
      CachedPrefix S bp (.eval (.par step left right) env rp k) cfg₃

def CachedRun.mono {S₁ S₂ : Store} {bp : Path} {cfg : Cfg} {o : Outcome}
    (hLe : HistLe S₁ S₂) (h : CachedRun S₁ bp cfg o) :
    CachedRun S₂ bp cfg o :=
  match h with
  | .done bp rp o => .done bp rp o
  | .pure hp rest => .pure hp (rest.mono hLe)
  | .effHit hHit rest => .effHit (hLe.effects_mono _ _ _ hHit) (rest.mono hLe)
  | .groupSkip hSkip rest => .groupSkip (hLe.outcomes_mono _ _ hSkip) (rest.mono hLe)
  | .par hL hR hK => .par (hL.mono hLe) (hR.mono hLe) (hK.mono hLe)

def CachedRun.toReplay {Ω : Oracle} {S : Store} {bp : Path} {cfg : Cfg} {o : Outcome}
    (h : CachedRun S bp cfg o) :
    ReplayRun Ω S bp cfg o [] S :=
  match h with
  | .done bp rp o => .done S bp rp o
  | .pure hp rest => .pure hp rest.toReplay
  | .effHit hHit rest => .effHit hHit rest.toReplay
  | .groupSkip hSkip rest => .groupSkip hSkip rest.toReplay
  | .par hL hR hK => .par hL.toReplay hR.toReplay hK.toReplay

theorem CachedPrefix.openGroups_subset {S : Store} {bp : Path} {cfg₁ cfg₂ : Cfg}
    (h : CachedPrefix S bp cfg₁ cfg₂) :
    ∀ gp ∈ openGroupPaths bp cfg₁.kont, gp ∈ openGroupPaths bp cfg₂.kont := by
  induction h with
  | refl => intro gp hmem; exact hmem
  | pure hp _ ih =>
    intro gp hmem
    apply ih
    rwa [pureStep_preserves_openGroups hp]
  | effHit _ _ ih =>
    intro gp hmem
    exact ih gp hmem
  | groupSkip _ _ ih =>
    intro gp hmem
    exact ih gp hmem
  | groupEnter _ _ ih =>
    intro gp hmem
    apply ih
    exact List.mem_cons_of_mem _ hmem
  | par _ _ _ ih =>
    intro gp hmem
    exact ih gp hmem

/-- Monotonicity of `CachedPrefix` under history growth, provided the target
    configuration `cfg₂` has not become stale in `S₂`. -/
def CachedPrefix.mono {S₁ S₂ : Store} {bp : Path} {cfg₁ cfg₂ : Cfg}
    (hLe : HistLe S₁ S₂)
    (hPfx : CachedPrefix S₁ bp cfg₁ cfg₂)
    (hNotStale : isStale S₂ bp (.paused cfg₂) = false) :
    CachedPrefix S₂ bp cfg₁ cfg₂ :=
  match hPfx with
  | .refl _ cfg => .refl bp cfg
  | .pure hp rest => .pure hp (rest.mono hLe hNotStale)
  | .effHit hHit rest => .effHit (hLe.effects_mono _ _ _ hHit) (rest.mono hLe hNotStale)
  | .groupSkip hSkip rest => .groupSkip (hLe.outcomes_mono _ _ hSkip) (rest.mono hLe hNotStale)
  | @CachedPrefix.groupEnter _ _ rp step _ _ _ cfg₃ _ hRest =>
    let hInEnd : groupPath bp rp step ∈ openGroupPaths bp cfg₃.kont :=
      hRest.openGroups_subset _ List.mem_cons_self
    let hNone₂ : S₂.outcomes (groupPath bp rp step) = none :=
      (not_isStale_paused_iff S₂ bp cfg₃).mp hNotStale _ hInEnd
    .groupEnter hNone₂ (hRest.mono hLe hNotStale)
  | .par hL hR rest => .par (hL.mono hLe) (hR.mono hLe) (rest.mono hLe hNotStale)

def CachedPrefix.trans {S : Store} {bp : Path} {cfg₁ cfg₂ cfg₃ : Cfg}
    (h12 : CachedPrefix S bp cfg₁ cfg₂)
    (h23 : CachedPrefix S bp cfg₂ cfg₃) :
    CachedPrefix S bp cfg₁ cfg₃ :=
  match h12 with
  | .refl _ _ => h23
  | .pure hp rest => .pure hp (rest.trans h23)
  | .effHit hHit rest => .effHit hHit (rest.trans h23)
  | .groupSkip hSkip rest => .groupSkip hSkip (rest.trans h23)
  | .groupEnter hNone rest => .groupEnter hNone (rest.trans h23)
  | .par hL hR rest => .par hL hR (rest.trans h23)

/-- Prepending a `CachedPrefix` to a `ReplayRun` changes neither `o`, `tr`, nor `S'`. -/
def CachedPrefix.prependReplay {Ω : Oracle} {S S' : Store} {bp : Path}
    {cfg₁ cfg₂ : Cfg} {o : Outcome} {tr : Trace}
    (hPfx : CachedPrefix S bp cfg₁ cfg₂)
    (hRun : ReplayRun Ω S bp cfg₂ o tr S') :
    ReplayRun Ω S bp cfg₁ o tr S' :=
  match hPfx with
  | .refl _ _ => hRun
  | .pure hp rest => .pure hp (rest.prependReplay hRun)
  | .effHit hHit rest => .effHit hHit (rest.prependReplay hRun)
  | .groupSkip hSkip rest => .groupSkip hSkip (rest.prependReplay hRun)
  | .groupEnter hNone rest => .groupEnter hNone (rest.prependReplay hRun)
  | .par hL hR rest => .par hL.toReplay hR.toReplay (rest.prependReplay hRun)

/-- Stripping a `CachedPrefix` from the front of a `ReplayRun` leaves the exact
    same `(o, tr, S')` starting from `cfg₂`. -/
theorem CachedPrefix.stripReplay {Ω : Oracle} {S S' : Store} {bp : Path}
    {cfg₁ cfg₂ : Cfg} {o : Outcome} {tr : Trace}
    (hPfx : CachedPrefix S bp cfg₁ cfg₂)
    (hRun : ReplayRun Ω S bp cfg₁ o tr S') :
    Nonempty (ReplayRun Ω S bp cfg₂ o tr S') := by
  induction hPfx with
  | refl => exact ⟨hRun⟩
  | pure hp _ ih =>
    cases hRun with
    | done => simp [pureStep] at hp
    | pure hp' hRun' =>
      rw [hp] at hp'; cases hp'
      exact ih hRun'
    | effHit => simp [pureStep] at hp
    | effMiss => simp [pureStep] at hp
    | groupSkip => simp [pureStep] at hp
    | groupEnter => simp [pureStep] at hp
    | groupExit => simp [pureStep] at hp
    | par => simp [pureStep] at hp
  | effHit hHit _ ih =>
    cases hRun with
    | pure hp _ => simp [pureStep] at hp
    | effHit hHit' hRun' =>
      rw [hHit] at hHit'; cases hHit'
      exact ih hRun'
    | effMiss hMiss _ => rw [hHit] at hMiss; contradiction
  | groupSkip hSkip _ ih =>
    cases hRun with
    | pure hp _ => simp [pureStep] at hp
    | groupSkip hSkip' hRun' =>
      rw [hSkip] at hSkip'; cases hSkip'
      exact ih hRun'
    | groupEnter hNone _ => rw [hSkip] at hNone; contradiction
  | groupEnter hNone _ ih =>
    cases hRun with
    | pure hp _ => simp [pureStep] at hp
    | groupSkip hSkip _ => rw [hNone] at hSkip; contradiction
    | groupEnter _ hRun' => exact ih hRun'
  | par hL hR _ ih =>
    cases hRun with
    | pure hp _ => simp [pureStep] at hp
    | par hRL' hRR' hRK' =>
      have hDetL := ReplayRun.det (hL.toReplay (Ω := Ω)) hRL'
      rcases hDetL with ⟨rfl, rfl, rfl⟩
      have hDetR := ReplayRun.det (hR.toReplay (Ω := Ω)) hRR'
      rcases hDetR with ⟨rfl, rfl, rfl⟩
      exact ih hRK'

/-! ### 3. Recursive Event Horizon Restore & Execution (`HorizonRun`) -/

mutual
  /-- Event Horizon execution of a branch `(e, env)` at `bp`:
      uses `S.pairs bp` if present, matching `curBuild`, and not stale;
      otherwise falls back to starting at `Cfg.start e env` (still restoring
      any nested `par` branches recursively). -/
  inductive HorizonRun (Ω : Oracle) (curBuild : BuildId) :
      Store → Path → Expr → Env → Outcome → Trace → Store → Type where
    | restoreEnded {S : Store} {bp : Path} {e : Expr} {env : Env} {o : Outcome} :
        usablePair curBuild S bp = some (.ended o) →
        HorizonRun Ω curBuild S bp e env o [] S
    | restorePaused {S S' : Store} {bp : Path} {e : Expr} {env : Env} {cfg : Cfg}
                    {o : Outcome} {tr : Trace} :
        usablePair curBuild S bp = some (.paused cfg) →
        HorizonCfgRun Ω curBuild S bp cfg o tr S' →
        HorizonRun Ω curBuild S bp e env o tr S'
    | fallback {S S' : Store} {bp : Path} {e : Expr} {env : Env}
               {o : Outcome} {tr : Trace} :
        usablePair curBuild S bp = none →
        HorizonCfgRun Ω curBuild S bp (.start e env) o tr S' →
        HorizonRun Ω curBuild S bp e env o tr S'

  /-- Continuing execution of a branch from configuration `cfg` under the Event Horizon. -/
  inductive HorizonCfgRun (Ω : Oracle) (curBuild : BuildId) :
      Store → Path → Cfg → Outcome → Trace → Store → Type where
    | done (S : Store) (bp rp : Path) (o : Outcome) :
        HorizonCfgRun Ω curBuild S bp (.apply o rp []) o [] S
    | pure {S S' : Store} {bp : Path} {cfg cfg' : Cfg} {o : Outcome} {tr : Trace} :
        pureStep cfg = some cfg' →
        HorizonCfgRun Ω curBuild S bp cfg' o tr S' →
        HorizonCfgRun Ω curBuild S bp cfg o tr S'
    | effHit {S S' : Store} {bp rp : Path} {site : SiteId} {arg : Val} {k : Kont}
             {oE o : Outcome} {tr : Trace} :
        S.effects (bp ++ rp) site = some oE →
        HorizonCfgRun Ω curBuild S bp (.apply oE rp k) o tr S' →
        HorizonCfgRun Ω curBuild S bp (.apply (.ok arg) rp (.effArg site :: k)) o tr S'
    | effMiss {S S' : Store} {bp rp : Path} {site : SiteId} {arg : Val} {k : Kont}
              {o : Outcome} {tr : Trace} :
        S.effects (bp ++ rp) site = none →
        HorizonCfgRun Ω curBuild (S.putEffect (bp ++ rp) site (Ω (bp ++ rp) site arg))
          bp (.apply (Ω (bp ++ rp) site arg) rp k) o tr S' →
        HorizonCfgRun Ω curBuild S bp (.apply (.ok arg) rp (.effArg site :: k)) o
          (⟨bp ++ rp, site, arg⟩ :: tr) S'
    | groupSkip {S S' : Store} {bp rp : Path} {step : StepId} {body : Expr} {env : Env}
                {k : Kont} {oG o : Outcome} {tr : Trace} :
        S.outcomes (groupPath bp rp step) = some oG →
        HorizonCfgRun Ω curBuild S bp (.apply oG rp k) o tr S' →
        HorizonCfgRun Ω curBuild S bp (.eval (.group step body) env rp k) o tr S'
    | groupEnter {S S' : Store} {bp rp : Path} {step : StepId} {body : Expr} {env : Env}
                 {k : Kont} {o : Outcome} {tr : Trace} :
        S.outcomes (groupPath bp rp step) = none →
        HorizonCfgRun Ω curBuild S bp
          (.eval body env (rp ++ [.step step]) (.groupEnd step rp :: k)) o tr S' →
        HorizonCfgRun Ω curBuild S bp (.eval (.group step body) env rp k) o tr S'
    | groupExit {S S' : Store} {bp rp outerRp : Path} {step : StepId}
                {oG o : Outcome} {k : Kont} {tr : Trace} :
        HorizonCfgRun Ω curBuild (S.putOutcome (groupPath bp outerRp step) oG)
          bp (.apply oG outerRp k) o tr S' →
        HorizonCfgRun Ω curBuild S bp (.apply oG rp (.groupEnd step outerRp :: k)) o tr S'
    | par {S S₁ S₂ S₃ : Store} {bp rp : Path} {step : StepId} {left right : Expr}
          {env : Env} {k : Kont} {oL oR o : Outcome} {trL trR trK : Trace} :
        HorizonRun Ω curBuild S (branchPath bp rp step 0) left env oL trL S₁ →
        HorizonRun Ω curBuild S₁ (branchPath bp rp step 1) right env oR trR S₂ →
        HorizonCfgRun Ω curBuild S₂ bp (.apply (combinePar oL oR) rp k) o trK S₃ →
        HorizonCfgRun Ω curBuild S bp (.eval (.par step left right) env rp k) o
          (trL ++ trR ++ trK) S₃
end

/-! ### 4. Event Horizon Validity Invariant (`PairValid` & `HorizonSound`) -/

/-- Exact validity condition for a pair state at branch `(bp, e, env)` in store `S`:
    * `ended o`: the entire branch is already cached in `S` with result `o`;
    * `paused cfg`: whenever `cfg` is not stale, `S` holds a zero-write cached
      prefix from the branch's start down to `cfg`. -/
def PairValid (S : Store) (bp : Path) (e : Expr) (env : Env) : PairState → Prop
  | .ended o    => Nonempty (CachedRun S bp (.start e env) o)
  | .paused cfg => isStale S bp (.paused cfg) = false →
                   Nonempty (CachedPrefix S bp (.start e env) cfg)

theorem PairValid.mono {S₁ S₂ : Store} {bp : Path} {e : Expr} {env : Env} {ps : PairState}
    (hLe : HistLe S₁ S₂) (hValid : PairValid S₁ bp e env ps) :
    PairValid S₂ bp e env ps := by
  cases ps with
  | ended o =>
    rcases hValid with ⟨hC⟩
    exact ⟨hC.mono hLe⟩
  | paused cfg =>
    intro hNotStale₂
    have hNotStale₁ : isStale S₁ bp (.paused cfg) = false := by
      rw [not_isStale_paused_iff] at hNotStale₂ ⊢
      intro gp hmem
      cases h1 : S₁.outcomes gp with
      | none => rfl
      | some o =>
        have h2 := hLe.outcomes_mono gp o h1
        rw [hNotStale₂ gp hmem] at h2
        contradiction
    rcases hValid hNotStale₁ with ⟨hPfx⟩
    exact ⟨hPfx.mono hLe hNotStale₂⟩

/-- Map registering the `(Expr, Env)` assigned to each branch path `bp`. -/
abbrev BranchSpecs := Path → Option (Expr × Env)

/-- `HorizonSound curBuild B S`: every stored pair of `curBuild` at any branch
    registered in `B` is `PairValid` in `S`. -/
def HorizonSound (curBuild : BuildId) (B : BranchSpecs) (S : Store) : Prop :=
  ∀ bp e env pair,
    B bp = some (e, env) →
    S.pairs bp = some pair →
    pair.build = curBuild →
    PairValid S bp e env pair.state

theorem HorizonSound.mono {curBuild : BuildId} {B : BranchSpecs} {S₁ S₂ : Store}
    (hLe : HistLe S₁ S₂)
    (hPairs : ∀ bp pair, S₂.pairs bp = some pair → pair.build = curBuild →
      S₁.pairs bp = some pair)
    (hSound : HorizonSound curBuild B S₁) :
    HorizonSound curBuild B S₂ := by
  intro bp e env pair hB hP hBuild
  exact (hSound bp e env pair hB (hPairs bp pair hP hBuild) hBuild).mono hLe

theorem HorizonSound.putEffect {curBuild : BuildId} {B : BranchSpecs} {S : Store}
    (p : Path) (s : SiteId) (o : Outcome)
    (hSound : HorizonSound curBuild B S) :
    HorizonSound curBuild B (S.putEffect p s o) :=
  hSound.mono (HistLe.putEffect S p s o) (fun _ _ h _ => h)

theorem HorizonSound.putOutcome {curBuild : BuildId} {B : BranchSpecs} {S : Store}
    (p : Path) (o : Outcome)
    (hSound : HorizonSound curBuild B S) :
    HorizonSound curBuild B (S.putOutcome p o) :=
  hSound.mono (HistLe.putOutcome S p o) (fun _ _ h _ => h)

theorem HorizonSound.dropPair {curBuild : BuildId} {B : BranchSpecs} {S : Store}
    (bp : Path) (hSound : HorizonSound curBuild B S) :
    HorizonSound curBuild B (S.dropPair bp) := by
  intro bp' e env pair hB hP hBuild
  simp only [Store.dropPair] at hP
  split at hP
  · contradiction
  · exact (hSound bp' e env pair hB hP hBuild).mono (HistLe.dropPair S bp)

theorem HorizonSound.putPair {curBuild : BuildId} {B : BranchSpecs} {S : Store}
    {bp : Path} {pair : BranchPair}
    (hSound : HorizonSound curBuild B S)
    (hNew : pair.build = curBuild → ∀ e env, B bp = some (e, env) → PairValid S bp e env pair.state) :
    HorizonSound curBuild B (S.putPair bp pair) := by
  intro bp' e env pair' hB hP hBuild
  simp only [Store.putPair] at hP
  by_cases heq : bp' = bp
  · subst heq
    simp only [ite_true, Option.some.injEq] at hP
    subst hP
    exact (hNew hBuild e env hB).mono (HistLe.putPair S bp' pair)
  · simp only [heq, ite_false] at hP
    exact (hSound bp' e env pair' hB hP hBuild).mono (HistLe.putPair S bp pair)

theorem HorizonSound.empty (curBuild : BuildId) (B : BranchSpecs) :
    HorizonSound curBuild B Store.empty := by
  intro _ _ _ _ _ hP _
  simp [Store.empty] at hP

/-! ### 5. Branch-Covering Predicates (`CoversReplay` & `CoversHorizon`) -/

/-- `CoversReplay B h`: every `par` node executed in `h` has its two child
    branches registered in `B`. -/
def CoversReplay {Ω : Oracle} (B : BranchSpecs) :
    ∀ {S bp cfg o tr S'}, ReplayRun Ω S bp cfg o tr S' → Prop
  | _, _, _, _, _, _, .done _ _ _ _ => True
  | _, _, _, _, _, _, .pure _ h => CoversReplay B h
  | _, _, _, _, _, _, .effHit _ h => CoversReplay B h
  | _, _, _, _, _, _, .effMiss _ h => CoversReplay B h
  | _, _, _, _, _, _, .groupSkip _ h => CoversReplay B h
  | _, _, _, _, _, _, .groupEnter _ h => CoversReplay B h
  | _, _, _, _, _, _, .groupExit h => CoversReplay B h
  | _, _, _, _, _, _, @ReplayRun.par _ _ _ _ _ bp rp step left right env _ _ _ _ _ _ _ hL hR hK =>
      B (branchPath bp rp step 0) = some (left, env) ∧
      B (branchPath bp rp step 1) = some (right, env) ∧
      CoversReplay B hL ∧ CoversReplay B hR ∧ CoversReplay B hK

mutual
  /-- `CoversHorizon B h`: every branch and nested `par` branch entered in `h`
      is registered in `B`. -/
  def CoversHorizon {Ω : Oracle} {curBuild : BuildId} (B : BranchSpecs) :
      ∀ {S bp e env o tr S'}, HorizonRun Ω curBuild S bp e env o tr S' → Prop
    | _, bp, e, env, _, _, _, .restoreEnded _ =>
        B bp = some (e, env)
    | _, bp, e, env, _, _, _, .restorePaused _ h =>
        B bp = some (e, env) ∧ CoversHorizonCfg B h
    | _, bp, e, env, _, _, _, .fallback _ h =>
        B bp = some (e, env) ∧ CoversHorizonCfg B h

  def CoversHorizonCfg {Ω : Oracle} {curBuild : BuildId} (B : BranchSpecs) :
      ∀ {S bp cfg o tr S'}, HorizonCfgRun Ω curBuild S bp cfg o tr S' → Prop
    | _, _, _, _, _, _, .done _ _ _ _ => True
    | _, _, _, _, _, _, .pure _ h => CoversHorizonCfg B h
    | _, _, _, _, _, _, .effHit _ h => CoversHorizonCfg B h
    | _, _, _, _, _, _, .effMiss _ h => CoversHorizonCfg B h
    | _, _, _, _, _, _, .groupSkip _ h => CoversHorizonCfg B h
    | _, _, _, _, _, _, .groupEnter _ h => CoversHorizonCfg B h
    | _, _, _, _, _, _, .groupExit h => CoversHorizonCfg B h
    | _, _, _, _, _, _, .par hL hR hK =>
        CoversHorizon B hL ∧ CoversHorizon B hR ∧ CoversHorizonCfg B hK
end

/-! ### 6. Partial Live Execution (`LivePrefix`) -/

/-- Partial durable execution of a branch from `cfg₁` to `cfg₂` that records
    effects, completed group outcomes, and completed `par` sub-branches into `S`
    along the way, stopping before completion (at a suspension or crash point). -/
inductive LivePrefix (Ω : Oracle) : Store → Path → Cfg → Cfg → Store → Prop where
  | refl (S : Store) (bp : Path) (cfg : Cfg) :
      LivePrefix Ω S bp cfg cfg S
  | pure {S S' : Store} {bp : Path} {cfg₁ cfg₂ cfg₃ : Cfg} :
      pureStep cfg₁ = some cfg₂ →
      LivePrefix Ω S bp cfg₂ cfg₃ S' →
      LivePrefix Ω S bp cfg₁ cfg₃ S'
  | effHit {S S' : Store} {bp rp : Path} {site : SiteId} {arg : Val} {k : Kont}
           {oE : Outcome} {cfg₃ : Cfg} :
      S.effects (bp ++ rp) site = some oE →
      LivePrefix Ω S bp (.apply oE rp k) cfg₃ S' →
      LivePrefix Ω S bp (.apply (.ok arg) rp (.effArg site :: k)) cfg₃ S'
  | effMiss {S S' : Store} {bp rp : Path} {site : SiteId} {arg : Val} {k : Kont}
            {cfg₃ : Cfg} :
      S.effects (bp ++ rp) site = none →
      LivePrefix Ω (S.putEffect (bp ++ rp) site (Ω (bp ++ rp) site arg))
        bp (.apply (Ω (bp ++ rp) site arg) rp k) cfg₃ S' →
      LivePrefix Ω S bp (.apply (.ok arg) rp (.effArg site :: k)) cfg₃ S'
  | groupSkip {S S' : Store} {bp rp : Path} {step : StepId} {body : Expr} {env : Env}
              {k : Kont} {oG : Outcome} {cfg₃ : Cfg} :
      S.outcomes (groupPath bp rp step) = some oG →
      LivePrefix Ω S bp (.apply oG rp k) cfg₃ S' →
      LivePrefix Ω S bp (.eval (.group step body) env rp k) cfg₃ S'
  | groupDone {S S₁ S₂ : Store} {bp rp : Path} {step : StepId} {body : Expr} {env : Env}
              {k : Kont} {oG : Outcome} {trG : Trace} {cfg₃ : Cfg} :
      S.outcomes (groupPath bp rp step) = none →
      ReplayRun Ω S bp (.eval body env (rp ++ [.step step]) []) oG trG S₁ →
      LivePrefix Ω (S₁.putOutcome (groupPath bp rp step) oG)
        bp (.apply oG rp k) cfg₃ S₂ →
      LivePrefix Ω S bp (.eval (.group step body) env rp k) cfg₃ S₂
  | groupEnter {S S' : Store} {bp rp : Path} {step : StepId} {body : Expr} {env : Env}
               {k : Kont} {cfg₃ : Cfg} :
      S.outcomes (groupPath bp rp step) = none →
      LivePrefix Ω S bp (.eval body env (rp ++ [.step step]) (.groupEnd step rp :: k)) cfg₃ S' →
      LivePrefix Ω S bp (.eval (.group step body) env rp k) cfg₃ S'
  | par {S S₁ S₂ S₃ : Store} {bp rp : Path} {step : StepId} {left right : Expr}
        {env : Env} {k : Kont} {oL oR : Outcome} {trL trR : Trace} {cfg₃ : Cfg} :
      ReplayRun Ω S (branchPath bp rp step 0) (.start left env) oL trL S₁ →
      ReplayRun Ω S₁ (branchPath bp rp step 1) (.start right env) oR trR S₂ →
      LivePrefix Ω S₂ bp (.apply (combinePar oL oR) rp k) cfg₃ S₃ →
      LivePrefix Ω S bp (.eval (.par step left right) env rp k) cfg₃ S₃

/-- `LivePrefix` grows history monotonically and leaves `pairs` untouched. -/
theorem LivePrefix.histLe {Ω : Oracle} {S S' : Store} {bp : Path} {cfg₁ cfg₂ : Cfg}
    (h : LivePrefix Ω S bp cfg₁ cfg₂ S') :
    HistLe S S' ∧ S'.pairs = S.pairs := by
  induction h with
  | refl S _ _ => exact ⟨HistLe.refl S, rfl⟩
  | pure _ _ ih => exact ih
  | effHit _ _ ih => exact ih
  | effMiss _ _ ih => exact ⟨(HistLe.putEffect _ _ _ _).trans ih.1, ih.2⟩
  | groupSkip _ _ ih => exact ih
  | groupDone _ hBody _ ih =>
    have hB := hBody.histLe
    exact ⟨hB.1.trans ((HistLe.putOutcome _ _ _).trans ih.1), ih.2.trans hB.2⟩
  | groupEnter _ _ ih => exact ih
  | par hL hR _ ih =>
    have h1 := hL.histLe
    have h2 := hR.histLe
    exact ⟨h1.1.trans (h2.1.trans ih.1), ih.2.trans (h2.2.trans h1.2)⟩

/-! ### 7. Oracle Soundness of Recorded History (`StoreOracleOk`) -/

/-- Specification of deterministic effect arguments and group bodies for a workflow. -/
structure ExecSpec where
  effArgs : Path → SiteId → Option Val
  groups  : Path → Option (Path × Path × StepId × Expr × Env)

/-- A store's recorded effects and group outcomes agree with `Ω` and `RefRun Ω`. -/
structure StoreOracleOk (Ω : Oracle) (spec : ExecSpec) (S : Store) : Prop where
  effects_ok : ∀ p s arg o,
    spec.effArgs p s = some arg →
    S.effects p s = some o →
    o = Ω p s arg
  outcomes_ok : ∀ gp bp rp step body env oG,
    spec.groups gp = some (bp, rp, step, body, env) →
    S.outcomes gp = some oG →
    RefRun Ω bp (.eval body env (rp ++ [.step step]) []) oG

theorem StoreOracleOk.empty (Ω : Oracle) (spec : ExecSpec) :
    StoreOracleOk Ω spec Store.empty where
  effects_ok _ _ _ _ _ h := by simp [Store.empty] at h
  outcomes_ok _ _ _ _ _ _ _ _ h := by simp [Store.empty] at h

end EventHorizon

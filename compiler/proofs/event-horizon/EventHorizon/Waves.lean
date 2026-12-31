-- Copyright (C) 2026 SyncMyOrders Sp. z o.o.
-- SPDX-License-Identifier: AGPL-3.0-or-later

import EventHorizon.Theorems

/-!
# Speculative Parallel Waves (Spike S4)

This module models Runtara's wave-based speculative lookahead execution for
nested parallel forms and proves its Event Horizon soundness properties:

1. **Wave Store (`WaveStore`)**: separates the durable store `S` from
   in-memory wave tickets (`tickets`) and in-memory wave lookahead pairs
   (`wavePairs`), with `W.effective` combining them for the next wave.
2. **Wave Steps (`WaveStep`, `WaveTrace`, `WaveTraceSpec`)**: a branch resumes
   from its effective pair (either its previous wave lookahead pair, its durable
   Event Horizon pair, or its start), steps forward over recorded + ticket
   answers until it pauses at a new lookahead configuration, starts an uncached
   effect (resolving its ticket into `W.tickets` and advancing its lookahead
   pair past the effect), or completes (saving `.ended o`).
3. **Key Theorems**:
   * `waveStep_preserves_waveSound` & `waveTrace_preserves_waveSound` —
     arbitrarily many interleaved wave steps across arbitrarily many concurrent
     branches preserve `WaveSound curBuild B W` (both `W.durable` and
     `W.effective` remain `HorizonSound`, composing linearly via
     `CachedPrefix.trans`).
   * `WaveSound.resolveTicket` & `waveTraceSpec_preserves_invariants` —
     resolving started host tickets preserves `WaveSound` and
     `TicketsOracleOk`.
   * `wave_promote_pair_preserves_durable_sound` — once a branch's consumed
     tickets are committed to `W.durable` (`HistLe W.effective S'`), promoting
     its wave lookahead pair into `S'.pairs` preserves `HorizonSound curBuild B S'`.
   * `WaveSound.crash` — a crash at any point mid-wave drops all in-memory
     wave state (`tickets` and `wavePairs`) while leaving `W.durable`
     horizon-sound and equivalent to `ReplayRun`.
   * `wave_effective_eq_durable_outcome`, `waveCommit_no_duplicate_host_call`,
     and `waveCommit_to_replay_store` — committing resolved wave tickets in
     order (`WaveCommitRun`) never re-calls already-started effects on the host
     while producing the **exact same `Outcome` and final durable `Store`** as
     `ReplayRun` (for arbitrary argument-dependent oracles `Ω`).
-/

namespace EventHorizon

/-! ### 1. Wave Store and Effective Store -/

/-- Runtime state during speculative wave execution:
    * `durable`   — the underlying durable `Store` (`effects`, `outcomes`, durable `pairs`);
    * `tickets`   — answers resolved in memory from calls started in earlier waves
                    (not yet committed to `durable.effects`);
    * `wavePairs` — in-memory lookahead pairs (`<bp>_c`) kept by branches run ahead. -/
structure WaveStore where
  durable   : Store
  tickets   : Path → SiteId → Option Outcome
  wavePairs : Path → Option BranchPair

/-- Fresh wave state initialized from a durable store `S` (no tickets, no wave pairs). -/
def WaveStore.init (S : Store) : WaveStore where
  durable   := S
  tickets   := fun _ _ => none
  wavePairs := fun _ => none

/-- Effective store visible to branches running ahead in waves:
    durable effects take precedence over in-memory tickets, and wave lookahead
    pairs override durable pairs for in-memory wave resumption. -/
def WaveStore.effective (W : WaveStore) : Store where
  effects  := fun p s =>
    match W.durable.effects p s with
    | some o => some o
    | none   => W.tickets p s
  outcomes := W.durable.outcomes
  pairs    := fun bp =>
    match W.wavePairs bp with
    | some p => some p
    | none   => W.durable.pairs bp

/-- Record a resolved ticket answer in memory (write-once). -/
def WaveStore.resolveTicket (W : WaveStore) (p : Path) (s : SiteId) (o : Outcome) : WaveStore where
  durable   := W.durable
  tickets   := fun p' s' =>
    if p' = p ∧ s' = s then
      match W.tickets p' s' with
      | some old => some old
      | none     => some o
    else W.tickets p' s'
  wavePairs := W.wavePairs

/-- Store or overwrite an in-memory wave lookahead pair for branch `bp`. -/
def WaveStore.putWavePair (W : WaveStore) (bp : Path) (pair : BranchPair) : WaveStore where
  durable   := W.durable
  tickets   := W.tickets
  wavePairs := fun bp' => if bp' = bp then some pair else W.wavePairs bp'

/-- Crash mid-wave: all in-memory tickets and wave pairs are lost, leaving only `W.durable`. -/
def WaveStore.crash (W : WaveStore) : Store :=
  W.durable

/-- History monotonicity: `W.durable ≤ W.effective`. -/
theorem WaveStore.durable_histLe_effective (W : WaveStore) :
    HistLe W.durable W.effective where
  effects_mono p s o h := by simp [WaveStore.effective, h]
  outcomes_mono _ _ h := h

/-- Resolving a ticket grows `W.effective` monotonically and leaves `pairs` unchanged. -/
theorem WaveStore.resolveTicket_histLe (W : WaveStore) (p : Path) (s : SiteId) (o : Outcome) :
    HistLe W.effective (W.resolveTicket p s o).effective ∧
    (W.resolveTicket p s o).effective.pairs = W.effective.pairs := by
  refine ⟨⟨?_, fun _ _ h => h⟩, rfl⟩
  intro p' s' o' h
  simp only [WaveStore.effective, WaveStore.resolveTicket] at h ⊢
  cases hD : W.durable.effects p' s' with
  | some old =>
    rw [hD] at h; exact h
  | none =>
    rw [hD] at h
    by_cases heq : p' = p ∧ s' = s
    · rcases heq with ⟨rfl, rfl⟩
      simp only [and_self, ite_true]
      simp only at h
      rw [h]
    · simp only [heq, ite_false]
      exact h

/-- Putting a wave pair does not alter effective history (`effects` / `outcomes`). -/
theorem WaveStore.putWavePair_histLe (W : WaveStore) (bp : Path) (pair : BranchPair) :
    HistLe W.effective (W.putWavePair bp pair).effective where
  effects_mono _ _ _ h := h
  outcomes_mono _ _ h := h

/-- Initial wave store has identical `effective` and `durable` stores. -/
theorem WaveStore.init_effective (S : Store) :
    (WaveStore.init S).effective = S := by
  cases S with | mk eff out pairs =>
  simp only [WaveStore.init, WaveStore.effective, Store.mk.injEq, and_true]
  funext p s; cases eff p s <;> rfl

/-! ### 2. Wave Invariant and Speculative Wave Advance -/

/-- Full wave invariant:
    1. `W.durable` is horizon-sound (so a crash at any moment leaves a sound store).
    2. `W.effective` is horizon-sound (so every in-memory wave lookahead pair is
       valid over `W.durable ∪ W.tickets` and safe for the next wave to resume from). -/
structure WaveSound (curBuild : BuildId) (B : BranchSpecs) (W : WaveStore) : Prop where
  durable_sound   : HorizonSound curBuild B W.durable
  effective_sound : HorizonSound curBuild B W.effective

theorem WaveSound.init {curBuild : BuildId} {B : BranchSpecs} {S : Store}
    (hSound : HorizonSound curBuild B S) :
    WaveSound curBuild B (WaveStore.init S) where
  durable_sound := hSound
  effective_sound := by rw [WaveStore.init_effective]; exact hSound

/-- **Theorem W1a (Ticket Resolution Preserves WaveSound)**:
    Resolving a started host ticket in memory preserves both durable and
    effective `HorizonSound`. -/
theorem WaveSound.resolveTicket {curBuild : BuildId} {B : BranchSpecs} {W : WaveStore}
    (hSound : WaveSound curBuild B W) (p : Path) (s : SiteId) (o : Outcome) :
    WaveSound curBuild B (W.resolveTicket p s o) where
  durable_sound := hSound.durable_sound
  effective_sound :=
    let h := W.resolveTicket_histLe p s o
    hSound.effective_sound.mono h.1 (fun _ _ hp _ => by rwa [← h.2])

/-- **Theorem W3 (Mid-Wave Crash Safety)**:
    Crashing at any point during speculative wave execution drops all in-memory
    tickets and wave pairs, leaving `W.crash = W.durable` horizon-sound. -/
theorem WaveSound.crash {curBuild : BuildId} {B : BranchSpecs} {W : WaveStore}
    (hSound : WaveSound curBuild B W) :
    HorizonSound curBuild B W.crash :=
  hSound.durable_sound

/-- A single branch's speculative wave step from `W` to `W'`:
    The branch starts from its current effective position (`usablePair curBuild W.effective bp`,
    so wave `k + 1` resumes straight at wave `k`'s lookahead pair without re-running
    earlier steps!), advances via `CachedPrefix` / `CachedRun` over `W.effective`
    (consuming durable records and already-resolved tickets), and either:
    * `pause`: stops at `cfg'` (e.g., at an unstarted effect call, or an inner `par`),
      saving `.paused cfg'` as its new wave lookahead pair in `W.wavePairs bp`;
    * `startAndPause`: stops at an uncached effect `(bp ++ rp, site, arg)`, starts
      the call at the host (resolving its ticket into `W.tickets`), and saves
      `.paused (.apply (Ω ...) rp k)` (or `.paused cfg` before the call) in `W.wavePairs bp`;
    * `finish`: runs to completion with `o` over `W.effective`, saving `.ended o`
      in `W.wavePairs bp`. -/
inductive WaveStep (Ω : Oracle) (curBuild : BuildId) :
    WaveStore → Path → Expr → Env → WaveStore → Type where
  /-- Resume from an existing usable paused pair (wave or durable) and advance
      to a further configuration `cfg₂`, keeping `.paused cfg₂` as the new wave pair. -/
  | advancePaused {W : WaveStore} {bp : Path} {e : Expr} {env : Env} {cfg₁ cfg₂ : Cfg} :
      usablePair curBuild W.effective bp = some (.paused cfg₁) →
      CachedPrefix W.effective bp cfg₁ cfg₂ →
      WaveStep Ω curBuild W bp e env (W.putWavePair bp ⟨curBuild, .paused cfg₂⟩)
  /-- Start from `Cfg.start e env` (no usable pair yet) and advance to `cfg₂`,
      keeping `.paused cfg₂` as the branch's wave lookahead pair. -/
  | advanceStart {W : WaveStore} {bp : Path} {e : Expr} {env : Env} {cfg₂ : Cfg} :
      usablePair curBuild W.effective bp = none →
      CachedPrefix W.effective bp (.start e env) cfg₂ →
      WaveStep Ω curBuild W bp e env (W.putWavePair bp ⟨curBuild, .paused cfg₂⟩)
  /-- Resume from an existing usable paused pair, reach an effect call
      `(bp ++ rp, site, arg)` not yet in `W.effective.effects`, start & resolve
      its ticket in memory, and advance the wave pair past that effect. -/
  | startEffectPaused {W : WaveStore} {bp rp : Path} {e : Expr} {env : Env}
                      {cfg₁ : Cfg} {site : SiteId} {arg : Val} {k : Kont} :
      usablePair curBuild W.effective bp = some (.paused cfg₁) →
      CachedPrefix W.effective bp cfg₁ (.apply (.ok arg) rp (.effArg site :: k)) →
      W.effective.effects (bp ++ rp) site = none →
      WaveStep Ω curBuild W bp e env
        ((W.resolveTicket (bp ++ rp) site (Ω (bp ++ rp) site arg)).putWavePair bp
          ⟨curBuild, .paused (.apply (Ω (bp ++ rp) site arg) rp k)⟩)
  /-- Start from `Cfg.start e env`, reach an uncached effect call, start &
      resolve its ticket in memory, and advance the wave pair past it. -/
  | startEffectStart {W : WaveStore} {bp rp : Path} {e : Expr} {env : Env}
                     {site : SiteId} {arg : Val} {k : Kont} :
      usablePair curBuild W.effective bp = none →
      CachedPrefix W.effective bp (.start e env) (.apply (.ok arg) rp (.effArg site :: k)) →
      W.effective.effects (bp ++ rp) site = none →
      WaveStep Ω curBuild W bp e env
        ((W.resolveTicket (bp ++ rp) site (Ω (bp ++ rp) site arg)).putWavePair bp
          ⟨curBuild, .paused (.apply (Ω (bp ++ rp) site arg) rp k)⟩)
  /-- Resume from a paused pair and finish the branch over `W.effective`,
      recording `.ended o` as the branch's wave pair. -/
  | finishPaused {W : WaveStore} {bp : Path} {e : Expr} {env : Env} {cfg₁ : Cfg} {o : Outcome} :
      usablePair curBuild W.effective bp = some (.paused cfg₁) →
      CachedRun W.effective bp cfg₁ o →
      WaveStep Ω curBuild W bp e env (W.putWavePair bp ⟨curBuild, .ended o⟩)
  /-- Run from start to completion over `W.effective`, recording `.ended o`. -/
  | finishStart {W : WaveStore} {bp : Path} {e : Expr} {env : Env} {o : Outcome} :
      usablePair curBuild W.effective bp = none →
      CachedRun W.effective bp (.start e env) o →
      WaveStep Ω curBuild W bp e env (W.putWavePair bp ⟨curBuild, .ended o⟩)

/-- Helper: prepending a `CachedPrefix` to a `CachedRun` yields a `CachedRun`
    (provided `cfg₁ →* cfg₂` entered no open groups — wait: `CachedRun` terminates
    with `kont = []` and never pops `groupEnd`, so `cfg₂.kont` has no open groups,
    hence neither does any step along `CachedPrefix`!). -/
theorem CachedRun.noOpenGroups {S : Store} {bp : Path} {cfg : Cfg} {o : Outcome}
    (h : CachedRun S bp cfg o) :
    openGroupPaths bp cfg.kont = [] := by
  induction h with
  | done _ _ _ => rfl
  | pure hp _ ih => rwa [← pureStep_preserves_openGroups hp]
  | effHit _ _ ih => exact ih
  | groupSkip _ _ ih => exact ih
  | par _ _ _ _ _ ihK => exact ihK

/-- Composing a `CachedPrefix` with a `CachedRun` yields a full `CachedRun` from `cfg₁`. -/
def CachedPrefix.composeCachedRun {S : Store} {bp : Path} {cfg₁ cfg₂ : Cfg} {o : Outcome}
    (hPfx : CachedPrefix S bp cfg₁ cfg₂)
    (hRun : CachedRun S bp cfg₂ o) :
    CachedRun S bp cfg₁ o :=
  match hPfx with
  | .refl _ _ => hRun
  | .pure hp rest => .pure hp (rest.composeCachedRun hRun)
  | .effHit hHit rest => .effHit hHit (rest.composeCachedRun hRun)
  | .groupSkip hSkip rest => .groupSkip hSkip (rest.composeCachedRun hRun)
  | @CachedPrefix.groupEnter _ _ rp step _ _ _ _ _ hRest =>
    -- Impossible: `groupEnter` puts `groupPath bp rp step` in `openGroupPaths bp cfg₂.kont`,
    -- contradicting `hRun.noOpenGroups`!
    False.elim (by
      have hMem : groupPath bp rp step ∈ openGroupPaths bp cfg₂.kont :=
        hRest.openGroups_subset _ List.mem_cons_self
      rw [hRun.noOpenGroups] at hMem
      cases hMem)
  | .par hL hR rest => .par hL hR (rest.composeCachedRun hRun)

/-- Helper: putting a valid wave pair preserves `HorizonSound` over `W.effective`. -/
theorem WaveSound.putWavePair {curBuild : BuildId} {B : BranchSpecs} {W : WaveStore}
    {bp : Path} {pair : BranchPair}
    (hSound : WaveSound curBuild B W)
    (hNew : pair.build = curBuild → ∀ e env, B bp = some (e, env) →
      PairValid W.effective bp e env pair.state) :
    WaveSound curBuild B (W.putWavePair bp pair) where
  durable_sound := hSound.durable_sound
  effective_sound := by
    intro bp' e env pair' hB hP hBuild
    simp only [WaveStore.effective, WaveStore.putWavePair] at hP
    by_cases heq : bp' = bp
    · subst heq
      simp only [ite_true, Option.some.injEq] at hP
      subst hP
      exact (hNew hBuild e env hB).mono (W.putWavePair_histLe bp' pair)
    · simp only [heq, ite_false] at hP
      have hOld : W.effective.pairs bp' = some pair' := by
        simpa [WaveStore.effective] using hP
      exact (hSound.effective_sound bp' e env pair' hB hOld hBuild).mono (W.putWavePair_histLe bp pair)

/-- Helper: resolving an effect that was `none` in `W.effective.effects` makes it
    `some o` in `(W.resolveTicket p s o).effective.effects`. -/
theorem WaveStore.resolveTicket_effective_self {W : WaveStore} {p : Path} {s : SiteId} {o : Outcome}
    (hNone : W.effective.effects p s = none) :
    (W.resolveTicket p s o).effective.effects p s = some o := by
  simp only [WaveStore.effective] at hNone
  cases hD : W.durable.effects p s with
  | some _ => rw [hD] at hNone; contradiction
  | none =>
    rw [hD] at hNone
    simp [WaveStore.effective, WaveStore.resolveTicket, hD, hNone]

/-- **Theorem W1 (Speculative Wave Advance Preserves WaveSound — Spike S4)**:
    Any single wave step on any branch `bp` (at any depth of nested `par` forms)
    preserves `WaveSound curBuild B`:
    * `W'.durable` remains horizon-sound (crash-safe at every instant), and
    * `W'.effective` remains horizon-sound (the next wave resumes directly from
      the new lookahead pair without re-executing prior steps). -/
theorem waveStep_preserves_waveSound {Ω : Oracle} {curBuild : BuildId} {B : BranchSpecs}
    {W W' : WaveStore} {bp : Path} {e : Expr} {env : Env}
    (hSound : WaveSound curBuild B W)
    (hB : B bp = some (e, env))
    (hStep : WaveStep Ω curBuild W bp e env W') :
    WaveSound curBuild B W' := by
  match hStep with
  | .advancePaused hUse hPfx₂ =>
    apply hSound.putWavePair
    intro _ e' env' hB'
    rw [hB] at hB'; cases hB'
    have ⟨hValid, hNotStale₁⟩ := usablePair_valid hSound.effective_sound hB hUse
    rcases hValid hNotStale₁ with ⟨hPfx₁⟩
    intro _
    exact ⟨hPfx₁.trans hPfx₂⟩
  | .advanceStart _ hPfx₂ =>
    apply hSound.putWavePair
    intro _ e' env' hB'
    rw [hB] at hB'; cases hB'
    intro _
    exact ⟨hPfx₂⟩
  | .startEffectPaused (rp := rp) (site := site) (arg := arg) (k := k) hUse hPfx₂ hNone =>
    have hW1 : WaveSound curBuild B
        (W.resolveTicket (bp ++ rp) site (Ω (bp ++ rp) site arg)) :=
      hSound.resolveTicket _ _ _
    apply hW1.putWavePair
    intro _ e' env' hB'
    rw [hB] at hB'; cases hB'
    have ⟨hValid, hNotStale₁⟩ := usablePair_valid hSound.effective_sound hB hUse
    rcases hValid hNotStale₁ with ⟨hPfx₁⟩
    have hComb := hPfx₁.trans hPfx₂
    intro hNotStale₂
    have hLe := (W.resolveTicket_histLe (bp ++ rp) site (Ω (bp ++ rp) site arg)).1
    have hNotStaleBefore :
        isStale (W.resolveTicket (bp ++ rp) site (Ω (bp ++ rp) site arg)).effective bp
          (.paused (.apply (.ok arg) rp (.effArg site :: k))) = false := by
      simpa [isStale, Cfg.kont, openGroupPaths] using hNotStale₂
    have hComb' := hComb.mono hLe hNotStaleBefore
    have hHit := W.resolveTicket_effective_self (o := Ω (bp ++ rp) site arg) hNone
    exact ⟨hComb'.trans (CachedPrefix.effHit hHit (CachedPrefix.refl bp _))⟩
  | .startEffectStart (rp := rp) (site := site) (arg := arg) (k := k) _ hPfx₂ hNone =>
    have hW1 : WaveSound curBuild B
        (W.resolveTicket (bp ++ rp) site (Ω (bp ++ rp) site arg)) :=
      hSound.resolveTicket _ _ _
    apply hW1.putWavePair
    intro _ e' env' hB'
    rw [hB] at hB'; cases hB'
    intro hNotStale₂
    have hLe := (W.resolveTicket_histLe (bp ++ rp) site (Ω (bp ++ rp) site arg)).1
    have hNotStaleBefore :
        isStale (W.resolveTicket (bp ++ rp) site (Ω (bp ++ rp) site arg)).effective bp
          (.paused (.apply (.ok arg) rp (.effArg site :: k))) = false := by
      simpa [isStale, Cfg.kont, openGroupPaths] using hNotStale₂
    have hPfx' := hPfx₂.mono hLe hNotStaleBefore
    have hHit := W.resolveTicket_effective_self (o := Ω (bp ++ rp) site arg) hNone
    exact ⟨hPfx'.trans (CachedPrefix.effHit hHit (CachedPrefix.refl bp _))⟩
  | .finishPaused hUse hRun₂ =>
    apply hSound.putWavePair
    intro _ e' env' hB'
    rw [hB] at hB'; cases hB'
    have ⟨hValid, hNotStale₁⟩ := usablePair_valid hSound.effective_sound hB hUse
    rcases hValid hNotStale₁ with ⟨hPfx₁⟩
    exact ⟨hPfx₁.composeCachedRun hRun₂⟩
  | .finishStart _ hRun₂ =>
    apply hSound.putWavePair
    intro _ e' env' hB'
    rw [hB] at hB'; cases hB'
    exact ⟨hRun₂⟩

/-- Multi-wave execution: an arbitrary sequence of interleaved `WaveStep`s across
    any registered branches (including nested `par` children at any depth). -/
inductive WaveTrace (Ω : Oracle) (curBuild : BuildId) (B : BranchSpecs) :
    WaveStore → WaveStore → Prop where
  | refl (W : WaveStore) : WaveTrace Ω curBuild B W W
  | step {W W₁ W₂ : WaveStore} {bp : Path} {e : Expr} {env : Env} :
      B bp = some (e, env) →
      WaveStep Ω curBuild W bp e env W₁ →
      WaveTrace Ω curBuild B W₁ W₂ →
      WaveTrace Ω curBuild B W W₂

/-- **Theorem W1b (Arbitrary Multi-Wave Interleaving Preserves WaveSound)**:
    Running arbitrarily many speculative waves across arbitrarily many concurrent
    branches preserves `WaveSound` at every step. -/
theorem waveTrace_preserves_waveSound {Ω : Oracle} {curBuild : BuildId} {B : BranchSpecs}
    {W W' : WaveStore}
    (hSound : WaveSound curBuild B W)
    (hTr : WaveTrace Ω curBuild B W W') :
    WaveSound curBuild B W' := by
  induction hTr with
  | refl => exact hSound
  | step hB hStep _ ih =>
    exact ih (waveStep_preserves_waveSound hSound hB hStep)

/-! ### 3. Promoting Wave Lookahead Pairs to Durable Event Horizon Pairs -/

/-- **Theorem W2 (Wave Lookahead Pair Promotion Preserves Durable `HorizonSound`)**:
    Once the durable store `S'` has recorded every effect and outcome visible in
    `W.effective` (`HistLe W.effective S'`, i.e., record-before-pair holds for
    the wave's consumed tickets), promoting ANY wave lookahead pair `W.wavePairs bp`
    into `S'.pairs bp` **preserves `HorizonSound curBuild B`**!

    Conversely, before those tickets are recorded in `S'`, wave pairs stay in
    `W.wavePairs` so a crash leaves `W.durable` clean (`WaveSound.crash`). -/
theorem wave_promote_pair_preserves_durable_sound {curBuild : BuildId} {B : BranchSpecs}
    {W : WaveStore} {S' : Store} {bp : Path} {pair : BranchPair}
    (hWave : WaveSound curBuild B W)
    (hDur : HorizonSound curBuild B S')
    (hCommitted : HistLe W.effective S')
    (hWP : W.wavePairs bp = some pair) :
    HorizonSound curBuild B (S'.putPair bp pair) := by
  apply hDur.putPair
  intro hBuild e env hB
  have hEffPair : W.effective.pairs bp = some pair := by
    simp [WaveStore.effective, hWP]
  exact (hWave.effective_sound bp e env pair hB hEffPair hBuild).mono hCommitted

/-! ### 4. Ordered Commit Over Wave Tickets = Exact Replay Equivalence -/

/-- Tickets resolved in memory agree with `Ω` at the workflow's deterministic arguments. -/
def TicketsOracleOk (Ω : Oracle) (spec : ExecSpec) (W : WaveStore) : Prop :=
  ∀ p s arg o, spec.effArgs p s = some arg → W.tickets p s = some o → o = Ω p s arg

theorem TicketsOracleOk.init (Ω : Oracle) (spec : ExecSpec) (S : Store) :
    TicketsOracleOk Ω spec (WaveStore.init S) := by
  intro _ _ _ _ _ h; simp [WaveStore.init] at h

theorem TicketsOracleOk.resolveTicket {Ω : Oracle} {spec : ExecSpec} {W : WaveStore}
    {p : Path} {s : SiteId} {arg : Val}
    (hOk : TicketsOracleOk Ω spec W)
    (hArg : spec.effArgs p s = some arg) :
    TicketsOracleOk Ω spec (W.resolveTicket p s (Ω p s arg)) := by
  intro p' s' arg' o' hArg' hT
  simp only [WaveStore.resolveTicket] at hT
  by_cases heq : p' = p ∧ s' = s
  · rcases heq with ⟨rfl, rfl⟩
    simp only [and_self, ite_true] at hT
    cases hOld : W.tickets p' s' with
    | some old =>
      rw [hOld] at hT; cases hT
      exact hOk p' s' arg' o' hArg' hOld
    | none =>
      rw [hOld] at hT; cases hT
      rw [hArg] at hArg'; cases hArg'
      rfl
  · simp only [heq, ite_false] at hT
    exact hOk p' s' arg' o' hArg' hT

theorem TicketsOracleOk.putWavePair {Ω : Oracle} {spec : ExecSpec} {W : WaveStore}
    (hOk : TicketsOracleOk Ω spec W) (bp : Path) (pair : BranchPair) :
    TicketsOracleOk Ω spec (W.putWavePair bp pair) :=
  hOk

/-- Specification discipline for a `WaveStep`: whenever the step starts an
    uncached effect `(bp ++ rp, site, arg)`, its argument agrees with the
    workflow's deterministic `spec.effArgs`. -/
def WaveStepMatchesSpec {Ω : Oracle} {curBuild : BuildId} {W W' : WaveStore}
    {bp : Path} {e : Expr} {env : Env} (spec : ExecSpec) :
    WaveStep Ω curBuild W bp e env W' → Prop
  | .advancePaused _ _ => True
  | .advanceStart _ _ => True
  | .startEffectPaused (rp := rp) (site := site) (arg := arg) _ _ _ =>
      spec.effArgs (bp ++ rp) site = some arg
  | .startEffectStart (rp := rp) (site := site) (arg := arg) _ _ _ =>
      spec.effArgs (bp ++ rp) site = some arg
  | .finishPaused _ _ => True
  | .finishStart _ _ => True

/-- Every spec-consistent `WaveStep` preserves `TicketsOracleOk`. -/
theorem waveStep_preserves_ticketsOracleOk {Ω : Oracle} {curBuild : BuildId}
    {spec : ExecSpec} {W W' : WaveStore} {bp : Path} {e : Expr} {env : Env}
    (hOk : TicketsOracleOk Ω spec W)
    (hStep : WaveStep Ω curBuild W bp e env W')
    (hSpec : WaveStepMatchesSpec spec hStep) :
    TicketsOracleOk Ω spec W' := by
  cases hStep with
  | advancePaused _ _ => exact hOk.putWavePair _ _
  | advanceStart _ _ => exact hOk.putWavePair _ _
  | startEffectPaused _ _ _ => exact (hOk.resolveTicket hSpec).putWavePair _ _
  | startEffectStart _ _ _ => exact (hOk.resolveTicket hSpec).putWavePair _ _
  | finishPaused _ _ => exact hOk.putWavePair _ _
  | finishStart _ _ => exact hOk.putWavePair _ _

/-- Spec-consistent multi-wave trace: every effect started in any wave agrees
    with `spec.effArgs`. -/
inductive WaveTraceSpec (Ω : Oracle) (curBuild : BuildId) (B : BranchSpecs) (spec : ExecSpec) :
    WaveStore → WaveStore → Prop where
  | refl (W : WaveStore) : WaveTraceSpec Ω curBuild B spec W W
  | step {W W₁ W₂ : WaveStore} {bp : Path} {e : Expr} {env : Env}
      (hB : B bp = some (e, env))
      (hStep : WaveStep Ω curBuild W bp e env W₁) :
      WaveStepMatchesSpec spec hStep →
      WaveTraceSpec Ω curBuild B spec W₁ W₂ →
      WaveTraceSpec Ω curBuild B spec W W₂

/-- **Theorem W1c (Spec-Consistent Multi-Wave Traces Preserve Both `WaveSound` and `TicketsOracleOk`)**:
    Starting from `WaveStore.init S`, any sequence of spec-consistent wave steps
    keeps `WaveSound` AND `TicketsOracleOk` invariant. -/
theorem waveTraceSpec_preserves_invariants {Ω : Oracle} {curBuild : BuildId}
    {B : BranchSpecs} {spec : ExecSpec} {W W' : WaveStore}
    (hSound : WaveSound curBuild B W)
    (hOk : TicketsOracleOk Ω spec W)
    (hTr : WaveTraceSpec Ω curBuild B spec W W') :
    WaveSound curBuild B W' ∧ TicketsOracleOk Ω spec W' := by
  induction hTr with
  | refl => exact ⟨hSound, hOk⟩
  | step hB hStep hSpec _ ih =>
    exact ih (waveStep_preserves_waveSound hSound hB hStep)
      (waveStep_preserves_ticketsOracleOk hOk hStep hSpec)

/-- Effective store is oracle-consistent whenever both `W.durable` and `W.tickets` are. -/
theorem WaveStore.effective_oracleOk {Ω : Oracle} {spec : ExecSpec} {W : WaveStore}
    (hDur : StoreOracleOk Ω spec W.durable)
    (hTick : TicketsOracleOk Ω spec W) :
    StoreOracleOk Ω spec W.effective where
  effects_ok p s arg o hArg hEff := by
    simp only [WaveStore.effective] at hEff
    cases hD : W.durable.effects p s with
    | some old =>
      rw [hD] at hEff; cases hEff
      exact hDur.effects_ok p s arg o hArg hD
    | none =>
      rw [hD] at hEff
      exact hTick p s arg o hArg hEff
  outcomes_ok := hDur.outcomes_ok

/-- **Theorem W4 (Wave-Assisted Effective Run ≡ Durable Replay Outcome)**:
    If wave tickets agree with `Ω` (which every `startEffectPaused` /
    `startEffectStart` step preserves via `TicketsOracleOk.resolveTicket`), then
    running `HorizonRun` over `W.effective` produces the **exact same `Outcome`**
    as running `ReplayRun` over `W.durable` — while skipping every effect already
    answered by `W.tickets` (zero duplicate host calls for effects started in waves). -/
theorem wave_effective_eq_durable_outcome {Ω : Oracle} {curBuild : BuildId}
    {B : BranchSpecs} {spec : ExecSpec} {W : WaveStore} {S' S_dur' : Store}
    {bp : Path} {e : Expr} {env : Env} {o₁ o₂ : Outcome} {tr₁ tr₂ : Trace}
    (hWave : WaveSound curBuild B W)
    (hOkDur : StoreOracleOk Ω spec W.durable)
    (hTickOk : TicketsOracleOk Ω spec W)
    (hHorEff : HorizonRun Ω curBuild W.effective bp e env o₁ tr₁ S')
    (hCovEff : CoversHorizon B hHorEff)
    (hSpecEff : ∀ n (hN : ReplayRunN Ω n W.effective bp (.start e env) o₁ tr₁ S'),
      ReplayMatchesSpecFull spec hN)
    (hRepDur : ReplayRun Ω W.durable bp (.start e env) o₂ tr₂ S_dur')
    (hSpecDur : ∀ n (hN : ReplayRunN Ω n W.durable bp (.start e env) o₂ tr₂ S_dur'),
      ReplayMatchesSpecFull spec hN) :
    o₁ = o₂ := by
  have hOkEff := W.effective_oracleOk hOkDur hTickOk
  have hRef₁ := (horizon_to_ref hWave.effective_sound hOkEff hHorEff hCovEff hSpecEff).1
  rcases hRepDur.toN with ⟨n, ⟨hNDur⟩⟩
  have hNo : NoOpenGroups (.start e env) := rfl
  have hRef₂ := (replayN_to_ref hOkDur hNo hNDur (hSpecDur n hNDur)).1
  exact RefRun.det hRef₁ hRef₂

/-- Ordered commit of a branch against resolved wave tickets `tickets`:
    mirrors `ReplayRun` on `S`, except when `S.effects p s = none` and
    `tickets p s = some oE`, it commits `oE` into `S.effects` WITHOUT issuing
    a duplicate external `CallEvent` to the host! -/
inductive WaveCommitRun (Ω : Oracle) (tickets : Path → SiteId → Option Outcome) :
    Store → Path → Cfg → Outcome → Trace → Store → Type where
  | done (S : Store) (bp rp : Path) (o : Outcome) :
      WaveCommitRun Ω tickets S bp (.apply o rp []) o [] S
  | pure {S S' : Store} {bp : Path} {cfg cfg' : Cfg} {o : Outcome} {tr : Trace} :
      pureStep cfg = some cfg' →
      WaveCommitRun Ω tickets S bp cfg' o tr S' →
      WaveCommitRun Ω tickets S bp cfg o tr S'
  | effHit {S S' : Store} {bp rp : Path} {site : SiteId} {arg : Val} {k : Kont}
           {oE o : Outcome} {tr : Trace} :
      S.effects (bp ++ rp) site = some oE →
      WaveCommitRun Ω tickets S bp (.apply oE rp k) o tr S' →
      WaveCommitRun Ω tickets S bp (.apply (.ok arg) rp (.effArg site :: k)) o tr S'
  | effTicketCommit {S S' : Store} {bp rp : Path} {site : SiteId} {arg : Val} {k : Kont}
                    {oE o : Outcome} {tr : Trace} :
      S.effects (bp ++ rp) site = none →
      tickets (bp ++ rp) site = some oE →
      WaveCommitRun Ω tickets (S.putEffect (bp ++ rp) site oE)
        bp (.apply oE rp k) o tr S' →
      WaveCommitRun Ω tickets S bp (.apply (.ok arg) rp (.effArg site :: k)) o tr S'
  | effMiss {S S' : Store} {bp rp : Path} {site : SiteId} {arg : Val} {k : Kont}
            {o : Outcome} {tr : Trace} :
      S.effects (bp ++ rp) site = none →
      tickets (bp ++ rp) site = none →
      WaveCommitRun Ω tickets (S.putEffect (bp ++ rp) site (Ω (bp ++ rp) site arg))
        bp (.apply (Ω (bp ++ rp) site arg) rp k) o tr S' →
      WaveCommitRun Ω tickets S bp (.apply (.ok arg) rp (.effArg site :: k)) o
        (⟨bp ++ rp, site, arg⟩ :: tr) S'
  | groupSkip {S S' : Store} {bp rp : Path} {step : StepId} {body : Expr} {env : Env}
              {k : Kont} {oG o : Outcome} {tr : Trace} :
      S.outcomes (groupPath bp rp step) = some oG →
      WaveCommitRun Ω tickets S bp (.apply oG rp k) o tr S' →
      WaveCommitRun Ω tickets S bp (.eval (.group step body) env rp k) o tr S'
  | groupEnter {S S' : Store} {bp rp : Path} {step : StepId} {body : Expr} {env : Env}
               {k : Kont} {o : Outcome} {tr : Trace} :
      S.outcomes (groupPath bp rp step) = none →
      WaveCommitRun Ω tickets S bp
        (.eval body env (rp ++ [.step step]) (.groupEnd step rp :: k)) o tr S' →
      WaveCommitRun Ω tickets S bp (.eval (.group step body) env rp k) o tr S'
  | groupExit {S S' : Store} {bp rp outerRp : Path} {step : StepId}
              {oG o : Outcome} {k : Kont} {tr : Trace} :
      WaveCommitRun Ω tickets (S.putOutcome (groupPath bp outerRp step) oG)
        bp (.apply oG outerRp k) o tr S' →
      WaveCommitRun Ω tickets S bp (.apply oG rp (.groupEnd step outerRp :: k)) o tr S'
  | par {S S₁ S₂ S₃ : Store} {bp rp : Path} {step : StepId} {left right : Expr}
        {env : Env} {k : Kont} {oL oR o : Outcome} {trL trR trK : Trace} :
      WaveCommitRun Ω tickets S (branchPath bp rp step 0) (.start left env) oL trL S₁ →
      WaveCommitRun Ω tickets S₁ (branchPath bp rp step 1) (.start right env) oR trR S₂ →
      WaveCommitRun Ω tickets S₂ bp (.apply (combinePar oL oR) rp k) o trK S₃ →
      WaveCommitRun Ω tickets S bp (.eval (.par step left right) env rp k) o
        (trL ++ trR ++ trK) S₃

/-- **Theorem W5a (No Duplicate Host Calls in Ordered Commit)**:
    Any effect already resolved in `tickets` never appears in the external host
    call trace `tr` of `WaveCommitRun`. -/
theorem waveCommit_no_duplicate_host_call {Ω : Oracle}
    {tickets : Path → SiteId → Option Outcome}
    {S S' : Store} {bp : Path} {cfg : Cfg} {o : Outcome} {tr : Trace}
    (hCommit : WaveCommitRun Ω tickets S bp cfg o tr S') :
    ∀ ev ∈ tr, tickets ev.path ev.site = none := by
  induction hCommit with
  | done => intro _ hm; cases hm
  | pure _ _ ih => exact ih
  | effHit _ _ ih => exact ih
  | effTicketCommit _ _ _ ih => exact ih
  | effMiss _ hTNone _ ih =>
    intro ev hm
    simp only [List.mem_cons] at hm
    rcases hm with rfl | hTail
    · exact hTNone
    · exact ih ev hTail
  | groupSkip _ _ ih => exact ih
  | groupEnter _ _ ih => exact ih
  | groupExit _ ih => exact ih
  | par _ _ _ ihL ihR ihK =>
    intro ev hm
    simp only [List.mem_append] at hm
    rcases hm with (hL | hR) | hK
    · exact ihL ev hL
    · exact ihR ev hR
    · exact ihK ev hK

/-- Monotonicity of durable history across `WaveCommitRun`. -/
theorem WaveCommitRun.histLe {Ω : Oracle} {tickets : Path → SiteId → Option Outcome}
    {S S' : Store} {bp : Path} {cfg : Cfg} {o : Outcome} {tr : Trace}
    (h : WaveCommitRun Ω tickets S bp cfg o tr S') :
    HistLe S S' := by
  induction h with
  | done => exact HistLe.refl _
  | pure _ _ ih => exact ih
  | effHit _ _ ih => exact ih
  | effTicketCommit _ _ _ ih => exact (HistLe.putEffect _ _ _ _).trans ih
  | effMiss _ _ _ ih => exact (HistLe.putEffect _ _ _ _).trans ih
  | groupSkip _ _ ih => exact ih
  | groupEnter _ _ ih => exact ih
  | groupExit _ ih => exact (HistLe.putOutcome _ _ _).trans ih
  | par _ _ _ ihL ihR ihK => exact (ihL.trans ihR).trans ihK

/-- Spec consistency for `WaveCommitRun`: every ticket committed at `(bp ++ rp, site)`
    with runtime argument `arg` matches the workflow's deterministic `spec.effArgs`. -/
def WaveCommitMatchesSpec (spec : ExecSpec) :
    WaveCommitRun Ω tickets S bp cfg o tr S' → Prop
  | .done _ _ _ _ => True
  | .pure _ rest => WaveCommitMatchesSpec spec rest
  | .effHit _ rest => WaveCommitMatchesSpec spec rest
  | .effTicketCommit (bp := bp) (rp := rp) (site := site) (arg := arg) _ _ rest =>
      spec.effArgs (bp ++ rp) site = some arg ∧ WaveCommitMatchesSpec spec rest
  | .effMiss _ _ rest => WaveCommitMatchesSpec spec rest
  | .groupSkip _ rest => WaveCommitMatchesSpec spec rest
  | .groupEnter _ rest => WaveCommitMatchesSpec spec rest
  | .groupExit rest => WaveCommitMatchesSpec spec rest
  | .par hL hR hK =>
      WaveCommitMatchesSpec spec hL ∧ WaveCommitMatchesSpec spec hR ∧
      WaveCommitMatchesSpec spec hK

/-- **Theorem W5b (Ordered Commit Produces Exact Replay Outcome & Final Durable Store)**:
    Whenever `W.tickets` agrees with `Ω` on `spec.effArgs` (`TicketsOracleOk Ω spec W`,
    which is preserved across arbitrary multi-wave traces by
    `waveTraceSpec_preserves_invariants`), any spec-consistent `WaveCommitRun`
    computes the **exact same `Outcome` and final durable `Store` `S'`** as
    `ReplayRun` — for arbitrary argument-dependent oracles `Ω` — while omitting
    already-started wave tickets from the external host call trace `tr`. -/
theorem waveCommit_to_replay_store {Ω : Oracle} {spec : ExecSpec} {W : WaveStore}
    {S S' : Store} {bp : Path} {cfg : Cfg} {o : Outcome} {tr : Trace}
    (hCommit : WaveCommitRun Ω W.tickets S bp cfg o tr S')
    (hTickOk : TicketsOracleOk Ω spec W)
    (hSpec : WaveCommitMatchesSpec spec hCommit) :
    ∃ trFull, Nonempty (ReplayRun Ω S bp cfg o trFull S') := by
  induction hCommit with
  | done S bp rp o => exact ⟨[], ⟨ReplayRun.done S bp rp o⟩⟩
  | pure hp _ ih =>
    rcases ih hSpec with ⟨trF, ⟨hR⟩⟩
    exact ⟨trF, ⟨ReplayRun.pure hp hR⟩⟩
  | effHit hHit _ ih =>
    rcases ih hSpec with ⟨trF, ⟨hR⟩⟩
    exact ⟨trF, ⟨ReplayRun.effHit hHit hR⟩⟩
  | @effTicketCommit S₀ _ bp₀ rp₀ site₀ arg₀ k₀ oE₀ _ _ hNone hTick _ ih =>
    rcases ih hSpec.2 with ⟨trF, ⟨hR⟩⟩
    have hEq : oE₀ = Ω (bp₀ ++ rp₀) site₀ arg₀ :=
      hTickOk (bp₀ ++ rp₀) site₀ arg₀ oE₀ hSpec.1 hTick
    subst hEq
    exact ⟨⟨bp₀ ++ rp₀, site₀, arg₀⟩ :: trF, ⟨ReplayRun.effMiss hNone hR⟩⟩
  | effMiss hNone _ _ ih =>
    rcases ih hSpec with ⟨trF, ⟨hR⟩⟩
    exact ⟨_ :: trF, ⟨ReplayRun.effMiss hNone hR⟩⟩
  | groupSkip hSkip _ ih =>
    rcases ih hSpec with ⟨trF, ⟨hR⟩⟩
    exact ⟨trF, ⟨ReplayRun.groupSkip hSkip hR⟩⟩
  | groupEnter hNone _ ih =>
    rcases ih hSpec with ⟨trF, ⟨hR⟩⟩
    exact ⟨trF, ⟨ReplayRun.groupEnter hNone hR⟩⟩
  | groupExit _ ih =>
    rcases ih hSpec with ⟨trF, ⟨hR⟩⟩
    exact ⟨trF, ⟨ReplayRun.groupExit hR⟩⟩
  | par _ _ _ ihL ihR ihK =>
    rcases ihL hSpec.1 with ⟨trL, ⟨hRL⟩⟩
    rcases ihR hSpec.2.1 with ⟨trR, ⟨hRR⟩⟩
    rcases ihK hSpec.2.2 with ⟨trK, ⟨hRK⟩⟩
    exact ⟨trL ++ trR ++ trK, ⟨ReplayRun.par hRL hRR hRK⟩⟩

/-- **Theorem W6 (Bounded Wave Window / Early Wave Exit Soundness — Spike S7)**:
    Terminating speculative waves after ANY finite prefix `WaveTraceSpec` (e.g.,
    as soon as `≤ 1` active branch remains, or after a bounded ticket window to
    prevent unbounded `runtime.tickets` / `runtime.entered` memory growth) and
    handing off to ordered commit (`WaveCommitRun`) preserves:
    1. `WaveSound curBuild B W'` (durable crash safety + effective soundness),
    2. `TicketsOracleOk Ω spec W'`,
    3. Zero duplicate external host calls for every ticket started in the wave
       window (`∀ ev ∈ tr, W'.tickets ev.path ev.site = none`),
    4. Exact `Outcome` and final durable `Store` `S'` equivalence with `ReplayRun`. -/
theorem wave_early_stop_sound {Ω : Oracle} {curBuild : BuildId} {B : BranchSpecs}
    {spec : ExecSpec} {S S' : Store} {W' : WaveStore}
    {bp : Path} {cfg : Cfg} {o : Outcome} {tr : Trace}
    (hDurSound : HorizonSound curBuild B S)
    (hTr : WaveTraceSpec Ω curBuild B spec (WaveStore.init S) W')
    (hCommit : WaveCommitRun Ω W'.tickets W'.durable bp cfg o tr S')
    (hSpec : WaveCommitMatchesSpec spec hCommit) :
    WaveSound curBuild B W' ∧
    TicketsOracleOk Ω spec W' ∧
    (∀ ev ∈ tr, W'.tickets ev.path ev.site = none) ∧
    (∃ trFull, Nonempty (ReplayRun Ω W'.durable bp cfg o trFull S')) := by
  have ⟨hWave, hTick⟩ :=
    waveTraceSpec_preserves_invariants (WaveSound.init hDurSound)
      (TicketsOracleOk.init Ω spec S) hTr
  exact ⟨hWave, hTick,
         waveCommit_no_duplicate_host_call hCommit,
         waveCommit_to_replay_store hCommit hTick hSpec⟩

end EventHorizon

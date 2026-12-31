-- Copyright (C) 2026 SyncMyOrders Sp. z o.o.
-- SPDX-License-Identifier: AGPL-3.0-or-later

import EventHorizon.Machine

/-!
# Durable Store, Event Horizon Pairs, Staleness, and Monotonicity

A `Store` holds three tables:
* `effects p s` — write-once recorded outcome of effect site `s` at path `p` (`<p>_e<s>`);
* `outcomes p`  — write-once recorded outcome of a completed step group at path `p` (`<p>`);
* `pairs bp`    — optional, overwritable Event Horizon pair for branch `bp` (`<bp>_c`).

A pair is *stale* when any step group currently open around its paused
configuration has a recorded outcome in `S.outcomes`.
-/

namespace EventHorizon

/-- State stored inside a branch's Event Horizon pair. -/
inductive PairState where
  | ended  (o : Outcome)
  | paused (cfg : Cfg)
  deriving DecidableEq, Repr

/-- An Event Horizon pair, pinned to the build that produced it. -/
structure BranchPair where
  build : BuildId
  state : PairState
  deriving DecidableEq, Repr

/-- Durable key-value store backing a workflow run. -/
structure Store where
  effects  : Path → SiteId → Option Outcome
  outcomes : Path → Option Outcome
  pairs    : Path → Option BranchPair

def Store.empty : Store where
  effects  := fun _ _ => none
  outcomes := fun _ => none
  pairs    := fun _ => none

/-- Write-once recording of an effect outcome (existing records are immutable). -/
def Store.putEffect (S : Store) (p : Path) (s : SiteId) (o : Outcome) : Store where
  effects  := fun p' s' =>
    if p' = p ∧ s' = s then
      match S.effects p' s' with
      | some old => some old
      | none     => some o
    else S.effects p' s'
  outcomes := S.outcomes
  pairs    := S.pairs

/-- Write-once recording of a completed group's outcome (existing records are immutable). -/
def Store.putOutcome (S : Store) (p : Path) (o : Outcome) : Store where
  effects  := S.effects
  outcomes := fun p' =>
    if p' = p then
      match S.outcomes p' with
      | some old => some old
      | none     => some o
    else S.outcomes p'
  pairs    := S.pairs

/-- Overwrite or insert a branch's Event Horizon pair (`<bp>_c`). -/
def Store.putPair (S : Store) (bp : Path) (pair : BranchPair) : Store where
  effects  := S.effects
  outcomes := S.outcomes
  pairs    := fun bp' => if bp' = bp then some pair else S.pairs bp'

/-- Drop a branch's Event Horizon pair (models eviction or crash before pair write). -/
def Store.dropPair (S : Store) (bp : Path) : Store where
  effects  := S.effects
  outcomes := S.outcomes
  pairs    := fun bp' => if bp' = bp then none else S.pairs bp'

/-- Prune an effect record from the store (models GC behind the horizon). -/
def Store.pruneEffect (S : Store) (p : Path) (s : SiteId) : Store where
  effects  := fun p' s' => if p' = p ∧ s' = s then none else S.effects p' s'
  outcomes := S.outcomes
  pairs    := S.pairs

/-- Prune a group outcome record from the store (models GC behind the horizon). -/
def Store.pruneOutcome (S : Store) (p : Path) : Store where
  effects  := S.effects
  outcomes := fun p' => if p' = p then none else S.outcomes p'
  pairs    := S.pairs

/-- A pair is stale iff some durable step group currently open around its
    paused configuration has already recorded its outcome in `S`. -/
def isStale (S : Store) (bp : Path) : PairState → Bool
  | .ended _    => false
  | .paused cfg => (openGroupPaths bp cfg.kont).any (fun gp => (S.outcomes gp).isSome)

/-- Equivalent propositional characterization of non-staleness. -/
theorem not_isStale_paused_iff (S : Store) (bp : Path) (cfg : Cfg) :
    isStale S bp (.paused cfg) = false ↔
      ∀ gp ∈ openGroupPaths bp cfg.kont, S.outcomes gp = none := by
  simp only [isStale, List.any_eq_false]
  constructor
  · intro h gp hmem
    have h1 := h gp hmem
    cases hg : S.outcomes gp with
    | none => rfl
    | some _ => simp [hg] at h1
  · intro h gp hmem
    rw [h gp hmem]
    simp

/-- Whether a stored pair at `bp` is usable for `curBuild` in store `S`. -/
def usablePair (curBuild : BuildId) (S : Store) (bp : Path) : Option PairState :=
  match S.pairs bp with
  | some pair =>
    if pair.build = curBuild ∧ isStale S bp pair.state = false then
      some pair.state
    else
      none
  | none => none

/-- Monotonicity on recorded history (`effects` and `outcomes`): `S₁ ≤ S₂` means
    every recorded effect and group outcome in `S₁` is preserved unchanged in `S₂`.
    Pairs are unconstrained and may be added, updated, or dropped freely. -/
structure HistLe (S₁ S₂ : Store) : Prop where
  effects_mono  : ∀ p s o, S₁.effects p s = some o → S₂.effects p s = some o
  outcomes_mono : ∀ p o, S₁.outcomes p = some o → S₂.outcomes p = some o

theorem HistLe.refl (S : Store) : HistLe S S :=
  ⟨fun _ _ _ h => h, fun _ _ h => h⟩

theorem HistLe.trans {S₁ S₂ S₃ : Store} (h12 : HistLe S₁ S₂) (h23 : HistLe S₂ S₃) :
    HistLe S₁ S₃ :=
  ⟨fun p s o h => h23.effects_mono p s o (h12.effects_mono p s o h),
   fun p o h => h23.outcomes_mono p o (h12.outcomes_mono p o h)⟩

theorem HistLe.putEffect (S : Store) (p : Path) (s : SiteId) (o : Outcome) :
    HistLe S (S.putEffect p s o) where
  effects_mono p' s' o' h := by
    simp only [Store.putEffect]
    split <;> simp [h]
  outcomes_mono _ _ h := h

theorem HistLe.putOutcome (S : Store) (p : Path) (o : Outcome) :
    HistLe S (S.putOutcome p o) where
  effects_mono _ _ _ h := h
  outcomes_mono p' o' h := by
    simp only [Store.putOutcome]
    split <;> simp [h]

theorem HistLe.putPair (S : Store) (bp : Path) (pair : BranchPair) :
    HistLe S (S.putPair bp pair) :=
  ⟨fun _ _ _ h => h, fun _ _ h => h⟩

theorem HistLe.dropPair (S : Store) (bp : Path) :
    HistLe S (S.dropPair bp) :=
  ⟨fun _ _ _ h => h, fun _ _ h => h⟩

theorem Store.putEffect_self_of_none {S : Store} {p : Path} {s : SiteId} {o : Outcome}
    (h : S.effects p s = none) :
    (S.putEffect p s o).effects p s = some o := by
  simp [Store.putEffect, h]

theorem Store.putOutcome_self_of_none {S : Store} {p : Path} {o : Outcome}
    (h : S.outcomes p = none) :
    (S.putOutcome p o).outcomes p = some o := by
  simp [Store.putOutcome, h]

/-- Two stores agree on their recorded effects and outcomes (pairs may differ). -/
structure SameHist (S₁ S₂ : Store) : Prop where
  effects_eq  : ∀ p s, S₁.effects p s = S₂.effects p s
  outcomes_eq : ∀ p, S₁.outcomes p = S₂.outcomes p

theorem SameHist.refl (S : Store) : SameHist S S :=
  ⟨fun _ _ => rfl, fun _ => rfl⟩

theorem SameHist.symm {S₁ S₂ : Store} (h : SameHist S₁ S₂) : SameHist S₂ S₁ :=
  ⟨fun p s => (h.effects_eq p s).symm, fun p => (h.outcomes_eq p).symm⟩

theorem SameHist.trans {S₁ S₂ S₃ : Store} (h12 : SameHist S₁ S₂) (h23 : SameHist S₂ S₃) :
    SameHist S₁ S₃ :=
  ⟨fun p s => (h12.effects_eq p s).trans (h23.effects_eq p s),
   fun p => (h12.outcomes_eq p).trans (h23.outcomes_eq p)⟩

theorem SameHist.toHistLe {S₁ S₂ : Store} (h : SameHist S₁ S₂) : HistLe S₁ S₂ :=
  ⟨fun p s _ h1 => by rw [← h.effects_eq p s]; exact h1,
   fun p _ h1 => by rw [← h.outcomes_eq p]; exact h1⟩

theorem SameHist.putEffect {S₁ S₂ : Store} (h : SameHist S₁ S₂) (p : Path) (s : SiteId) (o : Outcome) :
    SameHist (S₁.putEffect p s o) (S₂.putEffect p s o) where
  effects_eq p' s' := by
    simp only [Store.putEffect, h.effects_eq]
  outcomes_eq p' := h.outcomes_eq p'

theorem SameHist.putOutcome {S₁ S₂ : Store} (h : SameHist S₁ S₂) (p : Path) (o : Outcome) :
    SameHist (S₁.putOutcome p o) (S₂.putOutcome p o) where
  effects_eq p' s' := h.effects_eq p' s'
  outcomes_eq p' := by
    simp only [Store.putOutcome, h.outcomes_eq]

end EventHorizon

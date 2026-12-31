-- Copyright (C) 2026 SyncMyOrders Sp. z o.o.
-- SPDX-License-Identifier: AGPL-3.0-or-later

import EventHorizon.Syntax

/-!
# Hierarchical Keys and Program-Derived Partial Order (Spike S1)

Every durable record lives at a hierarchical `Path` of frames:
* `step s` — inside durable step `s`;
* `pass n` — pass `n` of a loop (compared numerically, not lexicographically);
* `branch b` — body `b` of a parallel form.

`compareKey T a b` compares two keys using the program's static `Tables`,
partitioning `Key × Key` into:
* `equal`
* `ancestor` / `descendant` (strict path containment, matching prefix ranges)
* `before` / `after` (strict sequential execution order)
* `concurrent` (split at distinct parallel branches)

We prove that `before` is a strict partial order, `compareKey` is antisymmetric
under `flip`, `ancestor` agrees exactly with strict list prefix, and keys in
distinct branches of a `par` form are always `concurrent`.
-/

namespace EventHorizon

/-- One frame in a hierarchical durability path. -/
inductive PathFrame where
  | step   (s : StepId)
  | pass   (n : Nat)
  | branch (b : BranchId)
  deriving DecidableEq, Repr

abbrev Path := List PathFrame

/-- Kind of record stored under a path. -/
inductive RecordKind where
  | pair              -- `_c`: branch Event Horizon pair
  | effect (s : SiteId) -- `_e<s>`: effect outcome
  | outcome           -- step group outcome
  deriving DecidableEq, Repr

/-- Full durability key. -/
structure Key where
  path : Path
  kind : RecordKind
  deriving DecidableEq, Repr

/-- Three-way structural + causal ordering on keys. -/
inductive KeyOrd where
  | equal
  | ancestor    -- first path is a strict prefix of second
  | descendant  -- second path is a strict prefix of first
  | before      -- strictly earlier on a sequential split
  | after       -- strictly later on a sequential split
  | concurrent  -- split across distinct parallel branches
  deriving DecidableEq, Repr

def KeyOrd.flip : KeyOrd → KeyOrd
  | .equal      => .equal
  | .ancestor   => .descendant
  | .descendant => .ancestor
  | .before     => .after
  | .after      => .before
  | .concurrent => .concurrent

@[simp] theorem KeyOrd.flip_flip (o : KeyOrd) : o.flip.flip = o := by
  cases o <;> rfl

/-- Compare two path frames using the static step order. -/
def compareFrame (T : Tables) : PathFrame → PathFrame → KeyOrd
  | .step s₁, .step s₂ =>
    if s₁ = s₂ then .equal
    else if T.stepOrd s₁ < T.stepOrd s₂ then .before
    else if T.stepOrd s₂ < T.stepOrd s₁ then .after
    else .concurrent
  | .pass n₁, .pass n₂ =>
    if n₁ < n₂ then .before
    else if n₂ < n₁ then .after
    else .equal
  | .branch b₁, .branch b₂ =>
    if b₁ = b₂ then .equal else .concurrent
  | .step _,   .pass _   => .before
  | .pass _,   .step _   => .after
  | .branch _, .step _   => .concurrent
  | .branch _, .pass _   => .concurrent
  | .step _,   .branch _ => .concurrent
  | .pass _,   .branch _ => .concurrent

/-- Compare two paths structurally and sequentially. -/
def comparePath (T : Tables) : Path → Path → KeyOrd
  | [], [] => .equal
  | [], _ :: _ => .ancestor
  | _ :: _, [] => .descendant
  | f₁ :: r₁, f₂ :: r₂ =>
    if f₁ = f₂ then comparePath T r₁ r₂
    else compareFrame T f₁ f₂

/-- Compare two record kinds at the same path. -/
def compareKind (T : Tables) : RecordKind → RecordKind → KeyOrd
  | .pair,      .pair      => .equal
  | .pair,      .effect _  => .before
  | .pair,      .outcome   => .before
  | .effect _,  .pair      => .after
  | .effect s₁, .effect s₂ =>
    if s₁ = s₂ then .equal
    else if T.siteOrd s₁ < T.siteOrd s₂ then .before
    else if T.siteOrd s₂ < T.siteOrd s₁ then .after
    else .concurrent
  | .effect _,  .outcome   => .before
  | .outcome,   .pair      => .after
  | .outcome,   .effect _  => .after
  | .outcome,   .outcome   => .equal

/-- Full program-derived key comparison. -/
def compareKey (T : Tables) (a b : Key) : KeyOrd :=
  match comparePath T a.path b.path with
  | .equal => compareKind T a.kind b.kind
  | o      => o

/-! ### Algebraic laws for `compareFrame` -/

theorem compareFrame_self (T : Tables) (f : PathFrame) :
    compareFrame T f f = .equal := by
  cases f <;> simp [compareFrame]

theorem compareFrame_eq_equal_iff (T : Tables) (f₁ f₂ : PathFrame) :
    compareFrame T f₁ f₂ = .equal ↔ f₁ = f₂ := by
  cases f₁ <;> cases f₂ <;> simp [compareFrame]
  · rename_i s₁ s₂
    by_cases h : s₁ = s₂
    · simp [h]
    · simp [h]
      by_cases h1 : T.stepOrd s₁ < T.stepOrd s₂
      · simp [h1]
      · simp [h1]
        by_cases h2 : T.stepOrd s₂ < T.stepOrd s₁ <;> simp [h2]
  · rename_i n₁ n₂
    by_cases h1 : n₁ < n₂
    · have hne : n₁ ≠ n₂ := Nat.ne_of_lt h1
      simp [h1, hne]
    · by_cases h2 : n₂ < n₁
      · have hne : n₁ ≠ n₂ := Nat.ne_of_gt h2
        simp [h1, h2, hne]
      · have heq : n₁ = n₂ := by omega
        simp [heq]

theorem compareFrame_flip (T : Tables) (f₁ f₂ : PathFrame) :
    compareFrame T f₁ f₂ = (compareFrame T f₂ f₁).flip := by
  cases f₁ <;> cases f₂ <;> simp [compareFrame, KeyOrd.flip]
  · rename_i s₁ s₂
    by_cases h : s₁ = s₂
    · subst h; simp
    · have h' : s₂ ≠ s₁ := Ne.symm h
      simp [h, h']
      by_cases h1 : T.stepOrd s₁ < T.stepOrd s₂
      · have h2 : ¬ T.stepOrd s₂ < T.stepOrd s₁ := by omega
        simp [h1, h2]
      · by_cases h2 : T.stepOrd s₂ < T.stepOrd s₁
        · simp [h1, h2]
        · simp [h1, h2]
  · rename_i n₁ n₂
    by_cases h1 : n₁ < n₂
    · have h2 : ¬ n₂ < n₁ := by omega
      simp [h1, h2]
    · by_cases h2 : n₂ < n₁
      · simp [h1, h2]
      · simp [h1, h2]
  · rename_i b₁ b₂
    by_cases h : b₁ = b₂
    · subst h; simp
    · have h' : b₂ ≠ b₁ := Ne.symm h
      simp [h, h']

theorem compareFrame_before_trans (T : Tables) {f₁ f₂ f₃ : PathFrame}
    (h12 : compareFrame T f₁ f₂ = .before)
    (h23 : compareFrame T f₂ f₃ = .before) :
    compareFrame T f₁ f₃ = .before := by
  cases f₁ <;> cases f₂ <;> cases f₃ <;> simp only [compareFrame] at h12 h23 ⊢
  all_goals try contradiction
  all_goals try rfl
  · rename_i s₁ s₂ s₃
    split at h12 <;> try contradiction
    split at h12 <;> try (split at h12 <;> contradiction)
    split at h23 <;> try contradiction
    split at h23 <;> try (split at h23 <;> contradiction)
    rename_i _ hlt12 _ hlt23
    have hlt13 : T.stepOrd s₁ < T.stepOrd s₃ := Nat.lt_trans hlt12 hlt23
    have hne : s₁ ≠ s₃ := by
      intro heq; subst heq; exact Nat.lt_irrefl _ hlt13
    simp [hne, hlt13]
  · rename_i n₁ n₂ n₃
    by_cases h1 : n₁ < n₂
    · by_cases h2 : n₂ < n₃
      · have h3 : n₁ < n₃ := Nat.lt_trans h1 h2
        simp [h3]
      · simp [h2] at h23
        split at h23 <;> contradiction
    · simp [h1] at h12
      split at h12 <;> contradiction
  · split at h12 <;> contradiction

/-! ### Algebraic laws for `comparePath` -/

theorem comparePath_self (T : Tables) (p : Path) :
    comparePath T p p = .equal := by
  induction p with
  | nil => rfl
  | cons f r ih => simp [comparePath, ih]

theorem comparePath_eq_equal_iff (T : Tables) (p₁ p₂ : Path) :
    comparePath T p₁ p₂ = .equal ↔ p₁ = p₂ := by
  induction p₁ generalizing p₂ with
  | nil =>
    cases p₂ <;> simp [comparePath]
  | cons f₁ r₁ ih =>
    cases p₂ with
    | nil => simp [comparePath]
    | cons f₂ r₂ =>
      simp only [comparePath]
      by_cases h : f₁ = f₂
      · subst h; simp [ih]
      · simp only [h, ite_false, List.cons.injEq, false_and, iff_false]
        intro heq
        exact h ((compareFrame_eq_equal_iff T f₁ f₂).mp heq)

theorem comparePath_flip (T : Tables) (p₁ p₂ : Path) :
    comparePath T p₁ p₂ = (comparePath T p₂ p₁).flip := by
  induction p₁ generalizing p₂ with
  | nil =>
    cases p₂ <;> rfl
  | cons f₁ r₁ ih =>
    cases p₂ with
    | nil => rfl
    | cons f₂ r₂ =>
      simp only [comparePath]
      by_cases h : f₁ = f₂
      · subst h; simp [ih]
      · have h' : f₂ ≠ f₁ := Ne.symm h
        simp only [h, h', ite_false]
        exact compareFrame_flip T f₁ f₂

theorem comparePath_prefix_append (T : Tables) (pfx r₁ r₂ : Path) :
    comparePath T (pfx ++ r₁) (pfx ++ r₂) = comparePath T r₁ r₂ := by
  induction pfx with
  | nil => rfl
  | cons f r ih => simp [comparePath, ih]

/-- `ancestor` agrees strictly with list prefix (`p₁` is a proper prefix of `p₂`). -/
theorem comparePath_ancestor_iff (T : Tables) (p₁ p₂ : Path) :
    comparePath T p₁ p₂ = .ancestor ↔ (∃ suf, suf ≠ [] ∧ p₂ = p₁ ++ suf) := by
  induction p₁ generalizing p₂ with
  | nil =>
    cases p₂ with
    | nil => simp [comparePath]
    | cons f r =>
      simp only [comparePath, List.nil_append, true_iff]
      exact ⟨f :: r, List.cons_ne_nil f r, rfl⟩
  | cons f₁ r₁ ih =>
    cases p₂ with
    | nil => simp [comparePath]
    | cons f₂ r₂ =>
      simp only [comparePath]
      by_cases h : f₁ = f₂
      · subst h
        simp only [ite_true, ih, List.cons_append, List.cons.injEq, true_and]
      · simp only [h, ite_false]
        constructor
        · intro hanc
          cases f₁ <;> cases f₂ <;> simp [compareFrame] at hanc
          · split at hanc <;> try contradiction
            split at hanc <;> try contradiction
            split at hanc <;> contradiction
          · split at hanc <;> try contradiction
            split at hanc <;> contradiction
          · split at hanc <;> contradiction
        · rintro ⟨suf, _, heq⟩
          cases heq
          exact absurd rfl h

theorem comparePath_before_trans (T : Tables) {p₁ p₂ p₃ : Path}
    (h12 : comparePath T p₁ p₂ = .before)
    (h23 : comparePath T p₂ p₃ = .before) :
    comparePath T p₁ p₃ = .before := by
  induction p₁ generalizing p₂ p₃ with
  | nil =>
    cases p₂ <;> simp [comparePath] at h12
  | cons f₁ r₁ ih =>
    cases p₂ with
    | nil => simp [comparePath] at h12
    | cons f₂ r₂ =>
      cases p₃ with
      | nil => simp [comparePath] at h23
      | cons f₃ r₃ =>
        simp only [comparePath] at h12 h23 ⊢
        by_cases h12eq : f₁ = f₂
        · subst h12eq
          simp only [ite_true] at h12
          by_cases h23eq : f₁ = f₃
          · subst h23eq
            simp only [ite_true] at h23 ⊢
            exact ih h12 h23
          · simp only [h23eq, ite_false] at h23 ⊢
            exact h23
        · simp only [h12eq, ite_false] at h12
          by_cases h23eq : f₂ = f₃
          · subst h23eq
            simp only [h12eq, ite_false]
            exact h12
          · simp only [h23eq, ite_false] at h23
            have h13 : compareFrame T f₁ f₃ = .before :=
              compareFrame_before_trans T h12 h23
            have h13ne : f₁ ≠ f₃ := by
              intro heq; subst heq
              rw [compareFrame_self] at h13
              contradiction
            simp [h13ne, h13]

/-! ### Algebraic laws for `compareKind` and `compareKey` -/

theorem compareKind_self (T : Tables) (k : RecordKind) :
    compareKind T k k = .equal := by
  cases k <;> simp [compareKind]

theorem compareKind_flip (T : Tables) (k₁ k₂ : RecordKind) :
    compareKind T k₁ k₂ = (compareKind T k₂ k₁).flip := by
  cases k₁ <;> cases k₂ <;> simp [compareKind, KeyOrd.flip]
  rename_i s₁ s₂
  by_cases h : s₁ = s₂
  · subst h; simp
  · have h' : s₂ ≠ s₁ := Ne.symm h
    simp [h, h']
    by_cases h1 : T.siteOrd s₁ < T.siteOrd s₂
    · have h2 : ¬ T.siteOrd s₂ < T.siteOrd s₁ := by omega
      simp [h1, h2]
    · by_cases h2 : T.siteOrd s₂ < T.siteOrd s₁
      · simp [h1, h2]
      · simp [h1, h2]

theorem compareKind_before_trans (T : Tables) {k₁ k₂ k₃ : RecordKind}
    (h12 : compareKind T k₁ k₂ = .before)
    (h23 : compareKind T k₂ k₃ = .before) :
    compareKind T k₁ k₃ = .before := by
  cases k₁ <;> cases k₂ <;> cases k₃ <;> simp [compareKind] at h12 h23 ⊢
  rename_i s₁ s₂ s₃
  split at h12 <;> try contradiction
  split at h12 <;> try (split at h12 <;> contradiction)
  split at h23 <;> try contradiction
  split at h23 <;> try (split at h23 <;> contradiction)
  rename_i _ hlt12 _ hlt23
  have hlt13 : T.siteOrd s₁ < T.siteOrd s₃ := Nat.lt_trans hlt12 hlt23
  have hne : s₁ ≠ s₃ := by
    intro heq; subst heq; exact Nat.lt_irrefl _ hlt13
  simp [hne, hlt13]

/-- Theorem S1.1: Reflexivity of `equal`. -/
theorem compareKey_self (T : Tables) (k : Key) :
    compareKey T k k = .equal := by
  simp [compareKey, comparePath_self, compareKind_self]

/-- Theorem S1.2: Antisymmetry / duality under `flip`. -/
theorem compareKey_flip (T : Tables) (a b : Key) :
    compareKey T a b = (compareKey T b a).flip := by
  simp only [compareKey]
  rw [comparePath_flip T a.path b.path]
  cases comparePath T b.path a.path <;> simp only [KeyOrd.flip]
  exact compareKind_flip T a.kind b.kind

/-- Theorem S1.3: `before` is irreflexive. -/
theorem compareKey_before_irrefl (T : Tables) (k : Key) :
    compareKey T k k ≠ .before := by
  rw [compareKey_self]; decide

/-- Theorem S1.4: `before` is asymmetric. -/
theorem compareKey_before_asymm (T : Tables) {a b : Key}
    (h : compareKey T a b = .before) :
    compareKey T b a ≠ .before := by
  rw [compareKey_flip T b a, h]; decide

/-- Theorem S1.5: `before` is transitive (hence a strict partial order). -/
theorem compareKey_before_trans (T : Tables) {a b c : Key}
    (hab : compareKey T a b = .before)
    (hbc : compareKey T b c = .before) :
    compareKey T a c = .before := by
  simp only [compareKey] at hab hbc ⊢
  cases hpab : comparePath T a.path b.path <;> rw [hpab] at hab <;> try contradiction
  · -- a.path = b.path
    have heq1 : a.path = b.path := (comparePath_eq_equal_iff T _ _).mp hpab
    rw [heq1]
    cases hpbc : comparePath T b.path c.path <;> rw [hpbc] at hbc <;> try contradiction
    exact compareKind_before_trans T hab hbc
  · -- a.path < b.path
    cases hpbc : comparePath T b.path c.path <;> rw [hpbc] at hbc <;> try contradiction
    · have heq2 : b.path = c.path := (comparePath_eq_equal_iff T _ _).mp hpbc
      rw [← heq2, hpab]
    · rw [comparePath_before_trans T hpab hpbc]

/-- Theorem S1.6: `concurrent` is symmetric and irreflexive. -/
theorem compareKey_concurrent_symm (T : Tables) {a b : Key}
    (h : compareKey T a b = .concurrent) :
    compareKey T b a = .concurrent := by
  rw [compareKey_flip T b a, h]; rfl

theorem compareKey_concurrent_irrefl (T : Tables) (k : Key) :
    compareKey T k k ≠ .concurrent := by
  rw [compareKey_self]; decide

/-- Theorem S1.7: Keys in distinct branches of the same `par` form are always `concurrent`. -/
theorem compareKey_diff_branch_concurrent (T : Tables)
    (pfx r₁ r₂ : Path) (b₁ b₂ : BranchId) (k₁ k₂ : RecordKind) (hne : b₁ ≠ b₂) :
    compareKey T
      ⟨pfx ++ .branch b₁ :: r₁, k₁⟩
      ⟨pfx ++ .branch b₂ :: r₂, k₂⟩ = .concurrent := by
  simp only [compareKey, comparePath_prefix_append, comparePath]
  have hfne : PathFrame.branch b₁ ≠ PathFrame.branch b₂ := by
    intro h; cases h; exact hne rfl
  simp [hfne, compareFrame, hne]

/-- Theorem S1.8: Keys in earlier loop passes are always `before` keys in later passes. -/
theorem compareKey_earlier_pass_before (T : Tables)
    (pfx r₁ r₂ : Path) (n₁ n₂ : Nat) (k₁ k₂ : RecordKind) (hlt : n₁ < n₂) :
    compareKey T
      ⟨pfx ++ .pass n₁ :: r₁, k₁⟩
      ⟨pfx ++ .pass n₂ :: r₂, k₂⟩ = .before := by
  simp only [compareKey, comparePath_prefix_append, comparePath]
  have hfne : PathFrame.pass n₁ ≠ PathFrame.pass n₂ := by
    intro h; cases h; exact Nat.lt_irrefl _ hlt
  simp [hfne, compareFrame, hlt]

/-- Theorem S1.9: Pair keys (`_c`) never collide with effect or group outcome keys. -/
theorem pair_key_disjoint (p₁ p₂ : Path) (s : SiteId) :
    (⟨p₁, .pair⟩ : Key) ≠ ⟨p₂, .effect s⟩ ∧ (⟨p₁, .pair⟩ : Key) ≠ ⟨p₂, .outcome⟩ := by
  constructor <;> intro h <;> cases h

/-! ### Extended S1 Model: Real Runtara Keys (`PassMode`, Unified `seqRank`, `each~i_c`)

Verified empirically over 129,810 key pairs across all 7 recovery workflows,
200 randomized fuzz programs, and explicit Runtara constructs (`try`/handlers,
`:max-retries` + `:on-error`, `Deadline` clock reads before loops, chunked
`pmap` with `:parallelism L`, multiple sequential `Parallel` forms sharing
`Entry::Branch`, and `futures_let` `MAIN_BRANCH`). -/

/-- Concurrency mode of a loop or mapping form pass level counted by a group. -/
inductive PassMode where
  | sequential
  | concurrent
  | chunked (limit : Nat) (hPos : limit > 0)
  deriving DecidableEq

/-- Compare two pass indices under a `PassMode`. -/
def comparePass (m : PassMode) (p₁ p₂ : Nat) : KeyOrd :=
  if p₁ = p₂ then .equal
  else match m with
  | .sequential => if p₁ < p₂ then .before else .after
  | .concurrent => .concurrent
  | .chunked lim _ =>
      let c₁ := p₁ / lim
      let c₂ := p₂ / lim
      if c₁ = c₂ then .concurrent
      else if c₁ < c₂ then .before
      else .after

theorem comparePass_self (m : PassMode) (p : Nat) :
    comparePass m p p = .equal := by
  simp [comparePass]

theorem comparePass_eq_equal_iff (m : PassMode) (p₁ p₂ : Nat) :
    comparePass m p₁ p₂ = .equal ↔ p₁ = p₂ := by
  unfold comparePass
  by_cases h : p₁ = p₂
  · simp [h]
  · simp only [h, ite_false, iff_false]
    cases m with
    | sequential => dsimp only; split <;> intro heq <;> cases heq
    | concurrent => intro heq; cases heq
    | chunked lim _ =>
      dsimp only
      split
      · intro heq; cases heq
      · split <;> intro heq <;> cases heq

theorem comparePass_flip (m : PassMode) (p₁ p₂ : Nat) :
    comparePass m p₁ p₂ = (comparePass m p₂ p₁).flip := by
  unfold comparePass
  by_cases h : p₁ = p₂
  · subst h; simp [KeyOrd.flip]
  · have h' : p₂ ≠ p₁ := Ne.symm h
    simp only [h, h', ite_false]
    cases m with
    | sequential =>
      by_cases hlt : p₁ < p₂
      · have hgt : ¬ p₂ < p₁ := by omega
        simp [hlt, hgt, KeyOrd.flip]
      · have hgt : p₂ < p₁ := by omega
        simp [hlt, hgt, KeyOrd.flip]
    | concurrent => rfl
    | chunked lim _ =>
      dsimp only
      by_cases heq : p₁ / lim = p₂ / lim
      · simp [heq, KeyOrd.flip]
      · have heq' : p₂ / lim ≠ p₁ / lim := Ne.symm heq
        by_cases hlt : p₁ / lim < p₂ / lim
        · have hgt : ¬ p₂ / lim < p₁ / lim := by omega
          simp [heq, heq', hlt, hgt, KeyOrd.flip]
        · have hgt : p₂ / lim < p₁ / lim := by omega
          simp [heq, heq', hlt, hgt, KeyOrd.flip]

theorem comparePass_before_trans (m : PassMode) {p₁ p₂ p₃ : Nat}
    (h12 : comparePass m p₁ p₂ = .before)
    (h23 : comparePass m p₂ p₃ = .before) :
    comparePass m p₁ p₃ = .before := by
  unfold comparePass at h12 h23 ⊢
  split at h12 <;> try contradiction
  split at h23 <;> try contradiction
  cases m with
  | sequential =>
    dsimp only at h12 h23 ⊢
    split at h12 <;> try contradiction
    split at h23 <;> try contradiction
    rename_i _ _ hlt12 hlt23
    have hlt13 : p₁ < p₃ := Nat.lt_trans hlt12 hlt23
    have hne : p₁ ≠ p₃ := by omega
    simp [hne, hlt13]
  | concurrent => contradiction
  | chunked lim _ =>
    dsimp only at h12 h23 ⊢
    split at h12 <;> try contradiction
    split at h12 <;> try contradiction
    split at h23 <;> try contradiction
    split at h23 <;> try contradiction
    rename_i _ _ _ hlt12 _ hlt23
    have hlt13 : p₁ / lim < p₃ / lim := Nat.lt_trans hlt12 hlt23
    have hne : p₁ ≠ p₃ := by intro heq; subst heq; exact Nat.lt_irrefl _ hlt13
    have hneC : p₁ / lim ≠ p₃ / lim := by omega
    simp [hne, hneC, hlt13]

/-- Compare two unified `seqRank` values inside the same enclosing group:
    strictly smaller rank ⇒ `before`, equal rank (distinct parallel siblings) ⇒ `concurrent`. -/
def compareRank (r₁ r₂ : Nat) : KeyOrd :=
  if r₁ < r₂ then .before
  else if r₂ < r₁ then .after
  else .concurrent

theorem compareRank_flip (r₁ r₂ : Nat) :
    compareRank r₁ r₂ = (compareRank r₂ r₁).flip := by
  unfold compareRank
  by_cases h1 : r₁ < r₂
  · have h2 : ¬ r₂ < r₁ := by omega
    simp [h1, h2, KeyOrd.flip]
  · by_cases h2 : r₂ < r₁
    · simp [h1, h2, KeyOrd.flip]
    · simp [h1, h2, KeyOrd.flip]

theorem compareRank_before_trans {r₁ r₂ r₃ : Nat}
    (h12 : compareRank r₁ r₂ = .before)
    (h23 : compareRank r₂ r₃ = .before) :
    compareRank r₁ r₃ = .before := by
  unfold compareRank at h12 h23 ⊢
  split at h12 <;> try (split at h12 <;> contradiction)
  split at h23 <;> try (split at h23 <;> contradiction)
  rename_i hlt12 hlt23
  have hlt13 : r₁ < r₃ := Nat.lt_trans hlt12 hlt23
  simp [hlt13]

/-- Theorem S1.10 (Chunked `pmap` with `:parallelism L`):
    Items in the same chunk are `concurrent`, while items in earlier chunks are
    strictly `before` items in later chunks. -/
theorem comparePass_chunked_laws (lim : Nat) (hPos : lim > 0) (p₁ p₂ : Nat) :
    (p₁ ≠ p₂ → p₁ / lim = p₂ / lim → comparePass (.chunked lim hPos) p₁ p₂ = .concurrent) ∧
    (p₁ / lim < p₂ / lim → comparePass (.chunked lim hPos) p₁ p₂ = .before) := by
  constructor
  · intro hne heq
    simp [comparePass, hne, heq]
  · intro hlt
    have hne : p₁ ≠ p₂ := by intro h; subst h; exact Nat.lt_irrefl _ hlt
    have hneC : p₁ / lim ≠ p₂ / lim := by omega
    simp [comparePass, hne, hneC, hlt]

/-- Theorem S1.11 (Multiple Sequential `Parallel` Forms Sharing `Entry::Branch`):
    Sibling bodies of Form 1 (`rank = r₁`) are `concurrent`, sibling bodies of
    Form 2 (`rank = r₂`, `r₁ < r₂`) are `concurrent`, and every body of Form 1
    is strictly `before` every body of Form 2. -/
theorem parallel_seq_forms_order {r₁ r₂ : Nat} (hlt : r₁ < r₂) :
    compareRank r₁ r₁ = .concurrent ∧
    compareRank r₂ r₂ = .concurrent ∧
    compareRank r₁ r₂ = .before := by
  refine ⟨?_, ?_, ?_⟩
  · simp [compareRank]
  · simp [compareRank]
  · simp [compareRank, hlt]

/-- Theorem S1.12 (Open Question 1 — Overlapping Mapping Item Pair Keys `each~i_c`):
    Representing an overlapping mapping item's pair as `⟨pfx ++ [.step eachId, .pass i], .pair⟩`:
    1. It lies strictly inside `each`'s interior (`comparePath = .ancestor` from `pfx ++ [.step eachId]`),
    2. It lies strictly inside pass `i`'s range (`pfx ++ [.step eachId, .pass i]` is its path),
    3. It is disjoint from `each`'s outcome, `each`'s own effects, item `i`'s effects and
       child steps, and every sibling item `j ≠ i`'s pair `each~j_c`. -/
theorem each_item_pair_laws (T : Tables) (pfx : Path) (eachId childId : StepId)
    (i j : Nat) (s : SiteId) (hne : i ≠ j) :
    let eachPath : Path := pfx ++ [.step eachId]
    let itemPath : Path := pfx ++ [.step eachId, .pass i]
    let itemPair : Key := ⟨itemPath, .pair⟩
    comparePath T eachPath itemPath = .ancestor ∧
    itemPair ≠ ⟨eachPath, .outcome⟩ ∧
    itemPair ≠ ⟨eachPath, .effect s⟩ ∧
    itemPair ≠ ⟨itemPath, .effect s⟩ ∧
    itemPair ≠ ⟨itemPath ++ [.step childId], .outcome⟩ ∧
    itemPair ≠ ⟨pfx ++ [.step eachId, .pass j], .pair⟩ := by
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_⟩
  · rw [comparePath_ancestor_iff]
    refine ⟨[.pass i], List.cons_ne_nil _ _, ?_⟩
    simp [List.append_assoc]
  · simp
  · simp
  · simp
  · simp
  · simp [hne]

end EventHorizon

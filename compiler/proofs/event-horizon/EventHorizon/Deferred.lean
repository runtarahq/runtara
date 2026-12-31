-- Copyright (C) 2026 SyncMyOrders Sp. z o.o.
-- SPDX-License-Identifier: AGPL-3.0-or-later

import EventHorizon.Theorems

/-!
# Cross-Branch Shared Deferred Errors (Spike S3)

In Runtara Lisp, `RValue::DeferredError(Rc<Deferred { error, raised: Cell<bool> }>)`
is the **only mutable shared cell** across parent and child branches:

* `@f` (`deref`) mutates `d.raised := true` and raises `d.error` (which may be
  caught by `try`).
* At the end of a `let` binding a future `f`, `raise-unread` raises `d.error`
  if and only if `!d.was_raised()`.

In Stage 2 (single `_c` capture), re-encoding `_c` on every suspension propagated
a child branch's flip `d.raised: false → true` into the parent's `deferred` table.
Under Event Horizon, however, the parent pair `_c` is written **once** when the
parallel form first suspends, and only moving branches rewrite their own `<bp>_c`.

This module proves:
1. **`naive_eh_breaks_raiseUnread`** — a formal counterexample showing that if
   an ended branch pair omits the set of ancestor deferred-error IDs it raised,
   Event Horizon restore disagrees with `ReplayRun` on `raise-unread`.
2. **`eh_raised_tree_equiv_replay`** — carrying each branch's monotone `raised`
   set (`RaisedSet := DeferredId → Bool`) in its pair (`paused` and `ended`) and
   joining via `||` across sibling pairs at arbitrary nesting depth restores the
   **exact same `RaisedSet` and `raise-unread` decision** as full Replay — with
   zero parent-pair rewrites.
3. **`eh_raised_branch_drop_independent`** — dropping any subset of branch
   pairs (falling back to replay for those branches alone) produces the exact
   same joined `RaisedSet`, preserving branch independence.
-/

namespace EventHorizon

/-- Deterministic identity of a deferred error (in Runtara: the durability key of
    the future branch that failed, unique by `runtara-durable-keys`). -/
abbrev DeferredId := Path

/-- Monotone set of deferred errors that have been raised by `@`. -/
abbrev RaisedSet := DeferredId → Bool

def RaisedSet.empty : RaisedSet := fun _ => false

def RaisedSet.single (d : DeferredId) : RaisedSet := fun x => decide (x = d)

def RaisedSet.union (r₁ r₂ : RaisedSet) : RaisedSet := fun x => r₁ x || r₂ x

/-- `raise-unread` checks whether deferred error `d` must still be raised at `let` exit. -/
def raiseUnread (d : DeferredId) (r : RaisedSet) : Bool := !(r d)

/-! ### 1. Monotone Join-Semilattice Laws -/

theorem RaisedSet.union_comm (r₁ r₂ : RaisedSet) :
    RaisedSet.union r₁ r₂ = RaisedSet.union r₂ r₁ := by
  funext x; simp [RaisedSet.union, Bool.or_comm]

theorem RaisedSet.union_assoc (r₁ r₂ r₃ : RaisedSet) :
    RaisedSet.union (RaisedSet.union r₁ r₂) r₃ =
      RaisedSet.union r₁ (RaisedSet.union r₂ r₃) := by
  funext x; simp [RaisedSet.union, Bool.or_assoc]

theorem RaisedSet.union_idem (r : RaisedSet) :
    RaisedSet.union r r = r := by
  funext x; simp [RaisedSet.union]

theorem RaisedSet.union_empty_left (r : RaisedSet) :
    RaisedSet.union RaisedSet.empty r = r := by
  funext x; simp [RaisedSet.union, RaisedSet.empty]

theorem RaisedSet.union_empty_right (r : RaisedSet) :
    RaisedSet.union r RaisedSet.empty = r := by
  funext x; simp [RaisedSet.union, RaisedSet.empty]

/-- Join of a list of branch raised sets. -/
def RaisedSet.unionAll : List RaisedSet → RaisedSet
  | []      => RaisedSet.empty
  | r :: rs => RaisedSet.union r (RaisedSet.unionAll rs)

theorem RaisedSet.unionAll_append (xs ys : List RaisedSet) :
    RaisedSet.unionAll (xs ++ ys) =
      RaisedSet.union (RaisedSet.unionAll xs) (RaisedSet.unionAll ys) := by
  induction xs with
  | nil => simp [RaisedSet.unionAll, RaisedSet.union_empty_left]
  | cons x xs ih =>
    simp [RaisedSet.unionAll, ih, RaisedSet.union_assoc]

/-! ### 2. Counterexample: Naive Event Horizon Without `raised` Breaks `raise-unread` -/

/-- **Theorem D1 (Counterexample — Naive Event Horizon Breaks `raise-unread`)**:
    Suppose parent holds deferred error `d₀` with `raised = false` when Form 2
    first suspends (`parentPairRaised = empty`), branch `b₁` raises `d₀` and
    ends (`b1TrueRaised = single d₀`), and branch `b₂` does not raise `d₀`.
    * **Replay** executes `b₁` and `b₂`, yielding `d₀ ∈ raised`, so
      `raiseUnread d₀ = false` (workflow succeeds).
    * **Naive Event Horizon** restores parent's `_c` (`empty`) and skips ended
      `b₁` without merging `b₁`'s `raised` set, yielding `d₀ ∉ raised`, so
      `raiseUnread d₀ = true` (spurious failure!). -/
theorem naive_eh_breaks_raiseUnread (d₀ : DeferredId) :
    let parentInitial : RaisedSet := RaisedSet.empty
    let b1TrueRaised  : RaisedSet := RaisedSet.single d₀
    let b2TrueRaised  : RaisedSet := RaisedSet.empty
    let replayRaised  : RaisedSet :=
      RaisedSet.union parentInitial (RaisedSet.union b1TrueRaised b2TrueRaised)
    let naiveEhRaised : RaisedSet :=
      RaisedSet.union parentInitial (RaisedSet.union RaisedSet.empty b2TrueRaised)
    raiseUnread d₀ replayRaised = false ∧
    raiseUnread d₀ naiveEhRaised = true ∧
    raiseUnread d₀ replayRaised ≠ raiseUnread d₀ naiveEhRaised := by
  simp [raiseUnread, RaisedSet.union, RaisedSet.empty, RaisedSet.single]

/-! ### 3. Arbitrary-Depth Nested Parallel Trees with `raised` Propagation -/

/-- A branch execution tree capturing how `raised` flags propagate through
    arbitrarily nested parallel forms:
    * `leaf ownRaised` — a sequential branch that raises `ownRaised`;
    * `fork beforeForm branches afterForm` — a branch that raises `beforeForm`
      before entering a parallel form, spawns `branches` (arbitrarily nested!),
      and raises `afterForm` after the form joins. -/
inductive RaisedTree where
  | leaf (ownRaised : RaisedSet)
  | fork (beforeForm : RaisedSet) (branches : List RaisedTree) (afterForm : RaisedSet)

/- Exact `RaisedSet` produced by full Replay of a `RaisedTree` (and a list of sibling trees). -/
mutual
  def RaisedTree.replay : RaisedTree → RaisedSet
    | .leaf r => r
    | .fork pre bs post =>
        RaisedSet.union pre (RaisedSet.union (RaisedTree.replayList bs) post)

  def RaisedTree.replayList : List RaisedTree → RaisedSet
    | [] => RaisedSet.empty
    | b :: bs => RaisedSet.union b.replay (RaisedTree.replayList bs)
end

/-- Optional Event Horizon pair state for a node in a `RaisedTree`:
    * `none` — pair missing, dropped, or stale (branch replays from start);
    * `ended r` — branch finished and recorded its cumulative `raised` set `r`;
    * `paused pre childPairs` — branch suspended at its parallel form with `pre`
      raised before the form and optional pairs `childPairs` for its children. -/
inductive RaisedPair where
  | none
  | ended (raised : RaisedSet)
  | paused (pre : RaisedSet) (children : List RaisedPair)

/- Soundness invariant for a `RaisedPair` against the true `RaisedTree`
   (the `raised`-set counterpart of `PairValid`):
   * `none` is always valid (falls back to replay);
   * `ended r` is valid when `r` equals the branch's exact replay `RaisedSet`;
   * `paused pre cs` is valid on `fork pre bs post` when `cs` aligns pairwise
     with `bs` and each child pair is valid. -/
mutual
  inductive RaisedPairSound : RaisedTree → RaisedPair → Prop where
    | none (t : RaisedTree) : RaisedPairSound t .none
    | ended (t : RaisedTree) : RaisedPairSound t (.ended t.replay)
    | paused {pre post : RaisedSet} {bs : List RaisedTree} {cs : List RaisedPair} :
        RaisedPairsSound bs cs →
        RaisedPairSound (.fork pre bs post) (.paused pre cs)

  inductive RaisedPairsSound : List RaisedTree → List RaisedPair → Prop where
    | nil : RaisedPairsSound [] []
    | cons {b : RaisedTree} {c : RaisedPair} {bs : List RaisedTree} {cs : List RaisedPair} :
        RaisedPairSound b c →
        RaisedPairsSound bs cs →
        RaisedPairsSound (b :: bs) (c :: cs)
end

/- Event Horizon restore of `RaisedSet` from a `RaisedTree` and its `RaisedPair`:
   * `none` replays the tree;
   * `ended r` skips the branch in O(1) and returns `r` directly;
   * `paused pre cs` takes `pre` from the parent pair, restores each child
     branch from its own pair, joins them, and runs `post` after the join. -/
mutual
  def RaisedTree.restore (t : RaisedTree) : RaisedPair → RaisedSet
    | .none => t.replay
    | .ended r => r
    | .paused pre cs =>
      match t with
      | .leaf r => r
      | .fork _ bs post =>
          RaisedSet.union pre (RaisedSet.union (RaisedTree.restoreList bs cs) post)

  def RaisedTree.restoreList : List RaisedTree → List RaisedPair → RaisedSet
    | [], _ => RaisedSet.empty
    | b :: bs, [] => RaisedSet.union b.replay (RaisedTree.replayList bs)
    | b :: bs, c :: cs => RaisedSet.union (b.restore c) (RaisedTree.restoreList bs cs)
end

mutual
  theorem eh_raised_tree_equiv_replay_aux {t : RaisedTree} {p : RaisedPair}
      (hSound : RaisedPairSound t p) :
      t.restore p = t.replay := by
    cases hSound with
    | none _ => simp [RaisedTree.restore]
    | ended _ => simp [RaisedTree.restore]
    | paused hList =>
      simp only [RaisedTree.restore, RaisedTree.replay]
      rw [eh_raised_list_equiv_replay_aux hList]

  theorem eh_raised_list_equiv_replay_aux {bs : List RaisedTree} {cs : List RaisedPair}
      (hList : RaisedPairsSound bs cs) :
      RaisedTree.restoreList bs cs = RaisedTree.replayList bs := by
    cases hList with
    | nil => rfl
    | cons hHead hTail =>
      simp only [RaisedTree.restoreList, RaisedTree.replayList]
      rw [eh_raised_tree_equiv_replay_aux hHead, eh_raised_list_equiv_replay_aux hTail]
end

/-- **Theorem D2 (Event Horizon `raised` Join ≡ Full Replay at Arbitrary Nesting Depth)**:
    For ANY arbitrarily nested `RaisedTree` and ANY sound `RaisedPair` (with any
    mix of `.ended`, `.paused`, and `.none` pairs across levels), Event Horizon
    restore produces the **exact same `RaisedSet`** — and therefore the **exact
    same `raiseUnread d` decision** for every deferred error `d` — as full Replay,
    with ZERO parent-pair rewrites. -/
theorem eh_raised_tree_equiv_replay {t : RaisedTree} {p : RaisedPair}
    (hSound : RaisedPairSound t p) :
    t.restore p = t.replay ∧
    (∀ d, raiseUnread d (t.restore p) = raiseUnread d t.replay) := by
  have h := eh_raised_tree_equiv_replay_aux hSound
  exact ⟨h, fun d => by rw [h]⟩

/-- **Theorem D3 (Branch Independence Preserved Under `raised` Propagation)**:
    Dropping any branch's pair (replacing a sound child pair `p` with `.none`)
    remains sound and yields the exact same `RaisedSet` as keeping it. -/
theorem eh_raised_branch_drop_independent {t : RaisedTree} {p : RaisedPair}
    (hSound : RaisedPairSound t p) :
    RaisedPairSound t .none ∧ t.restore .none = t.restore p := by
  refine ⟨RaisedPairSound.none t, ?_⟩
  rw [(eh_raised_tree_equiv_replay hSound).1]
  simp [RaisedTree.restore]

end EventHorizon

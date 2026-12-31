import Codec.Key
open Aeneas Aeneas.Std Result

set_option maxHeartbeats 1000000

namespace runtara_durable_keys

/-! # The tables, as far as keys go -/

instance : Inhabited places.RawEntry := ⟨.Branch⟩

abbrev Gs (T : places.RawTables) : List places.RawGroup := T.groups.val
abbrev Ss (T : places.RawTables) : List places.RawSite := T.sites.val

/-- The group `id` is directly inside, where it has one. -/
def parentOf (T : places.RawTables) (id : Nat) : Option Nat :=
  match (Gs T)[id]? with
  | some g => g.parent.map (·.val)
  | none => none

def pathOf (T : places.RawTables) (id : Nat) : List places.RawEntry :=
  match (Gs T)[id]? with
  | some g => g.path.val
  | none => []

def stepIdOf (T : places.RawTables) (id : Nat) : List Std.U8 :=
  match (Gs T)[id]? with
  | some g => g.step_id.val
  | none => []

/-- Groups of the tables, the first outside every group, each directly inside the one before. -/
def IsChain (T : places.RawTables) (ch : List Nat) : Prop :=
  (∀ x ∈ ch, x < (Gs T).length) ∧ (∀ h : 0 < ch.length, parentOf T ch[0] = none) ∧
  ∀ i (h : i + 1 < ch.length), parentOf T ch[i + 1] = some ch[i]

/-- The group a path entry is a pass of. -/
def entryOwner : places.RawEntry → Option Nat
  | .Pass o => some o.val
  | .Branch => none

/-- `es` are `base`'s, then passes of `owner`, then, where `branch`, at most a parallel body. -/
def Extends (es base : List places.RawEntry) (owner : Option Nat) (branch : Bool) : Prop :=
  base.length ≤ es.length ∧ (∀ j, j < base.length → es[j]! = base[j]!) ∧
  ∀ j, base.length ≤ j → j < es.length →
    (es[j]! = .Branch → branch = true ∧ j + 1 = es.length) ∧
    (∀ o, es[j]! = .Pass o → owner = some o.val)

/-- The groups of `ch` nest: each one's path extends its parent's. -/
def Nests (T : places.RawTables) (ch : List Nat) : Prop :=
  ∀ i (h : i < ch.length),
    Extends (pathOf T ch[i]) (if i = 0 then [] else pathOf T ch[i - 1])
      (if i = 0 then none else some ch[i - 1]) true

/-- The numbers of `path` at the entries of `es` that are passes of group `c`. -/
def passesOf : List places.RawEntry → List Std.U32 → Nat → List Std.U32
  | e :: es, p :: ps, c => (if entryOwner e = some c then [p] else []) ++ passesOf es ps c
  | _, _, _ => []

/-- Two paths that agree at every pass: only branch numbers may differ. -/
def SamePasses (es : List places.RawEntry) (p q : List Std.U32) : Prop :=
  p.length = es.length ∧ q.length = es.length ∧
  ∀ j, j < es.length → (entryOwner es[j]!).isSome → p[j]! = q[j]!

/-- The tables keep the rules: steps directly inside one group (or outside every group) have
distinct IDs, and sites inside one group (or outside every group) distinct ordinals. -/
def Unique (T : places.RawTables) : Prop :=
  (∀ a b, a < (Gs T).length → b < (Gs T).length →
    parentOf T a = parentOf T b → stepIdOf T a = stepIdOf T b → a = b) ∧
  (∀ a b (ha : a < (Ss T).length) (hb : b < (Ss T).length),
    (Ss T)[a].group = (Ss T)[b].group → (Ss T)[a].ordinal = (Ss T)[b].ordinal → a = b)

/-- A frame's step ID and passes, as lists. -/
def frameView (f : codec.RawFrame) : List Std.U8 × List Std.U32 := (f.step_id.val, f.passes.val)

/-- The frames of chain `ch` at `path`, whose entries are `es`. -/
def framesOf (T : places.RawTables) (ch : List Nat) (es : List places.RawEntry) (path : List Std.U32) :
    List (List Std.U8 × List Std.U32) :=
  ch.map (fun c => (stepIdOf T c, passesOf es path c))

/-- An effect's record: `e`, a site's only. -/
def IsEffect (rec : Option codec.RawRecord) : Prop :=
  ∃ r, rec = some r ∧ vals r.letters.val = [101]

/-- `k` is the key `group_key` makes of group `g` at `path` with `rec`. -/
def GroupKeyIs (T : places.RawTables) (g : Nat) (path : List Std.U32) (rec : Option codec.RawRecord)
    (k : codec.RawKey) : Prop :=
  ¬ IsEffect rec ∧ ∃ ch, IsChain T ch ∧ ch.getLast? = some g ∧ Nests T ch ∧
    path.length = (pathOf T g).length ∧
    k.frames.val.map frameView = framesOf T ch (pathOf T g) path ∧ k.record = rec

/-- `k` is the key `site_key` makes of site `s` at `path`. -/
def SiteKeyIs (T : places.RawTables) (s : Nat) (path : List Std.U32) (k : codec.RawKey) : Prop :=
  ∃ (hs : s < (Ss T).length), ∃ ch, IsChain T ch ∧
    ch.getLast? = (Ss T)[s].group.map (·.val) ∧ Nests T ch ∧
    Extends (Ss T)[s].path.val
      (match (Ss T)[s].group with | some g => pathOf T g.val | none => [])
      ((Ss T)[s].group.map (·.val)) false ∧
    path.length = (Ss T)[s].path.length ∧
    k.frames.val.map frameView = framesOf T ch (Ss T)[s].path.val path ∧
    ∃ r, k.record = some r ∧ vals r.letters.val = [101] ∧ r.number = some (Ss T)[s].ordinal

/-! # Small functions -/

@[step]
theorem same_entry.spec (a b : places.RawEntry) : places.same_entry a b ⦃ r => r = true → a = b ⦄ := by
  unfold places.same_entry
  cases a <;> cases b <;> simp_all

@[step]
theorem is_pass_of.spec (e : places.RawEntry) (g : Std.U32) :
    places.is_pass_of e g ⦃ r => r = decide (entryOwner e = some g.val) ⦄ := by
  unfold places.is_pass_of
  cases e
  · rename_i o
    simp [entryOwner]
    constructor
    · intro h; rw [h]
    · intro h; exact UScalar.eq_of_val_eq h
  · simp [entryOwner]

def isBranchE : places.RawEntry → Bool
  | .Branch => true
  | .Pass _ => false

@[step]
theorem is_branch.spec (e : places.RawEntry) : places.is_branch e ⦃ r => r = isBranchE e ⦄ := by
  unfold places.is_branch
  cases e <;> simp [isBranchE]

@[step]
theorem is_pass_of_owner.spec (e : places.RawEntry) (owner : Option Std.U32) :
    places.is_pass_of_owner e owner ⦃ r => r = true → ∀ o, e = .Pass o → owner.map (·.val) = some o.val ⦄ := by
  unfold places.is_pass_of_owner
  cases owner
  · simp
  · rename_i w
    step*
    subst e_post r_post1
    simp [entryOwner] at r_post
    simp [r_post]

@[step]
theorem same_parent.spec (a b : Option Std.U32) :
    places.same_parent a b ⦃ r => r = decide (a = b) ⦄ := by
  unfold places.same_parent
  cases a <;> cases b <;> simp

/-! # Nesting -/

/-- What `extends` checks of entry `j`. -/
def CondAt (es base : List places.RawEntry) (owner : Option Nat) (branch : Bool) (j : Nat) : Prop :=
  (j < base.length → es[j]! = base[j]!) ∧
  (base.length ≤ j → (es[j]! = .Branch → branch = true ∧ j + 1 = es.length) ∧
    (∀ o, es[j]! = .Pass o → owner = some o.val))

theorem slice_get_u8 (s : Slice Std.U8) (i : Nat) (h : i < s.val.length) : s.val[i] = s.val[i]! := by
  simp [h]

theorem slice_get (s : Slice places.RawEntry) (i : Nat) (h : i < s.val.length) : s.val[i] = s.val[i]! := by
  simp [h]

theorem extends_loop.spec (es base : Slice places.RawEntry) (owner : Option Std.U32) (branch okb : Bool)
    (i : Std.Usize) (hb : base.length ≤ es.length) (hi : i.val ≤ es.length) :
    places.extends_loop es base owner branch okb i ⦃ r => r = true → okb = true ∧
      ∀ j, i.val ≤ j → j < es.length → CondAt es.val base.val (owner.map (·.val)) branch j ⦄ := by
  unfold places.extends_loop
  split
  · rename_i hok
    dsimp only
    split
    · rename_i hlt
      have hlt' : i.val < es.val.length := by simp at hlt; agrind
      -- the check of entry `i`
      have hstep : (if i < Slice.len base then do
            let re ← Slice.index_usize es i
            let re1 ← Slice.index_usize base i
            places.same_entry re re1
          else do
            let re ← Slice.index_usize es i
            let b ← places.is_branch re
            if b then
              if branch then do
                let i3 ← i + 1#usize
                let i4 := Slice.len es
                ok (i3 = i4)
              else ok false
            else places.is_pass_of_owner re owner) ⦃ ok2 =>
            ok2 = true → CondAt es.val base.val (owner.map (·.val)) branch i.val ⦄ := by
        split
        · rename_i hib
          have hib' : i.val < base.val.length := by simp at hib; agrind
          step as ⟨re, hre⟩
          step as ⟨re1, hre1⟩
          apply WP.spec_mono (same_entry.spec re re1)
          intro b hb hbt
          refine ⟨fun _ => ?_, fun h => absurd hib' (by agrind)⟩
          rw [← slice_get _ _ hlt', ← slice_get _ _ hib', ← hre, ← hre1]
          exact hb hbt
        · rename_i hib
          have hib' : base.val.length ≤ i.val := by simp at hib; agrind
          step as ⟨re, hre⟩
          step as ⟨b, hbr⟩
          have hget : es.val[i.val]! = re := by rw [hre, slice_get _ _ hlt']
          split
          · rename_i hbt
            split
            · step as ⟨i3, hi3⟩
              intro hend
              refine ⟨fun h => absurd h (by agrind), fun _ => ⟨fun _ => ⟨by assumption, ?_⟩, ?_⟩⟩
              · have := congrArg UScalar.val (of_decide_eq_true hend); simp at this; agrind
              · intro o ho; rw [hget] at ho; subst ho; simp [isBranchE] at hbr
                rw [hbr] at hbt; exact absurd hbt (by decide)
            · simp
          · rename_i hbt
            apply WP.spec_mono (is_pass_of_owner.spec re owner)
            intro b2 hb2 hbt2
            refine ⟨fun h => absurd h (by agrind), fun _ => ⟨?_, ?_⟩⟩
            · intro hb3; rw [hget] at hb3; subst hb3; simp [isBranchE] at hbr; rw [hbr] at hbt; exact absurd rfl hbt
            · intro o ho; rw [hget] at ho; exact hb2 hbt2 o ho
      apply WP.spec_bind hstep
      intro ok2 hok2
      step as ⟨i3, hi3⟩
      apply WP.spec_mono (extends_loop.spec es base owner branch ok2 i3 hb (by simp [hi3]; agrind))
      intro r hr hrt
      obtain ⟨ho2, hall⟩ := hr hrt
      refine ⟨hok, fun j hj1 hj2 => ?_⟩
      by_cases hj : j = i.val
      · subst hj; exact hok2 ho2
      · exact hall j (by agrind) hj2
    · simp only [WP.spec_ok]
      intro h
      exact ⟨h, fun j hj1 hj2 => absurd hj2 (by simp at *; agrind)⟩
  · rename_i hok
    simp only [WP.spec_ok]
    intro h; exact absurd h hok
termination_by es.length - i.val
decreasing_by scalar_tac

theorem extends.spec (es base : Slice places.RawEntry) (owner : Option Std.U32) (branch : Bool) :
    places.extends es base owner branch ⦃ r => r = true →
      Extends es.val base.val (owner.map (·.val)) branch ⦄ := by
  unfold places.extends
  dsimp only
  split
  · simp
  · rename_i hl
    have hl' : base.val.length ≤ es.val.length := by simp at hl; agrind
    apply WP.spec_mono (extends_loop.spec es base owner branch true 0#usize hl' (by simp))
    intro r hr hrt
    obtain ⟨-, hall⟩ := hr hrt
    refine ⟨hl', fun j hj => (hall j (by simp) (by agrind)).1 hj, fun j hj1 hj2 => ?_⟩
    exact (hall j (by simp) hj2).2 hj1

/-! # The chain of groups around a place -/

/-- The parent of group `id` in `v`. -/
def parentIn (v : List places.RawGroup) (id : Nat) : Option Nat :=
  match v[id]? with
  | some g => g.parent.map (·.val)
  | none => none

/-- The walk up from `inn`, so far: `U`, innermost first, ending where the walk is now at `at`. -/
def Walk (v : List places.RawGroup) (inn : Option Nat) (U : List Nat) (at' : Option Nat) : Prop :=
  (∀ x ∈ U, x < v.length) ∧ (∀ i (h : i + 1 < U.length), parentIn v U[i] = some U[i + 1]) ∧
  (∀ h : U ≠ [], parentIn v (U.getLast h) = at') ∧ (U = [] → at' = inn) ∧
  (∀ h : U ≠ [], U.head h = inn.getD 0 ∧ inn.isSome)

theorem chain_loop0.spec (v : alloc.vec.Vec places.RawGroup) (n : Std.Usize) (inn : Option Nat)
    (up : alloc.vec.Vec Std.U32) (at' : Option Std.U32) (st : Std.U8) (hn : n.val = v.length)
    (hw : Walk v.val inn (up.val.map (·.val)) (at'.map (·.val)))
    (hst : st.val = 0 ∨ (st.val = 1 ∧ at' = none) ∨ st.val = 2 ∨ st.val = 3)
    (hup : up.length ≤ v.length) :
    places.chain_loop0 v n up at' st ⦃ r =>
      r.2.val ≠ 2 → r.2.val ≠ 3 → Walk v.val inn (r.1.val.map (·.val)) none ⦄ := by
  unfold places.chain_loop0
  split
  · rename_i h0
    have h0' : st.val = 0 := by have := congrArg UScalar.val h0; simpa using this
    cases hat : at' with
    | none =>
      simp only
      apply WP.spec_mono (chain_loop0.spec v n inn up none 1#u8 hn (by simpa [hat] using hw)
        (by simp) hup)
      intro r hr; exact hr
    | some id =>
      simp only
      step as ⟨i, hi⟩
      split
      · apply WP.spec_mono (chain_loop0.spec v n inn up (some id) 2#u8 hn (by simpa [hat] using hw)
          (by simp) hup)
        intro r hr h2 h3; exact hr h2 h3
      · rename_i hlt
        split
        · apply WP.spec_mono (chain_loop0.spec v n inn up (some id) 3#u8 hn
            (by simpa [hat] using hw) (by simp) hup)
          intro r hr h2 h3; exact hr h2 h3
        · rename_i hul
          have hidl : id.val < v.val.length := by simp [hi] at hlt; simp at hn; agrind
          have hupl : up.val.length < v.val.length := by simp at hul; simp at hn; agrind
          step as ⟨up1, hup1⟩
          step as ⟨i2, hi2⟩
          step as ⟨rg, hrg⟩
          apply WP.spec_mono (chain_loop0.spec v n inn up1 rg.parent st hn ?_ (Or.inl h0')
            (by simp [hup1]; agrind))
          · intro r hr; exact hr
          · -- the walk goes one group up
            obtain ⟨hw1, hw2, hw3, hw4, hw5⟩ := hw
            have hU : up1.val.map (·.val) = up.val.map (·.val) ++ [id.val] := by simp [hup1]
            have hpar : parentIn v.val id.val = rg.parent.map (·.val) := by
              simp [parentIn, hrg, hi2, hidl]
            refine ⟨?_, ?_, ?_, ?_, ?_⟩
            · rw [hU]; intro x hx; simp at hx; rcases hx with ⟨y, hy, rfl⟩ | rfl
              · exact hw1 _ (by simp; exact ⟨y, hy, rfl⟩)
              · exact hidl
            · rw [hU]; intro j hj
              by_cases hjl : j + 1 < (up.val.map (·.val)).length
              · rw [List.getElem_append_left (by agrind), List.getElem_append_left hjl]
                exact hw2 j hjl
              · have hj' : j + 1 = (up.val.map (·.val)).length := by simp at hj ⊢; agrind
                have hne : up.val.map (·.val) ≠ [] := by
                  intro h; simp [h] at hj'
                rw [List.getElem_append_left (by agrind), List.getElem_append_right (by agrind)]
                have := hw3 hne
                rw [List.getLast_eq_getElem] at this
                simp only [show (up.val.map (·.val)).length - 1 = j by agrind] at this
                simp only [List.getElem_singleton]
                rw [this, hat]; simp
            · intro hne1; rw [List.getLast_congr hne1 (by simp) hU]; simp [hpar]
            · intro h; simp [hU] at h
            · intro _
              by_cases he : up.val.map (·.val) = []
              · have := hw4 he
                rw [hat] at this
                simp [hU, he] at *
                subst this; simp
              · obtain ⟨h1, h2⟩ := hw5 he
                have hl0 : 0 < (up.val.map (·.val)).length := List.length_pos_of_ne_nil he
                refine ⟨?_, h2⟩
                rw [List.head_eq_getElem, List.getElem_of_eq hU, List.getElem_append_left hl0,
                  ← List.head_eq_getElem he]
                exact h1
  · simp only [WP.spec_ok]
    intro h2 h3
    rcases hst with h | ⟨h1, hat⟩ | h | h
    · rename_i hne; exact absurd (UScalar.eq_of_val_eq (by simp [h])) hne
    · subst hat; simpa using hw
    · exact absurd h h2
    · exact absurd h h3
termination_by (if st.val = 0 then 1 else 0) + (v.length - up.length)
decreasing_by
  all_goals scalar_tac

theorem chain_loop1.spec (up down : alloc.vec.Vec Std.U32) (i : Std.Usize)
    (hi : i.val ≤ up.length) (h : down.length + i.val ≤ Usize.max) :
    places.chain_loop1 up down i ⦃ d => d.val = down.val ++ (up.val.take i.val).reverse ⦄ := by
  unfold places.chain_loop1
  split
  · step as ⟨i1, hi1⟩
    have hlt : i1.val < up.val.length := by simp at hi; agrind
    step as ⟨x, hx⟩
    step as ⟨down1, hd1⟩
    apply WP.spec_mono (chain_loop1.spec up down1 i1 (by simp; agrind) (by simp [hd1]; simp at h; agrind))
    intro d hd
    rw [hd, hd1, hx]
    have : up.val.take i.val = up.val.take i1.val ++ [up.val[i1.val]] := by
      rw [show i.val = i1.val + 1 by agrind]; exact List.take_succ_eq_append_getElem hlt
    rw [this, List.reverse_append]
    simp only [List.reverse_singleton, List.append_assoc, List.singleton_append]
  · rename_i h0
    have : i.val = 0 := by simp at h0; agrind
    simp [this]
termination_by i.val
decreasing_by scalar_tac

theorem parentOf_eq (T : places.RawTables) : parentOf T = parentIn (Gs T) := rfl

/-- `chain` gives the groups around a place, outermost first, ending with its group. -/
theorem chain.spec (T : places.RawTables) (inn : Option Std.U32) :
    places.chain T inn ⦃ r => ∀ ch, r = .Ok ch →
      IsChain T (ch.val.map (·.val)) ∧ (ch.val.map (·.val)).getLast? = inn.map (·.val) ⦄ := by
  unfold places.chain
  dsimp only
  step with chain_loop0.spec T.groups (alloc.vec.Vec.len T.groups) (inn.map (·.val)) (alloc.vec.Vec.new Std.U32) inn 0#u8
    (by simp) (by refine ⟨by simp, by simp, by simp, by simp, by simp⟩) (by simp) (by simp)
    as ⟨up, st, hw⟩
  split
  · simp
  · split
    · simp
    · rename_i h2 h3
      have h2' : st.val ≠ 2 := fun h => h2 (UScalar.eq_of_val_eq (by simp [h]))
      have h3' : st.val ≠ 3 := fun h => h3 (UScalar.eq_of_val_eq (by simp [h]))
      obtain ⟨hw1, hw2, hw3, hw4, hw5⟩ := hw h2' h3'
      step with chain_loop1.spec up (alloc.vec.Vec.new Std.U32) (alloc.vec.Vec.len up) (by simp)
        (by simp) as ⟨down, hdown⟩
      intro ch hch
      simp only [core.result.Result.Ok.injEq] at hch
      subst hch
      have hD : down.val.map (·.val) = (up.val.map (·.val)).reverse := by
        rw [hdown]; simp
      set U := up.val.map (·.val) with hUdef
      rw [hD]
      refine ⟨⟨?_, ?_, ?_⟩, ?_⟩
      · intro x hx; exact hw1 x (List.mem_reverse.mp hx)
      · intro h0
        have hne : U ≠ [] := by intro h; simp [h] at h0
        rw [List.getElem_reverse, parentOf_eq]
        have := hw3 hne
        rw [List.getLast_eq_getElem] at this
        simpa using this
      · intro i hi
        rw [List.getElem_reverse, List.getElem_reverse, parentOf_eq]
        simp only [List.length_reverse] at hi
        have := hw2 (U.length - 1 - (i + 1)) (by agrind)
        have e : U.length - 1 - (i + 1) + 1 = U.length - 1 - i := by agrind
        simp only [e] at this
        exact this
      · rw [List.getLast?_reverse]
        by_cases he : U = []
        · rw [he]; have := hw4 he; simp at this ⊢; rw [← this]
        · obtain ⟨h1, h2⟩ := hw5 he
          rw [List.head?_eq_head he, h1]
          cases inn <;> simp_all

theorem pathOf_get (T : places.RawTables) (c : Nat) (h : c < (Gs T).length) :
    pathOf T c = ((Gs T)[c]).path.val := by
  simp [pathOf, h]

theorem stepIdOf_get (T : places.RawTables) (c : Nat) (h : c < (Gs T).length) :
    stepIdOf T c = ((Gs T)[c]).step_id.val := by
  simp [stepIdOf, h]

/-- What `nests` checks of the chain's group `k`. -/
def NestAt (T : places.RawTables) (C : List Nat) (k : Nat) (h : k < C.length) : Prop :=
  Extends (pathOf T C[k]) (if k = 0 then [] else pathOf T C[k - 1])
    (if k = 0 then none else some C[k - 1]) true

theorem nests_loop.spec (T : places.RawTables) (ch : Slice Std.U32) (empty : alloc.vec.Vec places.RawEntry)
    (okb : Bool) (i : Std.Usize) (hch : ∀ x ∈ ch.val, x.val < (Gs T).length) (he : empty.val = [])
    (hi : i.val ≤ ch.length) :
    places.nests_loop T ch empty okb i ⦃ r => r = true → okb = true ∧
      ∀ k (hk : k < ch.length), i.val ≤ k → NestAt T (ch.val.map (·.val)) k (by simpa using hk) ⦄ := by
  unfold places.nests_loop
  split
  · rename_i hok
    dsimp only
    split
    · rename_i hlt
      have hlt' : i.val < ch.val.length := by simp at hlt; agrind
      step as ⟨c, hc⟩
      have hcl : c.val < (Gs T).length := by rw [hc]; exact hch _ (List.getElem_mem _)
      step as ⟨ci, hci⟩
      step as ⟨g, hg⟩
      have hgp : g.path.val = pathOf T c.val := by
        rw [pathOf_get T c.val hcl, hg]; simp [hci]
      -- the check of group `i`
      have hstep : (if i = 0#usize then
            places.extends (alloc.vec.Vec.deref g.path) (alloc.vec.Vec.deref empty) none true
          else do
            let i4 ← i - 1#usize
            let parent ← Slice.index_usize ch i4
            let i5 ← lift (UScalar.cast .Usize parent)
            let rg ← alloc.vec.Vec.index (core.slice.index.SliceIndexUsizeSlice places.RawGroup)
              T.groups i5
            places.extends (alloc.vec.Vec.deref g.path) (alloc.vec.Vec.deref rg.path) (some parent)
              true) ⦃ ok2 => ok2 = true → NestAt T (ch.val.map (·.val)) i.val (by simpa using hlt') ⦄ := by
        split
        · rename_i h0
          have h0' : i.val = 0 := by rw [h0]; rfl
          apply WP.spec_mono (extends.spec _ _ none true)
          intro r hr hrt
          have := hr hrt
          unfold NestAt
          simp only [h0', ite_true, List.getElem_map]
          have hc0 : ch.val[0]'(by agrind) = c := by simp only [h0'] at hc; exact hc.symm
          rw [hc0, ← hgp]
          simpa [he] using this
        · rename_i h0
          have h0' : i.val ≠ 0 := by intro h; apply h0; exact UScalar.eq_of_val_eq (by simp [h])
          step as ⟨i4, hi4⟩
          step as ⟨par, hpar⟩
          have hpl : par.val < (Gs T).length := by rw [hpar]; exact hch _ (List.getElem_mem _)
          step as ⟨i5, hi5⟩
          step as ⟨rg, hrg⟩
          have hrgp : rg.path.val = pathOf T par.val := by
            rw [pathOf_get T par.val hpl, hrg]; simp [hi5]
          apply WP.spec_mono (extends.spec _ _ (some par) true)
          intro r hr hrt
          have := hr hrt
          unfold NestAt
          simp only [h0', ite_false, List.getElem_map]
          have hi4' : i.val - 1 = i4.val := by agrind
          have hci' : ch.val[i.val] = c := hc.symm
          have hpar' : ch.val[i.val - 1]'(by agrind) = par := by simp only [hi4']; exact hpar.symm
          rw [hci', hpar', ← hgp, ← hrgp]
          simpa using this
      apply WP.spec_bind hstep
      intro ok2 hok2
      step as ⟨i3, hi3⟩
      apply WP.spec_mono (nests_loop.spec T ch empty ok2 i3 hch he (by simp [hi3]; agrind))
      intro r hr hrt
      obtain ⟨ho2, hall⟩ := hr hrt
      refine ⟨hok, fun k hk hik => ?_⟩
      by_cases hki : k = i.val
      · subst hki; exact hok2 ho2
      · exact hall k hk (by agrind)
    · simp only [WP.spec_ok]
      intro h
      exact ⟨h, fun k hk hik => absurd hk (by simp at *; agrind)⟩
  · rename_i hok
    simp only [WP.spec_ok]
    intro h; exact absurd h hok
termination_by ch.length - i.val
decreasing_by scalar_tac

theorem nests.spec (T : places.RawTables) (ch : Slice Std.U32)
    (hch : ∀ x ∈ ch.val, x.val < (Gs T).length) :
    places.nests T ch ⦃ r => r = true → Nests T (ch.val.map (·.val)) ⦄ := by
  unfold places.nests
  apply WP.spec_mono (nests_loop.spec T ch _ true 0#usize hch (by simp) (by simp))
  intro r hr hrt
  obtain ⟨-, hall⟩ := hr hrt
  intro k hk
  have := hall k (by simpa using hk) (by simp)
  exact this

/-! # Frames -/

theorem passesOf_drop (es : List places.RawEntry) (path : List Std.U32) (c j : Nat)
    (hl : path.length = es.length) (hj : j < es.length) :
    passesOf (es.drop j) (path.drop j) c =
      (if entryOwner es[j] = some c then [path[j]'(by agrind)] else []) ++
        passesOf (es.drop (j + 1)) (path.drop (j + 1)) c := by
  rw [List.drop_eq_getElem_cons hj, List.drop_eq_getElem_cons (by agrind : j < path.length)]
  simp [passesOf]

theorem frames_loop0_loop0.spec (path : Slice Std.U32) (es : Slice places.RawEntry) (id : Std.U32)
    (passes : alloc.vec.Vec Std.U32) (j : Std.Usize) (hl : path.length = es.length)
    (hj : j.val ≤ es.length) (hb : passes.length + (es.length - j.val) ≤ Usize.max) :
    places.frames_loop0_loop0 path es id passes j ⦃ ps =>
      ps.val = passes.val ++ passesOf (es.val.drop j.val) (path.val.drop j.val) id.val ⦄ := by
  unfold places.frames_loop0_loop0
  dsimp only
  split
  · rename_i hlt
    have hlt' : j.val < es.val.length := by simp at hlt; agrind
    step as ⟨e, he⟩
    step as ⟨b, hb2⟩
    have hd := passesOf_drop es.val path.val id.val j.val (by simpa using hl) hlt'
    split
    · rename_i hbt
      step as ⟨p, hp⟩
      step as ⟨passes1, hp1⟩
      step as ⟨j1, hj1⟩
      apply WP.spec_mono (frames_loop0_loop0.spec path es id passes1 j1 hl (by simp [hj1]; agrind)
        (by simp [hp1, hj1]; simp at hb; agrind))
      intro ps hps
      rw [hps, hp1, hd, hj1, ← he, hp]
      have : entryOwner e = some id.val := by simpa [hbt] using hb2
      simp [this]
    · rename_i hbt
      step as ⟨j1, hj1⟩
      apply WP.spec_mono (frames_loop0_loop0.spec path es id passes j1 hl (by simp [hj1]; agrind)
        (by simp [hj1]; simp at hb; agrind))
      intro ps hps
      rw [hps, hd, hj1, ← he]
      have : ¬ entryOwner e = some id.val := by simpa [hbt] using hb2
      simp [this]
  · rename_i hge
    have : es.val.length ≤ j.val := by simp at hge; agrind
    simp [List.drop_eq_nil_of_le this, passesOf]
termination_by es.length - j.val
decreasing_by
  · scalar_tac
  · scalar_tac

@[step]
theorem clone_u8_vec (v : alloc.vec.Vec Std.U8) :
    alloc.vec.CloneVec.clone core.clone.CloneU8 v ⦃ w => w = v ⦄ := by
  unfold alloc.vec.CloneVec.clone
  apply WP.spec_bind (Slice.clone_spec (by intro x _; rfl))
  intro s hs
  subst hs
  simp

theorem frames_loop0.spec (T : places.RawTables) (ch path : Slice Std.U32) (es : Slice places.RawEntry)
    (frames : alloc.vec.Vec codec.RawFrame) (c : Std.Usize)
    (hch : ∀ x ∈ ch.val, x.val < (Gs T).length) (hl : path.length = es.length)
    (hc : c.val ≤ ch.length) (hb : frames.length + (ch.length - c.val) ≤ Usize.max) :
    places.frames_loop0 T ch path es frames c ⦃ fs =>
      fs.val.map frameView = frames.val.map frameView ++
        framesOf T ((ch.val.map (·.val)).drop c.val) es.val path.val ⦄ := by
  unfold places.frames_loop0
  dsimp only
  split
  · rename_i hlt
    have hlt' : c.val < ch.val.length := by simp at hlt; agrind
    step as ⟨id, hid⟩
    have hidl : id.val < (Gs T).length := by rw [hid]; exact hch _ (List.getElem_mem _)
    step with frames_loop0_loop0.spec path es id (alloc.vec.Vec.new Std.U32) 0#usize hl (by simp)
      (by simp) as ⟨passes, hps⟩
    step as ⟨i1, hi1⟩
    step as ⟨rg, hrg⟩
    step as ⟨sid, hsid⟩
    step as ⟨frames1, hf1⟩
    step as ⟨c1, hc1⟩
    apply WP.spec_mono (frames_loop0.spec T ch path es frames1 c1 hch hl (by simp [hc1]; agrind)
      (by simp [hf1, hc1]; simp at hb; agrind))
    intro fs hfs
    rw [hfs, hf1]
    have hd : (ch.val.map (·.val)).drop c.val =
        id.val :: (ch.val.map (·.val)).drop (c.val + 1) := by
      rw [List.drop_eq_getElem_cons (by simpa using hlt')]
      simp [hid]
    rw [hd, hc1]
    simp only [framesOf, List.map_cons, List.map_append, List.map_nil, List.append_assoc,
      List.singleton_append]
    congr 2
    simp only [frameView, hsid, hrg, hi1, hps]
    rw [stepIdOf_get T id.val hidl]
    simp
  · rename_i hge
    have : ch.val.length ≤ c.val := by simp at hge; agrind
    simp [framesOf]; exact this
termination_by ch.length - c.val
decreasing_by scalar_tac

/-- `frames` gives, for each group of the chain, its step ID and the path's numbers at its passes. -/
theorem frames.spec (T : places.RawTables) (ch path : Slice Std.U32) (es : Slice places.RawEntry)
    (hch : ∀ x ∈ ch.val, x.val < (Gs T).length) (hl : path.length = es.length) :
    places.frames T ch path es ⦃ fs =>
      fs.val.map frameView = framesOf T (ch.val.map (·.val)) es.val path.val ⦄ := by
  unfold places.frames
  apply WP.spec_mono (frames_loop0.spec T ch path es _ 0#usize hch hl (by simp) (by simp))
  intro fs hfs
  simpa using hfs

/-! # Keys of places -/

theorem is_effect.spec (rec : Option codec.RawRecord) :
    places.is_effect rec ⦃ b => b = false → ¬ IsEffect rec ⦄ := by
  unfold places.is_effect
  cases rec with
  | none => simp [IsEffect]
  | some r =>
    simp only
    split
    · rename_i h1
      have hl : r.letters.val.length = 1 := by have := congrArg UScalar.val h1; simpa using this
      step as ⟨x, hx⟩
      intro hb ⟨r', hr', hv⟩
      simp only [Option.some.injEq] at hr'
      subst hr'
      have hx' : x.val ≠ 101 := by
        intro h; apply (of_decide_eq_false hb); exact UScalar.eq_of_val_eq (by simp [h])
      have : (vals r.letters.val)[0]! = 101 := by rw [hv]; rfl
      rw [vals_getElem! _ _ (by agrind), ← hx] at this
      exact hx' this
    · rename_i h1
      simp only [WP.spec_ok]
      intro _ ⟨r', hr', hv⟩
      simp only [Option.some.injEq] at hr'
      subst hr'
      have := congrArg List.length hv
      simp [vals] at this
      apply h1
      exact UScalar.eq_of_val_eq (by simp [this])

theorem chain_mem (T : places.RawTables) (C : List Nat) (hC : IsChain T C) (g : Nat)
    (hl : C.getLast? = some g) : g ∈ C ∧ g < (Gs T).length := by
  have hm : g ∈ C := List.mem_of_getLast? hl
  exact ⟨hm, hC.1 g hm⟩

/-- `group_key` makes the key `GroupKeyIs` describes. -/
theorem group_key.spec (T : places.RawTables) (g : Std.U32) (path : Slice Std.U32)
    (rec : Option codec.RawRecord) :
    places.group_key T g path rec ⦃ r => ∀ k, r = .Ok k → GroupKeyIs T g.val path.val rec k ⦄ := by
  unfold places.group_key
  step with is_effect.spec rec as ⟨b, hb⟩
  split
  · simp
  · rename_i hbf
    have hne := hb (by simpa using hbf)
    step with chain.spec T (some g) as ⟨r, hr⟩
    cases r with
    | Err e => simp
    | Ok ch =>
      obtain ⟨hC, hlast⟩ := hr ch rfl
      have hch : ∀ x ∈ (alloc.vec.Vec.deref ch).val, x.val < (Gs T).length := by
        intro x hx; exact hC.1 x.val (by simp at hx ⊢; exact ⟨x, hx, rfl⟩)
      obtain ⟨-, hgl⟩ := chain_mem T _ hC g.val (by simpa using hlast)
      simp only
      step with nests.spec T _ hch as ⟨b1, hb1⟩
      split
      · rename_i hn
        have hN := hb1 hn
        step as ⟨i, hi⟩
        step as ⟨rg, hrg⟩
        have hrgp : rg.path.val = pathOf T g.val := by
          rw [pathOf_get T g.val hgl, hrg]; simp [hi]
        split
        · simp
        · rename_i hpl
          have hpl' : path.val.length = rg.path.val.length := by
            simp at hpl; agrind
          step with frames.spec T _ path _ hch (by
            show path.val.length = (alloc.vec.Vec.deref rg.path).val.length
            rw [deref_val]; exact hpl') as ⟨v, hv⟩
          intro k hk
          simp only [core.result.Result.Ok.injEq] at hk
          subst hk
          refine ⟨hne, ch.val.map (·.val), hC, by simpa using hlast, by simpa using hN, ?_, ?_, rfl⟩
          · rw [← hrgp]; exact hpl'
          · simpa [hrgp] using hv
      · simp

/-- `k` is the key `run_key` makes of `r`: no frames, and the record `r`, which is not an
effect's. -/
def RunKeyIs (r : codec.RawRecord) (k : codec.RawKey) : Prop :=
  ¬ IsEffect (some r) ∧ k.frames.val = [] ∧ k.record = some r

/-- `run_key` makes the key `RunKeyIs` describes. -/
theorem run_key.spec (r : codec.RawRecord) :
    places.run_key r ⦃ res => ∀ k, res = .Ok k → RunKeyIs r k ⦄ := by
  unfold places.run_key
  step with is_effect.spec (some r) as ⟨b, hb⟩
  split
  · simp
  · rename_i hbf
    have hne := hb (by simpa using hbf)
    simp only [WP.spec_ok]
    intro k hk
    simp only [core.result.Result.Ok.injEq] at hk
    subst hk
    exact ⟨hne, rfl, rfl⟩

/-- `site_key` makes the key `SiteKeyIs` describes. -/
theorem site_key.spec (T : places.RawTables) (site : Std.U32) (path : Slice Std.U32) :
    places.site_key T site path ⦃ r => ∀ k, r = .Ok k → SiteKeyIs T site.val path.val k ⦄ := by
  unfold places.site_key
  step as ⟨i, hi⟩
  split
  · simp
  · rename_i hlt
    have hsl : site.val < (Ss T).length := by simp [hi] at hlt; agrind
    step as ⟨i2, hi2⟩
    step as ⟨st, hst⟩
    have hsv : st = (Ss T)[site.val] := by rw [hst]; simp [hi2]
    step with chain.spec T st.group as ⟨r, hr⟩
    cases r with
    | Err e => simp
    | Ok ch =>
      obtain ⟨hC, hlast⟩ := hr ch rfl
      have hch : ∀ x ∈ (alloc.vec.Vec.deref ch).val, x.val < (Gs T).length := by
        intro x hx; exact hC.1 x.val (by simp at hx ⊢; exact ⟨x, hx, rfl⟩)
      simp only
      step with nests.spec T _ hch as ⟨b1, hb1⟩
      split
      · rename_i hn
        have hN := hb1 hn
        -- the site's path extends its group's
        have hfits : (match st.group with
            | none => places.extends (alloc.vec.Vec.deref st.path)
                (alloc.vec.Vec.deref (alloc.vec.Vec.new places.RawEntry)) none false
            | some g => do
                let i3 ← lift (UScalar.cast .Usize g)
                let rg ← alloc.vec.Vec.index (core.slice.index.SliceIndexUsizeSlice places.RawGroup)
                  T.groups i3
                places.extends (alloc.vec.Vec.deref st.path) (alloc.vec.Vec.deref rg.path) st.group false)
            ⦃ fits => fits = true → Extends st.path.val
              (match st.group with | some g => pathOf T g.val | none => []) (st.group.map (·.val)) false ⦄ := by
          cases hg : st.group with
          | none =>
            simp only
            apply WP.spec_mono (extends.spec _ _ none false)
            intro r hr hrt; simpa using hr hrt
          | some g =>
            simp only
            obtain ⟨-, hgl⟩ := chain_mem T _ hC g.val (by simpa [hg] using hlast)
            step as ⟨i3, hi3⟩
            step as ⟨rg, hrg⟩
            have hrgp : rg.path.val = pathOf T g.val := by
              rw [pathOf_get T g.val hgl, hrg]; simp [hi3]
            apply WP.spec_mono (extends.spec _ _ (some g) false)
            intro r hr hrt; have := hr hrt; simpa [hrgp] using this
        apply WP.spec_bind hfits
        intro fits hfit
        split
        · rename_i hf
          have hE := hfit hf
          split
          · simp
          · rename_i hpl
            have hpl' : path.val.length = st.path.val.length := by simp at hpl; agrind
            step as ⟨letters, hlet⟩
            step with frames.spec T _ path _ hch (by
              show path.val.length = (alloc.vec.Vec.deref st.path).val.length
              rw [deref_val]; exact hpl') as ⟨v, hv⟩
            intro k hk
            simp only [core.result.Result.Ok.injEq] at hk
            subst hk
            subst hsv
            refine ⟨hsl, ch.val.map (·.val), hC, by simpa using hlast, by simpa using hN, hE, hpl', ?_,
              _, rfl, by simp [hlet, vals], rfl⟩
            simpa using hv
        · simp
      · simp

/-! # Checking the tables -/

theorem same_bytes_loop.spec (a b : Slice Std.U8) (same : Bool) (i : Std.Usize)
    (hl : a.length = b.length) (hi : i.val ≤ a.length) :
    places.same_bytes_loop a b same i ⦃ r => (r = true ↔ same = true ∧
      ∀ j, i.val ≤ j → j < a.length → a.val[j]! = b.val[j]!) ⦄ := by
  unfold places.same_bytes_loop
  split
  · rename_i hs
    dsimp only
    split
    · rename_i hlt
      have hlt' : i.val < a.val.length := by simp at hlt; agrind
      have hltb : i.val < b.val.length := by simp at hl; agrind
      step as ⟨x, hx⟩
      step as ⟨y, hy⟩
      step as ⟨i4, hi4⟩
      apply WP.spec_mono (same_bytes_loop.spec a b (decide (x = y)) i4 hl (by simp [hi4]; agrind))
      intro r hr
      rw [hr]
      have hxy : (x = y) ↔ a.val[i.val]! = b.val[i.val]! := by
        rw [← slice_get_u8 _ _ hlt', ← slice_get_u8 _ _ hltb, ← hx, ← hy]
      constructor
      · intro ⟨h1, h2⟩
        refine ⟨hs, fun j hj1 hj2 => ?_⟩
        by_cases hj : j = i.val
        · subst hj; exact hxy.mp (of_decide_eq_true h1)
        · exact h2 j (by agrind) hj2
      · intro ⟨_, h2⟩
        exact ⟨decide_eq_true (hxy.mpr (h2 i.val (le_refl _) (by simpa using hlt'))),
          fun j hj1 hj2 => h2 j (by agrind) hj2⟩
    · simp only [WP.spec_ok]
      constructor
      · intro h; exact ⟨h, fun j hj1 hj2 => absurd hj2 (by simp at *; agrind)⟩
      · intro ⟨h, _⟩; exact h
  · rename_i hs
    simp only [WP.spec_ok]
    constructor
    · intro h; exact absurd h hs
    · intro ⟨h, _⟩; exact absurd h hs
termination_by a.length - i.val
decreasing_by scalar_tac

theorem same_bytes.spec (a b : Slice Std.U8) :
    places.same_bytes a b ⦃ r => (r = true ↔ a.val = b.val) ⦄ := by
  unfold places.same_bytes
  dsimp only
  split
  · rename_i hl
    simp only [WP.spec_ok]
    constructor
    · intro h; cases h
    · intro h
      have : a.len = b.len := UScalar.eq_of_val_eq (by simp [h])
      simp [this] at hl
  · rename_i hl
    have hl' : a.length = b.length := by simp at hl; agrind
    apply WP.spec_mono (same_bytes_loop.spec a b true 0#usize hl' (by simp))
    intro r hr
    rw [hr]
    constructor
    · intro ⟨_, hall⟩
      apply List.ext_getElem (by simpa using hl')
      intro j h1 h2
      have := hall j (by simp) h1
      simpa [h1, h2] using this
    · intro h
      exact ⟨rfl, fun j _ _ => by rw [h]⟩

theorem valid_step_id_loop.spec (id : Slice Std.U8) (okb : Bool) (i : Std.Usize) (hi : i.val ≤ id.length) :
    places.valid_step_id_loop id okb i ⦃ _ => True ⦄ := by
  unfold places.valid_step_id_loop
  split
  · dsimp only
    split
    · step as ⟨x, hx⟩
      step as ⟨b, hb⟩
      step as ⟨i3, hi3⟩
      exact valid_step_id_loop.spec id b i3 (by scalar_tac)
    · simp
  · simp
termination_by id.length - i.val
decreasing_by scalar_tac

theorem valid_step_id.spec (id : Slice Std.U8) : places.valid_step_id id ⦃ _ => True ⦄ := by
  unfold places.valid_step_id
  dsimp only
  split
  · simp
  · split
    · simp
    · exact valid_step_id_loop.spec id true 0#usize (by simp)

theorem group_ok.spec (T : places.RawTables) (g : Std.U32) (hg : g.val < (Gs T).length) :
    places.group_ok T g ⦃ _ => True ⦄ := by
  unfold places.group_ok
  step with chain.spec T (some g) as ⟨r, hr⟩
  cases r with
  | Err e => simp
  | Ok ch =>
    obtain ⟨hC, -⟩ := hr ch rfl
    have hch : ∀ x ∈ (alloc.vec.Vec.deref ch).val, x.val < (Gs T).length := by
      intro x hx; exact hC.1 x.val (by simp at hx ⊢; exact ⟨x, hx, rfl⟩)
    simp only
    step with nests.spec T _ hch as ⟨b, hb⟩
    split
    · step as ⟨i, hi⟩
      step as ⟨rg, hrg⟩
      exact valid_step_id.spec _
    · simp

theorem site_ok.spec (T : places.RawTables) (st : Std.U32) (hs : st.val < (Ss T).length) :
    places.site_ok T st ⦃ _ => True ⦄ := by
  unfold places.site_ok
  step as ⟨i, hi⟩
  step as ⟨site, hsite⟩
  step with chain.spec T site.group as ⟨r, hr⟩
  cases r with
  | Err e => simp
  | Ok ch =>
    obtain ⟨hC, hlast⟩ := hr ch rfl
    have hch : ∀ x ∈ (alloc.vec.Vec.deref ch).val, x.val < (Gs T).length := by
      intro x hx; exact hC.1 x.val (by simp at hx ⊢; exact ⟨x, hx, rfl⟩)
    simp only
    step with nests.spec T _ hch as ⟨b, hb⟩
    split
    · cases hg : site.group with
      | none =>
        simp only
        apply WP.spec_mono (extends.spec _ _ none false); intros; trivial
      | some g =>
        simp only
        obtain ⟨-, hgl⟩ := chain_mem T _ hC g.val (by simpa [hg] using hlast)
        step as ⟨i1, hi1⟩
        step as ⟨rg, hrg⟩
        apply WP.spec_mono (extends.spec _ _ _ false); intros; trivial
    · simp

instance : Inhabited places.RawGroup :=
  ⟨{ step_id := alloc.vec.Vec.new _, parent := none, path := alloc.vec.Vec.new _ }⟩
instance : Inhabited places.RawSite := ⟨{ group := none, ordinal := 0#u32, path := alloc.vec.Vec.new _ }⟩

/-- Groups `a` and `b` of `v` would give one key: one parent, one step ID. -/
def GClash (v : List places.RawGroup) (a b : Nat) : Prop :=
  v[a]!.parent = v[b]!.parent ∧ v[a]!.step_id.val = v[b]!.step_id.val

/-- Sites `a` and `b` of `w` would give one key: one group, one ordinal. -/
def SClash (w : List places.RawSite) (a b : Nat) : Prop :=
  w[a]!.group = w[b]!.group ∧ w[a]!.ordinal = w[b]!.ordinal

theorem check_tables_loop0_loop0.spec (v : alloc.vec.Vec places.RawGroup) (okb : Bool)
    (a b : Std.Usize) (ha : a.val < v.length) (hb : b.val ≤ a.val) :
    places.check_tables_loop0_loop0 v okb a b ⦃ r => r = true → okb = true ∧
      ∀ b', b.val ≤ b' → b' < a.val → ¬ GClash v.val a.val b' ⦄ := by
  unfold places.check_tables_loop0_loop0
  split
  · rename_i hok
    split
    · rename_i hlt
      have hlt' : b.val < a.val := by simp at hlt; agrind
      step as ⟨ga, hga⟩
      step as ⟨gb, hgb⟩
      step as ⟨b1, hb1⟩
      have hstep : (if b1 = true then
            places.same_bytes (alloc.vec.Vec.deref ga.step_id) (alloc.vec.Vec.deref gb.step_id)
          else ok false) ⦃ b2 => b2 = false → ¬ GClash v.val a.val b.val ⦄ := by
        split
        · rename_i hbt
          apply WP.spec_mono (same_bytes.spec _ _)
          intro b2 hb2 hf hc
          obtain ⟨hp, hs⟩ := hc
          have hga' : v.val[a.val]! = ga := by rw [hga]; simp [ha]
          have hgb' : v.val[b.val]! = gb := by
            rw [hgb]; simp [show b.val < v.val.length by simp at ha; agrind]
          rw [hga', hgb'] at hs
          have : b2 = true := hb2.mpr (by simpa using hs)
          simp [this] at hf
        · rename_i hbf
          simp only [WP.spec_ok]
          intro _ ⟨hp, hs⟩
          have hga' : v.val[a.val]! = ga := by rw [hga]; simp [ha]
          have hgb' : v.val[b.val]! = gb := by
            rw [hgb]; simp [show b.val < v.val.length by simp at ha; agrind]
          rw [hga', hgb'] at hp
          simp [hp] at hb1
          exact hbf hb1
      apply WP.spec_bind hstep
      intro b2 hb2
      step as ⟨b3, hb3⟩
      apply WP.spec_mono (check_tables_loop0_loop0.spec v (¬ b2) a b3 ha (by simp [hb3]; agrind))
      intro r hr hrt
      obtain ⟨hn, hall⟩ := hr hrt
      refine ⟨hok, fun b' h1 h2 => ?_⟩
      by_cases hbb : b' = b.val
      · subst hbb; exact hb2 (by simpa using hn)
      · exact hall b' (by agrind) h2
    · simp only [WP.spec_ok]
      intro h; exact ⟨h, fun b' h1 h2 => absurd h2 (by simp at *; agrind)⟩
  · rename_i hok
    simp only [WP.spec_ok]
    intro h; exact absurd h hok
termination_by a.val - b.val
decreasing_by scalar_tac

theorem check_tables_loop1_loop0.spec (w : alloc.vec.Vec places.RawSite) (okb : Bool)
    (a b : Std.Usize) (ha : a.val < w.length) (hb : b.val ≤ a.val) :
    places.check_tables_loop1_loop0 w okb a b ⦃ r => r = true → okb = true ∧
      ∀ b', b.val ≤ b' → b' < a.val → ¬ SClash w.val a.val b' ⦄ := by
  unfold places.check_tables_loop1_loop0
  split
  · rename_i hok
    split
    · rename_i hlt
      have hlt' : b.val < a.val := by simp at hlt; agrind
      step as ⟨sa, hsa⟩
      step as ⟨sb, hsb⟩
      step as ⟨b1, hb1⟩
      have hsa' : w.val[a.val]! = sa := by rw [hsa]; simp [ha]
      have hsb' : w.val[b.val]! = sb := by
        rw [hsb]; simp [show b.val < w.val.length by simp at ha; agrind]
      have hstep : (if b1 = true then ok (decide (sa.ordinal = sb.ordinal)) else ok false) ⦃ b2 =>
          b2 = false → ¬ SClash w.val a.val b.val ⦄ := by
        split
        · rename_i hbt
          simp only [WP.spec_ok]
          intro hf ⟨_, ho⟩
          rw [hsa', hsb'] at ho
          simp [ho] at hf
        · rename_i hbf
          simp only [WP.spec_ok]
          intro _ ⟨hg, _⟩
          rw [hsa', hsb'] at hg
          simp [hg] at hb1
          exact hbf hb1
      apply WP.spec_bind hstep
      intro b2 hb2
      step as ⟨b3, hb3⟩
      apply WP.spec_mono (check_tables_loop1_loop0.spec w (¬ b2) a b3 ha (by simp [hb3]; agrind))
      intro r hr hrt
      obtain ⟨hn, hall⟩ := hr hrt
      refine ⟨hok, fun b' h1 h2 => ?_⟩
      by_cases hbb : b' = b.val
      · subst hbb; exact hb2 (by simpa using hn)
      · exact hall b' (by agrind) h2
    · simp only [WP.spec_ok]
      intro h; exact ⟨h, fun b' h1 h2 => absurd h2 (by simp at *; agrind)⟩
  · rename_i hok
    simp only [WP.spec_ok]
    intro h; exact absurd h hok
termination_by a.val - b.val
decreasing_by scalar_tac

attribute [local step] UScalar.cast_inBounds_spec

theorem check_tables_loop0.spec (v : alloc.vec.Vec places.RawGroup) (w : alloc.vec.Vec places.RawSite)
    (n : Std.Usize) (okb : Bool) (a : Std.Usize) (hn : n.val = v.length) (hcap : n.val ≤ U32.max)
    (ha : a.val ≤ n.val) :
    places.check_tables_loop0 v w n okb a ⦃ r => r = true → okb = true ∧
      ∀ a', a.val ≤ a' → a' < n.val → ∀ b', b' < a' → ¬ GClash v.val a' b' ⦄ := by
  unfold places.check_tables_loop0
  split
  · rename_i hok
    split
    · rename_i hlt
      have hlt' : a.val < n.val := by simp at hlt; agrind
      step as ⟨i, hi⟩
      step with group_ok.spec { groups := v, sites := w } i (by simp [hi]; agrind) as ⟨ok2, _hok2⟩
      step with check_tables_loop0_loop0.spec v ok2 a 0#usize (by agrind) (by simp) as ⟨ok3, hok3⟩
      step as ⟨a1, ha1⟩
      apply WP.spec_mono (check_tables_loop0.spec v w n ok3 a1 hn hcap (by simp [ha1]; agrind))
      intro r hr hrt
      obtain ⟨h3, hall⟩ := hr hrt
      obtain ⟨-, hpairs⟩ := hok3 h3
      refine ⟨hok, fun a' h1 h2 b' hb' => ?_⟩
      by_cases haa : a' = a.val
      · subst haa; exact hpairs b' (by simp) hb'
      · exact hall a' (by agrind) h2 b' hb'
    · simp only [WP.spec_ok]
      intro h; exact ⟨h, fun a' h1 h2 => absurd h2 (by simp at *; agrind)⟩
  · rename_i hok
    simp only [WP.spec_ok]
    intro h; exact absurd h hok
termination_by n.val - a.val
decreasing_by scalar_tac

theorem check_tables_loop1.spec (v : alloc.vec.Vec places.RawGroup) (w : alloc.vec.Vec places.RawSite)
    (m : Std.Usize) (okb : Bool) (a : Std.Usize) (hm : m.val = w.length) (hcap : m.val ≤ U32.max)
    (ha : a.val ≤ m.val) :
    places.check_tables_loop1 v w m okb a ⦃ r => r = true → okb = true ∧
      ∀ a', a.val ≤ a' → a' < m.val → ∀ b', b' < a' → ¬ SClash w.val a' b' ⦄ := by
  unfold places.check_tables_loop1
  split
  · rename_i hok
    split
    · rename_i hlt
      have hlt' : a.val < m.val := by simp at hlt; agrind
      step as ⟨i, hi⟩
      step with site_ok.spec { groups := v, sites := w } i (by simp [hi]; agrind) as ⟨ok2, _hok2⟩
      step with check_tables_loop1_loop0.spec w ok2 a 0#usize (by agrind) (by simp) as ⟨ok3, hok3⟩
      step as ⟨a1, ha1⟩
      apply WP.spec_mono (check_tables_loop1.spec v w m ok3 a1 hm hcap (by simp [ha1]; agrind))
      intro r hr hrt
      obtain ⟨h3, hall⟩ := hr hrt
      obtain ⟨-, hpairs⟩ := hok3 h3
      refine ⟨hok, fun a' h1 h2 b' hb' => ?_⟩
      by_cases haa : a' = a.val
      · subst haa; exact hpairs b' (by simp) hb'
      · exact hall a' (by agrind) h2 b' hb'
    · simp only [WP.spec_ok]
      intro h; exact ⟨h, fun a' h1 h2 => absurd h2 (by simp at *; agrind)⟩
  · rename_i hok
    simp only [WP.spec_ok]
    intro h; exact absurd h hok
termination_by m.val - a.val
decreasing_by scalar_tac

theorem parentOf_get (T : places.RawTables) (a : Nat) (h : a < (Gs T).length) :
    parentOf T a = ((Gs T)[a]).parent.map (·.val) := by
  simp [parentOf, h]

theorem option_map_val_inj (x y : Option Std.U32) (h : x.map (·.val) = y.map (·.val)) : x = y := by
  cases x <;> cases y <;> simp_all
  exact UScalar.eq_of_val_eq h

/-- **`check_tables` passing means the tables keep the rules.** -/
theorem check_tables.spec (T : places.RawTables) :
    places.check_tables T ⦃ r => r = true → Unique T ⦄ := by
  unfold places.check_tables
  dsimp only
  step as ⟨i, hi⟩
  · simp only [core.num.U32.MAX]; simp [U32.rMax]; scalar_tac
  split
  · simp
  · rename_i hn
    step as ⟨i1, hi1⟩
    split
    · simp
    · rename_i hm
      have hncap : T.groups.val.length ≤ U32.max := by
        simp [hi, U32.rMax] at hn; agrind
      have hmcap : T.sites.val.length ≤ U32.max := by
        simp [hi1, U32.rMax] at hm; agrind
      step with check_tables_loop0.spec T.groups T.sites (alloc.vec.Vec.len T.groups) true 0#usize (by simp) (by simpa using hncap)
        (by simp) as ⟨ok1, hok1⟩
      apply WP.spec_mono (check_tables_loop1.spec T.groups T.sites (alloc.vec.Vec.len T.sites) ok1 0#usize (by simp)
        (by simpa using hmcap) (by simp))
      intro r hr hrt
      obtain ⟨h1, hsites⟩ := hr hrt
      have hgroups := hok1 h1
      constructor
      · intro a b ha hb hp hs
        by_contra hne
        have hclash : ∀ x y, x < (Gs T).length → y < (Gs T).length →
            parentOf T x = parentOf T y → stepIdOf T x = stepIdOf T y → GClash T.groups.val x y := by
          intro x y hx hy hpx hsx
          rw [parentOf_get T x hx, parentOf_get T y hy] at hpx
          rw [stepIdOf_get T x hx, stepIdOf_get T y hy] at hsx
          refine ⟨?_, ?_⟩
          · simp [hx, hy]; exact option_map_val_inj _ _ hpx
          · simp [hx, hy]; exact hsx
        rcases Nat.lt_or_gt_of_ne hne with hlt | hgt
        · exact hgroups b (by simp) (by simpa using hb) a hlt (hclash b a hb ha hp.symm hs.symm)
        · exact hgroups a (by simp) (by simpa using ha) b hgt (hclash a b ha hb hp hs)
      · intro a b ha hb hg ho
        by_contra hne
        have hclash : ∀ x y (hx : x < (Ss T).length) (hy : y < (Ss T).length),
            (Ss T)[x].group = (Ss T)[y].group → (Ss T)[x].ordinal = (Ss T)[y].ordinal →
            SClash T.sites.val x y := by
          intro x y hx hy hgx hox
          exact ⟨by simpa [hx, hy] using hgx, by simpa [hx, hy] using hox⟩
        rcases Nat.lt_or_gt_of_ne hne with hlt | hgt
        · exact hsites b (by simp) (by simpa using hb) a hlt (hclash b a hb ha hg.symm ho.symm)
        · exact hsites a (by simp) (by simpa using ha) b hgt (hclash a b ha hb hg ho)

/-! # Distinct places, distinct keys -/

/-- Under the rules, a chain is fixed by its step IDs: outermost first, each step is the only one
of its ID directly inside the one before. -/
theorem chain_unique (T : places.RawTables) (hU : Unique T) (C1 C2 : List Nat)
    (h1 : IsChain T C1) (h2 : IsChain T C2) (hs : C1.map (stepIdOf T) = C2.map (stepIdOf T)) :
    C1 = C2 := by
  have hl : C1.length = C2.length := by simpa using congrArg List.length hs
  have hget : ∀ i (ha : i < C1.length), C1[i] = C2[i]'(by agrind) := by
    intro i
    induction i with
    | zero =>
      intro ha
      have hsi : stepIdOf T C1[0] = stepIdOf T C2[0] := by
        have := congrArg (fun l => l[0]?) hs
        simpa [ha, show 0 < C2.length by agrind] using this
      exact hU.1 _ _ (h1.1 _ (List.getElem_mem _)) (h2.1 _ (List.getElem_mem _))
        (by rw [h1.2.1 ha, h2.2.1 (by agrind)]) hsi
    | succ i ih =>
      intro ha
      have hsi : stepIdOf T C1[i + 1] = stepIdOf T C2[i + 1] := by
        have := congrArg (fun l => l[i + 1]?) hs
        simpa [ha, show i + 1 < C2.length by agrind] using this
      have hp : parentOf T C1[i + 1] = parentOf T C2[i + 1] := by
        rw [h1.2.2 i ha, h2.2.2 i (by agrind), ih (by agrind)]
      exact hU.1 _ _ (h1.1 _ (List.getElem_mem _)) (h2.1 _ (List.getElem_mem _)) hp hsi
  exact List.ext_getElem hl (fun i ha _ => hget i ha)

theorem entryOwner_some (e : places.RawEntry) (o : Nat) (h : entryOwner e = some o) :
    ∃ x : Std.U32, e = .Pass x ∧ x.val = o := by
  cases e <;> simp_all [entryOwner]

/-- In nested tables, a group's path counts passes only of the groups around it. -/
theorem owners_before (T : places.RawTables) (C : List Nat) (hN : Nests T C) :
    ∀ k (hk : k < C.length) j o, j < (pathOf T C[k]).length →
      entryOwner (pathOf T C[k])[j]! = some o → o ∈ C.take k := by
  intro k
  induction k with
  | zero =>
    intro hk j o hj ho
    obtain ⟨-, -, hrest⟩ := hN 0 hk
    obtain ⟨x, hx, rfl⟩ := entryOwner_some _ _ ho
    have := (hrest j (by simp) hj).2 x hx
    simp at this
  | succ k ih =>
    intro hk j o hj ho
    obtain ⟨hlb, hbase, hrest⟩ := hN (k + 1) hk
    simp only [Nat.add_one_ne_zero, ite_false, Nat.add_sub_cancel] at hlb hbase hrest
    by_cases hjb : j < (pathOf T C[k]).length
    · rw [hbase j hjb] at ho
      have := ih (by agrind) j o hjb ho
      exact List.take_subset_take_left _ (by agrind) this
    · obtain ⟨x, hx, rfl⟩ := entryOwner_some _ _ ho
      have := (hrest j (by agrind) hj).2 x hx
      simp only [Option.some.injEq] at this
      rw [← this]
      exact List.mem_take_iff_getElem.mpr ⟨k, by simp; agrind, rfl⟩

/-- Paths that give every group the same passes agree at every pass entry. -/
theorem passes_agree (C : List Nat) :
    ∀ (es : List places.RawEntry) (p q : List Std.U32), p.length = es.length → q.length = es.length →
      (∀ j o, j < es.length → entryOwner es[j]! = some o → o ∈ C) →
      (∀ c ∈ C, passesOf es p c = passesOf es q c) → SamePasses es p q := by
  intro es
  induction es with
  | nil => intro p q hp hq _ _; exact ⟨hp, hq, fun j hj => absurd hj (by simp)⟩
  | cons e es ih =>
    intro p q hp hq hown heq
    obtain ⟨x, p', rfl⟩ : ∃ x p', p = x :: p' := by
      cases p with
      | nil => simp at hp
      | cons x p' => exact ⟨x, p', rfl⟩
    obtain ⟨y, q', rfl⟩ : ∃ y q', q = y :: q' := by
      cases q with
      | nil => simp at hq
      | cons y q' => exact ⟨y, q', rfl⟩
    simp only [List.length_cons, Nat.add_right_cancel_iff] at hp hq
    -- the heads agree where the first entry is a pass, and the tails give the same passes
    have hsplit : ∀ c ∈ C, ((if entryOwner e = some c then [x] else []) = (if entryOwner e = some c then [y] else [])) ∧
        passesOf es p' c = passesOf es q' c := by
      intro c hc
      have := heq c hc
      simp only [passesOf] at this
      split at this
      · simp only [List.singleton_append, List.cons.injEq] at this
        rename_i h; simp [h, this.1, this.2]
      · rename_i h; simp [h] at this ⊢; exact this
    have htail := ih p' q' hp hq (fun j o hj ho => hown (j + 1) o (by simp; agrind) (by simpa using ho))
      (fun c hc => (hsplit c hc).2)
    refine ⟨by simp [hp], by simp [hq], fun j hj hsome => ?_⟩
    cases j with
    | zero =>
      simp at hsome ⊢
      obtain ⟨o, ho⟩ := Option.isSome_iff_exists.mp hsome
      have hoC := hown 0 o (by simp) (by simpa using ho)
      have := (hsplit o hoC).1
      simp [ho] at this
      exact this
    | succ j =>
      have := htail.2.2 j (by simp at hj; agrind) (by simpa using hsome)
      simpa using this

theorem frames_eq_chain (T : places.RawTables) (hU : Unique T) (C1 C2 : List Nat)
    (h1 : IsChain T C1) (h2 : IsChain T C2) (es1 es2 : List places.RawEntry) (p1 p2 : List Std.U32)
    (hf : framesOf T C1 es1 p1 = framesOf T C2 es2 p2) :
    C1 = C2 ∧ ∀ c ∈ C1, passesOf es1 p1 c = passesOf es2 p2 c := by
  have hs : C1.map (stepIdOf T) = C2.map (stepIdOf T) := by
    have := congrArg (List.map Prod.fst) hf
    simpa [framesOf, Function.comp_def] using this
  have hC := chain_unique T hU C1 C2 h1 h2 hs
  subst hC
  refine ⟨rfl, fun c hc => ?_⟩
  have := congrArg (List.map Prod.snd) hf
  simp only [framesOf, List.map_map, Function.comp_def] at this
  have hi := List.map_inj_left.mp this c hc
  exact hi

/-- **Distinct groups, or one group at paths that differ at a pass, have distinct keys.** -/
theorem group_keys_distinct (T : places.RawTables) (hU : Unique T) (g1 g2 : Nat)
    (p1 p2 : List Std.U32) (r1 r2 : Option codec.RawRecord) (k : codec.RawKey)
    (h1 : GroupKeyIs T g1 p1 r1 k) (h2 : GroupKeyIs T g2 p2 r2 k) :
    g1 = g2 ∧ r1 = r2 ∧ SamePasses (pathOf T g1) p1 p2 := by
  obtain ⟨-, C1, hC1, hl1, hN1, hpl1, hf1, hr1⟩ := h1
  obtain ⟨-, C2, hC2, hl2, hN2, hpl2, hf2, hr2⟩ := h2
  obtain ⟨hC, hpass⟩ := frames_eq_chain T hU C1 C2 hC1 hC2 _ _ p1 p2 (by rw [← hf1, ← hf2])
  subst hC
  have hg : g1 = g2 := by rw [hl1] at hl2; simpa using hl2
  subst hg
  refine ⟨rfl, by rw [← hr1, ← hr2], ?_⟩
  -- every pass of the group's path is a group of the chain
  have hne : C1 ≠ [] := by intro h; simp [h] at hl1
  have hlast : C1[C1.length - 1]'(by have := List.length_pos_of_ne_nil hne; agrind) = g1 := by
    rw [← List.getLast_eq_getElem hne]; simpa [List.getLast?_eq_getLast hne] using hl1
  apply passes_agree C1 (pathOf T g1) p1 p2 hpl1 hpl2 _ hpass
  intro j o hj ho
  have := owners_before T C1 hN1 (C1.length - 1) (by have := List.length_pos_of_ne_nil hne; agrind)
    j o (by rw [hlast]; exact hj) (by rw [hlast]; exact ho)
  exact List.mem_of_mem_take this

/-- **Distinct sites, or one site at paths that differ at a pass, have distinct keys.** -/
theorem site_keys_distinct (T : places.RawTables) (hU : Unique T) (s1 s2 : Nat)
    (p1 p2 : List Std.U32) (k : codec.RawKey)
    (h1 : SiteKeyIs T s1 p1 k) (h2 : SiteKeyIs T s2 p2 k) :
    s1 = s2 ∧ SamePasses (Ss T)[s1]!.path.val p1 p2 := by
  obtain ⟨hs1, C1, hC1, hl1, hN1, hE1, hpl1, hf1, r, hr, -, hord1⟩ := h1
  obtain ⟨hs2, C2, hC2, hl2, hN2, hE2, hpl2, hf2, r', hr', -, hord2⟩ := h2
  obtain ⟨hC, hpass⟩ := frames_eq_chain T hU C1 C2 hC1 hC2 _ _ p1 p2 (by rw [← hf1, ← hf2])
  subst hC
  have hgr : (Ss T)[s1].group = (Ss T)[s2].group := option_map_val_inj _ _ (by rw [← hl1, ← hl2])
  have hor : (Ss T)[s1].ordinal = (Ss T)[s2].ordinal := by
    rw [hr] at hr'; simp only [Option.some.injEq] at hr'; subst hr'
    rw [hord1] at hord2; simpa using hord2
  have hs := hU.2 s1 s2 hs1 hs2 hgr hor
  subst hs
  refine ⟨rfl, ?_⟩
  have hget : (Ss T)[s1]! = (Ss T)[s1] := by simp [hs1]
  rw [hget]
  apply passes_agree C1 _ p1 p2 hpl1 hpl2 _ hpass
  intro j o hj ho
  obtain ⟨hlb, hbase, hrest⟩ := hE1
  cases hg : (Ss T)[s1].group with
  | none =>
    simp only [hg] at hbase hrest
    obtain ⟨x, hx, rfl⟩ := entryOwner_some _ _ ho
    have := (hrest j (by simp) hj).2 x hx
    simp at this
  | some g =>
    simp only [hg] at hbase hrest hl1
    have hne : C1 ≠ [] := by intro h; simp [h] at hl1
    have hlast : C1[C1.length - 1]'(by have := List.length_pos_of_ne_nil hne; agrind) = g.val := by
      rw [← List.getLast_eq_getElem hne]; simpa [List.getLast?_eq_getLast hne] using hl1
    by_cases hjb : j < (pathOf T g.val).length
    · rw [hbase j hjb] at ho
      have := owners_before T C1 hN1 (C1.length - 1) (by have := List.length_pos_of_ne_nil hne; agrind)
        j o (by rw [hlast]; exact hjb) (by rw [hlast]; exact ho)
      exact List.mem_of_mem_take this
    · obtain ⟨x, hx, rfl⟩ := entryOwner_some _ _ ho
      have := (hrest j (by agrind) hj).2 x hx
      simp only [Option.map_some, Option.some.injEq] at this
      rw [← this, ← hlast]
      exact List.getElem_mem _

/-- **A group's key is never a site's.** -/
theorem group_site_keys_distinct (T : places.RawTables) (g s : Nat) (p q : List Std.U32)
    (r : Option codec.RawRecord) (k : codec.RawKey)
    (h1 : GroupKeyIs T g p r k) (h2 : SiteKeyIs T s q k) : False := by
  obtain ⟨hne, -, -, -, -, -, -, hr⟩ := h1
  obtain ⟨-, -, -, -, -, -, -, -, r', hr', hv, -⟩ := h2
  exact hne ⟨r', by rw [← hr, hr'], hv⟩

theorem of_spec_eq {α : Type} {m : Result α} {P : α → Prop} {v : α} (h : m ⦃ P ⦄) (he : m = ok v) :
    P v := by
  rw [he] at h; simpa using h

/-- **Tables `check_tables` passes give every place a key of its own.** Two groups' keys are equal
only for one group, one record, and paths that agree at every pass; two sites' keys only for one
site and such paths; and no group's key is a site's. Paths may differ only in the numbers of
parallel bodies, which name no place: each body is a step of its own. -/
theorem places_have_keys_of_their_own (T : places.RawTables) (hT : places.check_tables T = ok true) :
    (∀ (g1 g2 : Std.U32) (p1 p2 : Slice Std.U32) (r1 r2 : Option codec.RawRecord) (k : codec.RawKey),
      places.group_key T g1 p1 r1 = ok (.Ok k) → places.group_key T g2 p2 r2 = ok (.Ok k) →
      g1 = g2 ∧ r1 = r2 ∧ SamePasses (pathOf T g1.val) p1.val p2.val) ∧
    (∀ (s1 s2 : Std.U32) (p1 p2 : Slice Std.U32) (k : codec.RawKey),
      places.site_key T s1 p1 = ok (.Ok k) → places.site_key T s2 p2 = ok (.Ok k) →
      s1 = s2 ∧ SamePasses (Ss T)[s1.val]!.path.val p1.val p2.val) ∧
    (∀ (g s : Std.U32) (p q : Slice Std.U32) (r : Option codec.RawRecord) (k : codec.RawKey),
      places.group_key T g p r = ok (.Ok k) → places.site_key T s q = ok (.Ok k) → False) := by
  have hU : Unique T := of_spec_eq (check_tables.spec T) hT rfl
  refine ⟨?_, ?_, ?_⟩
  · intro g1 g2 p1 p2 r1 r2 k h1 h2
    have k1 := of_spec_eq (group_key.spec T g1 p1 r1) h1 k rfl
    have k2 := of_spec_eq (group_key.spec T g2 p2 r2) h2 k rfl
    obtain ⟨hg, hr, hp⟩ := group_keys_distinct T hU _ _ _ _ _ _ k k1 k2
    exact ⟨UScalar.eq_of_val_eq hg, hr, hp⟩
  · intro s1 s2 p1 p2 k h1 h2
    have k1 := of_spec_eq (site_key.spec T s1 p1) h1 k rfl
    have k2 := of_spec_eq (site_key.spec T s2 p2) h2 k rfl
    obtain ⟨hs, hp⟩ := site_keys_distinct T hU _ _ _ _ k k1 k2
    exact ⟨UScalar.eq_of_val_eq hs, hp⟩
  · intro g s p q r k h1 h2
    exact group_site_keys_distinct T _ _ _ _ _ k
      (of_spec_eq (group_key.spec T g p r) h1 k rfl) (of_spec_eq (site_key.spec T s q) h2 k rfl)

/-- A group's key has a frame: its chain ends in the group, and there is a frame for each group
of the chain. -/
theorem group_key_has_frame (T : places.RawTables) (g : Nat) (path : List Std.U32)
    (rec : Option codec.RawRecord) (k : codec.RawKey) (h : GroupKeyIs T g path rec k) :
    k.frames.val ≠ [] := by
  obtain ⟨-, ch, -, hlast, -, -, hfr, -⟩ := h
  intro he
  have hlen := congrArg List.length hfr
  rw [he] at hlen
  cases ch with
  | nil => simp at hlast
  | cons _ _ => simp [framesOf] at hlen

/-- **The run's records have keys of their own**, whatever the tables: no group's key and no
site's key is a record of the run's, and two records of the run have one key only if they are
one record. -/
theorem run_keys_of_their_own (T : places.RawTables) :
    (∀ (g : Std.U32) (p : Slice Std.U32) (rec : Option codec.RawRecord) (r : codec.RawRecord)
        (k : codec.RawKey),
      places.group_key T g p rec = ok (.Ok k) → places.run_key r = ok (.Ok k) → False) ∧
    (∀ (s : Std.U32) (p : Slice Std.U32) (r : codec.RawRecord) (k : codec.RawKey),
      places.site_key T s p = ok (.Ok k) → places.run_key r = ok (.Ok k) → False) ∧
    (∀ (r1 r2 : codec.RawRecord) (k : codec.RawKey),
      places.run_key r1 = ok (.Ok k) → places.run_key r2 = ok (.Ok k) → r1 = r2) := by
  refine ⟨?_, ?_, ?_⟩
  · intro g p rec r k h1 h2
    exact group_key_has_frame T _ _ _ k (of_spec_eq (group_key.spec T g p rec) h1 k rfl)
      (of_spec_eq (run_key.spec r) h2 k rfl).2.1
  · intro s p r k h1 h2
    obtain ⟨-, -, -, -, -, -, -, -, r', hr', hv, -⟩ := of_spec_eq (site_key.spec T s p) h1 k rfl
    obtain ⟨hne, -, hrec⟩ := of_spec_eq (run_key.spec r) h2 k rfl
    rw [hrec] at hr'
    cases hr'
    exact hne ⟨r, rfl, hv⟩
  · intro r1 r2 k h1 h2
    have h := (of_spec_eq (run_key.spec r1) h1 k rfl).2.2
    rw [(of_spec_eq (run_key.spec r2) h2 k rfl).2.2] at h
    exact (Option.some.inj h).symm

/-! # Pair keys (`_c`, `<step>_c`, `<each>~<i>_c`) -/

/-- Like `framesOf`, appending `item` to the innermost frame's passes. -/
def framesOfWithItem (T : places.RawTables) (ch : List Nat) (es : List places.RawEntry)
    (path : List Std.U32) (item : Std.U32) : List (List Std.U8 × List Std.U32) :=
  match ch with
  | [] => []
  | [c] => [(stepIdOf T c, passesOf es path c ++ [item])]
  | c :: cs => (stepIdOf T c, passesOf es path c) :: framesOfWithItem T cs es path item

/-- `k` is the pair key `pair_key` makes of `(group, path, item)`. -/
def PairKeyIs (T : places.RawTables) (group : Option Nat) (path : List Std.U32)
    (item : Option Std.U32) (k : codec.RawKey) : Prop :=
  (match group with
  | none => path = [] ∧ item = none ∧ k.frames.val = []
  | some g => ∃ ch, IsChain T ch ∧ ch.getLast? = some g ∧ Nests T ch ∧
      path.length = (pathOf T g).length ∧
      k.frames.val.map frameView = match item with
        | none => framesOf T ch (pathOf T g) path
        | some idx => framesOfWithItem T ch (pathOf T g) path idx) ∧
  ∃ r, k.record = some r ∧ vals r.letters.val = [99] ∧ r.number = none

theorem frames_with_item_loop0_loop0.spec (path : Slice Std.U32) (es : Slice places.RawEntry)
    (id : Std.U32) (passes : alloc.vec.Vec Std.U32) (j : Std.Usize)
    (hl : path.length = es.length) (hj : j.val ≤ es.length)
    (hb : passes.length + (es.length - j.val) ≤ Usize.max) :
    places.frames_with_item_loop0_loop0 path es id passes j ⦃ ps =>
      ps.val = passes.val ++ passesOf (es.val.drop j.val) (path.val.drop j.val) id.val ⦄ := by
  unfold places.frames_with_item_loop0_loop0
  dsimp only
  split
  · rename_i hlt
    have hlt' : j.val < es.val.length := by simp at hlt; agrind
    step as ⟨e, he⟩
    step as ⟨b, hb2⟩
    have hd := passesOf_drop es.val path.val id.val j.val (by simpa using hl) hlt'
    split
    · rename_i hbt
      step as ⟨p, hp⟩
      step as ⟨passes1, hp1⟩
      step as ⟨j1, hj1⟩
      apply WP.spec_mono (frames_with_item_loop0_loop0.spec path es id passes1 j1 hl
        (by simp [hj1]; agrind) (by simp [hp1, hj1]; simp at hb; agrind))
      intro ps hps
      rw [hps, hp1, hd, hj1, ← he, hp]
      have : entryOwner e = some id.val := by simpa [hbt] using hb2
      simp [this]
    · rename_i hbt
      step as ⟨j1, hj1⟩
      apply WP.spec_mono (frames_with_item_loop0_loop0.spec path es id passes j1 hl
        (by simp [hj1]; agrind) (by simp [hj1]; simp at hb; agrind))
      intro ps hps
      rw [hps, hd, hj1, ← he]
      have : ¬ entryOwner e = some id.val := by simpa [hbt] using hb2
      simp [this]
  · rename_i hge
    have : es.val.length ≤ j.val := by simp at hge; agrind
    simp [List.drop_eq_nil_of_le this, passesOf]
termination_by es.length - j.val
decreasing_by
  · scalar_tac
  · scalar_tac

theorem passesOf_length_le (es : List places.RawEntry) (path : List Std.U32) (id : Nat) :
    (passesOf es path id).length ≤ es.length := by
  induction es generalizing path with
  | nil => simp [passesOf]
  | cons e es ih =>
    cases path with
    | nil => simp [passesOf]
    | cons p ps =>
      simp only [passesOf, List.length_append, List.length_cons]
      have := ih ps
      split <;> simp <;> agrind

theorem frames_with_item_loop0.spec (T : places.RawTables) (ch path : Slice Std.U32)
    (es : Slice places.RawEntry) (item : Std.U32) (fs : alloc.vec.Vec codec.RawFrame)
    (c : Std.Usize) (hch : ∀ x ∈ ch.val, x.val < (Gs T).length)
    (hl : path.length = es.length) (hc : c.val ≤ ch.length)
    (hb : fs.length + (ch.length - c.val) ≤ Usize.max)
    (hroom : ∀ hne : 0 < ch.val.length,
      passesOf es.val path.val (ch.val[ch.val.length - 1]'(by agrind)).val = []) :
    places.frames_with_item_loop0 T ch path es item fs c ⦃ out =>
      out.val.map frameView = fs.val.map frameView ++
        framesOfWithItem T ((ch.val.map (·.val)).drop c.val) es.val path.val item ⦄ := by
  unfold places.frames_with_item_loop0
  dsimp only
  split
  · rename_i hlt
    have hlt' : c.val < ch.val.length := by simp at hlt; agrind
    step as ⟨id, hid⟩
    have hidl : id.val < (Gs T).length := by rw [hid]; exact hch _ (List.getElem_mem _)
    step with frames_with_item_loop0_loop0.spec path es id (alloc.vec.Vec.new Std.U32) 0#usize hl
      (by simp) (by simp) as ⟨passes, hps⟩
    step as ⟨i1, hi1⟩
    have hpasses1 : (if i1 = ch.len then alloc.vec.Vec.push passes item else ok passes) ⦃ ps1 =>
        ps1.val = passes.val ++ (if c.val + 1 = ch.val.length then [item] else []) ⦄ := by
      split
      · rename_i heq
        have hc1 : c.val + 1 = ch.val.length := by
          have := congrArg UScalar.val heq; simp [hi1] at this; exact this
        have hp_nil : passes.length = 0 := by
          have h0 := hroom (by agrind)
          have hid_last : id = ch.val[ch.val.length - 1]'(by agrind) := by
            rw [hid]; congr 1; agrind
          rw [← hid_last] at h0
          have hps' : passes.val = [] := by simpa [h0] using hps
          simp [alloc.vec.Vec.length, hps']
        step as ⟨ps1, hps1_step⟩
        simp [hc1, hps1_step]
      · rename_i hne
        have hc1 : c.val + 1 ≠ ch.val.length := by
          intro h; apply hne; exact UScalar.eq_of_val_eq (by simp [hi1, h])
        simp [hc1]
    apply WP.spec_bind hpasses1
    intro passes1 hps1
    step as ⟨i3, hi3⟩
    step as ⟨rg, hrg⟩
    step as ⟨sid, hsid⟩
    step as ⟨fs1, hf1⟩
    apply WP.spec_mono (frames_with_item_loop0.spec T ch path es item fs1 i1 hch hl
      (by simp [hi1]; agrind) (by simp [hf1, hi1]; simp at hb; agrind) hroom)
    intro out hout
    rw [hout, hf1]
    have hd : (ch.val.map (·.val)).drop c.val =
        id.val :: (ch.val.map (·.val)).drop (c.val + 1) := by
      rw [List.drop_eq_getElem_cons (by simpa using hlt')]
      simp [hid]
    rw [hd, hi1]
    cases htail : (ch.val.map (·.val)).drop (c.val + 1) with
    | nil =>
      have hc_end : c.val + 1 = ch.val.length := by
        have := congrArg List.length htail
        simp at this
        agrind
      simp only [framesOfWithItem, List.map_cons, List.map_append, List.map_nil,
        List.append_assoc, List.singleton_append]
      congr 2
      simp only [frameView, hsid, hrg, hi3, hps1, hps, hc_end, ite_true]
      rw [stepIdOf_get T id.val hidl]
      simp
    | cons y ys =>
      have hc_mid : c.val + 1 ≠ ch.val.length := by
        intro h; have := congrArg List.length htail; simp [h] at this
      simp only [framesOfWithItem, List.map_cons, List.map_append, List.map_nil,
        List.append_assoc, List.singleton_append]
      congr 2
      simp only [frameView, hsid, hrg, hi3, hps1, hps, hc_mid, ite_false]
      rw [stepIdOf_get T id.val hidl]
      simp
  · rename_i hge
    have : ch.val.length ≤ c.val := by simp at hge; agrind
    rw [List.drop_eq_nil_of_le (by simpa using this)]
    simp [framesOfWithItem]
termination_by ch.length - c.val
decreasing_by scalar_tac

theorem frames_with_item.spec (T : places.RawTables) (ch path : Slice Std.U32)
    (es : Slice places.RawEntry) (item : Std.U32)
    (hch : ∀ x ∈ ch.val, x.val < (Gs T).length) (hl : path.length = es.length)
    (hroom : ∀ hne : 0 < ch.val.length,
      passesOf es.val path.val (ch.val[ch.val.length - 1]'(by agrind)).val = []) :
    places.frames_with_item T ch path es item ⦃ fs =>
      fs.val.map frameView = framesOfWithItem T (ch.val.map (·.val)) es.val path.val item ⦄ := by
  unfold places.frames_with_item
  apply WP.spec_mono (frames_with_item_loop0.spec T ch path es item _ 0#usize hch hl (by simp) (by simp) hroom)
  intro fs hfs
  simpa using hfs

/-- Every chain is duplicate-free: `ch[0]` has no parent while `ch[i + 1]` has parent `ch[i]`. -/
theorem isChain_nodup (T : places.RawTables) (ch : List Nat) (hC : IsChain T ch) : ch.Nodup := by
  rw [List.nodup_iff_getElem?_ne_getElem?]
  intro i j hij hj
  have hne : ∀ i j (hi : i < ch.length) (hj : j < ch.length), i < j → ch[i] ≠ ch[j] := by
    intro i
    induction i with
    | zero =>
      intro j _ hj hlt heq
      obtain ⟨j', rfl⟩ := Nat.exists_eq_succ_of_ne_zero (by agrind : j ≠ 0)
      have h0 := hC.2.1 (by agrind)
      have hs := hC.2.2 j' hj
      rw [← heq, h0] at hs
      cases hs
    | succ i ih =>
      intro j hi hj hlt heq
      obtain ⟨j', rfl⟩ := Nat.exists_eq_succ_of_ne_zero (by agrind : j ≠ 0)
      have hp1 := hC.2.2 i hi
      have hp2 := hC.2.2 j' hj
      rw [← heq, hp1] at hp2
      simp only [Option.some.injEq] at hp2
      exact ih j' (by agrind) (by agrind) (by agrind) hp2
  simp [List.getElem?_eq_getElem (by agrind : i < ch.length), List.getElem?_eq_getElem hj]
  exact hne i j (by agrind) hj hij

theorem passesOf_eq_nil_of_no_owner (es : List places.RawEntry) (path : List Std.U32) (g : Nat)
    (hpl : path.length = es.length) (hno : ∀ j, j < es.length → entryOwner es[j]! ≠ some g) :
    passesOf es path g = [] := by
  induction es generalizing path with
  | nil => simp [passesOf]
  | cons e es ih =>
    cases path with
    | nil => simp at hpl
    | cons p ps =>
      have h0 := hno 0 (by simp)
      simp only [List.getElem!_cons_zero] at h0
      simp only [passesOf, h0, ite_false, List.nil_append]
      exact ih ps (by simp at hpl; exact hpl)
        (fun j hj ho => hno (j + 1) (by simp at hj ⊢; agrind) (by simpa using ho))

/-- A group does not count passes of itself in its own path. -/
theorem passesOf_self_eq_nil (T : places.RawTables) (ch : List Nat) (hC : IsChain T ch)
    (g : Nat) (hlast : ch.getLast? = some g) (hN : Nests T ch) (path : List Std.U32)
    (hpl : path.length = (pathOf T g).length) :
    passesOf (pathOf T g) path g = [] := by
  have hne : ch ≠ [] := by intro h; simp [h] at hlast
  have hpos : 0 < ch.length := List.length_pos_of_ne_nil hne
  have hg_eq : ch[ch.length - 1]'(by agrind) = g := by
    rw [← List.getLast_eq_getElem hne]; simpa [List.getLast?_eq_some_getLast hne] using hlast
  have hnot : g ∉ ch.take (ch.length - 1) := by
    intro hmem
    obtain ⟨k, hk, hgk⟩ := List.mem_take_iff_getElem.mp hmem
    have hnd := isChain_nodup T ch hC
    have hlt : k < ch.length - 1 := by agrind
    have := (List.nodup_iff_injective_getElem.mp hnd)
      (a₁ := ⟨k, by agrind⟩) (a₂ := ⟨ch.length - 1, by agrind⟩) (by simpa [hg_eq] using hgk)
    simp at this; agrind
  have hno : ∀ j, j < (pathOf T g).length → entryOwner (pathOf T g)[j]! ≠ some g := by
    intro j hj ho
    have := owners_before T ch hN (ch.length - 1) (by agrind) j g (by rw [hg_eq]; exact hj)
      (by rw [hg_eq]; exact ho)
    exact hnot this
  exact passesOf_eq_nil_of_no_owner (pathOf T g) path g hpl hno

/-- `pair_key` makes the key `PairKeyIs` describes. -/
theorem pair_key.spec (T : places.RawTables) (group : Option Std.U32) (path : Slice Std.U32)
    (item : Option Std.U32) :
    places.pair_key T group path item ⦃ r => ∀ k, r = .Ok k →
      PairKeyIs T (group.map (·.val)) path.val item k ⦄ := by
  unfold places.pair_key
  cases group with
  | none =>
    simp only
    split
    · simp
    · rename_i hp0
      have hp_nil : path.val = [] := by simpa using hp0
      cases item with
      | some idx => simp
      | none =>
        simp only
        step as ⟨letters, hlet⟩
        intro k hk
        simp only [core.result.Result.Ok.injEq] at hk
        subst hk
        refine ⟨⟨hp_nil, rfl, rfl⟩, _, rfl, by simp [hlet, vals], rfl⟩
  | some g =>
    simp only
    step with chain.spec T (some g) as ⟨r, hr⟩
    cases r with
    | Err e => simp
    | Ok ch =>
      obtain ⟨hC, hlast⟩ := hr ch rfl
      have hch : ∀ x ∈ (alloc.vec.Vec.deref ch).val, x.val < (Gs T).length := by
        intro x hx; exact hC.1 x.val (by simp at hx ⊢; exact ⟨x, hx, rfl⟩)
      obtain ⟨-, hgl⟩ := chain_mem T _ hC g.val (by simpa using hlast)
      simp only
      step with nests.spec T _ hch as ⟨b1, hb1⟩
      split
      · rename_i hn
        have hN := hb1 hn
        step as ⟨i, hi⟩
        step as ⟨rg, hrg⟩
        have hrgp : rg.path.val = pathOf T g.val := by
          rw [pathOf_get T g.val hgl, hrg]; simp [hi]
        split
        · simp
        · rename_i hpl
          have hpl' : path.val.length = rg.path.val.length := by simp at hpl; agrind
          have hl' : path.length = (alloc.vec.Vec.deref rg.path).length := by
            show path.val.length = (alloc.vec.Vec.deref rg.path).val.length
            rw [deref_val]; exact hpl'
          have hfs : (match item with
              | none => places.frames T (alloc.vec.Vec.deref ch) path (alloc.vec.Vec.deref rg.path)
              | some idx => places.frames_with_item T (alloc.vec.Vec.deref ch) path
                  (alloc.vec.Vec.deref rg.path) idx) ⦃ fs =>
              fs.val.map frameView = match item with
                | none => framesOf T (ch.val.map (·.val)) (pathOf T g.val) path.val
                | some idx => framesOfWithItem T (ch.val.map (·.val)) (pathOf T g.val) path.val idx ⦄ := by
            cases item with
            | none =>
              apply WP.spec_mono (frames.spec T _ path _ hch hl')
              intro fs hfs; simpa [hrgp] using hfs
            | some idx =>
              have hroom : ∀ hne : 0 < (alloc.vec.Vec.deref ch).val.length,
                  passesOf (alloc.vec.Vec.deref rg.path).val path.val
                    ((alloc.vec.Vec.deref ch).val[(alloc.vec.Vec.deref ch).val.length - 1]'(by agrind)).val = [] := by
                intro hne
                simp only [deref_val] at hne ⊢
                rw [hrgp]
                have hne_c : ch.val.map (·.val) ≠ [] := by
                  intro h; have := congrArg List.length h; simp at this; agrind
                have hg_last : (ch.val[ch.val.length - 1]'(by agrind)).val = g.val := by
                  have := hlast
                  rw [List.getLast?_eq_some_getLast hne_c, List.getLast_eq_getElem hne_c] at this
                  simpa using Option.some.inj this
                rw [hg_last]
                exact passesOf_self_eq_nil T (ch.val.map (·.val)) hC g.val (by simpa using hlast)
                  (by simpa using hN) path.val (by rw [← hrgp]; exact hpl')
              apply WP.spec_mono (frames_with_item.spec T _ path _ idx hch hl' hroom)
              intro fs hfs; simpa [hrgp] using hfs
          apply WP.spec_bind hfs
          intro fs hfs'
          step as ⟨letters, hlet⟩
          intro k hk
          simp only [core.result.Result.Ok.injEq] at hk
          subst hk
          refine ⟨⟨ch.val.map (·.val), hC, by simpa using hlast, by simpa using hN, ?_, hfs'⟩,
            _, rfl, by simp [hlet, vals], rfl⟩
          rw [← hrgp]; exact hpl'
      · simp

/-- `framesOfWithItem` appends `item` to the last frame of `framesOf`. -/

theorem framesOfWithItem_as_framesOf (T : places.RawTables) (ch : List Nat) (es : List places.RawEntry)
    (path : List Std.U32) (item : Std.U32) :
    framesOfWithItem T ch es path item =
      (framesOf T ch es path).dropLast ++
        ((framesOf T ch es path).getLast?.map (fun f => (f.1, f.2 ++ [item]))).toList := by
  induction ch with
  | nil => simp [framesOfWithItem, framesOf]
  | cons c cs ih =>
    cases cs with
    | nil => simp [framesOfWithItem, framesOf]
    | cons c2 cs2 =>
      simp only [framesOfWithItem, framesOf, List.map_cons]
      have hne : ((stepIdOf T c2, passesOf es path c2) ::
          cs2.map (fun x => (stepIdOf T x, passesOf es path x))) ≠ [] := by simp
      rw [List.dropLast_cons_of_ne_nil hne, List.getLast?_cons_cons]
      simpa [framesOf] using congrArg ((stepIdOf T c, passesOf es path c) :: ·) ih

theorem framesOfWithItem_fst (T : places.RawTables) (ch : List Nat) (es : List places.RawEntry)
    (path : List Std.U32) (item : Std.U32) :
    (framesOfWithItem T ch es path item).map Prod.fst = ch.map (stepIdOf T) := by
  induction ch with
  | nil => simp [framesOfWithItem]
  | cons c cs ih =>
    cases cs with
    | nil => simp [framesOfWithItem]
    | cons c2 cs2 => simp [framesOfWithItem, ih]

theorem framesOf_eq_withItem_absurd (T : places.RawTables) (hU : Unique T) (C1 C2 : List Nat)
    (h1 : IsChain T C1) (h2 : IsChain T C2) (g : Nat) (hl1 : C1.getLast? = some g)
    (hl2 : C2.getLast? = some g) (hN1 : Nests T C1) (p1 p2 : List Std.U32)
    (hpl1 : p1.length = (pathOf T g).length) (idx : Std.U32)
    (heq : framesOf T C1 (pathOf T g) p1 = framesOfWithItem T C2 (pathOf T g) p2 idx) : False := by
  have hs : C1.map (stepIdOf T) = C2.map (stepIdOf T) := by
    have := congrArg (List.map Prod.fst) heq
    simpa [framesOf, framesOfWithItem_fst, Function.comp_def] using this
  have hC := chain_unique T hU C1 C2 h1 h2 hs
  subst hC
  have hne : C1 ≠ [] := by intro h; simp [h] at hl1
  have hpos : 0 < C1.length := List.length_pos_of_ne_nil hne
  have hg_last : C1[C1.length - 1]'(by agrind) = g := by
    rw [← List.getLast_eq_getElem hne]; simpa [List.getLast?_eq_getLast hne] using hl1
  have hlast_eq : (framesOf T C1 (pathOf T g) p1).getLast? =
      (framesOfWithItem T C1 (pathOf T g) p2 idx).getLast? := congrArg List.getLast? heq
  rw [framesOfWithItem_as_framesOf] at hlast_eq
  have hneF : framesOf T C1 (pathOf T g) p1 ≠ [] := by
    intro h; have := congrArg List.length h; simp [framesOf] at this; exact hne this
  have hlast1 : (framesOf T C1 (pathOf T g) p1).getLast? =
      some (stepIdOf T g, passesOf (pathOf T g) p1 g) := by
    simp [framesOf, List.getLast?_map, hl1]
  have hlast2 : ((framesOf T C1 (pathOf T g) p2).dropLast ++
      ((framesOf T C1 (pathOf T g) p2).getLast?.map (fun f => (f.1, f.2 ++ [idx]))).toList).getLast? =
      some (stepIdOf T g, passesOf (pathOf T g) p2 g ++ [idx]) := by
    have hlast_p2 : (framesOf T C1 (pathOf T g) p2).getLast? =
        some (stepIdOf T g, passesOf (pathOf T g) p2 g) := by
      simp [framesOf, List.getLast?_map, hl1]
    rw [hlast_p2]
    simp
  rw [hlast1, hlast2] at hlast_eq
  simp only [Option.some.injEq, Prod.mk.injEq] at hlast_eq
  have hnil := passesOf_self_eq_nil T C1 h1 g hl1 hN1 p1 hpl1
  rw [hnil] at hlast_eq
  have := congrArg List.length hlast_eq.2
  simp at this

/-- **`pair_key` gives every branch a key of its own**, distinct from every other branch pair,
every site key, and every step outcome (`group_key ... none`). -/
theorem pair_key_of_their_own (T : places.RawTables) (hT : places.check_tables T = ok true) :
    (∀ (g1 g2 : Option Std.U32) (p1 p2 : Slice Std.U32) (i1 i2 : Option Std.U32) (k : codec.RawKey),
      places.pair_key T g1 p1 i1 = ok (.Ok k) → places.pair_key T g2 p2 i2 = ok (.Ok k) →
      g1 = g2 ∧ i1 = i2 ∧
        match g1 with
        | none => p1.val = [] ∧ p2.val = []
        | some g => SamePasses (pathOf T g.val) p1.val p2.val) ∧
    (∀ (g : Option Std.U32) (p : Slice Std.U32) (i : Option Std.U32)
        (s : Std.U32) (q : Slice Std.U32) (k : codec.RawKey),
      places.pair_key T g p i = ok (.Ok k) → places.site_key T s q = ok (.Ok k) → False) ∧
    (∀ (g1 : Option Std.U32) (p1 : Slice Std.U32) (i1 : Option Std.U32)
        (g2 : Std.U32) (p2 : Slice Std.U32) (r2 : Option codec.RawRecord) (k : codec.RawKey),
      places.pair_key T g1 p1 i1 = ok (.Ok k) → places.group_key T g2 p2 r2 = ok (.Ok k) →
      g1 = some g2 ∧ i1 = none ∧ r2 = k.record) := by
  have hU : Unique T := of_spec_eq (check_tables.spec T) hT rfl
  refine ⟨?_, ?_, ?_⟩
  · intro g1 g2 p1 p2 i1 i2 k h1 h2
    have k1 := of_spec_eq (pair_key.spec T g1 p1 i1) h1 k rfl
    have k2 := of_spec_eq (pair_key.spec T g2 p2 i2) h2 k rfl
    cases g1 with
    | none =>
      obtain ⟨⟨hp1, hi1, hf1⟩, -⟩ := k1
      cases g2 with
      | none =>
        obtain ⟨⟨hp2, hi2, -⟩, -⟩ := k2
        exact ⟨rfl, by rw [hi1, hi2], hp1, hp2⟩
      | some g2' =>
        obtain ⟨⟨C2, -, hlast2, -, -, hf2⟩, -⟩ := k2
        exfalso
        have hlen := congrArg List.length hf2
        rw [hf1] at hlen
        cases C2 with
        | nil => simp at hlast2
        | cons x xs =>
          cases i2 with
          | none => simp [framesOf] at hlen
          | some idx => cases xs <;> simp [framesOfWithItem] at hlen
    | some g1' =>
      obtain ⟨⟨C1, hC1, hl1, hN1, hpl1, hf1⟩, -⟩ := k1
      cases g2 with
      | none =>
        obtain ⟨⟨-, -, hf2⟩, -⟩ := k2
        exfalso
        have hlen := congrArg List.length hf1
        rw [hf2] at hlen
        cases C1 with
        | nil => simp at hl1
        | cons x xs =>
          cases i1 with
          | none => simp [framesOf] at hlen
          | some idx => cases xs <;> simp [framesOfWithItem] at hlen
      | some g2' =>
        obtain ⟨⟨C2, hC2, hl2, hN2, hpl2, hf2⟩, -⟩ := k2
        have hfst : C1.map (stepIdOf T) = C2.map (stepIdOf T) := by
          have := congrArg (List.map Prod.fst) (hf1.symm.trans hf2)
          cases i1 <;> cases i2 <;>
            simp [framesOf, framesOfWithItem_fst, Function.comp_def] at this <;> exact this
        have hC := chain_unique T hU C1 C2 hC1 hC2 hfst
        subst hC
        have hg : g1'.val = g2'.val := by rw [hl1] at hl2; simpa using hl2
        have hg' : g1' = g2' := UScalar.eq_of_val_eq hg
        subst hg'
        refine ⟨rfl, ?_, ?_⟩
        · cases i1 with
          | none =>
            cases i2 with
            | none => rfl
            | some idx2 =>
              exfalso
              exact framesOf_eq_withItem_absurd T hU C1 C1 hC1 hC2 g1'.val hl1 hl2 hN1
                p1.val p2.val hpl1 idx2 (hf1.symm.trans hf2)
          | some idx1 =>
            cases i2 with
            | none =>
              exfalso
              exact framesOf_eq_withItem_absurd T hU C1 C1 hC2 hC1 g1'.val hl2 hl1 hN2
                p2.val p1.val hpl2 idx1 (hf2.symm.trans hf1)
            | some idx2 =>
              have heq := hf1.symm.trans hf2
              have hlast_eq := congrArg List.getLast? heq
              dsimp only at hlast_eq
              rw [framesOfWithItem_as_framesOf, framesOfWithItem_as_framesOf] at hlast_eq
              have hlp1 : (framesOf T C1 (pathOf T g1'.val) p1.val).getLast? =
                  some (stepIdOf T g1'.val, passesOf (pathOf T g1'.val) p1.val g1'.val) := by
                simp [framesOf, List.getLast?_map, hl1]
              have hlp2 : (framesOf T C1 (pathOf T g1'.val) p2.val).getLast? =
                  some (stepIdOf T g1'.val, passesOf (pathOf T g1'.val) p2.val g1'.val) := by
                simp [framesOf, List.getLast?_map, hl1]
              rw [hlp1, hlp2] at hlast_eq
              simp only [Option.map_some, Option.toList_some, List.getLast?_append,
                List.getLast?_singleton, Option.some_or, Option.some.injEq, Prod.mk.injEq] at hlast_eq
              rw [passesOf_self_eq_nil T C1 hC1 g1'.val hl1 hN1 p1.val hpl1,
                passesOf_self_eq_nil T C1 hC2 g1'.val hl2 hN2 p2.val hpl2] at hlast_eq
              simp only [List.nil_append, List.cons.injEq, and_true] at hlast_eq
              rw [hlast_eq.2]
        · have heq := hf1.symm.trans hf2
          have hpass : ∀ c ∈ C1, passesOf (pathOf T g1'.val) p1.val c =
              passesOf (pathOf T g1'.val) p2.val c := by
            intro c hc
            have h1' : (framesOf T C1 (pathOf T g1'.val) p1.val).map Prod.snd =
                (framesOf T C1 (pathOf T g1'.val) p2.val).map Prod.snd := by
              cases i1 <;> cases i2
              · simpa [framesOf] using congrArg (List.map Prod.snd) heq
              · exfalso
                exact framesOf_eq_withItem_absurd T hU C1 C1 hC1 hC2 g1'.val hl1 hl2 hN1
                  p1.val p2.val hpl1 _ heq
              · exfalso
                exact framesOf_eq_withItem_absurd T hU C1 C1 hC2 hC1 g1'.val hl2 hl1 hN2
                  p2.val p1.val hpl2 _ heq.symm
              · rename_i idx1 idx2
                have hdl := congrArg List.dropLast heq
                dsimp only at hdl
                rw [framesOfWithItem_as_framesOf, framesOfWithItem_as_framesOf] at hdl
                have hlp1 : (framesOf T C1 (pathOf T g1'.val) p1.val).getLast? =
                    some (stepIdOf T g1'.val, passesOf (pathOf T g1'.val) p1.val g1'.val) := by
                  simp [framesOf, List.getLast?_map, hl1]
                have hlp2 : (framesOf T C1 (pathOf T g1'.val) p2.val).getLast? =
                    some (stepIdOf T g1'.val, passesOf (pathOf T g1'.val) p2.val g1'.val) := by
                  simp [framesOf, List.getLast?_map, hl1]
                rw [hlp1, hlp2] at hdl
                simp only [Option.map_some, Option.toList_some, List.dropLast_concat] at hdl
                have hneF : ∀ p, framesOf T C1 (pathOf T g1'.val) p ≠ [] := by
                  intro p h
                  have : C1 = [] := List.eq_nil_of_length_eq_zero (by simpa [framesOf] using congrArg List.length h)
                  simp [this] at hl1
                have hl_p1 : (framesOf T C1 (pathOf T g1'.val) p1.val).getLast? =
                    some (stepIdOf T g1'.val, []) := by
                  rw [hlp1, passesOf_self_eq_nil T C1 hC1 g1'.val hl1 hN1 p1.val hpl1]
                have hl_p2 : (framesOf T C1 (pathOf T g1'.val) p2.val).getLast? =
                    some (stepIdOf T g1'.val, []) := by
                  rw [hlp2, passesOf_self_eq_nil T C1 hC2 g1'.val hl2 hN2 p2.val hpl2]
                have hfull : framesOf T C1 (pathOf T g1'.val) p1.val =
                    framesOf T C1 (pathOf T g1'.val) p2.val := by
                  rw [← List.dropLast_append_getLast (hneF p1.val),
                    ← List.dropLast_append_getLast (hneF p2.val), hdl]
                  congr 2
                  have h1l : (framesOf T C1 (pathOf T g1'.val) p1.val).getLast? =
                      (framesOf T C1 (pathOf T g1'.val) p2.val).getLast? := by
                    rw [hl_p1, hl_p2]
                  rw [List.getLast?_eq_some_getLast (hneF p1.val),
                    List.getLast?_eq_some_getLast (hneF p2.val)] at h1l
                  exact Option.some.inj h1l
                simpa [framesOf] using congrArg (List.map Prod.snd) hfull
            simp only [framesOf, List.map_map, Function.comp_def] at h1'
            exact List.map_inj_left.mp h1' c hc
          have hne : C1 ≠ [] := by intro h; simp [h] at hl1
          have hlast : C1[C1.length - 1]'(by have := List.length_pos_of_ne_nil hne; agrind) = g1'.val := by
            rw [← List.getLast_eq_getElem hne]; simpa [List.getLast?_eq_getLast hne] using hl1
          apply passes_agree C1 (pathOf T g1'.val) p1.val p2.val hpl1 hpl2 _ hpass
          intro j o hj ho
          have := owners_before T C1 hN1 (C1.length - 1) (by have := List.length_pos_of_ne_nil hne; agrind)
            j o (by rw [hlast]; exact hj) (by rw [hlast]; exact ho)
          exact List.mem_of_mem_take this
  · intro g p i s q k h1 h2
    obtain ⟨-, r1, hr1, hv1, -⟩ := of_spec_eq (pair_key.spec T g p i) h1 k rfl
    obtain ⟨-, -, -, -, -, -, -, -, r2, hr2, hv2, -⟩ := of_spec_eq (site_key.spec T s q) h2 k rfl
    rw [hr1] at hr2
    cases hr2
    rw [hv1] at hv2
    cases hv2
  · intro g1 p1 i1 g2 p2 r2 k h1 h2
    have k1 := of_spec_eq (pair_key.spec T g1 p1 i1) h1 k rfl
    have k2 := of_spec_eq (group_key.spec T g2 p2 r2) h2 k rfl
    cases g1 with
    | none =>
      obtain ⟨⟨-, -, hf1⟩, -⟩ := k1
      exact absurd hf1 (group_key_has_frame T _ _ _ k k2)
    | some g1' =>
      obtain ⟨-, C2, hC2, hl2, hN2, hpl2, hf2, hr2⟩ := k2
      obtain ⟨⟨C1, hC1, hl1, hN1, hpl1, hf1⟩, -⟩ := k1
      have hfst : C1.map (stepIdOf T) = C2.map (stepIdOf T) := by
        have := congrArg (List.map Prod.fst) (hf1.symm.trans hf2)
        cases i1 <;> simp [framesOf, framesOfWithItem_fst, Function.comp_def] at this <;> exact this
      have hC := chain_unique T hU C1 C2 hC1 hC2 hfst
      subst hC
      have hg : g1'.val = g2.val := by rw [hl1] at hl2; simpa using hl2
      have hg' : g1' = g2 := UScalar.eq_of_val_eq hg
      subst hg'
      refine ⟨rfl, ?_, hr2.symm⟩
      cases i1 with
      | none => rfl
      | some idx =>
        exfalso
        exact framesOf_eq_withItem_absurd T hU C1 C1 hC2 hC1 g1'.val hl2 hl1 hN1
          p2.val p1.val hpl2 idx (hf2.symm.trans hf1)

end runtara_durable_keys

import Codec.Key
import Codec.Places
open Aeneas Aeneas.Std Result

set_option maxHeartbeats 1000000

namespace runtara_durable_keys

/-! # The prefixes, as written -/

@[step]
theorem prefix_with.spec (path : Slice Std.U8) (sep : Std.U8) (h : path.length + 1 ≤ Usize.max) :
    codec.prefix_with path sep ⦃ o => vals o.val = vals path.val ++ [sep.val] ⦄ := by
  unfold codec.prefix_with
  step with push_all.spec as ⟨out, hout⟩
  have hl : out.length = path.length := by
    have := congrArg List.length hout; simp [vals] at this; simp; agrind
  step as ⟨o, ho⟩
  rw [ho]; simp [hout]

@[step]
theorem pass_prefix.spec (path : Slice Std.U8) (n : Std.U32) (sep : Std.U8)
    (h : path.length + 12 ≤ Usize.max) :
    codec.pass_prefix path n sep ⦃ o =>
      vals o.val = vals path.val ++ 126 :: ascii (dec n.val) ++ [sep.val] ⦄ := by
  have hdl := dec_length_le n
  unfold codec.pass_prefix
  step with push_all.spec as ⟨out, hout⟩
  have hl : out.length = path.length := by
    have := congrArg List.length hout; simp [vals] at this; simp; agrind
  step as ⟨out1, hout1⟩
  step with encode_u32.spec as ⟨out2, hout2⟩
  have hl2 : out2.length = path.length + 1 + (dec n.val).length := by
    have := congrArg List.length hout2; simp [vals, ascii, hout1] at this; simp; agrind
  step as ⟨o, ho⟩
  rw [ho]; simp [hout2, hout1, hout]

theorem starts_with_loop.spec (text pre : Slice Std.U8) (same : Bool) (i : Std.Usize)
    (hl : pre.length ≤ text.length) (hi : i.val ≤ pre.length) :
    codec.starts_with_loop text pre same i ⦃ r => (r = true ↔ same = true ∧
      ∀ j, i.val ≤ j → j < pre.length → text.val[j]! = pre.val[j]!) ⦄ := by
  unfold codec.starts_with_loop
  split
  · rename_i hs
    dsimp only
    split
    · rename_i hlt
      have hlt' : i.val < pre.val.length := by simp at hlt; agrind
      have hltt : i.val < text.val.length := by simp at hl; agrind
      step as ⟨x, hx⟩
      step as ⟨y, hy⟩
      step as ⟨i4, hi4⟩
      apply WP.spec_mono (starts_with_loop.spec text pre (decide (x = y)) i4 hl (by simp [hi4]; agrind))
      intro r hr
      rw [hr]
      have hxy : (x = y) ↔ text.val[i.val]! = pre.val[i.val]! := by
        rw [hx, hy]; simp [hlt', hltt]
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
termination_by pre.length - i.val
decreasing_by scalar_tac

/-- `starts_with` says exactly whether `text` begins with `prefix`. -/
@[step]
theorem starts_with.spec (text pre : Slice Std.U8) :
    codec.starts_with text pre ⦃ r => (r = true ↔ vals pre.val <+: vals text.val) ⦄ := by
  unfold codec.starts_with
  dsimp only
  split
  · rename_i hl
    simp only [WP.spec_ok]
    constructor
    · intro h; cases h
    · intro h
      have := h.length_le
      simp [vals] at this hl
      agrind
  · rename_i hl
    have hl' : pre.length ≤ text.length := by simp at hl; agrind
    apply WP.spec_mono (starts_with_loop.spec text pre true 0#usize hl' (by simp))
    intro r hr
    rw [hr]
    constructor
    · intro ⟨_, hall⟩
      rw [List.prefix_iff_eq_take]
      apply List.ext_getElem (by simp [vals] at hl' ⊢; agrind)
      intro j h1 h2
      have hj : j < pre.val.length := by simpa [vals] using h1
      have ht : j < text.val.length := by simp at hl'; agrind
      have := hall j (by simp) (by simpa using hj)
      simp [vals, hj, ht] at this ⊢
      rw [this]
    · intro ⟨t, ht⟩
      refine ⟨rfl, fun j _ hj => ?_⟩
      have hj' : j < pre.val.length := by simpa using hj
      have ht' : j < text.val.length := by simp at hl'; agrind
      have h1 := (show vals pre.val <+: vals text.val from ⟨t, ht⟩).getElem
        (show j < (vals pre.val).length by simpa [vals] using hj')
      simp [vals] at h1
      simp [hj', ht']
      exact UScalar.eq_of_val_eq h1.symm

theorem prefix_end_loop.spec (pre : Slice Std.U8) (out : alloc.vec.Vec Std.U8) (i : Std.Usize)
    (hi : i.val + 1 ≤ pre.length) (h : out.length + pre.length ≤ Usize.max + i.val) :
    codec.prefix_end_loop pre out i ⦃ o =>
      vals o.val = vals out.val ++ vals ((pre.val.drop i.val).dropLast) ⦄ := by
  unfold codec.prefix_end_loop
  step as ⟨i1, hi1⟩
  split
  · rename_i hlt
    have hlt' : i.val < pre.val.length := by simp at hi; agrind
    step as ⟨x, hx⟩
    step as ⟨out1, hout1⟩
    apply WP.spec_mono (prefix_end_loop.spec pre out1 i1 (by simp at hlt; agrind)
      (by simp [hout1, hi1] at h ⊢; agrind))
    intro o ho
    rw [ho, hout1, hi1, hx]
    rw [List.drop_eq_getElem_cons hlt' (l := pre.val)]
    have hne : pre.val.drop (i.val + 1) ≠ [] := by
      intro he; have := congrArg List.length he; simp at this hlt; agrind
    rw [List.dropLast_cons_of_ne_nil hne]
    simp
  · rename_i hge
    have : pre.val.length = i.val + 1 := by simp at hi hge; agrind
    have hd : (pre.val.drop i.val).length = 1 := by simp; agrind
    obtain ⟨x, hx⟩ := List.length_eq_one_iff.mp hd
    simp [hx]
termination_by pre.length - i.val
decreasing_by scalar_tac

/-- `prefix_end` is the prefix with its last byte made the next one. -/
@[step]
theorem prefix_end.spec (pre : Slice Std.U8) (init : List Nat) (b : Nat)
    (hpre : vals pre.val = init ++ [b]) (hb : b < 255) :
    codec.prefix_end pre ⦃ o => vals o.val = init ++ [b + 1] ⦄ := by
  have hlen := congrArg List.length hpre
  simp [vals] at hlen
  have hdl : vals pre.val.dropLast = init := by
    rw [vals, List.map_dropLast, ← vals, hpre]; simp
  unfold codec.prefix_end
  step with prefix_end_loop.spec pre (alloc.vec.Vec.new Std.U8) 0#usize (by simp; agrind)
    (by simp) as ⟨out, hout⟩
  step as ⟨i1, hi1⟩
  step as ⟨x, hx⟩
  have hxb : x.val = b := by
    have hlt : i1.val < pre.val.length := by simp at hi1; agrind
    have h1 : (vals pre.val)[i1.val]! = x.val := by rw [hx, vals_getElem! _ _ hlt]
    rw [hpre, show i1.val = init.length by simp at hi1; agrind] at h1
    simpa using h1.symm
  step as ⟨y, hy⟩
  have hol : out.val.length = init.length := by
    have := congrArg List.length hout; simp [vals] at this hlen; agrind
  step as ⟨o, ho⟩
  rw [ho, vals_append, hout]
  simp [hdl, hy, hxb]

/-! # A range scan finds exactly the prefix's texts -/

/-- In byte order, the texts from `init ++ [b]` up to `init ++ [b + 1]` are exactly those that
begin with `init ++ [b]`. -/
theorem range_exact (init : List Nat) (b : Nat) (s : List Nat) :
    (¬ s < init ++ [b] ∧ s < init ++ [b + 1]) ↔ init ++ [b] <+: s := by
  induction init generalizing s with
  | nil =>
    cases s with
    | nil => simp
    | cons x t =>
      simp only [List.nil_append, List.cons_lt_cons_iff, List.not_lt_nil, and_false, or_false,
        List.cons_prefix_cons, List.nil_prefix, and_true]
      agrind
  | cons a init ih =>
    cases s with
    | nil => simp
    | cons x t =>
      simp only [List.cons_append, List.cons_lt_cons_iff, List.cons_prefix_cons]
      rw [← ih t]
      constructor
      · intro ⟨h1, h2⟩
        rcases h2 with h2 | ⟨rfl, h2⟩
        · exfalso; apply h1; left; exact h2
        · refine ⟨rfl, fun h => h1 (Or.inr ⟨rfl, h⟩), h2⟩
      · intro ⟨rfl, h1, h2⟩
        refine ⟨?_, Or.inr ⟨rfl, h2⟩⟩
        intro h; rcases h with h | ⟨-, h⟩
        · exact absurd h (Nat.lt_irrefl _)
        · exact h1 h

/-! # A key's text splits one way only -/

/-- Two texts that each begin with a run of bytes `P` holds, followed by a byte it does not, or
nothing, split there alike. -/
theorem run_split (P : Nat → Bool) : ∀ (a c b d : List Nat), (∀ x ∈ a, P x = true) →
    (∀ x ∈ c, P x = true) → (∀ x ∈ b.head?, P x = false) → (∀ x ∈ d.head?, P x = false) →
    a ++ b = c ++ d → a = c ∧ b = d := by
  intro a
  induction a with
  | nil =>
    intro c b d _ hc hb _ h
    cases c with
    | nil => simpa using h
    | cons y c =>
      simp at h; subst h
      have := hb y (by simp); have := hc y (by simp); simp_all
  | cons x a ih =>
    intro c b d ha hc hb hd h
    cases c with
    | nil =>
      simp at h; subst h
      have := hd x (by simp); have := ha x (by simp); simp_all
    | cons y c =>
      simp only [List.cons_append, List.cons.injEq] at h
      obtain ⟨rfl, h⟩ := h
      obtain ⟨h1, h2⟩ := ih c b d (fun z hz => ha z (by simp [hz])) (fun z hz => hc z (by simp [hz]))
        hb hd h
      exact ⟨by rw [h1], h2⟩

/-- What may follow passes in a text: no `~` and no digit. -/
def Stop (r : List Nat) : Prop := ∀ x ∈ r.head?, x ≠ 126 ∧ isDig x = false

theorem ascii_dec_digits (n : Nat) : ∀ x ∈ ascii (dec n), isDig x = true := by
  intro x hx
  simp only [ascii, List.mem_map] at hx
  obtain ⟨d, hd, rfl⟩ := hx
  exact isDig_ascii d (dec_digits n d hd)

/-- A number's digits, followed by no digit, split one way. -/
theorem num_split (p q : Std.U32) (b d : List Nat) (hb : ∀ x ∈ b.head?, isDig x = false)
    (hd : ∀ x ∈ d.head?, isDig x = false) (h : ascii (dec p.val) ++ b = ascii (dec q.val) ++ d) :
    p = q ∧ b = d := by
  obtain ⟨h1, h2⟩ := run_split isDig _ _ b d (ascii_dec_digits _) (ascii_dec_digits _) hb hd h
  refine ⟨?_, h2⟩
  have : dec p.val = dec q.val := by
    simp only [ascii] at h1
    exact List.map_injective_iff.mpr (fun x y hxy => by simpa using hxy) h1
  apply UScalar.eq_of_val_eq
  rw [← value_dec p.val, ← value_dec q.val, this]

theorem encPasses_head? (ps : List Std.U32) (h : ps ≠ []) : (encPasses ps).head? = some 126 := by
  obtain ⟨p, ps, rfl⟩ := List.exists_cons_of_ne_nil h
  simp [encPasses_cons]

/-- Passes, followed by no `~` and no digit, split one way. -/
theorem passes_split : ∀ (ps qs : List Std.U32) (b d : List Nat), Stop b → Stop d →
    encPasses ps ++ b = encPasses qs ++ d → ps = qs ∧ b = d := by
  intro ps
  induction ps with
  | nil =>
    intro qs b d hb hd h
    cases qs with
    | nil => simpa [encPasses] using h
    | cons q qs =>
      simp [encPasses_cons, encPasses] at h
      exact absurd (hb 126 (by simp [h])).1 (by simp)
  | cons p ps ih =>
    intro qs b d hb hd h
    cases qs with
    | nil =>
      simp [encPasses_cons, encPasses] at h
      exact absurd (hd 126 (by simp [← h])).1 (by simp)
    | cons q qs =>
      simp only [encPasses_cons, List.cons_append, List.cons.injEq, true_and, List.append_assoc] at h
      have hstop : ∀ (rs : List Std.U32) (r : List Nat), Stop r →
          ∀ x ∈ (encPasses rs ++ r).head?, isDig x = false := by
        intro rs r hr x hx
        by_cases hrs : rs = []
        · subst hrs; simp [encPasses] at hx; exact (hr x hx).2
        · rw [List.head?_append, encPasses_head? rs hrs] at hx
          simp at hx; subst hx; simp [isDig]
      obtain ⟨hpq, hrest⟩ := num_split p q _ _ (hstop ps b hb) (hstop qs d hd) h
      obtain ⟨h1, h2⟩ := ih qs b d hb hd hrest
      exact ⟨by rw [hpq, h1], h2⟩

/-- Passes followed by `~` are some of the passes on the other side: there are more there. -/
theorem passes_tilde : ∀ (ps qs : List Std.U32) (R d : List Nat), Stop d →
    encPasses ps ++ 126 :: R = encPasses qs ++ d →
    ∃ rest, rest ≠ [] ∧ qs = ps ++ rest ∧ 126 :: R = encPasses rest ++ d := by
  intro ps
  induction ps with
  | nil =>
    intro qs R d hd h
    cases qs with
    | nil =>
      simp [encPasses] at h
      exact absurd (hd 126 (by simp [← h])).1 (by simp)
    | cons q qs => exact ⟨q :: qs, by simp, by simp, by simpa [encPasses] using h⟩
  | cons p ps ih =>
    intro qs R d hd h
    cases qs with
    | nil =>
      simp [encPasses_cons, encPasses] at h
      exact absurd (hd 126 (by simp [← h])).1 (by simp)
    | cons q qs =>
      simp only [encPasses_cons, List.cons_append, List.cons.injEq, true_and, List.append_assoc] at h
      have hb : ∀ x ∈ (encPasses ps ++ 126 :: R).head?, isDig x = false := by
        intro x hx
        by_cases hps : ps = []
        · subst hps; simp [encPasses] at hx; subst hx; simp [isDig]
        · rw [List.head?_append, encPasses_head? ps hps] at hx
          simp at hx; subst hx; simp [isDig]
      have hd' : ∀ x ∈ (encPasses qs ++ d).head?, isDig x = false := by
        intro x hx
        by_cases hqs : qs = []
        · subst hqs; simp [encPasses] at hx; exact (hd x hx).2
        · rw [List.head?_append, encPasses_head? qs hqs] at hx
          simp at hx; subst hx; simp [isDig]
      obtain ⟨hpq, hrest⟩ := num_split p q _ _ hb hd' h
      obtain ⟨rest, hne, hqs, hr⟩ := ih qs R d hd hrest
      exact ⟨rest, hne, by rw [hqs, hpq]; simp, hr⟩

/-! ## Frames and paths, as views -/

/-- A frame's step ID and passes. -/
abbrev FV := List Std.U8 × List Std.U32

def encFV (v : FV) : List Nat := vals v.1 ++ encPasses v.2

def WfV (v : FV) : Prop := 0 < v.1.length ∧ ∀ b ∈ vals v.1, isIdB b = true

/-- The text of frames, each after a `.` but the first where `first`. -/
def sepV : List FV → Bool → List Nat
  | [], _ => []
  | v :: vs, first => (if first then [] else [46]) ++ encFV v ++ sepV vs false

def encPathV (vs : List FV) : List Nat := sepV vs true

def FrameStop (r : List Nat) : Prop := ∀ x ∈ r.head?, x = 46 ∨ x = 95
def PathEnd (r : List Nat) : Prop := ∀ x ∈ r.head?, x = 95

theorem sepFrames_views (fs : List codec.RawFrame) (first : Bool) :
    sepFrames fs first = sepV (fs.map (fun f => (f.step_id.val, f.passes.val))) first := by
  induction fs generalizing first with
  | nil => simp [sepFrames, sepV]
  | cons f fs ih => simp [sepFrames, sepV, ih, encFrame, encFV]

theorem encPath_views (fs : List codec.RawFrame) :
    encPath fs = encPathV (fs.map (fun f => (f.step_id.val, f.passes.val))) := sepFrames_views fs true

theorem stop_of_frameStop (r : List Nat) (h : FrameStop r) : Stop r := by
  intro x hx; rcases h x hx with rfl | rfl <;> simp [isDig]

theorem idStop (ps : List Std.U32) (r : List Nat) (h : ∀ x ∈ r.head?, isIdB x = false) :
    ∀ x ∈ (encPasses ps ++ r).head?, isIdB x = false := by
  intro x hx
  by_cases hps : ps = []
  · subst hps; simp [encPasses] at hx; exact h x hx
  · rw [List.head?_append, encPasses_head? ps hps] at hx
    simp at hx; subst hx; simp [isIdB, isLow, isDig]

theorem idStop_of_frameStop (r : List Nat) (h : FrameStop r) : ∀ x ∈ r.head?, isIdB x = false := by
  intro x hx; rcases h x hx with rfl | rfl <;> simp [isIdB, isLow, isDig]

/-- A frame, followed by `.`, `_` or nothing, splits one way. -/
theorem frame_split (f g : FV) (hf : WfV f) (hg : WfV g) (b d : List Nat) (hb : FrameStop b)
    (hd : FrameStop d) (h : encFV f ++ b = encFV g ++ d) : f = g ∧ b = d := by
  simp only [encFV, List.append_assoc] at h
  obtain ⟨h1, h2⟩ := run_split isIdB _ _ _ _ hf.2 hg.2 (idStop _ _ (idStop_of_frameStop b hb))
    (idStop _ _ (idStop_of_frameStop d hd)) h
  obtain ⟨h3, h4⟩ := passes_split _ _ _ _ (stop_of_frameStop b hb) (stop_of_frameStop d hd) h2
  exact ⟨Prod.ext (vals_inj _ _ h1) h3, h4⟩

/-- A frame followed by `~` is the start of a frame with more passes. -/
theorem frame_tilde (f g : FV) (hf : WfV f) (hg : WfV g) (R d : List Nat) (hd : FrameStop d)
    (h : encFV f ++ 126 :: R = encFV g ++ d) :
    f.1 = g.1 ∧ ∃ rest, rest ≠ [] ∧ g.2 = f.2 ++ rest ∧ 126 :: R = encPasses rest ++ d := by
  simp only [encFV, List.append_assoc] at h
  obtain ⟨h1, h2⟩ := run_split isIdB _ _ _ _ hf.2 hg.2
    (idStop _ _ (by intro x hx; simp at hx; subst hx; simp [isIdB, isLow, isDig]))
    (idStop _ _ (idStop_of_frameStop d hd)) h
  exact ⟨vals_inj _ _ h1, passes_tilde _ _ _ _ (stop_of_frameStop d hd) h2⟩

theorem sepV_false (vs : List FV) : sepV vs false = if vs = [] then [] else 46 :: encPathV vs := by
  cases vs <;> simp [sepV, encPathV]

theorem encFV_head (v : FV) (hv : WfV v) : ∃ x r, encFV v = x :: r ∧ isIdB x = true := by
  obtain ⟨h0, hid⟩ := hv
  obtain ⟨y, ys, hy⟩ := List.exists_cons_of_ne_nil (List.ne_nil_of_length_pos h0)
  refine ⟨y.val, vals ys ++ encPasses v.2, by simp [encFV, hy, vals], hid _ (by simp [hy, vals])⟩

/-- A path, followed by `_` or nothing, splits one way. -/
theorem path_split : ∀ (fs gs : List FV), fs ≠ [] → gs ≠ [] → (∀ v ∈ fs, WfV v) → (∀ v ∈ gs, WfV v) →
    ∀ b d, PathEnd b → PathEnd d → encPathV fs ++ b = encPathV gs ++ d → fs = gs ∧ b = d := by
  intro fs
  induction fs with
  | nil => intro gs h; contradiction
  | cons f fs ih =>
    intro gs _ hgs hwf hwg b d hb hd h
    obtain ⟨g, gs, rfl⟩ := List.exists_cons_of_ne_nil hgs
    simp only [encPathV, sepV, ite_true, List.nil_append, List.append_assoc] at h
    have hstop : ∀ (vs : List FV) (r : List Nat), PathEnd r → FrameStop (sepV vs false ++ r) := by
      intro vs r hr x hx
      cases vs with
      | nil => simp [sepV] at hx; right; exact hr x hx
      | cons w ws => simp [sepV] at hx; left; exact hx
    obtain ⟨hfg, hrest⟩ := frame_split f g (hwf f (by simp)) (hwg g (by simp)) _ _ (hstop fs b hb)
      (hstop gs d hd) h
    subst hfg
    rw [sepV_false, sepV_false] at hrest
    by_cases hf : fs = []
    · by_cases hg : gs = []
      · subst hf hg; simp at hrest; exact ⟨rfl, hrest⟩
      · simp [hf, hg] at hrest
        exact absurd (hb 46 (by simp [hrest])) (by simp)
    · by_cases hg : gs = []
      · simp [hf, hg] at hrest
        exact absurd (hd 46 (by simp [← hrest])) (by simp)
      · simp only [hf, hg, ite_false, List.cons_append, List.cons.injEq, true_and] at hrest
        obtain ⟨h1, h2⟩ := ih gs hf hg (fun v hv => hwf v (by simp [hv])) (fun v hv => hwg v (by simp [hv]))
          b d hb hd hrest
        exact ⟨by rw [h1], h2⟩

/-- A path followed by `.` is the start of a longer path. -/
theorem path_dot : ∀ (fs gs : List FV), fs ≠ [] → gs ≠ [] → (∀ v ∈ fs, WfV v) → (∀ v ∈ gs, WfV v) →
    ∀ R d, PathEnd d → encPathV fs ++ 46 :: R = encPathV gs ++ d →
    ∃ more, more ≠ [] ∧ gs = fs ++ more ∧ R = encPathV more ++ d := by
  intro fs
  induction fs with
  | nil => intro gs h; contradiction
  | cons f fs ih =>
    intro gs _ hgs hwf hwg R d hd h
    obtain ⟨g, gs, rfl⟩ := List.exists_cons_of_ne_nil hgs
    simp only [encPathV, sepV, ite_true, List.nil_append, List.append_assoc] at h
    have hdstop : FrameStop (sepV gs false ++ d) := by
      intro x hx
      cases gs with
      | nil => simp [sepV] at hx; right; exact hd x hx
      | cons w ws => simp [sepV] at hx; left; exact hx
    have hbstop : FrameStop (sepV fs false ++ 46 :: R) := by
      intro x hx
      cases fs with
      | nil => simp [sepV] at hx; left; exact hx
      | cons w ws => simp [sepV] at hx; left; exact hx
    obtain ⟨hfg, hrest⟩ := frame_split f g (hwf f (by simp)) (hwg g (by simp)) _ _ hbstop hdstop h
    subst hfg
    rw [sepV_false, sepV_false] at hrest
    by_cases hf : fs = []
    · by_cases hg : gs = []
      · simp [hf, hg] at hrest
        exact absurd (hd 46 (by simp [← hrest])) (by simp)
      · simp only [hf, hg, ite_true, ite_false, List.nil_append, List.cons_append, List.cons.injEq,
          true_and] at hrest
        exact ⟨gs, hg, by simp [hf], hrest⟩
    · by_cases hg : gs = []
      · simp [hf, hg] at hrest
        exact absurd (hd 46 (by simp [← hrest])) (by simp)
      · simp only [hf, hg, ite_false, List.cons_append, List.cons.injEq, true_and,
          List.append_assoc] at hrest
        obtain ⟨more, hne, hgs', hR⟩ := ih gs hf hg (fun v hv => hwf v (by simp [hv]))
          (fun v hv => hwg v (by simp [hv])) R d hd hrest
        exact ⟨more, hne, by rw [hgs']; simp, hR⟩

/-- A path followed by `~` is the start of a path whose frame there has more passes. -/
theorem path_tilde : ∀ (fs gs : List FV), fs ≠ [] → gs ≠ [] → (∀ v ∈ fs, WfV v) → (∀ v ∈ gs, WfV v) →
    ∀ R d, PathEnd d → encPathV fs ++ 126 :: R = encPathV gs ++ d →
    ∃ pre f g rest r', fs = pre ++ [f] ∧ gs = pre ++ g :: rest ∧ g.1 = f.1 ∧ g.2 = f.2 ++ r' ∧ r' ≠ [] := by
  intro fs
  induction fs with
  | nil => intro gs h; contradiction
  | cons f fs ih =>
    intro gs _ hgs hwf hwg R d hd h
    obtain ⟨g, gs, rfl⟩ := List.exists_cons_of_ne_nil hgs
    simp only [encPathV, sepV, ite_true, List.nil_append, List.append_assoc] at h
    have hdstop : FrameStop (sepV gs false ++ d) := by
      intro x hx
      cases gs with
      | nil => simp [sepV] at hx; right; exact hd x hx
      | cons w ws => simp [sepV] at hx; left; exact hx
    by_cases hf : fs = []
    · subst hf
      simp only [sepV, List.nil_append] at h
      obtain ⟨h1, rest, hne, hg2, -⟩ := frame_tilde f g (hwf f (by simp)) (hwg g (by simp)) R _ hdstop h
      exact ⟨[], f, g, gs, rest, by simp, by simp, h1.symm, hg2, hne⟩
    · have hbstop : FrameStop (sepV fs false ++ 126 :: R) := by
        intro x hx
        obtain ⟨w, ws, rfl⟩ := List.exists_cons_of_ne_nil hf
        simp [sepV] at hx; left; exact hx
      obtain ⟨hfg, hrest⟩ := frame_split f g (hwf f (by simp)) (hwg g (by simp)) _ _ hbstop hdstop h
      subst hfg
      rw [sepV_false, sepV_false] at hrest
      by_cases hg : gs = []
      · simp [hf, hg] at hrest
        exact absurd (hd 46 (by simp [← hrest])) (by simp)
      · simp only [hf, hg, ite_false, List.cons_append, List.cons.injEq, true_and] at hrest
        obtain ⟨pre, f', g', rest, r', h1, h2, h3, h4, h5⟩ := ih gs hf hg
          (fun v hv => hwf v (by simp [hv])) (fun v hv => hwg v (by simp [hv])) R d hd hrest
        exact ⟨f :: pre, f', g', rest, r', by rw [h1]; simp, by rw [h2]; simp, h3, h4, h5⟩

/-! ## Keys in a range -/

/-- The frames of a key, as views. -/
def framesV (k : codec.RawKey) : List FV := k.frames.val.map (fun f => (f.step_id.val, f.passes.val))

/-- What follows a key's path: `_` and its record, or nothing. -/
def tailOf (k : codec.RawKey) : List Nat :=
  match k.record with | some r => 95 :: encRecord r | none => []

theorem encKey_views (k : codec.RawKey) : encKey k = encPathV (framesV k) ++ tailOf k := by
  simp only [encKey, tailOf, framesV, encPath_views]
  cases k.record <;> rfl

theorem tailOf_end (k : codec.RawKey) : PathEnd (tailOf k) := by
  intro x hx; cases h : k.record <;> simp_all [tailOf]

theorem wf_views (k : codec.RawKey) (hk : WfKey k) : ∀ v ∈ framesV k, WfV v := by
  intro v hv
  simp only [framesV, List.mem_map] at hv
  obtain ⟨f, hf, rfl⟩ := hv
  obtain ⟨h0, -, hid⟩ := hk.1 f hf
  exact ⟨by simpa using h0, hid⟩

/-- `ks` are inside the step whose frames are `fs`: its frames, all but the last; then that
step, on the same passes or on more; then more passes or more frames. -/
def StrictlyInsideV (ks fs : List FV) : Prop :=
  ∃ pre f g rest, fs = pre ++ [f] ∧ ks = pre ++ g :: rest ∧ g.1 = f.1 ∧ f.2 <+: g.2 ∧
    (f.2.length < g.2.length ∨ rest ≠ [])

/-- A nonempty path's text begins with an id byte: never `_`. -/
theorem path_starts_id (fs : List FV) (hne : fs ≠ []) (hwf : ∀ v ∈ fs, WfV v) :
    ∃ x r, encPathV fs = x :: r ∧ isIdB x = true := by
  obtain ⟨f, fs', rfl⟩ := List.exists_cons_of_ne_nil hne
  obtain ⟨x, r, hx, hid⟩ := encFV_head f (hwf f (by simp))
  exact ⟨x, r ++ sepV fs' false, by simp [encPathV, sepV, hx], hid⟩

/-- A key with no frames is not in any range of a step. -/
theorem no_frames_not_after (fs : List FV) (hne : fs ≠ []) (hwf : ∀ v ∈ fs, WfV v) (k : codec.RawKey)
    (hk : framesV k = []) (sep : Nat) (R : List Nat) (h : encPathV fs ++ sep :: R = encKey k) : False := by
  rw [encKey_views, hk] at h
  obtain ⟨x, r, hx, hid⟩ := path_starts_id fs hne hwf
  rw [hx] at h
  have := tailOf_end k x (by simp [encPathV, sepV] at h; simp [← h])
  subst this
  simp [isIdB, isLow, isDig] at hid

/-- **A key with no frames is in no range of a step**, a record of the run's among them: it
begins with none of `X_`, `X.`, `X~`, and `X~n` then a separator. So a store that drops a step's
ranges keeps the run's records. -/
theorem no_frames_in_no_range (fs : List FV) (hne : fs ≠ []) (hwf : ∀ v ∈ fs, WfV v)
    (k : codec.RawKey) (hk : framesV k = []) :
    ¬ (encPathV fs ++ [95] <+: encKey k) ∧ ¬ (encPathV fs ++ [46] <+: encKey k) ∧
    ¬ (encPathV fs ++ [126] <+: encKey k) ∧
    ∀ (n : Std.U32) (sep : Nat), ¬ (encPathV fs ++ 126 :: ascii (dec n.val) ++ [sep] <+: encKey k) := by
  refine ⟨?_, ?_, ?_, ?_⟩
  · rintro ⟨R, hR⟩
    exact no_frames_not_after fs hne hwf k hk 95 R (by simpa using hR)
  · rintro ⟨R, hR⟩
    exact no_frames_not_after fs hne hwf k hk 46 R (by simpa using hR)
  · rintro ⟨R, hR⟩
    exact no_frames_not_after fs hne hwf k hk 126 R (by simpa using hR)
  · rintro n sep ⟨R, hR⟩
    exact no_frames_not_after fs hne hwf k hk 126 (ascii (dec n.val) ++ sep :: R) (by simpa using hR)

/-- **The records of a step**: a key begins with `X_`, `X` the step's frame path, exactly where
its frames are `X`'s and it has a record. -/
theorem own_exact (fs : List FV) (hne : fs ≠ []) (hwf : ∀ v ∈ fs, WfV v) (k : codec.RawKey)
    (hk : WfKey k) :
    encPathV fs ++ [95] <+: encKey k ↔ framesV k = fs ∧ k.record.isSome := by
  constructor
  · intro ⟨R, hR⟩
    by_cases hks : framesV k = []
    · exact absurd (no_frames_not_after fs hne hwf k hks 95 R (by simpa using hR)) id
    · rw [encKey_views] at hR
      obtain ⟨h1, h2⟩ := path_split fs (framesV k) hne hks hwf (wf_views k hk) (95 :: R) (tailOf k)
        (by intro x hx; simp at hx; exact hx) (tailOf_end k) (by simpa using hR)
      refine ⟨h1.symm, ?_⟩
      cases h : k.record <;> simp_all [tailOf]
  · intro ⟨h1, h2⟩
    obtain ⟨r, hr⟩ := Option.isSome_iff_exists.mp h2
    refine ⟨encRecord r, ?_⟩
    rw [encKey_views, h1]
    simp [tailOf, hr]

theorem sepV_append (xs ys : List FV) (first : Bool) :
    sepV (xs ++ ys) first = sepV xs first ++ sepV ys (first && xs.isEmpty) := by
  induction xs generalizing first with
  | nil => simp [sepV]
  | cons x xs ih => simp [sepV, ih]

theorem encFV_more (f : FV) (r' : List Std.U32) : encFV (f.1, f.2 ++ r') = encFV f ++ encPasses r' := by
  simp [encFV, encPasses]

/-- **Everything inside a step**: a key begins with `X.` or `X~` exactly where it is strictly
inside the step. -/
theorem inside_exact (fs : List FV) (hne : fs ≠ []) (hwf : ∀ v ∈ fs, WfV v) (k : codec.RawKey)
    (hk : WfKey k) :
    (encPathV fs ++ [46] <+: encKey k ∨ encPathV fs ++ [126] <+: encKey k) ↔
      StrictlyInsideV (framesV k) fs := by
  constructor
  · intro h
    rcases h with ⟨R, hR⟩ | ⟨R, hR⟩
    · by_cases hks : framesV k = []
      · exact absurd (no_frames_not_after fs hne hwf k hks 46 R (by simpa using hR)) id
      · rw [encKey_views] at hR
        obtain ⟨more, hm, hks', -⟩ := path_dot fs (framesV k) hne hks hwf (wf_views k hk) R (tailOf k)
          (tailOf_end k) (by simpa using hR)
        refine ⟨fs.dropLast, fs.getLast hne, fs.getLast hne, more, (List.dropLast_append_getLast hne).symm,
          ?_, rfl, List.prefix_refl _, Or.inr hm⟩
        rw [hks']
        conv_lhs => rw [← List.dropLast_append_getLast hne]
        simp
    · by_cases hks : framesV k = []
      · exact absurd (no_frames_not_after fs hne hwf k hks 126 R (by simpa using hR)) id
      · rw [encKey_views] at hR
        obtain ⟨pre, f, g, rest, r', h1, h2, h3, h4, h5⟩ := path_tilde fs (framesV k) hne hks hwf
          (wf_views k hk) R (tailOf k) (tailOf_end k) (by simpa using hR)
        refine ⟨pre, f, g, rest, h1, h2, h3, ⟨r', h4.symm⟩, Or.inl ?_⟩
        rw [h4]; simp; exact List.length_pos_of_ne_nil h5
  · intro ⟨pre, f, g, rest, h1, h2, h3, ⟨r', hr'⟩, hlen⟩
    have hg : g = (f.1, f.2 ++ r') := Prod.ext h3 hr'.symm
    have hpath : encKey k = encPathV fs ++ (encPasses r' ++ sepV rest false ++ tailOf k) := by
      rw [encKey_views, h2, h1, hg]
      simp only [encPathV]
      rw [show pre ++ (f.1, f.2 ++ r') :: rest = (pre ++ [(f.1, f.2 ++ r')]) ++ rest by simp,
        sepV_append, sepV_append, sepV_append]
      simp [sepV, encFV_more]
    by_cases hr0 : r' = []
    · subst hr0
      have hrest : rest ≠ [] := by
        rcases hlen with h | h
        · subst hg; simp at h
        · exact h
      left
      obtain ⟨w, ws, rfl⟩ := List.exists_cons_of_ne_nil hrest
      exact ⟨encFV w ++ sepV ws false ++ tailOf k, by rw [hpath]; simp [encPasses, sepV]⟩
    · right
      obtain ⟨p, ps, rfl⟩ := List.exists_cons_of_ne_nil hr0
      refine ⟨ascii (dec p.val) ++ encPasses ps ++ sepV rest false ++ tailOf k, ?_⟩
      rw [hpath]; simp [encPasses_cons]

/-- The frames of pass `n` of the step at `fs`: its last frame with `n` among its passes. -/
def passV (fs : List FV) (n : Std.U32) : List FV :=
  fs.dropLast ++ (fs.getLast?.map (fun f => (f.1, f.2 ++ [n]))).toList

theorem passV_text (fs : List FV) (hne : fs ≠ []) (n : Std.U32) :
    encPathV fs ++ 126 :: ascii (dec n.val) = encPathV (passV fs n) := by
  have hfs := List.dropLast_append_getLast hne
  simp only [passV, List.getLast?_eq_getLast hne, Option.map_some, Option.toList_some, encPathV]
  conv_lhs => rw [← hfs]
  rw [sepV_append, sepV_append]
  simp [sepV, encFV_more, encPasses_cons, encPasses]

theorem passV_ne (fs : List FV) (hne : fs ≠ []) (n : Std.U32) : passV fs n ≠ [] := by
  simp [passV, List.getLast?_eq_getLast hne]

theorem passV_wf (fs : List FV) (hne : fs ≠ []) (hwf : ∀ v ∈ fs, WfV v) (n : Std.U32) :
    ∀ v ∈ passV fs n, WfV v := by
  intro v hv
  simp only [passV, List.getLast?_eq_getLast hne, Option.map_some, Option.toList_some,
    List.mem_append, List.mem_singleton] at hv
  rcases hv with hv | rfl
  · exact hwf v (List.mem_of_mem_dropLast hv)
  · have := hwf _ (List.getLast_mem hne); exact ⟨this.1, this.2⟩

/-! ## The functions that make and test the ranges -/

theorem deref_vals (v : alloc.vec.Vec Std.U8) : vals (alloc.vec.Vec.deref v).val = vals v.val := by
  simp

/-- **`own_records`**: `prefix_with path '_'`, and `starts_with` of a key's text against it, is
true exactly for the keys whose frames are the step's and that have a record. -/
theorem own_records_exact (P K : Slice Std.U8) (fs : List FV) (hne : fs ≠ []) (hwf : ∀ v ∈ fs, WfV v)
    (k : codec.RawKey) (hk : WfKey k) (hP : vals P.val = encPathV fs) (hK : vals K.val = encKey k)
    (hsize : P.length + 1 ≤ Usize.max) :
    codec.prefix_with P 95#u8 ⦃ pre => codec.starts_with K (alloc.vec.Vec.deref pre) ⦃ r =>
      (r = true ↔ framesV k = fs ∧ k.record.isSome) ⦄ ⦄ := by
  apply WP.spec_mono (prefix_with.spec P 95#u8 hsize)
  intro pre hpre
  apply WP.spec_mono (starts_with.spec K _)
  intro r hr
  rw [hr, deref_vals, hpre, hP, hK]
  exact own_exact fs hne hwf k hk

/-- **`inside`**: its two prefixes `path.` and `path~` take in exactly the keys strictly inside
the step. -/
theorem inside_exact_code (P K : Slice Std.U8) (fs : List FV) (hne : fs ≠ []) (hwf : ∀ v ∈ fs, WfV v)
    (k : codec.RawKey) (hk : WfKey k) (hP : vals P.val = encPathV fs) (hK : vals K.val = encKey k)
    (hsize : P.length + 1 ≤ Usize.max) :
    codec.prefix_with P 46#u8 ⦃ p1 => codec.prefix_with P 126#u8 ⦃ p2 =>
      codec.starts_with K (alloc.vec.Vec.deref p1) ⦃ r1 =>
      codec.starts_with K (alloc.vec.Vec.deref p2) ⦃ r2 =>
        (r1 = true ∨ r2 = true ↔ StrictlyInsideV (framesV k) fs) ⦄ ⦄ ⦄ ⦄ := by
  apply WP.spec_mono (prefix_with.spec P 46#u8 hsize)
  intro p1 hp1
  apply WP.spec_mono (prefix_with.spec P 126#u8 hsize)
  intro p2 hp2
  apply WP.spec_mono (starts_with.spec K _)
  intro r1 hr1
  apply WP.spec_mono (starts_with.spec K _)
  intro r2 hr2
  rw [hr1, hr2, deref_vals, deref_vals, hp1, hp2, hP, hK]
  exact inside_exact fs hne hwf k hk

/-- **`pass`, record prefix**: `path~n_` takes in exactly the keys of pass `n` of the step that
have a record: frames those of the step with `n` among the last one's passes. -/
theorem pass_own_exact (P K : Slice Std.U8) (n : Std.U32) (fs : List FV) (hne : fs ≠ [])
    (hwf : ∀ v ∈ fs, WfV v) (k : codec.RawKey) (hk : WfKey k) (hP : vals P.val = encPathV fs)
    (hK : vals K.val = encKey k) (hsize : P.length + 12 ≤ Usize.max) :
    codec.pass_prefix P n 95#u8 ⦃ pre => codec.starts_with K (alloc.vec.Vec.deref pre) ⦃ r =>
      (r = true ↔ framesV k = passV fs n ∧ k.record.isSome) ⦄ ⦄ := by
  apply WP.spec_mono (pass_prefix.spec P n 95#u8 hsize)
  intro pre hpre
  apply WP.spec_mono (starts_with.spec K _)
  intro r hr
  rw [hr, deref_vals, hpre, hP, hK]
  have := own_exact (passV fs n) (passV_ne fs hne n) (passV_wf fs hne hwf n) k hk
  rw [← passV_text fs hne n] at this
  simpa using this

/-- **`pass`, inner prefixes**: `path~n.` and `path~n~` take in exactly the keys strictly inside
pass `n` of the step. -/
theorem pass_inside_exact (P K : Slice Std.U8) (n : Std.U32) (fs : List FV) (hne : fs ≠ [])
    (hwf : ∀ v ∈ fs, WfV v) (k : codec.RawKey) (hk : WfKey k) (hP : vals P.val = encPathV fs)
    (hK : vals K.val = encKey k) (hsize : P.length + 12 ≤ Usize.max) :
    codec.pass_prefix P n 46#u8 ⦃ p1 => codec.pass_prefix P n 126#u8 ⦃ p2 =>
      codec.starts_with K (alloc.vec.Vec.deref p1) ⦃ r1 =>
      codec.starts_with K (alloc.vec.Vec.deref p2) ⦃ r2 =>
        (r1 = true ∨ r2 = true ↔ StrictlyInsideV (framesV k) (passV fs n)) ⦄ ⦄ ⦄ ⦄ := by
  apply WP.spec_mono (pass_prefix.spec P n 46#u8 hsize)
  intro p1 hp1
  apply WP.spec_mono (pass_prefix.spec P n 126#u8 hsize)
  intro p2 hp2
  apply WP.spec_mono (starts_with.spec K _)
  intro r1 hr1
  apply WP.spec_mono (starts_with.spec K _)
  intro r2 hr2
  rw [hr1, hr2, deref_vals, deref_vals, hp1, hp2, hP, hK]
  have := inside_exact (passV fs n) (passV_ne fs hne n) (passV_wf fs hne hwf n) k hk
  rw [← passV_text fs hne n] at this
  simpa using this

/-- **`Prefix::end`**: a range scan from a prefix up to `prefix_end` of it finds exactly the
texts that begin with the prefix. -/
theorem range_scan_exact (pre : Slice Std.U8) (init : List Nat) (b : Nat)
    (hpre : vals pre.val = init ++ [b]) (hb : b < 255) :
    codec.prefix_end pre ⦃ e => ∀ s : List Nat,
      (¬ s < vals pre.val ∧ s < vals e.val) ↔ vals pre.val <+: s ⦄ := by
  apply WP.spec_mono (prefix_end.spec pre init b hpre hb)
  intro e he s
  rw [he, hpre]
  exact range_exact init b s

/-! # Overlapping mapping item pairs (`each~i_c`) -/

theorem framesV_of_map_frameView (k : codec.RawKey) :
    framesV k = k.frames.val.map frameView := rfl

theorem passV_strictlyInsideV (fs : List FV) (hne : fs ≠ []) (n : Std.U32) :
    StrictlyInsideV (passV fs n) fs := by
  refine ⟨fs.dropLast, fs.getLast hne, ((fs.getLast hne).1, (fs.getLast hne).2 ++ [n]), [],
    ?_, ?_, rfl, ⟨[n], ?_⟩, Or.inl ?_⟩
  · exact (List.dropLast_append_getLast hne).symm
  · simp [passV, List.getLast?_eq_some_getLast hne]
  · simp
  · simp

theorem passV_ne_self (fs : List FV) (hne : fs ≠ []) (n : Std.U32) :
    passV fs n ≠ fs := by
  intro heq
  have h1 := congrArg List.getLast? heq
  simp only [passV, List.getLast?_eq_some_getLast hne, Option.map_some, Option.toList_some,
    List.getLast?_append, List.getLast?_singleton, Option.some_or, Option.some.injEq] at h1
  have h2 := congrArg (fun f : FV => f.2.length) h1
  simp at h2

/-- **`each~i_c` lies in `inside(each)` and `pass(each, i)`, and outside `own_records(each)`**:
for any valid `each~i_c` key produced by `pair_key T (some g) path (some i)`, its text begins
with `each.` or `each~` (in fact `each~`), begins with `each~i_`, and does not begin with
`each_`. -/
theorem each_item_pair_ranges (T : places.RawTables) (g : Std.U32) (path : Slice Std.U32)
    (i : Std.U32) (k : codec.RawKey) (hk : WfKey k)
    (hpair : places.pair_key T (some g) path (some i) = ok (.Ok k)) :
    ∃ ch, IsChain T ch ∧ ch.getLast? = some g.val ∧ Nests T ch ∧
      let fs := framesOf T ch (pathOf T g.val) path.val
      fs ≠ [] ∧ (∀ v ∈ fs, WfV v) ∧
      (encPathV fs ++ [46] <+: encKey k ∨ encPathV fs ++ [126] <+: encKey k) ∧
      (encPathV fs ++ 126 :: ascii (dec i.val) ++ [95] <+: encKey k) ∧
      ¬ (encPathV fs ++ [95] <+: encKey k) := by
  obtain ⟨⟨ch, hC, hlast, hN, -, hfr⟩, r, hr, -⟩ := of_spec_eq (pair_key.spec T (some g) path (some i)) hpair k rfl
  have hne_ch : ch ≠ [] := by intro h; simp [h] at hlast
  let fs := framesOf T ch (pathOf T g.val) path.val
  have hne_fs : fs ≠ [] := by
    intro h
    have := congrArg List.length h
    simp [fs, framesOf] at this
    exact hne_ch this
  have hframes : framesV k = passV fs i := by
    rw [framesV_of_map_frameView, hfr]
    exact framesOfWithItem_as_framesOf T ch (pathOf T g.val) path.val i
  have hwf_k := wf_views k hk
  have hwf_fs : ∀ v ∈ fs, WfV v := by
    intro v hv
    have hdl := List.dropLast_append_getLast hne_fs
    rw [← hdl] at hv
    simp only [List.mem_append, List.mem_singleton] at hv
    rcases hv with hv | rfl
    · exact hwf_k v (by rw [hframes]; simp [passV]; left; exact hv)
    · have := hwf_k ((fs.getLast hne_fs).1, (fs.getLast hne_fs).2 ++ [i])
        (by rw [hframes]; simp [passV, List.getLast?_eq_some_getLast hne_fs])
      exact this
  refine ⟨ch, hC, hlast, hN, hne_fs, hwf_fs, ?_, ?_, ?_⟩
  · exact (inside_exact fs hne_fs hwf_fs k hk).mpr (by rw [hframes]; exact passV_strictlyInsideV fs hne_fs i)
  · have hown := (own_exact (passV fs i) (passV_ne fs hne_fs i) (passV_wf fs hne_fs hwf_fs i) k hk).mpr
      ⟨hframes, by simp [hr]⟩
    rw [← passV_text fs hne_fs i] at hown
    simpa [List.append_assoc] using hown
  · intro hown
    have heq := ((own_exact fs hne_fs hwf_fs k hk).mp hown).1
    rw [hframes] at heq
    exact passV_ne_self fs hne_fs i heq

/-- **`each~i_c` is disjoint from every other durability key**: it is distinct from `each`,
`each_e<s>`, `each_c`, `each~i.child`, and every sibling `each~j_c` (`i ≠ j`). -/
theorem each_item_pair_disjoint (T : places.RawTables) (hT : places.check_tables T = ok true)
    (g : Std.U32) (p : Slice Std.U32) (i : Std.U32) (k : codec.RawKey)
    (hpair : places.pair_key T (some g) p (some i) = ok (.Ok k)) :
    (∀ (g2 : Std.U32) (p2 : Slice Std.U32) (r2 : Option codec.RawRecord),
      places.group_key T g2 p2 r2 = ok (.Ok k) → False) ∧
    (∀ (s : Std.U32) (q : Slice Std.U32),
      places.site_key T s q = ok (.Ok k) → False) ∧
    (∀ (g2 : Option Std.U32) (p2 : Slice Std.U32) (j : Std.U32),
      (some g ≠ g2 ∨ i ≠ j) →
      places.pair_key T g2 p2 (some j) = ok (.Ok k) → False) := by
  obtain ⟨hp_own, hps, hpg⟩ := pair_key_of_their_own T hT
  refine ⟨?_, ?_, ?_⟩
  · intro g2 p2 r2 hg2
    obtain ⟨-, hnone, -⟩ := hpg (some g) p (some i) g2 p2 r2 k hpair hg2
    cases hnone
  · intro s q hs
    exact hps (some g) p (some i) s q k hpair hs
  · intro g2 p2 j hne hj
    obtain ⟨hg_eq, hi_eq, -⟩ := hp_own (some g) g2 p p2 (some i) (some j) k hpair hj
    rcases hne with hne | hne
    · exact hne hg_eq
    · exact hne (Option.some.inj hi_eq)

end runtara_durable_keys

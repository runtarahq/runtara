import Codec.Proofs
open Aeneas Aeneas.Std Result

set_option maxHeartbeats 1000000

namespace runtara_durable_keys

/-! # The specification of a key's text -/

/-- A lowercase letter. -/
def isLow (b : Nat) : Bool := decide (97 ≤ b) && decide (b ≤ 122)

def isDig (b : Nat) : Bool := decide (48 ≤ b) && decide (b ≤ 57)

/-- A byte of a step ID: `a-z`, `0-9` or `-`. -/
def isIdB (b : Nat) : Bool := isLow b || isDig b || b == 45

/-- A byte of a run: a record's letters where `letters`, else a step ID's. -/
def inRun (letters : Bool) (b : Nat) : Bool := if letters then isLow b else isIdB b

theorem isDig_iff (b : Nat) : isDig b = true ↔ IsDig b := by simp [isDig, IsDig]

/-- The text of passes: `~` and the number, for each. -/
def encPasses (ps : List Std.U32) : List Nat := ps.flatMap (fun p => 126 :: ascii (dec p.val))

def encFrame (f : codec.RawFrame) : List Nat := vals f.step_id.val ++ encPasses f.passes.val

/-- The text of frames, each after a `.` but the first where `first`. -/
def sepFrames : List codec.RawFrame → Bool → List Nat
  | [], _ => []
  | f :: fs, first => (if first then [] else [46]) ++ encFrame f ++ sepFrames fs false

/-- The text of a path: frames joined by `.`. -/
def encPath (fs : List codec.RawFrame) : List Nat := sepFrames fs true

def encRecord (r : codec.RawRecord) : List Nat :=
  vals r.letters.val ++ (match r.number with | some n => ascii (dec n.val) | none => [])

/-- A key's text: its path, then `_` and its record where it has one. -/
def encKey (k : codec.RawKey) : List Nat :=
  encPath k.frames.val ++ (match k.record with | some r => 95 :: encRecord r | none => [])

/-- A frame the grammar allows: a step ID of 1 to 64 of `a-z`, `0-9`, `-`. -/
def WfFrame (f : codec.RawFrame) : Prop :=
  0 < f.step_id.length ∧ f.step_id.length ≤ 64 ∧ ∀ b ∈ vals f.step_id.val, isIdB b = true

/-- A record the grammar allows: one or more lowercase letters. -/
def WfRecord (r : codec.RawRecord) : Prop :=
  0 < r.letters.length ∧ ∀ b ∈ vals r.letters.val, isLow b = true

/-- A key the grammar allows: well-formed frames and record, and at least one of the two. -/
def WfKey (k : codec.RawKey) : Prop :=
  (∀ f ∈ k.frames.val, WfFrame f) ∧ (∀ r, k.record = some r → WfRecord r) ∧
  (k.frames.val ≠ [] ∨ k.record ≠ none)

/-! # Bytes -/

@[simp] theorem deref_val {T : Type _} (v : alloc.vec.Vec T) : (alloc.vec.Vec.deref v).val = v.val := by
  simp [alloc.vec.Vec.deref, alloc.vec.Vec.val]

theorem vals_inj (a b : List Std.U8) (h : vals a = vals b) : a = b := by
  induction a generalizing b with
  | nil => cases b <;> simp_all [vals]
  | cons x xs ih =>
    cases b with
    | nil => simp [vals] at h
    | cons y ys =>
      simp only [vals_cons, List.cons.injEq] at h
      rw [UScalar.eq_of_val_eq h.1, ih ys h.2]

theorem vals_getElem! (l : List Std.U8) (j : Nat) (h : j < l.length) : (vals l)[j]! = (l[j]).val := by
  simp [vals, h]

@[step]
theorem push_all_loop.spec (src : Slice Std.U8) (out : alloc.vec.Vec Std.U8) (i : Std.Usize)
    (hi : i.val ≤ src.length) (h : out.length + (src.length - i.val) ≤ Usize.max) :
    codec.push_all_loop src out i ⦃ o => vals o.val = vals out.val ++ vals (src.val.drop i.val) ⦄ := by
  unfold codec.push_all_loop
  step*
  · have : out1.length = out.length + 1 := by simp [out1_post]
    agrind
  · have hlt : i.val < src.val.length := by simp at *; agrind
    rw [o_post, out1_post, i3_post, i2_post, vals_append, List.append_assoc]
    rw [List.drop_eq_getElem_cons hlt (l := src.val)]
    rfl
  · have : src.val.length ≤ i.val := by simp at *; agrind
    simp [List.drop_eq_nil_of_le this]
termination_by src.length - i.val
decreasing_by scalar_tac

@[step]
theorem push_all.spec (src : Slice Std.U8) (out : alloc.vec.Vec Std.U8)
    (h : out.length + src.length ≤ Usize.max) :
    codec.push_all src out ⦃ o => vals o.val = vals out.val ++ vals src.val ⦄ := by
  unfold codec.push_all
  apply WP.spec_mono (push_all_loop.spec src out 0#usize (by simp) (by simpa using h))
  intro o ho; simpa using ho

@[step]
theorem is_lower.spec (b : Std.U8) : codec.is_lower b ⦃ r => r = isLow b.val ⦄ := by
  unfold codec.is_lower isLow
  split
  · simp; agrind
  · simp; agrind

@[step]
theorem is_digit.bspec (b : Std.U8) : codec.is_digit b ⦃ r => r = isDig b.val ⦄ := by
  unfold codec.is_digit isDig
  split
  · simp; agrind
  · simp; agrind

@[step]
theorem is_id_byte.spec (b : Std.U8) : codec.is_id_byte b ⦃ r => r = isIdB b.val ⦄ := by
  unfold codec.is_id_byte
  step with is_lower.spec as ⟨b1, h1⟩
  subst h1
  split
  · simp_all [isIdB]
  · step with is_digit.bspec as ⟨b2, h2⟩
    subst h2
    split
    · simp_all [isIdB]
    · simp only [isIdB, Bool.false_eq_true, Bool.false_or, *] at *
      by_cases hb : b.val = 45
      · have : b = 45#u8 := UScalar.eq_of_val_eq (by simp [hb])
        simp [this, hb]
      · have : b ≠ 45#u8 := fun h => hb (by simp [h])
        simp [this, hb]

@[step]
theorem in_run.spec (letters : Bool) (b : Std.U8) :
    codec.in_run letters b ⦃ r => r = inRun letters b.val ⦄ := by
  unfold codec.in_run inRun
  split
  · step*
  · step*

/-- `read_run` reads the longest run from `i`: the bytes up to the first that is not in it. -/
@[step]
theorem read_run_loop.spec (bytes : Slice Std.U8) (letters : Bool) (i : Std.Usize)
    (run : alloc.vec.Vec Std.U8) (hi : i.val ≤ bytes.length)
    (h : run.length + (bytes.length - i.val) ≤ Usize.max) :
    codec.read_run_loop bytes letters i run ⦃ r =>
      i.val ≤ r.2.val ∧ r.2.val ≤ bytes.length ∧
      vals r.1.val = vals run.val ++ seg (vals bytes.val) i.val r.2.val ∧
      (∀ j, i.val ≤ j → j < r.2.val → inRun letters (vals bytes.val)[j]! = true) ∧
      (r.2.val < bytes.length → inRun letters (vals bytes.val)[r.2.val]! = false) ⦄ := by
  unfold codec.read_run_loop
  step*
  · have : run1.length = run.length + 1 := by simp [run1_post]
    agrind
  · have hlt : i.val < bytes.val.length := by simp at *; agrind
    have hiv : (vals bytes.val)[i.val]! = i2.val := by rw [i2_post]; simp [vals, hlt]
    refine ⟨by agrind, r_post1, ?_, ?_, r_post4⟩
    · have hir : i.val < r.2.val := by agrind
      rw [r_post2, run1_post, i3_post, vals_append, List.append_assoc,
        seg_cons (vals bytes.val) i.val r.2.val hir (by simp [vals]; agrind), hiv]
      rfl
    · intro j hj1 hj2
      by_cases hj : j = i.val
      · subst hj; rw [hiv]; simp_all
      · exact r_post3 j (by agrind) hj2
  · have hlt : i.val < bytes.val.length := by simp at *; agrind
    have hiv : (vals bytes.val)[i.val]! = i2.val := by rw [i2_post]; simp [vals, hlt]
    exact ⟨le_refl _, hi, by simp [seg_nil], fun j h1 h2 => absurd h2 (by agrind),
      fun _ => by rw [hiv]; simp_all⟩
  · have hge : ¬ i.val < bytes.length := by simp at *; agrind
    exact ⟨le_refl _, hi, by simp [seg_nil], fun j h1 h2 => absurd h2 (by agrind),
      fun h => absurd h hge⟩
termination_by bytes.length - i.val
decreasing_by scalar_tac

@[step]
theorem read_run.spec (bytes : Slice Std.U8) (start : Std.Usize) (letters : Bool)
    (hs : start.val ≤ bytes.length) :
    codec.read_run bytes start letters ⦃ r =>
      start.val ≤ r.2.val ∧ r.2.val ≤ bytes.length ∧
      vals r.1.val = seg (vals bytes.val) start.val r.2.val ∧
      (∀ j, start.val ≤ j → j < r.2.val → inRun letters (vals bytes.val)[j]! = true) ∧
      (r.2.val < bytes.length → inRun letters (vals bytes.val)[r.2.val]! = false) ⦄ := by
  unfold codec.read_run
  apply WP.spec_mono (read_run_loop.spec bytes letters start _ hs (by simp; scalar_tac))
  intro r hr
  simpa using hr

/-! # Lists -/

theorem seg_append (l : List Nat) (a b c : Nat) (hab : a ≤ b) (hbc : b ≤ c) :
    seg l a b ++ seg l b c = seg l a c := by
  simp only [seg]
  rw [show c - a = (b - a) + (c - b) by agrind, List.take_add, List.drop_drop]
  congr 2
  agrind

theorem seg_whole (l : List Nat) : seg l 0 l.length = l := by simp [seg]

theorem seg_mid (pre mid post : List Nat) :
    seg (pre ++ mid ++ post) pre.length (pre.length + mid.length) = mid := by
  simp [seg, List.drop_append]

theorem get_mid (pre mid post : List Nat) (k : Nat) (hk : k < mid.length) :
    (pre ++ mid ++ post)[pre.length + k]! = mid[k]! := by
  simp [List.getElem!_eq_getElem?_getD, List.getElem?_append_right, List.getElem?_append_left, hk]

theorem get_after (pre mid post : List Nat) :
    (pre ++ mid ++ post)[pre.length + mid.length]! = post[0]! := by
  simp [List.getElem!_eq_getElem?_getD, List.getElem?_append_right]

theorem getElem!_mem (l : List Nat) (k : Nat) (hk : k < l.length) : l[k]! ∈ l := by
  rw [List.getElem!_eq_getElem?_getD, List.getElem?_eq_getElem hk]
  exact List.getElem_mem hk

theorem getElem0_head? (l : List Nat) (h : 0 < l.length) : l[0]! ∈ l.head? := by
  obtain ⟨x, xs, rfl⟩ := List.exists_cons_of_ne_nil (List.ne_nil_of_length_pos h)
  simp

/-! # Frames -/

theorem encPasses_cons (p : Std.U32) (ps : List Std.U32) :
    encPasses (p :: ps) = 126 :: ascii (dec p.val) ++ encPasses ps := by
  simp [encPasses]

theorem encPasses_drop (v : List Std.U32) (j : Nat) (hj : j < v.length) :
    encPasses (v.drop j) = 126 :: ascii (dec v[j].val) ++ encPasses (v.drop (j + 1)) := by
  rw [List.drop_eq_getElem_cons hj, encPasses_cons]

@[step]
theorem encode_frame_loop.spec (v : alloc.vec.Vec Std.U32) (out : alloc.vec.Vec Std.U8)
    (j : Std.Usize) (hj : j.val ≤ v.length)
    (h : out.length + (encPasses (v.val.drop j.val)).length ≤ Usize.max) :
    codec.encode_frame_loop v out j ⦃ o =>
      vals o.val = vals out.val ++ encPasses (v.val.drop j.val) ⦄ := by
  unfold codec.encode_frame_loop
  step*
  · have hlt : j.val < v.val.length := by simp at *; agrind
    have hd := congrArg List.length (encPasses_drop v.val j.val hlt)
    simp at hd
    simp at h ⊢
    agrind
  · have hlt : j.val < v.val.length := by simp at *; agrind
    have hd := congrArg List.length (encPasses_drop v.val j.val hlt)
    simp [ascii] at hd
    have : out1.length = out.length + 1 := by simp [out1_post]
    rw [i1_post]
    agrind
  · have hlt : j.val < v.val.length := by simp at *; agrind
    have hd := congrArg List.length (encPasses_drop v.val j.val hlt)
    simp [ascii] at hd
    have h1 : out1.length = out.length + 1 := by simp [out1_post]
    have h2 := congrArg List.length out2_post
    simp [vals, ascii] at h2
    rw [j1_post]
    rw [i1_post] at h2
    agrind
  · have hlt : j.val < v.val.length := by simp at *; agrind
    rw [o_post, out2_post, out1_post, j1_post, encPasses_drop v.val j.val hlt, i1_post]
    simp
  · have : v.val.length ≤ j.val := by simp at *; agrind
    simp [List.drop_eq_nil_of_le this, encPasses]
termination_by v.length - j.val
decreasing_by scalar_tac

@[step]
theorem encode_frame.spec (f : codec.RawFrame) (out : alloc.vec.Vec Std.U8)
    (h : out.length + (encFrame f).length ≤ Usize.max) :
    codec.encode_frame f out ⦃ o => vals o.val = vals out.val ++ encFrame f ⦄ := by
  have hl : (encFrame f).length = f.step_id.length + (encPasses f.passes.val).length := by
    simp [encFrame, vals]
  unfold codec.encode_frame
  step*
  · simp; agrind
  · have := congrArg List.length out1_post
    simp [vals] at this
    simp
    agrind
  · rw [o_post, out1_post]; simp [encFrame]

/-- Reading passes back: where the bytes at `i` are the text of `ps`, followed by a byte that
is neither `~` nor a digit, or by the end. -/
theorem decode_frame_loop.complete (bytes : Slice Std.U8) (pre rest : List Nat)
    (ps : List Std.U32) (i : Std.Usize) (acc : alloc.vec.Vec Std.U32) (e : Std.Usize)
    (hb : vals bytes.val = pre ++ encPasses ps ++ rest) (hi : i.val = pre.length)
    (hrest : ∀ b ∈ rest.head?, b ≠ 126 ∧ ¬ IsDig b)
    (hacc : acc.length + (bytes.length - i.val) ≤ Usize.max) :
    codec.decode_frame_loop bytes i acc false e ⦃ r =>
      r.1.val = pre.length + (encPasses ps).length ∧ r.2.1.val = acc.val ++ ps ∧
      r.2.2.1 = false ⦄ := by
  induction ps generalizing pre i acc with
  | nil =>
    unfold codec.decode_frame_loop
    simp only [Bool.false_eq_true, ite_false]
    split
    · have hlt : i.val < bytes.val.length := by simp at *; agrind
      step as ⟨i2, i2_post⟩
      split
      · -- the byte after the passes is no `~`
        exfalso
        have hv : (vals bytes.val)[i.val]! = i2.val := by rw [i2_post]; simp [vals, hlt]
        have h126 : i2.val = 126 := by rw [‹i2 = 126#u8›]; rfl
        have hget := get_after pre (encPasses []) rest
        rw [show (encPasses []).length = 0 from rfl, Nat.add_zero, ← hb, ← hi, hv, h126] at hget
        have hr : 0 < rest.length := by
          have := congrArg List.length hb; simp [encPasses, vals] at this; agrind
        exact (hrest _ (getElem0_head? rest hr)).1 hget.symm
      · simp [encPasses, hi]
    · simp [encPasses, hi]
  | cons p ps ih =>
    unfold codec.decode_frame_loop
    simp only [Bool.false_eq_true, ite_false]
    have hlen := congrArg List.length hb
    simp [encPasses_cons, vals, ascii] at hlen
    have hlt : i.val < bytes.val.length := by agrind
    have h126 : (vals bytes.val)[i.val]! = 126 := by
      rw [hb, hi]
      have := get_mid pre (encPasses (p :: ps)) rest 0 (by simp [encPasses_cons])
      simp [encPasses_cons] at this ⊢
    have hb' : vals bytes.val = (pre ++ [126]) ++ ascii (dec p.val) ++ (encPasses ps ++ rest) := by
      rw [hb, encPasses_cons]; simp
    have hnd : NoDigit (encPasses ps ++ rest) := by
      intro b hb2
      cases ps with
      | nil => simp [encPasses] at hb2; exact (hrest b hb2).2
      | cons q qs => simp [encPasses_cons] at hb2; subst hb2; simp
    have hif : i < bytes.len := by simp; agrind
    simp only [hif, ite_true]
    step as ⟨i2, i2_post⟩
    have hi2 : i2 = 126#u8 := by
      have : i2.val = 126 := by rw [i2_post, ← vals_getElem! _ _ hlt]; exact h126
      apply UScalar.eq_of_val_eq
      simp [this]
    simp only [hi2, ite_true]
    step as ⟨i3, i3_post⟩
    step with decode_u32.spec bytes (pre ++ [126]) (encPasses ps ++ rest) p i3 hb' hnd
      (by simp [i3_post, hi]) as ⟨r, j, hr, hj⟩
    simp only [hr]
    step as ⟨acc1, hacc1⟩
    have hjv : j.val = (pre ++ [126] ++ ascii (dec p.val)).length := by
      simp [hj, i3_post, hi, ascii]; agrind
    have hal : acc1.length = acc.length + 1 := by simp [hacc1]
    apply WP.spec_mono (ih (pre ++ [126] ++ ascii (dec p.val)) j acc1
      (by rw [hb, encPasses_cons]; simp) hjv (by simp at hjv; agrind))
    intro r ⟨h1, h2, h3⟩
    refine ⟨?_, by simp [h2, hacc1], h3⟩
    rw [h1, encPasses_cons]
    simp [ascii]
    agrind
/-- Whatever the passes loop accepts is the text of the passes it gives. -/
theorem decode_frame_loop.sound (bytes : Slice Std.U8) (i : Std.Usize) (acc : alloc.vec.Vec Std.U32)
    (failed : Bool) (e : Std.Usize) (hi : i.val ≤ bytes.length)
    (hacc : acc.length + (bytes.length - i.val) ≤ Usize.max) :
    codec.decode_frame_loop bytes i acc failed e ⦃ r => r.2.2.1 = false →
      failed = false ∧ i.val ≤ r.1.val ∧ r.1.val ≤ bytes.length ∧
      ∃ ps, r.2.1.val = acc.val ++ ps ∧ seg (vals bytes.val) i.val r.1.val = encPasses ps ⦄ := by
  unfold codec.decode_frame_loop
  split
  · rename_i hf
    simp only [WP.spec_ok]
    intro h
    simp [hf] at h
  · rename_i hf
    simp only [Bool.not_eq_true] at hf
    subst hf
    dsimp only
    split
    · have hlt : i.val < bytes.val.length := by simp at *; agrind
      step as ⟨i2, i2_post⟩
      split
      · rename_i h126
        step as ⟨i3, i3_post⟩
        step with decode_u32.sound bytes i3 (by simp [i3_post]; agrind) as ⟨r, hr⟩
        cases r
        · rename_i p
          obtain ⟨n, j⟩ := p
          obtain ⟨hj1, hj2, hseg, -⟩ := hr n j rfl
          simp only
          step as ⟨acc1, hacc1⟩
          have hal : acc1.length = acc.length + 1 := by simp [hacc1]
          have hb2 : acc1.length + (bytes.length - j.val) ≤ Usize.max := by
            rw [hal]; simp only [Slice.length] at *; agrind
          apply WP.spec_mono (decode_frame_loop.sound bytes j acc1 false e hj2 hb2)
          intro r hr' hf
          obtain ⟨-, h1, h2, ps, hps, hseg'⟩ := hr' hf
          refine ⟨by agrind, h2, n :: ps, by simp [hps, hacc1], ?_⟩
          have hv : (vals bytes.val)[i.val]! = 126 := by
            rw [vals_getElem! _ _ hlt, ← i2_post, h126]; rfl
          rw [← seg_append _ i.val j.val r.1.val (by agrind) h1,
            ← seg_append _ i.val i3.val j.val (by agrind) (by agrind),
            seg_cons _ i.val i3.val (by agrind) (by simp [vals]; agrind),
            show i.val + 1 = i3.val by agrind, seg_nil, hv, hseg, hseg', encPasses_cons]
          simp
        · simp only
          unfold codec.decode_frame_loop
          simp
      · simp only [WP.spec_ok]
        intro _
        exact ⟨le_refl _, hi, [], by simp, by simp [seg_nil, encPasses]⟩
    · simp only [WP.spec_ok]
      intro _
      exact ⟨trivial, le_refl _, hi, [], by simp, by simp [seg_nil, encPasses]⟩
termination_by bytes.length - i.val
decreasing_by scalar_tac

/-- What follows a frame in a key: `.`, `_`, or nothing. -/
def FrameEnd (rest : List Nat) : Prop := ∀ b ∈ rest.head?, b = 46 ∨ b = 95

theorem encPasses_head (ps : List Std.U32) (h : ps ≠ []) : (encPasses ps)[0]! = 126 := by
  obtain ⟨p, ps, rfl⟩ := List.exists_cons_of_ne_nil h
  simp [encPasses_cons]

theorem vec_eq_of_vals (a b : alloc.vec.Vec Std.U8) (h : vals a.val = vals b.val) : a = b :=
  alloc.vec.Vec.ext a b (vals_inj _ _ h)

/-- `decode_frame` reads back a well-formed frame, followed by `.`, `_` or the end. -/
@[step]
theorem decode_frame.complete (bytes : Slice Std.U8) (pre rest : List Nat) (f : codec.RawFrame)
    (start : Std.Usize) (hb : vals bytes.val = pre ++ encFrame f ++ rest) (hf : WfFrame f)
    (hrest : FrameEnd rest) (hs : start.val = pre.length) :
    codec.decode_frame bytes start ⦃ r =>
      ∃ i : Std.Usize, r = .Ok (f, i) ∧ i.val = start.val + (encFrame f).length ⦄ := by
  obtain ⟨hf0, hf64, hfid⟩ := hf
  have hlen := congrArg List.length hb
  simp [encFrame, vals] at hlen
  have hb2 : vals bytes.val = pre ++ vals f.step_id.val ++ (encPasses f.passes.val ++ rest) := by
    rw [hb]; simp [encFrame]
  have hidl : (vals f.step_id.val).length = f.step_id.length := by simp [vals]
  unfold codec.decode_frame
  step with read_run.spec bytes start false (by simp; agrind) as ⟨run, i, h1, h2, h3, h4, h5⟩
  -- the run is the step ID: every byte of it is an id byte, and the next one is not
  have hend : i.val = start.val + f.step_id.length := by
    by_contra hne
    rcases Nat.lt_or_gt_of_ne hne with hlt | hgt
    · have hk : i.val - start.val < (vals f.step_id.val).length := by rw [hidl]; agrind
      have hget := get_mid pre (vals f.step_id.val) (encPasses f.passes.val ++ rest) (i.val - start.val) hk
      rw [← hb2, show pre.length + (i.val - start.val) = i.val by agrind] at hget
      have hmem := getElem!_mem _ _ hk
      have hx : inRun false ((vals f.step_id.val)[i.val - start.val]!) = true := by
        simp only [inRun, Bool.false_eq_true, ite_false]; exact hfid _ hmem
      have := h5 (by simp at h2 ⊢; agrind)
      rw [hget, hx] at this
      exact Bool.noConfusion this
    · have hget := get_after pre (vals f.step_id.val) (encPasses f.passes.val ++ rest)
      rw [← hb2, hidl, ← hs] at hget
      have := h4 (start.val + f.step_id.length) (by agrind) hgt
      rw [hget] at this
      by_cases hp : f.passes.val = []
      · simp only [hp, encPasses, List.flatMap_nil, List.nil_append] at this
        have hr : 0 < rest.length := by
          simp [hp, encPasses] at hlen; simp at h2; agrind
        rcases hrest _ (getElem0_head? rest hr) with h | h <;>
          simp [h, inRun, isIdB, isLow, isDig] at this
      · have : (encPasses f.passes.val ++ rest)[0]! = 126 := by
          have hl : 0 < (encPasses f.passes.val).length := by
            obtain ⟨p, ps, hps⟩ := List.exists_cons_of_ne_nil hp
            simp [hps, encPasses_cons]
          rw [List.getElem!_eq_getElem?_getD, List.getElem?_append_left hl,
            ← List.getElem!_eq_getElem?_getD, encPasses_head _ hp]
        simp_all [inRun, isIdB, isLow, isDig]
  have hrun : run = f.step_id := by
    apply vec_eq_of_vals
    rw [h3, hend, ← hidl, hb2, hs]
    exact seg_mid _ _ _
  subst hrun
  have hl0 : ¬ (f.step_id.len = 0#usize) := by
    intro h; have := congrArg UScalar.val h; simp at this; agrind
  have hl64 : ¬ (f.step_id.len > codec.MAX_STEP_ID) := by
    simp [codec.MAX_STEP_ID]; agrind
  simp only [hl0, hl64, ite_false]
  step with decode_frame_loop.complete bytes (pre ++ vals f.step_id.val) rest f.passes.val i (alloc.vec.Vec.new Std.U32) 0#usize
    (by rw [hb2]; simp) (by simp [hend, hs, hidl])
    (fun b hb => by rcases hrest b hb with h | h <;> simp [h, IsDig])
    (by simp; agrind)
    as ⟨i3, passes, failed, err, hi3, hps, hfl⟩
  have hpe : passes = f.passes := alloc.vec.Vec.ext _ _ (by simp [hps])
  subst hfl hpe
  simp only [Bool.false_eq_true, ite_false, WP.spec_ok]
  refine ⟨i3, by cases f; rfl, ?_⟩
  rw [hi3]
  simp [encFrame, hs, vals]
  agrind

/-- Whatever `decode_frame` reads is a well-formed frame's text. -/
theorem decode_frame.sound (bytes : Slice Std.U8) (start : Std.Usize) (hs : start.val ≤ bytes.length) :
    codec.decode_frame bytes start ⦃ r => ∀ (f : codec.RawFrame) (i : Std.Usize), r = .Ok (f, i) →
      WfFrame f ∧ start.val ≤ i.val ∧ i.val ≤ bytes.length ∧
      seg (vals bytes.val) start.val i.val = encFrame f ⦄ := by
  unfold codec.decode_frame
  step with read_run.spec bytes start false hs as ⟨run, i, h1, h2, h3, h4, h5⟩
  split
  · simp
  · split
    · simp
    · rename_i hl0 hl64
      step with decode_frame_loop.sound bytes i (alloc.vec.Vec.new Std.U32) false 0#usize h2
        (by simp; agrind) as ⟨i3, passes, failed, err, hpost⟩
      split
      · simp
      · rename_i hfl
        simp only [Bool.not_eq_true] at hfl
        obtain ⟨hi, hi3, ps, hps, hseg⟩ := hpost hfl
        simp only [WP.spec_ok]
        intro f j h
        simp only [core.result.Result.Ok.injEq, Prod.mk.injEq] at h
        obtain ⟨rfl, rfl⟩ := h
        have hpe : passes.val = ps := by simp [hps]
        refine ⟨⟨?_, ?_, ?_⟩, le_trans h1 hi, hi3, ?_⟩
        · have : run.len.val ≠ 0 := fun h => hl0 (UScalar.eq_of_val_eq (by simp [h]))
          simp at this; simp; agrind
        · simp [codec.MAX_STEP_ID] at hl64; simp; agrind
        · rw [h3]
          exact seg_forall _ _ _ _ (by simpa [vals] using h2)
            (fun j hj1 hj2 => by have := h4 j hj1 hj2; simpa [inRun] using this)
        · rw [← seg_append _ _ _ _ h1 hi, ← h3, hseg, ← hpe]
          rfl

theorem isDig_ascii (d : Nat) (h : d < 10) : isDig (48 + d) = true := by
  simp only [isDig, Bool.and_eq_true, decide_eq_true_eq]; constructor <;> agrind

/-! # Records -/

@[step]
theorem encode_record.spec (r : codec.RawRecord) (out : alloc.vec.Vec Std.U8)
    (h : out.length + (encRecord r).length ≤ Usize.max) :
    codec.encode_record r out ⦃ o => vals o.val = vals out.val ++ encRecord r ⦄ := by
  unfold codec.encode_record
  cases hn : r.number with
  | none =>
    have he : encRecord r = vals r.letters.val := by simp [encRecord, hn]
    have hl : (encRecord r).length = r.letters.length := by simp [he, vals]
    step with push_all.spec as ⟨out1, out1_post⟩
    · have : (alloc.vec.Vec.deref r.letters).length = r.letters.length := by simp [Slice.length]
      agrind
    rw [out1_post, he]; simp
  | some n =>
    have he : encRecord r = vals r.letters.val ++ ascii (dec n.val) := by simp [encRecord, hn]
    have hl : (encRecord r).length = r.letters.length + (dec n.val).length := by
      simp [he, vals, ascii]
    step with push_all.spec as ⟨out1, out1_post⟩
    · have : (alloc.vec.Vec.deref r.letters).length = r.letters.length := by simp [Slice.length]
      agrind
    have hl1 : out1.length = out.length + r.letters.length := by
      have := congrArg List.length out1_post; simp [vals] at this; simp; agrind
    step with encode_u32.spec as ⟨o, ho⟩
    rw [ho, out1_post, he]; simp

/-- `decode_record` reads back a well-formed record that ends the text. -/
@[step]
theorem decode_record.complete (bytes : Slice Std.U8) (pre : List Nat) (r : codec.RawRecord)
    (start : Std.Usize) (hb : vals bytes.val = pre ++ encRecord r) (hr : WfRecord r)
    (hs : start.val = pre.length) :
    codec.decode_record bytes start ⦃ res =>
      ∃ i : Std.Usize, res = .Ok (r, i) ∧ i.val = start.val + (encRecord r).length ⦄ := by
  obtain ⟨hr0, hrl⟩ := hr
  have hll : (vals r.letters.val).length = r.letters.length := by simp [vals]
  -- what follows the letters: the number's digits, or nothing
  set tail : List Nat := (match r.number with | some n => ascii (dec n.val) | none => []) with htail
  have hb2 : vals bytes.val = pre ++ vals r.letters.val ++ tail := by
    rw [hb]; simp [encRecord, htail]
  have hlen := congrArg List.length hb2
  simp [vals] at hlen
  have htnl : tail.length = 0 ∨ isLow (tail[0]!) = false := by
    cases hn : r.number with
    | none => left; simp [htail, hn]
    | some n =>
      right
      have hne := dec_ne_nil n.val
      obtain ⟨d, ds, hds⟩ := List.exists_cons_of_ne_nil hne
      have hd := dec_digits n.val d (by simp [hds])
      simp [htail, hn, hds, ascii, isLow]
      agrind
  unfold codec.decode_record
  step with read_run.spec bytes start true (by simp; agrind) as ⟨run, i, h1, h2, h3, h4, h5⟩
  have hend : i.val = start.val + r.letters.length := by
    by_contra hne
    rcases Nat.lt_or_gt_of_ne hne with hlt | hgt
    · have hk : i.val - start.val < (vals r.letters.val).length := by rw [hll]; agrind
      have hget := get_mid pre (vals r.letters.val) tail (i.val - start.val) hk
      rw [← hb2, show pre.length + (i.val - start.val) = i.val by agrind] at hget
      have hx : inRun true ((vals r.letters.val)[i.val - start.val]!) = true := by
        simp only [inRun, ite_true]; exact hrl _ (getElem!_mem _ _ hk)
      have := h5 (by simp at h2 ⊢; agrind)
      rw [hget, hx] at this
      exact Bool.noConfusion this
    · have hget := get_after pre (vals r.letters.val) tail
      rw [← hb2, hll, ← hs] at hget
      have := h4 (start.val + r.letters.length) (by agrind) hgt
      rw [hget] at this
      rcases htnl with h | h
      · simp at h2; agrind
      · simp only [inRun, ite_true] at this; rw [this] at h; exact Bool.noConfusion h
  have hrun : run = r.letters := by
    apply vec_eq_of_vals
    rw [h3, hend, ← hll, hb2, hs]
    exact seg_mid _ _ _
  subst hrun
  have hl0 : ¬ (r.letters.len = 0#usize) := by
    intro h; have := congrArg UScalar.val h; simp at this; agrind
  simp only [hl0, ite_false]
  cases hn : r.number with
  | none =>
    have ht : tail = [] := by simp [htail, hn]
    have hie : ¬ (i < bytes.len) := by simp [ht] at hlen; simp; agrind
    simp only [hie, ite_false, WP.spec_ok]
    have hre : ({ letters := r.letters, number := none } : codec.RawRecord) = r := by
      cases r; simp only [codec.RawRecord.mk.injEq, true_and]; exact hn.symm
    refine ⟨i, by rw [hre], ?_⟩
    simp [encRecord, hn, vals]; agrind
  | some n =>
    have ht : tail = ascii (dec n.val) := by simp [htail, hn]
    have hb3 : vals bytes.val = (pre ++ vals r.letters.val) ++ ascii (dec n.val) ++ [] := by
      rw [hb2, ht]; simp
    have hne := dec_ne_nil n.val
    have hdl : 0 < (dec n.val).length := List.length_pos_of_ne_nil hne
    have hlt : i.val < bytes.val.length := by simp [ht, ascii] at hlen; agrind
    have hie : i < bytes.len := by simp; agrind
    simp only [hie, ite_true]
    step as ⟨i3, i3_post⟩
    have hv : i3.val = 48 + (dec n.val)[0]! := by
      have hget := get_after pre (vals r.letters.val) tail
      rw [← hb2, hll, ← hs, ← hend, ht] at hget
      rw [i3_post, ← vals_getElem! _ _ hlt, hget]
      simp [ascii, hdl]
    have hd := dec_digits n.val _ (getElem!_mem _ _ hdl)
    step with is_digit.bspec as ⟨b, hbd⟩
    have hbt : b = true := by rw [hbd, hv]; exact isDig_ascii _ hd
    simp only [hbt, ite_true]
    step with decode_u32.spec bytes (pre ++ vals r.letters.val) [] n i hb3 (by simp [NoDigit])
      (by simp [hend, hs, hll]) as ⟨res, j, hres, hj⟩
    simp only [hres]
    change (ok (core.result.Result.Ok ({ letters := r.letters, number := some n }, j)) : Result _) ⦃
      res => ∃ i : Std.Usize, res = .Ok (r, i) ∧ i.val = start.val + (encRecord r).length ⦄
    simp only [WP.spec_ok]
    have hre : ({ letters := r.letters, number := some n } : codec.RawRecord) = r := by
      cases r; simp only [codec.RawRecord.mk.injEq, true_and]; exact hn.symm
    refine ⟨j, by rw [hre], ?_⟩
    rw [hj, hend]
    simp [encRecord, hn, vals, ascii]
    agrind

/-- Whatever `decode_record` reads is a well-formed record's text. -/
theorem decode_record.sound (bytes : Slice Std.U8) (start : Std.Usize) (hs : start.val ≤ bytes.length) :
    codec.decode_record bytes start ⦃ res => ∀ (r : codec.RawRecord) (i : Std.Usize), res = .Ok (r, i) →
      WfRecord r ∧ start.val ≤ i.val ∧ i.val ≤ bytes.length ∧
      seg (vals bytes.val) start.val i.val = encRecord r ⦄ := by
  unfold codec.decode_record
  step with read_run.spec bytes start true hs as ⟨run, i, h1, h2, h3, h4, h5⟩
  have hwf : 0 < run.length → WfRecord { letters := run, number := none } := by
    intro h0
    refine ⟨h0, ?_⟩
    rw [h3]
    exact seg_forall _ _ _ _ (by simpa [vals] using h2)
      (fun j hj1 hj2 => by have := h4 j hj1 hj2; simpa [inRun] using this)
  split
  · simp
  · rename_i hl0
    have h0 : 0 < run.length := by
      have : run.len.val ≠ 0 := fun h => hl0 (UScalar.eq_of_val_eq (by simp [h]))
      simp at this; simp; agrind
    obtain ⟨-, hlet⟩ := hwf h0
    split
    · have hlt : i.val < bytes.val.length := by simp at *; agrind
      step as ⟨i3, i3_post⟩
      step with is_digit.bspec as ⟨b, hbd⟩
      split
      · step with decode_u32.sound bytes i h2 as ⟨res, hres⟩
        cases res
        · rename_i p
          obtain ⟨n, j⟩ := p
          obtain ⟨hj1, hj2, hseg, -⟩ := hres n j rfl
          change (ok (core.result.Result.Ok ({ letters := run, number := some n }, j)) : Result _) ⦃
            res => ∀ (r : codec.RawRecord) (i : Std.Usize), res = .Ok (r, i) →
              WfRecord r ∧ start.val ≤ i.val ∧ i.val ≤ bytes.length ∧
              seg (vals bytes.val) start.val i.val = encRecord r ⦄
          simp only [WP.spec_ok]
          intro r k h
          simp only [core.result.Result.Ok.injEq, Prod.mk.injEq] at h
          obtain ⟨rfl, rfl⟩ := h
          refine ⟨⟨h0, hlet⟩, by agrind, hj2, ?_⟩
          rw [← seg_append _ _ _ _ h1 (by agrind), ← h3, hseg]
          simp [encRecord]
        · simp
      · simp only [WP.spec_ok]
        intro r k h
        simp only [core.result.Result.Ok.injEq, Prod.mk.injEq] at h
        obtain ⟨rfl, rfl⟩ := h
        exact ⟨⟨h0, hlet⟩, h1, h2, by rw [← h3]; simp [encRecord]⟩
    · simp only [WP.spec_ok]
      intro r k h
      simp only [core.result.Result.Ok.injEq, Prod.mk.injEq] at h
      obtain ⟨rfl, rfl⟩ := h
      exact ⟨⟨h0, hlet⟩, h1, h2, by rw [← h3]; simp [encRecord]⟩

/-! # Paths and keys -/

theorem sepFrames_false (l : List codec.RawFrame) :
    sepFrames l false = if l = [] then [] else 46 :: sepFrames l true := by
  cases l <;> simp [sepFrames]

theorem sepFrames_drop (l : List codec.RawFrame) (i : Nat) (first : Bool) (h : i < l.length) :
    sepFrames (l.drop i) first =
      (if first then [] else [46]) ++ encFrame l[i] ++ sepFrames (l.drop (i + 1)) false := by
  rw [List.drop_eq_getElem_cons h, sepFrames]

@[step]
theorem encode_path_loop.spec (frames : Slice codec.RawFrame) (out : alloc.vec.Vec Std.U8)
    (i : Std.Usize) (hi : i.val ≤ frames.length)
    (h : out.length + (sepFrames (frames.val.drop i.val) (i.val == 0)).length ≤ Usize.max) :
    codec.encode_path_loop frames out i ⦃ o =>
      vals o.val = vals out.val ++ sepFrames (frames.val.drop i.val) (i.val == 0) ⦄ := by
  unfold codec.encode_path_loop
  dsimp only
  split
  · have hlt : i.val < frames.val.length := by simp at *; agrind
    have hd := sepFrames_drop frames.val i.val (i.val == 0) hlt
    have hdl := congrArg List.length hd
    simp only [List.length_append] at hdl
    -- the separator, where this is not the first frame
    have hsep : (if i > 0#usize then alloc.vec.Vec.push out 46#u8 else ok out) ⦃ o1 =>
        vals o1.val = vals out.val ++ (if (i.val == 0) then [] else [46]) ⦄ := by
      split
      · have : ¬ (i.val == 0) = true := by simp; scalar_tac
        step*
        simp [o1_post, this]
      · have : (i.val == 0) = true := by simp; scalar_tac
        simp [this]
    apply WP.spec_bind hsep
    intro out1 hout1
    have hl1 : out1.length = out.length + (if (i.val == 0) then [] else [46]).length := by
      have := congrArg List.length hout1; simp [vals] at this; simp; agrind
    step as ⟨rf, hrf⟩
    step with encode_frame.spec as ⟨out2, hout2⟩
    have hl2 : out2.length = out1.length + (encFrame frames.val[i.val]).length := by
      have := congrArg List.length hout2; simp [vals] at this; simp; rw [hrf] at this; agrind
    step as ⟨i2, hi2⟩
    step with encode_path_loop.spec frames out2 i2 (by simp at *; agrind)
      (by rw [hi2]; simp; agrind) as ⟨o, ho⟩
    rw [ho, hout2, hout1, hi2, hrf, hd]
    simp
  · have : frames.val.length ≤ i.val := by simp at *; agrind
    simp [List.drop_eq_nil_of_le this, sepFrames]
termination_by frames.length - i.val
decreasing_by scalar_tac

@[step]
theorem encode.spec (k : codec.RawKey) (h : (encKey k).length ≤ Usize.max) :
    codec.encode k ⦃ o => vals o.val = encKey k ⦄ := by
  unfold codec.encode
  have hpl : (encPath k.frames.val).length ≤ (encKey k).length := by simp [encKey]
  step with encode_path_loop.spec as ⟨out, hout⟩
  · simp [encPath] at hpl ⊢; agrind
  cases hr : k.record with
  | none =>
    simp only [WP.spec_ok]
    rw [hout]; simp [encKey, hr, encPath]
  | some r =>
    have hk : encKey k = encPath k.frames.val ++ 95 :: encRecord r := by simp [encKey, hr]
    have hol : out.length = (encPath k.frames.val).length := by
      have := congrArg List.length hout; simp [vals, encPath] at this
      simp only [alloc.vec.Vec.length]; rw [this]; rfl
    have hkl := congrArg List.length hk
    simp at hkl
    step as ⟨out1, hout1⟩
    step with encode_record.spec as ⟨o, ho⟩
    rw [ho, hout1, hk]
    simp [hout, encPath]

theorem encPath_cons (f : codec.RawFrame) (gs : List codec.RawFrame) :
    encPath (f :: gs) = encFrame f ++ sepFrames gs false := by
  simp [encPath, sepFrames]

/-- The frame loop reads back well-formed frames, joined by `.`, followed by what may end a path. -/
theorem decode_loop.complete (bytes : Slice Std.U8) (pre tail : List Nat) (fs : List codec.RawFrame)
    (i : Std.Usize) (acc : alloc.vec.Vec codec.RawFrame) (err : codec.DecodeError)
    (hb : vals bytes.val = pre ++ encPath fs ++ tail) (hne : fs ≠ [])
    (hwf : ∀ f ∈ fs, WfFrame f) (htail : ∀ b ∈ tail.head?, b = 95) (hi : i.val = pre.length)
    (hacc : acc.length + (bytes.length - i.val) ≤ Usize.max) :
    codec.decode_loop bytes i acc false err true ⦃ r =>
      r.1.val = pre.length + (encPath fs).length ∧ r.2.1.val = acc.val ++ fs ∧ r.2.2.1 = false ⦄ := by
  induction fs generalizing pre i acc with
  | nil => contradiction
  | cons f gs ih =>
    have hb2 : vals bytes.val = pre ++ encFrame f ++ (sepFrames gs false ++ tail) := by
      rw [hb, encPath_cons]; simp
    have hlen := congrArg List.length hb2
    simp [vals] at hlen
    have hfl : 0 < (encFrame f).length := by
      obtain ⟨h0, -, -⟩ := hwf f (by simp)
      simp [encFrame, vals]; agrind
    have hend : FrameEnd (sepFrames gs false ++ tail) := by
      intro b hb3
      cases gs with
      | nil => simp [sepFrames] at hb3; right; exact htail b hb3
      | cons g gs' => simp [sepFrames] at hb3; left; exact hb3
    unfold codec.decode_loop
    simp only [ite_true, Bool.false_eq_true, ite_false]
    step with decode_frame.complete bytes pre (sepFrames gs false ++ tail) f i hb2
      (hwf f (by simp)) hend hi as ⟨res, j, hres, hj⟩
    subst hres
    change (do
        let frames1 ← alloc.vec.Vec.push acc f
        if j < Slice.len bytes then do
          let i2 ← Slice.index_usize bytes j
          if i2 = 46#u8 then do
            let i3 ← j + 1#usize
            codec.decode_loop bytes i3 frames1 false err true
          else codec.decode_loop bytes j frames1 false err false
        else codec.decode_loop bytes j frames1 false err false) ⦃ r =>
      r.1.val = pre.length + (encPath (f :: gs)).length ∧ r.2.1.val = acc.val ++ f :: gs ∧
        r.2.2.1 = false ⦄
    have hlt0 : i.val < bytes.val.length := by agrind
    step as ⟨acc1, hacc1⟩
    have hal : acc1.length = acc.length + 1 := by simp [hacc1]
    cases gs with
    | nil =>
      have hjl : j.val = pre.length + (encPath [f]).length := by
        rw [hj, hi]; simp [encPath, sepFrames]
      have hdone : codec.decode_loop bytes j acc1 false err false ⦃ r =>
          r.1.val = pre.length + (encPath [f]).length ∧ r.2.1.val = acc.val ++ [f] ∧
          r.2.2.1 = false ⦄ := by
        unfold codec.decode_loop
        simp [hjl, hacc1]
      split
      · step as ⟨i2, i2_post⟩
        split
        · -- a `.` cannot follow the last frame
          exfalso
          rename_i h46
          have hjlt : j.val < bytes.val.length := by simp at *; agrind
          have hget := get_after pre (encFrame f) (sepFrames [] false ++ tail)
          rw [← hb2, ← hi, ← hj, show sepFrames [] false = [] from rfl, List.nil_append] at hget
          have hv : i2.val = 46 := by rw [h46]; rfl
          rw [i2_post, ← vals_getElem! _ _ hjlt, hget] at hv
          have ht : 0 < tail.length := by simp [sepFrames] at hlen; agrind
          have := htail _ (getElem0_head? tail ht)
          rw [hv] at this
          exact absurd this (by decide)
        · exact hdone
      · exact hdone
    | cons g gs' =>
      have hsf : sepFrames (g :: gs') false = 46 :: encPath (g :: gs') := by
        rw [sepFrames_false]; simp; rfl
      have hpl := congrArg List.length hsf
      simp only [List.length_cons] at hpl
      have hjlt : j.val < bytes.val.length := by simp [hsf] at hlen; agrind
      have hjl : j < bytes.len := by simp; agrind
      simp only [hjl, ite_true]
      step as ⟨i2, i2_post⟩
      have h46 : i2 = 46#u8 := by
        have hget := get_after pre (encFrame f) (sepFrames (g :: gs') false ++ tail)
        rw [← hb2, ← hi, ← hj, hsf] at hget
        have : i2.val = 46 := by rw [i2_post, ← vals_getElem! _ _ hjlt, hget]; simp
        exact UScalar.eq_of_val_eq (by simp [this])
      simp only [h46, ite_true]
      step as ⟨i3, i3_post⟩
      have hb3 : vals bytes.val = (pre ++ encFrame f ++ [46]) ++ encPath (g :: gs') ++ tail := by
        rw [hb2, hsf]; simp
      apply WP.spec_mono (ih (pre ++ encFrame f ++ [46]) i3 acc1 hb3 (by simp)
        (fun x hx => hwf x (by simp_all)) (by simp [i3_post, hj, hi]; agrind)
        (by rw [hal]; simp at hacc ⊢; agrind))
      intro r ⟨h1, h2, h3⟩
      refine ⟨?_, by simp [h2, hacc1], h3⟩
      rw [h1]
      simp [encPath, sepFrames]
      agrind

/-- Whatever the frame loop accepts is the text of well-formed frames, joined by `.`, and no `.`
follows it. -/
theorem decode_loop.sound (bytes : Slice Std.U8) (i : Std.Usize) (acc : alloc.vec.Vec codec.RawFrame)
    (failed : Bool) (err : codec.DecodeError) (more : Bool) (hi : i.val ≤ bytes.length)
    (hacc : acc.length + (bytes.length - i.val) ≤ Usize.max) :
    codec.decode_loop bytes i acc failed err more ⦃ r => r.2.2.1 = false →
      failed = false ∧ i.val ≤ r.1.val ∧ r.1.val ≤ bytes.length ∧
      ∃ fs, r.2.1.val = acc.val ++ fs ∧ (∀ f ∈ fs, WfFrame f) ∧
        (more = true → fs ≠ [] ∧ seg (vals bytes.val) i.val r.1.val = encPath fs ∧
          (r.1.val < bytes.length → (vals bytes.val)[r.1.val]! ≠ 46)) ∧
        (more = false → fs = [] ∧ r.1.val = i.val) ⦄ := by
  -- the loop stops at once where it has no more to read
  have hnow : ∀ (k : Std.Usize) (a : alloc.vec.Vec codec.RawFrame) (fl : Bool) (e : codec.DecodeError),
      codec.decode_loop bytes k a fl e false = ok (k, a, fl, e) := by
    intro k a fl e; unfold codec.decode_loop; simp
  unfold codec.decode_loop
  split
  · rename_i hm
    subst hm
    split
    · rename_i hf
      simp only [WP.spec_ok]; intro h; simp [hf] at h
    · rename_i hf
      simp only [Bool.not_eq_true] at hf
      subst hf
      step with decode_frame.sound bytes i hi as ⟨res, hres⟩
      cases res
      · rename_i p
        obtain ⟨f, j⟩ := p
        obtain ⟨hwf, hij, hj, hseg⟩ := hres f j rfl
        have hfl : 0 < (encFrame f).length := by
          obtain ⟨h0, -, -⟩ := hwf; simp [encFrame, vals]; agrind
        have hlt : i.val < j.val := by
          have := seg_length (vals bytes.val) i.val j.val (by simpa [vals] using hj)
          rw [hseg] at this; agrind
        change (do
            let frames1 ← alloc.vec.Vec.push acc f
            if j < Slice.len bytes then do
              let i2 ← Slice.index_usize bytes j
              if i2 = 46#u8 then do
                let i3 ← j + 1#usize
                codec.decode_loop bytes i3 frames1 false err true
              else codec.decode_loop bytes j frames1 false err false
            else codec.decode_loop bytes j frames1 false err false) ⦃ r => r.2.2.1 = false →
          i.val ≤ r.1.val ∧ r.1.val ≤ bytes.length ∧
          ∃ fs, r.2.1.val = acc.val ++ fs ∧ (∀ f ∈ fs, WfFrame f) ∧
            fs ≠ [] ∧ seg (vals bytes.val) i.val r.1.val = encPath fs ∧
            (r.1.val < bytes.length → (vals bytes.val)[r.1.val]! ≠ 46) ∧
            (true = false → fs = [] ∧ r.1.val = i.val) ⦄
        step as ⟨acc1, hacc1⟩
        have hal : acc1.length = acc.length + 1 := by simp [hacc1]
        -- the frame was the last one: the loop stops after it
        have hlast : (j.val < bytes.length → (vals bytes.val)[j.val]! ≠ 46) →
            codec.decode_loop bytes j acc1 false err false ⦃ r => r.2.2.1 = false →
              i.val ≤ r.1.val ∧ r.1.val ≤ bytes.length ∧
              ∃ fs, r.2.1.val = acc.val ++ fs ∧ (∀ f ∈ fs, WfFrame f) ∧
                fs ≠ [] ∧ seg (vals bytes.val) i.val r.1.val = encPath fs ∧
                (r.1.val < bytes.length → (vals bytes.val)[r.1.val]! ≠ 46) ∧
                (true = false → fs = [] ∧ r.1.val = i.val) ⦄ := by
          intro hn
          rw [hnow]
          simp only [WP.spec_ok]
          intro _
          refine ⟨le_of_lt hlt, hj, [f], by simp [hacc1], by simpa using hwf, by simp,
            by rw [hseg]; simp [encPath, sepFrames], hn, by simp⟩
        split
        · have hjl : j.val < bytes.val.length := by simp at *; agrind
          step as ⟨i2, i2_post⟩
          have hv : (vals bytes.val)[j.val]! = i2.val := by rw [i2_post, vals_getElem! _ _ hjl]
          split
          · rename_i h46
            step as ⟨i3, i3_post⟩
            have hb2 : acc1.length + (bytes.length - i3.val) ≤ Usize.max := by
              rw [hal]; simp at hacc ⊢; agrind
            apply WP.spec_mono (decode_loop.sound bytes i3 acc1 false err true
              (by simp [i3_post]; agrind) hb2)
            intro r hr hfl'
            obtain ⟨-, hr1, hr2, fs, hfs, hwfs, hmore, -⟩ := hr hfl'
            obtain ⟨hne, hseg', hnd⟩ := hmore rfl
            refine ⟨by agrind, hr2, f :: fs, by simp [hfs, hacc1], ?_, by simp, ?_, hnd, by simp⟩
            · intro x hx; simp at hx; rcases hx with rfl | hx; exact hwf; exact hwfs x hx
            · have h46v : (vals bytes.val)[j.val]! = 46 := by rw [hv, h46]; rfl
              rw [← seg_append _ i.val j.val r.1.val (le_of_lt hlt) (by agrind),
                ← seg_append _ j.val i3.val r.1.val (by agrind) hr1,
                seg_cons _ j.val i3.val (by agrind) (by simp [vals]; agrind),
                show j.val + 1 = i3.val by agrind, seg_nil, h46v, hseg, hseg', encPath_cons,
                sepFrames_false]
              simp [hne]
              rfl
          · rename_i h46
            apply hlast
            intro _
            rw [hv]
            intro h; apply h46; exact UScalar.eq_of_val_eq (by simp [h])
        · apply hlast
          intro h; exfalso; rename_i hjl; simp at hjl h; agrind
      · simp only
        unfold codec.decode_loop
        simp
  · rename_i hm
    simp only [Bool.not_eq_true] at hm
    subst hm
    simp only [WP.spec_ok]
    intro hf
    refine ⟨hf, le_refl _, hi, [], ?_⟩
    simp
termination_by bytes.length - i.val
decreasing_by scalar_tac

theorem vec_frames_ext (a b : alloc.vec.Vec codec.RawFrame) (h : a.val = b.val) : a = b :=
  alloc.vec.Vec.ext a b h

/-- `decode` reads a well-formed key back from its text. -/
theorem decode.complete (bytes : Slice Std.U8) (k : codec.RawKey) (hk : WfKey k)
    (hb : vals bytes.val = encKey k) :
    codec.decode bytes ⦃ r => r = .Ok k ⦄ := by
  obtain ⟨hwf, hwr, hne⟩ := hk
  have hlenb := congrArg List.length hb
  simp [vals] at hlenb
  unfold codec.decode
  by_cases hf : k.frames.val = []
  · -- a record alone: `_` and the record
    obtain ⟨rec, hr⟩ : ∃ rec, k.record = some rec := by
      cases h : k.record with
      | none => simp_all
      | some rec => exact ⟨rec, rfl⟩
    have he : encKey k = 95 :: encRecord rec := by simp [encKey, hf, hr, encPath, sepFrames]
    have hb1 : vals bytes.val = [95] ++ encRecord rec := by rw [hb, he]; rfl
    have hl0 : 0 < bytes.val.length := by simp [he] at hlenb; agrind
    have h0 : (bytes.val[0]).val = 95 := by
      rw [← vals_getElem! _ _ hl0, hb1]; rfl
    step*
    rename_i hp
    have hpe : p = (rec, i) := by rw [hp] at r_post; simpa using r_post
    subst hpe
    change (if (i != Slice.len bytes) = true then
        ok (core.result.Result.Err ({ «at» := i, expected := codec.Expected.End } : codec.DecodeError))
      else ok (core.result.Result.Ok
        ({ frames := alloc.vec.Vec.new codec.RawFrame, record := some rec } : codec.RawKey))) ⦃
        r => r = .Ok k ⦄
    have hil : i = Slice.len bytes := by
      apply UScalar.eq_of_val_eq
      simp [r_post1, i3_post, he] at hlenb ⊢; agrind
    simp only [hil, bne_self_eq_false, Bool.false_eq_true, ite_false, WP.spec_ok]
    congr 1
    cases k with
    | mk frames record =>
      simp only [codec.RawKey.mk.injEq]
      exact ⟨vec_frames_ext _ _ (by simp at hf ⊢; exact hf), hr.symm⟩
  · -- frames, then `_` and the record or nothing
    set tail : List Nat := (match k.record with | some r => 95 :: encRecord r | none => [])
      with htail
    have hbt : vals bytes.val = [] ++ encPath k.frames.val ++ tail := by
      rw [hb]; simp [encKey, htail]
    have htl : ∀ b ∈ tail.head?, b = 95 := by
      intro b hb2; cases h : k.record <;> simp_all
    obtain ⟨f0, fs0, hfs⟩ := List.exists_cons_of_ne_nil hf
    have hf0 := hwf f0 (by simp [hfs])
    obtain ⟨hf00, -, hf0id⟩ := hf0
    have hl0 : 0 < bytes.val.length := by
      have := congrArg List.length hbt
      simp [hfs, encPath_cons, encFrame, vals] at this; agrind
    have hfirst : (vals bytes.val)[0]! = (vals f0.step_id.val)[0]! := by
      rw [hbt, hfs, encPath_cons]
      have : 0 < (vals f0.step_id.val).length := by simp [vals]; agrind
      simp [encFrame, List.getElem!_eq_getElem?_getD, List.getElem?_append_left this]
    have hid := hf0id _ (getElem!_mem _ 0 (by simp [vals]; agrind))
    have hn95 : ((bytes.val[0]).val) ≠ 95 := by
      rw [← vals_getElem! _ _ hl0, hfirst]
      intro h; rw [h] at hid; simp [isIdB, isLow, isDig] at hid
    step*
    step with decode_loop.complete bytes [] tail k.frames.val 0#usize (alloc.vec.Vec.new _) _ hbt hf hwf
      htl (by simp) (by simp) as ⟨i2, frames, failed, error, hi2, hfr, hfl⟩
    have hfe : frames = k.frames := vec_frames_ext _ _ (by simp [hfr])
    subst hfl hfe
    simp only [Bool.false_eq_true, ite_false]
    have hfl0 : ¬ (k.frames.len = 0#usize) := by
      intro h; have := congrArg UScalar.val h; simp [hfs] at this
    have hkeq : ∀ rc, k.record = rc → ({ frames := k.frames, record := rc } : codec.RawKey) = k := by
      intro rc h; cases k; simp only [codec.RawKey.mk.injEq, true_and] at h ⊢; exact h.symm
    cases hr : k.record with
    | none =>
      have ht : tail = [] := by simp [htail, hr]
      have hil : i2 = Slice.len bytes := by
        apply UScalar.eq_of_val_eq
        have := congrArg List.length hbt; simp [ht, vals] at this hi2; simp; agrind
      simp only [hil, lt_self_iff_false, ite_false, bne_self_eq_false, Bool.false_eq_true, hfl0,
        WP.spec_ok]
      rw [hkeq none hr]
    | some rec =>
      have ht : tail = 95 :: encRecord rec := by simp [htail, hr]
      have hlen2 := congrArg List.length hbt
      simp [ht, vals] at hlen2
      have hlt : i2.val < bytes.val.length := by simp at hi2; agrind
      have hil : i2 < Slice.len bytes := by simp; agrind
      simp only [hil, ite_true]
      step as ⟨i4, i4_post⟩
      have h95 : i4 = 95#u8 := by
        have hget := get_after [] (encPath k.frames.val) tail
        rw [← hbt, ht] at hget
        apply UScalar.eq_of_val_eq
        rw [i4_post, ← vals_getElem! _ _ hlt]
        simp at hi2; rw [hi2]; simpa using hget
      simp only [h95, ite_true]
      step as ⟨i5, i5_post⟩
      have hbr : vals bytes.val = (encPath k.frames.val ++ [95]) ++ encRecord rec := by
        rw [hbt, ht]; simp
      step with decode_record.complete bytes (encPath k.frames.val ++ [95]) rec i5 hbr
        (hwr rec hr) (by simp at hi2; simp [i5_post, hi2]) as ⟨res, j, hres, hj⟩
      subst hres
      change (if (j != Slice.len bytes) = true then
          ok (core.result.Result.Err ({ «at» := j, expected := codec.Expected.End } : codec.DecodeError))
        else ok (core.result.Result.Ok
          ({ frames := k.frames, record := some rec } : codec.RawKey))) ⦃ r => r = .Ok k ⦄
      have hjl : j = Slice.len bytes := by
        apply UScalar.eq_of_val_eq
        simp at hi2; simp [hj, i5_post, hi2]; agrind
      simp only [hjl, bne_self_eq_false, Bool.false_eq_true, ite_false, WP.spec_ok]
      rw [hkeq (some rec) hr]

/-- Whatever `decode` accepts is a well-formed key, and the text is exactly that key's. -/
theorem decode.sound (bytes : Slice Std.U8) :
    codec.decode bytes ⦃ r => ∀ k, r = .Ok k → WfKey k ∧ vals bytes.val = encKey k ⦄ := by
  have hL : seg (vals bytes.val) 0 bytes.length = vals bytes.val := by
    have := seg_whole (vals bytes.val); simpa [vals] using this
  unfold codec.decode
  dsimp only
  split
  · step as ⟨i1, hi1⟩
    split
    · -- frames first
      step with decode_loop.sound bytes 0#usize (alloc.vec.Vec.new _) false
        { «at» := 0#usize, expected := codec.Expected.Something } true (by simp) (by simp)
        as ⟨i2, frames, failed, error, hpost⟩
      split
      · simp
      · rename_i hfl
        simp only [Bool.not_eq_true] at hfl
        obtain ⟨-, hi2, fs, hfs, hwfs, ⟨hne, hseg, hnd⟩, -⟩ := hpost hfl
        have hfe : frames.val = fs := by simp [hfs]
        have hok : ∀ rc : Option codec.RawRecord, (∀ r, rc = some r → WfRecord r) →
            vals bytes.val = encPath fs ++ (match rc with | some r => 95 :: encRecord r | none => []) →
            (ok (core.result.Result.Ok ({ frames := frames, record := rc } : codec.RawKey)) :
              Result (core.result.Result codec.RawKey codec.DecodeError)) ⦃ r =>
              ∀ k, r = .Ok k → WfKey k ∧ vals bytes.val = encKey k ⦄ := by
          intro rc hrc hv
          simp only [WP.spec_ok]
          intro k h
          simp only [core.result.Result.Ok.injEq] at h
          subst h
          refine ⟨⟨by simpa [hfe] using hwfs, hrc, Or.inl (by simpa [hfe] using hne)⟩, ?_⟩
          rw [hv]; simp [encKey, hfe]
        split
        · have hlt : i2.val < bytes.val.length := by simp at *; agrind
          step as ⟨i4, i4_post⟩
          split
          · rename_i h95'
            step as ⟨i5, i5_post⟩
            step with decode_record.sound bytes i5 (by simp [i5_post]; agrind) as ⟨res, hres⟩
            cases res
            · rename_i p
              obtain ⟨r1, j⟩ := p
              obtain ⟨hwr, hij, hj, hsegr⟩ := hres r1 j rfl
              change (if (j != Slice.len bytes) = true then
                  ok (core.result.Result.Err ({ «at» := j, expected := codec.Expected.End } : codec.DecodeError))
                else ok (core.result.Result.Ok ({ frames := frames, record := some r1 } : codec.RawKey))) ⦃
                r => ∀ k, r = .Ok k → WfKey k ∧ vals bytes.val = encKey k ⦄
              split
              · simp
              · rename_i hjl
                have hjv : j.val = bytes.length := by
                  simp at hjl; agrind
                have hv : vals bytes.val = encPath fs ++ 95 :: encRecord r1 := by
                  have h95v : (vals bytes.val)[i2.val]! = 95 := by
                    rw [vals_getElem! _ _ hlt, ← i4_post, h95']; rfl
                  rw [← hL, ← seg_append _ 0 i2.val _ (by agrind) (by agrind),
                    ← seg_append _ i2.val i5.val _ (by agrind) (by simp [i5_post]; agrind),
                    seg_cons _ i2.val i5.val (by simp [i5_post]) (by simp [vals, i5_post]; agrind),
                    show i2.val + 1 = i5.val by simp [i5_post], seg_nil, h95v, hseg, ← hjv, hsegr]
                  simp
                exact hok (some r1) (fun r h => by simp at h; subst h; exact hwr) hv
            · simp
          · split
            · simp
            · exfalso; rename_i h; simp at h; agrind
        · split
          · simp
          · rename_i hge hil
            have hiv : i2.val = bytes.length := by
              simp at hil; agrind
            have hv : vals bytes.val = encPath fs ++ [] := by
              rw [← hL, ← hiv, hseg]; simp
            split
            · simp
            · exact hok none (by simp) hv
    · -- `_` first: a record alone
      rename_i hl0 _
      have hlt0 : 0 < bytes.val.length := by simp at hl0; agrind
      split
      · rename_i h95
        step as ⟨i3, i3_post⟩
        step with decode_record.sound bytes i3 (by simp [i3_post]; agrind) as ⟨res, hres⟩
        cases res
        · rename_i p
          obtain ⟨r1, j⟩ := p
          obtain ⟨hwr, hij, hj, hsegr⟩ := hres r1 j rfl
          change (if (j != Slice.len bytes) = true then
              ok (core.result.Result.Err ({ «at» := j, expected := codec.Expected.End } : codec.DecodeError))
            else ok (core.result.Result.Ok
              ({ frames := alloc.vec.Vec.new codec.RawFrame, record := some r1 } : codec.RawKey))) ⦃
            r => ∀ k, r = .Ok k → WfKey k ∧ vals bytes.val = encKey k ⦄
          split
          · simp
          · rename_i hjl
            have hjv : j.val = bytes.length := by simp at hjl; agrind
            simp only [WP.spec_ok]
            intro k h
            simp only [core.result.Result.Ok.injEq] at h
            subst h
            refine ⟨⟨by simp, fun r h => by simp at h; subst h; exact hwr, Or.inr (by simp)⟩, ?_⟩
            have h95v : (vals bytes.val)[0]! = 95 := by
              rw [vals_getElem! _ _ hlt0, ← hi1, h95]; rfl
            rw [← hL, ← seg_append _ 0 i3.val _ (by simp) (by simp [i3_post]; agrind),
              seg_cons _ 0 i3.val (by simp [i3_post]) (by simp [vals, i3_post]; agrind),
              show 0 + 1 = i3.val by simp [i3_post], seg_nil, h95v, ← hjv, hsegr]
            simp [encKey, encPath, sepFrames]
        · simp
      · split
        · simp
        · split
          · simp
          · rename_i h; exact absurd rfl h
  · split
    · simp
    · split
      · simp
      · rename_i h; exact absurd rfl h

/-! # The two directions -/

/-- **A key reads back as itself.** `encode` writes a well-formed key's text, and `decode`
reads exactly that key back from it. -/
theorem key_round_trip (k : codec.RawKey) (hk : WfKey k) (h : (encKey k).length ≤ Usize.max) :
    codec.encode k ⦃ o => ∀ bytes : Slice Std.U8, bytes.val = o.val →
      codec.decode bytes ⦃ r => r = .Ok k ⦄ ⦄ := by
  apply WP.spec_mono (encode.spec k h)
  intro o ho bytes hb
  exact decode.complete bytes k hk (by rw [hb, ho])

/-- **A key has one text.** Whatever `decode` accepts is a well-formed key, and `encode` writes
exactly the bytes it was read from: no other text decodes to the same key. -/
theorem key_one_text (bytes : Slice Std.U8) :
    codec.decode bytes ⦃ r => ∀ k, r = .Ok k →
      WfKey k ∧ codec.encode k ⦃ o => o.val = bytes.val ⦄ ⦄ := by
  apply WP.spec_mono (decode.sound bytes)
  intro r hr k hk
  obtain ⟨hwf, hv⟩ := hr k hk
  refine ⟨hwf, ?_⟩
  have hl : (encKey k).length ≤ Usize.max := by
    rw [← hv]; simp [vals]
  apply WP.spec_mono (encode.spec k hl)
  intro o ho
  exact vals_inj _ _ (by rw [ho, hv])

end runtara_durable_keys

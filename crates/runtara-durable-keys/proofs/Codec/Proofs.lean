import Codec.Funs
open Aeneas Aeneas.Std Result

set_option maxHeartbeats 1000000

namespace runtara_durable_keys

/-! # The specification of a number's text -/

/-- The decimal digits of `n`, most significant first, with no leading zero. -/
def dec (n : Nat) : List Nat := if n < 10 then [n] else dec (n / 10) ++ [n % 10]

/-- The digits of `m` least significant first, and none for `0`: what the encoder's first
loop pushes, after the last digit. -/
def lowFirst (m : Nat) : List Nat := if m = 0 then [] else m % 10 :: lowFirst (m / 10)

/-- Digits as the bytes that write them. -/
def ascii (ds : List Nat) : List Nat := ds.map (48 + ·)

/-- The values of bytes. -/
def vals (l : List Std.U8) : List Nat := l.map (·.val)

@[simp] theorem vals_append (a b : List Std.U8) : vals (a ++ b) = vals a ++ vals b := by
  simp [vals]

@[simp] theorem vals_nil : vals [] = [] := rfl

@[simp] theorem vals_cons (x : Std.U8) (l : List Std.U8) : vals (x :: l) = x.val :: vals l := rfl

theorem lowFirst_zero : lowFirst 0 = [] := by rw [lowFirst]; simp

theorem lowFirst_pos {m : Nat} (h : m ≠ 0) : lowFirst m = m % 10 :: lowFirst (m / 10) := by
  rw [lowFirst]; simp [h]

/-- `dec` is `lowFirst`, with the last digit first, reversed. -/
theorem dec_eq (n : Nat) : dec n = (n % 10 :: lowFirst (n / 10)).reverse := by
  induction n using Nat.strong_induction_on with
  | _ n ih =>
    rw [dec]
    by_cases h : n < 10
    · have : n / 10 = 0 := by agrind
      simp [h, this, lowFirst_zero, Nat.mod_eq_of_lt h]
    · have h10 : n / 10 ≠ 0 := by agrind
      simp only [h, ite_false, ih (n / 10) (by agrind), lowFirst_pos h10, List.reverse_cons]

theorem lowFirst_length_le {m k : Nat} (h : m < 10 ^ k) : (lowFirst m).length ≤ k := by
  induction k generalizing m with
  | zero => have : m = 0 := by agrind
            simp [this, lowFirst_zero]
  | succ k ih =>
    by_cases hm : m = 0
    · simp [hm, lowFirst_zero]
    · rw [lowFirst_pos hm]
      have : m / 10 < 10 ^ k := by
        rw [Nat.pow_succ] at h
        agrind
      simp only [List.length_cons]
      have := ih this
      agrind

/-- A `u32` has at most ten digits. -/
theorem dec_length_le (n : Std.U32) : (dec n.val).length ≤ 10 := by
  have : (lowFirst (n.val / 10)).length ≤ 9 :=
    lowFirst_length_le (by have := n.hBounds; simp at this; agrind)
  rw [dec_eq]; simp; agrind

/-! # Writing a number -/

attribute [-step] UScalar.cast.step_spec
attribute [local step] UScalar.cast_inBounds_spec

@[step]
theorem encode_u32_loop0.spec (digits : alloc.vec.Vec Std.U8) (m : Std.U32)
    (h : digits.length + (lowFirst m.val).length < Usize.max) :
    codec.encode_u32_loop0 digits m ⦃ d =>
      vals d.val = vals digits.val ++ ascii (lowFirst m.val) ⦄ := by
  unfold codec.encode_u32_loop0
  split
  · have hm : m.val ≠ 0 := by agrind
    step*
    · simp [lowFirst_pos hm] at h
      agrind
    · simp only [d_post, digits1_post, vals_append, lowFirst_pos hm, ascii, List.map_cons]
      simp
      agrind
  · have hm : m.val = 0 := by agrind
    simp [hm, lowFirst_zero, ascii]
termination_by m.val
decreasing_by agrind

@[step]
theorem encode_u32_loop1.spec (out digits : alloc.vec.Vec Std.U8) (i : Std.Usize)
    (hi : i.val ≤ digits.length) (h : out.length + i.val ≤ Usize.max) :
    codec.encode_u32_loop1 out digits i ⦃ o =>
      vals o.val = vals out.val ++ (vals (digits.val.take i.val)).reverse ⦄ := by
  unfold codec.encode_u32_loop1
  split
  · step*
    · have : out1.length = out.length + 1 := by simp [out1_post]
      agrind
    · have hlt : i1.val < digits.val.length := by agrind
      have htake : digits.val.take i.val = digits.val.take i1.val ++ [digits.val[i1.val]] := by
        rw [show i.val = i1.val + 1 by agrind]
        exact List.take_succ_eq_append_getElem hlt
      rw [o_post, out1_post, htake, i2_post]
      simp only [vals_append, vals_cons, vals_nil, List.reverse_append, List.reverse_cons,
        List.reverse_nil, List.nil_append, List.append_assoc, List.singleton_append]
  · have : i.val = 0 := by agrind
    simp [this]
termination_by i.val
decreasing_by agrind

/-- `encode_u32` writes the decimal digits of `n` after `out`. -/
@[step]
theorem encode_u32.spec (n : Std.U32) (out : alloc.vec.Vec Std.U8)
    (h : out.length + (dec n.val).length ≤ Usize.max) :
    codec.encode_u32 n out ⦃ o => vals o.val = vals out.val ++ ascii (dec n.val) ⦄ := by
  have hlen : (lowFirst (n.val / 10)).length ≤ 9 :=
    lowFirst_length_le (by have := n.hBounds; simp at this; agrind)
  have hdl : (dec n.val).length = (lowFirst (n.val / 10)).length + 1 := by
    rw [dec_eq]; simp
  unfold codec.encode_u32
  step*
  · have hd1 : vals digits1.val = ascii (n.val % 10 :: lowFirst (n.val / 10)) := by
      rw [digits1_post, digits_post, m_post]
      simp [ascii, vals, i2_post, i1_post, i_post]
    have hl := congrArg List.length hd1
    simp only [vals, ascii, List.length_map, List.length_cons] at hl
    simp only [alloc.vec.Vec.len, alloc.vec.Vec.length] at *
    agrind
  · have hd1 : vals digits1.val = ascii (n.val % 10 :: lowFirst (n.val / 10)) := by
      rw [digits1_post, digits_post, m_post]
      simp [ascii, vals, i2_post, i1_post, i_post]
    have htk : List.take digits1.len.val digits1.val = digits1.val := by
      apply List.take_of_length_le
      simp
    rw [o_post, htk, hd1, dec_eq]
    simp [ascii, List.map_reverse]

/-! # Reading a number -/

/-- The number decimal digits write, most significant first. -/
def value (ds : List Nat) : Nat := ds.foldl (fun a d => a * 10 + d) 0

theorem value_append (a b : List Nat) :
    value (a ++ b) = b.foldl (fun a d => a * 10 + d) (value a) := by
  simp [value, List.foldl_append]

theorem value_snoc (a : List Nat) (d : Nat) : value (a ++ [d]) = value a * 10 + d := by
  simp [value_append]

theorem foldl_digits_ge (l : List Nat) (a : Nat) : a ≤ l.foldl (fun a d => a * 10 + d) a := by
  induction l generalizing a with
  | nil => simp
  | cons d l ih =>
    simp only [List.foldl_cons]
    have := ih (a * 10 + d)
    agrind

theorem value_le_append (a b : List Nat) : value a ≤ value (a ++ b) := by
  rw [value_append]; exact foldl_digits_ge b (value a)

theorem value_dec (n : Nat) : value (dec n) = n := by
  induction n using Nat.strong_induction_on with
  | _ n ih =>
    rw [dec]
    by_cases h : n < 10
    · simp [h, value]
    · simp only [h, ite_false, value_snoc, ih (n / 10) (by agrind)]
      agrind

theorem dec_digits (n : Nat) : ∀ d ∈ dec n, d < 10 := by
  induction n using Nat.strong_induction_on with
  | _ n ih =>
    rw [dec]
    by_cases h : n < 10
    · simp [h]
    · simp only [h, ite_false, List.mem_append, List.mem_singleton]
      intro d hd
      rcases hd with hd | hd
      · exact ih (n / 10) (by agrind) d hd
      · agrind

theorem dec_ne_nil (n : Nat) : dec n ≠ [] := by
  rw [dec]; split <;> simp

/-- Only `0` is written with a leading `0`. -/
theorem dec_head (n : Nat) (h : (dec n).head (dec_ne_nil n) = 0) : n = 0 := by
  induction n using Nat.strong_induction_on with
  | _ n ih =>
    by_cases hn : n < 10
    · have hd : dec n = [n] := by rw [dec]; simp [hn]
      have h2 : (dec n).head (dec_ne_nil n) = n := by simp only [hd, List.head_cons]
      rw [h2] at h
      exact h
    · have hd : dec n = dec (n / 10) ++ [n % 10] := by rw [dec]; simp [hn]
      have : (dec n).head (dec_ne_nil n) = (dec (n / 10)).head (dec_ne_nil _) := by
        simp only [hd]
        exact List.head_append_of_ne_nil (dec_ne_nil _)
      have := ih (n / 10) (by agrind) (by rw [← this]; exact h)
      agrind

theorem dec_zero : dec 0 = [0] := by rw [dec]; simp

@[step]
theorem is_digit.spec (b : Std.U8) :
    codec.is_digit b ⦃ r => r = (48 ≤ b.val ∧ b.val ≤ 57) ⦄ := by
  unfold codec.is_digit
  split
  · simp; agrind
  · simp; agrind

/-- A byte value that is no digit, or nothing: what may follow a number's digits. -/
def NoDigit (rest : List Nat) : Prop := ∀ b ∈ rest.head?, ¬ (48 ≤ b ∧ b ≤ 57)

theorem vals_getElem (l : List Std.U8) (j : Nat) (h : j < l.length) :
    (l[j]).val = (vals l)[j]'(by simp [vals, h]) := by
  simp [vals]

theorem vals_length (l : List Std.U8) : (vals l).length = l.length := by simp [vals]

theorem byte_at (bytes : Slice Std.U8) (l : List Nat) (hb : vals bytes.val = l) (j : Nat)
    (h : j < bytes.val.length) :
    (bytes.val[j]).val = l[j]'(by rw [← hb]; simp [vals, h]) := by
  rw [vals_getElem]
  exact List.getElem_of_eq hb _

theorem at_digit (pre ds rest : List Nat) (k : Nat) (hk : k < ds.length)
    (h : pre.length + k < (pre ++ ascii ds ++ rest).length) :
    (pre ++ ascii ds ++ rest)[pre.length + k] = 48 + ds[k] := by
  simp [ascii, hk]

theorem at_rest (pre ds rest : List Nat)
    (h : pre.length + ds.length < (pre ++ ascii ds ++ rest).length) :
    (pre ++ ascii ds ++ rest)[pre.length + ds.length] = rest[0]'(by simp [ascii] at h; agrind) := by
  simp [ascii]

theorem byte_digit (bytes : Slice Std.U8) (pre ds rest : List Nat)
    (hb : vals bytes.val = pre ++ ascii ds ++ rest) (k : Nat) (hk : k < ds.length) (j : Nat)
    (hj : j = pre.length + k) (h : j < bytes.val.length) :
    (bytes.val[j]).val = 48 + ds[k] := by
  subst hj
  rw [byte_at bytes _ hb _ h]
  exact at_digit pre ds rest k hk _

theorem byte_rest (bytes : Slice Std.U8) (pre ds rest : List Nat)
    (hb : vals bytes.val = pre ++ ascii ds ++ rest) (hrest : NoDigit rest) (j : Nat)
    (hj : j = pre.length + ds.length) (h : j < bytes.val.length) :
    ¬ (48 ≤ (bytes.val[j]).val ∧ (bytes.val[j]).val ≤ 57) := by
  subst hj
  rw [byte_at bytes _ hb _ h, at_rest]
  apply hrest
  simp [List.head?_eq_getElem?]

@[step]
theorem decode_u32_loop.spec (bytes : Slice Std.U8) (pre ds rest : List Nat) (k : Nat)
    (i : Std.Usize) (n : Std.U64)
    (hb : vals bytes.val = pre ++ ascii ds ++ rest)
    (hds : ∀ d ∈ ds, d < 10) (hrest : NoDigit rest) (hmax : value ds ≤ U32.max)
    (hk : k ≤ ds.length) (hi : i.val = pre.length + k) (hn : n.val = value (ds.take k)) :
    codec.decode_u32_loop bytes i n true ⦃ r =>
      r.1.val = pre.length + ds.length ∧ r.2.1.val = value ds ∧ r.2.2 = true ⦄ := by
  have hlen : bytes.length = pre.length + ds.length + rest.length := by
    have := congrArg List.length hb
    simp [vals, ascii] at this
    simp only [Slice.length, this, Nat.add_assoc]
  unfold codec.decode_u32_loop
  step*
  · simp [U32.rMax, U64.max, U64.numBits]
  · -- a digit: read it, and go on
    have hlt : i.val < bytes.val.length := by simp at *; agrind
    have hkd : k < ds.length := by
      by_contra hkd
      have hke : k = ds.length := by agrind
      have h0 := byte_rest bytes pre ds rest hb hrest i.val (by agrind) hlt
      have : 48 ≤ i2.val ∧ i2.val ≤ 57 := by
        rwa [← b_post]
      rw [i2_post] at this
      exact h0 this
    have hd : i2.val = 48 + ds[k] := by
      rw [i2_post]; exact byte_digit bytes pre ds rest hb k hkd i.val hi hlt
    have hdk : ds[k] < 10 := hds _ (List.getElem_mem hkd)
    have hle : n.val ≤ U32.max := by
      rw [hn]
      have := value_le_append (ds.take k) (ds.drop k)
      simp at this
      agrind
    have hng : ¬ n > i3 := by
      simp only [U32.rMax] at i3_post
      simp only [U32.max] at hle
      scalar_tac
    simp only [hng, ite_false]
    have hval : value (ds.take (k + 1)) = value (ds.take k) * 10 + ds[k] := by
      rw [List.take_succ_eq_append_getElem hkd, value_snoc]
    step
    step
    step
    step
    step
    step with decode_u32_loop.spec bytes pre ds rest (k + 1)
    agrind
  · -- no digit: the digits are all read
    have hlt : i.val < bytes.val.length := by simp at *; agrind
    have hke : k = ds.length := by
      by_contra hne
      have hkd : k < ds.length := by agrind
      have hd : i2.val = 48 + ds[k] := by
        rw [i2_post]; exact byte_digit bytes pre ds rest hb k hkd i.val hi hlt
      have := hds _ (List.getElem_mem hkd)
      have : b = true := by rw [b_post]; agrind
      agrind
    subst hke
    simp [hi, hn]
  · -- the end: the digits are all read
    have hke : k = ds.length := by simp [Slice.length] at *; agrind
    subst hke
    simp [hi, hn]
termination_by ds.length - k
decreasing_by agrind

/-- `decode_u32` reads back the decimal digits of `n`, where a byte that is no digit, or the
end, follows them. -/
@[step]
theorem decode_u32.spec (bytes : Slice Std.U8) (pre rest : List Nat) (n : Std.U32)
    (start : Std.Usize) (hb : vals bytes.val = pre ++ ascii (dec n.val) ++ rest)
    (hrest : NoDigit rest) (hs : start.val = pre.length) :
    codec.decode_u32 bytes start ⦃ r =>
      ∃ i : Std.Usize, r = .Ok (n, i) ∧ i.val = start.val + (dec n.val).length ⦄ := by
  have hmax : value (dec n.val) ≤ U32.max := by
    rw [value_dec]; scalar_tac
  unfold codec.decode_u32
  have hloop := decode_u32_loop.spec bytes pre (dec n.val) rest 0 start 0#u64 hb
    (dec_digits _) hrest hmax (by simp) (by simp [hs]) rfl
  step with hloop as ⟨i, m, fits, hi, hm, hf⟩
  have hlen0 : 0 < (dec n.val).length := List.length_pos_of_ne_nil (dec_ne_nil _)
  have hne : i ≠ start := by intro h; subst h; agrind
  have hmn : m.val = n.val := by rw [hm, value_dec]
  have hblen : start.val < bytes.val.length := by
    have := congrArg List.length hb
    simp [vals, ascii] at this
    agrind
  have hbyte : (bytes.val[start.val]).val = 48 + (dec n.val)[0] :=
    byte_digit bytes pre (dec n.val) rest hb 0 hlen0 start.val (by simp [hs]) hblen
  simp only [hne, ite_false, hf, ite_true]
  step*
  · simp [U32.rMax, U64.max, U64.numBits]
  · -- no overflow: `m` is `n`
    exfalso
    have : i1.val = 4294967295 := by rw [i1_post]; rfl
    clear hloop hb hbyte hm hmax hi hlen0 hblen
    scalar_tac
  · -- a leading `0` is `0` alone
    exfalso
    have hv : i2.val = 48 := by rw [‹i2 = 48#u8›]; rfl
    rw [i2_post, hbyte] at hv
    have h0 : (dec n.val).head (dec_ne_nil _) = 0 := by
      rw [List.head_eq_getElem]; agrind
    have hz := dec_head n.val h0
    have : (dec n.val).length = 1 := by rw [hz, dec_zero]; rfl
    agrind
  · refine ⟨i, ?_, by agrind⟩
    simp only [core.result.Result.Ok.injEq, Prod.mk.injEq, and_true]
    apply UScalar.eq_of_val_eq
    agrind
  · refine ⟨i, ?_, by agrind⟩
    simp only [core.result.Result.Ok.injEq, Prod.mk.injEq, and_true]
    apply UScalar.eq_of_val_eq
    agrind

/-! # The round trip -/

/-- **A number reads back as itself.** Write `n` after `out`, follow it with bytes that begin
with no digit, and read from where `out` ended: `decode_u32` gives `n`, and the position
right after its digits. -/
theorem u32_round_trip (n : Std.U32) (out : alloc.vec.Vec Std.U8) (rest : List Std.U8)
    (h : out.length + 10 < Usize.max) (hrest : NoDigit (vals rest)) :
    codec.encode_u32 n out ⦃ o =>
      ∀ (bytes : Slice Std.U8) (start : Std.Usize),
        bytes.val = o.val ++ rest → start.val = out.length →
        codec.decode_u32 bytes start ⦃ r => ∃ i : Std.Usize, r = .Ok (n, i) ∧ i.val = o.length ⦄ ⦄ := by
  have hdl : (dec n.val).length ≤ 10 := dec_length_le n
  apply WP.spec_mono (encode_u32.spec n out (by agrind))
  intro o ho bytes start hbytes hs
  have hb : vals bytes.val = vals out.val ++ ascii (dec n.val) ++ vals rest := by
    rw [hbytes, vals_append, ho]
  apply WP.spec_mono (decode_u32.spec bytes (vals out.val) (vals rest) n start hb hrest
    (by simp [hs, vals]))
  intro r ⟨i, hr, hi⟩
  refine ⟨i, hr, ?_⟩
  have := congrArg List.length ho
  simp [vals, ascii] at this
  simp only [alloc.vec.Vec.length]
  agrind

/-- The text of a number alone reads back as the number, and all of the text is read. -/
theorem u32_text_round_trip (n : Std.U32) :
    codec.encode_u32 n (alloc.vec.Vec.new Std.U8) ⦃ o =>
      codec.decode_u32 o.slice 0#usize ⦃ r => ∃ i : Std.Usize, r = .Ok (n, i) ∧ i.val = o.length ⦄ ⦄ := by
  apply WP.spec_mono (u32_round_trip n (alloc.vec.Vec.new Std.U8) [] (by simp; scalar_tac)
    (by simp [NoDigit, vals]))
  intro o ho
  exact ho o.slice 0#usize (by simp [alloc.vec.Vec.val]) (by simp)

/-! # Whatever is read is a number's text -/

theorem value_cons_pos (d : Nat) (ds : List Nat) (h : d ≠ 0) : value (d :: ds) ≠ 0 := by
  have := foldl_digits_ge ds d
  simp only [value, List.foldl_cons]
  agrind

/-- Digits with no leading zero, or `0` alone, are `dec` of their value. -/
theorem dec_value (ds : List Nat) (hne : ds ≠ []) (hd : ∀ d ∈ ds, d < 10)
    (hc : ds.head hne ≠ 0 ∨ ds.length = 1) : dec (value ds) = ds := by
  induction ds using List.reverseRecOn with
  | nil => contradiction
  | append_singleton ds d ih =>
    have hd10 : d < 10 := hd d (by simp)
    by_cases hds : ds = []
    · subst hds
      simp only [List.nil_append, value, List.foldl_cons, List.foldl_nil]
      rw [dec]; simp; agrind
    · have hh : ds.head hds ≠ 0 := by
        rcases hc with hc | hc
        · rwa [List.head_append_of_ne_nil hds] at hc
        · simp at hc; agrind
      have hpos : value ds ≠ 0 := by
        obtain ⟨x, xs, rfl⟩ := List.exists_cons_of_ne_nil hds
        exact value_cons_pos x xs (by simpa using hh)
      rw [value_snoc, dec]
      have hge : ¬ value ds * 10 + d < 10 := by agrind
      simp only [hge, ite_false]
      have h1 : (value ds * 10 + d) / 10 = value ds := by agrind
      have h2 : (value ds * 10 + d) % 10 = d := by agrind
      rw [h1, h2, ih hds (fun x hx => hd x (by simp [hx])) (Or.inl hh)]

/-- The bytes from `a` up to `b`. -/
def seg (l : List Nat) (a b : Nat) : List Nat := (l.drop a).take (b - a)

def IsDig (b : Nat) : Prop := 48 ≤ b ∧ b ≤ 57

instance : DecidablePred IsDig := fun b => by unfold IsDig; infer_instance

theorem seg_nil (l : List Nat) (a : Nat) : seg l a a = [] := by simp [seg]

theorem seg_cons (l : List Nat) (a b : Nat) (h : a < b) (hb : b ≤ l.length) :
    seg l a b = l[a]! :: seg l (a + 1) b := by
  simp only [seg]
  have ha : a < l.length := by agrind
  rw [show b - a = (b - (a + 1)) + 1 by agrind, List.drop_eq_getElem_cons ha,
    List.take_succ_cons, List.getElem!_eq_getElem?_getD]
  simp [ha]

/-- The general spec of the digit-reading loop: it stops at the first byte that is no digit,
and where it never overflowed, holds the value of the digits read. -/
theorem decode_u32_loop.sound (bytes : Slice Std.U8) (i : Std.Usize) (n : Std.U64) (fits : Bool)
    (hi : i.val ≤ bytes.length) (hn : n.val ≤ U32.max * 10 + 9) :
    codec.decode_u32_loop bytes i n fits ⦃ r =>
      i.val ≤ r.1.val ∧ r.1.val ≤ bytes.length ∧
      (∀ j, i.val ≤ j → j < r.1.val → IsDig (vals bytes.val)[j]!) ∧
      (r.1.val < bytes.length → ¬ IsDig (vals bytes.val)[r.1.val]!) ∧
      (r.2.2 = true → fits = true ∧
        r.2.1.val = (seg (vals bytes.val) i.val r.1.val).foldl (fun a d => a * 10 + (d - 48)) n.val) ⦄ := by
  unfold codec.decode_u32_loop
  step*
  · simp [U32.rMax, U64.max, U64.numBits]
  · have hlt : i.val < bytes.val.length := by simp at *; agrind
    have hiv : (vals bytes.val)[i.val]! = i2.val := by rw [i2_post]; simp [vals, hlt]
    have hdig : IsDig i2.val := by unfold IsDig; rwa [← b_post]
    have hseg : ∀ e : Nat, i.val < e → e ≤ bytes.length →
        seg (vals bytes.val) i.val e = i2.val :: seg (vals bytes.val) (i.val + 1) e := by
      intro e he1 he2
      rw [seg_cons _ _ _ he1 (by simp [vals]; agrind), hiv]
    by_cases hgt : n > i3
    · simp only [hgt, ite_true]
      step*
    · simp only [hgt, ite_false]
      step*
      · have : i3.val = 4294967295 := by rw [i3_post]; rfl
        unfold IsDig at hdig
        scalar_tac
      refine ⟨by agrind, r_post1, ?_, r_post3, ?_⟩
      · intro j hj1 hj2
        by_cases hj : j = i.val
        · subst hj; rw [hiv]; exact hdig
        · exact r_post2 j (by agrind) hj2
      · intro hr
        obtain ⟨hf, hv⟩ := r_post4 hr
        refine ⟨hf, ?_⟩
        rw [hv, hseg r.1 (by agrind) r_post1, i4_post]
        simp only [List.foldl_cons]
        unfold IsDig at hdig
        agrind
  · have hnd : ¬ IsDig ((vals bytes.val)[i.val]!) := by
      have hlt : i.val < bytes.val.length := by simp at *; agrind
      have : (vals bytes.val)[i.val]! = i2.val := by rw [i2_post]; simp [vals, hlt]
      rw [this]; unfold IsDig; rwa [← b_post]
    exact ⟨le_refl _, hi, fun j h1 h2 => absurd h2 (by agrind), fun _ => hnd,
      fun hf => ⟨hf, by simp [seg_nil]⟩⟩
  · have hge : ¬ i.val < bytes.length := by simp at *; agrind
    exact ⟨le_refl _, hi, fun j h1 h2 => absurd h2 (by agrind), fun h => absurd h hge,
      fun hf => ⟨hf, by simp [seg_nil]⟩⟩
termination_by bytes.length - i.val
decreasing_by
  · scalar_tac
  · scalar_tac

theorem seg_length (l : List Nat) (a b : Nat) (h : b ≤ l.length) : (seg l a b).length = b - a := by
  simp [seg]; agrind

theorem seg_getElem (l : List Nat) (a b k : Nat) (h : k < (seg l a b).length) :
    (seg l a b)[k] = l[a + k]! := by
  simp only [seg, List.getElem_take, List.getElem_drop]
  have : a + k < l.length := by simp [seg] at h; agrind
  simp [this]

theorem seg_forall (l : List Nat) (a b : Nat) (P : Nat → Prop) (hb : b ≤ l.length)
    (h : ∀ j, a ≤ j → j < b → P l[j]!) : ∀ x ∈ seg l a b, P x := by
  intro x hx
  obtain ⟨k, hk, rfl⟩ := List.mem_iff_getElem.mp hx
  rw [seg_getElem]
  have := seg_length l a b hb
  exact h (a + k) (by agrind) (by agrind)

/-- Digit bytes with no leading `0`, or a lone `0`, are the text of the number they write. -/
theorem seg_number (L : List Nat) (a b : Nat) (hab : a < b) (hb : b ≤ L.length)
    (hd : ∀ j, a ≤ j → j < b → IsDig L[j]!) (hc : L[a]! ≠ 48 ∨ b = a + 1) :
    seg L a b = ascii (dec ((seg L a b).foldl (fun x d => x * 10 + (d - 48)) 0)) := by
  have hall := seg_forall L a b IsDig hb hd
  have hlen := seg_length L a b hb
  set S := seg L a b with hS
  have hS' : S = ascii (S.map (· - 48)) := by
    simp only [ascii, List.map_map]
    conv_lhs => rw [← List.map_id S]
    apply List.map_congr_left
    intro x hx
    have := hall x hx
    unfold IsDig at this
    simp; agrind
  have hfold : S.foldl (fun x d => x * 10 + (d - 48)) 0 = value (S.map (· - 48)) := by
    simp [value, List.foldl_map]
  have hne : S.map (· - 48) ≠ [] := by
    intro h; have := congrArg List.length h; simp at this; agrind
  rw [hfold, dec_value (S.map (· - 48)) hne]
  · exact hS'
  · intro d hd'
    obtain ⟨x, hx, rfl⟩ := List.mem_map.mp hd'
    have := hall x hx; unfold IsDig at this; agrind
  · rcases hc with hc | hc
    · left
      have h0 : 0 < S.length := by agrind
      rw [List.head_map]
      have : S.head (by intro h; simp [h] at h0) = L[a]! := by
        rw [List.head_eq_getElem, seg_getElem]; simp
      rw [this]
      have := hd a (le_refl _) hab
      unfold IsDig at this
      agrind
    · right; simp; agrind

/-- Whatever `decode_u32` reads is the text of the number it gives, and no digit follows. -/
theorem decode_u32.sound (bytes : Slice Std.U8) (start : Std.Usize) (hs : start.val ≤ bytes.length) :
    codec.decode_u32 bytes start ⦃ r => ∀ (n : Std.U32) (i : Std.Usize), r = .Ok (n, i) →
      start.val < i.val ∧ i.val ≤ bytes.length ∧
      seg (vals bytes.val) start.val i.val = ascii (dec n.val) ∧
      (i.val < bytes.length → ¬ IsDig (vals bytes.val)[i.val]!) ⦄ := by
  unfold codec.decode_u32
  step with decode_u32_loop.sound bytes start 0#u64 true hs (by simp) as ⟨i, m, fits, h1, h2, h3, h4, h5⟩
  step*
  · simp [U32.rMax, U64.max, U64.numBits]
  · have : i1.val = 4294967295 := by rw [i1_post]; rfl
    scalar_tac
  · -- a lone `0`
    intro n' i' h
    simp only [core.result.Result.Ok.injEq, Prod.mk.injEq] at h
    obtain ⟨rfl, rfl⟩ := h
    have hne : i ≠ start := by assumption
    have hlt : start.val < i.val := by
      have : i.val ≠ start.val := fun h => hne (UScalar.eq_of_val_eq h)
      agrind
    have hi1 : i.val = start.val + 1 := by scalar_tac
    refine ⟨hlt, h2, ?_, h4⟩
    rw [i4_post, h5 (by assumption)]
    exact seg_number _ _ _ hlt (by simpa [vals] using h2) h3 (Or.inr hi1)
  · have : i1.val = 4294967295 := by rw [i1_post]; rfl
    scalar_tac
  · -- no leading `0`
    intro n' i' h
    simp only [core.result.Result.Ok.injEq, Prod.mk.injEq] at h
    obtain ⟨rfl, rfl⟩ := h
    have hne : i ≠ start := by assumption
    have hlt : start.val < i.val := by
      have : i.val ≠ start.val := fun h => hne (UScalar.eq_of_val_eq h)
      agrind
    have hst : start.val < bytes.val.length := by simp at h2; agrind
    have hv : (vals bytes.val)[start.val]! = i2.val := by rw [i2_post]; simp [vals, hst]
    have h48 : i2.val ≠ 48 := by
      intro h
      apply (‹¬ i2 = 48#u8›)
      apply UScalar.eq_of_val_eq
      simp [h]
    refine ⟨hlt, h2, ?_, h4⟩
    rw [i4_post, h5 (by assumption)]
    exact seg_number _ _ _ hlt (by simpa [vals] using h2) h3 (Or.inl (by rw [hv]; exact h48))

end runtara_durable_keys

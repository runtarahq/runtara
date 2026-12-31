-- Copyright (C) 2026 SyncMyOrders Sp. z o.o.
-- SPDX-License-Identifier: AGPL-3.0-or-later

import EventHorizon.Eval

/-!
# Branch State-Machine IR, Compiler, Static Verifier, and SM Execution

This module defines a flat, statically verifiable **Branch State-Machine IR**
that compiles away all AST expressions (`Expr`) into finite tables of labeled
instructions (`StateId → SMInstr`):

1. **`SMInstr` & `CompiledBranch`**: finite flat state table (`blocks : List`)
   with explicit `StateId` jump targets and compiled child branches in `forkPar`.
2. **`SMState` & `SMFrame`**: serializable runtime state containing **zero `Expr`
   ASTs** — only `mode` (`run pc | ret pc v | unwind e`), `env`, `rp`, and
   structured control frames carrying `StateId`s, values, and paths.
3. **`compileExpr`**: total, append-only compiler from `Expr` to `CompiledBranch`
   supporting all 11 constructs (`val`, `var`, `op`, `letIn`, `ite`, `effect`,
   `group`, `loop`, `tryCatch`, `fail`, arbitrarily nested `par`).
4. **`verifyBranch`**: total, computable static IR verifier checking that every
   `StateId` jump target and entry point is in bounds at every `par` depth,
   together with `compileExpr_verified : verifyBranch (compileExpr e) = true`.
5. **`SMStore`, `SMHorizonRun`, `SMCfgRun`**: direct O(1) state-number Event
   Horizon execution over compiled `SMState` pairs (no AST descent rewind).
-/

namespace EventHorizon

abbrev StateId := Nat

/-- Flat state-machine instruction parameterized by compiled child branch type. -/
inductive SMInstr (Child : Type) where
  | done
  | pushVal    (v : Val) (next : StateId)
  | pushVar    (x : Var) (next : StateId)
  | opLeft     (rhs : StateId)
  | applyOp    (f : Op) (next : StateId)
  | enterLet   (x : Var) (body : StateId)
  | exitLet    (next : StateId)
  | branch     (thn els : StateId)
  | callEffect (site : SiteId) (next : StateId)
  | enterGroup (step : StepId) (body after : StateId)
  | exitGroup
  | loopInit   (x : Var) (cond : StateId)
  | loopCheck  (x : Var) (step after : StateId)
  | loopNext   (x : Var)
  | enterTry   (errVar : Var) (handler body : StateId)
  | exitTry    (next : StateId)
  | raiseFail  (e : ErrId)
  | forkPar    (step : StepId) (left right : Child) (next : StateId)
  deriving DecidableEq, Repr

/-- A compiled sequential branch: finite instruction table and entry `StateId`. -/
inductive CompiledBranch where
  | mk (entry : StateId) (blocks : List (SMInstr CompiledBranch))

def CompiledBranch.entry : CompiledBranch → StateId
  | .mk e _ => e

def CompiledBranch.blocks : CompiledBranch → List (SMInstr CompiledBranch)
  | .mk _ bs => bs

/-! ### 1. Append-Only Compiler (`emitExpr`, `compileExpr`) -/

/-- Append a single instruction block and return its fresh `StateId`. -/
def addBlock (ins : SMInstr CompiledBranch) (bs : List (SMInstr CompiledBranch)) :
    StateId × List (SMInstr CompiledBranch) :=
  (bs.length, bs ++ [ins])

/-- Append-only compiler lowering `e : Expr` into flat states finishing at `cont`.
    Existing block indices in `bs` are never modified. -/
def emitExpr (e : Expr) (cont : StateId) (bs : List (SMInstr CompiledBranch)) :
    StateId × List (SMInstr CompiledBranch) :=
  match e with
  | .val v =>
      addBlock (.pushVal v cont) bs
  | .var x =>
      addBlock (.pushVar x cont) bs
  | .op f a b =>
      let (opId, bs1)  := addBlock (.applyOp f cont) bs
      let (bId, bs2)   := emitExpr b opId bs1
      let (opLId, bs3) := addBlock (.opLeft bId) bs2
      emitExpr a opLId bs3
  | .letIn x rhs body =>
      let (exitId, bs1)  := addBlock (.exitLet cont) bs
      let (bodyId, bs2)  := emitExpr body exitId bs1
      let (enterId, bs3) := addBlock (.enterLet x bodyId) bs2
      emitExpr rhs enterId bs3
  | .ite c thn els =>
      let (thnId, bs1) := emitExpr thn cont bs
      let (elsId, bs2) := emitExpr els cont bs1
      let (brId, bs3)  := addBlock (.branch thnId elsId) bs2
      emitExpr c brId bs3
  | .effect site arg =>
      let (effId, bs1) := addBlock (.callEffect site cont) bs
      emitExpr arg effId bs1
  | .group step body =>
      let (exitId, bs1) := addBlock .exitGroup bs
      let (bodyId, bs2) := emitExpr body exitId bs1
      addBlock (.enterGroup step bodyId cont) bs2
  | .loop x init cond step after =>
      let (afterExitId, bs1) := addBlock (.exitLet cont) bs
      let (afterId, bs2)     := emitExpr after afterExitId bs1
      let (nextId, bs3)      := addBlock (.loopNext x) bs2
      let (stepId, bs4)      := emitExpr step nextId bs3
      let (checkId, bs5)     := addBlock (.loopCheck x stepId afterId) bs4
      let (condId, bs6)      := emitExpr cond checkId bs5
      let (initId, bs7)      := addBlock (.loopInit x condId) bs6
      emitExpr init initId bs7
  | .tryCatch body errVar handler =>
      let (hExitId, bs1)   := addBlock (.exitLet cont) bs
      let (hId, bs2)       := emitExpr handler hExitId bs1
      let (tryExitId, bs3) := addBlock (.exitTry cont) bs2
      let (bodyId, bs4)    := emitExpr body tryExitId bs3
      addBlock (.enterTry errVar hId bodyId) bs4
  | .fail errId =>
      addBlock (.raiseFail errId) bs
  | .par step left right =>
      let leftSM  := CompiledBranch.mk (emitExpr left 0 [.done]).1 (emitExpr left 0 [.done]).2
      let rightSM := CompiledBranch.mk (emitExpr right 0 [.done]).1 (emitExpr right 0 [.done]).2
      addBlock (.forkPar step leftSM rightSM cont) bs

/-- Compile a top-level (or parallel branch) expression into a `CompiledBranch`,
    reserving state `0` for `.done`. -/
def compileExpr (e : Expr) : CompiledBranch :=
  let (entry, blocks) := emitExpr e 0 [.done]
  .mk entry blocks

/-! ### 2. Block-Table Extension & Static IR Verifier -/

/-- `Extends bs₁ bs₂`: every state defined in `bs₁` is preserved unchanged in `bs₂`. -/
def Extends (bs₁ bs₂ : List (SMInstr CompiledBranch)) : Prop :=
  ∀ (i : Nat) (ins : SMInstr CompiledBranch), bs₁[i]? = some ins → bs₂[i]? = some ins

theorem Extends.refl (bs : List (SMInstr CompiledBranch)) : Extends bs bs :=
  fun _ _ h => h

theorem Extends.trans {bs₁ bs₂ bs₃ : List (SMInstr CompiledBranch)}
    (h12 : Extends bs₁ bs₂) (h23 : Extends bs₂ bs₃) : Extends bs₁ bs₃ :=
  fun i ins h => h23 i ins (h12 i ins h)

theorem addBlock_extends (ins : SMInstr CompiledBranch) (bs : List (SMInstr CompiledBranch)) :
    Extends bs (addBlock ins bs).2 := by
  intro i ins' h
  simp only [addBlock]
  have hLt : i < bs.length := by
    cases hC : decide (i < bs.length) with
    | true => exact of_decide_eq_true hC
    | false =>
      have hGe : bs.length ≤ i := Nat.le_of_not_lt (of_decide_eq_false hC)
      rw [List.getElem?_eq_none hGe] at h
      contradiction
  rw [List.getElem?_append_left hLt]
  exact h

theorem addBlock_self (ins : SMInstr CompiledBranch) (bs : List (SMInstr CompiledBranch)) :
    (addBlock ins bs).2[(addBlock ins bs).1]? = some ins := by
  simp [addBlock]

theorem addBlock_lt (ins : SMInstr CompiledBranch) (bs : List (SMInstr CompiledBranch)) :
    (addBlock ins bs).1 < (addBlock ins bs).2.length := by
  simp [addBlock]

theorem addBlock_len_le (ins : SMInstr CompiledBranch) (bs : List (SMInstr CompiledBranch)) :
    bs.length ≤ (addBlock ins bs).2.length := by
  simp [addBlock]

/-- `emitExpr` only appends blocks, preserves all earlier instructions, and
    returns an in-bounds entry `StateId`. -/
theorem emitExpr_extends_and_lt (e : Expr) (cont : StateId) (bs : List (SMInstr CompiledBranch)) :
    Extends bs (emitExpr e cont bs).2 ∧
    bs.length ≤ (emitExpr e cont bs).2.length ∧
    (emitExpr e cont bs).1 < (emitExpr e cont bs).2.length := by
  induction e generalizing cont bs with
  | val v =>
    exact ⟨addBlock_extends _ _, addBlock_len_le _ _, addBlock_lt _ _⟩
  | var x =>
    exact ⟨addBlock_extends _ _, addBlock_len_le _ _, addBlock_lt _ _⟩
  | op f a b iha ihb =>
    simp only [emitExpr]
    let p1 := addBlock (.applyOp f cont) bs
    let p2 := emitExpr b p1.1 p1.2
    let p3 := addBlock (.opLeft p2.1) p2.2
    have h1 := addBlock_extends (.applyOp f cont) bs
    have h1l := addBlock_len_le (.applyOp f cont) bs
    have ⟨h2, h2l, _⟩ := ihb p1.1 p1.2
    have h3 := addBlock_extends (.opLeft p2.1) p2.2
    have h3l := addBlock_len_le (.opLeft p2.1) p2.2
    have ⟨h4, h4l, h4lt⟩ := iha p3.1 p3.2
    exact ⟨h1.trans (h2.trans (h3.trans h4)),
      Nat.le_trans h1l (Nat.le_trans h2l (Nat.le_trans h3l h4l)), h4lt⟩
  | letIn x rhs body ihr ihb =>
    simp only [emitExpr]
    let p1 := addBlock (.exitLet cont) bs
    let p2 := emitExpr body p1.1 p1.2
    let p3 := addBlock (.enterLet x p2.1) p2.2
    have h1 := addBlock_extends (.exitLet cont) bs
    have h1l := addBlock_len_le (.exitLet cont) bs
    have ⟨h2, h2l, _⟩ := ihb p1.1 p1.2
    have h3 := addBlock_extends (.enterLet x p2.1) p2.2
    have h3l := addBlock_len_le (.enterLet x p2.1) p2.2
    have ⟨h4, h4l, h4lt⟩ := ihr p3.1 p3.2
    exact ⟨h1.trans (h2.trans (h3.trans h4)),
      Nat.le_trans h1l (Nat.le_trans h2l (Nat.le_trans h3l h4l)), h4lt⟩
  | ite c thn els ihc iht ihe =>
    simp only [emitExpr]
    let p1 := emitExpr thn cont bs
    let p2 := emitExpr els cont p1.2
    let p3 := addBlock (.branch p1.1 p2.1) p2.2
    have ⟨h1, h1l, _⟩ := iht cont bs
    have ⟨h2, h2l, _⟩ := ihe cont p1.2
    have h3 := addBlock_extends (.branch p1.1 p2.1) p2.2
    have h3l := addBlock_len_le (.branch p1.1 p2.1) p2.2
    have ⟨h4, h4l, h4lt⟩ := ihc p3.1 p3.2
    exact ⟨h1.trans (h2.trans (h3.trans h4)),
      Nat.le_trans h1l (Nat.le_trans h2l (Nat.le_trans h3l h4l)), h4lt⟩
  | effect site arg iha =>
    simp only [emitExpr]
    let p1 := addBlock (.callEffect site cont) bs
    have h1 := addBlock_extends (.callEffect site cont) bs
    have h1l := addBlock_len_le (.callEffect site cont) bs
    have ⟨h2, h2l, h2lt⟩ := iha p1.1 p1.2
    exact ⟨h1.trans h2, Nat.le_trans h1l h2l, h2lt⟩
  | group step body ihb =>
    simp only [emitExpr]
    let p1 := addBlock .exitGroup bs
    let p2 := emitExpr body p1.1 p1.2
    have h1 := addBlock_extends .exitGroup bs
    have h1l := addBlock_len_le .exitGroup bs
    have ⟨h2, h2l, _⟩ := ihb p1.1 p1.2
    have h3 := addBlock_extends (.enterGroup step p2.1 cont) p2.2
    have h3l := addBlock_len_le (.enterGroup step p2.1 cont) p2.2
    have h3lt := addBlock_lt (.enterGroup step p2.1 cont) p2.2
    exact ⟨h1.trans (h2.trans h3), Nat.le_trans h1l (Nat.le_trans h2l h3l), h3lt⟩
  | loop x init cond step after ihi ihc ihs iha =>
    simp only [emitExpr]
    let p1 := addBlock (.exitLet cont) bs
    let p2 := emitExpr after p1.1 p1.2
    let p3 := addBlock (.loopNext x) p2.2
    let p4 := emitExpr step p3.1 p3.2
    let p5 := addBlock (.loopCheck x p4.1 p2.1) p4.2
    let p6 := emitExpr cond p5.1 p5.2
    let p7 := addBlock (.loopInit x p6.1) p6.2
    have h1 := addBlock_extends (.exitLet cont) bs
    have h1l := addBlock_len_le (.exitLet cont) bs
    have ⟨h2, h2l, _⟩ := iha p1.1 p1.2
    have h3 := addBlock_extends (.loopNext x) p2.2
    have h3l := addBlock_len_le (.loopNext x) p2.2
    have ⟨h4, h4l, _⟩ := ihs p3.1 p3.2
    have h5 := addBlock_extends (.loopCheck x p4.1 p2.1) p4.2
    have h5l := addBlock_len_le (.loopCheck x p4.1 p2.1) p4.2
    have ⟨h6, h6l, _⟩ := ihc p5.1 p5.2
    have h7 := addBlock_extends (.loopInit x p6.1) p6.2
    have h7l := addBlock_len_le (.loopInit x p6.1) p6.2
    have ⟨h8, h8l, h8lt⟩ := ihi p7.1 p7.2
    exact ⟨h1.trans (h2.trans (h3.trans (h4.trans (h5.trans (h6.trans (h7.trans h8)))))),
      Nat.le_trans h1l (Nat.le_trans h2l (Nat.le_trans h3l (Nat.le_trans h4l
        (Nat.le_trans h5l (Nat.le_trans h6l (Nat.le_trans h7l h8l)))))), h8lt⟩
  | tryCatch body errVar handler ihb ihh =>
    simp only [emitExpr]
    let p1 := addBlock (.exitLet cont) bs
    let p2 := emitExpr handler p1.1 p1.2
    let p3 := addBlock (.exitTry cont) p2.2
    let p4 := emitExpr body p3.1 p3.2
    have h1 := addBlock_extends (.exitLet cont) bs
    have h1l := addBlock_len_le (.exitLet cont) bs
    have ⟨h2, h2l, _⟩ := ihh p1.1 p1.2
    have h3 := addBlock_extends (.exitTry cont) p2.2
    have h3l := addBlock_len_le (.exitTry cont) p2.2
    have ⟨h4, h4l, _⟩ := ihb p3.1 p3.2
    have h5 := addBlock_extends (.enterTry errVar p2.1 p4.1) p4.2
    have h5l := addBlock_len_le (.enterTry errVar p2.1 p4.1) p4.2
    have h5lt := addBlock_lt (.enterTry errVar p2.1 p4.1) p4.2
    exact ⟨h1.trans (h2.trans (h3.trans (h4.trans h5))),
      Nat.le_trans h1l (Nat.le_trans h2l (Nat.le_trans h3l (Nat.le_trans h4l h5l))), h5lt⟩
  | fail errId =>
    exact ⟨addBlock_extends _ _, addBlock_len_le _ _, addBlock_lt _ _⟩
  | par step left right _ _ =>
    exact ⟨addBlock_extends _ _, addBlock_len_le _ _, addBlock_lt _ _⟩

/-- State `0` of any compiled branch is always `.done`. -/
theorem compileExpr_done (e : Expr) :
    (compileExpr e).blocks[0]? = some .done := by
  simp only [compileExpr, CompiledBranch.blocks]
  exact (emitExpr_extends_and_lt e 0 [.done]).1 0 .done rfl

/- Total, computable static IR verifier: checks that every jump target and entry
   point in a `CompiledBranch` (and recursively in every nested `forkPar` child)
   is strictly in bounds, and state `0` is `.done`. -/
mutual
  def verifyInstr (n : Nat) : SMInstr CompiledBranch → Bool
    | .done => true
    | .pushVal _ next => decide (next < n)
    | .pushVar _ next => decide (next < n)
    | .opLeft rhs => decide (rhs < n)
    | .applyOp _ next => decide (next < n)
    | .enterLet _ body => decide (body < n)
    | .exitLet next => decide (next < n)
    | .branch thn els => decide (thn < n) && decide (els < n)
    | .callEffect _ next => decide (next < n)
    | .enterGroup _ body after => decide (body < n) && decide (after < n)
    | .exitGroup => true
    | .loopInit _ cond => decide (cond < n)
    | .loopCheck _ step after => decide (step < n) && decide (after < n)
    | .loopNext _ => true
    | .enterTry _ handler body => decide (handler < n) && decide (body < n)
    | .exitTry next => decide (next < n)
    | .raiseFail _ => true
    | .forkPar _ left right next => decide (next < n) && verifyBranch left && verifyBranch right

  def verifyBlocks (n : Nat) : List (SMInstr CompiledBranch) → Bool
    | [] => true
    | ins :: rest => verifyInstr n ins && verifyBlocks n rest

  /-- Verify a compiled branch's entry point, terminal `.done` state, and all jump targets. -/
  def verifyBranch : CompiledBranch → Bool
    | .mk entry blocks =>
        decide (entry < blocks.length) &&
        (match blocks[0]? with | some SMInstr.done => true | _ => false) &&
        verifyBlocks blocks.length blocks
end

theorem verifyInstr_mono {n₁ n₂ : Nat} (hle : n₁ ≤ n₂) {ins : SMInstr CompiledBranch}
    (h : verifyInstr n₁ ins = true) : verifyInstr n₂ ins = true := by
  cases ins <;> simp only [verifyInstr, Bool.and_eq_true, decide_eq_true_eq] at h ⊢
  all_goals
    first
    | rfl
    | exact Nat.lt_of_lt_of_le h hle
    | exact ⟨Nat.lt_of_lt_of_le h.1 hle, Nat.lt_of_lt_of_le h.2 hle⟩
    | exact ⟨⟨Nat.lt_of_lt_of_le h.1.1 hle, h.1.2⟩, h.2⟩

theorem verifyBlocks_mono {n₁ n₂ : Nat} (hle : n₁ ≤ n₂) {bs : List (SMInstr CompiledBranch)}
    (h : verifyBlocks n₁ bs = true) : verifyBlocks n₂ bs = true := by
  induction bs with
  | nil => rfl
  | cons ins rest ih =>
    simp only [verifyBlocks, Bool.and_eq_true] at h ⊢
    exact ⟨verifyInstr_mono hle h.1, ih h.2⟩

theorem verifyBlocks_append {n : Nat} {bs₁ bs₂ : List (SMInstr CompiledBranch)} :
    verifyBlocks n (bs₁ ++ bs₂) = (verifyBlocks n bs₁ && verifyBlocks n bs₂) := by
  induction bs₁ with
  | nil => simp [verifyBlocks]
  | cons ins rest ih => simp [verifyBlocks, ih, Bool.and_assoc]

theorem addBlock_verify {ins : SMInstr CompiledBranch} {bs : List (SMInstr CompiledBranch)}
    (hBs : verifyBlocks bs.length bs = true)
    (hIns : verifyInstr (bs.length + 1) ins = true) :
    verifyBlocks (addBlock ins bs).2.length (addBlock ins bs).2 = true := by
  simp only [addBlock, List.length_append, List.length_singleton, verifyBlocks_append,
    verifyBlocks, Bool.and_true, Bool.and_eq_true]
  exact ⟨verifyBlocks_mono (Nat.le_succ _) hBs, hIns⟩

/-- **Theorem SM.1 (Compiler Output Always Passes Static IR Verifier)**:
    Every compiled workflow (at arbitrary nesting depth of `par`, `loop`,
    `group`, and `tryCatch`) passes `verifyBranch`. -/
theorem emitExpr_verify (e : Expr) (cont : StateId) (bs : List (SMInstr CompiledBranch))
    (hCont : cont < bs.length)
    (hBs : verifyBlocks bs.length bs = true) :
    verifyBlocks (emitExpr e cont bs).2.length (emitExpr e cont bs).2 = true := by
  induction e generalizing cont bs with
  | val v =>
    exact addBlock_verify hBs
      (by simp only [verifyInstr, decide_eq_true_eq]; exact Nat.lt_of_lt_of_le hCont (Nat.le_succ _))
  | var x =>
    exact addBlock_verify hBs
      (by simp only [verifyInstr, decide_eq_true_eq]; exact Nat.lt_of_lt_of_le hCont (Nat.le_succ _))
  | op f a b iha ihb =>
    simp only [emitExpr]
    let p1 := addBlock (.applyOp f cont) bs
    let p2 := emitExpr b p1.1 p1.2
    let p3 := addBlock (.opLeft p2.1) p2.2
    have h1 := addBlock_verify hBs (ins := .applyOp f cont)
      (by simp only [verifyInstr, decide_eq_true_eq]; exact Nat.lt_of_lt_of_le hCont (Nat.le_succ _))
    have h1lt := addBlock_lt (.applyOp f cont) bs
    have h2 := ihb p1.1 p1.2 h1lt h1
    have h2lt := (emitExpr_extends_and_lt b p1.1 p1.2).2.2
    have h3 := addBlock_verify h2 (ins := .opLeft p2.1)
      (by simp only [verifyInstr, decide_eq_true_eq]; exact Nat.lt_of_lt_of_le h2lt (Nat.le_succ _))
    have h3lt := addBlock_lt (.opLeft p2.1) p2.2
    exact iha p3.1 p3.2 h3lt h3
  | letIn x rhs body ihr ihb =>
    simp only [emitExpr]
    let p1 := addBlock (.exitLet cont) bs
    let p2 := emitExpr body p1.1 p1.2
    let p3 := addBlock (.enterLet x p2.1) p2.2
    have h1 := addBlock_verify hBs (ins := .exitLet cont)
      (by simp only [verifyInstr, decide_eq_true_eq]; exact Nat.lt_of_lt_of_le hCont (Nat.le_succ _))
    have h1lt := addBlock_lt (.exitLet cont) bs
    have h2 := ihb p1.1 p1.2 h1lt h1
    have h2lt := (emitExpr_extends_and_lt body p1.1 p1.2).2.2
    have h3 := addBlock_verify h2 (ins := .enterLet x p2.1)
      (by simp only [verifyInstr, decide_eq_true_eq]; exact Nat.lt_of_lt_of_le h2lt (Nat.le_succ _))
    have h3lt := addBlock_lt (.enterLet x p2.1) p2.2
    exact ihr p3.1 p3.2 h3lt h3
  | ite c thn els ihc iht ihe =>
    simp only [emitExpr]
    let p1 := emitExpr thn cont bs
    let p2 := emitExpr els cont p1.2
    let p3 := addBlock (.branch p1.1 p2.1) p2.2
    have h1 := iht cont bs hCont hBs
    have h1len := (emitExpr_extends_and_lt thn cont bs).2.1
    have h1lt := (emitExpr_extends_and_lt thn cont bs).2.2
    have h2 := ihe cont p1.2 (Nat.lt_of_lt_of_le hCont h1len) h1
    have h2len := (emitExpr_extends_and_lt els cont p1.2).2.1
    have h2lt := (emitExpr_extends_and_lt els cont p1.2).2.2
    have h3 := addBlock_verify h2 (ins := .branch p1.1 p2.1)
      (by simp only [verifyInstr, Bool.and_eq_true, decide_eq_true_eq]
          exact ⟨Nat.lt_of_lt_of_le h1lt (Nat.le_trans h2len (Nat.le_succ _)),
                 Nat.lt_of_lt_of_le h2lt (Nat.le_succ _)⟩)
    have h3lt := addBlock_lt (.branch p1.1 p2.1) p2.2
    exact ihc p3.1 p3.2 h3lt h3
  | effect site arg iha =>
    simp only [emitExpr]
    let p1 := addBlock (.callEffect site cont) bs
    have h1 := addBlock_verify hBs (ins := .callEffect site cont)
      (by simp only [verifyInstr, decide_eq_true_eq]; exact Nat.lt_of_lt_of_le hCont (Nat.le_succ _))
    have h1lt := addBlock_lt (.callEffect site cont) bs
    exact iha p1.1 p1.2 h1lt h1
  | group step body ihb =>
    simp only [emitExpr]
    let p1 := addBlock .exitGroup bs
    let p2 := emitExpr body p1.1 p1.2
    have h1 := addBlock_verify hBs (ins := .exitGroup) (by simp [verifyInstr])
    have h1l := addBlock_len_le .exitGroup bs
    have h1lt := addBlock_lt .exitGroup bs
    have h2 := ihb p1.1 p1.2 h1lt h1
    have h2l := (emitExpr_extends_and_lt body p1.1 p1.2).2.1
    have h2lt := (emitExpr_extends_and_lt body p1.1 p1.2).2.2
    exact addBlock_verify h2 (ins := .enterGroup step p2.1 cont)
      (by simp only [verifyInstr, Bool.and_eq_true, decide_eq_true_eq]
          exact ⟨Nat.lt_of_lt_of_le h2lt (Nat.le_succ _),
                 Nat.lt_of_lt_of_le hCont (Nat.le_trans h1l (Nat.le_trans h2l (Nat.le_succ _)))⟩)
  | loop x init cond step after ihi ihc ihs iha =>
    simp only [emitExpr]
    let p1 := addBlock (.exitLet cont) bs
    let p2 := emitExpr after p1.1 p1.2
    let p3 := addBlock (.loopNext x) p2.2
    let p4 := emitExpr step p3.1 p3.2
    let p5 := addBlock (.loopCheck x p4.1 p2.1) p4.2
    let p6 := emitExpr cond p5.1 p5.2
    let p7 := addBlock (.loopInit x p6.1) p6.2
    have h1 := addBlock_verify hBs (ins := .exitLet cont)
      (by simp only [verifyInstr, decide_eq_true_eq]; exact Nat.lt_of_lt_of_le hCont (Nat.le_succ _))
    have h1lt := addBlock_lt (.exitLet cont) bs
    have h2 := iha p1.1 p1.2 h1lt h1
    have h2lt := (emitExpr_extends_and_lt after p1.1 p1.2).2.2
    have h3 := addBlock_verify h2 (ins := .loopNext x) (by simp [verifyInstr])
    have h3l := addBlock_len_le (.loopNext x) p2.2
    have h3lt := addBlock_lt (.loopNext x) p2.2
    have h4 := ihs p3.1 p3.2 h3lt h3
    have h4l := (emitExpr_extends_and_lt step p3.1 p3.2).2.1
    have h4lt := (emitExpr_extends_and_lt step p3.1 p3.2).2.2
    have h5 := addBlock_verify h4 (ins := .loopCheck x p4.1 p2.1)
      (by simp only [verifyInstr, Bool.and_eq_true, decide_eq_true_eq]
          exact ⟨Nat.lt_of_lt_of_le h4lt (Nat.le_succ _),
                 Nat.lt_of_lt_of_le h2lt (Nat.le_trans h3l (Nat.le_trans h4l (Nat.le_succ _)))⟩)
    have h5lt := addBlock_lt (.loopCheck x p4.1 p2.1) p4.2
    have h6 := ihc p5.1 p5.2 h5lt h5
    have h6lt := (emitExpr_extends_and_lt cond p5.1 p5.2).2.2
    have h7 := addBlock_verify h6 (ins := .loopInit x p6.1)
      (by simp only [verifyInstr, decide_eq_true_eq]; exact Nat.lt_of_lt_of_le h6lt (Nat.le_succ _))
    have h7lt := addBlock_lt (.loopInit x p6.1) p6.2
    exact ihi p7.1 p7.2 h7lt h7
  | tryCatch body errVar handler ihb ihh =>
    simp only [emitExpr]
    let p1 := addBlock (.exitLet cont) bs
    let p2 := emitExpr handler p1.1 p1.2
    let p3 := addBlock (.exitTry cont) p2.2
    let p4 := emitExpr body p3.1 p3.2
    have h1 := addBlock_verify hBs (ins := .exitLet cont)
      (by simp only [verifyInstr, decide_eq_true_eq]; exact Nat.lt_of_lt_of_le hCont (Nat.le_succ _))
    have h1l := addBlock_len_le (.exitLet cont) bs
    have h1lt := addBlock_lt (.exitLet cont) bs
    have h2 := ihh p1.1 p1.2 h1lt h1
    have h2l := (emitExpr_extends_and_lt handler p1.1 p1.2).2.1
    have h2lt := (emitExpr_extends_and_lt handler p1.1 p1.2).2.2
    have h3 := addBlock_verify h2 (ins := .exitTry cont)
      (by simp only [verifyInstr, decide_eq_true_eq]
          exact Nat.lt_of_lt_of_le hCont (Nat.le_trans h1l (Nat.le_trans h2l (Nat.le_succ _))))
    have h3l := addBlock_len_le (.exitTry cont) p2.2
    have h3lt := addBlock_lt (.exitTry cont) p2.2
    have h4 := ihb p3.1 p3.2 h3lt h3
    have h4l := (emitExpr_extends_and_lt body p3.1 p3.2).2.1
    have h4lt := (emitExpr_extends_and_lt body p3.1 p3.2).2.2
    exact addBlock_verify h4 (ins := .enterTry errVar p2.1 p4.1)
      (by simp only [verifyInstr, Bool.and_eq_true, decide_eq_true_eq]
          exact ⟨Nat.lt_of_lt_of_le h2lt (Nat.le_trans h3l (Nat.le_trans h4l (Nat.le_succ _))),
                 Nat.lt_of_lt_of_le h4lt (Nat.le_succ _)⟩)
  | fail errId =>
    exact addBlock_verify hBs (by simp [verifyInstr])
  | par step left right ihl ihr =>
    simp only [emitExpr]
    have hLVer : verifyBranch (.mk (emitExpr left 0 [.done]).1 (emitExpr left 0 [.done]).2) = true := by
      have hDone : (emitExpr left 0 [.done]).2[0]? = some .done :=
        (emitExpr_extends_and_lt left 0 [.done]).1 0 .done rfl
      have hLt := (emitExpr_extends_and_lt left 0 [.done]).2.2
      have hBlk := ihl 0 [.done] (by simp) (by simp [verifyBlocks, verifyInstr])
      simp [verifyBranch, hLt, hDone, hBlk]
    have hRVer : verifyBranch (.mk (emitExpr right 0 [.done]).1 (emitExpr right 0 [.done]).2) = true := by
      have hDone : (emitExpr right 0 [.done]).2[0]? = some .done :=
        (emitExpr_extends_and_lt right 0 [.done]).1 0 .done rfl
      have hLt := (emitExpr_extends_and_lt right 0 [.done]).2.2
      have hBlk := ihr 0 [.done] (by simp) (by simp [verifyBlocks, verifyInstr])
      simp [verifyBranch, hLt, hDone, hBlk]
    exact addBlock_verify hBs
      (by simp only [verifyInstr, Bool.and_eq_true, decide_eq_true_eq, hLVer, hRVer, and_true]
          exact Nat.lt_of_lt_of_le hCont (Nat.le_succ _))

theorem compileExpr_verified (e : Expr) :
    verifyBranch (compileExpr e) = true := by
  simp only [compileExpr, verifyBranch, Bool.and_eq_true, decide_eq_true_eq]
  have hExt := emitExpr_extends_and_lt e 0 [.done]
  have hDone : (emitExpr e 0 [.done]).2[0]? = some .done := hExt.1 0 .done rfl
  have hBlk := emitExpr_verify e 0 [.done] (by simp) (by simp [verifyBlocks, verifyInstr])
  simp [hExt.2.2, hDone, hBlk]

/-! ### 3. Serializable State-Machine Runtime State (Zero `Expr` ASTs) -/

/-- Control frames on the compiled state machine's stack: contain ONLY flat
    `StateId`s, values, variable names, pass counters, paths, and environments. -/
inductive SMFrame where
  | opR      (vL : Val)
  | letScope (savedEnv : Env)
  | group    (step : StepId) (outerRp : Path) (after : StateId)
  | loopCond (x : Var) (v : Val) (pass : Nat) (condId : StateId) (savedEnv : Env) (outerRp : Path)
  | loopStep (x : Var) (pass : Nat) (condId : StateId) (savedEnv : Env) (outerRp : Path)
  | tryCatch (errVar : Var) (handlerId : StateId) (savedEnv : Env)
  deriving DecidableEq, Repr

/-- Execution mode of a branch state machine. -/
inductive SMMode where
  | run    (pc : StateId)
  | ret    (pc : StateId) (v : Val)
  | unwind (e : ErrId)
  deriving DecidableEq, Repr

/-- Complete serializable state of a paused compiled branch (zero `Expr` ASTs). -/
structure SMState where
  mode   : SMMode
  env    : Env
  rp     : Path
  frames : List SMFrame
  deriving DecidableEq, Repr

/-- Initial state of a compiled branch `b` in environment `env`. -/
def SMState.start (b : CompiledBranch) (env : Env) : SMState where
  mode   := .run b.entry
  env    := env
  rp     := []
  frames := []

/-- Open durable group paths on the state machine's frame stack. -/
def smOpenGroupPaths (bp : Path) : List SMFrame → List Path
  | [] => []
  | .group step outerRp _ :: fs => (bp ++ outerRp ++ [.step step]) :: smOpenGroupPaths bp fs
  | _ :: fs => smOpenGroupPaths bp fs

/-- Staleness check for a paused state-machine snapshot. -/
def smIsStale (S : Store) (bp : Path) (st : SMState) : Bool :=
  (smOpenGroupPaths bp st.frames).any (fun gp => (S.outcomes gp).isSome)

/-- Single deterministic pure step of a compiled branch state machine; returns
    `none` at terminal states and durable boundaries (`callEffect`, `enterGroup`,
    `exitGroup`, error unwind at `.group`, and `forkPar`). -/
def smPureStep (b : CompiledBranch) (st : SMState) : Option SMState :=
  match st.mode with
  | .run pc =>
    match b.blocks[pc]? with
    | some (.pushVal v next) =>
        some { st with mode := .ret next v }
    | some (.pushVar x next) =>
        some { st with mode := .ret next (Env.lookup st.env x) }
    | some (.enterTry errVar hId bodyId) =>
        some { st with mode := .run bodyId, frames := .tryCatch errVar hId st.env :: st.frames }
    | some (.raiseFail e) =>
        some { st with mode := .unwind e }
    | _ => none
  | .ret pc v =>
    match b.blocks[pc]? with
    | some (.opLeft rhsId) =>
        some { st with mode := .run rhsId, frames := .opR v :: st.frames }
    | some (.applyOp f next) =>
        match st.frames with
        | .opR vL :: fs => some { st with mode := .ret next (evalOp f vL v), frames := fs }
        | _ => none
    | some (.enterLet x bodyId) =>
        some { st with
          mode   := .run bodyId
          env    := st.env.extend x v
          frames := .letScope st.env :: st.frames }
    | some (.exitLet next) =>
        match st.frames with
        | .letScope savedEnv :: fs =>
            some { st with mode := .ret next v, env := savedEnv, frames := fs }
        | _ => none
    | some (.branch thnId elsId) =>
        some { st with mode := .run (if isTruthy v then thnId else elsId) }
    | some (.loopInit x condId) =>
        some { st with
          mode   := .run condId
          env    := st.env.extend x v
          rp     := st.rp ++ [.pass 0]
          frames := .loopCond x v 0 condId st.env st.rp :: st.frames }
    | some (.loopCheck x stepId afterId) =>
        match st.frames with
        | .loopCond _ vCurr pass condId savedEnv outerRp :: fs =>
            if isTruthy v then
              some { st with
                mode   := .run stepId
                env    := savedEnv.extend x vCurr
                rp     := outerRp ++ [.pass pass]
                frames := .loopStep x pass condId savedEnv outerRp :: fs }
            else
              some { st with
                mode   := .run afterId
                env    := savedEnv.extend x vCurr
                rp     := outerRp
                frames := .letScope savedEnv :: fs }
        | _ => none
    | some (.loopNext x) =>
        match st.frames with
        | .loopStep _ pass condId savedEnv outerRp :: fs =>
            some { st with
              mode   := .run condId
              env    := savedEnv.extend x v
              rp     := outerRp ++ [.pass (pass + 1)]
              frames := .loopCond x v (pass + 1) condId savedEnv outerRp :: fs }
        | _ => none
    | some (.exitTry next) =>
        match st.frames with
        | .tryCatch _ _ savedEnv :: fs =>
            some { st with mode := .ret next v, env := savedEnv, frames := fs }
        | _ => none
    | _ => none
  | .unwind e =>
    match st.frames with
    | .opR _ :: fs =>
        some { st with frames := fs }
    | .letScope savedEnv :: fs =>
        some { st with env := savedEnv, frames := fs }
    | .loopCond _ _ _ _ savedEnv outerRp :: fs =>
        some { st with env := savedEnv, rp := outerRp, frames := fs }
    | .loopStep _ _ _ savedEnv outerRp :: fs =>
        some { st with env := savedEnv, rp := outerRp, frames := fs }
    | .tryCatch errVar hId savedEnv :: fs =>
        some { st with
          mode   := .run hId
          env    := savedEnv.extend errVar (.nat e)
          frames := .letScope savedEnv :: fs }
    | .group _ _ _ :: _ => none   -- durable boundary: groupExitErr
    | [] => none                   -- terminal error

/-! ### 4. Compiled Event Horizon Store and Execution (`SMStore`, `SMHorizonRun`) -/

/-- Event Horizon pair holding a compiled `SMState` (zero `Expr` ASTs). -/
inductive SMPairState where
  | ended  (o : Outcome)
  | paused (st : SMState)
  deriving DecidableEq, Repr

structure SMBranchPair where
  build : BuildId
  state : SMPairState
  deriving DecidableEq, Repr

/-- Durable store storing compiled state-machine pairs instead of AST configurations. -/
structure SMStore where
  effects  : Path → SiteId → Option Outcome
  outcomes : Path → Option Outcome
  pairs    : Path → Option SMBranchPair

def SMStore.toBaseStore (SM : SMStore) : Store where
  effects  := SM.effects
  outcomes := SM.outcomes
  pairs    := fun _ => none

def SMStore.putEffect (SM : SMStore) (p : Path) (s : SiteId) (o : Outcome) : SMStore where
  effects := fun p' s' =>
    if p' = p ∧ s' = s then
      match SM.effects p' s' with
      | some old => some old
      | none     => some o
    else SM.effects p' s'
  outcomes := SM.outcomes
  pairs    := SM.pairs

def SMStore.putOutcome (SM : SMStore) (p : Path) (o : Outcome) : SMStore where
  effects := SM.effects
  outcomes := fun p' =>
    if p' = p then
      match SM.outcomes p' with
      | some old => some old
      | none     => some o
    else SM.outcomes p'
  pairs := SM.pairs

def SMStore.putPair (SM : SMStore) (bp : Path) (pair : SMBranchPair) : SMStore where
  effects  := SM.effects
  outcomes := SM.outcomes
  pairs    := fun bp' => if bp' = bp then some pair else SM.pairs bp'

def SMStore.dropPair (SM : SMStore) (bp : Path) : SMStore where
  effects  := SM.effects
  outcomes := SM.outcomes
  pairs    := fun bp' => if bp' = bp then none else SM.pairs bp'

def smPairIsStale (SM : SMStore) (bp : Path) : SMPairState → Bool
  | .ended _   => false
  | .paused st => (smOpenGroupPaths bp st.frames).any (fun gp => (SM.outcomes gp).isSome)

def smUsablePair (curBuild : BuildId) (SM : SMStore) (bp : Path) : Option SMPairState :=
  match SM.pairs bp with
  | some pair =>
    if pair.build = curBuild ∧ smPairIsStale SM bp pair.state = false then
      some pair.state
    else
      none
  | none => none

/-- Helper: enter continuation after a durable outcome (`ret next v` or `unwind e`). -/
def smApplyOutcome (next : StateId) (st : SMState) : Outcome → SMState
  | .ok v  => { st with mode := .ret next v }
  | .err e => { st with mode := .unwind e }

mutual
  /-- Event Horizon execution of a compiled branch `b` at `bp`:
      restores directly to `st.pc` in O(1) from `SM.pairs bp` if usable,
      otherwise starts at `SMState.start b env`. -/
  inductive SMHorizonRun (Ω : Oracle) (curBuild : BuildId) :
      SMStore → Path → CompiledBranch → Env → Outcome → Trace → SMStore → Type where
    | restoreEnded {SM : SMStore} {bp : Path} {b : CompiledBranch} {env : Env} {o : Outcome} :
        smUsablePair curBuild SM bp = some (.ended o) →
        SMHorizonRun Ω curBuild SM bp b env o [] SM
    | restorePaused {SM SM' : SMStore} {bp : Path} {b : CompiledBranch} {env : Env}
                    {st : SMState} {o : Outcome} {tr : Trace} :
        smUsablePair curBuild SM bp = some (.paused st) →
        SMCfgRun Ω curBuild SM bp b st o tr SM' →
        SMHorizonRun Ω curBuild SM bp b env o tr SM'
    | fallback {SM SM' : SMStore} {bp : Path} {b : CompiledBranch} {env : Env}
               {o : Outcome} {tr : Trace} :
        smUsablePair curBuild SM bp = none →
        SMCfgRun Ω curBuild SM bp b (.start b env) o tr SM' →
        SMHorizonRun Ω curBuild SM bp b env o tr SM'

  /-- Compiled state-machine execution from state `st` in branch `b`. -/
  inductive SMCfgRun (Ω : Oracle) (curBuild : BuildId) :
      SMStore → Path → CompiledBranch → SMState → Outcome → Trace → SMStore → Type where
    | doneOk {SM : SMStore} {bp : Path} {b : CompiledBranch} {pc : StateId}
             {v : Val} {env : Env} {rp : Path} :
        b.blocks[pc]? = some .done →
        SMCfgRun Ω curBuild SM bp b ⟨.ret pc v, env, rp, []⟩ (.ok v) [] SM
    | doneErr {SM : SMStore} {bp : Path} {b : CompiledBranch} {e : ErrId}
              {env : Env} {rp : Path} :
        SMCfgRun Ω curBuild SM bp b ⟨.unwind e, env, rp, []⟩ (.err e) [] SM
    | pure {SM SM' : SMStore} {bp : Path} {b : CompiledBranch} {st st' : SMState}
           {o : Outcome} {tr : Trace} :
        smPureStep b st = some st' →
        SMCfgRun Ω curBuild SM bp b st' o tr SM' →
        SMCfgRun Ω curBuild SM bp b st o tr SM'
    | effHit {SM SM' : SMStore} {bp : Path} {b : CompiledBranch}
             {pc next : StateId} {site : SiteId} {arg : Val} {env : Env} {rp : Path}
             {fs : List SMFrame} {oE o : Outcome} {tr : Trace} :
        b.blocks[pc]? = some (.callEffect site next) →
        SM.effects (bp ++ rp) site = some oE →
        SMCfgRun Ω curBuild SM bp b (smApplyOutcome next ⟨.ret pc arg, env, rp, fs⟩ oE) o tr SM' →
        SMCfgRun Ω curBuild SM bp b ⟨.ret pc arg, env, rp, fs⟩ o tr SM'
    | effMiss {SM SM' : SMStore} {bp : Path} {b : CompiledBranch}
              {pc next : StateId} {site : SiteId} {arg : Val} {env : Env} {rp : Path}
              {fs : List SMFrame} {o : Outcome} {tr : Trace} :
        b.blocks[pc]? = some (.callEffect site next) →
        SM.effects (bp ++ rp) site = none →
        SMCfgRun Ω curBuild (SM.putEffect (bp ++ rp) site (Ω (bp ++ rp) site arg))
          bp b (smApplyOutcome next ⟨.ret pc arg, env, rp, fs⟩ (Ω (bp ++ rp) site arg)) o tr SM' →
        SMCfgRun Ω curBuild SM bp b ⟨.ret pc arg, env, rp, fs⟩ o
          (⟨bp ++ rp, site, arg⟩ :: tr) SM'
    | groupSkip {SM SM' : SMStore} {bp : Path} {b : CompiledBranch}
                {pc body after : StateId} {step : StepId} {env : Env} {rp : Path}
                {fs : List SMFrame} {oG o : Outcome} {tr : Trace} :
        b.blocks[pc]? = some (.enterGroup step body after) →
        SM.outcomes (groupPath bp rp step) = some oG →
        SMCfgRun Ω curBuild SM bp b (smApplyOutcome after ⟨.run pc, env, rp, fs⟩ oG) o tr SM' →
        SMCfgRun Ω curBuild SM bp b ⟨.run pc, env, rp, fs⟩ o tr SM'
    | groupEnter {SM SM' : SMStore} {bp : Path} {b : CompiledBranch}
                 {pc body after : StateId} {step : StepId} {env : Env} {rp : Path}
                 {fs : List SMFrame} {o : Outcome} {tr : Trace} :
        b.blocks[pc]? = some (.enterGroup step body after) →
        SM.outcomes (groupPath bp rp step) = none →
        SMCfgRun Ω curBuild SM bp b
          ⟨.run body, env, rp ++ [.step step], .group step rp after :: fs⟩ o tr SM' →
        SMCfgRun Ω curBuild SM bp b ⟨.run pc, env, rp, fs⟩ o tr SM'
    | groupExitOk {SM SM' : SMStore} {bp : Path} {b : CompiledBranch}
                  {pc after : StateId} {step : StepId} {v : Val} {env : Env}
                  {rp outerRp : Path} {fs : List SMFrame} {o : Outcome} {tr : Trace} :
        b.blocks[pc]? = some .exitGroup →
        SMCfgRun Ω curBuild (SM.putOutcome (groupPath bp outerRp step) (.ok v))
          bp b ⟨.ret after v, env, outerRp, fs⟩ o tr SM' →
        SMCfgRun Ω curBuild SM bp b ⟨.ret pc v, env, rp, .group step outerRp after :: fs⟩ o tr SM'
    | groupExitErr {SM SM' : SMStore} {bp : Path} {b : CompiledBranch}
                   {after : StateId} {step : StepId} {e : ErrId} {env : Env}
                   {rp outerRp : Path} {fs : List SMFrame} {o : Outcome} {tr : Trace} :
        SMCfgRun Ω curBuild (SM.putOutcome (groupPath bp outerRp step) (.err e))
          bp b ⟨.unwind e, env, outerRp, fs⟩ o tr SM' →
        SMCfgRun Ω curBuild SM bp b ⟨.unwind e, env, rp, .group step outerRp after :: fs⟩ o tr SM'
    | par {SM SM₁ SM₂ SM₃ : SMStore} {bp : Path} {b leftSM rightSM : CompiledBranch}
          {pc next : StateId} {step : StepId} {env : Env} {rp : Path} {fs : List SMFrame}
          {oL oR o : Outcome} {trL trR trK : Trace} :
        b.blocks[pc]? = some (.forkPar step leftSM rightSM next) →
        SMHorizonRun Ω curBuild SM (branchPath bp rp step 0) leftSM env oL trL SM₁ →
        SMHorizonRun Ω curBuild SM₁ (branchPath bp rp step 1) rightSM env oR trR SM₂ →
        SMCfgRun Ω curBuild SM₂ bp b
          (smApplyOutcome next ⟨.run pc, env, rp, fs⟩ (combinePar oL oR)) o trK SM₃ →
        SMCfgRun Ω curBuild SM bp b ⟨.run pc, env, rp, fs⟩ o (trL ++ trR ++ trK) SM₃
end

end EventHorizon

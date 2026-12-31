-- Copyright (C) 2026 SyncMyOrders Sp. z o.o.
-- SPDX-License-Identifier: AGPL-3.0-or-later

import EventHorizon.Syntax
import EventHorizon.Keys

/-!
# Sequential CEK Machine and Pure Reference Semantics

Each sequential branch executes as a deterministic CEK machine whose
configurations `Cfg` pause only at:
1. terminal completion (`apply o rp []`),
2. external effect calls (`apply (.ok arg) rp (.effArg site :: k)`),
3. durable step group entry (`eval (.group step body) env rp k`),
4. durable step group exit (`apply o rp (.groupEnd step outerRp :: k)`),
5. nested parallel fork-join (`eval (.par step left right) env rp k`).

All other steps (pure ops, `let`, `ite`, `loop` iterations, `tryCatch`/`fail`
unwinding) are captured by a single total computable function `pureStep`.
-/

namespace EventHorizon

/-- External world oracle: deterministic outcome of an effect call given its
    full durability path, site ID, and argument value. -/
abbrev Oracle := Path → SiteId → Val → Outcome

/-- One observable external effect invocation sent to the host (cache miss). -/
structure CallEvent where
  path : Path
  site : SiteId
  arg  : Val
  deriving DecidableEq, Repr

abbrev Trace := List CallEvent

/-- Continuation frames within a single sequential branch. -/
inductive KontFrame where
  | opL      (f : Op) (rhs : Expr) (env : Env)
  | opR      (f : Op) (vL : Val)
  | letBody  (x : Var) (body : Expr) (env : Env)
  | iteBody  (thn els : Expr) (env : Env)
  | effArg   (site : SiteId)
  | groupEnd (step : StepId) (outerRp : Path)
  | loopInit (x : Var) (cond step after : Expr) (env : Env)
  | loopCond (x : Var) (v : Val) (pass : Nat) (cond step after : Expr) (env : Env) (outerRp : Path)
  | loopStep (x : Var) (pass : Nat) (cond step after : Expr) (env : Env) (outerRp : Path)
  | tryBody  (errVar : Var) (handler : Expr) (env : Env)
  deriving DecidableEq, Repr

abbrev Kont := List KontFrame

/-- Machine configuration of a sequential branch. -/
inductive Cfg where
  | eval  (e : Expr) (env : Env) (rp : Path) (k : Kont)
  | apply (o : Outcome) (rp : Path) (k : Kont)
  deriving DecidableEq, Repr

/-- Starting configuration of a branch `(e, env)`. -/
def Cfg.start (e : Expr) (env : Env) : Cfg :=
  .eval e env [] []

def Cfg.kont : Cfg → Kont
  | .eval _ _ _ k => k
  | .apply _ _ k  => k

/-- Full paths of all durable step groups currently open on a continuation stack. -/
def openGroupPaths (bp : Path) : Kont → List Path
  | [] => []
  | .groupEnd step outerRp :: k => (bp ++ outerRp ++ [.step step]) :: openGroupPaths bp k
  | _ :: k => openGroupPaths bp k

/-- Path of child branch `b` inside a `par` form `step` at branch `bp` and relative path `rp`. -/
def branchPath (bp rp : Path) (step : StepId) (b : BranchId) : Path :=
  bp ++ rp ++ [.step step, .branch b]

/-- Path of durable step group `step` at branch `bp` and relative path `rp`. -/
def groupPath (bp rp : Path) (step : StepId) : Path :=
  bp ++ rp ++ [.step step]

/-- Single deterministic pure step; returns `none` at terminal states and durable boundaries. -/
def pureStep : Cfg → Option Cfg
  | .eval (.val v) _ rp k =>
      some (.apply (.ok v) rp k)
  | .eval (.var x) env rp k =>
      some (.apply (.ok (Env.lookup env x)) rp k)
  | .eval (.op f a b) env rp k =>
      some (.eval a env rp (.opL f b env :: k))
  | .eval (.letIn x rhs body) env rp k =>
      some (.eval rhs env rp (.letBody x body env :: k))
  | .eval (.ite c t e) env rp k =>
      some (.eval c env rp (.iteBody t e env :: k))
  | .eval (.effect site arg) env rp k =>
      some (.eval arg env rp (.effArg site :: k))
  | .eval (.group _ _) _ _ _ =>
      none
  | .eval (.loop x init cond step after) env rp k =>
      some (.eval init env rp (.loopInit x cond step after env :: k))
  | .eval (.tryCatch body errVar handler) env rp k =>
      some (.eval body env rp (.tryBody errVar handler env :: k))
  | .eval (.fail e) _ rp k =>
      some (.apply (.err e) rp k)
  | .eval (.par _ _ _) _ _ _ =>
      none
  | .apply _ _ [] =>
      none
  | .apply (.ok v) rp (.opL f rhs env :: k) =>
      some (.eval rhs env rp (.opR f v :: k))
  | .apply (.ok vR) rp (.opR f vL :: k) =>
      some (.apply (.ok (evalOp f vL vR)) rp k)
  | .apply (.ok v) rp (.letBody x body env :: k) =>
      some (.eval body (env.extend x v) rp k)
  | .apply (.ok v) rp (.iteBody t e env :: k) =>
      some (.eval (if isTruthy v then t else e) env rp k)
  | .apply (.ok _) _ (.effArg _ :: _) =>
      none
  | .apply _ _ (.groupEnd _ _ :: _) =>
      none
  | .apply (.ok v) rp (.loopInit x cond step after env :: k) =>
      some (.eval cond (env.extend x v) (rp ++ [.pass 0])
        (.loopCond x v 0 cond step after env rp :: k))
  | .apply (.ok b) _ (.loopCond x v pass cond step after env outerRp :: k) =>
      if isTruthy b then
        some (.eval step (env.extend x v) (outerRp ++ [.pass pass])
          (.loopStep x pass cond step after env outerRp :: k))
      else
        some (.eval after (env.extend x v) outerRp k)
  | .apply (.ok v') _ (.loopStep x pass cond step after env outerRp :: k) =>
      some (.eval cond (env.extend x v') (outerRp ++ [.pass (pass + 1)])
        (.loopCond x v' (pass + 1) cond step after env outerRp :: k))
  | .apply (.ok v) rp (.tryBody _ _ _ :: k) =>
      some (.apply (.ok v) rp k)
  -- Error unwinding: stops at `tryBody` (caught) and `groupEnd` (durable boundary);
  -- unwinds through all other frames (restoring `outerRp` when leaving a loop).
  | .apply (.err e) rp (.tryBody errVar handler env :: k) =>
      some (.eval handler (env.extend errVar (.nat e)) rp k)
  | .apply (.err e) _ (.loopCond _ _ _ _ _ _ _ outerRp :: k) =>
      some (.apply (.err e) outerRp k)
  | .apply (.err e) _ (.loopStep _ _ _ _ _ _ outerRp :: k) =>
      some (.apply (.err e) outerRp k)
  | .apply (.err e) rp (.opL _ _ _ :: k) =>
      some (.apply (.err e) rp k)
  | .apply (.err e) rp (.opR _ _ :: k) =>
      some (.apply (.err e) rp k)
  | .apply (.err e) rp (.letBody _ _ _ :: k) =>
      some (.apply (.err e) rp k)
  | .apply (.err e) rp (.iteBody _ _ _ :: k) =>
      some (.apply (.err e) rp k)
  | .apply (.err e) rp (.effArg _ :: k) =>
      some (.apply (.err e) rp k)
  | .apply (.err e) rp (.loopInit _ _ _ _ _ :: k) =>
      some (.apply (.err e) rp k)

/-- A pure step never pops a `groupEnd` frame, so every open group remains open. -/
theorem pureStep_preserves_openGroups {bp : Path} {cfg cfg' : Cfg}
    (h : pureStep cfg = some cfg') :
    openGroupPaths bp cfg'.kont = openGroupPaths bp cfg.kont := by
  cases cfg with
  | eval e env rp k =>
    cases e <;> simp [pureStep] at h <;> subst h <;> simp [Cfg.kont, openGroupPaths]
  | apply o rp k =>
    cases k with
    | nil => simp [pureStep] at h
    | cons f rest =>
      cases o with
      | ok v =>
        cases f <;> simp [pureStep] at h
        all_goals
          first
          | (subst h; simp [Cfg.kont, openGroupPaths])
          | (split at h <;> cases h <;> simp [Cfg.kont, openGroupPaths])
      | err e =>
        cases f <;> simp [pureStep] at h <;> subst h <;> simp [Cfg.kont, openGroupPaths]

/-- Pure reference semantics: evaluates `cfg` on branch `bp` directly against `Ω`
    with no durable store. -/
inductive RefRun (Ω : Oracle) : Path → Cfg → Outcome → Prop where
  | done (bp rp : Path) (o : Outcome) :
      RefRun Ω bp (.apply o rp []) o
  | pure {bp : Path} {cfg cfg' : Cfg} {o : Outcome} :
      pureStep cfg = some cfg' →
      RefRun Ω bp cfg' o →
      RefRun Ω bp cfg o
  | eff {bp rp : Path} {site : SiteId} {arg : Val} {k : Kont} {o : Outcome} :
      RefRun Ω bp (.apply (Ω (bp ++ rp) site arg) rp k) o →
      RefRun Ω bp (.apply (.ok arg) rp (.effArg site :: k)) o
  | groupEnter {bp rp : Path} {step : StepId} {body : Expr} {env : Env} {k : Kont} {o : Outcome} :
      RefRun Ω bp (.eval body env (rp ++ [.step step]) (.groupEnd step rp :: k)) o →
      RefRun Ω bp (.eval (.group step body) env rp k) o
  | groupExit {bp rp outerRp : Path} {step : StepId} {oG o : Outcome} {k : Kont} :
      RefRun Ω bp (.apply oG outerRp k) o →
      RefRun Ω bp (.apply oG rp (.groupEnd step outerRp :: k)) o
  | par {bp rp : Path} {step : StepId} {left right : Expr} {env : Env} {k : Kont}
        {oL oR o : Outcome} :
      RefRun Ω (branchPath bp rp step 0) (.start left env) oL →
      RefRun Ω (branchPath bp rp step 1) (.start right env) oR →
      RefRun Ω bp (.apply (combinePar oL oR) rp k) o →
      RefRun Ω bp (.eval (.par step left right) env rp k) o

/-- Reference semantics is completely deterministic. -/
theorem RefRun.det {Ω : Oracle} {bp : Path} {cfg : Cfg} {o₁ o₂ : Outcome}
    (h₁ : RefRun Ω bp cfg o₁) (h₂ : RefRun Ω bp cfg o₂) :
    o₁ = o₂ := by
  induction h₁ generalizing o₂ with
  | done _ _ _ =>
    cases h₂ with
    | done => rfl
    | pure hp _ => simp [pureStep] at hp
  | pure hp _ ih =>
    cases h₂ with
    | done => simp [pureStep] at hp
    | pure hp' h₂' =>
      rw [hp] at hp'
      cases hp'
      exact ih h₂'
    | eff => simp [pureStep] at hp
    | groupEnter => simp [pureStep] at hp
    | groupExit => simp [pureStep] at hp
    | par => simp [pureStep] at hp
  | eff _ ih =>
    cases h₂ with
    | pure hp _ => simp [pureStep] at hp
    | eff h₂' => exact ih h₂'
  | groupEnter _ ih =>
    cases h₂ with
    | pure hp _ => simp [pureStep] at hp
    | groupEnter h₂' => exact ih h₂'
  | groupExit _ ih =>
    cases h₂ with
    | pure hp _ => simp [pureStep] at hp
    | groupExit h₂' => exact ih h₂'
  | par hL hR _ ihL ihR ihK =>
    cases h₂ with
    | pure hp _ => simp [pureStep] at hp
    | par hL' hR' hK' =>
      have eqL := ihL hL'
      have eqR := ihR hR'
      subst eqL; subst eqR
      exact ihK hK'

/-- Framing helper: appending an outer continuation `kOuter` below `k` commutes
    with `pureStep` whenever `k` is non-empty (or `cfg` is `.eval`). -/
def Cfg.appendKont (kOuter : Kont) : Cfg → Cfg
  | .eval e env rp k => .eval e env rp (k ++ kOuter)
  | .apply o rp k    => .apply o rp (k ++ kOuter)

theorem pureStep_appendKont {cfg cfg' : Cfg} (kOuter : Kont)
    (h : pureStep cfg = some cfg') :
    pureStep (cfg.appendKont kOuter) = some (cfg'.appendKont kOuter) := by
  cases cfg with
  | eval e env rp k =>
    cases e <;> simp [pureStep] at h <;> subst h <;> simp [Cfg.appendKont, pureStep]
  | apply o rp k =>
    cases k with
    | nil => simp [pureStep] at h
    | cons f rest =>
      cases o with
      | ok v =>
        cases f <;> simp [pureStep] at h
        all_goals
          first
          | (subst h; simp [Cfg.appendKont, pureStep])
          | (split at h <;> cases h <;> simp [Cfg.appendKont, pureStep, *])
      | err e =>
        cases f <;> simp [pureStep] at h <;> subst h <;> simp [Cfg.appendKont, pureStep]

/-- Framing theorem for durable groups: running a group body `cfg` to `oG` and
    then continuing `apply oG outerRp kOuter` is equivalent to running `cfg`
    directly with `.groupEnd step outerRp :: kOuter` on the stack. -/
theorem RefRun.frameGroup {Ω : Oracle} {bp outerRp : Path} {step : StepId}
    {cfg : Cfg} {oG o : Outcome} {kOuter : Kont}
    (hBody : RefRun Ω bp cfg oG)
    (hRest : RefRun Ω bp (.apply oG outerRp kOuter) o) :
    RefRun Ω bp (cfg.appendKont (.groupEnd step outerRp :: kOuter)) o := by
  induction hBody with
  | done _ _ _ =>
    exact RefRun.groupExit hRest
  | pure hp _ ih =>
    exact RefRun.pure (pureStep_appendKont _ hp) (ih hRest)
  | eff _ ih =>
    exact RefRun.eff (ih hRest)
  | groupEnter _ ih =>
    exact RefRun.groupEnter (ih hRest)
  | groupExit _ ih =>
    exact RefRun.groupExit (ih hRest)
  | par hL hR _ _ _ ihK =>
    exact RefRun.par hL hR (ihK hRest)

end EventHorizon

-- Copyright (C) 2026 SyncMyOrders Sp. z o.o.
-- SPDX-License-Identifier: AGPL-3.0-or-later

/-!
# Minimal Fork-Join Calculus for the Event Horizon Model

This file defines the minimal deterministic workflow calculus that captures
every construct interacting with durable execution and the Event Horizon:

* pure values, local variables, binary operators, `let`, and conditionals (`ite`);
* external side-effecting calls (`effect`) at a static `SiteId`;
* named durable step groups (`group`) that record their outcome on completion;
* counted loops (`loop`) whose pass number enters the durability path;
* error handling (`tryCatch`, `fail`), including deferred failures returned by
  parallel branches;
* arbitrarily nested fork-join parallelism (`par`), where sibling branches share
  only immutable parent bindings and rejoin solely at the parent.
-/

namespace EventHorizon

abbrev Var      := Nat
abbrev SiteId   := Nat
abbrev StepId   := Nat
abbrev ErrId    := Nat
abbrev BuildId  := Nat
abbrev BranchId := Nat

/-- Runtime values (immutable, purely functional). -/
inductive Val where
  | nat  (n : Nat)
  | bool (b : Bool)
  | pair (a b : Val)
  deriving DecidableEq, Repr

/-- Pure binary operators. -/
inductive Op where
  | add
  | sub
  | eq
  | lt
  | mkPair
  | fst
  | snd
  deriving DecidableEq, Repr

/-- Evaluation of a pure binary operator (total; type mismatches yield `bool false`). -/
def evalOp : Op → Val → Val → Val
  | .add,    .nat a,      .nat b => .nat (a + b)
  | .sub,    .nat a,      .nat b => .nat (a - b)
  | .eq,     a,           b      => .bool (decide (a = b))
  | .lt,     .nat a,      .nat b => .bool (decide (a < b))
  | .mkPair, a,           b      => .pair a b
  | .fst,    .pair a _,   _      => a
  | .snd,    .pair _ b,   _      => b
  | _,       _,           _      => .bool false

/-- Truthiness for conditionals and loop tests. -/
def isTruthy : Val → Bool
  | .bool b => b
  | .nat n  => n != 0
  | .pair _ _ => true

/-- Result of an expression, effect, group, or branch. -/
inductive Outcome where
  | ok  (v : Val)
  | err (e : ErrId)
  deriving DecidableEq, Repr

/-- Deterministic join of two parallel branch outcomes.
    A branch failure is carried as a deferred error and raised once at the join. -/
def combinePar : Outcome → Outcome → Outcome
  | .ok vL, .ok vR => .ok (.pair vL vR)
  | .err e, _      => .err e
  | .ok _,  .err e => .err e

/-- Minimal fork-join workflow expressions. -/
inductive Expr where
  | val      (v : Val)
  | var      (x : Var)
  | op       (f : Op) (a b : Expr)
  | letIn    (x : Var) (rhs : Expr) (body : Expr)
  | ite      (cond : Expr) (thn els : Expr)
  | effect   (site : SiteId) (arg : Expr)
  | group    (step : StepId) (body : Expr)
  | loop     (x : Var) (init : Expr) (cond : Expr) (step : Expr) (after : Expr)
  | tryCatch (body : Expr) (errVar : Var) (handler : Expr)
  | fail     (e : ErrId)
  | par      (step : StepId) (left : Expr) (right : Expr)
  deriving DecidableEq, Repr

/-- Immutable lexical environment mapping variables to values. -/
abbrev Env := List (Var × Val)

def Env.lookup (env : Env) (x : Var) : Val :=
  match env with
  | [] => .nat 0
  | (y, v) :: rest => if x = y then v else Env.lookup rest x

def Env.extend (env : Env) (x : Var) (v : Val) : Env :=
  (x, v) :: env

/-- Static ordering tables emitted by the compiler alongside a build.
    Keys carry step/site identities, while execution order comes from these tables. -/
structure Tables where
  stepOrd : StepId → Nat
  siteOrd : SiteId → Nat

end EventHorizon

# Embedding the compiler

How a program other than this repository compiles and runs a Runtara Lisp
workflow. `examples/embedder` does all of it and is run by the tests.

**Unstable.** The embedding interface may change across pre-1.0 releases.
Current language and lowering boundaries are listed at the end.

## The parts

An embedder supplies three things and gets two back.

| Supplies | What it is |
|---|---|
| The workflow's source | A `.rt` file's text |
| Effect declarations | For each effect a workflow may call: its name, the import that reaches it, its inputs |
| A runtime module | A wasm module built from this repository's crates, with or without a plug |

| Gets | What it is |
|---|---|
| A wasm core module | The compiled workflow, to instantiate and run |
| A description | The module's steps, effect sites, `fail`s and imports, and a fingerprint |

```rust
use runtara_compiler::workflow::compile;

let compiled = compile(source, &declarations, &runtime_module_bytes)?;
// compiled.module: Vec<u8>, compiled.description: Description
```

`compile` is a pure function: it reads no file, no clock and no
environment, and starts no process. The same inputs give the same bytes.

## Effect declarations

An effect is a call that touches the outside world, and **the language has
none of its own**. A workflow reaches one only by calling it:

```lisp
(ns orders.total
  (:require [store :as store]
            [runtara.core :as wf]))

(defn run [data]
  (let [order ^{:timeout-ms 500} (store/get-order {:id (:id data)})
        _     (wf/delay 1000)]
    (:total order)))
```

`store` and `runtara.core` here are namespaces of effects, and both are the
embedder's. The embedder declares every effect a workflow may call
(`runtara_lisp::EffectDeclaration`):

- `name`: `namespace/member`;
- `imports.call`: the module and name the compiled module imports it under.
  They are the embedder's to choose;
- `imports.start`: an import that begins the call and returns a ticket, for
  an effect whose calls can overlap others. Without it the effect is only
  ever called in its turn;
- `imports.handed`: a function of the embedder's own shape that each call
  is handed, by its place in the module's function table. See "An effect
  handed a function";
- `clock`: whether this effect is the clock, which a deadline reads. At
  most one is;
- `positional`: the inputs a call gives by position, in order. With
  `["durationMs"]`, `(wf/delay 1000)` gives the input `durationMs`. With
  none, a call's one argument is a map of the inputs themselves, as in
  `(store/get-order {:id 1})`;
- `kind`: what kind of step a call is, for a plug's events. With none it is
  the effect's name;
- `signature.inputs`: each input's name, type, requiredness, and optional
  `enumValues` / nested `schema` (`EffectType`). A required input that is
  absent or `nil` when the call is made fails the call before the import is
  called (and a static `nil` is refused during validation as `E025`);
- `signature.output`: the shape of the value the effect returns
  (`EffectType`: `"any"`, `"null"`, primitives, `"array"` with `items`,
  `"object"` with optional known `fields`, `nullable`, and `enumValues`;
  defaults to `"any"` when omitted in JSON). Used by `runtara-lisp-analysis`
  for cross-step field/type/nullability/enum checking (`E028`, `E031`–`E033`);
  not written into Wasm tables and does not affect `Description::build`;
- `starts_run`: read by validation (`runtara-lisp-analysis`), not by the
  compiler.

Declarations read as JSON (`EffectDeclarations` is `Deserialize`) refuse a
field they do not have, at any depth: a misspelt field, or one a declaration
no longer has, fails to read rather than being passed over.

How a call is read does not depend on the declarations:

- every argument inside `(ns/member args...)` is an argument to the effect;
- step options are always written as prefix reader metadata `^{...}` before
  the call: `:id` and `:name` name the step, and every other key is passed
  to the import (or an embedder's form) as written. A call with options and
  no inputs writes `^{:id "before"} (wf/get-state)`, and a positional call
  whose last argument is a map writes `^{:id "post"} (http/post url {:a 1})`.

A workflow that calls an effect that is not declared does not compile, and
neither does a call with more arguments than its declaration names.

Two forms are the language's and need no declaration:

- `(try (fn [] body) (fn [err] handler))`: the body's value, or the
  handler's when the body fails;
- `(fail error)`: raise `error`, any value.

### The workflow's header

`(def config {...})` has five keys the language reads: `:name`,
`:description`, `:inputs`, `:outputs` and `:variables`. Every other key is
the embedder's. It is kept as written, in the order written, in
`LispWorkflow::settings`, and the formatter prints it back; the embedder
reads and checks it.

## Forms of the embedder's

A call of an effect is one import called once. An embedder that wants a
call to mean more (the call made again while it fails, a handler of its own
on a call, a child workflow run in place) writes a form: Rust code that
turns the call into general kernel, `runtara_lisp_forms::GExpr`.

```rust
use runtara_compiler::workflow::compile_with;
use runtara_lisp_forms::{Arg, FormCall, Forms, GExpr, Handler, LowerError};

struct Fallback;

impl Forms for Fallback {
    fn expand(&self, call: &FormCall<'_>) -> Option<Result<GExpr, LowerError>> {
        let Arg::Function { params, body } = call.option("fallback")? else {
            return None;
        };
        let [error] = params.as_slice() else { return None };
        Some(call.call(&["fallback"]).map(|attempt| GExpr::Group {
            step: Some(call.step.clone()),
            handler: Some(Handler { error: error.clone(), body: Box::new(body.clone()) }),
            body: Box::new(attempt),
        }))
    }
}

let compiled = compile_with(source, &declarations, &Fallback, &runtime_module_bytes)?;
```

Every call in the workflow is offered to `expand`, forms before
declarations: the call may name an effect that is declared, or a name only
the form gives meaning to. `None` declines, and the call is a call of its
effect. What `expand` is given:

| Field | What it is |
|---|---|
| `effect`, `declared` | The name the call uses, and its declaration when it has one |
| `args` | The arguments, each lowered: a value, or a function |
| `options` | The options in the order written, without `:id` and `:name` |
| `step` | The step the call is: its id, kind and name |
| `at` | Where the call is, for an error |

An argument or an option may be `(fn [params] body)`. It reaches the form
as `Arg::Function`: the body lowered, with each parameter a local of that
name, which the form binds with a `let`, as a group's handler's error, or
as a loop's names. A function is not a value: it cannot be bound, returned
or passed to an effect, and a call given one that no form takes does not
compile.

`call.call(&["option-a", ...])` (`FormCall::call(&self, without: &[&str])`) gives the call as the language lowers it, less the
options named, which the form acts on itself; `call.as_step(body)` puts a
body in the call's step. The general kernel has what a form is built from:

| Form | What it is |
|---|---|
| `Group` | A step, when it has one, and a handler, when it has one |
| `Loop`, `Recur` | Bindings, and a body that ends with its value or with a `Recur` that binds them again and runs it once more. With `track_path`, each pass has its own place in the path of the effects inside it, so the loop sits in a step's `Group`; without, it is a loop with no effect in it, not a step, and has no place in the path |
| `Each`, `Parallel` | Bodies that may overlap. A `Parallel` body with `defer_error` (a `future`'s) keeps its failure until `@` reads it; one without fails the form at once |
| `Deadline` | A length of time the body's calls are under |
| `Effect` | A call of an effect, which must be declared |

A workflow brought into another, as a child run in place, is lowered with
`lower_workflow_with` and then made to fit: `replace_refs` gives it the
caller's values where it read its own input. Its steps keep their ids. They
are inside the calling step, so a durability key names them under it: the
child's `send`, run by step `notify`, is `notify.send`. Each copy has effect
sites of its own, so a plug records each apart. `rename_steps` gives every
step inside a new id, for an embedder that wants one; an id it makes must
still be a step ID.

The fingerprint does not cover the forms. An embedder whose forms change
has, as far as a compiled module goes, a new compiler.

For an editor, `runtara_lisp_analysis::ValidationOptions::forms` says how a
form handles a call (`FormKind`): `FormKind::Replaces` replaces the call
completely (not checked against a declaration, may take functions), while
`FormKind::Wraps { consumed_options }` wraps a declared effect call (allowing
functions in `consumed_options` while still checking the underlying effect
declaration, arity, and required inputs). In both cases, what is inside the
call is still checked, and data flow sees a function's body as steps that
read the function's parameters.

`examples/embedder` has the form above. `runtara-test-host`'s `forms.rs`
has three more: a call retried, a call with a handler, and a child workflow
run in place.

## Diagnostics for an editor

Parsing and validation give `runtara_lisp::Diagnostic`s. `message` is a
sentence for a reader; beside it is what an editor needs to say it its own
way, each left out of the JSON when empty:

- `code`, which is stable;
- `params`: the values the message names, by name. `DIAGNOSTIC_PARAMS`
  lists the names each code may carry;
- `related`: other places the diagnostic is about, each with a `role`, such
  as the first of two steps with one id (`first-definition`);
- `fix`: the kind of edit that would mend it (`FixKind`), such as
  `rename-step`, `close-form`, `move-to-metadata`, or `rename-reference`
  (paired with `params.didYouMean` fuzzy suggestions).

Validation leaves `nodeId` empty, on the diagnostic and on each related
place: which construct a canvas shows at a span is the canvas's to say.

Beyond default validation (which includes cross-step schema/occurrence
typing with nested object/array input checking, pure-operator type checking
`E034`, impossible equality/enum comparison checks `E035` and dead-branch
warnings `W088`, 2-pass loop `recur` fixpoint typing, misplaced step-option
detection `E027`, unknown input/field checks `E026`/`E029`/`E031`, strict
workflow `:outputs` checks `E030` plus extra-key warning `W083`), three
additive static analyses are available:

- **Event-Horizon & snapshot lints & Horizon Plan**: enable
  `ValidationOptions::horizon_lints = true` (or call
  `runtara_lisp_analysis::horizon_lints`) for AST-level checks (`W084`,
  `W099`, `W101`–`W107`), or call
  `runtara_compiler::horizon::analyze_workflow` / `analyze_program` /
  `inspect_horizon_plan` for exact post-`Forms`/post-`sm` liveness,
  wave-parallelism, elided buffer, auto-narrowed slot (effect results, pure
  map bindings, and nested static keyword paths), and snapshot growth budget
  reports (`HorizonPlan::budget`, `W108` nested `EachResults` buffers,
  `W109` high live-slot suspension points) without linking a Wasm runtime
  module.
- **Typed scope & multi-error parse recovery**: call
  `runtara_lisp_analysis::scope_at` to inspect every in-scope binding and its
  inferred `EffectType` schema at any workflow node id, and
  `runtara_lisp::parse_workflow_recover` (or
  `runtara_lisp_analysis::parse_workflow_recover`) to collect multiple syntax
  and lowering errors in a single pass.
- **Static upgrade compatibility diff**: call
  `runtara_compiler::upgrade::diff_descriptions`, `diff_tables`, or
  `diff_workflows` to classify an edit (`FastRestore`, `SafeReplay`,
  `NeedsAttention`, or `Incompatible`) over step/site tables, `OrderTables`,
  and `Description::build` before deploying to in-flight runs.

`runtara_lisp_analysis::validate_expr` checks one expression before it is
spliced into a workflow: against the effects' declarations, and with the
names in scope at the construct it is for, given by its id (`if-1`, a step,
a `let` binding). Names the workflow does not bind there yet can be added.
What only a whole workflow says (step ids that clash, variables read and
not declared) is checked once the expression is in it.

## The compiled module

It exports its memory and two functions.

- `alloc(len: i32) -> i32`: memory in the module for the embedder to write
  into. It may be called from inside an import.
- `run(input: i32, len: i32) -> i32`: run the workflow. The input is JSON
  text, an object with `data`, `variables` and `run`, which the workflow's
  parameters read. It returns the address of three 32-bit integers: a
  status, then the address and length of a text.

| Status | The text |
|---|---|
| 1 | The workflow's result, as JSON |
| 0 | The error that ended it, as JSON |
| 2 | A JSON array of what would wake the suspended program |
| 3 | An unrecoverable abort raised by a plug, as JSON (not catchable by `try`) |

**An instance runs a workflow once.** To resume a suspended workflow, make a
new instance and call `run` again with the same input over the same store.
The plug replays what was recorded and the program carries on from where it
stopped.

### An effect's import

Each effect the workflow calls is one imported function, under the module
and name its declaration gave:

```text
(site: i32, path: i32, path_len: i32, args: i32, args_len: i32, expiry: i64, out: i32) -> i32
```

- `site`, with the `path_len` 32-bit integers at `path`, says where in the
  program the call is. It is the same on every run of the same module, so a
  host that must not act twice on a replay can use it as the call's
  identity. The path has an entry for each loop iteration, each item of a
  mapping form and each parallel body the call is inside. The durability
  key of the place (below) names the same call by the steps around it.
- `args` is JSON text: an object with `input`, the call's inputs, and
  `options` when the call has any, with their keys as the workflow wrote
  them (`timeout-ms`, not `timeoutMs`).
- `expiry` is when the call must have answered by, in the clock's
  milliseconds, or -1. See "Deadlines".
- The import writes its answer's bytes into memory from `alloc`, and writes
  their address and length, two 32-bit integers, at `out`.
- It returns what the bytes are:

| Returns | The bytes |
|---|---|
| 0 | The effect's value, as JSON |
| 1 | The effect's error: a JSON object, by convention with `code`, `message`, `category` and `severity`. Anything else is taken as a text |
| 2 | "Not yet": what would wake the program, as JSON. Only under a plug that can resume |

An import that waits for its answer never returns 2. With no plug a 2 is an
error, since nothing could resume the program.

### Calls that overlap

Futures, and a mapping form with `:parallelism`, are parallel bodies. They
always give what running them in order gives. Whether their calls overlap is
the embedder's choice: they do where effects have a `start` import.

A future's failure is raised where `@` reads it, and a handler there may
catch it. A failure no `@` raised during the run, because nothing reads the
future or the run took no path that does, is raised once the `let` has its
value: it fails the `let` there, after what the `let` did. Validation warns
of a future nothing reads (`W098`).

- A **start import** has the call import's parameters without `out`, and
  returns a ticket: a 32-bit integer the host chooses.
- The module then imports two more functions, from the module `runtara`:
  - `wait(tickets: i32, count: i32)`: return when every one of the `count`
    tickets at `tickets` has an answer, or can only have one after a
    suspension;
  - `take(ticket: i32, out: i32) -> i32`: the answer of the call started
    under `ticket`, as a call import gives it.
- The module runs the bodies ahead of their turn (in wave mode, `mode = 1`),
  each as far as a call whose outcome is not known, and starts that call.
  It waits for all it started, takes their answers, and goes round again
  until nothing more starts, stopping early when at most one branch has
  pending calls (`CONSECUTIVE_SINGLE_BRANCH_LIMIT`) or when the active
  ticket window reaches `MAX_WAVE_TICKETS` (512). Then it runs the exact
  same compiled branch functions in order (`mode = 0`), with each call
  answered by what was taken. A mapping form with `:parallelism n` does
  this `n` items at a time.
- A plug's "before effect" is called when a call is started, which is
  ahead of its turn; "after effect" is called in order.
- A body that suspends does not stop the others. The run ends suspended
  once every body has ended or is waiting, with what would wake each. Under
  `:parallelism n` a waiting body is still one of the `n`: the run suspends
  at the end of a group of `n` items with a body waiting, and the items
  after it are begun when it is launched again and none of the group
  waits.

### Deadlines

`^{:timeout-ms n}` on a `loop`, a `future`, or a mapping form over an effect is a
deadline around it. `n` is a positive whole number of milliseconds. One
written as a literal is checked when the program is parsed, as any option's
literal is; validation refuses a constant it can fold (`E147`); one computed
as the program runs is refused when the deadline is entered, before any call
under it.

- On entry the module calls the effect declared as the clock, as it calls
  any effect, and adds `n`: that is the expiry. Under a durable plug the
  clock's answer is recorded, so the expiry is the same on every replay.
- Every call inside is given the expiry, and so is the plug. Inside another
  deadline the sooner expiry holds.
- The module does not watch the clock. **A call made after its expiry is
  the import's to fail**, and a wait's to cut short; the error is then
  routed like any other.
- A program with a deadline and no clock declared does not compile.

### Errors

An error ends the workflow unless a `try` around it catches it. There are
four sources:

- an effect's import returned 1. The error is the object it returned, with
  `stepId` added where it has none: the id of the step the call is in;
- a required input was missing: `code` is `STEP_REQUIRED_INPUT_MISSING` or
  `STEP_REQUIRED_INPUT_NULL`, with the step and the inputs at fault. Under
  a plug, this check runs only when `before_effect` asks to run the import,
  not when a recorded outcome is replayed;
- an operator refused its arguments (a division by zero, a number where a
  string must be). This error is only a text;
- the program called `fail`: the error is the value it was called with.
  Nothing is imported for it and no import is called. A `fail` the author
  wrote in the workflow's body is in the program's fail table, and a plug
  is told of it as it raises (`Hook::fail`); nothing records it. A `fail`
  in a `defn-` helper's body is not: it is no construct of the workflow's.

An error that is only a text, which is also what an import's answer becomes
when it is not an object, has this shape:

```json
{"message": "division by zero", "code": null, "category": "unknown", "severity": "error"}
```

### What the module does not do for an effect

The compiler passes a call's inputs and options to its import and nothing
more. Whatever else a call needs is the import's work: looking up a
connection named in the options, bounding the call by a time limit, turning
one call into several host calls.

## Runtime modules and plugs

A runtime module is one Rust build for `wasm32-unknown-unknown`: the
runtime, and at most one plug. This repository builds two:

| Module | Crate | Its imports |
|---|---|---|
| plain | `runtara-rt-plain` | None |
| durable | `runtara-rt-durable` | `durable.get`, `durable.put` |

```sh
cargo build -p runtara-rt-plain -p runtara-rt-durable \
  --target wasm32-unknown-unknown --profile wasm-release
```

A **plug** is Rust code implementing `runtara_lisp_rt::Hook`. The runtime
calls it around every effect and every step, and tells it of every `fail`
the author wrote:

| Call | When | It answers |
|---|---|---|
| `before_effect` | At an effect site, before its import | Run the import, use this outcome in its place, skip (yield `nil`), or abort the run |
| `after_effect` | After the import answered, or the plug's outcome was used | Continue with this outcome, suspend, or abort the run |
| `group_enter` | Before a step's body | Run it, skip it with this recorded outcome, skip yielding `nil`, or abort the run |
| `group_exit` | After a step's body, with its outcome | Nothing |
| `fail` | A `fail` the author wrote raised its error, before the error unwinds | Nothing: the error is unchanged. The default does nothing |
| `checkpoint` | After an ordered effect completes (before advancing to the next state) | `true` to capture the running branch's pair now and bound tail replay length; `false` by default |
| `put_pair` | When a branch pauses or checkpoints, or when an ended child pair is flushed upon a sibling suspending | Nothing: persists the branch's pair bytes under its key (`_c`, `x_c`, `each~i_c`) |
| `get_pair` | When entering a branch (`rt_branch_enter`) | `Some(pair)` if present, valid, and not stale; `None` to replay that branch from `pc = 0` |

An `Abort` answer ends the run immediately with status `3`, bypassing every
enclosing `try` handler and halting any active parallel wave without
starting further calls. A `Skipped` answer yields `nil` without calling the
import, running the group body, or writing a new record.

- `before_effect` is called once for each reached site and path in one run;
  `after_effect` is called once when the call's import runs (not when
  `before_effect` returns `Use`/`Skipped`/`Abort`, nor when the
  required-input check fails after `Before::Run`).
- A plug never calls an effect's import. It is built before any effect is
  declared.
- A plug learns what a site or a step is from the program's tables, by the
  id its hook was called with: `runtara_lisp_rt::tables::site(id)` and
  `group(id)` give the effect's name, per-group site ordinal, and the
  step's id, kind, effect, name, `result_used`, and `caught` flags.
  `fail(id)` gives a `fail`'s id (the name it is bound to, or `fail-1`, a
  number, as a canvas has it), the step it is in, and `caught`: whether a
  `try` around it or a `future` holds its error where it is raised.
- A `fail` is no step and has no key: a plug records nothing of it. It is
  told again whenever the code around it runs again, and not at all inside
  a step whose recorded outcome is used, nor ahead of its turn in a
  parallel form.

The **durable plug** (`runtara_plug_durable::Durable`) records every
effect's outcome and every step's in a store, and answers from the store
after. Its host needs are `Store::get` and `Store::put` (with optional
`Store::get_prefix` and `Store::put_batch`, which default to `None` and a
loop of `put` calls). The durable module's two imports are that store:

- `get(key: i32, key_len: i32, out: i32) -> i32`: 1 when the store has the
  key, having written the value into memory from `alloc` and its address
  and length at `out`; 0 when it has not;
- `put(key: i32, key_len: i32, value: i32, value_len: i32)`.

`Durable::with_checkpoint_every(store, every)` enables periodic
checkpoints every `N` completed ordered effect calls (in `runtara-rt-durable`,
passing `"checkpoint_every=<N>"` via `compile_kernel_carrying` opts into
this).

Each record is stored in a versioned binary envelope (version `2`):
`[version: u8][kind: u8 ('v'|'e'|'s'|'c')][meta_len: u16 LE][meta: UTF-8][payload]`,
where `meta` carries provenance (the effect name for an effect site,
`"{kind}:{effect}"` for a group when `effect` is present and differs from
`kind`, `kind` for other groups, or `"capture"` for kind `'c'` branch
pairs) and `payload` is the value or the error in the
runtime's exact encoding, an effect's as a step's: JSON in which a map is
`{"~m": [[key, value], ...]}`, a set `{"~s": [...]}`, an integer beyond 64
bits `{"~n": "digits"}`, and a whole double beyond 2^53 `{"~f": n}`. The
runtime reads the JSON an import answered once, as it arrives, so a plug
is given and records the exact encoding. Kind
`'s'` marks a skipped step whose value is `nil`, and kind `'c'` holds a
branch pair (`_c`, `x_c`, `each~i_c`). `Durable` fails closed
with `Abort` (`RECORD_FORMAT_INCOMPATIBLE` or
`RECORD_PROVENANCE_MISMATCH`) if a stored record is empty, unversioned,
corrupt, of an unknown version, or disagrees with the current step or
effect site's provenance.

Keys are durability keys (`runtara_durable_keys`): text in `a-z`, `0-9`,
`-`, `.`, `~` and `_`, which never needs encoding. A step's result is under
its frame path: the steps around it, outermost first, each with the pass it
is on, then its own ID. `each-order~3.charge` is step `charge` on pass 3 of
loop `each-order`. An effect's outcome is under the frame path where it is
and `_e<ordinal>`, where `ordinal` is zero-based within that enclosing step
(or outside every step): `each-order~3.charge_e0`, or `_e0` outside every
step. Inserting or removing an effect in another step does not shift this
step's ordinals. A step inside a child workflow run in place is under the
step that runs it: `notify.send`. Branch pairs (`runtara_durable_keys::pair_key`)
use kind `'c'` everywhere: `_c` for the root branch, `x_c` for a parallel
body step `x`, and `each~3_c` for item `3` of an overlapping mapping step
`each`. `runtara_durable_keys::compare` defines the program-derived partial
order over keys using `OrderTables` (`Tables::to_order_tables`).

The pass of a path entry goes on the step whose form counts it
(`tables::Group::path`). An entry no step counts is left out — including a
`Parallel` form whether at root or nested inside a loop — because the steps
in its branches are keyed by their own step IDs (`each-order~3.a`,
`each-order~3.b`), so reordering parallel branches preserves their keys;
duplicate sibling step IDs in a `Parallel` are refused at compile time
(`CompileError::Lower(LowerError::StepClash { .. })` when compiling source,
or `CompileError::Tables` for hand-built kernels). A loop or a mapping form an
embedder's form makes must still be inside a step. A key names steps by ID
and holds no group number or global site index, so the same step at the
same place keeps the same keys in a new version.
`runtara_durable_keys` also parses keys and gives the prefix ranges a store
can drop when a step ends: its own records (`X_`), everything inside it
(`X.`, `X~`) and everything inside one pass (`X~3.`, `X~3~`, `X~3_`).

### Captures where a program suspends

A program resumed under the durable plug starts each open branch directly
from its captured state (`pc`, branch-local path, deadlines, and live
values) where the plug has kept its pair, and otherwise runs that branch
from `pc = 0` while the plug answers what it recorded: the cost of a
replay grows with the run's history, that of a restore does not
(`docs/replay.md`). What follows is what each branch pair holds; "The
plug's part in a restore" is how a run resumes from them.

- **Nothing is pending at an effect.** Before it is emitted, a program is
  settled: an effect that is an argument of a call, an item of a
  collection, a `recur`'s value or a call's option is bound in a `let`
  around its form, with every argument before it that could fail. Each is
  evaluated once and in the order it was. Even effectful `:keys` defaults
  are lowered into explicit `BindKeyField` / `BranchIfZero` blocks. So
  while an effect runs or a parallel form waits, every value a branch
  holds is in its live slots or active sequential `Each` buffers.
- **Every site and capturable state has a live map** (`Description::live`
  and `Description::branches`): those values, in `SlotId` order (excluding
  parent parameters), followed by one vector per active sequential `Each`
  buffer.
- **Under a plug, each branch captures its own pair** where the program
  suspends (or when `Hook::checkpoint` triggers in ordered execution),
  encoded via `runtara_lisp_rt::snapshot`: the exact encoding, with a
  future's failure carrying a deterministic `Deferred.id` (`{"id": "...",
  "error": ..., "raised": bool}`), ancestor deferred errors referenced by
  `{"~d": "<id>"}` without duplicating payloads, per-branch `"raised"` IDs
  propagated monotonically, and NaN and the infinities refused. A module
  that keeps `rt_snapshot_taken` (`compile_keeping`) lets its host read
  the root `_c` capture: the address of two 32-bit integers, the address
  and length of the JSON, or 0.

  ```json
  {"build": "…", "branch": 0, "pc": 4, "path": [2], "deadlines": [1500],
   "values": {"values": [2, 13], "deferred": []}, "raised": ["f_c"]}
  ```

  (`"raised"` is omitted when empty.)
- **Parallel and overlapping forms nest cleanly at any depth.** Each child
  branch (`future` or overlapping `Each` item) is compiled to its own
  `CompiledBranch` receiving immutable outer captures as parameters. When
  a child branch pauses, it writes its own pair (`x_c` or `each~3_c`)
  with its `branch`, `pc`, branch-local `path`, branch-local `deadlines`,
  `values`, and `raised`; when a child branch ends, its `{"build": "…",
  "ended": {"values": [<val>], "deferred": [...]}, "raised": [...]}` pair
  is buffered on its parent and flushed via `Hook::put_pair` only if a
  sibling suspends (so a parallel form that completes without suspending
  writes zero child `*_c` records). The parent branch writes its own
  paused pair at its `ForkPar`/`ForkEach` `pc`. On resume, the parent
  restores to that `pc` via `br_table`, takes each ended child's value
  directly, restores each paused child to its own `pc` via `br_table`,
  and runs any branch with no usable pair from `pc = 0`.
- **In-memory wave pairs.** During wave lookahead (`mode = 1`), paused and
  ended branch pairs are kept in `wave_pairs` in memory and are never
  written to the durable store until ordered execution (`mode = 0`)
  suspends or checkpoints.
- **A capture is refused** (`"refused": "why"` in place of `values` and
  `deadlines` on `rt_snapshot_taken`) where it would not be all the
  branch holds: a value with no encoding, or other deadlines than the
  compiler saw at `pc`.
- **Each pair names its build** (`Description::build`), which the module
  hands its runtime module when it starts under a plug. It is good for a
  module of that build and no other.

#### The plug's part in a restore

A plug that keeps pairs implements `put_pair(&[u8], &[u8])`,
`get_pair(&[u8], &[u32]) -> Option<Vec<u8>>`, and `checkpoint() -> bool`
on `Hook` (defaulting to no-ops / `false`). The durable plug:

1. **Persists each branch pair to the store** under its key (`_c`, `x_c`,
   `each~3_c`, via `runtara_durable_keys::pair_key`, record kind `c`)
   wrapped in `encode_capture`, after the record of the effect the branch
   suspends at. Whether a pair is kept is the store's to decide, and a
   checkpoint interval can be configured via `Durable::with_checkpoint_every`.
   A store applies a run's puts in order, so a pair kept never names a
   place whose earlier records are missing.
2. **Restores each branch independently, then replays its tail.** Each
   branch enters at `rt_branch_enter`, checks `build`, validates `pc` and
   `deadlines.len()` against `tables::branch(branch)`, restores its live
   slots, sequential `Each` buffers, local path, and deadlines, unions any
   `"raised"` deferred-error IDs, and jumps in O(1) via `br_table` to
   `pc`. Every effect and step reached from `pc` goes through the plug as
   on a replay, answering what was recorded after the pair.
3. **Anything wrong means a replay of that branch, not an abort.** No
   pair, one of another build, one that does not decode, or one that is
   stale — where any group in the state's static `open_groups` or its
   enclosing ancestor chain has a recorded outcome in the store (checked
   by `Durable::get_pair` via `tables::branch` and `group_key`) — falls
   back to `pc = 0` for that branch over its recorded outcomes. A bad pair
   never fails a run, and never invalidates sibling or ancestor branches
   that have valid pairs. A program that takes other than a pair of its
   own build holds is a fault of the compiler, and aborts.
4. **Enclosing groups remain tracked across a restore.** `open_groups` at
   `pc` are restored onto the branch's group stack so `group_exit` still
   runs when those groups complete (unless an ancestor `DeferredError` was
   raised inside the group, in which case `group_exit` is omitted so a
   replay without that child pair re-executes the failing future). Steps
   already completed before `pc` are not re-entered, and the suspending
   site's `before_effect` is called again as execution resumes at `pc`.
5. **A plug holds nothing across a suspension but its store.**

### An embedder's own runtime module

An embedder that wants a plug of its own builds its own module. Plugs wrap
one another as ordinary Rust. Three things make a crate a runtime module:

1. it depends on `runtara-lisp-rt`, whose exports are then the module's;
2. it exports `rt_plug_install`, a function that calls
   `runtara_lisp_rt::plug::install` with its plug. The compiler sees the
   export and has the program call it first. A module without it has no
   plug;
3. whatever its plug needs of the host, it imports.

`examples/embedder/runtime-module` is one: the durable plug inside a plug
that emits an event when each step starts, ends, or is replayed.

### An effect the runtime module answers

An effect's import need not be the host's. When the runtime module exports
a function named as the import's module and name joined by a dot, the
compiled workflow calls that function, and imports nothing for the effect.

- An effect declared with `imports.call` of module `ids` and name `next` is
  answered by a runtime module that exports `ids.next`. The declaration is
  the same either way: with another runtime module the same effect is an
  import.
- The function has the shape of an effect's import, and does what one does:
  it writes its answer into memory from the runtime's allocator
  (`runtara_lisp_rt::abi::rt_alloc`, which is what `alloc` calls), writes
  the address and length at `out`, and returns 0, 1 or 2.
- The plug is called around it as around any effect.
- The same holds for an effect's `start` import, and for `runtara.wait` and
  `runtara.take`.
- An export whose parameters and results are not the import's does not
  link.
- Such an effect is not among the description's `imports`.

### An effect handed a function

A runtime module is built once, and so are its imports. An effect it answers
may still have to reach a function that differs from one workflow to the
next: one of a set the embedder knows only when a workflow is compiled. The
effect's declaration then names that function, and the compiled module
imports it and hands it to the call.

```rust
EffectImports {
    call: ImportName::new("freight", "quote"),
    start: None,
    handed: Some(HandedImport {
        import: ImportName::new("carrier", "road"),
        params: vec![CoreType::I32],
        results: vec![CoreType::I32],
    }),
}
```

- The compiled module imports `carrier.road` with the parameters and
  results given, which are numbers (`CoreType`), and holds it in its
  function table, past the runtime module's own entries.
- The effect's call has one more parameter, last, after `out`: the
  function's index in the table, an `i32`. So has its `start`, when it has
  one.
- The function that answers the call, here the runtime module's export
  `freight.quote`, calls through the table. In Rust built for wasm that
  index is a function pointer:
  `transmute::<usize, unsafe extern "C" fn(i32) -> i32>(index)`.
- Effects may share one `call` and be handed different functions, which is
  the use: `freight/road` and `freight/air` are both answered by
  `freight.quote`. The function reads which effect a call is from the
  site's entry in the program's tables (`tables::site(id)`).
- A function handed to several effects is imported once and has one place.
  One import cannot have two shapes: that does not compile.
- The runtime module must have exactly one table, of functions, as a Rust
  build has.
- In the description the function is an import with the role `handed`, and
  the first effect that asked for it.

Nothing says the call must be answered by the runtime module: a host that
answers it is given the index too, which is of use to it only if it reads
the module's table.

`examples/embedder` has both freight effects.

### A runtime module with an entry of its own

An embedder whose host cannot call `run` as it is (it calls a function of
another shape, or wants work done around the workflow inside the module)
gives its runtime module an entry.

1. The runtime module imports `run` from the module `runtara`, with `run`'s
   parameters and result. The compiler links that import to the compiled
   workflow's own `run`: it is not an import of the compiled module. The
   same holds for `alloc`.
2. The embedder asks for the entry to be kept:
   `compile_keeping(source, &declarations, &forms, &runtime, &["start"])`.
   The compiled module then exports the runtime module's function `start`
   as well, with everything it reaches. `compile_kernel_keeping` is the
   same for a program already in the general kernel.

Without step 2 the entry is left out like any function the workflow does not
reach. A name the runtime module does not export, or one the compiled module
exports already, does not compile. The names kept are part of the
fingerprint.

`examples/embedder` does both: its runtime module answers `ids/next` and has
the entry `start`.

### A setting the module carries to its runtime module

A runtime module is built once, for every workflow. A setting of the
embedder's that is fixed when a workflow is compiled (whether this one
reports its steps, say) cannot be built into it, and asking the host for it
costs a call. `compile_kernel_carrying(.., keep, Some(text))` has the
compiled module carry a text: it is written with the site and group tables,
and the runtime module reads it with `runtara_lisp_rt::tables::carried()`
once the program has started (`rt_plug_install` runs before the tables are
handed over, so a plug reads it when its first hook is called, not when it
is installed). The compiler does not read the text. The description has it
as `carried`, and it is part of the fingerprint; a module that carries
nothing is described and fingerprinted as before.

## The description

`compile` takes source. `compile_kernel` takes a program already in the
general kernel (`runtara_lisp_forms::GExpr`). Both give a module and a
`Description` (`compiled.description`), with `Description::to_json()`:

- `steps` (Rust `Description::steps: Vec<Group>`): every step, by its id:
  `stepId` (`Group::step_id`), `kind` (`Group::kind`, the declaration's or
  the effect's name), `effect` (`Group::effect`, the canonical effect name
  for an effect-call step or `null` for structural steps), `name`
  (`Group::name`). Step ids come from `runtara_lisp::node_ids::step_ids`
  (which builds `runtara_lisp::node_ids::NodeIdMap` in two passes — steps
  first, then non-step constructs — so editing pure bindings or control
  flow never renumbers or renames steps). Every step id is lowercase
  letters, digits and `-`, 1 to 64 characters
  (`runtara_durable_keys::validate_step_id`). An `:id` outside that rule
  does not compile (`LowerError::StepId`, and `E153` in validation, with
  the nearest valid id); two explicit `:id`s that normalize to the same
  step id are refused by validation (`E152`). A name a step is bound to is
  normalized: `order_total` is `order-total`, `valid?` is `valid`. A step
  with no name is named after what it does: a call after its effect
  (`store/get-order` is `get-order`), a loop `while`, a mapping form
  `split`. A step id is never numbered: a step's records are kept under its
  id, so an id that came from where the step is would pass one step's
  records to another when an edit moves the steps. Two steps that would
  have one id do not compile (`LowerError::StepClash`): the second needs a
  name of its own, a binding or an `:id` (a canvas still shows such a
  workflow, numbering the second, `order-2`, with
  `runtara_lisp::node_ids::NodeIdMap::clash` saying so). `start` and
  `finish` are the workflow's own (`RESERVED_STEP_IDS`): a step bound to
  either, or given either as its `:id`, does not compile, and a call with no
  name whose effect has either name is named with its namespace too
  (`control/start` is `control-start`). A kernel an embedder makes is held to
  the same rule (`CompileError::StepId`). `idFrom` (`Group::id_from`,
  `IdFrom`) says where the id came from: `name` where it was made from a
  name the author gave (an `:id` or a binding), `derived` where it was made
  from what the step does. It is no name to show: that is `name`, the
  step's `:name`, which a step may have whatever its id came from. Tables
  written before `idFrom` say it as `named` (`true` for `name`), and are
  read so. `resultUsed` (`Group::result_used`) is a conservative
  liveness flag (`false` only when the step's value is provably discarded,
  such as bound to `_` or an unreferenced local). `caught` (`Group::caught`)
  says whether the step executes inside a `try` or group error handler.
  `span` (Rust `Description::step_spans: Vec<Option<Span>>`, kept off-Wasm)
  gives the step's source span (`{start, end, line, col}`) or `null`.
  `path` (`Group::path`) says what the step's path counts: for each entry,
  outermost first, the index in `steps` of the step around the loop or
  mapping form that numbers it, or `null` where no step counts it (such as
  parallel bodies). A plug reads the same of a group
  (`tables::Group::path`), so it can name the pass a step is in by the
  steps it is inside. `parent` (`Group::parent`) is the index of the step
  this one is directly inside, or `null`: a step's recorded outcome stands
  for those of the steps inside it. Steps are listed in the order of the
  program, a step before the steps inside it, so the steps at or after a
  place in the program are those from its outermost step on;
- `sites` (Rust `Description::sites: Vec<Site>`): every effect site, by its
  id: `effect` (`Site::effect`), `group` (`Site::group`, the step index it
  is in or `null`), `ordinal` (`Site::ordinal`, zero-based within that
  `group`), `path` (`Site::path`, the enclosing loop/mapping step indices or
  `null` entries for parallel bodies), `required`
  (`Site::required: Vec<RequiredInput>`, each emitted in JSON with `"name"`
  and `"type"` from `RequiredInput::data_type`), `span` (Rust
  `Description::site_spans`, kept off-Wasm), and `synthetic` (Rust
  `Description::synthetic_sites`, `true` for compiler-synthesized clock
  sites inside deadlines, kept off-Wasm);
- `fails` (Rust `Description::fails: Vec<Fail>`): every `fail` the author
  wrote in the workflow's body, by its id in the fail table: `id`
  (`Fail::id`, the name it is bound to or a number such as `fail-1`, the
  id a canvas gives it), `idFrom` (`name` or `derived`), `group` (the step
  index it is in or `null`), `path` (as a site's), `caught` (whether a
  `try` around it or a `future` holds its error where it is raised), and
  `span` (Rust `Description::fail_spans`, kept off-Wasm). No `fail` is a
  step, and none has a key;
- `imports` (Rust `Description::imports: Vec<Import>`): every function the
  module imports, in the module's order, each emitted with `module`,
  `name`, `effects` (the list of every effect sharing that import; empty for
  plug, `wait`, and `take` imports), and `role`: `plug` for the runtime
  module's own, `call` and `start` for an effect's, `wait` and `take` for
  the two that overlap needs, `handed` for a function an effect's call is
  handed. What the runtime module answers itself, and what it imports of the
  program, is not imported and is not here;
- `hasPlug` (Rust `Description::has_plug: bool`): whether the runtime module
  has a plug;
- `carried` (Rust `Description::carried: Option<String>`): the text the
  module carries to its runtime module (omitted from `to_json()` when
  `None`);
- `fingerprint` (Rust `Description::fingerprint: String`): the SHA-256 of
  the compiler's version, the source, the declarations, the runtime module,
  and what the module keeps and carries;
- `live` (Rust only, `Description::live: Vec<Option<Vec<Live>>>`, not in
  `to_json()`): for each site in `sites`, what the program holds there, in
  the order a capture takes it (see "Captures where a program suspends"):
  `Let` and `Loop` for the value of a binding of the forms around the site,
  with the name its pattern binds it to, if any (a name the compiler made
  begins with `#`, and the futures of a `let` are one map, `__futures_1`);
  `Handler` for the error a handler runs with; `EachItems` and
  `EachResults` for a mapping form's items and its results so far;
- `branches` (Rust only, `Description::branches: Vec<BTreeMap<u32, Vec<Live>>>`,
  not in `to_json()`): for each compiled branch (`0` is root, `1..` are
  parallel and overlapping child branches), a sparse map from capturable
  state `pc` to what is live there (`live_in[pc] \ params`, plus
  `EachResults` for active sequential `Each` buffers). The runtime tables
  embedded inside the Wasm module (`Tables::to_runtime_json()`) extend
  the public schema (`Tables::to_json()`) with `seqRank`, `passModes`,
  and `branches` (per-state `openGroups` and `deadlineDepth`) without
  changing `Description::to_json()`;
- `build` (Rust only, `Description::build: String`, not in `to_json()`):
  the SHA-256 of the code emitted for the program, its constants,
  `tables.to_runtime_json()`, `live`, and `branches`. It is what a branch
  pair is good for. Where `fingerprint` is what the compiler was given,
  `build` is what it made of it: it changes whenever that code does, even
  with the source unchanged, and not when the source changes only in its
  layout.

## Testing against a fake host

`runtara-test-host` runs a compiled module in wasmtime with every import
satisfied but a function an effect is handed, which is of the embedder's
own shape: effects answer from a script with a value, an error or "not
yet", and the durable plug's store is a map. It gives back what was called,
in order. The compiler's own effect cases run on it
(`crates/runtara-compiler/tests/effect_cases.rs`). Where the module keeps
`rt_snapshot_taken`, the host reads what each run took where it suspended
(`Host::snapshot`).

## Current language and lowering boundaries

A workflow using any of these does not compile, and says so:

- an effect in the function of a collection form other than a mapping form:
  `filter`, `reduce` and the rest take a pure function;
- metadata options other than those accepted by the form (`:id`, `:name`,
  and embedder options on effect calls; `:id`, `:name`, `:parallelism`,
  `:timeout-ms` on mapping forms `mapv`, `pmap`, and `map-indexed`; `:id`,
  `:name`, and `:timeout-ms` on `loop` and `future`; a `loop` or mapping
  form that calls no effect is no step, and takes no metadata, as no other
  form that is no step does);
- an `:id` on a `future` whose body is one step that has an `:id` of its
  own: the future is that step, and its ID is given once;
- a function as an argument or an option of a call that no form of the
  embedder's takes: an effect takes values.

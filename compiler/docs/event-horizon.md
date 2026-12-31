# The event horizon

A design for resuming a run from its state at any depth of parallel forms,
replacing the shape of stages 1 and 2 in `docs/restore-plan.md` while
keeping what they are built on. Nothing here is built yet; the spikes at
the end decide whether it is.

## Why

A resume costs what it reads. Records alone make it replay the whole
history; stages 1 and 2 made it restore a capture and replay what came
after, but only where the capture reached:

| Suspended in | Today |
|---|---|
| Sequential code, any depth | Restored |
| A parallel form inside a long loop | Restored (stage 1) |
| A long branch of the outermost form | Restored (stage 2) |
| A branch inside a branch | Replayed from the outer branch's start |

The last row is not rare: a branch that loops and fans out on each pass.
Measured with `replay_measure` (a branch looping, two branches inside each
pass, in waves): a resume at pass 40,000 reads 80,009 records in 1.07 s,
and resuming after every pass adds up to about 6 hours. The same branch
without the inner form reads 8 records in 0.26 ms.

Each stage added a structure of its own (a form capture, frames for the
outermost bodies, a form being resumed) and left the next level to
replay. The event horizon is one rule that holds at every level.

## Terms

- **Branch.** Code that runs in order: the run itself, a body of a
  parallel form (a future), or an item of a mapping form whose items
  overlap. Every branch has a place, and so a key: the run's is the
  empty path (`_c`), a future's is its own step (`x.orders_c`), an
  item's is its pass of the mapping step (`each~3_c`). Branches nest: a
  branch's code may hold a form, whose bodies are branches inside it.
  Each branch is lowered to a verified, stackless, coarse-grained state
  machine (`CompiledBranch`) and emitted as one Wasm function with a
  `br_table` dispatch over its states.
- **Position.** Where a branch is: a state identifier (`pc`) and a path
  from the branch's start, or *ended*, with its value (or deferred error)
  and the set of ancestor deferred-error IDs it raised (`raised`). A
  branch with no recorded position starts at `pc = 0`.
- **Context.** What a branch holds at its `pc`: the values of its
  statically live slots (`live_in[pc] \ params`, excluding immutable
  handles passed from its enclosing parent branch) and the deadlines it
  entered since (`deadlines.len() == block.deadline_depth`).
- **Pair.** A record that holds a branch's position and its context,
  under the branch's key, using record kind `c` everywhere (`_c`,
  `x_c`, `each~3_c`).
- **Horizon.** The pairs of a run's open branches, one position for each.
  Everything a branch recorded before its position is behind the horizon;
  what it recorded after is its **tail**.
- **Open form.** A parallel form that has begun and not ended. Only open
  forms have branch pairs that matter; an ended form is one value in its
  parent's context.

## The model

### A snapshot is a tree of sequential snapshots

A branch is sequential code, and a sequential snapshot is complete: it is
what the sequential restore takes today, at any depth of loops, `let`,
mapping forms run in order, handlers and deadlines. So:

```text
pair(branch) = sequential context at its position
               where the position is inside an open form F:
                 context around F, and each branch of F has its own pair
               or: ended, with its value or failure
```

The tree is not written as one value. Each branch writes its own pair, and
the tree is read back by key: a form's branches are the pairs inside its
step's range (`inside` in the keys crate, kind `c`).

### No pair means "at the start"

Every pair is optional. A branch with no pair runs from its start and
replays its records, exactly as a branch does today. So a missing pair, a
pair refused (another build, malformed) or one that is stale costs that
branch its replay, never the run's correctness, and never the other
branches' restores. The run's pair missing is today's replay from the top.

### A pair changes only when its own branch moves

While a form is open, the code around it does not move: it waits for the
form. So the parent's context around the form is written once, when the
form first stops, and stays good until the form ends. A branch rewrites
only its own pair, when it stops again. Each write is one branch's
context, whatever the number of open branches; today the whole capture is
encoded again each time.

### Order of writes

- A branch's records are written before its pair, so a pair never points
  past what is recorded. A crash between the two leaves the pair behind:
  the records after it are its tail.
- A parent's pair is written before its branches' pairs are used: a
  branch pair with no parent pair at its form is not read.
- Nothing needs the pairs written together. Each is consistent with its
  own branch's records; branches read immutable parent values passed as
  function parameters (never duplicated into child pairs). The one
  mutable shared cell across parent and child branches is a deferred
  error's `raised` flag (for `raise-unread`): each branch pair (`paused`
  and `ended`) carries `"raised": [...]`, the ancestor deferred-error IDs
  that branch raised, joined monotonically (`||`) on restore without
  rewriting the parent pair (`proofs/event-horizon/EventHorizon/Deferred.lean`).

### Order on keys

Comparing two keys answers: is one inside the other, does one come before
the other, or are they on concurrent branches. On one branch the order is
the program's: the program is deterministic, so from a position the next
keys are known.

- **Inside**: the outer's path is a prefix of the inner's, up to a
  separator. The keys crate already gives this as ranges.
- **Before / after**: the paths split at a sequential point. An earlier
  pass comes first under sequential `Loop`/`Each` (`~9` before `~10`,
  compared numerically). Under bounded overlapping `Each`
  (`:parallelism L`), passes in earlier chunks (`p1 / L < p2 / L`) come
  before later chunks, and passes in the same chunk are concurrent.
  Within one group, child steps, direct effect sites (such as a
  deadline's clock read), and pass levels share one unified `seq_rank`,
  with sibling bodies of the same `Parallel` form sharing a single rank
  while separate sequential `Parallel` forms get increasing ranks.
- **Concurrent**: the paths split into sibling bodies of one `Parallel`
  form (equal `seq_rank`), or into items of an overlapping `Each` in the
  same chunk (or any two distinct items when unlimited).

Keys name steps, so their order is not in the key: it comes from the
program's tables (`PassMode` per pass level and unified `seq_rank` per
group). That keeps keys stable across builds, as now (reordering two
futures changes no key), and records good for a replay after an edit.
The keys crate gets `compare(a, b, tables)` and `pair_key` (supporting
`_c`, `step_c`, and `each~i_c`); `proofs/event-horizon/EventHorizon/Keys.lean`
proves the strict partial order, `inside`/`pass` range agreement, chunked
`pmap` laws, sequential `Parallel` form ordering, and `each~i_c`
disjointness.

What the order is used for:

- **Staleness.** A pair is stale when any static `open_groups` entry at
  its `pc` has an outcome recorded in the store (`verifyStacklessCFG_staleness_exact`).
- **The tail.** A record of a branch that is behind its pair is never
  read on a resume; a record that is neither behind a pair nor in a tail
  of an open branch is a broken history.
- **Pruning.** Records behind the horizon on every branch are not needed
  to resume (below).

### Restore (O(1) `br_table` Dispatch)

1. Read the run's pair (`_c`). None, refused, wrong build, or stale:
   start the root `CompiledBranch` at `pc = 0` and replay from the top.
2. Otherwise, validate `pc < blocks.len()` and
   `deadlines.len() == blocks[pc].deadline_depth`, load `live_in[pc]`
   values into Wasm locals, restore `path` and `deadlines`, and jump
   directly via `br_table` to `pc` (O(1), zero range-check descent).
3. Where `pc` is an open `ForkPar` or `ForkEach`, its parent slots
   (including captured values and `EachItems`/`EachResults`) are already
   restored in Wasm locals. For each child branch (static bodies for
   `Parallel`, `0..count` for unlimited `Each`, or `[at..min(at+L, count))`
   for bounded `:parallelism L`):
   - ended (`<child>_c` holds `ended`): union its `raised` deferred-error
     IDs into the runtime, take its value, do not run it;
   - valid non-stale paused pair: invoke the child `CompiledBranch`
     passing parent captures as Wasm parameters; the child jumps O(1)
     via its own `br_table` to its saved `pc` and applies step 3 again;
   - no pair, refused, or stale: run the child `CompiledBranch` from
     `pc = 0`, replaying its durable records.
4. From there the run goes on as any run: each branch replays its tail
   from its records, and calls past the tail are made.

Because `CompiledBranch` is lexically scoped with zero runtime recursion,
`open_groups`, `deadline_depth`, `path_depth`, `err_pc`, and `live_in`
are all static per `pc`, verified by a total compile-time `verify_branch`
before any Wasm is emitted (`proofs/event-horizon/EventHorizon/StacklessCFG.lean`).

### Taking pairs

- **At a suspension.** Each branch that stops writes its durable pair
  `<bp>_c` after its records (record-before-pair): `(build, pc, path,
  deadlines, values, raised)`. A branch that ends writes
  `(build, ended, raised)`. The parent, the first time its form stops,
  writes its own pair at its `ForkPar`/`ForkEach` `pc`.
- **Run ahead in waves (in-memory only until commit).** Wave lookahead
  calls the **exact same `CompiledBranch` Wasm function** in `ahead` mode
  (eliminating double-emission). Wave lookahead pairs stay in memory over
  `durable ∪ tickets` (`WaveStore.wavePairs`) and are never written to
  durable storage until their consumed tickets commit
  (`proofs/event-horizon/EventHorizon/Waves.lean`). Waves exit early as
  soon as `≤ 1` branch has pending calls (or at a bounded ticket cap),
  avoiding unbounded `tickets`/`entered` memory growth (`wave_early_stop_sound`).
- **At a checkpoint.** At an effect call, the plug may ask for the
  running branch's pair without stopping (`Hook::checkpoint() -> bool`).
  Only the running branch's pair changes: the branches around it stay at
  their forms. A crash then replays only what came after.

When to take a pair, beyond a suspension, is the plug's to decide: every
`n` calls, every few seconds, or when a tail passes a size.

### What liveness must guarantee

A pair stands for everything behind it because the live map holds every
value later code can reach. That holds while:

- a past result is reached only through a binding: no form reads a step's
  result by name or walks the run's history;
- an embedder's form takes past values as arguments, never by reading a
  record itself.

A form that needs either must declare what it reads, so the compiler can
count it live. A program that gathers its own history (a loop that adds
every result to a vector) keeps it live: its pair grows with it, as its
replay would. That is the program's state, not a defect, but worth a lint.

### Values shared between pairs

Because each child `CompiledBranch` receives immutable outer values from
its enclosing parent branch as Wasm function parameters, plain parent
values are never duplicated into child pairs.

For deferred errors (`RValue::DeferredError`), which share a mutable
`raised: Cell<bool>` read by `raise-unread`, every deferred error gets a
deterministic `id` (the durability key of the failing future branch):

- The parent pair encodes the error payload once in its `deferred` table
  (`{"id": "...", "error": ..., "raised": bool}`).
- Any child pair holding a copy inside its own locals references it by ID
  (`{"~d": "..."}`, zero payload duplication), resolved top-down into the
  same `Rc<Deferred>`.
- Every branch pair (`paused` and `ended`) carries `"raised": [...]`
  (omitted when empty) listing ancestor deferred-error IDs raised within
  that branch, joined monotonically on restore so `raise-unread` always
  matches replay without rewriting the parent pair.

### Pruning

What a resume needs is the horizon and the tails. Records behind the
horizon are needed only for a replay from the top (a capture refused
after a build changes), an audit or a view of a step's outcome. Dropping
them is the host's choice; the order says which they are. Branch pairs of
an ended form can go once the parent's pair is past the form.

### Builds

Each pair names its build, as a capture does. A new build refuses every
pair, and the run replays from the top: the records are what carry a run
across an edit. Restoring a pair across builds (when the branch's code
did not change) is not part of this design.

## What it replaces

| Today (stages 1 and 2) | Event horizon + Branch state machine (Option 2) |
|---|---|
| One capture under `_c`, encoded whole at each suspension | One pair per open branch under kind `c` (`_c`, `x_c`, `each~i_c`), written when it moves |
| Single-pass `emit.rs` range-check descent + placeholder patching | Coarse-grained stackless `CompiledBranch` IR + total static `verify_branch` + O(1) `br_table` dispatch |
| Double-emission of parallel bodies (`Ids::Noting` / `Ids::Again`) | Single Wasm function per `CompiledBranch`, shared by waves (`mode = ahead`) and ordered runs |
| Form capture (`"form": true`, `Description::forms`, `waiting`, `"again"`) | Parent pair at `ForkPar`/`ForkEach` `pc`; child branch pairs (`paused` or `ended` + `raised`) |
| Runtime `frames`, `kept`, `resuming`, `Bodies` | In-memory `wavePairs` during waves, durable `<bp>_c` across suspensions |
| Outermost form only | Any nesting depth |
| The plug's ad-hoc checks of captures and waiting bodies | Static `open_groups` per `pc` + `compare` on keys |

Kept as they are: the language, lowering, `opt`, `settle`, pure
expression compilation (`pure.rs`), the linker (`link.rs`), the snapshot
codec (extended with `Deferred.id` + `raised`), build pinning, the keys
crate (extended with `pair_key` and `compare`), the test host, the fuzz,
the recovery workflows and the measurements. `tests/restore.rs`' rule, a
restored run gives what a replay gives, is the acceptance test, with the
nested workload and cross-branch `DeferredError` + `raise-unread` cases
added.

## Not in scope

- Captures anywhere but at a durable boundary (`Effect`, `ForkPar`, `ForkEach`).
- Pairs that outlive a build.
- An effect inside a `:keys` default: its sites stay refused (unless explicitly lowered to an `If` branch in `BranchIR`).

## Pre-implementation verification status (Spikes S1–S7)

All semantic proofs live in `proofs/event-horizon/` (zero `sorry`, Lean 4
core axioms only), and pre-implementation Rust measurements are complete:

- **S1 (verified):** Unified `seq_rank` + `PassMode` (`Sequential` / `Concurrent` / `Chunked(limit)`) passed with 0 violations across 1,874 puts and 129,810 key pairs (all 7 recovery workflows, explicit retries/deadlines/chunked `pmap`/nested `par` cases, and 200 randomized fuzz programs), and proved in `EventHorizon/Keys.lean`.
- **S2 (baselined & proved):** Stage-2 nested workload confirmed O(N) replay (10,009 gets at N=5,000; 80,009 at N=40,000); recursive Event Horizon + stackless `br_table` refinement proved in `EventHorizon/Theorems.lean`, `Refinement.lean`, and `StacklessCFG.lean`.
- **S3 (verified & proved):** Live Runtara Lisp test + `EventHorizon/Deferred.lean` proved naive Event Horizon breaks `raise-unread` across branches; fixed with `Deferred.id` + `{"~d": id}` + per-branch `"raised"` union.
- **S4 (proved & baselined):** Wave lookahead pairs stay in memory (`WaveStore.wavePairs`) and promote to durable pairs only after tickets commit (`EventHorizon/Waves.lean`); Stage-2 baseline module sizes are 733 KB plain / 796 KB durable.
- **S5 (measured):** For 100 open `pmap` branches (1 KB shared payload), moving 1 branch writes ~186 B (1 put) vs. Stage 2's 8,390 B (45× less write traffic); optional `Store::get_prefix` / `Store::put_batch` with single-key defaults removes fan-out RTT amplification.
- **S6 (measured):** `Hook::checkpoint()` check costs <0.03% of an effect call (~1–3 ns vs. 8.67 µs/call); checkpointing every 1,000 calls cuts 90k-pass crash recovery from 110,002 gets (347 ms in-memory / ~22 s at 0.2 ms RTT) to 1,002 gets (3.0 ms / ~0.2 s).
- **S7 (root-caused & proved):** Zero handle/scope/plug leak (1.50 MB flat without waves). The 10.69 MB / 19.56 MB growth is 100% `waves_ahead` holding `runtime.tickets` + `runtime.entered` across all 40k waves, plus an O(N²) scan in `rt_ahead_end` / `rt_ticket_settle`. Fixed by a reverse `started_by_ticket` map + early wave exit when `≤ 1` branch has pending calls (`wave_early_stop_sound`).

## Resolved design decisions

- **Mapping item pair keys (`each~3_c`):** Confirmed. `inside("each")` and `pass("each", 3)` both include `each~3_c`, `own_records("each")` does not, and `each~3_c` is disjoint from all sibling pairs, effects, and outcomes (`each_item_pair_laws`). Requires a small verified `pair_key` helper in `runtara-durable-keys/src/places.rs`.
- **Single pair kind `c`:** Confirmed for both `_c` and branch pairs (`x_c`, `each~3_c`).
- **Parent pair begun-bodies set:** Not needed. `Parallel` bodies are static, unlimited `Each` has `count` in `EachItems`, and bounded `:parallelism L` has active chunk `[at..min(at+L, count))` from `EachResults` length `at`.

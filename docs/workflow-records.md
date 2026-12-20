# Workflow records: a workflow's runs as its store

A workflow is already a store. Each run label names a record, and the run's state
(what its `SetState` steps write) is the record's data. A lead, an order, a keyword's
sync cursor and a ticket are each one label of one workflow. A new run of the label is
a new event in the record's life, and the label's latest run holds the record as it
stands now.

Runtara gains no new concept for this. What it gained are the things that make the
pattern safe and usable:

- **reading** a workflow's records, from people and AI tools and from workflows;
- **one run per label at a time**, so a read and the write after it cannot interleave
  with another run's;
- **state carried forward** from a label's latest run to its next;
- **retention** that keeps each label's latest run;
- **removing** a record, without stopping the runs that made it.

The design took a while to settle, and the choices below are the result. The earlier
designs live in git history: SQL over runs through DataFusion, then a separate
"entity workflow" concept. The committed migrations of this work still name that
earlier brief, `docs/workflows-as-sql-poc.md`.

## What a workflow declares

Four settings on the workflow's own graph (DSL 3.9.0). Each is ignored on a nested
graph, with warning W084, and the engine reads each from the definition it approved,
as it reads `executionTimeoutSeconds`.

| Setting | Values | What it does |
| --- | --- | --- |
| `labelConcurrency` | `allow` (default), `queue`, `refuse`, `once` | What a start does when its run label is held by another run of the workflow. A run holds its label from its start until it ends, suspended time included. `queue` waits, in the order started; `refuse` is turned away; `once` is turned away too after a run with the label has completed (a failed or cancelled one does not use it up). |
| `labelRequired` | `true` / `false` | Refuse a start without a run label. |
| `carryStateForward` | `true` / `false` | Start each run with its label's latest state: copied at admission or, for a run waiting for its label, when it is let in. |
| `keepLatestPerLabel` | `true` / `false` | Keep each label's latest run past the retention that deletes finished runs, until a newer run of the label takes its place. |

A typical record workflow sets `labelConcurrency: queue` and `carryStateForward: true`.
Each run then reads the record with `GetState`, changes it with `SetState`, and the
next run of the label starts from what this one left. Events for one record apply in
order, and none is lost across a wait.

Labels are not unique, and that is deliberate. Many runs per label is the normal case:
recurring syncs, new events on one record, retries. Two at once is what
`queue`/`refuse` solve; the same event twice is what the trigger's idempotency key
solves; exactly once is what `once` solves.

## Reading records

### The query

A query over one workflow's runs (`runtara_environment::run_query::RunQuery`). It takes
no SQL.

- **`latestPerLabel`:** one row per label, its latest run (the current records); off,
  every run (history).
- **`condition`:** the object model's shape, `{op, arguments}`, with `AND`, `OR`,
  `NOT`, `EQ`, `NE`, `GT`, `GTE`, `LT`, `LTE`, `IN`, `NOT_IN`, `CONTAINS`,
  `STARTS_WITH`, `ENDS_WITH`, `IS_DEFINED`, `IS_EMPTY` and `IS_NOT_EMPTY`.
- **Paths:**
  - run columns: `runId`, `label`, `status`, `version`, `createdAt`, `startedAt`,
    `finishedAt`, `updatedAt`;
  - state, as deep as 16 segments: `state.customer.country`, `state.items.0.sku`;
  - in a condition, `state.items[*].sku` holds if any element matches.
- **`unnest`:** an array in state becomes one row per element, read as `item.<field>`.
- **`select`, `groupBy`, `aggregates`:** `count`, `count_distinct`, `min`, `max`,
  `sum`, `avg`.
- **`orderBy`, `limit` (at most 1,000), `offset`, `count`.**

Comparisons compare values of the operand's JSON type only, so a string `"12"` never
equals a number 12, and a missing field matches nothing but `IS_DEFINED false` and
`IS_EMPTY`.

### Where it is asked

| Who | How |
| --- | --- |
| People, scripts | `POST /api/runtime/runs/query` (`{workflow: id or slug, query}`), `GET /api/runtime/runs/state` (workflows and their state schemas) |
| AI tools | MCP `query_runs` and `describe_run_state` |
| Workflows | the `control` agent: `get-latest-run` (`{workflow, label}` → `found` and the run, with its state), `query-workflow-runs` (the whole query; rows as objects) |

People and AI tools need `InvocationHistoryRead`, as listing executions does. A
workflow needs none: a run carries no user whose permissions could be checked (a run
holds its tenant's authority, `docs/run-permissions.md`), and it reads any workflow of
its own tenant, read-only. The two `control` capabilities run only as a step
of a workflow run (`runtime:requires-run`): called any other way, such as from
`test_capability`, they answer `CONTROL_REQUIRES_INSTANCE`, so permission to run
workflows is not a way around `InvocationHistoryRead`. A step's cross-workflow read is
logged with the run that made it.

### Where a run's label comes from

A label is fixed when the run is created, by whoever starts it, and a run never changes
it: admission, carrying state forward and the record all depend on it before the first
step runs.

| Starter | Label |
| --- | --- |
| The execute API (`/workflows/…/execute`, `/events/http-sync/…`), MCP (`execute_workflow`, `execute_workflow_wait`, `execute_workflow_sync`) | `runLabel`, from a caller who authenticated |
| A workflow's step (`control:start`) | `runLabel`, mapped from the workflow's data |
| A webhook (`/events/http/…`), cron, other triggers | none: a public endpoint refuses `runLabel` with 400 |

A webhook takes no label because anyone may send to it, and a label names a record: a
sender who chose one could use up a key (`once`), hold it (`refuse`), queue behind it, or
replace its data. A webhook that feeds records starts a small workflow instead, which checks
what it received (the signature, that the order exists) and starts the record workflow
with `control:start` and a label derived from what it checked. The workflow starting it has
no label, so it appears in history, not as a record. A workflow with `labelRequired`
cannot be started by a trigger directly; its deliveries are skipped.

### Seeing what a run waits for, or why it did not start

- A run waiting for its label reads `executionPhase: "waiting_for_label"`, with
  `waitingFor: {label, holder, ahead}`, in an execution's detail and in lists.
- A start refused for its label reads `failed` with termination type `label_refused`,
  and an error naming the run that holds the label. `POST /api/runtime/workflows/{id}/execute`
  queues the start and reports the refusal on the execution (`label_refused`); a missing
  required label (`labelRequired`) is rejected with 400 at admission once the version is
  compiled; a trigger delivery is skipped.

## Removing records

A record is removed by its label: `POST /api/runtime/runs/remove`
(`{workflow, labels, purge}`, 1 to 1,000 labels, `InvocationHistoryDelete`), or the MCP
tool `remove_records`.

- **At once:** the record is gone from `latestPerLabel`, `get-latest-run` and the
  label's history.
- **Runs are not touched.** Runs of the label already started, running, suspended or
  waiting for it, run to their end. They belong to the removed record, which nobody
  else reads any more: each still waits its turn and carries what the run before it
  left, and what they write is not seen. The answer counts them, per label, as
  `draining`.
- **Never refused, never waits** for the label's runs, so a record that is busy all
  the time can still be removed.
- **The next run begins a new record**, with nothing carried. With `queue` it waits
  for the removed record's runs, as for any run of the label, so what a removed
  record's last run does (a call to another system, say) comes before what the new
  record's first run does.
- **A `once` label can be used again.**
- **`purge`** deletes the removed record's runs as each ends, instead of keeping them
  until retention. Without it they are kept and pruned as any run is.

A label that was never used can be removed too; whatever started before the removal
stays out of what starts after it.

Removing a record runs nothing. The workflow is not called with a "removed" event, and
nothing outside runtara changes: removal is runtara forgetting the record, not the
thing it describes going away. See [Forgetting is not deleting](#forgetting-is-not-deleting).

## Designing a record workflow

The settings above make a workflow able to hold records. This section is the convention
for writing one: what a run is given, how it applies it, and how a record ends. Runtara
does not enforce it beyond the input schema; it is what keeps record workflows safe
under the deliveries they actually get.

### What a run is given

```
label: ORD-1                                  the run label: which record
input: { event: "updated",                    what happened, or what to do
         data: { description: "new desc" },   what this event knows
         occurredAt: "2026-11-30T10:00:00Z" } optional: when the source changed it
state: the record as runtara knows it         carried from the label's latest run
```

- **The label is not in the input.** It is fixed when the run is created and decides
  queueing, the carried state and the record itself. A copy in the input could
  disagree with it, and only the run label counts.
- **`event` is a closed set,** declared as an enum in the workflow's input schema, so an
  event the workflow does not know is refused at admission rather than handled by
  accident. The workflow branches on it once, at the top.
- **`data` is what the event knows,** not necessarily the whole entity. A source's
  webhook often carries only what changed, or only an id, and fetching the whole entity
  on every event costs calls and rate limit.

### Facts and commands

An event is either a fact or a command, and its name says which.

- **Facts, past tense:** `created`, `updated`, `deleted`. Something happened in the
  source. The workflow updates what it knows, and perhaps systems downstream. It does
  not call the source back to do what the source already did.
- **Commands, imperative:** `delete`, `resync`. Something we want done. The workflow
  acts on the source with its integration steps, and either ends the record itself or
  waits for the source's fact (`deleted`) to arrive as the next event.

The same record workflow handles both, so what "deleted" means for this entity, and the
clean-up it needs, is written in one place.

### Applying partial data

`data` is merged into state; it does not replace it. The rules that make a partial
event safe:

- **Absent is not null.** A field absent from `data` is unknown: keep what state holds.
  A field present as `null` was cleared in the source. Merge field by field, so an
  event never erases fields it did not mention.
- **Set values, never relative changes.** `{stock: 7}`, not `{stockDelta: -1}`. Setting
  a value twice changes nothing, so a delivery repeated is harmless. A relative change
  needs exactly-once delivery, which webhooks do not give.
- **Order per field, not per record.** Deliveries arrive late and out of order. Dropping
  every event older than the record's last one would drop an older event that changed a
  different field, and lose it. Where order matters, keep the source's time per field
  in state (`{description: {value, at}}`) and overwrite a field only with something
  newer. Where it does not, the record's queue is enough; it orders runs by when they
  were started, which is when the router saw the delivery, not when the source made the
  change.
- **Fetch when it is needed.** When an event cannot be applied safely (it lacks a field
  the workflow needs, it is older than what state holds, the workflow sees a gap),
  fetch the entity from the source once, there. `resync` is the same fetch, asked for.

### The router

A webhook cannot start a record's run: a public endpoint takes no label (see
[Where a run's label comes from](#where-a-runs-label-comes-from)). A small workflow, the
router, receives the delivery, checks it, and starts the record workflow with
`control:start`. It is where the source's topics become this convention:

```
source topic products/update  →  label PROD-123, { event: "updated", data: {...} }
source topic products/delete  →  label PROD-123, { event: "deleted", data: {}   }
```

The record workflow then never sees a source's webhook format, and one record workflow
can be fed by more than one source through more than one router. A reconciliation (a
scheduled run that compares the source with the records) is a router too: for each
record it finds stale or gone, it starts the record workflow with that label and an
event, and the record workflow decides what follows.

### Forgetting is not deleting

Removing a record makes runtara forget it. Deleting the thing the record describes is
the workflow's business, done with its own steps. They are told apart by who asks and
with what:

| Intent | How | The source | History |
| --- | --- | --- | --- |
| Forget it; learn it again from its next event | `remove_records`, from the API, MCP or the console | untouched | kept, pruned by retention |
| Forget it entirely (privacy, test data) | `remove_records` with `purge` | untouched | deleted as its runs end |
| It was deleted in the source | the router starts a run with `{event: "deleted"}`; the workflow cleans up downstream, then ends the record | already gone | kept |
| We want it deleted | start a run with `{event: "delete"}`; the workflow deletes it in the source, then ends the record | deleted by the workflow's step | kept |
| Stop acting on it, and do not learn it again | do not remove it: a run writes `{ignored: true}` to its state, and later runs see it and skip | untouched | kept |

The last row is the one to watch. Removal frees the label, so the next delivery for it
begins a new record. "Never touch this again" is a fact that has to be kept, so it stays
a record.

A run cannot yet end its own record; until it can, "ends the record" in the table is a
call to `remove_records` from outside the run. See [Open](#open).

## How it works

### Each label's latest run: `run_keys`

`run_keys` holds one row per tenant, workflow and label: the latest run, a copy of its
state, and its status and times. It is kept by triggers, on a run's image binding, its
state writes, its label and its status. "Latest" is the run whose state was written
last, then the newest. A label's row outlives the run's own rows when they are pruned.

`latestPerLabel` queries read `run_keys` alone, and a GIN index on its state serves
equality on any path, nested or in arrays.

### Queries

The engine answers in Postgres, where the runs are (`Engine::query_runs`, wire
operation `QueryRuns`). The statement is the module's own:

- **Bound inputs.** Every path and value is a bound parameter.
- **Index use.** Equality (`EQ`, `IN`, or `CONTAINS` of a non-string) also tests
  containment, `state @> {…}`, so the GIN index finds candidates.
- **Type guards.** Comparisons cast under `CASE`, because Postgres does not promise
  to evaluate `AND` left to right.
- **Bounds.** Each query runs under a 30-second `statement_timeout`. Rows are read as a
  stream and stop at 8 MB (`hasMore` says there is more); a single row over 8 MB is
  refused rather than returned, so a large record is read by selecting fewer fields.
- **Limits on the query itself** (each refused with 400 past it):

  | What | Most |
  | --- | --- |
  | Rows a page (`limit`) / offset | 1,000 (default 100) / 100,000 |
  | Operators in a condition / nesting depth | 256 / 16 |
  | Path segments / bytes a segment | 16 / 256 |
  | Values in one `IN` or `NOT_IN` / across a query | 1,000 / 4,000 |
  | `select` / `groupBy` / aggregates / `orderBy` | 64 / 16 / 32 / 8 |

  A selected path or output name may appear once, and an aggregate's `as` must be a
  plain name. An `IN` of up to 32 values also uses the GIN index (one containment test
  each); a longer one is answered without it.
- **Errors.** The API answers 400 for an invalid query, 404 for an unknown workflow,
  429 when busy, 504 past the time limit, 503 when the engine cannot be reached, and 500
  with a fixed message otherwise: the cause is logged, never returned. A step gets the
  same as `CONTROL_INVALID`, `CONTROL_CAPACITY_RATE_LIMITED`, `CONTROL_TIMEOUT` and
  `CONTROL_UNAVAILABLE`.

Queries take turns, so they cannot crowd out the engine's own work on the same
database. By default one per tenant and two in all, with a wait of up to 10 s before a
query is refused as busy (429 from the API; `CONTROL_CAPACITY_RATE_LIMITED`, which is
retryable, from a step). The settings are `RUNTARA_RUN_QUERY_PER_TENANT`,
`RUNTARA_RUN_QUERY_TOTAL` and `RUNTARA_RUN_QUERY_WAIT_MS`. A step's `get-latest-run` is
a lookup by key and takes no turn.

### Labels held one run at a time

The engine passes the workflow's settings to Environment's start as reserved markers,
as it passes `single_instance`. `claim_initial` decides, after it inserts the run and
before it binds the image, under an advisory lock per tenant, workflow and label
(`runtara_label_lock`):

- The **holder** is a run of the workflow with the label that is pending, running or
  suspended, found by the run's own label (`instances.run_label`).
- **`refuse` and `once`** roll the start back, so nothing is left behind. `once` also
  looks at `run_keys`, so it holds after runs are pruned.
- **`queue`** stores the launch as `waiting`: a launch state that holds no slot (it
  releases its admission reservation, like a suspended run) and has no deadline.
- **A descendant** that would wait for any ancestor's label is refused instead.

When a labelled run ends, the trigger `label_released` takes the same lock and queues
the oldest waiting run if no other run holds the label. Both sides take the lock, so a
start that decides to wait and a holder that ends at that moment cannot miss each
other. When nobody waits (the usual case) the trigger stops as soon as it holds the
lock, using a partial index of waiting launches. A run cancelled while it waits leaves
the queue.

### State carried forward

`carryStateForward` copies the label's latest state (from `run_keys`) into the new
run's state:

- at admission, for a run that starts at once;
- in `label_released`, for a run let in from the queue, so it sees what its
  predecessor ended with.

`GetState` reads it; `SetState` merges onto it.

### Generations

A removal starts the label's next generation (`run_label_generations`; a label never
removed is in generation 0). A run joins its label's current generation when it is
bound to its image (`instance_images.label_generation`) and keeps it to its end.

- **One `run_keys` row per generation.** The key is tenant, workflow, label and
  generation. A run offers itself, and carries state from, its own generation's row
  only.
- **A removal marks** the current row (`removed_at`) and moves the label on, under the
  label's lock. Binding a run takes the same lock, shared, so binds do not wait for
  each other and a removal is wholly before or after each one. A run of a removed
  generation that writes its row first after the removal writes it marked.
- **Readers read rows not marked**: `latestPerLabel`, `get-latest-run`, `once` and
  retention. History reads the runs of each label's current generation.
- **The cleanup worker** deletes a marked row once none of its generation's runs is
  pending, running or suspended, and, for a removal with `purge`, the removed
  generations' runs as each ends.

### Retention

The engine records `keepLatestPerLabel` per workflow with each start
(`workflow_retention`), writing only when it changes. When the cleanup worker reads a
page of finished runs past retention, it leaves out any run that is its label's latest
(`run_keys`) in a workflow that keeps it.

### Tenancy

- **Row-level security.** Every table here has the standard tenant policy, and every
  path runs in its tenant's scope.
- **The split roles.** The API resolves the workflow by id or slug from the server
  database, which its role reads, and asks the engine; the engine checks the caller
  it was handed. A workflow's control calls are tenant-scoped by the run's authority.
  So a run of one tenant naming another tenant's workflow finds none.

## Measured

Postgres 16 in Docker on a 16-core Mac; harnesses in
`crates/runtara-environment/examples/`.

**Queries at 1M runs** (800k labels, order-shaped nested state; `run_query_scale.rs`;
median of five; every listing also counted all matches):

| Query | Time |
| --- | ---: |
| One label (latest run, or its history) | 1.6–2.1 ms |
| Equality on nested paths, or inside arrays (GIN) | 17–190 ms |
| Ranges, `CONTAINS`, `STARTS_WITH`, missing fields | 0.33–0.81 s |
| Group by, unnest top-10 SKUs, page 101 | 0.5–0.87 s |

At 100k runs the scans and groups take 30–130 ms. A path that gets hot can be given
an expression index without changing the API.

**What `run_keys` costs the write path** (8,000 runs, 16 workers, five state writes
each through the store's `apply_state`; `run_keys_write_cost.rs`):

- With 300-byte state, throughput moved by less than the noise and each step took
  0.1–0.5 ms longer.
- With 16 KB incompressible state, throughput fell by about a fifth, each state write
  took about 1 ms longer, WAL grew by half, and the state is stored twice.
- The cost is the copy of the state, not the trigger.

**Queries against the engine's own work** (8 workers running runs nonstop, query
clients looping the heaviest 1M-run queries, one 32-connection pool;
`run_query_load.rs`):

| Query clients | Limit | Engine runs/s | State write p99 |
| ---: | --- | ---: | ---: |
| 0 | — | 343–378 | 7–8 ms |
| 20 | none | 56 | 208 ms |
| 20 | 4 at once | 264 | 12 ms |
| 20 | 2 at once | 322 | 9.3 ms |

The default (two at once) leaves the engine 93–95% of its throughput and its normal
p99. Every client here read one tenant's data, which stayed cached; many large tenants
would also compete for cache and disk.

**What labels cost** (8,000 labelled runs, 16 workers; `label_release_cost.rs`):

- `label_released` adds 0.3–0.6 ms (p50) to a labelled run's end.
- `queue` adds 0.5–1 ms to a start.
- Throughput is within the noise.

**What removing records costs** (8,000 labelled runs, 16 workers; `record_removal_cost.rs`;
medians of five rounds, the order of the cases turned each round, since the first case of
a round runs on a quieter server). Generations were measured against a cheaper design, a
tombstone that deletes the label's row and has runs created before it never write it again,
which leaves a run waiting from before the removal to start with nothing:

| Path | Removals | Runs/s, generations | Runs/s, tombstone | Removal p50 / p99 |
| --- | --- | ---: | ---: | ---: |
| Write (register, five state writes) | none (baseline 481) | 482 | 507 | — |
| Write | one every 2 ms | 376 | 380 | 2.3 / 16 ms |
| Admission (`queue`, carried state) | none (baseline 944) | 1,000 | 999 | — |
| Admission | one every 2 ms | 768 | 816 | 2.4 / 9 ms |

- With no removal, either costs nothing measurable: the runs/s of the same case varied by
  more between rounds (380 to 564 for the baseline) than between designs.
- Removals made nonstop (about 500 a second) cost both designs alike, so the one that keeps
  waiting runs correct is the one used.

**Metrics.** Turns are measured: `runtara.run_query.running`, `.waiting`,
`.refused`, `.wait.duration` (by `outcome`) and `.limit` (by `scope`), with
`tenant_id` when `RUNTARA_METRICS_TENANT_LABEL` is on. They are there to tune the
limits per deployment.

## Tested

**Exactness:** 108 queries over runs with nested, mixed-type and missing state answer
as the same query computed independently in Rust (`tests/run_query_test.rs`).

**Labels, carry-forward and retention** (`tests/label_concurrency_test.rs`,
`tests/db_cleanup_worker_test.rs`):

- all four modes;
- a suspended holder;
- cancelling while waiting;
- `once` against completed, failed and pruned runs;
- a child of the holder;
- holders whose launches carry no label;
- carry-forward at admission and at promotion;
- retention keeping each label's latest, then letting it go;
- races: four concurrent starts admit one, and a start racing its holder's end never
  waits on a gone holder.

**Removing records** (`tests/record_removal_test.rs`, `tests/db_cleanup_worker_test.rs`):

- a running holder whose state writes after the removal do not bring the record back;
- runs waiting from before a removal finishing the removed record, unseen, before a run
  started after it begins a new one, with nothing carried;
- a removal freeing a `once` label;
- what a removal takes: one workflow, 1 to 1,000 valid labels, each once;
- starts and removals racing on one label leaving one current record;
- the cleanup worker deleting a removed record's row after its last run, and with `purge`
  its runs as each ends;
- end to end (`e2e/test_served_tenants.sh` section 12e): removed while its holder runs,
  the holder running on, the next run beginning a new record, and the second tenant's
  removal answering 404.

**Row-level security:** a query reads its own scope's tenant only.

**End to end** (`e2e/test_served_tenants.sh` section 12), with the server as a plain
database role and again with API and engine as separate processes (`TWO_ROLES`):

- carry-forward over two runs of one label, read back by slug;
- a queued start waiting for a suspended holder, and naming it;
- a refused start (`label_refused`);
- a workflow's steps reading another workflow's records;
- the second tenant reading none of the primary's records: 404 by slug and by id,
  and its run naming the primary's workflow finds none.

**Validation WASM:** the console's validator accepts the four settings, warns W084 on
a nested graph, and refuses an unknown value.

**AI tools over MCP.** Claude Code and Codex, each in a fresh session with only this
server's MCP tools, answered nine questions about three seeded workflows (1,600 leads,
12 search keywords, 300 support tickets; 2,900 runs), one question a session:

| Client | Correct | Tool calls | Tool errors |
| --- | --- | --- | --- |
| Claude Code | 8 of 9 | 29 | 0 |
| Codex | 8 of 9 | 19 | 0 |

- **What they had to find on their own:** that a label is the record and its latest run
  the current one (`latestPerLabel`), nested and array paths (`state.tags[*]`), grouping
  with aggregates, and a label's history across versions.
- **Every query was valid.** Each began with `describe_run_state`, then one to five
  `query_runs`.
- **The miss was the question, not the query.** "Which urgent tickets with a breached
  SLA are still open?": the tickets' state has no open or closed field. Both counted a
  ticket as open while its latest run is pending, running or suspended (4 tickets), and
  both pointed out the one ticket whose latest run failed, which the answer key counted
  as open (5). A state field for the ticket's own status would have settled it.

## Why this way

- **No SQL.**
  - **What SQL showed:** a SQL layer over runs (DataFusion, planned on the API's side)
    worked, and AI tools wrote correct SQL for it: Claude and Grok, 9/9 each.
  - **Its cost:** SQL is a promise of a database (writes, joins, a dialect) runtara
    does not mean to make. It needed translating runs into tables, it added a large
    engine, and it opened spill files on the API host.
  - **The choice:** records are read through one structured query that workflows, the
    API and MCP share. SQL can still be built over it later, if it is needed.
- **No entity concept.** A separate "entity workflow" mixed keyed data and execution in
  one idea, and each real use case pulled the halves apart. A workflow, its run labels
  and its run state already are the pattern.
- **Settings on the definition.** What makes a workflow runnable is what the engine
  approved, so the engine reads these settings from the definition it approved.
  Nothing is taken on the API's word.
- **A suspended run holds its label.** A write lost across a wait is the case worth
  preventing. Restate's virtual objects keep their key through an await for the same
  reason.

## Open

- **The console** (runtara-frontend):
  - show `waitingFor` and `label_refused`;
  - edit the four settings;
  - list a workflow's records, and remove them.
- **A run ending its own record.** Decided, not built: a `control` capability,
  `retire-record`, that takes no target. The engine reads the calling run's tenant,
  workflow and label from the run's own row, and refuses a run without a label. It
  does not purge: erasing history stays with a caller who holds
  `InvocationHistoryDelete`. A run may not remove another record, of its own workflow
  or another's: a run's control calls are not held to its starter's permissions, and
  most record runs are started by a webhook, which has no starter to hold them to.
  Ending other records is done by starting their workflow with an event (see
  [The router](#the-router)), which leaves the decision to the workflow that owns them.
  If a case comes up that this cannot express, the next step is a grant of what a
  workflow may remove, made when it is deployed, not a broader capability.

  It removes the record of the caller's own generation, and only if that is still the
  current one. A step replayed after a new record began, or a run of a record already
  removed, then answers `already-removed` and changes nothing; it never removes the
  record that came after. The path, as `get-latest-run`'s:
  - `runtara-agent-control`: the capability, `runtime:requires-run`, no input;
  - `runtara-workflow-api`: `POST /v1/runs/retire`, a mutation (`is_mutation`), so it
    needs the step's operation;
  - `api/services/control.rs`: authorized for the caller only, applied under a control
    receipt like the lifecycle commands;
  - `runtara-environment`: a SQL function that takes the label's lock, compares the
    caller's `label_generation` with the current one, and marks the record as
    `runtara_remove_run_label` does;
  - tests: retire by the holder, by a waiting run of a removed record, a replay after
    a new record began, a run without a label; and an e2e part next to 12e.
- **`invocation_history:delete`** is a new permission (Owner, Admin and Member;
  not Viewer). The user-management contract and its admin UI need the same row.
- **User documentation** of the pattern.
- **`_run_label`.** A run cannot name its own label, so a lookup of its own record
  needs the label passed in as input. A `_run_label` runtime variable would remove
  that. With `carryStateForward`, the common case does not need it.
- **Cross-workflow reads.** Any run may read any workflow of its tenant, where the
  control agent used to read only the calling run and its children. Deliberate: only
  from a run, under `InvocationHistoryRead`, and logged. Worth a reviewer's look.
- **Large states** are copied into `run_keys`. If that cost matters, mark each label's
  latest run on `instance_state` and index only those rows. That costs a join per label
  in scans, which needs its own measurement.
- **Paging** uses `offset`, so deep pages get slower (page 101 at 1M runs took 0.5 s).
  A cursor would keep them flat.
- **Many large tenants** have not been measured together.
- **Migrations.** The `run_keys` and `label_concurrency` migrations fill in rows for
  runs already there. That is harmless on the fresh databases this ships to, and would
  need batching before an upgrade of a large one.

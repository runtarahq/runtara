# Run permissions

Status: design note. Nothing here is implemented yet. It answers the
question an AI agent raises: what may a run reach, and how can a run be
given less than its whole tenant?

## What a run may do today

A run carries its tenant, its instance and its launch (`binding.rs`), and
nothing narrower. There is no user, no role and no API-key scope on it.
`started_by_user` is display metadata only, and it is empty for runs started
by a schedule, a webhook or another run.

From inside a run, through the control service (`api/services/control.rs`):

- **start:** any approved workflow of the tenant (`decide`: `(Start, _) =>
  Ok`), within lineage depth 16, the control share of the concurrency limit,
  the child's input schema, and its run label.
- **send-signal:** a child, an ancestor, or any request of the tenant that
  opted in with an `action.key`.
- **cancel, pause, resume:** direct children only.
- **Reads:** `get`, `get-state`, `query` and `list-pending-signals` reach the
  run and its direct children. `query-workflow-runs`, `get-latest-run` and
  `list-workflows` reach any workflow of the tenant, read-only.
- **Connections:** a run may use any connection of its tenant that a step
  names.

The checks the API makes of a caller (`WorkflowExecute`,
`InvocationHistoryRead`, restricted and read-only API keys, a member's role)
are never made for a run: once a run exists, it acts with its tenant's
authority. A child never holds more than its parent, but only because every
run of a tenant holds the same authority. Nothing narrows it.

This is why an AI agent's tool scope (`docs/ai-agent-workflow.md`) is
curation, not a boundary. A workflow the agent starts may itself start any
workflow of the tenant, and the model's instructions, or text injected into
what a tool reads, decide what the agent asks for.

## What is wanted

A run that can be given less, with everything it starts getting no more:

- "This support agent may start the workflows tagged `ai-tool` under
  `support`, and nothing else, at any depth."
- "This run may use the `zendesk` and `orders-db` connections only."
- "This run may read, but start, signal and cancel nothing."

## Design

### A run's permission set

A run is started with a permission set, stored with the run:

```json
{
  "start":       {"allow": {"spaces": [], "tags": [], "ids": []}, "deny": {...}},
  "signal":      "lineage" | "none",
  "control":     "children" | "none",
  "connections": {"allow": ["<connection id>"]} | "any",
  "reads":       "tenant" | "lineage"
}
```

- **`start`** is a scope rule, the one `control/list-workflows` already
  evaluates (`workers/execution_engine/workflow_tools.rs`). Absent means the
  whole tenant, which is today's behaviour.
- **`signal`** and **`control`** narrow `send-signal` and
  `cancel`/`pause`/`resume`. `lineage` and `children` are what holds today.
- **`connections`** narrows which of the tenant's connections a step may
  use. It is checked where a connection is resolved for a run (the
  connection resolver host), before seal attaches anything.
- **`reads`** narrows the tenant-wide reads to the run's own lineage.

The default for every field is today's behaviour. A run with no permission
set behaves exactly as now, so nothing changes until a caller narrows.

### Who sets it

- **A child** gets the intersection of its parent's set and the narrowing
  its start asks for: `control/start` and a published agent's child run
  take an optional `permissions`. A child can never widen what its parent
  holds. The intersection is computed by the engine, never taken from the
  guest.
- **A trigger** (schedule, webhook, intake) may carry a set, kept with the
  trigger. Its default is the whole tenant.
- **An API or MCP caller** may pass one when it starts a run. It may only
  narrow what the caller itself may do (`WorkflowExecute` and its key's
  scope).

### Where it is enforced

In the engine, which takes nothing on a guest's word:

| Operation | Check |
| --- | --- |
| `start_child` (`control/start`, published-agent child runs) | The target is in `start`; the child's set is the intersection. |
| `send_signal` | `signal` allows the target. |
| `cancel`, `pause`, `resume` | `control` allows them. |
| `runs_query`, `runs_latest`, `list_workflows` | `reads` allows the target workflow. |
| Resolving a connection for a step | `connections` allows it. |

A refusal is `CONTROL_DENIED`, or a connection error for connections. Every
refusal is audited like the other control refusals.

### Storage

Store the set on the run's row in the runtime database. Child requests carry
it in their admission (`execution_requests.trigger_event`), as
`executionTimeoutMs` already rides there, and it is copied onto the instance
at launch. A new column on the instances table needs a forward migration;
the request side needs none.

### Approvals

`engine/approvals.rs` decides which definition of a version may run, not who
may run it. Today, any `WorkflowExecute` caller who queues a version
approves it, and from then on any run of the tenant may start it. A
permission set does not change approvals, but it does change their reach: a
run may start an approved version only if its `start` admits it. An agent
that writes workflows (`docs/improved-ai.md`, "an agent that builds and
tests workflows") should run with a `start` that excludes what it writes,
so that a version it got approved is not one it can run.

## Open questions

- **Signals.** Should an opted-in `action.key` request stay reachable from
  any run of the tenant, or also need the run's `signal` to allow it?
  Proposal: it needs `signal` to allow `lineage` or an explicit list of
  action keys.
- **Narrowing connections for published agents.** Should a published
  workflow agent declare the connections it needs, so a caller can narrow
  its child to them by default?
- **Showing it.** The run view should show a run's permission set and each
  refusal.

## Order of work

1. Store and carry the set, with the default meaning today. Nothing is
   enforced yet.
2. Enforce `start` in `start_child`, including the intersection for
   children. This is what bounds an AI agent at any depth.
3. Enforce `connections` in the connection resolver.
4. Enforce `signal`, `control` and `reads`.
5. Let triggers and API callers set it, and let the AI agent template pass
   its `scope` as its children's `start`.

Each step is its own change, with engine tests at `start_child` and
`e2e/test_served_tenants.sh` (row-level security as a plain role).

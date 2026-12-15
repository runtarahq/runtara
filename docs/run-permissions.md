# Run permissions

Status: implemented in the engine, runtime, API/MCP/trigger callers,
`docs/examples/ai-agent.rt`, run detail API, and console UI
(`runtara-dsl::run_permissions`, migration `063_instance_permissions.sql`,
`LaunchSlot` guards in `api_launches.rs`, control enforcement in
`control.rs` / `control_start.rs` / `workflow_tools.rs`, automatic
`ApiKeyScope::Restricted` ceilings, `WorkflowInstanceDto.permissions`, and
the run detail / step summary views in `runtara-frontend`).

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
- **Connections:** a run may use any connection of its tenant across every
  connection-bearing workflow API endpoint (`describe_connection`, `http`,
  `http_streamed`, `sql`, `presign`), and may make unauthenticated public
  HTTP requests (`OutboundDestination::Public`) to any non-private host.
- **Standalone launches:** an agent test call or REPL evaluation
  (`ApiLaunches::begin_test`) runs with the tenant's full connection and
  egress authority too.

The checks the API makes of a caller (`WorkflowExecute`,
`InvocationHistoryRead`, `ApiKeyScope::Restricted`, a member's role)
are never carried onto a run: once a run exists, it acts with its tenant's
authority. A child never holds more than its parent, but only because every
run of a tenant holds the same authority. Nothing narrows it.

This is why an AI agent's tool scope (`docs/ai-agent-workflow.md`) is
curation, not a boundary. A workflow the agent starts may itself start any
workflow of the tenant, use any connection of the tenant, or exfiltrate
data over unauthenticated public HTTP — and the model's instructions, or
text injected into what a tool reads, decide what the agent asks for.

## What is wanted

A run that can be given less, with everything it starts getting no more:

- "This support agent may start the workflows tagged `ai-tool` under
  `support`, and nothing else, at any depth."
- "This run may use connections in the `support` space (never anything
  tagged `billing`), and make no unauthenticated public HTTP requests."
- "This workflow may only touch the connections statically declared in its
  own definition."
- "This run may read its own lineage, and start, signal and cancel nothing."

## Design

### A run's permission set

A run is started with a permission set, stored with the run:

```json
{
  "start":       "any" | {"allow": {"spaces": [], "tags": [], "ids": []}, "deny": {...}},
  "signal":      "any" | "lineage" | {"lineage": true, "actionKeys": ["..."]} | "none",
  "control":     "children" | "none",
  "connections": "any" | "declared" | {"allow": {"spaces": [], "tags": [], "ids": []}, "deny": {...}},
  "publicHttp":  "any" | "none" | {"allowHosts": ["api.example.com"]},
  "reads":       "tenant" | "lineage"
}
```

- **`start`** is a scope rule, the same `ToolScope` shape
  `control/list-workflows` already evaluates
  (`workers/execution_engine/workflow_tools.rs`). `"any"` (or absent) means
  the whole tenant, which is today's behaviour.
- **`signal`** narrows `send-signal` (`api/services/control.rs::decide`):
  - `"any"` is today's behaviour: lineage (children and ancestors) plus any
    request in the tenant that opted in with `action.key`.
  - `"lineage"` allows children and ancestors only, blocking cross-run
    `action.key` signaling outside the lineage.
  - `{"lineage": <bool>, "actionKeys": [...]}` allows lineage (if true) and
    only the named `action.key` values.
  - `"none"` blocks `send-signal` altogether.
- **`control`** narrows `cancel`, `pause` and `resume`. `"children"` is
  what holds today; `"none"` blocks all three.
- **`connections`** narrows which of the tenant's connections a run may
  reach across **all five** connection-bearing endpoints on `ApiLaunches`:
  - `"any"` is today's behaviour.
  - `"declared"` snapshots at launch the connection IDs statically
    referenced by the workflow version (the same references tracked for
    `connection_used_by` in `api/services/connections_host.rs`), giving
    ordinary workflows and published workflow agents zero-config least
    privilege without duplicating UUID lists on every trigger.
  - A scope rule (`{allow: {spaces, tags, ids}, deny: {spaces, tags, ids}}`)
    matches connections using the same `SpaceTree` rules as `start`
    (connections already belong to spaces and carry tags).
- **`publicHttp`** narrows unauthenticated outbound HTTP
  (`OutboundDestination::Public` in `runtara-workflow-api/src/connections.rs`).
  Without this, a run restricted to one sensitive connection (e.g. a CRM)
  could still exfiltrate data via a connectionless `http/request` to an
  external host. `"any"` is today's default; restricted AI-agent templates
  can default to `"none"`.
- **`reads`** narrows the tenant-wide control reads (`runs_query`,
  `runs_latest`, `list_workflows`) to the run's own lineage (`"lineage"`),
  or leaves them tenant-wide (`"tenant"`).

The default for every field is today's behaviour. A run with no permission
set behaves exactly as now, so nothing changes until a caller narrows.

### Monotonic narrowing (parent-to-child intersection)

A child can never widen what its parent holds. Rather than symbolically
merging two space/tag `ScopeRule`s (which would break when spaces or tags
change while a long-lived run is parked), `start` and `connections` store a
**conjunction** (a list of scope rules; a single rule in input is a
one-element list). A target is admitted only if **every** rule in the list
admits it:

- `start`: append the child's narrowing rule to the parent's list (`"any"`
  is the empty list).
- `connections`: append the child's narrowing rule (with `"declared"`
  resolved to an explicit `ids` rule for the child's workflow version at
  admission) to the parent's list.
- `publicHttp`: `"none"` absorbs everything; two `allowHosts` sets
  intersect (case-insensitive normalized hostnames).
- `signal`: `"none"` absorbs everything; `"lineage"` drops `actionKeys`;
  two `{lineage, actionKeys}` values take `lineage_a && lineage_b` and the
  intersection of `actionKeys`.
- `control`: `"none"` wins over `"children"`.
- `reads`: `"lineage"` wins over `"tenant"`.

This guarantees monotonicity by construction, handles `deny` cleanly, and
re-evaluates live space/tag membership against `SpaceTree` on every check.
The intersection is always computed by the engine, never taken from the
guest.

### Who sets it

- **A child** gets the intersection of its parent's set and any narrowing
  requested at start: `control/start` and a published workflow-agent child
  run (`runtara:api/tasks` / `start_task`) take an optional `permissions`.
- **A trigger** (schedule, webhook, intake) may carry a set, kept with the
  trigger. Its default is the whole tenant.
- **An API or MCP caller** may pass one when it starts a run, an agent test
  call (`begin_test`), or a REPL evaluation.
- **Caller-scope ceiling (automatic):** when a caller authenticates with a
  restricted API key (`ApiKeyScope::Restricted` in
  `middleware/authorization.rs`), the engine automatically caps the root
  run's permission set to what that key may do — even if the caller passed
  no `permissions`. For example, a key with `WorkflowExecute` but without
  `InvocationHistoryRead` gets `reads: "lineage"`, so starting a run (or
  running REPL / agent test) cannot escalate past the key's own scope.

### Where it is enforced

In the engine, which takes nothing on a guest's word. A launch's resolved
`RunPermissions` is attached immutably to its `LaunchSlot`
(`crates/runtara-component-host/src/api_launches.rs`) when the launch
begins (from the runtime DB instance row for runs, or from the caller's
ceiling for standalone `begin_test` / REPL launches).

| Operation | Where | Check |
| --- | --- | --- |
| `start_child` (`control/start`, published-agent `start_task`) | `api/services/control.rs`, `api_launches.rs::start_child_run` | Target workflow is admitted by every rule in `start`; child's set is the intersection. |
| `list_workflows` | `workers/execution_engine/workflow_tools.rs` | Intersect the guest's requested `scope` with the run's `start` (and `reads`), so forbidden workflows are neither listed nor leaked. |
| `send_signal` | `api/services/control.rs` | `signal` allows lineage / the target's `action.key`. |
| `cancel`, `pause`, `resume` | `api/services/control.rs` | `control` allows them. |
| `runs_query`, `runs_latest` | `api/services/control.rs` | `reads` allows the target workflow. |
| `describe_connection`, `http`, `http_streamed`, `sql`, `presign` | Single guard on `LaunchSlot` in `api_launches.rs` | `connections` allows the target `connection_id` before dispatching to `connection_resolver`, `NativeOutboundHttp`, `DatabaseHost`, or `PresignHost`. |
| `http`, `http_streamed` with `OutboundDestination::Public` | Same guard on `LaunchSlot` in `api_launches.rs` | `publicHttp` allows the target host. |

> Checking `connections` only in `connection_resolver_host` is not
> sufficient: `http`, `http_streamed`, `sql` and `presign` take a
> `connection_id` directly on `ApiLaunches` without going through the
> resolver. All five paths must hit the same `LaunchSlot` guard.

Fast path: when every rule in `connections` matches only `ids`, the
`LaunchSlot` guard is an in-memory set check with no database round-trip.
When any rule references `spaces` or `tags`, `LaunchSlot` caches the
evaluated boolean decision per `connection_id` for the lifetime of the
launch.

A refusal is `CONTROL_DENIED` for control operations, or
`CONNECTION_DENIED` / `HTTP_DESTINATION_DENIED` (permanent, non-retryable)
for connection and public-HTTP refusals. Every refusal is audited like the
other control refusals (with `tenant_id`, `instance_id`, operation, and
target id — never payloads or credentials).

### Storage

Store the resolved permission set (JSONB, `NULL` = unrestricted default) on
the run's row in the runtime database. Child requests carry it in their
admission (`execution_requests.trigger_event`), as `executionTimeoutMs`
already rides there, and it is copied immutably onto the instance row at
launch. A parked run that resumes days later (on any engine replica)
reloads its exact permission set from the runtime database into
`LaunchSlot`. A new nullable column on the instances table needs a forward
migration; the request side needs none.

Shared types (`RunPermissions`, `ScopeRule`, `ConnectionScope`,
`PublicHttpScope`, `SignalScope`) live in a shared crate (`runtara-dsl` or
`runtara-core`) so the same connection-scope model can later back external
connection grants if needed without duplicating policy logic.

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

- **Published workflow agents and `start`:** a call to a statically
  imported published workflow agent runs as a child run (`start_task`).
  When a parent narrows `start` (for example, an AI agent narrowing `start`
  to `{tags: ["ai-tool"]}`), should static published-agent imports also be
  required to match `start`, or should a workflow's own static imports be
  admitted unless explicitly denied? Requiring `start` to admit both keeps
  one uniform rule, provided the error message names the blocked published
  agent clearly.
- **Showing it (implemented):** the run detail API exposes effective
  narrowed `permissions` on `WorkflowInstanceDto`, and the console run view
  (`RunDetailView.svelte`) and canvas step panel (`RunStepPanel.svelte`)
  display narrowed permissions and surface permission refusals
  (`CONNECTION_DENIED`, `HTTP_DESTINATION_DENIED`, `CONTROL_DENIED`)
  distinctly from missing connections or upstream failures.

## Order of work

1. **Shared model and storage:** define `RunPermissions` and monotonic
   intersection in a shared crate with unit tests proving a child can never
   widen a parent; add the forward migration on the runtime instances table
   and carry the set through admission onto `LaunchSlot` (`NULL` = today's
   behaviour, nothing enforced yet).
2. **Enforce `connections` and `publicHttp`:** add the single `LaunchSlot`
   guard in `api_launches.rs` covering all five connection endpoints
   (`describe_connection`, `http`, `http_streamed`, `sql`, `presign`),
   `OutboundDestination::Public`, and standalone `begin_test` / REPL
   launches; support `"declared"` snapshots and space/tag evaluation with
   per-launch caching.
3. **Enforce `start` and `list_workflows`:** enforce `start` in
   `start_child` (both `control/start` and published-agent `start_task`),
   including parent-to-child intersection, and intersect `control/list-workflows`
   against `start`.
4. **Enforce `signal`, `control` and `reads`:** enforce `signal` (including
   cross-run `action.key` gating), `control`, and `reads` in `control.rs`,
   with refusal auditing.
5. **Wire callers and templates:** apply automatic caller-scope ceilings
   for restricted API keys, allow triggers and API/MCP callers to pass
   `permissions`, and update `docs/examples/ai-agent.rt` so the AI agent
   template passes its `scope`, `publicHttp: "none"`, and only its
   configured connections down to child runs.

Each step is its own change, with engine tests at `api_launches` and
`start_child`, plus `e2e/test_served_tenants.sh` (row-level security as a
plain role).

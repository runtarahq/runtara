# runtara-dsl

Shared schema, step-projection, agent-metadata, and form-evaluation types for
Runtara Lisp workflows.

## What it is

- **Agent metadata (`agent_meta`)**: Static and serialized capability schemas
  (`AgentInfo`, `CapabilityInfo`, `AgentCatalog`) emitted beside each WASM agent
  component.
- **Lisp workflow projection & editing (`lisp_steps`)**: Parses Runtara Lisp
  (`.rt`) workflows into canvas flow graphs, header settings, UI edits, and
  dry-run plans (`runtara-lisp` / `runtara-lisp-analysis` live in
  `runtarahq/runtara-compiler`).
- **Shared workflow schemas (`schema_types`, `state`, `input_validation`, `form`)**:
  Input/output/state schemas, HITL `WaitForSignalActionConfig`, run labels,
  and dynamic connection form evaluation. An AI agent is a workflow of its
  own, not a step kind (`docs/ai-agent-workflow.md`).

Enable the `utoipa` feature for OpenAPI `ToSchema` derives, `json-schema` for
`schemars`, and `fs` for host-side `AgentCatalog::from_meta_dir`.

## License

AGPL-3.0-or-later.

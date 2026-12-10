//! Maps each MCP tool to the [`Permission`] it needs, so a scoped API key's granular scope
//! gates the tool surface the same way it gates the REST API (SYN-939, requirement 4).
//!
//! **Why this exists even though enforcement is already covered.** Every tool does its work
//! through in-process REST calls on the `internal_router`, which carries the same `authorize`
//! layer — so a scoped key is *already* denied at call time by the route it hits. This map adds
//! two things on top:
//!
//! - a **call-time gate keyed on the tool name** (in [`crate::mcp::server`] `call_tool`), which
//!   fails fast with a clear message before dispatch and closes the gap for any tool that does
//!   not route through a permission-gated REST path; and
//! - **visibility filtering** in `list_tools`, so a scoped session is shown only the tools it can
//!   actually use.
//!
//! **Safety property.** This map is *advisory with an authoritative backstop*: the downstream
//! route gate still runs on every tool's in-process call. So a mapping that is too *lenient*
//! (classifies a write tool as a read) can only let a call reach the route gate, which then
//! denies it — never a real escalation. A mapping that is too *strict* only over-hides/over-
//! blocks a tool (a UX regression, caught by the `every_tool_is_classified` guard below). The
//! map therefore fails safe in both directions.

use axum::http::Method;

use crate::authz::{ApiKeyScope, Permission};

/// What a tool requires of the caller's scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolAuthz {
    /// Static catalog/schema tools that touch no tenant data — always available.
    Metadata,
    /// The tool needs this permission; a scope must grant it (or be `Full`).
    Needs(Permission),
    /// A tool this map does not know (a new tool added without a classification). Treated as
    /// allowed at this advisory layer — the authoritative route gate still runs — but the
    /// `every_tool_is_classified` test fails so it never ships unmapped.
    Unknown,
}

/// The authorization a given MCP tool needs. The arms mirror the REST route each tool drives
/// (see `middleware::authorization::permission_for`); grouped by resource for auditing.
pub(crate) fn tool_authz(tool: &str) -> ToolAuthz {
    use Permission::*;
    match tool {
        // ── Metadata: static schemas and catalogs, no tenant data ───────────────────────
        "get_workflow_authoring_schema"
        // The caller's own workspaces, as `/me/tenants` answers them.
        | "list_workspaces"
        | "list_agents"
        | "search_capabilities"
        | "get_agent"
        | "get_capability" => ToolAuthz::Metadata,

        // ── Workflow reads ──────────────────────────────────────────────────────────────
        "list_workflows"
        | "get_workflow"
        | "read_source"
        | "search_source"
        | "diff_versions"
        | "list_workflow_folders"
        | "get_signal_schema"
        | "preflight_compile"
        // One pure expression, which reaches nothing of the tenant's.
        | "evaluate_expression" => ToolAuthz::Needs(WorkflowRead),

        // ── Workflow create ─────────────────────────────────────────────────────────────
        "create_workflow" => ToolAuthz::Needs(WorkflowCreate),

        // ── Workflow update: graph mutations, metadata, versioning, deploy ──────────────
        "edit_source"
        | "write_source"
        | "compile_workflow"
        | "deploy_latest"
        | "set_current_version"
        | "restore_version"
        | "set_workflow_slug"
        | "move_workflow"
        | "publish_workflow_agent"
        | "unpublish_workflow_agent" => ToolAuthz::Needs(WorkflowUpdate),

        // ── Workflow delete ─────────────────────────────────────────────────────────────
        "delete_workflow" => ToolAuthz::Needs(WorkflowDelete),

        // ── Workflow execute: runs + lifecycle + answering a running run's waits ─────────
        "execute_workflow"
        | "execute_workflow_sync"
        | "execute_workflow_wait"
        | "stop_execution"
        | "pause_execution"
        | "resume_execution"
        | "submit_signal_response"
        | "submit_action_response"
        | "conversation_send"
        | "conversation_stop"
        | "eval_repl"
        | "dry_run_prepare"
        | "dry_run"
        | "test_capability" => ToolAuthz::Needs(WorkflowExecute),

        // ── Invocation history reads (executions, steps, pending signals) ───────────────
        "list_executions"
        | "get_execution"
        | "get_step_events"
        | "get_step_summaries"
        | "inspect_step"
        | "why_execution_failed"
        | "conversation_read"
        | "conversation_list"
        | "list_pending_signals"
        | "query_runs"
        | "describe_run_state" => ToolAuthz::Needs(InvocationHistoryRead),
        "remove_records" => ToolAuthz::Needs(InvocationHistoryDelete),

        // ── Object model / database ─────────────────────────────────────────────────────
        "list_object_schemas"
        | "get_object_schema"
        | "list_object_instances"
        | "query_object_instances"
        | "query_aggregate"
        | "query_sql"
        | "query_sql_one"
        | "query_sql_raw" => ToolAuthz::Needs(DatabaseRead),
        "create_object_schema" | "create_object_instance" | "bulk_create_instances" => {
            ToolAuthz::Needs(DatabaseCreate)
        }
        "update_object_schema" | "update_object_instance" | "bulk_update_instances" => {
            ToolAuthz::Needs(DatabaseUpdate)
        }
        // `execute_sql` can run arbitrary DML — classified at the most privileged database tier.
        "delete_object_schema" | "bulk_delete_instances" | "execute_sql" => {
            ToolAuthz::Needs(DatabaseDelete)
        }

        // ── Triggers ────────────────────────────────────────────────────────────────────
        "list_triggers" | "get_trigger" => ToolAuthz::Needs(TriggerRead),
        "create_trigger" => ToolAuthz::Needs(TriggerCreate),
        "update_trigger" => ToolAuthz::Needs(TriggerUpdate),
        "delete_trigger" => ToolAuthz::Needs(TriggerDelete),

        // ── Connections ─────────────────────────────────────────────────────────────────
        "list_connections"
        | "describe_connection"
        | "resolve_connection_resource"
        | "get_integration"
        | "list_integrations" => ToolAuthz::Needs(ConnectionRead),
        // Starting an OAuth authorization mutates connection state (mirrors the REST
        // `connection:update`-gated authorize route).
        "start_connection_authorization" => ToolAuthz::Needs(ConnectionUpdate),

        _ => ToolAuthz::Unknown,
    }
}

/// Whether a credential scoped to `scope` may use `tool`.
///
/// `Metadata`/`Unknown` are allowed here (the route gate stays authoritative for `Unknown`);
/// a classified tool is checked against the scope via [`ApiKeyScope::permits`]. The method is
/// irrelevant for a mapped permission (`POST` is a representative placeholder), matching the
/// route gate's "key on the permission, not the verb" rule.
pub(crate) fn scope_allows_tool(scope: ApiKeyScope, tool: &str) -> bool {
    match tool_authz(tool) {
        ToolAuthz::Metadata | ToolAuthz::Unknown => true,
        ToolAuthz::Needs(permission) => scope.permits(Some(permission), &Method::POST),
    }
}

/// What a tool does to the workspace, for the hints an MCP client shows and
/// a directory requires (`readOnlyHint`, `destructiveHint`), read from the
/// same classification that gates a scoped key, so the two cannot drift.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolEffect {
    /// Reads, or touches nothing at all.
    Reads,
    /// Adds something, changing nothing that was there.
    Adds,
    /// Changes or removes what is there, or runs work that may.
    Changes,
}

pub(crate) fn tool_effect(tool: &str) -> ToolEffect {
    use Permission::*;
    match tool_authz(tool) {
        ToolAuthz::Metadata => ToolEffect::Reads,
        ToolAuthz::Needs(
            WorkflowRead
            | InvocationHistoryRead
            | DatabaseRead
            | TriggerRead
            | ConnectionRead
            | AnalyticsRead,
        ) => ToolEffect::Reads,
        ToolAuthz::Needs(WorkflowCreate | DatabaseCreate | TriggerCreate | ConnectionCreate) => {
            ToolEffect::Adds
        }
        // Updates, deletes, runs (a run may do anything its workflow does),
        // and what this map does not know: the cautious hint.
        ToolAuthz::Needs(_) | ToolAuthz::Unknown => ToolEffect::Changes,
    }
}

/// A tool's title, from its name: `list_workflows` is "List workflows".
pub(crate) fn tool_title(tool: &str) -> String {
    let words = tool.replace('_', " ");
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// `tool` with a title and its effect's hints, unless it carries its own.
pub(crate) fn annotated(mut tool: rmcp::model::Tool) -> rmcp::model::Tool {
    if tool.annotations.is_some() {
        return tool;
    }
    let effect = tool_effect(&tool.name);
    let title = tool_title(&tool.name);
    tool.title.get_or_insert_with(|| title.clone());
    tool.annotations = Some(
        rmcp::model::ToolAnnotations::with_title(title)
            .read_only(effect == ToolEffect::Reads)
            .destructive(effect == ToolEffect::Changes)
            .idempotent(effect == ToolEffect::Reads),
    );
    tool
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every tool the MCP server exposes must be classified — a new tool added without a row
    /// here fails this test (it would otherwise ship as `Unknown`, silently relying on the
    /// route gate alone and showing up for every scoped session). Keep this list in sync with
    /// the `#[tool]` functions in `mcp::server`.
    const ALL_TOOLS: &[&str] = &[
        "bulk_create_instances",
        "bulk_delete_instances",
        "bulk_update_instances",
        "compile_workflow",
        "conversation_list",
        "conversation_read",
        "conversation_send",
        "conversation_stop",
        "create_object_instance",
        "create_object_schema",
        "create_trigger",
        "create_workflow",
        "delete_object_schema",
        "delete_trigger",
        "delete_workflow",
        "deploy_latest",
        "describe_connection",
        "describe_run_state",
        "execute_sql",
        "execute_workflow",
        "execute_workflow_sync",
        "execute_workflow_wait",
        "get_agent",
        "get_capability",
        "get_execution",
        "get_integration",
        "get_object_schema",
        "get_signal_schema",
        "get_step_events",
        "get_step_summaries",
        "get_trigger",
        "get_workflow",
        "get_workflow_authoring_schema",
        "read_source",
        "edit_source",
        "write_source",
        "search_capabilities",
        "search_source",
        "diff_versions",
        "dry_run_prepare",
        "dry_run",
        "evaluate_expression",
        "inspect_step",
        "list_agents",
        "list_connections",
        "list_executions",
        "list_integrations",
        "list_object_instances",
        "list_object_schemas",
        "list_pending_signals",
        "list_triggers",
        "list_workflow_folders",
        "list_workflows",
        "list_workspaces",
        "move_workflow",
        "pause_execution",
        "preflight_compile",
        "publish_workflow_agent",
        "query_aggregate",
        "query_object_instances",
        "query_runs",
        "query_sql",
        "query_sql_one",
        "query_sql_raw",
        "remove_records",
        "resolve_connection_resource",
        "restore_version",
        "resume_execution",
        "set_current_version",
        "set_workflow_slug",
        "start_connection_authorization",
        "stop_execution",
        "submit_action_response",
        "submit_signal_response",
        "test_capability",
        "unpublish_workflow_agent",
        "update_object_instance",
        "update_object_schema",
        "update_trigger",
        "why_execution_failed",
    ];

    #[test]
    fn every_tool_has_a_title_and_the_hints_of_its_effect() {
        for name in crate::mcp::server::registered_tool_names() {
            let tool = annotated(rmcp::model::Tool::new(
                name.clone(),
                "",
                std::sync::Arc::new(Default::default()),
            ));
            let hints = tool.annotations.expect("annotated");
            assert!(hints.title.is_some() && tool.title.is_some(), "{name}");
            assert!(hints.read_only_hint.is_some(), "{name}");
            assert!(hints.destructive_hint.is_some(), "{name}");
        }
        assert_eq!(tool_title("list_workflows"), "List workflows");
        assert_eq!(tool_effect("list_workflows"), ToolEffect::Reads);
        assert_eq!(
            tool_effect("get_workflow_authoring_schema"),
            ToolEffect::Reads
        );
        assert_eq!(tool_effect("create_workflow"), ToolEffect::Adds);
        for changes in [
            "edit_source",
            "delete_workflow",
            "execute_workflow",
            "execute_sql",
        ] {
            assert_eq!(tool_effect(changes), ToolEffect::Changes, "{changes}");
        }
    }

    #[test]
    fn every_tool_is_classified() {
        let registered = crate::mcp::server::registered_tool_names();
        let unknown: Vec<&str> = registered
            .iter()
            .map(String::as_str)
            .chain(ALL_TOOLS.iter().copied())
            .filter(|t| tool_authz(t) == ToolAuthz::Unknown)
            .collect();
        assert!(unknown.is_empty(), "unclassified MCP tools: {unknown:?}");
    }

    #[test]
    fn full_scope_allows_every_tool() {
        for tool in ALL_TOOLS {
            assert!(scope_allows_tool(ApiKeyScope::Full, tool), "{tool}");
        }
    }

    #[test]
    fn read_only_allows_reads_and_metadata_but_not_writes() {
        assert!(scope_allows_tool(ApiKeyScope::ReadOnly, "list_workflows"));
        assert!(scope_allows_tool(ApiKeyScope::ReadOnly, "query_sql"));
        assert!(scope_allows_tool(
            ApiKeyScope::ReadOnly,
            "get_workflow_authoring_schema"
        )); // metadata
        assert!(!scope_allows_tool(ApiKeyScope::ReadOnly, "create_workflow"));
        assert!(!scope_allows_tool(ApiKeyScope::ReadOnly, "execute_sql"));
        assert!(!scope_allows_tool(
            ApiKeyScope::ReadOnly,
            "execute_workflow"
        ));
    }

    #[test]
    fn restricted_scope_allows_exactly_its_tools() {
        use crate::authz::PermissionSet;
        // A key scoped to "run workflows": read + execute, nothing else.
        let scope = ApiKeyScope::Restricted(PermissionSet::from_permissions([
            Permission::WorkflowRead,
            Permission::WorkflowExecute,
        ]));
        assert!(scope_allows_tool(scope, "list_workflows"));
        assert!(scope_allows_tool(scope, "execute_workflow"));
        assert!(scope_allows_tool(scope, "list_agents")); // metadata always allowed
        assert!(!scope_allows_tool(scope, "create_workflow"));
        assert!(!scope_allows_tool(scope, "query_sql")); // database:read not in set
        assert!(!scope_allows_tool(scope, "list_connections"));
    }
}

//! A workspace named per call: on [`super::McpTenancy::PerCall`] each
//! workspace tool takes a required `workspace_id`, verified on every call as a
//! REST request naming that tenant is.

use std::sync::Arc;

use rmcp::model::{CallToolResult, JsonObject, Meta, Tool};
use serde_json::{Value, json};

/// The argument that names the workspace a tool acts in.
pub(crate) const WORKSPACE_ID: &str = "workspace_id";

/// Where a result says which workspace it acted in.
pub(crate) const META_WORKSPACE_ID: &str = "runtara/workspace_id";

/// Whether `tool` acts in a workspace, and so takes `workspace_id`. Only the
/// tools that touch no workspace's data do not: the caller's workspaces and
/// the static language reference.
pub(crate) fn takes_workspace(tool: &str) -> bool {
    !matches!(
        tool,
        super::workspaces::LIST_WORKSPACES | "get_workflow_authoring_schema"
    )
}

/// `tool` as a caller naming its workspace per call sees it: with a required
/// `workspace_id`.
pub(crate) fn with_workspace_id(mut tool: Tool) -> Tool {
    if !takes_workspace(&tool.name) {
        return tool;
    }
    let mut schema: JsonObject = (*tool.input_schema).clone();
    schema
        .entry("type")
        .or_insert_with(|| Value::String("object".into()));
    let properties = schema
        .entry("properties")
        .or_insert_with(|| Value::Object(Default::default()));
    if let Value::Object(properties) = properties {
        properties.insert(
            WORKSPACE_ID.into(),
            json!({
                "type": "string",
                "description": "The id of the workspace to act in, from list_workspaces.",
            }),
        );
    }
    match schema
        .entry("required")
        .or_insert_with(|| Value::Array(Vec::new()))
    {
        Value::Array(required) if !required.iter().any(|name| name == WORKSPACE_ID) => {
            required.push(Value::String(WORKSPACE_ID.into()));
        }
        _ => {}
    }
    tool.input_schema = Arc::new(schema);
    tool
}

/// Take `workspace_id` out of a call's arguments, so the tool's own
/// parameters never see it. `None` when it is missing, not a string, or
/// empty.
pub(crate) fn take_workspace_id(arguments: &mut Option<JsonObject>) -> Option<String> {
    let value = arguments.as_mut()?.remove(WORKSPACE_ID)?;
    match value {
        Value::String(id) if !id.trim().is_empty() => Some(id.trim().to_owned()),
        _ => None,
    }
}

/// A refusal the model reads and can act on: a tool result marked as an
/// error, not a protocol error.
pub(crate) fn refusal(code: &str, message: &str) -> CallToolResult {
    CallToolResult::structured_error(json!({ "code": code, "message": message }))
}

/// No workspace named.
pub(crate) fn workspace_required() -> CallToolResult {
    refusal(
        "WORKSPACE_REQUIRED",
        "Pass workspace_id: the id of the workspace to act in. Call list_workspaces for the ids.",
    )
}

/// The workspace named cannot be acted in: the same answer whether it does
/// not exist, is not served or ready, or the caller is not a member, so a
/// caller learns nothing of workspaces that are not theirs.
pub(crate) fn workspace_not_found(workspace_id: &str) -> CallToolResult {
    refusal(
        "WORKSPACE_NOT_FOUND",
        &format!(
            "Workspace '{workspace_id}' not found, or you are not a member. Call list_workspaces for the ids you may use."
        ),
    )
}

/// What a refused verification of the caller for a workspace answers, by the
/// status the API would have answered.
pub(crate) fn refused(
    workspace_id: &str,
    status: axum::http::StatusCode,
) -> Result<CallToolResult, rmcp::ErrorData> {
    if status == axum::http::StatusCode::UNAUTHORIZED {
        return Err(rmcp::ErrorData::invalid_request(
            "the credentials are no longer valid; sign in again",
            None,
        ));
    }
    if status.is_server_error() {
        // Fail closed, and say so: the caller may retry.
        return Err(rmcp::ErrorData::internal_error(
            "workspace membership is unavailable; try again",
            None,
        ));
    }
    Ok(workspace_not_found(workspace_id))
}

/// `result`, saying which workspace it acted in.
pub(crate) fn noting_workspace(mut result: CallToolResult, workspace_id: &str) -> CallToolResult {
    let meta = result.meta.get_or_insert_with(|| Meta(JsonObject::new()));
    meta.0
        .insert(META_WORKSPACE_ID.into(), Value::String(workspace_id.into()));
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &'static str, schema: Value) -> Tool {
        let Value::Object(schema) = schema else {
            panic!("an object")
        };
        Tool::new(name, "", Arc::new(schema))
    }

    #[test]
    fn a_workspace_tool_requires_workspace_id() {
        let listed = with_workspace_id(tool(
            "list_workflows",
            json!({ "type": "object", "properties": { "page": { "type": "integer" } }, "required": ["page"] }),
        ));
        assert_eq!(
            listed.input_schema["properties"]["workspace_id"]["type"],
            "string"
        );
        assert_eq!(listed.input_schema["properties"]["page"]["type"], "integer");
        assert_eq!(
            listed.input_schema["required"],
            json!(["page", "workspace_id"])
        );

        // A tool without parameters gains them.
        let bare = with_workspace_id(tool("list_agents", json!({ "type": "object" })));
        assert_eq!(bare.input_schema["required"], json!(["workspace_id"]));
    }

    #[test]
    fn platform_tools_take_no_workspace() {
        for name in ["list_workspaces", "get_workflow_authoring_schema"] {
            assert!(!takes_workspace(name));
            let listed =
                with_workspace_id(tool(name, json!({ "type": "object", "properties": {} })));
            assert_eq!(listed.input_schema["properties"], json!({}));
        }
        assert!(takes_workspace("list_agents"));
        assert!(takes_workspace("execute_workflow"));
    }

    #[test]
    fn workspace_id_is_taken_out_of_the_arguments() {
        let mut arguments = Some(
            json!({ "workspace_id": " acme ", "workflow_id": "w" })
                .as_object()
                .unwrap()
                .clone(),
        );
        assert_eq!(take_workspace_id(&mut arguments).as_deref(), Some("acme"));
        assert_eq!(
            arguments.unwrap(),
            *json!({ "workflow_id": "w" }).as_object().unwrap()
        );

        for missing in [
            json!({}),
            json!({ "workspace_id": 7 }),
            json!({ "workspace_id": "  " }),
        ] {
            let mut arguments = Some(missing.as_object().unwrap().clone());
            assert_eq!(take_workspace_id(&mut arguments), None);
        }
        assert_eq!(take_workspace_id(&mut None), None);
    }

    #[test]
    fn refusals_are_tool_errors_and_say_nothing_of_others_workspaces() {
        let required = workspace_required();
        assert_eq!(required.is_error, Some(true));
        assert_eq!(
            required.structured_content.unwrap()["code"],
            "WORKSPACE_REQUIRED"
        );

        // Not a member, not served, not ready: one answer.
        for status in [
            axum::http::StatusCode::FORBIDDEN,
            axum::http::StatusCode::NOT_FOUND,
        ] {
            let answer = refused("other", status).unwrap();
            assert_eq!(answer.is_error, Some(true));
            assert_eq!(
                answer.structured_content.unwrap()["code"],
                "WORKSPACE_NOT_FOUND"
            );
        }
        assert!(refused("acme", axum::http::StatusCode::SERVICE_UNAVAILABLE).is_err());
        assert!(refused("acme", axum::http::StatusCode::UNAUTHORIZED).is_err());
    }

    #[test]
    fn a_result_notes_its_workspace() {
        let result = noting_workspace(CallToolResult::success(vec![]), "acme");
        assert_eq!(result.meta.unwrap().0[META_WORKSPACE_ID], "acme");
    }
}

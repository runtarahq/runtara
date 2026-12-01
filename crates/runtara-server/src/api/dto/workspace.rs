//! Workspace DTOs (§3.1).

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceMe {
    pub id: String,
    pub name: String,
    pub initials: String,
    pub team_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Workspace {
    pub tenant_id: String,
    pub name: String,
    pub description: String,
    pub top_space_id: String,
    pub time_zone: String,
    pub host: String,
    pub me: WorkspaceMe,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpdateWorkspaceRequest {
    pub name: Option<String>,
    pub description: Option<String>,
    pub time_zone: Option<String>,
}

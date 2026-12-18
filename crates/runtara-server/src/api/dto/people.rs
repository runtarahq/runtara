//! People DTOs: a tenant's members and the invitations to it.
//!
//! NOTE: `/api/runtime/people*` endpoints use PLAIN JSON (no `{ success, data }`
//! envelope) and plain `{ error, code, message }` error bodies.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum MemberRole {
    Owner,
    Admin,
    Member,
    Viewer,
}

impl MemberRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Admin => "admin",
            Self::Member => "member",
            Self::Viewer => "viewer",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "owner" => Some(Self::Owner),
            "admin" => Some(Self::Admin),
            "member" => Some(Self::Member),
            "viewer" => Some(Self::Viewer),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Member {
    pub id: String,
    pub name: Option<String>,
    pub email: String,
    pub role: MemberRole,
    #[schema(value_type = String)]
    pub joined_at: DateTime<Utc>,
    pub you: bool,
}

/// An open invitation. `link` is its accept link, answered only when it is made: only the
/// token's hash is kept.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Invitation {
    pub id: String,
    pub email: String,
    pub role: MemberRole,
    pub space_id: Option<String>,
    #[schema(value_type = String)]
    pub invited_at: DateTime<Utc>,
    pub invited_by: Option<String>,
    /// Who invited, by the name (or else the email) their member record holds.
    #[serde(default)]
    pub invited_by_name: Option<String>,
    #[schema(value_type = String)]
    pub expires_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// Whether it was sent by email (only when it is made).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emailed: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct People {
    pub members: Vec<Member>,
    pub invitations: Vec<Invitation>,
    #[serde(default)]
    pub auth_mode: String,
    #[serde(default)]
    pub invitations_supported: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct InviteRequest {
    #[serde(default)]
    pub emails: Vec<String>,
    #[serde(default = "default_member_role")]
    pub role: String,
    #[serde(default)]
    pub space_id: Option<String>,
}

fn default_member_role() -> String {
    "member".to_string()
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum SkippedReason {
    Member,
    Invited,
    Invalid,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkippedInvite {
    pub email: String,
    pub reason: SkippedReason,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct InviteResponse {
    pub invitations: Vec<Invitation>,
    pub skipped: Vec<SkippedInvite>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SetRoleRequest {
    pub role: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AcceptInvitationRequest {
    pub token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AcceptedInvitation {
    pub tenant: String,
    pub role: MemberRole,
    /// The space the invitation said they work in: where they start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space_id: Option<String>,
}

/// Plain JSON error body for `/api/runtime/people*` routes.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PlainErrorResponse {
    pub error: String,
    pub code: String,
    pub message: String,
}

impl PlainErrorResponse {
    pub fn with_code(code: impl Into<String>, message: impl Into<String>) -> Self {
        let code = code.into();
        Self {
            error: code.clone(),
            code,
            message: message.into(),
        }
    }
}

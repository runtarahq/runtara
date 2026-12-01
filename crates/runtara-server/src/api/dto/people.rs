//! People & Invitations DTOs (§3.3).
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
    #[schema(value_type = String)]
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct People {
    pub members: Vec<Member>,
    pub invitations: Vec<Invitation>,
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

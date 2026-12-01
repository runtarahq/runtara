//! People DTOs (§3.3).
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
pub struct People {
    pub members: Vec<Member>,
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

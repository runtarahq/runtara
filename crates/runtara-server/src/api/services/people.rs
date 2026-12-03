//! People Service (§3.3).

use axum::http::StatusCode;
use axum::response::Json;

use crate::api::dto::people::*;
use crate::api::repositories::spaces::SpaceRepository;
use crate::api::services::spaces::SpaceService;
use crate::auth::AuthContext;

#[derive(Debug, Clone)]
pub enum PeopleError {
    Internal(String),
}

impl PeopleError {
    pub fn into_http_response(self) -> (StatusCode, Json<PlainErrorResponse>) {
        match self {
            Self::Internal(msg) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(PlainErrorResponse::with_code("internal_error", msg)),
            ),
        }
    }
}

impl From<sqlx::Error> for PeopleError {
    fn from(err: sqlx::Error) -> Self {
        Self::Internal(err.to_string())
    }
}

#[derive(Clone)]
pub struct PeopleService {
    repo: SpaceRepository,
    space_service: SpaceService,
}

impl PeopleService {
    pub fn new(repo: SpaceRepository) -> Self {
        let space_service = SpaceService::new(repo.clone());
        Self {
            repo,
            space_service,
        }
    }

    pub async fn get_people(
        &self,
        tenant_id: &str,
        auth: &AuthContext,
    ) -> Result<People, PeopleError> {
        self.space_service
            .ensure_workspace_and_top_space(tenant_id, auth)
            .await
            .map_err(|e| PeopleError::Internal(format!("{e:?}")))?;

        let members = self
            .repo
            .list_members(tenant_id)
            .await?
            .into_iter()
            .map(|m| Member {
                you: m.user_id == auth.user_id,
                id: m.user_id,
                name: m.name,
                email: m.email,
                role: m.role,
                joined_at: m.joined_at,
            })
            .collect();

        let invitations = self.repo.list_invitations(tenant_id).await?;
        Ok(People {
            members,
            invitations,
        })
    }
}

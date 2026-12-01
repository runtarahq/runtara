//! Onboarding Service (§3.7, §3.9 AI Tool, §4 compat).

use std::collections::{BTreeMap, HashSet};

use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use serde_json::Value;
use uuid::Uuid;

use crate::api::dto::common::ErrorResponse;
use crate::api::dto::onboarding::*;
use crate::api::dto::people::{
    InviteRequest, InviteResponse, MemberRole, SkippedInvite, SkippedReason,
};
use crate::api::dto::spaces::{Space, SpaceRef};
use crate::api::dto::workspace::UpdateWorkspaceRequest;
use crate::api::repositories::spaces::{
    DimensionRow, OnboardingSetupRow, SpaceRepository, SpaceRowRecord,
};
use crate::api::services::people::{PeopleError, PeopleService, is_valid_email};
use crate::api::services::spaces::{
    SpaceError, SpaceService, slugify, unique_slug, workspace_host,
};
use crate::auth::{AuthContext, MembershipPolicy};
use crate::authz::Permission;
use crate::entitlement_error::EntitlementDenial;
use crate::entitlements::FeatureKey;

#[derive(Debug)]
pub enum OnboardingError {
    Space(SpaceError),
    Entitlement(EntitlementDenial),
    PermissionDenied(crate::middleware::authorization::AuthzDenial),
    ScopeDenied(crate::middleware::authorization::ScopeDenial),
}

impl From<SpaceError> for OnboardingError {
    fn from(err: SpaceError) -> Self {
        Self::Space(err)
    }
}

impl From<sqlx::Error> for OnboardingError {
    fn from(err: sqlx::Error) -> Self {
        Self::Space(SpaceError::from(err))
    }
}

impl From<EntitlementDenial> for OnboardingError {
    fn from(err: EntitlementDenial) -> Self {
        Self::Entitlement(err)
    }
}

impl OnboardingError {
    pub fn into_response(self) -> Response {
        match self {
            Self::Space(err) => err.into_http_response().into_response(),
            Self::Entitlement(denial) => denial.into_response(),
            Self::PermissionDenied(denial) => (
                StatusCode::FORBIDDEN,
                Json(ErrorResponse::with_code(
                    denial.code(),
                    format!("Your role does not permit {}", denial.permission().as_str()),
                )),
            )
                .into_response(),
            Self::ScopeDenied(denial) => (
                StatusCode::FORBIDDEN,
                Json(ErrorResponse::with_code(
                    denial.code(),
                    denial.json_body()["message"]
                        .as_str()
                        .unwrap_or("API key scope denied")
                        .to_string(),
                )),
            )
                .into_response(),
        }
    }
}

fn require_user_management_access(
    auth: &AuthContext,
    policy: MembershipPolicy,
    method: &Method,
) -> Result<(), OnboardingError> {
    auth.api_key_scope
        .permits(Some(Permission::UserManagementAccess), method)
        .then_some(())
        .ok_or_else(|| {
            OnboardingError::ScopeDenied(crate::middleware::authorization::ScopeDenial::forbidden(
                auth.api_key_scope,
                Some(Permission::UserManagementAccess),
            ))
        })?;
    crate::middleware::authorization::require_permission(
        policy,
        auth.role,
        Permission::UserManagementAccess,
    )
    .map_err(OnboardingError::PermissionDenied)
}

trait OnboardingSetupStore: Send + Sync {
    fn ensure_workspace<'a>(
        &'a self,
        tenant_id: &'a str,
        auth: &'a AuthContext,
    ) -> BoxFuture<'a, Result<(), OnboardingError>>;

    fn get_setup<'a>(
        &'a self,
        tenant_id: &'a str,
    ) -> BoxFuture<'a, Result<OnboardingSetupRow, OnboardingError>>;

    fn space_exists<'a>(
        &'a self,
        tenant_id: &'a str,
        space_id: &'a str,
    ) -> BoxFuture<'a, Result<bool, OnboardingError>>;

    fn update_company<'a>(
        &'a self,
        tenant_id: &'a str,
        auth: &'a AuthContext,
        name: &'a str,
        description: &'a str,
    ) -> BoxFuture<'a, Result<(), OnboardingError>>;

    #[allow(clippy::too_many_arguments)]
    fn save_setup<'a>(
        &'a self,
        tenant_id: &'a str,
        page: i32,
        areas: &'a [HelpArea],
        something_else: &'a str,
        company_name: &'a str,
        company_description: &'a str,
        structure: Option<Structure>,
        staged_invitations: &'a [SetupInvite],
        finished: bool,
        getting_started_dismissed: bool,
        ai_tool: Option<AiTool>,
        ai_tool_status: AiToolStatus,
        ai_tool_connected_at: Option<DateTime<Utc>>,
    ) -> BoxFuture<'a, Result<OnboardingSetupRow, OnboardingError>>;

    fn invite<'a>(
        &'a self,
        tenant_id: &'a str,
        auth: &'a AuthContext,
        policy: MembershipPolicy,
        req: InviteRequest,
    ) -> BoxFuture<'a, Result<InviteResponse, PeopleError>>;
}

impl OnboardingSetupStore for OnboardingService {
    fn ensure_workspace<'a>(
        &'a self,
        tenant_id: &'a str,
        auth: &'a AuthContext,
    ) -> BoxFuture<'a, Result<(), OnboardingError>> {
        Box::pin(async move {
            self.space_service
                .ensure_workspace_and_top_space(tenant_id, auth)
                .await?;
            Ok(())
        })
    }

    fn get_setup<'a>(
        &'a self,
        tenant_id: &'a str,
    ) -> BoxFuture<'a, Result<OnboardingSetupRow, OnboardingError>> {
        Box::pin(async move { Ok(self.repo.get_onboarding_setup(tenant_id).await?) })
    }

    fn space_exists<'a>(
        &'a self,
        tenant_id: &'a str,
        space_id: &'a str,
    ) -> BoxFuture<'a, Result<bool, OnboardingError>> {
        Box::pin(async move { Ok(self.repo.space_exists(tenant_id, space_id).await?) })
    }

    fn update_company<'a>(
        &'a self,
        tenant_id: &'a str,
        auth: &'a AuthContext,
        name: &'a str,
        description: &'a str,
    ) -> BoxFuture<'a, Result<(), OnboardingError>> {
        Box::pin(async move {
            self.space_service
                .update_workspace(
                    tenant_id,
                    auth,
                    UpdateWorkspaceRequest {
                        name: Some(name.to_string()),
                        description: Some(description.to_string()),
                        time_zone: None,
                    },
                )
                .await?;
            Ok(())
        })
    }

    fn save_setup<'a>(
        &'a self,
        tenant_id: &'a str,
        page: i32,
        areas: &'a [HelpArea],
        something_else: &'a str,
        company_name: &'a str,
        company_description: &'a str,
        structure: Option<Structure>,
        staged_invitations: &'a [SetupInvite],
        finished: bool,
        getting_started_dismissed: bool,
        ai_tool: Option<AiTool>,
        ai_tool_status: AiToolStatus,
        ai_tool_connected_at: Option<DateTime<Utc>>,
    ) -> BoxFuture<'a, Result<OnboardingSetupRow, OnboardingError>> {
        Box::pin(async move {
            Ok(self
                .repo
                .save_onboarding_setup(
                    tenant_id,
                    page,
                    areas,
                    something_else,
                    company_name,
                    company_description,
                    structure,
                    staged_invitations,
                    finished,
                    getting_started_dismissed,
                    ai_tool,
                    ai_tool_status,
                    ai_tool_connected_at,
                )
                .await?)
        })
    }

    fn invite<'a>(
        &'a self,
        tenant_id: &'a str,
        auth: &'a AuthContext,
        policy: MembershipPolicy,
        req: InviteRequest,
    ) -> BoxFuture<'a, Result<InviteResponse, PeopleError>> {
        Box::pin(async move {
            self.people_service
                .invite(tenant_id, auth, policy, req)
                .await
        })
    }
}

#[derive(Clone)]
pub struct OnboardingService {
    repo: SpaceRepository,
    space_service: SpaceService,
    people_service: PeopleService,
}

impl OnboardingService {
    pub fn new(repo: SpaceRepository) -> Self {
        let space_service = SpaceService::new(repo.clone());
        let people_service = PeopleService::new(repo.clone());
        Self {
            repo,
            space_service,
            people_service,
        }
    }

    pub async fn get_setup(
        &self,
        tenant_id: &str,
        auth: &AuthContext,
    ) -> Result<SetupState, OnboardingError> {
        self.space_service
            .ensure_workspace_and_top_space(tenant_id, auth)
            .await?;
        let row = self.repo.get_onboarding_setup(tenant_id).await?;
        Ok(setup_state_from_row(row, None, None))
    }

    pub async fn patch_setup(
        &self,
        tenant_id: &str,
        auth: &AuthContext,
        policy: MembershipPolicy,
        patch: SetupPatch,
    ) -> Result<SetupState, OnboardingError> {
        patch_setup_with_store(self, tenant_id, auth, policy, patch).await
    }

    pub async fn finish_setup(
        &self,
        tenant_id: &str,
        auth: &AuthContext,
        policy: MembershipPolicy,
    ) -> Result<SetupState, OnboardingError> {
        finish_setup_with_store(self, tenant_id, auth, policy).await
    }

    pub fn organisation_suggestion(structure: &str) -> Result<OrganisationSuggestion, SpaceError> {
        let parsed = Structure::parse(structure)
            .ok_or_else(|| SpaceError::NotFound("Start clean has no suggestion.".to_string()))?;
        let team = |values: &[&str]| SuggestedDimension {
            key: "function".to_string(),
            name: "Function".to_string(),
            noun: "team".to_string(),
            none_label: "No function".to_string(),
            label: "Teams".to_string(),
            values: values.iter().map(|s| (*s).to_string()).collect(),
        };
        let region = |values: &[&str]| SuggestedDimension {
            key: "region".to_string(),
            name: "Region".to_string(),
            noun: "region".to_string(),
            none_label: "No region".to_string(),
            label: "Regions".to_string(),
            values: values.iter().map(|s| (*s).to_string()).collect(),
        };
        let client = |values: &[&str]| SuggestedDimension {
            key: "client".to_string(),
            name: "Client".to_string(),
            noun: "client".to_string(),
            none_label: "No client".to_string(),
            label: "Clients".to_string(),
            values: values.iter().map(|s| (*s).to_string()).collect(),
        };

        match parsed {
            Structure::Team => Ok(OrganisationSuggestion {
                structure: Structure::Team,
                dimensions: vec![team(&[
                    "Marketing",
                    "Sales",
                    "Operations",
                    "Finance",
                    "Support",
                ])],
                note: None,
            }),
            Structure::Region => Ok(OrganisationSuggestion {
                structure: Structure::Region,
                dimensions: vec![region(&["EMEA", "DACH", "Nordics", "UK", "Americas"])],
                note: None,
            }),
            Structure::TeamRegion => Ok(OrganisationSuggestion {
                structure: Structure::TeamRegion,
                dimensions: vec![
                    team(&["Marketing", "Sales", "Operations", "Finance"]),
                    region(&["DACH", "Nordics", "UK", "Americas"]),
                ],
                note: Some("you can look at Finance in DACH, or all of DACH".to_string()),
            }),
            Structure::Client => Ok(OrganisationSuggestion {
                structure: Structure::Client,
                dimensions: vec![client(&["Client one", "Client two", "Internal"])],
                note: None,
            }),
            Structure::Clean => Err(SpaceError::NotFound(
                "Start clean has no suggestion.".to_string(),
            )),
        }
    }

    pub(crate) fn parse_organisation_dimensions(
        tenant_id: &str,
        dimensions: &[CreateOrganisationDimension],
    ) -> Result<Vec<(DimensionRow, Vec<String>)>, OnboardingError> {
        if dimensions.len() > 2 {
            return Err(SpaceError::Validation {
                code: "too_many_dimensions",
                message: "A workspace can have at most two dimensions.".to_string(),
            }
            .into());
        }

        let mut first_dim_names: Vec<(String, String)> = Vec::new();
        let mut parsed_dims = Vec::with_capacity(dimensions.len());

        for (dim_idx, dim_req) in dimensions.iter().enumerate() {
            let mut seen_lower = HashSet::new();
            let mut trimmed_values = Vec::with_capacity(dim_req.values.len());
            for val in &dim_req.values {
                let trimmed = val.trim().to_string();
                if trimmed.is_empty() {
                    return Err(SpaceError::Validation {
                        code: "empty_value",
                        message: "Every space needs a name.".to_string(),
                    }
                    .into());
                }
                let lower = trimmed.to_lowercase();
                if !seen_lower.insert(lower.clone()) {
                    return Err(SpaceError::Validation {
                        code: "duplicate_value",
                        message: "Two spaces have the same name.".to_string(),
                    }
                    .into());
                }
                if dim_idx == 0 {
                    first_dim_names.push((lower, trimmed.clone()));
                } else if let Some((_, clash_orig)) =
                    first_dim_names.iter().find(|(l, _)| *l == lower)
                {
                    let first_noun = parsed_dims
                        .first()
                        .map(|(d, _): &(DimensionRow, Vec<String>)| d.noun.as_str())
                        .unwrap_or("team");
                    let cur_noun = dim_req.noun.trim();
                    return Err(SpaceError::Conflict {
                        code: "name_is_other_space",
                        message: format!(
                            "{clash_orig} is already a {first_noun} space. Pick another name for the {cur_noun}."
                        ),
                    }
                    .into());
                }
                trimmed_values.push(trimmed);
            }

            let dim_row = DimensionRow {
                id: format!("dim_{}", Uuid::new_v4().simple()),
                org_id: tenant_id.to_string(),
                key: dim_req.key.trim().to_lowercase(),
                name: dim_req.name.trim().to_string(),
                noun: dim_req.noun.trim().to_string(),
                none_label: dim_req.none_label.trim().to_string(),
                position: dim_idx as i32,
                created_at: Utc::now(),
            };
            parsed_dims.push((dim_row, trimmed_values));
        }

        Ok(parsed_dims)
    }

    pub async fn create_organisation(
        &self,
        tenant_id: &str,
        auth: &AuthContext,
        req: CreateOrganisationRequest,
    ) -> Result<CreateOrganisationResponse, OnboardingError> {
        let ws = self
            .space_service
            .ensure_workspace_and_top_space(tenant_id, auth)
            .await?;

        let existing_dims = self.repo.list_dimensions(tenant_id).await?;
        if !existing_dims.is_empty() {
            return Err(SpaceError::Conflict {
                code: "already_organised",
                message: "This workspace already has spaces.".to_string(),
            }
            .into());
        }

        let parsed_dims = Self::parse_organisation_dimensions(tenant_id, &req.dimensions)?;

        let mut tx = self.repo.pool().begin().await?;
        self.repo
            .set_setup_structure_tx(&mut tx, tenant_id, req.structure)
            .await?;

        let top_ref = SpaceRef {
            id: ws.top_space_id.clone(),
            name: ws.name.clone(),
            slug: String::new(),
        };

        let mut dimensions = Vec::with_capacity(parsed_dims.len());
        let mut spaces = Vec::new();
        let mut used_top_slugs: Vec<String> = self
            .repo
            .list_spaces(tenant_id)
            .await?
            .into_iter()
            .filter(|s| s.parent_id.as_deref() == Some(&ws.top_space_id))
            .map(|s| s.slug)
            .collect();

        for (dim_row, values) in parsed_dims {
            self.repo.insert_dimension_tx(&mut tx, &dim_row).await?;
            dimensions.push(crate::api::dto::spaces::Dimension {
                id: dim_row.id.clone(),
                key: dim_row.key.clone(),
                name: dim_row.name.clone(),
                noun: dim_row.noun.clone(),
                none_label: dim_row.none_label.clone(),
                position: dim_row.position,
            });
            for name in values {
                let sibling_refs: Vec<&str> = used_top_slugs.iter().map(String::as_str).collect();
                let slug = unique_slug(&slugify(&name), &sibling_refs);
                used_top_slugs.push(slug.clone());

                let now = Utc::now();
                let rec = SpaceRowRecord {
                    id: format!("sp_{}", Uuid::new_v4().simple()),
                    org_id: tenant_id.to_string(),
                    name: name.clone(),
                    slug: slug.clone(),
                    parent_id: Some(ws.top_space_id.clone()),
                    dimension_id: Some(dim_row.id.clone()),
                    icon: None,
                    created_at: now,
                };
                self.repo.insert_space_tx(&mut tx, &rec).await?;
                spaces.push(Space {
                    id: rec.id,
                    name,
                    slug,
                    parent_id: rec.parent_id,
                    dimension_id: rec.dimension_id,
                    path: vec![top_ref.clone()],
                    icon: None,
                    created_at: now,
                });
            }
        }

        tx.commit().await?;
        Ok(CreateOrganisationResponse { dimensions, spaces })
    }

    pub async fn get_ai_tool(
        &self,
        tenant_id: &str,
        auth: &AuthContext,
    ) -> Result<AiToolState, OnboardingError> {
        self.space_service
            .ensure_workspace_and_top_space(tenant_id, auth)
            .await?;
        let setup = self.repo.get_onboarding_setup(tenant_id).await?;
        Ok(ai_tool_state_from_row(&setup))
    }

    pub async fn set_ai_tool(
        &self,
        tenant_id: &str,
        auth: &AuthContext,
        req: SetAiToolRequest,
    ) -> Result<AiToolState, OnboardingError> {
        if let Some(snap) = crate::config::try_entitlements_for(tenant_id) {
            snap.require_feature(FeatureKey::Mcp)
                .map_err(EntitlementDenial::from)?;
        }

        let tool = AiTool::parse(&req.tool).ok_or_else(|| SpaceError::Validation {
            code: "invalid_request",
            message: "Unknown AI tool.".to_string(),
        })?;

        self.space_service
            .ensure_workspace_and_top_space(tenant_id, auth)
            .await?;
        let setup = self.repo.set_ai_tool(tenant_id, tool).await?;
        Ok(ai_tool_state_from_row(&setup))
    }

    /// Hook for M6/MCP transport: transitions onboarding AI tool status to `"connected"`.
    pub async fn notify_mcp_connected(
        &self,
        tenant_id: &str,
    ) -> Result<(bool, AiToolState), OnboardingError> {
        let (newly_connected, setup) = self.repo.mark_ai_tool_connected(tenant_id).await?;
        Ok((newly_connected, ai_tool_state_from_row(&setup)))
    }

    pub async fn getting_started(
        &self,
        tenant_id: &str,
        auth: &AuthContext,
    ) -> Result<GettingStarted, OnboardingError> {
        self.space_service
            .ensure_workspace_and_top_space(tenant_id, auth)
            .await?;
        let setup = self.repo.get_onboarding_setup(tenant_id).await?;
        let workflows = self.repo.list_workflow_records(tenant_id).await?;
        let member_count = self.repo.count_members(tenant_id).await?;
        let invitations = self.repo.list_invitations(tenant_id).await?;

        let first = workflows.first();
        let first_id = first.map(|w| w.workflow_id.clone());
        let first_step_count = first
            .and_then(|w| w.definition.as_ref())
            .and_then(|d| d.get("steps"))
            .and_then(Value::as_object)
            .map(|s| s.len())
            .unwrap_or(0);

        let invite_detail = if invitations.is_empty() {
            None
        } else {
            let shown: Vec<&str> = invitations
                .iter()
                .take(2)
                .map(|i| i.email.as_str())
                .collect();
            let extra = invitations.len().saturating_sub(shown.len());
            let count_label = if invitations.len() == 1 {
                "1 invitation sent".to_string()
            } else {
                format!("{} invitations sent", invitations.len())
            };
            let suffix = if extra > 0 {
                format!(" and {extra} more")
            } else {
                String::new()
            };
            Some(format!("{count_label} · {}{suffix}", shown.join(", ")))
        };

        let ai_detail = if setup.ai_tool_status == AiToolStatus::Connected {
            setup
                .ai_tool
                .map(|t| format!("Connected to {}", t.display_name()))
        } else {
            None
        };

        Ok(GettingStarted {
            dismissed: setup.getting_started_dismissed,
            items: vec![
                GettingStartedItem {
                    key: GettingStartedKey::FirstWorkflow,
                    state: if first.is_some() {
                        GettingStartedItemState::Done
                    } else {
                        GettingStartedItemState::Open
                    },
                    detail: None,
                    workflow_id: first_id.clone(),
                },
                GettingStartedItem {
                    key: GettingStartedKey::DecideNext,
                    state: if first.is_none() {
                        GettingStartedItemState::Locked
                    } else if first_step_count > 0 {
                        GettingStartedItemState::Done
                    } else {
                        GettingStartedItemState::Open
                    },
                    detail: None,
                    workflow_id: first_id,
                },
                GettingStartedItem {
                    key: GettingStartedKey::AiTool,
                    state: if setup.ai_tool_status == AiToolStatus::Connected {
                        GettingStartedItemState::Done
                    } else {
                        GettingStartedItemState::Open
                    },
                    detail: ai_detail,
                    workflow_id: None,
                },
                GettingStartedItem {
                    key: GettingStartedKey::Invite,
                    state: if member_count > 1 || !invitations.is_empty() {
                        GettingStartedItemState::Done
                    } else {
                        GettingStartedItemState::Open
                    },
                    detail: invite_detail,
                    workflow_id: None,
                },
            ],
        })
    }

    pub async fn dismiss_getting_started(
        &self,
        tenant_id: &str,
        auth: &AuthContext,
    ) -> Result<GettingStarted, OnboardingError> {
        self.space_service
            .ensure_workspace_and_top_space(tenant_id, auth)
            .await?;
        self.repo.dismiss_getting_started(tenant_id).await?;
        self.getting_started(tenant_id, auth).await
    }

    pub async fn suggestions(
        &self,
        tenant_id: &str,
        auth: &AuthContext,
    ) -> Result<SuggestionsResponse, OnboardingError> {
        self.space_service
            .ensure_workspace_and_top_space(tenant_id, auth)
            .await?;
        let setup = self.repo.get_onboarding_setup(tenant_id).await?;

        let canonical = [
            (
                HelpArea::Orders,
                Suggestion {
                    id: "sug_orders".to_string(),
                    area: HelpArea::Orders,
                    name: "Release new orders to the warehouse".to_string(),
                    source: StartSource::App,
                    source_label: "Another app · Shopify".to_string(),
                    app: Some("Shopify".to_string()),
                },
            ),
            (
                HelpArea::Documents,
                Suggestion {
                    id: "sug_documents".to_string(),
                    area: HelpArea::Documents,
                    name: "Read invoices that arrive by email".to_string(),
                    source: StartSource::Email,
                    source_label: "An email".to_string(),
                    app: None,
                },
            ),
            (
                HelpArea::Reconciliation,
                Suggestion {
                    id: "sug_reconciliation".to_string(),
                    area: HelpArea::Reconciliation,
                    name: "Match yesterday's payouts to the books".to_string(),
                    source: StartSource::Schedule,
                    source_label: "A schedule · nightly".to_string(),
                    app: None,
                },
            ),
            (
                HelpArea::Approvals,
                Suggestion {
                    id: "sug_approvals".to_string(),
                    area: HelpArea::Approvals,
                    name: "Ask before paying large bills".to_string(),
                    source: StartSource::Request,
                    source_label: "A request".to_string(),
                    app: None,
                },
            ),
            (
                HelpArea::Support,
                Suggestion {
                    id: "sug_support".to_string(),
                    area: HelpArea::Support,
                    name: "Sort support email and route it".to_string(),
                    source: StartSource::Email,
                    source_label: "An email".to_string(),
                    app: None,
                },
            ),
        ];

        let suggestions = canonical
            .into_iter()
            .filter(|(area, _)| setup.areas.contains(area))
            .map(|(_, s)| s)
            .collect();

        let ai_tool = if setup.ai_tool_status == AiToolStatus::Connected {
            setup.ai_tool
        } else {
            None
        };

        Ok(SuggestionsResponse {
            suggestions,
            ai_tool,
        })
    }
}

async fn patch_setup_with_store(
    store: &impl OnboardingSetupStore,
    tenant_id: &str,
    auth: &AuthContext,
    policy: MembershipPolicy,
    patch: SetupPatch,
) -> Result<SetupState, OnboardingError> {
    let needs_user_management = patch.company.is_some()
        || patch
            .invitations
            .as_ref()
            .is_some_and(|invs| !invs.is_empty());
    if needs_user_management {
        require_user_management_access(auth, policy, &Method::PATCH)?;
    }

    store.ensure_workspace(tenant_id, auth).await?;
    let current = store.get_setup(tenant_id).await?;

    let company_next = if let Some(company) = patch.company {
        let name = company.name.unwrap_or_default().trim().to_string();
        if name.is_empty() || name.chars().count() > 60 {
            return Err(SpaceError::Validation {
                code: "invalid_name",
                message: "Give your company a name.".to_string(),
            }
            .into());
        }
        let description = company.description.unwrap_or_default().trim().to_string();
        Some((name, description))
    } else {
        None
    };

    if let Some(page) = patch.page
        && !(1..=7).contains(&page)
    {
        return Err(SpaceError::Validation {
            code: "invalid_request",
            message: "Page must be between 1 and 7.".to_string(),
        }
        .into());
    }

    let ai_tool_next = if let Some(raw_tool) = patch.ai_tool.as_deref() {
        if let Some(snap) = crate::config::try_entitlements_for(tenant_id) {
            snap.require_feature(FeatureKey::Mcp)
                .map_err(EntitlementDenial::from)?;
        }
        let parsed = AiTool::parse(raw_tool).ok_or_else(|| SpaceError::Validation {
            code: "invalid_request",
            message: "Unknown AI tool.".to_string(),
        })?;
        Some(parsed)
    } else {
        None
    };

    let invitations_next = if let Some(invs) = patch.invitations {
        let mut seen = HashSet::new();
        let mut normalized = Vec::with_capacity(invs.len());
        for inv in invs {
            let raw_email = inv.email.unwrap_or_default();
            let email = raw_email.trim().to_lowercase();
            if !is_valid_email(&email) {
                return Err(SpaceError::Validation {
                    code: "invalid_email",
                    message: format!("{raw_email} is not an email address."),
                }
                .into());
            }
            if !seen.insert(email.clone()) {
                return Err(SpaceError::Validation {
                    code: "duplicate_email",
                    message: format!("{email} is already on the list."),
                }
                .into());
            }
            let role_raw = inv.role.unwrap_or_else(|| "member".to_string());
            let role = MemberRole::parse(&role_raw).ok_or_else(|| SpaceError::Validation {
                code: "invalid_role",
                message: "Pick a role.".to_string(),
            })?;
            let space_id = inv
                .space_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if let Some(sid) = space_id.as_deref()
                && !store.space_exists(tenant_id, sid).await?
            {
                return Err(SpaceError::NotFound("No such space.".to_string()).into());
            }
            normalized.push(SetupInvite {
                email,
                role,
                space_id,
            });
        }
        Some(normalized)
    } else {
        None
    };

    if let Some((ref name, ref description)) = company_next {
        store
            .update_company(tenant_id, auth, name, description)
            .await?;
    }

    let next_page = patch.page.unwrap_or(current.page);
    let next_areas = patch.areas.unwrap_or(current.areas);
    let next_something_else = patch.something_else.unwrap_or(current.something_else);
    let (next_company_name, next_company_description) = match company_next {
        Some((n, d)) => (n, d),
        None => (current.company_name, current.company_description),
    };
    let next_structure = match patch.structure {
        Some(s) => s,
        None => current.structure,
    };
    let next_invitations = invitations_next.unwrap_or(current.staged_invitations);
    let next_dismissed = patch
        .getting_started_dismissed
        .unwrap_or(current.getting_started_dismissed);

    let mut next_ai_tool = current.ai_tool;
    let mut next_ai_status = current.ai_tool_status;
    let mut next_ai_connected_at = current.ai_tool_connected_at;
    if let Some(tool) = ai_tool_next
        && !(current.ai_tool == Some(tool) && current.ai_tool_status == AiToolStatus::Connected)
    {
        next_ai_tool = Some(tool);
        next_ai_status = AiToolStatus::Waiting;
        next_ai_connected_at = None;
    }

    let saved = store
        .save_setup(
            tenant_id,
            next_page,
            &next_areas,
            &next_something_else,
            &next_company_name,
            &next_company_description,
            next_structure,
            &next_invitations,
            current.finished,
            next_dismissed,
            next_ai_tool,
            next_ai_status,
            next_ai_connected_at,
        )
        .await?;

    Ok(setup_state_from_row(saved, None, None))
}

async fn finish_setup_with_store(
    store: &impl OnboardingSetupStore,
    tenant_id: &str,
    auth: &AuthContext,
    policy: MembershipPolicy,
) -> Result<SetupState, OnboardingError> {
    store.ensure_workspace(tenant_id, auth).await?;
    let current = store.get_setup(tenant_id).await?;

    type InviteGroupKey = (String, Option<String>);
    type InviteGroupValue = (MemberRole, Option<String>, Vec<String>);
    let mut groups: BTreeMap<InviteGroupKey, InviteGroupValue> = BTreeMap::new();
    for inv in &current.staged_invitations {
        groups
            .entry((inv.role.as_str().to_string(), inv.space_id.clone()))
            .or_insert_with(|| (inv.role, inv.space_id.clone(), Vec::new()))
            .2
            .push(inv.email.clone());
    }

    let mut invited = 0usize;
    let mut skipped = Vec::new();
    for (_, (role, space_id, emails)) in groups {
        let req = InviteRequest {
            emails: emails.clone(),
            role: role.as_str().to_string(),
            space_id,
        };
        match store.invite(tenant_id, auth, policy, req).await {
            Ok(res) => {
                invited += res.invitations.len();
                skipped.extend(res.skipped);
            }
            Err(PeopleError::PermissionDenied(denial)) => {
                return Err(OnboardingError::PermissionDenied(denial));
            }
            Err(PeopleError::ScopeDenied(denial)) => {
                return Err(OnboardingError::ScopeDenied(denial));
            }
            Err(_) => {
                for email in emails {
                    skipped.push(SkippedInvite {
                        email,
                        reason: SkippedReason::Invalid,
                    });
                }
            }
        }
    }

    let saved = store
        .save_setup(
            tenant_id,
            current.page,
            &current.areas,
            &current.something_else,
            &current.company_name,
            &current.company_description,
            current.structure,
            &[],
            true,
            current.getting_started_dismissed,
            current.ai_tool,
            current.ai_tool_status,
            current.ai_tool_connected_at,
        )
        .await?;

    Ok(setup_state_from_row(saved, Some(invited), Some(skipped)))
}

fn setup_state_from_row(
    row: OnboardingSetupRow,
    invited: Option<usize>,
    skipped: Option<Vec<SkippedInvite>>,
) -> SetupState {
    SetupState {
        page: row.page,
        areas: row.areas,
        something_else: row.something_else,
        company: SetupCompany {
            name: row.company_name,
            description: row.company_description,
        },
        structure: row.structure,
        invitations: row.staged_invitations,
        finished: row.finished,
        invited,
        skipped,
    }
}

fn ai_tool_state_from_row(row: &OnboardingSetupRow) -> AiToolState {
    AiToolState {
        tool: row.ai_tool,
        mcp_address: format!("{}/mcp", workspace_host().trim_end_matches('/')),
        status: row.ai_tool_status,
        connected_at: row.ai_tool_connected_at,
    }
}

#[allow(dead_code)]
pub fn error_json(status: StatusCode, code: &str, message: &str) -> (StatusCode, Json<Value>) {
    (
        status,
        serde_json::to_value(ErrorResponse::with_code(code, message))
            .map(Json)
            .unwrap_or_else(|_| Json(serde_json::json!({}))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use crate::api::dto::people::{Invitation, InviteResponse};
    use crate::auth::AuthMethod;
    use crate::authz::{ApiKeyScope, Role};

    struct MockOnboardingStore {
        row: Mutex<OnboardingSetupRow>,
        dispatched: Mutex<Vec<InviteRequest>>,
    }

    impl MockOnboardingStore {
        fn new(staged_invitations: Vec<SetupInvite>) -> Self {
            Self {
                row: Mutex::new(OnboardingSetupRow {
                    org_id: "acme".to_string(),
                    page: 1,
                    areas: vec![],
                    something_else: String::new(),
                    company_name: String::new(),
                    company_description: String::new(),
                    structure: None,
                    staged_invitations,
                    finished: false,
                    getting_started_dismissed: false,
                    ai_tool: None,
                    ai_tool_status: AiToolStatus::None,
                    ai_tool_connected_at: None,
                    updated_at: Utc::now(),
                }),
                dispatched: Mutex::new(Vec::new()),
            }
        }
    }

    impl OnboardingSetupStore for MockOnboardingStore {
        fn ensure_workspace<'a>(
            &'a self,
            _tenant_id: &'a str,
            _auth: &'a AuthContext,
        ) -> BoxFuture<'a, Result<(), OnboardingError>> {
            Box::pin(async { Ok(()) })
        }

        fn get_setup<'a>(
            &'a self,
            _tenant_id: &'a str,
        ) -> BoxFuture<'a, Result<OnboardingSetupRow, OnboardingError>> {
            Box::pin(async { Ok(self.row.lock().unwrap().clone()) })
        }

        fn space_exists<'a>(
            &'a self,
            _tenant_id: &'a str,
            _space_id: &'a str,
        ) -> BoxFuture<'a, Result<bool, OnboardingError>> {
            Box::pin(async { Ok(true) })
        }

        fn update_company<'a>(
            &'a self,
            _tenant_id: &'a str,
            _auth: &'a AuthContext,
            _name: &'a str,
            _description: &'a str,
        ) -> BoxFuture<'a, Result<(), OnboardingError>> {
            Box::pin(async { Ok(()) })
        }

        fn save_setup<'a>(
            &'a self,
            _tenant_id: &'a str,
            page: i32,
            areas: &'a [HelpArea],
            something_else: &'a str,
            company_name: &'a str,
            company_description: &'a str,
            structure: Option<Structure>,
            staged_invitations: &'a [SetupInvite],
            finished: bool,
            getting_started_dismissed: bool,
            ai_tool: Option<AiTool>,
            ai_tool_status: AiToolStatus,
            ai_tool_connected_at: Option<DateTime<Utc>>,
        ) -> BoxFuture<'a, Result<OnboardingSetupRow, OnboardingError>> {
            let areas = areas.to_vec();
            let something_else = something_else.to_string();
            let company_name = company_name.to_string();
            let company_description = company_description.to_string();
            let staged_invitations = staged_invitations.to_vec();
            Box::pin(async move {
                let mut guard = self.row.lock().unwrap();
                guard.page = page;
                guard.areas = areas;
                guard.something_else = something_else;
                guard.company_name = company_name;
                guard.company_description = company_description;
                guard.structure = structure;
                guard.staged_invitations = staged_invitations;
                guard.finished = finished;
                guard.getting_started_dismissed = getting_started_dismissed;
                guard.ai_tool = ai_tool;
                guard.ai_tool_status = ai_tool_status;
                guard.ai_tool_connected_at = ai_tool_connected_at;
                guard.updated_at = Utc::now();
                Ok(guard.clone())
            })
        }

        fn invite<'a>(
            &'a self,
            _tenant_id: &'a str,
            auth: &'a AuthContext,
            policy: MembershipPolicy,
            req: InviteRequest,
        ) -> BoxFuture<'a, Result<InviteResponse, PeopleError>> {
            Box::pin(async move {
                crate::api::services::people::check_invite_access(auth, policy)?;
                self.dispatched.lock().unwrap().push(req.clone());
                let invitations = req
                    .emails
                    .into_iter()
                    .map(|email| Invitation {
                        id: "inv_1".to_string(),
                        email,
                        role: MemberRole::parse(&req.role).unwrap_or(MemberRole::Member),
                        space_id: req.space_id.clone(),
                        invited_at: Utc::now(),
                        invited_by: Some("Tester".to_string()),
                        expires_at: Utc::now(),
                    })
                    .collect();
                Ok(InviteResponse {
                    invitations,
                    skipped: vec![],
                })
            })
        }
    }

    fn auth_with(role: Role, scope: ApiKeyScope) -> AuthContext {
        let mut auth = AuthContext::new("acme".into(), "u_1".into(), AuthMethod::Jwt);
        auth.role = Some(role);
        auth.api_key_scope = scope;
        auth
    }

    #[tokio::test]
    async fn viewer_can_advance_and_finish_onboarding_without_company_or_invites() {
        let store = MockOnboardingStore::new(vec![]);
        let viewer = auth_with(Role::Viewer, ApiKeyScope::Full);

        let patched = patch_setup_with_store(
            &store,
            "acme",
            &viewer,
            MembershipPolicy::Required,
            SetupPatch {
                page: Some(2),
                areas: Some(vec![HelpArea::Orders]),
                invitations: Some(vec![]),
                ..Default::default()
            },
        )
        .await
        .expect("viewer should patch page/areas/empty invitations");
        assert_eq!(patched.page, 2);
        assert_eq!(patched.areas, vec![HelpArea::Orders]);

        let finished = finish_setup_with_store(&store, "acme", &viewer, MembershipPolicy::Required)
            .await
            .expect("viewer should finish onboarding when no invitations are staged");
        assert!(finished.finished);
        assert_eq!(finished.invited, Some(0));
        assert_eq!(finished.skipped, Some(vec![]));
    }

    #[tokio::test]
    async fn member_and_viewer_cannot_stage_or_dispatch_invitations_or_company() {
        for role in [Role::Member, Role::Viewer] {
            let caller = auth_with(role, ApiKeyScope::Full);
            let store = MockOnboardingStore::new(vec![]);

            // Non-empty invitations rejected with 403 PERMISSION_DENIED (error + code).
            let err = patch_setup_with_store(
                &store,
                "acme",
                &caller,
                MembershipPolicy::Required,
                SetupPatch {
                    invitations: Some(vec![SetupInvitePatch {
                        email: Some("attacker@evil.test".to_string()),
                        role: Some("owner".to_string()),
                        space_id: None,
                    }]),
                    ..Default::default()
                },
            )
            .await
            .expect_err(&format!("{role:?} must be denied non-empty invitations"));
            assert!(matches!(err, OnboardingError::PermissionDenied(_)));
            let resp = err.into_response();
            assert_eq!(resp.status(), StatusCode::FORBIDDEN);
            let bytes = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["success"], false);
            assert_eq!(body["error"], "PERMISSION_DENIED");
            assert_eq!(body["code"], "PERMISSION_DENIED");
            assert!(body["message"].is_string());

            // Company patch rejected with 403 PERMISSION_DENIED.
            let err = patch_setup_with_store(
                &store,
                "acme",
                &caller,
                MembershipPolicy::Required,
                SetupPatch {
                    company: Some(SetupCompanyPatch {
                        name: Some("Acme".to_string()),
                        description: None,
                    }),
                    ..Default::default()
                },
            )
            .await
            .expect_err(&format!("{role:?} must be denied company patch"));
            assert!(matches!(err, OnboardingError::PermissionDenied(_)));

            // Even if invitations were already staged in DB, finish_setup refuses dispatch.
            let seeded_store = MockOnboardingStore::new(vec![SetupInvite {
                email: "attacker@evil.test".to_string(),
                role: MemberRole::Owner,
                space_id: None,
            }]);
            let err =
                finish_setup_with_store(&seeded_store, "acme", &caller, MembershipPolicy::Required)
                    .await
                    .expect_err(&format!(
                        "{role:?} must be denied finish_setup when invitations are staged"
                    ));
            assert!(matches!(err, OnboardingError::PermissionDenied(_)));
            assert!(seeded_store.dispatched.lock().unwrap().is_empty());
            assert!(!seeded_store.row.lock().unwrap().finished);
        }

        // Owner CAN stage and finish invitations.
        let owner = auth_with(Role::Owner, ApiKeyScope::Full);
        let owner_store = MockOnboardingStore::new(vec![]);
        let staged = patch_setup_with_store(
            &owner_store,
            "acme",
            &owner,
            MembershipPolicy::Required,
            SetupPatch {
                invitations: Some(vec![SetupInvitePatch {
                    email: Some("new@acme.test".to_string()),
                    role: Some("member".to_string()),
                    space_id: None,
                }]),
                ..Default::default()
            },
        )
        .await
        .expect("owner should stage invitations");
        assert_eq!(staged.invitations.len(), 1);
        let finished =
            finish_setup_with_store(&owner_store, "acme", &owner, MembershipPolicy::Required)
                .await
                .expect("owner should finish with staged invitations");
        assert!(finished.finished);
        assert_eq!(finished.invited, Some(1));
        assert_eq!(owner_store.dispatched.lock().unwrap().len(), 1);
    }

    #[test]
    fn organisation_suggestion_fixtures_match_spec() {
        let team = OnboardingService::organisation_suggestion("team").unwrap();
        assert_eq!(team.dimensions.len(), 1);
        assert_eq!(team.dimensions[0].key, "function");
        assert_eq!(
            team.dimensions[0].values,
            vec!["Marketing", "Sales", "Operations", "Finance", "Support"]
        );
        assert_eq!(team.note, None);

        let region = OnboardingService::organisation_suggestion("region").unwrap();
        assert_eq!(region.dimensions.len(), 1);
        assert_eq!(region.dimensions[0].key, "region");
        assert_eq!(
            region.dimensions[0].values,
            vec!["EMEA", "DACH", "Nordics", "UK", "Americas"]
        );

        let tr = OnboardingService::organisation_suggestion("team_region").unwrap();
        assert_eq!(tr.dimensions.len(), 2);
        assert_eq!(
            tr.note.as_deref(),
            Some("you can look at Finance in DACH, or all of DACH")
        );

        let client = OnboardingService::organisation_suggestion("client").unwrap();
        assert_eq!(client.dimensions[0].key, "client");
        assert_eq!(
            client.dimensions[0].values,
            vec!["Client one", "Client two", "Internal"]
        );

        assert!(matches!(
            OnboardingService::organisation_suggestion("clean"),
            Err(SpaceError::NotFound(_))
        ));
        assert!(matches!(
            OnboardingService::organisation_suggestion("unknown"),
            Err(SpaceError::NotFound(_))
        ));
    }

    #[test]
    fn parse_organisation_dimensions_rejects_too_many_with_422_validation() {
        let dims = vec![
            CreateOrganisationDimension {
                key: "d1".into(),
                name: "D1".into(),
                noun: "d1".into(),
                none_label: "No d1".into(),
                values: vec!["A".into()],
            },
            CreateOrganisationDimension {
                key: "d2".into(),
                name: "D2".into(),
                noun: "d2".into(),
                none_label: "No d2".into(),
                values: vec!["B".into()],
            },
            CreateOrganisationDimension {
                key: "d3".into(),
                name: "D3".into(),
                noun: "d3".into(),
                none_label: "No d3".into(),
                values: vec!["C".into()],
            },
        ];
        let err = OnboardingService::parse_organisation_dimensions("acme", &dims)
            .expect_err("more than 2 dimensions must be rejected");
        let resp = err.into_response();
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
}

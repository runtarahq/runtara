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

/// Configured operational limits for a workspace (`None` means unlimited).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceLimitsDto {
    pub max_concurrent_executions: Option<u32>,
    pub api_requests_per_minute: Option<u32>,
    pub compilations_per_hour: Option<u32>,
    pub workflow_calls_per_minute: Option<u32>,
    pub max_workflows: Option<u32>,
    pub max_api_keys: Option<u32>,
}

impl From<&crate::limits::TenantLimits> for WorkspaceLimitsDto {
    fn from(limits: &crate::limits::TenantLimits) -> Self {
        Self {
            max_concurrent_executions: limits.max_concurrent_executions,
            api_requests_per_minute: limits.api_requests_per_minute,
            compilations_per_hour: limits.compilations_per_hour,
            workflow_calls_per_minute: limits.workflow_calls_per_minute,
            max_workflows: limits.max_workflows,
            max_api_keys: limits.max_api_keys,
        }
    }
}

/// Live resource usage counts for a workspace.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceUsageDto {
    pub workflows: u64,
    pub api_keys: u64,
    pub active_executions: u64,
}

/// Read-only workspace operational limits and current usage.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceLimitsResponse {
    pub limits: WorkspaceLimitsDto,
    pub usage: WorkspaceUsageDto,
    pub managed_by: String,
}

/// Read-only list of configured platform OAuth apps allowed for this workspace (no secrets).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PlatformOAuthAppsResponse {
    pub apps: Vec<runtara_connections::oauth_apps::OAuthAppSummary>,
    pub managed_by: String,
}

/// Per-user workspace preferences.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UserPreferences {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_space_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub studio_default_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_density: Option<bool>,
}

/// Patch payload for per-user workspace preferences.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpdateUserPreferencesRequest {
    #[serde(default)]
    pub theme: Option<Option<String>>,
    #[serde(default)]
    pub timezone: Option<Option<String>>,
    #[serde(default)]
    pub default_space_id: Option<Option<String>>,
    #[serde(default)]
    pub studio_default_mode: Option<Option<String>>,
    #[serde(default)]
    pub compact_density: Option<Option<bool>>,
}

impl UserPreferences {
    /// Apply a patch and validate allowed values.
    pub fn apply_patch(
        mut self,
        patch: UpdateUserPreferencesRequest,
    ) -> Result<Self, &'static str> {
        if let Some(theme) = patch.theme {
            if let Some(ref val) = theme
                && !matches!(val.as_str(), "system" | "light" | "dark")
            {
                return Err("Theme must be 'system', 'light', or 'dark'.");
            }
            self.theme = theme;
        }
        if let Some(timezone) = patch.timezone {
            if let Some(ref val) = timezone {
                let trimmed = val.trim();
                if trimmed.is_empty() || trimmed.len() > 64 {
                    return Err("Timezone must be between 1 and 64 characters.");
                }
                self.timezone = Some(trimmed.to_string());
            } else {
                self.timezone = None;
            }
        }
        if let Some(space_id) = patch.default_space_id {
            if let Some(ref val) = space_id {
                let trimmed = val.trim();
                if trimmed.is_empty() || trimmed.len() > 128 {
                    return Err("Default space ID must be between 1 and 128 characters.");
                }
                self.default_space_id = Some(trimmed.to_string());
            } else {
                self.default_space_id = None;
            }
        }
        if let Some(mode) = patch.studio_default_mode {
            if let Some(ref val) = mode
                && !matches!(val.as_str(), "visual" | "split" | "code")
            {
                return Err("Studio default mode must be 'visual', 'split', or 'code'.");
            }
            self.studio_default_mode = mode;
        }
        if let Some(compact) = patch.compact_density {
            self.compact_density = compact;
        }
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_preferences_patch_validates_fields() {
        let prefs = UserPreferences::default()
            .apply_patch(UpdateUserPreferencesRequest {
                theme: Some(Some("dark".into())),
                timezone: Some(Some("Europe/Warsaw".into())),
                studio_default_mode: Some(Some("visual".into())),
                compact_density: Some(Some(true)),
                ..Default::default()
            })
            .expect("valid patch");
        assert_eq!(prefs.theme.as_deref(), Some("dark"));
        assert_eq!(prefs.timezone.as_deref(), Some("Europe/Warsaw"));
        assert_eq!(prefs.studio_default_mode.as_deref(), Some("visual"));
        assert_eq!(prefs.compact_density, Some(true));

        assert!(
            prefs
                .clone()
                .apply_patch(UpdateUserPreferencesRequest {
                    theme: Some(Some("neon".into())),
                    ..Default::default()
                })
                .is_err()
        );
        assert!(
            prefs
                .apply_patch(UpdateUserPreferencesRequest {
                    studio_default_mode: Some(Some("invalid".into())),
                    ..Default::default()
                })
                .is_err()
        );
    }
}

//! Onboarding DTOs (§3.7, §3.9 AI tool, §4 compat).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use utoipa::ToSchema;

use crate::api::dto::people::{MemberRole, SkippedInvite};
use crate::api::dto::spaces::{Dimension, Space};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum HelpArea {
    Orders,
    Documents,
    Reconciliation,
    Approvals,
    Support,
    Other,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Structure {
    Team,
    Region,
    TeamRegion,
    Client,
    Clean,
}

impl Structure {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Team => "team",
            Self::Region => "region",
            Self::TeamRegion => "team_region",
            Self::Client => "client",
            Self::Clean => "clean",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "team" => Some(Self::Team),
            "region" => Some(Self::Region),
            "team_region" => Some(Self::TeamRegion),
            "client" => Some(Self::Client),
            "clean" => Some(Self::Clean),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum AiTool {
    Claude,
    Chatgpt,
    Grok,
    Mistral,
    Gemini,
    Other,
}

impl AiTool {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Chatgpt => "chatgpt",
            Self::Grok => "grok",
            Self::Mistral => "mistral",
            Self::Gemini => "gemini",
            Self::Other => "other",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "claude" => Some(Self::Claude),
            "chatgpt" => Some(Self::Chatgpt),
            "grok" => Some(Self::Grok),
            "mistral" => Some(Self::Mistral),
            "gemini" => Some(Self::Gemini),
            "other" => Some(Self::Other),
            _ => None,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Chatgpt => "ChatGPT",
            Self::Grok => "Grok",
            Self::Mistral => "Mistral",
            Self::Gemini => "Gemini",
            Self::Other => "your AI tool",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum AiToolStatus {
    None,
    Waiting,
    Connected,
}

impl AiToolStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Waiting => "waiting",
            Self::Connected => "connected",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "none" => Some(Self::None),
            "waiting" => Some(Self::Waiting),
            "connected" => Some(Self::Connected),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SetupInvite {
    pub email: String,
    pub role: MemberRole,
    pub space_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SetupInvitePatch {
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub space_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SetupCompany {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SetupCompanyPatch {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SetupState {
    pub page: i32,
    pub areas: Vec<HelpArea>,
    pub something_else: String,
    pub company: SetupCompany,
    pub structure: Option<Structure>,
    pub invitations: Vec<SetupInvite>,
    pub finished: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invited: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<Vec<SkippedInvite>>,
}

/// Reads a field that is present, `null` included, as `Some`, so that with
/// `#[serde(default)]` an absent field and an explicit `null` differ.
pub(crate) fn deserialize_some<'de, T, D>(deserializer: D) -> Result<Option<T>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SetupPatch {
    pub page: Option<i32>,
    pub areas: Option<Vec<HelpArea>>,
    pub something_else: Option<String>,
    pub company: Option<SetupCompanyPatch>,
    #[serde(default, deserialize_with = "deserialize_some")]
    pub structure: Option<Option<Structure>>,
    pub invitations: Option<Vec<SetupInvitePatch>>,
    pub ai_tool: Option<String>,
    pub getting_started_dismissed: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SuggestedDimension {
    pub key: String,
    pub name: String,
    pub noun: String,
    pub none_label: String,
    pub label: String,
    pub values: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OrganisationSuggestion {
    pub structure: Structure,
    pub dimensions: Vec<SuggestedDimension>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreateOrganisationDimension {
    pub key: String,
    pub name: String,
    pub noun: String,
    pub none_label: String,
    #[serde(default)]
    pub values: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreateOrganisationRequest {
    pub structure: Structure,
    #[serde(default)]
    pub dimensions: Vec<CreateOrganisationDimension>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreateOrganisationResponse {
    pub dimensions: Vec<Dimension>,
    pub spaces: Vec<Space>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AiToolState {
    pub tool: Option<AiTool>,
    pub mcp_address: String,
    pub status: AiToolStatus,
    #[schema(value_type = Option<String>)]
    pub connected_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SetAiToolRequest {
    pub tool: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GettingStartedKey {
    FirstWorkflow,
    DecideNext,
    AiTool,
    Invite,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum GettingStartedItemState {
    Open,
    Done,
    Locked,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct GettingStartedItem {
    pub key: GettingStartedKey,
    pub state: GettingStartedItemState,
    pub detail: Option<String>,
    pub workflow_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct GettingStarted {
    pub dismissed: bool,
    pub items: Vec<GettingStartedItem>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum StartSource {
    App,
    Email,
    Schedule,
    Request,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Suggestion {
    pub id: String,
    pub area: HelpArea,
    pub name: String,
    pub source: StartSource,
    pub source_label: String,
    pub app: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SuggestionsResponse {
    pub suggestions: Vec<Suggestion>,
    pub ai_tool: Option<AiTool>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_patch_distinguishes_absent_vs_null_structure_and_setup_state_skips_optional_fields() {
        let absent: SetupPatch = serde_json::from_str(r#"{"page": 2}"#).unwrap();
        assert_eq!(absent.page, Some(2));
        assert!(absent.structure.is_none());

        let cleared: SetupPatch = serde_json::from_str(r#"{"structure": null}"#).unwrap();
        assert_eq!(cleared.structure, Some(None));

        let set: SetupPatch = serde_json::from_str(r#"{"structure": "team_region"}"#).unwrap();
        assert_eq!(set.structure, Some(Some(Structure::TeamRegion)));

        let state = SetupState {
            page: 1,
            areas: vec![HelpArea::Orders],
            something_else: String::new(),
            company: SetupCompany {
                name: String::new(),
                description: String::new(),
            },
            structure: None,
            invitations: vec![],
            finished: false,
            invited: None,
            skipped: None,
        };
        let v = serde_json::to_value(&state).unwrap();
        let obj = v.as_object().unwrap();
        assert!(!obj.contains_key("invited"));
        assert!(!obj.contains_key("skipped"));
        assert_eq!(obj.get("structure"), Some(&serde_json::Value::Null));
    }
}

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;

use super::executions::QueryExecutionsRequest;
pub use crate::api::services::workflow_runtime::{
    DecisionAnswerDto, DecisionAnswerOptionDto, DecisionAnsweredDto, DecisionAssigneeDto,
    DecisionDeadlineDto, DecisionDto, DecisionFactDto,
};

#[derive(Debug, Clone, Deserialize, Serialize, ToSchema, Default)]
#[serde(rename_all = "camelCase")]
pub struct OperationsQueuesQuery {
    #[serde(default, rename = "for")]
    pub for_whom: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, ToSchema, Default)]
#[serde(rename_all = "camelCase")]
pub struct QueryOperationRequests {
    #[serde(default)]
    pub workflow_id: Option<String>,
    #[serde(default)]
    pub action_key: Option<String>,
    #[serde(default)]
    pub query: Option<QueryExecutionsRequest>,
    #[serde(default, rename = "for")]
    pub for_whom: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub question: Option<String>,
    #[serde(default)]
    pub filters: BTreeMap<String, Value>,
    #[serde(default)]
    pub sort: Option<String>,
}

impl QueryOperationRequests {
    pub fn is_legacy_query(&self) -> bool {
        self.for_whom.is_none()
            && self.status.is_none()
            && self.question.is_none()
            && self.filters.is_empty()
            && self.sort.is_none()
            && (self.workflow_id.is_some() || self.action_key.is_some() || self.query.is_some())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DecisionFactSchemaDto {
    pub key: String,
    pub label: String,
    #[serde(rename = "type")]
    pub fact_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DecisionQuestionDto {
    pub key: String,
    pub question: String,
    pub workflow_id: String,
    pub workflow_name: String,
    pub space_path: String,
    pub open: i64,
    pub oldest_at: DateTime<Utc>,
    pub facts: Vec<DecisionFactSchemaDto>,
    pub answers: Vec<DecisionAnswerOptionDto>,
    pub can_edit: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DecisionQuestionsResponseDto {
    pub items: Vec<DecisionQuestionDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct InboxCountsDto {
    pub me: i64,
    pub team: i64,
    /// Every open decision in the workspace.
    #[serde(default)]
    pub all: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DecisionsResponseDto {
    pub items: Vec<DecisionDto>,
    pub counts: InboxCountsDto,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AnswerManyItemDto {
    #[serde(alias = "requestId")]
    pub decision_id: String,
    pub value: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, Default)]
#[serde(rename_all = "camelCase")]
pub struct SubmitBatchRequestDto {
    #[serde(default)]
    pub answers: Vec<AnswerManyItemDto>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub operation_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BatchInvalidItemDto {
    pub decision_id: String,
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AnswerManyResultDto {
    pub answered: Vec<DecisionDto>,
    pub already_answered: Vec<DecisionDto>,
    pub invalid: Vec<BatchInvalidItemDto>,
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OperationRequest {
    pub instance_id: String,
    pub workflow_id: String,
    pub used_version: i32,
    pub run_label: Option<String>,
    pub request_id: String,
    pub action_key: String,
    pub requested_at: DateTime<Utc>,
    pub deadline: Option<DateTime<Utc>>,
    pub input_schema: Option<Value>,
    pub context: Value,
    pub label: String,
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<Value>,
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OperationRequestPage {
    pub content: Vec<OperationRequest>,
    pub total_elements: i64,
    pub total_pages: i64,
    pub number: i32,
    pub size: i32,
    pub first: bool,
    pub last: bool,
    pub number_of_elements: usize,
}

#[derive(Debug, Serialize, ToSchema, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationQueue {
    pub workflow_id: String,
    pub workflow_name: String,
    pub action_key: String,
    pub name: String,
    pub count: i64,
    /// Current version metadata for display. Answer forms always use request schemas.
    pub state_schema: Value,
}

/// Generic presentation choices. No domain-specific types or transformations.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OperationViewConfig {
    pub name: String,
    pub workflow: String,
    #[serde(default)]
    pub columns: Vec<String>,
    #[serde(default, rename = "where")]
    pub filter: OperationViewFilter,
    #[serde(default)]
    pub roles: OperationViewRoles,
    #[serde(default)]
    pub answers: OperationViewAnswers,
    #[serde(default)]
    pub formats: std::collections::BTreeMap<String, OperationDisplayFormat>,
    #[serde(default)]
    pub labels: std::collections::BTreeMap<String, String>,
    pub sort: Option<super::executions::StateSortDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OperationViewFilter {
    pub open_request: Option<String>,
    #[serde(default)]
    pub state: Vec<super::executions::StateFilterDto>,
    pub status: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OperationViewRoles {
    pub key: Option<String>,
    pub stage: Option<String>,
    pub due: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OperationViewAnswers {
    pub inline: Option<String>,
    #[serde(default)]
    pub bulk: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OperationDisplayFormat {
    pub kind: Option<OperationDisplayKind>,
    pub decimals: Option<u8>,
    pub prefix: Option<String>,
    pub suffix: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum OperationDisplayKind {
    Text,
    Number,
    Date,
    Datetime,
    Relative,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SaveOperationView {
    pub configuration: OperationViewConfig,
    /// Required when editing; a stale revision is rejected instead of losing edits.
    pub revision: Option<i32>,
}
#[derive(Debug, Serialize, ToSchema, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct SavedOperationView {
    pub id: String,
    #[sqlx(json)]
    pub configuration: OperationViewConfig,
    pub revision: i32,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OperationErrorSummary {
    pub severity: Option<String>,
    pub code: Option<String>,
    pub category: Option<String>,
    pub message: String,
    pub retryable: Option<bool>,
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OperationProcess {
    pub workflow_id: String,
    pub name: String,
    pub state_schema: Value,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operation_request_page_serializes_page_metadata() {
        let page = OperationRequestPage {
            content: vec![],
            total_elements: 0,
            total_pages: 0,
            number: 0,
            size: 10,
            first: true,
            last: true,
            number_of_elements: 0,
        };
        let val = serde_json::to_value(page).unwrap();
        let obj = val.as_object().unwrap();
        for key in [
            "content",
            "number",
            "size",
            "totalElements",
            "totalPages",
            "first",
            "last",
            "numberOfElements",
        ] {
            assert!(obj.contains_key(key), "missing {key}");
        }
    }
}

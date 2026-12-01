//! DTOs for Live SSE Stream and Client Topic Subscriptions (§3.8).

use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

/// Query parameters for `GET /api/live/stream`.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub struct LiveStreamQuery {
    /// Required client tab/connection identifier.
    #[serde(default)]
    pub client_id: Option<String>,
    /// Optional fallback cursor when `Last-Event-ID` header is absent.
    #[serde(default)]
    pub last_event_id: Option<String>,
}

/// Request body for `PUT /api/live/clients/{clientId}/topics`.
#[derive(Debug, Clone, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SetTopicsRequest {
    #[serde(default)]
    pub topics: Vec<String>,
}

/// Response payload for `PUT /api/live/clients/{clientId}/topics`.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TopicsResponse {
    pub topics: Vec<String>,
    pub cursor: String,
}

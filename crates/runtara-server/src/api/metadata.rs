//! Metadata API endpoints.

use axum::{
    extract::Query,
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::{IntoParams, ToSchema};

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct LlmModelsQuery {
    /// Provider or connection integration ID: "bedrock" (default), "aws_credentials",
    /// "bedrock_api_key", "openai", "openai_api_key", "gemini", "gemini_api_key",
    /// "anthropic", "anthropic_api_key", "mistral", "mistral_api_key", "openai_compatible".
    pub provider: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct LlmModelInfo {
    pub provider: String,
    pub model_name: String,
    pub model_id: String,
    pub recommended_for_ai_agent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lifecycle_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_modalities: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_modalities: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_converse: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_system_prompt: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_tool_use: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_structured_output: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct LlmModelsCatalogResponse {
    pub generated_at: Option<String>,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    pub models: Vec<LlmModelInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct LlmModelsErrorResponse {
    pub error: String,
    pub models: Vec<LlmModelInfo>,
}

fn catalog_response(catalog: Value) -> LlmModelsCatalogResponse {
    serde_json::from_value(catalog).expect("embedded LLM model catalog matches schema")
}

/// Get static LLM model metadata, for choosing the model a workflow calls.
#[utoipa::path(
    get,
    path = "/api/runtime/metadata/llm-models",
    params(LlmModelsQuery),
    responses(
        (status = 200, description = "Curated LLM models for the requested provider", body = LlmModelsCatalogResponse),
        (status = 400, description = "Unsupported LLM provider", body = LlmModelsErrorResponse)
    ),
    tag = "metadata",
    security(("bearer_auth" = []))
)]
pub async fn get_llm_models_handler(Query(query): Query<LlmModelsQuery>) -> Response {
    match query.provider.as_deref().unwrap_or("bedrock") {
        "bedrock" | "aws_credentials" | "bedrock_api_key" => (
            StatusCode::OK,
            Json(catalog_response(
                runtara_ai::providers::bedrock_models::catalog_json(),
            )),
        )
            .into_response(),
        "openai" | "openai_api_key" => (
            StatusCode::OK,
            Json(catalog_response(
                runtara_ai::providers::openai_models::catalog_json(),
            )),
        )
            .into_response(),
        "gemini" | "gemini_api_key" => (
            StatusCode::OK,
            Json(catalog_response(
                runtara_ai::providers::gemini_models::catalog_json(),
            )),
        )
            .into_response(),
        "anthropic" | "anthropic_api_key" => (
            StatusCode::OK,
            Json(catalog_response(
                runtara_ai::providers::anthropic_models::catalog_json(),
            )),
        )
            .into_response(),
        "mistral" | "mistral_api_key" => (
            StatusCode::OK,
            Json(catalog_response(
                runtara_ai::providers::mistral_models::catalog_json(),
            )),
        )
            .into_response(),
        // A generic OpenAI-compatible API's models are its operator's: none
        // are listed, and a call names its model.
        "openai_compatible" => (
            StatusCode::OK,
            Json(LlmModelsCatalogResponse {
                generated_at: None,
                source: "an OpenAI-compatible API lists no models here".to_string(),
                region: None,
                models: Vec::new(),
            }),
        )
            .into_response(),
        other => (
            StatusCode::BAD_REQUEST,
            Json(LlmModelsErrorResponse {
                error: format!("Unsupported LLM provider: {}", other),
                models: Vec::new(),
            }),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn every_supported_provider_catalog_deserializes_cleanly() {
        for (provider, expect_non_empty) in [
            (None, true),
            (Some("bedrock"), true),
            (Some("aws_credentials"), true),
            (Some("bedrock_api_key"), true),
            (Some("openai"), true),
            (Some("openai_api_key"), true),
            (Some("gemini"), true),
            (Some("gemini_api_key"), true),
            (Some("anthropic"), true),
            (Some("anthropic_api_key"), true),
            (Some("mistral"), true),
            (Some("mistral_api_key"), true),
            (Some("openai_compatible"), false),
        ] {
            let response = get_llm_models_handler(Query(LlmModelsQuery {
                provider: provider.map(ToOwned::to_owned),
            }))
            .await;
            assert_eq!(
                response.status(),
                StatusCode::OK,
                "provider={provider:?} should return 200 OK"
            );
            let body = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
                .await
                .unwrap();
            let parsed: LlmModelsCatalogResponse = serde_json::from_slice(&body)
                .unwrap_or_else(|e| panic!("provider={provider:?} failed to deserialize: {e}"));
            assert!(!parsed.source.is_empty());
            if expect_non_empty {
                assert!(
                    !parsed.models.is_empty(),
                    "provider={provider:?} should return non-empty models"
                );
            } else {
                assert!(parsed.models.is_empty());
            }
        }
    }

    #[tokio::test]
    async fn unknown_provider_returns_bad_request_error_shape() {
        let response = get_llm_models_handler(Query(LlmModelsQuery {
            provider: Some("unknown-provider".to_string()),
        }))
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap();
        let parsed: LlmModelsErrorResponse = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed.error, "Unsupported LLM provider: unknown-provider");
        assert!(parsed.models.is_empty());
    }
}

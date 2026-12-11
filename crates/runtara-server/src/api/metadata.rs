//! Metadata API endpoints.

use axum::{extract::Query, http::StatusCode, response::Json};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug, Deserialize)]
pub struct LlmModelsQuery {
    pub provider: Option<String>,
}

/// Get static LLM model metadata for AI Agent configuration.
pub async fn get_llm_models_handler(
    Query(query): Query<LlmModelsQuery>,
) -> (StatusCode, Json<Value>) {
    match query.provider.as_deref().unwrap_or("bedrock") {
        "bedrock" | "aws_credentials" => {
            let catalog = runtara_ai::providers::bedrock_models::catalog_json();
            (StatusCode::OK, Json(catalog))
        }
        "openai" | "openai_api_key" => {
            let catalog = runtara_ai::providers::openai_models::catalog_json();
            (StatusCode::OK, Json(catalog))
        }
        "gemini" | "gemini_api_key" => {
            let catalog = runtara_ai::providers::gemini_models::catalog_json();
            (StatusCode::OK, Json(catalog))
        }
        "anthropic" | "anthropic_api_key" => {
            let catalog = runtara_ai::providers::anthropic_models::catalog_json();
            (StatusCode::OK, Json(catalog))
        }
        other => (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": format!("Unsupported LLM provider: {}", other),
                "models": []
            })),
        ),
    }
}

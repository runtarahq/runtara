//! Metadata API endpoints.

use axum::{extract::Query, http::StatusCode, response::Json};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug, Deserialize)]
pub struct LlmModelsQuery {
    pub provider: Option<String>,
}

/// Get static LLM model metadata, for choosing the model a workflow calls.
pub async fn get_llm_models_handler(
    Query(query): Query<LlmModelsQuery>,
) -> (StatusCode, Json<Value>) {
    match query.provider.as_deref().unwrap_or("bedrock") {
        "bedrock" | "aws_credentials" | "bedrock_api_key" => {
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
        "mistral" | "mistral_api_key" => {
            let catalog = runtara_ai::providers::mistral_models::catalog_json();
            (StatusCode::OK, Json(catalog))
        }
        // A generic OpenAI-compatible API's models are its operator's: none
        // are listed, and a call names its model.
        "openai_compatible" => (
            StatusCode::OK,
            Json(json!({
                "generatedAt": null,
                "source": "an OpenAI-compatible API lists no models here",
                "models": []
            })),
        ),
        other => (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": format!("Unsupported LLM provider: {}", other),
                "models": []
            })),
        ),
    }
}

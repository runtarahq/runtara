// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Per-provider default model identifiers.
//!
//! Single source of truth for the model used when a workflow or capability
//! omits `model`. Every runtime fallback in this crate and in the agent
//! crates references these constants; the catalog-membership tests below
//! keep them from drifting away from the model registries served to the UI.

/// Default Amazon Bedrock model for AI Agent and agent-capability calls.
/// An inference profile: Bedrock serves current Claude models through one
/// (`global.` routes to any region with capacity), and refuses their plain
/// ids on demand.
pub const DEFAULT_BEDROCK_MODEL: &str = "global.anthropic.claude-sonnet-4-6";

/// Default Google Gemini model for AI Agent and agent-capability calls. Not the
/// newest Flash: Google's capacity for `gemini-3.8-flash` is short enough that
/// a call left on the default would often fail with a 503.
pub const DEFAULT_GEMINI_MODEL: &str = "gemini-3.6-flash";

/// Default Anthropic model for AI Agent and agent-capability calls.
pub const DEFAULT_ANTHROPIC_MODEL: &str = "claude-sonnet-5-5";

/// Default Mistral model, for a `mistral_api_key` connection served by the
/// OpenAI-compatible implementation.
pub const DEFAULT_MISTRAL_MODEL: &str = "mistral-large-latest";

/// Default OpenAI model for text/chat completion calls.
pub const DEFAULT_OPENAI_MODEL: &str = "gpt-5.5";

/// Default OpenAI model for structured-output calls, where a smaller,
/// cheaper model is the deliberate choice.
pub const DEFAULT_OPENAI_MINI_MODEL: &str = "gpt-5.4-mini";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::{
        anthropic_models, bedrock_models, gemini_models, mistral_models, openai_models,
    };
    use serde_json::Value;

    fn assert_recommended(catalog: &Value, model_id: &str) {
        let entry = catalog["models"]
            .as_array()
            .expect("catalog has a models array")
            .iter()
            .find(|m| m["modelId"] == model_id)
            .unwrap_or_else(|| panic!("default model {model_id} is missing from the catalog"));
        assert_eq!(
            entry["recommendedForAiAgent"], true,
            "default model {model_id} is in the catalog but not recommended"
        );
    }

    /// A catalog that did not parse would be served empty: each embedded one
    /// must parse, and list models.
    #[test]
    fn every_embedded_catalog_parses_and_lists_models() {
        for (name, json) in [
            ("openai", openai_models::OPENAI_MODELS_JSON),
            ("anthropic", anthropic_models::ANTHROPIC_MODELS_JSON),
            ("gemini", gemini_models::GEMINI_MODELS_JSON),
            ("mistral", mistral_models::MISTRAL_MODELS_JSON),
            ("bedrock", bedrock_models::BEDROCK_MODELS_JSON),
        ] {
            let catalog: Value =
                serde_json::from_str(json).unwrap_or_else(|e| panic!("{name}: {e}"));
            let models = catalog["models"].as_array().expect(name);
            assert!(!models.is_empty(), "{name}");
            for model in models {
                assert!(model["modelId"].is_string(), "{name}: {model}");
                assert!(
                    model["recommendedForAiAgent"].is_boolean(),
                    "{name}: {model}"
                );
            }
        }
    }

    #[test]
    fn bedrock_default_is_in_catalog_and_recommended() {
        assert_recommended(&bedrock_models::catalog_json(), DEFAULT_BEDROCK_MODEL);
    }

    #[test]
    fn anthropic_default_is_in_catalog_and_recommended() {
        assert_recommended(&anthropic_models::catalog_json(), DEFAULT_ANTHROPIC_MODEL);
    }

    #[test]
    fn mistral_default_is_in_catalog_and_recommended() {
        assert_recommended(&mistral_models::catalog_json(), DEFAULT_MISTRAL_MODEL);
    }

    #[test]
    fn gemini_default_is_in_catalog_and_recommended() {
        assert_recommended(&gemini_models::catalog_json(), DEFAULT_GEMINI_MODEL);
    }

    #[test]
    fn openai_defaults_are_in_catalog_and_recommended() {
        let catalog = openai_models::catalog_json();
        assert_recommended(&catalog, DEFAULT_OPENAI_MODEL);
        assert_recommended(&catalog, DEFAULT_OPENAI_MINI_MODEL);
    }
}

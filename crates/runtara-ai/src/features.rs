// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! What each AI connection can do.
//!
//! One table answers, for every AI integration and feature, whether a call
//! may be made. A capability asks it before calling a provider, and fails
//! with the same error for any provider and feature it rules out: nothing is
//! emulated. Agent metadata is built from it too, so a catalog says which
//! connections each capability takes.
//!
//! A generic OpenAI-compatible API is not ruled out of anything: what it
//! offers only its operator knows, and it answers for itself.

/// A thing a provider may or may not do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Feature {
    /// Text and chat completion, with tools and structured output.
    Chat,
    /// Describe an image (`vision-to-text`).
    VisionToText,
    /// Text embeddings (`embed-text`).
    Embeddings,
    /// Generate an image from text (`image-generation`).
    ImageGeneration,
    /// Edit or vary an image (`vision-to-image`).
    ImageEditing,
    /// Analyze a PDF or document via native provider document blocks (`analyze-document`).
    Document,
}

impl Feature {
    pub const ALL: [Feature; 6] = [
        Feature::Chat,
        Feature::VisionToText,
        Feature::Embeddings,
        Feature::ImageGeneration,
        Feature::ImageEditing,
        Feature::Document,
    ];

    /// The name a caller sees in an error.
    pub fn name(self) -> &'static str {
        match self {
            Feature::Chat => "chat",
            Feature::VisionToText => "vision-to-text",
            Feature::Embeddings => "embed-text",
            Feature::ImageGeneration => "image-generation",
            Feature::ImageEditing => "vision-to-image",
            Feature::Document => "analyze-document",
        }
    }
}

/// Every AI integration, in the order catalogs list them.
pub const AI_INTEGRATIONS: &[&str] = &[
    "openai_api_key",
    "mistral_api_key",
    "openai_compatible",
    "aws_credentials",
    "bedrock_api_key",
    "gemini_api_key",
    "anthropic_api_key",
];

/// Whether a connection of `integration_id` may be asked for `feature`, with
/// `model` (`None`: the connection's default model for it).
pub fn supports(integration_id: &str, feature: Feature, model: Option<&str>) -> bool {
    use Feature::*;
    // Bedrock is the same models whichever way the account signs in.
    let integration_id = match integration_id {
        "bedrock_api_key" => "aws_credentials",
        other => other,
    };
    match (integration_id, feature) {
        ("openai_api_key", _) | ("openai_compatible", _) | ("gemini_api_key", _) => true,
        ("mistral_api_key", Chat | VisionToText | Embeddings) => true,
        ("mistral_api_key", ImageGeneration | ImageEditing | Document) => false,
        ("anthropic_api_key", Chat | VisionToText | Document) => true,
        ("anthropic_api_key", Embeddings | ImageGeneration | ImageEditing) => false,
        // Bedrock: vision and native documents are Claude's and Nova's, and
        // Claude has no embeddings. Inference profiles (`us.anthropic.claude-...`)
        // name the same models. Images are not served: the Stability models the
        // image calls were written for are retired, and Nova Canvas, Bedrock's
        // image model now, speaks a request of its own.
        ("aws_credentials", VisionToText | Document) => model.is_none_or(is_bedrock_vision),
        ("aws_credentials", Embeddings) => model.is_none_or(|model| !model.contains("anthropic.")),
        ("aws_credentials", Chat) => true,
        ("aws_credentials", ImageGeneration | ImageEditing) => false,
        _ => false,
    }
}

/// Whether any model of the connection may be asked for `feature`: what a
/// catalog says of a capability.
pub fn supported_by_connection(integration_id: &str, feature: Feature) -> bool {
    match (integration_id, feature) {
        // Bedrock rules vision and embeddings out per model, not per
        // connection.
        (
            "aws_credentials" | "bedrock_api_key",
            Feature::VisionToText | Feature::Embeddings | Feature::Document,
        ) => true,
        _ => supports(integration_id, feature, None),
    }
}

/// The integrations whose connections a capability for `feature` takes.
pub fn integrations_supporting(feature: Feature) -> Vec<&'static str> {
    AI_INTEGRATIONS
        .iter()
        .copied()
        .filter(|integration| supported_by_connection(integration, feature))
        .collect()
}

/// The Bedrock models that read images: Claude, and Amazon Nova but for
/// Micro, which reads text alone. An inference profile (`eu.`, `global.`)
/// names the same model.
fn is_bedrock_vision(model: &str) -> bool {
    model.contains("anthropic.claude")
        || (model.contains("amazon.nova-") && !model.contains("micro"))
}

/// The embedding model a call on a connection of `integration_id` uses when
/// it names none. `None` when there is no default (or no embeddings).
pub fn default_embedding_model(integration_id: &str) -> Option<&'static str> {
    match integration_id {
        "openai_api_key" => Some("text-embedding-3-small"),
        "mistral_api_key" => Some("mistral-embed"),
        "aws_credentials" | "bedrock_api_key" => Some("amazon.titan-embed-text-v2:0"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bedrock_vision_is_claude_s_and_nova_s_but_micro() {
        for model in [
            "anthropic.claude-sonnet-4-6",
            "global.anthropic.claude-sonnet-4-6",
            "eu.amazon.nova-lite-v1:0",
            "amazon.nova-pro-v1:0",
        ] {
            assert!(
                supports("aws_credentials", Feature::VisionToText, Some(model)),
                "{model}"
            );
        }
        for model in [
            "amazon.nova-micro-v1:0",
            "amazon.titan-text-express-v1",
            "meta.llama3-8b-instruct-v1:0",
        ] {
            assert!(
                !supports("aws_credentials", Feature::VisionToText, Some(model)),
                "{model}"
            );
        }
    }

    /// A Bedrock API key reaches the same models as an AWS access key.
    #[test]
    fn a_bedrock_api_key_can_do_what_aws_credentials_can() {
        for feature in [
            Feature::Chat,
            Feature::VisionToText,
            Feature::Embeddings,
            Feature::ImageGeneration,
            Feature::ImageEditing,
        ] {
            for model in [
                None,
                Some("amazon.titan-embed-text-v2:0"),
                Some("anthropic.claude-sonnet-4-6"),
            ] {
                assert_eq!(
                    supports("bedrock_api_key", feature, model),
                    supports("aws_credentials", feature, model),
                    "{feature:?} {model:?}"
                );
            }
        }
        assert_eq!(
            default_embedding_model("bedrock_api_key"),
            default_embedding_model("aws_credentials")
        );
        assert_eq!(
            crate::provider::provider_for_integration("bedrock_api_key"),
            Some(crate::provider::PROVIDER_BEDROCK)
        );
        assert_eq!(
            crate::provider::default_model_for_integration("bedrock_api_key"),
            crate::provider::default_model_for_integration("aws_credentials")
        );
    }

    #[test]
    fn every_ai_integration_chats() {
        for integration in AI_INTEGRATIONS {
            assert!(supports(integration, Feature::Chat, None), "{integration}");
        }
    }

    #[test]
    fn what_a_provider_cannot_do_is_ruled_out() {
        for (integration, feature) in [
            ("anthropic_api_key", Feature::Embeddings),
            ("anthropic_api_key", Feature::ImageGeneration),
            ("anthropic_api_key", Feature::ImageEditing),
            ("mistral_api_key", Feature::ImageGeneration),
            ("mistral_api_key", Feature::ImageEditing),
            ("sqs_credentials", Feature::Chat),
        ] {
            assert!(
                !supports(integration, feature, None),
                "{integration} {feature:?}"
            );
        }
    }

    #[test]
    fn bedrock_rules_features_out_per_model() {
        assert!(supports("aws_credentials", Feature::VisionToText, None));
        assert!(supports(
            "aws_credentials",
            Feature::VisionToText,
            Some("us.anthropic.claude-sonnet-4-6")
        ));
        assert!(!supports(
            "aws_credentials",
            Feature::VisionToText,
            Some("amazon.nova-micro-v1:0")
        ));
        assert!(!supports(
            "aws_credentials",
            Feature::Embeddings,
            Some("anthropic.claude-sonnet-4-6")
        ));
        assert!(supports(
            "aws_credentials",
            Feature::Embeddings,
            Some("cohere.embed-english-v3")
        ));
        assert!(supported_by_connection(
            "aws_credentials",
            Feature::VisionToText
        ));
        for integration in ["aws_credentials", "bedrock_api_key"] {
            for feature in [Feature::ImageGeneration, Feature::ImageEditing] {
                assert!(
                    !supports(integration, feature, None),
                    "{integration} {feature:?}"
                );
                assert!(
                    !supported_by_connection(integration, feature),
                    "{integration} {feature:?}"
                );
            }
        }
    }

    #[test]
    fn a_catalog_lists_the_connections_a_feature_takes() {
        assert_eq!(
            integrations_supporting(Feature::ImageGeneration),
            ["openai_api_key", "openai_compatible", "gemini_api_key"]
        );
        assert_eq!(integrations_supporting(Feature::Chat), AI_INTEGRATIONS);
    }

    #[test]
    fn every_ai_integration_is_one_a_provider_serves() {
        for integration in AI_INTEGRATIONS {
            assert!(
                crate::provider::provider_for_integration(integration).is_some(),
                "{integration}"
            );
        }
    }
}

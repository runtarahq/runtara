// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Statically compiled connection descriptors shared by host and WASM metadata consumers.

use runtara_dsl::agent_meta::ConnectionTypeMeta;

pub static CONNECTION_TYPES: &[&ConnectionTypeMeta] = &[
    &crate::extractors::http_api_key::__CONNECTION_META_HttpApiKeyParams,
    &crate::extractors::http_bearer::__CONNECTION_META_HttpBearerParams,
    &crate::extractors::http_basic::__CONNECTION_META_HttpBasicParams,
    &crate::extractors::http_mtls::__CONNECTION_META_HttpMtlsParams,
    &crate::extractors::connection_types::__CONNECTION_META_OpenAiApiKeyParams,
    &crate::extractors::connection_types::__CONNECTION_META_AwsCredentialsParams,
    &crate::extractors::connection_types::__CONNECTION_META_TelegramBotParams,
    &crate::extractors::connection_types::__CONNECTION_META_SlackBotParams,
    &crate::extractors::connection_types::__CONNECTION_META_MicrosoftEntraClientCredentialsParams,
    &crate::extractors::connection_types::__CONNECTION_META_HttpOAuth2ClientCredentialsParams,
    &crate::extractors::connection_types::__CONNECTION_META_HttpOAuth2AuthorizationCodeParams,
    &crate::extractors::connection_types::__CONNECTION_META_MailgunParams,
    &crate::extractors::connection_types::__CONNECTION_META_PostgresDatabaseParams,
    &crate::extractors::connection_types::__CONNECTION_META_SftpConnectionParams,
    &crate::extractors::connection_types::__CONNECTION_META_S3CompatibleParams,
    &crate::extractors::connection_types::__CONNECTION_META_GcsParams,
    &crate::extractors::connection_types::__CONNECTION_META_GeminiApiKeyParams,
    &crate::extractors::connection_types::__CONNECTION_META_AnthropicApiKeyParams,
    &crate::extractors::connection_types::__CONNECTION_META_BedrockApiKeyParams,
    &crate::extractors::connection_types::__CONNECTION_META_MistralApiKeyParams,
    &crate::extractors::connection_types::__CONNECTION_META_OpenAiCompatibleParams,
    &crate::extractors::connection_types::__CONNECTION_META_McpConnectionParams,
];

#[cfg(test)]
mod tests {
    use runtara_dsl::agent_meta::summary_problems;

    /// Every compiled connection type has a plain summary for a person
    /// choosing it, apart from the description AI agents read; and every
    /// field summary is plain too.
    #[test]
    fn every_compiled_type_has_a_plain_summary() {
        let mut problems = Vec::new();
        for meta in super::CONNECTION_TYPES {
            match meta.summary {
                None => problems.push(format!("{} has no summary", meta.integration_id)),
                Some(summary) => problems.extend(
                    summary_problems(summary)
                        .into_iter()
                        .map(|p| format!("{}'s summary {p}", meta.integration_id)),
                ),
            }
            for field in meta.fields {
                if let Some(summary) = field.summary {
                    problems.extend(
                        summary_problems(summary).into_iter().map(|p| {
                            format!("{}.{}'s summary {p}", meta.integration_id, field.name)
                        }),
                    );
                }
            }
        }
        assert!(problems.is_empty(), "{problems:#?}");
    }
}

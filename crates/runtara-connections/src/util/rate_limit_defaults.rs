//! Default rate limit configurations per connection type (integration_id)
//!
//! These defaults are applied when creating a connection that has no explicit
//! rate_limit_config. They are also exposed via the connection types API
//! so the frontend can show the defaults in the UI.
//!
//! Defaults are keyed on the *target provider/API*, not the credential-flow
//! `integration_id`: two credential flows that hit the same API (e.g. AWS
//! credentials vs a Bedrock API key) share one default. A declared connection
//! type states its own (`rateLimit` in its declaration).
//!
//! Every `integration_id` listed in `HTTP_INTEGRATION_IDS`
//! (i.e. its egress flows through the internal proxy where `check_rate_limit`
//! runs) MUST be either given a default here or listed in [`RATE_LIMIT_OPT_OUT`].
//! The `every_http_extractor_has_a_default_or_explicit_opt_out` test enforces
//! this, so a newly-registered integration can never silently ship unlimited.

use crate::types::RateLimitConfigDto;

/// `integration_id`s that intentionally have **no** default rate limit.
///
/// Listed explicitly (rather than falling through to `None`) so the coverage
/// test can distinguish "deliberately unlimited" from "forgot to decide".
pub const RATE_LIMIT_OPT_OUT: &[&str] = &[
    // Generic HTTP connections: the target API and its limits are unknown, so a
    // default would surprise-throttle legitimate high-throughput integrations.
    // Honesty about the unprotected state is handled in the UI, not a covert
    // backstop (see SYN-495).
    "http_api_key",
    "http_basic",
    "http_bearer",
    "http_mtls",
    "http_oauth2_client_credentials",
    // Any OpenAI-compatible API: a local model server or a gateway, whose
    // limits only its operator knows.
    "openai_compatible",
    "http_oauth2_authorization_code",
    // Arbitrary user-provided MCP server — target limits unknowable.
    "mcp",
    // OAuth client-credentials token-mint endpoint only; the throttled Graph/API
    // calls ride other connections, so a limit here would throttle auth, not the
    // workload.
    "microsoft_entra_client_credentials",
];

/// Get the default rate limit configuration for a given integration_id.
///
/// Returns `None` for connection types where rate limiting doesn't apply
/// (e.g., database connections), where egress does not traverse the proxy
/// (e.g., postgres, presigned object-store URLs), or where the target API's
/// limits are unknown (see [`RATE_LIMIT_OPT_OUT`]).
pub fn get_default_rate_limit_config(integration_id: &str) -> Option<RateLimitConfigDto> {
    // A type declared whole says its own.
    if let Some(declared) = crate::declared::find(integration_id) {
        return declared.rate_limit();
    }
    // A connection type an agent declared inherits its base's default.
    if let Some(derived) = crate::derived::find(integration_id) {
        return get_default_rate_limit_config(derived.base.integration_id);
    }
    match integration_id {
        // OpenAI API: tiered rate limits vary by model and account tier.
        // 5 req/s with burst of 10 is a safe starting point for most tiers.
        "openai_api_key" => Some(RateLimitConfigDto {
            requests_per_second: 5,
            burst_size: 10,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        // Google Gemini: limits vary by model and billing tier, and the free tier
        // sits well below paid ones. 2 req/s with burst of 5 keeps a paid project
        // comfortable; a free-tier 429 is still retried.
        "gemini_api_key" => Some(RateLimitConfigDto {
            requests_per_second: 2,
            burst_size: 5,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        // Mistral: La Plateforme's limits are per workspace and tier; its free
        // tier allows about one request a second. A 429 is retried.
        "mistral_api_key" => Some(RateLimitConfigDto {
            requests_per_second: 1,
            burst_size: 3,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        // Anthropic: limits are per organization and usage tier, in requests
        // and tokens per minute. 2 req/s with a burst of 5 sits inside the
        // lower tiers; a 429 is retried after the wait it names.
        "anthropic_api_key" => Some(RateLimitConfigDto {
            requests_per_second: 2,
            burst_size: 5,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        // AWS Bedrock: per-model invocation throttling, the same whichever
        // way the account signs in. 2 req/s with burst of 5 is conservative
        // for most models.
        "aws_credentials" | "bedrock_api_key" => Some(RateLimitConfigDto {
            requests_per_second: 2,
            burst_size: 5,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        // Mailgun: per-plan sending/API limits vary; 5 req/s with burst 10 is a
        // conservative floor that suits transactional sending without 429s.
        "mailgun" => Some(RateLimitConfigDto {
            requests_per_second: 5,
            burst_size: 10,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_openai_defaults() {
        let config = get_default_rate_limit_config("openai_api_key").unwrap();
        assert_eq!(config.requests_per_second, 5);
        assert_eq!(config.burst_size, 10);
    }

    #[test]
    fn test_aws_defaults() {
        let config = get_default_rate_limit_config("aws_credentials").unwrap();
        assert_eq!(config.requests_per_second, 2);
        assert_eq!(config.burst_size, 5);
    }

    #[test]
    fn test_mistral_defaults() {
        let config = get_default_rate_limit_config("mistral_api_key").unwrap();
        assert_eq!(config.requests_per_second, 1);
        assert_eq!(config.burst_size, 3);
    }

    #[test]
    fn test_bedrock_api_key_defaults() {
        let config = get_default_rate_limit_config("bedrock_api_key").unwrap();
        assert_eq!(config.requests_per_second, 2);
        assert_eq!(config.burst_size, 5);
    }

    #[test]
    fn test_anthropic_defaults() {
        let config = get_default_rate_limit_config("anthropic_api_key").unwrap();
        assert_eq!(config.requests_per_second, 2);
        assert_eq!(config.burst_size, 5);
    }

    #[test]
    fn test_gemini_defaults() {
        let config = get_default_rate_limit_config("gemini_api_key").unwrap();
        assert_eq!(config.requests_per_second, 2);
        assert_eq!(config.burst_size, 5);
    }

    #[test]
    fn test_mailgun_defaults() {
        let config = get_default_rate_limit_config("mailgun").unwrap();
        assert_eq!(config.requests_per_second, 5);
        assert_eq!(config.burst_size, 10);
    }

    #[test]
    fn test_no_defaults_for_non_proxy_types() {
        // Native socket / presigned egress never traverses the proxy, so a
        // rate_limit_config could not be enforced even if set.
        assert!(get_default_rate_limit_config("unknown-integration").is_none());
        assert!(get_default_rate_limit_config("postgres").is_none());
        assert!(get_default_rate_limit_config("sftp").is_none());
    }

    #[test]
    fn test_opt_out_types_return_none() {
        for id in RATE_LIMIT_OPT_OUT {
            assert!(
                get_default_rate_limit_config(id).is_none(),
                "opt-out id '{id}' must not also have a default",
            );
        }
    }

    #[test]
    fn test_unknown_integration_returns_none() {
        assert!(get_default_rate_limit_config("nonexistent").is_none());
    }

    /// Every default must be enforceable: a positive refill rate, and a burst
    /// capacity at least as large as the refill rate. (`requests_per_second == 0`
    /// is treated as "no limit" by the limiter, so it would be a silent bypass.)
    #[test]
    fn test_all_defaults_are_enforceable() {
        for id in crate::extractors::get_http_extractor_ids() {
            if let Some(cfg) = get_default_rate_limit_config(id) {
                assert!(
                    cfg.requests_per_second >= 1,
                    "{id}: requests_per_second must be >= 1 (0 silently disables enforcement)",
                );
                assert!(
                    cfg.burst_size >= cfg.requests_per_second,
                    "{id}: burst_size ({}) must be >= requests_per_second ({})",
                    cfg.burst_size,
                    cfg.requests_per_second,
                );
            }
        }
    }

    /// Opt-out entries must be real, currently-registered HTTP extractor ids —
    /// guards against typos and stale entries drifting out of sync.
    #[test]
    fn test_opt_out_entries_are_registered_extractors() {
        let registered = crate::extractors::get_http_extractor_ids();
        for id in RATE_LIMIT_OPT_OUT {
            assert!(
                registered.contains(id),
                "RATE_LIMIT_OPT_OUT entry '{id}' is not a registered HTTP extractor id \
                 (typo, or the extractor was removed) — remove it from the allowlist",
            );
        }
    }

    /// The core guarantee of SYN-493: every connection type whose egress flows
    /// through the proxy (where `check_rate_limit` runs) must have an explicit
    /// disposition — either a default or a deliberate opt-out. A new integration
    /// can never silently land with unlimited egress.
    #[test]
    fn every_http_extractor_has_a_default_or_explicit_opt_out() {
        // A type declared whole decides its own when it is validated.
        for id in crate::extractors::get_http_extractor_ids()
            .into_iter()
            .filter(|id| crate::declared::find(id).is_none())
        {
            let has_default = get_default_rate_limit_config(id).is_some();
            let opted_out = RATE_LIMIT_OPT_OUT.contains(&id);
            assert!(
                has_default ^ opted_out,
                "integration_id '{id}': must have EITHER a rate-limit default OR be on \
                 RATE_LIMIT_OPT_OUT (exactly one, never both/neither). A new HTTP integration \
                 was registered without deciding its rate-limit default — add one in \
                 get_default_rate_limit_config or, if the target's limits are genuinely \
                 unknowable, add it to RATE_LIMIT_OPT_OUT with a rationale.",
            );
        }
    }
}

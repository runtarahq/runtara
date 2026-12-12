//! Default rate limit configurations per connection type (integration_id)
//!
//! These defaults are applied when creating a connection that has no explicit
//! rate_limit_config. They are also exposed via the connection types API
//! so the frontend can show the defaults in the UI.
//!
//! Defaults are keyed on the *target provider/API*, not the credential-flow
//! `integration_id`: two credential flows that hit the same API (e.g. Shopify
//! `access_token` vs `client_credentials`, or HubSpot `private_app` vs
//! `access_token`) share one default.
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
/// (e.g., postgres, presigned S3/Azure), or where the target API's
/// limits are unknown (see [`RATE_LIMIT_OPT_OUT`]).
pub fn get_default_rate_limit_config(integration_id: &str) -> Option<RateLimitConfigDto> {
    // A connection type an agent declared inherits its base's default.
    if let Some(derived) = crate::derived::find(integration_id) {
        return get_default_rate_limit_config(derived.base.integration_id);
    }
    match integration_id {
        // Shopify Admin API: bucket-based throttling (~50 cost points/sec for GraphQL).
        // 2 req/s with burst of 4 is conservative and avoids 429s. Both credential
        // flows hit the same Admin API.
        "shopify_access_token" | "shopify_client_credentials" => Some(RateLimitConfigDto {
            requests_per_second: 2,
            burst_size: 4,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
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
        // Stripe API: ~100 req/s in live mode (25 in test). 20 req/s with burst 40
        // is well under the live cap and avoids tripping the limiter on bursts.
        "stripe_api_key" => Some(RateLimitConfigDto {
            requests_per_second: 20,
            burst_size: 40,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        // HubSpot: ~100 requests / 10s for most private-app & OAuth tiers (=10/s),
        // plus daily caps. 8 req/s with burst 15 stays under the rolling window.
        // Both credential flows hit the same CRM API.
        "hubspot_access_token" | "hubspot_private_app" => Some(RateLimitConfigDto {
            requests_per_second: 8,
            burst_size: 15,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        // QuickBooks Online: Intuit throttles the Accounting API at ~500 requests
        // per minute per realm (=8/s) with a concurrent-request cap of 10. 8 req/s
        // with burst 15 sits at the documented rate without tripping the burst.
        // Both the typed `quickbooks` agent and http steps bound to the connection
        // share this budget, since the limiter is keyed on the connection.
        "quickbooks_online" => Some(RateLimitConfigDto {
            requests_per_second: 8,
            burst_size: 15,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        // Xero: 60 calls a minute per organisation per app, 5 at once, under a
        // daily cap that depends on the app's plan. 1 req/s keeps to the
        // minute limit, and a burst of 5 lets a run's few calls in a row through
        // without each waiting for the limiter: a refused step is parked and
        // retried by the wake scheduler, seconds later. Only a minute of
        // back-to-back calls can go 5 over Xero's 60, which Xero answers with a
        // 429 and Retry-After, retried like any other.
        "xero_oauth" => Some(RateLimitConfigDto {
            requests_per_second: 1,
            burst_size: 5,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        // FreshBooks publishes no numbers, but answers its limits in
        // `x-ratelimit-*` headers: 600 reads and 250 writes a minute, counted
        // apart, most likely per login or app rather than per connection.
        // This limiter counts one connection's reads and writes together:
        // 4 req/s with a burst of 8 lets one connection make at most 248 a
        // minute, under the write limit. Connections that share a login can
        // go over it together; FreshBooks' 429s are retried.
        "freshbooks_oauth" => Some(RateLimitConfigDto {
            requests_per_second: 4,
            burst_size: 8,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        // Zoho CRM: credits per rolling 24 hours (5,000 on the Free edition, more
        // per user on paid ones) and a cap on concurrent calls per edition, 5 to
        // 25 (Free and Developer allow the fewest). 2 req/s with a burst of 5
        // starts no more than 5 calls at once; the limiter does not count calls
        // still in flight, so slow ones (a COQL query, a batch) can go over the
        // cap, which Zoho answers with a 429, retried after its wait.
        "zoho_crm_oauth" => Some(RateLimitConfigDto {
            requests_per_second: 2,
            burst_size: 5,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        // eBay: each Sell API has a daily call limit per application (Inventory
        // 2,000,000, Fulfillment's orders 100,000, Account 25,000), and eBay
        // publishes no per-second one. A per-second limiter cannot enforce a
        // daily quota: 5 req/s with a burst of 10 only spaces one connection's
        // calls out, so that at full rate it takes more than an hour to use up
        // the smallest quota. A 429 is retried after its wait, a few times.
        "ebay_oauth" => Some(RateLimitConfigDto {
            requests_per_second: 5,
            burst_size: 10,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        // Dropbox: no fixed per-second limits published; Dropbox throttles per
        // user dynamically and answers 429 (too_many_requests or folder lock
        // contention too_many_write_operations) with Retry-After. 5 req/s with
        // burst 10 keeps one connection modest without tripping write-lock
        // contention on normal workflows, and 429s are retried.
        "dropbox_oauth" => Some(RateLimitConfigDto {
            requests_per_second: 5,
            burst_size: 10,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        // Pipedrive: API-token requests are limited per token over a 2-second
        // window, from 20 per window on the Essential plan up to 120 on Enterprise.
        // 5 req/s with burst 10 can never exceed 20 in any 2-second window.
        "pipedrive_api_token" => Some(RateLimitConfigDto {
            requests_per_second: 5,
            burst_size: 10,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        // Zendesk Support API: limited per account per minute, from 200 requests
        // on the Team plan up to 2500 on Enterprise Plus (legacy Essential
        // accounts get 10 and need a lower limit on the connection). 3 req/s with
        // burst 10 allows at most 190 in any minute.
        "zendesk_client_credentials" => Some(RateLimitConfigDto {
            requests_per_second: 3,
            burst_size: 10,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        // Jira: API-token traffic has no hourly quota, only burst limits of 50 to
        // 100 requests/s per endpoint and, on one issue, 20 writes per 2 seconds
        // and 100 per 30 seconds. 5 req/s with burst 10 stays within 20 in any
        // 2 seconds; a long run of writes to one issue relies on the 429 retry.
        "jira_api_token" => Some(RateLimitConfigDto {
            requests_per_second: 5,
            burst_size: 10,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        // UPS: each app has a throttle limit UPS does not publish; over it, the
        // API answers 429 (error 10429). 5 req/s with burst 10 is a conservative
        // floor for order-volume tracking and label creation.
        "ups_client_credentials" => Some(RateLimitConfigDto {
            requests_per_second: 5,
            burst_size: 10,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        // PayPal: no published fixed limits; it answers a burst it will not take
        // with 429 RATE_LIMIT_REACHED. 5 req/s with a burst of 10 keeps one
        // connection modest, and a 429 is retried after its wait.
        "paypal_client_credentials" => Some(RateLimitConfigDto {
            requests_per_second: 5,
            burst_size: 10,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        // Braintree publishes no request limit; the one it enforces answers a
        // RESOURCE_LIMIT error. PayPal's 5 req/s with burst 10 for its sister.
        "braintree_api_keys" => Some(RateLimitConfigDto {
            requests_per_second: 5,
            burst_size: 10,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        // Twilio enforces REST concurrency limits (100 concurrent requests per
        // account) and per-sender messaging throughput, answering overload with
        // HTTP 429 (code 20429) + Retry-After. 10 req/s with burst 20 stays
        // well inside the concurrency ceiling while retrying any 429 cleanly.
        "twilio_credentials" => Some(RateLimitConfigDto {
            requests_per_second: 10,
            burst_size: 20,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        // Zapier Workflow / public APIs limit traffic to 60 requests per minute
        // per IP (150 req/min per partner) with a 60-second cooldown on 429.
        // 1 req/s with burst 3 stays under the per-minute ceiling while retrying
        // any 429 after its cooldown.
        "zapier_client_credentials" => Some(RateLimitConfigDto {
            requests_per_second: 1,
            burst_size: 3,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        // Shippo: limits are per minute and per endpoint. Live tokens get 500 writes
        // and 50 list reads, test tokens 50 and 10. 5 req/s with burst 10 stays under
        // the live write limit; heavy listing or a test token relies on the 429 retry.
        "shippo_api_token" => Some(RateLimitConfigDto {
            requests_per_second: 5,
            burst_size: 10,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        // BigCommerce: the quota is the store's, shared by every app that calls
        // it: 150 requests per 30 s on Growth and Core, 450 on Scale. 4 req/s
        // with burst 10 leaves the smallest plans room for the store's other
        // apps; a 429 is retried after the quota's reset time.
        "bigcommerce_api_token" => Some(RateLimitConfigDto {
            requests_per_second: 4,
            burst_size: 10,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        // Magento sets no API limit of its own, and a store is often one
        // server that also serves its shoppers: a product or an order save
        // takes it a good part of a second. 5 req/s with burst 10 keeps a
        // workflow from crowding them out; a 429 from something in front of
        // the store is retried.
        "magento_access_token" => Some(RateLimitConfigDto {
            requests_per_second: 5,
            burst_size: 10,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        // WooCommerce sets no API limit either, and a store is WordPress on a
        // PHP server that also serves its shoppers: the same 5 req/s with
        // burst 10 as Magento, and a 429 from a host's own limiter is retried.
        "woocommerce_api_key" => Some(RateLimitConfigDto {
            requests_per_second: 5,
            burst_size: 10,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        // Shopware sets no Admin API limit (only its token endpoint's, 10 in 10
        // seconds and then a growing wait, which a cached token stays under),
        // and a store is a PHP server that also serves its shoppers: the same
        // 5 req/s with burst 10 as Magento and WooCommerce.
        "shopware_client_credentials" => Some(RateLimitConfigDto {
            requests_per_second: 5,
            burst_size: 10,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        // PrestaShop 9 sets no Admin API rate limit of its own, and a store is
        // a PHP server that also serves its shoppers: the same conservative
        // 5 req/s with burst 10 as Magento, WooCommerce and Shopware, retrying
        // any 429 from a reverse proxy or host limiter.
        "prestashop_client_credentials" => Some(RateLimitConfigDto {
            requests_per_second: 5,
            burst_size: 10,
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
        // SendGrid: Mail Send supports high throughput, while Templates and
        // Marketing Contacts/Lists enforce tighter per-second caps (as low as
        // 3–10 req/s on search/list endpoints). 5 req/s with burst 10 keeps
        // mixed workflows under those caps and retries any 429 automatically.
        "sendgrid_api_key" => Some(RateLimitConfigDto {
            requests_per_second: 5,
            burst_size: 10,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        // Freshdesk API v2 enforces per-account minute buckets: 50/min on trial,
        // 100/min on Growth, 400/min on Pro, and 700/min on Enterprise.
        // 1 req/s with burst 5 stays safe even on Growth/trial accounts and
        // retries 429s using Retry-After.
        "freshdesk_api_key" => Some(RateLimitConfigDto {
            requests_per_second: 1,
            burst_size: 5,
            retry_on_limit: true,
            max_retries: 3,
            max_wait_ms: 60000,
        }),
        // Asana enforces per-token minute limits: 150 req/min on Free workspaces
        // (1,500 req/min on paid plans), with a tighter 60 req/min cap on search.
        // 2 req/s with burst 5 allows at most 125 requests in any minute, staying
        // under the Free tier cap while retrying any 429 with Retry-After. Both
        // credential flows hit the same Asana API.
        "asana_access_token" | "asana_oauth" => Some(RateLimitConfigDto {
            requests_per_second: 2,
            burst_size: 5,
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
    fn test_shopify_defaults() {
        let config = get_default_rate_limit_config("shopify_access_token").unwrap();
        assert_eq!(config.requests_per_second, 2);
        assert_eq!(config.burst_size, 4);
        assert!(config.retry_on_limit);
        assert_eq!(config.max_retries, 3);
        assert_eq!(config.max_wait_ms, 60000);
    }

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
    fn test_stripe_defaults() {
        let config = get_default_rate_limit_config("stripe_api_key").unwrap();
        assert_eq!(config.requests_per_second, 20);
        assert_eq!(config.burst_size, 40);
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
    fn test_pipedrive_defaults() {
        let config = get_default_rate_limit_config("pipedrive_api_token").unwrap();
        assert_eq!(config.requests_per_second, 5);
        assert_eq!(config.burst_size, 10);
    }

    #[test]
    fn test_zendesk_defaults_stay_under_the_team_plan() {
        let config = get_default_rate_limit_config("zendesk_client_credentials").unwrap();
        // At most burst + rate × 60 requests in any minute; Team allows 200.
        assert!(config.burst_size + config.requests_per_second * 60 <= 200);
    }

    #[test]
    fn test_jira_defaults_stay_under_the_per_issue_write_limit() {
        let config = get_default_rate_limit_config("jira_api_token").unwrap();
        // At most burst + rate × 2 requests in any 2 seconds; one issue allows 20.
        assert!(config.burst_size + config.requests_per_second * 2 <= 20);
        assert!(config.retry_on_limit);
    }

    #[test]
    fn test_ups_defaults_retry_on_429() {
        let config = get_default_rate_limit_config("ups_client_credentials").unwrap();
        assert_eq!(config.requests_per_second, 5);
        assert_eq!(config.burst_size, 10);
        assert!(config.retry_on_limit);
    }

    #[test]
    fn test_paypal_defaults_retry_on_429() {
        let config = get_default_rate_limit_config("paypal_client_credentials").unwrap();
        assert_eq!(config.requests_per_second, 5);
        assert_eq!(config.burst_size, 10);
        assert!(config.retry_on_limit);
    }

    #[test]
    fn test_zapier_defaults_stay_near_the_minute_limit() {
        let config = get_default_rate_limit_config("zapier_client_credentials").unwrap();
        assert_eq!(config.requests_per_second, 1);
        assert_eq!(config.burst_size, 3);
        assert!(config.retry_on_limit);
    }

    #[test]
    fn test_xero_defaults_stay_near_the_minute_limit() {
        let config = get_default_rate_limit_config("xero_oauth").unwrap();
        // At most burst + rate × 60 requests in any minute; Xero allows 60, and
        // the few over it are 429s that are retried. The burst is Xero's limit
        // on concurrent calls.
        assert_eq!(config.requests_per_second, 1);
        assert!(config.burst_size <= 5);
        assert!(config.burst_size + config.requests_per_second * 60 <= 65);
        assert!(config.retry_on_limit);
    }

    #[test]
    fn test_freshbooks_defaults_keep_one_connection_under_the_write_limit() {
        let config = get_default_rate_limit_config("freshbooks_oauth").unwrap();
        // At most burst + rate × 60 requests in any minute from one
        // connection; FreshBooks allows 250 writes a minute (and 600 reads),
        // and the limiter counts both.
        assert!(config.burst_size + config.requests_per_second * 60 <= 250);
        assert!(config.retry_on_limit);
    }

    #[test]
    fn test_zoho_crm_defaults_start_no_more_calls_at_once_than_the_lowest_cap() {
        let config = get_default_rate_limit_config("zoho_crm_oauth").unwrap();
        // Zoho's Free and Developer editions allow 5 calls at once; a burst of
        // at most 5 starts no more than that together.
        assert!(config.burst_size <= 5);
        assert!(config.requests_per_second <= 5);
        assert!(config.retry_on_limit);
    }

    #[test]
    fn test_ebay_defaults_take_over_an_hour_to_use_up_the_smallest_daily_quota() {
        let config = get_default_rate_limit_config("ebay_oauth").unwrap();
        // At its full rate, one connection needs more than an hour to use up
        // the smallest Sell API quota (Account, 25,000 calls a day); the
        // limiter does not count calls per day.
        assert!(config.requests_per_second * 3600 <= 25_000);
        assert!(config.retry_on_limit);
    }

    #[test]
    fn test_dropbox_defaults_stay_conservative() {
        let config = get_default_rate_limit_config("dropbox_oauth").unwrap();
        assert!(config.requests_per_second <= 10);
        assert!(config.burst_size <= 15);
        assert!(config.retry_on_limit);
    }

    #[test]
    fn test_shippo_defaults_stay_under_the_live_write_limit() {
        let config = get_default_rate_limit_config("shippo_api_token").unwrap();
        // At most burst + rate × 60 requests in any minute; live writes allow 500.
        assert!(config.burst_size + config.requests_per_second * 60 <= 500);
        assert!(config.retry_on_limit);
    }

    #[test]
    fn test_bigcommerce_defaults_stay_under_the_smallest_plans_quota() {
        let config = get_default_rate_limit_config("bigcommerce_api_token").unwrap();
        // At most burst + rate × 30 requests in any 30 s; Growth and Core allow 150.
        assert!(config.burst_size + config.requests_per_second * 30 < 150);
        assert!(config.retry_on_limit);
    }

    #[test]
    fn test_magento_defaults() {
        let config = get_default_rate_limit_config("magento_access_token").unwrap();
        assert_eq!(config.requests_per_second, 5);
        assert_eq!(config.burst_size, 10);
        assert!(config.retry_on_limit);
    }

    #[test]
    fn test_braintree_defaults() {
        let config = get_default_rate_limit_config("braintree_api_keys").unwrap();
        assert_eq!(config.requests_per_second, 5);
        assert_eq!(config.burst_size, 10);
        assert!(config.retry_on_limit);
    }

    #[test]
    fn test_woocommerce_defaults() {
        let config = get_default_rate_limit_config("woocommerce_api_key").unwrap();
        assert_eq!(config.requests_per_second, 5);
        assert_eq!(config.burst_size, 10);
        assert!(config.retry_on_limit);
    }

    #[test]
    fn test_shopware_defaults() {
        let config = get_default_rate_limit_config("shopware_client_credentials").unwrap();
        assert_eq!(config.requests_per_second, 5);
        assert_eq!(config.burst_size, 10);
        assert!(config.retry_on_limit);
    }

    #[test]
    fn test_prestashop_defaults() {
        let config = get_default_rate_limit_config("prestashop_client_credentials").unwrap();
        assert_eq!(config.requests_per_second, 5);
        assert_eq!(config.burst_size, 10);
        assert!(config.retry_on_limit);
    }

    #[test]
    fn test_hubspot_defaults() {
        let config = get_default_rate_limit_config("hubspot_access_token").unwrap();
        assert_eq!(config.requests_per_second, 8);
        assert_eq!(config.burst_size, 15);
    }

    #[test]
    fn test_mailgun_defaults() {
        let config = get_default_rate_limit_config("mailgun").unwrap();
        assert_eq!(config.requests_per_second, 5);
        assert_eq!(config.burst_size, 10);
    }

    /// Credential flows that hit the same target API must share a default.
    #[test]
    fn test_same_api_credential_flows_share_a_default() {
        assert_eq!(
            get_default_rate_limit_config("shopify_access_token"),
            get_default_rate_limit_config("shopify_client_credentials"),
        );
        assert_eq!(
            get_default_rate_limit_config("hubspot_access_token"),
            get_default_rate_limit_config("hubspot_private_app"),
        );
        assert_eq!(
            get_default_rate_limit_config("asana_access_token"),
            get_default_rate_limit_config("asana_oauth"),
        );
    }

    #[test]
    fn test_no_defaults_for_non_proxy_types() {
        // Native socket / presigned egress never traverses the proxy, so a
        // rate_limit_config could not be enforced even if set.
        assert!(get_default_rate_limit_config("unknown-integration").is_none());
        assert!(get_default_rate_limit_config("postgres").is_none());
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

    #[test]
    fn test_sendgrid_defaults() {
        let cfg = get_default_rate_limit_config("sendgrid_api_key").unwrap();
        assert_eq!(cfg.requests_per_second, 5);
        assert_eq!(cfg.burst_size, 10);
        assert!(cfg.retry_on_limit);
    }

    #[test]
    fn test_freshdesk_defaults() {
        let cfg = get_default_rate_limit_config("freshdesk_api_key").unwrap();
        assert_eq!(cfg.requests_per_second, 1);
        assert_eq!(cfg.burst_size, 5);
        assert!(cfg.retry_on_limit);
    }

    #[test]
    fn test_asana_defaults_stay_under_the_free_tier_minute_limit() {
        let cfg = get_default_rate_limit_config("asana_access_token").unwrap();
        // At most burst + rate × 60 requests in any minute; Free workspaces allow 150.
        assert!(cfg.burst_size + cfg.requests_per_second * 60 <= 150);
        assert!(cfg.retry_on_limit);
    }

    #[test]
    fn test_twilio_defaults() {
        let cfg = get_default_rate_limit_config("twilio_credentials").unwrap();
        assert_eq!(cfg.requests_per_second, 10);
        assert_eq!(cfg.burst_size, 20);
        assert!(cfg.retry_on_limit);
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
        for id in crate::extractors::get_http_extractor_ids() {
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

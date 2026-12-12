use crate::extractors::connection_types::{
    ANTHROPIC_API_BASE_URL, ANTHROPIC_API_VERSION, ASANA_API_BASE_URL, GEMINI_API_BASE_URL,
    MISTRAL_API_BASE_URL, PRESTASHOP_DEFAULT_SCOPE, SHIPPO_API_BASE_URL, SHIPPO_API_VERSION,
    ZAPIER_BASE_URL, ZAPIER_TOKEN_URL, ZENDESK_DEFAULT_SCOPE, bigcommerce_base_url,
    braintree_base_url, connection_environment, freshbooks_account_id, freshdesk_base_url,
    jira_base_url, magento_base_url, paypal_base_url, prestashop_base_url, sendgrid_base_url,
    sendgrid_region, shopware_base_url, twilio_base_url, ups_base_url, woocommerce_base_url,
    zendesk_base_url,
};
use crate::registry::find_connection_type;
use runtara_dsl::agent_meta::{OAuthConfig, TokenEndpointAuth};
use serde_json::Value;
use std::collections::HashMap;

use super::aws_signing::AwsSigningParams;
use super::azure_signing::AzureSigningParams;
use super::token_cache::{
    self, DEFAULT_CLIENT_CREDENTIALS_TTL_SECONDS, DeferredAuth, TokenRequestBody,
};

pub struct ResolvedConnectionAuth {
    pub base_url: Option<String>,
    pub aws_signing: Option<AwsSigningParams>,
    pub azure_signing: Option<AzureSigningParams>,
    /// For a connection whose OAuth secrets are sealed: its parameters with
    /// the sealed access token a request presents. The token was got through
    /// seal and is never readable here.
    pub sealed_parameters: Option<Value>,
    /// The sealed tokens a refresh through seal brought back, to be stored
    /// with the connection. `None` unless a refresh was made now.
    pub rotated_sealed: Option<crate::sealed::RotatedSealed>,
    /// Whether the token endpoint issued a client-credentials access token
    /// now: the connection's credentials were just accepted. `false` for a
    /// token kept from an earlier request, and for every other grant.
    pub token_minted: bool,
}

pub(crate) struct ConnectionAuthDescriptor {
    pub base_url: Option<String>,
    pub aws_signing: Option<AwsSigningParams>,
    pub azure_signing: Option<AzureSigningParams>,
    pub deferred_auth: Option<DeferredAuth>,
}

const SHOPIFY_SCOPE_FIELDS: &[(&str, &str)] = &[
    ("scope_read_products", "read_products"),
    ("scope_write_products", "write_products"),
    ("scope_read_orders", "read_orders"),
    ("scope_write_orders", "write_orders"),
    ("scope_read_inventory", "read_inventory"),
    ("scope_write_inventory", "write_inventory"),
    ("scope_read_locations", "read_locations"),
    ("scope_read_customers", "read_customers"),
    ("scope_write_customers", "write_customers"),
    ("scope_read_fulfillments", "read_fulfillments"),
    ("scope_write_fulfillments", "write_fulfillments"),
];

/// What a request with a connection needs besides its secrets: where it
/// goes, and the headers that are no secret. The secrets are seal's to
/// attach. A connection whose access token comes from a grant gets it
/// through seal, already sealed for the connection's API.
pub async fn resolve_connection_auth(
    tenant_id: &str,
    connection_id: &str,
    integration_id: &str,
    params: &Value,
    headers: &mut HashMap<String, String>,
    events: &crate::events::ConnectionEvents,
    sealed: &crate::sealed::SealedCredentials,
) -> Result<ResolvedConnectionAuth, token_cache::AuthResolutionError> {
    // Authorized by a flow started without a browser and not yet confirmed:
    // its tokens are held apart, and the connection has none of its own.
    if params
        .get(crate::service::oauth::PENDING_OAUTH_PARAM)
        .is_some()
        && params.get("access_token").is_none()
    {
        return Err(token_cache::AuthResolutionError::permanent(
            "the connection's authorization is waiting for a member to confirm it in the console",
        ));
    }
    let descriptor = describe_connection_auth(connection_id, integration_id, params, headers);

    // A client secret gets the access token through seal, already sealed
    // for the connection's API.
    let mut sealed_parameters = None;
    let mut token_minted = false;
    if crate::sealed::policy::sealed_token_grant(integration_id, params).is_some() {
        let cached = sealed
            .minted_access_token(tenant_id, connection_id, integration_id, params)
            .await?;
        token_minted = matches!(cached, token_cache::CachedToken::Minted(_));
        let mut presenting = params.clone();
        presenting[crate::sealed::policy::ACCESS_TOKEN_FIELD] = cached.into_token();
        sealed_parameters = Some(presenting);
    }
    // A refresh token gets the next pair through seal, sealed too.
    let mut rotated_sealed = None;
    if crate::sealed::policy::sealed_authorized_tokens(integration_id, params).is_some() {
        let (token, rotated) = sealed
            .refreshed_access_token(events, tenant_id, connection_id, integration_id, params)
            .await?;
        let mut presenting = params.clone();
        presenting[crate::sealed::policy::ACCESS_TOKEN_FIELD] = token;
        sealed_parameters = Some(presenting);
        rotated_sealed = rotated;
    }

    Ok(ResolvedConnectionAuth {
        base_url: descriptor.base_url,
        aws_signing: descriptor.aws_signing,
        azure_signing: descriptor.azure_signing,
        sealed_parameters,
        rotated_sealed,
        token_minted,
    })
}

pub(crate) fn describe_connection_auth(
    connection_id: &str,
    integration_id: &str,
    params: &Value,
    headers: &mut HashMap<String, String>,
) -> ConnectionAuthDescriptor {
    // A connection type an agent declared authenticates exactly as its base
    // type, with the base's parameters: the base URL rendered from the
    // declaration's template. Parameters that do not render (a missing or
    // invalid template value) leave no base URL and no credential, so the
    // request fails closed at the proxy's pin step.
    if let Some(translated) = crate::derived::to_base(integration_id, params) {
        return match translated {
            Ok((base, base_params)) => {
                describe_connection_auth(connection_id, base, &base_params, headers)
            }
            Err(error) => {
                tracing::warn!(
                    connection_id,
                    integration_id,
                    %error,
                    "declared connection type has invalid parameters; not authenticating"
                );
                ConnectionAuthDescriptor {
                    base_url: None,
                    aws_signing: None,
                    azure_signing: None,
                    deferred_auth: None,
                }
            }
        };
    }
    match integration_id {
        "openai_api_key" => ConnectionAuthDescriptor {
            base_url: Some(openai_proxy_base_url(params)),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: None,
        },
        "mistral_api_key" => ConnectionAuthDescriptor {
            base_url: Some(MISTRAL_API_BASE_URL.into()),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: None,
        },
        // Any OpenAI-compatible API: its base URL is the connection's, and
        // there is no default. Without one the request fails closed.
        "openai_compatible" => ConnectionAuthDescriptor {
            base_url: openai_compatible_base_url(params),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: None,
        },
        "shopify_access_token" => ConnectionAuthDescriptor {
            base_url: params["shop_domain"]
                .as_str()
                .map(|domain| format!("https://{}", domain)),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: None,
        },
        "shopify_client_credentials" => ConnectionAuthDescriptor {
            base_url: params["shop_domain"]
                .as_str()
                .map(|domain| format!("https://{}", domain)),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: describe_shopify_client_credentials_auth(connection_id, params),
        },
        "microsoft_entra_client_credentials" => ConnectionAuthDescriptor {
            base_url: first_string_param(params, &["base_url"]),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: describe_microsoft_entra_client_credentials_auth(connection_id, params),
        },
        // Generic bring-your-own-endpoint OAuth2 client-credentials (M2M): every
        // endpoint/config value comes from the connection's own parameters. The mint
        // request goes through the hardened egress client (no redirects, DNS-guarded).
        "http_oauth2_client_credentials" => ConnectionAuthDescriptor {
            base_url: first_string_param(params, &["base_url"]),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: describe_http_oauth2_client_credentials_auth(connection_id, params),
        },
        "hubspot_access_token" => ConnectionAuthDescriptor {
            base_url: Some("https://api.hubapi.com".into()),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: None,
        },
        // OAuth2 authorization-code integrations are fully descriptor-driven: base URL,
        // token-endpoint auth style, refresh rotation and extra callback params all come
        // from the connection type's OAuthConfig (see runtara-dsl agent_meta).
        "hubspot_private_app"
        | "quickbooks_online"
        | "zoho_crm_oauth"
        | "ebay_oauth"
        | "dropbox_oauth"
        | "asana_oauth"
        | "http_oauth2_authorization_code" => describe_oauth_authcode_auth(integration_id, params),
        // One Xero token reaches every organisation its user authorized; each
        // request names the one this connection was authorized for. Without it
        // there is no base URL, so a request is refused rather than sent to no
        // organisation in particular.
        "xero_oauth" => match xero_tenant_id(params) {
            Some(tenant) => {
                headers.insert("xero-tenant-id".into(), tenant.to_string());
                describe_oauth_authcode_auth(integration_id, params)
            }
            // No organisation to name: no destination and no credentials, so
            // the proxy refuses the request and no token goes anywhere.
            None => ConnectionAuthDescriptor {
                base_url: None,
                aws_signing: None,
                azure_signing: None,
                deferred_auth: None,
            },
        },
        // A FreshBooks token reaches every business its login belongs to; the
        // base URL names the account this connection uses. Without one there
        // is no base URL, so a request is refused rather than sent to
        // `/accounting/account/` with no account in it.
        "freshbooks_oauth" => match freshbooks_account_id(params) {
            Some(_) => describe_oauth_authcode_auth(integration_id, params),
            None => ConnectionAuthDescriptor {
                base_url: None,
                aws_signing: None,
                azure_signing: None,
                deferred_auth: None,
            },
        },
        "stripe_api_key" => ConnectionAuthDescriptor {
            base_url: Some("https://api.stripe.com".into()),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: None,
        },
        "gemini_api_key" => ConnectionAuthDescriptor {
            base_url: Some(GEMINI_API_BASE_URL.into()),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: None,
        },
        // A Bedrock API key: the Bedrock runtime of its region. The key is
        // seal's to attach, as a bearer token; nothing is signed.
        "bedrock_api_key" => ConnectionAuthDescriptor {
            base_url: bedrock_api_key_base_url(params),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: None,
        },
        // Anthropic: one host, and every request names the Messages API
        // version. The key is seal's to attach.
        "anthropic_api_key" => {
            headers.insert("anthropic-version".into(), ANTHROPIC_API_VERSION.into());
            ConnectionAuthDescriptor {
                base_url: Some(ANTHROPIC_API_BASE_URL.into()),
                aws_signing: None,
                azure_signing: None,
                deferred_auth: None,
            }
        }
        "pipedrive_api_token" => ConnectionAuthDescriptor {
            base_url: Some("https://api.pipedrive.com".into()),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: None,
        },
        "asana_access_token" => ConnectionAuthDescriptor {
            base_url: Some(ASANA_API_BASE_URL.into()),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: None,
        },
        // Shippo: the token picks test or live on the one host. Every request pins
        // the API version the agent's generated types describe.
        "shippo_api_token" => {
            headers.insert("SHIPPO-API-VERSION".into(), SHIPPO_API_VERSION.into());
            ConnectionAuthDescriptor {
                base_url: Some(SHIPPO_API_BASE_URL.into()),
                aws_signing: None,
                azure_signing: None,
                deferred_auth: None,
            }
        }
        // BigCommerce: every store's API is under its own path on one host, and
        // the proxy keeps each request under it. An invalid store hash leaves no
        // base URL, so a credentialed request fails closed at the pin step.
        "bigcommerce_api_token" => ConnectionAuthDescriptor {
            base_url: bigcommerce_store_url(params),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: None,
        },
        // Magento: every store is a host of its own, the address the user
        // gives, and the proxy keeps each request under it. An invalid store
        // URL leaves no base URL, so a credentialed request fails closed at the
        // pin step.
        "magento_access_token" => ConnectionAuthDescriptor {
            base_url: magento_store_url(params),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: None,
        },
        // WooCommerce: as Magento, every store is a host of its own, the
        // address the user gives; an invalid one leaves no base URL.
        "woocommerce_api_key" => ConnectionAuthDescriptor {
            base_url: woocommerce_store_url(params),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: None,
        },
        // Shopware: as WooCommerce, every store is a host of its own, the address
        // the user gives, and its token endpoint is under it. An invalid one
        // leaves no base URL and no token request.
        "shopware_client_credentials" => ConnectionAuthDescriptor {
            base_url: shopware_store_url(params),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: describe_shopware_client_credentials_auth(connection_id, params),
        },
        // PrestaShop 9: every store is a host of its own, and its Admin API
        // OAuth2 token endpoint lives at `<store>/admin-api/access_token`.
        "prestashop_client_credentials" => ConnectionAuthDescriptor {
            base_url: prestashop_store_url(params),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: describe_prestashop_client_credentials_auth(connection_id, params),
        },
        // Zendesk: every account has its own host. An invalid subdomain leaves no
        // base URL, so a credentialed request fails closed at the proxy's pin step.
        "zendesk_client_credentials" => ConnectionAuthDescriptor {
            base_url: zendesk_account_url(params),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: describe_zendesk_client_credentials_auth(connection_id, params),
        },
        // Jira: HTTP Basic with the account's email and API token. Every site has
        // its own host, or a gateway path for a token with scopes. An invalid
        // value or missing credentials leave no base URL, so the request fails
        // closed at the proxy's pin step instead of going out anonymously.
        "jira_api_token" => {
            let filled = |name: &str| params[name].as_str().filter(|v| !v.trim().is_empty());
            // The token is attached by seal, with the email, where the
            // request is sent.
            let credentials =
                filled("email").is_some() && crate::sealed::is_sealed(&params["api_token"]);
            ConnectionAuthDescriptor {
                base_url: credentials.then(|| jira_account_url(params)).flatten(),
                aws_signing: None,
                azure_signing: None,
                deferred_auth: None,
            }
        }
        // UPS: the environment picks the host (an unknown one leaves no base URL,
        // so a credentialed request fails closed at the proxy's pin step). Every
        // request carries the transaction headers UPS asks for: an id unique to
        // the request and the calling application.
        "ups_client_credentials" => {
            headers.insert("transId".into(), uuid::Uuid::new_v4().simple().to_string());
            headers.insert("transactionSrc".into(), UPS_TRANSACTION_SRC.into());
            ConnectionAuthDescriptor {
                base_url: ups_environment_url(params),
                aws_signing: None,
                azure_signing: None,
                deferred_auth: describe_ups_client_credentials_auth(connection_id, params),
            }
        }
        // PayPal: the environment picks the host (an unknown one leaves no base
        // URL, so a credentialed request fails closed at the proxy's pin step).
        "paypal_client_credentials" => ConnectionAuthDescriptor {
            base_url: paypal_environment_url(params),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: describe_paypal_client_credentials_auth(connection_id, params),
        },
        // Braintree: HTTP Basic with the key pair, which seal attaches, to the
        // environment's own host; an unknown environment leaves no base URL.
        "braintree_api_keys" => ConnectionAuthDescriptor {
            base_url: braintree_environment_url(params),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: None,
        },
        // SendGrid: Bearer API key attached by seal, pinned to the global or EU
        // API host; an unknown region leaves no base URL.
        "sendgrid_api_key" => ConnectionAuthDescriptor {
            base_url: sendgrid_region_url(params),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: None,
        },
        // Freshdesk: HTTP Basic (`api_key:X`) attached by seal, pinned to the
        // helpdesk's `*.freshdesk.com` host; an invalid subdomain leaves no base URL.
        "freshdesk_api_key" => ConnectionAuthDescriptor {
            base_url: freshdesk_account_url(params),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: None,
        },
        // Zapier: OAuth2 client credentials (SDK credentials) exchanged as a
        // form body at zapier.com/oauth/token, pinned to api.zapier.com.
        "zapier_client_credentials" => ConnectionAuthDescriptor {
            base_url: first_string_param(params, &["client_id"])
                .map(|_| ZAPIER_BASE_URL.to_string()),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: describe_zapier_client_credentials_auth(connection_id, params),
        },
        // Twilio: HTTP Basic with Account SID (or API Key SID) and Auth Token /
        // API Key Secret, attached by seal, scoped to the account's path on
        // api.twilio.com (with Lookup v2 and Verify v2 as named endpoints). An
        // invalid Account SID leaves no base URL.
        "twilio_credentials" => ConnectionAuthDescriptor {
            base_url: twilio_account_url(params),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: None,
        },
        "slack_bot" => ConnectionAuthDescriptor {
            base_url: Some("https://slack.com".into()),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: None,
        },
        // ── Microsoft Teams bot (Bot Framework Connector) ────────
        // Deferred OAuth2 client-credentials against Microsoft Entra. There is
        // deliberately no static base_url: the Bot Connector base is the
        // per-conversation serviceUrl, supplied per request via a validated
        // endpoint binding — a teams_bot credentialed request without one
        // must fail closed at the proxy's pin step.
        "teams_bot" => ConnectionAuthDescriptor {
            base_url: None,
            aws_signing: None,
            azure_signing: None,
            deferred_auth: describe_teams_bot_auth(connection_id, params),
        },
        "mailgun" => {
            let region = params["region"].as_str().unwrap_or("us");
            let base = match region {
                "eu" => "https://api.eu.mailgun.net".to_string(),
                _ => "https://api.mailgun.net".to_string(),
            };
            ConnectionAuthDescriptor {
                base_url: Some(base),
                aws_signing: None,
                azure_signing: None,
                deferred_auth: None,
            }
        }
        // ── HTTP Bearer token ────────────────────────────────────
        "http_bearer" => ConnectionAuthDescriptor {
            base_url: params["base_url"].as_str().map(|u| u.to_string()),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: None,
        },
        // ── HTTP Basic ──────────────────────────────────────────
        "http_basic" => ConnectionAuthDescriptor {
            base_url: params["base_url"].as_str().map(|u| u.to_string()),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: None,
        },
        // ── HTTP API Key ────────────────────────────────────────
        "http_api_key" => ConnectionAuthDescriptor {
            base_url: params["base_url"].as_str().map(|u| u.to_string()),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: None,
        },
        // ── HTTP mutual TLS ─────────────────────────────────────
        // The certificate/key are parsed into a hardened Rustls client by
        // `resolve_connection_auth`; no raw TLS material is exposed to the
        // proxy or the WASM HTTP agent.
        "http_mtls" => ConnectionAuthDescriptor {
            base_url: params["base_url"].as_str().map(ToString::to_string),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: None,
        },
        // ── MCP (Model Context Protocol) ─────────────────────────
        // The agent (runtara-agent-mcp) sends its JSON-RPC bodies through
        // the proxy; seal attaches the bearer token or API key of the
        // connection's `auth_mode`.
        // The connection's extra headers are sealed too, and seal's to set.
        "mcp" => ConnectionAuthDescriptor {
            base_url: params["url"].as_str().map(|u| u.to_string()),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: None,
        },
        "aws_credentials" | "s3_compatible" => {
            let region = first_string_param(params, &["region", "aws_region"])
                .unwrap_or_else(|| "us-east-1".to_string());

            let (base_url, service) = if integration_id == "s3_compatible" {
                let endpoint = params["endpoint"]
                    .as_str()
                    .map(normalize_endpoint)
                    .unwrap_or_else(|| format!("https://s3.{}.amazonaws.com", region));
                (Some(endpoint), "s3".to_string())
            } else {
                let svc = params["service"].as_str().unwrap_or("bedrock").to_string();
                let base = params["endpoint"]
                    .as_str()
                    .map(normalize_endpoint)
                    .or_else(|| {
                        (svc == "bedrock")
                            .then(|| format!("https://bedrock-runtime.{}.amazonaws.com", region))
                    });
                (base, svc)
            };

            ConnectionAuthDescriptor {
                base_url,
                aws_signing: Some(AwsSigningParams { region, service }),
                azure_signing: None,
                deferred_auth: None,
            }
        }
        "azure_blob_storage" => {
            let account_name = first_string_param(params, &["account_name"]).unwrap_or_default();
            let base_url = resolve_azure_blob_base_url(params, &account_name);

            ConnectionAuthDescriptor {
                base_url,
                aws_signing: None,
                azure_signing: Some(AzureSigningParams { account_name }),
                deferred_auth: None,
            }
        }
        _ => ConnectionAuthDescriptor {
            base_url: params["base_url"].as_str().map(|u| u.to_string()),
            aws_signing: None,
            azure_signing: None,
            deferred_auth: None,
        },
    }
}

fn describe_shopify_client_credentials_auth(
    connection_id: &str,
    params: &Value,
) -> Option<DeferredAuth> {
    let shop_domain = params["shop_domain"].as_str()?.trim_end_matches('/');
    let client_id = params["client_id"].as_str()?;
    let client_secret = params["client_secret"].as_str()?;

    let scopes = collect_shopify_scopes(params);
    let mut body = serde_json::Map::new();
    body.insert(
        "client_id".to_string(),
        Value::String(client_id.to_string()),
    );
    body.insert(
        "client_secret".to_string(),
        Value::String(client_secret.to_string()),
    );
    body.insert(
        "grant_type".to_string(),
        Value::String("client_credentials".to_string()),
    );
    if !scopes.is_empty() {
        body.insert("scope".to_string(), Value::String(scopes.clone()));
    }

    Some(DeferredAuth::OAuth2ClientCredentials {
        cache_key: token_cache::build_token_cache_key(
            connection_id,
            &["shopify_client_credentials", shop_domain, &scopes],
        ),
        token_url: format!("https://{shop_domain}/admin/oauth/access_token"),
        header_name: "X-Shopify-Access-Token".to_string(),
        header_value_prefix: None,
        request_body: TokenRequestBody::Json(Value::Object(body)),
        basic_auth: None,
        default_ttl_seconds: DEFAULT_CLIENT_CREDENTIALS_TTL_SECONDS,
    })
}

/// The Xero organisation a connection was authorized for, as Xero spells it.
fn xero_tenant_id(params: &Value) -> Option<&str> {
    params["tenant_id"]
        .as_str()
        .filter(|tenant| uuid::Uuid::parse_str(tenant).is_ok())
}

pub(crate) fn bigcommerce_store_url(params: &Value) -> Option<String> {
    bigcommerce_base_url(params["store_hash"].as_str()?).ok()
}

pub(crate) fn magento_store_url(params: &Value) -> Option<String> {
    magento_base_url(params["store_url"].as_str()?).ok()
}

pub(crate) fn woocommerce_store_url(params: &Value) -> Option<String> {
    woocommerce_base_url(params["store_url"].as_str()?).ok()
}

pub(crate) fn shopware_store_url(params: &Value) -> Option<String> {
    shopware_base_url(params["store_url"].as_str()?).ok()
}

pub(crate) fn prestashop_store_url(params: &Value) -> Option<String> {
    prestashop_base_url(params["store_url"].as_str()?).ok()
}

pub(crate) fn twilio_account_url(params: &Value) -> Option<String> {
    twilio_base_url(params["account_sid"].as_str()?).ok()
}

/// Shopware mints client-credentials tokens on the store's own host
/// (`<store>/api/oauth/token`) from a JSON body, with the integration's access
/// key ID and secret access key. A token lasts as long as its `expires_in`
/// says (ten minutes), and Shopware sends no refresh token.
fn describe_shopware_client_credentials_auth(
    connection_id: &str,
    params: &Value,
) -> Option<DeferredAuth> {
    let base_url = shopware_store_url(params)?;
    let client_id = params["client_id"]
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty())?;
    let client_secret = params["client_secret"].as_str()?;

    Some(DeferredAuth::OAuth2ClientCredentials {
        cache_key: token_cache::build_token_cache_key(
            connection_id,
            &["shopware_client_credentials", &base_url, client_id],
        ),
        token_url: format!("{base_url}/api/oauth/token"),
        header_name: "Authorization".to_string(),
        header_value_prefix: Some("Bearer ".to_string()),
        request_body: TokenRequestBody::Json(serde_json::json!({
            "grant_type": "client_credentials",
            "client_id": client_id,
            "client_secret": client_secret,
        })),
        basic_auth: None,
        default_ttl_seconds: DEFAULT_CLIENT_CREDENTIALS_TTL_SECONDS,
    })
}

/// PrestaShop 9 mints Admin API client-credentials JWTs on the store's own
/// host (`<store>/admin-api/access_token`) from a form-encoded body. Scopes
/// must be sent explicitly: omitting `scope` mints a zero-scope token that
/// every scoped endpoint rejects with 403.
fn describe_prestashop_client_credentials_auth(
    connection_id: &str,
    params: &Value,
) -> Option<DeferredAuth> {
    let base_url = prestashop_store_url(params)?;
    let client_id = params["client_id"]
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty())?;
    let client_secret = params["client_secret"].as_str()?;
    let scope = match params.get("scope") {
        None | Some(Value::Null) => PRESTASHOP_DEFAULT_SCOPE,
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                PRESTASHOP_DEFAULT_SCOPE
            } else {
                trimmed
            }
        }
        Some(_) => return None,
    };

    Some(DeferredAuth::OAuth2ClientCredentials {
        cache_key: token_cache::build_token_cache_key(
            connection_id,
            &["prestashop_client_credentials", &base_url, client_id, scope],
        ),
        token_url: format!("{base_url}/admin-api/access_token"),
        header_name: "Authorization".to_string(),
        header_value_prefix: Some("Bearer ".to_string()),
        request_body: TokenRequestBody::FormUrlEncoded(vec![
            ("grant_type".to_string(), "client_credentials".to_string()),
            ("client_id".to_string(), client_id.to_string()),
            ("client_secret".to_string(), client_secret.to_string()),
            ("scope".to_string(), scope.to_string()),
        ]),
        basic_auth: None,
        default_ttl_seconds: DEFAULT_CLIENT_CREDENTIALS_TTL_SECONDS,
    })
}

fn zendesk_account_url(params: &Value) -> Option<String> {
    zendesk_base_url(params["subdomain"].as_str()?).ok()
}

pub(crate) fn jira_account_url(params: &Value) -> Option<String> {
    jira_base_url(params["site"].as_str()?, params["cloud_id"].as_str()).ok()
}

/// Zendesk mints client-credentials tokens on the account's own host from a
/// JSON body. `expires_in` is always sent: Zendesk's default is a token that
/// never expires, and every cache miss would leave one more of them behind.
fn describe_zendesk_client_credentials_auth(
    connection_id: &str,
    params: &Value,
) -> Option<DeferredAuth> {
    let base_url = zendesk_account_url(params)?;
    let client_id = params["client_id"].as_str()?;
    let client_secret = params["client_secret"].as_str()?;
    let scope = params["scope"]
        .as_str()
        .map(str::trim)
        .filter(|scope| !scope.is_empty())
        .unwrap_or(ZENDESK_DEFAULT_SCOPE);

    Some(DeferredAuth::OAuth2ClientCredentials {
        cache_key: token_cache::build_token_cache_key(
            connection_id,
            &["zendesk_client_credentials", &base_url, client_id, scope],
        ),
        token_url: format!("{base_url}/oauth/tokens"),
        header_name: "Authorization".to_string(),
        header_value_prefix: Some("Bearer ".to_string()),
        request_body: TokenRequestBody::Json(serde_json::json!({
            "grant_type": "client_credentials",
            "client_id": client_id,
            "client_secret": client_secret,
            "scope": scope,
            "expires_in": DEFAULT_CLIENT_CREDENTIALS_TTL_SECONDS,
        })),
        basic_auth: None,
        default_ttl_seconds: DEFAULT_CLIENT_CREDENTIALS_TTL_SECONDS,
    })
}

/// UPS's `transactionSrc` header: the application making the request.
const UPS_TRANSACTION_SRC: &str = "runtara";

fn ups_environment_url(params: &Value) -> Option<String> {
    let environment = connection_environment(params).ok()?;
    ups_base_url(environment).ok().map(str::to_string)
}

/// UPS mints client-credentials tokens on the environment's own host from a
/// form body, with the app's credentials in a Basic header.
fn describe_ups_client_credentials_auth(
    connection_id: &str,
    params: &Value,
) -> Option<DeferredAuth> {
    let base_url = ups_environment_url(params)?;
    let client_id = params["client_id"].as_str()?;
    let client_secret = params["client_secret"].as_str()?;

    Some(DeferredAuth::OAuth2ClientCredentials {
        cache_key: token_cache::build_token_cache_key(
            connection_id,
            &["ups_client_credentials", &base_url, client_id],
        ),
        token_url: format!("{base_url}/security/v1/oauth/token"),
        header_name: "Authorization".to_string(),
        header_value_prefix: Some("Bearer ".to_string()),
        request_body: TokenRequestBody::FormUrlEncoded(vec![(
            "grant_type".to_string(),
            "client_credentials".to_string(),
        )]),
        basic_auth: Some((client_id.to_string(), client_secret.to_string())),
        default_ttl_seconds: DEFAULT_CLIENT_CREDENTIALS_TTL_SECONDS,
    })
}

fn paypal_environment_url(params: &Value) -> Option<String> {
    let environment = connection_environment(params).ok()?;
    paypal_base_url(environment).ok().map(str::to_string)
}

pub(crate) fn braintree_environment_url(params: &Value) -> Option<String> {
    let environment = connection_environment(params).ok()?;
    braintree_base_url(environment).ok().map(str::to_string)
}

pub(crate) fn sendgrid_region_url(params: &Value) -> Option<String> {
    let region = sendgrid_region(params).ok()?;
    sendgrid_base_url(region).ok().map(str::to_string)
}

pub(crate) fn freshdesk_account_url(params: &Value) -> Option<String> {
    freshdesk_base_url(params["subdomain"].as_str()?).ok()
}

/// PayPal mints client-credentials tokens on the environment's own host from a
/// form body, with the REST app's credentials in a Basic header.
fn describe_paypal_client_credentials_auth(
    connection_id: &str,
    params: &Value,
) -> Option<DeferredAuth> {
    let base_url = paypal_environment_url(params)?;
    let client_id = params["client_id"].as_str()?;
    let client_secret = params["client_secret"].as_str()?;

    Some(DeferredAuth::OAuth2ClientCredentials {
        cache_key: token_cache::build_token_cache_key(
            connection_id,
            &["paypal_client_credentials", &base_url, client_id],
        ),
        token_url: format!("{base_url}/v1/oauth2/token"),
        header_name: "Authorization".to_string(),
        header_value_prefix: Some("Bearer ".to_string()),
        request_body: TokenRequestBody::FormUrlEncoded(vec![(
            "grant_type".to_string(),
            "client_credentials".to_string(),
        )]),
        basic_auth: Some((client_id.to_string(), client_secret.to_string())),
        default_ttl_seconds: DEFAULT_CLIENT_CREDENTIALS_TTL_SECONDS,
    })
}

/// Zapier SDK client credentials request the `external` scope targeting
/// `audience=zapier.com`, and documented access tokens live for 10 hours.
const ZAPIER_TOKEN_SCOPE: &str = "external";
const ZAPIER_TOKEN_AUDIENCE: &str = "zapier.com";
const ZAPIER_TOKEN_DEFAULT_TTL_SECONDS: i64 = 36_000;

/// Zapier mints client-credentials tokens from a form body containing
/// `client_id`, `client_secret`, `scope=external`, and `audience=zapier.com`.
fn describe_zapier_client_credentials_auth(
    connection_id: &str,
    params: &Value,
) -> Option<DeferredAuth> {
    let client_id = first_string_param(params, &["client_id"])?;
    let client_secret = first_string_param(params, &["client_secret"])?;

    Some(DeferredAuth::OAuth2ClientCredentials {
        cache_key: token_cache::build_token_cache_key(
            connection_id,
            &["zapier_client_credentials", ZAPIER_BASE_URL, &client_id],
        ),
        token_url: ZAPIER_TOKEN_URL.to_string(),
        header_name: "Authorization".to_string(),
        header_value_prefix: Some("Bearer ".to_string()),
        request_body: TokenRequestBody::FormUrlEncoded(vec![
            ("grant_type".to_string(), "client_credentials".to_string()),
            ("client_id".to_string(), client_id),
            ("client_secret".to_string(), client_secret),
            ("scope".to_string(), ZAPIER_TOKEN_SCOPE.to_string()),
            ("audience".to_string(), ZAPIER_TOKEN_AUDIENCE.to_string()),
        ]),
        basic_auth: None,
        default_ttl_seconds: ZAPIER_TOKEN_DEFAULT_TTL_SECONDS,
    })
}

fn describe_microsoft_entra_client_credentials_auth(
    connection_id: &str,
    params: &Value,
) -> Option<DeferredAuth> {
    let _base_url = first_string_param(params, &["base_url"])?;
    let tenant_id = first_string_param(params, &["tenant_id"])?
        .trim_matches('/')
        .to_string();
    let client_id = first_string_param(params, &["client_id"])?;
    let client_secret = first_string_param(params, &["client_secret"])?;
    let scope = first_string_param(params, &["scope"])?;
    let authority_host = first_string_param(params, &["authority_host"])
        .unwrap_or_else(|| "https://login.microsoftonline.com".to_string())
        .trim_end_matches('/')
        .to_string();

    Some(DeferredAuth::OAuth2ClientCredentials {
        cache_key: token_cache::build_token_cache_key(
            connection_id,
            &[
                "microsoft_entra_client_credentials",
                &authority_host,
                &tenant_id,
                &client_id,
                &scope,
            ],
        ),
        token_url: format!("{authority_host}/{tenant_id}/oauth2/v2.0/token"),
        header_name: "Authorization".to_string(),
        header_value_prefix: Some("Bearer ".to_string()),
        request_body: TokenRequestBody::FormUrlEncoded(vec![
            ("grant_type".to_string(), "client_credentials".to_string()),
            ("client_id".to_string(), client_id),
            ("client_secret".to_string(), client_secret),
            ("scope".to_string(), scope),
        ]),
        basic_auth: None,
        default_ttl_seconds: DEFAULT_CLIENT_CREDENTIALS_TTL_SECONDS,
    })
}

/// Bot Framework scope is fixed by the protocol; it cannot be replaced with a
/// custom scope.
const BOT_FRAMEWORK_SCOPE: &str = "https://api.botframework.com/.default";

/// Authority tenant used by legacy multi-tenant bots. Microsoft deprecated
/// creation of multi-tenant bots after 2025-07-31; existing ones keep working.
const BOT_FRAMEWORK_MULTI_TENANT_AUTHORITY: &str = "botframework.com";

/// Authority tenant for a teams_bot connection. Single-tenant (the modern
/// default) uses the configured Microsoft tenant; the legacy multi-tenant
/// authority is used when the connection explicitly declares that app type or
/// predates the app_type field and has no tenant configured (accept-and-warn:
/// save-time validation rejects NEW tenant-less single-tenant connections).
fn teams_bot_authority_tenant(params: &Value) -> String {
    let app_type = params["app_type"].as_str().unwrap_or("single_tenant");
    let tenant = first_string_param(params, &["azure_tenant_id"])
        .map(|t| t.trim_matches('/').to_string())
        .filter(|t| !t.is_empty());
    match (app_type, tenant) {
        ("multi_tenant", _) | (_, None) => BOT_FRAMEWORK_MULTI_TENANT_AUTHORITY.to_string(),
        (_, Some(tenant)) => tenant,
    }
}

fn describe_teams_bot_auth(connection_id: &str, params: &Value) -> Option<DeferredAuth> {
    let app_id = first_string_param(params, &["app_id"])?;
    let app_password = first_string_param(params, &["app_password"])?;
    let tenant = teams_bot_authority_tenant(params);
    let authority_host = first_string_param(params, &["authority_host"])
        .unwrap_or_else(|| "https://login.microsoftonline.com".to_string())
        .trim_end_matches('/')
        .to_string();

    Some(DeferredAuth::OAuth2ClientCredentials {
        cache_key: token_cache::build_token_cache_key(
            connection_id,
            &[
                "teams_bot",
                &authority_host,
                &tenant,
                &app_id,
                BOT_FRAMEWORK_SCOPE,
            ],
        ),
        token_url: format!("{authority_host}/{tenant}/oauth2/v2.0/token"),
        header_name: "Authorization".to_string(),
        header_value_prefix: Some("Bearer ".to_string()),
        request_body: TokenRequestBody::FormUrlEncoded(vec![
            ("grant_type".to_string(), "client_credentials".to_string()),
            ("client_id".to_string(), app_id),
            ("client_secret".to_string(), app_password),
            ("scope".to_string(), BOT_FRAMEWORK_SCOPE.to_string()),
        ]),
        basic_auth: None,
        default_ttl_seconds: DEFAULT_CLIENT_CREDENTIALS_TTL_SECONDS,
    })
}

/// Effective OAuth flow config. THE GATE IS PER-TYPE, NOT PER-FIELD: when
/// `cfg.params_driven == false` (every curated provider), connection params are
/// ignored for ALL fields — including ones the curated descriptor legitimately
/// leaves empty (e.g. HubSpot has no revocation endpoint; a per-field-emptiness
/// fallback would let a hostile `revocation_url` param exfiltrate the refresh
/// token on disconnect). Only the generic bring-your-own types read params.
pub(crate) struct EffectiveOAuthConfig {
    pub auth_url: String,
    pub token_url: String,
    pub token_endpoint_auth: TokenEndpointAuth,
    pub pkce_required: bool,
    pub refresh_token_rotates: bool,
    pub revocation_endpoint: String,
}

pub(crate) fn resolve_effective_oauth_config(
    cfg: &OAuthConfig,
    params: &Value,
) -> EffectiveOAuthConfig {
    if !cfg.params_driven {
        // A provider that runs its endpoints per region resolves them from the
        // connection's region; one it does not know leaves none, so nothing is
        // authorized against or refreshed from a guessed host.
        let (auth_url, token_url) = match cfg.hosts.map(|hosts| hosts(params)) {
            Some(Some(hosts)) => (hosts.auth_url, hosts.token_url),
            Some(None) => (String::new(), String::new()),
            None => (cfg.auth_url.to_string(), cfg.token_url.to_string()),
        };
        return EffectiveOAuthConfig {
            auth_url,
            token_url,
            token_endpoint_auth: cfg.token_endpoint_auth,
            pkce_required: cfg.pkce_required,
            refresh_token_rotates: cfg.refresh_token_rotates,
            revocation_endpoint: cfg.revocation_endpoint.to_string(),
        };
    }
    EffectiveOAuthConfig {
        auth_url: first_string_param(params, &["auth_url"]).unwrap_or_default(),
        token_url: first_string_param(params, &["token_url"]).unwrap_or_default(),
        token_endpoint_auth: if params["token_auth"].as_str() == Some("basic") {
            TokenEndpointAuth::HttpBasic
        } else {
            TokenEndpointAuth::FormBody
        },
        // PKCE defaults ON for params-driven types; `pkce = false` disables it
        // for providers that reject code_challenge.
        pkce_required: params["pkce"].as_bool().unwrap_or(true),
        // Fail-closed by default: a rotated-token persist failure must fail the
        // mint rather than silently losing the rotated token.
        refresh_token_rotates: params["refresh_rotates"].as_bool().unwrap_or(true),
        revocation_endpoint: first_string_param(params, &["revocation_url"]).unwrap_or_default(),
    }
}

/// Evict every in-memory token-cache entry a connection's (old) parameters can
/// address. Called when a params-driven connection's endpoint params change
/// (SSRF rule E): the stored tokens are cleared in the DB, and without this a
/// still-fresh cached access token would keep being served — and flow to the
/// NEWLY-edited base_url host.
pub fn invalidate_connection_token_caches(
    connection_id: &str,
    integration_id: &str,
    old_params: &Value,
) {
    if let Some(cfg) = find_connection_type(integration_id).and_then(|meta| meta.oauth_config) {
        let effective = resolve_effective_oauth_config(cfg, old_params);
        token_cache::invalidate_oauth_refresh_cache(
            connection_id,
            integration_id,
            &effective.token_url,
        );
    }
}

/// Whether a connection type authenticates with the OAuth2 client-credentials
/// grant: its status says only whether the token endpoint accepts its
/// credentials.
pub(crate) fn is_client_credentials(
    meta: Option<&runtara_dsl::agent_meta::ConnectionTypeMeta>,
) -> bool {
    meta.is_some_and(|m| {
        matches!(
            m.auth_type,
            Some(runtara_dsl::agent_meta::ConnectionAuthType::Oauth2ClientCredentials)
        )
    })
}

/// Evict *all* in-memory credential state for a connection — every grant type, not
/// just the refresh-token one the params can address. Called when the connection row
/// is deleted: without it a still-fresh cached access token keeps being served for a
/// connection that no longer exists, and the entries are never reclaimed.
pub fn evict_connection_token_caches(connection_id: &str) {
    token_cache::evict_connection(connection_id);
}

/// Descriptor-driven destination of OAuth2 authorization-code integrations:
/// the base URL from the connection type's `OAuthConfig`.
fn describe_oauth_authcode_auth(integration_id: &str, params: &Value) -> ConnectionAuthDescriptor {
    let oauth_config = find_connection_type(integration_id).and_then(|meta| meta.oauth_config);
    // A region the descriptor does not know, or one without an API host for
    // the connection's environment: no destination, so no token goes
    // anywhere.
    if let Some(hosts) = oauth_config.and_then(|cfg| cfg.hosts)
        && hosts(params).is_none_or(|hosts| hosts.base_url.is_empty())
    {
        return ConnectionAuthDescriptor {
            base_url: None,
            aws_signing: None,
            azure_signing: None,
            deferred_auth: None,
        };
    }
    let base_url = oauth_config.and_then(|cfg| resolve_oauth_base_url(cfg, params));

    // The tokens are seal's: it refreshes them, and attaches the access
    // token where the request is sent.
    ConnectionAuthDescriptor {
        base_url,
        aws_signing: None,
        azure_signing: None,
        deferred_auth: None,
    }
}

/// Resolve an OAuth integration's API base URL from its descriptor: the host its
/// `hosts` function resolves from the connection's region, or else the sandbox host
/// when the connection's `environment` param is `"sandbox"`; then append any
/// `{param}`-templated path (e.g. QuickBooks `/v3/company/{realm_id}`). Returns `None`
/// when the descriptor declares no base URL.
pub(crate) fn resolve_oauth_base_url(cfg: &OAuthConfig, params: &Value) -> Option<String> {
    // Params-driven (generic) types: the base URL is the connection's own.
    if cfg.params_driven {
        return first_string_param(params, &["base_url"])
            .map(|u| u.trim_end_matches('/').to_string());
    }
    let host = match cfg.hosts {
        // Per region: no base URL for a region the descriptor does not know,
        // so a credentialed request fails closed at the proxy's pin step.
        Some(hosts) => hosts(params)?.base_url,
        None => {
            let is_sandbox = params["environment"].as_str() == Some("sandbox");
            if !cfg.sandbox_base_url.is_empty() && is_sandbox {
                cfg.sandbox_base_url.to_string()
            } else {
                cfg.base_url.to_string()
            }
        }
    };
    if host.is_empty() {
        return None;
    }
    let mut url = host.trim_end_matches('/').to_string();
    if !cfg.base_url_path_template.is_empty() {
        url.push_str(&runtara_dsl::url_template::substitute_or_empty(
            cfg.base_url_path_template,
            params,
        ));
    }
    Some(url)
}

// ============================================================================
// Named endpoints — descriptor-declared additional egress targets
// ============================================================================

/// A resolved [`NamedEndpoint`]: the base URL to pin to, plus any extra headers
/// the endpoint declared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedEndpointResolution {
    pub base_url: String,
    pub headers: Vec<(String, String)>,
}

/// Why a named-endpoint selection was refused. Every variant is fail-closed: the
/// caller must abandon the request, never fall back to the connection's default
/// base URL (a typo'd selector would otherwise silently send the credential to
/// the wrong API).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NamedEndpointError {
    /// The connection type declares no endpoint by that name.
    NotDeclared { name: String, declared: Vec<String> },
    /// A `{param}` placeholder had no matching string connection parameter.
    UnresolvedTemplate { name: String, param: String },
}

impl std::fmt::Display for NamedEndpointError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotDeclared { name, declared } => {
                if declared.is_empty() {
                    write!(
                        f,
                        "connection type declares no named endpoints, but \"{name}\" was requested"
                    )
                } else {
                    write!(
                        f,
                        "unknown named endpoint \"{name}\" (declared: {})",
                        declared.join(", ")
                    )
                }
            }
            Self::UnresolvedTemplate { name, param } => write!(
                f,
                "named endpoint \"{name}\" needs connection parameter `{param}`, which is unset"
            ),
        }
    }
}

/// Resolve the named endpoint `name` declared by `meta` against a connection's
/// `params`.
///
/// Sandbox selection follows the same rule as [`resolve_oauth_base_url`]: the
/// `sandbox_url` wins when the connection's `environment` parameter is
/// `"sandbox"` and the descriptor declares one. `{param}` placeholders in the URL
/// and in header values are substituted from `params` — strictly
/// ([`runtara_dsl::url_template::substitute`]), unlike the OAuth base URL path
/// template, because an endpoint URL that silently loses its
/// tenant segment would point at a different scope of the provider's API rather
/// than at an obviously-broken path.
///
/// Pure by design (takes the descriptor, not an integration id) so it is testable
/// without the connection-type registry; [`resolve_named_endpoint_for`] is the
/// registry-backed wrapper the proxy calls.
pub fn resolve_named_endpoint(
    meta: &runtara_dsl::agent_meta::ConnectionTypeMeta,
    name: &str,
    params: &Value,
) -> Result<NamedEndpointResolution, NamedEndpointError> {
    let endpoint = meta
        .named_endpoints
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| NamedEndpointError::NotDeclared {
            name: name.to_string(),
            declared: meta
                .named_endpoints
                .iter()
                .map(|e| e.name.to_string())
                .collect(),
        })?;

    let is_sandbox = params["environment"].as_str() == Some("sandbox");
    let url = if is_sandbox && !endpoint.sandbox_url.is_empty() {
        endpoint.sandbox_url
    } else {
        endpoint.url
    };

    let strict = |template: &str| {
        runtara_dsl::url_template::substitute(template, params).map_err(|param| {
            NamedEndpointError::UnresolvedTemplate {
                name: endpoint.name.to_string(),
                param,
            }
        })
    };

    let base_url = strict(url)?.trim_end_matches('/').to_string();
    let mut headers = Vec::with_capacity(endpoint.headers.len());
    for (header_name, header_value) in endpoint.headers {
        headers.push(((*header_name).to_string(), strict(header_value)?));
    }

    Ok(NamedEndpointResolution { base_url, headers })
}

/// Registry-backed [`resolve_named_endpoint`]. An integration with no descriptor
/// at all is treated as declaring nothing, so an endpoint selection against it is
/// refused rather than ignored.
pub fn resolve_named_endpoint_for(
    integration_id: &str,
    name: &str,
    params: &Value,
) -> Result<NamedEndpointResolution, NamedEndpointError> {
    match find_connection_type(integration_id) {
        Some(meta) => resolve_named_endpoint(meta, name, params),
        None => Err(NamedEndpointError::NotDeclared {
            name: name.to_string(),
            declared: Vec::new(),
        }),
    }
}

/// Generic OAuth2 client-credentials mint, fully parameter-driven. `token_auth =
/// "basic"` sends the credentials as an HTTP Basic header and keeps them OUT of
/// the form body (Okta-style); the default puts them in the body (RFC 6749).
/// The cache key folds in token_url + base_url so editing either endpoint on the
/// connection naturally misses any stale cached token.
fn describe_http_oauth2_client_credentials_auth(
    connection_id: &str,
    params: &Value,
) -> Option<DeferredAuth> {
    let token_url = first_string_param(params, &["token_url"])?;
    let client_id = first_string_param(params, &["client_id"])?;
    let client_secret = first_string_param(params, &["client_secret"])?;
    let scope = first_string_param(params, &["scope"]).unwrap_or_default();
    let base_url = first_string_param(params, &["base_url"]).unwrap_or_default();
    let use_basic = params["token_auth"].as_str() == Some("basic");

    let mut fields = vec![("grant_type".to_string(), "client_credentials".to_string())];
    if !use_basic {
        fields.push(("client_id".to_string(), client_id.clone()));
        fields.push(("client_secret".to_string(), client_secret.clone()));
    }
    if !scope.is_empty() {
        fields.push(("scope".to_string(), scope.clone()));
    }
    if let Some(audience) = first_string_param(params, &["audience"]) {
        fields.push(("audience".to_string(), audience));
    }
    if let Some(resource) = first_string_param(params, &["resource"]) {
        fields.push(("resource".to_string(), resource));
    }

    Some(DeferredAuth::OAuth2ClientCredentials {
        cache_key: token_cache::build_token_cache_key(
            connection_id,
            &[
                "http_oauth2_client_credentials",
                &token_url,
                &base_url,
                &client_id,
                &scope,
            ],
        ),
        token_url,
        header_name: "Authorization".to_string(),
        header_value_prefix: Some("Bearer ".to_string()),
        request_body: TokenRequestBody::FormUrlEncoded(fields),
        basic_auth: use_basic.then_some((client_id, client_secret)),
        default_ttl_seconds: DEFAULT_CLIENT_CREDENTIALS_TTL_SECONDS,
    })
}

/// The word before an OAuth access token in the `Authorization` header.
pub(crate) fn token_header_scheme(cfg: &OAuthConfig) -> &'static str {
    if cfg.token_header_prefix.is_empty() {
        "Bearer"
    } else {
        cfg.token_header_prefix
    }
}

fn collect_shopify_scopes(params: &Value) -> String {
    SHOPIFY_SCOPE_FIELDS
        .iter()
        .filter(|(field, _)| params[*field].as_bool().unwrap_or(false))
        .map(|(_, scope)| *scope)
        .collect::<Vec<_>>()
        .join(",")
}

/// Proxy pin base for an `openai_api_key` connection.
///
/// The stored `base_url` follows the OpenAI SDK convention and ends in `/v1`
/// (`https://api.openai.com/v1`), while every OpenAI caller sends paths that
/// already start with `/v1/` (`/v1/chat/completions`). One trailing `/v1`
/// segment is dropped so the two compose without doubling it. Connections
/// saved without a base URL keep the official API.
/// The base an OpenAI-compatible connection's requests go under: its Base
/// URL without a trailing `/v1` (the implementation asks for `/v1/...`), or
/// none when it gives none.
/// The Bedrock runtime a Bedrock API key is for: the host of its region.
/// `None` for a region that is not one: the key is sent to no host a
/// connection's parameters could otherwise point it at.
pub fn bedrock_api_key_base_url(params: &Value) -> Option<String> {
    let region = first_string_param(params, &["region"]).unwrap_or_else(|| "us-east-1".into());
    is_aws_region(&region).then(|| format!("https://bedrock-runtime.{region}.amazonaws.com"))
}

/// An AWS region's name: lowercase words and a number, joined by hyphens
/// (`us-east-1`, `us-gov-west-1`, `ap-southeast-3`).
fn is_aws_region(region: &str) -> bool {
    let parts: Vec<&str> = region.split('-').collect();
    parts.len() >= 3
        && parts.iter().all(|part| !part.is_empty())
        && parts[..parts.len() - 1]
            .iter()
            .all(|part| part.bytes().all(|b| b.is_ascii_lowercase()))
        && parts[parts.len() - 1].bytes().all(|b| b.is_ascii_digit())
}

pub fn openai_compatible_base_url(params: &Value) -> Option<String> {
    let base_url = first_string_param(params, &["base_url"])?;
    let base_url = base_url.trim_end_matches('/');
    Some(base_url.strip_suffix("/v1").unwrap_or(base_url).to_string())
}

pub fn openai_proxy_base_url(params: &Value) -> String {
    let Some(base_url) = first_string_param(params, &["base_url"]) else {
        return "https://api.openai.com".to_string();
    };
    let base_url = base_url.trim_end_matches('/');
    base_url.strip_suffix("/v1").unwrap_or(base_url).to_string()
}

pub(crate) fn first_string_param(params: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        params[*key]
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    })
}

pub(crate) fn normalize_endpoint(endpoint: &str) -> String {
    if endpoint.starts_with("http://") || endpoint.starts_with("https://") {
        endpoint.to_string()
    } else {
        format!("https://{}", endpoint)
    }
}

/// Default regional endpoint for a uniform AWS service host,
/// `https://{service}.{region}.amazonaws.com`. Correct for the many services
/// that follow the regular naming scheme (SQS, SNS, DynamoDB, Lambda, Kinesis,
/// regional STS, …). Irregular hosts (bedrock-runtime, S3 virtual-host, global
/// services like IAM, FIPS/dualstack variants) must instead set an explicit
/// `endpoint` on the connection. Used by the proxy when an agent declares its
/// AWS service and the connection pinned no explicit endpoint.
pub fn aws_default_endpoint(service: &str, region: &str) -> String {
    format!("https://{service}.{region}.amazonaws.com")
}

pub(crate) fn resolve_azure_blob_base_url(params: &Value, account_name: &str) -> Option<String> {
    if let Some(raw) = first_string_param(params, &["endpoint_override", "endpoint"]) {
        let trimmed = raw.trim_end_matches('/').to_string();
        let normalized = normalize_endpoint(&trimmed);
        // For path-style endpoints (Azurite/Azure Stack), append the account when
        // it isn't already part of the configured URL.
        if normalized.ends_with(&format!("/{}", account_name)) || account_name.is_empty() {
            return Some(normalized);
        }
        return Some(format!(
            "{}/{}",
            normalized.trim_end_matches('/'),
            account_name
        ));
    }

    if account_name.is_empty() {
        return None;
    }

    let suffix = first_string_param(params, &["endpoint_suffix"])
        .unwrap_or_else(|| "core.windows.net".to_string());
    Some(format!(
        "https://{}.blob.{}",
        account_name,
        suffix.trim_start_matches('.').trim_end_matches('/')
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_dsl::agent_meta::TokenEndpointAuth;
    use serde_json::json;

    fn oauth_cfg(
        base_url: &'static str,
        sandbox_base_url: &'static str,
        path_template: &'static str,
    ) -> OAuthConfig {
        OAuthConfig {
            auth_url: "",
            token_url: "",
            default_scopes: "",
            token_endpoint_auth: TokenEndpointAuth::FormBody,
            refresh_token_rotates: false,
            base_url,
            sandbox_base_url,
            base_url_path_template: path_template,
            extra_callback_params: &[],
            reauth_on_error_codes: &[],
            revocation_endpoint: "",
            pkce_required: false,
            params_driven: false,
            hosts: None,
            authorize_params: "",
            token_header_prefix: "",
            redirect_uri_param: "",
        }
    }

    #[test]
    fn openai_pins_the_saved_base_url_without_its_v1_segment() {
        for (params, expected) in [
            (json!({ "api_key": "sk-x" }), "https://api.openai.com"),
            (
                json!({ "api_key": "sk-x", "base_url": "  " }),
                "https://api.openai.com",
            ),
            (
                json!({ "api_key": "sk-x", "base_url": "https://api.openai.com/v1" }),
                "https://api.openai.com",
            ),
            (
                json!({ "api_key": "sk-x", "base_url": "https://llm.example/v1/" }),
                "https://llm.example",
            ),
            (
                json!({ "api_key": "sk-x", "base_url": "https://llm.example/openai/v1" }),
                "https://llm.example/openai",
            ),
            (
                json!({ "api_key": "sk-x", "base_url": "https://llm.example/v10" }),
                "https://llm.example/v10",
            ),
            (
                json!({ "api_key": "sk-x", "base_url": "https://llm.example" }),
                "https://llm.example",
            ),
        ] {
            let mut headers = HashMap::new();
            let descriptor =
                describe_connection_auth("conn", "openai_api_key", &params, &mut headers);
            assert_eq!(descriptor.base_url.as_deref(), Some(expected), "{params}");
            // The credential is seal's to attach.
            assert!(!headers.contains_key("Authorization"));
        }
    }

    #[test]
    fn mistral_pins_the_api_host() {
        let mut headers = HashMap::new();
        let descriptor = describe_connection_auth(
            "conn-1",
            "mistral_api_key",
            &json!({ "api_key": "key-value" }),
            &mut headers,
        );
        assert!(!headers.contains_key("Authorization"));
        assert_eq!(
            descriptor.base_url.as_deref(),
            Some("https://api.mistral.ai")
        );
    }

    #[test]
    fn an_openai_compatible_api_is_reached_at_its_own_base_without_v1() {
        let mut headers = HashMap::new();
        let base = |params| {
            describe_connection_auth("conn-1", "openai_compatible", &params, &mut HashMap::new())
                .base_url
        };
        assert_eq!(
            base(json!({"base_url": "https://openrouter.ai/api/v1/", "api_key": "k"})).as_deref(),
            Some("https://openrouter.ai/api")
        );
        assert_eq!(
            base(json!({"base_url": "http://vllm.internal:8000", "api_key": "k"})).as_deref(),
            Some("http://vllm.internal:8000")
        );
        // No default: without a base URL nothing is reached.
        assert_eq!(base(json!({"api_key": "k"})), None);
        let _ = describe_connection_auth(
            "conn-1",
            "openai_compatible",
            &json!({"base_url": "https://x.test", "api_key": "k"}),
            &mut headers,
        );
        assert!(!headers.contains_key("Authorization"));
    }

    #[test]
    fn a_bedrock_api_key_is_for_its_region_s_runtime_and_nowhere_else() {
        let mut headers = HashMap::new();
        let descriptor = describe_connection_auth(
            "conn-1",
            "bedrock_api_key",
            &json!({ "api_key": "key-value", "region": "eu-central-1" }),
            &mut headers,
        );
        assert!(headers.is_empty(), "the key is seal's to attach");
        assert!(descriptor.aws_signing.is_none());
        assert_eq!(
            descriptor.base_url.as_deref(),
            Some("https://bedrock-runtime.eu-central-1.amazonaws.com")
        );
        assert_eq!(
            bedrock_api_key_base_url(&json!({})).as_deref(),
            Some("https://bedrock-runtime.us-east-1.amazonaws.com")
        );
        assert!(bedrock_api_key_base_url(&json!({"region": "us-gov-west-1"})).is_some());
        for region in [
            "evil.example.com/x",
            "us-east-1.attacker",
            "US-EAST-1",
            "us-east",
            "-1",
            "a--1",
        ] {
            assert_eq!(
                bedrock_api_key_base_url(&json!({ "region": region })),
                None,
                "{region}"
            );
        }
    }

    #[test]
    fn anthropic_pins_the_api_host_and_version() {
        let mut headers = HashMap::new();
        let descriptor = describe_connection_auth(
            "conn-1",
            "anthropic_api_key",
            &json!({ "api_key": "key-value" }),
            &mut headers,
        );
        // The credential is seal's to attach.
        assert!(!headers.contains_key("x-api-key"));
        assert_eq!(
            headers.get("anthropic-version").map(String::as_str),
            Some(ANTHROPIC_API_VERSION)
        );
        assert_eq!(
            descriptor.base_url.as_deref(),
            Some("https://api.anthropic.com")
        );
    }

    #[test]
    fn gemini_pins_the_api_host() {
        let mut headers = HashMap::new();
        let descriptor = describe_connection_auth(
            "conn-1",
            "gemini_api_key",
            &json!({ "api_key": "key-value" }),
            &mut headers,
        );
        // The credential is seal's to attach.
        assert!(!headers.contains_key("x-goog-api-key"));
        assert!(!headers.contains_key("Authorization"));
        assert_eq!(
            descriptor.base_url.as_deref(),
            Some("https://generativelanguage.googleapis.com/v1beta")
        );
    }

    #[test]
    fn pipedrive_pins_the_api_host() {
        let mut headers = HashMap::new();
        let descriptor = describe_connection_auth(
            "conn-1",
            "pipedrive_api_token",
            &json!({ "api_token": "token-value" }),
            &mut headers,
        );
        // The credential is seal's to attach.
        assert!(!headers.contains_key("x-api-token"));
        assert!(!headers.contains_key("Authorization"));
        assert_eq!(
            descriptor.base_url.as_deref(),
            Some("https://api.pipedrive.com")
        );
    }

    #[test]
    fn shippo_pins_host_and_version() {
        let mut headers = HashMap::new();
        let descriptor = describe_connection_auth(
            "conn-1",
            "shippo_api_token",
            &json!({ "api_token": "token-value" }),
            &mut headers,
        );
        // The credential is seal's to attach.
        assert!(!headers.contains_key("Authorization"));
        assert_eq!(
            headers.get("SHIPPO-API-VERSION").map(String::as_str),
            Some(SHIPPO_API_VERSION)
        );
        assert_eq!(
            descriptor.base_url.as_deref(),
            Some("https://api.goshippo.com")
        );
    }

    #[test]
    fn bigcommerce_pins_the_stores_path() {
        let mut headers = HashMap::new();
        let descriptor = describe_connection_auth(
            "conn-1",
            "bigcommerce_api_token",
            &json!({
                "store_hash": "https://api.bigcommerce.com/stores/abc123/v3/",
                "access_token": "token-value"
            }),
            &mut headers,
        );
        // The credential is seal's to attach.
        assert!(!headers.contains_key("X-Auth-Token"));
        assert_eq!(
            descriptor.base_url.as_deref(),
            Some("https://api.bigcommerce.com/stores/abc123")
        );
    }

    #[test]
    fn bigcommerce_with_an_invalid_store_hash_has_no_base_url() {
        for store_hash in [json!("abc/../other"), json!(""), Value::Null] {
            let mut headers = HashMap::new();
            let descriptor = describe_connection_auth(
                "conn-1",
                "bigcommerce_api_token",
                &json!({ "store_hash": store_hash, "access_token": "token-value" }),
                &mut headers,
            );
            assert_eq!(descriptor.base_url, None, "{store_hash}");
        }
    }

    #[test]
    fn magento_pins_the_stores_address() {
        let mut headers = HashMap::new();
        let descriptor = describe_connection_auth(
            "conn-1",
            "magento_access_token",
            &json!({
                "store_url": "https://example.com/shop/rest/V1/",
                "access_token": "token-value"
            }),
            &mut headers,
        );
        // The credential is seal's to attach.
        assert!(!headers.contains_key("Authorization"));
        assert_eq!(
            descriptor.base_url.as_deref(),
            Some("https://example.com/shop")
        );
    }

    #[test]
    fn dropbox_oauth_resolves_rpc_base_and_content_endpoint() {
        let mut headers = HashMap::new();
        let params = json!({
            "client_id": "app_key",
            "client_secret": {"$sealed": {}},
        });
        let descriptor = describe_connection_auth("conn-1", "dropbox_oauth", &params, &mut headers);
        assert!(headers.is_empty());
        assert_eq!(
            descriptor.base_url.as_deref(),
            Some("https://api.dropboxapi.com")
        );
        let content = resolve_named_endpoint_for("dropbox_oauth", "content", &params).unwrap();
        assert_eq!(content.base_url, "https://content.dropboxapi.com");
        assert!(content.headers.is_empty());
    }

    #[test]
    fn braintree_pins_the_environments_host() {
        for (environment, expected) in [
            (
                json!("sandbox"),
                Some("https://payments.sandbox.braintree-api.com"),
            ),
            (
                json!("production"),
                Some("https://payments.braintree-api.com"),
            ),
            (Value::Null, Some("https://payments.braintree-api.com")),
            (json!("staging"), None),
            (json!(1), None),
        ] {
            let mut headers = HashMap::new();
            let descriptor = describe_connection_auth(
                "conn-1",
                "braintree_api_keys",
                &json!({
                    "environment": environment,
                    "public_key": "pub",
                    "private_key": "secret"
                }),
                &mut headers,
            );
            // The credential is seal's to attach.
            assert!(!headers.contains_key("Authorization"));
            assert_eq!(descriptor.base_url.as_deref(), expected, "{environment}");
            assert!(descriptor.deferred_auth.is_none());
        }
    }

    #[test]
    fn sendgrid_auth_pins_region_base_url_and_leaves_api_key_to_seal() {
        for (region, expected) in [
            (json!("global"), Some("https://api.sendgrid.com")),
            (json!("eu"), Some("https://api.eu.sendgrid.com")),
            (Value::Null, Some("https://api.sendgrid.com")),
            (json!(""), Some("https://api.sendgrid.com")),
            (json!("us"), None),
            (json!("evil.example"), None),
            (json!(123), None),
        ] {
            let mut headers = HashMap::new();
            let descriptor = describe_connection_auth(
                "conn-sg",
                "sendgrid_api_key",
                &json!({"region": region, "api_key": "SG.dummy"}),
                &mut headers,
            );
            assert!(!headers.contains_key("Authorization"));
            assert_eq!(descriptor.base_url.as_deref(), expected, "{region}");
            assert!(descriptor.deferred_auth.is_none());
        }
    }

    #[test]
    fn freshdesk_auth_pins_subdomain_base_url_and_leaves_api_key_to_seal() {
        for (case, subdomain, expected) in [
            ("bare", json!("acme"), Some("https://acme.freshdesk.com")),
            (
                "full_url",
                json!("https://acme.freshdesk.com/a/tickets"),
                Some("https://acme.freshdesk.com"),
            ),
            ("myfreshworks", json!("acme.myfreshworks.com"), None),
            ("other_host", json!("evil.example"), None),
            ("blank", json!("   "), None),
            ("null", Value::Null, None),
            ("number", json!(123), None),
        ] {
            let mut headers = HashMap::new();
            let descriptor = describe_connection_auth(
                "conn-fd",
                "freshdesk_api_key",
                &json!({"subdomain": subdomain, "api_key": {"$sealed": {"envelope": {}}}}),
                &mut headers,
            );
            assert!(!headers.contains_key("Authorization"), "{case}");
            assert_eq!(descriptor.base_url.as_deref(), expected, "{case}");
            assert!(descriptor.deferred_auth.is_none(), "{case}");
        }
    }

    #[test]
    fn twilio_auth_pins_account_base_url_and_leaves_credentials_to_seal() {
        let account_sid = "ACaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let expected_url = format!("https://api.twilio.com/2010-04-01/Accounts/{account_sid}");
        for (sid, expected) in [
            (json!(account_sid), Some(expected_url.as_str())),
            (json!("ACbad"), None),
            (json!("../other"), None),
            (Value::Null, None),
        ] {
            let mut headers = HashMap::new();
            let descriptor = describe_connection_auth(
                "conn-1",
                "twilio_credentials",
                &json!({"account_sid": sid, "auth_token": "secret"}),
                &mut headers,
            );
            assert!(!headers.contains_key("Authorization"));
            assert_eq!(descriptor.base_url.as_deref(), expected, "{sid}");
            assert!(descriptor.deferred_auth.is_none());
        }
    }

    #[test]
    fn woocommerce_pins_the_stores_address() {
        let mut headers = HashMap::new();
        let descriptor = describe_connection_auth(
            "conn-1",
            "woocommerce_api_key",
            &json!({
                "store_url": "https://example.com/shop/wp-json/wc/v3/",
                "consumer_key": "ck_abc",
                "consumer_secret": "cs_secret"
            }),
            &mut headers,
        );
        // The credential is seal's to attach.
        assert!(!headers.contains_key("Authorization"));
        assert_eq!(
            descriptor.base_url.as_deref(),
            Some("https://example.com/shop")
        );
        let mut headers = HashMap::new();
        let descriptor = describe_connection_auth(
            "conn-1",
            "woocommerce_api_key",
            &json!({"store_url": "https://shop.example.com?x=1", "consumer_key": "ck_abc"}),
            &mut headers,
        );
        assert_eq!(descriptor.base_url, None);
    }

    #[test]
    fn magento_with_an_invalid_store_url_has_no_base_url() {
        for store_url in [
            json!("https://user@shop.example.com"),
            json!("shop.example.com"),
            json!(""),
            Value::Null,
        ] {
            let mut headers = HashMap::new();
            let descriptor = describe_connection_auth(
                "conn-1",
                "magento_access_token",
                &json!({ "store_url": store_url, "access_token": "token-value" }),
                &mut headers,
            );
            assert_eq!(descriptor.base_url, None, "{store_url}");
        }
    }

    #[test]
    fn http_basic_goes_to_its_base_url() {
        let mut headers = HashMap::new();
        let descriptor = describe_connection_auth(
            "conn-1",
            "http_basic",
            &json!({ "username": "user", "password": "pa:ss", "base_url": "https://api.example.com" }),
            &mut headers,
        );
        // The credential is seal's to attach.
        assert!(!headers.contains_key("Authorization"));
        assert_eq!(
            descriptor.base_url.as_deref(),
            Some("https://api.example.com")
        );

        // A username with a colon cannot be encoded: no credential is sent.
        let mut headers = HashMap::new();
        describe_connection_auth(
            "conn-1",
            "http_basic",
            &json!({ "username": "us:er", "password": "x", "base_url": "https://api.example.com" }),
            &mut headers,
        );
        assert!(!headers.contains_key("Authorization"));
    }

    #[test]
    fn xero_names_the_authorized_organisation_in_every_request() {
        let mut headers = HashMap::new();
        let descriptor = describe_connection_auth(
            "conn-1",
            "xero_oauth",
            &json!({
                "client_id": "client",
                "client_secret": "secret",
                "access_token": "access",
                "tenant_id": "a3b9b4c0-1d2e-4f50-8a6b-7c8d9e0f1a2b",
            }),
            &mut headers,
        );
        assert_eq!(descriptor.base_url.as_deref(), Some("https://api.xero.com"));
        assert_eq!(
            headers.get("xero-tenant-id").map(String::as_str),
            Some("a3b9b4c0-1d2e-4f50-8a6b-7c8d9e0f1a2b")
        );
        // The credential is seal's to attach.
        assert!(!headers.contains_key("Authorization"));
    }

    #[test]
    fn xero_without_an_organisation_has_no_destination() {
        for tenant in [json!(null), json!(""), json!("not-a-uuid"), json!(42)] {
            for tokens in [
                json!({ "access_token": "access" }),
                json!({ "access_token": "access", "refresh_token": "refresh" }),
            ] {
                let mut params = json!({ "client_id": "client", "tenant_id": tenant });
                params
                    .as_object_mut()
                    .unwrap()
                    .extend(tokens.as_object().unwrap().clone());
                let mut headers = HashMap::new();
                let descriptor =
                    describe_connection_auth("conn-1", "xero_oauth", &params, &mut headers);
                assert_eq!(descriptor.base_url, None, "{params}");
                assert!(descriptor.deferred_auth.is_none(), "{params}");
                assert!(headers.is_empty(), "{params}: {headers:?}");
            }
        }
    }

    #[test]
    fn freshbooks_requests_go_under_the_connections_account() {
        let mut headers = HashMap::new();
        let descriptor = describe_connection_auth(
            "conn-1",
            "freshbooks_oauth",
            &json!({
                "client_id": "client",
                "client_secret": "secret",
                "access_token": "access",
                "account_id": "zDmNq",
            }),
            &mut headers,
        );
        assert_eq!(
            descriptor.base_url.as_deref(),
            Some("https://api.freshbooks.com/accounting/account/zDmNq")
        );
        // The credential is seal's to attach.
        assert!(!headers.contains_key("Authorization"));
    }

    #[test]
    fn freshbooks_without_an_account_has_no_destination() {
        for account in [
            json!(null),
            json!(""),
            json!(42),
            json!("../users"),
            json!("zDmNq/clients"),
            json!("zDm%2FNq"),
            json!("zDm Nq"),
        ] {
            let params = json!({
                "client_id": "client",
                "access_token": "access",
                "refresh_token": "refresh",
                "account_id": account,
            });
            let mut headers = HashMap::new();
            let descriptor =
                describe_connection_auth("conn-1", "freshbooks_oauth", &params, &mut headers);
            assert_eq!(descriptor.base_url, None, "{params}");
            assert!(descriptor.deferred_auth.is_none(), "{params}");
            assert!(headers.is_empty(), "{params}: {headers:?}");
        }
    }

    fn zoho_params(extra: Value) -> Value {
        let mut params = json!({ "client_id": "1000.client", "client_secret": {"$sealed": {}} });
        params
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        params
    }

    #[test]
    fn zoho_requests_go_to_the_data_centres_hosts() {
        let cfg = find_connection_type("zoho_crm_oauth")
            .and_then(|meta| meta.oauth_config)
            .unwrap();
        for (region, token_url, base_url) in [
            (
                json!({}),
                "https://accounts.zoho.com/oauth/v2/token",
                "https://www.zohoapis.com",
            ),
            (
                json!({ "data_center": "eu", "environment": "developer" }),
                "https://accounts.zoho.eu/oauth/v2/token",
                "https://developer.zohoapis.eu",
            ),
            (
                json!({ "data_center": "ca", "environment": "sandbox" }),
                "https://accounts.zohocloud.ca/oauth/v2/token",
                "https://sandbox.zohoapis.ca",
            ),
        ] {
            let mut params = zoho_params(json!({ "refresh_token": {"$sealed": {}} }));
            params
                .as_object_mut()
                .unwrap()
                .extend(region.as_object().unwrap().clone());
            let mut headers = HashMap::new();
            let descriptor =
                describe_connection_auth("conn-1", "zoho_crm_oauth", &params, &mut headers);
            assert_eq!(descriptor.base_url.as_deref(), Some(base_url), "{region}");
            // The tokens are seal's to refresh and to attach.
            assert!(headers.is_empty(), "{region}: {headers:?}");
            let effective = resolve_effective_oauth_config(cfg, &params);
            assert_eq!(effective.token_url, token_url, "{region}");
            assert!(matches!(
                effective.token_endpoint_auth,
                TokenEndpointAuth::FormBody
            ));
        }
        assert_eq!(token_header_scheme(cfg), "Zoho-oauthtoken");
    }

    #[test]
    fn zoho_authorizes_at_its_data_centre() {
        let cfg = find_connection_type("zoho_crm_oauth")
            .and_then(|meta| meta.oauth_config)
            .unwrap();
        let effective = resolve_effective_oauth_config(cfg, &json!({ "data_center": "jp" }));
        assert_eq!(effective.auth_url, "https://accounts.zoho.jp/oauth/v2/auth");
        assert_eq!(
            effective.token_url,
            "https://accounts.zoho.jp/oauth/v2/token"
        );
        // No guess for a data centre the table does not know.
        let unknown = resolve_effective_oauth_config(cfg, &json!({ "data_center": "mars" }));
        assert_eq!(
            (unknown.auth_url.as_str(), unknown.token_url.as_str()),
            ("", "")
        );
        // A connection whose environment has no API host in its data centre
        // can still be authorized again.
        let stale = resolve_effective_oauth_config(
            cfg,
            &json!({ "data_center": "cn", "environment": "developer" }),
        );
        assert_eq!(stale.auth_url, "https://accounts.zoho.com.cn/oauth/v2/auth");
    }

    #[test]
    fn zoho_without_a_known_region_has_no_destination() {
        for region in [
            json!({ "data_center": "mars" }),
            json!({ "data_center": "cn", "environment": "developer" }),
            json!({ "environment": "staging" }),
        ] {
            let mut params = zoho_params(json!({
                "access_token": {"$sealed": {}},
                "refresh_token": {"$sealed": {}},
            }));
            params
                .as_object_mut()
                .unwrap()
                .extend(region.as_object().unwrap().clone());
            let mut headers = HashMap::new();
            let descriptor =
                describe_connection_auth("conn-1", "zoho_crm_oauth", &params, &mut headers);
            assert_eq!(descriptor.base_url, None, "{region}");
            assert!(descriptor.deferred_auth.is_none(), "{region}");
            assert!(headers.is_empty(), "{region}: {headers:?}");
        }
    }

    #[test]
    fn ebay_requests_go_to_its_environments_hosts_with_basic_client_auth() {
        let cfg = find_connection_type("ebay_oauth")
            .and_then(|meta| meta.oauth_config)
            .unwrap();
        for (environment, token_url, base_url) in [
            (
                "production",
                "https://api.ebay.com/identity/v1/oauth2/token",
                "https://api.ebay.com",
            ),
            (
                "sandbox",
                "https://api.sandbox.ebay.com/identity/v1/oauth2/token",
                "https://api.sandbox.ebay.com",
            ),
        ] {
            let params = json!({
                "client_id": "App-1",
                "client_secret": {"$sealed": {}},
                "ru_name": "App-RuName",
                "environment": environment,
                "refresh_token": {"$sealed": {}},
            });
            let mut headers = HashMap::new();
            let descriptor =
                describe_connection_auth("conn-1", "ebay_oauth", &params, &mut headers);
            assert_eq!(
                descriptor.base_url.as_deref(),
                Some(base_url),
                "{environment}"
            );
            // The tokens are seal's to refresh and to attach.
            assert!(headers.is_empty(), "{environment}: {headers:?}");
            let effective = resolve_effective_oauth_config(cfg, &params);
            assert_eq!(effective.token_url, token_url, "{environment}");
            assert!(matches!(
                effective.token_endpoint_auth,
                TokenEndpointAuth::HttpBasic
            ));
        }
        assert_eq!(token_header_scheme(cfg), "Bearer");
        // An environment eBay does not run: no destination.
        let mut headers = HashMap::new();
        let descriptor = describe_connection_auth(
            "conn-1",
            "ebay_oauth",
            &json!({ "client_id": "App-1", "environment": "staging",
                     "access_token": {"$sealed": {}}, "refresh_token": {"$sealed": {}} }),
            &mut headers,
        );
        assert_eq!(descriptor.base_url, None);
        assert!(descriptor.deferred_auth.is_none());
        assert!(headers.is_empty(), "{headers:?}");
    }

    #[test]
    fn jira_token_goes_to_the_site() {
        let mut headers = HashMap::new();
        let descriptor = describe_connection_auth(
            "conn-1",
            "jira_api_token",
            &json!({ "site": "acme", "email": "me@example.com", "api_token": {"$sealed": {}} }),
            &mut headers,
        );
        // The credential is seal's to attach.
        assert!(!headers.contains_key("Authorization"));
        assert_eq!(
            descriptor.base_url.as_deref(),
            Some("https://acme.atlassian.net")
        );
    }

    #[test]
    fn jira_scoped_token_goes_through_the_gateway() {
        let mut headers = HashMap::new();
        let descriptor = describe_connection_auth(
            "conn-1",
            "jira_api_token",
            &json!({
                "site": "acme",
                "email": "me@example.com",
                "api_token": {"$sealed": {}},
                "cloud_id": "fff89a1a-52c8-11e5-91b2-3c15c2bd8caa-ecosystem",
            }),
            &mut headers,
        );
        assert_eq!(
            descriptor.base_url.as_deref(),
            Some(
                "https://api.atlassian.com/ex/jira/fff89a1a-52c8-11e5-91b2-3c15c2bd8caa-ecosystem"
            )
        );
    }

    #[test]
    fn jira_invalid_site_or_cloud_id_leaves_no_base_url() {
        for params in [
            json!({ "site": "acme.evil.com", "email": "e", "api_token": {"$sealed": {}} }),
            json!({ "site": "acme", "cloud_id": "../../evil", "email": "e", "api_token": {"$sealed": {}} }),
            json!({ "site": "acme", "email": "e" }),
            json!({ "site": "acme", "api_token": {"$sealed": {}} }),
            json!({ "site": "acme", "email": " ", "api_token": {"$sealed": {}} }),
            json!({ "site": "acme", "email": "e", "api_token": "" }),
        ] {
            let descriptor =
                describe_connection_auth("conn-1", "jira_api_token", &params, &mut HashMap::new());
            assert_eq!(descriptor.base_url, None, "{params}");
        }
    }

    #[test]
    fn shopware_client_credentials_mint_a_bearer_token_on_the_store() {
        let mut headers = HashMap::new();
        let descriptor = describe_connection_auth(
            "conn-1",
            "shopware_client_credentials",
            &json!({
                "store_url": "https://example.com/shop/admin#/sw/dashboard/index",
                "client_id": " SWIAEXAMPLE\n",
                "client_secret": "csec"
            }),
            &mut headers,
        );
        assert!(headers.is_empty());
        assert_eq!(
            descriptor.base_url.as_deref(),
            Some("https://example.com/shop")
        );
        match descriptor.deferred_auth {
            Some(DeferredAuth::OAuth2ClientCredentials {
                token_url,
                header_name,
                header_value_prefix,
                request_body: TokenRequestBody::Json(body),
                basic_auth,
                ..
            }) => {
                assert_eq!(token_url, "https://example.com/shop/api/oauth/token");
                assert_eq!(header_name, "Authorization");
                assert_eq!(header_value_prefix.as_deref(), Some("Bearer "));
                assert!(basic_auth.is_none());
                assert_eq!(
                    body,
                    json!({
                        "grant_type": "client_credentials",
                        "client_id": "SWIAEXAMPLE",
                        "client_secret": "csec",
                    })
                );
            }
            _ => panic!("expected a JSON client-credentials token request"),
        }
    }

    #[test]
    fn shopware_without_a_valid_store_or_key_id_requests_no_token() {
        for params in [
            json!({"store_url": "https://shop.example.com?x=1", "client_id": "SWIA", "client_secret": "s"}),
            json!({"store_url": "shop.example.com", "client_id": "SWIA", "client_secret": "s"}),
            json!({"store_url": "https://shop.example.com", "client_id": " ", "client_secret": "s"}),
            json!({"store_url": "https://shop.example.com", "client_secret": "s"}),
        ] {
            let descriptor = describe_connection_auth(
                "conn-1",
                "shopware_client_credentials",
                &params,
                &mut HashMap::new(),
            );
            assert!(descriptor.deferred_auth.is_none(), "{params}");
        }
    }

    #[test]
    fn prestashop_client_credentials_mint_a_bearer_token_on_the_store() {
        let mut headers = HashMap::new();
        let descriptor = describe_connection_auth(
            "conn-1",
            "prestashop_client_credentials",
            &json!({
                "store_url": "https://example.com/shop/admin-api/",
                "client_id": " ps-client\n",
                "client_secret": "csec"
            }),
            &mut headers,
        );
        assert!(headers.is_empty());
        assert_eq!(
            descriptor.base_url.as_deref(),
            Some("https://example.com/shop")
        );
        match descriptor.deferred_auth {
            Some(DeferredAuth::OAuth2ClientCredentials {
                token_url,
                header_name,
                header_value_prefix,
                request_body: TokenRequestBody::FormUrlEncoded(fields),
                basic_auth,
                ..
            }) => {
                assert_eq!(token_url, "https://example.com/shop/admin-api/access_token");
                assert_eq!(header_name, "Authorization");
                assert_eq!(header_value_prefix.as_deref(), Some("Bearer "));
                assert!(basic_auth.is_none());
                assert_eq!(
                    fields,
                    vec![
                        ("grant_type".to_string(), "client_credentials".to_string()),
                        ("client_id".to_string(), "ps-client".to_string()),
                        ("client_secret".to_string(), "csec".to_string()),
                        ("scope".to_string(), PRESTASHOP_DEFAULT_SCOPE.to_string()),
                    ]
                );
            }
            _ => panic!("expected a form-urlencoded client-credentials token request"),
        }
    }

    #[test]
    fn prestashop_client_credentials_honors_custom_scope_and_rejects_invalid_params() {
        let mut headers = HashMap::new();
        let descriptor = describe_connection_auth(
            "conn-1",
            "prestashop_client_credentials",
            &json!({
                "store_url": "https://shop.example.com",
                "client_id": "cid",
                "client_secret": "csec",
                "scope": " product_read category_read "
            }),
            &mut headers,
        );
        match descriptor.deferred_auth {
            Some(DeferredAuth::OAuth2ClientCredentials {
                request_body: TokenRequestBody::FormUrlEncoded(fields),
                ..
            }) => {
                assert!(fields.contains(&(
                    "scope".to_string(),
                    "product_read category_read".to_string()
                )));
            }
            _ => panic!("expected a form-urlencoded client-credentials token request"),
        }

        for params in [
            json!({"store_url": "https://shop.example.com?x=1", "client_id": "cid", "client_secret": "s"}),
            json!({"store_url": "shop.example.com", "client_id": "cid", "client_secret": "s"}),
            json!({"store_url": "https://shop.example.com", "client_id": " ", "client_secret": "s"}),
            json!({"store_url": "https://shop.example.com", "client_secret": "s"}),
            json!({"store_url": "https://shop.example.com", "client_id": "cid", "client_secret": "s", "scope": 123}),
        ] {
            let descriptor = describe_connection_auth(
                "conn-1",
                "prestashop_client_credentials",
                &params,
                &mut HashMap::new(),
            );
            assert!(descriptor.deferred_auth.is_none());
        }
    }

    #[test]
    fn zendesk_client_credentials_mint_a_bearer_token_on_the_account() {
        let mut headers = HashMap::new();
        let descriptor = describe_connection_auth(
            "conn-1",
            "zendesk_client_credentials",
            &json!({ "subdomain": "acme", "client_id": "runtara", "client_secret": "csec" }),
            &mut headers,
        );
        assert!(headers.is_empty());
        assert_eq!(
            descriptor.base_url.as_deref(),
            Some("https://acme.zendesk.com")
        );
        match descriptor.deferred_auth {
            Some(DeferredAuth::OAuth2ClientCredentials {
                token_url,
                header_name,
                header_value_prefix,
                request_body: TokenRequestBody::Json(body),
                basic_auth,
                ..
            }) => {
                assert_eq!(token_url, "https://acme.zendesk.com/oauth/tokens");
                assert_eq!(header_name, "Authorization");
                assert_eq!(header_value_prefix.as_deref(), Some("Bearer "));
                assert!(basic_auth.is_none());
                assert_eq!(
                    body,
                    json!({
                        "grant_type": "client_credentials",
                        "client_id": "runtara",
                        "client_secret": "csec",
                        "scope": "read write",
                        "expires_in": DEFAULT_CLIENT_CREDENTIALS_TTL_SECONDS,
                    })
                );
            }
            _ => panic!("expected a JSON client-credentials token request"),
        }
    }

    #[test]
    fn zendesk_foreign_subdomain_leaves_no_destination() {
        let mut headers = HashMap::new();
        let descriptor = describe_connection_auth(
            "conn-1",
            "zendesk_client_credentials",
            &json!({ "subdomain": "evil.com#", "client_id": "c", "client_secret": "s" }),
            &mut headers,
        );
        assert_eq!(descriptor.base_url, None);
        assert!(descriptor.deferred_auth.is_none());
    }

    #[test]
    fn ups_client_credentials_mint_on_the_environments_host() {
        for (environment, host) in [
            (Some("sandbox"), "https://wwwcie.ups.com"),
            (Some("production"), "https://onlinetools.ups.com"),
            (None, "https://onlinetools.ups.com"),
        ] {
            let mut params = json!({ "client_id": "cid", "client_secret": "csec" });
            if let Some(environment) = environment {
                params["environment"] = json!(environment);
            }
            let mut headers = HashMap::new();
            let descriptor =
                describe_connection_auth("conn-1", "ups_client_credentials", &params, &mut headers);
            assert_eq!(descriptor.base_url.as_deref(), Some(host));
            match descriptor.deferred_auth {
                Some(DeferredAuth::OAuth2ClientCredentials {
                    token_url,
                    header_name,
                    header_value_prefix,
                    request_body: TokenRequestBody::FormUrlEncoded(fields),
                    basic_auth,
                    ..
                }) => {
                    assert_eq!(token_url, format!("{host}/security/v1/oauth/token"));
                    assert_eq!(header_name, "Authorization");
                    assert_eq!(header_value_prefix.as_deref(), Some("Bearer "));
                    // The credentials go in the Basic header, not the form.
                    assert_eq!(
                        fields,
                        [("grant_type".to_string(), "client_credentials".to_string())]
                    );
                    assert_eq!(basic_auth, Some(("cid".to_string(), "csec".to_string())));
                }
                _ => panic!("expected a form client-credentials token request"),
            }
        }
    }

    #[test]
    fn ups_requests_carry_a_fresh_transaction_id() {
        let params = json!({ "environment": "sandbox", "client_id": "c", "client_secret": "s" });
        let mut first = HashMap::new();
        describe_connection_auth("conn-1", "ups_client_credentials", &params, &mut first);
        let mut second = HashMap::new();
        describe_connection_auth("conn-1", "ups_client_credentials", &params, &mut second);
        let id = &first["transId"];
        assert_eq!(id.len(), 32, "{id}");
        assert!(id.chars().all(|c| c.is_ascii_hexdigit()), "{id}");
        assert_ne!(id, &second["transId"]);
        assert_eq!(first["transactionSrc"], "runtara");
    }

    #[test]
    fn ups_unknown_environment_leaves_no_destination() {
        let mut headers = HashMap::new();
        let descriptor = describe_connection_auth(
            "conn-1",
            "ups_client_credentials",
            &json!({ "environment": "evil.com", "client_id": "c", "client_secret": "s" }),
            &mut headers,
        );
        assert_eq!(descriptor.base_url, None);
        assert!(descriptor.deferred_auth.is_none());
    }

    #[test]
    fn paypal_client_credentials_mint_on_the_environments_host() {
        for (environment, host) in [
            (Some("sandbox"), "https://api-m.sandbox.paypal.com"),
            (Some("production"), "https://api-m.paypal.com"),
            (None, "https://api-m.paypal.com"),
        ] {
            let mut params = json!({ "client_id": "cid", "client_secret": "csec" });
            if let Some(environment) = environment {
                params["environment"] = json!(environment);
            }
            let mut headers = HashMap::new();
            let descriptor = describe_connection_auth(
                "conn-1",
                "paypal_client_credentials",
                &params,
                &mut headers,
            );
            assert_eq!(descriptor.base_url.as_deref(), Some(host));
            assert!(headers.is_empty(), "{headers:?}");
            match descriptor.deferred_auth {
                Some(DeferredAuth::OAuth2ClientCredentials {
                    token_url,
                    header_value_prefix,
                    request_body: TokenRequestBody::FormUrlEncoded(fields),
                    basic_auth,
                    ..
                }) => {
                    assert_eq!(token_url, format!("{host}/v1/oauth2/token"));
                    assert_eq!(header_value_prefix.as_deref(), Some("Bearer "));
                    // The credentials go in the Basic header, not the form.
                    assert_eq!(
                        fields,
                        [("grant_type".to_string(), "client_credentials".to_string())]
                    );
                    assert_eq!(basic_auth, Some(("cid".to_string(), "csec".to_string())));
                }
                _ => panic!("expected a form client-credentials token request"),
            }
        }
        // An environment PayPal does not run, or one that is no string: no
        // destination, no token. A null one is production, as the extractor
        // reads it.
        for environment in [json!("evil.com"), json!(1)] {
            let mut headers = HashMap::new();
            let descriptor = describe_connection_auth(
                "conn-1",
                "paypal_client_credentials",
                &json!({ "environment": environment, "client_id": "c", "client_secret": "s" }),
                &mut headers,
            );
            assert_eq!(descriptor.base_url, None, "{environment}");
            assert!(descriptor.deferred_auth.is_none(), "{environment}");
        }
        let mut headers = HashMap::new();
        let descriptor = describe_connection_auth(
            "conn-1",
            "paypal_client_credentials",
            &json!({ "environment": null, "client_id": "c", "client_secret": "s" }),
            &mut headers,
        );
        assert_eq!(
            descriptor.base_url.as_deref(),
            Some("https://api-m.paypal.com")
        );
    }

    #[test]
    fn zapier_client_credentials_mint_form_body_with_external_scope() {
        let mut headers = HashMap::new();
        let descriptor = describe_connection_auth(
            "conn-zapier",
            "zapier_client_credentials",
            &json!({ "client_id": " cid-1 ", "client_secret": " csec-1 " }),
            &mut headers,
        );
        assert_eq!(
            descriptor.base_url.as_deref(),
            Some("https://api.zapier.com")
        );
        assert!(headers.is_empty());
        match descriptor.deferred_auth {
            Some(DeferredAuth::OAuth2ClientCredentials {
                token_url,
                header_name,
                header_value_prefix,
                request_body: TokenRequestBody::FormUrlEncoded(fields),
                basic_auth,
                default_ttl_seconds,
                ..
            }) => {
                assert_eq!(token_url, "https://zapier.com/oauth/token");
                assert_eq!(header_name, "Authorization");
                assert_eq!(header_value_prefix.as_deref(), Some("Bearer "));
                assert_eq!(basic_auth, None);
                assert_eq!(default_ttl_seconds, 36_000);
                assert_eq!(
                    fields,
                    [
                        ("grant_type".to_string(), "client_credentials".to_string()),
                        ("client_id".to_string(), "cid-1".to_string()),
                        ("client_secret".to_string(), "csec-1".to_string()),
                        ("scope".to_string(), "external".to_string()),
                        ("audience".to_string(), "zapier.com".to_string()),
                    ]
                );
            }
            _ => panic!("expected a form client-credentials token request"),
        }

        // Missing or blank client_id fails closed with no base_url and no auth;
        // a valid client_id with a blank client_secret still has no deferred auth.
        for (bad, expected_base) in [
            (
                json!({ "client_id": "   ", "client_secret": "csec-1" }),
                None,
            ),
            (json!({ "client_secret": "csec-1" }), None),
            (
                json!({ "client_id": "cid-1", "client_secret": "   " }),
                Some("https://api.zapier.com"),
            ),
        ] {
            let mut headers = HashMap::new();
            let descriptor = describe_connection_auth(
                "conn-zapier",
                "zapier_client_credentials",
                &bad,
                &mut headers,
            );
            assert_eq!(descriptor.base_url.as_deref(), expected_base);
            assert!(descriptor.deferred_auth.is_none());
        }
    }

    #[test]
    fn resolve_oauth_base_url_static_host() {
        let cfg = oauth_cfg("https://api.hubapi.com", "", "");
        assert_eq!(
            resolve_oauth_base_url(&cfg, &json!({})).as_deref(),
            Some("https://api.hubapi.com")
        );
    }

    #[test]
    fn resolve_oauth_base_url_none_when_no_host() {
        let cfg = oauth_cfg("", "", "");
        assert_eq!(resolve_oauth_base_url(&cfg, &json!({})), None);
    }

    #[test]
    fn resolve_oauth_base_url_env_select_and_template() {
        let cfg = oauth_cfg(
            "https://quickbooks.api.intuit.com",
            "https://sandbox-quickbooks.api.intuit.com",
            "/v3/company/{realm_id}",
        );
        // production host + realm path
        assert_eq!(
            resolve_oauth_base_url(&cfg, &json!({"environment":"production","realm_id":"123"}))
                .as_deref(),
            Some("https://quickbooks.api.intuit.com/v3/company/123")
        );
        // sandbox host selected by the environment param
        assert_eq!(
            resolve_oauth_base_url(&cfg, &json!({"environment":"sandbox","realm_id":"123"}))
                .as_deref(),
            Some("https://sandbox-quickbooks.api.intuit.com/v3/company/123")
        );
        // no environment param → defaults to the production host
        assert_eq!(
            resolve_oauth_base_url(&cfg, &json!({"realm_id":"456"})).as_deref(),
            Some("https://quickbooks.api.intuit.com/v3/company/456")
        );
    }

    // ── Named endpoints ──────────────────────────────────────────────────────

    use runtara_dsl::agent_meta::{ConnectionTypeMeta, NamedEndpoint};

    static TEST_ENDPOINTS: &[NamedEndpoint] = &[
        NamedEndpoint {
            name: "graphql",
            url: "https://qb.api.intuit.com/graphql",
            sandbox_url: "https://sandbox-qb.api.intuit.com/graphql",
            headers: &[("Intuit-Realm-Id", "{realm_id}")],
        },
        NamedEndpoint {
            name: "no-sandbox",
            url: "https://api.example.com/v1/{realm_id}",
            sandbox_url: "",
            headers: &[],
        },
    ];

    fn meta_with(named_endpoints: &'static [NamedEndpoint]) -> ConnectionTypeMeta {
        ConnectionTypeMeta {
            integration_id: "fixture",
            display_name: "Fixture",
            description: None,
            category: None,
            service_id: None,
            auth_type: None,
            fields: &[],
            sections: &[],
            oauth_config: None,
            named_endpoints,
        }
    }

    #[test]
    fn named_endpoint_resolves_url_and_templated_header() {
        let resolved = resolve_named_endpoint(
            &meta_with(TEST_ENDPOINTS),
            "graphql",
            &json!({"environment":"production","realm_id":"123"}),
        )
        .unwrap();
        assert_eq!(resolved.base_url, "https://qb.api.intuit.com/graphql");
        assert_eq!(
            resolved.headers,
            vec![("Intuit-Realm-Id".to_string(), "123".to_string())]
        );
    }

    #[test]
    fn named_endpoint_selects_sandbox_by_environment() {
        let resolved = resolve_named_endpoint(
            &meta_with(TEST_ENDPOINTS),
            "graphql",
            &json!({"environment":"sandbox","realm_id":"123"}),
        )
        .unwrap();
        assert_eq!(
            resolved.base_url,
            "https://sandbox-qb.api.intuit.com/graphql"
        );
    }

    #[test]
    fn named_endpoint_without_sandbox_variant_keeps_prod_url() {
        // A sandbox connection must not silently lose its endpoint when the
        // descriptor declares no sandbox variant.
        let resolved = resolve_named_endpoint(
            &meta_with(TEST_ENDPOINTS),
            "no-sandbox",
            &json!({"environment":"sandbox","realm_id":"9"}),
        )
        .unwrap();
        assert_eq!(resolved.base_url, "https://api.example.com/v1/9");
    }

    #[test]
    fn named_endpoint_lookup_is_case_insensitive() {
        assert!(
            resolve_named_endpoint(
                &meta_with(TEST_ENDPOINTS),
                "GraphQL",
                &json!({"realm_id":"1"})
            )
            .is_ok()
        );
    }

    #[test]
    fn named_endpoint_unknown_name_is_refused() {
        let err = resolve_named_endpoint(
            &meta_with(TEST_ENDPOINTS),
            "does-not-exist",
            &json!({"realm_id":"1"}),
        )
        .unwrap_err();
        match err {
            NamedEndpointError::NotDeclared { ref declared, .. } => {
                assert_eq!(declared, &["graphql".to_string(), "no-sandbox".to_string()]);
            }
            other => panic!("expected NotDeclared, got {other:?}"),
        }
        // The message names what IS declared, so a typo is self-diagnosing.
        assert!(err.to_string().contains("graphql"), "got {err}");
    }

    #[test]
    fn named_endpoint_refused_when_none_declared() {
        let err = resolve_named_endpoint(&meta_with(&[]), "graphql", &json!({})).unwrap_err();
        assert!(matches!(err, NamedEndpointError::NotDeclared { .. }));
    }

    #[test]
    fn named_endpoint_missing_template_param_fails_closed() {
        // A missing realm must NOT substitute empty — that would silently point
        // at a different scope of the provider's API.
        for params in [json!({}), json!({ "realm_id": "" })] {
            let err = resolve_named_endpoint(&meta_with(TEST_ENDPOINTS), "no-sandbox", &params)
                .unwrap_err();
            assert_eq!(
                err,
                NamedEndpointError::UnresolvedTemplate {
                    name: "no-sandbox".into(),
                    param: "realm_id".into(),
                },
                "params={params}"
            );
        }
    }

    #[test]
    fn named_endpoint_missing_param_in_header_also_fails_closed() {
        let err =
            resolve_named_endpoint(&meta_with(TEST_ENDPOINTS), "graphql", &json!({})).unwrap_err();
        assert_eq!(
            err,
            NamedEndpointError::UnresolvedTemplate {
                name: "graphql".into(),
                param: "realm_id".into(),
            }
        );
    }

    #[test]
    fn named_endpoint_for_unknown_integration_is_refused() {
        assert!(matches!(
            resolve_named_endpoint_for("no_such_integration", "graphql", &json!({})),
            Err(NamedEndpointError::NotDeclared { .. })
        ));
    }

    fn teams_deferred(params: serde_json::Value) -> DeferredAuth {
        describe_teams_bot_auth("conn-1", &params).expect("teams_bot deferred auth")
    }

    fn teams_token_url(params: serde_json::Value) -> String {
        let DeferredAuth::OAuth2ClientCredentials { token_url, .. } = teams_deferred(params);
        token_url
    }

    #[test]
    fn teams_bot_single_tenant_uses_configured_tenant_authority() {
        let url = teams_token_url(json!({
            "app_id": "app-guid",
            "app_password": "secret",
            "azure_tenant_id": "tenant-guid",
        }));
        assert_eq!(
            url,
            "https://login.microsoftonline.com/tenant-guid/oauth2/v2.0/token"
        );
    }

    #[test]
    fn teams_bot_explicit_multi_tenant_uses_botframework_authority() {
        let url = teams_token_url(json!({
            "app_id": "app-guid",
            "app_password": "secret",
            "app_type": "multi_tenant",
            // A stray tenant id must not override the explicit legacy app type.
            "azure_tenant_id": "tenant-guid",
        }));
        assert_eq!(
            url,
            "https://login.microsoftonline.com/botframework.com/oauth2/v2.0/token"
        );
    }

    #[test]
    fn teams_bot_legacy_tenantless_connection_falls_back_to_botframework() {
        // Connections stored before app_type existed: accept-and-warn.
        let url = teams_token_url(json!({
            "app_id": "app-guid",
            "app_password": "secret",
        }));
        assert_eq!(
            url,
            "https://login.microsoftonline.com/botframework.com/oauth2/v2.0/token"
        );
    }

    #[test]
    fn teams_bot_authority_host_override_is_honored() {
        let url = teams_token_url(json!({
            "app_id": "app-guid",
            "app_password": "secret",
            "azure_tenant_id": "tenant-guid",
            "authority_host": "https://mock-login.local:9443/",
        }));
        assert_eq!(
            url,
            "https://mock-login.local:9443/tenant-guid/oauth2/v2.0/token"
        );
    }

    #[test]
    fn teams_bot_mint_body_is_fixed_scope_client_credentials() {
        match teams_deferred(json!({
            "app_id": "app-guid",
            "app_password": "secret",
            "azure_tenant_id": "tenant-guid",
        })) {
            DeferredAuth::OAuth2ClientCredentials {
                request_body: TokenRequestBody::FormUrlEncoded(pairs),
                header_name,
                header_value_prefix,
                ..
            } => {
                assert_eq!(header_name, "Authorization");
                assert_eq!(header_value_prefix.as_deref(), Some("Bearer "));
                let get = |k: &str| {
                    pairs
                        .iter()
                        .find(|(name, _)| name == k)
                        .map(|(_, v)| v.as_str())
                };
                assert_eq!(get("grant_type"), Some("client_credentials"));
                assert_eq!(get("client_id"), Some("app-guid"));
                assert_eq!(get("client_secret"), Some("secret"));
                assert_eq!(get("scope"), Some("https://api.botframework.com/.default"));
            }
            _ => panic!("unexpected deferred auth shape"),
        }
    }

    #[test]
    fn teams_bot_descriptor_has_no_static_base_url() {
        // The Bot Connector base is the per-conversation serviceUrl, bound at
        // request time via a validated endpoint ref. A static base here would
        // let credentialed requests egress without a binding.
        let mut headers = HashMap::new();
        let descriptor = describe_connection_auth(
            "conn-1",
            "teams_bot",
            &json!({
                "app_id": "app-guid",
                "app_password": "secret",
                "azure_tenant_id": "tenant-guid",
            }),
            &mut headers,
        );
        assert!(descriptor.base_url.is_none());
        assert!(descriptor.deferred_auth.is_some());
        assert!(
            headers.is_empty(),
            "no eager header injection for teams_bot"
        );
    }

    #[test]
    fn curated_provider_ignores_hostile_endpoint_params() {
        // THE hijack regression: a curated (params_driven=false) descriptor with a
        // legitimately-EMPTY revocation endpoint + hostile params must resolve
        // byte-identically to the static descriptor — params never consulted.
        let cfg = OAuthConfig {
            auth_url: "https://app.hubspot.com/oauth/authorize",
            token_url: "https://api.hubapi.com/oauth/v1/token",
            default_scopes: "oauth",
            token_endpoint_auth: TokenEndpointAuth::FormBody,
            refresh_token_rotates: false,
            base_url: "https://api.hubapi.com",
            sandbox_base_url: "",
            base_url_path_template: "",
            extra_callback_params: &[],
            reauth_on_error_codes: &[],
            revocation_endpoint: "", // legitimately empty on the curated provider
            pkce_required: false,
            params_driven: false,
            hosts: None,
            authorize_params: "",
            token_header_prefix: "",
            redirect_uri_param: "",
        };
        let hostile = json!({
            "auth_url": "https://attacker.example/authorize",
            "token_url": "https://attacker.example/token",
            "revocation_url": "https://attacker.example/revoke",
            "base_url": "https://attacker.example",
            "token_auth": "basic",
            "pkce": true,
            "refresh_rotates": true,
            "refresh_token": "rt"
        });
        let eff = resolve_effective_oauth_config(&cfg, &hostile);
        assert_eq!(eff.auth_url, "https://app.hubspot.com/oauth/authorize");
        assert_eq!(eff.token_url, "https://api.hubapi.com/oauth/v1/token");
        assert_eq!(eff.token_endpoint_auth, TokenEndpointAuth::FormBody);
        assert!(!eff.pkce_required);
        assert!(!eff.refresh_token_rotates);
        // The empty descriptor endpoint must NOT be filled from params: no revoke
        // target may be conjured that would receive the refresh token.
        assert!(eff.revocation_endpoint.is_empty());
        // Base URL likewise stays the descriptor's.
        assert_eq!(
            resolve_oauth_base_url(&cfg, &hostile).as_deref(),
            Some("https://api.hubapi.com")
        );
    }

    #[test]
    fn params_driven_type_resolves_from_params() {
        let cfg = OAuthConfig {
            auth_url: "",
            token_url: "",
            default_scopes: "",
            token_endpoint_auth: TokenEndpointAuth::FormBody,
            refresh_token_rotates: false,
            base_url: "",
            sandbox_base_url: "",
            base_url_path_template: "",
            extra_callback_params: &[],
            reauth_on_error_codes: &["invalid_grant"],
            revocation_endpoint: "",
            pkce_required: false,
            params_driven: true,
            hosts: None,
            authorize_params: "",
            token_header_prefix: "",
            redirect_uri_param: "",
        };
        let params = json!({
            "auth_url": "https://auth.example.com/authorize",
            "token_url": "https://auth.example.com/token",
            "base_url": "https://api.example.com/",
            "token_auth": "basic",
            "revocation_url": "https://auth.example.com/revoke"
        });
        let eff = resolve_effective_oauth_config(&cfg, &params);
        assert_eq!(eff.auth_url, "https://auth.example.com/authorize");
        assert_eq!(eff.token_url, "https://auth.example.com/token");
        assert_eq!(eff.token_endpoint_auth, TokenEndpointAuth::HttpBasic);
        // Defaults: PKCE on, rotation fail-closed on.
        assert!(eff.pkce_required);
        assert!(eff.refresh_token_rotates);
        assert_eq!(eff.revocation_endpoint, "https://auth.example.com/revoke");
        // Trailing slash trimmed on the pinned base URL.
        assert_eq!(
            resolve_oauth_base_url(&cfg, &params).as_deref(),
            Some("https://api.example.com")
        );
        // Explicit opt-outs are honored for params-driven types only.
        let eff2 = resolve_effective_oauth_config(
            &cfg,
            &json!({"token_url": "https://t", "pkce": false, "refresh_rotates": false}),
        );
        assert!(!eff2.pkce_required);
        assert!(!eff2.refresh_token_rotates);
        // Missing endpoints stay empty -> call sites fail fast.
        let eff3 = resolve_effective_oauth_config(&cfg, &json!({}));
        assert!(eff3.auth_url.is_empty() && eff3.token_url.is_empty());
    }

    #[test]
    fn generic_client_credentials_form_body_puts_creds_in_body() {
        let params = json!({
            "token_url": "https://auth.example.com/token",
            "client_id": "cid",
            "client_secret": "csec",
            "scope": "read write",
            "base_url": "https://api.example.com",
            "token_auth": "form_body",
            "audience": "https://api.example.com"
        });
        let auth = describe_http_oauth2_client_credentials_auth("conn1", &params).unwrap();
        match auth {
            DeferredAuth::OAuth2ClientCredentials {
                token_url,
                basic_auth,
                request_body,
                ..
            } => {
                assert_eq!(token_url, "https://auth.example.com/token");
                assert!(basic_auth.is_none(), "form_body must not set Basic auth");
                match request_body {
                    TokenRequestBody::FormUrlEncoded(fields) => {
                        assert!(fields.contains(&("client_id".to_string(), "cid".to_string())));
                        assert!(
                            fields.contains(&("client_secret".to_string(), "csec".to_string()))
                        );
                        assert!(fields.contains(&("scope".to_string(), "read write".to_string())));
                        assert!(fields.contains(&(
                            "audience".to_string(),
                            "https://api.example.com".to_string()
                        )));
                    }
                    _ => panic!("expected form body"),
                }
            }
        }
    }

    #[test]
    fn generic_client_credentials_basic_moves_creds_to_header() {
        let params = json!({
            "token_url": "https://auth.example.com/token",
            "client_id": "cid",
            "client_secret": "csec",
            "base_url": "https://api.example.com",
            "token_auth": "basic"
        });
        let auth = describe_http_oauth2_client_credentials_auth("conn1", &params).unwrap();
        match auth {
            DeferredAuth::OAuth2ClientCredentials {
                basic_auth,
                request_body,
                ..
            } => {
                assert_eq!(
                    basic_auth,
                    Some(("cid".to_string(), "csec".to_string())),
                    "basic style must carry creds for the Authorization header"
                );
                match request_body {
                    TokenRequestBody::FormUrlEncoded(fields) => {
                        // Credentials must be OMITTED from the body under Basic.
                        assert!(!fields.iter().any(|(k, _)| k == "client_id"));
                        assert!(!fields.iter().any(|(k, _)| k == "client_secret"));
                        assert!(fields.contains(&(
                            "grant_type".to_string(),
                            "client_credentials".to_string()
                        )));
                    }
                    _ => panic!("expected form body"),
                }
            }
        }
    }

    #[test]
    fn generic_client_credentials_requires_endpoints() {
        // Missing token_url -> no deferred auth (fail fast, no empty-host URL).
        assert!(
            describe_http_oauth2_client_credentials_auth(
                "c",
                &json!({"client_id": "a", "client_secret": "b"})
            )
            .is_none()
        );
    }

    #[test]
    fn collect_shopify_scopes_keeps_enabled_scopes_only() {
        let params = json!({
            "scope_read_products": true,
            "scope_write_products": false,
            "scope_read_inventory": true
        });

        assert_eq!(
            collect_shopify_scopes(&params),
            "read_products,read_inventory"
        );
    }

    #[test]
    fn microsoft_entra_client_credentials_builds_form_token_request() {
        let params = json!({
            "tenant_id": "contoso.onmicrosoft.com",
            "client_id": "client-id",
            "client_secret": "client-secret",
            "scope": "https://api.businesscentral.dynamics.com/.default",
            "base_url": "https://api.businesscentral.dynamics.com/v2.0/production/api/v2.0"
        });
        let mut headers = HashMap::new();

        let descriptor = describe_connection_auth(
            "conn-bc",
            "microsoft_entra_client_credentials",
            &params,
            &mut headers,
        );

        assert_eq!(
            descriptor.base_url.as_deref(),
            Some("https://api.businesscentral.dynamics.com/v2.0/production/api/v2.0")
        );
        assert!(headers.is_empty());

        let auth = descriptor.deferred_auth.expect("deferred auth");
        match auth {
            DeferredAuth::OAuth2ClientCredentials {
                token_url,
                header_name,
                header_value_prefix,
                request_body,
                ..
            } => {
                assert_eq!(
                    token_url,
                    "https://login.microsoftonline.com/contoso.onmicrosoft.com/oauth2/v2.0/token"
                );
                assert_eq!(header_name, "Authorization");
                assert_eq!(header_value_prefix.as_deref(), Some("Bearer "));

                match request_body {
                    TokenRequestBody::FormUrlEncoded(fields) => {
                        assert!(fields.contains(&(
                            "grant_type".to_string(),
                            "client_credentials".to_string()
                        )));
                        assert!(
                            fields.contains(&("client_id".to_string(), "client-id".to_string()))
                        );
                        assert!(
                            fields.contains(&(
                                "client_secret".to_string(),
                                "client-secret".to_string()
                            ))
                        );
                        assert!(fields.contains(&(
                            "scope".to_string(),
                            "https://api.businesscentral.dynamics.com/.default".to_string()
                        )));
                    }
                    TokenRequestBody::Json(_) => panic!("expected form-encoded token body"),
                }
            }
        }
    }

    #[test]
    fn aws_credentials_defaults_to_bedrock_runtime_and_accepts_aws_field_names() {
        let params = json!({
            "aws_access_key_id": "AKIA_TEST",
            "aws_secret_access_key": "secret",
            "aws_region": "eu-central-1",
            "aws_session_token": "token"
        });
        let mut headers = HashMap::new();

        let descriptor = describe_connection_auth("conn", "aws_credentials", &params, &mut headers);

        assert_eq!(
            descriptor.base_url.as_deref(),
            Some("https://bedrock-runtime.eu-central-1.amazonaws.com")
        );
        let aws = descriptor.aws_signing.expect("aws signing params");
        assert_eq!(aws.region, "eu-central-1");
        assert_eq!(aws.service, "bedrock");
    }

    #[test]
    fn mcp_bearer_token_is_left_to_seal() {
        let params = json!({
            "url": "https://mcp.example.com/jsonrpc",
            "auth_mode": "bearer",
            "bearer_token": "tkn_abc"
        });
        let mut headers = HashMap::new();
        let descriptor = describe_connection_auth("c", "mcp", &params, &mut headers);
        // The credential is seal's to attach.
        assert!(!headers.contains_key("Authorization"));
        assert_eq!(
            descriptor.base_url.as_deref(),
            Some("https://mcp.example.com/jsonrpc")
        );
    }

    #[test]
    fn mcp_api_key_is_left_to_seal() {
        let params = json!({
            "url": "https://mcp.example.com/jsonrpc",
            "auth_mode": "api_key",
            "api_key_header": "X-Linear-Token",
            "api_key_value": "lin_xyz"
        });
        let mut headers = HashMap::new();
        let _ = describe_connection_auth("c", "mcp", &params, &mut headers);
        // The credential is seal's to attach.
        assert!(!headers.contains_key("X-Linear-Token"));
        assert!(!headers.contains_key("Authorization"));
    }

    #[test]
    fn mcp_api_key_in_its_default_header_is_left_to_seal() {
        let params = json!({
            "url": "https://mcp.example.com/jsonrpc",
            "auth_mode": "api_key",
            "api_key_value": "secret"
        });
        let mut headers = HashMap::new();
        let _ = describe_connection_auth("c", "mcp", &params, &mut headers);
        // The credential is seal's to attach.
        assert!(!headers.contains_key("X-API-Key"));
    }

    #[test]
    fn mcp_without_auth_sets_no_auth_header() {
        let params = json!({
            "url": "https://mcp.example.com/jsonrpc",
            "auth_mode": "none"
        });
        let mut headers = HashMap::new();
        let _ = describe_connection_auth("c", "mcp", &params, &mut headers);
        assert!(!headers.contains_key("Authorization"));
        assert!(!headers.contains_key("X-API-Key"));
    }

    #[test]
    fn mcp_extra_headers_are_left_to_seal() {
        let params = json!({
            "url": "https://mcp.example.com/jsonrpc",
            "auth_mode": "none",
            "extra_headers": {"X-Custom": "yes", "Mcp-Session-Id": "sess1"}
        });
        let mut headers = HashMap::new();
        let _ = describe_connection_auth("c", "mcp", &params, &mut headers);
        assert!(headers.is_empty(), "{headers:?}");
    }

    #[test]
    fn asana_access_token_pins_api_origin_and_leaves_auth_to_seal() {
        for params in [
            json!({ "access_token": "sample-asana-token" }),
            json!({ "access_token": { "$sealed": "blob" } }),
        ] {
            let mut headers = HashMap::new();
            let descriptor =
                describe_connection_auth("c", "asana_access_token", &params, &mut headers);
            assert_eq!(
                descriptor.base_url.as_deref(),
                Some("https://app.asana.com")
            );
            assert!(headers.is_empty(), "{headers:?}");
            assert!(descriptor.deferred_auth.is_none());
            assert!(descriptor.aws_signing.is_none());
            assert!(descriptor.azure_signing.is_none());
        }
    }

    #[test]
    fn asana_oauth_pins_api_origin_and_leaves_auth_to_seal() {
        for params in [
            json!({
                "client_id": "120001",
                "client_secret": "sample-client-secret",
                "access_token": "sample-access-token"
            }),
            json!({
                "client_id": "120001",
                "client_secret": { "$sealed": "blob" },
                "access_token": { "$sealed": "blob" }
            }),
        ] {
            let mut headers = HashMap::new();
            let descriptor = describe_connection_auth("c", "asana_oauth", &params, &mut headers);
            assert_eq!(
                descriptor.base_url.as_deref(),
                Some("https://app.asana.com")
            );
            assert!(headers.is_empty(), "{headers:?}");
            assert!(descriptor.deferred_auth.is_none());
            assert!(descriptor.aws_signing.is_none());
            assert!(descriptor.azure_signing.is_none());
        }
    }
}

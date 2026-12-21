use jsonwebtoken::{Validation, decode, decode_header};

use super::JwtConfig;
use super::jwks::CachedKey;

/// The custom-claim namespace runtara also reads `jti`, `email` and `name` from, for an issuer
/// (such as Auth0) that keeps standard names out of access tokens.
/// serde aliases require string literals, so the prefix is repeated in the attributes below;
/// the `normalizes_namespaced_claims` test builds its keys from this const to guard against
/// the two drifting apart.
pub const CLAIM_NAMESPACE: &str = "https://runtara.io/";

/// JWT claims read from the token payload. A token needs only `iss`, `sub`, `exp` and, where an
/// audience is configured, `aud`: which tenants the subject may act in is the tenants' own
/// record ([`crate::members`]), not the token's. The rest are optional.
#[derive(Debug, serde::Deserialize)]
pub struct Claims {
    pub sub: Option<String>,
    /// Token identity, for logs.
    #[serde(alias = "https://runtara.io/jti")]
    pub jti: Option<String>,
    #[serde(alias = "https://runtara.io/email")]
    pub email: Option<String>,
    #[serde(
        default,
        alias = "https://runtara.io/email_verified",
        deserialize_with = "deserialize_optional_bool"
    )]
    pub email_verified: Option<bool>,
    #[serde(alias = "https://runtara.io/name")]
    pub name: Option<String>,
    pub iss: Option<String>,
    pub exp: Option<u64>,
    pub aud: Option<Audience>,
}

/// Accept `email_verified` as either a JSON boolean (`true`/`false`) or a
/// boolean string (`"true"`/`"false"`), matching `members::vouched`. Any other
/// shape yields `None` so exotic IdP claims never break normal authentication.
fn deserialize_optional_bool<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::Deserialize;
    let value: Option<serde_json::Value> = Option::deserialize(deserializer)?;
    Ok(match value {
        Some(serde_json::Value::Bool(b)) => Some(b),
        Some(serde_json::Value::String(s)) if s.eq_ignore_ascii_case("true") => Some(true),
        Some(serde_json::Value::String(s)) if s.eq_ignore_ascii_case("false") => Some(false),
        _ => None,
    })
}

/// The `aud` claim can be a single string or an array of strings
#[derive(Debug, serde::Deserialize)]
#[serde(untagged)]
pub enum Audience {
    Single(String),
    Multiple(Vec<String>),
}

/// Errors that can occur during JWT validation
#[derive(Debug, thiserror::Error)]
pub enum JwtError {
    #[error("Invalid token header: {0}")]
    InvalidHeader(String),

    #[error("Unknown signing key (kid: {0})")]
    UnknownKid(String),

    #[error("Token validation failed: {0}")]
    ValidationFailed(String),

    #[error("Missing org_id claim")]
    MissingOrgId,

    #[error("Missing jti claim")]
    MissingJti,
}

/// Decode JWT header to extract the `kid` (key ID).
pub fn extract_kid(token: &str) -> Result<String, JwtError> {
    let header = decode_header(token).map_err(|e| JwtError::InvalidHeader(e.to_string()))?;
    header
        .kid
        .ok_or_else(|| JwtError::InvalidHeader("Missing kid in token header".into()))
}

/// Validate and decode a JWT token using the provided cached key (pinning its
/// JWK algorithm) and config. Returns the validated claims.
pub fn validate_token(
    token: &str,
    cached_key: &CachedKey,
    config: &JwtConfig,
) -> Result<Claims, JwtError> {
    let mut validation = Validation::new(cached_key.algorithm);
    validation.set_issuer(&[&config.issuer]);

    if let Some(ref audience) = config.audience {
        validation.set_audience(&[audience]);
        // By default jsonwebtoken only compares `aud` when the claim is present, so a
        // token omitting `aud` entirely still passes. Under strict audience enforcement
        // (MCP strict posture or custom proxy JWT headers like GCP IAP), we additionally
        // require the claim to be PRESENT, closing that fail-open.
        if config.require_audience_present {
            validation.required_spec_claims.insert("aud".to_string());
        }
    } else {
        validation.validate_aud = false;
    }

    // Require `sub` (in addition to `exp`, which jsonwebtoken requires by default) so
    // tokens from shared issuers without a user subject (e.g. proxy service tokens) fail
    // closed immediately at authentication time.
    validation.required_spec_claims.insert("sub".to_string());

    let token_data = decode::<Claims>(token, &cached_key.key, &validation)
        .map_err(|e| JwtError::ValidationFailed(e.to_string()))?;

    if token_data
        .claims
        .sub
        .as_deref()
        .map(str::trim)
        .is_none_or(str::is_empty)
    {
        return Err(JwtError::ValidationFailed(
            "Token has an empty sub claim".into(),
        ));
    }

    Ok(token_data.claims)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(value: serde_json::Value) -> Claims {
        serde_json::from_value(value).expect("claims should deserialize")
    }

    #[test]
    fn deserializes_raw_claims() {
        let claims = parse(json!({
            "sub": "auth0|abc",
            "jti": "jti-1",
            "email": "user@acme.com",
            "name": "Ada",
        }));

        assert_eq!(claims.sub.as_deref(), Some("auth0|abc"));
        assert_eq!(claims.jti.as_deref(), Some("jti-1"));
        assert_eq!(claims.email.as_deref(), Some("user@acme.com"));
        assert_eq!(claims.name.as_deref(), Some("Ada"));
    }

    #[test]
    fn normalizes_namespaced_claims() {
        // Auth0 may emit custom claims only under the namespaced key. They must land in the
        // same fields as the raw form. Keys are built from CLAIM_NAMESPACE so this fails if
        // the const and the `#[serde(alias = ...)]` literals ever diverge.
        let ns = CLAIM_NAMESPACE;
        let mut map = serde_json::Map::new();
        map.insert("sub".into(), json!("auth0|abc"));
        map.insert(format!("{ns}jti"), json!("jti-1"));
        map.insert(format!("{ns}email"), json!("user@acme.com"));
        map.insert(format!("{ns}name"), json!("Ada"));
        let claims: Claims = serde_json::from_value(serde_json::Value::Object(map))
            .expect("namespaced claims should deserialize");

        assert_eq!(claims.jti.as_deref(), Some("jti-1"));
        assert_eq!(claims.email.as_deref(), Some("user@acme.com"));
        assert_eq!(claims.name.as_deref(), Some("Ada"));
    }

    #[test]
    fn optional_claims_default_to_none() {
        let claims = parse(json!({ "sub": "auth0|abc" }));
        assert!(claims.jti.is_none());
        assert!(claims.email.is_none());
        assert!(claims.email_verified.is_none());
    }

    #[test]
    fn deserializes_email_verified_as_bool_string_or_namespaced() {
        assert_eq!(
            parse(json!({ "sub": "u", "email_verified": true })).email_verified,
            Some(true)
        );
        assert_eq!(
            parse(json!({ "sub": "u", "email_verified": false })).email_verified,
            Some(false)
        );
        assert_eq!(
            parse(json!({ "sub": "u", "email_verified": "true" })).email_verified,
            Some(true)
        );
        assert_eq!(
            parse(json!({ "sub": "u", "email_verified": "false" })).email_verified,
            Some(false)
        );
        assert_eq!(
            parse(json!({ "sub": "u", "https://runtara.io/email_verified": false })).email_verified,
            Some(false)
        );
    }
}

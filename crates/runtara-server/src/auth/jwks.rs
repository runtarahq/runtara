use jsonwebtoken::{Algorithm, DecodingKey};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, RwLock};
// tokio's Instant, not std's, so the startup budget and the miss cooldown both respect a
// paused clock — otherwise testing them means waiting out the real production intervals.
use tokio::time::Instant;

/// A cached asymmetric verification key paired with the single JWA algorithm
/// pinned by its JWK (`kty`, `crv`, `alg`). Enforcing the key's own algorithm
/// prevents algorithm-confusion attacks and lets a single JWKS serve RSA and EC
/// keys (e.g. RS256 and ES256) side by side.
#[derive(Clone)]
pub struct CachedKey {
    pub key: DecodingKey,
    pub algorithm: Algorithm,
}

/// Timing knobs for fetching and refreshing the JWKS.
///
/// Grouped into one struct so tests can shrink every interval at once instead of waiting out
/// production values; [`RetryPolicy::default`] is what the server runs with.
#[derive(Debug, Clone, Copy)]
pub struct RetryPolicy {
    /// First retry gap while the cache is empty; doubles up to `empty_retry_interval`.
    pub initial_backoff: Duration,
    /// Ceiling for the empty-cache retry gap, and the steady retry rate once reached.
    pub empty_retry_interval: Duration,
    /// Background refresh interval once the cache holds keys.
    pub refresh_interval: Duration,
    /// Minimum gap between refreshes triggered from the request path, so a cache miss storm
    /// cannot fan out one upstream fetch per request.
    pub miss_cooldown: Duration,
    /// Hard bound on a single fetch. Startup makes exactly one, so this is also the whole
    /// inline startup budget — the longest [`JwksCache::with_policy`] can take before it gives
    /// up and hands retrying to the background refresher.
    pub fetch_timeout: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            initial_backoff: Duration::from_millis(250),
            empty_retry_interval: Duration::from_secs(15),
            refresh_interval: Duration::from_secs(3600),
            miss_cooldown: Duration::from_secs(10),
            fetch_timeout: Duration::from_secs(10),
        }
    }
}

/// JWKS cache that stores decoding keys indexed by `kid`.
/// Supports background refresh and on-demand refresh on cache miss.
pub struct JwksCache {
    keys: RwLock<HashMap<String, CachedKey>>,
    jwks_uri: String,
    client: reqwest::Client,
    policy: RetryPolicy,
    /// Single-flight gate: only one refresh is in flight at a time, so concurrent cache
    /// misses coalesce into one upstream fetch instead of one fetch each.
    refreshing: Mutex<()>,
    /// When the last refresh attempt finished, used to rate-limit request-path refreshes.
    last_attempt: RwLock<Option<Instant>>,
}

/// A single JWK key from the JWKS endpoint.
#[derive(serde::Deserialize)]
struct JwkKey {
    kid: Option<String>,
    kty: String,
    alg: Option<String>,
    #[serde(rename = "use")]
    key_use: Option<String>,
    // RSA components
    n: Option<String>,
    e: Option<String>,
    // EC components
    crv: Option<String>,
    x: Option<String>,
    y: Option<String>,
}

/// Resolve a single JWK into a `(kid, CachedKey)` pair, rejecting non-signature
/// keys, symmetric algorithms, and mismatched `(kty, crv, alg)` combinations.
fn parse_jwk(key: &JwkKey) -> Option<(String, CachedKey)> {
    if let Some(ref u) = key.key_use
        && u != "sig"
    {
        return None;
    }

    let kid = key.kid.as_ref()?;

    match key.kty.as_str() {
        "RSA" => {
            let algorithm = match key.alg.as_deref() {
                None | Some("RS256") => Algorithm::RS256,
                Some("RS384") => Algorithm::RS384,
                Some("RS512") => Algorithm::RS512,
                Some(other) => {
                    tracing::warn!(kid = %kid, alg = %other, "Skipping RSA JWK with unsupported algorithm");
                    return None;
                }
            };
            let (Some(n), Some(e)) = (key.n.as_deref(), key.e.as_deref()) else {
                return None;
            };
            match DecodingKey::from_rsa_components(n, e) {
                Ok(decoding_key) => Some((
                    kid.clone(),
                    CachedKey {
                        key: decoding_key,
                        algorithm,
                    },
                )),
                Err(err) => {
                    tracing::warn!(kid = %kid, error = %err, "Skipping invalid RSA key from JWKS");
                    None
                }
            }
        }
        "EC" => {
            let algorithm = match (key.crv.as_deref(), key.alg.as_deref()) {
                (Some("P-256"), None | Some("ES256")) => Algorithm::ES256,
                (Some("P-384"), None | Some("ES384")) => Algorithm::ES384,
                (crv, alg) => {
                    tracing::warn!(
                        kid = %kid,
                        crv = ?crv,
                        alg = ?alg,
                        "Skipping EC JWK with unsupported curve or mismatched algorithm"
                    );
                    return None;
                }
            };
            let (Some(x), Some(y)) = (key.x.as_deref(), key.y.as_deref()) else {
                return None;
            };
            match DecodingKey::from_ec_components(x, y) {
                Ok(decoding_key) => Some((
                    kid.clone(),
                    CachedKey {
                        key: decoding_key,
                        algorithm,
                    },
                )),
                Err(err) => {
                    tracing::warn!(kid = %kid, error = %err, "Skipping invalid EC key from JWKS");
                    None
                }
            }
        }
        _ => None,
    }
}

#[derive(serde::Deserialize)]
struct JwksResponse {
    keys: Vec<JwkKey>,
}

impl JwksCache {
    /// Create a JWKS cache, populate it, and arm its background refresher.
    ///
    /// Never panics. A failed startup fetch used to be terminal: one unlucky request during
    /// boot left the process alive but unable to validate any token for the rest of its life,
    /// because the refresher was armed on the line *after* the fetch and so was never spawned.
    ///
    /// The fetch is attempted exactly ONCE here. On the happy path that populates the cache
    /// before the server serves its first request, which is what callers expect and costs a
    /// single round trip. On failure it does NOT retry inline: blocking startup on a retry
    /// loop left the listening port unbound for ~30s, which is precisely the window
    /// [`JwksCache::is_ready`] exists to report on — a monitor saw connection-refused, which
    /// is indistinguishable from a dead process. Retrying belongs to the background
    /// refresher, which starts fast and backs off, so the server binds immediately and
    /// reports itself unready until the keys land.
    pub async fn new(jwks_uri: String) -> Arc<Self> {
        Self::with_policy(jwks_uri, RetryPolicy::default()).await
    }

    /// [`JwksCache::new`] with explicit timings — for tests that cannot wait out the
    /// production retry and refresh intervals.
    pub async fn with_policy(jwks_uri: String, policy: RetryPolicy) -> Arc<Self> {
        let cache = Arc::new(Self {
            keys: RwLock::new(HashMap::new()),
            jwks_uri,
            client: reqwest::Client::new(),
            policy,
            refreshing: Mutex::new(()),
            last_attempt: RwLock::new(None),
        });

        // Nothing else can be refreshing yet — the refresher is armed below, deliberately
        // after this attempt so its first interval reflects the real outcome rather than the
        // empty cache every process starts with.
        if let Err(e) = cache.refresh_and_record().await {
            tracing::error!(
                jwks_uri = %cache.jwks_uri,
                error = %e,
                "JWKS unavailable at startup — serving with an EMPTY key cache; every token \
                 validation will fail, and /ready reports 503, until a background refresh \
                 succeeds"
            );
        }

        Self::spawn_refresh_task(cache.clone());
        cache
    }

    /// Whether the cache holds any signing key. False means every token this process is asked
    /// to validate will be rejected, whatever the token.
    pub async fn is_ready(&self) -> bool {
        !self.keys.read().await.is_empty()
    }

    /// Fetch JWKS from the endpoint and update the cache.
    async fn refresh(&self) -> Result<(), String> {
        let response = self
            .client
            .get(&self.jwks_uri)
            .timeout(self.policy.fetch_timeout)
            .send()
            .await
            .map_err(|e| format!("JWKS fetch failed: {e}"))?;

        if !response.status().is_success() {
            return Err(format!(
                "JWKS endpoint returned status {}",
                response.status()
            ));
        }

        let jwks: JwksResponse = response
            .json()
            .await
            .map_err(|e| format!("JWKS parse failed: {e}"))?;

        let mut new_keys = HashMap::new();

        for key in jwks.keys {
            if let Some((kid, cached)) = parse_jwk(&key) {
                new_keys.insert(kid, cached);
            }
        }

        tracing::info!(key_count = new_keys.len(), "JWKS cache refreshed");

        let mut cache = self.keys.write().await;
        *cache = new_keys;

        Ok(())
    }

    /// `refresh`, stamping the attempt time whatever the outcome, so the request-path
    /// cooldown measures from the last attempt rather than the last success.
    async fn refresh_and_record(&self) -> Result<(), String> {
        let result = self.refresh().await;
        *self.last_attempt.write().await = Some(Instant::now());
        result
    }

    async fn cooldown_elapsed(&self) -> bool {
        match *self.last_attempt.read().await {
            None => true,
            Some(at) => at.elapsed() >= self.policy.miss_cooldown,
        }
    }

    /// Get a decoding key by `kid`, refreshing once if it is not cached (key rotation).
    ///
    /// This runs on EVERY authenticated request, so the miss path is both coalesced and
    /// rate-limited. An empty or stale cache would otherwise turn each in-flight request into
    /// its own upstream fetch — aimed at the endpoint that is, by definition, already
    /// failing. Concurrent misses wait on one shared fetch and all see its result; once an
    /// attempt has just been made, further misses return immediately rather than queueing.
    pub async fn get_key(&self, kid: &str) -> Option<CachedKey> {
        // First check the cache
        {
            let keys = self.keys.read().await;
            if let Some(key) = keys.get(kid) {
                return Some(key.clone());
            }
        }

        tracing::info!(kid = %kid, "JWKS cache miss, refreshing");
        self.refresh_if_due().await;

        // Check again after refresh
        let keys = self.keys.read().await;
        keys.get(kid).cloned()
    }

    /// Refresh unless one just happened. At most one fetch is in flight; callers that arrive
    /// during it wait for its result instead of starting their own.
    async fn refresh_if_due(&self) {
        // Checked before taking the gate so that, while the endpoint is down, misses bail out
        // here instead of queueing behind a fetch that is going to time out anyway.
        if !self.cooldown_elapsed().await {
            return;
        }

        let _gate = self.refreshing.lock().await;

        // The task that held the gate may have refreshed while we waited for it.
        if !self.cooldown_elapsed().await {
            return;
        }

        if let Err(e) = self.refresh_and_record().await {
            tracing::error!(error = %e, "JWKS refresh on cache miss failed");
        }
    }

    /// Spawn the background refresher — the single retry path once startup has had its one
    /// attempt.
    ///
    /// While the cache is empty it retries starting at `initial_backoff` and doubling up to
    /// `empty_retry_interval`, re-logging the condition each time: an empty cache means the
    /// process is rejecting every token, and a single line at boot is exactly what gets
    /// missed. Once keys are loaded the backoff resets and it settles to `refresh_interval`.
    fn spawn_refresh_task(cache: Arc<Self>) {
        tokio::spawn(async move {
            let mut empty_backoff = cache.policy.initial_backoff;
            loop {
                let wait = if cache.is_ready().await {
                    empty_backoff = cache.policy.initial_backoff;
                    cache.policy.refresh_interval
                } else {
                    let wait = empty_backoff;
                    empty_backoff = (empty_backoff * 2).min(cache.policy.empty_retry_interval);
                    wait
                };
                tokio::time::sleep(wait).await;

                if !cache.is_ready().await {
                    tracing::error!(
                        jwks_uri = %cache.jwks_uri,
                        "JWKS cache is EMPTY — all token validation is failing; retrying"
                    );
                }

                // Shares the request path's gate so a background refresh and a cache-miss
                // refresh cannot both be in flight against the same endpoint.
                let _gate = cache.refreshing.lock().await;
                if let Err(e) = cache.refresh_and_record().await {
                    tracing::error!(error = %e, "Background JWKS refresh failed");
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use p256::elliptic_curve::sec1::ToEncodedPoint;
    use rsa::traits::PublicKeyParts;

    fn sample_rsa_jwk(alg: Option<&str>, key_use: Option<&str>) -> JwkKey {
        let mut rng = rand::thread_rng();
        let key = rsa::RsaPrivateKey::new(&mut rng, 2048).expect("rsa keygen");
        let public = key.to_public_key();
        JwkKey {
            kid: Some("rsa-1".into()),
            kty: "RSA".into(),
            alg: alg.map(str::to_string),
            key_use: key_use.map(str::to_string),
            n: Some(URL_SAFE_NO_PAD.encode(public.n().to_bytes_be())),
            e: Some(URL_SAFE_NO_PAD.encode(public.e().to_bytes_be())),
            crv: None,
            x: None,
            y: None,
        }
    }

    fn sample_ec_jwk(crv: Option<&str>, alg: Option<&str>, key_use: Option<&str>) -> JwkKey {
        let secret = p256::SecretKey::random(&mut rand::thread_rng());
        let point = secret.public_key().to_encoded_point(false);
        JwkKey {
            kid: Some("ec-1".into()),
            kty: "EC".into(),
            alg: alg.map(str::to_string),
            key_use: key_use.map(str::to_string),
            n: None,
            e: None,
            crv: crv.map(str::to_string),
            x: Some(URL_SAFE_NO_PAD.encode(point.x().expect("x"))),
            y: Some(URL_SAFE_NO_PAD.encode(point.y().expect("y"))),
        }
    }

    #[test]
    fn parse_jwk_accepts_rsa_with_default_and_explicit_algorithms() {
        let (kid, cached) = parse_jwk(&sample_rsa_jwk(None, Some("sig"))).expect("default RS256");
        assert_eq!(kid, "rsa-1");
        assert_eq!(cached.algorithm, Algorithm::RS256);

        let (_, rs384) = parse_jwk(&sample_rsa_jwk(Some("RS384"), None)).expect("RS384");
        assert_eq!(rs384.algorithm, Algorithm::RS384);

        let (_, rs512) = parse_jwk(&sample_rsa_jwk(Some("RS512"), Some("sig"))).expect("RS512");
        assert_eq!(rs512.algorithm, Algorithm::RS512);
    }

    #[test]
    fn parse_jwk_accepts_ec_p256_es256() {
        let (kid, cached) =
            parse_jwk(&sample_ec_jwk(Some("P-256"), Some("ES256"), Some("sig"))).expect("ES256");
        assert_eq!(kid, "ec-1");
        assert_eq!(cached.algorithm, Algorithm::ES256);

        // Omitted `alg` on P-256 also maps to ES256.
        let (_, inferred) =
            parse_jwk(&sample_ec_jwk(Some("P-256"), None, None)).expect("inferred ES256");
        assert_eq!(inferred.algorithm, Algorithm::ES256);
    }

    #[test]
    fn parse_jwk_rejects_mismatched_or_symmetric_algorithms() {
        assert!(parse_jwk(&sample_rsa_jwk(Some("HS256"), Some("sig"))).is_none());
        assert!(parse_jwk(&sample_rsa_jwk(Some("ES256"), Some("sig"))).is_none());
        assert!(parse_jwk(&sample_rsa_jwk(Some("RS256"), Some("enc"))).is_none());
        assert!(parse_jwk(&sample_ec_jwk(Some("P-256"), Some("ES384"), Some("sig"))).is_none());
        assert!(parse_jwk(&sample_ec_jwk(Some("P-256"), Some("RS256"), Some("sig"))).is_none());
        assert!(parse_jwk(&sample_ec_jwk(Some("P-256"), Some("HS256"), Some("sig"))).is_none());
        assert!(
            parse_jwk(&sample_ec_jwk(
                Some("secp256k1"),
                Some("ES256"),
                Some("sig")
            ))
            .is_none()
        );
    }
}

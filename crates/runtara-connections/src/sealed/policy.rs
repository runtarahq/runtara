//! The seal policy of each secret of a connection: where it may go and how it
//! is attached.
//!
//! A policy is sealed with its secret, so it is made from the connection's
//! parameters when the secret is entered and cannot be changed afterwards
//! without the secret. Only connection types listed here can hold a secret:
//! a secret of any other type is refused, as one is stored sealed or not at
//! all.

use std::collections::BTreeMap;

use crate::extractors::connection_types::{
    ANTHROPIC_API_BASE_URL, GEMINI_API_BASE_URL, MISTRAL_API_BASE_URL,
};
use crate::registry::find_connection_type;
use seal_format::Policy;
use seal_format::policy::{
    Definition, Destination, HmacHash, Host, Inject, Method, Part, PgTls, ResponseFormat, Rule,
    Scheme, SealResponse, SealedField, Verify,
};
use seal_format::{FieldName, PolicyName};
use serde_json::{Value, json};

use crate::auth::provider_auth::{
    first_string_param, normalize_endpoint, openai_proxy_base_url, resolve_named_endpoint,
};

/// Destinations a deployment lets credentials go to that seal refuses by
/// default: the development and test escape hatches of the outbound proxy.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Allowances {
    /// Hosts that may be private addresses (`RUNTARA_PROXY_ALLOWED_HOSTS`),
    /// each `host` or `host:port`, lower case.
    pub private_hosts: Vec<String>,
    /// Hosts that may be reached over plain HTTP
    /// (`RUNTARA_PROXY_ALLOW_HTTP_HOSTS`), lower case.
    pub plain_http_hosts: Vec<String>,
    /// The API to use for a connection type whose API is otherwise fixed, by
    /// type: a stand-in for the provider's. Its origin stands in for the
    /// provider's other hosts too: the token endpoint, and what a hook asks
    /// ([`Self::stood_in`]). Empty outside tests.
    pub api_bases: BTreeMap<String, String>,
    /// Certificate authorities seal trusts besides the public ones, each in
    /// PEM: for a database or provider whose certificate a private CA signed.
    pub extra_roots: Vec<String>,
    /// Whether database connections may reach private addresses: where the
    /// deployment's own address guard for them is off.
    pub private_databases: bool,
    /// The internal ranges seal in this process may reach for a rule that
    /// allows a private destination (`RUNTARA_SEAL_PRIVATE_CIDRS`), each
    /// written like `10.0.0.0/8`. A private host given as an address is
    /// reached without being listed here; one given by name, and a private
    /// database, are reached only inside these. A seal that is a process of
    /// its own has its own (`private_rule_cidrs`).
    pub private_ranges: Vec<String>,
}

impl Allowances {
    /// `url` on the stand-in for `integration_id`'s provider, if it has one
    /// ([`Self::api_bases`]): the stand-in's origin with `url`'s path and
    /// query. `url` as it is otherwise.
    pub fn stood_in(&self, integration_id: &str, url: &str) -> String {
        let Some(base) = self.api_bases.get(integration_id) else {
            return url.to_owned();
        };
        match (url::Url::parse(url), url::Url::parse(base)) {
            (Ok(url), Ok(base)) => {
                let query = url
                    .query()
                    .map(|query| format!("?{query}"))
                    .unwrap_or_default();
                format!(
                    "{}{}{query}",
                    base.origin().ascii_serialization(),
                    url.path()
                )
            }
            _ => url.to_owned(),
        }
    }

    fn allows_private(&self, host: &str, port: Option<u16>) -> bool {
        self.private_hosts.iter().any(|entry| {
            entry == host || port.is_some_and(|port| *entry == format!("{host}:{port}"))
        })
    }

    /// The internal ranges a rule that allows a private destination may
    /// reach: those the deployment lists, and each private host it named by
    /// its address, which is that address and no other. `localhost` is the
    /// loopback addresses. Anyone can seal a rule for any host, so these are
    /// what every caller of seal can reach.
    pub fn private_rule_ranges(&self) -> Result<Vec<String>, String> {
        let mut ranges = Vec::new();
        for range in &self.private_ranges {
            let (address, prefix) = range
                .split_once('/')
                .ok_or_else(|| format!("`{range}` is not a range like 10.0.0.0/8"))?;
            let address: std::net::IpAddr = address
                .parse()
                .map_err(|_| format!("`{range}` is not a range like 10.0.0.0/8"))?;
            let longest = if address.is_ipv4() { 32 } else { 128 };
            if !prefix.parse::<u8>().is_ok_and(|prefix| prefix <= longest) {
                return Err(format!("`{range}` is not a range like 10.0.0.0/8"));
            }
            ranges.push(range.clone());
        }
        let exactly = |address: std::net::IpAddr| match address {
            std::net::IpAddr::V4(address) => format!("{address}/32"),
            std::net::IpAddr::V6(address) => format!("{address}/128"),
        };
        for entry in &self.private_hosts {
            // `host`, `host:port`, `[v6]` or `[v6]:port`.
            let host = match entry.strip_prefix('[') {
                Some(bracketed) => bracketed.split(']').next().unwrap_or(bracketed),
                None if entry.parse::<std::net::IpAddr>().is_ok() => entry.as_str(),
                None => entry
                    .rsplit_once(':')
                    .map_or(entry.as_str(), |(host, _)| host),
            };
            if host == "localhost" {
                ranges.push("127.0.0.1/32".to_owned());
                ranges.push("::1/128".to_owned());
            } else if let Ok(address) = host.parse() {
                ranges.push(exactly(address));
            }
        }
        ranges.sort();
        ranges.dedup();
        Ok(ranges)
    }

    fn allows_plain_http(&self, host: &str) -> bool {
        self.plain_http_hosts.iter().any(|entry| entry == host)
    }
}

/// Secret field holding an unencrypted OpenSSH private key for an `sftp` connection.
pub const SFTP_PRIVATE_KEY_FIELD: &str = "private_key";
/// Secret field holding a login password for an `sftp` connection.
pub const SFTP_PASSWORD_FIELD: &str = "password";

/// Authentication method configured on an `sftp` connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SshAuthKind {
    PrivateKey,
    Password,
}

impl SshAuthKind {
    /// The secret field name this auth method presents to seal.
    pub const fn field_name(self) -> &'static str {
        match self {
            Self::PrivateKey => SFTP_PRIVATE_KEY_FIELD,
            Self::Password => SFTP_PASSWORD_FIELD,
        }
    }
}

/// Validated SSH/SFTP target extracted from an `sftp` connection's parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshTarget {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub host_keys: Vec<String>,
    pub base_path: Option<String>,
    pub auth_method: SshAuthKind,
}

/// Parse and validate the SSH destination parameters of an `sftp` connection.
pub fn sftp_target(params: &Value) -> Result<SshTarget, String> {
    let raw_host = params
        .get("host")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "`host` is required".to_owned())?;
    if raw_host.contains("://")
        || raw_host.contains('/')
        || raw_host
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(
            "`host` must be a bare hostname or IP address without scheme or path".to_owned(),
        );
    }
    let host = raw_host.to_ascii_lowercase();

    let port = match params.get("port") {
        None | Some(Value::Null) => 22u16,
        Some(v) => {
            let p = v
                .as_u64()
                .ok_or_else(|| "`port` must be an integer between 1 and 65535".to_owned())?;
            if p == 0 || p > u16::MAX as u64 {
                return Err("`port` must be between 1 and 65535".to_owned());
            }
            p as u16
        }
    };

    let user = params
        .get("username")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "`username` is required".to_owned())?;
    if user.chars().any(char::is_control) {
        return Err("`username` must not contain control characters".to_owned());
    }

    let raw_keys = params
        .get("host_keys")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            "`host_keys` must be a non-empty list of pinned OpenSSH host keys".to_owned()
        })?;
    if raw_keys.is_empty() {
        return Err("`host_keys` must contain at least one pinned SSH host key".to_owned());
    }
    let mut host_keys = Vec::with_capacity(raw_keys.len());
    let mut seen = std::collections::HashSet::with_capacity(raw_keys.len());
    for entry in raw_keys {
        let line = entry
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                "every entry in `host_keys` must be a non-empty OpenSSH public key string"
                    .to_owned()
            })?;
        // Strip any trailing comment beyond `<alg> <base64>` if pasted from ssh-keyscan,
        // while keeping strict validation via `seal_format::policy::SshHostKey`.
        let normalized = {
            let mut parts = line.split_whitespace();
            match (parts.next(), parts.next()) {
                (Some(alg), Some(blob)) => format!("{alg} {blob}"),
                _ => line.to_owned(),
            }
        };
        let parsed = seal_format::policy::SshHostKey::new(&normalized)
            .map_err(|e| format!("invalid SSH host key: {e}"))?;
        let canonical = parsed.as_str().to_owned();
        if !seen.insert(canonical.clone()) {
            return Err("`host_keys` must not contain duplicate host keys".to_owned());
        }
        host_keys.push(canonical);
    }

    let auth_method = match params
        .get("auth_method")
        .and_then(Value::as_str)
        .unwrap_or("private_key")
    {
        "private_key" => SshAuthKind::PrivateKey,
        "password" => SshAuthKind::Password,
        other => {
            return Err(format!(
                "`auth_method` must be `private_key` or `password` (got `{other}`)"
            ));
        }
    };

    let base_path = match params.get("base_path") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let raw = v
                .as_str()
                .ok_or_else(|| "`base_path` must be a string".to_owned())?
                .trim();
            if raw.is_empty() {
                None
            } else {
                if !raw.starts_with('/') {
                    return Err("`base_path` must be an absolute path starting with `/`".to_owned());
                }
                if raw.contains('\0') {
                    return Err("`base_path` must not contain NUL bytes".to_owned());
                }
                if raw.split('/').any(|seg| seg == "..") {
                    return Err("`base_path` must not contain `..` path segments".to_owned());
                }
                let normalized = raw.trim_end_matches('/');
                Some(if normalized.is_empty() {
                    "/".to_owned()
                } else {
                    normalized.to_owned()
                })
            }
        }
    };

    Ok(SshTarget {
        host,
        port,
        user: user.to_owned(),
        host_keys,
        base_path,
        auth_method,
    })
}

/// Telegram's Bot API.
pub const TELEGRAM_API_BASE: &str = "https://api.telegram.org";

/// The field a Telegram webhook's secret token is sealed as. It is not a
/// parameter of the connection: a trigger holds it, for the connection its
/// webhook is registered on.
pub const WEBHOOK_SECRET_FIELD: &str = "webhook_secret";

/// The policy of the token Telegram sends back with each webhook call.
///
/// It goes to `setWebhook` only, beside the bot token that seal puts in the
/// path, and only to register `webhook_url`: Telegram sends the token to
/// whatever URL is registered, and the path is filled by whichever bot token
/// is presented. It is never sent anywhere else; a call's token is checked
/// against it, and seal answers yes or no.
///
/// With no `webhook_url` (a runtime that does not know its own address, or a
/// connection that registers nothing) the token can be sent nowhere at all:
/// it is only checked.
pub fn telegram_webhook_secret_policy(
    webhook_url: Option<&str>,
    allowances: &Allowances,
) -> Option<Policy> {
    let rules = match webhook_url {
        Some(webhook_url) => {
            let api_base = allowances
                .api_bases
                .get("telegram_bot")
                .map_or(TELEGRAM_API_BASE, String::as_str);
            let mut rule = endpoint_rule_for(
                &format!("{}/setWebhook", api_base.trim_end_matches('/')),
                &Inject::FormField {
                    name: "secret_token".to_owned(),
                },
                allowances,
            )?;
            rule.methods = Some(vec![Method::Post]);
            rule.allow_injected_path = Some("/bot{}".to_owned());
            rule.require_form = BTreeMap::from([("url".to_owned(), vec![webhook_url.to_owned()])]);
            vec![rule]
        }
        None => Vec::new(),
    };
    let policy = Policy {
        rules,
        definitions: BTreeMap::new(),
        shared: false,
        verify: Some(Verify::Equals),
        intake: None,
    };
    policy.validate().ok()?;
    Some(policy)
}

/// What a sealed secret is for.
// A handful are built per connection and dropped at once: their size does not
// matter, and boxing the injection would only obscure the table below.
#[allow(clippy::large_enum_variant)]
enum Usage {
    /// Sent with the connection's requests.
    Send {
        /// The API the secret is for.
        base_url: String,
        inject: Inject,
        /// The secret may go anywhere on the API's host, not only below the
        /// base URL's path: for a type whose requests the proxy does not pin
        /// to a path either.
        any_path: bool,
        /// Whether requests present it. A secret the connection holds but its
        /// current settings do not use is sealed and left out.
        presented: bool,
    },
    /// Sent with the connection's requests, to each of these destinations:
    /// for a credential that signs, or one that goes with a credential that
    /// does.
    Targets(Vec<Target>),
    /// An OAuth client's secret: sent to its token endpoint only, where the
    /// access token that comes back is sealed for the API.
    ClientSecret(TokenGrant),
    /// A token of an authorization-code connection: the access token, sent
    /// to the API, or the refresh token, sent to the token endpoint for the
    /// next pair, which comes back sealed.
    Token(TokenRole, AuthorizedTokens),
    /// The client secret of an authorization-code connection: sent to the
    /// token endpoint, with a code or beside a refresh token, where the
    /// tokens that come back are sealed; and to the revocation endpoint,
    /// where the provider wants the client to say who it is.
    AuthorizedClient(AuthorizedTokens, Inject),
    /// A database password: seal logs in with it, and relays the session.
    Postgres(PgTarget),
    /// An SSH login credential for an SFTP connection: seal verifies the
    /// pinned host key, logs in, and relays the SFTP channel.
    Ssh {
        target: SshTarget,
        auth: SshAuthKind,
        presented: bool,
    },
    /// Never sent: checks that a message came from the provider.
    Verify(HmacHash),
    /// Never sent: checks that a token a message came with is this one.
    VerifyToken,
}

/// The parameter a Postgres connection's URL is entered in. Sealed, it holds
/// the URL's password, and [`PG_TARGET_FIELD`] the rest.
pub const PG_URL_FIELD: &str = "database_url";

/// The parameter holding a sealed Postgres connection's URL without its
/// password: where seal logs in, and as whom.
pub const PG_TARGET_FIELD: &str = "database_target";

/// The database a sealed Postgres connection is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PgTarget {
    pub host: String,
    pub port: u16,
    pub database: String,
    pub user: String,
    /// How the session to the server is protected, as the URL asked.
    pub tls: PgProtection,
}

/// How a Postgres URL asks for its session to be protected, as seal has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PgProtection {
    /// `sslmode=verify-full`: TLS, to a server whose certificate is verified.
    Verified,
    /// `sslmode=require`: TLS, to a server that need not prove who it is.
    Unverified,
    /// `sslmode=disable`: no TLS.
    Plaintext,
}

impl PgProtection {
    fn of(sslmode: Option<&str>) -> Option<Self> {
        match sslmode {
            Some("verify-full") => Some(Self::Verified),
            Some("require") => Some(Self::Unverified),
            Some("disable") => Some(Self::Plaintext),
            // `prefer` and `allow` (and a URL that names no mode, which gets
            // `prefer`) use TLS only if the server happens to offer it, and
            // `verify-ca` checks the CA and not the name: seal has no mode
            // for either, and picking one would change what the connection
            // does. Anything else is not a mode.
            _ => None,
        }
    }

    /// The `sslmode` a URL asks for it with.
    pub fn sslmode(self) -> &'static str {
        match self {
            Self::Verified => "verify-full",
            Self::Unverified => "require",
            Self::Plaintext => "disable",
        }
    }

    /// What seal calls it in a policy.
    fn in_policy(self) -> &'static str {
        match self {
            Self::Verified => "verify_full",
            Self::Unverified => "unverified",
            Self::Plaintext => "plaintext",
        }
    }
}

/// Whether this build's seal can log in to a Postgres server it does not
/// verify, or that has no TLS. Without it, only a URL that asks for a
/// verified server is sealed.
pub fn seal_logs_in_unverified() -> bool {
    serde_json::from_value::<PgTls>(json!("plaintext")).is_ok()
}

fn percent_decoded(value: &str) -> Option<String> {
    urlencoding::decode(value)
        .ok()
        .map(|value| value.into_owned())
}

/// A Postgres URL seal can log in for, as the URL without its password, and
/// the password.
///
/// The URL's `sslmode` says how the session is protected, and seal is held
/// to the same: it verifies the server only where the URL asked for that, so
/// a connection that works is not broken by sealing it. Nothing else may be
/// in the query, since seal, not the URL, decides how the session is opened.
fn split_postgres_url(url: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(url.trim()).ok()?;
    let password = percent_decoded(parsed.password()?).filter(|password| !password.is_empty())?;
    Some((target_of(&parsed)?, password))
}

/// The target of a Postgres URL: where it logs in and as whom, with how the
/// session is protected, as it is stored. `None` for a URL seal cannot log
/// in for. Whether the URL has a password is not its concern.
fn target_of(parsed: &url::Url) -> Option<String> {
    if !matches!(parsed.scheme(), "postgres" | "postgresql") {
        return None;
    }
    let host = parsed
        .host_str()
        .filter(|host| !host.is_empty())?
        .to_ascii_lowercase();
    let user = Some(parsed.username()).filter(|user| !user.is_empty())?;
    let database = parsed
        .path()
        .strip_prefix('/')
        .filter(|database| !database.is_empty() && !database.contains('/'))?;
    let mut query = parsed.query_pairs();
    let sslmode = match (query.next(), query.next()) {
        (None, _) => None,
        (Some((key, value)), None) if key == "sslmode" => Some(value.into_owned()),
        _ => return None,
    };
    let protection = PgProtection::of(sslmode.as_deref())?;
    if parsed.fragment().is_some() {
        return None;
    }
    let port = parsed.port().unwrap_or(5432);
    let target = format!("postgres://{user}@{host}:{port}/{database}");
    Some(match protection {
        PgProtection::Verified => target,
        // The mode stays with the target: it is part of what the
        // password is sealed for.
        PgProtection::Unverified => format!("{target}?sslmode=require"),
        PgProtection::Plaintext => format!("{target}?sslmode=disable"),
    })
}

/// Why a Postgres target a caller entered is not taken.
#[derive(Debug, PartialEq, Eq)]
pub enum TargetRefused {
    /// It holds the password, which is entered sealed and nowhere else.
    HoldsThePassword,
    /// It is not a URL seal can log in for.
    NotATarget,
}

/// The stored target of a Postgres connection whose password was sealed
/// where it was entered. A caller sends the URL as it was typed, without its
/// password: the same rules hold for it as for a whole URL entered at the
/// engine ([`prepared`]), so it says how its session is protected.
pub fn target_as_entered(url_without_password: &str) -> Result<String, TargetRefused> {
    let parsed =
        url::Url::parse(url_without_password.trim()).map_err(|_| TargetRefused::NotATarget)?;
    if parsed.password().is_some() {
        return Err(TargetRefused::HoldsThePassword);
    }
    target_of(&parsed).ok_or(TargetRefused::NotATarget)
}

/// A Postgres URL as a caller sends it: without its password, and the
/// password. `None` for what is no URL with a password.
pub fn without_password(url: &str) -> Option<(String, String)> {
    let mut parsed = url::Url::parse(url.trim()).ok()?;
    let password = percent_decoded(parsed.password()?).filter(|password| !password.is_empty())?;
    parsed.set_password(None).ok()?;
    Some((parsed.to_string(), password))
}

/// What is wrong with a Postgres connection seal cannot hold, in words for
/// whoever entered it.
pub fn postgres_url_rules() -> String {
    format!(
        "`{PG_URL_FIELD}` must be a postgres:// URL with a user, a password and a \
         database, and nothing in its query but `sslmode=verify-full`, \
         `sslmode=require`, or `sslmode=disable` for a host this deployment lets be \
         reached without TLS"
    )
}

/// The database of a sealed Postgres connection, from its stored target.
pub fn postgres_target(params: &Value) -> Option<PgTarget> {
    let parsed = url::Url::parse(filled(params, PG_TARGET_FIELD)?).ok()?;
    let sslmode = parsed
        .query_pairs()
        .find(|(key, _)| key == "sslmode")
        .map(|(_, value)| value.into_owned());
    Some(PgTarget {
        host: parsed.host_str()?.to_ascii_lowercase(),
        port: parsed.port()?,
        database: percent_decoded(parsed.path().strip_prefix('/')?)?,
        user: percent_decoded(parsed.username())?,
        // A target with no mode is a verified one: it is stored bare.
        tls: match sslmode.as_deref() {
            None => PgProtection::Verified,
            mode => PgProtection::of(mode)?,
        },
    })
}

/// A connection's parameters as they are sealed: for a Postgres connection
/// whose URL was just entered, the password apart from the rest of the URL,
/// since seal takes the password alone and the rest is where it may go. A
/// URL seal cannot log in for is left as it is, whole.
pub fn prepared(integration_id: &str, params: &Value) -> Value {
    let mut params = params.clone();
    if integration_id != "postgres" {
        return params;
    }
    let Some(fields) = params.as_object_mut() else {
        return params;
    };
    match fields.get(PG_URL_FIELD) {
        // Still sealed: its target stays with it.
        Some(sealed) if super::is_sealed(sealed) => {}
        // Sealed where it was entered: the password alone, and the target
        // came with it.
        Some(entered) if super::is_entered(entered) => {}
        Some(Value::String(url)) => match split_postgres_url(url) {
            Some((target, password)) => {
                fields.insert(PG_URL_FIELD.to_owned(), Value::String(password));
                fields.insert(PG_TARGET_FIELD.to_owned(), Value::String(target));
            }
            None => {
                fields.remove(PG_TARGET_FIELD);
            }
        },
        _ => {
            fields.remove(PG_TARGET_FIELD);
        }
    }
    params
}

/// Which of an authorization's two tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TokenRole {
    Access,
    Refresh,
}

/// The field a sealed refresh token is presented as.
pub const REFRESH_TOKEN_FIELD: &str = "refresh_token";

/// The definition of what refresh tokens are for.
const REFRESH_DEFINITION: &str = "refresh";

/// Where the tokens of an authorization-code connection may go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthorizedTokens {
    /// The token endpoint, where a refresh token gets the next pair.
    pub token_url: String,
    /// The APIs the access token may go to, each with whether it may go
    /// anywhere on the host.
    api: Vec<(String, bool)>,
    /// Where either token may be revoked.
    pub revocation_url: Option<String>,
    /// The word before the access token in the `Authorization` header:
    /// `Bearer`, or the provider's own (e.g. `Zoho-oauthtoken`).
    scheme: &'static str,
    /// Claims of the access token this process is told, where the provider
    /// puts what a connection needs in the token itself.
    claims: Vec<String>,
}

/// The field an authorization-code connection's client secret is held in.
pub const CLIENT_SECRET_FIELD: &str = "client_secret";

/// The field a sealed access token is presented as: the name seal seals it
/// under as it comes back from the token endpoint.
pub const ACCESS_TOKEN_FIELD: &str = "access_token";

/// The definition, within a client secret's policy, of what its access tokens
/// are for.
const API_DEFINITION: &str = "api";

/// How an OAuth client gets an access token, and where the token may go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenGrant {
    /// The token endpoint.
    pub token_url: String,
    /// How the client secret is sent there.
    client: Inject,
    /// The APIs an access token may go to, each with whether it may go
    /// anywhere on the host.
    api: Vec<(String, bool)>,
    /// How an access token is sent to them.
    token: Inject,
}

/// One destination of a secret, and how it is used there.
struct Target {
    base_url: String,
    inject: Inject,
    /// When `true`, match only this exact path (`endpoint_rule_for`) rather than
    /// the path and everything below it (`rule_for`).
    exact_path: bool,
    /// The methods the secret may be used with there; any, if `None`.
    methods: Option<Vec<Method>>,
    /// Parts of the credential that are not secret and that each request
    /// names, by field.
    plain: Vec<&'static str>,
}

/// One secret parameter of a connection.
struct Secret {
    /// The parameter holding the secret.
    field: &'static str,
    usage: Usage,
}

fn sent(field: &'static str, base_url: &str, inject: Inject) -> Secret {
    Secret {
        field,
        usage: Usage::Send {
            base_url: base_url.to_owned(),
            inject,
            any_path: false,
            presented: true,
        },
    }
}

fn verifies(field: &'static str) -> Secret {
    Secret {
        field,
        usage: Usage::Verify(HmacHash::Sha256),
    }
}

fn header(name: &str, format: &str) -> Inject {
    Inject::Header {
        name: name.to_owned(),
        format: format.to_owned(),
    }
}

fn bearer() -> Inject {
    header("Authorization", "Bearer {}")
}

fn basic(username: &str) -> Inject {
    Inject::Basic {
        username: Part::Literal(username.to_owned()),
    }
}

fn filled<'a>(params: &'a Value, name: &str) -> Option<&'a str> {
    params[name]
        .as_str()
        .filter(|value| !value.trim().is_empty())
}

/// The headers an injection sets.
fn headers_of(inject: &Inject) -> Vec<&str> {
    match inject {
        Inject::Header { name, .. } => vec![name],
        Inject::Basic { .. } => vec!["Authorization"],
        Inject::AwsSigv4 { .. } => vec![
            "Authorization",
            "X-Amz-Date",
            "X-Amz-Content-SHA256",
            "X-Amz-Security-Token",
        ],
        Inject::AzureSharedKey { .. } => vec!["Authorization", "x-ms-date", "Date"],
        _ => Vec::new(),
    }
}

/// An injection from its JSON form. seal's own types gain options between
/// versions; one this build's seal does not know is `None`, and the
/// connection that needs it is then not sealed.
fn inject_from(value: Value) -> Option<Inject> {
    serde_json::from_value(value).ok()
}

/// The longest a presigned URL or shared access signature may last: what the
/// storage agents have always allowed.
const MAX_PRESIGN_SECONDS: u32 = 7 * 24 * 3600;

/// The methods a URL can be presigned for. A rule that allows presigning must
/// name its methods, so every other method goes by a second rule.
fn presign_methods() -> Vec<Method> {
    vec![Method::Get, Method::Head, Method::Put, Method::Delete]
}

/// The plain field a request names its AWS service in, for a key that is
/// used across services.
pub const AWS_SERVICE_FIELD: &str = "aws_service";

/// The service an AWS connection signs for when a request names none.
const AWS_DEFAULT_SERVICE: &str = "bedrock";

/// The parts of a connection's credential that are not secret and that each
/// request names to seal, by field: the AWS service a request is for. A
/// request that says which (`aws_service` among its parameters) is signed
/// for that; otherwise for the connection's own, as the proxy signs.
pub fn plain_fields(integration_id: &str, params: &Value) -> BTreeMap<String, String> {
    let names_service = secrets(integration_id, params)
        .into_iter()
        .flatten()
        .any(|secret| match &secret.usage {
            Usage::Targets(targets) => targets
                .iter()
                .any(|target| target.plain.contains(&AWS_SERVICE_FIELD)),
            _ => false,
        });
    if !names_service {
        return BTreeMap::new();
    }
    let service = filled(params, AWS_SERVICE_FIELD)
        .or_else(|| filled(params, "service"))
        .unwrap_or(AWS_DEFAULT_SERVICE);
    BTreeMap::from([(AWS_SERVICE_FIELD.to_owned(), service.to_owned())])
}

/// Whether this build's seal lets a SigV4 request name its operation in
/// `X-Amz-Target`, which SQS, DynamoDB and other JSON services need.
pub fn seal_takes_amz_target() -> bool {
    !seal_format::policy::amz_header_controls_signing("x-amz-target")
}

/// Whether this build's seal lets a rule for a whole endpoint allow copies
/// from any bucket there, which a connection to S3-compatible storage needs.
pub fn seal_copies_from_any_bucket() -> bool {
    inject_from(json!({"aws_sigv4": {
        "region": "us-east-1",
        "service": "s3",
        "access_key_id": {"literal": "probe"},
        "payload": ["computed"],
        "allow_headers": ["x-amz-copy-source"],
        "allow_copy_from_any_bucket": true,
    }}))
    .is_some()
}

/// The name a parameter is stored under: `name`, or `alias` if the connection
/// has that instead.
fn stored_as(params: &Value, name: &'static str, alias: &'static str) -> &'static str {
    if params.get(name).is_none() && params.get(alias).is_some() {
        alias
    } else {
        name
    }
}

/// Whether a connection holds a parameter: readable, sealed, or sealed where
/// it was entered and on its way in.
fn holds(params: &Value, name: &str) -> bool {
    filled(params, name).is_some()
        || super::is_sealed(&params[name])
        || super::is_entered(&params[name])
}

/// An AWS secret access key, which signs each request (SigV4), and the
/// session token of temporary credentials, which goes with it.
///
/// The proxy hashes the body and says so (`caller_hash`), so a body of any
/// size is signed without seal holding it.
fn aws_secrets(integration_id: &str, params: &Value) -> Option<Vec<Secret>> {
    let storage = integration_id == "s3_compatible" || integration_id == "gcs";
    let is_gcs = integration_id == "gcs";
    // The two types name the same parameters differently, and each reads the
    // other's names too.
    let (key_field, token_field) = if storage {
        (
            stored_as(params, "secret_access_key", "aws_secret_access_key"),
            stored_as(params, "session_token", "aws_session_token"),
        )
    } else {
        (
            stored_as(params, "aws_secret_access_key", "secret_access_key"),
            stored_as(params, "aws_session_token", "session_token"),
        )
    };
    let access_key_id = first_string_param(params, &["access_key_id", "aws_access_key_id"])?;
    let region = first_string_param(params, &["region", "aws_region"]).unwrap_or_else(|| {
        if is_gcs {
            "auto".to_owned()
        } else {
            "us-east-1".to_owned()
        }
    });
    let endpoint = filled(params, "endpoint").map(normalize_endpoint);

    // Each host signed for, and the service it is there. An AWS key is
    // used for whatever service each request is for, on that service's own
    // host, so the request names the service and the key is sealed for the
    // hosts under AWS's domain: the key itself is never sent, only a
    // signature good for the one request. Storage is one service.
    let destinations: Vec<(String, Option<&str>)> = if storage {
        vec![(
            endpoint.unwrap_or_else(|| {
                if is_gcs {
                    "https://storage.googleapis.com".to_owned()
                } else {
                    format!("https://s3.{region}.amazonaws.com")
                }
            }),
            Some("s3"),
        )]
    } else {
        // Without the operation's header, half of AWS cannot be called; such
        // a connection stays readable rather than half working.
        if !seal_takes_amz_target() {
            return None;
        }
        vec![(
            // An endpoint of the connection's own is one host.
            endpoint.unwrap_or_else(|| "https://*.amazonaws.com".to_owned()),
            None,
        )]
    };

    let with_token = holds(params, token_field);
    let sigv4 = |service: Option<&str>, presign: bool| {
        let mut options = json!({
            "region": region,
            "service": match service {
                Some(service) => json!(service),
                None => json!({"field": AWS_SERVICE_FIELD}),
            },
            "access_key_id": {"literal": access_key_id},
            "payload": ["caller_hash", "computed"],
        });
        if with_token {
            options["session_token"] = json!({"field": token_field});
        }
        if storage {
            // The endpoint is addressed by path, so its host is every
            // bucket's, and a copy may read any of them.
            options["allow_headers"] = json!(["x-amz-copy-source"]);
            options["allow_copy_from_any_bucket"] = json!(true);
        }
        if presign {
            options["allow_presign"] = json!({"max_expiry_s": MAX_PRESIGN_SECONDS});
        }
        inject_from(json!({"aws_sigv4": options}))
    };

    let mut key_targets = Vec::new();
    let mut token_targets = Vec::new();
    for (base_url, service) in &destinations {
        let plain = match service {
            Some(_) => Vec::new(),
            None => vec![AWS_SERVICE_FIELD],
        };
        if storage {
            key_targets.push(Target {
                base_url: base_url.clone(),
                inject: sigv4(*service, true)?,
                exact_path: false,
                methods: Some(presign_methods()),
                plain: plain.clone(),
            });
        }
        key_targets.push(Target {
            base_url: base_url.clone(),
            inject: sigv4(*service, false)?,
            exact_path: false,
            methods: None,
            plain,
        });
        token_targets.push(Target {
            base_url: base_url.clone(),
            // A session token is part of a presigned URL, where its key's
            // rule presigns: only storage does.
            inject: Inject::Companion {
                allow_presign: storage,
            },
            exact_path: false,
            methods: None,
            plain: Vec::new(),
        });
    }
    let mut secrets = vec![Secret {
        field: key_field,
        usage: Usage::Targets(key_targets),
    }];
    if with_token {
        secrets.push(Secret {
            field: token_field,
            usage: Usage::Targets(token_targets),
        });
    }
    Some(secrets)
}

/// The client-credentials types, and the parameter that holds each one's
/// client secret.
const CLIENT_CREDENTIALS_TYPES: &[(&str, &str)] = &[
    ("microsoft_entra_client_credentials", "client_secret"),
    ("http_oauth2_client_credentials", "client_secret"),
];

/// What stands for a secret while a connection's token request is worked
/// out: the request's shape is taken, and the stand-in never sent.
const SECRET_STAND_IN: &str = "(sealed)";

/// The parameter holding a client-credentials connection's secret. A type
/// an agent declared holds it where its base does.
pub fn client_secret_field(integration_id: &str) -> Option<&'static str> {
    if let Some(declared) = crate::declared::find(integration_id) {
        return declared
            .declaration
            .client_credentials
            .as_ref()
            .map(|cc| cc.secret_field.as_str());
    }
    let declared = crate::derived::find(integration_id);
    let integration_id = declared
        .as_ref()
        .map_or(integration_id, |declared| declared.base.integration_id);
    CLIENT_CREDENTIALS_TYPES
        .iter()
        .find(|(known, _)| *known == integration_id)
        .map(|(_, field)| *field)
}

/// A client-credentials connection's token request, as the type builds it,
/// with a stand-in for the secret: the grant's shape, without the secret.
pub(crate) fn client_credentials_request(
    connection_id: &str,
    integration_id: &str,
    params: &Value,
) -> Option<(crate::auth::token_cache::DeferredAuth, Option<String>)> {
    let field = client_secret_field(integration_id)?;
    if !holds(params, field) {
        return None;
    }
    let mut stand_in = params.clone();
    stand_in[field] = Value::String(SECRET_STAND_IN.to_owned());
    let mut headers = std::collections::HashMap::new();
    let described = crate::auth::provider_auth::describe_connection_auth(
        connection_id,
        integration_id,
        &stand_in,
        &mut headers,
    );
    Some((described.deferred_auth?, described.base_url))
}

/// How a client-credentials connection gets its access token.
fn token_grant(integration_id: &str, params: &Value) -> Option<TokenGrant> {
    use crate::auth::token_cache::{DeferredAuth, TokenRequestBody};
    let (request, base_url) = client_credentials_request("", integration_id, params)?;
    let DeferredAuth::OAuth2ClientCredentials {
        token_url,
        header_name,
        header_value_prefix,
        request_body,
        basic_auth,
        ..
    } = request;
    let client = match (basic_auth, request_body) {
        (Some((client_id, _)), _) => basic(&client_id),
        (None, TokenRequestBody::Json(_)) => Inject::JsonField {
            pointer: "/client_secret".to_owned(),
        },
        (None, TokenRequestBody::FormUrlEncoded(_)) => Inject::FormField {
            name: "client_secret".to_owned(),
        },
    };
    let declared_paths = crate::declared::find(integration_id).and_then(|declared| {
        let cc = declared.declaration.client_credentials.as_ref()?;
        (!cc.api_paths.is_empty()).then(|| cc.api_paths.clone())
    });
    let api = match integration_id {
        _ if declared_paths.is_some() => {
            let base = base_url?;
            let base = base.trim_end_matches('/');
            declared_paths
                .unwrap_or_default()
                .iter()
                .map(|path| (format!("{base}{path}"), false))
                .collect()
        }
        _ => vec![(base_url?, false)],
    };
    Some(TokenGrant {
        token_url,
        client,
        api,
        token: header(
            &header_name,
            &format!("{}{{}}", header_value_prefix.unwrap_or_default()),
        ),
    })
}

/// How a connection whose client secret is sealed gets its access token, if
/// it is of a type that gets one.
pub fn sealed_token_grant(integration_id: &str, params: &Value) -> Option<TokenGrant> {
    let field = client_secret_field(integration_id)?;
    super::is_sealed(&params[field])
        .then(|| token_grant(integration_id, params))
        .flatten()
}

/// Where the tokens of an authorization-code connection may go, if the type
/// is one.
pub fn authorized_tokens(integration_id: &str, params: &Value) -> Option<AuthorizedTokens> {
    let meta = find_connection_type(integration_id)?;
    let config = meta.oauth_config?;
    let effective = crate::auth::provider_auth::resolve_effective_oauth_config(config, params);
    if effective.token_url.is_empty() {
        return None;
    }
    let declared = crate::declared::find(integration_id);
    let mut api = if let Some(declared) = declared.as_ref() {
        // A declared type says where its access token goes; on a platform
        // app, in either environment, as a compiled type's does.
        if on_platform_app(params) {
            let mut api = Vec::new();
            for of_environment in &environments(params) {
                for entry in declared.oauth_api(of_environment, None)? {
                    if !api.contains(&entry) {
                        api.push(entry);
                    }
                }
            }
            api
        } else {
            declared.oauth_api(params, None)?
        }
    } else if on_platform_app(params) {
        // A connection on a platform app uses the app's client secret, which
        // is sealed once for every connection on the app: for the API's
        // hosts in either environment, since the policy of the tokens it
        // gets is sealed inside it.
        let mut api = Vec::new();
        for of_environment in &environments(params) {
            let base_url =
                crate::auth::provider_auth::resolve_oauth_base_url(config, of_environment)?;
            let entry = (base_url, !config.base_url_path_template.is_empty());
            if !api.contains(&entry) {
                api.push(entry);
            }
        }
        api
    } else {
        let base_url = crate::auth::provider_auth::resolve_oauth_base_url(config, params)?;
        // A base that takes part of its path from the authorization itself
        // (a company id from the callback) is not known until a flow
        // completes, and the proxy holds requests to it. The token is sealed
        // for the API's host.
        vec![(base_url, !config.base_url_path_template.is_empty())]
    };
    let endpoint_environments = if on_platform_app(params) {
        environments(params)
    } else {
        vec![params.clone()]
    };
    for endpoint in meta.named_endpoints {
        for of_environment in &endpoint_environments {
            if let Ok(resolved) = resolve_named_endpoint(meta, endpoint.name, of_environment) {
                let entry = (resolved.base_url, false);
                if !api.contains(&entry) {
                    api.push(entry);
                }
            }
        }
    }
    Some(AuthorizedTokens {
        token_url: effective.token_url,
        api,
        scheme: crate::auth::provider_auth::token_header_scheme(config),
        revocation_url: Some(effective.revocation_endpoint).filter(|url| !url.is_empty()),
        claims: declared
            .and_then(|declared| {
                declared
                    .declaration
                    .oauth
                    .as_ref()
                    .map(|oauth| oauth.expose_claims.clone())
            })
            .unwrap_or_default(),
    })
}

/// Whether a connection uses a platform OAuth app in place of a client of
/// its own.
fn on_platform_app(params: &Value) -> bool {
    params.get(crate::oauth_apps::OAUTH_APP_PARAM).is_some()
}

/// A connection's parameters in each environment a type's descriptor tells
/// apart.
fn environments(params: &Value) -> Vec<Value> {
    ["production", "sandbox"]
        .into_iter()
        .map(|environment| {
            let mut of_environment = params.clone();
            of_environment["environment"] = json!(environment);
            of_environment
        })
        .collect()
}

/// How an authorization-code client's secret is sent to the type's token
/// endpoint.
fn client_inject(integration_id: &str, params: &Value) -> Option<Inject> {
    use runtara_dsl::agent_meta::TokenEndpointAuth;
    let config = find_connection_type(integration_id)?.oauth_config?;
    let effective = crate::auth::provider_auth::resolve_effective_oauth_config(config, params);
    Some(match effective.token_endpoint_auth {
        TokenEndpointAuth::HttpBasic => basic(filled(params, "client_id")?),
        TokenEndpointAuth::FormBody => Inject::FormField {
            name: CLIENT_SECRET_FIELD.to_owned(),
        },
    })
}

/// How an authorization-code connection's client secret is sent to its token
/// endpoint, if it has one: its own, or, for a connection on a platform OAuth
/// app, the app's, which is among the parameters only as a request is made
/// (see [`super::SealedCredentials::with_shared_client`]). A connection on an
/// app holds no client secret of its own: one stored with it is not this.
fn authorized_client(integration_id: &str, params: &Value) -> Option<Inject> {
    if on_platform_app(params) {
        if !super::is_shared(&params[CLIENT_SECRET_FIELD]) {
            return None;
        }
    } else if !holds(params, CLIENT_SECRET_FIELD) {
        return None;
    }
    client_inject(integration_id, params)
}

/// The policy a platform OAuth app's client secret is sealed with, for
/// connections whose parameters are `params` (with the app's client ID): to
/// the type's token endpoint, for a code exchange or a refresh only, with any
/// tenant's record. `None` if the type takes no such client.
pub fn shared_client_policy(
    integration_id: &str,
    params: &Value,
    allowances: &Allowances,
) -> Option<Policy> {
    if !on_platform_app(params) {
        return None;
    }
    let mut tokens = authorized_tokens(integration_id, params)?;
    if let Some(api_base) = allowances.api_bases.get(integration_id) {
        tokens.api = if let Some(declared) = crate::declared::find(integration_id) {
            declared.oauth_api(params, Some(api_base))?
        } else {
            vec![(api_base.clone(), true)]
        };
    }
    let client = client_inject(integration_id, params)?;
    authorized_client_policy(&tokens, &client, true, allowances)
}

/// `tokens`' token and revocation endpoints on the stand-in for
/// `integration_id`'s provider, if it has one.
fn stand_in_endpoints(
    tokens: &mut AuthorizedTokens,
    integration_id: &str,
    allowances: &Allowances,
) {
    tokens.token_url = allowances.stood_in(integration_id, &tokens.token_url);
    tokens.revocation_url = tokens
        .revocation_url
        .as_deref()
        .map(|url| allowances.stood_in(integration_id, url));
}

/// Whether an authorization-code connection's client secret is sealed, and
/// so seal's to send.
pub fn sealed_authorized_client(integration_id: &str, params: &Value) -> bool {
    super::is_sealed(&params[CLIENT_SECRET_FIELD])
        && authorized_client(integration_id, params).is_some()
        && authorized_tokens(integration_id, params).is_some()
}

/// Whether a sealed client secret is also sent when a token is revoked: where
/// the provider has the client authenticate with HTTP Basic.
pub fn client_secret_revokes(integration_id: &str, params: &Value) -> bool {
    sealed_authorized_client(integration_id, params)
        && matches!(
            authorized_client(integration_id, params),
            Some(Inject::Basic { .. })
        )
}

/// Where the tokens of a connection whose refresh token is sealed may go.
pub fn sealed_authorized_tokens(integration_id: &str, params: &Value) -> Option<AuthorizedTokens> {
    super::is_sealed(&params[REFRESH_TOKEN_FIELD])
        .then(|| authorized_tokens(integration_id, params))
        .flatten()
}

/// What an authorization's tokens are sealed for: the rules of the access
/// token, those of the refresh token, the definitions naming both, and how
/// a token endpoint's answer is sealed.
struct TokenRules {
    to_api: Vec<Rule>,
    to_token_endpoint: Vec<Rule>,
    definitions: BTreeMap<PolicyName, Definition>,
    seal_response: SealResponse,
}

fn token_rules(tokens: &AuthorizedTokens, allowances: &Allowances) -> Option<TokenRules> {
    // Runtara revokes with a JSON body naming the token.
    let revoke = |rules: &mut Vec<Rule>| {
        if let Some(url) = &tokens.revocation_url {
            let inject = Inject::JsonField {
                pointer: "/token".to_owned(),
            };
            rules.push(endpoint_rule_for(url, &inject, allowances)?);
        }
        Some(())
    };

    let mut to_api = Vec::new();
    for (base_url, any_path) in &tokens.api {
        let attached = header("Authorization", &format!("{} {{}}", tokens.scheme));
        let rule = rule_for(base_url, &attached, *any_path, allowances)?;
        if !to_api.contains(&rule) {
            to_api.push(rule);
        }
    }
    revoke(&mut to_api)?;

    let seal_response = SealResponse {
        format: ResponseFormat::Json,
        fields: vec![
            SealedField {
                at: "/access_token".to_owned(),
                as_field: FieldName::new(ACCESS_TOKEN_FIELD).ok()?,
                policy: PolicyName::new(API_DEFINITION).ok()?,
                expose_claims: tokens.claims.clone(),
            },
            SealedField {
                at: "/refresh_token".to_owned(),
                as_field: FieldName::new(REFRESH_TOKEN_FIELD).ok()?,
                policy: PolicyName::new(REFRESH_DEFINITION).ok()?,
                expose_claims: Vec::new(),
            },
        ],
    };
    let mut refresh = endpoint_rule_for(
        &tokens.token_url,
        &Inject::FormField {
            name: REFRESH_TOKEN_FIELD.to_owned(),
        },
        allowances,
    )?;
    refresh.seal_response = Some(seal_response.clone());
    let mut to_token_endpoint = vec![refresh];
    revoke(&mut to_token_endpoint)?;

    let definitions = BTreeMap::from([
        (
            PolicyName::new(API_DEFINITION).ok()?,
            Definition {
                rules: to_api.clone(),
            },
        ),
        (
            PolicyName::new(REFRESH_DEFINITION).ok()?,
            Definition {
                rules: to_token_endpoint.clone(),
            },
        ),
    ]);
    Some(TokenRules {
        to_api,
        to_token_endpoint,
        definitions,
        seal_response,
    })
}

/// The policy of one of an authorization's tokens. Each names both
/// definitions, so that the pair a refresh brings back has these same
/// policies, however many times it is refreshed.
fn token_policy(
    role: TokenRole,
    tokens: &AuthorizedTokens,
    allowances: &Allowances,
) -> Option<Policy> {
    let rules = token_rules(tokens, allowances)?;
    Some(Policy {
        rules: match role {
            TokenRole::Access => rules.to_api,
            TokenRole::Refresh => rules.to_token_endpoint,
        },
        definitions: rules.definitions,
        shared: false,
        verify: None,
        intake: None,
    })
}

/// The policy of an authorization-code connection's client secret: to the
/// token endpoint, where what comes back is sealed as the tokens' own
/// policies say, and to the revocation endpoint if the client authenticates
/// there. `shared` for a platform OAuth app's, which serves every tenant's
/// connections on the app.
fn authorized_client_policy(
    tokens: &AuthorizedTokens,
    client: &Inject,
    shared: bool,
    allowances: &Allowances,
) -> Option<Policy> {
    let rules = token_rules(tokens, allowances)?;
    let mut to_token_endpoint = endpoint_rule_for(&tokens.token_url, client, allowances)?;
    to_token_endpoint.seal_response = Some(rules.seal_response);
    // A platform's secret goes with any tenant's record, so only with the
    // grants a tenant's own authorization makes: never one that gets a token
    // for the client itself.
    if shared {
        to_token_endpoint.require_form = BTreeMap::from([(
            "grant_type".to_owned(),
            vec!["authorization_code".to_owned(), "refresh_token".to_owned()],
        )]);
    }
    let mut client_rules = vec![to_token_endpoint];
    if let (Some(url), Inject::Basic { .. }) = (&tokens.revocation_url, client) {
        client_rules.push(endpoint_rule_for(url, client, allowances)?);
    }
    Some(Policy {
        rules: client_rules,
        definitions: rules.definitions,
        shared,
        verify: None,
        intake: None,
    })
}

/// The policy of a client secret, and of the access tokens it gets.
fn client_secret_policy(grant: &TokenGrant, allowances: &Allowances) -> Option<Policy> {
    let mut to_token_endpoint = endpoint_rule_for(&grant.token_url, &grant.client, allowances)?;
    to_token_endpoint.seal_response = Some(SealResponse {
        format: ResponseFormat::Json,
        fields: vec![SealedField {
            at: "/access_token".to_owned(),
            as_field: FieldName::new(ACCESS_TOKEN_FIELD).ok()?,
            policy: PolicyName::new(API_DEFINITION).ok()?,
            expose_claims: Vec::new(),
        }],
    });
    let mut to_api = Vec::new();
    for (base_url, any_path) in &grant.api {
        to_api.push(rule_for(base_url, &grant.token, *any_path, allowances)?);
    }
    Some(Policy {
        rules: vec![to_token_endpoint],
        definitions: BTreeMap::from([(
            PolicyName::new(API_DEFINITION).ok()?,
            Definition { rules: to_api },
        )]),
        shared: false,
        verify: None,
        intake: None,
    })
}

/// Whether a connection's requests are signed by seal with SigV4. The body's
/// hash is then the caller's to send.
pub fn signs_with_sigv4(integration_id: &str, params: &Value) -> bool {
    secrets(integration_id, params)
        .into_iter()
        .flatten()
        .any(|secret| match &secret.usage {
            Usage::Targets(targets) => targets
                .iter()
                .any(|target| matches!(target.inject, Inject::AwsSigv4 { .. })),
            _ => false,
        })
}

/// Reason an outbound request was refused before being handed to `seal`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RequestRefusal {
    /// The request URL is invalid or its path would change under normalization.
    BadRequest(&'static str),
    /// The request method or route is outside the connection type's allowed operations.
    PolicyDenied(&'static str),
}

/// Whether [`check_request`] lets `method` on `url` through (test support).
#[cfg(any(test, feature = "test-util"))]
pub fn check_request_for_conformance(
    integration_id: &str,
    method: &str,
    url: &str,
    path: &str,
) -> bool {
    check_request(integration_id, method, url, path).is_ok()
}

/// Checks the route and HTTP method restrictions a declared connection type
/// states (`allowedRequests`) that `seal`'s `path`/`path_prefix` rules cannot
/// express alone (such as excluding one sub-action under an allowed prefix, or
/// restricting read-only metadata endpoints to `GET`).
pub(super) fn check_request(
    integration_id: &str,
    method: &str,
    raw_url: &str,
    written_path: &str,
) -> Result<(), RequestRefusal> {
    let Some(declared) = crate::declared::find(integration_id)
        .filter(|declared| !declared.declaration.allowed_requests.is_empty())
    else {
        return Ok(());
    };
    let parsed = url::Url::parse(raw_url).map_err(|_| RequestRefusal::BadRequest("invalid URL"))?;
    if parsed.fragment().is_some() {
        return Err(RequestRefusal::BadRequest(
            "URL must not contain a fragment",
        ));
    }
    if parsed.path() != written_path {
        return Err(RequestRefusal::BadRequest(
            "URL path would change when normalised",
        ));
    }
    if declared.request_allowed(method, written_path) {
        Ok(())
    } else {
        Err(RequestRefusal::PolicyDenied(
            "request method or path is not allowed by the connection type's policy",
        ))
    }
}

/// Server-managed companion secrets `(field_name, trigger_field, literal_value)`
/// sealed automatically whenever `trigger_field` is sealed.
pub fn synthetic_secrets(
    integration_id: &str,
) -> &'static [(&'static str, &'static str, &'static str)] {
    crate::declared::find(integration_id).map_or(&[], |declared| declared.synthetic)
}

/// Whether `field` is a server-managed synthetic companion secret for
/// `integration_id`.
pub fn is_synthetic_secret(integration_id: &str, field: &str) -> bool {
    synthetic_secrets(integration_id)
        .iter()
        .any(|(name, _, _)| *name == field)
}

/// An MCP server's secrets. The one its `auth_mode` names is sent; the other,
/// if the connection still holds it, is sealed and left out. The server's URL
/// is one endpoint, and the proxy does not hold requests to its path, so the
/// secret may go anywhere on its host.
fn mcp_secrets(params: &Value) -> Option<Vec<Secret>> {
    let url = filled(params, "url")?;
    let mode = params["auth_mode"].as_str().unwrap_or("none");
    let secrets = [
        ("bearer_token", bearer(), mode == "bearer"),
        (
            "api_key_value",
            header(
                filled(params, "api_key_header").unwrap_or("X-API-Key"),
                "{}",
            ),
            mode == "api_key",
        ),
    ];
    // A static header of the connection's own replaces the credential's
    // today. seal would set the credential instead, so such a connection is
    // not sealed.
    let overridden = |inject: &Inject| {
        params["extra_headers"].as_object().is_some_and(|extras| {
            extras.keys().any(|name| {
                headers_of(inject)
                    .iter()
                    .any(|set| name.eq_ignore_ascii_case(set))
            })
        })
    };
    if secrets
        .iter()
        .any(|(_, inject, presented)| *presented && overridden(inject))
    {
        return None;
    }
    Some(
        secrets
            .into_iter()
            .map(|(field, inject, presented)| Secret {
                field,
                usage: Usage::Send {
                    base_url: url.to_owned(),
                    inject,
                    any_path: true,
                    presented,
                },
            })
            .collect(),
    )
}

/// The secrets of a type declared whole ([`crate::declared`]), built as a
/// compiled type builds its own, so the same declaration makes the same
/// policy. `None` when a destination does not render: the connection is not
/// sealed, and nothing is sent.
fn declared_secrets(
    declared: &crate::declared::DeclaredType,
    params: &Value,
    api_base: Option<&str>,
) -> Option<Vec<Secret>> {
    use runtara_dsl::declared_connection::{InjectSpec, SecretUsage};
    let declaration = declared.declaration;
    let integration_id = declared.id();
    // A connection without a field it must have sends nothing: no secret
    // of it is sealed for anywhere.
    if declaration
        .requires_present
        .iter()
        .any(|name| !params[name.as_str()].is_string())
    {
        return None;
    }
    let env = declaration.evaluate(params);
    let base = || match api_base {
        Some(base) => Some(base.trim_end_matches('/').to_owned()),
        None => declared.base_url(params),
    };
    let url_of = |template: &Option<String>| match template {
        None => base(),
        Some(template) => match api_base {
            Some(base) => Some(base.trim_end_matches('/').to_owned()),
            None => declaration
                .render_url(template, &env)
                .ok()
                .map(|url| url.trim_end_matches('/').to_owned()),
        },
    };
    let inject = |spec: &InjectSpec| -> Option<Inject> {
        Some(match spec {
            InjectSpec::Bearer => bearer(),
            InjectSpec::Header { name, format } => header(name, format),
            InjectSpec::Basic {
                username,
                as_stored,
            } => {
                let username = declaration.render(username, &env).ok()?;
                // As `http_basic_auth` refuses it: the header could not be
                // read back.
                if !as_stored && (username.contains(':') || username.contains(char::is_whitespace))
                {
                    return None;
                }
                basic(&username)
            }
            InjectSpec::BasicWithField { username_field } => Inject::Basic {
                username: Part::Field(FieldName::new(username_field.as_str()).ok()?),
            },
            InjectSpec::Companion => Inject::Companion {
                allow_presign: false,
            },
            InjectSpec::Path { prefix } => Inject::Path {
                prefix: prefix.clone(),
            },
            InjectSpec::Query { name } => Inject::Query { name: name.clone() },
            InjectSpec::AzureSharedKey {
                account,
                service,
                presign,
            } => {
                let account = declaration.render(account, &env).ok()?;
                let mut options = json!({"account": {"literal": account}, "service": service});
                if *presign {
                    options["allow_presign"] = json!({"max_expiry_s": MAX_PRESIGN_SECONDS});
                }
                inject_from(json!({"azure_shared_key": options}))?
            }
        })
    };
    let methods = |methods: &Option<Vec<String>>| -> Option<Option<Vec<Method>>> {
        match methods {
            None => Some(None),
            Some(methods) => Some(Some(
                methods
                    .iter()
                    .map(|m| serde_json::from_value(json!(m.to_ascii_uppercase())).ok())
                    .collect::<Option<Vec<Method>>>()?,
            )),
        }
    };
    let mut secrets = Vec::new();
    if declaration.oauth.is_some() {
        let tokens = authorized_tokens(integration_id, params)?;
        secrets.push(Secret {
            field: ACCESS_TOKEN_FIELD,
            usage: Usage::Token(TokenRole::Access, tokens.clone()),
        });
        secrets.push(Secret {
            field: REFRESH_TOKEN_FIELD,
            usage: Usage::Token(TokenRole::Refresh, tokens.clone()),
        });
        if let Some(client) = authorized_client(integration_id, params) {
            secrets.push(Secret {
                field: CLIENT_SECRET_FIELD,
                usage: Usage::AuthorizedClient(tokens, client),
            });
        }
    }
    for secret in &declaration.secrets {
        let field = secret.field.as_str();
        let usage = match &secret.usage {
            SecretUsage::Send(send) => Usage::Send {
                base_url: url_of(&send.url)?,
                inject: inject(&send.inject)?,
                any_path: send.any_path,
                presented: true,
            },
            SecretUsage::Targets(specs) => {
                let mut targets = Vec::new();
                for spec in specs {
                    let url = url_of(&spec.url)?;
                    let inject = inject(&spec.inject)?;
                    let methods = methods(&spec.methods)?;
                    let paths: Vec<&str> = if spec.paths.is_empty() {
                        vec![""]
                    } else {
                        spec.paths.iter().map(String::as_str).collect()
                    };
                    for path in paths {
                        targets.push(Target {
                            base_url: format!("{url}{path}"),
                            inject: inject.clone(),
                            exact_path: spec.exact_path,
                            methods: methods.clone(),
                            plain: Vec::new(),
                        });
                    }
                    if spec.named_endpoints {
                        for endpoint in &declaration.named_endpoints {
                            if let Ok(resolved) = declared.named_endpoint(&endpoint.name, params) {
                                targets.push(Target {
                                    base_url: resolved.base_url,
                                    inject: inject.clone(),
                                    exact_path: false,
                                    methods: None,
                                    plain: Vec::new(),
                                });
                            }
                        }
                    }
                }
                Usage::Targets(targets)
            }
            // Never sealed: no policy.
            SecretUsage::Readable => continue,
            SecretUsage::Verify => Usage::Verify(HmacHash::Sha256),
            SecretUsage::VerifyToken => Usage::VerifyToken,
            // The authorization-code client's secret is among the tokens'.
            SecretUsage::ClientSecret if declaration.oauth.is_some() => continue,
            SecretUsage::ClientSecret => Usage::ClientSecret(token_grant(integration_id, params)?),
        };
        secrets.push(Secret { field, usage });
    }
    Some(secrets)
}

/// The connection types whose secrets are sealed, and what each secret is
/// for. This mirrors what `describe_connection_auth` does for the same types.
fn secrets(integration_id: &str, params: &Value) -> Option<Vec<Secret>> {
    secrets_for(integration_id, params, None)
}

fn secrets_for(
    integration_id: &str,
    params: &Value,
    api_base: Option<&str>,
) -> Option<Vec<Secret>> {
    // A connection type an agent declared is its base type with a base URL
    // rendered from the declaration: its secrets are the base's, under the
    // same names, sealed for the rendered URL. Parameters that do not render
    // name no destination, and are not sealed.
    if let Some(translated) = crate::derived::to_base(integration_id, params) {
        let (base, base_params) = translated.ok()?;
        return secrets_for(base, &base_params, None);
    }
    // A type declared whole says where each of its secrets goes.
    if let Some(declared) = crate::declared::find(integration_id) {
        return declared_secrets(&declared, params, api_base);
    }
    let one = |field, base_url: &str, inject| Some(vec![sent(field, base_url, inject)]);
    match integration_id {
        "openai_api_key" => one("api_key", &openai_proxy_base_url(params), bearer()),
        "gemini_api_key" => one(
            "api_key",
            GEMINI_API_BASE_URL,
            header("x-goog-api-key", "{}"),
        ),
        "anthropic_api_key" => one("api_key", ANTHROPIC_API_BASE_URL, header("x-api-key", "{}")),
        "bedrock_api_key" => one(
            "api_key",
            &crate::auth::provider_auth::bedrock_api_key_base_url(params)?,
            bearer(),
        ),
        "mistral_api_key" => one("api_key", MISTRAL_API_BASE_URL, bearer()),
        "openai_compatible" => one(
            "api_key",
            &crate::auth::provider_auth::openai_compatible_base_url(params)?,
            bearer(),
        ),
        // Telegram takes the token in the URL's path: `/bot<token>/<method>`.
        // A request names the method only, and seal puts the token before it.
        // Its webhooks carry the secret token given to `setWebhook` as it
        // is (`webhooks::declared`), checked and never sent.
        "telegram_bot" => Some(vec![
            sent(
                "bot_token",
                TELEGRAM_API_BASE,
                Inject::Path {
                    prefix: "/bot{}".to_owned(),
                },
            ),
            Secret {
                field: WEBHOOK_SECRET_FIELD,
                usage: Usage::VerifyToken,
            },
        ]),
        "slack_bot" => Some(vec![
            sent("bot_token", "https://slack.com", bearer()),
            verifies("signing_secret"),
        ]),
        "mailgun" => {
            let base_url = match params["region"].as_str().unwrap_or("us") {
                "eu" => "https://api.eu.mailgun.net",
                _ => "https://api.mailgun.net",
            };
            Some(vec![
                sent("api_key", base_url, basic("api")),
                verifies("webhook_signing_key"),
            ])
        }
        "mcp" => mcp_secrets(params),
        // The private key of a client certificate. The certificate, and any
        // CA the server is checked with, are public: they are part of the
        // key's policy, so changing either needs the key again.
        "http_mtls" => Some(vec![Secret {
            field: "client_private_key_pem",
            usage: Usage::Targets(vec![Target {
                base_url: filled(params, "base_url")?.to_owned(),
                inject: Inject::ClientCert {
                    cert: Part::Literal(
                        filled(params, "client_certificate_pem")?.trim().to_owned(),
                    ),
                    chain: None,
                    ca: filled(params, "server_ca_pem").map(|ca| ca.trim().to_owned()),
                    server_name: None,
                },
                exact_path: false,
                methods: None,
                plain: Vec::new(),
            }]),
        }]),
        "aws_credentials" | "s3_compatible" | "gcs" => aws_secrets(integration_id, params),
        "postgres" => Some(vec![Secret {
            field: PG_URL_FIELD,
            usage: Usage::Postgres(postgres_target(params)?),
        }]),
        "sftp" => {
            let target = sftp_target(params).ok()?;
            Some(vec![
                Secret {
                    field: SFTP_PRIVATE_KEY_FIELD,
                    usage: Usage::Ssh {
                        target: target.clone(),
                        auth: SshAuthKind::PrivateKey,
                        presented: target.auth_method == SshAuthKind::PrivateKey,
                    },
                },
                Secret {
                    field: SFTP_PASSWORD_FIELD,
                    usage: Usage::Ssh {
                        target: target.clone(),
                        auth: SshAuthKind::Password,
                        presented: target.auth_method == SshAuthKind::Password,
                    },
                },
            ])
        }
        _ if authorized_tokens(integration_id, params).is_some() => {
            let tokens = authorized_tokens(integration_id, params)?;
            let mut secrets = vec![
                Secret {
                    field: ACCESS_TOKEN_FIELD,
                    usage: Usage::Token(TokenRole::Access, tokens.clone()),
                },
                Secret {
                    field: REFRESH_TOKEN_FIELD,
                    usage: Usage::Token(TokenRole::Refresh, tokens.clone()),
                },
            ];
            if let Some(client) = authorized_client(integration_id, params) {
                secrets.push(Secret {
                    field: CLIENT_SECRET_FIELD,
                    usage: Usage::AuthorizedClient(tokens, client),
                });
            }
            Some(secrets)
        }
        _ if client_secret_field(integration_id).is_some() => Some(vec![Secret {
            field: client_secret_field(integration_id)?,
            usage: Usage::ClientSecret(token_grant(integration_id, params)?),
        }]),
        "http_bearer" => one("token", filled(params, "base_url")?, bearer()),
        "http_basic" => {
            let username = params["username"].as_str()?;
            // As `http_basic_auth` refuses it: the header could not be read back.
            if username.contains(':') {
                return None;
            }
            one("password", filled(params, "base_url")?, basic(username))
        }
        "http_api_key" => {
            use runtara_dsl::derived_connection::{
                ApiKeySendIn, api_key_send_in, header_value_format, query_param_name,
            };
            let inject = match api_key_send_in(params).ok()? {
                ApiKeySendIn::Header => header(
                    filled(params, "header_name").unwrap_or("X-API-Key"),
                    // A format that is not one names no header to seal the key for.
                    header_value_format(params).ok()?,
                ),
                ApiKeySendIn::Query => Inject::Query {
                    name: query_param_name(params).ok()?.to_owned(),
                },
            };
            one("api_key", filled(params, "base_url")?, inject)
        }
        _ => None,
    }
}

/// How seal presigns a connection's URLs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presigning {
    /// A presigned URL (AWS Signature Version 4).
    AwsSigV4,
    /// A shared access signature (Azure Storage).
    AzureSharedKey,
}

/// How a connection's URLs are presigned: `None` when none of its secrets
/// may presign one.
pub fn presigning(integration_id: &str, params: &Value) -> Option<Presigning> {
    let presigns = |inject: &Inject| match inject {
        Inject::AwsSigv4 {
            allow_presign: Some(_),
            ..
        } => Some(Presigning::AwsSigV4),
        Inject::AzureSharedKey {
            allow_presign: Some(_),
            ..
        } => Some(Presigning::AzureSharedKey),
        _ => None,
    };
    secrets(integration_id, params)?
        .iter()
        .find_map(|secret| match &secret.usage {
            Usage::Send { inject, .. } => presigns(inject),
            Usage::Targets(targets) => targets.iter().find_map(|t| presigns(&t.inject)),
            _ => None,
        })
}

/// The parameters a connection's requests present to seal: its sealed secrets
/// that are sent, and that its current settings use. A secret that only
/// verifies is never among them, since it may go nowhere.
pub fn request_fields(integration_id: &str, params: &Value) -> Vec<String> {
    // A webhook's registration presents a secret token sealed to register it
    // (`seal_webhook_secret`, whose marker names the connection) beside the
    // bot token, for that request. One entered with the connection is only
    // checked, and goes with no request.
    if integration_id == "telegram_bot"
        && params[WEBHOOK_SECRET_FIELD][super::SEALED_MARKER]["connection"].is_string()
    {
        return vec!["bot_token".to_owned(), WEBHOOK_SECRET_FIELD.to_owned()];
    }
    // A client secret goes to its token endpoint only. What a request
    // presents is the access token got with it.
    if client_secret_field(integration_id).is_some() {
        return vec![ACCESS_TOKEN_FIELD.to_owned()];
    }
    secrets(integration_id, params)
        .into_iter()
        .flatten()
        .filter(|secret| {
            matches!(
                secret.usage,
                Usage::Send {
                    presented: true,
                    ..
                } | Usage::Targets(_)
                    | Usage::Token(TokenRole::Access, _)
                    | Usage::Postgres(_)
                    | Usage::Ssh {
                        presented: true,
                        ..
                    }
            )
        })
        .map(|secret| secret.field.to_owned())
        // Each extra header of an MCP connection goes with every request.
        .chain(
            extra_headers(integration_id, params).map(|(header, _)| extra_header_parameter(header)),
        )
        .collect()
}

/// The request headers seal sets for a connection's secrets. A caller may not
/// set them too, so the proxy drops any the agent sent before handing the
/// request to seal, as it always overrode them.
pub fn injected_headers(integration_id: &str, params: &Value) -> Vec<String> {
    let mut headers: Vec<String> = Vec::new();
    for secret in secrets(integration_id, params).into_iter().flatten() {
        let injects: Vec<&Inject> = match &secret.usage {
            Usage::Send {
                inject,
                presented: true,
                ..
            } => vec![inject],
            Usage::Targets(targets) => targets.iter().map(|target| &target.inject).collect(),
            Usage::ClientSecret(grant) => vec![&grant.token],
            Usage::Token(TokenRole::Access, _) => {
                headers.push("Authorization".to_owned());
                Vec::new()
            }
            _ => Vec::new(),
        };
        for header in injects.into_iter().flat_map(headers_of) {
            if !headers
                .iter()
                .any(|known| known.eq_ignore_ascii_case(header))
            {
                headers.push(header.to_owned());
            }
        }
    }
    headers
}

/// Parameters a type marks secret to keep them out of the console, though
/// they are public: a certificate, a client's id. They are sent and stored
/// readable, not sealed, and seal is given them in a policy where one needs
/// them. A certificate is stored as it is; a client's id is trimmed when its
/// field is marked `trim`, as any readable field is.
const PUBLIC_SECRET_FIELDS: &[&str] = &["client_certificate_pem", "server_ca_pem", "client_id"];

/// The fields of a connection type that a caller sends sealed, and that are
/// refused readable: those it marks secret, but for the public ones. What a
/// caller is told, so that it need not know which those are.
pub fn sealed_fields(meta: &runtara_dsl::agent_meta::ConnectionTypeMeta) -> Vec<String> {
    meta.fields
        .iter()
        .filter(|field| field.is_secret && !PUBLIC_SECRET_FIELDS.contains(&field.name))
        .map(|field| field.name.to_owned())
        .collect()
}

/// The [`sealed_fields`] whose values a caller can trim before sealing them:
/// keys and tokens a provider issued, where whitespace around the value is
/// never part of it (`ConnectionFieldMeta::trims`). The engine never reads a
/// sealed value, so only a caller that reads this list trims it; one that
/// does not seals it as entered. A secret a person chose, like a password, is
/// not one of them, and is sealed as typed.
pub fn trimmed_fields(meta: &runtara_dsl::agent_meta::ConnectionTypeMeta) -> Vec<String> {
    let sealed = sealed_fields(meta);
    meta.fields
        .iter()
        .filter(|field| field.trims && sealed.iter().any(|name| name == field.name))
        .map(|field| field.name.to_owned())
        .collect()
}

/// The parameter of an MCP connection that holds the extra headers each of
/// its requests carries. Any of them may be a credential, so each value is a
/// secret: sealed for the connection's server, and attached by seal.
pub const EXTRA_HEADERS_FIELD: &str = "extra_headers";

/// The name a request knows an extra header's sealed value by.
pub fn extra_header_parameter(header: &str) -> String {
    format!("{EXTRA_HEADERS_FIELD}.{header}")
}

/// The extra header a request's parameter name is for, if it is one.
pub fn extra_header_of(parameter: &str) -> Option<&str> {
    parameter
        .strip_prefix(EXTRA_HEADERS_FIELD)?
        .strip_prefix('.')
}

/// The field an extra header's value is sealed as: header names are not
/// field names, and differ only by case.
pub fn extra_header_field(header: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = hex::encode(Sha256::digest(header.to_ascii_lowercase().as_bytes()));
    format!("xh_{}", &digest[..32])
}

/// The extra headers of an MCP connection, by name.
pub fn extra_headers<'a>(
    integration_id: &str,
    params: &'a Value,
) -> impl Iterator<Item = (&'a String, &'a Value)> {
    (integration_id == "mcp")
        .then(|| params[EXTRA_HEADERS_FIELD].as_object())
        .flatten()
        .into_iter()
        .flatten()
}

/// The policy of an extra header's value: sent as that header, to the
/// connection's server and nowhere else.
pub fn extra_header_policy(
    params: &Value,
    header: &str,
    allowances: &Allowances,
) -> Option<Policy> {
    let rule = rule_for(
        filled(params, "url")?,
        &self::header(header, "{}"),
        true,
        allowances,
    )?;
    let policy = Policy {
        rules: vec![rule],
        definitions: BTreeMap::new(),
        shared: false,
        verify: None,
        intake: None,
    };
    policy.validate().ok()?;
    Some(policy)
}

/// The secrets a connection's parameters hold readable, by parameter name:
/// what its type marks secret, and what a provider gave it. A parameter that
/// is empty or sealed is not one.
///
/// A type this build does not know is taken at its word nowhere: every
/// parameter it holds may be a secret.
pub fn readable_secrets(integration_id: &str, params: &Value) -> Vec<String> {
    let Some(fields) = params.as_object() else {
        return Vec::new();
    };
    let readable = |name: &str| filled(params, name).is_some();
    let Some(meta) = find_connection_type(integration_id) else {
        return fields
            .keys()
            .filter(|name| readable(name))
            .cloned()
            .collect();
    };
    let sealed = sealed_fields(meta);
    let mut names: Vec<&str> = sealed.iter().map(String::as_str).collect();
    names.extend([
        ACCESS_TOKEN_FIELD,
        REFRESH_TOKEN_FIELD,
        CLIENT_SECRET_FIELD,
        WEBHOOK_SECRET_FIELD,
    ]);
    names.sort_unstable();
    names.dedup();
    names
        .into_iter()
        .filter(|name| readable(name))
        .map(str::to_owned)
        .chain(
            extra_headers(integration_id, params)
                .filter(|(_, value)| value.as_str().is_some_and(|value| !value.is_empty()))
                .map(|(header, _)| extra_header_parameter(header)),
        )
        .collect()
}

/// The secrets a connection's parameters hold in any form but a sealed
/// value's marker, by parameter name: what may not be stored. Stricter than
/// [`readable_secrets`], which a request's parameters are checked with: a
/// secret parameter holding anything but nothing (absent, `null`, or empty
/// text) or a marker is one, whatever its type.
///
/// The secrets are those of [`readable_secrets`] (what the type marks secret,
/// what a provider gave it, each extra header of an MCP connection), and the
/// OAuth tokens held in a pending OAuth confirmation
/// ([`crate::service::oauth::PENDING_OAUTH_PARAM`]), at its top level or
/// among the fields it holds.
pub fn unsealed_secrets(integration_id: &str, params: &Value) -> Vec<String> {
    let Some(fields) = params.as_object() else {
        return Vec::new();
    };
    let held = |value: &Value| match value {
        Value::Null => false,
        Value::String(text) => !text.trim().is_empty(),
        other => !super::is_sealed(other),
    };
    let mut found = match find_connection_type(integration_id) {
        // Every parameter of a type this build does not know may be a secret.
        None => readable_secrets(integration_id, params),
        Some(meta) => {
            let mut names: Vec<String> = sealed_fields(meta)
                .into_iter()
                .filter(|name| name != EXTRA_HEADERS_FIELD)
                .collect();
            names.extend(
                [
                    ACCESS_TOKEN_FIELD,
                    REFRESH_TOKEN_FIELD,
                    CLIENT_SECRET_FIELD,
                    WEBHOOK_SECRET_FIELD,
                ]
                .map(str::to_owned),
            );
            names.extend(
                synthetic_secrets(integration_id)
                    .iter()
                    .map(|(name, _, _)| (*name).to_owned()),
            );
            names.sort_unstable();
            names.dedup();
            names
                .into_iter()
                .filter(|name| fields.get(name).is_some_and(held))
                .chain(
                    extra_headers(integration_id, params)
                        .filter(|(_, value)| held(value))
                        .map(|(header, _)| extra_header_parameter(header)),
                )
                .collect()
        }
    };
    if let Some(pending) = fields.get(crate::service::oauth::PENDING_OAUTH_PARAM) {
        for (place, holder) in [("", pending), ("fields.", &pending["fields"])] {
            for token in [ACCESS_TOKEN_FIELD, REFRESH_TOKEN_FIELD] {
                if holder.get(token).is_some_and(held) {
                    found.push(format!(
                        "{}.{place}{token}",
                        crate::service::oauth::PENDING_OAUTH_PARAM
                    ));
                }
            }
        }
    }
    found
}

/// Why seal cannot hold the secrets of a connection [`policies`] makes no
/// policy for, in words for whoever entered its parameters. Never includes a
/// value.
pub fn why_unsealable(integration_id: &str, params: &Value, allowances: &Allowances) -> String {
    let translated;
    let (integration_id, params) = match crate::derived::to_base(integration_id, params) {
        Some(Ok((base, base_params))) => {
            translated = base_params;
            (base, &translated)
        }
        Some(Err(_)) => {
            return "its parameters do not say where its credentials are sent".to_owned();
        }
        None => (integration_id, params),
    };
    if !is_sealable_type(integration_id) {
        return format!("`{integration_id}` is not a connection type this deployment knows");
    }
    if integration_id == "postgres" {
        return postgres_url_rules();
    }
    if integration_id == "sftp"
        && let Err(problem) = sftp_target(params)
    {
        return problem;
    }
    if integration_id == "http_api_key" {
        use runtara_dsl::derived_connection::{
            ApiKeySendIn, QUERY_PARAM_FIELD, SEND_IN_FIELD, VALUE_FORMAT_FIELD, api_key_send_in,
            header_value_format, query_param_name,
        };
        match api_key_send_in(params) {
            Err(problem) => return format!("`{SEND_IN_FIELD}` {problem}"),
            Ok(ApiKeySendIn::Header) => {
                if let Err(problem) = header_value_format(params) {
                    return format!("`{VALUE_FORMAT_FIELD}` {problem}");
                }
            }
            Ok(ApiKeySendIn::Query) => {
                if let Err(problem) = query_param_name(params) {
                    return format!("`{QUERY_PARAM_FIELD}` {problem}");
                }
            }
        }
    }
    if let Some(fields) = params.as_object() {
        for (name, value) in fields {
            let Some(text) = value.as_str() else { continue };
            // Where a browser is sent to authorize is no destination of a
            // secret.
            if name == "auth_url" || !(text.starts_with("http://") || text.starts_with("https://"))
            {
                continue;
            }
            if let Some(problem) = url_problem(text, allowances) {
                return format!("`{name}` {problem}");
            }
        }
        // With its URL in order, an MCP connection is unsealable for one
        // reason: a header of its own in the credential's place.
        let replaced = integration_id == "mcp"
            && fields
                .get("extra_headers")
                .and_then(Value::as_object)
                .is_some_and(|extras| !extras.is_empty());
        if replaced {
            return "a header in `extra_headers` replaces the credential's own".to_owned();
        }
    }
    "its parameters do not name a destination its credentials can be held for".to_owned()
}

/// What about a URL keeps a secret from being sealed for it, if anything.
fn url_problem(text: &str, allowances: &Allowances) -> Option<&'static str> {
    let Ok(url) = url::Url::parse(text) else {
        return Some("is not a URL");
    };
    if !url.username().is_empty() || url.password().is_some() {
        return Some("must not carry a username or password");
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Some("must not carry a query or fragment");
    }
    let Some(host) = url.host_str() else {
        return Some("names no host");
    };
    if url.scheme() == "http" && !allowances.allows_plain_http(&host.to_ascii_lowercase()) {
        return Some("must be https: this deployment does not let its host be reached without TLS");
    }
    None
}

/// Whether a connection type's secrets can be sealed at all, whatever its
/// parameters.
pub fn is_sealable_type(integration_id: &str) -> bool {
    SEALABLE_TYPES.contains(&integration_id)
        // A type declared whole says where each secret goes.
        || crate::declared::find(integration_id).is_some()
        // A type an agent declared, by its base.
        || crate::derived::find(integration_id)
            .is_some_and(|derived| SEALABLE_TYPES.contains(&derived.base.integration_id))
}

/// The connection types [`policies`] knows.
pub const SEALABLE_TYPES: &[&str] = &[
    "openai_api_key",
    "gemini_api_key",
    "anthropic_api_key",
    "bedrock_api_key",
    "mistral_api_key",
    "openai_compatible",
    "telegram_bot",
    "slack_bot",
    "mailgun",
    "mcp",
    "aws_credentials",
    "s3_compatible",
    "gcs",
    "http_mtls",
    "microsoft_entra_client_credentials",
    "http_oauth2_client_credentials",
    "http_oauth2_authorization_code",
    "postgres",
    "sftp",
    "http_bearer",
    "http_basic",
    "http_api_key",
];

/// A rule that sends a secret to the one endpoint `url` names and nowhere
/// below it: a token endpoint, a revocation endpoint, a webhook's
/// registration. A prefix also matches what is under it, and a server may
/// read a path under one endpoint as another's (`/revoke/..;/token`).
///
/// A URL with no path names its host, as it does for [`rule_for`].
fn endpoint_rule_for(url: &str, inject: &Inject, allowances: &Allowances) -> Option<Rule> {
    let mut rule = rule_for(url, inject, false, allowances)?;
    // The path as the URL writes it, a closing `/` included: it is what the
    // request made to this URL has, and the match is exact.
    let whole = url::Url::parse(url).ok()?.path().to_owned();
    if let Destination::Http {
        path_prefix, path, ..
    } = &mut rule.destination
        && path_prefix.take().is_some()
    {
        *path = Some(whole);
    }
    Some(rule)
}

/// A rule that sends a secret to `base_url` and below (or anywhere on its
/// host, with `any_path`), or `None` if seal cannot express the destination or
/// this deployment does not allow it.
fn rule_for(
    base_url: &str,
    inject: &Inject,
    any_path: bool,
    allowances: &Allowances,
) -> Option<Rule> {
    let url = url::Url::parse(base_url).ok()?;
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    // A query or fragment is part of no destination. With `any_path` the URL
    // names a host only, so they are beside the point.
    if !any_path && (url.query().is_some() || url.fragment().is_some()) {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    let scheme = match url.scheme() {
        "https" => Scheme::Https,
        "http" if allowances.allows_plain_http(&host) => Scheme::Http,
        _ => return None,
    };
    let path = url.path().trim_end_matches('/');
    let mut rule = Rule::new(
        Destination::Http {
            scheme,
            host: Host::new(host.as_str()).ok()?,
            port: url.port(),
            path_prefix: (!any_path && !path.is_empty()).then(|| path.to_owned()),
            path: None,
        },
        inject.clone(),
    );
    rule.allow_plain_http = scheme == Scheme::Http;
    rule.allow_private_destination = allowances.allows_private(&host, url.port_or_known_default());
    Some(rule)
}

/// The policy of each secret parameter of a connection, by parameter name.
///
/// `None` means the connection is not sealed: its type is not one seal handles
/// yet, its parameters name no destination, or the destination is one seal
/// cannot express. Such a connection can hold no secret: one entered for it
/// is refused.
pub fn policies(
    integration_id: &str,
    params: &Value,
    allowances: &Allowances,
) -> Option<BTreeMap<String, Policy>> {
    let mut policies = BTreeMap::new();
    let api_base = allowances.api_bases.get(integration_id).map(String::as_str);
    for secret in secrets_for(integration_id, params, api_base)? {
        let policy = match &secret.usage {
            Usage::Verify(hash) => Policy {
                rules: Vec::new(),
                definitions: BTreeMap::new(),
                shared: false,
                verify: Some(Verify::Hmac { hash: *hash }),
                intake: None,
            },
            Usage::VerifyToken => Policy {
                rules: Vec::new(),
                definitions: BTreeMap::new(),
                shared: false,
                verify: Some(Verify::Equals),
                intake: None,
            },
            Usage::Postgres(target) => {
                // From its JSON form: a mode this build's seal does not have
                // makes no destination, and the connection is not sealed.
                let destination: Destination = serde_json::from_value(json!({
                    "scheme": "postgres",
                    "host": target.host,
                    "port": target.port,
                    "databases": [target.database],
                    "user": {"literal": target.user},
                    "tls": target.tls.in_policy(),
                }))
                .ok()?;
                // A session with no TLS is as plain HTTP is: for a host the
                // deployment lets be reached that way.
                if target.tls == PgProtection::Plaintext
                    && !allowances.allows_plain_http(&target.host)
                {
                    return None;
                }
                let verified = target.tls == PgProtection::Verified;
                let mut rule = Rule::new(
                    destination,
                    // To a verified server, as the connection logged in
                    // before it was sealed: with whatever the server asks
                    // for. To one that is not, seal logs in with SCRAM only,
                    // so the password is never sent.
                    Inject::PgPassword {
                        allow_md5: verified,
                        allow_cleartext_password: verified,
                        require_channel_binding: false,
                    },
                );
                // A deployment that lets its database connections reach
                // private addresses lets seal reach them too.
                rule.allow_private_destination = allowances.private_databases
                    || allowances.allows_private(&target.host, Some(target.port));
                Policy {
                    rules: vec![rule],
                    definitions: BTreeMap::new(),
                    shared: false,
                    verify: None,
                    intake: None,
                }
            }
            Usage::Ssh { target, auth, .. } => {
                let destination: Destination = serde_json::from_value(json!({
                    "scheme": "ssh",
                    "host": target.host,
                    "port": target.port,
                    "user": {"literal": target.user},
                    "host_keys": target.host_keys,
                }))
                .ok()?;
                let inject = match auth {
                    SshAuthKind::PrivateKey => Inject::SshKey {},
                    SshAuthKind::Password => Inject::SshPassword {},
                };
                let mut rule = Rule::new(destination, inject);
                rule.allow_private_destination =
                    allowances.allows_private(&target.host, Some(target.port));
                Policy {
                    rules: vec![rule],
                    definitions: BTreeMap::new(),
                    shared: false,
                    verify: None,
                    intake: None,
                }
            }
            Usage::Token(role, tokens) => {
                let mut tokens = tokens.clone();
                stand_in_endpoints(&mut tokens, integration_id, allowances);
                if let Some(api_base) = allowances.api_bases.get(integration_id) {
                    tokens.api = if let Some(declared) = crate::declared::find(integration_id) {
                        declared.oauth_api(params, Some(api_base))?
                    } else {
                        vec![(api_base.clone(), true)]
                    };
                }
                token_policy(*role, &tokens, allowances)?
            }
            Usage::AuthorizedClient(tokens, client) => {
                let mut tokens = tokens.clone();
                stand_in_endpoints(&mut tokens, integration_id, allowances);
                if let Some(api_base) = allowances.api_bases.get(integration_id) {
                    tokens.api = if let Some(declared) = crate::declared::find(integration_id) {
                        declared.oauth_api(params, Some(api_base))?
                    } else {
                        vec![(api_base.clone(), true)]
                    };
                }
                authorized_client_policy(&tokens, client, on_platform_app(params), allowances)?
            }
            Usage::ClientSecret(grant) => {
                let mut grant = grant.clone();
                grant.token_url = allowances.stood_in(integration_id, &grant.token_url);
                let declared_paths = crate::declared::find(integration_id).and_then(|declared| {
                    let cc = declared.declaration.client_credentials.as_ref()?;
                    (!cc.api_paths.is_empty()).then(|| cc.api_paths.clone())
                });
                if let Some(api_base) = allowances.api_bases.get(integration_id) {
                    if let Some(paths) = declared_paths {
                        let base = api_base.trim_end_matches('/');
                        grant.api = paths
                            .iter()
                            .map(|path| (format!("{base}{path}"), false))
                            .collect();
                    } else {
                        grant.api = vec![(api_base.clone(), true)];
                    }
                }
                client_secret_policy(&grant, allowances)?
            }
            Usage::Targets(targets) => {
                let mut rules = Vec::new();
                for target in targets {
                    let mut rule = if target.exact_path {
                        endpoint_rule_for(&target.base_url, &target.inject, allowances)?
                    } else {
                        rule_for(&target.base_url, &target.inject, false, allowances)?
                    };
                    rule.methods = target.methods.clone();
                    for field in &target.plain {
                        rule.plain.push(FieldName::new(*field).ok()?);
                    }
                    if !rules.contains(&rule) {
                        rules.push(rule);
                    }
                }
                Policy {
                    rules,
                    definitions: BTreeMap::new(),
                    shared: false,
                    verify: None,
                    intake: None,
                }
            }
            Usage::Send {
                base_url,
                inject,
                any_path,
                ..
            } => {
                let base_url = allowances.api_bases.get(integration_id).unwrap_or(base_url);
                let mut rules = vec![rule_for(base_url, inject, *any_path, allowances)?];
                // The type's other endpoints, which an agent selects by name.
                // One whose URL does not render from these parameters cannot
                // be selected either.
                if let Some(meta) = find_connection_type(integration_id) {
                    for endpoint in meta.named_endpoints {
                        let Ok(resolved) = resolve_named_endpoint(meta, endpoint.name, params)
                        else {
                            continue;
                        };
                        let rule = rule_for(&resolved.base_url, inject, *any_path, allowances)?;
                        if !rules.contains(&rule) {
                            rules.push(rule);
                        }
                    }
                }
                Policy {
                    rules,
                    definitions: BTreeMap::new(),
                    shared: false,
                    verify: None,
                    intake: None,
                }
            }
        };
        policy.validate().ok()?;
        policies.insert(secret.field.to_owned(), policy);
    }
    Some(policies)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn only(integration_id: &str, params: Value) -> (String, Value) {
        let policies = policies(integration_id, &params, &Allowances::default())
            .unwrap_or_else(|| panic!("{integration_id} is sealed"));
        assert_eq!(policies.len(), 1, "{integration_id}");
        let (field, policy) = policies.into_iter().next().unwrap();
        let json = serde_json::from_slice(&policy.canonical_json().unwrap()).unwrap();
        (field, json)
    }

    #[test]
    fn each_static_type_sends_its_secret_where_the_proxy_did() {
        let cases = [
            (
                "http_bearer",
                json!({"token": "s", "base_url": "https://api.example.com/v2/"}),
                "token",
                json!({"scheme": "https", "host": "api.example.com", "path_prefix": "/v2"}),
                json!({"header": {"name": "Authorization", "format": "Bearer {}"}}),
            ),
            (
                "http_basic",
                json!({"password": "s", "username": "ada", "base_url": "https://api.example.com:8443"}),
                "password",
                json!({"scheme": "https", "host": "api.example.com", "port": 8443}),
                json!({"basic": {"username": {"literal": "ada"}}}),
            ),
            (
                "http_api_key",
                json!({"api_key": "s", "base_url": "https://api.example.com"}),
                "api_key",
                json!({"scheme": "https", "host": "api.example.com"}),
                json!({"header": {"name": "X-API-Key", "format": "{}"}}),
            ),
            (
                "http_api_key",
                json!({"api_key": "s", "header_name": "X-Token", "base_url": "https://api.example.com"}),
                "api_key",
                json!({"scheme": "https", "host": "api.example.com"}),
                json!({"header": {"name": "X-Token", "format": "{}"}}),
            ),
            (
                "http_api_key",
                json!({
                    "api_key": "s", "header_name": "Authorization",
                    "value_format": "Device {}:project", "base_url": "https://api.example.com",
                }),
                "api_key",
                json!({"scheme": "https", "host": "api.example.com"}),
                json!({"header": {"name": "Authorization", "format": "Device {}:project"}}),
            ),
            // An empty format is the default: the key alone.
            (
                "http_api_key",
                json!({"api_key": "s", "value_format": "", "base_url": "https://api.example.com"}),
                "api_key",
                json!({"scheme": "https", "host": "api.example.com"}),
                json!({"header": {"name": "X-API-Key", "format": "{}"}}),
            ),
        ];
        for (integration_id, params, field, destination, inject) in cases {
            let (sealed_field, policy) = only(integration_id, params);
            assert_eq!(sealed_field, field, "{integration_id}");
            assert_eq!(
                policy,
                json!({"rules": [{"destination": destination, "inject": inject}]}),
                "{integration_id}"
            );
        }
    }

    #[test]
    fn an_api_key_whose_format_has_no_place_for_it_is_not_sealed() {
        let params = json!({
            "api_key": "s", "value_format": "Token", "base_url": "https://api.example.com",
        });
        assert_eq!(
            policies("http_api_key", &params, &Allowances::default()),
            None
        );
        let why = why_unsealable("http_api_key", &params, &Allowances::default());
        assert!(why.starts_with("`value_format` must contain `{}`"), "{why}");
    }

    #[test]
    fn every_listed_type_is_one_the_registry_knows() {
        for integration_id in SEALABLE_TYPES {
            assert!(
                find_connection_type(integration_id).is_some(),
                "{integration_id} is not a connection type"
            );
            assert!(is_sealable_type(integration_id));
        }
        assert!(!is_sealable_type("unknown_type"));
    }

    #[test]
    fn designated_tokens_trim_and_passwords_preserve_whitespace() {
        for (integration_id, expected) in [
            ("http_bearer", vec!["token"]),
            ("http_basic", vec![]),
            ("postgres", vec![]),
            ("http_mtls", vec![]),
        ] {
            let meta = find_connection_type(integration_id).unwrap();
            assert_eq!(trimmed_fields(meta), expected, "{integration_id}");
        }
        // A readable field is never one a caller trims: the server does.
        let readable = |integration_id: &str, name: &str| {
            find_connection_type(integration_id)
                .unwrap()
                .fields
                .iter()
                .find(|field| field.name == name)
                .unwrap()
                .trims
        };
        assert!(readable("http_oauth2_client_credentials", "client_id"));
        assert!(!readable("http_basic", "username"));
    }

    /// The secret's parameter is one the type marks secret, so that nothing
    /// readable is sealed and no secret is left out.
    #[test]
    fn the_sealed_parameter_is_the_types_only_secret() {
        let params = json!({
            "api_key": "s", "access_token": "s", "secret_key": "s", "api_token": "s",
            "token": "s", "password": "s", "username": "u",
            "base_url": "https://api.example.com", "url": "https://mcp.example.com/mcp",
            "access_key_id": "AKIA", "aws_access_key_id": "AKIA",
            "account_name": "account",
            "client_certificate_pem": "-----BEGIN CERTIFICATE-----\nAA==\n-----END CERTIFICATE-----",
            "client_id": "client", "client_secret": "s", "app_id": "app", "app_password": "s",
            "tenant_id": "tenant", "scope": "read", "subdomain": "acme",
            "token_url": "https://auth.example.com/token",
            "database_target": "postgres://app@db.example.com:5432/orders",
            "host": "sftp.example.com",
            "host_keys": ["ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl"],
            "auth_method": "private_key",
            "private_key": "s",
        });
        for integration_id in SEALABLE_TYPES {
            if !this_seal_can_seal(integration_id) {
                continue;
            }
            let mut params = params.clone();
            if *integration_id == "aws_credentials" {
                params["aws_session_token"] = json!("s");
            }
            let meta = find_connection_type(integration_id).unwrap();
            let mut secrets: Vec<&str> = meta
                .fields
                .iter()
                .filter(|field| field.is_secret)
                .map(|field| field.name)
                .collect();
            // A certificate, or a client's id, may be marked secret to keep
            // it out of the console, but it is public: seal is given it as
            // it is.
            secrets.retain(|name| {
                !["client_certificate_pem", "server_ca_pem", "client_id"].contains(name)
            });
            // An authorization's tokens are what is sealed of it; they are
            // the provider's, not fields of the type.
            if meta.oauth_config.is_some() {
                secrets = vec!["access_token", "client_secret", "refresh_token"];
            }
            // Server-managed synthetic secrets (such as a fixed Basic Auth
            // password sentinel paired with a companion username secret) are
            // sealed alongside the user's secrets rather than shown on the form.
            secrets.extend(
                synthetic_secrets(integration_id)
                    .iter()
                    .map(|(name, _, _)| *name),
            );
            secrets.sort_unstable();
            let sealed: Vec<String> = policies(integration_id, &params, &Allowances::default())
                .unwrap_or_else(|| panic!("{integration_id} is sealed"))
                .into_keys()
                .collect();
            assert_eq!(sealed, secrets, "{integration_id}");
        }
    }

    /// Whether this build's seal can do what a type's agents need. Where it
    /// cannot, the type's connections are not sealed.
    fn this_seal_can_seal(integration_id: &str) -> bool {
        match integration_id {
            "aws_credentials" => seal_takes_amz_target(),
            "s3_compatible" | "gcs" => seal_copies_from_any_bucket(),
            _ => true,
        }
    }

    /// The policy of an AWS key, if this build's seal can hold one: it must
    /// let a request name its operation, and its service.
    fn aws_policies(params: &Value) -> Option<BTreeMap<String, Policy>> {
        let policies = policies("aws_credentials", params, &Allowances::default());
        if policies.is_none() {
            let names_service = inject_from(json!({"aws_sigv4": {
                "region": "us-east-1", "service": {"field": "aws_service"},
                "access_key_id": {"literal": "probe"}, "payload": ["computed"],
            }}))
            .is_some();
            assert!(!seal_takes_amz_target() || !names_service);
        }
        policies
    }

    #[test]
    fn an_aws_key_signs_for_the_service_each_request_names() {
        let params = json!({
            "aws_access_key_id": "AKIA", "aws_secret_access_key": "s", "aws_region": "eu-west-1",
        });
        let Some(policies) = aws_policies(&params) else {
            return;
        };
        assert_eq!(policies.len(), 1);
        // One rule, for the hosts under AWS's domain: the key is never sent,
        // only a signature good for the one request.
        assert_eq!(
            canonical(&policies["aws_secret_access_key"]),
            json!({"rules": [{
                "destination": {"scheme": "https", "host": "*.amazonaws.com"},
                "inject": {"aws_sigv4": {
                    "region": "eu-west-1",
                    "service": {"field": "aws_service"},
                    "access_key_id": {"literal": "AKIA"},
                    "payload": ["caller_hash", "computed"],
                }},
                "plain": ["aws_service"],
            }]})
        );
        assert_eq!(
            request_fields("aws_credentials", &params),
            ["aws_secret_access_key"]
        );
        assert_eq!(
            injected_headers("aws_credentials", &params),
            [
                "Authorization",
                "X-Amz-Date",
                "X-Amz-Content-SHA256",
                "X-Amz-Security-Token"
            ]
        );
        assert!(signs_with_sigv4("aws_credentials", &params));
        assert!(!signs_with_sigv4(
            "http_bearer",
            &json!({"base_url": "https://a.example.com"})
        ));

        // A request says which service it is for; one that does not is for
        // the connection's own, Bedrock unless it says otherwise.
        let service =
            |params: &Value| plain_fields("aws_credentials", params)["aws_service"].clone();
        assert_eq!(service(&params), "bedrock");
        let mut named = params.clone();
        named["service"] = json!("sns");
        assert_eq!(service(&named), "sns");
        named["aws_service"] = json!("sqs");
        assert_eq!(service(&named), "sqs");
        // No other type names anything in the plain.
        assert!(
            plain_fields("http_bearer", &json!({"base_url": "https://a.example.com"})).is_empty()
        );
    }

    #[test]
    fn an_aws_session_token_goes_only_with_the_key_it_belongs_to() {
        // The names the parameters were stored under are the ones sealed, and
        // an endpoint of the connection's own is the one host signed for.
        let params = json!({
            "access_key_id": "AKIA", "secret_access_key": "s", "session_token": "t",
            "region": "us-east-1", "endpoint": "https://sqs.internal.example.com",
        });
        let Some(policies) = aws_policies(&params) else {
            return;
        };
        let key = canonical(&policies["secret_access_key"]);
        assert_eq!(
            key["rules"],
            json!([{
                "destination": {"scheme": "https", "host": "sqs.internal.example.com"},
                "inject": {"aws_sigv4": {
                    "region": "us-east-1",
                    "service": {"field": "aws_service"},
                    "access_key_id": {"literal": "AKIA"},
                    "session_token": {"field": "session_token"},
                    "payload": ["caller_hash", "computed"],
                }},
                "plain": ["aws_service"],
            }])
        );
        assert_eq!(
            canonical(&policies["session_token"])["rules"],
            json!([{
                "destination": {"scheme": "https", "host": "sqs.internal.example.com"},
                "inject": {"companion": {}},
            }])
        );
        assert_eq!(
            request_fields("aws_credentials", &params),
            ["secret_access_key", "session_token"]
        );
        // Stored sealed, the token is still part of the credential.
        let mut stored = params.clone();
        stored["session_token"] = json!({"$sealed": {}});
        assert_eq!(
            request_fields("aws_credentials", &stored),
            ["secret_access_key", "session_token"]
        );
        // No access key id, no signature.
        assert_eq!(
            super::policies(
                "aws_credentials",
                &json!({"aws_secret_access_key": "s"}),
                &Allowances::default()
            ),
            None
        );
    }

    #[test]
    fn a_storage_key_signs_for_its_endpoint_and_may_presign() {
        let params = json!({
            "access_key_id": "AKIA", "secret_access_key": "s", "region": "us-east-1",
            "endpoint": "storage.example.com",
        });
        let Some(policies) = policies("s3_compatible", &params, &Allowances::default()) else {
            assert!(!seal_copies_from_any_bucket());
            return;
        };
        let sigv4 = json!({
            "region": "us-east-1",
            "service": "s3",
            "access_key_id": {"literal": "AKIA"},
            "payload": ["caller_hash", "computed"],
            "allow_headers": ["x-amz-copy-source"],
            "allow_copy_from_any_bucket": true,
        });
        let mut presigning = sigv4.clone();
        presigning["allow_presign"] = json!({"max_expiry_s": 604_800});
        let destination = json!({"scheme": "https", "host": "storage.example.com"});
        // The rule that may presign comes first, so that it is the one a
        // presigned method matches; every other method goes by the second.
        assert_eq!(
            canonical(&policies["secret_access_key"])["rules"],
            json!([
                {
                    "destination": destination,
                    "methods": ["GET", "HEAD", "PUT", "DELETE"],
                    "inject": {"aws_sigv4": presigning},
                },
                {"destination": destination, "inject": {"aws_sigv4": sigv4}},
            ])
        );
        // AWS's own S3, when the connection names no endpoint.
        let aws = json!({"access_key_id": "AKIA", "secret_access_key": "s", "region": "eu-west-1"});
        let policies = super::policies("s3_compatible", &aws, &Allowances::default()).unwrap();
        assert_eq!(
            canonical(&policies["secret_access_key"])["rules"][0]["destination"]["host"],
            "s3.eu-west-1.amazonaws.com"
        );
    }

    #[test]
    fn a_client_certificates_key_is_sealed_with_the_certificate_it_belongs_to() {
        let certificate = "-----BEGIN CERTIFICATE-----\nAA==\n-----END CERTIFICATE-----";
        let ca = "-----BEGIN CERTIFICATE-----\nBB==\n-----END CERTIFICATE-----";
        let params = json!({
            "base_url": "https://partner.example.com/api",
            "client_certificate_pem": format!("{certificate}\n"),
            "client_private_key_pem": "key",
            "server_ca_pem": format!("\n{ca}\n"),
        });
        let (field, policy) = only("http_mtls", params.clone());
        assert_eq!(field, "client_private_key_pem");
        assert_eq!(
            policy,
            json!({"rules": [{
                "destination": {
                    "scheme": "https", "host": "partner.example.com", "path_prefix": "/api",
                },
                "inject": {"client_cert": {"cert": {"literal": certificate}, "ca": ca}},
            }]})
        );
        assert_eq!(
            request_fields("http_mtls", &params),
            ["client_private_key_pem"]
        );
        assert!(injected_headers("http_mtls", &params).is_empty());

        // No server CA: the usual roots.
        let mut public = params.clone();
        public["server_ca_pem"] = json!("");
        let (_, policy) = only("http_mtls", public);
        assert_eq!(policy["rules"][0]["inject"]["client_cert"].get("ca"), None);

        // A client certificate is never offered over plain HTTP, whatever the
        // deployment allows elsewhere.
        let mut plain = params.clone();
        plain["base_url"] = json!("http://127.0.0.1:8080");
        let allowances = Allowances {
            private_hosts: vec!["127.0.0.1:8080".to_owned()],
            plain_http_hosts: vec!["127.0.0.1".to_owned()],
            ..Allowances::default()
        };
        assert_eq!(policies("http_mtls", &plain, &allowances), None);
        // No certificate, nothing to present.
        let mut bare = params;
        bare["client_certificate_pem"] = json!("");
        assert_eq!(policies("http_mtls", &bare, &Allowances::default()), None);
    }

    /// The policy of a client-credentials connection's secret.
    fn client_secret(integration_id: &str, params: Value) -> (String, Value) {
        let policies = policies(integration_id, &params, &Allowances::default())
            .unwrap_or_else(|| panic!("{integration_id} is sealed"));
        assert_eq!(policies.len(), 1, "{integration_id}");
        let (field, policy) = policies.into_iter().next().unwrap();
        (field, canonical(&policy))
    }

    /// What a token endpoint's answer is sealed as.
    fn sealed_access_token() -> Value {
        json!({
            "format": "json",
            "fields": [{"at": "/access_token", "as": "access_token", "policy": "api"}],
        })
    }

    #[test]
    fn a_client_secret_goes_to_its_token_endpoint_and_its_tokens_to_the_api() {
        let (field, policy) = client_secret(
            "http_oauth2_client_credentials",
            json!({
                "client_id": "cid", "client_secret": "s",
                "token_url": "https://auth.example.com/oauth/token",
                "base_url": "https://api.example.com/v2",
            }),
        );
        assert_eq!(field, "client_secret");
        assert_eq!(
            policy,
            json!({
                "rules": [{
                    "destination": {
                        "scheme": "https", "host": "auth.example.com", "path": "/oauth/token",
                    },
                    "inject": {"form_field": {"name": "client_secret"}},
                    "seal_response": sealed_access_token(),
                }],
                "definitions": {"api": {"rules": [{
                    "destination": {
                        "scheme": "https", "host": "api.example.com", "path_prefix": "/v2",
                    },
                    "inject": {"header": {"name": "Authorization", "format": "Bearer {}"}},
                }]}},
            })
        );
        // A request presents the token, never the secret.
        let params = json!({"client_secret": {"$sealed": {}}});
        assert_eq!(
            request_fields("http_oauth2_client_credentials", &params),
            ["access_token"]
        );
    }

    #[test]
    fn each_client_credentials_type_sends_its_secret_as_it_always_did() {
        // In an `Authorization: Basic` header, with the client's id.
        let (_, generic) = client_secret(
            "http_oauth2_client_credentials",
            json!({
                "client_id": "cid", "client_secret": "s", "token_auth": "basic",
                "token_url": "https://auth.example.com/token",
                "base_url": "https://api.example.com",
            }),
        );
        assert_eq!(
            generic["rules"][0]["inject"],
            json!({"basic": {"username": {"literal": "cid"}}})
        );

        // In a JSON body, and the token in the provider's own header, to
        // the type's API paths only.
        crate::conformance::examples::register();
        let m2m = crate::conformance::examples::M2M;
        let params = json!({"client_id": "cid", "client_secret": "s"});
        let (_, json_body) = client_secret(m2m, params.clone());
        assert_eq!(
            json_body["rules"][0],
            json!({
                "destination": {
                    "scheme": "https", "host": "auth.m2m.example.com", "path": "/oauth/token",
                },
                "inject": {"json_field": {"pointer": "/client_secret"}},
                "seal_response": sealed_access_token(),
            })
        );
        let header = json!({"header": {"name": "X-Example-Token", "format": "{}"}});
        assert_eq!(
            json_body["definitions"]["api"]["rules"],
            json!([
                {
                    "destination": {
                        "scheme": "https", "host": "api.m2m.example.com", "path_prefix": "/v1/orders",
                    },
                    "inject": header,
                },
                {
                    "destination": {
                        "scheme": "https", "host": "api.m2m.example.com", "path_prefix": "/v1/items",
                    },
                    "inject": header,
                },
            ])
        );
        assert_eq!(injected_headers(m2m, &params), ["X-Example-Token"]);

        // In a form body, to the tenant's own Entra authority.
        let (_, entra) = client_secret(
            "microsoft_entra_client_credentials",
            json!({
                "tenant_id": "tenant-1", "client_id": "cid", "client_secret": "s",
                "scope": "https://graph.microsoft.com/.default",
                "base_url": "https://graph.microsoft.com",
            }),
        );
        assert_eq!(
            entra["rules"][0]["destination"],
            json!({
                "scheme": "https", "host": "login.microsoftonline.com",
                "path": "/tenant-1/oauth2/v2.0/token",
            })
        );
        assert_eq!(
            entra["rules"][0]["inject"],
            json!({"form_field": {"name": "client_secret"}})
        );
    }

    #[test]
    fn an_authorizations_tokens_go_to_the_api_and_back_for_the_next_pair() {
        crate::conformance::examples::register();
        let books = crate::conformance::examples::BOOKS;
        let params = json!({"client_id": "cid", "client_secret": "s", "realm_id": "123"});
        let policies = policies(books, &params, &Allowances::default()).unwrap();
        assert_eq!(
            policies.keys().collect::<Vec<_>>(),
            ["access_token", "client_secret", "refresh_token"]
        );
        let bearer = json!({"header": {"name": "Authorization", "format": "Bearer {}"}});
        let revoke = json!({
            "destination": {
                "scheme": "https", "host": "auth.example.com",
                "path": "/oauth2/revoke",
            },
            "inject": {"json_field": {"pointer": "/token"}},
        });
        // The API's host (the company is the proxy's to hold a request to),
        // the type's other endpoint, and revocation.
        let to_api = json!([
            {
                "destination": {"scheme": "https", "host": "books.example.com"},
                "inject": bearer,
            },
            {
                "destination": {
                    "scheme": "https", "host": "graph.example.com", "path_prefix": "/graphql",
                },
                "inject": bearer,
            },
            revoke,
        ]);
        let to_token_endpoint = json!([
            {
                "destination": {
                    "scheme": "https", "host": "auth.example.com",
                    "path": "/oauth2/token",
                },
                "inject": {"form_field": {"name": "refresh_token"}},
                "seal_response": {"format": "json", "fields": [
                    {
                        "at": "/access_token", "as": "access_token", "policy": "api",
                        "expose_claims": ["authentication_event_id"],
                    },
                    {"at": "/refresh_token", "as": "refresh_token", "policy": "refresh"},
                ]},
            },
            revoke,
        ]);
        let definitions = json!({
            "api": {"rules": to_api},
            "refresh": {"rules": to_token_endpoint},
        });
        assert_eq!(
            canonical(&policies["access_token"]),
            json!({"rules": to_api, "definitions": definitions})
        );
        assert_eq!(
            canonical(&policies["refresh_token"]),
            json!({"rules": to_token_endpoint, "definitions": definitions})
        );
        // What seal gives a refreshed token is the policy its marker names.
        let refresh = &policies["refresh_token"];
        for (field, definition) in [("access_token", "api"), ("refresh_token", "refresh")] {
            assert_eq!(
                refresh
                    .for_response_field(&PolicyName::new(definition).unwrap())
                    .unwrap(),
                policies[field],
                "{field}"
            );
        }
        // The client's secret goes to the token endpoint, where what comes
        // back is sealed as the tokens' own policies say, and to revocation:
        // the type has the client say who it is with HTTP Basic at both.
        let basic = json!({"basic": {"username": {"literal": "cid"}}});
        assert_eq!(
            canonical(&policies["client_secret"]),
            json!({
                "rules": [
                    {
                        "destination": to_token_endpoint[0]["destination"],
                        "inject": basic,
                        "seal_response": to_token_endpoint[0]["seal_response"],
                    },
                    {"destination": revoke["destination"], "inject": basic},
                ],
                "definitions": definitions,
            })
        );
        assert!(client_secret_revokes(
            books,
            &json!({"client_id": "cid", "client_secret": {"$sealed": {}}})
        ));
        // A connection on a platform OAuth app holds no client secret.
        let on_app = json!({"oauth_app": "books", "client_id": "cid", "client_secret": "s"});
        assert_eq!(
            super::policies(books, &on_app, &Allowances::default())
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            ["access_token", "refresh_token"]
        );
        // The app's secret is the platform's: shared, for a tenant's own
        // grants only, and for the API in either environment, as are the
        // tokens it gets.
        let shared =
            canonical(&shared_client_policy(books, &on_app, &Allowances::default()).unwrap());
        assert_eq!(shared["shared"], true);
        assert_eq!(
            shared["rules"][0]["require_form"],
            json!({"grant_type": ["authorization_code", "refresh_token"]})
        );
        assert!(shared["rules"][1].get("require_form").is_none());
        let api_hosts = |policy: &Value| -> Vec<String> {
            policy["definitions"]["api"]["rules"]
                .as_array()
                .unwrap()
                .iter()
                .map(|rule| rule["destination"]["host"].as_str().unwrap().to_owned())
                .collect()
        };
        let hosts = api_hosts(&shared);
        assert!(hosts.contains(&"books.example.com".to_owned()), "{hosts:?}");
        assert!(
            hosts.contains(&"sandbox-books.example.com".to_owned()),
            "{hosts:?}"
        );
        let mut in_sandbox = on_app.clone();
        in_sandbox["environment"] = json!("sandbox");
        assert_eq!(
            canonical(&shared_client_policy(books, &in_sandbox, &Allowances::default()).unwrap()),
            shared
        );
        let of_app = super::policies(books, &on_app, &Allowances::default()).unwrap();
        assert_eq!(
            canonical(&of_app["access_token"])["definitions"],
            shared["definitions"]
        );
        // A tenant's own client is never shared.
        assert!(
            canonical(&policies["client_secret"])
                .get("shared")
                .is_none()
        );
        assert!(
            shared_client_policy(books, &json!({"client_id": "cid"}), &Allowances::default())
                .is_none()
        );
        // A request presents the access token only.
        assert_eq!(request_fields(books, &params), ["access_token"]);
        assert_eq!(injected_headers(books, &params), ["Authorization"]);
        // The company does not change what the tokens are sealed for.
        let other = json!({"client_id": "cid", "client_secret": "s", "realm_id": "456"});
        assert_eq!(
            super::policies(books, &other, &Allowances::default()).unwrap(),
            policies
        );
    }

    #[test]
    fn a_database_password_is_sealed_apart_from_where_it_logs_in() {
        let entered = json!({
            "database_url": "postgresql://app%40acme:p%40ss%2Fword@DB.example.com/orders?sslmode=verify-full",
        });
        // Nothing is sealed of a URL as it is entered: it is split first.
        assert_eq!(policies("postgres", &entered, &Allowances::default()), None);
        let prepared = prepared("postgres", &entered);
        assert_eq!(
            prepared,
            json!({
                "database_url": "p@ss/word",
                "database_target": "postgres://app%40acme@db.example.com:5432/orders",
            })
        );
        assert_eq!(
            postgres_target(&prepared),
            Some(PgTarget {
                host: "db.example.com".into(),
                port: 5432,
                database: "orders".into(),
                user: "app@acme".into(),
                tls: PgProtection::Verified,
            })
        );
        let (field, policy) = only("postgres", prepared.clone());
        assert_eq!(field, "database_url");
        assert_eq!(
            policy,
            json!({"rules": [{
                "destination": {
                    "scheme": "postgres", "host": "db.example.com", "port": 5432,
                    "databases": ["orders"], "user": {"literal": "app@acme"},
                },
                "inject": {"pg_password": {
                    "allow_md5": true, "allow_cleartext_password": true,
                }},
            }]})
        );
        assert_eq!(request_fields("postgres", &prepared), ["database_url"]);

        // Sealed, the password's marker and its target stay as they are.
        let stored = json!({
            "database_url": {"$sealed": {}},
            "database_target": "postgres://app@db.example.com:6432/orders",
        });
        assert_eq!(super::prepared("postgres", &stored), stored);
        // A URL entered anew replaces both.
        let mut again = stored.clone();
        again["database_url"] = json!("postgres://app:pw@other.example.com/db?sslmode=verify-full");
        assert_eq!(
            super::prepared("postgres", &again)["database_target"],
            "postgres://app@other.example.com:5432/db"
        );
        // Only a Postgres connection is split.
        assert_eq!(super::prepared("http_bearer", &entered), entered);
    }

    /// A URL that does not ask for a verified server is sealed for what it
    /// does ask: seal is held to the URL's own mode, and to no less.
    #[test]
    fn a_database_url_is_sealed_for_the_protection_it_asks_for() {
        // A session with no TLS is for a host the deployment lets be reached
        // in the clear, as plain HTTP is.
        let in_the_clear = Allowances {
            plain_http_hosts: vec!["db.example.com".to_owned()],
            ..Allowances::default()
        };
        for (url, target, tls, allowances) in [
            (
                "postgres://app:pw@db.example.com/orders?sslmode=require",
                "postgres://app@db.example.com:5432/orders?sslmode=require",
                "unverified",
                Allowances::default(),
            ),
            (
                "postgres://app:pw@db.example.com/orders?sslmode=disable",
                "postgres://app@db.example.com:5432/orders?sslmode=disable",
                "plaintext",
                in_the_clear.clone(),
            ),
        ] {
            let prepared = prepared("postgres", &json!({"database_url": url}));
            assert_eq!(
                prepared,
                json!({"database_url": "pw", "database_target": target}),
                "{url}"
            );
            assert_eq!(
                postgres_target(&prepared).unwrap().tls.in_policy(),
                tls,
                "{url}"
            );
            // seal before it had these modes names no such destination, and
            // the connection is then not sealed.
            let Some(policies) = policies("postgres", &prepared, &allowances) else {
                assert!(!seal_logs_in_unverified(), "{url}");
                continue;
            };
            let policy = canonical(&policies["database_url"]);
            assert_eq!(policy["rules"][0]["destination"]["tls"], tls, "{url}");
            // Not to a verified server: SCRAM only, so the password is never
            // sent.
            assert_eq!(
                policy["rules"][0]["inject"],
                json!({"pg_password": {}}),
                "{url}"
            );
        }
        // Without that allowance, a URL with no TLS is not sealed.
        let disabled = prepared(
            "postgres",
            &json!({"database_url": "postgres://app:pw@db.example.com/orders?sslmode=disable"}),
        );
        assert_eq!(
            policies("postgres", &disabled, &Allowances::default()),
            None
        );

        // Where the deployment lets database connections reach private
        // addresses, seal may too.
        let internal = prepared(
            "postgres",
            &json!({"database_url": "postgres://app:pw@db.example.com/orders?sslmode=verify-full"}),
        );
        let allowed = Allowances {
            private_databases: true,
            ..Allowances::default()
        };
        let reaches_private = |allowances: &Allowances| {
            policies("postgres", &internal, allowances).unwrap()["database_url"].rules[0]
                .allow_private_destination
        };
        assert!(reaches_private(&allowed));
        assert!(!reaches_private(&Allowances::default()));
    }

    #[test]
    fn a_database_url_seal_could_not_log_in_for_is_left_whole() {
        for url in [
            // Modes seal has none for: TLS only if the server happens to
            // offer it, or the CA checked and not the name.
            "postgres://app:pw@db.example.com/orders",
            "postgres://app:pw@db.example.com/orders?sslmode=prefer",
            "postgres://app:pw@db.example.com/orders?sslmode=allow",
            "postgres://app:pw@db.example.com/orders?sslmode=verify-ca",
            "postgres://app:pw@db.example.com/orders?sslmode=nonsense",
            // seal, not the URL, decides how the session is opened.
            "postgres://app:pw@db.example.com/orders?sslmode=verify-full&sslrootcert=/ca.pem",
            "postgres://app:pw@db.example.com/orders?sslmode=verify-full&host=/tmp",
            // Nothing to log in with, as, or to.
            "postgres://app@db.example.com/orders?sslmode=verify-full",
            "postgres://:pw@db.example.com/orders?sslmode=verify-full",
            "postgres://app:pw@db.example.com/?sslmode=verify-full",
            "postgres://app:pw@db.example.com/a/b?sslmode=verify-full",
            "mysql://app:pw@db.example.com/orders?sslmode=verify-full",
            "not a url",
        ] {
            // A target left from an earlier, sealed URL goes with it.
            let entered = json!({
                "database_url": url,
                "database_target": "postgres://old@db.example.com:5432/old",
            });
            assert_eq!(
                prepared("postgres", &entered),
                json!({"database_url": url}),
                "{url}"
            );
        }
    }

    #[test]
    fn a_client_secret_with_nowhere_to_go_is_not_sealed() {
        // No token endpoint, or no API.
        for params in [
            json!({"client_id": "cid", "client_secret": "s", "base_url": "https://api.example.com"}),
            json!({"client_id": "cid", "client_secret": "s", "token_url": "https://auth.example.com/token"}),
            json!({"client_id": "cid", "client_secret": "s",
                "token_url": "https://auth.example.com/token?tenant=1",
                "base_url": "https://api.example.com"}),
        ] {
            assert_eq!(
                policies(
                    "http_oauth2_client_credentials",
                    &params,
                    &Allowances::default()
                ),
                None,
                "{params}"
            );
        }
    }

    #[test]
    fn a_declared_storage_account_key_signs_for_the_accounts_blob_endpoint() {
        crate::sealed::testing::register_blob_storage("policy_blobs");
        let params = json!({"account_name": "acme", "account_key": "a2V5"});
        let policies = policies("policy_blobs", &params, &Allowances::default()).unwrap();
        let destination = json!({"scheme": "https", "host": "acme.blob.core.windows.net"});
        assert_eq!(
            canonical(&policies["account_key"])["rules"],
            json!([
                {
                    "destination": destination,
                    "methods": ["GET", "HEAD", "PUT", "DELETE"],
                    "inject": {"azure_shared_key": {
                        "account": {"literal": "acme"},
                        "service": "blob",
                        "allow_presign": {"max_expiry_s": 604_800},
                    }},
                },
                {
                    "destination": destination,
                    "inject": {"azure_shared_key": {
                        "account": {"literal": "acme"},
                        "service": "blob",
                    }},
                },
            ])
        );
        assert_eq!(request_fields("policy_blobs", &params), ["account_key"]);
        assert_eq!(
            injected_headers("policy_blobs", &params),
            ["Authorization", "x-ms-date", "Date"]
        );
        assert_eq!(
            presigning("policy_blobs", &params),
            Some(Presigning::AzureSharedKey)
        );
        // An endpoint addressed by path holds the key to the account's path.
        let emulator = json!({
            "account_name": "devstore", "account_key": "a2V5",
            "endpoint": "https://emulator.example.com/devstore",
        });
        let policies = super::policies("policy_blobs", &emulator, &Allowances::default());
        assert_eq!(
            canonical(&policies.unwrap()["account_key"])["rules"][1]["destination"],
            json!({"scheme": "https", "host": "emulator.example.com", "path_prefix": "/devstore"})
        );
        // No account, no destination.
        assert_eq!(
            super::policies("policy_blobs", &json!({}), &Allowances::default()),
            None
        );
    }

    #[test]
    fn a_stand_in_answers_for_every_host_of_its_provider() {
        let allowances = Allowances {
            api_bases: BTreeMap::from([(
                "example_oauth".to_owned(),
                "http://127.0.0.1:9999/api".to_owned(),
            )]),
            ..Default::default()
        };
        assert_eq!(
            allowances.stood_in(
                "example_oauth",
                "https://identity.example.com/connect/token"
            ),
            "http://127.0.0.1:9999/connect/token"
        );
        assert_eq!(
            allowances.stood_in("example_oauth", "https://api.example.com/v1/me?x=1"),
            "http://127.0.0.1:9999/v1/me?x=1"
        );
        assert_eq!(
            allowances.stood_in("other_oauth", "https://identity.example.com/connect/token"),
            "https://identity.example.com/connect/token"
        );
    }

    fn canonical(policy: &Policy) -> Value {
        serde_json::from_slice(&policy.canonical_json().unwrap()).unwrap()
    }

    #[test]
    fn the_ai_providers_send_their_key_to_the_providers_api() {
        let (field, policy) = only("openai_api_key", json!({"api_key": "s"}));
        assert_eq!(field, "api_key");
        assert_eq!(
            policy,
            json!({"rules": [{
                "destination": {"scheme": "https", "host": "api.openai.com"},
                "inject": {"header": {"name": "Authorization", "format": "Bearer {}"}},
            }]})
        );
        // A gateway's base URL names the host; `/v1` is the request's.
        let (_, policy) = only(
            "openai_api_key",
            json!({"api_key": "s", "base_url": "https://llm.example.com/v1/"}),
        );
        assert_eq!(
            policy["rules"][0]["destination"],
            json!({"scheme": "https", "host": "llm.example.com"})
        );

        let (field, policy) = only("gemini_api_key", json!({"api_key": "s"}));
        assert_eq!(field, "api_key");
        assert_eq!(
            policy["rules"][0],
            json!({
                "destination": {
                    "scheme": "https",
                    "host": "generativelanguage.googleapis.com",
                    "path_prefix": "/v1beta",
                },
                "inject": {"header": {"name": "x-goog-api-key", "format": "{}"}},
            })
        );

        let (_, policy) = only("mistral_api_key", json!({"api_key": "s"}));
        assert_eq!(
            policy["rules"][0],
            json!({
                "destination": {"scheme": "https", "host": "api.mistral.ai"},
                "inject": {"header": {"name": "Authorization", "format": "Bearer {}"}},
            })
        );

        let (_, policy) = only(
            "openai_compatible",
            json!({"api_key": "s", "base_url": "https://openrouter.ai/api/v1"}),
        );
        assert_eq!(
            policy["rules"][0]["destination"],
            json!({"scheme": "https", "host": "openrouter.ai", "path_prefix": "/api"})
        );

        let (field, policy) = only(
            "bedrock_api_key",
            json!({"api_key": "s", "region": "eu-central-1"}),
        );
        assert_eq!(field, "api_key");
        assert_eq!(
            policy["rules"][0],
            json!({
                "destination": {"scheme": "https", "host": "bedrock-runtime.eu-central-1.amazonaws.com"},
                "inject": {"header": {"name": "Authorization", "format": "Bearer {}"}},
            })
        );

        let (field, policy) = only("anthropic_api_key", json!({"api_key": "s"}));
        assert_eq!(field, "api_key");
        assert_eq!(
            policy["rules"][0],
            json!({
                "destination": {"scheme": "https", "host": "api.anthropic.com"},
                "inject": {"header": {"name": "x-api-key", "format": "{}"}},
            })
        );
    }

    #[test]
    fn a_channels_token_is_sent_and_its_signing_secret_only_verifies() {
        let slack = policies("slack_bot", &json!({}), &Allowances::default()).unwrap();
        let bearer = json!({"header": {"name": "Authorization", "format": "Bearer {}"}});
        // The API, and the host files shared in a channel are fetched from.
        assert_eq!(
            canonical(&slack["bot_token"]),
            json!({"rules": [
                {
                    "destination": {"scheme": "https", "host": "slack.com"},
                    "inject": bearer,
                },
                {
                    "destination": {
                        "scheme": "https",
                        "host": "files.slack.com",
                        "path_prefix": "/files-pri",
                    },
                    "inject": bearer,
                },
            ]})
        );
        assert_eq!(
            canonical(&slack["signing_secret"]),
            json!({"verify": {"hmac": {"hash": "sha256"}}})
        );
        assert_eq!(request_fields("slack_bot", &json!({})), ["bot_token"]);
        assert_eq!(injected_headers("slack_bot", &json!({})), ["Authorization"]);

        let params = json!({"domain": "mg.example.com", "region": "eu"});
        let mailgun = policies("mailgun", &params, &Allowances::default()).unwrap();
        let api_key = canonical(&mailgun["api_key"]);
        let rules = api_key["rules"].as_array().unwrap();
        assert_eq!(
            rules[0],
            json!({
                "destination": {"scheme": "https", "host": "api.eu.mailgun.net"},
                "inject": {"basic": {"username": {"literal": "api"}}},
            })
        );
        // Stored messages are fetched from the regional storage hosts, each
        // for this connection's domain only.
        assert!(rules.len() > 1 && rules.len() <= 16, "{}", rules.len());
        for rule in &rules[1..] {
            assert_eq!(
                rule["destination"]["path_prefix"],
                "/v3/domains/mg.example.com/messages"
            );
            assert_eq!(rule["inject"], rules[0]["inject"]);
        }
        assert_eq!(
            canonical(&mailgun["webhook_signing_key"]),
            json!({"verify": {"hmac": {"hash": "sha256"}}})
        );
        assert_eq!(request_fields("mailgun", &params), ["api_key"]);
        // The US region is the default.
        let us = policies(
            "mailgun",
            &json!({"domain": "d.example.com"}),
            &Allowances::default(),
        );
        assert_eq!(
            canonical(&us.unwrap()["api_key"])["rules"][0]["destination"]["host"],
            "api.mailgun.net"
        );
    }

    #[test]
    fn a_telegram_token_goes_in_the_path_of_the_bot_api() {
        let sealed = policies(
            "telegram_bot",
            &json!({"bot_token": "1:a"}),
            &Allowances::default(),
        )
        .unwrap();
        assert_eq!(
            sealed.keys().collect::<Vec<_>>(),
            ["bot_token", "webhook_secret"]
        );
        assert_eq!(
            canonical(&sealed["bot_token"]),
            json!({"rules": [{
                "destination": {"scheme": "https", "host": "api.telegram.org"},
                "inject": {"path": {"prefix": "/bot{}"}},
            }]})
        );
        // The webhook's secret token is only checked: no request presents it.
        assert_eq!(request_fields("telegram_bot", &json!({})), ["bot_token"]);
        assert_eq!(
            canonical(
                &policies("telegram_bot", &json!({}), &Allowances::default()).unwrap()["webhook_secret"]
            ),
            json!({"verify": "equals"})
        );
        assert_eq!(
            canonical(
                &telegram_webhook_secret_policy(
                    Some("https://runtime.example.com/hook"),
                    &Allowances::default()
                )
                .unwrap()
            ),
            json!({
                "rules": [{
                    "destination": {
                        "scheme": "https", "host": "api.telegram.org",
                        "path": "/setWebhook",
                    },
                    "methods": ["POST"],
                    "inject": {"form_field": {"name": "secret_token"}},
                    "require_form": {"url": ["https://runtime.example.com/hook"]},
                    "allow_injected_path": "/bot{}",
                }],
                "verify": "equals",
            })
        );
        // No header is seal's to set.
        assert!(injected_headers("telegram_bot", &json!({})).is_empty());
    }

    #[test]
    fn a_types_api_can_be_stood_in_for() {
        let allowances = Allowances {
            private_hosts: vec!["127.0.0.1:4000".to_owned()],
            plain_http_hosts: vec!["127.0.0.1".to_owned()],
            api_bases: BTreeMap::from([(
                "telegram_bot".to_owned(),
                "http://127.0.0.1:4000".to_owned(),
            )]),
            ..Default::default()
        };
        let policy = policies("telegram_bot", &json!({}), &allowances).unwrap();
        assert_eq!(
            canonical(&policy["bot_token"])["rules"][0]["destination"],
            json!({"scheme": "http", "host": "127.0.0.1", "port": 4000})
        );
        // Only that type's.
        let slack = policies("slack_bot", &json!({}), &allowances).unwrap();
        assert_eq!(
            canonical(&slack["bot_token"])["rules"][0]["destination"]["host"],
            "slack.com"
        );
    }

    #[test]
    fn an_mcp_server_gets_the_secret_its_auth_mode_names() {
        let url = "https://mcp.example.com/servers/a/mcp?session=1";
        let host = json!({"scheme": "https", "host": "mcp.example.com"});

        let params = json!({"url": url, "auth_mode": "bearer"});
        let bearer = policies("mcp", &params, &Allowances::default()).unwrap();
        // Anywhere on the server's host: the proxy does not hold MCP requests
        // to the URL's path either.
        assert_eq!(
            canonical(&bearer["bearer_token"]),
            json!({"rules": [{
                "destination": host,
                "inject": {"header": {"name": "Authorization", "format": "Bearer {}"}},
            }]})
        );
        assert_eq!(request_fields("mcp", &params), ["bearer_token"]);
        assert_eq!(injected_headers("mcp", &params), ["Authorization"]);

        let params = json!({"url": url, "auth_mode": "api_key", "api_key_header": "X-Mcp-Key"});
        let api_key = policies("mcp", &params, &Allowances::default()).unwrap();
        assert_eq!(
            canonical(&api_key["api_key_value"])["rules"][0]["inject"],
            json!({"header": {"name": "X-Mcp-Key", "format": "{}"}})
        );
        assert_eq!(request_fields("mcp", &params), ["api_key_value"]);
        assert_eq!(injected_headers("mcp", &params), ["X-Mcp-Key"]);
        // The secret of the other mode has a policy too, so that it is never
        // stored unsealed; it is just not presented.
        assert!(api_key.contains_key("bearer_token"));

        // No auth: nothing is presented.
        let params = json!({"url": url});
        assert!(policies("mcp", &params, &Allowances::default()).is_some());
        assert!(request_fields("mcp", &params).is_empty());
        assert!(injected_headers("mcp", &params).is_empty());
    }

    #[test]
    fn an_mcp_connection_whose_own_header_replaces_the_credential_is_not_sealed() {
        let params = json!({
            "url": "https://mcp.example.com/mcp",
            "auth_mode": "bearer",
            "extra_headers": {"authorization": "Custom scheme"},
        });
        assert_eq!(policies("mcp", &params, &Allowances::default()), None);
        // A header that is not the credential's does not matter.
        let params = json!({
            "url": "https://mcp.example.com/mcp",
            "auth_mode": "bearer",
            "extra_headers": {"X-Team": "a"},
        });
        assert!(policies("mcp", &params, &Allowances::default()).is_some());
        // Nor does one for a mode that is not in use.
        let params = json!({
            "url": "https://mcp.example.com/mcp",
            "auth_mode": "api_key",
            "extra_headers": {"Authorization": "Custom scheme"},
        });
        assert!(policies("mcp", &params, &Allowances::default()).is_some());
    }

    #[test]
    fn a_type_seal_does_not_handle_yet_is_not_sealed() {
        for integration_id in ["unknown_type", "nope"] {
            let params = json!({"api_key": "s", "base_url": "https://api.example.com"});
            assert_eq!(
                policies(integration_id, &params, &Allowances::default()),
                None,
                "{integration_id}"
            );
        }
    }

    #[test]
    fn a_destination_seal_cannot_express_is_not_sealed() {
        for base_url in [
            "",
            "not a url",
            "ftp://api.example.com",
            "http://api.example.com",
            "https://user:pw@api.example.com",
            "https://api.example.com/?tenant=1",
            "https://api.example.com/a/../b#frag",
        ] {
            let params = json!({"token": "s", "base_url": base_url});
            assert_eq!(
                policies("http_bearer", &params, &Allowances::default()),
                None,
                "{base_url}"
            );
        }
        // Parameters that name no destination.
        assert_eq!(
            policies(
                "http_bearer",
                &json!({"token": "s"}),
                &Allowances::default()
            ),
            None
        );
        assert_eq!(
            policies(
                "http_basic",
                &json!({"password": "s", "username": "a:b", "base_url": "https://api.example.com"}),
                &Allowances::default()
            ),
            None
        );
    }

    /// A rule for one endpoint names its whole path, as its URL writes it,
    /// and so matches nothing below it; a rule for an API is a prefix.
    #[test]
    fn a_rule_for_one_endpoint_names_its_whole_path() {
        let allowances = Allowances::default();
        let inject = header("authorization", "Bearer {}");
        let path_of = |rule: Rule| match rule.destination {
            Destination::Http {
                path, path_prefix, ..
            } => (path, path_prefix),
            other => panic!("{other:?}"),
        };
        let exact = |path: &str| (Some(path.to_owned()), None);
        assert_eq!(
            path_of(
                endpoint_rule_for("https://auth.example.com/oauth/token", &inject, &allowances)
                    .unwrap()
            ),
            exact("/oauth/token")
        );
        // A closing slash is part of the path a request to this URL has.
        assert_eq!(
            path_of(
                endpoint_rule_for(
                    "https://auth.example.com/oauth/token/",
                    &inject,
                    &allowances
                )
                .unwrap()
            ),
            exact("/oauth/token/")
        );
        // A URL with no path names its host, as it did.
        assert_eq!(
            path_of(endpoint_rule_for("https://auth.example.com", &inject, &allowances).unwrap()),
            (None, None)
        );
        assert_eq!(
            path_of(rule_for("https://api.example.com/v2/", &inject, false, &allowances).unwrap()),
            (None, Some("/v2".to_owned()))
        );
        // It is still refused what any rule is.
        assert!(
            endpoint_rule_for(
                "https://auth.example.com/token?tenant=1",
                &inject,
                &allowances
            )
            .is_none()
        );
        assert!(endpoint_rule_for("http://auth.example.com/token", &inject, &allowances).is_none());
    }

    /// The internal ranges a rule may reach are the ones the deployment
    /// lists and the private hosts it named by address, each as that one
    /// address. A host named by name, and a private database, open nothing
    /// by themselves.
    #[test]
    fn a_private_destination_is_reached_only_in_the_ranges_the_deployment_names() {
        let named = |hosts: &[&str], ranges: &[&str], databases: bool| {
            Allowances {
                private_hosts: hosts.iter().map(|host| (*host).to_owned()).collect(),
                private_ranges: ranges.iter().map(|range| (*range).to_owned()).collect(),
                private_databases: databases,
                ..Allowances::default()
            }
            .private_rule_ranges()
        };
        assert_eq!(named(&[], &[], false), Ok(vec![]));
        assert_eq!(
            named(&["db.internal", "db.internal:5432"], &[], true),
            Ok(vec![])
        );
        assert_eq!(
            named(
                &["127.0.0.1:8080", "10.1.2.3", "[fd00::1]:443", "localhost:9"],
                &[],
                false
            ),
            Ok(vec![
                "10.1.2.3/32".to_owned(),
                "127.0.0.1/32".to_owned(),
                "::1/128".to_owned(),
                "fd00::1/128".to_owned(),
            ])
        );
        assert_eq!(
            named(&["db.internal"], &["10.20.0.0/16", "fd00::/8"], true),
            Ok(vec!["10.20.0.0/16".to_owned(), "fd00::/8".to_owned()])
        );
        for range in [
            "10.0.0.0",
            "10.0.0.0/33",
            "db.internal/8",
            "fd00::/129",
            "/8",
        ] {
            assert!(named(&[], &[range], false).is_err(), "{range}");
        }
    }

    #[test]
    fn plain_http_and_private_hosts_need_the_deployments_allowance() {
        let params = json!({"token": "s", "base_url": "http://127.0.0.1:8080/api"});
        assert_eq!(
            policies("http_bearer", &params, &Allowances::default()),
            None
        );

        let allowances = Allowances {
            private_hosts: vec!["127.0.0.1:8080".to_owned()],
            plain_http_hosts: vec!["127.0.0.1".to_owned()],
            ..Allowances::default()
        };
        let policy = policies("http_bearer", &params, &allowances).unwrap()["token"].clone();
        let rule = &policy.rules[0];
        assert!(rule.allow_plain_http && rule.allow_private_destination);

        // Allowed for one port only.
        let other = json!({"token": "s", "base_url": "http://127.0.0.1:9090/api"});
        let policy = policies("http_bearer", &other, &allowances).unwrap()["token"].clone();
        assert!(!policy.rules[0].allow_private_destination);

        // A public HTTPS host gets neither.
        let public = json!({"token": "s", "base_url": "https://api.example.com"});
        let policy = policies("http_bearer", &public, &allowances).unwrap()["token"].clone();
        assert!(!policy.rules[0].allow_plain_http && !policy.rules[0].allow_private_destination);
    }

    #[test]
    fn the_header_seal_sets_is_named_for_the_proxy_to_drop() {
        let cases = [
            (
                "http_bearer",
                json!({"base_url": "https://a.example.com"}),
                "Authorization",
            ),
            (
                "http_basic",
                json!({"base_url": "https://a.example.com", "username": "u"}),
                "Authorization",
            ),
            (
                "http_api_key",
                json!({"base_url": "https://a.example.com", "header_name": "X-Token"}),
                "X-Token",
            ),
        ];
        for (integration_id, params, header) in cases {
            assert_eq!(
                injected_headers(integration_id, &params),
                [header],
                "{integration_id}"
            );
        }
        assert!(injected_headers("nope", &json!({})).is_empty());
    }

    #[test]
    fn a_declared_api_key_goes_as_basic_with_its_synthetic_password_to_allowed_requests_only() {
        crate::conformance::examples::register();
        let helpdesk = crate::conformance::examples::HELPDESK;
        assert_eq!(
            synthetic_secrets(helpdesk),
            [("basic_password", "api_key", "X")]
        );
        assert!(is_synthetic_secret(helpdesk, "basic_password"));
        assert!(!is_synthetic_secret(helpdesk, "api_key"));
        let params = json!({"subdomain": "Acme", "api_key": "s", "basic_password": "X"});
        let policies = policies(helpdesk, &params, &Allowances::default()).unwrap();
        assert_eq!(
            policies.keys().collect::<Vec<_>>(),
            ["api_key", "basic_password"]
        );
        let password = canonical(&policies["basic_password"]);
        assert_eq!(
            password["rules"][0],
            json!({
                "destination": {
                    "scheme": "https", "host": "acme.helpdesk.example.com",
                    "path_prefix": "/api/v2/tickets",
                },
                "inject": {"basic": {"username": {"field": "api_key"}}},
                "methods": ["GET", "POST", "PUT", "DELETE"],
            })
        );
        assert_eq!(
            password["rules"][1]["destination"],
            json!({
                "scheme": "https", "host": "acme.helpdesk.example.com",
                "path": "/api/v2/agents/me",
            })
        );
        assert_eq!(
            canonical(&policies["api_key"])["rules"][0]["inject"],
            json!({"companion": {}})
        );
        // What seal's rules cannot say, the request check does: a method or
        // a path shape the type does not allow is refused before seal.
        let base = "https://acme.helpdesk.example.com";
        let check = |method: &str, path: &str| {
            check_request(helpdesk, method, &format!("{base}{path}"), path)
        };
        assert_eq!(check("GET", "/api/v2/tickets"), Ok(()));
        assert_eq!(check("DELETE", "/api/v2/tickets/42"), Ok(()));
        assert!(matches!(
            check("POST", "/api/v2/tickets/42"),
            Err(RequestRefusal::PolicyDenied(_))
        ));
        assert!(matches!(
            check("GET", "/api/v2/tickets/abc"),
            Err(RequestRefusal::PolicyDenied(_))
        ));
        assert!(matches!(
            check("PUT", "/api/v2/tickets/42/make_admin"),
            Err(RequestRefusal::PolicyDenied(_))
        ));
        assert!(matches!(
            check_request(
                helpdesk,
                "GET",
                &format!("{base}/api/v2/tickets/../agents"),
                "/api/v2/tickets/../agents"
            ),
            Err(RequestRefusal::BadRequest(_))
        ));
        // A type that states no allow-list is not checked here.
        assert_eq!(
            check_request("http_bearer", "DELETE", "https://api.example.com/x", "/x"),
            Ok(())
        );
    }

    #[test]
    fn the_same_parameters_always_make_the_same_policy() {
        let params = json!({"token": "s", "base_url": "https://api.example.com/v1"});
        let first = policies("http_bearer", &params, &Allowances::default()).unwrap();
        let second = policies("http_bearer", &params, &Allowances::default()).unwrap();
        assert_eq!(
            first["token"].canonical_json().unwrap(),
            second["token"].canonical_json().unwrap()
        );
        // The secret's own value is not part of it.
        let other = json!({"token": "other", "base_url": "https://api.example.com/v1"});
        assert_eq!(
            first,
            policies("http_bearer", &other, &Allowances::default()).unwrap()
        );
    }

    #[test]
    fn a_declared_oauth_types_api_targets_survive_stand_in_bases_including_shared_clients() {
        let id = "example_scoped_oauth";
        let declared: runtara_dsl::declared_connection::DeclaredConnectionType =
            serde_json::from_value(json!({
                "integrationId": id,
                "displayName": "Example Scoped OAuth",
                "rateLimitOptOut": "test type",
                "fields": [
                    {"name": "client_id", "displayName": "Client ID", "trim": true},
                    {"name": "client_secret", "displayName": "Client Secret", "secret": true, "trim": true, "access": "write"}
                ],
                "baseUrl": "https://api.example.com",
                "secrets": [{"field": "client_secret", "clientSecret": null}],
                "oauth": {
                    "authUrl": "https://api.example.com/auth/authorize",
                    "tokenUrl": "https://api.example.com/auth/token",
                    "tokenEndpointAuth": "http_basic",
                    "apiUrl": "https://api.example.com",
                    "apiTargets": [
                        {"path": "/v1/items"},
                        {"path": "/v1/orders"}
                    ]
                }
            }))
            .unwrap();
        crate::conformance::add_declared(declared).unwrap();

        let stand_in = Allowances {
            private_hosts: vec!["127.0.0.1:9999".to_owned()],
            plain_http_hosts: vec!["127.0.0.1".to_owned()],
            api_bases: [(id.to_owned(), "http://127.0.0.1:9999".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        };
        let expected_rules = json!([
            {
                "destination": {
                    "scheme": "http", "host": "127.0.0.1", "port": 9999,
                    "path_prefix": "/v1/items",
                },
                "inject": {"header": {"name": "Authorization", "format": "Bearer {}"}},
                "allow_plain_http": true,
                "allow_private_destination": true,
            },
            {
                "destination": {
                    "scheme": "http", "host": "127.0.0.1", "port": 9999,
                    "path_prefix": "/v1/orders",
                },
                "inject": {"header": {"name": "Authorization", "format": "Bearer {}"}},
                "allow_plain_http": true,
                "allow_private_destination": true,
            },
        ]);

        let own = policies(
            id,
            &json!({"client_id": "cid", "client_secret": "s"}),
            &stand_in,
        )
        .expect("stand-in policies build");
        assert_eq!(canonical(&own["access_token"])["rules"], expected_rules);
        assert_eq!(
            canonical(&own["refresh_token"])["definitions"]["api"]["rules"],
            expected_rules
        );
        assert_eq!(
            canonical(&own["client_secret"])["definitions"]["api"]["rules"],
            expected_rules
        );

        let shared = shared_client_policy(
            id,
            &json!({"client_id": "cid", crate::oauth_apps::OAUTH_APP_PARAM: "app-1"}),
            &stand_in,
        )
        .expect("shared stand-in policy builds");
        assert_eq!(
            canonical(&shared)["definitions"]["api"]["rules"],
            expected_rules
        );
    }

    #[test]
    fn sftp_policies_pin_host_port_user_host_keys_and_select_active_auth_secret() {
        const ED25519: &str =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBWvL3pH6xOwvBt7xdxGzMbq0bTjrix85cxIWAIUkAdU";

        let key_params = json!({
            "host": "SFTP.Example.com",
            "port": 2222,
            "username": "ingest",
            "host_keys": [format!("{ED25519} root@partner")],
            "auth_method": "private_key",
            "base_path": "/incoming/"
        });
        let target = sftp_target(&key_params).expect("valid sftp target");
        assert_eq!(target.host, "sftp.example.com");
        assert_eq!(target.port, 2222);
        assert_eq!(target.host_keys, vec![ED25519]);
        assert_eq!(target.base_path.as_deref(), Some("/incoming"));
        assert_eq!(request_fields("sftp", &key_params), vec!["private_key"]);

        let built = policies("sftp", &key_params, &Allowances::default()).expect("sftp policies");
        assert_eq!(
            canonical(&built["private_key"])["rules"],
            json!([{
                "destination": {
                    "scheme": "ssh",
                    "host": "sftp.example.com",
                    "port": 2222,
                    "user": {"literal": "ingest"},
                    "host_keys": [ED25519]
                },
                "inject": {"ssh_key": {}}
            }])
        );
        assert_eq!(
            canonical(&built["password"])["rules"][0]["inject"],
            json!({"ssh_password": {}})
        );

        let pw_params = json!({
            "host": "sftp.example.com",
            "username": "ingest",
            "host_keys": [ED25519],
            "auth_method": "password"
        });
        assert_eq!(request_fields("sftp", &pw_params), vec!["password"]);

        // Invalid inputs fail closed with clear reasons.
        assert!(
            sftp_target(&json!({
                "host": "sftp.example.com",
                "username": "ingest",
                "host_keys": []
            }))
            .is_err()
        );
        assert!(
            sftp_target(&json!({
                "host": "sftp.example.com",
                "username": "ingest",
                "host_keys": [ED25519, ED25519]
            }))
            .is_err()
        );
        assert!(
            sftp_target(&json!({
                "host": "sftp.example.com",
                "username": "ingest",
                "host_keys": [ED25519],
                "base_path": "/incoming/../secret"
            }))
            .is_err()
        );
        assert!(
            sftp_target(&json!({
                "host": "sftp://sftp.example.com",
                "username": "ingest",
                "host_keys": [ED25519]
            }))
            .is_err()
        );

        // Private host allowance propagates into `allow_private_destination`.
        let allowances = Allowances {
            private_hosts: vec!["127.0.0.1:2222".into()],
            ..Allowances::default()
        };
        let local = json!({
            "host": "127.0.0.1",
            "port": 2222,
            "username": "ingest",
            "host_keys": [ED25519],
            "auth_method": "private_key"
        });
        let local_policies = policies("sftp", &local, &allowances).expect("local policy");
        assert!(local_policies["private_key"].rules[0].allow_private_destination);
    }

    #[test]
    fn http_api_key_query_and_header_policies_and_diagnostics() {
        let allowances = Allowances::default();

        // Explicit `send_in: "header"` produces byte-identical canonical policy
        // to omitting `send_in` (legacy connections keep their fingerprint).
        let legacy = json!({"api_key": "s", "base_url": "https://api.example.com"});
        let explicit_header =
            json!({"api_key": "s", "send_in": "header", "base_url": "https://api.example.com"});
        let legacy_bytes = policies("http_api_key", &legacy, &allowances).unwrap()["api_key"]
            .canonical_json()
            .unwrap();
        let explicit_bytes =
            policies("http_api_key", &explicit_header, &allowances).unwrap()["api_key"]
                .canonical_json()
                .unwrap();
        assert_eq!(legacy_bytes, explicit_bytes);

        // Query mode produces Inject::Query, injects no headers, and still
        // presents `api_key` to seal.
        let query_params = json!({
            "api_key": "s",
            "send_in": "query",
            "query_param": "api_key",
            "base_url": "https://api.example.com/v1"
        });
        let (field, policy) = only("http_api_key", query_params.clone());
        assert_eq!(field, "api_key");
        assert_eq!(
            policy,
            json!({"rules": [{
                "destination": {
                    "scheme": "https",
                    "host": "api.example.com",
                    "path_prefix": "/v1"
                },
                "inject": {"query": {"name": "api_key"}}
            }]})
        );
        assert!(injected_headers("http_api_key", &query_params).is_empty());
        assert_eq!(request_fields("http_api_key", &query_params), ["api_key"]);

        // Leftover inactive fields from a previous mode do not block sealing.
        let query_with_bad_header_format = json!({
            "api_key": "s",
            "send_in": "query",
            "query_param": "key",
            "header_name": "X-API-Key",
            "value_format": "Token",
            "base_url": "https://api.example.com"
        });
        let (_, policy) = only("http_api_key", query_with_bad_header_format);
        assert_eq!(
            policy["rules"][0]["inject"],
            json!({"query": {"name": "key"}})
        );

        let header_with_bad_query_param = json!({
            "api_key": "s",
            "send_in": "header",
            "query_param": "bad=name",
            "base_url": "https://api.example.com"
        });
        let (_, policy) = only("http_api_key", header_with_bad_query_param);
        assert_eq!(
            policy["rules"][0]["inject"],
            json!({"header": {"name": "X-API-Key", "format": "{}"}})
        );

        // Unsealable diagnostics for invalid send_in and missing/invalid query_param.
        let bad_send_in = json!({
            "api_key": "s",
            "send_in": "cookie",
            "base_url": "https://api.example.com"
        });
        assert_eq!(policies("http_api_key", &bad_send_in, &allowances), None);
        let why = why_unsealable("http_api_key", &bad_send_in, &allowances);
        assert!(why.starts_with("`send_in`"), "{why}");

        let missing_query_param = json!({
            "api_key": "s",
            "send_in": "query",
            "base_url": "https://api.example.com"
        });
        assert_eq!(
            policies("http_api_key", &missing_query_param, &allowances),
            None
        );
        let why = why_unsealable("http_api_key", &missing_query_param, &allowances);
        assert!(why.starts_with("`query_param`"), "{why}");

        let bad_query_param = json!({
            "api_key": "s",
            "send_in": "query",
            "query_param": "bad=name",
            "base_url": "https://api.example.com"
        });
        assert_eq!(
            policies("http_api_key", &bad_query_param, &allowances),
            None
        );
        let why = why_unsealable("http_api_key", &bad_query_param, &allowances);
        assert!(why.starts_with("`query_param`"), "{why}");
    }

    #[test]
    fn declared_query_param_connection_builds_policies_and_conformance() {
        let id = "example_query_boards";
        let declared: runtara_dsl::declared_connection::DeclaredConnectionType =
            serde_json::from_value(json!({
                "integrationId": id,
                "displayName": "Example Query Boards",
                "rateLimitOptOut": "test type",
                "fields": [
                    {"name": "api_key", "displayName": "API Key", "secret": true, "trim": true, "access": "write"},
                    {"name": "api_token", "displayName": "API Token", "secret": true, "trim": true, "access": "write"}
                ],
                "baseUrl": "https://api.boards.example/1",
                "secrets": [
                    {"field": "api_key", "send": {"inject": {"query": {"name": "key"}}}},
                    {"field": "api_token", "send": {"inject": {"query": {"name": "token"}}}}
                ]
            }))
            .unwrap();
        crate::conformance::add_declared(declared).unwrap();

        let sample = json!({"api_key": "k", "api_token": "t"});
        let built = policies(id, &sample, &Allowances::default()).expect("policies build");
        assert_eq!(
            canonical(&built["api_key"])["rules"][0]["inject"],
            json!({"query": {"name": "key"}})
        );
        assert_eq!(
            canonical(&built["api_token"])["rules"][0]["inject"],
            json!({"query": {"name": "token"}})
        );
        assert!(injected_headers(id, &sample).is_empty());
        assert_eq!(request_fields(id, &sample), ["api_key", "api_token"]);

        let doc = crate::conformance::describe(id, &[sample], &[]);
        assert_eq!(
            doc["samples"][0]["policies"]["api_key"]["rules"][0]["inject"],
            json!({"query": {"name": "key"}})
        );
        assert_eq!(
            doc["samples"][0]["policies"]["api_token"]["rules"][0]["inject"],
            json!({"query": {"name": "token"}})
        );
    }
}

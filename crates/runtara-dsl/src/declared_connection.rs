// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Connection types declared outside runtara, whole.
//!
//! A [`DeclaredConnectionType`] says everything runtara needs to hold a
//! connection of a type it was not compiled with: its fields, where each of
//! its secrets may go and how (seal's policy is derived from that), the base
//! URL and headers of its requests, how it gets a token, its OAuth flow, its
//! named endpoints, its webhook check, its rate limit, and the hooks its
//! component exports. It ships as `runtara_connection_<id>.meta.json`, beside
//! the optional `runtara_connection_<id>.wasm` that holds its hooks.
//!
//! A declaration is data. Every part of it is evaluated by runtara's own
//! code, and none can name a destination a connection's parameters could
//! move:
//!
//! - A URL is a template whose placeholders are named **values**. A value is
//!   computed from one parameter by a fixed set of steps and must match its
//!   pattern ([`ValueExpr`]), or is chosen from a table, or is a literal.
//! - A rendered URL must be `https` and keep the host its template names:
//!   the literal host, the literal suffix after a placeholder label, or, for
//!   a template that starts with a store's address ([`Step::StoreOrigin`]),
//!   the address the user gave (as the generic `http_*` types take one).
//! - A value that cannot be computed leaves no URL, so nothing is sent
//!   (the request fails closed, as a compiled type's does).
//!
//! What only code can do (finding the account a fresh authorization is for)
//! is a hook ([`DeclaredHooks`]), run as a guest on a runner, whose output
//! the engine checks against this declaration.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::url_template::{self, Segment};

/// The version of the hook API a declaration's component speaks.
pub const HOOK_API_VERSION: u32 = 1;

/// The file a declaration ships in: `runtara_connection_<id>.meta.json`.
pub fn meta_file_name(integration_id: &str) -> String {
    format!("runtara_connection_{integration_id}.meta.json")
}

/// The component file holding a declaration's hooks.
pub fn wasm_file_name(integration_id: &str) -> String {
    format!("runtara_connection_{integration_id}.wasm")
}

static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new("^[a-z][a-z0-9_]{1,62}$").unwrap());
static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new("^[a-z][a-z0-9_]{0,62}$").unwrap());
static LITERAL_LABEL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("^[a-z0-9]([a-z0-9-]*[a-z0-9])?$").unwrap());
static HEADER_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("^[A-Za-z0-9][A-Za-z0-9-]{0,63}$").unwrap());

/// A connection type declared whole, outside runtara.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeclaredConnectionType {
    /// The connection type's id, as connections store it.
    pub integration_id: String,
    pub display_name: String,
    /// For AI agents and tools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// One plain sentence for a person choosing the app.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// A [`ConnectionCategory`](crate::agent_meta::ConnectionCategory) id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// A [`ConnectionAuthType`](crate::agent_meta::ConnectionAuthType) id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_type: Option<String>,
    /// An `https://` URL clients load as an image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    /// The fields a connection of this type stores, under these names.
    #[serde(default)]
    pub fields: Vec<DeclaredField>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sections: Vec<DeclaredSection>,
    /// Named values computed from the fields, which templates use.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<NamedValue>,
    /// Where the connection's requests go: a URL template.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Headers that are no secret, sent with every request.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<DeclaredHeader>,
    /// Every secret field: where it goes, or that it only checks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<DeclaredSecret>,
    /// How a client-credentials connection gets its access token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_credentials: Option<DeclaredClientCredentials>,
    /// The authorization-code flow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<DeclaredOAuth>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub named_endpoints: Vec<DeclaredNamedEndpoint>,
    /// The named endpoint a test of a connection asks (`GET`): a cheap
    /// request whose answer says whether the credentials work. Without one,
    /// a connection of the type cannot be tested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe: Option<String>,
    /// The only requests the connection's credential may be used for. Empty:
    /// any under the base URL.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_requests: Vec<AllowedRequest>,
    /// How its webhooks are checked: a `WebhookCheck` as runtara-connections
    /// reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook: Option<Value>,
    /// Its default rate limit. A type declares one, or opts out with why
    /// (`rateLimitOptOut`: its vendor's limits are unknowable): never
    /// neither, so no type lands with unlimited egress by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit: Option<DeclaredRateLimit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_opt_out: Option<String>,
    /// The hooks the type's component exports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hooks: Option<DeclaredHooks>,
    /// Fields without which the connection sends nothing: no base URL until
    /// each is filled (a secret, sealed).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<String>,
    /// Fields that must be there, as text, blank or not, for the connection
    /// to send anything.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires_present: Vec<String>,
    /// Fields that are no secret and that the type's agents are given with
    /// the connection (a default sender, say). Nothing else of a connection
    /// reaches a guest.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guest_fields: Vec<String>,
}

/// A field a connection stores.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeclaredField {
    pub name: String,
    /// `String` (the default), `bool`, `u16`, `u32`, `u64`, `i64`.
    #[serde(default = "string_type")]
    pub type_name: String,
    #[serde(default)]
    pub optional: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// One plain sentence for a person filling the field in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    /// Its default, as JSON text (`"\"production\""`, `"true"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(default)]
    pub secret: bool,
    #[serde(default)]
    pub trim: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enum_values: Option<Vec<String>>,
    #[serde(default)]
    pub url: bool,
    #[serde(default)]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    /// `read_write` (the default), `read` or `write`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<crate::form::FieldAccessMode>,
    #[serde(default)]
    pub clearable: bool,
    #[serde(default)]
    pub requires_reauthorization: bool,
    /// Written only by the `afterAuthorization` hook, never by a caller.
    #[serde(default)]
    pub written_by_hook: bool,
    /// Anchored pattern a value the hook writes must match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
}

fn string_type() -> String {
    "String".to_owned()
}

/// A form section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeclaredSection {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<i32>,
    #[serde(default)]
    pub advanced: bool,
}

/// A value templates use, by name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NamedValue {
    pub name: String,
    #[serde(flatten)]
    pub expr: ValueExpr,
}

/// How a value is computed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ValueExpr {
    /// A field (or an earlier value), through `steps`, matched against
    /// `matches`: the whole match, or the `capture` group.
    Field(FieldValue),
    /// The case `from`'s value names. A value with no case is an error.
    Choose(ChooseValue),
    /// A template over fields and earlier values.
    Template(String),
    /// The first of these fields or values that has a value. One that is
    /// invalid (rather than absent) before it makes this invalid.
    FirstOf(Vec<String>),
    /// The texts of the boolean fields that are true, joined.
    Flags(FlagsValue),
    Literal(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FieldValue {
    pub from: String,
    /// Used when the field is absent, null, or empty after the steps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<Step>,
    /// Anchored pattern the value must match after the steps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matches: Option<String>,
    /// The group of `matches` that is the value; the whole match if absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture: Option<usize>,
    /// What a caller is told when the value is invalid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Whether an absent field is an error (`true`) or leaves the value
    /// absent (`false`, the default).
    #[serde(default)]
    pub required: bool,
    /// What a field of another type than text means: an error (the
    /// default), or no value.
    #[serde(default)]
    pub non_text: NonText,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NonText {
    #[default]
    Error,
    Absent,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FlagsValue {
    /// Each flag field and the text it adds, in order.
    pub flags: Vec<Flag>,
    pub separator: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Flag {
    pub field: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChooseValue {
    pub from: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// Lower-case and trim the value before it is looked up.
    #[serde(default)]
    pub normalize: bool,
    /// A blank value is looked up as it is (and is no case), not defaulted:
    /// the default is for an absent field only.
    #[serde(default)]
    pub blank_is_value: bool,
    pub cases: BTreeMap<String, String>,
    /// The value of anything that is no case; without it, that is an error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub otherwise: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One step of a [`FieldValue`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Step {
    Trim,
    Lowercase,
    StripPrefix(String),
    StripSuffix(String),
    /// Removes every trailing occurrence.
    TrimEnd(String),
    /// The text before the first occurrence (all of it, if none).
    BeforeFirst(String),
    /// Refuses a value that holds any of these.
    Refuse(Vec<String>),
    /// A self-hosted store's address: `http(s)://host[:port][/path]`, the
    /// scheme and host lower-cased, a trailing `/` and a pasted `apiPath`
    /// (and anything after it) dropped; with no `apiPath`, the path kept
    /// whole. See [`store_origin`].
    #[serde(rename_all = "camelCase")]
    StoreOrigin {
        #[serde(default)]
        api_path: String,
    },
}

/// A header sent with every request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeclaredHeader {
    pub name: String,
    /// A template; `{uuid}` is a fresh UUID (simple form) per request.
    pub value: String,
}

/// A secret field, and what it is for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeclaredSecret {
    pub field: String,
    #[serde(flatten)]
    pub usage: SecretUsage,
    /// A secret the server seals itself, with this value, whenever `with`
    /// is sealed (Freshdesk's Basic password).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synthetic: Option<Synthetic>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Synthetic {
    pub value: String,
    pub with: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SecretUsage {
    /// Sent to one URL, below which any path may be asked for.
    Send(SendTo),
    /// Sent to each of these.
    Targets(Vec<TargetSpec>),
    /// Never sent: checks a webhook's HMAC-SHA256.
    Verify,
    /// Never sent: checks a token a webhook comes with.
    VerifyToken,
    /// The client secret of [`DeclaredConnectionType::client_credentials`]
    /// or [`DeclaredConnectionType::oauth`].
    ClientSecret,
    /// Shown masked, and never sealed: a value the type sends as it is
    /// stored (a client id the provider treats as a secret). Templates may
    /// use it.
    Readable,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SendTo {
    /// A URL template; the base URL when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub inject: InjectSpec,
    /// Anywhere on the host, not only below the URL's path.
    #[serde(default)]
    pub any_path: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TargetSpec {
    /// A URL template; the base URL when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Appended to the URL.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    pub inject: InjectSpec,
    #[serde(default)]
    pub exact_path: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub methods: Option<Vec<String>>,
    /// Also each named endpoint, whole.
    #[serde(default)]
    pub named_endpoints: bool,
}

/// How a secret is attached.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InjectSpec {
    /// `Authorization: Bearer <secret>`.
    Bearer,
    /// A header whose value is `format` with the secret for `{}`.
    Header { name: String, format: String },
    /// HTTP Basic, the secret the password, the username a template. A
    /// username with a `:` or whitespace cannot be read back from the header
    /// and is refused, unless `asStored` (a username kept as it was saved).
    #[serde(rename_all = "camelCase")]
    Basic {
        username: String,
        #[serde(default)]
        as_stored: bool,
    },
    /// HTTP Basic, the username another sealed field, this one the password.
    #[serde(rename_all = "camelCase")]
    BasicWithField { username_field: String },
    /// Goes with another secret's injection (the username of a Basic).
    Companion,
    /// In the path: `prefix` with the secret for `{}`, before the request's.
    Path { prefix: String },
    /// In a URL query parameter (`?name=<secret>`).
    Query { name: String },
    /// An Azure Storage account key: seal signs each request with it
    /// (Shared Key). `account` is a template; `service` is one of
    /// [`AZURE_SERVICES`]. With `presign`, a blob's URL may also be given a
    /// shared access signature, for at most seven days: only on a target
    /// that names its methods, each of `GET`, `HEAD`, `PUT`, `DELETE`.
    #[serde(rename_all = "camelCase")]
    AzureSharedKey {
        account: String,
        service: String,
        #[serde(default)]
        presign: bool,
    },
}

/// The Azure Storage services seal signs for.
pub const AZURE_SERVICES: &[&str] = &["blob", "queue", "file", "table"];

/// The methods a URL may be presigned for.
pub const PRESIGN_METHODS: &[&str] = &["GET", "HEAD", "PUT", "DELETE"];

impl InjectSpec {
    /// Whether seal signs each whole request with the secret, rather than
    /// attaching it: the request's path is then what is signed, and the
    /// URL is pinned to the base URL strictly.
    pub fn signs_requests(&self) -> bool {
        matches!(self, Self::AzureSharedKey { .. })
    }
}

/// How a client-credentials token is got.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeclaredClientCredentials {
    /// The client secret's field.
    pub secret_field: String,
    /// A URL template.
    pub token_url: String,
    /// `form` or `json`.
    pub body: TokenBodyKind,
    /// The body: name → template. `{secret}` is the client secret.
    pub body_fields: Vec<BodyField>,
    /// Send the client id and secret as HTTP Basic: the id's template.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub basic_username: Option<String>,
    /// The header the token goes in.
    #[serde(default = "authorization")]
    pub header_name: String,
    /// What precedes the token in it (`Bearer `).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_prefix: Option<String>,
    /// Templates whose values key the token cache, after the type's id.
    pub cache_key: Vec<String>,
    /// Trim the secret, and get no token when it is empty.
    #[serde(default)]
    pub trim_secret: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_ttl_seconds: Option<u64>,
    /// Paths below the base URL the token may go to; all of it if empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub api_paths: Vec<String>,
}

fn authorization() -> String {
    "Authorization".to_owned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TokenBodyKind {
    Form,
    Json,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BodyField {
    pub name: String,
    /// A template, or a JSON value for a JSON body.
    pub value: Value,
    /// Left out when its template has no value.
    #[serde(default)]
    pub optional: bool,
}

/// The authorization-code flow.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeclaredOAuth {
    /// URL templates.
    pub auth_url: String,
    pub token_url: String,
    #[serde(default)]
    pub default_scopes: String,
    /// `form_body` (the default) or `http_basic`.
    #[serde(default)]
    pub token_endpoint_auth: DeclaredTokenAuth,
    #[serde(default)]
    pub refresh_token_rotates: bool,
    /// Where the access token is sealed for: the base URL when absent. A
    /// URL template. Requests still go to the base URL (an account's path
    /// below the API's host, say), when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_url: Option<String>,
    /// Instead of `apiUrl`: each of these paths below it, with methods.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub api_targets: Vec<ApiTarget>,
    /// Further API URLs the access token may go to (another environment's,
    /// whichever the account turns out to be in).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also_api_urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_callback_params: Vec<DeclaredCallbackParam>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reauth_on_error_codes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revocation_url: Option<String>,
    #[serde(default)]
    pub pkce_required: bool,
    /// Appended to the authorize URL as written.
    #[serde(default)]
    pub authorize_params: String,
    /// The word before the access token (`Bearer` when empty).
    #[serde(default)]
    pub token_header_prefix: String,
    /// The field sent as `redirect_uri` in place of runtara's callback URL.
    #[serde(default)]
    pub redirect_uri_field: String,
    /// Claims of the access token seal tells the server (and the hook).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expose_claims: Vec<String>,
    /// The base URL depends on what the authorization brings (a company in
    /// the path): the token is sealed for the API's whole host.
    #[serde(default)]
    pub api_any_path: bool,
    /// Fallback access-token lifetime in seconds when the provider omits
    /// `expires_in` from its token response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_token_ttl_seconds: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeclaredTokenAuth {
    #[default]
    FormBody,
    HttpBasic,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApiTarget {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub methods: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeclaredCallbackParam {
    pub query_name: String,
    pub field: String,
    #[serde(default)]
    pub required: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeclaredNamedEndpoint {
    pub name: String,
    /// A URL template.
    pub url: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<DeclaredHeader>,
}

/// A request the credential may be used for: a method and a path shape.
/// A path segment `{name}` matches one segment that `segments[name]`
/// matches; the rest are literal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AllowedRequest {
    pub methods: Vec<String>,
    pub path: String,
    /// Further segments may follow.
    #[serde(default)]
    pub prefix: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub segments: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeclaredRateLimit {
    pub requests_per_second: u32,
    pub burst_size: u32,
    #[serde(default = "yes")]
    pub retry_on_limit: bool,
    #[serde(default = "three")]
    pub max_retries: u32,
    #[serde(default = "minute")]
    pub max_wait_ms: u64,
}

fn yes() -> bool {
    true
}
fn three() -> u32 {
    3
}
fn minute() -> u64 {
    60_000
}

/// The hooks a type's component exports.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeclaredHooks {
    /// [`HOOK_API_VERSION`].
    pub api: u32,
    /// Runs after a code exchange: finds the account the authorization is
    /// for.
    #[serde(default)]
    pub after_authorization: bool,
    /// Also runs before the exchange, to check the callback (a provider that
    /// says which region the account is in), making no request.
    #[serde(default)]
    pub check_callback: bool,
    /// The most requests the hook may make; 4 when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_requests: Option<u32>,
}

/// The default of [`DeclaredHooks::max_requests`].
pub const DEFAULT_HOOK_REQUESTS: u32 = 4;

// ============================================================================
// Evaluation
// ============================================================================

/// The values of one connection: its string fields and computed values.
#[derive(Debug, Clone, Default)]
pub struct Env {
    values: BTreeMap<String, String>,
    errors: BTreeMap<String, String>,
}

impl Env {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    /// Why `name` has no value, when it was computed and failed.
    pub fn error(&self, name: &str) -> Option<&str> {
        self.errors.get(name).map(String::as_str)
    }

    /// Gives `name` a value (the client secret of a token request, a fresh
    /// UUID).
    pub fn set(&mut self, name: &str, value: impl Into<String>) {
        self.errors.remove(name);
        self.values.insert(name.to_owned(), value.into());
    }

    pub fn errors(&self) -> impl Iterator<Item = (&String, &String)> {
        self.errors.iter()
    }

    fn as_json(&self) -> Value {
        Value::Object(
            self.values
                .iter()
                .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                .collect(),
        )
    }
}

fn field_text(params: &Value, name: &str) -> Result<Option<String>, String> {
    match params.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(Value::Bool(b)) => Ok(Some(b.to_string())),
        Some(Value::Number(n)) => Ok(Some(n.to_string())),
        Some(_) => Err(format!("`{name}` must be text")),
    }
}

impl DeclaredConnectionType {
    /// Whether seal signs each of the connection's requests with one of its
    /// secrets ([`InjectSpec::signs_requests`]).
    pub fn signs_requests(&self) -> bool {
        self.secrets.iter().any(|secret| match &secret.usage {
            SecretUsage::Send(send) => send.inject.signs_requests(),
            SecretUsage::Targets(targets) => {
                targets.iter().any(|target| target.inject.signs_requests())
            }
            _ => false,
        })
    }

    /// The connection's values: every string field that is not secret, then
    /// each named value in order. A value that cannot be computed is
    /// absent, and why is kept ([`Env::error`]).
    pub fn evaluate(&self, params: &Value) -> Env {
        let mut env = Env::default();
        for field in &self.fields {
            let readable = self.secrets.iter().any(|secret| {
                secret.field == field.name && matches!(secret.usage, SecretUsage::Readable)
            });
            if field.secret && !readable {
                continue;
            }
            // A text field holds text: anything else is no value of it, and
            // says so. A field of another type is its text.
            let text = if field.type_name == "String" {
                match params.get(&field.name) {
                    None | Some(Value::Null) => continue,
                    Some(Value::String(text)) => Ok(text.clone()),
                    Some(_) => Err(format!("`{}` must be text", field.name)),
                }
            } else {
                match field_text(params, &field.name) {
                    Ok(Some(text)) => Ok(text),
                    Ok(None) => continue,
                    Err(error) => Err(error),
                }
            };
            match text {
                Ok(text) => {
                    env.values.insert(field.name.clone(), text);
                }
                Err(error) => {
                    env.errors.insert(field.name.clone(), error);
                }
            }
        }
        let urls = self.origin_values();
        for named in &self.values {
            let evaluated = evaluate_value(&named.expr, &env, params).and_then(|value| {
                // A value that is a URL keeps the host its template names.
                match (&named.expr, &value) {
                    (ValueExpr::Template(template), Some(rendered))
                        if urls.contains(named.name.as_str()) =>
                    {
                        check_rendered_url(template, rendered, urls.clone())?;
                        Ok(value)
                    }
                    _ => Ok(value),
                }
            });
            match evaluated {
                Ok(Some(value)) => {
                    env.values.insert(named.name.clone(), value);
                }
                Ok(None) => {
                    env.values.remove(&named.name);
                }
                Err(error) => {
                    env.values.remove(&named.name);
                    env.errors.insert(named.name.clone(), error);
                }
            }
        }
        env
    }

    /// `template` rendered with `env`. A placeholder with no value fails.
    pub fn render(&self, template: &str, env: &Env) -> Result<String, String> {
        url_template::substitute(template, &env.as_json()).map_err(|name| match env.error(&name) {
            Some(error) => error.to_owned(),
            None => format!("`{name}` has no value"),
        })
    }

    /// `template` rendered as text, where a value may be empty (a body
    /// field, a username); a placeholder with no value at all still fails.
    pub fn render_text(&self, template: &str, env: &Env) -> Result<String, String> {
        let mut out = String::with_capacity(template.len());
        for segment in url_template::segments(template) {
            match segment {
                Segment::Literal(text) => out.push_str(text),
                Segment::Placeholder { name, .. } => match env.get(name) {
                    Some(value) => out.push_str(value),
                    None => {
                        return Err(env
                            .error(name)
                            .map(str::to_owned)
                            .unwrap_or_else(|| format!("`{name}` has no value")));
                    }
                },
            }
        }
        Ok(out)
    }

    /// `template` rendered as a URL, held to the host its template names.
    pub fn render_url(&self, template: &str, env: &Env) -> Result<String, String> {
        let rendered = self.render(template, env)?;
        check_rendered_url(template, &rendered, self.origin_values())?;
        Ok(rendered)
    }

    /// The names of values a URL template may start with: a store's
    /// address; a URL chosen from a table of literal `https` URLs; a URL
    /// template (checked as it is computed); the first of such values.
    fn origin_values(&self) -> BTreeSet<&str> {
        let mut urls: BTreeSet<&str> = BTreeSet::new();
        for named in &self.values {
            let is_url = match &named.expr {
                ValueExpr::Field(f) => f
                    .steps
                    .iter()
                    .any(|s| matches!(s, Step::StoreOrigin { .. })),
                ValueExpr::Choose(choose) => chooses_urls(choose),
                ValueExpr::Template(template) => {
                    template.starts_with("https://")
                        || matches!(url_template::segments(template).first(), Some(Segment::Placeholder { name, .. }) if urls.contains(name))
                }
                ValueExpr::FirstOf(names) => {
                    !names.is_empty() && names.iter().all(|name| urls.contains(name.as_str()))
                }
                _ => false,
            };
            if is_url {
                urls.insert(named.name.as_str());
            }
        }
        urls
    }

    /// The base URL of a connection stored with `params`.
    pub fn base_url(&self, params: &Value) -> Result<String, String> {
        let template = self
            .base_url
            .as_deref()
            .ok_or("the type declares no base URL")?;
        self.render_url(template, &self.evaluate(params))
    }

    /// The field named `name`.
    pub fn field(&self, name: &str) -> Option<&DeclaredField> {
        self.fields.iter().find(|field| field.name == name)
    }
}

fn evaluate_value(expr: &ValueExpr, env: &Env, params: &Value) -> Result<Option<String>, String> {
    match expr {
        ValueExpr::Literal(text) => Ok(Some(text.clone())),
        // A placeholder whose value is absent leaves the template absent; one
        // whose value is invalid makes it invalid.
        ValueExpr::Template(template) => match url_template::substitute(template, &env.as_json()) {
            Ok(text) => Ok(Some(text)),
            Err(name) => match env.error(&name) {
                Some(error) => Err(error.to_owned()),
                None => Ok(None),
            },
        },
        // The first that has a value; an invalid one before it fails it (an
        // absent one is passed over).
        ValueExpr::FirstOf(names) => {
            for name in names {
                if let Some(value) = env.get(name).filter(|v| !v.trim().is_empty()) {
                    return Ok(Some(value.to_owned()));
                }
                if let Some(error) = env.error(name) {
                    return Err(error.to_owned());
                }
            }
            Ok(None)
        }
        ValueExpr::Flags(flags) => {
            let texts: Vec<&str> = flags
                .flags
                .iter()
                .filter(|flag| {
                    params
                        .get(&flag.field)
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                })
                .map(|flag| flag.text.as_str())
                .collect();
            Ok((!texts.is_empty()).then(|| texts.join(&flags.separator)))
        }
        ValueExpr::Choose(choose) => {
            if let (None, Some(error)) = (env.get(&choose.from), env.error(&choose.from)) {
                return Err(error.to_owned());
            }
            let raw = env.get(&choose.from).map(str::to_owned);
            let raw = match raw {
                Some(raw) if choose.blank_is_value => raw,
                Some(raw) if !(choose.normalize && raw.trim().is_empty()) => raw,
                _ => match &choose.default {
                    Some(default) => default.clone(),
                    None => return Ok(None),
                },
            };
            let key = if choose.normalize {
                raw.trim().to_ascii_lowercase()
            } else {
                raw.clone()
            };
            match choose.cases.get(&key).or(choose.otherwise.as_ref()) {
                Some(value) => Ok(Some(value.clone())),
                None => Err(choose
                    .error
                    .clone()
                    .unwrap_or_else(|| format!("`{raw}` is not one of the choices"))),
            }
        }
        ValueExpr::Field(field) => {
            let raw = match (env.get(&field.from), env.error(&field.from)) {
                (Some(value), _) => Some(value.to_owned()),
                // A value of another type than the field's: an error, or,
                // as the declaration says, no value.
                (None, Some(error)) => match field.non_text {
                    NonText::Error => return Err(error.to_owned()),
                    NonText::Absent => None,
                },
                (None, None) => None,
            };
            let invalid = || {
                field
                    .error
                    .clone()
                    .unwrap_or_else(|| format!("`{}` has an invalid value", field.from))
            };
            let Some(raw) = raw else {
                return match &field.default {
                    Some(default) => Ok(Some(default.clone())),
                    None if field.required => Err(format!("`{}` is required", field.from)),
                    None => Ok(None),
                };
            };
            let mut value = raw;
            for step in &field.steps {
                value = apply_step(step, &value).ok_or_else(invalid)?;
            }
            if value.is_empty() {
                return match &field.default {
                    Some(default) => Ok(Some(default.clone())),
                    None if field.required => Err(invalid()),
                    None => Ok(None),
                };
            }
            match &field.matches {
                None => Ok(Some(value)),
                Some(pattern) => {
                    let regex = Regex::new(pattern).map_err(|e| e.to_string())?;
                    let captures = regex.captures(&value).ok_or_else(invalid)?;
                    let group = field.capture.unwrap_or(0);
                    Ok(Some(
                        captures.get(group).ok_or_else(invalid)?.as_str().to_owned(),
                    ))
                }
            }
        }
    }
}

fn apply_step(step: &Step, value: &str) -> Option<String> {
    Some(match step {
        Step::Trim => value.trim().to_owned(),
        Step::Lowercase => value.to_ascii_lowercase(),
        Step::StripPrefix(prefix) => value
            .strip_prefix(prefix.as_str())
            .unwrap_or(value)
            .to_owned(),
        Step::StripSuffix(suffix) => value
            .strip_suffix(suffix.as_str())
            .unwrap_or(value)
            .to_owned(),
        Step::TrimEnd(text) => value.trim_end_matches(text.as_str()).to_owned(),
        Step::BeforeFirst(text) => value
            .split(text.as_str())
            .next()
            .unwrap_or(value)
            .to_owned(),
        Step::Refuse(texts) => {
            if texts.iter().any(|text| value.contains(text.as_str())) {
                return None;
            }
            value.to_owned()
        }
        Step::StoreOrigin { api_path } => store_origin(value, api_path)?,
    })
}

/// A self-hosted store's address as a base URL: `scheme://host[:port][/path]`
/// with the scheme and host lower-cased (`http` or `https`), the port
/// checked, any trailing `/` dropped, and `api_path` (unless empty) pasted
/// after the address (and anything after it) dropped. `None` for what is no
/// such address.
pub fn store_origin(store_url: &str, api_path: &str) -> Option<String> {
    let raw = store_url.trim();
    let (scheme, rest) = raw.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return None;
    }
    let (authority, path) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    let host = host.to_ascii_lowercase();
    let host_ok = !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        });
    let port_ok = port.is_none_or(|port| {
        port.len() <= 5
            && port.bytes().all(|b| b.is_ascii_digit())
            && port.parse::<u32>().is_ok_and(|n| (1..=65535).contains(&n))
    });
    let mut path = path.trim_end_matches('/').to_string();
    // An API path pasted after the store's address: `/rest`, `/rest/V1/…`.
    if !api_path.is_empty()
        && let Some(at) = path.find(&format!("{api_path}/")).or_else(|| {
            path.ends_with(api_path)
                .then(|| path.len() - api_path.len())
        })
    {
        path.truncate(at);
    }
    let path_ok = path
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-._~/".contains(&b))
        && path
            .split('/')
            .skip(1)
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..");
    if !(host_ok && port_ok && path_ok) {
        return None;
    }
    let port = port.map(|port| format!(":{port}")).unwrap_or_default();
    Some(format!("{scheme}://{host}{port}{path}"))
}

/// Holds a rendered URL to its template's host: an `https` URL whose host is
/// the template's literal host, or ends in the literal labels after the
/// template's placeholder labels; or, for a template that starts with a
/// store's address, any URL that address made.
fn check_rendered_url(
    template: &str,
    rendered: &str,
    origins: BTreeSet<&str>,
) -> Result<(), String> {
    if let Some(Segment::Placeholder { name, .. }) = url_template::segments(template).first()
        && origins.contains(name)
    {
        return Ok(());
    }
    let fail = || Err(format!("`{rendered}` is not a URL the type may send to"));
    let Some(rest) = rendered.strip_prefix("https://") else {
        return fail();
    };
    if rendered
        .chars()
        .any(|c| c.is_whitespace() || c.is_control())
    {
        return fail();
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains(['@', ':']) {
        return fail();
    }
    let template_rest = template.strip_prefix("https://").unwrap_or_default();
    let template_authority = template_rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    let literal_suffix: Vec<&str> = template_authority
        .rsplit('.')
        .take_while(|label| !label.contains(['{', '}']))
        .collect();
    let host_labels: Vec<&str> = authority.rsplit('.').collect();
    if host_labels.len() < literal_suffix.len()
        || host_labels
            .iter()
            .zip(&literal_suffix)
            .any(|(host, literal)| host != literal)
    {
        return fail();
    }
    // Labels a placeholder filled are DNS labels.
    if host_labels[literal_suffix.len()..]
        .iter()
        .any(|label| !LITERAL_LABEL.is_match(label))
    {
        return fail();
    }
    Ok(())
}

// ============================================================================
// Validation
// ============================================================================

/// Methods a declaration may name.
const METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];

impl DeclaredConnectionType {
    /// Check the declaration: ids, names, references, patterns, and that
    /// every URL template names its host (literal labels, or a store's
    /// address).
    pub fn validate(&self) -> Result<(), String> {
        let id = &self.integration_id;
        let fail = |message: String| Err(format!("connection type `{id}`: {message}"));
        if !ID.is_match(id) {
            return fail("integrationId must be lowercase snake_case, 2-63 characters".into());
        }
        if self.display_name.trim().is_empty() {
            return fail("displayName is empty".into());
        }
        if let Some(category) = &self.category
            && crate::agent_meta::ConnectionCategory::parse(category).is_none()
        {
            return fail(format!("unknown category `{category}`"));
        }
        if let Some(auth) = &self.auth_type
            && crate::agent_meta::ConnectionAuthType::parse(auth).is_none()
        {
            return fail(format!("unknown authType `{auth}`"));
        }
        let mut names = BTreeSet::new();
        for field in &self.fields {
            if !NAME.is_match(&field.name) {
                return fail(format!("field name `{}` must be snake_case", field.name));
            }
            if !names.insert(field.name.as_str()) {
                return fail(format!("field `{}` is declared twice", field.name));
            }
            if !matches!(
                field.type_name.as_str(),
                "String" | "bool" | "u16" | "u32" | "u64" | "i64"
            ) {
                return fail(format!(
                    "field `{}`: type `{}` is not one a declaration may use",
                    field.name, field.type_name
                ));
            }
            if let Some(pattern) = &field.pattern {
                check_pattern(pattern)
                    .map_err(|e| format!("connection type `{id}`: field `{}`: {e}", field.name))?;
            }
            if field.written_by_hook {
                if field.secret {
                    return fail(format!("field `{}`: a hook writes no secret", field.name));
                }
                if field.pattern.is_none() {
                    return fail(format!(
                        "field `{}`: a field the hook writes needs a pattern",
                        field.name
                    ));
                }
            }
        }
        for named in &self.values {
            if !NAME.is_match(&named.name) {
                return fail(format!("value name `{}` must be snake_case", named.name));
            }
            if self.field(&named.name).is_some() {
                return fail(format!("value `{}` shadows a field", named.name));
            }
            let known = |name: &str| names.contains(name);
            match &named.expr {
                ValueExpr::Field(field) => {
                    if !known(&field.from) {
                        return fail(format!(
                            "value `{}` reads `{}`, which is neither a field nor an earlier value",
                            named.name, field.from
                        ));
                    }
                    if self.field(&field.from).is_some_and(|f| f.secret) {
                        return fail(format!("value `{}` reads a secret", named.name));
                    }
                    if let Some(pattern) = &field.matches {
                        check_pattern(pattern).map_err(|e| {
                            format!("connection type `{id}`: value `{}`: {e}", named.name)
                        })?;
                    }
                }
                ValueExpr::Choose(choose) => {
                    if !known(&choose.from) {
                        return fail(format!(
                            "value `{}` reads `{}`, which is neither a field nor an earlier value",
                            named.name, choose.from
                        ));
                    }
                    if choose.cases.is_empty() {
                        return fail(format!("value `{}` has no cases", named.name));
                    }
                }
                ValueExpr::Template(template) => {
                    for name in url_template::placeholders(template) {
                        if !known(name) {
                            return fail(format!(
                                "value `{}` uses `{{{name}}}`, which is neither a field nor an earlier value",
                                named.name
                            ));
                        }
                    }
                }
                ValueExpr::Flags(flags) => {
                    for flag in &flags.flags {
                        if self
                            .field(&flag.field)
                            .is_none_or(|f| f.type_name != "bool")
                        {
                            return fail(format!(
                                "value `{}`: `{}` is no bool field",
                                named.name, flag.field
                            ));
                        }
                    }
                }
                ValueExpr::FirstOf(list) => {
                    if let Some(unknown) = list.iter().find(|name| !known(name)) {
                        return fail(format!(
                            "value `{}` names `{unknown}`, which is neither a field nor an earlier value",
                            named.name
                        ));
                    }
                }
                ValueExpr::Literal(_) => {}
            }
            names.insert(named.name.as_str());
        }
        for field in self.fields.iter().filter(|f| f.secret) {
            let readable = self.secrets.iter().any(|secret| {
                secret.field == field.name && matches!(secret.usage, SecretUsage::Readable)
            });
            if !readable {
                names.remove(field.name.as_str());
            }
        }
        let origins = self.origin_values();
        let check_url = |what: &str, template: &str| -> Result<(), String> {
            check_url_template(template, &names, &origins)
                .map_err(|e| format!("connection type `{id}`: {what} {e}"))
        };
        for named in &self.values {
            if let ValueExpr::Template(template) = &named.expr
                && origins.contains(named.name.as_str())
            {
                check_url(&format!("value `{}`", named.name), template)?;
            }
        }
        for name in self.requires.iter().chain(&self.requires_present) {
            if self.field(name).is_none() {
                return fail(format!("requires `{name}`, which is no field"));
            }
        }
        for name in &self.guest_fields {
            match self.field(name) {
                None => return fail(format!("guest field `{name}` is no field")),
                Some(field) if field.secret => {
                    return fail(format!("guest field `{name}` is a secret"));
                }
                Some(_) => {}
            }
        }
        let check_text = |what: &str, template: &str| -> Result<(), String> {
            for name in url_template::placeholders(template) {
                if name != "uuid" && !names.contains(name) {
                    return Err(format!(
                        "connection type `{id}`: {what} uses `{{{name}}}`, which is no value"
                    ));
                }
            }
            Ok(())
        };
        if let Some(template) = &self.base_url {
            check_url("baseUrl", template)?;
        }
        for header in &self.headers {
            check_header_name(&header.name).map_err(|e| format!("connection type `{id}`: {e}"))?;
            check_text(&format!("header `{}`", header.name), &header.value)?;
        }
        let secret_fields: BTreeSet<&str> = self
            .fields
            .iter()
            .filter(|f| f.secret)
            .map(|f| f.name.as_str())
            .collect();
        let mut declared_secrets = BTreeSet::new();
        for secret in &self.secrets {
            if !secret_fields.contains(secret.field.as_str()) && secret.synthetic.is_none() {
                return fail(format!("secret `{}` is no secret field", secret.field));
            }
            if !declared_secrets.insert(secret.field.as_str()) {
                return fail(format!("secret `{}` is declared twice", secret.field));
            }
            if let Some(synthetic) = &secret.synthetic
                && !secret_fields.contains(synthetic.with.as_str())
            {
                return fail(format!(
                    "secret `{}` goes with `{}`, which is no secret field",
                    secret.field, synthetic.with
                ));
            }
            let check_inject = |inject: &InjectSpec| -> Result<(), String> {
                match inject {
                    InjectSpec::Header { name, format } => {
                        check_header_name(name)
                            .map_err(|e| format!("connection type `{id}`: {e}"))?;
                        crate::derived_connection::check_header_value_format(format).map_err(|e| {
                            format!("connection type `{id}`: header `{name}` format {e}")
                        })
                    }
                    InjectSpec::Basic { username, .. } => check_text("a Basic username", username),
                    InjectSpec::BasicWithField { username_field } => {
                        if secret_fields.contains(username_field.as_str()) {
                            Ok(())
                        } else {
                            Err(format!(
                                "connection type `{id}`: `{username_field}` is no secret field"
                            ))
                        }
                    }
                    InjectSpec::Path { prefix } => {
                        if prefix.starts_with('/') && prefix.matches("{}").count() == 1 {
                            Ok(())
                        } else {
                            Err(format!(
                                "connection type `{id}`: a path prefix starts with `/` and holds `{{}}` once"
                            ))
                        }
                    }
                    InjectSpec::Query { name } => {
                        crate::derived_connection::check_query_param_name(name).map_err(|e| {
                            format!("connection type `{id}`: query parameter `{name}` {e}")
                        })
                    }
                    InjectSpec::AzureSharedKey {
                        account, service, ..
                    } => {
                        check_text("an Azure account", account)?;
                        if AZURE_SERVICES.contains(&service.as_str()) {
                            Ok(())
                        } else {
                            Err(format!(
                                "connection type `{id}`: `{service}` is no Azure service ({})",
                                AZURE_SERVICES.join(", ")
                            ))
                        }
                    }
                    InjectSpec::Bearer | InjectSpec::Companion => Ok(()),
                }
            };
            // A URL is presigned only for a blob, and only by a target that
            // names the methods it may be presigned for.
            let check_presign = |inject: &InjectSpec, methods: Option<&[String]>| {
                let InjectSpec::AzureSharedKey {
                    service,
                    presign: true,
                    ..
                } = inject
                else {
                    return Ok(());
                };
                if service != "blob" {
                    return Err(format!(
                        "connection type `{id}`: only a blob's URL is presigned"
                    ));
                }
                match methods {
                    Some(methods)
                        if !methods.is_empty()
                            && methods.iter().all(|m| {
                                PRESIGN_METHODS.contains(&m.to_ascii_uppercase().as_str())
                            }) =>
                    {
                        Ok(())
                    }
                    _ => Err(format!(
                        "connection type `{id}`: a target that presigns names its methods, of {}",
                        PRESIGN_METHODS.join(", ")
                    )),
                }
            };
            match &secret.usage {
                SecretUsage::Send(send) => {
                    if let Some(url) = &send.url {
                        check_url(&format!("secret `{}` url", secret.field), url)?;
                    } else if self.base_url.is_none() {
                        return fail(format!(
                            "secret `{}` is sent to the base URL, and there is none",
                            secret.field
                        ));
                    }
                    check_inject(&send.inject)?;
                    // A secret sent anywhere names no methods: it cannot presign.
                    check_presign(&send.inject, None)?;
                }
                SecretUsage::Targets(targets) => {
                    if targets.is_empty() {
                        return fail(format!("secret `{}` has no targets", secret.field));
                    }
                    for target in targets {
                        if let Some(url) = &target.url {
                            check_url(&format!("secret `{}` url", secret.field), url)?;
                        } else if self.base_url.is_none() {
                            return fail(format!(
                                "secret `{}` is sent to the base URL, and there is none",
                                secret.field
                            ));
                        }
                        for path in &target.paths {
                            check_path(path).map_err(|e| {
                                format!("connection type `{id}`: secret `{}`: {e}", secret.field)
                            })?;
                        }
                        check_methods(target.methods.as_deref())
                            .map_err(|e| format!("connection type `{id}`: {e}"))?;
                        check_inject(&target.inject)?;
                        check_presign(&target.inject, target.methods.as_deref())?;
                    }
                }
                SecretUsage::ClientSecret => {
                    let named = self
                        .client_credentials
                        .as_ref()
                        .is_some_and(|cc| cc.secret_field == secret.field)
                        || (self.oauth.is_some() && secret.field == "client_secret");
                    if !named {
                        return fail(format!(
                            "secret `{}` is a client secret of no grant",
                            secret.field
                        ));
                    }
                }
                SecretUsage::Verify | SecretUsage::VerifyToken | SecretUsage::Readable => {}
            }
        }
        // Every secret field says where it goes; an OAuth type's tokens go
        // where its flow says.
        for unsealed in secret_fields
            .iter()
            .filter(|f| !declared_secrets.contains(*f))
        {
            let tokens =
                self.oauth.is_some() && matches!(*unsealed, "access_token" | "refresh_token");
            if !tokens {
                return fail(format!("secret field `{unsealed}` says nowhere it goes"));
            }
        }
        if let Some(cc) = &self.client_credentials {
            check_url("clientCredentials tokenUrl", &cc.token_url)?;
            if self.base_url.is_none() {
                return fail("a client-credentials type needs a base URL".into());
            }
            check_header_name(&cc.header_name)
                .map_err(|e| format!("connection type `{id}`: {e}"))?;
            for field in &cc.body_fields {
                if let Value::String(template) = &field.value {
                    for name in url_template::placeholders(template) {
                        if name != "secret" && !names.contains(name) {
                            return fail(format!(
                                "token body `{}` uses `{{{name}}}`, which is no value",
                                field.name
                            ));
                        }
                    }
                }
            }
            for part in &cc.cache_key {
                check_text("cacheKey", part)?;
            }
            if let Some(username) = &cc.basic_username {
                check_text("basicUsername", username)?;
            }
            for path in &cc.api_paths {
                check_path(path).map_err(|e| format!("connection type `{id}`: {e}"))?;
            }
        }
        if let Some(oauth) = &self.oauth {
            check_url("oauth authUrl", &oauth.auth_url)?;
            check_url("oauth tokenUrl", &oauth.token_url)?;
            if let Some(url) = &oauth.api_url {
                check_url("oauth apiUrl", url)?;
            } else if self.base_url.is_none() {
                return fail("an OAuth type needs a base URL or an apiUrl".into());
            }
            for url in &oauth.also_api_urls {
                check_url("oauth alsoApiUrls", url)?;
            }
            if let Some(url) = &oauth.revocation_url {
                check_url("oauth revocationUrl", url)?;
            }
            for target in &oauth.api_targets {
                check_path(&target.path).map_err(|e| format!("connection type `{id}`: {e}"))?;
                check_methods(target.methods.as_deref())
                    .map_err(|e| format!("connection type `{id}`: {e}"))?;
            }
            for param in &oauth.extra_callback_params {
                if self.field(&param.field).is_none() {
                    return fail(format!(
                        "callback param `{}` goes to `{}`, which is no field",
                        param.query_name, param.field
                    ));
                }
            }
            if !oauth.redirect_uri_field.is_empty()
                && self.field(&oauth.redirect_uri_field).is_none()
            {
                return fail(format!(
                    "redirectUriField `{}` is no field",
                    oauth.redirect_uri_field
                ));
            }
            if self.field("client_id").is_none() {
                return fail("an OAuth type stores its client in `client_id`".into());
            }
            if let Some(secs) = oauth.default_token_ttl_seconds
                && (secs == 0 || secs > i64::MAX as u64)
            {
                return fail("oauth defaultTokenTtlSeconds must be positive".into());
            }
        }
        let mut endpoint_names = BTreeSet::new();
        for endpoint in &self.named_endpoints {
            if !NAME.is_match(&endpoint.name.replace('-', "_"))
                || !endpoint_names.insert(&endpoint.name)
            {
                return fail(format!(
                    "named endpoint `{}` is not a name, or is declared twice",
                    endpoint.name
                ));
            }
            check_url(
                &format!("named endpoint `{}`", endpoint.name),
                &endpoint.url,
            )?;
            for header in &endpoint.headers {
                check_header_name(&header.name)
                    .map_err(|e| format!("connection type `{id}`: {e}"))?;
                if header.name.eq_ignore_ascii_case("authorization") {
                    return fail("a named endpoint may not set Authorization".into());
                }
                check_text(&format!("header `{}`", header.name), &header.value)?;
            }
        }
        if let Some(probe) = &self.probe
            && !endpoint_names.contains(probe)
        {
            return fail(format!("probe `{probe}` is not one of its named endpoints"));
        }
        for allowed in &self.allowed_requests {
            check_methods(Some(&allowed.methods))
                .map_err(|e| format!("connection type `{id}`: {e}"))?;
            check_path(&allowed.path).map_err(|e| format!("connection type `{id}`: {e}"))?;
            for (name, pattern) in &allowed.segments {
                check_pattern(pattern)
                    .map_err(|e| format!("connection type `{id}`: segment `{name}`: {e}"))?;
            }
            for name in url_template::placeholders(&allowed.path) {
                if !allowed.segments.contains_key(name) {
                    return fail(format!(
                        "allowed path `{}` uses `{{{name}}}`, which has no pattern",
                        allowed.path
                    ));
                }
            }
        }
        if let Some(limit) = &self.rate_limit
            && (limit.requests_per_second == 0 || limit.burst_size == 0)
        {
            return fail("a rate limit lets something through".into());
        }
        match (&self.rate_limit, &self.rate_limit_opt_out) {
            (Some(_), None) => {}
            (None, Some(why)) if !why.trim().is_empty() => {}
            _ => {
                return fail(
                    "declares a rateLimit, or a rateLimitOptOut saying why: exactly one".into(),
                );
            }
        }
        if let Some(hooks) = &self.hooks {
            if hooks.api != HOOK_API_VERSION {
                return fail(format!(
                    "hook API {} is not {HOOK_API_VERSION}, the one this runtara serves",
                    hooks.api
                ));
            }
            if (hooks.after_authorization || hooks.check_callback) && self.oauth.is_none() {
                return fail(
                    "afterAuthorization and checkCallback are hooks of an OAuth type".into(),
                );
            }
            if hooks.max_requests.is_some_and(|n| n == 0 || n > 16) {
                return fail("a hook makes 1 to 16 requests".into());
            }
        }
        if let Some(url) = &self.icon_url
            && !(url.starts_with("https://") && url.len() <= 2048)
        {
            return fail("iconUrl must be an https URL".into());
        }
        Ok(())
    }
}

/// Whether every case of `choose` is an `https` URL on a literal host (or
/// empty: no URL), and one is.
fn chooses_urls(choose: &ChooseValue) -> bool {
    let empty = BTreeSet::new();
    choose.cases.values().any(|case| !case.is_empty())
        && choose
            .cases
            .values()
            .chain(choose.otherwise.iter())
            .all(|case| {
                case.is_empty()
                    || (!case.contains(['{', '}'])
                        && check_url_template(case, &empty, &empty).is_ok())
            })
}

fn check_pattern(pattern: &str) -> Result<(), String> {
    if !(pattern.starts_with('^') && pattern.ends_with('$')) {
        return Err("a pattern is anchored with ^…$".into());
    }
    Regex::new(pattern).map(|_| ()).map_err(|e| e.to_string())
}

fn check_header_name(name: &str) -> Result<(), String> {
    if HEADER_NAME.is_match(name) {
        Ok(())
    } else {
        Err(format!("`{name}` is not a header name"))
    }
}

fn check_methods(methods: Option<&[String]>) -> Result<(), String> {
    for method in methods.unwrap_or_default() {
        if !METHODS.contains(&method.as_str()) {
            return Err(format!("`{method}` is not a method"));
        }
    }
    Ok(())
}

fn check_path(path: &str) -> Result<(), String> {
    if !path.starts_with('/') || path.contains(['?', '#', '\\']) || path.contains("..") {
        return Err(format!("`{path}` is not a path"));
    }
    Ok(())
}

/// A URL template is `https://`, names a host of at least two literal
/// labels after any placeholder labels, uses only known values, and has no
/// user info, port, query or fragment; or starts with a store's address.
fn check_url_template(
    template: &str,
    names: &BTreeSet<&str>,
    origins: &BTreeSet<&str>,
) -> Result<(), String> {
    let segments = url_template::segments(template);
    if segments.iter().any(|segment| match segment {
        Segment::Literal(text) => text.contains('}'),
        Segment::Placeholder { name, closed } => !closed || name.contains('{'),
    }) {
        return Err("has an unbalanced brace".into());
    }
    for name in url_template::placeholders(template) {
        if !names.contains(name) {
            return Err(format!("uses `{{{name}}}`, which is no value"));
        }
    }
    if let Some(Segment::Placeholder { name, .. }) = segments.first()
        && origins.contains(name)
    {
        return Ok(());
    }
    let Some(rest) = template.strip_prefix("https://") else {
        return Err("must start with https:// (or a store's address)".into());
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains(['@', ':']) {
        return Err("may not carry user info or a port".into());
    }
    let labels: Vec<&str> = authority.split('.').collect();
    let literal_suffix = labels
        .iter()
        .rev()
        .take_while(|label| LITERAL_LABEL.is_match(label))
        .count();
    if literal_suffix < 2 {
        return Err("host must end in at least two literal labels".into());
    }
    if rest.contains(['?', '#']) {
        return Err("may not carry a query or fragment".into());
    }
    Ok(())
}

/// Whether `text` matches the anchored `pattern` (false for a pattern that
/// does not compile).
pub fn matches_pattern(pattern: &str, text: &str) -> bool {
    Regex::new(pattern).is_ok_and(|regex| regex.is_match(text))
}

/// A path matches an allowed request's path shape.
pub fn path_allowed(allowed: &AllowedRequest, method: &str, path: &str) -> bool {
    if !allowed.methods.iter().any(|m| m == method) {
        return false;
    }
    let Some(path) = path.strip_prefix('/') else {
        return false;
    };
    let shape: Vec<&str> = allowed.path.trim_start_matches('/').split('/').collect();
    let given: Vec<&str> = path.split('/').collect();
    if given.len() < shape.len() || (!allowed.prefix && given.len() != shape.len()) {
        return false;
    }
    shape.iter().zip(&given).all(|(shape, given)| {
        match shape.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
            Some(name) => allowed
                .segments
                .get(name)
                .and_then(|pattern| Regex::new(pattern).ok())
                .is_some_and(|pattern| pattern.is_match(given)),
            None => shape == given,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn zendesk() -> DeclaredConnectionType {
        serde_json::from_value(json!({
            "integrationId": "example_desk",
            "displayName": "Example Desk",
            "fields": [
                {"name": "subdomain", "displayName": "Subdomain"},
                {"name": "client_secret", "secret": true, "trim": true},
                {"name": "client_id", "trim": true}
            ],
            "values": [{"name": "account", "field": {
                "from": "subdomain",
                "steps": ["trim", "lowercase", {"stripPrefix": "https://"}, {"trimEnd": "/"}, {"stripSuffix": ".desk.example"}],
                "matches": "^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$",
                "error": "use the part before .desk.example",
                "required": true
            }}],
            "baseUrl": "https://{account}.desk.example",
            "secrets": [{"field": "client_secret", "clientSecret": null}],
            "clientCredentials": {
                "secretField": "client_secret",
                "tokenUrl": "https://{account}.desk.example/oauth/tokens",
                "body": "json",
                "bodyFields": [
                    {"name": "grant_type", "value": "client_credentials"},
                    {"name": "client_id", "value": "{client_id}"},
                    {"name": "client_secret", "value": "{secret}"}
                ],
                "headerPrefix": "Bearer ",
                "cacheKey": ["{account}", "{client_id}"]
            },
            "rateLimit": {"requestsPerSecond": 10, "burstSize": 20}
        }))
        .unwrap()
    }

    #[test]
    fn a_declaration_validates_and_renders_its_base_url() {
        let declared = zendesk();
        declared.validate().unwrap();
        assert_eq!(
            declared
                .base_url(&json!({"subdomain": " HTTPS://Acme.desk.example/ "}))
                .unwrap(),
            "https://acme.desk.example"
        );
        assert_eq!(
            declared
                .base_url(&json!({"subdomain": "evil.com/x"}))
                .unwrap_err(),
            "use the part before .desk.example"
        );
        assert!(declared.base_url(&json!({})).is_err());
    }

    #[test]
    fn a_template_must_name_its_host() {
        let mut declared = zendesk();
        declared.base_url = Some("https://{account}".into());
        assert!(
            declared
                .validate()
                .unwrap_err()
                .contains("two literal labels")
        );
        declared.base_url = Some("http://{account}.desk.example".into());
        assert!(declared.validate().is_err());
        declared.base_url = Some("https://{client_secret}.desk.example".into());
        assert!(declared.validate().unwrap_err().contains("no value"));
    }

    #[test]
    fn a_rendered_url_keeps_its_host() {
        let names = BTreeSet::new();
        assert!(
            check_rendered_url(
                "https://{a}.desk.example",
                "https://acme.desk.example/x",
                names.clone()
            )
            .is_ok()
        );
        assert!(
            check_rendered_url(
                "https://{a}.desk.example",
                "https://evil.com/x.desk.example",
                names.clone()
            )
            .is_err()
        );
        assert!(
            check_rendered_url(
                "https://{a}.desk.example",
                "https://a.b.desk.example",
                names.clone()
            )
            .is_ok()
        );
        assert!(
            check_rendered_url(
                "https://api.example.com/{p}",
                "https://api.example.com/x",
                names
            )
            .is_ok()
        );
    }

    #[test]
    fn a_store_address_is_normalized() {
        assert_eq!(
            store_origin(" HTTPS://Shop.Example.com/store/rest/V1/x ", "/rest").as_deref(),
            Some("https://shop.example.com/store")
        );
        assert_eq!(store_origin("ftp://x.com", "/rest"), None);
        assert_eq!(store_origin("https://x.com:99999", "/rest"), None);
    }

    #[test]
    fn choose_picks_a_case_or_fails() {
        let declared: DeclaredConnectionType = serde_json::from_value(json!({
            "integrationId": "example_pay",
            "displayName": "Example Pay",
            "rateLimitOptOut": "a test type",
            "fields": [{"name": "environment", "default": "\"production\"", "enumValues": ["production", "sandbox"]}],
            "values": [{"name": "host", "choose": {
                "from": "environment", "default": "production", "normalize": true,
                "cases": {"production": "https://api.pay.example", "sandbox": "https://sandbox.pay.example"}
            }}],
            "baseUrl": "{host}"
        }))
        .unwrap();
        declared.validate().unwrap();
        assert_eq!(
            declared.base_url(&json!({})).unwrap(),
            "https://api.pay.example"
        );
        assert_eq!(
            declared
                .base_url(&json!({"environment": " Sandbox "}))
                .unwrap(),
            "https://sandbox.pay.example"
        );
        assert!(declared.base_url(&json!({"environment": "evil"})).is_err());
        let mut open = declared.clone();
        let ValueExpr::Choose(choose) = &mut open.values[0].expr else {
            unreachable!()
        };
        choose.cases.insert("evil".into(), "https://{x}".into());
        assert!(open.validate().is_err(), "a case is a literal URL");
    }

    #[test]
    fn first_of_takes_the_first_value_and_fails_on_an_invalid_one() {
        let declared: DeclaredConnectionType = serde_json::from_value(json!({
            "integrationId": "example_site",
            "displayName": "Example Site",
            "rateLimitOptOut": "a test type",
            "fields": [{"name": "region"}, {"name": "site"}, {"name": "sender"}],
            "values": [
                {"name": "regional", "field": {"from": "region", "matches": "^[a-z]{2}$", "error": "bad region"}},
                {"name": "regional_url", "template": "https://{regional}.example.com"},
                {"name": "site_url", "template": "https://{site}.example.com"},
                {"name": "url", "firstOf": ["regional_url", "site_url"]},
                {"name": "tier", "choose": {"from": "site", "cases": {"big": "gold"}, "otherwise": "basic"}}
            ],
            "baseUrl": "{url}",
            "guestFields": ["sender"]
        }))
        .unwrap();
        declared.validate().unwrap();
        assert_eq!(
            declared
                .base_url(&json!({"region": "eu", "site": "acme"}))
                .unwrap(),
            "https://eu.example.com"
        );
        assert_eq!(
            declared.base_url(&json!({"site": "acme"})).unwrap(),
            "https://acme.example.com"
        );
        // An invalid region is not passed over for the site.
        assert_eq!(
            declared
                .base_url(&json!({"region": "EVIL", "site": "acme"}))
                .unwrap_err(),
            "bad region"
        );
        let env = declared.evaluate(&json!({"site": "small"}));
        assert_eq!(env.get("tier"), Some("basic"));
        let mut secret_guest = declared.clone();
        secret_guest.fields[2].secret = true;
        assert!(secret_guest.validate().unwrap_err().contains("guest field"));
    }

    #[test]
    fn an_allowed_request_matches_its_shape() {
        let allowed = AllowedRequest {
            methods: vec!["GET".into()],
            path: "/api/v2/tickets/{id}".into(),
            prefix: false,
            segments: BTreeMap::from([("id".into(), "^[0-9]+$".into())]),
        };
        assert!(path_allowed(&allowed, "GET", "/api/v2/tickets/12"));
        assert!(
            !path_allowed(&allowed, "get", "/api/v2/tickets/12"),
            "methods are as written"
        );
        assert!(!path_allowed(&allowed, "GET", "//api/v2/tickets/12"));
        assert!(!path_allowed(&allowed, "GET", "/api/v2/tickets/x"));
        assert!(!path_allowed(&allowed, "POST", "/api/v2/tickets/12"));
        assert!(!path_allowed(&allowed, "GET", "/api/v2/tickets/12/notes"));
    }

    fn blob_store() -> DeclaredConnectionType {
        serde_json::from_value(json!({
            "integrationId": "example_blobs",
            "displayName": "Example Blobs",
            "fields": [
                {"name": "account_name", "trim": true},
                {"name": "account_key", "secret": true, "trim": true},
                {"name": "endpoint", "optional": true}
            ],
            "values": [
                {"name": "account", "field": {
                    "from": "account_name", "steps": ["trim"],
                    "matches": "^[a-z0-9]{3,24}$", "required": true
                }},
                {"name": "endpoint_url", "field": {
                    "from": "endpoint", "steps": [{"storeOrigin": {}}]
                }},
                {"name": "public_url", "template": "https://{account}.blob.core.windows.net"},
                {"name": "blob_url", "firstOf": ["endpoint_url", "public_url"]}
            ],
            "baseUrl": "{blob_url}",
            "secrets": [{"field": "account_key", "targets": [
                {"inject": {"azureSharedKey": {"account": "{account}", "service": "blob", "presign": true}},
                 "methods": ["GET", "HEAD", "PUT", "DELETE"]},
                {"inject": {"azureSharedKey": {"account": "{account}", "service": "blob"}}}
            ]}],
            "rateLimitOptOut": "its limits are the account's"
        }))
        .unwrap()
    }

    #[test]
    fn a_storage_account_key_signs_requests() {
        let declared = blob_store();
        declared.validate().unwrap();
        assert!(declared.signs_requests());
        assert!(!zendesk().signs_requests());
        assert_eq!(
            declared.base_url(&json!({"account_name": "acme"})).unwrap(),
            "https://acme.blob.core.windows.net"
        );
        // An endpoint is taken whole, its path kept.
        assert_eq!(
            declared
                .base_url(&json!({
                    "account_name": "devstoreaccount1",
                    "endpoint": "http://127.0.0.1:10000/devstoreaccount1/"
                }))
                .unwrap(),
            "http://127.0.0.1:10000/devstoreaccount1"
        );
    }

    #[test]
    fn only_a_blob_target_with_methods_presigns() {
        let refusal = |change: &dyn Fn(&mut TargetSpec)| {
            let mut declared = blob_store();
            let SecretUsage::Targets(targets) = &mut declared.secrets[0].usage else {
                unreachable!()
            };
            change(&mut targets[0]);
            declared.validate().unwrap_err()
        };
        let azure = |account: &str, service: &str, presign: bool| InjectSpec::AzureSharedKey {
            account: account.into(),
            service: service.into(),
            presign,
        };
        assert!(refusal(&|t| t.methods = None).contains("names its methods"));
        assert!(refusal(&|t| t.methods = Some(vec!["POST".into()])).contains("names its methods"));
        assert!(refusal(&|t| t.inject = azure("{account}", "queue", true)).contains("only a blob"));
        assert!(
            refusal(&|t| t.inject = azure("{account}", "cosmos", false))
                .contains("no Azure service")
        );
        assert!(refusal(&|t| t.inject = azure("{nothing}", "blob", false)).contains("no value"));
        // A secret sent anywhere names no methods, so it cannot presign.
        let mut declared = blob_store();
        declared.secrets[0].usage = SecretUsage::Send(SendTo {
            url: None,
            inject: azure("{account}", "blob", true),
            any_path: false,
        });
        assert!(
            declared
                .validate()
                .unwrap_err()
                .contains("names its methods")
        );
    }

    #[test]
    fn oauth_default_token_ttl_seconds_must_be_positive() {
        let mut declared: DeclaredConnectionType = serde_json::from_value(json!({
            "integrationId": "example_ttl",
            "displayName": "Example TTL",
            "rateLimitOptOut": "a test type",
            "fields": [
                {"name": "client_id"},
                {"name": "client_secret", "secret": true}
            ],
            "baseUrl": "https://api.example.com",
            "secrets": [{"field": "client_secret", "clientSecret": null}],
            "oauth": {
                "authUrl": "https://auth.example.com/authorize",
                "tokenUrl": "https://auth.example.com/token",
                "defaultTokenTtlSeconds": 3600
            }
        }))
        .unwrap();
        declared.validate().unwrap();
        declared.oauth.as_mut().unwrap().default_token_ttl_seconds = Some(0);
        assert!(
            declared
                .validate()
                .unwrap_err()
                .contains("defaultTokenTtlSeconds")
        );
    }

    #[test]
    fn query_param_inject_spec_validates_in_send_targets_and_multi_secret() {
        // Single secret under `send`.
        let send_query: DeclaredConnectionType = serde_json::from_value(json!({
            "integrationId": "example_weather",
            "displayName": "Example Weather",
            "rateLimitOptOut": "a test type",
            "fields": [{"name": "api_key", "secret": true, "trim": true}],
            "baseUrl": "https://api.weather.example/v1",
            "secrets": [{"field": "api_key", "send": {"inject": {"query": {"name": "appid"}}}}]
        }))
        .unwrap();
        send_query.validate().unwrap();

        // Single secret under `targets`.
        let targets_query: DeclaredConnectionType = serde_json::from_value(json!({
            "integrationId": "example_maps",
            "displayName": "Example Maps",
            "rateLimitOptOut": "a test type",
            "fields": [{"name": "api_key", "secret": true, "trim": true}],
            "baseUrl": "https://maps.example.com",
            "secrets": [{
                "field": "api_key",
                "targets": [
                    {"paths": ["/geocode"], "inject": {"query": {"name": "key"}}},
                    {"paths": ["/places"], "inject": {"query": {"name": "api_key"}}}
                ]
            }]
        }))
        .unwrap();
        targets_query.validate().unwrap();

        // Multi-secret query injection (e.g., Trello key + token).
        let multi_query: DeclaredConnectionType = serde_json::from_value(json!({
            "integrationId": "example_boards",
            "displayName": "Example Boards",
            "rateLimitOptOut": "a test type",
            "fields": [
                {"name": "api_key", "secret": true, "trim": true},
                {"name": "api_token", "secret": true, "trim": true}
            ],
            "baseUrl": "https://api.boards.example/1",
            "secrets": [
                {"field": "api_key", "send": {"inject": {"query": {"name": "key"}}}},
                {"field": "api_token", "send": {"inject": {"query": {"name": "token"}}}}
            ]
        }))
        .unwrap();
        multi_query.validate().unwrap();

        // Invalid query parameter names fail validation.
        for bad_name in ["", "bad=name", "a&b", "a?b", "a#b", "with space"] {
            let bad: DeclaredConnectionType = serde_json::from_value(json!({
                "integrationId": "example_bad_query",
                "displayName": "Example Bad Query",
                "rateLimitOptOut": "a test type",
                "fields": [{"name": "api_key", "secret": true}],
                "baseUrl": "https://api.example.com",
                "secrets": [{"field": "api_key", "send": {"inject": {"query": {"name": bad_name}}}}]
            }))
            .unwrap();
            let err = bad.validate().unwrap_err();
            assert!(
                err.contains("query parameter"),
                "bad_name={bad_name:?}: {err}"
            );
        }
    }
}

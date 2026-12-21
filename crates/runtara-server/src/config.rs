mod runtime;

pub use runtime::{RuntimePoolConfig, ShutdownGrace};

use runtara_environment::execution_timeout::{
    DEFAULT_EXECUTION_TIMEOUT_SECS, ExecutionTimeoutPolicy, MAX_EXECUTION_TIMEOUT_SECS,
};
use std::sync::OnceLock;
use std::time::Duration;

const DEFAULT_MCP_ALLOWED_HOSTS: [&str; 3] = ["localhost", "127.0.0.1", "::1"];
const RUNTARA_MCP_ALLOWED_HOSTS_ENV: &str = "RUNTARA_MCP_ALLOWED_HOSTS";
const RUNTARA_MCP_SESSION_STORE_ENV: &str = "RUNTARA_MCP_SESSION_STORE";
const RUNTARA_MCP_SESSION_TTL_SECONDS_ENV: &str = "RUNTARA_MCP_SESSION_TTL_SECONDS";
const RUNTARA_DIRECT_WASM_COMPONENTS_DIR_ENV: &str = "RUNTARA_DIRECT_WASM_COMPONENTS_DIR";
const DEFAULT_MCP_SESSION_TTL_SECONDS: u64 = 86_400;
const RUNTARA_DEFAULT_EXECUTION_TIMEOUT_SECS_ENV: &str = "RUNTARA_DEFAULT_EXECUTION_TIMEOUT_SECS";
const RUNTARA_MAX_EXECUTION_TIMEOUT_SECS_ENV: &str = "RUNTARA_MAX_EXECUTION_TIMEOUT_SECS";

/// Global application configuration.
///
/// Loaded once at startup via [`Config::from_env`], then stored in a `OnceLock`.
/// All env-var parsing happens eagerly, so typos and invalid values fail fast.
#[derive(Debug, Clone)]
pub struct Config {
    /// Primary tenant ID for single-tenant or primary-pinned operation.
    /// `None` when running in primary-less multi-tenant mode
    /// (`RUNTARA_MULTI_TENANT=true` with `TENANT_ID` unset).
    pub tenant_id: Option<String>,
    /// Whether primary-less multi-tenant mode is enabled
    /// (`RUNTARA_MULTI_TENANT=true`).
    pub multi_tenant: bool,
    /// Maximum number of concurrent workflow executions.
    pub max_concurrent_executions: usize,
    /// One bounded policy shared by workflow validation, the runtime client,
    /// and the embedded Environment.
    pub execution_timeout_policy: ExecutionTimeoutPolicy,
    /// Checkpoint TTL in hours.
    pub checkpoint_ttl_hours: u64,
    /// Whether adaptive rate limiting is enabled.
    pub adaptive_rate_limiting_enabled: bool,
    /// Whether automatic retry on HTTP 429 responses is enabled.
    pub auto_retry_on_429_enabled: bool,
    /// Maximum retry attempts for 429 responses.
    pub max_429_retries: u32,
    /// Maximum retry delay in milliseconds.
    pub max_retry_delay_ms: u64,
    /// Whether tenant database connections must not reach private, loopback
    /// or metadata addresses (`RUNTARA_DATABASE_CONNECTION_GUARD`,
    /// `enforce`/`off`; enforced by default).
    pub database_connection_guard: bool,
    /// The most database pools one tenant's connections may hold open at once
    /// (`DATABASE_TENANT_POOL_MAX`).
    pub database_tenant_pool_max: usize,
    /// Whether this process shares its Valkey with other tenants' processes,
    /// each confined by Valkey access rules to its own tenants' keys
    /// (`RUNTARA_VALKEY_TENANT_SCOPED`, default false). It then keeps every
    /// key it uses under a served tenant (managed session queues at
    /// `{tenant}:session:…`), and never touches the unscoped legacy keys or
    /// scans for other tenants' streams. It implies no legacy member keys.
    pub valkey_tenant_scoped: bool,
    /// Whether OAuth connections can use the callback that names no tenant,
    /// `/api/oauth/callback` (`RUNTARA_OAUTH_TENANTLESS_CALLBACK`, default
    /// true). New authorization-code connections are given it; connections
    /// made before keep their tenant's callback.
    pub oauth_tenantless_callback: bool,
    /// Whether OAuth flows started in the console are bound to the browser by
    /// a cookie (`RUNTARA_OAUTH_BROWSER_BINDING`, default true). Off, for a
    /// console on another origin than `PUBLIC_BASE_URL`, they wait for a
    /// member's confirmation instead.
    pub oauth_browser_binding: bool,
    /// Maximum pool connections per tenant database.
    pub database_max_connections: u32,
    /// Connection-pool tuning for the runtime database the embedded runtime
    /// owns. Parsed here so a malformed value stops the process before it
    /// opens a pool, rather than only disabling workflow execution.
    pub runtime_pool: RuntimePoolConfig,
    /// How long each stage of the shutdown drain waits.
    pub shutdown_grace: ShutdownGrace,
    /// Guard rails for caller-supplied raw SQL executed through `/v1/database`.
    pub raw_sql_guardrails: runtara_database::SqlGuardrails,
    /// Connection-pool tuning for per-connection tenant PostgreSQL pools.
    pub database_pool: runtara_database::PoolConfig,
    /// Max number of distinct tenant database pools kept warm (LRU cap).
    pub database_pool_cache_max: u64,
    /// Idle seconds before an unused tenant database pool is evicted.
    pub database_pool_cache_ttl_secs: u64,
    /// Directory containing per-agent WASM components (`runtara_agent_*.wasm`)
    /// and their descriptions, published as the server's component release.
    pub agent_components_dir: Option<std::path::PathBuf>,
    /// Directory containing prebuilt direct workflow stdlib/runtime components
    /// plus agent components. Defaults to `agent_components_dir`.
    pub direct_wasm_components_dir: Option<std::path::PathBuf>,
    /// Host or host:port authorities accepted by the MCP Streamable HTTP transport.
    pub mcp_allowed_hosts: Vec<String>,
    /// Backing store for MCP Streamable HTTP session recovery.
    pub mcp_session_store: McpSessionStore,
    /// TTL for externally persisted MCP session recovery state.
    pub mcp_session_ttl_seconds: u64,
    /// Skip the graceful drain on Ctrl+C / SIGTERM. Defaults to true in debug
    /// builds so `cargo run` exits promptly; production release builds keep
    /// the full drain unless `RUNTARA_DEV_MODE=true` is set explicitly.
    pub dev_mode: bool,
}

/// Backing store for MCP Streamable HTTP session recovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpSessionStore {
    /// Process-local in-memory session state only.
    Local,
    /// Valkey-backed recovery state with process-local live workers.
    Valkey,
}

impl McpSessionStore {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Valkey => "valkey",
        }
    }
}

/// Global configuration instance.
static CONFIG: OnceLock<Config> = OnceLock::new();

impl Config {
    /// Load configuration from environment variables.
    ///
    /// Required:
    /// - `TENANT_ID`: organization identifier
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    /// Load configuration using an explicit lookup function (allows tests to
    /// build a `Config` without mutating process-wide environment variables).
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let multi_tenant = parse_bool_from(
            "RUNTARA_MULTI_TENANT",
            get("RUNTARA_MULTI_TENANT").as_deref(),
            false,
        )?;
        let tenant_id = get("TENANT_ID").filter(|v| !v.trim().is_empty());
        if let Some(ref tenant_id) = tenant_id {
            // Valkey keys are `{tenant}:…`; a tenant naming a separator could
            // spell another tenant's key. Every tenant's id is checked the same
            // way when it is added ([`crate::tenants::valid_id`]).
            if !crate::tenants::valid_id(tenant_id) {
                return Err(ConfigError::InvalidValue(
                    "TENANT_ID",
                    format!("'{tenant_id}' is not 1 to 128 letters, digits, '-' or '_'"),
                ));
            }
        } else if !multi_tenant {
            return Err(ConfigError::Missing("TENANT_ID"));
        }
        let max_concurrent_executions: usize = parse_usize_from(
            "MAX_CONCURRENT_EXECUTIONS",
            get("MAX_CONCURRENT_EXECUTIONS").as_deref(),
            default_max_concurrent_executions(),
        )?;

        // The embedded runtime's pool and the shutdown drain are configured
        // here rather than at the point of use. Both used to be read much
        // later — the pool after the server had already booted, and the drain
        // after the environment had relaunched recovered instances — so a typo
        // in either produced a running server with no workflow engine, or a
        // crash loop through recovery, instead of a startup failure.
        let runtime_pool = RuntimePoolConfig::from_lookup(&get)?;
        let shutdown_grace = ShutdownGrace::from_lookup(&get)?;

        let checkpoint_ttl_hours: u64 = parse_u64_from(
            "CHECKPOINT_TTL_HOURS",
            get("CHECKPOINT_TTL_HOURS").as_deref(),
            48,
        )?;
        let adaptive_rate_limiting_enabled: bool = parse_bool_from(
            "ADAPTIVE_RATE_LIMITING",
            get("ADAPTIVE_RATE_LIMITING").as_deref(),
            true,
        )?;
        let auto_retry_on_429_enabled: bool = parse_bool_from(
            "AUTO_RETRY_ON_429",
            get("AUTO_RETRY_ON_429").as_deref(),
            true,
        )?;
        let max_429_retries: u32 =
            parse_u32_from("MAX_429_RETRIES", get("MAX_429_RETRIES").as_deref(), 3)?;
        let max_retry_delay_ms: u64 = parse_u64_from(
            "MAX_RETRY_DELAY_MS",
            get("MAX_RETRY_DELAY_MS").as_deref(),
            60_000,
        )?;
        let execution_timeout_policy = execution_timeout_policy_from_raw(
            get(RUNTARA_DEFAULT_EXECUTION_TIMEOUT_SECS_ENV).as_deref(),
            get(RUNTARA_MAX_EXECUTION_TIMEOUT_SECS_ENV).as_deref(),
        )?;

        let database_connection_guard = match get("RUNTARA_DATABASE_CONNECTION_GUARD")
            .map(|mode| mode.trim().to_ascii_lowercase())
            .as_deref()
        {
            None | Some("") => true,
            Some("enforce") => true,
            Some("off") => false,
            Some(_) => {
                return Err(ConfigError::Invalid(
                    "RUNTARA_DATABASE_CONNECTION_GUARD",
                    "must be enforce or off",
                ));
            }
        };
        let database_tenant_pool_max: usize = parse_usize_from(
            "DATABASE_TENANT_POOL_MAX",
            get("DATABASE_TENANT_POOL_MAX").as_deref(),
            16,
        )?;
        let valkey_tenant_scoped = parse_bool_from(
            "RUNTARA_VALKEY_TENANT_SCOPED",
            get("RUNTARA_VALKEY_TENANT_SCOPED").as_deref(),
            false,
        )?;
        let oauth_tenantless_callback = parse_bool_from(
            "RUNTARA_OAUTH_TENANTLESS_CALLBACK",
            get("RUNTARA_OAUTH_TENANTLESS_CALLBACK").as_deref(),
            true,
        )?;
        let oauth_browser_binding = parse_bool_from(
            "RUNTARA_OAUTH_BROWSER_BINDING",
            get("RUNTARA_OAUTH_BROWSER_BINDING").as_deref(),
            true,
        )?;
        let database_max_connections: u32 = parse_u32_from(
            "DATABASE_MAX_CONNECTIONS",
            get("DATABASE_MAX_CONNECTIONS").as_deref(),
            10,
        )?;

        // Per-connection pool tuning. `max_connections` defaults to
        // `DATABASE_MAX_CONNECTIONS` so the two knobs stay consistent; an idle
        // timeout / max lifetime of 0 disables that timeout.
        let database_pool = runtara_database::PoolConfig {
            max_connections: parse_u32_from(
                "DATABASE_POOL_MAX_CONNECTIONS",
                get("DATABASE_POOL_MAX_CONNECTIONS").as_deref(),
                database_max_connections,
            )?,
            min_connections: parse_u32_from(
                "DATABASE_POOL_MIN_CONNECTIONS",
                get("DATABASE_POOL_MIN_CONNECTIONS").as_deref(),
                runtara_database::DEFAULT_POOL_MIN_CONNECTIONS,
            )?,
            acquire_timeout: Duration::from_secs(parse_u64_from(
                "DATABASE_POOL_ACQUIRE_TIMEOUT_SECS",
                get("DATABASE_POOL_ACQUIRE_TIMEOUT_SECS").as_deref(),
                runtara_database::DEFAULT_POOL_ACQUIRE_TIMEOUT_SECS,
            )?),
            idle_timeout: secs_to_opt_duration(parse_u64_from(
                "DATABASE_POOL_IDLE_TIMEOUT_SECS",
                get("DATABASE_POOL_IDLE_TIMEOUT_SECS").as_deref(),
                runtara_database::DEFAULT_POOL_IDLE_TIMEOUT_SECS,
            )?),
            max_lifetime: secs_to_opt_duration(parse_u64_from(
                "DATABASE_POOL_MAX_LIFETIME_SECS",
                get("DATABASE_POOL_MAX_LIFETIME_SECS").as_deref(),
                runtara_database::DEFAULT_POOL_MAX_LIFETIME_SECS,
            )?),
            test_before_acquire: parse_bool_from(
                "DATABASE_POOL_TEST_BEFORE_ACQUIRE",
                get("DATABASE_POOL_TEST_BEFORE_ACQUIRE").as_deref(),
                runtara_database::DEFAULT_POOL_TEST_BEFORE_ACQUIRE,
            )?,
            ping_idle_after: secs_to_opt_duration(parse_u64_from(
                "DATABASE_POOL_PING_IDLE_AFTER_SECS",
                get("DATABASE_POOL_PING_IDLE_AFTER_SECS").as_deref(),
                runtara_database::DEFAULT_POOL_PING_IDLE_AFTER_SECS,
            )?),
            statement_cache_capacity: parse_usize_from(
                "DATABASE_POOL_STMT_CACHE",
                get("DATABASE_POOL_STMT_CACHE").as_deref(),
                runtara_database::DEFAULT_POOL_STATEMENT_CACHE_CAPACITY,
            )?,
        };
        let database_pool_cache_max: u64 = parse_u64_from(
            "DATABASE_POOL_CACHE_MAX",
            get("DATABASE_POOL_CACHE_MAX").as_deref(),
            256,
        )?;
        let database_pool_cache_ttl_secs: u64 = parse_u64_from(
            "DATABASE_POOL_CACHE_TTL_SECS",
            get("DATABASE_POOL_CACHE_TTL_SECS").as_deref(),
            900,
        )?;

        // Workflow raw-SQL guard rails. Zero/invalid values fail boot
        // (parse_positive_u64_from) — a knob is never "unset means unbounded".
        let instance_timeout_ms =
            u64::from(execution_timeout_policy.default_timeout().as_secs()).saturating_mul(1000);
        let raw_sql_guardrails = runtara_database::SqlGuardrails {
            statement_timeout_ms: clamp_statement_timeout_ms(
                parse_positive_u64_from(
                    "RUNTARA_RAW_SQL_STATEMENT_TIMEOUT_MS",
                    get("RUNTARA_RAW_SQL_STATEMENT_TIMEOUT_MS").as_deref(),
                    60_000,
                )?,
                instance_timeout_ms,
            ),
            max_rows: parse_positive_u64_from(
                "RUNTARA_RAW_SQL_MAX_ROWS",
                get("RUNTARA_RAW_SQL_MAX_ROWS").as_deref(),
                10_000,
            )?,
            max_response_bytes: parse_positive_u64_from(
                "RUNTARA_RAW_SQL_MAX_RESPONSE_BYTES",
                get("RUNTARA_RAW_SQL_MAX_RESPONSE_BYTES").as_deref(),
                64 * 1024 * 1024,
            )?,
        };

        let agent_components_dir = get("RUNTARA_AGENT_COMPONENTS_DIR")
            .filter(|s| !s.trim().is_empty())
            .map(std::path::PathBuf::from);
        // Workflows compile with the direct WASM emitter only, from the
        // release this server runs (see `agent_release`) unless an explicit
        // directory overrides it; without a release, from
        // `agent_components_dir`.
        let direct_wasm_components_dir = direct_wasm_components_dir_from_raw(
            get(RUNTARA_DIRECT_WASM_COMPONENTS_DIR_ENV).as_deref(),
            COMPONENT_RELEASE
                .get()
                .map(|release| release.dir.as_path())
                .or(agent_components_dir.as_deref()),
        );

        let mut mcp_allowed_hosts =
            mcp_allowed_hosts_from_raw(get(RUNTARA_MCP_ALLOWED_HOSTS_ENV).as_deref());
        for var in ["MCP_RESOURCE_BASE_URL", "MCP_RESOURCE_URI"] {
            if let Some(raw) = get(var)
                && let Some(host) = mcp_host_from_url(&raw)
            {
                push_unique(&mut mcp_allowed_hosts, host);
            }
        }
        let mcp_session_store =
            mcp_session_store_from_raw(get(RUNTARA_MCP_SESSION_STORE_ENV).as_deref())?;
        let mcp_session_ttl_seconds = parse_positive_u64_from(
            RUNTARA_MCP_SESSION_TTL_SECONDS_ENV,
            get(RUNTARA_MCP_SESSION_TTL_SECONDS_ENV).as_deref(),
            DEFAULT_MCP_SESSION_TTL_SECONDS,
        )?;

        if mcp_session_store == McpSessionStore::Valkey
            && get("VALKEY_HOST").is_none_or(|host| host.trim().is_empty())
        {
            return Err(ConfigError::MissingDependency {
                missing: "VALKEY_HOST",
                required_by: "RUNTARA_MCP_SESSION_STORE=valkey",
            });
        }

        let dev_mode: bool = parse_bool_from(
            "RUNTARA_DEV_MODE",
            get("RUNTARA_DEV_MODE").as_deref(),
            cfg!(debug_assertions),
        )?;

        Ok(Self {
            tenant_id,
            multi_tenant,
            max_concurrent_executions,
            execution_timeout_policy,
            checkpoint_ttl_hours,
            adaptive_rate_limiting_enabled,
            auto_retry_on_429_enabled,
            max_429_retries,
            max_retry_delay_ms,
            database_connection_guard,
            database_tenant_pool_max,
            valkey_tenant_scoped,
            oauth_tenantless_callback,
            oauth_browser_binding,
            database_max_connections,
            runtime_pool,
            shutdown_grace,
            raw_sql_guardrails,
            database_pool,
            database_pool_cache_max,
            database_pool_cache_ttl_secs,
            agent_components_dir,
            direct_wasm_components_dir,
            mcp_allowed_hosts,
            mcp_session_store,
            mcp_session_ttl_seconds,
            dev_mode,
        })
    }
}

/// Configuration errors.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// A required environment variable is missing.
    #[error("missing required environment variable: {0}")]
    Missing(&'static str),

    /// A required dependency environment variable is missing.
    #[error("missing required environment variable: {missing} ({required_by})")]
    MissingDependency {
        missing: &'static str,
        required_by: &'static str,
    },

    /// An environment variable has an invalid value.
    #[error("invalid value for {0}: {1}")]
    Invalid(&'static str, &'static str),

    /// An environment variable has an invalid value, with dynamic detail.
    #[error("invalid value for {0}: {1}")]
    InvalidValue(&'static str, String),
}

/// Parse the process-wide active-execution timeout policy without reading
/// mutable global state. Keeping the raw parser separate makes the bounds and
/// unit labels testable without racing other configuration tests.
fn execution_timeout_policy_from_raw(
    default_raw: Option<&str>,
    maximum_raw: Option<&str>,
) -> Result<ExecutionTimeoutPolicy, ConfigError> {
    let default_seconds = match default_raw {
        Some(value) => value.parse::<u32>().map_err(|_| {
            ConfigError::Invalid(
                RUNTARA_DEFAULT_EXECUTION_TIMEOUT_SECS_ENV,
                "must be a positive whole number of seconds",
            )
        })?,
        None => DEFAULT_EXECUTION_TIMEOUT_SECS,
    };
    let maximum_seconds = match maximum_raw {
        Some(value) => value.parse::<u32>().map_err(|_| {
            ConfigError::Invalid(
                RUNTARA_MAX_EXECUTION_TIMEOUT_SECS_ENV,
                "must be a positive whole number of seconds",
            )
        })?,
        None => MAX_EXECUTION_TIMEOUT_SECS,
    };

    ExecutionTimeoutPolicy::new(default_seconds, maximum_seconds).map_err(|error| {
        let name = if default_seconds > maximum_seconds {
            RUNTARA_DEFAULT_EXECUTION_TIMEOUT_SECS_ENV
        } else if maximum_seconds > MAX_EXECUTION_TIMEOUT_SECS {
            RUNTARA_MAX_EXECUTION_TIMEOUT_SECS_ENV
        } else {
            RUNTARA_DEFAULT_EXECUTION_TIMEOUT_SECS_ENV
        };
        ConfigError::InvalidValue(name, error.to_string())
    })
}

fn parse_bool_from(
    name: &'static str,
    raw: Option<&str>,
    default: bool,
) -> Result<bool, ConfigError> {
    match raw {
        Some(v) => parse_bool(v).ok_or(ConfigError::Invalid(
            name,
            "must be one of true/false/1/0/yes/no/on/off",
        )),
        None => Ok(default),
    }
}

/// The platform release workflows compile against: its name, the digest of
/// its index, and the directory it is materialized in for composition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComponentRelease {
    pub release: String,
    pub index: String,
    pub dir: std::path::PathBuf,
}

static COMPONENT_RELEASE: OnceLock<ComponentRelease> = OnceLock::new();

/// Record the release workflows compile against, before the config is
/// loaded. Set once, at boot.
pub fn install_component_release(release: ComponentRelease) {
    let _ = COMPONENT_RELEASE.set(release);
}

/// The release compilation reads its components from: `None` before boot,
/// and when `RUNTARA_DIRECT_WASM_COMPONENTS_DIR` overrides it.
pub fn compile_component_release() -> Option<&'static ComponentRelease> {
    let release = COMPONENT_RELEASE.get()?;
    (CONFIG.get()?.direct_wasm_components_dir.as_deref() == Some(release.dir.as_path()))
        .then_some(release)
}

fn parse_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn parse_u32_from(name: &'static str, raw: Option<&str>, default: u32) -> Result<u32, ConfigError> {
    match raw {
        Some(v) => v
            .parse()
            .map_err(|_| ConfigError::Invalid(name, "must be a non-negative integer")),
        None => Ok(default),
    }
}

fn parse_u64_from(name: &'static str, raw: Option<&str>, default: u64) -> Result<u64, ConfigError> {
    match raw {
        Some(v) => v
            .parse()
            .map_err(|_| ConfigError::Invalid(name, "must be a non-negative integer")),
        None => Ok(default),
    }
}

fn parse_positive_u64_from(
    name: &'static str,
    raw: Option<&str>,
    default: u64,
) -> Result<u64, ConfigError> {
    let value = parse_u64_from(name, raw, default)?;
    if value == 0 {
        return Err(ConfigError::Invalid(name, "must be a positive integer"));
    }
    Ok(value)
}

fn parse_usize_from(
    name: &'static str,
    raw: Option<&str>,
    default: usize,
) -> Result<usize, ConfigError> {
    match raw {
        Some(v) => v
            .parse()
            .map_err(|_| ConfigError::Invalid(name, "must be a non-negative integer")),
        None => Ok(default),
    }
}

/// Clamp the raw-SQL statement timeout strictly below the whole-instance
/// execution timeout: a statement that outlives the instance would keep
/// running on Postgres after the workflow is already SIGKILLed.
fn clamp_statement_timeout_ms(configured_ms: u64, instance_timeout_ms: u64) -> u64 {
    if configured_ms >= instance_timeout_ms {
        let clamped = instance_timeout_ms.saturating_sub(1).max(1);
        tracing::warn!(
            configured_ms,
            clamped_ms = clamped,
            "RUNTARA_RAW_SQL_STATEMENT_TIMEOUT_MS clamped below the instance execution timeout"
        );
        clamped
    } else {
        configured_ms
    }
}

/// Convert a seconds value into an optional `Duration`, treating `0` as "disabled".
fn secs_to_opt_duration(secs: u64) -> Option<Duration> {
    if secs == 0 {
        None
    } else {
        Some(Duration::from_secs(secs))
    }
}

fn mcp_session_store_from_raw(raw: Option<&str>) -> Result<McpSessionStore, ConfigError> {
    match raw.map(str::trim) {
        None => Ok(McpSessionStore::Valkey),
        Some("local") => Ok(McpSessionStore::Local),
        Some("valkey") => Ok(McpSessionStore::Valkey),
        Some(_) => Err(ConfigError::Invalid(
            RUNTARA_MCP_SESSION_STORE_ENV,
            "must be one of local/valkey",
        )),
    }
}

fn direct_wasm_components_dir_from_raw(
    direct_components_dir: Option<&str>,
    agent_components_dir: Option<&std::path::Path>,
) -> Option<std::path::PathBuf> {
    direct_components_dir
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| agent_components_dir.map(std::path::Path::to_path_buf))
}

fn mcp_allowed_hosts_from_raw(raw: Option<&str>) -> Vec<String> {
    let mut hosts: Vec<String> = DEFAULT_MCP_ALLOWED_HOSTS
        .iter()
        .map(|host| (*host).to_string())
        .collect();

    if let Some(raw) = raw {
        for host in raw
            .split(',')
            .map(str::trim)
            .filter(|host| !host.is_empty())
        {
            push_unique(&mut hosts, host.to_string());
        }
    }

    hosts
}

fn mcp_host_from_url(raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw.trim()).ok()?;
    let host = parsed.host_str()?;
    match parsed.port() {
        Some(port) => Some(format!("{host}:{port}")),
        None => Some(host.to_owned()),
    }
}

fn push_unique(values: &mut Vec<String>, value: String) {
    if !values.iter().any(|existing| existing == &value) {
        values.push(value);
    }
}

/// Initialize the global configuration. Must be called once at startup.
pub fn init(config: Config) {
    CONFIG
        .set(config)
        .expect("Config can only be initialized once");
}

/// Get the global configuration.
pub fn get() -> &'static Config {
    CONFIG.get().expect("Config must be initialized before use")
}

/// The tag this process's compiles get: an image made under another reads as
/// stale and rebuilds.
pub fn workflow_lowering_tag() -> String {
    runtara_workflows::direct_lowering_tag()
}

/// Initialize the global configuration from an explicit [`Config`] if nothing
/// has initialized it yet. Safe to call concurrently from tests without
/// mutating process environment variables.
pub fn try_init_with(config: Config) {
    let _ = CONFIG.set(config);
}

/// Initialize the global configuration for a test using `overrides` layered over
/// the current process environment (without calling `std::env::set_var`).
pub fn init_with_overrides(overrides: &[(&str, &str)]) {
    if CONFIG.get().is_some() {
        return;
    }
    let config = Config::from_lookup(|key| {
        overrides
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| (*v).to_string())
            .or_else(|| std::env::var(key).ok())
    })
    .expect("test Config::from_lookup must succeed");
    let _ = CONFIG.set(config);
}

/// Initialize the global configuration for a unit test, if nothing has yet.
///
/// The global is a `OnceLock` shared by every test in this binary, so this
/// tolerates losing the race rather than panicking the way [`init`] does.
#[cfg(test)]
pub(crate) fn init_for_test() {
    if CONFIG.get().is_some() {
        return;
    }
    // Only fill what `from_env` requires and only when absent, without
    // mutating process-wide env vars.
    let config = Config::from_lookup(|key| {
        std::env::var(key).ok().or_else(|| match key {
            "TENANT_ID" => Some("test-tenant".to_string()),
            "VALKEY_HOST" => Some("127.0.0.1".to_string()),
            _ => None,
        })
    });
    if let Ok(config) = config {
        let _ = CONFIG.set(config);
    }
}

/// Get the global configuration if it has been initialized.
///
/// For code that can also run outside a booted server — unit tests, and
/// anything constructed before `init` — where panicking on an uninitialized
/// `OnceLock` would be worse than falling back to a default.
pub fn try_get() -> Option<&'static Config> {
    CONFIG.get()
}

/// The bounded active-execution timeout policy for this process.
///
/// Tests and standalone helpers that run before [`init`] use the same product
/// default as a standalone Environment rather than inventing an unbounded
/// fallback.
pub fn execution_timeout_policy() -> ExecutionTimeoutPolicy {
    try_get()
        .map(|config| config.execution_timeout_policy)
        .unwrap_or_default()
}

/// Every tenant this process serves now, the primary ([`try_tenant_id`]) first
/// when one is configured: the server database's tenants as they are, which
/// change while it runs ([`crate::tenants::LiveTenants`]).
pub fn served_tenants() -> std::sync::Arc<[String]> {
    match crate::tenants::live() {
        Some(live) => live.current(),
        None => match try_get().and_then(|c| c.tenant_id.clone()) {
            Some(primary) => std::sync::Arc::from([primary]),
            None => std::sync::Arc::from([]),
        },
    }
}

/// Whether this process serves `tenant` now. Requests and work for any other
/// tenant are refused.
pub fn is_served_tenant(tenant: &str) -> bool {
    match crate::tenants::live() {
        Some(live) => live.serves(tenant),
        None => try_get().is_some_and(|config| config.tenant_id.as_deref() == Some(tenant)),
    }
}

/// Whether this process has a configured primary tenant (`TENANT_ID`).
pub fn has_primary_tenant() -> bool {
    try_tenant_id().is_some()
}

/// Whether this process serves more than one tenant now.
pub fn serves_several_tenants() -> bool {
    match crate::tenants::live() {
        Some(live) => live.current().len() > 1,
        None => false,
    }
}

/// Whether requests must name a tenant explicitly rather than falling back to
/// a primary tenant: true when there is no primary tenant (`RUNTARA_MULTI_TENANT`
/// without `TENANT_ID`) or when more than one tenant is served.
pub fn requires_explicit_tenant() -> bool {
    !has_primary_tenant() || serves_several_tenants()
}

/// Get the configured primary tenant ID, or `None` when running in
/// primary-less multi-tenant mode or before [`init`].
pub fn try_tenant_id() -> Option<&'static str> {
    CONFIG.get().and_then(|c| c.tenant_id.as_deref())
}

/// The most runs in flight at once (`MAX_CONCURRENT_EXECUTIONS`), for the
/// whole process; a tenant's own limit ([`crate::limits`]) can only lower it.
pub fn max_concurrent_executions() -> usize {
    get().max_concurrent_executions
}

/// Admission ceiling used when `MAX_CONCURRENT_EXECUTIONS` is unset: twice
/// the runner limit (`RUNTARA_EXECUTOR_RUNNER_LIMIT`, as the runner reads it,
/// or its default), so admission is allowed the runs being placed plus a
/// queue of the same depth.
///
/// What runs at once is the runners' capacity, which the server is not told;
/// the runner limit is the bound it does set, on runs being placed at once.
/// Beyond about twice that a higher ceiling buys queue, not throughput,
/// because an admitted request holds its reservation from intake until it
/// terminates or parks: a ceiling far above what is placed shows up as 403s
/// with most of the budget sitting in `queued`. An invalid limit is refused
/// when the runner is configured; here it counts as the default.
fn default_max_concurrent_executions() -> usize {
    runtara_runner_executor::runner_limit_from_env()
        .unwrap_or(runtara_runner_executor::DEFAULT_RUNNER_LIMIT)
        .saturating_mul(2)
}

/// Get checkpoint TTL in hours.
pub fn checkpoint_ttl_hours() -> u64 {
    get().checkpoint_ttl_hours
}

/// Validate that Redis is configured for checkpoint storage.
pub fn validate_checkpoint_config() -> Result<(), String> {
    let valkey_host = std::env::var("VALKEY_HOST").ok();

    if valkey_host.is_none() {
        return Err(
            "VALKEY_HOST environment variable is required for checkpoint storage. \
            Redis/Valkey is now a required dependency for workflow execution."
                .to_string(),
        );
    }

    Ok(())
}

/// Check if adaptive rate limiting is enabled.
pub fn adaptive_rate_limiting_enabled() -> bool {
    get().adaptive_rate_limiting_enabled
}

/// Check if automatic retry on 429 is enabled.
pub fn auto_retry_on_429_enabled() -> bool {
    get().auto_retry_on_429_enabled
}

/// Get maximum retry attempts for 429 responses.
pub fn max_429_retries() -> u32 {
    get().max_429_retries
}

/// Get maximum retry delay in milliseconds.
pub fn max_retry_delay_ms() -> u64 {
    get().max_retry_delay_ms
}

/// Whether tenant database connections are refused private, loopback and
/// metadata addresses.
pub fn database_connection_guard() -> bool {
    get().database_connection_guard
}

/// Whether every Valkey key this process uses stays under a served tenant
/// (`RUNTARA_VALKEY_TENANT_SCOPED`). False before config is initialised.
pub fn valkey_tenant_scoped() -> bool {
    try_get().is_some_and(|config| config.valkey_tenant_scoped)
}

/// Whether a tenant is served only while its status record says it is
/// `ready` (`RUNTARA_AUTH_TENANT_STATUS=required`): a provisioning plane, such
/// as Runtara Cloud's customer plane, writes `runtara:tenant_status:{tenant}`.
/// Off by default, where nothing writes it.
pub fn tenant_status_required() -> bool {
    static REQUIRED: OnceLock<bool> = OnceLock::new();
    *REQUIRED.get_or_init(|| {
        std::env::var("RUNTARA_AUTH_TENANT_STATUS").is_ok_and(|value| value == "required")
    })
}

/// The most database pools one tenant's connections may hold open.
pub fn database_tenant_pool_max() -> usize {
    get().database_tenant_pool_max
}

/// Get the maximum number of connections for the object model database pool.
/// Connection-pool tuning for the embedded runtime's database.
pub fn runtime_pool_config() -> RuntimePoolConfig {
    get().runtime_pool
}

/// Grace periods for the two stages of the shutdown drain.
pub fn shutdown_grace() -> ShutdownGrace {
    get().shutdown_grace
}

pub fn database_max_connections() -> u32 {
    get().database_max_connections
}

/// Connection-pool tuning for per-connection tenant PostgreSQL pools.
pub fn database_pool_config() -> runtara_database::PoolConfig {
    get().database_pool.clone()
}

/// Maximum number of distinct tenant database pools kept warm (LRU cap).
pub fn database_pool_cache_max() -> u64 {
    get().database_pool_cache_max
}

/// Idle TTL after which an unused tenant database pool is evicted.
pub fn database_pool_cache_ttl() -> std::time::Duration {
    std::time::Duration::from_secs(get().database_pool_cache_ttl_secs)
}

/// Guard rails for caller-supplied raw SQL executed through `/v1/database`.
pub fn raw_sql_guardrails() -> runtara_database::SqlGuardrails {
    get().raw_sql_guardrails
}

/// Directory containing components used by direct WASM static composition.
pub fn direct_wasm_components_dir() -> Option<std::path::PathBuf> {
    get().direct_wasm_components_dir.clone()
}

/// Host or host:port authorities accepted by the MCP Streamable HTTP transport.
pub fn mcp_allowed_hosts() -> &'static [String] {
    &get().mcp_allowed_hosts
}

/// Backing store for MCP Streamable HTTP session recovery.
pub fn mcp_session_store() -> McpSessionStore {
    get().mcp_session_store
}

/// TTL for externally persisted MCP session recovery state.
pub fn mcp_session_ttl_seconds() -> u64 {
    get().mcp_session_ttl_seconds
}

/// Whether the server is running in development mode. When true, shutdown
/// skips the graceful execution/instance drain so Ctrl+C exits promptly.
pub fn dev_mode() -> bool {
    get().dev_mode
}

/// Whether source admission counting uses Valkey instead of the
/// `execution_admission_tenants` row, via `RUNTARA_VALKEY_ADMISSION`
/// (default on when a Valkey is configured).
///
/// The database keeps the durable reservation rows either way; this only
/// chooses where the bound is counted.
pub fn valkey_admission_enabled() -> bool {
    std::env::var("RUNTARA_VALKEY_ADMISSION")
        .map(|v| !matches!(v.trim(), "0" | "false" | "FALSE" | "no"))
        .unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The admission ceiling exists to bound work the runner will place, so
    /// it must stay anchored to the runner's own bound. These drifted apart
    /// once -- admission defaulted to `num_cpus * 32` while the runner ran
    /// `num_cpus * 4` -- and the 8x gap surfaced in production as 403s with
    /// most of the budget held by requests that were only queued.
    #[test]
    fn admission_default_tracks_the_runner_bound() {
        let runs = runtara_runner_executor::runner_limit_from_env()
            .unwrap_or(runtara_runner_executor::DEFAULT_RUNNER_LIMIT);
        let admission = default_max_concurrent_executions();

        assert_eq!(
            admission,
            runs * 2,
            "admission default must stay derived from the runner bound"
        );
        assert!(
            admission >= runs,
            "admission below the runner bound would starve the runner: \
             admission={admission} runs={runs}"
        );
    }

    #[test]
    fn parses_bool_values() {
        for v in ["true", "TRUE", "1", "yes", "YES", "on", "On"] {
            assert_eq!(parse_bool(v), Some(true), "{v:?} should be true");
        }
        for v in ["false", "0", "no", "off", "Off"] {
            assert_eq!(parse_bool(v), Some(false), "{v:?} should be false");
        }
        assert_eq!(parse_bool("nope"), None);
        assert_eq!(parse_bool(""), None);
    }

    #[test]
    fn parse_bool_or_returns_runtime_default_when_unset() {
        assert_eq!(parse_bool_from("TEST_FLAG", None, true).ok(), Some(true));
        assert_eq!(parse_bool_from("TEST_FLAG", None, false).ok(), Some(false));
    }

    #[test]
    fn statement_timeout_passes_through_below_instance_timeout() {
        assert_eq!(clamp_statement_timeout_ms(60_000, 300_000), 60_000);
    }

    #[test]
    fn statement_timeout_clamps_at_or_above_instance_timeout() {
        assert_eq!(clamp_statement_timeout_ms(300_000, 300_000), 299_999);
        assert_eq!(clamp_statement_timeout_ms(900_000, 300_000), 299_999);
        // Degenerate instance timeout never clamps to zero.
        assert_eq!(clamp_statement_timeout_ms(5, 1), 1);
    }

    #[test]
    fn raw_sql_knobs_reject_zero_and_garbage() {
        // parse_positive_u64_from is the parser for all three knobs: zero and
        // non-numeric values must fail boot, never mean "unbounded".
        let name = "RUNTARA_RAW_SQL_KNOB";
        assert!(parse_positive_u64_from(name, Some("0"), 10).is_err());
        assert!(parse_positive_u64_from(name, Some("ten"), 10).is_err());
        assert_eq!(parse_positive_u64_from(name, None, 10).unwrap(), 10);
    }

    #[test]
    fn execution_timeout_policy_uses_one_bounded_default() {
        let policy = execution_timeout_policy_from_raw(None, None).unwrap();

        assert_eq!(
            policy.default_timeout().as_secs(),
            DEFAULT_EXECUTION_TIMEOUT_SECS
        );
        assert_eq!(
            policy.maximum_timeout().as_secs(),
            MAX_EXECUTION_TIMEOUT_SECS
        );
    }

    #[test]
    fn execution_timeout_policy_rejects_invalid_and_unbounded_config() {
        assert!(execution_timeout_policy_from_raw(Some("0"), None).is_err());
        assert!(execution_timeout_policy_from_raw(Some("3601"), None).is_err());
        assert!(execution_timeout_policy_from_raw(Some("120"), Some("60")).is_err());
        assert!(execution_timeout_policy_from_raw(Some("120"), Some("3601")).is_err());
        assert!(execution_timeout_policy_from_raw(Some("one-minute"), None).is_err());

        let policy = execution_timeout_policy_from_raw(Some("120"), Some("300")).unwrap();
        assert_eq!(policy.default_timeout().as_secs(), 120);
        assert_eq!(policy.maximum_timeout().as_secs(), 300);
    }

    #[test]
    fn direct_wasm_components_dir_prefers_explicit_dir() {
        let agent_dir = std::path::Path::new("/opt/runtara/agents");

        assert_eq!(
            direct_wasm_components_dir_from_raw(Some("/tmp/direct-components"), Some(agent_dir)),
            Some(std::path::PathBuf::from("/tmp/direct-components"))
        );
    }

    #[test]
    fn direct_wasm_components_dir_falls_back_to_agent_dir() {
        let agent_dir = std::path::Path::new("/opt/runtara/agents");

        assert_eq!(
            direct_wasm_components_dir_from_raw(Some("  "), Some(agent_dir)),
            Some(agent_dir.to_path_buf())
        );
        assert_eq!(
            direct_wasm_components_dir_from_raw(None, Some(agent_dir)),
            Some(agent_dir.to_path_buf())
        );
    }

    #[test]
    fn mcp_allowed_hosts_default_to_loopback() {
        assert_eq!(
            mcp_allowed_hosts_from_raw(None),
            vec!["localhost", "127.0.0.1", "::1"]
        );
    }

    #[test]
    fn mcp_allowed_hosts_extend_loopback_from_csv() {
        assert_eq!(
            mcp_allowed_hosts_from_raw(Some(
                " runtara.example.com, staging.example.com:8443 ,, 127.0.0.1 "
            )),
            vec![
                "localhost",
                "127.0.0.1",
                "::1",
                "runtara.example.com",
                "staging.example.com:8443"
            ]
        );
    }

    #[test]
    fn mcp_host_from_url_extracts_host_and_explicit_port() {
        assert_eq!(
            mcp_host_from_url("https://mcp.example.com"),
            Some("mcp.example.com".to_string())
        );
        assert_eq!(
            mcp_host_from_url("https://mcp.example.com/mcp"),
            Some("mcp.example.com".to_string())
        );
        assert_eq!(
            mcp_host_from_url("https://mcp.example.com:8443/mcp"),
            Some("mcp.example.com:8443".to_string())
        );
        assert_eq!(mcp_host_from_url("not a url"), None);
    }

    #[test]
    fn mcp_session_store_defaults_to_valkey() {
        assert_eq!(
            mcp_session_store_from_raw(None).unwrap(),
            McpSessionStore::Valkey
        );
    }

    #[test]
    fn mcp_session_store_parses_valid_values() {
        assert_eq!(
            mcp_session_store_from_raw(Some("local")).unwrap(),
            McpSessionStore::Local
        );
        assert_eq!(
            mcp_session_store_from_raw(Some("valkey")).unwrap(),
            McpSessionStore::Valkey
        );
    }

    #[test]
    fn mcp_session_store_rejects_invalid_values() {
        assert!(mcp_session_store_from_raw(Some("redis")).is_err());
        assert!(mcp_session_store_from_raw(Some("")).is_err());
    }

    #[test]
    fn multi_tenant_mode_allows_absent_tenant_id_while_default_requires_it() {
        // Without TENANT_ID and without RUNTARA_MULTI_TENANT: Missing("TENANT_ID").
        let missing = Config::from_lookup(|k| match k {
            "VALKEY_HOST" => Some("127.0.0.1".to_string()),
            _ => None,
        });
        assert!(matches!(missing, Err(ConfigError::Missing("TENANT_ID"))));

        // With RUNTARA_MULTI_TENANT=true and no TENANT_ID: succeeds with None primary.
        let mt = Config::from_lookup(|k| match k {
            "VALKEY_HOST" => Some("127.0.0.1".to_string()),
            "RUNTARA_MULTI_TENANT" => Some("true".to_string()),
            _ => None,
        })
        .expect("multi-tenant config without TENANT_ID");
        assert_eq!(mt.tenant_id, None);
        assert!(mt.multi_tenant);

        // With RUNTARA_MULTI_TENANT=true and invalid TENANT_ID: still rejected.
        let bad = Config::from_lookup(|k| match k {
            "VALKEY_HOST" => Some("127.0.0.1".to_string()),
            "RUNTARA_MULTI_TENANT" => Some("true".to_string()),
            "TENANT_ID" => Some("bad:tenant".to_string()),
            _ => None,
        });
        assert!(matches!(
            bad,
            Err(ConfigError::InvalidValue("TENANT_ID", _))
        ));
    }
}

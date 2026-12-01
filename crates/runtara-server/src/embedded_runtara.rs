//! Embedded Runtara Core and Environment servers.
//!
//! This module provides functionality to start runtara-core and runtara-environment
//! embedded within the host application, eliminating the need for external services.
//!
//! Runtara uses its own dedicated PostgreSQL database, separate from the host application's
//! database. The connection is configured via `RUNTARA_DATABASE_URL`.
//!
//! ## Database Migrations
//!
//! Runtara migrations are run automatically via `runtara_environment::migrations::run()`.
//! This handles both core and environment migrations as a unified set.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use crate::config::{RuntimeOverrides, RuntimePoolConfig};
use runtara_core::persistence::Persistence;
use runtara_environment::execution_timeout::ExecutionTimeoutPolicy;
use runtara_environment::runtime::{DrainReport, EnvironmentRuntime};
use runtara_store_postgres::PostgresPersistence;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use tracing::{error, info, warn};

use crate::core_runtime::CoreRuntime;

/// Configuration for embedded Runtara servers.
pub struct EmbeddedRuntaraConfig {
    /// PostgreSQL connection pool for Runtara's dedicated database.
    pub pool: PgPool,
    /// Data directory for images and instance I/O.
    pub data_dir: PathBuf,
    /// Where to serve runtara-core's HTTP instance API, or `None` to not serve
    /// it. Workflows never use it: the runner reaches Core in-process. It is a
    /// test and debugging surface, and an instance registered through it is
    /// unknown to the Environment, which recovers it as orphaned.
    pub core_http_bind_addr: Option<SocketAddr>,
    /// Instance-runtime overrides supplied by the host (concurrency cap and
    /// shutdown grace). Unset fields preserve the runtime builder's defaults.
    /// They apply only to the HTTP instance API.
    pub core_overrides: RuntimeOverrides,
    /// Bounded active-execution timeout policy shared with the server runtime
    /// client and Environment lifecycle handlers.
    pub execution_timeout_policy: ExecutionTimeoutPolicy,
    /// Builds the workflow runner; `None` is the embedded engine.
    pub runner_factory: Option<runtara_environment::runner::RunnerFactory>,
    /// Where workflow artifacts are kept, shared by the image registry and
    /// the runner.
    pub artifacts: Arc<dyn runtara_environment::artifacts::ArtifactStore>,
}

/// Handle to the running embedded Runtara servers.
pub struct EmbeddedRuntara {
    /// Core's HTTP instance API, when it was asked for.
    core: Option<CoreRuntime>,
    environment: EnvironmentRuntime,
    #[allow(dead_code)]
    persistence: Arc<dyn Persistence>,
    /// The runtime database, which this process alone is given.
    pool: PgPool,
}

impl EmbeddedRuntara {
    /// Start embedded Runtara Core and Environment servers.
    ///
    /// This starts:
    /// - runtara-core (instance protocol for checkpoints, signals, events)
    /// - runtara-environment (management protocol for images, instances)
    ///
    /// Note: Migrations should be run before calling this via `run_migrations()`.
    #[allow(clippy::too_many_arguments)]
    pub async fn start(
        config: EmbeddedRuntaraConfig,
        trusted: Option<Arc<runtara_component_host::trusted::TrustedExecutor>>,
        instance_waits: Option<Arc<dyn runtara_component_host::InstanceWaitHost>>,
        control_host: Option<Arc<dyn runtara_component_host::control_host::ControlHost>>,
        connections: Arc<dyn runtara_component_host::ConnectionResolverHost>,
        database: Arc<dyn runtara_component_host::DatabaseHost>,
        outbound_http: Arc<dyn runtara_component_host::OutboundHttpHost>,
        event_observer: Option<Arc<dyn runtara_core::instance_handlers::InstanceEventObserver>>,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        info!("Starting embedded Runtara servers...");
        let pool = config.pool.clone();

        // Trusted pins, option B: record the installed trusted built-ins in
        // the approved history and hand the approved, non-revoked trusted pins
        // to the executor before anything can wake or recover a run, so a
        // parked run pinned to an earlier approved version keeps presigning on
        // wake or resume (on the installed bytes). Starts never use the
        // history; readiness stays installed-only.
        if let Some(trusted) = &trusted {
            runtara_environment::approved_builtins::ApprovedBuiltins::install_trusted(
                &config.pool,
                trusted,
            )
            .await?;
        }

        // Create shared persistence layer. The metrics sink is what turns
        // Core's terminal-state facts into OTLP workflow metrics; without it
        // Core still completes instances, it just reports nothing.
        let persistence: Arc<dyn Persistence> = Arc::new(
            PostgresPersistence::new(config.pool.clone())
                .with_metrics_sink(Arc::new(runtara_environment::metrics::OtlpMetricsSink)),
        );

        // Serve Core's HTTP instance API only when asked. Workflow guests never
        // connect to it: every runtime call is a host import satisfied
        // in-process by the runner.
        let core = match config.core_http_bind_addr {
            Some(core_http_addr) => {
                info!(addr = %core_http_addr, "Starting runtara-core instance API...");
                let mut core_builder = CoreRuntime::builder()
                    .persistence(persistence.clone())
                    .bind_addr(core_http_addr)
                    .apply_overrides(config.core_overrides);
                if let Some(observer) = event_observer.as_ref() {
                    core_builder = core_builder.event_observer(Arc::clone(observer));
                }
                let core = core_builder.build()?.start().await?;
                info!("✓ runtara-core instance API started on {}", core_http_addr);
                Some(core)
            }
            None => {
                info!(
                    "runtara-core instance API not served (set RUNTARA_CORE_INSTANCE_API=true to serve it)"
                );
                None
            }
        };

        // Create the workflow runner. Workflows are compiled to wasm32-wasip2
        // and executed on the embedded in-process engine; they reach core
        // through host imports, so no core address enters a guest.
        let parts = runtara_environment::runner::RunnerParts {
            persistence: persistence.clone(),
            event_observer,
            services: runtara_environment::runner::HostServices {
                trusted,
                control_host,
                instance_waits,
                connections: Some(connections),
                database: Some(database),
                outbound_http: Some(outbound_http),
            },
            artifacts: config.artifacts.clone(),
        };
        let runner: Arc<dyn runtara_environment::runner::Runner> =
            match config.runner_factory.as_ref() {
                Some(factory) => factory(parts),
                None => runtara_environment::runner::build_embedded_runner(parts),
            }
            .map_err(|e| anyhow::anyhow!("build workflow runner: {e}"))?;
        // Workflows compile to run on this runner: with the stdlib composed
        // in unless it links one into each run.
        let stdlib =
            crate::compile_executor::set_runner_links_stdlib(runner.links_workflow_stdlib());
        info!(
            runner_type = runner.runner_type(),
            stdlib = ?stdlib,
            "Workflow runner initialized"
        );
        // Compiles are placed with this runner, where they are placed at all:
        // the compiler is kept in the artifact store for its runner to fetch.
        if crate::compile_placed::installed() {
            let path = crate::compile_placed::configured()
                .ok_or_else(|| anyhow::anyhow!("the compiler to place is not configured"))?;
            let compiler = tokio::fs::read(&path)
                .await
                .map_err(|e| anyhow::anyhow!("read {}: {e}", path.display()))?;
            crate::compile_placed::runner_is_up(
                runner.clone(),
                config.artifacts.as_ref(),
                &compiler,
            )
            .await
            .map_err(|e| anyhow::anyhow!("place compiles with the runner: {e}"))?;
        }
        crate::agent_test_placed::runner_is_up(runner.clone(), config.artifacts.clone());
        crate::repl_placed::runner_is_up(runner.clone(), config.artifacts.clone());
        if crate::validation_placed::installed() {
            let path = crate::validation_placed::configured()
                .ok_or_else(|| anyhow::anyhow!("the validator to place is not configured"))?;
            let validator = tokio::fs::read(&path)
                .await
                .map_err(|e| anyhow::anyhow!("read {}: {e}", path.display()))?;
            crate::validation_placed::runner_is_up(
                runner.clone(),
                config.artifacts.as_ref(),
                &validator,
            )
            .await
            .map_err(|e| anyhow::anyhow!("place validations with the runner: {e}"))?;
        }

        // Start Environment. It owns the image registry, the instance
        // lifecycle and the durable launch queue; guests reach core through the
        // runner's host imports, so it needs no core address of its own.
        info!("Starting runtara-environment...");
        let environment = EnvironmentRuntime::builder()
            .pool(config.pool)
            .runner(runner)
            .core_persistence(persistence.clone())
            .data_dir(config.data_dir)
            .artifacts(config.artifacts)
            .execution_timeout_policy(config.execution_timeout_policy)
            .build()?
            .start()
            .await?;

        info!("✓ runtara-environment started (in-process)");

        Ok(Self {
            core,
            environment,
            persistence,
            pool,
        })
    }

    /// The runtime database's pool, for what the engine keeps there itself.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// The environment's shared handler state, for callers that drive it
    /// directly rather than over a socket.
    pub fn environment_state(&self) -> Arc<runtara_environment::handlers::EnvironmentHandlerState> {
        Arc::clone(self.environment.state())
    }

    /// Handle for installing the server's admission-release observer after
    /// Environment has started.
    ///
    /// The execution engine/outbox is built later in server startup, so this
    /// forwards Environment's shared holder rather than requiring a startup
    /// order inversion.
    pub fn launch_lifecycle_observers(
        &self,
    ) -> runtara_environment::launch_dispatcher::LaunchLifecycleObservers {
        self.environment.launch_lifecycle_observers()
    }

    /// Where Core's HTTP instance API is listening, if it is served.
    pub fn core_addr(&self) -> Option<SocketAddr> {
        self.core.as_ref().map(CoreRuntime::bind_addr)
    }

    /// Check if the servers that were started are still running.
    pub fn is_running(&self) -> bool {
        self.core.as_ref().is_none_or(CoreRuntime::is_running) && self.environment.is_running()
    }

    /// Checkpoint-aware drain of active runners. Flips the drain flags,
    /// signals each in-flight instance to suspend at the next checkpoint, and
    /// force-stops any that don't reach one within `grace`. Safe to call
    /// before [`Self::shutdown`].
    ///
    /// When Core's instance API is served, its flag goes first, and the
    /// ordering is the point: it refuses new registrations while the instance
    /// server is *still serving*, so the instances already running can reach a
    /// checkpoint and suspend instead of being severed. Draining first and
    /// refusing afterwards would let a fresh instance register into a runtime
    /// that is on its way down.
    pub async fn drain(
        &self,
        grace: std::time::Duration,
    ) -> Result<DrainReport, Box<dyn std::error::Error + Send + Sync>> {
        if let Some(core) = &self.core {
            core.set_draining();
        }
        self.environment
            .drain(grace)
            .await
            .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { e.to_string().into() })
    }

    /// Gracefully shut down both servers.
    pub async fn shutdown(self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        info!("Shutting down embedded Runtara servers...");

        // Shutdown environment first (it depends on core)
        if let Err(e) = self.environment.shutdown().await {
            error!("Error shutting down runtara-environment: {}", e);
        }

        // Then shutdown core
        if let Some(core) = self.core
            && let Err(e) = core.shutdown().await
        {
            error!("Error shutting down runtara-core: {}", e);
        }

        info!("✓ Embedded Runtara servers shut down");
        Ok(())
    }
}

/// Run Runtara runtime database migrations (core + environment).
///
/// Runs against RUNTARA_DATABASE_URL (instances, containers, etc.).
/// Safe to run multiple times (idempotent).
pub async fn run_migrations(pool: &PgPool) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    info!("Running Runtara migrations...");
    runtara_environment::migrations::run(pool).await?;
    info!("✓ Runtara core/environment migrations completed");
    Ok(())
}

/// Create a connection pool for Runtara's dedicated database.
///
/// Reads the URL from `RUNTARA_DATABASE_URL`; the caller supplies the tuning so
/// every variable is parsed before anything opens a connection.
///
/// Every instance launch and every wake does several round trips on this pool,
/// so its size is a direct cap on how fast instances can be started and
/// resumed. The timeouts stay at sqlx's own defaults until a deployment
/// overrides them, so sizing this pool no longer means also accepting whatever
/// the driver happens to do about a connection that is idle, aged out, or
/// unavailable.
pub async fn create_runtara_pool(
    pool_config: RuntimePoolConfig,
) -> Result<Option<PgPool>, Box<dyn std::error::Error + Send + Sync>> {
    let database_url = match std::env::var("RUNTARA_DATABASE_URL") {
        Ok(url) => url,
        Err(_) => {
            info!("RUNTARA_DATABASE_URL not set - embedded Runtara disabled");
            return Ok(None);
        }
    };

    info!("Connecting to Runtara database...");
    // Shared by every tenant: work inside a tenant's scope (an authenticated
    // request) sees only that tenant's rows; everything else is the system path.
    let pool = runtara_store_postgres::tenant_scope::scoping(PgPoolOptions::new())
        .max_connections(pool_config.max_connections)
        .acquire_timeout(pool_config.acquire_timeout)
        .idle_timeout(pool_config.idle_timeout)
        .max_lifetime(pool_config.max_lifetime)
        .connect(&database_url)
        .await?;
    runtara_store_postgres::tenant_scope::require_row_security(&pool, "runtime").await?;
    runtara_store_postgres::tenant_scope::check_enum_index_use(&pool, "runtime").await;
    // Read back off the pool rather than echoing the request, so the line says
    // what this process is actually running with. `0` means the timeout is
    // disabled, the same way the environment variables spell it.
    let options = pool.options();
    info!(
        max_connections = options.get_max_connections(),
        acquire_timeout_secs = options.get_acquire_timeout().as_secs(),
        idle_timeout_secs = options.get_idle_timeout().map_or(0, |d| d.as_secs()),
        max_lifetime_secs = options.get_max_lifetime().map_or(0, |d| d.as_secs()),
        "✓ Connected to Runtara database"
    );

    Ok(Some(pool))
}

/// Start embedded Runtara server if enabled.
///
/// Returns the EmbeddedRuntara handle or None if disabled.
///
/// Environment variables:
/// - `RUNTARA_DATABASE_URL` (required) - PostgreSQL connection string for Runtara database
/// - `RUNTARA_EMBEDDED` (default: true) - Enable embedded server
/// - `RUNTARA_CORE_INSTANCE_API` (default: false) - Serve core's HTTP instance
///   API, a test and debugging surface that workflows never use
/// - `RUNTARA_CORE_HTTP_PORT` (default: 8003) - Loopback port for that API
/// - `DATA_DIR` (default: .data) - Directory for images and instance I/O
///
/// The server's instance-runtime variables (`RUNTARA_MAX_CONCURRENT_INSTANCES`,
/// `RUNTARA_CORE_SHUTDOWN_GRACE_MS`) are read here and applied to the runtime
/// builder. Unset values preserve the builder's defaults, so the cap stays
/// disabled unless a deployment asks for one. Both govern only the HTTP
/// instance API, so they have no effect while it is not served.
///
/// The runtime pool's tuning (`RUNTARA_RUNTIME_MAX_CONNECTIONS`,
/// `RUNTARA_RUNTIME_POOL_ACQUIRE_TIMEOUT_SECS`,
/// `RUNTARA_RUNTIME_POOL_IDLE_TIMEOUT_SECS`,
/// `RUNTARA_RUNTIME_POOL_MAX_LIFETIME_SECS`) comes from [`RuntimePoolConfig`],
/// already parsed at startup. It applies only to the pool this process opens.
/// `DATA_DIR` (default `.data`), made absolute: what it roots must not move
/// with the working directory.
pub fn data_dir() -> PathBuf {
    let data_dir_raw = std::env::var("DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(".data"));
    if data_dir_raw.is_absolute() {
        data_dir_raw
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(&data_dir_raw))
            .unwrap_or(data_dir_raw)
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn maybe_start_embedded(
    trusted: Option<Arc<runtara_component_host::trusted::TrustedExecutor>>,
    instance_waits: Option<Arc<dyn runtara_component_host::InstanceWaitHost>>,
    control_host: Option<Arc<dyn runtara_component_host::control_host::ControlHost>>,
    connections: Arc<dyn runtara_component_host::ConnectionResolverHost>,
    database: Arc<dyn runtara_component_host::DatabaseHost>,
    outbound_http: Arc<dyn runtara_component_host::OutboundHttpHost>,
    execution_timeout_policy: ExecutionTimeoutPolicy,
    event_observer: Option<Arc<dyn runtara_core::instance_handlers::InstanceEventObserver>>,
    options: crate::server::ServerOptions,
) -> Result<Option<EmbeddedRuntara>, Box<dyn std::error::Error + Send + Sync>> {
    let embedded_enabled = std::env::var("RUNTARA_EMBEDDED")
        .map(|v| v.to_lowercase() != "false" && v != "0")
        .unwrap_or(true); // Default to enabled

    if !embedded_enabled {
        info!("Embedded Runtara server disabled (RUNTARA_EMBEDDED=false)");
        return Ok(None);
    }

    // Read the server's instance-runtime overrides before opening the pool, so
    // a malformed value is caught before migrations run. It aborts the embedded
    // start, which the caller reports and survives without workflow execution —
    // the same treatment every other failure here gets. The pool's own tuning
    // is not read here at all: it is parsed in `config` at startup, because
    // "boots fine, executes nothing" is a worse answer to a typo than refusing
    // to start.
    let core_overrides = RuntimeOverrides::from_env()?;
    let core_instance_api = crate::config::core_instance_api_enabled()?;
    if !core_instance_api && core_overrides != RuntimeOverrides::default() {
        warn!(
            "RUNTARA_MAX_CONCURRENT_INSTANCES / RUNTARA_CORE_SHUTDOWN_GRACE_MS only apply to \
             runtara-core's HTTP instance API, which is not served (RUNTARA_CORE_INSTANCE_API); \
             they have no effect"
        );
    }
    let pool_config = crate::config::runtime_pool_config();

    // Create Runtara database pool
    let pool = match create_runtara_pool(pool_config).await? {
        Some(pool) => pool,
        None => return Ok(None),
    };

    // Run migrations
    run_migrations(&pool).await?;

    // Build configuration
    // HTTP port for runtara-core's instance API, when served (default: 8003).
    let core_http_port: u16 = std::env::var("RUNTARA_CORE_HTTP_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(8003);

    let data_dir = data_dir();
    info!(
        "Runtara data_dir: {:?} (was raw: {:?})",
        data_dir,
        std::env::var("DATA_DIR").unwrap_or_else(|_| ".data".to_string())
    );

    // Core's instance API binds loopback only, and only when asked for;
    // workflow guests run in-process and reach Core through host imports,
    // never over the network.
    let config = EmbeddedRuntaraConfig {
        pool,
        core_http_bind_addr: core_instance_api
            .then(|| SocketAddr::from(([127, 0, 0, 1], core_http_port))),
        core_overrides,
        execution_timeout_policy,
        artifacts: options.artifacts.unwrap_or_else(|| {
            Arc::new(runtara_environment::image_registry::default_artifact_store(
                &data_dir,
            ))
        }),
        runner_factory: options.runner_factory,
        data_dir,
    };

    let runtara = EmbeddedRuntara::start(
        config,
        trusted,
        instance_waits,
        control_host,
        connections,
        database,
        outbound_http,
        event_observer,
    )
    .await?;
    Ok(Some(runtara))
}

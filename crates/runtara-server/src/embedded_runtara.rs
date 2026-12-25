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

use std::path::PathBuf;
use std::sync::Arc;

use crate::config::RuntimePoolConfig;
use runtara_core::persistence::Persistence;
use runtara_environment::execution_timeout::ExecutionTimeoutPolicy;
use runtara_environment::runtime::{DrainReport, EnvironmentRuntime};
use runtara_store_postgres::PostgresPersistence;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use tracing::{error, info};

/// Configuration for embedded Runtara servers.
pub struct EmbeddedRuntaraConfig {
    /// PostgreSQL connection pool for Runtara's dedicated database.
    pub pool: PgPool,
    /// Data directory for images and instance I/O.
    pub data_dir: PathBuf,
    /// Bounded active-execution timeout policy shared with the server runtime
    /// client and Environment lifecycle handlers.
    pub execution_timeout_policy: ExecutionTimeoutPolicy,
    /// Builds the workflow runner, which places every run elsewhere.
    pub runner_factory: runtara_environment::runner::RunnerFactory,
    /// Where workflow artifacts are kept, shared by the image registry and
    /// the runner.
    pub artifacts: Arc<dyn runtara_environment::artifacts::ArtifactStore>,
}

/// Handle to the running embedded Runtara servers.
pub struct EmbeddedRuntara {
    environment: EnvironmentRuntime,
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
        presign: Option<Arc<dyn runtara_component_host::PresignHost>>,
        instance_waits: Option<Arc<dyn runtara_component_host::InstanceWaitHost>>,
        control_host: Option<Arc<dyn runtara_component_host::control_host::ControlHost>>,
        connections: Arc<dyn runtara_component_host::ConnectionResolverHost>,
        connection_scope: Option<Arc<dyn runtara_component_host::ConnectionScopeHost>>,
        database: Arc<dyn runtara_component_host::DatabaseHost>,
        sftp: Arc<dyn runtara_component_host::SftpHost>,
        blobs: Option<Arc<dyn runtara_component_host::BlobHost>>,
        outbound_http: Arc<dyn runtara_component_host::OutboundHttpHost>,
        event_observer: Option<Arc<dyn runtara_core::instance_handlers::InstanceEventObserver>>,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        info!("Starting embedded Runtara servers...");
        let pool = config.pool.clone();

        // Create shared persistence layer. The metrics sink is what turns
        // Core's terminal-state facts into OTLP workflow metrics; without it
        // Core still completes instances, it just reports nothing.
        let persistence: Arc<dyn Persistence> = Arc::new(
            PostgresPersistence::new(config.pool.clone())
                .with_metrics_sink(Arc::new(runtara_environment::metrics::OtlpMetricsSink)),
        );

        // Create the workflow runner. Workflows are compiled to wasm32-wasip2
        // and run on runners; they reach core through the workflow API this
        // process serves them, so no core address enters a guest.
        let parts = runtara_environment::runner::RunnerParts {
            persistence: persistence.clone(),
            event_observer,
            services: runtara_environment::runner::HostServices {
                presign,
                control_host,
                instance_waits,
                connections: Some(connections),
                connection_scope,
                database: Some(database),
                sftp: Some(sftp),
                blobs,
                outbound_http: Some(outbound_http),
                stream_limits: None,
            },
            artifacts: config.artifacts.clone(),
        };
        let runner: Arc<dyn runtara_environment::runner::Runner> =
            (config.runner_factory)(parts)
                .map_err(|e| anyhow::anyhow!("build workflow runner: {e}"))?;
        info!(
            runner_type = runner.runner_type(),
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
        crate::prewarm::runner_is_up(runner.clone());
        crate::connection_hooks_placed::runner_is_up(runner.clone());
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
        let pinned_artifacts: Vec<runtara_artifact_store::Digest> = [
            crate::compile_placed::digest(),
            crate::validation_placed::digest(),
        ]
        .into_iter()
        .flatten()
        .collect();
        info!("Starting runtara-environment...");
        let environment = EnvironmentRuntime::builder()
            .pool(config.pool)
            .runner(runner)
            .core_persistence(persistence.clone())
            .data_dir(config.data_dir)
            .artifacts(config.artifacts)
            .pinned_artifacts(pinned_artifacts)
            .execution_timeout_policy(config.execution_timeout_policy)
            .build()?
            .start()
            .await?;

        info!("✓ runtara-environment started (in-process)");

        Ok(Self { environment, pool })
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

    /// Check if the servers that were started are still running.
    pub fn is_running(&self) -> bool {
        self.environment.is_running()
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
    presign: Option<Arc<dyn runtara_component_host::PresignHost>>,
    instance_waits: Option<Arc<dyn runtara_component_host::InstanceWaitHost>>,
    control_host: Option<Arc<dyn runtara_component_host::control_host::ControlHost>>,
    connections: Arc<dyn runtara_component_host::ConnectionResolverHost>,
    connection_scope: Option<Arc<dyn runtara_component_host::ConnectionScopeHost>>,
    database: Arc<dyn runtara_component_host::DatabaseHost>,
    sftp: Arc<dyn runtara_component_host::SftpHost>,
    blobs: Option<Arc<dyn runtara_component_host::BlobHost>>,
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

    let pool_config = crate::config::runtime_pool_config();

    // Create Runtara database pool
    let pool = match create_runtara_pool(pool_config).await? {
        Some(pool) => pool,
        None => return Ok(None),
    };

    // Run migrations
    run_migrations(&pool).await?;

    // Build configuration
    let data_dir = data_dir();
    info!(
        "Runtara data_dir: {:?} (was raw: {:?})",
        data_dir,
        std::env::var("DATA_DIR").unwrap_or_else(|_| ".data".to_string())
    );

    let config = EmbeddedRuntaraConfig {
        pool,
        execution_timeout_policy,
        artifacts: options.artifacts.unwrap_or_else(|| {
            Arc::new(runtara_environment::image_registry::default_artifact_store(
                &data_dir,
            ))
        }),
        runner_factory: options
            .runner_factory
            .ok_or("no workflow runner: the server places every run on a runner")?,
        data_dir,
    };

    let runtara = EmbeddedRuntara::start(
        config,
        presign,
        instance_waits,
        control_host,
        connections,
        connection_scope,
        database,
        sftp,
        blobs,
        outbound_http,
        event_observer,
    )
    .await?;
    Ok(Some(runtara))
}

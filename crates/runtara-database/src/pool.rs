//! Connection pool configuration and bounded, single-flight per-tenant database pool manager.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use moka::future::Cache;
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

/// Default maximum number of connections per tenant PostgreSQL pool.
pub const DEFAULT_POOL_MAX_CONNECTIONS: u32 = 10;
/// Default minimum (warm) connections kept open per pool.
pub const DEFAULT_POOL_MIN_CONNECTIONS: u32 = 1;
/// Default acquire timeout (seconds).
pub const DEFAULT_POOL_ACQUIRE_TIMEOUT_SECS: u64 = 10;
/// Default idle timeout (seconds). Recycle below typical managed-Postgres / PgBouncer cutoff.
pub const DEFAULT_POOL_IDLE_TIMEOUT_SECS: u64 = 300;
/// Default max connection lifetime (seconds).
pub const DEFAULT_POOL_MAX_LIFETIME_SECS: u64 = 1800;
/// Default for the per-acquire liveness ping.
pub const DEFAULT_POOL_TEST_BEFORE_ACQUIRE: bool = false;
/// Default for pinging a connection that has sat idle this long (seconds) before handing it out.
/// A tenant's database is reached through seal, which ends an idle relayed session after a minute
/// with nothing moving; an idle connection's end is not seen until it is used.
pub const DEFAULT_POOL_PING_IDLE_AFTER_SECS: u64 = 10;
/// Default prepared-statement cache capacity per connection.
pub const DEFAULT_POOL_STATEMENT_CACHE_CAPACITY: usize = 100;

/// Default maximum number of distinct warm database pools cached across all tenants.
const DEFAULT_POOL_CACHE_CAPACITY: u64 = 256;
/// Default idle eviction TTL before an unused pool is closed.
const DEFAULT_POOL_CACHE_TTL: Duration = Duration::from_secs(900);
/// Default cap on pools a single tenant may hold open at once.
const DEFAULT_TENANT_POOL_MAX: usize = 16;
/// Short-lived negative cache TTL so repeated requests against a dead DB fast-fail.
const DEFAULT_FAILURE_TTL: Duration = Duration::from_secs(5);
const FAILURE_CACHE_CAPACITY: u64 = 1024;

/// Guard rails for caller-supplied SQL execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SqlGuardrails {
    pub statement_timeout_ms: u64,
    pub max_rows: u64,
    pub max_response_bytes: u64,
}

/// Connection-pool tuning for a tenant PostgreSQL database.
#[derive(Debug, Clone)]
pub struct PoolConfig {
    /// Maximum connections in the pool.
    pub max_connections: u32,
    /// Minimum (warm) connections the pool maintains.
    pub min_connections: u32,
    /// How long to wait for a free connection before erroring.
    pub acquire_timeout: Duration,
    /// Close a connection after it has been idle this long (`None` = never).
    pub idle_timeout: Option<Duration>,
    /// Close a connection after it has lived this long (`None` = never).
    pub max_lifetime: Option<Duration>,
    /// Ping a connection before handing it out.
    pub test_before_acquire: bool,
    /// Ping a connection before handing it out if it has been idle at least this long,
    /// and replace it if it does not answer (`None` = never).
    pub ping_idle_after: Option<Duration>,
    /// Per-connection prepared-statement cache capacity.
    pub statement_cache_capacity: usize,
}

impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            max_connections: DEFAULT_POOL_MAX_CONNECTIONS,
            min_connections: DEFAULT_POOL_MIN_CONNECTIONS,
            acquire_timeout: Duration::from_secs(DEFAULT_POOL_ACQUIRE_TIMEOUT_SECS),
            idle_timeout: Some(Duration::from_secs(DEFAULT_POOL_IDLE_TIMEOUT_SECS)),
            max_lifetime: Some(Duration::from_secs(DEFAULT_POOL_MAX_LIFETIME_SECS)),
            test_before_acquire: DEFAULT_POOL_TEST_BEFORE_ACQUIRE,
            ping_idle_after: Some(Duration::from_secs(DEFAULT_POOL_PING_IDLE_AFTER_SECS)),
            statement_cache_capacity: DEFAULT_POOL_STATEMENT_CACHE_CAPACITY,
        }
    }
}

/// Errors produced while opening or managing a tenant PostgreSQL pool.
#[derive(Debug, thiserror::Error)]
pub enum DatabasePoolError {
    #[error("invalid database URL: {0}")]
    InvalidUrl(String),
    #[error("database connection failed: {0}")]
    Connection(String),
}

/// Handle to a single tenant PostgreSQL connection pool.
#[derive(Debug, Clone)]
pub struct TenantDatabase {
    pool: PgPool,
}

impl TenantDatabase {
    /// Wrap an already-open [`PgPool`].
    pub fn from_pool(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Borrow the underlying [`PgPool`].
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Gracefully close the underlying pool.
    pub async fn close(&self) {
        self.pool.close().await;
    }

    /// Open a PostgreSQL pool with the given [`PoolConfig`].
    pub async fn connect_with_pool_config(
        database_url: &str,
        pool_config: &PoolConfig,
    ) -> Result<Self, DatabasePoolError> {
        let connect_options = database_url
            .parse::<PgConnectOptions>()
            .map_err(|e| DatabasePoolError::InvalidUrl(e.to_string()))?
            .application_name("runtara-database")
            .statement_cache_capacity(pool_config.statement_cache_capacity);

        let mut options = PgPoolOptions::new()
            .max_connections(pool_config.max_connections)
            .min_connections(pool_config.min_connections)
            .acquire_timeout(pool_config.acquire_timeout)
            .idle_timeout(pool_config.idle_timeout)
            .max_lifetime(pool_config.max_lifetime)
            .test_before_acquire(pool_config.test_before_acquire);

        // A connection that sat idle may have been ended under the pool (seal
        // ends an idle relayed session): ping it first, and a connection that
        // does not answer is replaced instead of failing the query it was for.
        if let (false, Some(after)) = (pool_config.test_before_acquire, pool_config.ping_idle_after)
        {
            options = options.before_acquire(move |connection, meta| {
                Box::pin(async move {
                    if meta.idle_for < after {
                        return Ok(true);
                    }
                    Ok(sqlx::Connection::ping(connection).await.is_ok())
                })
            });
        }

        let pool = options
            .connect_with(connect_options)
            .await
            .map_err(|e| DatabasePoolError::Connection(e.to_string()))?;

        Ok(Self::from_pool(pool))
    }

    /// Open a PostgreSQL pool using default [`PoolConfig`].
    pub async fn connect(database_url: &str) -> Result<Self, DatabasePoolError> {
        Self::connect_with_pool_config(database_url, &PoolConfig::default()).await
    }
}

/// Cache key for a built pool. Hashing keeps credentials out of the key and
/// makes URL/credential rotation transparent.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
enum PoolKey {
    Url { tenant: String, url: u64 },
}

fn hash_url(url: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut hasher);
    hasher.finish()
}

fn build_cache(capacity: u64, ttl: Duration) -> Cache<PoolKey, Arc<TenantDatabase>> {
    Cache::builder()
        .max_capacity(capacity)
        .time_to_idle(ttl)
        .eviction_listener(|_key, db: Arc<TenantDatabase>, _cause| {
            let pool = db.pool().clone();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    pool.close().await;
                });
            }
        })
        .build()
}

fn build_failure_cache() -> Cache<PoolKey, String> {
    Cache::builder()
        .max_capacity(FAILURE_CACHE_CAPACITY)
        .time_to_live(DEFAULT_FAILURE_TTL)
        .build()
}

/// Aggregate connection-pool statistics across all cached tenant databases.
#[derive(Debug, Default, Clone, Copy)]
pub struct DatabasePoolStats {
    pub pools: u64,
    pub connections: u64,
    pub idle: u64,
    pub active: u64,
    pub capacity: u64,
}

#[derive(Debug)]
enum BuildError {
    Capacity(String),
    Connect(String),
}

struct BuildSlot<'a> {
    building: &'a Mutex<HashMap<String, usize>>,
    tenant: String,
}

impl Drop for BuildSlot<'_> {
    fn drop(&mut self) {
        let mut building = self.building.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = building.get_mut(&self.tenant) {
            *count -= 1;
            if *count == 0 {
                building.remove(&self.tenant);
            }
        }
    }
}

/// Bounded, single-flight, self-evicting cache of per-tenant [`TenantDatabase`] pools.
pub struct DatabasePoolManager {
    pools: Cache<PoolKey, Arc<TenantDatabase>>,
    pool_config: PoolConfig,
    failures: Cache<PoolKey, String>,
    tenant_pool_max: usize,
    building: Mutex<HashMap<String, usize>>,
}

impl Default for DatabasePoolManager {
    fn default() -> Self {
        Self::new()
    }
}

impl DatabasePoolManager {
    /// Create a pool manager with default cache bounds, pool tuning, and per-tenant cap.
    pub fn new() -> Self {
        Self {
            pools: build_cache(DEFAULT_POOL_CACHE_CAPACITY, DEFAULT_POOL_CACHE_TTL),
            pool_config: PoolConfig::default(),
            failures: build_failure_cache(),
            tenant_pool_max: DEFAULT_TENANT_POOL_MAX,
            building: Default::default(),
        }
    }

    /// Cap the pools one tenant's connections may hold open at once.
    pub fn with_tenant_pool_max(mut self, tenant_pool_max: usize) -> Self {
        self.tenant_pool_max = tenant_pool_max.max(1);
        self
    }

    /// Override the connection-pool tuning used for pools this manager builds.
    pub fn with_pool_config(mut self, pool_config: PoolConfig) -> Self {
        self.pool_config = pool_config;
        self
    }

    /// Override the pool-cache bounds (LRU cap and idle eviction TTL).
    pub fn with_cache_config(mut self, capacity: u64, ttl: Duration) -> Self {
        self.pools = build_cache(capacity, ttl);
        self
    }

    fn reserve_pool(&self, tenant: &str) -> Result<BuildSlot<'_>, String> {
        let mut building = self.building.lock().unwrap_or_else(|e| e.into_inner());
        let held = self
            .pools
            .iter()
            .filter(
                |(held, _)| matches!(held.as_ref(), PoolKey::Url { tenant: t, .. } if t == tenant),
            )
            .count();
        let pending = building.get(tenant).copied().unwrap_or(0);
        if held + pending >= self.tenant_pool_max {
            return Err(format!(
                "this tenant already holds {} database connection pools, the limit \
                 (DATABASE_TENANT_POOL_MAX); unused ones close after they idle",
                held + pending
            ));
        }
        *building.entry(tenant.to_string()).or_default() += 1;
        Ok(BuildSlot {
            building: &self.building,
            tenant: tenant.to_string(),
        })
    }

    /// Return a cached [`TenantDatabase`] for `(tenant_id, database_url)`,
    /// opening and caching a new pool single-flight if none is present.
    pub async fn get_database_by_url(
        &self,
        tenant_id: &str,
        database_url: &str,
    ) -> Result<Arc<TenantDatabase>, DatabasePoolError> {
        let key = PoolKey::Url {
            tenant: tenant_id.to_string(),
            url: hash_url(database_url),
        };
        if let Some(cached_error) = self.failures.get(&key).await {
            tracing::debug!(key = ?key, "database pool in failure cooldown; fast-failing");
            return Err(DatabasePoolError::Connection(cached_error));
        }
        let pool_config = self.pool_config.clone();
        let log_key = key.clone();
        let slot = Mutex::new(None);
        let result = self
            .pools
            .try_get_with(key.clone(), async {
                let PoolKey::Url { tenant, .. } = &key;
                let reserved = self.reserve_pool(tenant).map_err(BuildError::Capacity)?;
                *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(reserved);
                let start = Instant::now();
                let res = TenantDatabase::connect_with_pool_config(database_url, &pool_config)
                    .await
                    .map(Arc::new);
                match &res {
                    Ok(_) => tracing::info!(
                        key = ?log_key,
                        elapsed_ms = start.elapsed().as_millis() as u64,
                        "built tenant database pool (cold connect)"
                    ),
                    Err(_) => tracing::warn!(
                        key = ?log_key,
                        "failed to build tenant database pool"
                    ),
                }
                res.map_err(|error| BuildError::Connect(error.to_string()))
            })
            .await;
        drop(slot);

        match result {
            Ok(db) => {
                self.pools.run_pending_tasks().await;
                Ok(db)
            }
            Err(error) => match error.as_ref() {
                BuildError::Capacity(message) => {
                    Err(DatabasePoolError::Connection(message.clone()))
                }
                BuildError::Connect(error) => {
                    let message = format!("failed to initialize database pool: {error}");
                    self.failures.insert(key, message.clone()).await;
                    Err(DatabasePoolError::Connection(message))
                }
            },
        }
    }

    /// Close all cached pools on graceful shutdown.
    pub async fn close_all(&self) {
        let dbs: Vec<Arc<TenantDatabase>> = self.pools.iter().map(|(_, v)| v).collect();
        self.pools.invalidate_all();
        for db in dbs {
            db.close().await;
        }
    }

    /// Snapshot aggregate connection-pool stats across all cached pools.
    pub fn pool_stats(&self) -> DatabasePoolStats {
        let mut stats = DatabasePoolStats::default();
        for (_key, db) in self.pools.iter() {
            let pool = db.pool();
            stats.pools += 1;
            stats.connections += pool.size() as u64;
            stats.idle += pool.num_idle() as u64;
        }
        stats.active = stats.connections.saturating_sub(stats.idle);
        stats.capacity = stats.pools * self.pool_config.max_connections as u64;
        stats
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_url_is_stable_and_distinct() {
        let a = "postgres://u:p@host:5432/db_a";
        let b = "postgres://u:p@host:5432/db_b";
        assert_eq!(hash_url(a), hash_url(a));
        assert_ne!(hash_url(a), hash_url(b));
    }

    #[tokio::test]
    async fn negative_cache_fast_fails_a_known_bad_pool() {
        let manager = DatabasePoolManager::new();
        let url = "postgres://user:pass@127.0.0.1:1/missing";
        let key = PoolKey::Url {
            tenant: "t".to_string(),
            url: hash_url(url),
        };
        manager
            .failures
            .insert(key, "connection refused".to_string())
            .await;
        manager.failures.run_pending_tasks().await;
        let err = manager
            .get_database_by_url("t", url)
            .await
            .expect_err("fast-fail from negative cache");
        assert!(err.to_string().contains("connection refused"), "{err}");
    }

    async fn silent_database() -> (tokio::net::TcpListener, impl Fn(&str) -> String) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        (listener, move |db: &str| {
            format!("postgres://u:p@127.0.0.1:{port}/{db}?sslmode=disable")
        })
    }

    fn quick_failing_manager() -> DatabasePoolManager {
        DatabasePoolManager::new()
            .with_tenant_pool_max(1)
            .with_pool_config(PoolConfig {
                acquire_timeout: Duration::from_millis(500),
                ..PoolConfig::default()
            })
    }

    #[tokio::test]
    async fn concurrent_requests_for_one_pool_share_one_slot() {
        let (listener, url) = silent_database().await;
        let held = tokio::spawn(async move {
            let mut sockets = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                sockets.push(socket);
            }
        });
        let manager = quick_failing_manager();
        let url = url("one");
        let (first, second, third) = tokio::join!(
            manager.get_database_by_url("t", &url),
            manager.get_database_by_url("t", &url),
            manager.get_database_by_url("t", &url),
        );
        for result in [first, second, third] {
            let error = result.expect_err("the silent database never answers");
            assert!(
                !error.to_string().contains("DATABASE_TENANT_POOL_MAX"),
                "{error}"
            );
        }
        held.abort();
    }

    #[tokio::test]
    async fn distinct_pools_respect_the_limit_and_a_refusal_is_not_remembered() {
        let (listener, url) = silent_database().await;
        let held = tokio::spawn(async move {
            let mut sockets = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                sockets.push(socket);
            }
        });
        let manager = quick_failing_manager();
        let (a, b) = (url("a"), url("b"));
        let first = manager.get_database_by_url("t", &a);
        let second = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            manager.get_database_by_url("t", &b).await
        };
        let (first, second) = tokio::join!(first, second);
        assert!(
            !first
                .err()
                .unwrap()
                .to_string()
                .contains("DATABASE_TENANT_POOL_MAX")
        );
        let refused = second.expect_err("the second pool is over the limit");
        assert!(
            refused.to_string().contains("DATABASE_TENANT_POOL_MAX"),
            "{refused}"
        );
        let retried = manager.get_database_by_url("t", &b).await.err().unwrap();
        assert!(
            !retried.to_string().contains("DATABASE_TENANT_POOL_MAX"),
            "{retried}"
        );
        held.abort();
    }

    #[test]
    fn concurrent_builds_cannot_overshoot_the_tenant_pool_limit() {
        let manager = DatabasePoolManager::new().with_tenant_pool_max(2);
        let first = manager.reserve_pool("t").expect("first slot");
        let _second = manager.reserve_pool("t").expect("second slot");
        let refused = manager
            .reserve_pool("t")
            .err()
            .expect("a third slot is refused");
        assert!(
            refused.to_string().contains("DATABASE_TENANT_POOL_MAX"),
            "{refused}"
        );
        assert!(manager.reserve_pool("other").is_ok());
        drop(first);
        assert!(manager.reserve_pool("t").is_ok());
    }
}

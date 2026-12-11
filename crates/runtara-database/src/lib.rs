//! Minimal native PostgreSQL execution crate for Runtara's `/v1/database` boundary.
//!
//! Provides hardened parameterized SQL execution (`query`, `execute`, `execute-batch`)
//! with read-only transaction enforcement, statement and operation timeouts, row/byte caps,
//! and bounded, single-flight per-tenant connection pooling.

pub mod database;
pub mod pool;

pub use database::DatabaseLimits;
pub use pool::{
    DEFAULT_POOL_ACQUIRE_TIMEOUT_SECS, DEFAULT_POOL_IDLE_TIMEOUT_SECS,
    DEFAULT_POOL_MAX_CONNECTIONS, DEFAULT_POOL_MAX_LIFETIME_SECS, DEFAULT_POOL_MIN_CONNECTIONS,
    DEFAULT_POOL_PING_IDLE_AFTER_SECS, DEFAULT_POOL_STATEMENT_CACHE_CAPACITY,
    DEFAULT_POOL_TEST_BEFORE_ACQUIRE, DatabasePoolError, DatabasePoolManager, DatabasePoolStats,
    PoolConfig, SqlGuardrails, TenantDatabase,
};

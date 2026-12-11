//! Rate Limit Tracking & Period Stats Service
//!
//! Records credential usage events to Redis counters and PostgreSQL, and
//! aggregates period statistics for connection listings.

use crate::types::{PeriodStatsDto, RateLimitEventType};
use redis::aio::ConnectionManager;
use sqlx::PgPool;
use std::collections::HashMap;

pub struct RateLimitService {
    redis_manager: Option<ConnectionManager>,
    db_pool: Option<PgPool>,
}

#[derive(Debug)]
pub enum ServiceError {
    DatabaseError(String),
}

/// Valkey key of a connection's token bucket. One Valkey may serve many
/// tenants, so the key names the connection's tenant.
pub fn rate_limit_key(tenant_id: &str, connection_id: &str) -> String {
    format!("{tenant_id}:rate_limit:{connection_id}")
}

/// Valkey key of a connection's learned (provider-reported) limit.
pub fn rate_limit_learned_key(tenant_id: &str, connection_id: &str) -> String {
    format!("{tenant_id}:rate_limit_learned:{connection_id}")
}

impl RateLimitService {
    /// Create service with database pool for period stats queries.
    pub fn with_db_pool(db_pool: PgPool) -> Self {
        Self {
            redis_manager: None,
            db_pool: Some(db_pool),
        }
    }

    /// Create service with both Redis connection manager and database pool.
    pub fn with_redis_manager_and_db_pool(
        redis_manager: Option<ConnectionManager>,
        db_pool: PgPool,
    ) -> Self {
        Self {
            redis_manager,
            db_pool: Some(db_pool),
        }
    }

    /// Record a credential request in both Redis (counters) and PostgreSQL (events).
    pub async fn record_credential_request(
        &self,
        connection_id: &str,
        tenant_id: &str,
        event_type: &RateLimitEventType,
        metadata: Option<serde_json::Value>,
    ) -> Result<(), ServiceError> {
        if let Err(e) = self.increment_call_counters(tenant_id, connection_id).await {
            tracing::warn!(
                connection_id = connection_id,
                error = %e,
                "Failed to increment rate limit counters in Redis"
            );
        }

        if let Err(e) = self
            .insert_rate_limit_event(connection_id, tenant_id, event_type, metadata)
            .await
        {
            tracing::warn!(
                connection_id = connection_id,
                error = ?e,
                "Failed to insert rate limit event"
            );
        }

        Ok(())
    }

    async fn increment_call_counters(
        &self,
        tenant_id: &str,
        connection_id: &str,
    ) -> Result<(), redis::RedisError> {
        let Some(mut conn) = self.redis_manager.clone() else {
            return Ok(());
        };

        let key = rate_limit_key(tenant_id, connection_id);
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;

        let mut pipe = redis::pipe();
        pipe.hincr(&key, "calls_window", 1i64);
        pipe.hincr(&key, "calls_total", 1i64);
        pipe.cmd("HSETNX").arg(&key).arg("window_start").arg(now_ms);

        let _: () = pipe.query_async(&mut conn).await?;
        Ok(())
    }

    async fn insert_rate_limit_event(
        &self,
        connection_id: &str,
        tenant_id: &str,
        event_type: &RateLimitEventType,
        metadata: Option<serde_json::Value>,
    ) -> Result<(), ServiceError> {
        let Some(ref pool) = self.db_pool else {
            return Ok(());
        };

        sqlx::query(
            r#"
            INSERT INTO rate_limit_events (tenant_id, connection_id, event_type, metadata)
            VALUES ($1, $2, $3, $4)
            "#,
        )
        .bind(tenant_id)
        .bind(connection_id)
        .bind(event_type.to_string())
        .bind(metadata)
        .execute(pool)
        .await
        .map_err(|e| ServiceError::DatabaseError(e.to_string()))?;

        Ok(())
    }

    /// Parse interval string (1h, 24h, 7d, 30d) to chrono::Duration.
    pub fn parse_interval(interval: &str) -> Result<chrono::Duration, ServiceError> {
        match interval.to_lowercase().as_str() {
            "1h" => Ok(chrono::Duration::hours(1)),
            "24h" => Ok(chrono::Duration::hours(24)),
            "7d" => Ok(chrono::Duration::days(7)),
            "30d" => Ok(chrono::Duration::days(30)),
            _ => Err(ServiceError::DatabaseError(format!(
                "Invalid interval '{}'. Supported values: 1h, 24h, 7d, 30d",
                interval
            ))),
        }
    }

    /// Get aggregated period stats for multiple connections in a single batch query.
    pub async fn get_period_stats_for_connections(
        &self,
        tenant_id: &str,
        connection_ids: &[String],
        interval: &str,
    ) -> Result<HashMap<String, PeriodStatsDto>, ServiceError> {
        if connection_ids.is_empty() {
            return Ok(HashMap::new());
        }

        let Some(ref pool) = self.db_pool else {
            return Ok(connection_ids
                .iter()
                .map(|id| {
                    (
                        id.clone(),
                        PeriodStatsDto {
                            interval: interval.to_string(),
                            total_requests: 0,
                            rate_limited_count: 0,
                            retry_count: 0,
                            rate_limited_percent: 0.0,
                        },
                    )
                })
                .collect());
        };

        let duration = Self::parse_interval(interval)?;
        let from_time = chrono::Utc::now() - duration;

        let rows = sqlx::query_as::<_, PeriodStatsRow>(
            r#"
            SELECT
                connection_id,
                COUNT(*) FILTER (WHERE event_type = 'request') as total_requests,
                COUNT(*) FILTER (WHERE event_type = 'rate_limited') as rate_limited_count,
                COUNT(*) FILTER (WHERE event_type = 'retry') as retry_count
            FROM rate_limit_events
            WHERE tenant_id = $1
              AND connection_id = ANY($2)
              AND created_at >= $3
            GROUP BY connection_id
            "#,
        )
        .bind(tenant_id)
        .bind(connection_ids)
        .bind(from_time)
        .fetch_all(pool)
        .await
        .map_err(|e| ServiceError::DatabaseError(e.to_string()))?;

        let mut result: HashMap<String, PeriodStatsDto> = rows
            .into_iter()
            .map(|row| {
                let rate_limited_percent = if row.total_requests > 0 {
                    (row.rate_limited_count as f64 / row.total_requests as f64) * 100.0
                } else {
                    0.0
                };
                (
                    row.connection_id,
                    PeriodStatsDto {
                        interval: interval.to_string(),
                        total_requests: row.total_requests,
                        rate_limited_count: row.rate_limited_count,
                        retry_count: row.retry_count,
                        rate_limited_percent,
                    },
                )
            })
            .collect();

        for id in connection_ids {
            result.entry(id.clone()).or_insert_with(|| PeriodStatsDto {
                interval: interval.to_string(),
                total_requests: 0,
                rate_limited_count: 0,
                retry_count: 0,
                rate_limited_percent: 0.0,
            });
        }

        Ok(result)
    }
}

#[derive(sqlx::FromRow)]
struct PeriodStatsRow {
    connection_id: String,
    total_requests: i64,
    rate_limited_count: i64,
    retry_count: i64,
}

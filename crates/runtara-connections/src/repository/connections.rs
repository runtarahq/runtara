//! Connection Repository
//!
//! Handles all database operations for connection management.
//!
//! SECURITY: This is the only layer that reads or writes `connection_parameters`
//! directly. Secrets are protected by seal alone: every secret among the
//! parameters is a sealed value's marker (see [`crate::sealed`]), and the
//! rest of the parameters, which are not secret, are stored as they are. A
//! write that would store a secret readable is refused here
//! ([`refuse_readable_secrets`]).
//!
//! SECURITY: Provides methods to explicitly exclude connection_parameters from queries

use std::collections::HashMap;

use crate::types::*;
use sqlx::PgPool;

/// The rotation guard of a stored refresh token, kept in the
/// `refresh_token_hash` column for the rotation's optimistic-concurrency
/// check: the SHA-256 (hex) of the token's sealed envelope. Each rotation
/// seals a new envelope, so the guard tells one stored token from the next.
/// A token that is not sealed has no guard: none is stored or used so.
pub fn refresh_token_guard(stored: &serde_json::Value) -> Option<String> {
    use sha2::{Digest, Sha256};
    crate::sealed::is_sealed(stored).then(|| {
        let envelope = stored[crate::sealed::SEALED_MARKER]["envelope"].to_string();
        hex::encode(Sha256::digest(envelope.as_bytes()))
    })
}

/// What `credential_format` records for parameters that hold no sealed
/// value. The name is the column's, from when such parameters were
/// encrypted as a whole; they are now stored as they are, and hold no
/// secret.
pub const FORMAT_CIPHER: &str = "cipher";
/// See [`FORMAT_CIPHER`]: each secret inside the parameters is sealed by seal.
pub const FORMAT_SEAL: &str = "seal";

/// Refuses parameters that would store a secret readable: a secret is stored
/// sealed or not at all. Each parameter the connection type treats as a
/// secret, the OAuth tokens, and the tokens held in a pending OAuth
/// confirmation must be absent, empty, or a sealed value's marker. The error
/// names the parameter, never its value.
pub fn refuse_readable_secrets(
    integration_id: &str,
    parameters: &serde_json::Value,
) -> Result<(), sqlx::Error> {
    match crate::sealed::policy::unsealed_secrets(integration_id, parameters)
        .into_iter()
        .next()
    {
        None => Ok(()),
        Some(field) => {
            tracing::error!(
                %integration_id, %field,
                "Refused to store connection parameters holding a secret that is not sealed"
            );
            Err(sqlx::Error::Encode(
                format!(
                    "`{field}` is a secret that is not sealed: a secret is stored sealed or not at all"
                )
                .into(),
            ))
        }
    }
}

/// Whether stored parameters are an envelope of the credential cipher
/// that releases before seal-only stored them in: `{"v", "alg", "kid", "nonce", "ct"}`.
/// Such a connection cannot be read; it is entered again.
fn is_cipher_envelope(stored: &serde_json::Value) -> bool {
    stored.as_object().is_some_and(|fields| {
        fields.get("v").is_some_and(serde_json::Value::is_number)
            && fields.get("alg").is_some_and(serde_json::Value::is_string)
            && fields.get("ct").is_some_and(serde_json::Value::is_string)
    })
}

/// The stored parameters of connection `id`, as they are read: refused if
/// they are a cipher envelope from before seal-only (see
/// [`is_cipher_envelope`]).
fn stored_parameters(
    id: &str,
    stored: Option<serde_json::Value>,
) -> Result<Option<serde_json::Value>, sqlx::Error> {
    match stored {
        Some(value) if is_cipher_envelope(&value) => {
            tracing::error!(
                connection_id = %id,
                "The connection's credentials were stored before seal-only and cannot be read"
            );
            Err(sqlx::Error::Decode(
                format!(
                    "connection {id} was stored before credentials were protected by seal \
                     alone, and cannot be read: enter its credentials again"
                )
                .into(),
            ))
        }
        other => Ok(other),
    }
}

/// The format of the parameters about to be stored: sealed if any secret in
/// them is a sealed value's marker (see [`crate::sealed`]).
fn credential_format(parameters: Option<&serde_json::Value>) -> &'static str {
    if parameters.is_some_and(crate::sealed::has_sealed_values) {
        FORMAT_SEAL
    } else {
        FORMAT_CIPHER
    }
}

/// Convert JSONB value from DB to RateLimitConfigDto
fn parse_rate_limit_config(value: Option<serde_json::Value>) -> Option<RateLimitConfigDto> {
    value.and_then(|v| serde_json::from_value(v).ok())
}

fn parse_tags(value: serde_json::Value) -> Vec<String> {
    serde_json::from_value(value).unwrap_or_default()
}

pub struct ConnectionRepository {
    pool: PgPool,
}

/// Server-derived values that may accompany a public versioned update but are
/// never accepted as unrestricted public request fields.
pub struct ConnectionUpdateValues<'a> {
    pub parameters: Option<&'a serde_json::Value>,
    pub status: Option<&'a ConnectionStatus>,
    pub default_for: Option<&'a [String]>,
}

impl ConnectionRepository {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// The type of connection `id`, to check parameters about to be written
    /// to it against. A type is set when a connection is created and never
    /// changes. `None` if there is no such connection: a write to it changes
    /// nothing.
    async fn stored_type(&self, id: &str, tenant_id: &str) -> Result<Option<String>, sqlx::Error> {
        let row: Option<(Option<String>,)> = sqlx::query_as(
            "SELECT integration_id FROM connection_data_entity WHERE id = $1 AND tenant_id = $2",
        )
        .bind(id)
        .bind(tenant_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(integration_id,)| integration_id.unwrap_or_default()))
    }

    /// [`refuse_readable_secrets`] for parameters about to be written to
    /// connection `id`, which exists already.
    async fn refuse_readable_secrets_of(
        &self,
        id: &str,
        tenant_id: &str,
        parameters: &serde_json::Value,
    ) -> Result<(), sqlx::Error> {
        match self.stored_type(id, tenant_id).await? {
            Some(integration_id) => refuse_readable_secrets(&integration_id, parameters),
            None => Ok(()),
        }
    }

    async fn default_for_map(
        &self,
        tenant_id: &str,
        connection_ids: &[String],
    ) -> Result<HashMap<String, Vec<String>>, sqlx::Error> {
        if connection_ids.is_empty() {
            return Ok(HashMap::new());
        }

        let rows = sqlx::query_as::<_, (String, String)>(
            r#"
            SELECT connection_id, default_for
            FROM connection_defaults
            WHERE tenant_id = $1 AND connection_id = ANY($2)
            ORDER BY default_for
            "#,
        )
        .bind(tenant_id)
        .bind(connection_ids)
        .fetch_all(&self.pool)
        .await?;

        let mut map: HashMap<String, Vec<String>> = HashMap::new();
        for (connection_id, default_for) in rows {
            map.entry(connection_id).or_default().push(default_for);
        }
        Ok(map)
    }

    async fn attach_default_for(
        &self,
        tenant_id: &str,
        connections: &mut [ConnectionDto],
    ) -> Result<(), sqlx::Error> {
        let ids: Vec<String> = connections.iter().map(|c| c.id.clone()).collect();
        let defaults = self.default_for_map(tenant_id, &ids).await?;
        for connection in connections {
            connection.default_for = defaults.get(&connection.id).cloned().unwrap_or_default();
        }
        Ok(())
    }

    /// Create a new connection
    pub async fn create(
        &self,
        request: &CreateConnectionRequest,
        tenant_id: &str,
        connection_id: &str,
        status: &ConnectionStatus,
        default_for: &[String],
    ) -> Result<(), sqlx::Error> {
        let rate_limit_json = request
            .rate_limit_config
            .as_ref()
            .and_then(|c| serde_json::to_value(c).ok());

        if let Some(parameters) = &request.connection_parameters {
            refuse_readable_secrets(
                request.integration_id.as_deref().unwrap_or_default(),
                parameters,
            )?;
        }

        let mut tx = self.pool.begin().await?;
        if request.is_default_file_storage == Some(true) {
            sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
                .bind(tenant_id)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                r#"
                UPDATE connection_data_entity
                SET is_default_file_storage = FALSE, updated_at = NOW()
                WHERE tenant_id = $1 AND is_default_file_storage = TRUE
                "#,
            )
            .bind(tenant_id)
            .execute(&mut *tx)
            .await?;
        }

        let tags_json = serde_json::to_value(request.tags.as_deref().unwrap_or(&[]))
            .unwrap_or_else(|_| serde_json::json!([]));
        sqlx::query(
            r#"
            INSERT INTO connection_data_entity
            (id, tenant_id, title, connection_subtype, connection_parameters, integration_id, valid_until, status, rate_limit_config, is_default_file_storage, credential_format, space_id, tags)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
            "#,
        )
        .bind(connection_id)
        .bind(tenant_id)
        .bind(&request.title)
        .bind(&request.connection_subtype)
        .bind(&request.connection_parameters)
        .bind(&request.integration_id)
        .bind(request.valid_until.as_ref().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok().map(|dt| dt.with_timezone(&chrono::Utc))))
        .bind(status.as_str())
        .bind(rate_limit_json.as_ref())
        .bind(request.is_default_file_storage.unwrap_or(false))
        .bind(credential_format(request.connection_parameters.as_ref()))
        .bind(request.space_id.as_deref())
        .bind(tags_json)
        .execute(&mut *tx)
        .await?;

        for operator_id in default_for {
            sqlx::query(
                r#"
                INSERT INTO connection_defaults (tenant_id, default_for, connection_id)
                VALUES ($1, $2, $3)
                ON CONFLICT (tenant_id, default_for)
                DO UPDATE SET connection_id = EXCLUDED.connection_id, updated_at = NOW()
                "#,
            )
            .bind(tenant_id)
            .bind(operator_id)
            .bind(connection_id)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        Ok(())
    }

    /// Check whether a connection title already exists for `tenant_id`.
    pub async fn title_exists(&self, tenant_id: &str, title: &str) -> Result<bool, sqlx::Error> {
        let exists: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM connection_data_entity WHERE tenant_id = $1 AND title = $2 LIMIT 1",
        )
        .bind(tenant_id)
        .bind(title)
        .fetch_optional(&self.pool)
        .await?;
        Ok(exists.is_some())
    }

    /// List all connections for a tenant with optional filters
    /// SECURITY: Explicitly excludes connection_parameters from SELECT
    pub async fn list(
        &self,
        tenant_id: &str,
        integration_id: Option<&str>,
        status: Option<&str>,
    ) -> Result<Vec<ConnectionDto>, sqlx::Error> {
        type Row = (
            String,
            String,
            chrono::DateTime<chrono::Utc>,
            Option<chrono::DateTime<chrono::Utc>>,
            chrono::DateTime<chrono::Utc>,
            String,
            Option<String>,
            Option<String>,
            String,
            Option<serde_json::Value>,
            bool,
            Option<String>,
            serde_json::Value,
        );

        // Build query with optional filters
        // SECURITY: Explicitly exclude connection_parameters from SELECT
        let mut query = String::from(
            r#"
            SELECT id, tenant_id, created_at, valid_until, updated_at, title,
                   connection_subtype, integration_id, status, rate_limit_config,
                   is_default_file_storage, space_id, tags
            FROM connection_data_entity
            WHERE tenant_id = $1
            "#,
        );

        let mut condition_strings = vec![];
        if integration_id.is_some() {
            condition_strings.push("integration_id = $2".to_string());
        }
        if status.is_some() {
            let param_idx = if integration_id.is_some() { 3 } else { 2 };
            condition_strings.push(format!("status = ${}", param_idx));
        }

        if !condition_strings.is_empty() {
            query.push_str(" AND ");
            query.push_str(&condition_strings.join(" AND "));
        }

        query.push_str(" ORDER BY created_at DESC");

        // Execute query
        let rows = if let Some(int_id) = integration_id {
            if let Some(status_val) = status {
                sqlx::query_as::<_, Row>(&query)
                    .bind(tenant_id)
                    .bind(int_id)
                    .bind(status_val)
                    .fetch_all(&self.pool)
                    .await?
            } else {
                sqlx::query_as::<_, Row>(&query)
                    .bind(tenant_id)
                    .bind(int_id)
                    .fetch_all(&self.pool)
                    .await?
            }
        } else if let Some(status_val) = status {
            sqlx::query_as::<_, Row>(&query)
                .bind(tenant_id)
                .bind(status_val)
                .fetch_all(&self.pool)
                .await?
        } else {
            sqlx::query_as::<_, Row>(&query)
                .bind(tenant_id)
                .fetch_all(&self.pool)
                .await?
        };

        let mut connections: Vec<ConnectionDto> = rows
            .into_iter()
            .map(
                |(
                    id,
                    tenant_id,
                    created_at,
                    valid_until,
                    updated_at,
                    title,
                    connection_subtype,
                    integration_id,
                    status,
                    rate_limit_config,
                    is_default_file_storage,
                    space_id,
                    tags,
                )| {
                    ConnectionDto {
                        id,
                        tenant_id,
                        created_at: created_at.to_rfc3339(),
                        valid_until: valid_until.map(|dt| dt.to_rfc3339()),
                        updated_at: updated_at.to_rfc3339(),
                        title,
                        connection_subtype,
                        resources: crate::resource_resolver::resources_for_integration(
                            integration_id.as_deref().unwrap_or_default(),
                        ),
                        integration_id,
                        status: ConnectionStatus::parse(&status),
                        rate_limit_config: parse_rate_limit_config(rate_limit_config),
                        rate_limit_stats: None,
                        is_default_file_storage,
                        default_for: Vec::new(),
                        edit_projection: None,
                        grant_state: None,
                        space_id,
                        tags: parse_tags(tags),
                        used_by: None,
                    }
                },
            )
            .collect();

        self.attach_default_for(tenant_id, &mut connections).await?;

        Ok(connections)
    }

    /// Get a connection by ID
    /// SECURITY: Explicitly excludes connection_parameters from SELECT
    pub async fn get_by_id(
        &self,
        id: &str,
        tenant_id: &str,
    ) -> Result<Option<ConnectionDto>, sqlx::Error> {
        let result = sqlx::query_as::<
            _,
            (
                String,
                String,
                chrono::DateTime<chrono::Utc>,
                Option<chrono::DateTime<chrono::Utc>>,
                chrono::DateTime<chrono::Utc>,
                String,
                Option<String>,
                Option<String>,
                String,
                Option<serde_json::Value>,
                bool,
                Option<String>,
                serde_json::Value,
            ),
        >(
            r#"
            SELECT id, tenant_id, created_at, valid_until, updated_at, title,
                   connection_subtype, integration_id, status, rate_limit_config,
                   is_default_file_storage, space_id, tags
            FROM connection_data_entity
            WHERE id = $1 AND tenant_id = $2
            "#,
        )
        .bind(id)
        .bind(tenant_id)
        .fetch_optional(&self.pool)
        .await?;

        let mut connection = result.map(
            |(
                id,
                tenant_id,
                created_at,
                valid_until,
                updated_at,
                title,
                connection_subtype,
                integration_id,
                status,
                rate_limit_config,
                is_default_file_storage,
                space_id,
                tags,
            )| {
                ConnectionDto {
                    id,
                    tenant_id,
                    created_at: created_at.to_rfc3339(),
                    valid_until: valid_until.map(|dt| dt.to_rfc3339()),
                    updated_at: updated_at.to_rfc3339(),
                    title,
                    connection_subtype,
                    resources: crate::resource_resolver::resources_for_integration(
                        integration_id.as_deref().unwrap_or_default(),
                    ),
                    integration_id,
                    status: ConnectionStatus::parse(&status),
                    rate_limit_config: parse_rate_limit_config(rate_limit_config),
                    rate_limit_stats: None,
                    is_default_file_storage,
                    default_for: Vec::new(),
                    edit_projection: None,
                    grant_state: None,
                    space_id,
                    tags: parse_tags(tags),
                    used_by: None,
                }
            },
        );

        if let Some(ref mut connection) = connection {
            self.attach_default_for(tenant_id, std::slice::from_mut(connection))
                .await?;
        }

        Ok(connection)
    }

    /// Update a connection with dynamic fields
    pub async fn update(
        &self,
        id: &str,
        tenant_id: &str,
        request: &UpdateConnectionRequest,
        values: ConnectionUpdateValues<'_>,
        expected_updated_at: &str,
    ) -> Result<u64, sqlx::Error> {
        // Build dynamic UPDATE query based on provided fields
        let mut updates = vec!["updated_at = NOW()".to_string()];
        let mut param_idx = 3;

        if request.title.is_some() {
            updates.push(format!("title = ${}", param_idx));
            param_idx += 1;
        }
        if values.parameters.is_some() {
            updates.push(format!("connection_parameters = ${}", param_idx));
            param_idx += 1;
            updates.push(format!("credential_format = ${}", param_idx));
            param_idx += 1;
        }
        if request.rate_limit_config.is_some() {
            updates.push(format!("rate_limit_config = ${}", param_idx));
            param_idx += 1;
        }
        if request.valid_until.is_some() {
            updates.push(format!("valid_until = ${}", param_idx));
            param_idx += 1;
        }
        if values.status.is_some() {
            updates.push(format!("status = ${}", param_idx));
            param_idx += 1;
        }
        if request.is_default_file_storage.is_some() {
            updates.push(format!("is_default_file_storage = ${}", param_idx));
            param_idx += 1;
        }
        if request.space_id.is_some() {
            updates.push(format!("space_id = ${}", param_idx));
            param_idx += 1;
        }
        if request.tags.is_some() {
            updates.push(format!("tags = ${}", param_idx));
            param_idx += 1;
        }

        let version_parameter = param_idx;
        let version_clause = format!(" AND updated_at = ${version_parameter}");
        let query_str = format!(
            "UPDATE connection_data_entity SET {} WHERE id = $1 AND tenant_id = $2{}",
            updates.join(", "),
            version_clause
        );

        if let Some(parameters) = values.parameters {
            self.refuse_readable_secrets_of(id, tenant_id, parameters)
                .await?;
        }

        // Execute update with dynamic bindings
        let mut query = sqlx::query(&query_str).bind(id).bind(tenant_id);

        if let Some(ref title) = request.title {
            query = query.bind(title);
        }
        if let Some(connection_parameters) = values.parameters {
            query = query
                .bind(connection_parameters)
                .bind(credential_format(values.parameters));
        }
        if let Some(ref rate_limit_config) = request.rate_limit_config {
            let json_value =
                serde_json::to_value(rate_limit_config).unwrap_or(serde_json::Value::Null);
            query = query.bind(json_value);
        }
        if let Some(ref valid_until) = request.valid_until {
            let parsed_dt = chrono::DateTime::parse_from_rfc3339(valid_until)
                .ok()
                .map(|dt| dt.with_timezone(&chrono::Utc));
            query = query.bind(parsed_dt);
        }
        if let Some(status) = values.status {
            query = query.bind(status.as_str());
        }
        if let Some(is_default) = request.is_default_file_storage {
            query = query.bind(is_default);
        }
        if let Some(ref space_id) = request.space_id {
            query = query.bind(space_id);
        }
        if let Some(ref tags) = request.tags {
            let tags_json = serde_json::to_value(tags).unwrap_or_else(|_| serde_json::json!([]));
            query = query.bind(tags_json);
        }
        let parsed = chrono::DateTime::parse_from_rfc3339(expected_updated_at)
            .map_err(|error| sqlx::Error::Encode(error.into()))?
            .with_timezone(&chrono::Utc);
        query = query.bind(parsed);

        let mut tx = self.pool.begin().await?;
        if request.is_default_file_storage == Some(true) {
            // Serialize the tenant-scoped singleton transition and keep it in
            // the same transaction as the optimistic row update.
            sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
                .bind(tenant_id)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                r#"
                UPDATE connection_data_entity
                SET is_default_file_storage = FALSE, updated_at = NOW()
                WHERE tenant_id = $1 AND id <> $2 AND is_default_file_storage = TRUE
                "#,
            )
            .bind(tenant_id)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        }

        let result = query.execute(&mut *tx).await?;
        if result.rows_affected() == 0 {
            tx.rollback().await?;
            return Ok(0);
        }

        if let Some(default_for) = values.default_for {
            sqlx::query(
                r#"
                DELETE FROM connection_defaults
                WHERE tenant_id = $1 AND connection_id = $2
                "#,
            )
            .bind(tenant_id)
            .bind(id)
            .execute(&mut *tx)
            .await?;
            for operator_id in default_for {
                sqlx::query(
                    r#"
                    INSERT INTO connection_defaults (tenant_id, default_for, connection_id)
                    VALUES ($1, $2, $3)
                    ON CONFLICT (tenant_id, default_for)
                    DO UPDATE SET connection_id = EXCLUDED.connection_id, updated_at = NOW()
                    "#,
                )
                .bind(tenant_id)
                .bind(operator_id)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            }
        }

        tx.commit().await?;
        Ok(result.rows_affected())
    }

    /// Delete a connection
    pub async fn delete(&self, id: &str, tenant_id: &str) -> Result<u64, sqlx::Error> {
        let result =
            sqlx::query("DELETE FROM connection_data_entity WHERE id = $1 AND tenant_id = $2")
                .bind(id)
                .bind(tenant_id)
                .execute(&self.pool)
                .await?;

        Ok(result.rows_affected())
    }

    /// Get connections by operator name
    /// Searches by integration_id (matching operator's supported integration_ids)
    /// SECURITY: Explicitly excludes connection_parameters from SELECT
    ///
    /// An empty `integration_ids` means "this agent accepts no integration" and
    /// always yields an empty list — never the tenant's whole connection set.
    /// The filter is the only thing scoping the result to the caller's agent,
    /// so dropping it (for any combination of the other filters) would leak
    /// every integration's connections into an unrelated agent's picker.
    pub async fn list_by_operator(
        &self,
        tenant_id: &str,
        integration_ids: &[String],
        status: Option<&str>,
    ) -> Result<Vec<ConnectionDto>, sqlx::Error> {
        // Fail closed before touching the DB: no ids, no rows.
        if integration_ids.is_empty() {
            return Ok(vec![]);
        }

        type Row = (
            String,
            String,
            chrono::DateTime<chrono::Utc>,
            Option<chrono::DateTime<chrono::Utc>>,
            chrono::DateTime<chrono::Utc>,
            String,
            Option<String>,
            Option<String>,
            String,
            Option<serde_json::Value>,
            bool,
            Option<String>,
            serde_json::Value,
        );

        // SECURITY: Explicitly exclude connection_parameters from SELECT
        let mut query = String::from(
            r#"
            SELECT id, tenant_id, created_at, valid_until, updated_at, title,
                   connection_subtype, integration_id, status, rate_limit_config,
                   is_default_file_storage, space_id, tags
            FROM connection_data_entity
            WHERE tenant_id = $1 AND integration_id = ANY($2)
            "#,
        );

        // Add optional status filter
        if status.is_some() {
            query.push_str(" AND status = $3");
        }

        query.push_str(" ORDER BY created_at DESC");

        let rows = if let Some(status_val) = status {
            sqlx::query_as::<_, Row>(&query)
                .bind(tenant_id)
                .bind(integration_ids)
                .bind(status_val)
                .fetch_all(&self.pool)
                .await?
        } else {
            sqlx::query_as::<_, Row>(&query)
                .bind(tenant_id)
                .bind(integration_ids)
                .fetch_all(&self.pool)
                .await?
        };

        let mut connections: Vec<ConnectionDto> = rows
            .into_iter()
            .map(
                |(
                    id,
                    tenant_id,
                    created_at,
                    valid_until,
                    updated_at,
                    title,
                    connection_subtype,
                    integration_id,
                    status,
                    rate_limit_config,
                    is_default_file_storage,
                    space_id,
                    tags,
                )| {
                    ConnectionDto {
                        id,
                        tenant_id,
                        created_at: created_at.to_rfc3339(),
                        valid_until: valid_until.map(|dt| dt.to_rfc3339()),
                        updated_at: updated_at.to_rfc3339(),
                        title,
                        connection_subtype,
                        resources: crate::resource_resolver::resources_for_integration(
                            integration_id.as_deref().unwrap_or_default(),
                        ),
                        integration_id,
                        status: ConnectionStatus::parse(&status),
                        rate_limit_config: parse_rate_limit_config(rate_limit_config),
                        rate_limit_stats: None,
                        is_default_file_storage,
                        default_for: Vec::new(),
                        edit_projection: None,
                        grant_state: None,
                        space_id,
                        tags: parse_tags(tags),
                        used_by: None,
                    }
                },
            )
            .collect();

        self.attach_default_for(tenant_id, &mut connections).await?;

        Ok(connections)
    }

    /// Check which connection IDs exist for a tenant
    /// Returns a set of IDs that exist in the database
    pub async fn get_existing_ids(
        &self,
        tenant_id: &str,
        connection_ids: &[String],
    ) -> Result<std::collections::HashSet<String>, sqlx::Error> {
        if connection_ids.is_empty() {
            return Ok(std::collections::HashSet::new());
        }

        let rows = sqlx::query_scalar::<_, String>(
            r#"
            SELECT id FROM connection_data_entity
            WHERE tenant_id = $1 AND id = ANY($2)
            "#,
        )
        .bind(tenant_id)
        .bind(connection_ids)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows.into_iter().collect())
    }

    /// Get a connection by ID INCLUDING connection_parameters
    ///
    /// SECURITY WARNING: This method returns sensitive credentials.
    /// Only use for internal runtime connection resolution (runtara-workflows).
    /// Never expose this data to external API consumers.
    pub async fn get_with_parameters(
        &self,
        id: &str,
        tenant_id: &str,
    ) -> Result<Option<ConnectionWithParameters>, sqlx::Error> {
        self.get_with_parameters_matching(id, tenant_id, None).await
    }

    /// Filter the authoritative row before unsealing its parameters. Ownership,
    /// type and credentials therefore come from the same database snapshot.
    pub async fn get_with_parameters_for_types(
        &self,
        id: &str,
        tenant_id: &str,
        allowed: &[String],
    ) -> Result<Option<ConnectionWithParameters>, sqlx::Error> {
        self.get_with_parameters_matching(id, tenant_id, Some(allowed))
            .await
    }

    async fn get_with_parameters_matching(
        &self,
        id: &str,
        tenant_id: &str,
        allowed: Option<&[String]>,
    ) -> Result<Option<ConnectionWithParameters>, sqlx::Error> {
        let result = sqlx::query_as::<
            _,
            (
                String,                    // id
                String,                    // tenant_id
                Option<String>,            // integration_id
                Option<String>,            // connection_subtype
                Option<serde_json::Value>, // connection_parameters
                Option<serde_json::Value>, // rate_limit_config
                String,                    // credential_format
            ),
        >(
            r#"
            SELECT id, tenant_id, integration_id, connection_subtype, connection_parameters, rate_limit_config, credential_format
            FROM connection_data_entity
            WHERE id = $1 AND tenant_id = $2
            "#,
        )
        .bind(id)
        .bind(tenant_id)
        .fetch_optional(&self.pool)
        .await?;

        result
            .filter(|row| {
                allowed.is_none_or(|types| row.2.as_ref().is_some_and(|kind| types.contains(kind)))
            })
            .map(
                |(
                    id,
                    tid,
                    integration_id,
                    connection_subtype,
                    connection_parameters,
                    rate_limit_config,
                    credential_format,
                )| {
                    let connection_parameters = stored_parameters(&id, connection_parameters)?;
                    Ok::<_, sqlx::Error>(ConnectionWithParameters {
                        id,
                        tenant_id: Some(tid),
                        integration_id,
                        connection_subtype,
                        connection_parameters,
                        rate_limit_config,
                        sealed: credential_format == FORMAT_SEAL,
                    })
                },
            )
            .transpose()
    }

    /// Get the connection id configured as the default for an agent/operator.
    pub async fn get_default_connection_id(
        &self,
        tenant_id: &str,
        default_for: &str,
    ) -> Result<Option<String>, sqlx::Error> {
        sqlx::query_scalar::<_, String>(
            r#"
            SELECT connection_id
            FROM connection_defaults
            WHERE tenant_id = $1 AND default_for = $2
            "#,
        )
        .bind(tenant_id)
        .bind(default_for)
        .fetch_optional(&self.pool)
        .await
    }

    /// Get the default connection for an agent/operator, including parameters.
    ///
    /// SECURITY WARNING: Returns sensitive credentials. Internal use only.
    pub async fn get_default_connection_with_parameters(
        &self,
        tenant_id: &str,
        default_for: &str,
    ) -> Result<Option<ConnectionWithParameters>, sqlx::Error> {
        let Some(connection_id) = self
            .get_default_connection_id(tenant_id, default_for)
            .await?
        else {
            return Ok(None);
        };

        self.get_with_parameters(&connection_id, tenant_id).await
    }

    /// Return all agent/operator ids this connection is default for.
    pub async fn list_defaults_for_connection(
        &self,
        tenant_id: &str,
        connection_id: &str,
    ) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar::<_, String>(
            r#"
            SELECT default_for
            FROM connection_defaults
            WHERE tenant_id = $1 AND connection_id = $2
            ORDER BY default_for
            "#,
        )
        .bind(tenant_id)
        .bind(connection_id)
        .fetch_all(&self.pool)
        .await
    }

    /// Replace all defaults assigned to a connection.
    ///
    /// Existing defaults for the requested operator ids are moved to this
    /// connection via the primary-key upsert.
    pub async fn replace_defaults_for_connection(
        &self,
        tenant_id: &str,
        connection_id: &str,
        default_for: &[String],
    ) -> Result<(), sqlx::Error> {
        let mut tx = self.pool.begin().await?;

        sqlx::query(
            r#"
            DELETE FROM connection_defaults
            WHERE tenant_id = $1 AND connection_id = $2
            "#,
        )
        .bind(tenant_id)
        .bind(connection_id)
        .execute(&mut *tx)
        .await?;

        for operator_id in default_for {
            sqlx::query(
                r#"
                INSERT INTO connection_defaults (tenant_id, default_for, connection_id)
                VALUES ($1, $2, $3)
                ON CONFLICT (tenant_id, default_for)
                DO UPDATE SET
                    connection_id = EXCLUDED.connection_id,
                    updated_at = NOW()
                "#,
            )
            .bind(tenant_id)
            .bind(operator_id)
            .bind(connection_id)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await
    }

    /// Update connection parameters and status atomically.
    /// Used by OAuth callback to store tokens and set status to ACTIVE.
    ///
    /// The rotation guard's `refresh_token_hash` is set to the hash of the
    /// refresh token written here. A new authorization starts a new chain: left
    /// at the old chain's hash, the guard would match no refresh token of the new
    /// one, and every rotation after a reconnect would be dropped by
    /// [`Self::persist_refreshed_oauth`]. Reset to `NULL` instead, it would let a
    /// refresh still running on the old chain overwrite the new tokens.
    pub async fn update_parameters_and_status(
        &self,
        id: &str,
        tenant_id: &str,
        parameters: &serde_json::Value,
        status: &str,
    ) -> Result<u64, sqlx::Error> {
        self.refuse_readable_secrets_of(id, tenant_id, parameters)
            .await?;
        let result = sqlx::query(
            r#"
            UPDATE connection_data_entity
            SET connection_parameters = $3,
                status = $4,
                refresh_token_hash = $5,
                credential_format = $6,
                updated_at = NOW()
            WHERE id = $1 AND tenant_id = $2
            "#,
        )
        .bind(id)
        .bind(tenant_id)
        .bind(parameters)
        .bind(status)
        .bind(
            parameters
                .get("refresh_token")
                .and_then(refresh_token_guard),
        )
        .bind(credential_format(Some(parameters)))
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// Every connection of `tenants` with `status`, as `(id, tenant_id)`.
    pub async fn list_with_status(
        &self,
        status: &str,
        tenants: &[String],
    ) -> Result<Vec<(String, String)>, sqlx::Error> {
        sqlx::query_as(
            "SELECT id, tenant_id FROM connection_data_entity WHERE status = $1 AND tenant_id = ANY($2)",
        )
        .bind(status)
        .bind(tenants)
        .fetch_all(&self.pool)
        .await
    }

    /// Update only the connection status (parameters untouched). Used to flip an
    /// authorization-code connection to `REQUIRES_RECONNECTION` when its OAuth
    /// grant is dead.
    pub async fn update_status(
        &self,
        id: &str,
        tenant_id: &str,
        status: &str,
    ) -> Result<u64, sqlx::Error> {
        let result = sqlx::query(
            r#"
            UPDATE connection_data_entity
            SET status = $3, updated_at = NOW()
            WHERE id = $1 AND tenant_id = $2
            "#,
        )
        .bind(id)
        .bind(tenant_id)
        .bind(status)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// Move a connection from `REQUIRES_RECONNECTION` back to `ACTIVE`, only
    /// while it still holds `parameters` (as read): the ones whose
    /// credentials were just accepted. A row whose parameters were edited
    /// since stays as it is, and so does a row in any other status.
    ///
    /// Returns the number of rows updated (`0` == nothing to restore).
    pub async fn restore_active_status(
        &self,
        id: &str,
        tenant_id: &str,
        parameters: &serde_json::Value,
    ) -> Result<u64, sqlx::Error> {
        self.set_status_while_holding(
            id,
            tenant_id,
            parameters,
            Some(ConnectionStatus::RequiresReconnection.as_str()),
            ConnectionStatus::Active.as_str(),
        )
        .await
    }

    /// Flip a connection to `REQUIRES_RECONNECTION`, only while it still
    /// holds `parameters` (as read): the ones just refused. A
    /// refusal of parameters the connection no longer holds says nothing
    /// about the ones it holds now.
    ///
    /// Returns the number of rows updated (`0` == the parameters changed).
    pub async fn flag_reconnection_status(
        &self,
        id: &str,
        tenant_id: &str,
        parameters: &serde_json::Value,
    ) -> Result<u64, sqlx::Error> {
        self.set_status_while_holding(
            id,
            tenant_id,
            parameters,
            None,
            ConnectionStatus::RequiresReconnection.as_str(),
        )
        .await
    }

    /// Set `status` while the row holds `parameters`, and is in `from` when
    /// one is given.
    ///
    /// The row is read and compared first; the update then lands only on the
    /// row as it was read, so an edit or another status write meanwhile wins.
    async fn set_status_while_holding(
        &self,
        id: &str,
        tenant_id: &str,
        parameters: &serde_json::Value,
        from: Option<&str>,
        status: &str,
    ) -> Result<u64, sqlx::Error> {
        let row: Option<(Option<serde_json::Value>, chrono::DateTime<chrono::Utc>)> =
            sqlx::query_as(
                r#"
                SELECT connection_parameters, updated_at FROM connection_data_entity
                WHERE id = $1 AND tenant_id = $2 AND ($3::text IS NULL OR status = $3)
                "#,
            )
            .bind(id)
            .bind(tenant_id)
            .bind(from)
            .fetch_optional(&self.pool)
            .await?;
        let Some((Some(stored), version)) = row else {
            return Ok(0);
        };
        if stored_parameters(id, Some(stored.clone()))?.as_ref() != Some(parameters) {
            return Ok(0);
        }
        let result = sqlx::query(
            r#"
            UPDATE connection_data_entity
            SET status = $4, updated_at = NOW()
            WHERE id = $1 AND tenant_id = $2 AND ($3::text IS NULL OR status = $3)
              AND connection_parameters = $5 AND updated_at = $6
            "#,
        )
        .bind(id)
        .bind(tenant_id)
        .bind(from)
        .bind(status)
        .bind(&stored)
        .bind(version)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// Persist tokens produced by an OAuth *refresh* (rotating providers), sealing
    /// the merged parameters. Unlike [`Self::update_parameters_and_status`] this
    /// leaves `status` untouched — a refresh is not a re-authorization.
    ///
    /// Optimistic-concurrency guard: the write only lands when the stored
    /// `refresh_token_hash` is still `NULL` (never rotated / legacy row) or equals
    /// `expected_hash` (the hash of the refresh token we refreshed from). If another
    /// process rotated concurrently the guard fails and `0` rows are affected, so the
    /// caller can adopt the winner's freshly-persisted token instead of clobbering it.
    ///
    /// Returns the number of rows updated (`0` == lost the optimistic race).
    pub async fn persist_refreshed_oauth(
        &self,
        id: &str,
        tenant_id: &str,
        parameters: &serde_json::Value,
        expected_hash: Option<&str>,
        new_hash: Option<&str>,
    ) -> Result<u64, sqlx::Error> {
        self.refuse_readable_secrets_of(id, tenant_id, parameters)
            .await?;
        let result = sqlx::query(
            r#"
            UPDATE connection_data_entity
            SET connection_parameters = $3,
                refresh_token_hash = $4,
                credential_format = $6,
                updated_at = NOW()
            WHERE id = $1 AND tenant_id = $2
              AND (refresh_token_hash IS NULL OR refresh_token_hash = $5)
            "#,
        )
        .bind(id)
        .bind(tenant_id)
        .bind(parameters)
        .bind(new_hash)
        .bind(expected_hash)
        .bind(credential_format(Some(parameters)))
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }
}

/// Internal struct for connection data including parameters
/// SECURITY: Only used for internal runtime connection resolution
#[derive(Debug)]
#[allow(dead_code)]
pub struct ConnectionWithParameters {
    pub id: String,
    pub tenant_id: Option<String>,
    pub integration_id: Option<String>,
    pub connection_subtype: Option<String>,
    pub connection_parameters: Option<serde_json::Value>,
    pub rate_limit_config: Option<serde_json::Value>,
    /// Whether the secrets among the parameters are sealed by seal: each is
    /// then a marker (see [`crate::sealed`]), not a value, and a request that
    /// uses them goes through seal.
    pub sealed: bool,
}

impl ConnectionWithParameters {
    /// Alias for connection_parameters (used by OAuth service)
    #[allow(dead_code)]
    pub fn parameters(&self) -> Option<&serde_json::Value> {
        self.connection_parameters.as_ref()
    }
}

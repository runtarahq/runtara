//! Valkey reads for the auth path: whether a tenant is ready to be served, where a
//! provisioning plane keeps that record (`RUNTARA_AUTH_TENANT_STATUS=required`).
//!
//! ```text
//! runtara:tenant_status:{tenant} -> { "state": "ready", "updated_at": "..." }
//! ```

use redis::AsyncCommands;
use redis::aio::ConnectionManager;

/// Failure reading the auth contract from Valkey. The auth middleware treats any error as
/// fail-closed; the distinction here is for logging/metrics, not policy.
#[derive(Debug, thiserror::Error)]
pub enum AuthzValkeyError {
    /// The command itself failed — Valkey unreachable, timeout, wrong type, etc.
    #[error("valkey command failed: {0}")]
    Redis(#[from] redis::RedisError),
    /// The record existed but did not match the contract. Treated as fail-closed.
    #[error("malformed record: {0}")]
    Parse(String),
}

/// The status record a provisioning plane keeps for `tenant`, outside the
/// tenant's own key prefix so a process confined to that prefix cannot rewrite
/// it: `{"state": "ready", ...}`.
pub fn tenant_status_key(tenant: &str) -> String {
    format!("runtara:tenant_status:{tenant}")
}

/// Whether `tenant`'s status record says it is `ready`. No record is not
/// ready; a record that is not the contract's JSON is an error.
pub async fn tenant_is_ready(
    manager: &ConnectionManager,
    tenant: &str,
) -> Result<bool, AuthzValkeyError> {
    let raw: Option<String> = manager.clone().get(tenant_status_key(tenant)).await?;
    raw.map_or(Ok(false), |raw| status_is_ready(&raw))
}

/// Whether a tenant status record says `ready`.
fn status_is_ready(raw: &str) -> Result<bool, AuthzValkeyError> {
    let record: serde_json::Value = serde_json::from_str(raw)
        .map_err(|_| AuthzValkeyError::Parse("tenant status is not JSON".into()))?;
    match record["state"].as_str() {
        Some(state) => Ok(state == "ready"),
        None => Err(AuthzValkeyError::Parse(
            "tenant status names no state".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_ready_status_is_served() {
        assert_eq!(tenant_status_key("t1"), "runtara:tenant_status:t1");
        let status =
            |state: &str| format!(r#"{{"state":"{state}","updated_at":"2026-10-29T12:00:00Z"}}"#);
        assert!(status_is_ready(&status("ready")).unwrap());
        for state in [
            "created",
            "provisioning",
            "suspended",
            "deleting",
            "deleted",
        ] {
            assert!(!status_is_ready(&status(state)).unwrap(), "{state}");
        }
        assert!(status_is_ready("not json").is_err());
        assert!(status_is_ready(r#"{"updated_at":"x"}"#).is_err());
    }
}

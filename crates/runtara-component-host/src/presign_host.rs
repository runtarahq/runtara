//! Host-side presigned URL generation for sealed storage connections.
//!
//! Ordinary storage agents call `POST /v1/connections/{id}/presign` and never
//! receive raw signing keys; the host delegates signing directly to seal.

use async_trait::async_trait;
use runtara_workflow_api::{PresignRequest, PresignResponse};

/// Category of failure returned by [`PresignHost::presign`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresignErrorKind {
    Invalid,
    Denied,
    Unavailable,
}

/// Failure returned by [`PresignHost::presign`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresignError {
    pub kind: PresignErrorKind,
    pub message: String,
}

impl PresignError {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self {
            kind: PresignErrorKind::Invalid,
            message: message.into(),
        }
    }

    pub fn denied(message: impl Into<String>) -> Self {
        Self {
            kind: PresignErrorKind::Denied,
            message: message.into(),
        }
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self {
            kind: PresignErrorKind::Unavailable,
            message: message.into(),
        }
    }
}

/// Generates time-limited presigned URLs for a tenant's sealed storage
/// connections without exposing credentials to guest components.
#[async_trait]
pub trait PresignHost: Send + Sync {
    async fn presign(
        &self,
        tenant_id: &str,
        connection_id: &str,
        request: PresignRequest,
    ) -> Result<PresignResponse, PresignError>;
}

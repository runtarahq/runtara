// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native host-mediated blob service behind `/v1/blobs/*`.
//!
//! All raw binary streaming (HTTP download/upload, S3 get/put, a blob's bytes
//! filled into an outbound request) executes on the engine host under this
//! trait so bytes never enter `runtara-run` WASM linear memory.

use std::sync::Arc;

use runtara_workflow_api::{
    ApiError, BlobFromHttpRequest, BlobFromHttpResponse, BlobFromS3Request, BlobToHttpRequest,
    BlobToHttpResponse, BlobToS3Request, BlobToS3Response, ErrorCode, WireBlobRef,
};

/// Authoritative run context supplied by `ApiLaunches` from the launch `Binding`
/// (never from guest JSON).
#[derive(Debug, Clone)]
pub struct BlobContext {
    pub tenant_id: String,
    pub instance_id: Option<String>,
}

/// Host implementation of `/v1/blobs/*` operations (engine role only).
#[async_trait::async_trait]
#[allow(clippy::wrong_self_convention)]
pub trait BlobHost: Send + Sync {
    async fn meta(&self, ctx: &BlobContext, blob_id: &str) -> Result<WireBlobRef, ApiError>;

    async fn from_http(
        &self,
        ctx: &BlobContext,
        request: BlobFromHttpRequest,
    ) -> Result<BlobFromHttpResponse, ApiError>;

    async fn to_http(
        &self,
        ctx: &BlobContext,
        blob_id: &str,
        request: BlobToHttpRequest,
    ) -> Result<BlobToHttpResponse, ApiError>;

    async fn from_s3(
        &self,
        ctx: &BlobContext,
        request: BlobFromS3Request,
    ) -> Result<WireBlobRef, ApiError>;

    async fn to_s3(
        &self,
        ctx: &BlobContext,
        blob_id: &str,
        request: BlobToS3Request,
    ) -> Result<BlobToS3Response, ApiError>;

    /// Store `bytes` as a new blob of the run: what a step made.
    async fn put(
        &self,
        ctx: &BlobContext,
        content_type: String,
        filename: Option<String>,
        bytes: bytes::Bytes,
    ) -> Result<WireBlobRef, ApiError>;

    /// A readable blob of the run's tenant, whole, if it is at most
    /// `max_bytes`: for filling it into an outbound request
    /// (`docs/ai-documents.md`). A blob of another tenant is not found.
    async fn read(
        &self,
        ctx: &BlobContext,
        blob_id: &str,
        max_bytes: u64,
    ) -> Result<bytes::Bytes, ApiError>;
}

/// Resolve the host `BlobHost` and construct an authoritative [`BlobContext`] for a run.
pub fn blobs_for_run(
    backend: Option<&Arc<dyn BlobHost>>,
    tenant: Option<&str>,
    instance_id: Option<&str>,
) -> Result<(Arc<dyn BlobHost>, BlobContext), ApiError> {
    let backend =
        Arc::clone(backend.ok_or_else(|| {
            ApiError::new(ErrorCode::Unavailable, "blob service is not configured")
        })?);
    let tenant_id = tenant
        .filter(|t| !t.trim().is_empty())
        .ok_or_else(|| {
            ApiError::new(
                ErrorCode::Unavailable,
                "authoritative tenant is not configured",
            )
        })?
        .to_owned();
    let instance_id = instance_id
        .filter(|id| !id.trim().is_empty())
        .map(str::to_owned);
    Ok((
        backend,
        BlobContext {
            tenant_id,
            instance_id,
        },
    ))
}

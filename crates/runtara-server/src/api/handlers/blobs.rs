// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Thin HTTP handlers for `BlobRef` upload, metadata, preview, and workspace
//! storage configuration.
//!
//! All storage, quota, and credential work executes on the engine behind
//! [`crate::engine::Engine`]; these handlers hold no blob store, runtime DB,
//! or `seal` reference.

use std::sync::Arc;

use axum::Json;
use axum::body::Body;
use axum::extract::{Extension, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use crate::api::dto::common::ErrorResponse;
use crate::api::services::blob_host::{
    BlobPreviewUrlResponse, BlobServiceError, BlobUploadInitRequest, BlobUploadInitResponse,
    TenantBlobConfigDto,
};
use crate::auth::AuthContext;
use crate::engine::{BlobUploadWritten, Engine};

fn error_response(err: BlobServiceError) -> Response {
    let (status, code) = match &err {
        BlobServiceError::Invalid { code, .. } => (StatusCode::BAD_REQUEST, code.as_str()),
        BlobServiceError::NotFound { .. } => (StatusCode::NOT_FOUND, "BLOB_NOT_FOUND"),
        BlobServiceError::QuotaExceeded { .. } => {
            (StatusCode::PAYLOAD_TOO_LARGE, "BLOB_QUOTA_EXCEEDED")
        }
        BlobServiceError::Corrupt { .. } => (StatusCode::BAD_GATEWAY, "BLOB_CORRUPT"),
        BlobServiceError::Forbidden { .. } => (StatusCode::FORBIDDEN, "BLOB_FORBIDDEN"),
        BlobServiceError::Unavailable { .. } => {
            (StatusCode::SERVICE_UNAVAILABLE, "BLOB_UNAVAILABLE")
        }
    };
    (
        status,
        Json(serde_json::json!({
            "error": code,
            "message": err.to_string(),
        })),
    )
        .into_response()
}

/// `POST /api/runtime/blobs/upload-init`
#[utoipa::path(
    post,
    path = "/api/runtime/blobs/upload-init",
    request_body = BlobUploadInitRequest,
    responses(
        (status = 200, description = "Blob upload initialized", body = BlobUploadInitResponse),
        (status = 400, description = "Invalid blob upload request", body = ErrorResponse),
        (status = 413, description = "Blob quota exceeded", body = ErrorResponse),
        (status = 503, description = "Blob service unavailable", body = ErrorResponse)
    ),
    tag = "blobs-controller",
    security(("bearer_auth" = []))
)]
pub async fn init_blob_upload_handler(
    State(engine): State<Arc<dyn Engine>>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<BlobUploadInitRequest>,
) -> Response {
    match engine.init_blob_upload(&auth.org_id, request).await {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => error_response(err),
    }
}

/// `PUT /api/runtime/blobs/{blobId}/content`
///
/// Mounted with `DefaultBodyLimit::disable()` so uploads larger than the
/// 96 MiB buffered tenant limit stream directly over mTLS to the engine.
#[utoipa::path(
    put,
    path = "/api/runtime/blobs/{blobId}/content",
    params(
        ("blobId" = String, Path, description = "Blob identifier")
    ),
    request_body(content = String, description = "Raw binary blob payload", content_type = "application/octet-stream"),
    responses(
        (status = 200, description = "Blob content uploaded", body = BlobUploadWritten),
        (status = 400, description = "Invalid blob content or ID", body = ErrorResponse),
        (status = 404, description = "Blob not found", body = ErrorResponse),
        (status = 413, description = "Blob quota exceeded", body = ErrorResponse),
        (status = 503, description = "Blob service unavailable", body = ErrorResponse)
    ),
    tag = "blobs-controller",
    security(("bearer_auth" = []))
)]
pub async fn upload_blob_content_handler(
    State(engine): State<Arc<dyn Engine>>,
    Extension(auth): Extension<AuthContext>,
    Path(blob_id): Path<String>,
    body: Body,
) -> Response {
    match engine
        .stream_blob_upload(&auth.org_id, &blob_id, body)
        .await
    {
        Ok(written) => (StatusCode::OK, Json(written)).into_response(),
        Err(err) => error_response(err),
    }
}

/// `POST /api/runtime/blobs/{blobId}/commit`
#[utoipa::path(
    post,
    path = "/api/runtime/blobs/{blobId}/commit",
    params(
        ("blobId" = String, Path, description = "Blob identifier")
    ),
    responses(
        (status = 200, description = "Blob committed", body = runtara_dsl::blob_ref::BlobRef),
        (status = 400, description = "Invalid blob ID or state", body = ErrorResponse),
        (status = 404, description = "Blob not found", body = ErrorResponse),
        (status = 503, description = "Blob service unavailable", body = ErrorResponse)
    ),
    tag = "blobs-controller",
    security(("bearer_auth" = []))
)]
pub async fn commit_blob_upload_handler(
    State(engine): State<Arc<dyn Engine>>,
    Extension(auth): Extension<AuthContext>,
    Path(blob_id): Path<String>,
) -> Response {
    match engine.commit_blob_upload(&auth.org_id, &blob_id).await {
        Ok(blob_ref) => (StatusCode::OK, Json(blob_ref)).into_response(),
        Err(err) => error_response(err),
    }
}

/// `GET /api/runtime/blobs/{blobId}/meta`
#[utoipa::path(
    get,
    path = "/api/runtime/blobs/{blobId}/meta",
    params(
        ("blobId" = String, Path, description = "Blob identifier")
    ),
    responses(
        (status = 200, description = "Blob metadata", body = runtara_dsl::blob_ref::BlobRef),
        (status = 404, description = "Blob not found", body = ErrorResponse),
        (status = 503, description = "Blob service unavailable", body = ErrorResponse)
    ),
    tag = "blobs-controller",
    security(("bearer_auth" = []))
)]
pub async fn get_blob_meta_handler(
    State(engine): State<Arc<dyn Engine>>,
    Extension(auth): Extension<AuthContext>,
    Path(blob_id): Path<String>,
) -> Response {
    match engine.get_blob_meta(&auth.org_id, &blob_id).await {
        Ok(blob_ref) => (StatusCode::OK, Json(blob_ref)).into_response(),
        Err(err) => error_response(err),
    }
}

/// `GET /api/runtime/blobs/{blobId}/preview-url`
#[utoipa::path(
    get,
    path = "/api/runtime/blobs/{blobId}/preview-url",
    params(
        ("blobId" = String, Path, description = "Blob identifier")
    ),
    responses(
        (status = 200, description = "Short-lived preview URL for the blob", body = BlobPreviewUrlResponse),
        (status = 404, description = "Blob not found", body = ErrorResponse),
        (status = 503, description = "Blob service unavailable", body = ErrorResponse)
    ),
    tag = "blobs-controller",
    security(("bearer_auth" = []))
)]
pub async fn get_blob_preview_url_handler(
    State(engine): State<Arc<dyn Engine>>,
    Extension(auth): Extension<AuthContext>,
    Path(blob_id): Path<String>,
) -> Response {
    match engine
        .create_blob_preview_token(&auth.org_id, &blob_id)
        .await
    {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => error_response(err),
    }
}

/// `GET /blobs/preview/{token}`
///
/// Serves `RUNTARA_BLOB_PREVIEW_ORIGIN` with HMAC capability-token verification
/// on the engine and mandatory `nosniff` + `CSP: sandbox` response hardening.
#[utoipa::path(
    get,
    path = "/blobs/preview/{token}",
    params(
        ("token" = String, Path, description = "Signed preview capability token")
    ),
    responses(
        (status = 200, description = "Raw blob preview bytes", body = String, content_type = "application/octet-stream"),
        (status = 403, description = "Invalid or expired preview token", body = ErrorResponse),
        (status = 404, description = "Blob not found", body = ErrorResponse)
    ),
    tag = "blobs-controller"
)]
pub async fn preview_blob_handler(
    State(engine): State<Arc<dyn Engine>>,
    Path(token): Path<String>,
) -> Response {
    match engine.open_blob_preview(&token).await {
        Ok(response) => response,
        Err(err) => error_response(err),
    }
}

/// `GET /api/runtime/workspace/blob-storage`
#[utoipa::path(
    get,
    path = "/api/runtime/workspace/blob-storage",
    responses(
        (status = 200, description = "Workspace blob storage configuration", body = TenantBlobConfigDto),
        (status = 503, description = "Blob service unavailable", body = ErrorResponse)
    ),
    tag = "workspace-controller",
    security(("bearer_auth" = []))
)]
pub async fn get_tenant_blob_config_handler(
    State(engine): State<Arc<dyn Engine>>,
    Extension(auth): Extension<AuthContext>,
) -> Response {
    match engine.get_tenant_blob_config(&auth.org_id).await {
        Ok(cfg) => (StatusCode::OK, Json(cfg)).into_response(),
        Err(err) => error_response(err),
    }
}

/// `PUT /api/runtime/workspace/blob-storage`
#[utoipa::path(
    put,
    path = "/api/runtime/workspace/blob-storage",
    request_body = TenantBlobConfigDto,
    responses(
        (status = 200, description = "Updated workspace blob storage configuration", body = TenantBlobConfigDto),
        (status = 400, description = "Invalid blob storage configuration", body = ErrorResponse),
        (status = 403, description = "Forbidden storage connection", body = ErrorResponse),
        (status = 503, description = "Blob service unavailable", body = ErrorResponse)
    ),
    tag = "workspace-controller",
    security(("bearer_auth" = []))
)]
pub async fn put_tenant_blob_config_handler(
    State(engine): State<Arc<dyn Engine>>,
    Extension(auth): Extension<AuthContext>,
    Json(config): Json<TenantBlobConfigDto>,
) -> Response {
    match engine.put_tenant_blob_config(&auth.org_id, config).await {
        Ok(cfg) => (StatusCode::OK, Json(cfg)).into_response(),
        Err(err) => error_response(err),
    }
}

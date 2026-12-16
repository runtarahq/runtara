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

use crate::api::services::blob_host::{
    BlobServiceError, BlobUploadInitRequest, TenantBlobConfigDto,
};
use crate::auth::AuthContext;
use crate::engine::Engine;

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

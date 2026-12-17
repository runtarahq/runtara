//! Host-mediated blob endpoints (`/v1/blobs/*`).

use axum::body::to_bytes;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;

use super::{Failure, WorkflowApiState, binding_of};
use crate::{
    ApiError, BlobFromHttpRequest, BlobFromS3Request, BlobToHttpRequest, BlobToS3Request, ErrorCode,
};

fn json_ok<T: serde::Serialize>(value: &T) -> Result<Response, Failure> {
    let body = serde_json::to_vec(value)
        .map_err(|e| ApiError::new(ErrorCode::Unavailable, e.to_string()))?;
    let mut response = (StatusCode::OK, Bytes::from(body)).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    Ok(response)
}

pub(super) async fn get_blob_meta(
    State(state): State<WorkflowApiState>,
    Path(blob_id): Path<String>,
    request: Request,
) -> Result<Response, Failure> {
    let binding = binding_of(&request)?;
    let meta = state.backend.blob_meta(&binding, &blob_id).await?;
    json_ok(&meta)
}

pub(super) async fn post_blob_from_http(
    State(state): State<WorkflowApiState>,
    request: Request,
) -> Result<Response, Failure> {
    let binding = binding_of(&request)?;
    let body = to_bytes(request.into_body(), state.caps.request_body_bytes)
        .await
        .map_err(|_| {
            ApiError::new(
                ErrorCode::TooLarge,
                "blob from-http request is over the cap",
            )
        })?;
    let req: BlobFromHttpRequest = serde_json::from_slice(&body)
        .map_err(|e| ApiError::new(ErrorCode::Invalid, format!("blob from-http request: {e}")))?;
    let resp = state.backend.blob_from_http(&binding, req).await?;
    json_ok(&resp)
}

pub(super) async fn post_blob_to_http(
    State(state): State<WorkflowApiState>,
    Path(blob_id): Path<String>,
    request: Request,
) -> Result<Response, Failure> {
    let binding = binding_of(&request)?;
    let body = to_bytes(request.into_body(), state.caps.request_body_bytes)
        .await
        .map_err(|_| ApiError::new(ErrorCode::TooLarge, "blob to-http request is over the cap"))?;
    let req: BlobToHttpRequest = serde_json::from_slice(&body)
        .map_err(|e| ApiError::new(ErrorCode::Invalid, format!("blob to-http request: {e}")))?;
    let resp = state.backend.blob_to_http(&binding, &blob_id, req).await?;
    json_ok(&resp)
}

/// The header naming a stored blob's file, on `POST /v1/blobs`.
pub const BLOB_FILENAME_HEADER: &str = "runtara-blob-filename";

/// `POST /v1/blobs`: the body's bytes, stored as a new blob of the run; its
/// media type is the request's `Content-Type`.
pub(super) async fn post_blob(
    State(state): State<WorkflowApiState>,
    request: Request,
) -> Result<Response, Failure> {
    let binding = binding_of(&request)?;
    let (content_type, filename) = {
        let header_text = |name: &str| {
            request
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };
        (
            header_text(header::CONTENT_TYPE.as_str())
                .unwrap_or_else(|| "application/octet-stream".to_owned()),
            header_text(BLOB_FILENAME_HEADER),
        )
    };
    let body = to_bytes(request.into_body(), state.caps.request_body_bytes)
        .await
        .map_err(|_| ApiError::new(ErrorCode::TooLarge, "the blob is over the request cap"))?;
    let stored = state
        .backend
        .blob_put(&binding, content_type, filename, body)
        .await?;
    json_ok(&stored)
}

pub(super) async fn post_blob_from_s3(
    State(state): State<WorkflowApiState>,
    request: Request,
) -> Result<Response, Failure> {
    let binding = binding_of(&request)?;
    let body = to_bytes(request.into_body(), state.caps.request_body_bytes)
        .await
        .map_err(|_| ApiError::new(ErrorCode::TooLarge, "blob from-s3 request is over the cap"))?;
    let req: BlobFromS3Request = serde_json::from_slice(&body)
        .map_err(|e| ApiError::new(ErrorCode::Invalid, format!("blob from-s3 request: {e}")))?;
    let resp = state.backend.blob_from_s3(&binding, req).await?;
    json_ok(&resp)
}

pub(super) async fn post_blob_to_s3(
    State(state): State<WorkflowApiState>,
    Path(blob_id): Path<String>,
    request: Request,
) -> Result<Response, Failure> {
    let binding = binding_of(&request)?;
    let body = to_bytes(request.into_body(), state.caps.request_body_bytes)
        .await
        .map_err(|_| ApiError::new(ErrorCode::TooLarge, "blob to-s3 request is over the cap"))?;
    let req: BlobToS3Request = serde_json::from_slice(&body)
        .map_err(|e| ApiError::new(ErrorCode::Invalid, format!("blob to-s3 request: {e}")))?;
    let resp = state.backend.blob_to_s3(&binding, &blob_id, req).await?;
    json_ok(&resp)
}

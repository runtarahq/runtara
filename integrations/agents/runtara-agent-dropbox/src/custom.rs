// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Hand-written Dropbox capabilities registered via `custom_capabilities` in
//! `connector.yaml`:
//!
//! - `upload-file`: binary content upload on `https://content.dropboxapi.com`
//!   (`named_endpoint("content")`), passing JSON parameters in the strict-ASCII
//!   `Dropbox-API-Arg` header and raw bytes as `application/octet-stream`.
//! - `download-file`: bounded binary download on `https://content.dropboxapi.com`
//!   (`<= 5 MiB`), reading metadata from the `Dropbox-API-Result` response header
//!   and returning base64 (or UTF-8 text).
//! - `list-all-files`: pagination helper looping `list-folder` and
//!   `list-folder-continue` up to a configurable entry ceiling.
#![allow(clippy::result_large_err)]

use base64::Engine as _;
use runtara_agent_macro::{CapabilityInput, CapabilityOutput, capability};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::generated::{
    FileMetadata, ListFolderContinueInput, ListFolderInput, ListFolderResult, Metadata,
};
use crate::kit::{self, AgentError, RawConnection};

const PREFIX: &str = "DROPBOX";

/// Ceiling for a single upload call, kept below the host outbound HTTP request
/// limit (64 MiB).
pub const MAX_UPLOAD_BYTES: usize = 60 * 1024 * 1024;

/// Headroom added to the host `max_response_bytes` budget for `download-file`.
///
/// The host outbound HTTP boundary charges response headers (including
/// Dropbox's JSON `Dropbox-API-Result` header) against `max_response_bytes`;
/// adding header headroom keeps small `max_bytes` values working while
/// [`decode_download_response`] enforces the exact body byte limit and the host
/// still aborts multi-megabyte responses early.
pub const DOWNLOAD_HEADER_HEADROOM_BYTES: u64 = 64 * 1024;

/// Default and hard ceiling for `list-all-files` to keep guest memory bounded.
pub const DEFAULT_LIST_ALL_MAX_ENTRIES: usize = 1_000;
pub const HARD_LIST_ALL_MAX_ENTRIES: usize = 10_000;

/// Safety cap on total pages fetched by `list-all-files` even if a server
/// returns empty pages with `has_more: true`.
const MAX_LIST_ALL_PAGES: usize = 500;

/// Dropbox's per-call maximum for `files/list_folder` `limit`.
const DROPBOX_LIST_PAGE_LIMIT: usize = 2_000;

// ============================================================================
// upload-file
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Upload File")]
pub struct UploadFileInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Path",
        description = "Destination file path in Dropbox starting with `/` (e.g. `/Documents/report.txt`), a file ID (`id:...`), or a namespace path (`ns:...`).",
        example = "/Documents/report.txt"
    )]
    pub path: String,

    #[field(
        display_name = "Content",
        description = "File content: base64-encoded bytes by default, or plain UTF-8 text when `is_base64` is false."
    )]
    pub content: String,

    #[field(
        display_name = "Is Base64",
        description = "Whether `content` is base64-encoded (default: true). Set to false to upload plain UTF-8 text directly.",
        default = "true"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_base64: Option<bool>,

    #[field(
        display_name = "Write Mode",
        description = "Conflict strategy when a file already exists: `add` (default, do not overwrite), `overwrite` (always overwrite), or `update` (overwrite only if `update_rev` matches the current file revision).",
        default = r#""add""#
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,

    #[field(
        display_name = "Update Revision",
        description = "Current file revision (`rev`), required when `mode` is `update`."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_rev: Option<String>,

    #[field(
        display_name = "Autorename",
        description = "If true, Dropbox automatically renames the file on conflict instead of returning a conflict error.",
        default = "false"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autorename: Option<bool>,

    #[field(
        display_name = "Mute",
        description = "If true, suppress desktop/mobile client notifications for this upload.",
        default = "false"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mute: Option<bool>,

    #[field(
        display_name = "Strict Conflict",
        description = "If true, enforce stricter conflict detection even when file contents are identical.",
        default = "false"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strict_conflict: Option<bool>,

    #[field(
        display_name = "Client Modified",
        description = "Optional client modification timestamp in ISO-8601 UTC format (e.g. `2026-01-15T10:30:00Z`)."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_modified: Option<String>,
}

/// Checks whether `path` matches Dropbox's `WritePathOrId` grammar
/// (`/...`, `id:...`, or `ns:<digits>[/...]`) without trimming or mutating it.
fn is_valid_upload_path(path: &str) -> bool {
    if path.starts_with('/') {
        return true;
    }
    if let Some(rest) = path.strip_prefix("id:") {
        return !rest.is_empty();
    }
    if let Some(rest) = path.strip_prefix("ns:") {
        let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        return digits > 0 && (digits == rest.len() || rest.as_bytes()[digits] == b'/');
    }
    false
}

/// Scales the upload request timeout from 60 s up to the host's 120 s ceiling
/// (+1 s per MiB) so large uploads near `MAX_UPLOAD_BYTES` do not hit a fixed
/// 60 s deadline on moderate egress links.
pub fn upload_timeout_ms(body_len: usize) -> u64 {
    let mib = (body_len as u64) / (1024 * 1024);
    kit::CONTENT_TIMEOUT_MS
        .saturating_add(mib.saturating_mul(1_000))
        .min(kit::MAX_CONTENT_TIMEOUT_MS)
}

impl UploadFileInput {
    /// Builds the `content.dropboxapi.com` upload request without sending it.
    pub fn request(&self) -> Result<kit::Request, AgentError> {
        // Preserve the path verbatim: Dropbox treats trailing whitespace as part
        // of the filename, so trimming could address a different file.
        let path = self.path.as_str();
        if !is_valid_upload_path(path) {
            return Err(AgentError::permanent(
                "DROPBOX_INVALID_PATH",
                "Upload `path` must start with `/`, `id:`, or `ns:<namespace_id>` \
                 (e.g. `/Documents/report.txt`)",
            ));
        }

        let bytes = if self.is_base64.unwrap_or(true) {
            base64::engine::general_purpose::STANDARD
                .decode(self.content.trim())
                .map_err(|e| {
                    AgentError::permanent(
                        "DROPBOX_INVALID_BASE64",
                        format!("Invalid base64 `content`: {e}"),
                    )
                })?
        } else {
            self.content.as_bytes().to_vec()
        };

        if bytes.len() > MAX_UPLOAD_BYTES {
            return Err(AgentError::permanent(
                "DROPBOX_UPLOAD_TOO_LARGE",
                format!(
                    "File is {} bytes; `upload-file` supports up to {MAX_UPLOAD_BYTES} bytes",
                    bytes.len()
                ),
            ));
        }

        let mode_value = match self.mode.as_deref().unwrap_or("add") {
            "add" => Value::String("add".to_string()),
            "overwrite" => Value::String("overwrite".to_string()),
            "update" => {
                let rev = self
                    .update_rev
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        AgentError::permanent(
                            "DROPBOX_INVALID_REQUEST",
                            "`update_rev` is required when `mode` is `update`",
                        )
                    })?;
                json!({ ".tag": "update", "update": rev })
            }
            other => {
                return Err(AgentError::permanent(
                    "DROPBOX_INVALID_REQUEST",
                    format!(
                        "Unsupported write `mode` `{other}`; expected `add`, `overwrite`, or \
                         `update`"
                    ),
                ));
            }
        };

        let mut arg = Map::new();
        arg.insert("path".to_string(), Value::String(path.to_string()));
        arg.insert("mode".to_string(), mode_value);
        if let Some(autorename) = self.autorename {
            arg.insert("autorename".to_string(), Value::Bool(autorename));
        }
        if let Some(mute) = self.mute {
            arg.insert("mute".to_string(), Value::Bool(mute));
        }
        if let Some(strict_conflict) = self.strict_conflict {
            arg.insert("strict_conflict".to_string(), Value::Bool(strict_conflict));
        }
        if let Some(client_modified) = &self.client_modified {
            arg.insert(
                "client_modified".to_string(),
                Value::String(client_modified.clone()),
            );
        }

        let timeout_ms = upload_timeout_ms(bytes.len());
        let api_arg = kit::encode_dropbox_api_arg(&Value::Object(arg), PREFIX)?;
        Ok(kit::Request::new("POST", "/2/files/upload".to_string())
            .endpoint("content")
            .timeout_ms(timeout_ms)
            .header("Dropbox-API-Arg", &api_arg)
            .raw_body(bytes, "application/octet-stream"))
    }
}

#[capability(
    module = "dropbox",
    display_name = "Upload File",
    summary = "Upload a file or text to your Dropbox.",
    description = "Upload a file to Dropbox via `content.dropboxapi.com` (base64 by default, or UTF-8 text when `is_base64` is false).",
    side_effects = true,
    rate_limited = true
)]
pub async fn upload_file(input: UploadFileInput) -> Result<FileMetadata, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    input.request()?.send(connection, PREFIX).await
}

// ============================================================================
// download-file
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Download File")]
pub struct DownloadFileInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Path",
        description = "Path (starting with `/`), file ID (`id:...`), or revision (`rev:...`) of the file to download.",
        example = "/Documents/report.txt"
    )]
    pub path: String,

    #[field(
        display_name = "As Text",
        description = "If true, return file content as a UTF-8 string (fails if bytes are not valid UTF-8). Defaults to false (base64-encoded bytes).",
        default = "false"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_text: Option<bool>,

    #[field(
        display_name = "Maximum Bytes",
        description = "Maximum download size in bytes, from 1 to 5242880 (default 5 MiB). For larger files, use `get-temporary-link`."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "DownloadFileOutput")]
pub struct DownloadFileOutput {
    #[field(
        display_name = "Content",
        description = "Downloaded file content, base64-encoded unless `as_text` was true."
    )]
    pub content: String,

    #[field(display_name = "Size", description = "Downloaded size in bytes.")]
    pub size: u64,

    #[field(
        display_name = "Metadata",
        description = "Dropbox file metadata parsed from the `Dropbox-API-Result` response header."
    )]
    pub metadata: FileMetadata,
}

impl DownloadFileInput {
    /// Builds the `content.dropboxapi.com` download request without sending it.
    pub fn request(&self) -> Result<(kit::Request, usize), AgentError> {
        // Preserve the path verbatim: Dropbox treats trailing whitespace as part
        // of the filename, so trimming could download a different file.
        let path = self.path.as_str();
        if path.is_empty() {
            return Err(AgentError::permanent(
                "DROPBOX_INVALID_PATH",
                "Download `path` must not be empty",
            ));
        }
        let limit = runtara_http::download::byte_limit(self.max_bytes)
            .map_err(|e| AgentError::permanent(format!("{PREFIX}_{}", e.code), e.message))?;
        let api_arg = kit::encode_dropbox_api_arg(&json!({ "path": path }), PREFIX)?;
        let request = kit::Request::new("POST", "/2/files/download".to_string())
            .endpoint("content")
            .header("Dropbox-API-Arg", &api_arg)
            .max_response_bytes((limit as u64).saturating_add(DOWNLOAD_HEADER_HEADROOM_BYTES));
        Ok((request, limit))
    }
}

/// Decodes a 2xx `files/download` HTTP response into [`DownloadFileOutput`].
pub fn decode_download_response(
    response: &runtara_http::HttpResponse,
    limit: usize,
    as_text: bool,
) -> Result<DownloadFileOutput, AgentError> {
    if response.status == 413 || response.body.len() > limit {
        return Err(AgentError::permanent(
            "DROPBOX_DOWNLOAD_TOO_LARGE",
            format!(
                "Downloaded file exceeds max_bytes ({limit} bytes); use `get-temporary-link` for \
                 larger files"
            ),
        ));
    }
    let header_value = kit::header(&response.headers, "dropbox-api-result").ok_or_else(|| {
        AgentError::permanent(
            "DROPBOX_INVALID_RESPONSE",
            "Dropbox download response omitted the `Dropbox-API-Result` metadata header",
        )
    })?;
    let metadata: FileMetadata = serde_json::from_str(header_value).map_err(|e| {
        AgentError::permanent(
            "DROPBOX_INVALID_RESPONSE",
            format!("Could not parse `Dropbox-API-Result` header as FileMetadata: {e}"),
        )
    })?;
    let size = response.body.len() as u64;
    let content = if as_text {
        String::from_utf8(response.body.clone()).map_err(|e| {
            AgentError::permanent(
                "DROPBOX_INVALID_UTF8",
                format!(
                    "Downloaded file is not valid UTF-8 ({e}); call `download-file` with \
                     `as_text: false` for binary files"
                ),
            )
        })?
    } else {
        base64::engine::general_purpose::STANDARD.encode(&response.body)
    };

    Ok(DownloadFileOutput {
        content,
        size,
        metadata,
    })
}

/// Remaps a host response-size error into `DROPBOX_DOWNLOAD_TOO_LARGE`.
pub fn map_download_error(err: AgentError, limit: usize) -> AgentError {
    if err.code == "DROPBOX_RESPONSE_TOO_LARGE" {
        AgentError::permanent(
            "DROPBOX_DOWNLOAD_TOO_LARGE",
            format!(
                "Downloaded file exceeds max_bytes ({limit} bytes); use `get-temporary-link` for \
                 larger files"
            ),
        )
    } else {
        err
    }
}

#[capability(
    module = "dropbox",
    display_name = "Download File",
    summary = "Download a file from your Dropbox, up to 5 MiB, with its details.",
    description = "Download a file from Dropbox via `content.dropboxapi.com` (up to 5 MiB). Returns base64 content by default (or UTF-8 text when `as_text` is true) plus file metadata.",
    side_effects = false,
    rate_limited = true
)]
pub async fn download_file(input: DownloadFileInput) -> Result<DownloadFileOutput, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    let as_text = input.as_text.unwrap_or(false);
    let (request, limit) = input.request()?;
    let response = request
        .send_raw(connection, PREFIX)
        .await
        .map_err(|err| map_download_error(err, limit))?;
    decode_download_response(&response, limit, as_text)
}

// ============================================================================
// list-all-files
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "List All Files")]
pub struct ListAllFilesInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Path",
        description = "Folder path to list, or omit / pass `\"\"` for the root folder. Non-root paths must start with `/`.",
        default = r#""""#
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,

    #[field(
        display_name = "Recursive",
        description = "If true, include entries from all subfolders recursively.",
        default = "false"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recursive: Option<bool>,

    #[field(
        display_name = "Include Deleted",
        description = "If true, include entries for deleted files and folders.",
        default = "false"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_deleted: Option<bool>,

    #[field(
        display_name = "Include Has Explicit Shared Members",
        description = "If true, include whether each file has explicit shared members.",
        default = "false"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_has_explicit_shared_members: Option<bool>,

    #[field(
        display_name = "Include Mounted Folders",
        description = "If true, include entries under mounted folders (app, shared, and team folders).",
        default = "true"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_mounted_folders: Option<bool>,

    #[field(
        display_name = "Include Non-Downloadable Files",
        description = "If true, include non-downloadable files such as cloud docs.",
        default = "true"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_non_downloadable_files: Option<bool>,

    #[field(
        display_name = "Maximum Entries",
        description = "Stop paging once at least this many entries have been collected (1 to 10000, default 1000). Whole pages are kept so `cursor` stays aligned for `list-folder-continue`.",
        default = "1000"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_entries: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "ListAllFilesOutput")]
pub struct ListAllFilesOutput {
    #[field(
        display_name = "Entries",
        description = "All collected files, folders, and (if requested) deleted entries across fetched pages."
    )]
    pub entries: Vec<Metadata>,

    #[field(
        display_name = "Cursor",
        description = "Cursor after the last fetched page; pass to `list-folder-continue` for further pages or incremental changes."
    )]
    pub cursor: String,

    #[field(
        display_name = "Has More",
        description = "True if Dropbox still has more entries beyond the returned `cursor`."
    )]
    pub has_more: bool,

    #[field(
        display_name = "Truncated",
        description = "True if paging stopped because `max_entries` was reached while `has_more` was still true."
    )]
    pub truncated: bool,

    #[field(display_name = "Count", description = "Number of entries returned.")]
    pub count: u64,
}

pub fn validate_max_entries(requested: Option<usize>) -> Result<usize, AgentError> {
    let max_entries = requested.unwrap_or(DEFAULT_LIST_ALL_MAX_ENTRIES);
    if max_entries == 0 || max_entries > HARD_LIST_ALL_MAX_ENTRIES {
        return Err(AgentError::permanent(
            "DROPBOX_INVALID_REQUEST",
            format!("`max_entries` must be between 1 and {HARD_LIST_ALL_MAX_ENTRIES}"),
        ));
    }
    Ok(max_entries)
}

/// Collects whole folder pages until `has_more` is false, `entries.len() >= max_entries`,
/// or `max_pages` pages have been fetched. Fails with `DROPBOX_INVALID_RESPONSE` if
/// Dropbox reports `has_more: true` without returning a continuation cursor.
pub async fn collect_list_pages<F, Fut>(
    first_page: ListFolderResult,
    max_entries: usize,
    max_pages: usize,
    mut fetch_next: F,
) -> Result<ListAllFilesOutput, AgentError>
where
    F: FnMut(String) -> Fut,
    Fut: std::future::Future<Output = Result<ListFolderResult, AgentError>>,
{
    let mut entries = first_page.entries.unwrap_or_default();
    let mut cursor = first_page.cursor.unwrap_or_default();
    let mut has_more = first_page.has_more.unwrap_or(false);
    if has_more && cursor.is_empty() {
        return Err(AgentError::permanent(
            "DROPBOX_INVALID_RESPONSE",
            "Dropbox `files/list_folder` returned `has_more: true` without a continuation cursor",
        ));
    }

    let mut pages_fetched = 1usize;
    while has_more && entries.len() < max_entries && pages_fetched < max_pages {
        let next_page = fetch_next(cursor.clone()).await?;
        entries.extend(next_page.entries.unwrap_or_default());
        cursor = next_page.cursor.unwrap_or_default();
        has_more = next_page.has_more.unwrap_or(false);
        if has_more && cursor.is_empty() {
            return Err(AgentError::permanent(
                "DROPBOX_INVALID_RESPONSE",
                "Dropbox `files/list_folder/continue` returned `has_more: true` without a \
                 continuation cursor",
            ));
        }
        pages_fetched += 1;
    }

    let count = entries.len() as u64;
    let truncated = has_more && (entries.len() >= max_entries || pages_fetched >= max_pages);
    Ok(ListAllFilesOutput {
        entries,
        cursor,
        has_more,
        truncated,
        count,
    })
}

/// Builds the initial `files/list_folder` input for `list-all-files`.
pub fn list_all_first_page_input(input: &ListAllFilesInput, max_entries: usize) -> ListFolderInput {
    let first_limit = max_entries.min(DROPBOX_LIST_PAGE_LIMIT) as i64;
    ListFolderInput {
        _connection: None,
        path: input.path.clone().unwrap_or_default(),
        recursive: input.recursive,
        include_deleted: input.include_deleted,
        include_has_explicit_shared_members: input.include_has_explicit_shared_members,
        include_mounted_folders: input.include_mounted_folders,
        limit: Some(first_limit),
        shared_link: None,
        include_non_downloadable_files: input.include_non_downloadable_files,
    }
}

#[capability(
    module = "dropbox",
    display_name = "List All Files",
    summary = "List every file and folder inside a Dropbox folder.",
    description = "List all files and folders in a Dropbox folder by automatically paging `list-folder` and `list-folder-continue` up to `max_entries` (default 1000).",
    side_effects = false,
    rate_limited = true
)]
pub async fn list_all_files(input: ListAllFilesInput) -> Result<ListAllFilesOutput, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    let max_entries = validate_max_entries(input.max_entries)?;

    let first_page: ListFolderResult = list_all_first_page_input(&input, max_entries)
        .request()?
        .send(connection, PREFIX)
        .await?;

    collect_list_pages(
        first_page,
        max_entries,
        MAX_LIST_ALL_PAGES,
        |cursor| async move {
            ListFolderContinueInput {
                _connection: None,
                cursor,
            }
            .request()?
            .send(connection, PREFIX)
            .await
        },
    )
    .await
}

// ============================================================================
// download-to-blob & upload-from-blob (host-streamed BlobRef)
// ============================================================================

fn parse_blob_id(val: &Value) -> Result<String, AgentError> {
    let id = val.as_str().or_else(|| {
        val.as_object()
            .and_then(|o| o.get(runtara_dsl::blob_ref::BLOB_REF_SENTINEL_KEY))
            .and_then(Value::as_str)
    });
    match id {
        Some(id) if runtara_dsl::blob_ref::validate_blob_id(id).is_ok() => Ok(id.to_owned()),
        _ => Err(AgentError::permanent(
            "INVALID_BLOB_REF",
            "expected a canonical BlobRef object {\"$runtaraBlob\": \"blob_...\"} or valid blob ID string",
        )),
    }
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Download to Blob")]
pub struct DownloadToBlobInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Path",
        description = "Path (starting with `/`), file ID (`id:...`), or revision (`rev:...`) of the file to download.",
        example = "/Documents/invoice.pdf"
    )]
    pub path: String,

    #[field(
        display_name = "Filename",
        description = "Optional filename override for the stored BlobRef (defaults to path basename)."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,

    #[field(
        display_name = "Content Type",
        description = "Optional MIME type override."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,

    #[field(
        display_name = "Maximum Bytes",
        description = "Optional maximum download size in bytes."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,

    #[field(
        display_name = "Idempotency Key",
        description = "Optional idempotency key for retry deduplication."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "DownloadToBlobOutput")]
pub struct DownloadToBlobOutput {
    #[field(
        display_name = "Blob",
        description = "Canonical opaque BlobRef JSON object ({ \"$runtaraBlob\", \"filename\", \"contentType\", \"sizeBytes\", \"sha256\" })."
    )]
    pub blob: Value,

    #[field(
        display_name = "Metadata",
        description = "Dropbox file metadata parsed from the `Dropbox-API-Result` response header when present."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<FileMetadata>,
}

impl DownloadToBlobInput {
    /// Builds the `BlobFromHttpRequest` targeting `content.dropboxapi.com/2/files/download`.
    pub fn blob_request(
        &self,
        connection_id: &str,
    ) -> Result<runtara_workflow_api::BlobFromHttpRequest, AgentError> {
        if self.path.is_empty() {
            return Err(AgentError::permanent(
                "DROPBOX_INVALID_PATH",
                "Download `path` must not be empty",
            ));
        }
        let api_arg = kit::encode_dropbox_api_arg(&json!({ "path": self.path }), PREFIX)?;
        let filename = self.filename.clone().or_else(|| {
            self.path
                .rsplit('/')
                .next()
                .filter(|s| !s.is_empty() && !s.starts_with("id:") && !s.starts_with("rev:"))
                .map(str::to_owned)
        });
        Ok(runtara_workflow_api::BlobFromHttpRequest {
            destination: runtara_workflow_api::OutboundDestination::Connection(
                runtara_workflow_api::ConnectionTarget {
                    connection_id: connection_id.to_owned(),
                    url: "/2/files/download".to_string(),
                    endpoint: Some("content".to_string()),
                    ai_provider: None,
                    aws_service: None,
                },
            ),
            method: "POST".to_string(),
            headers: vec![("Dropbox-API-Arg".to_string(), api_arg)],
            body_base64: None,
            timeout_ms: Some(120_000),
            max_bytes: self.max_bytes,
            filename,
            content_type: self.content_type.clone(),
            idempotency_key: self.idempotency_key.clone(),
        })
    }
}

#[capability(
    id = "download-to-blob",
    summary = "Save a file from your Dropbox so later steps can use it.",
    module = "dropbox",
    display_name = "Download to BlobRef",
    description = "Stream a Dropbox file directly into Runtara BlobStore on the host via `content.dropboxapi.com` without buffering bytes in WASM memory, returning an opaque BlobRef and file metadata.",
    side_effects = false,
    rate_limited = true
)]
pub async fn download_to_blob(
    input: DownloadToBlobInput,
) -> Result<DownloadToBlobOutput, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    let req = input.blob_request(&connection.connection_id)?;

    #[cfg(target_arch = "wasm32")]
    {
        let resp = runtara_workflow_sdk::blob_from_http(&req)
            .await
            .map_err(|e| AgentError::transient("DROPBOX_BLOB_DOWNLOAD_FAILED", e.to_string()))?;
        let metadata = resp
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("dropbox-api-result"))
            .and_then(|(_, v)| serde_json::from_str::<FileMetadata>(v).ok());
        let blob = serde_json::to_value(&resp.blob)
            .map_err(|e| AgentError::permanent("DROPBOX_BLOB_ENCODE", e.to_string()))?;
        Ok(DownloadToBlobOutput { blob, metadata })
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = req;
        Err(AgentError::permanent(
            "HOST_REQUIRED",
            "download-to-blob requires a component host",
        ))
    }
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Upload From Blob")]
pub struct UploadFromBlobInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Path",
        description = "Destination file path in Dropbox starting with `/` (e.g. `/Documents/invoice.pdf`), a file ID (`id:...`), or a namespace path (`ns:...`).",
        example = "/Documents/invoice.pdf"
    )]
    pub path: String,

    #[field(
        display_name = "Blob",
        description = "Canonical BlobRef object ({ \"$runtaraBlob\": \"blob_...\" }) or blob ID string."
    )]
    pub blob: Value,

    #[field(
        display_name = "Write Mode",
        description = "Conflict strategy when a file already exists: `add` (default), `overwrite`, or `update`.",
        default = r#""add""#
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,

    #[field(
        display_name = "Update Revision",
        description = "Current file revision (`rev`), required when `mode` is `update`."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_rev: Option<String>,

    #[field(
        display_name = "Autorename",
        description = "If true, Dropbox automatically renames the file on conflict.",
        default = "false"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autorename: Option<bool>,

    #[field(
        display_name = "Mute",
        description = "If true, suppress desktop/mobile client notifications for this upload.",
        default = "false"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mute: Option<bool>,

    #[field(
        display_name = "Strict Conflict",
        description = "If true, enforce stricter conflict detection even when file contents are identical.",
        default = "false"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strict_conflict: Option<bool>,

    #[field(
        display_name = "Client Modified",
        description = "Optional client modification timestamp in ISO-8601 UTC format."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_modified: Option<String>,
}

impl UploadFromBlobInput {
    /// Builds `(blob_id, BlobToHttpRequest)` targeting `content.dropboxapi.com/2/files/upload`.
    pub fn blob_request(
        &self,
        connection_id: &str,
    ) -> Result<(String, runtara_workflow_api::BlobToHttpRequest), AgentError> {
        let path = self.path.as_str();
        if !is_valid_upload_path(path) {
            return Err(AgentError::permanent(
                "DROPBOX_INVALID_PATH",
                "Upload `path` must start with `/`, `id:`, or `ns:<namespace_id>` \
                 (e.g. `/Documents/report.txt`)",
            ));
        }
        let blob_id = parse_blob_id(&self.blob)?;
        let mode_value = match self.mode.as_deref().unwrap_or("add") {
            "add" => Value::String("add".to_string()),
            "overwrite" => Value::String("overwrite".to_string()),
            "update" => {
                let rev = self
                    .update_rev
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        AgentError::permanent(
                            "DROPBOX_INVALID_REQUEST",
                            "`update_rev` is required when `mode` is `update`",
                        )
                    })?;
                json!({ ".tag": "update", "update": rev })
            }
            other => {
                return Err(AgentError::permanent(
                    "DROPBOX_INVALID_REQUEST",
                    format!(
                        "Unsupported write `mode` `{other}`; expected `add`, `overwrite`, or \
                         `update`"
                    ),
                ));
            }
        };

        let mut arg = Map::new();
        arg.insert("path".to_string(), Value::String(path.to_string()));
        arg.insert("mode".to_string(), mode_value);
        if let Some(autorename) = self.autorename {
            arg.insert("autorename".to_string(), Value::Bool(autorename));
        }
        if let Some(mute) = self.mute {
            arg.insert("mute".to_string(), Value::Bool(mute));
        }
        if let Some(strict_conflict) = self.strict_conflict {
            arg.insert("strict_conflict".to_string(), Value::Bool(strict_conflict));
        }
        if let Some(client_modified) = &self.client_modified {
            arg.insert(
                "client_modified".to_string(),
                Value::String(client_modified.clone()),
            );
        }

        let api_arg = kit::encode_dropbox_api_arg(&Value::Object(arg), PREFIX)?;
        let req = runtara_workflow_api::BlobToHttpRequest {
            destination: runtara_workflow_api::OutboundDestination::Connection(
                runtara_workflow_api::ConnectionTarget {
                    connection_id: connection_id.to_owned(),
                    url: "/2/files/upload".to_string(),
                    endpoint: Some("content".to_string()),
                    ai_provider: None,
                    aws_service: None,
                },
            ),
            method: "POST".to_string(),
            headers: vec![
                ("Dropbox-API-Arg".to_string(), api_arg),
                (
                    "Content-Type".to_string(),
                    "application/octet-stream".to_string(),
                ),
            ],
            body_mode: runtara_workflow_api::BlobUploadBodyMode::Raw,
            timeout_ms: Some(kit::MAX_CONTENT_TIMEOUT_MS),
            max_response_bytes: None,
        };
        Ok((blob_id, req))
    }
}

#[capability(
    id = "upload-from-blob",
    summary = "Upload a saved file to your Dropbox.",
    module = "dropbox",
    display_name = "Upload From BlobRef",
    description = "Stream a stored BlobRef directly to Dropbox via `content.dropboxapi.com` on the host without buffering file bytes in WASM memory.",
    side_effects = true,
    rate_limited = true
)]
pub async fn upload_from_blob(input: UploadFromBlobInput) -> Result<FileMetadata, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    let (blob_id, req) = input.blob_request(&connection.connection_id)?;

    #[cfg(target_arch = "wasm32")]
    {
        let resp = runtara_workflow_sdk::blob_to_http(&blob_id, &req)
            .await
            .map_err(|e| AgentError::transient("DROPBOX_BLOB_UPLOAD_FAILED", e.to_string()))?;
        let body_text = resp.body_text.unwrap_or_default();
        if !(200..300).contains(&resp.status) {
            return Err(AgentError::permanent(
                format!("DROPBOX_HTTP_{}", resp.status),
                format!("Dropbox upload failed (HTTP {}): {body_text}", resp.status),
            ));
        }
        serde_json::from_str::<FileMetadata>(&body_text).map_err(|e| {
            AgentError::permanent(
                "DROPBOX_INVALID_RESPONSE",
                format!("Could not parse Dropbox upload response as FileMetadata: {e}"),
            )
        })
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = (blob_id, req);
        Err(AgentError::permanent(
            "HOST_REQUIRED",
            "upload-from-blob requires a component host",
        ))
    }
}

#[cfg(test)]
mod blob_tests {
    use super::*;

    #[test]
    fn download_to_blob_request_uses_content_endpoint_and_api_arg() {
        let input = DownloadToBlobInput {
            _connection: None,
            path: "/Docs/invoice.pdf".into(),
            filename: None,
            content_type: None,
            max_bytes: Some(1_048_576),
            idempotency_key: Some("k1".into()),
        };
        let req = input.blob_request("conn_dbx").unwrap();
        assert_eq!(req.method, "POST");
        assert_eq!(req.filename.as_deref(), Some("invoice.pdf"));
        assert!(req.headers.iter().any(|(k, _)| k == "Dropbox-API-Arg"));
        match req.destination {
            runtara_workflow_api::OutboundDestination::Connection(t) => {
                assert_eq!(t.connection_id, "conn_dbx");
                assert_eq!(t.endpoint.as_deref(), Some("content"));
                assert_eq!(t.url, "/2/files/download");
            }
            _ => panic!("expected Connection destination"),
        }
    }

    #[test]
    fn upload_from_blob_validates_path_mode_and_blob_ref() {
        let valid_blob = json!({
            "$runtaraBlob": "blob_0123456789abcdef0123456789abcdef",
            "contentType": "application/pdf",
            "sizeBytes": 123
        });
        let input = UploadFromBlobInput {
            _connection: None,
            path: "/Docs/invoice.pdf".into(),
            blob: valid_blob.clone(),
            mode: Some("overwrite".into()),
            update_rev: None,
            autorename: Some(true),
            mute: None,
            strict_conflict: None,
            client_modified: None,
        };
        let (blob_id, req) = input.blob_request("conn_dbx").unwrap();
        assert_eq!(blob_id, "blob_0123456789abcdef0123456789abcdef");
        assert_eq!(req.method, "POST");
        assert!(req.headers.iter().any(|(k, _)| k == "Dropbox-API-Arg"));

        let bad_blob = UploadFromBlobInput {
            blob: json!("not-a-blob"),
            ..input
        };
        assert_eq!(
            bad_blob.blob_request("conn_dbx").unwrap_err().code,
            "INVALID_BLOB_REF"
        );
    }
}

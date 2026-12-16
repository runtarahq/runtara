// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Canonical opaque `BlobRef` handle for out-of-band binary objects.
//!
//! Workflow steps, checkpoints, trigger events, debug telemetry, and HITL
//! decisions carry a lightweight `BlobRef` JSON object rather than raw base64
//! file bytes:
//!
//! ```json
//! {
//!   "$runtaraBlob": "blob_019504a2-7c1e-7000-8000-abcdef123456",
//!   "filename": "invoice-2026-04.pdf",
//!   "contentType": "application/pdf",
//!   "sizeBytes": 14820411,
//!   "sha256": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
//! }
//! ```
//!
//! Bucket names, object keys, storage endpoints, connection IDs, and presigned
//! URLs never appear inside a `BlobRef`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Sentinel JSON key identifying a canonical `BlobRef` object.
pub const BLOB_REF_SENTINEL_KEY: &str = "$runtaraBlob";

/// Required prefix for every `BlobRef` identifier (`blob_<uuidv7>` or `blob_mock_<id>`).
pub const BLOB_ID_PREFIX: &str = "blob_";

/// Maximum byte length of a `blob_id`.
pub const MAX_BLOB_ID_BYTES: usize = 128;

/// Maximum byte length of a `BlobRef` `filename`.
pub const MAX_BLOB_FILENAME_BYTES: usize = 512;

/// Maximum byte length of a `BlobRef` `contentType`.
pub const MAX_BLOB_CONTENT_TYPE_BYTES: usize = 256;

/// Auto-offload threshold for legacy inline file inputs and webhook payloads (256 KiB),
/// aligned with `runtara_workflow_api::Caps::receipt_body_bytes`.
pub const BLOB_AUTO_OFFLOAD_THRESHOLD_BYTES: usize = 256 * 1024;

/// Opaque, tenant-scoped reference to a binary object stored in Runtara's
/// `BlobStore` (Tier 1 platform scratch or Tier 2 workspace BYO storage).
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BlobRef {
    /// Opaque blob identifier (`blob_<uuidv7>`).
    #[serde(rename = "$runtaraBlob")]
    pub blob_id: String,

    /// Optional original filename (informational; sanitized before HTTP headers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,

    /// MIME media type (e.g. `application/pdf`, `image/png`, `application/octet-stream`).
    pub content_type: String,

    /// Exact committed byte length of the underlying binary object.
    pub size_bytes: u64,

    /// 64-character lowercase hex SHA-256 digest of the raw bytes, once committed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

impl BlobRef {
    /// Validate all structural invariants of this `BlobRef`.
    pub fn validate(&self) -> Result<(), String> {
        validate_blob_id(&self.blob_id)?;
        validate_content_type(&self.content_type)?;
        if let Some(ref name) = self.filename {
            validate_filename(name)?;
        }
        if let Some(ref digest) = self.sha256
            && !is_valid_sha256_hex(digest)
        {
            return Err(format!(
                "BlobRef sha256 must be 64 lowercase hex characters, got {:?}",
                digest
            ));
        }
        Ok(())
    }

    /// Serialize this `BlobRef` to a `serde_json::Value`.
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).expect("BlobRef serialization is infallible")
    }

    /// If `value` is a JSON object containing the `"$runtaraBlob"` sentinel key,
    /// parse and validate it as a [`BlobRef`]. Returns `None` when `value` is not
    /// a `BlobRef` sentinel object.
    pub fn from_value(value: &Value) -> Option<Result<Self, String>> {
        let obj = value.as_object()?;
        if !obj.contains_key(BLOB_REF_SENTINEL_KEY) {
            return None;
        }
        Some(parse_and_validate_blob_ref(value))
    }
}

fn parse_and_validate_blob_ref(value: &Value) -> Result<BlobRef, String> {
    let parsed: BlobRef = serde_json::from_value(value.clone())
        .map_err(|err| format!("invalid BlobRef object: {err}"))?;
    parsed.validate()?;
    Ok(parsed)
}

/// Validate a `blob_id` string (`blob_<alnum|-|_>`, 6..=128 bytes, no path separators).
pub fn validate_blob_id(blob_id: &str) -> Result<(), String> {
    if !blob_id.starts_with(BLOB_ID_PREFIX) {
        return Err(format!(
            "blob_id must start with '{BLOB_ID_PREFIX}', got {blob_id:?}"
        ));
    }
    let suffix = &blob_id[BLOB_ID_PREFIX.len()..];
    if suffix.is_empty() {
        return Err("blob_id suffix must not be empty".to_owned());
    }
    if blob_id.len() > MAX_BLOB_ID_BYTES {
        return Err(format!(
            "blob_id exceeds maximum length of {MAX_BLOB_ID_BYTES} bytes"
        ));
    }
    if !suffix
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(format!(
            "blob_id contains invalid characters (only ASCII alphanumeric, '-', '_' allowed): {blob_id:?}"
        ));
    }
    Ok(())
}

/// Validate a MIME `contentType` string.
pub fn validate_content_type(content_type: &str) -> Result<(), String> {
    let trimmed = content_type.trim();
    if trimmed.is_empty() {
        return Err("BlobRef contentType must not be empty".to_owned());
    }
    if content_type.len() > MAX_BLOB_CONTENT_TYPE_BYTES {
        return Err(format!(
            "BlobRef contentType exceeds {MAX_BLOB_CONTENT_TYPE_BYTES} bytes"
        ));
    }
    if content_type
        .bytes()
        .any(|b| b < 0x20 || b == 0x7f || b == b'\r' || b == b'\n')
    {
        return Err("BlobRef contentType must not contain control characters".to_owned());
    }
    Ok(())
}

/// Validate an optional `filename` string.
pub fn validate_filename(filename: &str) -> Result<(), String> {
    if filename.len() > MAX_BLOB_FILENAME_BYTES {
        return Err(format!(
            "BlobRef filename exceeds {MAX_BLOB_FILENAME_BYTES} bytes"
        ));
    }
    if filename.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("BlobRef filename must not contain control characters".to_owned());
    }
    Ok(())
}

/// Whether `hex` is a valid 64-character lowercase SHA-256 hex digest.
pub fn is_valid_sha256_hex(hex: &str) -> bool {
    hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Returns `true` if `value` is a JSON object bearing the `"$runtaraBlob"` sentinel key.
pub fn is_blob_ref_value(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|obj| obj.contains_key(BLOB_REF_SENTINEL_KEY))
}

/// Recursively collect all distinct `blob_id`s from `"$runtaraBlob"` objects in `value`,
/// preserving first-seen order. Invalid sentinel objects are returned as an error.
pub fn collect_blob_ids(value: &Value) -> Result<Vec<String>, String> {
    let mut ids = Vec::new();
    collect_blob_ids_inner(value, &mut ids)?;
    Ok(ids)
}

fn collect_blob_ids_inner(value: &Value, out: &mut Vec<String>) -> Result<(), String> {
    match value {
        Value::Object(map) => {
            if map.contains_key(BLOB_REF_SENTINEL_KEY) {
                let blob = parse_and_validate_blob_ref(value)?;
                if !out.contains(&blob.blob_id) {
                    out.push(blob.blob_id);
                }
                return Ok(());
            }
            for v in map.values() {
                collect_blob_ids_inner(v, out)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for item in items {
                collect_blob_ids_inner(item, out)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Recursively collect all `"$runtaraBlob"` IDs that pass [`validate_blob_id`] on a
/// best-effort basis (ignoring malformed entries), for non-failing telemetry/UI helpers.
pub fn collect_blob_ids_lossy(value: &Value) -> Vec<String> {
    let mut ids = Vec::new();
    collect_blob_ids_lossy_inner(value, &mut ids);
    ids
}

fn collect_blob_ids_lossy_inner(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            if let Some(id) = map.get(BLOB_REF_SENTINEL_KEY).and_then(Value::as_str) {
                if validate_blob_id(id).is_ok() && !out.iter().any(|existing| existing == id) {
                    out.push(id.to_owned());
                }
                return;
            }
            for v in map.values() {
                collect_blob_ids_lossy_inner(v, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_blob_ids_lossy_inner(item, out);
            }
        }
        _ => {}
    }
}

/// What stands, inside a JSON string of an outbound request's body, where a
/// blob's base64 goes: `runtara-blob-base64:<blob id>`. A request names the
/// blobs it carries; the host replaces their markers as it sends the request
/// (`docs/ai-documents.md`).
pub const BLOB_BASE64_MARKER_PREFIX: &str = "runtara-blob-base64:";

/// The marker for `blob_id`'s base64.
pub fn blob_base64_marker(blob_id: &str) -> String {
    format!("{BLOB_BASE64_MARKER_PREFIX}{blob_id}")
}

/// Replace, in `body`, the marker of every blob in `base64_by_id` with that
/// blob's base64. A marker is the prefix followed by a whole blob id (its
/// characters run to the first that an id cannot hold), so one id is never
/// taken for the start of another. A marker of a blob not in `base64_by_id`
/// is left as it is. A blob in `base64_by_id` whose marker the body does not
/// hold is an error: the request named a blob it does not carry.
pub fn splice_blob_base64(
    body: &[u8],
    base64_by_id: &std::collections::BTreeMap<String, String>,
) -> Result<Vec<u8>, String> {
    let prefix = BLOB_BASE64_MARKER_PREFIX.as_bytes();
    let is_id_byte = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
    let extra: usize = base64_by_id.values().map(String::len).sum();
    let mut out = Vec::with_capacity(body.len() + extra);
    let mut used = std::collections::BTreeSet::new();
    let mut i = 0;
    while i < body.len() {
        if body[i..].starts_with(prefix) {
            let start = i + prefix.len();
            let mut end = start;
            while end < body.len() && is_id_byte(body[end]) {
                end += 1;
            }
            let id = std::str::from_utf8(&body[start..end]).unwrap_or_default();
            if let Some(base64) = base64_by_id.get(id) {
                out.extend_from_slice(base64.as_bytes());
                used.insert(id.to_owned());
                i = end;
                continue;
            }
        }
        out.push(body[i]);
        i += 1;
    }
    if let Some(missing) = base64_by_id.keys().find(|id| !used.contains(*id)) {
        return Err(format!(
            "the request names blob {missing} but its body does not carry it"
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod splice_tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn a_named_blob_is_replaced_wherever_its_marker_stands() {
        let body = format!(
            r#"{{"a":"{m}","b":"data:application/pdf;base64,{m}"}}"#,
            m = blob_base64_marker("blob_1")
        );
        let blobs = BTreeMap::from([("blob_1".to_owned(), "QUJD".to_owned())]);
        let out = splice_blob_base64(body.as_bytes(), &blobs).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            r#"{"a":"QUJD","b":"data:application/pdf;base64,QUJD"}"#
        );
    }

    #[test]
    fn one_id_is_not_taken_for_the_start_of_another() {
        let body = format!(
            r#"["{}","{}"]"#,
            blob_base64_marker("blob_1"),
            blob_base64_marker("blob_12")
        );
        let blobs = BTreeMap::from([("blob_1".to_owned(), "AA==".to_owned())]);
        let out = splice_blob_base64(body.as_bytes(), &blobs).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            format!(r#"["AA==","{}"]"#, blob_base64_marker("blob_12"))
        );
    }

    #[test]
    fn a_named_blob_the_body_does_not_carry_is_refused() {
        let blobs = BTreeMap::from([("blob_1".to_owned(), "AA==".to_owned())]);
        assert!(splice_blob_base64(br#"{"text":"hi"}"#, &blobs).is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn canonical_blob_ref_round_trips() {
        let raw = json!({
            "$runtaraBlob": "blob_019504a2-7c1e-7000-8000-abcdef123456",
            "filename": "invoice-2026-04.pdf",
            "contentType": "application/pdf",
            "sizeBytes": 14820411u64,
            "sha256": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        });
        let parsed = BlobRef::from_value(&raw)
            .expect("sentinel present")
            .expect("valid BlobRef");
        assert_eq!(parsed.blob_id, "blob_019504a2-7c1e-7000-8000-abcdef123456");
        assert_eq!(parsed.filename.as_deref(), Some("invoice-2026-04.pdf"));
        assert_eq!(parsed.content_type, "application/pdf");
        assert_eq!(parsed.size_bytes, 14820411);
        assert_eq!(parsed.to_value(), raw);
    }

    #[test]
    fn rejects_invalid_blob_ids_and_sha256() {
        for bad_id in [
            "",
            "blob_",
            "s3://bucket/key",
            "blob_../etc/passwd",
            "blob_a/b",
        ] {
            assert!(
                validate_blob_id(bad_id).is_err(),
                "expected err for {bad_id:?}"
            );
        }
        let bad_sha = json!({
            "$runtaraBlob": "blob_019504a2-7c1e-7000-8000-abcdef123456",
            "contentType": "application/pdf",
            "sizeBytes": 10,
            "sha256": "NOT-HEX"
        });
        assert!(BlobRef::from_value(&bad_sha).unwrap().is_err());

        let extra_topology = json!({
            "$runtaraBlob": "blob_019504a2-7c1e-7000-8000-abcdef123456",
            "contentType": "application/pdf",
            "sizeBytes": 10,
            "bucket": "secret-bucket"
        });
        assert!(BlobRef::from_value(&extra_topology).unwrap().is_err());
    }

    #[test]
    fn collect_blob_ids_deduplicates_in_order() {
        let payload = json!({
            "invoice": {
                "$runtaraBlob": "blob_1",
                "contentType": "application/pdf",
                "sizeBytes": 100
            },
            "pages": [
                {"$runtaraBlob": "blob_2", "contentType": "image/png", "sizeBytes": 50},
                {"$runtaraBlob": "blob_1", "contentType": "application/pdf", "sizeBytes": 100}
            ]
        });
        assert_eq!(
            collect_blob_ids(&payload).unwrap(),
            vec!["blob_1", "blob_2"]
        );
    }
}

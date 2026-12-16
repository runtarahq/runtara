// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Host-backed PDF processing agent — WebAssembly Component.
//!
//! Operates strictly on opaque `BlobRef` handles via `/v1/blobs/pdf`. Raw PDF
//! bytes are streamed and processed inside the host's bounded PDF engine
//! (never loaded into WASM guest memory or workflow checkpoints).

#![allow(clippy::result_large_err)]

pub use runtara_agent_kit::AgentError;
use runtara_agent_macro::{CapabilityInput, CapabilityOutput, capability};
use serde::{Deserialize, Serialize};
use serde_json::Value;

fn extract_blob_id(val: &Value) -> Result<String, AgentError> {
    if let Some(id) = val.as_str() {
        return Ok(id.to_owned());
    }
    if let Some(id) = val
        .as_object()
        .and_then(|o| o.get(runtara_dsl::blob_ref::BLOB_REF_SENTINEL_KEY))
        .and_then(Value::as_str)
    {
        return Ok(id.to_owned());
    }
    Err(AgentError::permanent(
        "INVALID_BLOB_REF",
        "expected a canonical BlobRef object {\"$runtaraBlob\": \"blob_...\"} or blob ID string",
    ))
}

// ============================================================================
// Capability 1: Inspect PDF
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "PDF Inspect Input")]
pub struct PdfInspectInput {
    #[field(
        display_name = "Document",
        description = "Canonical BlobRef ({ \"$runtaraBlob\": \"blob_...\" }) or blob ID string"
    )]
    pub blob: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "PDF Inspect Output")]
pub struct PdfInspectOutput {
    #[field(
        display_name = "Page Count",
        description = "Total number of pages in the PDF"
    )]
    pub page_count: u32,
    #[field(
        display_name = "Size (bytes)",
        description = "Exact byte size of the PDF blob"
    )]
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[field(
        display_name = "PDF Version",
        description = "Declared PDF header version (e.g. 1.7)"
    )]
    pub pdf_version: Option<String>,
    #[field(
        display_name = "Encrypted",
        description = "Whether the PDF has an encryption dictionary"
    )]
    pub encrypted: bool,
}

#[capability(
    id = "inspect",
    module = "pdf",
    display_name = "Inspect PDF",
    description = "Inspect a PDF BlobRef on the host to return page count, byte size, PDF version, and encryption status without loading PDF bytes into WASM.",
    side_effects = false,
    idempotent = true
)]
pub async fn inspect(input: PdfInspectInput) -> Result<PdfInspectOutput, AgentError> {
    let blob_id = extract_blob_id(&input.blob)?;
    let req = runtara_workflow_api::BlobPdfRequest {
        blob_id,
        operation: runtara_workflow_api::BlobPdfOperation::Inspect,
    };

    #[cfg(target_arch = "wasm32")]
    {
        let resp = runtara_workflow_sdk::blob_pdf(&req)
            .await
            .map_err(|e| AgentError::permanent("PDF_INSPECT_FAILED", e.to_string()))?;
        Ok(PdfInspectOutput {
            page_count: resp.page_count,
            size_bytes: resp.size_bytes,
            pdf_version: resp.pdf_version,
            encrypted: resp.encrypted,
        })
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = req;
        Err(AgentError::permanent(
            "HOST_REQUIRED",
            "pdf/inspect requires a component host with /v1/blobs/pdf",
        ))
    }
}

// ============================================================================
// Capability 2: Extract Text
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "PDF Extract Text Input")]
pub struct PdfExtractTextInput {
    #[field(
        display_name = "Document",
        description = "Canonical BlobRef ({ \"$runtaraBlob\": \"blob_...\" }) or blob ID string"
    )]
    pub blob: Value,
    #[serde(default)]
    #[field(
        display_name = "Start Page",
        description = "Optional 1-based first page to extract"
    )]
    pub start_page: Option<u32>,
    #[serde(default)]
    #[field(
        display_name = "End Page",
        description = "Optional 1-based last page (inclusive) to extract"
    )]
    pub end_page: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "PDF Extract Text Output")]
pub struct PdfExtractTextOutput {
    #[field(
        display_name = "Page Count",
        description = "Total number of pages in the PDF"
    )]
    pub page_count: u32,
    #[field(
        display_name = "Text",
        description = "Extracted text joined across the requested page range"
    )]
    pub text: String,
    #[field(
        display_name = "Pages Text",
        description = "Per-page extracted text list"
    )]
    pub pages_text: Vec<String>,
}

#[capability(
    id = "extract-text",
    module = "pdf",
    display_name = "Extract PDF Text",
    description = "Extract embedded text from a PDF BlobRef on the host (with optional 1-based page range) without loading PDF bytes into WASM.",
    side_effects = false,
    idempotent = true
)]
pub async fn extract_text(input: PdfExtractTextInput) -> Result<PdfExtractTextOutput, AgentError> {
    let blob_id = extract_blob_id(&input.blob)?;
    let req = runtara_workflow_api::BlobPdfRequest {
        blob_id,
        operation: runtara_workflow_api::BlobPdfOperation::ExtractText {
            start_page: input.start_page,
            end_page: input.end_page,
        },
    };

    #[cfg(target_arch = "wasm32")]
    {
        let resp = runtara_workflow_sdk::blob_pdf(&req)
            .await
            .map_err(|e| AgentError::permanent("PDF_EXTRACT_FAILED", e.to_string()))?;
        Ok(PdfExtractTextOutput {
            page_count: resp.page_count,
            text: resp.text.unwrap_or_default(),
            pages_text: resp.pages_text,
        })
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = req;
        Err(AgentError::permanent(
            "HOST_REQUIRED",
            "pdf/extract-text requires a component host with /v1/blobs/pdf",
        ))
    }
}

// ============================================================================
// Capability 3: Split Pages
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "PDF Split Pages Input")]
pub struct PdfSplitPagesInput {
    #[field(
        display_name = "Document",
        description = "Canonical BlobRef ({ \"$runtaraBlob\": \"blob_...\" }) or blob ID string"
    )]
    pub blob: Value,
    #[serde(default = "default_pages_per_chunk")]
    #[field(
        display_name = "Pages Per Chunk",
        description = "Number of pages per output PDF chunk (default: 10)",
        default = "10"
    )]
    pub pages_per_chunk: u32,
    #[serde(default)]
    #[field(
        display_name = "Max Output Blobs",
        description = "Optional cap on output chunk count (host ceiling: 100)"
    )]
    pub max_output_blobs: Option<u32>,
    #[serde(default)]
    #[field(
        display_name = "Idempotency Prefix",
        description = "Optional idempotency prefix for deterministic retry deduplication of chunk blobs"
    )]
    pub idempotency_prefix: Option<String>,
}

fn default_pages_per_chunk() -> u32 {
    10
}

#[derive(Debug, Clone, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "PDF Split Pages Output")]
pub struct PdfSplitPagesOutput {
    #[field(
        display_name = "Page Count",
        description = "Total number of pages in the source PDF"
    )]
    pub page_count: u32,
    #[field(
        display_name = "Chunks",
        description = "Ordered list of canonical BlobRef objects, one per split PDF chunk"
    )]
    pub chunks: Vec<Value>,
}

#[capability(
    id = "split-pages",
    module = "pdf",
    display_name = "Split PDF Pages",
    description = "Split a large PDF BlobRef into smaller bounded PDF BlobRef chunks on the host (suitable for parallel AI analysis or Bedrock 4.5 MiB limits).",
    side_effects = false,
    idempotent = true
)]
pub async fn split_pages(input: PdfSplitPagesInput) -> Result<PdfSplitPagesOutput, AgentError> {
    let blob_id = extract_blob_id(&input.blob)?;
    if input.pages_per_chunk == 0 {
        return Err(AgentError::permanent(
            "INVALID_INPUT",
            "pages_per_chunk must be >= 1",
        ));
    }
    let req = runtara_workflow_api::BlobPdfRequest {
        blob_id,
        operation: runtara_workflow_api::BlobPdfOperation::SplitPages {
            pages_per_chunk: input.pages_per_chunk,
            max_output_blobs: input.max_output_blobs,
            idempotency_prefix: input.idempotency_prefix,
        },
    };

    #[cfg(target_arch = "wasm32")]
    {
        let resp = runtara_workflow_sdk::blob_pdf(&req)
            .await
            .map_err(|e| AgentError::permanent("PDF_SPLIT_FAILED", e.to_string()))?;
        let chunks = resp
            .chunks
            .iter()
            .map(|c| {
                serde_json::to_value(c)
                    .map_err(|e| AgentError::permanent("PDF_BLOB_ENCODE", e.to_string()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(PdfSplitPagesOutput {
            page_count: resp.page_count,
            chunks,
        })
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = req;
        Err(AgentError::permanent(
            "HOST_REQUIRED",
            "pdf/split-pages requires a component host with /v1/blobs/pdf",
        ))
    }
}

// ============================================================================
// Metadata emitter + Wasm component plumbing
// ============================================================================

#[cfg(not(target_arch = "wasm32"))]
pub fn agent_info() -> runtara_dsl::agent_meta::AgentInfo {
    use runtara_dsl::agent_meta::{
        AgentInfo, CapabilityMeta, InputTypeMeta, OutputTypeMeta, capability_to_api_with_types,
    };
    use std::collections::HashMap;

    let caps: &[&'static CapabilityMeta] = &[
        &__CAPABILITY_META_INSPECT,
        &__CAPABILITY_META_EXTRACT_TEXT,
        &__CAPABILITY_META_SPLIT_PAGES,
    ];
    let input_types: HashMap<&'static str, &'static InputTypeMeta> = [
        (
            "PdfInspectInput",
            &__INPUT_META_PdfInspectInput as &InputTypeMeta,
        ),
        ("PdfExtractTextInput", &__INPUT_META_PdfExtractTextInput),
        ("PdfSplitPagesInput", &__INPUT_META_PdfSplitPagesInput),
    ]
    .into_iter()
    .collect();
    let output_types: HashMap<&'static str, &'static OutputTypeMeta> = [
        (
            "PdfInspectOutput",
            &__OUTPUT_META_PdfInspectOutput as &OutputTypeMeta,
        ),
        ("PdfExtractTextOutput", &__OUTPUT_META_PdfExtractTextOutput),
        ("PdfSplitPagesOutput", &__OUTPUT_META_PdfSplitPagesOutput),
    ]
    .into_iter()
    .collect();

    let capabilities = caps
        .iter()
        .map(|cap| {
            capability_to_api_with_types(
                cap,
                input_types.get(cap.input_type).copied(),
                output_types.get(cap.output_type).copied(),
                &output_types,
            )
        })
        .collect();

    AgentInfo {
        id: "pdf".into(),
        name: "PDF".into(),
        description:
            "Host-backed PDF inspection, text extraction, and page splitting over opaque BlobRefs."
                .into(),
        has_side_effects: false,
        supports_connections: false,
        integration_ids: Vec::new(),
        capabilities,
    }
}

runtara_agent_macro::agent_component!(
    agent = "pdf",
    capabilities = [inspect, extract_text, split_pages],
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_info_declares_three_pdf_capabilities() {
        let info = agent_info();
        assert_eq!(info.id, "pdf");
        let ids: Vec<&str> = info.capabilities.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["inspect", "extract-text", "split-pages"]);
    }

    #[test]
    fn extract_blob_id_accepts_sentinel_or_string() {
        let sentinel = serde_json::json!({
            "$runtaraBlob": "blob_01937c5a12347abc8000abcdef012345",
            "filename": "scan.pdf",
            "contentType": "application/pdf",
            "sizeBytes": 1234
        });
        assert_eq!(
            extract_blob_id(&sentinel).unwrap(),
            "blob_01937c5a12347abc8000abcdef012345"
        );
        assert_eq!(
            extract_blob_id(&Value::String("blob_abc".into())).unwrap(),
            "blob_abc"
        );
        assert!(extract_blob_id(&serde_json::json!({"foo": "bar"})).is_err());
    }
}

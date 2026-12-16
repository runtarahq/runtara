// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded host-side PDF inspection, text extraction, and page splitting.
//!
//! Executes strictly outside `runtara-run` guest linear memory with hard caps
//! on input bytes, page count, FlateDecode expansion (zip-bomb defense), output
//! chunk count, and wall-clock execution time.

use std::collections::HashMap;
use std::io::Read;

use flate2::read::ZlibDecoder;

/// Maximum input PDF size accepted by bounded PDF utilities (256 MiB).
pub const MAX_PDF_INPUT_BYTES: u64 = 256 * 1024 * 1024;

/// Maximum page count accepted per PDF document (`docs/blobref.md` §4.2(4)).
pub const MAX_PDF_PAGES: u32 = 1_000;

/// Maximum child chunk blobs emitted by `split-pages` in a single call.
pub const MAX_PDF_OUTPUT_BLOBS: u32 = 100;

/// Maximum decompressed bytes per content stream (zip-bomb guard: 16 MiB).
const MAX_STREAM_DECOMPRESSED_BYTES: usize = 16 * 1024 * 1024;

/// Maximum total extracted text bytes returned inline to a workflow (2 MiB).
const MAX_EXTRACTED_TEXT_BYTES: usize = 2 * 1024 * 1024;

/// Structured errors for bounded PDF operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfOpError {
    pub code: &'static str,
    pub message: String,
}

impl PdfOpError {
    pub fn invalid(msg: impl Into<String>) -> Self {
        Self {
            code: "PDF_INVALID",
            message: msg.into(),
        }
    }

    pub fn encrypted() -> Self {
        Self {
            code: "PDF_ENCRYPTED",
            message: "PDF document is encrypted; decrypt it before extraction or splitting".into(),
        }
    }

    pub fn limit(msg: impl Into<String>) -> Self {
        Self {
            code: "PDF_LIMIT_EXCEEDED",
            message: msg.into(),
        }
    }
}

/// Metadata extracted by `pdf/inspect`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfInspectInfo {
    pub pdf_version: Option<String>,
    pub page_count: u32,
    pub size_bytes: u64,
    pub encrypted: bool,
}

#[derive(Debug, Clone)]
struct PdfObject {
    body: Vec<u8>,
}

/// Parse PDF header version (e.g. `"1.7"` from `%PDF-1.7`).
fn parse_header_version(bytes: &[u8]) -> Result<Option<String>, PdfOpError> {
    let probe = &bytes[..bytes.len().min(1024)];
    let Some(pos) = find_subslice(probe, b"%PDF-") else {
        return Err(PdfOpError::invalid("input does not have a %PDF- header"));
    };
    let rest = &probe[pos + 5..];
    let end = rest
        .iter()
        .position(|&b| b == b'\r' || b == b'\n' || b == b' ')
        .unwrap_or(rest.len().min(16));
    let ver = String::from_utf8_lossy(&rest[..end]).trim().to_owned();
    Ok((!ver.is_empty()).then_some(ver))
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Detect whether the PDF declares an `/Encrypt` trailer or dictionary entry.
fn is_encrypted(bytes: &[u8]) -> bool {
    find_subslice(bytes, b"/Encrypt ").is_some()
        || find_subslice(bytes, b"/Encrypt\n").is_some()
        || find_subslice(bytes, b"/Encrypt\r").is_some()
        || find_subslice(bytes, b"/Encrypt<<").is_some()
        || find_subslice(bytes, b"/Encrypt[").is_some()
}

/// Extract indirect objects `N G obj ... endobj` in document order.
fn parse_objects(bytes: &[u8]) -> HashMap<u32, PdfObject> {
    let mut objects = HashMap::new();
    let mut i = 0usize;
    let len = bytes.len();
    while i < len {
        // Look for `<digits> <digits> obj` at line/delimiter boundary.
        if bytes[i].is_ascii_digit()
            && (i == 0 || matches!(bytes[i - 1], b'\n' | b'\r' | b' ' | b'\t'))
            && let Some((obj_num, after_obj)) = parse_obj_header(bytes, i)
            && let Some(end_rel) = find_subslice(&bytes[after_obj..], b"endobj")
        {
            let body = bytes[after_obj..after_obj + end_rel].to_vec();
            objects.insert(obj_num, PdfObject { body });
            i = after_obj + end_rel + 6;
            continue;
        }
        i += 1;
    }
    objects
}

fn parse_obj_header(bytes: &[u8], start: usize) -> Option<(u32, usize)> {
    let mut idx = start;
    while idx < bytes.len() && bytes[idx].is_ascii_digit() {
        idx += 1;
    }
    if idx == start {
        return None;
    }
    let obj_num: u32 = std::str::from_utf8(&bytes[start..idx]).ok()?.parse().ok()?;
    if idx >= bytes.len() || !bytes[idx].is_ascii_whitespace() {
        return None;
    }
    while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
        idx += 1;
    }
    let gen_start = idx;
    while idx < bytes.len() && bytes[idx].is_ascii_digit() {
        idx += 1;
    }
    if idx == gen_start {
        return None;
    }
    if idx >= bytes.len() || !bytes[idx].is_ascii_whitespace() {
        return None;
    }
    while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
        idx += 1;
    }
    if bytes.get(idx..idx + 3) != Some(b"obj") {
        return None;
    }
    let after = idx + 3;
    if after < bytes.len() && !matches!(bytes[after], b'\r' | b'\n' | b' ' | b'\t' | b'<' | b'[') {
        return None;
    }
    Some((obj_num, after))
}

/// Check if an object dictionary represents a leaf `/Type /Page` (not `/Type /Pages`).
fn is_leaf_page(body: &[u8]) -> bool {
    // Only inspect header before any `stream`.
    let dict = match find_subslice(body, b"stream") {
        Some(pos) => &body[..pos],
        None => body,
    };
    let mut search = dict;
    while let Some(pos) = find_subslice(search, b"/Type") {
        let mut after = &search[pos + 5..];
        while let Some(&b) = after.first() {
            if b.is_ascii_whitespace() {
                after = &after[1..];
            } else {
                break;
            }
        }
        if after.starts_with(b"/Page") {
            let next = after.get(5).copied();
            if next != Some(b's') && !next.is_some_and(|b| b.is_ascii_alphanumeric()) {
                return true;
            }
        }
        search = &search[pos + 5..];
    }
    false
}

/// Collect ordered leaf page object numbers by walking `/Pages` `/Kids` if present,
/// falling back to sorted `/Type /Page` object numbers.
fn ordered_page_ids(objects: &HashMap<u32, PdfObject>) -> Vec<u32> {
    // Try finding a `/Type /Pages` root with `/Kids [...]` and no `/Parent`.
    let root_pages = objects.iter().find_map(|(&id, obj)| {
        let dict = match find_subslice(&obj.body, b"stream") {
            Some(pos) => &obj.body[..pos],
            None => &obj.body,
        };
        if find_subslice(dict, b"/Pages").is_some()
            && find_subslice(dict, b"/Kids").is_some()
            && find_subslice(dict, b"/Parent").is_none()
        {
            Some(id)
        } else {
            None
        }
    });

    if let Some(root_id) = root_pages {
        let mut out = Vec::new();
        let mut visited = std::collections::HashSet::new();
        collect_kids_recursive(root_id, objects, &mut visited, &mut out);
        if !out.is_empty() {
            return out;
        }
    }

    let mut pages: Vec<u32> = objects
        .iter()
        .filter(|(_, obj)| is_leaf_page(&obj.body))
        .map(|(&id, _)| id)
        .collect();
    pages.sort_unstable();
    pages
}

fn collect_kids_recursive(
    node_id: u32,
    objects: &HashMap<u32, PdfObject>,
    visited: &mut std::collections::HashSet<u32>,
    out: &mut Vec<u32>,
) {
    if !visited.insert(node_id) || out.len() > MAX_PDF_PAGES as usize {
        return;
    }
    let Some(obj) = objects.get(&node_id) else {
        return;
    };
    if is_leaf_page(&obj.body) {
        out.push(node_id);
        return;
    }
    for kid in extract_ref_list(&obj.body, b"/Kids") {
        collect_kids_recursive(kid, objects, visited, out);
    }
}

fn extract_ref_list(dict: &[u8], key: &[u8]) -> Vec<u32> {
    let Some(pos) = find_subslice(dict, key) else {
        return Vec::new();
    };
    let rest = &dict[pos + key.len()..];
    let trimmed = skip_ws(rest);
    if trimmed.starts_with(b"[") {
        if let Some(end) = trimmed.iter().position(|&b| b == b']') {
            return parse_indirect_refs(&trimmed[1..end]);
        }
    } else if let Some(first) = parse_indirect_refs(trimmed).into_iter().next() {
        return vec![first];
    }
    Vec::new()
}

fn skip_ws(mut s: &[u8]) -> &[u8] {
    while let Some(&b) = s.first() {
        if b.is_ascii_whitespace() {
            s = &s[1..];
        } else {
            break;
        }
    }
    s
}

fn parse_indirect_refs(slice: &[u8]) -> Vec<u32> {
    let text = String::from_utf8_lossy(slice);
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 2 < tokens.len() {
        if tokens[i + 2] == "R"
            && let (Ok(num), Ok(_gen)) = (tokens[i].parse::<u32>(), tokens[i + 1].parse::<u32>())
        {
            out.push(num);
            i += 3;
            continue;
        }
        i += 1;
    }
    out
}

/// Extract raw or FlateDecode-decompressed stream payload from an indirect object.
fn extract_stream_bytes(body: &[u8]) -> Result<Option<Vec<u8>>, PdfOpError> {
    let Some(stream_pos) = find_subslice(body, b"stream") else {
        return Ok(None);
    };
    let dict = &body[..stream_pos];
    let mut data_start = stream_pos + 6;
    if body.get(data_start..data_start + 2) == Some(b"\r\n") {
        data_start += 2;
    } else if matches!(body.get(data_start), Some(b'\n' | b'\r')) {
        data_start += 1;
    }
    let Some(end_rel) = find_subslice(&body[data_start..], b"endstream") else {
        return Ok(None);
    };
    let mut raw = &body[data_start..data_start + end_rel];
    while raw.ends_with(b"\n") || raw.ends_with(b"\r") {
        raw = &raw[..raw.len() - 1];
    }
    if find_subslice(dict, b"/FlateDecode").is_some() {
        let mut decoder = ZlibDecoder::new(raw).take((MAX_STREAM_DECOMPRESSED_BYTES + 1) as u64);
        let mut out = Vec::new();
        decoder.read_to_end(&mut out).map_err(|e| {
            PdfOpError::invalid(format!("failed to inflate PDF FlateDecode stream: {e}"))
        })?;
        if out.len() > MAX_STREAM_DECOMPRESSED_BYTES {
            return Err(PdfOpError::limit(format!(
                "PDF stream exceeded {MAX_STREAM_DECOMPRESSED_BYTES}-byte decompression limit"
            )));
        }
        Ok(Some(out))
    } else {
        if raw.len() > MAX_STREAM_DECOMPRESSED_BYTES {
            return Err(PdfOpError::limit(format!(
                "PDF stream exceeded {MAX_STREAM_DECOMPRESSED_BYTES}-byte limit"
            )));
        }
        Ok(Some(raw.to_vec()))
    }
}

/// Extract literal string text from PDF content stream text operators (`(...) Tj`, `[...] TJ`).
fn extract_text_from_content_stream(stream: &[u8]) -> String {
    let mut out = String::new();
    let mut i = 0;
    let len = stream.len();
    while i < len {
        if stream[i] == b'(' {
            let mut s = String::new();
            let mut depth = 1usize;
            i += 1;
            while i < len && depth > 0 {
                match stream[i] {
                    b'\\' if i + 1 < len => {
                        i += 1;
                        match stream[i] {
                            b'n' => s.push('\n'),
                            b'r' => s.push('\r'),
                            b't' => s.push('\t'),
                            b'(' | b')' | b'\\' => s.push(stream[i] as char),
                            other => s.push(other as char),
                        }
                    }
                    b'(' => {
                        depth += 1;
                        s.push('(');
                    }
                    b')' => {
                        depth -= 1;
                        if depth > 0 {
                            s.push(')');
                        }
                    }
                    b => {
                        if b.is_ascii() {
                            s.push(b as char);
                        }
                    }
                }
                i += 1;
            }
            if !s.is_empty() {
                if !out.is_empty() && !out.ends_with('\n') && !out.ends_with(' ') {
                    out.push(' ');
                }
                out.push_str(&s);
            }
            continue;
        }
        i += 1;
    }
    out.trim().to_owned()
}

/// Inspect PDF metadata and page count under strict caps.
pub fn inspect_pdf(bytes: &[u8]) -> Result<PdfInspectInfo, PdfOpError> {
    let size_bytes = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if size_bytes > MAX_PDF_INPUT_BYTES {
        return Err(PdfOpError::limit(format!(
            "PDF input of {size_bytes} bytes exceeds MAX_PDF_INPUT_BYTES ({MAX_PDF_INPUT_BYTES})"
        )));
    }
    let pdf_version = parse_header_version(bytes)?;
    let encrypted = is_encrypted(bytes);
    let objects = parse_objects(bytes);
    let pages = ordered_page_ids(&objects);
    let page_count = u32::try_from(pages.len()).unwrap_or(u32::MAX);
    if page_count > MAX_PDF_PAGES {
        return Err(PdfOpError::limit(format!(
            "PDF page count {page_count} exceeds MAX_PDF_PAGES ({MAX_PDF_PAGES})"
        )));
    }
    Ok(PdfInspectInfo {
        pdf_version,
        page_count,
        size_bytes,
        encrypted,
    })
}

/// Extract embedded text for a bounded 1-based page range.
pub fn extract_text_pdf(
    bytes: &[u8],
    start_page: Option<u32>,
    end_page: Option<u32>,
) -> Result<(PdfInspectInfo, Vec<String>), PdfOpError> {
    let info = inspect_pdf(bytes)?;
    if info.encrypted {
        return Err(PdfOpError::encrypted());
    }
    let objects = parse_objects(bytes);
    let page_ids = ordered_page_ids(&objects);
    let start_idx = start_page.unwrap_or(1).saturating_sub(1) as usize;
    let end_idx = end_page
        .map(|p| (p as usize).min(page_ids.len()))
        .unwrap_or(page_ids.len());
    if start_idx >= end_idx || page_ids.is_empty() {
        return Ok((info, Vec::new()));
    }

    let mut pages_text = Vec::with_capacity(end_idx - start_idx);
    let mut total_text_bytes = 0usize;
    for &page_id in &page_ids[start_idx..end_idx] {
        let mut page_text = String::new();
        if let Some(page_obj) = objects.get(&page_id) {
            for content_id in extract_ref_list(&page_obj.body, b"/Contents") {
                if let Some(content_obj) = objects.get(&content_id)
                    && let Some(stream_bytes) = extract_stream_bytes(&content_obj.body)?
                {
                    let extracted = extract_text_from_content_stream(&stream_bytes);
                    if !extracted.is_empty() {
                        if !page_text.is_empty() {
                            page_text.push('\n');
                        }
                        page_text.push_str(&extracted);
                    }
                }
            }
        }
        total_text_bytes = total_text_bytes.saturating_add(page_text.len());
        if total_text_bytes > MAX_EXTRACTED_TEXT_BYTES {
            return Err(PdfOpError::limit(format!(
                "extracted PDF text exceeded {MAX_EXTRACTED_TEXT_BYTES}-byte limit"
            )));
        }
        pages_text.push(page_text);
    }
    Ok((info, pages_text))
}

/// Split a PDF into valid standalone PDF byte buffers of `pages_per_chunk` pages each.
pub fn split_pdf_pages(
    bytes: &[u8],
    pages_per_chunk: u32,
    max_output_blobs: Option<u32>,
) -> Result<(PdfInspectInfo, Vec<Vec<u8>>), PdfOpError> {
    if pages_per_chunk == 0 {
        return Err(PdfOpError::invalid("pages_per_chunk must be >= 1"));
    }
    let info = inspect_pdf(bytes)?;
    if info.encrypted {
        return Err(PdfOpError::encrypted());
    }
    let objects = parse_objects(bytes);
    let page_ids = ordered_page_ids(&objects);
    if page_ids.is_empty() {
        return Err(PdfOpError::invalid("PDF contains no recognizable pages"));
    }

    let chunk_size = pages_per_chunk as usize;
    let max_chunks = max_output_blobs
        .unwrap_or(MAX_PDF_OUTPUT_BLOBS)
        .min(MAX_PDF_OUTPUT_BLOBS) as usize;
    let total_chunks = page_ids.len().div_ceil(chunk_size);
    if total_chunks > max_chunks {
        return Err(PdfOpError::limit(format!(
            "split would produce {total_chunks} chunks, exceeding limit of {max_chunks}"
        )));
    }

    let mut chunks = Vec::with_capacity(total_chunks);
    for page_slice in page_ids.chunks(chunk_size) {
        let mut page_streams = Vec::with_capacity(page_slice.len());
        for &page_id in page_slice {
            let mut combined_stream = Vec::new();
            if let Some(page_obj) = objects.get(&page_id) {
                for content_id in extract_ref_list(&page_obj.body, b"/Contents") {
                    if let Some(content_obj) = objects.get(&content_id)
                        && let Some(stream_bytes) = extract_stream_bytes(&content_obj.body)?
                    {
                        if !combined_stream.is_empty() {
                            combined_stream.push(b'\n');
                        }
                        combined_stream.extend_from_slice(&stream_bytes);
                    }
                }
            }
            page_streams.push(combined_stream);
        }
        chunks.push(build_minimal_pdf(&page_streams));
    }

    Ok((info, chunks))
}

/// Build a valid PDF 1.4 document containing one `/Page` per content stream.
pub fn build_minimal_pdf(page_streams: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"%PDF-1.4\n");

    // Object 1: Catalog, Object 2: Pages, Object 3: Font (Helvetica),
    // then for each page i: Page obj = 4 + 2*i, Content obj = 5 + 2*i.
    let mut offsets: Vec<usize> = Vec::new();
    let num_pages = page_streams.len();
    let kids: String = (0..num_pages)
        .map(|i| format!("{} 0 R", 4 + 2 * i))
        .collect::<Vec<_>>()
        .join(" ");

    // 1: Catalog
    offsets.push(out.len());
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    // 2: Pages
    offsets.push(out.len());
    out.extend_from_slice(
        format!("2 0 obj\n<< /Type /Pages /Kids [{kids}] /Count {num_pages} >>\nendobj\n")
            .as_bytes(),
    );

    // 3: Standard Type1 Font
    offsets.push(out.len());
    out.extend_from_slice(
        b"3 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n",
    );

    for (i, stream) in page_streams.iter().enumerate() {
        let page_obj = 4 + 2 * i;
        let content_obj = 5 + 2 * i;
        offsets.push(out.len());
        out.extend_from_slice(
            format!(
                "{page_obj} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents {content_obj} 0 R >>\nendobj\n"
            )
            .as_bytes(),
        );
        offsets.push(out.len());
        out.extend_from_slice(
            format!(
                "{content_obj} 0 obj\n<< /Length {} >>\nstream\n",
                stream.len()
            )
            .as_bytes(),
        );
        out.extend_from_slice(stream);
        out.extend_from_slice(b"\nendstream\nendobj\n");
    }

    let xref_offset = out.len();
    let total_objs = offsets.len() + 1;
    out.extend_from_slice(format!("xref\n0 {total_objs}\n0000000000 65535 f \n").as_bytes());
    for off in offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {total_objs} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n")
            .as_bytes(),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_three_page_pdf() -> Vec<u8> {
        build_minimal_pdf(&[
            b"BT /F1 12 Tf 72 720 Td (Invoice Page 1) Tj ET".to_vec(),
            b"BT /F1 12 Tf 72 720 Td (Line Items Page 2) Tj ET".to_vec(),
            b"BT /F1 12 Tf 72 720 Td (Totals Page 3) Tj ET".to_vec(),
        ])
    }

    #[test]
    fn inspect_extract_and_split_multipage_pdf() {
        let pdf = sample_three_page_pdf();
        let info = inspect_pdf(&pdf).unwrap();
        assert_eq!(info.page_count, 3);
        assert_eq!(info.pdf_version.as_deref(), Some("1.4"));
        assert!(!info.encrypted);

        let (_info, pages) = extract_text_pdf(&pdf, Some(1), Some(3)).unwrap();
        assert_eq!(
            pages,
            vec!["Invoice Page 1", "Line Items Page 2", "Totals Page 3"]
        );

        let (_info, chunks) = split_pdf_pages(&pdf, 2, None).unwrap();
        assert_eq!(chunks.len(), 2);
        assert_eq!(inspect_pdf(&chunks[0]).unwrap().page_count, 2);
        assert_eq!(inspect_pdf(&chunks[1]).unwrap().page_count, 1);

        let (_c2_info, c2_text) = extract_text_pdf(&chunks[1], None, None).unwrap();
        assert_eq!(c2_text, vec!["Totals Page 3"]);
    }

    #[test]
    fn rejects_invalid_and_encrypted_pdfs_and_enforces_chunk_cap() {
        assert_eq!(inspect_pdf(b"not a pdf").unwrap_err().code, "PDF_INVALID");

        let encrypted =
            b"%PDF-1.7\n1 0 obj << /Type /Catalog >> endobj\ntrailer << /Encrypt 2 0 R >>\n%%EOF";
        let info = inspect_pdf(encrypted).unwrap();
        assert!(info.encrypted);
        assert_eq!(
            extract_text_pdf(encrypted, None, None).unwrap_err().code,
            "PDF_ENCRYPTED"
        );

        let pdf = sample_three_page_pdf();
        assert_eq!(
            split_pdf_pages(&pdf, 1, Some(2)).unwrap_err().code,
            "PDF_LIMIT_EXCEEDED"
        );
    }
}

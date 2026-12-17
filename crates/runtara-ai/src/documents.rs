// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Documents a model reads (`docs/ai-documents.md`).
//!
//! A document is a blob (`UserContent::Document`). Each provider writes it as
//! its own native block, with a marker where the blob's base64 goes, and
//! names the blob on the request; the host fills the bytes in as it sends
//! the request. What a provider takes (media types, sizes, counts) is checked
//! here, before anything is sent: a document it cannot take fails, and is
//! not altered to fit.

use serde_json::{Value, json};

use crate::completion::{CompletionError, CompletionRequest};
use crate::message::{DocumentRef, Message, ToolResultContent, UserContent};

/// Whose request a document goes into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wire {
    Anthropic,
    /// OpenAI's own API.
    OpenAi,
    /// An OpenAI-compatible API: OpenAI's shape, and its operator's limits,
    /// which only it knows.
    OpenAiCompatible,
    Gemini,
    Bedrock,
}

impl Wire {
    fn name(self) -> &'static str {
        match self {
            Wire::Anthropic => "Anthropic",
            Wire::OpenAi => "OpenAI",
            Wire::OpenAiCompatible => "the OpenAI-compatible API",
            Wire::Gemini => "Gemini",
            Wire::Bedrock => "Bedrock",
        }
    }
}

/// What a document is to a provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Document,
    Image,
}

/// The media type without its parameters, in lower case.
fn media_type(doc: &DocumentRef) -> String {
    doc.content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

/// What `wire` takes a document of this media type as, if it takes it.
fn kind(wire: Wire, media: &str) -> Option<Kind> {
    const IMAGES: [&str; 4] = ["image/jpeg", "image/png", "image/gif", "image/webp"];
    match wire {
        Wire::Anthropic | Wire::OpenAi | Wire::OpenAiCompatible => match media {
            "application/pdf" => Some(Kind::Document),
            m if IMAGES.contains(&m) => Some(Kind::Image),
            _ => None,
        },
        Wire::Gemini => match media {
            "application/pdf" | "text/plain" => Some(Kind::Document),
            "image/jpeg" | "image/png" | "image/webp" | "image/heic" | "image/heif" => {
                Some(Kind::Image)
            }
            _ => None,
        },
        Wire::Bedrock => {
            if bedrock_document_format(media).is_some() {
                Some(Kind::Document)
            } else if bedrock_image_format(media).is_some() {
                Some(Kind::Image)
            } else {
                None
            }
        }
    }
}

fn bedrock_document_format(media: &str) -> Option<&'static str> {
    Some(match media {
        "application/pdf" => "pdf",
        "text/csv" => "csv",
        "application/msword" => "doc",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => "docx",
        "application/vnd.ms-excel" => "xls",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => "xlsx",
        "text/html" => "html",
        "text/plain" => "txt",
        "text/markdown" => "md",
        _ => return None,
    })
}

fn bedrock_image_format(media: &str) -> Option<&'static str> {
    Some(match media {
        "image/png" => "png",
        "image/jpeg" => "jpeg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => return None,
    })
}

/// A provider's published limits on inline documents, in raw bytes (before
/// base64). `None`: no limit of that kind, or one only the provider knows.
struct Limits {
    /// All documents and images of one request together.
    per_request: Option<u64>,
    per_document: Option<u64>,
    per_image: Option<u64>,
    documents: Option<usize>,
    images: Option<usize>,
}

fn limits(wire: Wire) -> Limits {
    const MB: u64 = 1_000_000;
    match wire {
        // A request of at most 32 MB, base64 included.
        Wire::Anthropic => Limits {
            per_request: Some(32 * MB * 3 / 4),
            per_document: None,
            per_image: Some(5 * MB),
            documents: None,
            images: Some(100),
        },
        // At most 32 MB of files in a request; 20 MB an image.
        Wire::OpenAi => Limits {
            per_request: Some(32 * MB),
            per_document: None,
            per_image: Some(20 * MB),
            documents: None,
            images: None,
        },
        Wire::OpenAiCompatible => Limits {
            per_request: None,
            per_document: None,
            per_image: None,
            documents: None,
            images: None,
        },
        // Inline data: a request of at most 20 MB, base64 included.
        Wire::Gemini => Limits {
            per_request: Some(20 * MB * 3 / 4),
            per_document: None,
            per_image: None,
            documents: None,
            images: None,
        },
        // Converse: 4.5 MB a document and 5 of them; 3.75 MB an image and 20.
        Wire::Bedrock => Limits {
            per_request: None,
            per_document: Some(4_500_000),
            per_image: Some(3_750_000),
            documents: Some(5),
            images: Some(20),
        },
    }
}

/// Every document of a request: in user messages, and in tool results.
fn documents(request: &CompletionRequest) -> impl Iterator<Item = &DocumentRef> {
    request
        .chat_history
        .iter()
        .chain([&request.prompt])
        .flat_map(|message| match message {
            Message::User { content } => content.iter().collect::<Vec<_>>(),
            Message::Assistant { .. } => Vec::new(),
        })
        .flat_map(|content| match content {
            UserContent::Document(doc) => vec![doc],
            UserContent::ToolResult(result) => result
                .content
                .iter()
                .filter_map(|part| match part {
                    ToolResultContent::Document(doc) => Some(doc),
                    ToolResultContent::Text(_) => None,
                })
                .collect(),
            UserContent::Text(_) => Vec::new(),
        })
}

/// The blobs a request carries, each once, in the order they appear.
pub(crate) fn blob_ids(request: &CompletionRequest) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for doc in documents(request) {
        if !ids.contains(&doc.blob_id) {
            ids.push(doc.blob_id.clone());
        }
    }
    ids
}

fn unsupported(message: String) -> CompletionError {
    CompletionError::Unsupported(message)
}

fn too_large(message: String) -> CompletionError {
    CompletionError::DocumentTooLarge(message)
}

/// Whether `wire` takes every document of `request`, by media type, size and
/// count.
pub(crate) fn check(wire: Wire, request: &CompletionRequest) -> Result<(), CompletionError> {
    let limits = limits(wire);
    let (mut total, mut documents_seen, mut images_seen) = (0u64, 0usize, 0usize);
    for doc in documents(request) {
        let media = media_type(doc);
        let label = doc.filename.as_deref().unwrap_or(&doc.blob_id);
        let Some(kind) = kind(wire, &media) else {
            return Err(unsupported(format!(
                "{} does not read documents of type {media} ({label})",
                wire.name()
            )));
        };
        let (cap, count, seen) = match kind {
            Kind::Document => (limits.per_document, limits.documents, &mut documents_seen),
            Kind::Image => (limits.per_image, limits.images, &mut images_seen),
        };
        *seen += 1;
        if let Some(count) = count
            && *seen > count
        {
            return Err(too_large(format!(
                "{} takes at most {count} {} in a request",
                wire.name(),
                if kind == Kind::Image {
                    "images"
                } else {
                    "documents"
                }
            )));
        }
        let Some(size) = doc.size_bytes else { continue };
        if let Some(cap) = cap
            && size > cap
        {
            return Err(too_large(format!(
                "{label} is {size} bytes; {} takes at most {cap} bytes for one",
                wire.name()
            )));
        }
        total += size;
        if let Some(cap) = limits.per_request
            && total > cap
        {
            return Err(too_large(format!(
                "the documents of this request come to more than {cap} bytes, which {} does not take in one request",
                wire.name()
            )));
        }
    }
    Ok(())
}

fn marker(doc: &DocumentRef) -> String {
    runtara_dsl::blob_ref::blob_base64_marker(&doc.blob_id)
}

/// An Anthropic `document` or `image` block.
pub(crate) fn anthropic_block(doc: &DocumentRef) -> Value {
    let media = media_type(doc);
    let kind = if kind(Wire::Anthropic, &media) == Some(Kind::Image) {
        "image"
    } else {
        "document"
    };
    json!({
        "type": kind,
        "source": {"type": "base64", "media_type": media, "data": marker(doc)}
    })
}

/// An OpenAI `file` or `image_url` content part.
pub(crate) fn openai_part(doc: &DocumentRef) -> Value {
    let media = media_type(doc);
    let data = format!("data:{media};base64,{}", marker(doc));
    if kind(Wire::OpenAi, &media) == Some(Kind::Image) {
        json!({"type": "image_url", "image_url": {"url": data}})
    } else {
        json!({
            "type": "file",
            "file": {
                "filename": doc.filename.clone().unwrap_or_else(|| format!("{}.pdf", doc.blob_id)),
                "file_data": data
            }
        })
    }
}

/// A Gemini `inline_data` part.
pub(crate) fn gemini_part(doc: &DocumentRef) -> Value {
    json!({"inline_data": {"mime_type": media_type(doc), "data": marker(doc)}})
}

/// A Bedrock Converse `document` or `image` block. A document's name is
/// what Bedrock allows in one (letters, digits, single spaces, hyphens,
/// parentheses, brackets), made unique by its position.
pub(crate) fn bedrock_block(doc: &DocumentRef, position: usize) -> Value {
    let media = media_type(doc);
    if let Some(format) = bedrock_image_format(&media) {
        return json!({"image": {"format": format, "source": {"bytes": marker(doc)}}});
    }
    let format = bedrock_document_format(&media).unwrap_or("pdf");
    let stem = doc
        .filename
        .as_deref()
        .map(|name| name.rsplit_once('.').map_or(name, |(stem, _)| stem))
        .unwrap_or("document");
    let mut name = String::new();
    for c in stem.chars() {
        let c = if c.is_ascii_alphanumeric() || matches!(c, '-' | '(' | ')' | '[' | ']') {
            c
        } else {
            ' '
        };
        if !(c == ' ' && (name.is_empty() || name.ends_with(' '))) {
            name.push(c);
        }
    }
    let name: String = name.trim_end().chars().take(60).collect();
    let name = if name.is_empty() {
        format!("document {position}")
    } else {
        format!("{name} {position}")
    };
    json!({"document": {"format": format, "name": name, "source": {"bytes": marker(doc)}}})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::OneOrMany;
    use crate::completion::CompletionRequestBuilder;

    fn doc(id: &str, media: &str, size: u64) -> DocumentRef {
        DocumentRef {
            blob_id: id.into(),
            filename: Some(format!("{id}.bin")),
            content_type: media.into(),
            size_bytes: Some(size),
        }
    }

    fn request(docs: Vec<DocumentRef>) -> CompletionRequest {
        let mut content: Vec<UserContent> = docs.into_iter().map(UserContent::Document).collect();
        content.push(UserContent::text("read it"));
        CompletionRequestBuilder::new(Message::User {
            content: OneOrMany::many(content).unwrap(),
        })
        .build()
    }

    #[test]
    fn a_request_names_each_blob_once() {
        let req = request(vec![
            doc("blob_a", "application/pdf", 1),
            doc("blob_b", "image/png", 1),
            doc("blob_a", "application/pdf", 1),
        ]);
        assert_eq!(blob_ids(&req), vec!["blob_a", "blob_b"]);
    }

    #[test]
    fn a_type_the_provider_does_not_read_is_refused() {
        let req = request(vec![doc("blob_a", "text/plain", 1)]);
        assert!(matches!(
            check(Wire::Anthropic, &req),
            Err(CompletionError::Unsupported(_))
        ));
        assert!(check(Wire::Gemini, &req).is_ok());
        assert!(check(Wire::Bedrock, &req).is_ok());
    }

    #[test]
    fn bedrock_limits_a_document_and_their_count() {
        let big = request(vec![doc("blob_a", "application/pdf", 4_500_001)]);
        assert!(matches!(
            check(Wire::Bedrock, &big),
            Err(CompletionError::DocumentTooLarge(_))
        ));
        let many = request(
            (0..6)
                .map(|i| doc(&format!("blob_{i}"), "application/pdf", 10))
                .collect(),
        );
        assert!(matches!(
            check(Wire::Bedrock, &many),
            Err(CompletionError::DocumentTooLarge(_))
        ));
    }

    #[test]
    fn a_request_over_the_providers_total_is_refused() {
        let req = request(vec![
            doc("blob_a", "application/pdf", 10_000_000),
            doc("blob_b", "application/pdf", 10_000_000),
        ]);
        assert!(check(Wire::Gemini, &req).is_err());
        assert!(check(Wire::OpenAi, &req).is_ok());
        assert!(check(Wire::OpenAiCompatible, &req).is_ok());
    }

    /// Each provider writes a document as its own native block, with the
    /// blob's marker where the base64 goes, ahead of the prompt.
    #[cfg(feature = "completion")]
    #[test]
    fn each_provider_writes_a_document_in_its_native_block() {
        use crate::providers::{anthropic, bedrock, gemini, openai};
        let pdf = || request(vec![doc("blob_a", "application/pdf", 10)]);
        let m = "runtara-blob-base64:blob_a";

        let body = anthropic::Client::from_connection_id("c")
            .completion_model(None)
            .build_request_body(pdf())
            .unwrap();
        let content = &body["messages"][0]["content"];
        assert_eq!(content[0]["type"], "document");
        assert_eq!(content[0]["source"]["media_type"], "application/pdf");
        assert_eq!(content[0]["source"]["data"], m);
        assert_eq!(content[1]["text"], "read it");

        let body = openai::Client::new("k")
            .completion_model("gpt-4o")
            .on_openai_api(true)
            .build_request_body(pdf())
            .unwrap();
        let content = &body["messages"][0]["content"];
        assert_eq!(content[0]["type"], "file");
        assert_eq!(content[0]["file"]["filename"], "blob_a.bin");
        assert_eq!(
            content[0]["file"]["file_data"],
            format!("data:application/pdf;base64,{m}")
        );

        let body = gemini::Client::from_connection_id("c")
            .completion_model(None)
            .build_request_body(pdf())
            .unwrap();
        let parts = &body["contents"][0]["parts"];
        assert_eq!(parts[0]["inline_data"]["mime_type"], "application/pdf");
        assert_eq!(parts[0]["inline_data"]["data"], m);

        let body = bedrock::Client::from_connection_id("c")
            .completion_model(None)
            .build_request_body(pdf())
            .unwrap();
        let content = &body["messages"][0]["content"];
        assert_eq!(content[0]["document"]["format"], "pdf");
        assert_eq!(content[0]["document"]["source"]["bytes"], m);
    }

    #[cfg(feature = "completion")]
    #[test]
    fn an_image_is_an_image_block() {
        use crate::providers::{anthropic, openai};
        let png = || request(vec![doc("blob_i", "image/png", 10)]);
        let body = anthropic::Client::from_connection_id("c")
            .completion_model(None)
            .build_request_body(png())
            .unwrap();
        assert_eq!(body["messages"][0]["content"][0]["type"], "image");
        let body = openai::Client::new("k")
            .completion_model("gpt-4o")
            .build_request_body(png())
            .unwrap();
        assert_eq!(
            body["messages"][0]["content"][0]["image_url"]["url"],
            "data:image/png;base64,runtara-blob-base64:blob_i"
        );
    }

    #[cfg(feature = "completion")]
    #[test]
    fn a_provider_refuses_what_it_does_not_take_before_sending() {
        use crate::providers::anthropic;
        let err = anthropic::Client::from_connection_id("c")
            .completion_model(None)
            .build_request_body(request(vec![doc("blob_t", "text/plain", 10)]))
            .unwrap_err();
        assert!(matches!(err, CompletionError::Unsupported(_)));
    }

    #[test]
    fn a_bedrock_document_name_is_one_bedrock_takes() {
        let mut d = doc("blob_a", "application/pdf", 1);
        d.filename = Some("Invoice  #42 / 2026.final.pdf".into());
        let block = bedrock_block(&d, 1);
        assert_eq!(block["document"]["name"], "Invoice 42 2026 final 1");
        assert_eq!(block["document"]["format"], "pdf");
        assert_eq!(
            block["document"]["source"]["bytes"],
            "runtara-blob-base64:blob_a"
        );
    }
}

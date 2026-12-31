// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Composing a message as MIME (RFC 5322, 2045–2047, 2231), which Gmail takes
//! base64url-encoded in `raw`, and reading the text, HTML and attachments of
//! the part tree Gmail answers with `format=full`.
//!
//! Every body and attachment is base64-encoded, so no line of the message is
//! the multipart boundary, whose characters (`=`, `_`, `.`) base64 never
//! writes. A header value given with a line break is refused: it would add a
//! header of the caller's choosing.

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE, URL_SAFE_NO_PAD};
use serde_json::Value;

const CRLF: &str = "\r\n";
const MIXED_BOUNDARY: &str = "=_runtara.mixed";
const ALTERNATIVE_BOUNDARY: &str = "=_runtara.alternative";

/// One attachment, as bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct Attachment {
    pub filename: String,
    pub content_type: String,
    pub data: Vec<u8>,
}

/// A message to compose.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Email {
    pub from: Option<String>,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub reply_to: Vec<String>,
    pub subject: Option<String>,
    pub text: Option<String>,
    pub html: Option<String>,
    pub attachments: Vec<Attachment>,
    pub in_reply_to: Option<String>,
    pub references: Option<String>,
}

/// The message as RFC 5322 bytes, CRLF line endings.
pub fn compose(email: &Email) -> Result<Vec<u8>, String> {
    let mut out = String::new();
    if let Some(from) = &email.from {
        header(
            &mut out,
            "From",
            &address_list("from", std::slice::from_ref(from))?,
        );
    }
    for (name, field, list) in [
        ("To", "to", &email.to),
        ("Cc", "cc", &email.cc),
        ("Bcc", "bcc", &email.bcc),
        ("Reply-To", "reply_to", &email.reply_to),
    ] {
        if !list.is_empty() {
            header(&mut out, name, &address_list(field, list)?);
        }
    }
    if let Some(subject) = &email.subject {
        no_line_break("subject", subject)?;
        header(&mut out, "Subject", &encode_word(subject));
    }
    for (name, field, value) in [
        ("In-Reply-To", "in_reply_to", &email.in_reply_to),
        ("References", "references", &email.references),
    ] {
        if let Some(value) = value.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            no_line_break(field, value)?;
            if !value.is_ascii() {
                return Err(format!("`{field}` must be message IDs (ASCII)"));
            }
            header(&mut out, name, value);
        }
    }
    header(&mut out, "MIME-Version", "1.0");

    let body = body_part(email.text.as_deref(), email.html.as_deref());
    if email.attachments.is_empty() {
        out.push_str(&body);
    } else {
        header(
            &mut out,
            "Content-Type",
            &format!("multipart/mixed; boundary=\"{MIXED_BOUNDARY}\""),
        );
        out.push_str(CRLF);
        out.push_str(&format!("--{MIXED_BOUNDARY}{CRLF}"));
        out.push_str(&body);
        for attachment in &email.attachments {
            out.push_str(&format!("{CRLF}--{MIXED_BOUNDARY}{CRLF}"));
            out.push_str(&attachment_part(attachment)?);
        }
        out.push_str(&format!("{CRLF}--{MIXED_BOUNDARY}--{CRLF}"));
    }
    Ok(out.into_bytes())
}

/// `bytes` as Gmail's `raw`: base64url, padded as Google writes it.
pub fn to_raw(bytes: &[u8]) -> String {
    URL_SAFE.encode(bytes)
}

/// The text and HTML of the message, as headers and a body: one part, or
/// `multipart/alternative` when there are both.
fn body_part(text: Option<&str>, html: Option<&str>) -> String {
    match (text, html) {
        (Some(text), Some(html)) => {
            let mut out = String::new();
            header(
                &mut out,
                "Content-Type",
                &format!("multipart/alternative; boundary=\"{ALTERNATIVE_BOUNDARY}\""),
            );
            out.push_str(CRLF);
            out.push_str(&format!("--{ALTERNATIVE_BOUNDARY}{CRLF}"));
            out.push_str(&text_part("text/plain", text));
            out.push_str(&format!("{CRLF}--{ALTERNATIVE_BOUNDARY}{CRLF}"));
            out.push_str(&text_part("text/html", html));
            out.push_str(&format!("{CRLF}--{ALTERNATIVE_BOUNDARY}--{CRLF}"));
            out
        }
        (None, Some(html)) => text_part("text/html", html),
        (text, None) => text_part("text/plain", text.unwrap_or("")),
    }
}

fn text_part(content_type: &str, text: &str) -> String {
    let mut out = String::new();
    header(
        &mut out,
        "Content-Type",
        &format!("{content_type}; charset=\"UTF-8\""),
    );
    header(&mut out, "Content-Transfer-Encoding", "base64");
    out.push_str(CRLF);
    out.push_str(&base64_lines(text.as_bytes()));
    out
}

fn attachment_part(attachment: &Attachment) -> Result<String, String> {
    let filename = attachment.filename.trim();
    if filename.is_empty() {
        return Err("an attachment has no `filename`".into());
    }
    no_line_break("filename", filename)?;
    let content_type = attachment.content_type.trim();
    if !is_media_type(content_type) {
        return Err(format!(
            "`{content_type}` is no media type (such as `application/pdf`)"
        ));
    }
    let mut out = String::new();
    header(
        &mut out,
        "Content-Type",
        &format!("{content_type}; {}", parameter("name", filename)),
    );
    header(
        &mut out,
        "Content-Disposition",
        &format!("attachment; {}", parameter("filename", filename)),
    );
    header(&mut out, "Content-Transfer-Encoding", "base64");
    out.push_str(CRLF);
    out.push_str(&base64_lines(&attachment.data));
    Ok(out)
}

/// `name="value"`, or RFC 2231's `name*=UTF-8''…` for a value that is not ASCII.
fn parameter(name: &str, value: &str) -> String {
    if value.is_ascii() {
        let quoted = value.replace('\\', "\\\\").replace('"', "\\\"");
        format!("{name}=\"{quoted}\"")
    } else {
        let mut encoded = String::new();
        for byte in value.bytes() {
            if byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte) {
                encoded.push(byte as char);
            } else {
                encoded.push_str(&format!("%{byte:02X}"));
            }
        }
        format!("{name}*=UTF-8''{encoded}")
    }
}

fn is_media_type(value: &str) -> bool {
    let token = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$&-^_.+".contains(&b))
    };
    matches!(value.split_once('/'), Some((kind, sub)) if token(kind) && token(sub))
}

/// The media type a file name suggests, or `application/octet-stream`.
pub fn guess_content_type(filename: &str) -> &'static str {
    let extension = filename
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "txt" => "text/plain",
        "csv" => "text/csv",
        "htm" | "html" => "text/html",
        "json" => "application/json",
        "xml" => "application/xml",
        "zip" => "application/zip",
        "ics" => "text/calendar",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        _ => "application/octet-stream",
    }
}

fn header(out: &mut String, name: &str, value: &str) {
    out.push_str(name);
    out.push_str(": ");
    out.push_str(value);
    out.push_str(CRLF);
}

fn no_line_break(field: &str, value: &str) -> Result<(), String> {
    if value.contains(['\r', '\n']) {
        Err(format!("`{field}` must be one line"))
    } else {
        Ok(())
    }
}

/// Addresses as one header value, each `a@example.com` or
/// `Name <a@example.com>`, a name that is not ASCII encoded (RFC 2047).
fn address_list(field: &str, addresses: &[String]) -> Result<String, String> {
    let mut encoded = Vec::new();
    for address in addresses {
        let address = address.trim();
        if address.is_empty() {
            continue;
        }
        no_line_break(field, address)?;
        if !address.contains('@') {
            return Err(format!("`{address}` in `{field}` is no email address"));
        }
        encoded.push(encode_address(address));
    }
    if encoded.is_empty() {
        return Err(format!("`{field}` has no address"));
    }
    Ok(encoded.join(", "))
}

fn encode_address(address: &str) -> String {
    if address.is_ascii() {
        return address.to_string();
    }
    match address.rfind('<') {
        Some(at) => {
            let name = address[..at].trim().trim_matches('"').trim();
            let rest = &address[at..];
            if name.is_empty() {
                rest.to_string()
            } else {
                format!("{} {rest}", encode_word(name))
            }
        }
        None => address.to_string(),
    }
}

/// `text` as it may stand in a header: itself when it is printable ASCII,
/// else RFC 2047 encoded words of at most 75 characters, folded.
pub fn encode_word(text: &str) -> String {
    if text.bytes().all(|b| (0x20..0x7f).contains(&b)) {
        return text.to_string();
    }
    // 45 bytes of UTF-8 are 60 of base64: with `=?UTF-8?B?` and `?=`, 72.
    let mut words = Vec::new();
    let mut chunk = String::new();
    for ch in text.chars() {
        if chunk.len() + ch.len_utf8() > 45 {
            words.push(format!("=?UTF-8?B?{}?=", STANDARD.encode(&chunk)));
            chunk.clear();
        }
        chunk.push(ch);
    }
    if !chunk.is_empty() {
        words.push(format!("=?UTF-8?B?{}?=", STANDARD.encode(&chunk)));
    }
    words.join("\r\n ")
}

fn base64_lines(bytes: &[u8]) -> String {
    let encoded = STANDARD.encode(bytes);
    let mut out = String::with_capacity(encoded.len() + encoded.len() / 76 * 2 + 2);
    for line in encoded.as_bytes().chunks(76) {
        out.push_str(std::str::from_utf8(line).expect("base64 is ASCII"));
        out.push_str(CRLF);
    }
    out
}

/// Gmail's base64url data, padded or not (a stray space or line break left out).
pub fn decode_base64url(data: &str) -> Option<Vec<u8>> {
    let cleaned: String = data
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '=')
        .collect();
    URL_SAFE_NO_PAD.decode(cleaned).ok()
}

/// A header of a Gmail message part, by name, whatever its case.
pub fn part_header<'a>(part: &'a Value, name: &str) -> Option<&'a str> {
    part.get("headers")?
        .as_array()?
        .iter()
        .find(|h| {
            h.get("name")
                .and_then(Value::as_str)
                .is_some_and(|n| n.eq_ignore_ascii_case(name))
        })?
        .get("value")?
        .as_str()
}

/// An attachment Gmail lists in a message's parts.
#[derive(Debug, Clone, PartialEq)]
pub struct FoundAttachment {
    pub part_id: Option<String>,
    pub filename: String,
    pub mime_type: Option<String>,
    pub size: Option<i64>,
    pub attachment_id: Option<String>,
    /// The bytes as Gmail gave them in the part (base64url), when it gave no
    /// attachment id.
    pub data: Option<String>,
    pub content_id: Option<String>,
    pub inline: bool,
}

/// What a message's part tree holds.
#[derive(Debug, Default, PartialEq)]
pub struct Contents {
    pub text: Option<String>,
    pub html: Option<String>,
    pub attachments: Vec<FoundAttachment>,
}

/// Walks the part tree of a message (`payload`, `format=full`): the first
/// text and HTML that are no attachment, and every part with a file name.
pub fn contents(payload: &Value) -> Contents {
    let mut found = Contents::default();
    walk(payload, &mut found, 0);
    found
}

fn walk(part: &Value, found: &mut Contents, depth: usize) {
    if depth > 32 {
        return;
    }
    let mime_type = part
        .get("mimeType")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let filename = part
        .get("filename")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let body = part.get("body");
    let disposition = part_header(part, "Content-Disposition")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let is_attachment = !filename.is_empty() || disposition.starts_with("attachment");

    if is_attachment && !mime_type.starts_with("multipart/") {
        let attachment_id = body
            .and_then(|b| b.get("attachmentId"))
            .and_then(Value::as_str)
            .map(str::to_string);
        found.attachments.push(FoundAttachment {
            part_id: part
                .get("partId")
                .and_then(Value::as_str)
                .map(str::to_string),
            filename: filename.to_string(),
            mime_type: Some(mime_type.clone()).filter(|m| !m.is_empty()),
            size: body.and_then(|b| b.get("size")).and_then(Value::as_i64),
            data: match attachment_id {
                Some(_) => None,
                None => body
                    .and_then(|b| b.get("data"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
            },
            attachment_id,
            content_id: part_header(part, "Content-ID").map(|id| {
                id.trim()
                    .trim_start_matches('<')
                    .trim_end_matches('>')
                    .to_string()
            }),
            inline: disposition.starts_with("inline"),
        });
        return;
    }
    let slot = match mime_type.as_str() {
        "text/plain" => Some(&mut found.text),
        "text/html" => Some(&mut found.html),
        _ => None,
    };
    if let Some(slot) = slot {
        if slot.is_none() {
            let data = body.and_then(|b| b.get("data")).and_then(Value::as_str);
            if let Some(bytes) = data.and_then(decode_base64url) {
                let charset = charset(part_header(part, "Content-Type").unwrap_or_default());
                *slot = Some(decode_text(&bytes, &charset));
            }
        }
        return;
    }
    for child in part
        .get("parts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        walk(child, found, depth + 1);
    }
}

/// The `charset` of a Content-Type value, lower case (`utf-8` when none).
fn charset(content_type: &str) -> String {
    content_type
        .split(';')
        .skip(1)
        .filter_map(|p| p.split_once('='))
        .find(|(k, _)| k.trim().eq_ignore_ascii_case("charset"))
        .map(|(_, v)| v.trim().trim_matches('"').to_ascii_lowercase())
        .unwrap_or_else(|| "utf-8".into())
}

/// Text in its charset: UTF-8, ASCII, ISO-8859-1 and Windows-1252 are read
/// as such, any other as UTF-8 (what is not, replaced).
pub fn decode_text(bytes: &[u8], charset: &str) -> String {
    match charset {
        "iso-8859-1" | "latin1" | "latin-1" | "iso8859-1" => {
            bytes.iter().map(|&b| b as char).collect()
        }
        "windows-1252" | "cp1252" => bytes.iter().map(|&b| windows_1252(b)).collect(),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

fn windows_1252(byte: u8) -> char {
    const HIGH: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž',
        '\u{8f}', '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}',
        'ž', 'Ÿ',
    ];
    match byte {
        0x80..=0x9f => HIGH[(byte - 0x80) as usize],
        _ => byte as char,
    }
}

/// The bare address of `Name <a@example.com>` (or of `a@example.com`), lower case.
pub fn bare_address(address: &str) -> String {
    let address = address.trim();
    let bare = match (address.rfind('<'), address.rfind('>')) {
        (Some(start), Some(end)) if start < end => &address[start + 1..end],
        _ => address,
    };
    bare.trim().to_ascii_lowercase()
}

/// The addresses of a header such as `To`, split at the commas between them
/// (not those in a quoted name).
pub fn split_addresses(value: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut angle = false;
    for ch in value.chars() {
        match ch {
            '"' => quoted = !quoted,
            '<' if !quoted => angle = true,
            '>' if !quoted => angle = false,
            ',' if !quoted && !angle => {
                if !current.trim().is_empty() {
                    out.push(current.trim().to_string());
                }
                current.clear();
                continue;
            }
            _ => {}
        }
        current.push(ch);
    }
    if !current.trim().is_empty() {
        out.push(current.trim().to_string());
    }
    out
}

/// The subject of a reply: `Re: ` before it, unless it starts so already.
pub fn reply_subject(subject: &str) -> String {
    let subject = subject.trim();
    let lower = subject.to_ascii_lowercase();
    if lower.starts_with("re:") || lower.starts_with("re :") {
        subject.to_string()
    } else {
        format!("Re: {subject}")
    }
}

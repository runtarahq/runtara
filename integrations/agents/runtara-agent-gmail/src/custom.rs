// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Hand-written Gmail capabilities registered via `custom_capabilities` in
//! `connector.yaml`:
//!
//! - `send-email` and `create-draft`: a message from its addresses, subject,
//!   text and/or HTML and attachments, composed as MIME (`mime.rs`) and sent
//!   or saved as Gmail's base64url `raw`.
//! - `reply-to-message`: a reply in the message's thread, to its sender (or,
//!   with `reply_all`, everyone on it but this mailbox), with `In-Reply-To`,
//!   `References` and `Re:` as mail clients thread by.
//! - `get-message-content`: a message's headers, text, HTML and attachments,
//!   read from its MIME part tree.
#![allow(clippy::result_large_err)]

use base64::Engine as _;
use runtara_agent_macro::{CapabilityInput, CapabilityOutput, capability};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};

use crate::generated::{Draft, Message};
use crate::kit::{self, AgentError, PREFIX, RawConnection};
use crate::mime;

/// The most a composed message may be, before base64url: Gmail's own limit
/// for what it sends is 25 MB of attachments.
pub const MAX_MESSAGE_BYTES: usize = 25 * 1024 * 1024;

/// Sending a large message takes longer than a read.
const SEND_TIMEOUT_MS: u64 = 120_000;

// ============================================================================
// Inputs shared by send-email and create-draft
// ============================================================================

/// A file to attach.
#[derive(Debug, Clone, Default, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Email Attachment")]
pub struct EmailAttachment {
    #[field(
        display_name = "File Name",
        description = "The attachment's file name, as the recipient sees it (`invoice-1042.pdf`).",
        example = "invoice-1042.pdf"
    )]
    pub filename: String,

    #[field(
        display_name = "Content",
        description = "The file's bytes, base64-encoded (standard or URL-safe alphabet)."
    )]
    pub content: String,

    #[field(
        display_name = "Content Type",
        description = "The file's media type (`application/pdf`). Guessed from the file name when left out."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
}

/// Addresses as a list, or as one string of comma-separated addresses.
fn addresses<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Vec<String>>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(String),
        Many(Vec<String>),
    }
    Ok(match Option::<OneOrMany>::deserialize(deserializer)? {
        None => None,
        Some(OneOrMany::One(text)) => Some(mime::split_addresses(&text)),
        Some(OneOrMany::Many(list)) => Some(list),
    })
}

/// The fields `send-email` and `create-draft` both take, each struct with
/// its own metadata.
macro_rules! email_input {
    ($name:ident, $display:literal, $to_description:literal) => {
        #[derive(Debug, Serialize, Deserialize, CapabilityInput)]
        #[capability_input(display_name = $display)]
        pub struct $name {
            #[field(skip)]
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub _connection: Option<RawConnection>,

            #[field(
                display_name = "To",
                description = $to_description,
                example = r#"["Ada Lovelace <ada@example.com>"]"#
            )]
            #[serde(default, deserialize_with = "addresses", skip_serializing_if = "Option::is_none")]
            pub to: Option<Vec<String>>,

            #[field(
                display_name = "Cc",
                description = "Addresses to copy, as a list or one comma-separated string."
            )]
            #[serde(default, deserialize_with = "addresses", skip_serializing_if = "Option::is_none")]
            pub cc: Option<Vec<String>>,

            #[field(
                display_name = "Bcc",
                description = "Addresses to copy blind, as a list or one comma-separated string."
            )]
            #[serde(default, deserialize_with = "addresses", skip_serializing_if = "Option::is_none")]
            pub bcc: Option<Vec<String>>,

            #[field(display_name = "Subject", description = "The subject line.")]
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub subject: Option<String>,

            #[field(
                display_name = "Text",
                description = "The message as plain text. With `html` too, mail clients show the one they prefer."
            )]
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub text: Option<String>,

            #[field(display_name = "HTML", description = "The message as HTML.")]
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub html: Option<String>,

            #[field(
                display_name = "Attachments",
                description = "Files to attach, each with its file name and base64 content; 25 MB in all."
            )]
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub attachments: Option<Vec<EmailAttachment>>,

            #[field(
                display_name = "From",
                description = "The sender, when it is not the mailbox's own address: one of its send-as aliases set up in Gmail (`Sales <sales@example.com>`)."
            )]
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub from: Option<String>,

            #[field(
                display_name = "Reply-To",
                description = "Where replies should go, when not to the sender."
            )]
            #[serde(default, deserialize_with = "addresses", skip_serializing_if = "Option::is_none")]
            pub reply_to: Option<Vec<String>>,

            #[field(
                display_name = "Thread ID",
                description = "A Gmail thread to add the message to. Gmail threads it only when `in_reply_to` or `references` name a message of the thread and the subject matches; `reply-to-message` sets all of these."
            )]
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub thread_id: Option<String>,

            #[field(
                display_name = "In-Reply-To",
                description = "The `Message-ID` header of the message this answers (`<…@mail.gmail.com>`)."
            )]
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub in_reply_to: Option<String>,

            #[field(
                display_name = "References",
                description = "The `Message-ID` headers of the conversation so far, separated by spaces."
            )]
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub references: Option<String>,
        }

        impl $name {
            /// The message this input describes.
            pub fn email(&self) -> Result<mime::Email, AgentError> {
                Ok(mime::Email {
                    from: self.from.clone().filter(|f| !f.trim().is_empty()),
                    to: self.to.clone().unwrap_or_default(),
                    cc: self.cc.clone().unwrap_or_default(),
                    bcc: self.bcc.clone().unwrap_or_default(),
                    reply_to: self.reply_to.clone().unwrap_or_default(),
                    subject: self.subject.clone(),
                    text: self.text.clone(),
                    html: self.html.clone(),
                    attachments: attachments(self.attachments.as_deref())?,
                    in_reply_to: self.in_reply_to.clone(),
                    references: self.references.clone(),
                })
            }
        }
    };
}

email_input!(
    SendEmailInput,
    "Send Email",
    "Recipients, as a list or one comma-separated string. At least one of `to`, `cc` and `bcc` is needed."
);
email_input!(
    CreateDraftInput,
    "Create Draft",
    "Recipients, as a list or one comma-separated string. A draft may have none yet."
);

fn invalid(message: impl Into<String>) -> AgentError {
    AgentError::permanent(format!("{PREFIX}_INVALID_INPUT"), message.into())
}

/// The attachments as bytes, their content types given or guessed.
fn attachments(given: Option<&[EmailAttachment]>) -> Result<Vec<mime::Attachment>, AgentError> {
    let mut out = Vec::new();
    for attachment in given.unwrap_or_default() {
        let data = decode_base64(&attachment.content).ok_or_else(|| {
            invalid(format!(
                "The content of the attachment `{}` is not base64",
                attachment.filename
            ))
        })?;
        let content_type = attachment
            .content_type
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| mime::guess_content_type(&attachment.filename))
            .to_string();
        out.push(mime::Attachment {
            filename: attachment.filename.clone(),
            content_type,
            data,
        });
    }
    Ok(out)
}

/// Base64 in the standard or the URL-safe alphabet, padded or not, with or
/// without line breaks.
fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let cleaned: String = text
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '=')
        .map(|c| match c {
            '+' => '-',
            '/' => '_',
            c => c,
        })
        .collect();
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(cleaned)
        .ok()
}

/// The message as Gmail's `raw`, refused when it has no recipient (unless a
/// draft) or is over the size Gmail sends.
fn raw_message(email: &mime::Email, needs_recipient: bool) -> Result<String, AgentError> {
    if needs_recipient
        && email
            .to
            .iter()
            .chain(&email.cc)
            .chain(&email.bcc)
            .all(|a| a.trim().is_empty())
    {
        return Err(invalid(
            "A message needs a recipient: give `to`, `cc` or `bcc`",
        ));
    }
    let bytes = mime::compose(email).map_err(invalid)?;
    if bytes.len() > MAX_MESSAGE_BYTES {
        return Err(AgentError::permanent(
            format!("{PREFIX}_MESSAGE_TOO_LARGE"),
            format!(
                "The message is {} bytes with its attachments; Gmail sends up to {MAX_MESSAGE_BYTES}. Share large files by link instead",
                bytes.len()
            ),
        ));
    }
    Ok(mime::to_raw(&bytes))
}

fn message_body(raw: String, thread_id: Option<&str>) -> Value {
    let mut message = json!({ "raw": raw });
    if let Some(thread) = thread_id.map(str::trim).filter(|t| !t.is_empty()) {
        message["threadId"] = json!(thread);
    }
    message
}

impl SendEmailInput {
    /// The request `send-email` sends.
    pub fn request(&self) -> Result<kit::Request, AgentError> {
        let raw = raw_message(&self.email()?, true)?;
        kit::gmail("POST", "/gmail/v1/users/me/messages/send")
            .timeout_ms(SEND_TIMEOUT_MS)
            .json(&message_body(raw, self.thread_id.as_deref()), PREFIX)
    }
}

impl CreateDraftInput {
    /// The request `create-draft` sends.
    pub fn request(&self) -> Result<kit::Request, AgentError> {
        let raw = raw_message(&self.email()?, false)?;
        kit::gmail("POST", "/gmail/v1/users/me/drafts")
            .timeout_ms(SEND_TIMEOUT_MS)
            .json(
                &json!({ "message": message_body(raw, self.thread_id.as_deref()) }),
                PREFIX,
            )
    }
}

#[capability(
    module = "gmail",
    display_name = "Send Email",
    summary = "Send an email from your Gmail account, with attachments if you like.",
    description = "Send an email from the connected mailbox: recipients, subject, plain text and/or HTML, and attachments. Returns the sent message's ID, thread ID and labels.",
    side_effects = true,
    rate_limited = true
)]
pub async fn send_email(input: SendEmailInput) -> Result<Message, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    input.request()?.send(connection, PREFIX).await
}

#[capability(
    module = "gmail",
    display_name = "Create Draft",
    summary = "Save an email as a draft in Gmail to review and send later.",
    description = "Save an email as a draft in the connected mailbox, to review and send in Gmail or with `send-draft`. Takes what `send-email` takes; recipients are optional.",
    side_effects = true,
    rate_limited = true
)]
pub async fn create_draft(input: CreateDraftInput) -> Result<Draft, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    input.request()?.send(connection, PREFIX).await
}

// ============================================================================
// reply-to-message
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Reply to Message")]
pub struct ReplyToMessageInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Message ID",
        description = "The Gmail ID of the message to answer (from `list-messages` or a trigger)."
    )]
    pub message_id: String,

    #[field(display_name = "Text", description = "The reply as plain text.")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,

    #[field(display_name = "HTML", description = "The reply as HTML.")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,

    #[field(
        display_name = "Reply All",
        description = "Whether to answer everyone on the message (its sender, To and Cc) rather than only its sender. This mailbox is left out either way.",
        default = "false"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_all: Option<bool>,

    #[field(
        display_name = "Cc",
        description = "More addresses to copy, as a list or one comma-separated string."
    )]
    #[serde(
        default,
        deserialize_with = "addresses",
        skip_serializing_if = "Option::is_none"
    )]
    pub cc: Option<Vec<String>>,

    #[field(
        display_name = "Bcc",
        description = "Addresses to copy blind, as a list or one comma-separated string."
    )]
    #[serde(
        default,
        deserialize_with = "addresses",
        skip_serializing_if = "Option::is_none"
    )]
    pub bcc: Option<Vec<String>>,

    #[field(
        display_name = "Attachments",
        description = "Files to attach, each with its file name and base64 content; 25 MB in all."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<EmailAttachment>>,

    #[field(
        display_name = "From",
        description = "The sender, when it is not the mailbox's own address: one of its send-as aliases."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
}

/// The headers of the message answered, as `format=metadata` gives them.
const REPLY_HEADERS: &[&str] = &[
    "From",
    "To",
    "Cc",
    "Reply-To",
    "Subject",
    "Message-ID",
    "References",
];

impl ReplyToMessageInput {
    /// The request reading the message answered.
    pub fn original_request(&self) -> Result<kit::Request, AgentError> {
        let id = self.message_id.trim();
        if id.is_empty() {
            return Err(invalid("`message_id` is empty"));
        }
        let headers: Vec<String> = REPLY_HEADERS.iter().map(|h| h.to_string()).collect();
        Ok(kit::gmail(
            "GET",
            format!("/gmail/v1/users/me/messages/{}", kit::encode_path(id)),
        )
        .query("format", "metadata")
        .query_each("metadataHeaders", &headers))
    }

    /// The reply to `original` (a message as `original_request` reads it),
    /// sent from the mailbox `own_address`.
    pub fn reply(
        &self,
        original: &Value,
        own_address: &str,
    ) -> Result<(mime::Email, Option<String>), AgentError> {
        let payload = original.get("payload").unwrap_or(&Value::Null);
        let get = |name: &str| mime::part_header(payload, name).unwrap_or_default();
        let own = mime::bare_address(own_address);
        let is_own = |address: &String| !own.is_empty() && mime::bare_address(address) == own;

        let sender = if get("Reply-To").is_empty() {
            get("From")
        } else {
            get("Reply-To")
        };
        let sent_by_me = mime::split_addresses(get("From")).iter().any(is_own);
        // A reply to what this mailbox sent goes to whom it was sent.
        let mut to: Vec<String> = if sent_by_me {
            mime::split_addresses(get("To"))
        } else {
            mime::split_addresses(sender)
        };
        let mut cc: Vec<String> = Vec::new();
        if self.reply_all.unwrap_or(false) {
            if !sent_by_me {
                to.extend(mime::split_addresses(get("To")));
            }
            cc.extend(mime::split_addresses(get("Cc")));
        }
        cc.extend(self.cc.clone().unwrap_or_default());
        let mut seen = std::collections::HashSet::new();
        let mut keep =
            |address: &String| !is_own(address) && seen.insert(mime::bare_address(address));
        to.retain(&mut keep);
        cc.retain(&mut keep);
        if to.is_empty() && cc.is_empty() {
            // A message this mailbox sent itself is answered to itself, as
            // Gmail does; one with no address at all has no one to answer.
            if own.is_empty() || !sent_by_me {
                return Err(invalid("The message has no one to answer but this mailbox"));
            }
            to.push(own_address.trim().to_string());
        }

        let message_id = get("Message-ID").trim().to_string();
        let references = match (get("References").trim(), message_id.as_str()) {
            ("", "") => None,
            ("", id) => Some(id.to_string()),
            (refs, "") => Some(refs.to_string()),
            (refs, id) => Some(format!("{refs} {id}")),
        };
        let email = mime::Email {
            from: self.from.clone().filter(|f| !f.trim().is_empty()),
            to,
            cc,
            bcc: self.bcc.clone().unwrap_or_default(),
            reply_to: Vec::new(),
            subject: Some(mime::reply_subject(get("Subject"))),
            text: self.text.clone(),
            html: self.html.clone(),
            attachments: attachments(self.attachments.as_deref())?,
            in_reply_to: Some(message_id).filter(|id| !id.is_empty()),
            references,
        };
        let thread_id = original
            .get("threadId")
            .and_then(Value::as_str)
            .map(str::to_string);
        Ok((email, thread_id))
    }

    /// The request sending the reply.
    pub fn send_request(
        &self,
        original: &Value,
        own_address: &str,
    ) -> Result<kit::Request, AgentError> {
        let (email, thread_id) = self.reply(original, own_address)?;
        let raw = raw_message(&email, true)?;
        kit::gmail("POST", "/gmail/v1/users/me/messages/send")
            .timeout_ms(SEND_TIMEOUT_MS)
            .json(&message_body(raw, thread_id.as_deref()), PREFIX)
    }
}

/// The request reading the mailbox's own address.
pub fn profile_request() -> kit::Request {
    kit::gmail("GET", "/gmail/v1/users/me/profile")
}

#[capability(
    module = "gmail",
    display_name = "Reply to Message",
    summary = "Reply to an email in its conversation, to the sender or everyone.",
    description = "Reply to a message in its thread: to its sender (or everyone on it with `reply_all`), with `Re:` and the headers mail clients thread by. Returns the sent reply's ID, thread ID and labels.",
    side_effects = true,
    rate_limited = true
)]
pub async fn reply_to_message(input: ReplyToMessageInput) -> Result<Message, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    let original: Value = input.original_request()?.send(connection, PREFIX).await?;
    let profile: Value = profile_request().send(connection, PREFIX).await?;
    let own = profile
        .get("emailAddress")
        .and_then(Value::as_str)
        .unwrap_or_default();
    input
        .send_request(&original, own)?
        .send(connection, PREFIX)
        .await
}

// ============================================================================
// get-message-content
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Get Message Content")]
pub struct GetMessageContentInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Message ID",
        description = "The Gmail ID of the message (from `list-messages` or a trigger)."
    )]
    pub message_id: String,
}

/// An attachment of a message.
#[derive(Debug, Clone, Default, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Message Attachment")]
pub struct MessageContentAttachment {
    #[field(
        display_name = "File Name",
        description = "The attachment's file name."
    )]
    pub filename: String,

    #[field(
        display_name = "Content Type",
        description = "The attachment's media type."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,

    #[field(display_name = "Size", description = "The attachment's size in bytes.")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<i64>,

    #[field(
        display_name = "Attachment ID",
        description = "What `get-attachment` takes as `id` (with the message's ID as `messageId`) to read the file."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_id: Option<String>,

    #[field(
        display_name = "Data",
        description = "The file's bytes, base64url-encoded, when Gmail gave them with the message rather than an attachment ID."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,

    #[field(
        display_name = "Part ID",
        description = "The MIME part the attachment is."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part_id: Option<String>,

    #[field(
        display_name = "Content ID",
        description = "The part's Content-ID, by which HTML shows an inline image (`cid:…`)."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_id: Option<String>,

    #[field(
        display_name = "Inline",
        description = "Whether the part is shown in the message (an image in its HTML) rather than attached."
    )]
    pub inline: bool,
}

/// A message, read.
#[derive(Debug, Clone, Default, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Message Content")]
pub struct MessageContent {
    #[field(display_name = "ID", description = "The message's Gmail ID.")]
    pub id: String,

    #[field(
        display_name = "Thread ID",
        description = "The Gmail ID of its thread."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,

    #[field(
        display_name = "Label IDs",
        description = "Its labels (`INBOX`, `UNREAD`, …)."
    )]
    #[serde(default)]
    pub label_ids: Vec<String>,

    #[field(display_name = "Snippet", description = "A short part of its text.")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,

    #[field(
        display_name = "Internal Date",
        description = "When Gmail received it, in milliseconds since the epoch."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internal_date: Option<String>,

    #[field(display_name = "From", description = "Its `From` header.")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,

    #[field(display_name = "To", description = "Its `To` addresses.")]
    #[serde(default)]
    pub to: Vec<String>,

    #[field(display_name = "Cc", description = "Its `Cc` addresses.")]
    #[serde(default)]
    pub cc: Vec<String>,

    #[field(display_name = "Reply-To", description = "Its `Reply-To` header.")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,

    #[field(display_name = "Subject", description = "Its subject.")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,

    #[field(
        display_name = "Date",
        description = "Its `Date` header, as the sender wrote it."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,

    #[field(
        display_name = "Message-ID",
        description = "Its `Message-ID` header, which replies name in `In-Reply-To`."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id_header: Option<String>,

    #[field(display_name = "Text", description = "Its plain text, if it has any.")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,

    #[field(display_name = "HTML", description = "Its HTML, if it has any.")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,

    #[field(
        display_name = "Attachments",
        description = "Its attachments and inline files."
    )]
    #[serde(default)]
    pub attachments: Vec<MessageContentAttachment>,
}

impl GetMessageContentInput {
    pub fn request(&self) -> Result<kit::Request, AgentError> {
        let id = self.message_id.trim();
        if id.is_empty() {
            return Err(invalid("`message_id` is empty"));
        }
        Ok(kit::gmail(
            "GET",
            format!("/gmail/v1/users/me/messages/{}", kit::encode_path(id)),
        )
        .query("format", "full"))
    }
}

/// A message as Gmail gives it with `format=full`, read.
pub fn message_content(message: &Value) -> MessageContent {
    let payload = message.get("payload").unwrap_or(&Value::Null);
    let header = |name: &str| mime::part_header(payload, name).map(str::to_string);
    let list = |name: &str| {
        mime::part_header(payload, name)
            .map(mime::split_addresses)
            .unwrap_or_default()
    };
    let text = |key: &str| message.get(key).and_then(Value::as_str).map(str::to_string);
    let contents = mime::contents(payload);
    MessageContent {
        id: text("id").unwrap_or_default(),
        thread_id: text("threadId"),
        label_ids: message
            .get("labelIds")
            .and_then(Value::as_array)
            .map(|ids| {
                ids.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        snippet: text("snippet"),
        internal_date: text("internalDate"),
        from: header("From"),
        to: list("To"),
        cc: list("Cc"),
        reply_to: header("Reply-To"),
        subject: header("Subject"),
        date: header("Date"),
        message_id_header: header("Message-ID"),
        text: contents.text,
        html: contents.html,
        attachments: contents
            .attachments
            .into_iter()
            .map(|a| MessageContentAttachment {
                filename: a.filename,
                content_type: a.mime_type,
                size: a.size,
                attachment_id: a.attachment_id,
                data: a.data,
                part_id: a.part_id,
                content_id: a.content_id,
                inline: a.inline,
            })
            .collect(),
    }
}

#[capability(
    module = "gmail",
    display_name = "Get Message Content",
    summary = "Read an email with its sender, subject, text and attachments.",
    description = "Read a message: its sender, recipients, subject and date, its text and HTML (decoded), and its attachments with the IDs `get-attachment` takes.",
    side_effects = false,
    rate_limited = true
)]
pub async fn get_message_content(
    input: GetMessageContentInput,
) -> Result<MessageContent, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    let message: Value = input.request()?.send(connection, PREFIX).await?;
    Ok(message_content(&message))
}

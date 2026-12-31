// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Hand-written SendGrid capabilities registered via `custom_capabilities` in
//! `connector.yaml`:
//!
//! - `send-email`: sends a plain-text and/or HTML transactional email via
//!   `POST /v3/mail/send`.
//! - `send-template-email`: sends a dynamic transactional template email via
//!   `POST /v3/mail/send` with `template_id` and `dynamic_template_data`.
//! - `get-list`: reads a Marketing Campaigns contact list via
//!   `GET /v3/marketing/lists/{id}`, typing `contact_sample` as a JSON array of
//!   contacts (SendGrid's OpenAPI spec mistakenly models it as a single object).
//!
//! Mail capabilities resolve `from` / `from_name` with fallback to the
//! connection's optional `default_from` and `default_from_name` guest metadata,
//! support `sandbox_mode` for non-delivering validation tests, and return the
//! tracking ID from SendGrid's `X-Message-Id` response header (since
//! `POST /v3/mail/send` returns an empty `202 Accepted` body).
#![allow(clippy::result_large_err)]

use std::collections::HashMap;

use runtara_agent_macro::{CapabilityInput, CapabilityOutput, capability};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::generated::{ContactDetails3, SelfMetadata};
use crate::kit::{self, AgentError, RawConnection};

const PREFIX: &str = "SENDGRID";
const MAIL_SEND_PATH: &str = "/v3/mail/send";

/// An email attachment encoded as Base64.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmailAttachment {
    /// Base64-encoded content of the attachment.
    pub content: String,
    /// Attachment filename including its extension (e.g. `invoice.pdf`).
    pub filename: String,
    /// MIME type of the attachment (e.g. `application/pdf` or `image/png`).
    #[serde(default, alias = "type", skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    /// Content-disposition: `attachment` (default) or `inline`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disposition: Option<String>,
    /// Content ID used when `disposition` is `inline` (referenced via `cid:...` in HTML).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_id: Option<String>,
}

/// Output returned by `send-email` and `send-template-email`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Send Email Output")]
pub struct SendEmailOutput {
    #[field(
        display_name = "Message ID",
        description = "SendGrid tracking ID returned in the `X-Message-Id` response header when present."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,

    #[field(
        display_name = "Status Code",
        description = "HTTP status returned by SendGrid (`202` when queued for delivery, `200` in sandbox mode)."
    )]
    pub status_code: u16,

    #[field(
        display_name = "Sandbox",
        description = "True when `sandbox_mode` was enabled and SendGrid validated the request without delivering mail."
    )]
    pub sandbox: bool,
}

// ============================================================================
// send-email
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Send Email")]
pub struct SendEmailInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "To",
        description = "Recipient email addresses (e.g. `[\"alice@example.com\"]` or `[\"Alice <alice@example.com>\"]`)."
    )]
    pub to: Vec<String>,

    #[field(
        display_name = "Subject",
        description = "Email subject line.",
        example = "Order Confirmation"
    )]
    pub subject: String,

    #[field(
        display_name = "Text Body",
        description = "Plain-text email body (`text/plain`). Provide `text`, `html`, or both."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,

    #[field(
        display_name = "HTML Body",
        description = "HTML email body (`text/html`). Provide `text`, `html`, or both."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,

    #[field(
        display_name = "From",
        description = "Verified sender email address (falls back to the connection's `default_from` parameter)."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,

    #[field(
        display_name = "From Name",
        description = "Optional display name for the sender (falls back to the connection's `default_from_name` when `from` is omitted)."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_name: Option<String>,

    #[field(
        display_name = "CC",
        description = "Optional CC recipient email addresses."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cc: Option<Vec<String>>,

    #[field(
        display_name = "BCC",
        description = "Optional BCC recipient email addresses."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bcc: Option<Vec<String>>,

    #[field(
        display_name = "Reply-To",
        description = "Optional Reply-To email address."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,

    #[field(
        display_name = "Reply-To Name",
        description = "Optional display name for the Reply-To address."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_name: Option<String>,

    #[field(
        display_name = "Attachments",
        description = "Optional list of Base64-encoded file attachment objects (`{\"content\": \"...\", \"filename\": \"invoice.pdf\", \"content_type\": \"application/pdf\", \"disposition\": \"attachment\", \"content_id\": \"...\"}`)."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<Value>>,

    #[field(
        display_name = "Categories",
        description = "Optional tracking categories (up to 10 ASCII strings)."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub categories: Option<Vec<String>>,

    #[field(
        display_name = "Custom Args",
        description = "Optional key-value string metadata attached to webhook events for this message."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_args: Option<HashMap<String, String>>,

    #[field(
        display_name = "Headers",
        description = "Optional custom email headers (key-value strings)."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<HashMap<String, String>>,

    #[field(
        display_name = "Send At",
        description = "Optional Unix timestamp (seconds) to schedule delivery up to 72 hours in advance."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_at: Option<i64>,

    #[field(
        display_name = "Batch ID",
        description = "Optional SendGrid scheduled-send batch ID."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_id: Option<String>,

    #[field(
        display_name = "ASM Group ID",
        description = "Optional SendGrid unsubscribe (ASM) group ID."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asm_group_id: Option<i64>,

    #[field(
        display_name = "Sandbox Mode",
        description = "When true, enables SendGrid `sandbox_mode` so SendGrid validates the request and returns HTTP 200 without delivering mail.",
        default = "false"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_mode: Option<bool>,

    #[field(
        display_name = "On Behalf Of",
        description = "Optional SendGrid subuser username or `account-id <id>` for the `on-behalf-of` header."
    )]
    #[serde(
        rename = "on-behalf-of",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub on_behalf_of: Option<String>,
}

// ============================================================================
// send-template-email
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Send Template Email")]
pub struct SendTemplateEmailInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "To",
        description = "Recipient email addresses (e.g. `[\"alice@example.com\"]` or `[\"Alice <alice@example.com>\"]`)."
    )]
    pub to: Vec<String>,

    #[field(
        display_name = "Template ID",
        description = "SendGrid dynamic or legacy template ID (e.g. `d-0123456789abcdef0123456789abcdef`).",
        example = "d-0123456789abcdef0123456789abcdef"
    )]
    pub template_id: String,

    #[field(
        display_name = "Dynamic Template Data",
        description = "JSON object of Handlebars variables interpolated into a dynamic template."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic_template_data: Option<Value>,

    #[field(
        display_name = "Subject",
        description = "Optional subject override for legacy templates. For dynamic templates (`d-...`), SendGrid ignores top-level `subject`; pass subject variables inside `dynamic_template_data` instead."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,

    #[field(
        display_name = "From",
        description = "Verified sender email address (falls back to the connection's `default_from` parameter)."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,

    #[field(
        display_name = "From Name",
        description = "Optional display name for the sender (falls back to the connection's `default_from_name` when `from` is omitted)."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_name: Option<String>,

    #[field(
        display_name = "CC",
        description = "Optional CC recipient email addresses."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cc: Option<Vec<String>>,

    #[field(
        display_name = "BCC",
        description = "Optional BCC recipient email addresses."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bcc: Option<Vec<String>>,

    #[field(
        display_name = "Reply-To",
        description = "Optional Reply-To email address."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,

    #[field(
        display_name = "Reply-To Name",
        description = "Optional display name for the Reply-To address."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_name: Option<String>,

    #[field(
        display_name = "Attachments",
        description = "Optional list of Base64-encoded file attachment objects (`{\"content\": \"...\", \"filename\": \"invoice.pdf\", \"content_type\": \"application/pdf\", \"disposition\": \"attachment\", \"content_id\": \"...\"}`)."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<Value>>,

    #[field(
        display_name = "Categories",
        description = "Optional tracking categories (up to 10 ASCII strings)."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub categories: Option<Vec<String>>,

    #[field(
        display_name = "Custom Args",
        description = "Optional key-value string metadata attached to webhook events for this message."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_args: Option<HashMap<String, String>>,

    #[field(
        display_name = "Headers",
        description = "Optional custom email headers (key-value strings)."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<HashMap<String, String>>,

    #[field(
        display_name = "Send At",
        description = "Optional Unix timestamp (seconds) to schedule delivery up to 72 hours in advance."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_at: Option<i64>,

    #[field(
        display_name = "Batch ID",
        description = "Optional SendGrid scheduled-send batch ID."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_id: Option<String>,

    #[field(
        display_name = "ASM Group ID",
        description = "Optional SendGrid unsubscribe (ASM) group ID."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asm_group_id: Option<i64>,

    #[field(
        display_name = "Sandbox Mode",
        description = "When true, enables SendGrid `sandbox_mode` so SendGrid validates the request and returns HTTP 200 without delivering mail.",
        default = "false"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_mode: Option<bool>,

    #[field(
        display_name = "On Behalf Of",
        description = "Optional SendGrid subuser username or `account-id <id>` for the `on-behalf-of` header."
    )]
    #[serde(
        rename = "on-behalf-of",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub on_behalf_of: Option<String>,
}

// ============================================================================
// Payload assembly helpers
// ============================================================================

fn invalid_request(message: impl Into<String>) -> AgentError {
    AgentError::permanent(format!("{PREFIX}_INVALID_REQUEST"), message)
}

fn non_empty_trimmed(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

/// Parses `"alice@example.com"` or `"Alice <alice@example.com>"` into SendGrid's
/// `{"email": "...", "name": "..."}` object. An explicit `name_override` takes
/// precedence over a parsed display name.
pub fn parse_email_object(
    raw: &str,
    name_override: Option<&str>,
    field_name: &str,
) -> Result<Value, AgentError> {
    if raw.chars().any(char::is_control)
        || name_override.is_some_and(|n| n.chars().any(char::is_control))
    {
        return Err(invalid_request(format!(
            "`{field_name}` must not contain control characters"
        )));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(invalid_request(format!(
            "`{field_name}` must not contain an empty email address"
        )));
    }
    let (email, parsed_name) = if trimmed.contains('<') || trimmed.contains('>') {
        let Some(rest) = trimmed.strip_suffix('>') else {
            return Err(invalid_request(format!(
                "`{field_name}` contains an invalid angle-bracket address: `{trimmed}`"
            )));
        };
        let Some((display, addr)) = rest.rsplit_once('<') else {
            return Err(invalid_request(format!(
                "`{field_name}` contains an invalid angle-bracket address: `{trimmed}`"
            )));
        };
        if display.contains('<') || display.contains('>') {
            return Err(invalid_request(format!(
                "`{field_name}` must contain a single email address per entry: `{trimmed}`"
            )));
        }
        let addr = addr.trim();
        let display = display.trim().trim_matches('"').trim();
        if display.chars().any(char::is_control) {
            return Err(invalid_request(format!(
                "`{field_name}` display name must not contain control characters"
            )));
        }
        let name = (!display.is_empty()).then_some(display);
        (addr, name)
    } else {
        (trimmed, None)
    };
    let valid_email = email.split_once('@').is_some_and(|(local, domain)| {
        !local.is_empty()
            && !domain.is_empty()
            && !domain.contains('@')
            && !email
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || c == '<' || c == '>')
    });
    if !valid_email {
        return Err(invalid_request(format!(
            "`{field_name}` must contain a valid email address: `{trimmed}`"
        )));
    }
    let mut obj = Map::new();
    obj.insert("email".to_string(), Value::String(email.to_string()));
    if let Some(name) = non_empty_trimmed(name_override).or(parsed_name) {
        if name.chars().any(char::is_control) {
            return Err(invalid_request(format!(
                "`{field_name}` display name must not contain control characters"
            )));
        }
        obj.insert("name".to_string(), Value::String(name.to_string()));
    }
    Ok(Value::Object(obj))
}

fn parse_email_list(items: &[String], field_name: &str) -> Result<Vec<Value>, AgentError> {
    items
        .iter()
        .map(|entry| parse_email_object(entry, None, field_name))
        .collect()
}

fn resolve_from(
    from: Option<&str>,
    from_name: Option<&str>,
    connection_params: &Value,
) -> Result<Value, AgentError> {
    if let Some(explicit_from) = non_empty_trimmed(from) {
        return parse_email_object(explicit_from, from_name, "from");
    }
    let default_from =
        non_empty_trimmed(connection_params["default_from"].as_str()).ok_or_else(|| {
            invalid_request(
                "`from` is required when the SendGrid connection does not configure `default_from`",
            )
        })?;
    let effective_name = non_empty_trimmed(from_name)
        .or_else(|| non_empty_trimmed(connection_params["default_from_name"].as_str()));
    parse_email_object(default_from, effective_name, "from")
}

struct MailEnvelope<'a> {
    to: &'a [String],
    cc: Option<&'a [String]>,
    bcc: Option<&'a [String]>,
    from: Option<&'a str>,
    from_name: Option<&'a str>,
    reply_to: Option<&'a str>,
    reply_to_name: Option<&'a str>,
    subject: Option<&'a str>,
    text: Option<&'a str>,
    html: Option<&'a str>,
    template_id: Option<&'a str>,
    dynamic_template_data: Option<&'a Value>,
    attachments: Option<&'a [Value]>,
    categories: Option<&'a [String]>,
    custom_args: Option<&'a HashMap<String, String>>,
    headers: Option<&'a HashMap<String, String>>,
    send_at: Option<i64>,
    batch_id: Option<&'a str>,
    asm_group_id: Option<i64>,
    sandbox_mode: bool,
    on_behalf_of: Option<&'a str>,
}

fn build_mail_request(
    env: MailEnvelope<'_>,
    connection_params: &Value,
) -> Result<kit::Request, AgentError> {
    if env.to.is_empty() {
        return Err(invalid_request(
            "`to` must include at least one recipient email address",
        ));
    }

    let mut personalization = Map::new();
    personalization.insert(
        "to".to_string(),
        Value::Array(parse_email_list(env.to, "to")?),
    );
    if let Some(cc) = env.cc.filter(|list| !list.is_empty()) {
        personalization.insert("cc".to_string(), Value::Array(parse_email_list(cc, "cc")?));
    }
    if let Some(bcc) = env.bcc.filter(|list| !list.is_empty()) {
        personalization.insert(
            "bcc".to_string(),
            Value::Array(parse_email_list(bcc, "bcc")?),
        );
    }
    if let Some(data) = env.dynamic_template_data {
        if !data.is_object() {
            return Err(invalid_request(
                "`dynamic_template_data` must be a JSON object",
            ));
        }
        personalization.insert("dynamic_template_data".to_string(), data.clone());
    }

    let mut body = Map::new();
    body.insert(
        "personalizations".to_string(),
        Value::Array(vec![Value::Object(personalization)]),
    );
    body.insert(
        "from".to_string(),
        resolve_from(env.from, env.from_name, connection_params)?,
    );

    if let Some(reply_to) = non_empty_trimmed(env.reply_to) {
        body.insert(
            "reply_to".to_string(),
            parse_email_object(reply_to, env.reply_to_name, "reply_to")?,
        );
    }

    if let Some(subject) = non_empty_trimmed(env.subject) {
        body.insert("subject".to_string(), Value::String(subject.to_string()));
    }

    if let Some(template_id) = env.template_id {
        let template_id = template_id.trim();
        if template_id.is_empty() {
            return Err(invalid_request("`template_id` must not be empty"));
        }
        body.insert(
            "template_id".to_string(),
            Value::String(template_id.to_string()),
        );
    } else {
        if non_empty_trimmed(env.subject).is_none() {
            return Err(invalid_request("`subject` must not be empty"));
        }
        let mut content = Vec::new();
        if let Some(text) = env.text.filter(|t| !t.is_empty()) {
            content.push(json!({"type": "text/plain", "value": text}));
        }
        if let Some(html) = env.html.filter(|h| !h.is_empty()) {
            content.push(json!({"type": "text/html", "value": html}));
        }
        if content.is_empty() {
            return Err(invalid_request(
                "provide at least one non-empty `text` or `html` body",
            ));
        }
        body.insert("content".to_string(), Value::Array(content));
    }

    if let Some(attachments) = env.attachments.filter(|a| !a.is_empty()) {
        let mut serialized = Vec::with_capacity(attachments.len());
        for (idx, raw) in attachments.iter().enumerate() {
            let attachment: EmailAttachment = serde_json::from_value(raw.clone()).map_err(|e| {
                invalid_request(format!(
                    "attachment at index {idx} is invalid (expected object with `content` and \
                     `filename`): {e}"
                ))
            })?;
            let content = attachment.content.trim();
            if content.is_empty() {
                return Err(invalid_request(
                    "attachment `content` (Base64) must not be empty",
                ));
            }
            let filename = attachment.filename.trim();
            if filename.is_empty() {
                return Err(invalid_request("attachment `filename` must not be empty"));
            }
            let mut item = Map::new();
            item.insert("content".to_string(), Value::String(content.to_string()));
            item.insert("filename".to_string(), Value::String(filename.to_string()));
            if let Some(ct) = non_empty_trimmed(attachment.content_type.as_deref()) {
                item.insert("type".to_string(), Value::String(ct.to_string()));
            }
            if let Some(disp) = non_empty_trimmed(attachment.disposition.as_deref()) {
                item.insert("disposition".to_string(), Value::String(disp.to_string()));
            }
            if let Some(cid) = non_empty_trimmed(attachment.content_id.as_deref()) {
                item.insert("content_id".to_string(), Value::String(cid.to_string()));
            }
            serialized.push(Value::Object(item));
        }
        body.insert("attachments".to_string(), Value::Array(serialized));
    }

    if let Some(categories) = env.categories.filter(|c| !c.is_empty()) {
        body.insert(
            "categories".to_string(),
            Value::Array(
                categories
                    .iter()
                    .map(|c| Value::String(c.clone()))
                    .collect(),
            ),
        );
    }

    if let Some(custom_args) = env.custom_args.filter(|m| !m.is_empty()) {
        let map = custom_args
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        body.insert("custom_args".to_string(), Value::Object(map));
    }

    if let Some(headers) = env.headers.filter(|m| !m.is_empty()) {
        let map = headers
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        body.insert("headers".to_string(), Value::Object(map));
    }

    if let Some(send_at) = env.send_at {
        body.insert("send_at".to_string(), json!(send_at));
    }

    if let Some(batch_id) = non_empty_trimmed(env.batch_id) {
        body.insert("batch_id".to_string(), Value::String(batch_id.to_string()));
    }

    if let Some(group_id) = env.asm_group_id {
        body.insert("asm".to_string(), json!({"group_id": group_id}));
    }

    if env.sandbox_mode {
        body.insert(
            "mail_settings".to_string(),
            json!({"sandbox_mode": {"enable": true}}),
        );
    }

    let mut req = kit::Request::new("POST", MAIL_SEND_PATH.to_string());
    if let Some(subuser) = non_empty_trimmed(env.on_behalf_of) {
        req = req.header("on-behalf-of", &subuser.to_string());
    }
    req.json(&Value::Object(body), PREFIX)
}

impl SendEmailInput {
    /// Builds the `POST /v3/mail/send` request for this input.
    pub fn request(&self, connection_params: &Value) -> Result<kit::Request, AgentError> {
        build_mail_request(
            MailEnvelope {
                to: &self.to,
                cc: self.cc.as_deref(),
                bcc: self.bcc.as_deref(),
                from: self.from.as_deref(),
                from_name: self.from_name.as_deref(),
                reply_to: self.reply_to.as_deref(),
                reply_to_name: self.reply_to_name.as_deref(),
                subject: Some(self.subject.as_str()),
                text: self.text.as_deref(),
                html: self.html.as_deref(),
                template_id: None,
                dynamic_template_data: None,
                attachments: self.attachments.as_deref(),
                categories: self.categories.as_deref(),
                custom_args: self.custom_args.as_ref(),
                headers: self.headers.as_ref(),
                send_at: self.send_at,
                batch_id: self.batch_id.as_deref(),
                asm_group_id: self.asm_group_id,
                sandbox_mode: self.sandbox_mode.unwrap_or(false),
                on_behalf_of: self.on_behalf_of.as_deref(),
            },
            connection_params,
        )
    }
}

impl SendTemplateEmailInput {
    /// Builds the `POST /v3/mail/send` request for this dynamic/legacy template input.
    pub fn request(&self, connection_params: &Value) -> Result<kit::Request, AgentError> {
        build_mail_request(
            MailEnvelope {
                to: &self.to,
                cc: self.cc.as_deref(),
                bcc: self.bcc.as_deref(),
                from: self.from.as_deref(),
                from_name: self.from_name.as_deref(),
                reply_to: self.reply_to.as_deref(),
                reply_to_name: self.reply_to_name.as_deref(),
                subject: self.subject.as_deref(),
                text: None,
                html: None,
                template_id: Some(self.template_id.as_str()),
                dynamic_template_data: self.dynamic_template_data.as_ref(),
                attachments: self.attachments.as_deref(),
                categories: self.categories.as_deref(),
                custom_args: self.custom_args.as_ref(),
                headers: self.headers.as_ref(),
                send_at: self.send_at,
                batch_id: self.batch_id.as_deref(),
                asm_group_id: self.asm_group_id,
                sandbox_mode: self.sandbox_mode.unwrap_or(false),
                on_behalf_of: self.on_behalf_of.as_deref(),
            },
            connection_params,
        )
    }
}

/// Parses SendGrid's 2xx `/v3/mail/send` response (`202 Accepted` with
/// `X-Message-Id`, or `200 OK` in sandbox mode) into [`SendEmailOutput`].
pub fn decode_mail_response(
    response: &runtara_http::HttpResponse,
    sandbox: bool,
) -> SendEmailOutput {
    SendEmailOutput {
        message_id: kit::header(&response.headers, "x-message-id").map(str::to_string),
        status_code: response.status,
        sandbox,
    }
}

/// Reads non-secret sender defaults (`default_from`, `default_from_name`)
/// embedded in `_connection`: prefers `metadata` (projected by the host's
/// `describe_connection` boundary) and falls back to `parameters` for in-process
/// tests.
pub fn sender_defaults_from_connection(connection: &RawConnection) -> Option<&Value> {
    if let Some(meta) = connection.metadata.as_ref()
        && non_empty_trimmed(meta["default_from"].as_str()).is_some()
    {
        return Some(meta);
    }
    if non_empty_trimmed(connection.parameters["default_from"].as_str()).is_some() {
        return Some(&connection.parameters);
    }
    None
}

async fn resolve_sender_defaults(from: Option<&str>, connection: &RawConnection) -> Value {
    if non_empty_trimmed(from).is_some() {
        return Value::Null;
    }
    if let Some(embedded) = sender_defaults_from_connection(connection) {
        return embedded.clone();
    }
    #[cfg(target_family = "wasm")]
    if !connection.connection_id.is_empty()
        && let Ok(descriptor) =
            runtara_workflow_sdk::describe_connection(&connection.connection_id).await
    {
        return descriptor["metadata"].clone();
    }
    Value::Null
}

/// Sends a transactional plain-text and/or HTML email via SendGrid Mail Send v3.
#[capability(
    module = "sendgrid",
    display_name = "Send Email",
    summary = "Send an email through SendGrid, with copies and attachments.",
    description = "Sends a transactional email (plain text and/or HTML, with optional CC/BCC, attachments, categories, custom args, and scheduling) via SendGrid `POST /v3/mail/send`. Returns the `X-Message-Id` header. Set `sandbox_mode` to true to validate without delivering mail.",
    side_effects = true,
    rate_limited = true
)]
pub async fn send_email(input: SendEmailInput) -> Result<SendEmailOutput, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    let sandbox = input.sandbox_mode.unwrap_or(false);
    let defaults = resolve_sender_defaults(input.from.as_deref(), connection).await;
    let response = input
        .request(&defaults)?
        .send_raw(connection, PREFIX)
        .await?;
    Ok(decode_mail_response(&response, sandbox))
}

/// Sends an email rendered from a SendGrid dynamic or legacy template.
#[capability(
    module = "sendgrid",
    display_name = "Send Template Email",
    summary = "Send an email built from one of your SendGrid templates.",
    description = "Sends an email using a SendGrid template (`template_id`) and optional `dynamic_template_data` JSON object via `POST /v3/mail/send`. Returns the `X-Message-Id` header. Set `sandbox_mode` to true to validate without delivering mail.",
    side_effects = true,
    rate_limited = true
)]
pub async fn send_template_email(
    input: SendTemplateEmailInput,
) -> Result<SendEmailOutput, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    let sandbox = input.sandbox_mode.unwrap_or(false);
    let defaults = resolve_sender_defaults(input.from.as_deref(), connection).await;
    let response = input
        .request(&defaults)?
        .send_raw(connection, PREFIX)
        .await?;
    Ok(decode_mail_response(&response, sandbox))
}

// ============================================================================
// get-list (fixes upstream OpenAPI schema bug where `contact_sample` is typed
// as a single object instead of a JSON array of contacts)
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Get Marketing List")]
pub struct GetListInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "ID",
        description = "The ID of the Marketing Campaigns list to retrieve."
    )]
    pub id: String,

    #[field(
        display_name = "Contact Sample",
        description = "When true, includes up to 50 sample contacts from the list in `contact_sample`.",
        default = "false"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contact_sample: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Get Marketing List Output")]
pub struct GetListOutput {
    #[field(display_name = "ID", description = "The unique ID of the list.")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,

    #[field(
        display_name = "Name",
        description = "The user-selected name of the list."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    #[field(
        display_name = "Contact Count",
        description = "The number of contacts currently on the list."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contact_count: Option<i64>,

    #[field(display_name = "Metadata")]
    #[serde(rename = "_metadata", default, skip_serializing_if = "Option::is_none")]
    pub _metadata: Option<SelfMetadata>,

    #[field(
        display_name = "Contact Sample",
        description = "Up to 50 sample contacts on the list when `contact_sample` is true."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contact_sample: Option<Vec<ContactDetails3>>,

    /// Fields SendGrid returns that are not explicitly declared here.
    #[field(skip)]
    #[serde(flatten)]
    pub __extra: HashMap<String, Value>,
}

impl GetListInput {
    /// Builds the `GET /v3/marketing/lists/{id}` request.
    pub fn request(&self) -> Result<kit::Request, AgentError> {
        let id = self.id.trim();
        if id.is_empty() {
            return Err(invalid_request("`id` must not be empty"));
        }
        let path = format!("/v3/marketing/lists/{}", kit::encode_path(&id.to_string()));
        Ok(kit::Request::new("GET", path).query_opt("contact_sample", &self.contact_sample))
    }
}

/// Reads a Marketing Campaigns contact list by ID, optionally including a
/// `contact_sample` array.
#[capability(
    module = "sendgrid",
    display_name = "Get Marketing List",
    summary = "Get a SendGrid contact list, with some sample contacts if wanted.",
    description = "Reads a Marketing Campaigns contact list by `id`, optionally including up to 50 sample contacts when `contact_sample` is true.",
    side_effects = false,
    rate_limited = true
)]
pub async fn get_list(input: GetListInput) -> Result<GetListOutput, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    input.request()?.send(connection, PREFIX).await
}

//! How a connection type's webhooks are signed, declared as data.
//!
//! A platform that calls a trigger's webhook proves the call is its own with
//! a secret the connection holds: a token it sends as it is, or a signature
//! over the request. Each such connection type declares here which of its
//! parameters holds the secret and where in a request to find what to check.
//! The server checks every webhook from the declaration alone, asking seal,
//! and holds no code of any platform's (`docs/native-chat-phase-5.md`).
//!
//! The secret's seal policy only verifies (`sealed::policy`): it is never
//! sent, and nothing reads it. seal answers yes or no.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How one connection type's webhooks are checked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebhookCheck {
    /// The connection's parameter that holds the secret.
    pub secret_field: String,
    #[serde(flatten)]
    pub kind: CheckKind,
}

/// What a webhook carries to prove it is the platform's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum CheckKind {
    /// The secret itself, in a header.
    #[serde(rename_all = "camelCase")]
    Token {
        /// The header it comes in.
        header: String,
    },
    /// An HMAC-SHA256 under the secret of a message made from the request.
    #[serde(rename_all = "camelCase")]
    HmacSha256 {
        /// What is signed: a [template](Template).
        message: String,
        /// Where the signature is: a template.
        signature: String,
        /// Text before the signature, removed before it is decoded (`v0=`).
        #[serde(default, skip_serializing_if = "String::is_empty")]
        signature_prefix: String,
        /// How the signature is written.
        encoding: Encoding,
        /// The text the signature is written in, when it is written inside
        /// another: decoded first, and the signature read after it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wrapped: Option<Wrapped>,
        /// Where the time it was signed is, since the epoch in
        /// `timestamp_unit`: a template. With `max_age_secs`, a webhook
        /// signed longer ago than that, or that far ahead, is refused.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timestamp: Option<String>,
        /// What `timestamp` counts: seconds (the default) or milliseconds.
        #[serde(default, skip_serializing_if = "TimestampUnit::is_seconds")]
        timestamp_unit: TimestampUnit,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_age_secs: Option<u64>,
    },
}

/// How a signature is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Encoding {
    Hex,
    Base64,
}

/// A signature written inside a text of its own, as EspoCRM writes
/// base64(`{webhook id}:{hex signature}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Wrapped {
    /// How the text is written.
    pub encoding: Encoding,
    /// What precedes the signature in the text: it is read after the last
    /// one. Empty, the whole text is the signature.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub after: String,
}

/// What a signed webhook's timestamp counts since the epoch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TimestampUnit {
    #[default]
    Seconds,
    Milliseconds,
}

impl TimestampUnit {
    fn is_seconds(&self) -> bool {
        *self == Self::Seconds
    }

    /// `count` of this unit, in seconds.
    fn seconds(self, count: i64) -> i64 {
        match self {
            Self::Seconds => count,
            Self::Milliseconds => count.div_euclid(1000),
        }
    }
}

/// What a webhook presents to be checked, read from it by its declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Presented {
    /// What seal is to MAC. Empty for a token, which covers no message.
    pub message: Vec<u8>,
    /// The signature, decoded, or the token as it was sent.
    pub mac: Vec<u8>,
}

/// The checks of the connection types whose webhooks are signed.
pub fn declared(integration_id: &str) -> Option<WebhookCheck> {
    let hmac = |secret_field: &str, message: &str, signature: &str| WebhookCheck {
        secret_field: secret_field.to_owned(),
        kind: CheckKind::HmacSha256 {
            message: message.to_owned(),
            signature: signature.to_owned(),
            signature_prefix: String::new(),
            encoding: Encoding::Hex,
            wrapped: None,
            timestamp: None,
            timestamp_unit: TimestampUnit::Seconds,
            max_age_secs: None,
        },
    };
    // A type declared whole says its own.
    if let Some(declared) = crate::declared::find(integration_id) {
        return declared.webhook.clone();
    }
    match integration_id {
        // HMAC-SHA256(key, timestamp + token), all three in the body: under
        // `signature`, or at the top level as older webhooks have them.
        "mailgun" => Some(hmac(
            "webhook_signing_key",
            "{field:/signature/timestamp|/timestamp}{field:/signature/token|/token}",
            "{field:/signature/signature|/signature}",
        )),
        // `v0=` + hex HMAC-SHA256(secret, "v0:" + timestamp + ":" + body),
        // refused after five minutes as Slack asks.
        "slack_bot" => {
            let mut check = hmac(
                "signing_secret",
                "v0:{header:x-slack-request-timestamp}:{body}",
                "{header:x-slack-signature}",
            );
            if let CheckKind::HmacSha256 {
                signature_prefix,
                timestamp,
                max_age_secs,
                ..
            } = &mut check.kind
            {
                *signature_prefix = "v0=".to_owned();
                *timestamp = Some("{header:x-slack-request-timestamp}".to_owned());
                *max_age_secs = Some(300);
            }
            Some(check)
        }
        // The secret token given to `setWebhook`, sent back with each call.
        "telegram_bot" => Some(WebhookCheck {
            secret_field: crate::sealed::policy::WEBHOOK_SECRET_FIELD.to_owned(),
            kind: CheckKind::Token {
                header: "x-telegram-bot-api-secret-token".to_owned(),
            },
        }),
        _ => None,
    }
}

/// The connection types with a declared check, for the tests that hold the
/// declarations to their seal policies.
pub const DECLARING_TYPES: &[&str] = &["mailgun", "slack_bot", "telegram_bot"];

impl WebhookCheck {
    /// Headers a check found a secret in: not handed to the run.
    pub fn withheld_headers(&self) -> Vec<String> {
        match &self.kind {
            CheckKind::Token { header } => vec![header.to_ascii_lowercase()],
            CheckKind::HmacSha256 { .. } => Vec::new(),
        }
    }

    /// What `request` presents to be checked, at `now` (seconds since the
    /// epoch). `Err` refuses the webhook without asking seal: it lacks what
    /// the declaration names, its signature is not written as declared, or
    /// it was signed too long ago.
    pub fn presented(&self, request: &Request<'_>, now: i64) -> Result<Presented, String> {
        match &self.kind {
            CheckKind::Token { header } => {
                let token = request
                    .header(header)
                    .filter(|token| !token.is_empty())
                    .ok_or("the webhook carries no secret token")?;
                Ok(Presented {
                    message: Vec::new(),
                    mac: token.as_bytes().to_vec(),
                })
            }
            CheckKind::HmacSha256 {
                message,
                signature,
                signature_prefix,
                encoding,
                wrapped,
                timestamp,
                timestamp_unit,
                max_age_secs,
            } => {
                if let (Some(timestamp), Some(max_age)) = (timestamp, max_age_secs) {
                    let at = Template(timestamp).render(request)?;
                    let at: i64 = std::str::from_utf8(&at)
                        .ok()
                        .and_then(|at| at.trim().parse().ok())
                        .map(|at| timestamp_unit.seconds(at))
                        .ok_or("the webhook's timestamp is not a time")?;
                    if now.abs_diff(at) > *max_age {
                        return Err("the webhook was signed too long ago".to_owned());
                    }
                }
                let message = Template(message).render(request)?;
                let written = Template(signature).render(request)?;
                let written = std::str::from_utf8(&written)
                    .map_err(|_| "the webhook's signature is not text")?
                    .trim();
                let not_as_written = || {
                    "the webhook's signature is not written as its platform writes it".to_owned()
                };
                let written = written
                    .strip_prefix(signature_prefix.as_str())
                    .ok_or_else(not_as_written)?;
                let unwrapped;
                let written = match wrapped {
                    None => written,
                    Some(Wrapped { encoding, after }) => {
                        unwrapped = decode(*encoding, written)
                            .and_then(|text| String::from_utf8(text).ok())
                            .ok_or_else(not_as_written)?;
                        if after.is_empty() {
                            unwrapped.as_str()
                        } else {
                            unwrapped
                                .rsplit_once(after.as_str())
                                .map(|(_, signature)| signature)
                                .ok_or_else(not_as_written)?
                        }
                    }
                };
                let mac = decode(*encoding, written)
                    .filter(|mac| !mac.is_empty())
                    .ok_or_else(not_as_written)?;
                Ok(Presented { message, mac })
            }
        }
    }
}

fn decode(encoding: Encoding, written: &str) -> Option<Vec<u8>> {
    match encoding {
        Encoding::Hex => hex::decode(written).ok(),
        Encoding::Base64 => {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD
                .decode(written)
                .ok()
        }
    }
}

/// A webhook's request, as a check reads it.
pub struct Request<'a> {
    headers: Vec<(String, &'a str)>,
    body: &'a [u8],
    json: std::cell::OnceCell<Option<Value>>,
}

impl<'a> Request<'a> {
    /// `headers` by name, as received.
    pub fn new(headers: impl IntoIterator<Item = (&'a str, &'a str)>, body: &'a [u8]) -> Self {
        Self {
            headers: headers
                .into_iter()
                .map(|(name, value)| (name.to_ascii_lowercase(), value))
                .collect(),
            body,
            json: std::cell::OnceCell::new(),
        }
    }

    /// A request whose fields were read from a form (`multipart/form-data`)
    /// rather than a JSON body: `{field:…}` reads `fields`.
    pub fn with_fields(mut self, fields: Value) -> Self {
        self.json = std::cell::OnceCell::from(Some(fields));
        self
    }

    fn header(&self, name: &str) -> Option<&'a str> {
        let name = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(candidate, _)| *candidate == name)
            .map(|(_, value)| *value)
    }

    fn field(&self, pointer: &str) -> Option<String> {
        let json = self
            .json
            .get_or_init(|| serde_json::from_slice(self.body).ok());
        match json.as_ref()?.pointer(pointer)? {
            Value::String(text) => Some(text.clone()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        }
    }
}

/// Text with parts of the request in it: `{body}`, the body as it was sent;
/// `{header:NAME}`; `{field:/json/pointer}`, a string or number of a JSON
/// body, with alternatives tried in order (`{field:/a|/b}`). A part the
/// request does not have refuses the webhook.
struct Template<'t>(&'t str);

impl Template<'_> {
    fn render(&self, request: &Request<'_>) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        let mut rest = self.0;
        while let Some(open) = rest.find('{') {
            out.extend_from_slice(&rest.as_bytes()[..open]);
            let close = rest[open..]
                .find('}')
                .map(|close| open + close)
                .ok_or("a webhook check's template is not closed")?;
            let part = &rest[open + 1..close];
            if part == "body" {
                out.extend_from_slice(request.body);
            } else if let Some(name) = part.strip_prefix("header:") {
                let value = request
                    .header(name)
                    .ok_or_else(|| format!("the webhook carries no {name} header"))?;
                out.extend_from_slice(value.as_bytes());
            } else if let Some(pointers) = part.strip_prefix("field:") {
                let value = pointers
                    .split('|')
                    .find_map(|pointer| request.field(pointer))
                    .ok_or_else(|| format!("the webhook's body has no {pointers}"))?;
                out.extend_from_slice(value.as_bytes());
            } else {
                return Err(format!("a webhook check's template names {part}"));
            }
            rest = &rest[close + 1..];
        }
        out.extend_from_slice(rest.as_bytes());
        Ok(out)
    }
}

fn check_label_literal_segment(segment: &str) -> Result<(), String> {
    if segment.contains('}') {
        return Err("run_label_template contains an unmatched '}'".to_owned());
    }
    if !segment.bytes().all(|b| (b' '..=b'~').contains(&b)) {
        return Err("run_label_template may contain only printable ASCII characters".to_owned());
    }
    Ok(())
}

/// Validate a trigger's `run_label_template`.
///
/// A template must be non-empty, use balanced `{...}` placeholders of the form
/// `{field:/json/pointer}` (with optional `|` fallbacks, each starting with `/`)
/// or `{header:NAME}`, never reference `{body}`, and use only printable ASCII
/// bytes (`b' '..=b'~'`) in static literal segments.
pub fn validate_label_template(template: &str) -> Result<(), String> {
    if template.is_empty() {
        return Err("run_label_template must not be empty".to_owned());
    }
    if template.bytes().all(|b| b == b' ') {
        return Err("run_label_template must contain a non-space character".to_owned());
    }

    let mut rest = template;
    while let Some(open) = rest.find('{') {
        check_label_literal_segment(&rest[..open])?;
        let after_open = &rest[open + 1..];
        let close = after_open
            .find('}')
            .ok_or_else(|| "run_label_template has an unclosed '{'".to_owned())?;
        let part = &after_open[..close];
        if part.contains('{') {
            return Err("run_label_template cannot contain nested '{'".to_owned());
        }
        if part == "body" {
            return Err("run_label_template cannot use {body}".to_owned());
        } else if let Some(name) = part.strip_prefix("header:") {
            if name.is_empty() || http::HeaderName::from_bytes(name.as_bytes()).is_err() {
                return Err(format!(
                    "run_label_template has an invalid header name in '{{{part}}}'"
                ));
            }
        } else if let Some(pointers) = part.strip_prefix("field:") {
            if pointers.is_empty() || !pointers.split('|').all(|p| p.starts_with('/')) {
                return Err(format!(
                    "run_label_template has an invalid field pointer in '{{{part}}}'"
                ));
            }
        } else {
            return Err(format!(
                "run_label_template names unknown placeholder '{{{part}}}'"
            ));
        }
        rest = &after_open[close + 1..];
    }
    check_label_literal_segment(rest)?;
    Ok(())
}

/// Render a trigger's `run_label_template` against a sanitized webhook [`Request`].
///
/// Rejects invalid templates (including `{body}`), missing referenced headers
/// or fields, and rendered outputs exceeding [`runtara_dsl::run_label::MAX_RUN_LABEL_LENGTH`].
pub fn render_label_template(template: &str, request: &Request<'_>) -> Result<String, String> {
    validate_label_template(template)?;
    let max_len = runtara_dsl::run_label::MAX_RUN_LABEL_LENGTH;
    let mut out = String::new();
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        let literal = &rest[..open];
        if out.len() + literal.len() > max_len {
            return Err(format!("rendered run label exceeds {max_len} bytes"));
        }
        out.push_str(literal);

        let after_open = &rest[open + 1..];
        let close = after_open
            .find('}')
            .ok_or_else(|| "run_label_template has an unclosed '{'".to_owned())?;
        let part = &after_open[..close];
        if let Some(name) = part.strip_prefix("header:") {
            let value = request
                .header(name)
                .ok_or_else(|| format!("the webhook carries no {name} header"))?;
            if out.len() + value.len() > max_len {
                return Err(format!("rendered run label exceeds {max_len} bytes"));
            }
            out.push_str(value);
        } else if let Some(pointers) = part.strip_prefix("field:") {
            let value = pointers
                .split('|')
                .find_map(|pointer| request.field(pointer))
                .ok_or_else(|| format!("the webhook's body has no {pointers}"))?;
            if out.len() + value.len() > max_len {
                return Err(format!("rendered run label exceeds {max_len} bytes"));
            }
            out.push_str(&value);
        } else {
            return Err(format!(
                "run_label_template names unknown placeholder '{{{part}}}'"
            ));
        }
        rest = &after_open[close + 1..];
    }
    if out.len() + rest.len() > max_len {
        return Err(format!("rendered run label exceeds {max_len} bytes"));
    }
    out.push_str(rest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hmac::{Hmac, Mac};

    fn mac(secret: &str, message: &[u8]) -> Vec<u8> {
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(message);
        mac.finalize().into_bytes().to_vec()
    }

    const NOW: i64 = 1_700_000_000;

    #[test]
    fn a_signature_wrapped_in_a_text_of_its_own_is_read_from_it() {
        // As EspoCRM signs: base64("{webhook id}:{hex HMAC of the body}").
        let check: WebhookCheck = serde_json::from_value(serde_json::json!({
            "secretField": "webhook_secret",
            "kind": "hmacSha256",
            "message": "{body}",
            "signature": "{header:signature}",
            "encoding": "hex",
            "wrapped": {"encoding": "base64", "after": ":"},
        }))
        .unwrap();
        let body = br#"[{"id":"9fd777930afbb83b4","name":"Ada"}]"#;
        let signed = mac("s3cret", body);
        let wrap = |text: String| {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD.encode(text)
        };
        let written = wrap(format!("eeb1a87b888f11190:{}", hex::encode(&signed)));
        let request = Request::new([("Signature", written.as_str())], body);
        let presented = check.presented(&request, NOW).unwrap();
        assert_eq!(presented.mac, signed);
        assert_eq!(presented.message, body);
        // Not base64, no `:` in it, or not hex after it.
        for written in [
            "not base64!".to_owned(),
            wrap(hex::encode(&signed)),
            wrap("eeb1a87b888f11190:zz".to_owned()),
        ] {
            let request = Request::new([("Signature", written.as_str())], body);
            assert!(check.presented(&request, NOW).is_err(), "{written}");
        }
    }

    #[test]
    fn a_timestamp_in_milliseconds_is_held_to_the_same_age() {
        // As a platform that signs `{milliseconds}:{body}` declares it.
        let check: WebhookCheck = serde_json::from_value(serde_json::json!({
            "secretField": "webhook_secret",
            "kind": "hmacSha256",
            "message": "{header:x-signed-at}:{body}",
            "signature": "{header:x-signature}",
            "encoding": "hex",
            "timestamp": "{header:x-signed-at}",
            "timestampUnit": "milliseconds",
            "maxAgeSecs": 300,
        }))
        .unwrap();
        let body = br#"{"eventName":"person.created"}"#;
        let millis = (NOW * 1000 + 250).to_string();
        let signed = mac(
            "s3cret",
            format!("{millis}:{}", std::str::from_utf8(body).unwrap()).as_bytes(),
        );
        let signature = hex::encode(&signed);
        let request = Request::new(
            [
                ("x-signed-at", millis.as_str()),
                ("x-signature", signature.as_str()),
            ],
            body,
        );
        assert_eq!(check.presented(&request, NOW + 10).unwrap().mac, signed);
        assert!(check.presented(&request, NOW + 360).is_err());
        assert!(check.presented(&request, NOW - 360).is_err());
        // Read as seconds, the same timestamp would be ages ahead.
        let mut in_seconds = check.clone();
        if let CheckKind::HmacSha256 { timestamp_unit, .. } = &mut in_seconds.kind {
            *timestamp_unit = TimestampUnit::Seconds;
        }
        assert!(in_seconds.presented(&request, NOW).is_err());
        // A declaration that names no unit counts seconds, and says none.
        let seconds: WebhookCheck = serde_json::from_value(serde_json::json!({
            "secretField": "s", "kind": "hmacSha256", "message": "{body}",
            "signature": "{header:x-s}", "encoding": "hex",
            "timestamp": "{header:x-t}", "maxAgeSecs": 300,
        }))
        .unwrap();
        assert!(
            !serde_json::to_string(&seconds)
                .unwrap()
                .contains("timestampUnit")
        );
    }

    #[test]
    fn slack_signs_its_timestamp_and_body() {
        let check = declared("slack_bot").unwrap();
        let body = br#"{"type":"event_callback","event":{"text":"hi"}}"#;
        let signed = mac(
            "s3cret",
            format!("v0:{NOW}:{}", std::str::from_utf8(body).unwrap()).as_bytes(),
        );
        let signature = format!("v0={}", hex::encode(&signed));
        let timestamp = NOW.to_string();
        let request = Request::new(
            [
                ("X-Slack-Request-Timestamp", timestamp.as_str()),
                ("X-Slack-Signature", signature.as_str()),
            ],
            body,
        );
        let presented = check.presented(&request, NOW + 10).unwrap();
        assert_eq!(presented.mac, signed);
        assert_eq!(presented.message, mac_message(NOW, body));
        assert!(check.withheld_headers().is_empty());

        // Signed six minutes ago, or six minutes ahead.
        assert!(check.presented(&request, NOW + 360).is_err());
        assert!(check.presented(&request, NOW - 360).is_err());
        // No signature, or one without its prefix, or not hex.
        let unsigned = Request::new([("x-slack-request-timestamp", timestamp.as_str())], body);
        assert!(check.presented(&unsigned, NOW).is_err());
        let bare = hex::encode(&signed);
        let unprefixed = Request::new(
            [
                ("x-slack-request-timestamp", timestamp.as_str()),
                ("x-slack-signature", bare.as_str()),
            ],
            body,
        );
        assert!(check.presented(&unprefixed, NOW).is_err());
        let garbled = Request::new(
            [
                ("x-slack-request-timestamp", timestamp.as_str()),
                ("x-slack-signature", "v0=zz"),
            ],
            body,
        );
        assert!(check.presented(&garbled, NOW).is_err());
    }

    fn mac_message(at: i64, body: &[u8]) -> Vec<u8> {
        let mut message = format!("v0:{at}:").into_bytes();
        message.extend_from_slice(body);
        message
    }

    #[test]
    fn mailgun_signs_what_its_body_carries_in_either_place() {
        let check = declared("mailgun").unwrap();
        let nested = br#"{"signature":{"timestamp":"1700000000","token":"tok","signature":"abcd"},"event-data":{}}"#;
        let presented = check.presented(&Request::new([], nested), NOW).unwrap();
        assert_eq!(presented.message, b"1700000000tok");
        assert_eq!(presented.mac, [0xab, 0xcd]);

        let top = br#"{"timestamp":1700000000,"token":"tok","signature":"abcd"}"#;
        let presented = check.presented(&Request::new([], top), NOW).unwrap();
        assert_eq!(presented.message, b"1700000000tok");

        assert!(check.presented(&Request::new([], b"{}"), NOW).is_err());
        assert!(
            check
                .presented(&Request::new([], b"not json"), NOW)
                .is_err()
        );

        // A form's fields, as a route forwards an inbound message.
        let form = Request::new([], b"").with_fields(
            serde_json::json!({"timestamp": "1700000000", "token": "tok", "signature": "abcd"}),
        );
        assert_eq!(
            check.presented(&form, NOW).unwrap().message,
            b"1700000000tok"
        );
    }

    #[test]
    fn telegram_sends_its_token_in_a_header_the_run_is_not_handed() {
        let check = declared("telegram_bot").unwrap();
        let request = Request::new([("X-Telegram-Bot-Api-Secret-Token", "tok-1")], b"{}");
        let presented = check.presented(&request, NOW).unwrap();
        assert_eq!(presented.message, b"");
        assert_eq!(presented.mac, b"tok-1");
        assert_eq!(
            check.withheld_headers(),
            ["x-telegram-bot-api-secret-token"]
        );
        assert!(check.presented(&Request::new([], b"{}"), NOW).is_err());
        let empty = Request::new([("x-telegram-bot-api-secret-token", "")], b"{}");
        assert!(check.presented(&empty, NOW).is_err());
    }

    #[test]
    fn a_declaration_is_read_back_as_it_was_written() {
        for integration in DECLARING_TYPES {
            let check = declared(integration).unwrap();
            let written = serde_json::to_value(&check).unwrap();
            assert_eq!(
                serde_json::from_value::<WebhookCheck>(written).unwrap(),
                check
            );
        }
        assert_eq!(
            serde_json::to_value(declared("telegram_bot").unwrap()).unwrap(),
            serde_json::json!({
                "secretField": "webhook_secret",
                "kind": "token",
                "header": "x-telegram-bot-api-secret-token"
            })
        );
        assert!(declared("http_bearer").is_none());
    }

    /// A declared secret is one seal only verifies with, the way its check
    /// asks: a token compared, a signature an HMAC.
    #[test]
    fn each_declared_secret_is_sealed_only_to_be_checked() {
        let allowances = crate::sealed::policy::Allowances::default();
        for integration in DECLARING_TYPES {
            let check = declared(integration).unwrap();
            let policies =
                crate::sealed::policy::policies(integration, &serde_json::json!({}), &allowances)
                    .unwrap_or_else(|| panic!("{integration} is sealed"));
            let policy = serde_json::to_value(&policies[&check.secret_field]).unwrap();
            assert!(
                policy
                    .get("rules")
                    .is_none_or(|rules| rules == &serde_json::json!([])),
                "{integration} sends its secret"
            );
            let expected = match check.kind {
                CheckKind::Token { .. } => serde_json::json!("equals"),
                CheckKind::HmacSha256 { .. } => serde_json::json!({"hmac": {"hash": "sha256"}}),
            };
            assert_eq!(policy["verify"], expected, "{integration}");
            assert!(
                !crate::sealed::policy::request_fields(integration, &serde_json::json!({}))
                    .contains(&check.secret_field),
                "{integration} presents its webhook secret with requests"
            );
        }
    }

    #[test]
    fn a_template_names_only_what_it_knows() {
        let request = Request::new([("a", "1")], b"B");
        assert_eq!(
            Template("x{header:A}y{body}").render(&request).unwrap(),
            b"x1yB"
        );
        assert!(Template("{query:a}").render(&request).is_err());
        assert!(Template("{body").render(&request).is_err());
    }

    #[test]
    fn label_template_validation_rules() {
        for valid in [
            "static-label",
            "order-{field:/id}",
            "order-{field:/order/id|/id}",
            "evt-{header:x-event-id}-{field:/type}",
            " {field:/id} ",
        ] {
            assert!(validate_label_template(valid).is_ok(), "{valid:?}");
        }

        for invalid in [
            "",
            "   ",
            "{body}",
            "order-{body}",
            "{field:id}",
            "{field:/a|b}",
            "{field:/a|}",
            "{field:|/a}",
            "{field:}",
            "{header:}",
            "{header:bad name}",
            "{query:a}",
            "{field:/id",
            "order-}id",
            "{field:/a}trailing}",
            "{field:/a{b}}",
            "café-{field:/id}",
            "line1\n{field:/id}",
            "tab\t{field:/id}",
        ] {
            assert!(validate_label_template(invalid).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn label_template_rendering() {
        let request = Request::new(
            [("X-Event", "orders/create")],
            br#"{"id": 42, "nested": {"ref": "ORD-9"}}"#,
        );
        assert_eq!(render_label_template("static", &request).unwrap(), "static");
        assert_eq!(
            render_label_template("order-{field:/id}", &request).unwrap(),
            "order-42"
        );
        assert_eq!(
            render_label_template("{field:/missing|/nested/ref}", &request).unwrap(),
            "ORD-9"
        );
        assert_eq!(
            render_label_template("{header:x-event}:{field:/id}", &request).unwrap(),
            "orders/create:42"
        );

        // Missing field / missing header / {body} / unclosed braces are errors.
        assert!(render_label_template("{field:/missing}", &request).is_err());
        assert!(render_label_template("{header:x-absent}", &request).is_err());
        assert!(render_label_template("{body}", &request).is_err());
        assert!(render_label_template("{field:/id", &request).is_err());

        // Multipart form fields via `with_fields`.
        let form = Request::new([("x-event", "form")], b"")
            .with_fields(serde_json::json!({"order_id": "MP-7"}));
        assert_eq!(
            render_label_template("{header:x-event}-{field:/order_id}", &form).unwrap(),
            "form-MP-7"
        );

        // Length bound at MAX_RUN_LABEL_LENGTH (1024 bytes).
        let exact = "x".repeat(runtara_dsl::run_label::MAX_RUN_LABEL_LENGTH);
        assert_eq!(
            render_label_template(
                "{field:/val}",
                &Request::new([], b"").with_fields(serde_json::json!({"val": exact}))
            )
            .unwrap()
            .len(),
            runtara_dsl::run_label::MAX_RUN_LABEL_LENGTH
        );
        let too_long = "x".repeat(runtara_dsl::run_label::MAX_RUN_LABEL_LENGTH + 1);
        assert!(
            render_label_template(
                "{field:/val}",
                &Request::new([], b"").with_fields(serde_json::json!({"val": too_long}))
            )
            .is_err()
        );
    }
}

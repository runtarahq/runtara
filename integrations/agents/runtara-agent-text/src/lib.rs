//! Text agent — regex, base64, encoding detection, hashing — as a
//! WebAssembly component.
//!
//! Capability metadata travels through `#[capability_input]` / `#[capability]` /
//! `#[capability_output]` annotations on the same Rust types and functions that
//! the wasm cdylib's `invoke` dispatcher calls into. The workspace binary
//! `runtara-agent-bundle-emit` reads these macro-emitted `&'static` statics on
//! the host architecture and writes `runtara_agent_text.meta.json` next to
//! the `.wasm` — the JSON is a build artifact, never hand-edited.
//!
//! Capabilities (8 total):
//!   hash-text, from-base64, detect-encoding,
//!   to-base64, regex-replace, regex-match, regex-test, regex-split.

#![allow(clippy::result_large_err)]

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use regex::RegexBuilder;
use runtara_agent_encoding::Encoding;
pub use runtara_agent_kit::AgentError;
use runtara_agent_macro::{CapabilityInput, CapabilityOutput, capability};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

// ============================================================================
// Default value functions (needed before struct definitions)
// ============================================================================

fn default_true() -> bool {
    true
}

// ============================================================================
// Input types (with capability macros so meta.json can be derived)
// ============================================================================

/// Input for simple text operations (hash-text)
#[derive(Debug, Deserialize, Default, CapabilityInput)]
#[capability_input(display_name = "Simple Text Input")]
pub struct SimpleTextInput {
    #[field(
        display_name = "Input Text",
        description = "The text to process",
        example = "Hello World"
    )]
    #[serde(default)]
    pub text: Option<String>,
}

/// Input for base64 decoding
#[derive(Debug, Deserialize, Default, CapabilityInput)]
#[capability_input(display_name = "From Base64 Input")]
pub struct FromBase64Input {
    #[field(
        display_name = "Data",
        description = "Base64 encoded string or FileData object"
    )]
    pub data: Value,

    #[field(
        display_name = "Encoding",
        description = "Text encoding to decode with. 'Auto' detects from the bytes (BOM + chardetng). Accepts any standard encoding label.",
        example = "UTF-8",
        default = "UTF-8",
        enum_type = "Encoding"
    )]
    #[serde(default)]
    pub encoding: Encoding,
}

/// Input for character-encoding detection
#[derive(Debug, Deserialize, Default, CapabilityInput)]
#[capability_input(display_name = "Detect Encoding Input")]
pub struct DetectEncodingInput {
    #[field(
        display_name = "Data",
        description = "Base64 encoded string or FileData object to sniff"
    )]
    pub data: Value,

    #[field(
        display_name = "TLD Hint",
        description = "Optional country-code TLD (e.g. 'jp', 'ru') to bias detection toward a region"
    )]
    #[serde(default)]
    pub tld_hint: Option<String>,

    #[field(
        display_name = "Allow UTF-8",
        description = "Allow UTF-8 as a detection result",
        default = "true"
    )]
    #[serde(default = "default_true")]
    pub allow_utf8: bool,
}

/// Input for base64 encoding
#[derive(Debug, Deserialize, Default, CapabilityInput)]
#[capability_input(display_name = "To Base64 Input")]
pub struct ToBase64Input {
    #[field(
        display_name = "Data",
        description = "Text to encode, or a FileData-like structure"
    )]
    pub data: Value,

    #[field(
        display_name = "Filename",
        description = "Optional filename for FileData output",
        example = "document.txt"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,

    #[field(
        display_name = "MIME Type",
        description = "Optional MIME type for FileData output",
        example = "text/plain"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "mimeType")]
    pub mime_type: Option<String>,
}

/// Input for regex replace operations
#[derive(Debug, Deserialize, Default, CapabilityInput)]
#[capability_input(display_name = "Regex Replace Input")]
pub struct RegexReplaceInput {
    #[field(
        display_name = "Input Text",
        description = "The text to search within",
        example = "Phone: 1234567890"
    )]
    #[serde(default)]
    pub text: Option<String>,

    #[field(
        display_name = "Pattern",
        description = "The regex pattern to match (supports capture groups)",
        example = r"(\d{3})(\d{3})(\d{4})"
    )]
    #[serde(default)]
    pub pattern: Option<String>,

    #[field(
        display_name = "Replacement",
        description = "The replacement string (use $1, $2 for capture groups)",
        example = "($1) $2-$3"
    )]
    #[serde(default)]
    pub replacement: Option<String>,

    #[field(
        display_name = "Replace All",
        description = "Replace all matches (true) or only the first (false)",
        default = "true"
    )]
    #[serde(default = "default_true")]
    pub global: bool,

    #[field(
        display_name = "Case Insensitive",
        description = "Match case-insensitively",
        default = "false"
    )]
    #[serde(default)]
    pub case_insensitive: bool,
}

/// Input for regex match operations
#[derive(Debug, Deserialize, Default, CapabilityInput)]
#[capability_input(display_name = "Regex Match Input")]
pub struct RegexMatchInput {
    #[field(
        display_name = "Input Text",
        description = "The text to search within",
        example = "Order #12345 shipped"
    )]
    #[serde(default)]
    pub text: Option<String>,

    #[field(
        display_name = "Pattern",
        description = "The regex pattern to match",
        example = r"Order #(\d+)"
    )]
    #[serde(default)]
    pub pattern: Option<String>,

    #[field(
        display_name = "Capture Group",
        description = "Which capture group to return (0 = full match)",
        default = "0"
    )]
    #[serde(default)]
    pub capture_group: usize,

    #[field(
        display_name = "All Matches",
        description = "Return all matches (true) or only the first (false)",
        default = "false"
    )]
    #[serde(default)]
    pub all_matches: bool,

    #[field(
        display_name = "Case Insensitive",
        description = "Match case-insensitively",
        default = "false"
    )]
    #[serde(default)]
    pub case_insensitive: bool,
}

/// Input for regex test operations
#[derive(Debug, Deserialize, Default, CapabilityInput)]
#[capability_input(display_name = "Regex Test Input")]
pub struct RegexTestInput {
    #[field(
        display_name = "Input Text",
        description = "The text to test",
        example = "test@example.com"
    )]
    #[serde(default)]
    pub text: Option<String>,

    #[field(
        display_name = "Pattern",
        description = "The regex pattern to test",
        example = r"^[\w.-]+@[\w.-]+\.\w+$"
    )]
    #[serde(default)]
    pub pattern: Option<String>,

    #[field(
        display_name = "Case Insensitive",
        description = "Match case-insensitively",
        default = "false"
    )]
    #[serde(default)]
    pub case_insensitive: bool,
}

/// Input for regex split operations
#[derive(Debug, Deserialize, Default, CapabilityInput)]
#[capability_input(display_name = "Regex Split Input")]
pub struct RegexSplitInput {
    #[field(
        display_name = "Input Text",
        description = "The text to split",
        example = "a,b;c\td"
    )]
    #[serde(default)]
    pub text: Option<String>,

    #[field(
        display_name = "Pattern",
        description = "The regex pattern to split on",
        example = r"[,;\t]+"
    )]
    #[serde(default)]
    pub pattern: Option<String>,

    #[field(
        display_name = "Limit",
        description = "Maximum number of splits (0 = unlimited)",
        default = "0"
    )]
    #[serde(default)]
    pub limit: usize,
}

// ============================================================================
// Output types
// ============================================================================

/// Base64-encoded file with optional metadata. Used by `to-base64`.
#[derive(Debug, Clone, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(
    display_name = "File Data",
    description = "Base64-encoded file with optional metadata"
)]
pub struct FileData {
    #[field(display_name = "Content", description = "Base64-encoded file content")]
    pub content: String,

    #[field(
        display_name = "Filename",
        description = "Original filename (optional)"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,

    #[field(
        display_name = "MIME Type",
        description = "MIME type (e.g., 'text/plain', 'text/csv', 'application/xml')"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "mimeType")]
    pub mime_type: Option<String>,
}

impl FileData {
    /// Decode the base64 content to raw bytes
    fn decode(&self) -> Result<Vec<u8>, AgentError> {
        BASE64.decode(&self.content).map_err(|e| {
            AgentError::permanent(
                "FILE_BASE64_DECODE_ERROR",
                format!("Failed to decode base64 file content: {}", e),
            )
            .with_attr("decode_error", e.to_string())
        })
    }

    /// Create FileData from raw bytes
    fn from_bytes(data: Vec<u8>, filename: Option<String>, mime_type: Option<String>) -> Self {
        FileData {
            content: BASE64.encode(&data),
            filename,
            mime_type,
        }
    }

    /// Try to parse a Value as FileData
    fn from_value(value: &Value) -> Result<Self, AgentError> {
        match value {
            Value::String(s) => Ok(FileData {
                content: s.clone(),
                filename: None,
                mime_type: None,
            }),
            Value::Object(_) => serde_json::from_value(value.clone()).map_err(|e| {
                AgentError::permanent(
                    "FILE_INVALID_STRUCTURE",
                    format!("Invalid file data structure: {}", e),
                )
                .with_attr("parse_error", e.to_string())
            }),
            other => {
                let type_name = match other {
                    Value::Null => "null",
                    Value::Bool(_) => "boolean",
                    Value::Number(_) => "number",
                    _ => "unknown",
                };
                Err(AgentError::permanent(
                    "FILE_INVALID_INPUT_TYPE",
                    "File data must be a string (base64) or an object with a content field",
                )
                .with_attr("received_type", type_name))
            }
        }
    }
}

/// Result of `detect-encoding`.
#[derive(Debug, Clone, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(
    display_name = "Detected Encoding",
    description = "Result of character-encoding detection"
)]
pub struct DetectEncodingOutput {
    #[field(
        display_name = "Encoding",
        description = "Canonical encoding name (e.g. 'UTF-8', 'windows-1252', 'Shift_JIS'). Feed this straight into any encoding-sensitive capability."
    )]
    pub encoding: String,

    #[field(
        display_name = "Confident",
        description = "True if a BOM was found or the bytes contain non-ASCII; false for pure-ASCII input where the label is arbitrary"
    )]
    pub confident: bool,

    #[field(
        display_name = "BOM",
        description = "Whether a byte-order mark determined the encoding"
    )]
    pub bom: bool,
}

// ============================================================================
// Capabilities — annotated for metadata; the `__executor_*` fns the macro
// emits are what the wasm Guest impl dispatches to.
// ============================================================================

/// Creates a secure hash of the input text using SHA-256
#[capability(
    id = "hash-text",
    module = "text",
    display_name = "Hash Text",
    description = "Create a SHA-256 hash of the input text"
)]
pub fn hash_text(input: SimpleTextInput) -> Result<String, String> {
    let text = input.text.unwrap_or_default();
    if text.is_empty() {
        return Ok(String::new());
    }
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    let result = hasher.finalize();
    let hex_string = result
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect::<String>();
    Ok(hex_string)
}

/// Decode base64 content to a string
#[capability(
    id = "from-base64",
    summary = "Turn encoded content back into readable text.",
    module = "text",
    display_name = "From Base64",
    description = "Decode base64 content to a string using the given encoding (or 'Auto' to detect it)"
)]
pub fn from_base64(input: FromBase64Input) -> Result<String, AgentError> {
    let file_data = FileData::from_value(&input.data)?;
    let bytes = file_data.decode()?;
    Ok(runtara_agent_encoding::decode(&bytes, input.encoding).text)
}

/// Detect the character encoding of bytes (BOM + statistical analysis)
#[capability(
    id = "detect-encoding",
    module = "text",
    display_name = "Detect Encoding",
    description = "Detect the character encoding of bytes using BOM sniffing and statistical analysis (chardetng)",
    errors(
        permanent("FILE_INVALID_STRUCTURE", "Invalid file data structure"),
        permanent("FILE_BASE64_DECODE_ERROR", "Failed to decode base64 file content"),
    )
)]
pub fn detect_encoding(input: DetectEncodingInput) -> Result<DetectEncodingOutput, AgentError> {
    let file_data = FileData::from_value(&input.data)?;
    let bytes = file_data.decode()?;
    let detection = runtara_agent_encoding::detect(
        &bytes,
        input.tld_hint.as_deref().map(str::as_bytes),
        input.allow_utf8,
    );
    Ok(DetectEncodingOutput {
        encoding: detection.encoding_name.to_string(),
        confident: detection.confident,
        bom: detection.bom,
    })
}

/// Encode text into a FileData structure with base64 content
#[capability(
    id = "to-base64",
    summary = "Encode text into a file format that is safe to send or store.",
    module = "text",
    display_name = "To Base64",
    description = "Encode text to base64 as a FileData structure",
    errors(
        permanent("TEXT_INVALID_FILE_DATA", "Invalid file data structure"),
        permanent("TEXT_INVALID_INPUT_TYPE", "Input must be string or file object"),
    )
)]
pub fn to_base64(input: ToBase64Input) -> Result<FileData, AgentError> {
    if input.data.is_object() {
        let mut file: FileData = serde_json::from_value(input.data.clone()).map_err(|e| {
            AgentError::permanent(
                "TEXT_INVALID_FILE_DATA",
                format!("Invalid file data structure: {}", e),
            )
            .with_attr("parse_error", e.to_string())
        })?;
        if input.filename.is_some() {
            file.filename = input.filename;
        }
        if input.mime_type.is_some() {
            file.mime_type = input.mime_type;
        }
        return Ok(file);
    }

    let bytes = match &input.data {
        Value::String(s) => s.as_bytes().to_vec(),
        other => {
            let type_name = match other {
                Value::Null => "null",
                Value::Bool(_) => "boolean",
                Value::Number(_) => "number",
                _ => "unknown",
            };
            return Err(AgentError::permanent(
                "TEXT_INVALID_INPUT_TYPE",
                "Input must be string or file object",
            )
            .with_attr("received_type", type_name));
        }
    };

    Ok(FileData::from_bytes(bytes, input.filename, input.mime_type))
}

/// Replace text using regex patterns with capture group support
#[capability(
    id = "regex-replace",
    module = "text",
    display_name = "Regex Replace",
    description = "Replace text using regex patterns (supports $1, $2 capture groups)"
)]
pub fn regex_replace(input: RegexReplaceInput) -> Result<String, String> {
    let text = input.text.unwrap_or_default();
    if text.is_empty() {
        return Ok(String::new());
    }
    let pattern = input
        .pattern
        .ok_or_else(|| "Pattern is required".to_string())?;
    let replacement = input.replacement.unwrap_or_default();
    let re = build_safe_regex(&pattern, input.case_insensitive)?;
    let result = if input.global {
        re.replace_all(&text, replacement.as_str()).into_owned()
    } else {
        re.replace(&text, replacement.as_str()).into_owned()
    };
    Ok(result)
}

/// Extract text matching a regex pattern
#[capability(
    id = "regex-match",
    module = "text",
    display_name = "Regex Match",
    description = "Extract text matching a regex pattern (returns matches or capture groups)"
)]
pub fn regex_match(input: RegexMatchInput) -> Result<Value, String> {
    let text = input.text.unwrap_or_default();
    if text.is_empty() {
        return if input.all_matches {
            Ok(Value::Array(vec![]))
        } else {
            Ok(Value::Null)
        };
    }
    let pattern = input
        .pattern
        .ok_or_else(|| "Pattern is required".to_string())?;
    let re = build_safe_regex(&pattern, input.case_insensitive)?;
    if input.all_matches {
        let matches: Vec<Value> = re
            .captures_iter(&text)
            .filter_map(|caps| {
                caps.get(input.capture_group)
                    .map(|m| Value::String(m.as_str().to_string()))
            })
            .collect();
        Ok(Value::Array(matches))
    } else {
        match re.captures(&text) {
            Some(caps) => match caps.get(input.capture_group) {
                Some(m) => Ok(Value::String(m.as_str().to_string())),
                None => Ok(Value::Null),
            },
            None => Ok(Value::Null),
        }
    }
}

/// Test if text matches a regex pattern
#[capability(
    id = "regex-test",
    module = "text",
    display_name = "Regex Test",
    description = "Test if text matches a regex pattern (returns true/false)"
)]
pub fn regex_test(input: RegexTestInput) -> Result<bool, String> {
    let text = input.text.unwrap_or_default();
    if text.is_empty() {
        return Ok(false);
    }
    let pattern = input
        .pattern
        .ok_or_else(|| "Pattern is required".to_string())?;
    let re = build_safe_regex(&pattern, input.case_insensitive)?;
    Ok(re.is_match(&text))
}

/// Split text using a regex pattern
#[capability(
    id = "regex-split",
    module = "text",
    display_name = "Regex Split",
    description = "Split text using a regex pattern"
)]
pub fn regex_split(input: RegexSplitInput) -> Result<Vec<String>, String> {
    let text = input.text.unwrap_or_default();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let pattern = input
        .pattern
        .ok_or_else(|| "Pattern is required".to_string())?;
    let re = build_safe_regex(&pattern, false)?;
    let result: Vec<String> = if input.limit > 0 {
        re.splitn(&text, input.limit)
            .map(|s| s.to_string())
            .collect()
    } else {
        re.split(&text).map(|s| s.to_string()).collect()
    };
    Ok(result)
}

// ============================================================================
// Shared helpers
// ============================================================================

/// Build a regex with safety limits to prevent ReDoS attacks.
/// Returns `AgentError` (auto-converted to JSON via `Into<String>`).
fn build_safe_regex(pattern: &str, case_insensitive: bool) -> Result<regex::Regex, AgentError> {
    RegexBuilder::new(pattern)
        .case_insensitive(case_insensitive)
        .size_limit(10 * (1 << 20))
        .dfa_size_limit(10 * (1 << 20))
        .build()
        .map_err(|e| {
            AgentError::permanent(
                "TEXT_INVALID_REGEX",
                format!("Invalid regex pattern: {}", e),
            )
            .with_attr("pattern", pattern.to_string())
            .with_attr("regex_error", e.to_string())
        })
}

// ============================================================================
// AgentInfo assembler (host-only; the wasm binary doesn't need it)
// ============================================================================

/// Build the canonical `AgentInfo` for this agent by walking the macro-emitted
/// `&'static` statics. The workspace `runtara-agent-bundle-emit` binary calls
/// this on the host architecture and writes the JSON to disk; the wasm binary
/// itself never executes this code, so we cfg-gate it out to keep the
/// component small.
#[cfg(not(target_arch = "wasm32"))]
pub fn agent_info() -> runtara_dsl::agent_meta::AgentInfo {
    use runtara_dsl::agent_meta::{
        AgentInfo, CapabilityMeta, InputTypeMeta, OutputTypeMeta, capability_to_api_with_types,
    };
    use std::collections::HashMap;

    let caps: &[&'static CapabilityMeta] = &[
        &__CAPABILITY_META_HASH_TEXT,
        &__CAPABILITY_META_FROM_BASE64,
        &__CAPABILITY_META_DETECT_ENCODING,
        &__CAPABILITY_META_TO_BASE64,
        &__CAPABILITY_META_REGEX_REPLACE,
        &__CAPABILITY_META_REGEX_MATCH,
        &__CAPABILITY_META_REGEX_TEST,
        &__CAPABILITY_META_REGEX_SPLIT,
    ];

    let input_types: HashMap<&'static str, &'static InputTypeMeta> = [
        (
            "SimpleTextInput",
            &__INPUT_META_SimpleTextInput as &InputTypeMeta,
        ),
        ("FromBase64Input", &__INPUT_META_FromBase64Input),
        ("DetectEncodingInput", &__INPUT_META_DetectEncodingInput),
        ("ToBase64Input", &__INPUT_META_ToBase64Input),
        ("RegexReplaceInput", &__INPUT_META_RegexReplaceInput),
        ("RegexMatchInput", &__INPUT_META_RegexMatchInput),
        ("RegexTestInput", &__INPUT_META_RegexTestInput),
        ("RegexSplitInput", &__INPUT_META_RegexSplitInput),
    ]
    .into_iter()
    .collect();

    let output_types: HashMap<&'static str, &'static OutputTypeMeta> = [
        ("FileData", &__OUTPUT_META_FileData as &OutputTypeMeta),
        ("DetectEncodingOutput", &__OUTPUT_META_DetectEncodingOutput),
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
        id: "text".into(),
        name: "Text".into(),
        description:
            "Text capabilities for regular expressions, base64, encoding detection, and hashing"
                .into(),
        has_side_effects: false,
        supports_connections: false,
        integration_ids: vec![],
        capabilities,
    }
}

// ============================================================================
// Wasm component plumbing
// ============================================================================

runtara_agent_macro::agent_component!(
    agent = "text",
    capabilities = [
        hash_text,
        from_base64,
        detect_encoding,
        to_base64,
        regex_replace,
        regex_match,
        regex_test,
        regex_split,
    ],
);

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // ============================================================================
    // Hashing and base64 tests
    // ============================================================================

    #[test]
    fn test_hash_text() {
        let input = SimpleTextInput {
            text: Some("Hello World".to_string()),
        };
        let result = hash_text(input).unwrap();
        // SHA-256 hash of "Hello World"
        assert_eq!(
            result,
            "a591a6d40bf420404a011733cfb7b190d62c65bf0bcda32b57b277d9ad9f146e"
        );
    }

    #[test]
    fn test_hash_text_empty() {
        let input = SimpleTextInput {
            text: Some("".to_string()),
        };
        let result = hash_text(input).unwrap();
        assert_eq!(result, "");
    }

    #[test]
    fn test_from_base64_with_string_input() {
        let encoded = FileData::from_bytes("hello".as_bytes().to_vec(), None, None).content;
        let input = FromBase64Input {
            data: json!(encoded),
            encoding: Encoding::default(),
        };

        let result = from_base64(input).unwrap();
        assert_eq!(result, "hello");
    }

    #[test]
    fn test_from_base64_auto_detects_windows_1252() {
        // 0xE9 = 'é' in windows-1252; invalid as UTF-8, so "Auto" must detect it.
        let encoded = FileData::from_bytes(vec![b'c', b'a', b'f', 0xE9], None, None).content;
        let input = FromBase64Input {
            data: json!(encoded),
            encoding: Encoding::Auto,
        };
        let result = from_base64(input).unwrap();
        assert_eq!(result, "café");
    }

    #[test]
    fn test_detect_encoding_reports_aligned_name() {
        let encoded = FileData::from_bytes(vec![b'h', 0xE9, b'l', b'l', b'o'], None, None).content;
        let input = DetectEncodingInput {
            data: json!(encoded),
            tld_hint: None,
            allow_utf8: true,
        };
        let out = detect_encoding(input).unwrap();
        // The reported name must parse straight back into an Encoding.
        assert!(Encoding::from_label(&out.encoding).is_some());
        assert!(out.confident);
    }

    #[test]
    fn test_to_base64_from_string() {
        let input = ToBase64Input {
            data: json!("hi"),
            filename: Some("note.txt".to_string()),
            mime_type: Some("text/plain".to_string()),
        };

        let result = to_base64(input).unwrap();
        assert_eq!(result.filename.as_deref(), Some("note.txt"));
        assert_eq!(result.mime_type.as_deref(), Some("text/plain"));
        assert_eq!(String::from_utf8(result.decode().unwrap()).unwrap(), "hi");
    }

    // ============================================================================
    // Regex operations tests
    // ============================================================================

    #[test]
    fn test_regex_replace_basic() {
        let input = RegexReplaceInput {
            text: Some("Phone: 1234567890".to_string()),
            pattern: Some(r"(\d{3})(\d{3})(\d{4})".to_string()),
            replacement: Some("($1) $2-$3".to_string()),
            ..Default::default()
        };
        let result = regex_replace(input).unwrap();
        assert_eq!(result, "Phone: (123) 456-7890");
    }

    #[test]
    fn test_regex_replace_global() {
        let input = RegexReplaceInput {
            text: Some("foo bar foo baz".to_string()),
            pattern: Some("foo".to_string()),
            replacement: Some("qux".to_string()),
            global: true,
            ..Default::default()
        };
        let result = regex_replace(input).unwrap();
        assert_eq!(result, "qux bar qux baz");
    }

    #[test]
    fn test_regex_replace_first_only() {
        let input = RegexReplaceInput {
            text: Some("foo bar foo baz".to_string()),
            pattern: Some("foo".to_string()),
            replacement: Some("qux".to_string()),
            global: false,
            ..Default::default()
        };
        let result = regex_replace(input).unwrap();
        assert_eq!(result, "qux bar foo baz");
    }

    #[test]
    fn test_regex_replace_case_insensitive() {
        let input = RegexReplaceInput {
            text: Some("Hello HELLO hello".to_string()),
            pattern: Some("hello".to_string()),
            replacement: Some("hi".to_string()),
            case_insensitive: true,
            global: true,
        };
        let result = regex_replace(input).unwrap();
        assert_eq!(result, "hi hi hi");
    }

    #[test]
    fn test_regex_replace_empty_text() {
        let input = RegexReplaceInput {
            text: Some("".to_string()),
            pattern: Some("foo".to_string()),
            replacement: Some("bar".to_string()),
            ..Default::default()
        };
        let result = regex_replace(input).unwrap();
        assert_eq!(result, "");
    }

    #[test]
    fn test_regex_replace_invalid_pattern() {
        let input = RegexReplaceInput {
            text: Some("test".to_string()),
            pattern: Some("[invalid".to_string()),
            replacement: Some("".to_string()),
            ..Default::default()
        };
        let result = regex_replace(input);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Invalid regex pattern"));
    }

    #[test]
    fn test_regex_match_basic() {
        let input = RegexMatchInput {
            text: Some("Order #12345 shipped".to_string()),
            pattern: Some(r"Order #(\d+)".to_string()),
            capture_group: 1,
            ..Default::default()
        };
        let result = regex_match(input).unwrap();
        assert_eq!(result, json!("12345"));
    }

    #[test]
    fn test_regex_match_full_match() {
        let input = RegexMatchInput {
            text: Some("Order #12345 shipped".to_string()),
            pattern: Some(r"Order #(\d+)".to_string()),
            capture_group: 0,
            ..Default::default()
        };
        let result = regex_match(input).unwrap();
        assert_eq!(result, json!("Order #12345"));
    }

    #[test]
    fn test_regex_match_all_matches() {
        let input = RegexMatchInput {
            text: Some("Order #123, Order #456, Order #789".to_string()),
            pattern: Some(r"Order #(\d+)".to_string()),
            capture_group: 1,
            all_matches: true,
            ..Default::default()
        };
        let result = regex_match(input).unwrap();
        assert_eq!(result, json!(["123", "456", "789"]));
    }

    #[test]
    fn test_regex_match_no_match() {
        let input = RegexMatchInput {
            text: Some("Hello World".to_string()),
            pattern: Some(r"\d+".to_string()),
            ..Default::default()
        };
        let result = regex_match(input).unwrap();
        assert_eq!(result, Value::Null);
    }

    #[test]
    fn test_regex_match_empty_all_matches() {
        let input = RegexMatchInput {
            text: Some("Hello World".to_string()),
            pattern: Some(r"\d+".to_string()),
            all_matches: true,
            ..Default::default()
        };
        let result = regex_match(input).unwrap();
        assert_eq!(result, json!([]));
    }

    #[test]
    fn test_regex_test_matching() {
        let input = RegexTestInput {
            text: Some("test@example.com".to_string()),
            pattern: Some(r"[\w.-]+@[\w.-]+\.\w+".to_string()),
            ..Default::default()
        };
        let result = regex_test(input).unwrap();
        assert!(result);
    }

    #[test]
    fn test_regex_test_not_matching() {
        let input = RegexTestInput {
            text: Some("not-an-email".to_string()),
            pattern: Some(r"[\w.-]+@[\w.-]+\.\w+".to_string()),
            ..Default::default()
        };
        let result = regex_test(input).unwrap();
        assert!(!result);
    }

    #[test]
    fn test_regex_test_case_insensitive() {
        let input = RegexTestInput {
            text: Some("HELLO".to_string()),
            pattern: Some("hello".to_string()),
            case_insensitive: true,
        };
        let result = regex_test(input).unwrap();
        assert!(result);
    }

    #[test]
    fn test_regex_split_basic() {
        let input = RegexSplitInput {
            text: Some("a,b;c\td".to_string()),
            pattern: Some(r"[,;\t]+".to_string()),
            limit: 0,
        };
        let result = regex_split(input).unwrap();
        assert_eq!(result, vec!["a", "b", "c", "d"]);
    }

    #[test]
    fn test_regex_split_with_limit() {
        let input = RegexSplitInput {
            text: Some("a,b,c,d,e".to_string()),
            pattern: Some(",".to_string()),
            limit: 3,
        };
        let result = regex_split(input).unwrap();
        assert_eq!(result, vec!["a", "b", "c,d,e"]);
    }

    #[test]
    fn test_regex_split_whitespace() {
        let input = RegexSplitInput {
            text: Some("hello   world\t\tfoo".to_string()),
            pattern: Some(r"\s+".to_string()),
            limit: 0,
        };
        let result = regex_split(input).unwrap();
        assert_eq!(result, vec!["hello", "world", "foo"]);
    }
}

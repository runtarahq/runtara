// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

use serde::Deserialize;
use serde_json::Value;

use crate::AgentError;

/// `deserialize_with` for a nullable optional input: an explicit `null`
/// becomes `Some(None)` instead of collapsing into an absent field (`None`),
/// so a step can clear a nullable vendor field rather than leave it unchanged.
pub fn nullable<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Formats a query, header, or path parameter as text.
pub trait ParamValue {
    fn to_param(&self) -> String;

    /// When a parameter is a list whose items should be sent as repeated query
    /// parameters, returns those items as strings.
    fn list_items(&self) -> Option<Vec<String>> {
        None
    }
}

impl ParamValue for str {
    fn to_param(&self) -> String {
        self.to_string()
    }
}

impl ParamValue for String {
    fn to_param(&self) -> String {
        self.clone()
    }
}

impl<T: ParamValue + ?Sized> ParamValue for &T {
    fn to_param(&self) -> String {
        (*self).to_param()
    }

    fn list_items(&self) -> Option<Vec<String>> {
        (*self).list_items()
    }
}

macro_rules! impl_param_to_string {
    ($($t:ty),+ $(,)?) => {
        $(
            impl ParamValue for $t {
                fn to_param(&self) -> String {
                    self.to_string()
                }
            }
        )+
    };
}

impl_param_to_string!(
    bool, i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize, f32, f64
);

impl ParamValue for Value {
    fn to_param(&self) -> String {
        match self {
            Value::String(s) => s.clone(),
            Value::Null => String::new(),
            Value::Array(items) => items
                .iter()
                .map(ParamValue::to_param)
                .collect::<Vec<_>>()
                .join(","),
            other => other.to_string(),
        }
    }

    fn list_items(&self) -> Option<Vec<String>> {
        match self {
            Value::Array(items) => Some(items.iter().map(ParamValue::to_param).collect()),
            _ => None,
        }
    }
}

impl<T: ParamValue> ParamValue for Vec<T> {
    fn to_param(&self) -> String {
        self.iter()
            .map(ParamValue::to_param)
            .collect::<Vec<_>>()
            .join(",")
    }

    fn list_items(&self) -> Option<Vec<String>> {
        Some(self.iter().map(ParamValue::to_param).collect())
    }
}

/// RFC 3986 percent-encoding of everything outside unreserved characters.
pub fn percent_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => {
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                out.push('%');
                out.push(HEX[(byte >> 4) as usize] as char);
                out.push(HEX[(byte & 0x0f) as usize] as char);
            }
        }
    }
    out
}

/// Percent-encodes one path segment. `.` and `..` are encoded too: left as is,
/// URL resolution would turn them into "this" or "the parent" resource.
pub fn encode_path<T: ParamValue + ?Sized>(value: &T) -> String {
    let raw = value.to_param();
    if raw == "." || raw == ".." {
        return raw.replace('.', "%2E");
    }
    percent_encode(&raw)
}

/// Refuses a path with an empty segment (`//` or trailing `/`) or a `.`/`..`
/// segment (including percent-encoded `%2E`).
///
/// An empty or dot path parameter would silently redirect a request to the
/// collection endpoint or a parent resource; catching it before sending avoids
/// unintended reads or writes.
pub fn check_path(method: &str, path: &str, prefix: &str) -> Result<(), AgentError> {
    check_path_inner(method, path, prefix, None)
}

/// Like [`check_path`], also rejecting segments whose stem before `suffix`
/// (e.g. `".json"` in Twilio URLs) is empty, `.`, or `..`.
pub fn check_path_with_suffix(
    method: &str,
    path: &str,
    prefix: &str,
    suffix: &str,
) -> Result<(), AgentError> {
    check_path_inner(method, path, prefix, Some(suffix))
}

fn check_path_inner(
    method: &str,
    path: &str,
    prefix: &str,
    strip_suffix: Option<&str>,
) -> Result<(), AgentError> {
    let refuse = |reason: &str| {
        AgentError::permanent(
            format!("{prefix}_INVALID_INPUT"),
            format!("{prefix} {method} {path}: a path parameter is {reason}"),
        )
        .with_attr("path", path)
    };
    for segment in path.split('/').skip(1) {
        if segment.is_empty() || strip_suffix.is_some_and(|sfx| segment == sfx) {
            return Err(refuse("empty"));
        }
        let stem = strip_suffix
            .and_then(|sfx| segment.strip_suffix(sfx))
            .unwrap_or(segment);
        let dots = stem.to_ascii_lowercase().replace("%2e", ".");
        if dots == "." || dots == ".." {
            return Err(refuse("`.` or `..`"));
        }
    }
    Ok(())
}

// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Lexical and canonical path confinement for SFTP connections with an
//! optional `base_path`.

use runtara_sftp_contract::SftpError;

/// Normalize a POSIX path lexically (collapsing `.` and redundant `/` and
/// resolving `..`). Returns `Err` if the path contains NUL bytes or climbs
/// above root (`/`).
fn normalize_lexical(path: &str, absolute: bool) -> Result<String, SftpError> {
    if path.contains('\0') {
        return Err(SftpError::invalid("SFTP path must not contain NUL bytes"));
    }
    let mut stack: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if stack.pop().is_none() {
                    return Err(SftpError::outside_base(
                        "SFTP path escapes above the allowed root directory",
                    ));
                }
            }
            other => stack.push(other),
        }
    }
    if absolute {
        if stack.is_empty() {
            Ok("/".to_owned())
        } else {
            Ok(format!("/{}", stack.join("/")))
        }
    } else if stack.is_empty() {
        Ok(".".to_owned())
    } else {
        Ok(stack.join("/"))
    }
}

/// Resolve a caller-supplied remote path against an optional connection `base_path`.
///
/// Rules:
/// - Empty or `.` maps to `base_path` (when set) or `.` (when unset).
/// - When `base_path` is `Some(base)`:
///   - Relative paths are joined onto `base` and checked not to climb above `base`.
///   - Absolute paths must already lie within `base` (either equal to `base` or
///     prefixed with `{base}/`); otherwise `PathOutsideBase` is returned.
/// - When `base_path` is `None`:
///   - Relative and absolute paths are lexically normalized (rejecting NUL bytes
///     and `..` above `/`).
pub fn resolve_remote_path(base_path: Option<&str>, requested: &str) -> Result<String, SftpError> {
    let trimmed = requested.trim();
    if trimmed.contains('\0') {
        return Err(SftpError::invalid("SFTP path must not contain NUL bytes"));
    }

    let Some(base_raw) = base_path.map(str::trim).filter(|s| !s.is_empty()) else {
        if trimmed.is_empty() || trimmed == "." {
            return Ok(".".to_owned());
        }
        return normalize_lexical(trimmed, trimmed.starts_with('/'));
    };

    let base = normalize_lexical(base_raw, true)?;
    if trimmed.is_empty() || trimmed == "." {
        return Ok(base);
    }

    let candidate = if trimmed.starts_with('/') {
        normalize_lexical(trimmed, true)?
    } else {
        let joined = if base == "/" {
            format!("/{trimmed}")
        } else {
            format!("{base}/{trimmed}")
        };
        normalize_lexical(&joined, true)?
    };

    verify_canonical_within_base(Some(&base), &candidate)?;
    Ok(candidate)
}

/// Verify that a server-canonicalized path stays within `base_path` (if set).
pub fn verify_canonical_within_base(
    base_path: Option<&str>,
    canonical: &str,
) -> Result<(), SftpError> {
    let Some(base_raw) = base_path.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let base = normalize_lexical(base_raw, true)?;
    let canon = normalize_lexical(canonical, true)?;
    if base == "/" {
        return Ok(());
    }
    let within = canon == base
        || canon
            .strip_prefix(&base)
            .is_some_and(|rest| rest.starts_with('/'));
    if !within {
        return Err(SftpError::outside_base(format!(
            "SFTP path '{canonical}' is outside the connection's base_path '{base}'"
        )));
    }
    Ok(())
}

/// Parent directory of a resolved path, if any.
pub fn parent_dir(path: &str) -> Option<String> {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "." {
        return None;
    }
    match trimmed.rsplit_once('/') {
        Some(("", _)) => Some("/".to_owned()),
        Some((parent, _)) => Some(parent.to_owned()),
        None => Some(".".to_owned()),
    }
}

/// File name component of a resolved path.
pub fn file_name(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return "/".to_owned();
    }
    trimmed
        .rsplit_once('/')
        .map(|(_, name)| name.to_owned())
        .unwrap_or_else(|| trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_sftp_contract::SftpErrorCode;

    #[test]
    fn resolves_within_base_path_and_blocks_escapes() {
        assert_eq!(
            resolve_remote_path(Some("/incoming"), "").unwrap(),
            "/incoming"
        );
        assert_eq!(
            resolve_remote_path(Some("/incoming"), ".").unwrap(),
            "/incoming"
        );
        assert_eq!(
            resolve_remote_path(Some("/incoming"), "orders/2026.csv").unwrap(),
            "/incoming/orders/2026.csv"
        );
        assert_eq!(
            resolve_remote_path(Some("/incoming"), "/incoming/orders/2026.csv").unwrap(),
            "/incoming/orders/2026.csv"
        );
        assert_eq!(
            resolve_remote_path(Some("/incoming/"), "a/../b.txt").unwrap(),
            "/incoming/b.txt"
        );

        // Traversal and sibling-prefix escapes are refused.
        for bad in [
            "../secret.txt",
            "orders/../../secret.txt",
            "/etc/passwd",
            "/incoming-evil/file.txt",
        ] {
            let err = resolve_remote_path(Some("/incoming"), bad).unwrap_err();
            assert_eq!(err.code, SftpErrorCode::PathOutsideBase, "{bad}");
        }

        // Canonical symlink escape check blocks sibling prefixes too.
        assert!(verify_canonical_within_base(Some("/incoming"), "/incoming/sub/a").is_ok());
        assert_eq!(
            verify_canonical_within_base(Some("/incoming"), "/incoming2/a")
                .unwrap_err()
                .code,
            SftpErrorCode::PathOutsideBase
        );
        assert_eq!(
            verify_canonical_within_base(Some("/incoming"), "/etc/shadow")
                .unwrap_err()
                .code,
            SftpErrorCode::PathOutsideBase
        );
    }

    #[test]
    fn rejects_nul_bytes_and_root_escapes() {
        assert_eq!(
            resolve_remote_path(None, "foo\0bar").unwrap_err().code,
            SftpErrorCode::InvalidRequest
        );
        assert_eq!(
            resolve_remote_path(None, "/../etc").unwrap_err().code,
            SftpErrorCode::PathOutsideBase
        );
        assert_eq!(
            resolve_remote_path(None, "files/report.csv").unwrap(),
            "files/report.csv"
        );
    }
}

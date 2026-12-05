// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The version this server reports: the release it was deployed as.
//!
//! A build is made once, from a commit, and released later by promoting it
//! unchanged: the same bytes are deployed as `14.0.5`, or as an unreleased
//! build. So the version is given when the server starts
//! (`RUNTARA_VERSION`), and only without one is it the version the build was
//! stamped with (`BUILD_VERSION`: `build-<commit12>` for a build from main).
//!
//! What identifies the build itself (whether a recorded compile failure still
//! applies, whether engines on one database run the same binary) stays the
//! stamped version and the commit: a release's name says nothing about which
//! binary runs.

use std::sync::OnceLock;

/// The version reported on `/health`, to MCP clients and in logs.
pub fn version() -> &'static str {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION.get_or_init(|| from(std::env::var("RUNTARA_VERSION").ok().as_deref()))
}

/// `RUNTARA_VERSION` when it is one word of letters, digits, `.`, `-` and `+`
/// (a version, not a sentence), else the stamped version.
fn from(given: Option<&str>) -> String {
    match given.map(str::trim) {
        Some(given)
            if !given.is_empty()
                && given.len() <= 64
                && given
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+')) =>
        {
            given.to_owned()
        }
        Some(given) if !given.trim().is_empty() => {
            eprintln!(
                "RUNTARA_VERSION is not a version; reporting the build's ({})",
                env!("BUILD_VERSION")
            );
            env!("BUILD_VERSION").to_owned()
        }
        _ => env!("BUILD_VERSION").to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_deployed_version_wins_over_the_stamped_one() {
        assert_eq!(from(Some("14.0.5")), "14.0.5");
        assert_eq!(from(Some(" 14.0.5 ")), "14.0.5");
        assert_eq!(from(Some("build-0a1b2c3d4e5f")), "build-0a1b2c3d4e5f");
    }

    #[test]
    fn without_one_or_with_nonsense_it_is_the_stamped_version() {
        assert_eq!(from(None), env!("BUILD_VERSION"));
        assert_eq!(from(Some("")), env!("BUILD_VERSION"));
        assert_eq!(from(Some("14.0.5; rm -rf")), env!("BUILD_VERSION"));
        assert_eq!(from(Some(&"9".repeat(65))), env!("BUILD_VERSION"));
    }
}

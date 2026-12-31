// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Checks of this repository's own conventions.
//!
//! The functions here take text and return what is wrong with it. The tests
//! in `tests/conventions.rs` apply them to the files of the repository.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The licence every crate and source file carries.
pub const LICENCE: &str = "AGPL-3.0-or-later";

const COPYRIGHT_PREFIX: &str = "// Copyright (C) ";
const COPYRIGHT_HOLDER: &str = " SyncMyOrders Sp. z o.o.";

/// What is wrong with the header of a Rust source file, or `None`.
///
/// The first line names the copyright holder and a year; the second is the
/// SPDX licence identifier.
pub fn header_problem(source: &str) -> Option<String> {
    let mut lines = source.lines();
    let copyright = lines.next().unwrap_or("");
    let year = copyright
        .strip_prefix(COPYRIGHT_PREFIX)
        .and_then(|rest| rest.strip_suffix(COPYRIGHT_HOLDER));
    match year {
        Some(year) if year.len() == 4 && year.bytes().all(|b| b.is_ascii_digit()) => {}
        _ => {
            return Some(format!(
                "line 1 must be `{COPYRIGHT_PREFIX}<year>{COPYRIGHT_HOLDER}`"
            ));
        }
    }
    let spdx = format!("// SPDX-License-Identifier: {LICENCE}");
    if lines.next() != Some(spdx.as_str()) {
        return Some(format!("line 2 must be `{spdx}`"));
    }
    None
}

/// The keys of a crate's `[package]` table that must come from the workspace.
pub const INHERITED_KEYS: [&str; 4] = ["edition", "rust-version", "version", "license"];

/// The keys in [`INHERITED_KEYS`] that a crate manifest does not inherit.
pub fn keys_not_inherited(manifest: &str) -> Vec<&'static str> {
    INHERITED_KEYS
        .into_iter()
        .filter(|key| {
            let wanted = format!("{key}.workspace = true");
            !manifest.lines().any(|line| line.trim() == wanted)
        })
        .collect()
}

/// The value of `key = "value"` on a line of its own in a TOML text.
pub fn toml_string<'a>(toml: &'a str, key: &str) -> Option<&'a str> {
    toml.lines().find_map(|line| {
        let rest = line.trim().strip_prefix(key)?.trim_start();
        let value = rest.strip_prefix('=')?.trim();
        value.strip_prefix('"')?.strip_suffix('"')
    })
}

/// The repository's root directory.
pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("the crate is two levels below the root")
        .to_path_buf()
}

/// Every file under `dir` with the given extension, sorted. Directories
/// named `target` and those whose name starts with a dot are not entered.
pub fn files_with_extension(dir: &Path, extension: &str) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if entry.file_type()?.is_dir() {
                if name != "target" && !name.starts_with('.') {
                    pending.push(path);
                }
            } else if path.extension().is_some_and(|e| e == extension) {
                found.push(path);
            }
        }
    }
    found.sort();
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "// Copyright (C) 2026 SyncMyOrders Sp. z o.o.\n\
                        // SPDX-License-Identifier: AGPL-3.0-or-later\n";

    #[test]
    fn a_full_header_is_accepted() {
        assert_eq!(header_problem(GOOD), None);
        assert_eq!(
            header_problem(&format!("{GOOD}//! Docs.\nfn f() {{}}\n")),
            None
        );
    }

    #[test]
    fn any_four_digit_year_is_accepted() {
        assert_eq!(header_problem(&GOOD.replace("2026", "2031")), None);
        assert!(header_problem(&GOOD.replace("2026", "26")).is_some());
        assert!(header_problem(&GOOD.replace("2026", "2026-2027")).is_some());
    }

    #[test]
    fn a_missing_or_late_header_is_refused() {
        assert!(header_problem("").is_some());
        assert!(header_problem("fn f() {}\n").is_some());
        assert!(header_problem(&format!("\n{GOOD}")).is_some());
    }

    #[test]
    fn another_holder_is_refused() {
        let problem = header_problem(&GOOD.replace("SyncMyOrders", "Someone")).unwrap();
        assert!(problem.starts_with("line 1"), "{problem}");
    }

    #[test]
    fn another_licence_or_no_licence_line_is_refused() {
        let problem = header_problem(&GOOD.replace("AGPL-3.0-or-later", "MIT")).unwrap();
        assert!(problem.starts_with("line 2"), "{problem}");
        let first_line_only = GOOD.lines().next().unwrap();
        assert!(header_problem(first_line_only).is_some());
    }

    #[test]
    fn inherited_keys_are_recognised() {
        let manifest = "[package]\nname = \"x\"\nedition.workspace = true\n  \
                        rust-version.workspace = true\nversion.workspace = true\n\
                        license.workspace = true\n";
        assert!(keys_not_inherited(manifest).is_empty());
    }

    #[test]
    fn a_key_set_locally_is_reported() {
        let manifest = "[package]\nedition = \"2021\"\nversion.workspace = true\n\
                        rust-version.workspace = true\nlicense = \"MIT\"\n";
        assert_eq!(keys_not_inherited(manifest), ["edition", "license"]);
    }

    #[test]
    fn toml_string_reads_a_quoted_value() {
        let toml = "[toolchain]\nchannel = \"1.99.1\"\ntargets = [\"a\"]\n";
        assert_eq!(toml_string(toml, "channel"), Some("1.99.1"));
        assert_eq!(toml_string(toml, "targets"), None);
        assert_eq!(toml_string(toml, "missing"), None);
    }

    #[test]
    fn toml_string_does_not_match_a_longer_key() {
        assert_eq!(toml_string("channel-x = \"no\"\n", "channel"), None);
    }
}

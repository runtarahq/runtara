// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The components a test compiles against: a folder of components, with the test-only
//! `testkit` agent beside them.
//!
//! `testkit` is built with the components (`scripts/build-agent-components.sh`) but never
//! staged with the ones that ship, so a staged bundle (CI's `target/agent-components`) lacks
//! it. For such a folder the tests use a copy of it with `testkit` added, made once per run.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const TESTKIT_FILES: [&str; 2] = [
    "runtara_agent_testkit.wasm",
    "runtara_agent_testkit.meta.json",
];

/// `dir`, or a copy of it with `testkit` added when it lacks it.
pub fn with_testkit(dir: PathBuf) -> PathBuf {
    if dir.join(TESTKIT_FILES[0]).is_file() {
        return dir;
    }
    static WITH_TESTKIT: OnceLock<PathBuf> = OnceLock::new();
    WITH_TESTKIT
        .get_or_init(|| {
            // Where `scripts/build-agent-components.sh` builds it, which honours
            // `CARGO_TARGET_DIR` as cargo does.
            let built = std::env::var_os("CARGO_TARGET_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"))
                .join("wasm32-wasip2/release");
            let out = std::env::temp_dir().join(format!(
                "runtara-test-components-{}",
                std::process::id()
            ));
            std::fs::create_dir_all(&out).expect("create the test components folder");
            let files = std::fs::read_dir(&dir)
                .unwrap_or_else(|error| panic!("read components {dir:?}: {error}"))
                .map(|entry| entry.expect("component entry").path())
                .filter(|path| path.is_file());
            let testkit = TESTKIT_FILES.iter().map(|name| {
                let path = built.join(name);
                assert!(
                    path.is_file(),
                    "the test-only `testkit` agent is missing at {path:?}; run scripts/build-agent-components.sh"
                );
                path
            });
            for source in files.chain(testkit) {
                let target = out.join(source.file_name().expect("file name"));
                // A link is cheap; the temp dir may sit on another filesystem.
                if !target.exists() && std::fs::hard_link(&source, &target).is_err() {
                    std::fs::copy(&source, &target).expect("copy a component");
                }
            }
            out
        })
        .clone()
}

// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! While Runtara still carries its own copy of the language, every row of its `cases.tsv`
//! must be a row here: a row of Runtara's that is missing or reads differently here is a
//! change to what its workflows mean.
//!
//! The language here has grown past Runtara's copy (`fail`, for one), so rows that are only
//! here are expected.
//!
//! The comparison runs where a Runtara checkout is found: at `RUNTARA_CHECKOUT`, or beside
//! this repository as `../runtara`. Elsewhere there is nothing to compare with and the test
//! passes. Delete it when Runtara takes the language from here.

use std::path::{Path, PathBuf};

const THEIRS: &str = "crates/runtara-dsl/tests/language_cases/cases.tsv";

fn runtara_checkout() -> Option<PathBuf> {
    let root = match std::env::var_os("RUNTARA_CHECKOUT") {
        Some(dir) => PathBuf::from(dir),
        None => Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.."),
    };
    root.join(THEIRS).is_file().then_some(root)
}

/// The rows of a case file: every line that is neither blank nor a comment.
fn rows(text: &str) -> Vec<&str> {
    text.lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
        .collect()
}

#[test]
fn every_case_of_runtara_s_is_a_case_here() {
    let Some(checkout) = runtara_checkout() else {
        eprintln!("no Runtara checkout found; nothing to compare with");
        return;
    };
    let ours = include_str!("language_cases/cases.tsv");
    let theirs = std::fs::read_to_string(checkout.join(THEIRS)).expect("read Runtara's cases");
    let (ours, theirs) = (rows(ours), rows(&theirs));
    let only_there: Vec<_> = theirs.iter().filter(|row| !ours.contains(row)).collect();
    assert!(
        only_there.is_empty(),
        "cases of {} that are not cases here:\n{only_there:#?}",
        checkout.display()
    );
}

#[test]
fn rows_leave_out_blank_lines_and_comments() {
    assert_eq!(
        rows("# a\n\n=\t1\t1\n  \n=\t2\t2\n"),
        ["=\t1\t1", "=\t2\t2"]
    );
}

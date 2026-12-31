// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The corpus for tests: twelve workflows that between them use every form. The sources are
//! `runtara-lisp`'s `tests/corpus/*.rt`.

pub struct CorpusEntry {
    pub name: &'static str,
    pub lisp: &'static str,
}

macro_rules! corpus {
    ($($name:literal),* $(,)?) => {
        &[$(CorpusEntry {
            name: $name,
            lisp: include_str!(concat!("../../runtara-lisp/tests/corpus/", $name, ".rt")),
        }),*]
    };
}

pub const CORPUS: &[CorpusEntry] = corpus![
    "01_linear_agent",
    "02_branching_if_case_cond",
    "03_parallel_fanout_join",
    "04_split_nested_and_options",
    "05_while_polling_loop",
    "06_filter_and_group_by",
    "07_wait_for_signal",
    "08_wait_for_instances",
    "09_try_catch_error_routing",
    "10_ai_agent_full",
    "11_state_and_label_concurrency",
    "12_embed_delay_log_error",
];

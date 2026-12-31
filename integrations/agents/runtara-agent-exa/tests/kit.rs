// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Which requests are sent again after a failure whose outcome is unknown.

use runtara_agent_exa::kit;

fn assert_retried(method: &'static str, path: &str) {
    runtara_agent_kit::testing::assert_retried::<kit::Exa>(method, path, "exa_api_key", "EXA");
}

fn assert_not_retried(method: &'static str, path: &str) {
    runtara_agent_kit::testing::assert_not_retried::<kit::Exa>(method, path, "exa_api_key", "EXA");
}

#[test]
fn reads_sent_as_posts_are_retried() {
    // They bill again, but change nothing.
    for path in ["/search", "/contents", "/answer"] {
        assert_retried("POST", path);
    }
    assert_retried("GET", "/agent/runs/agent_run_1");
    assert_retried("DELETE", "/websets/v0/websets/ws_1");
}

#[test]
fn starting_work_is_not_retried() {
    // A second agent run or Webset would be billed and run twice.
    assert_not_retried("POST", "/agent/runs");
    assert_not_retried("POST", "/websets/v0/websets");
    assert_not_retried("POST", "/agent/runs/agent_run_1/cancel");
}

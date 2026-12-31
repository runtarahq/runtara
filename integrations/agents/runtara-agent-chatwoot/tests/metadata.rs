// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The agent is what `connector.yaml` lists, bound to its connection type,
//! with the account cut from every path (`connection_path_prefix`).

#[test]
fn the_agent_lists_its_operations_for_the_connection_type() {
    let info = runtara_agent_chatwoot::agent_info();
    assert_eq!(info.id, "chatwoot");
    assert_eq!(info.integration_ids, ["chatwoot_access_token"]);
    let ids: Vec<&str> = info.capabilities.iter().map(|c| c.id.as_str()).collect();
    for id in [
        "contact-search",
        "contact-create",
        "new-conversation",
        "create-a-new-message-in-a-conversation",
        "toggle-status-of-a-conversation",
        "assign-a-conversation",
        "conversation-add-labels",
    ] {
        assert!(ids.contains(&id), "{id} in {ids:?}");
    }
    // No capability asks for the account: the connection names it.
    for capability in &info.capabilities {
        assert!(
            capability
                .inputs
                .iter()
                .all(|input| input.name != "account_id"),
            "{} takes account_id",
            capability.id
        );
    }
}

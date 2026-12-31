// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The agent is what `connector.yaml` lists, bound to its connection type,
//! with the connection's headers taken from every input.

#[test]
fn the_agent_lists_its_operations_for_the_connection_type() {
    let info = runtara_agent_invoiceninja::agent_info();
    assert_eq!(info.id, "invoiceninja");
    assert_eq!(info.integration_ids, ["invoiceninja_api_token"]);
    let ids: Vec<&str> = info.capabilities.iter().map(|c| c.id.as_str()).collect();
    for id in [
        "get-clients",
        "store-client",
        "store-invoice",
        "bulk-invoices",
        "store-payment",
        "bulk-quotes",
    ] {
        assert!(ids.contains(&id), "{id} in {ids:?}");
    }
    // The token, X-Requested-With and the answer's index are no input.
    for capability in &info.capabilities {
        for input in &capability.inputs {
            let name = input.name.to_ascii_lowercase();
            assert!(
                !name.contains("token") && !name.contains("requested") && name != "index",
                "{} takes {}",
                capability.id,
                input.name
            );
        }
    }
}

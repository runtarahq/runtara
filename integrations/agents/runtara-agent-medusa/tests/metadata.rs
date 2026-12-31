// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The agent is what `connector.yaml` lists, named as it names them, with
//! the hand-written lists beside the generated operations.

#[test]
fn the_agent_lists_its_operations_for_the_connection_type() {
    let info = runtara_agent_medusa::agent_info();
    assert_eq!(info.id, "medusa");
    assert_eq!(info.integration_ids, ["medusa_secret_key"]);
    let ids: Vec<&str> = info.capabilities.iter().map(|c| c.id.as_str()).collect();
    for id in [
        "get-order",
        "create-order-fulfillment",
        "create-shipment",
        "mark-delivered",
        "complete-order",
        "create-draft-order",
        "convert-draft-order",
        "update-product",
        "update-inventory-level",
        "capture-payment",
        "refund-payment",
    ] {
        assert!(ids.contains(&id), "{id} in {ids:?}");
    }
    // The lists are the hand-written ones, which take Medusa's filters.
    for id in [
        "list-orders",
        "list-draft-orders",
        "list-products",
        "list-customers",
        "list-inventory-items",
        "list-payments",
    ] {
        let list = info.capabilities.iter().find(|c| c.id == id).unwrap();
        for input in ["filters", "q", "fields", "order", "limit", "offset"] {
            assert!(
                list.inputs.iter().any(|i| i.name == input),
                "{id} takes {input}"
            );
        }
    }
}

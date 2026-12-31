// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Capabilities written by hand, listed under `custom_capabilities` in
//! `connector.yaml`, which adds them to the agent beside the generated ones.
//!
//! The lists. Medusa filters a list by any of its fields, each a value
//! (`status=pending`), a list of values (`status[]=pending&status[]=completed`)
//! or an object of operators (`updated_at[$gt]=2026-12-01T00:00:00Z`,
//! `id[$in][]=…`), which the spec writes as a `oneOf` no generated input can
//! take. Here a list takes its filters as one object and sends each as Medusa
//! reads it; `updated_at: {"$gt": …}` is how a workflow polls for what changed,
//! Medusa sending no webhooks of its own.
#![allow(clippy::result_large_err)]

use runtara_agent_macro::{CapabilityInput, CapabilityOutput, capability};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::kit::{self, AgentError, RawConnection};

const PREFIX: &str = "MEDUSA";

/// A page of a list: its records, and how many the filters find.
#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Medusa Page")]
pub struct MedusaPage {
    #[field(
        display_name = "Records",
        description = "The records of this page, with the fields asked for"
    )]
    pub records: Vec<Value>,

    #[field(
        display_name = "Count",
        description = "How many records the filters find, on every page"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<i64>,

    #[field(display_name = "Offset", description = "Where this page starts")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<i64>,

    #[field(display_name = "Limit", description = "The most a page holds")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<i64>,
}

/// The query parameters of `filters`, as Medusa reads them: a value as
/// itself, a list's items as `key[]`, an object's fields as `key[field]`.
pub fn filter_query(filters: &Map<String, Value>) -> Result<Vec<(String, String)>, AgentError> {
    fn push(query: &mut Vec<(String, String)>, key: String, value: &Value) {
        match value {
            Value::Null => {}
            Value::Object(fields) => {
                for (field, value) in fields {
                    push(query, format!("{key}[{field}]"), value);
                }
            }
            Value::Array(items) => {
                for item in items {
                    push(query, format!("{key}[]"), item);
                }
            }
            Value::String(text) => query.push((key, text.clone())),
            other => query.push((key, other.to_string())),
        }
    }
    let mut query = Vec::new();
    for (name, value) in filters {
        let valid = !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b == b'.');
        if !valid {
            return Err(AgentError::permanent(
                "MEDUSA_INVALID_FILTER",
                format!("`{name}` is no field to filter by"),
            ));
        }
        push(&mut query, name.clone(), value);
    }
    Ok(query)
}

/// The page under `key` (`orders`) of a list's answer.
pub fn page(answer: &Value, key: &str) -> MedusaPage {
    MedusaPage {
        records: answer[key].as_array().cloned().unwrap_or_default(),
        count: answer["count"].as_i64(),
        offset: answer["offset"].as_i64(),
        limit: answer["limit"].as_i64(),
    }
}

/// One list capability: its input, its request and the capability itself.
macro_rules! list_capability {
    (
        $function:ident, $input:ident, $path:literal, $key:literal,
        label: $label:literal,
        description: $description:literal,
        filters: $filters:literal,
        example: $example:literal $(,)?
    ) => {
        #[derive(Debug, Serialize, Deserialize, CapabilityInput)]
        #[capability_input(display_name = $label)]
        pub struct $input {
            #[field(skip)]
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub _connection: Option<RawConnection>,

            #[field(display_name = "Filters", description = $filters, example = $example)]
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub filters: Option<Map<String, Value>>,

            #[field(
                display_name = "Search",
                description = "Text to search the records for"
            )]
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub q: Option<String>,

            #[field(
                display_name = "Fields",
                description = "The fields to read, comma-separated; +field adds one to the defaults, *relation a relation's",
                example = "id,status,updated_at,*items"
            )]
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub fields: Option<String>,

            #[field(
                display_name = "Order",
                description = "The field to sort by, with - in front for the highest or latest first",
                example = "-updated_at"
            )]
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub order: Option<String>,

            #[field(
                display_name = "Limit",
                description = "At most this many records (50 when empty)"
            )]
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub limit: Option<i64>,

            #[field(display_name = "Offset", description = "Records to skip first")]
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub offset: Option<i64>,
        }

        impl $input {
            /// The request this capability sends.
            pub fn request(&self) -> Result<kit::Request, AgentError> {
                let mut request = kit::Request::new("GET", String::from($path))
                    .query_opt("q", &self.q)
                    .query_opt("fields", &self.fields)
                    .query_opt("order", &self.order)
                    .query_opt("limit", &self.limit)
                    .query_opt("offset", &self.offset);
                if let Some(filters) = &self.filters {
                    for (name, value) in filter_query(filters)? {
                        request = request.query(&name, &value);
                    }
                }
                Ok(request)
            }
        }

        #[doc = $description]
        #[capability(
            module = "medusa",
            display_name = $label,
            description = $description,
            rate_limited = true
        )]
        pub async fn $function(input: $input) -> Result<MedusaPage, AgentError> {
            let connection = kit::require_connection(&input._connection, PREFIX)?;
            let answer: Value = input.request()?.send(connection, PREFIX).await?;
            Ok(page(&answer, $key))
        }
    };
}

list_capability!(
    list_orders, ListOrdersFilteredInput, "/admin/orders", "orders",
    label: "List Orders",
    description: "Find orders by their fields: status, customer, sales channel, region, dates (updated_at {\"$gt\": …} for what changed since)",
    filters: "By field: a value, a list of values, or operators ($eq, $ne, $in, $nin, $gt, $gte, $lt, $lte, $like): id, status, customer_id, sales_channel_id, region_id, created_at, updated_at",
    example: r#"{"status": ["pending"], "updated_at": {"$gt": "2026-12-01T00:00:00Z"}}"#,
);

list_capability!(
    list_draft_orders, ListDraftOrdersFilteredInput, "/admin/draft-orders", "draft_orders",
    label: "List Draft Orders",
    description: "Find draft orders by their fields",
    filters: "By field: a value, a list of values, or operators ($eq, $in, $gt, $lt, …): id, customer_id, sales_channel_id, region_id, created_at, updated_at",
    example: r#"{"customer_id": "cus_01…"}"#,
);

list_capability!(
    list_products, ListProductsFilteredInput, "/admin/products", "products",
    label: "List Products",
    description: "Find products by their fields: status, handle, collection, category, tags, dates",
    filters: "By field: a value, a list of values, or operators ($eq, $in, $gt, $lt, $like, …): id, status, handle, title, collection_id, category_id, type_id, tag_id, sales_channel_id, created_at, updated_at",
    example: r#"{"status": ["published"], "handle": "t-shirt"}"#,
);

list_capability!(
    list_customers, ListCustomersFilteredInput, "/admin/customers", "customers",
    label: "List Customers",
    description: "Find customers by their fields: email, name, company, groups, dates",
    filters: "By field: a value, a list of values, or operators ($eq, $in, $gt, $lt, $like, …): id, email, first_name, last_name, company_name, groups, has_account, created_at, updated_at",
    example: r#"{"email": "ada@example.com"}"#,
);

list_capability!(
    list_inventory_items, ListInventoryItemsFilteredInput, "/admin/inventory-items", "inventory_items",
    label: "List Inventory Items",
    description: "Find inventory items by their fields: SKU, location, dates",
    filters: "By field: a value, a list of values, or operators ($eq, $in, $gt, $lt, …): id, sku, title, origin_country, location_levels (an object: location_id), created_at, updated_at",
    example: r#"{"sku": ["WIDGET-M", "WIDGET-L"]}"#,
);

list_capability!(
    list_payments, ListPaymentsFilteredInput, "/admin/payments", "payments",
    label: "List Payments",
    description: "Find payments by their fields: payment session, dates",
    filters: "By field: a value, a list of values, or operators ($eq, $in, $gt, $lt, …): id, payment_session_id, created_at, updated_at",
    example: r#"{"created_at": {"$gt": "2026-12-01T00:00:00Z"}}"#,
);

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn filters_are_sent_as_medusa_reads_them() {
        let filters = json!({
            "status": ["pending", "completed"],
            "customer_id": "cus_1",
            "updated_at": {"$gt": "2026-12-01T00:00:00Z"},
            "id": {"$in": ["order_1", "order_2"]},
            "is_giftcard": false,
            "region_id": null,
        });
        let query = filter_query(filters.as_object().unwrap()).unwrap();
        let pairs: Vec<(&str, &str)> = query
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert_eq!(
            pairs,
            [
                ("customer_id", "cus_1"),
                ("id[$in][]", "order_1"),
                ("id[$in][]", "order_2"),
                ("is_giftcard", "false"),
                ("status[]", "pending"),
                ("status[]", "completed"),
                ("updated_at[$gt]", "2026-12-01T00:00:00Z"),
            ]
        );
        for name in ["", "a[b]", "a&b=c", "a b"] {
            let filters = json!({name: 1});
            assert!(
                filter_query(filters.as_object().unwrap()).is_err(),
                "{name}"
            );
        }
    }

    #[test]
    fn a_page_is_the_records_under_the_lists_key() {
        let answer = json!({"orders": [{"id": "order_1"}], "count": 7, "offset": 0, "limit": 1});
        let page = page(&answer, "orders");
        assert_eq!(page.records, [json!({"id": "order_1"})]);
        assert_eq!(page.count, Some(7));
    }
}

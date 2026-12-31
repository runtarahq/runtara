// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Hand-written capabilities listed under `custom_capabilities` in
//! `connector.yaml`.
//!
//! `search_customers` calls `GET /admin-api/customers/search` using indexed
//! PHP query keys (`phrases[0]=…`) and normalizes PrestaShop's response —
//! which is a JSON object keyed by customer ID when matches exist (`{"2": {…}}`)
//! and an empty JSON array (`[]`) when no customer matches — into a consistent
//! typed list.
#![allow(clippy::result_large_err)]

use std::collections::BTreeMap;

use runtara_agent_macro::{CapabilityInput, CapabilityOutput, capability};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::kit::{self, AgentError, RawConnection};

const PREFIX: &str = "PRESTASHOP";

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Search Customers")]
pub struct SearchCustomersInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Phrases",
        description = "One or more search terms matched against customer first name, last name, email, company name, or ID.",
        example = "[\"john@example.com\"]"
    )]
    pub phrases: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Found Customer")]
#[serde(rename_all = "camelCase")]
pub struct FoundCustomerItem {
    #[field(display_name = "Customer ID")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_customer: Option<i64>,

    #[field(display_name = "First Name")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firstname: Option<String>,

    #[field(display_name = "Last Name")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lastname: Option<String>,

    #[field(display_name = "Email")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,

    #[field(display_name = "Full Name and Email")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fullname_and_email: Option<String>,

    #[field(display_name = "Active")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<i64>,

    #[field(display_name = "Company")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub company: Option<String>,

    #[field(display_name = "Default Group ID")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_default_group: Option<i64>,

    #[field(
        display_name = "Groups",
        description = "Customer group map keyed by group ID as returned by PrestaShop."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub groups: Option<Value>,

    #[field(skip)]
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Search Customers Output")]
pub struct SearchCustomersOutput {
    #[field(
        display_name = "Customers",
        description = "Matching customers returned by PrestaShop, ordered by customer ID."
    )]
    #[serde(default)]
    pub customers: Vec<FoundCustomerItem>,
}

impl SearchCustomersInput {
    /// Builds the `/admin-api/customers/search` request with `phrases[i]` query keys.
    pub fn request(&self) -> Result<kit::Request, AgentError> {
        let phrases: Vec<String> = self
            .phrases
            .iter()
            .map(|phrase| phrase.trim())
            .filter(|phrase| !phrase.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        if phrases.is_empty() {
            return Err(AgentError::permanent(
                format!("{PREFIX}_INVALID_REQUEST"),
                "`phrases` must include at least one non-empty search term",
            ));
        }
        Ok(
            kit::Request::new("GET", "/admin-api/customers/search".to_string())
                .query_each("phrases", &phrases),
        )
    }
}

/// Normalizes PrestaShop's `/admin-api/customers/search` payload into a sorted list.
///
/// PrestaShop returns `{"2": {…}, "5": {…}}` when matches exist and `[]` when
/// no customer matches (PHP encodes empty associative arrays as `[]`).
pub fn decode_search_customers(value: Value) -> Result<SearchCustomersOutput, AgentError> {
    let mut customers: Vec<FoundCustomerItem> = match value {
        Value::Array(items) => items
            .into_iter()
            .map(serde_json::from_value)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| {
                AgentError::permanent(
                    format!("{PREFIX}_INVALID_RESPONSE"),
                    format!("PRESTASHOP GET /admin-api/customers/search: {e}"),
                )
            })?,
        Value::Object(map) => map
            .into_values()
            .map(serde_json::from_value)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| {
                AgentError::permanent(
                    format!("{PREFIX}_INVALID_RESPONSE"),
                    format!("PRESTASHOP GET /admin-api/customers/search: {e}"),
                )
            })?,
        other => {
            let kind = match other {
                Value::Null => "null",
                Value::Bool(_) => "boolean",
                Value::Number(_) => "number",
                Value::String(_) => "string",
                Value::Array(_) | Value::Object(_) => unreachable!(),
            };
            return Err(AgentError::permanent(
                format!("{PREFIX}_INVALID_RESPONSE"),
                format!(
                    "PRESTASHOP GET /admin-api/customers/search: expected object or array, got {kind}"
                ),
            ));
        }
    };
    customers.sort_by_key(|c| c.id_customer.unwrap_or(i64::MAX));
    Ok(SearchCustomersOutput { customers })
}

/// Searches PrestaShop customers by first name, last name, email, company, or ID.
#[capability(
    module = "prestashop",
    display_name = "Search Customers",
    summary = "Find PrestaShop customers by name, email or company.",
    description = "Searches customers by one or more phrases matching first name, last name, email, company name, or customer ID. Returns a list of matching customers."
)]
pub async fn search_customers(
    input: SearchCustomersInput,
) -> Result<SearchCustomersOutput, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    let raw: Value = input.request()?.send(connection, PREFIX).await?;
    decode_search_customers(raw)
}

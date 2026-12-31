// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Capabilities written by hand, listed under `custom_capabilities` in
//! `connector.yaml`, which adds them to the agent beside the generated ones.
//!
//! Deleting a record. FreshBooks refuses `DELETE` on its accounting records
//! (but for taxes, which the spec covers): a record is deleted by an update
//! that sets its `vis_state` to 1, which FreshBooks reads as nothing but
//! that, whatever else the update carries. The record is kept, as deleted:
//! lists leave it out (unless they search for `vis_state` 1), a get still
//! finds it, and FreshBooks can restore it. The spec cannot hold a second
//! update on the same path, so each delete is a capability of its own here,
//! answered with the record as FreshBooks then has it.
#![allow(clippy::result_large_err)]

use runtara_agent_macro::{CapabilityInput, capability};
use serde::{Deserialize, Serialize};

use crate::generated::{
    ClientResponse, CreditNoteResponse, EstimateResponse, ExpenseResponse, InvoiceResponse,
    ItemResponse, PaymentResponse,
};
use crate::kit::{self, AgentError, RawConnection};

const PREFIX: &str = "FRESHBOOKS";

/// The update that deletes the record at `path`, whose body FreshBooks wraps
/// in `envelope`: `{"invoice": {"vis_state": 1}}`.
pub fn delete_request(path: String, envelope: &str) -> Result<kit::Request, AgentError> {
    kit::Request::new("PUT", path).json_body(
        kit::Body::new().field("vis_state", &1).envelope(envelope),
        PREFIX,
    )
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Delete Client")]
pub struct DeleteClientInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,
    #[field(display_name = "Client ID", description = "The client's ID.")]
    #[serde(rename = "clientId")]
    pub client_id: i64,
}

impl DeleteClientInput {
    pub fn request(&self) -> Result<kit::Request, AgentError> {
        delete_request(
            format!("/users/clients/{}", kit::encode_path(&self.client_id)),
            "client",
        )
    }
}

/// Deletes a client.
#[capability(
    module = "freshbooks",
    display_name = "Delete Client",
    summary = "Deletes a client.",
    description = "Deletes a client. FreshBooks keeps it as deleted (`vis_state` 1): lists leave it out, and it can be restored in FreshBooks. Answers the client.",
    side_effects = true,
    rate_limited = true
)]
pub async fn delete_client(input: DeleteClientInput) -> Result<ClientResponse, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    input.request()?.send(connection, PREFIX).await
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Delete Invoice")]
pub struct DeleteInvoiceInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,
    #[field(display_name = "Invoice ID", description = "The invoice's ID.")]
    #[serde(rename = "invoiceId")]
    pub invoice_id: i64,
}

impl DeleteInvoiceInput {
    pub fn request(&self) -> Result<kit::Request, AgentError> {
        delete_request(
            format!("/invoices/invoices/{}", kit::encode_path(&self.invoice_id)),
            "invoice",
        )
    }
}

/// Deletes an invoice.
#[capability(
    module = "freshbooks",
    display_name = "Delete Invoice",
    summary = "Deletes an invoice.",
    description = "Deletes an invoice. FreshBooks keeps it as deleted (`vis_state` 1): lists leave it out, and it can be restored in FreshBooks. Answers the invoice.",
    side_effects = true,
    rate_limited = true
)]
pub async fn delete_invoice(input: DeleteInvoiceInput) -> Result<InvoiceResponse, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    input.request()?.send(connection, PREFIX).await
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Delete Payment")]
pub struct DeletePaymentInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,
    #[field(display_name = "Payment ID", description = "The payment's ID.")]
    #[serde(rename = "paymentId")]
    pub payment_id: i64,
}

impl DeletePaymentInput {
    pub fn request(&self) -> Result<kit::Request, AgentError> {
        delete_request(
            format!("/payments/payments/{}", kit::encode_path(&self.payment_id)),
            "payment",
        )
    }
}

/// Deletes a payment.
#[capability(
    module = "freshbooks",
    display_name = "Delete Payment",
    summary = "Deletes a payment, which raises what is outstanding on its invoice again.",
    description = "Deletes a payment, which raises what is outstanding on its invoice again. FreshBooks keeps it as deleted (`vis_state` 1): lists leave it out. Answers the payment.",
    side_effects = true,
    rate_limited = true
)]
pub async fn delete_payment(input: DeletePaymentInput) -> Result<PaymentResponse, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    input.request()?.send(connection, PREFIX).await
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Delete Item")]
pub struct DeleteItemInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,
    #[field(display_name = "Item ID", description = "The item's ID.")]
    #[serde(rename = "itemId")]
    pub item_id: i64,
}

impl DeleteItemInput {
    pub fn request(&self) -> Result<kit::Request, AgentError> {
        delete_request(
            format!("/items/items/{}", kit::encode_path(&self.item_id)),
            "item",
        )
    }
}

/// Deletes an item.
#[capability(
    module = "freshbooks",
    display_name = "Delete Item",
    summary = "Deletes an item.",
    description = "Deletes an item. FreshBooks keeps it as deleted (`vis_state` 1): lists leave it out, and it can be restored in FreshBooks. Answers the item.",
    side_effects = true,
    rate_limited = true
)]
pub async fn delete_item(input: DeleteItemInput) -> Result<ItemResponse, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    input.request()?.send(connection, PREFIX).await
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Delete Expense")]
pub struct DeleteExpenseInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,
    #[field(display_name = "Expense ID", description = "The expense's ID.")]
    #[serde(rename = "expenseId")]
    pub expense_id: i64,
}

impl DeleteExpenseInput {
    pub fn request(&self) -> Result<kit::Request, AgentError> {
        delete_request(
            format!("/expenses/expenses/{}", kit::encode_path(&self.expense_id)),
            "expense",
        )
    }
}

/// Deletes an expense.
#[capability(
    module = "freshbooks",
    display_name = "Delete Expense",
    summary = "Deletes an expense.",
    description = "Deletes an expense. FreshBooks keeps it as deleted (`vis_state` 1): lists leave it out, and it can be restored in FreshBooks. Answers the expense.",
    side_effects = true,
    rate_limited = true
)]
pub async fn delete_expense(input: DeleteExpenseInput) -> Result<ExpenseResponse, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    input.request()?.send(connection, PREFIX).await
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Delete Estimate")]
pub struct DeleteEstimateInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,
    #[field(display_name = "Estimate ID", description = "The estimate's ID.")]
    #[serde(rename = "estimateId")]
    pub estimate_id: i64,
}

impl DeleteEstimateInput {
    pub fn request(&self) -> Result<kit::Request, AgentError> {
        delete_request(
            format!(
                "/estimates/estimates/{}",
                kit::encode_path(&self.estimate_id)
            ),
            "estimate",
        )
    }
}

/// Deletes an estimate.
#[capability(
    module = "freshbooks",
    display_name = "Delete Estimate",
    summary = "Deletes an estimate.",
    description = "Deletes an estimate. FreshBooks keeps it as deleted (`vis_state` 1): lists leave it out, and it can be restored in FreshBooks. Answers the estimate.",
    side_effects = true,
    rate_limited = true
)]
pub async fn delete_estimate(input: DeleteEstimateInput) -> Result<EstimateResponse, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    input.request()?.send(connection, PREFIX).await
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Delete Credit Note")]
pub struct DeleteCreditNoteInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,
    #[field(display_name = "Credit ID", description = "The credit note's ID.")]
    #[serde(rename = "creditId")]
    pub credit_id: i64,
}

impl DeleteCreditNoteInput {
    pub fn request(&self) -> Result<kit::Request, AgentError> {
        delete_request(
            format!(
                "/credit_notes/credit_notes/{}",
                kit::encode_path(&self.credit_id)
            ),
            "credit_note",
        )
    }
}

/// Deletes a credit note.
#[capability(
    module = "freshbooks",
    display_name = "Delete Credit Note",
    summary = "Deletes a credit note.",
    description = "Deletes a credit note. FreshBooks keeps it as deleted (`vis_state` 1): lists leave it out. Answers the credit note.",
    side_effects = true,
    rate_limited = true
)]
pub async fn delete_credit_note(
    input: DeleteCreditNoteInput,
) -> Result<CreditNoteResponse, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    input.request()?.send(connection, PREFIX).await
}

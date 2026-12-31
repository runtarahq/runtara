// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The spec's response examples (`tests/fixtures`, written by `fetch`) are
//! answers of a FreshBooks test account: each must deserialize into the
//! generated output type and survive a round trip without losing or changing
//! a field. And the requests the capabilities build: paths relative to the
//! connection's base URL (the business's account), bodies wrapped in the
//! resource's name, lists in the query as FreshBooks reads them.

use runtara_agent_freshbooks::{
    ClientListResponse, ClientResponse, CreateInvoiceInput, CreatePaymentInput,
    CreditNoteListResponse, CreditNoteResponse, DeleteClientInput, DeleteCreditNoteInput,
    DeleteInvoiceInput, DeleteTaxInput, EmptyResponse, EstimateListResponse, EstimateResponse,
    ExpenseCategoryListResponse, ExpenseCategoryResponse, ExpenseListResponse, ExpenseResponse,
    InvoiceListResponse, InvoiceResponse, ItemListResponse, ItemResponse, ListInvoicesInput,
    PaymentListResponse, PaymentResponse, TaxListResponse, TaxResponse, UpdateInvoiceInput,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// Paths present in `original` but missing after the typed round trip.
fn lost_paths(original: &Value, round_tripped: &Value, at: &str, lost: &mut Vec<String>) {
    match (original, round_tripped) {
        (Value::Object(a), Value::Object(b)) => {
            for (key, value) in a {
                let path = format!("{at}.{key}");
                match b.get(key) {
                    Some(other) => lost_paths(value, other, &path, lost),
                    None if !value.is_null() => lost.push(path),
                    None => {}
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            if a.len() != b.len() {
                lost.push(format!("{at}: {} items became {}", a.len(), b.len()));
            }
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                lost_paths(x, y, &format!("{at}[{i}]"), lost);
            }
        }
        _ => {}
    }
}

/// Values that differ after the round trip.
fn changed_values(original: &Value, round_tripped: &Value, at: &str, changed: &mut Vec<String>) {
    match (original, round_tripped) {
        (Value::Object(a), Value::Object(b)) => {
            for (key, value) in a {
                if let Some(other) = b.get(key) {
                    changed_values(value, other, &format!("{at}.{key}"), changed);
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                changed_values(x, y, &format!("{at}[{i}]"), changed);
            }
        }
        (a, b) if a != b => changed.push(format!("{at}: {a} became {b}")),
        _ => {}
    }
}

fn check<T: DeserializeOwned + Serialize>(name: &str, original: &str) {
    let original: Value = serde_json::from_str(original).unwrap();
    let typed: T = serde_json::from_value(original.clone())
        .unwrap_or_else(|e| panic!("{name}: does not decode: {e}"));
    let round_tripped = serde_json::to_value(&typed).unwrap();
    let mut problems = Vec::new();
    lost_paths(&original, &round_tripped, name, &mut problems);
    changed_values(&original, &round_tripped, name, &mut problems);
    assert!(problems.is_empty(), "{name}:\n{}", problems.join("\n"));
}

macro_rules! answers {
    ($($test:ident: $file:literal => $type:ty),* $(,)?) => {
        $(#[test]
        fn $test() {
            check::<$type>($file, include_str!(concat!("fixtures/", $file, ".json")));
        })*
    };
}

answers! {
    list_clients: "listClients" => ClientListResponse,
    get_client: "getClient" => ClientResponse,
    create_client: "createClient" => ClientResponse,
    update_client: "updateClient" => ClientResponse,
    list_invoices: "listInvoices" => InvoiceListResponse,
    get_invoice_with_lines: "getInvoice" => InvoiceResponse,
    create_invoice: "createInvoice" => InvoiceResponse,
    update_invoice: "updateInvoice" => InvoiceResponse,
    list_payments: "listPayments" => PaymentListResponse,
    get_payment: "getPayment" => PaymentResponse,
    create_payment: "createPayment" => PaymentResponse,
    update_payment: "updatePayment" => PaymentResponse,
    list_items: "listItems" => ItemListResponse,
    get_item: "getItem" => ItemResponse,
    create_item: "createItem" => ItemResponse,
    update_item: "updateItem" => ItemResponse,
    list_taxes: "listTaxes" => TaxListResponse,
    get_tax: "getTax" => TaxResponse,
    create_tax: "createTax" => TaxResponse,
    update_tax: "updateTax" => TaxResponse,
    delete_tax: "deleteTax" => EmptyResponse,
    list_expenses: "listExpenses" => ExpenseListResponse,
    get_expense: "getExpense" => ExpenseResponse,
    create_expense: "createExpense" => ExpenseResponse,
    update_expense: "updateExpense" => ExpenseResponse,
    list_expense_categories: "listExpenseCategories" => ExpenseCategoryListResponse,
    get_expense_category: "getExpenseCategory" => ExpenseCategoryResponse,
    list_estimates: "listEstimates" => EstimateListResponse,
    get_estimate_with_lines: "getEstimate" => EstimateResponse,
    create_estimate: "createEstimate" => EstimateResponse,
    update_estimate: "updateEstimate" => EstimateResponse,
    list_credit_notes: "listCreditNotes" => CreditNoteListResponse,
    get_credit_note_with_lines: "getCreditNote" => CreditNoteResponse,
    create_credit_note: "createCreditNote" => CreditNoteResponse,
    update_credit_note: "updateCreditNote" => CreditNoteResponse,
}

#[test]
fn an_invoices_lines_and_amounts_are_typed() {
    let invoice: InvoiceResponse =
        serde_json::from_str(include_str!("fixtures/getInvoice.json")).unwrap();
    let invoice = invoice.response.unwrap().result.unwrap().invoice.unwrap();
    assert_eq!(invoice.id, Some(269111));
    assert_eq!(invoice.amount.unwrap().amount.as_deref(), Some("56.38"));
    let lines = invoice.lines.unwrap();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].qty.as_deref(), Some("2"));
    assert_eq!(
        lines[0].unit_cost.as_ref().unwrap().amount.as_deref(),
        Some("12.50")
    );
    assert_eq!(lines[0].tax_amount1.as_deref(), Some("5.5"));
}

#[test]
fn metadata_lists_every_operation() {
    let info = runtara_agent_freshbooks::agent_info();
    let mut ids: Vec<&str> = info.capabilities.iter().map(|c| c.id.as_str()).collect();
    ids.sort_unstable();
    let mut expected = Vec::new();
    for resource in [
        "client",
        "invoice",
        "payment",
        "item",
        "tax",
        "expense",
        "estimate",
        "credit-note",
    ] {
        for action in ["get", "create", "update", "delete"] {
            expected.push(format!("{action}-{resource}"));
        }
    }
    expected.extend(
        [
            "list-clients",
            "list-invoices",
            "list-payments",
            "list-items",
            "list-taxes",
            "list-expenses",
            "list-estimates",
            "list-credit-notes",
            "list-expense-categories",
            "get-expense-category",
        ]
        .map(String::from),
    );
    expected.sort_unstable();
    assert_eq!(ids, expected);
    for capability in &info.capabilities {
        let writes = ["create-", "update-", "delete-"]
            .iter()
            .any(|action| capability.id.starts_with(action));
        assert_eq!(capability.has_side_effects, writes, "{}", capability.id);
    }
}

#[test]
fn agent_uses_the_freshbooks_connection() {
    let info = runtara_agent_freshbooks::agent_info();
    assert_eq!(info.integration_ids, ["freshbooks_oauth"]);
}

fn input<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).unwrap()
}

#[test]
fn an_invoice_is_created_inside_its_envelope_with_its_lines() {
    let request = input::<CreateInvoiceInput>(json!({
        "customerid": 205103,
        "create_date": "2026-12-01",
        "lines": [{"type": 0, "name": "Widget", "qty": "2",
                   "unit_cost": {"amount": "12.50", "code": "USD"},
                   "taxName1": "GST", "taxAmount1": "5"}],
        "action_mark_as_sent": true,
    }))
    .request()
    .unwrap();
    assert_eq!(request.method(), "POST");
    // Relative to the connection's base URL, which ends in the account.
    assert_eq!(request.path(), "/invoices/invoices");
    assert_eq!(
        request.body_json().unwrap(),
        json!({"invoice": {
            "customerid": 205103,
            "create_date": "2026-12-01",
            "lines": [{"type": 0, "name": "Widget", "qty": "2",
                       "unit_cost": {"amount": "12.50", "code": "USD"},
                       "taxName1": "GST", "taxAmount1": "5"}],
            "action_mark_as_sent": true,
        }})
    );
}

#[test]
fn only_creating_an_invoice_links_it_to_an_estimate() {
    let create = input::<CreateInvoiceInput>(json!({
        "customerid": 205103,
        "create_date": "2026-12-01",
        "estimateid": 6943,
    }))
    .request()
    .unwrap();
    assert_eq!(
        create.body_json().unwrap(),
        json!({"invoice": {
            "customerid": 205103,
            "create_date": "2026-12-01",
            "estimateid": 6943,
        }})
    );
    let update = input::<UpdateInvoiceInput>(json!({"invoiceId": 269111, "estimateid": 6943}))
        .request()
        .unwrap();
    assert_eq!(update.body_json().unwrap(), json!({"invoice": {}}));

    let info = runtara_agent_freshbooks::agent_info();
    let takes_estimate = |id: &str| {
        let capability = info.capabilities.iter().find(|c| c.id == id).unwrap();
        capability.inputs.iter().any(|i| i.name == "estimateid")
    };
    assert!(takes_estimate("create-invoice"));
    assert!(!takes_estimate("update-invoice"));
}

#[test]
fn a_create_requires_what_freshbooks_requires_and_an_update_does_not() {
    assert!(serde_json::from_value::<CreateInvoiceInput>(json!({"customerid": 1})).is_err());
    assert!(
        serde_json::from_value::<CreatePaymentInput>(json!({
            "invoiceid": 1, "amount": {"amount": "1.00"}, "date": "2026-12-01",
        }))
        .is_err()
    );
    let update = input::<UpdateInvoiceInput>(json!({"invoiceId": 269111, "notes": "Thanks"}))
        .request()
        .unwrap();
    assert_eq!(update.method(), "PUT");
    assert_eq!(update.path(), "/invoices/invoices/269111");
    assert_eq!(
        update.body_json().unwrap(),
        json!({"invoice": {"notes": "Thanks"}})
    );
}

#[test]
fn what_freshbooks_sets_is_no_input() {
    // Read-only fields (amounts, statuses, IDs) are not sent, even if given.
    let request = input::<UpdateInvoiceInput>(json!({
        "invoiceId": 269111,
        "amount": {"amount": "1.00", "code": "USD"},
        "v3_status": "paid",
        "discount": {"rate": "50"},
        "sender_address": {"city": "Elsewhere"},
        "vis_state": 1,
    }))
    .request()
    .unwrap();
    assert_eq!(request.body_json().unwrap(), json!({"invoice": {}}));
}

#[test]
fn a_list_sends_its_search_and_includes_as_freshbooks_reads_them() {
    let request = input::<ListInvoicesInput>(json!({
        "page": 2,
        "per_page": 100,
        "search": {"customerid": 205103, "invoiceids": [1, 2], "date_min": "2026-01-01",
                   "nothing": null},
        "sort": "invoice_number_desc",
        "include": ["lines", "allowed_gateways"],
    }))
    .request()
    .unwrap();
    assert_eq!(request.method(), "GET");
    assert_eq!(request.path(), "/invoices/invoices");
    let mut query: Vec<(String, String)> = request.query_pairs().to_vec();
    query.sort();
    let expected: Vec<(String, String)> = [
        ("include[]", "allowed_gateways"),
        ("include[]", "lines"),
        ("page", "2"),
        ("per_page", "100"),
        ("search[customerid]", "205103"),
        ("search[date_min]", "2026-01-01"),
        ("search[invoiceids][]", "1"),
        ("search[invoiceids][]", "2"),
        ("sort", "invoice_number_desc"),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    assert_eq!(query, expected);
    // No search, no includes: nothing of them is sent.
    let bare = input::<ListInvoicesInput>(json!({"search": {}}))
        .request()
        .unwrap();
    assert!(bare.query_pairs().is_empty(), "{:?}", bare.query_pairs());
}

#[test]
fn a_record_is_deleted_by_its_visibility_and_a_tax_by_delete() {
    for (request, path, envelope) in [
        (
            input::<DeleteClientInput>(json!({"clientId": 205103}))
                .request()
                .unwrap(),
            "/users/clients/205103",
            "client",
        ),
        (
            input::<DeleteInvoiceInput>(json!({"invoiceId": 269111}))
                .request()
                .unwrap(),
            "/invoices/invoices/269111",
            "invoice",
        ),
        (
            input::<DeleteCreditNoteInput>(json!({"creditId": 2509}))
                .request()
                .unwrap(),
            "/credit_notes/credit_notes/2509",
            "credit_note",
        ),
    ] {
        assert_eq!(request.method(), "PUT");
        assert_eq!(request.path(), path);
        assert_eq!(
            request.body_json().unwrap(),
            json!({envelope: {"vis_state": 1}})
        );
    }
    let tax = input::<DeleteTaxInput>(json!({"taxId": 3889}))
        .request()
        .unwrap();
    assert_eq!(tax.method(), "DELETE");
    assert_eq!(tax.path(), "/taxes/taxes/3889");
    assert_eq!(tax.body_json(), None);
}

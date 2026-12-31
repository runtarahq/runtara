// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The agent lists its capabilities for the shared Google connection; a sheet
//! is read and written as records under its header row; requests go to the
//! right host with ranges encoded; Google's errors map to codes a workflow
//! can act on.

use runtara_agent_google_sheets::kit::{self, Protocol};
use runtara_agent_google_sheets::table::{self, Header};
use runtara_agent_google_sheets::{
    CreateSpreadsheetInput, ListSpreadsheetsInput, ReadRowsInput, append_request, append_table,
    cells_request, delete_rows_requests, find_sheet, row_cells, spreadsheet_files,
    spreadsheet_info, spreadsheet_request,
};
use runtara_agent_kit::testing::response;
use serde_json::{Map, Value, json};

fn header(cells: Value) -> Header {
    Header::new(cells.as_array().unwrap(), false).unwrap()
}

fn map(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

#[test]
fn the_agent_lists_its_capabilities_for_the_google_connection() {
    let info = runtara_agent_google_sheets::agent_info();
    assert_eq!(info.id, "google-sheets");
    assert_eq!(info.integration_ids, ["google_oauth"]);
    let ids: Vec<&str> = info.capabilities.iter().map(|c| c.id.as_str()).collect();
    for id in [
        "read-rows",
        "find-rows",
        "append-rows",
        "update-row",
        "upsert-row",
        "delete-rows",
        "get-spreadsheet",
        "create-spreadsheet",
        "add-sheet",
        "rename-sheet",
        "delete-sheet",
        "list-spreadsheets",
        "get-values",
        "batch-get-values",
        "update-values",
        "batch-update-values",
        "append-values",
        "clear-values",
        "batch-clear-values",
        "batch-update-spreadsheet",
        "copy-sheet-to",
    ] {
        assert!(ids.contains(&id), "{id} in {ids:?}");
    }
    for (id, writes) in [
        ("read-rows", false),
        ("find-rows", false),
        ("append-rows", true),
        ("delete-rows", true),
    ] {
        let capability = info.capabilities.iter().find(|c| c.id == id).unwrap();
        assert_eq!(capability.has_side_effects, writes, "{id}");
    }
}

#[test]
fn a1_notation_quotes_sheet_names_and_counts_columns() {
    assert_eq!(table::quote_sheet("Sheet1"), "'Sheet1'");
    assert_eq!(table::quote_sheet("Q1 Sales"), "'Q1 Sales'");
    assert_eq!(table::quote_sheet("It's"), "'It''s'");
    assert_eq!(table::rows_range("Orders!", 2, 1001), "'Orders!'!2:1001");
    assert_eq!(table::column_letters(0), "A");
    assert_eq!(table::column_letters(25), "Z");
    assert_eq!(table::column_letters(26), "AA");
    assert_eq!(table::column_letters(701), "ZZ");
    assert_eq!(table::column_letters(702), "AAA");
    assert_eq!(table::row_span("'Sheet 1'!A5:C6"), Some((5, 6)));
    assert_eq!(table::row_span("Sheet1!A7"), Some((7, 7)));
    assert_eq!(table::row_span("Sheet1!B12:AB12"), Some((12, 12)));
}

#[test]
fn a_spreadsheet_is_named_by_its_id_or_its_address() {
    let id = "1BxiMVs0XRA5nFMdKvBdBZjgmUUqptlbs74OgvE2upms";
    assert_eq!(table::spreadsheet_id(id).unwrap(), id);
    assert_eq!(
        table::spreadsheet_id(&format!(
            "https://docs.google.com/spreadsheets/d/{id}/edit#gid=0"
        ))
        .unwrap(),
        id
    );
    assert_eq!(
        table::spreadsheet_id(&format!(
            " https://docs.google.com/spreadsheets/d/{id}?usp=sharing "
        ))
        .unwrap(),
        id
    );
    assert!(table::spreadsheet_id("").is_err());
    assert!(table::spreadsheet_id("../other").is_err());
}

#[test]
fn a_header_names_columns_once() {
    let h = header(json!(["SKU", " Qty ", "", "Price"]));
    assert_eq!(h.names(), ["SKU", "Qty", "Price"]);
    assert_eq!(h.column("Qty"), Some(1));
    assert_eq!(h.column("qty"), None);
    assert_eq!(h.column("Price"), Some(3));
    let loose = Header::new(json!(["SKU", "Qty"]).as_array().unwrap(), true).unwrap();
    assert_eq!(loose.column(" qty"), Some(1));

    assert!(Header::new(json!(["SKU", "SKU"]).as_array().unwrap(), false).is_err());
    assert!(Header::new(json!(["SKU", "sku"]).as_array().unwrap(), true).is_err());
    assert!(Header::new(json!(["SKU", "sku"]).as_array().unwrap(), false).is_ok());
    assert!(header(json!([])).is_empty());
    assert!(header(json!(["", " "])).is_empty());
    // A number in the header row is its text.
    assert_eq!(header(json!([2024, "Total"])).names(), ["2024", "Total"]);
}

#[test]
fn a_row_is_a_record_even_when_google_trims_it() {
    let h = header(json!(["SKU", "Qty", "", "Price"]));
    assert_eq!(
        h.record(&[json!("A-1")]),
        json!({"SKU": "A-1", "Qty": "", "Price": ""})
    );
    assert_eq!(
        h.record(&[
            json!("A-1"),
            json!(3),
            json!("ignored"),
            json!(9.5),
            json!("past")
        ]),
        json!({"SKU": "A-1", "Qty": 3, "Price": 9.5})
    );
}

#[test]
fn a_record_is_a_row_in_column_order() {
    let h = header(json!(["SKU", "Qty", "Price"]));
    assert_eq!(
        h.row(&map(json!({"Price": 9.5, "SKU": "A-1"}))).unwrap(),
        [json!("A-1"), json!(""), json!(9.5)]
    );
    assert_eq!(
        h.row(&map(json!({"SKU": null, "Qty": {"n": 1}, "Price": true})))
            .unwrap(),
        [json!(""), json!("{\"n\":1}"), json!(true)]
    );
    assert!(h.row(&map(json!({"Colour": "red"}))).is_err());
}

#[test]
fn missing_columns_are_added_after_the_last_header() {
    let mut h = header(json!(["SKU", "Qty", "", ""]));
    let records = [
        map(json!({"SKU": "A", "Colour": "red"})),
        map(json!({"Size": "M", "Colour": "blue"})),
    ];
    let refs: Vec<&Map<String, Value>> = records.iter().collect();
    let missing = h.missing(&refs);
    assert_eq!(missing, ["Colour", "Size"]);
    assert_eq!(h.extend(&missing), 2);
    assert_eq!(h.names(), ["SKU", "Qty", "Colour", "Size"]);
    assert_eq!(
        h.row(&records[1]).unwrap(),
        [json!(""), json!(""), json!("blue"), json!("M")]
    );

    // An empty header row takes the keys in alphabetical order (a JSON
    // object's order is not kept): `headers` on create-spreadsheet or
    // add-sheet choose another.
    let mut empty = header(json!([]));
    let missing = empty.missing(&refs);
    assert_eq!(empty.extend(&missing), 0);
    assert_eq!(empty.names(), ["Colour", "SKU", "Size"]);
}

#[test]
fn appending_writes_after_the_table_under_its_header() {
    let h = header(json!(["SKU", "Qty", "Price"]));
    let records = [map(json!({"SKU": "A-1", "Qty": 3}))];
    let refs: Vec<&Map<String, Value>> = records.iter().collect();
    let (range, rows) = append_table(&h, "Q1 Sales", 2, &refs).unwrap();
    assert_eq!(range, "'Q1 Sales'!A2:C2");
    assert_eq!(rows, [vec![json!("A-1"), json!(3)]]);

    let request = append_request("abc", &range, rows, "USER_ENTERED").unwrap();
    assert_eq!(request.method(), "POST");
    assert_eq!(request.selected_endpoint(), Some("sheets"));
    assert_eq!(
        request.path(),
        "/v4/spreadsheets/abc/values/%27Q1%20Sales%27%21A2%3AC2:append"
    );
    assert!(
        request
            .query_pairs()
            .contains(&("valueInputOption".into(), "USER_ENTERED".into()))
    );
    assert!(
        request
            .query_pairs()
            .contains(&("insertDataOption".into(), "INSERT_ROWS".into()))
    );
    assert_eq!(request.body_json().unwrap()["values"], json!([["A-1", 3]]));
    // An append that timed out may have added the rows: it is not sent again.
    assert!(!request.resendable());
}

#[test]
fn updating_a_row_writes_only_its_given_cells() {
    let h = header(json!(["SKU", "Qty", "Status"]));
    let cells = row_cells(
        &h,
        "Orders",
        7,
        &map(json!({"Status": "Shipped", "Qty": 0})),
    )
    .unwrap();
    let mut ranges: Vec<&str> = cells.iter().map(|(r, _)| r.as_str()).collect();
    ranges.sort();
    assert_eq!(ranges, ["'Orders'!B7", "'Orders'!C7"]);
    let request = cells_request("abc", cells, "RAW").unwrap();
    assert_eq!(request.path(), "/v4/spreadsheets/abc/values:batchUpdate");
    assert_eq!(request.body_json().unwrap()["valueInputOption"], "RAW");
    // Setting the same cells again gives the same sheet.
    assert!(request.resendable());
}

#[test]
fn reading_rows_numbers_them_and_says_where_to_continue() {
    let input: ReadRowsInput = serde_json::from_value(json!({
        "spreadsheet_id": "https://docs.google.com/spreadsheets/d/abc/edit",
        "sheet": "Orders",
        "limit": 3,
    }))
    .unwrap();
    let (request, start, limit) = input.request().unwrap();
    assert_eq!((start, limit), (2, 3));
    assert_eq!(request.path(), "/v4/spreadsheets/abc/values:batchGet");
    assert_eq!(request.selected_endpoint(), Some("sheets"));
    let ranges: Vec<&str> = request
        .query_pairs()
        .iter()
        .filter(|(k, _)| k == "ranges")
        .map(|(_, v)| v.as_str())
        .collect();
    assert_eq!(ranges, ["'Orders'!1:1", "'Orders'!2:4"]);

    let full = json!({"valueRanges": [
        {"values": [["SKU", "Qty"]]},
        {"values": [["A-1", "3"], [], ["C-3"]]},
    ]});
    let out = input.rows(&full, start, limit).unwrap();
    assert_eq!(out.headers, ["SKU", "Qty"]);
    let numbers: Vec<i64> = out.rows.iter().map(|r| r.row_number).collect();
    assert_eq!(numbers, [2, 4], "the empty row 3 is left out");
    assert_eq!(out.rows[1].values, json!({"SKU": "C-3", "Qty": ""}));
    assert_eq!(out.next_start_row, Some(5));

    let end = json!({"valueRanges": [{"values": [["SKU", "Qty"]]}, {"range": "Orders!A2:B4"}]});
    let out = input.rows(&end, start, limit).unwrap();
    assert!(out.rows.is_empty());
    assert_eq!(out.next_start_row, None);

    let no_header = json!({"valueRanges": [{}, {"values": [["A-1"]]}]});
    assert_eq!(
        input.rows(&no_header, start, limit).unwrap_err().code,
        "GOOGLE_SHEETS_INVALID_INPUT"
    );

    let bad: ReadRowsInput = serde_json::from_value(
        json!({"spreadsheet_id": "abc", "sheet": "S", "header_row": 3, "start_row": 2}),
    )
    .unwrap();
    assert_eq!(
        bad.request().unwrap_err().code,
        "GOOGLE_SHEETS_INVALID_INPUT"
    );
}

#[test]
fn matching_compares_cells_as_shown() {
    assert!(table::matches(&json!("A-1 "), &json!("a-1"), false, false));
    assert!(!table::matches(&json!("A-1"), &json!("a-1"), false, true));
    assert!(table::matches(&json!(42), &json!("42"), false, true));
    assert!(table::matches(
        &json!("Order 42 shipped"),
        &json!("42"),
        true,
        false
    ));
    assert!(!table::matches(&json!(""), &json!("x"), true, false));
}

#[test]
fn rows_are_deleted_last_first_in_runs() {
    assert_eq!(
        table::deletion_runs(&[5, 2, 3, 9, 3, 10]),
        [(9, 2), (5, 1), (2, 2)]
    );
    let requests = delete_rows_requests(77, &[4, 5]).unwrap();
    assert_eq!(
        requests,
        [
            json!({"deleteDimension": {"range": {"sheetId": 77, "dimension": "ROWS", "startIndex": 3, "endIndex": 5}}})
        ]
    );
    assert!(delete_rows_requests(77, &[]).is_err());
    assert!(delete_rows_requests(77, &[0]).is_err());
}

#[test]
fn a_spreadsheet_is_read_without_its_cells_and_tabs_found_by_name() {
    let request = spreadsheet_request("abc");
    assert_eq!(request.path(), "/v4/spreadsheets/abc");
    assert!(
        request
            .query_pairs()
            .iter()
            .any(|(k, v)| k == "fields" && v.contains("sheets.properties"))
    );
    let info = spreadsheet_info(&json!({
        "spreadsheetId": "abc",
        "spreadsheetUrl": "https://docs.google.com/spreadsheets/d/abc/edit",
        "properties": {"title": "Stock", "locale": "pl_PL", "timeZone": "Europe/Warsaw"},
        "sheets": [
            {"properties": {"sheetId": 9, "title": "Archive", "index": 1, "hidden": true,
                            "gridProperties": {"rowCount": 10, "columnCount": 3}}},
            {"properties": {"sheetId": 0, "title": "Orders", "index": 0,
                            "gridProperties": {"rowCount": 1000, "columnCount": 26, "frozenRowCount": 1}}},
        ],
    }));
    assert_eq!(info.title, "Stock");
    assert_eq!(info.sheets[0].title, "Orders");
    assert_eq!(info.sheets[0].frozen_row_count, 1);
    assert!(info.sheets[1].hidden);
    assert_eq!(find_sheet(&info, "orders").unwrap().sheet_id, 0);
    let err = find_sheet(&info, "Nope").unwrap_err();
    assert_eq!(err.code, "GOOGLE_SHEETS_SHEET_NOT_FOUND");
    assert!(err.message.contains("Orders, Archive"), "{}", err.message);
}

#[test]
fn spreadsheets_are_created_and_listed() {
    let create: CreateSpreadsheetInput =
        serde_json::from_value(json!({"title": "Stock", "sheet_titles": ["Orders", "Archive"]}))
            .unwrap();
    let request = create.request().unwrap();
    assert_eq!(request.path(), "/v4/spreadsheets");
    assert_eq!(request.selected_endpoint(), Some("sheets"));
    assert_eq!(
        request.body_json().unwrap()["sheets"][1]["properties"]["title"],
        "Archive"
    );
    assert!(!request.resendable(), "a second spreadsheet would be made");

    let list: ListSpreadsheetsInput =
        serde_json::from_value(json!({"name_contains": "Bob's \\ stock"})).unwrap();
    let request = list.request().unwrap();
    assert_eq!(request.path(), "/drive/v3/files");
    assert_eq!(
        request.selected_endpoint(),
        None,
        "Drive is the connection's base URL"
    );
    let q = &request
        .query_pairs()
        .iter()
        .find(|(k, _)| k == "q")
        .unwrap()
        .1;
    assert_eq!(
        q,
        "mimeType = 'application/vnd.google-apps.spreadsheet' and trashed = false and name contains 'Bob\\'s \\\\ stock'"
    );
    let out = spreadsheet_files(&json!({
        "files": [{"id": "abc", "name": "Stock", "modifiedTime": "2026-12-16T10:00:00Z",
                   "webViewLink": "https://docs.google.com/spreadsheets/d/abc/edit",
                   "owners": [{"emailAddress": "me@example.com"}]}],
        "nextPageToken": "next",
    }));
    assert_eq!(out.spreadsheets[0].spreadsheet_id, "abc");
    assert_eq!(out.spreadsheets[0].owners, ["me@example.com"]);
    assert_eq!(out.next_page_token.as_deref(), Some("next"));
}

fn google_error(status: u16, reason: &str, message: &str) -> runtara_http::HttpResponse {
    let body = json!({"error": {"code": status, "message": message, "status": "X",
        "errors": [{"reason": reason, "message": message}]}});
    response(status, &body.to_string(), &[])
}

#[test]
fn google_errors_map_to_codes_a_workflow_can_act_on() {
    let values = "/v4/spreadsheets/abc/values/%27Nope%27%211%3A1";
    let cases = [
        (
            400,
            "badRequest",
            "Unable to parse range: 'Nope'!1:1",
            "GOOGLE_SHEETS_INVALID_RANGE",
            false,
        ),
        (
            404,
            "notFound",
            "Requested entity was not found.",
            "GOOGLE_SHEETS_NOT_FOUND",
            false,
        ),
        (
            403,
            "forbidden",
            "The caller does not have permission",
            "GOOGLE_SHEETS_FORBIDDEN",
            false,
        ),
        (
            429,
            "rateLimitExceeded",
            "Quota exceeded",
            "GOOGLE_SHEETS_RATE_LIMITED",
            true,
        ),
        (
            403,
            "rateLimitExceeded",
            "Quota exceeded",
            "GOOGLE_SHEETS_RATE_LIMITED",
            true,
        ),
        (
            403,
            "insufficientPermissions",
            "Insufficient scopes",
            "GOOGLE_SHEETS_FORBIDDEN",
            false,
        ),
        (
            503,
            "backendError",
            "Unavailable",
            "GOOGLE_SHEETS_UPSTREAM_ERROR",
            true,
        ),
    ];
    for (status, reason, message, code, transient) in cases {
        let err = kit::Sheets::decode_error(
            &google_error(status, reason, message),
            "GET",
            values,
            "GOOGLE_SHEETS",
            true,
        );
        assert_eq!(err.code, code, "{status} {reason}");
        assert_eq!(err.category == "transient", transient, "{status} {reason}");
        assert!(!err.message.contains(".."), "{}", err.message);
    }
    let err = kit::Sheets::decode_error(
        &google_error(
            403,
            "accessNotConfigured",
            "Google Drive API has not been used in project 1",
        ),
        "GET",
        "/drive/v3/files",
        "GOOGLE_SHEETS",
        true,
    );
    assert_eq!(err.code, "GOOGLE_SHEETS_API_DISABLED");
    assert!(
        err.message.contains("Enable the Google Drive API"),
        "{}",
        err.message
    );
    let err = kit::Sheets::decode_error(
        &google_error(
            403,
            "accessNotConfigured",
            "Google Sheets API has not been used",
        ),
        "GET",
        values,
        "GOOGLE_SHEETS",
        true,
    );
    assert!(
        err.message.contains("Enable the Google Sheets API"),
        "{}",
        err.message
    );
}

#[test]
fn only_what_gives_the_same_result_twice_is_sent_again() {
    for (method, path, again) in [
        ("GET", "/v4/spreadsheets/abc/values:batchGet", true),
        ("PUT", "/v4/spreadsheets/abc/values/%27S%27%21A1", true),
        (
            "POST",
            "/v4/spreadsheets/abc/values/%27S%27%21A1:clear",
            true,
        ),
        ("POST", "/v4/spreadsheets/abc/values:batchClear", true),
        ("POST", "/v4/spreadsheets/abc/values:batchUpdate", true),
        (
            "POST",
            "/v4/spreadsheets/abc/values/%27S%27%21A1:append",
            false,
        ),
        ("POST", "/v4/spreadsheets/abc:batchUpdate", false),
        ("POST", "/v4/spreadsheets", false),
    ] {
        assert_eq!(kit::is_repeatable(method, path), again, "{method} {path}");
    }
    let err = kit::network_error(
        "POST",
        "/v4/spreadsheets/abc/values/x:append",
        "GOOGLE_SHEETS",
        "timed out",
    );
    assert_eq!(err.code, "GOOGLE_SHEETS_OUTCOME_UNKNOWN");
}

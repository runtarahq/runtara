// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Hand-written Google Sheets capabilities registered via
//! `custom_capabilities` in `connector.yaml`.
//!
//! A sheet as rows of records, keyed by its header row: `read-rows`,
//! `find-rows`, `append-rows`, `update-row`, `upsert-row`, `delete-rows`.
//! Spreadsheets and their tabs: `get-spreadsheet`, `create-spreadsheet`,
//! `add-sheet`, `rename-sheet`, `delete-sheet`, and `list-spreadsheets`
//! through Drive. Every row number is the sheet's own, 1 being the first row.
#![allow(clippy::result_large_err)]

use runtara_agent_macro::{CapabilityInput, CapabilityOutput, capability};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::kit::{self, AgentError, PREFIX, RawConnection};
use crate::table::{self, Header};

/// Rows read in one request while searching.
const SCAN_WINDOW: i64 = 2_000;
const DEFAULT_READ_LIMIT: i64 = 1_000;
const MAX_READ_LIMIT: i64 = 10_000;
const DEFAULT_SCAN_ROWS: i64 = 10_000;
const MAX_SCAN_ROWS: i64 = 100_000;

fn invalid(message: impl Into<String>) -> AgentError {
    AgentError::permanent(format!("{PREFIX}_INVALID_INPUT"), message.into())
}

fn spreadsheet_id(given: &str) -> Result<String, AgentError> {
    table::spreadsheet_id(given).map_err(invalid)
}

fn sheet_name(given: &str) -> Result<&str, AgentError> {
    let name = given.trim();
    if name.is_empty() {
        return Err(invalid(
            "`sheet` is empty: give the name of a tab (`Sheet1`)",
        ));
    }
    Ok(name)
}

fn value_render(given: &Option<String>) -> Result<&'static str, AgentError> {
    match given.as_deref().map(str::trim).unwrap_or("FORMATTED_VALUE") {
        "FORMATTED_VALUE" | "" => Ok("FORMATTED_VALUE"),
        "UNFORMATTED_VALUE" => Ok("UNFORMATTED_VALUE"),
        "FORMULA" => Ok("FORMULA"),
        other => Err(invalid(format!(
            "`value_render` is FORMATTED_VALUE, UNFORMATTED_VALUE or FORMULA, not `{other}`"
        ))),
    }
}

fn value_input(given: &Option<String>) -> Result<&'static str, AgentError> {
    match given.as_deref().map(str::trim).unwrap_or("USER_ENTERED") {
        "USER_ENTERED" | "" => Ok("USER_ENTERED"),
        "RAW" => Ok("RAW"),
        other => Err(invalid(format!(
            "`value_input` is USER_ENTERED or RAW, not `{other}`"
        ))),
    }
}

fn header_row(given: Option<i64>) -> Result<i64, AgentError> {
    match given.unwrap_or(1) {
        row if row >= 1 => Ok(row),
        row => Err(invalid(format!(
            "`header_row` {row} is no row number (1 or more)"
        ))),
    }
}

fn values_path(id: &str, range: &str) -> String {
    format!(
        "/v4/spreadsheets/{}/values/{}",
        kit::encode_path(id),
        kit::encode_path(range)
    )
}

// ============================================================================
// Requests (built without sending, so tests can read them)
// ============================================================================

/// Reading `ranges` of a spreadsheet in one request.
pub fn batch_get_request(id: &str, ranges: &[String], render: &str) -> kit::Request {
    kit::sheets(
        "GET",
        format!("/v4/spreadsheets/{}/values:batchGet", kit::encode_path(id)),
    )
    .query_each("ranges", ranges)
    .query("majorDimension", "ROWS")
    .query("valueRenderOption", render)
}

/// Reading one range.
pub fn get_request(id: &str, range: &str, render: &str) -> kit::Request {
    kit::sheets("GET", values_path(id, range))
        .query("majorDimension", "ROWS")
        .query("valueRenderOption", render)
}

/// Writing `rows` at `range`, as text as written (header cells).
pub fn put_request(
    id: &str,
    range: &str,
    rows: Vec<Vec<Value>>,
) -> Result<kit::Request, AgentError> {
    kit::sheets("PUT", values_path(id, range))
        .query("valueInputOption", "RAW")
        .json(
            &json!({"range": range, "majorDimension": "ROWS", "values": rows}),
            PREFIX,
        )
}

/// Appending `rows` to the table whose header is at `range`.
pub fn append_request(
    id: &str,
    range: &str,
    rows: Vec<Vec<Value>>,
    input: &str,
) -> Result<kit::Request, AgentError> {
    kit::sheets("POST", format!("{}:append", values_path(id, range)))
        .query("valueInputOption", input)
        .query("insertDataOption", "INSERT_ROWS")
        .json(
            &json!({"range": range, "majorDimension": "ROWS", "values": rows}),
            PREFIX,
        )
}

/// Writing single cells: `(range, value)`.
pub fn cells_request(
    id: &str,
    cells: Vec<(String, Value)>,
    input: &str,
) -> Result<kit::Request, AgentError> {
    let data: Vec<Value> = cells
        .into_iter()
        .map(
            |(range, value)| json!({"range": range, "majorDimension": "ROWS", "values": [[value]]}),
        )
        .collect();
    kit::sheets(
        "POST",
        format!(
            "/v4/spreadsheets/{}/values:batchUpdate",
            kit::encode_path(id)
        ),
    )
    .json(&json!({"valueInputOption": input, "data": data}), PREFIX)
}

/// A structural change: `requests` as Google's batchUpdate takes them.
pub fn structure_request(id: &str, requests: Vec<Value>) -> Result<kit::Request, AgentError> {
    kit::sheets(
        "POST",
        format!("/v4/spreadsheets/{}:batchUpdate", kit::encode_path(id)),
    )
    .json(&json!({"requests": requests}), PREFIX)
}

const SPREADSHEET_FIELDS: &str = "spreadsheetId,spreadsheetUrl,properties(title,locale,timeZone),sheets.properties(sheetId,title,index,hidden,gridProperties(rowCount,columnCount,frozenRowCount))";

/// A spreadsheet's title and tabs, without its cells.
pub fn spreadsheet_request(id: &str) -> kit::Request {
    kit::sheets("GET", format!("/v4/spreadsheets/{}", kit::encode_path(id)))
        .query("fields", SPREADSHEET_FIELDS)
}

// ============================================================================
// Outputs shared by several capabilities
// ============================================================================

/// A tab of a spreadsheet.
#[derive(Debug, Clone, Default, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Sheet")]
pub struct SheetInfo {
    #[field(
        display_name = "Sheet ID",
        description = "The tab's ID (`gid` in its address)."
    )]
    pub sheet_id: i64,
    #[field(display_name = "Title", description = "The tab's name.")]
    pub title: String,
    #[field(
        display_name = "Index",
        description = "The tab's position, 0 being the first."
    )]
    pub index: i64,
    #[field(display_name = "Hidden", description = "Whether the tab is hidden.")]
    pub hidden: bool,
    #[field(display_name = "Row Count", description = "The rows the tab has.")]
    pub row_count: i64,
    #[field(
        display_name = "Column Count",
        description = "The columns the tab has."
    )]
    pub column_count: i64,
    #[field(
        display_name = "Frozen Rows",
        description = "The rows frozen at its top."
    )]
    pub frozen_row_count: i64,
}

/// A spreadsheet's title and tabs.
#[derive(Debug, Clone, Default, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Spreadsheet")]
pub struct SpreadsheetInfo {
    #[field(display_name = "Spreadsheet ID", description = "The spreadsheet's ID.")]
    pub spreadsheet_id: String,
    #[field(display_name = "Title", description = "The spreadsheet's title.")]
    pub title: String,
    #[field(display_name = "URL", description = "The spreadsheet's address.")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[field(
        display_name = "Locale",
        description = "Its locale (`en_US`), which formats dates and numbers."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    #[field(
        display_name = "Time Zone",
        description = "Its time zone (`Europe/Warsaw`)."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
    #[field(display_name = "Sheets", description = "Its tabs, in order.")]
    pub sheets: Vec<SheetInfo>,
}

fn int(value: &Value, pointer: &str) -> i64 {
    value
        .pointer(pointer)
        .and_then(Value::as_i64)
        .unwrap_or_default()
}

fn text(value: &Value, pointer: &str) -> Option<String> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// A tab as Google's `SheetProperties` give it.
pub fn sheet_info(properties: &Value) -> SheetInfo {
    SheetInfo {
        sheet_id: int(properties, "/sheetId"),
        title: text(properties, "/title").unwrap_or_default(),
        index: int(properties, "/index"),
        hidden: properties
            .get("hidden")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        row_count: int(properties, "/gridProperties/rowCount"),
        column_count: int(properties, "/gridProperties/columnCount"),
        frozen_row_count: int(properties, "/gridProperties/frozenRowCount"),
    }
}

/// A spreadsheet as Google gives it.
pub fn spreadsheet_info(spreadsheet: &Value) -> SpreadsheetInfo {
    let mut sheets: Vec<SheetInfo> = spreadsheet
        .get("sheets")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|sheet| sheet.get("properties"))
        .map(sheet_info)
        .collect();
    sheets.sort_by_key(|sheet| sheet.index);
    SpreadsheetInfo {
        spreadsheet_id: text(spreadsheet, "/spreadsheetId").unwrap_or_default(),
        title: text(spreadsheet, "/properties/title").unwrap_or_default(),
        url: text(spreadsheet, "/spreadsheetUrl"),
        locale: text(spreadsheet, "/properties/locale"),
        time_zone: text(spreadsheet, "/properties/timeZone"),
        sheets,
    }
}

/// The tab named `name` (its case aside), or which there are.
pub fn find_sheet<'a>(
    spreadsheet: &'a SpreadsheetInfo,
    name: &str,
) -> Result<&'a SheetInfo, AgentError> {
    spreadsheet
        .sheets
        .iter()
        .find(|sheet| sheet.title == name)
        .or_else(|| {
            spreadsheet
                .sheets
                .iter()
                .find(|sheet| sheet.title.to_lowercase() == name.to_lowercase())
        })
        .ok_or_else(|| {
            let names: Vec<&str> = spreadsheet
                .sheets
                .iter()
                .map(|s| s.title.as_str())
                .collect();
            AgentError::permanent(
                format!("{PREFIX}_SHEET_NOT_FOUND"),
                format!(
                    "The spreadsheet has no sheet `{name}`; its sheets are: {}",
                    names.join(", ")
                ),
            )
        })
}

async fn spreadsheet(connection: &RawConnection, id: &str) -> Result<SpreadsheetInfo, AgentError> {
    let value: Value = spreadsheet_request(id).send(connection, PREFIX).await?;
    Ok(spreadsheet_info(&value))
}

/// A row of a sheet, as a record.
#[derive(Debug, Clone, Default, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Row")]
pub struct SheetRow {
    #[field(
        display_name = "Row Number",
        description = "The row's number in the sheet, as `update-row` and `delete-rows` take it."
    )]
    pub row_number: i64,
    #[field(
        display_name = "Values",
        description = "The row's cells, keyed by the header row's names."
    )]
    pub values: Value,
}

fn ranges_rows(response: &Value) -> Vec<Vec<Vec<Value>>> {
    response
        .get("valueRanges")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(range_rows)
        .collect()
}

/// The rows of a ValueRange (none, when Google left `values` out).
fn range_rows(range: &Value) -> Vec<Vec<Value>> {
    range
        .get("values")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|row| row.as_array().cloned().unwrap_or_default())
        .collect()
}

fn is_empty_row(row: &[Value]) -> bool {
    row.iter()
        .all(|cell| table::cell_text(cell).trim().is_empty())
}

fn header_of(rows: &[Vec<Value>], ignore_case: bool) -> Result<Header, AgentError> {
    Header::new(
        rows.first().map(Vec::as_slice).unwrap_or_default(),
        ignore_case,
    )
    .map_err(invalid)
}

fn no_header(sheet: &str, row: i64) -> AgentError {
    invalid(format!(
        "Row {row} of `{sheet}` is empty: it has no header naming the columns (set `header_row` to the row that has)"
    ))
}

// ============================================================================
// read-rows
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Read Rows")]
pub struct ReadRowsInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,
    #[field(
        display_name = "Spreadsheet ID",
        description = "The spreadsheet's ID, or its address (`https://docs.google.com/spreadsheets/d/…`)."
    )]
    pub spreadsheet_id: String,
    #[field(
        display_name = "Sheet",
        description = "The tab's name.",
        example = "Sheet1"
    )]
    pub sheet: String,
    #[field(
        display_name = "Header Row",
        description = "The row whose cells name the columns.",
        default = "1"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_row: Option<i64>,
    #[field(
        display_name = "Start Row",
        description = "The first row to read (the row after the header when left out); a previous read's `next_start_row` continues it."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_row: Option<i64>,
    #[field(
        display_name = "Limit",
        description = "The most rows to read, up to 10000.",
        default = "1000"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<i64>,
    #[field(
        display_name = "Value Render",
        description = "How cells are read: FORMATTED_VALUE (as shown, the default), UNFORMATTED_VALUE (numbers as numbers) or FORMULA.",
        default = r#""FORMATTED_VALUE""#
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_render: Option<String>,
    #[field(
        display_name = "Include Empty Rows",
        description = "Whether rows with no value are returned too.",
        default = "false"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_empty_rows: Option<bool>,
    #[field(
        display_name = "Ignore Header Case",
        description = "Whether header names match whatever their case and surrounding spaces.",
        default = "false"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore_case: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Read Rows Output")]
pub struct ReadRowsOutput {
    #[field(
        display_name = "Headers",
        description = "The header row's names, in column order."
    )]
    pub headers: Vec<String>,
    #[field(display_name = "Rows", description = "The rows read, as records.")]
    pub rows: Vec<SheetRow>,
    #[field(
        display_name = "Next Start Row",
        description = "Where to start the next read, when there may be more rows; absent at the sheet's end."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_start_row: Option<i64>,
}

impl ReadRowsInput {
    /// The request reading the header and the rows, and the first row's number.
    pub fn request(&self) -> Result<(kit::Request, i64, i64), AgentError> {
        let id = spreadsheet_id(&self.spreadsheet_id)?;
        let sheet = sheet_name(&self.sheet)?;
        let header = header_row(self.header_row)?;
        let start = self.start_row.unwrap_or(header + 1);
        if start <= header {
            return Err(invalid(format!(
                "`start_row` {start} is not after the header row {header}"
            )));
        }
        let limit = self.limit.unwrap_or(DEFAULT_READ_LIMIT);
        if !(1..=MAX_READ_LIMIT).contains(&limit) {
            return Err(invalid(format!("`limit` is 1 to {MAX_READ_LIMIT}")));
        }
        let ranges = vec![
            table::rows_range(sheet, header, header),
            table::rows_range(sheet, start, start + limit - 1),
        ];
        Ok((
            batch_get_request(&id, &ranges, value_render(&self.value_render)?),
            start,
            limit,
        ))
    }

    /// The rows of the response to [`ReadRowsInput::request`].
    pub fn rows(
        &self,
        response: &Value,
        start: i64,
        limit: i64,
    ) -> Result<ReadRowsOutput, AgentError> {
        let mut ranges = ranges_rows(response).into_iter();
        let header = header_of(
            &ranges.next().unwrap_or_default(),
            self.ignore_case.unwrap_or(false),
        )?;
        if header.is_empty() {
            return Err(no_header(&self.sheet, header_row(self.header_row)?));
        }
        let data = ranges.next().unwrap_or_default();
        let read = data.len() as i64;
        let include_empty = self.include_empty_rows.unwrap_or(false);
        let rows = data
            .iter()
            .enumerate()
            .filter(|(_, row)| include_empty || !is_empty_row(row))
            .map(|(index, row)| SheetRow {
                row_number: start + index as i64,
                values: header.record(row),
            })
            .collect();
        Ok(ReadRowsOutput {
            headers: header.names(),
            rows,
            // Google leaves out the empty rows after the last value.
            next_start_row: (read == limit).then_some(start + limit),
        })
    }
}

#[capability(
    module = "google-sheets",
    display_name = "Read Rows",
    summary = "Read the rows of a Google Sheet, labeled by its header row.",
    description = "Read a sheet's rows as records keyed by its header row, with each row's number; `next_start_row` continues a long sheet.",
    side_effects = false,
    rate_limited = true
)]
pub async fn read_rows(input: ReadRowsInput) -> Result<ReadRowsOutput, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    let (request, start, limit) = input.request()?;
    let response: Value = request.send(connection, PREFIX).await?;
    input.rows(&response, start, limit)
}

// ============================================================================
// Searching: find-rows, and upsert-row's lookup
// ============================================================================

/// What a search found.
struct Scan {
    header: Header,
    found: Vec<(i64, Vec<Value>)>,
    scanned_to: i64,
    complete: bool,
}

#[allow(clippy::too_many_arguments)]
async fn scan(
    connection: &RawConnection,
    id: &str,
    sheet: &str,
    header_row: i64,
    start: i64,
    max_rows: i64,
    ignore_case: bool,
    max_results: usize,
    wanted: impl Fn(&Header, &[Value]) -> Result<bool, AgentError>,
) -> Result<Scan, AgentError> {
    let end = start + max_rows - 1;
    let mut window_start = start;
    let mut header: Option<Header> = None;
    let mut found = Vec::new();
    loop {
        let window_end = (window_start + SCAN_WINDOW - 1).min(end);
        let data_range = table::rows_range(sheet, window_start, window_end);
        let rows = match &header {
            None => {
                let ranges = vec![table::rows_range(sheet, header_row, header_row), data_range];
                let response: Value = batch_get_request(id, &ranges, "FORMATTED_VALUE")
                    .send(connection, PREFIX)
                    .await?;
                let mut ranges = ranges_rows(&response).into_iter();
                let read = header_of(&ranges.next().unwrap_or_default(), ignore_case)?;
                if read.is_empty() {
                    return Err(no_header(sheet, header_row));
                }
                header = Some(read);
                ranges.next().unwrap_or_default()
            }
            Some(_) => {
                let response: Value = get_request(id, &data_range, "FORMATTED_VALUE")
                    .send(connection, PREFIX)
                    .await?;
                range_rows(&response)
            }
        };
        let header_ref = header.as_ref().expect("read with the first window");
        let read = rows.len() as i64;
        for (index, row) in rows.into_iter().enumerate() {
            if wanted(header_ref, &row)? {
                found.push((window_start + index as i64, row));
                if found.len() >= max_results {
                    return Ok(Scan {
                        header: header.expect("read"),
                        found,
                        scanned_to: window_start + index as i64,
                        complete: false,
                    });
                }
            }
        }
        let window = window_end - window_start + 1;
        if read < window || window_end >= end {
            return Ok(Scan {
                header: header.expect("read"),
                found,
                scanned_to: window_start + read.max(1) - 1,
                complete: read < window,
            });
        }
        window_start = window_end + 1;
    }
}

fn column_of(header: &Header, column: &str) -> Result<usize, AgentError> {
    header.column(column).ok_or_else(|| {
        invalid(format!(
            "The header row has no column `{column}`; it has: {}",
            header.names().join(", ")
        ))
    })
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Find Rows")]
pub struct FindRowsInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,
    #[field(
        display_name = "Spreadsheet ID",
        description = "The spreadsheet's ID, or its address."
    )]
    pub spreadsheet_id: String,
    #[field(
        display_name = "Sheet",
        description = "The tab's name.",
        example = "Sheet1"
    )]
    pub sheet: String,
    #[field(
        display_name = "Column",
        description = "The header of the column to look in.",
        example = "SKU"
    )]
    pub column: String,
    #[field(
        display_name = "Value",
        description = "What the cell holds (compared as shown in the sheet)."
    )]
    pub value: Value,
    #[field(
        display_name = "Contains",
        description = "Whether the cell need only contain the value, not equal it.",
        default = "false"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contains: Option<bool>,
    #[field(
        display_name = "Case Sensitive",
        description = "Whether upper and lower case differ.",
        default = "false"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case_sensitive: Option<bool>,
    #[field(
        display_name = "Header Row",
        description = "The row whose cells name the columns.",
        default = "1"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_row: Option<i64>,
    #[field(
        display_name = "Max Results",
        description = "The most rows to return.",
        default = "100"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_results: Option<i64>,
    #[field(
        display_name = "Max Rows",
        description = "The most rows to look through, up to 100000.",
        default = "10000"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rows: Option<i64>,
    #[field(
        display_name = "Ignore Header Case",
        description = "Whether header names match whatever their case and surrounding spaces.",
        default = "false"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore_case: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Find Rows Output")]
pub struct FindRowsOutput {
    #[field(display_name = "Rows", description = "The rows found, as records.")]
    pub rows: Vec<SheetRow>,
    #[field(
        display_name = "Complete",
        description = "Whether the whole sheet was looked through (false when `max_rows` or `max_results` stopped the search)."
    )]
    pub complete: bool,
    #[field(
        display_name = "Scanned To Row",
        description = "The last row looked at."
    )]
    pub scanned_to_row: i64,
}

fn scan_limit(given: Option<i64>) -> Result<i64, AgentError> {
    match given.unwrap_or(DEFAULT_SCAN_ROWS) {
        rows if (1..=MAX_SCAN_ROWS).contains(&rows) => Ok(rows),
        _ => Err(invalid(format!("`max_rows` is 1 to {MAX_SCAN_ROWS}"))),
    }
}

#[capability(
    module = "google-sheets",
    display_name = "Find Rows",
    description = "Find the rows whose cell in a column equals (or contains) a value, as records with their row numbers.",
    side_effects = false,
    rate_limited = true
)]
pub async fn find_rows(input: FindRowsInput) -> Result<FindRowsOutput, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    let id = spreadsheet_id(&input.spreadsheet_id)?;
    let sheet = sheet_name(&input.sheet)?;
    let header = header_row(input.header_row)?;
    let max_results = match input.max_results.unwrap_or(100) {
        n if n >= 1 => n as usize,
        _ => return Err(invalid("`max_results` is 1 or more")),
    };
    let (contains, case_sensitive) = (
        input.contains.unwrap_or(false),
        input.case_sensitive.unwrap_or(false),
    );
    let scanned = scan(
        connection,
        &id,
        sheet,
        header,
        header + 1,
        scan_limit(input.max_rows)?,
        input.ignore_case.unwrap_or(false),
        max_results,
        |header, row| {
            let column = column_of(header, &input.column)?;
            let cell = row.get(column).cloned().unwrap_or(Value::Null);
            Ok(table::matches(
                &cell,
                &input.value,
                contains,
                case_sensitive,
            ))
        },
    )
    .await?;
    Ok(FindRowsOutput {
        rows: scanned
            .found
            .iter()
            .map(|(row_number, row)| SheetRow {
                row_number: *row_number,
                values: scanned.header.record(row),
            })
            .collect(),
        complete: scanned.complete,
        scanned_to_row: scanned.scanned_to,
    })
}

// ============================================================================
// Writing records: append-rows, update-row, upsert-row
// ============================================================================

/// New columns for `missing` keys after the header's last, written to the
/// header row; or the error naming them.
async fn add_columns(
    connection: &RawConnection,
    id: &str,
    sheet: &str,
    header_row: i64,
    header: &mut Header,
    missing: Vec<String>,
    allowed: bool,
) -> Result<Vec<String>, AgentError> {
    if missing.is_empty() {
        return Ok(missing);
    }
    if !allowed {
        return Err(invalid(if header.is_empty() {
            format!(
                "Row {header_row} of `{sheet}` is empty: it has no header naming the columns. Set `add_missing_columns` to write one from the rows' keys"
            )
        } else {
            format!(
                "The header row has no column {}; it has: {}. Set `add_missing_columns` to add them",
                missing
                    .iter()
                    .map(|m| format!("`{m}`"))
                    .collect::<Vec<_>>()
                    .join(", "),
                header.names().join(", ")
            )
        }));
    }
    let first = header.extend(&missing);
    let last = first + missing.len() - 1;
    let range = table::range(
        sheet,
        &format!(
            "{}{header_row}:{}{header_row}",
            table::column_letters(first),
            table::column_letters(last)
        ),
    );
    let names: Vec<Value> = missing.iter().cloned().map(Value::String).collect();
    let _: Value = put_request(id, &range, vec![names])?
        .send(connection, PREFIX)
        .await?;
    Ok(missing)
}

async fn read_header(
    connection: &RawConnection,
    id: &str,
    sheet: &str,
    header_row: i64,
    ignore_case: bool,
) -> Result<Header, AgentError> {
    let response: Value = get_request(
        id,
        &table::rows_range(sheet, header_row, header_row),
        "FORMATTED_VALUE",
    )
    .send(connection, PREFIX)
    .await?;
    header_of(&range_rows(&response), ignore_case)
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Append Rows")]
pub struct AppendRowsInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,
    #[field(
        display_name = "Spreadsheet ID",
        description = "The spreadsheet's ID, or its address."
    )]
    pub spreadsheet_id: String,
    #[field(
        display_name = "Sheet",
        description = "The tab's name.",
        example = "Sheet1"
    )]
    pub sheet: String,
    #[field(
        display_name = "Rows",
        description = "The rows to add, each an object of header names and values (`{\"SKU\": \"A-1\", \"Qty\": 3}`). A column a row leaves out stays empty.",
        example = r#"[{"SKU": "A-1", "Qty": 3}]"#
    )]
    pub rows: Vec<Value>,
    #[field(
        display_name = "Header Row",
        description = "The row whose cells name the columns.",
        default = "1"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_row: Option<i64>,
    #[field(
        display_name = "Add Missing Columns",
        description = "Whether a key the header row does not name becomes a new column, added in alphabetical order (and an empty header row is written from the keys); otherwise such a key is an error. To choose the columns' order, write the header first (`headers` on create-spreadsheet or add-sheet).",
        default = "false"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub add_missing_columns: Option<bool>,
    #[field(
        display_name = "Value Input",
        description = "USER_ENTERED (the default) reads values as if typed: numbers, dates and `=formulas`. RAW keeps them as text exactly as given (`00123`).",
        default = r#""USER_ENTERED""#
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_input: Option<String>,
    #[field(
        display_name = "Ignore Header Case",
        description = "Whether keys match header names whatever their case and surrounding spaces.",
        default = "false"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore_case: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Append Rows Output")]
pub struct AppendRowsOutput {
    #[field(
        display_name = "Updated Range",
        description = "The cells written, in A1 notation."
    )]
    pub updated_range: String,
    #[field(
        display_name = "First Row",
        description = "The number of the first row added."
    )]
    pub first_row: i64,
    #[field(
        display_name = "Last Row",
        description = "The number of the last row added."
    )]
    pub last_row: i64,
    #[field(
        display_name = "Rows Appended",
        description = "How many rows were added."
    )]
    pub rows_appended: i64,
    #[field(
        display_name = "Added Columns",
        description = "The columns added to the header row."
    )]
    pub added_columns: Vec<String>,
}

/// The rows' cells under `header`, and the range of the table to append to.
pub fn append_table(
    header: &Header,
    sheet: &str,
    header_row: i64,
    records: &[&Map<String, Value>],
) -> Result<(String, Vec<Vec<Value>>), AgentError> {
    let rows = records
        .iter()
        .map(|record| header.row(record).map_err(invalid))
        .collect::<Result<Vec<_>, _>>()?;
    let width = header.columns.len().max(1);
    let range = table::range(
        sheet,
        &format!(
            "A{header_row}:{}{header_row}",
            table::column_letters(width - 1)
        ),
    );
    Ok((range, rows))
}

fn appended(response: &Value, added_columns: Vec<String>) -> AppendRowsOutput {
    let updated_range = text(response, "/updates/updatedRange").unwrap_or_default();
    let (first_row, last_row) = table::row_span(&updated_range).unwrap_or_default();
    AppendRowsOutput {
        rows_appended: int(response, "/updates/updatedRows"),
        updated_range,
        first_row,
        last_row,
        added_columns,
    }
}

#[capability(
    module = "google-sheets",
    display_name = "Append Rows",
    summary = "Add rows to the end of a Google Sheet, filled in by column name.",
    description = "Add rows after a sheet's table, each an object keyed by the header row's names; returns the rows' numbers. Not sent again after a timeout, so rows are never added twice.",
    side_effects = true,
    rate_limited = true
)]
pub async fn append_rows(input: AppendRowsInput) -> Result<AppendRowsOutput, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    let id = spreadsheet_id(&input.spreadsheet_id)?;
    let sheet = sheet_name(&input.sheet)?;
    let header_row = header_row(input.header_row)?;
    let input_option = value_input(&input.value_input)?;
    if input.rows.is_empty() {
        return Err(invalid("`rows` is empty"));
    }
    let records = table::objects(&input.rows).map_err(invalid)?;
    let mut header = read_header(
        connection,
        &id,
        sheet,
        header_row,
        input.ignore_case.unwrap_or(false),
    )
    .await?;
    let missing = header.missing(&records);
    let added = add_columns(
        connection,
        &id,
        sheet,
        header_row,
        &mut header,
        missing,
        input.add_missing_columns.unwrap_or(false),
    )
    .await?;
    let (range, rows) = append_table(&header, sheet, header_row, &records)?;
    let response: Value = append_request(&id, &range, rows, input_option)?
        .send(connection, PREFIX)
        .await?;
    Ok(appended(&response, added))
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Update Row")]
pub struct UpdateRowInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,
    #[field(
        display_name = "Spreadsheet ID",
        description = "The spreadsheet's ID, or its address."
    )]
    pub spreadsheet_id: String,
    #[field(
        display_name = "Sheet",
        description = "The tab's name.",
        example = "Sheet1"
    )]
    pub sheet: String,
    #[field(
        display_name = "Row Number",
        description = "The row to change (from `read-rows` or `find-rows`)."
    )]
    pub row_number: i64,
    #[field(
        display_name = "Values",
        description = "The cells to set, an object of header names and values; other cells keep theirs.",
        example = r#"{"Status": "Shipped"}"#
    )]
    pub values: Value,
    #[field(
        display_name = "Header Row",
        description = "The row whose cells name the columns.",
        default = "1"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_row: Option<i64>,
    #[field(
        display_name = "Add Missing Columns",
        description = "Whether a key the header row does not name becomes a new column; otherwise it is an error.",
        default = "false"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub add_missing_columns: Option<bool>,
    #[field(
        display_name = "Value Input",
        description = "USER_ENTERED (the default) reads values as if typed; RAW keeps them as text exactly as given.",
        default = r#""USER_ENTERED""#
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_input: Option<String>,
    #[field(
        display_name = "Ignore Header Case",
        description = "Whether keys match header names whatever their case and surrounding spaces.",
        default = "false"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore_case: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Update Row Output")]
pub struct UpdateRowOutput {
    #[field(display_name = "Row Number", description = "The row changed.")]
    pub row_number: i64,
    #[field(
        display_name = "Updated Cells",
        description = "How many cells were written."
    )]
    pub updated_cells: i64,
    #[field(
        display_name = "Added Columns",
        description = "The columns added to the header row."
    )]
    pub added_columns: Vec<String>,
}

/// The single-cell writes setting `values` in `row`.
pub fn row_cells(
    header: &Header,
    sheet: &str,
    row: i64,
    values: &Map<String, Value>,
) -> Result<Vec<(String, Value)>, AgentError> {
    values
        .iter()
        .map(|(key, value)| {
            let column = header
                .column(key)
                .ok_or_else(|| invalid(format!("the header row has no column `{key}`")))?;
            Ok((
                table::range(sheet, &format!("{}{row}", table::column_letters(column))),
                table::to_cell(value),
            ))
        })
        .collect()
}

fn object<'a>(value: &'a Value, field: &str) -> Result<&'a Map<String, Value>, AgentError> {
    match value.as_object() {
        Some(map) if !map.is_empty() => Ok(map),
        Some(_) => Err(invalid(format!("`{field}` is empty"))),
        None => Err(invalid(format!(
            "`{field}` is no object of header names and values"
        ))),
    }
}

#[capability(
    module = "google-sheets",
    display_name = "Update Row",
    description = "Set cells of a row by its number, each named by its column's header; the row's other cells keep their values.",
    side_effects = true,
    rate_limited = true
)]
pub async fn update_row(input: UpdateRowInput) -> Result<UpdateRowOutput, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    let id = spreadsheet_id(&input.spreadsheet_id)?;
    let sheet = sheet_name(&input.sheet)?;
    let header_row = header_row(input.header_row)?;
    let input_option = value_input(&input.value_input)?;
    let values = object(&input.values, "values")?;
    if input.row_number <= header_row {
        return Err(invalid(format!(
            "`row_number` {} is not after the header row {header_row}",
            input.row_number
        )));
    }
    let mut header = read_header(
        connection,
        &id,
        sheet,
        header_row,
        input.ignore_case.unwrap_or(false),
    )
    .await?;
    let missing = header.missing(&[values]);
    let added = add_columns(
        connection,
        &id,
        sheet,
        header_row,
        &mut header,
        missing,
        input.add_missing_columns.unwrap_or(false),
    )
    .await?;
    let cells = row_cells(&header, sheet, input.row_number, values)?;
    let response: Value = cells_request(&id, cells, input_option)?
        .send(connection, PREFIX)
        .await?;
    Ok(UpdateRowOutput {
        row_number: input.row_number,
        updated_cells: int(&response, "/totalUpdatedCells"),
        added_columns: added,
    })
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Upsert Row")]
pub struct UpsertRowInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,
    #[field(
        display_name = "Spreadsheet ID",
        description = "The spreadsheet's ID, or its address."
    )]
    pub spreadsheet_id: String,
    #[field(
        display_name = "Sheet",
        description = "The tab's name.",
        example = "Sheet1"
    )]
    pub sheet: String,
    #[field(
        display_name = "Key Column",
        description = "The header of the column that identifies a row (`SKU`, `Order ID`); `values` must have it.",
        example = "SKU"
    )]
    pub key_column: String,
    #[field(
        display_name = "Values",
        description = "The row, an object of header names and values: the first row whose key cell equals the key's value is updated, or the row is appended.",
        example = r#"{"SKU": "A-1", "Qty": 5}"#
    )]
    pub values: Value,
    #[field(
        display_name = "Header Row",
        description = "The row whose cells name the columns.",
        default = "1"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_row: Option<i64>,
    #[field(
        display_name = "Max Rows",
        description = "The most rows to look through for the key, up to 100000.",
        default = "10000"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rows: Option<i64>,
    #[field(
        display_name = "Add Missing Columns",
        description = "Whether a key the header row does not name becomes a new column; otherwise it is an error.",
        default = "false"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub add_missing_columns: Option<bool>,
    #[field(
        display_name = "Value Input",
        description = "USER_ENTERED (the default) reads values as if typed; RAW keeps them as text exactly as given.",
        default = r#""USER_ENTERED""#
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_input: Option<String>,
    #[field(
        display_name = "Ignore Header Case",
        description = "Whether keys match header names whatever their case and surrounding spaces.",
        default = "false"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore_case: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Upsert Row Output")]
pub struct UpsertRowOutput {
    #[field(display_name = "Action", description = "`updated` or `appended`.")]
    pub action: String,
    #[field(display_name = "Row Number", description = "The row updated or added.")]
    pub row_number: i64,
    #[field(
        display_name = "Added Columns",
        description = "The columns added to the header row."
    )]
    pub added_columns: Vec<String>,
}

#[capability(
    module = "google-sheets",
    display_name = "Upsert Row",
    summary = "Update the row whose key column holds the key's value, or append the row when none does.",
    description = "Update the row whose key column holds the key's value, or append the row when none does. Two runs at once can both append: it is no lock.",
    side_effects = true,
    rate_limited = true
)]
pub async fn upsert_row(input: UpsertRowInput) -> Result<UpsertRowOutput, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    let id = spreadsheet_id(&input.spreadsheet_id)?;
    let sheet = sheet_name(&input.sheet)?;
    let header_row = header_row(input.header_row)?;
    let input_option = value_input(&input.value_input)?;
    let values = object(&input.values, "values")?;
    let ignore_case = input.ignore_case.unwrap_or(false);
    let key = values
        .iter()
        .find(|(name, _)| {
            if ignore_case {
                name.trim().to_lowercase() == input.key_column.trim().to_lowercase()
            } else {
                name.trim() == input.key_column.trim()
            }
        })
        .map(|(_, value)| value.clone())
        .ok_or_else(|| {
            invalid(format!(
                "`values` has no `{}`, the key column",
                input.key_column
            ))
        })?;
    let mut scanned = scan(
        connection,
        &id,
        sheet,
        header_row,
        header_row + 1,
        scan_limit(input.max_rows)?,
        ignore_case,
        1,
        |header, row| {
            let column = column_of(header, &input.key_column)?;
            let cell = row.get(column).cloned().unwrap_or(Value::Null);
            Ok(table::matches(&cell, &key, false, true))
        },
    )
    .await?;
    let missing = scanned.header.missing(&[values]);
    let added = add_columns(
        connection,
        &id,
        sheet,
        header_row,
        &mut scanned.header,
        missing,
        input.add_missing_columns.unwrap_or(false),
    )
    .await?;
    match scanned.found.first() {
        Some((row_number, _)) => {
            let cells = row_cells(&scanned.header, sheet, *row_number, values)?;
            let _: Value = cells_request(&id, cells, input_option)?
                .send(connection, PREFIX)
                .await?;
            Ok(UpsertRowOutput {
                action: "updated".into(),
                row_number: *row_number,
                added_columns: added,
            })
        }
        None => {
            let (range, rows) = append_table(&scanned.header, sheet, header_row, &[values])?;
            let response: Value = append_request(&id, &range, rows, input_option)?
                .send(connection, PREFIX)
                .await?;
            let out = appended(&response, added);
            Ok(UpsertRowOutput {
                action: "appended".into(),
                row_number: out.first_row,
                added_columns: out.added_columns,
            })
        }
    }
}

// ============================================================================
// delete-rows
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Delete Rows")]
pub struct DeleteRowsInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,
    #[field(
        display_name = "Spreadsheet ID",
        description = "The spreadsheet's ID, or its address."
    )]
    pub spreadsheet_id: String,
    #[field(
        display_name = "Sheet",
        description = "The tab's name.",
        example = "Sheet1"
    )]
    pub sheet: String,
    #[field(
        display_name = "Row Numbers",
        description = "The rows to delete (from `read-rows` or `find-rows`); the rows below move up."
    )]
    pub row_numbers: Vec<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Delete Rows Output")]
pub struct DeleteRowsOutput {
    #[field(
        display_name = "Rows Deleted",
        description = "How many rows were deleted."
    )]
    pub rows_deleted: i64,
}

/// The batch update deleting `rows` of the sheet `sheet_id`.
pub fn delete_rows_requests(sheet_id: i64, rows: &[i64]) -> Result<Vec<Value>, AgentError> {
    if rows.is_empty() {
        return Err(invalid("`row_numbers` is empty"));
    }
    if let Some(row) = rows.iter().find(|row| **row < 1) {
        return Err(invalid(format!("{row} is no row number (1 or more)")));
    }
    Ok(table::deletion_runs(rows)
        .into_iter()
        .map(|(first, count)| {
            json!({"deleteDimension": {"range": {
                "sheetId": sheet_id,
                "dimension": "ROWS",
                "startIndex": first - 1,
                "endIndex": first - 1 + count,
            }}})
        })
        .collect())
}

#[capability(
    module = "google-sheets",
    display_name = "Delete Rows",
    summary = "Delete rows of a sheet by their numbers; the rows below move up.",
    description = "Delete rows of a sheet by their numbers; the rows below move up. Not sent again after a timeout, since it would delete other rows.",
    side_effects = true,
    rate_limited = true
)]
pub async fn delete_rows(input: DeleteRowsInput) -> Result<DeleteRowsOutput, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    let id = spreadsheet_id(&input.spreadsheet_id)?;
    let sheet = sheet_name(&input.sheet)?;
    let info = spreadsheet(connection, &id).await?;
    let target = find_sheet(&info, sheet)?;
    let requests = delete_rows_requests(target.sheet_id, &input.row_numbers)?;
    let _: Value = structure_request(&id, requests)?
        .send(connection, PREFIX)
        .await?;
    let mut rows = input.row_numbers.clone();
    rows.sort_unstable();
    rows.dedup();
    Ok(DeleteRowsOutput {
        rows_deleted: rows.len() as i64,
    })
}

// ============================================================================
// Spreadsheets and tabs
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Get Spreadsheet")]
pub struct GetSpreadsheetInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,
    #[field(
        display_name = "Spreadsheet ID",
        description = "The spreadsheet's ID, or its address."
    )]
    pub spreadsheet_id: String,
}

#[capability(
    module = "google-sheets",
    display_name = "Get Spreadsheet",
    description = "A spreadsheet's title, address, locale and time zone, and its tabs with their IDs and sizes (no cells).",
    side_effects = false,
    rate_limited = true
)]
pub async fn get_spreadsheet(input: GetSpreadsheetInput) -> Result<SpreadsheetInfo, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    spreadsheet(connection, &spreadsheet_id(&input.spreadsheet_id)?).await
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Create Spreadsheet")]
pub struct CreateSpreadsheetInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,
    #[field(display_name = "Title", description = "The new spreadsheet's title.")]
    pub title: String,
    #[field(
        display_name = "Sheet Titles",
        description = "Its tabs' names (one `Sheet1` when left out)."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheet_titles: Option<Vec<String>>,
    #[field(
        display_name = "Headers",
        description = "A header row for the first tab (`[\"SKU\", \"Qty\"]`), so rows can be appended as records at once."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<Vec<String>>,
}

impl CreateSpreadsheetInput {
    pub fn request(&self) -> Result<kit::Request, AgentError> {
        let title = self.title.trim();
        if title.is_empty() {
            return Err(invalid("`title` is empty"));
        }
        let sheets: Vec<Value> = self
            .sheet_titles
            .iter()
            .flatten()
            .map(|name| json!({"properties": {"title": name.trim()}}))
            .collect();
        let mut body = json!({"properties": {"title": title}});
        if !sheets.is_empty() {
            body["sheets"] = Value::Array(sheets);
        }
        kit::sheets("POST", "/v4/spreadsheets").json(&body, PREFIX)
    }
}

fn header_cells(headers: &[String]) -> Result<Vec<Value>, AgentError> {
    let header = Header::new(
        &headers
            .iter()
            .cloned()
            .map(Value::String)
            .collect::<Vec<_>>(),
        false,
    )
    .map_err(invalid)?;
    if header.columns.iter().any(Option::is_none) {
        return Err(invalid("`headers` has an empty name"));
    }
    Ok(headers
        .iter()
        .map(|h| Value::String(h.trim().to_string()))
        .collect())
}

async fn write_headers(
    connection: &RawConnection,
    id: &str,
    sheet: &str,
    headers: &[String],
) -> Result<(), AgentError> {
    let cells = header_cells(headers)?;
    let range = table::range(
        sheet,
        &format!("A1:{}1", table::column_letters(cells.len() - 1)),
    );
    let _: Value = put_request(id, &range, vec![cells])?
        .send(connection, PREFIX)
        .await?;
    Ok(())
}

#[capability(
    module = "google-sheets",
    display_name = "Create Spreadsheet",
    description = "Create a spreadsheet in the connected account's Drive, with the tabs and the first tab's header row given.",
    side_effects = true,
    rate_limited = true
)]
pub async fn create_spreadsheet(
    input: CreateSpreadsheetInput,
) -> Result<SpreadsheetInfo, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    if let Some(headers) = input.headers.as_deref().filter(|h| !h.is_empty()) {
        header_cells(headers)?;
    }
    let created: Value = input.request()?.send(connection, PREFIX).await?;
    let info = spreadsheet_info(&created);
    if let (Some(headers), Some(first)) = (
        input.headers.as_deref().filter(|h| !h.is_empty()),
        info.sheets.first(),
    ) {
        write_headers(connection, &info.spreadsheet_id, &first.title, headers).await?;
    }
    Ok(info)
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Add Sheet")]
pub struct AddSheetInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,
    #[field(
        display_name = "Spreadsheet ID",
        description = "The spreadsheet's ID, or its address."
    )]
    pub spreadsheet_id: String,
    #[field(display_name = "Title", description = "The new tab's name.")]
    pub title: String,
    #[field(
        display_name = "Index",
        description = "Its position, 0 being the first (last when left out)."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<i64>,
    #[field(display_name = "Headers", description = "A header row to write in it.")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<Vec<String>>,
}

#[capability(
    module = "google-sheets",
    display_name = "Add Sheet",
    description = "Add a tab to a spreadsheet, with a header row if given.",
    side_effects = true,
    rate_limited = true
)]
pub async fn add_sheet(input: AddSheetInput) -> Result<SheetInfo, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    let id = spreadsheet_id(&input.spreadsheet_id)?;
    let title = sheet_name(&input.title)?;
    if let Some(headers) = input.headers.as_deref().filter(|h| !h.is_empty()) {
        header_cells(headers)?;
    }
    let mut properties = json!({"title": title});
    if let Some(index) = input.index {
        properties["index"] = json!(index);
    }
    let response: Value =
        structure_request(&id, vec![json!({"addSheet": {"properties": properties}})])?
            .send(connection, PREFIX)
            .await?;
    let added = sheet_info(
        response
            .pointer("/replies/0/addSheet/properties")
            .unwrap_or(&Value::Null),
    );
    if let Some(headers) = input.headers.as_deref().filter(|h| !h.is_empty()) {
        write_headers(connection, &id, &added.title, headers).await?;
    }
    Ok(added)
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Rename Sheet")]
pub struct RenameSheetInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,
    #[field(
        display_name = "Spreadsheet ID",
        description = "The spreadsheet's ID, or its address."
    )]
    pub spreadsheet_id: String,
    #[field(display_name = "Sheet", description = "The tab's current name.")]
    pub sheet: String,
    #[field(display_name = "New Title", description = "The tab's new name.")]
    pub new_title: String,
}

#[capability(
    module = "google-sheets",
    display_name = "Rename Sheet",
    description = "Rename a tab of a spreadsheet.",
    side_effects = true,
    rate_limited = true
)]
pub async fn rename_sheet(input: RenameSheetInput) -> Result<SheetInfo, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    let id = spreadsheet_id(&input.spreadsheet_id)?;
    let new_title = sheet_name(&input.new_title)?;
    let info = spreadsheet(connection, &id).await?;
    let mut target = find_sheet(&info, sheet_name(&input.sheet)?)?.clone();
    let request = json!({"updateSheetProperties": {
        "properties": {"sheetId": target.sheet_id, "title": new_title},
        "fields": "title",
    }});
    let _: Value = structure_request(&id, vec![request])?
        .send(connection, PREFIX)
        .await?;
    target.title = new_title.to_string();
    Ok(target)
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Delete Sheet")]
pub struct DeleteSheetInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,
    #[field(
        display_name = "Spreadsheet ID",
        description = "The spreadsheet's ID, or its address."
    )]
    pub spreadsheet_id: String,
    #[field(display_name = "Sheet", description = "The tab's name.")]
    pub sheet: String,
}

#[capability(
    module = "google-sheets",
    display_name = "Delete Sheet",
    description = "Delete a tab of a spreadsheet, with its cells. Returns the tab deleted.",
    side_effects = true,
    rate_limited = true
)]
pub async fn delete_sheet(input: DeleteSheetInput) -> Result<SheetInfo, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    let id = spreadsheet_id(&input.spreadsheet_id)?;
    let info = spreadsheet(connection, &id).await?;
    let target = find_sheet(&info, sheet_name(&input.sheet)?)?.clone();
    let _: Value = structure_request(
        &id,
        vec![json!({"deleteSheet": {"sheetId": target.sheet_id}})],
    )?
    .send(connection, PREFIX)
    .await?;
    Ok(target)
}

// ============================================================================
// list-spreadsheets (Drive)
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "List Spreadsheets")]
pub struct ListSpreadsheetsInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,
    #[field(
        display_name = "Name Contains",
        description = "Only spreadsheets whose name contains this."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_contains: Option<String>,
    #[field(
        display_name = "Page Size",
        description = "The most to return, up to 1000.",
        default = "100"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<i64>,
    #[field(
        display_name = "Page Token",
        description = "A previous list's `next_page_token`, to continue it."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_token: Option<String>,
}

/// A spreadsheet in Drive.
#[derive(Debug, Clone, Default, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Spreadsheet File")]
pub struct SpreadsheetFile {
    #[field(display_name = "Spreadsheet ID", description = "The spreadsheet's ID.")]
    pub spreadsheet_id: String,
    #[field(display_name = "Name", description = "Its name.")]
    pub name: String,
    #[field(
        display_name = "Modified Time",
        description = "When it last changed (RFC 3339)."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_time: Option<String>,
    #[field(display_name = "URL", description = "Its address.")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[field(display_name = "Owners", description = "Its owners' email addresses.")]
    pub owners: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "List Spreadsheets Output")]
pub struct ListSpreadsheetsOutput {
    #[field(
        display_name = "Spreadsheets",
        description = "The spreadsheets, most recently changed first."
    )]
    pub spreadsheets: Vec<SpreadsheetFile>,
    #[field(
        display_name = "Next Page Token",
        description = "What `page_token` takes to continue, when there are more."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

impl ListSpreadsheetsInput {
    pub fn request(&self) -> Result<kit::Request, AgentError> {
        let size = self.page_size.unwrap_or(100);
        if !(1..=1000).contains(&size) {
            return Err(invalid("`page_size` is 1 to 1000"));
        }
        let mut q = String::from(
            "mimeType = 'application/vnd.google-apps.spreadsheet' and trashed = false",
        );
        if let Some(name) = self
            .name_contains
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
        {
            let escaped = name.replace('\\', "\\\\").replace('\'', "\\'");
            q.push_str(&format!(" and name contains '{escaped}'"));
        }
        let mut request = kit::drive("GET", "/drive/v3/files")
            .query("q", q.as_str())
            .query("pageSize", &size)
            .query("orderBy", "modifiedTime desc")
            .query("corpora", "allDrives")
            .query("includeItemsFromAllDrives", "true")
            .query("supportsAllDrives", "true")
            .query(
                "fields",
                "nextPageToken,files(id,name,modifiedTime,webViewLink,owners(emailAddress))",
            );
        if let Some(token) = self.page_token.as_deref().filter(|t| !t.is_empty()) {
            request = request.query("pageToken", token);
        }
        Ok(request)
    }
}

/// Drive's list of files, as spreadsheets.
pub fn spreadsheet_files(response: &Value) -> ListSpreadsheetsOutput {
    ListSpreadsheetsOutput {
        spreadsheets: response
            .get("files")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|file| SpreadsheetFile {
                spreadsheet_id: text(file, "/id").unwrap_or_default(),
                name: text(file, "/name").unwrap_or_default(),
                modified_time: text(file, "/modifiedTime"),
                url: text(file, "/webViewLink"),
                owners: file
                    .get("owners")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|owner| text(owner, "/emailAddress"))
                    .collect(),
            })
            .collect(),
        next_page_token: text(response, "/nextPageToken"),
    }
}

#[capability(
    module = "google-sheets",
    display_name = "List Spreadsheets",
    summary = "List the spreadsheets the connected account can open, most recently changed first, optionally by name.",
    description = "List the spreadsheets the connected account can open, most recently changed first, optionally by name. Uses the Google Drive API (scope drive.metadata.readonly or drive).",
    side_effects = false,
    rate_limited = true
)]
pub async fn list_spreadsheets(
    input: ListSpreadsheetsInput,
) -> Result<ListSpreadsheetsOutput, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    let response: Value = input.request()?.send(connection, PREFIX).await?;
    Ok(spreadsheet_files(&response))
}

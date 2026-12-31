// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A sheet as a table: A1 notation, a header row naming the columns, and rows
//! as objects keyed by it. Pure functions, so every rule is tested without a
//! request.

use serde_json::{Map, Value};

/// A spreadsheet's ID, from the ID itself or the address of the spreadsheet
/// (`https://docs.google.com/spreadsheets/d/<id>/edit#gid=0`).
pub fn spreadsheet_id(given: &str) -> Result<String, String> {
    let given = given.trim();
    let id = match given.find("/spreadsheets/d/") {
        Some(at) => given[at + "/spreadsheets/d/".len()..]
            .split(['/', '?', '#'])
            .next()
            .unwrap_or_default(),
        None => given,
    };
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(format!("`{given}` is no spreadsheet ID or address"));
    }
    Ok(id.to_string())
}

/// A sheet's name as A1 notation writes it: in single quotes, a quote doubled.
pub fn quote_sheet(name: &str) -> String {
    format!("'{}'", name.replace('\'', "''"))
}

/// `'Sheet'!a1`.
pub fn range(sheet: &str, a1: &str) -> String {
    format!("{}!{a1}", quote_sheet(sheet))
}

/// The rows `first` to `last` of a sheet, every column.
pub fn rows_range(sheet: &str, first: i64, last: i64) -> String {
    range(sheet, &format!("{first}:{last}"))
}

/// The column of a zero-based index: 0 is A, 25 Z, 26 AA.
pub fn column_letters(index: usize) -> String {
    let mut n = index + 1;
    let mut letters = Vec::new();
    while n > 0 {
        let rem = (n - 1) % 26;
        letters.push(b'A' + rem as u8);
        n = (n - 1) / 26;
    }
    letters.reverse();
    String::from_utf8(letters).expect("ASCII")
}

/// The first and last row of a range as Google reports it
/// (`'Sheet 1'!A5:C6` → 5, 6; `Sheet1!A7` → 7, 7).
pub fn row_span(updated_range: &str) -> Option<(i64, i64)> {
    let cells = updated_range
        .rsplit_once('!')
        .map_or(updated_range, |(_, c)| c);
    let row = |cell: &str| -> Option<i64> {
        let digits: String = cell.chars().filter(char::is_ascii_digit).collect();
        digits.parse().ok()
    };
    let (start, end) = cells.split_once(':').unwrap_or((cells, cells));
    Some((row(start)?, row(end)?))
}

/// A cell's value as text, as a header or a comparison reads it.
pub fn cell_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// A value as a cell takes it: text, a number or a boolean; nothing is an
/// empty cell, and a list or an object is written as its JSON.
pub fn to_cell(value: &Value) -> Value {
    match value {
        Value::Null => Value::String(String::new()),
        Value::String(_) | Value::Number(_) | Value::Bool(_) => value.clone(),
        other => Value::String(other.to_string()),
    }
}

/// The columns a header row names.
#[derive(Debug, Clone, PartialEq)]
pub struct Header {
    /// Each column's name, `None` where its header cell is empty.
    pub columns: Vec<Option<String>>,
    pub ignore_case: bool,
}

fn normalize(name: &str, ignore_case: bool) -> String {
    let name = name.trim();
    if ignore_case {
        name.to_lowercase()
    } else {
        name.to_string()
    }
}

impl Header {
    /// The header of `cells` (the header row as Google gives it); a name in
    /// two columns is refused, since a record could not say which it means.
    pub fn new(cells: &[Value], ignore_case: bool) -> Result<Self, String> {
        let columns: Vec<Option<String>> = cells
            .iter()
            .map(|cell| Some(cell_text(cell).trim().to_string()).filter(|name| !name.is_empty()))
            .collect();
        let mut seen = std::collections::HashSet::new();
        for name in columns.iter().flatten() {
            if !seen.insert(normalize(name, ignore_case)) {
                return Err(format!("the header row names `{name}` twice"));
            }
        }
        Ok(Self {
            columns,
            ignore_case,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.columns.iter().all(Option::is_none)
    }

    /// The names, in column order.
    pub fn names(&self) -> Vec<String> {
        self.columns.iter().flatten().cloned().collect()
    }

    /// The zero-based column of `name`.
    pub fn column(&self, name: &str) -> Option<usize> {
        let wanted = normalize(name, self.ignore_case);
        self.columns.iter().position(|c| {
            c.as_deref()
                .is_some_and(|c| normalize(c, self.ignore_case) == wanted)
        })
    }

    /// A row as an object keyed by the header (empty-headed columns left out,
    /// a cell Google left out, past the row's last value, as empty text).
    pub fn record(&self, row: &[Value]) -> Value {
        let mut record = Map::new();
        for (index, name) in self.columns.iter().enumerate() {
            if let Some(name) = name {
                let value = row
                    .get(index)
                    .cloned()
                    .unwrap_or(Value::String(String::new()));
                record.insert(name.clone(), value);
            }
        }
        Value::Object(record)
    }

    /// The keys of `records` the header does not name, in the order first met
    /// (each record's keys alphabetically: a JSON object keeps no order here).
    pub fn missing(&self, records: &[&Map<String, Value>]) -> Vec<String> {
        let mut missing: Vec<String> = Vec::new();
        for record in records {
            for key in record.keys() {
                let key_normalized = normalize(key, self.ignore_case);
                if self.column(key).is_none()
                    && !missing
                        .iter()
                        .any(|m| normalize(m, self.ignore_case) == key_normalized)
                {
                    missing.push(key.trim().to_string());
                }
            }
        }
        missing
    }

    /// `names` as new columns after the last one with a header.
    /// Returns the zero-based column of the first.
    pub fn extend(&mut self, names: &[String]) -> usize {
        let first = self
            .columns
            .iter()
            .rposition(Option::is_some)
            .map_or(0, |last| last + 1);
        self.columns.truncate(first);
        self.columns.extend(names.iter().cloned().map(Some));
        first
    }

    /// A record as a row of cells, in column order up to the last column it
    /// fills; a key the header does not name is an error.
    pub fn row(&self, record: &Map<String, Value>) -> Result<Vec<Value>, String> {
        let mut cells: Vec<Value> = Vec::new();
        for (key, value) in record {
            let column = self
                .column(key)
                .ok_or_else(|| format!("the header row has no column `{key}`"))?;
            if cells.len() <= column {
                cells.resize(column + 1, Value::String(String::new()));
            }
            cells[column] = to_cell(value);
        }
        Ok(cells)
    }
}

/// Each value of `records` as an object, or which is not.
pub fn objects(records: &[Value]) -> Result<Vec<&Map<String, Value>>, String> {
    records
        .iter()
        .enumerate()
        .map(|(index, record)| {
            record
                .as_object()
                .ok_or_else(|| format!("row {} is no object of column names and values", index + 1))
        })
        .collect()
}

/// Whether a cell matches what is looked for.
pub fn matches(cell: &Value, wanted: &Value, contains: bool, case_sensitive: bool) -> bool {
    let (mut cell, mut wanted) = (cell_text(cell), cell_text(wanted));
    if !case_sensitive {
        cell = cell.to_lowercase();
        wanted = wanted.to_lowercase();
    }
    let (cell, wanted) = (cell.trim(), wanted.trim());
    if contains {
        cell.contains(wanted)
    } else {
        cell == wanted
    }
}

/// Row numbers as the fewest runs of consecutive rows, last first, so each
/// deletion leaves the rows of the next where they were: `(first, count)`.
pub fn deletion_runs(rows: &[i64]) -> Vec<(i64, i64)> {
    let mut sorted: Vec<i64> = rows.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut runs: Vec<(i64, i64)> = Vec::new();
    for row in sorted {
        match runs.last_mut() {
            Some((first, count)) if *first + *count == row => *count += 1,
            _ => runs.push((row, 1)),
        }
    }
    runs.reverse();
    runs
}

//! SQL-boundary values shared by native fixture backends. No HTTP or database.
use runtara_database_contract::*;
use serde_json::Value;

pub fn rows(objects: Vec<Value>) -> RowSet {
    let Some(first) = objects.first().and_then(Value::as_object) else {
        return RowSet::default();
    };
    let columns: Vec<_> = first
        .keys()
        .map(|name| Column {
            name: name.clone(),
            database_type: "JSONB".into(),
            value_type: SqlType::Json,
        })
        .collect();
    let rows = objects
        .iter()
        .map(|row| {
            columns
                .iter()
                .map(|column| SqlValue::Json(row[&column.name].clone()))
                .collect()
        })
        .collect();
    RowSet { columns, rows }
}

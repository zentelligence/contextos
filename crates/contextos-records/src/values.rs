//! How a field of a record is held in its column, and read back.

use rusqlite::Row;
use rusqlite::types::{Value as SqlValue, ValueRef};
use serde_json::{Number, Value};

use crate::ColumnType;

/// A column's name as an SQL identifier. Declared names are validated to letters, digits, underscores, and hyphens,
/// so none can hold a quote.
pub(crate) fn quoted(name: &str) -> String {
    format!("\"{name}\"")
}

/// `ANY` in a strict table keeps a number exactly as it was bound, so `2` and `2.0` stay apart.
pub(crate) const fn sql_type(column_type: ColumnType) -> &'static str {
    match column_type {
        ColumnType::Text | ColumnType::Date | ColumnType::DateTime | ColumnType::List => "TEXT",
        ColumnType::Integer | ColumnType::Boolean => "INTEGER",
        ColumnType::Number => "ANY",
    }
}

/// A checked field as SQLite stores it: a list as its JSON text, a boolean as 0 or 1.
pub(crate) fn sql_value(value: &Value) -> SqlValue {
    match value {
        Value::Null => SqlValue::Null,
        Value::Bool(value) => SqlValue::Integer(i64::from(*value)),
        Value::Number(number) => match (number.as_i64(), number.as_f64()) {
            (Some(whole), _) => SqlValue::Integer(whole),
            (None, Some(fraction)) => SqlValue::Real(fraction),
            (None, None) => SqlValue::Null,
        },
        Value::String(text) => SqlValue::Text(text.clone()),
        Value::Array(_) | Value::Object(_) => SqlValue::Text(value.to_string()),
    }
}

/// A stored field as frontmatter, or `None` when it is unset.
pub(crate) fn json_value(row: &Row<'_>, index: usize, column_type: ColumnType) -> rusqlite::Result<Option<Value>> {
    let stored = row.get_ref(index)?;
    let mismatch = || rusqlite::Error::InvalidColumnType(index, column_type.name().to_owned(), stored.data_type());
    let value = match (column_type, stored) {
        (_, ValueRef::Null) => return Ok(None),
        (ColumnType::Boolean, ValueRef::Integer(value)) => Value::Bool(value != 0),
        (ColumnType::Integer | ColumnType::Number, ValueRef::Integer(value)) => Value::from(value),
        (ColumnType::Number, ValueRef::Real(value)) => Value::Number(Number::from_f64(value).ok_or_else(mismatch)?),
        (ColumnType::List, ValueRef::Text(text)) => serde_json::from_slice(text).map_err(|_| mismatch())?,
        (ColumnType::Text | ColumnType::Date | ColumnType::DateTime, ValueRef::Text(_)) => {
            Value::String(row.get(index)?)
        }
        _ => return Err(mismatch()),
    };
    Ok(Some(value))
}

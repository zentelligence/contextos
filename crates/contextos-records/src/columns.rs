//! The fields a base's records may carry when it keeps them in SQLite, as its template declares in a `columns` map.
//!
//! ```yaml
//! columns:
//!   state: {type: text, required: true}
//!   due: {type: date}
//!   depends_on: {type: list}
//! ```
//!
//! The standard fields every record carries (`id`, `title`, `status`, and so on) are always present and are not
//! declared. A field that is neither standard nor declared is refused, never dropped.

use serde_json::{Map, Value};
use thiserror::Error;
use time::format_description::well_known::Rfc3339;
use time::macros::format_description;
use time::{Date, OffsetDateTime};

/// The most columns one template may declare.
const MAX_COLUMNS: usize = 128;
/// The longest column name.
const MAX_COLUMN_NAME_LEN: usize = 64;

/// The field every record is identified by.
pub(crate) const ID: &str = "id";

/// The fields every record can carry whatever its template declares.
pub(crate) const STANDARD_FIELDS: &[(&str, ColumnType)] = &[
    (ID, ColumnType::Text),
    ("type", ColumnType::Text),
    ("title", ColumnType::Text),
    ("entity", ColumnType::Text),
    ("status", ColumnType::Text),
    ("created", ColumnType::Text),
    ("updated", ColumnType::Text),
    ("tags", ColumnType::List),
    ("aliases", ColumnType::List),
    ("description", ColumnType::Text),
    ("summary", ColumnType::Text),
    ("excerpt", ColumnType::Text),
    ("base", ColumnType::Text),
];

/// The type of value a column holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColumnType {
    Text,
    Integer,
    Number,
    Boolean,
    /// A calendar date, `2026-12-29`.
    Date,
    /// A moment with its offset, `2026-12-29T10:00:00+11:00`.
    DateTime,
    /// A list of strings, such as tags or links.
    List,
}

/// Every column type, under the name a template declares it with.
const COLUMN_TYPES: &[(&str, ColumnType)] = &[
    ("text", ColumnType::Text),
    ("integer", ColumnType::Integer),
    ("number", ColumnType::Number),
    ("boolean", ColumnType::Boolean),
    ("date", ColumnType::Date),
    ("datetime", ColumnType::DateTime),
    ("list", ColumnType::List),
];

impl ColumnType {
    /// Returns the name a template declares this type with.
    #[must_use]
    pub fn name(self) -> &'static str {
        COLUMN_TYPES
            .iter()
            .find(|(_, column_type)| *column_type == self)
            .map_or("text", |(name, _)| name)
    }

    /// Whether `value` is one this type of column stores unchanged. An integer must fit SQLite's signed 64 bits.
    fn holds(self, value: &Value) -> bool {
        match self {
            Self::Text => value.is_string(),
            Self::Integer => value.as_i64().is_some(),
            Self::Number => value.as_i64().is_some() || value.is_f64(),
            Self::Boolean => value.is_boolean(),
            Self::Date => value
                .as_str()
                .is_some_and(|text| Date::parse(text, format_description!("[year]-[month]-[day]")).is_ok()),
            Self::DateTime => value
                .as_str()
                .is_some_and(|text| OffsetDateTime::parse(text, &Rfc3339).is_ok()),
            Self::List => value.as_array().is_some_and(|items| items.iter().all(Value::is_string)),
        }
    }
}

/// One declared column.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecordColumn {
    name: String,
    column_type: ColumnType,
    required: bool,
}

impl RecordColumn {
    /// Returns the frontmatter field this column holds.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the type of value the column holds.
    #[must_use]
    pub const fn column_type(&self) -> ColumnType {
        self.column_type
    }

    /// Whether every record must set this column to a value.
    #[must_use]
    pub const fn required(&self) -> bool {
        self.required
    }
}

/// Every column a template declares, in declaration order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecordColumns(Vec<RecordColumn>);

impl RecordColumns {
    /// Returns the declared columns, in declaration order.
    #[must_use]
    pub fn columns(&self) -> &[RecordColumn] {
        &self.0
    }

    /// Returns every field a record can carry with its type: the standard ones, then the declared ones.
    pub(crate) fn fields(&self) -> impl Iterator<Item = (&str, ColumnType)> {
        STANDARD_FIELDS
            .iter()
            .copied()
            .chain(self.0.iter().map(|column| (column.name.as_str(), column.column_type)))
    }

    /// Returns `record` in the one order every record is written out in: the standard fields, then the declared ones by
    /// name, so the order a template declares them in never changes a record's text. Unset (null) fields, and any field
    /// that is neither, are left out; [`Self::check`] refuses the latter first.
    #[must_use]
    pub fn arrange(&self, record: &Map<String, Value>) -> Map<String, Value> {
        let mut declared: Vec<&str> = self.0.iter().map(|column| column.name.as_str()).collect();
        declared.sort_unstable();
        STANDARD_FIELDS
            .iter()
            .map(|(name, _)| *name)
            .chain(declared)
            .filter_map(|name| {
                record
                    .get(name)
                    .filter(|value| !value.is_null())
                    .map(|value| (name, value))
            })
            .map(|(name, value)| (name.to_owned(), value.clone()))
            .collect()
    }

    /// Checks a whole record's frontmatter against the declaration.
    ///
    /// # Errors
    ///
    /// Returns the first field that is undeclared, missing though required, or of another type.
    pub fn check(&self, record: &Map<String, Value>) -> Result<(), RecordColumnsError> {
        for (name, value) in record {
            let column_type = self
                .fields()
                .find(|(field, _)| field == name)
                .map(|(_, column_type)| column_type)
                .ok_or_else(|| RecordColumnsError::UndeclaredField { name: name.clone() })?;
            if !value.is_null() && !column_type.holds(value) {
                return Err(RecordColumnsError::WrongValue { name: name.clone() });
            }
        }
        let unset = |column: &&RecordColumn| column.required && record.get(&column.name).is_none_or(Value::is_null);
        match self.0.iter().find(unset) {
            Some(column) => Err(RecordColumnsError::RequiredField {
                name: column.name.clone(),
            }),
            None => Ok(()),
        }
    }
}

/// Reads the `columns` map from a template's frontmatter.
impl TryFrom<&Map<String, Value>> for RecordColumns {
    type Error = RecordColumnsError;

    fn try_from(template: &Map<String, Value>) -> Result<Self, Self::Error> {
        let Value::Object(declared) = template.get("columns").ok_or(RecordColumnsError::Missing)? else {
            return Err(RecordColumnsError::NotAMap);
        };
        if declared.is_empty() || declared.len() > MAX_COLUMNS {
            return Err(RecordColumnsError::Size { count: declared.len() });
        }
        let mut columns: Vec<RecordColumn> = Vec::with_capacity(declared.len());
        for (name, options) in declared {
            if !valid_name(name) {
                return Err(RecordColumnsError::InvalidName { name: name.clone() });
            }
            if STANDARD_FIELDS
                .iter()
                .any(|(standard, _)| standard.eq_ignore_ascii_case(name))
            {
                return Err(RecordColumnsError::Standard { name: name.clone() });
            }
            if columns.iter().any(|column| column.name.eq_ignore_ascii_case(name)) {
                return Err(RecordColumnsError::Duplicate { name: name.clone() });
            }
            columns.push(RecordColumn::try_from((name.as_str(), options))?);
        }
        Ok(Self(columns))
    }
}

/// Reads one entry of the `columns` map, whose name is already known to be valid.
impl TryFrom<(&str, &Value)> for RecordColumn {
    type Error = RecordColumnsError;

    fn try_from((name, options): (&str, &Value)) -> Result<Self, Self::Error> {
        let invalid_type = || RecordColumnsError::InvalidType { name: name.to_owned() };
        let options = options.as_object().ok_or_else(invalid_type)?;
        if let Some(option) = options.keys().find(|key| !matches!(key.as_str(), "type" | "required")) {
            return Err(RecordColumnsError::UnknownOption {
                name: name.to_owned(),
                option: option.clone(),
            });
        }
        let column_type = options
            .get("type")
            .and_then(Value::as_str)
            .and_then(|declared| COLUMN_TYPES.iter().find(|(name, _)| *name == declared))
            .map(|(_, column_type)| *column_type)
            .ok_or_else(invalid_type)?;
        let required = match options.get("required") {
            None => false,
            Some(Value::Bool(required)) => *required,
            Some(_) => return Err(RecordColumnsError::InvalidRequired { name: name.to_owned() }),
        };
        Ok(Self {
            name: name.to_owned(),
            column_type,
            required,
        })
    }
}

/// Whether `name` is safe as a column: it becomes an SQL identifier, and template frontmatter is untrusted.
fn valid_name(name: &str) -> bool {
    let mut characters = name.chars();
    name.len() <= MAX_COLUMN_NAME_LEN
        && characters.next().is_some_and(|first| first.is_ascii_alphabetic())
        && characters.all(|character| character.is_ascii_alphanumeric() || character == '_' || character == '-')
}

/// A template whose columns cannot be used (`format/record-columns`), or a record that does not fit them
/// (`io/record-field`). No message carries a record's value.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum RecordColumnsError {
    #[error("the template declares no columns map")]
    Missing,
    #[error("the template's columns must be a map of field name to type and required")]
    NotAMap,
    #[error("the template declares {count} columns; declare between 1 and 128")]
    Size { count: usize },
    #[error(
        "column {name:?} is invalid: use ASCII letters, digits, underscores, and hyphens, starting with a letter, at most 64 characters"
    )]
    InvalidName { name: String },
    #[error("column {name:?} is a standard field every record already has")]
    Standard { name: String },
    #[error("column {name:?} is declared more than once (names are compared without regard to case)")]
    Duplicate { name: String },
    #[error("column {name:?} needs a type of text, integer, number, boolean, date, datetime, or list")]
    InvalidType { name: String },
    #[error("column {name:?} has a required option that is not true or false")]
    InvalidRequired { name: String },
    #[error("column {name:?} has an unknown option {option:?}; the options are type and required")]
    UnknownOption { name: String, option: String },
    #[error("field {name:?} is not a column the base's template declares")]
    UndeclaredField { name: String },
    #[error("field {name:?} is required by the base's template")]
    RequiredField { name: String },
    #[error("field {name:?} does not hold the type of value the base's template declares")]
    WrongValue { name: String },
}

impl RecordColumnsError {
    /// Returns the stable machine-readable error code.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Missing
            | Self::NotAMap
            | Self::Size { .. }
            | Self::InvalidName { .. }
            | Self::Standard { .. }
            | Self::Duplicate { .. }
            | Self::InvalidType { .. }
            | Self::InvalidRequired { .. }
            | Self::UnknownOption { .. } => "format/record-columns",
            Self::UndeclaredField { .. } | Self::RequiredField { .. } | Self::WrongValue { .. } => "io/record-field",
        }
    }

    /// Returns an actionable correction for this failure.
    #[must_use]
    pub const fn remediation(&self) -> &'static str {
        match self {
            Self::Missing | Self::NotAMap | Self::Size { .. } => {
                "Give the template a columns map naming each field with its type, for example state: {type: text, required: true}, and retry."
            }
            Self::InvalidName { .. } | Self::Duplicate { .. } => {
                "Declare each column once, under a plain field name, and retry."
            }
            Self::Standard { .. } => "Remove the standard field from the template's columns, and retry.",
            Self::InvalidType { .. } | Self::InvalidRequired { .. } | Self::UnknownOption { .. } => {
                "Give each column a type and, optionally, required: true or false, and retry."
            }
            Self::UndeclaredField { .. } => {
                "Remove the field, or declare it in the template's columns first, and retry."
            }
            Self::RequiredField { .. } => "Set the field to a value, and retry.",
            Self::WrongValue { .. } => "Set the field to a value of its declared type, and retry.",
        }
    }
}

#[cfg(test)]
#[path = "columns_test.rs"]
mod tests;

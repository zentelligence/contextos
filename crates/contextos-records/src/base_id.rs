//! A base's permanent id, which its sidecar and the register both hold, so that the base stays the same one however
//! its `.base` file is renamed.

use std::fmt::Write as _;

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef};
use sha2::{Digest, Sha256};
use time::{OffsetDateTime, UtcOffset};

use crate::connection::time_text;

/// How many hexadecimal characters an id has.
const ID_DIGITS: usize = 32;

/// A base's permanent id: 32 lower-case hexadecimal characters.
///
/// An id is read from a sidecar, which anyone may have written. Nothing else is one, so no two differ only by case.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct BaseId(String);

/// The text given is not a base id (`records/invalid-base-id`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("a base id is 32 lower-case hexadecimal characters")]
pub struct InvalidBaseId;

impl TryFrom<&str> for BaseId {
    type Error = InvalidBaseId;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        let plain = value.len() == ID_DIGITS && value.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        plain.then(|| Self(value.to_owned())).ok_or(InvalidBaseId)
    }
}

impl AsRef<str> for BaseId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl ToSql for BaseId {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::from(self.0.as_str()))
    }
}

impl FromSql for BaseId {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        Self::try_from(value.as_str()?).map_err(|error| FromSqlError::Other(Box::new(error)))
    }
}

/// What a new base's id is derived from: the base it is made for, and when.
#[derive(Clone, Copy, Debug)]
pub struct NewBaseId<'a> {
    /// The `.base` file's vault-relative path, with `/` separators.
    pub base: &'a str,
    pub at: OffsetDateTime,
}

impl From<NewBaseId<'_>> for BaseId {
    fn from(value: NewBaseId<'_>) -> Self {
        let mut digest = Sha256::new();
        digest.update(value.base.as_bytes());
        // No path holds a NUL, so the two parts cannot run into each other.
        digest.update([0]);
        // In UTC, so that an id does not depend on the time zone of the machine that registers the base.
        digest.update(time_text(value.at.to_offset(UtcOffset::UTC)).as_bytes());
        let mut id = String::with_capacity(ID_DIGITS);
        for byte in digest.finalize().iter().take(ID_DIGITS / 2) {
            let _ = write!(id, "{byte:02x}");
        }
        Self(id)
    }
}

#[cfg(test)]
#[path = "base_id_test.rs"]
mod tests;

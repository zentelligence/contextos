//! The register of the vault's bases: the one place that says which records table is whose. A base is known by its
//! permanent id, and by the path of its `.base` file as it stood at the last write.

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef};
use rusqlite::{Connection, ErrorCode, OptionalExtension, Row, Transaction, TransactionBehavior, params};

use crate::layout::{create_records, records_table};
use crate::records::{held_columns, range_below};
use crate::{BaseId, BaseRecords, CopyChanges, RecordColumns, RecordsError, VaultDatabase};

/// Where a base is, and where its records are.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BaseLocation {
    /// The `.base` file's vault-relative path, with `/` separators.
    pub path: String,
    /// The vault-relative folder the base's filters confine its records to.
    pub folder: String,
    pub includes_subfolders: bool,
}

/// What the database is to a base.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BaseRole {
    /// The only full copy of the base's records.
    Primary,
    /// A copy of the base's notes, which hold the records.
    Copy,
}

/// The name each role is stored under.
const ROLES: [(BaseRole, &str); 2] = [(BaseRole::Primary, "primary"), (BaseRole::Copy, "copy")];

impl ToSql for BaseRole {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        let name = if *self == Self::Primary { ROLES[0].1 } else { ROLES[1].1 };
        Ok(ToSqlOutput::from(name))
    }
}

impl FromSql for BaseRole {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let stored = value.as_str()?;
        ROLES
            .iter()
            .find(|(_, name)| *name == stored)
            .map(|(role, _)| *role)
            .ok_or(FromSqlError::InvalidType)
    }
}

/// One row of the register.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RegisteredBase {
    pub id: BaseId,
    pub location: BaseLocation,
    pub role: BaseRole,
    /// Raised by every change to a record of the base.
    pub revision: i64,
}

/// A registered base, with what would be lost along with it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BaseSummary {
    pub base: RegisteredBase,
    pub holds_records: bool,
    /// Whether any key number has been counted, so that numbers would be assigned again were the database lost.
    pub counted_keys: bool,
}

/// What would be lost along with a registered base.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Holdings {
    pub holds_records: bool,
    /// Whether any key number has been counted.
    pub counted_keys: bool,
}

/// A base to be registered.
#[derive(Clone, Copy, Debug)]
pub struct NewBase<'a> {
    pub id: &'a BaseId,
    pub location: &'a BaseLocation,
    pub role: BaseRole,
    pub columns: &'a RecordColumns,
}

/// A row of the register with the number of its records table.
pub(crate) struct Numbered {
    pub(crate) number: i64,
    pub(crate) base: RegisteredBase,
}

/// The columns [`Numbered`] is read from, in its order.
const ROW: &str = "SELECT id, base_id, path, folder, subfolders, role, revision FROM bases";

fn numbered(row: &Row<'_>) -> rusqlite::Result<Numbered> {
    Ok(Numbered {
        number: row.get(0)?,
        base: RegisteredBase {
            id: row.get(1)?,
            location: BaseLocation {
                path: row.get(2)?,
                folder: row.get(3)?,
                includes_subfolders: row.get(4)?,
            },
            role: row.get(5)?,
            revision: row.get(6)?,
        },
    })
}

/// Every row of the register, in path order.
pub(crate) fn rows(connection: &Connection) -> rusqlite::Result<Vec<Numbered>> {
    connection
        .prepare_cached(&format!("{ROW} ORDER BY path"))?
        .query_map([], numbered)?
        .collect()
}

/// Every base of the register with what it holds, in path order.
pub(crate) fn summaries(connection: &Connection) -> rusqlite::Result<Vec<BaseSummary>> {
    rows(connection)?
        .into_iter()
        .map(|row| summary(connection, row))
        .collect()
}

fn summary(connection: &Connection, row: Numbered) -> rusqlite::Result<BaseSummary> {
    let table = records_table(row.number);
    let holds_records = connection
        .prepare_cached(&format!("SELECT EXISTS (SELECT 1 FROM {table})"))?
        .query_row([], |found| found.get(0))?;
    let counted_keys = connection
        .prepare_cached("SELECT EXISTS (SELECT 1 FROM counters WHERE base = ? AND last > 0)")?
        .query_row(params![row.number], |found| found.get(0))?;
    Ok(BaseSummary {
        base: row.base,
        holds_records,
        counted_keys,
    })
}

/// Inserts the row of a new base and creates its records table, within the caller's transaction.
pub(crate) fn enter(connection: &Connection, base: NewBase<'_>) -> Result<i64, RecordsError> {
    let number = connection
        .prepare_cached(
            "INSERT INTO bases (base_id, path, folder, subfolders, role, revision) VALUES (?, ?, ?, ?, ?, 0) \
             RETURNING id",
        )?
        .query_row(
            params![
                base.id,
                base.location.path,
                base.location.folder,
                base.location.includes_subfolders,
                base.role
            ],
            |row| row.get(0),
        )
        .map_err(|source| taken(&base.location.path, source))?;
    create_records(connection, number, base.columns)?;
    Ok(number)
}

/// A failure to give a row of the register the id or path of `base`.
fn taken(base: &str, source: rusqlite::Error) -> RecordsError {
    if source.sqlite_error_code() == Some(ErrorCode::ConstraintViolation) {
        RecordsError::Registered { base: base.to_owned() }
    } else {
        RecordsError::from(source)
    }
}

impl VaultDatabase {
    /// Registers a base, with an empty records table of its own.
    ///
    /// # Errors
    ///
    /// Returns [`RecordsError::Registered`] when its id or path is taken, or a storage failure, changing nothing.
    pub fn register(&mut self, base: NewBase<'_>) -> Result<(), RecordsError> {
        let transaction = self.writing()?;
        enter(&transaction, base)?;
        transaction.commit()?;
        Ok(())
    }

    /// Registers a base, stores `changes` in it, and asks `verify` whether what it then holds is right, all in one
    /// transaction. So a base is either there whole or not at all.
    ///
    /// # Errors
    ///
    /// As [`Self::register`] and [`BaseRecords::apply_copies`], and whatever `verify` refuses, changing nothing.
    pub fn add_base<E: From<RecordsError>>(
        &mut self,
        base: NewBase<'_>,
        changes: CopyChanges<'_>,
        verify: impl FnOnce(&BaseRecords<'_>) -> Result<(), E>,
    ) -> Result<(), E> {
        let transaction = self.writing()?;
        // Filled as a copy, since notes are never written over a primary, and given its role once it is right.
        let number = enter(
            &transaction,
            NewBase {
                role: BaseRole::Copy,
                ..base
            },
        )?;
        let records = BaseRecords::new(&self.connection, number, &base.location.path, base.columns);
        records.apply_within(changes)?;
        verify(&records)?;
        records.set_role(base.role)?;
        transaction.commit().map_err(RecordsError::from)?;
        Ok(())
    }

    /// Returns every registered base, in path order, all as they stood at one moment.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn bases(&self) -> Result<Vec<BaseSummary>, RecordsError> {
        let reading = Transaction::new_unchecked(&self.connection, TransactionBehavior::Deferred)?;
        let listed = summaries(&reading)?;
        reading.commit()?;
        Ok(listed)
    }

    /// Returns every registered base, in path order, by one statement that looks into no base's records.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn registered(&self) -> Result<Vec<RegisteredBase>, RecordsError> {
        Ok(rows(&self.connection)?.into_iter().map(|row| row.base).collect())
    }

    /// Returns what the base with `id` holds.
    ///
    /// # Errors
    ///
    /// Returns [`RecordsError::BaseMissing`] for an unregistered id, or a storage failure.
    pub fn holdings(&self, id: &BaseId) -> Result<Holdings, RecordsError> {
        let found = summary(&self.connection, self.required_row(id)?)?;
        Ok(Holdings {
            holds_records: found.holds_records,
            counted_keys: found.counted_keys,
        })
    }

    /// Returns the base with `id`, if one is registered.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn base_with_id(&self, id: &BaseId) -> Result<Option<BaseSummary>, RecordsError> {
        let found = self
            .row_with_id(id)?
            .map(|row| summary(&self.connection, row))
            .transpose()?;
        Ok(found)
    }

    /// Returns the base registered at exactly `path`, if there is one.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn base_at(&self, path: &str) -> Result<Option<BaseSummary>, RecordsError> {
        let found = self
            .connection
            .prepare_cached(&format!("{ROW} WHERE path = ?"))?
            .query_row(params![path], numbered)
            .optional()?
            .map(|row| summary(&self.connection, row))
            .transpose()?;
        Ok(found)
    }

    /// Records where the base with `id` now is, writing nothing when the register already says so. Its path is always
    /// taken. Its folder is taken only when every record of the base lies in it, and otherwise stays as registered:
    /// the registered folder is what tells a reader where records are that the base's filters no longer name. Records
    /// that damage keeps from being looked at are not shown to lie there, so the folder stays then too.
    ///
    /// # Errors
    ///
    /// Returns [`RecordsError::BaseMissing`] for an unregistered id, and [`RecordsError::Registered`] when another base
    /// is registered at the path.
    pub fn relocate(&mut self, id: &BaseId, location: &BaseLocation) -> Result<(), RecordsError> {
        match self.relocate_once(id, location, true) {
            // SQLite writes nothing more in a transaction that has met damage, so the path is recorded in another.
            Err(RecordsError::Damaged) => self.relocate_once(id, location, false),
            relocated => relocated,
        }
    }

    /// [`Self::relocate`] in one transaction, taking a new folder only if `look` asks for the records to be checked.
    fn relocate_once(&mut self, id: &BaseId, location: &BaseLocation, look: bool) -> Result<(), RecordsError> {
        let transaction = self.writing()?;
        let row = self.required_row(id)?;
        let held = &row.base.location;
        let unmoved = (&held.folder, held.includes_subfolders) == (&location.folder, location.includes_subfolders);
        let (folder, includes_subfolders) = if unmoved || (look && self.holds_all(row.number, location)?) {
            (&location.folder, location.includes_subfolders)
        } else {
            (&held.folder, held.includes_subfolders)
        };
        transaction
            .prepare_cached(
                "UPDATE bases SET path = ?2, folder = ?3, subfolders = ?4 \
                 WHERE base_id = ?1 AND (path IS NOT ?2 OR folder IS NOT ?3 OR subfolders IS NOT ?4)",
            )?
            .execute(params![id, location.path, folder, includes_subfolders])
            .map_err(|source| taken(&location.path, source))?;
        transaction.commit()?;
        Ok(())
    }

    /// Whether every record of the base numbered `number` lies in the folder of `location`, read from the records
    /// themselves and no index of them.
    fn holds_all(&self, number: i64, location: &BaseLocation) -> Result<bool, RecordsError> {
        let (below, _) = range_below(&location.folder);
        let table = records_table(number);
        let outside: bool = self
            .connection
            .prepare_cached(&format!(
                "SELECT EXISTS (SELECT 1 FROM {table} NOT INDEXED \
                 WHERE substr(_path, 1, length(?1)) IS NOT ?1 COLLATE BINARY \
                 OR (NOT ?2 AND instr(substr(_path, length(?1) + 1), '/') > 0))"
            ))?
            .query_row(params![below, location.includes_subfolders], |row| row.get(0))?;
        Ok(!outside)
    }

    /// Empties the copy of a base and gives it the table `columns` declare, for columns the old one cannot hold. Its
    /// revision goes on rising, so that none is used again.
    ///
    /// # Errors
    ///
    /// Returns [`RecordsError::Primary`] for a base whose records the database alone holds, and
    /// [`RecordsError::BaseMissing`] for an unregistered id, changing nothing.
    pub fn reset_copy(&mut self, id: &BaseId, columns: &RecordColumns) -> Result<(), RecordsError> {
        let transaction = self.writing()?;
        let row = self.required_row(id)?;
        if row.base.role != BaseRole::Copy {
            return Err(RecordsError::Primary {
                base: row.base.location.path,
            });
        }
        transaction.execute_batch(&format!("DROP TABLE {}", records_table(row.number)))?;
        for table in ["columns", "counters", "exports"] {
            transaction.execute(&format!("DELETE FROM {table} WHERE base = ?"), params![row.number])?;
        }
        create_records(&transaction, row.number, columns)?;
        transaction.commit()?;
        Ok(())
    }

    /// Returns the path of every record of the base with `id`, whatever its columns are.
    ///
    /// # Errors
    ///
    /// Returns [`RecordsError::BaseMissing`] for an unregistered id, or a storage failure.
    pub fn record_paths(&self, id: &BaseId) -> Result<Vec<String>, RecordsError> {
        let table = records_table(self.required_row(id)?.number);
        let paths = self
            .connection
            .prepare_cached(&format!("SELECT _path FROM {table} ORDER BY _path COLLATE BINARY"))?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        Ok(paths)
    }

    /// Returns the records of the base with `id`, as `columns` declare them. A column the template has gained reads as
    /// unset until a write adds it, so a column misspelt in the template can still be put right.
    ///
    /// # Errors
    ///
    /// Returns [`RecordsError::BaseMissing`] for an unregistered id, and [`RecordsError::ColumnChanged`] when the
    /// template no longer declares a stored column as it was.
    pub fn records_of<'a>(
        &'a mut self,
        id: &BaseId,
        columns: &'a RecordColumns,
    ) -> Result<BaseRecords<'a>, RecordsError> {
        let row = self.required_row(id)?;
        held_columns(&self.connection, row.number, &row.base.location.path, columns)?;
        Ok(BaseRecords::new(
            &self.connection,
            row.number,
            &row.base.location.path,
            columns,
        ))
    }

    fn row_with_id(&self, id: &BaseId) -> Result<Option<Numbered>, RecordsError> {
        let row = self
            .connection
            .prepare_cached(&format!("{ROW} WHERE base_id = ?"))?
            .query_row(params![id], numbered)
            .optional()?;
        Ok(row)
    }

    pub(crate) fn required_row(&self, id: &BaseId) -> Result<Numbered, RecordsError> {
        self.row_with_id(id)?
            .ok_or_else(|| RecordsError::BaseMissing { base_id: id.clone() })
    }
}

#[cfg(test)]
#[path = "register_test.rs"]
mod tests;

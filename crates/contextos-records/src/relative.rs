//! A base keeps its records folder once, in the register, and each of its stored paths holds only the part below it.
//! Paths are joined to the folder and split from it here, so that everything outside this crate deals in vault paths.

use rusqlite::{Connection, Transaction, TransactionBehavior, params};

use crate::layout::records_table;
use crate::records::range_below;
use crate::{BaseLocation, BaseRecords, RecordsError};

/// A base's records folder.
#[derive(Debug)]
pub(crate) struct Folder {
    /// What every vault path in the folder starts with: the folder and its `/`, or nothing for the vault root.
    prefix: String,
}

/// Where a folder asked about lies, seen from a base's records folder.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Reach<'a> {
    /// The records folder itself, as the empty text, or the folder this far below it.
    Within(&'a str),
    /// A folder the records folder lies in.
    Above,
    /// A folder with no record of the base in it.
    Apart,
}

impl From<&str> for Folder {
    fn from(folder: &str) -> Self {
        Self {
            prefix: range_below(folder).0,
        }
    }
}

impl Folder {
    /// The part of `path` below the folder, compared exactly, which is how a path is stored.
    pub(crate) fn below<'a>(&self, path: &'a str) -> Option<&'a str> {
        path.strip_prefix(&self.prefix).filter(|rest| !rest.is_empty())
    }

    /// As [`Self::below`], without regard to the case of the folder, as stored paths are looked up.
    pub(crate) fn looked_up<'a>(&self, path: &'a str) -> Option<&'a str> {
        let (head, rest) = path.split_at_checked(self.prefix.len())?;
        (head.eq_ignore_ascii_case(&self.prefix) && !rest.is_empty()).then_some(rest)
    }

    /// Where `folder`, a vault-relative folder, lies.
    pub(crate) fn reach<'a>(&self, folder: &'a str) -> Reach<'a> {
        let own = self.prefix.strip_suffix('/').unwrap_or_default();
        if folder == own {
            Reach::Within("")
        } else if let Some(below) = self.below(folder) {
            Reach::Within(below)
        } else if Self::from(folder).below(own).is_some() {
            Reach::Above
        } else {
            Reach::Apart
        }
    }

    /// The vault path of the stored path `stored`.
    pub(crate) fn join(&self, mut stored: String) -> String {
        stored.insert_str(0, &self.prefix);
        stored
    }
}

/// The records folder of the base numbered `number`.
pub(crate) fn folder_of(connection: &Connection, number: i64) -> rusqlite::Result<Folder> {
    connection
        .prepare_cached("SELECT folder FROM bases WHERE id = ?")?
        .query_row(params![number], |row| {
            Ok(Folder::from(row.get::<_, String>(0)?.as_str()))
        })
}

/// Runs `read` with the records folder of the base numbered `number`, both seen in one state of the database, so that
/// a folder changed by another process is never joined to paths stored under the one before.
pub(crate) fn reading<T>(
    connection: &Connection,
    number: i64,
    read: impl FnOnce(&Folder) -> Result<T, RecordsError>,
) -> Result<T, RecordsError> {
    // A transaction the caller holds already keeps the two together.
    let own = connection
        .is_autocommit()
        .then(|| Transaction::new_unchecked(connection, TransactionBehavior::Deferred))
        .transpose()?;
    let found = read(&folder_of(connection, number)?)?;
    if let Some(own) = own {
        own.commit()?;
    }
    Ok(found)
}

impl BaseRecords<'_> {
    /// The part of `path` that is stored for it.
    pub(crate) fn stored_path<'p>(&self, folder: &Folder, path: &'p str) -> Result<&'p str, RecordsError> {
        folder.below(path).ok_or_else(|| RecordsError::OutsideFolder {
            base: self.base.clone(),
            path: path.to_owned(),
        })
    }
}

/// Gives the base numbered `number` the folder and `subfolders` of `wanted`, when every one of its records lies there,
/// and stores its paths anew so that no vault path changes; otherwise nothing is changed. The records are looked at
/// themselves and no index of them. A generated note with no record that the new folder cannot name is forgotten, and
/// stays where it is as a file. Runs within the caller's transaction.
pub(crate) fn take_folder(connection: &Connection, number: i64, wanted: &BaseLocation) -> Result<(), RecordsError> {
    let (held, includes_subfolders): (String, bool) = connection
        .prepare_cached("SELECT folder, subfolders FROM bases WHERE id = ?")?
        .query_row(params![number], |row| Ok((row.get(0)?, row.get(1)?)))?;
    if (held.as_str(), includes_subfolders) == (wanted.folder.as_str(), wanted.includes_subfolders) {
        return Ok(());
    }
    let table = records_table(number);
    let from = Folder::from(held.as_str());
    let reach = from.reach(&wanted.folder);
    let holds_all = match reach {
        Reach::Within(below) => {
            let (below, _) = range_below(below);
            let outside: bool = connection
                .prepare_cached(&format!(
                    "SELECT EXISTS (SELECT 1 FROM {table} NOT INDEXED \
                     WHERE substr(_path, 1, length(?1)) IS NOT ?1 COLLATE BINARY \
                     OR (NOT ?2 AND instr(substr(_path, length(?1) + 1), '/') > 0))"
                ))?
                .query_row(params![below, wanted.includes_subfolders], |row| row.get(0))?;
            !outside
        }
        // Every record is deeper than the folder itself.
        Reach::Above if wanted.includes_subfolders => true,
        Reach::Above | Reach::Apart => {
            let any: bool = connection
                .prepare_cached(&format!("SELECT EXISTS (SELECT 1 FROM {table} NOT INDEXED)"))?
                .query_row([], |row| row.get(0))?;
            !any
        }
    };
    if !holds_all {
        return Ok(());
    }
    // What every stored path loses from its start, and what it gains there.
    match reach {
        Reach::Within("") => {}
        Reach::Within(below) => rewrite(connection, number, &range_below(below).0, "")?,
        Reach::Above => {
            let gained = Folder::from(wanted.folder.as_str())
                .below(&held)
                .map(|below| format!("{below}/"));
            rewrite(connection, number, "", &gained.unwrap_or_default())?;
        }
        Reach::Apart => {
            connection
                .prepare_cached("DELETE FROM exports WHERE base = ?")?
                .execute(params![number])?;
        }
    }
    connection
        .prepare_cached("UPDATE bases SET folder = ?, subfolders = ? WHERE id = ?")?
        .execute(params![wanted.folder, wanted.includes_subfolders, number])?;
    Ok(())
}

/// Takes `lost` from the start of every stored path of the base and puts `gained` there. A path not starting with
/// `lost` is a generated note's whose record has gone, and its row goes too.
fn rewrite(connection: &Connection, number: i64, lost: &str, gained: &str) -> rusqlite::Result<()> {
    let table = records_table(number);
    connection
        .prepare_cached("DELETE FROM exports WHERE base = ?1 AND substr(path, 1, length(?2)) IS NOT ?2")?
        .execute(params![number, lost])?;
    // Paths are unique row by row, and one path's new form can be another's old one. No stored path starts with `/`, so
    // each is first written with one, and it is taken off once none is left in the old form.
    let marked = |column: &str| format!("'/' || ?1 || substr({column}, length(?2) + 1)");
    connection
        .prepare_cached(&format!("UPDATE {table} SET _path = {}", marked("_path")))?
        .execute(params![gained, lost])?;
    connection
        .prepare_cached(&format!("UPDATE {table} SET _path = substr(_path, 2)"))?
        .execute([])?;
    connection
        .prepare_cached(&format!("UPDATE exports SET path = {} WHERE base = ?3", marked("path")))?
        .execute(params![gained, lost, number])?;
    connection
        .prepare_cached("UPDATE exports SET path = substr(path, 2) WHERE base = ?")?
        .execute(params![number])?;
    Ok(())
}

#[cfg(test)]
#[path = "relative_test.rs"]
mod tests;

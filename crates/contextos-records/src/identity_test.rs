use std::collections::BTreeSet;
use std::error::Error;

use serde_json::json;
use time::macros::datetime;

use super::*;
use crate::{RecordColumns, RecordDatabase};

fn id(at: time::OffsetDateTime, base: &str) -> DatabaseId {
    DatabaseId::from(NewDatabase { base, at })
}

fn owner(base: &str) -> Owner {
    Owner {
        base: base.to_owned(),
        folder: "memory/a".to_owned(),
        includes_subfolders: true,
    }
}

#[test]
fn an_id_is_derived_from_the_base_and_the_moment_alone() {
    let at = datetime!(2026-12-29 10:00:00 +11:00);

    let derived = id(at, "memory/a.base");

    assert_eq!(derived, id(at, "memory/a.base"));
    assert_ne!(derived, id(at, "memory/b.base"));
    assert_ne!(derived, id(datetime!(2026-12-29 10:00:01 +11:00), "memory/a.base"));
    assert_eq!(DatabaseId::try_from(derived.as_ref()), Ok(derived.clone()));
}

#[test]
fn only_plain_hexadecimal_of_the_right_length_is_an_id() {
    let valid = "0123456789abcdef0123456789abcdef";
    assert!(DatabaseId::try_from(valid).is_ok());
    for hostile in [
        "",
        "..",
        "../../../../etc/passwd",
        "0123456789abcdef0123456789abcde",
        "0123456789abcdef0123456789abcdef0",
        "0123456789ABCDEF0123456789abcdef",
        "0123456789abcdef/123456789abcdef",
        "0123456789abcdef\\123456789abcdef",
        "0123456789abcdef:123456789abcdef",
        "0123456789abcdef0123456789abcde\0",
    ] {
        assert_eq!(DatabaseId::try_from(hostile), Err(InvalidDatabaseId), "{hostile:?}");
    }
}

#[test]
fn a_database_tells_its_owner_and_is_claimed_by_another() -> Result<(), Box<dyn Error>> {
    let state = tempfile::tempdir()?;
    let identifier = id(datetime!(2026-12-29 10:00:00 +11:00), "memory/a.base");
    assert_eq!(database_summary(state.path(), &identifier)?, None);
    let columns = json!({"columns": {"state": {"type": "text"}}});
    let mut records = SqliteRecords::create(RecordDatabase {
        state_directory: state.path().to_path_buf(),
        id: identifier.clone(),
        owner: owner("memory/a.base"),
        columns: RecordColumns::try_from(columns.as_object().ok_or("an object")?)?,
        role: DatabaseRole::Primary,
    })?;
    let made = database_summary(state.path(), &identifier)?.ok_or("a database")?;
    assert_eq!(made.owner, owner("memory/a.base"));
    assert!(!made.holds_records);

    records.claim(&owner("memory/b.base"))?;

    let claimed = database_summary(state.path(), &identifier)?.ok_or("a database")?;
    assert_eq!(claimed.owner, owner("memory/b.base"));
    Ok(())
}

#[test]
fn listing_databases_finds_each_one_and_neither_journals_nor_other_files() -> Result<(), Box<dyn Error>> {
    let state = tempfile::tempdir()?;
    assert!(database_ids(state.path())?.is_empty());
    let at = datetime!(2026-12-29 10:00:00 +11:00);
    let (first, second) = (id(at, "memory/first.base"), id(at, "memory/second.base"));
    std::fs::create_dir_all(state.path().join(FOLDER))?;
    let journal = database_file(state.path(), &first).with_extension("sqlite-journal");
    let stray = state.path().join(FOLDER).join("notes.sqlite");
    for file in [
        &database_file(state.path(), &first),
        &database_file(state.path(), &second),
        &journal,
        &stray,
    ] {
        std::fs::write(file, "")?;
    }

    assert_eq!(database_ids(state.path())?, BTreeSet::from([first, second]));
    Ok(())
}

#[test]
fn one_listing_of_the_records_folder_tells_its_databases_and_markers_apart() -> Result<(), Box<dyn Error>> {
    let state = tempfile::tempdir()?;
    assert_eq!(list_records_folder(state.path())?, RecordsFolderListing::default());
    let folder = state.path().join("records");
    std::fs::create_dir(&folder)?;
    let first = id(datetime!(2026-12-29 10:00:00 +11:00), "memory/a.base");
    let names = [
        format!("{}.sqlite", first.as_ref()),
        format!("{}.sqlite-journal", first.as_ref()),
        "b.primary".to_owned(),
        "a.primary".to_owned(),
        "a.primary.new".to_owned(),
        "not-an-id.sqlite".to_owned(),
    ];
    for name in &names {
        std::fs::write(folder.join(name), "")?;
    }

    let listing = list_records_folder(state.path())?;

    assert_eq!(listing.databases, BTreeSet::from([first]));
    assert_eq!(listing.markers, [folder.join("a.primary"), folder.join("b.primary")]);
    Ok(())
}

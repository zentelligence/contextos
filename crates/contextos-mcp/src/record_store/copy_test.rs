//! A base whose records the database alone holds is never taken for a copy of its notes.

use contextos_records::{Access, VaultDatabase};

use super::super::folder::tests::{ONE, Vault};

type BoxError = Box<dyn std::error::Error>;

#[test]
fn a_primary_is_refused_as_a_copy_before_its_row_is_touched() -> Result<(), BoxError> {
    let vault = Vault::holding(&[ONE])?;
    // Renamed by hand, so that taking the base on would first record its new path.
    for (from, to) in [("reading.base", "moved.base"), ("reading.md", "moved.md")] {
        let memory = vault.directory.path().join("memory");
        std::fs::rename(memory.join(from), memory.join(to))?;
    }
    let root = vault.path(ONE)?.root_id();
    let records = &vault.server.records;
    let base = records
        .sqlite_at(root, "memory/moved.base")?
        .ok_or("the renamed base is not served")?;

    let refused = records.copy_base(root, &base);

    assert_eq!(refused.err().map(|issue| issue.code()), Some("records/primary-changed"));
    let file = vault.database_file();
    let database = VaultDatabase::open(file.parent().ok_or("no folder")?, Access::Look)?;
    let paths: Vec<String> = database
        .registered()?
        .into_iter()
        .map(|row| row.location.path)
        .collect();
    assert_eq!(paths, ["memory/reading.base"]);
    Ok(())
}

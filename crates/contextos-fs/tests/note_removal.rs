//! Removing generated notes stays inside the vault, even where a folder has been replaced by a link since its path was
//! validated.

mod record_support;

#[cfg(unix)]
mod through_a_link {
    use std::fs;
    use std::os::unix::fs::symlink;

    use super::record_support::{TestResult, Vault, hash};

    const NOTE: &str = "memory/readings/2026/r-001.md";

    /// A vault whose note folder is swapped, after `path` is taken from it, for a link to a folder outside holding a
    /// note of the same name and text.
    fn swapped(
        path: &str,
    ) -> Result<(Vault, contextos_core::VaultPath, tempfile::TempDir), Box<dyn std::error::Error>> {
        let vault = Vault::new()?;
        vault.file(NOTE, "text\n")?;
        let path = vault.path(path)?;
        let outside = tempfile::tempdir()?;
        fs::write(outside.path().join("r-001.md"), "text\n")?;
        fs::create_dir(outside.path().join("empty"))?;
        fs::remove_dir_all(vault.disk("memory/readings/2026"))?;
        symlink(outside.path(), vault.disk("memory/readings/2026"))?;
        Ok((vault, path, outside))
    }

    #[test]
    fn a_note_is_not_removed_through_a_folder_that_now_leaves_the_vault() -> TestResult {
        let (vault, note, outside) = swapped(NOTE)?;

        let removed = vault.filesystem.remove_note(&note, &hash("text\n"));

        assert!(removed.is_err(), "{removed:?}");
        assert!(outside.path().join("r-001.md").exists());
        Ok(())
    }

    #[test]
    fn empty_folders_are_not_removed_through_a_folder_that_now_leaves_the_vault() -> TestResult {
        let (vault, below, outside) = swapped("memory/readings/2026/empty")?;

        vault.filesystem.prune_empty_folders(&below);

        assert!(outside.path().join("empty").is_dir());
        Ok(())
    }
}

//! The folder a validated path lies in.

use super::*;

#[test]
fn the_parent_of_a_path_is_what_resolving_its_folder_gives() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::Builder::new().prefix("vault").tempdir()?;
    let roots = VaultSet::try_from(vec![VaultRoot::try_from(directory.path().to_path_buf())?])?;
    let path = |raw: &str| VaultPath::try_from(VaultPathInput { roots: &roots, raw });

    assert_eq!(path("notes/deeper/a.md")?.parent(), Some(path("notes/deeper")?));
    assert_eq!(path("a.md")?.parent(), Some(path(".")?));
    assert_eq!(path(".")?.parent(), None);
    Ok(())
}

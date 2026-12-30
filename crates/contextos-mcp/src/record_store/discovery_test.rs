use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn put(root: &Path, relative: &str) -> Result<(), std::io::Error> {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, "x")
}

#[test]
fn a_search_that_looked_everywhere_says_so() -> TestResult {
    let root = tempfile::tempdir()?;
    put(root.path(), "a/b.base")?;
    put(root.path(), ".state/c.base")?;

    let found = search(root.path());

    assert_eq!(found.files, ["a/b.base"]);
    assert_eq!(found.unsearched, None);
    Ok(())
}

#[test]
fn a_search_names_a_folder_too_deep_to_enter() -> TestResult {
    let root = tempfile::tempdir()?;
    let deep = "d/".repeat(MAX_DEPTH + 1);
    put(root.path(), &format!("{deep}hidden.base"))?;

    let found = search(root.path());

    assert_eq!(found.files, Vec::<String>::new());
    assert_eq!(found.unsearched.as_deref(), Some(deep.trim_end_matches('/')));
    Ok(())
}

/// A folder or a base's file under a name that is not text cannot be reached, so it is not passed over unsaid.
#[cfg(target_os = "linux")]
#[test]
fn a_search_names_a_folder_whose_name_is_not_text() -> TestResult {
    use std::os::unix::ffi::OsStrExt;
    let root = tempfile::tempdir()?;
    std::fs::create_dir(root.path().join(std::ffi::OsStr::from_bytes(b"od\xff")))?;

    let found = search(root.path());

    assert_eq!(found.unsearched.as_deref(), Some("od\u{fffd}"));
    Ok(())
}

/// Taking such a file for gone would give its records away.
#[cfg(unix)]
#[test]
fn a_file_in_a_folder_that_cannot_be_listed_is_still_there() -> TestResult {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir()?;
    put(root.path(), "closed/b.base")?;
    let closed = root.path().join("closed");
    // Entered but not listed.
    std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o111))?;

    let there = exists_exactly(root.path(), "closed/b.base");
    let absent = exists_exactly(root.path(), "closed/c.base");
    std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o755))?;

    assert!(there);
    assert!(!absent);
    Ok(())
}

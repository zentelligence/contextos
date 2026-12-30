use super::*;

#[cfg(unix)]
#[test]
fn hashing_a_named_pipe_is_refused_as_not_a_file_without_blocking() -> Result<(), Box<dyn std::error::Error>> {
    // Hashing is reached with no inspection of the path's type by the conflict check before a write.
    let directory = tempfile::tempdir()?;
    let pipe = directory.path().join("note.md");
    crate::read_fixture::replace_with_pipe(&pipe);
    let hashed = pipe.clone();

    let result = crate::read_fixture::finishes_within(&pipe, move || hash_file(&hashed))?;

    assert!(matches!(result, Err(FsError::NotFile { .. })), "{result:?}");
    Ok(())
}

#[test]
fn hashing_a_regular_file_returns_the_hash_of_its_bytes() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let file = directory.path().join("note.md");
    std::fs::write(&file, b"text")?;

    let hash = hash_file(&file)?;

    assert_eq!(hash, ContentHash::from(<[u8; 32]>::from(Sha256::digest(b"text"))));
    Ok(())
}

#[test]
fn a_tree_with_no_records_below_it_composes_no_path_to_look_one_up_by() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = crate::read_fixture::Fixture::new()?;
    std::fs::create_dir_all(fixture.directory.path().join("reading/shelf"))?;
    fixture.write("reading/dune.md", b"sand")?;
    fixture.write("reading/shelf/emma.md", b"tea")?;
    let request = DirectoryTreeRequest {
        path: fixture.write_path("reading")?,
        max_depth: 8,
        exclude_patterns: vec!["*.tmp".to_owned()],
    };
    let before = COMPOSED.get();

    let tree = fixture.filesystem.directory_tree(&request)?;

    assert_eq!(tree.children.map(|children| children.len()), Some(2));
    assert_eq!(COMPOSED.get(), before);
    Ok(())
}

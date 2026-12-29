mod record_support;

use contextos_fs::{
    AttachmentRequest, DirectoryTreeRequest, EntryKind, FileInfoRequest, FileNameIndex, FsError, LineRange,
    ListDirectoryRequest, ListDirectoryWithSizesRequest, ListFilesRequest, ReadLimit, ReadManyRequest, ReadPartRequest,
    ReadTextRequest, SearchFilesRequest, SortBy,
};
use record_support::{CREATED, MODIFIED, TestResult, Vault, hash};

const RECORD: &str = "memory/readings/2026/r-001.md";
const TEXT: &str = "one\ntwo\nthree\n";

fn seeded() -> Result<Vault, Box<dyn std::error::Error>> {
    let vault = Vault::new()?;
    vault.records.seed(RECORD, TEXT);
    Ok(vault)
}

fn read(
    vault: &Vault,
    raw: &str,
    limit: Option<ReadLimit>,
) -> Result<contextos_fs::ReadTextResult, Box<dyn std::error::Error>> {
    Ok(vault.filesystem.read_text(&ReadTextRequest {
        path: vault.path(raw)?,
        limit,
    })?)
}

#[test]
fn a_record_reads_as_a_text_file_with_no_file_on_disk() -> TestResult {
    let vault = seeded()?;

    let result = read(&vault, RECORD, None)?;

    assert_eq!(result.content, TEXT);
    assert_eq!(result.line_count, 3);
    assert_eq!(result.content_hash, hash(TEXT));
    assert_eq!(result.size, 14);
    assert_eq!(result.created, Some(CREATED));
    assert_eq!(result.modified, Some(MODIFIED));
    assert!(!result.truncated);
    assert!(!vault.disk(RECORD).exists());
    Ok(())
}

#[test]
fn line_selections_of_a_record_match_those_of_a_file_with_the_same_text() -> TestResult {
    let vault = seeded()?;
    vault.file("plain.md", TEXT)?;

    for limit in [
        ReadLimit::Head(1),
        ReadLimit::Tail(2),
        ReadLimit::Range(LineRange::try_from((2, 2))?),
    ] {
        let record = read(&vault, RECORD, Some(limit))?;
        let file = read(&vault, "plain.md", Some(limit))?;
        assert_eq!(
            (record.content, record.line_count, record.truncated, record.content_hash),
            (file.content, file.line_count, file.truncated, file.content_hash)
        );
    }
    Ok(())
}

#[test]
fn a_record_wins_over_a_file_at_the_same_path() -> TestResult {
    let vault = seeded()?;
    vault.file(RECORD, "stale generated note")?;

    assert_eq!(read(&vault, RECORD, None)?.content, TEXT);
    Ok(())
}

#[test]
fn a_file_with_no_record_beside_records_still_reads() -> TestResult {
    let vault = seeded()?;
    vault.file("memory/readings/index.md", "index")?;

    assert_eq!(read(&vault, "memory/readings/index.md", None)?.content, "index");
    Ok(())
}

#[test]
fn a_record_above_the_read_maximum_needs_a_line_selection() -> TestResult {
    let vault = Vault::new()?;
    vault.records.seed(RECORD, &"line\n".repeat(20));
    let request = ReadTextRequest {
        path: vault.path(RECORD)?,
        limit: None,
    };

    assert_eq!(
        vault.filesystem.read_text(&request).err().map(|e| e.code()),
        Some("io/too-large")
    );
    assert_eq!(read(&vault, RECORD, Some(ReadLimit::Head(1)))?.content, "line\n");
    Ok(())
}

#[test]
fn a_rewritten_record_has_another_version_and_the_old_one_is_refused() -> TestResult {
    let vault = seeded()?;
    let first = read(&vault, RECORD, None)?.version;
    assert_eq!(read(&vault, RECORD, None)?.version, first);
    vault.records.seed(RECORD, TEXT);

    let request = ReadTextRequest {
        path: vault.path(RECORD)?,
        limit: None,
    };
    let error = vault.filesystem.read_text_if_unchanged(&request, &first).err();

    assert!(matches!(error, Some(FsError::VersionConflict { current_version, .. }) if current_version != first));
    Ok(())
}

#[test]
fn a_record_reads_in_byte_parts_ending_on_whole_characters() -> TestResult {
    let vault = Vault::new()?;
    vault.records.seed(RECORD, "abc\u{e9}def\n");
    let part = |offset, length| -> Result<_, Box<dyn std::error::Error>> {
        Ok(vault.filesystem.read_part(&ReadPartRequest {
            path: vault.path(RECORD)?,
            part: (offset, length).into(),
            expected_version: None,
        }))
    };

    let first = part(0, 4)??;
    assert_eq!((first.content.as_str(), first.next_offset, first.size), ("abc", 3, 9));
    let rest = part(3, 40)??;
    assert_eq!((rest.content.as_str(), rest.next_offset), ("\u{e9}def\n", -1));
    assert!(matches!(
        part(4, 4)?,
        Err(FsError::PartInsideCharacter { offset: 4, .. })
    ));
    assert!(matches!(part(10, 4)?, Err(FsError::PartOutOfRange { size: 9, .. })));
    assert!(matches!(part(0, 1)?, Err(FsError::PartTooShort { .. })));
    Ok(())
}

#[test]
fn a_record_attaches_and_reads_in_a_batch() -> TestResult {
    let vault = seeded()?;

    let attachment = vault.filesystem.read_attachment(&AttachmentRequest {
        path: vault.path(RECORD)?,
    })?;
    let batch = vault.filesystem.read_many(ReadManyRequest {
        paths: vec![vault.path(RECORD)?],
    })?;

    assert_eq!(attachment.bytes, TEXT.as_bytes());
    assert_eq!(attachment.mime_type, "text/markdown");
    assert!(attachment.text);
    assert_eq!(attachment.content_hash, hash(TEXT));
    assert_eq!(batch.first().and_then(|item| item.content.as_deref()), Some(TEXT));
    Ok(())
}

#[test]
fn records_and_the_folders_above_them_report_info_and_kind() -> TestResult {
    let vault = seeded()?;
    let info = |raw: &str| -> Result<_, Box<dyn std::error::Error>> {
        Ok(vault
            .filesystem
            .file_info(&FileInfoRequest { path: vault.path(raw)? })?)
    };

    let record = info(RECORD)?;
    assert_eq!((record.kind, record.size), (EntryKind::File, 14));
    assert_eq!(record.content_hash, Some(hash(TEXT)));
    assert_eq!(info("memory/readings")?.kind, EntryKind::Directory);
    assert!(vault.filesystem.is_file(&vault.path(RECORD)?)?);
    assert!(!vault.filesystem.is_file(&vault.path("memory/readings")?)?);
    assert!(
        vault
            .filesystem
            .require_directory(&vault.path("memory/readings/2026")?)
            .is_ok()
    );
    assert_eq!(
        vault
            .filesystem
            .require_directory(&vault.path(RECORD)?)
            .err()
            .map(|e| e.code()),
        Some("path/not-a-directory")
    );
    let folder = ReadTextRequest {
        path: vault.path("memory")?,
        limit: None,
    };
    assert!(matches!(
        vault.filesystem.read_text(&folder),
        Err(FsError::NotFile { .. })
    ));
    assert!(matches!(
        vault.filesystem.require_directory(&vault.path("memory/absent")?),
        Err(FsError::NotFound { .. })
    ));
    Ok(())
}

#[test]
fn listings_show_record_folders_and_show_a_shared_path_once() -> TestResult {
    let vault = seeded()?;
    vault.records.seed("memory/readings/a.md", "a\n");
    vault.file("memory/readings/a.md", "stale generated note")?;
    vault.file("memory/readings/z.md", "z")?;

    let listing = vault.filesystem.list_directory(&ListDirectoryRequest {
        path: vault.path("memory/readings")?,
    })?;
    let sized = vault
        .filesystem
        .list_directory_with_sizes(&ListDirectoryWithSizesRequest {
            path: vault.path("memory/readings")?,
            sort_by: SortBy::Size,
        })?;

    assert_eq!(listing.rendered, "[DIR] 2026\n[FILE] a.md\n[FILE] z.md");
    assert_eq!(sized.rendered, "[DIR] 2026 (0 B)\n[FILE] z.md (1 B)\n[FILE] a.md (2 B)");
    let virtual_listing = vault.filesystem.list_directory(&ListDirectoryRequest {
        path: vault.path("memory/readings/2026")?,
    })?;
    assert_eq!(virtual_listing.rendered, "[FILE] r-001.md");
    Ok(())
}

#[test]
fn trees_searches_and_file_walks_include_records_once() -> TestResult {
    let vault = seeded()?;
    vault.file(RECORD, "stale generated note")?;
    vault.records.seed("memory/readings/2027/r-002.md", "x\n");

    let tree = vault.filesystem.directory_tree(&DirectoryTreeRequest {
        path: vault.path("memory")?,
        exclude_patterns: Vec::new(),
        max_depth: 5,
    })?;
    let found = vault.filesystem.search_files(&SearchFilesRequest {
        path: vault.path(".")?,
        pattern: "**/*{2027,r-00*}*".to_owned(),
        exclude_patterns: Vec::new(),
        max_results: 10,
    })?;
    let files = vault.filesystem.list_files(&ListFilesRequest {
        path: vault.path(".")?,
        max_files: 2,
    })?;
    let too_many = vault.filesystem.list_files(&ListFilesRequest {
        path: vault.path(".")?,
        max_files: 1,
    });
    let index = FileNameIndex::new(vault.filesystem.clone(), vault.path(".")?, 10);

    let names = |node: &contextos_fs::TreeNode| -> Vec<String> {
        node.children.iter().flatten().map(|child| child.name.clone()).collect()
    };
    let readings = tree.children.iter().flatten().next().ok_or("no readings folder")?;
    assert_eq!(names(readings), ["2026", "2027"]);
    let later = readings.children.iter().flatten().nth(1).ok_or("no 2027 folder")?;
    assert_eq!(later.kind, EntryKind::Directory);
    assert_eq!(names(later), ["r-002.md"]);
    assert_eq!(
        found,
        [
            "memory/readings/2026/r-001.md",
            "memory/readings/2027",
            "memory/readings/2027/r-002.md"
        ]
    );
    assert_eq!(
        files,
        ["memory/readings/2026/r-001.md", "memory/readings/2027/r-002.md"]
    );
    assert!(matches!(too_many, Err(FsError::TooManyFiles { maximum: 1, .. })));
    assert_eq!(index.files_ending_with("r-002.md")?, ["memory/readings/2027/r-002.md"]);
    Ok(())
}

#[test]
fn hidden_patterns_and_excludes_apply_to_records() -> TestResult {
    let vault = Vault::within(tempfile::tempdir()?, vec!["memory/readings/secret/".to_owned()])?;
    vault.records.seed("memory/readings/secret/s.md", "s\n");
    vault.records.seed("memory/readings/open.md", "o\n");

    let files = vault.filesystem.list_files(&ListFilesRequest {
        path: vault.path(".")?,
        max_files: 10,
    })?;
    let found = vault.filesystem.search_files(&SearchFilesRequest {
        path: vault.path(".")?,
        pattern: "**/*.md".to_owned(),
        exclude_patterns: vec!["open.md".to_owned()],
        max_results: 10,
    })?;
    let listing = vault
        .filesystem
        .list_directory(&ListDirectoryRequest { path: vault.path(".")? })?;

    assert_eq!(files, ["memory/readings/open.md"]);
    assert_eq!(found, Vec::<String>::new());
    assert_eq!(listing.rendered, "[DIR] memory");
    Ok(())
}

#[test]
fn a_folder_the_store_cannot_serve_is_refused_rather_than_listed_as_empty() -> TestResult {
    let vault = seeded()?;
    vault.file("memory/readings/index.md", "index\n")?;
    vault.records.refuse_folder("memory/readings");

    let listed = vault.filesystem.list_directory(&ListDirectoryRequest {
        path: vault.path("memory/readings")?,
    });
    let found = vault.filesystem.search_files(&SearchFilesRequest {
        path: vault.path("memory/readings")?,
        pattern: "**/*.md".to_owned(),
        exclude_patterns: Vec::new(),
        max_results: 10,
    });

    assert_eq!(listed.err().map(|error| error.code()), Some("records/database-busy"));
    assert_eq!(found.err().map(|error| error.code()), Some("records/database-busy"));
    assert!(
        vault
            .filesystem
            .list_directory(&ListDirectoryRequest {
                path: vault.path("memory")?
            })
            .is_ok()
    );
    Ok(())
}

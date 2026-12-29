//! `base_query` gives the same answer for the same records whether they are notes or are kept in SQLite.

mod support;

use serde_json::{Value, json};
use support::record_vault::{BoxError, RecordVault, ok};

/// Records by path, with what each is written from. Between them they differ in every property a query below uses.
const RECORDS: [(&str, &str); 5] = [
    (
        "memory/reading/book-001.md",
        "---\nid: BOOK-001\ntitle: Dune\ntags: [sand, epic]\nstate: next\npages: 600\nauthors: ['[[herbert]]']\n---\n\
         Spice and [[arrakis]], with ![[map.png]] and #desert.\n",
    ),
    (
        "memory/reading/book-002.md",
        "---\nid: BOOK-002\ntitle: Emma\nstate: read\npages: 400\ndue: 2026-12-01\n---\n\
         ```\n#fenced [[not-a-link]]\n```\nMatchmaking #comedy/manners and [[austen|Jane]].\n",
    ),
    (
        "memory/reading/shelf/book-003.md",
        "---\nid: BOOK-003\ntitle: 'Ivanhoe: a \"romance\" | tale'\nstate: next\nauthors: []\n---\n![[arrakis]]\n",
    ),
    (
        "memory/reading/shelf/book-004.md",
        "---\nid: BOOK-004\ntitle: Kim\nstate: dropped\npages: 368\n---\nA broken [[ link.\n",
    ),
    (
        "memory/reading/book-005.md",
        "---\nid: BOOK-005\nstate: next\npages: 1\n---\n",
    ),
];

/// The same records in a vault of notes and in a vault keeping them in SQLite. Each note is the text its record reads
/// as, so that hashes and sizes are comparable.
async fn both() -> Result<(RecordVault, RecordVault), BoxError> {
    let stored = RecordVault::sqlite()?;
    let noted = RecordVault::declared("")?;
    let server = stored.server()?;
    for (path, content) in RECORDS {
        ok(&server, "fs_write_file", json!({"path": path, "content": content})).await?;
        let read = ok(&server, "fs_read_text_file", json!({"path": path})).await?;
        noted.put(path, read["content"].as_str().ok_or("no content")?)?;
        assert!(!stored.path(path).exists(), "{path} is a record, not a note");
    }
    // The managed indexes are records of neither, and are queried like any note.
    for index in [
        "memory/index.md",
        "memory/reading/index.md",
        "memory/reading/shelf/index.md",
    ] {
        noted.put(index, &stored.file(index)?)?;
    }
    // A file at a record path that has no record is read as the file it is.
    for vault in [&stored, &noted] {
        vault.put(
            "memory/reading/shelf/stray.md",
            "---\nid: BOOK-100\nstate: next\n---\nFound #stray.\n",
        )?;
    }
    Ok((stored, noted))
}

fn queries() -> Vec<Value> {
    let columns = json!([
        "id",
        "title",
        "state",
        "pages",
        "due",
        "authors",
        "tags",
        "file.name",
        "file.basename",
        "file.path",
        "file.ext",
        "file.folder",
        "file.size",
        "file.tags",
        "file.links",
        "file.embeds",
        "file.properties",
        "formula.link"
    ]);
    let in_folder = "file.inFolder(\"memory/reading\")";
    let definitions = [
        json!({"filters": in_folder, "order": columns, "formulas": {"link": "file.asLink(title)"}}),
        json!({"filters": {"and": [in_folder, "state == \"next\""]}, "order": ["id", "pages"],
               "sort": [{"property": "pages", "direction": "DESC"}]}),
        json!({"filters": {"and": [in_folder, "file.hasTag(\"desert\")"]}, "order": ["id"]}),
        json!({"filters": {"and": [in_folder, "file.links.contains(\"arrakis\")"]}, "order": ["id"]}),
        json!({"filters": {"and": [in_folder, "file.embeds.contains(\"arrakis\")"]}, "order": ["id"]}),
        json!({"filters": in_folder, "order": ["id", "file.size"], "sort": [{"property": "file.size"}], "limit": 2}),
        json!({"filters": "file.folder == \"memory/reading\"", "order": ["id"]}),
        json!({"filters": "file.path == \"memory/reading/book-002.md\"", "order": ["id", "file.tags"]}),
        json!({"filters": {"and": ["file.ext == \"md\"", "file.basename != \"index\"", "!file.inFolder(\"memory/log\")",
                        "file.folder != \"templates\""]},
               "order": ["file.path", "state"]}),
    ];
    let mut queries = Vec::new();
    for definition in definitions {
        for format in ["table", "json", "csv"] {
            queries.push(json!({"definition": definition, "format": format}));
        }
    }
    queries.push(json!({"path": "memory/reading.base"}));
    queries.push(
        json!({"path": "memory/reading.base", "ids": ["BOOK-004", "BOOK-001", "BOOK-999"],
                        "include_content": true}),
    );
    queries
}

#[tokio::test]
async fn a_query_answers_alike_from_notes_and_from_records_kept_in_sqlite() -> Result<(), BoxError> {
    let (stored, noted) = both().await?;
    let (stored, noted) = (stored.server()?, noted.server()?);

    for query in queries() {
        let from_records = ok(&stored, "base_query", query.clone()).await?;
        let from_notes = ok(&noted, "base_query", query.clone()).await?;

        assert_eq!(from_records, from_notes, "{query}");
        assert!(from_records["matched"].as_u64() > Some(0), "{query} compares nothing");
    }
    Ok(())
}

/// The managed table of the index at `path`, rebuilt from nothing.
async fn rebuilt_table(vault: &RecordVault, path: &str) -> Result<String, BoxError> {
    let server = vault.server()?;
    for index in ["memory/reading/index.md", "memory/reading/shelf/index.md"] {
        if vault.path(index).exists() {
            std::fs::remove_file(vault.path(index))?;
        }
    }
    ok(&server, "vault_index_rebuild", json!({"path": "memory"})).await?;
    let index = vault.file(path)?;
    let begin = index.find("<!-- contextos:index:begin -->").ok_or("no managed block")?;
    Ok(index[begin..].to_owned())
}

#[tokio::test]
async fn a_managed_index_reads_alike_from_notes_and_from_records_kept_in_sqlite() -> Result<(), BoxError> {
    let (stored, noted) = both().await?;

    for index in ["memory/reading/index.md", "memory/reading/shelf/index.md"] {
        let from_records = rebuilt_table(&stored, index).await?;
        let from_notes = rebuilt_table(&noted, index).await?;

        assert_eq!(from_records, from_notes, "{index}");
    }
    let table = rebuilt_table(&stored, "memory/reading/index.md").await?;
    assert!(table.contains("book-001.md|Dune]]"), "{table}");
    Ok(())
}
